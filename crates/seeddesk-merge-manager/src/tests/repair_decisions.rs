use super::*;

struct RepairChatFixture {
    fixture: TestManagerFixture,
    operation_id: String,
    chat_id: String,
    worktree: PathBuf,
}

impl RepairChatFixture {
    fn repo(&self) -> &Path {
        self.fixture.repo()
    }

    fn base_oid(&self) -> &str {
        &self.fixture.base_oid
    }

    #[track_caller]
    fn state(&self) -> std::sync::MutexGuard<'_, RuntimeState> {
        self.fixture.state()
    }

    #[track_caller]
    fn scratch_head(&self) -> String {
        self.fixture.scratch_head()
    }

    #[track_caller]
    fn commit(&self, path: &str, contents: &str, message: &str) -> String {
        commit_path(&self.worktree, path, contents, message)
    }

    #[track_caller]
    fn accept_handback(&self, oid: &str) -> Result<ActionResult> {
        accept_repair_chat(&self.fixture.shared, &self.operation_id, &self.chat_id, oid)
    }

    #[track_caller]
    fn commit_and_accept(&self, path: &str, contents: &str, message: &str) -> String {
        let oid = self.commit(path, contents, message);
        self.accept_handback(&oid).unwrap();
        oid
    }

    #[track_caller]
    fn accept_unexpected(&self, digest: &str) -> Result<ActionResult> {
        accept_unexpected_repair(&self.fixture.shared, &self.operation_id, digest)
    }
}

struct UnexpectedDecisionSnapshot {
    diff_sha256: String,
    patch_path: PathBuf,
    broker_paths: Vec<String>,
    acceptance_paths: Vec<String>,
    repaired_oid: String,
}

#[track_caller]
fn expect_unexpected_repair_decision(
    persistent: &PersistentState,
    context: &str,
) -> UnexpectedDecisionSnapshot {
    let ManagerPhase::AwaitingUnexpectedRepairDecision {
        diff_sha256,
        patch_path,
        broker_paths,
        acceptance_paths,
        repaired_oid,
        ..
    } = &persistent.phase
    else {
        panic!("{context}: found {:?}", persistent.phase);
    };
    UnexpectedDecisionSnapshot {
        diff_sha256: diff_sha256.clone(),
        patch_path: patch_path.clone(),
        broker_paths: broker_paths.clone(),
        acceptance_paths: acceptance_paths.clone(),
        repaired_oid: repaired_oid.clone(),
    }
}

#[track_caller]
fn assert_repair_adopted(shared: &Shared, expected_oid: &str, expected_stable_auth: Option<&str>) {
    let state = shared.lock_state().unwrap();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(state.persistent.repairs[0].status, RepairStatus::Approved);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(expected_oid)
    );
    assert_eq!(
        state.persistent.stable_repair_authorization.as_deref(),
        expected_stable_auth
    );
}

#[track_caller]
fn editable_validation_repair_for_model(model: RepairModel) -> (TestManagerFixture, String) {
    let (repository, base_oid) = initialize_repository();
    editable_validation_repair_at(model, repository, base_oid)
}

#[track_caller]
fn unlaunched_validation_repair_for_model(model: RepairModel) -> (TestManagerFixture, String) {
    let (fixture, operation_id) = editable_validation_repair_for_model(model);
    fixture.state().persistent.repairs[0].instruction_id = None;
    (fixture, operation_id)
}

#[track_caller]
fn editable_validation_repair_at(
    model: RepairModel,
    repository: TempDir,
    base_oid: String,
) -> (TestManagerFixture, String) {
    let operation_id = "model-sensitive-validation".to_owned();
    let fixture = TestManagerFixture::from_repository(repository, base_oid.clone())
        .git_state("model-sensitive-repair-state")
        .validation_dir()
        .with_scratch()
        .phase(test_repair_chat_phase(
            operation_id.clone(),
            GitOperationKind::ValidationFailure,
            None,
        ))
        .repair(RepairRecord {
            instruction_id: Some("550e8400-e29b-41d4-a716-446655440000".to_owned()),
            ..test_repair_record(&operation_id, &base_oid, model)
        })
        .build_with(|paths, persistent| {
            let validation_log = paths.validation_directory.join("failed-validation.log");
            seeddesk_atomic_file::write(&validation_log, "authoritative gate failed\n").unwrap();
            persistent.integration.validation =
                Some(test_failed_validation(&base_oid, 1, validation_log));
        });
    (fixture, operation_id)
}

#[track_caller]
fn chat_validation_repair(model: RepairModel) -> RepairChatFixture {
    let (repository, base_oid) = initialize_repository();
    chat_validation_repair_at(model, repository, base_oid)
}

#[track_caller]
fn chat_validation_repair_at(
    model: RepairModel,
    repository: TempDir,
    base_oid: String,
) -> RepairChatFixture {
    let (fixture, operation_id) = editable_validation_repair_at(model, repository, base_oid);
    let worktree = fixture.repo().join("repair-chat");
    add_worktree(fixture.repo(), &worktree, &fixture.base_oid);
    let chat_id = "mutator/0123456789abcdef0123456789abcdef/chat-1".to_owned();
    register_repair_chat(
        &fixture.shared,
        &operation_id,
        &chat_id,
        &worktree,
        &fixture.base_oid,
    )
    .unwrap();
    let worktree = canonical_existing(&worktree).unwrap();
    RepairChatFixture {
        fixture,
        operation_id,
        chat_id,
        worktree,
    }
}

#[track_caller]
fn reconcile_repair_chat_with_weekly_usage(
    shared: &Shared,
    codex_used_percent: u32,
    claude_used_percent: u32,
) -> Result<bool> {
    reconcile_repair_chat_with(shared, |shared, operation| {
        prepare_repair_model_with_capacity(
            shared,
            operation,
            RepairCapacity {
                snapshot: seeddesk_workflow::provider_usage::UsageSnapshot {
                    codex: weekly_usage(codex_used_percent, 0),
                    claude: weekly_usage(claude_used_percent, 0),
                    ..Default::default()
                },
                ..RepairCapacity::default()
            },
        )
    })
}

/// A repair whose model's provider is disabled, or whose model the picker no
/// longer offers, moves up the picker at launch to a model that can run,
/// without stopping and without counting a failed attempt.
#[test]
fn a_disabled_provider_or_retired_model_moves_the_repair_on_at_launch() {
    for (model, providers, reason) in [
        (
            RepairModel::ClaudeOpus55,
            &["codex"][..],
            "Claude is disabled in Mutator Settings",
        ),
        (
            RepairModel::ClaudeOpus,
            &["codex", "claude", "gemini"][..],
            "is no longer offered",
        ),
        (
            RepairModel::CursorSol,
            &["codex", "claude", "gemini"][..],
            "is no longer offered",
        ),
    ] {
        let (fixture, operation_id) = unlaunched_validation_repair_for_model(model);
        enable_repair_providers(&fixture.shared, providers);

        assert!(reconcile_repair_chat(&fixture.shared).unwrap());
        let state = fixture.state();
        let repair = &state.persistent.repairs[0];
        assert_eq!(repair.model, RepairModel::CodexAstra63, "{}", model.label());
        assert_eq!(repair.backend, RecordedRepairBackend::Codex);
        assert_eq!(repair.attempt, 2, "only the published model is counted");
        assert!(repair.instruction_id.is_some());
        assert!(repair.exhausted_terminal_models.is_empty());
        assert!(repair.unknown_usage_terminal_failures.is_empty());
        assert!(state.events.iter().any(|event| matches!(
            &event.kind,
            ManagerEventKind::RepairModelEscalated { operation_id: escalated, from, to, reason: why }
                if escalated == &operation_id
                    && *from == model
                    && *to == RepairModel::CodexAstra63
                    && why.contains(reason)
        )));
        assert!(!has_blocked_event(&state));
    }
}

#[test]
fn private_artifact_publication_recovers_an_interrupted_direct_write() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("evidence.patch");
    seeddesk_atomic_file::write(&path, b"partial").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let complete = b"complete, durable evidence";
    publish_private_artifact(&path, complete, "test evidence").unwrap();
    assert_eq!(fs::read(&path).unwrap(), complete);

    // Repeating the same publication models a crash after the final link
    // became visible but before the durable decision phase was written.
    publish_private_artifact(&path, complete, "test evidence").unwrap();
    assert_eq!(fs::read(&path).unwrap(), complete);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn trusted_astra_acceptance_harness_repair_continues_without_a_decision() {
    let repair = chat_validation_repair(RepairModel::CodexAstra63);
    let repaired_oid = repair.commit_and_accept(
        "tests/vm/vm_test.py",
        "def test_trusted_repair():\n    assert True\n",
        "repair the VM harness",
    );

    assert_repair_adopted(&repair.fixture.shared, &repaired_oid, None);
    assert!(has_diagnostic_matching(
        &repair.state(),
        &["trusted Codex Astra", "without a human decision"]
    ));
}

#[test]
fn even_a_trusted_repair_stops_for_a_person_when_it_touches_the_license_policy() {
    let repair = chat_validation_repair(RepairModel::CodexAstra63);
    repair.commit_and_accept(
        THIRD_PARTY_LICENSE_POLICY,
        "{\"schema\": 1, \"allowed_licenses\": [\"GPL-3.0-only\"]}\n",
        "widen the license policy",
    );
    let state = repair.state();
    let decision = expect_unexpected_repair_decision(
        &state.persistent,
        "a license-policy repair did not stop for a person",
    );
    assert!(decision.broker_paths.is_empty());
    assert_eq!(decision.acceptance_paths, &[THIRD_PARTY_LICENSE_POLICY]);
    assert!(!has_diagnostic_matching(
        &state,
        &["without a human decision"]
    ));
}

#[test]
fn even_a_trusted_repair_stops_for_a_person_when_it_touches_an_apps_license_exceptions() {
    let repair = chat_validation_repair(RepairModel::CodexAstra63);
    let exceptions = format!("apps/example/{APP_LICENSE_EXCEPTIONS}");
    repair.commit_and_accept(
        &exceptions,
        "{\"schema\": 1, \"file_exceptions\": []}\n",
        "except an app's file",
    );
    let decision = expect_unexpected_repair_decision(
        &repair.state().persistent,
        "an app license-exceptions repair did not stop for a person",
    );
    assert_eq!(decision.acceptance_paths, &[exceptions]);
    assert!(!needs_a_person_whatever_the_model(
        "apps/example/data/third-party-license-exceptions.json"
    ));
    assert!(!needs_a_person_whatever_the_model(APP_LICENSE_EXCEPTIONS));
}

/// Under `app-repositories/<name>/`, apps keep license exceptions in the app and repo opt-outs at
/// the repo top. Any repair touching either stops for a person regardless of model, matching
/// SeedDesk's own policy.
#[test]
fn an_asset_repositorys_license_exceptions_and_settings_need_a_person_whatever_the_model() {
    for path in [
        format!("app-repositories/our-apps/sketchpad/{APP_LICENSE_EXCEPTIONS}"),
        format!("app-repositories/our-apps/{ASSET_REPOSITORY_SETTINGS}"),
    ] {
        assert!(needs_a_person_whatever_the_model(&path), "{path}");
        assert!(judges_its_own_acceptance(&path), "{path}");
    }
    for path in [
        "app-repositories/our-apps/sketchpad/seeddesk-app.toml".to_owned(),
        format!("app-repositories/our-apps/sketchpad/{ASSET_REPOSITORY_SETTINGS}"),
        format!("apps/sketchpad/{ASSET_REPOSITORY_SETTINGS}"),
        ASSET_REPOSITORY_SETTINGS.to_owned(),
    ] {
        assert!(!needs_a_person_whatever_the_model(&path), "{path}");
    }
}

/// Every Flagship model is trusted with the broker, including one no
/// earlier catalog trusted.
#[test]
fn a_flagship_broker_repair_is_authorized_and_adopted_automatically() {
    assert!(RepairModel::ClaudeFable52.is_flagship());
    let repair = chat_validation_repair(RepairModel::ClaudeFable52);
    let repaired_oid = repair.commit(
        &["src", "compositor.rs"].join("/"),
        "pub fn trusted_broker_repair() {}\n",
        "repair the broker",
    );
    assert_ne!(repaired_oid, repair.base_oid());

    repair.accept_handback(&repaired_oid).unwrap();
    assert_repair_adopted(
        &repair.fixture.shared,
        &repaired_oid,
        Some(&repair.operation_id),
    );
}

/// A model outside the picker's top row is not trusted with the broker,
/// including retired models.
#[test]
fn untrusted_broker_validation_repair_stops_and_accepts_only_its_exact_diff() {
    for model in [
        RepairModel::CodexLuna,
        RepairModel::ClaudeSonnet,
        RepairModel::CursorOpus,
    ] {
        let repair = chat_validation_repair(model);
        let repaired_oid = repair.commit_and_accept(
            "src/compositor.rs",
            "pub fn broker_repair() {}\n",
            "repair the broker",
        );
        let decision = {
            let state = repair.state();
            assert_eq!(
                state.persistent.repairs[0].status,
                RepairStatus::AwaitingDecision
            );
            expect_unexpected_repair_decision(
                &state.persistent,
                "unexpected broker repair did not enter its durable decision phase",
            )
        };
        assert_eq!(decision.broker_paths, &["src/compositor.rs"]);
        assert!(decision.acceptance_paths.is_empty());
        assert_eq!(decision.repaired_oid, repaired_oid);
        assert!(decision.patch_path.is_file());
        assert_eq!(
            repair.scratch_head(),
            repair.base_oid(),
            "an undecided result never reaches the scratch checkout"
        );

        let mut restarted = repair.state().persistent.clone();
        recover_interrupted_phase(&mut restarted);
        assert!(matches!(
            restarted.phase,
            ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
        ));

        assert!(repair.accept_unexpected(&"f".repeat(64)).is_err());
        assert_eq!(
            repair.state().persistent.repairs[0].status,
            RepairStatus::AwaitingDecision
        );

        repair.accept_unexpected(&decision.diff_sha256).unwrap();
        assert_repair_adopted(
            &repair.fixture.shared,
            &repaired_oid,
            Some(&repair.operation_id),
        );
        assert!(batch_allows_stable(&repair.fixture.shared).unwrap());
        assert_eq!(
            git_stdout(repair.fixture.scratch(), ["show", "HEAD:src/compositor.rs"]).unwrap(),
            "pub fn broker_repair() {}"
        );
    }
}

#[test]
fn untrusted_acceptance_harness_repair_stops_without_authorizing_broker_changes() {
    let repair = chat_validation_repair(RepairModel::ClaudeSonnet);
    let repaired_oid = repair.commit_and_accept(
        "tests/vm/vm_test.py",
        "def test_repaired():\n    assert True\n",
        "repair the VM harness",
    );
    let decision = expect_unexpected_repair_decision(
        &repair.state().persistent,
        "acceptance-harness repair did not enter its decision phase",
    );
    assert!(decision.broker_paths.is_empty());
    assert_eq!(decision.acceptance_paths, &["tests/vm/vm_test.py"]);

    let mut legacy = repair.state().persistent.clone();
    let ManagerPhase::AwaitingUnexpectedRepairDecision {
        broker_paths,
        acceptance_paths,
        ..
    } = &mut legacy.phase
    else {
        unreachable!()
    };
    *broker_paths = std::mem::take(acceptance_paths);
    legacy.stable_repair_authorization = Some(repair.operation_id.clone());
    normalize_loaded_repair_decision_state(&mut legacy);
    let normalized = expect_unexpected_repair_decision(&legacy, "normalized legacy decision");
    assert!(normalized.broker_paths.is_empty());
    assert_eq!(normalized.acceptance_paths, &["tests/vm/vm_test.py"]);
    assert_eq!(legacy.stable_repair_authorization, None);

    repair.accept_unexpected(&decision.diff_sha256).unwrap();
    assert_repair_adopted(&repair.fixture.shared, &repaired_oid, None);
    assert!(!batch_allows_stable(&repair.fixture.shared).unwrap());
    assert_eq!(
        classify_range_class(
            repair.repo(),
            repair.base_oid(),
            &repaired_oid,
            "accepted VM-harness repair",
        )
        .unwrap(),
        Eligibility::Eligible(RangeClass::GenerationOnly),
    );
}

/// Canonical changed while a generation-only integration was awaiting a
/// repair. The repair chat merges it and fixes only the harness.
#[track_caller]
fn sensitive_canonical_merge_repair(canonical_path: &str) -> (RepairChatFixture, String) {
    let (fixture, operation_id) = editable_validation_repair_for_model(RepairModel::CodexLuna);
    let before_oid = commit_path(
        fixture.scratch(),
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"integration\"); }\n",
        "generation integration",
    );
    update_ref(fixture.repo(), INTEGRATION_REFERENCE, &before_oid).unwrap();
    let canonical_oid = fixture.commit(
        canonical_path,
        "pub fn canonical_broker_change() {}\n",
        "canonical change",
    );
    // A landed canonical commit has independent, retained provenance. Without
    // it the range classifier conservatively owns this side as repair work.
    update_ref(
        fixture.repo(),
        &seeddesk_workflow::chat_range::accounted_reference(&canonical_oid).unwrap(),
        &canonical_oid,
    )
    .unwrap();
    {
        let mut state = fixture.state();
        state.persistent.canonical.observed_oid = Some(canonical_oid.clone());
        state.persistent.integration.oid = Some(before_oid.clone());
        let repair = &mut state.persistent.repairs[0];
        repair.operation = GitOperationKind::MergeCanonical;
        repair.before_oid = before_oid.clone();
        repair.target_oid = canonical_oid.clone();
        state.persistent.phase = repair_chat_phase(&state.persistent.repairs[0], &state.persistent);
    }
    let worktree = fixture.repo().join(".git/canonical-repair-chat");
    add_worktree(fixture.repo(), &worktree, &before_oid);
    let chat_id = "mutator/0123456789abcdef0123456789abcdef/canonical-repair".to_owned();
    register_repair_chat(
        &fixture.shared,
        &operation_id,
        &chat_id,
        &worktree,
        &before_oid,
    )
    .unwrap();
    git_success(
        &worktree,
        ["merge", "--no-edit", &canonical_oid],
        "merge canonical",
    )
    .unwrap();
    let repair = RepairChatFixture {
        fixture,
        operation_id,
        chat_id,
        worktree,
    };
    let repaired_oid = repair.commit_and_accept(
        "tests/vm/vm_test.py",
        "def test_repaired():\n    assert True\n",
        "repair the harness after merging canonical",
    );
    (repair, repaired_oid)
}

#[test]
fn accepting_a_sensitive_canonical_merge_excludes_canonicals_broker_edits() {
    for later_commit in [false, true] {
        let (repair, mut repaired_oid) = sensitive_canonical_merge_repair("src/compositor.rs");
        let decision = expect_unexpected_repair_decision(
            &repair.state().persistent,
            "the harness repair did not stop for a decision",
        );
        assert!(
            decision.broker_paths.is_empty(),
            "canonical's edits are not the repair's"
        );
        assert_eq!(decision.acceptance_paths, &["tests/vm/vm_test.py"]);
        if later_commit {
            repaired_oid = repair.commit_and_accept(
                "tests/vm/vm_test.py",
                "def test_reviewed_repair():\n    assert True\n",
                "review the harness repair",
            );
        } else {
            assert!(repair.accept_unexpected(&"f".repeat(64)).is_err());
            repair.accept_unexpected(&decision.diff_sha256).unwrap();
        }
        assert_repair_adopted(&repair.fixture.shared, &repaired_oid, None);
        let state = repair.state();
        assert_eq!(
            state.persistent.canonical.integration_base_oid.as_deref(),
            Some(state.persistent.repairs[0].target_oid.as_str())
        );
        assert_eq!(state.persistent.integration.validated_oid, None);
    }
}

#[test]
fn accepting_a_later_harness_repair_still_refuses_new_broker_edits() {
    let (repair, _) = sensitive_canonical_merge_repair("src/compositor.rs");
    let repaired_oid = repair.commit(
        "src/compositor.rs",
        "pub fn new_broker_repair() {}\n",
        "change the broker after the harness decision",
    );
    assert!(repair.accept_handback(&repaired_oid).is_err());
    let state = repair.state();
    assert_eq!(
        state.persistent.repairs[0].status,
        RepairStatus::AwaitingDecision
    );
    assert_eq!(state.persistent.stable_repair_authorization, None);
}

#[test]
fn a_decided_repair_missing_its_incoming_commit_stays_open_for_a_corrected_handback() {
    let (repair, _) = sensitive_canonical_merge_repair("src/notepad.rs");
    let (before_oid, incoming_oid, pending_phase) = {
        let state = repair.state();
        let record = &state.persistent.repairs[0];
        (
            record.before_oid.clone(),
            record.target_oid.clone(),
            state.persistent.phase.clone(),
        )
    };
    reset_hard(&repair.worktree, &before_oid);
    let missing_incoming = repair.commit(
        "tests/vm/vm_test.py",
        "def test_reviewed_repair():\n    assert True\n",
        "hand back a repair without the incoming commit",
    );
    let error = repair.accept_handback(&missing_incoming).unwrap_err();
    assert!(
        error
            .to_string()
            .contains(&format!("does not contain {incoming_oid}")),
        "{error:#}"
    );
    {
        let state = repair.state();
        assert_eq!(state.persistent.phase, pending_phase);
        assert_eq!(
            state.persistent.repairs[0].status,
            RepairStatus::AwaitingDecision
        );
        assert_eq!(state.persistent.repairs[0].resulting_oid, None);
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(before_oid.as_str())
        );
    }
    assert_eq!(repair.scratch_head(), before_oid);
    assert_eq!(repair.fixture.integration_ref_oid(), before_oid);

    git_success(
        &repair.worktree,
        ["merge", "--no-edit", &incoming_oid],
        "restore the incoming commit",
    )
    .unwrap();
    let corrected_oid = head_oid(&repair.worktree);
    repair.accept_handback(&corrected_oid).unwrap();
    assert_repair_adopted(&repair.fixture.shared, &corrected_oid, None);
}

#[test]
fn test_selection_repairs_hold_only_for_untrusted_reductions_or_definition_changes() {
    for model in [RepairModel::CodexLuna, RepairModel::CodexAstra63] {
        for (change, must_hold) in [
            ("narrow", true),
            ("remove-flake", true),
            ("false-flake", true),
            ("remove-flake-add-job", true),
            ("keep-flake", false),
            ("remove-entry", true),
            ("remove-mapping", true),
            ("definitions", true),
            ("add-job", false),
            ("add-entry", false),
            ("new-mapping", false),
            ("delete-file", false),
        ] {
            let (repository, _) = initialize_repository();
            let file = "notes/fixture.md";
            commit_path(repository.path(), file, "fixture\n", "mapped file");
            commit_path(
                repository.path(),
                "TestJobDefinitions.json",
                "{}\n",
                "job definitions",
            );
            let base_oid = commit_path(
                repository.path(),
                "notes/tjm.json",
                r#"{"fixture.md":{"jobs":["job-a","@group"],"flake":true}}"#,
                "test mapping",
            );
            let repair = chat_validation_repair_at(model, repository, base_oid);
            let mapping = match change {
                "remove-flake" => r#"{"fixture.md":{"jobs":["job-a","@group"]}}"#,
                "false-flake" => r#"{"fixture.md":{"jobs":["job-a","@group"],"flake":false}}"#,
                "remove-flake-add-job" => r#"{"fixture.md":{"jobs":["job-a","@group","job-b"]}}"#,
                "keep-flake" => r#"{"fixture.md":{"jobs":["@group","job-a"],"flake":true}}"#,
                "narrow" => r#"{"fixture.md":{"jobs":["job-a"]}}"#,
                "remove-entry" | "delete-file" => "{}",
                "add-job" => r#"{"fixture.md":{"jobs":["@group","job-a","job-b"],"flake":true}}"#,
                "add-entry" => {
                    r#"{"fixture.md":{"jobs":["job-a","@group"],"flake":true},"new.md":{"jobs":["job-a"]}}"#
                }
                "new-mapping" => r#"{"new.md":{"jobs":["job-a"]}}"#,
                _ => "",
            };
            let path = match change {
                "definitions" => "TestJobDefinitions.json",
                "new-mapping" => "notes/new/tjm.json",
                _ => "notes/tjm.json",
            };
            if change == "delete-file" {
                fs::remove_file(repair.worktree.join(file)).unwrap();
            } else if change == "add-entry" {
                seeddesk_atomic_file::write(repair.worktree.join("notes/new.md"), "new fixture\n")
                    .unwrap();
            } else if change == "new-mapping" {
                fs::create_dir_all(repair.worktree.join("notes/new")).unwrap();
                seeddesk_atomic_file::write(
                    repair.worktree.join("notes/new/new.md"),
                    "new fixture\n",
                )
                .unwrap();
            }
            let repaired_oid = if change == "remove-mapping" {
                fs::remove_file(repair.worktree.join(path)).unwrap();
                repair.commit(file, "fixture changed\n", "remove the mapping")
            } else {
                repair.commit(
                    path,
                    if change == "definitions" {
                        "{ }\n"
                    } else {
                        mapping
                    },
                    "repair test selection",
                )
            };
            // Uncommitted content cannot turn a committed reduction into
            // an addition (or the reverse) in the classifier.
            seeddesk_atomic_file::write(repair.worktree.join("notes/tjm.json"), "{}\n").unwrap();
            let paths = vec![path.to_owned()];
            let decision = repair_paths_requiring_a_decision(
                repair.repo(),
                repair.base_oid(),
                &repaired_oid,
                &paths,
            )
            .unwrap();
            assert_eq!(!decision.acceptance_paths.is_empty(), must_hold, "{change}");
            reset_hard(&repair.worktree, &repaired_oid);
            if change == "remove-mapping" {
                fs::remove_file(repair.worktree.join("notes/tjm.json")).unwrap();
            }
            repair.accept_handback(&repaired_oid).unwrap();
            let held = must_hold && !model.is_flagship();
            if held {
                let held_decision = {
                    let state = repair.state();
                    assert_eq!(
                        state.persistent.integration.oid.as_deref(),
                        Some(repair.base_oid())
                    );
                    expect_unexpected_repair_decision(
                        &state.persistent,
                        &format!("{change} did not hold an untrusted repair"),
                    )
                };
                assert!(held_decision.broker_paths.is_empty());
                assert_eq!(held_decision.acceptance_paths, paths);
                assert_eq!(repair.scratch_head(), repair.base_oid());
                repair
                    .accept_unexpected(&held_decision.diff_sha256)
                    .unwrap();
            } else {
                assert_repair_adopted(&repair.fixture.shared, &repaired_oid, None);
            }
            assert_eq!(repair.state().persistent.stable_repair_authorization, None);
            assert_eq!(
                classify_range_class(
                    repair.repo(),
                    repair.base_oid(),
                    &repaired_oid,
                    "test selection repair"
                )
                .unwrap(),
                Eligibility::Eligible(RangeClass::GenerationOnly)
            );
        }
    }
}

#[test]
fn a_person_hands_back_a_later_commit_of_a_chat_whose_repair_awaits_their_decision() {
    let repair = chat_validation_repair(RepairModel::CodexLuna);
    repair.commit_and_accept(
        "src/compositor.rs",
        "pub fn rejected_auto_patch() {}\n",
        "first broker patch",
    );
    assert!(matches!(
        repair.state().persistent.phase,
        ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
    ));
    let repaired_oid = repair.commit(
        "src/compositor.rs",
        "pub fn reviewed_mutator_repair() {}\n",
        "reviewed Mutator repair",
    );

    assert!(accept_repair_chat(
        &repair.fixture.shared,
        &repair.operation_id,
        "mutator/ffffffffffffffffffffffffffffffff/chat-9",
        &repaired_oid,
    )
    .is_err());

    repair.accept_handback(&repaired_oid).unwrap();
    assert_repair_adopted(
        &repair.fixture.shared,
        &repaired_oid,
        Some(&repair.operation_id),
    );
    assert_eq!(
        git_stdout(repair.fixture.scratch(), ["show", "HEAD:src/compositor.rs"]).unwrap(),
        "pub fn reviewed_mutator_repair() {}"
    );
}

#[test]
fn manual_repair_approval_requires_an_operation_bound_phase() {
    let mut repair = RepairRecord {
        operation: GitOperationKind::RebaseProposal,
        proposal_id: Some("proposal-current".to_owned()),
        target_oid: "b".repeat(40),
        ..test_repair_record("repair-current", &"a".repeat(40), RepairModel::CodexSol)
    };
    let repaired_oid = "c".repeat(40);
    repair.status = RepairStatus::AwaitingApproval;
    repair.resulting_oid = Some(repaired_oid.clone());
    let matching_approval = ManagerPhase::AwaitingRepairApproval {
        operation_id: repair.operation_id.clone(),
        repaired_oid: repaired_oid.clone(),
    };
    assert!(approval_repair_phase_matches(&matching_approval, &repair));
    for phase in [
        ManagerPhase::Paused {
            reason: "pause".to_owned(),
        },
        ManagerPhase::Blocked {
            reason: "ambiguous state".to_owned(),
            recovery: "inspect it".to_owned(),
        },
        ManagerPhase::AwaitingRepairApproval {
            operation_id: repair.operation_id.clone(),
            repaired_oid: "d".repeat(40),
        },
    ] {
        assert!(!approval_repair_phase_matches(&phase, &repair));
    }
}

#[test]
fn stale_approved_repair_action_does_not_interrupt_active_validation() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let approved_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"approved repair\"); }\n",
        "approved repair",
    );
    let operation_id = "repair-approved-before-validation".to_owned();
    let mut active_phase = ManagerPhase::Idle;
    let fixture = builder
        .git_state("stale-approved-action-state")
        .integrated_at(&approved_oid)
        .repair(RepairRecord {
            resulting_oid: Some(approved_oid.clone()),
            status: RepairStatus::Approved,
            ..test_repair_record(&operation_id, &base_oid, RepairModel::CodexSol)
        })
        .build_with(|paths, persistent| {
            let validation = test_active_validation(
                &approved_oid,
                7,
                123,
                paths.validation_directory.join("active-validation.log"),
            );
            active_phase = ManagerPhase::Validating {
                oid: approved_oid.clone(),
                attempt: validation.attempt,
                started_unix_ms: validation.started_unix_ms,
                output_path: validation.output_path.clone(),
                failures_since_merge: 0,
            };
            persistent.phase = active_phase.clone();
            persistent.integration.validation = Some(validation);
        });
    let integration_before = fixture.state().persistent.integration.clone();

    let replay = approve_repair(&fixture.shared, &operation_id, &approved_oid).unwrap();
    assert!(replay.2.contains("already approved"));
    let mismatch = approve_repair(&fixture.shared, &operation_id, &fixture.base_oid).unwrap_err();
    assert!(format!("{mismatch:#}").contains("exact approved commit"));

    let state = fixture.state();
    assert_eq!(state.persistent.phase, active_phase);
    assert_eq!(state.persistent.integration, integration_before);
    drop(state);
    assert_eq!(fixture.integration_ref_oid(), approved_oid);
    assert_eq!(fixture.scratch_head(), approved_oid);
}

#[test]
fn unexpected_git_operation_marker_prevents_repair_adoption() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let operation_id = "repair-operation-marker".to_owned();
    let repaired_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"repaired but bisecting\"); }\n",
        "operation-marker repair",
    );
    let fixture = builder
        .git_state("repair-operation-marker-state")
        .scratch_at(&repaired_oid)
        .integration_ref(&base_oid)
        .phase(test_repair_chat_phase(
            operation_id.clone(),
            GitOperationKind::ValidationFailure,
            None,
        ))
        .repair(RepairRecord {
            created_unix_ms: unix_millis(),
            ..test_repair_record(&operation_id, &base_oid, RepairModel::CodexSol)
        })
        .build();
    seeddesk_atomic_file::write(
        test_git_path(fixture.scratch(), "BISECT_LOG"),
        "synthetic bisect transaction\n",
    )
    .unwrap();
    assert!(worktree_is_clean(fixture.scratch()).unwrap());

    let repair = fixture.state().persistent.repairs[0].clone();
    let error = validate_repair_adoption(&fixture.shared, &repair, &repaired_oid).unwrap_err();
    assert!(format!("{error:#}").contains("bisect"));
    assert_eq!(fixture.integration_ref_oid(), fixture.base_oid);
    assert_eq!(repair.status, RepairStatus::AwaitingEdits);
}

#[test]
fn approved_automatic_repair_advances_exact_integration_state() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let proposal_id = "proposal-test".to_owned();
    let operation_id = "repair-test".to_owned();
    let repaired_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"repaired\"); }\n",
        "automatic repair",
    );
    let fixture = builder
        .scratch_at(&repaired_oid)
        .integration_ref(&base_oid)
        .awaiting_repair_approval(
            &operation_id,
            &base_oid,
            &repaired_oid,
            RepairStatus::AwaitingApproval,
            1,
        )
        .with_proposal(|repo, base_oid| {
            let mut proposal = test_proposal(
                &proposal_id,
                repo,
                base_oid,
                base_oid,
                ProposalStatus::AwaitingRepairApproval {
                    operation_id: operation_id.clone(),
                    repaired_oid: repaired_oid.clone(),
                },
            );
            proposal.title = "test repair".to_owned();
            proposal.person_approved_range = None;
            proposal
        })
        .build_with(|_, persistent| {
            persistent.integration.prepared_candidate_id = None;
            persistent.integration.expected_canonical_candidate_id = None;
            persistent.repairs[0].proposal_id = Some(proposal_id.clone());
        });

    approve_repair(&fixture.shared, &operation_id, &repaired_oid).unwrap();
    let state = fixture.state();
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(repaired_oid.as_str())
    );
    assert!(matches!(
        state.persistent.proposals[0].status,
        ProposalStatus::Integrated { .. }
    ));
    assert_eq!(state.persistent.repairs[0].status, RepairStatus::Approved);
}

#[test]
fn durable_approved_repair_is_completed_after_restart() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let operation_id = "approved-recovery".to_owned();
    let repaired_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"recovered repair\"); }\n",
        "recovered repair",
    );
    let fixture = builder
        .git_state("approved-recovery-state")
        .scratch_at(&repaired_oid)
        .integration_ref(&base_oid)
        .awaiting_repair_approval(
            &operation_id,
            &base_oid,
            &repaired_oid,
            RepairStatus::Approved,
            1,
        )
        .build();
    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(repaired_oid.as_str())
    );
}

#[test]
fn a_commit_left_in_the_scratch_checkout_is_never_taken_as_a_repair() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let operation_id = "completed-before-finalize".to_owned();
    let repaired_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"completed before crash\"); }\n",
        "completed repair",
    );
    let fixture = builder
        .git_state("completed-repair-state")
        .scratch_at(&repaired_oid)
        .integration_ref(&base_oid)
        .phase(test_repair_chat_phase(
            operation_id.clone(),
            GitOperationKind::ValidationFailure,
            None,
        ))
        .repair(RepairRecord {
            attempt: 48,
            created_unix_ms: unix_millis(),
            ..test_repair_record(&operation_id, &base_oid, RepairModel::CodexSol)
        })
        .build();

    // An older manager that ran repair agents directly could crash with an agent commit in scratch;
    // because repairs now belong to chats, recovery leaves the repair with its chat and resets
    // scratch to the repair's base.
    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    {
        let state = fixture.state();
        assert!(matches!(
            state.persistent.phase,
            ManagerPhase::RepairingInChat { .. }
        ));
        assert_eq!(
            state.persistent.repairs[0].status,
            RepairStatus::AwaitingEdits
        );
        assert_eq!(state.persistent.repairs[0].attempt, 48);
    }
    {
        let _git_guard = fixture.shared.git_operation.lock().unwrap();
        restore_repair_base_locked(&fixture.shared, &operation_id).unwrap();
    }
    assert_eq!(fixture.scratch_head(), fixture.base_oid);
    assert_ne!(repaired_oid, fixture.base_oid);
    assert_eq!(fixture.integration_ref_oid(), fixture.base_oid);
}

#[test]
fn approved_canonical_rebase_collapse_does_not_strand_integrated_batch() {
    let builder = TestManagerFixture::builder();
    let integrated_oid = builder.commit_and_reset(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"superseded integration\"); }\n",
        "integrated before canonical change",
    );
    let target_oid = builder.commit(
        "docs/CANONICAL-COLLAPSE.md",
        "canonical replacement\n",
        "canonical replacement",
    );
    let operation_id = "approved-canonical-collapse".to_owned();
    let fixture = builder
        .git_state("collapsed-rebase-state")
        .scratch_at(&target_oid)
        .integration_ref(&integrated_oid)
        .integration_oid(Some(integrated_oid.clone()))
        .phase(ManagerPhase::AwaitingRepairApproval {
            operation_id: operation_id.clone(),
            repaired_oid: target_oid.clone(),
        })
        .repair(RepairRecord {
            operation: GitOperationKind::RebaseCanonical,
            target_oid: target_oid.clone(),
            resulting_oid: Some(target_oid.clone()),
            status: RepairStatus::Approved,
            created_unix_ms: unix_millis(),
            ..test_repair_record(&operation_id, &integrated_oid, RepairModel::CodexSol)
        })
        .with_proposal(|repo, base_oid| {
            test_integrated_proposal(
                "collapsed-batch",
                repo,
                base_oid,
                &integrated_oid,
                &integrated_oid,
            )
        })
        .build();

    recover_interrupted_git_transaction(&fixture.shared).unwrap();
    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(target_oid.as_str())
    );
    assert_eq!(
        state.persistent.canonical.integration_base_oid.as_deref(),
        Some(target_oid.as_str())
    );
    assert_eq!(
        state.persistent.proposals[0].status,
        ProposalStatus::Withdrawn
    );
}

#[test]
fn the_removed_reject_repair_command_is_refused_at_both_boundaries() {
    use clap::Parser;
    assert!(Cli::try_parse_from([
        "seeddesk-merge-manager",
        "reject-repair",
        "--operation-id",
        "old"
    ])
    .is_err());
    assert!(serde_json::from_value::<ManagerAction>(
        serde_json::json!({"action": "reject_repair", "operation_id": "old"})
    )
    .is_err());
    assert!(Cli::try_parse_from([
        "seeddesk-merge-manager",
        "approve-repair",
        "--operation-id",
        "old",
        "--repaired-oid",
        &"1".repeat(40)
    ])
    .is_ok());
}

#[test]
fn an_old_rejected_repair_cache_is_read_and_dropped_without_changing_state() {
    let state = test_persistent(
        Path::new("/fixture/repository"),
        PathBuf::from("/fixture/scratch"),
        "main".to_owned(),
        &"a".repeat(40),
        ManagerPhase::Idle,
    );
    let expected = serde_json::to_value(state).unwrap();
    let mut legacy = expected.clone();
    legacy["declined_remote_work"] = serde_json::json!([
        {"repository": "notes", "upstream_oid": "b".repeat(40)}
    ]);
    let loaded: PersistentState = serde_json::from_value(legacy).unwrap();
    assert_eq!(serde_json::to_value(loaded).unwrap(), expected);
}

#[test]
fn test_mapping_flags_are_strict_and_adding_a_flag_is_not_sensitive() {
    let (repository, _) = initialize_repository();
    commit_path(repository.path(), "notes/test.rs", "// fixture\n", "test");
    let mapping = "notes/tjm.json";
    let before = commit_path(
        repository.path(),
        mapping,
        r#"{"test.rs":{"jobs":["job"]}}"#,
        "mapping",
    );
    let added = commit_path(
        repository.path(),
        mapping,
        r#"{"test.rs":{"jobs":["job"],"flake":true}}"#,
        "add flag",
    );
    assert!(repair_test_selection_paths(
        repository.path(),
        Some(&before),
        &added,
        &[mapping.to_owned()]
    )
    .unwrap()
    .is_empty());
    let invalid = commit_path(
        repository.path(),
        mapping,
        r#"{"test.rs":{"jobs":["job"],"flake":"yes"}}"#,
        "invalid flag",
    );
    assert!(repair_test_selection_paths(
        repository.path(),
        Some(&added),
        &invalid,
        &[mapping.to_owned()]
    )
    .is_err());
}

/// A model no account can run moves the repair on only to a model of an
/// enabled provider; with none left in the top row it waits, and never
/// stops for a person.
#[test]
fn capacity_escalation_publishes_only_a_model_of_an_enabled_provider() {
    for claude_enabled in [false, true] {
        let (fixture, operation) =
            unlaunched_validation_repair_for_model(RepairModel::CodexAstra63);
        enable_repair_providers(
            &fixture.shared,
            if claude_enabled {
                &["codex", "claude"]
            } else {
                &["codex"]
            },
        );
        assert!(reconcile_repair_chat_with_weekly_usage(&fixture.shared, 100, 30).unwrap());
        {
            let state = fixture.state();
            let repair = &state.persistent.repairs[0];
            assert!(!has_blocked_event(&state));
            if claude_enabled {
                assert_eq!(repair.model, RepairModel::ClaudeOpus55);
                assert_eq!(repair.backend, RecordedRepairBackend::Claude);
                assert_eq!(repair.attempt, 2);
                assert!(repair.instruction_id.is_some());
            } else {
                assert_eq!(repair.model, RepairModel::CodexAstra63);
                assert_eq!(repair.attempt, 1);
                assert_eq!(repair.instruction_id, None);
                assert!(matches!(
                    &state.persistent.phase,
                    ManagerPhase::WaitingForRepairCapacity { reason, .. }
                        if reason.contains(RepairModel::CodexAstra63.label())
                ));
                continue;
            }
        }
        assert!(!reconcile_repair_chat(&fixture.shared).unwrap());
        let state = fixture.state();
        assert_eq!(state.persistent.repairs[0].attempt, 2);
        assert_eq!(
            state
                .events
                .iter()
                .filter(|event| matches!(event.kind, ManagerEventKind::RepairDelegated { .. }))
                .count(),
            1,
            "{operation}"
        );
    }
}

#[test]
fn capacity_wait_publishes_no_instruction() {
    let (fixture, _) = unlaunched_validation_repair_for_model(RepairModel::CodexAstra63);
    enable_repair_providers(&fixture.shared, &["codex", "claude"]);
    reconcile_repair_chat_with_weekly_usage(&fixture.shared, 100, 100).unwrap();
    let state = fixture.state();
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::WaitingForRepairCapacity { .. }
    ));
    assert_eq!(state.persistent.repairs[0].instruction_id, None);
    assert_eq!(state.persistent.repairs[0].attempt, 1);
}

/// Only the current instruction's refusal counts. When the host refused it
/// because its provider is disabled, the repair moves on to a model of an
/// enabled provider and publishes a new instruction; it never stops.
#[test]
fn a_current_host_refusal_moves_the_repair_to_an_enabled_provider() {
    let repair = chat_validation_repair(RepairModel::ClaudeOpus55);
    enable_repair_providers(&repair.fixture.shared, &["codex"]);
    let before = repair.state().persistent.repairs[0].clone();
    repair_provider_refused(
        &repair.fixture.shared,
        &repair.operation_id,
        &repair.chat_id,
        "superseded",
    )
    .unwrap();
    assert_eq!(repair.state().persistent.repairs[0], before);
    assert!(
        !reconcile_repair_chat(&repair.fixture.shared).unwrap(),
        "a published running instruction is left alone"
    );

    repair_provider_refused(
        &repair.fixture.shared,
        &repair.operation_id,
        &repair.chat_id,
        before.instruction_id.as_deref().unwrap(),
    )
    .unwrap();
    {
        let state = repair.state();
        let record = &state.persistent.repairs[0];
        assert_eq!(record.model, RepairModel::CodexAstra63);
        assert_eq!(record.backend, RecordedRepairBackend::Codex);
        assert_eq!(record.instruction_id, None);
        assert_eq!(
            record.attempt, before.attempt,
            "no failed attempt is counted"
        );
        assert_eq!(record.repair_chat, before.repair_chat);
        assert!(matches!(
            state.persistent.phase,
            ManagerPhase::RepairingInChat { .. }
        ));
        assert!(!has_blocked_event(&state));
    }
    assert!(reconcile_repair_chat(&repair.fixture.shared).unwrap());
    let state = repair.state();
    let record = &state.persistent.repairs[0];
    assert!(record.instruction_id.is_some());
    assert_ne!(record.instruction_id, before.instruction_id);
}

#[test]
fn dependency_audit_paths_are_exact_and_person_only() {
    for path in [
        "supply-chain/audits.toml",
        "root/supply-chain/audits.toml",
        "app-repositories/our-apps/supply-chain/audits.toml",
    ] {
        assert!(needs_a_person_whatever_the_model(path));
        assert!(judges_its_own_acceptance(path));
    }
    for path in [
        "audits.toml",
        "apps/example/supply-chain/audits.toml",
        "nested/supply-chain/audits.toml",
        "app-repositories//supply-chain/audits.toml",
        "app-repositories/our-apps/example/supply-chain/audits.toml",
        "supply-chain/audits.toml.backup",
        "root/nested/supply-chain/audits.toml",
    ] {
        assert!(!needs_a_person_whatever_the_model(path), "{path}");
    }
}

#[test]
fn every_model_holds_a_dependency_audit_until_its_exact_patch_is_approved() {
    for model in RepairModel::CATALOGUED
        .iter()
        .copied()
        .chain([RepairModel::LegacyUnspecified])
    {
        let repair = chat_validation_repair(if model == RepairModel::LegacyUnspecified {
            RepairModel::CodexLuna
        } else {
            model
        });
        repair.state().persistent.repairs[0].model = model;
        let content = "[[audits.fixture]]\nversion = '1.0.0'\ncriteria = ['safe-to-run', 'safe-to-deploy']\nwho = 'fixture person, approved 2026-10-11'\n";
        let repaired = repair.commit_and_accept(
            "supply-chain/audits.toml",
            content,
            "Add a dependency audit",
        );
        let decision = {
            let state = repair.state();
            assert_eq!(
                state.persistent.repairs[0].status,
                RepairStatus::AwaitingDecision
            );
            assert_eq!(
                state.persistent.integration.oid.as_deref(),
                Some(repair.base_oid())
            );
            expect_unexpected_repair_decision(
                &state.persistent,
                &format!("{model:?} bypassed the audit decision"),
            )
        };
        assert_eq!(decision.acceptance_paths, &["supply-chain/audits.toml"]);
        assert_eq!(decision.repaired_oid, repaired);
        let patch = fs::read(&decision.patch_path).unwrap();
        assert_eq!(
            seeddesk_core::digest::hex(Sha256::digest(&patch)),
            decision.diff_sha256
        );
        assert!(String::from_utf8(patch).unwrap().contains("safe-to-deploy"));
        assert_eq!(repair.scratch_head(), repair.base_oid());
        assert!(repair.accept_unexpected(&"f".repeat(64)).is_err());
        repair.accept_unexpected(&decision.diff_sha256).unwrap();
        let state = repair.state();
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(repaired.as_str())
        );
        assert_eq!(state.persistent.integration.validated_oid, None);
        assert_eq!(state.persistent.integration.validation, None);
    }
}

#[test]
fn automatic_audit_removals_and_formatting_also_hold_without_authorizing_later_changes() {
    for change in ["remove", "format", "supersede", "cancel"] {
        let (repository, _) = initialize_repository();
        let base = commit_path(
            repository.path(),
            "supply-chain/audits.toml",
            "# existing audit\n",
            "Existing audit",
        );
        let repair = chat_validation_repair_at(RepairModel::CodexAstra63, repository, base);
        let repaired = if change == "remove" {
            fs::remove_file(repair.worktree.join("supply-chain/audits.toml")).unwrap();
            commit_all(&repair.worktree, "Remove audit")
        } else {
            repair.commit(
                "supply-chain/audits.toml",
                "# existing audit\n\n",
                "Format audit",
            )
        };
        repair.accept_handback(&repaired).unwrap();
        let decision = expect_unexpected_repair_decision(
            &repair.state().persistent,
            "audit change did not hold",
        );
        if ["cancel", "supersede"].contains(&change) {
            repair.state().persistent.repairs[0].status = if change == "cancel" {
                RepairStatus::Rejected
            } else {
                RepairStatus::Superseded
            };
            assert!(repair.accept_unexpected(&decision.diff_sha256).is_err());
            assert_eq!(
                repair.state().persistent.integration.oid.as_deref(),
                Some(repair.base_oid())
            );
            assert_eq!(repair.scratch_head(), repair.base_oid());
        } else {
            repair.accept_unexpected(&decision.diff_sha256).unwrap();
        }
    }
}

#[test]
fn credit_capacity_reaches_repair_preflight_without_clearing_an_explicit_exhaustion_mark() {
    use seeddesk_workflow::provider_usage::{CodexCapacity, CodexCredits, UsageSnapshot};
    for exhausted in [false, true] {
        let (codex, claude) = (RepairModel::CodexAstra63, RepairModel::ClaudeOpus55);
        let (fixture, operation) = editable_validation_repair_for_model(claude);
        enable_repair_providers(&fixture.shared, &["codex", "claude"]);
        if exhausted {
            fixture.state().persistent.repairs[0]
                .exhausted_terminal_models
                .push(codex);
        }
        let mut credits = weekly_usage(100, 0);
        credits.codex_capacity = Some(CodexCapacity {
            credits: Some(CodexCredits {
                has_credits: true,
                unlimited: false,
            }),
            ..CodexCapacity::default()
        });
        let result = prepare_repair_model_with_capacity(
            &fixture.shared,
            &operation,
            RepairCapacity {
                snapshot: UsageSnapshot {
                    codex: credits,
                    claude: weekly_usage(100, 0),
                    ..UsageSnapshot::default()
                },
                ..RepairCapacity::default()
            },
        )
        .unwrap();
        let state = fixture.state();
        if exhausted {
            assert!(matches!(
                result,
                RepairLaunchPreparation::WaitingForCapacity
            ));
            assert!(matches!(
                state.persistent.phase,
                ManagerPhase::WaitingForRepairCapacity { .. }
            ));
        } else {
            assert!(matches!(result, RepairLaunchPreparation::Ready));
            assert_eq!(state.persistent.repairs[0].model, codex);
            assert_eq!(
                state.persistent.repairs[0].backend,
                RecordedRepairBackend::Codex
            );
        }
    }
}

/// The root-code stop holds an automatic repair changing root-executed code on its exact-patch card
/// regardless of model or batch; only the person's press there admits it, even if they toggle the
/// stop off while the card waits.
#[test]
fn a_trusted_repair_that_changes_root_code_waits_for_the_person_whatever_the_batch() {
    for stable_batch in [false, true] {
        let repair = chat_validation_repair(RepairModel::CodexAstra63);
        if stable_batch {
            let proposal = test_stable_proposal(
                "stable-batch",
                &repair.worktree,
                repair.base_oid(),
                repair.base_oid(),
                ProposalStatus::Integrated {
                    integration_oid: repair.base_oid().to_owned(),
                },
            );
            let mut state = repair.state();
            state.persistent.proposals.push(proposal);
            assert!(integration_batch_allows_stable(&state.persistent.proposals));
        }
        // The account Makefile is what `sudo make run-fast` runs as root.
        let repaired =
            repair.commit_and_accept("Makefile", "run-fast:\n\t@:\n", "Change the sudo entry");
        let decision = {
            let state = repair.state();
            assert_eq!(
                state.persistent.repairs[0].status,
                RepairStatus::AwaitingDecision
            );
            assert_eq!(
                state.persistent.integration.oid.as_deref(),
                Some(repair.base_oid())
            );
            expect_unexpected_repair_decision(
                &state.persistent,
                "a trusted model's root code bypassed the person's decision",
            )
        };
        assert_eq!(decision.broker_paths, &["Makefile"]);
        assert_eq!(decision.repaired_oid, repaired);
        if stable_batch {
            write_root_code_stop(&repair.fixture.shared, false);
        }
        repair.accept_unexpected(&decision.diff_sha256).unwrap();
        let state = repair.state();
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(repaired.as_str())
        );
        assert_eq!(
            state.persistent.person_accepted_repairs,
            [PersonAcceptedRepair {
                before_oid: repair.base_oid().to_owned(),
                resulting_oid: repaired.clone(),
            }]
        );
    }
}

#[test]
fn a_trusted_repair_changes_root_code_unattended_only_once_the_stop_is_off() {
    let repair = chat_validation_repair(RepairModel::CodexAstra63);
    write_root_code_stop(&repair.fixture.shared, false);
    let repaired =
        repair.commit_and_accept("Makefile", "run-fast:\n\t@:\n", "Change the sudo entry");
    let state = repair.state();
    assert_ne!(
        state.persistent.integration.oid.as_deref(),
        Some(repair.base_oid())
    );
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(repaired.as_str())
    );
    assert_eq!(state.persistent.repairs[0].status, RepairStatus::Approved);
    assert!(state.persistent.person_accepted_repairs.is_empty());
}

/// The root workspace's dependency audits are the person's alone, so a
/// repair changing them stops for every model even with the root-code stop
/// switched off.
#[test]
fn the_root_workspace_audits_stop_every_model_with_the_root_code_stop_off() {
    for model in [RepairModel::CodexAstra63, RepairModel::CodexLuna] {
        let repair = chat_validation_repair(model);
        write_root_code_stop(&repair.fixture.shared, false);
        repair.commit_and_accept(
            "root/supply-chain/audits.toml",
            "[[audits.fixture]]\nversion = '1.0.0'\ncriteria = 'safe-to-run'\n",
            "Audit a root dependency",
        );
        let state = repair.state();
        assert_eq!(
            state.persistent.repairs[0].status,
            RepairStatus::AwaitingDecision,
            "{model:?}"
        );
        assert_eq!(
            state.persistent.integration.oid.as_deref(),
            Some(repair.base_oid())
        );
        let decision = expect_unexpected_repair_decision(
            &state.persistent,
            &format!("{model:?} bypassed the root audit decision"),
        );
        assert_eq!(
            decision.acceptance_paths,
            &["root/supply-chain/audits.toml"]
        );
    }
}
