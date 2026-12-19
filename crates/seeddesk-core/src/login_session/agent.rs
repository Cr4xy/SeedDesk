//! The login session's user manager advertises the SSH agent and locale.
//! The broker deliberately clears the desktop's own process environment.

use anyhow::{Context, Result};
use std::path::PathBuf;

/// Keep only the two settings SeedDesk uses from the manager's environment.
#[derive(Default)]
pub struct LoginEnvironment {
    pub ssh_agent: Option<PathBuf>,
    pub time_locale: Option<String>,
}

impl LoginEnvironment {
    pub fn from_assignments<'a>(assignments: impl IntoIterator<Item = &'a str>) -> Self {
        let mut ssh_agent = None;
        let mut locales = [None; 3];
        for assignment in assignments {
            let Some((name, value)) = assignment.split_once('=') else {
                continue;
            };
            match name {
                "SSH_AUTH_SOCK"
                    if ssh_agent.is_none() && std::path::Path::new(value).is_absolute() =>
                {
                    ssh_agent = Some(PathBuf::from(value));
                }
                "LC_ALL" => locales[0] = Some(value),
                "LC_TIME" => locales[1] = Some(value),
                "LANG" => locales[2] = Some(value),
                _ => {}
            }
        }
        // The first nonempty setting wins even when it names C or a locale
        // whose territory SeedDesk does not offer.
        let time_locale = locales
            .into_iter()
            .flatten()
            .find(|value| !value.is_empty())
            .map(str::to_owned);
        Self {
            ssh_agent,
            time_locale,
        }
    }
}

pub fn login_environment(uid: u32) -> Result<LoginEnvironment> {
    let mut bus =
        crate::dbus::Connection::open(&PathBuf::from(format!("/run/user/{uid}/bus")), uid)?;
    login_environment_from_bus(&mut bus)
}

/// The socket the login session's user manager advertises, if any.
pub fn login_agent(uid: u32) -> Result<Option<PathBuf>> {
    Ok(login_environment(uid)?.ssh_agent)
}

pub fn login_agent_from_bus(bus: &mut crate::dbus::Connection) -> Result<Option<PathBuf>> {
    Ok(login_environment_from_bus(bus)?.ssh_agent)
}

fn login_environment_from_bus(bus: &mut crate::dbus::Connection) -> Result<LoginEnvironment> {
    use crate::dbus::{Message, Value};
    let serial = bus.send(
        Message::call(
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.DBus.Properties",
            "Get",
        )
        .with_body(vec![
            Value::Str("org.freedesktop.systemd1.Manager".into()),
            Value::Str("Environment".into()),
        ]),
    )?;
    let message = bus.await_reply(serial)?;
    let items = message
        .body
        .first()
        .and_then(Value::as_array)
        .context("The login session did not return its environment property")?;
    Ok(LoginEnvironment::from_assignments(items.iter().filter_map(
        |value| match value {
            Value::Str(text) => Some(text.as_str()),
            _ => None,
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_time_locale_follows_category_precedence_in_any_order() {
        for (values, expected) in [
            (
                vec!["LANG=en_US", "LC_TIME=de_DE", "LC_ALL=en_GB"],
                Some("en_GB"),
            ),
            (vec!["LC_ALL=C", "LANG=en_US", "LC_TIME=de_DE"], Some("C")),
            (
                vec!["LC_TIME=de_DE", "LANG=en_US", "LC_ALL="],
                Some("de_DE"),
            ),
            (vec!["LC_TIME=", "LANG=en_US.UTF-8"], Some("en_US.UTF-8")),
            (vec!["LANGUAGE=de", "LC_MESSAGES=en_US", "LANG="], None),
            (vec![], None),
        ] {
            let login = LoginEnvironment::from_assignments(values.iter().copied());
            assert_eq!(login.time_locale.as_deref(), expected, "{values:?}");
        }
    }
}
