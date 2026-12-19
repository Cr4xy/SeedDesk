use super::*;

fn row(kind: OpenWithProgramKind, id: &str, takes: bool) -> OpenWithProgram {
    OpenWithProgram {
        kind,
        program: id.to_owned(),
        name: id.to_owned(),
        detail: String::new(),
        claims: true,
        takes_file: takes,
        default: false,
    }
}

#[test]
fn link_defaults_require_an_installed_uri_capable_handler() {
    let rows = [
        row(OpenWithProgramKind::Entry, "browser", true),
        row(OpenWithProgramKind::Entry, "file-only", false),
        row(OpenWithProgramKind::App, "native", true),
        row(OpenWithProgramKind::Desktop, "shell", true),
    ];
    assert_eq!(
        rows.iter()
            .filter(|row| eligible(row, true))
            .map(|row| row.program.as_str())
            .collect::<Vec<_>>(),
        ["browser"]
    );
    assert_eq!(
        default_status(&rows, "native.desktop", true),
        DefaultStatus::Missing
    );
    assert_eq!(
        default_status(&rows, "seeddesk-native.desktop", true),
        DefaultStatus::Unsupported
    );
    assert_eq!(
        default_status(&rows, "file-only.desktop", true),
        DefaultStatus::Unsupported
    );
    assert_eq!(
        default_status(&rows, "gone.desktop", true),
        DefaultStatus::Missing
    );
    assert_eq!(
        default_status(&rows, "browser.desktop", true),
        DefaultStatus::Available
    );
    assert!(
        eligible(&rows[2], false),
        "native path-taking apps may receive files"
    );
}

#[test]
fn uri_contract_comes_from_dbus_or_uri_field_codes() {
    let entry = |id: &str, exec: &str, dbus_name: Option<&str>| program::Application {
        name: id.to_owned(),
        detail: String::new(),
        icon: String::new(),
        categories: Vec::new(),
        search: String::new(),
        command: vec!["/bin/sh".to_owned()],
        desktop_id: id.to_owned(),
        desktop_file: None,
        dbus_name: dbus_name.map(str::to_owned),
        terminal: false,
        directory: None,
        actions: Vec::new(),
        exec: exec.to_owned(),
        mime_types: vec!["x-scheme-handler/https".to_owned()],
        takes_file: true,
        exec_arg: None,
        flatpak: None,
    };
    let entries = [
        entry("file-only", "/bin/sh %f", None),
        entry("uri", "/bin/sh %U", None),
        entry("dbus", "", Some("org.example.Reader")),
    ];
    let ranked = rank_programs(&RankInputs {
        own: &[],
        catalog: &[],
        entries: &entries,
        unlisted: &[],
        mime_type: "x-scheme-handler/https",
        ancestors: &[],
        fallback: None,
        default: None,
        links: true,
    });
    assert_eq!(
        ranked
            .iter()
            .filter(|row| eligible(row, true))
            .map(|row| row.program.as_str())
            .collect::<Vec<_>>(),
        ["dbus", "uri"]
    );
}

#[test]
fn catalog_query_refuses_launches_paths_descriptors_and_bad_versions() {
    let requests = [
        serde_json::json!({"service":SERVICE,"version":1,"operation":"open","program":"viewer"}),
        serde_json::json!({"service":SERVICE,"version":1,"operation":"list_type","mime_type":"text/plain","path":[47]}),
        serde_json::json!({"service":SERVICE,"version":2,"operation":"types"}),
        serde_json::json!({"service":SERVICE,"version":1,"operation":"list_type","mime_type":"text"}),
        serde_json::json!({"service":SERVICE,"version":1,"operation":"list_type","mime_type":"text/plain","default":"../viewer.desktop"}),
    ];
    for value in requests {
        let action = handle_service_request(7, &serde_json::to_vec(&value).unwrap(), false);
        let DesktopAction::AnswerDesktopServiceRequest { request, body } = action else {
            panic!("a catalog query never launches");
        };
        assert_eq!(request, 7);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["result"],
            "unavailable"
        );
    }
    let action = handle_service_request(
        8,
        br#"{"service":"default_applications","version":1,"operation":"types"}"#,
        true,
    );
    assert!(matches!(
        action,
        DesktopAction::AnswerDesktopServiceRequest { .. }
    ));
}

#[test]
fn shared_associations_read_directory_bound_sources_without_app_helpers() {
    let root = tempfile::tempdir().unwrap();
    let sources = associations::chain_for(
        &root.path().join("config"),
        &root.path().join("data"),
        &[],
        &[],
        &["seeddesk".to_owned()],
    );
    let path = sources
        .iter()
        .find(|source| source.scope == associations::Scope::User)
        .unwrap()
        .path
        .clone();
    associations::set_default_in(
        &sources,
        &path,
        &["inode/directory".to_owned()],
        "folders.desktop",
    )
    .unwrap();
    let reading = associations::Snapshot::of(&sources).resolve("inode/directory");
    assert_eq!(reading.effective.as_deref(), Some("folders.desktop"));
    assert!(reading.is_shared_with_other_desktops());
    associations::reset_default_in(&sources, &["inode/directory".to_owned()]).unwrap();
    assert_eq!(
        associations::Snapshot::of(&sources)
            .resolve("inode/directory")
            .user_choice,
        None
    );
}

#[test]
fn a_type_query_distinguishes_loading_from_a_completed_empty_catalog() {
    let catalog = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let publication = catalog.pending(root.path());
    let body = br#"{"service":"default_applications","version":1,"operation":"list_type","mime_type":"x-scheme-handler/https","default":"missing.desktop"}"#;
    let answer = |request| {
        let DesktopAction::AnswerDesktopServiceRequest { body: reply, .. } =
            handle_service_request(request, body, false)
        else {
            panic!("a type query only answers");
        };
        serde_json::from_slice::<serde_json::Value>(&reply).unwrap()
    };
    let pending = answer(11);
    assert_eq!(pending["result"], "unavailable");
    assert!(pending["reason"]
        .as_str()
        .unwrap()
        .contains("still loading"));
    assert!(pending.get("default_status").is_none());
    publication.publish();
    let complete = answer(12);
    assert_eq!(complete["result"], "programs");
    assert_eq!(complete["programs"], serde_json::json!([]));
    assert_eq!(complete["default_status"], "missing");
}

#[test]
fn repository_app_default_status_checks_repository_name() {
    let repo_rows = [row(OpenWithProgramKind::App, "viewer.photos", true)];
    assert_eq!(
        default_status(&repo_rows, "seeddesk-viewer.photos.desktop", false),
        DefaultStatus::Available
    );
    assert_eq!(
        default_status(&repo_rows, "seeddesk-viewer.desktop", false),
        DefaultStatus::Available
    );
    assert_eq!(
        default_status(&repo_rows, "seeddesk-viewer.studio.desktop", false),
        DefaultStatus::Missing
    );

    let builtin_rows = [row(OpenWithProgramKind::App, "viewer", true)];
    assert_eq!(
        default_status(&builtin_rows, "seeddesk-viewer.desktop", false),
        DefaultStatus::Available
    );
    assert_eq!(
        default_status(&builtin_rows, "seeddesk-viewer.photos.desktop", false),
        DefaultStatus::Missing
    );
}
