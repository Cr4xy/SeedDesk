//! Brightness the machine's login manager sets for this desktop's login:
//! logind's `Session.SetBrightness` on the adopted login's own object, asked
//! by the desktop account. logind writes the kernel attribute itself, so no
//! attribute is opened for writing here and no root grant on it is needed.
//!
//! logind names the device by subsystem and kernel name. Callers pin and
//! revalidate the device they read before and after a write; a device
//! replaced under the same name between those checks is reported as changed
//! by the check that follows the write.
use super::service_user_bus::{BusIdentity, UserBus};
use crate::{
    dbus::{Message, Value},
    desktop_protocol::PowerOutcome,
    login_session::LoginSession,
};
use anyhow::{ensure, Context, Result};
use std::path::PathBuf;

pub(super) const BACKLIGHT: &str = "backlight";
pub(super) const LEDS: &str = "leds";

const LOGIN: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";

pub(super) trait BrightnessWriter: Send {
    fn set(&mut self, subsystem: &'static str, name: &str, value: u32) -> PowerOutcome;
}

pub(super) fn set_brightness(session: &str, subsystem: &str, name: &str, value: u32) -> Message {
    Message::call(LOGIN, session, SESSION, "SetBrightness").with_body(vec![
        Value::Str(subsystem.to_owned()),
        Value::Str(name.to_owned()),
        Value::Uint32(value),
    ])
}

pub(super) fn valid_login_object(path: &str) -> bool {
    path.strip_prefix("/org/freedesktop/login1/session/")
        .is_some_and(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

/// A connection of the desktop account in its adopted login, opened when
/// the first write needs it and opened again after it failed.
pub(super) struct SessionBrightness {
    bus_path: PathBuf,
    identity: BusIdentity,
    /// The login whose object is asked; the broker's own login when unset.
    login: Option<String>,
    connected: Option<(UserBus, String)>,
}

impl SessionBrightness {
    pub(super) fn new(bus_path: PathBuf, identity: BusIdentity, login: Option<String>) -> Self {
        Self {
            bus_path,
            identity,
            login,
            connected: None,
        }
    }

    fn connect(&mut self) -> Result<&mut (UserBus, String)> {
        if self.connected.is_none() {
            let login = match &self.login {
                Some(login) => login.clone(),
                None => LoginSession::from_process_environment()?.id,
            };
            let mut user = UserBus::open(&self.bus_path, self.identity)?;
            let serial = user.bus.send(
                Message::call(LOGIN, LOGIN_PATH, MANAGER, "GetSession")
                    .with_body(vec![Value::Str(login)]),
            )?;
            let reply = user.bus.await_reply(serial)?;
            let path = match reply.body.as_slice() {
                [Value::ObjectPath(path)] => path.clone(),
                _ => anyhow::bail!("logind named no object for this desktop's login"),
            };
            ensure!(
                valid_login_object(&path),
                "logind named an unexpected object for this desktop's login"
            );
            self.connected = Some((user, path));
        }
        self.connected
            .as_mut()
            .context("the login's brightness connection")
    }
}

impl BrightnessWriter for SessionBrightness {
    fn set(&mut self, subsystem: &'static str, name: &str, value: u32) -> PowerOutcome {
        let (user, session) = match self.connect() {
            Ok(connected) => connected,
            Err(error) => {
                tracing::warn!(event = "session_brightness_unavailable", %error);
                return PowerOutcome::Unavailable;
            }
        };
        let answer = user
            .bus
            .send(set_brightness(session, subsystem, name, value))
            .and_then(|serial| user.bus.await_reply(serial));
        let closed = user.bus.is_closed();
        if closed {
            self.connected = None;
        }
        match answer {
            Ok(_) => PowerOutcome::Accepted,
            Err(error) => {
                tracing::warn!(event = "session_brightness_refused", subsystem, %error);
                if closed {
                    PowerOutcome::Unavailable
                } else {
                    PowerOutcome::Failed
                }
            }
        }
    }
}

/// A unit test's stand-in for logind: writes the level into the device's
/// attribute below `root`, as logind does below `/sys/class/<subsystem>`.
#[cfg(test)]
pub(super) struct AttributeWriter {
    pub root: PathBuf,
    pub writes: Vec<(&'static str, String, u32)>,
}

#[cfg(test)]
impl AttributeWriter {
    pub(super) fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            writes: Vec::new(),
        }
    }
}

#[cfg(test)]
impl BrightnessWriter for AttributeWriter {
    fn set(&mut self, subsystem: &'static str, name: &str, value: u32) -> PowerOutcome {
        self.writes.push((subsystem, name.to_owned(), value));
        // atomic-write: exempt the stand-in models logind writing a kernel attribute in place.
        match std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(self.root.join(name).join("brightness"))
            .and_then(|mut file| std::io::Write::write_all(&mut file, value.to_string().as_bytes()))
        {
            Ok(()) => PowerOutcome::Accepted,
            Err(_) => PowerOutcome::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_names_only_the_logins_object_subsystem_device_and_level() {
        let call = set_brightness(
            "/org/freedesktop/login1/session/c1",
            LEDS,
            "input1::kbd_backlight",
            2,
        );
        assert_eq!(call.destination.as_deref(), Some(LOGIN));
        assert_eq!(
            call.path.as_deref(),
            Some("/org/freedesktop/login1/session/c1")
        );
        assert!(call.is(SESSION, "SetBrightness"));
        assert_eq!(
            call.body,
            vec![
                Value::Str("leds".into()),
                Value::Str("input1::kbd_backlight".into()),
                Value::Uint32(2)
            ]
        );
    }

    #[test]
    fn an_unreachable_login_manager_leaves_brightness_unavailable() {
        let directory = tempfile::tempdir().unwrap();
        let mut writer = SessionBrightness::new(
            directory.path().join("absent-bus"),
            BusIdentity::Test,
            Some("c1".into()),
        );
        assert_eq!(writer.set(BACKLIGHT, "panel", 1), PowerOutcome::Unavailable);
        assert!(writer.connected.is_none());
    }
}
