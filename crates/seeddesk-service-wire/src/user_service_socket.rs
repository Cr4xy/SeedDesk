//! Connect to a per-user service without exposing requests to another account.
//!
//! Each service listens on a socket file in the account's own runtime
//! directory, `/run/user/<uid>`, and nowhere else. Only the account can make a
//! name there, so no other account can take a service's name first and keep it
//! from starting. A sandbox with a `/run` of its own (the Mutator agent
//! sandbox, the scheduler's job sandbox, Flatpak) does not see the directory,
//! so its programs cannot reach the service. An abstract name would reach both:
//! it belongs to the network namespace, which those sandboxes share with the
//! host, and it has no owner.
//!
//! The path is spelled out rather than read from `XDG_RUNTIME_DIR`: every
//! SeedDesk launch gets a private runtime directory of its own there, which
//! the service and its clients would not share.

use seeddesk_filesystem::socket_peer::peer_uid;
use std::{
    fs, io,
    os::{
        linux::net::SocketAddrExt,
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{SocketAddr, UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

#[must_use]
pub fn is_lower_hex_32(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[must_use]
pub fn is_nonzero_lower_hex_32(value: &str) -> bool {
    is_lower_hex_32(value) && value.bytes().any(|byte| byte != b'0')
}

#[must_use]
pub fn runtime_socket_path(uid: u32, name: &str) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}/{name}"))
}

pub fn runtime_socket_address_for(uid: u32, name: &str) -> io::Result<SocketAddr> {
    SocketAddr::from_pathname(runtime_socket_path(uid, name))
}

pub fn runtime_socket_address(name: &str) -> io::Result<SocketAddr> {
    runtime_socket_address_for(own_uid()?, name)
}

pub fn listen_runtime(name: &str) -> io::Result<UnixListener> {
    listen(&runtime_socket_path(own_uid()?, name))
}

fn own_uid() -> io::Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}

/// Requires a directory owned by this account and closed to everyone else so nobody else can plant
/// files there; refuses if a live listener still answers, otherwise replaces a stale socket left by
/// an ended service.
pub fn listen(path: &Path) -> io::Result<UnixListener> {
    let uid = own_uid()?;
    let directory = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "The service socket has no directory.",
        )
    })?;
    let found = fs::symlink_metadata(directory)?;
    if !found.file_type().is_dir() || found.uid() != uid || found.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The service socket's directory is not this account's private directory.",
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(found) if found.file_type().is_socket() => {
            if listener_answers(path)? {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "Another service already listens on this socket.",
                ));
            }
            match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Something other than a service socket has the service's name.",
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Whether a listener still accepts connections at the socket file `path`.
/// The probe never waits: a full backlog belongs to a live listener too.
fn listener_answers(path: &Path) -> io::Result<bool> {
    use rustix::{
        io::Errno,
        net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType},
    };
    let probe = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    match net::connect(&probe, &SocketAddrUnix::new(path)?) {
        Ok(()) | Err(Errno::AGAIN | Errno::INPROGRESS) => Ok(true),
        Err(Errno::CONNREFUSED | Errno::NOENT) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Kernel-assigned abstract name avoids PID collisions across test sandboxes sharing a network
/// namespace.
#[cfg(any(test, feature = "test-support"))]
pub fn autobind(socket: impl std::os::fd::AsFd) -> Vec<u8> {
    use rustix::net::{bind, getsockname, SocketAddrUnix};
    bind(&socket, &SocketAddrUnix::new_unnamed()).expect("a kernel-chosen name");
    let bound = SocketAddrUnix::try_from(getsockname(&socket).expect("the bound name"))
        .expect("a Unix socket address");
    bound.abstract_name().expect("an abstract name").to_vec()
}

/// Bound the connect and subsequent I/O, then authenticate the connected peer
/// before returning a stream on which the caller can send or receive bytes.
pub fn connect(
    address: &SocketAddr,
    uid: u32,
    timeout: Duration,
    remaining: impl FnMut() -> Duration,
) -> io::Result<UnixStream> {
    verified_connection(
        uid,
        || connect_socket(address, timeout, remaining),
        peer_uid,
    )
}

pub fn connect_to(address: &SocketAddr, uid: u32, timeout: Duration) -> io::Result<UnixStream> {
    connect(address, uid, timeout, || Duration::ZERO)
}

pub fn connect_runtime(name: &str, timeout: Duration) -> io::Result<UnixStream> {
    connect_runtime_with_deadline(name, timeout, || Duration::ZERO)
}

pub fn connect_runtime_with_deadline(
    name: &str,
    timeout: Duration,
    remaining: impl FnMut() -> Duration,
) -> io::Result<UnixStream> {
    let uid = own_uid()?;
    connect(
        &runtime_socket_address_for(uid, name)?,
        uid,
        timeout,
        remaining,
    )
}

pub fn write_packet<T: serde::Serialize>(
    stream: &mut impl io::Write,
    value: &T,
    max_packet: usize,
    too_large: &str,
) -> Result<(), String> {
    let body = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    if body.len() > max_packet {
        return Err(too_large.into());
    }
    let size = u32::try_from(body.len()).map_err(|_| too_large.to_owned())?;
    stream
        .write_all(&size.to_le_bytes())
        .and_then(|()| stream.write_all(&body))
        .map_err(|e| e.to_string())
}

pub fn read_packet_bytes(
    stream: &mut impl io::Read,
    max_packet: usize,
    too_large: &str,
) -> Result<Vec<u8>, String> {
    let mut size = [0; 4];
    stream.read_exact(&mut size).map_err(|e| e.to_string())?;
    let size = u32::from_le_bytes(size) as usize;
    if size > max_packet {
        return Err(too_large.into());
    }
    let mut body = vec![0; size];
    stream.read_exact(&mut body).map_err(|e| e.to_string())?;
    Ok(body)
}

pub fn read_packet<T: serde::de::DeserializeOwned>(
    stream: &mut impl io::Read,
    max_packet: usize,
    too_large: &str,
) -> Result<T, String> {
    let body = read_packet_bytes(stream, max_packet, too_large)?;
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

fn verified_connection(
    uid: u32,
    connect: impl FnOnce() -> io::Result<UnixStream>,
    peer_uid: impl FnOnce(&UnixStream) -> io::Result<u32>,
) -> io::Result<UnixStream> {
    let stream = connect()?;
    let result = peer_uid(&stream).and_then(|peer_uid| {
        if peer_uid == uid {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The service belongs to another user.",
            ))
        }
    });
    if let Err(error) = result {
        // End the refused connection even if a concurrent fork copied its fd.
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Err(error);
    }
    Ok(stream)
}

fn connect_socket(
    address: &SocketAddr,
    timeout: Duration,
    mut remaining: impl FnMut() -> Duration,
) -> io::Result<UnixStream> {
    use rustix::net::{self, sockopt, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    let address = if let Some(path) = address.as_pathname() {
        SocketAddrUnix::new(path)?
    } else if let Some(name) = address.as_abstract_name() {
        SocketAddrUnix::new_abstract_name(name)?
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The service address is unnamed.",
        ));
    };
    let socket = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    sockopt::set_socket_timeout(&socket, sockopt::Timeout::Send, Some(timeout))?;
    sockopt::set_socket_timeout(&socket, sockopt::Timeout::Recv, Some(timeout))?;
    loop {
        match net::connect(&socket, &address) {
            Ok(()) => break,
            Err(error) => {
                let error = io::Error::from(error);
                let remaining = remaining();
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) && !remaining.is_zero()
                {
                    sockopt::set_socket_timeout(&socket, sockopt::Timeout::Send, Some(remaining))?;
                    continue;
                }
                return Err(error);
            }
        }
    }
    sockopt::set_socket_timeout(&socket, sockopt::Timeout::Send, Some(timeout))?;
    Ok(socket.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn test_listeners_take_distinct_names_the_kernel_chose() {
        let socket = || {
            rustix::net::socket_with(
                rustix::net::AddressFamily::UNIX,
                rustix::net::SocketType::STREAM,
                rustix::net::SocketFlags::CLOEXEC,
                None,
            )
            .unwrap()
        };
        let (first, second) = (socket(), socket());
        let (a, b) = (autobind(&first), autobind(&second));
        assert!(!a.is_empty() && !b.is_empty());
        assert_ne!(a, b);
        rustix::net::listen(&first, 1).unwrap();
        let stream = UnixStream::connect_addr(&SocketAddr::from_abstract_name(&a).unwrap());
        assert!(stream.is_ok());
    }

    #[test]
    fn each_real_connection_checks_the_current_peers_uid() {
        use std::os::unix::{fs::MetadataExt, net::UnixListener};
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        let socket = rustix::net::socket_with(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            rustix::net::SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        let address = SocketAddr::from_abstract_name(autobind(&socket)).unwrap();
        rustix::net::listen(&socket, 8).unwrap();
        let listener = UnixListener::from(socket);
        for expected_uid in [uid, uid.wrapping_add(1), uid] {
            let result = connect(&address, expected_uid, Duration::from_secs(1), || {
                Duration::ZERO
            });
            let (mut peer, _) = listener.accept().unwrap();
            if expected_uid == uid {
                let mut stream = result.unwrap();
                stream.write_all(b"request").unwrap();
                let mut request = [0; 7];
                peer.read_exact(&mut request).unwrap();
                assert_eq!(&request, b"request");
                stream.shutdown(std::net::Shutdown::Both).unwrap();
            } else {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
                assert_eq!(peer.read(&mut [0]).unwrap(), 0);
            }
        }
        let _ = rustix::net::shutdown(&listener, rustix::net::Shutdown::Both);
    }

    /// Two sandboxed apps on one app IPC channel are each in a process ID
    /// namespace of their own, where the kernel has no number for the other's
    /// process and reports its ID as 0. Its account is known all the same.
    #[test]
    fn a_peer_whose_process_id_is_not_visible_is_checked_by_its_account() {
        const SOCKET: &str = "SEEDDESK_TEST_SERVICE_OUTSIDE_PID_NAMESPACE";
        if let Some(path) = std::env::var_os(SOCKET) {
            // The first process of a namespace sees nothing that runs outside it.
            assert_eq!(std::process::id(), 1);
            let address = SocketAddr::from_pathname(path).unwrap();
            let uid = own_uid().unwrap();
            let reach = |uid| connect(&address, uid, Duration::from_secs(1), || Duration::ZERO);
            reach(uid).unwrap().write_all(b"request").unwrap();
            let refused = reach(uid.wrapping_add(1)).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
            return;
        }
        let directory = Private::new();
        let path = directory.0.join("service");
        let listener = listen(&path).unwrap();
        let output = std::process::Command::new("/usr/bin/unshare")
            .args(["--user", "--map-current-user", "--pid", "--fork", "--kill-child", "--"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "user_service_socket::tests::a_peer_whose_process_id_is_not_visible_is_checked_by_its_account",
            ])
            .env(SOCKET, &path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        // Both connections wait in the backlog, unless the filter matched nothing.
        listener.set_nonblocking(true).unwrap();
        let mut received = Vec::new();
        listener
            .accept()
            .unwrap()
            .0
            .read_to_end(&mut received)
            .unwrap();
        assert_eq!(received, b"request");
        assert_eq!(listener.accept().unwrap().0.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn another_users_service_is_refused_before_sending_or_reading_bytes() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let mut observer = stream.try_clone().unwrap();
        peer.write_all(b"untrusted reply").unwrap();
        let result = verified_connection(1000, || Ok(stream), |_| Ok(1001));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        // Shutdown ends even observer's descriptor; no request reached the peer.
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        // Queued reply bytes were never consumed during authentication.
        let mut reply = [0; 15];
        observer.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"untrusted reply");
    }

    #[test]
    fn a_credential_read_error_refuses_the_connection_before_sending_bytes() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let result =
            verified_connection(1000, || Ok(stream), |_| Err(rustix::io::Errno::IO.into()));
        assert_eq!(
            result.unwrap_err().raw_os_error(),
            Some(rustix::io::Errno::IO.raw_os_error())
        );
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn every_reconnection_reads_credentials_again() {
        let mut checks = 0;
        for uid in [1000, 1001, 1000] {
            let (stream, mut peer) = UnixStream::pair().unwrap();
            let result = verified_connection(
                1000,
                || Ok(stream),
                |_| {
                    checks += 1;
                    Ok(uid)
                },
            );
            if uid == 1000 {
                let mut stream = result.unwrap();
                stream.write_all(b"request").unwrap();
                let mut request = [0; 7];
                peer.read_exact(&mut request).unwrap();
                assert_eq!(&request, b"request");
                stream.shutdown(std::net::Shutdown::Both).unwrap();
            } else {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
                assert_eq!(peer.read(&mut [0]).unwrap(), 0);
            }
        }
        assert_eq!(checks, 3);
    }

    #[test]
    fn a_same_uid_peer_allows_requests_and_replies() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata("/proc/self").unwrap());
        let mut stream = verified_connection(uid, || Ok(stream), peer_uid).unwrap();
        stream.write_all(b"request").unwrap();
        let mut request = [0; 7];
        peer.read_exact(&mut request).unwrap();
        assert_eq!(&request, b"request");
        peer.write_all(b"reply").unwrap();
        let mut reply = [0; 5];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"reply");
        stream.shutdown(std::net::Shutdown::Both).unwrap();
    }

    struct Private(PathBuf);
    impl Private {
        fn new() -> Self {
            use std::os::unix::fs::DirBuilderExt;
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "uss{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Private {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn reaches(path: &Path) -> io::Result<UnixStream> {
        connect(
            &SocketAddr::from_pathname(path)?,
            own_uid()?,
            Duration::from_secs(1),
            || Duration::ZERO,
        )
    }

    #[test]
    fn a_service_socket_is_a_file_in_the_accounts_runtime_directory() {
        assert_eq!(
            runtime_socket_path(1000, "seeddesk-example"),
            Path::new("/run/user/1000/seeddesk-example")
        );
        let address = runtime_socket_address("seeddesk-example").unwrap();
        assert!(address.as_abstract_name().is_none());
        assert_eq!(
            address.as_pathname(),
            Some(runtime_socket_path(own_uid().unwrap(), "seeddesk-example").as_path())
        );
    }

    #[test]
    fn a_service_listens_on_a_file_only_its_account_can_reach() {
        let directory = Private::new();
        let path = directory.0.join("service");
        let listener = listen(&path).unwrap();
        let found = fs::symlink_metadata(&path).unwrap();
        assert!(found.file_type().is_socket());
        assert_eq!(found.mode() & 0o777, 0o600);
        let mut stream = reaches(&path).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        stream.write_all(b"request").unwrap();
        let mut request = [0; 7];
        peer.read_exact(&mut request).unwrap();
        assert_eq!(&request, b"request");
    }

    #[test]
    fn a_running_service_keeps_its_socket_and_a_second_one_is_refused() {
        let directory = Private::new();
        let path = directory.0.join("service");
        let first = listen(&path).unwrap();
        let refused = listen(&path).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AddrInUse);
        // The refused start left the running service's file in place.
        let _stream = reaches(&path).unwrap();
        first.accept().unwrap();
    }

    #[test]
    fn a_running_service_with_a_full_backlog_is_still_refused_its_name() {
        let directory = Private::new();
        let path = directory.0.join("service");
        let socket = rustix::net::socket_with(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            rustix::net::SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        rustix::net::bind(&socket, &rustix::net::SocketAddrUnix::new(&path).unwrap()).unwrap();
        rustix::net::listen(&socket, 0).unwrap();
        // Fill the backlog until a connection that never waits is turned away.
        let mut queued = Vec::new();
        loop {
            let probe = rustix::net::socket_with(
                rustix::net::AddressFamily::UNIX,
                rustix::net::SocketType::STREAM,
                rustix::net::SocketFlags::CLOEXEC | rustix::net::SocketFlags::NONBLOCK,
                None,
            )
            .unwrap();
            match rustix::net::connect(&probe, &rustix::net::SocketAddrUnix::new(&path).unwrap()) {
                Ok(()) => queued.push(probe),
                Err(rustix::io::Errno::AGAIN) => break,
                Err(error) => panic!("an unexpected refusal: {error}"),
            }
        }
        assert_eq!(listen(&path).unwrap_err().kind(), io::ErrorKind::AddrInUse);
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_socket());
    }

    #[test]
    fn a_socket_an_ended_service_left_behind_is_replaced() {
        let directory = Private::new();
        let path = directory.0.join("service");
        drop(listen(&path).unwrap());
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_socket());
        assert_eq!(
            reaches(&path).unwrap_err().kind(),
            io::ErrorKind::ConnectionRefused
        );
        let listener = listen(&path).unwrap();
        let _stream = reaches(&path).unwrap();
        listener.accept().unwrap();
    }

    #[test]
    fn a_directory_others_can_enter_or_another_file_in_the_way_is_refused() {
        let directory = Private::new();
        fs::set_permissions(&directory.0, fs::Permissions::from_mode(0o755)).unwrap();
        let open = listen(&directory.0.join("service")).unwrap_err();
        assert_eq!(open.kind(), io::ErrorKind::PermissionDenied);
        assert!(!directory.0.join("service").exists());

        fs::set_permissions(&directory.0, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.0.join("service");
        fs::DirBuilder::new().create(&path).unwrap();
        let in_the_way = listen(&path).unwrap_err();
        assert_eq!(in_the_way.kind(), io::ErrorKind::AlreadyExists);
        assert!(fs::symlink_metadata(&path).unwrap().is_dir());

        let link = directory.0.join("link");
        std::os::unix::fs::symlink(&directory.0, &link).unwrap();
        let through_link = listen(&link.join("service")).unwrap_err();
        assert_eq!(through_link.kind(), io::ErrorKind::PermissionDenied);
    }
}
