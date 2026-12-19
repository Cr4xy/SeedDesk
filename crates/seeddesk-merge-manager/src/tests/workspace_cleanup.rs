use super::*;
use seeddesk_workflow::mutator_archive::{
    archive_request_path, keep_worktree_path, recorded_open_worktrees,
    MUTATOR_CHAT_WORKTREES_SUFFIX,
};

#[track_caller]
fn mutator_worktree_storage_under(parent: &Path, repository: &Path) -> PathBuf {
    parent
        .join(seeddesk_workflow::worktree_storage::MUTATOR_WORKTREE_STORAGE_ROOT_NAME)
        .join(repository.file_name().unwrap())
}

#[track_caller]
fn default_mutator_storage(shared: &Shared) -> PathBuf {
    let repository = &shared.paths.repository_root;
    mutator_worktree_storage_under(repository.parent().unwrap(), repository)
}

fn mutator_chat_store(shared: &Shared) -> PathBuf {
    shared
        .paths
        .git_common_directory
        .join("seeddesk")
        .join(MUTATOR_CHAT_STORE_DIRECTORY)
}

#[track_caller]
fn prepare_mutator_storage_and_store(shared: &Shared, storage: &Path) -> PathBuf {
    fs::create_dir_all(storage).unwrap();
    seeddesk_workflow::worktree_storage::initialize_mutator_worktree_storage_marker(
        storage,
        &shared.paths.git_common_directory,
    )
    .unwrap();
    let store = mutator_chat_store(shared);
    fs::create_dir_all(&store).unwrap();
    store
}

#[track_caller]
fn write_mutator_chat_record(
    store: &Path,
    identity: &str,
    header: &serde_json::Value,
    archived: bool,
) {
    seeddesk_atomic_file::write(
        store.join(format!("{identity}{MUTATOR_CHAT_LOG_SUFFIX}")),
        format!("{header}\n"),
    )
    .unwrap();
    if archived {
        seeddesk_atomic_file::write(
            store.join(format!("{identity}{MUTATOR_CHAT_ARCHIVED_SUFFIX}")),
            "",
        )
        .unwrap();
    }
}

#[track_caller]
fn create_archived_mutator_workspace(
    shared: &Shared,
    identity: &str,
    chat_number: u64,
) -> (PathBuf, String, PathBuf) {
    let storage = default_mutator_storage(shared);
    create_mutator_workspace_in_storage(shared, identity, chat_number, &storage, true)
}

#[track_caller]
fn create_mutator_workspace_in_storage(
    shared: &Shared,
    identity: &str,
    chat_number: u64,
    storage: &Path,
    archived: bool,
) -> (PathBuf, String, PathBuf) {
    let repository = &shared.paths.repository_root;
    let store = prepare_mutator_storage_and_store(shared, storage);
    let worktree = storage.join(format!("chat-{chat_number}-{identity}"));
    let branch = format!("mutator/{identity}/chat-{chat_number}");
    let head = head_oid(repository);
    let base_branch = current_branch(repository);
    add_branch_worktree(repository, &worktree, &branch, &head);
    let header = serde_json::json!({
        "kind": "created",
        "schema": MUTATOR_CHAT_LOG_SCHEMA,
        "uuid": identity,
        "chat": chat_number,
        "agent": {"kind": "mixed"},
        "branch": &branch,
        "worktree": &worktree,
        "base_branch": base_branch,
        "base_oid": head,
        "created_unix_ms": 1,
    });
    write_mutator_chat_record(&store, identity, &header, archived);
    (worktree, branch, store)
}

#[track_caller]
fn worktree_admin_dir(worktree: &Path) -> PathBuf {
    PathBuf::from(git_stdout(worktree, ["rev-parse", "--absolute-git-dir"]).unwrap())
}

#[track_caller]
fn remove_workspace(
    shared: &Shared,
    identity: &str,
    header: &MutatorChatWorkspaceHeader,
) -> Result<bool> {
    let recorded = if header.worktrees_on_demand {
        recorded_open_worktrees(&mutator_chat_store(shared), identity).unwrap()
    } else {
        Vec::new()
    };
    remove_mutator_workspace(
        &shared.paths.repository_root,
        &shared.paths.git_common_directory,
        identity,
        header,
        &recorded,
    )
}

#[track_caller]
fn entries_left(directory: &Path) -> Vec<String> {
    let mut names = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[track_caller]
fn run_archived_cleanup(shared: &Shared, store: &Path, identity: &str) -> Result<bool> {
    clean_archived_mutator_chat(&archived_cleanup_of(shared, store, identity), || {})
}

#[track_caller]
fn acquire_owner_lock(store: &Path, identity: &str) -> MutatorWorkspaceClaim {
    let owner_path = store.join(format!("{identity}{MUTATOR_CHAT_OWNER_LOCK_SUFFIX}"));
    try_mutator_workspace_claim(&owner_path, CrossProcessLockPurpose::MutatorOwnerCleanup)
        .unwrap()
        .expect("the test agent owns its chat")
}

#[track_caller]
fn acquire_lifecycle_lock(store: &Path, identity: &str) -> MutatorWorkspaceClaim {
    try_mutator_workspace_claim(
        &store.join(format!("{identity}{MUTATOR_CHAT_WORKSPACE_LOCK_SUFFIX}")),
        CrossProcessLockPurpose::MutatorWorkspaceCleanup,
    )
    .unwrap()
    .expect("the chat's lifecycle is free")
}

#[track_caller]
fn write_archive_request(store: &Path, identity: &str, request: ArchiveRequest) {
    seeddesk_atomic_file::write(archive_request_path(store, identity), request.contents()).unwrap();
}

#[track_caller]
fn queue_chat_proposal(
    shared: &Shared,
    proposal_id: &str,
    worktree: &Path,
    base_oid: &str,
    identity: &str,
    chat_number: u64,
) {
    let mut proposal = test_proposal(
        proposal_id,
        worktree,
        base_oid,
        base_oid,
        ProposalStatus::Queued,
    );
    proposal.chat_id = format!("mutator/{identity}/chat-{chat_number}");
    shared
        .lock_state()
        .unwrap()
        .persistent
        .proposals
        .push(proposal);
}

#[track_caller]
fn run_cleanup_pass(shared: &Shared) {
    schedule_archived_mutator_workspace_cleanup(shared).unwrap();
    wait_for_cleanup_pass(shared);
}

#[track_caller]
fn run_cleanup_and_expect_removed(shared: &Shared, path: &Path) {
    schedule_archived_mutator_workspace_cleanup(shared).unwrap();
    wait_for_removal(shared, path);
}

#[track_caller]
fn is_worktree_registered(repository: &Path, worktree: &Path) -> bool {
    registered_worktree_paths(repository)
        .unwrap()
        .contains(worktree.as_os_str().as_bytes())
}

#[track_caller]
fn branch_exists(repository: &Path, branch: &str) -> bool {
    git_stdout(
        repository,
        ["rev-parse", "--verify", &format!("refs/heads/{branch}")],
    )
    .is_ok()
}

/// Waits until every cleanup worker a schedule started has finished, so what
/// the pass left in place is what it decided to leave.
#[track_caller]
fn wait_for_cleanup_pass(shared: &Shared) {
    let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
    assert!(
        shared
            .mutator_workspace_cleanup_workers
            .wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(guard),
                |active| { *active == 0 }
            )
            .is_some(),
        "a scheduled cleanup worker never finished"
    );
}

#[track_caller]
fn wait_for_removal(shared: &Shared, path: &Path) {
    wait_for_cleanup_pass(shared);
    assert!(
        !path.exists(),
        "archived resource {} was not removed",
        path.display()
    );
}

/// Schedules cleanup passes until one removes `path`: a pass reclaims a
/// checkout before the stores beside it, so some resources take two.
#[track_caller]
fn drive_archived_cleanup_until_removed(shared: &Shared, path: &Path) {
    for _ in 0..MAX_ARCHIVED_CLEANUP_PASSES {
        if !path.exists() {
            return;
        }
        run_cleanup_pass(shared);
    }
    assert!(
        !path.exists(),
        "archived resource {} was not removed by {MAX_ARCHIVED_CLEANUP_PASSES} reconciliations",
        path.display()
    );
}

/// More passes than any resource takes to reclaim.
const MAX_ARCHIVED_CLEANUP_PASSES: usize = 4;

#[track_caller]
fn acquire_process_presence_lock(store: &Path, identity: &str) -> HeldFlock {
    let process_path = store.join(format!("{identity}{MUTATOR_CHAT_PROCESS_LOCK_SUFFIX}"));
    let process = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&process_path)
        .unwrap();
    HeldFlock::acquire(
        process,
        LockMode::Shared,
        false,
        CrossProcessLockPurpose::ChatProcessPresence,
    )
    .unwrap()
    .expect("the process presence lock is free")
}

#[track_caller]
fn write_journal_fold_folder(shared: &Shared, identity: &str) -> PathBuf {
    let folder = shared
        .paths
        .git_common_directory
        .join("seeddesk/mutator-provider-state")
        .join(identity)
        .join(".seeddesk-journal-fold");
    fs::create_dir_all(&folder).unwrap();
    // An interrupted copy: the original was only read.
    seeddesk_atomic_file::write(folder.join("database.sqlite"), b"half a copy").unwrap();
    folder
}

#[track_caller]
fn write_remote_catalog(shared: &Shared, identity: &str) -> PathBuf {
    let path = shared
        .paths
        .git_common_directory
        .join("seeddesk/mutator-provider-state")
        .join(identity)
        .join("historic-model/cache/remote_plugin_catalog/full.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&path, b"disposable catalog snapshot").unwrap();
    path
}

#[track_caller]
fn write_mutator_build_proof(shared: &Shared, identity: &str) -> PathBuf {
    write_mutator_artifact_store(
        shared,
        identity,
        MUTATOR_BUILD_PROOF_DIRECTORY,
        "accepted-output",
    )
}

#[test]
fn daemon_discovers_checkpoint_and_recordless_vm_leftovers_in_both_layouts() {
    use seeddesk_workflow::worktree_storage::artifacts::{
        activate_chat_storage, chat_store, ChatStoreKind,
    };
    let fixture = TestManagerFixture::new();
    let identity = "00000000000000000000000000000075";
    let alternate = tempfile::tempdir().unwrap();
    let storage = mutator_worktree_storage_under(alternate.path(), fixture.repo());
    let (worktree, _, _) =
        create_mutator_workspace_in_storage(&fixture.shared, identity, 75, &storage, true);
    let common = &fixture.paths().git_common_directory;
    activate_chat_storage(common, &worktree, identity).unwrap();
    // Simulate an older process that already retired the checkout.
    remove_worktree(fixture.repo(), &worktree);
    let legacy =
        write_mutator_artifact_store(&fixture.shared, identity, "gate-checkpoints", "saved-step");
    let selected_vm = chat_store(common, identity, ChatStoreKind::Vm)
        .unwrap()
        .join(identity);
    fs::create_dir(&selected_vm).unwrap();
    seeddesk_atomic_file::write(selected_vm.join("guest.qcow2"), b"failed guest").unwrap();
    assert!(archived_mutator_artifacts_present(common, identity).unwrap());
    drive_archived_cleanup_until_removed(&fixture.shared, &selected_vm);
    assert!(!legacy.exists());
    assert!(!archived_mutator_artifacts_present(common, identity).unwrap());
    // The retained transcript and archive marker remain restoration inputs.
    assert!(common
        .join("seeddesk")
        .join(MUTATOR_CHAT_STORE_DIRECTORY)
        .join(format!("{identity}{MUTATOR_CHAT_LOG_SUFFIX}"))
        .exists());
}

#[test]
fn integration_placement_reserves_private_growth_on_each_actual_filesystem() {
    use seeddesk_workflow::worktree_storage::artifacts::{
        activate_chat_storage, ChatFilesystemUsage, CHAT_GROWTH_TARGET_BYTES,
    };
    let builder = TestManagerFixture::builder();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(builder.repo());
    let fixture = builder.build();
    let shared = &fixture.shared;
    let repository = &fixture.repository;
    let alternate = tempfile::tempdir_in("/dev/shm").unwrap();
    let storage = mutator_worktree_storage_under(alternate.path(), repository.path());
    let identity = "76767676767676767676767676767676";
    let (worktree, _, store) =
        create_mutator_workspace_in_storage(shared, identity, 76, &storage, false);
    let archive = store.join(format!("{identity}{MUTATOR_CHAT_ARCHIVED_SUFFIX}"));
    let transcript = store.join(format!("{identity}{MUTATOR_CHAT_LOG_SUFFIX}"));
    let mut header: serde_json::Value =
        serde_json::from_slice(&fs::read(&transcript).unwrap()).unwrap();
    header["created_unix_ms"] = seeddesk_core::clock::wall_unix_millis().into();
    seeddesk_atomic_file::write(&transcript, format!("{header}\n")).unwrap();
    let metadata = fs::metadata(&worktree).unwrap();
    let common_device = fs::metadata(&shared.paths.git_common_directory)
        .unwrap()
        .dev();
    assert_ne!(metadata.dev(), common_device);
    let gib = 1024 * 1024 * 1024;
    let usage = ChatFilesystemUsage {
        schema: 2,
        allocated_bytes: 7 * gib,
        filesystem_device: metadata.dev(),
        directory_inode: metadata.ino(),
        directory_ctime: metadata.ctime(),
        directory_ctime_nsec: metadata.ctime_nsec(),
        chat_allocated_bytes: None,
        filesystem_allocated_bytes: std::collections::BTreeMap::from([
            (metadata.dev(), 7 * gib),
            (common_device, 2 * gib),
        ]),
    };
    seeddesk_atomic_file::write(
        store.join(format!("{identity}.worktree-usage")),
        serde_json::to_vec(&usage).unwrap(),
    )
    .unwrap();
    let before = chat_growth_reservations(&shared.paths, std::slice::from_ref(&storage)).unwrap();
    assert_eq!(before[&metadata.dev()], 20 * gib);
    assert_eq!(before[&common_device], 20 * gib);
    activate_chat_storage(&shared.paths.git_common_directory, &worktree, identity).unwrap();
    let after = chat_growth_reservations(&shared.paths, std::slice::from_ref(&storage)).unwrap();
    assert_eq!(after[&metadata.dev()], 20 * gib);
    assert!(!after.contains_key(&common_device));
    seeddesk_atomic_file::write(
        store.join(format!("{identity}.worktree-usage")),
        b"interrupted observation",
    )
    .unwrap();
    assert_eq!(
        chat_growth_reservations(&shared.paths, std::slice::from_ref(&storage)).unwrap()
            [&metadata.dev()],
        CHAT_GROWTH_TARGET_BYTES
    );
    clock.advance(Duration::from_secs(30 * 60));
    assert_eq!(
        chat_growth_reservations(&shared.paths, std::slice::from_ref(&storage)).unwrap()
            [&metadata.dev()],
        CHAT_GROWTH_TARGET_BYTES / 2
    );
    seeddesk_atomic_file::write(&archive, "").unwrap();
    assert!(worktree.exists());
    assert!(
        chat_growth_reservations(&shared.paths, std::slice::from_ref(&storage))
            .unwrap()
            .is_empty()
    );
    remove_worktree(repository.path(), &worktree);
    assert!(chat_growth_reservations(&shared.paths, &[storage])
        .unwrap()
        .is_empty());
}

#[track_caller]
fn write_mutator_agent_cache(shared: &Shared, identity: &str) -> PathBuf {
    let cache = shared
        .paths
        .git_common_directory
        .join("seeddesk")
        .join(MUTATOR_AGENT_CACHE_DIRECTORY)
        .join(identity);
    fs::create_dir_all(cache.join("provider/nested")).unwrap();
    seeddesk_atomic_file::write(
        cache.join("provider/nested/reusable-cache-entry"),
        "large retained bytes\n",
    )
    .unwrap();
    cache
}

#[track_caller]
fn write_mutator_artifact_store(
    shared: &Shared,
    identity: &str,
    directory: &str,
    leaf: &str,
) -> PathBuf {
    let proof = shared
        .paths
        .git_common_directory
        .join("seeddesk")
        .join(directory)
        .join(identity);
    fs::create_dir_all(&proof).unwrap();
    seeddesk_atomic_file::write(proof.join(leaf), "large retained bytes\n").unwrap();
    proof
}

#[test]
fn archived_workspace_cleanup_accepts_only_the_current_identity_header() {
    let directory = tempfile::tempdir().unwrap();
    let identity = "00000000000000000000000000000001";
    let path = directory
        .path()
        .join(format!("{identity}{MUTATOR_CHAT_LOG_SUFFIX}"));
    let current = serde_json::json!({
        "kind": "created",
        "schema": MUTATOR_CHAT_LOG_SCHEMA,
        "uuid": identity,
        "chat": 7,
        "agent": {"kind": "single", "model": "codex-astra"},
        "branch": format!("mutator/{identity}/chat-7"),
        "worktree": format!("/tmp/chat-7-{identity}"),
        "base_branch": "main",
        "base_oid": "a".repeat(64),
        "workspace_deferred": true,
        "created_unix_ms": 1,
    });
    let write_and_read = |value: &serde_json::Value| {
        seeddesk_atomic_file::write(&path, format!("{value}\n")).unwrap();
        read_mutator_workspace_header(directory.path(), identity)
    };
    let parsed = write_and_read(&current).unwrap();
    assert_eq!(parsed.base_oid, "a".repeat(64));
    assert!(parsed._workspace_deferred);

    let mut eager = current.clone();
    eager.as_object_mut().unwrap().remove("workspace_deferred");
    assert!(
        !write_and_read(&eager).unwrap()._workspace_deferred,
        "identity records from before deferred workspaces remain readable"
    );

    // A chat that carries a repair from its start records no patch digest;
    // one opened on a stopped repair decision recorded a well-formed one.
    let mut repair = current.clone();
    repair["repair"] = serde_json::json!({"operation_id": "repair", "base_oid": "b".repeat(40)});
    let parsed = write_and_read(&repair).unwrap();
    assert!(parsed.repair.unwrap().diff_sha256.is_none());
    repair["repair"]["diff_sha256"] = serde_json::json!("c".repeat(64));
    assert!(write_and_read(&repair).is_ok());
    repair["repair"]["diff_sha256"] = serde_json::json!("not a digest");
    assert!(write_and_read(&repair).is_err());

    let mut incomplete = current.clone();
    incomplete.as_object_mut().unwrap().remove("agent");
    assert!(write_and_read(&incomplete).is_err());

    let mut unknown = current;
    unknown["owner_socket"] = serde_json::json!("removed.sock");
    assert!(write_and_read(&unknown).is_err());
}

#[test]
fn archived_schema_one_headers_keep_missing_models_unknown() {
    let directory = tempfile::tempdir().unwrap();
    let identity = "00000000000000000000000000000001";
    let path = directory
        .path()
        .join(format!("{identity}{MUTATOR_CHAT_LOG_SUFFIX}"));
    let legacy = serde_json::json!({
        "kind": "created", "schema": 1, "uuid": identity, "chat": 7,
        "backend": "codex", "branch": format!("mutator/{identity}/chat-7"),
        "worktree": format!("/tmp/chat-7-{identity}"), "base_branch": "main",
        "base_oid": "a".repeat(40), "created_unix_ms": 1
    });
    seeddesk_atomic_file::write(&path, format!("{legacy}\n")).unwrap();
    let parsed = read_mutator_workspace_header(directory.path(), identity).unwrap();
    assert!(parsed._agent.is_none());
    for (field, value, valid) in [
        ("model", serde_json::json!("codex-sol"), true),
        ("model", serde_json::json!("claude-opus"), false),
        ("model", serde_json::json!("invented-model"), false),
        ("backend", serde_json::json!("invented-provider"), false),
        ("schema", serde_json::json!(2), false),
        ("agent", serde_json::json!({"kind": "mixed"}), false),
        ("extra", serde_json::json!(true), false),
    ] {
        let mut value_record = legacy.clone();
        value_record[field] = value;
        seeddesk_atomic_file::write(&path, format!("{value_record}\n")).unwrap();
        assert_eq!(
            read_mutator_workspace_header(directory.path(), identity).is_ok(),
            valid
        );
    }
}

#[test]
fn archived_workspace_cleanup_refuses_an_unsafe_build_proof() {
    let fixture = TestManagerFixture::new();
    let identity = "00000000000000000000000000000004";
    let (worktree, _, store) = create_archived_mutator_workspace(&fixture.shared, identity, 4);
    let proof = write_mutator_build_proof(&fixture.shared, identity);
    fs::remove_file(proof.join("accepted-output")).unwrap();
    let outside = fixture.repo().join("outside-proof-target");
    seeddesk_atomic_file::write(&outside, "must survive\n").unwrap();
    std::os::unix::fs::symlink(&outside, proof.join("unsafe-link")).unwrap();
    let header = read_mutator_workspace_header(&store, identity).unwrap();

    let error = remove_workspace(&fixture.shared, identity, &header).unwrap_err();
    assert!(format!("{error:#}").contains("must be a regular file"));
    assert!(worktree.exists());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "must survive\n");

    fs::remove_file(proof.join("unsafe-link")).unwrap();
    seeddesk_atomic_file::write(proof.join("accepted-output"), "safe proof\n").unwrap();
    assert!(
        remove_workspace(&fixture.shared, identity, &header).unwrap(),
        "repairing the proof shape lets the same archived cleanup retry"
    );
    assert!(!proof.exists());
    assert!(!worktree.exists());
}

#[test]
fn archived_workspace_cleanup_accepts_a_marked_alternative_storage() {
    let fixture = TestManagerFixture::new();
    let alternative = tempfile::tempdir().unwrap();
    let storage = mutator_worktree_storage_under(alternative.path(), fixture.repo());
    fs::create_dir_all(&storage).unwrap();
    let identity = "00000000000000000000000000000005";
    let (worktree, _, store) =
        create_mutator_workspace_in_storage(&fixture.shared, identity, 5, &storage, true);
    let header = read_mutator_workspace_header(&store, identity).unwrap();

    assert!(remove_workspace(&fixture.shared, identity, &header).unwrap());
    assert!(!worktree.exists());
    assert!(storage.exists(), "cleanup retains the reusable marked base");
}

/// An archived chat created with a workspace: its directory holds a file
/// of the agent's own and, when `open` asks, its SeedDesk worktree; the
/// Mutator keeps the chat's private Git directory either way.
#[track_caller]
fn create_mutator_workspace_directory(
    shared: &Shared,
    identity: &str,
    chat_number: u64,
    open: bool,
    archived: bool,
) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let repository = &shared.paths.repository_root;
    let storage = default_mutator_storage(shared);
    let store = prepare_mutator_storage_and_store(shared, &storage);
    let directory = storage.join(format!("chat-{chat_number}-{identity}"));
    fs::create_dir_all(&directory).unwrap();
    seeddesk_atomic_file::write(directory.join("notes.txt"), "the agent's own\n").unwrap();
    // What the Mutator generates there: its instructions and Makefile, and
    // the agent sandbox's private tool state.
    seeddesk_atomic_file::write(directory.join("AGENTS.md"), "generated\n").unwrap();
    seeddesk_atomic_file::write(directory.join("Makefile"), "generated\n").unwrap();
    fs::create_dir_all(directory.join(".sandbox/cargo")).unwrap();
    let kept = shared
        .paths
        .git_common_directory
        .join("worktrees")
        .join(directory.file_name().unwrap());
    fs::create_dir_all(&kept).unwrap();
    seeddesk_atomic_file::write(kept.join("locked"), "kept\n").unwrap();
    let branch = format!("mutator/{identity}/chat-{chat_number}");
    let head = head_oid(repository);
    let worktree = directory.join("SeedDesk");
    if open {
        add_branch_worktree(repository, &worktree, &branch, &head);
        // The record the Mutator writes once it opened the worktree.
        seeddesk_atomic_file::write(
            store.join(format!("{identity}{MUTATOR_CHAT_WORKTREES_SUFFIX}")),
            serde_json::json!({
                "schema": 1,
                "worktrees": [{
                    "repository": "SeedDesk",
                    "start_oid": &head,
                    "base_branch": "main",
                    "base_oid": &head,
                    "opened": true,
                }],
            })
            .to_string(),
        )
        .unwrap();
    }
    let base_branch = current_branch(repository);
    let header = serde_json::json!({
        "kind": "created",
        "schema": MUTATOR_CHAT_LOG_SCHEMA,
        "uuid": identity,
        "chat": chat_number,
        "agent": {"kind": "mixed"},
        "branch": &branch,
        "worktree": &directory,
        "base_branch": base_branch,
        "base_oid": head,
        "workspace_deferred": true,
        "worktrees_on_demand": true,
        "created_unix_ms": 1,
    });
    write_mutator_chat_record(&store, identity, &header, archived);
    (directory, worktree, kept, store)
}

/// Archived workspace chat fixture holding both asset clones: `opened` has a worktree registered
/// under the workspace name as Mutator does, while `reserved` has only the directory reserved by
/// its sandbox.
struct ArchivedChatWithAssetWorktree {
    directory: PathBuf,
    store: PathBuf,
    branch: String,
    opened: PathBuf,
    reserved: PathBuf,
    worktree: PathBuf,
    registered: PathBuf,
    reservation: PathBuf,
    names: Vec<seeddesk_asset_repositories::RepositoryName>,
}

#[track_caller]
fn archived_chat_with_asset_worktree(
    shared: &Shared,
    locations: &seeddesk_asset_repositories::Locations,
    identity: &str,
    number: u64,
) -> ArchivedChatWithAssetWorktree {
    use seeddesk_asset_repositories::holds::{self, Binding, HoldKind};
    let (directory, _, _, store) =
        create_mutator_workspace_directory(shared, identity, number, false, true);
    let leaf = directory.file_name().unwrap().to_owned();
    let branch = format!("mutator/{identity}/chat-{number}");
    let mut clones = Vec::new();
    let mut names = Vec::new();
    for name in ["opened", "reserved"] {
        let (name, clone) = init_empty_asset_clone(locations, name);
        holds::hold(
            locations,
            &name,
            HoldKind::ChatWorktree,
            identity,
            Binding::Durable,
            1,
        )
        .unwrap();
        clones.push(clone);
        names.push(name);
    }
    let opened = clones[0].clone();
    let worktree = directory.join("opened");
    git_as_test_author(
        &opened,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            &worktree.to_string_lossy(),
        ],
    );
    let registered = opened.join(".git/worktrees").join(&leaf);
    fs::rename(opened.join(".git/worktrees/opened"), &registered).unwrap();
    seeddesk_atomic_file::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", registered.display()),
    )
    .unwrap();
    let reserved = clones[1].clone();
    let reservation = reserved.join(".git/worktrees").join(&leaf);
    fs::create_dir_all(&reservation).unwrap();
    ArchivedChatWithAssetWorktree {
        directory,
        store,
        branch,
        opened,
        reserved,
        worktree,
        registered,
        reservation,
        names,
    }
}

/// Daemon cleanup (without Mutator) removes asset worktrees, reserved Git dirs, and clone holds
/// while keeping branches; a symlink where a worktree belongs must not delete or unregister another
/// chat's worktree.
#[test]
fn an_archived_workspace_chat_leaves_nothing_in_the_asset_repositories() {
    use seeddesk_asset_repositories::{holds, Locations};
    let home = TempDir::new().unwrap();
    let locations = Locations::under_home(home.path());
    let fixture = TestManagerFixture::builder().build_with(|paths, _| {
        paths.asset_repositories = Some(locations.clone());
    });
    let identity = "00000000000000000000000000000023";
    let chat = archived_chat_with_asset_worktree(&fixture.shared, &locations, identity, 23);
    // Another chat's worktree of the reserved clone, outside this chat's
    // folder, and what this chat's agent can make: a reservation naming no
    // worktree and a link to that other worktree in its own folder.
    let other = home.path().join("other/reserved");
    git_as_test_author(
        &chat.reserved,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "mutator/00000000000000000000000000000024/chat-24",
            &other.to_string_lossy(),
        ],
    );
    seeddesk_atomic_file::write(other.join("untracked"), "the other chat's\n").unwrap();
    seeddesk_atomic_file::write(chat.reservation.join("gitdir"), "/nowhere/.git\n").unwrap();
    std::os::unix::fs::symlink(&other, chat.directory.join("reserved")).unwrap();

    assert!(run_archived_cleanup(&fixture.shared, &chat.store, identity).unwrap());
    assert!(!chat.worktree.exists(), "the chat's worktree is reclaimed");
    assert_eq!(
        entries_left(&chat.directory),
        ["notes.txt", "reserved"],
        "what the chat's agent saved stays, its link unfollowed"
    );
    assert!(fs::symlink_metadata(chat.directory.join("reserved"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(!chat.registered.exists() && !chat.reservation.exists());
    assert!(
        !git_as_test_author(&chat.opened, &["worktree", "list", "--porcelain"])
            .contains(&*chat.worktree.to_string_lossy()),
        "the clone no longer names the chat's worktree"
    );
    assert!(
        git_as_test_author(&chat.opened, &["rev-parse", "--verify", &chat.branch]).len() == 40,
        "the branch, which is the chat's work, is kept"
    );
    for name in &chat.names {
        assert!(holds::holds(&locations, name).unwrap().is_empty());
    }
    assert_eq!(
        fs::read_to_string(other.join("untracked")).unwrap(),
        "the other chat's\n"
    );
    assert!(
        git_as_test_author(&chat.reserved, &["worktree", "list", "--porcelain"])
            .contains(&*other.to_string_lossy()),
        "the other chat's worktree is still registered"
    );
}

/// Security guard: cleanup leaves old-layout checkouts, workspace dirs, and asset worktrees
/// untouched (and still registered with Git) under a storage base writable by other accounts until
/// it is private again.
#[test]
fn archived_chats_below_a_base_others_can_change_keep_everything() {
    use seeddesk_asset_repositories::Locations;
    use std::os::unix::fs::PermissionsExt;
    let home = TempDir::new().unwrap();
    let locations = Locations::under_home(home.path());
    let fixture = TestManagerFixture::builder().build_with(|paths, _| {
        paths.asset_repositories = Some(locations.clone());
    });
    let old_layout = "00000000000000000000000000000025";
    let (checkout, _, store) = create_archived_mutator_workspace(&fixture.shared, old_layout, 25);
    let workspace = "00000000000000000000000000000026";
    let chat = archived_chat_with_asset_worktree(&fixture.shared, &locations, workspace, 26);
    let base = fixture.repo().parent().unwrap().to_path_buf();

    fs::set_permissions(&base, fs::Permissions::from_mode(0o777)).unwrap();
    for identity in [old_layout, workspace] {
        let error = run_archived_cleanup(&fixture.shared, &store, identity).unwrap_err();
        assert!(format!("{error:#}").contains("chmod o-w"), "{error:#}");
    }
    assert!(checkout.join(".git").exists());
    assert!(is_worktree_registered(fixture.repo(), &checkout));
    assert!(chat.directory.join("notes.txt").is_file());
    assert!(chat.worktree.join(".git").is_file());
    assert!(chat.registered.is_dir() && chat.reservation.is_dir());
    assert!(
        git_as_test_author(&chat.opened, &["worktree", "list", "--porcelain"])
            .contains(&*chat.worktree.to_string_lossy()),
        "the asset repository worktree is still registered"
    );

    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    for identity in [old_layout, workspace] {
        assert!(run_archived_cleanup(&fixture.shared, &store, identity).unwrap());
    }
    assert!(!checkout.exists());
    assert!(!is_worktree_registered(fixture.repo(), &checkout));
    assert!(!chat.worktree.exists());
    assert_eq!(entries_left(&chat.directory), ["notes.txt"]);
    assert!(!chat.registered.exists() && !chat.reservation.exists());
}

/// Cleanup removes a workspace chat's worktree, Mutator-generated files, and kept private Git dir
/// while preserving user/agent files, removing the workspace directory once nothing else remains.
#[test]
fn archived_workspace_chats_lose_their_worktree_and_kept_git_directory_but_not_saved_files() {
    let fixture = TestManagerFixture::new();
    for (identity, number, open) in [
        ("00000000000000000000000000000021", 21, true),
        ("00000000000000000000000000000022", 22, false),
    ] {
        let (directory, worktree, kept, store) =
            create_mutator_workspace_directory(&fixture.shared, identity, number, open, false);
        let header = read_mutator_workspace_header(&store, identity).unwrap();
        assert!(header.worktrees_on_demand);
        assert!(remove_workspace(&fixture.shared, identity, &header).unwrap());
        assert_eq!(
            entries_left(&directory),
            ["notes.txt"],
            "only what the chat's agent saved is left"
        );
        assert_eq!(
            fs::read_to_string(directory.join("notes.txt")).unwrap(),
            "the agent's own\n"
        );
        assert!(
            !kept.exists(),
            "the kept private Git directory goes with it"
        );
        assert!(
            !is_worktree_registered(fixture.repo(), &worktree),
            "Git no longer holds the worktree's checkout"
        );
        if open {
            assert!(
                branch_exists(fixture.repo(), &format!("mutator/{identity}/chat-{number}")),
                "the branch, which is the chat's work, is kept"
            );
        }
        assert!(!remove_workspace(&fixture.shared, identity, &header).unwrap());
        assert!(directory.join("notes.txt").is_file());
        fs::remove_file(directory.join("notes.txt")).unwrap();
        assert!(remove_workspace(&fixture.shared, identity, &header).unwrap());
        assert!(!directory.exists());
        assert!(!remove_workspace(&fixture.shared, identity, &header).unwrap());
    }
}

/// A read-only asset repository snapshot like the ones a chat's gate keeps
/// below its checkout's `target/` (`scripts/asset_repository_pins.py`).
#[track_caller]
fn keep_read_only_snapshot(checkout: &Path) {
    let snapshot = checkout.join("target/app-repository-snapshots/apps/0123abcd");
    fs::create_dir_all(snapshot.join("app")).unwrap();
    seeddesk_atomic_file::write(snapshot.join("app/Cargo.toml"), "[package]\n").unwrap();
    for directory in [snapshot.join("app"), snapshot] {
        fs::set_permissions(
            &directory,
            std::os::unix::fs::PermissionsExt::from_mode(0o555),
        )
        .unwrap();
    }
}

/// Models an interrupted `git worktree remove` (Git deletes in directory order, so `.git` may
/// remain or be gone and registration is removed unless Git stopped first); returns the private Git
/// dir.
#[track_caller]
fn stop_removal_partway(checkout: &Path, link_left: bool, registration_left: bool) -> PathBuf {
    let link = checkout.join(".git");
    let private = PathBuf::from(
        fs::read_to_string(&link)
            .unwrap()
            .trim()
            .strip_prefix("gitdir: ")
            .unwrap(),
    );
    if !registration_left {
        fs::remove_dir_all(&private).unwrap();
    }
    if !link_left {
        fs::remove_file(&link).unwrap();
    }
    private
}

/// Read-only gate snapshots do not block removing an archived checkout or workspace, and leftovers
/// from a partial Git worktree removal are reclaimed rather than refused in both layouts.
#[test]
fn archived_checkouts_with_read_only_snapshots_or_a_stopped_removal_are_reclaimed() {
    let fixture = TestManagerFixture::new();
    let mut number = 30;
    for (link_left, registration_left) in
        [(true, true), (false, false), (true, false), (false, true)]
    {
        for workspace in [true, false] {
            number += 1;
            let identity = format!("{number:032}");
            let (removed, checkout, store) = if workspace {
                let (directory, worktree, _kept, store) = create_mutator_workspace_directory(
                    &fixture.shared,
                    &identity,
                    number,
                    true,
                    false,
                );
                (directory, worktree, store)
            } else {
                let (worktree, _branch, store) =
                    create_archived_mutator_workspace(&fixture.shared, &identity, number);
                (worktree.clone(), worktree, store)
            };
            keep_read_only_snapshot(&checkout);
            let private = stop_removal_partway(&checkout, link_left, registration_left);
            let header = read_mutator_workspace_header(&store, &identity).unwrap();
            let shape = format!(
                "workspace {workspace}, link left {link_left}, registration left {registration_left}"
            );

            assert!(
                remove_workspace(&fixture.shared, &identity, &header).unwrap(),
                "{shape}"
            );
            assert!(!checkout.exists(), "{shape}");
            if workspace {
                assert_eq!(entries_left(&removed), ["notes.txt"], "{shape}");
            } else {
                assert!(!removed.exists(), "{shape}");
            }
            assert!(!private.exists(), "{shape}");
            assert!(
                !is_worktree_registered(fixture.repo(), &checkout),
                "{shape}"
            );
            assert!(
                branch_exists(fixture.repo(), &format!("mutator/{identity}/chat-{number}")),
                "the branch, which is the chat's work, is kept: {shape}"
            );
        }
    }
}

#[test]
fn an_unreadable_chat_is_reported_once_per_problem() {
    let problems = ChatCleanupProblems::default();
    let first = "00000000000000000000000000000001";
    let second = "00000000000000000000000000000002";
    assert!(problems.report(first, "unreadable".to_owned()));
    assert!(!problems.report(first, "unreadable".to_owned()));
    assert!(problems.report(second, "unreadable".to_owned()));
    assert!(problems.report(first, "refused".to_owned()));
    assert!(!problems.report(first, "refused".to_owned()));

    let fixture = TestManagerFixture::new();
    let identity = "00000000000000000000000000000009";
    let (worktree, _, store) = create_archived_mutator_workspace(&fixture.shared, identity, 9);
    let log = store.join(format!("{identity}{MUTATOR_CHAT_LOG_SUFFIX}"));
    let mut header: serde_json::Value =
        serde_json::from_str(fs::read_to_string(&log).unwrap().trim_end()).unwrap();
    header["owner_socket"] = serde_json::json!("removed.sock");
    seeddesk_atomic_file::write(&log, format!("{header}\n")).unwrap();
    let error = read_mutator_workspace_header(&store, identity).unwrap_err();
    let reported =
        format!("merge-manager could not read archived Mutator chat {identity}: {error:#}");

    for _ in 0..2 {
        run_cleanup_pass(&fixture.shared);
    }
    assert!(
        !fixture
            .shared
            .chat_cleanup_problems
            .report(identity, reported),
        "the passes already named this chat's problem"
    );
    assert!(
        worktree.exists(),
        "a chat the manager cannot read keeps its worktree"
    );
}

#[test]
fn archived_workspace_cleanup_refuses_an_unmarked_default_storage() {
    let fixture = TestManagerFixture::new();
    let identity = "00000000000000000000000000000008";
    let (worktree, _, store) = create_archived_mutator_workspace(&fixture.shared, identity, 8);
    let marker = worktree
        .parent()
        .unwrap()
        .join(seeddesk_workflow::worktree_storage::MUTATOR_WORKTREE_STORAGE_MARKER_NAME);
    fs::remove_file(marker).unwrap();
    let header = read_mutator_workspace_header(&store, identity).unwrap();

    let error = remove_workspace(&fixture.shared, identity, &header).unwrap_err();
    assert!(format!("{error:#}").contains("open Mutator worktree storage marker"));
    assert!(worktree.exists());
}

#[test]
fn manager_cleans_archived_workspaces_only_after_merge_and_agent_finish() {
    let fixture = TestManagerFixture::new();
    let shared = &fixture.shared;
    let common = &fixture.paths().git_common_directory;

    let free_identity = "00000000000000000000000000000001";
    let (free_worktree, free_branch, _) =
        create_archived_mutator_workspace(shared, free_identity, 1);
    let free_catalog = write_remote_catalog(shared, free_identity);
    let free_proof = write_mutator_build_proof(shared, free_identity);
    let free_lab = write_mutator_artifact_store(
        shared,
        free_identity,
        MUTATOR_VM_LAB_DIRECTORY,
        "diagnostic-output",
    );
    let free_baseline = write_mutator_artifact_store(
        shared,
        free_identity,
        MUTATOR_VM_BASELINE_DIRECTORY,
        "canonical-output",
    );
    let free_agent_cache = write_mutator_agent_cache(shared, free_identity);
    assert!(archived_mutator_artifacts_present(common, free_identity).unwrap());
    run_cleanup_and_expect_removed(shared, &free_worktree);
    assert!(
        !free_proof.exists(),
        "the daemon retires the archived chat's build proof with its worktree"
    );
    assert!(!free_catalog.exists());
    assert!(!free_lab.exists());
    assert!(!free_baseline.exists());
    assert!(!free_agent_cache.exists());
    assert!(!archived_mutator_artifacts_present(common, free_identity).unwrap());
    assert_eq!(
        ref_oid(fixture.repo(), &format!("refs/heads/{free_branch}")),
        fixture.base_oid,
        "cleanup retains the committed branch for restoration"
    );
    fs::create_dir(&free_proof).unwrap();
    seeddesk_atomic_file::write(
        free_proof.join("older-proof"),
        "an older reaper stranded these bytes\n",
    )
    .unwrap();
    let stranded_agent_cache = write_mutator_agent_cache(shared, free_identity);
    drive_archived_cleanup_until_removed(shared, &stranded_agent_cache);
    assert!(
        !free_proof.exists(),
        "the archive lifecycle also retires stores stranded after checkout removal"
    );
    assert!(
        !stranded_agent_cache.exists(),
        "the archive lifecycle also retires provider caches stranded after checkout removal"
    );

    let backlog_catalog = write_remote_catalog(shared, free_identity);
    assert!(!free_worktree.exists());
    assert!(!is_worktree_registered(fixture.repo(), &free_worktree));
    drive_archived_cleanup_until_removed(shared, &backlog_catalog);
    assert!(!archived_mutator_artifacts_present(common, free_identity).unwrap());

    let stale_identity = "00000000000000000000000000000005";
    let (stale_worktree, _, _) = create_archived_mutator_workspace(shared, stale_identity, 5);
    let stale_administration = worktree_admin_dir(&stale_worktree);
    let stale_proof = write_mutator_build_proof(shared, stale_identity);
    fs::remove_dir_all(&stale_worktree).unwrap();
    assert!(stale_administration.exists());
    drive_archived_cleanup_until_removed(shared, &stale_proof);
    wait_for_removal(shared, &stale_administration);

    let metadata_only_identity = "00000000000000000000000000000007";
    let (metadata_only_worktree, _, _) =
        create_archived_mutator_workspace(shared, metadata_only_identity, 7);
    let metadata_only_administration = worktree_admin_dir(&metadata_only_worktree);
    fs::remove_dir_all(&metadata_only_worktree).unwrap();
    run_cleanup_and_expect_removed(shared, &metadata_only_administration);

    let queued_identity = "00000000000000000000000000000002";
    let (queued_worktree, _, _) = create_archived_mutator_workspace(shared, queued_identity, 2);
    let queued_catalog = write_remote_catalog(shared, queued_identity);
    let queued_proof = write_mutator_build_proof(shared, queued_identity);
    queue_chat_proposal(
        shared,
        "queued-mutator",
        &queued_worktree,
        &fixture.base_oid,
        queued_identity,
        2,
    );
    run_cleanup_pass(shared);
    assert!(queued_catalog.exists());
    assert!(
        queued_worktree.exists(),
        "approved manager work retains its archived source workspace"
    );
    assert!(
        queued_proof.exists(),
        "approved manager work retains the build proof until archive cleanup"
    );
    fixture.state().persistent.proposals[0].status = ProposalStatus::Landed {
        canonical_oid: fixture.base_oid.clone(),
    };
    run_cleanup_and_expect_removed(shared, &queued_worktree);
    assert!(!queued_catalog.exists());
    assert!(!queued_proof.exists());

    let owned_identity = "00000000000000000000000000000003";
    let (owned_worktree, _, store) = create_archived_mutator_workspace(shared, owned_identity, 3);
    let owned_catalog = write_remote_catalog(shared, owned_identity);
    let owned_proof = write_mutator_build_proof(shared, owned_identity);
    let owner = acquire_owner_lock(&store, owned_identity);
    run_cleanup_pass(shared);
    assert!(owned_catalog.exists());
    assert!(
        owned_worktree.exists(),
        "a live agent retains its archived workspace"
    );
    assert!(owned_proof.exists());
    drop(owner);
    run_cleanup_and_expect_removed(shared, &owned_worktree);
    assert!(!owned_catalog.exists());
    assert!(!owned_proof.exists());

    let processing_identity = "00000000000000000000000000000004";
    let (processing_worktree, _, processing_store) =
        create_archived_mutator_workspace(shared, processing_identity, 4);
    let processing_catalog = write_remote_catalog(shared, processing_identity);
    let processing_cache = write_mutator_agent_cache(shared, processing_identity);
    let process = acquire_process_presence_lock(&processing_store, processing_identity);
    run_cleanup_pass(shared);
    assert!(
        processing_worktree.exists(),
        "a provider or build process retains the archived worktree after its host exits"
    );
    assert!(
        processing_cache.exists(),
        "the process fence also retains provider cache data still in use"
    );
    assert!(processing_catalog.exists());
    process.release().unwrap();
    run_cleanup_and_expect_removed(shared, &processing_worktree);
    assert!(!processing_catalog.exists());
    assert!(!processing_cache.exists());
}

#[track_caller]
fn archived_cleanup_of(
    shared: &Shared,
    store: &Path,
    identity: &str,
) -> ArchivedMutatorChatCleanup {
    ArchivedMutatorChatCleanup {
        chat_store: store.to_path_buf(),
        identity: identity.to_owned(),
        header: read_mutator_workspace_header(store, identity).unwrap(),
        repository_root: shared.paths.repository_root.clone(),
        git_common_directory: shared.paths.git_common_directory.clone(),
        asset_repositories: shared.paths.asset_repositories.clone(),
    }
}

/// Restore pressed while cleanup holds the lifecycle claim must succeed: Mutator writes an archive
/// request beside the marker, which cleanup honors before and during removal.
#[test]
fn the_daemon_cleanup_honours_a_restore_requested_before_or_during_it() {
    let fixture = TestManagerFixture::new();
    let shared = &fixture.shared;

    let kept = "00000000000000000000000000000081";
    let (kept_worktree, _, store) = create_archived_mutator_workspace(shared, kept, 81);
    let kept_catalog = write_remote_catalog(shared, kept);
    let kept_marker = store.join(format!("{kept}{MUTATOR_CHAT_ARCHIVED_SUFFIX}"));
    write_archive_request(&store, kept, ArchiveRequest::Restore);
    assert!(!mutator_chat_archived(&store, kept).unwrap());
    assert!(!run_archived_cleanup(shared, &store, kept).unwrap());
    assert!(
        kept_worktree.exists(),
        "a chat whose restore was asked for keeps its checkout"
    );
    assert!(kept_catalog.exists());
    assert!(!kept_marker.exists());
    assert!(!archive_request_path(&store, kept).exists());

    let restored = "00000000000000000000000000000082";
    let (restored_worktree, _, store) = create_archived_mutator_workspace(shared, restored, 82);
    let restored_catalog = write_remote_catalog(shared, restored);
    let restored_marker = store.join(format!("{restored}{MUTATOR_CHAT_ARCHIVED_SUFFIX}"));
    let cleanup = archived_cleanup_of(shared, &store, restored);
    assert!(clean_archived_mutator_chat(&cleanup, || {
        // The Mutator found this removal holding the claim and left the
        // press for it.
        write_archive_request(&store, restored, ArchiveRequest::Restore);
        assert!(!mutator_chat_archived(&store, restored).unwrap());
        assert!(restored_marker.exists());
    })
    .unwrap());
    assert!(!restored_catalog.exists());
    assert!(!restored_worktree.exists());
    assert!(
        !restored_marker.exists(),
        "the cleanup applied the restore before letting go"
    );
    assert!(!archive_request_path(&store, restored).exists());

    // Archiving while a cleanup holds the chat is applied the same way, with
    // a marker the Mutator reads as its own.
    write_archive_request(&store, restored, ArchiveRequest::Archive);
    let lifecycle = acquire_lifecycle_lock(&store, restored);
    settle_mutator_archive_requests(&store, restored, &lifecycle).unwrap();
    assert!(trusted_mutator_archive_marker(&restored_marker).unwrap());
    assert_eq!(
        fs::metadata(&restored_marker).unwrap().mode() & 0o777,
        0o600
    );
    assert!(!archive_request_path(&store, restored).exists());
}

/// With Keep worktree on Archive set, neither scheduled passes nor workers remove the checkout or
/// its build proof; clearing the choice hands it back to ordinary cleanup.
#[test]
fn the_daemon_cleanup_leaves_a_kept_worktree_until_the_choice_is_cleared() {
    let fixture = TestManagerFixture::new();
    let shared = &fixture.shared;

    let identity = "00000000000000000000000000000083";
    let (worktree, _, store) = create_archived_mutator_workspace(shared, identity, 83);
    let catalog = write_remote_catalog(shared, identity);
    let proof = write_mutator_build_proof(shared, identity);
    seeddesk_atomic_file::write(keep_worktree_path(&store, identity), "").unwrap();

    run_cleanup_pass(shared);
    assert!(!run_archived_cleanup(shared, &store, identity).unwrap());
    assert!(
        !catalog.exists(),
        "keeping a checkout does not retain downloaded catalogs"
    );
    assert!(worktree.exists(), "a kept chat's checkout stays");
    assert!(proof.exists(), "the kept build proof stays too");
    assert!(mutator_chat_archived(&store, identity).unwrap());

    fs::remove_file(keep_worktree_path(&store, identity)).unwrap();
    drive_archived_cleanup_until_removed(shared, &worktree);
    drive_archived_cleanup_until_removed(shared, &proof);
}

#[test]
fn cleanup_completion_releases_the_owner_before_publishing_a_free_worker() {
    let fixture = TestManagerFixture::new();
    let shared = &fixture.shared;
    let identity = "00000000000000000000000000000084";
    let (_, _, store) = create_archived_mutator_workspace(shared, identity, 84);
    let owner_path = store.join(format!("{identity}{MUTATOR_CHAT_OWNER_LOCK_SUFFIX}"));
    let owner = acquire_owner_lock(&store, identity);
    let reservation = reserve_mutator_workspace_cleanup(shared).unwrap();
    assert_eq!(*shared.mutator_workspace_cleanup_workers.lock(), 1);
    finish_mutator_workspace_cleanup(owner, || {
        assert_eq!(*shared.mutator_workspace_cleanup_workers.lock(), 1);
        assert!(
            try_mutator_workspace_claim(&owner_path, CrossProcessLockPurpose::MutatorOwnerCleanup)
                .unwrap()
                .is_some(),
            "a completion observer must be able to schedule the next pass"
        );
        drop(reservation);
        assert_eq!(*shared.mutator_workspace_cleanup_workers.lock(), 0);
    });
}

#[test]
fn mutator_workspace_cleanup_workers_are_bounded() {
    let fixture = TestManagerFixture::new();
    let reservations = (0..MAX_MUTATOR_WORKSPACE_CLEANUP_WORKERS)
        .map(|_| reserve_mutator_workspace_cleanup(&fixture.shared).unwrap())
        .collect::<Vec<_>>();
    assert!(reserve_mutator_workspace_cleanup(&fixture.shared).is_none());
    drop(reservations);
    assert!(reserve_mutator_workspace_cleanup(&fixture.shared).is_some());
}

#[test]
fn manager_retires_missing_on_demand_checkout_metadata_with_or_without_its_workspace() {
    let fixture = TestManagerFixture::new();
    for (identity, number, keep_workspace) in [
        ("00000000000000000000000000000041", 41, true),
        ("00000000000000000000000000000042", 42, false),
    ] {
        let (directory, checkout, kept, store) =
            create_mutator_workspace_directory(&fixture.shared, identity, number, true, false);
        let administration = worktree_admin_dir(&checkout);
        let proof = write_mutator_build_proof(&fixture.shared, identity);
        if keep_workspace {
            fs::remove_dir_all(&checkout).unwrap();
        } else {
            fs::remove_dir_all(&directory).unwrap();
        }
        schedule_absent_mutator_worktree_metadata_cleanup(&fixture.shared).unwrap();
        wait_for_removal(&fixture.shared, &administration);
        assert!(proof.exists(), "a retained chat keeps its build proof");
        assert!(kept.exists(), "its reserved private Git directory stays");
        assert!(store
            .join(format!("{identity}{MUTATOR_CHAT_LOG_SUFFIX}"))
            .exists());
        assert_eq!(directory.exists(), keep_workspace);
        assert!(!is_worktree_registered(fixture.repo(), &checkout));
        assert_eq!(
            ref_oid(
                fixture.repo(),
                &format!("refs/heads/mutator/{identity}/chat-{number}")
            ),
            fixture.base_oid,
        );
    }
}

#[test]
fn archived_on_demand_chat_with_only_a_missing_child_registration_is_reconciled() {
    let fixture = TestManagerFixture::new();
    let identity = "00000000000000000000000000000043";
    let (directory, checkout, kept, _store) =
        create_mutator_workspace_directory(&fixture.shared, identity, 43, true, true);
    let administration = worktree_admin_dir(&checkout);
    fs::remove_dir_all(directory).unwrap();
    fs::remove_dir_all(kept).unwrap();
    assert!(
        !archived_mutator_artifacts_present(&fixture.paths().git_common_directory, identity)
            .unwrap()
    );
    assert!(is_worktree_registered(fixture.repo(), &checkout));
    run_cleanup_and_expect_removed(&fixture.shared, &administration);
    assert!(!is_worktree_registered(fixture.repo(), &checkout));
}

#[test]
fn manager_retires_only_exact_missing_mutator_worktree_metadata() {
    let fixture = TestManagerFixture::new();
    let shared = &fixture.shared;

    let identity = "00000000000000000000000000000006";
    let storage = default_mutator_storage(shared);
    let (worktree, branch, _store) =
        create_mutator_workspace_in_storage(shared, identity, 6, &storage, false);
    let proof = write_mutator_build_proof(shared, identity);
    let baseline = write_mutator_artifact_store(
        shared,
        identity,
        MUTATOR_VM_BASELINE_DIRECTORY,
        "canonical-output",
    );
    let administration = worktree_admin_dir(&worktree);

    let unrelated = fixture
        .repo()
        .parent()
        .unwrap()
        .join(format!("unrelated-worktree-{}", Uuid::new_v4().simple()));
    add_worktree(fixture.repo(), &unrelated, &fixture.base_oid);
    let unrelated_administration = worktree_admin_dir(&unrelated);
    fs::remove_dir_all(&unrelated).unwrap();
    fs::remove_dir_all(&worktree).unwrap();

    schedule_absent_mutator_worktree_metadata_cleanup(shared).unwrap();
    wait_for_removal(shared, &administration);
    assert!(
        proof.exists(),
        "a retained chat loses only stale Git administration"
    );
    assert!(
        baseline.exists(),
        "a retained chat keeps its VM baseline for later composition"
    );
    assert!(
        unrelated_administration.exists(),
        "an unrelated absent worktree is outside the exact janitor"
    );
    assert_eq!(
        ref_oid(fixture.repo(), &format!("refs/heads/{branch}")),
        fixture.base_oid,
        "the retained chat branch remains restorable"
    );
}

/// A chat carrying an automatic repair keeps its worktree while the repair is
/// open or live, and while the gate has not passed the result taken from it,
/// and gives it up once the repair is settled and that gate has passed.
#[test]
fn an_open_repair_keeps_its_chat_worktree() {
    let open = "0123456789abcdef0123456789abcdef";
    let settled = "fedcba9876543210fedcba9876543210";
    let live = "00112233445566778899aabbccddeeff";
    let binding = |identity: &str| RepairChatBinding {
        repositories: Vec::new(),
        chat_id: format!("mutator/{identity}/chat-3"),
        worktree: PathBuf::from(format!("/worktrees/chat-3-{identity}")),
        base_oid: "a".repeat(40),
    };
    let record = |operation_id: &str, identity: &str, status: RepairStatus| RepairRecord {
        status,
        repair_chat: Some(binding(identity)),
        ..test_repair_record(operation_id, &"a".repeat(40), RepairModel::CodexAstra63)
    };
    let mut phase =
        test_repair_chat_phase("live".to_owned(), GitOperationKind::ValidationFailure, None);
    if let ManagerPhase::RepairingInChat { repair_chat, .. } = &mut phase {
        *repair_chat = Some(binding(live));
    }
    let mut state = test_persistent(
        Path::new("/repository"),
        PathBuf::from("/scratch"),
        "main".to_owned(),
        &"a".repeat(40),
        phase,
    );
    state.repairs = vec![
        record("open", open, RepairStatus::AwaitingDecision),
        record("settled", settled, RepairStatus::Approved),
    ];
    let pending = pending_mutator_workspace_identities(&state);
    assert!(pending.contains(open));
    assert!(pending.contains(live));
    assert!(!pending.contains(settled));

    state.phase = ManagerPhase::Idle;
    state.repairs[0].status = RepairStatus::Rejected;
    assert!(pending_mutator_workspace_identities(&state).is_empty());

    // The result taken from a chat is the integration commit the gate is
    // building: should it fail there, the same chat takes the next repair,
    // which it can only while its worktree is still there.
    let taken = "99999999999999999999999999999999";
    let mut accepted = record("taken", taken, RepairStatus::Approved);
    accepted.resulting_oid = Some("b".repeat(40));
    state.repairs.push(accepted);
    state.integration.oid = Some("b".repeat(40));
    assert!(state.repairs[2].continues_at(&"b".repeat(40)));
    assert_eq!(
        pending_mutator_workspace_identities(&state),
        HashSet::from([taken.to_owned()])
    );
    state.integration.validated_oid = Some("b".repeat(40));
    assert!(
        pending_mutator_workspace_identities(&state).is_empty(),
        "a gate that passed the result gives no repair to the chat any more"
    );
    state.integration.validated_oid = None;
    state.integration.oid = Some("c".repeat(40));
    assert!(
        pending_mutator_workspace_identities(&state).is_empty(),
        "nor does an integration that has moved past it"
    );

    // A chat that asked for its unchanged commit to be tried again keeps it
    // until that gate has passed as well.
    state.repairs[2].status = RepairStatus::Superseded;
    state.repairs[2].resulting_oid = None;
    state.repairs[2].before_oid = "c".repeat(40);
    state.repairs[2].clean_validation_retry = true;
    assert!(pending_mutator_workspace_identities(&state).contains(taken));
    state.repairs[2].clean_validation_retry = false;
    assert!(pending_mutator_workspace_identities(&state).is_empty());
}

#[test]
fn daemon_archive_cleanup_keeps_unrelated_nested_checkout_bytes_and_artifacts() {
    for mode in ["switched", "detached", "foreign", "correct"] {
        let fixture = TestManagerFixture::new();
        let (foreign, _) = initialize_repository();
        let identity = "00000000000000000000000000000072";
        let (directory, checkout, _, store) =
            create_mutator_workspace_directory(&fixture.shared, identity, 72, true, false);
        commit_path(&checkout, "dirty-sentinel", "committed", "sentinel");
        if mode == "switched" {
            git_success(
                &checkout,
                ["switch", "-c", "unrelated-fixture"],
                "switch fixture",
            )
            .unwrap();
        }
        if mode == "detached" {
            git_success(&checkout, ["switch", "--detach"], "detach fixture").unwrap();
        }
        if mode == "foreign" {
            seeddesk_atomic_file::write(
                checkout.join(".git"),
                format!("gitdir: {}\n", foreign.path().join(".git").display()),
            )
            .unwrap();
        }
        seeddesk_atomic_file::write(checkout.join("dirty-sentinel"), "dirty").unwrap();
        seeddesk_atomic_file::write(checkout.join("untracked-sentinel"), "untracked").unwrap();
        let header = read_mutator_workspace_header(&store, identity).unwrap();
        let result = remove_workspace(&fixture.shared, identity, &header);
        if mode == "correct" {
            assert!(result.unwrap());
            assert!(!checkout.exists());
            assert_eq!(entries_left(&directory), ["notes.txt"]);
        } else {
            assert!(format!("{:#}", result.unwrap_err()).contains("was kept"));
            assert_eq!(fs::read(checkout.join("dirty-sentinel")).unwrap(), b"dirty");
            assert_eq!(
                fs::read(checkout.join("untracked-sentinel")).unwrap(),
                b"untracked"
            );
            assert!(directory.join("notes.txt").exists());
        }
    }
}

/// An archived chat's provider homes with each rebuildable cache, a journal
/// beside a listed database name and the conversation. Answers the caches,
/// the conversation-side files that must stay, and the journal.
#[track_caller]
fn write_provider_caches(shared: &Shared, identity: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let root = shared
        .paths
        .git_common_directory
        .join("seeddesk/mutator-provider-state")
        .join(identity);
    let caches = vec![
        root.join("claude:claude-opus-5-5/plugins/marketplaces/claude-plugins-official/.git/HEAD"),
        root.join("codex:gpt-6.1-sol-xhigh/models_cache.json"),
        root.join("codex:gpt-6.1-sol-xhigh/cache/codex_apps_tools/7ae45e.json"),
    ];
    let kept = vec![
        root.join("claude:claude-opus-5-5/projects/-workspace/session.jsonl"),
        root.join("claude:claude-opus-5-5/plugins/known_marketplaces.json"),
        root.join("codex:gpt-6.1-sol-xhigh/sessions/2026/10/rollout.jsonl"),
        root.join("codex:gpt-6.1-sol-xhigh/auth.json"),
        root.join("codex:gpt-6.1-sol-xhigh/logs_2.sqlite-wal"),
    ];
    for path in caches.iter().chain(&kept) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, path.to_string_lossy().as_bytes()).unwrap();
    }
    (caches, kept)
}

#[track_caller]
fn assert_provider_state_untouched(caches: &[PathBuf], kept: &[PathBuf], why: &str) {
    for path in caches.iter().chain(kept) {
        assert_eq!(
            fs::read(path).unwrap(),
            path.to_string_lossy().as_bytes(),
            "{why}: {}",
            path.display()
        );
    }
}

/// The rebuildable caches of an archived chat's provider state follow the
/// catalogs: only a chat this reaper may clean loses them, a kept or an
/// already removed checkout does not keep them, and nothing else goes.
#[test]
fn the_daemon_removes_provider_caches_only_where_it_may_clean_and_keeps_the_conversation() {
    let fixture = TestManagerFixture::new();
    let shared = &fixture.shared;

    let queued = "00000000000000000000000000000091";
    let (queued_worktree, _, _) = create_archived_mutator_workspace(shared, queued, 91);
    let (queued_caches, queued_kept) = write_provider_caches(shared, queued);
    queue_chat_proposal(
        shared,
        "queued-provider-state",
        &queued_worktree,
        &fixture.base_oid,
        queued,
        91,
    );
    let owned = "00000000000000000000000000000092";
    let (_, _, store) = create_archived_mutator_workspace(shared, owned, 92);
    let (owned_caches, owned_kept) = write_provider_caches(shared, owned);
    let owner = acquire_owner_lock(&store, owned);
    let running = "00000000000000000000000000000093";
    let (_, _, running_store) = create_archived_mutator_workspace(shared, running, 93);
    let (running_caches, running_kept) = write_provider_caches(shared, running);
    let process = acquire_process_presence_lock(&running_store, running);
    let restoring = "00000000000000000000000000000094";
    let (_, _, restoring_store) = create_archived_mutator_workspace(shared, restoring, 94);
    let (restoring_caches, restoring_kept) = write_provider_caches(shared, restoring);
    write_archive_request(&restoring_store, restoring, ArchiveRequest::Restore);
    // Free, and one archived long ago whose checkout is already gone: the
    // backlog of chats archived before caches were reclaimed.
    let free = "00000000000000000000000000000095";
    let (free_worktree, _, _) = create_archived_mutator_workspace(shared, free, 95);
    let (free_caches, free_kept) = write_provider_caches(shared, free);
    let old = "00000000000000000000000000000096";
    let (old_worktree, _, _) = create_archived_mutator_workspace(shared, old, 96);
    run_cleanup_and_expect_removed(shared, &old_worktree);
    let (old_caches, old_kept) = write_provider_caches(shared, old);
    let common = &fixture.paths().git_common_directory;
    assert!(archived_mutator_artifacts_present(common, old).unwrap());

    for path in [&free_caches[0], &old_caches[0]] {
        drive_archived_cleanup_until_removed(shared, path);
    }
    wait_for_cleanup_pass(shared);
    assert!(!free_worktree.exists());
    for caches in [&free_caches, &old_caches] {
        for cache in caches.iter() {
            assert!(!cache.exists(), "{}", cache.display());
        }
    }
    for kept in [&free_kept, &old_kept] {
        assert_provider_state_untouched(&[], kept, "the conversation stays");
    }
    for identity in [free, old] {
        assert!(!archived_mutator_artifacts_present(common, identity).unwrap());
    }
    assert_provider_state_untouched(&queued_caches, &queued_kept, "held by integration");
    assert_provider_state_untouched(&owned_caches, &owned_kept, "owned by a live agent");
    assert_provider_state_untouched(&running_caches, &running_kept, "a provider still runs");
    assert_provider_state_untouched(&restoring_caches, &restoring_kept, "being restored");

    drop(owner);
    process.release().unwrap();
    for path in [&owned_caches[0], &running_caches[0]] {
        drive_archived_cleanup_until_removed(shared, path);
    }
    assert_provider_state_untouched(&[], &owned_kept, "the conversation stays");
    assert_provider_state_untouched(&[], &running_kept, "the conversation stays");
    assert_provider_state_untouched(&queued_caches, &queued_kept, "still held by integration");
}

/// Queued Restore is refused (consuming the request while leaving the chat archived) if an
/// unfinished journal fold exists; settling does not fail, letting the same pass finish the fold
/// and report the refusal with the folder name.
#[test]
fn a_queued_restore_is_not_applied_while_a_fold_folder_exists() {
    let fixture = TestManagerFixture::new();
    let shared = &fixture.shared;

    // A settle with no way to tell the person leaves it waiting.
    let settled = "00000000000000000000000000000097";
    let (_, _, store) = create_archived_mutator_workspace(shared, settled, 97);
    let folder = write_journal_fold_folder(shared, settled);
    write_archive_request(&store, settled, ArchiveRequest::Restore);
    let lifecycle = acquire_lifecycle_lock(&store, settled);
    let error = format!(
        "{:#}",
        settle_mutator_archive_requests(&store, settled, &lifecycle).unwrap_err()
    );
    drop(lifecycle);
    assert!(error.contains(&folder.display().to_string()), "{error}");
    assert!(trusted_mutator_archive_marker(
        &store.join(format!("{settled}{MUTATOR_CHAT_ARCHIVED_SUFFIX}"))
    )
    .unwrap());
    assert!(
        archive_request_path(&store, settled).exists()
            || seeddesk_workflow::mutator_archive::taken_archive_request_path(&store, settled)
                .exists(),
        "the Restore is still waiting"
    );
    assert!(folder.exists());

    // A cleanup pass that refuses it goes on and finishes the fold.
    let cleaned = "00000000000000000000000000000098";
    let (_, _, store) = create_archived_mutator_workspace(shared, cleaned, 98);
    let folder = write_journal_fold_folder(shared, cleaned);
    write_archive_request(&store, cleaned, ArchiveRequest::Restore);
    let error = format!(
        "{:#}",
        run_archived_cleanup(shared, &store, cleaned).unwrap_err()
    );
    assert!(error.contains("Restore was not applied"), "{error}");
    assert!(error.contains(&folder.display().to_string()), "{error}");
    assert!(
        !folder.exists(),
        "the same pass finished the interrupted fold"
    );
    assert!(mutator_chat_archived(&store, cleaned).unwrap());
    assert!(!archive_request_path(&store, cleaned).exists());
}

#[test]
fn a_daemon_pass_that_fails_after_refusing_a_queued_restore_still_reports_it() {
    let fixture = TestManagerFixture::new();
    let shared = &fixture.shared;
    let identity = "00000000000000000000000000000099";
    let (_, _, store) = create_archived_mutator_workspace(shared, identity, 99);
    let _folder = write_journal_fold_folder(shared, identity);
    let catalog = write_remote_catalog(shared, identity);
    write_archive_request(&store, identity, ArchiveRequest::Restore);
    let directory = catalog.parent().unwrap();
    fs::set_permissions(
        directory,
        std::os::unix::fs::PermissionsExt::from_mode(0o500),
    )
    .unwrap();
    let failed = run_archived_cleanup(shared, &store, identity);
    fs::set_permissions(
        directory,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let error = format!("{:#}", failed.unwrap_err());
    assert!(error.contains("Restore was not applied"), "{error}");
    assert!(mutator_chat_archived(&store, identity).unwrap());
    assert!(!archive_request_path(&store, identity).exists());
}
