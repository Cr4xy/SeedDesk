//! Desktop-side supervision of the per-desktop camera watcher process.
//!
//! Connects to the host PipeWire socket without loading PipeWire's library in
//! the desktop, spawns `/proc/self/exe` in watcher mode fenced to this thread,
//! feeds its JSON-line reports to the mailbox, and restarts after failures on
//! the camera monitor's backoff schedule.

use super::{
    pipewire::{self, Report},
    worker::{Control, Worker},
    CameraCoverage, CameraSnapshot, Mailbox, MicrophoneStarts,
};
use crate::camera_pipewire::RestartPause;
use seeddesk_core::clock::{self, Timer};
use seeddesk_wait::{first_readiness, Forever, Interest, Readiness};
use std::{
    ffi::c_char,
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    process::{Child, ChildStdout, Command, Stdio},
    sync::Arc,
    time::Instant,
};

pub(crate) const WATCHER_RESTART: Timer = Timer::named("camera.watcher_restart_backoff");

const SERVER_NOT_RUNNING: &str =
    "The media server is not running. SeedDesk keeps trying; Check again tries now.";
const WATCHER_START_FAILED: &str =
    "SeedDesk could not start its camera watcher. It keeps trying; Check again tries now.";
const WATCHER_STOPPED: &str = "The camera watcher stopped. SeedDesk is starting it again.";

enum Next {
    Stopped,
    Asked,
    PauseOver,
}

enum WatchOutcome {
    Stopped,
    Restart,
    Failed(String),
}

struct RunningWatcher(Option<Child>);

impl Drop for RunningWatcher {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg_attr(test, expect(dead_code))]
pub(super) fn start(uid: u32, mailbox: Arc<Mailbox>) -> Result<Worker, String> {
    start_with(mailbox, move || connect_native(uid), watcher_command)
}

pub(super) fn start_with(
    mailbox: Arc<Mailbox>,
    connect: impl FnMut() -> io::Result<UnixStream> + Send + 'static,
    build_command: impl FnMut(u64) -> Command + Send + 'static,
) -> Result<Worker, String> {
    start_with_wait(mailbox, connect, build_command, |fds| {
        first_readiness(fds, &Forever)
    })
}

pub(super) fn start_with_wait(
    mailbox: Arc<Mailbox>,
    connect: impl FnMut() -> io::Result<UnixStream> + Send + 'static,
    build_command: impl FnMut(u64) -> Command + Send + 'static,
    wait_child: impl FnMut(&[(BorrowedFd<'_>, Interest)]) -> io::Result<Option<(usize, Readiness)>>
        + Send
        + 'static,
) -> Result<Worker, String> {
    Worker::start(move |control| run(&control, &mailbox, connect, build_command, wait_child))
        .map_err(|_| WATCHER_START_FAILED.to_owned())
}

#[cfg_attr(test, expect(dead_code))]
fn watcher_command(connection: u64) -> Command {
    // Run the exact image of this desktop through /proc/self/exe: a reload may
    // already have retired the file path it was started from.
    let mut command = Command::new("/proc/self/exe");
    command.arg(pipewire::ARGUMENT).arg(connection.to_string());
    command
}

#[cfg_attr(test, expect(dead_code))]
fn connect_native(uid: u32) -> io::Result<UnixStream> {
    let path = format!("/run/user/{uid}/pipewire-0");
    // SAFETY: an initialized address with a fixed, short pathname. The trailing
    // NUL remains from zero initialization; the UID is the desktop's own account.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(path.bytes()) {
        *slot = byte as c_char;
    }
    // SAFETY: creates a uniquely owned descriptor, without pointer arguments.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the new socket descriptor belongs to this guard.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + path.len() + 1;
    // Nonblocking connect fails immediately on a missing socket or full accept
    // queue rather than blocking the watcher thread.
    // SAFETY: address is initialized for exactly this fixed pathname length.
    if unsafe {
        libc::connect(
            socket.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            length as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // Plain UnixStream, not EndOnDrop: the desktop closes its own copy after
    // spawning the watcher, and shutdown would sever the watcher's socket too.
    Ok(UnixStream::from(socket))
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: F_GETFL/F_SETFL operate on our own open pipe descriptor.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn spawn_watcher(
    mut command: Command,
    socket: UnixStream,
) -> io::Result<(RunningWatcher, ChildStdout)> {
    command
        .stdin(Stdio::from(OwnedFd::from(socket)))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    crate::appearance_import::fence(&mut command, false);
    let mut child = command.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("camera watcher had no output pipe"))?;
    let watcher = RunningWatcher(Some(child));
    set_nonblocking(stdout.as_raw_fd())?;
    Ok((watcher, stdout))
}

fn run(
    command: &Control,
    mailbox: &Mailbox,
    mut connect: impl FnMut() -> io::Result<UnixStream>,
    mut build_command: impl FnMut(u64) -> Command,
    mut wait_child: impl FnMut(&[(BorrowedFd<'_>, Interest)]) -> io::Result<Option<(usize, Readiness)>>,
) {
    let mut pause = RestartPause::default();
    let mut next_connection: u64 = 1;
    let mut announce_syncing = true;

    loop {
        if command.stop.is_raised() {
            return;
        }
        if announce_syncing {
            let _ = command.refresh.clear();
            mailbox.publish(
                CameraSnapshot {
                    coverage: CameraCoverage::Syncing,
                    ..CameraSnapshot::default()
                },
                false,
                MicrophoneStarts::default(),
                clock::behaviour(),
            );
            announce_syncing = false;
        }

        let failure = match connect() {
            Err(_) => SERVER_NOT_RUNNING.to_owned(),
            Ok(socket) => {
                let connection = next_connection;
                next_connection = next_connection.saturating_add(1).max(1);
                match spawn_watcher(build_command(connection), socket) {
                    Err(_) => WATCHER_START_FAILED.to_owned(),
                    Ok((watcher, stdout)) => {
                        let outcome =
                            watch_child(command, mailbox, &mut pause, stdout, &mut wait_child);
                        drop(watcher);
                        match outcome {
                            WatchOutcome::Stopped => return,
                            WatchOutcome::Restart => {
                                announce_syncing = true;
                                continue;
                            }
                            WatchOutcome::Failed(reason) => reason,
                        }
                    }
                }
            }
        };

        if command.stop.is_raised() {
            return;
        }
        let now = clock::behaviour();
        pause.failed(now);
        mailbox.publish(
            CameraSnapshot {
                coverage: CameraCoverage::Unavailable { reason: failure },
                ..CameraSnapshot::default()
            },
            false,
            MicrophoneStarts::default(),
            now,
        );
        let due = pause.due().expect("failed restart pause sets due");
        match wait_next(command, due) {
            Next::Stopped => return,
            Next::Asked => {
                announce_syncing = true;
            }
            Next::PauseOver => {
                pause.admit(clock::behaviour());
            }
        }
    }
}

fn fail_unless_stopped(command: &Control) -> WatchOutcome {
    if command.stop.is_raised() {
        WatchOutcome::Stopped
    } else {
        WatchOutcome::Failed(WATCHER_STOPPED.to_owned())
    }
}

fn watch_child(
    command: &Control,
    mailbox: &Mailbox,
    pause: &mut RestartPause,
    mut stdout: ChildStdout,
    wait_child: &mut impl FnMut(&[(BorrowedFd<'_>, Interest)]) -> io::Result<Option<(usize, Readiness)>>,
) -> WatchOutcome {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if command.stop.is_raised() {
            return WatchOutcome::Stopped;
        }
        let Some((which, _)) = (match wait_child(&[
            (command.stop.as_fd(), Interest::Readable),
            (command.refresh.as_fd(), Interest::Readable),
            (stdout.as_fd(), Interest::Readable),
        ]) {
            Ok(ready) => ready,
            Err(_) => return fail_unless_stopped(command),
        }) else {
            continue;
        };
        match which {
            0 => return fail_unless_stopped(command),
            1 => {
                if command.refresh.clear().is_err() {
                    return fail_unless_stopped(command);
                }
                if command.stop.is_raised() {
                    return WatchOutcome::Stopped;
                }
                if !mailbox.is_covered() {
                    return WatchOutcome::Restart;
                }
            }
            _ => loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => {
                        if let Some(outcome) = drain_lines(command, mailbox, pause, &mut buffer) {
                            return outcome;
                        }
                        return WatchOutcome::Failed(WATCHER_STOPPED.to_owned());
                    }
                    Ok(count) => {
                        buffer.extend_from_slice(&chunk[..count]);
                        if let Some(outcome) = drain_lines(command, mailbox, pause, &mut buffer) {
                            return outcome;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => return WatchOutcome::Failed(WATCHER_STOPPED.to_owned()),
                }
            },
        }
    }
}

fn drain_lines(
    command: &Control,
    mailbox: &Mailbox,
    pause: &mut RestartPause,
    buffer: &mut Vec<u8>,
) -> Option<WatchOutcome> {
    while let Some(end) = buffer.iter().position(|&byte| byte == b'\n') {
        let line: Vec<u8> = buffer.drain(..=end).collect();
        if command.stop.is_raised() {
            return Some(WatchOutcome::Stopped);
        }
        match serde_json::from_slice::<Report>(&line) {
            Ok(Report::Seen {
                snapshot,
                started,
                microphone_starts,
            }) => {
                let now = clock::behaviour();
                if snapshot.coverage == CameraCoverage::Observed {
                    pause.healthy(now);
                }
                mailbox.publish(snapshot, started, microphone_starts, now);
            }
            Ok(Report::Ended { reason }) => {
                return Some(WatchOutcome::Failed(reason));
            }
            Err(_) => {
                return Some(WatchOutcome::Failed(WATCHER_STOPPED.to_owned()));
            }
        }
    }
    None
}

fn wait_next(command: &Control, due: Instant) -> Next {
    if command.stop.is_raised() {
        return Next::Stopped;
    }
    match first_readiness(
        &[
            (command.stop.as_fd(), Interest::Readable),
            (command.refresh.as_fd(), Interest::Readable),
        ],
        &WATCHER_RESTART.until(due),
    ) {
        Ok(Some((0, _))) | Err(_) => Next::Stopped,
        Ok(Some((1, _))) => {
            if command.refresh.clear().is_err() || command.stop.is_raised() {
                Next::Stopped
            } else {
                Next::Asked
            }
        }
        Ok(Some(_)) => Next::Stopped,
        Ok(None) => {
            if command.stop.is_raised() {
                Next::Stopped
            } else {
                Next::PauseOver
            }
        }
    }
}
