use super::*;

/// Where the privileged controller installed the X server this desktop owns,
/// named by the managed service rather than compiled in, so the one thing that
/// decides which X server runs is the same installation that put it there.
pub(super) const MANAGED_X_SERVER_ENVIRONMENT: &str = "SEEDDESK_XWAYLAND";
/// Minimum version supporting linux-drm-syncobj-v1 (prevents stale frames on NVIDIA without
/// implicit fences).
pub(super) const MANAGED_X_SERVER_VERSION: &str = "24.1.15";
/// Build marker for SeedDesk's Xwayland patches (XFixes cursor-shape preservation via Wayland
/// cursor-shape protocol and -handofffd client socket adoption on :0).
/// Requiring this marker prevents an unmodified upstream binary of the same version from silently
/// reverting cursors to anonymous surfaces or refusing -handofffd.
pub(super) const MANAGED_X_SERVER_BUILD: &str =
    "SeedDesk managed Xwayland cursor shapes 1, client handoff 1";
/// How long the installed server is given to answer with its version. It
/// prints one line and exits, so this is a bound on a machine in trouble
/// rather than a wait anything reaches.
pub(super) const MANAGED_X_SERVER_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Where the kernel's unified control-group hierarchy is mounted. A process
/// belongs to the session whose control group it is in and to no other, so this
/// is where a launch is placed into one.
pub(super) use crate::login_session::CONTROL_GROUP_ROOT;
#[cfg(test)]
pub(super) const SHELL_PATH: &str = "/bin/sh";
/// The shared temporary directory every program on a Linux machine resolves by
/// name, and the path at which each registered launch is instead shown the one
/// this desktop session owns.
#[cfg(test)]
pub(super) const TEMP_DIRECTORY: &str = "/tmp";
/// Where every X server on this machine listens. An X client resolves a
/// `DISPLAY` of `:N` to this directory and nowhere else, which is why the
/// broker's own servers have to be reachable through it.
#[cfg(test)]
pub(super) const X11_SOCKET_DIRECTORY: &str = "/tmp/.X11-unix";
/// Display number shown inside every registered launch's private mount namespace regardless of the
/// host display number: X clients assume :0 and some older game launchers hardcode it.
pub(super) const APPLICATION_X11_DISPLAY: u32 = 0;
/// The directory the broker installs its privilege-dropping X server launcher
/// into, below its own runtime directory, and the name that launcher must have
/// for Smithay's search to find it first.
pub(super) const XWAYLAND_LAUNCHER_DIRECTORY: &str = "xwayland";
#[cfg(test)]
pub(super) const XWAYLAND_LAUNCHER_NAME: &str = "Xwayland";
/// Max integer scale for an app's X server (finest display render scale, rounded up): every X
/// window draws at this scale per logical pixel, so exceeding the displays' bound only makes
/// clients render buffers no display can use.
pub(super) const MAX_X_DEVICE_SCALE: u32 = MAX_DISPLAY_SCALE_PERCENT.div_ceil(100);
/// Base X screen DPI before scaling: 96 is the historical X/toolkit default, and physical display
/// density is intentionally not what desktop scale means.
const X_BASE_DPI: i32 = 96;
/// The fixed-point factor XSETTINGS states a resolution in.
const X_SETTINGS_DPI_UNIT: i32 = 1024;
pub(super) const APPLICATION_PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// X11 has one coordinate space and integer toolkit scales, so use the ceiling of the finest
/// display.
pub(super) fn x_device_scale(scale_percents: impl IntoIterator<Item = u32>) -> u32 {
    scale_percents
        .into_iter()
        .map(|percent| percent.max(1).div_ceil(100))
        .max()
        .unwrap_or(1)
        .clamp(1, MAX_X_DEVICE_SCALE)
}

/// Sets XSETTINGS for X11 clients only; Gdk/UnscaledDPI prevents GDK from double-scaling.
pub(super) fn x_device_scale_settings(scale: u32) -> [(String, XSettingValue); 3] {
    let scale = i32::try_from(scale).unwrap_or(1);
    [
        (
            "Gdk/WindowScalingFactor".to_owned(),
            XSettingValue::Integer(scale),
        ),
        (
            "Gdk/UnscaledDPI".to_owned(),
            XSettingValue::Integer(X_BASE_DPI * X_SETTINGS_DPI_UNIT),
        ),
        (
            "Xft/DPI".to_owned(),
            XSettingValue::Integer(X_BASE_DPI * scale * X_SETTINGS_DPI_UNIT),
        ),
    ]
}

pub(super) fn expand_application_value(
    value: &ApplicationValue,
    session_home: &Path,
    project_root: &Path,
    parameters: &BTreeMap<String, Vec<u8>>,
) -> OsString {
    match value {
        ApplicationValue::Literal { text } => OsString::from(text),
        ApplicationValue::SessionHome { prefix, suffix } => {
            let mut expanded = OsString::from(prefix);
            expanded.push(session_home.as_os_str());
            expanded.push(suffix);
            expanded
        }
        ApplicationValue::ProjectRoot { prefix, suffix } => {
            let mut expanded = OsString::from(prefix);
            expanded.push(project_root.as_os_str());
            expanded.push(suffix);
            expanded
        }
        ApplicationValue::LaunchParameter {
            name,
            prefix,
            suffix,
        }
        | ApplicationValue::OptionalLaunchParameter {
            name,
            prefix,
            suffix,
        } => {
            let mut expanded = OsString::from(prefix);
            // Missing required slots are unreachable after validate_launch_parameters; optional
            // values are omitted whole by expanded_application_value before this function runs.
            if let Some(value) = parameters.get(name) {
                expanded.push(OsStr::from_bytes(value));
            }
            expanded.push(suffix);
            expanded
        }
    }
}

/// Expand a declared value, omitting an optional launch value whole when this
/// launch did not supply it. Environment entries use the same operation, so a
/// missing optional value cannot leave behind an empty variable either.
pub(super) fn expanded_application_value(
    value: &ApplicationValue,
    session_home: &Path,
    project_root: &Path,
    parameters: &BTreeMap<String, Vec<u8>>,
) -> Option<OsString> {
    if matches!(
        value,
        ApplicationValue::OptionalLaunchParameter { name, .. }
            if !parameters.contains_key(name)
    ) {
        None
    } else {
        Some(expand_application_value(
            value,
            session_home,
            project_root,
            parameters,
        ))
    }
}

#[derive(Clone, Debug)]
pub(super) struct ApplicationHost {
    pub(super) active_directory: PathBuf,
    pub(super) initial_directory: PathBuf,
    pub(super) project_root: PathBuf,
}

impl ApplicationHost {
    pub(super) fn from_environment() -> Result<Self> {
        let active_directory = required_absolute_path("SEEDDESK_ACTIVE_APPLICATIONS")?;
        let host = Self {
            initial_directory: required_absolute_path("SEEDDESK_APPLICATIONS")?,
            active_directory,
            project_root: required_absolute_path("SEEDDESK_PROJECT_ROOT")?,
        };
        for (description, path) in [
            ("initial application bundle", &host.initial_directory),
            ("active application directory", &host.active_directory),
        ] {
            if !path.is_dir() {
                bail!(
                    "managed {description} {} is not a directory",
                    path.display()
                );
            }
        }
        if !host.project_root.is_dir() {
            bail!(
                "managed application project root {} is not a directory",
                host.project_root.display()
            );
        }
        Ok(host)
    }
}

#[cfg(test)]
pub(super) fn environment_assignment(name: &str, value: &OsStr) -> OsString {
    let mut assignment = OsString::from(name);
    assignment.push("=");
    assignment.push(value);
    assignment
}

/// App PATH: user ~/.local/bin before system APPLICATION_PATH, then launch_commands_directory via
/// with_launch_commands; broker execs apps directly and terminals use non-login shells, so login
/// profiles never add ~/.local/bin.
/// Placing user-writable ~/.local/bin first is safe only here because this environment runs as the
/// desktop user.
pub(super) fn application_search_path(home: &Path, commands: Option<&Path>) -> OsString {
    let mut path = home.join(".local/bin").into_os_string();
    path.push(":");
    path.push(APPLICATION_PATH);
    match commands {
        Some(commands) => with_launch_commands(&path, home, commands),
        None => path,
    }
}

/// Inserts commands right after ~/.local/bin (or first if absent) so user binaries win while
/// SeedDesk commands precede system dirs.
/// Applied to the final resolved PATH because registry entries (e.g. adding /snap/bin) replace the
/// default PATH and would otherwise drop seeddesk-action.
pub(super) fn with_launch_commands(path: &OsStr, home: &Path, commands: &Path) -> OsString {
    let entries: Vec<&OsStr> = if path.is_empty() {
        Vec::new()
    } else {
        path.as_bytes()
            .split(|byte| *byte == b':')
            .map(OsStr::from_bytes)
            .collect()
    };
    if entries.iter().any(|entry| Path::new(entry) == commands) {
        return path.to_owned();
    }
    let own = home.join(".local/bin");
    let at = entries
        .iter()
        .position(|entry| Path::new(entry) == own)
        .map_or(0, |index| index + 1);
    let mut searched = OsString::new();
    for (index, entry) in entries[..at]
        .iter()
        .copied()
        .chain(std::iter::once(commands.as_os_str()))
        .chain(entries[at..].iter().copied())
        .enumerate()
    {
        if index > 0 {
            searched.push(":");
        }
        searched.push(entry);
    }
    searched
}

pub(super) const LAUNCH_COMMANDS_DIRECTORY: &str = "seeddesk-commands";

/// Creates a per-launch directory inside the launch's account-owned runtime dir with a
/// seeddesk-action symlink to the installed broker (survives updates replacing the running binary).
/// Non-fatal on failure: launches still start without the command and warn only once.
pub(super) fn launch_commands_directory(
    runtime_directory: &Path,
    broker: &Path,
) -> Option<PathBuf> {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    let directory = runtime_directory.join(LAUNCH_COMMANDS_DIRECTORY);
    let link = directory.join(crate::desktop_action_command::COMMAND_NAME);
    let made = (|| -> io::Result<()> {
        match fs::DirBuilder::new().mode(0o700).create(&directory) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        match std::os::unix::fs::symlink(broker, &link) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if fs::read_link(&link)? == broker {
                    Ok(())
                } else {
                    Err(error)
                }
            }
            made => made,
        }
    })();
    match made {
        Ok(()) => Some(directory),
        Err(error) => {
            if !REPORTED.swap(true, Ordering::Relaxed) {
                warn!(event = "launch_commands_unavailable", %error);
            }
            None
        }
    }
}

/// Seccomp notify worker rejecting abstract X11 Unix socket connect(2) so clients fall back to the
/// mount namespace.
pub(super) struct ApplicationSocketGuard {
    cancellation: UnixStream,
    worker: Option<thread::JoinHandle<()>>,
    outlive_launch_leader: bool,
}

impl ApplicationSocketGuard {
    /// The installed guardian retains the listener, including across broker restarts.
    pub(super) fn remote() -> Result<Self> {
        let (cancellation, _) = UnixStream::pair()?;
        Ok(Self {
            cancellation,
            worker: None,
            outlive_launch_leader: true,
        })
    }

    #[cfg(test)]
    pub(super) fn start(
        listener: OwnedFd,
        application_id: &str,
        x_display: Option<u32>,
    ) -> Result<Self> {
        let (cancellation, cancelled) =
            UnixStream::pair().context("create application socket-guard cancellation channel")?;
        // Keep a duplicate endpoint in the worker so detaching the guard does not close it;
        // explicit drop uses shutdown().
        let cancellation_keepalive = cancellation
            .try_clone()
            .context("retain application socket-guard cancellation endpoint")?;
        let worker_application = application_id.to_owned();
        let worker = thread::Builder::new()
            .name("seeddesk-x11-guard".to_owned())
            .spawn(move || {
                let _cancellation_keepalive = cancellation_keepalive;
                if let Err(error) = serve_application_socket_guard(
                    &listener,
                    &cancelled,
                    &worker_application,
                    x_display,
                ) {
                    error!(
                        event = "application_socket_guard_failed",
                        application_id = %worker_application,
                        error = %format_args!("{error:#}"),
                        "the launch remains unable to connect through an unserved notification filter"
                    );
                }
            })
            .context("start application X11 socket-guard worker")?;
        Ok(Self {
            cancellation,
            worker: Some(worker),
            outlive_launch_leader: false,
        })
    }

    /// Detach worker on drop so reparented descendants still holding the seccomp filter do not get
    /// ENOSYS on connect(2).
    pub(super) fn outlive_launch_leader(&mut self) {
        self.outlive_launch_leader = true;
    }
}

impl Drop for ApplicationSocketGuard {
    fn drop(&mut self) {
        if self.outlive_launch_leader {
            // Dropping the JoinHandle detaches the worker; keeping the duplicate cancellation
            // socket open leaves the channel neutral until the last filtered process exits or the
            // broker process ends.
            self.worker.take();
            return;
        }
        // A shutdown wakes the worker's poll without relying on a write into a
        // pipe whose other end may already have gone away.
        let _ = self.cancellation.shutdown(Shutdown::Both);
        if let Some(worker) = self.worker.take() {
            if worker.join().is_err() {
                warn!(
                    event = "application_socket_guard_panicked",
                    "the launch is ending and its notification listener has been closed"
                );
            }
        }
    }
}

#[cfg(test)]
fn path_below_root_descriptor(root: RawFd, path: &Path) -> PathBuf {
    // descriptor-path: in-process the tests lock below their own held root
    PathBuf::from(format!("/proc/self/fd/{root}")).join(path.strip_prefix("/").unwrap_or(path))
}

#[cfg(test)]
pub(super) const MAX_X_DISPLAY_NUMBER: u32 = 33;

/// Probe host X11 sockets directly so stale dead-server files are reclaimed while live servers on
/// other logins are not unlinked.
#[cfg(test)]
pub(super) fn free_x_display_number(
    machine_root: &OwnedFd,
    machine_x11_directory: &OwnedFd,
    retained_displays: impl IntoIterator<Item = u32>,
) -> Result<u32> {
    // Retained retiring servers still own their display number until drained, even after unlinking
    // their socket.
    let retained: BTreeSet<_> = retained_displays.into_iter().collect();
    for display_number in 0..MAX_X_DISPLAY_NUMBER {
        if retained.contains(&display_number) {
            continue;
        }
        match x_display_number_listener(machine_x11_directory, display_number) {
            XDisplayNumber::Listening => continue,
            XDisplayNumber::Free => return Ok(display_number),
            XDisplayNumber::Abandoned => {
                // Safe to reclaim an abandoned socket left by a killed X server: unlike the
                // compositor library's attempt, our probe already confirmed nothing is listening.
                release_x_display_number(machine_root, machine_x11_directory, display_number);
                return Ok(display_number);
            }
        }
    }
    bail!("every X display number below {MAX_X_DISPLAY_NUMBER} is already in use on this machine")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) enum XDisplayNumber {
    Free,
    /// A socket something answers on. Another graphical login's server is the
    /// case that matters, and its socket must not be disturbed.
    Listening,
    /// A name with nothing behind it, left by a server that did not shut down.
    Abandoned,
}

#[cfg(test)]
pub(super) fn x_display_number_listener(
    machine_x11_directory: &OwnedFd,
    display_number: u32,
) -> XDisplayNumber {
    // Open via held host FD because this thread may run in a launch's mount namespace where /tmp
    // differs.
    let socket = PathBuf::from(format!(
        // descriptor-path: in-process the broker inspects its own held machine X11 directory
        "/proc/self/fd/{}/X{display_number}",
        machine_x11_directory.as_raw_fd()
    ));
    if fs::symlink_metadata(&socket).is_err() {
        return XDisplayNumber::Free;
    }
    // A full listener queue is occupied too. Never wait for its owner to
    // accept: this probe runs on the broker's event thread.
    match crate::unix_socket::probe_listener(&socket) {
        Ok(_) => XDisplayNumber::Listening,
        // Anything that is not a socket, or is one nobody answers on, is a name
        // and nothing more. Being unable to reach it for any other reason is
        // treated the same way a live server would be: left alone.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            ) =>
        {
            XDisplayNumber::Abandoned
        }
        Err(_) => XDisplayNumber::Listening,
    }
}

/// Write X11's 10-column PID lock on the host /tmp so external X servers do not claim this display.
#[cfg(test)]
pub(super) fn reserve_x_display_number(machine_root: &OwnedFd, display_number: u32) {
    let lock = path_below_root_descriptor(
        machine_root.as_raw_fd(),
        Path::new(&format!("{TEMP_DIRECTORY}/.X{display_number}-lock")),
    );
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o444)
        .open(&lock)
        .and_then(|mut file| writeln!(file, "{:>10}", std::process::id()));
    if let Err(error) = written {
        warn!(
            event = "x_display_number_unclaimed",
            display_number,
            %error,
            "another X server started on this machine could take this number and unlink its socket"
        );
    }
}

/// Reclaims a session X server's socket name; a killed X server leaves its socket behind, which
/// would make free_x_display_number refuse that display number for the rest of the session.
#[cfg(test)]
pub(super) fn release_x_display_number(
    machine_root: &OwnedFd,
    machine_x11_directory: &OwnedFd,
    display_number: u32,
) {
    let lock = path_below_root_descriptor(
        machine_root.as_raw_fd(),
        Path::new(&format!("{TEMP_DIRECTORY}/.X{display_number}-lock")),
    );
    if let Err(error) = fs::remove_file(&lock) {
        if error.kind() != io::ErrorKind::NotFound {
            warn!(
                event = "x_display_number_claim_not_released",
                display_number,
                %error,
                "this machine will treat that number as taken until the file is removed"
            );
        }
    }
    let name =
        CString::new(format!("X{display_number}")).expect("a display socket name has no NUL byte");
    // SAFETY: as above; only this session's own server ever listened here.
    if unsafe { libc::unlinkat(machine_x11_directory.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::NotFound {
            warn!(
                event = "x_display_number_not_released",
                display_number,
                %error,
                "this session will not offer that number to a later launch"
            );
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_AUDIT_ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_AUDIT_ARCH: u32 = 0xc000_00b7;

/// The 32-bit ABI a process may enter by executing a compatibility binary on
/// this same kernel, and that ABI's direct `connect(2)` number.
#[cfg(target_arch = "x86_64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_COMPAT_AUDIT_ARCH: u32 = 0x4000_0003;
#[cfg(target_arch = "x86_64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_COMPAT_CONNECT: u32 = 362;
#[cfg(target_arch = "aarch64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_COMPAT_AUDIT_ARCH: u32 = 0x4000_0028;
#[cfg(target_arch = "aarch64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_COMPAT_CONNECT: u32 = 283;

/// i386 multiplexes connect via socketcall(2); aarch64 uses an impossible stub to keep one filter
/// shape.
#[cfg(target_arch = "x86_64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_COMPAT_SOCKETCALL: u32 = 102;
#[cfg(target_arch = "aarch64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_COMPAT_SOCKETCALL: u32 = u32::MAX;
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_SOCKETCALL_CONNECT: u32 = 3;

/// x32 shares the x86-64 audit architecture and adds this bit to its native
/// syscall numbers. AArch64 has no corresponding ABI, so its alternate is the
/// ordinary number and the duplicate comparison is harmless.
#[cfg(target_arch = "x86_64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_ALTERNATE_CONNECT: u32 = 0x4000_0000 | 42;
#[cfg(target_arch = "aarch64")]
#[cfg(test)]
pub(super) const APPLICATION_SOCKET_GUARD_ALTERNATE_CONNECT: u32 = 203;

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("SeedDesk's application socket guard needs an audit architecture for this target");

#[cfg(test)]
const SECCOMP_IOC_MAGIC: u32 = b'!' as u32;
#[cfg(test)]
const LINUX_IOC_WRITE: u32 = 1;
#[cfg(test)]
const LINUX_IOC_READ: u32 = 2;

/// Linux's generic `_IOC` layout on SeedDesk's supported architectures.
#[cfg(test)]
const fn linux_ioctl(direction: u32, number: u32, size: usize) -> libc::c_ulong {
    ((direction << 30) | ((size as u32) << 16) | (SECCOMP_IOC_MAGIC << 8) | number) as libc::c_ulong
}

#[cfg(test)]
const SECCOMP_IOCTL_NOTIF_RECV: libc::c_ulong = linux_ioctl(
    LINUX_IOC_READ | LINUX_IOC_WRITE,
    0,
    std::mem::size_of::<libc::seccomp_notif>(),
);
#[cfg(test)]
const SECCOMP_IOCTL_NOTIF_SEND: libc::c_ulong = linux_ioctl(
    LINUX_IOC_READ | LINUX_IOC_WRITE,
    1,
    std::mem::size_of::<libc::seccomp_notif_resp>(),
);
#[cfg(test)]
const SECCOMP_IOCTL_NOTIF_ID_VALID: libc::c_ulong =
    linux_ioctl(LINUX_IOC_WRITE, 2, std::mem::size_of::<u64>());

#[cfg(test)]
const fn socket_filter_statement(code: u16, value: u32) -> libc::sock_filter {
    libc::sock_filter {
        code,
        jt: 0,
        jf: 0,
        k: value,
    }
}

#[cfg(test)]
const fn socket_filter_jump(
    code: u16,
    value: u32,
    jump_true: u8,
    jump_false: u8,
) -> libc::sock_filter {
    libc::sock_filter {
        code,
        jt: jump_true,
        jf: jump_false,
        k: value,
    }
}

/// Shortest compact X11 address is 1 digit; longest SeedDesk parses is u32 (9 more digits) plus
/// optional abstract-address NUL (+10 total), including sa_family_t.
#[cfg(test)]
const MIN_NUMERIC_X11_ADDRESS_LENGTH: u32 =
    (std::mem::size_of::<libc::sa_family_t>() + b"/tmp/.X11-unix/X0".len()) as u32;
#[cfg(test)]
const MAX_NUMERIC_X11_ADDRESS_LENGTH: u32 = MIN_NUMERIC_X11_ADDRESS_LENGTH + 10;

/// Seccomp-notify filter for connect(2): classic seccomp cannot dereference address pointers, so it
/// skips IPv4 (16B) and IPv6 (28B) and notifies only compact numeric X11 addresses (19-29B) and
/// libxcb's full sockaddr_un.
/// Non-X destinations continue unchanged after inspection.
#[cfg(test)]
pub(super) fn application_socket_guard_filter() -> [libc::sock_filter; 19] {
    let load_word = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    let equal = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    let greater_or_equal = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
    let greater = (libc::BPF_JMP | libc::BPF_JGT | libc::BPF_K) as u16;
    let answer = (libc::BPF_RET | libc::BPF_K) as u16;
    [
        socket_filter_statement(
            load_word,
            u32::try_from(std::mem::offset_of!(libc::seccomp_data, arch))
                .expect("seccomp arch offset fits u32"),
        ),
        socket_filter_jump(equal, APPLICATION_SOCKET_GUARD_COMPAT_AUDIT_ARCH, 2, 0),
        socket_filter_jump(equal, APPLICATION_SOCKET_GUARD_AUDIT_ARCH, 6, 0),
        socket_filter_statement(answer, libc::SECCOMP_RET_KILL_PROCESS),
        // A 32-bit compatibility process may use either the newer direct
        // syscall or i386's multiplexed socketcall.
        socket_filter_statement(
            load_word,
            u32::try_from(std::mem::offset_of!(libc::seccomp_data, nr))
                .expect("seccomp syscall offset fits u32"),
        ),
        socket_filter_jump(equal, APPLICATION_SOCKET_GUARD_COMPAT_CONNECT, 6, 0),
        socket_filter_jump(equal, APPLICATION_SOCKET_GUARD_COMPAT_SOCKETCALL, 0, 11),
        socket_filter_statement(
            load_word,
            u32::try_from(std::mem::offset_of!(libc::seccomp_data, args))
                .expect("seccomp first-argument offset fits u32"),
        ),
        socket_filter_jump(equal, APPLICATION_SOCKET_GUARD_SOCKETCALL_CONNECT, 8, 9),
        // Native and x32 processes both use direct connect syscalls.
        socket_filter_statement(
            load_word,
            u32::try_from(std::mem::offset_of!(libc::seccomp_data, nr))
                .expect("seccomp syscall offset fits u32"),
        ),
        socket_filter_jump(
            equal,
            u32::try_from(libc::SYS_connect).expect("connect syscall number fits u32"),
            1,
            0,
        ),
        socket_filter_jump(equal, APPLICATION_SOCKET_GUARD_ALTERNATE_CONNECT, 0, 6),
        socket_filter_statement(
            load_word,
            u32::try_from(std::mem::offset_of!(libc::seccomp_data, args) + 2 * 8)
                .expect("seccomp address-length offset fits u32"),
        ),
        socket_filter_jump(
            equal,
            u32::try_from(std::mem::size_of::<libc::sockaddr_un>())
                .expect("Unix address size fits u32"),
            3,
            0,
        ),
        socket_filter_jump(greater_or_equal, MIN_NUMERIC_X11_ADDRESS_LENGTH, 0, 3),
        socket_filter_jump(greater, MAX_NUMERIC_X11_ADDRESS_LENGTH, 2, 0),
        socket_filter_jump(
            equal,
            u32::try_from(std::mem::size_of::<libc::sockaddr_in6>())
                .expect("IPv6 address size fits u32"),
            1,
            0,
        ),
        socket_filter_statement(answer, libc::SECCOMP_RET_USER_NOTIF),
        socket_filter_statement(answer, libc::SECCOMP_RET_ALLOW),
    ]
}

#[cfg(test)]
fn serve_application_socket_guard(
    listener: &OwnedFd,
    cancellation: &UnixStream,
    application_id: &str,
    x_display: Option<u32>,
) -> Result<()> {
    let mut report = X11FallbackReport::new(crate::clock::behaviour());
    let served = serve_application_socket_requests(
        listener,
        cancellation,
        application_id,
        x_display,
        &mut report,
    );
    report_unrecorded_x11_fallbacks(application_id, report.finish());
    served
}

#[cfg(test)]
fn serve_application_socket_requests(
    listener: &OwnedFd,
    cancellation: &UnixStream,
    application_id: &str,
    x_display: Option<u32>,
    report: &mut X11FallbackReport,
) -> Result<()> {
    loop {
        let mut watched = [
            libc::pollfd {
                fd: cancellation.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ready = unsafe { libc::poll(watched.as_mut_ptr(), watched.len() as _, -1) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("wait for application socket request");
        }
        if watched[0].revents != 0 {
            break;
        }
        if watched[1].revents & libc::POLLIN == 0 {
            // Kernel signals POLLHUP on a seccomp notification fd once no filtered task remains
            // (normal app exit); treat it as clean shutdown rather than logging a spurious ERROR.
            if watched[1].revents & libc::POLLHUP != 0 {
                break;
            }
            bail!(
                "application socket-guard listener reported poll events {:#x}",
                watched[1].revents
            );
        }
        let mut request = unsafe { std::mem::zeroed::<libc::seccomp_notif>() };
        let received = unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                SECCOMP_IOCTL_NOTIF_RECV,
                std::ptr::addr_of_mut!(request),
            )
        };
        if received != 0 {
            let error = io::Error::last_os_error();
            if matches!(error.raw_os_error(), Some(libc::EINTR | libc::ENOENT)) {
                continue;
            }
            return Err(error).context("receive application socket notification");
        }
        let valid = unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                SECCOMP_IOCTL_NOTIF_ID_VALID,
                std::ptr::addr_of!(request.id),
            )
        };
        if valid != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENOENT) {
                continue;
            }
            return Err(error).context("validate application socket notification");
        }
        let response =
            answer_application_socket_request(&request, application_id, x_display, report);
        let sent = unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                SECCOMP_IOCTL_NOTIF_SEND,
                std::ptr::addr_of!(response),
            )
        };
        if sent != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENOENT) {
                continue;
            }
            return Err(error).context("answer application socket notification");
        }
    }
    Ok(())
}

#[cfg(test)]
fn continued_socket_request(id: u64) -> libc::seccomp_notif_resp {
    libc::seccomp_notif_resp {
        id,
        val: 0,
        error: 0,
        flags: u32::try_from(libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE)
            .expect("continue flag fits u32"),
    }
}

#[cfg(test)]
fn failed_socket_request(id: u64, error: &io::Error) -> libc::seccomp_notif_resp {
    libc::seccomp_notif_resp {
        id,
        val: 0,
        error: -error.raw_os_error().unwrap_or(libc::EIO),
        flags: 0,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct ApplicationSocketConnect {
    pub(super) descriptor: u64,
    pub(super) address: u64,
    pub(super) address_length: u64,
}

#[cfg(test)]
fn direct_application_socket_connect(request: &libc::seccomp_notif) -> ApplicationSocketConnect {
    ApplicationSocketConnect {
        descriptor: request.data.args[0],
        address: request.data.args[1],
        address_length: request.data.args[2],
    }
}

#[cfg(test)]
fn compat_application_socket_connect(request: &libc::seccomp_notif) -> ApplicationSocketConnect {
    ApplicationSocketConnect {
        descriptor: u64::from(request.data.args[0] as u32),
        address: u64::from(request.data.args[1] as u32),
        address_length: u64::from(request.data.args[2] as u32),
    }
}

/// Recover `connect(2)`'s arguments from every ABI the inherited filter
/// accepts. i386's legacy `socketcall(2)` stores its three 32-bit words behind
/// the second syscall argument instead of in `seccomp_data.args` directly.
#[cfg(test)]
pub(super) fn application_socket_connect(
    request: &libc::seccomp_notif,
) -> io::Result<Option<ApplicationSocketConnect>> {
    let syscall = match u32::try_from(request.data.nr) {
        Ok(syscall) => syscall,
        Err(_) => return Ok(None),
    };
    if request.data.arch == APPLICATION_SOCKET_GUARD_AUDIT_ARCH
        && (syscall == u32::try_from(libc::SYS_connect).expect("connect syscall number fits u32")
            || syscall == APPLICATION_SOCKET_GUARD_ALTERNATE_CONNECT)
    {
        return Ok(Some(direct_application_socket_connect(request)));
    }
    if request.data.arch != APPLICATION_SOCKET_GUARD_COMPAT_AUDIT_ARCH {
        return Ok(None);
    }
    if syscall == APPLICATION_SOCKET_GUARD_COMPAT_CONNECT {
        return Ok(Some(compat_application_socket_connect(request)));
    }
    if syscall != APPLICATION_SOCKET_GUARD_COMPAT_SOCKETCALL
        || request.data.args[0] as u32 != APPLICATION_SOCKET_GUARD_SOCKETCALL_CONNECT
    {
        return Ok(None);
    }

    const COMPAT_ARGUMENT_SIZE: usize = std::mem::size_of::<u32>();
    let arguments = read_task_memory(
        request.pid,
        u64::from(request.data.args[1] as u32),
        3 * COMPAT_ARGUMENT_SIZE,
    )?;
    let argument = |index: usize| {
        let offset = index * COMPAT_ARGUMENT_SIZE;
        u32::from_ne_bytes(
            arguments[offset..offset + COMPAT_ARGUMENT_SIZE]
                .try_into()
                .expect("a complete compatibility argument was read"),
        )
    };
    Ok(Some(ApplicationSocketConnect {
        descriptor: u64::from(argument(0)),
        address: u64::from(argument(1)),
        address_length: u64::from(argument(2)),
    }))
}

#[cfg(test)]
pub(super) const X11_FALLBACK_REPORT_INTERVAL: Duration = Duration::from_secs(10 * 60);
#[cfg(test)]
pub(super) const X11_FALLBACK_RECORDS_PER_INTERVAL: usize = 8;
#[cfg(test)]
const X11_FALLBACK_REMEMBERED_TASKS: usize = 64;

/// Rate-limits journal logging for libxcb's abstract-before-filesystem X11 fallback (which
/// otherwise logged ~1 INFO/s on reconnect loops, crowding out bounded journal snapshots).
/// Records each task's first fallback up to X11_FALLBACK_RECORDS_PER_INTERVAL per interval,
/// summarizing the rest per interval and on launch end.
#[derive(Debug)]
#[cfg(test)]
pub(super) struct X11FallbackReport {
    recorded_tasks: VecDeque<u32>,
    records_in_interval: usize,
    unrecorded: u64,
    interval_started: Instant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct X11FallbackDecision {
    pub(super) record: bool,
    /// Fallbacks left unrecorded in the interval that has just ended, to be
    /// reported before this one.
    pub(super) ended_interval_unrecorded: u64,
}

#[cfg(test)]
impl X11FallbackReport {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            recorded_tasks: VecDeque::new(),
            records_in_interval: 0,
            unrecorded: 0,
            interval_started: now,
        }
    }

    /// Decide about one fallback taken by the task with this kernel ID.
    pub(super) fn observe(&mut self, task: u32, now: Instant) -> X11FallbackDecision {
        let mut ended_interval_unrecorded = 0;
        if now.saturating_duration_since(self.interval_started) >= X11_FALLBACK_REPORT_INTERVAL {
            ended_interval_unrecorded = std::mem::take(&mut self.unrecorded);
            self.records_in_interval = 0;
            self.interval_started = now;
        }
        let record = !self.recorded_tasks.contains(&task)
            && self.records_in_interval < X11_FALLBACK_RECORDS_PER_INTERVAL;
        if record {
            if self.recorded_tasks.len() >= X11_FALLBACK_REMEMBERED_TASKS {
                self.recorded_tasks.pop_front();
            }
            self.recorded_tasks.push_back(task);
            self.records_in_interval += 1;
        } else {
            self.unrecorded = self.unrecorded.saturating_add(1);
        }
        X11FallbackDecision {
            record,
            ended_interval_unrecorded,
        }
    }

    pub(super) fn finish(&mut self) -> u64 {
        std::mem::take(&mut self.unrecorded)
    }
}

#[cfg(test)]
fn report_unrecorded_x11_fallbacks(application_id: &str, unrecorded: u64) {
    if unrecorded == 0 {
        return;
    }
    info!(
        event = "application_x11_abstract_fallback_repeated",
        %application_id,
        unrecorded,
        "clients of this launch fell back from the abstract X socket this many more times without a record of their own"
    );
}

#[cfg(test)]
pub(super) fn answer_application_socket_request(
    request: &libc::seccomp_notif,
    application_id: &str,
    x_display: Option<u32>,
    report: &mut X11FallbackReport,
) -> libc::seccomp_notif_resp {
    let connection = match application_socket_connect(request) {
        Ok(Some(connection)) => connection,
        Ok(None) => return continued_socket_request(request.id),
        Err(error) => return failed_socket_request(request.id, &error),
    };
    let address_length = match usize::try_from(connection.address_length) {
        Ok(length) if length >= std::mem::size_of::<libc::sa_family_t>() => length,
        _ => return continued_socket_request(request.id),
    };
    // A Unix address cannot exceed sockaddr_un. Anything larger is either a
    // different family or a malformed call the kernel should answer itself.
    let read_length = address_length.min(std::mem::size_of::<libc::sockaddr_un>());
    let address = match read_task_memory(request.pid, connection.address, read_length) {
        Ok(address) => address,
        Err(error) => return failed_socket_request(request.id, &error),
    };
    let Some(destination) = numeric_x11_socket(&address, address_length) else {
        return continued_socket_request(request.id);
    };
    // Let the kernel connect filesystem sockets directly so the client remains the X server's real
    // peer.
    if !destination.abstract_socket {
        return continued_socket_request(request.id);
    }

    let decision = report.observe(request.pid, crate::clock::behaviour());
    report_unrecorded_x11_fallbacks(application_id, decision.ended_interval_unrecorded);
    if decision.record {
        if let Some(display_number) = x_display {
            info!(
                event = "application_x11_abstract_fallback",
                %application_id,
                requested_display = destination.display_number,
                presented_display = APPLICATION_X11_DISPLAY,
                display_number,
                "the abstract socket is unavailable so the client resolves its private filesystem X socket"
            );
        } else {
            info!(
                event = "application_x11_abstract_fallback",
                %application_id,
                requested_display = destination.display_number,
                presented_display = APPLICATION_X11_DISPLAY,
                display_number = -1_i64,
                "the launch declared no X server and its private filesystem X socket view is empty"
            );
        }
    }
    failed_socket_request(
        request.id,
        &io::Error::from_raw_os_error(libc::ECONNREFUSED),
    )
}

#[cfg(test)]
fn read_task_memory(pid: u32, address: u64, length: usize) -> io::Result<Vec<u8>> {
    let address =
        usize::try_from(address).map_err(|_| io::Error::from_raw_os_error(libc::EFAULT))?;
    let mut bytes = vec![0_u8; length];
    let local = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let remote = libc::iovec {
        iov_base: address as *mut libc::c_void,
        iov_len: bytes.len(),
    };
    let read = unsafe {
        libc::process_vm_readv(
            i32::try_from(pid).map_err(|_| io::Error::from_raw_os_error(libc::ESRCH))?,
            std::ptr::addr_of!(local),
            1,
            std::ptr::addr_of!(remote),
            1,
            0,
        )
    };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    if usize::try_from(read).ok() != Some(length) {
        return Err(io::Error::from_raw_os_error(libc::EFAULT));
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct NumericX11Socket {
    pub(super) display_number: u32,
    pub(super) abstract_socket: bool,
}

#[cfg(test)]
pub(super) fn numeric_x11_socket(address: &[u8], stated_length: usize) -> Option<NumericX11Socket> {
    if stated_length > std::mem::size_of::<libc::sockaddr_un>()
        || address.len() < std::mem::size_of::<libc::sa_family_t>()
    {
        return None;
    }
    let family = libc::sa_family_t::from_ne_bytes(
        address[..std::mem::size_of::<libc::sa_family_t>()]
            .try_into()
            .ok()?,
    );
    if i32::from(family) != libc::AF_UNIX {
        return None;
    }
    let mut path = &address[std::mem::size_of::<libc::sa_family_t>()..];
    let abstract_socket = path.first() == Some(&0);
    if abstract_socket {
        path = &path[1..];
    } else if let Some(end) = path.iter().position(|byte| *byte == 0) {
        path = &path[..end];
    }
    let digits = path.strip_prefix(b"/tmp/.X11-unix/X")?;
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let display_number = digits.iter().try_fold(0_u32, |display, digit| {
        display
            .checked_mul(10)?
            .checked_add(u32::from(*digit - b'0'))
    })?;
    Some(NumericX11Socket {
        display_number,
        abstract_socket,
    })
}

pub(super) fn service_runtime_directory() -> Result<PathBuf> {
    let layout = crate::locations::RuntimeLocations::from_session()?;
    Ok(service_runtime_directory_for(&layout))
}
fn service_runtime_directory_for(layout: &crate::locations::RuntimeLocations) -> PathBuf {
    layout.runtime_directory().to_owned()
}
#[cfg(test)]
#[test]
fn account_broker_endpoints_use_the_adopted_private_runtime() {
    let root = tempfile::tempdir().unwrap();
    let account = crate::locations::RuntimeLocations::test_account(1000, root.path());
    assert_eq!(
        service_runtime_directory_for(&account),
        account.runtime_directory()
    );
}

/// The fixed Wayland and authority names inside a spawner workspace.
pub(super) const LAUNCH_WAYLAND_SOCKET_NAME: &str = "wayland-0";
pub(super) const APPLICATION_XAUTHORITY_NAME: &str = "Xauthority";

/// A fixture owns only account files, never mount or namespace operations.
#[cfg(test)]
pub(super) fn create_application_runtime_directory(
    root: &Path,
    application_id: &str,
    serial: u64,
    session: &ApplicationSession,
) -> Result<PathBuf> {
    ensure!(
        session.uid == unsafe { libc::geteuid() },
        "fixture belongs to another account"
    );
    let directory = root.join(application_runtime_directory_name(application_id, serial));
    fs::DirBuilder::new().mode(0o700).create(&directory)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(directory.join(APPLICATION_XAUTHORITY_NAME))?;
    Ok(directory)
}
#[cfg(test)]
pub(super) fn application_runtime_directory_name(application_id: &str, serial: u64) -> String {
    format!("{serial}-{application_id}")
}

pub(super) fn remove_application_runtime_directory(directory: &Path) {
    // A sandboxed launch's private folder stands beside its runtime folder
    // and ends with it.
    application_sandbox::remove_private_directory(directory);
    #[cfg(test)]
    if !crate::spawner::installed() {
        if let Err(error) = fs::remove_dir_all(directory) {
            if error.kind() != io::ErrorKind::NotFound {
                warn!(event="application_runtime_cleanup_failed", %error);
            }
        }
        return;
    }
    crate::spawner::release_launch(directory);
}
