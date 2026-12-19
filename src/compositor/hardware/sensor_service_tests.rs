use super::*;

fn target() -> PhysicalOutputTarget {
    PhysicalOutputTarget {
        name: "card0-eDP-1".into(),
        incarnation: 7,
        capability_revision: 2,
        monitor_fingerprint: Some("a".repeat(64)),
    }
}
fn wanted(accelerometer: bool, ambient_light: bool) -> SensorSubscriptions {
    SensorSubscriptions {
        target: Some(target()),
        accelerometer,
        ambient_light,
    }
}
fn session() -> Session {
    Session {
        owner: ":1.42".into(),
        state: SensorState {
            service: SensorServiceStatus::Connected,
            target: Some(target()),
            epoch: 1,
            ..SensorState::default()
        },
        desired: SensorSubscriptions::default(),
        pending: BTreeMap::new(),
        orientation: None,
        level: None,
        unit: None,
        refresh: false,
    }
}
fn properties(entries: &[(&str, Value)]) -> Value {
    Value::Array {
        element: "{sv}".into(),
        items: entries
            .iter()
            .map(|(name, value)| {
                Value::DictEntry(
                    Box::new(Value::Str((*name).into())),
                    Box::new(Value::Variant(Box::new(value.clone()))),
                )
            })
            .collect(),
    }
}
fn signal(owner: &str, entries: &[(&str, Value)], invalidated: &[&str]) -> Message {
    let mut message =
        Message::signal(OBJECT, PROPERTIES_INTERFACE, "PropertiesChanged").with_body(vec![
            Value::Str(SERVICE.into()),
            properties(entries),
            Value::strings(invalidated.iter().map(|name| (*name).into())),
        ]);
    message.sender = Some(owner.into());
    message
}
fn reply(session: &mut Session, serial: u32, query: Query, success: bool) -> Message {
    session.pending.insert(
        serial,
        Pending {
            query,
            deadline: CALL.now(),
        },
    );
    let mut call = Message::call(SERVICE, OBJECT, SERVICE, "fixture");
    call.serial = serial;
    let mut message = if success {
        Message::reply_to(&call, vec![])
    } else {
        Message::error_to(
            &call,
            "org.freedesktop.DBus.Error.AccessDenied",
            "fixture refusal",
        )
    };
    message.sender = Some(session.owner.clone());
    message
}

#[test]
fn independent_claims_release_pending_and_ignore_late_claim_replies() {
    let mut s = session();
    s.properties(
        &properties(&[
            ("HasAccelerometer", Value::Bool(true)),
            ("HasAmbientLight", Value::Bool(true)),
        ]),
        &[],
    );
    assert_eq!(
        s.reconcile(wanted(true, true)),
        vec![(Sensor::Accelerometer, true), (Sensor::Light, true)]
    );
    let late = reply(&mut s, 4, Query::Claim(Sensor::Accelerometer), true);
    let light = reply(&mut s, 5, Query::Claim(Sensor::Light), true);
    assert_eq!(
        s.reconcile(wanted(false, true)),
        vec![(Sensor::Accelerometer, false)]
    );
    s.message(late).unwrap();
    s.message(light).unwrap();
    assert_eq!(s.state.accelerometer, SensorClaim::Idle);
    assert_eq!(s.state.ambient_light, SensorClaim::Claimed);
    assert_eq!(
        s.reconcile(SensorSubscriptions::default()),
        vec![(Sensor::Light, false)]
    );
    assert!(s.state.orientation.is_none() && s.state.light.is_none());
}

#[test]
fn unavailable_sensor_never_claims_and_a_refusal_waits_for_deliberate_reenable() {
    let mut s = session();
    assert!(s.reconcile(wanted(true, true)).is_empty());
    s.properties(&properties(&[("HasAccelerometer", Value::Bool(true))]), &[]);
    assert_eq!(
        s.reconcile(wanted(true, true)),
        vec![(Sensor::Accelerometer, true)]
    );
    let refused = reply(&mut s, 1, Query::Claim(Sensor::Accelerometer), false);
    s.message(refused).unwrap();
    assert_eq!(s.state.accelerometer, SensorClaim::Refused);
    assert!(s.reconcile(wanted(true, true)).is_empty());
    assert!(s.reconcile(wanted(false, true)).is_empty());
    assert_eq!(
        s.reconcile(wanted(true, true)),
        vec![(Sensor::Accelerometer, true)]
    );
}

#[test]
fn only_exact_owner_object_and_interface_update_sensor_observations() {
    let mut s = session();
    let update = [("HasAccelerometer", Value::Bool(true))];
    s.message(signal(":1.43", &update, &[])).unwrap();
    assert!(!s.state.has_accelerometer);
    let mut wrong = signal(":1.42", &update, &[]);
    wrong.path = Some("/foreign".into());
    s.message(wrong).unwrap();
    assert!(!s.state.has_accelerometer);
    s.message(signal(":1.42", &update, &[])).unwrap();
    assert!(s.state.has_accelerometer);
    let mut changed = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
        Value::Str(SERVICE.into()),
        Value::Str(":1.42".into()),
        Value::Str(":1.44".into()),
    ]);
    changed.sender = Some(BUS_SERVICE.into());
    assert!(s.message(changed).is_err());
}

#[test]
fn undefined_orientation_and_invalid_light_never_fabricate_a_working_reading() {
    let mut s = session();
    s.state.has_accelerometer = true;
    s.state.has_ambient_light = true;
    s.state.accelerometer = SensorClaim::Claimed;
    s.state.ambient_light = SensorClaim::Claimed;
    s.message(signal(
        ":1.42",
        &[
            ("AccelerometerOrientation", Value::Str("left-up".into())),
            ("LightLevelUnit", Value::Str("vendor".into())),
            ("LightLevel", Value::Double(50.0)),
        ],
        &[],
    ))
    .unwrap();
    assert_eq!(s.state.orientation, Some(DisplayOrientation::Portrait));
    assert_eq!(s.state.light.unwrap().level, 50.0);
    for bad in [f64::NAN, f64::INFINITY, -1.0, 101.0] {
        s.message(signal(
            ":1.42",
            &[
                ("AccelerometerOrientation", Value::Str("undefined".into())),
                ("LightLevel", Value::Double(bad)),
            ],
            &[],
        ))
        .unwrap();
        assert!(s.state.orientation.is_none());
        assert!(s.state.light.is_none());
    }
    s.message(signal(
        ":1.42",
        &[("LightLevel", Value::Double(10.0))],
        &["LightLevelUnit"],
    ))
    .unwrap();
    assert!(s.state.light.is_none());
    assert!(s.refresh);
}

#[test]
fn releasing_clears_readings_and_reclaim_requires_a_new_reading() {
    let mut s = session();
    s.state.has_accelerometer = true;
    s.reconcile(wanted(true, false));
    let accepted = reply(&mut s, 1, Query::Claim(Sensor::Accelerometer), true);
    s.message(accepted).unwrap();
    s.message(signal(
        ":1.42",
        &[("AccelerometerOrientation", Value::Str("bottom-up".into()))],
        &[],
    ))
    .unwrap();
    assert_eq!(s.state.orientation, Some(DisplayOrientation::Inverted));
    s.reconcile(wanted(false, false));
    s.message(signal(
        ":1.42",
        &[("AccelerometerOrientation", Value::Str("normal".into()))],
        &[],
    ))
    .unwrap();
    assert!(s.state.orientation.is_none());
    s.reconcile(wanted(true, false));
    let accepted = reply(&mut s, 2, Query::Claim(Sensor::Accelerometer), true);
    s.message(accepted).unwrap();
    assert!(s.state.orientation.is_none());
}

#[test]
fn a_refused_release_ends_the_connection_instead_of_leaving_a_polling_claim() {
    let mut s = session();
    let refused = reply(&mut s, 1, Query::Release(Sensor::Light), false);
    assert!(s.message(refused).is_err());
}

#[test]
fn a_sensor_waits_for_its_release_reply_before_another_claim() {
    let mut s = session();
    s.state.has_ambient_light = true;
    let released = reply(&mut s, 1, Query::Release(Sensor::Light), true);
    assert!(s.reconcile(wanted(false, true)).is_empty());
    assert_eq!(s.pending.len(), 1);
    s.message(released).unwrap();
    assert_eq!(
        s.reconcile(wanted(false, true)),
        vec![(Sensor::Light, true)]
    );
}
