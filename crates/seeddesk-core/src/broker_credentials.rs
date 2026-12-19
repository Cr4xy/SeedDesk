//! Account identity checks for the broker and its sockets.
use std::{io, os::unix::fs::MetadataExt, path::Path};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerCredentials {
    Root,
    Account(u32),
}
impl BrokerCredentials {
    pub fn current() -> Self {
        Self::from_effective_uid(unsafe { libc::geteuid() })
    }
    pub const fn from_effective_uid(uid: u32) -> Self {
        if uid == 0 {
            Self::Root
        } else {
            Self::Account(uid)
        }
    }
    pub fn validate_session(self, uid: u32) -> io::Result<()> {
        match self {
            Self::Account(account) if account != 0 && account == uid => Ok(()),
            Self::Root => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "SeedDesk must run as the desktop account; run make run-fast without sudo",
            )),
            Self::Account(_) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the broker belongs to another desktop account",
            )),
        }
    }
}
/// Account sockets already have their final owner. Never transfer ownership.
pub fn assign_socket_owner(path: &Path, uid: u32) -> io::Result<()> {
    validate_socket_owner(
        BrokerCredentials::current(),
        std::fs::symlink_metadata(path)?.uid(),
        uid,
    )
}
fn validate_socket_owner(credentials: BrokerCredentials, owner: u32, uid: u32) -> io::Result<()> {
    credentials.validate_session(uid)?;
    if owner == uid {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the socket is not owned by the desktop account",
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn socket_ownership_requires_the_desktop_account_without_chown() {
        validate_socket_owner(BrokerCredentials::Account(1000), 1000, 1000).unwrap();
        for (credentials, owner, uid) in [
            (BrokerCredentials::Root, 1000, 1000),
            (BrokerCredentials::Root, 0, 1000),
            (BrokerCredentials::Account(1000), 0, 1000),
            (BrokerCredentials::Account(1000), 1000, 1001),
            (BrokerCredentials::Account(0), 0, 0),
        ] {
            assert_eq!(
                validate_socket_owner(credentials, owner, uid)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }
}
