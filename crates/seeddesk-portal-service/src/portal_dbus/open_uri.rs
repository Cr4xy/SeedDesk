//! Public OpenURI v5. No filesystem, association lookup or policy wait runs
//! on the D-Bus dispatcher. A worker owns one received FD until handoff ends.
use super::*;
use crate::portal_documents::open_resource;
use seeddesk_core::resource_choice::{
    self as wire, PortalCall, PortalOperation, PortalReply, Resource,
};
use seeddesk_tool_sandbox::file_type;
use std::os::{fd::AsFd, unix::ffi::OsStrExt};

pub const INTERFACE: &str = "org.freedesktop.portal.OpenURI";
pub const VERSION: u32 = 5;
pub const INTROSPECTION: &str = r#"<interface name="org.freedesktop.portal.OpenURI">
<method name="OpenURI"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
<method name="OpenFile"><arg type="s" direction="in"/><arg type="h" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
<method name="OpenDirectory"><arg type="s" direction="in"/><arg type="h" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
<method name="SchemeSupported"><arg type="s" direction="in"/><arg type="a{sv}" direction="in"/><arg type="b" direction="out"/></method>
<property name="version" type="u" access="read"/></interface>"#;

struct Pending {
    owner: String,
    cancelled: Arc<AtomicBool>,
    call: Option<Message>,
}
enum Input {
    Uri(Vec<u8>),
    File {
        pid: u32,
        descriptor: OwnedFd,
        reveal: bool,
        remember_file: bool,
    },
    Scheme(String),
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Opened,
    Cancelled,
    /// The handoff may have reached the program, but no receipt confirmed it.
    Unconfirmed,
    Supported(bool),
}
const UNCONFIRMED: &str = "The resource handoff is unconfirmed; it may already be open. The default application was not changed.";
/// One original caller's credential-bearing policy exchange: OpenURI relays
/// its bus-authenticated PID, the Email portal its pinned caller process.
pub(super) type Exchange<'a> =
    dyn Fn(&PortalCall, Duration, &AtomicBool) -> Result<PortalReply, String> + 'a;
struct Answer {
    key: String,
    reply: Result<Outcome, String>,
    _permit: CounterPermit,
}
pub struct Service {
    policy: PolicyEndpoint,
    documents: Option<DocumentEndpoint>,
    pending: BTreeMap<String, Pending>,
    workers: Arc<AtomicUsize>,
    tx: Sender<Answer>,
    rx: Receiver<Answer>,
}
impl Service {
    pub fn new(policy: PolicyEndpoint, documents: Option<DocumentEndpoint>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            policy,
            documents,
            pending: BTreeMap::new(),
            workers: Arc::new(AtomicUsize::new(0)),
            tx,
            rx,
        }
    }
    pub fn active(&self) -> bool {
        self.workers.load(Ordering::Acquire) > 0 || !self.pending.is_empty()
    }
    #[cfg(test)]
    fn paths(&self) -> BTreeSet<String> {
        self.pending
            .iter()
            .filter(|(_, pending)| pending.call.is_none())
            .map(|(path, _)| path.clone())
            .collect()
    }
    pub fn disconnected(&mut self, owner: Option<&str>) {
        self.pending.retain(|_, p| {
            if owner.is_none_or(|owner| p.owner == owner) {
                p.cancelled.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
    }
    pub fn handle(
        &mut self,
        call: &Message,
        pid: Option<u32>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
    ) -> Option<Vec<Message>> {
        let path = call.path.as_deref()?;
        if self.pending.get(path).is_some_and(|p| p.call.is_none()) {
            let owner = self.pending[path].owner.clone();
            return Some(vec![dispatch_owned_request(
                call,
                &owner,
                "This request belongs to another application.",
                RequestArgsCheck::CloseEmptyBodyElseUnknown,
                REQUEST_INTROSPECTION,
                || {
                    self.pending
                        .remove(path)
                        .unwrap()
                        .cancelled
                        .store(true, Ordering::Release);
                },
            )]);
        }
        if path == PORTAL_PATH
            && (call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll"))
            && call.body.first().and_then(Value::as_str) == Some(INTERFACE)
        {
            return Some(vec![answer_static_properties(
                call,
                &[("version", Value::Uint32(VERSION))],
                &StaticProperties::unknown_for_all("That OpenURI property is unavailable."),
            )]);
        }
        if path != PORTAL_PATH || call.interface.as_deref() != Some(INTERFACE) {
            return None;
        }
        Some(
            self.method(call, pid, used, external)
                .unwrap_or_else(|e| vec![e]),
        )
    }
    #[allow(clippy::result_large_err)]
    fn method(
        &mut self,
        call: &Message,
        pid: Option<u32>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
    ) -> Result<Vec<Message>, Message> {
        let owner = call
            .sender
            .as_deref()
            .filter(|s| s.starts_with(':') && s.len() <= 128)
            .ok_or_else(|| not_allowed(call, "The application caller could not be identified."))?;
        let pid = pid.filter(|pid| *pid != 0).ok_or_else(|| {
            not_allowed(call, "The bus could not identify the application process.")
        })?;
        let member = call.member.as_deref().unwrap_or_default();
        let expected = match member {
            "OpenURI" => "ssa{sv}",
            "OpenFile" | "OpenDirectory" => "sha{sv}",
            "SchemeSupported" => "sa{sv}",
            _ => return Err(unknown_method(call)),
        };
        if !has_signature(call, expected) {
            return Err(invalid(call, "The resource request has invalid arguments."));
        }
        let options = exact_dictionary(call.body.last())
            .filter(|o| matches!(o,Value::Array{items,..} if items.len()<=16))
            .ok_or_else(|| invalid(call, "The resource options are invalid."))?;
        let scheme = member == "SchemeSupported";
        let reveal = member == "OpenDirectory";
        let input = if scheme {
            let value = call.body[0].as_str().unwrap();
            if !wire::valid_scheme(value) || call.unix_fd_count() != 0 {
                return Err(invalid(call, "The URI scheme is invalid."));
            }
            Input::Scheme(value.to_ascii_lowercase())
        } else {
            let parent = call.body[0].as_str().unwrap();
            if parent.len() > 512 || parent.chars().any(char::is_control) {
                return Err(invalid(call, "The parent window identifier is invalid."));
            }
            if member == "OpenURI" {
                let uri = call.body[1].as_str().unwrap().as_bytes();
                if !matches!(wire::uri_scheme(uri),Some(s) if !s.eq_ignore_ascii_case("file"))
                    || call.unix_fd_count() != 0
                {
                    return Err(invalid(
                        call,
                        "Use OpenFile to open local files, and a valid URI for links.",
                    ));
                }
                Input::Uri(uri.to_vec())
            } else {
                let Value::UnixFd(index) = call.body[1] else {
                    unreachable!()
                };
                if call.unix_fd_count() != 1 {
                    return Err(invalid(call, "Pass exactly one file descriptor."));
                }
                let descriptor = call
                    .unix_fd(index)
                    .map_err(|_| invalid(call, "The file descriptor is invalid."))?;
                // Only the session's own opener sets this, for a file the
                // person opened; it is honoured for unconfined callers alone.
                let remember_file = member == "OpenFile"
                    && option_bool(options, REMEMBER_FILE_OPTION, false)
                        .map_err(|_| invalid(call, "The remember option must be true or false."))?;
                Input::File {
                    pid,
                    descriptor,
                    reveal,
                    remember_file,
                }
            }
        };
        let ask = if !scheme && !reveal {
            option_bool(options, "ask", false)
                .map_err(|_| invalid(call, "The ask option must be true or false."))?
        } else {
            false
        };
        let writable = if !scheme && !reveal {
            option_bool(options, "writable", false)
                .map_err(|_| invalid(call, "The writable option must be true or false."))?
        } else {
            false
        };
        let activation = match if scheme {
            None
        } else {
            options.entry("activation_token")
        } {
            None => None,
            Some(Value::Str(s))
                if seeddesk_desktop_applications::resource_open::valid_activation(Some(s)) =>
            {
                Some(s.clone())
            }
            _ => return Err(invalid(call, "The activation token is invalid.")),
        };
        let key = if scheme {
            format!("query_{}", uuid::Uuid::new_v4().simple())
        } else {
            let token = option_token(options, "handle_token")
                .map_err(|_| invalid(call, "The request token is invalid."))?;
            let path = handle_path(REQUEST_PREFIX, owner, &token);
            if used.contains(&path) || external.contains(&path) {
                return Err(not_allowed(call, "That request token is already used."));
            }
            path
        };
        if self.pending.len() >= wire::MAX_PENDING {
            return Err(not_allowed(call, "Too many resource requests are waiting."));
        }
        let permit = CounterPermit::acquire(&self.workers, 2 * wire::MAX_PENDING)
            .ok_or_else(|| not_allowed(call, "Too many resource workers are still finishing."))?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let policy = self.policy.clone();
        let documents = self.documents.clone();
        let tx = self.tx.clone();
        let worker_key = key.clone();
        let cancel = cancelled.clone();
        thread::Builder::new()
            .name("seeddesk-open-uri".into())
            .spawn(move || {
                let send = |call: &PortalCall, timeout, cancel: &AtomicBool| {
                    exchange(&policy, pid, call, timeout, cancel)
                };
                let reply = serve(
                    &send,
                    documents.as_ref(),
                    &worker_key,
                    input,
                    ask,
                    writable,
                    activation,
                    &cancel,
                );
                let _ = tx.send(Answer {
                    key: worker_key,
                    reply,
                    _permit: permit,
                });
            })
            .map_err(|_| not_allowed(call, "The resource worker could not be started."))?;
        self.pending.insert(
            key.clone(),
            Pending {
                owner: owner.into(),
                cancelled,
                call: scheme.then(|| call.clone()),
            },
        );
        if scheme {
            Ok(Vec::new())
        } else {
            used.insert(key.clone());
            Ok(vec![Message::reply_to(call, vec![Value::ObjectPath(key)])])
        }
    }
    pub fn poll(&mut self) -> Vec<Message> {
        let mut messages = Vec::new();
        while let Ok(answer) = self.rx.try_recv() {
            let Some(p) = self.pending.remove(&answer.key) else {
                continue;
            };
            if p.cancelled.load(Ordering::Acquire) {
                continue;
            }
            if let Some(call) = p.call {
                messages.push(match answer.reply {
                    Ok(Outcome::Supported(supported)) => {
                        Message::reply_to(&call, vec![Value::Bool(supported)])
                    }
                    Err(reason) => not_allowed(&call, &reason),
                    _ => not_allowed(&call, "The desktop could not check that URI scheme."),
                });
            } else {
                let (code, results) = match answer.reply {
                    Ok(Outcome::Opened) => (RESPONSE_SUCCESS, empty_dictionary()),
                    Ok(Outcome::Cancelled) => (RESPONSE_CANCELLED, empty_dictionary()),
                    Ok(Outcome::Unconfirmed) => (
                        RESPONSE_OTHER,
                        dictionary(vec![("error", Value::Str(UNCONFIRMED.into()))]),
                    ),
                    Err(reason) => (
                        RESPONSE_OTHER,
                        dictionary(vec![("error", Value::Str(reason))]),
                    ),
                    _ => (RESPONSE_OTHER, empty_dictionary()),
                };
                messages.push(response_signal(&answer.key, &p.owner, code, results));
            }
        }
        messages
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.disconnected(None);
    }
}

fn exchange(
    policy: &PolicyEndpoint,
    pid: u32,
    call: &PortalCall,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<PortalReply, String> {
    let body = serde_json::to_vec(call).map_err(|e| e.to_string())?;
    let reply =
        desktop_service::call_cancellable(policy.path(), &body, None, Some(pid), timeout, cancel)
            .map_err(|e| e.to_string())?;
    serde_json::from_slice(&reply).map_err(|e| e.to_string())
}

trait HandoffGrant {
    fn preserve(&mut self);
}
impl HandoffGrant for PreparedSelection {
    fn preserve(&mut self) {
        self.commit();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Handoff {
    Confirmed,
    Cancelled,
    Unconfirmed,
}
impl Handoff {
    fn confirmed(cancel: &AtomicBool) -> Self {
        if cancel.load(Ordering::Acquire) {
            Self::Cancelled
        } else {
            Self::Confirmed
        }
    }
}

/// Only `Confirmed` authorizes persistence. Once a send may have published a
/// consumer launch, preserve its exact grant before any further fallible
/// work. Recovery queries cannot publish another launch.
fn handoff_with_receipt(
    cancel: &AtomicBool,
    mut grant: Option<&mut dyn HandoffGrant>,
    mut send: impl FnMut(bool, Duration, &AtomicBool) -> Result<PortalReply, String>,
) -> Result<Handoff, String> {
    if cancel.load(Ordering::Acquire) {
        return Ok(Handoff::Cancelled);
    }
    match send(false, Duration::from_secs(20), cancel) {
        Ok(PortalReply::HandedOff { .. }) => {
            if let Some(grant) = grant.as_mut() {
                grant.preserve();
            }
            return Ok(Handoff::confirmed(cancel));
        }
        // Only the first definite pre-dispatch refusal permits rollback.
        Ok(PortalReply::Unavailable { reason }) => return Err(reason),
        _ => {}
    }
    if let Some(grant) = grant.as_mut() {
        grant.preserve();
    }
    // Ignore cancellation only for these bounded read-only receipt probes.
    // Close, a lost owner or a replaced generation may have retired a receipt;
    // none proves that the first send did not already publish the capability.
    let recovery = AtomicBool::new(false);
    for _ in 0..2 {
        if matches!(
            send(true, Duration::from_secs(5), &recovery),
            Ok(PortalReply::HandedOff { .. })
        ) {
            return Ok(Handoff::confirmed(cancel));
        }
    }
    Ok(Handoff::Unconfirmed)
}

/// One request's worker. Anything but an opened resource is retired at the
/// policy, bound to the same original caller, before the answer is sent.
#[allow(clippy::too_many_arguments)]
fn serve(
    send: &Exchange,
    documents: Option<&DocumentEndpoint>,
    handle: &str,
    input: Input,
    ask: bool,
    writable: bool,
    activation: Option<String>,
    cancel: &AtomicBool,
) -> Result<Outcome, String> {
    let scheme = matches!(input, Input::Scheme(_));
    let reply = run(
        send, documents, handle, input, ask, writable, activation, cancel,
    );
    if !scheme && !matches!(reply, Ok(Outcome::Opened)) {
        // Cleanup is idempotent and bound to the same original caller.
        // Closing a cancelled policy connection already withdraws a
        // held question; this also clears an answered Prepare record.
        let failure = match &reply {
            Err(reason) => Some(reason.as_str()),
            Ok(Outcome::Unconfirmed) => Some(UNCONFIRMED),
            _ => None,
        };
        let operation = match failure {
            Some(reason) if !cancel.load(Ordering::Acquire) => PortalOperation::Fail {
                reason: reason.chars().take(512).collect(),
            },
            _ => PortalOperation::Cancel,
        };
        let cleanup = PortalCall {
            service: wire::PORTAL_SERVICE.into(),
            version: wire::VERSION,
            handle: handle.into(),
            operation,
        };
        let _ = send(&cleanup, Duration::from_secs(10), &AtomicBool::new(false));
    }
    reply
}

/// Opens a link for its original caller using OpenURI's defaults, chooser, notices, and cleanup.
/// Also handles attachment-free Email portal drafts as `mailto:` links.
pub(super) fn open_link(
    send: &Exchange,
    handle: &str,
    uri: Vec<u8>,
    activation: Option<String>,
    cancel: &AtomicBool,
) -> Result<Outcome, String> {
    if !matches!(wire::uri_scheme(&uri), Some(s) if !s.eq_ignore_ascii_case("file")) {
        return Err("The link is invalid.".into());
    }
    serve(
        send,
        None,
        handle,
        Input::Uri(uri),
        false,
        false,
        activation,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn run(
    send: &Exchange,
    documents: Option<&DocumentEndpoint>,
    handle: &str,
    input: Input,
    ask: bool,
    writable: bool,
    activation: Option<String>,
    cancel: &AtomicBool,
) -> Result<Outcome, String> {
    let mut call = PortalCall {
        service: wire::PORTAL_SERVICE.into(),
        version: wire::VERSION,
        handle: handle.into(),
        operation: PortalOperation::Cancel,
    };
    if let Input::Scheme(scheme) = input {
        let default = seeddesk_desktop_applications::resource_open::association_default(&format!(
            "x-scheme-handler/{scheme}"
        ))?;
        call.operation = PortalOperation::SchemeSupported { scheme, default };
        return match send(&call, Duration::from_secs(20), cancel)? {
            PortalReply::Supported { supported } => Ok(Outcome::Supported(supported)),
            PortalReply::Unavailable { reason } => Err(reason),
            _ => Err("The desktop could not check that URI scheme.".into()),
        };
    }
    if cancel.load(Ordering::Acquire) {
        return Ok(Outcome::Cancelled);
    }
    // The relay authenticates the PID for every operation. Files additionally
    // prove the namespace/object relationship in the resolver below; a link
    // conveys no local path or document grant.
    let databases = file_type::Databases::of_this_process();
    let (held, resource, reveal, mime_type, remember_file) = match input {
        Input::Uri(uri) => {
            let mime = format!(
                "x-scheme-handler/{}",
                wire::uri_scheme(&uri).unwrap().to_ascii_lowercase()
            );
            (None, Resource::Uri { uri }, false, mime, false)
        }
        Input::File {
            pid,
            descriptor,
            reveal,
            remember_file,
        } => {
            let held = open_resource::resolve(documents, pid, descriptor, writable)
                .map_err(|e| e.to_string())?;
            let mime = if held.directory() {
                "inode/directory".into()
            } else if reveal {
                "application/octet-stream".into()
            } else {
                query_mime(
                    held.host_object(),
                    &held.path,
                    &databases,
                    &FILE_TYPE.within(file_type::PATIENCE),
                )?
            };
            let resource = Resource::File {
                path: held.path.as_os_str().as_bytes().to_vec(),
                directory: held.directory(),
            };
            (Some(held), resource, reveal, mime, remember_file)
        }
        Input::Scheme(_) => unreachable!(),
    };
    let caller = confined_caller(
        held.as_ref()
            .and_then(open_resource::OpenResource::confined_application),
        held.as_ref()
            .is_some_and(open_resource::OpenResource::directory),
        reveal,
    );
    let default = if reveal {
        None
    } else if let Some(application) = caller.as_deref() {
        // Only the person's own Always for this application and type opens
        // its file without a question. An unreadable record means asking.
        seeddesk_desktop_applications::resource_open::caller_default(application, &mime_type)
            .ok()
            .flatten()
    } else {
        seeddesk_desktop_applications::resource_open::association_default(&mime_type)?
    };
    let file = held.as_ref().is_some_and(|held| !held.directory()) && !reveal;
    let (runs_when_opened, default) = runs_when_opened(
        file,
        &mime_type,
        remember_file,
        caller.as_deref(),
        default,
        &databases,
    );
    // The file as it was when the question was asked is what a pick is
    // remembered for.
    let asked_about = held
        .as_ref()
        .filter(|_| remembers_file(remember_file, runs_when_opened, caller.as_deref()))
        .and_then(|held| file_identity(held.host_object()));
    call.operation = PortalOperation::Prepare {
        resource: resource.clone(),
        mime_type: mime_type.clone(),
        default,
        ask,
        writable,
        reveal,
        activation_token: activation,
        caller: caller.clone(),
        runs_when_opened,
        remember_file: asked_about.is_some(),
    };
    let (handler, persist) = match send(&call, portal::FILE_CHOOSER_POLICY_TIMEOUT, cancel)? {
        PortalReply::Selected { handler, persist } if handler.valid() => (handler, persist),
        PortalReply::Unavailable { reason } => return Err(reason),
        PortalReply::Cancelled => return Ok(Outcome::Cancelled),
        _ => return Err("The desktop returned an invalid application choice.".into()),
    };
    if cancel.load(Ordering::Acquire) {
        return Ok(Outcome::Cancelled);
    }
    let mut grant = match (held.as_ref(), handler.sandbox.as_deref()) {
        (Some(held), Some(application)) => Some(
            open_resource::grant(
                documents.ok_or(
                    "Document access is unavailable for the chosen sandboxed application.",
                )?,
                held,
                application,
            )
            .map_err(|e| e.to_string())?,
        ),
        _ => None,
    };
    if let Some(held) = held.as_ref() {
        held.revalidate().map_err(|e| e.to_string())?;
    }
    let launch_resource = if let Some(grant) = grant.as_ref() {
        Resource::Uri {
            uri: grant.uris[0].as_bytes().to_vec(),
        }
    } else {
        resource
    };
    call.operation = PortalOperation::Handoff {
        resource: launch_resource.clone(),
    };
    let mut receipt = call.clone();
    receipt.operation = PortalOperation::HandoffReceipt {
        resource: launch_resource,
    };
    match handoff_with_receipt(
        cancel,
        grant.as_mut().map(|grant| grant as &mut dyn HandoffGrant),
        |receipt_only, timeout, cancellation| {
            send(
                if receipt_only { &receipt } else { &call },
                timeout,
                cancellation,
            )
        },
    )? {
        Handoff::Confirmed => {}
        Handoff::Cancelled => return Ok(Outcome::Cancelled),
        Handoff::Unconfirmed => return Ok(Outcome::Unconfirmed),
    }
    if cancel.load(Ordering::Acquire) {
        return Ok(Outcome::Cancelled);
    }
    // Persist Always only after a confirmed launch handoff (never on list, selection, validation,
    // or refused/uncertain handoff).
    // For a confined caller, scope it to that application and MIME type, never as the shared
    // default.
    let saved = match (persist, caller.as_deref()) {
        (false, _) => Ok(()),
        (true, Some(application)) => keep_callers_always(&handler, &databases, || {
            seeddesk_desktop_applications::resource_open::save_caller_default(
                application,
                &mime_type,
                &handler,
            )
        }),
        (true, None) => {
            seeddesk_desktop_applications::resource_open::save_default(&mime_type, &handler)
        }
    };
    // The person's pick for a file they opened is kept for that file alone,
    // once it has really been handed to the program they picked.
    let kept = match (held.as_ref(), asked_about.as_ref()) {
        (Some(held), Some(asked_about)) => keep_pick(
            &held.path,
            asked_about,
            file_identity(held.host_object()),
            &handler,
            seeddesk_desktop_applications::file_programs::remember,
        ),
        _ => Ok(()),
    };
    call.operation = PortalOperation::Complete {
        saved: persist && saved.is_ok(),
        warning: saved
            .err()
            .or(kept.err())
            .map(|reason| reason.chars().take(512).collect()),
    };
    match send(&call, Duration::from_secs(20), cancel)? {
        PortalReply::Accepted => Ok(Outcome::Opened),
        PortalReply::Unavailable { reason } => Err(reason),
        _ => Err("The desktop could not finish the application choice.".into()),
    }
}

/// The confined application whose own file this request opens, when it is
/// one. Links, folders and revealing an item keep the shared defaults, as do
/// requests from programs that run unconfined.
fn confined_caller(confined: Option<&str>, directory: bool, reveal: bool) -> Option<String> {
    confined
        .filter(|_| !directory && !reveal)
        .map(str::to_owned)
}

/// Returns whether opening `file` runs it (requiring a prompt) and the resulting default program.
/// For executable types or handlers, a confined caller's Always is dropped; an unconfined caller's
/// shared default stays named without auto-opening.
fn runs_when_opened(
    file: bool,
    mime_type: &str,
    remember_file: bool,
    caller: Option<&str>,
    default: Option<String>,
    databases: &file_type::Databases,
) -> (bool, Option<String>) {
    if !file {
        return (false, default);
    }
    if default
        .as_deref()
        .is_some_and(|program| file_type::program_runs_its_file(program, databases))
    {
        return (true, default.filter(|_| caller.is_none()));
    }
    let asked = caller.is_none() && remember_file;
    (
        asked || file_type::runs_when_opened(mime_type, databases),
        default,
    )
}

/// Keeps a confined caller's Always for `handler` with `save`, unless that
/// program runs its file: such an Always is never used, so none is kept.
fn keep_callers_always(
    handler: &wire::Handler,
    databases: &file_type::Databases,
    save: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if file_type::program_runs_its_file(&handler.association_id(), databases) {
        return Err(
            "Files opened with this program are always asked about, so the choice was not kept."
                .into(),
        );
    }
    save()
}

/// The option the session's own opener sets when the person opened a file:
/// what they pick for it is remembered for that one file.
const REMEMBER_FILE_OPTION: &str = "seeddesk_remember_file";

/// Whether a pick in this question is remembered for its file: only when the
/// session's opener asked, the file's usual program runs it, and the caller
/// runs unconfined. A confined application's request never is.
fn remembers_file(asked: bool, runs_when_opened: bool, caller: Option<&str>) -> bool {
    asked && runs_when_opened && caller.is_none()
}

fn file_identity(
    file: &std::fs::File,
) -> Option<seeddesk_desktop_applications::file_programs::FileIdentity> {
    file.metadata()
        .ok()
        .as_ref()
        .and_then(seeddesk_desktop_applications::file_programs::FileIdentity::of)
}

/// Keeps `handler` as the program for the file at `path`, when the file is
/// still the one the question was asked about. One that changed while the
/// question was open is not remembered, so it is asked about again.
fn keep_pick(
    path: &std::path::Path,
    asked_about: &seeddesk_desktop_applications::file_programs::FileIdentity,
    now: Option<seeddesk_desktop_applications::file_programs::FileIdentity>,
    handler: &wire::Handler,
    remember: impl FnOnce(
        &std::path::Path,
        &seeddesk_desktop_applications::file_programs::FileIdentity,
        &str,
    ) -> Result<(), String>,
) -> Result<(), String> {
    if now.as_ref() != Some(asked_about) {
        return Ok(());
    }
    remember(path, asked_about, &handler.association_id()).map_err(|reason| {
        format!("SeedDesk could not remember the program for this file ({reason}), so it will ask again the next time the file is opened.")
    })
}

const FILE_TYPE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.portal_file_type");

/// What kind of file the pinned `file` at `path` is, by the desktop's one
/// sandboxed file-type check, which sees it under its real name.
fn query_mime(
    file: &impl AsFd,
    path: &Path,
    databases: &file_type::Databases,
    bound: &impl seeddesk_wait::Bound,
) -> Result<String, String> {
    let mime = file_type::identify(file, path.file_name().unwrap_or_default(), databases, bound)
        .map_err(|failure| {
            format!("The file type could not be determined ({failure}). Try opening the file from an application that supports it.")
        })?;
    if !seeddesk_desktop_applications::resource_open::valid_mime_type(&mime) {
        return Err("The file type resolver returned an invalid type.".into());
    }
    Ok(mime.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};
    struct Lease {
        preserved: Rc<Cell<bool>>,
        rollbacks: Rc<Cell<u32>>,
    }
    impl HandoffGrant for Lease {
        fn preserve(&mut self) {
            self.preserved.set(true);
        }
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            if !self.preserved.get() {
                self.rollbacks.set(self.rollbacks.get() + 1);
            }
        }
    }
    fn lease() -> Lease {
        Lease {
            preserved: Rc::new(Cell::new(false)),
            rollbacks: Rc::new(Cell::new(0)),
        }
    }
    use crate::portal_dbus::contract_test_support::close_call;

    #[test]
    fn open_uri_handoff_receipt_recovery_refusal_and_cancellation_contracts() {
        // Recovery preserves grant before late receipt and never republishes.
        for first in [
            Err("lost transport reply".into()),
            Err("invalid reply JSON".into()),
            Ok(PortalReply::Accepted),
        ] {
            let cancel = AtomicBool::new(false);
            let mut lease = lease();
            let (preserved, rollbacks) = (lease.preserved.clone(), lease.rollbacks.clone());
            let (mut publications, mut probes) = (0, 0);
            let result = handoff_with_receipt(&cancel, Some(&mut lease), |receipt, _, _| {
                if !receipt {
                    publications += 1;
                    return first.clone();
                }
                assert!(preserved.get());
                probes += 1;
                if probes == 1 {
                    Err("receipt reply also late".into())
                } else {
                    Ok(PortalReply::HandedOff {
                        application: "Viewer".into(),
                    })
                }
            });
            assert_eq!(
                (result, publications, probes),
                (Ok(Handoff::Confirmed), 1, 2)
            );
            drop(lease);
            assert_eq!(rollbacks.get(), 0);
        }

        // Uncertain handoff after close preserves grant and never authorizes persistence.
        let cancel = AtomicBool::new(false);
        let mut lease = lease();
        let (preserved, rollbacks) = (lease.preserved.clone(), lease.rollbacks.clone());
        let mut sends = 0;
        let result = handoff_with_receipt(&cancel, Some(&mut lease), |receipt, _, cancellation| {
            sends += 1;
            if !receipt {
                assert_eq!(sends, 1);
                cancel.store(true, Ordering::Release);
                return Err("lost acknowledgement".into());
            }
            assert!(preserved.get());
            assert!(!cancellation.load(Ordering::Acquire));
            Ok(PortalReply::Unavailable {
                reason: "owner/record closed".into(),
            })
        });
        assert_eq!(result, Ok(Handoff::Unconfirmed));
        assert_eq!(sends, 3);
        drop(lease);
        assert_eq!(rollbacks.get(), 0);

        // Definite refusal and pre-send cancel keep rollback.
        for cancelled in [false, true] {
            let cancel = AtomicBool::new(cancelled);
            let mut lease = super::tests::lease();
            let rollbacks = lease.rollbacks.clone();
            let mut sends = 0;
            let result = handoff_with_receipt(&cancel, Some(&mut lease), |receipt, _, _| {
                assert!(!cancelled && !receipt);
                sends += 1;
                Ok(PortalReply::Unavailable {
                    reason: "refused before dispatch".into(),
                })
            });
            let expected = if cancelled {
                Ok(Handoff::Cancelled)
            } else {
                Err("refused before dispatch".into())
            };
            assert_eq!((result, sends), (expected, u32::from(!cancelled)));
            drop(lease);
            assert_eq!(rollbacks.get(), 1);
        }

        // Cancellation after confirmed receipt keeps grant without authorizing persistence.
        let cancel = AtomicBool::new(false);
        let mut lease = super::tests::lease();
        let rollbacks = lease.rollbacks.clone();
        let mut sends = 0;
        let result = handoff_with_receipt(&cancel, Some(&mut lease), |receipt, _, _| {
            sends += 1;
            if !receipt {
                return Err("reply lost after dispatch".into());
            }
            cancel.store(true, Ordering::Release);
            Ok(PortalReply::HandedOff {
                application: "Viewer".into(),
            })
        });
        assert_eq!((result, sends), (Ok(Handoff::Cancelled), 2));
        drop(lease);
        assert_eq!(rollbacks.get(), 0);
    }

    #[test]
    fn open_uri_file_program_remembering_and_confined_caller_contracts() {
        use seeddesk_desktop_applications::file_programs::FileIdentity;
        assert!(remembers_file(true, true, None));
        assert!(!remembers_file(false, true, None));
        assert!(!remembers_file(true, false, None));
        assert!(!remembers_file(true, true, Some("org.example.Sandboxed")));

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("setup.exe");
        seeddesk_atomic_file::write(&path, b"MZ").unwrap();
        let identity =
            |p: &std::path::Path| FileIdentity::of(&std::fs::metadata(p).unwrap()).unwrap();
        let asked_about = identity(&path);
        let mk_handler = |program: &str| wire::Handler {
            kind: wire::ProgramKind::Entry,
            program: program.into(),
            name: "Program".into(),
            detail: String::new(),
            claims: true,
            default: false,
            sandbox: None,
        };
        let handler = mk_handler("org.example.Wine");
        let mut kept = Vec::new();
        keep_pick(
            &path,
            &asked_about,
            Some(asked_about),
            &handler,
            |p, file, program| {
                kept.push((p.to_owned(), *file, program.to_owned()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            kept,
            [(
                path.clone(),
                asked_about,
                "org.example.Wine.desktop".to_owned()
            )]
        );

        seeddesk_atomic_file::write(&path, b"MZ changed").unwrap();
        keep_pick(
            &path,
            &asked_about,
            Some(identity(&path)),
            &handler,
            |_, _, _| panic!("a changed file is not remembered"),
        )
        .unwrap();
        keep_pick(&path, &asked_about, None, &handler, |_, _, _| {
            panic!("a file no longer there is not remembered")
        })
        .unwrap();
        let failed = keep_pick(
            &path,
            &asked_about,
            Some(asked_about),
            &handler,
            |_, _, _| Err("the disk is full".into()),
        )
        .unwrap_err();
        assert!(failed.contains("ask again"), "{failed}");

        let databases = file_type::Databases::new(None, Vec::new());
        let help = "application/winhlp";
        assert!(!file_type::runs_when_opened(help, &databases));
        let judged = |remember_file, caller, default: Option<&str>| {
            runs_when_opened(
                true,
                help,
                remember_file,
                caller,
                default.map(str::to_owned),
                &databases,
            )
        };
        let (runs, _) = judged(true, None, None);
        assert!(runs && remembers_file(true, runs, None));
        let viewer = "org.example.Viewer.desktop";
        assert_eq!(
            judged(false, None, Some(viewer)),
            (false, Some(viewer.to_owned()))
        );
        // A default that runs its file is asked about for an unconfined
        // caller too, and stays named.
        let wine_help = "wine-extension-hlp.desktop";
        assert_eq!(
            judged(false, None, Some(wine_help)),
            (true, Some(wine_help.to_owned()))
        );
        assert_eq!(
            judged(true, None, Some(wine_help)),
            (true, Some(wine_help.to_owned()))
        );
        assert!(remembers_file(true, true, None));
        assert_eq!(
            runs_when_opened(false, "inode/directory", true, None, None, &databases),
            (false, None)
        );
        let caller = Some("org.example.Sandboxed");
        assert_eq!(
            judged(false, caller, Some("wine-extension-hlp.desktop")),
            (true, None)
        );
        assert_eq!(
            judged(false, caller, Some(viewer)),
            (false, Some(viewer.to_owned()))
        );
        assert_eq!(judged(true, caller, None), (false, None));
        assert_eq!(
            keep_callers_always(&mk_handler("wine-extension-hlp"), &databases, || panic!("not saved")),
            Err("Files opened with this program are always asked about, so the choice was not kept.".to_owned())
        );
        let saved = Cell::new(false);
        keep_callers_always(&mk_handler("org.example.Viewer"), &databases, || {
            saved.set(true);
            Ok(())
        })
        .unwrap();
        assert!(saved.get());
        assert_eq!(confined_caller(caller, false, false).as_deref(), caller);
        assert_eq!(confined_caller(caller, true, false), None);
        assert_eq!(confined_caller(caller, false, true), None);
        assert_eq!(confined_caller(None, false, false), None);
    }

    fn call(member: &str, body: Vec<Value>) -> Message {
        crate::test_dbus::portal_call(":1.9", 0, INTERFACE, member, body)
    }

    #[test]
    fn open_uri_public_validation_owner_close_and_mime_query_contracts() {
        let mut service = Service::new(PolicyEndpoint::at("/not-used"), None);
        let mut used = BTreeSet::new();
        let external = BTreeSet::new();

        for uri in ["file:///tmp/file", "FILE:/tmp/file", "https://example/%GG"] {
            let msg = call(
                "OpenURI",
                vec![
                    Value::Str(String::new()),
                    Value::Str(uri.into()),
                    empty_dictionary(),
                ],
            );
            assert!(service
                .method(&msg, Some(42), &mut used, &external)
                .is_err());
        }
        let bad_opt = call(
            "OpenURI",
            vec![
                Value::Str(String::new()),
                Value::Str("https://example/".into()),
                dictionary(vec![("ask", Value::Str("yes".into()))]),
            ],
        );
        assert!(service
            .method(&bad_opt, Some(42), &mut used, &external)
            .is_err());
        assert!(service
            .method(&bad_opt, None, &mut used, &external)
            .is_err());

        // OpenFile requires exactly one attached descriptor.
        let mut request = call(
            "OpenFile",
            vec![
                Value::Str(String::new()),
                Value::UnixFd(0),
                empty_dictionary(),
            ],
        );
        assert!(service
            .method(&request, Some(42), &mut used, &external)
            .is_err());
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.md");
        seeddesk_atomic_file::write(&path, b"Plain words.\n").unwrap();
        for _ in 0..2 {
            request
                .attach_unix_fd(std::fs::File::open(&path).unwrap().into())
                .unwrap();
        }
        assert!(service
            .method(&request, Some(42), &mut used, &external)
            .is_err());
        assert!(!service.active() && used.is_empty());

        // Request Close and disconnect cancel only the owning sender.
        let handle = "/org/freedesktop/portal/desktop/request/1_9/token";
        let cancelled = Arc::new(AtomicBool::new(false));
        service.pending.insert(
            handle.into(),
            Pending {
                owner: ":1.9".into(),
                cancelled: cancelled.clone(),
                call: None,
            },
        );
        service.handle(
            &close_call(":1.8", handle, REQUEST_INTERFACE),
            None,
            &mut used,
            &external,
        );
        assert!(!cancelled.load(Ordering::Acquire));
        service.disconnected(Some(":1.8"));
        assert!(!cancelled.load(Ordering::Acquire));
        service.handle(
            &close_call(":1.9", handle, REQUEST_INTERFACE),
            None,
            &mut used,
            &external,
        );
        assert!(cancelled.load(Ordering::Acquire));
        assert!(service.paths().is_empty());

        // Sandboxed file-type check reads only supplied MIME databases.
        let file = std::fs::File::open(&path).unwrap();
        let system = file_type::Databases::new(None, vec!["/usr/share".into()]);
        assert_eq!(
            query_mime(&file, &path, &system, &seeddesk_wait::Forever),
            Ok("text/markdown".to_owned())
        );
        let none = file_type::Databases::new(None, Vec::new());
        assert_eq!(
            query_mime(&file, &path, &none, &seeddesk_wait::Forever),
            Ok("text/plain".to_owned())
        );
    }
}
