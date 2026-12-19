//! Public Email request lifecycle. The executor must obtain generation policy
//! and verified consumer evidence; this adapter grants neither by itself.

use super::{
    messages::Notice,
    publication::{Fence, PreparationEnd},
    Input, INTERFACE, VERSION,
};
use crate::{
    dbus::*,
    portal_dbus::{self as portal, HandleSet},
    service_identity::{AuthenticatedCaller, PendingCaller},
};
use seeddesk_core::service_principal::DelegatedProcessIdentity;
use seeddesk_locale::Language;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    thread,
};

pub const INTROSPECTION: &str = r#"<interface name="org.freedesktop.portal.Email"><method name="ComposeEmail"><arg type="s" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method><property name="version" type="u" access="read"/></interface>"#;
// These are helper work limits, not generation-wide admission or a session
// attachment quota. The generation must separately admit its pending work.
const MAX_PENDING: usize = 8;
const MAX_WORKERS: usize = 16;

pub struct Owner(OwnerProof);

enum OwnerProof {
    Original(Box<AuthenticatedCaller>),
    #[cfg(any(test, feature = "test-support"))]
    Fixture {
        sender: String,
        process: DelegatedProcessIdentity,
    },
}

impl Owner {
    #[cfg(any(test, feature = "test-support"))]
    pub fn fixture(sender: &str, process: DelegatedProcessIdentity) -> Self {
        Self(OwnerProof::Fixture {
            sender: sender.into(),
            process,
        })
    }

    pub fn sender(&self) -> &str {
        match &self.0 {
            OwnerProof::Original(caller) => caller.unique_sender(),
            #[cfg(any(test, feature = "test-support"))]
            OwnerProof::Fixture { sender, .. } => sender,
        }
    }

    pub fn process(&self) -> DelegatedProcessIdentity {
        match &self.0 {
            OwnerProof::Original(caller) => caller.process(),
            #[cfg(any(test, feature = "test-support"))]
            OwnerProof::Fixture { process, .. } => *process,
        }
    }

    pub fn bus_process(&self) -> DelegatedProcessIdentity {
        match &self.0 {
            OwnerProof::Original(caller) => caller.bus_process(),
            #[cfg(any(test, feature = "test-support"))]
            OwnerProof::Fixture { process, .. } => *process,
        }
    }

    /// Retain the original daemon and caller pidfds for the entire operation.
    /// The executor must repeat this immediately before authority-bearing work;
    /// the public adapter also cancels its fence on unique-owner or bus loss.
    pub fn revalidate(&self) -> anyhow::Result<()> {
        match &self.0 {
            OwnerProof::Original(caller) => caller.revalidate(),
            #[cfg(any(test, feature = "test-support"))]
            OwnerProof::Fixture { .. } => Ok(()),
        }
    }
}

enum PendingOwner {
    Original {
        caller: PendingCaller,
        bus: PathBuf,
    },
    #[cfg(test)]
    Fixture {
        sender: String,
        process: DelegatedProcessIdentity,
    },
}

impl PendingOwner {
    fn sender(&self) -> &str {
        match self {
            Self::Original { caller, .. } => caller.unique_sender(),
            #[cfg(test)]
            Self::Fixture { sender, .. } => sender,
        }
    }

    fn authenticate(self) -> anyhow::Result<Owner> {
        match self {
            Self::Original { caller, bus } => {
                // Only the worker opens/query-authenticates the private bus.
                // A replacement daemon at this path cannot replace the pinned
                // original socket peer captured by the dispatch thread.
                // SAFETY: getuid only reads this helper's account identity.
                let uid = unsafe { libc::getuid() };
                let mut query =
                    seeddesk_core::socket_end::EndOnDrop::new(Connection::open(&bus, uid)?);
                Ok(Owner(OwnerProof::Original(Box::new(
                    caller.authenticate(&mut query)?,
                ))))
            }
            #[cfg(test)]
            Self::Fixture { sender, process } => {
                process.validate()?;
                Ok(Owner(OwnerProof::Fixture { sender, process }))
            }
        }
    }
}

pub trait Executor: Send + Sync {
    /// Worker authenticates the captured private bus and unique sender (never public options or
    /// numeric PID); the generation re-verifies broker instance/helper/origin/parent and handler at
    /// each commitment.
    /// Publish via the fence's unique ticket only after transferring files/grants to consumer
    /// custody; errors must never release custody due to caller or connection loss.
    fn compose(&self, input: Input, owner: &Owner, handle: &str, fence: &Fence) -> Notice;
}

struct Pending {
    owner: String,
    fence: Fence,
}

struct Answer {
    handle: String,
    fence: Fence,
    notice: Notice,
    _permit: portal::CounterPermit,
}

struct Work {
    input: Option<Input>,
    owner: Option<PendingOwner>,
    handle: String,
    fence: Fence,
    executor: Arc<dyn Executor>,
    tx: Sender<Answer>,
    permit: Option<portal::CounterPermit>,
}

impl Work {
    fn run(mut self) {
        if self.fence.closed() {
            self.complete(Notice::Cancelled);
            return;
        }
        let input = self.input.take().expect("one Email worker input");
        let owner = match self
            .owner
            .take()
            .expect("one Email worker owner")
            .authenticate()
        {
            Ok(owner) if !self.fence.closed() && owner.revalidate().is_ok() => owner,
            _ => {
                self.complete(Notice::HandoffFailed);
                return;
            }
        };
        let notice = self
            .executor
            .compose(input, &owner, &self.handle, &self.fence);
        self.complete(notice);
    }

    fn complete(&mut self, notice: Notice) {
        let Some(permit) = self.permit.take() else {
            return;
        };
        let end = if matches!(notice, Notice::Cancelled) {
            PreparationEnd::UserCancelled
        } else {
            PreparationEnd::Failed
        };
        // An executor that did no publication cannot produce success by
        // returning a success-looking notice. A dropped ticket already records
        // uncertainty and this preparation fallback cannot replace it.
        let preparation_only = self.fence.finish_preparation(end);
        let notice = if preparation_only
            && matches!(
                notice,
                Notice::HandoffRequested | Notice::HandoffUnconfirmed
            ) {
            Notice::HandoffFailed
        } else {
            notice
        };
        let _ = self.tx.send(Answer {
            handle: self.handle.clone(),
            fence: self.fence.clone(),
            notice,
            _permit: permit,
        });
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        // Executor unwinding or an abandoned scheduled work item must still
        // finish the public request. A published ticket's uncertainty remains.
        self.complete(Notice::HandoffFailed);
    }
}

pub struct Service {
    locale: Option<seeddesk_locale::presentation::Session>,
    executor: Arc<dyn Executor>,
    pending: BTreeMap<String, Pending>,
    workers: Arc<AtomicUsize>,
    tx: Sender<Answer>,
    rx: Receiver<Answer>,
}

impl Service {
    pub fn for_policy(
        policy: super::super::PolicyEndpoint,
        documents: Option<crate::portal_documents::DocumentEndpoint>,
    ) -> Self {
        let path = policy.path().to_path_buf();
        let mut service = Self::new(Arc::new(super::native::Native::new(policy, documents)));
        service.locale = Some(seeddesk_locale::presentation::Session::new(
            seeddesk_core::clock::behaviour(),
            move || {
                let body = serde_json::to_vec(&seeddesk_locale::Request {
                    service: "locale".into(),
                    version: 1,
                    change: None,
                })
                .ok()?;
                let answer = seeddesk_core::desktop_service::call(
                    &path,
                    &body,
                    None,
                    None,
                    std::time::Duration::from_secs(4),
                )
                .ok()?;
                seeddesk_locale::presentation::decode_preferences(&answer)
            },
        ));
        service
    }

    /// Properties and Close do not need caller capture. A composition method
    /// on this path is refused: only the original Connection can supply it.
    pub fn handle_without_caller(
        &mut self,
        call: &Message,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
        language: Language,
    ) -> Option<Vec<Message>> {
        self.handle_with(call, || None, used, external, language, |_| Err(()))
    }

    pub fn new(executor: Arc<dyn Executor>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            locale: None,
            executor,
            pending: BTreeMap::new(),
            workers: Arc::new(AtomicUsize::new(0)),
            tx,
            rx,
        }
    }

    pub fn active(&self) -> bool {
        !self.pending.is_empty() || self.workers.load(Ordering::Acquire) != 0
    }

    pub fn disconnected(&mut self, owner: Option<&str>) {
        self.pending.retain(|_, pending| {
            if owner.is_none_or(|owner| owner == pending.owner) {
                pending.fence.close();
                false
            } else {
                true
            }
        });
    }

    pub fn handle_from(
        &mut self,
        call: &Message,
        service: &Connection,
        bus: &Path,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
        language: Language,
    ) -> Option<Vec<Message>> {
        self.handle_with(
            call,
            || {
                PendingCaller::capture(service, call)
                    .ok()
                    .map(|caller| PendingOwner::Original {
                        caller,
                        bus: bus.to_path_buf(),
                    })
            },
            used,
            external,
            language,
            |work| {
                thread::Builder::new()
                    .name("seeddesk-email-compose".into())
                    .spawn(move || work.run())
                    .map(|_| ())
                    .map_err(|_| ())
            },
        )
    }

    fn handle_with(
        &mut self,
        call: &Message,
        caller: impl FnOnce() -> Option<PendingOwner>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
        language: Language,
        start: impl FnOnce(Work) -> Result<(), ()>,
    ) -> Option<Vec<Message>> {
        if call.kind != MessageKind::MethodCall {
            return None;
        }
        let path = call.path.as_deref()?;
        if let Some(owner) = self.pending.get(path).map(|pending| pending.owner.clone()) {
            let not_owner = word(Notice::InvalidRequest, language);
            return Some(vec![portal::dispatch_owned_request(
                call,
                &owner,
                &not_owner,
                portal::RequestArgsCheck::AllEmptyAndNoFdsElseUnknown,
                portal::REQUEST_INTROSPECTION,
                || {
                    self.pending.remove(path).unwrap().fence.close();
                },
            )]);
        }
        if path != portal::PORTAL_PATH {
            return None;
        }
        if (call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll"))
            && call.body.first().and_then(Value::as_str) == Some(INTERFACE)
        {
            let detail = word(Notice::InvalidRequest, language);
            return Some(vec![portal::answer_static_properties(
                call,
                &[("version", Value::Uint32(VERSION))],
                &portal::StaticProperties {
                    unknown_property: &detail,
                    invalid_args_error: portal::UNKNOWN_PROPERTY,
                    invalid_args_message: &detail,
                    reject_fds_message: Some(&detail),
                    read_only_message: None,
                },
            )]);
        }
        if call.interface.as_deref() != Some(INTERFACE) {
            return None;
        }
        Some(vec![
            self.begin(call, caller, used, external, language, start)
        ])
    }

    fn begin(
        &mut self,
        call: &Message,
        caller: impl FnOnce() -> Option<PendingOwner>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
        language: Language,
        start: impl FnOnce(Work) -> Result<(), ()>,
    ) -> Message {
        if call.member.as_deref() != Some("ComposeEmail") {
            return portal::unknown_method(call);
        }
        let Some(sender) = call
            .sender
            .as_deref()
            .filter(|s| s.starts_with(':') && s.len() <= 128)
        else {
            return refused(call, Notice::InvalidRequest, language);
        };
        let Ok(input) = super::parse(call) else {
            return portal::invalid(call, &word(Notice::InvalidRequest, language));
        };
        let handle = portal::handle_path(portal::REQUEST_PREFIX, sender, &input.handle_token);
        if used.contains(&handle) || external.contains(&handle) || self.pending.len() >= MAX_PENDING
        {
            return refused(call, Notice::Unavailable, language);
        }
        let Some(permit) = portal::CounterPermit::acquire(&self.workers, MAX_WORKERS) else {
            return refused(call, Notice::Unavailable, language);
        };
        let Some(owner) = caller().filter(|owner| owner.sender() == sender) else {
            return refused(call, Notice::InvalidRequest, language);
        };
        let fence = Fence::default();
        let work = Work {
            input: Some(input),
            owner: Some(owner),
            handle: handle.clone(),
            fence: fence.clone(),
            executor: self.executor.clone(),
            tx: self.tx.clone(),
            permit: Some(permit),
        };
        if start(work).is_err() {
            fence.close();
            return refused(call, Notice::Unavailable, language);
        }
        used.insert(handle.clone());
        self.pending.insert(
            handle.clone(),
            Pending {
                owner: sender.into(),
                fence,
            },
        );
        Message::reply_to(call, vec![Value::ObjectPath(handle)])
    }

    pub fn poll(&mut self, language: Language) -> Vec<Message> {
        let language = if self.active() {
            if let Some(locale) = &mut self.locale {
                locale.poll(seeddesk_core::clock::behaviour());
                seeddesk_locale::presentation::preferences().language
            } else {
                language
            }
        } else {
            language
        };
        let mut replies = Vec::new();
        while let Ok(answer) = self.rx.try_recv() {
            if !self
                .pending
                .get(&answer.handle)
                .is_some_and(|pending| pending.fence.same_operation(&answer.fence))
            {
                // Start failure did not export/reserve a public handle. Its
                // late answer must not consume a later successful attempt at
                // that path, or inspect/complete the later attempt's fence.
                continue;
            }
            let Some(pending) = self.pending.remove(&answer.handle) else {
                continue;
            };
            let Some(code) = pending.fence.take_response() else {
                continue;
            };
            let results = if code == 2 {
                let notice = match pending.fence.delivery_result() {
                    Some(super::publication::Result::Unconfirmed) => Notice::HandoffUnconfirmed,
                    _ => answer.notice,
                };
                portal::dictionary(vec![("error", Value::Str(word(notice, language)))])
            } else {
                portal::empty_dictionary()
            };
            replies.push(portal::response_signal(
                &answer.handle,
                &pending.owner,
                code,
                results,
            ));
        }
        replies
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.disconnected(None);
    }
}

fn word(notice: Notice, language: Language) -> String {
    notice
        .owned()
        .render(language)
        .expect("validated Email catalog")
}
fn refused(call: &Message, notice: Notice, language: Language) -> Message {
    portal::not_allowed(call, &word(notice, language))
}

#[cfg(test)]
#[path = "email_service_tests.rs"]
mod tests;
