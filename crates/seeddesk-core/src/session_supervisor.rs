//! The login's session supervisor, as the account's programs reach it.
//!
//! Root prepares each login once and starts the supervisor in the login's
//! root-owned `seeddesk/supervisor` group, holding the session's descriptors
//! at fixed numbers. The supervisor starts, watches and restarts the broker
//! as the account and answers the few questions other programs of the login
//! ask about it on an account-only socket in the account's runtime
//! directory: the broker's state, a Restart, and the login it supervises.
//! A client accepts only a peer of its own account standing in the
//! supervisor's group, which no account program can join.
use crate::descriptor_slots::Slot;
use crate::login_session::LoginSession;
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

/// Set by root for the supervisor it starts; its value names the route.
pub const SUPERVISOR_ENV: &str = "SEEDDESK_SESSION_SUPERVISOR";
pub const CONSOLE: &str = "console";
pub const DISPLAY_MANAGER: &str = "display-manager";
/// Names the inherited fd layout for supervisor and broker: private /tmp (Slot::PRIVATE_TEMPORARY),
/// O_PATH handles to hidden machine /tmp and /tmp/.X11-unix (Slot::MACHINE_TEMPORARY,
/// Slot::MACHINE_X11), and supervisor-only guard pidfd (Slot::SESSION_GUARD).
pub const DESCRIPTORS_ENV: &str = "SEEDDESK_SESSION_DESCRIPTORS";
pub const DESCRIPTORS_VALUE: &str = "v1";
/// The supervisor's socket, in the account's runtime directory.
pub const SOCKET_NAME: &str = "session-supervisor-v1";
/// The supervisor's group, below the login scope.
pub const GROUP_SUFFIX: &str = "/seeddesk/supervisor";

const STATE: u8 = 1;
const RESTART: u8 = 2;
const LOGIN: u8 = 3;
const LOGIN_CONTRACT: u8 = 4;
const RESTART_WITH_LOG_FILTER: u8 = 5;
const MAX_REPLY: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(5);

/// The broker's ordinary `RUST_LOG` filter when no ephemeral override is set.
pub const DEFAULT_BROKER_LOG_FILTER: &str = "seeddesk=info,warn";
pub const MAX_LOG_FILTER_BYTES: usize = 512;

fn is_valid_log_level(level: &str) -> bool {
    level.eq_ignore_ascii_case("off")
        || level.eq_ignore_ascii_case("error")
        || level.eq_ignore_ascii_case("warn")
        || level.eq_ignore_ascii_case("info")
        || level.eq_ignore_ascii_case("debug")
        || level.eq_ignore_ascii_case("trace")
}

fn is_valid_log_target(target: &str) -> bool {
    !target.is_empty()
        && target.split("::").all(|segment| {
            let mut bytes = segment.bytes();
            bytes
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        })
}

/// Validates one bounded `RUST_LOG` directive string for `tracing_subscriber::filter::Targets`,
/// rejecting empty segments, whitespace, shell/control chars, and malformed `target=level` entries
/// rather than letting `Targets` treat arbitrary text as a bare target.
pub fn validate_log_filter(filter: &str) -> io::Result<()> {
    if filter.is_empty() || filter.len() > MAX_LOG_FILTER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("log_filter must be between 1 and {MAX_LOG_FILTER_BYTES} bytes"),
        ));
    }
    if !filter.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b':' | b'=' | b',')
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "log_filter may contain only ASCII letters, digits, '_', '-', ':', '=', and ','",
        ));
    }
    for directive in filter.split(',') {
        if directive.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "log_filter must not contain an empty directive",
            ));
        }
        if let Some((target, level)) = directive.split_once('=') {
            if level.contains('=') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "log_filter directive contains more than one '='",
                ));
            }
            if !is_valid_log_target(target) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("log_filter contains invalid target {target:?}"),
                ));
            }
            if !is_valid_log_level(level) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "log_filter contains invalid level {level:?}; expected off, error, warn, info, debug, or trace"
                    ),
                ));
            }
        } else if !is_valid_log_level(directive) && !is_valid_log_target(directive) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("log_filter contains invalid directive {directive:?}"),
            ));
        }
    }
    filter
        .parse::<tracing_subscriber::filter::Targets>()
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid log_filter directive: {error}"),
            )
        })?;
    Ok(())
}
pub struct SessionDescriptors {
    pub temporary: OwnedFd,
    pub machine_temporary: OwnedFd,
    pub machine_x11: OwnedFd,
}
static DESCRIPTORS: OnceLock<SessionDescriptors> = OnceLock::new();

/// Take the session descriptors root left this login's supervisor, and the
/// supervisor its broker, at their fixed numbers. Each is made close-on-exec
/// here: a program the broker starts never receives them.
pub fn session_descriptors() -> io::Result<&'static SessionDescriptors> {
    if let Some(descriptors) = DESCRIPTORS.get() {
        return Ok(descriptors);
    }
    if std::env::var_os(DESCRIPTORS_ENV).as_deref() != Some(OsStr::new(DESCRIPTORS_VALUE)) {
        return Err(io::Error::other(
            "this process was not started with the login's session descriptors; log out and in after sudo make run-fast",
        ));
    }
    let take = |fd: RawFd| -> io::Result<OwnedFd> {
        // SAFETY: F_SETFD on a possibly-open number reads no memory.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the layout names these numbers as this process's own, and
        // the OnceLock takes ownership of each exactly once.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        if !File::from(owned.try_clone()?).metadata()?.is_dir() {
            return Err(io::Error::other("a session descriptor is not a directory"));
        }
        Ok(owned)
    };
    let descriptors = SessionDescriptors {
        temporary: take(Slot::PRIVATE_TEMPORARY.number())?,
        machine_temporary: take(Slot::MACHINE_TEMPORARY.number())?,
        machine_x11: take(Slot::MACHINE_X11.number())?,
    };
    let _ = DESCRIPTORS.set(descriptors);
    Ok(DESCRIPTORS.get().unwrap())
}

/// What the supervisor's broker is doing. Only one broker of the login is
/// registered at a time; `token` names it, and a Restart in progress names
/// the broker it stops and the nonce that broker reports when it stops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BrokerState {
    pub token: u64,
    pub pid: u32,
    pub ready: bool,
    pub restart_pid: u32,
    pub restart_nonce: u64,
}

/// The login the supervisor supervises, as root named it to the supervisor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Login {
    pub uid: u32,
    pub id: String,
    pub leader: u32,
    pub vt: u8,
    pub greeter_seat: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    State(BrokerState),
    Restarting { original: u64 },
    Login(Login),
    LoginContract(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    State,
    Restart,
    Login,
    LoginContract,
    RestartWithLogFilter(String),
}

fn socket(runtime: &Path) -> PathBuf {
    runtime.join(SOCKET_NAME)
}

/// The supervisor's socket: bound once, account-only, answering one question
/// per connection without blocking the supervisor.
pub struct Listener {
    listener: UnixListener,
    path: PathBuf,
}
impl Listener {
    pub fn bind(runtime: &Path) -> io::Result<Self> {
        let path = socket(runtime);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&path)?,
            Ok(_) => {
                return Err(io::Error::other(
                    "the supervisor's socket path holds something else",
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self { listener, path })
    }
    pub fn as_raw_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }
    pub fn next(&self) -> io::Result<Option<(UnixStream, Question)>> {
        loop {
            let (mut stream, _) = match self.listener.accept() {
                Ok(pair) => pair,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_millis(250)))?;
            stream.set_write_timeout(Some(Duration::from_millis(250)))?;
            // SAFETY: geteuid has no preconditions.
            if peer(&stream).map(|peer| peer.uid).ok() != Some(unsafe { libc::geteuid() }) {
                continue;
            }
            let mut code = [0u8; 1];
            if stream.read_exact(&mut code).is_err() {
                continue;
            }
            let question = match code[0] {
                STATE => Question::State,
                RESTART => Question::Restart,
                LOGIN => Question::Login,
                LOGIN_CONTRACT => Question::LoginContract,
                RESTART_WITH_LOG_FILTER => match read_log_filter_request(&mut stream) {
                    Ok(Some(filter)) => Question::RestartWithLogFilter(filter),
                    Ok(None) => continue,
                    Err(message) => {
                        answer(stream, Err(message));
                        continue;
                    }
                },
                _ => continue,
            };
            return Ok(Some((stream, question)));
        }
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn read_log_filter_request(stream: &mut UnixStream) -> Result<Option<String>, String> {
    let mut len_bytes = [0u8; 4];
    if stream.read_exact(&mut len_bytes).is_err() {
        return Ok(None);
    }
    let len = u32::from_le_bytes(len_bytes) as usize;
    if len == 0 || len > MAX_LOG_FILTER_BYTES {
        return Err(format!(
            "log_filter must be between 1 and {MAX_LOG_FILTER_BYTES} bytes"
        ));
    }
    let mut bytes = vec![0u8; len];
    if stream.read_exact(&mut bytes).is_err() {
        return Ok(None);
    }
    let filter =
        String::from_utf8(bytes).map_err(|_| "log_filter must be valid UTF-8".to_owned())?;
    validate_log_filter(&filter).map_err(|error| error.to_string())?;
    Ok(Some(filter))
}

/// Answer one question; a client that went away costs nothing.
pub fn answer(mut stream: UnixStream, answer: Result<Answer, String>) {
    let _ = stream.write_all(&encode(&answer));
}

fn encode(answer: &Result<Answer, String>) -> Vec<u8> {
    let mut bytes = Vec::new();
    match answer {
        Err(message) => {
            bytes.push(1);
            text(&mut bytes, message);
        }
        Ok(Answer::State(state)) => {
            bytes.push(0);
            bytes.extend(state.token.to_le_bytes());
            bytes.extend(state.pid.to_le_bytes());
            bytes.push(u8::from(state.ready));
            bytes.extend(state.restart_pid.to_le_bytes());
            bytes.extend(state.restart_nonce.to_le_bytes());
        }
        Ok(Answer::Restarting { original }) => {
            bytes.push(0);
            bytes.extend(original.to_le_bytes());
        }
        Ok(Answer::Login(login)) => {
            bytes.push(0);
            bytes.extend(login.uid.to_le_bytes());
            text(&mut bytes, &login.id);
            bytes.extend(login.leader.to_le_bytes());
            bytes.push(login.vt);
            text(&mut bytes, login.greeter_seat.as_deref().unwrap_or(""));
        }
        Ok(Answer::LoginContract(version)) => {
            bytes.push(0);
            bytes.extend(version.to_le_bytes());
        }
    }
    bytes
}
fn text(bytes: &mut Vec<u8>, value: &str) {
    let value = &value.as_bytes()[..value.len().min(4096)];
    bytes.extend((value.len() as u32).to_le_bytes());
    bytes.extend(value);
}

struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn take(&mut self, count: usize) -> io::Result<&[u8]> {
        if self.0.len() < count {
            return Err(io::Error::other("the supervisor's answer is truncated"));
        }
        let (head, tail) = self.0.split_at(count);
        self.0 = tail;
        Ok(head)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn text(&mut self) -> io::Result<String> {
        let count = self.u32()? as usize;
        String::from_utf8(self.take(count)?.to_vec())
            .map_err(|_| io::Error::other("the supervisor's answer is not text"))
    }
    fn finish(&self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(
                "the supervisor's answer has trailing bytes",
            ))
        }
    }
}

fn decode(question: &Question, bytes: &[u8]) -> io::Result<Answer> {
    let mut reader = Reader(bytes);
    if reader.u8()? != 0 {
        let message = reader.text()?;
        return Err(io::Error::other(message));
    }
    let answer = match question {
        Question::State => Answer::State(BrokerState {
            token: reader.u64()?,
            pid: reader.u32()?,
            ready: reader.u8()? == 1,
            restart_pid: reader.u32()?,
            restart_nonce: reader.u64()?,
        }),
        Question::Restart | Question::RestartWithLogFilter(_) => Answer::Restarting {
            original: reader.u64()?,
        },
        Question::Login => {
            let uid = reader.u32()?;
            let id = reader.text()?;
            let leader = reader.u32()?;
            let vt = reader.u8()?;
            let seat = reader.text()?;
            Answer::Login(Login {
                uid,
                id,
                leader,
                vt,
                greeter_seat: (!seat.is_empty()).then_some(seat),
            })
        }
        Question::LoginContract => {
            let version = reader.u32()?;
            if version == 0 {
                return Err(io::Error::other(
                    "the supervisor answered with login contract 0",
                ));
            }
            Answer::LoginContract(version)
        }
    };
    reader.finish()?;
    Ok(answer)
}

fn peer(stream: &UnixStream) -> io::Result<libc::ucred> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED fills exactly the writable ucred it is given.
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut size,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(credentials)
}

/// Whether `pid` stands in a login's supervisor group, by its own record.
fn in_supervisor_group(document: &str) -> bool {
    document
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .is_some_and(|group| {
            group
                .trim_end()
                .strip_suffix(GROUP_SUFFIX)
                .is_some_and(|scope| scope.ends_with(".scope") && scope.starts_with("/user.slice/"))
        })
}

fn connect_verified(runtime: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket(runtime)).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("reach this login's session supervisor: {error}"),
        )
    })?;
    let server = peer(&stream)?;
    // SAFETY: geteuid has no preconditions.
    let own = unsafe { libc::geteuid() };
    let group = fs::read_to_string(format!("/proc/{}/cgroup", server.pid)).unwrap_or_default();
    if server.uid != own || !in_supervisor_group(&group) {
        return Err(io::Error::other(
            "the session supervisor's socket belongs to another program",
        ));
    }
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    Ok(stream)
}

fn encode_question(question: &Question) -> Vec<u8> {
    match question {
        Question::State => vec![STATE],
        Question::Restart => vec![RESTART],
        Question::Login => vec![LOGIN],
        Question::LoginContract => vec![LOGIN_CONTRACT],
        Question::RestartWithLogFilter(filter) => {
            let mut bytes = Vec::with_capacity(1 + 4 + filter.len());
            bytes.push(RESTART_WITH_LOG_FILTER);
            bytes.extend((filter.len() as u32).to_le_bytes());
            bytes.extend(filter.as_bytes());
            bytes
        }
    }
}

fn send_and_read(mut stream: UnixStream, question: &Question) -> io::Result<Vec<u8>> {
    stream.write_all(&encode_question(question))?;
    let mut bytes = Vec::new();
    (&mut stream)
        .take(MAX_REPLY as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_REPLY {
        return Err(io::Error::other("the supervisor's answer is oversized"));
    }
    Ok(bytes)
}

fn ask(runtime: &Path, question: &Question) -> io::Result<Answer> {
    let bytes = send_and_read(connect_verified(runtime)?, question)?;
    decode(question, &bytes)
}

fn login_contract_on(stream: UnixStream) -> io::Result<Option<u32>> {
    let bytes = match send_and_read(stream, &Question::LoginContract) {
        Ok(bytes) => bytes,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    match decode(&Question::LoginContract, &bytes)? {
        Answer::LoginContract(version) => Ok(Some(version)),
        _ => Err(io::Error::other("the supervisor answered another question")),
    }
}

/// Returns Ok(None) when an older supervisor drops unknown opcode 4 without replying.
pub fn login_contract(runtime: &Path) -> io::Result<Option<u32>> {
    login_contract_on(connect_verified(runtime)?)
}

pub fn broker_state(runtime: &Path) -> io::Result<BrokerState> {
    match ask(runtime, &Question::State)? {
        Answer::State(state) => Ok(state),
        _ => Err(io::Error::other("the supervisor answered another question")),
    }
}

fn restart_broker_on(stream: UnixStream, log_filter: Option<&str>) -> io::Result<u64> {
    let question = match log_filter {
        None => Question::Restart,
        Some(filter) => {
            validate_log_filter(filter)?;
            Question::RestartWithLogFilter(filter.to_owned())
        }
    };
    let bytes = match send_and_read(stream, &question) {
        Ok(bytes) => bytes,
        Err(error)
            if matches!(question, Question::RestartWithLogFilter(_))
                && matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                ) =>
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the running session supervisor does not support log_filter overrides",
            ));
        }
        Err(error) => return Err(error),
    };
    if bytes.is_empty() && matches!(question, Question::RestartWithLogFilter(_)) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the running session supervisor does not support log_filter overrides",
        ));
    }
    match decode(&question, &bytes)? {
        Answer::Restarting { original } => Ok(original),
        _ => Err(io::Error::other("the supervisor answered another question")),
    }
}

/// Ask the supervisor to stop its ready broker in order and start the next;
/// returns the stopped broker's token.
pub fn restart_broker(runtime: &Path) -> io::Result<u64> {
    restart_broker_with_log_filter(runtime, None)
}

/// Ask the supervisor to stop its ready broker in order and start the next,
/// optionally applying an ephemeral `RUST_LOG` filter override for that next
/// broker spawn only. When `log_filter` is `None`, sends the legacy single-byte
/// `RESTART` opcode so older supervisors remain fully compatible.
pub fn restart_broker_with_log_filter(runtime: &Path, log_filter: Option<&str>) -> io::Result<u64> {
    if let Some(filter) = log_filter {
        validate_log_filter(filter)?;
    }
    restart_broker_on(connect_verified(runtime)?, log_filter)
}

/// The login this account's supervisor supervises, verified against logind.
pub fn login(runtime: &Path) -> io::Result<(u32, LoginSession)> {
    let Answer::Login(login) = ask(runtime, &Question::Login)? else {
        return Err(io::Error::other("the supervisor answered another question"));
    };
    let session = LoginSession {
        id: login.id,
        leader: login.leader,
        leader_start_ticks: crate::login_session::process_start_ticks(login.leader)
            .ok_or_else(|| io::Error::other("the supervised login's leader has ended"))?,
        vt: login.vt,
        greeter_seat: login.greeter_seat,
    };
    session.validate().map_err(io::Error::other)?;
    session.verify_logind(login.uid).map_err(io::Error::other)?;
    Ok((login.uid, session))
}

/// The root-owned login record, which only a fixed opener or preparer
/// publishes after its logind proof: the scope of the login it prepared.
pub fn recorded_login_scope() -> io::Result<PathBuf> {
    let parent = Path::new(crate::locations::LOGIN_SESSION_PATH)
        .parent()
        .ok_or_else(|| io::Error::other("the login record has no parent"))?;
    use std::os::unix::fs::MetadataExt;
    let parent = fs::metadata(parent)?;
    if !parent.is_dir() || parent.uid() != 0 || parent.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "the login record's directory is unprotected",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(crate::locations::LOGIN_SESSION_PATH)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.mode() & 0o022 != 0
        || metadata.len() > 1024
    {
        return Err(io::Error::other("the login record is not root's"));
    }
    let mut body = String::new();
    file.take(1025).read_to_string(&mut body)?;
    Ok(PathBuf::from(body.trim_end_matches('\n')))
}

/// Whether this process stands in `scope`'s own supervisor group, which
/// only root can place a process in: an account program elsewhere in the
/// login is never its supervisor, however it was started.
pub fn placed_in_supervisor_group(scope: &Path) -> io::Result<bool> {
    Ok(stands_in(&fs::read_to_string("/proc/self/cgroup")?, scope))
}
fn stands_in(document: &str, scope: &Path) -> bool {
    let Ok(scope) = scope.strip_prefix("/sys/fs/cgroup") else {
        return false;
    };
    document
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .is_some_and(|group| {
            group
                .strip_suffix(GROUP_SUFFIX)
                .is_some_and(|own| Path::new("/").join(scope) == Path::new(own))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_answer_reads_back_as_written_and_nothing_else() {
        let state = BrokerState {
            token: 7,
            pid: 4242,
            ready: true,
            restart_pid: 4242,
            restart_nonce: 99,
        };
        let login = Login {
            uid: 1000,
            id: "c4".into(),
            leader: 900,
            vt: 9,
            greeter_seat: Some("/org/freedesktop/DisplayManager/Seat0".into()),
        };
        for (question, answer) in [
            (Question::State, Answer::State(state)),
            (Question::Restart, Answer::Restarting { original: 7 }),
            (
                Question::RestartWithLogFilter("seeddesk=debug,warn".into()),
                Answer::Restarting { original: 7 },
            ),
            (Question::Login, Answer::Login(login.clone())),
            (
                Question::Login,
                Answer::Login(Login {
                    greeter_seat: None,
                    ..login
                }),
            ),
            (Question::LoginContract, Answer::LoginContract(1)),
        ] {
            let bytes = encode(&Ok(answer));
            let decoded = decode(&question, &bytes).unwrap();
            assert_eq!(encode(&Ok(decoded)), bytes);
            let mut trailing = bytes.clone();
            trailing.push(0);
            assert!(decode(&question, &trailing).is_err());
            assert!(decode(&question, &bytes[..bytes.len() - 1]).is_err());
        }
        assert_eq!(encode(&Ok(Answer::LoginContract(1))), [0, 1, 0, 0, 0]);
        assert!(decode(&Question::LoginContract, &[0, 0, 0, 0, 0]).is_err());
        let refused = decode(&Question::Restart, &encode(&Err("not ready".into()))).unwrap_err();
        assert_eq!(refused.to_string(), "not ready");
    }

    #[test]
    fn login_contract_query_handles_current_and_older_supervisors() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut code = [0u8; 1];
            server.read_exact(&mut code).unwrap();
            assert_eq!(code[0], LOGIN_CONTRACT);
            answer(server, Ok(Answer::LoginContract(3)));
        });
        assert_eq!(login_contract_on(client).unwrap(), Some(3));
        handle.join().unwrap();

        // Older supervisors drop unknown opcode 4 with EOF and no payload.
        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut code = [0u8; 1];
            server.read_exact(&mut code).unwrap();
            assert_eq!(code[0], LOGIN_CONTRACT);
            drop(server);
        });
        assert_eq!(login_contract_on(client).unwrap(), None);
        handle.join().unwrap();
    }

    #[test]
    fn only_a_login_scopes_supervisor_group_is_the_supervisor() {
        assert!(in_supervisor_group(
            "0::/user.slice/user-1000.slice/session-4.scope/seeddesk/supervisor\n"
        ));
        for document in [
            "0::/user.slice/user-1000.slice/session-4.scope/seeddesk/seeddesk-generation\n",
            "0::/user.slice/user-1000.slice/session-4.scope/seeddesk/seeddesk-applications/launch-1\n",
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/seeddesk/supervisor\n",
            "0::/system.slice/seeddesk/supervisor\n",
            "",
        ] {
            assert!(!in_supervisor_group(document), "{document}");
        }
    }

    #[test]
    fn only_the_recorded_scopes_supervisor_group_places_a_supervisor() {
        let scope = Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/session-4.scope");
        assert!(stands_in(
            "0::/user.slice/user-1000.slice/session-4.scope/seeddesk/supervisor\n",
            scope
        ));
        for document in [
            "0::/user.slice/user-1000.slice/session-4.scope/seeddesk/seeddesk-applications/launch-1\n",
            "0::/user.slice/user-1000.slice/session-4.scope\n",
            "0::/user.slice/user-1000.slice/session-5.scope/seeddesk/supervisor\n",
            "0::/user.slice/user-1000.slice/session-4.scope/seeddesk/supervisor/inner\n",
            "",
        ] {
            assert!(!stands_in(document, scope), "{document}");
        }
        assert!(!stands_in(
            "0::/user.slice/user-1000.slice/session-4.scope/seeddesk/supervisor\n",
            Path::new("/user.slice/user-1000.slice/session-4.scope")
        ));
    }

    #[test]
    fn the_supervisor_answers_its_own_account_once_per_connection() {
        let runtime = tempfile::tempdir().unwrap();
        let listener = Listener::bind(runtime.path()).unwrap();
        let mode = fs::metadata(runtime.path().join(SOCKET_NAME)).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o600);
        assert!(listener.next().unwrap().is_none(), "never blocks");
        let mut client = UnixStream::connect(runtime.path().join(SOCKET_NAME)).unwrap();
        client.write_all(&[STATE]).unwrap();
        let (stream, question) = listener.next().unwrap().unwrap();
        assert_eq!(question, Question::State);
        answer(stream, Ok(Answer::State(BrokerState::default())));
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        assert_eq!(
            decode(&Question::State, &bytes).unwrap(),
            Answer::State(BrokerState::default())
        );
        // A second bind replaces a stale socket, never another kind of file.
        drop(listener);
        seeddesk_atomic_file::write(runtime.path().join(SOCKET_NAME), b"").unwrap();
        assert!(Listener::bind(runtime.path()).is_err());
    }

    #[test]
    fn log_filter_validation_enforces_targets_syntax_and_bounds() {
        for valid in [
            DEFAULT_BROKER_LOG_FILTER,
            "debug",
            "INFO",
            "seeddesk=debug,warn",
            "seeddesk::compositor::wayland::activation=debug,seeddesk=info,warn",
            "seeddesk_core=debug,smithay::wayland=info,warn",
            "seeddesk::compositor::wayland",
            "my-crate=trace,off",
        ] {
            assert!(
                validate_log_filter(valid).is_ok(),
                "expected valid log_filter {valid:?}"
            );
        }
        let max_len = "a".repeat(MAX_LOG_FILTER_BYTES);
        assert!(validate_log_filter(&max_len).is_ok());
        let too_long = "a".repeat(MAX_LOG_FILTER_BYTES + 1);

        for invalid in [
            "",
            " ",
            ",",
            "seeddesk=debug,",
            ",seeddesk=debug",
            "seeddesk=debug,,warn",
            "=debug",
            "seeddesk=",
            "seeddesk=bogus",
            "seeddesk=debug=info",
            "seeddesk=4",
            "4",
            "::seeddesk=debug",
            "seeddesk::=debug",
            "seeddesk:compositor=debug",
            "seeddesk:::compositor=debug",
            "-seeddesk=debug",
            "1seeddesk=debug",
            "seeddesk=debug warn",
            "seeddesk=debug\nwarn",
            "seeddesk=debug;id",
            "seeddesk[{field}]=debug",
            "seeddesk='debug'",
            too_long.as_str(),
        ] {
            assert!(
                validate_log_filter(invalid).is_err(),
                "expected invalid log_filter {invalid:?}"
            );
        }
    }

    #[test]
    fn restart_wire_keeps_legacy_opcode_and_supports_additive_log_filter() {
        assert_eq!(encode_question(&Question::Restart), vec![RESTART]);
        let filter = "seeddesk::compositor=debug,seeddesk=info,warn";
        let mut expected = vec![RESTART_WITH_LOG_FILTER];
        expected.extend((filter.len() as u32).to_le_bytes());
        expected.extend(filter.as_bytes());
        assert_eq!(
            encode_question(&Question::RestartWithLogFilter(filter.to_owned())),
            expected
        );

        // Plain restart sends legacy opcode 2 only.
        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut code = [0u8; 1];
            server.read_exact(&mut code).unwrap();
            assert_eq!(code[0], RESTART);
            answer(server, Ok(Answer::Restarting { original: 11 }));
        });
        assert_eq!(restart_broker_on(client, None).unwrap(), 11);
        handle.join().unwrap();

        // Filtered restart sends opcode 5 + length-prefixed UTF-8 filter.
        let (client, mut server) = UnixStream::pair().unwrap();
        let expected_wire = expected.clone();
        let handle = std::thread::spawn(move || {
            let mut received = vec![0u8; expected_wire.len()];
            server.read_exact(&mut received).unwrap();
            assert_eq!(received, expected_wire);
            answer(server, Ok(Answer::Restarting { original: 22 }));
        });
        assert_eq!(restart_broker_on(client, Some(filter)).unwrap(), 22);
        handle.join().unwrap();

        // Listener accepts both legacy opcode 2 and additive opcode 5.
        let runtime = tempfile::tempdir().unwrap();
        let listener = Listener::bind(runtime.path()).unwrap();
        let mut plain_client = UnixStream::connect(runtime.path().join(SOCKET_NAME)).unwrap();
        plain_client.write_all(&[RESTART]).unwrap();
        let (stream, question) = listener.next().unwrap().unwrap();
        assert_eq!(question, Question::Restart);
        answer(stream, Ok(Answer::Restarting { original: 15 }));
        let mut reply = Vec::new();
        plain_client.read_to_end(&mut reply).unwrap();
        assert_eq!(
            decode(&question, &reply).unwrap(),
            Answer::Restarting { original: 15 }
        );

        let mut filtered_client = UnixStream::connect(runtime.path().join(SOCKET_NAME)).unwrap();
        filtered_client.write_all(&expected).unwrap();
        let (stream, question) = listener.next().unwrap().unwrap();
        assert_eq!(question, Question::RestartWithLogFilter(filter.to_owned()));
        answer(stream, Ok(Answer::Restarting { original: 22 }));
        reply.clear();
        filtered_client.read_to_end(&mut reply).unwrap();
        assert_eq!(
            decode(&question, &reply).unwrap(),
            Answer::Restarting { original: 22 }
        );

        // Listener rejects malformed opcode 5 payloads cleanly with an error reply.
        for bad_frame in [
            [vec![RESTART_WITH_LOG_FILTER], 0u32.to_le_bytes().to_vec()].concat(),
            [
                vec![RESTART_WITH_LOG_FILTER],
                ((MAX_LOG_FILTER_BYTES + 1) as u32).to_le_bytes().to_vec(),
            ]
            .concat(),
            [
                vec![RESTART_WITH_LOG_FILTER],
                3u32.to_le_bytes().to_vec(),
                b"a=b".to_vec(),
            ]
            .concat(),
            [
                vec![RESTART_WITH_LOG_FILTER],
                2u32.to_le_bytes().to_vec(),
                vec![0xff, 0xfe],
            ]
            .concat(),
        ] {
            let mut client = UnixStream::connect(runtime.path().join(SOCKET_NAME)).unwrap();
            client.write_all(&bad_frame).unwrap();
            assert!(listener.next().unwrap().is_none());
            let mut reply = Vec::new();
            client.read_to_end(&mut reply).unwrap();
            assert!(decode(&Question::RestartWithLogFilter("debug".into()), &reply).is_err());
        }

        // Older supervisors drop unknown opcode 5 with EOF and no payload.
        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut code = [0u8; 1];
            server.read_exact(&mut code).unwrap();
            assert_eq!(code[0], RESTART_WITH_LOG_FILTER);
            drop(server);
        });
        let error = restart_broker_on(client, Some("seeddesk=debug,warn")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(error.to_string().contains("log_filter"));
        handle.join().unwrap();
    }
}
