//! Explicit raw service fixtures; construction opens no bus or window.
use crate::bluez::*;
use seeddesk_app_services::dbus::Value;
pub(crate) fn variant(value: Value) -> Value {
    Value::Variant(Box::new(value))
}
pub(crate) fn properties(entries: Vec<(&str, Value)>) -> Value {
    Value::Array {
        element: "{sv}".to_owned(),
        items: entries
            .into_iter()
            .map(|(name, value)| {
                Value::DictEntry(
                    Box::new(Value::Str(name.to_owned())),
                    Box::new(variant(value)),
                )
            })
            .collect(),
    }
}
pub(crate) fn object(path: &str, interfaces: Vec<(&str, Value)>) -> Value {
    let items = interfaces
        .into_iter()
        .map(|(name, value)| {
            Value::DictEntry(Box::new(Value::Str(name.to_owned())), Box::new(value))
        })
        .collect();
    Value::DictEntry(
        Box::new(Value::ObjectPath(path.to_owned())),
        Box::new(Value::Array {
            element: "{sa{sv}}".to_owned(),
            items,
        }),
    )
}
pub fn ordinary_reply() -> Vec<Value> {
    managed(vec![
        object(
            "/org/bluez/hci0",
            vec![(
                ADAPTER_INTERFACE,
                properties(vec![
                    ("Address", Value::Str("AA:BB:CC:DD:EE:FF".to_owned())),
                    ("Alias", Value::Str("seed-desktop".to_owned())),
                    ("Powered", Value::Bool(true)),
                    ("Discovering", Value::Bool(true)),
                ]),
            )],
        ),
        object(
            "/org/bluez/hci0/dev_11_22_33_44_55_66",
            vec![
                (
                    DEVICE_INTERFACE,
                    properties(vec![
                        ("Address", Value::Str("11:22:33:44:55:66".to_owned())),
                        ("Alias", Value::Str("Studio Headset".to_owned())),
                        ("Icon", Value::Str("audio-headset".to_owned())),
                        ("Adapter", Value::ObjectPath("/org/bluez/hci0".to_owned())),
                        ("Paired", Value::Bool(true)),
                        ("Trusted", Value::Bool(true)),
                        ("Connected", Value::Bool(true)),
                    ]),
                ),
                (
                    BATTERY_INTERFACE,
                    properties(vec![("Percentage", Value::Byte(72))]),
                ),
            ],
        ),
        object(
            "/org/bluez/hci0/dev_77_88_99_AA_BB_CC",
            vec![(
                DEVICE_INTERFACE,
                properties(vec![
                    ("Address", Value::Str("77:88:99:AA:BB:CC".to_owned())),
                    ("Name", Value::Str("Desk Mouse".to_owned())),
                    ("Icon", Value::Str("input-mouse".to_owned())),
                    ("Adapter", Value::ObjectPath("/org/bluez/hci0".to_owned())),
                    ("Paired", Value::Bool(true)),
                    ("RSSI", Value::I16(-58)),
                ]),
            )],
        ),
        object(
            "/org/bluez/hci0/dev_DD_EE_FF_00_11_22",
            vec![(
                DEVICE_INTERFACE,
                properties(vec![
                    ("Address", Value::Str("DD:EE:FF:00:11:22".to_owned())),
                    // BlueZ makes an alias out of the address for a device
                    // that never said what it is called.
                    ("Alias", Value::Str("DD-EE-FF-00-11-22".to_owned())),
                    ("Adapter", Value::ObjectPath("/org/bluez/hci0".to_owned())),
                    ("RSSI", Value::I16(-91)),
                ]),
            )],
        ),
    ])
}
pub const MOUSE: &str = "/org/bluez/hci0/dev_77_88_99_AA_BB_CC";
pub struct Fixture {
    pub snapshot: crate::model::Snapshot,
}
pub fn app() -> Fixture {
    Fixture {
        snapshot: crate::bluez::snapshot(&ordinary_reply()),
    }
}

pub fn managed(objects: Vec<Value>) -> Vec<Value> {
    vec![Value::Array {
        element: "{oa{sa{sv}}}".to_owned(),
        items: objects,
    }]
}
