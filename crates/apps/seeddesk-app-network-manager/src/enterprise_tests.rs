//! Disposable D-Bus and libnm integration checks; no host bus or network is used.
use crate::test_support::*;
use crate::{
    client::Command,
    enterprise::{self, Method, Secret, Trust},
    enterprise_client::{Agent, Event},
    enterprise_custody::Outcome,
    nm,
};
use seeddesk_app_services::dbus::{CallHandler, Message, Value};
use std::{
    io::Write,
    process::{Command as Process, Stdio},
};
#[test]
fn writerless_fifos_are_rejected_as_enterprise_certificate_files() {
    let directory = seeddesk_app_services::test_support::Directory::new("enterprise-special-file");
    let fifo = directory.join("certificate.fifo");
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .expect("a writerless FIFO");
    directory.write("regular.pem", b"certificate fixture");
    let regular = std::fs::canonicalize(directory.join("regular.pem"))
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let fifo = std::fs::canonicalize(fifo)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    for field in 0..3 {
        let mut setup = if field == 0 {
            config(Method::Peap, Some(0))
        } else {
            let mut tls = config(Method::Tls, None);
            tls.client_cert = regular.clone();
            tls.private_key = regular.clone();
            tls
        };
        let error = match field {
            0 => {
                setup.trust = Trust::File;
                setup.ca = fifo.clone();
                "Choose a readable CA certificate file."
            }
            1 => {
                setup.client_cert = fifo.clone();
                "Choose a readable client certificate file."
            }
            _ => {
                setup.private_key = fifo.clone();
                "Choose a readable private key file."
            }
        };
        assert_eq!(
            setup.section(&Secret("passphrase".into())).unwrap_err(),
            error
        );
    }
}

#[test]
fn every_password_method_crosses_dbus_and_passes_libnm_validation() {
    let mut fixture = Fixture::new();
    for method in [Method::Peap, Method::Ttls] {
        for inner in 0..method.inners().len() {
            let config = config(method, Some(inner));
            let events = fixture.execute(&command(config.clone()));
            succeeded(&events);
            let written = fixture.written();
            let eap = written.entry("802-1x").unwrap();
            assert_eq!(nm::strings(eap, "eap"), [method.name()]);
            assert_eq!(nm::text(eap, "identity"), config.identity);
            assert_eq!(nm::text(eap, "anonymous-identity"), config.anonymous);
            assert_eq!(nm::text(eap, "domain-match"), "radius.example.test");
            assert_eq!(nm::flag(eap, "system-ca-certs"), Some(true));
            assert_eq!(nm::number(eap, "password-flags"), 2);
            assert!(eap.entry("client-cert").is_none());
            let property = if method == Method::Ttls && inner == 4 {
                "phase2-autheap"
            } else {
                "phase2-auth"
            };
            assert_eq!(
                nm::text(eap, property),
                method.inners()[inner]
                    .trim_start_matches("EAP-")
                    .to_lowercase()
            );
            assert!(eap
                .entry(if property == "phase2-auth" {
                    "phase2-autheap"
                } else {
                    "phase2-auth"
                })
                .is_none());
            assert_eq!(
                nm::bytes(written.entry("802-11-wireless").unwrap(), "ssid"),
                b"Campus"
            );
            assert_eq!(
                nm::text(
                    written.entry("802-11-wireless-security").unwrap(),
                    "key-mgmt"
                ),
                "wpa-eap"
            );
            assert_eq!(
                nm::flag(written.entry("connection").unwrap(), "autoconnect"),
                Some(false)
            );
            assert!(saved(&events)
                .settings
                .entry("802-1x")
                .unwrap()
                .entry("password")
                .is_none());
        }
    }
}

#[test]
fn tls_sends_file_scheme_certificates_key_passphrase_and_no_password_authentication() {
    let mut fixture = Fixture::new();
    let (cert, key) = fixture.certificates();
    let mut config = config(Method::Tls, None);
    config.trust = Trust::File;
    config.ca = cert.clone();
    config.client_cert = cert.clone();
    config.private_key = key.clone();
    config.remember = true;
    config.suffix = true;
    let mut cmd = command(config);
    if let Command::Enterprise { secret, .. } = &mut cmd {
        secret.0 = "fixture-key-passphrase".into();
    }
    fixture.scenario("request-secrets");
    let events = fixture.execute(&cmd);
    succeeded(&events);
    assert_eq!(
        fixture.call("SecretAnswer", vec![]).body[0].as_str(),
        Some("fixture-key-passphrase")
    );
    let written = fixture.written();
    let eap = written.entry("802-1x").unwrap();
    for (property, path) in [
        ("ca-cert", cert.as_str()),
        ("client-cert", cert.as_str()),
        ("private-key", key.as_str()),
    ] {
        assert_eq!(
            nm::bytes(eap, property),
            format!("file://{path}\0").as_bytes()
        );
    }
    assert_eq!(nm::flag(eap, "system-ca-certs"), Some(false));
    assert_eq!(nm::number(eap, "private-key-password-flags"), 0);
    assert_eq!(
        nm::text(eap, "private-key-password"),
        "fixture-key-passphrase"
    );
    for property in [
        "password",
        "phase2-auth",
        "phase2-autheap",
        "anonymous-identity",
        "domain-match",
    ] {
        assert!(eap.entry(property).is_none());
    }
    assert_eq!(nm::text(eap, "domain-suffix-match"), "radius.example.test");
    assert!(!format!("{cmd:?}").contains("fixture-key-passphrase"));
    assert!(crate::enterprise::Config::from_settings(&saved(&events).settings).is_ok());
}

#[test]
fn incomplete_or_contradictory_trust_and_method_settings_never_reach_the_service() {
    let mut fixture = Fixture::new();
    let mut cases = Vec::new();
    let valid = config(Method::Peap, Some(0));
    let mut c = valid.clone();
    c.method = None;
    cases.push(c);
    let mut c = valid.clone();
    c.inner = None;
    cases.push(c);
    let mut c = valid.clone();
    c.identity.clear();
    cases.push(c);
    let mut c = valid.clone();
    c.trust = Trust::Unspecified;
    cases.push(c);
    let mut c = valid.clone();
    c.ca = "/some-ca.pem".into();
    cases.push(c);
    let mut c = valid.clone();
    c.trust = Trust::File;
    cases.push(c);
    let mut c = valid.clone();
    c.client_cert = "/client.pem".into();
    cases.push(c);
    for domain in [
        "",
        "example",
        "https://radius.example.test",
        "*.example.test",
        "radius.example.test;",
        ".example.test",
        "evil example.test",
        "127.0.0.1",
    ] {
        let mut c = valid.clone();
        c.domain = domain.into();
        cases.push(c);
    }
    for c in cases {
        failed(&fixture.execute(&command(c)));
    }
    assert!(!fixture.calls().iter().any(|c| matches!(
        c.as_str(),
        "AddConnection2" | "Update2" | "ActivateConnection"
    )));
}

#[test]
fn editing_changes_only_the_selected_profile_and_preserves_unrelated_settings() {
    let mut fixture = Fixture::new();
    let cmd = command(config(Method::Peap, Some(0)));
    let events = fixture.execute(&cmd);
    succeeded(&events);
    let mut original = saved(&events).settings;
    enterprise::replace(
        &mut original,
        "proxy",
        Value::options([
            ("method".into(), Value::I32(1)),
            (
                "pac-url".into(),
                Value::Str("https://proxy.example.test/config".into()),
            ),
        ]),
        false,
    );
    fixture.call("Seed", vec![original]);
    let owner = fixture.client.network_manager_owner().unwrap();
    fixture
        .client
        .carry_out(&Command::LoadEnterprise {
            token: 2,
            owner,
            connection: PROFILE.into(),
        })
        .unwrap();
    let events = fixture.events();
    let (mut config, saved) = events
        .into_iter()
        .find_map(|e| {
            if let Event::Loaded {
                result: Ok(loaded), ..
            } = e
            {
                Some(loaded)
            } else {
                None
            }
        })
        .expect("editable profile");
    config.identity = "corrected@example.test".into();
    config.remember = true;
    let mut cmd = command(*config);
    if let Command::Enterprise { saved: target, .. } = &mut cmd {
        *target = Some(saved.clone());
    }
    let events = fixture.execute(&cmd);
    succeeded(&events);
    let written = fixture.written();
    assert_eq!(written.entry("proxy"), saved.settings.entry("proxy"));
    assert_eq!(written.entry("ipv4"), saved.settings.entry("ipv4"));
    assert_eq!(
        nm::text(written.entry("connection").unwrap(), "uuid"),
        nm::text(saved.settings.entry("connection").unwrap(), "uuid")
    );
    assert_eq!(
        nm::number(written.entry("802-1x").unwrap(), "password-flags"),
        0
    );
    assert_eq!(
        fixture
            .calls()
            .iter()
            .filter(|c| *c == "AddConnection2")
            .count(),
        1
    );
    assert_eq!(
        fixture.calls().iter().filter(|c| *c == "Update2").count(),
        1
    );
    fixture.scenario("changed-version");
    failed(&fixture.execute(&cmd));
    assert_eq!(
        fixture.calls().iter().filter(|c| *c == "Update2").count(),
        1,
        "stale editor must not write"
    );
}

#[test]
fn saved_reuse_activates_without_rewriting_and_activation_refusal_retains_retry_identity() {
    let mut fixture = Fixture::new();
    fixture.scenario("deny-activate");
    let mut cmd = command(config(Method::Peap, Some(0)));
    let events = fixture.execute(&cmd);
    failed(&events);
    let stored = saved(&events);
    if let Command::Enterprise { saved, .. } = &mut cmd {
        *saved = Some(stored);
    }
    fixture.scenario("success");
    let events = fixture.execute(&cmd);
    succeeded(&events);
    let owner = fixture.client.network_manager_owner().unwrap();
    let uuid = nm::saved_of(PROFILE, &saved(&events).settings).uuid;
    assert!(!uuid.is_empty());
    fixture.execute(&Command::Connect {
        device: "/device/1".into(),
        profile: crate::client::Profile {
            owner,
            path: PROFILE.into(),
            uuid,
        },
        intent: crate::client::Intent::Profile,
    });
    let calls = fixture.calls();
    assert_eq!(calls.iter().filter(|c| *c == "AddConnection2").count(), 1);
    assert_eq!(calls.iter().filter(|c| *c == "Update2").count(), 1);
    assert_eq!(
        calls.iter().filter(|c| *c == "ActivateConnection").count(),
        3
    );
}

#[test]
fn refusals_cancel_and_credential_requests_have_bounded_terminal_outcomes() {
    for scenario in [
        "deny-agent",
        "deny-add",
        "deny-activate",
        "certificate-failure",
        "request-new",
        "cancel-secrets",
    ] {
        let mut fixture = Fixture::new();
        fixture.scenario(scenario);
        let events = fixture.execute(&command(config(Method::Peap, Some(0))));
        failed(&events);
        assert!(!format!("{events:?}").contains("fixture-secret-must-never-reach-ui"));
        if scenario == "request-new" {
            assert!(events
                .iter()
                .any(|e| matches!(e, Event::CredentialsNeeded(_))));
        }
        if scenario == "deny-agent" || scenario == "deny-add" {
            assert!(!fixture.calls().iter().any(|c| c == "ActivateConnection"));
        }
    }
    let mut fixture = Fixture::new();
    fixture.scenario("request-secrets");
    succeeded(&fixture.execute(&command(config(Method::Peap, Some(0)))));
    assert_eq!(
        fixture.call("SecretAnswer", vec![]).body[0].as_str(),
        Some("fixture-password")
    );
    fixture.execute(&Command::CancelEnterprise { token: 999 });
    assert!(!fixture.calls().iter().any(|c| c == "DeactivateConnection"));
    fixture.execute(&Command::CancelEnterprise { token: 1 });
    assert_eq!(
        fixture
            .calls()
            .iter()
            .filter(|c| *c == "DeactivateConnection")
            .count(),
        1
    );
    assert!(fixture.client.agent.secret.0.is_empty());
}

#[test]
fn ordinary_open_and_personal_profiles_still_cross_the_same_bus() {
    let mut fixture = Fixture::new();
    for security in [
        crate::model::Security::Open,
        crate::model::Security::Wpa2,
        crate::model::Security::Wpa3,
    ] {
        let owner = fixture.client.network_manager_owner().unwrap();
        fixture.execute(&Command::Join {
            owner,
            device: "/device/1".into(),
            access_point: "/ap/1".into(),
            name: "Home".into(),
            ssid: b"Home".to_vec(),
            security,
            secret: "fixture-password".into(),
        });
        let written = fixture.written();
        assert!(written.entry("802-1x").is_none());
        if security == crate::model::Security::Open {
            assert!(written.entry("802-11-wireless-security").is_none());
        } else {
            assert_eq!(
                nm::text(written.entry("802-11-wireless-security").unwrap(), "psk"),
                "fixture-password"
            );
        }
    }
}

#[test]
fn the_secret_agent_authenticates_the_sender_and_exact_profile_and_never_returns_rejected_secrets()
{
    let settings = enterprise::profile(
        "Campus",
        b"Campus",
        &config(Method::Peap, Some(0)),
        &Secret("secret".into()),
    )
    .unwrap();
    let mut connection = settings.entry("connection").unwrap().clone();
    enterprise::replace(&mut connection, "uuid", Value::Str("id".into()), true);
    let mut settings = settings;
    enterprise::replace(&mut settings, "connection", connection, false);
    let mut request = Message::call(
        "agent",
        "/org/freedesktop/NetworkManager/SecretAgent",
        "org.freedesktop.NetworkManager.SecretAgent",
        "GetSecrets",
        vec![
            settings,
            Value::ObjectPath(PROFILE.into()),
            Value::Str("802-1x".into()),
            enterprise::strings(&[]),
            Value::U32(1),
        ],
    );
    let mut agent = Agent {
        owner: ":1.5".into(),
        uuid: "id".into(),
        path: PROFILE.into(),
        key: "password".into(),
        secret: Secret("secret".into()),
        ..Default::default()
    };
    request.sender = Some(":1.6".into());
    assert!(agent
        .handle(&request)
        .unwrap()
        .error_name
        .unwrap()
        .ends_with("AccessDenied"));
    request.sender = Some(":1.5".into());
    request.body[1] = Value::ObjectPath("/other".into());
    assert!(agent
        .handle(&request)
        .unwrap()
        .error_name
        .unwrap()
        .ends_with("NoSecrets"));
    request.body[1] = Value::ObjectPath(PROFILE.into());
    request.body[4] = Value::U32(3);
    assert!(agent
        .handle(&request)
        .unwrap()
        .error_name
        .unwrap()
        .ends_with("NoSecrets"));
    assert!(agent.secret.0.is_empty());
}

#[test]
fn update_refusal_leaves_the_saved_settings_untouched_and_service_loss_is_explicit() {
    let mut fixture = Fixture::new();
    let mut cmd = command(config(Method::Peap, Some(0)));
    let before = saved(&fixture.execute(&cmd));
    if let Command::Enterprise { config, saved, .. } = &mut cmd {
        config.identity = "correction@example.test".into();
        *saved = Some(before.clone());
    }
    fixture.scenario("deny-update");
    failed(&fixture.execute(&cmd));
    let current = fixture
        .client
        .call(Message::call(
            nm::SERVICE,
            PROFILE,
            nm::CONNECTION_INTERFACE,
            "GetSettings",
            vec![],
        ))
        .unwrap();
    assert_eq!(current.body[0], before.settings);
    fixture.scenario("unavailable");
    let events = fixture.execute(&cmd);
    failed(&events);
    assert!(format!("{events:?}").contains("unavailable"));
}

#[test]
fn network_matching_separates_personal_and_enterprise_profiles_with_the_same_ssid() {
    let (objects, mut profiles) = crate::fixture::machine();
    let mut enterprise = profiles.values().next().unwrap().clone();
    enterprise.path = "/first".into();
    enterprise.key_management = "wpa-eap".into();
    profiles.insert(enterprise.path.clone(), enterprise);
    let machine = nm::machine_of(&objects, &profiles);
    assert_eq!(
        machine.devices[0].networks[0]
            .saved
            .as_ref()
            .unwrap()
            .key_management,
        "wpa-psk"
    );
}

#[test]
fn tls_accepts_unencrypted_pem_and_pkcs12_only_with_their_explicit_credential_settings() {
    let mut fixture = Fixture::new();
    let (cert, key) = fixture.certificates();
    let plain = fixture.directory.join("plain.key");
    let bundle = fixture.directory.join("identity.p12");
    for (args, input) in [
        (
            vec![
                "pkey",
                "-in",
                key.as_str(),
                "-out",
                plain.to_str().unwrap(),
                "-passin",
                "stdin",
            ],
            b"fixture-key-passphrase\n".as_slice(),
        ),
        (
            vec![
                "pkcs12",
                "-export",
                "-in",
                cert.as_str(),
                "-inkey",
                key.as_str(),
                "-out",
                bundle.to_str().unwrap(),
                "-passin",
                "stdin",
                "-passout",
                "stdin",
            ],
            b"fixture-key-passphrase\nfixture-key-passphrase\n".as_slice(),
        ),
    ] {
        let mut child = Process::new("openssl")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        assert!(child.wait().unwrap().success());
    }
    for unencrypted in [true, false] {
        let mut config = config(Method::Tls, None);
        config.client_cert = if unencrypted {
            cert.clone()
        } else {
            std::fs::canonicalize(&bundle)
                .unwrap()
                .to_str()
                .unwrap()
                .into()
        };
        config.private_key = std::fs::canonicalize(if unencrypted { &plain } else { &bundle })
            .unwrap()
            .to_str()
            .unwrap()
            .into();
        config.unencrypted_key = unencrypted;
        let mut cmd = command(config);
        if let Command::Enterprise { secret, .. } = &mut cmd {
            secret.0 = if unencrypted {
                String::new()
            } else {
                "fixture-key-passphrase".into()
            };
        }
        succeeded(&fixture.execute(&cmd));
        let written = fixture.written();
        let section = written.entry("802-1x").unwrap();
        assert_eq!(
            nm::number(section, "private-key-password-flags"),
            if unencrypted { 4 } else { 2 }
        );
        if unencrypted {
            assert!(section.entry("private-key-password").is_none());
        }
    }
}

#[test]
fn private_manager_files_stay_in_the_tests_owned_scratch_until_the_manager_stops() {
    let fixture = Fixture::new();
    let directory = fixture.directory.join("");
    assert!(
        directory.starts_with(seeddesk_app_services::test_support::scratch_root(
            "eap-fixture"
        )),
        "manager files must be private to this test, not shared by namespace PIDs"
    );
    assert!(std::fs::read_to_string(directory.join("startup.txt"))
        .unwrap()
        .contains("ready"));
    drop(fixture);
    assert!(
        !directory.exists(),
        "the retired manager must leave no private fixture files"
    );
}

#[test]
fn failed_fixture_startup_terminates_its_bus_as_well_as_its_python_parent() {
    let directory = match Fixture::start(true) {
        Ok(_) => panic!("injected startup must fail"),
        Err(directory) => directory,
    };
    assert!(std::fs::read_to_string(directory.join("startup.txt"))
        .unwrap()
        .contains("private-bus-listening"));
    let deadline = std::time::Instant::now() + STARTUP_BUDGET;
    while std::os::unix::net::UnixStream::connect(directory.join("bus")).is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "a failed fixture left its bus accepting connections"
        );
        // The bus is the fixture's child, so nothing here can watch it end.
        std::thread::yield_now();
    }
    drop(directory);
}

#[test]
fn a_wpa3_transition_network_keeps_its_working_personal_saved_profile() {
    use crate::model::Saved;
    let objects = nm::Objects::from_entries([
        (
            nm::MANAGER_PATH.into(),
            vec![(nm::MANAGER_INTERFACE.into(), Value::empty_options())],
        ),
        (
            "/device".into(),
            vec![
                (
                    nm::DEVICE_INTERFACE.into(),
                    Value::options([
                        ("Interface".into(), Value::Str("test-radio".into())),
                        ("DeviceType".into(), Value::U32(2)),
                    ]),
                ),
                (
                    nm::WIRELESS_INTERFACE.into(),
                    Value::options([(
                        "AccessPoints".into(),
                        Value::Array {
                            element: "o".into(),
                            items: vec![Value::ObjectPath("/ap".into())],
                        },
                    )]),
                ),
            ],
        ),
        (
            "/ap".into(),
            vec![(
                nm::ACCESS_POINT_INTERFACE.into(),
                Value::options([
                    ("Ssid".into(), Value::bytes(b"Campus")),
                    ("RsnFlags".into(), Value::U32(0x500)),
                ]),
            )],
        ),
    ]);
    let profiles = std::collections::BTreeMap::from([
        (
            "/enterprise".into(),
            Saved {
                path: "/enterprise".into(),
                kind: "802-11-wireless".into(),
                ssid: b"Campus".to_vec(),
                key_management: "wpa-eap".into(),
                ..Default::default()
            },
        ),
        (
            "/personal".into(),
            Saved {
                path: "/personal".into(),
                kind: "802-11-wireless".into(),
                ssid: b"Campus".to_vec(),
                key_management: "wpa-psk".into(),
                ..Default::default()
            },
        ),
    ]);
    let machine = nm::machine_of(&objects, &profiles);
    assert_eq!(
        machine.devices[0].networks[0].saved.as_ref().unwrap().path,
        "/personal"
    );
}

#[test]
fn a_restarted_manager_cannot_reuse_an_old_attempts_path_for_cancellation_or_cached_profiles() {
    let mut fixture = Fixture::new();
    succeeded(&fixture.execute(&command(config(Method::Peap, Some(0)))));
    fixture.client.describe().unwrap();
    fixture.call("ReplaceOwner", vec![]);
    fixture.execute(&Command::CancelEnterprise { token: 1 });
    assert!(!fixture.calls().iter().any(|c| c == "DeactivateConnection"));
    let error = fixture.client.describe().unwrap_err();
    assert!(error.to_string().contains("restarted"));
}

#[test]
fn an_admitted_save_keeps_its_receipt_and_is_held_until_its_attempt_ends() {
    let mut fixture = Fixture::new();
    fixture.scenario("success");
    let (cmd, operation) = admitted(&mut fixture, config(Method::Peap, Some(0)));
    succeeded(&fixture.execute(&cmd));
    assert_eq!(
        operation.receipt().map(|receipt| receipt.path),
        Some(PROFILE.to_owned()),
        "the receipt is kept the moment the profile is stored"
    );
    assert!(
        !operation.settled(),
        "an attempt started is not yet a connection"
    );
    assert!(fixture.client.holds_custody());
    // The form was cancelled: exactly this attempt is stopped, and the
    // stored profile stays.
    operation.cancel();
    fixture.client.poll_enterprise().unwrap();
    assert_eq!(operation.outcome(), Some(Outcome::Cancelled));
    assert!(!fixture.client.holds_custody());
    let calls = fixture.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| *c == "DeactivateConnection")
            .count(),
        1
    );
    assert!(!calls.iter().any(|c| c == "Delete"));
}

#[test]
fn a_replaced_manager_leaves_cleanup_uncertain_without_retargeting() {
    let mut fixture = Fixture::new();
    let (cmd, operation) = admitted(&mut fixture, config(Method::Peap, Some(0)));
    succeeded(&fixture.execute(&cmd));
    let receipt = operation.receipt().unwrap();
    operation.cancel();
    fixture.call("ReplaceOwner", vec![]);
    fixture.client.poll_enterprise().unwrap();
    assert!(matches!(operation.outcome(), Some(Outcome::Uncertain(_))));
    assert_eq!(operation.receipt(), Some(receipt));
    assert!(!fixture.client.holds_custody());
    assert!(!fixture
        .calls()
        .iter()
        .any(|call| call == "DeactivateConnection"));
}

#[test]
fn a_save_cancelled_while_storing_keeps_the_profile_and_starts_nothing() {
    let mut fixture = Fixture::new();
    fixture.scenario("success");
    let (cmd, operation) = admitted(&mut fixture, config(Method::Peap, Some(0)));
    operation.cancel();
    failed(&fixture.execute(&cmd));
    assert_eq!(operation.outcome(), Some(Outcome::Cancelled));
    assert_eq!(
        operation.receipt().map(|receipt| receipt.path),
        Some(PROFILE.to_owned())
    );
    assert!(!fixture.calls().iter().any(|c| c == "ActivateConnection"));
    assert!(!fixture.client.holds_custody());
}

#[test]
fn a_refused_activation_settles_the_save_with_its_receipt_and_a_restart_refuses_it() {
    let mut fixture = Fixture::new();
    fixture.scenario("deny-activate");
    let (cmd, operation) = admitted(&mut fixture, config(Method::Peap, Some(0)));
    failed(&fixture.execute(&cmd));
    assert!(matches!(operation.outcome(), Some(Outcome::Failed(_))));
    assert!(operation.receipt().is_some());
    assert!(!fixture.client.holds_custody());

    // A save admitted under one manager is never carried out by another.
    drop(fixture);
    let mut fixture = Fixture::new();
    fixture.scenario("success");
    let (cmd, operation) = admitted(&mut fixture, config(Method::Peap, Some(0)));
    fixture.call("ReplaceOwner", vec![]);
    failed(&fixture.execute(&cmd));
    assert!(matches!(operation.outcome(), Some(Outcome::Failed(_))));
    assert!(operation.receipt().is_none());
    assert!(!fixture.calls().iter().any(|c| c == "AddConnection2"));
}

#[test]
fn row_actions_of_a_replaced_manager_reach_nothing() {
    let mut fixture = Fixture::new();
    fixture.scenario("success");
    let events = fixture.execute(&command(config(Method::Peap, Some(0))));
    let stored = saved(&events);
    let uuid = nm::saved_of(PROFILE, &stored.settings).uuid;
    let shown = crate::client::Profile {
        owner: fixture.client.network_manager_owner().unwrap(),
        path: PROFILE.into(),
        uuid,
    };
    // Another profile at the same path, under the same manager, is refused.
    let other = crate::client::Profile {
        uuid: "another-profile".into(),
        ..shown.clone()
    };
    assert!(fixture
        .client
        .carry_out(&Command::Forget { profile: other })
        .is_err());
    fixture.call("ReplaceOwner", vec![]);
    assert!(fixture
        .client
        .carry_out(&Command::Forget {
            profile: shown.clone()
        })
        .is_err());
    assert!(fixture
        .client
        .carry_out(&Command::Connect {
            device: "/device/1".into(),
            profile: shown,
            intent: crate::client::Intent::Profile,
        })
        .is_err());
    let calls = fixture.calls();
    assert!(!calls.iter().any(|c| c == "Delete"));
    assert_eq!(
        calls.iter().filter(|c| *c == "ActivateConnection").count(),
        1,
        "only the save's own activation ran"
    );
}

#[test]
fn a_failed_personal_join_is_corrected_on_the_profile_it_stored() {
    use crate::model::Security;
    let mut fixture = Fixture::new();
    let owner = fixture.client.network_manager_owner().unwrap();
    let joined = fixture
        .client
        .join(&Command::Join {
            owner: owner.clone(),
            device: "/device/1".into(),
            access_point: "/ap/1".into(),
            name: "Home".into(),
            ssid: b"Home".to_vec(),
            security: Security::Wpa2,
            secret: "wrong-passphrase".into(),
        })
        .unwrap();
    assert_eq!(joined.saved, PROFILE);
    assert_eq!(joined.owner, owner);
    assert!(joined.active.ends_with("/ActiveConnection/1"));
    let corrected = fixture
        .client
        .join(&Command::Rejoin {
            owner: owner.clone(),
            saved: joined.saved.clone(),
            device: "/device/1".into(),
            access_point: "/ap/1".into(),
            ssid: b"Home".to_vec(),
            security: Security::Wpa2,
            secret: "right-passphrase".into(),
        })
        .unwrap();
    assert_eq!(corrected.saved, joined.saved);
    let written = fixture.written();
    assert_eq!(
        nm::text(written.entry("802-11-wireless-security").unwrap(), "psk"),
        "right-passphrase"
    );
    let calls = fixture.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| *c == "AddAndActivateConnection")
            .count(),
        1,
        "no second profile is stored"
    );
    assert_eq!(calls.iter().filter(|c| *c == "Update2").count(), 1);
    // A profile for another network is not corrected.
    assert!(fixture
        .client
        .join(&Command::Rejoin {
            owner: owner.clone(),
            saved: joined.saved.clone(),
            device: "/device/1".into(),
            access_point: "/ap/1".into(),
            ssid: b"Elsewhere".to_vec(),
            security: Security::Wpa2,
            secret: "right-passphrase".into(),
        })
        .is_err());
    fixture
        .client
        .carry_out(&Command::CancelJoin {
            owner,
            active: corrected.active,
        })
        .unwrap();
    assert!(fixture.calls().iter().any(|c| c == "DeactivateConnection"));
}
