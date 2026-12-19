//! Bus worker relays only bounded non-secret prompt metadata; broker verifies the active generation
//! and maps subject PIDs.
//! Password characters never enter the relay or serialized desktop state, staying in a
//! process-local buffer shared by input field and helper.

use std::{
    collections::VecDeque,
    ffi::CStr,
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::TryRecvError,
        Arc, LazyLock, Mutex, Weak,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use seeddesk_core::{authentication::wipe, desktop_service};
use serde::{Deserialize, Serialize};

use crate::dbus::{
    Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
    INTROSPECTABLE_INTERFACE, PEER_INTERFACE, PROPERTIES_INTERFACE,
};
use crate::secret_text::SecretText;

const SYSTEM_BUS: &str = "/run/dbus/system_bus_socket";
const AUTHORITY_SERVICE: &str = "org.freedesktop.PolicyKit1";
const AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const AUTHORITY_INTERFACE: &str = "org.freedesktop.PolicyKit1.Authority";
const AGENT_INTERFACE: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";
const AGENT_PATH: &str = "/org/seeddesk/PolicyKit1/AuthenticationAgent";
const CANCELLED_ERROR: &str = "org.freedesktop.PolicyKit1.Error.Cancelled";
const FAILED_ERROR: &str = "org.freedesktop.PolicyKit1.Error.Failed";
const UNKNOWN_METHOD_ERROR: &str = "org.freedesktop.DBus.Error.UnknownMethod";

pub const RELAY_VERSION: u32 = 1;
const MAX_PENDING_AUTHENTICATIONS: usize = 8;
const MAX_IDENTITIES: usize = 16;
const MAX_DETAILS: usize = 32;
const MAX_IDENTITY_DETAILS: usize = 8;
const MAX_ACTION_ID_BYTES: usize = 256;
const MAX_ICON_NAME_BYTES: usize = 256;
const AGENT_ERROR_REPORT_INTERVAL: Duration = Duration::from_secs(30);
const MAX_COOKIE_BYTES: usize = 1024;
pub const MAX_DISPLAY_TEXT_BYTES: usize = 1024;
pub const MAX_ACCOUNT_BYTES: usize = 256;
pub const MAX_PAM_NOTES: usize = 8;
const MAX_HELPER_STEPS: usize = 32;
const MAX_HELPER_LINE_BYTES: usize = 4096;
const AGENT_RETRY: Duration = Duration::from_millis(250);
const AGENT_POLL: Duration = Duration::from_millis(50);
const ACTIVE_PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

static NEXT_CONVERSATION: AtomicU64 = AtomicU64::new(1);

/// The non-secret request sent through the broker to the active shell.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "service", rename_all = "snake_case", deny_unknown_fields)]
pub enum RelayCall {
    #[serde(rename = "polkit_agent_probe")]
    AgentProbe { version: u32 },
    #[serde(rename = "polkit_authentication")]
    Authentication {
        version: u32,
        conversation: u64,
        process_pid: u32,
        process_start_ticks: u64,
        action: String,
        account: String,
        prompt: String,
        notes: Vec<String>,
        #[serde(default)]
        info_only: bool,
        #[serde(default)]
        factor_error: bool,
    },
    #[serde(rename = "polkit_authentication_update")]
    AuthenticationUpdate {
        version: u32,
        conversation: u64,
        process_pid: u32,
        process_start_ticks: u64,
        prompt: String,
        notes: Vec<String>,
        info_only: bool,
        factor_error: bool,
    },
}

/// The shell's non-secret answer. A submitted credential is taken directly
/// from [`SECRET`] after this answer wakes the worker.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
pub enum RelayAnswer {
    Ready { version: u32 },
    Submit { version: u32 },
    Cancel { version: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretOwner {
    Polkit(u64),
}

/// The administrator prompt's password field and the conversation allowed to
/// edit it. The page is mapped once, when the generation starts, and kept for
/// the process's life: each prompt only claims it and clears it.
struct Secret {
    conversation: Option<SecretOwner>,
    text: Option<SecretText>,
}

impl Secret {
    const EMPTY: Self = Self {
        conversation: None,
        text: None,
    };

    /// The field's page, mapped here if generation start did not map it. Only
    /// tests start without generation start; `None` when it cannot be mapped,
    /// and the field then takes no characters.
    fn page(&mut self) -> Option<&mut SecretText> {
        if self.text.is_none() {
            self.text = SecretText::new().ok();
        }
        self.text.as_mut()
    }

    fn owned_page(&mut self, conversation: SecretOwner) -> Option<&mut SecretText> {
        if self.conversation == Some(conversation) {
            self.page()
        } else {
            None
        }
    }

    fn release(&mut self) {
        self.conversation = None;
        if let Some(text) = self.text.as_mut() {
            text.clear();
        }
    }
}

#[cfg(not(test))]
static SECRET: Mutex<Secret> = Mutex::new(Secret::EMPTY);

// Per-thread secret buffer so parallel unit tests do not clobber each other's credential fixtures.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_SECRET: std::cell::RefCell<Secret> = const { std::cell::RefCell::new(Secret::EMPTY) };
    #[cfg(feature = "test-support")]
    static TEST_SECRET_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(test, feature = "test-support"))]
static SECRET_TESTS: Mutex<()> = Mutex::new(());

#[cfg(any(test, feature = "test-support"))]
pub fn hold_test_secret() -> std::sync::MutexGuard<'static, ()> {
    #[cfg(feature = "test-support")]
    use_test_secret();
    SECRET_TESTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(not(test))]
fn with_secret<T>(change: impl FnOnce(&mut Secret) -> T) -> T {
    #[cfg(feature = "test-support")]
    if TEST_SECRET_ACTIVE.with(std::cell::Cell::get) {
        return TEST_SECRET.with(|secret| change(&mut secret.borrow_mut()));
    }
    let mut secret = SECRET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    change(&mut secret)
}

#[cfg(test)]
fn with_secret<T>(change: impl FnOnce(&mut Secret) -> T) -> T {
    TEST_SECRET.with(|secret| change(&mut secret.borrow_mut()))
}

/// Maps the administrator password field's page, once, before any prompt can
/// ask for a password.
pub fn prepare_secret_field() -> io::Result<()> {
    with_secret(|secret| {
        if secret.text.is_none() {
            secret.text = Some(SecretText::new()?);
        }
        Ok(())
    })
}

pub fn begin_secret(conversation: u64) {
    begin_private_secret(SecretOwner::Polkit(conversation))
}

pub fn begin_private_secret(conversation: SecretOwner) {
    with_secret(|secret| {
        secret.release();
        secret.conversation = Some(conversation);
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn append_secret(conversation: u64, character: char) -> usize {
    append_private_secret(SecretOwner::Polkit(conversation), character)
}

pub fn append_private_secret(conversation: SecretOwner, character: char) -> usize {
    with_secret(|secret| {
        let Some(text) = secret.owned_page(conversation) else {
            return 0;
        };
        text.push(character);
        text.char_count()
    })
}

/// Insert an explicit paste atomically. Never silently truncate or normalize a
/// credential: a rejected paste leaves every already typed byte intact.
#[cfg(any(test, feature = "test-support"))]
pub fn paste_secret(conversation: u64, text: &str) -> bool {
    paste_private_secret(SecretOwner::Polkit(conversation), text)
}

pub fn paste_private_secret(conversation: SecretOwner, text: &str) -> bool {
    with_secret(|secret| {
        let Some(field) = secret.owned_page(conversation) else {
            return false;
        };
        !text.is_empty() && field.push_str(text)
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn pop_secret(conversation: u64) -> usize {
    pop_private_secret(SecretOwner::Polkit(conversation))
}

pub fn pop_private_secret(conversation: SecretOwner) -> usize {
    with_secret(|secret| {
        let Some(text) = secret.owned_page(conversation) else {
            return 0;
        };
        text.pop();
        text.char_count()
    })
}

pub fn secret_len(conversation: u64) -> usize {
    private_secret_len(SecretOwner::Polkit(conversation))
}

pub fn private_secret_len(conversation: SecretOwner) -> usize {
    with_secret(|secret| {
        if secret.conversation == Some(conversation) {
            secret.text.as_ref().map_or(0, SecretText::char_count)
        } else {
            0
        }
    })
}

pub fn clear_secret(conversation: Option<u64>) {
    clear_private_secret(conversation.map(SecretOwner::Polkit));
}

pub fn clear_private_secret(conversation: Option<SecretOwner>) {
    with_secret(|secret| {
        if conversation.is_none() || secret.conversation == conversation {
            secret.release();
        }
    });
}

#[cfg(feature = "test-support")]
pub fn private_secret_excluded_from_core_dumps(conversation: SecretOwner) -> bool {
    with_secret(|secret| {
        secret.owned_page(conversation).is_some_and(|text| {
            crate::secret_text::excluded_from_core_dumps(text.as_str().as_ptr())
        })
    })
}

/// Moves the submitted password into its own page for the helper, leaving the field empty and
/// unowned.
/// Returns `None` if another conversation owns the field or page mapping fails, ending the
/// conversation as cancelled.
fn take_secret(conversation: u64) -> Option<SecretText> {
    with_secret(|secret| {
        if secret.conversation != Some(SecretOwner::Polkit(conversation)) {
            return None;
        }
        let taken = SecretText::new().ok().and_then(|mut taken| {
            let field = secret.text.as_ref().map_or("", SecretText::as_str);
            taken.push_str(field).then_some(taken)
        });
        secret.release();
        taken
    })
}

struct AgentHandle {
    stop: Arc<AgentStop>,
    thread: JoinHandle<()>,
}

/// What asks the agent to stop: the flag each of its steps looks at, and a
/// descriptor that ends whatever it is waiting for at once, so an agent with
/// nothing to do waits for the bus alone.
struct AgentStop {
    raised: AtomicBool,
    wake: seeddesk_wait::Wake,
}

impl AgentStop {
    fn raise(&self) {
        self.raised.store(true, Ordering::Release);
        let _ = self.wake.wake();
    }

    fn is_raised(&self) -> bool {
        self.raised.load(Ordering::Acquire)
    }
}

static AGENT: LazyLock<Mutex<Option<AgentHandle>>> = LazyLock::new(|| Mutex::new(None));

/// Starts the process-local agent after the first valid desktop restore.
/// Repeated restores are ordinary and leave the existing worker alone.
pub fn start() {
    let mut held = AGENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if held.is_some() {
        return;
    }
    let Some(session_id) = current_session_id() else {
        eprintln!("polkit_agent_unavailable reason=no_login_session");
        return;
    };
    if !seeddesk_core::host_software::polkit_transports().available() {
        eprintln!("polkit_agent_unavailable reason=helper");
        return;
    }
    let Ok(wake) = seeddesk_wait::Wake::new() else {
        eprintln!("polkit_agent_unavailable reason=wake");
        return;
    };
    let stop = Arc::new(AgentStop {
        raised: AtomicBool::new(false),
        wake,
    });
    let worker_stop = Arc::clone(&stop);
    let thread = match thread::Builder::new()
        .name("seeddesk-polkit-agent".to_owned())
        .spawn(move || agent_loop(session_id, &worker_stop))
    {
        Ok(thread) => thread,
        Err(_) => {
            eprintln!("polkit_agent_unavailable reason=thread");
            return;
        }
    };
    *held = Some(AgentHandle { stop, thread });
}

/// Stops the agent and wipes every process-local credential on clean session
/// exit. The D-Bus connection also unregisters before its thread returns.
pub fn shutdown() {
    clear_secret(None);
    let handle = AGENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(handle) = handle {
        handle.stop.raise();
        let _ = handle.thread.join();
    }
}

pub struct Lifetime;

impl Drop for Lifetime {
    fn drop(&mut self) {
        shutdown();
    }
}

fn current_session_id() -> Option<String> {
    fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|cgroup| parse_session_id(&cgroup))
}

pub fn parse_session_id(cgroup: &str) -> Option<String> {
    cgroup.lines().find_map(|line| {
        let path = line.rsplit_once(':')?.1;
        path.split('/').find_map(|component| {
            let id = component.strip_prefix("session-")?.strip_suffix(".scope")?;
            (!id.is_empty()
                && id.len() <= 64
                && id
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric()))
            .then(|| id.to_owned())
        })
    })
}

fn current_uid() -> u32 {
    // SAFETY: getuid has no failure mode.
    unsafe { libc::getuid() }
}

fn agent_loop(session_id: String, stop: &AgentStop) {
    let socket = desktop_service::socket_path(current_uid());
    let mut last_error_report = None;
    while !stop.is_raised() {
        if !active_generation_probe(&socket, &stop.raised) {
            wait_or_stop(stop, AGENT_RETRY);
            continue;
        }
        let mut connection = match Connection::open(Path::new(SYSTEM_BUS), current_uid()) {
            Ok(connection) => connection,
            Err(error) => {
                report_agent_retry("connect", &error, &mut last_error_report);
                wait_or_stop(stop, AGENT_RETRY);
                continue;
            }
        };
        if let Err(error) = serve_connection(&mut connection, &session_id, &socket, stop) {
            report_agent_retry("serve", &error, &mut last_error_report);
            wait_or_stop(stop, AGENT_RETRY);
        }
    }
}

fn report_agent_retry(stage: &str, error: &anyhow::Error, last_report: &mut Option<Instant>) {
    let now = seeddesk_core::clock::behaviour();
    if last_report
        .is_none_or(|previous| now.duration_since(previous) >= AGENT_ERROR_REPORT_INTERVAL)
    {
        eprintln!("polkit_agent_retry stage={stage} error={error:#}");
        *last_report = Some(now);
    }
}

fn active_generation_probe(socket: &Path, stop: &AtomicBool) -> bool {
    let Ok(body) = serde_json::to_vec(&RelayCall::AgentProbe {
        version: RELAY_VERSION,
    }) else {
        return false;
    };
    desktop_service::call_from_active_desktop(socket, &body, None, ACTIVE_PROBE_TIMEOUT, stop)
        .ok()
        .and_then(|answer| serde_json::from_slice::<RelayAnswer>(&answer).ok())
        == Some(RelayAnswer::Ready {
            version: RELAY_VERSION,
        })
}

fn wait_or_stop(stop: &AgentStop, duration: Duration) {
    let _ = seeddesk_wait::ready(
        &stop.wake,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Once::after(duration),
    );
}

fn subject(session_id: &str) -> Value {
    Value::Struct(vec![
        Value::Str("unix-session".to_owned()),
        Value::Array {
            element: "{sv}".to_owned(),
            items: vec![Value::DictEntry(
                Box::new(Value::Str("session-id".to_owned())),
                Box::new(Value::Variant(Box::new(Value::Str(session_id.to_owned())))),
            )],
        },
    ])
}

fn call_and_wait(connection: &mut Connection, message: Message) -> Result<Message> {
    let serial = connection.send(message)?;
    connection.await_reply(serial)
}

fn registration_arguments(session_id: &str) -> Vec<Value> {
    vec![
        subject(session_id),
        Value::Str("C.UTF-8".to_owned()),
        // Despite naming an object path, PolicyKit's Authority API declares
        // this argument as a D-Bus string rather than `o`.
        Value::Str(AGENT_PATH.to_owned()),
    ]
}

fn register(connection: &mut Connection, session_id: &str) -> Result<String> {
    call_and_wait(
        connection,
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![
            Value::Str(format!(
                "type='signal',sender='{BUS_SERVICE}',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{AUTHORITY_SERVICE}'"
            )),
        ]),
    )
    .context("subscribe to the PolicyKit owner")?;
    let owner = call_and_wait(
        connection,
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
            .with_body(vec![Value::Str(AUTHORITY_SERVICE.to_owned())]),
    )
    .context("resolve the PolicyKit owner")?
    .body
    .first()
    .and_then(Value::as_str)
    .filter(|owner| owner.starts_with(':'))
    .map(ToOwned::to_owned)
    .context("PolicyKit has no unique system-bus owner")?;
    call_and_wait(
        connection,
        Message::call(
            AUTHORITY_SERVICE,
            AUTHORITY_PATH,
            AUTHORITY_INTERFACE,
            "RegisterAuthenticationAgent",
        )
        .with_body(registration_arguments(session_id)),
    )
    .context("register the PolicyKit authentication agent")?;
    Ok(owner)
}

fn unregister(connection: &mut Connection, session_id: &str) {
    let _ = call_and_wait(
        connection,
        Message::call(
            AUTHORITY_SERVICE,
            AUTHORITY_PATH,
            AUTHORITY_INTERFACE,
            "UnregisterAuthenticationAgent",
        )
        .with_body(vec![subject(session_id), Value::Str(AGENT_PATH.to_owned())]),
    );
}

struct PendingAuthentication {
    method: Message,
    call: AuthenticationCall,
}

struct AuthenticationCookie(String);

impl AuthenticationCookie {
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl Drop for AuthenticationCookie {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

#[derive(Clone)]
struct AuthenticationCall {
    action: String,
    /// One allocation shared by the queue and helper worker, wiped when the
    /// last reference goes away. PolicyKit's cookie is an authorization
    /// capability even though it is not a password.
    cookie: Arc<AuthenticationCookie>,
    account: String,
    process: ProcessIdentity,
}

#[derive(Clone, Copy)]
struct ProcessIdentity {
    pid: u32,
    start_ticks: u64,
}

struct ActiveAuthentication {
    pending: PendingAuthentication,
    cancelled: Arc<AtomicBool>,
    finished: seeddesk_wait::Receiver<ConversationOutcome>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConversationOutcome {
    Completed,
    Cancelled,
}

fn serve_connection(
    connection: &mut Connection,
    session_id: &str,
    socket: &Path,
    stop: &AgentStop,
) -> Result<()> {
    let owner = register(connection, session_id)?;
    eprintln!("polkit_agent_ready");
    let mut queue = VecDeque::<PendingAuthentication>::new();
    let mut active = None::<ActiveAuthentication>;
    let result = serve_registered(connection, &owner, socket, stop, &mut queue, &mut active);

    // Must cancel and join helpers on every exit so dropping JoinHandles cannot detach live
    // credentials.
    cancel_everything(connection, &mut queue, &mut active);
    if stop.is_raised() {
        unregister(connection, session_id);
        connection.flush()?;
    }
    result
}

fn serve_registered(
    connection: &mut Connection,
    owner: &str,
    socket: &Path,
    stop: &AgentStop,
    queue: &mut VecDeque<PendingAuthentication>,
    active: &mut Option<ActiveAuthentication>,
) -> Result<()> {
    loop {
        if stop.is_raised() {
            return Ok(());
        }

        if active
            .as_ref()
            .is_some_and(|active| !same_process(active.pending.call.process))
        {
            active
                .as_ref()
                .expect("the active request was inspected")
                .cancelled
                .store(true, Ordering::Release);
        }

        cancel_vanished_queued(connection, queue)?;
        finish_active(connection, active)?;
        if active.is_none() {
            start_next(queue, active, socket);
        }

        for mut message in connection.receive()? {
            if let Some(new_owner) = owner_changed(&message) {
                if new_owner != owner {
                    return Ok(());
                }
                continue;
            }
            if message.kind != MessageKind::MethodCall {
                continue;
            }
            let expects_reply = message.expects_reply();
            let reply = if message.path.as_deref() == Some(AGENT_PATH)
                && message.is(AGENT_INTERFACE, "BeginAuthentication")
            {
                if !expects_reply {
                    wipe_method_cookie(&mut message);
                    None
                } else if message.sender.as_deref() != Some(owner) {
                    wipe_method_cookie(&mut message);
                    Some(Message::error_to(
                        &message,
                        FAILED_ERROR,
                        "The authentication request did not come from the system authority.",
                    ))
                } else {
                    admit_authentication(message, queue, active.as_ref())
                }
            } else if message.path.as_deref() == Some(AGENT_PATH)
                && message.is(AGENT_INTERFACE, "CancelAuthentication")
            {
                Some(cancel_authentication(
                    connection,
                    message,
                    queue,
                    active.as_ref(),
                    owner,
                )?)
            } else if message.path.as_deref() == Some(AGENT_PATH)
                && message.is(PROPERTIES_INTERFACE, "GetAll")
            {
                Some(Message::reply_to(
                    &message,
                    vec![Value::Array {
                        element: "{sv}".to_owned(),
                        items: Vec::new(),
                    }],
                ))
            } else if message.path.as_deref() == Some(AGENT_PATH)
                && message.is(INTROSPECTABLE_INTERFACE, "Introspect")
            {
                Some(Message::reply_to(
                    &message,
                    vec![Value::Str(INTROSPECTION.to_owned())],
                ))
            } else if message.path.as_deref() == Some(AGENT_PATH)
                && message.is(PEER_INTERFACE, "Ping")
            {
                Some(Message::reply_to(&message, Vec::new()))
            } else {
                Some(Message::error_to(
                    &message,
                    UNKNOWN_METHOD_ERROR,
                    "This authentication agent does not provide that operation.",
                ))
            };
            if expects_reply {
                if let Some(reply) = reply {
                    connection.send(reply)?;
                }
            }
        }
        connection.flush()?;
        // A request standing open is watched for its process going and its
        // prompt finishing, neither of which the bus announces; an agent with
        // none waits for the bus, or to be stopped, and nothing else.
        let watching = active.is_some() || !queue.is_empty();
        connection.wait_with_wake(watching.then_some(AGENT_POLL), stop.wake.as_fd());
    }
}

fn owner_changed(message: &Message) -> Option<String> {
    (message.sender.as_deref() == Some(BUS_SERVICE)
        && message.is(BUS_INTERFACE, "NameOwnerChanged")
        && message.body.first().and_then(Value::as_str) == Some(AUTHORITY_SERVICE))
    .then(|| {
        message
            .body
            .get(2)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    })
    .flatten()
}

fn admit_authentication(
    mut message: Message,
    queue: &mut VecDeque<PendingAuthentication>,
    active: Option<&ActiveAuthentication>,
) -> Option<Message> {
    let parsed = parse_authentication(&message);
    wipe_method_cookie(&mut message);
    let call = match parsed {
        Ok(call) => call,
        Err(()) => {
            return Some(Message::error_to(
                &message,
                FAILED_ERROR,
                "The system supplied an authentication request SeedDesk cannot safely show.",
            ))
        }
    };
    if queue.len() >= MAX_PENDING_AUTHENTICATIONS
        || active.is_some_and(|active| active.pending.call.cookie.as_str() == call.cookie.as_str())
        || queue
            .iter()
            .any(|pending| pending.call.cookie.as_str() == call.cookie.as_str())
    {
        return Some(Message::error_to(
            &message,
            FAILED_ERROR,
            "Too many authentication requests are already waiting.",
        ));
    }
    queue.push_back(PendingAuthentication {
        method: message,
        call,
    });
    None
}

fn cancel_authentication(
    connection: &mut Connection,
    mut message: Message,
    queue: &mut VecDeque<PendingAuthentication>,
    active: Option<&ActiveAuthentication>,
    owner: &str,
) -> Result<Message> {
    if message.sender.as_deref() != Some(owner) {
        return Ok(Message::error_to(
            &message,
            FAILED_ERROR,
            "The cancellation did not come from the system authority.",
        ));
    }
    let cookie = match message.body.as_slice() {
        [Value::Str(cookie)] if valid_cookie(cookie) => AuthenticationCookie(cookie.clone()),
        _ => {
            wipe_cancel_cookie(&mut message);
            return Ok(Message::error_to(
                &message,
                FAILED_ERROR,
                "The system supplied an invalid authentication cancellation.",
            ));
        }
    };
    wipe_cancel_cookie(&mut message);
    if active.is_some_and(|active| active.pending.call.cookie.as_str() == cookie.as_str()) {
        active
            .expect("the active request was compared")
            .cancelled
            .store(true, Ordering::Release);
        notify_prompt_cancelled();
    }
    if let Some(position) = queue
        .iter()
        .position(|pending| pending.call.cookie.as_str() == cookie.as_str())
    {
        if let Some(pending) = queue.remove(position) {
            connection.send(cancelled_reply(&pending.method))?;
        }
    }
    Ok(Message::reply_to(&message, Vec::new()))
}

fn wipe_method_cookie(message: &mut Message) {
    if let Some(Value::Str(cookie)) = message.body.get_mut(4) {
        wipe(cookie);
    }
}

fn wipe_cancel_cookie(message: &mut Message) {
    if let Some(Value::Str(cookie)) = message.body.first_mut() {
        wipe(cookie);
    }
}

fn cancel_vanished_queued(
    connection: &mut Connection,
    queue: &mut VecDeque<PendingAuthentication>,
) -> Result<()> {
    let vanished = queue
        .iter()
        .enumerate()
        .filter(|(_, pending)| !same_process(pending.call.process))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    for index in vanished.into_iter().rev() {
        if let Some(pending) = queue.remove(index) {
            connection.send(cancelled_reply(&pending.method))?;
        }
    }
    Ok(())
}

fn cancel_everything(
    connection: &mut Connection,
    queue: &mut VecDeque<PendingAuthentication>,
    active: &mut Option<ActiveAuthentication>,
) {
    for pending in queue.drain(..) {
        let _ = connection.send(cancelled_reply(&pending.method));
    }
    if let Some(active) = active.as_ref() {
        active.cancelled.store(true, Ordering::Release);
        notify_prompt_cancelled();
    }
    while active.is_some() {
        let _ = finish_active(connection, active);
        if let Some(active) = active.as_ref() {
            let _ = seeddesk_wait::ready(
                &active.finished,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever,
            );
        }
    }
}

fn start_next(
    queue: &mut VecDeque<PendingAuthentication>,
    active: &mut Option<ActiveAuthentication>,
    socket: &Path,
) {
    let Some(pending) = queue.pop_front() else {
        return;
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);
    let call = pending.call.clone();
    let socket = socket.to_owned();
    let Ok((finished_sender, finished)) = seeddesk_wait::sync_channel(1) else {
        queue.push_front(pending);
        return;
    };
    let finished_sender_for_failure = finished_sender.clone();
    let worker = thread::Builder::new()
        .name("seeddesk-polkit-conversation".to_owned())
        .spawn(move || {
            let outcome = converse(call, &socket, &worker_cancelled);
            let _ = finished_sender.send(outcome);
        });
    match worker {
        Ok(worker) => {
            *active = Some(ActiveAuthentication {
                pending,
                cancelled,
                finished,
                worker: Some(worker),
            });
        }
        Err(_) => {
            // The next loop answers this Begin call as a normal failed
            // conversation rather than stranding PolicyKit.
            let _ = finished_sender_for_failure.send(ConversationOutcome::Completed);
            *active = Some(ActiveAuthentication {
                pending,
                cancelled,
                finished,
                worker: None,
            });
        }
    }
}

fn finish_active(
    connection: &mut Connection,
    active: &mut Option<ActiveAuthentication>,
) -> Result<()> {
    let outcome = match active.as_ref().map(|active| active.finished.try_recv()) {
        None | Some(Err(TryRecvError::Empty)) => return Ok(()),
        Some(Ok(outcome)) => outcome,
        Some(Err(TryRecvError::Disconnected)) => ConversationOutcome::Completed,
    };
    let active = active.take().expect("a completion has an active request");
    if let Some(worker) = active.worker {
        let _ = worker.join();
    }
    connection.send(match outcome {
        ConversationOutcome::Completed => Message::reply_to(&active.pending.method, Vec::new()),
        ConversationOutcome::Cancelled => cancelled_reply(&active.pending.method),
    })?;
    Ok(())
}

fn cancelled_reply(method: &Message) -> Message {
    Message::error_to(
        method,
        CANCELLED_ERROR,
        "Authentication was cancelled before a credential was accepted.",
    )
}

fn parse_authentication(message: &Message) -> std::result::Result<AuthenticationCall, ()> {
    let [Value::Str(action_id), Value::Str(action), Value::Str(icon), details, Value::Str(cookie), identities] =
        message.body.as_slice()
    else {
        return Err(());
    };
    if action_id.is_empty()
        || action_id.len() > MAX_ACTION_ID_BYTES
        || !action_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        || icon.len() > MAX_ICON_NAME_BYTES
        || icon.chars().any(char::is_control)
        || !valid_cookie(cookie)
    {
        return Err(());
    }
    let action = display_text(action, "perform this protected action")?;
    let process = parse_subject_process(details)?;
    let uid = choose_identity(identities, current_uid()).ok_or(())?;
    let account = user_name(uid).ok_or(())?;
    Ok(AuthenticationCall {
        action,
        cookie: Arc::new(AuthenticationCookie(cookie.clone())),
        account,
        process,
    })
}

fn valid_cookie(cookie: &str) -> bool {
    !cookie.is_empty() && cookie.len() <= MAX_COOKIE_BYTES && !cookie.chars().any(char::is_control)
}

fn display_text(text: &str, fallback: &str) -> std::result::Result<String, ()> {
    if text.len() > MAX_DISPLAY_TEXT_BYTES {
        return Err(());
    }
    let mut shown = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if shown.is_empty() {
        shown = fallback.to_owned();
    }
    if shown.len() > MAX_DISPLAY_TEXT_BYTES || shown.chars().any(char::is_control) {
        return Err(());
    }
    Ok(shown)
}

fn parse_subject_process(details: &Value) -> std::result::Result<ProcessIdentity, ()> {
    let Value::Array {
        element,
        items: entries,
    } = details
    else {
        return Err(());
    };
    if element != "{ss}" {
        return Err(());
    }
    if entries.len() > MAX_DETAILS {
        return Err(());
    }
    let mut subject_pid = None;
    for entry in entries {
        let Value::DictEntry(key, value) = entry else {
            return Err(());
        };
        let (Some(key), Some(value)) = (key.as_str(), value.as_str()) else {
            return Err(());
        };
        if key.len() > MAX_DISPLAY_TEXT_BYTES || value.len() > MAX_DISPLAY_TEXT_BYTES {
            return Err(());
        }
        if key.chars().any(char::is_control) || value.chars().any(char::is_control) {
            return Err(());
        }
        if key == "polkit.subject-pid" {
            let pid = value
                .parse::<u32>()
                .ok()
                .filter(|pid| *pid != 0)
                .ok_or(())?;
            if subject_pid.replace(pid).is_some() {
                return Err(());
            }
        }
    }
    let pid = subject_pid.ok_or(())?;
    let start_ticks = process_start_ticks(pid).ok_or(())?;
    Ok(ProcessIdentity { pid, start_ticks })
}

fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    seeddesk_core::session_control::process_start_ticks(&stat).ok()
}

fn same_process(process: ProcessIdentity) -> bool {
    process_start_ticks(process.pid) == Some(process.start_ticks)
}

fn choose_identity(identities: &Value, own_uid: u32) -> Option<u32> {
    let Value::Array {
        element,
        items: identities,
    } = identities
    else {
        return None;
    };
    if element != "(sa{sv})" {
        return None;
    }
    if identities.len() > MAX_IDENTITIES {
        return None;
    }
    let mut first = None;
    let mut own = None;
    for identity in identities {
        let Value::Struct(fields) = identity else {
            return None;
        };
        let [kind, details] = fields.as_slice() else {
            return None;
        };
        let kind = kind.as_str().filter(|kind| {
            !kind.is_empty() && kind.len() <= 64 && !kind.chars().any(char::is_control)
        })?;
        let Value::Array {
            element,
            items: details,
        } = details
        else {
            return None;
        };
        if element != "{sv}" || details.len() > MAX_IDENTITY_DETAILS {
            return None;
        }
        let mut uid = None;
        for (index, detail) in details.iter().enumerate() {
            let Value::DictEntry(key, value) = detail else {
                return None;
            };
            let key = key.as_str().filter(|key| {
                !key.is_empty() && key.len() <= 64 && !key.chars().any(char::is_control)
            })?;
            if details[..index].iter().any(|earlier| {
                matches!(earlier, Value::DictEntry(earlier, _) if earlier.as_str() == Some(key))
            })
                || !bounded_identity_value(value)
            {
                return None;
            }
            if key == "uid" {
                uid = Some(value.as_i64().and_then(|uid| u32::try_from(uid).ok())?);
            }
        }
        if kind != "unix-user" {
            continue;
        }
        let uid = uid?;
        if uid == own_uid {
            own = Some(uid);
        }
        first.get_or_insert(uid);
    }
    own.or(first)
}

fn bounded_identity_value(value: &Value) -> bool {
    let Value::Variant(value) = value else {
        return false;
    };
    match value.as_ref() {
        Value::Byte(_)
        | Value::Bool(_)
        | Value::Int16(_)
        | Value::Uint16(_)
        | Value::Int32(_)
        | Value::Uint32(_)
        | Value::Int64(_)
        | Value::Uint64(_) => true,
        Value::Str(text) | Value::ObjectPath(text) | Value::Signature(text) => {
            text.len() <= MAX_ACCOUNT_BYTES && !text.chars().any(char::is_control)
        }
        _ => false,
    }
}

fn user_name(uid: u32) -> Option<String> {
    let suggested = unsafe {
        // SAFETY: sysconf reads one process-wide constant and has no memory
        // side effects.
        libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX)
    };
    let size = usize::try_from(suggested)
        .ok()
        .filter(|size| *size > 0)
        .unwrap_or(16 * 1024)
        .clamp(1024, 64 * 1024);
    let mut buffer = vec![0_u8; size];
    let mut record = unsafe {
        // SAFETY: a zeroed passwd is a valid output buffer for getpwuid_r.
        std::mem::zeroed::<libc::passwd>()
    };
    let mut found = std::ptr::null_mut();
    let result = unsafe {
        // SAFETY: every output points to live writable storage for this call;
        // the returned strings, if any, point into `buffer` and are copied
        // before it is dropped.
        libc::getpwuid_r(
            uid,
            &raw mut record,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &raw mut found,
        )
    };
    if result != 0 || found.is_null() || record.pw_name.is_null() {
        return None;
    }
    let name = unsafe {
        // SAFETY: successful getpwuid_r supplies a NUL-terminated pw_name in
        // the live caller-owned buffer.
        CStr::from_ptr(record.pw_name)
    }
    .to_str()
    .ok()?
    .to_owned();
    (!name.is_empty() && name.len() <= MAX_ACCOUNT_BYTES && !name.chars().any(char::is_control))
        .then_some(name)
}

fn converse(
    call: AuthenticationCall,
    socket: &Path,
    cancelled: &AtomicBool,
) -> ConversationOutcome {
    if cancelled.load(Ordering::Acquire) || !same_process(call.process) {
        return ConversationOutcome::Cancelled;
    }
    let Some(mut helper) = HelperConnection::open(&call.account) else {
        return ConversationOutcome::Completed;
    };
    if cancelled.load(Ordering::Acquire) || !same_process(call.process) {
        return ConversationOutcome::Cancelled;
    }
    if write_helper_start(&mut helper.input, &call, helper.socket.is_some()).is_err() {
        return ConversationOutcome::Completed;
    }
    helper_conversation(
        &call,
        socket,
        cancelled,
        &mut helper.input,
        &mut helper.output,
    )
}

/// Shuts down socket on drop so a forked child's inherited fd cannot keep PAM alive.
struct HelperConnection {
    input: fs::File,
    output: fs::File,
    child: Option<Child>,
    socket: Option<seeddesk_core::socket_end::EndOnDrop<UnixStream>>,
}

impl HelperConnection {
    fn open(account: &str) -> Option<Self> {
        Self::open_with(
            account,
            seeddesk_core::host_software::polkit_transports(),
            root_peer,
        )
    }

    fn open_with(
        account: &str,
        transports: seeddesk_core::host_software::PolkitTransports,
        peer_is_root: impl FnOnce(&UnixStream) -> bool,
    ) -> Option<Self> {
        if let Some(path) = transports.socket {
            if let Ok(stream) = UnixStream::connect(path) {
                let stream = seeddesk_core::socket_end::EndOnDrop::new(stream);
                if peer_is_root(&stream) {
                    let input = fs::File::from(OwnedFd::from(stream.try_clone().ok()?));
                    let output = fs::File::from(OwnedFd::from(stream.try_clone().ok()?));
                    return Some(Self {
                        input,
                        output,
                        child: None,
                        socket: Some(stream),
                    });
                }
            }
        }
        let path = transports.setuid_helper?;
        let mut child = Command::new(path)
            .arg(account)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let Some((input, output)) = pipes else {
            end_helper(&mut child);
            return None;
        };
        Some(Self {
            input: fs::File::from(OwnedFd::from(input)),
            output: fs::File::from(OwnedFd::from(output)),
            child: Some(child),
            socket: None,
        })
    }
}

impl Drop for HelperConnection {
    fn drop(&mut self) {
        if let Some(stream) = &self.socket {
            seeddesk_core::socket_end::end_socket(&**stream);
        }
        if let Some(child) = &mut self.child {
            end_helper(child);
        }
    }
}

fn root_peer(stream: &UnixStream) -> bool {
    seeddesk_filesystem::socket_peer::peer_uid(stream)
        .is_ok_and(seeddesk_core::host_software::polkit_socket_peer_is_root)
}

fn write_helper_start(
    input: &mut impl Write,
    call: &AuthenticationCall,
    activated: bool,
) -> io::Result<()> {
    // The socket-activated helper reads account then cookie from its stream;
    // the setuid helper already received the account as its sole argument.
    if activated {
        writeln!(input, "{}", call.account)?;
    }
    writeln!(input, "{}", call.cookie.as_str())?;
    input.flush()
}

/// Authenticated desktop-service request whose wait must not block the helper's
/// information/completion reader.
/// One anchor exists per helper UI lifetime; dropping it ends and joins its call before releasing
/// `HelperConnection`.
#[derive(Default)]
struct RelayProgress {
    admitted: bool,
    finished: bool,
    answer: Option<RelayAnswer>,
    pending: Option<HelperView>,
}

impl RelayProgress {
    fn take_update(&mut self) -> Option<HelperView> {
        if self.admitted && !self.finished {
            self.pending.take()
        } else {
            None
        }
    }
}

#[derive(Default)]
struct RelaySignal {
    progress: seeddesk_wait::Shared<RelayProgress>,
    wake_fd: seeddesk_wait::Signal,
}

impl RelaySignal {
    fn notify(&self) {
        self.progress.notify_all();
        self.wake_fd.notify();
    }
}

static PROMPT_ADMISSION: Mutex<Option<(u64, Weak<RelaySignal>)>> = Mutex::new(None);

pub fn admit_prompt(conversation: u64) {
    let signal = PROMPT_ADMISSION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .filter(|(current, _)| *current == conversation)
        .and_then(|(_, signal)| signal.upgrade());
    if let Some(signal) = signal {
        signal.progress.update(|progress| progress.admitted = true);
        signal.wake_fd.notify();
    }
}

fn notify_prompt_cancelled() {
    let signal = PROMPT_ADMISSION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .and_then(|(_, signal)| signal.upgrade());
    if let Some(signal) = signal {
        signal.notify();
    }
}

struct PromptRelay {
    conversation: u64,
    stop: Arc<AtomicBool>,
    signal: Arc<RelaySignal>,
    thread: Option<JoinHandle<()>>,
    updater: Option<JoinHandle<()>>,
}

impl PromptRelay {
    fn open(call: &AuthenticationCall, socket: &Path, view: &HelperView) -> Option<Self> {
        let conversation = NEXT_CONVERSATION
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                Some(next.wrapping_add(1).max(1))
            })
            .unwrap_or(1)
            .max(1);
        let body = serde_json::to_vec(&RelayCall::Authentication {
            version: RELAY_VERSION,
            conversation,
            process_pid: call.process.pid,
            process_start_ticks: call.process.start_ticks,
            action: call.action.clone(),
            account: call.account.clone(),
            prompt: view.prompt.clone(),
            notes: view.notes.clone(),
            info_only: view.info_only,
            factor_error: view.factor_error,
        })
        .ok()?;
        let signal = Arc::new(RelaySignal::default());
        *PROMPT_ADMISSION.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((conversation, Arc::downgrade(&signal)));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_signal = Arc::clone(&signal);
        let path = socket.to_owned();
        let pid = call.process.pid;
        let mut relay = Self {
            conversation,
            stop,
            signal,
            thread: None,
            updater: None,
        };
        relay.thread = Some(
            thread::Builder::new()
                .name("seeddesk-polkit-prompt".to_owned())
                .spawn(move || {
                    let answer = desktop_service::call_from_active_desktop(
                        &path,
                        &body,
                        Some(pid),
                        PROMPT_TIMEOUT,
                        &worker_stop,
                    )
                    .ok()
                    .and_then(|answer| serde_json::from_slice::<RelayAnswer>(&answer).ok());
                    worker_signal.progress.update(|progress| {
                        if !progress.finished {
                            progress.answer = answer;
                            progress.finished = true;
                        }
                    });
                    worker_signal.wake_fd.notify();
                })
                .ok()?,
        );
        let worker_signal = Arc::clone(&relay.signal);
        let worker_stop = Arc::clone(&relay.stop);
        let path = socket.to_owned();
        let process = call.process;
        relay.updater = Some(
            thread::Builder::new()
                .name("seeddesk-polkit-update".to_owned())
                .spawn(move || {
                    let pinned = seeddesk_wait::Process::pin(process.pid)
                        .ok()
                        .flatten()
                        .filter(|_| same_process(process));
                    let wake = worker_signal.wake_fd.subscribe().ok();
                    loop {
                        if let Some(wake) = &wake {
                            let _ = wake.clear();
                        }
                        let mut progress = worker_signal.progress.lock();
                        if !progress.finished
                            && !worker_stop.load(Ordering::Acquire)
                            && same_process(process)
                            && (!progress.admitted || progress.pending.is_none())
                        {
                            if let (Some(proc_fd), Some(wake)) = (&pinned, &wake) {
                                drop(progress);
                                let _ = seeddesk_wait::first_ready(
                                    &[
                                        (wake.as_fd(), seeddesk_wait::Interest::Readable),
                                        (proc_fd.as_fd(), seeddesk_wait::Interest::Readable),
                                    ],
                                    &seeddesk_wait::Forever,
                                );
                                continue;
                            }
                            let _ = worker_signal.progress.wait_until_guard(
                                progress,
                                &seeddesk_wait::Once::after(AGENT_POLL),
                                |progress| {
                                    progress.finished
                                        || worker_stop.load(Ordering::Acquire)
                                        || !same_process(process)
                                        || (progress.admitted && progress.pending.is_some())
                                },
                            );
                            continue;
                        }
                        if progress.finished
                            || worker_stop.load(Ordering::Acquire)
                            || !same_process(process)
                        {
                            break;
                        }
                        let Some(view) = progress.take_update() else {
                            continue;
                        };
                        drop(progress);
                        let body = serde_json::to_vec(&RelayCall::AuthenticationUpdate {
                            version: RELAY_VERSION,
                            conversation,
                            process_pid: process.pid,
                            process_start_ticks: process.start_ticks,
                            prompt: view.prompt,
                            notes: view.notes,
                            info_only: view.info_only,
                            factor_error: view.factor_error,
                        })
                        .expect("serialize bounded helper metadata");
                        let ready = desktop_service::call_from_active_desktop(
                            &path,
                            &body,
                            Some(process.pid),
                            PROMPT_TIMEOUT,
                            &worker_stop,
                        )
                        .ok()
                        .and_then(|body| serde_json::from_slice::<RelayAnswer>(&body).ok())
                            == Some(RelayAnswer::Ready {
                                version: RELAY_VERSION,
                            });
                        if !ready {
                            worker_stop.store(true, Ordering::Release);
                            worker_signal.progress.update(|progress| {
                                if !progress.finished {
                                    progress.finished = true;
                                    progress.answer = None;
                                }
                            });
                            worker_signal.wake_fd.notify();
                            break;
                        }
                    }
                })
                .ok()?,
        );
        Some(relay)
    }

    fn finished(&self) -> bool {
        self.signal.progress.lock().finished
    }

    /// The helper reader only queues bounded metadata. The updater's admission
    /// condition establishes ordering and coalesces newer information while a
    /// previous update is still in flight.
    fn update(&self, view: &HelperView) -> bool {
        let updated = self.signal.progress.update(|progress| {
            if progress.finished {
                return false;
            }
            progress.pending = Some(view.clone());
            true
        });
        if updated {
            self.signal.wake_fd.notify();
        }
        updated
    }

    fn answer(&self, call: &AuthenticationCall, cancelled: &AtomicBool) -> Option<RelayAnswer> {
        let pinned = seeddesk_wait::Process::pin(call.process.pid)
            .ok()
            .flatten()
            .filter(|_| same_process(call.process));
        let wake = self.signal.wake_fd.subscribe().ok();
        loop {
            if let Some(wake) = &wake {
                let _ = wake.clear();
            }
            let progress = self.signal.progress.lock();
            if cancelled.load(Ordering::Acquire) || !same_process(call.process) {
                return None;
            }
            if progress.finished {
                return progress.answer.clone();
            }
            if let (Some(proc_fd), Some(wake)) = (&pinned, &wake) {
                drop(progress);
                let _ = seeddesk_wait::first_ready(
                    &[
                        (wake.as_fd(), seeddesk_wait::Interest::Readable),
                        (proc_fd.as_fd(), seeddesk_wait::Interest::Readable),
                    ],
                    &seeddesk_wait::Forever,
                );
            } else {
                let _ = self.signal.progress.wait_until_guard(
                    progress,
                    &seeddesk_wait::Once::after(AGENT_POLL),
                    |progress| {
                        progress.finished
                            || cancelled.load(Ordering::Acquire)
                            || !same_process(call.process)
                    },
                );
            }
        }
    }
}

impl Drop for PromptRelay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.signal.notify();
        if let Some(updater) = self.updater.take() {
            let _ = updater.join();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let mut admission = PROMPT_ADMISSION.lock().unwrap_or_else(|p| p.into_inner());
        if admission
            .as_ref()
            .is_some_and(|(current, _)| *current == self.conversation)
        {
            *admission = None;
        }
        clear_secret(Some(self.conversation));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HelperView {
    prompt: String,
    notes: Vec<String>,
    info_only: bool,
    factor_error: bool,
}

/// Bounded helper metadata, shared by the real reader and deterministic event
/// fixtures. Information is live immediately, rather than waiting for ECHO.
#[derive(Default)]
struct HelperMessages {
    notes: Vec<String>,
}

impl HelperMessages {
    fn view(&mut self, line: &str) -> Result<Option<HelperView>, ()> {
        let (keyword, escaped) = line.split_once(' ').unwrap_or((line, ""));
        let (info_only, factor_error) = match keyword {
            "PAM_PROMPT_ECHO_OFF" | "PAM_PROMPT_ECHO_ON" => (false, false),
            "PAM_ERROR_MSG" => (true, true),
            "PAM_TEXT_INFO" => (true, false),
            "SUCCESS" | "FAILURE" => return Ok(None),
            _ => return Err(()),
        };
        let text = unescape_helper_text(escaped).and_then(|text| {
            display_text(
                &text,
                if info_only {
                    "Follow the authentication instructions"
                } else {
                    "Password"
                },
            )
        })?;
        let prompt = if info_only {
            if self.notes.len() == MAX_PAM_NOTES {
                self.notes.remove(0);
            }
            self.notes.push(text);
            "Follow the authentication instructions".to_owned()
        } else {
            text
        };
        let notes = self.notes.clone();
        if !info_only {
            self.notes.clear();
        }
        Ok(Some(HelperView {
            prompt,
            notes,
            info_only,
            factor_error,
        }))
    }
}

trait AuthenticationUi {
    fn present(&mut self, view: &HelperView) -> bool;
    fn finished(&self) -> bool;
    fn credential(&mut self) -> Option<SecretText>;
}

struct HelperUi<'a> {
    call: &'a AuthenticationCall,
    socket: &'a Path,
    cancelled: &'a AtomicBool,
    relay: Option<PromptRelay>,
}

impl AuthenticationUi for HelperUi<'_> {
    fn present(&mut self, view: &HelperView) -> bool {
        if let Some(relay) = &self.relay {
            relay.update(view)
        } else {
            self.relay = PromptRelay::open(self.call, self.socket, view);
            self.relay.is_some()
        }
    }
    fn finished(&self) -> bool {
        self.relay.as_ref().is_some_and(PromptRelay::finished)
    }
    fn credential(&mut self) -> Option<SecretText> {
        let relay = self.relay.take()?;
        if relay.answer(self.call, self.cancelled)
            != Some(RelayAnswer::Submit {
                version: RELAY_VERSION,
            })
        {
            return None;
        }
        take_secret(relay.conversation)
    }
}

fn helper_conversation(
    call: &AuthenticationCall,
    socket: &Path,
    cancelled: &AtomicBool,
    input: &mut fs::File,
    output: &mut fs::File,
) -> ConversationOutcome {
    let mut reader = HelperReader::new(output);
    let mut ui = HelperUi {
        call,
        socket,
        cancelled,
        relay: None,
    };
    drive_helper_conversation(
        &mut ui,
        |ui| reader.line_while(cancelled, call.process, || ui.finished()),
        |secret| {
            if cancelled.load(Ordering::Acquire) || !same_process(call.process) {
                return false;
            }
            writeln!(input, "{secret}")
                .and_then(|()| input.flush())
                .is_ok()
        },
    )
}

fn drive_helper_conversation<U: AuthenticationUi>(
    ui: &mut U,
    mut read: impl FnMut(&U) -> std::result::Result<Option<String>, HelperRead>,
    mut send: impl FnMut(&str) -> bool,
) -> ConversationOutcome {
    let mut messages = HelperMessages::default();
    for _ in 0..MAX_HELPER_STEPS {
        if ui.finished() {
            return ConversationOutcome::Cancelled;
        }
        let line = match read(ui) {
            Ok(Some(line)) => line,
            Ok(None) | Err(HelperRead::Failed) => return ConversationOutcome::Completed,
            Err(HelperRead::Cancelled) => return ConversationOutcome::Cancelled,
        };
        if ui.finished() {
            return ConversationOutcome::Cancelled;
        }
        let view = match messages.view(&line) {
            Ok(Some(view)) => view,
            Ok(None) | Err(()) => return ConversationOutcome::Completed,
        };
        if !ui.present(&view) {
            return ConversationOutcome::Cancelled;
        }
        if !view.info_only {
            let Some(secret) = ui.credential() else {
                return ConversationOutcome::Cancelled;
            };
            let written = send(secret.as_str());
            // Zeroes and unmaps the submitted copy as soon as it is written.
            drop(secret);
            if !written {
                return ConversationOutcome::Cancelled;
            }
        }
    }
    ConversationOutcome::Completed
}

fn end_helper(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelperRead {
    Cancelled,
    Failed,
}

struct HelperReader<'a> {
    output: &'a mut fs::File,
    pending: Vec<u8>,
    ended: bool,
}

impl<'a> HelperReader<'a> {
    fn new(output: &'a mut fs::File) -> Self {
        Self {
            output,
            pending: Vec::new(),
            ended: false,
        }
    }

    fn line_while(
        &mut self,
        cancelled: &AtomicBool,
        process: ProcessIdentity,
        mut ui_finished: impl FnMut() -> bool,
    ) -> std::result::Result<Option<String>, HelperRead> {
        loop {
            if cancelled.load(Ordering::Acquire) || !same_process(process) || ui_finished() {
                return Err(HelperRead::Cancelled);
            }
            if let Some(newline) = self.pending.iter().position(|byte| *byte == b'\n') {
                if newline > MAX_HELPER_LINE_BYTES {
                    return Err(HelperRead::Failed);
                }
                let mut line = self.pending.drain(..=newline).collect::<Vec<_>>();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return String::from_utf8(line)
                    .map(Some)
                    .map_err(|_| HelperRead::Failed);
            }
            if self.pending.len() > MAX_HELPER_LINE_BYTES {
                return Err(HelperRead::Failed);
            }
            if self.ended {
                if self.pending.is_empty() {
                    return Ok(None);
                }
                return Err(HelperRead::Failed);
            }
            let mut watched = libc::pollfd {
                fd: self.output.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let result = unsafe {
                // SAFETY: one initialized pollfd is writable for the call.
                libc::poll(&raw mut watched, 1, 50)
            };
            if result < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(HelperRead::Failed);
            }
            if result == 0 {
                continue;
            }
            if watched.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                return Err(HelperRead::Failed);
            }
            let mut bytes = [0_u8; 1024];
            match self.output.read(&mut bytes) {
                Ok(0) => self.ended = true,
                Ok(read) => self.pending.extend_from_slice(&bytes[..read]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(HelperRead::Failed),
            }
        }
    }
}

/// Decodes the `g_strescape` text emitted by polkit-agent-helper-1.
fn unescape_helper_text(escaped: &str) -> std::result::Result<String, ()> {
    let bytes = escaped.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len().min(MAX_DISPLAY_TEXT_BYTES));
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        index += 1;
        if byte != b'\\' {
            decoded.push(byte);
        } else {
            let escaped = *bytes.get(index).ok_or(())?;
            index += 1;
            decoded.push(match escaped {
                b'b' => 8,
                b'f' => 12,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'v' => 11,
                b'\\' | b'"' => escaped,
                b'0'..=b'7' => {
                    let mut value = escaped - b'0';
                    for _ in 0..2 {
                        let Some(next @ b'0'..=b'7') = bytes.get(index).copied() else {
                            break;
                        };
                        index += 1;
                        value = value.saturating_mul(8).saturating_add(next - b'0');
                    }
                    value
                }
                other => other,
            });
        }
        if decoded.len() > MAX_DISPLAY_TEXT_BYTES {
            return Err(());
        }
    }
    String::from_utf8(decoded).map_err(|_| ())
}

const INTROSPECTION: &str = concat!(
    "<node>",
    "<interface name=\"org.freedesktop.PolicyKit1.AuthenticationAgent\">",
    "<method name=\"BeginAuthentication\">",
    "<arg type=\"s\" name=\"action_id\" direction=\"in\"/>",
    "<arg type=\"s\" name=\"message\" direction=\"in\"/>",
    "<arg type=\"s\" name=\"icon_name\" direction=\"in\"/>",
    "<arg type=\"a{ss}\" name=\"details\" direction=\"in\"/>",
    "<arg type=\"s\" name=\"cookie\" direction=\"in\"/>",
    "<arg type=\"a(sa{sv})\" name=\"identities\" direction=\"in\"/>",
    "</method>",
    "<method name=\"CancelAuthentication\">",
    "<arg type=\"s\" name=\"cookie\" direction=\"in\"/>",
    "</method>",
    "</interface>",
    "</node>",
);

#[cfg(test)]
mod tests {
    #[test]
    fn stopping_the_agent_ends_its_wait_at_once() {
        let stop = super::AgentStop {
            raised: std::sync::atomic::AtomicBool::new(false),
            wake: seeddesk_wait::Wake::new().unwrap(),
        };
        stop.raise();
        assert!(stop.is_raised());
        // A backoff no test would wait out ends at once, because the wake is
        // readable: the test finishing at all is the assertion.
        super::wait_or_stop(&stop, std::time::Duration::from_secs(3600));
    }

    use super::*;
    use seeddesk_core::desktop_protocol::MAX_SESSION_SECRET_BYTES;
    use std::path::PathBuf;

    fn identity(kind: &str, uid: u32) -> Value {
        Value::Struct(vec![
            Value::Str(kind.to_owned()),
            Value::Array {
                element: "{sv}".to_owned(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("uid".to_owned())),
                    Box::new(Value::Variant(Box::new(Value::Uint32(uid)))),
                )],
            },
        ])
    }

    fn identities(items: Vec<Value>) -> Value {
        Value::Array {
            element: "(sa{sv})".to_owned(),
            items,
        }
    }

    fn authentication_message(cookie: &str) -> Message {
        let pid = std::process::id();
        let mut message = Message::call(
            AUTHORITY_SERVICE,
            AGENT_PATH,
            AGENT_INTERFACE,
            "BeginAuthentication",
        )
        .with_body(vec![
            Value::Str("org.seeddesk.tests.change-settings".to_owned()),
            Value::Str("Change protected test settings".to_owned()),
            Value::Str("preferences-system".to_owned()),
            Value::Array {
                element: "{ss}".to_owned(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("polkit.subject-pid".to_owned())),
                    Box::new(Value::Str(pid.to_string())),
                )],
            },
            Value::Str(cookie.to_owned()),
            identities(vec![identity("unix-user", current_uid())]),
        ]);
        message.serial = 9;
        message.sender = Some(":1.7".to_owned());
        message
    }

    #[test]
    fn the_real_logind_session_is_read_from_the_process_cgroup() {
        assert_eq!(
            parse_session_id("0::/user.slice/user-1000.slice/session-3.scope\n").as_deref(),
            Some("3")
        );
        assert_eq!(
            parse_session_id("0::/user.slice/session-c2.scope/app.slice/a.scope\n").as_deref(),
            Some("c2")
        );
        assert_eq!(
            parse_session_id("0::/system.slice/seeddesk.service\n"),
            None
        );
        assert_eq!(parse_session_id("0::/session-.scope\n"), None);
    }

    #[test]
    fn policykit_registration_uses_its_documented_string_path_signature() {
        let signature = registration_arguments("c2")
            .iter()
            .map(Value::signature)
            .collect::<String>();
        assert_eq!(signature, "(sa{sv})ss");
    }

    fn fixture_call() -> AuthenticationCall {
        let pid = std::process::id();
        AuthenticationCall {
            action: "Fixture authorization".into(),
            account: "fixture-account".into(),
            cookie: Arc::new(AuthenticationCookie("fixture-cookie".into())),
            process: ProcessIdentity {
                pid,
                start_ticks: process_start_ticks(pid).unwrap(),
            },
        }
    }

    #[test]
    fn the_helper_transport_sends_the_cookie_and_socket_account_on_its_input() {
        let call = fixture_call();
        let mut input = Vec::new();
        write_helper_start(&mut input, &call, false).unwrap();
        assert_eq!(input, b"fixture-cookie\n");
        input.clear();
        write_helper_start(&mut input, &call, true).unwrap();
        assert_eq!(input, b"fixture-account\nfixture-cookie\n");
    }

    #[test]
    fn a_socket_conversation_reads_the_same_result_and_ends_every_descriptor() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let mut helper = HelperConnection {
            input: fs::File::from(OwnedFd::from(stream.try_clone().unwrap())),
            output: fs::File::from(OwnedFd::from(stream.try_clone().unwrap())),
            child: None,
            socket: Some(seeddesk_core::socket_end::EndOnDrop::new(stream)),
        };
        let call = fixture_call();
        write_helper_start(&mut helper.input, &call, true).unwrap();
        peer.write_all(b"FAILURE\n").unwrap();
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            helper_conversation(
                &call,
                Path::new("/unused-fixture-relay"),
                &cancelled,
                &mut helper.input,
                &mut helper.output
            ),
            ConversationOutcome::Completed
        );
        let mut header = vec![0; b"fixture-account\nfixture-cookie\n".len()];
        peer.read_exact(&mut header).unwrap();
        assert_eq!(header, b"fixture-account\nfixture-cookie\n");
        // Copies are deliberately still alive when cleanup shuts down the socket.
        let copies = helper.input.try_clone().unwrap();
        drop(helper);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        drop(copies);
    }

    #[test]
    fn an_untrusted_socket_peer_receives_no_account_or_cookie_before_fallback() {
        for fallback in [None, Some(PathBuf::from("/bin/true"))] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("helper.socket");
            let listener = seeddesk_core::socket_end::EndOnDrop::new(
                std::os::unix::net::UnixListener::bind(&path).unwrap(),
            );
            let mut helper = HelperConnection::open_with(
                "fixture-account",
                seeddesk_core::host_software::PolkitTransports {
                    socket: Some(path),
                    setuid_helper: fallback.clone(),
                },
                |stream| {
                    // Exercise the actual SO_PEERCRED read as well as a deterministic
                    // non-root credential, including when this suite runs as root.
                    assert_eq!(root_peer(stream), current_uid() == 0);
                    seeddesk_core::host_software::polkit_socket_peer_is_root(1000)
                },
            );
            let (mut peer, _) = listener.accept().unwrap();
            // Shutdown must end every inherited descriptor, without sending
            // the socket account or cookie, before any fallback is used.
            assert_eq!(peer.read(&mut [0; 64]).unwrap(), 0);
            assert_eq!(helper.is_some(), fallback.is_some());
            if let Some(helper) = &mut helper {
                assert!(helper.socket.is_none());
                assert!(helper.child.is_some());
            }
            drop(helper);
        }
    }

    #[test]
    fn a_socket_cancellation_does_not_wait_for_a_pam_prompt() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let mut helper = HelperConnection {
            input: fs::File::from(OwnedFd::from(stream.try_clone().unwrap())),
            output: fs::File::from(OwnedFd::from(stream.try_clone().unwrap())),
            child: None,
            socket: Some(seeddesk_core::socket_end::EndOnDrop::new(stream)),
        };
        let call = fixture_call();
        write_helper_start(&mut helper.input, &call, true).unwrap();
        assert_eq!(
            helper_conversation(
                &call,
                Path::new("/unused-fixture-relay"),
                &AtomicBool::new(true),
                &mut helper.input,
                &mut helper.output
            ),
            ConversationOutcome::Cancelled
        );
        assert_eq!(
            root_peer(helper.socket.as_ref().unwrap()),
            current_uid() == 0
        );
        drop(helper);
        let mut sent = Vec::new();
        peer.read_to_end(&mut sent).unwrap();
        // Cancellation sends EOF after the transport header, never an empty
        // credential line for PAM to interpret as a submitted password.
        assert_eq!(sent, b"fixture-account\nfixture-cookie\n");
    }

    #[test]
    fn the_session_user_is_preferred_only_when_polkit_permitted_it() {
        let offered = identities(vec![
            identity("unix-group", 27),
            identity("unix-user", 0),
            identity("unix-user", 1000),
        ]);
        assert_eq!(choose_identity(&offered, 1000), Some(1000));
        assert_eq!(choose_identity(&offered, 4242), Some(0));
        assert_eq!(choose_identity(&identities(Vec::new()), 1000), None);
    }

    #[test]
    fn a_begin_call_is_accepted_only_with_a_live_bounded_subject() {
        let call = parse_authentication(&authentication_message("cookie-1")).unwrap();
        assert_eq!(call.action, "Change protected test settings");
        assert_eq!(call.process.pid, std::process::id());
        assert!(call.process.start_ticks > 0);
        assert_eq!(call.account, user_name(current_uid()).unwrap());

        let mut missing = authentication_message("cookie-2");
        missing.body[3] = Value::Array {
            element: "{ss}".to_owned(),
            items: Vec::new(),
        };
        assert!(parse_authentication(&missing).is_err());

        let mut unbounded = authentication_message("cookie-3");
        unbounded.body[1] = Value::Str("x".repeat(MAX_DISPLAY_TEXT_BYTES + 1));
        assert!(parse_authentication(&unbounded).is_err());
    }

    #[test]
    fn every_offered_identity_is_validated_before_one_is_used() {
        let malformed = Value::Struct(vec![
            Value::Str("unix-user".to_owned()),
            Value::Array {
                element: "{sv}".to_owned(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("uid".to_owned())),
                    Box::new(Value::Variant(Box::new(Value::Str(
                        "x".repeat(MAX_ACCOUNT_BYTES + 1),
                    )))),
                )],
            },
        ]);
        assert_eq!(
            choose_identity(
                &identities(vec![identity("unix-user", current_uid()), malformed]),
                current_uid(),
            ),
            None,
            "a preferred first entry must not hide an unbounded trailing one"
        );
    }

    #[test]
    fn authentication_admission_is_fifo_unique_and_bounded() {
        let mut queue = VecDeque::new();
        assert!(admit_authentication(authentication_message("same"), &mut queue, None).is_none());
        let duplicate = admit_authentication(authentication_message("same"), &mut queue, None)
            .expect("a duplicate cookie is refused");
        assert_eq!(duplicate.kind, MessageKind::Error);
        for index in 1..MAX_PENDING_AUTHENTICATIONS {
            let cookie = format!("cookie-{index}");
            assert!(
                admit_authentication(authentication_message(&cookie), &mut queue, None).is_none()
            );
        }
        assert_eq!(queue.len(), MAX_PENDING_AUTHENTICATIONS);
        let first = queue.front().unwrap();
        assert_eq!(first.call.cookie.as_str(), "same");
        assert_eq!(first.method.body.get(4).and_then(Value::as_str), Some(""));
        assert!(
            admit_authentication(authentication_message("overflow"), &mut queue, None).is_some()
        );
    }

    #[test]
    fn helper_text_uses_polkit_glib_escaping_and_stays_bounded() {
        assert_eq!(
            unescape_helper_text(r"Password\072 \134 ready").unwrap(),
            "Password: \\ ready"
        );
        assert!(unescape_helper_text("x\\").is_err());
        assert!(unescape_helper_text(&"x".repeat(MAX_DISPLAY_TEXT_BYTES + 1)).is_err());
    }

    #[test]
    fn a_secret_never_enters_the_relay_payload() {
        let _serial = hold_test_secret();
        let conversation = 44;
        begin_secret(conversation);
        for character in "the-test-secret".chars() {
            append_secret(conversation, character);
        }
        let encoded = serde_json::to_string(&RelayCall::Authentication {
            version: RELAY_VERSION,
            conversation,
            process_pid: 90,
            process_start_ticks: 900,
            action: "change system settings".to_owned(),
            account: "seedtest".to_owned(),
            prompt: "Password".to_owned(),
            notes: Vec::new(),
            info_only: false,
            factor_error: false,
        })
        .unwrap();
        assert!(!encoded.contains("the-test-secret"));
        let taken = take_secret(conversation).expect("process-local secret");
        assert_eq!(taken.as_str(), "the-test-secret");
    }

    #[test]
    fn secret_edits_are_conversation_scoped_and_bounded() {
        let _serial = hold_test_secret();
        begin_secret(7);
        assert_eq!(append_secret(8, 'x'), 0);
        for _ in 0..(MAX_SESSION_SECRET_BYTES + 20) {
            append_secret(7, 'a');
        }
        assert_eq!(secret_len(7), MAX_SESSION_SECRET_BYTES);
        assert_eq!(secret_len(8), 0);
        let secret = take_secret(7).unwrap();
        assert_eq!(secret.as_str(), "a".repeat(MAX_SESSION_SECRET_BYTES));
    }

    #[test]
    fn editing_a_multibyte_secret_preserves_character_boundaries() {
        let _serial = hold_test_secret();
        begin_secret(17);
        append_secret(17, 'a');
        append_secret(17, 'é');
        assert_eq!(pop_secret(17), 1);
        assert_eq!(take_secret(17).unwrap().as_str(), "a");
    }
}

#[cfg(test)]
#[path = "polkit_factor_tests.rs"]
mod factor_tests;

/// Select the isolated credential fixture for this test thread only.
#[cfg(feature = "test-support")]
pub fn use_test_secret() {
    TEST_SECRET_ACTIVE.with(|active| active.set(true));
}
