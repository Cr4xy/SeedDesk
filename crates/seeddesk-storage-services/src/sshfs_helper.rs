//! One process owns the complete descendant tree of one SSHFS connection.
use anyhow::{bail, Context, Result};
use seeddesk_core::spawner::{ChildValue, Slot};
use std::{
    fs,
    io::{BufRead, BufReader},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    process::{Child, Command},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub const ARGUMENT: &str = "--seeddesk-sshfs-helper";
pub const PROBE_ARGUMENT: &str = "--seeddesk-sshfs-probe";

/// Runs only in the disposable probe process. A single process retains the
/// whole kernel wait, so cancellation cannot orphan a blocked stat helper.
pub fn directory_ready(path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SSHFS synthesizes statfs when its server lacks statvfs support. Require
    // an actual root attribute request too; mount options disable both caches.
    (unsafe { libc::statfs(name.as_ptr(), &raw mut stat) == 0 })
        && stat.f_type == 0x65735546
        && fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// libfuse treats a /dev/fd/<n> mount point as an already-mounted inherited FUSE device.
pub fn fuse_mount_point() -> ChildValue {
    ChildValue::device_path(Slot::FUSE_DEVICE)
}

pub fn run() -> Result<i32> {
    use std::os::unix::fs::MetadataExt;
    let expected: u32 = std::env::var("SEEDDESK_SSH_PARENT_PID")?.parse()?;
    let fd: i32 = std::env::var("SEEDDESK_SSH_FUSE_FD")?.parse()?;
    if fd != Slot::FUSE_DEVICE.number() {
        bail!("Invalid inherited FUSE descriptor.");
    }
    // descriptor-path: in-process this helper inspects the descriptor it inherited
    let metadata = fs::metadata(format!("/proc/self/fd/{fd}"))?;
    if metadata.mode() & libc::S_IFMT != libc::S_IFCHR
        || libc::major(metadata.rdev()) != 10
        || libc::minor(metadata.rdev()) != 229
    {
        bail!("The inherited descriptor is not the FUSE device.");
    }
    let inherited = unsafe { OwnedFd::from_raw_fd(fd) };
    // SSHFS finds the device where this helper holds it, at its slot, and
    // the mount point the service rendered for that slot names it there.
    let mut command = Command::new("/usr/bin/sshfs");
    command.args(std::env::args_os().skip(2));
    supervise(expected, move || {
        let started = command.spawn();
        drop(inherited);
        started
    })
}

/// Start the worker with `start`, then supervise it and every descendant.
/// `start` owns every descriptor the worker inherits and releases this
/// supervisor's copies once the worker has started.
pub fn supervise(
    expected_parent: u32,
    start: impl FnOnce() -> std::io::Result<Child>,
) -> Result<i32> {
    // This runs in a dedicated executable, never in the multithreaded desktop
    // or location service. Double-forked and setsid helpers become our children
    // regardless of whether ProxyCommand cleared its environment.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error()).context("own the SSH helper descendants");
    }
    let stopping = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(libc::SIGTERM, Arc::clone(&stopping))?;
    signal_hook::flag::register(libc::SIGINT, Arc::clone(&stopping))?;
    let (woken, wake) = std::os::unix::net::UnixStream::pair()?;
    woken.set_nonblocking(true)?;
    for signal in [libc::SIGCHLD, libc::SIGTERM, libc::SIGINT] {
        signal_hook::low_level::pipe::register(signal, wake.try_clone()?)?;
    }
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) } != 0 {
        return Err(std::io::Error::last_os_error())
            .context("observe the connection service lifetime");
    }
    if unsafe { libc::getppid() } as u32 != expected_parent {
        bail!("The connection service ended before its SSH helper started.");
    }
    // start must drop the supervisor's FD copies once spawned so FUSE/control sockets do not hang
    // open while reaping descendants.
    let child = start().context("start /usr/bin/sshfs")?;
    let main_pid = child.id() as i32;
    let mut code = None;
    let mut reported_cleanup_error = false;
    loop {
        let mut drained = [0_u8; 64];
        while matches!(std::io::Read::read(&mut &woken, &mut drained), Ok(count) if count > 0) {}
        let mut status = 0;
        loop {
            let pid = unsafe { libc::waitpid(-1, &raw mut status, libc::WNOHANG) };
            if pid == main_pid {
                code = Some(if libc::WIFEXITED(status) {
                    libc::WEXITSTATUS(status)
                } else {
                    1
                });
                stopping.store(true, Ordering::Relaxed);
            }
            if pid > 0 {
                continue;
            }
            if pid < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
                return Ok(code.unwrap_or(1));
            }
            break;
        }
        if stopping.load(Ordering::Relaxed) && kill_children().is_err() && !reported_cleanup_error {
            eprintln!("Some SSH helpers could not be inspected. Their cleanup is still pending.");
            reported_cleanup_error = true;
        }
        // Keep waiting until D-state killed children are reaped; the service bounds pending reapers
        // instead of waiting on UI threads.
        let _ = seeddesk_wait::ready(
            &woken,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever,
        );
    }
}

fn children(pid: i32) -> Result<Vec<i32>> {
    let mut children = Vec::new();
    let tasks = match fs::read_dir(format!("/proc/{pid}/task")) {
        Ok(tasks) => tasks,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(children),
        Err(error) => return Err(error.into()),
    };
    for task in tasks {
        let file = match fs::File::open(task?.path().join("children")) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for pid in BufReader::new(file).split(b' ') {
            if let Some(pid) = std::str::from_utf8(&pid?)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                children.push(pid);
            }
        }
    }
    Ok(children)
}

fn kill_children() -> Result<()> {
    let owner = std::process::id() as i32;
    let mut pending = children(owner)?
        .into_iter()
        .map(|pid| (pid, owner))
        .collect::<Vec<_>>();
    while let Some((pid, parent)) = pending.pop() {
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32 };
        if raw < 0 {
            continue;
        }
        let descriptor = unsafe { OwnedFd::from_raw_fd(raw) };
        // A descendant's own parent may reap it while it is being visited.
        // Reconfirm the relationship after pinning its process identity.
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        if stat
            .rsplit_once(')')
            .and_then(|(_, tail)| tail.split_whitespace().nth(1))
            .and_then(|s| s.parse::<i32>().ok())
            != Some(parent)
        {
            continue;
        }
        pending.extend(children(pid)?.into_iter().map(|child| (child, pid)));
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                descriptor.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            );
        }
        // Visit live descendants directly too so a D-state ancestor cannot keep them alive until
        // reparented.
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::spawner::{ChildCommand, Program};
    use std::{
        os::{
            fd::AsFd,
            unix::{fs::MetadataExt, net::UnixStream},
        },
        process::Stdio,
        thread,
        time::Duration,
    };

    #[test]
    fn an_ordinary_directory_is_not_a_connected_remote_filesystem() {
        let scratch = tempfile::tempdir().unwrap();
        assert!(!directory_ready(scratch.path()));
    }

    #[test]
    fn isolated_supervisor_child() {
        if crate::gvfs::isolated_lifecycle_child() {
            return;
        }
        let Some(marker) = std::env::var_os("SEEDDESK_SUPERVISOR_TEST_MARKER") else {
            return;
        };
        let natural_exit = std::env::var_os("SEEDDESK_SUPERVISOR_TEST_EXIT").is_some();
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                if natural_exit {
                    "mkfifo \"$1.ready\"; setsid env -i /bin/sh -c 'echo $$ > \"$1.new\" && mv -- \"$1.new\" \"$1\"; echo ready > \"$1.ready\"; exec sleep infinity' child \"$1\" & read ready < \"$1.ready\"; exit 7" // atomic-write: exempt a FIFO the two shells meet on, read by no one as a file
                } else {
                    "setsid env -i /bin/sh -c 'echo $$ > \"$1.new\" && mv -- \"$1.new\" \"$1\"; exec sleep infinity' child \"$1\" & wait"
                },
                "fixture",
            ])
            .arg(marker);
        let parent = unsafe { libc::getppid() } as u32;
        let [first_slot, second_slot] = test_slots();
        let fd: i32 = std::env::var("SEEDDESK_SUPERVISOR_TEST_FD")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(fd, first_slot.number());
        let mut inherited = vec![unsafe { OwnedFd::from_raw_fd(fd) }];
        if let Ok(second) = std::env::var("SEEDDESK_SUPERVISOR_TEST_SECOND_FD") {
            let second: i32 = second.parse().unwrap();
            assert_eq!(second, second_slot.number());
            // SAFETY: this isolated fixture takes ownership of its explicitly
            // inherited descriptor exactly once.
            inherited.push(unsafe { OwnedFd::from_raw_fd(second) });
        }
        let code = supervise(parent, move || {
            let started = command.spawn();
            drop(inherited);
            started
        })
        .unwrap();
        if natural_exit {
            assert_eq!(code, 7);
        }
    }

    #[test]
    fn disconnect_reaps_a_detached_descendant_that_cleared_its_environment() {
        check_cleanup(false, false);
    }

    #[test]
    fn helper_exit_reaps_detached_descendants_and_preserves_exit_status() {
        check_cleanup(true, false);
    }

    #[test]
    fn supervisor_releases_all_inherited_descriptors_before_reaping() {
        check_cleanup(false, true);
    }

    fn test_slots() -> [Slot; 2] {
        let slots = seeddesk_core::spawner::SlotRange::TEST_DESCRIPTORS
            .slots(2)
            .unwrap();
        [slots[0], slots[1]]
    }

    fn check_cleanup(natural_exit: bool, multiple: bool) {
        let scratch = tempfile::tempdir().unwrap();
        let marker = scratch.path().join("child");
        let (_peer, inherited) = UnixStream::pair().unwrap();
        let (_second_peer, second) = UnixStream::pair().unwrap();
        let identity = |socket: &UnixStream| {
            // descriptor-path: in-process the test reads the identity of a socket it holds
            fs::metadata(format!("/proc/self/fd/{}", socket.as_raw_fd()))
                .unwrap()
                .ino()
        };
        let (second_identity, identity) = (identity(&second), identity(&inherited));
        let [first_slot, second_slot] = test_slots();
        let (fd, second_fd) = (first_slot.number(), second_slot.number());
        let mut command = ChildCommand::new(Program::path(std::env::current_exe().unwrap()));
        command
            .envs(std::env::vars_os())
            .current_dir(std::env::current_dir().unwrap())
            .args([
                "--exact",
                "sshfs_helper::tests::isolated_supervisor_child",
                "--nocapture",
            ])
            .env(
                "SEEDDESK_SUPERVISOR_TEST_FD",
                ChildValue::number(first_slot),
            )
            .env("SEEDDESK_SUPERVISOR_TEST_MARKER", &marker)
            .inherit(inherited.as_fd(), first_slot);
        if natural_exit {
            command.env("SEEDDESK_SUPERVISOR_TEST_EXIT", "1");
        }
        if multiple {
            command
                .env(
                    "SEEDDESK_SUPERVISOR_TEST_SECOND_FD",
                    ChildValue::number(second_slot),
                )
                .inherit(second.as_fd(), second_slot);
        }
        let mut prepared = command.prepare().unwrap();
        prepared
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        let mut owner = prepared.spawn().unwrap();
        drop(command);
        drop(inherited);
        drop(second);
        // The descendant publishes its PID by a rename; a whole line is still
        // what this waits for, never only the name.
        let published = || {
            fs::read_to_string(&marker)
                .ok()
                .filter(|text| text.ends_with('\n'))
        };
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        if let Ok(renamed) = seeddesk_wait::Changes::of(marker.parent().unwrap()) {
            let _ = renamed.wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                || published().is_some(),
            );
        }
        let descendant: i32 = published()
            .expect("the detached descendant published its PID")
            .trim()
            .parse()
            .unwrap();
        // Descendant may write its marker before supervisor's spawn returns and drops its fd copy
        // (race/flake). Wait until the fd copy is released rather than asserting immediately.
        let held = || {
            fs::metadata(format!("/proc/{}/fd/{fd}", owner.id()))
                .is_ok_and(|metadata| metadata.ino() == identity)
                || (multiple
                    && fs::metadata(format!("/proc/{}/fd/{second_fd}", owner.id()))
                        .is_ok_and(|metadata| metadata.ino() == second_identity))
        };
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        while held() && !seeddesk_test_seal::hang_guard::passed(deadline) {
            // Another process closing a descriptor announces it to no one;
            // look again.
            thread::yield_now();
        }
        let owner_kept_descriptor = held();
        if !natural_exit {
            unsafe {
                libc::kill(owner.id() as i32, libc::SIGTERM);
            }
        }
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        let _ = seeddesk_wait::child_exit(&mut owner, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        });
        if matches!(owner.try_wait(), Ok(None)) {
            let _ = owner.kill();
            let _ = owner.wait();
            unsafe {
                libc::kill(descendant, libc::SIGKILL);
            }
            panic!("the isolated supervisor did not finish cleanup");
        }
        assert!(
            !std::path::Path::new(&format!("/proc/{descendant}")).exists(),
            "the supervisor left an unreaped detached child"
        );
        assert!(
            !owner_kept_descriptor,
            "the supervisor retained the daemon's inherited descriptor"
        );
    }
}
