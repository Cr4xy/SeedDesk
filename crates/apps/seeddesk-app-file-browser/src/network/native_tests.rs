use super::*;
use crate::network_locations_protocol::{NativeConnection, Question};
use crate::test_helpers::{
    connection as base_connection, control, entry_of, gvfs_capabilities, gvfs_handle,
    network_reply, new_dir_app, plain, Directory,
};
use seeddesk_app_ui::inventory::Value;
use std::path::Path;

fn handle(id: char, epoch: u64) -> native::Handle {
    gvfs_handle(&"a".repeat(32), id, epoch)
}
fn connection() -> Connection {
    let mut base = base_connection("b".repeat(32), "Shared files", State::NeedsAuthentication);
    base.location.server = "smb://nas/share".into();
    base.location.read_only = true;
    Connection {
        local_path: PathBuf::new(),
        detail: "Sign in to this location.".into(),
        native: Some(NativeConnection {
            attempt: handle('c', 1),
            bridge: None,
            failure: None,
            mount: Some(native::Mount {
                handle: handle('d', 2),
                device: None,
                title: "Shared files".into(),
                transport: native::Transport::Smb,
                readiness: native::Readiness::Starting,
                actual_root: None,
                capabilities: gvfs_capabilities(),
                challenge: Some(native::AuthChallenge {
                    serial: 7,
                    message: "Sign in".into(),
                    default_username: "must-not-copy-user".into(),
                    default_domain: "must-not-copy-domain".into(),
                    need_username: true,
                    need_domain: true,
                    need_password: true,
                    anonymous_supported: true,
                }),
            }),
        }),
        ..base
    }
}
fn observe(network: &mut Network, connection: Connection) {
    network.received(Ok(network_reply(vec![connection])));
    network.assume_settled();
}
fn prompt() -> Network {
    let mut network = Network::default();
    network.show();
    network.requests.clear();
    network.selected = Some("b".repeat(32));
    observe(&mut network, connection());
    network
}
fn type_in(network: &mut Network, control: usize, text: &str) {
    network.click(control);
    network.key(Key::Character, plain(), Some(text));
}
#[track_caller]
fn window() -> (Directory, App) {
    new_dir_app("network-native-ui")
}

#[test]
fn native_auth_language_changes_preserve_credentials_callback_and_action_ids() {
    let (_scratch, mut app) = window();
    app.network = prompt();
    type_in(&mut app.network, 28, "opaque-user");
    type_in(&mut app.network, 30, "opaque-password");
    let binding = app.network.native_auth.as_ref().unwrap().binding.clone();
    let identities = (28..=33)
        .map(|id| app.network.control_id(id))
        .collect::<Vec<_>>();
    let pending = app.network.requests.len();
    for (language, username, confirm) in [
        (
            crate::regional::Language::German,
            "Benutzername (nicht gespeichert)",
            "Fortfahren",
        ),
        (
            crate::regional::Language::English,
            "Username (not saved)",
            "Continue",
        ),
    ] {
        let preferences = crate::regional::Preferences {
            language,
            ..Default::default()
        };
        crate::regional::with_preferences(&preferences, || {
            app.network.refresh_language();
            let controls = controls(&app);
            assert_eq!(
                controls.iter().find(|(id, _, _)| *id == 28).unwrap().2,
                username
            );
            assert_eq!(
                controls.iter().find(|(id, _, _)| *id == 32).unwrap().2,
                confirm
            );
            assert_eq!(
                (28..=33)
                    .map(|id| app.network.control_id(id))
                    .collect::<Vec<_>>(),
                identities
            );
            let auth = app.network.native_auth.as_ref().unwrap();
            assert!(auth.binding == binding);
            assert_eq!(auth.fields[0].text(), "opaque-user");
            assert_eq!(auth.fields[2].text(), "opaque-password");
            assert!(!auth.answered);
            assert_eq!(app.network.requests.len(), pending);
        });
    }
}

#[test]
fn native_credentials_are_blank_masked_private_and_bound_to_the_exact_challenge() {
    let mut network = prompt();
    for (id, text) in [
        (28, "private-user"),
        (29, "private-domain"),
        (30, "private-password"),
    ] {
        assert!(network.native_auth.as_ref().unwrap().fields[id - 28].is_empty());
        type_in(&mut network, id, text);
        let field = &network.native_auth.as_ref().unwrap().fields[id - 28];
        assert!(field.is_secret());
        assert!(field.inventory_value().is_none());
        assert!(!format!("{field:?}").contains(text));
        network.key(Key::Character, control(), Some("a"));
        assert!(network.key(Key::Character, control(), Some("c")).is_none());
        assert!(network.key(Key::Character, control(), Some("x")).is_none());
    }
    let observed = network.native_value(network.current().unwrap()).unwrap();
    let public = serde_json::to_string(&observed).unwrap();
    for value in [
        "private-user",
        "private-domain",
        "private-password",
        "must-not-copy-user",
        "must-not-copy-domain",
    ] {
        assert!(!public.contains(value));
    }
    network.click(32);
    let request = network.requests.pop().unwrap();
    let Request::NativeAnswer {
        id,
        attempt,
        mount,
        serial,
        answer,
    } = &request
    else {
        panic!("native answer")
    };
    assert_eq!(id, &"b".repeat(32));
    assert_eq!(attempt, &handle('c', 1));
    assert_eq!(mount, &handle('d', 2));
    assert_eq!(*serial, 7);
    assert_eq!(
        answer,
        &native::AuthAnswer::Credentials {
            username: "private-user".into(),
            domain: "private-domain".into(),
            password: "private-password".into(),
            anonymous: false
        }
    );
    assert!(!format!("{request:?}").contains("private-"));
    assert!(network
        .native_auth
        .as_ref()
        .unwrap()
        .fields
        .iter()
        .all(Field::is_empty));
    assert!(!network.enabled(32));
    network.click(32);
    assert!(network.requests.is_empty());
}

#[test]
fn replaced_attempt_owner_mount_serial_or_flags_refuse_held_answers_and_delayed_paste() {
    for changed in 0..6 {
        let mut network = prompt();
        let identity = network.control_id(32).unwrap();
        type_in(&mut network, 30, "old-password");
        assert_eq!(
            network.key(Key::Character, control(), Some("v")),
            Some(crate::app::WindowClipboard::Wanted)
        );
        network.press(32);
        let mut next = connection();
        let native = next.native.as_mut().unwrap();
        match changed {
            0 => native.attempt.epoch += 1,
            1 => native.mount.as_mut().unwrap().handle.service = "e".repeat(32),
            2 => native.mount.as_mut().unwrap().handle.epoch += 1,
            3 => {
                native
                    .mount
                    .as_mut()
                    .unwrap()
                    .challenge
                    .as_mut()
                    .unwrap()
                    .serial += 1
            }
            4 => {
                native
                    .mount
                    .as_mut()
                    .unwrap()
                    .challenge
                    .as_mut()
                    .unwrap()
                    .need_domain = false
            }
            _ => native.attempt.service = "f".repeat(32),
        }
        network.received(Ok(network_reply(vec![next])));
        assert!(!network.enabled(32));
        assert!(!network.release(Some(32)));
        assert!(!network.paste("delayed-password"));
        network.assume_settled();
        assert_ne!(network.control_id(32).unwrap(), identity);
        assert!(network
            .native_auth
            .as_ref()
            .unwrap()
            .fields
            .iter()
            .all(Field::is_empty));
        assert!(network.requests.is_empty());
    }
}

#[test]
fn native_anonymous_cancel_and_transport_loss_clear_session_credentials() {
    let mut network = prompt();
    type_in(&mut network, 30, "forget-me");
    network.click(31);
    assert!(!network.enabled(30));
    network.click(32);
    assert!(
        matches!(network.requests.pop(), Some(Request::NativeAnswer { answer: native::AuthAnswer::Credentials { username, domain, password, anonymous: true }, .. }) if username.is_empty() && domain.is_empty() && password.is_empty())
    );
    let mut network = prompt();
    type_in(&mut network, 28, "forget-user");
    network.click(33);
    assert!(matches!(
        network.requests.pop(),
        Some(Request::NativeAnswer {
            answer: native::AuthAnswer::Cancel,
            ..
        })
    ));
    assert!(!network.native_asking());
    let mut network = prompt();
    type_in(&mut network, 30, "forget-on-loss");
    network.received(Err("Service unavailable".into()));
    assert!(network
        .native_auth
        .as_ref()
        .unwrap()
        .fields
        .iter()
        .all(Field::is_empty));
    assert!(!network.enabled(32));
    let mut network = prompt();
    network.click(0);
    assert!(matches!(
        network.requests.pop(),
        Some(Request::NativeAnswer {
            answer: native::AuthAnswer::Cancel,
            ..
        })
    ));
    assert!(!network.panel_open());
}

#[test]
fn native_auth_controls_remain_stable_reachable_and_secret_in_small_windows() {
    let (_scratch, mut app) = window();
    for (width, height) in [(420, 300), (480, 320), (640, 480)] {
        app.resized(width, height);
        app.network = prompt();
        let ids = (28..=33)
            .map(|id| app.network.control_id(id).unwrap())
            .collect::<Vec<_>>();
        for id in 28..=33 {
            app.network.scroll.reset();
            let mut reached = false;
            for _ in 0..content(&app).height / detail_line_height() + 1 {
                if let Some((_, area, _)) = controls(&app)
                    .into_iter()
                    .find(|(control, _, _)| *control == id)
                {
                    assert_eq!(area.intersect(panel(&app)), area);
                    assert_eq!(
                        app.target_at(Some((area.centre_x(), area.centre_y()))),
                        Some(crate::layout::Target::Network(id))
                    );
                    let inventory = crate::inspect::inventory(&app, 256);
                    let node = inventory
                        .nodes
                        .iter()
                        .find(|n| n.control_id.as_ref() == Some(&ids[id - 28]))
                        .unwrap();
                    if id >= 32 {
                        assert_eq!(node.role, "button");
                        assert!(matches!(node.value, Some(Value::Resource { .. })));
                    } else {
                        assert!(
                            node.value.is_none(),
                            "masked fields and checkboxes publish no value"
                        );
                    }
                    let parent = &inventory.nodes[node.parent.unwrap()];
                    assert_eq!(parent.role, "dialog");
                    assert!(parent.value.is_none());
                    if id <= 30 {
                        assert_eq!(node.role, "password-field");
                        type_in(&mut app.network, id, "never-publish-this");
                    }
                    reached = true;
                    break;
                }
                scroll(&mut app, 1);
            }
            assert!(reached, "control {id} at {width}x{height}");
        }
        assert_eq!(
            ids,
            (28..=33)
                .map(|id| app.network.control_id(id).unwrap())
                .collect::<Vec<_>>()
        );
        let public = serde_json::to_string(&crate::inspect::inventory(&app, 256)).unwrap();
        assert!(!public.contains("never-publish-this"));
        let mut pixels = vec![0; (width * height * 4) as usize];
        draw(&mut Canvas::new(&mut pixels, width, height, 1), &app);
    }
}

#[test]
fn native_leases_control_disconnect_and_edit_without_changing_ssh_askpass() {
    let mut network = prompt();
    assert!(network.enabled(3));
    assert!(!network.enabled(4));
    assert!(!network.enabled(5));
    assert!(!network.enabled(6));
    assert!(!network.enabled(8));
    assert_eq!(
        sidebar_action(network.current().unwrap()),
        Some("Disconnect")
    );
    let mut released = connection();
    released.native.as_mut().unwrap().mount = None;
    released.state = State::Unavailable;
    observe(&mut network, released);
    assert!(network.enabled(4));
    assert!(network.enabled(5));
    assert!(!network.enabled(3));
    let mut ssh = connection();
    ssh.native = None;
    ssh.location.server = "host".into();
    ssh.question = Some(Question {
        serial: 9,
        text: "Password:".into(),
        confirmation: false,
    });
    observe(&mut network, ssh);
    assert_eq!(
        network.control_id(23),
        Some(format!("network-question-{}-9-23", "b".repeat(32)))
    );
    type_in(&mut network, 23, "ssh-secret");
    network.click(19);
    assert_eq!(
        network.requests.pop(),
        Some(Request::Answer {
            id: "b".repeat(32),
            serial: 9,
            answer: Some("ssh-secret".into())
        })
    );
}

fn ready_mount(root: &Path) -> native::Mount {
    let mut c = connection();
    let mut mount = c.native.take().unwrap().mount.unwrap();
    mount.readiness = native::Readiness::Ready;
    mount.challenge = None;
    mount.actual_root = Some(root.to_path_buf());
    mount
}
fn common(app: &mut App, mounts: Vec<native::Mount>) {
    let snapshot = native::Snapshot {
        service: "a".repeat(32),
        revision: 1,
        readiness: native::Readiness::Ready,
        bridge: None,
        devices: Vec::new(),
        mounts,
        imports: Vec::new(),
        discovery: native::Completeness::Complete,
    };
    app.removable_read(Ok(crate::removable_devices_protocol::Reply {
        snapshot: crate::removable_devices_protocol::Snapshot {
            service: "e".repeat(32),
            revision: 1,
            management: Some(crate::removable_devices_protocol::Management::Available),
            gvfs: Some(snapshot),
            ..Default::default()
        },
        ..Default::default()
    }));
}
#[test]
fn network_open_uses_the_exact_shared_root_lease_and_refuses_missing_current_native_state() {
    for unavailable in [false, true] {
        let (scratch, mut app) = window();
        let root = scratch.path.join("mapped");
        let mount = ready_mount(&root);
        let mut alias = mount.clone();
        alias.handle.id = "f".repeat(32);
        common(&mut app, vec![mount, alias.clone()]);
        assert!(app.remote.place(&root).is_none());
        let mut c = connection();
        c.state = State::Connected;
        c.local_path = root.clone();
        c.native.as_mut().unwrap().mount = Some(alias.clone());
        app.network = prompt();
        observe(&mut app.network, c.clone());
        app.network.open(0);
        if unavailable {
            app.remote.unavailable();
        }
        app.network_received(Ok(network_reply(vec![c])));
        let requests = app.take_requests();
        if unavailable {
            assert_ne!(app.directory, root);
            assert!(!requests.iter().any(
                |r| matches!(r,crate::app::Request::ListDirectory {path,..} if path == &root)
            ));
        } else {
            assert_eq!(app.directory, root);
            assert_eq!(location_of(&app, &root), Some(0));
            assert!(requests.iter().any(|r| matches!(r,crate::app::Request::RemoteListing {object,..} if object.mount == alias.handle)));
            assert!(!requests.iter().any(
                |r| matches!(r,crate::app::Request::ListDirectory {path,..} if path == &root)
            ));
            assert!(app.projected_root());
        }
    }
}

#[test]
fn a_connected_share_opens_on_the_press_and_one_not_yet_known_is_asked_about_at_once() {
    for known in [true, false] {
        let (scratch, mut app) = window();
        let root = scratch.path.join("mapped");
        let mount = ready_mount(&root);
        if known {
            common(&mut app, vec![mount.clone()]);
        }
        let mut c = connection();
        c.state = State::Connected;
        c.native.as_mut().unwrap().mount = Some(mount);
        observe(&mut app.network, c);
        app.take_requests();
        app.activate(crate::layout::Target::NetworkLocation(0), false);
        let requests = app.take_requests();
        assert_eq!(app.directory == root, known);
        assert_eq!(
            requests
                .iter()
                .any(|request| matches!(request, crate::app::Request::Network(Request::List))),
            !known
        );
    }
}

#[test]
fn native_connect_receipt_rejects_an_old_connected_attempt_and_plain_poll_authority() {
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    let mount = ready_mount(&root);
    common(&mut app, vec![mount.clone()]);
    let mut connecting = connection();
    connecting.state = State::Connecting;
    connecting.native.as_mut().unwrap().mount = Some(mount.clone());
    app.network = prompt();
    observe(&mut app.network, connecting.clone());
    app.network.open(0);
    let command = app.take_request_matching("NetworkOwned", |request| match request {
        crate::app::Request::NetworkOwned(command) => Some(command),
        _ => None,
    });
    let mut old = connecting.clone();
    old.state = State::Connected;
    app.network_received(Ok(network_reply(vec![old.clone()])));
    assert_ne!(
        app.directory, root,
        "poll cannot stand in for Connect receipt"
    );
    connecting.native.as_mut().unwrap().attempt.epoch += 1;
    app.network_owned_received(
        command.identity,
        Ok(network_reply(vec![connecting.clone()])),
    );
    app.network_received(Ok(network_reply(vec![old])));
    assert_ne!(app.directory, root, "old attempt cannot use newer receipt");
    connecting.state = State::Connected;
    app.network_received(Ok(network_reply(vec![connecting])));
    assert_eq!(app.directory, root);
}

#[test]
fn network_selected_file_import_retains_native_object_and_never_uses_posix_copy() {
    let (scratch, mut app) = window();
    let root = scratch.path.join("mapped");
    let mount = ready_mount(&root);
    common(&mut app, vec![mount.clone()]);
    let mut c = connection();
    c.state = State::Connected;
    c.native.as_mut().unwrap().mount = Some(mount.clone());
    app.network = prompt();
    observe(&mut app.network, c.clone());
    app.network.open(0);
    app.network_received(Ok(network_reply(vec![c])));
    let (request, object) = app.take_request_matching("RemoteListing", |r| match r {
        crate::app::Request::RemoteListing {
            request, object, ..
        } => Some((request, object)),
        _ => None,
    });
    let entry = entry_of(root.join("photo.jpg"), crate::files::Kind::File, 7);
    app.remote_listed(
        request,
        root.clone(),
        object,
        Ok(crate::remote_places::Listing {
            entries: vec![entry.clone()],
            completeness: native::Completeness::Complete,
        }),
    );
    app.select(0);
    app.begin_import(&entry);
    let dialog = app.dialog.as_ref().unwrap();
    let crate::app::DialogKind::ImportDestination { source, .. } = &dialog.kind else {
        panic!("local destination prompt")
    };
    assert_eq!(
        source,
        &native::ObjectRef {
            mount: mount.handle,
            relative_path: "photo.jpg".into()
        }
    );
    let inventory = crate::inspect::inventory(&app, 256);
    assert!(inventory.nodes.iter().any(|n| n.control_id.as_deref() == Some("transfer-import-confirm") && matches!(&n.value,Some(Value::Resource {namespace,..}) if namespace == "transfer.object")));
    assert!(!app.has_request(|r| matches!(
        r,
        crate::app::Request::Copy { .. }
            | crate::app::Request::CopyMany { .. }
            | crate::app::Request::Open { .. }
    )));
}

#[test]
fn terminal_native_resources_keep_typed_reason_without_backend_text_or_old_credentials() {
    let mut network = prompt();
    type_in(&mut network, 30, "credential-never-observed");
    let mut failed = connection();
    failed.state = State::Unavailable;
    let failure = native::Failure {
        kind: native::FailureKind::TlsCertificate,
        message: "credential-never-observed".into(),
        native: Some(native::NativeFailure {
            domain: "g-tls-error-quark".into(),
            code: 2,
        }),
    };
    let source = failed.native.as_mut().unwrap();
    source.failure = Some(failure.clone());
    source.mount.as_mut().unwrap().readiness = native::Readiness::Failed { failure };
    source.mount.as_mut().unwrap().challenge = None;
    observe(&mut network, failed);
    assert!(network.native_auth.is_none());
    let value = network.native_value(network.current().unwrap()).unwrap();
    let public = serde_json::to_string(&value).unwrap();
    assert!(!public.contains("credential-never-observed"));
    let Value::Resource {
        identity, complete, ..
    } = value
    else {
        panic!("resource")
    };
    assert!(complete);
    let observed: serde_json::Value = serde_json::from_str(&identity).unwrap();
    assert_eq!(observed["failure"]["kind"], "tls_certificate");
    assert_eq!(observed["failure"]["native"]["code"], 2);
    assert_eq!(observed["mount"]["epoch"], 2);
}

#[test]
fn closing_a_native_panel_clears_fields_without_marking_an_unanswered_callback_answered() {
    let mut network = prompt();
    type_in(&mut network, 30, "discard-on-close");
    network.close_panel();
    assert!(!network.native_asking());
    network.show();
    assert!(network.native_asking());
    assert!(network
        .native_auth
        .as_ref()
        .unwrap()
        .fields
        .iter()
        .all(Field::is_empty));
    network.click(33);
    let cancelled = std::mem::take(&mut network.requests)
        .into_iter()
        .filter(|request| {
            matches!(
                request,
                Request::NativeAnswer {
                    answer: native::AuthAnswer::Cancel,
                    ..
                }
            )
        })
        .count();
    assert_eq!(cancelled, 1);
    network.close_panel();
    network.show();
    assert!(!network.enabled(32));
    assert!(!network.enabled(33));
    network.click(32);
    assert!(!network
        .requests
        .iter()
        .any(|request| matches!(request, Request::NativeAnswer { .. })));
}

fn preparing() -> Connection {
    let mut connection = connection();
    connection.state = State::Connecting;
    let native = connection.native.as_mut().unwrap();
    native.attempt.service = "9".repeat(32); // Network policy owner before Prepare.
    native.mount = None;
    connection
}

#[test]
fn early_connect_reply_binds_common_owner_only_after_exact_current_mount_validation() {
    for case in [
        "ready",
        "id",
        "epoch",
        "owner",
        "mount",
        "unavailable",
        "poll",
    ] {
        let (scratch, mut app) = window();
        let root = scratch.path.join("mapped");
        let mount = ready_mount(&root);
        common(&mut app, vec![mount.clone()]);
        app.network = prompt();
        observe(&mut app.network, preparing());
        app.network.open(0);
        let command = app.take_request_matching("NetworkOwned", |request| match request {
            crate::app::Request::NetworkOwned(command) => Some(command),
            _ => None,
        });
        if case != "poll" {
            app.network_owned_received(command.identity, Ok(network_reply(vec![preparing()])));
            assert!(app.network.native_connect_preparing);
        }
        let mut prepared = connection();
        prepared.state = State::Connected;
        prepared.native.as_mut().unwrap().mount = Some(mount.clone());
        match case {
            "id" => prepared.native.as_mut().unwrap().attempt.id = "8".repeat(32),
            "epoch" => prepared.native.as_mut().unwrap().attempt.epoch += 1,
            "owner" => prepared.native.as_mut().unwrap().attempt.service = "8".repeat(32),
            "mount" => {
                prepared
                    .native
                    .as_mut()
                    .unwrap()
                    .mount
                    .as_mut()
                    .unwrap()
                    .handle
                    .id = "8".repeat(32)
            }
            "unavailable" => app.remote.unavailable(),
            _ => {}
        }
        app.network_received(Ok(network_reply(vec![prepared])));
        let requests = app.take_requests();
        if case == "ready" {
            assert_eq!(app.directory, root);
            assert!(requests.iter().any(|request| matches!(request,crate::app::Request::RemoteListing {object,..} if object.mount == mount.handle)));
        } else {
            assert_ne!(app.directory, root, "refuse {case}");
            assert!(!requests.iter().any(|request| match request {
                crate::app::Request::RemoteListing { .. } => true,
                crate::app::Request::ListDirectory { path, .. } => path == &root,
                _ => false,
            }));
            if case != "poll" {
                assert!(
                    app.network.native_connect_preparing,
                    "invalid state cannot bind {case}"
                );
            }
        }
    }
}

#[test]
fn preparation_owner_handoff_does_not_allow_a_second_owner_change() {
    let mut network = prompt();
    observe(&mut network, preparing());
    network.open(0);
    let command = network.owned_requests.pop().unwrap();
    network.received_owned(command.identity, Ok(network_reply(vec![preparing()])));
    network.assume_settled();
    let mount = ready_mount(Path::new("/mapped"));
    let mut prepared = connection();
    prepared.state = State::Connected;
    prepared.native.as_mut().unwrap().mount = Some(mount.clone());
    observe(&mut network, prepared.clone());
    assert!(network.native_navigation_authorized(&prepared, &mount));
    assert!(!network.native_connect_preparing);
    assert_eq!(
        network.native_connect_attempt,
        Some(prepared.native.as_ref().unwrap().attempt.clone())
    );
    let mut replacement = prepared;
    let native = replacement.native.as_mut().unwrap();
    native.attempt.service = "8".repeat(32);
    native.mount.as_mut().unwrap().handle.service = "8".repeat(32);
    let replacement_mount = native.mount.as_ref().unwrap().clone();
    observe(&mut network, replacement.clone());
    assert!(!network.native_navigation_authorized(&replacement, &replacement_mount));
}
