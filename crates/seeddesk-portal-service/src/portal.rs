//! Generation-owned desktop-portal policy wire types and unprivileged media
//! helpers.
//!
//! The portal process speaks public D-Bus and turns approved raw frames into a
//! PipeWire node. It asks the desktop generation for every policy decision over
//! `desktop_service`; neither D-Bus nor PipeWire reaches the stable broker.

use std::{
    collections::{BTreeMap, VecDeque},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::Duration,
};

use anyhow::{bail, Context, Result};
#[cfg(test)]
use seeddesk_core::desktop_protocol::DesktopCaptureCursorMode;
use seeddesk_core::{desktop_protocol::DesktopCaptureSource, model::Rect};

pub use seeddesk_portal_contract::portal::*;

const PIPEWIRE_PATH: &str = "/usr/bin/pipewire";
const WIREPLUMBER_PATH: &str = "/usr/bin/wireplumber";
#[cfg(test)]
const GST_LAUNCH_PATH: &str = "/usr/bin/gst-launch-1.0";
const PW_DUMP_PATH: &str = "/usr/bin/pw-dump";
const PIPEWIRE_SOCKET: &str = "pipewire-0";
const PIPEWIRE_START_GRACE: Duration = Duration::from_secs(3);
// WirePlumber and the media producer start independently after the native
// socket exists.  Give that bounded handshake the same loaded-machine budget
// as the desktop's other private services.
const NODE_START_GRACE: Duration = Duration::from_secs(20);
const PIPEWIRE_SOCKET_READY: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.pipewire_socket");
const VIDEO_NODE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.pipewire_video_node");
const HELPER_OUTPUT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.portal_helper_output");
const MAX_PIPEWIRE_DUMP_BYTES: usize = 512 * 1024;
const SCREENSHOT_DIRECTORY: &str = "seeddesk-screenshots";

const PRIVATE_PIPEWIRE_CONFIGURATION: &str = r#"context.properties = {
    core.daemon = true
    core.name = pipewire-0
    support.dbus = false
    link.max-buffers = 8
    mem.allow-mlock = false
    mem.warn-mlock = false
}
context.spa-libs = { support.* = support/libspa-support }
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-access }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-link-factory }
]
context.objects = [
    { factory = spa-node-factory args = {
        factory.name = support.node.driver
        node.name = Dummy-Driver
        priority.driver = 20000
    } }
]
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipeWireNode {
    pub id: u32,
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    pub frames_per_second: u32,
}

/// Isolated PipeWire graph: only preconnected client sockets are handed out after unlinking the
/// filesystem socket, so the app sees only approved sources and no mic, camera, or unrelated nodes.
pub struct PipeWireStream {
    daemon: Child,
    session_manager: Child,
    producers: Vec<PipeWireProducer>,
    remotes: VecDeque<OwnedFd>,
    _runtime: tempfile::TempDir,
    _parent_release: PipeWireParentRelease,
    pub nodes: Vec<PipeWireNode>,
}

struct PipeWireParentState {
    released: Mutex<bool>,
    wake: Condvar,
}

/// Keeps the spawning thread alive until retirement because Linux fires PR_SET_PDEATHSIG on thread
/// exit, not process exit.
pub struct PipeWireParentLease {
    state: Arc<PipeWireParentState>,
}

struct PipeWireParentRelease {
    state: Arc<PipeWireParentState>,
}

impl PipeWireParentLease {
    pub fn wait(self) {
        let mut released = self
            .state
            .released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*released {
            released = self
                .state
                .wake
                .wait(released)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Drop for PipeWireParentRelease {
    fn drop(&mut self) {
        {
            let mut released = self
                .state
                .released
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *released = true;
        }
        self.state.wake.notify_all();
    }
}

fn pipewire_parent_lease() -> (PipeWireParentLease, PipeWireParentRelease) {
    let state = Arc::new(PipeWireParentState {
        released: Mutex::new(false),
        wake: Condvar::new(),
    });
    (
        PipeWireParentLease {
            state: state.clone(),
        },
        PipeWireParentRelease { state },
    )
}

/// A producer owns its exact frame pipe. There is no shared frame queue:
/// each helper retains only its latest complete frame and bounded link buffers.
struct PipeWireProducer {
    process: Child,
    /// A duplicate read end observes broker revocation without consuming frames.
    broker_frames: OwnedFd,
    capture: u64,
    width: u32,
    height: u32,
    frames_per_second: u32,
}

impl Drop for PipeWireProducer {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// One private graph while approved producers are being installed. All nodes
/// must negotiate before a remote for the graph can escape to the caller.
pub struct PendingPipeWireStream {
    daemon: Option<Child>,
    session_manager: Option<Child>,
    producers: Vec<PipeWireProducer>,
    runtime: Option<tempfile::TempDir>,
    socket: PathBuf,
    policy: seeddesk_core::host_software::WirePlumberPolicy,
}

impl PendingPipeWireStream {
    /// Adds one exact approved source to this graph, never a separate remote.
    pub fn add_stream(
        &mut self,
        capture: u64,
        width: u32,
        height: u32,
        frames_per_second: u32,
    ) -> Result<OwnedFd> {
        if self
            .producers
            .iter()
            .any(|producer| producer.capture == capture)
        {
            bail!("the approved capture already has a PipeWire producer");
        }
        validate_pipewire_format(width, height, frames_per_second)?;
        let runtime = self.runtime.as_ref().expect("pending PipeWire runtime");
        let (producer, output) =
            spawn_pipewire_producer(runtime.path(), capture, width, height, frames_per_second)?;
        self.producers.push(producer);
        Ok(output)
    }

    pub fn finish(self) -> Result<(PipeWireStream, PipeWireParentLease)> {
        self.finish_cancellable(&AtomicBool::new(false))
    }

    pub fn finish_cancellable(
        mut self,
        cancelled: &AtomicBool,
    ) -> Result<(PipeWireStream, PipeWireParentLease)> {
        if self.producers.is_empty() {
            bail!("the approved PipeWire graph contains no sources");
        }
        let runtime = self.runtime.as_ref().expect("pending PipeWire runtime");
        let names = self
            .producers
            .iter()
            .map(|producer| format!("seeddesk-capture-{}", producer.capture))
            .collect::<Vec<_>>();
        let identities = discover_nodes(
            runtime.path(),
            &names,
            self.policy,
            cancelled,
            &mut self.producers,
        )?;
        let nodes = self
            .producers
            .iter()
            .zip(identities)
            .map(|(producer, (id, serial))| PipeWireNode {
                id,
                serial,
                width: producer.width,
                height: producer.height,
                frames_per_second: producer.frames_per_second,
            })
            .collect();
        let mut remotes = VecDeque::with_capacity(MAX_PIPEWIRE_REMOTES);
        for _ in 0..MAX_PIPEWIRE_REMOTES {
            let remote =
                UnixStream::connect(&self.socket).context("preconnect approved PipeWire remote")?;
            remotes.push_back(OwnedFd::from(remote));
        }
        fs::remove_file(&self.socket).context("hide private PipeWire socket after approval")?;
        let (parent_lease, parent_release) = pipewire_parent_lease();
        Ok((
            PipeWireStream {
                daemon: self.daemon.take().expect("pending PipeWire daemon"),
                session_manager: self
                    .session_manager
                    .take()
                    .expect("pending PipeWire session manager"),
                producers: std::mem::take(&mut self.producers),
                remotes,
                _runtime: self.runtime.take().expect("pending PipeWire runtime"),
                _parent_release: parent_release,
                nodes,
            },
            parent_lease,
        ))
    }
}

impl Drop for PendingPipeWireStream {
    fn drop(&mut self) {
        for producer in &mut self.producers {
            let _ = producer.process.kill();
        }
        self.producers.clear();
        if let Some(session_manager) = self.session_manager.as_mut() {
            let _ = session_manager.kill();
            let _ = session_manager.wait();
        }
        if let Some(daemon) = self.daemon.as_mut() {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
    }
}

impl PipeWireStream {
    pub fn take_remote(&mut self) -> Result<OwnedFd> {
        self.remotes
            .pop_front()
            .context("the bounded PipeWire remote connection pool is exhausted")
    }

    /// Returns the content-free reason this media graph ended, or `None` if live; logged to the
    /// journal on close because each cause pinpoints a different graph component with no other
    /// record.
    pub fn end_cause(&mut self) -> Option<String> {
        if self
            .producers
            .iter()
            .any(|producer| broker_frame_writer_closed(&producer.broker_frames))
        {
            return Some("broker_frames_closed".to_owned());
        }
        // A wait error means the helper's process identity can no longer be
        // accounted for. Treat it as loss rather than leaving a portal session
        // and indicator alive indefinitely on an unknowable media graph.
        let ended = |name: &str, child: &mut Child| match child.try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => Some(format!("{name}_exited status={status}")),
            Err(_) => Some(format!("{name}_unaccountable")),
        };
        ended("daemon", &mut self.daemon)
            .or_else(|| ended("session_manager", &mut self.session_manager))
            .or_else(|| {
                self.producers
                    .iter_mut()
                    .find_map(|producer| ended("producer", &mut producer.process))
            })
    }
}

impl Drop for PipeWireStream {
    fn drop(&mut self) {
        for producer in &mut self.producers {
            let _ = producer.process.kill();
        }
        let _ = self.session_manager.kill();
        let _ = self.daemon.kill();
        self.producers.clear();
        let _ = self.session_manager.wait();
        let _ = self.daemon.wait();
    }
}

fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut descriptors = [-1; 2];
    // SAFETY: `descriptors` has room for both results, which become owned
    // immediately when pipe2 succeeds.
    if unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2 returned two new descriptors owned by this process.
    Ok(unsafe {
        (
            OwnedFd::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    })
}

fn duplicate_descriptor(descriptor: &OwnedFd) -> io::Result<OwnedFd> {
    let duplicate = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_DUPFD_CLOEXEC returned a new descriptor owned by this process.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}

/// Detects writer hangup via a duplicate read fd without consuming frames, since a producer blocked
/// in PipeWire may ignore stdin EOF.
fn broker_frame_writer_closed(input: &OwnedFd) -> bool {
    let mut watched = [libc::pollfd {
        fd: input.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    loop {
        // SAFETY: one descriptor `input` owns for the duration of this call;
        // the zero timeout only inspects its current readiness.
        let result = unsafe { libc::poll(watched.as_mut_ptr(), 1, 0) };
        if result >= 0 {
            return result == 1
                && watched[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return true;
        }
    }
}

fn die_with_parent(command: &mut Command) {
    // SAFETY: pre_exec is restricted to async-signal-safe libc operations. No
    // allocation, lock, or Rust runtime service occurs in the child closure.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() == 1 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "portal parent ended before helper exec",
                ));
            }
            Ok(())
        });
    }
}

fn pipewire_environment(command: &mut Command, runtime: &Path) {
    // The private unit-test graph carries only fixture pixels. Keep helper
    // startup failures visible in its test output instead of hiding the cause
    // behind a later node-discovery timeout.
    #[cfg(test)]
    command.stderr(Stdio::inherit());
    command
        .env_clear()
        .env("HOME", "/")
        .env("LANG", "C.UTF-8")
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_STATE_HOME", runtime)
        .env("PIPEWIRE_RUNTIME_DIR", runtime)
        .env("PIPEWIRE_REMOTE", PIPEWIRE_SOCKET);
}

/// Where a capture's media helpers leave their diagnostic output, below the
/// application's own runtime directory, so it outlives the capture's private
/// graph and goes with the launch.
const HELPER_LOG_DIRECTORY: &str = "seeddesk-portal-media";
/// Each helper's current log rotates to `.1` at this size, so a long capture
/// keeps its latest output and never more than twice this per helper.
const MAX_HELPER_LOG_BYTES: u64 = 1024 * 1024;
const RETAINED_HELPER_LOG_CAPTURES: u64 = 3;

/// The debug output each media helper writes to its retained log: a stream
/// that stops delivering has no other record.
fn helper_debug_environment(helper: &str) -> &'static [(&'static str, &'static str)] {
    match helper {
        "session-manager" => &[("WIREPLUMBER_DEBUG", "3"), ("PIPEWIRE_DEBUG", "3")],
        _ => &[("PIPEWIRE_DEBUG", "3")],
    }
}

/// Relays helper stderr to `<base>/seeddesk-portal-media/capture-<capture>-<helper>.log` with
/// rotation; best-effort so log setup failure never aborts a capture.
fn helper_log(base: &Path, capture: u64, helper: &str) -> Stdio {
    let directory = base.join(HELPER_LOG_DIRECTORY);
    let prepared = match fs::create_dir(&directory) {
        Ok(()) => fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).is_ok(),
        Err(error) => error.kind() == io::ErrorKind::AlreadyExists,
    };
    let owned = directory.symlink_metadata().is_ok_and(|metadata| {
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == unsafe { libc::getuid() }
    });
    if !prepared || !owned {
        return Stdio::null();
    }
    prune_helper_logs(&directory, capture);
    let Ok((read, write)) = pipe() else {
        return Stdio::null();
    };
    let path = directory.join(format!("capture-{capture}-{helper}.log"));
    if spawn_helper_log_relay(read, path, MAX_HELPER_LOG_BYTES).is_err() {
        return Stdio::null();
    }
    Stdio::from(write)
}

fn prune_helper_logs(directory: &Path, capture: u64) {
    let oldest = capture.saturating_sub(RETAINED_HELPER_LOG_CAPTURES);
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(number) = name
            .to_str()
            .and_then(|name| name.strip_prefix("capture-"))
            .and_then(|rest| rest.split('-').next())
            .and_then(|number| number.parse::<u64>().ok())
        else {
            continue;
        };
        if number < oldest {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn spawn_helper_log_relay(
    read: OwnedFd,
    path: PathBuf,
    maximum: u64,
) -> io::Result<thread::JoinHandle<()>> {
    let open = |path: &Path| {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
    };
    let mut log = open(&path)?;
    thread::Builder::new()
        .name("portal-helper-log".to_owned())
        .spawn(move || {
            use std::io::Write;
            let mut input = File::from(read);
            let rotated = path.with_extension("log.1");
            let mut written = 0_u64;
            let mut chunk = [0_u8; 8192];
            loop {
                let read = match input.read(&mut chunk) {
                    Ok(0) => return,
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                };
                let mut pending = &chunk[..read];
                while !pending.is_empty() {
                    if written >= maximum {
                        if fs::rename(&path, &rotated).is_err() {
                            return;
                        }
                        match open(&path) {
                            Ok(file) => log = file,
                            Err(_) => return,
                        }
                        written = 0;
                    }
                    let room = usize::try_from(maximum - written).unwrap_or(usize::MAX);
                    let (now, later) = pending.split_at(room.min(pending.len()));
                    if log.write_all(now).is_err() {
                        return;
                    }
                    written += now.len() as u64;
                    pending = later;
                }
            }
        })
}

fn wait_for_socket(child: &mut Child, socket: &Path) -> Result<()> {
    let deadline = PIPEWIRE_SOCKET_READY.deadline(PIPEWIRE_START_GRACE);
    let appeared = seeddesk_wait::Changes::of(
        socket
            .parent()
            .context("PipeWire socket has no directory")?,
    )
    .context("watch for the private PipeWire socket")?;
    let exit =
        seeddesk_wait::Process::of_child(child).context("pin the private PipeWire daemon")?;
    loop {
        if socket
            .symlink_metadata()
            .is_ok_and(|metadata| std::os::unix::fs::FileTypeExt::is_socket(&metadata.file_type()))
        {
            return Ok(());
        }
        if let Some(status) = child
            .try_wait()
            .context("inspect private PipeWire daemon")?
        {
            bail!("private PipeWire daemon exited before its socket was ready: {status}");
        }
        if PIPEWIRE_SOCKET_READY.expired(deadline) {
            bail!("private PipeWire daemon did not publish its socket in time");
        }
        seeddesk_wait::first_ready(
            &[
                (
                    std::os::fd::AsFd::as_fd(&appeared),
                    seeddesk_wait::Interest::Readable,
                ),
                (
                    std::os::fd::AsFd::as_fd(&exit),
                    seeddesk_wait::Interest::Readable,
                ),
            ],
            &PIPEWIRE_SOCKET_READY.until(deadline),
        )
        .context("wait for the private PipeWire socket")?;
        appeared
            .forget()
            .context("watch for the private PipeWire socket")?;
    }
}

#[cfg(test)]
fn node_from_dump(bytes: &[u8], name: &str) -> Option<(u32, u64)> {
    nodes_from_dump(bytes, &[name.to_owned()])?
        .into_iter()
        .next()
}

fn nodes_from_dump(bytes: &[u8], names: &[String]) -> Option<Vec<(u32, u64)>> {
    let objects = serde_json::from_slice::<Vec<serde_json::Value>>(bytes).ok()?;
    let nodes = objects
        .iter()
        .filter_map(|object| {
            let properties = object.get("info")?.get("props")?;
            if object.get("type")?.as_str()? != "PipeWire:Interface:Node"
                || properties.get("media.class")?.as_str()? != "Video/Source"
            {
                return None;
            }
            Some((
                properties.get("node.name")?.as_str()?,
                (
                    u32::try_from(object.get("id")?.as_u64()?).ok()?,
                    properties.get("object.serial")?.as_u64()?,
                ),
            ))
        })
        .collect::<BTreeMap<_, _>>();
    names
        .iter()
        .map(|name| nodes.get(name.as_str()).copied())
        .collect()
}

fn policy_manager_from_dump(
    bytes: &[u8],
    policy: seeddesk_core::host_software::WirePlumberPolicy,
) -> bool {
    // Exact names set by the installed policy recipe, independent of distro:
    // https://raw.githubusercontent.com/PipeWire/wireplumber/0.4.17/src/config/policy.conf
    // https://raw.githubusercontent.com/PipeWire/wireplumber/0.5.18/src/main.c
    let expected = match policy {
        seeddesk_core::host_software::WirePlumberPolicy::Legacy => "WirePlumber Policy",
        seeddesk_core::host_software::WirePlumberPolicy::Profile => "WirePlumber (policy)",
    };
    serde_json::from_slice::<Vec<serde_json::Value>>(bytes)
        .ok()
        .is_some_and(|objects| {
            objects.into_iter().any(|object| {
                object.get("type").and_then(serde_json::Value::as_str)
                    == Some("PipeWire:Interface:Client")
                    && object
                        .get("info")
                        .and_then(|info| info.get("props"))
                        .and_then(|properties| properties.get("application.name"))
                        .and_then(serde_json::Value::as_str)
                        == Some(expected)
            })
        })
}

fn discover_nodes(
    runtime: &Path,
    names: &[String],
    policy: seeddesk_core::host_software::WirePlumberPolicy,
    cancelled: &AtomicBool,
    producers: &mut [PipeWireProducer],
) -> Result<Vec<(u32, u64)>> {
    // Inspection grows with the approved graph, not an implicit source quota.
    let maximum = MAX_PIPEWIRE_DUMP_BYTES
        .checked_mul(names.len().max(1))
        .context("approved graph inspection cannot be represented by this process")?;
    let deadline = VIDEO_NODE.deadline(NODE_START_GRACE);
    let mut readiness = (false, false);
    loop {
        if cancelled.load(Ordering::Acquire) {
            bail!("the approved PipeWire graph was cancelled");
        }
        if producers.iter_mut().any(|producer| {
            broker_frame_writer_closed(&producer.broker_frames)
                || !matches!(producer.process.try_wait(), Ok(None))
        }) {
            bail!("an approved source ended before its PipeWire graph was ready");
        }
        let mut command = Command::new(PW_DUMP_PATH);
        command.arg("-N").stdin(Stdio::null()).stderr(Stdio::null());
        pipewire_environment(&mut command, runtime);
        die_with_parent(&mut command);
        if let Some(output) =
            bounded_command_output(&mut command, PORTAL_TRANSPORT_TIMEOUT, maximum)?
        {
            let manager = policy_manager_from_dump(&output, policy);
            let node = nodes_from_dump(&output, names);
            readiness = (manager, node.is_some());
            if manager {
                if let Some(node) = node {
                    return Ok(node);
                }
            }
        }
        if VIDEO_NODE.expired(deadline) {
            bail!("approved PipeWire video node did not become available in time: policy_ready={}, video_ready={}", readiness.0, readiness.1);
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt PipeWire's graph is seen only by dumping it again; nothing it offers here
        // announces a node appearing
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
            VIDEO_NODE
                .remaining(deadline)
                .min(Duration::from_millis(20)),
        ));
    }
}

/// Runs one fixed helper with a bounded output and deadline. `Command::output`
/// has neither: a wedged helper could hold the activated portal forever and a
/// malformed private graph could make it allocate before its size was checked.
pub fn bounded_command_output(
    command: &mut Command,
    timeout: Duration,
    maximum: usize,
) -> Result<Option<Vec<u8>>> {
    command.stdout(Stdio::piped());
    let mut child = command.spawn().context("start bounded portal helper")?;
    let mut stdout = child.stdout.take().context("portal helper has no stdout")?;
    let flags = unsafe {
        // SAFETY: F_GETFL reads status flags from the child's live stdout.
        libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL)
    };
    if flags < 0
        || unsafe {
            // SAFETY: F_SETFL updates only the status flags just read.
            libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK)
        } < 0
    {
        let error = io::Error::last_os_error();
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("bound portal helper output");
    }
    let deadline = HELPER_OUTPUT.deadline(timeout);
    let mut output = Vec::new();
    loop {
        let mut chunk = [0_u8; 8192];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    if output.len().saturating_add(read) > maximum {
                        let _ = child.kill();
                        let _ = child.wait();
                        bail!("private PipeWire graph exceeds its inspection bound");
                    }
                    output.extend_from_slice(&chunk[..read]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error).context("read bounded portal helper output");
                }
            }
        }
        if let Some(status) = child.try_wait().context("inspect bounded portal helper")? {
            // A descendant may still hold the non-blocking stdout pipe open after the child exits,
            // so drain until EOF instead of calling read_to_end.
            loop {
                let mut chunk = [0_u8; 8192];
                match stdout.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        if output.len().saturating_add(read) > maximum {
                            bail!("private PipeWire graph exceeds its inspection bound");
                        }
                        output.extend_from_slice(&chunk[..read]);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        if HELPER_OUTPUT.expired(deadline) {
                            bail!("portal helper output remained open past its execution deadline");
                        }
                        seeddesk_wait::ready(
                            &stdout,
                            seeddesk_wait::Interest::Readable,
                            &HELPER_OUTPUT.until(deadline),
                        )
                        .context("finish bounded portal helper output")?;
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        return Err(error).context("finish bounded portal helper output");
                    }
                }
            }
            return Ok(status.success().then_some(output));
        }
        if HELPER_OUTPUT.expired(deadline) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("portal helper exceeded its execution deadline");
        }
        let exit = seeddesk_wait::Process::of_child(&child).context("pin the portal helper")?;
        seeddesk_wait::first_ready(
            &[
                (
                    std::os::fd::AsFd::as_fd(&stdout),
                    seeddesk_wait::Interest::Readable,
                ),
                (
                    std::os::fd::AsFd::as_fd(&exit),
                    seeddesk_wait::Interest::Readable,
                ),
            ],
            &HELPER_OUTPUT.until(deadline),
        )
        .context("wait for the portal helper")?;
    }
}

/// Creates one isolated negotiated PipeWire video source and answers with its
/// transport plus the descriptor the broker writes top-down RGBA frames into.
pub fn start_pipewire(
    capture: u64,
    width: u32,
    height: u32,
    frames_per_second: u32,
) -> Result<(PendingPipeWireStream, OwnedFd)> {
    let base = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .context("the activated portal has no application runtime directory")?,
    );
    start_pipewire_in(&base, capture, width, height, frames_per_second)
}

fn start_pipewire_in(
    base: &Path,
    capture: u64,
    width: u32,
    height: u32,
    frames_per_second: u32,
) -> Result<(PendingPipeWireStream, OwnedFd)> {
    validate_pipewire_format(width, height, frames_per_second)?;
    let mut pending = start_pipewire_graph_in(base, capture)?;
    let output = pending.add_stream(capture, width, height, frames_per_second)?;
    Ok((pending, output))
}

fn validate_pipewire_format(width: u32, height: u32, frames_per_second: u32) -> Result<()> {
    if width == 0 || height == 0 || frames_per_second == 0 {
        bail!("PipeWire stream has an invalid fixed video shape or rate");
    }
    u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .and_then(|bytes| i32::try_from(bytes).ok())
        .context("PipeWire RGBA frame exceeds the native buffer representation")?;
    Ok(())
}

pub fn start_pipewire_graph(capture: u64) -> Result<PendingPipeWireStream> {
    let base = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .context("the activated portal has no application runtime directory")?,
    );
    start_pipewire_graph_in(&base, capture)
}

fn start_pipewire_graph_in(base: &Path, capture: u64) -> Result<PendingPipeWireStream> {
    let base_metadata = base
        .symlink_metadata()
        .context("inspect application runtime directory for PipeWire")?;
    // Keep the short-lived socket inside this per-launch private directory, never the user's shared
    // runtime dir, so only the handed-out remote FD acts as the capability.
    if !base_metadata.is_dir()
        || base_metadata.file_type().is_symlink()
        || base_metadata.uid() != unsafe { libc::getuid() }
        || base_metadata.mode() & 0o077 != 0
    {
        bail!("application runtime directory is not a private real directory");
    }
    let runtime = tempfile::Builder::new()
        .prefix("portal-pipewire-")
        .tempdir_in(base)
        .with_context(|| format!("prepare private PipeWire runtime below {}", base.display()))?;
    fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700))
        .context("restrict private PipeWire runtime")?;
    let configuration = runtime.path().join("seeddesk-pipewire.conf");
    seeddesk_atomic_file::write(&configuration, PRIVATE_PIPEWIRE_CONFIGURATION)
        .context("write private PipeWire configuration")?;

    let mut version_command = Command::new(WIREPLUMBER_PATH);
    version_command
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    pipewire_environment(&mut version_command, runtime.path());
    let version = bounded_command_output(&mut version_command, Duration::from_secs(5), 4096)?
        .context("WirePlumber could not report its installed version")?;
    let policy = seeddesk_core::host_software::WirePlumberPolicy::from_version_output(
        std::str::from_utf8(&version).context("read installed WirePlumber version")?,
    )?;
    let policy_configuration = policy.verified_configuration()?;

    let mut session_manager_command = Command::new(WIREPLUMBER_PATH);
    session_manager_command
        .args(policy.arguments())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(helper_log(base, capture, "session-manager"));
    pipewire_environment(&mut session_manager_command, runtime.path());
    policy_configuration.configure_command(
        &mut session_manager_command,
        &runtime.path().join("wireplumber-configuration"),
    )?;
    session_manager_command.envs(helper_debug_environment("session-manager").iter().copied());
    die_with_parent(&mut session_manager_command);

    let mut daemon_command = Command::new(PIPEWIRE_PATH);
    daemon_command
        .arg("-c")
        .arg(&configuration)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(helper_log(base, capture, "daemon"));
    pipewire_environment(&mut daemon_command, runtime.path());
    daemon_command.envs(helper_debug_environment("daemon").iter().copied());
    die_with_parent(&mut daemon_command);
    let mut daemon = daemon_command
        .spawn()
        .context("start private PipeWire daemon")?;
    let socket = runtime.path().join(PIPEWIRE_SOCKET);
    if let Err(error) = wait_for_socket(&mut daemon, &socket) {
        let _ = daemon.kill();
        let _ = daemon.wait();
        return Err(error);
    }

    let session_manager = match session_manager_command.spawn() {
        Ok(session_manager) => session_manager,
        Err(error) => {
            let _ = daemon.kill();
            let _ = daemon.wait();
            return Err(error).context("start private PipeWire session manager");
        }
    };

    Ok(PendingPipeWireStream {
        daemon: Some(daemon),
        session_manager: Some(session_manager),
        producers: Vec::new(),
        runtime: Some(runtime),
        socket,
        policy,
    })
}

fn spawn_pipewire_producer(
    runtime: &Path,
    capture: u64,
    width: u32,
    height: u32,
    frames_per_second: u32,
) -> Result<(PipeWireProducer, OwnedFd)> {
    let base = runtime
        .parent()
        .context("private PipeWire runtime has no parent")?;
    let (producer_input, broker_output) = pipe().context("create bounded capture producer pipe")?;
    let broker_frames =
        duplicate_descriptor(&producer_input).context("duplicate capture producer input")?;
    // Invoke via /proc/self/exe because hot reload may have unlinked the original binary path.
    let mut producer_command = Command::new("/proc/self/exe");
    #[cfg(not(test))]
    producer_command
        .arg(crate::portal_media::PRODUCER_ARGUMENT)
        .args(
            [
                capture,
                u64::from(width),
                u64::from(height),
                u64::from(frames_per_second),
            ]
            .map(|value| value.to_string()),
        );
    #[cfg(test)]
    producer_command.args(["--exact", "portal_media::tests::producer_child"]);
    producer_command
        .stdin(Stdio::from(File::from(producer_input)))
        .stdout(Stdio::null())
        .stderr(helper_log(base, capture, "producer"));
    pipewire_environment(&mut producer_command, runtime);
    producer_command.envs(helper_debug_environment("producer").iter().copied());
    #[cfg(test)]
    producer_command.env(
        crate::portal_media::TEST_PRODUCER_ENVIRONMENT,
        format!("{capture} {width} {height} {frames_per_second}"),
    );
    die_with_parent(&mut producer_command);
    let producer = producer_command
        .spawn()
        .context("start PipeWire video producer")?;
    Ok((
        PipeWireProducer {
            process: producer,
            broker_frames,
            capture,
            width,
            height,
            frames_per_second,
        },
        broker_output,
    ))
}

/// Creates a PNG destination in the app's runtime dir; the broker writes via the FD while the URI
/// names the same inode in the app's namespace for the launch's lifetime.
pub fn create_screenshot_destination() -> Result<(OwnedFd, String, PathBuf)> {
    let runtime = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .context("the activated portal has no application runtime directory")?,
    );
    create_screenshot_destination_in(&runtime)
}

/// A private image which the helper must read after the broker writes it.
/// The descriptor stays inside the helper and broker; no URI is exported.
pub fn create_image_readback_destination() -> Result<(OwnedFd, PathBuf)> {
    let runtime = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .context("the activated portal has no application runtime directory")?,
    );
    create_image_readback_destination_in(&runtime)
}

pub fn create_image_readback_destination_in(runtime: &Path) -> Result<(OwnedFd, PathBuf)> {
    let (descriptor, _uri, path) = create_screenshot_file_in(runtime, true)?;
    Ok((descriptor, path))
}

fn create_screenshot_destination_in(runtime: &Path) -> Result<(OwnedFd, String, PathBuf)> {
    create_screenshot_file_in(runtime, false)
}

fn create_screenshot_file_in(runtime: &Path, readback: bool) -> Result<(OwnedFd, String, PathBuf)> {
    let directory = runtime.join(SCREENSHOT_DIRECTORY);
    match fs::create_dir(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("prepare screenshot runtime directory"),
    }
    let directory_fd = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&directory)
        .context("open real screenshot runtime directory")?;
    if unsafe {
        // SAFETY: fchmod applies an exact mode to this already-open directory.
        libc::fchmod(directory_fd.as_raw_fd(), 0o700)
    } != 0
    {
        return Err(io::Error::last_os_error()).context("restrict screenshot runtime directory");
    }
    for _ in 0..32 {
        let name = format!("{}.png", uuid::Uuid::new_v4().simple());
        let c_name = CString::new(name.as_bytes()).expect("generated screenshot name has no NUL");
        let raw = unsafe {
            // SAFETY: `directory_fd` pins a real no-follow directory and the
            // generated single-component name is NUL terminated. O_EXCL and
            // O_NOFOLLOW prevent replacement or symlink traversal.
            libc::openat(
                directory_fd.as_raw_fd(),
                c_name.as_ptr(),
                (if readback {
                    libc::O_RDWR
                } else {
                    libc::O_WRONLY
                }) | libc::O_CREAT
                    | libc::O_EXCL
                    | libc::O_CLOEXEC
                    | libc::O_NOFOLLOW,
                0o600,
            )
        };
        if raw >= 0 {
            let path = directory.join(name);
            let uri = format!("file://{}", percent_encoded_path(&path));
            return Ok((
                unsafe {
                    // SAFETY: openat returned this new descriptor and its
                    // ownership has not been transferred elsewhere.
                    OwnedFd::from_raw_fd(raw)
                },
                uri,
                path,
            ));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error).context("create screenshot destination");
        }
    }
    bail!("could not allocate a unique screenshot destination")
}

/// Verifies the URI path still resolves to the exact regular-file inode opened before writing;
/// cancels the reply if the same-UID app raced a rename in its runtime dir.
pub fn screenshot_path_matches(path: &Path, descriptor: &OwnedFd) -> bool {
    let Ok(path_metadata) = path.symlink_metadata() else {
        return false;
    };
    // descriptor-path: in-process this process reads the file its own descriptor holds
    let Ok(fd_metadata) = fs::metadata(format!("/proc/self/fd/{}", descriptor.as_raw_fd())) else {
        return false;
    };
    path_metadata.file_type().is_file()
        && path_metadata.dev() == fd_metadata.dev()
        && path_metadata.ino() == fd_metadata.ino()
}

fn percent_encoded_path(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut encoded = String::new();
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            encoded.push(char::from(*byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub fn monitor_source(display: String, region: Rect) -> DesktopCaptureSource {
    DesktopCaptureSource::Monitor { display, region }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::spawner::{ChildCommand, ChildValue, Program, Slot};
    use std::{
        io::Write,
        os::fd::{AsFd, AsRawFd},
        process::Command,
    };

    fn pipewire_consumer(remote: &OwnedFd) -> ChildCommand<'_> {
        let mut command = ChildCommand::new(Program::path(GST_LAUNCH_PATH));
        command
            .envs(std::env::vars_os())
            .current_dir(std::env::current_dir().unwrap())
            .inherit(remote.as_fd(), Slot::PIPEWIRE_REMOTE);
        command
    }

    // A stream retains a read alias to observe broker hangup. Producer death
    // therefore cannot close every reader, and a blocking fixture write would
    // outlive its deadline once that unconsumed pipe fills.
    fn write_renderer_frame(
        destination: &mut File,
        mut frame: &[u8],
        bound: &impl seeddesk_wait::Bound,
    ) -> io::Result<()> {
        let fd = destination.as_raw_fd();
        // SAFETY: this fixture owns the sole frame writer; only its file status
        // flags are changed, with existing flags retained.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        while !frame.is_empty() {
            if bound.remaining().is_none() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match destination.write(frame) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(written) => frame = &frame[written..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if !seeddesk_wait::ready(
                        &*destination,
                        seeddesk_wait::Interest::Writable,
                        bound,
                    )? {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    #[test]
    fn a_retained_reader_cannot_make_the_fixture_write_outlive_its_bound() {
        let (producer, writer) = pipe().unwrap();
        let monitor = duplicate_descriptor(&producer).unwrap();
        drop(producer);
        let mut writer = File::from(writer);
        // SAFETY: query only this owned pipe; its actual capacity avoids page-
        // size or kernel-default assumptions in the deterministic fixture.
        let capacity = unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_GETPIPE_SZ) };
        assert!(capacity > 0);
        // Allow the partial write and the following full-pipe write attempt,
        // then expire. None ends a Bound; repeatedly returning Some(0) would
        // poll forever. These steps advance independently of wall time.
        let steps = std::cell::Cell::new(2_u8);
        let bound = || {
            let remaining = steps.get();
            steps.set(remaining.saturating_sub(1));
            (remaining > 0).then_some(Duration::ZERO)
        };
        let error =
            write_renderer_frame(&mut writer, &vec![0; capacity as usize + 1], &bound).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(steps.get(), 0);
        drop(monitor);
        assert_eq!(
            write_renderer_frame(&mut writer, &[0], &|| Some(Duration::ZERO))
                .unwrap_err()
                .kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn policy_messages_are_versioned_across_generation_reload() {
        let call = PolicyCall::CloseApplication;
        let encoded = encode_policy_call(call.clone()).unwrap();
        assert_eq!(decode_policy_call(&encoded).unwrap(), call);
        assert!(decode_policy_call(br#"{"operation":"close_application"}"#).is_err());
        let reply = PolicyReply::Refused {
            reason: Refusal::Locked,
        };
        let encoded = encode_policy_reply(reply.clone()).unwrap();
        assert_eq!(decode_policy_reply(&encoded).unwrap(), reply);
        for version in [POLICY_WIRE_VERSION - 1, POLICY_WIRE_VERSION + 1] {
            let call = serde_json::to_vec(&serde_json::json!({
                "version": version, "call": {"operation": "close_application"},
            }))
            .unwrap();
            assert!(decode_policy_call(&call).is_err());
            let reply = serde_json::to_vec(&serde_json::json!({
                "version": version, "reply": {"outcome": "accepted"},
            }))
            .unwrap();
            assert!(decode_policy_reply(&reply).is_err());
        }
    }

    #[test]
    fn multiple_capture_approvals_round_trip_without_changing_scalar_consent() {
        let approval = CaptureApproval {
            capture: 7,
            source: DesktopCaptureSource::Monitor {
                display: "approved-display".to_owned(),
                region: Rect {
                    x: 1,
                    y: 2,
                    width: 4,
                    height: 2,
                },
            },
            cursor_mode: DesktopCaptureCursorMode::Embedded,
            scale_percent: 150,
            frames_per_second: 144,
        };
        let scalar = PolicyReply::CaptureApproved {
            capture: approval.capture,
            source: approval.source.clone(),
            cursor_mode: approval.cursor_mode,
            scale_percent: approval.scale_percent,
            frames_per_second: approval.frames_per_second,
        };
        for reply in [
            scalar,
            PolicyReply::CapturesApproved {
                streams: vec![
                    approval.clone(),
                    CaptureApproval {
                        capture: 8,
                        ..approval
                    },
                ],
            },
        ] {
            let encoded = encode_policy_reply(reply.clone()).unwrap();
            assert_eq!(decode_policy_reply(&encoded).unwrap(), reply);
        }
    }

    #[test]
    fn pipewire_formats_reject_native_overflow_without_a_workload_rate_ceiling() {
        assert!(validate_pipewire_format(4, 2, 240).is_ok());
        assert!(validate_pipewire_format(4, 2, 1_000_000).is_ok());
        assert!(validate_pipewire_format(4, 2, 0).is_err());
        assert!(validate_pipewire_format(0, 2, 30).is_err());
        assert!(validate_pipewire_format(i32::MAX as u32 / 4 + 1, 1, 30).is_err());
        assert!(validate_pipewire_format(u32::MAX, u32::MAX, 30).is_err());
    }

    #[test]
    fn a_graph_dump_keeps_all_approved_node_identities_in_approval_order() {
        let dump = br#"[
            {"id":9,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"second","media.class":"Video/Source","object.serial":109}}},
            {"id":7,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"first","media.class":"Video/Source","object.serial":107}}},
            {"id":8,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"other","media.class":"Video/Source","object.serial":108}}}
        ]"#;
        assert_eq!(
            nodes_from_dump(dump, &["first".to_owned(), "second".to_owned()]),
            Some(vec![(7, 107), (9, 109)])
        );
        assert_eq!(
            nodes_from_dump(dump, &["first".to_owned(), "missing".to_owned()]),
            None
        );
    }

    #[test]
    fn malformed_pipewire_dumps_never_fabricate_a_node() {
        assert_eq!(node_from_dump(b"not json", "capture"), None);
        assert_eq!(node_from_dump(b"[]", "capture"), None);
        assert_eq!(
            node_from_dump(
                br#"[{"id":7,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"other","media.class":"Video/Source","object.serial":8}}}]"#,
                "capture"
            ),
            None
        );
    }

    #[test]
    fn bounded_helper_output_waits_for_an_inherited_nonblocking_writer() {
        // Installs HarnessClock to disable the wall-clock deadline: Python startup after parent
        // exit exceeded the deadline under load, and this test asserts waiting until the inherited
        // writer closes.
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "(python3 -c 'import os, select, sys; select.select([os.pidfd_open(int(sys.argv[1]))], [], [])' $$; printf late) &",
        ]);
        assert_eq!(
            bounded_command_output(&mut command, Duration::from_secs(1), 16).unwrap(),
            Some(b"late".to_vec())
        );
    }

    #[test]
    fn broker_pipe_hangup_ends_a_stream_while_media_helpers_are_still_alive() {
        fn sleeping_helper() -> Child {
            Command::new("/bin/sleep")
                .arg("infinity")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("sleeping media helper")
        }

        let (producer_input, broker_output) = pipe().expect("capture frame pipe");
        let broker_frames = duplicate_descriptor(&producer_input).expect("capture frame monitor");
        let producer = Command::new("/bin/sleep")
            .arg("infinity")
            .stdin(Stdio::from(File::from(producer_input)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("blocked media producer");
        let (_parent_lease, parent_release) = pipewire_parent_lease();
        let mut stream = PipeWireStream {
            daemon: sleeping_helper(),
            session_manager: sleeping_helper(),
            producers: vec![PipeWireProducer {
                process: producer,
                broker_frames,
                capture: 1,
                width: 1,
                height: 1,
                frames_per_second: 1,
            }],
            remotes: VecDeque::new(),
            _runtime: tempfile::tempdir().expect("private media runtime"),
            _parent_release: parent_release,
            nodes: vec![PipeWireNode {
                id: 1,
                serial: 1,
                width: 1,
                height: 1,
                frames_per_second: 1,
            }],
        };
        let mut broker_output = File::from(broker_output);
        broker_output
            .write_all(b"queued frame")
            .expect("one queued renderer frame");
        assert!(
            stream.end_cause().is_none(),
            "readable frame bytes are not a broker hangup"
        );

        let (second_input, second_output) = pipe().expect("second approved source pipe");
        stream.producers.push(PipeWireProducer {
            process: sleeping_helper(),
            broker_frames: second_input,
            capture: 2,
            width: 1,
            height: 1,
            frames_per_second: 1,
        });
        stream.nodes.push(PipeWireNode {
            id: 2,
            serial: 2,
            width: 1,
            height: 1,
            frames_per_second: 1,
        });
        let mut second_output = File::from(second_output);
        second_output.write_all(b"queued second frame").unwrap();
        assert!(stream.end_cause().is_none());
        drop(second_output);
        // A later source ending closes the whole graph even while the first
        // writer and every media helper remain alive, with unread bytes queued.
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        seeddesk_wait::ready(
            &stream.producers[1].broker_frames,
            seeddesk_wait::Interest::Ended,
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
        )
        .unwrap();
        let ended = stream.end_cause().is_some();
        assert!(
            ended,
            "closing any approved frame writer retires the public session"
        );
        assert!(
            stream.producers[0].process.try_wait().unwrap().is_none(),
            "the hangup, rather than a cooperative producer exit, ended the stream"
        );
    }

    #[test]
    fn a_pipewire_dump_must_name_the_exact_video_source() {
        let dump = br#"[{"id":7,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"capture","media.class":"Video/Source","object.serial":8}}}]"#;
        assert_eq!(node_from_dump(dump, "capture"), Some((7, 8)));
    }

    #[test]
    fn the_private_graph_waits_for_its_bounded_link_policy() {
        use seeddesk_core::host_software::WirePlumberPolicy::{Legacy, Profile};

        for (policy, expected) in [
            (Legacy, "WirePlumber Policy"),
            (Profile, "WirePlumber (policy)"),
        ] {
            for name in [
                "WirePlumber Policy",
                "WirePlumber (policy)",
                "WirePlumber",
                "untrusted application",
            ] {
                let dump = serde_json::to_vec(&serde_json::json!([
                    {"type":"PipeWire:Interface:Client", "info":{"props":{"application.name":name}}}
                ]))
                .unwrap();
                assert_eq!(policy_manager_from_dump(&dump, policy), name == expected);
                let wrong_type = serde_json::to_vec(&serde_json::json!([
                    {"type":"PipeWire:Interface:Node", "info":{"props":{"application.name":name}}}
                ]))
                .unwrap();
                assert!(!policy_manager_from_dump(&wrong_type, policy));
            }
            assert!(!policy_manager_from_dump(b"not json", policy));
            assert!(!policy_manager_from_dump(b"[]", policy));
        }
    }

    #[test]
    fn screenshot_paths_are_uri_escaped_without_changing_slashes() {
        assert_eq!(
            percent_encoded_path(Path::new("/run/a screenshot/one.png")),
            "/run/a%20screenshot/one.png"
        );
    }

    #[test]
    fn screenshot_destination_is_new_private_and_never_follows_a_directory_link() {
        use std::os::unix::fs::{symlink, MetadataExt};

        let runtime = tempfile::tempdir().expect("application runtime");
        let elsewhere = tempfile::tempdir().expect("symlink target");
        symlink(elsewhere.path(), runtime.path().join(SCREENSHOT_DIRECTORY)).unwrap();
        assert!(
            create_screenshot_destination_in(runtime.path()).is_err(),
            "an application-provided screenshot directory link is never followed"
        );

        fs::remove_file(runtime.path().join(SCREENSHOT_DIRECTORY)).unwrap();
        let (descriptor, uri, path) =
            create_screenshot_destination_in(runtime.path()).expect("secure destination");
        assert!(uri.starts_with("file://"));
        assert!(screenshot_path_matches(&path, &descriptor));
        let metadata = path.metadata().unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.len(), 0);
    }

    #[test]
    fn a_real_pipewire_client_negotiates_rgba_and_consumes_changing_frames() {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        let runtime = tempfile::tempdir().expect("private application runtime");
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let (pending, broker_output) =
            start_pipewire_in(runtime.path(), 77, 2, 2, 10).expect("private PipeWire source");
        let mut destination = File::from(broker_output);
        write_renderer_frame(&mut destination, &[0_u8; 16], &bound)
            .expect("first approved renderer frame");
        let (mut stream, _parent_lease) = pending.finish().expect("negotiated PipeWire node");
        let remote = stream.take_remote().expect("approved PipeWire remote");
        let capture = runtime.path().join("captured.rgba");
        let mut command = pipewire_consumer(&remote);
        command
            .args(["-q", "pipewiresrc"])
            .arg(ChildValue::text("fd=").then(ChildValue::number(Slot::PIPEWIRE_REMOTE)))
            .arg(format!("target-object={}", stream.nodes[0].serial))
            .args([
                "do-timestamp=true",
                "num-buffers=3",
                "!",
                "video/x-raw,format=RGBA,width=2,height=2,framerate=10/1",
                "!",
                "filesink",
                &format!("location={}", capture.display()),
            ])
            .env("GST_DEBUG", "2");
        let mut prepared = command.prepare().expect("real PipeWire consumer");
        prepared
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut consumer = prepared.spawn().expect("real PipeWire consumer");
        drop(command);
        drop(remote);
        // Cold GStreamer plugin scans have taken >9s under gate load before negotiation, so bound
        // the whole fixture rather than enforcing a 10s stream latency SLA; 3 changing RGBA frames
        // remain mandatory.
        let mut index = 0_u8;
        loop {
            if consumer.try_wait().unwrap().is_some() {
                break;
            }
            if seeddesk_test_seal::hang_guard::passed(deadline) {
                let _ = consumer.kill();
                let output = consumer
                    .wait_with_output()
                    .expect("wait for timed-out PipeWire consumer");
                panic!(
                    "PipeWire consumer never received frames: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            let frame = [index; 16];
            if write_renderer_frame(&mut destination, &frame, &bound).is_err() {
                let _ = consumer.kill();
                break;
            }
            index = index.wrapping_add(1);
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt a renderer delivers frames at its rate, which only time paces
            thread::sleep(Duration::from_millis(20));
        }
        drop(destination);
        let output = consumer
            .wait_with_output()
            .expect("wait for PipeWire consumer");
        assert!(
            output.status.success(),
            "PipeWire consumer failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let frames = fs::read(capture).expect("negotiated RGBA frames");
        assert!(
            frames.len() >= 3 * 16,
            "consumer received too few RGBA frames"
        );
        assert!(
            frames
                .as_chunks::<16>()
                .0
                .iter()
                .take(3)
                .collect::<Vec<_>>()
                .windows(2)
                .any(|pair| pair[0] != pair[1]),
            "the negotiated stream did not carry changing frames"
        );
    }

    #[test]
    fn a_pipewire_graph_outlives_the_worker_that_reports_it() {
        let runtime = tempfile::tempdir().expect("private application runtime");
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let (reported, receive) = std::sync::mpsc::sync_channel(0);
        let worker = thread::spawn(move || {
            let (pending, broker_output) =
                start_pipewire_in(runtime.path(), 78, 2, 2, 10).expect("private PipeWire source");
            let mut destination = File::from(broker_output);
            destination
                .write_all(&[0_u8; 16])
                .expect("first approved renderer frame");
            let (stream, parent_lease) = pending.finish().expect("negotiated PipeWire node");
            reported
                .send((stream, destination))
                .expect("report negotiated stream");
            parent_lease.wait();
        });
        let (mut stream, mut destination) = receive.recv().expect("reported PipeWire stream");

        // The worker waits on its lease's condition variable, which only the
        // release below signals.
        assert!(
            !worker.is_finished(),
            "the thread whose helpers carry a parent-death signal stays alive"
        );
        assert!(
            stream.end_cause().is_none(),
            "returning the asynchronous Start answer must not kill its media graph"
        );
        destination
            .write_all(&[1_u8; 16])
            .expect("the graph still consumes renderer frames");

        drop(destination);
        drop(stream);
        worker.join().expect("retire PipeWire parent worker");
    }

    #[test]
    fn a_helper_log_keeps_its_latest_output_within_twice_its_bound() {
        use std::io::Write;
        let directory = tempfile::tempdir().expect("helper log directory");
        let path = directory.path().join("capture-5-producer.log");
        let (read, write) = pipe().expect("helper output pipe");
        let relay = spawn_helper_log_relay(read, path.clone(), 100).expect("helper log relay");
        let mut helper = File::from(write);
        for line in 0..30 {
            helper
                .write_all(format!("line {line:04}\n").as_bytes())
                .expect("helper writes its output");
        }
        drop(helper);
        relay
            .join()
            .expect("the relay ends when the helper's output closes");

        // Thirty ten-byte lines against a hundred-byte bound, however the pipe
        // happened to chunk them: the last ten, and the ten before them.
        let lines = |range: std::ops::Range<u32>| {
            range
                .map(|line| format!("line {line:04}\n"))
                .collect::<String>()
        };
        assert_eq!(fs::read_to_string(&path).unwrap(), lines(20..30));
        assert_eq!(
            fs::read_to_string(path.with_extension("log.1")).unwrap(),
            lines(10..20)
        );
        assert_eq!(
            fs::metadata(&path)
                .expect("helper log")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn helper_logs_keep_only_the_latest_captures() {
        let base = tempfile::tempdir().expect("application runtime directory");
        fs::set_permissions(base.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let directory = base.path().join(HELPER_LOG_DIRECTORY);
        fs::create_dir(&directory).unwrap();
        for capture in [1, 2, 6, 7] {
            seeddesk_atomic_file::write(
                directory.join(format!("capture-{capture}-daemon.log")),
                "old",
            )
            .unwrap();
        }
        seeddesk_atomic_file::write(directory.join("capture-1-daemon.log.1"), "old").unwrap();
        seeddesk_atomic_file::write(directory.join("unrelated"), "kept").unwrap();

        drop(helper_log(base.path(), 9, "daemon"));

        let mut names = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names,
            [
                "capture-6-daemon.log",
                "capture-7-daemon.log",
                "capture-9-daemon.log",
                "unrelated"
            ]
        );
    }

    /// Verifies the producer does not stall after 3 samples (as when all 8 link buffers are busy
    /// and only the next push can free one); 120s only bounds a hang.
    #[test]
    fn a_slow_consumer_keeps_receiving_samples() {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(120));
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        let (width, height, rate) = (320_u32, 200_u32, 30_u32);
        let runtime = tempfile::tempdir().expect("private application runtime");
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let (pending, broker_output) =
            start_pipewire_in(runtime.path(), 90, width, height, rate).expect("PipeWire source");
        let mut destination = File::from(broker_output);
        let frame_bytes = (width * height * 4) as usize;
        let mut frame = vec![0_u8; frame_bytes];
        write_renderer_frame(&mut destination, &frame, &bound).expect("first frame");
        let (mut stream, _parent_lease) = pending.finish().expect("negotiated PipeWire node");
        let remote = stream.take_remote().expect("approved PipeWire remote");
        let mut command = pipewire_consumer(&remote);
        command
            .args(["-v", "pipewiresrc"])
            .arg(ChildValue::text("fd=").then(ChildValue::number(Slot::PIPEWIRE_REMOTE)))
            .arg(format!("target-object={}", stream.nodes[0].serial))
            .args([
                "do-timestamp=true",
                "!",
                "queue",
                "leaky=downstream",
                "max-size-buffers=2",
                "max-size-bytes=0",
                "max-size-time=0",
                "!",
                "video/x-raw,format=RGBA",
                "!",
                // Far slower than the producer, as the VM client is while it
                // scans a sample's pixels.
                "identity",
                "sleep-time=400000",
                "!",
                "fakesink",
                "silent=false",
                "sync=false",
            ])
            .env("GST_DEBUG", "1");
        let mut prepared = command.prepare().expect("real PipeWire consumer");
        prepared
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut consumer = prepared.spawn().expect("real PipeWire consumer");
        drop(command);
        drop(remote);
        let delivered = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counter = delivered.clone();
        let output = consumer.stdout.take().expect("consumer output");
        let reader = thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(output).lines() {
                let Ok(line) = line else { return };
                if line.contains("last-message = chain") {
                    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        });
        let mut written = 0_usize;
        let mut write_failure = None;
        while delivered.load(std::sync::atomic::Ordering::Relaxed) < 8
            && !seeddesk_test_seal::hang_guard::passed(deadline)
        {
            frame[(written * 4) % frame_bytes] ^= 0xff;
            if let Err(error) = write_renderer_frame(&mut destination, &frame, &bound) {
                write_failure = Some(error);
                break;
            }
            written += 1;
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt a renderer delivers frames at its rate, which only time paces
            thread::sleep(Duration::from_millis(u64::from(1000 / rate)));
        }
        let _ = consumer.kill();
        let _ = consumer.wait();
        drop(destination);
        drop(stream);
        let _ = reader.join();
        let received = delivered.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            received >= 8,
            "the slow consumer received {received} samples of {written} frames and then no more; write: {write_failure:?}"
        );
    }
}
