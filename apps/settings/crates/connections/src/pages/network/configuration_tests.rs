//! Deterministic orchestration tests: actual controllers and injected receipts.
use super::configuration_ui::test_support::{make_identity, make_inventory, make_snapshot};
use super::{
    configuration as c,
    configuration_app::{Action, CloseState, Configuration, Form, NewKind, WireGuardEdit},
    configuration_view::{InputTarget, InputValue},
    enterprise::Secret,
    nm,
    profile_client::{Command, Operation, SaveReceipt},
    profile_state::{BasicEdit, Progress},
};
#[allow(unused_imports)]
use crate::pages::network::enterprise::MethodPresentation as _;
#[allow(unused_imports)]
use crate::pages::network::model::{
    DevicePresentation as _, KindPresentation as _, NetworkPresentation as _,
    ReachPresentation as _, SecurityPresentation as _, StatePresentation as _,
};
use seeddesk_app_storage::owned_work::RunWorkers;
const UUID: &str = "6f8c402e-5c67-47e2-a71b-503d703915a1";
fn identity() -> c::ProfileIdentity {
    make_identity(":1.4", UUID)
}
fn snapshot() -> c::Snapshot {
    make_snapshot(identity())
}
fn inventory() -> c::Inventory {
    make_inventory(&identity())
}
fn loaded() -> Configuration {
    let mut m = Configuration::default();
    m.absorb(c::Event::Inventory(Ok(inventory())));
    m.act(Action::Select(identity()));
    let cmd = m.take_commands().remove(0).command;
    m.absorb(c::Event::Loaded {
        token: cmd.token(),
        result: Ok(snapshot()),
    });
    m
}
fn basic() -> Configuration {
    let mut m = Configuration::default();
    m.absorb(c::Event::Inventory(Ok(inventory())));
    m.opened(NewKind::Wifi, UUID.into(), None).unwrap();
    for e in [
        BasicEdit::Name("Mine".into()),
        BasicEdit::Ssid("private ssid".into()),
        BasicEdit::Secret(Secret("retained-private-passphrase".into())),
    ] {
        m.act(Action::Basic(UUID.into(), e));
    }
    m
}
fn edit(m: &mut Configuration, edit: c::Edit) {
    m.act(Action::Edit(
        m.profiles.selected.clone().unwrap(),
        m.profile_revision,
        edit,
    ));
}
fn wireguard(m: &mut Configuration, uuid: String, edit: WireGuardEdit) {
    let revision = m.forms[&uuid].revision;
    m.act(Action::WireGuard(uuid, revision, edit));
}
#[track_caller]
fn profile_field_target(m: &Configuration, id: super::profile_state::FieldId) -> InputTarget {
    m.view()
        .selected
        .unwrap()
        .fields
        .into_iter()
        .find(|f| {
            matches!(
                &f.target,
                InputTarget::Profile(_, _, field) if field.id == id
            )
        })
        .unwrap()
        .target
}
#[track_caller]
fn reload_control(
    controls: Vec<super::configuration_view::Control>,
) -> super::configuration_view::Control {
    controls
        .into_iter()
        .find(|c| matches!(c.action, Action::Reload { discard: true, .. }))
        .unwrap()
}
#[test]
fn routing_and_failed_dispatch_complete_exact_request_and_preserve_dirty_input() {
    let mut m = loaded();
    edit(&mut m, c::Edit::Name("Mine".into()));
    m.act(Action::Save(identity()));
    let command = m.take_commands().remove(0).command;
    assert_eq!(m.close_state(), CloseState::Pending);
    m.dispatch_failed(&command);
    assert_eq!(
        m.profiles.operation(&identity(), Operation::Save),
        Progress::Failed(c::Failure::Unavailable)
    );
    assert_eq!(m.profiles.editor().unwrap().draft.name, "Mine");
    assert_eq!(m.close_state(), CloseState::Unsaved);
}
#[test]
fn foreign_create_token_cannot_clear_secrets_and_definite_retry_reuses_uuid() {
    let mut m = basic();
    m.act(Action::Submit(UUID.into()));
    let first = m.take_commands().remove(0).command;
    let Command::Create { settings, .. } = &first else {
        panic!()
    };
    assert_eq!(
        nm::text(settings.entry("connection").unwrap(), "uuid"),
        UUID
    );
    m.absorb(c::Event::Created {
        token: first.token() + 1,
        result: Ok(identity()),
    });
    assert_eq!(m.close_state(), CloseState::Pending);
    m.dispatch_failed(&first);
    let Form::Basic(f) = &m.forms[UUID].form else {
        panic!()
    };
    assert_eq!(f.secret.0, "retained-private-passphrase");
    m.act(Action::Submit(UUID.into()));
    let second = m.take_commands().remove(0).command;
    assert_ne!(first.token(), second.token());
    let Command::Create { settings, .. } = second else {
        panic!()
    };
    assert_eq!(
        nm::text(settings.entry("connection").unwrap(), "uuid"),
        UUID
    );
}
#[test]
fn cancel_clears_credentials_but_late_saved_receipt_remains_without_rollback() {
    let mut m = basic();
    m.act(Action::Submit(UUID.into()));
    let token = m.take_commands().remove(0).command.token();
    m.act(Action::Cancel(UUID.into()));
    let Form::Basic(f) = &m.forms[UUID].form else {
        panic!()
    };
    assert!(f.secret.0.is_empty());
    assert_eq!(m.close_state(), CloseState::Pending);
    m.absorb(c::Event::Created {
        token,
        result: Ok(identity()),
    });
    assert_eq!(m.profiles.creations[UUID].receipt, Some(identity()));
    assert_eq!(m.view().drafts[0].receipt, Some(identity()));
    assert_eq!(m.close_state(), CloseState::Clean);
    assert!(m.take_commands().is_empty());
}
#[test]
fn uncertainty_locks_creation_until_exact_inventory_receipt_and_never_retries() {
    let mut m = basic();
    m.act(Action::Submit(UUID.into()));
    let cmd = m.take_commands().remove(0).command;
    m.absorb(cmd.failed(c::Failure::Uncertain));
    m.act(Action::Submit(UUID.into()));
    assert!(m.take_commands().is_empty());
    let mut foreign = inventory();
    foreign.owner = ":1.8".into();
    m.absorb(c::Event::Inventory(Ok(foreign)));
    assert!(m.profiles.creations[UUID].receipt.is_none());
    m.absorb(c::Event::Inventory(Ok(inventory())));
    assert_eq!(m.profiles.creations[UUID].receipt, Some(identity()));
    let Form::Basic(f) = &m.forms[UUID].form else {
        panic!()
    };
    assert!(f.secret.0.is_empty());
}
#[test]
fn wireguard_malformed_numeric_input_is_retained_and_fields_build_typed_actions() {
    let mut m = Configuration::default();
    m.opened(NewKind::WireGuard, UUID.into(), None).unwrap();
    wireguard(
        &mut m,
        UUID.into(),
        WireGuardEdit::ListenPort("not a port".into()),
    );
    m.act(Action::Submit(UUID.into()));
    assert!(m.error.is_some());
    let Form::WireGuard(f) = &m.forms[UUID].form else {
        panic!()
    };
    assert_eq!(f.draft().listen_port, "not a port");
    let view = m.view();
    let field = view.drafts[0]
        .fields
        .iter()
        .find(|f| f.label == "Listen port")
        .unwrap();
    let action = field
        .target
        .action(InputValue::Text("51820".into()))
        .unwrap();
    m.act(action);
    let Form::WireGuard(f) = &m.forms[UUID].form else {
        panic!()
    };
    assert_eq!(f.draft().listen_port, "51820");
}
#[test]
fn wireguard_form_uses_controller_token_and_late_receipt_after_cancel() {
    let mut m = Configuration::default();
    m.absorb(c::Event::Inventory(Ok(inventory())));
    m.opened(NewKind::WireGuard, UUID.into(), None).unwrap();
    let key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE=";
    for e in [
        WireGuardEdit::Name("Tunnel".into()),
        WireGuardEdit::Interface("wg0".into()),
        WireGuardEdit::PrivateKey(Secret(key.into())),
        WireGuardEdit::Addresses("10.0.0.2/24".into()),
        WireGuardEdit::Peer(
            0,
            super::configuration_app::PeerEdit::PublicKey(
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAI=".into(),
            ),
        ),
        WireGuardEdit::Peer(
            0,
            super::configuration_app::PeerEdit::AllowedIps("0.0.0.0/0".into()),
        ),
    ] {
        wireguard(&mut m, UUID.into(), e);
    }
    m.act(Action::Submit(UUID.into()));
    assert!(m.error.is_none(), "{:?}", m.error);
    let cmd = m.take_commands().remove(0).command;
    let Form::WireGuard(f) = &m.forms[UUID].form else {
        panic!()
    };
    assert_eq!(f.pending(), Some(cmd.token()));
    m.act(Action::Cancel(UUID.into()));
    m.absorb(c::Event::Created {
        token: cmd.token(),
        result: Ok(identity()),
    });
    let Form::WireGuard(f) = &m.forms[UUID].form else {
        panic!()
    };
    assert!(f.draft().private_key.0.is_empty());
    assert_eq!(f.saved, Some((identity().path, UUID.into())));
    assert!(f.status.as_ref().unwrap().contains("before cancellation"));
}
#[test]
fn save_changes_saved_state_only_and_reconnect_is_explicit() {
    let mut m = loaded();
    edit(&mut m, c::Edit::Name("Mine".into()));
    m.act(Action::Save(identity()));
    let cmd = m.take_commands().remove(0).command;
    m.absorb(c::Event::Saved {
        token: cmd.token(),
        result: Ok(SaveReceipt {
            identity: identity(),
            snapshot: None,
        }),
    });
    assert!(m.take_commands().is_empty());
    assert!(m.profiles.editor().unwrap().needs_reload);
    assert_eq!(m.close_state(), CloseState::Clean);
}
#[test]
fn requested_activation_is_not_connected_and_service_loss_releases_close_wait() {
    let mut m = loaded();
    m.act(Action::Reconnect {
        profile: identity(),
        device: "/".into(),
    });
    let cmd = m.take_commands().remove(0).command;
    let a = c::ActiveIdentity {
        owner: identity().owner,
        path: "/org/freedesktop/NetworkManager/ActiveConnection/9".into(),
        uuid: UUID.into(),
        profile_path: identity().path,
    };
    m.absorb(c::Event::ActivationRequested {
        token: cmd.token(),
        result: Ok(a.clone()),
    });
    assert_eq!(
        m.profiles.operation(&identity(), Operation::Activate),
        Progress::Requested(a)
    );
    assert_eq!(m.close_state(), CloseState::Pending);
    m.absorb(c::Event::Inventory(Err(c::Failure::Unavailable)));
    assert_ne!(m.close_state(), CloseState::Pending);
    assert!(matches!(
        m.profiles.operation(&identity(), Operation::Activate),
        Progress::Failed(c::Failure::Uncertain)
    ));
}
#[test]
fn language_refresh_keeps_secrets_raw_input_and_pending_operations() {
    let mut m = basic();
    m.act(Action::Submit(UUID.into()));
    let cmd = m.take_commands().remove(0).command;
    let before = m.close_state();
    m.set_language(seeddesk_locale::Language::German);
    assert_eq!(m.close_state(), before);
    assert_eq!(m.view().drafts[0].title, "Neues WLAN-Profil");
    let Form::Basic(f) = &m.forms[UUID].form else {
        panic!()
    };
    assert_eq!(f.secret.0, "retained-private-passphrase");
    m.dispatch_failed(&cmd);
    assert!(m.view().drafts[0]
        .message
        .as_ref()
        .unwrap()
        .contains("nicht erreichbar"));
}
#[test]
fn restricted_inventory_and_global_active_instances_are_independent_of_machine() {
    let mut m = Configuration::default();
    let mut i = inventory();
    i.profiles.push(c::ProfileEntry {
        owner: i.owner.clone(),
        path: "/restricted".into(),
        uuid: None,
        name: None,
        kind: None,
        vpn_service_type: None,
        version: None,
        unreadable: Some(c::Failure::Permission),
    });
    i.active.push(c::ActiveConnection {
        identity: c::ActiveIdentity {
            owner: i.owner.clone(),
            path: "/active".into(),
            uuid: UUID.into(),
            profile_path: identity().path,
        },
        name: "Tunnel".into(),
        kind: "vpn".into(),
        state: 2,
        devices: vec![],
    });
    m.absorb(c::Event::Inventory(Ok(i)));
    let v = m.view();
    assert_eq!(v.profiles.len(), 2);
    assert_eq!(v.active.len(), 1);
    assert!(v.profiles[1].identity.is_none());
    assert!(v.profiles[1].unavailable.is_some());
}
#[test]
fn no_nm_proxy_load_save_and_close_receipts_use_owned_workers() {
    let directory = seeddesk_app_storage::test_support::Directory::new("network-proxy");
    let workers = RunWorkers::default();
    let mut m = Configuration::default();
    m.proxy = super::proxy_preferences::ProxyWorker::with_store_and_workers(
        super::proxy_preferences::Store::at(directory.join("proxy.json")),
        workers.clone(),
    );
    assert!(m.profiles.inventory.is_none());
    assert!(m.proxy.model().is_none());
    m.act(Action::ProxyLoad);
    workers.clone().finish();
    m.poll();
    assert!(m.proxy.model().is_some());
    m.act(Action::ProxyMode(
        super::proxy_preferences::ProxyMode::Direct,
    ));
    assert_eq!(m.close_state(), CloseState::Unsaved);
    m.act(Action::ProxySave);
    assert_eq!(m.close_state(), CloseState::Pending);
    m.act(Action::DiscardAll);
    assert!(m.error.is_some());
    assert_eq!(m.close_state(), CloseState::Pending);
    workers.clone().finish();
    m.poll();
    assert_eq!(m.close_state(), CloseState::Clean);
    assert!(m.proxy_error.is_none());
    workers.finish();
}
#[test]
fn profile_field_and_collection_actions_need_no_gui_parsing() {
    let mut m = loaded();
    edit(&mut m, c::Edit::Method(c::Family::V4, c::Method::Manual));
    let target = profile_field_target(&m, super::profile_state::FieldId::Name);
    m.act(
        target
            .action(InputValue::Text("New raw name".into()))
            .unwrap(),
    );
    edit(&mut m, c::Edit::AddAddress(c::Family::V4));
    edit(
        &mut m,
        c::Edit::Address(c::Family::V4, 0, "malformed/999".into()),
    );
    assert_eq!(
        m.profiles.editor().unwrap().draft.ipv4.addresses[0].cidr,
        "malformed/999"
    );
    m.act(Action::Save(identity()));
    assert!(m.error.is_some());
    assert!(m.take_commands().is_empty());
}

#[test]
fn saving_an_openvpn_profile_keeps_its_whole_vpn_section() {
    use seeddesk_app_services::dbus::Value;
    let mut f = seeddesk_app_network_manager::test_support::Fixture::new();
    let mut settings = snapshot().settings;
    let mut connection = settings.entry("connection").unwrap().clone();
    super::enterprise::replace(&mut connection, "type", Value::Str("vpn".into()), true);
    super::enterprise::replace(&mut connection, "autoconnect", Value::Bool(true), true);
    super::enterprise::replace(&mut settings, "connection", connection, false);
    let vpn = Value::options([
        (
            "service-type".into(),
            Value::Str("org.freedesktop.NetworkManager.openvpn".into()),
        ),
        ("persistent".into(), Value::Bool(true)),
        (
            "data".into(),
            Value::Array {
                element: "{ss}".into(),
                items: vec![
                    Value::DictEntry(
                        Box::new(Value::Str("ca".into())),
                        Box::new(Value::Str("/home/me/.cert/nm-openvpn/lab-ca.pem".into())),
                    ),
                    Value::DictEntry(
                        Box::new(Value::Str("password-flags".into())),
                        Box::new(Value::Str("1".into())),
                    ),
                    Value::DictEntry(
                        Box::new(Value::Str("unknown-option".into())),
                        Box::new(Value::Str("retained".into())),
                    ),
                ],
            },
        ),
    ]);
    super::enterprise::replace(&mut settings, "vpn", vpn.clone(), false);
    f.call("Seed", vec![settings]);
    let profile = f.client.configuration_inventory().unwrap().profiles[0]
        .identity()
        .unwrap();
    let c::Event::Loaded {
        result: Ok(snapshot),
        ..
    } = f.client.carry_profile(&Command::Load { token: 1, profile })
    else {
        panic!("guarded pre-edit profile read failed")
    };
    // Compare the service's full section across the edit. D-Bus dictionary
    // entry order can differ from the locally constructed fixture value.
    let before_vpn = snapshot.settings.entry("vpn").unwrap().clone();
    for key in ["service-type", "persistent", "data"] {
        assert_eq!(before_vpn.entry(key), vpn.entry(key));
    }
    let mut draft = c::Draft::from_snapshot(&snapshot);
    draft.edit(c::Edit::Autoconnect(false)).unwrap();
    assert!(matches!(
        f.client.carry_profile(&Command::Save {
            token: 2,
            snapshot: Box::new(snapshot),
            draft: Box::new(draft),
        }),
        c::Event::Saved { result: Ok(_), .. }
    ));
    assert_eq!(f.written().entry("vpn"), Some(&before_vpn));
    assert_eq!(
        nm::flag(f.written().entry("connection").unwrap(), "autoconnect"),
        Some(false)
    );
    assert!(!f
        .calls()
        .iter()
        .any(|c| c == "GetSecrets" || c == "ActivateConnection" || c == "Delete"));
}

#[test]
fn an_existing_vpn_service_uses_the_nm_identity_guard() {
    use seeddesk_app_services::dbus::Value;
    let mut m = loaded();
    let mut i = inventory();
    i.profiles[0].kind = Some("vpn".into());
    i.profiles[0].vpn_service_type = Some("org.example.InstalledVpn".into());
    m.absorb(c::Event::Inventory(Ok(i)));
    m.act(Action::StartTunnel(identity()));
    assert!(m.error.is_none());
    let dispatch = m.take_commands().remove(0);
    assert_eq!(
        dispatch.guard,
        Some(super::vpn_client::Guard::Tunnel(nm::vpn::TunnelKind::Vpn))
    );
    let mut f = seeddesk_app_network_manager::test_support::Fixture::new();
    let mut settings = snapshot().settings;
    let mut connection = settings.entry("connection").unwrap().clone();
    super::enterprise::replace(&mut connection, "type", Value::Str("vpn".into()), true);
    super::enterprise::replace(&mut settings, "connection", connection, false);
    super::enterprise::replace(
        &mut settings,
        "vpn",
        Value::options([(
            "service-type".into(),
            Value::Str("org.example.InstalledVpn".into()),
        )]),
        false,
    );
    f.call("Seed", vec![settings]);
    let p = f.client.configuration_inventory().unwrap().profiles[0]
        .identity()
        .unwrap();
    let command = Command::Activate {
        token: 21,
        profile: p,
        device: "/".into(),
        specific_object: "/".into(),
    };
    assert!(matches!(
        super::vpn_client::guarded(
            &mut f.client,
            &command,
            &super::vpn_client::Guard::Tunnel(nm::vpn::TunnelKind::Vpn)
        ),
        c::Event::ActivationRequested { result: Ok(_), .. }
    ));
    assert!(!f.calls().iter().any(|c| c == "GetSecrets"));
}

#[test]
fn retained_profile_field_cannot_edit_a_different_selection() {
    let mut m = loaded();
    let target = profile_field_target(&m, super::profile_state::FieldId::Name);
    let mut other = identity();
    other.path = "/org/freedesktop/NetworkManager/Settings/2".into();
    other.uuid = "ba07bfce-27dd-4567-af0c-18d220bcbb78".into();
    m.act(Action::Select(other.clone()));
    let cmd = m.take_commands().remove(0).command;
    let mut s = snapshot();
    s.identity = other.clone();
    m.absorb(c::Event::Loaded {
        token: cmd.token(),
        result: Ok(s),
    });
    m.act(
        target
            .action(InputValue::Text("wrong target".into()))
            .unwrap(),
    );
    assert_eq!(m.error, Some(c::Failure::Changed));
    assert_eq!(m.profiles.editors[&other].draft.name, "Lab");
}
#[test]
fn retained_address_target_refuses_after_an_earlier_row_is_removed() {
    let mut m = loaded();
    edit(&mut m, c::Edit::Method(c::Family::V4, c::Method::Manual));
    for value in ["192.0.2.1/24", "192.0.2.2/24"] {
        edit(&mut m, c::Edit::AddAddress(c::Family::V4));
        let n = m.profiles.editor().unwrap().draft.ipv4.addresses.len() - 1;
        edit(&mut m, c::Edit::Address(c::Family::V4, n, value.into()));
    }
    let target = profile_field_target(&m, super::profile_state::FieldId::Address(c::Family::V4, 1));
    edit(&mut m, c::Edit::RemoveAddress(c::Family::V4, 0));
    m.act(
        target
            .action(InputValue::Text("203.0.113.99/24".into()))
            .unwrap(),
    );
    assert_eq!(m.error, Some(c::Failure::Changed));
    assert_eq!(
        m.profiles.editor().unwrap().draft.ipv4.addresses[0].cidr,
        "192.0.2.2/24"
    );
}
#[test]
fn retained_peer_target_refuses_after_an_earlier_peer_is_removed() {
    let mut m = Configuration::default();
    m.opened(NewKind::WireGuard, UUID.into(), None).unwrap();
    wireguard(&mut m, UUID.into(), WireGuardEdit::AddPeer);
    wireguard(
        &mut m,
        UUID.into(),
        WireGuardEdit::Peer(
            1,
            super::configuration_app::PeerEdit::Endpoint("retained.example:123".into()),
        ),
    );
    let target = m
        .view()
        .drafts
        .remove(0)
        .fields
        .into_iter()
        .find(|f| {
            matches!(
                f.target,
                InputTarget::WireGuard(
                    _,
                    _,
                    super::configuration_view::WireGuardField::Endpoint(1)
                )
            )
        })
        .unwrap()
        .target;
    wireguard(&mut m, UUID.into(), WireGuardEdit::RemovePeer(0));
    m.act(
        target
            .action(InputValue::Text("wrong.example:456".into()))
            .unwrap(),
    );
    assert_eq!(m.error, Some(c::Failure::Changed));
    let Form::WireGuard(form) = &m.forms[UUID].form else {
        panic!()
    };
    assert_eq!(form.draft().peers[0].endpoint, "retained.example:123");
}

#[test]
fn selected_profile_without_editor_keeps_load_status_and_explicit_reload_action() {
    for failure in [
        c::Failure::Unavailable,
        c::Failure::UnsupportedVersion,
        c::Failure::Permission,
    ] {
        let mut m = Configuration::default();
        m.act(Action::Select(identity()));
        let cmd = m.take_commands().remove(0).command;
        let pending = m.view().selected.unwrap();
        assert_eq!(pending.identity, identity());
        assert!(pending.fields.is_empty());
        assert!(!pending.statuses.is_empty());
        m.absorb(cmd.failed(failure.clone()));
        let failed = m.view().selected.unwrap();
        assert_eq!(failed.identity, identity());
        assert!(failed.fields.is_empty());
        assert!(failed.statuses.contains(&m.catalog().failure(&failure)));
        let reload = reload_control(failed.controls);
        assert!(reload.enabled);
        m.act(reload.action);
        assert!(
            matches!(m.take_commands().remove(0).command,Command::Load{profile,..}if profile==identity())
        );
    }
}
#[test]
fn failed_uncertain_save_reload_can_be_explicitly_retried_without_editor() {
    let mut m = loaded();
    edit(&mut m, c::Edit::Name("uncertain".into()));
    m.act(Action::Save(identity()));
    let save = m.take_commands().remove(0).command;
    m.absorb(save.failed(c::Failure::Uncertain));
    m.act(Action::Reload {
        profile: identity(),
        discard: true,
    });
    let reload = m.take_commands().remove(0).command;
    m.absorb(reload.failed(c::Failure::Unavailable));
    assert!(m.profiles.editor().is_none());
    let view = m.view().selected.unwrap();
    assert!(view
        .statuses
        .contains(&m.catalog().failure(&c::Failure::Uncertain)));
    let action = reload_control(view.controls).action;
    m.act(action);
    let retry = m.take_commands().remove(0).command;
    m.absorb(c::Event::Loaded {
        token: retry.token(),
        result: Ok(snapshot()),
    });
    assert_eq!(
        m.profiles.operation(&identity(), Operation::Save),
        Progress::Idle
    );
    assert!(m.take_commands().is_empty());
}
#[test]
fn unsupported_manager_read_is_visible_in_selected_business_view() {
    let mut f = seeddesk_app_network_manager::test_support::Fixture::new();
    f.call("Seed", vec![snapshot().settings]);
    let p = f.client.configuration_inventory().unwrap().profiles[0]
        .identity()
        .unwrap();
    f.scenario("old-manager");
    let mut m = Configuration::default();
    m.act(Action::Select(p.clone()));
    let cmd = m.take_commands().remove(0).command;
    m.absorb(f.client.carry_profile(&cmd));
    let selected = m.view().selected.unwrap();
    assert_eq!(selected.identity, p);
    assert!(selected.fields.is_empty());
    assert!(selected
        .statuses
        .contains(&m.catalog().failure(&c::Failure::UnsupportedVersion)));
    assert!(selected
        .controls
        .iter()
        .any(|c| c.enabled && matches!(c.action, Action::Reload { discard: true, .. })));
}
