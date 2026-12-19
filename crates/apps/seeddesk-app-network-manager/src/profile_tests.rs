//! Deterministic controller/patch tests and the existing private libnm wire fixture.
use super::{
    configuration::{
        self as c, ActiveConnection, ActiveIdentity, Draft, Edit, Event, Failure, Family,
        Inventory, IpField, Method, ProfileEntry, ProfileIdentity, RouteField, Snapshot,
    },
    enterprise::{replace, Secret},
    nm,
    profile_client::{self as transport, Command, Operation, SaveReceipt},
    profile_state::{
        BasicEdit, BasicForm, CloseChoice, CloseState, Controller, FieldId, FieldValue, NewKind,
        Progress,
    },
};
use seeddesk_app_services::dbus::Value;
const UUID: &str = "6f8c402e-5c67-47e2-a71b-503d703915a1";
const PROFILE: &str = "/org/freedesktop/NetworkManager/Settings/1";
fn identity() -> ProfileIdentity {
    ProfileIdentity {
        owner: ":1.4".into(),
        path: PROFILE.into(),
        uuid: UUID.into(),
    }
}
fn snapshot() -> Snapshot {
    Snapshot {
        identity: identity(),
        version: 8,
        settings: c::ethernet("Lab", UUID, "eth0").unwrap(),
    }
}
fn loaded() -> Controller {
    let mut state = Controller::default();
    let cmd = state.select(identity()).unwrap();
    absorb_loaded(&mut state, &cmd, Ok(snapshot()));
    state
}
fn absorb_loaded(state: &mut Controller, cmd: &Command, result: Result<Snapshot, Failure>) {
    state.absorb(Event::Loaded {
        token: cmd.token(),
        result,
    });
}
fn absorb_saved(state: &mut Controller, cmd: &Command, result: Result<Option<Snapshot>, Failure>) {
    state.absorb(Event::Saved {
        token: cmd.token(),
        result: result.map(|snapshot| SaveReceipt {
            identity: identity(),
            snapshot,
        }),
    });
}
fn inventory(version: u64, active: Vec<ActiveConnection>) -> Inventory {
    Inventory {
        owner: identity().owner,
        editing_supported: true,
        profiles: vec![ProfileEntry {
            owner: identity().owner,
            path: PROFILE.into(),
            uuid: Some(UUID.into()),
            name: Some("Lab".into()),
            kind: Some("802-3-ethernet".into()),
            vpn_service_type: None,
            version: Some(version),
            unreadable: None,
        }],
        active,
    }
}
fn active(path: &str, state: u32) -> ActiveConnection {
    ActiveConnection {
        identity: ActiveIdentity {
            owner: identity().owner,
            path: path.into(),
            uuid: UUID.into(),
            profile_path: PROFILE.into(),
        },
        name: "Lab".into(),
        kind: "802-3-ethernet".into(),
        state,
        devices: vec![],
    }
}
fn manual(d: &mut Draft, f: Family, address: &str, gateway: &str, dns: &str) {
    d.edit(Edit::Method(f, Method::Manual)).unwrap();
    d.edit(Edit::AddAddress(f)).unwrap();
    d.edit(Edit::Address(f, 0, address.into())).unwrap();
    d.edit(Edit::Text(f, IpField::Gateway, gateway.into()))
        .unwrap();
    d.edit(Edit::Text(f, IpField::Dns, dns.into())).unwrap();
}

#[test]
fn unchanged_settings_are_exactly_retained_including_unsupported_enterprise_and_unknown_sections() {
    let mut s = snapshot();
    replace(
        &mut s.settings,
        "802-1x",
        Value::options([
            ("eap".into(), c::string_array(&["future-eap".into()])),
            ("password-flags".into(), Value::U32(3)),
            ("private-key-password-flags".into(), Value::U32(2)),
            ("future-option".into(), Value::Str("opaque".into())),
        ]),
        false,
    );
    replace(
        &mut s.settings,
        "future-device",
        Value::options([("opaque".into(), Value::U64(55))]),
        false,
    );
    let draft = Draft::from_snapshot(&s);
    assert_eq!(draft.patched(&s).unwrap(), s.settings);
    let mut edited = draft;
    edited
        .edit(Edit::Text(Family::V4, IpField::Dns, "192.0.2.53".into()))
        .unwrap();
    let out = edited.patched(&s).unwrap();
    for section in ["connection", "802-1x", "future-device", "ipv6"] {
        assert_eq!(out.entry(section), s.settings.entry(section));
    }
}
#[test]
fn ip_patch_preserves_unknown_address_route_attributes_and_unedited_fields() {
    let mut s = snapshot();
    replace(
        &mut s.settings,
        "ipv4",
        Value::options([
            ("method".into(), Value::Str("manual".into())),
            (
                "address-data".into(),
                c::dict_array(vec![Value::options([
                    ("address".into(), Value::Str("192.0.2.2".into())),
                    ("prefix".into(), Value::U32(24)),
                    ("label".into(), Value::Str("eth0:lab".into())),
                    ("future-attribute".into(), Value::U64(42)),
                ])]),
            ),
            (
                "route-data".into(),
                c::dict_array(vec![Value::options([
                    ("dest".into(), Value::Str("198.51.100.0".into())),
                    ("prefix".into(), Value::U32(24)),
                    ("table".into(), Value::U32(77)),
                    ("mtu".into(), Value::U32(1300)),
                ])]),
            ),
            ("may-fail".into(), Value::Bool(false)),
            ("dhcp-client-id".into(), Value::Str("stable-id".into())),
        ]),
        false,
    );
    let mut d = Draft::from_snapshot(&s);
    d.edit(Edit::Address(Family::V4, 0, "192.0.2.10/24".into()))
        .unwrap();
    d.edit(Edit::Route(Family::V4, 0, RouteField::Metric, "20".into()))
        .unwrap();
    let out = d.patched(&s).unwrap();
    let p = out.entry("ipv4").unwrap();
    let address = &p.entry("address-data").unwrap().as_items().unwrap()[0];
    assert_eq!(nm::text(address, "label"), "eth0:lab");
    assert_eq!(nm::number(address, "future-attribute"), 42);
    let route = &p.entry("route-data").unwrap().as_items().unwrap()[0];
    assert_eq!(nm::number(route, "table"), 77);
    assert_eq!(nm::number(route, "mtu"), 1300);
    assert_eq!(nm::number(route, "metric"), 20);
    for key in ["may-fail", "dhcp-client-id"] {
        assert_eq!(p.entry(key), s.settings.entry("ipv4").unwrap().entry(key));
    }
}
#[test]
fn dual_stack_multiple_addresses_dns_search_routes_and_metrics_have_nm_wire_types() {
    let s = snapshot();
    let mut d = Draft::from_snapshot(&s);
    manual(
        &mut d,
        Family::V4,
        "192.0.2.10/24",
        "192.0.2.1",
        "192.0.2.53,198.51.100.53",
    );
    manual(
        &mut d,
        Family::V6,
        "2001:db8::10/64",
        "2001:db8::1",
        "2001:db8::53",
    );
    for f in [Family::V4, Family::V6] {
        d.edit(Edit::Text(
            f,
            IpField::SearchDomains,
            "lab.example,~corp.example".into(),
        ))
        .unwrap();
        d.edit(Edit::Toggle(f, IpField::IgnoreAutoDns, true))
            .unwrap();
        d.edit(Edit::Text(f, IpField::RouteMetric, "100".into()))
            .unwrap();
        d.edit(Edit::AddRoute(f)).unwrap();
        d.edit(Edit::Route(
            f,
            0,
            RouteField::Destination,
            if f == Family::V4 {
                "198.51.100.0/24"
            } else {
                "2001:db8:2::/64"
            }
            .into(),
        ))
        .unwrap();
        d.edit(Edit::Route(
            f,
            0,
            RouteField::NextHop,
            if f == Family::V4 {
                "192.0.2.1"
            } else {
                "2001:db8::1"
            }
            .into(),
        ))
        .unwrap();
        d.edit(Edit::Route(f, 0, RouteField::Metric, "25".into()))
            .unwrap();
    }
    d.edit(Edit::AddAddress(Family::V4)).unwrap();
    d.edit(Edit::Address(Family::V4, 1, "192.0.2.11/24".into()))
        .unwrap();
    let out = d.patched(&s).unwrap();
    for f in [Family::V4, Family::V6] {
        let p = out.entry(f.section()).unwrap();
        assert_eq!(
            c::unvariant(p.entry("address-data").unwrap()).signature(),
            "aa{sv}"
        );
        assert_eq!(
            c::unvariant(p.entry("route-data").unwrap()).signature(),
            "aa{sv}"
        );
        assert_eq!(
            c::unvariant(p.entry("route-metric").unwrap()).signature(),
            "x"
        );
        assert_eq!(
            c::unvariant(p.entry("dns").unwrap()).signature(),
            if f == Family::V4 { "au" } else { "aay" }
        );
        assert_eq!(nm::flag(p, "ignore-auto-dns"), Some(true));
    }
    let again = Draft::from_snapshot(&Snapshot {
        settings: out.clone(),
        ..s.clone()
    });
    assert_eq!(again.ipv4.dns, "192.0.2.53\n198.51.100.53");
    assert_eq!(again.ipv6.dns, "2001:db8::53");
    assert_eq!(
        again.patched(&Snapshot {
            settings: out.clone(),
            ..s
        }),
        Ok(out)
    );
}
#[test]
fn affected_unsupported_fields_are_read_only_without_disabling_dns() {
    let mut s = snapshot();
    replace(
        &mut s.settings,
        "ipv4",
        Value::options([
            ("method".into(), Value::Str("link-local".into())),
            (
                "routes".into(),
                Value::Array {
                    element: "au".into(),
                    items: vec![Value::Array {
                        element: "u".into(),
                        items: vec![Value::U32(1)],
                    }],
                },
            ),
            (
                "dns-data".into(),
                c::string_array(&["dns+tls://192.0.2.53#dns.example".into()]),
            ),
        ]),
        false,
    );
    let mut d = Draft::from_snapshot(&s);
    assert!(d.ipv4.read_only(IpField::Method).is_some());
    assert!(d.ipv4.read_only(IpField::Routes).is_some());
    assert!(d.ipv4.read_only(IpField::Dns).is_some());
    assert!(d.ipv6.read_only(IpField::Method).is_none());
    assert!(d.edit(Edit::Method(Family::V4, Method::Auto)).is_err());
    d.edit(Edit::Toggle(Family::V4, IpField::IgnoreAutoDns, true))
        .unwrap();
    let out = d.patched(&s).unwrap();
    let p = out.entry("ipv4").unwrap();
    assert_eq!(nm::text(p, "method"), "link-local");
    assert_eq!(
        p.entry("routes"),
        s.settings.entry("ipv4").unwrap().entry("routes")
    );
    assert_eq!(
        p.entry("dns-data"),
        s.settings.entry("ipv4").unwrap().entry("dns-data")
    );
}
#[test]
fn validation_is_family_specific_and_failed_inputs_stay_in_the_draft() {
    let s = snapshot();
    for (f, text) in [
        (Family::V4, "2001:db8::1/64"),
        (Family::V4, "192.0.2.1/33"),
        (Family::V6, "2001:db8::1/129"),
        (Family::V6, "192.0.2.1/24"),
    ] {
        let mut d = Draft::from_snapshot(&s);
        d.edit(Edit::AddAddress(f)).unwrap();
        d.edit(Edit::Address(f, 0, text.into())).unwrap();
        assert!(d.patched(&s).is_err());
        assert_eq!(d.ip(f).addresses[0].cidr, text);
    }
    let mut d = Draft::from_snapshot(&s);
    d.edit(Edit::Method(Family::V4, Method::Manual)).unwrap();
    assert!(d.patched(&s).is_err());
    d.edit(Edit::Text(Family::V6, IpField::RouteMetric, "-2".into()))
        .unwrap();
    assert!(d.patched(&s).is_err());
}
#[test]
fn never_default_requires_an_explicit_gateway_removal_and_omitted_route_metric_stays_omitted() {
    let s = snapshot();
    let mut d = Draft::from_snapshot(&s);
    manual(&mut d, Family::V4, "192.0.2.10/24", "192.0.2.1", "");
    d.edit(Edit::Toggle(Family::V4, IpField::NeverDefault, true))
        .unwrap();
    assert!(d.patched(&s).is_err());
    d.edit(Edit::Text(Family::V4, IpField::Gateway, String::new()))
        .unwrap();
    let out = d.patched(&s).unwrap();
    assert!(out.entry("ipv4").unwrap().entry("gateway").is_none());
    assert!(out.entry("ipv4").unwrap().entry("route-metric").is_none());
}
#[test]
fn automatic_and_disabled_are_supported_without_reconstructing_device_settings() {
    let s = snapshot();
    let mut d = Draft::from_snapshot(&s);
    for f in [Family::V4, Family::V6] {
        d.edit(Edit::Method(f, Method::Disabled)).unwrap();
    }
    let out = d.patched(&s).unwrap();
    assert_eq!(nm::text(out.entry("ipv6").unwrap(), "method"), "disabled");
    let mut d = Draft::from_snapshot(&Snapshot {
        settings: out,
        ..s.clone()
    });
    d.edit(Edit::Method(Family::V4, Method::Auto)).unwrap();
    assert_eq!(
        nm::text(
            d.patched(&Snapshot {
                settings: c::settings([
                    (
                        "connection".into(),
                        s.settings.entry("connection").unwrap().clone()
                    ),
                    (
                        "ipv4".into(),
                        Value::options([("method".into(), Value::Str("disabled".into()))])
                    ),
                    (
                        "ipv6".into(),
                        Value::options([("method".into(), Value::Str("disabled".into()))])
                    )
                ]),
                ..s
            })
            .unwrap()
            .entry("ipv4")
            .unwrap(),
            "method"
        ),
        "auto"
    );
}
#[test]
fn validation_rejects_mixed_wire_arrays_and_duplicate_sections() {
    let mut s = snapshot().settings;
    replace(
        &mut s,
        "broken",
        Value::options([(
            "list".into(),
            Value::Array {
                element: "s".into(),
                items: vec![Value::U32(4)],
            },
        )]),
        false,
    );
    assert!(c::validate_settings(&s).is_err());
    let mut s = snapshot().settings;
    if let Value::Array { items, .. } = &mut s {
        items.push(items[0].clone());
    }
    assert!(c::validate_settings(&s).is_err());
}
#[test]
fn basic_creation_forms_validate_hidden_personal_wifi_and_keep_secret_out_of_debug() {
    let mut form = BasicForm::new(NewKind::Wifi, UUID.into());
    form.edit(BasicEdit::Name("Hidden lab".into()));
    form.edit(BasicEdit::Ssid("Hidden SSID".into()));
    form.edit(BasicEdit::Hidden(true));
    form.edit(BasicEdit::Secret(Secret("too short".into())));
    form.secret = Secret("secret-passphrase".into());
    let settings = form.settings().unwrap();
    assert_eq!(
        nm::flag(settings.entry("802-11-wireless").unwrap(), "hidden"),
        Some(true)
    );
    assert!(!format!("{form:?}").contains("secret-passphrase"));
    assert!(!format!(
        "{:?}",
        Command::Create {
            token: 1,
            owner: ":1.4".into(),
            settings
        }
    )
    .contains("secret-passphrase"));
    form.security = super::model::Security::Enterprise;
    assert!(form.settings().is_err());
    assert_eq!(form.secret.0, "secret-passphrase");
}
#[test]
fn permission_failed_save_keeps_the_draft_and_each_operation_has_its_own_status() {
    let mut state = loaded();
    state.edit(Edit::Name("Changed".into())).unwrap();
    let save = state.save(&identity()).unwrap();
    absorb_saved(&mut state, &save, Err(Failure::Permission));
    assert_eq!(state.editor().unwrap().draft.name, "Changed");
    assert!(state.editor().unwrap().is_dirty());
    assert_eq!(
        state.operation(&identity(), Operation::Save),
        Progress::Failed(Failure::Permission)
    );
    assert_eq!(
        state.operation(&identity(), Operation::Load),
        Progress::Succeeded
    );
    assert_eq!(state.close_state(), CloseState::Unsaved);
}
#[test]
fn no_inventory_refresh_overwrites_a_dirty_draft_and_external_edits_require_reload() {
    let mut state = loaded();
    state.edit(Edit::Name("Mine".into())).unwrap();
    state.absorb(Event::Inventory(Ok(inventory(9, vec![]))));
    assert_eq!(state.editor().unwrap().draft.name, "Mine");
    assert!(state.editor().unwrap().conflict);
    assert_eq!(state.save(&identity()), Err(Failure::Changed));
    assert!(state.reload(&identity(), false).is_err());
}
#[test]
fn latest_load_token_only_and_local_cancel_never_waits_for_worker() {
    let mut state = Controller::default();
    let first = state.select(identity()).unwrap();
    let second = state.reload(&identity(), false).unwrap();
    absorb_loaded(&mut state, &first, Ok(snapshot()));
    assert!(state.editor().is_none());
    state.close_editor(CloseChoice::KeepDraft);
    absorb_loaded(&mut state, &second, Ok(snapshot()));
    assert!(state.editors.is_empty());
    assert!(state.selected.is_none());
}
#[test]
fn close_while_save_pending_retains_newer_edits_and_late_save_only_updates_the_baseline() {
    let mut state = loaded();
    state.edit(Edit::Name("Submitted".into())).unwrap();
    let save = state.save(&identity()).unwrap();
    state.edit(Edit::Name("Newer draft".into())).unwrap();
    state.close_editor(CloseChoice::KeepDraft);
    let mut persisted = snapshot();
    persisted.version = 9;
    let mut section = persisted.settings.entry("connection").unwrap().clone();
    replace(&mut section, "id", Value::Str("Submitted".into()), true);
    replace(&mut persisted.settings, "connection", section, false);
    absorb_saved(&mut state, &save, Ok(Some(persisted)));
    assert!(state.selected.is_none());
    assert_eq!(state.editors[&identity()].draft.name, "Newer draft");
    assert!(state.editors[&identity()].is_dirty());
    state.select(identity());
    assert_eq!(state.editor().unwrap().snapshot.version, 9);
}
#[test]
fn post_write_read_failure_is_terminal_success_requiring_reload_not_duplicate_save() {
    let mut state = loaded();
    state.edit(Edit::Name("Saved".into())).unwrap();
    let save = state.save(&identity()).unwrap();
    absorb_saved(&mut state, &save, Ok(None));
    assert_eq!(
        state.operation(&identity(), Operation::Save),
        Progress::Succeeded
    );
    assert!(!state.editor().unwrap().is_dirty());
    assert!(state.editor().unwrap().needs_reload);
    assert_eq!(state.save(&identity()), Err(Failure::Changed));
}
#[test]
fn submitted_snapshot_success_does_not_activate_or_implicitly_reconnect() {
    let mut state = loaded();
    state.edit(Edit::Name("Saved".into())).unwrap();
    let save = state.save(&identity()).unwrap();
    absorb_saved(&mut state, &save, Ok(None));
    assert_eq!(
        state.operation(&identity(), Operation::Activate),
        Progress::Idle
    );
    assert_eq!(transport::SAVE_FLAGS, 0x41);
    assert_eq!(transport::SAVE_FLAGS & 0x20, 0);
}
#[test]
fn activation_requires_observed_exact_identity_and_never_a_connected_device_or_other_path() {
    let mut state = loaded();
    let cmd = state.activate(&identity(), "/".into(), "/".into()).unwrap();
    let wanted = active("/active/1", 1);
    state.absorb(Event::ActivationRequested {
        token: cmd.token(),
        result: Ok(wanted.identity.clone()),
    });
    state.absorb(Event::Inventory(Ok(inventory(
        8,
        vec![active("/active/1", 1), active("/active/2", 2)],
    ))));
    assert_eq!(
        state.operation(&identity(), Operation::Activate),
        Progress::Requested(wanted.identity.clone())
    );
    state.absorb(Event::Inventory(Ok(inventory(
        8,
        vec![active("/active/1", 1)],
    ))));
    assert_eq!(
        state.operation(&identity(), Operation::Activate),
        Progress::Requested(wanted.identity.clone())
    );
    state.absorb(Event::Inventory(Ok(inventory(
        8,
        vec![active("/active/1", 2)],
    ))));
    assert_eq!(
        state.operation(&identity(), Operation::Activate),
        Progress::Connected(wanted.identity)
    );
}
#[test]
fn exact_deactivation_keeps_other_activations_of_the_same_profile_visible() {
    let mut state = loaded();
    let wanted = active("/active/1", 2);
    let cmd = state.deactivate(&wanted.identity).unwrap();
    state.absorb(Event::DeactivationRequested {
        token: cmd.token(),
        result: Ok(wanted.identity.clone()),
    });
    state.absorb(Event::Inventory(Ok(inventory(
        8,
        vec![active("/active/2", 2)],
    ))));
    assert_eq!(
        state.operation(&identity(), Operation::Deactivate),
        Progress::Disconnected(wanted.identity)
    );
}
#[test]
fn deleting_a_dirty_profile_requires_an_explicit_discard_and_failure_retains_profile() {
    let mut state = loaded();
    state.edit(Edit::Name("Mine".into())).unwrap();
    assert!(state.delete(&identity(), false).is_err());
    let cmd = state.delete(&identity(), true).unwrap();
    state.absorb(Event::Deleted {
        token: cmd.token(),
        result: Err(Failure::Permission),
    });
    assert!(state.editors.contains_key(&identity()));
    let cmd = state.delete(&identity(), false).unwrap();
    state.absorb(Event::Deleted {
        token: cmd.token(),
        result: Ok(identity()),
    });
    assert!(!state.editors.contains_key(&identity()));
    assert!(state.selected.is_none());
}
#[test]
fn creation_uncertainty_and_receipts_prevent_duplicate_retry() {
    let mut state = Controller::default();
    let settings = snapshot().settings;
    let cmd = state
        .create_validated(identity().owner, settings.clone())
        .unwrap();
    state.absorb(Event::Created {
        token: cmd.token(),
        result: Err(Failure::Uncertain),
    });
    assert!(state
        .create_validated(identity().owner, settings.clone())
        .is_err());
    let mut other = inventory(8, vec![]);
    other.owner = ":1.9".into();
    other.profiles[0].owner = ":1.9".into();
    state.absorb(Event::Inventory(Ok(other)));
    assert!(state.creations[UUID].receipt.is_none());
    state.absorb(Event::Inventory(Ok(inventory(8, vec![]))));
    assert_eq!(state.creations[UUID].receipt, Some(identity()));
    assert!(state.create_validated(identity().owner, settings).is_err());
}
#[test]
fn field_view_maps_to_actions_without_widget_parsing_and_exposes_method_choices() {
    let mut state = loaded();
    state
        .set_field(
            &FieldId::Ip(Family::V4, IpField::Dns),
            FieldValue::Text("bad DNS".into()),
        )
        .unwrap();
    assert!(state.editor().unwrap().validate().is_err());
    let field = state
        .editor()
        .unwrap()
        .fields()
        .into_iter()
        .find(|f| f.id == FieldId::Ip(Family::V6, IpField::Method))
        .unwrap();
    assert!(
        matches!(field.value,FieldValue::Method{choices,..} if choices==[Method::Auto,Method::Manual,Method::Disabled])
    );
}
#[test]
fn capability_is_explicit_and_no_old_manager_fallback_is_available() {
    for v in ["1.0.0", "1.42.9", "nonsense", ""] {
        assert!(!transport::supports_editing(v));
    }
    for v in ["1.44.0", "1.46.2", "2.0.0"] {
        assert!(transport::supports_editing(v));
    }
}

fn fixture_profile(f: &mut crate::test_support::Fixture) -> ProfileIdentity {
    f.call("Seed", vec![c::ethernet("Lab", UUID, "eth0").unwrap()]);
    f.client.configuration_inventory().unwrap().profiles[0]
        .identity()
        .unwrap()
}
fn fixture_load(f: &mut crate::test_support::Fixture, p: &ProfileIdentity) -> Snapshot {
    match f.client.carry_profile(&Command::Load {
        token: 1,
        profile: p.clone(),
    }) {
        Event::Loaded { result: Ok(s), .. } => s,
        e => panic!("{e:?}"),
    }
}
#[test]
fn libnm_validates_dual_stack_profile_writes_and_save_sends_only_minimal_flags() {
    let mut f = crate::test_support::Fixture::new();
    let p = fixture_profile(&mut f);
    let s = fixture_load(&mut f, &p);
    let mut d = Draft::from_snapshot(&s);
    manual(
        &mut d,
        Family::V4,
        "192.0.2.10/24",
        "192.0.2.1",
        "192.0.2.53",
    );
    manual(
        &mut d,
        Family::V6,
        "2001:db8::10/64",
        "2001:db8::1",
        "2001:db8::53",
    );
    for family in [Family::V4, Family::V6] {
        d.edit(Edit::AddRoute(family)).unwrap();
        d.edit(Edit::Route(
            family,
            0,
            RouteField::Destination,
            if family == Family::V4 {
                "198.51.100.0/24"
            } else {
                "2001:db8:1::/64"
            }
            .into(),
        ))
        .unwrap();
        d.edit(Edit::Route(
            family,
            0,
            RouteField::NextHop,
            if family == Family::V4 {
                "192.0.2.1"
            } else {
                "2001:db8::1"
            }
            .into(),
        ))
        .unwrap();
        d.edit(Edit::Route(family, 0, RouteField::Metric, "12".into()))
            .unwrap();
    }
    let e = f.client.carry_profile(&Command::Save {
        token: 2,
        snapshot: Box::new(s),
        draft: Box::new(d),
    });
    assert!(
        matches!(
            e,
            Event::Saved {
                result: Ok(SaveReceipt {
                    snapshot: Some(_),
                    ..
                }),
                ..
            }
        ),
        "{e:?}"
    );
    assert_eq!(f.call("WriteFlags", vec![]).body[0].as_u64(), Some(0x41));
    assert!(!f
        .calls()
        .iter()
        .any(|call| call == "ActivateConnection" || call == "GetSecrets"));
}
#[test]
fn libnm_inventory_retains_restricted_profiles_and_active_connections_without_devices() {
    let mut f = crate::test_support::Fixture::new();
    let p = fixture_profile(&mut f);
    f.scenario("restricted-inventory");
    let i = f.client.configuration_inventory().unwrap();
    assert_eq!(i.profiles.len(), 2);
    assert_eq!(i.profiles[1].unreadable, Some(Failure::Permission));
    assert!(i.profiles[1].uuid.is_none());
    let e = f.client.carry_profile(&Command::Activate {
        token: 2,
        profile: p,
        device: "/".into(),
        specific_object: "/".into(),
    });
    assert!(matches!(
        e,
        Event::ActivationRequested { result: Ok(_), .. }
    ));
    let i = f.client.configuration_inventory().unwrap();
    assert_eq!(i.active.len(), 1);
    assert_eq!(i.active[0].state, 1);
    assert!(i.active[0].devices.is_empty());
}
#[test]
fn libnm_save_rejects_owner_uuid_version_and_old_service_without_mutating() {
    let mut f = crate::test_support::Fixture::new();
    let p = fixture_profile(&mut f);
    let s = fixture_load(&mut f, &p);
    let mut d = Draft::from_snapshot(&s);
    d.edit(Edit::Text(Family::V4, IpField::Dns, "192.0.2.53".into()))
        .unwrap();
    f.scenario("changed-version");
    assert!(matches!(
        f.client.carry_profile(&Command::Save {
            token: 2,
            snapshot: Box::new(s.clone()),
            draft: Box::new(d.clone())
        }),
        Event::Saved {
            result: Err(Failure::Changed),
            ..
        }
    ));
    f.scenario("old-manager");
    assert!(matches!(
        f.client.carry_profile(&Command::Load {
            token: 3,
            profile: p.clone()
        }),
        Event::Loaded {
            result: Err(Failure::UnsupportedVersion),
            ..
        }
    ));
    f.scenario("success");
    let wrong = ProfileIdentity {
        uuid: "other".into(),
        ..p.clone()
    };
    assert!(matches!(
        f.client.carry_profile(&Command::Load {
            token: 4,
            profile: wrong
        }),
        Event::Loaded {
            result: Err(Failure::Changed),
            ..
        }
    ));
    f.call("ReplaceOwner", vec![]);
    assert!(matches!(
        f.client.carry_profile(&Command::Save {
            token: 5,
            snapshot: Box::new(s),
            draft: Box::new(d)
        }),
        Event::Saved {
            result: Err(Failure::Changed),
            ..
        }
    ));
    assert!(!f.calls().iter().any(|call| call == "Update2"));
}
#[test]
fn libnm_credential_flags_survive_nonsecret_edits_without_enterprise_parsing() {
    let mut f = crate::test_support::Fixture::new();
    let mut settings = c::personal_wifi(
        "Campus",
        UUID,
        b"Campus",
        false,
        super::model::Security::Wpa2,
        &Secret("secret-passphrase".into()),
    )
    .unwrap();
    let mut security = settings.entry("802-11-wireless-security").unwrap().clone();
    c::remove(&mut security, "psk");
    replace(
        &mut security,
        "key-mgmt",
        Value::Str("wpa-eap".into()),
        true,
    );
    replace(&mut settings, "802-11-wireless-security", security, false);
    replace(
        &mut settings,
        "802-1x",
        Value::options([
            ("eap".into(), c::string_array(&["peap".into()])),
            ("identity".into(), Value::Str("account@example.test".into())),
            ("phase2-auth".into(), Value::Str("mschapv2".into())),
            ("password".into(), Value::Str("stored-secret".into())),
            ("password-flags".into(), Value::U32(0)),
            ("private-key-password-flags".into(), Value::U32(2)),
            (
                "domain-suffix-match".into(),
                Value::Str("radius.example.test".into()),
            ),
        ]),
        false,
    );
    f.call("Seed", vec![settings]);
    let p = f.client.configuration_inventory().unwrap().profiles[0]
        .identity()
        .unwrap();
    let s = fixture_load(&mut f, &p);
    let before = s.settings.entry("802-1x").unwrap().clone();
    let mut d = Draft::from_snapshot(&s);
    d.edit(Edit::Text(Family::V4, IpField::Dns, "192.0.2.53".into()))
        .unwrap();
    let e = f.client.carry_profile(&Command::Save {
        token: 2,
        snapshot: Box::new(s),
        draft: Box::new(d),
    });
    assert!(matches!(e, Event::Saved { result: Ok(_), .. }), "{e:?}");
    assert_eq!(f.written().entry("802-1x"), Some(&before));
    assert!(!f
        .calls()
        .iter()
        .any(|call| call == "GetSecrets" || call == "Register"));
}
#[test]
fn libnm_validates_generic_create_and_receipt_then_exact_deactivation_and_delete() {
    let mut f = crate::test_support::Fixture::new();
    let owner = f.client.network_manager_owner().unwrap();
    let cmd = Command::Create {
        token: 1,
        owner,
        settings: c::personal_wifi(
            "Hidden",
            UUID,
            b"Hidden",
            true,
            super::model::Security::Wpa3,
            &Secret("secret-passphrase".into()),
        )
        .unwrap(),
    };
    let Event::Created { result: Ok(p), .. } = f.client.carry_profile(&cmd) else {
        panic!("creation failed")
    };
    assert_eq!(f.call("WriteFlags", vec![]).body[0].as_u64(), Some(1));
    let s = fixture_load(&mut f, &p);
    let Event::ActivationRequested { result: Ok(a), .. } =
        f.client.carry_profile(&Command::Activate {
            token: 2,
            profile: p,
            device: "/".into(),
            specific_object: "/".into(),
        })
    else {
        panic!("activation request")
    };
    let wrong = ActiveIdentity {
        path: "/wrong".into(),
        ..a.clone()
    };
    assert!(matches!(
        f.client.carry_profile(&Command::Deactivate {
            token: 3,
            active: wrong
        }),
        Event::DeactivationRequested {
            result: Err(Failure::Changed),
            ..
        }
    ));
    assert!(matches!(
        f.client.carry_profile(&Command::Deactivate {
            token: 4,
            active: a
        }),
        Event::DeactivationRequested { result: Ok(_), .. }
    ));
    assert!(matches!(
        f.client.carry_profile(&Command::Delete {
            token: 5,
            snapshot: Box::new(s)
        }),
        Event::Deleted { result: Ok(_), .. }
    ));
    assert!(f
        .client
        .configuration_inventory()
        .unwrap()
        .profiles
        .is_empty());
    assert!(!f.calls().iter().any(|call| call == "Disconnect"));
}

#[test]
fn vanished_activation_is_terminal_after_a_later_complete_same_owner_inventory() {
    let mut state = loaded();
    let command = state.activate(&identity(), "/".into(), "/".into()).unwrap();
    state.absorb(Event::ActivationRequested {
        token: command.token(),
        result: Ok(active("/active/1", 1).identity),
    });
    state.absorb(Event::Inventory(Ok(inventory(8, vec![]))));
    assert_eq!(
        state.operation(&identity(), Operation::Activate),
        Progress::Failed(Failure::Refused)
    );
    assert_eq!(state.close_state(), CloseState::Clean);
    assert!(state.activate(&identity(), "/".into(), "/".into()).is_ok());
}
#[test]
fn uncertain_create_requires_unambiguous_complete_readable_evidence() {
    let mut state = Controller::default();
    let command = state
        .create_validated(identity().owner, snapshot().settings)
        .unwrap();
    state.absorb(Event::Created {
        token: command.token(),
        result: Err(Failure::Uncertain),
    });
    let mut ambiguous = inventory(8, vec![]);
    let mut duplicate = ambiguous.profiles[0].clone();
    duplicate.path = "/second".into();
    ambiguous.profiles.push(duplicate);
    state.absorb(Event::Inventory(Ok(ambiguous)));
    assert!(state.creations[UUID].receipt.is_none());
    let mut unreadable = inventory(8, vec![]);
    let mut restricted = unreadable.profiles[0].clone();
    restricted.uuid = None;
    restricted.path = "/restricted".into();
    restricted.unreadable = Some(Failure::Permission);
    unreadable.profiles.push(restricted);
    state.absorb(Event::Inventory(Ok(unreadable)));
    assert!(state.creations[UUID].receipt.is_none());
}
#[test]
fn regular_descriptions_read_unchanged_profiles_once_but_guarded_inventory_is_fresh() {
    let mut f = crate::test_support::Fixture::new();
    f.client.set_configuration_enabled(true);
    fixture_profile(&mut f);
    let before = f.calls().iter().filter(|c| *c == "GetSettings").count();
    f.client.describe().unwrap();
    let first = f.calls().iter().filter(|c| *c == "GetSettings").count();
    assert!(first <= before + 1);
    f.client.describe().unwrap();
    assert_eq!(
        f.calls().iter().filter(|c| *c == "GetSettings").count(),
        first
    );
    f.scenario("changed-version");
    f.client.describe().unwrap();
    let changed = f.calls().iter().filter(|c| *c == "GetSettings").count();
    assert_eq!(changed, first + 1);
    f.client.configuration_inventory().unwrap();
    assert_eq!(
        f.calls().iter().filter(|c| *c == "GetSettings").count(),
        changed + 1
    );
    f.scenario("deny-load");
    let p = ProfileIdentity {
        owner: f.client.network_manager_owner().unwrap(),
        ..identity()
    };
    assert!(matches!(
        f.client.carry_profile(&Command::Load {
            token: 77,
            profile: p
        }),
        Event::Loaded {
            result: Err(Failure::Permission),
            ..
        }
    ));
    f.client.describe().unwrap();
    assert!(
        matches!(f.client.take_configuration_events().last(),Some(Event::Inventory(Ok(i))) if i.profiles[0].unreadable==Some(Failure::Permission))
    );
}
#[test]
fn a_post_dispatch_protocol_failure_blocks_a_normal_creation_retry() {
    let error = transport::remote_failure(
        seeddesk_app_services::dbus::Error::Protocol("malformed reply containing a secret".into()),
        true,
    );
    assert_eq!(error, Failure::Uncertain);
    let mut state = Controller::default();
    let settings = snapshot().settings;
    let command = state
        .create_validated(identity().owner, settings.clone())
        .unwrap();
    state.absorb(Event::Created {
        token: command.token(),
        result: Err(error),
    });
    assert!(state.create_validated(identity().owner, settings).is_err());
    assert!(!format!("{:?}", state.creations[UUID]).contains("secret"));
}

#[test]
fn session_descriptions_do_not_read_all_profiles_or_publish_configuration_inventory() {
    let mut f = crate::test_support::Fixture::new();
    fixture_profile(&mut f);
    let before = f.calls().iter().filter(|c| *c == "ListConnections").count();
    f.client.describe().unwrap();
    assert_eq!(
        f.calls().iter().filter(|c| *c == "ListConnections").count(),
        before
    );
    assert!(f.client.take_configuration_events().is_empty());
    f.client.set_configuration_enabled(true);
    f.client.describe().unwrap();
    assert_eq!(
        f.calls().iter().filter(|c| *c == "ListConnections").count(),
        before + 1
    );
    assert!(matches!(
        f.client.take_configuration_events().last(),
        Some(Event::Inventory(Ok(_)))
    ));
}

#[test]
fn service_loss_settles_requested_activation_and_recovers_only_exact_observed_identity() {
    let mut state = loaded();
    let command = state.activate(&identity(), "/".into(), "/".into()).unwrap();
    let wanted = active("/active/1", 1).identity;
    state.absorb(Event::ActivationRequested {
        token: command.token(),
        result: Ok(wanted.clone()),
    });
    assert!(state.has_pending_operations());
    state.service_lost();
    assert!(!state.has_pending_operations());
    assert_eq!(
        state.operation(&identity(), Operation::Activate),
        Progress::Failed(Failure::Uncertain)
    );
    state.absorb(Event::Inventory(Ok(inventory(
        8,
        vec![active("/active/1", 2)],
    ))));
    assert_eq!(
        state.operation(&identity(), Operation::Activate),
        Progress::Connected(wanted)
    );
}
#[test]
fn close_prioritizes_pending_operations_even_without_editors_or_with_dirty_drafts() {
    let mut state = Controller::default();
    let command = state.activate(&identity(), "/".into(), "/".into()).unwrap();
    assert!(state.editors.is_empty());
    assert!(state.has_pending_operations());
    assert_eq!(state.close_state(), CloseState::OperationsPending);
    state.absorb(Event::ActivationRequested {
        token: command.token(),
        result: Err(Failure::Permission),
    });
    assert!(!state.has_pending_operations());
    let mut state = loaded();
    state.edit(Edit::Name("Dirty".into())).unwrap();
    let save = state.save(&identity()).unwrap();
    assert_eq!(state.close_state(), CloseState::OperationsPending);
    state.service_lost();
    assert_eq!(state.close_state(), CloseState::Unsaved);
    assert_eq!(state.editor().unwrap().draft.name, "Dirty");
    // Loss did not cancel the worker or invalidate a later durable save receipt.
    absorb_saved(&mut state, &save, Ok(None));
    assert_eq!(
        state.operation(&identity(), Operation::Save),
        Progress::Succeeded
    );
    assert!(!state.editor().unwrap().is_dirty());
}
#[test]
fn unavailable_inventory_cannot_leave_requested_activation_pending_forever() {
    let mut state = loaded();
    let command = state.activate(&identity(), "/".into(), "/".into()).unwrap();
    state.absorb(Event::ActivationRequested {
        token: command.token(),
        result: Ok(active("/active/1", 1).identity),
    });
    state.absorb(Event::Inventory(Err(Failure::Unavailable)));
    assert!(!state.has_pending_operations());
    assert_eq!(
        state.operation(&identity(), Operation::Activate),
        Progress::Failed(Failure::Uncertain)
    );
    assert!(state.activate(&identity(), "/".into(), "/".into()).is_err());
}

#[test]
fn uncertain_operations_block_cross_operation_retries_even_without_an_editor() {
    let mut state = Controller::default();
    let active = active("/active/1", 2).identity;
    let command = state.deactivate(&active).unwrap();
    state.absorb(Event::DeactivationRequested {
        token: command.token(),
        result: Err(Failure::Uncertain),
    });
    assert_eq!(state.deactivate(&active), Err(Failure::Uncertain));
    assert_eq!(
        state.activate(&identity(), "/".into(), "/".into()),
        Err(Failure::Uncertain)
    );
    let mut state = Controller::default();
    let command = state.activate(&identity(), "/".into(), "/".into()).unwrap();
    state.service_lost();
    assert_eq!(
        state.activate(&identity(), "/".into(), "/".into()),
        Err(Failure::Uncertain)
    );
    // The original token is still accepted if its definite outcome arrives late.
    state.absorb(Event::ActivationRequested {
        token: command.token(),
        result: Err(Failure::Permission),
    });
    assert!(state.activate(&identity(), "/".into(), "/".into()).is_ok());
}
#[test]
fn activation_rejects_stale_or_conflicting_editor_snapshots() {
    let mut state = loaded();
    state.service_lost();
    assert_eq!(
        state.activate(&identity(), "/".into(), "/".into()),
        Err(Failure::Changed)
    );
    let mut state = loaded();
    state.absorb(Event::Inventory(Ok(inventory(9, vec![]))));
    assert_eq!(
        state.activate(&identity(), "/".into(), "/".into()),
        Err(Failure::Changed)
    );
}

#[test]
fn save_before_close_preflights_uncertainty_without_stranding_unsent_commands() {
    let mut state = loaded();
    let other_uuid = "6f8c402e-5c67-47e2-a71b-503d703915a2";
    let other = ProfileIdentity {
        path: "/org/freedesktop/NetworkManager/Settings/2".into(),
        uuid: other_uuid.into(),
        ..identity()
    };
    let load = state.select(other.clone()).unwrap();
    state.absorb(Event::Loaded {
        token: load.token(),
        result: Ok(Snapshot {
            identity: other.clone(),
            version: 8,
            settings: c::ethernet("Other", other_uuid, "eth1").unwrap(),
        }),
    });
    state.edit(Edit::Name("Other changed".into())).unwrap();
    state.select(identity());
    state.edit(Edit::Name("Changed".into())).unwrap();
    let active = ActiveIdentity {
        owner: other.owner.clone(),
        profile_path: other.path.clone(),
        uuid: other.uuid.clone(),
        path: "/active/2".into(),
    };
    let stop = state.deactivate(&active).unwrap();
    state.absorb(Event::DeactivationRequested {
        token: stop.token(),
        result: Err(Failure::Uncertain),
    });
    assert_eq!(state.save_before_close(), Err(Failure::Uncertain));
    assert_eq!(
        state.operation(&identity(), Operation::Save),
        Progress::Idle
    );
    assert_eq!(state.operation(&other, Operation::Save), Progress::Idle);
}

#[test]
fn explicit_discard_reload_allows_a_new_guarded_save_after_uncertainty_and_preserves_unknown_settings(
) {
    for fresh_version in [8, 9] {
        let mut state = loaded();
        state.edit(Edit::Name("Uncertain old edit".into())).unwrap();
        let save = state.save(&identity()).unwrap();
        absorb_saved(&mut state, &save, Err(Failure::Uncertain));
        assert_eq!(state.save(&identity()), Err(Failure::Uncertain));
        let reload = state.reload(&identity(), true).unwrap();
        let mut fresh = snapshot();
        fresh.version = fresh_version;
        replace(
            &mut fresh.settings,
            "future-device",
            Value::options([("opaque-policy".into(), Value::U64(77))]),
            false,
        );
        absorb_loaded(&mut state, &reload, Ok(fresh.clone()));
        assert_eq!(
            state.operation(&identity(), Operation::Save),
            Progress::Idle
        );
        assert!(!state.has_pending_operations());
        state
            .edit(Edit::Text(Family::V4, IpField::Dns, "192.0.2.53".into()))
            .unwrap();
        let Command::Save {
            snapshot: sent,
            draft,
            ..
        } = state.save(&identity()).unwrap()
        else {
            panic!("intentional guarded save")
        };
        assert_eq!(sent.version, fresh_version);
        assert_eq!(sent.identity, identity());
        assert_eq!(
            draft.patched(&sent).unwrap().entry("future-device"),
            fresh.settings.entry("future-device")
        );
    }
}
#[test]
fn a_foreign_or_unversioned_reload_cannot_clear_save_uncertainty() {
    for invalid in [
        Snapshot {
            identity: ProfileIdentity {
                owner: ":1.9".into(),
                ..identity()
            },
            ..snapshot()
        },
        Snapshot {
            version: 0,
            ..snapshot()
        },
        Snapshot {
            version: 7,
            ..snapshot()
        },
    ] {
        let mut state = loaded();
        let save = state.save(&identity()).unwrap();
        absorb_saved(&mut state, &save, Err(Failure::Uncertain));
        let reload = state.reload(&identity(), true).unwrap();
        absorb_loaded(&mut state, &reload, Ok(invalid));
        assert_eq!(
            state.operation(&identity(), Operation::Save),
            Progress::Failed(Failure::Uncertain)
        );
        assert_eq!(state.save(&identity()), Err(Failure::Uncertain));
    }
}
#[test]
fn a_present_snapshot_does_not_prove_an_uncertain_delete_or_activation_terminated() {
    let mut state = loaded();
    let delete = state.delete(&identity(), false).unwrap();
    state.absorb(Event::Deleted {
        token: delete.token(),
        result: Err(Failure::Uncertain),
    });
    let reload = state.reload(&identity(), true).unwrap();
    absorb_loaded(&mut state, &reload, Ok(snapshot()));
    assert_eq!(state.delete(&identity(), false), Err(Failure::Uncertain));
    assert_eq!(
        state.activate(&identity(), "/".into(), "/".into()),
        Err(Failure::Uncertain)
    );
}

#[test]
fn explicit_save_recovery_survives_a_failed_or_superseded_reload() {
    let mut state = loaded();
    let save = state.save(&identity()).unwrap();
    absorb_saved(&mut state, &save, Err(Failure::Uncertain));
    let failed = state.reload(&identity(), true).unwrap();
    absorb_loaded(&mut state, &failed, Err(Failure::Unavailable));
    let first = state.reload(&identity(), true).unwrap();
    let latest = state.reload(&identity(), true).unwrap();
    absorb_loaded(&mut state, &first, Ok(snapshot()));
    assert_eq!(
        state.operation(&identity(), Operation::Save),
        Progress::Failed(Failure::Uncertain)
    );
    absorb_loaded(&mut state, &latest, Ok(snapshot()));
    assert_eq!(
        state.operation(&identity(), Operation::Save),
        Progress::Idle
    );
    state.select(identity());
    state
        .edit(Edit::Name("New deliberate edit".into()))
        .unwrap();
    assert!(state.save(&identity()).is_ok());
}

#[test]
fn ordinary_read_and_inventory_refresh_do_not_authorize_retry_of_an_uncertain_save() {
    let mut state = loaded();
    let save = state.save(&identity()).unwrap();
    absorb_saved(&mut state, &save, Err(Failure::Uncertain));
    let reload = state.reload(&identity(), false).unwrap();
    absorb_loaded(&mut state, &reload, Ok(snapshot()));
    state.absorb(Event::Inventory(Ok(inventory(8, vec![]))));
    assert_eq!(state.save(&identity()), Err(Failure::Uncertain));
    assert_eq!(
        state.operation(&identity(), Operation::Save),
        Progress::Failed(Failure::Uncertain)
    );
}
