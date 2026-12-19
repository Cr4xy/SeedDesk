use super::*;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::rc::Rc;
use std::time::{Duration, Instant};

// A real subprocess fixture needs a hang guard so even a broken kernel fence
// reaches its separate kill/reap cleanup. It asserts no duration or schedule;
// behavior-order assertions use synchronous fakes instead.
fn fixture_stall_guard() -> impl crate::wait::Bound {
    let deadline = Instant::now() + Duration::from_secs(90);
    move || deadline.checked_duration_since(Instant::now())
}

#[test]
fn only_the_exact_single_child_is_admitted() {
    assert!(sole_child(b"42 ", 42));
    assert!(sole_child(b"2147483647 ", 2_147_483_647));
    for bytes in [
        b"".as_slice(),
        b" ",
        b"0 ",
        b"042 ",
        b"43 ",
        b"42",
        b"42 43 ",
        b" 42 ",
        b"+42 ",
        b"42\n",
        b"42949672960 ",
    ] {
        assert!(!sole_child(bytes, 42), "accepted {bytes:?}");
    }
}

#[test]
fn a_foreign_filesystem_is_refused_without_an_alternate_creator_record() {
    require_procfs(rustix::fs::PROC_SUPER_MAGIC).unwrap();
    let error = require_procfs(rustix::fs::PROC_SUPER_MAGIC ^ 1).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert!(error.to_string().contains("genuine Linux procfs"));
}

#[test]
fn the_creator_proof_is_outside_stdio_and_closes_on_exec() {
    use std::os::fd::AsRawFd;
    let creator = creator_record().unwrap();
    assert!(creator.as_raw_fd() >= 3);
    assert!(rustix::io::fcntl_getfd(&creator)
        .unwrap()
        .contains(rustix::io::FdFlags::CLOEXEC));
    assert_eq!(
        rustix::fs::fstatfs(&creator).unwrap().f_type,
        rustix::fs::PROC_SUPER_MAGIC
    );
    // Never close global test-runner stdio to manufacture a low descriptor.
}

#[test]
fn the_fence_is_armed_before_any_birth_linkage_is_read() {
    let events = RefCell::new(Vec::new());
    let mut reads = [b"4".as_slice(), b"2 ", b""].into_iter();
    arm_and_check(
        || {
            events.borrow_mut().push("arm");
            Ok(())
        },
        |buffer| {
            events.borrow_mut().push("read");
            let bytes = reads.next().unwrap();
            buffer[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        },
        42,
    )
    .unwrap();
    assert_eq!(*events.borrow(), ["arm", "read", "read", "read"]);
}

#[test]
fn arming_failure_never_consults_a_linkage_or_grants_exec() {
    let result = arm_and_check(
        || Err(rustix::io::Errno::PERM),
        |_| panic!("a failed arm must refuse exec before reading"),
        42,
    );
    assert_eq!(result, Err(rustix::io::Errno::PERM));
}

#[test]
fn creator_loss_before_or_during_arming_fails_closed_even_when_its_process_lives() {
    // Model the kernel's atomic tasklist transition: reparenting to another
    // live thread empties the ORIGINAL task's list even with unchanged TGID.
    for exited_before_arm in [false, true] {
        let creator_children = RefCell::new(if exited_before_arm {
            b"".as_slice()
        } else {
            b"42 "
        });
        let result = arm_and_check(
            || {
                *creator_children.borrow_mut() = b"";
                Ok(())
            },
            |buffer| {
                let children = creator_children.borrow();
                buffer[..children.len()].copy_from_slice(&children);
                Ok(children.len())
            },
            42,
        );
        assert_eq!(result, Err(rustix::io::Errno::CHILD));
    }
}

#[test]
fn unreadable_or_overlong_linkage_never_grants_exec() {
    assert_eq!(
        arm_and_check(|| Ok(()), |_| Err(rustix::io::Errno::SRCH), 42),
        Err(rustix::io::Errno::SRCH)
    );
    assert_eq!(
        arm_and_check(
            || Ok(()),
            |buffer| {
                buffer.fill(b'4');
                Ok(buffer.len())
            },
            42
        ),
        Err(rustix::io::Errno::CHILD)
    );
}

#[test]
fn an_interrupted_read_keeps_the_fence_and_retries_the_same_linkage() {
    let mut calls = 0;
    arm_and_check(
        || Ok(()),
        |buffer| {
            calls += 1;
            match calls {
                1 => Err(rustix::io::Errno::INTR),
                2 => {
                    buffer[..3].copy_from_slice(b"42 ");
                    Ok(3)
                }
                _ => Ok(0),
            }
        },
        42,
    )
    .unwrap();
    assert_eq!(calls, 3);
}

struct FakeChild {
    events: Rc<RefCell<Vec<&'static str>>>,
    ended: bool,
    interrupted: bool,
}

impl ChildProcess for FakeChild {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.events.borrow_mut().push("try_wait");
        Ok(self.ended.then(|| ExitStatus::from_raw(0)))
    }

    fn kill(&mut self) -> io::Result<()> {
        self.events.borrow_mut().push("kill");
        Ok(())
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        self.events.borrow_mut().push("wait");
        if std::mem::take(&mut self.interrupted) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(ExitStatus::from_raw(9))
    }
}

#[test]
fn cancellation_kills_then_reaps_and_repeated_calls_never_signal_a_reused_pid() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut child = ChildGuard::new(FakeChild {
        events: Rc::clone(&events),
        ended: false,
        interrupted: true,
    });
    let status = child.terminate_and_wait().unwrap();
    assert_eq!(status.signal(), Some(9));
    assert_eq!(child.try_wait().unwrap(), Some(status));
    assert_eq!(child.terminate_and_wait().unwrap(), status);
    drop(child);
    assert_eq!(*events.borrow(), ["try_wait", "kill", "wait", "wait"]);
}

#[test]
fn a_naturally_reaped_child_is_never_signalled_again() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut child = ChildGuard::new(FakeChild {
        events: Rc::clone(&events),
        ended: true,
        interrupted: false,
    });
    assert!(child.try_wait().unwrap().unwrap().success());
    assert!(child.terminate_and_wait().unwrap().success());
    drop(child);
    assert_eq!(*events.borrow(), ["try_wait"]);
}

#[test]
fn unwinding_reaps_before_the_creator_scope_ends() {
    struct Creator(Rc<RefCell<Vec<&'static str>>>);
    impl Drop for Creator {
        fn drop(&mut self) {
            self.0.borrow_mut().push("creator_exit");
        }
    }
    let events = Rc::new(RefCell::new(Vec::new()));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _creator = Creator(Rc::clone(&events));
        let _child = ChildGuard::new(FakeChild {
            events: Rc::clone(&events),
            ended: false,
            interrupted: false,
        });
        panic!("the creator failed");
    }));
    assert!(result.is_err());
    assert_eq!(*events.borrow(), ["kill", "wait", "creator_exit"]);
}

#[test]
fn a_stop_token_raised_before_startup_prevents_the_launch() {
    let stopped = Arc::new(crate::wait::Flag::new().unwrap());
    stopped.raise();
    let command = CommandSpec::new("/a-helper-that-must-not-be-started").unwrap();
    let error = match OwnedChild::spawn_stoppable(command, stopped) {
        Ok(_) => panic!("a cancelled startup must not launch"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn observing_a_reap_receipt_does_not_turn_drop_into_cancellation() {
    for nonblocking in [false, true] {
        for explicitly_stopped in [false, true] {
            let stopped = Arc::new(crate::wait::Flag::new().unwrap());
            let (receipt, result) = mpsc::channel();
            let status = ExitStatus::from_raw(0);
            // Supply an already-settled receipt synchronously so both public
            // observation paths are tested without scheduling assumptions.
            receipt.send(Ok(status)).unwrap();
            let mut child = OwnedChild {
                started: Started {
                    id: 0,
                    stdin: None,
                    stdout: None,
                    stderr: None,
                },
                stopped: Arc::clone(&stopped),
                result,
                worker: None,
                status: None,
            };
            if nonblocking {
                assert_eq!(child.try_wait().unwrap(), Some(status));
            } else {
                assert_eq!(child.wait().unwrap(), status);
            }
            if explicitly_stopped {
                child.request_stop();
            }
            drop(child);
            assert_eq!(stopped.is_raised(), explicitly_stopped);
        }
    }
}

#[test]
fn a_foreground_child_remains_live_after_spawn_returns_and_cancel_reaps_it() {
    struct Fixture(OwnedChild);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.terminate_and_wait();
        }
    }
    let mut command = CommandSpec::new("/usr/bin/cat").unwrap();
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let stopped = Arc::new(crate::wait::Flag::new().unwrap());
    let mut fixture = Fixture(OwnedChild::spawn_stoppable(command, Arc::clone(&stopped)).unwrap());
    let child = &mut fixture.0;
    let mut input = child.take_stdin().unwrap();
    let mut output = child.take_stdout().unwrap();
    input.write_all(b"ready\n").unwrap();
    assert!(crate::wait::ready(
        &output,
        crate::wait::Interest::Readable,
        &fixture_stall_guard()
    )
    .unwrap());
    let mut line = [0; 6];
    output.read_exact(&mut line).unwrap();
    assert_eq!(&line, b"ready\n");
    stopped.raise();
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(9));
    assert_eq!(child.terminate_and_wait().unwrap(), status);
}

#[test]
fn wait_closes_untaken_stdin_so_the_child_can_finish() {
    struct Fixture(OwnedChild);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.terminate_and_wait();
        }
    }
    struct Watchdog {
        finished: Arc<crate::wait::Flag>,
        thread: Option<JoinHandle<bool>>,
    }
    impl Drop for Watchdog {
        fn drop(&mut self) {
            self.finished.raise();
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    let mut command = CommandSpec::new("/usr/bin/cat").unwrap();
    command.stdin(Stdio::piped());
    let mut fixture = Fixture(OwnedChild::spawn(command).unwrap());
    let finished = Arc::new(crate::wait::Flag::new().unwrap());
    let observed = Arc::clone(&finished);
    let stop = Arc::clone(&fixture.0.stopped);
    let mut watchdog = Watchdog {
        finished,
        thread: Some(std::thread::spawn(move || {
            // This independent guard interrupts a broken wait through its
            // exact retained child. It never supplies the expected outcome.
            let completed = crate::wait::ready(
                &*observed,
                crate::wait::Interest::Readable,
                &fixture_stall_guard(),
            )
            .unwrap_or(false);
            if !completed {
                stop.raise();
            }
            completed
        })),
    };
    // In particular, never take_stdin: wait itself must release this writer.
    let status = fixture.0.wait().unwrap();
    watchdog.finished.raise();
    let completed = watchdog.thread.take().unwrap().join().unwrap();
    assert!(completed, "wait needed the fixture's emergency stop");
    assert!(status.success(), "cat did not finish naturally on EOF");
}

#[test]
fn retiring_the_creating_thread_kills_its_child_while_the_process_stays_alive() {
    // This fixture deliberately transfers the private guard instead of
    // retaining its creator, to exercise the kernel half of the contract.
    // The receiver/channel own cleanup even if either test thread unwinds.
    let (sender, receiver) = mpsc::sync_channel(1);
    let creator = std::thread::spawn(move || {
        let mut specification = CommandSpec::new("/usr/bin/cat").unwrap();
        specification.stdin(Stdio::piped());
        let child = spawn_child(specification);
        let _ = sender.send(child);
    });
    creator.join().unwrap();
    let mut child = receiver.recv().unwrap().unwrap();
    let status = crate::wait::child_exit(&mut child.process, &fixture_stall_guard()).unwrap();
    // Preserve the observation before cleanup: if the fence failed, the
    // guard kills/reaps separately while the assertion still fails.
    child.status = status;
    let status = status.expect("the child's creating thread ended without killing it");
    assert_eq!(status.signal(), Some(9));
}

#[test]
fn a_retired_creator_inode_cannot_authorize_a_different_thread_to_spawn() {
    // Move the configured hook out of a thread that has already ended. Its
    // held proc inode must not turn into the live process's children list.
    let creator =
        std::thread::spawn(|| fenced_command(CommandSpec::new("/usr/bin/cat").unwrap()).unwrap());
    let mut command = creator.join().unwrap();
    let result = command.spawn().map(ChildGuard::new);
    assert!(
        matches!(&result, Err(error) if error.raw_os_error() == Some(rustix::io::Errno::CHILD.raw_os_error()))
    );
}

#[test]
fn a_search_path_is_not_an_owned_executable_identity() {
    assert!(CommandSpec::new("cat").is_err());
}
