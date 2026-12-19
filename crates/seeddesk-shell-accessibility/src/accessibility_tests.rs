use super::*;

fn call(interface: &str, member: &str, body: Vec<Value>) -> Message {
    let mut call = Message::call(NAME, PATH, interface, member).with_body(body);
    call.serial = 31;
    call.sender = Some(":1.12".into());
    call
}

#[test]
fn discovery_is_fixed_to_the_accessibility_launcher_and_standard_status() {
    let accepted = call(NAME, "GetAddress", vec![]);
    assert!(permitted(&accepted));
    for property in ["IsEnabled", "ScreenReaderEnabled"] {
        assert!(permitted(&call(
            PROPERTIES,
            "Get",
            vec![Value::Str(STATUS.into()), Value::Str(property.into())]
        )));
        assert!(permitted(&call(
            PROPERTIES,
            "Set",
            vec![
                Value::Str(STATUS.into()),
                Value::Str(property.into()),
                Value::Variant(Box::new(Value::Bool(true)))
            ]
        )));
    }
    assert!(permitted(&call(
        PROPERTIES,
        "GetAll",
        vec![Value::Str(STATUS.into())]
    )));
    for changed in [
        Message::call(NAME, "/another/object", NAME, "GetAddress"),
        call("org.freedesktop.secrets", "GetAddress", vec![]),
        call(NAME, "LaunchAnything", vec![]),
        call(
            PROPERTIES,
            "Get",
            vec![
                Value::Str(STATUS.into()),
                Value::Str("OtherProperty".into()),
            ],
        ),
        call(
            PROPERTIES,
            "Set",
            vec![
                Value::Str(STATUS.into()),
                Value::Str("IsEnabled".into()),
                Value::Variant(Box::new(Value::Str("true".into()))),
            ],
        ),
    ] {
        assert!(!permitted(&changed));
    }
}

#[test]
fn answers_and_errors_return_to_the_original_private_caller() {
    let original = call(NAME, "GetAddress", vec![]);
    let (out, caller) = outbound(original.clone());
    assert_eq!(out.destination.as_deref(), Some(NAME));
    assert_eq!(out.sender, None);
    assert_eq!(out.serial, 0);
    for response in [
        Message::reply_to(
            &out,
            vec![Value::Str("unix:path=/fixture/accessibility".into())],
        ),
        Message::error_to(
            &out,
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "no launcher",
        ),
    ] {
        let returned = inbound(response.clone(), caller.clone());
        assert_eq!(returned.kind, response.kind);
        assert_eq!(returned.body, response.body);
        assert_eq!(returned.error_name, response.error_name);
        assert_eq!(returned.reply_serial, Some(31));
        assert_eq!(returned.destination, original.sender);
        assert_eq!(returned.sender, None);
    }
}

#[test]
fn publication_tracks_the_active_generation_and_removes_a_stale_override() {
    let root = tempfile::tempdir().unwrap();
    let services = root.path().join("services");
    fs::create_dir(&services).unwrap();
    let login = root.path().join("login");
    seeddesk_atomic_file::write(&login, []).unwrap();
    publish_for(root.path(), &services, &login).unwrap();
    let service = services.join(format!("{NAME}.service"));
    assert_eq!(
        fs::read_to_string(&service).unwrap(),
        format!(
            "[D-BUS Service]\nName={NAME}\nExec={} {ARGUMENT}\n",
            root.path().join(EXECUTABLE).display()
        )
    );
    assert_eq!(
        fs::read_link(root.path().join(EXECUTABLE)).unwrap(),
        PathBuf::from(format!("/proc/{}/exe", std::process::id()))
    );
    fs::remove_file(login.clone()).unwrap();
    publish_for(root.path(), &services, &login).unwrap();
    assert!(!service.exists());
}

fn owner_change(old: &str, new: &str) -> Message {
    let mut message = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
        Value::Str(NAME.into()),
        Value::Str(old.into()),
        Value::Str(new.into()),
    ]);
    message.sender = Some(BUS_SERVICE.into());
    message
}

fn status_value(property: &str, enabled: bool) -> Value {
    Value::DictEntry(
        Box::new(Value::Str(property.into())),
        Box::new(Value::Variant(Box::new(Value::Bool(enabled)))),
    )
}

#[test]
fn live_status_changes_are_authenticated_and_keep_only_accessibility_flags() {
    let mut relay = StatusRelay::default();
    assert!(relay.owner_message(&owner_change("", ":1.41")));
    for enabled in [false, true, false] {
        let mut message = status_signal(
            vec![
                status_value("IsEnabled", enabled),
                status_value("ScreenReaderEnabled", enabled),
                Value::DictEntry(
                    Box::new(Value::Str("OtherProperty".into())),
                    Box::new(Value::Variant(Box::new(Value::Str("private".into())))),
                ),
            ],
            Vec::new(),
        );
        message.sender = Some(":1.41".into());
        let forwarded = relay
            .changed(&message)
            .expect("the live transition reaches the private bus");
        assert_eq!(
            forwarded.body,
            status_signal(
                vec![
                    status_value("IsEnabled", enabled),
                    status_value("ScreenReaderEnabled", enabled)
                ],
                Vec::new()
            )
            .body
        );
        assert_eq!(forwarded.sender, None);
        assert_eq!(forwarded.destination, None);
        for sender in [None, Some(":1.42".into()), Some(NAME.into())] {
            message.sender = sender;
            assert!(relay.changed(&message).is_none());
        }
    }
}

#[test]
fn launcher_replacement_retires_old_signals_and_pending_status_reads() {
    let mut relay = StatusRelay {
        query: Some(7),
        ..StatusRelay::default()
    };
    let query = Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner");
    let mut initial = Message::reply_to(&query, vec![Value::Str(":1.41".into())]);
    initial.reply_serial = Some(7);
    initial.sender = Some(BUS_SERVICE.into());
    assert!(relay.owner_message(&initial));
    relay.refresh = Some((9, ":1.41".into()));
    let mut forged = owner_change(":1.41", ":1.42");
    forged.sender = Some(":1.99".into());
    assert!(!relay.owner_message(&forged));
    assert!(relay.owner_message(&owner_change(":1.41", ":1.42")));
    assert!(relay.refresh.is_none());
    let mut signal = status_signal(vec![status_value("IsEnabled", true)], Vec::new());
    signal.sender = Some(":1.41".into());
    assert!(relay.changed(&signal).is_none());
    signal.sender = Some(":1.42".into());
    assert!(relay.changed(&signal).is_some());
    assert!(relay.owner_message(&owner_change(":1.42", "")));
    assert!(relay.changed(&signal).is_none());
}

#[test]
fn status_bootstrap_cannot_overwrite_a_later_live_transition() {
    let mut relay = StatusRelay {
        owner: Some(":1.41".into()),
        refresh: Some((8, ":1.41".into())),
        ..StatusRelay::default()
    };
    let mut read = Message::reply_to(
        &Message::call(NAME, PATH, PROPERTIES, "GetAll"),
        vec![Value::Array {
            element: "{sv}".into(),
            items: vec![
                status_value("IsEnabled", false),
                status_value("ScreenReaderEnabled", false),
            ],
        }],
    );
    read.reply_serial = Some(8);
    read.sender = Some(":1.41".into());
    assert!(relay.refreshed(&read).is_some());
    relay.refresh = Some((8, ":1.41".into()));
    let mut changed = status_signal(vec![status_value("ScreenReaderEnabled", true)], Vec::new());
    changed.sender = Some(":1.41".into());
    assert!(relay.changed(&changed).is_some());
    assert!(
        relay.refreshed(&read).is_none(),
        "an older query is never a new false transition"
    );
    changed.body[1] = Value::Array {
        element: "{sv}".into(),
        items: vec![
            status_value("IsEnabled", true),
            status_value("IsEnabled", false),
        ],
    };
    assert!(
        relay.changed(&changed).is_none(),
        "ambiguous properties are refused"
    );
    changed.body[1] = Value::Array {
        element: "{sv}".into(),
        items: vec![Value::DictEntry(
            Box::new(Value::Str("IsEnabled".into())),
            Box::new(Value::Variant(Box::new(Value::Str("true".into())))),
        )],
    };
    assert!(
        relay.changed(&changed).is_none(),
        "flags have boolean values only"
    );
}
