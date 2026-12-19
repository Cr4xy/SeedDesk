use crate::generation::protocol::{
    query_broker_identity, GenerationControlCommand, GenerationControlRequest,
    GenerationControlResponse, GENERATION_CONTROL_VERSION,
};
use seeddesk::desktop_observation::DESKTOP_OBSERVATION_SCHEMA;
use seeddesk::widget_inspection::{
    ui_inventory_revision, UiInventory, UiInventorySource, UiInventorySourceStatus,
    UI_INVENTORY_SCHEMA,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

fn identity_query(
    responses: impl IntoIterator<Item = serde_json::Value>,
) -> (anyhow::Result<(u32, String)>, Vec<serde_json::Value>) {
    let mut responses = responses.into_iter();
    let mut requests = Vec::new();
    let result = query_broker_identity(|request| {
        requests.push(serde_json::from_slice(request).unwrap());
        Ok(serde_json::to_vec(&responses.next().expect("unexpected identity retry")).unwrap())
    });
    assert!(
        responses.next().is_none(),
        "identity query stopped too early"
    );
    (result, requests)
}

#[test]
fn broker_identity_reads_a_matching_peer_without_retrying() {
    let build = "214ac2829f9411fdbb46a93eb3534bcbaa61140f";
    let (result, requests) = identity_query([serde_json::json!({
        "version": GENERATION_CONTROL_VERSION, "status": "identity", "build_id": build,
    })]);
    assert_eq!(
        result.unwrap(),
        (GENERATION_CONTROL_VERSION, build.to_owned())
    );
    assert_eq!(
        requests,
        [serde_json::json!({
            "version": GENERATION_CONTROL_VERSION, "command": "broker_identity",
        })]
    );
}

#[test]
fn broker_identity_crosses_a_control_version_change_for_restart() {
    // A new controller must read the standing broker before replacing it;
    // rollback can also leave a controller addressing a newer broker.
    for version in [5, GENERATION_CONTROL_VERSION + 1] {
        let (result, requests) = identity_query([
            serde_json::json!({
                "version": version, "status": "rejected",
                "reason": format!("unsupported generation control version {GENERATION_CONTROL_VERSION}"),
            }),
            serde_json::json!({
                "version": version, "status": "identity", "build_id": "previous-build",
            }),
        ]);
        assert_eq!(result.unwrap(), (version, "previous-build".to_owned()));
        assert_eq!(
            requests,
            [
                serde_json::json!({"version": GENERATION_CONTROL_VERSION, "command": "broker_identity"}),
                serde_json::json!({"version": version, "command": "broker_identity"}),
            ]
        );
    }
}

#[test]
fn broker_identity_refusals_never_retry_more_than_once() {
    for version in [0, GENERATION_CONTROL_VERSION] {
        let (result, requests) = identity_query([serde_json::json!({
            "version": version, "status": "rejected", "reason": "query unavailable",
        })]);
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("query unavailable"));
        assert_eq!(requests.len(), 1);
    }
    let (result, requests) = identity_query([
        serde_json::json!({"version":5, "status":"rejected", "reason":"version mismatch"}),
        serde_json::json!({"version":4, "status":"rejected", "reason":"query refused"}),
    ]);
    assert!(result.unwrap_err().to_string().contains("query refused"));
    assert_eq!(requests.len(), 2);
}

#[test]
fn broker_identity_requires_the_answer_to_match_the_queried_version() {
    let unexpected = serde_json::json!({
        "version": 4, "status": "identity", "build_id": "previous-build",
    });
    let (result, requests) = identity_query([unexpected.clone()]);
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("changed its answer"));
    assert_eq!(requests.len(), 1);
    let (result, requests) = identity_query([
        serde_json::json!({"version":5, "status":"rejected", "reason":"version mismatch"}),
        unexpected,
    ]);
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("changed its answer"));
    assert_eq!(requests.len(), 2);
}

#[test]
fn broker_identity_refuses_malformed_answers_and_transport_errors() {
    for response in [
        serde_json::json!({"version": GENERATION_CONTROL_VERSION, "status":"identity", "build_id":"unsafe/build"}),
        serde_json::json!({"version": GENERATION_CONTROL_VERSION, "status":"identity", "build_id":""}),
        serde_json::json!({"version": GENERATION_CONTROL_VERSION, "status":"identity"}),
        serde_json::json!({"version": GENERATION_CONTROL_VERSION, "status":"identity", "build_id":"build", "extra":true}),
        serde_json::json!({"version": GENERATION_CONTROL_VERSION, "status":"activated", "build_id":"build"}),
        serde_json::json!({"version": "5", "status":"rejected", "reason":"version mismatch"}),
        serde_json::json!({"version": u64::from(u32::MAX) + 1, "status":"rejected", "reason":"version mismatch"}),
    ] {
        let (result, requests) = identity_query([response.clone()]);
        assert!(result.is_err(), "accepted malformed identity: {response}");
        assert_eq!(requests.len(), 1);
    }
    let mut requests = 0;
    let result = query_broker_identity(|_| {
        requests += 1;
        anyhow::bail!("endpoint unavailable")
    });
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("endpoint unavailable"));
    assert_eq!(requests, 1);
}

#[test]
fn preview_activation_request_has_a_bounded_typed_shape() {
    let encoded = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ActivateBundle {
            candidate_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .to_owned(),
        },
    })
    .unwrap();
    assert_eq!(
        encoded,
        r#"{"version":7,"command":"activate_bundle","candidate_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}"#
    );
    assert!(serde_json::from_str::<GenerationControlRequest>(&encoded).is_ok());
    assert!(serde_json::from_str::<GenerationControlRequest>(
        r#"{"version":7,"command":"activate_bundle","candidate_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","unexpected":true}"#
    )
    .is_err());
    let direct = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ActivateApplications {
            preview_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .to_owned(),
            build_id: "exact-build".to_owned(),
            catalog: PathBuf::from("/workspace/target/catalog.json"),
            applications: BTreeMap::from([(
                "changed-app".to_owned(),
                PathBuf::from("/workspace/target/release/seeddesk-app-changed-app"),
            )]),
            removed: BTreeSet::from(["old-app".to_owned()]),
        },
    })
    .unwrap();
    assert_eq!(
        direct,
        r#"{"version":7,"command":"activate_applications","preview_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","build_id":"exact-build","catalog":"/workspace/target/catalog.json","applications":{"changed-app":"/workspace/target/release/seeddesk-app-changed-app"},"removed":["old-app"]}"#
    );
    // A preview of several builds names each build's catalog; the broker's
    // own wire test decodes exactly these bytes.
    let builds = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ActivateApplicationBuilds {
            preview_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .to_owned(),
            build_id: "preview-build".to_owned(),
            catalogs: BTreeMap::from([
                (
                    "build-one".to_owned(),
                    PathBuf::from("/workspace/target/builds/build-one.json"),
                ),
                (
                    "build-two".to_owned(),
                    PathBuf::from("/workspace/target/builds/build-two.json"),
                ),
            ]),
            applications: BTreeMap::from([
                (
                    "first-app".to_owned(),
                    PathBuf::from("/workspace/target/release/seeddesk-app-first-app"),
                ),
                (
                    "second-app".to_owned(),
                    PathBuf::from("/workspace/target/release/seeddesk-app-second-app"),
                ),
            ]),
            removed: BTreeSet::from(["old-app".to_owned()]),
        },
    })
    .unwrap();
    assert_eq!(
        builds,
        r#"{"version":7,"command":"activate_application_builds","preview_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","build_id":"preview-build","catalogs":{"build-one":"/workspace/target/builds/build-one.json","build-two":"/workspace/target/builds/build-two.json"},"applications":{"first-app":"/workspace/target/release/seeddesk-app-first-app","second-app":"/workspace/target/release/seeddesk-app-second-app"},"removed":["old-app"]}"#
    );
    let confirmation = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ConfirmActive {
            candidate_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .to_owned(),
            activation_token: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
        },
    })
    .unwrap();
    assert_eq!(
        confirmation,
        r#"{"version":7,"command":"confirm_active","candidate_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","activation_token":"550e8400-e29b-41d4-a716-446655440000"}"#
    );
    let confirmed = serde_json::to_string(&GenerationControlResponse::Confirmed {
        version: GENERATION_CONTROL_VERSION,
        candidate_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned(),
        build_id: "exact-build".to_owned(),
        activation_token: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
    })
    .unwrap();
    assert_eq!(
        confirmed,
        r#"{"status":"confirmed","version":7,"candidate_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","build_id":"exact-build","activation_token":"550e8400-e29b-41d4-a716-446655440000"}"#
    );
    assert!(serde_json::from_str::<GenerationControlResponse>(
        r#"{"status":"confirmed","version":7,"candidate_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","activation_token":"550e8400-e29b-41d4-a716-446655440000"}"#
    )
    .is_err());
}

#[test]
fn desktop_observation_control_messages_are_strict_and_versioned() {
    let request = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ObserveDesktop {},
    })
    .unwrap();
    assert_eq!(request, r#"{"version":7,"command":"observe_desktop"}"#);
    assert!(serde_json::from_str::<GenerationControlRequest>(
        r#"{"version":7,"command":"observe_desktop","titles":true}"#
    )
    .is_err());

    let response = serde_json::json!({
        "status": "observed",
        "version": GENERATION_CONTROL_VERSION,
        "observation": {
            "schema": DESKTOP_OBSERVATION_SCHEMA,
            "sequence": 1,
            "session_id": "550e8400-e29b-41d4-a716-446655440000",
            "broker_build_id": "broker-build",
            "desktop_build_id": "desktop-build",
            "launches_total": 0,
            "launches_complete": true,
            "windows_total": 0,
            "windows_complete": true,
            "outputs": [],
            "launches": [],
            "windows": [],
        },
    });
    assert!(matches!(
        serde_json::from_value::<GenerationControlResponse>(response).unwrap(),
        GenerationControlResponse::Observed {
            version: GENERATION_CONTROL_VERSION,
            observation,
        } if observation.complete()
    ));
}

#[test]
fn semantic_inventory_control_messages_are_strict_and_versioned() {
    let request = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::UiInventory {},
    })
    .unwrap();
    assert_eq!(request, r#"{"version":7,"command":"ui_inventory"}"#);
    assert!(serde_json::from_str::<GenerationControlRequest>(
        r#"{"version":7,"command":"ui_inventory","unbounded":true}"#
    )
    .is_err());

    let sources = vec![UiInventorySource {
        authentication: None,
        application_id: "seeddesk-desktop".to_owned(),
        window: None,
        status: UiInventorySourceStatus::Complete,
        build_id: Some("desktop-build".to_owned()),
        nodes_total: Some(0),
        nodes_complete: true,
        nodes: Vec::new(),
    }];
    let inventory = UiInventory {
        schema: UI_INVENTORY_SCHEMA,
        sequence: 8,
        session_id: "session-1".to_owned(),
        broker_build_id: "broker-build".to_owned(),
        desktop_build_id: "desktop-build".to_owned(),
        ui_revision: ui_inventory_revision("desktop-build", 1, true, &sources).unwrap(),
        sources_total: 1,
        sources_complete: true,
        complete: true,
        sources,
    };
    let encoded = serde_json::to_value(GenerationControlResponse::Inventory {
        version: GENERATION_CONTROL_VERSION,
        inventory: inventory.clone(),
    })
    .unwrap();
    assert!(matches!(
        serde_json::from_value::<GenerationControlResponse>(encoded).unwrap(),
        GenerationControlResponse::Inventory {
            version: GENERATION_CONTROL_VERSION,
            inventory: decoded,
        } if decoded == inventory
    ));
}

#[test]
fn scoped_preview_wire_keeps_the_persistent_and_active_identities_separate() {
    use crate::generation::protocol::{ExpectedActiveGeneration, ExpectedUserApplication};
    let token = "550e8400-e29b-41d4-a716-446655440000";
    let request = GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ActivateScopedApplications {
            preview_id: "a".repeat(64),
            build_id: "target-build".to_owned(),
            catalogs: BTreeMap::from([(
                "app-build".to_owned(),
                PathBuf::from("/build/catalog.json"),
            )]),
            applications: BTreeMap::from([("hello".to_owned(), PathBuf::from("/build/hello"))]),
            removed: BTreeSet::from(["gone".to_owned()]),
            expected_user_applications: BTreeMap::from([
                (
                    "hello".to_owned(),
                    ExpectedUserApplication::Installed {
                        build_id: "installed-build".to_owned(),
                        build_inputs: Some("b".repeat(64)),
                    },
                ),
                ("gone".to_owned(), ExpectedUserApplication::Absent {}),
            ]),
            expected_active_generation: Some(ExpectedActiveGeneration {
                candidate_id: "c".repeat(64),
                build_id: "desktop-build".to_owned(),
                activation_token: token.to_owned(),
            }),
        },
    };
    let wire = serde_json::to_value(&request).unwrap();
    assert_eq!(wire["command"], "activate_scoped_applications");
    assert_eq!(
        wire["expected_user_applications"]["hello"]["build_id"],
        "installed-build"
    );
    assert_eq!(
        wire["expected_active_generation"]["build_id"],
        "desktop-build"
    );
    assert_eq!(
        wire["expected_active_generation"]["activation_token"],
        token
    );
    let decoded: GenerationControlRequest = serde_json::from_value(wire.clone()).unwrap();
    assert!(matches!(
        decoded.command,
        GenerationControlCommand::ActivateScopedApplications {
            expected_active_generation: Some(_),
            ..
        }
    ));
    for field in ["candidate_id", "build_id", "activation_token"] {
        let mut partial = wire.clone();
        partial["expected_active_generation"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(serde_json::from_value::<GenerationControlRequest>(partial).is_err());
    }
    let mut unknown = wire;
    unknown["expected_user_applications"]["gone"]["unexpected"] = serde_json::json!(true);
    assert!(serde_json::from_value::<GenerationControlRequest>(unknown).is_err());
}

#[test]
fn scoped_controller_options_and_identity_parser_refuse_partial_or_duplicate_requests() {
    use crate::cli::{Cli, Commands};
    use crate::generation::activation::parse_scoped_identities;
    use clap::Parser;
    let candidate = "a".repeat(64);
    let args = [
        "seeddeskctl",
        "activate-scoped-apps",
        "--preview-id",
        &candidate,
        "--expected-build-id",
        "target-build",
        "--catalog",
        "app-build=/build/catalog.json",
        "--application",
        "hello=/build/hello",
        "--expected-user-app",
        "hello={\"state\":\"absent\"}",
    ];
    assert!(matches!(
        Cli::try_parse_from(args).unwrap().command,
        Commands::ActivateScopedApps {
            expected_active_candidate: None,
            ..
        }
    ));
    let mut partial = args.to_vec();
    partial.extend(["--expected-active-candidate", &candidate]);
    assert!(Cli::try_parse_from(partial).is_err());
    let applications = BTreeMap::from([("hello".to_owned(), PathBuf::from("/build/hello"))]);
    let absent = "hello={\"state\":\"absent\"}".to_owned();
    assert!(parse_scoped_identities(
        std::slice::from_ref(&absent),
        &applications,
        &BTreeSet::new()
    )
    .is_ok());
    assert!(
        parse_scoped_identities(&[absent.clone(), absent], &applications, &BTreeSet::new())
            .is_err()
    );
    for encoded in [
        "stray={\"state\":\"absent\"}",
        "hello={\"state\":\"installed\",\"build_id\":\"ok\",\"build_inputs\":\"malformed\"}",
        "hello={\"state\":\"absent\",\"build_id\":\"extra\"}",
    ] {
        assert!(
            parse_scoped_identities(&[encoded.to_owned()], &applications, &BTreeSet::new())
                .is_err()
        );
    }
}
