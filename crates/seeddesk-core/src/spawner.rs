//! Launching as the account inside the session root prepared: every
//! application, helper, X server and the broker itself start here, born into
//! their control groups, and the installed root component's records tell
//! what it runs. The only request to root left is a display-manager login's
//! one-shot preparation.
mod command;
#[allow(dead_code)]
mod runtime;
#[allow(dead_code)]
mod sys;
#[allow(dead_code)]
pub mod wire;
pub use command::{
    ChildCommand, ChildValue, Prepared, Program, Slot, SlotRange, Step, SPAWNER_PRIVATE_FLOOR,
};
pub fn verify_x11_socket_directory(path: &Path) -> io::Result<()> {
    runtime::verify_x11(path)
}

use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, ExitStatus, Stdio},
    sync::OnceLock,
    time::Duration,
};
pub const MARKER: &str = crate::locations::SPAWNER_MARKER_PATH;
/// Package capability marker; its presence alone never proves running support.
pub const DISPLAY_MANAGER_ADOPTION_MARKER: &str =
    crate::locations::SPAWNER_DISPLAY_MANAGER_ADOPTION_PATH;
static SESSION_ROUTE: OnceLock<bool> = OnceLock::new();

/// Contract 1 uses preparer op 23; contract 2 uses op 31 with login-leader cgroup memory
/// protection.
pub const SPOKEN_LOGIN_CONTRACTS: &[u32] = &[1, 2];
/// The login contract that protects the broker's group from memory reclaim.
pub const PROTECTED_LOGIN_CONTRACT: u32 = 2;
pub const LOGIN_CONTRACT_ENV: &str = "SEEDDESK_LOGIN_CONTRACT";

#[must_use]
pub fn parse_login_contracts(text: &str) -> Option<Vec<u32>> {
    let versions = text
        .strip_suffix('\n')?
        .split('\n')
        .map(|line| line.parse::<u32>().ok().filter(|version| *version > 0))
        .collect::<Option<Vec<_>>>()?;
    (!versions.is_empty() && versions.len() <= 16).then_some(versions)
}

#[must_use]
pub fn speaks_login_contract(versions: &[u32]) -> bool {
    versions
        .iter()
        .any(|version| SPOKEN_LOGIN_CONTRACTS.contains(version))
}

pub fn served_login_contracts() -> io::Result<Vec<u32>> {
    parse_login_contracts(&root_record(Path::new(DISPLAY_MANAGER_ADOPTION_MARKER))?).ok_or_else(
        || wire::invalid("the display-manager capability marker lists no login contract"),
    )
}

/// The version root prepared this login with, as it named it to the
/// supervisor; a login that names none was prepared with version 1.
pub fn prepared_login_contract(value: Option<&std::ffi::OsStr>) -> io::Result<u32> {
    match value {
        None => Ok(1),
        Some(value) => value
            .to_str()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|version| *version > 0)
            .ok_or_else(|| wire::invalid("root named an invalid login contract")),
    }
}

fn session_route(route: &OnceLock<bool>, marker_present: impl FnOnce() -> bool) -> bool {
    *route.get_or_init(marker_present)
}

/// Latched once per broker session so mid-session package changes cannot split command, spawn, and
/// cleanup routes.
pub fn installed() -> bool {
    session_route(&SESSION_ROUTE, || Path::new(MARKER).exists())
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    /// The installed package serves no login contract this build speaks, so
    /// the next login could start only from another build.
    NextLoginIncompatible,
    Crashed,
    Unavailable,
}
fn root_record(path: &Path) -> io::Result<String> {
    use std::io::Read;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC)
        .open(path)?;
    let m = file.metadata()?;
    if m.uid() != 0 || m.mode() & 0o022 != 0 || !m.is_file() || m.len() > 1024 {
        return Err(wire::invalid("invalid component status record"));
    }
    let mut body = String::new();
    file.take(1025).read_to_string(&mut body)?;
    if body.len() > 1024 {
        return Err(wire::invalid("oversized component status record"));
    }
    Ok(body)
}
/// Informational failure alongside any upgrade or launch-service notice.
pub fn background_start_notice() -> Option<String> {
    root_record(Path::new(crate::locations::BACKGROUND_START_NOTICE_PATH)).ok()
}

/// Pin process before checking recorded birth ticks to prevent PID-reuse races.
pub fn health_process() -> io::Result<Option<seeddesk_wait::Process>> {
    let record = match root_record(Path::new(crate::locations::SPAWNER_RUNNING_PATH)) {
        Ok(record) => record,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let lines = record.lines().collect::<Vec<_>>();
    if lines.len() != 5 || lines[0] != "1" {
        return Ok(None);
    }
    let (Ok(pid), Ok(expected)) = (lines[2].parse::<u32>(), lines[3].parse::<u64>()) else {
        return Ok(None);
    };
    let Some(process) = seeddesk_wait::Process::pin(pid)? else {
        return Ok(None);
    };
    let same_birth = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(") ")
                .and_then(|(_, tail)| tail.split_whitespace().nth(19))
                .and_then(|ticks| ticks.parse::<u64>().ok())
        })
        == Some(expected);
    Ok((same_birth && !process.ended()?).then_some(process))
}

pub fn health() -> Option<Health> {
    // Notices reflect current package state; they never select a launch route.
    if !Path::new(MARKER).exists() {
        return None;
    }
    let Ok(marker) = root_record(Path::new(MARKER)) else {
        return Some(Health::Unavailable);
    };
    let fields: Vec<_> = marker.lines().collect();
    if fields.len() != 2
        || fields[0] != "1"
        || fields[1].len() != 64
        || !fields[1].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Some(Health::Unavailable);
    }
    let Some(record) = root_record(Path::new(crate::locations::SPAWNER_RUNNING_PATH)).ok() else {
        return Some(Health::Unavailable);
    };
    let lines: Vec<_> = record.lines().collect();
    if lines.len() != 5 || lines[0] != "1" {
        return Some(Health::Unavailable);
    }
    let alive = lines[2]
        .parse::<u32>()
        .ok()
        .zip(lines[3].parse::<u64>().ok())
        .is_some_and(|(pid, expected)| {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    stat.rsplit_once(") ")
                        .and_then(|(_, tail)| tail.split_whitespace().nth(19))
                        .and_then(|s| s.parse::<u64>().ok())
                })
                .is_some_and(|ticks| ticks == expected)
        });
    // A record naming another installed version is no concern: the running
    // login takes an update in place, and what only a new login prepares
    // arrives with the next one.
    if !alive {
        return Some(Health::Crashed);
    }
    match served_login_contracts() {
        Ok(served) if !speaks_login_contract(&served) => Some(Health::NextLoginIncompatible),
        _ => None,
    }
}

/// Run `work`, which may start programs. Every start happens in this process
/// now, so nothing waits on another component that `cancel` could interrupt.
pub fn with_cancellation<T>(
    _cancel: std::sync::Arc<seeddesk_wait::Flag>,
    work: impl FnOnce() -> T,
) -> T {
    work()
}

fn path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsString::from_vec(bytes.to_vec()))
}
fn one_fd(packet: wire::Packet) -> io::Result<(Vec<u8>, OwnedFd)> {
    if packet.fds.len() != 1 {
        return Err(wire::invalid("spawner returned wrong descriptor count"));
    }
    Ok((packet.body, packet.fds.into_iter().next().unwrap()))
}
/// The broker's launches in its session view, once the installed component
/// prepared the session ([`prepare_session`]). Every launch is prepared and
/// started here as the account; the component holds none of them.
static SESSION_LAUNCHES: OnceLock<crate::launches::Launches> = OnceLock::new();
fn session_launches() -> io::Result<&'static crate::launches::Launches> {
    SESSION_LAUNCHES
        .get()
        .ok_or_else(|| wire::invalid("the desktop session was not prepared for launches"))
}
/// A handle of the machine `/tmp`, which the session view hides, once the
/// session was prepared; none where the component handed none over.
pub fn machine_temporary() -> io::Result<Option<OwnedFd>> {
    SESSION_LAUNCHES
        .get()
        .and_then(|launches| launches.places().machine.as_ref())
        .map(|machine| machine.temporary.try_clone())
        .transpose()
}
static ADOPTED_SCOPE: OnceLock<PathBuf> = OnceLock::new();

/// Ask the installed one-shot preparer to open this display-manager login (contract 2 if `served`
/// supports it, else 1) and return its checkout and supervisor pidfd.
/// Only `seat` travels with the request; root learns the login from the kernel peer and logind.
pub fn adopt_display_manager_login(
    seat: Option<&str>,
    served: &[u32],
) -> io::Result<(PathBuf, OwnedFd)> {
    let mut stream = UnixStream::connect(crate::locations::DISPLAY_MANAGER_PREPARER_SOCKET_PATH)?;
    if wire::peer(&stream)?.uid != 0 {
        return Err(wire::invalid(
            "the display-manager preparer is not the installed root component",
        ));
    }
    preparer_stream(&stream)?;
    let mut request = wire::Writer::request(display_manager_operation(served));
    if let Some(seat) = seat {
        request.bytes(seat.as_bytes());
    }
    wire::send(&mut stream, &request.0, &[])?;
    let packet = wire::receive(&mut stream)?;
    let mut reader = wire::Reader(&packet.body);
    if reader.byte()? != 0 {
        return Err(io::Error::other(
            String::from_utf8_lossy(reader.bytes()?).into_owned(),
        ));
    }
    display_manager_adoption(wire::Packet {
        body: reader.0.to_vec(),
        fds: packet.fds,
    })
}
fn display_manager_operation(served: &[u32]) -> u8 {
    if served.contains(&PROTECTED_LOGIN_CONTRACT) {
        wire::OPENED_LOGIN_V2
    } else {
        wire::OPENED_LOGIN
    }
}
/// Must have no read timeout: busy machines can delay the preparer, and timing out would abort
/// login.
fn preparer_stream(stream: &UnixStream) -> io::Result<()> {
    stream.set_read_timeout(None)?;
    // login bound: the request is a few bytes to a preparer that reads it at
    // once; it never waits for buffer room.
    stream.set_write_timeout(Some(Duration::from_secs(1)))
}
fn display_manager_adoption(packet: wire::Packet) -> io::Result<(PathBuf, OwnedFd)> {
    let (body, holder) = one_fd(packet)?;
    let mut reader = wire::Reader(&body);
    let checkout = reader.bytes()?;
    if checkout.len() > 4096
        || !checkout.starts_with(b"/")
        || checkout
            .iter()
            .any(|byte| matches!(byte, 0 | b'\n' | b'\r'))
    {
        return Err(wire::invalid("invalid fixed checkout record"));
    }
    let checkout = path(checkout);
    reader.finish()?;
    if std::fs::read_link(format!("/proc/self/fd/{}", holder.as_raw_fd()))?
        != Path::new("anon_inode:[pidfd]")
    {
        return Err(wire::invalid("the preparer supplied no supervisor pidfd"));
    }
    Ok((checkout, holder))
}

/// Verify the login root prepared for this broker: only the fixed console
/// opener and display-manager preparer publish the root-owned login record,
/// after their logind proof.
pub fn prepare_adopted_login(expected: &Path) -> io::Result<()> {
    require_login_scope(
        expected,
        &crate::session_supervisor::recorded_login_scope()?,
    )?;
    if ADOPTED_SCOPE.set(expected.to_owned()).is_err()
        && ADOPTED_SCOPE.get().is_some_and(|scope| scope != expected)
    {
        return Err(wire::invalid("broker already adopted a different login"));
    }
    Ok(())
}
fn require_login_scope(expected: &Path, actual: &Path) -> io::Result<()> {
    if expected != actual {
        return Err(wire::invalid("root prepared a different login; log out and in after repairing host setup with sudo make run-fast"));
    }
    Ok(())
}
/// Return an `O_PATH` handle to a login program's socket (e.g. SSH agent) at `source`.
/// Because the session's private `/tmp` hides the machine `/tmp`, paths under machine `/tmp` are
/// opened through `machine_temporary`.
pub fn open_user_socket(source: &Path, machine_temporary: Option<&OwnedFd>) -> io::Result<OwnedFd> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(sys::O_PATH | sys::O_CLOEXEC | sys::O_NOFOLLOW);
    match (source.strip_prefix("/tmp"), machine_temporary) {
        (Ok(relative), Some(machine)) if !relative.as_os_str().is_empty() => Ok(options
            .open(Path::new(&format!("/proc/self/fd/{}", machine.as_raw_fd())).join(relative))?
            .into()),
        _ => Ok(options.open(source)?.into()),
    }
}
/// Take the session this broker was born into: the private `/tmp` and the
/// machine directories root handed its supervisor, and the supervisor this
/// broker. Every launch is prepared from them here, as the account.
pub fn prepare_session() -> io::Result<(PathBuf, OwnedFd)> {
    if unsafe { sys::geteuid() } == 0 {
        return Err(wire::invalid("the desktop broker must run as the account"));
    }
    let descriptors = crate::session_supervisor::session_descriptors()?;
    let scope = ADOPTED_SCOPE
        .get()
        .ok_or_else(|| wire::invalid("account broker has no adopted scope"))?;
    verify_account_placement(scope, &fs_scope()?)?;
    let _ = SESSION_LAUNCHES.set(crate::launches::Launches::new(crate::launches::Places {
        root: PathBuf::from(crate::launches::ROOT),
        x11: PathBuf::from(crate::launches::X11_DIRECTORY),
        machine: Some(crate::launches::MachineDirectories {
            temporary: descriptors.machine_temporary.try_clone()?,
            x11: descriptors.machine_x11.try_clone()?,
        }),
    }));
    let temporary = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        descriptors.temporary.as_raw_fd()
    ))?;
    Ok((temporary, descriptors.temporary.try_clone()?))
}
fn fs_scope() -> io::Result<PathBuf> {
    let document = std::fs::read_to_string("/proc/self/cgroup")?;
    let group = document
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or_else(|| wire::invalid("account broker has no unified scope"))?;
    Ok(Path::new("/sys/fs/cgroup").join(group.trim_start_matches('/')))
}
fn verify_account_placement(scope: &Path, current: &Path) -> io::Result<()> {
    if !current.starts_with(scope) {
        return Err(wire::invalid(
            "account broker is outside the login scope root prepared",
        ));
    }
    Ok(())
}
#[cfg(test)]
#[test]
fn the_broker_must_stand_in_the_login_scope_root_prepared() {
    let scope = Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/session-8.scope");
    assert!(verify_account_placement(scope, scope).is_ok());
    assert!(verify_account_placement(scope, &scope.join("seeddesk/seeddesk-generation")).is_ok());
    assert!(verify_account_placement(scope, Path::new("/sys/fs/cgroup/system.slice")).is_err());
}
pub fn prepare_launch() -> io::Result<PathBuf> {
    prepare_launch_with_endpoints(&[])
}
pub fn prepare_launch_with_endpoints(runtime_endpoints: &[String]) -> io::Result<PathBuf> {
    session_launches()?
        .prepare(runtime_endpoints)
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("prepare the private application runtime: {error}"),
            )
        })
}
/// Every launch stands in the session view the broker stands in.
pub fn namespace(_runtime: &Path) -> io::Result<OwnedFd> {
    Ok(File::open("/proc/thread-self/ns/mnt")?.into())
}
pub fn release_launch(runtime: &Path) {
    if let Ok(launches) = session_launches() {
        launches.release(runtime);
    }
}
pub fn bind(runtime: &Path, destination: &Path) -> io::Result<UnixListener> {
    let launches = session_launches()?;
    launches.set_destination(runtime, destination)?;
    launches.bind_wayland(runtime, LAUNCH_WAYLAND_SOCKET)
}
/// Reserve the launch's X display and bind its server's sockets: the one in
/// the session view first, then the machine alias.
pub fn bind_x11(runtime: &Path, destination: &Path) -> io::Result<(u32, Vec<UnixListener>)> {
    let launches = session_launches()?;
    launches.set_destination(runtime, destination)?;
    launches.bind_x11(runtime)
}
const LAUNCH_WAYLAND_SOCKET: &str = "wayland-0";
/// The login's account-delegated control group, parent of the broker's,
/// the scheduler's and the applications' groups. It must never be passed to
/// [`spawn_tree`] or targeted by [`LaunchChild::stop_tree`].
pub const DELEGATED_GROUP: &str = "seeddesk";
/// Cgroup v2 container under seeddesk, which delegates memory control and cannot hold processes
/// directly.
pub const APPLICATION_CONTROL_GROUP: &str = "seeddesk-applications";
pub const LAUNCH_GROUP_PREFIX: &str = "launch-";

/// Validated exclusive per-launch cgroup
/// (`.../seeddesk-applications/launch-<serial>/cgroup.procs`), distinct from `DELEGATED_GROUP` and
/// ancestor containers.
/// Only a proven `DedicatedLaunchGroup` authorizes `spawn_tree` and `LaunchChild::stop_tree`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DedicatedLaunchGroup {
    procs: PathBuf,
}

impl DedicatedLaunchGroup {
    pub fn from_procs(procs: PathBuf) -> io::Result<Self> {
        Self::from_procs_in_scope(procs, ADOPTED_SCOPE.get().map(PathBuf::as_path))
    }

    fn from_procs_in_scope(procs: PathBuf, adopted_scope: Option<&Path>) -> io::Result<Self> {
        if !is_canonical_absolute_path(&procs)
            || procs.file_name() != Some(OsStr::new("cgroup.procs"))
        {
            return Err(wire::invalid(
                "tree custody destination must name an exact cgroup.procs file",
            ));
        }
        let group = procs.parent().ok_or_else(|| {
            wire::invalid("tree custody destination has no control group directory")
        })?;
        validate_dedicated_launch_group_in_scope(group, adopted_scope)?;
        Ok(Self { procs })
    }

    #[must_use]
    pub fn procs(&self) -> &Path {
        &self.procs
    }

    /// The dedicated launch group's directory (the `cgroup.kill` target).
    #[must_use]
    pub fn group(&self) -> &Path {
        self.procs
            .parent()
            .expect("DedicatedLaunchGroup always holds a validated cgroup.procs path")
    }
}

fn is_canonical_absolute_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_bytes();
    if !bytes.starts_with(b"/") || bytes.len() == 1 {
        return false;
    }
    bytes[1..]
        .split(|&byte| byte == b'/')
        .all(|segment| !segment.is_empty() && segment != b"." && segment != b"..")
}

fn validate_dedicated_launch_group_in_scope(
    group: &Path,
    adopted_scope: Option<&Path>,
) -> io::Result<()> {
    if !is_canonical_absolute_path(group) {
        return Err(wire::invalid(
            "tree custody requires an absolute canonical dedicated launch group",
        ));
    }
    let Some(name) = group.file_name().and_then(OsStr::to_str) else {
        return Err(wire::invalid(
            "tree custody control group has no valid directory name",
        ));
    };
    if name == DELEGATED_GROUP || name == APPLICATION_CONTROL_GROUP {
        return Err(wire::invalid(
            "tree custody cannot target the shared delegated or application container group",
        ));
    }
    let Some(serial) = name.strip_prefix(LAUNCH_GROUP_PREFIX) else {
        return Err(wire::invalid(
            "tree custody requires a dedicated launch-<serial> control group",
        ));
    };
    if serial.is_empty()
        || serial.len() > 20
        || serial.starts_with('0')
        || !serial.bytes().all(|byte| byte.is_ascii_digit())
        || serial
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .is_none()
    {
        return Err(wire::invalid(
            "tree custody requires a positive canonical launch serial",
        ));
    }
    let Some(parent) = group.parent() else {
        return Err(wire::invalid("tree custody control group has no parent"));
    };
    if parent.file_name() != Some(OsStr::new(APPLICATION_CONTROL_GROUP)) {
        return Err(wire::invalid(
            "tree custody control group must sit directly under seeddesk-applications",
        ));
    }
    let Some(grandparent) = parent.parent() else {
        return Err(wire::invalid(
            "tree custody control group has no session ancestor",
        ));
    };
    if grandparent == Path::new("/") {
        return Err(wire::invalid(
            "tree custody control group cannot sit directly under the filesystem root",
        ));
    }
    if let Some(scope) = adopted_scope {
        let delegated_parent = scope.join(DELEGATED_GROUP).join(APPLICATION_CONTROL_GROUP);
        let direct_parent = scope.join(APPLICATION_CONTROL_GROUP);
        if parent != delegated_parent && parent != direct_parent {
            return Err(wire::invalid(
                "tree custody control group is outside the adopted login's launch groups",
            ));
        }
    }
    Ok(())
}

fn verify_dedicated_group_directories(group: &Path) -> io::Result<()> {
    let group_meta = std::fs::symlink_metadata(group)?;
    if !group_meta.file_type().is_dir() {
        return Err(wire::invalid(
            "tree custody control group is not a real directory",
        ));
    }
    let parent = group
        .parent()
        .ok_or_else(|| wire::invalid("tree custody control group has no parent"))?;
    let parent_meta = std::fs::symlink_metadata(parent)?;
    if !parent_meta.file_type().is_dir() {
        return Err(wire::invalid(
            "tree custody application container is not a real directory",
        ));
    }
    Ok(())
}

fn stop_tree_group(
    group: &DedicatedLaunchGroup,
    adopted_scope: Option<&Path>,
    bound: &impl seeddesk_wait::Bound,
) -> io::Result<()> {
    let dir = group.group();
    validate_dedicated_launch_group_in_scope(dir, adopted_scope)?;
    verify_dedicated_group_directories(dir)?;
    let kill = dir.join("cgroup.kill");
    match std::fs::symlink_metadata(&kill) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(wire::invalid(
                "tree custody cgroup.kill must not be a symlink",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if !crate::launches::kill_group(dir, bound)? {
        return Err(wire::invalid("the program's control group did not end"));
    }
    Ok(())
}

#[derive(Clone)]
pub enum Stream {
    Inherit,
    Null,
    Piped,
    /// A descriptor the caller keeps reading or writing, such as the pipe a
    /// launch's own output is kept in. The child is given its own copy.
    Descriptor(std::sync::Arc<OwnedFd>),
}
impl Stream {
    pub fn stdio(&self) -> io::Result<Stdio> {
        Ok(match self {
            Self::Inherit => Stdio::inherit(),
            Self::Null => Stdio::null(),
            Self::Piped => Stdio::piped(),
            Self::Descriptor(descriptor) => Stdio::from(descriptor.try_clone()?),
        })
    }
}
pub struct Streams {
    pub input: Stream,
    pub output: Stream,
    pub error: Stream,
}
/// Start a program of a launch, as the account, born into the launch's
/// control group: the child joins `destination` before exec, so none of the
/// program's own code runs anywhere else.
pub fn spawn(
    launch: &ChildCommand<'_>,
    runtime: &Path,
    destination: &Path,
    streams: Streams,
) -> io::Result<LaunchChild> {
    session_launches()?.set_destination(runtime, destination)?;
    spawn_local(launch, destination, streams, None)
}
/// Start a program whose every descendant the broker must be able to end:
/// `destination` must be a proven exclusive per-launch control group
/// (`…/seeddesk-applications/launch-<serial>`), ended at once by `stop_tree`.
pub fn spawn_tree(
    launch: &ChildCommand<'_>,
    runtime: &Path,
    destination: &DedicatedLaunchGroup,
    streams: Streams,
) -> io::Result<LaunchChild> {
    validate_dedicated_launch_group_in_scope(
        destination.group(),
        ADOPTED_SCOPE.get().map(PathBuf::as_path),
    )?;
    verify_dedicated_group_directories(destination.group())?;
    session_launches()?.set_destination(runtime, destination.procs())?;
    spawn_local(launch, destination.procs(), streams, Some(destination))
}
/// A helper the broker starts for a launch, such as its X server's window
/// manager naming helper, joins that launch's control group.
pub fn spawn_for_launch(
    launch: &ChildCommand<'_>,
    runtime: &Path,
    streams: Streams,
) -> io::Result<LaunchChild> {
    let destination = session_launches()?.destination(runtime)?;
    spawn_local(launch, &destination, streams, None)
}
/// The session supervisor's broker: born as the account directly into the
/// login's broker group, whose `cgroup.procs` is `destination`, with the
/// session descriptors at their slots.
pub fn spawn_broker(
    launch: &ChildCommand<'_>,
    destination: &Path,
    streams: Streams,
) -> io::Result<LaunchChild> {
    spawn_local(launch, destination, streams, None)
}
fn spawn_local(
    launch: &ChildCommand<'_>,
    destination: &Path,
    streams: Streams,
    tree_custody: Option<&DedicatedLaunchGroup>,
) -> io::Result<LaunchChild> {
    if let Some(group) = tree_custody {
        if group.procs() != destination {
            return Err(wire::invalid(
                "tree custody destination does not match the spawn control group",
            ));
        }
        validate_dedicated_launch_group_in_scope(
            group.group(),
            ADOPTED_SCOPE.get().map(PathBuf::as_path),
        )?;
        verify_dedicated_group_directories(group.group())?;
    }
    let procs = crate::launches::open_group(destination).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("open the launch group {}: {error}", destination.display()),
        )
    })?;
    let mut prepared = command::Prepared::new(launch, Some((procs.as_fd(), destination)))?;
    prepared
        .command()
        .stdin(streams.input.stdio()?)
        .stdout(streams.output.stdio()?)
        .stderr(streams.error.stdio()?);
    std::os::unix::process::CommandExt::process_group(prepared.command(), 0);
    let child = prepared.spawn()?;
    drop(procs);
    let mut child = LaunchChild::from(child);
    if let Some(group) = tree_custody {
        child.tree = Some(group.clone());
    }
    Ok(child)
}

enum ChildKind {
    Local(Child),
}
pub struct LaunchChild {
    kind: ChildKind,
    tree: Option<DedicatedLaunchGroup>,
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<std::process::ChildStderr>,
}
pub trait ManagedChild {
    fn id(&self) -> u32;
    fn kill(&mut self) -> io::Result<()>;
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
    fn wait(&mut self) -> io::Result<ExitStatus>;
    fn pidfd(&self) -> io::Result<OwnedFd>;
}
impl ManagedChild for Child {
    fn id(&self) -> u32 {
        Child::id(self)
    }
    fn kill(&mut self) -> io::Result<()> {
        Child::kill(self)
    }
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        Child::try_wait(self)
    }
    fn wait(&mut self) -> io::Result<ExitStatus> {
        Child::wait(self)
    }
    fn pidfd(&self) -> io::Result<OwnedFd> {
        seeddesk_wait::Process::of_child(self)?
            .as_fd()
            .try_clone_to_owned()
    }
}
impl ManagedChild for LaunchChild {
    fn id(&self) -> u32 {
        LaunchChild::id(self)
    }
    fn kill(&mut self) -> io::Result<()> {
        LaunchChild::kill(self)
    }
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        LaunchChild::try_wait(self)
    }
    fn wait(&mut self) -> io::Result<ExitStatus> {
        LaunchChild::wait(self)
    }
    fn pidfd(&self) -> io::Result<OwnedFd> {
        let ChildKind::Local(child) = &self.kind;
        ManagedChild::pidfd(child)
    }
}
impl From<Child> for LaunchChild {
    fn from(mut child: Child) -> Self {
        Self {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            kind: ChildKind::Local(child),
            tree: None,
        }
    }
}
impl LaunchChild {
    pub fn id(&self) -> u32 {
        let ChildKind::Local(child) = &self.kind;
        child.id()
    }
    pub fn kill(&mut self) -> io::Result<()> {
        let ChildKind::Local(child) = &mut self.kind;
        child.kill()
    }
    pub fn stop_tree(&mut self) -> io::Result<()> {
        let Some(group) = &self.tree else {
            return Err(wire::invalid("child was not started with tree custody"));
        };
        stop_tree_group(
            group,
            ADOPTED_SCOPE.get().map(PathBuf::as_path),
            &seeddesk_wait::Forever,
        )
    }
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let ChildKind::Local(child) = &mut self.kind;
        child.try_wait()
    }
    pub fn wait_before(
        &mut self,
        bound: &impl seeddesk_wait::Bound,
    ) -> io::Result<Option<ExitStatus>> {
        let ChildKind::Local(child) = &mut self.kind;
        seeddesk_wait::child_exit(child, bound)
    }
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.wait_before(&seeddesk_wait::Forever)?
            .ok_or_else(|| io::Error::other("program wait ended without exit status"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_manager_login_waits_for_its_preparer_however_busy_the_machine_is() {
        // The preparer forks the supervisor, sets up its mount namespace, and execs; on a memory-
        // or disk-starved machine a fixed timeout would abort login at the greeter.
        // Wait unboundedly for the answer or preparer exit so waits track when the machine is
        // actually free.
        let (stream, _preparer) = UnixStream::pair().unwrap();
        preparer_stream(&stream).unwrap();
        assert_eq!(stream.read_timeout().unwrap(), None);
    }

    #[test]
    fn display_manager_adoption_returns_only_the_fixed_checkout_and_live_holder() {
        let packet = |checkout: &[u8], holder| {
            let mut body = wire::Writer::default();
            body.bytes(checkout);
            wire::Packet {
                body: body.0,
                fds: vec![holder],
            }
        };
        let (checkout, _) =
            display_manager_adoption(packet(b"/home/account/checkout", sys::own_pidfd().unwrap()))
                .unwrap();
        assert_eq!(checkout, Path::new("/home/account/checkout"));
        for checkout in [
            b"relative".as_slice(),
            b"",
            b"/home/checkout\n",
            b"/home/checkout\0",
        ] {
            assert!(display_manager_adoption(packet(checkout, sys::own_pidfd().unwrap())).is_err());
        }
        let file: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        assert!(display_manager_adoption(packet(b"/home/checkout", file)).is_err());
        assert!(display_manager_adoption(wire::Packet {
            body: vec![],
            fds: vec![]
        })
        .is_err());
    }

    #[test]
    fn a_login_agent_under_the_machine_tmp_is_opened_through_the_machine_handle() {
        let machine = tempfile::tempdir().unwrap();
        std::fs::create_dir(machine.path().join("ssh-agent-dir")).unwrap();
        let agent = machine.path().join("ssh-agent-dir/agent.7");
        let _listener = std::os::unix::net::UnixListener::bind(&agent).unwrap();
        let handle: OwnedFd = File::open(machine.path()).unwrap().into();
        let opened =
            open_user_socket(Path::new("/tmp/ssh-agent-dir/agent.7"), Some(&handle)).unwrap();
        let expected = std::fs::symlink_metadata(&agent).unwrap();
        let actual = File::from(opened).metadata().unwrap();
        assert_eq!(
            (actual.dev(), actual.ino()),
            (expected.dev(), expected.ino())
        );
        // Without the handle the path is the path; a final symlink is never
        // followed either way.
        let link = machine.path().join("link");
        std::os::unix::fs::symlink(&agent, &link).unwrap();
        let opened = open_user_socket(&link, None).unwrap();
        assert!(File::from(opened)
            .metadata()
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn a_login_contract_list_is_short_exact_and_one_version_a_line() {
        assert_eq!(parse_login_contracts("1\n"), Some(vec![1]));
        assert_eq!(parse_login_contracts("1\n2\n"), Some(vec![1, 2]));
        for refused in ["", "1", "\n", "0\n", "x\n", "1\n\n", " 1\n", "1 \n", "-1\n"] {
            assert_eq!(parse_login_contracts(refused), None, "{refused:?}");
        }
        assert_eq!(parse_login_contracts(&"1\n".repeat(17)), None);
        assert!(speaks_login_contract(&[1]));
        assert!(speaks_login_contract(&[2, 1]));
        assert!(speaks_login_contract(&[2]));
        assert!(!speaks_login_contract(&[3]));
        assert_eq!(display_manager_operation(&[1]), wire::OPENED_LOGIN);
        assert_eq!(display_manager_operation(&[]), wire::OPENED_LOGIN);
        assert_eq!(display_manager_operation(&[1, 2]), wire::OPENED_LOGIN_V2);
        assert_eq!(prepared_login_contract(None).unwrap(), 1);
        assert_eq!(
            prepared_login_contract(Some(std::ffi::OsStr::new("2"))).unwrap(),
            2
        );
        for refused in ["", "0", "v1", "1\n"] {
            assert!(prepared_login_contract(Some(std::ffi::OsStr::new(refused))).is_err());
        }
    }

    #[test]
    fn session_route_never_changes_between_command_construction_and_spawn() {
        for initially_installed in [false, true] {
            let route = OnceLock::new();
            let marker = std::cell::Cell::new(initially_installed);
            let probes = std::cell::Cell::new(0);
            let select = || {
                session_route(&route, || {
                    probes.set(probes.get() + 1);
                    marker.get()
                })
            };
            let command_route = select();
            marker.set(!initially_installed);
            let spawn_route = select();
            let cleanup_route = select();
            assert_eq!(command_route, initially_installed);
            assert_eq!(spawn_route, command_route);
            assert_eq!(cleanup_route, command_route);
            assert_eq!(probes.get(), 1);
            // Health still sees the current marker, independently of routing.
            assert_ne!(marker.get(), command_route);
        }
    }

    #[test]
    fn dedicated_launch_group_refuses_shared_delegated_and_non_exclusive_paths() {
        let scope = Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/session-9.scope");
        let other_scope = Path::new("/sys/fs/cgroup/user.slice/user-1000.slice/session-10.scope");
        for valid in [
            scope.join("seeddesk/seeddesk-applications/launch-1/cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/launch-42/cgroup.procs"),
            scope.join("seeddesk-applications/launch-7/cgroup.procs"),
        ] {
            let parsed = DedicatedLaunchGroup::from_procs_in_scope(valid.clone(), Some(scope))
                .expect("dedicated per-launch group must be admitted");
            assert_eq!(parsed.procs(), valid.as_path());
            assert_eq!(parsed.group(), valid.parent().unwrap());
            assert!(DedicatedLaunchGroup::from_procs_in_scope(valid, None).is_ok());
        }

        for refused in [
            scope.join("seeddesk/cgroup.procs"),
            scope.join("cgroup.procs"),
            scope.join("seeddesk/seeddesk-generation/cgroup.procs"),
            scope.join("seeddesk/supervisor/cgroup.procs"),
            scope.join("seeddesk/seeddesk-scheduler/cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/cgroup.procs"),
            scope.join("seeddesk-applications/cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/launch-0/cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/launch-07/cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/launch-/cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/launch-7a/cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/launch-7/child/cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/launch-7/../cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/launch-7/../../cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/./launch-7/cgroup.procs"),
            scope.join("seeddesk/seeddesk-applications/launch-7"),
            PathBuf::from("seeddesk/seeddesk-applications/launch-7/cgroup.procs"),
            PathBuf::from("/seeddesk-applications/launch-7/cgroup.procs"),
            PathBuf::from(format!(
                "{}/seeddesk/seeddesk-applications/launch-7/cgroup.procs/",
                scope.display()
            )),
        ] {
            assert!(
                DedicatedLaunchGroup::from_procs_in_scope(refused.clone(), Some(scope)).is_err(),
                "expected refusal with adopted scope for {}",
                refused.display()
            );
            assert!(
                DedicatedLaunchGroup::from_procs_in_scope(refused.clone(), None).is_err(),
                "expected refusal without adopted scope for {}",
                refused.display()
            );
        }

        let foreign = other_scope.join("seeddesk/seeddesk-applications/launch-7/cgroup.procs");
        assert!(DedicatedLaunchGroup::from_procs_in_scope(foreign, Some(scope)).is_err());
        let nested_extra = scope.join("seeddesk/other/seeddesk-applications/launch-7/cgroup.procs");
        assert!(DedicatedLaunchGroup::from_procs_in_scope(nested_extra, Some(scope)).is_err());
    }

    #[test]
    fn stop_tree_kills_only_the_dedicated_launch_group_and_refuses_symlinks_and_ordinary_children()
    {
        let directory = tempfile::tempdir().unwrap();
        let scope = directory.path().join("session-1.scope");
        let delegated = scope.join(DELEGATED_GROUP);
        let applications = delegated.join(APPLICATION_CONTROL_GROUP);
        let launch = applications.join("launch-7");
        std::fs::create_dir_all(&launch).unwrap();

        let delegated_procs = delegated.join("cgroup.procs");
        let delegated_kill = delegated.join("cgroup.kill");
        seeddesk_atomic_file::write(&delegated_procs, b"").unwrap();
        seeddesk_atomic_file::write(&delegated_kill, b"").unwrap();

        let launch_procs = launch.join("cgroup.procs");
        let launch_kill = launch.join("cgroup.kill");
        let launch_events = launch.join("cgroup.events");
        seeddesk_atomic_file::write(&launch_procs, b"").unwrap();
        seeddesk_atomic_file::write(&launch_kill, b"").unwrap();
        seeddesk_atomic_file::write(&launch_events, b"populated 0\n").unwrap();

        let dedicated =
            DedicatedLaunchGroup::from_procs_in_scope(launch_procs.clone(), Some(&scope)).unwrap();
        let streams = || Streams {
            input: Stream::Null,
            output: Stream::Null,
            error: Stream::Null,
        };
        let command = || {
            let mut command = ChildCommand::new(Program::path("/bin/sh"));
            command.arg("-c").arg("exit 0");
            command
        };

        let mut tree_child =
            spawn_local(&command(), dedicated.procs(), streams(), Some(&dedicated)).unwrap();
        tree_child.stop_tree().unwrap();
        assert!(tree_child.wait().unwrap().success());
        assert_eq!(std::fs::read(&launch_kill).unwrap(), b"1");
        assert_eq!(
            std::fs::read(&delegated_kill).unwrap(),
            b"",
            "dedicated tree stop must never touch the shared delegated cgroup.kill"
        );

        let mut ordinary_child =
            spawn_local(&command(), &delegated_procs, streams(), None).unwrap();
        assert_eq!(
            ordinary_child.stop_tree().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(ordinary_child.wait().unwrap().success());
        assert_eq!(std::fs::read(&delegated_kill).unwrap(), b"");

        // Defense-in-depth: symlinks redirecting a launch group or its cgroup.kill
        // back to the shared delegated group are refused before spawn or kill.
        let symlink_group = applications.join("launch-8");
        std::os::unix::fs::symlink(&delegated, &symlink_group).unwrap();
        let symlink_dedicated = DedicatedLaunchGroup::from_procs_in_scope(
            symlink_group.join("cgroup.procs"),
            Some(&scope),
        )
        .unwrap();
        assert_eq!(
            spawn_local(
                &command(),
                symlink_dedicated.procs(),
                streams(),
                Some(&symlink_dedicated),
            )
            .err()
            .unwrap()
            .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            stop_tree_group(&symlink_dedicated, Some(&scope), &seeddesk_wait::Now)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(std::fs::read(&delegated_kill).unwrap(), b"");

        let symlink_kill_group = applications.join("launch-9");
        std::fs::create_dir(&symlink_kill_group).unwrap();
        std::os::unix::fs::symlink(&delegated_kill, symlink_kill_group.join("cgroup.kill"))
            .unwrap();
        seeddesk_atomic_file::write(symlink_kill_group.join("cgroup.events"), b"populated 0\n")
            .unwrap();
        let symlink_kill_dedicated = DedicatedLaunchGroup::from_procs_in_scope(
            symlink_kill_group.join("cgroup.procs"),
            Some(&scope),
        )
        .unwrap();
        assert_eq!(
            stop_tree_group(&symlink_kill_dedicated, Some(&scope), &seeddesk_wait::Now)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(std::fs::read(&delegated_kill).unwrap(), b"");

        let other_scope = directory.path().join("session-other.scope");
        assert_eq!(
            stop_tree_group(&dedicated, Some(&other_scope), &seeddesk_wait::Now)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}
