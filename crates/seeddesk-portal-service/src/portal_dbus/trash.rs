//! Trash v1 is a deferred method return, with no public request object.
//!
//! The dispatcher duplicates the referenced descriptor and records its bus
//! owner. Caller, filesystem and generation policy work belongs to the worker.

use std::{
    collections::BTreeMap,
    sync::{
        atomic::AtomicUsize,
        mpsc::{self, Receiver, SyncSender},
        Arc,
    },
    time::Duration,
};

use super::{CounterPermit, PORTAL_PATH};
use crate::dbus::{Message, MessageKind, Value};

mod native;
#[cfg(test)]
mod tests;
pub mod worker;

pub const INTERFACE: &str = "org.freedesktop.portal.Trash";
pub const VERSION: u32 = 1;
pub const INTROSPECTION: &str = r#"<interface name="org.freedesktop.portal.Trash">
  <property name="version" type="u" access="read"/>
  <method name="TrashFile">
    <arg name="fd" type="h" direction="in"/>
    <arg name="result" type="u" direction="out"/>
  </method>
</interface>"#;
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const WORKERS: usize = 8;
const PENDING_POLL: Duration = Duration::from_millis(10);

struct Pending {
    owner: String,
    serial: u32,
    // A reply template retains no descriptor or caller-controlled method body.
    reply: Option<Message>,
    control: Arc<worker::Control>,
    // Lost drain acknowledgement is bookkeeping uncertainty. Retain the real
    // filesystem result, original call identity and quota without replay.
    retained: Option<Answer>,
    worker: Option<std::thread::JoinHandle<()>>,
}

struct Answer {
    operation: u64,
    settlement: worker::Settlement,
    // Including cancelled work, a slot lasts until its result is consumed.
    _permit: CounterPermit,
}

struct Work {
    operation: u64,
    input: worker::Input,
    control: Arc<worker::Control>,
    runner: Arc<dyn worker::Runner>,
    answers: SyncSender<Answer>,
    permit: CounterPermit,
}

impl Work {
    fn run(self) {
        let Self {
            operation,
            input,
            control,
            runner,
            answers,
            permit,
        } = self;
        // An unexpected worker panic must not strand an in-flight public call
        // or describe committing work as a guaranteed untouched source.
        let settlement =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runner.run(input, &control)))
                .unwrap_or_else(|_| {
                    let outcome = if control.committing() {
                        worker::Outcome::RecoveryRequired(None)
                    } else {
                        worker::Outcome::NotMoved(None)
                    };
                    worker::Settlement {
                        outcome,
                        accounted: false,
                    }
                });
        control.settled();
        // If the bus/service has disappeared, dropping the answer only drops
        // bookkeeping. It never restores or deletes a filesystem object.
        let _ = answers.send(Answer {
            operation,
            settlement,
            _permit: permit,
        });
    }
}

pub struct State {
    runner: Arc<dyn worker::Runner>,
    pending: BTreeMap<u64, Pending>,
    answers: SyncSender<Answer>,
    arrived: Receiver<Answer>,
    next_operation: u64,
    connected: bool,
    #[cfg(test)]
    manual: Option<Arc<std::sync::Mutex<std::collections::VecDeque<Work>>>>,
}

impl State {
    pub fn for_policy(policy: super::PolicyEndpoint) -> Self {
        Self::new(Arc::new(worker::NativeRunner::new(
            policy.clone(),
            Arc::new(native::Backend::new(policy)),
        )))
    }

    pub fn new(runner: Arc<dyn worker::Runner>) -> Self {
        let (answers, arrived) = mpsc::sync_channel(WORKERS);
        Self {
            runner,
            pending: BTreeMap::new(),
            answers,
            arrived,
            next_operation: 1,
            connected: true,
            #[cfg(test)]
            manual: None,
        }
    }

    /// `shared_workers` is the helper's existing worker counter. The desktop
    /// generation separately admits operations across every helper.
    pub fn handle(
        &mut self,
        call: &Message,
        caller_pid: Option<u32>,
        shared_workers: &Arc<AtomicUsize>,
    ) -> Option<Vec<Message>> {
        self.handle_call(call, caller_pid, shared_workers)
            .map(|messages| {
                if call.expects_reply() {
                    messages
                } else {
                    Vec::new()
                }
            })
    }

    fn handle_call(
        &mut self,
        call: &Message,
        caller_pid: Option<u32>,
        shared_workers: &Arc<AtomicUsize>,
    ) -> Option<Vec<Message>> {
        if call.path.as_deref() != Some(PORTAL_PATH)
            || call.interface.as_deref() != Some(INTERFACE)
            || call.kind != MessageKind::MethodCall
        {
            return None;
        }
        if call.member.as_deref() != Some("TrashFile") {
            return Some(vec![Message::error_to(
                call,
                UNKNOWN_METHOD,
                "This Trash method is not available.",
            )]);
        }
        let [Value::UnixFd(index)] = call.body.as_slice() else {
            return Some(vec![Message::error_to(
                call,
                INVALID_ARGS,
                "TrashFile needs one file descriptor.",
            )]);
        };
        let descriptor = match call.unix_fd(*index) {
            Ok(descriptor) => descriptor,
            Err(error) if error.downcast_ref::<std::io::Error>().is_some() => {
                return Some(vec![Message::reply_to(call, vec![Value::Uint32(0)])]);
            }
            Err(_) => {
                return Some(vec![Message::error_to(
                    call,
                    INVALID_ARGS,
                    "The file descriptor does not refer to a descriptor in this message.",
                )])
            }
        };
        let Some(owner) = call.sender.as_deref().filter(|owner| unique_owner(owner)) else {
            return Some(vec![Message::error_to(
                call,
                INVALID_ARGS,
                "The message bus did not identify the sender.",
            )]);
        };
        if call.serial == 0
            || self
                .pending
                .values()
                .any(|p| p.owner == owner && p.serial == call.serial)
        {
            return Some(vec![Message::error_to(
                call,
                INVALID_ARGS,
                "This call cannot be identified separately from another pending call.",
            )]);
        }
        let failure = || vec![Message::reply_to(call, vec![Value::Uint32(0)])];
        let Some(caller_pid) = caller_pid.filter(|pid| *pid != 0) else {
            return Some(failure());
        };
        if !self.connected || self.pending.len() >= WORKERS {
            return Some(failure());
        }
        let Some(next) = self.next_operation.checked_add(1) else {
            return Some(failure());
        };
        let Some(permit) = CounterPermit::acquire(shared_workers, WORKERS) else {
            return Some(failure());
        };
        let operation = self.next_operation;
        self.next_operation = next;
        let control = Arc::new(worker::Control::new());
        self.pending.insert(
            operation,
            Pending {
                owner: owner.to_owned(),
                serial: call.serial,
                reply: call
                    .expects_reply()
                    .then(|| Message::reply_to(call, Vec::new())),
                control: control.clone(),
                retained: None,
                worker: None,
            },
        );
        let work = Work {
            operation,
            input: worker::Input {
                operation,
                caller_pid,
                descriptor,
            },
            control,
            runner: self.runner.clone(),
            answers: self.answers.clone(),
            permit,
        };
        #[cfg(test)]
        if let Some(manual) = &self.manual {
            manual.lock().unwrap().push_back(work);
            return Some(Vec::new());
        }
        match std::thread::Builder::new()
            .name("portal-trash".into())
            .spawn(move || work.run())
        {
            Ok(worker) => self.pending.get_mut(&operation).unwrap().worker = Some(worker),
            Err(_) => {
                self.pending.remove(&operation);
                return Some(failure());
            }
        }
        Some(Vec::new())
    }

    pub fn poll(&mut self) -> Vec<Message> {
        let mut replies = Vec::new();
        while let Ok(answer) = self.arrived.try_recv() {
            let Some(mut pending) = self.pending.remove(&answer.operation) else {
                continue;
            };
            if pending.retained.is_some() {
                self.pending.insert(answer.operation, pending);
                continue;
            }
            // Receiving the terminal answer proves no callback still needs
            // the dispatcher. Work::run only returns after sending it.
            if let Some(worker) = pending.worker.take() {
                let _ = worker.join();
            }
            if self.connected {
                if let Some(mut reply) = pending.reply.take() {
                    reply.body = vec![Value::Uint32(answer.settlement.outcome.result())];
                    replies.push(reply);
                }
            }
            if !answer.settlement.accounted || answer.settlement.outcome.needs_retention() {
                pending.reply = None;
                let operation = answer.operation;
                pending.retained = Some(answer);
                self.pending.insert(operation, pending);
            }
        }
        replies
    }

    /// Disconnect withdraws only preparing work. A committing transaction
    /// still settles, sends Finish, and keeps its slot until it is drained.
    pub fn sender_disconnected(&mut self, owner: &str) {
        for pending in self.pending.values_mut().filter(|p| p.owner == owner) {
            pending.reply = None;
            pending.control.cancel();
        }
    }

    pub fn disconnect(&mut self) {
        self.connected = false;
        for pending in self.pending.values_mut() {
            pending.reply = None;
            pending.control.cancel();
        }
    }

    pub fn wait_duration(&self) -> Option<Duration> {
        self.pending
            .values()
            .any(|p| p.retained.is_none())
            .then_some(PENDING_POLL)
    }

    #[cfg(test)]
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn retained_count(&self) -> usize {
        self.pending
            .values()
            .filter(|p| p.retained.is_some())
            .count()
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.disconnect();
        // Drop joins workers without draining answers because the bounded channel capacity matches
        // the max slot count, preventing send deadlock.
        for pending in self.pending.values_mut() {
            if let Some(worker) = pending.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

fn unique_owner(owner: &str) -> bool {
    crate::dbus_endpoint::dotted_unique_sender(owner, 255)
}
