//! Kernel mount transport, fd capabilities and supervised helper lifetime.
use super::exit_receipt::Reason;
use super::startup::{self, Stage, BRIDGE_NAME};
use super::*;
use anyhow::{bail, Context};
use seeddesk_core::{
    session_filesystems as mounts,
    spawner::{ChildCommand, Program},
};
use std::{
    fs, io,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    process::{Child, Stdio},
    thread,
    time::Duration,
};
const HELPER: &str = "--seeddesk-gvfs-helper";
const NATIVE: &str = "--seeddesk-gvfs-native";

pub fn lease_endpoint(descriptor: OwnedFd) -> Result<Arc<LeaseEndpoint>, Failure> {
    let socket = UnixStream::from(descriptor);
    let mut kind: libc::c_int = 0;
    let mut length = std::mem::size_of_val(&kind) as libc::socklen_t;
    // SAFETY: Both output pointers are valid for their declared lengths; the
    // descriptor remains owned by socket throughout this synchronous query.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut kind as *mut libc::c_int).cast(),
            &mut length,
        )
    };
    if result != 0 || kind != libc::SOCK_STREAM || socket.peer_addr().is_err() {
        return Err(Failure::new(
            FailureKind::Unsupported,
            "That request did not supply a connection lifetime.",
        ));
    }
    Ok(Arc::new(LeaseEndpoint(socket)))
}

pub fn lease_ended(lease: &LeaseEndpoint) -> bool {
    seeddesk_wait::ready(
        &lease.0,
        seeddesk_wait::Interest::Ended,
        &seeddesk_wait::Now,
    )
    .unwrap_or(true)
}

pub struct Sink {
    pub file: fs::File,
    pub directory: fs::File,
    pub display: PathBuf,
    partial_name: std::ffi::CString,
    destination_name: std::ffi::CString,
    pub published: std::sync::atomic::AtomicBool,
}
struct Outbound {
    command: events::Command,
    sink: Option<OwnedFd>,
}
struct System {
    commands: std::sync::mpsc::SyncSender<Outbound>,
    probes: Arc<std::sync::atomic::AtomicUsize>,
}
impl Host for System {
    fn send(&self, command: events::Command) -> Result<(), Failure> {
        self.commands
            .try_send(Outbound {
                command,
                sink: None,
            })
            .map_err(|_| busy())
    }
    fn send_sink(&self, command: events::Command, sink: &OwnedFd) -> Result<(), Failure> {
        self.commands
            .try_send(Outbound {
                command,
                sink: Some(sink.try_clone().map_err(io_failure)?),
            })
            .map_err(|_| busy())
    }
    fn confirm_root(
        &self,
        advertised: Option<PathBuf>,
        bridge: &Bridge,
    ) -> Result<Option<PathBuf>, Failure> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| {
            Failure::new(
                FailureKind::Disconnected,
                "The account runtime directory is unavailable.",
            )
        })?;
        let root = map_root(
            advertised.as_deref(),
            &PathBuf::from(runtime).join("gvfs"),
            &bridge.actual_root,
        )?;
        let answer = broker(mounts::Operation::List, None).map_err(io_failure)?;
        if !answer.mounts.iter().any(|m| {
            m.name == BRIDGE_NAME
                && m.identity == bridge.identity
                && m.path == bridge.actual_root
                && !m.read_only
        }) {
            return Err(stale());
        }
        if !super::projection::probe_directory(&root, &self.probes)? {
            return Ok(None);
        }
        Ok(Some(root))
    }
    fn prepare_import(
        &self,
        destination: &std::path::Path,
        directory: OwnedFd,
    ) -> Result<Sink, Failure> {
        prepare_sink(destination, directory)
    }
    fn finish_import(
        &self,
        import: &Import,
        sink: &Sink,
        bytes: u64,
        total: Option<u64>,
    ) -> Result<(), Failure> {
        finish_sink(import, sink, bytes, total)
    }
}
/// Map the native stable-name and selected subdirectory into our bridge.
/// A URI or arbitrary local path never becomes a confirmed directory.
pub fn map_root(
    advertised: Option<&std::path::Path>,
    expected: &std::path::Path,
    actual: &std::path::Path,
) -> Result<PathBuf, Failure> {
    let relative = advertised
        .and_then(|p| p.strip_prefix(expected).ok())
        .ok_or_else(|| {
            Failure::new(
                FailureKind::Disconnected,
                "The device did not supply a shared folder location.",
            )
        })?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(stale());
    }
    Ok(actual.join(relative))
}
fn broker(
    operation: mounts::Operation,
    descriptor: Option<&OwnedFd>,
) -> anyhow::Result<mounts::Answer> {
    let body = serde_json::to_vec(
        &serde_json::json!({"service":"session_filesystem", "operation":operation}),
    )?;
    let answer = seeddesk_core::desktop_service::call(
        // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
        &seeddesk_core::desktop_service::socket_path(unsafe { libc::getuid() }),
        &body,
        descriptor,
        None,
        Duration::from_secs(8),
    )?;
    let answer: mounts::Answer = serde_json::from_slice(&answer)?;
    if let Some(error) = &answer.error {
        bail!("{error}");
    }
    Ok(answer)
}
fn broker_descriptor(operation: mounts::Operation) -> anyhow::Result<(mounts::Answer, OwnedFd)> {
    let body = serde_json::to_vec(
        &serde_json::json!({"service":"session_filesystem", "operation":operation}),
    )?;
    let reply = seeddesk_core::desktop_service::call_with_descriptor(
        // SAFETY: getuid has no preconditions.
        &seeddesk_core::desktop_service::socket_path(unsafe { libc::getuid() }),
        &body,
        Duration::from_secs(8),
    )?;
    let answer: mounts::Answer = serde_json::from_slice(&reply.body)?;
    if let Some(error) = &answer.error {
        bail!("{error}");
    }
    let fuse = reply
        .descriptor
        .context("the shared filesystem answer handed over no FUSE device")?;
    Ok((answer, fuse))
}
struct BridgeLease(Option<mounts::Mounted>);
impl Drop for BridgeLease {
    fn drop(&mut self) {
        if let Some(m) = self.0.take() {
            let _ = broker(
                mounts::Operation::Unmount {
                    name: m.name,
                    identity: m.identity,
                },
                None,
            );
        }
    }
}
struct Helper(Option<Child>);
impl Drop for Helper {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            // The isolated subreaper owns every descendant and joins them after TERM.
            // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
            unsafe {
                libc::kill(child.id() as i32, libc::SIGTERM);
            }
            let _ = child.wait();
        }
    }
}

pub fn run() -> anyhow::Result<()> {
    let listener =
        wire::listen().context("another shared connection service already owns this session")?;
    let service = uuid::Uuid::new_v4().simple().to_string();
    let (mut commands, inherited) = UnixStream::pair()?;
    let events = commands.try_clone()?;
    let (outbound, outbound_rx) = std::sync::mpsc::sync_channel::<Outbound>(32);
    let system: Arc<dyn Host> = Arc::new(System {
        commands: outbound,
        probes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let mut lease = BridgeLease(None);
    let mut stage = Stage::List;
    let setup = (|| -> anyhow::Result<(Bridge, Helper)> {
        // Retire only an exact abandoned aggregate from a preceding service.
        if let Some(old) = broker(mounts::Operation::List, None)?
            .mounts
            .into_iter()
            .find(|m| m.name == BRIDGE_NAME)
        {
            stage = Stage::Retire;
            broker(
                mounts::Operation::Unmount {
                    name: old.name,
                    identity: old.identity,
                },
                None,
            )?;
        }
        stage = Stage::Mount;
        let (answer, fuse) = broker_descriptor(startup::mount_request())?;
        stage = Stage::Confirm;
        let mount = answer
            .mounts
            .into_iter()
            .find(|m| m.name == BRIDGE_NAME && !m.read_only)
            .context("the shared mount was not confirmed")?;
        lease.0 = Some(mount.clone());
        stage = Stage::SpawnOwner;
        let mut process = ChildCommand::new(Program::path("/proc/self/exe"));
        process.envs(std::env::vars_os()).arg(HELPER);
        if let Ok(directory) = std::env::current_dir() {
            process.current_dir(directory);
        }
        lifecycle::inherit(&mut process, inherited.as_fd(), fuse.as_fd());
        let mut prepared = process.prepare()?;
        prepared
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = prepared.spawn()?;
        Ok((
            Bridge {
                identity: mount.identity,
                actual_root: mount.path,
                read_only: false,
                owner: None,
            },
            Helper(Some(child)),
        ))
    })();
    drop(inherited);
    let (bridge, mut helper, failure) = match setup {
        Ok((bridge, helper)) => (Some(bridge), helper, None),
        Err(e) => (None, Helper(None), Some(startup::failure(stage, &e))),
    };
    let shared = Arc::new(Mutex::new(Service::new(service, system, bridge)));
    if let Some(f) = failure {
        shared.lock().unwrap().lost(f);
    } else {
        let writer_model = Arc::clone(&shared);
        thread::spawn(move || {
            for outbound in outbound_rx {
                if wire::write_frame(
                    &mut commands,
                    &outbound.command,
                    outbound.sink.as_ref(),
                    &wire::FRAME_CLOCK,
                )
                .is_err()
                {
                    let mut model = writer_model.lock().unwrap();
                    let ready = matches!(model.readiness, Readiness::Ready);
                    model.control_ended();
                    drop(model);
                    if ready {
                        restart_after_publication(&writer_model, Reason::CommandWriteFailed);
                    }
                    break;
                }
            }
            let _ = commands.shutdown(std::net::Shutdown::Both);
        });
        let observer = Arc::clone(&shared);
        thread::spawn(move || {
            let mut events = events;
            loop {
                match wire::read_packet::<Event>(&mut events) {
                    Ok(event) => {
                        let (terminal, was_ready, effects) =
                            unmount_receipt::observe(&observer, event, |text| {
                                seeddesk_core::diagnostics::journal_message(text, 6)
                            });
                        apply_effects(&observer, effects);
                        if terminal && was_ready {
                            restart_after_publication(&observer, Reason::NativeFailed);
                        }
                        if terminal {
                            break;
                        }
                    }
                    Err(_) => {
                        let mut model = observer.lock().unwrap();
                        let ready = matches!(model.readiness, Readiness::Ready);
                        model.control_ended();
                        drop(model);
                        if ready {
                            restart_after_publication(&observer, Reason::EventStreamEnded);
                        }
                        break;
                    }
                }
            }
        });
        if let Some(mut child) = helper.0.take() {
            let waited = Arc::clone(&shared);
            thread::spawn(move || {
                if let Ok(status) = child.wait() {
                    let mut model = waited.lock().unwrap();
                    let ready = matches!(model.readiness, Readiness::Ready);
                    model.helper_ended(status);
                    drop(model);
                    if ready {
                        restart_after_publication(&waited, Reason::SupervisorExited);
                    }
                }
            });
        }
    }
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
    let uid = unsafe { libc::getuid() };
    listener.set_nonblocking(true)?;
    let lease_wake = shared.lock().unwrap().lease_signal.subscribe()?;
    loop {
        lease_wake.clear()?;
        let observed = shared.lock().unwrap().observed_leases();
        let mut interests = vec![(lease_wake.as_fd(), seeddesk_wait::Interest::Readable)];
        interests.extend(
            observed
                .iter()
                .map(|(_, lease)| (lease.0.as_fd(), seeddesk_wait::Interest::Ended)),
        );
        interests.push((listener.as_fd(), seeddesk_wait::Interest::Readable));
        let ready = seeddesk_wait::first_ready(&interests, &seeddesk_wait::Forever)?;
        match ready {
            Some(0) | None => continue,
            Some(index) if index == observed.len() + 1 => {}
            Some(index) => {
                shared.lock().unwrap().end_lease(&observed[index - 1].0);
                continue;
            }
        }
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(error) => return Err(error.into()),
        };
        if !wire::peer_is(&stream, uid) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            continue;
        }
        use std::sync::atomic::Ordering;
        if active.fetch_add(1, Ordering::AcqRel) >= 24 {
            active.fetch_sub(1, Ordering::AcqRel);
            let _ = stream.shutdown(std::net::Shutdown::Both);
            continue;
        }
        let active = Arc::clone(&active);
        let shared = Arc::clone(&shared);
        thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            if serve_connection(&shared, &mut stream) {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                restart_after_publication(&shared, Reason::FailedDiscoverRetry);
            }
            let _ = stream.shutdown(std::net::Shutdown::Both);
            active.fetch_sub(1, Ordering::AcqRel);
        });
    }
}

pub fn serve_connection(shared: &Shared, stream: &mut UnixStream) -> bool {
    if let Ok((request, directory)) = wire::read_frame_bounded::<wire::Request>(
        stream,
        Duration::from_secs(5),
        &wire::FRAME_CLOCK,
    ) {
        if request.validate().is_ok() {
            match request {
                Request::Subscribe if directory.is_none() => {
                    let _ = serve_snapshots(shared, stream);
                }
                Request::Capabilities if directory.is_none() => {
                    let reply = CapabilitiesReply {
                        service: shared.lock().unwrap().service.clone(),
                        leased_enumeration_version: 1,
                        reserved_mount_version: 1,
                    };
                    let _ = wire::write_frame(stream, &reply, None, &wire::FRAME_CLOCK);
                }
                Request::Change { object, change } if directory.is_none() => {
                    let reply = changes::change(shared, object, change);
                    let _ = wire::write_frame(stream, &reply, None, &wire::FRAME_CLOCK);
                }
                Request::Write { object, length } => {
                    let reply = changes::write(shared, object, length, directory);
                    let _ = wire::write_frame(stream, &reply, None, &wire::FRAME_CLOCK);
                }
                Request::ReserveMountAttempt { service } => {
                    if let Ok(reply) = requests::reserve(shared, service, directory) {
                        if wire::write_frame(stream, &reply, None, &wire::FRAME_CLOCK).is_err() {
                            shared
                                .lock()
                                .unwrap()
                                .end_lease(&LeaseKey::Reservation(reply.attempt));
                        }
                    }
                }
                request => {
                    let discover = matches!(request, Request::Discover);
                    let reply = requests::dispatch(shared, request, directory);
                    let restart =
                        discover && matches!(reply.snapshot.readiness, Readiness::Failed { .. });
                    if wire::write_frame(stream, &reply, None, &wire::FRAME_CLOCK).is_err() {
                        if let Some(cursor) = reply.enumeration.and_then(|page| page.cursor) {
                            shared
                                .lock()
                                .unwrap()
                                .end_lease(&LeaseKey::Listing(cursor.handle));
                        }
                    }
                    return restart;
                }
            }
        }
    }
    false
}

fn serve_snapshots(shared: &Shared, stream: &mut UnixStream) -> Result<(), String> {
    let wake = shared
        .lock()
        .unwrap()
        .changed_signal
        .subscribe()
        .map_err(|error| error.to_string())?;
    let mut previous = None;
    loop {
        // Subscribe before observing; clear before reading so a change during
        // encoding or sending is retained for the following pass.
        wake.clear().map_err(|error| error.to_string())?;
        let reply = shared.lock().unwrap().reply();
        if previous != Some(reply.snapshot.revision) {
            previous = Some(reply.snapshot.revision);
            wire::write_frame(stream, &reply, None, &wire::FRAME_CLOCK)?;
        }
        // The observer only reads after subscribing. End on departure or
        // unexpected input instead of retaining an unused service slot.
        if seeddesk_wait::first_ready(
            &[
                (stream.as_fd(), seeddesk_wait::Interest::Readable),
                (wake.as_fd(), seeddesk_wait::Interest::Readable),
            ],
            &seeddesk_wait::Forever,
        )
        .map_err(|error| error.to_string())?
            == Some(0)
        {
            return Ok(());
        }
    }
}

// Already-pulled imports publish independently of native helper lifetime: keep their completion
// observer alive during bounded recovery.
// If disk I/O stalls, leave Finishing uncertain rather than claiming no output was published; the
// next incarnation never certifies it.
fn restart_after_publication(shared: &Shared, reason: Reason) -> ! {
    let signal = Arc::clone(&shared.lock().unwrap().changed_signal);
    let wake = signal.subscribe().ok();
    let deadline = seeddesk_core::clock::Watchdog::named("gvfs.publication_recovery")
        .within(Duration::from_secs(30));
    if let Some(wake) = wake {
        loop {
            let _ = wake.clear();
            if !shared
                .lock()
                .unwrap()
                .imports
                .values()
                .any(|i| matches!(i.state, ImportState::Finishing))
            {
                break;
            }
            if !seeddesk_wait::ready(&*wake, seeddesk_wait::Interest::Readable, &deadline)
                .unwrap_or(false)
            {
                break;
            }
        }
    }
    exit_receipt::finish_exit(
        shared,
        reason,
        seeddesk_core::diagnostics::journal_message,
        |status| std::process::exit(status),
    )
}

pub fn internal_mode() -> Option<anyhow::Result<()>> {
    let mode = std::env::args().nth(1)?;
    if mode == super::projection::ARGUMENT {
        let ready = std::env::args_os()
            .nth(2)
            .is_some_and(|path| crate::sshfs_helper::directory_ready(std::path::Path::new(&path)));
        std::process::exit(if ready { 0 } else { 1 });
    }
    if mode == HELPER {
        return Some((|| {
            let parent: u32 = std::env::var("SEEDDESK_GVFS_PARENT")?.parse()?;
            let (control, fuse) = lifecycle::take_descriptors()?;
            let scratch = tempfile::tempdir()?;
            // Staging is optional for browsing. Its exact local failure is
            // retained by the native worker and returned only by imports.
            let pull_root = staging::SupervisorRoot::create();
            let mut command = ChildCommand::new(Program::path("/proc/self/exe"));
            command
                .envs(std::env::vars_os())
                .arg(NATIVE)
                .env("SEEDDESK_GVFS_SCRATCH", scratch.path());
            if let Ok(directory) = std::env::current_dir() {
                command.current_dir(directory);
            }
            staging::SupervisorRoot::configure(&mut command, &pull_root);
            let code = lifecycle::supervise(command, parent, control, fuse)?;
            drop(pull_root);
            drop(scratch);
            std::process::exit(code)
        })());
    }
    if mode == NATIVE {
        return Some(native::run());
    }
    None
}

pub fn prepare_sink(destination: &std::path::Path, directory: OwnedFd) -> Result<Sink, Failure> {
    let directory = fs::File::from(directory);
    if !directory.metadata().map_err(io_failure)?.is_dir() {
        return Err(Failure::new(
            FailureKind::Permission,
            "Select a local folder for the import.",
        ));
    }
    // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
    if unsafe { libc::fstatfs(directory.as_raw_fd(), &raw mut stat) } != 0 {
        return Err(io_failure(io::Error::last_os_error()));
    }
    // SAFETY: fstatvfs fills the correctly sized writable record for this
    // retained directory fd; it reports the effective mount flags.
    // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
    let mut flags: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
    if unsafe { libc::fstatvfs(directory.as_raw_fd(), &raw mut flags) } != 0 {
        return Err(io_failure(io::Error::last_os_error()));
    }
    const CIFS_MAGIC: libc::c_long = 0xff534d42; // theme-ratchet: content
    if flags.f_flag & libc::ST_RDONLY != 0
        || matches!(stat.f_type, 0x65735546 | 0x6969 | CIFS_MAGIC | 0xfe534d42)
    {
        return Err(Failure::new(
            FailureKind::Unsupported,
            "Choose a local disk folder for this import.",
        ));
    }
    // FAT/exFAT fallback uses no-replace rename; reject world-writable mounts before copying.
    if seeddesk_atomic_file::Permissions::of(&directory).map_err(io_failure)?
        == seeddesk_atomic_file::Permissions::SetByMount
    {
        let metadata = directory.metadata().map_err(io_failure)?;
        seeddesk_atomic_file::Permissions::SetByMount
            .private(&metadata)
            .map_err(|error| Failure::new(FailureKind::Permission, error.to_string()))?;
    }
    let name = destination
        .file_name()
        .filter(|n| *n != "." && *n != "..")
        .ok_or_else(stale)?;
    let destination_name = std::ffi::CString::new(name.as_bytes()).map_err(io_failure)?;
    let partial_name = std::ffi::CString::new(format!(
        ".seeddesk-import-{}.partial",
        uuid::Uuid::new_v4().simple()
    ))
    .unwrap();
    // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            partial_name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io_failure(io::Error::last_os_error()));
    }
    Ok(Sink {
        // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
        file: unsafe { fs::File::from_raw_fd(fd) },
        display: destination
            .parent()
            .ok_or_else(stale)?
            .join(partial_name.to_str().unwrap()),
        directory,
        partial_name,
        destination_name,
        published: std::sync::atomic::AtomicBool::new(false),
    })
}
pub fn finish_sink(
    import: &Import,
    sink: &Sink,
    bytes: u64,
    total: Option<u64>,
) -> Result<(), Failure> {
    finish_sink_with(import, sink, bytes, total, link_retained)
}

fn link_retained(sink: &Sink) -> io::Result<()> {
    // Publish the retained inode, not the mutable partial name. Following this
    // exact proc fd avoids certifying a replacement of that name by a caller.
    // The destination directory remains a capability and linkat never overwrites.
    // descriptor-path: in-process linkat publishes this process's own retained partial file
    let source =
        std::ffi::CString::new(format!("/proc/self/fd/{}", sink.file.as_raw_fd())).unwrap();
    // SAFETY: The account owns these kernel descriptors and mutable output buffers. Child pre-exec closures use only async-signal-safe syscalls on exact inherited descriptor numbers.
    if unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            source.as_ptr(),
            sink.directory.as_raw_fd(),
            sink.destination_name.as_ptr(),
            libc::AT_SYMLINK_FOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether `error` says the filesystem has no hard links, as FAT and exFAT
/// answer `linkat`.
fn without_hard_links(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS)
    )
}

/// No-replace rename of the retained partial to the destination name where hard links are absent,
/// verifying the partial name holds `retained` before and the destination name holds it after.
/// `prepare_sink` admits such folders only where no other account can write.
fn rename_retained(sink: &Sink, retained: (u64, u64)) -> Result<(), Failure> {
    let entry = |name: &std::ffi::CStr| {
        rustix::fs::statat(&sink.directory, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
            .ok()
            .map(|entry| (entry.st_dev, entry.st_ino))
    };
    let moved = || {
        Failure::new(
            FailureKind::Io,
            "The partial local file was renamed or replaced before the import could \
             give it its name. Nothing was replaced; check the destination folder.",
        )
    };
    if entry(&sink.partial_name) != Some(retained) {
        return Err(moved());
    }
    rustix::fs::renameat_with(
        &sink.directory,
        sink.partial_name.as_c_str(),
        &sink.directory,
        sink.destination_name.as_c_str(),
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|error| io_failure(io::Error::from(error)))?;
    if entry(&sink.destination_name) != Some(retained) {
        return Err(moved());
    }
    Ok(())
}

pub(super) fn finish_sink_with(
    _import: &Import,
    sink: &Sink,
    bytes: u64,
    total: Option<u64>,
    link: impl FnOnce(&Sink) -> io::Result<()>,
) -> Result<(), Failure> {
    let metadata = sink.file.metadata().map_err(io_failure)?;
    if !metadata.is_file() || metadata.len() != bytes || total.is_some_and(|n| n != bytes) {
        return Err(Failure::new(
            FailureKind::Io,
            "The device did not deliver the complete file. The partial local file was kept.",
        ));
    }
    sink.file.sync_all().map_err(io_failure)?;
    use std::os::unix::fs::MetadataExt;
    match link(sink) {
        Ok(()) => {}
        Err(error) if without_hard_links(&error) => {
            rename_retained(sink, (metadata.dev(), metadata.ino()))?
        }
        Err(error) => return Err(io_failure(error)),
    }
    sink.published
        .store(true, std::sync::atomic::Ordering::Release);
    sink.directory.sync_all().map_err(|_| Failure::new(FailureKind::PublishedUnconfirmed, "The local file was published, but its disk confirmation failed. Check the destination; partial output was also kept."))?;
    // Optional cleanup must not delete a caller's replacement of the partial.
    // SAFETY: fstatat fills this writable record relative to the retained directory;
    // NOFOLLOW preserves the directory-entry identity rather than a symlink target.
    let mut entry: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: both the directory fd and partial-name CString remain live.
    let same_inode = unsafe {
        libc::fstatat(
            sink.directory.as_raw_fd(),
            sink.partial_name.as_ptr(),
            &raw mut entry,
            libc::AT_SYMLINK_NOFOLLOW,
        ) == 0
    };
    if !same_inode || (entry.st_dev, entry.st_ino) != (metadata.dev(), metadata.ino()) {
        return Ok(());
    }
    // SAFETY: cleanup names only the verified local partial in the retained directory.
    if unsafe { libc::unlinkat(sink.directory.as_raw_fd(), sink.partial_name.as_ptr(), 0) } != 0 {
        return Ok(());
    }
    let _ = sink.directory.sync_all();
    Ok(())
}

fn apply_effects(shared: &Shared, effects: Vec<Effect>) {
    for effect in effects {
        let shared = Arc::clone(shared);
        let host = Arc::clone(&shared.lock().unwrap().host);
        thread::spawn(move || {
            let event = match effect {
                Effect::Confirm {
                    handle,
                    advertised,
                    bridge,
                } => match super::projection::confirm(&shared, &host, handle, advertised, bridge) {
                    Some(event) => event,
                    None => return,
                },
                Effect::Finish {
                    handle,
                    import,
                    sink,
                } => {
                    let failure = host
                        .finish_import(&import, &sink, import.bytes, import.total)
                        .err();
                    Event::ImportFinished {
                        handle,
                        failure,
                        published: sink.published.load(std::sync::atomic::Ordering::Acquire),
                    }
                }
            };
            let _ = shared.lock().unwrap().event(event);
        });
    }
}

#[cfg(test)]
pub use super::projection::projection_event;
