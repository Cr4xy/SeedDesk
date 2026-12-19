//! A system-bus connection authenticated by a desktop-user process in the
//! broker's adopted login. The broker retains the resources acquired on it;
//! replacing or stopping the desktop generation cannot release them.

use super::hardware_state::ApplicationSession;
use crate::{
    dbus::Connection,
    login_session::{
        parse_session_control_group, LoginSession, SessionPlacement, CONTROL_GROUP_ROOT,
    },
};
use anyhow::{ensure, Context, Result};
use std::path::Path;

#[derive(Clone, Copy)]
pub(super) enum BusIdentity {
    DesktopLogin,
    #[cfg(test)]
    Test,
    #[cfg(test)]
    Unavailable,
}

/// Keep alive while PolicyKit may resolve its PID, including during sleep protection after service
/// failure.
pub(super) struct UserBus {
    pub bus: Connection,
    pub pid: u32,
}

struct LoginSubject<'a> {
    uid: u32,
    real: u32,
    effective: u32,
    login: &'a str,
    placement: &'a SessionPlacement,
}

impl UserBus {
    pub fn open(path: &Path, identity: BusIdentity) -> Result<Self> {
        match identity {
            BusIdentity::DesktopLogin => Self::in_login(path),
            #[cfg(test)]
            BusIdentity::Unavailable => anyhow::bail!("the injected user helper could not start"),
            #[cfg(test)]
            BusIdentity::Test => Ok(Self {
                bus: Connection::open(path, unsafe { libc::geteuid() })?,
                pid: std::process::id(),
            }),
        }
    }

    fn in_login(path: &Path) -> Result<Self> {
        let session = ApplicationSession::from_environment("")?;
        let login = LoginSession::from_process_environment()?;
        let placement = login.placement().context("the desktop's login has ended")?;
        Self::in_login_with(
            path,
            LoginSubject {
                uid: session.uid,
                real: unsafe { libc::getuid() },
                effective: unsafe { libc::geteuid() },
                login: &login.id,
                placement: &placement,
            },
            || std::fs::read_to_string(format!("/proc/{}/cgroup", std::process::id())),
            Connection::open,
        )
    }

    fn in_login_with(
        path: &Path,
        subject: LoginSubject<'_>,
        own: impl FnOnce() -> std::io::Result<String>,
        open: impl FnOnce(&Path, u32) -> Result<Connection>,
    ) -> Result<Self> {
        let LoginSubject {
            uid,
            real,
            effective,
            login,
            placement,
        } = subject;
        ensure!(
            uid != 0 && placement.id == login && placement.belongs_to(uid),
            "the login belongs to another user"
        );
        let recorded = own().context("read the broker's login")?;
        let group = recorded
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .context("the broker has no unified group")?
            .trim();
        // Strip only the broker's own scope suffixes (installed delegated group or legacy
        // generation group); app launch groups and other descendants must not receive broker bus
        // identity.
        let scope = group
            .strip_suffix("/seeddesk/seeddesk-generation")
            .or_else(|| group.strip_suffix("/seeddesk-generation"))
            .unwrap_or(group);
        let (id, scope) = parse_session_control_group(&format!("0::{scope}"))
            .context("the broker is outside its login's desktop group")?;
        let own = SessionPlacement {
            id,
            scope: Path::new(CONTROL_GROUP_ROOT).join(scope),
        };
        validate_identity(uid, real, effective, login, &own)?;
        Ok(Self {
            bus: open(path, effective)?,
            pid: std::process::id(),
        })
    }
}

impl Drop for UserBus {
    fn drop(&mut self) {
        crate::socket_end::end_socket(&self.bus);
    }
}

fn validate_identity(
    uid: u32,
    real: u32,
    effective: u32,
    login: &str,
    placement: &SessionPlacement,
) -> Result<()> {
    ensure!(
        uid != 0 && real == uid && effective == uid,
        "the system bus must be opened with the desktop user's credentials"
    );
    ensure!(
        placement.id == login && placement.belongs_to(uid),
        "the bus process is outside the desktop's adopted login"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_bus_subject_is_the_ordinary_user_in_exactly_the_adopted_login() {
        let placement = SessionPlacement {
            id: "7".into(),
            scope: "/sys/fs/cgroup/user.slice/user-1000.slice/session-7.scope".into(),
        };
        assert!(validate_identity(1000, 1000, 1000, "7", &placement).is_ok());
        assert!(validate_identity(0, 0, 0, "7", &placement).is_err());
        assert!(validate_identity(1000, 0, 1000, "7", &placement).is_err());
        assert!(validate_identity(1000, 1000, 0, "7", &placement).is_err());
        assert!(validate_identity(1001, 1001, 1001, "7", &placement).is_err());
        assert!(
            validate_identity(1000, 1000, 1000, "8", &placement).is_err(),
            "a parallel login of the same account is not the adopted login"
        );
    }
    fn placement() -> SessionPlacement {
        SessionPlacement {
            id: "7".into(),
            scope: "/sys/fs/cgroup/user.slice/user-1000.slice/session-7.scope".into(),
        }
    }

    fn handed_bus() -> (Connection, Connection) {
        let (bus, server) = std::os::unix::net::UnixStream::pair().unwrap();
        (
            Connection::from_peer(bus).unwrap(),
            Connection::from_peer(server).unwrap(),
        )
    }
    #[test]
    fn in_login_opens_directly_only_for_the_user_in_the_adopted_login() {
        for (real, effective, own_id, allowed) in [
            (1000, 1000, "7", true),
            (0, 1000, "7", false),
            (0, 0, "7", false),
            (1000, 1000, "8", false),
        ] {
            let placement = placement();
            let (bus, _authority) = handed_bus();
            let result = UserBus::in_login_with(
                Path::new("/unused"),
                LoginSubject {
                    uid: 1000,
                    real,
                    effective,
                    login: "7",
                    placement: &placement,
                },
                || {
                    Ok(format!(
                        "0::/user.slice/user-1000.slice/session-{own_id}.scope\n"
                    ))
                },
                |_, uid| {
                    assert_eq!(uid, 1000);
                    assert!(allowed);
                    Ok(bus)
                },
            );
            assert_eq!(result.is_ok(), allowed);
        }
    }

    #[test]
    fn desktop_group_membership_retains_the_adopted_system_bus_identity() {
        for (group, allowed) in [
            (
                "/user.slice/user-1000.slice/session-7.scope/seeddesk-generation",
                true,
            ),
            (
                "/user.slice/user-1000.slice/session-8.scope/seeddesk-generation",
                false,
            ),
            (
                "/user.slice/user-1001.slice/session-7.scope/seeddesk-generation",
                false,
            ),
            ("/system.slice/seeddesk-spawner.service", false),
            (
                "/user.slice/user-1000.slice/session-7.scope/seeddesk-applications/launch-7",
                false,
            ),
            (
                "/user.slice/user-1000.slice/session-7.scope/seeddesk-generation/child",
                false,
            ),
            (
                "/user.slice/user-1000.slice/session-7.scope/other/seeddesk-generation",
                false,
            ),
            (
                "/user.slice/user-1000.slice/session-7.scope/seeddesk/seeddesk-generation",
                true,
            ),
            (
                "/user.slice/user-1000.slice/session-8.scope/seeddesk/seeddesk-generation",
                false,
            ),
            ("/user.slice/user-1000.slice/session-7.scope/seeddesk", false),
            (
                "/user.slice/user-1000.slice/session-7.scope/seeddesk/seeddesk-applications/launch-7",
                false,
            ),
        ] {
            let placement = placement();
            let (bus, _authority) = handed_bus();
            let result = UserBus::in_login_with(
                Path::new("/unused"),
                LoginSubject {
                    uid: 1000,
                    real: 1000,
                    effective: 1000,
                    login: "7",
                    placement: &placement,
                },
                || Ok(format!("0::{group}\n")),
                |_, uid| {
                    assert!(allowed);
                    assert_eq!(uid, 1000);
                    Ok(bus)
                },
            );
            assert_eq!(result.is_ok(), allowed, "{group}");
        }
    }
}
