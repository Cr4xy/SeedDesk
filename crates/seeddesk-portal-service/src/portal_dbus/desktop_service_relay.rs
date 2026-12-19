//! The desktop's own services, for a program on this bus.
//!
//! A sandboxed program reaches no socket of the desktop: everything it asks
//! of SeedDesk goes through this portal, which the broker has verified as the
//! launch's relay and which knows which program is asking. `Open` hands the
//! program one socket on which it sends one request in the desktop service's
//! own format and reads every answer, exactly as it would on the desktop's
//! socket; the portal carries that request to the desktop as a relay call for
//! that program ([`seeddesk_core::desktop_service::relay_application_call`]).
//!
//! The relay carries only the services a sandboxed program sends for itself
//! ([`PROGRAM_RELAY_SERVICES`]) and answers every other request with a plain
//! refusal, without the desktop ever seeing it. A sandboxed program opens
//! files, links and folders through the standard OpenURI and FileManager1
//! portals instead.

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use seeddesk_core::service_principal::DelegatedProcessIdentity;

use super::{has_signature, CounterPermit, PolicyEndpoint, DBUS_INVALID_ARGS, PORTAL_PATH};
use crate::dbus::Message;

/// Allowlist of desktop services a sandboxed program may call (`desktop_access`, `file_question`,
/// `app_activation`, `printing_attention`, `locale`); all others are refused here before reaching
/// the desktop.
/// The desktop/broker still decides per-request permission (e.g., only Settings may change
/// `locale`).
pub const PROGRAM_RELAY_SERVICES: [&str; 5] = [
    "desktop_access",
    "file_question",
    "app_activation",
    "printing_attention",
    "locale",
];

/// The service a desktop service request names, read exactly as the desktop
/// reads it, so the relay and the desktop always judge one request by the
/// same name.
pub fn requested_service(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("service")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
}

/// The relay's answer to a request it does not carry, or `None` for one of
/// [`PROGRAM_RELAY_SERVICES`]. The refusal never repeats the requested name,
/// which the program chose.
fn program_relay_refusal(body: &[u8]) -> Option<Vec<u8>> {
    if requested_service(body)
        .is_some_and(|service| PROGRAM_RELAY_SERVICES.contains(&service.as_str()))
    {
        return None;
    }
    Some(
        br#"{"version":1,"result":"refused","reason":"SeedDesk does not offer this to programs in a sandbox."}"#
            .to_vec(),
    )
}

pub const INTERFACE: &str = "org.seeddesk.portal.DesktopService";
/// The most requests one bus carries at once. A program follows a handful of
/// desktop services for as long as it runs; far more is a program that has
/// stopped closing what it opened.
const MAX_OPEN: usize = 64;

pub const INTROSPECTION: &str = r#"  <interface name="org.seeddesk.portal.DesktopService">
    <method name="Open">
      <arg type="h" name="request" direction="out"/>
    </method>
  </interface>"#;

pub struct Relay {
    policy: PolicyEndpoint,
    open: Arc<AtomicUsize>,
}

impl Relay {
    pub fn new(policy: PolicyEndpoint) -> Self {
        Self {
            policy,
            open: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Answers `Open` (ignoring other calls) using the bus-authenticated caller identity: full
    /// portal identity if established, otherwise PID paired with start time so the broker can
    /// distinguish PID reuse.
    pub fn handle(
        &self,
        call: &Message,
        caller: Option<DelegatedProcessIdentity>,
        caller_pid: Option<u32>,
    ) -> Option<Vec<Message>> {
        if call.path.as_deref() != Some(PORTAL_PATH) || call.interface.as_deref() != Some(INTERFACE)
        {
            return None;
        }
        if call.member.as_deref() != Some("Open") || !has_signature(call, "") {
            return Some(vec![Message::error_to(
                call,
                DBUS_INVALID_ARGS,
                "The desktop service relay offers only Open, which takes no arguments.",
            )]);
        }
        let Some(caller) = caller.or_else(|| caller_pid.and_then(running_process)) else {
            return Some(vec![Message::error_to(
                call,
                "org.freedesktop.portal.Error.NotAllowed",
                "The program asking could not be identified.",
            )]);
        };
        let Some(permit) = CounterPermit::acquire(&self.open, MAX_OPEN) else {
            return Some(vec![Message::error_to(
                call,
                "org.freedesktop.DBus.Error.LimitsExceeded",
                "This program has too many desktop requests open. Close some and try again.",
            )]);
        };
        let answer = self.open_for(call, caller, permit);
        Some(vec![answer.unwrap_or_else(|| {
            Message::error_to(
                call,
                "org.freedesktop.portal.Error.Failed",
                "The desktop could not be asked. Try again.",
            )
        })])
    }

    fn open_for(
        &self,
        call: &Message,
        caller: DelegatedProcessIdentity,
        permit: CounterPermit,
    ) -> Option<Message> {
        let (program, relay) = sequenced_pair()?;
        let mut reply = Message::reply_to(call, Vec::new());
        let value = reply.attach_unix_fd(program).ok()?;
        reply.body = vec![value];
        let broker = self.policy.path().to_path_buf();
        std::thread::Builder::new()
            .name("desktop-service-relay".into())
            .spawn(move || {
                let _permit = permit;
                let _ = seeddesk_core::desktop_service::relay_application_call(
                    relay,
                    &broker,
                    caller,
                    program_relay_refusal,
                );
            })
            .ok()?;
        Some(reply)
    }
}

fn running_process(pid: u32) -> Option<DelegatedProcessIdentity> {
    let start_ticks =
        seeddesk_core::login_session::process_start_ticks(pid).filter(|ticks| *ticks != 0)?;
    Some(DelegatedProcessIdentity { pid, start_ticks })
}

/// Two connected sequenced-packet sockets, the kind the desktop's own
/// service socket is, so every request and answer stays one whole packet.
fn sequenced_pair() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: socketpair writes two new descriptors into the two-element array.
    let result = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    };
    if result != 0 {
        return None;
    }
    // SAFETY: both descriptors were just created and are owned only here.
    Some(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFUSAL: &[u8] =
        br#"{"version":1,"result":"refused","reason":"SeedDesk does not offer this to programs in a sandbox."}"#;

    fn request(service: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"service": service, "version": 1})).unwrap()
    }

    #[test]
    fn desktop_service_relay_allowlist_refusal_and_duplicate_service_contracts() {
        for service in PROGRAM_RELAY_SERVICES {
            assert_eq!(program_relay_refusal(&request(service)), None, "{service}");
        }
        let policy_call =
            crate::portal::encode_policy_call(crate::portal::PolicyCall::CloseApplication).unwrap();
        for body in [
            request("desktop_actions"),
            request("resource_open"),
            request("resource_choice"),
            request("file_manager"),
            request("open_with"),
            policy_call,
            br#"{"version":1,"operation":"list"}"#.to_vec(),
            b"not json".to_vec(),
        ] {
            assert_eq!(
                program_relay_refusal(&body).as_deref(),
                Some(REFUSAL),
                "{}",
                String::from_utf8_lossy(&body)
            );
        }
        for body in [
            br#"{"service":"locale","service":"desktop_actions"}"#.as_slice(),
            br#"{"service":"desktop_actions","service":"locale"}"#.as_slice(),
        ] {
            let read = requested_service(body).unwrap();
            assert_eq!(
                program_relay_refusal(body).is_none(),
                PROGRAM_RELAY_SERVICES.contains(&read.as_str()),
                "{read}"
            );
        }
    }
}
