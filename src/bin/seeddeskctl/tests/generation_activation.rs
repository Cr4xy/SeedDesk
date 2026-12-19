use crate::cli::{Cli, Commands};
use crate::generation::activation::{
    parse_application_artifacts, parse_application_identities, parse_removed_repository_apps,
    validate_activation_token,
};
use crate::generation::protocol::{
    validate_opaque_request_id, GenerationControlCommand, GenerationControlRequest,
    GenerationControlResponse, GENERATION_CONTROL_VERSION, MAX_GENERATION_CONTROL_MESSAGE_BYTES,
};
use crate::trust::verify_release_artifact;
use clap::Parser;
use seeddesk::desktop_protocol::MAX_APPLICATIONS;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
#[test]
fn bundled_application_replacement_has_a_bounded_correlated_wire_form() {
    let request_id = "9".repeat(64);
    let encoded = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ReplaceBundledApplications {
            request_id: request_id.clone(),
            build_id: "exact-build".to_owned(),
            applications: BTreeMap::from([(
                "standing-tool".to_owned(),
                PathBuf::from("/workspace/target/release/standing-tool"),
            )]),
        },
    })
    .unwrap();
    assert_eq!(
        encoded,
        format!(
            r#"{{"version":7,"command":"replace_bundled_applications","request_id":"{request_id}","build_id":"exact-build","applications":{{"standing-tool":"/workspace/target/release/standing-tool"}}}}"#
        )
    );
    assert!(encoded.len() <= MAX_GENERATION_CONTROL_MESSAGE_BYTES);
    assert!(serde_json::from_str::<GenerationControlRequest>(&encoded).is_ok());
    assert!(serde_json::from_str::<GenerationControlRequest>(&format!(
        r#"{{"version":7,"command":"replace_bundled_applications","request_id":"{request_id}","build_id":"exact-build","applications":{{}},"removed":["old-app"]}}"#
    ))
    .is_err());

    let token = "550e8400-e29b-41d4-a716-446655440000";
    let answered = format!(
        r#"{{"status":"applications_replaced","version":7,"request_id":"{request_id}","build_id":"exact-build","applications":["standing-tool"],"activation_token":"{token}"}}"#
    );
    assert!(matches!(
        serde_json::from_str::<GenerationControlResponse>(&answered).unwrap(),
        GenerationControlResponse::ApplicationsReplaced {
            version,
            request_id: answered_id,
            build_id,
            applications,
            activation_token,
        } if version == GENERATION_CONTROL_VERSION
            && answered_id == request_id
            && build_id == "exact-build"
            && applications == vec!["standing-tool".to_owned()]
            && activation_token == token
    ));
    // Requires `activation_token` for later confirmation so an answer without it fails decode.
    // `GENERATION_CONTROL_VERSION` was bumped because prior controllers decode this status strictly
    // and would hit a parse failure instead of a version refusal.
    assert!(serde_json::from_str::<GenerationControlResponse>(&format!(
        r#"{{"status":"applications_replaced","version":7,"request_id":"{request_id}","build_id":"exact-build","applications":["standing-tool"]}}"#
    ))
    .is_err());
    assert!(validate_activation_token(token).is_ok());
}

#[test]
fn bundled_application_confirmation_has_a_bounded_correlated_wire_form() {
    let request_id = "8".repeat(64);
    let token = "550e8400-e29b-41d4-a716-446655440000";
    let applications = vec!["other-tool".to_owned(), "standing-tool".to_owned()];
    let encoded = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ConfirmBundledApplications {
            request_id: request_id.clone(),
            build_id: "exact-build".to_owned(),
            applications: applications.clone(),
            activation_token: token.to_owned(),
        },
    })
    .unwrap();
    assert_eq!(
        encoded,
        format!(
            r#"{{"version":7,"command":"confirm_bundled_applications","request_id":"{request_id}","build_id":"exact-build","applications":["other-tool","standing-tool"],"activation_token":"{token}"}}"#
        )
    );
    assert!(encoded.len() <= MAX_GENERATION_CONTROL_MESSAGE_BYTES);
    assert!(serde_json::from_str::<GenerationControlRequest>(&encoded).is_ok());
    assert!(serde_json::from_str::<GenerationControlRequest>(&format!(
        r#"{{"version":7,"command":"confirm_bundled_applications","request_id":"{request_id}","build_id":"exact-build","applications":["standing-tool"],"activation_token":"{token}","catalog":"/workspace/catalog.json"}}"#
    ))
    .is_err());

    let answered = format!(
        r#"{{"status":"bundled_applications_confirmed","version":7,"request_id":"{request_id}","build_id":"exact-build","applications":["other-tool","standing-tool"],"activation_token":"{token}"}}"#
    );
    assert!(matches!(
        serde_json::from_str::<GenerationControlResponse>(&answered).unwrap(),
        GenerationControlResponse::BundledApplicationsConfirmed {
            version,
            request_id: answered_id,
            build_id,
            applications: answered_applications,
            activation_token,
        } if version == GENERATION_CONTROL_VERSION
            && answered_id == request_id
            && build_id == "exact-build"
            && answered_applications == applications
            && activation_token == token
    ));
    assert!(serde_json::from_str::<GenerationControlResponse>(&format!(
        r#"{{"status":"bundled_applications_confirmed","version":7,"request_id":"{request_id}","build_id":"exact-build","applications":["standing-tool"]}}"#
    ))
    .is_err());

    // The confirmation names IDs rather than artifacts, in the one order
    // the broker recorded them in, and refuses an empty, repeated, or
    // malformed set before anything reaches a socket.
    assert_eq!(
        parse_application_identities(&["standing-tool".to_owned(), "other-tool".to_owned()])
            .unwrap(),
        applications
    );
    for invalid in [
        vec![],
        vec!["standing-tool".to_owned(), "standing-tool".to_owned()],
        vec!["Standing-Tool".to_owned()],
        vec!["standing tool".to_owned()],
        vec![String::new()],
        vec!["standing-tool=/workspace/target/release/standing-tool".to_owned()],
    ] {
        assert!(
            parse_application_identities(&invalid).is_err(),
            "{invalid:?}"
        );
    }

    let parsed = Cli::try_parse_from([
        "seeddeskctl",
        "confirm-bundled-applications",
        "--request-id",
        &request_id,
        "--expected-build-id",
        "exact-build",
        "--application",
        "standing-tool",
        "--activation-token",
        token,
    ])
    .unwrap();
    let Commands::ConfirmBundledApplications {
        request_id: parsed_id,
        expected_build_id,
        applications: parsed_applications,
        activation_token,
    } = parsed.command
    else {
        panic!("the confirmation subcommand parsed as another operation");
    };
    assert_eq!(parsed_id, request_id);
    assert_eq!(expected_build_id, "exact-build");
    assert_eq!(parsed_applications, vec!["standing-tool".to_owned()]);
    assert_eq!(activation_token, token);
    assert!(Cli::try_parse_from([
        "seeddeskctl",
        "confirm-bundled-applications",
        "--request-id",
        &request_id,
        "--expected-build-id",
        "exact-build",
        "--activation-token",
        token,
    ])
    .is_err());
}

#[test]
fn bundled_application_replacement_arguments_are_strict() {
    let request_id = "0123456789abcdef".repeat(4);
    validate_opaque_request_id("replacement request ID", &request_id).unwrap();
    for invalid in [
        "",
        "abc123",
        &"g".repeat(64),
        &"A".repeat(64),
        &"0".repeat(63),
        &"0".repeat(65),
    ] {
        assert!(
            validate_opaque_request_id("replacement request ID", invalid).is_err(),
            "{invalid:?}"
        );
    }

    assert!(Cli::try_parse_from([
        "seeddeskctl",
        "replace-bundled-applications",
        "--request-id",
        &request_id,
        "--expected-build-id",
        "exact-build",
    ])
    .is_err());
    let parsed = Cli::try_parse_from([
        "seeddeskctl",
        "replace-bundled-applications",
        "--request-id",
        &request_id,
        "--expected-build-id",
        "exact-build",
        "--application",
        "standing-tool=/workspace/target/release/standing-tool",
        "--application",
        "other-tool=/workspace/target/release/other-tool",
    ])
    .unwrap();
    let Commands::ReplaceBundledApplications {
        request_id: parsed_id,
        expected_build_id,
        applications,
    } = parsed.command
    else {
        panic!("the replacement subcommand parsed as another operation");
    };
    assert_eq!(parsed_id, request_id);
    assert_eq!(expected_build_id, "exact-build");
    assert_eq!(
        parse_application_artifacts(&applications)
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["other-tool".to_owned(), "standing-tool".to_owned()]
    );

    assert!(parse_application_artifacts(&[
        "standing-tool=/first".to_owned(),
        "standing-tool=/second".to_owned(),
    ])
    .is_err());
    assert!(parse_application_artifacts(&["standing-tool".to_owned()]).is_err());
    assert!(parse_application_artifacts(&["Standing-Tool=/build/tool".to_owned()]).is_err());

    let root = tempfile::tempdir().unwrap();
    let unreadable = root.path().join("not-executable");
    seeddesk_atomic_file::write(&unreadable, b"data").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(verify_release_artifact(&unreadable, "replacement application").is_err());
    let linked = root.path().join("linked");
    std::os::unix::fs::symlink(&unreadable, &linked).unwrap();
    assert!(verify_release_artifact(&linked, "replacement application").is_err());
}

#[test]
fn application_artifact_arguments_are_strict_and_extensible() {
    let parsed = parse_application_artifacts(&[
        "mutator=/build/seeddesk-mutator".to_owned(),
        "future-panel=/build/panel".to_owned(),
    ])
    .unwrap();
    assert_eq!(
        parsed.get("future-panel"),
        Some(&PathBuf::from("/build/panel"))
    );
    assert!(
        parse_application_artifacts(&["same=/first".to_owned(), "same=/second".to_owned(),])
            .is_err()
    );
    assert!(parse_application_artifacts(&["Unsafe=/build/app".to_owned()]).is_err());
    let too_many = (0..=MAX_APPLICATIONS)
        .map(|index| format!("app-{index}=/build/app-{index}"))
        .collect::<Vec<_>>();
    assert!(parse_application_artifacts(&too_many).is_err());

    assert_eq!(
        parse_removed_repository_apps(&["old-app".to_owned()], &parsed).unwrap(),
        BTreeSet::from(["old-app".to_owned()])
    );
    assert!(parse_removed_repository_apps(&["future-panel".to_owned()], &parsed).is_err());
    assert!(parse_removed_repository_apps(&["Bad_App".to_owned()], &parsed).is_err());
    assert!(
        parse_removed_repository_apps(&["old-app".to_owned(), "old-app".to_owned()], &parsed,)
            .is_err()
    );
}

/// A change to the user application layer has one strict wire form, with a
/// catalog exactly when it installs something, and its answer is the layer
/// as the change left it.
#[test]
fn user_application_changes_have_one_strict_wire_form() {
    let encoded = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::UpdateUserApplications {
            build_inputs: BTreeMap::new(),
            catalog: Some(PathBuf::from("/built/catalog.json")),
            applications: BTreeMap::from([(
                "sketchpad".to_owned(),
                PathBuf::from("/built/seeddesk-app-sketchpad"),
            )]),
            removed: BTreeSet::from(["calculator".to_owned()]),
        },
    })
    .unwrap();
    assert_eq!(
        encoded,
        r#"{"version":7,"command":"update_user_applications","catalog":"/built/catalog.json","applications":{"sketchpad":"/built/seeddesk-app-sketchpad"},"build_inputs":{},"removed":["calculator"]}"#
    );
    assert!(serde_json::from_str::<GenerationControlRequest>(&encoded).is_ok());
    let removal = serde_json::to_string(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::UpdateUserApplications {
            build_inputs: BTreeMap::new(),
            catalog: None,
            applications: BTreeMap::new(),
            removed: BTreeSet::from(["calculator".to_owned()]),
        },
    })
    .unwrap();
    assert_eq!(
        removal,
        r#"{"version":7,"command":"update_user_applications","catalog":null,"applications":{},"build_inputs":{},"removed":["calculator"]}"#
    );
    assert!(serde_json::from_str::<GenerationControlRequest>(
        r#"{"version":7,"command":"update_user_applications","catalog":null,"applications":{},"removed":[],"build_id":"exact-build"}"#
    )
    .is_err());
    assert_eq!(
        serde_json::to_string(&GenerationControlRequest {
            version: GENERATION_CONTROL_VERSION,
            command: GenerationControlCommand::UserApplications {},
        })
        .unwrap(),
        r#"{"version":7,"command":"user_applications"}"#
    );

    let answered = r#"{"status":"user_applications","version":7,"applications":[{"id":"sketchpad","build_id":"user-build","build_inputs":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","laid_over":true}]}"#;
    assert!(matches!(
        serde_json::from_str::<GenerationControlResponse>(answered).unwrap(),
        GenerationControlResponse::UserApplications { version, applications }
            if version == GENERATION_CONTROL_VERSION
                && applications.len() == 1
                && applications[0].id == "sketchpad"
                && applications[0].build_id == "user-build"
                && applications[0].build_inputs == Some("a".repeat(64))
                && applications[0].laid_over
    ));
    assert!(serde_json::from_str::<GenerationControlResponse>(
        r#"{"status":"user_applications","version":7,"applications":[{"id":"sketchpad","build_id":"user-build"}]}"#
    )
    .is_err());

    let parsed = Cli::try_parse_from([
        "seeddeskctl",
        "update-user-applications",
        "--catalog",
        "/built/catalog.json",
        "--application",
        "sketchpad=/built/seeddesk-app-sketchpad",
        "--removed",
        "calculator",
    ])
    .unwrap();
    assert!(matches!(
        parsed.command,
        Commands::UpdateUserApplications { catalog, applications, removed }
            if catalog == Some(PathBuf::from("/built/catalog.json"))
                && applications == ["sketchpad=/built/seeddesk-app-sketchpad"]
                && removed == ["calculator"]
    ));
    assert!(matches!(
        Cli::try_parse_from(["seeddeskctl", "user-applications"])
            .unwrap()
            .command,
        Commands::UserApplications
    ));
}
