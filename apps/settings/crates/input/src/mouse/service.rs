//! Compositor owns pointing devices; this app sends transactional requests over the desktop service
//! relay and replaces local state with the returned full device list so external changes are not
//! overwritten by stale reads.

use crate::localization::text as t;
#[cfg(not(test))]
use seeddesk_app_services::desktop_service;
use seeddesk_app_services::desktop_service::NoAnswer;
use serde::{Deserialize, Serialize};

// Full-map writers must retain enabled state and compositor wheel amount.
const SERVICE_VERSION: u32 = 3;
const SERVICE: &str = "pointer_devices";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Acceleration {
    /// Scales faster movements up more than slow ones (standard pointer acceleration).
    Adaptive,
    /// Every movement is scaled by the same factor, however fast it was made,
    /// so the same hand movement always covers the same distance on screen.
    Flat,
}

/// In responses None means unsupported; in requests None means inherit baseline
/// (wheel_scroll_factor is compositor-only).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// SeedDesk's multiplier for wheel motion only; not a hardware setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wheel_scroll_factor: Option<f64>,
    pub speed: Option<f64>,
    pub acceleration: Option<Acceleration>,
    pub left_handed: Option<bool>,
    pub natural_scroll: Option<bool>,
    pub tap: Option<bool>,
    pub disable_while_typing: Option<bool>,
}

impl Settings {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Mouse,
    Touchpad,
}

impl Kind {
    /// The word this window puts in front of a device's own name.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Mouse => t("Mouse"),
            Self::Touchpad => t("Touchpad"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Device {
    /// The desktop's own identity for this connection. It is what a change
    /// names, and it is not an event-node number.
    pub device: u64,
    pub name: String,
    pub kind: Kind,
    /// None means the running desktop predates motion observations; keep
    /// those entries visible rather than pretending they have never moved.
    pub motion_observed: Option<bool>,
    /// One line saying how preferences are made to follow this device — by its
    /// serial, by the socket it is plugged into, or not at all.
    pub association: String,
    pub current: Settings,
    /// What the desktop's own policy makes of it, which is what resetting
    /// returns to.
    pub defaults: Settings,
    /// Only the settings somebody explicitly chose for this device.
    pub configured: Settings,
    pub problem: Option<String>,
    /// Whether forgetting the device history would let this device be
    /// changed again. A desktop that cannot forget it never says so.
    #[serde(default)]
    pub forgettable: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Enabled,
    WheelScrollFactor,
    Speed,
    Acceleration,
    LeftHanded,
    NaturalScroll,
    Tap,
    DisableWhileTyping,
}

/// Snapshot of what this window knew when the user made a choice, sent with every change so retries
/// are refused if another window changed the same control since. A fresh device list never makes an
/// older choice newer.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Authority {
    /// This window's own identity: its own earlier choices never count
    /// against it.
    pub origin: u64,
    /// [`Inventory::choices`] when the person chose.
    pub since: u64,
    /// [`Inventory::epoch`] at the same moment.
    pub epoch: u64,
    /// What the choice sets. A reset sets everything; the desktop knows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chosen: Vec<Control>,
}

#[derive(Clone, Debug)]
pub enum Failure {
    /// The desktop answered with a failure. Native application may already
    /// have succeeded before a durable save failed; read back before retrying.
    Refused(String),
    /// The desktop received the request but did not answer within this window's bounded wait (e.g.
    /// under heavy load); its next answer reveals whether the change took effect.
    Unanswered(crate::localization::Failure),
    /// No answer arrived, or none this window can read.
    Unreachable(crate::localization::Failure),
    /// Another window chose the same control after this choice was made, so
    /// the desktop kept that later choice.
    Superseded,
}

impl Failure {
    #[cfg(test)]
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::Refused(reason) => reason.clone(),
            Self::Unanswered(reason) | Self::Unreachable(reason) => reason.render(),
            Self::Superseded => self.ui_failure().render(),
        }
    }

    pub fn ui_failure(&self) -> crate::localization::Failure {
        match self {
            Self::Unanswered(reason) | Self::Unreachable(reason) => reason.clone(),
            Self::Refused(reason) => crate::localization::Failure::External(reason.clone()),
            Self::Superseded => crate::localization::Failure::owned(
                "This setting was changed in another window after you chose it, so your choice was not applied. Choose again to change it.",
                &[],
            ),
        }
    }

    /// Refused often reflects a stale device list (hotplug/reload), and Unanswered hits our short
    /// UI timeout while a busy desktop is still working (its next answer resolves the outcome).
    /// Unreachable will not improve on retry, and retrying Superseded would overwrite a newer
    /// choice from another window.
    #[must_use]
    pub const fn worth_asking_again(&self) -> bool {
        matches!(self, Self::Refused(_) | Self::Unanswered(_))
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Inventory {
    /// Changes name the list they were decided against, so a device list that
    /// moved underneath a press is refused rather than applied to whatever is
    /// there now.
    pub serial: u64,
    pub devices: Vec<Device>,
    pub truncated: bool,
    pub notice: Option<String>,
    /// Applied choices still need an explicitly requested durable save.
    #[serde(default)]
    pub unsaved: bool,
    /// How many explicit choices the desktop had counted at this answer.
    /// A change carries the count from when the person chose it.
    #[serde(default)]
    pub choices: u64,
    /// The desktop's lifetime that count belongs to.
    #[serde(default)]
    pub epoch: u64,
    /// Whether the desktop remembers devices that reported the same
    /// identity, which is what forgetting the device history clears.
    #[serde(default)]
    pub history: bool,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request<'a> {
    Query {
        service: &'static str,
        version: u32,
    },
    Set {
        service: &'static str,
        version: u32,
        serial: u64,
        device: u64,
        settings: &'a Settings,
        #[serde(skip_serializing_if = "Option::is_none")]
        authority: Option<&'a Authority>,
    },
    Reset {
        service: &'static str,
        version: u32,
        serial: u64,
        device: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        authority: Option<&'a Authority>,
    },
    ForgetHistory {
        service: &'static str,
        version: u32,
    },
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
    Devices {
        version: u32,
        #[serde(flatten)]
        inventory: Inventory,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
    Superseded {
        version: u32,
    },
}

pub fn query() -> Result<Inventory, Failure> {
    settle(
        &Request::Query {
            service: SERVICE,
            version: SERVICE_VERSION,
        },
        relay,
    )
}

/// 15 * 4s relay timeout (~60s) bounds waiting on slow disk saves without hanging.
pub const STANDING_QUESTIONS: usize = 15;

/// Polls up to `STANDING_QUESTIONS` (15) times on `Unanswered` while the desktop holds the request
/// to apply or save to disk; bounded so a hung desktop cannot keep the window shut.
pub fn standing() -> Result<Inventory, Failure> {
    let mut answer = query();
    for _ in 1..STANDING_QUESTIONS {
        if !matches!(answer, Err(Failure::Unanswered(_))) {
            break;
        }
        answer = query();
    }
    answer
}

/// Sends the full `Settings` map saved under the device's identity (`None` defers to the desktop).
/// On refusal native settings keep their last confirmed values, though a save failure can leave the
/// change live-applied but unsaved.
pub fn set(
    serial: u64,
    device: u64,
    settings: &Settings,
    authority: &Authority,
) -> Result<Inventory, Failure> {
    settle(
        &Request::Set {
            service: SERVICE,
            version: SERVICE_VERSION,
            serial,
            device,
            settings,
            authority: Some(authority),
        },
        relay,
    )
}

pub fn reset(serial: u64, device: u64, authority: &Authority) -> Result<Inventory, Failure> {
    settle(
        &Request::Reset {
            service: SERVICE,
            version: SERVICE_VERSION,
            serial,
            device,
            authority: Some(authority),
        },
        relay,
    )
}

/// Clears historical duplicate-identity collisions so blocked devices can be changed again; devices
/// currently connected together are re-recorded immediately.
pub fn forget_history() -> Result<Inventory, Failure> {
    settle(
        &Request::ForgetHistory {
            service: SERVICE,
            version: SERVICE_VERSION,
        },
        relay,
    )
}

/// Under test, never opens the real desktop socket because tests run inside a live SeedDesk session
/// and would mutate the user's actual mouse; routes to the thread-local mock desktop or fails if
/// none is set.
#[cfg(not(test))]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    #[cfg(feature = "test-support")]
    if let Some(reply) = PRETEND.with(|p| p.borrow().as_ref().map(|desktop| desktop(body))) {
        return reply;
    }

    desktop_service::call_for_answer(body)
}

#[cfg(test)]
fn relay(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    PRETEND.with(|pretend| {
        pretend.borrow().as_ref().map_or_else(
            || {
                Err(NoAnswer::Unreachable(
                    "no desktop was stood up for this test".to_owned(),
                ))
            },
            |desktop| desktop(body),
        )
    })
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// The desktop a test is answering as, if any.
    #[allow(clippy::type_complexity)]
    static PRETEND: std::cell::RefCell<Option<Box<dyn Fn(&[u8]) -> Result<Vec<u8>, NoAnswer>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Answer every request of this thread the way `desktop` does.
#[cfg(any(test, feature = "test-support"))]
pub fn stand_a_desktop_up(desktop: impl Fn(&[u8]) -> Result<Vec<u8>, NoAnswer> + 'static) {
    PRETEND.with(|pretend| *pretend.borrow_mut() = Some(Box::new(desktop)));
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn still_working_answer() -> NoAnswer {
    NoAnswer::StillWorking(
        "the desktop did not answer the request: Resource temporarily unavailable (os error 11)"
            .to_owned(),
    )
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn unreachable_answer(reason: &str) -> NoAnswer {
    NoAnswer::Unreachable(reason.to_owned())
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn devices_answer(inventory: &Inventory) -> Vec<u8> {
    serde_json::to_vec(&Reply::Devices {
        version: SERVICE_VERSION,
        inventory: inventory.clone(),
    })
    .expect("a bounded device answer")
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn superseded_answer() -> Vec<u8> {
    serde_json::to_vec(&Reply::Superseded {
        version: SERVICE_VERSION,
    })
    .expect("a bounded refusal")
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn refusal_answer(reason: &str) -> Vec<u8> {
    serde_json::to_vec(&Reply::Unavailable {
        version: SERVICE_VERSION,
        reason: reason.to_owned(),
    })
    .expect("a bounded refusal")
}

fn settle(
    request: &Request<'_>,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, NoAnswer>,
) -> Result<Inventory, Failure> {
    let body = serde_json::to_vec(request).map_err(|error| {
        eprintln!("settings: cannot prepare a device request: {error}");
        Failure::Unreachable(crate::localization::Failure::owned(
            "Settings could not prepare the request. Close and reopen Settings, then try again.",
            &[],
        ))
    })?;
    let answer = call(&body).map_err(|error| {
        // Show the user one uniform message (the distinction only controls internal retries), while
        // logging `StillWorking` vs `Unreachable` separately so logs distinguish a starved machine
        // from an absent desktop.
        let words = "SeedDesk could not be reached to change the pointing devices. Close and reopen Settings, then try again.";
        match error {
            NoAnswer::StillWorking(reason) => {
                eprintln!("settings: the desktop has not answered yet: {reason}");
                Failure::Unanswered(crate::localization::Failure::owned(words, &[]))
            }
            NoAnswer::Unreachable(reason) => {
                eprintln!("settings: the desktop could not be reached: {reason}");
                Failure::Unreachable(crate::localization::Failure::owned(words, &[]))
            }
        }
    })?;
    let reply = serde_json::from_slice::<Reply>(&answer).map_err(|error| {
        eprintln!("settings: the desktop's answer was not one this understands: {error}");
        Failure::Unreachable(crate::localization::Failure::owned("This desktop answered about pointing devices in a way Settings does not understand. Restart SeedDesk, then try again.", &[]))
    })?;
    match reply {
        Reply::Devices {
            version: SERVICE_VERSION,
            inventory,
        } => Ok(inventory),
        Reply::Unavailable {
            version: SERVICE_VERSION,
            reason,
        } => Err(Failure::Refused(reason)),
        Reply::Superseded {
            version: SERVICE_VERSION,
        } => Err(Failure::Superseded),
        Reply::Devices { version, .. }
        | Reply::Unavailable { version, .. }
        | Reply::Superseded { version } => {
            eprintln!("settings: the desktop answered about devices at version {version}");
            Err(Failure::Unreachable(crate::localization::Failure::owned("This desktop and Settings do not agree about changing a pointing device. Restart SeedDesk, then try again.", &[])))
        }
    }
}

#[cfg(feature = "test-support")]
pub(crate) fn has_test_desktop() -> bool {
    PRETEND.with(|p| p.borrow().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn a_mouse() -> Device {
        let base = Settings {
            speed: Some(0.0),
            acceleration: Some(Acceleration::Flat),
            left_handed: Some(false),
            natural_scroll: Some(false),
            ..Settings::default()
        };
        Device {
            device: 7,
            name: "Fixture Mouse".to_owned(),
            kind: Kind::Mouse,
            motion_observed: Some(true),
            association: "Device serial: 1234. Preferences follow this device.".to_owned(),
            current: base.clone(),
            defaults: base,
            configured: Settings::default(),
            problem: None,
            forgettable: false,
        }
    }

    fn query_with(reply: Result<Vec<u8>, NoAnswer>) -> Result<Inventory, Failure> {
        settle(
            &Request::Query {
                service: SERVICE,
                version: SERVICE_VERSION,
            },
            |_| reply.clone(),
        )
    }

    #[track_caller]
    fn query_err(reply: Result<Vec<u8>, NoAnswer>) -> Failure {
        query_with(reply).unwrap_err()
    }

    /// Wire format must stay in sync with crates/seeddesk-desktop/src/desktop/mouse_policy.rs.
    #[test]
    fn every_request_is_exactly_the_bytes_the_desktop_decodes() {
        let authority = Authority {
            origin: 9,
            since: 5,
            epoch: 11,
            chosen: Vec::new(),
        };
        let encoded = |request: &Request<'_>| {
            String::from_utf8(serde_json::to_vec(request).unwrap()).unwrap()
        };
        assert_eq!(
            encoded(&Request::Query {
                service: SERVICE,
                version: SERVICE_VERSION,
            }),
            r#"{"operation":"query","service":"pointer_devices","version":3}"#
        );
        assert_eq!(
            encoded(&Request::Reset {
                service: SERVICE,
                version: SERVICE_VERSION,
                serial: 4,
                device: 7,
                authority: Some(&authority),
            }),
            concat!(
                r#"{"operation":"reset","service":"pointer_devices","version":3,"serial":4,"device":7,"#,
                r#""authority":{"origin":9,"since":5,"epoch":11}}"#
            )
        );
        assert_eq!(
            encoded(&Request::Set {
                service: SERVICE,
                version: SERVICE_VERSION,
                serial: 4,
                device: 7,
                settings: &Settings {
                    enabled: None,
                    wheel_scroll_factor: None,
                    speed: Some(-0.5),
                    acceleration: Some(Acceleration::Adaptive),
                    left_handed: Some(true),
                    natural_scroll: None,
                    tap: None,
                    disable_while_typing: None,
                },
                authority: Some(&Authority {
                    chosen: vec![Control::LeftHanded],
                    ..authority.clone()
                }),
            }),
            concat!(
                r#"{"operation":"set","service":"pointer_devices","version":3,"serial":4,"#,
                r#""device":7,"settings":{"speed":-0.5,"acceleration":"adaptive","#,
                r#""left_handed":true,"natural_scroll":null,"tap":null,"#,
                r#""disable_while_typing":null},"#,
                r#""authority":{"origin":9,"since":5,"epoch":11,"chosen":["left_handed"]}}"#
            )
        );
        assert_eq!(
            encoded(&Request::ForgetHistory {
                service: SERVICE,
                version: SERVICE_VERSION,
            }),
            r#"{"operation":"forget_history","service":"pointer_devices","version":3}"#
        );
    }

    #[test]
    fn the_desktops_own_answer_is_read_as_the_desktop_writes_it() {
        let answer = concat!(
            r#"{"result":"devices","version":3,"serial":3,"truncated":false,"unsaved":true,"notice":null,"#,
            r#""devices":[{"device":7,"name":"Fixture Mouse","kind":"mouse","motion_observed":true,"#,
            r#""association":"Device serial: 1234. Preferences follow this device.","#,
            r#""current":{"speed":0.0,"acceleration":"flat","left_handed":false,"#,
            r#""natural_scroll":false,"tap":null,"disable_while_typing":null},"#,
            r#""defaults":{"speed":0.0,"acceleration":"flat","left_handed":false,"#,
            r#""natural_scroll":false,"tap":null,"disable_while_typing":null},"#,
            r#""configured":{"speed":null,"acceleration":null,"left_handed":null,"#,
            r#""natural_scroll":null,"tap":null,"disable_while_typing":null},"#,
            r#""problem":null}]}"#
        );
        let inventory =
            query_with(Ok(answer.as_bytes().to_vec())).expect("the desktop's own answer");
        assert_eq!(inventory.serial, 3);
        assert!(inventory.unsaved);
        let old_answer = answer.replace("\"unsaved\":true,", "");
        let old = query_with(Ok(old_answer.into_bytes())).unwrap();
        assert!(!old.unsaved, "older replies remain readable");
        assert!(!old.history, "an older desktop offers no history to forget");
        assert_eq!(inventory.devices, vec![a_mouse()]);
        let forgettable = answer
            .replace(
                "\"problem\":null}",
                "\"problem\":\"Refused\",\"forgettable\":true}",
            )
            .replace("\"notice\":null,", "\"notice\":null,\"history\":true,");
        let forgettable = query_with(Ok(forgettable.into_bytes())).unwrap();
        assert!(forgettable.history);
        assert!(forgettable.devices[0].forgettable);
    }

    #[test]
    fn a_change_names_the_device_and_the_list_it_was_decided_against() {
        let seen = RefCell::new(None);
        let settings = Settings {
            natural_scroll: Some(true),
            ..Settings::default()
        };
        let inventory = settle(
            &Request::Set {
                service: SERVICE,
                version: SERVICE_VERSION,
                serial: 9,
                device: 7,
                settings: &settings,
                authority: None,
            },
            |body| {
                *seen.borrow_mut() =
                    Some(serde_json::from_slice::<serde_json::Value>(body).unwrap());
                Ok(devices_answer(&Inventory {
                    serial: 10,
                    devices: vec![a_mouse()],
                    truncated: false,
                    notice: None,
                    unsaved: false,
                    choices: 0,
                    epoch: 0,
                    history: false,
                }))
            },
        )
        .expect("an answered request");
        let request = seen.into_inner().expect("one request");
        assert_eq!(request["operation"], "set");
        assert_eq!(request["serial"], 9);
        assert_eq!(request["device"], 7);
        assert_eq!(request["settings"]["natural_scroll"], true);
        assert!(request["settings"]["speed"].is_null());
        assert_eq!(
            inventory.serial, 10,
            "and the answer carries the list the next change must name"
        );
    }

    #[test]
    fn wheel_amount_travels_as_an_independent_exact_override() {
        let settings = Settings {
            wheel_scroll_factor: Some(0.25),
            ..Settings::default()
        };
        let bytes = serde_json::to_vec(&Request::Set {
            service: SERVICE,
            version: SERVICE_VERSION,
            serial: 9,
            device: 7,
            settings: &settings,
            authority: None,
        })
        .unwrap();
        let request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(request["version"], 3);
        assert_eq!(request["settings"]["wheel_scroll_factor"], 0.25);
        assert!(request["settings"]["speed"].is_null());
        assert!(!Settings::is_empty(&settings));
        let inherited = serde_json::to_value(Settings::default()).unwrap();
        assert!(inherited.get("wheel_scroll_factor").is_none());
    }

    #[test]
    fn asking_what_is_plugged_in_asks_for_nothing_else() {
        let seen = RefCell::new(None);
        settle(
            &Request::Query {
                service: SERVICE,
                version: SERVICE_VERSION,
            },
            |body| {
                *seen.borrow_mut() =
                    Some(serde_json::from_slice::<serde_json::Value>(body).unwrap());
                Ok(devices_answer(&Inventory::default()))
            },
        )
        .expect("an answered request");
        let request = seen.into_inner().expect("one request");
        assert_eq!(request.as_object().expect("an object").len(), 3);
    }

    #[test]
    fn a_desktop_refusal_is_said_in_the_desktops_own_words() {
        let reason = "The selected device disconnected. Refresh the device list.";
        let error = query_err(Ok(refusal_answer(reason)));
        assert!(matches!(&error, Failure::Refused(found) if found == reason));
        assert!(
            error.worth_asking_again(),
            "a completed refusal can be reconciled against fresh readback"
        );
    }

    #[test]
    fn a_desktop_that_speaks_another_version_is_said_to_be_one() {
        let error = query_err(Ok(serde_json::to_vec(&Reply::Unavailable {
            version: SERVICE_VERSION + 1,
            reason: "whatever".to_owned(),
        })
        .unwrap()));
        assert!(error.reason().contains("Restart SeedDesk"), "{error:?}");
        assert!(
            !error.worth_asking_again(),
            "a desktop this cannot read will not be read by asking twice"
        );
    }

    #[test]
    fn a_desktop_that_cannot_be_reached_is_said_to_be_unreachable() {
        let error = query_err(Err(unreachable_answer("no such socket")));
        assert!(error.reason().contains("could not be reached"), "{error:?}");
        assert!(
            !error.reason().contains("socket"),
            "the person is told what happened, not what a socket is: {error:?}"
        );
        assert!(!error.worth_asking_again());
    }

    #[test]
    fn an_answer_this_cannot_read_is_not_read_as_a_device_list() {
        let error = query_err(Ok(b"{\"result\":\"something else\"}".to_vec()));
        assert!(error.reason().contains("does not understand"), "{error:?}");
        assert!(!error.worth_asking_again());
    }
}
