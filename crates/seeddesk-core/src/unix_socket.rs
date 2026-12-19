//! Bounded connections to pathname Unix sockets.
//!
//! A pathname socket's address holds at most 107 bytes of path
//! (`sockaddr_un::sun_path`), which a checkout in an ordinary, somewhat deep
//! folder already exceeds for the sockets below its `.git`. Every bind and
//! connect here goes through [`SocketAddress`], which reaches a longer path
//! through its folder, so a socket works wherever it lies.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

/// The most bytes of path `sockaddr_un::sun_path` holds before its
/// terminating zero.
const SUN_PATH_BYTES: usize = 107;

/// Uses /proc/self/fd/<dir_fd>/<name> when path exceeds sun_path; _folder must stay open until
/// bind/connect returns.
pub struct SocketAddress {
    address: PathBuf,
    _folder: Option<OwnedFd>,
}

impl SocketAddress {
    pub fn new(path: &Path) -> io::Result<Self> {
        let bytes = path.as_os_str().as_bytes();
        if bytes.is_empty() || bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unix socket path is empty or contains NUL",
            ));
        }
        if bytes.len() <= SUN_PATH_BYTES {
            return Ok(Self {
                address: path.to_path_buf(),
                _folder: None,
            });
        }
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Unix socket path {} names no file", path.display()),
            ));
        };
        let folder = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(if folder.as_os_str().is_empty() {
                Path::new(".")
            } else {
                folder
            })?;
        let folder = OwnedFd::from(folder);
        // descriptor-path: in-process this process binds or connects through
        // the folder it holds open here and hands the name to no child
        let mut address = PathBuf::from(format!("/proc/self/fd/{}", folder.as_raw_fd()));
        address.push(name);
        if address.as_os_str().len() > SUN_PATH_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Unix socket name {} is too long for a socket address",
                    Path::new(name).display()
                ),
            ));
        }
        Ok(Self {
            address,
            _folder: Some(folder),
        })
    }

    /// The path to give `bind` or `connect`: the socket's own path or one
    /// through its open folder, always within `sun_path`.
    pub fn path(&self) -> &Path {
        &self.address
    }

    fn raw(&self) -> (libc::sockaddr_un, libc::socklen_t) {
        let bytes = self.address.as_os_str().as_bytes();
        // SAFETY: an all-zero sockaddr_un is a valid empty address.
        let mut address = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
            *slot = *byte as libc::c_char;
        }
        let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
        (address, length as libc::socklen_t)
    }
}

/// Bind a listener at `path`, whatever the path's length (see [`SocketAddress`]).
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    UnixListener::bind(SocketAddress::new(path)?.path())
}

/// Connect to the listener at `path`, whatever the path's length (see
/// [`SocketAddress`]). This waits as a plain `connect` does; a caller that
/// must not wait on a full accept queue uses [`connect_with_timeout`].
pub fn connect(path: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(SocketAddress::new(path)?.path())
}

/// A listener that does not accept: its accept queue can stay full.
const CONNECT: crate::clock::Watchdog = crate::clock::Watchdog::named("unix_socket.connect");

/// Obtain the process attached to this connection by the kernel, without
/// reopening a numeric PID which may already belong to another process.
pub fn peer_pidfd(stream: &UnixStream) -> io::Result<OwnedFd> {
    let mut descriptor: libc::c_int = -1;
    let expected_length = std::mem::size_of_val(&descriptor) as libc::socklen_t;
    let mut length = expected_length;
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERPIDFD,
            (&raw mut descriptor).cast(),
            &mut length,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if descriptor < 0 {
        return Err(io::Error::other("socket peer has no process handle"));
    }
    // SO_PEERPIDFD returns a newly owned, close-on-exec descriptor.
    let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
    if length != expected_length {
        return Err(io::Error::other("invalid socket peer process handle size"));
    }
    Ok(descriptor)
}

/// Binds a new socket beneath a caller-verified runtime parent: unlinks leftover sockets without
/// reusing listener, state, or connections, and refuses files or symlinks untouched. Parent and
/// ownership policy remains with the caller.
pub fn bind_fresh(path: &Path) -> io::Result<UnixListener> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path)?,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the endpoint is not a Unix socket",
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    bind(path)
}

/// Connect to a fixed broker name in an already selected layout. The shared
/// verifier authenticates the endpoint and peer before any caller sends bytes.
pub fn connect_broker(
    layout: &crate::locations::RuntimeLocations,
    name: &str,
    timeout: Option<Duration>,
) -> io::Result<UnixStream> {
    let path = layout.runtime_directory().join(name);
    let stream = match timeout {
        Some(timeout) => connect_with_timeout(&path, timeout)?,
        None => connect(&path)?,
    };
    if let Err(error) = crate::runtime_trust::verify_broker_peer(layout, name, &stream) {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{error:#}"),
        ));
    }
    Ok(stream)
}

/// Try a pathname listener once without waiting for space in its accept queue.
/// The caller decides which immediate errors mean the name can be reclaimed.
pub fn probe_listener(path: &Path) -> io::Result<()> {
    let target = SocketAddress::new(path)?;
    let (address, address_length) = target.raw();
    // SAFETY: socket creates a new descriptor and takes no pointer arguments.
    let descriptor = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful socket call transferred this descriptor to us.
    let socket = crate::socket_end::EndOnDrop::new(unsafe { OwnedFd::from_raw_fd(descriptor) });
    // SAFETY: the initialized address lives through the call, with its checked length.
    if unsafe {
        libc::connect(
            socket.as_raw_fd(),
            std::ptr::addr_of!(address).cast::<libc::sockaddr>(),
            address_length,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn connect_with_timeout(path: &Path, timeout: Duration) -> io::Result<UnixStream> {
    connect_until(path, CONNECT, CONNECT.deadline(timeout), None)
}

pub fn connect_with_timeout_cancellable(
    path: &Path,
    timeout: Duration,
    cancellation: Option<&seeddesk_wait::Flag>,
) -> io::Result<UnixStream> {
    connect_until(path, CONNECT, CONNECT.deadline(timeout), cancellation)
}

/// Connect on the caller's existing deadline; no phase receives a fresh budget.
/// Cancellation ends this connection attempt before any request is sent.
pub fn connect_until(
    path: &Path,
    clock: crate::clock::Watchdog,
    deadline: std::time::Instant,
    cancellation: Option<&seeddesk_wait::Flag>,
) -> io::Result<UnixStream> {
    use std::os::fd::AsFd;
    let ended =
        || clock.expired(deadline) || cancellation.is_some_and(seeddesk_wait::Flag::is_raised);
    if ended() {
        return Err(timed_out(path));
    }
    let descriptor = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    let socket = crate::socket_end::EndOnDrop::new(unsafe { File::from_raw_fd(descriptor) });
    // The folder a long path is reached through stays open for every attempt.
    let target = SocketAddress::new(path)?;
    let (address, address_length) = target.raw();
    loop {
        if ended() {
            return Err(timed_out(path));
        }
        let connected = unsafe {
            libc::connect(
                socket.as_raw_fd(),
                std::ptr::addr_of!(address).cast::<libc::sockaddr>(),
                address_length,
            )
        };
        if connected == 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EISCONN) {
            break;
        }
        if !matches!(
            error.raw_os_error(),
            Some(libc::EINPROGRESS | libc::EALREADY | libc::EAGAIN)
        ) {
            return Err(error);
        }
        let mut interests = vec![(socket.as_fd(), seeddesk_wait::Interest::Writable)];
        if let Some(cancellation) = cancellation {
            interests.push((cancellation.as_fd(), seeddesk_wait::Interest::Readable));
        }
        if seeddesk_wait::first_ready(&interests, &clock.until(deadline))? != Some(0) || ended() {
            return Err(timed_out(path));
        }
        let mut socket_error: libc::c_int = 0;
        let mut error_length = libc::socklen_t::try_from(std::mem::size_of_val(&socket_error))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "SO_ERROR size overflow"))?;
        if unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                std::ptr::addr_of_mut!(socket_error).cast(),
                &mut error_length,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        if socket_error != 0 {
            return Err(io::Error::from_raw_os_error(socket_error));
        }
        if is_connected(socket.as_raw_fd())? {
            break;
        }
        // AF_UNIX may report writable with SO_ERROR=0 while a full accept
        // queue still leaves the socket unconnected.
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt a listener's full accept queue announces no room to a
        // socket connecting to it; only another attempt finds it
        thread::sleep(Duration::from_millis(1));
    }
    let flags = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { UnixStream::from_raw_fd(socket.into_inner().into_raw_fd()) })
}

/// Kernel SO_RCVTIMEO/SO_SNDTIMEO only interrupt individual waits; watchdog governs actual
/// timeouts.
pub struct Watched<'a> {
    stream: &'a UnixStream,
    watchdog: crate::clock::Watchdog,
    read: Option<Duration>,
    write: Option<Duration>,
}

impl<'a> Watched<'a> {
    /// Gives `stream` the kernel timeouts `read` and `write` and decides each
    /// of them on `watchdog`. A direction given none keeps the timeout the
    /// stream already has and is read or written straight through.
    pub fn new(
        stream: &'a UnixStream,
        watchdog: crate::clock::Watchdog,
        read: Option<Duration>,
        write: Option<Duration>,
    ) -> io::Result<Self> {
        if read.is_some() {
            stream.set_read_timeout(read)?;
        }
        if write.is_some() {
            stream.set_write_timeout(write)?;
        }
        Ok(Self {
            stream,
            watchdog,
            read,
            write,
        })
    }
}

/// Polls stream readiness then invokes call, retrying on kernel timeouts while watchdog is under
/// timeout after the first attempt. Clamps the final wait to remaining budget because the kernel
/// can wake slightly before the watchdog deadline passes.
fn watched_call<T>(
    stream: &UnixStream,
    watchdog: crate::clock::Watchdog,
    timeout: Duration,
    interest: seeddesk_wait::Interest,
    set_timeout: fn(&UnixStream, Option<Duration>) -> io::Result<()>,
    mut call: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let bound = watchdog.within(timeout);
    let deadline = bound.deadline();
    let mut shortened = false;
    let result = loop {
        if !seeddesk_wait::ready(stream, interest, &bound)? {
            // What the kernel's own timeout would have said.
            break Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        match call() {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                let remaining = watchdog.remaining(deadline);
                if remaining.is_zero() {
                    break Err(error);
                }
                if remaining < timeout {
                    set_timeout(stream, Some(remaining))?;
                    shortened = true;
                }
            }
            result => break result,
        }
    };
    if shortened {
        set_timeout(stream, Some(timeout))?;
    }
    result
}

impl Read for Watched<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut stream = self.stream;
        match self.read {
            None => stream.read(buffer),
            Some(timeout) => watched_call(
                self.stream,
                self.watchdog,
                timeout,
                seeddesk_wait::Interest::Readable,
                UnixStream::set_read_timeout,
                || stream.read(buffer),
            ),
        }
    }
}

impl Write for Watched<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut stream = self.stream;
        match self.write {
            None => stream.write(bytes),
            Some(timeout) => watched_call(
                self.stream,
                self.watchdog,
                timeout,
                seeddesk_wait::Interest::Writable,
                UnixStream::set_write_timeout,
                || stream.write(bytes),
            ),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut stream = self.stream;
        stream.flush()
    }
}

fn is_connected(descriptor: i32) -> io::Result<bool> {
    let mut peer = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
    let mut length = libc::socklen_t::try_from(std::mem::size_of_val(&peer))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "sockaddr_un size overflow"))?;
    if unsafe {
        libc::getpeername(
            descriptor,
            std::ptr::addr_of_mut!(peer).cast::<libc::sockaddr>(),
            &mut length,
        )
    } == 0
    {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ENOTCONN) {
        Ok(false)
    } else {
        Err(error)
    }
}

fn timed_out(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("connect to {} timed out", path.display()),
    )
}

pub const MAX_PASSED_DESCRIPTORS: usize = 16;

/// Send the start of `bytes` with `descriptors` attached, as one message.
/// Answers how many bytes went; the caller writes the rest as usual. The
/// peer receives the descriptors with the first byte of this message.
pub fn send_with_descriptors(
    stream: &UnixStream,
    bytes: &[u8],
    descriptors: &[std::os::fd::BorrowedFd<'_>],
) -> io::Result<usize> {
    use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    if bytes.is_empty() || descriptors.len() > MAX_PASSED_DESCRIPTORS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "descriptors travel with at least one byte, at most 16 at a time",
        ));
    }
    let mut space =
        [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_PASSED_DESCRIPTORS))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !descriptors.is_empty() && !control.push(SendAncillaryMessage::ScmRights(descriptors)) {
        return Err(io::Error::other("the descriptors do not fit one message"));
    }
    loop {
        match sendmsg(
            stream,
            &[io::IoSlice::new(bytes)],
            &mut control,
            SendFlags::NOSIGNAL,
        ) {
            Ok(sent) => return Ok(sent),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Reads until EOF or limit bytes like take(limit).read_to_end, collecting up to
/// MAX_PASSED_DESCRIPTORS fds; excess or kernel-truncated descriptors error and close any already
/// received. Stream timeouts fail a read like read does.
pub fn read_to_end_with_descriptors(
    stream: &UnixStream,
    limit: usize,
) -> io::Result<(Vec<u8>, Vec<OwnedFd>)> {
    use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
    let mut bytes = Vec::new();
    let mut descriptors = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    if limit == 0 {
        return Ok((bytes, descriptors));
    }
    loop {
        let mut space = [std::mem::MaybeUninit::uninit();
            rustix::cmsg_space!(ScmRights(MAX_PASSED_DESCRIPTORS))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let received = match recvmsg(
            stream,
            &mut [io::IoSliceMut::new(&mut chunk)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        ) {
            Ok(received) => received,
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        };
        for message in control.drain() {
            if let RecvAncillaryMessage::ScmRights(received) = message {
                descriptors.extend(received);
            }
        }
        if received.flags.contains(ReturnFlags::CTRUNC)
            || descriptors.len() > MAX_PASSED_DESCRIPTORS
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the peer passed too many descriptors",
            ));
        }
        if received.bytes == 0 {
            return Ok((bytes, descriptors));
        }
        let taken = received.bytes.min(limit - bytes.len());
        bytes.extend_from_slice(&chunk[..taken]);
        if bytes.len() == limit {
            return Ok((bytes, descriptors));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_folder(root: &Path) -> PathBuf {
        let folder = root
            .join("a".repeat(60))
            .join("b".repeat(60))
            .join("c".repeat(60));
        fs::create_dir_all(&folder).unwrap();
        assert!(folder.as_os_str().len() > 200, "{}", folder.display());
        folder
    }

    #[test]
    fn a_socket_below_a_long_folder_is_bound_and_reached_at_its_full_path() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let folder = long_folder(root.path());
        let path = folder.join("b.sock");
        assert!(path.as_os_str().len() > SUN_PATH_BYTES);
        assert!(
            UnixListener::bind(&path).is_err(),
            "the kernel took the long path itself"
        );

        let listener = bind(&path).unwrap();
        // The socket file lies at the full path, not below /proc.
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_socket());
        let reached: [fn(&Path) -> io::Result<UnixStream>; 2] = [connect, |path| {
            connect_with_timeout(path, Duration::from_secs(5))
        }];
        for connect in reached {
            let mut client = connect(&path).unwrap();
            let (mut accepted, _) = listener.accept().unwrap();
            client.write_all(b"ping").unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            let mut received = String::new();
            accepted.read_to_string(&mut received).unwrap();
            assert_eq!(received, "ping");
        }
        probe_listener(&path).unwrap();
        listener.accept().unwrap();

        // A fresh bind replaces the leftover endpoint at the full path.
        let before = fs::symlink_metadata(&path).unwrap().ino();
        let listener = bind_fresh(&path).unwrap();
        assert_ne!(fs::symlink_metadata(&path).unwrap().ino(), before);
        let _client = connect(&path).unwrap();
        listener.accept().unwrap();
        drop(listener);

        // A path that fits is its own address; a name too long even below
        // the folder's descriptor is refused, never truncated.
        let short = root.path().join("s");
        assert_eq!(SocketAddress::new(&short).unwrap().path(), short);
        assert_eq!(
            SocketAddress::new(&folder.join("n".repeat(100)))
                .err()
                .map(|error| error.kind()),
            Some(io::ErrorKind::InvalidInput)
        );
        assert_eq!(
            connect(&folder.join("absent.sock")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_shared_connection_bound_refuses_before_connecting_after_cancellation_or_expiry() {
        let directory = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(CONNECT);
        let path = directory.path().join("absent.socket");
        for expire in [false, true] {
            let deadline = CONNECT.deadline(Duration::from_secs(2));
            let cancellation = seeddesk_wait::Flag::new().unwrap();
            if expire {
                clock.advance(Duration::from_secs(2));
            } else {
                cancellation.raise();
            }
            assert_eq!(
                connect_until(&path, CONNECT, deadline, Some(&cancellation))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::TimedOut
            );
        }
    }

    #[test]
    fn account_clients_connect_to_every_moved_endpoint_and_refuse_bad_receipts() {
        seeddesk_test_seal::seal_test!();
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let layout = crate::locations::RuntimeLocations::test_account(
            unsafe { libc::geteuid() },
            home.path(),
        );
        crate::runtime_installation::prepare_session_socket_directory(&layout).unwrap();
        for name in [
            "generation-control.sock",
            "process-priority",
            "idle-inhibit",
            crate::session_control::NOTIFY_SOCKET_NAME,
        ] {
            let path = layout.runtime_directory().join(name);
            let listener = UnixListener::bind(&path).unwrap();
            for budget in [None, Some(Duration::from_secs(1))] {
                let stream = connect_broker(&layout, name, budget).unwrap();
                stream.shutdown(std::net::Shutdown::Both).unwrap();
                listener
                    .accept()
                    .unwrap()
                    .0
                    .shutdown(std::net::Shutdown::Both)
                    .unwrap();
            }
            let receipt = layout.private_root().join("socket-directory-v1.json");
            fs::set_permissions(&receipt, fs::Permissions::from_mode(0o660)).unwrap();
            assert!(connect_broker(&layout, name, Some(Duration::from_secs(1))).is_err());
            listener
                .accept()
                .unwrap()
                .0
                .shutdown(std::net::Shutdown::Both)
                .unwrap();
            fs::set_permissions(receipt, fs::Permissions::from_mode(0o600)).unwrap();
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn every_broker_socket_is_bound_fresh_with_no_old_listener_custody() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        for name in [
            "generation-control.sock",
            "background-work",
            "process-priority",
            "idle-inhibit",
            "session-control",
        ] {
            for live in [false, true] {
                let path = root.path().join(name);
                let mut old = Some(UnixListener::bind(&path).unwrap());
                old.as_ref().unwrap().set_nonblocking(true).unwrap();
                // Pin the pathname inode even after the stale listener closes.
                let pinned = fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
                    .open(&path)
                    .unwrap();
                if !live {
                    drop(old.take());
                }
                let listener = bind_fresh(&path).unwrap();
                assert_ne!(
                    pinned.metadata().unwrap().ino(),
                    fs::symlink_metadata(&path).unwrap().ino()
                );
                let _client = UnixStream::connect(&path).unwrap();
                let (_accepted, _) = listener.accept().unwrap();
                if let Some(old) = &old {
                    assert_eq!(old.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
                }
                drop(listener);
                drop(old);
                fs::remove_file(path).unwrap();
            }
        }
    }
    #[test]
    fn fresh_binding_refuses_preserved_files_directories_and_symlinks() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        seeddesk_atomic_file::write(&target, "old bytes must not be trusted or changed").unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let directory = root.path().join("directory");
        fs::create_dir(&directory).unwrap();
        for path in [&target, &link, &directory] {
            let before = fs::symlink_metadata(path).unwrap();
            assert_eq!(
                bind_fresh(path).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            let after = fs::symlink_metadata(path).unwrap();
            assert_eq!(
                (before.dev(), before.ino(), before.mode()),
                (after.dev(), after.ino(), after.mode())
            );
        }
        assert_eq!(
            fs::read_to_string(target).unwrap(),
            "old bytes must not be trusted or changed"
        );
    }

    const PEER: crate::clock::Watchdog = crate::clock::Watchdog::named("unix_socket.test_peer");

    #[test]
    fn a_socket_supplies_its_kernel_bound_close_on_exec_peer_handle() {
        let (ours, _peer) = UnixStream::pair().unwrap();
        let descriptor = peer_pidfd(&ours).unwrap();
        assert!(crate::process_priority::process_lives(&descriptor));
        let information =
            std::fs::read_to_string(format!("/proc/self/fdinfo/{}", descriptor.as_raw_fd()))
                .unwrap();
        assert!(information
            .lines()
            .any(|line| line == format!("Pid:\t{}", std::process::id())));
        let flags = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
    }

    fn timed_out(error: &io::Error) -> bool {
        matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        )
    }

    #[test]
    fn a_watched_stream_gives_up_on_a_silent_peer_once_its_timeout_passes() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let timeout = Duration::from_millis(50);
        let mut watched = Watched::new(&ours, PEER, Some(timeout), Some(timeout)).unwrap();
        let error = watched.read(&mut [0; 1]).unwrap_err();
        assert!(timed_out(&error), "{error}");
        // Nobody reads: the write fills the buffers and then waits.
        let error = watched.write_all(&vec![0; 64 << 20]).unwrap_err();
        assert!(timed_out(&error), "{error}");
        assert_eq!(ours.read_timeout().unwrap(), Some(timeout));
        assert_eq!(ours.write_timeout().unwrap(), Some(timeout));
        drop(theirs);
    }

    /// Under the test harness the watchdog is switched off: advancing the mocked clock far past the
    /// socket timeout still waits for a slow peer to write or read, while the stream preserves its
    /// configured timeout.
    #[test]
    fn under_the_harness_a_watched_stream_waits_for_a_slow_peer() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(directory.path());
        let timeout = Duration::from_millis(100);
        let (ours, theirs) = UnixStream::pair().unwrap();
        let sent = vec![7_u8; 16 << 20];
        let expected = sent.len();
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(120));
        let hang_guard = move || seeddesk_test_seal::hang_guard::remaining(guard);
        let peer = std::thread::spawn(move || {
            clock.advance(timeout * 10);
            assert!(
                clock.still_waiting(PEER, &hang_guard),
                "the read stopped waiting"
            );
            (&theirs).write_all(b"late").unwrap();
            clock.advance(timeout * 10);
            assert!(
                clock.still_waiting(PEER, &hang_guard),
                "the write stopped waiting"
            );
            let mut received = vec![0_u8; expected];
            (&theirs).read_exact(&mut received).unwrap();
            received.iter().all(|byte| *byte == 7)
        });
        let mut watched = Watched::new(&ours, PEER, Some(timeout), Some(timeout)).unwrap();
        let mut late = [0_u8; 4];
        watched.read_exact(&mut late).unwrap();
        assert_eq!(&late, b"late");
        watched.write_all(&sent).unwrap();
        assert!(peer.join().unwrap(), "the peer read something else");
        assert_eq!(ours.read_timeout().unwrap(), Some(timeout));
        assert_eq!(ours.write_timeout().unwrap(), Some(timeout));
        assert!(
            crate::clock::harness::watchdog_report().contains("unix_socket.test_peer"),
            "a hang report would not name the watchdog: {}",
            crate::clock::harness::watchdog_report()
        );
    }

    /// Verifies a watched call ends only on its own named watchdog clock: when switched off, moving
    /// the clock past timeout still waits for late peer bytes; when opted into mocked time, the
    /// same move times it out.
    #[test]
    fn only_the_named_clock_moving_past_its_timeout_ends_a_watched_call() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(directory.path());
        let timeout = Duration::from_secs(120);
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(120));
        let hang_guard = move || seeddesk_test_seal::hang_guard::remaining(guard);
        for controlled in [false, true] {
            if controlled {
                clock.opt_in_watchdog(PEER);
            }
            let (ours, mut peer) = UnixStream::pair().unwrap();
            let reader = std::thread::spawn(move || {
                let mut watched = Watched::new(&ours, PEER, Some(timeout), Some(timeout)).unwrap();
                let result = watched.read(&mut [0; 1]);
                assert_eq!(ours.read_timeout().unwrap(), Some(timeout));
                result
            });
            assert!(clock.still_waiting(PEER, &hang_guard));
            clock.advance(timeout + Duration::from_secs(1));
            if controlled {
                assert!(timed_out(&reader.join().unwrap().unwrap_err()));
            } else {
                assert!(
                    clock.still_waiting(PEER, &hang_guard),
                    "a switched-off watchdog ended the read when the clock moved"
                );
                peer.write_all(b"R").unwrap();
                assert_eq!(reader.join().unwrap().unwrap(), 1);
            }
        }
    }
}
