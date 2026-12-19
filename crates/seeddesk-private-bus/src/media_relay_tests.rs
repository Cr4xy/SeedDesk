use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    inode: u64,
    guid: String,
    owner: String,
    pid: u32,
    birth: u64,
}

fn source() -> Source {
    Source {
        inode: 10,
        guid: "1234567890abcdef1234567890abcdef".into(),
        owner: ":1.7".into(),
        pid: 100,
        birth: 200,
    }
}

fn player() -> Player<Source> {
    Player::new(
        source(),
        ":1.7".into(),
        "org.mpris.MediaPlayer2.vlc",
        uuid::Uuid::from_u128(1),
        ":1.50".into(),
    )
    .unwrap()
}

fn call(player: &Player<Source>, interface: &str, member: &str, body: Vec<Value>) -> Message {
    let mut call = Message::call(player.alias(), PATH, interface, member).with_body(body);
    call.serial = 4;
    call.sender = Some(":1.60".into());
    call
}

fn forwarded(player: &Player<Source>, call: &Message) -> Forward {
    match player.plan(&source(), call).unwrap() {
        Dispatch::Forward(forward) => *forward,
        Dispatch::Reply(reply) => panic!("expected a source call, got {reply:?}"),
    }
}

fn refused(player: &Player<Source>, call: &Message) -> Message {
    let Dispatch::Reply(reply) = player.plan(&source(), call).unwrap() else {
        panic!("an unexposed operation must not be sent to the source");
    };
    assert_eq!(reply.kind, MessageKind::Error);
    reply
}

fn reply(body: Vec<Value>) -> Message {
    let mut original = Message::call(":1.7", PATH, PLAYER, "Play");
    original.serial = 42;
    let mut reply = Message::reply_to(&original, body);
    reply.sender = Some(":1.7".into());
    reply
}

fn dictionary(properties: Vec<(&str, Value)>) -> Value {
    Value::Array {
        element: "{sv}".into(),
        items: properties
            .into_iter()
            .map(|(name, value)| {
                Value::DictEntry(
                    Box::new(Value::Str(name.into())),
                    Box::new(Value::Variant(Box::new(value))),
                )
            })
            .collect(),
    }
}

#[test]
fn aliases_preserve_source_labels_without_reentering_discovery_or_colliding() {
    let service = "org.mpris.MediaPlayer2.vlc.instance_one";
    let first = alias(service, uuid::Uuid::from_u128(1)).unwrap();
    let second = alias(service, uuid::Uuid::from_u128(2)).unwrap();
    assert_ne!(first, second);
    assert!(first.contains("vlc.instance_one"));
    assert!(first.starts_with(ALIAS_PREFIX));
    assert!(!source_name(&first));
    assert!(source_name(service));
    assert!(!source_name("org.example.private"));
    assert!(!source_name("org.mpris.MediaPlayer2."));
    assert!(!source_name("org.mpris.MediaPlayer2.9invalid"));
    let long = format!("{NAME_PREFIX}{}", "x".repeat(255 - NAME_PREFIX.len()));
    let name = alias(&long, uuid::Uuid::from_u128(1)).unwrap();
    assert!(name.len() <= 255 && name.ends_with("00000000000000000000000000000001"));
}

#[test]
fn declared_media_calls_target_only_the_captured_owner_and_keep_track_identity() {
    let player = player();
    for (method, body) in [
        ("Play", vec![]),
        ("Pause", vec![]),
        ("PlayPause", vec![]),
        ("Stop", vec![]),
        ("Next", vec![]),
        ("Previous", vec![]),
        ("Seek", vec![Value::Int64(-4)]),
        (
            "SetPosition",
            vec![Value::ObjectPath("/track/current".into()), Value::Int64(50)],
        ),
    ] {
        let original = call(&player, PLAYER, method, body.clone());
        let forward = forwarded(&player, &original);
        assert_eq!(forward.request().destination.as_deref(), Some(":1.7"));
        assert_eq!(forward.request().path.as_deref(), Some(PATH));
        assert_eq!(forward.request().member.as_deref(), Some(method));
        assert_eq!(forward.request().body, body);
        assert_eq!(forward.caller(), ":1.60");
        assert!(forward.expects_reply());
        assert_eq!(forward.unavailable().reply_serial, Some(4));
        let answered = player
            .finish(&source(), forward, 42, &reply(vec![]))
            .unwrap();
        assert_eq!(answered.reply_serial, Some(4));
        assert_eq!(answered.destination.as_deref(), Some(":1.60"));
    }
    for (interface, member, body) in [
        (ROOT, "Quit", vec![]),
        (ROOT, "Raise", vec![]),
        (
            PLAYER,
            "OpenUri",
            vec![Value::Str("file:///private".into())],
        ),
        ("org.example.Private", "Run", vec![]),
        (
            PLAYER,
            "SetPosition",
            vec![Value::Str("/track/current".into()), Value::Int64(50)],
        ),
        (
            PLAYER,
            "SetPosition",
            vec![Value::ObjectPath("/bad//track".into()), Value::Int64(50)],
        ),
        (PLAYER, "Seek", vec![Value::Int32(1)]),
    ] {
        let _ = refused(&player, &call(&player, interface, member, body));
    }
}

#[test]
fn property_access_preserves_standard_types_and_exposes_only_supported_capabilities() {
    let player = player();
    for (name, value) in [
        ("LoopStatus", Value::Str("Track".into())),
        ("Rate", Value::Double(1.5)),
        ("Shuffle", Value::Bool(true)),
        ("Volume", Value::Double(0.5)),
    ] {
        let body = vec![
            Value::Str(PLAYER.into()),
            Value::Str(name.into()),
            Value::Variant(Box::new(value)),
        ];
        let forward = forwarded(
            &player,
            &call(&player, PROPERTIES_INTERFACE, "Set", body.clone()),
        );
        assert_eq!(forward.request().body, body);
    }
    for (name, value) in [
        ("PlaybackStatus", Value::Str("Playing".into())),
        ("Volume", Value::Uint32(50)),
        ("LoopStatus", Value::Str("random".into())),
    ] {
        let reply = refused(
            &player,
            &call(
                &player,
                PROPERTIES_INTERFACE,
                "Set",
                vec![
                    Value::Str(PLAYER.into()),
                    Value::Str(name.into()),
                    Value::Variant(Box::new(value)),
                ],
            ),
        );
        assert_eq!(
            reply.error_name.as_deref(),
            Some(if name == "PlaybackStatus" {
                "org.freedesktop.DBus.Error.PropertyReadOnly"
            } else {
                "org.freedesktop.DBus.Error.InvalidArgs"
            })
        );
    }
    let missing = refused(
        &player,
        &call(
            &player,
            PROPERTIES_INTERFACE,
            "Get",
            vec![Value::Str(PLAYER.into()), Value::Str("Private".into())],
        ),
    );
    assert_eq!(
        missing.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.UnknownProperty")
    );
    let Dispatch::Reply(capability) = player
        .plan(
            &source(),
            &call(
                &player,
                PROPERTIES_INTERFACE,
                "Get",
                vec![Value::Str(ROOT.into()), Value::Str("CanQuit".into())],
            ),
        )
        .unwrap()
    else {
        panic!("unsupported capabilities are local")
    };
    assert_eq!(
        capability.body,
        vec![Value::Variant(Box::new(Value::Bool(false)))]
    );
    let original = call(
        &player,
        PROPERTIES_INTERFACE,
        "GetAll",
        vec![Value::Str(ROOT.into())],
    );
    let forward = forwarded(&player, &original);
    let answer = player
        .finish(
            &source(),
            forward,
            42,
            &reply(vec![dictionary(vec![
                ("Identity", Value::Str("VLC".into())),
                ("CanQuit", Value::Bool(true)),
                ("HasTrackList", Value::Bool(true)),
                ("Fullscreen", Value::Bool(true)),
                ("CanSetFullscreen", Value::Bool(true)),
                ("VendorPrivate", Value::Str("hidden".into())),
            ])]),
        )
        .unwrap();
    let fields = answer.body[0].as_array().unwrap();
    assert!(fields.contains(&Value::DictEntry(
        Box::new(Value::Str("CanQuit".into())),
        Box::new(Value::Variant(Box::new(Value::Bool(false))))
    )));
    assert!(fields.contains(&Value::DictEntry(
        Box::new(Value::Str("Fullscreen".into())),
        Box::new(Value::Variant(Box::new(Value::Bool(true))))
    )));
    assert!(fields.contains(&Value::DictEntry(
        Box::new(Value::Str("CanSetFullscreen".into())),
        Box::new(Value::Variant(Box::new(Value::Bool(false))))
    )));
    assert!(!format!("{fields:?}").contains("VendorPrivate"));
    let original = call(
        &player,
        PROPERTIES_INTERFACE,
        "Get",
        vec![Value::Str(ROOT.into()), Value::Str("Fullscreen".into())],
    );
    let answer = player
        .finish(
            &source(),
            forwarded(&player, &original),
            42,
            &reply(vec![Value::Variant(Box::new(Value::Bool(true)))]),
        )
        .unwrap();
    assert_eq!(
        answer.body,
        vec![Value::Variant(Box::new(Value::Bool(true)))]
    );
    let denied = refused(
        &player,
        &call(
            &player,
            PROPERTIES_INTERFACE,
            "Set",
            vec![
                Value::Str(ROOT.into()),
                Value::Str("Fullscreen".into()),
                Value::Variant(Box::new(Value::Bool(false))),
            ],
        ),
    );
    assert_eq!(
        denied.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.PropertyReadOnly")
    );
    let original = call(
        &player,
        PROPERTIES_INTERFACE,
        "Get",
        vec![Value::Str(PLAYER.into()), Value::Str("Position".into())],
    );
    assert!(player
        .finish(
            &source(),
            forwarded(&player, &original),
            42,
            &reply(vec![Value::Variant(Box::new(Value::Uint64(50)))])
        )
        .is_err());
}

#[test]
fn source_changes_revoke_calls_completions_and_signals_before_replacement() {
    let player = player();
    let original = call(&player, PLAYER, "Play", vec![]);
    let mut signal = Message::signal(PATH, PLAYER, "Seeked").with_body(vec![Value::Int64(1)]);
    signal.sender = Some(":1.7".into());
    for part in 0..5 {
        let mut changed = source();
        match part {
            0 => changed.inode += 1,
            1 => changed.guid = "fedcba0987654321fedcba0987654321".into(),
            2 => changed.owner = ":1.8".into(),
            3 => changed.pid += 1,
            4 => changed.birth += 1,
            _ => unreachable!(),
        }
        assert!(player.plan(&changed, &original).is_err());
        assert!(player
            .finish(&changed, forwarded(&player, &original), 42, &reply(vec![]))
            .is_err());
        assert!(player.signal(&changed, &signal).is_err());
    }
}

#[test]
fn signals_keep_separate_player_owners_and_filter_unexposed_property_data() {
    let player = player();
    let mut signal =
        Message::signal(PATH, PROPERTIES_INTERFACE, "PropertiesChanged").with_body(vec![
            Value::Str(PLAYER.into()),
            dictionary(vec![
                ("PlaybackStatus", Value::Str("Paused".into())),
                ("VendorPrivate", Value::Str("hidden".into())),
            ]),
            Value::strings(vec!["Metadata".into(), "VendorPrivate".into()]),
        ]);
    signal.sender = Some(":1.7".into());
    let exported = player.signal(&source(), &signal).unwrap().unwrap();
    assert!(exported.sender.is_none() && exported.destination.is_none());
    assert_eq!(exported.body[2], Value::strings(vec!["Metadata".into()]));
    assert!(!format!("{:?}", exported.body).contains("VendorPrivate"));
    signal.sender = Some(":1.8".into());
    assert!(player.signal(&source(), &signal).is_err());
    signal.sender = Some(":1.7".into());
    signal.path = Some("/private".into());
    assert!(player.signal(&source(), &signal).unwrap().is_none());
    signal.path = Some(PATH.into());
    signal.body[0] = Value::Str("org.mpris.MediaPlayer2.TrackList".into());
    assert!(player.signal(&source(), &signal).unwrap().is_none());
    signal.body = vec![
        Value::Str(ROOT.into()),
        dictionary(vec![
            ("Fullscreen", Value::Bool(true)),
            ("CanSetFullscreen", Value::Bool(true)),
        ]),
        Value::strings(Vec::new()),
    ];
    let exported = player.signal(&source(), &signal).unwrap().unwrap();
    assert_eq!(
        exported.body[1],
        dictionary(vec![("Fullscreen", Value::Bool(true))])
    );
    signal.body[1] = dictionary(vec![]);
    signal.body[2] = Value::strings(vec!["Fullscreen".into(), "CanSetFullscreen".into()]);
    let exported = player.signal(&source(), &signal).unwrap().unwrap();
    assert_eq!(exported.body[2], Value::strings(vec!["Fullscreen".into()]));
}

#[test]
fn replies_preserve_source_errors_and_reject_foreign_serials_owners_and_descriptors() {
    let player = player();
    let original = call(&player, PLAYER, "Play", vec![]);
    let mut source_error = reply(vec![Value::Str("Cannot play this track".into())]);
    source_error.kind = MessageKind::Error;
    source_error.error_name = Some("org.mpris.MediaPlayer2.Player.Error.Failed".into());
    let answer = player
        .finish(&source(), forwarded(&player, &original), 42, &source_error)
        .unwrap();
    assert_eq!(answer.error_name, source_error.error_name);
    assert_eq!(answer.body, source_error.body);
    source_error.sender = Some(BUS_SERVICE.into());
    assert!(player
        .finish(&source(), forwarded(&player, &original), 42, &source_error)
        .is_ok());
    source_error.body.clear();
    let empty_error = player
        .finish(&source(), forwarded(&player, &original), 42, &source_error)
        .unwrap();
    assert!(empty_error.body.is_empty());
    let other = Player::new(
        source(),
        ":1.7".into(),
        "org.mpris.MediaPlayer2.vlc",
        uuid::Uuid::from_u128(2),
        ":1.51".into(),
    )
    .unwrap();
    assert!(other
        .finish(&source(), forwarded(&player, &original), 42, &reply(vec![]))
        .is_err());
    let mut foreign = reply(vec![]);
    foreign.sender = Some(":1.8".into());
    assert!(player
        .finish(&source(), forwarded(&player, &original), 42, &foreign)
        .is_err());
    foreign.sender = Some(":1.7".into());
    assert!(player
        .finish(&source(), forwarded(&player, &original), 43, &foreign)
        .is_err());
    let mut descriptor_call = original.clone();
    let _ = descriptor_call
        .attach_unix_fd(tempfile::tempfile().unwrap().into())
        .unwrap();
    let denied = refused(&player, &descriptor_call);
    assert_eq!(
        denied.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.InvalidArgs")
    );
    let mut hidden = reply(vec![Value::Variant(Box::new(Value::UnixFd(0)))]);
    hidden.kind = MessageKind::MethodReturn;
    assert!(player
        .finish(&source(), forwarded(&player, &original), 42, &hidden)
        .is_err());
}

#[test]
fn local_introspection_lists_only_declared_media_operations_and_properties() {
    let player = player();
    let Dispatch::Reply(reply) = player
        .plan(
            &source(),
            &call(&player, INTROSPECTABLE_INTERFACE, "Introspect", vec![]),
        )
        .unwrap()
    else {
        panic!("introspection is local")
    };
    let xml = reply.body[0].as_str().unwrap();
    assert!(
        xml.contains("method name=\"SetPosition\"")
            && xml.contains("property name=\"Metadata\" type=\"a{sv}\"")
    );
    assert!(!xml.contains("method name=\"Quit\"") && !xml.contains("method name=\"OpenUri\""));
    assert!(xml.contains("property name=\"Fullscreen\" type=\"b\" access=\"read\""));
    let unknown = refused(
        &player,
        &call(&player, PEER_INTERFACE, "GetMachineId", vec![]),
    );
    assert_eq!(
        unknown.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.UnknownMethod")
    );
    let malformed = refused(
        &player,
        &call(
            &player,
            PROPERTIES_INTERFACE,
            "Set",
            vec![Value::Str(PLAYER.into()), Value::Str("Position".into())],
        ),
    );
    assert_eq!(
        malformed.error_name.as_deref(),
        Some("org.freedesktop.DBus.Error.InvalidArgs")
    );
}
