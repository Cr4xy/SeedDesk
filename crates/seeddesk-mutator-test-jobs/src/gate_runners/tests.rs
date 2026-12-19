use super::*;

fn locations(directory: &Path) -> Locations {
    Locations {
        list: directory.join("config/seeddesk/gate-runner-servers.json"),
        socket: seeddesk_workflow::sdscheduler_ipc::repo_socket_path(directory),
    }
}

/// The SHA-256 of each value's canonical JSON, as Python's
/// `json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)` serializes it.
#[test]
fn records_are_filed_under_the_digest_python_files_them_under() {
    assert_eq!(
        digest("builder"),
        "f25a8d342d3631c2e79a6d39b277752b2f6c44fe6413a08e4d85789102e1fb4a"
    );
    assert_eq!(
        digest("attempt-fixture"),
        "ce09adf2ef1d013ca3193604785b609ca779804decc68411ab430c99b8f4f739"
    );
    assert_eq!(
        venue("builder"),
        "server:f25a8d342d3631c2e79a6d39b277752b2f6c44fe6413a08e4d85789102e1fb4a"
    );
    // `json.dumps(..., ensure_ascii=True)` escapes what is not printable
    // ASCII, in lower-case hexadecimal, a character beyond the first plane
    // as its two halves: "é\u{7f}\u{1f600}\"\\\n" encodes as below.
    let canonical = "\"\\u00e9\\u007f\\ud83d\\ude00\\\"\\\\\\n\"";
    assert_eq!(
        digest("é\u{7f}\u{1f600}\"\\\n"),
        seeddesk_core::digest::hex(Sha256::digest(canonical.as_bytes()))
    );
}

#[test]
fn an_alias_is_one_ssh_host_alias_and_nothing_more() {
    let max_len = "x".repeat(MAX_ALIAS_BYTES);
    let too_long = "x".repeat(MAX_ALIAS_BYTES + 1);
    for alias in [
        "builder",
        "rack-node-2",
        "runner@lab.example",
        "a",
        "B_2.x",
        "local2",
        "Local",
        &max_len,
    ] {
        assert!(valid_alias(alias), "{alias}");
    }
    for alias in [
        "",
        "local",
        "a..b",
        "builder..",
        "1..",
        "-oProxyCommand=x",
        "two words",
        "builder;rm",
        "bad/host",
        ".hidden",
        "_leading",
        "ünicode",
        &too_long,
    ] {
        assert!(!valid_alias(alias), "{alias}");
    }
}

/// The Settings page's edits keep everything else the list holds, a field a
/// newer Mutator added included, and leave a list this window cannot read
/// as it is.
#[test]
fn the_list_is_edited_in_place_and_an_unreadable_one_is_left_alone() {
    let temporary = tempfile::tempdir().unwrap();
    let locations = locations(temporary.path());
    assert_eq!(
        read_list(&locations).unwrap(),
        ServerList {
            servers: Vec::new(),
        },
        "nobody wrote one yet"
    );
    std::fs::create_dir_all(locations.list.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(
        &locations.list,
        r#"{"schema": 1, "note": "by hand", "servers": [{"alias": "builder", "directory": "/srv/runner", "colour": "blue"}]}"#,
    )
    .unwrap();
    let listed = read_list(&locations).unwrap().servers;
    assert_eq!(
        (
            listed[0].enabled,
            listed[0].cpu_target_percent,
            listed[0].directory.as_deref()
        ),
        (true, DEFAULT_CPU_TARGET_PERCENT, Some("/srv/runner")),
        "a server written by hand takes jobs with all of its CPUs"
    );

    add_server(&locations, " spare ").unwrap();
    set_enabled(&locations, "builder", false).unwrap();
    set_cpu_target(&locations, "spare", 3).unwrap();
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&locations.list).unwrap()).unwrap();
    assert_eq!(
        written,
        serde_json::json!({
            "schema": 1,
            "note": "by hand",
            "servers": [
                {"alias": "builder", "directory": "/srv/runner", "enabled": false,
                 "cpu_target_percent": 100, "colour": "blue"},
                {"alias": "spare", "directory": null, "enabled": true,
                 "cpu_target_percent": MIN_CPU_TARGET_PERCENT},
            ],
        })
    );
    assert!(
        format!("{:#}", add_server(&locations, "spare").unwrap_err())
            .contains("spare is already listed")
    );
    for bad in ["two words", "local", "a..b"] {
        assert!(
            format!("{:#}", add_server(&locations, bad).unwrap_err())
                .contains("Enter one SSH host alias"),
            "{bad}"
        );
    }
    assert_eq!(
        remove_server(&locations, "builder")
            .unwrap()
            .servers
            .iter()
            .map(|server| server.alias.as_str())
            .collect::<Vec<_>>(),
        ["spare"]
    );
    assert!(format!(
        "{:#}",
        set_enabled(&locations, "builder", true).unwrap_err()
    )
    .contains("builder is no longer listed"));

    for unreadable in [
        r#"{"schema": 2, "servers": []}"#,
        r#"{"schema": 1, "servers": [{"alias": "-oProxyCommand=x"}]}"#,
        r#"{"schema": 1, "servers": [{"alias": "local"}]}"#,
        r#"{"schema": 1, "servers": [{"alias": "a..b"}]}"#,
        r#"{"schema": 1, "servers": [{"alias": "a"}, {"alias": "a"}]}"#,
        r#"{"schema": 1, "servers": [{"alias": "a", "cpu_target_percent": 5}]}"#,
        "not json",
    ] {
        seeddesk_atomic_file::write(&locations.list, unreadable).unwrap();
        assert!(read_list(&locations).is_err(), "{unreadable}");
        assert!(add_server(&locations, "other").is_err(), "{unreadable}");
        assert_eq!(
            std::fs::read_to_string(&locations.list).unwrap(),
            unreadable,
            "an unreadable list is never written over"
        );
    }
}

#[test]
fn a_cpu_target_moves_in_whole_steps_inside_its_range() {
    assert_eq!(stepped_cpu_target(100, 1), 100);
    assert_eq!(stepped_cpu_target(100, -1), 95);
    assert_eq!(stepped_cpu_target(85, -1), 80);
    assert_eq!(stepped_cpu_target(83, 1), 85);
    assert_eq!(stepped_cpu_target(83, -1), 80);
    assert_eq!(stepped_cpu_target(80, 1), 85);
    assert_eq!(stepped_cpu_target(15, -1), 10);
    assert_eq!(stepped_cpu_target(10, -1), 10);
    assert_eq!(stepped_cpu_target(12, -1), 10);
}

/// The list may be kept elsewhere and linked to: this window reads it
/// through the link and never edits it, since publishing it whole would
/// put a file where the link stands.
#[test]
fn a_linked_list_is_read_through_its_link_and_left_for_the_person_to_edit() {
    let temporary = tempfile::tempdir().unwrap();
    let locations = locations(temporary.path());
    std::fs::create_dir_all(locations.list.parent().unwrap()).unwrap();
    let kept = temporary.path().join("kept-elsewhere.json");
    let text = r#"{"schema": 1, "servers": [{"alias": "linked", "directory": null}]}"#;
    seeddesk_atomic_file::write(&kept, text).unwrap();
    std::os::unix::fs::symlink(&kept, &locations.list).unwrap();
    assert_eq!(
        read_list(&locations).unwrap().servers,
        vec![ListedServer::new("linked")]
    );
    let refused = format!("{:#}", add_server(&locations, "other").unwrap_err());
    assert!(refused.contains("is a link to another file"), "{refused}");
    assert!(std::fs::symlink_metadata(&locations.list)
        .unwrap()
        .is_symlink());
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), text);
}

#[test]
fn read_servers_overlays_live_sdscheduler_runner_state() {
    let directory = tempfile::tempdir().unwrap();
    let locations = locations(directory.path());
    add_server(&locations, "builder").unwrap();
    let server = crate::test_jobs::serve_test_sdscheduler_status(
        directory.path(),
        serde_json::json!({
            "done": true,
            "protocol_version": 1,
            "slots": 4,
            "draining": false,
            "active": [],
            "waiting": [],
            "queues": {},
            "runs": [],
            "machines": [{
                "runner": "builder",
                "running": 1,
                "state": "online",
                "vm_jobs": true,
                "free": {"cpu": 14.0, "cpuCount": 16, "ram": 16_000_000_000_u64, "swap": 0, "disks": {"/": 200_000_000_000_u64}}
            }]
        }),
    );

    let reading = read_servers(&locations);
    assert!(reading.list_error.is_none());
    assert_eq!(reading.rows.len(), 1);
    let readiness = reading.rows[0].readiness.as_ref().expect("live readiness");
    assert_eq!(readiness.state, ServerState::Ready);
    assert!(readiness.vm_jobs);
    assert_eq!(readiness.cpus, Some(16));
    assert_eq!(readiness.memory_bytes, Some(16_000_000_000));
    assert_eq!(readiness.free_disk_bytes, Some(200_000_000_000));
    assert!(matches!(reading.rows[0].details, DetailsAnswer::Known(_)));
    drop(server);

    add_server(&locations, "login-box").unwrap();
    let _login_server = crate::test_jobs::serve_test_sdscheduler_status(
        directory.path(),
        serde_json::json!({
            "done": true,
            "protocol_version": 1,
            "slots": 4,
            "draining": false,
            "active": [],
            "waiting": [],
            "queues": {},
            "runs": [],
            "machines": [{
                "runner": "login-box",
                "running": 0,
                "state": "offline",
                "login_url": "https://login.tailscale.com/a/test"
            }]
        }),
    );
    let login_reading = read_servers(&locations);
    let login_row = login_reading
        .rows
        .iter()
        .find(|row| row.listed.alias == "login-box")
        .unwrap();
    assert_eq!(
        login_row.readiness.as_ref().map(|r| r.state),
        Some(ServerState::NeedsSshLogin)
    );
    let DetailsAnswer::Known(details) = &login_row.details else {
        panic!("expected known details");
    };
    assert_eq!(details.root_command, "ssh login-box true");
    assert_eq!(
        details.problems,
        ["SSH login required: https://login.tailscale.com/a/test"]
    );
}
