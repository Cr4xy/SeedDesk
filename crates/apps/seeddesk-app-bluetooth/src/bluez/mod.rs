//! Pure D-Bus message builders and reply parsers with no connection, adapter, or `bluetoothd`
//! dependency so tests run standalone.
//! `link` carries status and ordinary actions, `pair_worker` owns the interactive connection, and
//! `pairing` dispatches deferred callbacks.

pub mod agent;
pub mod link;
pub mod ordinary;
pub mod pair_worker;
pub mod pairing;

use seeddesk_app_services::dbus::{Message, Value};

use crate::model::{Adapter, Device, Kind, Snapshot};

pub const SERVICE: &str = "org.bluez";
pub const ROOT: &str = "/org/bluez";
pub const ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
pub const DEVICE_INTERFACE: &str = "org.bluez.Device1";
pub const BATTERY_INTERFACE: &str = "org.bluez.Battery1";
pub const AGENT_MANAGER_INTERFACE: &str = "org.bluez.AgentManager1";
pub const AGENT_INTERFACE: &str = "org.bluez.Agent1";
const OBJECT_MANAGER_INTERFACE: &str = "org.freedesktop.DBus.ObjectManager";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

/// Fetches all BlueZ objects in one call rather than subscribing to signals so snapshots never mix
/// state across refreshes.
#[must_use]
pub fn managed_objects() -> Message {
    Message::call(
        SERVICE,
        "/",
        OBJECT_MANAGER_INTERFACE,
        "GetManagedObjects",
        Vec::new(),
    )
}

fn set_property(path: &str, interface: &str, name: &str, value: Value) -> Message {
    Message::call(
        SERVICE,
        path,
        PROPERTIES_INTERFACE,
        "Set",
        vec![
            Value::Str(interface.to_owned()),
            Value::Str(name.to_owned()),
            Value::Variant(Box::new(value)),
        ],
    )
}

fn plain_call(path: &str, interface: &str, member: &str) -> Message {
    Message::call(SERVICE, path, interface, member, Vec::new())
}

/// A radio action carrying its own bus paths, address, and labels so UI and log output never depend
/// on a moving snapshot and logs distinguish same-named devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Refresh,
    Power {
        adapter: String,
        label: String,
        on: bool,
    },
    Search {
        adapter: String,
        label: String,
        on: bool,
    },
    /// Connect a device that is already paired.
    Connect {
        device: String,
        address: String,
        label: String,
    },
    Disconnect {
        device: String,
        address: String,
        label: String,
    },
    /// BlueZ cancels an in-flight Connect via Disconnect (returning br-connection-canceled).
    CancelConnect {
        device: String,
        address: String,
        label: String,
    },
    /// Pair with a device and let it connect on its own afterwards, which is
    /// the whole of what remembering one is.
    Remember {
        device: String,
        address: String,
        label: String,
    },
    /// Remember a device that is not paired yet and then connect it, which is
    /// what pressing the main button beside an unpaired device means.
    Pair {
        device: String,
        address: String,
        label: String,
    },
    Forget {
        adapter: String,
        device: String,
        address: String,
        label: String,
    },
    Trust {
        device: String,
        address: String,
        label: String,
        on: bool,
    },
}

impl Ask {
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Refresh => "Bluetooth",
            Self::Power { label, .. }
            | Self::Search { label, .. }
            | Self::Connect { label, .. }
            | Self::Disconnect { label, .. }
            | Self::CancelConnect { label, .. }
            | Self::Remember { label, .. }
            | Self::Pair { label, .. }
            | Self::Forget { label, .. }
            | Self::Trust { label, .. } => label,
        }
    }

    #[must_use]
    pub fn device(&self) -> Option<&str> {
        match self {
            Self::Connect { device, .. }
            | Self::Disconnect { device, .. }
            | Self::CancelConnect { device, .. }
            | Self::Remember { device, .. }
            | Self::Pair { device, .. }
            | Self::Forget { device, .. }
            | Self::Trust { device, .. } => Some(device),
            Self::Refresh | Self::Power { .. } | Self::Search { .. } => None,
        }
    }

    #[must_use]
    pub fn adapter(&self) -> Option<&str> {
        match self {
            Self::Power { adapter, .. } | Self::Search { adapter, .. } => Some(adapter),
            _ => None,
        }
    }

    #[must_use]
    pub fn address(&self) -> Option<&str> {
        match self {
            Self::Connect { address, .. }
            | Self::Disconnect { address, .. }
            | Self::CancelConnect { address, .. }
            | Self::Remember { address, .. }
            | Self::Pair { address, .. }
            | Self::Forget { address, .. }
            | Self::Trust { address, .. } => Some(address),
            Self::Refresh | Self::Power { .. } | Self::Search { .. } => None,
        }
    }

    /// What the log calls the object this ask is about: its name, and the
    /// address and bus object that tell apart two devices of the same name.
    #[must_use]
    pub fn described(&self) -> String {
        match (self.device(), self.address(), self.adapter()) {
            (Some(device), Some(address), _) => {
                format!("{} ({address}, {device})", self.label())
            }
            (_, _, Some(adapter)) => format!("{} ({adapter})", self.label()),
            _ => self.label().to_owned(),
        }
    }

    /// The calls this ask is, in the order they have to be made. A later one
    /// is only made when every earlier one was accepted.
    #[must_use]
    pub fn messages(&self) -> Vec<Message> {
        match self {
            Self::Refresh => Vec::new(),
            Self::Power { adapter, on, .. } => vec![set_property(
                adapter,
                ADAPTER_INTERFACE,
                "Powered",
                Value::Bool(*on),
            )],
            Self::Search { adapter, on, .. } => vec![plain_call(
                adapter,
                ADAPTER_INTERFACE,
                if *on {
                    "StartDiscovery"
                } else {
                    "StopDiscovery"
                },
            )],
            Self::Connect { device, .. } => {
                vec![plain_call(device, DEVICE_INTERFACE, "Connect")]
            }
            Self::Disconnect { device, .. } | Self::CancelConnect { device, .. } => {
                vec![plain_call(device, DEVICE_INTERFACE, "Disconnect")]
            }
            // Pairing is a deferred conversation on its own connection, carried
            // by pair_worker rather than this synchronous status link.
            Self::Remember { .. } | Self::Pair { .. } => Vec::new(),
            Self::Forget {
                adapter, device, ..
            } => vec![Message::call(
                SERVICE,
                adapter,
                ADAPTER_INTERFACE,
                "RemoveDevice",
                vec![Value::ObjectPath(device.clone())],
            )],
            Self::Trust { device, on, .. } => vec![set_property(
                device,
                DEVICE_INTERFACE,
                "Trusted",
                Value::Bool(*on),
            )],
        }
    }

    #[must_use]
    pub const fn is_pairing(&self) -> bool {
        matches!(self, Self::Remember { .. } | Self::Pair { .. })
    }

    /// Whether this ask runs on a temporary connection of its own. A Connect
    /// can wait the better part of a minute for a device that does not
    /// answer, and the status connection keeps reading the radio meanwhile.
    #[must_use]
    pub const fn runs_alone(&self) -> bool {
        matches!(
            self,
            Self::Connect { .. } | Self::Disconnect { .. } | Self::CancelConnect { .. }
        )
    }

    #[must_use]
    pub fn doing(&self) -> crate::service_locale::DeferredText {
        let label = self.label();
        match self {
            Self::Refresh => crate::service_locale::deferred("Reading the radio…", &[]),
            Self::Power { on: true, .. } => {
                crate::service_locale::deferred("Switching Bluetooth on…", &[])
            }
            Self::Power { on: false, .. } => {
                crate::service_locale::deferred("Switching Bluetooth off…", &[])
            }
            Self::Search { on: true, .. } => {
                crate::service_locale::deferred("Searching for devices…", &[])
            }
            Self::Search { on: false, .. } => {
                crate::service_locale::deferred("Stopping the search…", &[])
            }
            Self::Connect { .. } => {
                crate::service_locale::deferred("Connecting to {label}…", &[("label", label)])
            }
            Self::Disconnect { .. } => {
                crate::service_locale::deferred("Disconnecting {label}…", &[("label", label)])
            }
            Self::CancelConnect { .. } => crate::service_locale::deferred(
                "Stopping the connection to {label}…",
                &[("label", label)],
            ),
            Self::Remember { .. } | Self::Pair { .. } => crate::service_locale::deferred(
                "Pairing with {label}. Keep it in pairing mode…",
                &[("label", label)],
            ),
            Self::Forget { .. } => {
                crate::service_locale::deferred("Forgetting {label}…", &[("label", label)])
            }
            Self::Trust { on: true, .. } => crate::service_locale::deferred(
                "Letting {label} connect on its own…",
                &[("label", label)],
            ),
            Self::Trust { on: false, .. } => crate::service_locale::deferred(
                "Asking {label} to wait to be connected…",
                &[("label", label)],
            ),
        }
    }

    /// What is still happening once it has gone on for a while. Only a
    /// connection waits long enough on the device to need saying so.
    #[must_use]
    pub fn still_doing(&self) -> crate::service_locale::DeferredText {
        match self {
            Self::Connect { label, .. } => crate::service_locale::deferred(
                "Still trying to connect to {label}…",
                &[("label", label)],
            ),
            _ => self.doing(),
        }
    }

    #[must_use]
    pub fn done(&self) -> crate::service_locale::DeferredText {
        let label = self.label();
        match self {
            Self::Refresh => Default::default(),
            Self::Power { on: true, .. } => {
                crate::service_locale::deferred("Bluetooth is on.", &[]).to_owned()
            }
            Self::Power { on: false, .. } => {
                crate::service_locale::deferred("Bluetooth is off.", &[]).to_owned()
            }
            Self::Search { on: true, .. } => {
                crate::service_locale::deferred("Searching for devices.", &[]).to_owned()
            }
            Self::Search { on: false, .. } => {
                crate::service_locale::deferred("The search has stopped.", &[]).to_owned()
            }
            Self::Connect { .. } => {
                crate::service_locale::deferred("{label} is connected.", &[("label", label)])
            }
            Self::Disconnect { .. } => {
                crate::service_locale::deferred("{label} is disconnected.", &[("label", label)])
            }
            Self::CancelConnect { .. } => crate::service_locale::deferred(
                "Stopped connecting to {label}.",
                &[("label", label)],
            ),
            Self::Remember { .. } => {
                crate::service_locale::deferred("{label} is remembered.", &[("label", label)])
            }
            Self::Pair { .. } => {
                crate::service_locale::deferred("{label} is paired.", &[("label", label)])
            }
            Self::Forget { .. } => {
                crate::service_locale::deferred("{label} has been forgotten.", &[("label", label)])
            }
            Self::Trust { on: true, .. } => crate::service_locale::deferred(
                "{label} may now connect on its own.",
                &[("label", label)],
            ),
            Self::Trust { on: false, .. } => crate::service_locale::deferred(
                "{label} will wait to be connected.",
                &[("label", label)],
            ),
        }
    }

    /// Whether a refusal by this name and text means the thing was already
    /// true, which is not a failure at all.
    #[must_use]
    pub fn already_so(&self, error: &str, text: &str) -> bool {
        matches!(
            (self, error),
            (Self::Connect { .. }, "org.bluez.Error.AlreadyConnected")
                | (
                    Self::Disconnect { .. } | Self::CancelConnect { .. },
                    "org.bluez.Error.NotConnected"
                )
                | (
                    Self::Remember { .. } | Self::Pair { .. },
                    "org.bluez.Error.AlreadyExists"
                )
        ) || (matches!(self, Self::Connect { .. })
            && matches!(
                text,
                "br-connection-already-connected" | "le-connection-already-connected"
            ))
    }

    /// Formats BlueZ refusals (`br-connection-canceled`, etc.) into user-facing text while
    /// preserving the exact error name for logs, with a plain fallback for unknown errors.
    #[must_use]
    pub fn refusal(&self, error: &str, text: &str) -> crate::service_locale::DeferredText {
        let label = self.label();
        if let Some(reason) = shared_refusal(error) {
            return reason.to_owned();
        }
        if matches!(
            self,
            Self::Connect { .. } | Self::Remember { .. } | Self::Pair { .. }
        ) {
            if let Some(trouble) = Trouble::of(error, text) {
                return trouble.sentence(label);
            }
        }
        match (self, error) {
            (_, "org.bluez.Error.AuthenticationCanceled") => {
                crate::service_locale::deferred("{label} cancelled the pairing.", &[("label", label)])
            }
            (_, "org.bluez.Error.AuthenticationRejected") => {
                crate::service_locale::deferred("{label} refused to pair with this machine.", &[("label", label)])
            }
            (_, "org.bluez.Error.AuthenticationTimeout") => {
                crate::service_locale::deferred("{label} stopped answering. Put it back into pairing mode and try again.", &[("label", label)])
            }
            (_, "org.bluez.Error.AuthenticationFailed") => {
                crate::service_locale::deferred("Pairing with {label} did not work. Forget it on the device as well, then try again.", &[("label", label)])
            }
            (_, "org.bluez.Error.InProgress") => {
                crate::service_locale::deferred("That is already happening. Give it a moment.", &[]).to_owned()
            }
            (Self::Remember { .. } | Self::Pair { .. }, _) => crate::service_locale::deferred("{label} could not be paired with.", &[("label", label)]),
            (Self::Connect { .. }, _) => crate::service_locale::deferred("{label} could not be connected to.", &[("label", label)]),
            (Self::Disconnect { .. }, _) => crate::service_locale::deferred("{label} could not be disconnected.", &[("label", label)]),
            (Self::CancelConnect { .. }, _) => crate::service_locale::deferred("Connecting to {label} could not be stopped.", &[("label", label)]),
            (Self::Forget { .. }, _) => crate::service_locale::deferred("{label} could not be forgotten.", &[("label", label)]),
            (Self::Trust { .. }, _) => crate::service_locale::deferred("What {label} may do could not be changed.", &[("label", label)]),
            (Self::Power { on: true, .. }, _) => crate::service_locale::deferred("Bluetooth could not be switched on.", &[]).to_owned(),
            (Self::Power { on: false, .. }, _) => crate::service_locale::deferred("Bluetooth could not be switched off.", &[]).to_owned(),
            (Self::Search { on: false, .. }, _) => crate::service_locale::deferred("The search could not be stopped. Try again.", &[]).to_owned(),
            (Self::Search { on: true, .. }, _) => crate::service_locale::deferred("The search could not be started.", &[]).to_owned(),
            (Self::Refresh, _) => crate::service_locale::deferred("The radio could not be read.", &[]).to_owned(),
        }
    }
}

/// Connection failure reasons mapped from BlueZ `Device1.Connect` (`org.bluez.Error.Failed` with
/// `br-connection-*` / `le-connection-*` text, or `ConnectionAttemptFailed`); pairing fails
/// identically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    NoAnswer,
    /// The device answered, and the link still could not be set up. A stuck
    /// adapter fails every attempt like this until it is reset, which is what
    /// switching Bluetooth off and on does.
    NotSetUp,
    /// The adapter is busy setting up another connection.
    Busy,
    NothingUsable,
    /// The attempt was called off, by this machine.
    Canceled,
    Refused,
    /// The device ended the connection while it was being set up.
    Ended,
    /// The device has forgotten this machine's key.
    KeyMissing,
    RadioOff,
    NoServices,
}

impl Trouble {
    #[must_use]
    pub fn of(error: &str, text: &str) -> Option<Self> {
        let reason = text
            .strip_prefix("br-connection-")
            .or_else(|| text.strip_prefix("le-connection-"));
        let Some(reason) = reason else {
            return (error == "org.bluez.Error.ConnectionAttemptFailed").then_some(Self::NoAnswer);
        };
        Some(match reason {
            "page-timeout" | "timeout" => Self::NoAnswer,
            "unknown"
            | "create-socket"
            | "aborted-by-local"
            | "abort-by-local"
            | "lmp-protocol-error"
            | "link-layer-protocol-error"
            | "bad-socket"
            | "memory-allocation" => Self::NotSetUp,
            "busy" | "concurrent-connection-limit" => Self::Busy,
            "profile-unavailable" => Self::NothingUsable,
            "canceled" => Self::Canceled,
            "refused" => Self::Refused,
            "aborted-by-remote" | "abort-by-remote" => Self::Ended,
            "key-missing" => Self::KeyMissing,
            "adapter-not-powered" => Self::RadioOff,
            "sdp-search" | "gatt-browsing" => Self::NoServices,
            _ => return None,
        })
    }

    #[must_use]
    pub fn sentence(self, label: &str) -> crate::service_locale::DeferredText {
        let label = [("label", label)];
        match self {
            Self::NoAnswer => crate::service_locale::deferred(
                "{label} did not answer. Make sure it is switched on and nearby, then try again.",
                &label,
            ),
            Self::NotSetUp => crate::service_locale::deferred(
                "{label} answered, but the connection could not be set up. Switch Bluetooth off and on, then try again.",
                &label,
            ),
            Self::Busy => crate::service_locale::deferred(
                "Bluetooth is busy with another connection. Wait a moment, then try again.",
                &[],
            ),
            Self::NothingUsable => crate::service_locale::deferred(
                "{label} offers nothing this machine knows how to use.",
                &label,
            ),
            Self::Canceled => crate::service_locale::deferred(
                "The connection to {label} was cancelled.",
                &label,
            ),
            Self::Refused => {
                crate::service_locale::deferred("{label} refused the connection.", &label)
            }
            Self::Ended => crate::service_locale::deferred(
                "{label} ended the connection before it was set up. Try again.",
                &label,
            ),
            Self::KeyMissing => crate::service_locale::deferred(
                "{label} no longer recognises this machine. Forget it here, then pair it again.",
                &label,
            ),
            Self::RadioOff => crate::service_locale::deferred(
                "Bluetooth is off. Switch it on, then try again.",
                &[],
            ),
            Self::NoServices => crate::service_locale::deferred(
                "{label} answered, but did not say what it offers. Try again.",
                &label,
            ),
        }
    }
}

fn shared_refusal(error: &str) -> Option<crate::service_locale::DeferredText> {
    Some(match error {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner" => {
            crate::service_locale::deferred("This machine is not running a Bluetooth service.", &[])
        }
        "org.freedesktop.DBus.Error.AccessDenied" => crate::service_locale::deferred(
            "This machine does not allow this session to change Bluetooth.",
            &[],
        ),
        "org.bluez.Error.NotReady" => {
            crate::service_locale::deferred("The Bluetooth adapter is not ready yet.", &[])
        }
        "org.bluez.Error.NotSupported" => {
            crate::service_locale::deferred("This Bluetooth adapter cannot do that.", &[])
        }
        "org.bluez.Error.Blocked" => crate::service_locale::deferred(
            "Bluetooth is blocked on this machine. A hardware switch or rfkill has it off.",
            &[],
        ),
        "org.bluez.Error.DoesNotExist" | "org.freedesktop.DBus.Error.UnknownObject" => {
            crate::service_locale::deferred("That device is no longer there. Search again.", &[])
        }
        _ => return None,
    })
}

/// Builds a `Snapshot` from a `GetManagedObjects` reply, omitting unrecognized objects, devices
/// without an address, and devices whose adapter is absent from the reply.
#[must_use]
pub fn snapshot(body: &[Value]) -> Snapshot {
    let mut snapshot = Snapshot::default();
    let Some(objects) = body.first().and_then(Value::as_items) else {
        return snapshot;
    };
    for object in objects {
        let Value::DictEntry(path, interfaces) = object else {
            continue;
        };
        let Some(path) = path.as_str() else {
            continue;
        };
        if let Some(properties) = interfaces.entry(ADAPTER_INTERFACE) {
            snapshot.adapters.push(adapter(path, properties));
        }
        if let Some(properties) = interfaces.entry(DEVICE_INTERFACE) {
            let battery = interfaces
                .entry(BATTERY_INTERFACE)
                .and_then(|battery| battery.entry("Percentage"))
                .and_then(Value::as_u64)
                .and_then(|percentage| u8::try_from(percentage).ok())
                .map(|percentage| percentage.min(100));
            snapshot.devices.push(device(path, properties, battery));
        }
    }
    snapshot
        .adapters
        .sort_by(|left, right| left.path.cmp(&right.path));
    snapshot
}

fn adapter(path: &str, properties: &Value) -> Adapter {
    Adapter {
        path: path.to_owned(),
        name: text(properties, "Alias")
            .or_else(|| text(properties, "Name"))
            .unwrap_or_else(|| "Bluetooth".to_owned()),
        address: text(properties, "Address").unwrap_or_default(),
        powered: flag(properties, "Powered"),
        discovering: flag(properties, "Discovering"),
    }
}

fn device(path: &str, properties: &Value, battery: Option<u8>) -> Device {
    let address = text(properties, "Address").unwrap_or_default();
    // BlueZ synthesizes Alias from the hyphenated address when unnamed; ignore it as a device name.
    let descriptive = |name: &String| !name.is_empty() && !is_address(name, &address);
    let named = text(properties, "Alias")
        .filter(descriptive)
        .or_else(|| text(properties, "Name").filter(descriptive));
    Device {
        path: path.to_owned(),
        adapter: text(properties, "Adapter").unwrap_or_default(),
        name: named.clone().unwrap_or_else(|| {
            if address.is_empty() {
                "Unnamed device".to_owned()
            } else {
                address.clone()
            }
        }),
        named: named.is_some(),
        address,
        kind: text(properties, "Icon").map_or(Kind::Unknown, |icon| Kind::from_icon(&icon)),
        paired: flag(properties, "Paired"),
        trusted: flag(properties, "Trusted"),
        connected: flag(properties, "Connected"),
        signal: signal(properties),
        battery,
    }
}

fn is_address(name: &str, address: &str) -> bool {
    let plain = |text: &str| {
        text.chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    !address.is_empty() && plain(name) == plain(address)
}

fn text(properties: &Value, name: &str) -> Option<String> {
    properties
        .entry(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn flag(properties: &Value, name: &str) -> bool {
    matches!(properties.entry(name).map(peel), Some(Value::Bool(true)))
}

fn signal(properties: &Value) -> Option<i16> {
    match properties.entry("RSSI").map(peel)? {
        Value::I16(value) => Some(*value),
        Value::I32(value) => i16::try_from(*value).ok(),
        _ => None,
    }
}

fn peel(value: &Value) -> &Value {
    let mut value = value;
    while let Value::Variant(inner) = value {
        value = inner;
    }
    value
}

#[cfg(test)]
pub mod tests {
    use crate::test_support::{managed, object, ordinary_reply, properties, variant};
    use seeddesk_app_services::dbus::{Message, Value};

    use super::{snapshot, Ask, ADAPTER_INTERFACE, DEVICE_INTERFACE};
    use crate::model::Kind;

    #[test]
    fn a_reply_becomes_the_adapters_and_devices_it_describes() {
        let snapshot = snapshot(&ordinary_reply());
        assert_eq!(snapshot.adapters.len(), 1);
        let adapter = &snapshot.adapters[0];
        assert_eq!(adapter.path, "/org/bluez/hci0");
        assert_eq!(adapter.name, "seed-desktop");
        assert!(adapter.powered);
        assert!(adapter.discovering);

        assert_eq!(snapshot.devices.len(), 3);
        let headset = snapshot
            .device("/org/bluez/hci0/dev_11_22_33_44_55_66")
            .expect("the headset");
        assert_eq!(headset.name, "Studio Headset");
        assert_eq!(headset.kind, Kind::Headphones);
        assert!(headset.connected && headset.paired && headset.trusted);
        assert_eq!(headset.battery, Some(72));
        assert_eq!(headset.adapter, "/org/bluez/hci0");

        let mouse = snapshot
            .device("/org/bluez/hci0/dev_77_88_99_AA_BB_CC")
            .expect("the mouse");
        assert_eq!(mouse.signal, Some(-58));
        assert!(!mouse.connected);
        assert_eq!(mouse.battery, None);
    }

    /// BlueZ answers an alias for everything, including for a device that has
    /// never said a word about itself. A row that repeated the address as a
    /// name would look like a name.
    #[test]
    fn an_alias_that_is_only_the_address_again_is_not_a_name() {
        let snapshot = snapshot(&ordinary_reply());
        let unnamed = snapshot
            .device("/org/bluez/hci0/dev_DD_EE_FF_00_11_22")
            .expect("the unnamed device");
        assert!(!unnamed.named);
        assert_eq!(unnamed.name, "DD:EE:FF:00:11:22");
    }

    #[test]
    fn a_persons_alias_is_the_devices_display_and_search_name() {
        let device = super::device(
            "/org/bluez/hci0/dev_A",
            &properties(vec![
                ("Address", Value::Str("11:22:33:44:55:66".into())),
                ("Name", Value::Str("Headset".into())),
                ("Alias", Value::Str("Desk headset".into())),
            ]),
            None,
        );
        assert_eq!(device.name, "Desk headset");
        assert!(device.named);
    }

    #[test]
    fn an_address_or_empty_alias_falls_back_to_a_descriptive_name() {
        for alias in ["11-22-33-44-55-66", ""] {
            let device = super::device(
                "/org/bluez/hci0/dev_A",
                &properties(vec![
                    ("Address", Value::Str("11:22:33:44:55:66".into())),
                    ("Name", Value::Str("Headset".into())),
                    ("Alias", Value::Str(alias.into())),
                ]),
                None,
            );
            assert_eq!(device.name, "Headset");
            assert!(device.named);
        }
    }

    #[test]
    fn a_reply_that_says_nothing_is_an_empty_snapshot_rather_than_a_panic() {
        assert_eq!(snapshot(&[]), crate::model::Snapshot::default());
        assert_eq!(
            snapshot(&managed(Vec::new())),
            crate::model::Snapshot::default()
        );
        assert_eq!(
            snapshot(&[Value::Str("not a dictionary".to_owned())]),
            crate::model::Snapshot::default()
        );
    }

    #[test]
    fn an_object_that_is_neither_an_adapter_nor_a_device_is_left_out() {
        let reply = managed(vec![object(
            "/org/bluez/hci0/dev_11_22_33_44_55_66/service0001",
            vec![(
                "org.bluez.GattService1",
                properties(vec![("UUID", Value::Str("0000180f".to_owned()))]),
            )],
        )]);
        assert_eq!(snapshot(&reply), crate::model::Snapshot::default());
    }

    #[test]
    fn remembering_uses_the_interactive_worker_instead_of_synchronous_calls() {
        let ask = Ask::Remember {
            device: "/device".into(),
            address: "11:22:33:44:55:66".to_owned(),
            label: "Headset".into(),
        };
        assert!(ask.is_pairing());
        assert!(ask.messages().is_empty());
    }

    #[test]
    fn forgetting_a_device_is_asked_of_the_adapter_and_names_the_device() {
        let ask = Ask::Forget {
            adapter: "/org/bluez/hci0".to_owned(),
            device: "/org/bluez/hci0/dev_A".to_owned(),
            address: "11:22:33:44:55:66".to_owned(),
            label: "Desk Mouse".to_owned(),
        };
        let messages = ask.messages();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].path.as_deref(), Some("/org/bluez/hci0"));
        assert_eq!(messages[0].addressed(), (ADAPTER_INTERFACE, "RemoveDevice"));
        assert_eq!(
            messages[0].body,
            vec![Value::ObjectPath("/org/bluez/hci0/dev_A".to_owned())]
        );
        assert!(!ask.is_pairing());
    }

    #[test]
    fn switching_the_radio_writes_the_adapters_own_property() {
        let messages = Ask::Power {
            adapter: "/org/bluez/hci0".to_owned(),
            label: "seed-desktop".to_owned(),
            on: false,
        }
        .messages();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].body,
            vec![
                Value::Str(ADAPTER_INTERFACE.to_owned()),
                Value::Str("Powered".to_owned()),
                variant(Value::Bool(false)),
            ]
        );
    }

    #[test]
    fn searching_starts_and_stops_the_adapters_own_discovery() {
        let start = Ask::Search {
            adapter: "/org/bluez/hci0".to_owned(),
            label: "seed-desktop".to_owned(),
            on: true,
        };
        let stop = Ask::Search {
            adapter: "/org/bluez/hci0".to_owned(),
            label: "seed-desktop".to_owned(),
            on: false,
        };
        assert_eq!(
            start.messages()[0].addressed(),
            (ADAPTER_INTERFACE, "StartDiscovery")
        );
        assert_eq!(
            stop.messages()[0].addressed(),
            (ADAPTER_INTERFACE, "StopDiscovery")
        );
    }

    #[test]
    fn refreshing_asks_for_nothing_in_particular() {
        assert!(Ask::Refresh.messages().is_empty());
        assert_eq!(Ask::Refresh.device(), None);
        assert_eq!(super::managed_objects().addressed().1, "GetManagedObjects");
    }

    /// Nothing a person is shown may be a name a program chose. BlueZ's own
    /// refusals are exactly that.
    #[test]
    fn a_refusal_is_a_sentence_rather_than_an_error_name() {
        let connect = Ask::Connect {
            device: "/org/bluez/hci0/dev_A".to_owned(),
            address: "11:22:33:44:55:66".to_owned(),
            label: "Studio Headset".to_owned(),
        };
        for (error, text) in [
            (
                "org.bluez.Error.Failed",
                "br-connection-profile-unavailable",
            ),
            ("org.bluez.Error.ConnectionAttemptFailed", "Page timeout"),
            ("org.bluez.Error.NotReady", ""),
            ("org.freedesktop.DBus.Error.ServiceUnknown", ""),
            ("org.bluez.Error.SomethingNobodyHasSeen", "wat"),
        ] {
            let said = connect.refusal(error, text);
            assert!(!said.contains('.') || said.ends_with('.'), "{said}");
            assert!(!said.contains("org."), "{said} names a program's error");
            assert!(!said.contains('-'), "{said} names a program's error");
            assert!(said.ends_with('.'), "{said} is not a sentence");
        }
        assert!(connect
            .refusal(
                "org.bluez.Error.Failed",
                "br-connection-profile-unavailable"
            )
            .contains("Studio Headset"));
    }

    #[test]
    fn every_ask_has_a_sentence_for_running_finishing_and_being_refused() {
        for ask in [
            Ask::Refresh,
            Ask::Power {
                adapter: "/a".to_owned(),
                label: "seed-desktop".to_owned(),
                on: true,
            },
            Ask::Search {
                adapter: "/a".to_owned(),
                label: "seed-desktop".to_owned(),
                on: false,
            },
            Ask::Connect {
                device: "/d".to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
            },
            Ask::Disconnect {
                device: "/d".to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
            },
            Ask::Remember {
                device: "/d".to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
            },
            Ask::Pair {
                device: "/d".to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
            },
            Ask::CancelConnect {
                device: "/d".to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
            },
            Ask::Forget {
                adapter: "/a".to_owned(),
                device: "/d".to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
            },
            Ask::Trust {
                device: "/d".to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
                on: true,
            },
        ] {
            assert!(
                !ask.doing().is_empty(),
                "{ask:?} says nothing while it runs"
            );
            assert!(
                !ask.refusal("org.bluez.Error.Failed", "").is_empty(),
                "{ask:?} says nothing when refused"
            );
            if ask != Ask::Refresh {
                assert!(!ask.done().is_empty(), "{ask:?} says nothing when it works");
            }
        }
    }

    #[test]
    fn what_was_already_so_is_not_a_refusal() {
        let connect = Ask::Connect {
            device: "/d".to_owned(),
            address: "11:22:33:44:55:66".to_owned(),
            label: "Studio Headset".to_owned(),
        };
        assert!(connect.already_so("org.bluez.Error.AlreadyConnected", ""));
        assert!(connect.already_so("org.bluez.Error.Failed", "br-connection-already-connected"));
        assert!(!connect.already_so("org.bluez.Error.Failed", "br-connection-unknown"));
        let remember = Ask::Remember {
            device: "/d".to_owned(),
            address: "11:22:33:44:55:66".to_owned(),
            label: "Studio Headset".to_owned(),
        };
        assert!(remember.already_so("org.bluez.Error.AlreadyExists", ""));
        assert!(!remember.already_so("org.bluez.Error.AuthenticationFailed", ""));
    }

    #[test]
    fn every_request_this_app_makes_encodes_and_reads_back_the_same() {
        let asks = [
            Ask::Remember {
                device: "/org/bluez/hci0/dev_A".to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
            },
            Ask::Forget {
                adapter: "/org/bluez/hci0".to_owned(),
                device: "/org/bluez/hci0/dev_A".to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
            },
        ];
        let messages = asks
            .iter()
            .flat_map(Ask::messages)
            .chain([super::managed_objects()])
            .collect::<Vec<Message>>();
        for message in messages {
            let bytes = message.encode(7);
            let read = Message::decode(&bytes).expect("a message this app wrote");
            assert_eq!(read.body, message.body);
            assert_eq!(read.addressed(), message.addressed());
            assert_eq!(read.path, message.path);
            assert_eq!(read.serial, 7);
        }
    }

    fn headset() -> Ask {
        Ask::Connect {
            device: "/org/bluez/hci0/dev_11_22_33_44_55_66".to_owned(),
            address: "11:22:33:44:55:66".to_owned(),
            label: "Studio Headset".to_owned(),
        }
    }

    /// Every documented BlueZ error (including `br-connection-unknown` from a stuck adapter) must
    /// state what happened and what to try.
    #[test]
    fn each_connection_reason_bluez_documents_says_what_to_try() {
        let connect = headset();
        let said = |error: &str, text: &str| connect.refusal(error, text).as_str().to_owned();
        let reset = "Studio Headset answered, but the connection could not be set up. Switch Bluetooth off and on, then try again.";
        for text in [
            "br-connection-unknown",
            "br-connection-create-socket",
            "br-connection-aborted-by-local",
            "le-connection-abort-by-local",
            "le-connection-unknown",
        ] {
            assert_eq!(said("org.bluez.Error.Failed", text), reset, "{text}");
        }
        let away =
            "Studio Headset did not answer. Make sure it is switched on and nearby, then try again.";
        assert_eq!(
            said("org.bluez.Error.Failed", "br-connection-page-timeout"),
            away
        );
        assert_eq!(
            said("org.bluez.Error.ConnectionAttemptFailed", "Page Timeout"),
            away
        );
        assert_eq!(
            said("org.bluez.Error.Failed", "br-connection-busy"),
            "Bluetooth is busy with another connection. Wait a moment, then try again."
        );
        assert_eq!(
            said(
                "org.bluez.Error.Failed",
                "br-connection-profile-unavailable"
            ),
            "Studio Headset offers nothing this machine knows how to use."
        );
        assert_eq!(
            said("org.bluez.Error.Failed", "le-connection-canceled"),
            "The connection to Studio Headset was cancelled."
        );
        assert_eq!(
            said("org.bluez.Error.Failed", "br-connection-key-missing"),
            "Studio Headset no longer recognises this machine. Forget it here, then pair it again."
        );
        assert_eq!(
            said("org.bluez.Error.Failed", "something BlueZ never documented"),
            "Studio Headset could not be connected to."
        );
        assert!(connect.already_so("org.bluez.Error.Failed", "le-connection-already-connected"));
    }

    #[test]
    fn pairing_meets_the_same_connection_reasons_as_connecting() {
        let pair = Ask::Pair {
            device: "/org/bluez/hci0/dev_11_22_33_44_55_66".to_owned(),
            address: "11:22:33:44:55:66".to_owned(),
            label: "Studio Headset".to_owned(),
        };
        assert_eq!(
            pair.refusal("org.bluez.Error.Failed", "br-connection-unknown"),
            headset().refusal("org.bluez.Error.Failed", "br-connection-unknown")
        );
        assert_eq!(
            super::Trouble::of("org.bluez.Error.Failed", "Input/output error"),
            None
        );
    }

    #[test]
    fn the_log_tells_two_devices_of_one_name_apart() {
        assert_eq!(
            headset().described(),
            "Studio Headset (11:22:33:44:55:66, /org/bluez/hci0/dev_11_22_33_44_55_66)"
        );
        let power = Ask::Power {
            adapter: "/org/bluez/hci0".to_owned(),
            label: "seed-desktop".to_owned(),
            on: true,
        };
        assert_eq!(power.described(), "seed-desktop (/org/bluez/hci0)");
    }

    /// Connecting, disconnecting and calling off a connection wait on the
    /// device, so they leave the status connection free.
    #[test]
    fn only_what_waits_on_a_device_runs_on_its_own_connection() {
        let cancel = Ask::CancelConnect {
            device: "/org/bluez/hci0/dev_A".to_owned(),
            address: "11:22:33:44:55:66".to_owned(),
            label: "Studio Headset".to_owned(),
        };
        assert!(cancel.runs_alone() && headset().runs_alone());
        assert_eq!(
            cancel.messages()[0].addressed(),
            (DEVICE_INTERFACE, "Disconnect")
        );
        assert!(!Ask::Refresh.runs_alone());
        assert_eq!(
            headset().still_doing(),
            "Still trying to connect to Studio Headset\u{2026}"
        );
    }
}
