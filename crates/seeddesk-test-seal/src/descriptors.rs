//! The fork/exec descriptor window, made deliberate.
//!
//! Every `fork` copies every descriptor the process has open, and the child
//! keeps those copies until its `exec` closes the close-on-exec ones. So a
//! lock, socket, pipe or writable file another thread closes while a spawn is
//! in flight is not gone yet: the child still holds it for as long as it takes
//! to reach its `exec`, which on a loaded machine is seconds.
//!
//! SeedDesk ends such objects explicitly instead of waiting that out — a lock
//! through `LOCK_UN`, a socket through `shutdown` — and never writes a file it
//! will run from a process that forks. [`ForkedDescriptorHolder`] holds that
//! window open on purpose, so a regression test meets it on every run rather
//! than once in a hundred under load, and [`write_executable`] is how a test
//! writes a program it is about to run.

use std::{
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Stdio},
};

/// Child process holding all open fds across fork until dropped (simulating fork-to-exec); uses
/// only async-signal-safe calls after multithreaded fork and reaps on every exit/unwind path.
#[derive(Debug)]
pub struct ForkedDescriptorHolder {
    pid: libc::pid_t,
    release: libc::c_int,
}

impl ForkedDescriptorHolder {
    #[must_use]
    pub fn fork() -> Self {
        let mut sockets = [-1; 2];
        assert_eq!(
            unsafe {
                libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
                    0,
                    sockets.as_mut_ptr(),
                )
            },
            0,
            "create the descriptor holder's release socket pair: {}",
            io::Error::last_os_error()
        );
        let pid = unsafe { libc::fork() };
        assert!(
            pid >= 0,
            "fork the descriptor holder: {}",
            io::Error::last_os_error()
        );
        if pid == 0 {
            // Only async-signal-safe calls are valid in this multithreaded fork.
            unsafe {
                libc::close(sockets[1]);
                let mut byte = 0_u8;
                while libc::read(sockets[0], (&raw mut byte).cast(), 1) < 0
                    && *libc::__errno_location() == libc::EINTR
                {}
                libc::_exit(0);
            }
        }
        unsafe {
            libc::close(sockets[0]);
        }
        Self {
            pid,
            release: sockets[1],
        }
    }
}

impl Drop for ForkedDescriptorHolder {
    fn drop(&mut self) {
        unsafe {
            // A concurrent fork may retain this end. Shutdown ends the socket
            // itself, so those copies cannot keep the child's read alive.
            libc::shutdown(self.release, libc::SHUT_RDWR);
            libc::close(self.release);
            while libc::waitpid(self.pid, std::ptr::null_mut(), 0) < 0 {
                if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
        }
    }
}

/// Write in a child process so concurrent forks do not hold the writable fd and trigger ETXTBSY.
pub fn write_executable(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write as _;

    let mut writer = Command::new("/bin/sh")
        .args([
            "-c",
            "cat > \"$1\" && chmod 0755 \"$1\"", // atomic-write: exempt used only after wait(); callers that replace a live file stage and rename
            "write-executable",
        ])
        .arg(std::ffi::OsStr::from_bytes(path.as_os_str().as_bytes()))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let written = writer
        .stdin
        .take()
        .expect("the writer's standard input is piped")
        .write_all(contents);
    let status = writer.wait()?;
    written?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "writing executable {} failed: {status}",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::OpenOptionsExt;

    #[test]
    fn a_holder_is_released_while_another_child_retains_its_release_descriptor() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        let first = ForkedDescriptorHolder::fork();
        let copy = unsafe { libc::fcntl(first.release, libc::F_DUPFD_CLOEXEC, 0) };
        assert!(copy >= 0);
        let copy = unsafe { OwnedFd::from_raw_fd(copy) };
        let second = ForkedDescriptorHolder::fork();

        // Refuse a close-only release channel before dropping out of order:
        // otherwise the broken implementation would deadlock this regression.
        let mut kind = 0;
        let mut length = std::mem::size_of_val(&kind) as libc::socklen_t;
        assert_eq!(
            unsafe {
                libc::getsockopt(
                    copy.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_TYPE,
                    (&raw mut kind).cast(),
                    &raw mut length,
                )
            },
            0
        );
        assert_eq!(kind, libc::SOCK_STREAM);

        drop(first);
        let mut byte = 0_u8;
        assert_eq!(
            unsafe {
                libc::recv(
                    copy.as_raw_fd(),
                    (&raw mut byte).cast(),
                    1,
                    libc::MSG_DONTWAIT,
                )
            },
            0,
            "shutdown ends every retained copy, without waiting for another holder"
        );
        drop(second);
    }

    #[test]
    fn a_file_written_here_is_busy_while_a_fork_holds_its_writer() {
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("program");
        #[allow(clippy::disallowed_methods)] // atomic-write: exempt models the in-place writer
        {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o755)
                .custom_flags(libc::O_CLOEXEC)
                .open(&program)
                .unwrap();
            std::io::Write::write_all(&mut file, b"#!/bin/sh\nexit 0\n").unwrap();
            let _holder = ForkedDescriptorHolder::fork();
            drop(file);
            let error = Command::new(&program).status().unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
        }
    }

    #[test]
    fn a_file_written_by_a_child_runs_while_a_fork_holds_everything() {
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("program");
        let _holder = ForkedDescriptorHolder::fork();
        write_executable(&program, b"#!/bin/sh\nexit 7\n").unwrap();
        let _another = ForkedDescriptorHolder::fork();
        let status = Command::new(&program).status().unwrap();
        assert_eq!(status.code(), Some(7));
    }
}
