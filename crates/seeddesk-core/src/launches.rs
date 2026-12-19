//! Application launches the broker prepares itself, as the account.
//!
//! The installed component prepares a login once: the session view every
//! program shares, with the session's private `/tmp`, its own X11 directory
//! and an account-owned tmpfs for launch runtime directories ([`ROOT`]), and
//! the account-delegated part of the login's control group. Everything a
//! single launch needs is made here with ordinary account system calls:
//! nothing runs as root for a launch.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::UnixListener,
        },
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

/// Kept short so descendant Unix socket paths fit the 108-byte sun_path limit.
pub const ROOT: &str = "/run/seeddesk/launches";
/// The session's shared cooperation directories, below [`ROOT`]. A launch that
/// declares an endpoint finds it in its own runtime directory as a link here.
pub const COOPERATION: &str = "cooperation";
/// The session view's own X11 directory. Every launch's X server binds its
/// socket here, and the broker's `:0` dispatcher binds `X0`.
pub const X11_DIRECTORY: &str = "/tmp/.X11-unix";
/// The empty X authority file every launch's `XAUTHORITY` names.
pub const XAUTHORITY: &str = "Xauthority";
/// The first display number SeedDesk reserves on the machine. Lower numbers
/// belong to the machine's own X servers and `:0` to the dispatcher.
pub const FIRST_DISPLAY: u32 = 64;
/// A bound on each reservation scan; far more servers than any session runs.
const LAST_DISPLAY: u32 = FIRST_DISPLAY + 4096;
/// The longest runtime directory [`ROOT`] can produce: 16 hex digits.
pub const MAX_RUNTIME_DIRECTORY_BYTES: usize = ROOT.len() + 1 + 16;

/// Where one session keeps launches. Production uses [`Places::session`];
/// tests use temporary directories and no machine directories.
pub struct Places {
    pub root: PathBuf,
    pub x11: PathBuf,
    /// Machine `/tmp` and `/tmp/.X11-unix` hidden by the session view, as handed over by the
    /// installed component. Reserves display numbers machine-wide while free and exposes aliases so
    /// programs outside the session can reach a launch's server.
    pub machine: Option<MachineDirectories>,
}
pub struct MachineDirectories {
    pub temporary: OwnedFd,
    pub x11: OwnedFd,
}

fn through(directory: &OwnedFd, name: &str) -> PathBuf {
    // descriptor-path: in-process the broker binds and locks below its own held machine directories
    PathBuf::from(format!("/proc/self/fd/{}/{name}", directory.as_raw_fd()))
}
fn lock_name(display: u32) -> String {
    format!(".X{display}-lock")
}
fn socket_name(display: u32) -> String {
    format!("X{display}")
}
fn identity(metadata: &fs::Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

/// One reserved display: what to remove, by identity, when it is released.
struct Reservation {
    number: u32,
    lock: bool,
    view: (u64, u64),
    alias: Option<(u64, u64)>,
}

#[derive(Default)]
struct Launch {
    displays: Vec<Reservation>,
    destination: Option<PathBuf>,
}

pub struct Launches {
    places: Places,
    serial: AtomicU64,
    launches: Mutex<BTreeMap<PathBuf, Launch>>,
}

impl Launches {
    pub fn new(places: Places) -> Self {
        Self {
            places,
            serial: AtomicU64::new(0),
            launches: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn places(&self) -> &Places {
        &self.places
    }

    /// A fresh private runtime directory with an empty authority file and a
    /// link for every declared cooperation endpoint.
    pub fn prepare(&self, endpoints: &[String]) -> io::Result<PathBuf> {
        crate::spawner::wire::validate_cooperation_endpoints(endpoints)?;
        let runtime = loop {
            let serial = self.serial.fetch_add(1, Ordering::Relaxed) + 1;
            let runtime = self.places.root.join(format!("{serial:x}"));
            match fs::DirBuilder::new().mode(0o700).create(&runtime) {
                Ok(()) => break runtime,
                // A directory an earlier broker of this session left.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let prepared = (|| -> io::Result<()> {
            fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(runtime.join(XAUTHORITY))?;
            for endpoint in endpoints {
                let source = self.places.root.join(COOPERATION).join(endpoint);
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&source)?;
                let target = runtime.join(endpoint);
                if let Some(parent) = target.parent() {
                    fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(parent)?;
                }
                std::os::unix::fs::symlink(&source, &target)?;
            }
            Ok(())
        })();
        if let Err(error) = prepared {
            let _ = fs::remove_dir_all(&runtime);
            return Err(error);
        }
        self.launches
            .lock()
            .unwrap()
            .insert(runtime.clone(), Launch::default());
        Ok(runtime)
    }

    fn known(&self, runtime: &Path) -> io::Result<()> {
        if self.launches.lock().unwrap().contains_key(runtime) {
            Ok(())
        } else {
            Err(invalid("unknown launch runtime directory"))
        }
    }

    /// Record the control group a launch's programs join.
    pub fn set_destination(&self, runtime: &Path, destination: &Path) -> io::Result<()> {
        self.launches
            .lock()
            .unwrap()
            .get_mut(runtime)
            .ok_or_else(|| invalid("unknown launch runtime directory"))?
            .destination = Some(destination.to_owned());
        Ok(())
    }

    pub fn destination(&self, runtime: &Path) -> io::Result<PathBuf> {
        self.launches
            .lock()
            .unwrap()
            .get(runtime)
            .ok_or_else(|| invalid("unknown launch runtime directory"))?
            .destination
            .clone()
            .ok_or_else(|| invalid("launch has no control group yet"))
    }

    pub fn bind_wayland(&self, runtime: &Path, name: &str) -> io::Result<UnixListener> {
        self.known(runtime)?;
        bind_private(&runtime.join(name))
    }

    /// Reserves a display number and binds the session-view socket plus, when `machine` is held, a
    /// locked machine-wide X11 alias. Because other accounts can exhaust `/tmp`, falling back to
    /// session-view-only keeps `:0` routing working without an external alias.
    pub fn bind_x11(&self, runtime: &Path) -> io::Result<(u32, Vec<UnixListener>)> {
        self.known(runtime)?;
        let taken: Vec<u32> = self
            .launches
            .lock()
            .unwrap()
            .values()
            .flat_map(|launch| launch.displays.iter().map(|display| display.number))
            .collect();
        let scans: &[Option<&MachineDirectories>] = match &self.places.machine {
            Some(machine) => &[Some(machine), None],
            None => &[None],
        };
        for &machine in scans {
            for number in FIRST_DISPLAY..LAST_DISPLAY {
                if taken.contains(&number) {
                    continue;
                }
                let Some((listeners, reservation)) = self.reserve(number, machine)? else {
                    continue;
                };
                match self.launches.lock().unwrap().get_mut(runtime) {
                    Some(launch) => launch.displays.push(reservation),
                    None => {
                        self.retire(&reservation);
                        return Err(invalid("the launch ended while its display was reserved"));
                    }
                }
                if machine.is_none() && self.places.machine.is_some() {
                    tracing::warn!(
                        event = "x_display_machine_alias_unavailable",
                        display = number,
                        "every SeedDesk X display number is taken in the machine's /tmp; \
                         the X server listens only inside the session"
                    );
                }
                return Ok((number, listeners));
            }
        }
        Err(invalid("every SeedDesk X display number is in use"))
    }

    fn reserve(
        &self,
        number: u32,
        machine: Option<&MachineDirectories>,
    ) -> io::Result<Option<(Vec<UnixListener>, Reservation)>> {
        if let Some(machine) = machine {
            if !claim_lock(&through(&machine.temporary, &lock_name(number)))? {
                return Ok(None);
            }
        }
        let view_path = self.places.x11.join(socket_name(number));
        let mut reservation = Reservation {
            number,
            lock: machine.is_some(),
            view: (0, 0),
            alias: None,
        };
        let bound = (|| -> io::Result<Option<Vec<UnixListener>>> {
            if fs::symlink_metadata(&view_path).is_ok() {
                return Ok(None);
            }
            let mut listeners = Vec::new();
            if let Some(machine) = machine {
                let alias = through(&machine.x11, &socket_name(number));
                let listener = match bind_private(&alias) {
                    Ok(listener) => listener,
                    Err(error) if error.kind() == io::ErrorKind::AddrInUse => return Ok(None),
                    Err(error) => return Err(error),
                };
                reservation.alias = Some(identity(&fs::symlink_metadata(&alias)?));
                listeners.push(listener);
            }
            let view = bind_private(&view_path)?;
            reservation.view = identity(&fs::symlink_metadata(&view_path)?);
            listeners.insert(0, view);
            Ok(Some(listeners))
        })();
        match bound {
            Ok(Some(listeners)) => Ok(Some((listeners, reservation))),
            Ok(None) => {
                self.retire(&reservation);
                Ok(None)
            }
            Err(error) => {
                self.retire(&reservation);
                Err(error)
            }
        }
    }

    /// Remove exactly what one reservation made: entries are compared by
    /// identity, and a lock only while it still names this process.
    fn retire(&self, reservation: &Reservation) {
        let number = reservation.number;
        let view = self.places.x11.join(socket_name(number));
        remove_if(&view, reservation.view);
        if let Some(machine) = &self.places.machine {
            if let Some(alias) = reservation.alias {
                remove_if(&through(&machine.x11, &socket_name(number)), alias);
            }
            let lock = through(&machine.temporary, &lock_name(number));
            if reservation.lock && lock_owner(&lock).ok().flatten() == Some(std::process::id()) {
                let _ = fs::remove_file(lock);
            }
        }
    }

    /// End a launch: its displays are released and its runtime directory,
    /// which only the account's programs wrote, is removed.
    pub fn release(&self, runtime: &Path) {
        let launch = self.launches.lock().unwrap().remove(runtime);
        if let Some(launch) = launch {
            for display in &launch.displays {
                self.retire(display);
            }
            if let Err(error) = fs::remove_dir_all(runtime) {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(event = "application_runtime_cleanup_failed", %error);
                }
            }
        }
    }
}

fn remove_if(path: &Path, expected: (u64, u64)) {
    if fs::symlink_metadata(path).is_ok_and(|metadata| identity(&metadata) == expected) {
        let _ = fs::remove_file(path);
    }
}

/// The process an X display lock names, the way X servers write it.
fn lock_owner(path: &Path) -> io::Result<Option<u32>> {
    let mut text = String::new();
    File::open(path)?.take(32).read_to_string(&mut text)?;
    Ok(text.trim().parse().ok())
}

/// Take a display lock the way an X server does, so no other server on the
/// machine takes the number. A lock this account left behind for a process
/// that no longer exists is reclaimed, as an X server would reclaim it.
fn claim_lock(path: &Path) -> io::Result<bool> {
    for _ in 0..2 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o444)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
        {
            Ok(mut lock) => {
                lock.write_all(format!("{:>10}\n", std::process::id()).as_bytes())?;
                return Ok(true);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let metadata = fs::symlink_metadata(path)?;
                let stale = metadata.is_file()
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && lock_owner(path)
                        .ok()
                        .flatten()
                        .is_some_and(|pid| !Path::new(&format!("/proc/{pid}")).exists());
                if !stale {
                    return Ok(false);
                }
                fs::remove_file(path)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// Open a control group's `cgroup.procs`, which a launched child writes
/// itself into before exec.
pub fn open_group(procs: &Path) -> io::Result<OwnedFd> {
    if procs.file_name() != Some(OsStr::new("cgroup.procs")) {
        return Err(invalid("a launch destination must name cgroup.procs"));
    }
    Ok(OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(procs)?
        .into())
}

/// End every process of a launch's control group at once and wait until the
/// kernel reports it empty. `group` is the group's directory.
pub fn kill_group(group: &Path, bound: &impl seeddesk_wait::Bound) -> io::Result<bool> {
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt cgroup.kill is a kernel control file
    fs::write(group.join("cgroup.kill"), b"1")?;
    wait_empty(group, bound)
}

pub fn wait_empty(group: &Path, bound: &impl seeddesk_wait::Bound) -> io::Result<bool> {
    let events = File::open(group.join("cgroup.events"))?;
    loop {
        let mut text = String::new();
        (&events).take(4096).read_to_string(&mut text)?;
        if text.lines().any(|line| line == "populated 0") {
            return Ok(true);
        }
        // cgroup.events reports changes as POLLPRI; rereading starts over.
        if !seeddesk_wait::ready(&events, seeddesk_wait::Interest::Changed, bound)? {
            return Ok(false);
        }
        std::io::Seek::rewind(&mut &events)?;
    }
}

/// Binds an owner-only Unix socket with its mode set before listening so no connection is accepted
/// under a looser umask, since a launch's X server trusts every connection that reaches it.
pub fn bind_private(path: &Path) -> io::Result<UnixListener> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: a plain all-zero sockaddr_un is valid.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return Err(invalid("a socket path does not fit a Unix socket address"));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as libc::c_char;
    }
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: socket returned a new descriptor this function owns.
    let socket = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let length = std::mem::size_of::<libc::sa_family_t>() + bytes.len() + 1;
    if unsafe {
        libc::bind(
            socket.as_raw_fd(),
            (&raw const address).cast(),
            length as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let listening = (|| {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        if unsafe { libc::listen(socket.as_raw_fd(), libc::SOMAXCONN) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if let Err(error) = listening {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(UnixListener::from(socket))
}

/// A connected pair of `SOCK_SEQPACKET` sockets, both close-on-exec: one
/// message per handed-over X client.
pub fn seqpacket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe {
        (
            std::os::fd::FromRawFd::from_raw_fd(fds[0]),
            std::os::fd::FromRawFd::from_raw_fd(fds[1]),
        )
    })
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Whether a socket path a program binds below a launch runtime directory
/// fits a Unix socket address, given [`MAX_RUNTIME_DIRECTORY_BYTES`].
pub fn fits_socket_address(relative: &str) -> bool {
    MAX_RUNTIME_DIRECTORY_BYTES + 1 + relative.len() <= 107
}

#[cfg(test)]
#[path = "launches_tests.rs"]
mod tests;
