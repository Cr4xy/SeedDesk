use super::cleanup::*;
use super::lifecycle_tests::helpers::{
    agent_true_cmd, attach_or_recreate_workspace, created_record, created_record_for_plan,
    write_file,
};
use super::*;
use crate::test_git::{git_dir_abs, git_head, git_in};
use crate::tests_prelude::*;

#[track_caller]
fn cleanup_fixture(chat_id: u64) -> (TempDir, PathBuf, ChatWorkspace, ChatStore) {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, chat_id).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    (temporary, repository, workspace, store)
}

fn journal_fold_dir(workspace: &ChatWorkspace) -> PathBuf {
    workspace
        .common_git_directory
        .join("seeddesk/mutator-provider-state")
        .join(&workspace.identity)
        .join(".seeddesk-journal-fold")
}

#[track_caller]
fn set_archived(store: &ChatStore, workspace: &ChatWorkspace, archived: bool) {
    store
        .write_chat_archived(&workspace.identity, archived)
        .unwrap();
}

#[track_caller]
fn reclaim(store: &ChatStore, workspace: &ChatWorkspace) -> WorkspaceCleanupOutcome {
    reclaim_archived_chat(store, reclaim_of(workspace)).unwrap()
}

#[track_caller]
fn assert_no_archive_requests(store: &ChatStore, identity: &str) {
    assert!(!store.archive_request_path(identity).exists());
    assert!(!store.taken_archive_request_path(identity).exists());
}

#[track_caller]
fn assert_empty_chat_cleanup_only_removes_chat_bindings(
    backend: Backend,
    sidecar_path: impl Fn(&ChatStore, &str, AgentModel) -> PathBuf,
    check_spend_recovery: bool,
) {
    let (_temporary, store) = test_chat_store();
    let removed = "66666666666666666666666666666666";
    let retained = "77777777777777777777777777777777";
    let models: Vec<_> = AgentModel::ALL
        .into_iter()
        .filter(|model| model.backend() == Some(backend))
        .collect();
    assert!(!models.is_empty());
    for model in &models {
        for identity in [removed, retained] {
            store
                .replace_sidecar(&sidecar_path(&store, identity, *model), b"{}")
                .unwrap();
        }
    }
    if check_spend_recovery {
        for identity in [removed, retained] {
            store
                .replace_sidecar(
                    &store.spend_recovery_path(identity),
                    b"retained fresh costs",
                )
                .unwrap();
        }
    }
    remove_empty_chat_sidecars(&store, removed).unwrap();
    remove_empty_chat_sidecars(&store, removed).unwrap();
    if check_spend_recovery {
        assert!(!store.spend_recovery_path(removed).exists());
        assert_eq!(
            std::fs::read(store.spend_recovery_path(retained)).unwrap(),
            b"retained fresh costs"
        );
    }
    for model in models {
        assert!(!sidecar_path(&store, removed, model).exists());
        assert!(sidecar_path(&store, retained, model).exists());
    }
}

#[test]
fn codex_accounts_empty_chat_cleanup_only_removes_that_chats_bindings() {
    assert_empty_chat_cleanup_only_removes_chat_bindings(
        Backend::Codex,
        crate::CodexSessionContext::path,
        true,
    );
}

#[test]
fn claude_accounts_empty_chat_cleanup_only_removes_that_chats_bindings() {
    assert_empty_chat_cleanup_only_removes_chat_bindings(
        Backend::Claude,
        crate::ClaudeSessionContext::path,
        false,
    );
}

/// Every file a chat keeps in the store goes with it, including kinds the cleanup was never told
/// about, while another chat's files and what the rest of the deletion resumes from stay.
#[test]
fn empty_chat_cleanup_removes_every_sidecar_behind_one_directory_sync() {
    let (_temporary, store) = test_chat_store();
    let removed = "66666666666666666666666666666666";
    let retained = "77777777777777777777777777777777";
    let digest = "a".repeat(64);
    let sidecars = [
        "name",
        "questions",
        "queued",
        "plan-v1",
        "path-access-v1",
        "provider-tools-v1",
        "child-v1",
        "child-report-v1",
        "child-start-taken",
        "gate-wait-v1",
        "landing-wait-v1",
        "release-check-wait-v1",
        "restart-wait-v1",
        "restart-notice-v1",
        "question-routing-v1",
        "question-routing-host",
        "quarantine-v1",
        "quarantine-egress-v1",
        "quarantine-stderr",
        "quarantine-host-stderr",
        "prepared-from-application-crash",
        "prepared-from-appearance-crash",
        "prepared-from-app-build-failure",
        &format!("landed-submission-v1-{digest}"),
        "a-kind-added-later-v1",
    ]
    .map(str::to_owned);
    let write = |path: &Path| seeddesk_atomic_file::write(path, "{}").unwrap();
    for identity in [removed, retained] {
        for suffix in &sidecars {
            write(&store.directory.join(format!("{identity}.{suffix}")));
        }
        write(
            &store
                .directory
                .join(format!(".{identity}.name.sidecar-0123.tmp")),
        );
    }
    let resumed_from = |identity: &str| {
        [
            store.log_path(identity),
            store.archived_path(identity),
            store.deleting_path(identity),
            store.owner_lock_path(identity),
            store.process_lock_path(identity),
            store.workspace_lock_path(identity),
        ]
    };
    for path in resumed_from(removed) {
        write(&path);
    }
    let names = |identity: &str| {
        fs::read_dir(&store.directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.contains(identity))
            .collect::<std::collections::BTreeSet<_>>()
    };
    let retained_before = names(retained);
    assert_eq!(retained_before.len(), sidecars.len() + 1);

    // The second pass finds nothing left and still fences: the first one's unlinks may never have
    // reached the disk.
    for pass in ["first", "repeated"] {
        let syncs = crate::gate::directory_syncs_on_this_thread();
        remove_empty_chat_sidecars(&store, removed).unwrap();
        assert_eq!(
            crate::gate::directory_syncs_on_this_thread() - syncs,
            1,
            "{pass} pass"
        );
        assert_eq!(
            names(removed),
            resumed_from(removed)
                .iter()
                .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
                .collect(),
            "{pass} pass"
        );
        assert_eq!(names(retained), retained_before, "{pass} pass");
    }
}

#[test]
fn a_message_racing_empty_chat_cleanup_cancels_disposal() {
    let (_temporary, store) = test_chat_store();
    let identity = "0000000000000000000000000000000f";
    let mut recorder = store
        .create_recorder(&test_created_record(identity, 1))
        .unwrap();
    // An unbounded slice: these verdicts are the content's alone.
    assert_eq!(
        empty_chat_deletion_is_still_disposable(&store, identity, Duration::MAX).unwrap(),
        EmptyChatDisposal::Disposable
    );
    recorder
        .record(&TranscriptRecord::User {
            item: Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned()),
            text: "keep this".to_owned(),
            at_unix_ms: Some(2),
        })
        .unwrap();
    assert_eq!(
        empty_chat_deletion_is_still_disposable(&store, identity, Duration::MAX).unwrap(),
        EmptyChatDisposal::Retained
    );
}

#[test]
fn another_frontends_unsent_draft_cancels_empty_chat_disposal() {
    let (_temporary, store) = test_chat_store();
    let identity = "00000000000000000000000000000010";
    store
        .create_recorder(&test_created_record(identity, 1))
        .unwrap();
    let frontend = "550e8400-e29b-41d4-a716-446655440010";
    let text = "keep this unsent field";
    let mut checkpoint = DurableFrontendDraftFile::empty(frontend);
    checkpoint.revision = 1;
    checkpoint.chats.insert(
        identity.to_owned(),
        durable_test_draft(text, text.len(), text.len()),
    );
    store.request_empty_chat_deletion(identity).unwrap();
    replace_frontend_draft_file(&store, 0, &checkpoint).unwrap();

    assert!(store.read_chat_archived(identity));
    assert!(
        !store.read_chat_deleting(identity),
        "a newly durable draft supersedes the deletion intent"
    );
    assert_eq!(
        empty_chat_deletion_is_still_disposable(&store, identity, Duration::MAX).unwrap(),
        EmptyChatDisposal::Retained
    );
}

#[test]
fn archived_workspace_cleanup_discards_dirty_files_and_restores_the_branch() {
    let (temporary, repository, workspace, store) = cleanup_fixture(21);
    let catalog = archived_catalog(&workspace);
    let transcript = store.log_path(&workspace.identity);
    let mut recorder = store
        .create_recorder(&created_record(
            &workspace.identity,
            21,
            workspace.branch.clone(),
            workspace.path.clone(),
            workspace.base_branch.clone(),
            workspace.base_oid.clone(),
            false,
            false,
            1,
        ))
        .unwrap();
    recorder
        .record(&TranscriptRecord::System {
            text: "retained transcript".to_owned(),
            at_unix_ms: Some(2),
        })
        .unwrap();
    drop(recorder);
    let transcript_contents = fs::read(&transcript).unwrap();
    let attachments = store.attachment_directory(&workspace.identity).unwrap();
    write_file(attachments.join("retained-attachment"), b"user bytes");
    write_file(
        attachments.join("important.json"),
        b"precious JSON attachment",
    );
    let quiescence = store
        .claim_chat_quiescence(&workspace.identity)
        .unwrap()
        .expect("archived test workspace is quiescent");
    let lifecycle = store
        .claim_workspace_lifecycle(
            &workspace.identity,
            CrossProcessLockPurpose::WorkspaceRemoval,
        )
        .unwrap()
        .expect("archived test workspace owns its lifecycle");
    let remove_archived = || {
        remove_archived_chat_workspace(ArchivedWorkspaceRemoval {
            canonical_root: &repository,
            identity: &workspace.identity,
            path: &workspace.path,
            branch: &workspace.branch,
            base_branch: &workspace.base_branch,
            base_oid: &workspace.base_oid,
            worktrees_on_demand: workspace.layout == WorkspaceLayout::Workspace,
            process_exclusion: &quiescence._processes,
            lifecycle: &lifecycle,
        })
        .unwrap()
    };
    let head = git_head(&workspace.path);
    write_test_protected_build(&workspace, &head);
    assert!(workspace.build_proof_path.exists());
    write_file(
        workspace.vm_baseline_path.join("canonical-runtime"),
        "copied baseline\n",
    );
    write_file(
        workspace.vm_lab_path.join("diagnostic-runtime"),
        "copied lab\n",
    );
    let agent_cache = workspace
        .private_state_directory
        .join(AGENT_CACHE_STORE_DIRECTORY_NAME)
        .join(&workspace.identity);
    write_file(
        agent_cache.join("provider/nested/large-cache-entry"),
        vec![b'c'; 64 * 1024],
    );
    write_file(workspace.path.join("uncommitted.txt"), "discard me\n");
    write_file(
        workspace.path.join("target/private-cache/large-output"),
        vec![b'x'; 64 * 1024],
    );

    assert!(remove_archived());
    assert!(!workspace.path.exists());
    assert!(
        !workspace.build_proof_path.exists(),
        "archiving retires the broker-owned build proof with the checkout"
    );
    assert!(
        !workspace.vm_baseline_path.exists(),
        "archiving retires the copied VM baseline with the checkout"
    );
    assert!(
        !workspace.vm_lab_path.exists(),
        "archiving retires the revoked VM lab with the checkout"
    );
    assert!(
        !agent_cache.exists(),
        "archiving retires the private provider cache with the checkout"
    );
    assert!(!catalog.exists());
    assert_eq!(
        fs::read(attachments.join("important.json")).unwrap(),
        b"precious JSON attachment"
    );
    assert_eq!(fs::read(&transcript).unwrap(), transcript_contents);
    assert_eq!(
        fs::read(attachments.join("retained-attachment")).unwrap(),
        b"user bytes"
    );
    assert_eq!(
        git_in(
            &repository,
            &["rev-parse", &format!("refs/heads/{}", workspace.branch)],
        ),
        head,
        "cleanup retains the committed branch"
    );

    // The archive lifecycle, not presence of the checkout, is the
    // authority for cleanup. This lets a new Mutator retire stores an
    // older version stranded after it removed the worktree.
    for stranded in [
        workspace.build_proof_path.join("already-archived-proof"),
        workspace.vm_baseline_path.join("already-archived-baseline"),
        workspace.vm_lab_path.join("already-archived-lab"),
        agent_cache.join("provider/already-archived-cache"),
    ] {
        write_file(stranded, "retire on the next archive pass\n");
    }
    assert!(
        !remove_archived(),
        "artifact cleanup does not claim it removed an already absent checkout"
    );
    assert!(!workspace.build_proof_path.exists());
    assert!(!workspace.vm_baseline_path.exists());
    assert!(!workspace.vm_lab_path.exists());
    assert!(
        !agent_cache.exists(),
        "a later archive pass retires cache data stranded by an older Mutator"
    );
    assert!(!catalog.exists());
    assert_eq!(
        fs::read(attachments.join("important.json")).unwrap(),
        b"precious JSON attachment"
    );
    assert_eq!(fs::read(&transcript).unwrap(), transcript_contents);
    assert_eq!(
        fs::read(attachments.join("retained-attachment")).unwrap(),
        b"user bytes"
    );

    let restored = attach_or_recreate_workspace(&repository, &workspace).unwrap();
    assert_eq!(restored.path, workspace.path);
    assert!(!restored.path.join("uncommitted.txt").exists());
    assert!(!restored.path.join("target").exists());
    assert_eq!(git_head(&restored.path), head);

    // Agent startup prepares the private cache independently of Git
    // restoration. Recreating an archived checkout therefore needs no
    // retained provider-cache contents; the first new sandbox command
    // recreates the directory with only empty mount points for the account
    // stores the assembly mounts below `~/.cache`.
    let broker = ChatBuildBroker::start(&restored, 21).unwrap();
    agent_true_cmd(&restored, 21, &broker);
    assert!(agent_cache.is_dir());
    let top_level: Vec<_> = fs::read_dir(&agent_cache)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(top_level, vec![std::ffi::OsString::from("seeddesk")]);
    let mut pending = vec![agent_cache.clone()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap();
            assert!(
                entry.file_type().unwrap().is_dir(),
                "freshly recreated agent cache should hold only empty mount-point directories, found {}",
                entry.path().display()
            );
            pending.push(entry.path());
        }
    }

    // A killed older process can leave Git's administrative directory
    // after the linked checkout itself is gone. The startup janitor asks
    // Git to prune only metadata whose worktree path is absent.
    let administrative_directory = git_dir_abs(&restored.path);
    assert!(administrative_directory.exists());
    let unrelated_worktree = temporary.path().join("unrelated-worktree");
    git_in(
        &repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "unrelated-worktree",
            unrelated_worktree.to_str().unwrap(),
        ],
    );
    let unrelated_administration = git_dir_abs(&unrelated_worktree);
    fs::remove_dir_all(&unrelated_worktree).unwrap();
    fs::remove_dir_all(&restored.path).unwrap();
    assert!(!remove_archived());
    assert!(
        !administrative_directory.exists(),
        "Git metadata for the exact absent archived worktree is removed"
    );
    assert!(
        unrelated_administration.exists(),
        "cleanup never sweeps another absent Git worktree"
    );
}

/// Flake hunt report #0001: restore after archive cleanup failed when another thread's fork
/// inherited the shared lifecycle lock fd; cleanup claims now explicitly unlock on drop once
/// cleanup's own Git children exit.
#[test]
fn a_restore_claims_the_workspace_at_once_after_the_archive_cleanup_while_a_fork_holds_it() {
    let (_temporary, repository, workspace, store) = cleanup_fixture(22);
    let quiescence = store
        .claim_chat_quiescence(&workspace.identity)
        .unwrap()
        .expect("archived test workspace is quiescent");
    let lifecycle = store
        .claim_workspace_lifecycle(
            &workspace.identity,
            CrossProcessLockPurpose::WorkspaceRemoval,
        )
        .unwrap()
        .expect("archived test workspace owns its lifecycle");
    assert!(remove_archived_chat_workspace(ArchivedWorkspaceRemoval {
        canonical_root: &repository,
        identity: &workspace.identity,
        path: &workspace.path,
        branch: &workspace.branch,
        base_branch: &workspace.base_branch,
        base_oid: &workspace.base_oid,
        worktrees_on_demand: workspace.layout == WorkspaceLayout::Workspace,
        process_exclusion: &quiescence._processes,
        lifecycle: &lifecycle,
    })
    .unwrap());
    let _carrier = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
    drop((quiescence, lifecycle));
    let restore = store
        .claim_workspace_lifecycle(
            &workspace.identity,
            CrossProcessLockPurpose::WorkspaceArchiveChange,
        )
        .map(|claim| claim.is_some());
    assert!(
        matches!(restore, Ok(true)),
        "the restore met the finished cleanup's claim: {restore:?}"
    );
}

#[test]
fn restoring_an_archived_chat_cannot_lose_its_active_worktree() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(63);
    store
        .write_chat_archived(&workspace.identity, true)
        .unwrap();

    // Restoring takes the same claim the cleanup worker needs, so
    // whichever arrives second is refused rather than acting on a marker
    // the other one has already changed.
    let restoring = store
        .claim_workspace_lifecycle(
            &workspace.identity,
            CrossProcessLockPurpose::WorkspaceArchiveChange,
        )
        .unwrap()
        .expect("a restore owns the archive lifecycle while it runs");
    assert!(
        store
            .claim_workspace_lifecycle(
                &workspace.identity,
                CrossProcessLockPurpose::WorkspaceRemoval,
            )
            .unwrap()
            .is_none(),
        "cleanup cannot remove the worktree of a chat being restored"
    );
    drop(restoring);

    store
        .write_chat_archived(&workspace.identity, false)
        .unwrap();
    assert!(workspace.path.exists());
}

fn reclaim_of(workspace: &ChatWorkspace) -> ArchivedChatReclaim<'_> {
    ArchivedChatReclaim {
        canonical_root: &workspace.canonical_root,
        identity: &workspace.identity,
        path: &workspace.path,
        branch: &workspace.branch,
        base_branch: &workspace.base_branch,
        base_oid: &workspace.base_oid,
        worktrees_on_demand: workspace.layout == WorkspaceLayout::Workspace,
        deleting: false,
    }
}

fn archived_catalog(workspace: &ChatWorkspace) -> std::path::PathBuf {
    let catalog = workspace
        .common_git_directory
        .join("seeddesk/mutator-provider-state")
        .join(&workspace.identity)
        .join(AgentModel::CodexSol.context_key())
        .join("cache/remote_plugin_catalog/full.json");
    write_file(&catalog, b"disposable catalog");
    catalog
}

#[test]
fn catalogs_wait_for_archive_ownership_and_process_exclusion() {
    // Presence survives every inherited copy. Keep unrelated tests' fork
    // windows out of this fixture and own the descendant that exercises it.
    seeddesk_test_seal::seal_test!();
    let (_temporary, _repository, workspace, store) = cleanup_fixture(67);
    let catalog = archived_catalog(&workspace);
    // An unarchived chat keeps its cache even when all claims are free.
    reclaim(&store, &workspace);
    assert!(catalog.exists());
    set_archived(&store, &workspace, true);
    let owner = store
        .claim_chat_ownership(
            &workspace.identity,
            CrossProcessLockPurpose::ChatOwnershipHost,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::Deferred,
        "a live owner or descendant must keep a retryable cleanup intent"
    );
    assert!(catalog.exists());
    drop(owner);
    let processes = store
        .claim_chat_process_presence(&workspace.identity)
        .unwrap()
        .unwrap();
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::Deferred,
        "a live owner or descendant must keep a retryable cleanup intent"
    );
    assert!(catalog.exists());
    let carrier = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
    drop(processes);
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::Deferred,
        "the descendant still owns its inherited presence"
    );
    assert!(catalog.exists());
    drop(carrier);
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::ArchivedWorkspaceRemoved
    );
    assert!(!catalog.exists());
}

/// The rebuildable caches of a chat's provider homes, and files beside them
/// that are the conversation or what resuming it needs.
fn archived_provider_caches(
    workspace: &ChatWorkspace,
) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
    let root = workspace
        .common_git_directory
        .join("seeddesk/mutator-provider-state")
        .join(&workspace.identity);
    let claude = root.join(AgentModel::ClaudeOpus55.context_key());
    let codex = root.join(AgentModel::CodexSol.context_key());
    let caches = vec![
        claude.join("plugins/marketplaces/claude-plugins-official/.git/HEAD"),
        codex.join("models_cache.json"),
        codex.join("cache/codex_apps_tools/7ae45e.json"),
    ];
    let kept = vec![
        claude.join("projects/-workspace/session.jsonl"),
        claude.join("plugins/known_marketplaces.json"),
        claude.join(".credentials.json"),
        codex.join("sessions/2026/10/rollout.jsonl"),
        codex.join("cache/codex_apps_server_info/7ae45e.json"),
        codex.join("logs_2.sqlite-wal"),
    ];
    for path in caches.iter().chain(&kept) {
        write_file(path, path.to_string_lossy().as_bytes());
    }
    (caches, kept)
}

fn provider_state_untouched(caches: &[std::path::PathBuf], kept: &[std::path::PathBuf]) -> bool {
    caches
        .iter()
        .chain(kept)
        .all(|path| std::fs::read(path).ok().as_deref() == Some(path.to_string_lossy().as_bytes()))
}

#[test]
fn provider_caches_wait_for_the_claims_catalogs_wait_for_and_the_conversation_stays() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(70);
    let (caches, kept) = archived_provider_caches(&workspace);
    reclaim(&store, &workspace);
    assert!(
        provider_state_untouched(&caches, &kept),
        "an unarchived chat keeps its caches"
    );
    set_archived(&store, &workspace, true);
    let owner = store
        .claim_chat_ownership(
            &workspace.identity,
            CrossProcessLockPurpose::ChatOwnershipHost,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::Deferred
    );
    assert!(provider_state_untouched(&caches, &kept), "a live owner");
    drop(owner);
    let processes = store
        .claim_chat_process_presence(&workspace.identity)
        .unwrap()
        .unwrap();
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::Deferred
    );
    assert!(
        provider_state_untouched(&caches, &kept),
        "a running provider"
    );
    drop(processes);
    let holder = store
        .claim_workspace_lifecycle(
            &workspace.identity,
            CrossProcessLockPurpose::WorkspaceRemoval,
        )
        .unwrap()
        .unwrap();
    set_archived(&store, &workspace, false);
    drop(holder);
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::Nothing
    );
    assert!(
        provider_state_untouched(&caches, &kept),
        "a pending restore"
    );
    assert!(!store.read_chat_archived(&workspace.identity));

    set_archived(&store, &workspace, true);
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::ArchivedWorkspaceRemoved
    );
    for cache in &caches {
        assert!(!cache.exists(), "{}", cache.display());
    }
    assert!(
        provider_state_untouched(&[], &kept),
        "the conversation stays"
    );
}

/// A Restore queued during a cleanup pass that leaves an unfinished fold folder is consumed without
/// restoring: the chat stays archived and the pass reports the refusal naming the folder.
#[test]
fn a_restore_queued_while_a_pass_leaves_a_fold_folder_is_not_applied() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(72);
    set_archived(&store, &workspace, true);
    let folder = journal_fold_dir(&workspace);
    let outcome = reclaim_archived_chat_observed(&store, reclaim_of(&workspace), || {
        store
            .write_chat_archived(&workspace.identity, false)
            .expect("a Restore during a cleanup waits as a request");
        write_file(folder.join("manifest.json"), b"{}");
    });
    let error = format!("{:#}", outcome.unwrap_err());
    assert!(error.contains(&folder.display().to_string()), "{error}");
    assert!(
        store.read_chat_archived(&workspace.identity),
        "the chat stays archived"
    );
    assert_no_archive_requests(&store, &workspace.identity);
}

/// The archived chat of these tests with an unfinished fold folder holding
/// only an interrupted copy, and a Restore waiting as a request.
fn chat_with_a_refused_restore_waiting(
    workspace: &ChatWorkspace,
    store: &ChatStore,
) -> std::path::PathBuf {
    set_archived(store, workspace, true);
    let folder = journal_fold_dir(workspace);
    write_file(folder.join("database.sqlite"), b"half a copy");
    write_file(
        store.archive_request_path(&workspace.identity),
        seeddesk_workflow::mutator_archive::ArchiveRequest::Restore.contents(),
    );
    folder
}

/// Refusing a waiting Restore does not end the pass: it still finishes the
/// fold the folder belongs to, and reports the refusal on the chat.
#[test]
fn a_pass_that_refuses_a_queued_restore_still_finishes_the_fold() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(73);
    let folder = chat_with_a_refused_restore_waiting(&workspace, &store);
    let error = format!(
        "{:#}",
        reclaim_archived_chat(&store, reclaim_of(&workspace)).unwrap_err()
    );
    assert!(error.contains("Restore was not applied"), "{error}");
    assert!(
        !folder.exists(),
        "the same pass finished the interrupted fold"
    );
    assert!(store.read_chat_archived(&workspace.identity));
    assert!(!store.archive_request_path(&workspace.identity).exists());
}

/// A settle path without chat reporting (e.g., window reconciliation) leaves a refused Restore
/// queued so the UI keeps showing the press and provider starts refuse with the reason until the
/// next cleanup pass consumes and reports it.
#[test]
fn a_settle_that_cannot_report_leaves_a_refused_restore_waiting() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(75);
    let folder = chat_with_a_refused_restore_waiting(&workspace, &store);
    let error = format!(
        "{:#}",
        store
            .settle_chat_archive_requests_if_free(&workspace.identity)
            .unwrap_err()
    );
    assert!(error.contains(&folder.display().to_string()), "{error}");
    assert!(
        store.archive_request_path(&workspace.identity).exists()
            || store
                .taken_archive_request_path(&workspace.identity)
                .exists(),
        "the Restore is still waiting"
    );
    let error = format!(
        "{:#}",
        reclaim_archived_chat(&store, reclaim_of(&workspace)).unwrap_err()
    );
    assert!(error.contains("Restore was not applied"), "{error}");
    assert!(store.read_chat_archived(&workspace.identity));
    assert_no_archive_requests(&store, &workspace.identity);
}

#[test]
fn a_pass_that_fails_after_refusing_a_queued_restore_still_reports_it() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(76);
    let catalog = archived_catalog(&workspace);
    chat_with_a_refused_restore_waiting(&workspace, &store);
    let directory = catalog.parent().unwrap();
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o500)).unwrap();
    let failed = reclaim_archived_chat(&store, reclaim_of(&workspace));
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let error = format!("{:#}", failed.unwrap_err());
    assert!(error.contains("Restore was not applied"), "{error}");
    assert!(store.read_chat_archived(&workspace.identity));
    assert!(!store.archive_request_path(&workspace.identity).exists());
}

#[test]
fn an_archive_press_after_a_refused_queued_restore_succeeds() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(74);
    chat_with_a_refused_restore_waiting(&workspace, &store);
    set_archived(&store, &workspace, true);
    assert!(store.read_chat_archived(&workspace.identity));
    assert_no_archive_requests(&store, &workspace.identity);
}

/// An unfinished fold of a provider database belongs to the archive reapers:
/// the chat is neither restored nor handed to a provider while its safety copy
/// folder exists, and both are told where that folder is.
#[test]
fn a_chat_with_an_unfinished_journal_fold_is_neither_restored_nor_started() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(71);
    set_archived(&store, &workspace, true);
    let folder = journal_fold_dir(&workspace);
    write_file(folder.join("manifest.json"), b"{}");
    let folder_name = folder.display().to_string();

    let refused = format!(
        "{:#}",
        store
            .write_chat_archived(&workspace.identity, false)
            .unwrap_err()
    );
    assert!(refused.contains(&folder_name), "{refused}");
    assert!(
        store.read_chat_archived(&workspace.identity),
        "it stays archived"
    );
    assert!(!store.archive_request_path(&workspace.identity).exists());

    let profile = tempfile::tempdir().unwrap();
    let refused = format!(
        "{:#}",
        crate::agents::ProviderState::prepare(&workspace, AgentModel::CodexSol, profile.path())
            .err()
            .expect("no provider gets the state")
    );
    assert!(refused.contains(&folder_name), "{refused}");

    std::fs::remove_dir_all(&folder).unwrap();
    set_archived(&store, &workspace, false);
    assert!(!store.read_chat_archived(&workspace.identity));
    crate::agents::ProviderState::prepare(&workspace, AgentModel::CodexSol, profile.path())
        .unwrap();
}

/// With Keep worktree selected on Archive, window cleanup leaves the checkout and its last-run
/// artifacts untouched until the choice is revoked, then reclaims it normally.
#[test]
fn a_kept_worktree_survives_archiving_until_the_choice_is_taken_back() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(66);
    let catalog = archived_catalog(&workspace);
    let measurement = workspace.path.join("measurement.json");
    write_file(&measurement, b"{}");
    store
        .write_chat_keep_worktree(&workspace.identity, true)
        .unwrap();
    assert!(store.read_chat_keep_worktree(&workspace.identity));
    set_archived(&store, &workspace, true);

    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::Nothing
    );
    assert!(
        !catalog.exists(),
        "kept worktrees still retire catalog snapshots"
    );
    assert!(
        measurement.exists(),
        "a kept checkout keeps what no commit has"
    );
    assert!(
        store.read_chat_archived(&workspace.identity),
        "the chat is archived all the same"
    );

    store
        .write_chat_keep_worktree(&workspace.identity, false)
        .unwrap();
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::ArchivedWorkspaceRemoved
    );
    assert!(!workspace.path.exists());
}

/// The merge-manager daemon reclaims archived checkouts without updating the chat store, so a pass
/// finding the checkout already gone must still report it reclaimed rather than no-op or the window
/// never learns it was removed.
#[test]
fn a_checkout_another_reaper_already_removed_is_reported_reclaimed() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(69);
    set_archived(&store, &workspace, true);
    // The first pass stands for the daemon's, which got there first.
    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::ArchivedWorkspaceRemoved
    );
    assert!(!workspace.path.exists());

    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::ArchivedWorkspaceRemoved,
        "a checkout found already removed is reported reclaimed"
    );
    assert!(store.read_chat_archived(&workspace.identity));
}

/// A restore that found another holder of the chat's lifecycle claim waits
/// as a request. A cleanup claimed after it settles the request before
/// deciding, so the chat is no longer archived and its checkout stays.
#[test]
fn a_cleanup_claimed_after_a_restore_request_keeps_the_checkout() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(64);
    let catalog = archived_catalog(&workspace);
    set_archived(&store, &workspace, true);
    // Another removal — an orphan-VM sweep, say — holds the claim, and lets
    // go without settling, as a crash would.
    let holder = store
        .claim_workspace_lifecycle(
            &workspace.identity,
            CrossProcessLockPurpose::WorkspaceRemoval,
        )
        .unwrap()
        .unwrap();
    store
        .write_chat_archived(&workspace.identity, false)
        .expect("a restore is never refused for a removal");
    drop(holder);
    assert!(
        store.archived_path(&workspace.identity).exists(),
        "the marker has not caught up with the restore"
    );

    assert_eq!(
        reclaim(&store, &workspace),
        WorkspaceCleanupOutcome::Nothing
    );
    assert!(
        catalog.exists(),
        "a waiting restore vetoes catalog cleanup too"
    );
    assert!(
        workspace.path.exists(),
        "a cleanup never removes the checkout of a chat whose restore was asked for"
    );
    assert!(!store.archived_path(&workspace.identity).exists());
    assert!(!store.archive_request_path(&workspace.identity).exists());
    assert!(!store.read_chat_archived(&workspace.identity));
}

#[test]
fn failed_catalog_cleanup_still_settles_a_restore_and_can_retry() {
    let (_temporary, _repository, workspace, store) = cleanup_fixture(68);
    let catalog = archived_catalog(&workspace);
    set_archived(&store, &workspace, true);
    let directory = catalog.parent().unwrap();
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o500)).unwrap();
    let failed = reclaim_archived_chat_observed(&store, reclaim_of(&workspace), || {
        set_archived(&store, &workspace, false);
    });
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(failed.is_err());
    assert!(!store.read_chat_archived(&workspace.identity));
    assert!(!store.archive_request_path(&workspace.identity).exists());
    assert_eq!(std::fs::read(&catalog).unwrap(), b"disposable catalog");
    assert!(workspace.path.exists());
    set_archived(&store, &workspace, true);
    reclaim(&store, &workspace);
    assert!(!catalog.exists());
}

/// Flake hunt report #0002: Restore pressed while the cleanup
/// was still finishing under the lifecycle claim was refused and never
/// stored. It is stored at once, and the cleanup applies it before it lets go.
#[test]
fn a_restore_pressed_during_a_cleanup_is_applied_when_the_cleanup_ends() {
    let (_temporary, repository, workspace, store) = cleanup_fixture(65);
    let catalog = archived_catalog(&workspace);
    set_archived(&store, &workspace, true);

    let outcome = reclaim_archived_chat_observed(&store, reclaim_of(&workspace), || {
        store
            .write_chat_archived(&workspace.identity, false)
            .expect("a restore is never refused for a running cleanup");
        assert!(
            !store.read_chat_archived(&workspace.identity),
            "the restore is the chat's state as soon as it is stored"
        );
        assert!(store.archived_path(&workspace.identity).exists());
    })
    .unwrap();
    assert_eq!(outcome, WorkspaceCleanupOutcome::ArchivedWorkspaceRemoved);
    assert!(!catalog.exists());
    assert!(!workspace.path.exists());
    assert!(
        !store.archived_path(&workspace.identity).exists(),
        "the cleanup applied the restore before letting go"
    );
    assert_no_archive_requests(&store, &workspace.identity);

    let restored = attach_or_recreate_workspace(&repository, &workspace).unwrap();
    assert!(
        restored.path.is_dir(),
        "the restored chat's checkout comes back from its branch"
    );
}

/// Guards against a stalled unsent-draft scan on a loaded host permanently cancelling empty-chat
/// deletion into an archive row: an exhausted time slice (simulated with zero slice; others use
/// HarnessClock) defers the decision to the next pass.
#[test]
fn a_draft_scan_out_of_time_defers_empty_chat_deletion_instead_of_cancelling_it() {
    seeddesk_test_seal::seal_test!();
    // Behaviour time stands still on the harness clock, so the deletion's
    // scan for unsent drafts never runs out of its time slice.
    let clock_directory = tempfile::tempdir().unwrap();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    let (_temporary, repository) = test_repository();
    let identity = "24242424242424242424242424242424";
    let plan = ChatWorkspace::plan_with_identity(&repository, 24, identity).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let mut recorder = store
        .create_recorder(&created_record_for_plan(identity, 24, &plan, false, 1))
        .unwrap();
    recorder
        .record(&TranscriptRecord::System {
            text: EMPTY_CHAT_STOPPED_MESSAGE.to_owned(),
            at_unix_ms: Some(2),
        })
        .unwrap();
    drop(recorder);
    store.request_empty_chat_deletion(identity).unwrap();
    assert_eq!(
        empty_chat_deletion_is_still_disposable(&store, identity, Duration::ZERO).unwrap(),
        EmptyChatDisposal::Undecided
    );
    let quiescence = store
        .claim_chat_quiescence(identity)
        .unwrap()
        .expect("deferred empty chat is quiescent");
    let lifecycle = store
        .claim_workspace_lifecycle(identity, CrossProcessLockPurpose::WorkspaceRemoval)
        .unwrap()
        .expect("deferred empty chat owns its lifecycle");
    let removal = || ArchivedWorkspaceRemoval {
        canonical_root: &repository,
        identity,
        path: &plan.path,
        branch: &plan.branch,
        base_branch: &plan.base_branch,
        base_oid: &plan.base_oid,
        worktrees_on_demand: true,
        process_exclusion: &quiescence._processes,
        lifecycle: &lifecycle,
    };
    assert_eq!(
        delete_empty_archived_chat_within(removal(), &store, Duration::ZERO).unwrap(),
        WorkspaceCleanupOutcome::Deferred
    );
    assert!(
        store.read_chat_deleting(identity),
        "the request stays pending"
    );
    assert!(store.log_path(identity).exists());
    assert_eq!(
        delete_empty_archived_chat(removal(), &store).unwrap(),
        WorkspaceCleanupOutcome::EmptyChatDeleted
    );
    assert!(!store.log_path(identity).exists());
}

#[test]
fn an_empty_chat_whose_folder_holds_the_persons_files_is_archived_not_deleted() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tempfile::tempdir().unwrap();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    let (_temporary, repository) = test_repository();
    let identity = "25252525252525252525252525252525";
    let plan = ChatWorkspace::plan_with_identity(&repository, 25, identity).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    drop(
        store
            .create_recorder(&created_record_for_plan(identity, 25, &plan, false, 1))
            .unwrap(),
    );
    fs::create_dir_all(plan.path.join("drafts")).unwrap();
    seeddesk_atomic_file::write(plan.path.join("drafts/script.md"), "the person's draft\n")
        .unwrap();
    seeddesk_atomic_file::write(plan.path.join("AGENTS.md"), "generated\n").unwrap();
    store.request_empty_chat_deletion(identity).unwrap();
    let quiescence = store
        .claim_chat_quiescence(identity)
        .unwrap()
        .expect("empty chat is quiescent");
    let lifecycle = store
        .claim_workspace_lifecycle(identity, CrossProcessLockPurpose::WorkspaceRemoval)
        .unwrap()
        .expect("empty chat owns its lifecycle");
    let removal = ArchivedWorkspaceRemoval {
        canonical_root: &repository,
        identity,
        path: &plan.path,
        branch: &plan.branch,
        base_branch: &plan.base_branch,
        base_oid: &plan.base_oid,
        worktrees_on_demand: true,
        process_exclusion: &quiescence._processes,
        lifecycle: &lifecycle,
    };
    assert_eq!(
        delete_empty_archived_chat(removal, &store).unwrap(),
        WorkspaceCleanupOutcome::EmptyChatDeletionCanceled
    );
    assert!(!store.read_chat_deleting(identity));
    assert!(store.read_chat_archived(identity));
    assert!(store.log_path(identity).exists());
    assert_eq!(
        fs::read_to_string(plan.path.join("drafts/script.md")).unwrap(),
        "the person's draft\n"
    );
}
