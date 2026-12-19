use super::*;
fn target() -> PhysicalOutputTarget {
    PhysicalOutputTarget {
        name: "card0-eDP-1".into(),
        incarnation: 1,
        capability_revision: 2,
        monitor_fingerprint: Some("a".repeat(64)),
    }
}

#[test]
fn sensor_subscriptions_observations_and_panel_brightness_requests() {
    let valid = SensorSubscriptions {
        target: Some(target()),
        accelerometer: true,
        ambient_light: true,
    };
    validate_sensor_subscriptions(&valid).unwrap();
    assert_eq!(
        serde_json::from_value::<SensorSubscriptions>(serde_json::to_value(&valid).unwrap())
            .unwrap(),
        valid
    );
    for name in [
        "card0-DP-1",
        "card0-HDMI-A-1",
        "eDP-1",
        "card0-eDP-1/../../",
        "card-eDP-1",
    ] {
        let mut invalid = valid.clone();
        invalid.target.as_mut().unwrap().name = name.into();
        assert!(validate_sensor_subscriptions(&invalid).is_err());
    }
    let mutations: [fn(&mut PhysicalOutputTarget); 4] = [
        |t| t.incarnation = 0,
        |t| t.capability_revision = 0,
        |t| t.monitor_fingerprint = None,
        |t| t.monitor_fingerprint = Some("x".repeat(64)),
    ];
    for mutate in mutations {
        let mut invalid = valid.clone();
        mutate(invalid.target.as_mut().unwrap());
        assert!(validate_sensor_subscriptions(&invalid).is_err());
    }
    assert!(validate_sensor_subscriptions(&SensorSubscriptions {
        target: None,
        accelerometer: true,
        ambient_light: false
    })
    .is_err());
    validate_sensor_subscriptions(&SensorSubscriptions::default()).unwrap();

    let mut st = SensorState {
        service: SensorServiceStatus::Connected,
        target: Some(target()),
        epoch: 1,
        sample_serial: 1,
        has_accelerometer: true,
        has_ambient_light: true,
        accelerometer: SensorClaim::Claimed,
        ambient_light: SensorClaim::Claimed,
        orientation: Some(DisplayOrientation::Portrait),
        light: Some(AmbientLightSample {
            unit: AmbientLightUnit::Lux,
            level: 123.0,
        }),
    };
    validate_sensor_state(&st).unwrap();
    for level in [f64::NAN, f64::INFINITY, -1.0] {
        st.light.as_mut().unwrap().level = level;
        assert!(validate_sensor_state(&st).is_err());
    }
    st.light = Some(AmbientLightSample {
        unit: AmbientLightUnit::Vendor,
        level: 101.0,
    });
    assert!(validate_sensor_state(&st).is_err());
    st.light.as_mut().unwrap().level = 100.0;
    validate_sensor_state(&st).unwrap();
    st.ambient_light = SensorClaim::Idle;
    assert!(validate_sensor_state(&st).is_err());
    validate_sensor_state(&SensorState::default()).unwrap();

    let op = PowerOperation::PanelBrightness {
        request: 7,
        target: target(),
        device: "panel:fixture".into(),
        level: 321,
        manual_serial: 12,
    };
    validate_power_operation(&op).unwrap();
    assert_eq!(op.request(), Some(7));
    assert_eq!(
        serde_json::from_value::<PowerOperation>(serde_json::to_value(&op).unwrap()).unwrap(),
        op
    );
    let sub = PowerOperation::Sensors {
        subscription: SensorSubscriptions {
            target: Some(target()),
            accelerometer: true,
            ambient_light: false,
        },
    };
    validate_power_operation(&sub).unwrap();
    assert_eq!(sub.request(), None);
    assert!(validate_power_operation(&PowerOperation::PanelBrightness {
        request: 0,
        target: target(),
        device: "panel:fixture".into(),
        level: 0,
        manual_serial: 0
    })
    .is_err());
}
