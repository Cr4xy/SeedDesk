//! Deterministic unit tests for Merge Manager dependency approval holds,
//! 60 s re-checks, Approve/Decline actions, asset-repository ordering, and
//! restart recovery.

use super::*;
use seeddesk_asset_repositories::{
    configuration::{self, Configuration, RepositoryEntry, RepositoryTrust},
    Locations, RepositoryName,
};
use std::sync::atomic::AtomicUsize;

fn young_release(name: &str, version: &str, sha: &str, listed: bool) -> DependencyApprovalRelease {
    DependencyApprovalRelease {
        kind: DependencyApprovalKind::YoungRelease,
        ecosystem: "crates.io".to_owned(),
        name: name.to_owned(),
        version: version.to_owned(),
        sha256: sha.to_owned(),
        reason: format!("Approved young release {name} {version}."),
        eligible_date: Some("2027-01-01".to_owned()),
        listed,
        criteria: Vec::new(),
    }
}

fn unestablished_crate(
    name: &str,
    version: &str,
    sha: &str,
    listed: bool,
) -> DependencyApprovalRelease {
    DependencyApprovalRelease {
        kind: DependencyApprovalKind::UnestablishedCrate,
        ecosystem: "crates.io".to_owned(),
        name: name.to_owned(),
        version: version.to_owned(),
        sha256: sha.to_owned(),
        reason: format!("Not established on crates.io: {name} {version}."),
        eligible_date: None,
        listed,
        criteria: if listed {
            vec!["safe-to-run".to_owned()]
        } else {
            Vec::new()
        },
    }
}

fn sample_young_release() -> DependencyApprovalRelease {
    young_release("pin-project-lite", "0.2.19", &"a".repeat(64), true)
}

fn judge_output(releases: Vec<DependencyApprovalRelease>) -> JudgeOutput {
    JudgeOutput {
        schema: 1,
        releases,
        refusals: Vec::new(),
    }
}

fn judge_releases(releases: Vec<DependencyApprovalRelease>) -> DependencyJudgeHook {
    Arc::new(move |_, _| Ok(judge_output(releases.clone())))
}

fn toggleable_judge(
    initial: bool,
    when_true: impl Fn() -> Result<JudgeOutput, JudgeRunError> + Send + Sync + 'static,
    when_false: impl Fn() -> Result<JudgeOutput, JudgeRunError> + Send + Sync + 'static,
) -> (Arc<AtomicBool>, DependencyJudgeHook) {
    let flag = Arc::new(AtomicBool::new(initial));
    let flag_clone = Arc::clone(&flag);
    let hook: DependencyJudgeHook = Arc::new(move |_, _| {
        if flag_clone.load(Ordering::SeqCst) {
            when_true()
        } else {
            when_false()
        }
    });
    (flag, hook)
}

fn approve_release(
    shared: &Shared,
    commit_oid: &str,
    release: &DependencyApprovalRelease,
    criterion: Option<&str>,
) -> Result<ActionResult> {
    approve_dependency_release(
        shared,
        commit_oid,
        release.kind,
        &release.ecosystem,
        &release.name,
        &release.version,
        &release.sha256,
        criterion,
    )
}

#[track_caller]
fn assert_declined_repair_waiting(shared: &Shared) {
    assert!(matches!(
        shared.snapshot().unwrap().phase,
        ManagerPhase::RepairingInChat {
            operation: GitOperationKind::DeclinedDependencyLanding,
            instruction_id: None,
            ..
        }
    ));
}

#[track_caller]
fn create_empty_approval_csvs(home: &Path) {
    let dir = seeddesk_core::sandbox::dependency_approvals_path_in(home);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    for path in [
        young_release_approvals_path(home),
        unestablished_crate_approvals_path(home),
    ] {
        seeddesk_atomic_file::write(&path, "").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

struct ValidatedFixture {
    home: TempDir,
    repository: TempDir,
    _chats: TempDir,
    base_oid: String,
    integration_oid: String,
    shared: Shared,
}

impl ValidatedFixture {
    #[track_caller]
    fn new(state_name: &str, hook: DependencyJudgeHook) -> Self {
        let home = TempDir::new().unwrap();
        create_empty_approval_csvs(home.path());
        let builder = TestManagerFixture::builder();
        let base_oid = builder.base_oid.clone();
        let chats = TempDir::new().unwrap();
        let worktree = chats.path().join("chat-a");
        add_worktree(builder.repo(), &worktree, &base_oid);
        let commit_oid = commit_path(
            &worktree,
            "src/notepad.rs",
            "// updated notepad\n",
            "update notepad",
        );
        ensure_proposal_reference(builder.repo(), &commit_oid).unwrap();

        let proposal = ProposalRecord {
            chat_id: "chat-a".to_owned(),
            backend: RecordedRepairBackend::Claude,
            model: RepairModel::ClaudeOpus55,
            title: "Update notepad".to_owned(),
            submitted_unix_ms: 1,
            approved_unix_ms: Some(2),
            approval_activation_token: Some(Uuid::new_v4().to_string()),
            ..test_approved_proposal(
                "proposal-1",
                &worktree,
                &base_oid,
                &commit_oid,
                ProposalStatus::Integrated {
                    integration_oid: commit_oid.clone(),
                },
            )
        };
        let mut fixture = builder
            .git_state(state_name)
            .validation_dir()
            .validated_at(&commit_oid)
            .phase(ManagerPhase::ReadyToLand {
                integration_oid: commit_oid.clone(),
            })
            .proposal(proposal)
            .build_with(|paths, persistent| {
                paths.dependency_approvals_home = Some(home.path().to_path_buf());
                write_test_complete_release(&paths.scratch_worktree);
                persistent.validation_attempt = 1;
            });
        fixture.shared.dependency_judge = Some(hook);
        fixture.shared.persist().unwrap();

        Self {
            home,
            repository: fixture.repository,
            _chats: chats,
            base_oid,
            integration_oid: commit_oid,
            shared: fixture.shared,
        }
    }

    #[track_caller]
    fn head(&self) -> String {
        head_oid(self.repository.path())
    }

    fn approve(
        &self,
        release: &DependencyApprovalRelease,
        criterion: Option<&str>,
    ) -> Result<ActionResult> {
        approve_release(&self.shared, &self.integration_oid, release, criterion)
    }

    #[track_caller]
    fn dependency_approval(&self) -> Option<DependencyApprovalQuestion> {
        self.shared.snapshot().unwrap().dependency_approval
    }

    #[track_caller]
    fn validation_attempt(&self) -> u32 {
        self.shared
            .lock_state()
            .unwrap()
            .persistent
            .validation_attempt
    }
}

#[test]
fn held_commit_stays_without_integrating_or_gating_others_and_does_not_flicker() {
    let release = sample_young_release();
    let fixture = ValidatedFixture::new("dep-hold", judge_releases(vec![release.clone()]));

    let second_wt = fixture._chats.path().join("chat-b");
    add_worktree(fixture.repository.path(), &second_wt, &fixture.base_oid);
    let second_oid = commit_path(&second_wt, "docs/second.md", "second\n", "second");
    ensure_proposal_reference(fixture.repository.path(), &second_oid).unwrap();
    {
        let mut state = fixture.shared.lock_state().unwrap();
        state.persistent.proposals.push(ProposalRecord {
            submitted_automatically: true,
            chat_id: "chat-b".to_owned(),
            backend: RecordedRepairBackend::Claude,
            model: RepairModel::ClaudeOpus55,
            title: "Second proposal".to_owned(),
            hot_reloadable: false,
            documentation_only: true,
            submitted_unix_ms: 3,
            approved_unix_ms: Some(4),
            person_approved_range: None,
            ..test_proposal(
                "proposal-2",
                &second_wt,
                &fixture.base_oid,
                &second_oid,
                ProposalStatus::Queued,
            )
        });
    }

    assert!(!reconcile_once(&fixture.shared).unwrap());
    let snap1 = fixture.shared.snapshot().unwrap();
    assert_eq!(
        snap1.phase,
        ManagerPhase::ReadyToLand {
            integration_oid: fixture.integration_oid.clone()
        }
    );
    let question = snap1
        .dependency_approval
        .expect("dependency question present");
    assert!(question.holding);
    assert_eq!(question.releases, vec![release]);
    assert_eq!(fixture.head(), fixture.base_oid);
    assert_eq!(
        snap1
            .proposals
            .iter()
            .find(|p| p.proposal_id == "proposal-2")
            .unwrap()
            .status,
        ProposalStatus::Queued
    );
    assert_eq!(fixture.validation_attempt(), 1);

    // A timed second reconcile does not bounce through InspectingCanonical or
    // emit duplicate dependency-approval events (only CanonicalObserved runs).
    let event_count_before = snap1.newest_event_id;
    assert!(!reconcile_once(&fixture.shared).unwrap());
    let snap2 = fixture.shared.snapshot().unwrap();
    assert_eq!(
        snap2.phase,
        ManagerPhase::ReadyToLand {
            integration_oid: fixture.integration_oid.clone()
        }
    );
    let recent = fixture
        .shared
        .lock_state()
        .unwrap()
        .events
        .after(event_count_before);
    assert!(
        recent.iter().all(|record| {
            let event: ManagerEvent = serde_json::from_str(&record.line).unwrap();
            matches!(event.kind, ManagerEventKind::CanonicalObserved { .. })
        }),
        "held ReadyToLand must not flicker through InspectingCanonical or emit duplicate events: {recent:?}"
    );
}

#[test]
fn approve_press_lands_without_a_second_gate() {
    let release = sample_young_release();
    let fixture = ValidatedFixture::new("dep-approve-lands", judge_releases(vec![release.clone()]));

    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert!(fixture.dependency_approval().is_some());

    fixture.approve(&release, None).unwrap();
    assert!(fixture.dependency_approval().is_none());

    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.head(), fixture.integration_oid);
    assert_eq!(fixture.validation_attempt(), 1);
}

#[test]
fn press_for_wrong_commit_wrong_release_unlisted_or_missing_csv_is_refused() {
    let sha = "a".repeat(64);
    let listed_release = young_release("listed-crate", "0.1.0", &sha, true);
    let unlisted_release = young_release("unlisted-crate", "0.2.0", &"b".repeat(64), false);
    let fixture = ValidatedFixture::new(
        "dep-refused-press",
        judge_releases(vec![listed_release.clone(), unlisted_release.clone()]),
    );

    assert!(!reconcile_once(&fixture.shared).unwrap());

    assert!(approve_release(&fixture.shared, &fixture.base_oid, &listed_release, None).is_err());

    let other_release = young_release("other-crate", "9.9.9", &sha, true);
    assert!(fixture.approve(&other_release, None).is_err());

    assert!(fixture.approve(&unlisted_release, None).is_err());

    let csv = young_release_approvals_path(fixture.home.path());
    fs::remove_file(&csv).unwrap();
    assert!(fixture.approve(&listed_release, None).is_err());
    assert!(!csv.exists());
}

#[test]
fn timer_ends_aged_out_or_removed_csv_hold_but_not_open_decline() {
    let sha = "a".repeat(64);
    let release = young_release("aging-crate", "0.1.0", &sha, true);
    let release_clone = release.clone();
    let (aged_out, hook) = toggleable_judge(
        false,
        || Ok(JudgeOutput::empty()),
        move || Ok(judge_output(vec![release_clone.clone()])),
    );
    let fixture = ValidatedFixture::new("dep-timer-aged", hook);

    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert!(fixture.dependency_approval().is_some());

    // Release turns 30 days old -> next timer reconcile lands it.
    aged_out.store(true, Ordering::Release);
    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.head(), fixture.integration_oid);

    // Second fixture: removing the CSV file turns the switch off and lands on timer.
    let fixture2 = ValidatedFixture::new(
        "dep-timer-removed-csv",
        judge_releases(vec![release.clone()]),
    );
    assert!(!reconcile_once(&fixture2.shared).unwrap());
    fs::remove_file(young_release_approvals_path(fixture2.home.path())).unwrap();
    assert!(reconcile_once(&fixture2.shared).unwrap());
    assert_eq!(fixture2.head(), fixture2.integration_oid);

    // Third fixture: once declined, neither aging out nor removing CSV ends the decline on timer.
    let (aged3, hook3) = toggleable_judge(
        false,
        || Ok(JudgeOutput::empty()),
        move || Ok(judge_output(vec![release.clone()])),
    );
    let fixture3 = ValidatedFixture::new("dep-timer-decline-stays", hook3);
    assert!(!reconcile_once(&fixture3.shared).unwrap());
    decline_dependency_landing(&fixture3.shared, &fixture3.integration_oid).unwrap();
    aged3.store(true, Ordering::Release);
    fs::remove_file(young_release_approvals_path(fixture3.home.path())).unwrap();
    assert!(!reconcile_once(&fixture3.shared).unwrap());
    assert_declined_repair_waiting(&fixture3.shared);
    assert_eq!(fixture3.head(), fixture3.base_oid);
}

#[test]
fn judge_error_unreadable_csv_and_unidentified_build_hold_landing() {
    let (fail, hook) = toggleable_judge(
        true,
        || {
            Err(JudgeRunError::Retryable(
                "Could not read crates.io index for offline-crate 1.2.3: connection refused"
                    .to_owned(),
            ))
        },
        || Ok(JudgeOutput::empty()),
    );
    let fixture = ValidatedFixture::new("dep-judge-error", hook);
    assert!(!reconcile_once(&fixture.shared).unwrap());
    let snap = fixture.shared.snapshot().unwrap();
    match &snap.phase {
        ManagerPhase::WaitingForRetryableOperation {
            operation, reason, ..
        } => {
            assert_eq!(*operation, RetryableOperationKind::JudgeDependencies);
            assert!(reason.contains("offline-crate 1.2.3"));
        }
        other => panic!("expected WaitingForRetryableOperation, got {other:?}"),
    }
    assert_eq!(fixture.head(), fixture.base_oid);

    fail.store(false, Ordering::Release);
    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.head(), fixture.integration_oid);

    let fixture2 = ValidatedFixture::new("dep-bad-csv", Arc::new(|_, _| Ok(JudgeOutput::empty())));
    seeddesk_atomic_file::write(
        young_release_approvals_path(fixture2.home.path()),
        "wrong,header\n",
    )
    .unwrap();
    assert!(!reconcile_once(&fixture2.shared).unwrap());
    assert!(matches!(
        fixture2.shared.snapshot().unwrap().phase,
        ManagerPhase::WaitingForRetryableOperation {
            operation: RetryableOperationKind::JudgeDependencies,
            ..
        }
    ));

    let fixture3 = ValidatedFixture::new(
        "dep-unidentified-build",
        Arc::new(|_, _| Err(JudgeRunError::UnidentifiedBuild)),
    );
    assert!(!reconcile_once(&fixture3.shared).unwrap());
    match fixture3.shared.snapshot().unwrap().phase {
        ManagerPhase::Blocked { reason, .. } => assert_eq!(reason, UNIDENTIFIED_BUILD_MESSAGE),
        other => panic!("expected Blocked, got {other:?}"),
    }
}

#[test]
fn restart_while_held_rejudges_without_persisting_hold() {
    let release = sample_young_release();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&calls);
    let release_clone = release.clone();
    let hook: DependencyJudgeHook = Arc::new(move |_, _| {
        calls_clone.fetch_add(1, Ordering::AcqRel);
        Ok(judge_output(vec![release_clone.clone()]))
    });
    let fixture = ValidatedFixture::new("dep-restart-held", Arc::clone(&hook));

    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert_eq!(calls.load(Ordering::Acquire), 1);
    fixture.shared.persist().unwrap();

    let reloaded = load_or_initialize_state(&fixture.shared.paths).unwrap();
    assert!(reloaded.open_dependency_decline.is_none());
    assert!(restored_dependency_approval_from_decline(&reloaded).is_none());

    let mut restarted = test_shared(fixture.shared.paths.clone(), reloaded);
    restarted.dependency_judge = Some(hook);
    assert!(restarted.snapshot().unwrap().dependency_approval.is_none());

    assert!(!reconcile_once(&restarted).unwrap());
    assert_eq!(calls.load(Ordering::Acquire), 2);
    let question = restarted
        .snapshot()
        .unwrap()
        .dependency_approval
        .expect("re-judged question restored");
    assert_eq!(question.releases, vec![release]);
}

#[test]
fn asset_repository_is_not_landed_first_when_held() {
    let home = TempDir::new().unwrap();
    create_empty_approval_csvs(home.path());
    let remotes = TempDir::new().unwrap();
    let builder = TestManagerFixture::builder();
    let base_oid = builder.base_oid.clone();

    let locations = Locations::under_home(home.path());
    let repo_name = RepositoryName::parse("coapp").unwrap();
    let remote = remotes.path().join("coapp.git");
    init_bare_repository(&remote);
    let clone = locations.clone_directory(&repo_name);
    fs::create_dir_all(clone.parent().unwrap()).unwrap();
    git_success(
        clone.parent().unwrap(),
        ["init", "--quiet", "coapp"],
        "init clone",
    )
    .unwrap();
    git_success(&clone, ["config", "user.name", "SeedDesk Test"], "name").unwrap();
    git_success(
        &clone,
        ["config", "user.email", "test@example.invalid"],
        "email",
    )
    .unwrap();
    let app_base = commit_path(&clone, "README.md", "base\n", "app base");
    let app_branch = current_branch(&clone);
    let app_wt = remotes.path().join("coapp-integration");
    add_worktree(&clone, &app_wt, &app_base);
    let app_commit = commit_path(&app_wt, "README.md", "updated\n", "app update");
    fs::create_dir_all(locations.configuration_directory()).unwrap();
    seeddesk_atomic_file::write(
        locations.configuration(),
        configuration::render(&Configuration {
            repositories: vec![RepositoryEntry {
                name: repo_name,
                url: format!("file://{}", remote.display()),
                branch: None,
                trust: RepositoryTrust::CoDev,
                approved_commit: None,
            }],
        }),
    )
    .unwrap();

    let mut fixture = builder
        .git_state("dep-asset-first")
        .validation_dir()
        .with_scratch()
        .validated_oid(&base_oid)
        .phase(ManagerPhase::ReadyToLand {
            integration_oid: base_oid.clone(),
        })
        .build_with(|paths, persistent| {
            paths.asset_repositories = Some(locations);
            paths.dependency_approvals_home = Some(home.path().to_path_buf());
            persistent
                .integration
                .repositories
                .push(RepositoryIntegration {
                    name: "coapp".to_owned(),
                    branch: app_branch,
                    reference: "refs/seeddesk/merge-manager/integration".to_owned(),
                    worktree: app_wt,
                    base_oid: Some(app_base.clone()),
                    oid: Some(app_commit.clone()),
                    validated_oid: Some(app_commit.clone()),
                    landing_oid: None,
                    unpushed_oid: None,
                    push_failed_unix_ms: None,
                });
            persistent.proposals.push(ProposalRecord {
                submitted_automatically: true,
                chat_id: "chat-app".to_owned(),
                backend: RecordedRepairBackend::Claude,
                model: RepairModel::ClaudeOpus55,
                title: "App update".to_owned(),
                submitted_unix_ms: 1,
                approved_unix_ms: Some(2),
                person_approved_range: None,
                repositories: vec![ProposalRepository {
                    name: "coapp".to_owned(),
                    worktree: clone.clone(),
                    base_oid: Some(app_base.clone()),
                    commit_oid: app_commit.clone(),
                }],
                ..test_proposal(
                    "proposal-app",
                    &paths.scratch_worktree,
                    &base_oid,
                    &base_oid,
                    ProposalStatus::Integrated {
                        integration_oid: base_oid.clone(),
                    },
                )
            });
        });

    let release = young_release("repo-young", "0.1.0", &"c".repeat(64), true);
    let judge_release = release.clone();
    fixture.shared.dependency_judge = Some(Arc::new(move |_, target| {
        assert!(
            !target.seeddesk_has_work,
            "app-only landing judges only repo"
        );
        assert_eq!(target.repositories.len(), 1);
        assert_eq!(target.repositories[0].name, "coapp");
        Ok(judge_output(vec![judge_release.clone()]))
    }));

    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert_eq!(head_oid(&clone), app_base);
    assert!(fixture
        .shared
        .snapshot()
        .unwrap()
        .dependency_approval
        .is_some());

    approve_release(&fixture.shared, &base_oid, &release, None).unwrap();
    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_eq!(head_oid(&clone), app_commit);
}

#[test]
fn canonical_moving_while_held_clears_question_and_resynchronizes() {
    let release = sample_young_release();
    let fixture = ValidatedFixture::new("dep-canon-moved", judge_releases(vec![release]));

    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert!(fixture.dependency_approval().is_some());

    let new_canon = commit_path(
        fixture.repository.path(),
        "docs/other.md",
        "other\n",
        "canon moved",
    );
    assert!(reconcile_once(&fixture.shared).unwrap());
    let state = fixture.shared.lock_state().unwrap();
    assert_eq!(
        state.persistent.canonical.integration_base_oid.as_deref(),
        Some(new_canon.as_str())
    );
    assert!(state.persistent.integration.validated_oid.is_none());
    assert!(
        state.dependency_approval.is_none(),
        "moving canonical clears the stale dependency approval question immediately"
    );
    drop(state);
}

#[test]
fn two_releases_need_two_presses_before_landing() {
    let rel1 = young_release("young-one", "0.1.0", &"1".repeat(64), true);
    let rel2 = unestablished_crate("small-two", "0.2.0", &"2".repeat(64), true);
    let fixture = ValidatedFixture::new(
        "dep-two-presses",
        judge_releases(vec![rel1.clone(), rel2.clone()]),
    );

    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.dependency_approval().unwrap().releases.len(), 2);

    fixture.approve(&rel1, None).unwrap();
    assert!(!reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.head(), fixture.base_oid);
    assert_eq!(fixture.dependency_approval().unwrap().releases.len(), 1);

    fixture.approve(&rel2, Some("safe-to-run")).unwrap();
    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.head(), fixture.integration_oid);
    assert_eq!(fixture.validation_attempt(), 1);
}

#[test]
fn decline_registers_repair_with_no_instruction_and_refuses_unchanged_or_invalid_hand_back() {
    let release = sample_young_release();
    let fixture = ValidatedFixture::new("dep-decline-handback", judge_releases(vec![release]));

    assert!(!reconcile_once(&fixture.shared).unwrap());
    let (_, op_id, _) =
        decline_dependency_landing(&fixture.shared, &fixture.integration_oid).unwrap();
    let op_id = op_id.expect("decline created repair operation");

    let progressed = reconcile_repair_chat_with(&fixture.shared, |_, _| {
        panic!("declined dependency landing must never launch or prepare a repair model")
    })
    .unwrap();
    assert!(!progressed);
    let snap = fixture.shared.snapshot().unwrap();
    assert!(matches!(
        &snap.phase,
        ManagerPhase::RepairingInChat {
            operation_id,
            operation: GitOperationKind::DeclinedDependencyLanding,
            instruction_id: None,
            ..
        } if operation_id == &op_id
    ));
    assert_eq!(
        snap.dependency_approval
            .as_ref()
            .and_then(|q| q.decline_operation_id.as_deref()),
        Some(op_id.as_str())
    );

    let repair_wt = fixture._chats.path().join("decline-repair-chat");
    add_worktree(
        fixture.repository.path(),
        &repair_wt,
        &fixture.integration_oid,
    );
    register_repair_chat(
        &fixture.shared,
        &op_id,
        "repair-chat-1",
        &repair_wt,
        &fixture.integration_oid,
    )
    .unwrap();

    let unchanged_err = accept_repair_chat(
        &fixture.shared,
        &op_id,
        "repair-chat-1",
        &fixture.integration_oid,
    )
    .unwrap_err();
    assert_eq!(
        format!("{unchanged_err:#}"),
        UNCHANGED_DECLINE_HAND_BACK_MESSAGE
    );
    assert_declined_repair_waiting(&fixture.shared);

    let unrelated_wt = fixture._chats.path().join("unrelated");
    add_worktree(fixture.repository.path(), &unrelated_wt, &fixture.base_oid);
    let unrelated_oid = commit_path(&unrelated_wt, "src/notepad.rs", "// other\n", "unrelated");
    reset_hard(&repair_wt, &unrelated_oid);
    let bad_err =
        accept_repair_chat(&fixture.shared, &op_id, "repair-chat-1", &unrelated_oid).unwrap_err();
    assert!(format!("{bad_err:#}").contains("does not descend"));
    assert_declined_repair_waiting(&fixture.shared);

    reset_hard(&repair_wt, &fixture.integration_oid);
    let changed_oid = commit_path(
        &repair_wt,
        "src/notepad.rs",
        "// removed young dep\n",
        "remove young dep",
    );
    accept_repair_chat(&fixture.shared, &op_id, "repair-chat-1", &changed_oid).unwrap();
    let state = fixture.shared.lock_state().unwrap();
    assert_eq!(
        state.persistent.integration.oid.as_deref(),
        Some(changed_oid.as_str())
    );
    assert!(state.persistent.integration.validated_oid.is_none());
    assert!(state.persistent.open_dependency_decline.is_none());
    assert!(state.dependency_approval.is_none());
}

#[test]
fn approve_while_declined_retires_repair_and_lands_without_second_gate() {
    let release = sample_young_release();
    let fixture = ValidatedFixture::new(
        "dep-approve-while-declined",
        judge_releases(vec![release.clone()]),
    );

    assert!(!reconcile_once(&fixture.shared).unwrap());
    let (_, op_id, _) =
        decline_dependency_landing(&fixture.shared, &fixture.integration_oid).unwrap();
    let op_id = op_id.unwrap();

    fixture.approve(&release, None).unwrap();
    {
        let state = fixture.shared.lock_state().unwrap();
        assert!(state.persistent.open_dependency_decline.is_none());
        assert!(state.dependency_approval.is_none());
        assert_eq!(
            find_repair(&state.persistent.repairs, &op_id)
                .unwrap()
                .status,
            RepairStatus::Superseded
        );
        assert_eq!(
            state.persistent.phase,
            ManagerPhase::ReadyToLand {
                integration_oid: fixture.integration_oid.clone()
            }
        );
    }

    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.head(), fixture.integration_oid);
    assert_eq!(fixture.validation_attempt(), 1);
}

#[test]
fn open_decline_persists_and_reads_back_after_restart() {
    let release = sample_young_release();
    let hook = judge_releases(vec![release.clone()]);
    let fixture = ValidatedFixture::new("dep-decline-restart", Arc::clone(&hook));

    assert!(!reconcile_once(&fixture.shared).unwrap());
    let (_, op_id, _) =
        decline_dependency_landing(&fixture.shared, &fixture.integration_oid).unwrap();
    let op_id = op_id.unwrap();

    let reloaded = load_or_initialize_state(&fixture.shared.paths).unwrap();
    assert_eq!(
        reloaded
            .open_dependency_decline
            .as_ref()
            .map(|decline| decline.operation_id.as_str()),
        Some(op_id.as_str())
    );
    let restored_question =
        restored_dependency_approval_from_decline(&reloaded).expect("open decline restored");
    assert_eq!(restored_question.commit_oid, fixture.integration_oid);
    assert_eq!(restored_question.releases, vec![release]);
    assert_eq!(
        restored_question.decline_operation_id.as_deref(),
        Some(op_id.as_str())
    );

    let mut restarted = test_shared(fixture.shared.paths.clone(), reloaded);
    restarted.dependency_judge = Some(hook);
    restarted.lock_state().unwrap().dependency_approval = Some(restored_question);

    assert!(!reconcile_once(&restarted).unwrap());
    assert_declined_repair_waiting(&restarted);
    assert_eq!(fixture.head(), fixture.base_oid);
}

#[test]
fn build_commit_oid_strips_dirty_and_refuses_unidentified() {
    let oid = "a".repeat(40);
    assert_eq!(build_commit_oid(&oid), Some(oid.as_str()));
    let dirty = format!("{oid}-dirty");
    assert_eq!(build_commit_oid(&dirty), Some(oid.as_str()));
    assert_eq!(build_commit_oid("unidentified"), None);
    assert_eq!(build_commit_oid("123456"), None);
    assert_eq!(build_commit_oid(&format!("{}z", "a".repeat(39))), None);
}

#[test]
fn extract_judge_scripts_refuses_unidentified_or_missing_commit() {
    let (repo, _base) = initialize_repository();
    let state_dir = TempDir::new().unwrap();
    assert_eq!(
        extract_judge_scripts(repo.path(), state_dir.path(), "unidentified").unwrap_err(),
        JudgeRunError::UnidentifiedBuild
    );
    assert_eq!(
        extract_judge_scripts(repo.path(), state_dir.path(), &"f".repeat(40)).unwrap_err(),
        JudgeRunError::UnidentifiedBuild
    );
}

/// The judge fetches its crates.io index and listing records into its own
/// state folder, beside its date file, never into the account's shared store
/// that sandboxes write.
#[test]
fn judge_input_names_the_managers_own_records_directory() {
    let fixture = TestManagerFixture::builder().unused_scratch().build();
    let commit = commit_path(
        fixture.repo(),
        "Cargo.lock",
        "version = 4\n",
        "lock the workspace",
    );
    let paths = fixture.paths();
    let target = JudgeTreeTarget {
        commit_oid: commit,
        seeddesk_has_work: true,
        repositories: Vec::new(),
    };
    let input = collect_judge_input_json(paths, &target)
        .unwrap()
        .expect("a commit with a lockfile is judged");
    let document: serde_json::Value = serde_json::from_slice(&input).unwrap();
    assert_eq!(
        document["records_directory"].as_str().map(PathBuf::from),
        Some(paths.state_directory.join("dependency-records")),
        "{document}"
    );
    assert_eq!(
        document["date_cache_path"].as_str().map(PathBuf::from),
        Some(paths.state_directory.join("dependency-dates.json")),
        "{document}"
    );
}

/// The Merge Manager keeps the crate standing table young ahead of every
/// check: at start for a table 7 days old, then every 12 hours of behaviour
/// time for one 6 days old, one refresh at a time, until it shuts down.
#[test]
fn the_crate_standing_table_is_refreshed_at_start_then_every_twelve_hours_until_shutdown() {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    let builder = TestManagerFixture::builder();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(builder.repo());
    let fixture = builder.unused_scratch().build();
    let shared = &fixture.shared;
    // Hold state lock so clock.advance + notify_all cannot race with the loop's wait.
    let advance = |by: Duration| {
        let state = shared.lock_state().unwrap();
        clock.advance(by);
        shared.changed.notify_all();
        drop(state);
    };
    let (calls, called) = mpsc::channel();
    let (proceed, proceeding) = mpsc::channel::<()>();
    let running = AtomicBool::new(false);
    thread::scope(|scope| {
        let looping = scope.spawn(move || {
            crate::dependency_judge::standing_refresh_loop_with_runner(shared, |_, days| {
                assert!(
                    !running.swap(true, Ordering::SeqCst),
                    "two crate standing refreshes ran at once"
                );
                calls
                    .send((days, seeddesk_core::clock::behaviour()))
                    .unwrap();
                proceeding.recv().unwrap();
                running.store(false, Ordering::SeqCst);
            });
        });
        let (days, first) = called.recv().unwrap();
        assert_eq!(
            days, 7,
            "the first refresh accepts a table up to 7 days old"
        );
        proceed.send(()).unwrap();

        advance(Duration::from_secs(12 * 60 * 60 - 1));
        advance(Duration::from_secs(1));
        let (days, second) = called.recv().unwrap();
        assert_eq!(days, 6, "later refreshes keep the table under 6 days");
        assert!(
            second.saturating_duration_since(first) >= Duration::from_secs(12 * 60 * 60),
            "the second refresh came {:?} after the first",
            second.saturating_duration_since(first)
        );

        // Shutdown while a refresh runs: the loop ends after it, although
        // the next one is long due by then.
        shared.request_shutdown().unwrap();
        advance(Duration::from_secs(48 * 60 * 60));
        proceed.send(()).unwrap();
        looping.join().unwrap();
    });
    assert!(called.try_recv().is_err(), "a refresh ran after shutdown");
}

#[test]
fn extract_judge_scripts_reads_exact_commit_and_handles_dirty_suffix() {
    let (repo, _base) = initialize_repository();
    for relative in JUDGE_SCRIPT_FILES {
        let destination = repo.path().join(relative);
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::copy(repository_root().join(relative), &destination).unwrap();
    }
    let commit = commit_all(repo.path(), "add judge scripts");
    let state_dir = TempDir::new().unwrap();
    let script =
        extract_judge_scripts(repo.path(), state_dir.path(), &format!("{commit}-dirty")).unwrap();
    assert!(script.is_file());
    assert_eq!(
        script.file_name().and_then(OsStr::to_str),
        Some("landing_dependencies.py")
    );
    for relative in JUDGE_SCRIPT_FILES {
        let name = Path::new(relative).file_name().unwrap();
        assert!(script.parent().unwrap().join(name).is_file());
    }
}

#[test]
fn early_judgement_shows_non_holding_question_ignores_errors_and_approves_before_landing() {
    let release = young_release("early-crate", "0.1.0", &"e".repeat(64), true);
    let release_clone = release.clone();
    let (fail, hook) = toggleable_judge(
        true,
        || Err(JudgeRunError::Retryable("network offline".to_owned())),
        move || Ok(judge_output(vec![release_clone.clone()])),
    );
    let fixture = ValidatedFixture::new("dep-early", hook);

    {
        let mut state = fixture.shared.lock_state().unwrap();
        state.persistent.phase = ManagerPhase::Validating {
            oid: fixture.integration_oid.clone(),
            attempt: 1,
            started_unix_ms: 1,
            output_path: fixture.shared.paths.validation_directory.join("out.log"),
            failures_since_merge: 0,
        };
    }

    // A failed early judgement (e.g. network offline) is ignored and never blocks.
    let target = JudgeTreeTarget {
        commit_oid: fixture.integration_oid.clone(),
        seeddesk_has_work: true,
        repositories: Vec::new(),
    };
    run_early_dependency_judgement(&fixture.shared, target.clone());
    let snap_after_err = fixture.shared.snapshot().unwrap();
    assert!(snap_after_err.dependency_approval.is_none());
    assert!(matches!(
        snap_after_err.phase,
        ManagerPhase::Validating { .. }
    ));

    fail.store(false, Ordering::SeqCst);
    run_early_dependency_judgement(&fixture.shared, target);
    let snap_early = fixture.shared.snapshot().unwrap();
    let question = snap_early
        .dependency_approval
        .expect("early question visible while validating");
    assert!(!question.holding);
    assert_eq!(question.releases, vec![release.clone()]);

    fixture.approve(&release, None).unwrap();
    assert!(fixture.dependency_approval().is_none());
    {
        let mut state = fixture.shared.lock_state().unwrap();
        state.persistent.phase = ManagerPhase::ReadyToLand {
            integration_oid: fixture.integration_oid.clone(),
        };
    }
    assert!(reconcile_once(&fixture.shared).unwrap());
    assert_eq!(fixture.head(), fixture.integration_oid);
}
