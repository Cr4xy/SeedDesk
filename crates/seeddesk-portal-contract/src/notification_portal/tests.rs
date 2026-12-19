use super::*;
use std::{io::Write, os::unix::net::UnixStream};

fn dictionary(entries: Vec<(&str, Value)>) -> Value {
    Value::Array {
        element: "{sv}".into(),
        items: entries
            .into_iter()
            .map(|(key, value)| {
                Value::DictEntry(
                    Box::new(Value::Str(key.into())),
                    Box::new(Value::Variant(Box::new(value))),
                )
            })
            .collect(),
    }
}

fn add(id: &str, properties: Vec<(&str, Value)>) -> Message {
    Message::call(
        "org.freedesktop.portal.Desktop",
        PATH,
        INTERFACE,
        "AddNotification",
    )
    .with_body(vec![Value::Str(id.into()), dictionary(properties)])
}

fn remove(id: &str) -> Message {
    Message::call(
        "org.freedesktop.portal.Desktop",
        PATH,
        INTERFACE,
        "RemoveNotification",
    )
    .with_body(vec![Value::Str(id.into())])
}

fn serialized_icon(kind: &str, value: Value) -> Value {
    Value::Struct(vec![
        Value::Str(kind.into()),
        Value::Variant(Box::new(value)),
    ])
}

fn buttons(count: usize) -> Value {
    Value::Array {
        element: "a{sv}".into(),
        items: (0..count)
            .map(|index| {
                dictionary(vec![
                    ("label", Value::Str(format!("Button {index}"))),
                    ("action", Value::Str(format!("app.button-{index}"))),
                ])
            })
            .collect(),
    }
}

#[test]
fn glib_serialization_preserves_application_actions_and_typed_targets() {
    // GLib's GNotification serializes each property behind exactly one variant;
    // serialized GIcon adds its own (s,v), and buttons are aa{sv}.
    let target = Value::Struct(vec![Value::Int32(-7), Value::Str("page/Δ".into())]);
    let call = add(
        "opaque-1",
        vec![
            ("title", Value::Str(" Title\n".into())),
            ("body", Value::Str("body\ttext".into())),
            ("priority", Value::Str("urgent".into())),
            ("default-action", Value::Str("app.open-page".into())),
            ("default-action-target", target.clone()),
            (
                "icon",
                serialized_icon(
                    "themed",
                    Value::strings(vec!["mail-unread-symbolic".into(), "mail-unread".into()]),
                ),
            ),
            (
                "buttons",
                Value::Array {
                    element: "a{sv}".into(),
                    items: vec![dictionary(vec![
                        ("label", Value::Str("Reply".into())),
                        ("action", Value::Str("app.reply".into())),
                        ("target", Value::Uint64(u64::MAX)),
                    ])],
                },
            ),
        ],
    );
    let bytes = call.encode(7).unwrap();
    let (mut writer, reader) = UnixStream::pair().unwrap();
    let mut connection = dbus::Connection::from_peer(reader).unwrap();
    writer.write_all(&bytes).unwrap();
    let mut received = connection.receive().unwrap();
    assert_eq!(received.len(), 1);
    let decoded = received.remove(0);
    assert_eq!(decoded.serial, 7);
    assert_eq!(decoded.body, call.body);
    assert!(connection.receive().unwrap().is_empty());
    let parsed = parse_add(&decoded, 0).unwrap();
    assert_eq!(parsed.presentation().title(), "Title");
    assert_eq!(parsed.presentation().body(), "body text");
    assert_eq!(parsed.presentation().priority(), Priority::Urgent);
    let action = parsed.actions().default_action().unwrap();
    assert_eq!(action.name(), "app.open-page");
    assert_eq!(action.target().unwrap().to_value().unwrap(), target);
    let button = &parsed.actions().buttons()[0];
    assert_eq!(button.label(), "Reply");
    assert_eq!(button.action().name(), "app.reply");
    assert_eq!(
        button.action().target().unwrap().to_value().unwrap(),
        Value::Uint64(u64::MAX)
    );
    assert_eq!(
        parsed.presentation().icon(),
        Some(&PortalIcon::Themed(vec![
            "mail-unread-symbolic".into(),
            "mail-unread".into()
        ]))
    );
    let saved = serde_json::to_vec(&parsed).unwrap();
    assert_eq!(
        serde_json::from_slice::<Notification>(&saved).unwrap(),
        parsed
    );
}

#[test]
fn identifiers_are_opaque_and_limited_by_utf8_bytes() {
    for id in [
        "",
        "01",
        "1",
        "A/B:C.d",
        "a/b:c.d",
        "通知/é",
        "通知/e\u{301}",
        " leading ",
        "line\nseparator",
    ] {
        assert_eq!(parse_add(&add(id, vec![]), 0).unwrap().id(), id);
        assert_eq!(parse_remove(&remove(id), 0).unwrap(), id);
    }
    let at_limit = "é".repeat(MAX_ID_BYTES / 2);
    assert!(parse_add(&add(&at_limit, vec![]), 0).is_ok());
    assert!(parse_remove(&remove(&at_limit), 0).is_ok());
    let too_long = format!("{at_limit}x");
    assert!(parse_add(&add(&too_long, vec![]), 0).is_err());
    assert!(parse_remove(&remove(&too_long), 0).is_err());
    assert!(parse_add(&add("bad\0id", vec![]), 0).is_err());
}

#[test]
fn absent_default_and_literal_default_remain_distinct_from_buttons() {
    let parsed = parse_add(&add("a", vec![("buttons", buttons(4))]), 0).unwrap();
    assert!(parsed.actions().default_action().is_none());
    assert_eq!(parsed.actions().buttons().len(), 4);
    let parsed = parse_add(
        &add(
            "a",
            vec![
                ("default-action", Value::Str("default".into())),
                ("buttons", buttons(4)),
            ],
        ),
        0,
    )
    .unwrap();
    assert_eq!(parsed.actions().default_action().unwrap().name(), "default");
    assert!(parsed
        .actions()
        .default_action()
        .unwrap()
        .target()
        .is_none());
    assert_eq!(parsed.actions().buttons().len(), 4);
    assert!(parse_add(&add("a", vec![("buttons", buttons(5))]), 0).is_err());
    assert!(parse_add(
        &add("a", vec![("default-action-target", Value::Int32(1))]),
        0
    )
    .is_err());
}

#[test]
fn malformed_dictionaries_types_duplicates_and_method_shapes_are_rejected() {
    let mut invalid = vec![
        add(
            "a",
            vec![
                ("title", Value::Str("x".into())),
                ("title", Value::Str("y".into())),
            ],
        ),
        add(
            "a",
            vec![
                ("unknown", Value::Bool(true)),
                ("unknown", Value::Bool(false)),
            ],
        ),
        add("a", vec![("title", Value::Uint32(1))]),
        add("a", vec![("body", Value::ObjectPath("/".into()))]),
        add("a", vec![("priority", Value::Byte(2))]),
        add("a", vec![("priority", Value::Str("critical".into()))]),
        add(
            "a",
            vec![(
                "default-action",
                Value::Variant(Box::new(Value::Str("app.open".into()))),
            )],
        ),
        add(
            "a",
            vec![(
                "buttons",
                Value::Array {
                    element: "v".into(),
                    items: vec![],
                },
            )],
        ),
        add(
            "a",
            vec![(
                "buttons",
                Value::Array {
                    element: "a{sv}".into(),
                    items: vec![dictionary(vec![
                        ("label", Value::Str("x".into())),
                        ("label", Value::Str("y".into())),
                        ("action", Value::Str("app.x".into())),
                    ])],
                },
            )],
        ),
        add(
            "a",
            vec![(
                "buttons",
                Value::Array {
                    element: "a{sv}".into(),
                    items: vec![dictionary(vec![("label", Value::Str("x".into()))])],
                },
            )],
        ),
        add(
            "a",
            vec![(
                "future",
                Value::Array {
                    element: "s".into(),
                    items: vec![Value::Uint32(1)],
                },
            )],
        ),
    ];
    for label in ["", " \n\t "] {
        invalid.push(add(
            "a",
            vec![(
                "buttons",
                Value::Array {
                    element: "a{sv}".into(),
                    items: vec![dictionary(vec![
                        ("label", Value::Str(label.into())),
                        ("action", Value::Str("app.open".into())),
                    ])],
                },
            )],
        ));
    }
    let mut no_variant = add("a", vec![]);
    no_variant.body[1] = Value::Array {
        element: "{sv}".into(),
        items: vec![Value::DictEntry(
            Box::new(Value::Str("title".into())),
            Box::new(Value::Str("x".into())),
        )],
    };
    invalid.push(no_variant);
    let mut wrong_dictionary_type = add("a", vec![]);
    wrong_dictionary_type.body[1] = Value::Array {
        element: "{ss}".into(),
        items: vec![],
    };
    invalid.push(wrong_dictionary_type);
    let mut extra = add("a", vec![]);
    extra.body.push(Value::Uint32(0));
    invalid.push(extra);
    let mut wrong_method = add("a", vec![]);
    wrong_method.member = Some("AddNotification2".into());
    invalid.push(wrong_method);
    let mut signal = add("a", vec![]);
    signal.kind = MessageKind::Signal;
    invalid.push(signal);
    for call in invalid {
        assert!(parse_add(&call, 0).is_err());
    }
    assert!(parse_remove(&add("a", vec![]), 0).is_err());
    let mut extra_remove = remove("a");
    extra_remove.body.push(Value::Uint32(1));
    assert!(parse_remove(&extra_remove, 0).is_err());
}

#[test]
fn ignored_properties_still_obey_message_budgets_and_fd_rejection() {
    let parsed = parse_add(
        &add(
            "a",
            vec![("future", dictionary(vec![("nested", Value::Bool(true))]))],
        ),
        0,
    )
    .unwrap();
    assert_eq!(parsed.presentation().title(), "");
    assert_eq!(parsed.presentation().body(), "");
    assert_eq!(parsed.presentation().priority(), Priority::Normal);
    assert!(parse_add(
        &add(
            "a",
            vec![("future", Value::Str("x".repeat(MAX_STRING_BYTES + 1)))]
        ),
        0
    )
    .is_err());
    assert!(parse_add(
        &add("a", vec![("future", Value::Bytes(vec![0; MAX_BODY_BYTES]))]),
        0
    )
    .is_err());
    let mut nested = Value::Bool(true);
    for _ in 0..MAX_DEPTH {
        nested = Value::Variant(Box::new(nested));
    }
    assert!(parse_add(&add("a", vec![("future", nested)]), 0).is_err());
    assert!(parse_add(
        &add(
            "a",
            vec![(
                "future",
                Value::Array {
                    element: "b".into(),
                    items: vec![Value::Bool(true); MAX_VALUES]
                }
            )]
        ),
        0
    )
    .is_err());
    for call in [
        add("a", vec![("future", Value::UnixFd(0))]),
        add(
            "a",
            vec![
                ("default-action", Value::Str("app.fd".into())),
                ("default-action-target", Value::UnixFd(0)),
            ],
        ),
        add(
            "a",
            vec![("icon", serialized_icon("file", Value::UnixFd(0)))],
        ),
    ] {
        assert!(parse_add(&call, 0).is_err());
    }
    // The adapter passes the transport's actual table length, including unused
    // descriptors. No descriptor table access or duplication happens here.
    assert!(parse_add(&add("a", vec![]), 1).is_err());
    assert!(parse_remove(&remove("a"), 1).is_err());
    // This fits the whole-message budget but not the independent typed-target
    // budget enforced by the shared codec (including representation overhead).
    assert!(parse_add(
        &add(
            "a",
            vec![
                ("default-action", Value::Str("app.open".into())),
                ("default-action-target", Value::Bytes(vec![0; 16 * 1024])),
            ]
        ),
        0
    )
    .is_err());

    // Every target fits independently. The combined normalized notification
    // must still leave room for the native relay's authenticated route.
    let target = Value::Bytes(vec![255; 3500]);
    let combined = |count| {
        add(
            "aggregate",
            vec![
                ("default-action", Value::Str("app.open".into())),
                ("default-action-target", target.clone()),
                (
                    "buttons",
                    Value::Array {
                        element: "a{sv}".into(),
                        items: (0..count)
                            .map(|_| {
                                dictionary(vec![
                                    ("label", Value::Str("Open".into())),
                                    ("action", Value::Str("app.open".into())),
                                    ("target", target.clone()),
                                ])
                            })
                            .collect(),
                    },
                ),
            ],
        )
    };
    let accepted = parse_add(&combined(2), 0).unwrap();
    assert!(parse_add(&combined(3), 0).is_err());
    let mut retained = serde_json::to_value(accepted).unwrap();
    let buttons = retained["actions"]["buttons"].as_array_mut().unwrap();
    buttons.push(buttons[0].clone());
    assert!(serde_json::from_value::<Notification>(retained).is_err());
}

#[test]
fn text_action_and_property_limits_are_independent_and_character_bounded() {
    let full = add(
        "a",
        vec![
            ("title", Value::Str("界".repeat(MAX_TITLE_CHARS))),
            ("body", Value::Str("界".repeat(MAX_BODY_CHARS))),
            ("default-action", Value::Str("a".repeat(MAX_ACTION_CHARS))),
            (
                "buttons",
                Value::Array {
                    element: "a{sv}".into(),
                    items: vec![dictionary(vec![
                        ("label", Value::Str("界".repeat(MAX_ACTION_CHARS))),
                        ("action", Value::Str("app.x".into())),
                    ])],
                },
            ),
        ],
    );
    assert!(parse_add(&full, 0).is_ok());
    for (name, expected) in [
        ("low", Priority::Low),
        ("normal", Priority::Normal),
        ("high", Priority::High),
        ("urgent", Priority::Urgent),
    ] {
        assert_eq!(
            parse_add(&add("a", vec![("priority", Value::Str(name.into()))]), 0)
                .unwrap()
                .presentation()
                .priority(),
            expected
        );
    }
    for (key, max) in [
        ("title", MAX_TITLE_CHARS),
        ("body", MAX_BODY_CHARS),
        ("default-action", MAX_ACTION_CHARS),
    ] {
        assert!(parse_add(&add("a", vec![(key, Value::Str("界".repeat(max + 1)))]), 0).is_err());
    }
    for action in ["", "app.open\n", "app.open\0"] {
        assert!(parse_add(
            &add("a", vec![("default-action", Value::Str(action.into()))]),
            0
        )
        .is_err());
    }
    assert!(parse_add(
        &add(
            "a",
            vec![(
                "buttons",
                Value::Array {
                    element: "a{sv}".into(),
                    items: vec![dictionary(vec![
                        ("label", Value::Str("界".repeat(MAX_ACTION_CHARS + 1))),
                        ("action", Value::Str("app.open".into())),
                    ])],
                }
            )]
        ),
        0
    )
    .is_err());
    assert!(parse_add(&add("a", vec![("title", Value::Str("bad\u{7}".into()))]), 0).is_err());
    let entries = (0..=MAX_PROPERTIES)
        .map(|index| (format!("future-{index}"), Value::Bool(true)))
        .collect::<Vec<_>>();
    assert!(parse_add(
        &add(
            "a",
            entries
                .iter()
                .map(|(key, value)| (key.as_str(), value.clone()))
                .collect()
        ),
        0
    )
    .is_err());
}

#[test]
fn serialized_icons_are_inert_and_png_decoding_has_encoded_and_pixel_bounds() {
    let png = seeddesk_core::png::encode_rgba(64, 64, &vec![255; 64 * 64 * 4]).unwrap();
    let parsed = parse_add(
        &add(
            "a",
            vec![("icon", serialized_icon("bytes", Value::Bytes(png)))],
        ),
        0,
    )
    .unwrap();
    let Some(PortalIcon::Pixels {
        width,
        height,
        pixels,
    }) = parsed.presentation().icon()
    else {
        panic!("expected fitted PNG");
    };
    assert_eq!((*width, *height, pixels.len()), (32, 32, 1024));
    assert!(pixels.iter().all(|pixel| *pixel == [255; 4]));
    for icon in [
        Value::Str("mail-unread".into()),
        serialized_icon("themed", Value::strings(vec!["mail-unread".into()])),
    ] {
        assert_eq!(
            parse_add(&add("a", vec![("icon", icon)]), 0)
                .unwrap()
                .presentation()
                .icon(),
            Some(&PortalIcon::Themed(vec!["mail-unread".into()]))
        );
    }
    // Unsupported kinds are content only. Even an absolute path is never read.
    for icon in [
        serialized_icon("file", Value::Str("/etc/passwd".into())),
        serialized_icon("future-kind", Value::Bool(true)),
    ] {
        assert!(parse_add(&add("a", vec![("icon", icon)]), 0)
            .unwrap()
            .presentation()
            .icon()
            .is_none());
    }
    for icon in [
        Value::Str("/tmp/icon.png".into()),
        serialized_icon(
            "themed",
            Value::strings(vec!["x".into(); MAX_THEMED_NAMES + 1]),
        ),
        serialized_icon(
            "themed",
            Value::strings(vec!["x".repeat(MAX_THEMED_NAME_BYTES + 1)]),
        ),
        serialized_icon("bytes", Value::Str("png".into())),
    ] {
        assert!(parse_add(&add("a", vec![("icon", icon)]), 0).is_err());
    }
    assert!(parse_add(
        &add(
            "a",
            vec![(
                "icon",
                serialized_icon("bytes", Value::Bytes(vec![0; MAX_ICON_BYTES]))
            )]
        ),
        0
    )
    .unwrap()
    .presentation()
    .icon()
    .is_none());
    assert!(parse_add(
        &add(
            "a",
            vec![(
                "icon",
                serialized_icon("bytes", Value::Bytes(vec![0; MAX_ICON_BYTES + 1]))
            )]
        ),
        0
    )
    .is_err());
    // A tiny PNG with an enormous header fails before allocating its claimed
    // pixels; a long, thin icon also cannot bypass the per-edge bound.
    let mut bomb = seeddesk_core::png::encode_rgba(1, 1, &[255; 4]).unwrap();
    bomb[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
    bomb[20..24].copy_from_slice(&u32::MAX.to_be_bytes());
    let thin = seeddesk_core::png::encode_rgba(129, 1, &vec![255; 129 * 4]).unwrap();
    let mut interlaced = seeddesk_core::png::encode_rgba(1, 1, &[255; 4]).unwrap();
    interlaced[28] = 1;
    let mut inflated = seeddesk_core::png::encode_rgba(64, 64, &vec![255; 64 * 64 * 4]).unwrap();
    inflated[16..20].copy_from_slice(&1u32.to_be_bytes());
    inflated[20..24].copy_from_slice(&1u32.to_be_bytes());
    for bytes in [bomb, thin, interlaced, inflated, b"not a PNG".to_vec()] {
        assert!(parse_add(
            &add(
                "a",
                vec![("icon", serialized_icon("bytes", Value::Bytes(bytes)))]
            ),
            0
        )
        .unwrap()
        .presentation()
        .icon()
        .is_none());
    }
}

#[test]
fn retained_payload_deserialization_revalidates_content_actions_and_icons() {
    let parsed = parse_add(
        &add("a", vec![("default-action", Value::Str("app.open".into()))]),
        0,
    )
    .unwrap();
    let mut saved = serde_json::to_value(&parsed).unwrap();
    saved["id"] = serde_json::json!("x".repeat(MAX_ID_BYTES + 1));
    assert!(serde_json::from_value::<Notification>(saved).is_err());
    let mut saved = serde_json::to_value(&parsed).unwrap();
    saved["presentation"]["title"] = serde_json::json!("unnormalized\n");
    assert!(serde_json::from_value::<Notification>(saved).is_err());
    let mut saved = serde_json::to_value(&parsed).unwrap();
    saved["actions"]["default_action"]["name"] = serde_json::json!("");
    assert!(serde_json::from_value::<Notification>(saved).is_err());
    let mut saved = serde_json::to_value(&parsed).unwrap();
    saved["presentation"]["icon"] =
        serde_json::json!({"kind":"pixels","value":{"width":32,"height":32,"pixels":[]}});
    assert!(serde_json::from_value::<Notification>(saved).is_err());
    Actions::default().validate().unwrap();
    let mut saved = serde_json::to_value(parsed.actions()).unwrap();
    saved["default_action"]["name"] = serde_json::json!("");
    let invalid_actions: Actions = serde_json::from_value(saved).unwrap();
    assert!(invalid_actions.validate().is_err());
    let parsed = parse_add(&add("a", vec![("buttons", buttons(1))]), 0).unwrap();
    let mut saved = serde_json::to_value(parsed).unwrap();
    saved["actions"]["buttons"][0]["label"] = serde_json::json!("");
    assert!(serde_json::from_value::<Notification>(saved).is_err());
}
