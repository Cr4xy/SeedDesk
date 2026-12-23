//! The sole native GIO owner runs in a supervised, disposable helper process.
use super::*;
#[path = "native_api.rs"]
pub mod api;
#[path = "discovery.rs"]
pub mod discovery;
#[path = "monitor_support.rs"]
mod monitor_support;
#[path = "mounts.rs"]
mod mounts;
#[path = "transfer.rs"]
mod transfer;

#[cfg(test)]
pub fn stage_progress_for_test(bytes: i64, total: i64) -> Option<u64> {
    transfer::stage_progress_for_test(bytes, total)
}
#[cfg(test)]
pub fn unmount_error_for_test(
    unknown: bool,
    code: i32,
    message: &str,
) -> (Failure, unmount_receipt::NativeError) {
    api::unmount_error_for_test(unknown, code, message)
}
use super::daemon_owner::{self, Child};
use api::*;
use std::{
    ffi::CString,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    thread,
};
pub struct NativeMount {
    pub uri: String,
    pub device_key: Option<String>,
    pub retiring: bool,
}
pub struct ChallengeWait {
    pub serial: u64,
    pub answer: mpsc::Sender<AuthAnswer>,
}
type Volume = (usize, Obj, Option<UsbAddress>);
pub struct Native {
    pub api: Arc<Api>,
    pub output: Output,
    pub monitor: Obj,
    pub pull_root: Result<staging::Root, Failure>,
    pub bus_socket: PathBuf,
    pub volumes: Mutex<BTreeMap<String, Volume>>,
    pub mounts: Mutex<BTreeMap<Handle, NativeMount>>,
    pub endpoint: endpoint::Client,
    pub active_handles: Mutex<std::collections::BTreeSet<Handle>>,
    pub cancelled: Mutex<std::collections::BTreeSet<Handle>>,
    pub streams: native_stream::Streams,
    pub challenges: Mutex<BTreeMap<Handle, ChallengeWait>>,
    pub next_challenge: std::sync::atomic::AtomicU64,
    pub work: std::sync::atomic::AtomicUsize,
    pub mount_transition: std::sync::atomic::AtomicBool,
}
pub struct NativeOutput {
    event: Event,
    delivered: Option<mpsc::Sender<()>>,
}
pub fn admit_cancellation(
    active: &Mutex<std::collections::BTreeSet<Handle>>,
    cancelled: &Mutex<std::collections::BTreeSet<Handle>>,
    handle: &Handle,
    admit: impl FnOnce() -> Result<(), Failure>,
) -> Result<bool, Failure> {
    let active = active.lock().unwrap();
    if !active.contains(handle) {
        return Ok(false);
    }
    cancelled.lock().unwrap().insert(handle.clone());
    // Orders Cancel before worker completion/Forget while only performing nonblocking queue
    // admission under the active guard.
    admit()?;
    Ok(true)
}
impl NativeOutput {
    pub fn event(event: Event) -> Self {
        Self {
            event,
            delivered: None,
        }
    }
    pub fn write(self, stream: &mut UnixStream) -> Result<(), String> {
        wire::write_frame(stream, &self.event, None, &wire::FRAME_CLOCK)?;
        if let Some(delivered) = self.delivered {
            let _ = delivered.send(());
        }
        Ok(())
    }
}
#[derive(Clone)]
pub struct Output {
    sender: std::sync::mpsc::SyncSender<NativeOutput>,
    space: Arc<seeddesk_wait::Signal>,
}
pub struct OutputReceiver {
    receiver: Option<std::sync::mpsc::Receiver<NativeOutput>>,
    space: Arc<seeddesk_wait::Signal>,
}
pub fn output_channel(capacity: usize) -> (Output, OutputReceiver) {
    let (sender, receiver) = std::sync::mpsc::sync_channel(capacity);
    let space = Arc::new(seeddesk_wait::Signal::new());
    (
        Output {
            sender,
            space: Arc::clone(&space),
        },
        OutputReceiver {
            receiver: Some(receiver),
            space,
        },
    )
}
impl OutputReceiver {
    pub fn recv(&self) -> Result<NativeOutput, std::sync::mpsc::RecvError> {
        let packet = self.receiver.as_ref().unwrap().recv();
        self.space.notify();
        packet
    }
}
impl Drop for OutputReceiver {
    fn drop(&mut self) {
        // End the channel before waking senders so their next look sees it gone.
        drop(self.receiver.take());
        self.space.notify();
    }
}
impl Output {
    pub fn try_emit(&self, event: Event) -> bool {
        self.sender.try_send(NativeOutput::event(event)).is_ok()
    }
    pub fn terminal_within(
        &self,
        failure: Failure,
        component: Option<lifecycle::Component>,
        bound: &impl seeddesk_wait::Bound,
    ) -> bool {
        let attempt = || -> std::io::Result<bool> {
            let space = self.space.subscribe()?;
            let (delivered, receipt) = mpsc::sync_channel(1)?;
            let mut packet = NativeOutput {
                event: Event::failed(failure, component),
                delivered: Some(delivered),
            };
            loop {
                // Clear before looking: a receive between try_send and the wait
                // then remains readable, including when the receiver ends.
                space.clear()?;
                if bound.remaining().is_none() {
                    return Ok(false);
                }
                match self.sender.try_send(packet) {
                    Ok(()) => break,
                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return Ok(false),
                    Err(std::sync::mpsc::TrySendError::Full(pending)) => packet = pending,
                }
                if !seeddesk_wait::ready(&*space, seeddesk_wait::Interest::Readable, bound)? {
                    return Ok(false);
                }
            }
            Ok(matches!(receipt.recv_within(bound)?, Ok(Some(()))))
        };
        attempt().unwrap_or(false)
    }
}
pub fn output_writer(mut stream: UnixStream) -> Output {
    let (output, received) = output_channel(128);
    thread::spawn(move || {
        while let Ok(packet) = received.recv() {
            if packet.write(&mut stream).is_err() {
                std::process::exit(1);
            }
        }
    });
    output
}
pub fn terminal_receipt(
    output: &Output,
    failure: Failure,
    component: Option<lifecycle::Component>,
) -> bool {
    // Queue admission and frame acknowledgement share one total budget. If
    // either fails, service-side EOF/status remains explicit control loss.
    let bound = seeddesk_core::clock::Watchdog::named("gvfs.terminal_delivery")
        .within(std::time::Duration::from_secs(5));
    output.terminal_within(failure, component, &bound)
}
impl Native {
    pub fn emit(&self, event: Event) {
        // Progress is advisory; other events wait for queue capacity.
        if matches!(event, Event::Progress { .. }) {
            let _ = self.output.try_emit(event);
        } else if self.output.sender.send(NativeOutput::event(event)).is_err() {
            std::process::exit(1);
        }
    }
    fn fail_and_exit(&self, failure: Failure, component: lifecycle::Component) -> ! {
        terminal_receipt(&self.output, failure, Some(component));
        std::process::exit(1)
    }
    pub fn file(&self, object: &ObjectRef) -> Result<lease_registry::Lease, Failure> {
        object
            .validate()
            .map_err(|e| Failure::new(FailureKind::Unsupported, e))?;
        let mut lease = self
            .endpoint
            .registry
            .lock()
            .unwrap()
            .lease(&object.mount)?;
        if !object.relative_path.is_empty() {
            lease.base = format!(
                "{}/{}",
                lease.base.trim_end_matches('/'),
                object.relative_path
            );
        }
        Ok(lease)
    }
    pub fn retire(&self, handles: Vec<Handle>) {
        {
            let mut mounts = self.mounts.lock().unwrap();
            for handle in &handles {
                mounts.remove(handle);
            }
        }
        for handle in handles {
            self.emit(Event::Gone { handle });
        }
    }
    fn cancel(&self, handle: &Handle) {
        match admit_cancellation(&self.active_handles, &self.cancelled, handle, || {
            self.endpoint.cancel(handle.clone())
        }) {
            Ok(false) => return,
            Err(failure) => self.endpoint.fatal(failure),
            Ok(true) => {}
        }
        self.streams.cancel(handle);
        if let Some(c) = self.challenges.lock().unwrap().remove(handle) {
            let _ = c.answer.send(AuthAnswer::Cancel);
        }
    }
    fn command(self: &Arc<Self>, command: Command, sink: Option<OwnedFd>) {
        use std::sync::atomic::Ordering;
        match command {
            Command::Cancel { handle } => self.cancel(&handle),
            Command::Answer {
                handle,
                serial,
                answer,
            } => {
                let mut challenges = self.challenges.lock().unwrap();
                if challenges.get(&handle).is_some_and(|c| c.serial == serial) {
                    let c = challenges.remove(&handle).unwrap();
                    let _ = c.answer.send(answer);
                }
            }
            Command::Discover => discovery::schedule(Arc::clone(self)),
            command => {
                if self.work.fetch_add(1, Ordering::AcqRel) >= 12 {
                    self.work.fetch_sub(1, Ordering::AcqRel);
                    self.reject(command, busy());
                    return;
                }
                let active = match &command {
                    Command::Mount { handle, .. } | Command::Pull { handle, .. } => {
                        Some(handle.clone())
                    }
                    _ => None,
                };
                if let Some(handle) = &active {
                    self.active_handles.lock().unwrap().insert(handle.clone());
                }
                let native = Arc::clone(self);
                thread::spawn(move || {
                    native.execute(command, sink);
                    if let Some(handle) = active {
                        native.active_handles.lock().unwrap().remove(&handle);
                        native.cancelled.lock().unwrap().remove(&handle);
                        native.endpoint.forget(handle);
                    }
                    native.work.fetch_sub(1, Ordering::AcqRel);
                });
            }
        }
    }
    fn execute(self: &Arc<Self>, command: Command, sink: Option<OwnedFd>) {
        match command {
            Command::Mount {
                handle,
                device_key,
                transport,
                uri,
                interactive,
            } => mounts::mount(self, handle, device_key, transport, uri, interactive),
            Command::Unmount { ticket, handle } => mounts::unmount(self, ticket, handle),
            Command::Enumerate { ticket, object } => {
                let enumeration = transfer::enumerate(self, object, |entries| {
                    self.emit(Event::EnumeratedPart { ticket, entries });
                });
                self.emit(Event::Enumerated {
                    ticket,
                    enumeration,
                });
            }
            Command::Pull { handle, source, .. } => transfer::pull(self, handle, source, sink),
            Command::Change {
                ticket,
                object,
                change,
            } => {
                let failure = native_change::change(self, object, change);
                self.emit(Event::Changed { ticket, failure });
            }
            Command::Write {
                ticket,
                object,
                length,
            } => {
                let failure = native_change::write(self, object, length, sink);
                self.emit(Event::Changed { ticket, failure });
            }
            _ => {}
        }
    }
    fn reject(&self, command: Command, failure: Failure) {
        match command {
            Command::Mount { handle, .. } => self.emit(Event::MountFailed {
                handle,
                retained: false,
                failure,
            }),
            Command::Unmount { ticket, handle } => self.emit(Event::Unmounted {
                ticket,
                handle,
                failure: Some(failure),
                receipt: Some(unmount_receipt::NativeResult::at(
                    unmount_receipt::Boundary::NativeAdmissionRejected,
                )),
            }),
            Command::Enumerate { ticket, object } => self.emit(Event::Enumerated {
                ticket,
                enumeration: Enumeration {
                    object,
                    entries: Vec::new(),
                    cursor: None,
                    completeness: Completeness::Failed { failure },
                },
            }),
            Command::Pull { handle, .. } => self.emit(Event::Pulled {
                handle,
                bytes: 0,
                total: None,
                failure: Some(failure),
            }),
            Command::Change { ticket, .. } | Command::Write { ticket, .. } => {
                self.emit(Event::Changed {
                    ticket,
                    failure: Some(failure),
                })
            }
            _ => {}
        }
    }
}

pub fn run() -> anyhow::Result<()> {
    let (mut input, fuse) = lifecycle::native_descriptors()?;
    let pull_root = staging::Root::inherited(&[input.as_raw_fd(), fuse.as_raw_fd()]);
    let startup = setup(&mut input, &fuse);
    let (_bus, _daemon, _fuse, owner, tracker) = match startup {
        Ok(v) => v,
        Err(error) => {
            wire::write_frame(
                &mut input,
                &Event::failed(error.failure, error.component),
                None,
                &wire::FRAME_CLOCK,
            )
            .map_err(anyhow::Error::msg)?;
            return Ok(());
        }
    };
    drop(fuse);
    lifecycle::phase(&mut input, lifecycle::Phase::Libraries)?;
    let api = match Api::load() {
        Ok(api) => api,
        Err(failure) => {
            lifecycle::report(&mut input, failure)?;
            return Ok(());
        }
    };
    lifecycle::phase(&mut input, lifecycle::Phase::Monitor)?;
    let monitor = api
        // SAFETY: This isolated helper owns the inherited descriptors and every GLib object. Native callbacks retain their Arc/Box data until the registered callback or destructor consumes it.
        .owned(unsafe { (api.g_volume_monitor_get)() });
    let Some(monitor) = monitor else {
        lifecycle::report(
            &mut input,
            Failure::new(
                FailureKind::Io,
                "The native device monitor could not be created.",
            ),
        )?;
        return Ok(());
    };
    lifecycle::phase(&mut input, lifecycle::Phase::Discovery)?;
    let output = output_writer(input.try_clone()?);
    let (endpoint, endpoint_requests) = match tracker.client(output.clone()) {
        Ok(pair) => pair,
        Err(failure) => {
            terminal_receipt(&output, failure, None);
            return Ok(());
        }
    };
    let native = Arc::new(Native {
        api: Arc::clone(&api),
        output,
        monitor,
        pull_root,
        bus_socket: _bus.socket().to_owned(),
        volumes: Mutex::new(BTreeMap::new()),
        mounts: Mutex::new(BTreeMap::new()),
        endpoint,
        active_handles: Mutex::new(std::collections::BTreeSet::new()),
        cancelled: Mutex::new(std::collections::BTreeSet::new()),
        streams: native_stream::Streams::default(),
        challenges: Mutex::new(BTreeMap::new()),
        next_challenge: std::sync::atomic::AtomicU64::new(1),
        work: std::sync::atomic::AtomicUsize::new(0),
        mount_transition: std::sync::atomic::AtomicBool::new(false),
    });
    unsafe extern "C" fn child_ended(_pid: libc::pid_t, status: libc::c_int, data: Ptr) {
        // SAFETY: This isolated helper owns the inherited descriptors and every GLib object. Native callbacks retain their Arc/Box data until the registered callback or destructor consumes it.
        let (native, component) =
            *unsafe { Box::<(Arc<Native>, lifecycle::Component)>::from_raw(data.cast()) };
        native.fail_and_exit(component.failure(status), component);
    }
    // GLib owns these child-exit observations. Process exit hands all remaining
    // descendants to the isolated subreaper, which kills and reaps them.
    for (pid, component) in [
        (_bus.process_id(), lifecycle::Component::PrivateBus),
        (_daemon.0.id(), lifecycle::Component::GvfsDaemon),
        (_fuse.0.id(), lifecycle::Component::Projection),
    ] {
        // SAFETY: This isolated helper owns the inherited descriptors and every GLib object. Native callbacks retain their Arc/Box data until the registered callback or destructor consumes it.
        unsafe {
            (api.g_child_watch_add)(
                pid as libc::pid_t,
                child_ended,
                Box::into_raw(Box::new((Arc::clone(&native), component))) as Ptr,
            );
        }
    }
    // SAFETY: This isolated helper owns the inherited descriptors and every GLib object. Native callbacks retain their Arc/Box data until the registered callback or destructor consumes it.
    let loop_ = unsafe { (api.g_main_loop_new)(std::ptr::null_mut(), 0) } as usize;
    tracker.run(&native, endpoint_requests);
    discovery::connect(&native);
    discovery::refresh(&native);
    native.emit(Event::Ready { owner });
    let read_native = Arc::clone(&native);
    thread::spawn(move || {
        while let Ok((command, sink)) = wire::read_frame::<Command>(&mut input) {
            read_native.command(command, sink);
        }
        // The subreaper immediately retires every backend after this owner exits.
        std::process::exit(0);
    });
    // SAFETY: This isolated helper owns the inherited descriptors and every GLib object. Native callbacks retain their Arc/Box data until the registered callback or destructor consumes it.
    unsafe {
        (api.g_main_loop_run)(loop_ as Ptr);
    }
    Ok(())
}

fn setup(
    control: &mut UnixStream,
    fuse: &OwnedFd,
) -> Result<(crate::SessionBus, Child, Child, FuseOwner, tracker::Actor), daemon_owner::StartFailure>
{
    use seeddesk_core::{
        spawner::{ChildCommand, Program, Slot},
        system_executables::*,
    };
    use std::{
        fs,
        os::{fd::AsFd, unix::fs::MetadataExt},
        process::{Command, Stdio},
    };
    let missing = |_| {
        Failure::new(
            FailureKind::MissingPackage,
            "Install the distribution GVfs, FUSE, MTP and camera support packages.",
        )
    };
    lifecycle::phase(control, lifecycle::Phase::Packages).map_err(io_failure)?;
    let daemon_path = GVFS_DAEMON.resolve("GVfs daemon").map_err(missing)?;
    let fuse_path = GVFS_FUSE.resolve("GVfs file bridge").map_err(missing)?;
    GVFS_DBUS_MODULE
        .resolve_with_context("GVfs GIO module", |_| {
            "Install the distribution GVfs libraries.".into()
        })
        .map_err(missing)?;
    GVFS_REMOTE_VOLUME_MONITOR_MODULE
        .resolve_with_context("GVfs volume module", |_| {
            "Install the distribution GVfs libraries.".into()
        })
        .map_err(missing)?;
    let scratch = PathBuf::from(std::env::var_os("SEEDDESK_GVFS_SCRATCH").ok_or_else(stale)?);
    let config = scratch.join("bus.conf");
    seeddesk_atomic_file::write(
        &config,
        "<busconfig><include>/usr/share/dbus-1/session.conf</include><policy context=\"default\"><deny send_destination=\"org.gtk.vfs.UDisks2VolumeMonitor\"/><deny send_destination=\"org.gtk.vfs.AfcVolumeMonitor\"/><deny send_destination=\"org.gtk.vfs.GoaVolumeMonitor\"/></policy></busconfig>",
    )
    .map_err(io_failure)?;
    // This is a dedicated process, before any GLib initialization or worker.
    std::env::remove_var("GVFS_REMOTE_VOLUME_MONITOR_IGNORE");
    std::env::remove_var("GIO_USE_VOLUME_MONITOR");
    std::env::set_var("GIO_USE_VFS", "gvfs");
    std::env::remove_var("G_MESSAGES_DEBUG");
    lifecycle::phase(control, lifecycle::Phase::PrivateBus).map_err(io_failure)?;
    let bus = crate::SessionBus::start(Some(&config), None).map_err(io_failure)?;
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", bus.address());
    lifecycle::phase(control, lifecycle::Phase::Daemon).map_err(io_failure)?;
    let mut daemon_command = Command::new(daemon_path);
    daemon_command
        .arg("--no-fuse")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The projection finds the FUSE device at its slot and serves the mount
    // point that names it there.
    let fd = Slot::FUSE_DEVICE.number();
    let mount_point = crate::sshfs_helper::fuse_mount_point();
    let argument = mount_point.render().to_string_lossy().into_owned();
    let (daemon, (fuse_child, owner, tracker)) = daemon_owner::start(
        bus.socket(),
        &mut daemon_command,
        |connection, unique, bound| {
            let mut tracker = tracker::Actor::bootstrap(connection, unique, bound)?;
            lifecycle::phase(control, lifecycle::Phase::Projection).map_err(io_failure)?;
            let mut command = ChildCommand::new(Program::path(fuse_path));
            command
                .envs(std::env::vars_os())
                .arg(mount_point)
                .arg("-f")
                .env_remove("GVFS_DISABLE_FUSE")
                .inherit(fuse.as_fd(), Slot::FUSE_DEVICE);
            if let Ok(directory) = std::env::current_dir() {
                command.current_dir(directory);
            }
            let started = command.prepare().and_then(|mut prepared| {
                prepared
                    .command()
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                prepared.spawn()
            });
            let fuse_child = Child(started.map_err(|e| missing(e.into()))?);
            lifecycle::phase(control, lifecycle::Phase::Descriptor).map_err(io_failure)?;
            let metadata = fs::File::from(fuse.as_fd().try_clone_to_owned().map_err(io_failure)?)
                .metadata()
                .map_err(io_failure)?;
            if metadata.mode() & libc::S_IFMT != libc::S_IFCHR
                || libc::major(metadata.rdev()) != 10
                || libc::minor(metadata.rdev()) != 229
            {
                return Err(Failure::new(
                    FailureKind::Permission,
                    "The inherited descriptor is not the FUSE device.",
                ));
            }
            let pid = fuse_child.0.id();
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(io_failure)?;
            let start_ticks =
                seeddesk_core::session_control::process_start_ticks(&stat).map_err(|_| stale())?;
            let inherited = fs::metadata(format!("/proc/{pid}/fd/{fd}")).map_err(io_failure)?;
            if (inherited.dev(), inherited.ino(), inherited.rdev())
                != (metadata.dev(), metadata.ino(), metadata.rdev())
            {
                return Err(Failure::new(
                    FailureKind::Permission,
                    "The projection did not retain the inherited FUSE descriptor.",
                ));
            }
            let after = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(io_failure)?;
            if seeddesk_core::session_control::process_start_ticks(&after).ok() != Some(start_ticks)
            {
                return Err(stale());
            }
            let owner = FuseOwner {
                pid,
                start_ticks,
                descriptor: fd,
                device: metadata.dev(),
                inode: metadata.ino(),
                rdev: metadata.rdev(),
                argument,
            };
            tracker.register_fuse(bound)?;
            Ok((fuse_child, owner, tracker))
        },
    )?;
    Ok((bus, daemon, fuse_child, owner, tracker))
}
