use super::*;
use seeddesk_core::clock::harness::HarnessClock;

const ADAPTER: &str = "/org/bluez/hci0";
const DEVICE: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";

fn array(element: &str, items: Vec<Value>) -> Value {
    Value::Array {
        element: element.to_owned(),
        items,
    }
}

fn entry(name: &str, value: Value) -> Value {
    Value::DictEntry(Box::new(Value::Str(name.to_owned())), Box::new(value))
}

fn properties(name: &str, value: Value) -> Value {
    array("{sv}", vec![entry(name, Value::Variant(Box::new(value)))])
}

fn signal(path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
    let mut message = Message::signal(path, interface, member).with_body(body);
    message.sender = Some(":1.23".to_owned());
    message
}

fn changed(path: &str, interface: &str, name: &str, value: Value) -> Message {
    signal(
        path,
        PROPERTIES_INTERFACE,
        "PropertiesChanged",
        vec![
            Value::Str(interface.to_owned()),
            properties(name, value),
            Value::strings([]),
        ],
    )
}

fn added(path: &str, interface: &str) -> Message {
    signal(
        BLUETOOTH_OBJECT_MANAGER_PATH,
        OBJECT_MANAGER_INTERFACE,
        "InterfacesAdded",
        vec![
            Value::ObjectPath(path.to_owned()),
            array("{sa{sv}}", vec![entry(interface, array("{sv}", vec![]))]),
        ],
    )
}

fn removed(path: &str, interface: &str) -> Message {
    signal(
        BLUETOOTH_OBJECT_MANAGER_PATH,
        OBJECT_MANAGER_INTERFACE,
        "InterfacesRemoved",
        vec![
            Value::ObjectPath(path.to_owned()),
            Value::strings([interface.to_owned()]),
        ],
    )
}

fn owner_changed(name: &str, old: &str, new: &str) -> Message {
    let mut message = signal(
        BUS_PATH,
        BUS_INTERFACE,
        "NameOwnerChanged",
        vec![
            Value::Str(name.to_owned()),
            Value::Str(old.to_owned()),
            Value::Str(new.to_owned()),
        ],
    );
    message.sender = Some(BUS_SERVICE.to_owned());
    message
}

#[test]
fn unique_sender_property_changes_and_invalidations_refresh_the_bar() {
    for (path, interface, name, value) in [
        (
            ADAPTER,
            BLUETOOTH_ADAPTER_INTERFACE,
            "Powered",
            Value::Bool(false),
        ),
        (
            DEVICE,
            BLUETOOTH_DEVICE_INTERFACE,
            "Connected",
            Value::Bool(true),
        ),
        (
            DEVICE,
            BLUETOOTH_DEVICE_INTERFACE,
            "Alias",
            Value::Str("Headphones".into()),
        ),
        (
            DEVICE,
            BLUETOOTH_DEVICE_INTERFACE,
            "Name",
            Value::Str("Headset".into()),
        ),
        (
            DEVICE,
            BLUETOOTH_BATTERY_INTERFACE,
            "Percentage",
            Value::Byte(20),
        ),
    ] {
        let message = changed(path, interface, name, value);
        assert!(bluetooth_changed(&message), "{interface}.{name}");
        let mut invalidated = message.clone();
        invalidated.body[1] = array("{sv}", vec![]);
        invalidated.body[2] = Value::strings([name.to_owned()]);
        assert!(
            bluetooth_changed(&invalidated),
            "invalidated {interface}.{name}"
        );
    }
}

#[test]
fn unique_sender_adapter_and_device_additions_and_removals_refresh_the_bar() {
    for (path, interface) in [
        (ADAPTER, BLUETOOTH_ADAPTER_INTERFACE),
        (DEVICE, BLUETOOTH_DEVICE_INTERFACE),
        (DEVICE, BLUETOOTH_BATTERY_INTERFACE),
    ] {
        assert!(bluetooth_changed(&added(path, interface)));
        assert!(bluetooth_changed(&removed(path, interface)));
    }
}

#[test]
fn unrelated_signals_and_properties_do_not_refresh_bluetooth() {
    let messages = [
        changed(
            ADAPTER,
            BLUETOOTH_ADAPTER_INTERFACE,
            "Discovering",
            Value::Bool(true),
        ),
        changed(
            DEVICE,
            BLUETOOTH_DEVICE_INTERFACE,
            "RSSI",
            Value::Int16(-40),
        ),
        changed(
            DEVICE,
            BLUETOOTH_BATTERY_INTERFACE,
            "Other",
            Value::Byte(80),
        ),
        changed(
            ADAPTER,
            BLUETOOTH_ADAPTER_INTERFACE,
            "Alias",
            Value::Str("Radio".into()),
        ),
        changed(
            "/org/bluezish/hci0",
            BLUETOOTH_ADAPTER_INTERFACE,
            "Powered",
            Value::Bool(true),
        ),
        added(DEVICE, "org.bluez.Other1"),
        removed(DEVICE, "org.bluez.Other1"),
        added("/org/freedesktop/Other", BLUETOOTH_DEVICE_INTERFACE),
        owner_changed("org.freedesktop.NetworkManager", "", ":1.24"),
        signal(
            DEVICE,
            "org.example.Other",
            "Changed",
            vec![Value::Str(BLUETOOTH_SERVICE.into())],
        ),
    ];
    for message in messages {
        assert!(!bluetooth_changed(&message), "{message:?}");
    }
    let message = changed(
        ADAPTER,
        BLUETOOTH_ADAPTER_INTERFACE,
        "Powered",
        Value::Bool(true),
    );
    let mut unrelated = message.clone();
    unrelated.interface = Some("org.example.Other".into());
    assert!(!bluetooth_changed(&unrelated));
    unrelated = message.clone();
    unrelated.member = Some("Changed".into());
    assert!(!bluetooth_changed(&unrelated));
    unrelated = message.clone();
    unrelated.kind = MessageKind::MethodCall;
    assert!(!bluetooth_changed(&unrelated));
    unrelated = message;
    unrelated.body[1] = array("{sv}", vec![]);
    assert!(!bluetooth_changed(&unrelated));
}

#[test]
fn malformed_signals_do_not_refresh_bluetooth() {
    let valid = changed(
        ADAPTER,
        BLUETOOTH_ADAPTER_INTERFACE,
        "Powered",
        Value::Bool(true),
    );
    let mut malformed = vec![];
    for length in 0..valid.body.len() {
        let mut message = valid.clone();
        message.body.truncate(length);
        malformed.push(message);
    }
    for body in [
        vec![
            Value::ObjectPath(BLUETOOTH_ADAPTER_INTERFACE.into()),
            valid.body[1].clone(),
            valid.body[2].clone(),
        ],
        vec![
            valid.body[0].clone(),
            array("{ss}", vec![entry("Powered", Value::Str("yes".into()))]),
            valid.body[2].clone(),
        ],
        vec![
            valid.body[0].clone(),
            array("{sv}", vec![entry("Powered", Value::Bool(true))]),
            valid.body[2].clone(),
        ],
        vec![
            valid.body[0].clone(),
            valid.body[1].clone(),
            array("s", vec![Value::Bool(true)]),
        ],
        vec![
            valid.body[0].clone(),
            valid.body[1].clone(),
            array("o", vec![]),
        ],
    ] {
        malformed.push(valid.clone().with_body(body));
    }
    let mut extra = valid.clone();
    extra.body.push(Value::Bool(true));
    malformed.push(extra);
    let mut no_sender = valid.clone();
    no_sender.sender = None;
    malformed.push(no_sender);
    let mut no_path = valid;
    no_path.path = None;
    malformed.push(no_path);
    malformed.push(changed(
        ADAPTER,
        BLUETOOTH_ADAPTER_INTERFACE,
        "Powered",
        Value::Str("yes".into()),
    ));
    malformed.push(changed(
        DEVICE,
        BLUETOOTH_DEVICE_INTERFACE,
        "Alias",
        Value::Bool(true),
    ));
    malformed.push(changed(
        DEVICE,
        BLUETOOTH_BATTERY_INTERFACE,
        "Percentage",
        Value::Uint32(20),
    ));
    let mut wrong_path_type = added(ADAPTER, BLUETOOTH_ADAPTER_INTERFACE);
    wrong_path_type.body[0] = Value::Str(ADAPTER.into());
    malformed.push(wrong_path_type);
    let mut wrong_manager = added(ADAPTER, BLUETOOTH_ADAPTER_INTERFACE);
    wrong_manager.path = Some(ADAPTER.into());
    malformed.push(wrong_manager);
    let mut wrong_properties = added(ADAPTER, BLUETOOTH_ADAPTER_INTERFACE);
    wrong_properties.body[1] = array(
        "{sa{sv}}",
        vec![entry(BLUETOOTH_ADAPTER_INTERFACE, Value::Bool(true))],
    );
    malformed.push(wrong_properties);
    let mut wrong_interfaces = removed(DEVICE, BLUETOOTH_DEVICE_INTERFACE);
    wrong_interfaces.body[1] = array(
        "s",
        vec![Value::ObjectPath(BLUETOOTH_DEVICE_INTERFACE.into())],
    );
    malformed.push(wrong_interfaces);
    for message in malformed {
        assert!(!bluetooth_changed(&message), "{message:?}");
    }
}

#[test]
fn only_valid_bluez_owner_changes_refresh_bluetooth() {
    for (old, new) in [("", ":1.23"), (":1.23", ""), (":1.23", ":1.24")] {
        assert!(bluetooth_changed(&owner_changed(
            BLUETOOTH_SERVICE,
            old,
            new
        )));
    }
    let valid = owner_changed(BLUETOOTH_SERVICE, ":1.23", ":1.24");
    let mut wrong_sender = valid.clone();
    wrong_sender.sender = Some(":1.99".into());
    let mut wrong_path = valid.clone();
    wrong_path.path = Some("/org/bluez".into());
    let mut short = valid.clone();
    short.body.pop();
    let mut wrong_type = valid.clone();
    wrong_type.body[1] = Value::Uint32(23);
    let mut extra = valid;
    extra.body.push(Value::Bool(true));
    for message in [
        wrong_sender,
        wrong_path,
        short,
        wrong_type,
        extra,
        owner_changed(BLUETOOTH_SERVICE, "", ""),
        owner_changed(BLUETOOTH_SERVICE, ":1.23", ":1.23"),
        owner_changed(BLUETOOTH_SERVICE, "org.bluez", ":1.24"),
    ] {
        assert!(!bluetooth_changed(&message), "{message:?}");
    }
}

fn observe(following: &mut Following, message: &Message) {
    if bluetooth_changed(message) {
        following.changed();
    }
}

#[test]
fn bluetooth_bursts_coalesce_and_wait_for_the_outstanding_reply() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = HarnessClock::install(directory.path());
    let now = seeddesk_core::clock::behaviour();
    let mut following = Following::new(now);
    assert!(following.due(now), "startup reads once");
    following.asked(now);
    // A signal during the initial read must survive the reply: that reply
    // can describe the state from before the change.
    observe(
        &mut following,
        &changed(
            ADAPTER,
            BLUETOOTH_ADAPTER_INTERFACE,
            "Powered",
            Value::Bool(true),
        ),
    );
    clock.advance(Duration::from_millis(749));
    following.answered();
    assert!(!following.due(seeddesk_core::clock::behaviour()));
    assert_eq!(
        following.next(seeddesk_core::clock::behaviour()),
        Some(now + REFRESH_INTERVAL)
    );
    observe(&mut following, &added(DEVICE, BLUETOOTH_DEVICE_INTERFACE));
    observe(&mut following, &removed(DEVICE, BLUETOOTH_DEVICE_INTERFACE));
    clock.advance(Duration::from_millis(1));
    assert!(following.due(seeddesk_core::clock::behaviour()));
    following.asked(seeddesk_core::clock::behaviour());
    for _ in 0..20 {
        observe(
            &mut following,
            &changed(
                DEVICE,
                BLUETOOTH_DEVICE_INTERFACE,
                "Connected",
                Value::Bool(false),
            ),
        );
    }
    // Hold the reply well beyond the coalescing interval. No second request
    // may go out while this one is outstanding, however many signals arrive.
    clock.advance(Duration::from_secs(3));
    assert!(!following.due(seeddesk_core::clock::behaviour()));
    assert_eq!(following.next(seeddesk_core::clock::behaviour()), None);
    following.answered();
    assert!(following.due(seeddesk_core::clock::behaviour()));
    following.asked(seeddesk_core::clock::behaviour());
    following.answered();
    clock.advance(Duration::from_secs(30));
    assert!(
        !following.due(seeddesk_core::clock::behaviour()),
        "idle wake does not poll"
    );
    assert_eq!(following.next(seeddesk_core::clock::behaviour()), None);
}

#[test]
fn irrelevant_signals_leave_the_idle_scheduler_idle() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = HarnessClock::install(directory.path());
    let mut following = Following::new(seeddesk_core::clock::behaviour());
    following.asked(seeddesk_core::clock::behaviour());
    following.answered();
    for message in [
        changed(
            ADAPTER,
            BLUETOOTH_ADAPTER_INTERFACE,
            "Discovering",
            Value::Bool(true),
        ),
        added(DEVICE, "org.bluez.Other1"),
        removed(DEVICE, "org.bluez.Other1"),
        owner_changed("org.example.Other", "", ":1.99"),
        signal(DEVICE, PROPERTIES_INTERFACE, "PropertiesChanged", vec![]),
    ] {
        observe(&mut following, &message);
        clock.advance(REFRESH_INTERVAL);
        assert!(!following.due(seeddesk_core::clock::behaviour()));
        assert_eq!(following.next(seeddesk_core::clock::behaviour()), None);
    }
}
