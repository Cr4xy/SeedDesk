//! Deterministic NM provider: synthetic credentials only, no host service.
use super::{nm, radio::Cancellation, sharing::*, sharing_client};
use crate::test_harness::{object, objects, path, props, sections, text};
use seeddesk_app_services::dbus::{Error, Message, Value};
use std::time::Instant;

const PSK: &str = "synthetic-test-passphrase";
const PROFILE: &str = "/settings/1";
fn target() -> Target {
    Target {
        owner: ":1.44".into(),
        device: "/device/1".into(),
        interface: "wlan-test".into(),
        hardware_address: "00:11:22:33:44:55".into(),
        active: "/active/1".into(),
        access_point: "/ap/1".into(),
        ssid: b"Synthetic network".to_vec(),
    }
}
#[derive(Clone, Copy)]
enum Mutation {
    Owner,
    Uuid,
    Version,
    Device,
    Active,
    AccessPoint,
    Profile,
    Ssid,
}
struct Fake {
    owner: String,
    uuid: String,
    version: u64,
    udi: String,
    active: String,
    profile: String,
    ap_address: String,
    ssid: Vec<u8>,
    flags: u32,
    hidden: bool,
    key_mgmt: String,
    unsaved: bool,
    denied: bool,
    missing: bool,
    mutation: Option<Mutation>,
    cancel_on_secrets: Option<Cancellation>,
    calls: Vec<Message>,
    secrets: usize,
}
impl Default for Fake {
    fn default() -> Self {
        Self {
            owner: ":1.44".into(),
            uuid: "12345678-1234-4234-8234-123456789abc".into(),
            version: 7,
            udi: "synthetic-device".into(),
            active: "/active/1".into(),
            profile: PROFILE.into(),
            ap_address: "66:77:88:99:AA:BB".into(),
            ssid: b"Synthetic network".to_vec(),
            flags: 0,
            hidden: false,
            key_mgmt: "wpa-psk".into(),
            unsaved: false,
            denied: false,
            missing: false,
            mutation: None,
            cancel_on_secrets: None,
            calls: vec![],
            secrets: 0,
        }
    }
}
impl Fake {
    fn tree(&self) -> Value {
        objects(vec![
            object(
                "/device/1",
                &[
                    (
                        nm::DEVICE_INTERFACE,
                        props(&[
                            ("Udi", text(&self.udi)),
                            ("DeviceType", Value::U32(2)),
                            ("Interface", text("wlan-test")),
                            ("HwAddress", text("00:11:22:33:44:55")),
                            ("State", Value::U32(100)),
                            ("ActiveConnection", path(&self.active)),
                        ]),
                    ),
                    (
                        nm::WIRELESS_INTERFACE,
                        props(&[("ActiveAccessPoint", path("/ap/1"))]),
                    ),
                ],
            ),
            object(
                "/active/1",
                &[(
                    nm::ACTIVE_INTERFACE,
                    props(&[
                        ("Connection", path(&self.profile)),
                        ("Uuid", text(&self.uuid)),
                        ("Type", text("802-11-wireless")),
                        ("State", Value::U32(2)),
                        (
                            "Devices",
                            Value::Array {
                                element: "o".into(),
                                items: vec![path("/device/1")],
                            },
                        ),
                    ]),
                )],
            ),
            object(
                "/ap/1",
                &[(
                    nm::ACCESS_POINT_INTERFACE,
                    props(&[
                        ("HwAddress", text(&self.ap_address)),
                        ("Ssid", Value::Bytes(self.ssid.clone())),
                        ("Flags", Value::U32(1)),
                        ("WpaFlags", Value::U32(0)),
                        ("RsnFlags", Value::U32(0x100)),
                    ]),
                )],
            ),
            object(
                &self.profile,
                &[(
                    nm::CONNECTION_INTERFACE,
                    props(&[
                        ("VersionId", Value::U64(self.version)),
                        ("Unsaved", Value::Bool(self.unsaved)),
                    ]),
                )],
            ),
        ])
    }
    fn settings(&self) -> Value {
        sections(&[
            (
                "connection",
                props(&[
                    ("uuid", text(&self.uuid)),
                    ("type", text("802-11-wireless")),
                ]),
            ),
            (
                "802-11-wireless",
                props(&[
                    ("ssid", Value::Bytes(self.ssid.clone())),
                    ("hidden", Value::Bool(self.hidden)),
                    ("mode", text("infrastructure")),
                ]),
            ),
            (
                "802-11-wireless-security",
                props(&[
                    ("key-mgmt", text(&self.key_mgmt)),
                    ("psk-flags", Value::U32(self.flags)),
                ]),
            ),
        ])
    }
    fn call(&mut self, request: Message) -> Result<Message, Error> {
        let mut reply = Message::reply_to(&request);
        let member = request.member.clone().unwrap();
        if member != "GetNameOwner" {
            assert_eq!(
                request.destination.as_deref(),
                Some(self.owner.as_str()),
                "no well-known destination for credential/profile reads"
            );
        }
        self.calls.push(request);
        match member.as_str() {
            "GetNameOwner" => reply.body.push(text(&self.owner)),
            "GetManagedObjects" => reply.body.push(self.tree()),
            "GetSettings" => reply.body.push(self.settings()),
            "GetSecrets" => {
                self.secrets += 1;
                assert_eq!(
                    self.calls.last().unwrap().body,
                    vec![text("802-11-wireless-security")]
                );
                if self.denied {
                    return Err(Error::Remote {
                        name: "org.freedesktop.NetworkManager.Settings.PermissionDenied".into(),
                        text: "synthetic denial".into(),
                    });
                }
                reply.body.push(sections(&[(
                    "802-11-wireless-security",
                    if self.missing {
                        props(&[])
                    } else {
                        props(&[("psk", text(PSK))])
                    },
                )]));
                if let Some(cancel) = &self.cancel_on_secrets {
                    cancel.cancel();
                }
                match self.mutation.take() {
                    Some(Mutation::Owner) => self.owner = ":1.45".into(),
                    Some(Mutation::Uuid) => {
                        self.uuid = "87654321-1234-4234-8234-123456789abc".into()
                    }
                    Some(Mutation::Version) => self.version += 1,
                    Some(Mutation::Device) => self.udi = "replacement-device".into(),
                    Some(Mutation::Active) => self.active = "/active/2".into(),
                    Some(Mutation::AccessPoint) => self.ap_address = "66:77:88:99:AA:CC".into(),
                    Some(Mutation::Profile) => self.profile = "/settings/2".into(),
                    Some(Mutation::Ssid) => self.ssid = b"Another network".to_vec(),
                    None => {}
                }
            }
            _ => panic!("unsupported fake call {member}"),
        }
        Ok(reply)
    }
    fn prepare(&mut self, now: Instant) -> Candidate {
        let Outcome::Ready(candidate) = sharing_client::perform(
            &Action::Prepare {
                target: target(),
                cancel: Cancellation::default(),
            },
            |request| self.call(request),
            now,
            |_| Ok(()),
        )
        .unwrap() else {
            panic!("metadata only")
        };
        candidate
    }
    fn reveal(&mut self, candidate: Candidate, now: Instant) -> Result<Outcome, Failure> {
        sharing_client::perform(
            &Action::Reveal {
                candidate,
                cancel: Cancellation::default(),
            },
            |request| self.call(request),
            now,
            |_| Ok(()),
        )
    }
}

#[test]
fn only_a_deliberate_reveal_reads_the_available_persistent_psk() {
    let now = Instant::now();
    let mut service = Fake::default();
    let candidate = service.prepare(now);
    assert_eq!(service.secrets, 0);
    assert_eq!(candidate.ssid, "Synthetic network");
    let outcome = service.reveal(candidate, now).unwrap();
    assert_eq!(service.secrets, 1);
    assert!(!format!("{outcome:?}").contains(PSK));
    let Outcome::Revealed(details) = outcome else {
        panic!("revealed")
    };
    assert_eq!(details.security(), "WPA2-Personal");
    assert_eq!(
        details.secret.with_text(now, str::to_owned).as_deref(),
        Some(PSK)
    );
    let clone = details.secret.clone();
    details.secret.revoke();
    assert!(!clone.is_live(now));
}

#[test]
fn denied_missing_agent_owned_and_nonpersistent_secrets_stay_honest() {
    let now = Instant::now();
    for (denied, missing, expected) in [
        (true, false, Failure::Denied),
        (false, true, Failure::Missing),
    ] {
        let mut service = Fake::default();
        let candidate = service.prepare(now);
        service.denied = denied;
        service.missing = missing;
        assert_eq!(service.reveal(candidate, now), Err(expected));
        assert_eq!(service.secrets, 1);
    }
    for (flags, unsaved, version, expected) in [
        (1, false, 7, Failure::AgentOwned),
        (2, false, 7, Failure::NotPersistent),
        (0, true, 7, Failure::NotPersistent),
        (0, false, 0, Failure::VersionUnavailable),
    ] {
        let mut service = Fake {
            flags,
            unsaved,
            version,
            ..Default::default()
        };
        let action = Action::Prepare {
            target: target(),
            cancel: Cancellation::default(),
        };
        assert_eq!(
            sharing_client::perform(&action, |r| service.call(r), now, |_| Ok(())),
            Err(expected)
        );
        assert_eq!(service.secrets, 0);
    }
}

#[test]
fn unsupported_hidden_enterprise_and_nontext_networks_do_not_request_secrets() {
    let now = Instant::now();
    for (hidden, key_mgmt) in [
        (true, "wpa-psk"),
        (false, "wpa-eap"),
        (false, "sae"),
        (false, "none"),
    ] {
        let mut service = Fake {
            hidden,
            key_mgmt: key_mgmt.into(),
            ..Default::default()
        };
        assert_eq!(
            sharing_client::perform(
                &Action::Prepare {
                    target: target(),
                    cancel: Cancellation::default()
                },
                |r| service.call(r),
                now,
                |_| Ok(())
            ),
            Err(Failure::Unsupported)
        );
        assert_eq!(service.secrets, 0);
    }
    assert!(simple_ssid(&[]).is_none());
    assert!(simple_ssid(b"bad\nname").is_none());
    assert!(simple_ssid(&[0xff]).is_none());
    assert_eq!(simple_ssid("Cafe guest".as_bytes()), Some("Cafe guest"));
}

#[test]
fn replacement_identity_after_the_secret_read_cannot_be_disclosed() {
    let now = Instant::now();
    for mutation in [
        Mutation::Owner,
        Mutation::Uuid,
        Mutation::Version,
        Mutation::Device,
        Mutation::Active,
        Mutation::AccessPoint,
        Mutation::Profile,
        Mutation::Ssid,
    ] {
        let mut service = Fake::default();
        let candidate = service.prepare(now);
        service.mutation = Some(mutation);
        let mut held = None;
        let result = sharing_client::perform(
            &Action::Reveal {
                candidate,
                cancel: Cancellation::default(),
            },
            |r| service.call(r),
            now,
            |secret| {
                held = Some(secret);
                Ok(())
            },
        );
        assert_eq!(result, Err(Failure::Changed));
        assert_eq!(service.secrets, 1);
        assert!(!held.unwrap().is_live(now));
    }
}

#[test]
fn a_stale_selected_version_is_refused_before_getsecrets() {
    let now = Instant::now();
    let mut service = Fake::default();
    let candidate = service.prepare(now);
    service.version += 1;
    assert_eq!(service.reveal(candidate, now), Err(Failure::Changed));
    assert_eq!(service.secrets, 0);
}

#[test]
fn cancellation_and_late_results_revoke_shared_buffers() {
    let now = Instant::now();
    let mut service = Fake::default();
    let candidate = service.prepare(now);
    let cancel = Cancellation::default();
    service.cancel_on_secrets = Some(cancel.clone());
    assert_eq!(
        sharing_client::perform(
            &Action::Reveal {
                candidate: candidate.clone(),
                cancel
            },
            |r| service.call(r),
            now,
            |_| Ok(())
        ),
        Err(Failure::Cancelled)
    );
    let secret = Secret::new(PSK.into(), now).unwrap();
    let late = Outcome::Revealed(Details {
        candidate,
        secret: secret.clone(),
    });
    let mut conversation = Conversation::default();
    conversation.prepare(7, target());
    conversation.cancel();
    assert!(!conversation.finish(7, Ok(late)));
    assert!(!secret.is_live(now));
    assert_eq!(conversation.phase, Phase::Cancelled);
}

#[test]
fn secret_expiry_is_input_driven_and_does_not_extend_on_clone_or_read() {
    let now = Instant::now();
    let secret = Secret::new(PSK.into(), now).unwrap();
    let clone = secret.clone();
    assert!(clone.is_live(now + SECRET_LIFETIME - std::time::Duration::from_nanos(1)));
    assert!(!secret.is_live(now + SECRET_LIFETIME));
    assert!(
        !clone.is_live(now),
        "expiry revokes the allocation, even for an older observation"
    );
    assert!(!format!("{secret:?}").contains(PSK));
    assert!(Secret::new("short".into(), now).is_err());
    assert!(Secret::new("Z".repeat(64), now).is_err());
    assert!(Secret::new("A".repeat(64), now).is_ok());
}

#[test]
fn conversation_has_loading_ready_pending_success_expiry_and_refusal_states() {
    let now = Instant::now();
    let mut service = Fake::default();
    let mut conversation = Conversation::default();
    assert_eq!(conversation.phase, Phase::Empty);
    let action = conversation.prepare(1, target());
    assert_eq!(conversation.phase, Phase::Loading);
    let result = sharing_client::perform(&action, |r| service.call(r), now, |_| Ok(()));
    assert!(conversation.finish(1, result));
    assert_eq!(conversation.phase, Phase::Ready);
    assert_eq!(service.secrets, 0);
    let action = conversation.reveal(2).unwrap();
    assert_eq!(conversation.phase, Phase::Pending);
    assert!(conversation.reveal(3).is_none());
    let result = sharing_client::perform(&action, |r| service.call(r), now, |_| Ok(()));
    assert!(conversation.finish(2, result));
    assert_eq!(conversation.phase, Phase::Revealed);
    assert!(conversation.expire(now + SECRET_LIFETIME));
    assert_eq!(conversation.phase, Phase::Expired);
    conversation.reveal(3).unwrap();
    assert!(conversation.finish(3, Err(Failure::Denied)));
    assert_eq!(conversation.phase, Phase::Refused);
}

#[test]
fn selection_captures_the_connected_device_and_ap_instead_of_a_saved_row_guess() {
    use super::model::{Active, Device, Kind, Machine, Network, Security, State};
    let mut machine = Machine {
        manager_owner: ":1.44".into(),
        devices: vec![Device {
            path: "/device/1".into(),
            interface: "wlan-test".into(),
            hardware_address: "00:11:22:33:44:55".into(),
            kind: Kind::Wireless,
            state: State::Connected,
            active: Some(Active {
                path: "/active/1".into(),
                ..Default::default()
            }),
            networks: vec![Network {
                path: "/ap/1".into(),
                raw_name: b"Synthetic network".to_vec(),
                security: Security::Wpa2,
                active: true,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(Target::current(&machine, "/device/1").unwrap(), target());
    machine.devices[0].state = State::Disconnected;
    assert_eq!(
        Target::current(&machine, "/device/1"),
        Err(Failure::NotConnected)
    );
    machine.devices[0].state = State::Connected;
    machine.devices[0].networks[0].security = Security::Open;
    assert_eq!(
        Target::current(&machine, "/device/1"),
        Err(Failure::Unsupported)
    );
}
