use crate::session::identity::SessionIdentity;
use anyhow::{bail, Context, Result};
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output};
use std::time::Duration;
use std::{env, fs, io};

const BOUNDED_COMMAND: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("controller.bounded_command");
fn prepare_root_command(command: &mut Command) {
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/");
    unsafe {
        command.pre_exec(|| {
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
pub(crate) fn clear_capabilities() -> io::Result<()> {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let header = Header {
        version: 0x2008_0522,
        pid: 0,
    };
    let data = [
        Data {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
        Data {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
    ];
    if unsafe { libc::syscall(libc::SYS_capset, &header, data.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
pub(crate) fn output(command: &mut Command, operation: &str) -> Result<Output> {
    prepare_root_command(command);
    command.output().with_context(|| operation.to_owned())
}

pub(crate) fn require_character_device(
    path: &Path,
    reason: &str,
    repair: &str,
    verify: &str,
    failures: &mut Vec<String>,
) {
    if !fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_char_device()) {
        failures.push(format!(
            "{} is missing or not a character device; {reason}. Repair: {repair}. Verify: {verify}",
            path.display()
        ));
    }
}

pub(crate) fn command_exists(command: &str) -> bool {
    env::var_os("PATH").is_some_and(|paths| {
        env::split_paths(&paths).any(|path| {
            fs::metadata(path.join(command)).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
    })
}

pub(crate) fn status(command: &mut Command) -> bool {
    prepare_root_command(command);
    command.status().is_ok_and(|status| status.success())
}

pub(crate) fn command(command: &mut Command, operation: &str) -> Result<()> {
    prepare_root_command(command);
    let status = command.status().with_context(|| operation.to_owned())?;
    if !status.success() {
        bail!("{operation} failed with {status}");
    }
    Ok(())
}

pub(crate) fn command_output(command: &mut Command, operation: &str) -> Result<String> {
    let output = output(command, operation)?;
    if !output.status.success() {
        bail!(
            "{operation} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn bounded_command_output(
    command: &mut Command,
    operation: &str,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
    identity: Option<&SessionIdentity>,
) -> Result<Output> {
    let output = bounded_output(
        command,
        operation,
        timeout,
        stdout_limit,
        stderr_limit,
        identity,
    )?;
    if !output.status.success() {
        bail!(
            "{operation} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}

pub(crate) fn bounded_output(
    command: &mut Command,
    operation: &str,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
    identity: Option<&SessionIdentity>,
) -> Result<Output> {
    prepare_root_command(command);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let identity = identity.cloned();
    // SAFETY: the callback uses only async-signal-safe libc identity/process
    // operations before exec. All allocation and validation happened above.
    unsafe {
        command.pre_exec(move || {
            // Retain Rust's exec-error pipe until exec, then leave only stdio.
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(identity) = &identity {
                let current_uid = libc::geteuid();
                let current_gid = libc::getegid();
                if current_uid == 0 {
                    if libc::setgroups(0, std::ptr::null()) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::setresgid(identity.gid, identity.gid, identity.gid) != 0
                        || libc::setresuid(identity.uid, identity.uid, identity.uid) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    clear_capabilities()?;
                } else if current_uid != identity.uid || current_gid != identity.gid {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "probe identity does not match the current non-root process",
                    ));
                }
            }
            Ok(())
        });
    }

    let mut child = ProbeChild {
        child: command
            .spawn()
            .with_context(|| format!("run bounded {operation}"))?,
    };
    let mut stdout = child
        .child
        .stdout
        .take()
        .context("bounded command has no stdout pipe")?;
    let mut stderr = child
        .child
        .stderr
        .take()
        .context("bounded command has no stderr pipe")?;
    for descriptor in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
        // SAFETY: both descriptors are live owned pipes.
        let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
        if flags < 0
            || unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
        {
            return Err(io::Error::last_os_error()).context("make probe output nonblocking");
        }
    }
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let bound = BOUNDED_COMMAND.within(timeout);
    let exit = seeddesk_wait::Process::of_child(&child.child)
        .with_context(|| format!("watch bounded {operation} for its exit"))?;
    let status = loop {
        let exited = observe_probe_exit(&child.child)
            .with_context(|| format!("observe bounded {operation}"))?;
        let stdout_ended = drain_probe_output(&mut stdout, &mut stdout_bytes, stdout_limit)
            .with_context(|| {
                format!("{operation} stdout exceeded {stdout_limit} bytes or could not be read")
            })?;
        let stderr_ended = drain_probe_output(&mut stderr, &mut stderr_bytes, stderr_limit)
            .with_context(|| {
                format!("{operation} stderr exceeded {stderr_limit} bytes or could not be read")
            })?;
        if let Some(status) = exited {
            break status;
        }
        // Output to drain, or the command's end, whichever comes first. An
        // output already at its end stays readable, so only the exit is
        // watched once both pipes are.
        let mut watched = vec![(exit.as_fd(), seeddesk_wait::Interest::Readable)];
        for (pipe, ended) in [
            (stdout.as_fd(), stdout_ended),
            (stderr.as_fd(), stderr_ended),
        ] {
            if !ended {
                watched.push((pipe, seeddesk_wait::Interest::Readable));
            }
        }
        if seeddesk_wait::first_ready(&watched, &bound)
            .with_context(|| format!("wait for bounded {operation}"))?
            .is_none()
        {
            bail!(
                "{operation} timed out after {} second(s)",
                timeout.as_secs()
            );
        }
    };
    // Drop signals the still-pinned group before reaping. There are no relay
    // threads or EOF waits for an escaped descendant to keep alive.
    drop(child);
    Ok(Output {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}

struct ProbeChild {
    child: Child,
}

impl Drop for ProbeChild {
    fn drop(&mut self) {
        // The leader has never been reaped, so its process-group ID cannot
        // have been recycled into another chat's process group.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

fn observe_probe_exit(child: &Child) -> io::Result<Option<ExitStatus>> {
    // SAFETY: waitid initializes the signal record, and WNOWAIT retains this
    // exact child's PID until ProbeChild performs group cleanup.
    let mut information: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id(),
            &mut information,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::Interrupted {
            Ok(None)
        } else {
            Err(error)
        };
    }
    if unsafe { information.si_pid() } == 0 {
        return Ok(None);
    }
    let code = unsafe { information.si_status() };
    let raw = match information.si_code {
        libc::CLD_EXITED => code << 8,
        libc::CLD_DUMPED => code | 0x80,
        _ => code,
    };
    Ok(Some(ExitStatus::from_raw(raw)))
}

/// Reads what `reader` holds now: whether it reached its end of file.
fn drain_probe_output(
    reader: &mut impl Read,
    bytes: &mut Vec<u8>,
    maximum: usize,
) -> io::Result<bool> {
    let mut buffer = [0; 16 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(true),
            Ok(count) => {
                if count > maximum.saturating_sub(bytes.len()) {
                    return Err(io::Error::other("probe output exceeds its byte limit"));
                }
                bytes.extend_from_slice(&buffer[..count]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observing_probe_exit_keeps_its_pid_until_group_cleanup() {
        let child = ProbeChild {
            child: Command::new("/bin/true").spawn().unwrap(),
        };
        let pid = child.child.id();
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
        assert!(seeddesk_wait::Process::of_child(&child.child)
            .unwrap()
            .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
            .unwrap());
        let status = observe_probe_exit(&child.child)
            .unwrap()
            .expect("an ended probe is observed");
        assert!(status.success());
        assert!(fs::read_to_string(format!("/proc/{pid}/stat"))
            .unwrap()
            .contains(") Z "));
        drop(child);
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }

    #[test]
    fn a_descendant_holding_probe_output_does_not_hold_completion() {
        let output = bounded_command_output(
            Command::new("/bin/sh").args(["-c", "sleep infinity & printf ready"]),
            "inherited pipe fixture",
            Duration::from_secs(30),
            1024,
            1024,
            None,
        )
        .unwrap();
        assert_eq!(output.stdout, b"ready");
    }

    #[test]
    fn bounded_helpers_close_inherited_non_stdio_descriptors() {
        use std::os::fd::{FromRawFd, OwnedFd};
        let file = tempfile::tempfile().unwrap();
        // Explicitly inheritable, like run.sh's canonical-operation lease.
        let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 100) };
        assert!(fd >= 100);
        let inherited = unsafe { OwnedFd::from_raw_fd(fd) };
        let output = bounded_command_output(
            Command::new("/bin/sh").args([
                "-c",
                // descriptor-path: in-process the child shell checks its own table: the parent's
                // descriptor must be absent there
                &format!("test ! -e /proc/self/fd/{fd} || exit 1; printf stdio"),
            ]),
            "descriptor isolation fixture",
            Duration::from_secs(30),
            1024,
            1024,
            None,
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"stdio");
        assert!(unsafe { libc::fcntl(inherited.as_raw_fd(), libc::F_GETFD) } >= 0);
    }
    #[test]
    fn oversized_probe_output_fails_before_the_child_exits() {
        let error = bounded_command_output(
            Command::new("/bin/sh").args(["-c", "printf too-much-output; sleep infinity"]),
            "oversized fixture",
            Duration::from_secs(30),
            4,
            1024,
            None,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("stdout exceeded"));
    }
}
