//! Hand-built NetworkManager fixture used by all decoding, UI, and inspection tests so no test
//! opens sockets or depends on the host machine.

use std::collections::BTreeMap;

use seeddesk_app_services::dbus::Value;

use crate::model::{Machine, Saved, WirelessMode};
use crate::nm::{
    self, Objects, ACCESS_POINT_INTERFACE, ACTIVE_INTERFACE, DEVICE_INTERFACE, IP4_INTERFACE,
    IP6_INTERFACE, MANAGER_INTERFACE, MANAGER_PATH, WIRED_INTERFACE, WIRELESS_INTERFACE,
};

fn path(value: &str) -> Value {
    Value::ObjectPath(value.to_owned())
}

fn text(value: &str) -> Value {
    Value::Str(value.to_owned())
}

fn object_list(paths: &[&str]) -> Value {
    Value::Array {
        element: "o".to_owned(),
        items: paths.iter().map(|entry| path(entry)).collect(),
    }
}

fn ssid(name: &[u8]) -> Value {
    Value::Array {
        element: "y".to_owned(),
        items: name.iter().copied().map(Value::Byte).collect(),
    }
}

fn address(value: &str, prefix: u32) -> Value {
    Value::options([
        ("address".to_owned(), text(value)),
        ("prefix".to_owned(), Value::U32(prefix)),
    ])
}

fn nameserver(value: &str) -> Value {
    Value::options([("address".to_owned(), text(value))])
}

fn dictionaries(entries: Vec<Value>) -> Value {
    Value::Array {
        element: "a{sv}".to_owned(),
        items: entries,
    }
}

fn words(entries: &[&str]) -> Value {
    Value::Array {
        element: "s".to_owned(),
        items: entries.iter().map(|entry| text(entry)).collect(),
    }
}

fn access_point(name: &[u8], strength: u8, frequency: u32, privacy: u32, rsn: u32) -> Value {
    Value::options([
        ("Ssid".to_owned(), ssid(name)),
        ("Strength".to_owned(), Value::Byte(strength)),
        ("Frequency".to_owned(), Value::U32(frequency)),
        ("Flags".to_owned(), Value::U32(privacy)),
        ("WpaFlags".to_owned(), Value::U32(0)),
        ("RsnFlags".to_owned(), Value::U32(rsn)),
    ])
}

pub const KITCHEN_UUID: &str = "6c1fd25e-0b0b-4a77-9f3c-6f1e0c7b6a01";

/// Fixture topology: one active stored Wi-Fi, one unplugged wired port, loopback, and three other
/// networks including a dual-band router sharing one SSID.
#[must_use]
pub fn machine() -> (Objects, BTreeMap<String, Saved>) {
    let stored = Saved {
        key_management: "wpa-psk".into(),
        path: "/org/freedesktop/NetworkManager/Settings/1".to_owned(),
        uuid: KITCHEN_UUID.to_owned(),
        id: "Kitchen".to_owned(),
        kind: "802-11-wireless".to_owned(),
        ssid: b"Kitchen".to_vec(),
        interface: String::new(),
        autoconnect: true,
        mode: WirelessMode::Infrastructure,
    };
    let saved = BTreeMap::from([(stored.path.clone(), stored)]);

    let objects = Objects::from_entries([
        (
            MANAGER_PATH.to_owned(),
            vec![(
                MANAGER_INTERFACE.to_owned(),
                Value::options([
                    ("Version".to_owned(), text("1.46.0")),
                    ("NetworkingEnabled".to_owned(), Value::Bool(true)),
                    ("WirelessEnabled".to_owned(), Value::Bool(true)),
                    ("WirelessHardwareEnabled".to_owned(), Value::Bool(true)),
                    ("Connectivity".to_owned(), Value::U32(4)),
                ]),
            )],
        ),
        (
            "/org/freedesktop/NetworkManager/Devices/1".to_owned(),
            vec![
                (
                    DEVICE_INTERFACE.to_owned(),
                    Value::options([
                        ("Interface".to_owned(), text("wlp2s0")),
                        ("DeviceType".to_owned(), Value::U32(2)),
                        ("State".to_owned(), Value::U32(100)),
                        ("StateReason".to_owned(), Value::U32(0)),
                        ("Managed".to_owned(), Value::Bool(true)),
                        ("Driver".to_owned(), text("iwlwifi")),
                        ("HwAddress".to_owned(), text("3C:9C:0F:11:22:33")),
                        ("Mtu".to_owned(), Value::U32(1500)),
                        (
                            "Ip4Config".to_owned(),
                            path("/org/freedesktop/NetworkManager/IP4Config/1"),
                        ),
                        (
                            "Ip6Config".to_owned(),
                            path("/org/freedesktop/NetworkManager/IP6Config/1"),
                        ),
                        (
                            "ActiveConnection".to_owned(),
                            path("/org/freedesktop/NetworkManager/ActiveConnection/1"),
                        ),
                        (
                            "AvailableConnections".to_owned(),
                            object_list(&["/org/freedesktop/NetworkManager/Settings/1"]),
                        ),
                    ]),
                ),
                (
                    WIRELESS_INTERFACE.to_owned(),
                    Value::options([
                        (
                            "AccessPoints".to_owned(),
                            object_list(&[
                                "/org/freedesktop/NetworkManager/AccessPoint/1",
                                "/org/freedesktop/NetworkManager/AccessPoint/2",
                                "/org/freedesktop/NetworkManager/AccessPoint/3",
                                "/org/freedesktop/NetworkManager/AccessPoint/4",
                            ]),
                        ),
                        (
                            "ActiveAccessPoint".to_owned(),
                            path("/org/freedesktop/NetworkManager/AccessPoint/1"),
                        ),
                        ("Bitrate".to_owned(), Value::U32(585_000)),
                    ]),
                ),
            ],
        ),
        (
            "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
            vec![
                (
                    DEVICE_INTERFACE.to_owned(),
                    Value::options([
                        ("Interface".to_owned(), text("enp1s0")),
                        ("DeviceType".to_owned(), Value::U32(1)),
                        ("State".to_owned(), Value::U32(30)),
                        ("StateReason".to_owned(), Value::U32(40)),
                        ("Managed".to_owned(), Value::Bool(true)),
                        ("Driver".to_owned(), text("igc")),
                        ("HwAddress".to_owned(), text("04:D9:F5:AA:BB:CC")),
                        ("Mtu".to_owned(), Value::U32(1500)),
                    ]),
                ),
                (
                    WIRED_INTERFACE.to_owned(),
                    Value::options([
                        ("Speed".to_owned(), Value::U32(0)),
                        ("Carrier".to_owned(), Value::Bool(false)),
                    ]),
                ),
            ],
        ),
        (
            "/org/freedesktop/NetworkManager/Devices/3".to_owned(),
            vec![(
                DEVICE_INTERFACE.to_owned(),
                Value::options([
                    ("Interface".to_owned(), text("lo")),
                    ("DeviceType".to_owned(), Value::U32(32)),
                    ("State".to_owned(), Value::U32(100)),
                    ("Managed".to_owned(), Value::Bool(true)),
                    ("Mtu".to_owned(), Value::U32(65536)),
                ]),
            )],
        ),
        (
            "/org/freedesktop/NetworkManager/IP4Config/1".to_owned(),
            vec![(
                IP4_INTERFACE.to_owned(),
                Value::options([
                    (
                        "AddressData".to_owned(),
                        dictionaries(vec![address("192.168.1.24", 24)]),
                    ),
                    ("Gateway".to_owned(), text("192.168.1.1")),
                    (
                        "NameserverData".to_owned(),
                        dictionaries(vec![nameserver("192.168.1.1")]),
                    ),
                    ("Domains".to_owned(), words(&["lan"])),
                ]),
            )],
        ),
        (
            "/org/freedesktop/NetworkManager/IP6Config/1".to_owned(),
            vec![(
                IP6_INTERFACE.to_owned(),
                Value::options([
                    (
                        "AddressData".to_owned(),
                        dictionaries(vec![address("fd12:3456::24", 64)]),
                    ),
                    ("Gateway".to_owned(), text("fd12:3456::1")),
                ]),
            )],
        ),
        (
            "/org/freedesktop/NetworkManager/ActiveConnection/1".to_owned(),
            vec![(
                ACTIVE_INTERFACE.to_owned(),
                Value::options([
                    ("Id".to_owned(), text("Kitchen")),
                    ("Type".to_owned(), text("802-11-wireless")),
                    ("Default".to_owned(), Value::Bool(true)),
                    ("Default6".to_owned(), Value::Bool(false)),
                ]),
            )],
        ),
        (
            "/org/freedesktop/NetworkManager/AccessPoint/1".to_owned(),
            vec![(
                ACCESS_POINT_INTERFACE.to_owned(),
                access_point(b"Kitchen", 82, 5_180, 0x1, 0x100),
            )],
        ),
        (
            "/org/freedesktop/NetworkManager/AccessPoint/2".to_owned(),
            vec![(
                ACCESS_POINT_INTERFACE.to_owned(),
                access_point(b"Neighbour", 71, 2_437, 0x1, 0x100),
            )],
        ),
        (
            "/org/freedesktop/NetworkManager/AccessPoint/3".to_owned(),
            vec![(
                ACCESS_POINT_INTERFACE.to_owned(),
                access_point(b"Neighbour", 44, 5_200, 0x1, 0x100),
            )],
        ),
        (
            "/org/freedesktop/NetworkManager/AccessPoint/4".to_owned(),
            vec![(
                ACCESS_POINT_INTERFACE.to_owned(),
                access_point(b"Cafe", 30, 2_412, 0x0, 0x0),
            )],
        ),
    ]);
    (objects, saved)
}

#[must_use]
pub fn described() -> Machine {
    let (objects, saved) = machine();
    nm::machine_of(&objects, &saved)
}

/// The interface whose traffic [`carrying`] states: the Wi-Fi the window
/// opens on.
pub const CARRYING: &str = "wlp2s0";

/// (rx, tx) bytes/sec over 4s covering peak rx (4000), 1-byte, peak tx (4000), and idle (0, 0)
/// boundary cases.
pub const CARRIED: [(u64, u64); 4] = [(4_000, 1_000), (1, 0), (2_000, 4_000), (0, 0)];
