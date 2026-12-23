use super::*;

const VALIDATION_FIXTURE: Patience = Patience {
    watchdog: seeddesk_core::clock::Watchdog::named("merge_manager.validation_fixture"),
    budget: CONTROLLER_TIMEOUT,
};

fn set_active_validation(
    persistent: &mut PersistentState,
    oid: &str,
    attempt: u32,
    started_unix_ms: u64,
    output_path: PathBuf,
) {
    persistent.phase = ManagerPhase::Validating {
        oid: oid.to_owned(),
        attempt,
        started_unix_ms,
        output_path: output_path.clone(),
        failures_since_merge: 0,
    };
    persistent.validation_attempt = attempt;
    persistent.integration.oid = Some(oid.to_owned());
    persistent.integration.validation = Some(test_active_validation(
        oid,
        attempt,
        started_unix_ms,
        output_path,
    ));
}

/// A gate fixture in the exact phase a person can stop, with its state
/// and validation directories real enough to record the stop into.
#[track_caller]
fn running_gate_fixture(attempt: u32) -> (TestManagerFixture, String, PathBuf) {
    let integration_oid = "b".repeat(40);
    let mut output_path = PathBuf::new();
    let fixture = TestManagerFixture::builder()
        .validation_dir()
        .build_with(|paths, persistent| {
            output_path = paths
                .validation_directory
                .join(format!("{integration_oid}-{attempt}.log"));
            set_active_validation(
                persistent,
                &integration_oid,
                attempt,
                unix_millis(),
                output_path.clone(),
            );
        });
    (fixture, integration_oid, output_path)
}

#[track_caller]
fn running_gate_stage_fixture() -> (TestManagerFixture, String) {
    let (fixture, oid, _) = running_gate_fixture(1);
    add_worktree(fixture.repo(), fixture.scratch(), &fixture.base_oid);
    prepare_test_toolchain(fixture.paths());
    (fixture, oid)
}

#[track_caller]
fn run_fixture_validation_stage(
    fixture: &TestManagerFixture,
    oid: &str,
    program: &Path,
    arguments: &[OsString],
    output: &Path,
    label: &str,
) -> Result<SupervisedExit> {
    run_validation_stage(
        &fixture.shared,
        None,
        &ValidationRepositories::prepare(fixture.paths(), &[]),
        &fixture.base_oid,
        None,
        program,
        arguments,
        output,
        Some(VALIDATION_FIXTURE),
        label,
        oid,
        1,
        Some(&ValidationRun {
            oid: oid.to_owned(),
            attempt: 1,
        }),
    )
}

#[track_caller]
fn integrated_proposal_fixture(state_name: &str, proposal_id: &str) -> TestManagerFixture {
    TestManagerFixture::builder()
        .git_state(state_name)
        .with_proposal(|repo, base_oid| {
            test_integrated_proposal(proposal_id, repo, base_oid, base_oid, base_oid)
        })
        .build()
}

#[track_caller]
fn integrated_desktop_scratch_fixture(proposal_id: &str) -> (TestManagerFixture, String) {
    let mut integration_oid = String::new();
    let fixture = TestManagerFixture::builder()
        .validation_dir()
        .scratch()
        .build_with(|paths, persistent| {
            let base_oid = persistent
                .canonical
                .integration_base_oid
                .clone()
                .expect("fixture base oid");
            integration_oid = commit_path(
                &paths.scratch_worktree,
                "crates/seeddesk-desktop/src/main.rs",
                "fn main() { println!(\"integrated\"); }\n",
                "integrated desktop change",
            );
            persistent.integration.oid = Some(integration_oid.clone());
            persistent.proposals.push(test_integrated_proposal(
                proposal_id,
                &persistent.repository_root,
                &base_oid,
                &integration_oid,
                &integration_oid,
            ));
        });
    (fixture, integration_oid)
}

#[track_caller]
fn validation_command_with(
    shared: &Shared,
    vm_lock: Option<&Path>,
    repositories: &ValidationRepositories,
    base_oid: &str,
) -> Result<Command> {
    configured_validation_command(
        shared,
        vm_lock,
        repositories,
        base_oid,
        Path::new("/bin/true"),
        &[],
    )
}

#[track_caller]
fn default_validation_command(shared: &Shared, base_oid: &str) -> Result<Command> {
    let repositories = ValidationRepositories::prepare(&shared.paths, &[]);
    validation_command_with(shared, None, &repositories, base_oid)
}

/// Spawns a child that never exits on its own in its own process group so a supervisor's group kill
/// cannot reach the test runner; only supervision or test cleanup ends it.
#[track_caller]
fn long_lived_test_child() -> std::process::Child {
    Command::new("/bin/sleep")
        .arg("infinity")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// Lets observers distinguish a converging automatic repair from a loop: the failed-gate count
/// spans every repair in one batch and resets only when new work merges.
#[test]
fn gate_failures_span_repairs_and_start_over_at_a_merge() {
    let fixture = integrated_proposal_fixture("gate-failure-count-state", "failing-batch");
    let validation_log = fixture.paths().validation_directory.join("failed.log");

    finish_genuine_validation_failure(&fixture.shared, &fixture.base_oid, &validation_log).unwrap();
    assert_eq!(
        fixture.state().persistent.validation_failures_since_merge,
        1
    );
    let persisted = read_persisted_state(fixture.paths());
    assert_eq!(
        persisted.validation_failures_since_merge, 1,
        "the count outlives the daemon that watched the gate fail"
    );

    // A repair rewrites the candidate under test and puts the batch back
    // under the gate. That is another attempt at the same work, so what it
    // has already cost stands.
    {
        let mut state = fixture.state();
        invalidate_integration_validation(&mut state.persistent);
        fixture.shared.persist_locked(&state).unwrap();
    }
    set_proposal_status(
        &fixture.shared,
        "failing-batch",
        ProposalStatus::Integrated {
            integration_oid: fixture.base_oid.clone(),
        },
    )
    .unwrap();
    finish_genuine_validation_failure(&fixture.shared, &fixture.base_oid, &validation_log).unwrap();
    assert_eq!(
        fixture.state().persistent.validation_failures_since_merge,
        2
    );

    // Merging work in is what ends the line of work, and the next gate is
    // the first gate of the next one.
    update_synced_state(&fixture.shared, &fixture.base_oid, &fixture.base_oid).unwrap();
    assert_eq!(
        fixture.state().persistent.validation_failures_since_merge,
        0
    );
}

/// A batch no repair can fix stops for the person after five failures, keeps
/// that stop across a restart, and goes on with the same repair once resumed.
#[test]
fn a_batch_that_keeps_failing_waits_for_the_person_every_fifth_time() {
    let fixture = integrated_proposal_fixture("repeated-failure-state", "stubborn-batch");
    enable_every_repair_provider(&fixture.shared);
    let validation_log = fixture.paths().validation_directory.join("failed.log");
    let threshold = VALIDATION_FAILURES_BEFORE_A_PERSON_DECIDES;
    assert_eq!(threshold, 5);

    for failure in 1..=threshold * 2 {
        finish_genuine_validation_failure(&fixture.shared, &fixture.base_oid, &validation_log)
            .unwrap();
        let mut persisted = read_persisted_state(fixture.paths());
        let pending = persisted
            .repairs
            .iter()
            .filter(|repair| repair.status == RepairStatus::AwaitingEdits)
            .map(|repair| repair.operation_id.clone())
            .collect::<Vec<_>>();
        assert_eq!(pending.len(), 1, "failure {failure}");
        if failure % threshold == 0 {
            recover_interrupted_phase(&mut persisted);
            let ManagerPhase::Blocked { reason, recovery } = &persisted.phase else {
                panic!("failure {failure} did not stop: {:?}", persisted.phase);
            };
            assert!(
                reason.contains(&format!("failed their checks {failure} times in a row")),
                "{reason}"
            );
            assert!(
                recovery.contains("seeddesk-merge-manager --repo \"$PWD\" resume"),
                "{recovery}"
            );
            let state = fixture.state();
            assert!(matches!(
                &state.events.iter().last().unwrap().kind,
                ManagerEventKind::ProposalStatusChanged { .. }
            ));
            assert!(state
                .events
                .iter()
                .any(|event| matches!(&event.kind, ManagerEventKind::Blocked { .. })));
            drop(state);
            resume_manager(&fixture.shared).unwrap();
        }
        // Without usage readings a repair also waits once every model has
        // failed once; that wait ends by itself and is no stop.
        let phase = fixture.state().persistent.phase.clone();
        assert!(
            matches!(
                &phase,
                ManagerPhase::RepairingInChat { operation_id, .. }
                    | ManagerPhase::WaitingForRepairCapacity { operation_id, .. }
                    if *operation_id == pending[0]
            ),
            "failure {failure} goes on with its own repair: {phase:?}"
        );

        // The repair's result becomes the next candidate, which fails too.
        let mut state = fixture.state();
        let repair = find_repair_mut(&mut state.persistent.repairs, &pending[0]).unwrap();
        repair.status = RepairStatus::Approved;
        repair.resulting_oid = Some(fixture.base_oid.clone());
        state.persistent.proposals[0].status = ProposalStatus::Integrated {
            integration_oid: fixture.base_oid.clone(),
        };
        state.persistent.phase = ManagerPhase::Idle;
        fixture.shared.persist_locked(&state).unwrap();
    }
}

#[test]
fn validation_failure_registration_records_its_phase_transition() {
    let fixture = integrated_proposal_fixture("validation-phase-event-state", "validation-owner");

    register_validation_failure(&fixture.shared, &fixture.base_oid).unwrap();

    let state = fixture.state();
    let operation_id = state.persistent.repairs[0].operation_id.clone();
    assert!(matches!(
        &state.events.get(0).unwrap().kind,
        ManagerEventKind::PhaseChanged { from, to }
            if matches!(from.as_ref(), ManagerPhase::Idle)
                && matches!(to.as_ref(), ManagerPhase::RepairingInChat {
                operation_id: event_operation_id,
                operation: GitOperationKind::ValidationFailure,
                ..
            } if event_operation_id == &operation_id)
    ));
    assert!(matches!(
        &state.events.get(1).unwrap().kind,
        ManagerEventKind::ProposalStatusChanged {
            proposal_id,
            status: ProposalStatus::AwaitingConflictRepair {
                operation_id: event_operation_id,
            },
        } if proposal_id == "validation-owner" && event_operation_id == &operation_id
    ));
    assert_eq!(state.events.len(), 2);
}

#[test]
fn interrupted_validation_is_invalidated_and_retried_automatically() {
    let oid = "b".repeat(40);
    let mut state = test_empty_persistent(ManagerPhase::Idle);
    set_active_validation(
        &mut state,
        &oid,
        7,
        123,
        PathBuf::from("/logs/validation.log"),
    );
    state.integration.validated_oid = Some(oid.clone());
    recover_interrupted_phase(&mut state);
    assert_eq!(state.phase, ManagerPhase::Idle);
    assert!(state.integration.validated_oid.is_none());
    assert!(state.integration.validation.is_none());
    assert_eq!(state.validation_attempt, 7);
}

/// A finished validation joins the repository's check history under the exact
/// integration commit and attempt, whether or not its gate left a summary of
/// the checks it ran.
#[test]
fn a_finished_manager_gate_joins_the_check_history() {
    let (_repository, shared, _base_oid, pending_oid, operation_id) =
        landed_validation_repair_fixture(RepairStatus::AwaitingEdits);
    let history = &shared.paths.shared_state_directory;
    assert!(seeddesk_workflow::check_history::read_records(history)
        .unwrap()
        .is_empty());

    #[cfg(feature = "harness-clock")]
    let patience = seeddesk_core::clock::patience::observe();
    return_clean_validation_repair_to_pipeline(&shared, &operation_id, &pending_oid).unwrap();
    assert!(matches!(
        validate_if_needed(&shared).unwrap(),
        ValidationProgress::Progressed
    ));

    #[cfg(feature = "harness-clock")]
    {
        assert!(patience
            .given(seeddesk_core::clock::Watchdog::named(
                "merge_manager.validation_gate"
            ))
            .is_empty());
        assert_eq!(
            patience.given(VALIDATION_PREREQUISITE.watchdog),
            vec![VALIDATION_PREREQUISITE_TIMEOUT]
        );
    }
    let validation = {
        let state = shared.lock_state().unwrap();
        state.persistent.integration.validation.clone().unwrap()
    };
    let records = seeddesk_workflow::check_history::read_records(history).unwrap();
    assert_eq!(records.len(), 1, "{records:#?}");
    let run = &records[0];
    let attempt = live_gate::manager_attempt(&validation.oid, validation.attempt);
    assert_eq!(run["record"], "run");
    assert_eq!(run["source"], "merge-manager");
    assert_eq!(run["chat"], serde_json::Value::Null);
    assert_eq!(run["run"], format!("merge-manager:{attempt}"));
    assert_eq!(run["commit"], validation.oid.as_str());
    // The exact integration base the gate's own range was declared against.
    assert!(run["base"]
        .as_str()
        .is_some_and(|base| base.len() == 40 && base.bytes().all(|byte| byte.is_ascii_hexdigit())));
    // A gate records the jobs it ran, never a route; this fixture's gate
    // leaves no summary of either.
    assert!(run.get("route").is_none());
    assert_eq!(run["jobs"], serde_json::Value::Null);
    assert_eq!(run["verdict"], "passed");
    assert_eq!(run["started_unix_ms"], validation.started_unix_ms);
    assert_eq!(run["observation"], "absent");
    assert_eq!(run["executed_set"], serde_json::Value::Null);
}

#[test]
fn validation_exit_classifies_only_completed_verdicts() {
    assert_eq!(
        classify_validation_gate_exit(false),
        ValidationGateExit::Failure
    );
    assert_eq!(
        classify_validation_gate_exit(true),
        ValidationGateExit::Success
    );
}

#[test]
fn retry_waiting_phases_sleep_until_the_timer_or_an_explicit_wake() {
    for phase in [
        test_repair_chat_phase(
            "repair-0".to_owned(),
            GitOperationKind::ValidationFailure,
            None,
        ),
        ManagerPhase::WaitingForValidationPrerequisite {
            oid: "a".repeat(40),
            reason: "KVM is temporarily unavailable".to_owned(),
            output_path: PathBuf::from("/logs/preflight.log"),
        },
        ManagerPhase::WaitingForRetryableOperation {
            operation: RetryableOperationKind::IntegrateProposal,
            proposal_id: Some("proposal-1".to_owned()),
            oid: "a".repeat(40),
            reason: "Git index is busy".to_owned(),
        },
    ] {
        assert!(phase_waits_for_timer_or_user(&phase));
        assert!(!phase.is_transactional());
    }
    assert!(!phase_waits_for_timer_or_user(&ManagerPhase::Idle));
}

#[test]
fn startup_preserves_retryable_waiting_phases() {
    let mut prerequisite = test_empty_persistent(ManagerPhase::WaitingForValidationPrerequisite {
        oid: "a".repeat(40),
        reason: "waiting for KVM".to_owned(),
        output_path: PathBuf::from("/logs/preflight.log"),
    });
    prerequisite.integration.oid = Some("a".repeat(40));
    prerequisite.validation_attempt = 1;
    let expected = prerequisite.phase.clone();
    recover_interrupted_phase(&mut prerequisite);
    assert_eq!(prerequisite.phase, expected);

    let operation_id = "repair-wait".to_owned();
    let pending_repair = RepairRecord {
        attempt: 0,
        ..test_repair_record(&operation_id, &"a".repeat(40), RepairModel::CodexSol)
    };
    let mut inconsistent_prerequisite = prerequisite.clone();
    inconsistent_prerequisite
        .repairs
        .push(pending_repair.clone());
    recover_interrupted_phase(&mut inconsistent_prerequisite);
    assert!(matches!(
        inconsistent_prerequisite.phase,
        ManagerPhase::RepairingInChat {
            ref operation_id,
            ..
        } if operation_id == "repair-wait"
    ));

    let mut capacity = prerequisite;
    capacity.phase = ManagerPhase::WaitingForRepairCapacity {
        operation_id: operation_id.clone(),
        retry_not_before_unix_ms: 1,
        reason: "no account can run the model".to_owned(),
    };
    capacity.repairs.push(pending_repair);
    let expected = capacity.phase.clone();
    recover_interrupted_phase(&mut capacity);
    assert_eq!(capacity.phase, expected);
}

#[test]
fn validation_output_cleanup_rejects_links_and_removes_only_real_outputs() {
    let directory = TempDir::new().unwrap();
    let target = directory.path().join("target");
    std::os::unix::fs::symlink("/tmp", &target).unwrap();
    assert!(clear_validation_outputs(directory.path()).is_err());
    fs::remove_file(&target).unwrap();

    fs::create_dir_all(target.join("debug")).unwrap();
    seeddesk_atomic_file::write(target.join("debug/stale"), "stale\n").unwrap();
    fs::create_dir_all(directory.path().join(".artifacts/fault-target/cache")).unwrap();
    seeddesk_atomic_file::write(
        directory.path().join(".artifacts/fault-target/cache/stale"),
        "stale\n",
    )
    .unwrap();
    clear_validation_outputs(directory.path()).unwrap();
    assert!(!target.exists());
    assert!(!directory.path().join(".artifacts/fault-target").exists());
    assert!(directory.path().join(".artifacts").is_dir());

    fs::remove_dir(directory.path().join(".artifacts")).unwrap();
    seeddesk_atomic_file::write(directory.path().join(".artifacts"), "poison\n").unwrap();
    assert!(clear_validation_outputs(directory.path()).is_err());
}

#[test]
fn a_gate_reuses_the_build_trees_but_never_a_previous_release_executable() {
    let directory = TempDir::new().unwrap();
    let worktree = directory.path();
    let release = worktree.join("target/release");
    let fault_release = worktree.join(".artifacts/fault-target/release");
    for tree in [&release, &fault_release] {
        fs::create_dir_all(tree.join("deps")).unwrap();
        seeddesk_atomic_file::write(tree.join("deps/libretained.rlib"), "retained\n").unwrap();
        seeddesk_atomic_file::write(tree.join("seeddesk-renamed-away.d"), "dep info\n").unwrap();
        for executable in ["seeddesk-renamed-away", "Xwayland"] {
            write_executable_script(&tree.join(executable), "#!/bin/false\n", 0o755);
        }
        std::os::unix::fs::symlink("/bin/true", tree.join("seeddesk-linked")).unwrap();
    }

    assert_eq!(
        prepare_retained_build_trees(worktree).unwrap(),
        BuildTreePreparation::Reused
    );
    for tree in [&release, &fault_release] {
        assert_eq!(
            fs::read_to_string(tree.join("deps/libretained.rlib")).unwrap(),
            "retained\n"
        );
        assert!(tree.join("seeddesk-renamed-away.d").is_file());
        for gone in ["seeddesk-renamed-away", "Xwayland", "seeddesk-linked"] {
            assert!(
                fs::symlink_metadata(tree.join(gone)).is_err(),
                "{gone} survived in {}",
                tree.display()
            );
        }
    }
    assert!(Path::new("/bin/true").exists());

    // A link where a tree belongs refuses the gate rather than build through it.
    fs::remove_dir_all(worktree.join("target")).unwrap();
    std::os::unix::fs::symlink(directory.path().join(".artifacts"), worktree.join("target"))
        .unwrap();
    assert!(prepare_retained_build_trees(worktree).is_err());
    assert!(fault_release.join("deps/libretained.rlib").is_file());
}

#[test]
fn the_retained_build_trees_are_measured_as_disk_and_discarded_above_their_budget() {
    let directory = TempDir::new().unwrap();
    let worktree = directory.path();
    let deps = worktree.join("target/release/deps");
    let fault_deps = worktree.join(".artifacts/fault-target/release/deps");
    fs::create_dir_all(&deps).unwrap();
    fs::create_dir_all(&fault_deps).unwrap();
    // Bytes no filesystem can compress, so the blocks they occupy are their
    // length wherever the test runs.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let incompressible = |length: usize, state: &mut u64| {
        (0..length)
            .map(|_| {
                *state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (*state >> 56) as u8
            })
            .collect::<Vec<u8>>()
    };
    let output = deps.join("libretained.rlib");
    seeddesk_atomic_file::write(&output, incompressible(1024 * 1024, &mut state)).unwrap();
    seeddesk_atomic_file::write(
        fault_deps.join("libretained.rlib"),
        incompressible(1024 * 1024, &mut state),
    )
    .unwrap();
    let measured = disk_bytes_below(&worktree.join("target"), &mut HashSet::new()).unwrap();
    assert!(measured >= 1024 * 1024);

    // Cargo links an executable beside its output under a second name, and a
    // link to anything else is not the tree's disk.
    fs::hard_link(&output, deps.join("seeddesk-output")).unwrap();
    let outside = worktree.join("outside");
    seeddesk_atomic_file::write(&outside, incompressible(4 * 1024 * 1024, &mut state)).unwrap();
    std::os::unix::fs::symlink(&outside, deps.join("outside")).unwrap();
    let relinked = disk_bytes_below(&worktree.join("target"), &mut HashSet::new()).unwrap();
    assert!(relinked < measured + 1024 * 1024);

    // Both trees count against one budget.
    assert_eq!(
        prepare_retained_build_trees_within(worktree, 3 * 1024 * 1024).unwrap(),
        BuildTreePreparation::Reused
    );
    assert!(output.is_file());
    let BuildTreePreparation::Discarded(reason) =
        prepare_retained_build_trees_within(worktree, 1536 * 1024).unwrap()
    else {
        panic!("two MiB of build output fit a budget of one and a half");
    };
    assert!(reason.contains("over their 1 MiB budget"), "{reason}");
    assert!(!worktree.join("target").exists());
    assert!(!worktree.join(".artifacts/fault-target").exists());
    assert!(worktree.join(".artifacts").is_dir());
    assert!(outside.is_file());

    // Must cover a ~40 GiB complete build plus residue from superseded dependency versions.
    const { assert!(RETAINED_BUILD_TREE_BUDGET_BYTES >= 56 * 1024 * 1024 * 1024) };
}

/// Exposes configured asset clones read-only at their checked-out commits to every validation stage
/// via a dedicated host input, held until validation ends; missing clones are omitted and reported
/// rather than failing.
#[test]
fn a_validation_names_the_configured_clones_and_holds_them_while_it_runs() {
    use seeddesk_asset_repositories::{
        configuration::{self, Configuration, RepositoryEntry, RepositoryTrust},
        holds, host_input, HostInput, Locations, RepositoryName,
    };
    require_bwrap();
    let home = TempDir::new().unwrap();
    let locations = Locations::under_home(home.path());
    let entry = |name: &str| RepositoryEntry {
        name: RepositoryName::parse(name).unwrap(),
        url: format!("https://example.invalid/{name}.git"),
        branch: None,
        trust: RepositoryTrust::CoDev,
        approved_commit: None,
    };
    fs::create_dir_all(locations.configuration_directory()).unwrap();
    seeddesk_atomic_file::write(
        locations.configuration(),
        configuration::render(&Configuration {
            repositories: vec![entry("our-apps"), entry("not-cloned")],
        }),
    )
    .unwrap();
    let (name, clone) = init_empty_asset_clone(&locations, "our-apps");
    let commit = head_oid(&clone);
    let fixture = TestManagerFixture::builder()
        .scratch()
        .build_with(|paths, _| {
            paths.asset_repositories = Some(locations.clone());
        });

    let mut repositories = ValidationRepositories::prepare(fixture.paths(), &[]);
    assert_eq!(holds::holds(&locations, &name).unwrap().len(), 1);
    let written = fixture
        .paths()
        .validation_directory
        .join("fixture-asset-repositories.json");
    fs::create_dir_all(&fixture.paths().validation_directory).unwrap();
    repositories.write_host_input(&written).unwrap();
    assert_eq!(
        HostInput::parse(&fs::read(&written).unwrap())
            .unwrap()
            .repositories,
        [host_input::HostRepository {
            name: name.clone(),
            checkout: clone.clone(),
            base: Some(commit),
        }]
    );
    assert_eq!(
        repositories.notes(),
        ["The asset repository not-cloned has no clone yet, so this gate leaves it out."]
    );
    let command =
        validation_command_with(&fixture.shared, None, &repositories, &fixture.base_oid).unwrap();
    let arguments = command_args(&command);
    assert!(bwrap_binds(
        &arguments,
        "--ro-bind",
        &written,
        Path::new(SANDBOX_HOST_INPUT)
    ));
    assert!(bwrap_binds(&arguments, "--ro-bind", &clone, &clone));
    assert_eq!(
        command_env_value(&command, host_input::ENVIRONMENT),
        Some(OsStr::new(SANDBOX_HOST_INPUT))
    );
    drop(repositories);
    assert!(
        holds::holds(&locations, &name).unwrap().is_empty(),
        "a validation's holds end with it"
    );

    let none = ValidationRepositories::prepare(
        &ManagerPaths {
            asset_repositories: None,
            ..fixture.paths().clone()
        },
        &[],
    );
    let command = validation_command_with(&fixture.shared, None, &none, &fixture.base_oid).unwrap();
    assert!(command_env_entry(&command, host_input::ENVIRONMENT).is_none());
}

/// Because the sandbox's $HOME is empty, the manager reads the person's facts (including the
/// owner's list) and mounts them read-only for the private-terms check; without a list, facts mark
/// it absent and disable the check.
#[test]
fn a_validation_is_handed_the_private_terms_with_the_owners_list() {
    use seeddesk_workflow::private_terms::{Configuration, ENVIRONMENT, FILE, MOUNT};
    require_bwrap();
    let home = TempDir::new().unwrap();
    let config = home.path().join("configuration");
    let mut fixture = TestManagerFixture::builder()
        .scratch()
        .build_with(|paths, _| {
            paths.private_terms = Some(Configuration {
                home: home.path().to_owned(),
                config: config.clone(),
            });
        });
    let handed = |command: &Command| -> serde_json::Value {
        let arguments = command_args(command);
        let mount = arguments
            .iter()
            .position(|argument| argument == OsStr::new(MOUNT))
            .expect("the facts are mounted");
        let separator = arguments
            .iter()
            .position(|argument| argument == OsStr::new("--"))
            .unwrap();
        assert!(
            mount < separator,
            "mounted for the sandbox, not the program"
        );
        assert_eq!(arguments[mount - 2], "--ro-bind");
        assert_eq!(
            command_env_value(command, ENVIRONMENT),
            Some(Path::new(MOUNT).join(FILE).as_os_str())
        );
        serde_json::from_slice(&fs::read(Path::new(&arguments[mount - 1]).join(FILE)).unwrap())
            .unwrap()
    };

    let facts = handed(&default_validation_command(&fixture.shared, &fixture.base_oid).unwrap());
    assert_eq!(facts["list"], serde_json::json!("absent"));

    let list = serde_json::json!({"schema": 1, "terms": [
        {"terms": ["/srv/vault"], "reason": "The owner's storage."}]});
    fs::create_dir_all(config.join("seeddesk")).unwrap();
    seeddesk_atomic_file::write(
        config.join("seeddesk/private-terms.json"),
        serde_json::to_vec(&list).unwrap(),
    )
    .unwrap();
    let facts = handed(&default_validation_command(&fixture.shared, &fixture.base_oid).unwrap());
    assert_eq!(facts["list"], serde_json::json!("read"));
    assert_eq!(facts["hand_list"], list);
    assert_eq!(
        facts["list_path"],
        serde_json::json!(config.join("seeddesk/private-terms.json"))
    );

    fixture.shared.paths.private_terms = None;
    let command = default_validation_command(&fixture.shared, &fixture.base_oid).unwrap();
    assert!(command_env_entry(&command, ENVIRONMENT).is_none());
}

#[test]
fn integration_validation_declares_its_exact_git_scope_base() {
    require_bwrap();
    let fixture = TestManagerFixture::builder()
        .scratch()
        .build_with(|paths, _| {
            fs::create_dir_all(paths.scratch_worktree.join("tests/vm/cache")).unwrap();
            fs::create_dir_all(paths.repository_root.join("tests/vm/cache")).unwrap();
            seeddesk_atomic_file::write(
                paths
                    .shared_state_directory
                    .join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME),
                br#"{"schema":1,"read_only_mounts":[],"vm_slot_count":11,"gate_slot_count":3,"cpu_target_percent":65}"#,
            )
            .unwrap();
        });
    let vm_lock = ensure_vm_acceptance_lock(fixture.paths()).unwrap();
    let repositories = ValidationRepositories::prepare(fixture.paths(), &[]);
    let command = validation_command_with(
        &fixture.shared,
        Some(&vm_lock),
        &repositories,
        &fixture.base_oid,
    )
    .unwrap();
    assert_eq!(
        command_env_value(&command, "SEEDDESK_GATE_BASE_OID"),
        Some(OsStr::new(&fixture.base_oid))
    );
    let repair_scope = command_env_value(&command, QUALIFICATION_REPAIRS_ENV).unwrap();
    let repair_scope: serde_json::Value =
        serde_json::from_str(repair_scope.to_str().unwrap()).unwrap();
    assert_eq!(repair_scope["base"], fixture.base_oid);
    assert_eq!(repair_scope["head"], fixture.base_oid);
    assert_eq!(repair_scope["repairs"], serde_json::json!([]));
    // The scheduler reads the CPU target from Mutator Settings itself; the
    // capacities it replaced are not declared either.
    for retired in [
        "SEEDDESK_TEST_WORKER_CPU_TARGET",
        "SEEDDESK_VM_ACCEPTANCE_SLOTS",
        "SEEDDESK_GATE_SLOTS",
        "SEEDDESK_GATE_FAILURE_POLICY",
    ] {
        assert!(
            command_env_value(&command, retired).is_none(),
            "{retired} is no longer declared"
        );
    }
    // The shared proof store exists before it is bound in, read-only, while the
    // tree-check cache is bound writable, and the gate is told where both are.
    let shared_state = fixture.paths().git_common_directory.join("seeddesk");
    let proof_store = shared_state.join(seeddesk_core::gate_history::PROOF_STORE_DIRECTORY_NAME);
    assert!(proof_store.is_dir());
    assert_eq!(
        command_env_value(&command, seeddesk_core::gate_history::PROOF_STORE_ENV),
        Some(proof_store.as_os_str())
    );
    let tree_check_cache =
        shared_state.join(seeddesk_core::gate_history::TREE_CHECK_CACHE_DIRECTORY_NAME);
    assert!(tree_check_cache.is_dir());
    assert_eq!(
        command_env_value(&command, seeddesk_core::gate_history::TREE_CHECK_CACHE_ENV),
        Some(tree_check_cache.as_os_str())
    );
    let arguments = command_args(&command);
    assert!(bwrap_binds(
        &arguments,
        "--ro-bind",
        &proof_store,
        &proof_store
    ));
    assert!(bwrap_binds(
        &arguments,
        "--bind",
        &tree_check_cache,
        &tree_check_cache
    ));
    let shared_hidden = arguments
        .windows(2)
        .position(|pair| pair[0] == OsStr::new("--tmpfs") && pair[1] == shared_state.as_os_str())
        .expect("the shared state folder is hidden");
    let component_store =
        shared_state.join(seeddesk_core::gate_history::COMPONENT_STORE_DIRECTORY_NAME);
    let component_bound =
        bwrap_bind_position(&arguments, "--bind", &component_store, &component_store)
            .expect("the component store is bound writable");
    let toolchain = selected_toolchain(fixture.paths()).unwrap();
    let toolchain_bound =
        bwrap_bind_position(&arguments, "--ro-bind", &toolchain.root, &toolchain.root)
            .expect("the protected toolchain is bound read-only");
    assert!(
        shared_hidden < component_bound,
        "the shared state mask precedes the component store bind: {arguments:?}"
    );
    assert!(
        shared_hidden < toolchain_bound,
        "the shared state mask precedes the protected toolchain bind: {arguments:?}"
    );
    assert_eq!(
        command_env_value(
            &command,
            seeddesk_core::gate_priority::BACKGROUND_WORK_MINIMUM_NICE_ENV
        ),
        Some(OsStr::new("10"))
    );
    // Landings unblock waiting chats, so the scheduler puts their jobs in the merge-manager class
    // ahead of chats; the gate reads this and the shared-state path from the cleared sandbox env,
    // without creating legacy scheduler state.
    assert_eq!(
        command_env_value(&command, GATE_LANDING_ENV),
        Some(OsStr::new("1"))
    );
    assert_eq!(
        command_env_value(&command, SHARED_STATE_ENV),
        Some(shared_state.as_os_str())
    );
    // The old scheduler's file and its job history are neither made by the
    // launcher nor bound into the gate's sandbox.
    for old in [
        shared_state.join("acceptance-gate.lock"),
        shared_state.join("job-history"),
    ] {
        assert!(!old.exists(), "{} is made", old.display());
        assert!(
            !arguments
                .iter()
                .any(|argument| Path::new(argument).starts_with(&old)),
            "{} is bound",
            old.display()
        );
    }
    assert!(command_env_entry(&command, "SEEDDESK_VALIDATION_GATE_LOCK").is_none());
}

/// A Markdown file can name Test Jobs as well as any other file, so a
/// Markdown-only candidate is gated like every other one; its gate simply
/// finds nothing pending when no changed file names a job.
#[test]
fn markdown_only_integration_starts_a_validation_like_any_other() {
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();
    let mut fixture = builder
        .validation_dir()
        .scratch()
        .build_with(|paths, persistent| {
            let integration_oid = commit_path(
                &paths.scratch_worktree,
                "docs/ONLY.md",
                "documentation\n",
                "documentation only",
            );
            let Eligibility::Eligible(classified) = classify_range(
                &persistent.repository_root,
                &base_oid,
                &integration_oid,
                "Markdown-only test range",
            )
            .expect("classify Markdown-only manager range") else {
                panic!("a Markdown-only range is eligible");
            };
            assert_eq!(classified.class, RangeClass::DocumentationOnly);
            assert_eq!(
                repository_apps::classify_preview(
                    &paths.scratch_worktree,
                    &classified.changed_paths
                )
                .unwrap(),
                PreviewScope::Documentation
            );
            persistent.integration.oid = Some(integration_oid.clone());
            let mut proposal = test_integrated_proposal(
                "documentation",
                &persistent.repository_root,
                &base_oid,
                &integration_oid,
                &integration_oid,
            );
            proposal.hot_reloadable = false;
            proposal.documentation_only = true;
            persistent.proposals.push(proposal);
        });
    fixture.shared.validation_command.program = PathBuf::from("/does/not/exist");
    fixture.shared.validation_command.prerequisite_program = PathBuf::from("/also/does/not/exist");

    validate_if_needed(&fixture.shared)
        .unwrap_or_else(|error| panic!("a Markdown-only validation could not start: {error:#}"));
    let state = fixture.state();
    assert_eq!(
        state.persistent.integration.validated_oid, None,
        "nothing is accepted without its gate"
    );
    assert_eq!(state.persistent.validation_attempt, 1);
    assert!(state
        .events
        .iter()
        .any(|event| matches!(event.kind, ManagerEventKind::ValidationStarted { .. })));
}

#[test]
fn disk_exhaustion_in_a_validation_child_waits_for_the_host_without_a_failed_check() {
    let (fixture, oid) = running_gate_stage_fixture();
    let output = fixture.paths().validation_directory.join("host-disk.log");
    let error = run_fixture_validation_stage(
        &fixture,
        &oid,
        Path::new("/bin/sh"),
        &[
            "-c".into(),
            "printf 'SeedDesk host unusable: fixture disk exhausted\n' >&2; exit 78".into(),
        ],
        &output,
        "disk fixture",
    )
    .err()
    .expect("disk refusal is not a candidate verdict");
    assert!(
        seeddesk_workflow::gate_checkpoint::is_storage_error(&error),
        "{error:#}"
    );
    assert!(
        error.to_string().contains("fixture disk exhausted"),
        "{error:#}"
    );
    wait_for_validation_prerequisite(&fixture.shared, &oid, 1, &output, error.to_string()).unwrap();
    let state = fixture.state();
    assert_eq!(state.persistent.validation_failures_since_merge, 0);
    assert!(seeddesk_workflow::check_history::read_records(
        &fixture.paths().shared_state_directory
    )
    .unwrap()
    .is_empty());
    assert!(!state
        .persistent
        .integration
        .validation
        .as_ref()
        .is_some_and(|record| record.success == Some(false)));
}

/// Application files can name VM jobs, so every integration validation gets VM prerequisites;
/// preview classification only decides what to hand over for landing from changed paths over the
/// exact integration range.
#[test]
fn every_integration_validation_can_run_a_vm_job_and_hands_over_its_preview() {
    require_bwrap();
    let fixture = TestManagerFixture::builder()
        .scratch()
        .build_with(|paths, _| {
            fs::create_dir_all(paths.scratch_worktree.join("tests/vm/cache")).unwrap();
            fs::create_dir_all(paths.repository_root.join("tests/vm/cache")).unwrap();
        });
    let scratch = fixture.scratch().to_path_buf();
    let preview = || {
        let head = fixture.scratch_head();
        let Eligibility::Eligible(classified) =
            classify_range(fixture.repo(), &fixture.base_oid, &head, "integration").unwrap()
        else {
            panic!("the integration range is eligible");
        };
        repository_apps::classify_preview(&scratch, &classified.changed_paths).unwrap()
    };
    for path in ["apps/first-app/src/main.rs", "apps/second-app/Cargo.lock"] {
        fs::create_dir_all(scratch.join(path).parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(scratch.join(path), "// integrated app change\n").unwrap();
    }
    commit_all(&scratch, "app change");
    let apps = preview();
    assert_eq!(
        apps,
        PreviewScope::registry(["first-app".to_owned(), "second-app".to_owned()]).unwrap()
    );
    // A chat's Try takes the changed applications alone, but a landing keeps
    // the complete runtime Restart and run-fast install, so the manager's
    // gate hands that over.
    assert_eq!(apps.hand_over(), "apps first-app second-app");
    assert_eq!(apps.landing_hand_over(), "runtime");

    for (path, message) in [
        ("crates/seeddesk-desktop/src/main.rs", "desktop change"),
        ("crates/seeddesk-mutator/src/main.rs", "Mutator change"),
        ("Cargo.lock", "root change"),
    ] {
        commit_path(&scratch, path, "// integrated change\n", message);
        let bundle = preview();
        assert_eq!(bundle, PreviewScope::Bundle, "{message}");
        assert_eq!(bundle.landing_hand_over(), "runtime");
    }

    let vm_lock = ensure_vm_acceptance_lock(fixture.paths()).unwrap();
    let repositories = ValidationRepositories::prepare(fixture.paths(), &[]);
    let command = validation_command_with(
        &fixture.shared,
        Some(&vm_lock),
        &repositories,
        &fixture.base_oid,
    )
    .unwrap();
    for variable in [
        VALIDATION_VM_CACHE_ENV,
        VALIDATION_VM_LOCK_ENV,
        VALIDATION_REQUIRE_FREE_VM_SLOT_ENV,
    ] {
        assert!(
            command_env_value(&command, variable).is_some(),
            "every validation is given {variable}"
        );
    }

    // No route is published any more: what a person reads is how far the job
    // gate has got through its jobs, and a restored phase says the same.
    let phase = ManagerPhase::Validating {
        oid: fixture.scratch_head(),
        attempt: 1,
        started_unix_ms: 1,
        output_path: fixture.paths().validation_directory.join("jobs.log"),
        failures_since_merge: 0,
    };
    fixture.shared.set_phase(phase.clone()).unwrap();
    let restored = load_or_initialize_state(fixture.paths()).unwrap();
    assert_eq!(restored.phase, phase);
}

#[test]
fn validation_retries_continue_after_more_terminal_records_than_memory_capacity() {
    let builder = TestManagerFixture::builder();
    let failing_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"still failing\"); }\n",
        "failing integration",
    );
    let fixture = builder
        .git_state("unbounded-retry-state")
        .validation_dir()
        .integration_oid(Some(failing_oid.clone()))
        .with_proposal(|repo, base_oid| {
            test_integrated_proposal(
                "unbounded-owner",
                repo,
                base_oid,
                &failing_oid,
                &failing_oid,
            )
        })
        .build_with(|paths, persistent| {
            for index in 0..(MAX_REPAIR_RECORDS + 9) {
                let oid = format!("{index:040x}");
                persistent.repairs.push(RepairRecord {
                    proposal_id: Some("unbounded-owner".to_owned()),
                    resulting_oid: Some(format!("{:040x}", index + 1)),
                    status: RepairStatus::Approved,
                    attempt: u32::try_from(index).unwrap_or(u32::MAX),
                    created_unix_ms: u64::try_from(index).unwrap(),
                    ..test_repair_record(
                        &format!("historical-validation-{index}"),
                        &oid,
                        RepairModel::CodexSol,
                    )
                });
            }
            let validation_log = paths.validation_directory.join("latest-failure.log");
            seeddesk_atomic_file::write(&validation_log, "authoritative failure\n").unwrap();
        });

    register_validation_failure(&fixture.shared, &failing_oid).unwrap();

    let state = fixture.state();
    assert!(state.persistent.repairs.len() <= MAX_REPAIR_RECORDS);
    assert_eq!(
        state
            .persistent
            .repairs
            .iter()
            .filter(|repair| {
                repair.status == RepairStatus::AwaitingEdits && repair.before_oid == failing_oid
            })
            .count(),
        1
    );
    assert!(matches!(
        state.persistent.phase,
        ManagerPhase::RepairingInChat { .. }
    ));
    assert!(fixture.paths().archive_path.is_file());
}

/// Stopping is a decision about one exact run. It is accepted whether or not
/// anything waits behind that run, and says which of the two it will do.
#[test]
fn stopping_the_gate_needs_the_exact_run() {
    let (fixture, integration_oid, _) = running_gate_fixture(2);
    let commit_oid = fixture.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"queued behind a gate\"); }\n",
        "queued proposal",
    );

    let (_, _, restart) = cancel_validation(&fixture.shared, &integration_oid, 2).unwrap();
    assert!(
        restart.contains("starts over"),
        "with nothing queued a stop starts the same run over: {restart}"
    );
    assert_eq!(
        fixture.state().cancel_validation,
        Some(ValidationRun {
            oid: integration_oid.clone(),
            attempt: 2,
        })
    );
    fixture.state().cancel_validation = None;

    fixture.state().persistent.proposals.push(test_proposal(
        "queued-proposal",
        fixture.repo(),
        &fixture.base_oid,
        &commit_oid,
        ProposalStatus::Queued,
    ));

    let other_oid = "c".repeat(40);
    for (oid, attempt) in [(integration_oid.as_str(), 1), (other_oid.as_str(), 2)] {
        let mismatch = cancel_validation(&fixture.shared, oid, attempt).unwrap_err();
        assert!(
            format!("{mismatch:#}").contains("is building and testing"),
            "a request naming another run must be refused: {mismatch:#}"
        );
    }
    assert!(fixture.state().cancel_validation.is_none());

    let (_, _, merge_first) = cancel_validation(&fixture.shared, &integration_oid, 2).unwrap();
    assert!(
        merge_first.contains("queued proposals merge first"),
        "with work queued a stop merges it before starting over: {merge_first}"
    );
    assert_eq!(
        fixture.state().cancel_validation,
        Some(ValidationRun {
            oid: integration_oid.clone(),
            attempt: 2,
        })
    );

    fixture.state().cancel_validation = None;
    fixture.shared.set_phase(ManagerPhase::Idle).unwrap();
    let idle = cancel_validation(&fixture.shared, &integration_oid, 2).unwrap_err();
    assert!(
        format!("{idle:#}").contains("not building and testing"),
        "a manager running no gate has nothing to stop: {idle:#}"
    );
}

/// A stopped run learned nothing about the candidate, so it must leave no
/// verdict behind and must hand the reconciler back to the queue.
#[test]
fn a_stopped_gate_settles_without_a_verdict() {
    let (fixture, integration_oid, output_path) = running_gate_fixture(3);
    fixture.state().cancel_validation = Some(ValidationRun {
        oid: integration_oid.clone(),
        attempt: 3,
    });

    finish_stopped_validation(&fixture.shared, &integration_oid, 3, &output_path).unwrap();

    let state = fixture.state();
    assert_eq!(state.persistent.phase, ManagerPhase::Idle);
    assert!(
        state.persistent.integration.validated_oid.is_none(),
        "a stopped run must never leave the candidate looking tested"
    );
    assert!(
        state.events.iter().any(|event| matches!(
            &event.kind,
            ManagerEventKind::ValidationCancelled { oid, attempt, .. }
                if oid == &integration_oid && *attempt == 3
        )),
        "the stop belongs in the history a person reads"
    );
    assert!(
        !state
            .events
            .iter()
            .any(|event| matches!(&event.kind, ManagerEventKind::ValidationFinished { .. })),
        "a stop must never be recorded as a verdict about the candidate"
    );
    assert!(fs::read_to_string(&output_path)
        .unwrap()
        .contains("reached no verdict"));
}

/// A stop with nothing queued is a restart: the reconciler's next gate is
/// the same commit again, as a new attempt, rather than nothing at all.
#[test]
fn a_stop_with_nothing_queued_builds_and_tests_the_same_commit_again() {
    let (fixture, integration_oid) = integrated_desktop_scratch_fixture("only-proposal");
    let output_path = fixture
        .paths()
        .validation_directory
        .join(format!("{integration_oid}-2.log"));
    set_active_validation(
        &mut fixture.state().persistent,
        &integration_oid,
        2,
        unix_millis(),
        output_path.clone(),
    );

    cancel_validation(&fixture.shared, &integration_oid, 2).unwrap();
    finish_stopped_validation(&fixture.shared, &integration_oid, 2, &output_path).unwrap();

    // Stand a file where the shared VM cache directory belongs, so the new
    // attempt stops at its first prerequisite instead of starting a gate.
    let cache = fixture.repo().join("tests/vm/cache");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&cache, "not a directory\n").unwrap();

    validate_if_needed(&fixture.shared)
        .unwrap_or_else(|error| panic!("the restarted run could not begin: {error:#}"));

    let state = fixture.state();
    assert_eq!(state.persistent.validation_attempt, 3);
    assert!(
        state.events.iter().any(|event| matches!(
            &event.kind,
            ManagerEventKind::ValidationStarted { oid, attempt, .. }
                if oid == &integration_oid && *attempt == 3
        )),
        "the stopped commit must be built and tested again as the next attempt"
    );
    assert!(
        state.persistent.integration.validated_oid.is_none(),
        "starting over must not count as having passed"
    );
    assert!(matches!(
        &state.persistent.phase,
        ManagerPhase::WaitingForValidationPrerequisite { oid, .. } if oid == &integration_oid
    ));
}

#[test]
fn validation_waits_for_prerequisite_when_background_work_is_unavailable() {
    struct RestoreStatus;
    impl Drop for RestoreStatus {
        fn drop(&mut self) {
            TEST_BACKGROUND_WORK_STATUS_PATH.with(|slot| *slot.borrow_mut() = None);
        }
    }

    let (fixture, integration_oid) = integrated_desktop_scratch_fixture("waiting-on-background");

    let runtime_dir = TempDir::new().unwrap();
    let status_path = seeddesk_core::resource_control::write_background_work_status(
        runtime_dir.path(),
        &seeddesk_core::resource_control::BackgroundWorkState::Unavailable(
            seeddesk_core::resource_control::BackgroundWorkUnavailable::new(
                "cpuset.cpus.effective mismatch",
            ),
        ),
    )
    .unwrap();
    TEST_BACKGROUND_WORK_STATUS_PATH.with(|slot| *slot.borrow_mut() = Some(status_path));
    let _restore = RestoreStatus;

    let progress = validate_if_needed(&fixture.shared).unwrap();
    assert!(matches!(progress, ValidationProgress::Waiting));
    {
        let state = fixture.state();
        match &state.persistent.phase {
            ManagerPhase::WaitingForValidationPrerequisite { oid, reason, .. } => {
                assert_eq!(oid, &integration_oid);
                assert!(
                    reason.contains("background work protection is unavailable"),
                    "{reason}"
                );
                assert!(
                    reason.contains("cpuset.cpus.effective mismatch"),
                    "{reason}"
                );
                assert!(reason.contains("Retry"), "{reason}");
            }
            other => panic!("expected WaitingForValidationPrerequisite, got {other:?}"),
        }
        assert_eq!(
            state
                .persistent
                .integration
                .validation
                .as_ref()
                .and_then(|record| record.success),
            None,
            "refusal while unavailable must not mark candidate failed"
        );
    }

    let err = default_validation_command(&fixture.shared, &fixture.base_oid).unwrap_err();
    assert!(
        format!("{err:#}").contains("background work protection is unavailable"),
        "{err:#}"
    );

    seeddesk_core::resource_control::write_background_work_status(
        runtime_dir.path(),
        &seeddesk_core::resource_control::BackgroundWorkState::Available(
            seeddesk_core::resource_control::BackgroundWorkControl::available_for_test(),
        ),
    )
    .unwrap();
    default_validation_command(&fixture.shared, &fixture.base_oid)
        .expect("validation command builds once background work is available");
}

/// A stop must reach the gate it names and nothing else: the probes,
/// repair agents, and Git commands the manager also supervises name no
/// run at all, and a gate of another attempt is another run.
#[test]
fn a_stop_ends_the_run_it_names_and_no_other_child() {
    let (fixture, integration_oid, _) = running_gate_fixture(4);
    let run = ValidationRun {
        oid: integration_oid,
        attempt: 4,
    };
    fixture.state().cancel_validation = Some(run.clone());

    let mut named = long_lived_test_child();
    let stopped =
        wait_for_child_deadline(&fixture.shared, &mut named, None, "test gate", Some(&run))
            .unwrap();
    assert!(stopped.cancelled);
    assert!(!stopped.timed_out && !stopped.shutdown);

    let successor = ValidationRun {
        oid: run.oid.clone(),
        attempt: run.attempt + 1,
    };
    for named_run in [None, Some(&successor)] {
        let mut other = long_lived_test_child();
        // Patience already spent: a child the stop does not name runs until
        // its own deadline, which ends it on the first look.
        let survived = wait_for_child(
            &fixture.shared,
            &mut other,
            Patience {
                budget: Duration::ZERO,
                ..VALIDATION_FIXTURE
            },
            "test child",
            named_run,
        )
        .unwrap();
        assert!(
            survived.timed_out && !survived.cancelled,
            "only the run the request named may be stopped"
        );
    }
}

#[test]
fn flake_gate_without_an_overall_deadline_still_obeys_exact_attempt_cancellation() {
    let (fixture, integration_oid, _) = running_gate_fixture(6);
    let run = ValidationRun {
        oid: integration_oid,
        attempt: 6,
    };
    fixture.state().cancel_validation = Some(run.clone());
    let mut child = long_lived_test_child();
    let stopped =
        wait_for_child_deadline(&fixture.shared, &mut child, None, "Flake Gate", Some(&run))
            .unwrap();
    assert!(stopped.cancelled && !stopped.timed_out && !stopped.shutdown);
}

/// Mounts the shared runtime component store writable and passes its path so component jobs reuse
/// outputs built by any checkout and persist outputs from passing jobs.
#[test]
fn integration_validation_is_shown_the_runtime_component_store_writable() {
    require_bwrap();
    let fixture = TestManagerFixture::builder().scratch().build();
    let command = default_validation_command(&fixture.shared, &fixture.base_oid).unwrap();
    let store = fixture
        .paths()
        .git_common_directory
        .join("seeddesk")
        .join(seeddesk_core::gate_history::COMPONENT_STORE_DIRECTORY_NAME);
    assert!(store.is_dir(), "the store is created before it is bound");
    assert_eq!(
        command_env_value(&command, seeddesk_core::gate_history::COMPONENT_STORE_ENV),
        Some(store.as_os_str())
    );
    let arguments = command_args(&command);
    assert!(bwrap_binds(&arguments, "--bind", &store, &store));
}

/// Reaches SDScheduler at `<shared>/sdscheduler/socket` via `<shared>/sdscheduler/sandbox` (or
/// `<shared>/sdscheduler` fallback with admin masked) after shared-state/admin masks, without
/// binding the socket file itself.
#[test]
fn integration_validation_reaches_the_gate_runner_service_through_its_socket_alone() {
    use seeddesk_workflow::sdscheduler_ipc::{
        repo_admin_socket_path, repo_sandbox_socket_path, repo_socket_path, state_dir,
    };
    require_bwrap();
    let fixture = TestManagerFixture::builder().scratch().build();
    let shared = &fixture.paths().shared_state_directory;
    let socket = repo_socket_path(shared);
    let sandbox_socket = repo_sandbox_socket_path(shared);
    let sandbox_dir = sandbox_socket.parent().unwrap().to_path_buf();
    let state = state_dir(shared);
    let admin_dir = repo_admin_socket_path(shared)
        .parent()
        .unwrap()
        .to_path_buf();
    fs::create_dir_all(&state).unwrap();

    let command = || default_validation_command(&fixture.shared, &fixture.base_oid).unwrap();
    let tmpfs_position = |arguments: &[OsString], path: &Path| {
        arguments
            .windows(2)
            .position(|pair| pair[0] == OsStr::new("--tmpfs") && pair[1] == path.as_os_str())
    };
    let has_bind_from = |arguments: &[OsString], source: &Path| {
        arguments.windows(2).any(|pair| {
            matches!(
                pair[0].to_str(),
                Some("--bind" | "--ro-bind" | "--bind-try" | "--ro-bind-try")
            ) && pair[1] == source.as_os_str()
        })
    };
    let assert_common = |case: &str, cmd: &Command| -> (Vec<OsString>, usize, usize) {
        assert_eq!(
            command_env_entry(cmd, SDSCHEDULER_SOCKET_ENV),
            Some(Some(socket.as_os_str())),
            "{case}: SDSCHEDULER_SOCKET names the main socket path"
        );
        let arguments = command_args(cmd);
        assert!(
            !arguments.iter().any(|arg| arg == socket.as_os_str()),
            "{case}: the socket file itself is never bound: {arguments:?}"
        );
        let shared_mask = tmpfs_position(&arguments, shared)
            .unwrap_or_else(|| panic!("{case}: missing shared-state mask: {arguments:?}"));
        let admin_mask = tmpfs_position(&arguments, &admin_dir)
            .unwrap_or_else(|| panic!("{case}: missing admin mask: {arguments:?}"));
        (arguments, shared_mask, admin_mask)
    };
    let assert_normal = |case: &str| {
        let cmd = command();
        let (arguments, shared_mask, admin_mask) = assert_common(case, &cmd);
        let bind_positions: Vec<usize> = arguments
            .windows(3)
            .enumerate()
            .filter_map(|(index, triple)| {
                (triple[0] == OsStr::new("--ro-bind")
                    && triple[1] == sandbox_dir.as_os_str()
                    && triple[2] == state.as_os_str())
                .then_some(index)
            })
            .collect();
        assert_eq!(
            bind_positions.len(),
            1,
            "{case}: sandbox folder must be bound once at sdscheduler state path: {arguments:?}"
        );
        let sandbox_bind = bind_positions[0];
        assert!(
            shared_mask < admin_mask && admin_mask < sandbox_bind,
            "{case}: sandbox folder bind must follow shared-state and admin masks: {arguments:?}"
        );
        assert!(
            !has_bind_from(&arguments, &state),
            "{case}: sdscheduler state folder must never be a bind source: {arguments:?}"
        );
    };
    let assert_fallback = |case: &str| {
        let cmd = command();
        let (arguments, shared_mask, admin_mask) = assert_common(case, &cmd);
        let state_bind = bwrap_bind_position(&arguments, "--ro-bind", &state, &state)
            .unwrap_or_else(|| panic!("{case}: missing state folder ro-bind: {arguments:?}"));
        assert!(
            shared_mask < state_bind && state_bind < admin_mask,
            "{case}: state folder bind must sit between shared-state and admin masks: {arguments:?}"
        );
        assert!(
            !arguments.iter().any(|arg| arg == sandbox_dir.as_os_str()),
            "{case}: sandbox folder must not be bound in fallback mode: {arguments:?}"
        );
    };

    assert_normal("no service");

    seeddesk_atomic_file::write(&socket, "").unwrap();
    assert_normal("regular file in socket place");
    fs::remove_file(&socket).unwrap();

    let _service = seeddesk_core::unix_socket::bind(&socket).unwrap();
    fs::create_dir_all(&sandbox_dir).unwrap();
    fs::hard_link(&socket, &sandbox_socket).unwrap();
    assert_normal("listener hard-linked to sandbox socket");

    fs::remove_file(&sandbox_socket).unwrap();
    assert_fallback("listener without sandbox socket");

    let _other = seeddesk_core::unix_socket::bind(&sandbox_socket).unwrap();
    assert_fallback("sandbox socket points to another listener");
}

#[test]
fn make_preserves_the_final_host_verdict_and_mixed_failures_stay_candidate_failures() {
    let (fixture, oid) = running_gate_stage_fixture();
    for (name, script, host) in [
        ("local", "printf 'FAILED: tests-device could not run here: capability fixture-device is broken. Other jobs continue.\\nSeedDesk host unusable: tests-device: capability fixture-device is broken\\n'; exit 78", true),
        ("mixed", "printf 'FAILED: tests-device could not run here: capability fixture-device is broken. Other jobs continue.\\nFAILED: candidate failed\\n'; exit 1", false),
    ] {
        let makefile = fixture.scratch().join(format!("{name}.make"));
        let output = fixture.paths().validation_directory.join(format!("{name}.log"));
        seeddesk_atomic_file::write(&makefile, format!("check:\n\t@/bin/sh -c '{}'\n", script.replace('\'', "'\"'\"'"))).unwrap();
        let result = run_fixture_validation_stage(
            &fixture,
            &oid,
            Path::new("/usr/bin/make"),
            &["-f".into(), makefile.into_os_string(), "check".into()],
            &output,
            "host verdict fixture",
        );
        if host {
            let error = result.err().unwrap_or_else(|| panic!("host verdict must wait for its condition: {}", fs::read_to_string(&output).unwrap()));
            assert!(seeddesk_workflow::gate_checkpoint::is_storage_error(&error), "{error:#}");
            assert!(error.to_string().contains("fixture-device is broken"), "{error:#}");
            assert!(!error.to_string().contains("disk space"), "{error:#}");
        } else {
            let exit = result.unwrap();
            assert_eq!(exit.status.code(), Some(2), "make wraps candidate failure");
        }
    }
}

#[test]
fn an_account_controller_probe_below_the_masked_home_stays_reachable() {
    let fixture = TestManagerFixture::builder().scratch().build();
    let runtime_home = tempfile::tempdir().unwrap();
    let (_layout, _runtime) = fixture_account_runtime(runtime_home.path());
    // The installed account controller's place below the home the sandbox
    // replaces; only its path is used here.
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    let probe = home.join(".local/share/seeddesk/runtime/artifact/seeddeskctl");
    let command = configured_validation_command(
        &fixture.shared,
        None,
        &ValidationRepositories::prepare(fixture.paths(), &[]),
        &fixture.base_oid,
        &probe,
        &[OsString::from("preflight"), OsString::from("test")],
    )
    .unwrap();
    let arguments = command_args(&command);
    let relocated = home.join(VALIDATION_PROGRAM_DIRECTORY).join("seeddeskctl");
    let home_mask = arguments
        .windows(2)
        .position(|window| window[0] == "--tmpfs" && window[1] == home.as_os_str())
        .expect("the validation sandbox masks the home");
    let last_remount = arguments
        .iter()
        .rposition(|argument| argument == "--remount-ro")
        .expect("the account runtime is masked read-only");
    let probe_bind = bwrap_bind_position(&arguments, "--ro-bind", &probe, &relocated)
        .expect("the probe executable is bound read-only into the writable home tmpfs");
    let separator = arguments
        .iter()
        .position(|argument| argument == "--")
        .expect("bwrap separates its options from the program");
    assert!(home_mask < probe_bind, "the bind must follow the home mask");
    assert!(
        last_remount < probe_bind,
        "the bind must follow every runtime mask"
    );
    assert!(probe_bind < separator, "the bind is a sandbox option");
    assert_eq!(arguments[separator + 1], relocated.as_os_str());
}

/// Starts a real sandbox over a fixture home with a stand-in controller because checking bwrap arg
/// order alone misses bind destinations under a read-only runtime mask that fail before exec.
#[test]
fn the_relocated_probe_starts_below_the_read_only_runtime_mask() {
    require_bwrap();
    let (_repository, _base_oid, paths) = scratch_paths_fixture();
    // Below /tmp, which the sandbox replaces with a writable tmpfs as it
    // replaces the real home.
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let (layout, _runtime) = fixture_account_runtime(home.path());
    let probe = layout.resolve(seeddesk_core::locations::TRUSTED_CONTROLLER_PATH);
    assert!(probe.starts_with(layout.private_root()));
    write_executable_script(
        &probe,
        "#!/bin/sh\n[ \"$1 $2\" = 'preflight test' ] || exit 2\necho probe-ran\n",
        0o755,
    );
    let proofs = ensure_proof_store(&paths).unwrap();
    let mut command = Command::new(BWRAP_PATH);
    configure_validation_sandbox_filesystem(&mut command, &paths, None, &proofs, None).unwrap();
    assert!(
        command
            .get_args()
            .any(|argument| argument == "--remount-ro"),
        "the fixture runtime is masked read-only"
    );
    let program = bind_validation_program(&mut command, &probe, home.path()).unwrap();
    command
        .arg("--")
        .arg(&program)
        .args(["preflight", "test"])
        .stdin(Stdio::null());
    let mut last = None;
    let stdout = retry_bwrap_namespace(|| {
        let output = command.output().unwrap();
        if output.status.success() {
            Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            last = Some(output);
            None
        }
    });
    match stdout {
        Some(text) => assert_eq!(text, "probe-ran"),
        None => {
            let output = last.unwrap();
            panic!(
                "the probe never started in the validation sandbox: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn a_program_outside_the_masked_home_runs_from_its_own_path() {
    let mut command = Command::new("/bin/true");
    let home = Path::new("/home/fixture");
    assert_eq!(
        bind_validation_program(&mut command, Path::new("/usr/bin/make"), home).unwrap(),
        Path::new("/usr/bin/make")
    );
    assert_eq!(
        bind_validation_program(&mut command, Path::new("make"), home).unwrap(),
        Path::new("make")
    );
    assert_eq!(command.get_args().count(), 0, "nothing is bound for them");
}

#[test]
fn authoritative_gate_without_a_deadline_still_obeys_shutdown() {
    let (fixture, _oid, _) = running_gate_fixture(6);
    fixture.shared.request_shutdown().unwrap();
    let mut child = long_lived_test_child();
    let stopped =
        wait_for_child_deadline(&fixture.shared, &mut child, None, "validation gate", None)
            .unwrap();
    assert!(stopped.shutdown && !stopped.cancelled && !stopped.timed_out);
}
