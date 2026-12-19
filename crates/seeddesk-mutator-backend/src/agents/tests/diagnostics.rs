use super::*;

#[test]
fn response_errors_are_extracted_without_guessing() {
    assert_eq!(
        response_error(&json!({"id": 4, "error": {"message": "bad request"}})),
        Some("bad request".to_owned())
    );
    assert_eq!(response_error(&json!({"id": 4, "result": {}})), None);
}

#[test]
fn model_transport_failures_are_distinguished_from_unrelated_diagnostics() {
    let codex_dns = "ERROR codex_api::endpoint::responses_websocket: failed to connect to websocket: IO error: failed to lookup address information: Try again, url: wss://chatgpt.com/backend-api/codex/responses";
    assert_eq!(
        agent_transport_problem(codex_dns, Backend::Codex),
        Some("DNS lookup failed while contacting Codex".to_owned())
    );
    assert_eq!(
        agent_transport_problem(
            "API Error: Unable to connect to API (ECONNRESET)",
            Backend::Claude,
        ),
        Some("could not connect to the Claude model service".to_owned())
    );
    assert_eq!(
        agent_transport_problem(
            "worker quit: error sending request for https://developers.openai.com/mcp",
            Backend::Codex,
        ),
        None,
        "an optional MCP failure is not proof that the model transport failed"
    );
    assert_eq!(
        agent_transport_problem(
            "rmcp worker failed to lookup address information for developers.openai.com/mcp",
            Backend::Codex,
        ),
        None,
        "even an MCP DNS failure is not a model-transport failure"
    );
}

#[test]
fn stale_transport_observations_cannot_override_newer_turn_evidence() {
    let now = seeddesk_core::clock::behaviour();
    let protocol = now + Duration::from_millis(20);
    assert!(!transport_observation_is_current(
        2,
        true,
        None,
        None,
        1,
        protocol + Duration::from_millis(1),
    ));
    assert!(!transport_observation_is_current(
        2,
        true,
        Some(protocol),
        Some(protocol),
        2,
        now,
    ));
    assert!(transport_observation_is_current(
        2,
        true,
        Some(now),
        Some(now),
        2,
        protocol,
    ));
    assert!(!transport_observation_is_current(
        2, false, None, None, 2, protocol,
    ));
}

#[test]
fn only_turn_protocol_messages_count_as_recovered_activity() {
    assert!(agent_message_is_turn_activity(
        Backend::Codex,
        &json!({"method": "item/started", "params": {}})
    ));
    assert!(!agent_message_is_turn_activity(
        Backend::Codex,
        &json!({"method": "account/updated", "params": {}})
    ));
    assert!(agent_message_is_turn_activity(
        Backend::Claude,
        &json!({"type": "stream_event", "event": {}})
    ));
    assert!(agent_message_is_turn_activity(
        Backend::Claude,
        &json!({"type": "system", "subtype": "compact_boundary"})
    ));
    assert!(!agent_message_is_turn_activity(
        Backend::Claude,
        &json!({"type": "control_response", "response": {}})
    ));
}

fn files_below(directory: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![directory.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let contents = std::fs::read(&path).unwrap();
                found.push((path, contents));
            }
        }
    }
    found
}

#[test]
fn a_quarantine_host_keeps_its_whole_stderr_in_its_private_log() {
    const CHILD: &str = "SEEDDESK_QUARANTINE_HOST_LOG_TEST_ROOT";
    const IDENTITY: &str = "0123456789abcdef0123456789abcdef";
    const OWN_MARKER: &str = "quarantine host marker written by the host";
    const CHILD_MARKER: &str = "quarantine host marker written by its child";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = std::path::PathBuf::from(root);
        let sealed = seal_quarantine_chat_host_stderr(&root.join("chat-store"), IDENTITY)
            .unwrap()
            .expect("a Quarantine chat's host seals its stderr");
        assert!(stderr_is_sealed());
        crate::ChatStore::capture_component_stderr(&root);
        eprintln!("{OWN_MARKER}");
        let status = std::process::Command::new("sh")
            .args(["-c", &format!("echo '{CHILD_MARKER}' >&2")])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(sealed.finish(crate::DIAGNOSTIC_DRAIN.deadline(std::time::Duration::from_secs(30))));
        return;
    }
    let temporary = tempfile::tempdir().unwrap();
    let component_logs = temporary
        .path()
        .join("seeddesk")
        .join(seeddesk_workflow::component_logs::DIRECTORY);
    std::fs::create_dir_all(&component_logs).unwrap();
    let store = temporary.path().join("chat-store");
    std::fs::create_dir(&store).unwrap();
    seeddesk_atomic_file::write(
        store.join(format!("{IDENTITY}{}", crate::QUARANTINE_SUFFIX)),
        b"{}",
    )
    .unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "agents::tests::diagnostics::a_quarantine_host_keeps_its_whole_stderr_in_its_private_log",
            "--nocapture",
        ])
        .env(CHILD, temporary.path())
        .output()
        .unwrap();
    let host_log = crate::quarantine_host_stderr_path(&store, IDENTITY);
    let kept = String::from_utf8_lossy(&std::fs::read(&host_log).unwrap_or_default()).into_owned();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}\nhost log: {kept}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    for marker in [OWN_MARKER, CHILD_MARKER] {
        assert!(kept.contains(marker), "{marker} in the host log: {kept}");
        assert!(
            !stderr.contains(marker),
            "{marker} on the original stderr: {stderr}"
        );
        for (path, contents) in files_below(&component_logs) {
            assert!(
                !String::from_utf8_lossy(&contents).contains(marker),
                "{marker} in the component log {}",
                path.display()
            );
        }
    }
}

#[test]
fn a_chat_host_without_a_quarantine_record_keeps_its_stderr() {
    let temporary = tempfile::tempdir().unwrap();
    assert!(
        seal_quarantine_chat_host_stderr(temporary.path(), "0123456789abcdef0123456789abcdef")
            .unwrap()
            .is_none()
    );
    assert!(!stderr_is_sealed());
    assert!(
        seal_quarantine_chat_host_stderr(temporary.path(), "not-a-chat").is_err(),
        "a host started for no valid chat stops before it starts anything"
    );
    assert!(!stderr_is_sealed());
}
