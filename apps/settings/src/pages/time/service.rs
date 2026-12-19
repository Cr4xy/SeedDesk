//! systemd timedated's public D-Bus API. No controller operation, elevated
//! command or time synchronization process is owned by this application.
use seeddesk_app_services::dbus::{Connection, Error, Message, NoCalls, Value};
use std::{path::Path, time::Duration};
const DEST: &str = "org.freedesktop.timedate1";
const PATH: &str = "/org/freedesktop/timedate1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const SET_TIMEOUT: Duration = Duration::from_secs(90);

pub(crate) fn call_timeout(method: &str) -> Duration {
    if method.starts_with("Set") {
        SET_TIMEOUT
    } else {
        QUERY_TIMEOUT
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub timezone: String,
    pub can_ntp: bool,
    pub ntp: bool,
    pub synchronized: bool,
    pub microseconds: u64,
}
pub struct TimeService {
    bus: Connection,
    #[cfg(test)]
    last_error: Option<Error>,
}
impl TimeService {
    #[cfg(not(test))]
    pub fn system() -> Result<Self, crate::service_locale::DeferredText> {
        Self::connect(Path::new("/run/dbus/system_bus_socket"))
    }
    #[cfg(test)]
    pub fn system() -> Result<Self, crate::service_locale::DeferredText> {
        Err("Tests cannot reach the host time service".into())
    }
    pub fn connect(path: &Path) -> Result<Self, crate::service_locale::DeferredText> {
        let mut bus = Connection::connect_with_timeout(path, CONNECT_TIMEOUT).map_err(describe)?;
        bus.set_read_timeout(READ_TIMEOUT).map_err(describe)?;
        Ok(Self {
            bus,
            #[cfg(test)]
            last_error: None,
        })
    }
    #[cfg(test)]
    pub(crate) fn last_error(&self) -> Option<&Error> {
        self.last_error.as_ref()
    }
    fn call(
        &mut self,
        interface: &str,
        method: &str,
        body: Vec<Value>,
    ) -> Result<Message, crate::service_locale::DeferredText> {
        let result = self.bus.call_with_timeout(
            Message::call(DEST, PATH, interface, method, body),
            &mut NoCalls,
            call_timeout(method),
        );
        #[cfg(test)]
        {
            self.last_error = result.as_ref().err().cloned();
        }
        result.map_err(describe)
    }
    pub fn status(&mut self) -> Result<Status, crate::service_locale::DeferredText> {
        let reply = self.call(
            "org.freedesktop.DBus.Properties",
            "GetAll",
            vec![Value::Str(DEST.into())],
        )?;
        let properties = reply.body.first().ok_or(crate::service_locale::deferred(
            "The time service returned an incomplete answer.",
            &[],
        ))?;
        let boolean = |name| {
            properties
                .entry(name)
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    crate::service_locale::deferred(
                        "The time service returned an incomplete answer.",
                        &[],
                    )
                    .to_owned()
                })
        };
        let timezone = properties
            .entry("Timezone")
            .and_then(Value::as_str)
            .filter(|z| valid_zone(z))
            .ok_or(crate::service_locale::deferred(
                "The time service returned an invalid time zone.",
                &[],
            ))?
            .to_owned();
        Ok(Status {
            timezone,
            can_ntp: boolean("CanNTP")?,
            ntp: boolean("NTP")?,
            synchronized: boolean("NTPSynchronized")?,
            microseconds: properties.entry("TimeUSec").and_then(Value::as_u64).ok_or(
                crate::service_locale::deferred(
                    "The time service returned an incomplete answer.",
                    &[],
                ),
            )?,
        })
    }
    pub fn zones(&mut self) -> Result<Vec<String>, crate::service_locale::DeferredText> {
        let reply = self.call(DEST, "ListTimezones", vec![])?;
        let values = reply
            .body
            .first()
            .and_then(Value::as_items)
            .filter(|v| v.len() <= 2048)
            .ok_or(crate::service_locale::deferred(
                "The time service returned too many time zones.",
                &[],
            ))?;
        let mut zones = values
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|z| valid_zone(z))
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        crate::service_locale::deferred(
                            "The time service returned an invalid time zone.",
                            &[],
                        )
                        .to_owned()
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        zones.sort();
        zones.dedup();
        Ok(zones)
    }
    pub fn timezone(&mut self, zone: &str) -> Result<(), crate::service_locale::DeferredText> {
        if !valid_zone(zone) {
            return Err(crate::service_locale::deferred(
                "Choose a valid time zone and date.",
                &[],
            ));
        }
        self.call(
            DEST,
            "SetTimezone",
            vec![Value::Str(zone.into()), Value::Bool(true)],
        )?;
        Ok(())
    }
    pub fn ntp(&mut self, enabled: bool) -> Result<(), crate::service_locale::DeferredText> {
        self.call(
            DEST,
            "SetNTP",
            vec![Value::Bool(enabled), Value::Bool(true)],
        )?;
        Ok(())
    }
    pub fn time(&mut self, microseconds: i64) -> Result<(), crate::service_locale::DeferredText> {
        self.call(
            DEST,
            "SetTime",
            vec![
                Value::I64(microseconds),
                Value::Bool(false),
                Value::Bool(true),
            ],
        )?;
        Ok(())
    }
}
pub fn valid_zone(zone: &str) -> bool {
    !zone.is_empty()
        && zone.len() <= 128
        && zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_+-".contains(&b))
        && zone
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}
pub(crate) fn describe(error: Error) -> crate::service_locale::DeferredText {
    eprintln!("settings: time service: {error}");
    match error.remote_name() {
        Some(
            "org.freedesktop.DBus.Error.AccessDenied"
            | "org.freedesktop.DBus.Error.AuthFailed"
            | "org.freedesktop.PolicyKit1.Error.Failed"
            | "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired",
        ) => crate::service_locale::deferred(
            "Authorization was denied or cancelled. No change was confirmed.",
            &[],
        ),
        Some(
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner",
        ) => crate::service_locale::deferred(
            "The time service is unavailable. Refresh to try again.",
            &[],
        ),
        Some("org.freedesktop.timedate1.AutomaticTimeSyncEnabled") => {
            crate::service_locale::deferred(
                "Turn off automatic synchronization before setting the time manually.",
                &[],
            )
        }
        Some(
            "org.freedesktop.DBus.Error.NoReply"
            | "org.freedesktop.DBus.Error.Disconnected"
            | "org.freedesktop.DBus.Error.Timeout",
        ) => crate::service_locale::deferred(
            "The time service connection was lost. Refresh to check the actual settings.",
            &[],
        ),
        Some("org.freedesktop.DBus.Error.InvalidArgs") => crate::service_locale::deferred(
            "The time service rejected this value. Check the date or time zone and try again.",
            &[],
        ),
        Some(_) => crate::service_locale::deferred(
            "The time service could not complete the request. Refresh to try again.",
            &[],
        ),
        _ => crate::service_locale::deferred(
            "The time service connection was lost. Refresh to check the actual settings.",
            &[],
        ),
    }
}
