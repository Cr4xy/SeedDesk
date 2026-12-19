//! Standard application requests which hold automatic idle policy off.
//!
//! A helper process is activated on each application's private session bus for
//! the historical ScreenSaver compatibility name. The service implementation
//! also models the portal spelling for direct protocol coverage, while the
//! combined desktop portal owns production portal handles alongside its other
//! inhibition flags. Every cookie or modeled handle is tied to the bus sender
//! which created it, and the activated helper keeps one bounded broker
//! connection alive for its lifetime. Caller text never leaves this process.
//! The stable broker authenticates that connection's process tree before
//! reporting the trusted launch identity and count to the replaceable desktop
//! generation, where lock policy lives.

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result};
use seeddesk_core::desktop_protocol::{
    IDLE_INHIBITOR_BROKER_ENV, IDLE_INHIBITOR_WIRE_VERSION, MAX_IDLE_INHIBITORS_PER_APPLICATION,
};

use crate::dbus::{Message, MessageKind, Value, INTROSPECTABLE_INTERFACE, PEER_INTERFACE};

pub const SCREENSAVER_NAME: &str = "org.freedesktop.ScreenSaver";
pub const SCREENSAVER_PATH: &str = "/org/freedesktop/ScreenSaver";
pub const SCREENSAVER_INTERFACE: &str = "org.freedesktop.ScreenSaver";
pub const PORTAL_INHIBIT_INTERFACE: &str = "org.freedesktop.portal.Inhibit";
pub const PORTAL_REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";

const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_REQUEST_PREFIX: &str = "/org/freedesktop/portal/desktop/request/";
const PORTAL_IDLE_FLAG: u32 = 8;
const MAX_APPLICATION_NAME_BYTES: usize = 256;
const MAX_REASON_BYTES: usize = 1024;
const MAX_WINDOW_IDENTIFIER_BYTES: usize = 1024;
const MAX_HANDLE_TOKEN_BYTES: usize = 64;
const MAX_PORTAL_OPTIONS: usize = 16;
const BROKER_IO_TIMEOUT: Duration = Duration::from_secs(5);
/// The broker taking this helper's introduction and count updates and
/// answering each. The socket's own timeouts only end one wait early.
const BROKER_LEASE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.idle_inhibitor_lease");

const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const ACCESS_DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";
const LIMITS_EXCEEDED: &str = "org.freedesktop.DBus.Error.LimitsExceeded";
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";
const NOT_ALLOWED: &str = "org.freedesktop.portal.Error.NotAllowed";

/// Caller-owned state for the two standard APIs on one private application
/// bus. No supplied name or reason is retained.
pub struct Service {
    exposure: Exposure,
    cookies: BTreeMap<u32, String>,
    requests: BTreeMap<String, String>,
    next_cookie: u32,
    lease: Option<Lease>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Exposure {
    Portal,
    ScreenSaver,
}

impl Service {
    pub fn from_environment(name: &str) -> Result<Self> {
        let exposure = Exposure::for_name(name).context("unknown idle-inhibition service name")?;
        Ok(Self {
            exposure,
            cookies: BTreeMap::new(),
            requests: BTreeMap::new(),
            next_cookie: 1,
            lease: Some(Lease::from_environment()?),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(name: &str) -> Self {
        Self {
            exposure: Exposure::for_name(name).expect("the test names a standard service"),
            cookies: BTreeMap::new(),
            requests: BTreeMap::new(),
            next_cookie: 1,
            lease: None,
        }
    }

    fn count(&self) -> u32 {
        u32::try_from(self.cookies.len().saturating_add(self.requests.len())).unwrap_or(u32::MAX)
    }

    fn full(&self) -> bool {
        self.count() >= MAX_IDLE_INHIBITORS_PER_APPLICATION
    }

    fn publish(&mut self) -> Result<()> {
        let count = self.count();
        if let Some(lease) = self.lease.as_mut() {
            lease.publish(count)?;
        }
        Ok(())
    }

    /// Answers one method call served by this module, or `None` when the
    /// appearance portal owns the interface instead.
    pub fn answer(&mut self, call: &Message) -> Result<Option<Message>> {
        if self.exposure == Exposure::Portal
            && call.path.as_deref() == Some(PORTAL_PATH)
            && call.is(PORTAL_INHIBIT_INTERFACE, "Inhibit")
        {
            return self.portal_inhibit(call).map(Some);
        }
        if self.exposure == Exposure::Portal
            && call
                .path
                .as_deref()
                .is_some_and(|path| path.starts_with(PORTAL_REQUEST_PREFIX))
        {
            return self.portal_request(call).map(Some);
        }
        if self.exposure == Exposure::ScreenSaver && call.path.as_deref() == Some(SCREENSAVER_PATH)
        {
            return self.screensaver(call).map(Some);
        }
        Ok(None)
    }

    pub fn caller_disappeared(&mut self, signal: &Message) -> Result<()> {
        if signal.kind != MessageKind::Signal
            || !signal.is("org.freedesktop.DBus", "NameOwnerChanged")
            || signal.sender.as_deref() != Some("org.freedesktop.DBus")
        {
            return Ok(());
        }
        let [Value::Str(name), Value::Str(old_owner), Value::Str(new_owner)] =
            signal.body.as_slice()
        else {
            return Ok(());
        };
        if !name.starts_with(':') || old_owner != name || !new_owner.is_empty() {
            return Ok(());
        }
        let before = self.count();
        self.cookies.retain(|_, sender| sender != name);
        self.requests.retain(|_, sender| sender != name);
        if self.count() != before {
            self.publish()?;
        }
        Ok(())
    }

    fn portal_inhibit(&mut self, call: &Message) -> Result<Message> {
        let [Value::Str(window), Value::Uint32(flags), Value::Array { element, items }] =
            call.body.as_slice()
        else {
            return Ok(error(call, INVALID_ARGS, "Inhibit expects (sua{sv})"));
        };
        if element != "{sv}"
            || items.len() > MAX_PORTAL_OPTIONS
            || !items.iter().all(|item| {
                matches!(item, Value::DictEntry(key, value)
                    if matches!(key.as_ref(), Value::Str(_))
                        && matches!(value.as_ref(), Value::Variant(_)))
            })
            || window.len() > MAX_WINDOW_IDENTIFIER_BYTES
        {
            return Ok(error(
                call,
                INVALID_ARGS,
                "Inhibit options are malformed or oversized",
            ));
        }
        let mut option_names = std::collections::BTreeSet::new();
        if !items.iter().all(|item| match item {
            Value::DictEntry(key, _) => key
                .as_str()
                .is_some_and(|key| option_names.insert(key.to_owned())),
            _ => false,
        }) {
            return Ok(error(
                call,
                INVALID_ARGS,
                "Inhibit options contain a duplicate key",
            ));
        }
        if *flags != PORTAL_IDLE_FLAG {
            return Ok(error(
                call,
                NOT_ALLOWED,
                "SeedDesk supports only the idle inhibit flag (8)",
            ));
        }
        let options = Value::Array {
            element: element.clone(),
            items: items.clone(),
        };
        if options.entry("reason").is_some_and(|reason| {
            reason
                .as_str()
                .is_none_or(|reason| reason.len() > MAX_REASON_BYTES)
        }) {
            return Ok(error(
                call,
                INVALID_ARGS,
                "the inhibit reason is malformed or oversized",
            ));
        }
        if self.full() {
            return Ok(error(
                call,
                LIMITS_EXCEEDED,
                "the application has too many idle inhibitors",
            ));
        }
        let Some(sender) = unique_sender(call) else {
            return Ok(error(
                call,
                ACCESS_DENIED,
                "the caller has no unique bus identity",
            ));
        };
        let token = match options.entry("handle_token") {
            Some(Value::Str(token)) if valid_handle_token(token) => token.clone(),
            Some(_) => {
                return Ok(error(
                    call,
                    INVALID_ARGS,
                    "handle_token is not a valid object-path element",
                ));
            }
            None => format!("seeddesk_{}", call.serial),
        };
        let sender_path = crate::dbus_endpoint::sanitize_sender_dots(sender);
        let handle = format!("{PORTAL_REQUEST_PREFIX}{sender_path}/{token}");
        if self.requests.contains_key(&handle) {
            return Ok(error(
                call,
                INVALID_ARGS,
                "that request handle is already active",
            ));
        }
        self.requests.insert(handle.clone(), sender.to_owned());
        if let Err(failure) = self.publish() {
            self.requests.remove(&handle);
            return Err(failure);
        }
        Ok(Message::reply_to(call, vec![Value::ObjectPath(handle)]))
    }

    fn portal_request(&mut self, call: &Message) -> Result<Message> {
        let path = call.path.as_deref().unwrap_or_default();
        let Some(owner) = self.requests.get(path) else {
            return Ok(error(
                call,
                UNKNOWN_OBJECT,
                "the inhibit request is not active",
            ));
        };
        if call.is(INTROSPECTABLE_INTERFACE, "Introspect") {
            return Ok(if call.body.is_empty() {
                Message::reply_to(
                    call,
                    vec![Value::Str(PORTAL_REQUEST_INTROSPECTION.to_owned())],
                )
            } else {
                error(call, INVALID_ARGS, "Introspect takes no arguments")
            });
        }
        if call.is(PEER_INTERFACE, "Ping") {
            return Ok(if call.body.is_empty() {
                Message::reply_to(call, Vec::new())
            } else {
                error(call, INVALID_ARGS, "Ping takes no arguments")
            });
        }
        if !call.is(PORTAL_REQUEST_INTERFACE, "Close") {
            return Ok(error(
                call,
                UNKNOWN_METHOD,
                "the request supports only Close",
            ));
        }
        if !call.body.is_empty() {
            return Ok(error(call, INVALID_ARGS, "Close takes no arguments"));
        }
        let Some(sender) = unique_sender(call) else {
            return Ok(error(
                call,
                ACCESS_DENIED,
                "the caller has no unique bus identity",
            ));
        };
        if owner != sender {
            return Ok(error(
                call,
                ACCESS_DENIED,
                "only the request owner may close it",
            ));
        }
        self.requests.remove(path);
        self.publish()?;
        Ok(Message::reply_to(call, Vec::new()))
    }

    fn screensaver(&mut self, call: &Message) -> Result<Message> {
        if call.is(SCREENSAVER_INTERFACE, "Inhibit") {
            let [Value::Str(application_name), Value::Str(reason)] = call.body.as_slice() else {
                return Ok(error(call, INVALID_ARGS, "Inhibit expects (ss)"));
            };
            if application_name.len() > MAX_APPLICATION_NAME_BYTES
                || reason.len() > MAX_REASON_BYTES
            {
                return Ok(error(call, INVALID_ARGS, "the inhibit text is oversized"));
            }
            if self.full() {
                return Ok(error(
                    call,
                    LIMITS_EXCEEDED,
                    "the application has too many idle inhibitors",
                ));
            }
            let Some(sender) = unique_sender(call) else {
                return Ok(error(
                    call,
                    ACCESS_DENIED,
                    "the caller has no unique bus identity",
                ));
            };
            let cookie = self.next_cookie();
            self.cookies.insert(cookie, sender.to_owned());
            if let Err(failure) = self.publish() {
                self.cookies.remove(&cookie);
                return Err(failure);
            }
            return Ok(Message::reply_to(call, vec![Value::Uint32(cookie)]));
        }
        if call.is(SCREENSAVER_INTERFACE, "UnInhibit") {
            let [Value::Uint32(cookie)] = call.body.as_slice() else {
                return Ok(error(call, INVALID_ARGS, "UnInhibit expects (u)"));
            };
            let Some(owner) = self.cookies.get(cookie) else {
                return Ok(error(
                    call,
                    INVALID_ARGS,
                    "the inhibit cookie is not active",
                ));
            };
            let Some(sender) = unique_sender(call) else {
                return Ok(error(
                    call,
                    ACCESS_DENIED,
                    "the caller has no unique bus identity",
                ));
            };
            if owner != sender {
                return Ok(error(
                    call,
                    ACCESS_DENIED,
                    "only the cookie owner may release it",
                ));
            }
            self.cookies.remove(cookie);
            self.publish()?;
            return Ok(Message::reply_to(call, Vec::new()));
        }
        if call.is(INTROSPECTABLE_INTERFACE, "Introspect") {
            return Ok(if call.body.is_empty() {
                Message::reply_to(call, vec![Value::Str(SCREENSAVER_INTROSPECTION.to_owned())])
            } else {
                error(call, INVALID_ARGS, "Introspect takes no arguments")
            });
        }
        if call.is(PEER_INTERFACE, "Ping") {
            return Ok(if call.body.is_empty() {
                Message::reply_to(call, Vec::new())
            } else {
                error(call, INVALID_ARGS, "Ping takes no arguments")
            });
        }
        Ok(error(
            call,
            UNKNOWN_METHOD,
            "SeedDesk exposes only idle Inhibit and UnInhibit, not screensaver visuals or state",
        ))
    }

    fn next_cookie(&mut self) -> u32 {
        loop {
            let cookie = self.next_cookie.max(1);
            self.next_cookie = cookie.checked_add(1).unwrap_or(1);
            if !self.cookies.contains_key(&cookie) {
                return cookie;
            }
        }
    }
}

impl Exposure {
    fn for_name(name: &str) -> Option<Self> {
        match name {
            crate::appearance::PORTAL_NAME => Some(Self::Portal),
            SCREENSAVER_NAME => Some(Self::ScreenSaver),
            _ => None,
        }
    }
}

fn unique_sender(call: &Message) -> Option<&str> {
    call.sender
        .as_deref()
        .filter(|sender| sender.starts_with(':') && sender.len() <= 255)
}

fn valid_handle_token(token: &str) -> bool {
    crate::dbus_endpoint::valid_handle_token(token, MAX_HANDLE_TOKEN_BYTES)
}

fn error(call: &Message, name: &str, message: &str) -> Message {
    Message::error_to(call, name, message)
}

struct Lease {
    stream: UnixStream,
    published: u8,
}

impl Lease {
    fn from_environment() -> Result<Self> {
        let socket = PathBuf::from(
            std::env::var_os(IDLE_INHIBITOR_BROKER_ENV)
                .context("the broker's application idle-inhibitor socket is missing")?,
        );
        let layout = seeddesk_core::locations::RuntimeLocations::from_session()?;
        anyhow::ensure!(
            socket == layout.runtime_directory().join("idle-inhibit"),
            "the idle-inhibitor endpoint disagrees with the session layout"
        );
        let stream = seeddesk_core::unix_socket::connect_broker(&layout, "idle-inhibit", None)
            .context("connect the idle-inhibitor lifetime to the desktop broker")?;
        let mut broker = watched(&stream)?;
        broker
            .write_all(&[IDLE_INHIBITOR_WIRE_VERSION, 0])
            .context("introduce the idle-inhibitor connection")?;
        let mut accepted = [0_u8; 1];
        broker
            .read_exact(&mut accepted)
            .context("read idle-inhibitor broker admission")?;
        if accepted != [1] {
            anyhow::bail!("the broker did not admit this application idle-inhibitor service");
        }
        Ok(Self {
            stream,
            published: 0,
        })
    }

    fn publish(&mut self, count: u32) -> Result<()> {
        let count = u8::try_from(count)
            .ok()
            .filter(|count| u32::from(*count) <= MAX_IDLE_INHIBITORS_PER_APPLICATION)
            .context("idle-inhibitor count exceeds its protocol bound")?;
        if count == self.published {
            return Ok(());
        }
        let mut broker = watched(&self.stream)?;
        broker
            .write_all(&[count])
            .context("publish the idle-inhibitor count to the desktop broker")?;
        let mut accepted = [0_u8; 1];
        broker
            .read_exact(&mut accepted)
            .context("read idle-inhibitor update acceptance")?;
        if accepted != [1] {
            anyhow::bail!("the broker refused the idle-inhibitor count update");
        }
        self.published = count;
        Ok(())
    }
}

/// The broker's end of a lease, read and written with its timeouts decided
/// on [`BROKER_LEASE`]: the broker answers from its loop, which a starved
/// machine may turn late, and under the harness that loop is a test's.
fn watched(stream: &UnixStream) -> Result<seeddesk_core::unix_socket::Watched<'_>> {
    seeddesk_core::unix_socket::Watched::new(
        stream,
        BROKER_LEASE,
        Some(BROKER_IO_TIMEOUT),
        Some(BROKER_IO_TIMEOUT),
    )
    .context("bound idle-inhibitor broker reads and writes")
}

#[cfg(test)]
pub const PORTAL_INTROSPECTION_FRAGMENT: &str = "\
\x20 <interface name=\"org.freedesktop.portal.Inhibit\">\n\
\x20   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
\x20   <method name=\"Inhibit\">\n\
\x20     <arg type=\"s\" name=\"window\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" name=\"flags\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20 </interface>\n";

const PORTAL_REQUEST_INTROSPECTION: &str = "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n\
<node>\n\
\x20 <interface name=\"org.freedesktop.portal.Request\">\n\
\x20   <method name=\"Close\"/>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Introspectable\">\n\
\x20   <method name=\"Introspect\"><arg type=\"s\" name=\"xml\" direction=\"out\"/></method>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Peer\">\n\
\x20   <method name=\"Ping\"/>\n\
\x20 </interface>\n\
</node>\n";

const SCREENSAVER_INTROSPECTION: &str = "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n\
<node>\n\
\x20 <interface name=\"org.freedesktop.ScreenSaver\">\n\
\x20   <method name=\"Inhibit\"><arg type=\"s\" name=\"application_name\" direction=\"in\"/><arg type=\"s\" name=\"reason\" direction=\"in\"/><arg type=\"u\" name=\"cookie\" direction=\"out\"/></method>\n\
\x20   <method name=\"UnInhibit\"><arg type=\"u\" name=\"cookie\" direction=\"in\"/></method>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Introspectable\">\n\
\x20   <method name=\"Introspect\"><arg type=\"s\" name=\"xml\" direction=\"out\"/></method>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Peer\">\n\
\x20   <method name=\"Ping\"/>\n\
\x20 </interface>\n\
</node>\n";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portal_dbus::contract_test_support::{
        assert_introspection, assert_owner_only_close, assert_single_error, close_call,
        disappeared_sender_signal, name_owner_changed,
    };

    fn call(sender: &str, path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
        let mut msg = Message::call("destination", path, interface, member).with_body(body);
        msg.sender = Some(sender.to_owned());
        msg.serial = 7;
        msg
    }

    fn options(token: &str, reason: &str) -> Value {
        crate::dbus_endpoint::dictionary([
            ("handle_token", Value::Str(token.to_owned())),
            ("reason", Value::Str(reason.to_owned())),
        ])
    }

    #[test]
    fn idle_inhibit_screensaver_and_portal_ownership_disconnect_and_api_isolation() {
        let mut screen = Service::for_test(SCREENSAVER_NAME);
        let screen_inhibit = |sender: &str| {
            call(
                sender,
                SCREENSAVER_PATH,
                SCREENSAVER_INTERFACE,
                "Inhibit",
                vec![
                    Value::Str("untrusted name".into()),
                    Value::Str("reason".into()),
                ],
            )
        };
        let first_cookie = screen
            .answer(&screen_inhibit(":1.2"))
            .unwrap()
            .unwrap()
            .body[0]
            .as_i64()
            .unwrap() as u32;
        let second_cookie = screen
            .answer(&screen_inhibit(":1.3"))
            .unwrap()
            .unwrap()
            .body[0]
            .as_i64()
            .unwrap() as u32;
        assert!(first_cookie != second_cookie && screen.count() == 2);
        assert_single_error(
            &screen
                .answer(&call(
                    ":1.3",
                    SCREENSAVER_PATH,
                    SCREENSAVER_INTERFACE,
                    "UnInhibit",
                    vec![Value::Uint32(first_cookie)],
                ))
                .unwrap()
                .unwrap(),
            ACCESS_DENIED,
        );
        screen
            .caller_disappeared(&name_owner_changed(":1.99", ":1.2", ":1.2", ""))
            .unwrap();
        assert_eq!(screen.count(), 2);
        screen
            .caller_disappeared(&disappeared_sender_signal(":1.2"))
            .unwrap();
        assert!(screen.count() == 1 && screen.cookies.contains_key(&second_cookie));

        let mut portal = Service::for_test(crate::appearance::PORTAL_NAME);
        for flags in [0, 1, 2, 4, PORTAL_IDLE_FLAG | 4] {
            let req = call(
                ":1.2",
                PORTAL_PATH,
                PORTAL_INHIBIT_INTERFACE,
                "Inhibit",
                vec![
                    Value::Str(String::new()),
                    Value::Uint32(flags),
                    options("one", "video"),
                ],
            );
            assert_single_error(&portal.answer(&req).unwrap().unwrap(), NOT_ALLOWED);
        }
        let inhibit = call(
            ":1.2",
            PORTAL_PATH,
            PORTAL_INHIBIT_INTERFACE,
            "Inhibit",
            vec![
                Value::Str(String::new()),
                Value::Uint32(8),
                options("one", "video"),
            ],
        );
        let handle = portal.answer(&inhibit).unwrap().unwrap().body[0]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(portal.count(), 1);
        assert_owner_only_close(
            |m| portal.answer(m).unwrap().map(|r| vec![r]),
            &handle,
            PORTAL_REQUEST_INTERFACE,
            ":1.2",
            ":1.3",
            ACCESS_DENIED,
        );
        assert_eq!(portal.count(), 0);
        assert_single_error(
            &portal
                .answer(&call(
                    ":1.2",
                    &handle,
                    INTROSPECTABLE_INTERFACE,
                    "Introspect",
                    Vec::new(),
                ))
                .unwrap()
                .unwrap(),
            UNKNOWN_OBJECT,
        );

        let mut disc = inhibit.clone();
        disc.sender = Some(":1.4".to_owned());
        disc.serial = 8;
        let disc_handle = portal.answer(&disc).unwrap().unwrap().body[0]
            .as_str()
            .unwrap()
            .to_owned();
        portal
            .caller_disappeared(&disappeared_sender_signal(":1.4"))
            .unwrap();
        assert_eq!(portal.count(), 0);
        assert_single_error(
            &portal
                .answer(&close_call(":1.4", &disc_handle, PORTAL_REQUEST_INTERFACE))
                .unwrap()
                .unwrap(),
            UNKNOWN_OBJECT,
        );

        assert!(portal.answer(&screen_inhibit(":1.2")).unwrap().is_none());
        assert!(screen.answer(&inhibit).unwrap().is_none());
        assert_introspection(
            PORTAL_INTROSPECTION_FRAGMENT,
            &["org.freedesktop.portal.Inhibit"],
            &["QueryEndResponse"],
            None,
        );
        assert_introspection(
            SCREENSAVER_INTROSPECTION,
            &["Inhibit", "UnInhibit"],
            &[
                "name=\"Lock\"",
                "name=\"SetActive\"",
                "name=\"GetActive\"",
                "name=\"SimulateUserActivity\"",
            ],
            None,
        );
    }

    #[test]
    fn malformed_oversized_and_excess_requests_are_bounded() {
        let mut screen = Service::for_test(SCREENSAVER_NAME);
        for bad in [
            call(
                ":1.2",
                SCREENSAVER_PATH,
                SCREENSAVER_INTERFACE,
                "Inhibit",
                vec![Value::Str("only one argument".into())],
            ),
            call(
                ":1.2",
                SCREENSAVER_PATH,
                SCREENSAVER_INTERFACE,
                "Inhibit",
                vec![
                    Value::Str("app".into()),
                    Value::Str("x".repeat(MAX_REASON_BYTES + 1)),
                ],
            ),
        ] {
            assert_single_error(&screen.answer(&bad).unwrap().unwrap(), INVALID_ARGS);
        }

        let mut portal = Service::for_test(crate::appearance::PORTAL_NAME);
        let too_many = Value::Array {
            element: "{sv}".into(),
            items: (0..=MAX_PORTAL_OPTIONS)
                .map(|i| {
                    crate::dbus_endpoint::dict_entry(&format!("future_{i}"), Value::Bool(true))
                })
                .collect(),
        };
        let dup = crate::dbus_endpoint::dictionary([
            ("reason", Value::Str("one".into())),
            ("reason", Value::Str("two".into())),
        ]);
        for bad_opts in [too_many, dup] {
            let msg = call(
                ":1.2",
                PORTAL_PATH,
                PORTAL_INHIBIT_INTERFACE,
                "Inhibit",
                vec![
                    Value::Str(String::new()),
                    Value::Uint32(PORTAL_IDLE_FLAG),
                    bad_opts,
                ],
            );
            assert_single_error(&portal.answer(&msg).unwrap().unwrap(), INVALID_ARGS);
        }

        for i in 0..MAX_IDLE_INHIBITORS_PER_APPLICATION {
            let msg = call(
                ":1.2",
                PORTAL_PATH,
                PORTAL_INHIBIT_INTERFACE,
                "Inhibit",
                vec![
                    Value::Str(String::new()),
                    Value::Uint32(PORTAL_IDLE_FLAG),
                    options(&format!("hold_{i}"), "reason"),
                ],
            );
            assert!(portal.answer(&msg).unwrap().unwrap().error_name.is_none());
        }
        let p_excess = call(
            ":1.2",
            PORTAL_PATH,
            PORTAL_INHIBIT_INTERFACE,
            "Inhibit",
            vec![
                Value::Str(String::new()),
                Value::Uint32(PORTAL_IDLE_FLAG),
                options("one_too_many", "reason"),
            ],
        );
        assert_single_error(&portal.answer(&p_excess).unwrap().unwrap(), LIMITS_EXCEEDED);

        let s_inhibit = call(
            ":1.2",
            SCREENSAVER_PATH,
            SCREENSAVER_INTERFACE,
            "Inhibit",
            vec![Value::Str("app".into()), Value::Str("reason".into())],
        );
        for _ in 0..MAX_IDLE_INHIBITORS_PER_APPLICATION {
            assert!(screen
                .answer(&s_inhibit)
                .unwrap()
                .unwrap()
                .error_name
                .is_none());
        }
        assert_single_error(
            &screen.answer(&s_inhibit).unwrap().unwrap(),
            LIMITS_EXCEEDED,
        );
        assert_eq!(screen.count(), MAX_IDLE_INHIBITORS_PER_APPLICATION);
    }
}
