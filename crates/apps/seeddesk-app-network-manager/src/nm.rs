//! Pure D-Bus decoding with no socket I/O so tests can drive all functions offline.
//! Reads the whole tree in one GetManagedObjects call at /org/freedesktop instead of ~100
//! per-object round trips.

use std::collections::BTreeMap;

use seeddesk_app_services::dbus::{Message, Value};

#[path = "hotspot.rs"]
pub mod hotspot;
#[path = "vpn.rs"]
pub mod vpn;

use crate::dbus_util;
use crate::model::{
    Active, Address, Addressing, Counters, Device, Kind, Machine, Network, Reach, Saved, Security,
    State,
};

pub const SERVICE: &str = "org.freedesktop.NetworkManager";
pub const MANAGER_PATH: &str = "/org/freedesktop/NetworkManager";
pub const MANAGER_INTERFACE: &str = "org.freedesktop.NetworkManager";
pub const CONNECTION_INTERFACE: &str = "org.freedesktop.NetworkManager.Settings.Connection";

pub const OBJECT_MANAGER_PATH: &str = "/org/freedesktop";
pub const OBJECT_MANAGER_INTERFACE: &str = "org.freedesktop.DBus.ObjectManager";
pub const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

pub const DEVICE_INTERFACE: &str = "org.freedesktop.NetworkManager.Device";
pub const WIRED_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wired";
pub const WIRELESS_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
pub const ACCESS_POINT_INTERFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
pub const IP4_INTERFACE: &str = "org.freedesktop.NetworkManager.IP4Config";
pub const IP6_INTERFACE: &str = "org.freedesktop.NetworkManager.IP6Config";
pub const ACTIVE_INTERFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";

/// The empty object path, which is what NetworkManager says instead of a null
/// object.
pub const NO_OBJECT: &str = "/";

pub type Interfaces = BTreeMap<String, Value>;

/// BTreeMap keeps iteration order deterministic so unchanged snapshots produce equal models.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Objects(BTreeMap<String, Interfaces>);

impl Objects {
    #[must_use]
    pub fn from_reply(reply: &Message) -> Self {
        let mut objects = BTreeMap::new();
        let Some(items) = reply.body.first().and_then(Value::as_items) else {
            return Self(objects);
        };
        for item in items {
            let Value::DictEntry(path, interfaces) = item else {
                continue;
            };
            let Some(path) = path.as_str() else {
                continue;
            };
            let mut named = BTreeMap::new();
            for entry in interfaces.as_items().unwrap_or_default() {
                if let Value::DictEntry(name, properties) = entry {
                    if let Some(name) = name.as_str() {
                        named.insert(name.to_owned(), properties.as_ref().clone());
                    }
                }
            }
            objects.insert(path.to_owned(), named);
        }
        Self(objects)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn from_entries(entries: impl IntoIterator<Item = (String, Vec<(String, Value)>)>) -> Self {
        Self(
            entries
                .into_iter()
                .map(|(path, interfaces)| (path, interfaces.into_iter().collect()))
                .collect(),
        )
    }

    #[must_use]
    pub fn properties(&self, path: &str, interface: &str) -> Option<&Value> {
        self.0.get(path)?.get(interface)
    }

    #[must_use]
    pub fn has(&self, path: &str, interface: &str) -> bool {
        self.properties(path, interface).is_some()
    }

    pub fn all_with<'a>(
        &'a self,
        interface: &'a str,
    ) -> impl Iterator<Item = (&'a str, &'a Value)> {
        self.0.iter().filter_map(move |(path, interfaces)| {
            interfaces
                .get(interface)
                .map(|properties| (path.as_str(), properties))
        })
    }
}

#[must_use]
pub fn text(properties: &Value, key: &str) -> String {
    properties
        .entry(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

#[must_use]
pub fn number(properties: &Value, key: &str) -> u64 {
    properties.entry(key).and_then(Value::as_u64).unwrap_or(0)
}

#[must_use]
pub fn flag(properties: &Value, key: &str) -> Option<bool> {
    properties.entry(key).and_then(Value::as_bool)
}

/// The object paths one `ao` property names, with the empty object left out:
/// NetworkManager writes `/` where another interface would write nothing.
#[must_use]
pub fn paths(properties: &Value, key: &str) -> Vec<String> {
    properties
        .entry(key)
        .and_then(Value::as_items)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .filter(|path| *path != NO_OBJECT)
        .map(str::to_owned)
        .collect()
}

#[must_use]
pub fn object(properties: &Value, key: &str) -> Option<String> {
    properties
        .entry(key)
        .and_then(Value::as_str)
        .filter(|path| *path != NO_OBJECT && !path.is_empty())
        .map(str::to_owned)
}

#[must_use]
pub fn bytes(properties: &Value, key: &str) -> Vec<u8> {
    properties
        .entry(key)
        .and_then(Value::as_bytes)
        .unwrap_or_default()
}

#[must_use]
pub fn strings(properties: &Value, key: &str) -> Vec<String> {
    properties
        .entry(key)
        .and_then(Value::as_items)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// SSIDs are raw air bytes rather than guaranteed UTF-8; invalid UTF-8 bytes are formatted instead
/// of dropped so the network remains selectable.
#[must_use]
pub fn ssid_name(raw: &[u8]) -> String {
    if raw.is_empty() {
        return "Hidden network".to_owned();
    }
    match std::str::from_utf8(raw) {
        Ok(name) if !name.trim().is_empty() => name.to_owned(),
        _ => raw
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(":"),
    }
}

#[must_use]
pub fn kind_of(device_type: u64, interface: &str) -> Kind {
    if interface == "lo" {
        return Kind::Loopback;
    }
    match device_type {
        1 => Kind::Ethernet,
        2 => Kind::Wireless,
        8 => Kind::Modem,
        10 | 14 => Kind::Bond,
        11 => Kind::Vlan,
        13 => Kind::Bridge,
        16 | 21 | 22 | 29 => Kind::Tunnel,
        32 => Kind::Loopback,
        _ => Kind::Other,
    }
}

#[must_use]
pub fn state_of(state: u64) -> State {
    match state {
        10 => State::Unmanaged,
        20 => State::Unavailable,
        30 => State::Disconnected,
        40 | 50 | 70 | 80 | 90 => State::Connecting,
        60 => State::NeedsAuthentication,
        100 => State::Connected,
        110 => State::Disconnecting,
        120 => State::Failed,
        _ => State::Unknown,
    }
}

/// Intentionally returns None for non-actionable NM reason codes rather than showing raw numbers
/// beside an already-clear device state.
#[must_use]
pub fn reason_of(reason: u64) -> Option<&'static str> {
    Some(match reason {
        3 => "This device is not managed here",
        5 => "No address could be obtained",
        6 => "Its address lease ran out",
        7 => "Credentials are required or were not accepted",
        8 | 10 => "The wireless connection dropped",
        9 => "The wireless settings were refused",
        11 => "The network stopped answering",
        16 | 17 => "The network handed out no address",
        35 => "This device's firmware is missing",
        37 => "The machine went to sleep",
        38 => "Its stored connection was removed",
        39 => "Somebody disconnected it",
        40 => "The cable is unplugged",
        50 => "Something it depends on failed",
        53 => "That network is not on the air",
        59 => "The SIM's PIN was wrong",
        64 => "Another machine holds that address",
        _ => return None,
    })
}

#[must_use]
pub fn reach_of(connectivity: u64) -> Reach {
    match connectivity {
        1 => Reach::None,
        2 => Reach::Portal,
        3 => Reach::Limited,
        4 => Reach::Full,
        _ => Reach::Unknown,
    }
}

/// Reports the strongest security advertised across privacy, WPA, and RSN flags, matching what
/// joining the network will actually use.
#[must_use]
pub fn security_of(flags: u64, wpa: u64, rsn: u64) -> Security {
    const PRIVACY: u64 = 0x1;
    const KEY_MGMT_802_1X: u64 = 0x200;
    const KEY_MGMT_SAE: u64 = 0x400;
    const KEY_MGMT_OWE: u64 = 0x800;
    const KEY_MGMT_EAP_SUITE_B: u64 = 0x2000;
    const ENTERPRISE: u64 = KEY_MGMT_802_1X | KEY_MGMT_EAP_SUITE_B;

    if rsn & KEY_MGMT_SAE != 0 {
        return Security::Wpa3;
    }
    if (rsn | wpa) & ENTERPRISE != 0 {
        return Security::Enterprise;
    }
    if rsn & KEY_MGMT_OWE != 0 {
        return Security::Owe;
    }
    if rsn != 0 {
        return Security::Wpa2;
    }
    if wpa != 0 {
        return Security::Wpa;
    }
    if flags & PRIVACY != 0 {
        return Security::Wep;
    }
    Security::Open
}

#[must_use]
fn addressing(objects: &Objects, path: Option<&String>, interface: &str) -> Addressing {
    let Some(properties) = path.and_then(|path| objects.properties(path, interface)) else {
        return Addressing::default();
    };
    let addresses = properties
        .entry("AddressData")
        .and_then(Value::as_items)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| {
            let address = entry.entry("address")?.as_str()?.to_owned();
            let prefix = entry.entry("prefix").and_then(Value::as_u64).unwrap_or(0);
            Some(Address {
                address,
                prefix: u32::try_from(prefix).unwrap_or(0),
            })
        })
        .collect();
    let nameservers = properties
        .entry("NameserverData")
        .and_then(Value::as_items)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| Some(entry.entry("address")?.as_str()?.to_owned()))
        .collect();
    Addressing {
        addresses,
        gateway: text(properties, "Gateway"),
        nameservers,
        domains: strings(properties, "Domains"),
    }
}

#[must_use]
pub fn saved_of(path: &str, settings: &Value) -> Saved {
    Saved {
        key_management: dbus_util::section_text(settings, "802-11-wireless-security", "key-mgmt"),
        path: path.to_owned(),
        uuid: dbus_util::section_text(settings, "connection", "uuid"),
        id: dbus_util::section_text(settings, "connection", "id"),
        kind: dbus_util::section_text(settings, "connection", "type"),
        ssid: dbus_util::section_bytes(settings, "802-11-wireless", "ssid"),
        interface: dbus_util::section_text(settings, "connection", "interface-name"),
        autoconnect: dbus_util::section_flag(settings, "connection", "autoconnect").unwrap_or(true),
        mode: crate::model::WirelessMode::of(&dbus_util::section_text(
            settings,
            "802-11-wireless",
            "mode",
        )),
    }
}

#[must_use]
fn active_of(path: &str, properties: &Value) -> Active {
    Active {
        path: path.to_owned(),
        id: text(properties, "Id"),
        kind: text(properties, "Type"),
        default4: flag(properties, "Default").unwrap_or(false),
        default6: flag(properties, "Default6").unwrap_or(false),
    }
}

#[must_use]
fn network_of(
    path: &str,
    properties: &Value,
    joined: Option<&str>,
    saved: &BTreeMap<String, Saved>,
) -> Network {
    let raw_name = bytes(properties, "Ssid");
    let (wpa, rsn) = (
        number(properties, "WpaFlags"),
        number(properties, "RsnFlags"),
    );
    let security = security_of(number(properties, "Flags"), wpa, rsn);
    Network {
        path: path.to_owned(),
        name: ssid_name(&raw_name),
        strength: u8::try_from(number(properties, "Strength").min(100)).unwrap_or(0),
        frequency: u32::try_from(number(properties, "Frequency")).unwrap_or(0),
        security,
        enterprise_suite_b_only: (wpa | rsn) & 0x200 == 0 && rsn & 0x2000 != 0,
        active: joined == Some(path),
        saved: saved
            .values()
            .find(|stored| {
                // A saved hotspot with this name is this machine's own access
                // point, never a way to join the one on the air.
                stored.is_infrastructure()
                    && !stored.ssid.is_empty()
                    && stored.ssid == raw_name
                    && match security {
                        Security::Enterprise => match stored.key_management.as_str() {
                            "wpa-eap" => (wpa | rsn) & 0x200 != 0,
                            "wpa-eap-suite-b-192" => rsn & 0x2000 != 0,
                            _ => false,
                        },
                        Security::Open => stored.key_management.is_empty(),
                        Security::Owe => stored.key_management == "owe",
                        Security::Wep => stored.key_management == "none",
                        Security::Wpa3 => {
                            stored.key_management == "sae"
                                || (stored.key_management == "wpa-psk" && (wpa | rsn) & 0x100 != 0)
                        }
                        Security::Wpa | Security::Wpa2 => stored.key_management == "wpa-psk",
                    }
            })
            .cloned(),
        raw_name,
    }
}

/// Places the active network first regardless of strength, then sorts remaining networks
/// strongest-first.
/// Dual-band beacons for the same network collapse into one row using the joined beacon, or else
/// the strongest.
#[must_use]
fn networks_of(
    objects: &Objects,
    wireless: &Value,
    saved: &BTreeMap<String, Saved>,
) -> Vec<Network> {
    let joined = object(wireless, "ActiveAccessPoint");
    let mut networks: Vec<Network> = Vec::new();
    for path in paths(wireless, "AccessPoints") {
        let Some(properties) = objects.properties(&path, ACCESS_POINT_INTERFACE) else {
            continue;
        };
        let network = network_of(&path, properties, joined.as_deref(), saved);
        let seen = networks.iter_mut().find(|seen| {
            !seen.raw_name.is_empty()
                && seen.raw_name == network.raw_name
                && seen.security == network.security
        });
        match seen {
            None => networks.push(network),
            Some(seen) if network.active || (!seen.active && network.strength > seen.strength) => {
                *seen = network;
            }
            Some(_) => {}
        }
    }
    networks.sort_by(|left, right| {
        right
            .active
            .cmp(&left.active)
            .then(right.strength.cmp(&left.strength))
            .then(left.name.cmp(&right.name))
    });
    networks
}

#[must_use]
fn device_of(
    objects: &Objects,
    path: &str,
    properties: &Value,
    saved: &BTreeMap<String, Saved>,
) -> Device {
    let interface = text(properties, "Interface");
    let kind = kind_of(number(properties, "DeviceType"), &interface);
    let state = state_of(number(properties, "State"));
    let wired = objects.properties(path, WIRED_INTERFACE);
    let wireless = objects.properties(path, WIRELESS_INTERFACE);
    let hardware_address = match text(properties, "HwAddress") {
        empty if empty.is_empty() => wired
            .or(wireless)
            .map(|typed| text(typed, "HwAddress"))
            .unwrap_or_default(),
        stated => stated,
    };
    let speed = match kind {
        Kind::Wireless => wireless.map(|typed| number(typed, "Bitrate")).unwrap_or(0),
        _ => wired.map(|typed| number(typed, "Speed")).unwrap_or(0),
    };
    Device {
        path: path.to_owned(),
        interface,
        kind,
        state,
        reason: reason_of(
            properties
                .entry("StateReason")
                .and_then(Value::as_items)
                .and_then(|v| v.get(1))
                .and_then(Value::as_u64)
                .unwrap_or_else(|| number(properties, "StateReason")),
        ),
        managed: flag(properties, "Managed").unwrap_or(true),
        driver: text(properties, "Driver"),
        hardware_address,
        mtu: u32::try_from(number(properties, "Mtu")).unwrap_or(0),
        speed: u32::try_from(speed).unwrap_or(0),
        carrier: wired.and_then(|typed| flag(typed, "Carrier")),
        ipv4: addressing(
            objects,
            object(properties, "Ip4Config").as_ref(),
            IP4_INTERFACE,
        ),
        ipv6: addressing(
            objects,
            object(properties, "Ip6Config").as_ref(),
            IP6_INTERFACE,
        ),
        active: object(properties, "ActiveConnection").and_then(|active| {
            objects
                .properties(&active, ACTIVE_INTERFACE)
                .map(|properties| active_of(&active, properties))
        }),
        networks: wireless
            .map(|typed| {
                let eligible = saved
                    .iter()
                    .filter(|(_, stored)| {
                        stored.interface.is_empty()
                            || stored.interface == text(properties, "Interface")
                    })
                    .map(|(path, stored)| (path.clone(), stored.clone()))
                    .collect();
                networks_of(objects, typed, &eligible)
            })
            .unwrap_or_default(),
        available: paths(properties, "AvailableConnections")
            .into_iter()
            .filter_map(|path| saved.get(&path).cloned())
            .collect(),
        // What each interface has actually carried is read from the kernel
        // beside this description rather than from the bus; see
        // [`crate::traffic`].
        counters: Counters::default(),
    }
}

/// Orders devices with the default-traffic carrier first, then by kind, placing loopback and
/// external tunnels last.
#[must_use]
pub fn machine_of(objects: &Objects, saved: &BTreeMap<String, Saved>) -> Machine {
    let manager = objects
        .properties(MANAGER_PATH, MANAGER_INTERFACE)
        .cloned()
        .unwrap_or_else(Value::empty_options);
    let mut devices: Vec<Device> = objects
        .all_with(DEVICE_INTERFACE)
        .map(|(path, properties)| device_of(objects, path, properties, saved))
        .collect();
    devices.sort_by(|left, right| {
        right
            .is_default_route()
            .cmp(&left.is_default_route())
            .then(
                left.kind
                    .is_controllable()
                    .cmp(&right.kind.is_controllable())
                    .reverse(),
            )
            .then(left.kind.cmp(&right.kind))
            .then(left.interface.cmp(&right.interface))
    });
    let has_wireless = devices.iter().any(|device| device.kind == Kind::Wireless);
    Machine {
        manager_owner: String::new(),
        manager_version: text(&manager, "Version"),
        networking: flag(&manager, "NetworkingEnabled").unwrap_or(true),
        wireless: flag(&manager, "WirelessEnabled").unwrap_or(false),
        wireless_hardware: flag(&manager, "WirelessHardwareEnabled").unwrap_or(true),
        has_wireless,
        reach: reach_of(number(&manager, "Connectivity")),
        captive: super::captive::Status::from_properties(&manager),
        radios: super::radio_client::from_nm_objects(objects, ""),
        devices,
        activations: objects
            .all_with(ACTIVE_INTERFACE)
            .map(|(path, _)| path.to_owned())
            .collect(),
    }
}

#[must_use]
pub fn wireless_connection(name: &str, ssid: &[u8], security: Security, secret: &str) -> Value {
    assert!(
        security != Security::Enterprise,
        "enterprise profiles require validated 802.1X settings"
    );
    let mut sections = vec![
        (
            "connection",
            dbus_util::props([
                ("id", Value::Str(name.to_owned())),
                ("type", Value::Str("802-11-wireless".to_owned())),
            ]),
        ),
        (
            "802-11-wireless",
            dbus_util::props([("ssid", Value::bytes(ssid))]),
        ),
    ];
    let security = match security {
        Security::Owe => Some(dbus_util::props([("key-mgmt", Value::Str("owe".into()))])),
        Security::Wpa3 => Some(dbus_util::props([
            ("key-mgmt", Value::Str("sae".into())),
            ("psk", Value::Str(secret.to_owned())),
        ])),
        Security::Wpa | Security::Wpa2 => Some(dbus_util::props([
            ("key-mgmt", Value::Str("wpa-psk".into())),
            ("psk", Value::Str(secret.to_owned())),
        ])),
        Security::Wep => Some(dbus_util::props([
            ("key-mgmt", Value::Str("none".into())),
            ("wep-key0", Value::Str(secret.to_owned())),
            ("wep-key-type", Value::U32(1)),
        ])),
        Security::Open | Security::Enterprise => None,
    };
    if let Some(section) = security {
        sections.push(("802-11-wireless-security", section));
    }
    dbus_util::sections(sections)
}

/// Updates a stored personal profile's security section with a new passphrase only if its key-mgmt
/// matches security, preserving all other fields.
#[must_use]
pub fn with_secret(settings: &Value, security: Security, secret: &str) -> Option<Value> {
    if !security.wants_passphrase() {
        return None;
    }
    let recipe = wireless_connection("", b"", security, secret);
    let wanted = recipe.entry("802-11-wireless-security")?;
    let mut section = settings.entry("802-11-wireless-security")?.clone();
    if text(&section, "key-mgmt") != text(wanted, "key-mgmt") {
        return None;
    }
    for key in ["psk", "wep-key0", "wep-key-type"] {
        if let Some(value) = wanted.entry(key) {
            crate::enterprise::replace(&mut section, key, value.clone(), false);
        }
    }
    Some(section)
}

#[cfg(test)]
mod tests {
    #[test]
    fn enhanced_open_keeps_its_security_recipe_and_matches_only_saved_owe_profiles() {
        assert_eq!(security_of(1, 0, 0x800), Security::Owe);
        assert_eq!(
            security_of(1, 0, 0x1000),
            Security::Wpa2,
            "transition-only flags keep their existing classification"
        );
        assert!(!Security::Owe.wants_passphrase());
        let connection = wireless_connection("Cafe", b"Cafe", Security::Owe, "");
        let security = connection
            .entry("802-11-wireless-security")
            .expect("OWE security");
        assert_eq!(
            security.entry("key-mgmt").and_then(Value::as_str),
            Some("owe")
        );
        assert!(security.entry("psk").is_none());
        let properties = dbus_util::props([
            ("Ssid", Value::bytes(b"Cafe")),
            ("RsnFlags", Value::U32(0x800)),
        ]);
        let mut saved = BTreeMap::new();
        for key_management in ["", "wpa-psk", "owe"] {
            saved.insert(
                "/saved".to_owned(),
                crate::model::Saved {
                    path: "/saved".to_owned(),
                    kind: "802-11-wireless".to_owned(),
                    ssid: b"Cafe".to_vec(),
                    key_management: key_management.to_owned(),
                    ..Default::default()
                },
            );
            let network = super::network_of("/ap", &properties, None, &saved);
            assert_eq!(network.saved.is_some(), key_management == "owe");
        }
    }

    use super::{
        bytes, flag, kind_of, machine_of, number, object, paths, reach_of, reason_of, security_of,
        ssid_name, state_of, text, wireless_connection, Objects,
    };
    use crate::dbus_util;
    use crate::fixture;
    use crate::model::{Kind, Reach, Security, State};
    use seeddesk_app_services::dbus::Value;
    use std::collections::BTreeMap;

    #[test]
    fn a_corrected_passphrase_keeps_the_rest_of_the_stored_security_section() {
        let mut stored = wireless_connection("Home", b"Home", Security::Wpa2, "old");
        dbus_util::update_section(&mut stored, "802-11-wireless-security", |section| {
            crate::enterprise::replace(section, "proto", Value::Str("rsn".into()), true);
        });
        let corrected = super::with_secret(&stored, Security::Wpa2, "new").unwrap();
        assert_eq!(text(&corrected, "psk"), "new");
        assert_eq!(text(&corrected, "proto"), "rsn");
        assert_eq!(text(&corrected, "key-mgmt"), "wpa-psk");
        assert!(
            super::with_secret(&stored, Security::Wpa3, "new").is_none(),
            "a profile of another key management is not this network's"
        );
        assert!(super::with_secret(&stored, Security::Open, "").is_none());
    }

    #[test]
    fn a_saved_hotspot_is_never_the_saved_connection_of_a_wifi_row() {
        let properties = dbus_util::props([
            ("Ssid", Value::bytes(b"Home")),
            ("RsnFlags", Value::U32(0x100)),
        ]);
        let hotspot = super::saved_of(
            "/hotspot",
            &dbus_util::sections([
                (
                    "connection",
                    dbus_util::props([
                        ("type", Value::Str("802-11-wireless".into())),
                        ("uuid", Value::Str("hotspot-uuid".into())),
                    ]),
                ),
                (
                    "802-11-wireless",
                    dbus_util::props([
                        ("ssid", Value::bytes(b"Home")),
                        ("mode", Value::Str("ap".into())),
                    ]),
                ),
                (
                    "802-11-wireless-security",
                    dbus_util::props([("key-mgmt", Value::Str("wpa-psk".into()))]),
                ),
            ]),
        );
        assert_eq!(hotspot.uuid, "hotspot-uuid");
        assert_eq!(hotspot.mode, crate::model::WirelessMode::AccessPoint);
        assert!(!hotspot.is_infrastructure());
        let mut saved = BTreeMap::from([("/hotspot".to_owned(), hotspot.clone())]);
        assert!(
            super::network_of("/ap", &properties, None, &saved)
                .saved
                .is_none(),
            "the only profile with this name is this machine's own hotspot"
        );
        let ordinary = crate::model::Saved {
            path: "/home".into(),
            mode: crate::model::WirelessMode::Infrastructure,
            ..hotspot
        };
        saved.insert("/home".into(), ordinary);
        assert_eq!(
            super::network_of("/ap", &properties, None, &saved)
                .saved
                .map(|saved| saved.path),
            Some("/home".to_owned())
        );
    }

    #[test]
    fn byte_properties_accept_packed_and_array_values_through_variants() {
        let payload = [0, 255, b'C', b'a', b'f', b'e'];
        for value in [
            Value::bytes(&payload),
            Value::Array {
                element: "y".into(),
                items: payload.into_iter().map(Value::Byte).collect(),
            },
        ] {
            for value in [value.clone(), Value::Variant(Box::new(value))] {
                let properties = Value::options([("Ssid".into(), value)]);
                assert_eq!(bytes(&properties, "Ssid"), payload);
                assert!(bytes(&properties, "Missing").is_empty());
            }
        }
    }

    #[test]
    fn a_property_is_read_through_whatever_variant_it_arrived_in() {
        let properties = dbus_util::props([
            ("Interface", Value::Str("wlp2s0".into())),
            ("Mtu", Value::U32(1500)),
            ("Managed", Value::Bool(true)),
            (
                "Ip4Config",
                Value::ObjectPath("/org/freedesktop/NetworkManager/IP4Config/3".into()),
            ),
            ("Ssid", Value::bytes(b"Kitchen")),
            (
                "AvailableConnections",
                Value::Array {
                    element: "o".into(),
                    items: vec![
                        Value::ObjectPath("/one".into()),
                        Value::ObjectPath("/".into()),
                    ],
                },
            ),
        ]);
        assert_eq!(text(&properties, "Interface"), "wlp2s0");
        assert_eq!(text(&properties, "Nothing"), "");
        assert_eq!(number(&properties, "Mtu"), 1500);
        assert_eq!(flag(&properties, "Managed"), Some(true));
        assert_eq!(flag(&properties, "Nothing"), None);
        assert_eq!(bytes(&properties, "Ssid"), b"Kitchen");
        assert_eq!(
            object(&properties, "Ip4Config").as_deref(),
            Some("/org/freedesktop/NetworkManager/IP4Config/3")
        );
        assert_eq!(
            paths(&properties, "AvailableConnections"),
            vec!["/one".to_owned()],
            "the empty object is not a path"
        );
    }

    #[test]
    fn the_empty_object_is_read_as_nothing_at_all() {
        let properties =
            Value::options([("Ip4Config".to_owned(), Value::ObjectPath("/".to_owned()))]);
        assert_eq!(object(&properties, "Ip4Config"), None);
    }

    #[test]
    fn a_network_name_that_is_not_text_is_still_a_network() {
        assert_eq!(ssid_name(b"Kitchen"), "Kitchen");
        assert_eq!(ssid_name(&[]), "Hidden network");
        assert_eq!(ssid_name(&[0xff, 0x00]), "FF:00");
        assert_eq!(
            ssid_name(&[0x20, 0x20]),
            "20:20",
            "a name of nothing but spaces is not a name"
        );
    }

    #[test]
    fn a_device_kind_is_the_number_the_manager_gave_it() {
        assert_eq!(kind_of(1, "enp1s0"), Kind::Ethernet);
        assert_eq!(kind_of(2, "wlp2s0"), Kind::Wireless);
        assert_eq!(kind_of(29, "wg0"), Kind::Tunnel);
        assert_eq!(kind_of(32, "lo"), Kind::Loopback);
        assert_eq!(
            kind_of(1, "lo"),
            Kind::Loopback,
            "a manager too old to name the loopback type still names the interface"
        );
        assert_eq!(kind_of(9_999, "weird0"), Kind::Other);
    }

    #[test]
    fn every_step_of_the_managers_ladder_is_one_this_window_can_show() {
        assert_eq!(state_of(10), State::Unmanaged);
        assert_eq!(state_of(30), State::Disconnected);
        assert_eq!(state_of(50), State::Connecting);
        assert_eq!(state_of(60), State::NeedsAuthentication);
        assert_eq!(state_of(100), State::Connected);
        assert_eq!(state_of(120), State::Failed);
        assert_eq!(state_of(7), State::Unknown);
    }

    #[test]
    fn a_reason_nobody_can_act_on_is_left_unsaid() {
        assert_eq!(
            reason_of(7),
            Some("Credentials are required or were not accepted")
        );
        assert_eq!(reason_of(40), Some("The cable is unplugged"));
        assert_eq!(reason_of(0), None);
        assert_eq!(reason_of(1), None);
        assert_eq!(reason_of(4_242), None);
    }

    #[test]
    fn reach_comes_straight_out_of_the_managers_own_check() {
        assert_eq!(reach_of(4), Reach::Full);
        assert_eq!(reach_of(2), Reach::Portal);
        assert_eq!(reach_of(1), Reach::None);
        assert_eq!(reach_of(0), Reach::Unknown);
    }

    #[test]
    fn a_network_is_named_by_the_strongest_thing_its_beacon_offers() {
        assert_eq!(security_of(0, 0, 0), Security::Open);
        assert_eq!(security_of(0x1, 0, 0), Security::Wep);
        assert_eq!(security_of(0x1, 0x100, 0), Security::Wpa);
        assert_eq!(security_of(0x1, 0x100, 0x100), Security::Wpa2);
        assert_eq!(
            security_of(0x1, 0, 0x500),
            Security::Wpa3,
            "a network offering both is joined with the newer one"
        );
        assert_eq!(security_of(0x1, 0, 0x200), Security::Enterprise);
        assert_eq!(security_of(0x1, 0, 0x2000), Security::Enterprise);
        assert_eq!(
            security_of(0x1, 0, 0x800),
            Security::Owe,
            "an opportunistically encrypted network still needs nothing typed"
        );
    }

    #[test]
    fn one_object_manager_answer_becomes_the_whole_machine() {
        let (objects, saved) = fixture::machine();
        let machine = machine_of(&objects, &saved);
        assert_eq!(machine.manager_version, "1.46.0");
        assert!(machine.networking);
        assert!(machine.wireless);
        assert!(machine.has_wireless);
        assert_eq!(machine.reach, Reach::Full);

        let wireless = machine.device("wlp2s0").expect("the radio");
        assert_eq!(wireless.kind, Kind::Wireless);
        assert_eq!(wireless.state, State::Connected);
        assert_eq!(wireless.ipv4.addresses.len(), 1);
        assert_eq!(wireless.ipv4.addresses[0].address, "192.168.1.24");
        assert_eq!(wireless.ipv4.addresses[0].prefix, 24);
        assert_eq!(wireless.ipv4.gateway, "192.168.1.1");
        assert_eq!(wireless.ipv4.nameservers, vec!["192.168.1.1".to_owned()]);
        assert_eq!(wireless.speed, 585_000);
        assert!(wireless.is_default_route());
        assert_eq!(
            wireless.active.as_ref().map(|active| active.id.as_str()),
            Some("Kitchen")
        );

        let joined = wireless.joined().expect("the network it is on");
        assert_eq!(joined.name, "Kitchen");
        assert_eq!(joined.security, Security::Wpa2);
        assert!(joined.saved.is_some());
        assert_eq!(
            machine
                .devices
                .first()
                .map(|device| device.interface.as_str()),
            Some("wlp2s0"),
            "the device carrying the traffic is the one at the top"
        );
        assert_eq!(
            machine
                .devices
                .last()
                .map(|device| device.interface.as_str()),
            Some("lo"),
            "the machine talking to itself is last"
        );
    }

    #[test]
    fn the_joined_beacon_keeps_its_own_signal_and_band_in_either_order() {
        let beacon = |strength, frequency| {
            Value::options([
                ("Ssid".into(), Value::bytes(b"Same")),
                ("Strength".into(), Value::Byte(strength)),
                ("Frequency".into(), Value::U32(frequency)),
                ("Flags".into(), Value::U32(1)),
                ("WpaFlags".into(), Value::U32(0)),
                ("RsnFlags".into(), Value::U32(0x100)),
            ])
        };
        let objects = super::Objects::from_entries([
            (
                "/a".into(),
                vec![(super::ACCESS_POINT_INTERFACE.into(), beacon(30, 2_412))],
            ),
            (
                "/b".into(),
                vec![(super::ACCESS_POINT_INTERFACE.into(), beacon(80, 5_180))],
            ),
        ]);
        for paths in [["/a", "/b"], ["/b", "/a"]] {
            let wireless = Value::options([
                (
                    "AccessPoints".into(),
                    Value::Array {
                        element: "o".into(),
                        items: paths
                            .into_iter()
                            .map(|path| Value::ObjectPath(path.into()))
                            .collect(),
                    },
                ),
                ("ActiveAccessPoint".into(), Value::ObjectPath("/a".into())),
            ]);
            let networks = super::networks_of(&objects, &wireless, &BTreeMap::new());
            assert_eq!(networks.len(), 1);
            assert_eq!(networks[0].path, "/a");
            assert_eq!(networks[0].strength, 30);
            assert_eq!(networks[0].frequency, 2_412);
            assert!(networks[0].active);
        }
    }

    #[test]
    fn two_beacons_of_one_network_are_one_row_at_its_best_strength() {
        let (objects, saved) = fixture::machine();
        let machine = machine_of(&objects, &saved);
        let wireless = machine.device("wlp2s0").expect("the radio");
        let names = wireless
            .networks
            .iter()
            .map(|network| network.name.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "Kitchen".to_owned(),
                "Neighbour".to_owned(),
                "Cafe".to_owned()
            ],
            "the joined network first, then by strength"
        );
        let neighbour = &wireless.networks[1];
        assert_eq!(
            neighbour.strength, 71,
            "the stronger of a router's two bands is the one shown"
        );
    }

    #[test]
    fn a_wired_device_reports_its_cable_and_its_speed() {
        let (objects, saved) = fixture::machine();
        let machine = machine_of(&objects, &saved);
        let wired = machine.device("enp1s0").expect("the socket");
        assert_eq!(wired.kind, Kind::Ethernet);
        assert_eq!(wired.state, State::Disconnected);
        assert_eq!(wired.carrier, Some(false));
        assert_eq!(wired.reason, Some("The cable is unplugged"));
        assert!(wired.ipv4.is_empty());
    }

    #[test]
    fn a_machine_with_nothing_in_it_is_still_a_machine() {
        let machine = machine_of(&Objects::default(), &BTreeMap::new());
        assert!(machine.devices.is_empty());
        assert!(!machine.has_wireless);
        assert_eq!(machine.reach, Reach::Unknown);
    }

    #[test]
    fn a_new_wireless_connection_carries_the_name_the_beacon_is_on_the_air_with() {
        let connection = wireless_connection("Kitchen", b"Kitchen", Security::Wpa2, "hunter2");
        let section = |name: &str| connection.entry(name).cloned().expect("a section");
        assert_eq!(
            section("connection").entry("type").and_then(Value::as_str),
            Some("802-11-wireless")
        );
        assert_eq!(
            section("connection").entry("id").and_then(Value::as_str),
            Some("Kitchen")
        );
        assert_eq!(bytes(&section("802-11-wireless"), "ssid"), b"Kitchen");
        let security = section("802-11-wireless-security");
        assert_eq!(
            security.entry("key-mgmt").and_then(Value::as_str),
            Some("wpa-psk")
        );
        assert_eq!(
            security.entry("psk").and_then(Value::as_str),
            Some("hunter2")
        );
    }

    #[test]
    fn each_kind_of_wireless_network_is_joined_the_way_it_asks_to_be() {
        let sae = wireless_connection("N", b"N", Security::Wpa3, "x");
        assert_eq!(
            sae.entry("802-11-wireless-security")
                .and_then(|section| section.entry("key-mgmt"))
                .and_then(Value::as_str),
            Some("sae")
        );
        let wep = wireless_connection("N", b"N", Security::Wep, "x");
        let wep_security = wep.entry("802-11-wireless-security").expect("a section");
        assert_eq!(
            wep_security.entry("wep-key0").and_then(Value::as_str),
            Some("x")
        );
        let open = wireless_connection("N", b"N", Security::Open, "");
        assert!(
            open.entry("802-11-wireless-security").is_none(),
            "an open network is joined with nothing typed"
        );
    }

    #[test]
    fn a_reply_this_app_cannot_read_leaves_it_with_an_empty_tree() {
        let objects = Objects::from_reply(&seeddesk_app_services::dbus::Message::call(
            "x",
            "/x",
            "x",
            "x",
            Vec::new(),
        ));
        assert!(objects.properties("/anything", "any.interface").is_none());
        assert!(!objects.has("/anything", "any.interface"));
    }
}
