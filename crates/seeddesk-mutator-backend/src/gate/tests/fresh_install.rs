use super::*;
use crate::gate::broker::operation::BrokeredOperation;

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

#[test]
fn fresh_install_arguments_round_trip_without_shell_or_make_expansion() {
    let words = strings(&[
        "--cache",
        "/large disk/seeddesk-fresh-install",
        "run",
        "--revision",
        "HEAD",
        "--keep",
    ]);
    let arguments = FreshInstallArguments::parse(words.clone()).unwrap();
    let requested = AuthenticatedBuildRequest {
        fresh_install: Some(arguments.clone()),
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::FreshInstall)
    };
    assert_broker_request_round_trips(&requested);
    let (executable, target, argv) =
        crate::gate::broker::operation::broker_sandbox_command(&BrokeredOperation::of(&requested));
    assert_eq!(executable, Path::new("/usr/bin/python3"));
    assert_eq!(target, "fresh-install-test");
    assert_eq!(&argv[2..], words);
    assert!(!argv.iter().any(|word| word == "--admitted"));
    let mut diagnostic = DiagnosticOperation::new(requested.kind, None, None, None).unwrap();
    diagnostic.fresh_install = Some(arguments);
    let restored: DiagnosticOperation =
        serde_json::from_slice(&serde_json::to_vec(&diagnostic).unwrap()).unwrap();
    assert_eq!(restored.request().unwrap(), requested);
    assert_eq!(restored.noun(), "fresh-install diagnostic");
    assert!(requested.kind.is_diagnostic());
}

#[test]
fn file_selected_cohorts_fit_the_completed_park_record_without_widening_its_limit() {
    let words = strings(&[
        "--distro",
        "arch",
        "develop",
        "--resume",
        ".artifacts/fresh-install/20260101-000000-arch-develop-example1",
        "--revision",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "--memory-mib",
        "8192",
        "--cpus",
        "4",
        "--diagnostic-parallelism",
        "1",
        "--diagnostic-stop-on-failure",
        "--keep",
        "--diagnostic-job",
        "@.artifacts/memory-sizing/bounded-native-remaining.jobs",
    ]);
    let mut diagnostic =
        DiagnosticOperation::new(BuildRequestKind::FreshInstall, None, None, None).unwrap();
    diagnostic.fresh_install = Some(FreshInstallArguments::parse(words.clone()).unwrap());
    let mut record = crate::gate::parking::DurableGateWait {
        flake_gate: false,
        id: "b".repeat(32),
        attempt_id: "c".repeat(32),
        revision_oid: "a".repeat(40),
        model: crate::AgentModel::CodexSol,
        phase: Some("running".to_owned()),
        outcome: None,
        implicit: false,
        interrupted_attempt: None,
        diagnostic: Some(diagnostic),
        earlier_outcome: None,
    };
    for outcome in [None, Some("\"".repeat(1200))] {
        record.outcome = outcome;
        record.validate().unwrap();
        assert!(serde_json::to_vec(&record).unwrap().len() as u64 <= crate::MAX_CHAT_SIDECAR_BYTES);
    }
    // The old inline list fitted the request's 4 KiB limit, then exceeded
    // the sidecar when its bounded completion text was added.
    let mut inline = words;
    *inline.last_mut().unwrap() = "x".repeat(3300);
    record.diagnostic.as_mut().unwrap().fresh_install =
        Some(FreshInstallArguments::parse(inline).unwrap());
    assert!(serde_json::to_vec(&record).unwrap().len() as u64 > crate::MAX_CHAT_SIDECAR_BYTES);
}

#[test]
fn fresh_install_requests_cannot_skip_admission_or_mix_operations() {
    for words in [
        &[][..],
        &["--admitted"],
        &["--admitted=1"],
        &["--clean-stopped"],
        &["a\0b"],
    ] {
        assert!(FreshInstallArguments::parse(strings(words)).is_none());
    }
    assert!(FreshInstallArguments::parse(vec!["a".repeat(4096)]).is_none());
    assert!(FreshInstallArguments::parse(vec!["a".to_owned(); 65]).is_none());
    let arguments = FreshInstallArguments::parse(vec!["control".to_owned()]).unwrap();
    let mut record =
        DiagnosticOperation::new(BuildRequestKind::FreshInstall, None, None, None).unwrap();
    assert!(record.validate().is_err(), "arguments are required");
    record.fresh_install = Some(arguments);
    assert!(record.validate().is_ok());
    record.operation = "focused_command".to_owned();
    record.command = Some("true".to_owned());
    assert!(
        record.validate().is_err(),
        "arguments never grant another diagnostic KVM"
    );
    for body in ["[]", "[1]", "[\"--admitted\"]", "[\"base\"]\n[\"run\"]"] {
        let wire = format!(
            "{BUILD_BROKER_PROTOCOL_MAGIC}\n{}\nfresh_install\n{body}\n",
            "f".repeat(32)
        );
        assert!(authenticate_build_broker_request(wire.as_bytes(), &"f".repeat(32)).is_none());
    }
}

#[test]
fn fresh_install_broker_runs_the_worktree_tool_and_retains_only_diagnostic_evidence() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 87).unwrap();
    let tool = workspace.path.join("tools/fresh-install");
    fs::create_dir_all(&tool).unwrap();
    // No guest is booted: the fixture answers only for this process boundary.
    seeddesk_atomic_file::write(
        tool.join("fresh_install.py"),
        r#"import json, os, sys
from pathlib import Path
assert os.environ['SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE'] == '1'
assert 'SEEDDESK_MUTATOR_BUILD_SOCKET' not in os.environ
assert 'SEEDDESK_PROOF_STORE' not in os.environ
directory = Path('.artifacts/fresh-install/fixture')
directory.mkdir(parents=True)
path = directory / 'argv.json'
staged = path.with_name(path.name + '.new')
staged.write_text(json.dumps(sys.argv[1:]))
staged.replace(path)
print('fresh-install-fixture-completed', flush=True)
sys.exit(9)
"#,
    )
    .unwrap();
    seeddesk_atomic_file::write(
        tool.join("cleanup.py"),
        r#"from pathlib import Path
Path('.artifacts/fresh-install/fixture/cleaned').touch()
"#,
    )
    .unwrap();
    let cache = workspace
        .path
        .join("private-cache")
        .to_string_lossy()
        .into_owned();
    let words = vec![
        "--cache".to_owned(),
        cache,
        "control".to_owned(),
        "--keep".to_owned(),
    ];
    let requested = AuthenticatedBuildRequest {
        fresh_install: Some(FreshInstallArguments::parse(words.clone()).unwrap()),
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::FreshInstall)
    };
    let broker = ChatBuildBroker::start(&workspace, 87).unwrap();
    let (status, stdout, stderr) = run_broker_request(&broker, requested);
    assert_eq!(
        std::process::ExitStatus::from_raw(status).code(),
        Some(9),
        "stdout={stdout:?}; stderr={stderr:?}"
    );
    wait_broker_idle(&broker, "fresh-install did not retire");
    let end = broker.build_state().last_finished.unwrap();
    assert_eq!(end.exit_code, Some(9));
    assert_eq!(
        end.diagnostic.unwrap().kind(),
        Some(BuildRequestKind::FreshInstall)
    );
    let actual: Vec<String> = serde_json::from_slice(
        &fs::read(
            workspace
                .path
                .join(".artifacts/fresh-install/fixture/argv.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(actual, words);
    assert!(workspace
        .path
        .join(".artifacts/fresh-install/fixture/cleaned")
        .is_file());
    assert!(crate::retained_diagnostic_log(&workspace.path, &end.attempt_id).is_some());
    assert_no_broker_acceptance(&broker, &workspace);
}

#[test]
fn a_focused_line_goes_to_the_server_router_only_where_it_can_be_placed() {
    let line = "printf '%s|%s\\n' here 'a  b'; exit 7";
    let requested = AuthenticatedBuildRequest::focused(FocusedCommand::parse(line).unwrap());
    let (executable, target, argv) =
        crate::gate::broker::operation::broker_sandbox_command(&BrokeredOperation::of(&requested));
    assert_eq!((executable, target), (Path::new("/bin/sh"), "focused"));
    assert_eq!(
        argv.last().map(String::as_str),
        Some(line),
        "the line travels as written"
    );
    let worktree = tempfile::tempdir().unwrap();
    let run = |environment: &[(&str, &str)]| {
        let output = std::process::Command::new(executable)
            .args(&argv)
            .current_dir(worktree.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .envs(environment.iter().copied())
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    };
    // No router in this worktree: the line runs here, whatever the socket.
    let here = (Some(7), "here|a  b\n".to_owned());
    assert_eq!(run(&[("SDSCHEDULER_SOCKET", "/socket")]), here);
    fs::create_dir(worktree.path().join("scripts")).unwrap();
    seeddesk_atomic_file::write(
        worktree.path().join("scripts/focused.sh"),
        b"#!/bin/sh\nprintf 'routed %s\\n' \"$1\"\nexit 5\n",
    )
    .unwrap();
    let (status, stdout) = run(&[("SDSCHEDULER_SOCKET", "/socket")]);
    assert_eq!(status, Some(5));
    assert_eq!(
        stdout,
        format!("routed {line}\n"),
        "the router receives the exact line"
    );
    // Without the socket, or for a line already placed, it runs here.
    assert_eq!(run(&[]), here);
    assert_eq!(
        run(&[
            ("SDSCHEDULER_SOCKET", "/socket"),
            ("SEEDDESK_SDSCHEDULER_PLACED", "1")
        ]),
        here
    );
    // Generated app-only maintenance lines stay local without invoking the
    // scheduler router.
    seeddesk_atomic_file::write(
        worktree.path().join("scripts/focused.sh"),
        "#!/bin/sh\necho unexpected-router\nexit 99\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        worktree.path().join("Makefile"),
        "fmt lockfiles gate-info flake-gate-info tree-check third-party-notices:\n\t@echo local-$@-$(CHECK)\n\t@exit 9\n",
    ).unwrap();
    for line in [
        "make fmt",
        "make lockfiles",
        "make lockfiles CHECK=1",
        "make gate-info",
        "make gate-info GATE_INFO_FORMAT=json",
        "make flake-gate-info",
        "make tree-check",
        "make third-party-notices",
    ] {
        let requested = AuthenticatedBuildRequest::focused(FocusedCommand::parse(line).unwrap());
        let (executable, _, argv) = crate::gate::broker::operation::broker_sandbox_command(
            &BrokeredOperation::of(&requested),
        );
        let output = std::process::Command::new(executable)
            .args(argv)
            .current_dir(worktree.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("SDSCHEDULER_SOCKET", "/socket")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{line}: {output:?}");
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(said.starts_with("local-"), "{line}: {said}");
        assert_eq!(said.trim().ends_with("-1"), line.ends_with("CHECK=1"));
    }
}
