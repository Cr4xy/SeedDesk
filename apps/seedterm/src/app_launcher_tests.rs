//! Tests of SeedTerm's private application commands and its exchanges with
//! the desktop's application launcher.
use super::*;
use crate::test_support::write_executable;
use seeddesk_app_storage::test_support::Directory;

#[test]
fn private_commands_are_links_to_seedterm_and_only_catalog_names() {
    let runtime = Directory::new("application-commands");
    let executable = runtime.path.join("seedterm-fixture");
    write_executable(&executable, b"fixture");

    let directory = prepare_in(
        &runtime.path,
        &executable,
        &["focus-timer".to_owned(), "star-chart".to_owned()],
    )
    .unwrap();
    assert_eq!(directory, runtime.path.join(COMMAND_DIRECTORY_NAME));
    assert_eq!(
        fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::read_link(directory.join("focus-timer")).unwrap(),
        executable
    );
    assert_eq!(
        fs::read_link(directory.join("star-chart")).unwrap(),
        executable
    );
    assert!(!directory.join("calculator.exe").exists());
}

#[test]
fn application_names_use_the_repository_catalog_identifier_shape() {
    let longest = "a".repeat(48);
    for valid in ["focus-timer", "star-chart", "h2o-2", longest.as_str()] {
        assert!(valid_application_id(valid), "{valid}");
    }
    for invalid in ["", "Paint", "two--words", "-paint", "paint-", "paint.rs"] {
        assert!(!valid_application_id(invalid), "{invalid}");
    }
}

#[test]
fn launcher_messages_stay_exact() {
    let prepare = serde_json::to_vec(&LauncherRequest::Prepare {
        service: LAUNCHER_SERVICE,
        version: LAUNCHER_SERVICE_VERSION,
    })
    .unwrap();
    assert_eq!(
        prepare,
        br#"{"operation":"prepare","service":"application_launcher","version":1}"#
    );

    let reply = br#"{"result":"launched","version":1,"application":"focus-timer"}"#;
    assert_eq!(
        serde_json::from_slice::<LauncherReply>(reply).unwrap(),
        LauncherReply::Launched {
            version: 1,
            application: "focus-timer".to_owned(),
        }
    );

    let prepared =
        br#"{"result":"prepared","version":1,"applications":["paint"],"draft":"sudo apt update"}"#;
    assert_eq!(
        serde_json::from_slice::<LauncherReply>(prepared).unwrap(),
        LauncherReply::Prepared {
            version: 1,
            applications: vec!["paint".to_owned()],
            draft: Some("sudo apt update".to_owned()),
        }
    );
}

#[test]
fn a_request_hands_the_relay_its_exact_body_and_reads_what_comes_back() {
    let launch = LauncherRequest::Launch {
        service: LAUNCHER_SERVICE,
        version: LAUNCHER_SERVICE_VERSION,
        application: "focus-timer",
    };
    let mut sent = Vec::new();
    let reply = request_through(&launch, |body| {
        sent = body.to_vec();
        Ok(br#"{"result":"launched","version":1,"application":"focus-timer"}"#.to_vec())
    })
    .unwrap();
    assert_eq!(
        sent,
        br#"{"operation":"launch","service":"application_launcher","version":1,"application":"focus-timer"}"#
    );
    assert_eq!(
        reply,
        LauncherReply::Launched {
            version: 1,
            application: "focus-timer".to_owned(),
        }
    );

    let unreachable = request_through(&launch, |_| {
        Err(NoAnswer::Unreachable("nothing is listening".to_owned()))
    })
    .unwrap_err();
    assert_eq!(
        unreachable,
        "SeedTerm could not reach the desktop: nothing is listening"
    );
    let unanswered = request_through(&launch, |_| {
        Err(NoAnswer::StillWorking("four seconds passed".to_owned()))
    })
    .unwrap_err();
    assert_eq!(
        unanswered,
        "The desktop did not answer SeedTerm: four seconds passed"
    );
    let garbled = request_through(&launch, |_| Ok(b"not json".to_vec())).unwrap_err();
    assert!(
        garbled.starts_with("SeedTerm received an invalid desktop answer: "),
        "{garbled}"
    );
}

#[test]
fn repeated_or_invalid_application_lists_are_refused_before_becoming_commands() {
    let mut valid = ["paint".to_owned(), "focus-timer".to_owned()];
    normalize_applications(&mut valid).unwrap();
    assert_eq!(valid, ["focus-timer", "paint"]);

    let mut repeated = ["paint".to_owned(), "paint".to_owned()];
    assert!(normalize_applications(&mut repeated).is_err());

    let mut invalid = ["not/an/app".to_owned()];
    assert!(normalize_applications(&mut invalid).is_err());

    let mut too_many = vec!["paint".to_owned(); MAX_APPLICATIONS + 1];
    assert!(normalize_applications(&mut too_many).is_err());
}

#[test]
fn a_startup_draft_is_one_bounded_unsubmitted_line() {
    assert!(valid_draft("sudo apt update && sudo apt upgrade"));
    assert!(!valid_draft("sudo apt upgrade\n"));
    assert!(!valid_draft("sudo apt update\r"));
    assert!(!valid_draft("echo one\techo two"));
    assert!(!valid_draft(""));
    assert!(!valid_draft(&"x".repeat(MAX_STARTUP_DRAFT_BYTES + 1)));
}
