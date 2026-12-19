use super::*;
use crate::{GateLogHeader, GateLogResult, GateLogStream, GateOutputLog};
use std::{os::unix::fs::symlink, time::Duration};

const CHAT: &str = "11111111111111111111111111111111";
const ATTEMPT: &str = "22222222222222222222222222222222";
const COMMIT: &str = "3333333333333333333333333333333333333333";

fn diagnostic(
    worktree: &Path,
    chat: &str,
    attempt: &str,
    commit: &str,
) -> std::sync::Arc<GateOutputLog> {
    GateOutputLog::create_diagnostic(
        worktree,
        &GateLogHeader {
            chat,
            attempt,
            commit,
            expected_repositories: &[],
            preview: None,
            flake_gate: false,
            worktree,
            started_unix_ms: 123,
        },
        &crate::gate::protocol::DiagnosticOperation {
            inputs: None,
            operation: "focused_command".into(),
            command: Some("diagnostic fixture".into()),
            vm_case: None,
            vm_selection: None,
            fresh_install: None,
        },
    )
    .unwrap()
}

fn declaration(measurements: &[&str]) -> Vec<DiagnosticDeclaration> {
    vec![DiagnosticDeclaration {
        attempt: ATTEMPT.into(),
        measurements: measurements.iter().map(|s| s.to_string()).collect(),
    }]
}

fn setup_dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let worktree = temporary.path().join("worktree");
    let shared = temporary.path().join("shared");
    fs::create_dir_all(&worktree).unwrap();
    fs::create_dir_all(&shared).unwrap();
    (temporary, worktree, shared)
}

fn manifest_at(shared: &Path, path: &Path) -> (PathBuf, Value) {
    let manifest_path = shared
        .join(GATE_LOG_DIRECTORY_NAME)
        .join(path.file_name().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    (manifest_path, manifest)
}

fn real_path(shared: &Path, record: &Value) -> PathBuf {
    shared.join(GATE_LOG_DIRECTORY_NAME).join(
        Path::new(record["path"].as_str().unwrap())
            .file_name()
            .unwrap(),
    )
}

#[test]
fn evidence_logs_and_measurements_outlive_the_worktree_and_survive_view_refresh() {
    let (_temporary, worktree, shared) = setup_dirs();
    let log = diagnostic(&worktree, CHAT, ATTEMPT, COMMIT);
    log.append(
        GateLogStream::Stdout,
        b"test final_assertion ... ok\ntest result: ok. 6 passed\n",
    );
    log.note_exit(0);
    log.finish(GateLogResult::Passed, Duration::from_secs(1));
    let original = fs::read(log.agent_path()).unwrap();
    let measurement = b"{\"samples\":[1,2,3],\"comparable\":false}";
    seeddesk_atomic_file::write(worktree.join(".artifacts/measurement.json"), measurement).unwrap();
    seeddesk_atomic_file::write(worktree.join(".artifacts/undeclared.json"), b"{}").unwrap();
    let declarations = declaration(&[".artifacts/measurement.json"]);
    let path = retain_child_diagnostics(&shared, &worktree, CHAT, &declarations)
        .unwrap()
        .unwrap();
    // A retried report reuses identical custody rather than overwriting it.
    assert_eq!(
        retain_child_diagnostics(&shared, &worktree, CHAT, &declarations).unwrap(),
        Some(path.clone())
    );
    assert!(
        crate::latest_gate_log(&shared, CHAT).is_none(),
        "diagnostic custody is never a gate verdict"
    );
    fs::remove_dir_all(&worktree).unwrap();
    let (manifest_path, manifest) = manifest_at(&shared, &path);
    let item = &manifest["diagnostics"][0];
    assert_eq!(item["header"]["attempt"], ATTEMPT);
    assert_eq!(item["header"]["commit"], COMMIT);
    assert_eq!(item["header"]["command"], "diagnostic fixture");
    assert_eq!(item["footer"]["result"], "passed");
    assert_eq!(manifest["acceptance"], false);
    for (record, expected) in [
        (&item["output"], original.as_slice()),
        (&item["measurements"][0], measurement.as_slice()),
    ] {
        let bytes = fs::read(real_path(&shared, record)).unwrap();
        assert_eq!(bytes, expected);
        assert_eq!(record["bytes"], expected.len());
        assert_eq!(
            record["sha256"],
            seeddesk_core::digest::hex(Sha256::digest(expected))
        );
    }
    let paths = crate::retained_gate_log_paths(&shared);
    assert_eq!(
        paths.len(),
        3,
        "only the declared log, JSON and manifest are retained"
    );
    let view = crate::test_sync_agent_chat_view(&shared, &paths).unwrap();
    assert_eq!(
        fs::read(view.join(path.file_name().unwrap())).unwrap(),
        fs::read(manifest_path).unwrap()
    );
    assert!(!worktree.exists());
}

#[test]
fn evidence_custody_refuses_unfinished_foreign_oversized_and_unsafe_artifacts() {
    let (temporary, worktree, shared) = setup_dirs();
    let log = diagnostic(&worktree, CHAT, ATTEMPT, COMMIT);
    let declarations = declaration(&[]);
    assert!(
        retain_child_diagnostics(&shared, &worktree, CHAT, &declarations)
            .unwrap_err()
            .to_string()
            .contains("unfinished")
    );
    log.note_exit(101 << 8);
    log.finish(GateLogResult::Failed, Duration::ZERO);
    assert!(retain_child_diagnostics(&shared, &worktree, ATTEMPT, &declarations).is_err());
    let oversized = worktree.join(".artifacts/oversized.json");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&oversized)
        .unwrap()
        .set_len(MAX_HANDOFF_MEASUREMENT_BYTES + 1)
        .unwrap();
    assert!(retain_child_diagnostics(
        &shared,
        &worktree,
        CHAT,
        &declaration(&[".artifacts/oversized.json"])
    )
    .is_err());
    for relative in [
        "../outside.json",
        ".artifacts/../outside.json",
        "/etc/private.json",
        ".artifacts/log.txt",
    ] {
        assert!(
            validate_diagnostic_declarations(&declaration(&[relative])).is_err(),
            "{relative}"
        );
    }
    seeddesk_atomic_file::write(temporary.path().join("outside.json"), b"{}").unwrap();
    symlink(
        temporary.path().join("outside.json"),
        worktree.join(".artifacts/link.json"),
    )
    .unwrap();
    symlink(temporary.path(), worktree.join(".artifacts/ancestor")).unwrap();
    seeddesk_atomic_file::write(worktree.join(".artifacts/malformed.json"), b"not json").unwrap();
    for relative in [
        ".artifacts/link.json",
        ".artifacts/ancestor/outside.json",
        ".artifacts/malformed.json",
        ".artifacts/missing.json",
    ] {
        assert!(
            retain_child_diagnostics(&shared, &worktree, CHAT, &declaration(&[relative])).is_err(),
            "{relative}"
        );
    }
    // Failed diagnostics are valid evidence too; preserve the actual verdict.
    let path = retain_child_diagnostics(&shared, &worktree, CHAT, &declarations)
        .unwrap()
        .unwrap();
    let (_, manifest) = manifest_at(&shared, &path);
    assert_eq!(manifest["diagnostics"][0]["footer"]["result"], "failed");
}
