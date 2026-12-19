use super::super::vpn::{CreationResult, Form};
use super::*;

const UUID: &str = "12345678-1234-4234-8234-123456789abc";
fn capabilities() -> Capabilities {
    Capabilities {
        device: "/org/freedesktop/NetworkManager/Devices/4".into(),
        interface: "wlan0".into(),
        managed: true,
        available: true,
        radio_enabled: true,
        hardware_enabled: true,
        ap: Some(true),
        wpa2: Some(true),
        disruption: Disruption::None,
    }
}
fn draft() -> Draft {
    Draft {
        name: "Sharing".into(),
        interface: "wlan0".into(),
        ssid: " My network ".into(),
        passphrase: Secret(" exact passphrase ".into()),
    }
}

#[test]
fn hotspot_profile_is_wpa2_ccmp_shared_and_never_autostarts_or_trims_credentials() {
    let settings = draft().settings(UUID, &capabilities()).unwrap();
    let connection = settings.entry("connection").unwrap();
    assert_eq!(text(connection, "uuid"), UUID);
    assert_eq!(text(connection, "interface-name"), "wlan0");
    assert_eq!(flag(connection, "autoconnect"), Some(false));
    let wireless = settings.entry("802-11-wireless").unwrap();
    assert_eq!(text(wireless, "mode"), "ap");
    assert_eq!(super::super::bytes(wireless, "ssid"), b" My network ");
    let security = settings.entry("802-11-wireless-security").unwrap();
    assert_eq!(text(security, "key-mgmt"), "wpa-psk");
    assert_eq!(text(security, "psk"), " exact passphrase ");
    assert_eq!(number(security, "psk-flags"), 0);
    for key in ["proto", "pairwise", "group"] {
        assert_eq!(
            super::super::strings(security, key),
            [if key == "proto" { "rsn" } else { "ccmp" }]
        );
    }
    assert_eq!(text(settings.entry("ipv4").unwrap(), "method"), "shared");
    assert_eq!(text(settings.entry("ipv6").unwrap(), "method"), "disabled");
    validate_start(&settings, &capabilities()).unwrap();
}

#[test]
fn unknown_ap_security_and_disabled_or_mismatched_radio_capabilities_fail_closed() {
    let c = capabilities();
    for c in [
        Capabilities {
            ap: None,
            ..c.clone()
        },
        Capabilities {
            ap: Some(false),
            ..c.clone()
        },
        Capabilities {
            wpa2: None,
            ..c.clone()
        },
        Capabilities {
            wpa2: Some(false),
            ..c.clone()
        },
        Capabilities {
            radio_enabled: false,
            ..c.clone()
        },
        Capabilities {
            hardware_enabled: false,
            ..c.clone()
        },
        Capabilities {
            managed: false,
            ..c.clone()
        },
        Capabilities {
            available: false,
            ..c.clone()
        },
        Capabilities {
            interface: "other-radio".into(),
            ..c
        },
    ] {
        assert!(draft().settings(UUID, &c).is_err());
    }
    assert!(draft().settings(UUID, &Capabilities::default()).is_err());
}

#[test]
fn ssid_is_bounded_by_bytes_and_wpa2_never_downgrades_for_a_bad_passphrase() {
    let mut d = draft();
    for ssid in ["", "   ", "ssid\nwith-control", "界界界界界界界界界界界"] {
        d.ssid = ssid.into();
        assert!(d.settings(UUID, &capabilities()).is_err());
    }
    d = draft();
    d.ssid = "界界界界界界界界界界".into();
    assert!(d.validate(&capabilities()).is_ok());
    for secret in ["", "1234567", "éééééééé", "control\nsecret"] {
        d = draft();
        d.passphrase = Secret(secret.into());
        assert!(d.settings(UUID, &capabilities()).is_err());
        assert!(!format!("{d:?}").contains(secret) || secret.is_empty());
    }
    d = draft();
    d.passphrase = Secret("x".repeat(64));
    assert!(d.validate(&capabilities()).is_err());
    d.passphrase = Secret("x".repeat(63));
    assert!(d.validate(&capabilities()).is_ok());
    d.name = "\0".into();
    assert!(d.validate(&capabilities()).is_err());
}

#[test]
fn capability_reading_keeps_single_radio_disruption_explicit_and_missing_flags_unknown() {
    let device = "/org/freedesktop/NetworkManager/Devices/4";
    let device_properties = Value::options([
        ("DeviceType".into(), Value::U32(2)),
        ("State".into(), Value::U32(100)),
        ("Managed".into(), Value::Bool(true)),
        ("Interface".into(), Value::Str("wlan0".into())),
        (
            "ActiveConnection".into(),
            Value::ObjectPath("/active/uplink".into()),
        ),
    ]);
    let manager = Value::options([
        ("WirelessEnabled".into(), Value::Bool(true)),
        ("WirelessHardwareEnabled".into(), Value::Bool(true)),
    ]);
    let entries = |wireless| {
        [
            (
                device.into(),
                vec![
                    (DEVICE_INTERFACE.into(), device_properties.clone()),
                    (WIRELESS_INTERFACE.into(), wireless),
                ],
            ),
            (
                MANAGER_PATH.into(),
                vec![(MANAGER_INTERFACE.into(), manager.clone())],
            ),
            (
                "/active/uplink".into(),
                vec![(
                    ACTIVE_INTERFACE.into(),
                    Value::options([("Id".into(), Value::Str("Home Wi-Fi".into()))]),
                )],
            ),
        ]
    };
    let objects = Objects::from_entries(entries(Value::options([(
        "WirelessCapabilities".into(),
        Value::U32(0x68),
    )])));
    let c = Capabilities::from_objects(&objects, device);
    assert_eq!(c.ap, Some(true));
    assert_eq!(c.wpa2, Some(true));
    assert_eq!(
        c.disruption,
        Disruption::MayDisconnect {
            connection: "Home Wi-Fi".into()
        }
    );
    assert!(c.disruption_message().unwrap().contains("same radio"));
    c.validate("wlan0").unwrap();
    let unknown = Capabilities::from_objects(
        &Objects::from_entries(entries(Value::empty_options())),
        device,
    );
    assert_eq!(unknown.ap, None);
    assert_eq!(unknown.wpa2, None);
    assert!(unknown.validate("wlan0").is_err());
}

#[test]
fn saved_hotspot_start_refuses_open_wep_non_ap_and_non_shared_settings() {
    let c = capabilities();
    for (section, key, value) in [
        ("802-11-wireless-security", "key-mgmt", "none"),
        ("802-11-wireless", "mode", "infrastructure"),
        ("ipv4", "method", "auto"),
    ] {
        let mut settings = draft().settings(UUID, &c).unwrap();
        let mut section_value = settings.entry(section).unwrap().clone();
        replace(&mut section_value, key, Value::Str(value.into()), true);
        replace(&mut settings, section, section_value, false);
        assert!(validate_start(&settings, &c).is_err());
    }
    let mut settings = draft().settings(UUID, &c).unwrap();
    let mut security = settings.entry("802-11-wireless-security").unwrap().clone();
    replace(&mut security, "proto", strings(&["wpa", "rsn"]), true);
    replace(&mut settings, "802-11-wireless-security", security, false);
    assert!(validate_start(&settings, &c).is_err());
}

#[test]
fn authorization_refusal_retains_hotspot_draft_and_cancel_or_success_removes_credentials() {
    let c = capabilities();
    let mut form = Form::new(draft());
    form.submit(1, UUID, &c).unwrap();
    assert!(form.edit().is_none());
    assert!(form.complete(
        1,
        CreationResult::Failed("This session is not allowed to create a hotspot.".into())
    ));
    assert_eq!(form.draft(), &draft());
    assert_eq!(form.pending(), None);
    form.submit(2, UUID, &c).unwrap();
    form.cancel();
    assert!(form.draft().passphrase.0.is_empty());
    assert!(form.complete(
        2,
        CreationResult::Saved {
            path: "/org/freedesktop/NetworkManager/Settings/8".into(),
            uuid: UUID.into()
        }
    ));
    let mut form = Form::new(draft());
    form.submit(3, UUID, &c).unwrap();
    form.complete(
        3,
        CreationResult::Saved {
            path: "/org/freedesktop/NetworkManager/Settings/8".into(),
            uuid: UUID.into(),
        },
    );
    assert!(form.draft().passphrase.0.is_empty());
    assert!(form.saved.is_some());
}
