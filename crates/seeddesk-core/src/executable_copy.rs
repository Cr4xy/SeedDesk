//! Copying a file this process will run, from a child process.
//!
//! Every `fork` copies every descriptor open at that moment, and the child
//! keeps its copies until its own `exec`. Linux refuses to execute a file any
//! process holds open for writing (`ETXTBSY`), so a program written by a
//! process that forks — the broker, a controller copying several artifacts at
//! once — cannot run until every child forked during the write has reached its
//! exec, and no operation ends another process's copy of a descriptor. A copy
//! made by [`command`] is written by the child alone, which has exited when the
//! caller reads its status: the caller hands it the source for reading and
//! never holds the destination open for writing at all.

use std::{
    ffi::{CString, OsString},
    io,
    os::unix::{ffi::OsStrExt, process::CommandExt},
    path::Path,
    process::Command,
};

/// Try an independent copy-on-write inode without holding a writable
/// descriptor in the caller. A clone refusal is a spawn error; the caller
/// can use the ordinary bounded copier without changing its semantics.
pub fn clone_command(target: &Path) -> io::Result<Command> {
    let target = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "clone target contains NUL"))?;
    let mut command = Command::new("/usr/bin/true");
    command.env_clear();
    // After fork, use only raw async-signal-safe syscalls. The parent never
    // opens the destination, and true's exec closes the child's descriptor.
    unsafe {
        command.pre_exec(move || {
            let fd = libc::open(
                target.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            );
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(fd, libc::FICLONE, libc::STDIN_FILENO) < 0 {
                let error = io::Error::last_os_error();
                libc::close(fd);
                // Only this successful exclusive create may unlink here.
                libc::unlink(target.as_ptr());
                return Err(error);
            }
            libc::close(fd);
            Ok(())
        });
    }
    crate::descriptor_limit::for_child(&mut command);
    Ok(command)
}

pub const COPIER_PATH: &str = "/usr/bin/dd";

/// With limit, copies at most limit + 1 bytes so callers can detect oversized inputs by checking
/// final length > limit.
#[must_use]
pub fn command(target: &Path, limit: Option<u64>) -> Command {
    let mut destination = OsString::from("of=");
    destination.push(target);
    let mut command = Command::new("/bin/sh");
    command
        .env_clear()
        .arg("-c")
        .arg(format!("umask 077 && exec {COPIER_PATH} \"$@\""))
        .arg("seeddesk-executable-copy")
        .arg(destination)
        .args(["conv=excl", "bs=65536", "status=none"]);
    if let Some(limit) = limit {
        command
            .arg("iflag=count_bytes")
            .arg(format!("count={}", limit.saturating_add(1)));
    }
    crate::descriptor_limit::for_child(&mut command);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_test_seal::descriptors::ForkedDescriptorHolder;
    use std::{fs, os::unix::fs::PermissionsExt, process::Stdio};

    fn copy(source: &Path, target: &Path, limit: Option<u64>) -> std::process::Output {
        command(target, limit)
            .stdin(Stdio::from(fs::File::open(source).unwrap()))
            .output()
            .unwrap()
    }

    #[test]
    fn a_clone_or_its_copy_fallback_has_no_writer_held_by_the_parent() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        seeddesk_atomic_file::write(&source, b"#!/bin/sh\nexit 7\n").unwrap();
        let target = directory.path().join("target");
        let mut cloner = clone_command(&target).unwrap();
        cloner.stdin(Stdio::from(fs::File::open(&source).unwrap()));
        match cloner.spawn() {
            Ok(mut child) => {
                let _during = ForkedDescriptorHolder::fork();
                assert!(child.wait().unwrap().success());
            }
            Err(_) => {
                assert!(
                    !target.exists(),
                    "a refused clone removes only its newly created target"
                );
                assert!(copy(&source, &target, Some(100)).status.success());
            }
        }
        let _after = ForkedDescriptorHolder::fork();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(Command::new(&target).status().unwrap().code(), Some(7));
        fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&source)
            .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"#!/bin/sh\nexit 7\n");
        let refused = clone_command(&target)
            .unwrap()
            .stdin(Stdio::from(fs::File::open(&source).unwrap()))
            .spawn();
        assert_eq!(refused.unwrap_err().raw_os_error(), Some(libc::EEXIST));
        assert_eq!(fs::read(&target).unwrap(), b"#!/bin/sh\nexit 7\n");
    }

    #[test]
    fn a_copy_runs_while_a_fork_taken_during_it_holds_everything() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        seeddesk_atomic_file::write(&source, b"#!/bin/sh\nexit 7\n").unwrap();
        let target = directory.path().join("target");
        let mut child = command(&target, None)
            .stdin(Stdio::from(fs::File::open(&source).unwrap()))
            .spawn()
            .unwrap();
        let _during = ForkedDescriptorHolder::fork();
        assert!(child.wait().unwrap().success());
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        let _after = ForkedDescriptorHolder::fork();
        let status = Command::new(&target).status().unwrap();
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn a_copy_is_exclusive_private_and_stops_one_byte_past_its_limit() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        seeddesk_atomic_file::write(&source, b"0123456789").unwrap();

        let whole = directory.path().join("whole");
        assert!(copy(&source, &whole, Some(10)).status.success());
        assert_eq!(fs::read(&whole).unwrap(), b"0123456789");
        assert_eq!(
            fs::metadata(&whole).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let cut = directory.path().join("cut");
        assert!(copy(&source, &cut, Some(4)).status.success());
        assert_eq!(fs::read(&cut).unwrap(), b"01234");

        let unlimited = directory.path().join("unlimited");
        assert!(copy(&source, &unlimited, None).status.success());
        assert_eq!(fs::read(&unlimited).unwrap(), b"0123456789");

        let refused = copy(&source, &whole, Some(10));
        assert!(!refused.status.success());
        assert!(!refused.stderr.is_empty(), "the refusal says why");
        assert_eq!(fs::read(&whole).unwrap(), b"0123456789");
    }
}
