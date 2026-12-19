//! Starts the user's recorded app choice directly rather than via the system opener, whose desktop
//! detection quietly picks a different program on unrecognised sessions. Only the system opener's
//! two definitive "no handler" outcomes reach the SeedDesk fallback so broken distro defaults
//! cannot strand files.

use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const XDG_OPEN: &str = "/usr/bin/xdg-open";
const OPEN_HELPER_ENVIRONMENT: &str = "SEEDDESK_OPEN_HELPER";
const OPEN_RESOURCE_ARGUMENT: &str = "--seeddesk-open-resource";
const OPEN_VERDICT: Duration = Duration::from_millis(2500);
/// Set to `1` by a session holder whose resource helper can report why an
/// open failed. Only such a helper is handed a report socket.
const OPEN_REPORT_CAPABILITY_ENVIRONMENT: &str = "SEEDDESK_OPEN_HELPER_REPORT";
/// Names, to the helper, the descriptor its report socket arrived at,
/// which is above standard input, output and error.
const OPEN_REPORT_FD_ENVIRONMENT: &str = "SEEDDESK_OPEN_REPORT_FD";
/// The lowest descriptor a report socket is handed over at, the first one
/// after standard input, output and error, which the child's own standard
/// streams replace.
const OPEN_REPORT_LOWEST_FD: RawFd = 3;
/// Wire format (must match session holder): one `SOCK_SEQPACKET` record of version byte,
/// [`OPEN_REPORT_OPENED`] or [`OPEN_REPORT_FAILED`], and (for failures only) UTF-8 explanation, at
/// most [`OPEN_REPORT_MAX_BYTES`] total.
const OPEN_REPORT_VERSION: u8 = 1;
const OPEN_REPORT_OPENED: u8 = 0;
const OPEN_REPORT_FAILED: u8 = 1;
const OPEN_REPORT_MAX_BYTES: usize = 16 * 1024;

const OPEN_FILE_SERVICE_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
enum SystemOpenFailure {
    Exit(Option<i32>),
    Start(String),
    Wait(String),
}

impl SystemOpenFailure {
    fn allows_fallback(&self) -> bool {
        matches!(self, Self::Exit(Some(3 | 4)))
    }

    fn explain_resource(&self) -> String {
        match self {
            Self::Exit(Some(2)) => "that resource is no longer available".into(),
            Self::Exit(Some(3)) => {
                "this machine has nothing registered to open that resource".into()
            }
            Self::Exit(Some(4)) => {
                "the program registered for that resource would not start".into()
            }
            Self::Start(reason) => {
                format!("this machine's resource opener would not start: {reason}")
            }
            _ => self.explain(),
        }
    }

    fn explain(&self) -> String {
        match self {
            Self::Exit(Some(1)) => "the opening program did not understand the request".to_owned(),
            Self::Exit(Some(2)) => "that file is no longer there".to_owned(),
            Self::Exit(Some(3)) => {
                "this machine has nothing registered to open that kind of file".to_owned()
            }
            Self::Exit(Some(4)) => {
                "the program registered for that kind of file would not start".to_owned()
            }
            Self::Exit(Some(other)) => format!("the opening program gave up with code {other}"),
            Self::Exit(None) => "the opening program ended unexpectedly".to_owned(),
            Self::Start(reason) => format!("this machine's file opener would not start: {reason}"),
            Self::Wait(reason) => format!("the opening program could not be waited for: {reason}"),
        }
    }
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct OpenFileRequest<'a> {
    service: &'static str,
    version: u32,
    mime_type: &'a str,
    path: &'a [u8],
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum OpenFileReply {
    Opened { version: u32, application: String },
    Unavailable { version: u32, reason: String },
}

/// Whether `answer` says the open-file request was not taken from this
/// program at all: in the form of the relay a sandboxed program speaks
/// through, or of the desktop itself.
fn refused(answer: &[u8]) -> bool {
    let Ok(answer) = serde_json::from_slice::<serde_json::Value>(answer) else {
        return false;
    };
    let refuses =
        |value: &serde_json::Value, key| value[key] == "refused" && value["reason"].is_string();
    refuses(&answer, "result") || refuses(&answer["reply"], "outcome")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FallbackFailure {
    /// The desktop does not look for one on this program's behalf.
    Refused,
    Explained(String),
}

impl From<String> for FallbackFailure {
    fn from(reason: String) -> Self {
        Self::Explained(reason)
    }
}

/// Hands `path` to the user's chosen app or a SeedDesk fallback; any one-use `activation_token`
/// goes only to the session-local resource opener (or falls back to `xdg-open` on older sessions).
/// Errors if the chosen handler fails, the file type is unknown, or no fallback exists.
pub fn open_with_activation(path: &Path, activation_token: Option<&str>) -> Result<(), String> {
    open_checked(path, activation_token, Checks::default()).map(|_| ())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Checks {
    pub could_run: bool,
    /// The browser shows a picture for it, made from its first bytes.
    pub shows_picture: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Question {
    /// Mode and type both indicate a program (ask to run, open, or cancel). `usual_program_runs_it`
    /// means opening runs it via a handler (e.g. a Windows compatibility layer), so Open asks which
    /// program first.
    Run {
        usual_program_runs_it: bool,
    },
    NotAPicture {
        kind: String,
    },
}

/// Checks `checks` against the file's type, returning `Some(Question)` without opening if they
/// conflict. Queries the file type once so the check and open use the same type; errors as
/// [`open_with_activation`].
pub fn open_checked(
    path: &Path,
    activation_token: Option<&str>,
    checks: Checks,
) -> Result<Option<Question>, String> {
    use seeddesk_tool_sandbox::file_type::{
        is_program, program_runs_its_file, runs_when_opened, Databases,
    };
    let runs_when_opened = |kind: &str| runs_when_opened(kind, &Databases::of_this_process());
    let program_runs_its_file =
        |program: &str| program_runs_its_file(program, &Databases::of_this_process());
    let kind = query_mime_type(path);
    if let Ok(kind) = &kind {
        let is_program = |kind: &str| is_program(kind, &Databases::of_this_process());
        if let Some(mut question) = question(kind, checks, is_program) {
            if let Question::Run {
                usual_program_runs_it,
            } = &mut question
            {
                *usual_program_runs_it = runs_when_opened(kind);
            }
            return Ok(Some(question));
        }
    }
    open_with(
        path,
        |path| machine_open(path, activation_token),
        |_| kind,
        |mime_type| {
            recorded_choice(
                mime_type,
                runs_when_opened,
                program_runs_its_file,
                explicit_user_default,
            )
        },
        request_seeddesk_fallback,
        |path, mime_type, association| {
            crate::open_with::open_recorded(path, mime_type, association).map(|_| ())
        },
    )
    .map(|()| None)
}

/// Returns `Run` only when both mode and type indicate a program, because archives and USB drives
/// set executable mode on non-programs like `Invoice.pdf`. Triggers `NotAPicture` for any type
/// other than image/video/audio (whose thumbnails are content-derived) to catch disguised files.
fn question(kind: &str, checks: Checks, is_program: impl FnOnce(&str) -> bool) -> Option<Question> {
    if checks.could_run && is_program(kind) {
        return Some(Question::Run {
            usual_program_runs_it: false,
        });
    }
    let media = ["image/", "video/", "audio/"];
    if checks.shows_picture && !media.iter().any(|family| kind.starts_with(family)) {
        return Some(Question::NotAPicture {
            kind: kind.to_owned(),
        });
    }
    None
}

/// Returns the recorded choice for `mime_type`, unless the usual or chosen program executes the
/// file; such files bypass MIME choice and go to the session opener to prompt or honor per-file
/// selection.
fn recorded_choice(
    mime_type: &str,
    runs_when_opened: impl FnOnce(&str) -> bool,
    program_runs_its_file: impl FnOnce(&str) -> bool,
    recorded: impl FnOnce(&str) -> Result<Option<String>, String>,
) -> Result<Option<String>, String> {
    if runs_when_opened(mime_type) {
        return Ok(None);
    }
    Ok(recorded(mime_type)?.filter(|program| !program_runs_its_file(program)))
}

/// Hands a URL or resource and one-use activation token to the session's resource opener (reaching
/// an already-running browser instead of starting a second, else `xdg-open`). Waits briefly for the
/// verdict, so call off the UI thread (use [`start_open_resource`] to avoid blocking).
pub fn open_resource(
    resource: &std::ffi::OsStr,
    activation_token: Option<&str>,
) -> Result<(), String> {
    machine_open(Path::new(resource), activation_token)
        .map_err(|failure| failure.explain_resource())
}

fn machine_open(path: &Path, activation_token: Option<&str>) -> Result<(), SystemOpenFailure> {
    if cfg!(feature = "footage") {
        return recording_machine_open();
    }
    system_open(path, activation_token)
}

/// Emulates xdg-open exit 3 ("nothing registered") so footage builds stay isolated from host apps.
fn recording_machine_open() -> Result<(), SystemOpenFailure> {
    Err(SystemOpenFailure::Exit(Some(3)))
}

#[allow(clippy::too_many_arguments)]
fn open_with<Open, Mime, Choice, Fallback, Chosen>(
    path: &Path,
    open_system: Open,
    mime_type: Mime,
    user_choice: Choice,
    fallback: Fallback,
    open_chosen: Chosen,
) -> Result<(), String>
where
    Open: FnOnce(&Path) -> Result<(), SystemOpenFailure>,
    Mime: FnOnce(&Path) -> Result<String, TypeFailure>,
    Choice: FnOnce(&str) -> Result<Option<String>, String>,
    Fallback: FnOnce(&Path, &str) -> Result<(), FallbackFailure>,
    Chosen: FnOnce(&Path, &str, &str) -> Result<(), String>,
{
    // Non-fatal `mime_type` failures fall through to the ordinary opener as having no recorded
    // choice. Errors where `stops_opening()` is true fail immediately because the ordinary opener
    // would hit the same block.
    let kind = match mime_type(path) {
        Ok(kind) => Some(kind),
        Err(failure) if failure.stops_opening() => {
            return Err(format!(
                "SeedDesk could not tell what kind of file this is ({failure}), so it did not open it. Try again, or open it from an application that supports it."
            ))
        }
        Err(_) => None,
    };
    let chosen = kind
        .as_deref()
        .and_then(|mime_type| user_choice(mime_type).ok().flatten());
    if let (Some(mime_type), Some(association)) = (kind.as_deref(), chosen.as_deref()) {
        match open_chosen(path, mime_type, association) {
            Ok(()) => return Ok(()),
            // If the saved choice fails to start, fall back to the ordinary opener rather than
            // failing outright; if that also fails, report the chosen app's failure instead of
            // replacing it with a SeedDesk app.
            Err(reason) => {
                eprintln!("the saved choice for {mime_type} could not be started: {reason}")
            }
        }
    }
    let failure = match open_system(path) {
        Ok(()) => return Ok(()),
        Err(failure) if failure.allows_fallback() => failure,
        Err(failure) => return Err(failure.explain()),
    };
    let Some(mime_type) = kind else {
        return Err(format!(
            "{} SeedDesk could not identify what kind of file this is. Open it from an application that supports it.",
            failure.explain()
        ));
    };
    if chosen.is_some() {
        return Err(
            "The application you chose for this kind of file would not start. Repair that application or change the default for this file type, then try again."
                .to_owned(),
        );
    }
    fallback(path, &mime_type).map_err(|refusal| match refusal {
        FallbackFailure::Refused => format!(
            "No program on this computer opens this kind of file: {}.",
            failure.explain()
        ),
        FallbackFailure::Explained(reason) => reason,
    })
}

/// Builds an unstarted opener `Command` (session helper if present to reach an already-running
/// instance, else `xdg-open`), passing `resource` as one whole non-shell argument. Forwards
/// `activation_token` via env only if compositor-valid; caller handles spawning and waiting.
pub fn opener(resource: impl AsRef<OsStr>, activation_token: Option<&str>) -> Command {
    opener_through(
        selected_open_helper().as_deref(),
        resource.as_ref(),
        activation_token,
    )
}

/// Spawns [`opener`] for callers that reap the child themselves. Always errors in `footage` builds
/// so clicked links never launch programs on the recording host.
pub fn spawn_opener(
    resource: impl AsRef<OsStr>,
    activation_token: Option<&str>,
) -> std::io::Result<std::process::Child> {
    if cfg!(feature = "footage") {
        return Err(std::io::Error::other(
            SystemOpenFailure::Exit(Some(3)).explain_resource(),
        ));
    }
    opener(resource, activation_token).spawn()
}

fn selected_open_helper() -> Option<OsString> {
    std::env::var_os(OPEN_HELPER_ENVIRONMENT).filter(|helper| valid_open_helper(helper.as_os_str()))
}

fn opener_through(
    helper: Option<&OsStr>,
    resource: &OsStr,
    activation_token: Option<&str>,
) -> Command {
    let mut command = Command::new(helper.unwrap_or_else(|| Path::new(XDG_OPEN).as_os_str()));
    if helper.is_some() {
        command.arg(OPEN_RESOURCE_ARGUMENT);
    }
    command
        .arg(resource)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("XDG_ACTIVATION_TOKEN")
        .env_remove("DESKTOP_STARTUP_ID");
    if let Some(token) = activation_token.filter(|token| {
        !token.is_empty() && token.len() <= 512 && !token.chars().any(char::is_control)
    }) {
        command
            .env("XDG_ACTIVATION_TOKEN", token)
            .env("DESKTOP_STARTUP_ID", token);
    }
    seeddesk_tool_sandbox::descriptor_limit::for_child(&mut command);
    command
}

struct OpenerRequest {
    command: Command,
    reply: Reply,
}

enum Reply {
    /// A caller waiting for the start, then for the verdict within a bound.
    Started(mpsc::Sender<Result<StartedOpener, SystemOpenFailure>>),
    Pending(PendingReply),
}

struct StartedOpener {
    #[cfg(test)]
    pid: u32,
    verdict: seeddesk_wait::Receiver<Result<ExitStatus, SystemOpenFailure>>,
}

struct OwnedOpener {
    child: Child,
    process: Option<seeddesk_wait::Process>,
    ending: Ending,
}

enum Ending {
    Verdict(seeddesk_wait::Sender<Result<ExitStatus, SystemOpenFailure>>),
    Outcome(PendingReply),
}

impl Ending {
    fn finish(self, status: ExitStatus) {
        match self {
            // This verdict also acknowledges that the child was reaped.
            Self::Verdict(verdict) => {
                let _ = verdict.send(Ok(status));
            }
            Self::Outcome(pending) => {
                let outcome = pending_outcome(status, pending.report.as_ref());
                pending.publish(outcome);
            }
        }
    }
}

struct PendingReply {
    outcome: seeddesk_wait::Sender<Result<(), String>>,
    /// This process's end of the helper's report socket, read once the
    /// helper has been reaped and so can write nothing more.
    report: Option<OwnedFd>,
    admission: Admission,
}

impl PendingReply {
    fn publish(self, outcome: Result<(), String>) {
        let Self {
            outcome: sender,
            report,
            admission,
        } = self;
        // Nobody may still be listening: a window that closed first dropped
        // its PendingOpen, and the opener was reaped all the same.
        let _ = sender.send(outcome);
        drop(report);
        // Last, so that `finish_openers` returning means every answer is out.
        drop(admission);
    }
}

/// One opener started through [`start_open_resource`] and not yet reaped,
/// counted until it is.
struct Admission(&'static seeddesk_wait::Shared<usize>);

impl Admission {
    fn new(outstanding: &'static seeddesk_wait::Shared<usize>) -> Self {
        outstanding.update(|count| *count += 1);
        Self(outstanding)
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.0.update(|count| *count -= 1);
    }
}

/// Openers started through [`start_open_resource`] that have not yet been
/// reaped and answered.
static OUTSTANDING: seeddesk_wait::Shared<usize> = seeddesk_wait::Shared::new(0);

fn start_supervisor() -> Result<
    (
        seeddesk_wait::Sender<OpenerRequest>,
        std::thread::JoinHandle<()>,
    ),
    String,
> {
    let (requests, received) =
        seeddesk_wait::sync_channel(32).map_err(|error| error.to_string())?;
    let thread = std::thread::Builder::new()
        .name("resource-openers".into())
        .spawn(move || supervise_openers(received))
        .map_err(|error| error.to_string())?;
    Ok((requests, thread))
}

fn supervisor() -> Result<&'static seeddesk_wait::Sender<OpenerRequest>, String> {
    static SUPERVISOR: OnceLock<Result<seeddesk_wait::Sender<OpenerRequest>, String>> =
        OnceLock::new();
    SUPERVISOR
        .get_or_init(|| start_supervisor().map(|(requests, _thread)| requests))
        .as_ref()
        .map_err(Clone::clone)
}

fn supervise_openers(requests: seeddesk_wait::Receiver<OpenerRequest>) {
    let mut children: Vec<OwnedOpener> = Vec::new();
    let mut closing = false;
    loop {
        loop {
            match requests.try_recv() {
                Ok(request) => admit(request, &mut children),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    closing = true;
                    break;
                }
            }
        }
        let mut index = 0;
        while index < children.len() {
            match children[index].child.try_wait() {
                Ok(Some(status)) => {
                    children.swap_remove(index).ending.finish(status);
                    continue;
                }
                Ok(None) | Err(_) => {
                    if children[index].process.is_none() {
                        children[index].process =
                            seeddesk_wait::Process::of_child(&children[index].child).ok();
                    }
                }
            }
            index += 1;
        }
        if closing && children.is_empty() {
            return;
        }
        let mut fds = Vec::new();
        if !closing {
            fds.push((requests.as_fd(), seeddesk_wait::Interest::Readable));
        }
        for child in &children {
            if let Some(process) = &child.process {
                fds.push((process.as_fd(), seeddesk_wait::Interest::Readable));
            }
        }
        let retry = children.iter().any(|child| child.process.is_none());
        if retry {
            // Registration failure offers no descriptor to wait on. Retain the
            // child and retry registration/reaping without blocking other openers.
            let _ = seeddesk_wait::first_ready(
                &fds,
                &seeddesk_wait::Once::after(Duration::from_millis(100)),
            );
        } else if seeddesk_wait::first_ready(&fds, &seeddesk_wait::Forever).is_err() {
            // Keep ownership on a wait error, and reconstruct the watchers.
            for child in &mut children {
                child.process = None;
            }
        }
    }
}

fn admit(request: OpenerRequest, children: &mut Vec<OwnedOpener>) {
    let OpenerRequest { mut command, reply } = request;
    match reply {
        Reply::Started(started) => {
            // All fallible channel setup happens before anything is spawned.
            let (sent, verdict) = match seeddesk_wait::sync_channel(1) {
                Ok(channel) => channel,
                Err(error) => {
                    let _ = started.send(Err(SystemOpenFailure::Start(error.to_string())));
                    return;
                }
            };
            match command.spawn() {
                Err(error) => {
                    let _ = started.send(Err(SystemOpenFailure::Start(error.to_string())));
                }
                Ok(child) => {
                    #[cfg(test)]
                    let pid = child.id();
                    let process = seeddesk_wait::Process::of_child(&child).ok();
                    children.push(OwnedOpener {
                        child,
                        process,
                        ending: Ending::Verdict(sent),
                    });
                    let _ = started.send(Ok(StartedOpener {
                        #[cfg(test)]
                        pid,
                        verdict,
                    }));
                }
            }
        }
        Reply::Pending(pending) => {
            let spawned = command.spawn();
            // The command still holds this process's copy of the helper's
            // report end; once it is gone, only the started helper has one.
            drop(command);
            match spawned {
                Err(error) => pending.publish(Err(
                    SystemOpenFailure::Start(error.to_string()).explain_resource()
                )),
                Ok(child) => {
                    let process = seeddesk_wait::Process::of_child(&child).ok();
                    children.push(OwnedOpener {
                        child,
                        process,
                        ending: Ending::Outcome(pending),
                    });
                }
            }
        }
    }
}

fn start_opener(
    requests: &seeddesk_wait::Sender<OpenerRequest>,
    command: Command,
) -> Result<StartedOpener, SystemOpenFailure> {
    let (started, acknowledgement) = mpsc::channel();
    requests
        .send(OpenerRequest {
            command,
            reply: Reply::Started(started),
        })
        .map_err(|_| SystemOpenFailure::Start("the opener supervisor stopped".into()))?;
    acknowledgement
        .recv()
        .map_err(|_| SystemOpenFailure::Start("the opener supervisor stopped".into()))?
}

fn opener_verdict(
    started: &StartedOpener,
    bound: &impl seeddesk_wait::Bound,
) -> Result<(), SystemOpenFailure> {
    match started.verdict.recv_within(bound) {
        Ok(Ok(Some(Ok(status)))) if status.success() => Ok(()),
        Ok(Ok(Some(Ok(status)))) => Err(SystemOpenFailure::Exit(status.code())),
        Ok(Ok(Some(Err(error)))) => Err(error),
        Ok(Ok(None)) => Ok(()),
        Ok(Err(_)) => Err(SystemOpenFailure::Wait(
            "the opener supervisor stopped".into(),
        )),
        Err(error) => Err(SystemOpenFailure::Wait(error.to_string())),
    }
}

fn system_open(path: &Path, activation_token: Option<&str>) -> Result<(), SystemOpenFailure> {
    let supervisor = supervisor().map_err(SystemOpenFailure::Start)?;
    let started = start_opener(supervisor, opener(path, activation_token))?;
    // The verdict bound starts after spawn. Ownership lasts until reaping.
    let deadline = Instant::now() + OPEN_VERDICT;
    opener_verdict(&started, &|| {
        deadline.checked_duration_since(Instant::now())
    })
}

/// Tracks an async resource open until the opener ends and is reaped; its fd becomes readable when
/// the outcome is ready for event-loop polling. Dropping it only discards the answer—the opener
/// keeps running and is still reaped.
#[derive(Debug)]
pub struct PendingOpen {
    outcome: seeddesk_wait::Receiver<Result<(), String>>,
    answered: AtomicBool,
}

impl PendingOpen {
    /// Readable once [`PendingOpen::take`] has the outcome.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.outcome.as_fd()
    }

    /// Returns `None` while running, then the outcome once, then `None` thereafter. Errors are
    /// user-actionable sentences from the session helper's report if provided, else from exit
    /// status or launch/tracking failure.
    pub fn take(&self) -> Option<Result<(), String>> {
        if self.answered.load(Ordering::Relaxed) {
            // Acknowledges the supervisor's end, so that the descriptor stops
            // reading as ready once the answer has been taken.
            let _ = self.outcome.try_recv();
            return None;
        }
        let outcome = match self.outcome.try_recv() {
            Ok(outcome) => outcome,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err(SystemOpenFailure::Wait(
                "the opener supervisor stopped".into(),
            )
            .explain_resource()),
        };
        self.answered.store(true, Ordering::Relaxed);
        Some(outcome)
    }
}

/// Non-blocking [`open_resource`] that never logs `resource`; every started opener is reaped and
/// awaited by [`finish_openers`], reporting failures via private socket if the session helper
/// supports it. Sync `Err` occurs only on supervisor failure (or in `footage` builds); spawn/open
/// errors arrive via [`PendingOpen::take`].
pub fn start_open_resource(
    resource: &OsStr,
    activation_token: Option<&str>,
) -> Result<PendingOpen, String> {
    if cfg!(feature = "footage") {
        return Err(recording_machine_open()
            .err()
            .map_or_else(String::new, |failure| failure.explain_resource()));
    }
    let (command, report) = pending_opener(
        selected_open_helper().as_deref(),
        std::env::var_os(OPEN_REPORT_CAPABILITY_ENVIRONMENT).as_deref(),
        resource,
        activation_token,
    );
    let requests =
        supervisor().map_err(|reason| SystemOpenFailure::Start(reason).explain_resource())?;
    start_pending(requests, &OUTSTANDING, command, report)
}

/// Blocks until every [`start_open_resource`] opener ends and is reaped (blocking-open calls are
/// not counted). Call once after the event loop exits so leaving `main` does not cut short a
/// starting browser or abandon openers.
pub fn finish_openers() {
    finish_openers_in(&OUTSTANDING);
}

fn finish_openers_in(outstanding: &seeddesk_wait::Shared<usize>) {
    let _ = outstanding.wait_until(&seeddesk_wait::Forever, |count| *count == 0);
}

/// Builds a [`start_open_resource`] command and optional report socket. Only a validated `helper`
/// advertising report capability receives the fd; older helpers get plain [`opener`] with no
/// unclosed descriptor.
fn pending_opener(
    helper: Option<&OsStr>,
    capability: Option<&OsStr>,
    resource: &OsStr,
    activation_token: Option<&str>,
) -> (Command, Option<OwnedFd>) {
    let mut command = opener_through(helper, resource, activation_token);
    command.env_remove(OPEN_REPORT_FD_ENVIRONMENT);
    let reporting = helper.is_some() && capability == Some(OsStr::new("1"));
    // A socket that cannot be made leaves the open itself unaffected: its
    // failure is then explained by the exit status, as for any opener.
    let report = if reporting {
        attach_report(&mut command).ok()
    } else {
        None
    };
    (command, report)
}

/// Creates a `CLOEXEC` report socketpair so concurrent spawns on other threads never inherit either
/// fd. Clears `CLOEXEC` on the helper end only between fork and exec, passing its fd number via
/// env.
fn attach_report(command: &mut Command) -> std::io::Result<OwnedFd> {
    use rustix::net::{AddressFamily, SocketFlags, SocketType};
    let (parent, helper) = rustix::net::socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    // Above the standard streams, which the child's own replace before the
    // hook runs.
    let helper = rustix::io::fcntl_dupfd_cloexec(&helper, OPEN_REPORT_LOWEST_FD)?;
    let number = helper.as_raw_fd();
    let hand_over = move || -> std::io::Result<()> {
        rustix::io::fcntl_setfd(&helper, rustix::io::FdFlags::empty())?;
        Ok(())
    };
    // SAFETY: between fork and exec the hook makes one fcntl system call on
    // a descriptor the closure owns, and allocates nothing.
    unsafe {
        command.pre_exec(hand_over);
    }
    command.env(OPEN_REPORT_FD_ENVIRONMENT, number.to_string());
    Ok(parent)
}

fn start_pending(
    requests: &seeddesk_wait::Sender<OpenerRequest>,
    outstanding: &'static seeddesk_wait::Shared<usize>,
    command: Command,
    report: Option<OwnedFd>,
) -> Result<PendingOpen, String> {
    let (sent, outcome) = seeddesk_wait::sync_channel(1)
        .map_err(|error| SystemOpenFailure::Start(error.to_string()).explain_resource())?;
    // Counted before the supervisor can see it; a request the supervisor
    // never takes is uncounted again as it is dropped.
    let admission = Admission::new(outstanding);
    requests
        .send(OpenerRequest {
            command,
            reply: Reply::Pending(PendingReply {
                outcome: sent,
                report,
                admission,
            }),
        })
        .map_err(|_| {
            SystemOpenFailure::Start("the opener supervisor stopped".into()).explain_resource()
        })?;
    Ok(PendingOpen {
        outcome,
        answered: AtomicBool::new(false),
    })
}

/// How one reaped opener went: success by its exit status alone, and a
/// failure in the helper's own words when it reported a usable record.
fn pending_outcome(status: ExitStatus, report: Option<&OwnedFd>) -> Result<(), String> {
    if status.success() {
        return Ok(());
    }
    match report.and_then(receive_report) {
        Some(OpenReport::Failed(reason)) => Err(reason),
        Some(OpenReport::Opened) | None => {
            Err(SystemOpenFailure::Exit(status.code()).explain_resource())
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum OpenReport {
    Opened,
    Failed(String),
}

fn receive_report(socket: &OwnedFd) -> Option<OpenReport> {
    use rustix::net::RecvFlags;
    let mut record = vec![0; OPEN_REPORT_MAX_BYTES];
    // TRUNC answers the record's real length, so a longer one is refused
    // rather than read in part.
    let (received, length) = rustix::net::recv(
        socket,
        &mut record[..],
        RecvFlags::DONTWAIT | RecvFlags::TRUNC,
    )
    .ok()?;
    if length > received {
        return None;
    }
    parse_report(&record[..received])
}

fn parse_report(record: &[u8]) -> Option<OpenReport> {
    if record.len() > OPEN_REPORT_MAX_BYTES {
        return None;
    }
    match record {
        [OPEN_REPORT_VERSION, OPEN_REPORT_OPENED] => Some(OpenReport::Opened),
        [OPEN_REPORT_VERSION, OPEN_REPORT_FAILED, message @ ..] => {
            // Line breaks and terminal controls are a display's business, not
            // the helper's: each run of them becomes one space.
            let readable = std::str::from_utf8(message)
                .ok()?
                .split(char::is_control)
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            (!readable.is_empty()).then_some(OpenReport::Failed(readable))
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "open_file_tests.rs"]
mod lifecycle_tests;

/// The broker-generated application environment names the exact still-live
/// holder through procfs. Treat anything else as absent so an inherited typo
/// or an application-mutated value cannot become an arbitrary executable.
fn valid_open_helper(helper: &std::ffi::OsStr) -> bool {
    let bytes = helper.as_bytes();
    let Some(pid) = bytes
        .strip_prefix(b"/proc/")
        .and_then(|value| value.strip_suffix(b"/exe"))
    else {
        return false;
    };
    !pid.is_empty() && pid.iter().all(u8::is_ascii_digit)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TypeFailure {
    Unopened(String),
    Check(seeddesk_tool_sandbox::file_type::Failure),
}

impl TypeFailure {
    /// Whether the check was stopped or could not run, which opening the
    /// file some other way would only meet again.
    fn stops_opening(&self) -> bool {
        use seeddesk_tool_sandbox::file_type::Failure;
        matches!(
            self,
            Self::Check(Failure::TimedOut | Failure::Unavailable(_))
        )
    }
}

impl std::fmt::Display for TypeFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unopened(reason) => write!(formatter, "it could not be opened: {reason}"),
            Self::Check(failure) => failure.fmt(formatter),
        }
    }
}

/// What kind of file `path` is, by the desktop's one sandboxed file-type
/// check, given at most its patience. Call it off the thread that draws.
pub(crate) fn query_mime_type(path: &Path) -> Result<String, TypeFailure> {
    let deadline = Instant::now() + seeddesk_tool_sandbox::file_type::PATIENCE;
    query_mime_type_in(
        path,
        &seeddesk_tool_sandbox::file_type::Databases::of_this_process(),
        &|| deadline.checked_duration_since(Instant::now()),
    )
}

fn query_mime_type_in(
    path: &Path,
    databases: &seeddesk_tool_sandbox::file_type::Databases,
    bound: &impl crate::wait::Bound,
) -> Result<String, TypeFailure> {
    use rustix::fs::{open, Mode, OFlags};
    // Wherever a link leads, as the lookup always followed it. Only the
    // sandboxed check reads the file, through this descriptor.
    let file = open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())
        .map_err(|error| TypeFailure::Unopened(std::io::Error::from(error).to_string()))?;
    seeddesk_tool_sandbox::file_type::identify(
        &file,
        path.file_name().unwrap_or_default(),
        databases,
        bound,
    )
    .map_err(TypeFailure::Check)
}

pub(crate) fn explicit_user_default(mime_type: &str) -> Result<Option<String>, String> {
    Ok(crate::associations::user_choice(mime_type).filter(|chosen| !chosen.is_empty()))
}

fn request_seeddesk_fallback(path: &Path, mime_type: &str) -> Result<(), FallbackFailure> {
    let request = serde_json::to_vec(&OpenFileRequest {
        service: "open_file",
        version: OPEN_FILE_SERVICE_VERSION,
        mime_type,
        path: path.as_os_str().as_bytes(),
    })
    .map_err(|error| {
        eprintln!("an open-file request could not be prepared: {error}");
        "This window could not prepare to open this file. Close and reopen it, then try again."
            .to_owned()
    })?;
    let answer = crate::desktop_service::call(&request).map_err(|reason| {
        eprintln!("an open-file fallback could not be requested: {reason}");
        "SeedDesk could not reach the desktop to open this file. Close and reopen this window, then try again."
            .to_owned()
    })?;
    fallback_outcome(&answer)
}

fn fallback_outcome(answer: &[u8]) -> Result<(), FallbackFailure> {
    if refused(answer) {
        return Err(FallbackFailure::Refused);
    }
    let reply = serde_json::from_slice::<OpenFileReply>(answer).map_err(|error| {
        eprintln!("an invalid open-file answer was received: {error}");
        "SeedDesk could not understand the desktop's answer. Close and reopen this window, then try again."
            .to_owned()
    })?;
    match reply {
        OpenFileReply::Opened {
            version: OPEN_FILE_SERVICE_VERSION,
            application: _,
        } => Ok(()),
        OpenFileReply::Unavailable {
            version: OPEN_FILE_SERVICE_VERSION,
            reason,
        } => Err(reason.into()),
        OpenFileReply::Opened { version, .. } | OpenFileReply::Unavailable { version, .. } => {
            eprintln!("an open-file answer of version {version} was received");
            Err(
                "This window and the desktop do not agree about how to open this file. Close and reopen it, then try again."
                    .to_owned()
                    .into(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn run_is_offered_only_when_the_mode_and_the_type_both_say_program() {
        let runs = Checks {
            could_run: true,
            shows_picture: false,
        };
        let program = |kind: &str| kind == "application/x-shellscript";
        assert_eq!(
            question("application/x-shellscript", runs, program),
            Some(Question::Run {
                usual_program_runs_it: false
            })
        );
        assert_eq!(
            question("application/pdf", runs, program),
            None,
            "a document with an executable mode is opened, not run"
        );
        assert_eq!(
            question("application/x-shellscript", Checks::default(), |_| {
                panic!("nothing to check for a file without an executable mode")
            }),
            None
        );
    }

    #[test]
    fn a_shown_picture_must_agree_with_the_type_the_file_is_opened_as() {
        let picture = Checks {
            could_run: false,
            shows_picture: true,
        };
        for agreeing in ["image/png", "image/jpeg", "video/mp4", "audio/mp4"] {
            assert_eq!(question(agreeing, picture, |_| false), None, "{agreeing}");
        }
        for disguise in [
            "application/x-java-archive",
            "application/zip",
            "application/x-ms-dos-executable",
            "text/html",
        ] {
            assert_eq!(
                question(disguise, picture, |_| false),
                Some(Question::NotAPicture {
                    kind: disguise.to_owned()
                }),
                "{disguise}"
            );
        }
        assert_eq!(
            question("application/x-java-archive", Checks::default(), |_| false),
            None,
            "and without a picture shown there is nothing to disagree with"
        );
    }

    #[test]
    fn resource_errors_describe_addresses_without_calling_them_files() {
        for failure in [
            super::SystemOpenFailure::Exit(Some(2)),
            super::SystemOpenFailure::Exit(Some(3)),
            super::SystemOpenFailure::Exit(Some(4)),
            super::SystemOpenFailure::Start("missing".into()),
        ] {
            let reason = failure.explain_resource();
            assert!(reason.contains("resource"), "{reason}");
            assert!(!reason.contains("file"), "{reason}");
        }
    }

    #[test]
    fn a_recorded_choice_is_started_by_this_window_rather_than_looked_up_again() {
        let system_calls = Cell::new(0);
        let fallback_calls = Cell::new(0);
        let started = std::cell::RefCell::new(String::new());
        open_with(
            Path::new("/home/person/film.mov"),
            |_| {
                system_calls.set(system_calls.get() + 1);
                Ok(())
            },
            |_| Ok("video/quicktime".to_owned()),
            |_| Ok(Some("vlc.desktop".to_owned())),
            |_, _| {
                fallback_calls.set(fallback_calls.get() + 1);
                Ok(())
            },
            |_, mime_type, association| {
                assert_eq!(mime_type, "video/quicktime");
                started.borrow_mut().push_str(association);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(started.into_inner(), "vlc.desktop");
        assert_eq!(system_calls.get(), 0, "the system opener was asked anyway");
        assert_eq!(fallback_calls.get(), 0);
    }

    #[test]
    fn a_recorded_choice_is_skipped_for_a_file_its_usual_program_runs() {
        use seeddesk_tool_sandbox::file_type::{program_runs_its_file, Databases};
        let runs = |kind: &str| kind == "application/x-msdownload";
        let program =
            |program: &str| program_runs_its_file(program, &Databases::new(None, Vec::new()));
        assert_eq!(
            recorded_choice("application/x-msdownload", runs, program, |_| {
                panic!("the recorded choice is not even read")
            }),
            Ok(None)
        );
        assert_eq!(
            recorded_choice("video/quicktime", runs, program, |_| {
                Ok(Some("vlc.desktop".into()))
            }),
            Ok(Some("vlc.desktop".into()))
        );
        assert_eq!(
            recorded_choice("application/winhlp", runs, program, |_| {
                Ok(Some("wine-extension-hlp.desktop".into()))
            }),
            Ok(None),
            "a type that runs nothing, recorded for a program that runs its file"
        );
        let system_calls = Cell::new(0);
        open_with(
            Path::new("/home/person/setup.exe"),
            |_| {
                system_calls.set(system_calls.get() + 1);
                Ok(())
            },
            |_| Ok("application/x-msdownload".to_owned()),
            |mime_type| {
                recorded_choice(mime_type, runs, program, |_| {
                    Ok(Some("wine.desktop".into()))
                })
            },
            |_, _| panic!("the session's opener answered"),
            |_, _, _| panic!("no recorded choice starts such a file"),
        )
        .unwrap();
        assert_eq!(system_calls.get(), 1, "the session's opener is asked");
    }

    #[test]
    fn a_user_selected_handler_is_never_replaced_after_it_fails() {
        let fallback_calls = Cell::new(0);
        let error = open_with(
            Path::new("/home/person/notes.txt"),
            |_| Err(SystemOpenFailure::Exit(Some(4))),
            |_| Ok("text/plain".to_owned()),
            |_| Ok(Some("chosen-editor.desktop".to_owned())),
            |_, _| {
                fallback_calls.set(fallback_calls.get() + 1);
                Ok(())
            },
            |_, _, _| Err("that program is no longer installed".to_owned()),
        )
        .unwrap_err();
        assert!(error.contains("application you chose"), "{error}");
        assert!(!error.contains("chosen-editor.desktop"), "{error}");
        assert_eq!(fallback_calls.get(), 0);
    }

    #[test]
    fn a_missing_default_uses_the_seeddesk_fallback() {
        let fallback_calls = Cell::new(0);
        open_with(
            Path::new("/home/person/picture.png"),
            |_| Err(SystemOpenFailure::Exit(Some(3))),
            |_| Ok("image/png".to_owned()),
            |_| Ok(None),
            |_, mime_type| {
                assert_eq!(mime_type, "image/png");
                fallback_calls.set(fallback_calls.get() + 1);
                Ok(())
            },
            |_, _, _| panic!("there is no recorded choice to start"),
        )
        .unwrap();
        assert_eq!(fallback_calls.get(), 1);
    }

    #[test]
    fn an_unusable_non_user_default_uses_the_seeddesk_fallback() {
        let fallback_calls = Cell::new(0);
        open_with(
            Path::new("/home/person/notes.txt"),
            |_| Err(SystemOpenFailure::Exit(Some(4))),
            |_| Ok("text/plain".to_owned()),
            |_| Ok(None),
            |_, mime_type| {
                assert_eq!(mime_type, "text/plain");
                fallback_calls.set(fallback_calls.get() + 1);
                Ok(())
            },
            |_, _, _| panic!("there is no recorded choice to start"),
        )
        .unwrap();
        assert_eq!(fallback_calls.get(), 1);
    }

    #[test]
    fn a_fallback_refusal_is_preserved_as_actionable_text() {
        let error = open_with(
            Path::new("/home/person/archive.bin"),
            |_| Err(SystemOpenFailure::Exit(Some(3))),
            |_| Ok("application/octet-stream".to_owned()),
            |_| Ok(None),
            |_, _| {
                Err("No SeedDesk app can open this file type. Choose a default application and try again.".to_owned().into())
            },
            |_, _, _| panic!("there is no recorded choice to start"),
        )
        .unwrap_err();
        assert!(error.contains("Choose a default application"), "{error}");
    }

    /// Even when file-type lookup fails, the ordinary opener still runs; every app except File
    /// Explorer is refused (by the sandbox relay inside a sandbox, or by the desktop outside one).
    #[test]
    fn a_refused_request_says_no_program_opens_this_kind_of_file() {
        let opened = |answer: &'static [u8]| {
            open_with(
                Path::new("/home/person/plan.xyz"),
                |_| Err(SystemOpenFailure::Exit(Some(3))),
                |_| Ok("application/x-plan".to_owned()),
                |_| Ok(None),
                |_, _| fallback_outcome(answer),
                |_, _, _| panic!("nothing is recorded"),
            )
        };
        for refused in [
            br#"{"version":1,"result":"refused","reason":"SeedDesk does not offer this to programs in a sandbox."}"#.as_slice(),
            br#"{"version":3,"reply":{"outcome":"refused","reason":"invalid_argument"}}"#,
        ] {
            assert_eq!(
                opened(refused).unwrap_err(),
                "No program on this computer opens this kind of file: this machine has nothing registered to open that kind of file."
            );
        }
        for malformed in [
            b"{".as_slice(),
            br#"{"version":1,"result":"refused"}"#,
            br#"{"version":1,"result":"declined","reason":"no"}"#,
            br#"{"version":3,"reply":{"outcome":"accepted"}}"#,
        ] {
            assert_eq!(
                opened(malformed).unwrap_err(),
                "SeedDesk could not understand the desktop's answer. Close and reopen this window, then try again."
            );
        }
        assert_eq!(
            opened(br#"{"version":1,"result":"unavailable","reason":"Try Paint."}"#).unwrap_err(),
            "Try Paint."
        );
    }

    /// On a recording machine with no registered handlers, opening a JSON file from File Explorer
    /// must fall back to SeedDesk's claiming app (Notepad), never a browser installed on the
    /// recording host.
    #[test]
    fn a_recordings_machine_leaves_every_file_to_seeddesks_own_apps() {
        let fallback = std::cell::RefCell::new(None);
        open_with(
            Path::new("/tmp/seeddesk/home/TestJobDefinitions.json"),
            |_| recording_machine_open(),
            |_| Ok("application/json".to_owned()),
            |_| Ok(None),
            |path, kind| {
                *fallback.borrow_mut() = Some((path.to_owned(), kind.to_owned()));
                Ok(())
            },
            |_, _, _| panic!("nothing is recorded"),
        )
        .unwrap();
        assert_eq!(
            fallback.into_inner(),
            Some((
                std::path::PathBuf::from("/tmp/seeddesk/home/TestJobDefinitions.json"),
                "application/json".to_owned()
            ))
        );
        assert_eq!(
            open_with(
                Path::new("/tmp/seeddesk/home/plan.xyz"),
                |_| recording_machine_open(),
                |_| Ok("application/x-plan".to_owned()),
                |_| Ok(None),
                |_, _| Err(FallbackFailure::Refused),
                |_, _, _| panic!("nothing is recorded"),
            )
            .unwrap_err(),
            "No program on this computer opens this kind of file: this machine has nothing registered to open that kind of file."
        );
    }

    #[cfg(feature = "footage")]
    #[test]
    fn a_footage_build_opens_nothing_with_the_machines_programs() {
        assert_eq!(
            machine_open(
                Path::new("/tmp/seeddesk/home/TestJobDefinitions.json"),
                None
            ),
            Err(SystemOpenFailure::Exit(Some(3)))
        );
        assert_eq!(
            open_resource(OsStr::new("https://example.com/"), None).unwrap_err(),
            "this machine has nothing registered to open that resource"
        );
        assert_eq!(
            start_open_resource(OsStr::new("https://example.com/"), None).unwrap_err(),
            "this machine has nothing registered to open that resource"
        );
        assert_eq!(
            spawn_opener("https://example.com/", None)
                .unwrap_err()
                .to_string(),
            "this machine has nothing registered to open that resource"
        );
    }

    #[test]
    fn an_unidentifiable_file_still_reaches_the_system_opener() {
        let system_calls = Cell::new(0);
        open_with(
            Path::new("/home/person/mystery"),
            |_| {
                system_calls.set(system_calls.get() + 1);
                Ok(())
            },
            |_| {
                Err(TypeFailure::Check(
                    seeddesk_tool_sandbox::file_type::Failure::Unidentified,
                ))
            },
            |_| panic!("no type means no choice to look up"),
            |_, _| panic!("the system opener answered"),
            |_, _, _| panic!("no type means no choice to start"),
        )
        .unwrap();
        assert_eq!(system_calls.get(), 1);
    }

    #[test]
    fn a_stopped_file_type_check_is_explained_and_opens_nothing() {
        use seeddesk_tool_sandbox::file_type::Failure;
        for failure in [
            Failure::TimedOut,
            Failure::Unavailable("bubblewrap is missing".into()),
        ] {
            let reason = failure.to_string();
            let error = open_with(
                Path::new("/home/person/report"),
                |_| panic!("the system opener would look at the file again"),
                |_| Err(TypeFailure::Check(failure)),
                |_| panic!("no type means no choice to look up"),
                |_, _| panic!("no type means no fallback"),
                |_, _, _| panic!("no type means no choice to start"),
            )
            .unwrap_err();
            assert_eq!(
                error,
                format!("SeedDesk could not tell what kind of file this is ({reason}), so it did not open it. Try again, or open it from an application that supports it.")
            );
        }
    }

    /// Verifies that only the user's own named association counts (ignoring machine-wide files) and
    /// that an explicit "nothing" entry does not block the fallback.
    #[test]
    fn only_this_persons_own_named_choice_counts_as_an_explicit_one() {
        let directory = crate::test_support::Directory::new("mimeapps");
        let root = &directory.path;
        let first = root.join("first.list");
        let second = root.join("second.list");
        seeddesk_atomic_file::write(
            &first,
            "[Default Applications]\ntext/plain=first.desktop;\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            &second,
            "[Default Applications]\ntext/plain=second.desktop;\n",
        )
        .unwrap();
        let sources = [
            crate::associations::Source {
                path: first,
                scope: crate::associations::Scope::UserDesktop,
            },
            crate::associations::Source {
                path: second,
                scope: crate::associations::Scope::User,
            },
        ];
        assert_eq!(
            crate::associations::user_choice_in(&sources, "text/plain"),
            Some("first.desktop".to_owned())
        );
        assert_eq!(
            crate::associations::user_choice_in(&sources, "image/png"),
            None
        );
    }

    #[test]
    fn the_open_file_request_and_reply_schema_stay_exact() {
        let request = serde_json::to_vec(&OpenFileRequest {
            service: "open_file",
            version: 1,
            mime_type: "image/png",
            path: b"/home/person/picture.png",
        })
        .unwrap();
        let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
        assert_eq!(request["service"], "open_file");
        assert_eq!(request["version"], 1);
        assert_eq!(request["mime_type"], "image/png");
        assert_eq!(
            request["path"],
            serde_json::json!(b"/home/person/picture.png")
        );
        assert_eq!(
            serde_json::from_slice::<OpenFileReply>(
                br#"{"result":"opened","version":1,"application":"Paint"}"#,
            )
            .unwrap(),
            OpenFileReply::Opened {
                version: 1,
                application: "Paint".to_owned(),
            }
        );
    }

    #[test]
    fn an_opener_takes_its_resource_whole_and_only_a_credential_a_compositor_could_issue() {
        let address = "https://example.com/a page?x=1;y=$(id)";
        let command = opener(address, Some("token-1"));
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(
            arguments.last(),
            Some(&OsStr::new(address)),
            "the resource is one argument"
        );
        let environment = |command: &Command, name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == OsStr::new(name))
                .map(|(_, value)| value.map(OsStr::to_owned))
        };
        assert_eq!(
            environment(&command, "XDG_ACTIVATION_TOKEN"),
            Some(Some("token-1".into()))
        );
        assert_eq!(
            environment(&command, "DESKTOP_STARTUP_ID"),
            Some(Some("token-1".into()))
        );
        for refused in [None, Some(""), Some("one\ntwo")] {
            let command = opener(address, refused);
            assert_eq!(
                environment(&command, "XDG_ACTIVATION_TOKEN"),
                Some(None),
                "an inherited credential is taken away rather than passed on"
            );
        }
        let long = "x".repeat(513);
        assert_eq!(
            environment(&opener(address, Some(&long)), "DESKTOP_STARTUP_ID"),
            Some(None)
        );
    }

    #[test]
    fn only_the_live_holder_proc_path_can_select_the_resource_helper() {
        assert!(valid_open_helper(OsStr::new("/proc/12345/exe")));
        assert!(!valid_open_helper(OsStr::new("/proc/self/exe")));
        assert!(!valid_open_helper(OsStr::new("/tmp/resource-opener")));
        assert!(!valid_open_helper(OsStr::new("/proc/12345/environ")));
        assert!(!valid_open_helper(OsStr::new("/proc//exe")));
        assert!(!valid_open_helper(OsStr::new("/proc/12/../34/exe")));
    }
}
