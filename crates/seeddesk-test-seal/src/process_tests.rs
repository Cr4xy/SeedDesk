use super::*;
use std::io::BufRead;

#[test]
fn ownership_walk_follows_observed_adoption_when_an_intermediate_parent_is_reaped() {
    // The child remains held, but two intermediate parents disappear between
    // the child's parent read and the following ancestor read. The old walk
    // stopped at the first ENOENT and refused this still-owned process.
    let mut reads = Vec::new();
    assert!(reaches_owner(10, 1, |pid| {
        reads.push(pid);
        match reads.as_slice() {
            [10] => Ok(20),
            [10, 20] => Ok(30),
            [10, 20, 30] | [10, 20, 30, 20] => Err(io::Error::from_raw_os_error(libc::ENOENT)),
            [10, 20, 30, 20, 10] => Ok(1),
            _ => panic!("unexpected ancestry read {reads:?}"),
        }
    }));
    assert_eq!(reads, [10, 20, 30, 20, 10]);
}

#[test]
fn ownership_walk_never_accepts_a_missing_foreign_or_unreadable_chain() {
    for errno in [libc::ENOENT, libc::ESRCH, libc::EACCES] {
        assert!(!reaches_owner(10, 1, |pid| match pid {
            10 => Ok(20),
            20 => Err(io::Error::from_raw_os_error(errno)),
            _ => panic!("unexpected ancestor"),
        }));
    }
    // A changed edge is not ownership: the newly adopted parent must itself
    // reach the exact retained boundary. Nor may a cycle escape the bound.
    let mut child_reads = 0;
    assert!(!reaches_owner(10, 1, |pid| match pid {
        10 => {
            child_reads += 1;
            Ok(if child_reads == 1 { 20 } else { 30 })
        }
        20 => Err(io::Error::from_raw_os_error(libc::ENOENT)),
        30 => Ok(0),
        _ => panic!("unexpected ancestor"),
    }));
    assert!(!reaches_owner(10, 1, |pid| Ok(if pid == 10 {
        20
    } else {
        10
    })));
}

/// The unrelated wait-status witness is a leaf, but must still be reaped if
/// an assertion about the owner panics before its explicit wait.
struct WaitWitness(Child);

impl Drop for WaitWitness {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn python(body: &str) -> ProcessSpec {
    ProcessSpec::new("/usr/bin/python3", "/tmp")
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(body)
}

fn started(process: &mut OwnedProcess) -> Birth {
    let guard = crate::hang_guard::deadline(WATCHDOG);
    loop {
        if let Some(birth) = process.snapshot().unwrap().principal {
            return birth;
        }
        process.wait_readable(guard).unwrap();
    }
}

#[test]
fn holding_and_cancelling_startup_runs_no_program() {
    crate::seal_test!();
    let mut owner =
        OwnedProcess::spawn_held(python("raise RuntimeError('must never execute')")).unwrap();
    assert_eq!(owner.snapshot().unwrap().principal, None);
    let supervisor = owner.supervisor();
    owner.cancel().unwrap();
    let result = owner.finish().unwrap();
    assert!(result.complete);
    assert!(result.cancelled);
    assert_eq!(result.principal, None);
    assert!(!supervisor.exists());
}

#[test]
fn missing_program_is_a_spawn_failure_after_owned_retirement() {
    crate::seal_test!();
    let mut owner =
        OwnedProcess::spawn_held(ProcessSpec::new("/no-owned-program", "/tmp")).unwrap();
    owner.release().unwrap();
    assert!(owner
        .finish()
        .unwrap_err()
        .to_string()
        .contains("could not be started"));
    let result = owner.snapshot().unwrap();
    assert!(result.spawn_failed && result.complete);
    assert_eq!(
        result.spawn_errno,
        Some(libc::ENOENT),
        "another startup defect masked the missing executable"
    );
    assert_eq!(result.principal, None);
    assert!(!owner.supervisor().exists());
}

#[test]
fn descriptors_and_normal_completion_belong_to_the_actual_program() {
    crate::seal_test!();
    let (mut peer, child) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(WATCHDOG)).unwrap();
    let mut owner = OwnedProcess::spawn_held(
        python("import os,sys\nb=os.read(0,4)\nos.write(1,b.upper())\nsys.exit(7)")
            .stdin(child.try_clone().unwrap().into())
            .stdout(child.into()),
    )
    .unwrap();
    owner.release().unwrap();
    peer.write_all(b"test").unwrap();
    let mut result = [0; 4];
    peer.read_exact(&mut result).unwrap();
    assert_eq!(&result, b"TEST");
    let state = owner.finish().unwrap();
    assert_eq!(state.exit_code, Some(7));
    assert!(state.complete);
    assert!(!state.principal.unwrap().exists());
    assert!(
        owner.pin_descendant(state.principal.unwrap()).is_err(),
        "retired ownership cannot authenticate a later process"
    );
    assert_eq!(
        peer.read(&mut result).unwrap(),
        0,
        "the custodian retained the program's stream"
    );
}

const ESCAPED_CHILD: &str = r#"
import os, signal
from pathlib import Path
reader, writer = os.pipe()
if os.fork() == 0:
    os.close(reader)
    os.setsid()
    if os.fork() != 0:
        os._exit(0)
    birth = Path('/proc/self/stat').read_text().rpartition(')')[2].split()[19]
    os.write(1, f'{os.getpid()} {birth}\n'.encode())
    os.write(writer, b'R')
    os.close(writer)
    while True: signal.pause()
os.close(writer)
assert os.read(reader, 1) == b'R'
os.close(reader)
assert os.read(0, 1) == b'X'
"#;

fn tree() -> (OwnedProcess, UnixStream, Birth) {
    let (peer, child) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(WATCHDOG)).unwrap();
    let mut owner = OwnedProcess::spawn_held(
        python(ESCAPED_CHILD)
            .stdin(child.try_clone().unwrap().into())
            .stdout(child.into()),
    )
    .unwrap();
    owner.release().unwrap();
    let mut row = String::new();
    std::io::BufReader::new(peer.try_clone().unwrap())
        .read_line(&mut row)
        .unwrap();
    let (pid, ticks) = row.trim().split_once(' ').unwrap();
    let descendant = owner
        .pin_descendant(parse_birth(pid, ticks).unwrap())
        .unwrap()
        .birth();
    assert!(descendant.exists());
    (owner, peer, descendant)
}

fn adopted_child_retires_before_principal_release(exit: &str, status: i32) {
    let (mut peer, child) = UnixStream::pair().unwrap();
    let guard = crate::hang_guard::deadline(WATCHDOG);
    let remaining = guard.saturating_duration_since(crate::hang_guard::now());
    peer.set_read_timeout(Some(remaining)).unwrap();
    peer.set_write_timeout(Some(remaining)).unwrap();
    let body = format!(
        r#"
import os, signal
from pathlib import Path
reader, writer = os.pipe()
parent = os.fork()
if parent == 0:
    os.close(writer)
    if os.fork() != 0:
        os._exit(0)
    os.setsid()
    birth = Path('/proc/self/stat').read_text().rpartition(')')[2].split()[19]
    os.write(1, f'{{os.getpid()}} {{birth}}\n'.encode())
    assert os.read(reader, 1) == b'X'
    os._exit(0)
os.close(reader)
assert os.waitpid(parent, 0)[1] == 0
assert os.read(0, 1) == b'R'
os.write(writer, b'X')
os.close(writer)
assert os.read(0, 1) == b'F'
{exit}
"#
    );
    let mut owner = OwnedProcess::spawn_held(
        python(&body)
            .stdin(child.try_clone().unwrap().into())
            .stdout(child.into()),
    )
    .unwrap();
    owner.release().unwrap();
    let principal = started(&mut owner);
    let mut row = String::new();
    std::io::BufReader::new(peer.try_clone().unwrap())
        .read_line(&mut row)
        .unwrap();
    let (pid, ticks) = row.trim().split_once(' ').unwrap();
    let adopted = owner
        .pin_descendant(parse_birth(pid, ticks).unwrap())
        .unwrap();
    owner.pause().unwrap();
    assert!(
        !adopted.exited().unwrap(),
        "active reaping killed a live child"
    );
    owner.resume().unwrap();
    peer.write_all(b"R").unwrap();
    // The parent can only leave its held read after this assertion. Namespace
    // teardown cannot supply the child's reaping as an accidental substitute.
    adopted.wait_retired().unwrap();
    assert!(principal.exists());
    assert_eq!(owner.snapshot().unwrap().exit_code, None);
    peer.write_all(b"F").unwrap();
    let finished = owner.finish().unwrap();
    assert_eq!(finished.exit_code, Some(status));
    assert!(finished.complete && !finished.cancelled && !finished.worker_failed);
    assert!(!principal.exists() && !adopted.birth().exists());
}

#[test]
fn adopted_child_is_reaped_while_live_principal_retains_its_nonzero_status() {
    crate::seal_test!();
    adopted_child_retires_before_principal_release("os._exit(23)", 23);
}

#[test]
fn adopted_child_is_reaped_while_live_principal_retains_its_signal_status() {
    crate::seal_test!();
    adopted_child_retires_before_principal_release(
        "os.kill(os.getpid(), signal.SIGTERM)",
        -libc::SIGTERM,
    );
}

#[test]
fn abrupt_principal_exit_reaps_a_live_double_fork_in_another_session() {
    crate::seal_test!();
    let (mut owner, _peer, descendant) = tree();
    let principal = started(&mut owner);
    // The principal remains our custodian's unreaped child, so its numeric
    // PID cannot be reused until the custodian observes this exact death.
    assert!(principal.exists());
    unsafe {
        libc::kill(principal.pid as i32, libc::SIGKILL);
    }
    let result = owner.finish().unwrap();
    assert_eq!(result.exit_code, Some(-libc::SIGKILL));
    assert!(result.complete);
    assert!(!principal.exists() && !descendant.exists());
}

#[test]
fn dropping_ownership_reaps_detached_children_without_an_application_reply() {
    crate::seal_test!();
    let (mut owner, _peer, descendant) = tree();
    let principal = started(&mut owner);
    let supervisor = owner.supervisor();
    drop(owner);
    assert!(!principal.exists() && !descendant.exists() && !supervisor.exists());
}

#[test]
fn killed_custodian_reports_failure_but_kernel_retires_its_entire_namespace() {
    crate::seal_test!();
    let (mut owner, _peer, descendant) = tree();
    let principal = started(&mut owner);
    let supervisor = owner.supervisor();
    let worker = &owner.worker.as_ref().unwrap().pidfd;
    // The custodian cannot run its finally handler. Its PID namespace must
    // still retire the detached grandchild before the wrapper's wait ends.
    unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            worker.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        );
    }
    assert!(
        owner.finish().is_err(),
        "missing custodian completion is never a passing receipt"
    );
    assert!(!principal.exists() && !descendant.exists() && !supervisor.exists());
    assert!(
        owner.reaped,
        "protocol failure skipped the independent reap"
    );
}

#[test]
fn killed_and_reaped_transferred_wrapper_still_awaits_namespace_retirement() {
    crate::seal_test!();
    let (mut owner, _peer, descendant) = tree();
    let principal = started(&mut owner);
    let worker = owner.worker.as_ref().unwrap().birth();
    let mut broker_child = owner.take_child();
    broker_child.kill().unwrap();
    assert!(!broker_child.wait().unwrap().success());
    assert!(
        owner.finish().is_err(),
        "a dead wrapper cannot supply completion evidence"
    );
    assert!(owner.retired && owner.reaped);
    assert!(!worker.exists() && !principal.exists() && !descendant.exists());
}

#[test]
fn malformed_control_retires_descendants_and_preserves_the_failure() {
    crate::seal_test!();
    let (mut owner, _peer, descendant) = tree();
    let principal = started(&mut owner);
    owner.control.write_all(b"?").unwrap();
    assert!(
        owner.finish().is_err(),
        "custodian failure cannot become successful completion"
    );
    assert!(owner.retired && owner.reaped);
    assert!(!principal.exists() && !descendant.exists());
}

#[test]
fn transferred_failed_custodian_stays_failed_after_the_broker_consumed_its_status() {
    crate::seal_test!();
    let (mut owner, _peer, descendant) = tree();
    let principal = started(&mut owner);
    let worker = owner.worker.as_ref().unwrap().birth();
    let mut broker_child = owner.take_child();
    owner.control.write_all(b"?").unwrap();
    assert_eq!(broker_child.wait().unwrap().code(), Some(1));
    let error = owner
        .finish()
        .expect_err("a consumed wait status must not erase custodian failure");
    assert!(error.to_string().contains("custodian failed"));
    let state = owner.snapshot().unwrap();
    assert!(state.worker_failed && state.complete);
    assert!(owner.retired && owner.reaped);
    assert!(!worker.exists() && !principal.exists() && !descendant.exists());
}

#[test]
fn default_stdin_and_the_seals_private_device_nodes_work_inside_the_allocation() {
    crate::seal_test!();
    let mut owner = OwnedProcess::spawn_held(python(
        r#"
import os
assert os.read(0, 1) == b''
with open('/dev/null', 'r+b', buffering=0) as null:
    assert null.read(1) == b''
    assert null.write(b'discarded') == 9
with open('/dev/zero', 'rb', buffering=0) as zero:
    assert zero.read(3) == b'\0\0\0'
assert not os.path.exists('/dev/dri')
assert not os.path.exists('/dev/snd')
"#,
    ))
    .unwrap();
    owner.release().unwrap();
    let state = owner.finish().unwrap();
    assert_eq!(state.exit_code, Some(0));
    assert!(state.complete && !state.spawn_failed && !state.worker_failed);
}

#[test]
fn explicit_descriptor_is_preserved_at_its_original_number() {
    crate::seal_test!();
    let (mut peer, child) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(WATCHDOG)).unwrap();
    let descriptor = child.as_raw_fd();
    let mut owner = OwnedProcess::spawn_held(
        python(&format!("import os\nos.write({descriptor}, b'held-fd')")).pass_fd(child.into()),
    )
    .unwrap();
    owner.release().unwrap();
    let mut bytes = [0; 7];
    peer.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"held-fd");
    assert_eq!(owner.finish().unwrap().exit_code, Some(0));
}

#[test]
fn nested_namespace_receipt_pins_the_allocation_visible_pid_and_reaps_it() {
    crate::seal_test!();
    let (peer, child) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(WATCHDOG)).unwrap();
    let mut owner = OwnedProcess::spawn_held(python(r#"
import os, socket, struct, subprocess
from pathlib import Path
reader, writer = socket.socketpair()
reader.setsockopt(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)
script = f'import os,signal; os.write({writer.fileno()}, b"R"); signal.pause()'
child = subprocess.Popen(['/usr/bin/bwrap', '--unshare-user', '--unshare-pid', '--as-pid-1', '--die-with-parent', '--bind', '/', '/', '--proc', '/proc', '--', '/usr/bin/python3', '-I', '-B', '-c', script], pass_fds=(writer.fileno(),))
writer.close()
message, controls, _, _ = reader.recvmsg(1, socket.CMSG_SPACE(12))
assert message == b'R'
credentials = next(data for level, kind, data in controls if level == socket.SOL_SOCKET and kind == socket.SCM_CREDENTIALS)
pid, _, _ = struct.unpack('3i', credentials)
ticks = Path(f'/proc/{pid}/stat').read_text().rpartition(')')[2].split()[19]
os.write(1, f'{pid} {ticks}\n'.encode())
assert os.read(0, 1) == b'X'
"#).stdin(child.try_clone().unwrap().into()).stdout(child.into())).unwrap();
    owner.release().unwrap();
    let mut row = String::new();
    std::io::BufReader::new(peer.try_clone().unwrap())
        .read_line(&mut row)
        .unwrap();
    let (pid, ticks) = row.trim().split_once(' ').unwrap();
    let identity = owner
        .pin_descendant(parse_birth(pid, ticks).unwrap())
        .unwrap();
    assert!(!identity.exited().unwrap());
    owner.cancel().unwrap();
    assert!(owner.finish().unwrap().complete);
    identity.wait_retired().unwrap();
    assert!(!identity.birth().exists());
}

#[test]
fn transferred_wait_authority_finishes_after_the_broker_reaped_the_same_child() {
    crate::seal_test!();
    let mut owner = OwnedProcess::spawn_held(python("pass")).unwrap();
    let mut broker_child = owner.take_child();
    owner.release().unwrap();
    let status = broker_child.wait().unwrap();
    assert!(
        status.success(),
        "broker observed {status}; client evidence {:?}",
        owner.snapshot()
    );
    // Open a different child before finishing. The old pidfd is the wait
    // authority: completion may not consume this child's wait status.
    let mut other = WaitWitness(Command::new("/bin/true").spawn().unwrap());
    // Model PID reuse directly while keeping the kernel authority unchanged.
    // A numeric-wait implementation steals this new child's wait status.
    owner.pid = other.0.id();
    assert!(owner.finish().unwrap().complete);
    assert!(other.0.wait().unwrap().success());
}

/// Starts a child in its own process group, says so, then reports the
/// child's death the moment it can see it: when the child's end of a pipe
/// closes, which happens early in its exit, before it can even be waited for.
const CHILD_WATCHER: &str = "import os, subprocess, sys\n\
read, write = os.pipe()\n\
child = subprocess.Popen([sys.executable, '-I', '-c', 'import signal; signal.pause()'], pass_fds=(write,))\n\
os.close(write)\n\
os.write(1, b'ready\\n')\n\
os.read(read, 1)\n\
os.write(1, b'saw the child die\\n')\n";

#[test]
fn cancelling_ends_the_whole_program_before_it_can_observe_its_childs_death() {
    crate::seal_test!();
    // Ended child first, a parent survives its child long enough to see the
    // death and report it as the child's own, as an autostart launch helper
    // does; the broker ends the whole process group at once instead.
    for attempt in 0..10 {
        let (peer, child) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(WATCHDOG)).unwrap();
        let mut owner =
            OwnedProcess::spawn_held(python(CHILD_WATCHER).stdout(child.into())).unwrap();
        owner.release().unwrap();
        let mut reader = std::io::BufReader::new(peer);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        owner.cancel().unwrap();
        assert!(owner.finish().unwrap().cancelled);
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        assert_eq!(
            rest, "",
            "attempt {attempt}: the program outlived its child"
        );
    }
}

#[test]
fn closing_application_stdin_releases_its_only_copy_before_process_exit() {
    crate::seal_test!();
    let (mut peer, child) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(WATCHDOG)).unwrap();
    let mut owner = OwnedProcess::spawn_held(
        python("import os,signal\nos.close(0)\nwhile True: signal.pause()").stdin(child.into()),
    )
    .unwrap();
    owner.release().unwrap();
    let principal = started(&mut owner);
    let mut byte = [0];
    assert_eq!(
        peer.read(&mut byte).unwrap(),
        0,
        "an inherited duplicate kept stdin open"
    );
    assert!(principal.exists(), "EOF must precede application exit");
    owner.cancel().unwrap();
    assert!(owner.finish().unwrap().complete);
    assert!(!principal.exists());
}
