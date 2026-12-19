//! Adopt only logind's facts, never a request's identity or cgroup pathname.
use super::{policy, sys, wire};
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    ptr,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub id: String,
    pub uid: u32,
    pub seat: String,
    pub vt: u32,
    pub leader: i32,
    pub scope: String,
    pub remote: bool,
    pub class: String,
    pub state: String,
    pub kind: String,
    pub desktop: String,
    pub service: String,
    pub tty: String,
}
impl Facts {
    pub fn path(&self) -> PathBuf {
        Path::new("/sys/fs/cgroup/user.slice")
            .join(format!("user-{}.slice", self.uid))
            .join(&self.scope)
    }
    pub(super) fn validate(&self, uid: u32) -> io::Result<()> {
        self.validate_identity(uid)?;
        if !matches!(self.state.as_str(), "active" | "online") {
            return Err(wire::invalid(
                "logind did not name a local desktop login of the installed account",
            ));
        }
        Ok(())
    }
    fn validate_identity(&self, uid: u32) -> io::Result<()> {
        if self.uid != uid
            || self.uid == 0
            || self.seat != "seat0"
            || self.vt == 0
            || self.vt > 63
            || self.leader <= 1
            || self.remote
            || self.class != "user"
            || !valid_id(&self.id)
            || self.scope != format!("session-{}.scope", self.id)
            || !policy::valid_scope(uid, &self.path())
        {
            return Err(wire::invalid(
                "logind did not name a local desktop login of the installed account",
            ));
        }
        Ok(())
    }
}
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}
pub fn ready(fd: &OwnedFd) -> io::Result<bool> {
    let mut watch = sys::PollFd {
        fd: fd.as_raw_fd(),
        events: sys::POLLIN,
        revents: 0,
    };
    // A ready pidfd is an ended process: poll's count is the answer.
    sys::poll_ready(std::slice::from_mut(&mut watch), 0)?;
    Ok(watch.revents != 0)
}

pub fn maintenance_facts(account: &policy::Account) -> io::Result<Facts> {
    let id = account
        .scope
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("session-"))
        .and_then(|name| name.strip_suffix(".scope"))
        .ok_or_else(|| wire::invalid("invalid recorded login"))?;
    let facts = Bus::open()?.facts(id)?;
    facts.validate(account.uid)?;
    if facts.path() != account.scope {
        return Err(wire::invalid("recorded login changed"));
    }
    Ok(facts)
}
pub(super) fn peer_handle(stream: &UnixStream) -> io::Result<OwnedFd> {
    sys::peer_pidfd(stream.as_fd())
}
/// A display manager's login, as its session program asked the one-shot
/// preparer to open it: logind names the login from the kernel peer, never
/// from the request, which carries at most the seat the display manager
/// stated to its session.
pub struct DisplayManagerLogin {
    pub facts: Facts,
    pub leader: OwnedFd,
    pub seat: Option<String>,
    /// The login contract the session program asked for.
    pub contract: u32,
}

/// The login contract a display manager's request asks for, by its operation,
/// and the seat it names.
fn display_manager_request(packet: &wire::Packet) -> io::Result<(u32, Option<String>)> {
    let mut request = wire::Reader(&packet.body);
    let contract = match request.operation()? {
        wire::OPENED_LOGIN => super::capability::FIRST_LOGIN_CONTRACT,
        wire::OPENED_LOGIN_V2 => 2,
        _ => 0,
    };
    if contract == 0 || !packet.fds.is_empty() {
        return Err(wire::invalid(
            "display-manager preparation accepts no login, process, path or descriptors",
        ));
    }
    if request.0.is_empty() {
        return Ok((contract, None));
    }
    let seat = String::from_utf8(request.bytes()?.to_vec())
        .map_err(|_| wire::invalid("the display manager's seat is not text"))?;
    request.finish()?;
    if !super::session::valid_seat(&seat) {
        return Err(wire::invalid("the display manager named an invalid seat"));
    }
    Ok((contract, Some(seat)))
}

pub fn display_manager_login(
    account: &policy::Account,
    stream: &UnixStream,
) -> io::Result<DisplayManagerLogin> {
    let peer = wire::peer(stream)?;
    if peer.uid != account.uid {
        return Err(wire::invalid("foreign login adoption account"));
    }
    let pinned = peer_handle(stream)?;
    if ready(&pinned)? {
        return Err(wire::invalid("login peer ended"));
    }
    let mut connection = stream.try_clone()?;
    // The session program sends its request right after it connects, or
    // ends; one a busy machine holds back is awaited.
    let packet = super::free_time::receive(
        &mut connection,
        peer.pid,
        "login.dm_request",
        std::time::Duration::from_secs(10),
        "the display manager's session program",
    )?;
    let (contract, seat) = display_manager_request(&packet)?;
    super::display_manager::require_account_mode(super::launch_mode::read()?)?;
    let bus = Bus::open()?.watch_login_peer(&pinned, &connection)?;
    let id = bus.session_of(peer.pid)?;
    let facts = bus.facts(&id)?;
    facts.validate(account.uid)?;
    super::display_manager::admit(&facts, account.uid)?;
    let peer_group = fs::read_to_string(format!("/proc/{}/cgroup", peer.pid))?;
    let kernel = facts.path();
    let kernel = kernel.strip_prefix("/sys/fs/cgroup").unwrap();
    if bus.session_of(peer.pid)? != facts.id || !kernel_group_matches(&peer_group, kernel) {
        return Err(wire::invalid(
            "the connected session program does not belong to this display-manager login",
        ));
    }
    let leader = sys::login_pidfd(facts.leader)?;
    if ready(&leader)? {
        return Err(wire::invalid("logind leader ended"));
    }
    let group = fs::read_to_string(format!("/proc/{}/cgroup", facts.leader))?;
    if !kernel_group_matches(&group, kernel) {
        return Err(wire::invalid("logind leader left its login scope"));
    }
    if ready(&leader)? || ready(&pinned)? {
        return Err(wire::invalid("logind leader or peer identity changed"));
    }
    // Repeat logind's complete answer to reject a transition meanwhile.
    if facts != bus.facts(&id)? {
        return Err(wire::invalid("logind login changed during adoption"));
    }
    Ok(DisplayManagerLogin {
        facts,
        leader,
        seat,
        contract,
    })
}

/// The login a predecessor opener in this unit process opened, named by its
/// identity: logind must still record it as the account's live local login
/// whose leader is the PAM child this process inherited.
pub fn continued_login(account: &policy::Account, id: &str, child: i32) -> io::Result<Facts> {
    let facts = Bus::open()?.facts(id)?;
    facts.validate(account.uid)?;
    if facts.leader != child {
        return Err(wire::invalid(
            "the continued login's leader is not this opener's PAM child",
        ));
    }
    Ok(facts)
}

pub fn await_opened_login(
    account: &policy::Account,
    child: i32,
    timeout: std::time::Duration,
) -> io::Result<Facts> {
    let pinned = sys::child_pidfd(child)?;
    let bus = Bus::open()?;
    // Counted in time the machine was free for the PAM child's group: logind
    // and PAM held back by a busy machine are still awaited.
    let busy = super::free_time::Reader::of_process(child);
    // Held on the test clock, the wait is judged on that clock alone; this
    // loop looks every 10 ms, so a move is seen without a wake.
    let clock = super::held_clock::Wait::start("login.opened");
    let observe = || super::free_time::judged(clock.look(), || busy.read());
    let first = observe();
    let mut patience = super::free_time::Patience::start(first.at, first.busy, timeout);
    loop {
        if let Ok(id) = bus.session_of(child) {
            let facts = bus.facts(&id)?;
            if opened_login_ready(&facts, account.uid, child)? {
                return Ok(facts);
            }
        }
        let look = observe();
        if ready(&pinned)? || patience.observe(look.at, look.busy) {
            return Err(wire::invalid(
                "fixed PAM opener did not publish a live login",
            ));
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt logind's new login has no readiness descriptor
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
fn opened_login_ready(facts: &Facts, uid: u32, child: i32) -> io::Result<bool> {
    facts.validate_identity(uid)?;
    if facts.leader != child {
        return Err(wire::invalid("PAM child is not the opened login leader"));
    }
    // logind publishes the session before its scope start job finishes. Keep
    // the exact PAM child pinned and wait within the existing opener deadline;
    // adoption and record publication still require active or online state.
    if facts.state == "opening" {
        return Ok(false);
    }
    facts.validate(uid)?;
    Ok(true)
}
fn kernel_group_matches(document: &str, below_mount: &Path) -> bool {
    let wanted = format!("/{}", below_mount.display());
    document
        .lines()
        .any(|line| line.strip_prefix("0::") == Some(wanted.as_str()))
}
pub fn publish(facts: &Facts, nonce: &str) -> io::Result<()> {
    publish_at(facts, Path::new(policy::LOGIN_RECORD), nonce)
}
fn record_matches(bytes: &[u8], facts: &Facts) -> bool {
    bytes == format!("{}\n", facts.path().display()).as_bytes()
}
pub fn retire_record(facts: &Facts) -> io::Result<()> {
    let path = Path::new(policy::LOGIN_RECORD);
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.mode() & 0o022 != 0
        || metadata.len() > 4096
    {
        return Err(wire::invalid("cannot retire an unprotected login record"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if record_matches(&bytes, facts) {
        fs::remove_file(path)?;
    }
    Ok(())
}
fn publish_at(facts: &Facts, path: &Path, nonce: &str) -> io::Result<()> {
    facts.validate(facts.uid)?;
    let parent = path
        .parent()
        .ok_or_else(|| wire::invalid("login record has no parent"))?;
    if !super::runtime::protected_directory(&policy::protected(parent)?) {
        return Err(wire::invalid("unprotected login record parent"));
    }
    if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(wire::invalid("invalid session nonce"));
    }
    publish_record(facts, path, nonce, 0, 0)
}

/// Publish a small root-owned 0644 record atomically beside the login record.
pub fn publish_root_file(path: &Path, contents: &str) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| wire::invalid("a root record has no parent"))?;
    if !super::runtime::protected_directory(&policy::protected(parent)?) {
        return Err(wire::invalid("unprotected root record parent"));
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| wire::invalid("invalid root record name"))?;
    let temporary = parent.join(format!(".{name}-{}", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC)
            .open(&temporary)?;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        fs::File::open(parent)?.sync_all()
    })();
    let _ = fs::remove_file(&temporary);
    result
}

// The owner arguments let filesystem fixtures exercise the exact descriptor
// publication without real root. The production entry above fixes both at zero.
fn publish_record(
    facts: &Facts,
    path: &Path,
    nonce: &str,
    owner: u32,
    group: u32,
) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| wire::invalid("login record has no parent"))?;
    let temporary = parent.join(format!(".login-session-{nonce}"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC)
        .open(&temporary)?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        std::os::unix::fs::fchown(&file, Some(owner), Some(group))?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != owner
            || metadata.gid() != group
            || metadata.nlink() != 1
            || metadata.mode() & 0o7777 != 0o644
        {
            return Err(wire::invalid(
                "login record must be a root-owned regular file at mode 0644",
            ));
        }
        file.write_all(format!("{}\n", facts.path().display()).as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        fs::File::open(parent)?.sync_all()
    })();
    let _ = fs::remove_file(&temporary);
    result
}

/// Root observes the parallel session before PAM opens VT9. Its exact leader
/// stays pinned; no account request can choose what gets activated at logout.
pub struct ReturnSession {
    facts: Facts,
    leader: OwnedFd,
}
pub fn capture_return_session(uid: u32) -> io::Result<ReturnSession> {
    let bus = Bus::open()?;
    let (id, path) = bus.active_seat_session()?;
    let facts = bus.facts(&id)?;
    facts.validate(uid)?;
    if facts.vt == 9 || !matches!(bus.text(&path, c"Type")?.as_str(), "x11" | "wayland") {
        return Err(wire::invalid(
            "the fixed opener has no selected parallel graphical login",
        ));
    }
    let leader = sys::child_pidfd(facts.leader)?;
    if ready(&leader)? {
        return Err(wire::invalid(
            "the parallel login ended before account launch",
        ));
    }
    Ok(ReturnSession { facts, leader })
}
/// The parallel login an earlier opener of this unit captured, named by its
/// identity. An opener continuing its predecessor's login cannot read it off
/// the seat, which shows VT9; the named login must still be the account's own
/// live graphical login away from VT9.
pub fn named_return_session(uid: u32, id: &str) -> io::Result<ReturnSession> {
    let bus = Bus::open()?;
    let facts = bus.facts(id)?;
    facts.validate(uid)?;
    if facts.vt == 9 || !matches!(facts.kind.as_str(), "x11" | "wayland") {
        return Err(wire::invalid(
            "the fixed opener's parallel graphical login is no longer available",
        ));
    }
    let leader = sys::child_pidfd(facts.leader)?;
    if ready(&leader)? {
        return Err(wire::invalid(
            "the parallel login ended before the next login",
        ));
    }
    Ok(ReturnSession { facts, leader })
}
impl ReturnSession {
    /// The parallel login's identity, which names it to a re-executed opener.
    pub fn id(&self) -> &str {
        &self.facts.id
    }
    fn verify(&self, bus: &Bus) -> io::Result<()> {
        if ready(&self.leader)? {
            return Err(wire::invalid("the selected parallel login has ended"));
        }
        let current = bus.facts(&self.facts.id)?;
        current.validate(self.facts.uid)?;
        if current.leader != self.facts.leader
            || current.vt != self.facts.vt
            || current.scope != self.facts.scope
        {
            return Err(wire::invalid("the selected parallel login changed"));
        }
        Ok(())
    }

    pub fn activate(
        &self,
        departing: Option<&str>,
        deadline: std::time::Instant,
    ) -> io::Result<()> {
        if ready(&self.leader)? {
            return Err(wire::invalid("the selected parallel login has ended"));
        }
        let mut bus = Bus::open()?;
        bus.deadline = Some(deadline);
        // The cleanup's deadline is on the cleanup's clock, held or real.
        bus.now = super::held_clock::cleanup_now;
        self.verify(&bus)?;
        let id = CString::new(self.facts.id.as_str()).unwrap();
        confirm_seat_activation(
            deadline,
            || {
                if ready(&self.leader)? {
                    return Err(wire::invalid("the selected parallel login has ended"));
                }
                match departing {
                    Some(id) => bus.session_exists(id).map(|exists| !exists),
                    None => Ok(true),
                }
            },
            || {
                // Retirement can take time. Recheck the pinned destination
                // immediately before the request, as well as after it.
                self.verify(&bus)?;
                bus.begin_call()?;
                checked(unsafe {
                    (bus.call)(
                        bus.bus,
                        c"org.freedesktop.login1".as_ptr(),
                        c"/org/freedesktop/login1".as_ptr(),
                        c"org.freedesktop.login1.Manager".as_ptr(),
                        c"ActivateSession".as_ptr(),
                        ptr::null_mut(),
                        ptr::null_mut::<*mut c_void>(),
                        c"s".as_ptr(),
                        id.as_ptr(),
                    )
                })
            },
            || {
                if ready(&self.leader)? {
                    return Err(wire::invalid("the selected parallel login has ended"));
                }
                if bus.active_seat_session()?.0 != self.facts.id {
                    return Ok(false);
                }
                // Preserve the pinned identity check through confirmation,
                // not only before the request whose reply may time out.
                self.verify(&bus)?;
                Ok(true)
            },
            super::held_clock::cleanup_now,
            // The deadline is on the cleanup's clock, held or real; while
            // held, the cadence of asking again is on the real clock, so a
            // held clock that stands never stops the asking.
            |until| wait_for_the_seat(&self.leader, until),
        )
    }
}

/// How long the return to the previous login waits before it asks again:
/// without a hold, what is left before `until`, at most 100 ms, as always;
/// while the cleanup is held, 100 ms of real time, whatever the standing
/// clock says is left.
pub(crate) fn seat_wait(
    until: std::time::Instant,
    now: std::time::Instant,
    held: bool,
) -> std::time::Duration {
    const CADENCE: std::time::Duration = std::time::Duration::from_millis(100);
    if held {
        CADENCE
    } else {
        sys::left_before(until, now).map_or(std::time::Duration::ZERO, |left| left.min(CADENCE))
    }
}

/// Waits [`seat_wait`] for the parallel login to answer, or for its leader
/// `leader` to end.
pub(crate) fn wait_for_the_seat(leader: &OwnedFd, until: std::time::Instant) -> io::Result<()> {
    let (now, held) = super::held_clock::cleanup_look();
    // login bound: the cadence of asking logind again while the seat returns
    // to the parallel login; the deadline is checked on the cleanup's clock.
    if sys::ready_before(leader, sys::watchdog() + seat_wait(until, now, held))? {
        Err(wire::invalid("the selected parallel login has ended"))
    } else {
        Ok(())
    }
}

/// [`confirm_seat_activation`] with the seat already retired and the
/// request already made, for tests of its asking.
#[cfg(test)]
pub(crate) fn confirm_seat_activation_for_tests(
    deadline: std::time::Instant,
    now: impl FnMut() -> std::time::Instant,
    selected: impl FnMut() -> io::Result<bool>,
    wait: impl FnMut(std::time::Instant) -> io::Result<()>,
) -> io::Result<()> {
    confirm_seat_activation(deadline, || Ok(true), || Ok(()), selected, now, wait)
}

/// A half-second method reply is not the completion of a loaded VT switch.
/// Wait for the departing login's VT teardown, then send the request once and
/// confirm logind's actual seat state, spending the
/// caller's existing cleanup budget. A timed-out reply is an unknown outcome;
/// it neither justifies another request nor makes an inactive seat a success.
fn confirm_seat_activation(
    deadline: std::time::Instant,
    mut retired: impl FnMut() -> io::Result<bool>,
    activate: impl FnOnce() -> io::Result<()>,
    mut selected: impl FnMut() -> io::Result<bool>,
    mut now: impl FnMut() -> std::time::Instant,
    mut wait: impl FnMut(std::time::Instant) -> io::Result<()>,
) -> io::Result<()> {
    let expired = || {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "parallel login activation did not finish within its cleanup deadline",
        )
    };
    let mut activate = Some(activate);
    loop {
        if now() >= deadline {
            return Err(expired());
        }
        if activate.is_some() {
            match retired() {
                Ok(true) => {
                    if now() >= deadline {
                        return Err(expired());
                    }
                    if let Err(error) = activate.take().unwrap()()
                        && error.kind() != io::ErrorKind::TimedOut
                    {
                        return Err(error);
                    }
                }
                Ok(false) => (),
                Err(error) if error.kind() == io::ErrorKind::TimedOut => (),
                Err(error) => return Err(error),
            }
        }
        if activate.is_none() {
            match selected() {
                Ok(true) if now() < deadline => return Ok(()),
                Ok(_) => (),
                Err(error) if error.kind() == io::ErrorKind::TimedOut => (),
                Err(error) => return Err(error),
            }
        }
        let at = now();
        if at >= deadline {
            return Err(expired());
        }
        wait(deadline.min(at + std::time::Duration::from_millis(100)))?;
    }
}

// sd-bus is loaded from the host's systemd package, like the existing native
// PAM library. No shell, login profile, account path or runtime generation is
// involved. A call made for a login waits for logind's answer or the bus's
// end, and gives up a logind that does neither once its own group was free
// for LOGIND_PATIENCE; the calls of a login that already ended keep a
// half-second bound, narrowed by its shared cleanup deadline while a parallel
// session's activation is confirmed.
type Call = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    *const c_char,
    *const c_char,
    *mut c_void,
    *mut *mut c_void,
    *const c_char,
    ...
) -> c_int;
type Callback = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut BusError) -> c_int;
type CallAsync = unsafe extern "C" fn(
    *mut c_void,
    *mut *mut c_void,
    *const c_char,
    *const c_char,
    *const c_char,
    *const c_char,
    Callback,
    *mut c_void,
    *const c_char,
    ...
) -> c_int;
// sd_bus_error, whose strings remain owned by libsystemd until error_free.
#[repr(C)]
struct BusError {
    name: *const c_char,
    message: *const c_char,
    need_free: c_int,
}
type MessageRead = unsafe extern "C" fn(*mut c_void, *const c_char, ...) -> c_int;

/// logind's own control group: with the machine's figures, the free time a
/// silent logind is judged on (`free_time`).
const LOGIND_GROUP: &str = "system.slice/systemd-logind.service";
/// How long logind may show no progress, while the machine is free for it,
/// before a login gives up a call: as long as `pam_systemd` gives it (the
/// sd-bus default of 25 s), counted on free time.
const LOGIND_PATIENCE: std::time::Duration = std::time::Duration::from_secs(25);
const LOGIND: &CStr = c"org.freedesktop.login1";
const MANAGER: &CStr = c"/org/freedesktop/login1";

/// How a logind call waits for its reply.
#[derive(Debug, PartialEq, Eq)]
enum CallWait {
    /// Until logind answers or the bus ends.
    AnswerOrEnd,
    /// At most this many microseconds of wall time.
    Within(u64),
}

/// The wait of a logind call made at `now` on a connection whose calls are
/// bounded by `deadline`, if any: the shared cleanup budget of a login that
/// already ended.
fn call_wait(deadline: Option<std::time::Instant>, now: std::time::Instant) -> CallWait {
    match deadline {
        None => CallWait::AnswerOrEnd,
        Some(deadline) => CallWait::Within(
            deadline
                .saturating_duration_since(now)
                .min(std::time::Duration::from_millis(500))
                .as_micros() as u64,
        ),
    }
}

/// A call's refusal: why, and the D-Bus error's name if logind gave one.
struct Refusal {
    error: io::Error,
    name: Option<String>,
}
impl From<io::Error> for Refusal {
    fn from(error: io::Error) -> Self {
        Self { error, name: None }
    }
}

/// A reply, unreferenced when dropped.
struct Reply<'a> {
    bus: &'a Bus,
    message: *mut c_void,
}
impl Drop for Reply<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.bus.message_unref)(self.message);
        }
    }
}

/// The reply an asynchronous call is waiting for, kept by [`keep_reply`].
struct Pending {
    reply: std::cell::Cell<*mut c_void>,
    keep: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
}
unsafe extern "C" fn keep_reply(
    message: *mut c_void,
    pending: *mut c_void,
    _error: *mut BusError,
) -> c_int {
    // SAFETY: `pending` is the Pending that await_reply keeps alive until
    // the call's slot is unreferenced, and sd-bus calls this on its thread.
    let pending = unsafe { &*pending.cast::<Pending>() };
    pending.reply.set(unsafe { (pending.keep)(message) });
    0
}

fn wait_for_bus_with(
    bus_fd: i32,
    bus_events: i16,
    peer_fd: i32,
    connection_fd: i32,
    wait: std::time::Duration,
    mut poll: impl FnMut(&mut [sys::PollFd], i32) -> io::Result<usize>,
) -> io::Result<()> {
    let mut watches = [
        sys::PollFd {
            fd: bus_fd,
            events: bus_events,
            revents: 0,
        },
        sys::PollFd {
            fd: peer_fd,
            events: sys::POLLIN,
            revents: 0,
        },
        // Only hangup/error cancels: a peer may half-close its request side
        // while it still owns the answer side of this connection.
        sys::PollFd {
            fd: connection_fd,
            events: 0,
            revents: 0,
        },
    ];
    let wait = if wait.is_zero() {
        0
    } else {
        wait.as_millis().saturating_add(1).min(i32::MAX as u128) as i32
    };
    // login bound: wait is the remaining free-time patience of this logind
    // request; zero is an immediate cancellation check before dispatch.
    match poll(&mut watches, wait) {
        Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(()),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    // Cancellation wins when the bus and the pinned peer are ready together.
    if watches[1].revents != 0 || watches[2].revents != 0 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "the display manager's session program ended",
        ));
    }
    Ok(())
}

struct LoginPeer {
    process: OwnedFd,
    connection: UnixStream,
}

struct Bus {
    library: *mut c_void,
    bus: *mut c_void,
    call: Call,
    call_async: CallAsync,
    process: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int,
    wait: unsafe extern "C" fn(*mut c_void, u64) -> c_int,
    get_fd: unsafe extern "C" fn(*mut c_void) -> c_int,
    get_events: unsafe extern "C" fn(*mut c_void) -> c_int,
    login_peer: Option<LoginPeer>,
    slot_unref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    message_ref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    message_error: unsafe extern "C" fn(*mut c_void) -> *const BusError,
    error_errno: unsafe extern "C" fn(*const BusError) -> c_int,
    enter: unsafe extern "C" fn(*mut c_void, c_char, *const c_char) -> c_int,
    read_basic: unsafe extern "C" fn(*mut c_void, c_char, *mut c_void) -> c_int,
    read: MessageRead,
    unref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    message_unref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    timeout: unsafe extern "C" fn(*mut c_void, u64) -> c_int,
    error_free: unsafe extern "C" fn(*mut BusError),
    deadline: Option<std::time::Instant>,
    /// The clock `deadline` is read on: the real one, or a held cleanup's.
    now: fn() -> std::time::Instant,
}
fn checked(code: i32) -> io::Result<()> {
    if code < 0 {
        Err(io::Error::from_raw_os_error(-code))
    } else {
        Ok(())
    }
}
impl Bus {
    unsafe fn symbol<T: Copy>(library: *mut c_void, name: &CStr) -> io::Result<T> {
        let value = unsafe { sys::dlsym(library, name.as_ptr()) };
        if value.is_null() {
            return Err(wire::invalid("systemd login API unavailable"));
        }
        Ok(unsafe { std::mem::transmute_copy(&value) })
    }
    fn open() -> io::Result<Self> {
        let library = unsafe { sys::dlopen(c"libsystemd.so.0".as_ptr(), 2) };
        if library.is_null() {
            return Err(wire::invalid("systemd login library unavailable"));
        }
        let result = (|| unsafe {
            let open: unsafe extern "C" fn(*mut *mut c_void) -> c_int =
                Self::symbol(library, c"sd_bus_open_system")?;
            let mut value = Self {
                library,
                bus: ptr::null_mut(),
                call: Self::symbol(library, c"sd_bus_call_method")?,
                call_async: Self::symbol(library, c"sd_bus_call_method_async")?,
                process: Self::symbol(library, c"sd_bus_process")?,
                // login bound: waits at most until the next look of a call's
                // free-time patience on logind's group (await_reply).
                wait: Self::symbol(library, c"sd_bus_wait")?,
                get_fd: Self::symbol(library, c"sd_bus_get_fd")?,
                get_events: Self::symbol(library, c"sd_bus_get_events")?,
                login_peer: None,
                slot_unref: Self::symbol(library, c"sd_bus_slot_unref")?,
                message_ref: Self::symbol(library, c"sd_bus_message_ref")?,
                message_error: Self::symbol(library, c"sd_bus_message_get_error")?,
                error_errno: Self::symbol(library, c"sd_bus_error_get_errno")?,
                enter: Self::symbol(library, c"sd_bus_message_enter_container")?,
                read_basic: Self::symbol(library, c"sd_bus_message_read_basic")?,
                read: Self::symbol(library, c"sd_bus_message_read")?,
                unref: Self::symbol(library, c"sd_bus_unref")?,
                message_unref: Self::symbol(library, c"sd_bus_message_unref")?,
                // login bound: set to wait for ever below (a login's calls
                // end on logind's answer, the bus's end or their free-time
                // patience); begin_call narrows it only for a login that
                // already ended, within its cleanup budget.
                timeout: Self::symbol(library, c"sd_bus_set_method_call_timeout")?,
                error_free: Self::symbol(library, c"sd_bus_error_free")?,
                deadline: None,
                now: sys::watchdog,
            };
            // Ownership passes to value, including failure cleanup.
            value.library = ptr::null_mut();
            checked(open(&raw mut value.bus))?;
            checked((value.timeout)(value.bus, u64::MAX))?;
            value.library = library;
            Ok(value)
        })();
        if result.is_err() {
            unsafe {
                sys::dlclose(library);
            }
        }
        result
    }
    fn begin_call(&self) -> io::Result<()> {
        match call_wait(self.deadline, (self.now)()) {
            CallWait::Within(0) => Err(io::ErrorKind::TimedOut.into()),
            CallWait::Within(micros) => checked(unsafe { (self.timeout)(self.bus, micros) }),
            CallWait::AnswerOrEnd => Ok(()),
        }
    }
    /// Call `member` of logind with one or two string arguments: within the
    /// cleanup budget on a connection that has one, else until logind
    /// answers, the bus ends, or logind shows no progress for its patience.
    fn method(
        &self,
        path: &CStr,
        interface: &CStr,
        member: &CStr,
        arguments: &[&CStr],
    ) -> Result<Reply<'_>, Refusal> {
        let (types, first, second) = match arguments {
            [first] => (c"s", first.as_ptr(), ptr::null()),
            [first, second] => (c"ss", first.as_ptr(), second.as_ptr()),
            _ => return Err(wire::invalid("a logind call takes one or two arguments").into()),
        };
        if self.deadline.is_none() {
            return self.await_reply(|callback, pending, slot| unsafe {
                (self.call_async)(
                    self.bus,
                    slot,
                    LOGIND.as_ptr(),
                    path.as_ptr(),
                    interface.as_ptr(),
                    member.as_ptr(),
                    callback,
                    pending,
                    types.as_ptr(),
                    first,
                    second,
                )
            });
        }
        self.begin_call()?;
        let mut error = BusError {
            name: ptr::null(),
            message: ptr::null(),
            need_free: 0,
        };
        let mut message = ptr::null_mut();
        let code = unsafe {
            (self.call)(
                self.bus,
                LOGIND.as_ptr(),
                path.as_ptr(),
                interface.as_ptr(),
                member.as_ptr(),
                (&raw mut error).cast(),
                &raw mut message,
                types.as_ptr(),
                first,
                second,
            )
        };
        let reply = Reply { bus: self, message };
        let name = (!error.name.is_null()).then(|| {
            unsafe { CStr::from_ptr(error.name) }
                .to_string_lossy()
                .into_owned()
        });
        unsafe {
            (self.error_free)(&raw mut error);
        }
        match checked(code) {
            Ok(()) => Ok(reply),
            Err(error) => Err(Refusal { error, name }),
        }
    }
    fn watch_login_peer(mut self, peer: &OwnedFd, connection: &UnixStream) -> io::Result<Self> {
        self.login_peer = Some(LoginPeer {
            process: peer.try_clone()?,
            connection: connection.try_clone()?,
        });
        Ok(self)
    }

    fn check_login_peer(&self) -> io::Result<()> {
        if let Some(peer) = &self.login_peer {
            wait_for_bus_with(
                -1,
                0,
                peer.process.as_raw_fd(),
                peer.connection.as_raw_fd(),
                std::time::Duration::ZERO,
                sys::poll_ready,
            )?;
        }
        Ok(())
    }

    fn wait_for_reply(&self, wait: std::time::Duration) -> io::Result<()> {
        if let Some(peer) = &self.login_peer {
            let fd = unsafe { (self.get_fd)(self.bus) };
            checked(fd)?;
            let events = unsafe { (self.get_events)(self.bus) };
            checked(events)?;
            // login bound: this poll carries the remaining free-time patience,
            // and the pinned session's exit cancels it even under full pressure.
            return wait_for_bus_with(
                fd,
                events as i16,
                peer.process.as_raw_fd(),
                peer.connection.as_raw_fd(),
                wait,
                sys::poll_ready,
            );
        }
        let micros = wait.as_micros().saturating_add(1).min(u64::MAX as u128) as u64;
        let code = unsafe { (self.wait)(self.bus, micros) };
        match checked(code) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(()),
            result => result,
        }
    }

    /// Issue an asynchronous call and wait for its reply, the bus's end, or
    /// logind's group to show no progress for [`LOGIND_PATIENCE`] of free time.
    fn await_reply(
        &self,
        issue: impl FnOnce(Callback, *mut c_void, *mut *mut c_void) -> c_int,
    ) -> Result<Reply<'_>, Refusal> {
        let pending = Pending {
            reply: std::cell::Cell::new(ptr::null_mut()),
            keep: self.message_ref,
        };
        let mut slot = ptr::null_mut();
        checked(issue(
            keep_reply,
            (&raw const pending).cast_mut().cast(),
            &raw mut slot,
        ))?;
        let busy = super::free_time::Reader::of_group(LOGIND_GROUP);
        // Held on the test clock, judged on that clock alone. A move reaches
        // this wait at its next look: sd-bus's own wait takes no other
        // descriptor, and no test moves this wait.
        let clock = super::held_clock::Wait::start("login.logind_call");
        let observe = || super::free_time::judged(clock.look(), || busy.read());
        let first = observe();
        let waited = super::free_time::await_answer_with(
            -1,
            super::free_time::Patience::start(first.at, first.busy, LOGIND_PATIENCE),
            observe,
            |_, wait| {
                self.check_login_peer()?;
                if self.answered(&pending)? {
                    return Ok(true);
                }
                self.wait_for_reply(wait)?;
                self.check_login_peer()?;
                self.answered(&pending)
            },
            "logind",
        );
        // Ends the call if it is still waiting; the reply, if any, is ours.
        unsafe {
            (self.slot_unref)(slot);
        }
        let reply = Reply {
            bus: self,
            message: pending.reply.get(),
        };
        waited?;
        let error = unsafe { (self.message_error)(reply.message) };
        if error.is_null() {
            return Ok(reply);
        }
        let errno = unsafe { (self.error_errno)(error) };
        let name = unsafe { (*error).name };
        Err(Refusal {
            error: io::Error::from_raw_os_error(errno),
            name: (!name.is_null()).then(|| {
                unsafe { CStr::from_ptr(name) }
                    .to_string_lossy()
                    .into_owned()
            }),
        })
    }
    /// Dispatch what the bus has read; whether `pending`'s reply came.
    fn answered(&self, pending: &Pending) -> io::Result<bool> {
        loop {
            let code = unsafe { (self.process)(self.bus, ptr::null_mut()) };
            checked(code)?;
            if !pending.reply.get().is_null() {
                return Ok(true);
            }
            if code == 0 {
                return Ok(false);
            }
        }
    }
    /// A property of logind's object at `path`, its reply entered into the
    /// value of `signature`.
    fn property(
        &self,
        path: &CStr,
        interface: &CStr,
        member: &CStr,
        signature: &CStr,
    ) -> io::Result<Reply<'_>> {
        let reply = self
            .method(
                path,
                c"org.freedesktop.DBus.Properties",
                c"Get",
                &[interface, member],
            )
            .map_err(|refusal| refusal.error)?;
        checked(unsafe { (self.enter)(reply.message, b'v' as c_char, signature.as_ptr()) })?;
        Ok(reply)
    }
    fn active_seat_session(&self) -> io::Result<(String, CString)> {
        let reply = self.property(
            c"/org/freedesktop/login1/seat/seat0",
            c"org.freedesktop.login1.Seat",
            c"ActiveSession",
            c"(so)",
        )?;
        let mut id = ptr::null::<c_char>();
        let mut path = ptr::null::<c_char>();
        checked(unsafe {
            (self.read)(reply.message, c"(so)".as_ptr(), &raw mut id, &raw mut path)
        })?;
        Ok(unsafe {
            (
                CStr::from_ptr(id).to_string_lossy().into_owned(),
                CStr::from_ptr(path).to_owned(),
            )
        })
    }
    fn session_of(&self, pid: i32) -> io::Result<String> {
        let get: unsafe extern "C" fn(i32, *mut *mut c_char) -> c_int =
            unsafe { Self::symbol(self.library, c"sd_pid_get_session")? };
        let mut id = ptr::null_mut();
        checked(unsafe { get(pid, &raw mut id) })?;
        let result = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
        unsafe {
            sys::free(id.cast());
        }
        Ok(result)
    }
    fn session_exists(&self, id: &str) -> io::Result<bool> {
        if !valid_id(id) {
            return Err(wire::invalid("invalid login selector"));
        }
        let id = CString::new(id).unwrap();
        match self.method(
            MANAGER,
            c"org.freedesktop.login1.Manager",
            c"GetSession",
            &[id.as_c_str()],
        ) {
            Ok(_) => Ok(true),
            Err(Refusal {
                name: Some(name), ..
            }) if name == "org.freedesktop.login1.NoSuchSession" => Ok(false),
            Err(refusal) => Err(refusal.error),
        }
    }
    fn facts(&self, id: &str) -> io::Result<Facts> {
        if !valid_id(id) {
            return Err(wire::invalid("invalid login selector"));
        }
        let id_c = CString::new(id).unwrap();
        let path = {
            let reply = self
                .method(
                    MANAGER,
                    c"org.freedesktop.login1.Manager",
                    c"GetSession",
                    &[id_c.as_c_str()],
                )
                .map_err(|refusal| refusal.error)?;
            let mut path = ptr::null::<c_char>();
            checked(unsafe { (self.read)(reply.message, c"o".as_ptr(), &raw mut path) })?;
            unsafe { CStr::from_ptr(path) }.to_owned()
        };
        let mut uid = 0u32;
        let mut ignored = ptr::null::<c_char>();
        self.tuple(&path, c"User", c"(uo)", |m| unsafe {
            (self.read)(m, c"(uo)".as_ptr(), &raw mut uid, &raw mut ignored)
        })?;
        let mut seat = String::new();
        self.tuple(&path, c"Seat", c"(so)", |m| {
            let mut text = ptr::null::<c_char>();
            let mut object = ptr::null::<c_char>();
            let code = unsafe { (self.read)(m, c"(so)".as_ptr(), &raw mut text, &raw mut object) };
            if code >= 0 {
                seat = unsafe { CStr::from_ptr(text) }
                    .to_string_lossy()
                    .into_owned();
            }
            code
        })?;
        let mut vt = 0u32;
        let mut leader = 0u32;
        let mut remote = 0i32;
        self.scalar(&path, c"VTNr", b'u', (&raw mut vt).cast())?;
        self.scalar(&path, c"Leader", b'u', (&raw mut leader).cast())?;
        self.scalar(&path, c"Remote", b'b', (&raw mut remote).cast())?;
        let actual_id = self.text(&path, c"Id")?;
        if actual_id != id {
            return Err(wire::invalid("logind session selector disagrees"));
        }
        Ok(Facts {
            id: actual_id,
            uid,
            seat,
            vt,
            leader: leader
                .try_into()
                .map_err(|_| wire::invalid("invalid leader"))?,
            scope: self.text(&path, c"Scope")?,
            remote: remote != 0,
            class: self.text(&path, c"Class")?,
            state: self.text(&path, c"State")?,
            kind: self.text(&path, c"Type")?,
            desktop: self.text(&path, c"Desktop")?,
            service: self.text(&path, c"Service")?,
            tty: self.text(&path, c"TTY")?,
        })
    }
    fn tuple(
        &self,
        path: &CStr,
        member: &CStr,
        signature: &CStr,
        read: impl FnOnce(*mut c_void) -> i32,
    ) -> io::Result<()> {
        let reply = self.property(path, c"org.freedesktop.login1.Session", member, signature)?;
        checked(read(reply.message))
    }
    fn scalar(&self, path: &CStr, member: &CStr, kind: u8, value: *mut c_void) -> io::Result<()> {
        let signature = [kind, 0];
        let signature = CStr::from_bytes_with_nul(&signature).unwrap();
        let reply = self.property(path, c"org.freedesktop.login1.Session", member, signature)?;
        checked(unsafe { (self.read_basic)(reply.message, kind as c_char, value) })
    }
    fn text(&self, path: &CStr, member: &CStr) -> io::Result<String> {
        let reply = self.property(path, c"org.freedesktop.login1.Session", member, c"s")?;
        let mut value = ptr::null::<c_char>();
        checked(unsafe {
            (self.read_basic)(reply.message, b's' as c_char, (&raw mut value).cast())
        })?;
        Ok(unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned())
    }
}
impl Drop for Bus {
    fn drop(&mut self) {
        unsafe {
            (self.unref)(self.bus);
            if !self.library.is_null() {
                sys::dlclose(self.library);
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::{cell::Cell, time::Duration};

    fn wait_bus(poll: impl FnMut(&mut [sys::PollFd], i32) -> io::Result<usize>) -> io::Result<()> {
        wait_for_bus_with(10, sys::POLLIN, 20, 30, Duration::from_secs(25), poll)
    }

    #[test]
    fn a_logind_wait_cancels_when_the_login_connection_closes() {
        let error = wait_bus(|watches, _| {
            for watch in watches {
                if watch.fd == 30 {
                    watch.revents = sys::POLLHUP;
                }
            }
            Ok(1)
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn a_logind_wait_watches_the_pinned_login_peer_beside_the_bus() {
        wait_bus(|watches, _| {
            assert_eq!(
                watches.iter().map(|watch| watch.fd).collect::<Vec<_>>(),
                vec![10, 20, 30]
            );
            assert_eq!(watches[1].events, sys::POLLIN);
            assert_eq!(watches[2].events, 0);
            Ok(0)
        })
        .unwrap();
    }

    #[test]
    fn a_login_peer_ending_wins_over_a_simultaneous_logind_answer() {
        let error = wait_bus(|watches, _| {
            for watch in watches {
                watch.revents = sys::POLLIN;
            }
            Ok(2)
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    }
    #[test]
    fn a_logind_call_of_a_login_waits_for_its_answer_however_busy_the_machine_is() {
        // logind answers every login of the machine, creates each login's
        // scope through the service manager and reads the account's records:
        // on a machine short of processors or disk its answer can take longer
        // than half a second, and a login asking it then failed ("Connection
        // timed out") although logind would have answered. A call made for a
        // login waits for the answer or the bus's end; one that neither comes
        // is given up on the free time of logind's own group.
        let now = sys::watchdog();
        assert_eq!(call_wait(None, now), CallWait::AnswerOrEnd);
        // The cleanup of a login that already ended keeps its shared budget,
        // narrowed so that its confirmation loop looks again.
        let second = std::time::Duration::from_secs(1);
        assert_eq!(
            call_wait(Some(now + 10 * second), now),
            CallWait::Within(500_000)
        );
        assert_eq!(
            call_wait(Some(now + second / 10), now),
            CallWait::Within(100_000)
        );
        assert_eq!(call_wait(Some(now), now + second), CallWait::Within(0));
    }

    fn run_activation(
        retired: impl FnMut() -> io::Result<bool>,
        activate: impl FnMut() -> io::Result<()>,
        active: impl FnMut() -> io::Result<bool>,
    ) -> (io::Result<()>, Duration) {
        // Anchor only: every elapsed interval is advanced by the injected Cell.
        let start = sys::watchdog();
        let now = Cell::new(start);
        let result = confirm_seat_activation(
            start + Duration::from_secs(26),
            retired,
            activate,
            active,
            || now.get(),
            |until| {
                now.set(until);
                Ok(())
            },
        );
        (result, now.get() - start)
    }

    #[test]
    fn a_timed_out_activation_reply_is_confirmed_without_repeating_the_request() {
        let requests = Cell::new(0);
        let observations = Cell::new(0);
        let (result, elapsed) = run_activation(
            || Ok(true),
            || {
                requests.set(requests.get() + 1);
                Err(io::ErrorKind::TimedOut.into())
            },
            || {
                observations.set(observations.get() + 1);
                if observations.get() == 1 {
                    Err(io::ErrorKind::TimedOut.into())
                } else {
                    Ok(observations.get() == 3)
                }
            },
        );
        result.unwrap();
        assert_eq!(requests.get(), 1);
        assert_eq!(observations.get(), 3);
        assert_eq!(elapsed, Duration::from_millis(200));
    }

    #[test]
    fn an_unactivated_seat_refuses_at_the_shared_cleanup_deadline() {
        let requests = Cell::new(0);
        let (result, elapsed) = run_activation(
            || Ok(true),
            || {
                requests.set(requests.get() + 1);
                Ok(())
            },
            || Ok(false),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(elapsed, Duration::from_secs(26));
        assert_eq!(requests.get(), 1);
    }

    #[test]
    fn activation_confirmation_never_hides_a_refusal_or_expired_identity() {
        let start = sys::watchdog();
        for fail_request in [false, true] {
            let error = confirm_seat_activation(
                start + Duration::from_secs(26),
                || Ok(true),
                || {
                    if fail_request {
                        Err(io::ErrorKind::PermissionDenied.into())
                    } else {
                        Ok(())
                    }
                },
                || Err(io::ErrorKind::NotFound.into()),
                || start,
                |_| panic!("a real refusal cannot be waited out"),
            )
            .unwrap_err();
            assert_eq!(
                error.kind(),
                if fail_request {
                    io::ErrorKind::PermissionDenied
                } else {
                    io::ErrorKind::NotFound
                }
            );
        }
    }

    #[test]
    fn return_activation_waits_for_departing_vt_teardown_before_its_one_request() {
        let start = sys::watchdog();
        let now = Cell::new(start);
        let retired = Cell::new(false);
        let observations = Cell::new(0);
        let requests = Cell::new(0);
        confirm_seat_activation(
            start + Duration::from_secs(26),
            || {
                let count = observations.get() + 1;
                observations.set(count);
                retired.set(count == 3);
                Ok(retired.get())
            },
            || {
                assert!(retired.get(), "VT teardown would clear a pending switch");
                requests.set(requests.get() + 1);
                Ok(())
            },
            || {
                assert_eq!(requests.get(), 1);
                Ok(true)
            },
            || now.get(),
            |until| {
                assert_eq!(requests.get(), 0);
                now.set(until);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(requests.get(), 1);
        assert_eq!(observations.get(), 3);
        assert_eq!(now.get() - start, Duration::from_millis(200));
    }

    #[test]
    fn unresolved_departing_login_cannot_activate_or_extend_the_cleanup_budget() {
        for timed_out in [false, true] {
            let (result, elapsed) = run_activation(
                || {
                    if timed_out {
                        Err(io::ErrorKind::TimedOut.into())
                    } else {
                        Ok(false)
                    }
                },
                || panic!("the departing VT controller is still retained"),
                || panic!("no activation was requested"),
            );
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
            assert_eq!(elapsed, Duration::from_secs(26));
        }
        let start = sys::watchdog();
        let error = confirm_seat_activation(
            start + Duration::from_secs(26),
            || Err(io::ErrorKind::PermissionDenied.into()),
            || panic!("a retirement refusal cannot grant activation"),
            || panic!("no activation was requested"),
            || start,
            |_| panic!("a real refusal cannot be waited out"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn login_record_has_explicit_descriptor_mode_under_each_umask() {
        const NAME: &str = "SEEDDESK_TEST_LOGIN_RECORD_UMASK";
        if let Ok(mode) = std::env::var(NAME) {
            unsafe {
                libc::umask(u32::from_str_radix(&mode, 8).unwrap());
            }
        } else {
            for mode in ["002", "022", "077"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "login::tests::login_record_has_explicit_descriptor_mode_under_each_umask",
                        "--nocapture",
                    ])
                    .env(NAME, mode)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "umask {mode}: {output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stdout).contains("login record mode verified")
                );
            }
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.path().join("login-session");
        let owner = sys::euid();
        let group = unsafe { libc::getegid() };
        publish_record(
            &facts(),
            &path,
            "0123456789abcdef0123456789abcdef",
            owner,
            group,
        )
        .unwrap();
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(sys::O_NOFOLLOW)
            .open(&path)
            .unwrap();
        let metadata = file.metadata().unwrap();
        assert_eq!(metadata.uid(), owner);
        assert_eq!(metadata.gid(), group);
        assert_eq!(metadata.mode() & 0o7777, 0o644);
        assert_eq!(metadata.nlink(), 1);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{}\n", facts().path().display())
        );
        println!("login record mode verified");
    }
    pub(crate) fn facts() -> Facts {
        Facts {
            id: "7".into(),
            uid: 1000,
            seat: "seat0".into(),
            vt: 9,
            leader: 42,
            scope: "session-7.scope".into(),
            remote: false,
            class: "user".into(),
            state: "active".into(),
            kind: "wayland".into(),
            desktop: "SeedDesk".into(),
            service: "lightdm-autologin".into(),
            tty: "tty9".into(),
        }
    }
    #[test]
    fn a_display_manager_request_carries_at_most_its_numbered_seat() {
        let request = |seat: Option<&[u8]>, fds| {
            let mut body = wire::Writer::request(wire::OPENED_LOGIN);
            if let Some(seat) = seat {
                body.bytes(seat);
            }
            display_manager_request(&wire::Packet { body: body.0, fds })
        };
        assert_eq!(request(None, vec![]).unwrap(), (1, None));
        assert_eq!(
            request(Some(b"/org/freedesktop/DisplayManager/Seat0"), vec![]).unwrap(),
            (1, Some("/org/freedesktop/DisplayManager/Seat0".to_owned()))
        );
        for refused in [
            b"/tmp/seat".as_slice(),
            b"",
            b"/org/freedesktop/DisplayManager/Seat0\n",
        ] {
            assert!(request(Some(refused), vec![]).is_err());
        }
        assert!(request(None, vec![sys::own_pidfd().unwrap()]).is_err());
        let mut trailing = wire::Writer::request(wire::OPENED_LOGIN);
        trailing.bytes(b"/org/freedesktop/DisplayManager/Seat0");
        trailing.byte(0);
        assert!(display_manager_request(&wire::Packet {
            body: trailing.0,
            fds: vec![]
        })
        .is_err());
        // A retired opcode (22, once CAPABILITIES) is refused like any other.
        assert!(display_manager_request(&wire::Packet {
            body: wire::Writer::request(22).0,
            fds: vec![]
        })
        .is_err());
    }

    #[test]
    fn the_request_operation_alone_chooses_the_login_contract() {
        let mut v2 = wire::Writer::request(wire::OPENED_LOGIN_V2);
        v2.bytes(b"/org/freedesktop/DisplayManager/Seat0");
        assert_eq!(
            display_manager_request(&wire::Packet {
                body: v2.0,
                fds: vec![]
            })
            .unwrap(),
            (2, Some("/org/freedesktop/DisplayManager/Seat0".to_owned()))
        );
        assert_eq!(
            display_manager_request(&wire::Packet {
                body: wire::Writer::request(wire::OPENED_LOGIN_V2).0,
                fds: vec![]
            })
            .unwrap(),
            (2, None)
        );
        assert!(display_manager_request(&wire::Packet {
            body: wire::Writer::request(wire::OPENED_LOGIN_V2).0,
            fds: vec![sys::own_pidfd().unwrap()]
        })
        .is_err());
    }

    #[test]
    fn fixed_logout_retires_only_its_exact_recorded_scope() {
        let facts = facts();
        assert!(record_matches(
            format!("{}\n", facts.path().display()).as_bytes(),
            &facts
        ));
        for foreign in [
            b"/sys/fs/cgroup/user.slice/user-1000.slice/session-8.scope\n".as_slice(),
            b"",
            b"/tmp/session-7.scope\n",
        ] {
            assert!(!record_matches(foreign, &facts));
        }
    }

    #[test]
    fn logind_scope_must_match_the_kernel_absolute_cgroup_path() {
        let path = Path::new("user.slice/user-1000.slice/session-7.scope");
        assert!(kernel_group_matches(
            "0::/user.slice/user-1000.slice/session-7.scope\n",
            path
        ));
        for document in [
            "0::user.slice/user-1000.slice/session-7.scope\n",
            "0::/user.slice/user-1001.slice/session-7.scope\n",
            "0::/user.slice/user-1000.slice/session-8.scope\n",
            "1::/user.slice/user-1000.slice/session-7.scope\n",
        ] {
            assert!(!kernel_group_matches(document, path));
        }
    }
    #[test]
    fn fixed_opener_waits_for_scope_start_without_admitting_opening_or_foreign_logins() {
        let mut login = facts();
        login.state = "opening".into();
        assert!(!opened_login_ready(&login, 1000, 42).unwrap());
        assert!(login.validate(1000).is_err());
        assert!(opened_login_ready(&login, 1001, 42).is_err());
        assert!(opened_login_ready(&login, 1000, 43).is_err());
        for state in ["active", "online"] {
            login.state = state.into();
            assert!(opened_login_ready(&login, 1000, 42).unwrap());
        }
        for state in ["closing", "", "unknown"] {
            login.state = state.into();
            assert!(opened_login_ready(&login, 1000, 42).is_err());
        }
        login.state = "opening".into();
        login.remote = true;
        assert!(opened_login_ready(&login, 1000, 42).is_err());
        login.remote = false;
        login.scope = "session-8.scope".into();
        assert!(opened_login_ready(&login, 1000, 42).is_err());
    }
    #[test]
    fn logind_facts_select_only_the_fixed_local_login() {
        assert!(facts().validate(1000).is_ok());
        for field in 0..10 {
            let mut f = facts();
            match field {
                0 => f.uid = 1001,
                1 => f.seat = "seat1".into(),
                2 => f.vt = 0,
                3 => f.leader = 1,
                4 => f.remote = true,
                5 => f.class = "greeter".into(),
                6 => f.state = "closing".into(),
                7 => f.scope = "session-8.scope".into(),
                8 => f.id = "../7".into(),
                _ => f.scope = "../../system.slice".into(),
            }
            assert!(f.validate(1000).is_err(), "{field}");
        }
        assert_eq!(
            facts().path(),
            Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/session-7.scope")
        );
    }
}
