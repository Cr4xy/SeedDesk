//! Holder-owned Realtime admission, worker lifetime and completion delivery.

use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex, Weak,
    },
    thread,
};

use crate::{
    dbus::{Connection, Message, MessageKind, Value, PROPERTIES_INTERFACE},
    portal_realtime::{
        self as domain, Admission, Authority, Completion, Failure, Principal, RtkitTransport, Work,
    },
    portal_thread_authority::{BrokerAuthority, Caller},
    service_identity::PendingCaller,
};

use super::PortalService;

struct Worker {
    owner: String,
    cancelled: Weak<AtomicBool>,
    thread: Option<WorkerThread>,
}

pub enum WorkerThread {
    System(thread::JoinHandle<()>),
    #[cfg(test)]
    Injected(Box<dyn FnOnce() + Send>),
}

impl WorkerThread {
    fn is_finished(&self) -> bool {
        match self {
            Self::System(thread) => thread.is_finished(),
            #[cfg(test)]
            Self::Injected(_) => false,
        }
    }

    fn join(self) {
        match self {
            Self::System(thread) => {
                let _ = thread.join();
            }
            #[cfg(test)]
            Self::Injected(join) => join(),
        }
    }
}

struct Answer {
    completion: Completion,
    // Keep the slot occupied until both the worker and its queued answer end.
    _cancelled: Arc<AtomicBool>,
}

pub struct Task<P: Principal> {
    work: Work<P>,
    cancelled: Arc<AtomicBool>,
    answers: Sender<Answer>,
}

impl<P: Principal> Task<P> {
    fn execute(self, authority: &impl Authority<P>, transport: &mut impl RtkitTransport) {
        let completion = self.work.execute(authority, transport);
        let _ = self.answers.send(Answer {
            completion,
            _cancelled: self.cancelled.clone(),
        });
    }

    fn fail(self) {
        let completion = self.work.fail(Failure::unavailable(
            "The realtime request worker could not start.",
        ));
        let _ = self.answers.send(Answer {
            completion,
            _cancelled: self.cancelled,
        });
    }
}

pub struct State {
    domain: domain::Realtime,
    workers: Vec<Worker>,
    answers: Sender<Answer>,
    arrived: Receiver<Answer>,
    disconnected: bool,
}

impl Default for State {
    fn default() -> Self {
        let (answers, arrived) = mpsc::channel();
        Self {
            domain: domain::Realtime::default(),
            workers: Vec::new(),
            answers,
            arrived,
            disconnected: false,
        }
    }
}

fn owns(call: &Message) -> bool {
    call.kind == MessageKind::MethodCall
        && call.path.as_deref() == Some(domain::PORTAL_PATH)
        && (call.interface.as_deref() == Some(domain::INTERFACE)
            || (call.interface.as_deref() == Some(PROPERTIES_INTERFACE)
                && matches!(call.body.first(), Some(Value::Str(interface)) if interface == domain::INTERFACE)))
}

impl State {
    fn reap(&mut self) {
        self.workers.retain_mut(|worker| {
            if worker
                .thread
                .as_ref()
                .is_some_and(WorkerThread::is_finished)
            {
                worker
                    .thread
                    .take()
                    .expect("the finished worker exists")
                    .join();
            }
            worker.thread.is_some() || worker.cancelled.strong_count() != 0
        });
    }

    fn handle<P: Principal>(
        &mut self,
        call: &Message,
        principal: impl FnOnce(Arc<AtomicBool>) -> Option<P>,
        start: impl FnOnce(Task<P>) -> Option<WorkerThread>,
    ) -> Option<Vec<Message>> {
        if !owns(call) {
            return None;
        }
        if self.disconnected {
            return Some(Vec::new());
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        match self.domain.handle(call, principal(cancelled.clone()))? {
            Admission::Immediate(answers) => Some(answers),
            Admission::Work(work) => {
                self.reap();
                // The domain bounds queued work and completions. This final
                // slot check also covers a worker just returning after poll
                // consumed its answer. No replacement can grow the thread set.
                if self.workers.len() >= domain::MAX_PENDING {
                    return Some(
                        self.domain
                            .complete((*work).fail(Failure::unavailable(
                                "The realtime request workers are still busy.",
                            )))
                            .into_iter()
                            .collect(),
                    );
                }
                let cancellation = Arc::downgrade(&cancelled);
                let thread = start(Task {
                    work: *work,
                    cancelled,
                    answers: self.answers.clone(),
                });
                self.workers.push(Worker {
                    owner: call
                        .sender
                        .clone()
                        .expect("admission authenticated the sender"),
                    cancelled: cancellation,
                    thread,
                });
                Some(Vec::new())
            }
        }
    }

    pub fn poll(&mut self) -> Vec<Message> {
        let mut replies = Vec::new();
        while let Ok(answer) = self.arrived.try_recv() {
            replies.extend(self.domain.complete(answer.completion));
        }
        self.reap();
        replies
    }

    pub fn has_pending(&self) -> bool {
        self.domain.has_pending()
            || self.workers.iter().any(|worker| {
                worker.cancelled.strong_count() != 0
                    || worker
                        .thread
                        .as_ref()
                        .is_some_and(|thread| !thread.is_finished())
            })
    }

    pub fn sender_disconnected(&mut self, owner: &str) {
        for worker in &self.workers {
            if worker.owner == owner {
                if let Some(cancelled) = worker.cancelled.upgrade() {
                    cancelled.store(true, Ordering::Release);
                }
            }
        }
        self.domain.sender_disconnected(owner);
        self.reap();
    }

    pub fn disconnect(&mut self) {
        self.disconnected = true;
        for worker in &self.workers {
            if let Some(cancelled) = worker.cancelled.upgrade() {
                cancelled.store(true, Ordering::Release);
            }
            self.domain.sender_disconnected(&worker.owner);
        }
        self.reap();
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.disconnect();
        // Dispatch has ended. Cancel every caller before waiting on any one
        // worker, and retain ownership until every worker has returned.
        for worker in &mut self.workers {
            if let Some(thread) = worker.thread.take() {
                thread.join();
            }
        }
    }
}

pub fn spawn(task: Task<Caller>) -> Option<WorkerThread> {
    // Retain the admitted task if thread creation fails, so that failure is
    // delivered through the same correlated completion path as host errors.
    let pending = Arc::new(Mutex::new(Some(task)));
    let worker = pending.clone();
    match thread::Builder::new()
        .name("portal-realtime".into())
        .spawn(move || {
            let task = worker
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(task) = task {
                task.execute(&BrokerAuthority, &mut domain::SystemRtkitTransport);
            }
        }) {
        Ok(thread) => Some(WorkerThread::System(thread)),
        Err(_) => {
            if let Some(task) = pending
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
            {
                task.fail();
            }
            None
        }
    }
}

impl PortalService {
    /// Capture only the original socket peer and unique sender at dispatch.
    /// The adapter authenticates that receipt and opens its broker lease on
    /// the worker; neither a supplied PID nor another bus can replace it.
    pub fn handle_realtime_from(
        &mut self,
        call: &Message,
        service: &Connection,
        bus: &Path,
    ) -> Option<Vec<Message>> {
        if !owns(call) {
            return None;
        }
        let broker = self.policy.path().to_path_buf();
        self.handle_realtime_with(
            call,
            |cancelled| {
                PendingCaller::capture(service, call)
                    .ok()
                    .map(|pending| Caller::new(pending, bus.to_path_buf(), broker, cancelled))
            },
            spawn,
        )
    }

    pub fn handle_realtime_with<P: Principal>(
        &mut self,
        call: &Message,
        principal: impl FnOnce(Arc<AtomicBool>) -> Option<P>,
        start: impl FnOnce(Task<P>) -> Option<WorkerThread>,
    ) -> Option<Vec<Message>> {
        self.realtime.handle(call, principal, start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const OWNER: &str = ":1.42";
    const OTHER: &str = ":1.43";

    struct TestCaller {
        owner: String,
        cancelled: Arc<AtomicBool>,
    }

    impl Principal for TestCaller {
        fn unique_sender(&self) -> &str {
            &self.owner
        }
    }

    #[derive(Default)]
    struct TestAuthority {
        resolutions: RefCell<Vec<(u64, u64)>>,
    }

    impl Authority<TestCaller> for TestAuthority {
        type Thread = (u32, u32);

        fn validate_sender(&self, caller: &TestCaller) -> Result<(), Failure> {
            if caller.cancelled.load(Ordering::Acquire) {
                Err(Failure::not_allowed("The original caller has ended."))
            } else {
                Ok(())
            }
        }

        fn resolve_thread(
            &self,
            _: &TestCaller,
            process: u64,
            thread: u64,
        ) -> Result<Self::Thread, Failure> {
            self.resolutions.borrow_mut().push((process, thread));
            if (process, thread) == (41, 42) {
                Ok((9041, 9042))
            } else {
                Err(Failure::not_allowed("The thread is outside this launch."))
            }
        }

        fn host_ids(&self, thread: &Self::Thread) -> (u32, u32) {
            *thread
        }

        fn validate_thread(
            &self,
            caller: &TestCaller,
            thread: &Self::Thread,
        ) -> Result<(), Failure> {
            self.validate_sender(caller)?;
            assert_eq!(*thread, (9041, 9042));
            Ok(())
        }
    }

    #[derive(Default)]
    struct Transport<'a> {
        calls: Vec<Message>,
        body: Vec<Value>,
        at_reply: Option<Box<dyn FnMut() + 'a>>,
    }

    impl RtkitTransport for Transport<'_> {
        fn call(
            &mut self,
            request: Message,
            authorize: &mut dyn FnMut() -> Result<(), Failure>,
        ) -> Result<Message, Failure> {
            authorize()?;
            let answer = Message::reply_to(&request, self.body.clone());
            self.calls.push(request);
            if let Some(at_reply) = self.at_reply.as_mut() {
                at_reply();
            }
            authorize()?;
            Ok(answer)
        }
    }

    fn service() -> PortalService {
        PortalService::new(super::super::PolicyEndpoint::at(
            "/realtime-fixture/desktop",
        ))
    }

    fn method(owner: &str, member: &str, priority: Value) -> Message {
        crate::test_dbus::portal_call(
            owner,
            91,
            domain::INTERFACE,
            member,
            vec![Value::Uint64(41), Value::Uint64(42), priority],
        )
    }

    fn scheduling(owner: &str) -> Message {
        method(owner, "MakeThreadRealtimeWithPID", Value::Uint32(20))
    }

    fn property(owner: &str, name: Option<&str>) -> Message {
        match name {
            Some(name) => crate::test_dbus::property_get(
                owner,
                91,
                domain::PORTAL_PATH,
                domain::INTERFACE,
                name,
            ),
            None => crate::test_dbus::property_get_all(
                owner,
                91,
                domain::PORTAL_PATH,
                domain::INTERFACE,
            ),
        }
    }

    fn admit(
        service: &mut PortalService,
        call: &Message,
        tasks: &mut Vec<Task<TestCaller>>,
    ) -> Vec<Message> {
        service
            .handle_realtime_with(
                call,
                |cancelled| {
                    Some(TestCaller {
                        owner: call.sender.clone().unwrap(),
                        cancelled,
                    })
                },
                |task| {
                    tasks.push(task);
                    None
                },
            )
            .expect("the Realtime route owns this call")
    }

    use crate::portal_dbus::contract_test_support::{assert_error_reply, assert_introspection};

    #[test]
    fn realtime_portal_dispatch_host_limits_local_version_and_introspection() {
        let mut service = service();
        let mut tasks = Vec::new();
        let authority = TestAuthority::default();
        let mut transport = Transport::default();

        // Admitted scheduling calls run only on workers and preserve host IDs.
        for call in [
            scheduling(OWNER),
            method(OWNER, "MakeThreadHighPriorityWithPID", Value::Int32(-7)),
        ] {
            assert!(admit(&mut service, &call, &mut tasks).is_empty());
            assert!(service.poll().is_empty());
            assert!(authority.resolutions.borrow().is_empty());
            assert!(service.wait_duration().is_some());
            tasks.remove(0).execute(&authority, &mut transport);
            let replies = service.poll();
            assert_eq!(replies.len(), 1);
            assert_eq!(
                (
                    replies[0].reply_serial,
                    replies[0].destination.as_deref(),
                    replies[0].kind
                ),
                (Some(call.serial), Some(OWNER), MessageKind::MethodReturn)
            );
            let host = transport.calls.last().unwrap();
            assert_eq!(
                host.destination.as_deref(),
                Some("org.freedesktop.RealtimeKit1")
            );
            assert_eq!(host.member, call.member);
            assert_eq!(
                host.body,
                vec![
                    Value::Uint64(9041),
                    Value::Uint64(9042),
                    call.body[2].clone()
                ]
            );
            assert_eq!(*authority.resolutions.borrow(), vec![(41, 42)]);
            authority.resolutions.borrow_mut().clear();
        }
        assert!(service.wait_duration().is_none());

        // Host limit reads wait for workers and keep typed values.
        let limits = [
            ("MaxRealtimePriority", Value::Int32(99)),
            ("MinNiceLevel", Value::Int32(-15)),
            ("RTTimeUSecMax", Value::Int64(200_000)),
        ];
        for (name, value) in &limits {
            assert!(admit(&mut service, &property(OWNER, Some(name)), &mut tasks).is_empty());
            assert!(service.poll().is_empty());
            let mut t = Transport {
                body: vec![Value::Variant(Box::new(value.clone()))],
                ..Transport::default()
            };
            tasks.remove(0).execute(&authority, &mut t);
            assert_eq!(
                service.poll()[0].body,
                vec![Value::Variant(Box::new(value.clone()))]
            );
            assert_eq!(
                t.calls[0].body,
                vec![
                    Value::Str("org.freedesktop.RealtimeKit1".into()),
                    Value::Str((*name).into())
                ]
            );
        }
        let dictionary = crate::dbus_endpoint::dictionary(limits);
        assert!(admit(&mut service, &property(OWNER, None), &mut tasks).is_empty());
        tasks.remove(0).execute(
            &authority,
            &mut Transport {
                body: vec![dictionary],
                ..Transport::default()
            },
        );
        let replies = service.poll();
        assert_eq!(replies[0].body[0].as_array().map(<[Value]>::len), Some(4));
        assert!(authority.resolutions.borrow().is_empty());

        assert_eq!(
            admit(&mut service, &property(OWNER, Some("version")), &mut tasks)[0].body,
            vec![Value::Variant(Box::new(Value::Uint32(1)))]
        );
        let mut invalid = scheduling(OWNER);
        invalid.body[0] = Value::Uint64(0);
        assert_error_reply(
            &admit(&mut service, &invalid, &mut tasks),
            "org.freedesktop.DBus.Error.InvalidArgs",
        );
        assert!(tasks.is_empty());
        assert_error_reply(
            &service.handle_from(&scheduling(OWNER), Some(9041)).unwrap(),
            "org.freedesktop.portal.Error.NotAllowed",
        );
        assert!(service
            .handle_from(&scheduling(OWNER).without_reply(), Some(9041))
            .unwrap()
            .is_empty());
        let mut unrelated = scheduling(OWNER);
        unrelated.interface = Some("org.freedesktop.portal.Camera".into());
        assert!(service
            .handle_realtime_with::<TestCaller>(
                &unrelated,
                |_| panic!("unrelated interface captured a caller"),
                |_| panic!("unrelated interface started work")
            )
            .is_none());
        assert!(service.wait_duration().is_none());

        // Public introspection includes frozen Realtime contract alongside sibling portals.
        let xml = crate::appearance::public_introspection();
        assert_introspection(
            &xml,
            &[
                domain::INTROSPECTION,
                "org.freedesktop.portal.Settings",
                "org.freedesktop.portal.ScreenCast",
            ],
            &[],
            Some("org.freedesktop.portal.Realtime"),
        );
        assert!(xml.trim_end().ends_with("</node>"));
    }

    #[test]
    fn realtime_portal_revocation_disconnect_and_terminal_worker_join() {
        // Sender loss cancels queued and inflight work without touching other senders.
        let mut service = service();
        let mut tasks = Vec::new();
        let authority = TestAuthority::default();
        let mut transport = Transport::default();
        admit(&mut service, &scheduling(OWNER), &mut tasks);
        admit(&mut service, &scheduling(OTHER), &mut tasks);
        service.sender_disconnected(OWNER);
        assert!(tasks[0].cancelled.load(Ordering::Acquire));
        assert!(!tasks[1].cancelled.load(Ordering::Acquire));
        tasks.remove(0).execute(&authority, &mut transport);
        assert!(transport.calls.is_empty());
        assert!(service.poll().is_empty());
        tasks.remove(0).execute(&authority, &mut transport);
        assert_eq!(service.poll()[0].destination.as_deref(), Some(OTHER));
        admit(&mut service, &scheduling(OWNER), &mut tasks);
        let mut inflight = Transport {
            at_reply: Some(Box::new(|| service.sender_disconnected(OWNER))),
            ..Transport::default()
        };
        tasks.remove(0).execute(&authority, &mut inflight);
        assert_eq!(inflight.calls.len(), 1);
        drop(inflight);
        assert!(service.poll().is_empty());
        assert!(service.wait_duration().is_none());

        // Disconnect, drop, and pre-poll sender loss discard completions.
        transport.calls.clear();
        let mut disconnected = super::tests::service();
        admit(&mut disconnected, &scheduling(OWNER), &mut tasks);
        disconnected.disconnect();
        assert!(tasks[0].cancelled.load(Ordering::Acquire));
        tasks.remove(0).execute(&authority, &mut transport);
        assert!(disconnected.poll().is_empty());
        assert!(admit(&mut disconnected, &scheduling(OTHER), &mut tasks).is_empty());
        assert!(tasks.is_empty());
        let mut dropped = super::tests::service();
        admit(&mut dropped, &scheduling(OWNER), &mut tasks);
        let cancellation = tasks[0].cancelled.clone();
        drop(dropped);
        assert!(cancellation.load(Ordering::Acquire));
        tasks.remove(0).execute(&authority, &mut transport);
        assert!(transport.calls.is_empty());
        let mut completed = super::tests::service();
        admit(&mut completed, &scheduling(OWNER), &mut tasks);
        tasks.remove(0).execute(&authority, &mut transport);
        completed.sender_disconnected(OWNER);
        assert!(completed.poll().is_empty());

        // Terminal drop joins every worker after cancelling all callers.
        for disconnect_first in [false, true] {
            let mut service = super::tests::service();
            let cancellations = Arc::new(Mutex::new(Vec::<Arc<AtomicBool>>::new()));
            let (exited, receipts) = mpsc::channel();
            for owner in [OWNER, OTHER] {
                let call = scheduling(owner);
                let flags = cancellations.clone();
                let exited = exited.clone();
                assert!(service
                    .handle_realtime_with(
                        &call,
                        |cancelled| {
                            cancellations.lock().unwrap().push(cancelled.clone());
                            Some(TestCaller {
                                owner: owner.into(),
                                cancelled,
                            })
                        },
                        move |task| Some(WorkerThread::Injected(Box::new(move || {
                            assert!(flags
                                .lock()
                                .unwrap()
                                .iter()
                                .all(|f| f.load(Ordering::Acquire)));
                            let mut t = Transport::default();
                            task.execute(&TestAuthority::default(), &mut t);
                            assert!(t.calls.is_empty());
                            exited.send(owner).unwrap();
                        }))),
                    )
                    .unwrap()
                    .is_empty());
            }
            if disconnect_first {
                service.sender_disconnected(OWNER);
                assert!(cancellations.lock().unwrap()[0].load(Ordering::Acquire));
                assert!(!cancellations.lock().unwrap()[1].load(Ordering::Acquire));
                assert!(service.poll().is_empty());
                assert!(receipts.try_recv().is_err());
                service.disconnect();
                assert!(service.poll().is_empty());
                assert!(service.wait_duration().is_some());
                assert!(receipts.try_recv().is_err());
            }
            drop(service);
            assert_eq!(receipts.try_iter().collect::<Vec<_>>(), vec![OWNER, OTHER]);
        }
    }

    #[test]
    fn realtime_portal_pending_bounds_and_worker_start_failure() {
        let mut service = service();
        let mut tasks = Vec::new();
        let authority = TestAuthority::default();
        let mut transport = Transport::default();
        for index in 0..domain::MAX_PENDING {
            let owner = format!(":1.{}", 100 + index / domain::MAX_PENDING_PER_SENDER);
            assert!(admit(&mut service, &scheduling(&owner), &mut tasks).is_empty());
            if (index + 1) % domain::MAX_PENDING_PER_SENDER == 0 {
                assert_error_reply(
                    &admit(&mut service, &scheduling(&owner), &mut tasks),
                    "org.freedesktop.DBus.Error.LimitsExceeded",
                );
            }
        }
        service.sender_disconnected(":1.100");
        assert_error_reply(
            &admit(&mut service, &scheduling(OTHER), &mut tasks),
            "org.freedesktop.DBus.Error.LimitsExceeded",
        );
        assert_eq!(tasks.len(), domain::MAX_PENDING);
        assert!(service.wait_duration().is_some());
        for task in tasks.drain(..) {
            task.execute(&authority, &mut transport);
        }
        assert_eq!(
            service.poll().len(),
            domain::MAX_PENDING - domain::MAX_PENDING_PER_SENDER
        );
        assert!(service.wait_duration().is_none());
        assert!(admit(&mut service, &scheduling(OTHER), &mut tasks).is_empty());
        assert_eq!(tasks.len(), 1);
        tasks.remove(0).execute(&authority, &mut transport);
        assert_eq!(service.poll().len(), 1);

        // Worker start failure returns correlated error (or none for no-reply) and releases admission.
        let call = scheduling(OWNER);
        let run_fail = |service: &mut PortalService, msg: &Message| {
            service
                .handle_realtime_with(
                    msg,
                    |cancelled| {
                        Some(TestCaller {
                            owner: OWNER.into(),
                            cancelled,
                        })
                    },
                    |task| {
                        task.fail();
                        None
                    },
                )
                .unwrap()
        };
        assert!(run_fail(&mut service, &call).is_empty());
        let replies = service.poll();
        assert_error_reply(&replies, "org.freedesktop.portal.Error.Failed");
        assert_eq!(
            (replies[0].reply_serial, replies[0].destination.as_deref()),
            (Some(call.serial), Some(OWNER))
        );
        assert!(run_fail(&mut service, &call.without_reply()).is_empty());
        assert!(service.poll().is_empty());
        assert!(service.wait_duration().is_none());
    }
}
