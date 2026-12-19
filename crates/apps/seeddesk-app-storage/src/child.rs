//! Cleanup and readiness handoff for owned helpers and session services.

use std::process::Child;

/// Have `command`'s child take the soft descriptor limit this process was
/// born with, as `seeddesk_tool_sandbox::descriptor_limit::for_child` does;
/// this crate does not depend on the sandbox crate.
pub fn restore_descriptor_limit(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: restore_original is async-signal-safe: an atomic load and the
    // getrlimit/setrlimit system calls, with no allocation or lock.
    unsafe {
        command.pre_exec(seeddesk_wait::descriptor_limit::restore_original);
    }
    command
}

/// Runs `command` in idle CPU and I/O scheduling classes via `pre_exec`
/// (`seeddesk_filesystem::background::take_spare_time`) so child threads and subprocesses inherit
/// them. Failures to lower priority are ignored so background work still starts if the system
/// refuses.
pub fn in_spare_time(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: take_spare_time is async-signal-safe: two system calls with
    // arguments on its own stack, and no allocation or lock.
    unsafe {
        command.pre_exec(|| {
            seeddesk_filesystem::background::take_spare_time();
            Ok(())
        });
    }
    command
}

/// How many threads background work may use: half the processors this
/// process may run on, at least one, so the other half stays free for the
/// desktop even before the idle class is considered.
#[must_use]
pub fn spare_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .div_ceil(2)
        .max(1)
}

/// Drop this before joining readers of the child's pipes. The helper must be
/// a single process or own a sandbox that retires its descendants on exit.
pub struct ReapChild<'a>(pub &'a mut Child);

impl Drop for ReapChild<'_> {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Blocks until the service writes byte 1 and closes stdout (or exits if redundant); never call on
/// a window thread.
pub fn start_service(
    mut command: std::process::Command,
    stopped: &crate::wait::Flag,
) -> std::io::Result<bool> {
    use std::io::Read;
    use std::os::fd::AsFd;
    use std::process::Stdio;
    let mut child = restore_descriptor_limit(&mut command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut pipe = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("The service has no readiness pipe."))?;
    {
        let _owned = ReapChild(&mut child);
        loop {
            let ready = crate::wait::first_ready(
                &[
                    (stopped.as_fd(), crate::wait::Interest::Readable),
                    (pipe.as_fd(), crate::wait::Interest::Readable),
                ],
                &crate::wait::Forever,
            )?;
            if ready == Some(0) {
                return Ok(false);
            }
            let mut byte = [0];
            match pipe.read(&mut byte) {
                Ok(0) => return Ok(false),
                Ok(_) if byte[0] == 1 => break,
                Ok(_) => {
                    return Err(std::io::Error::other(
                        "The service refused its readiness handshake.",
                    ))
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        // The ready service has accepted session ownership. Only its reaper
        // retires it now; a view closing cannot kill the shared service.
        std::mem::forget(_owned);
    }
    drop(pipe);
    struct Service(std::process::Child);
    impl Drop for Service {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut service = Service(child);
    std::thread::Builder::new()
        .name("session-service-reaper".into())
        .spawn(move || {
            let _ = service.0.wait();
        })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn a_service_hands_over_only_after_its_explicit_ready_byte() {
        let stop = crate::wait::Flag::new().unwrap();
        for (source, expected) in [
            (
                "import sys; sys.stdout.buffer.write(bytes([1])); sys.stdout.buffer.flush()",
                true,
            ),
            ("pass", false),
        ] {
            let mut command = Command::new("/usr/bin/python3");
            command.args(["-c", source]).stderr(Stdio::null());
            assert_eq!(start_service(command, &stop).unwrap(), expected);
        }
        stop.raise();
        let mut command = Command::new("/usr/bin/sleep");
        command.arg("infinity").stderr(Stdio::null());
        assert!(!start_service(command, &stop).unwrap());
    }

    /// Verifies the parent keeps its own scheduling classes while the child inherits idle CPU/I/O
    /// classes; the child blocks on stdin so the parent can inspect it at rest.
    #[test]
    fn a_child_in_spare_time_runs_in_the_idle_classes() {
        use seeddesk_filesystem::background;
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = in_spare_time(&mut command).spawn().unwrap();
        let owned = ReapChild(&mut child);
        assert!(background::in_spare_time(owned.0.id()).unwrap());
        assert!(
            !background::in_spare_time(std::process::id()).unwrap(),
            "only the child moved"
        );
        drop(owned.0.stdin.take());
        let _ = owned.0.wait();
        assert!(spare_threads() >= 1);
    }

    #[test]
    fn a_helper_is_retired_on_return_and_unwind() {
        for unwind in [false, true] {
            let mut child = Command::new("/usr/bin/sleep")
                .arg("infinity")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _owned = ReapChild(&mut child);
                assert!(!unwind, "a caller failed");
            }));
            let retired = child.try_wait();
            // Even a regression in the guard must not leave this fixture live.
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(result.is_err(), unwind);
            assert!(retired.unwrap().is_some(), "a helper outlived its caller");
        }
    }
}
