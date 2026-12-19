//! Fixed broker endpoints for apps inside a SeedDesk session (outside-session programs use the
//! host's verified layout); the app trusts its parent's layout declaration like its Wayland socket.
//! Since same-account peers cannot be distinguished from an unconfined same-account impersonator,
//! apps intentionally do not re-parse activation receipts or NSS.
use std::{
    ffi::OsStr,
    fs, io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::{SocketAddr, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

/// Broker operations have fixed names; a caller cannot supply a path.
#[derive(Clone, Copy, Debug)]
pub enum BrokerSocket {
    ProcessPriority,
    GenerationControl,
    IdleInhibit,
    SessionControl,
}
impl BrokerSocket {
    fn name(self) -> &'static str {
        match self {
            Self::ProcessPriority => "process-priority",
            Self::GenerationControl => "generation-control.sock",
            Self::IdleInhibit => "idle-inhibit",
            Self::SessionControl => "application-session-control",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout;
impl Layout {
    fn declared(value: Option<&OsStr>) -> io::Result<Self> {
        match value {
            Some(value) if value == "account-v1" => Ok(Self),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "This application requires a SeedDesk account session.",
            )),
        }
    }
    fn directory(self, uid: u32) -> PathBuf {
        PathBuf::from(format!("/run/user/{uid}/seeddesk"))
    }
    fn peer_uid(self, uid: u32) -> u32 {
        uid
    }
}

/// Connect only to the declared layout, with the exact kernel peer UID.
/// No failure switches to another layout, and no endpoint environment override
/// is read. The timeout bounds a stopped listener, not an application policy.
pub fn connect(socket: BrokerSocket) -> io::Result<UnixStream> {
    let layout = Layout::declared(std::env::var_os("SEEDDESK_RUNTIME_LAYOUT").as_deref())?;
    let uid = rustix::process::getuid().as_raw();
    connect_at(&layout.directory(uid), socket, uid, layout.peer_uid(uid))
}
fn private_directory(path: &Path, uid: u32) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o7777 != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "SeedDesk's session directory must be private and belong to this account.",
        ));
    }
    Ok(())
}
fn connect_at(
    directory: &Path,
    socket: BrokerSocket,
    uid: u32,
    peer: u32,
) -> io::Result<UnixStream> {
    let path = directory.join(socket.name());
    private_directory(directory, uid)?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.file_type().is_socket() || metadata.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "SeedDesk's endpoint must be a real socket owned by this account.",
        ));
    }
    let timeout = Duration::from_secs(2);
    let stream = crate::user_service_socket::connect(
        &SocketAddr::from_pathname(&path)?,
        peer,
        timeout,
        // One bounded connect attempt. There is no enclosing operation whose
        // remaining budget would authorize another wait on a full listener.
        || Duration::ZERO,
    )?;
    let checked = private_directory(directory, uid).and_then(|()| {
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_socket() && metadata.uid() == uid {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "SeedDesk's endpoint changed while connecting.",
            ))
        }
    });
    if let Err(error) = checked {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Err(error);
    }
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{
        fs::{symlink, PermissionsExt},
        net::UnixListener,
    };
    #[test]
    fn only_the_broker_declaration_selects_fixed_names_and_exact_peers() {
        assert!(Layout::declared(None).is_err());
        assert!(Layout::declared(Some(OsStr::new("legacy"))).is_err());
        assert_eq!(
            Layout::declared(Some(OsStr::new("account-v1"))).unwrap(),
            Layout
        );
        assert!(Layout::declared(Some(OsStr::new("elsewhere"))).is_err());
        assert_eq!(Layout.directory(42), Path::new("/run/user/42/seeddesk"));
        assert_eq!(Layout.peer_uid(42), 42);
    }
    #[test]
    fn every_account_endpoint_connects_and_refuses_a_wrong_peer() {
        let scratch = crate::test_support::Directory::new("broker-socket");
        fs::set_permissions(&scratch.path, fs::Permissions::from_mode(0o700)).unwrap();
        let uid = rustix::process::getuid().as_raw();
        for socket in [
            BrokerSocket::ProcessPriority,
            BrokerSocket::GenerationControl,
            BrokerSocket::IdleInhibit,
            BrokerSocket::SessionControl,
        ] {
            let path = scratch.join(socket.name());
            let listener = UnixListener::bind(&path).unwrap();
            let stream = connect_at(&scratch.path, socket, uid, uid).unwrap();
            stream.shutdown(std::net::Shutdown::Both).unwrap();
            let server = listener.accept().unwrap().0;
            server.shutdown(std::net::Shutdown::Both).unwrap();
            assert_eq!(
                connect_at(&scratch.path, socket, uid, uid + 1)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
            let mut server = listener.accept().unwrap().0;
            use std::io::Read;
            assert_eq!(server.read(&mut [0]).unwrap(), 0);
            server.shutdown(std::net::Shutdown::Both).unwrap();
            drop(listener);
            fs::remove_file(path).unwrap();
        }
    }
    #[test]
    fn account_connections_refuse_links_and_nonprivate_directories() {
        let scratch = crate::test_support::Directory::new("broker-socket-refusal");
        fs::set_permissions(&scratch.path, fs::Permissions::from_mode(0o700)).unwrap();
        let uid = rustix::process::getuid().as_raw();
        let alias = scratch.join("directory-alias");
        symlink(&scratch.path, &alias).unwrap();
        assert!(connect_at(&alias, BrokerSocket::ProcessPriority, uid, uid).is_err());
        let path = scratch.join("process-priority");
        let target = scratch.join("real-socket");
        let _listener = UnixListener::bind(&target).unwrap();
        symlink(&target, &path).unwrap();
        assert!(connect_at(&scratch.path, BrokerSocket::ProcessPriority, uid, uid).is_err());
        fs::remove_file(&path).unwrap();
        let _listener = UnixListener::bind(&path).unwrap();
        for mode in [0o750, 0o770, 0o777] {
            fs::set_permissions(&scratch.path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(connect_at(&scratch.path, BrokerSocket::ProcessPriority, uid, uid).is_err());
        }
        fs::set_permissions(&scratch.path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
