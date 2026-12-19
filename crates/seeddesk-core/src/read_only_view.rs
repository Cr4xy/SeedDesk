//! Read-only views of files a caller opened: a descriptor of exactly the same
//! object, reached through a read-only mount that no longer exists.
//!
//! [`make`] runs one short Bubblewrap sandbox for all of a call's files. The
//! sandbox binds each file by its descriptor, read-only, at a neutral path of
//! its own (`/tmp/seeddesk-view/<i>`), never as a folder above it and never at
//! its host path. A sender program inside ([`send`]) opens every bound path
//! for reading and hands the descriptors back over a socket. Once the sandbox
//! has exited its mounts are gone, so a view:
//!
//! - reads, seeks and maps the file like the original, and can be opened
//!   again for reading;
//! - cannot be written, truncated, re-moded or re-timed and takes no extended
//!   attribute: its mount is read-only, also when it is opened again through
//!   `/proc/self/fd`;
//! - leads to no path: its `/proc/self/fd` name reads `/`, which is also why
//!   the document portal refuses to register it.
//!
//! Bubblewrap finds a bound descriptor's object through the name the kernel
//! gives for it at mount time and does not compare what it mounted with the
//! descriptor. So the views are compared with the originals afterwards
//! ([`check_views`]): the same object, a regular file of the same size, opened
//! read-only, on a read-only mount. That comparison, not Bubblewrap, is what
//! makes a view the very object the caller opened.
//!
//! Every descriptor the Mutator hands an app goes through [`make`], never the
//! file it opened. A desktop service relay makes the same views off the
//! broker loop and queues them on a fresh socket only it can write.

use std::{
    ffi::OsString,
    fmt,
    fs::File,
    io::{self, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    process::{Command, ExitStatus, Stdio},
};

/// The first argument of the Mutator's program when it runs as the sender
/// inside the sandbox [`make`] builds.
pub const READ_ONLY_VIEW_ARGUMENT: &str = "--seeddesk-read-only-view";

const BUBBLEWRAP: &str = "/usr/bin/bwrap";
const SENDER: &str = "/tmp/seeddesk-view-sender";
const VIEWS: &str = "/tmp/seeddesk-view";
const ERROR_LINE_CHARACTERS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewError {
    /// The index in `files` of the file the refusal concerns. Only the
    /// comparison of each view with its original knows that; every failure
    /// of the run as a whole has `None`.
    pub file: Option<usize>,
    pub reason: String,
}

impl ViewError {
    fn run(reason: impl Into<String>) -> Self {
        Self {
            file: None,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for ViewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for ViewError {}

/// Build read-only views of `files` in order via `sender` (invoked with `sender_arguments` before
/// [`READ_ONLY_VIEW_ARGUMENT`]).
/// `run` spawns and awaits the command keeping its stdio so a chat host can register the child with
/// its reaper; `make` neither spawns nor waits.
pub fn make(
    files: &[File],
    sender: impl AsFd,
    sender_arguments: &[OsString],
    run: impl FnOnce(&mut Command) -> io::Result<ExitStatus>,
) -> Result<Vec<File>, ViewError> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let setup = |error: io::Error| ViewError::run(format!("could not be made read-only: {error}"));
    let (receiver, sender_socket) = rustix::net::socketpair(
        rustix::net::AddressFamily::UNIX,
        rustix::net::SocketType::SEQPACKET,
        rustix::net::SocketFlags::CLOEXEC,
        None,
    )
    .map_err(|error| setup(error.into()))?;
    let errors =
        rustix::fs::memfd_create("seeddesk-read-only-view", rustix::fs::MemfdFlags::CLOEXEC)
            .map_err(|error| setup(error.into()))?;
    let errors = File::from(errors);

    let mut command = crate::sandbox::namespace_command(BUBBLEWRAP);
    command.args([
        "--die-with-parent",
        "--unshare-all",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--ro-bind",
        "/",
        "/",
        "--tmpfs",
        "/tmp",
    ]);
    // Bubblewrap consumes each --ro-bind-fd source, so each bind gets a
    // private duplicate; the caller's descriptors stay as they are.
    let mut handed = Vec::with_capacity(files.len() + 2);
    let duplicate =
        rustix::io::fcntl_dupfd_cloexec(sender.as_fd(), 3).map_err(|error| setup(error.into()))?;
    command
        .arg("--ro-bind-fd")
        .arg(duplicate.as_raw_fd().to_string())
        .arg(SENDER);
    handed.push(duplicate);
    // Bind each file individually at a neutral path; binding a parent dir or host path preserves
    // host paths on rootfs.
    for (index, file) in files.iter().enumerate() {
        let duplicate =
            rustix::io::fcntl_dupfd_cloexec(file, 3).map_err(|error| setup(error.into()))?;
        command
            .arg("--ro-bind-fd")
            .arg(duplicate.as_raw_fd().to_string())
            .arg(format!("{VIEWS}/{index}"));
        handed.push(duplicate);
    }
    command
        .args(["--chdir", "/", "--", SENDER])
        .args(sender_arguments)
        .arg(READ_ONLY_VIEW_ARGUMENT)
        .arg(sender_socket.as_raw_fd().to_string());
    for index in 0..files.len() {
        command.arg(format!("{VIEWS}/{index}"));
    }
    handed.push(sender_socket);
    hand_over(&mut command, handed);
    let error_output = errors.try_clone().map_err(setup)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(error_output));

    let status = run(&mut command);
    // Drop command before receive so its pre_exec closure releases the parent's copy of the sender
    // socket fd.
    drop(command);
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => {
            let line =
                error_line(&errors).unwrap_or_else(|| format!("bubblewrap exited with {status}"));
            return Err(ViewError::run(format!(
                "could not be made read-only: {line}"
            )));
        }
        Err(error) => {
            let line =
                error_line(&errors).unwrap_or_else(|| format!("bubblewrap could not run: {error}"));
            return Err(ViewError::run(format!(
                "could not be made read-only: {line}"
            )));
        }
    }
    let views = receive(&receiver, files.len())?;
    check_views(files, &views)?;
    Ok(views)
}

/// Let the child inherit exactly `handed`, at the numbers its arguments name.
fn hand_over(command: &mut Command, handed: Vec<OwnedFd>) {
    // SAFETY: the closure keeps every descriptor alive and performs only
    // async-signal-safe fcntl calls, without allocation or parent-side
    // changes. Nothing between fork and exec moves a descriptor at or above 3.
    unsafe {
        command.pre_exec(move || {
            for descriptor in &handed {
                rustix::io::fcntl_setfd(descriptor, rustix::io::FdFlags::empty())?;
            }
            Ok(())
        });
    }
}

fn error_line(errors: &File) -> Option<String> {
    let mut bytes = vec![0; 4096];
    // Bubblewrap's writes moved the offset this file shares with the child's
    // standard error, so it is read from the start.
    let read = rustix::io::pread(errors, &mut bytes, 0).ok()?;
    bytes.truncate(read);
    let text = String::from_utf8_lossy(&bytes);
    let line = text.lines().next()?.trim_end();
    if line.is_empty() {
        return None;
    }
    Some(line.chars().take(ERROR_LINE_CHARACTERS).collect())
}

/// The one message the sender queued before it exited, carrying exactly
/// `count` descriptors. Nothing waits: a missing message is refused.
pub fn receive(receiver: &OwnedFd, count: usize) -> Result<Vec<File>, ViewError> {
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
    let mut space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(count))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let mut byte = [0_u8; 1];
    let received = loop {
        match rustix::net::recvmsg(
            receiver,
            &mut [IoSliceMut::new(&mut byte)],
            &mut ancillary,
            RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
        ) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(rustix::io::Errno::AGAIN) => {
                return Err(ViewError::run("the read-only views were never sent"))
            }
            Err(error) => {
                return Err(ViewError::run(format!(
                    "the read-only views could not be received: {}",
                    io::Error::from(error)
                )))
            }
            Ok(received) => break received,
        }
    };
    // Take every descriptor first, so none is leaked on a refusal below.
    let mut views = Vec::new();
    for message in ancillary.drain() {
        if let RecvAncillaryMessage::ScmRights(descriptors) = message {
            views.extend(descriptors.map(File::from));
        }
    }
    if received.bytes == 0 {
        return Err(ViewError::run("the read-only views were never sent"));
    }
    if received.flags.contains(ReturnFlags::CTRUNC) {
        return Err(ViewError::run(
            "more read-only views arrived than files were passed",
        ));
    }
    if views.len() != count {
        return Err(ViewError::run(format!(
            "{} read-only views arrived for {count} files",
            views.len()
        )));
    }
    Ok(views)
}

/// Require each view to be its original: the same object, a regular file of
/// the same size, opened for reading only, on a read-only mount. Otherwise
/// all are refused, naming the first that failed.
fn check_views(originals: &[File], views: &[File]) -> Result<(), ViewError> {
    use rustix::fs::{FileType, OFlags, StatVfsMountFlags};
    let refused = |index: usize| ViewError {
        file: Some(index),
        reason: "the file changed while it was being passed".to_owned(),
    };
    if originals.len() != views.len() {
        return Err(ViewError::run(format!(
            "{} read-only views arrived for {} files",
            views.len(),
            originals.len()
        )));
    }
    for (index, (original, view)) in originals.iter().zip(views).enumerate() {
        let same = (|| -> io::Result<bool> {
            let before = rustix::fs::fstat(original)?;
            let after = rustix::fs::fstat(view)?;
            let read_only = rustix::fs::fcntl_getfl(view)? & OFlags::RWMODE == OFlags::RDONLY;
            let mount = rustix::fs::fstatvfs(view)?;
            Ok(before.st_dev == after.st_dev
                && before.st_ino == after.st_ino
                && FileType::from_raw_mode(after.st_mode) == FileType::RegularFile
                && before.st_size == after.st_size
                && read_only
                && mount.f_flag.contains(StatVfsMountFlags::RDONLY))
        })()
        .unwrap_or(false);
        if !same {
            return Err(refused(index));
        }
    }
    Ok(())
}

/// Sandboxed sender for [`make`]: opens each named path read-only and sends all FDs in one message
/// over the socket FD in `arguments[0]`.
/// Returns `0` once sent; on any error sends nothing and returns non-zero.
#[must_use]
pub fn send(arguments: &[String]) -> i32 {
    match send_views(arguments) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("seeddesk read-only view: {error}");
            1
        }
    }
}

fn send_views(arguments: &[String]) -> io::Result<()> {
    use rustix::fs::{Mode, OFlags};
    let Some((socket, paths)) = arguments.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no socket was named",
        ));
    };
    let socket: RawFd = socket
        .parse()
        .ok()
        .filter(|number| *number >= 3)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no socket was named"))?;
    if paths.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no file was named",
        ));
    }
    // SAFETY: fcntl(F_GETFD) only asks whether the number is open.
    if unsafe { libc::fcntl(socket, libc::F_GETFD) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the number is open, and this process only borrows it until it
    // exits.
    let socket = unsafe { BorrowedFd::borrow_raw(socket) };
    let mut opened = Vec::with_capacity(paths.len());
    for path in paths {
        let file = rustix::fs::open(
            path.as_str(),
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
        // Reads of a regular file never block; clear the flag the open
        // needed so the receiver sees an ordinary file.
        rustix::fs::fcntl_setfl(&file, OFlags::empty())?;
        opened.push(file);
    }
    send_descriptors(socket, &opened)
}

fn send_descriptors(socket: BorrowedFd<'_>, opened: &[impl AsFd]) -> io::Result<()> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    let borrowed = opened.iter().map(AsFd::as_fd).collect::<Vec<_>>();
    let mut space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(borrowed.len()))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    if !ancillary.push(SendAncillaryMessage::ScmRights(&borrowed)) {
        return Err(io::Error::other("the descriptors do not fit one message"));
    }
    loop {
        match rustix::net::sendmsg(
            socket,
            &[IoSlice::new(&[0])],
            &mut ancillary,
            SendFlags::NOSIGNAL,
        ) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => return Ok(()),
        }
    }
}

/// The application supplies open files, not host paths. Check them on
/// its portal thread, make detached read-only mounts and forward *only*
/// our own queued descriptors, never the application's socket.
pub(crate) fn relay_files(
    socket: &OwnedFd,
    named: &[crate::window_access::AppCallFile],
    sender: &File,
    arguments: &[OsString],
) -> anyhow::Result<OwnedFd> {
    use rustix::fs::OFlags;
    use seeddesk_ui_contract::app_calls;
    anyhow::ensure!(
        (1..=app_calls::MAX_CALL_FILES).contains(&named.len()),
        "invalid file count"
    );
    let originals = receive(socket, named.len())?;
    for (name, file) in named.iter().zip(&originals) {
        let flags = rustix::fs::fcntl_getfl(file)?;
        let metadata = file.metadata()?;
        anyhow::ensure!(
            app_calls::valid_file_name(&name.name)
                && flags & OFlags::RWMODE == OFlags::RDONLY
                && !flags.contains(OFlags::PATH)
                && metadata.is_file()
                && metadata.len() == name.size,
            "invalid application file"
        );
    }
    let views = make(&originals, sender, arguments, Command::status)?;
    for (name, file) in named.iter().zip(&views) {
        anyhow::ensure!(
            file.metadata()?.len() == name.size,
            "application file changed"
        );
    }
    let (read, write) = rustix::net::socketpair(
        rustix::net::AddressFamily::UNIX,
        rustix::net::SocketType::SEQPACKET,
        rustix::net::SocketFlags::CLOEXEC,
        None,
    )?;
    send_descriptors(write.as_fd(), &views)?;
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::io::Errno;
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::Path;

    /// Dual-role test: acts as sandboxed sender when [`make`] runs this test binary, or verifies
    /// empty arguments fail as a normal test.
    /// Uses CLI arguments instead of environment variables because Bubblewrap's `--clearenv` strips
    /// the environment.
    #[test]
    fn read_only_view_sender_role() {
        let arguments = std::env::args().collect::<Vec<_>>();
        if let Some(position) = arguments
            .iter()
            .position(|argument| argument == READ_ONLY_VIEW_ARGUMENT)
        {
            std::process::exit(send(&arguments[position + 1..]));
        }
        assert_ne!(send(&[]), 0);
    }

    /// The arguments that make this test executable run only its sender
    /// role: libtest takes every word after `--` as a name filter, and with
    /// `--exact` none of the words [`make`] appends names a test.
    fn role_arguments() -> Vec<OsString> {
        let name = std::any::type_name_of_val(&read_only_view_sender_role);
        let (_crate, name) = name.split_once("::").expect("a test path");
        ["--exact", name, "--test-threads=1", "--"]
            .into_iter()
            .map(OsString::from)
            .collect()
    }

    fn views(files: &[File]) -> Result<Vec<File>, ViewError> {
        let sender = File::open("/proc/self/exe").expect("this test executable");
        make(files, sender, &role_arguments(), |command| command.status())
    }

    fn file(directory: &Path, name: &str, contents: &str, mode: u32) -> File {
        let path = directory.join(name);
        seeddesk_atomic_file::write(&path, contents).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        File::open(&path).unwrap()
    }

    #[test]
    fn a_view_reads_its_file_and_can_neither_change_it_nor_lead_to_it() {
        let directory = tempfile::tempdir().unwrap();
        let originals = [
            file(directory.path(), "private.mp4", "frames", 0o600),
            file(directory.path(), "shared.mp4", "takes!", 0o444),
        ];
        let bundle = || {
            let (read, write) = rustix::net::socketpair(
                rustix::net::AddressFamily::UNIX,
                rustix::net::SocketType::SEQPACKET,
                rustix::net::SocketFlags::CLOEXEC,
                None,
            )
            .unwrap();
            send_descriptors(write.as_fd(), &originals).unwrap();
            read
        };
        let sender = File::open("/proc/self/exe").unwrap();
        let mut named =
            ["private.mp4", "shared.mp4"].map(|name| crate::window_access::AppCallFile {
                name: name.into(),
                size: 6,
            });
        let relayed = relay_files(&bundle(), &named, &sender, &role_arguments()).unwrap();
        let checked = receive(&relayed, 2).unwrap();
        check_views(&originals, &checked).unwrap();
        assert!(relay_files(&bundle(), &named[..1], &sender, &role_arguments()).is_err());
        named[0].size = 1;
        assert!(relay_files(&bundle(), &named, &sender, &role_arguments()).is_err());
        named[0].size = 6;
        named[0].name = "../private.mp4".into();
        assert!(relay_files(&bundle(), &named, &sender, &role_arguments()).is_err());
        let made = views(&originals).unwrap();
        assert_eq!(made.len(), 2);
        for (view, (name, contents, mode)) in made.iter().zip([
            ("private.mp4", "frames", 0o600),
            ("shared.mp4", "takes!", 0o444),
        ]) {
            // descriptor-path: in-process the test opens and reads the link of its own view
            let reopened = format!("/proc/self/fd/{}", view.as_raw_fd());
            let writable = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&reopened);
            assert!(writable.is_err(), "{name} opened again for writing");
            if mode == 0o600 {
                assert_eq!(
                    writable.unwrap_err().raw_os_error(),
                    Some(Errno::ROFS.raw_os_error()),
                    "{name}"
                );
            }
            assert_eq!(
                rustix::fs::fchmod(view, rustix::fs::Mode::from_raw_mode(0o666)),
                Err(Errno::ROFS),
                "{name}"
            );
            let now = rustix::fs::Timestamps {
                last_access: rustix::fs::Timespec {
                    tv_sec: 1,
                    tv_nsec: 0,
                },
                last_modification: rustix::fs::Timespec {
                    tv_sec: 1,
                    tv_nsec: 0,
                },
            };
            assert_eq!(rustix::fs::futimens(view, &now), Err(Errno::ROFS), "{name}");
            assert_eq!(
                rustix::fs::fsetxattr(view, "user.seeddesk", b"x", rustix::fs::XattrFlags::empty()),
                Err(Errno::ROFS),
                "{name}"
            );
            // What the document portal checks: the descriptor's name leads to
            // something else, or nowhere.
            let link = std::fs::read_link(&reopened).unwrap();
            let original = view.metadata().unwrap();
            if let Ok(named) = std::fs::metadata(&link) {
                assert!(
                    (named.dev(), named.ino()) != (original.dev(), original.ino()),
                    "{name}'s view leads to it by {}",
                    link.display()
                );
            }
            let mut read = String::new();
            (&*view).read_to_string(&mut read).unwrap();
            assert_eq!(read, contents);
            let path = directory.path().join(name);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
                mode
            );
        }
    }

    #[test]
    fn a_view_of_another_object_is_refused_naming_its_file() {
        let directory = tempfile::tempdir().unwrap();
        let first = file(directory.path(), "first.mp4", "frames", 0o600);
        let second = file(directory.path(), "second.mp4", "takes!", 0o600);
        let made = views(&[first.try_clone().unwrap(), second]).unwrap();
        let error = check_views(&[first.try_clone().unwrap(), first], &made).unwrap_err();
        assert_eq!(error.file, Some(1));
        assert!(
            error.reason.contains("changed while it was being passed"),
            "{error}"
        );
    }

    #[test]
    fn a_file_whose_name_is_gone_is_refused_with_bubblewraps_own_line() {
        let directory = tempfile::tempdir().unwrap();
        let removed = file(directory.path(), "removed.mp4", "frames", 0o600);
        std::fs::remove_file(directory.path().join("removed.mp4")).unwrap();
        let replaced = file(directory.path(), "replaced.mp4", "frames", 0o600);
        drop(file(directory.path(), "other.mp4", "others", 0o600));
        std::fs::rename(
            directory.path().join("other.mp4"),
            directory.path().join("replaced.mp4"),
        )
        .unwrap();
        for opened in [removed, replaced] {
            let error = views(&[opened]).unwrap_err();
            assert_eq!(error.file, None, "{error}");
            assert!(error.reason.contains("bwrap: "), "{error}");
        }
    }
}
