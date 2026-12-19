// Shared workspace test helpers live under `lifecycle_tests` so test-only
// refactors do not touch `workspace.rs`.
#[path = "helpers.rs"]
pub(super) mod helpers;

use self::helpers::*;
use super::git::{retain_chat_branch_reflogs, CHAT_BRANCH_REFLOG_PATTERN};
use super::*;
use crate::test_git::{git_branch_exists, git_head, git_in};
use crate::tests_prelude::*;

#[test]
fn chat_worktree_starts_at_committed_head_without_canonical_dirty_changes() {
    let (_temporary, repository) = test_repository();
    let base_oid = git_head(&repository);
    write_file(
        repository.join("crates/seeddesk-desktop/src/main.rs"),
        "// dirty canonical edit\n",
    );
    write_file(repository.join("canonical-untracked"), "private\n");

    let workspace = ChatWorkspace::create(&repository, 7).unwrap();

    assert_eq!(workspace.base_oid, base_oid);
    assert_eq!(workspace.base_branch, "main");
    assert!(workspace.branch.starts_with("mutator/"));
    assert!(workspace.branch.ends_with("/chat-7"));
    assert!(!workspace.path.starts_with(&repository));
    assert_eq!(
        fs::read_to_string(workspace.path.join("crates/seeddesk-desktop/src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert!(!workspace.path.join("canonical-untracked").exists());
    let storage = workspace.path.parent().unwrap();
    let storage_root = storage.parent().unwrap();
    assert_eq!(
        fs::metadata(storage).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(storage_root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(!workspace.path.join("tests/vm/cache").exists());
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::NoChanges
    );
}

#[test]
fn duplicated_worktree_forks_the_source_head_and_working_directory() {
    let (_temporary, _repository, source) = create_workspace(7);
    commit_file(
        &source.path,
        "SOURCE-COMMIT.md",
        "committed only in source\n",
        "source commit",
    );
    let source_head = git_head(&source.path);
    write_file(
        source.path.join("crates/seeddesk-desktop/src/main.rs"),
        "// dirty source edit\n",
    );
    fs::remove_file(source.path.join("src/compositor.rs")).unwrap();
    write_file(source.path.join("untracked-source.txt"), "untracked\n");
    write_file(source.path.join("ignored-input"), "ignored source input\n");
    write_file(source.path.join("target/debug/generated"), "generated\n");
    write_file(
        source.path.join("tests/vm/cache/generated"),
        "generated cache\n",
    );
    std::os::unix::fs::symlink("untracked-source.txt", source.path.join("source-link")).unwrap();

    let duplicate = ChatWorkspace::duplicate(&source, 8).unwrap();

    assert_eq!(git_head(&duplicate.path), source_head);
    assert_eq!(duplicate.base_oid, source.base_oid);
    assert_eq!(duplicate.base_branch, source.base_branch);
    assert_ne!(duplicate.identity, source.identity);
    assert_eq!(
        fs::read_to_string(duplicate.path.join("SOURCE-COMMIT.md")).unwrap(),
        "committed only in source\n"
    );
    assert_eq!(
        fs::read_to_string(duplicate.path.join("crates/seeddesk-desktop/src/main.rs")).unwrap(),
        "// dirty source edit\n"
    );
    assert!(!duplicate.path.join("src/compositor.rs").exists());
    assert_eq!(
        fs::read_to_string(duplicate.path.join("untracked-source.txt")).unwrap(),
        "untracked\n"
    );
    assert_eq!(
        fs::read_to_string(duplicate.path.join("ignored-input")).unwrap(),
        "ignored source input\n"
    );
    assert_eq!(
        fs::read_link(duplicate.path.join("source-link")).unwrap(),
        PathBuf::from("untracked-source.txt")
    );
    assert!(!duplicate.path.join("target").exists());
    assert!(
        !duplicate.path.join("tests/vm/cache").exists(),
        "generated VM cache contents are not source work"
    );
}

#[test]
fn a_forked_worktree_starts_where_its_origin_stands_and_keeps_its_base() {
    let (_temporary, repository, origin) = create_workspace(7);
    commit_file(
        &origin.path,
        "ORIGIN-CARRIED.md",
        "carried into the origin\n",
        "carry the project into this chat",
    );
    let origin_head = git_head(&origin.path);
    // Canonical moves on between the origin's commit and the fork, which
    // is exactly what a copy taken from canonical HEAD would pick up
    // instead of the work the opening was written against.
    commit_file(
        &repository,
        "CANONICAL-LATER.md",
        "landed after the origin committed\n",
        "canonical moves on",
    );
    write_file(
        origin.path.join("crates/seeddesk-desktop/src/main.rs"),
        "// uncommitted in the origin\n",
    );

    let copy = ChatWorkspace::create_forked(
        &repository,
        8,
        Some(&origin_head),
        &origin.base_branch,
        &origin.base_oid,
        &[],
    )
    .unwrap();

    assert_eq!(git_head(&copy.path), origin_head);
    assert_eq!(copy.base_oid, origin.base_oid);
    assert_eq!(copy.base_branch, origin.base_branch);
    assert_ne!(copy.identity, origin.identity);
    assert_ne!(copy.branch, origin.branch);
    assert_eq!(
        fs::read_to_string(copy.path.join("ORIGIN-CARRIED.md")).unwrap(),
        "carried into the origin\n"
    );
    assert!(!copy.path.join("CANONICAL-LATER.md").exists());
    assert_eq!(
        fs::read_to_string(copy.path.join("crates/seeddesk-desktop/src/main.rs")).unwrap(),
        "fn main() {}\n",
        "only committed work is forked"
    );
    // The recorded base is the origin's rather than the commit forked, so
    // the copy reads as the same proposal the origin is: its own carried
    // work, measured from where that work began.
    let assessment = copy.inspect().unwrap();
    assert_eq!(assessment.head_oid, origin_head);
    assert_eq!(assessment.changed_paths, vec!["ORIGIN-CARRIED.md"]);
    assert!(!assessment.dirty);
}

#[track_caller]
fn stage_linked_attachment(
    directory: &Path,
    bytes: &[u8],
    chat: u64,
) -> (PreparedAttachment, AttachmentStageReference) {
    let mut prepared = PreparedAttachment::stage(directory, &test_png_kind(), bytes, chat).unwrap();
    let reference = prepared.reference().clone();
    prepared.checkpoint_committed();
    let destination_directory =
        open_pinned_workspace_directory(directory, "test attachment directory").unwrap();
    hard_link_open_file_at(
        &prepared.payload,
        &destination_directory,
        OsStr::new(&reference.leaf),
    )
    .unwrap();
    destination_directory.sync_all().unwrap();
    (prepared, reference)
}

#[test]
fn prepared_attachment_recovery_is_idempotent_after_link_before_stage_retirement() {
    let (_temporary, store) = test_chat_store();
    let directory = store
        .attachment_directory("33333333333333333333333333333333")
        .unwrap();
    let bytes = b"\x89PNG\r\n\x1a\nalready linked";
    let (prepared, reference) = stage_linked_attachment(&directory, bytes, 43);
    drop(prepared);

    let final_path = recover_prepared_attachment(&directory, &reference).unwrap();
    assert_eq!(fs::read(final_path).unwrap(), bytes);
}

/// Stage lock release applies across all copies of the descriptor so recovery claims it immediately
/// even while a forked child holds the fd, keeping the draft private until explicit publication.
/// A two-link public attachment inode is refused until stage retirement, so misreading a released
/// lock as held would strand it.
#[test]
fn prepared_attachment_recovery_claims_a_released_stage_lock_a_fork_still_holds() {
    let (_temporary, store) = test_chat_store();
    let directory = store
        .attachment_directory("3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a")
        .unwrap();
    let bytes = b"\x89PNG\r\n\x1a\ncarried by a fork";
    let (prepared, reference) = stage_linked_attachment(&directory, bytes, 46);
    let stage_path = attachment_file_stage_path(&directory, &reference).unwrap();

    // Exactly the fork window: a child holds a copy of the writer's lock
    // descriptor when the writer lets go of it.
    let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
    drop(prepared);

    let private_path = recover_prepared_attachment(&directory, &reference).unwrap();
    assert_eq!(
        private_path,
        stage_path.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME)
    );
    assert_eq!(fs::read(&private_path).unwrap(), bytes);
    assert!(
        stage_path.exists(),
        "recovery keeps the draft stage private"
    );

    let final_path = publish_prepared_attachment(&directory, &reference).unwrap();
    assert_eq!(final_path, directory.join(&reference.leaf));
    assert_eq!(fs::read(&final_path).unwrap(), bytes);
    assert!(!stage_path.exists());
}

#[test]
fn a_resumed_workspace_is_this_chats_own_checkout_or_nothing() {
    let (_temporary, repository, created) = create_workspace(3);

    let attached = attach_workspace(&repository, &created).unwrap();
    assert_eq!(
        attached, created,
        "the chat runs in the checkout it recorded"
    );

    let foreign = ChatWorkspace::create(&repository, 4).unwrap();
    // A record naming another chat's folder or branch is a damaged record,
    // which the host reports once; a path outside the storage stays a plain
    // error.
    let damaged = Some(crate::ChatStartupRefusalReason::RecordDamaged);
    for (path, branch, expected, refusal, reason) in [
        (
            &foreign.path,
            &created.branch,
            "not named for chat",
            damaged,
            "one chat must never be resumed into another chat's worktree",
        ),
        (&repository, &created.branch, "worktree storage", None, ""),
        (
            &created.path,
            &foreign.branch,
            "does not belong to chat",
            damaged,
            "",
        ),
    ] {
        let error = ChatWorkspace::attach(
            &repository,
            &created.identity,
            path,
            branch,
            &created.base_branch,
            &created.base_oid,
        )
        .unwrap_err();
        assert!(error.to_string().contains(expected), "{reason}: {error}");
        assert_eq!(
            error
                .downcast_ref::<crate::ChatStartupRefusalReason>()
                .copied(),
            refusal,
            "{reason}: {error:#}"
        );
    }

    run_git(&created.path, &["checkout", "-q", "-b", "elsewhere"]);
    let moved = attach_workspace(&repository, &created).unwrap_err();
    assert!(
        moved.to_string().contains("is on branch elsewhere"),
        "a checkout that left the chat's branch is not the chat's workspace"
    );
    // Waiting will not bring it back, and the error says so to the host,
    // which records it for the window instead of being started again.
    assert_eq!(
        moved.downcast_ref::<crate::ChatStartupRefusalReason>(),
        Some(&crate::ChatStartupRefusalReason::WorkspaceMoved)
    );
}

#[test]
fn a_resumed_workspace_requires_its_storage_marker() {
    let (_temporary, repository, created) = create_workspace(5);
    let marker = created
        .path
        .parent()
        .unwrap()
        .join(seeddesk_workflow::worktree_storage::MUTATOR_WORKTREE_STORAGE_MARKER_NAME);
    fs::remove_file(marker).unwrap();

    let error = attach_workspace(&repository, &created).unwrap_err();
    assert!(format!("{error:#}").contains("open Mutator worktree storage marker"));
    assert!(created.path.exists());
}

/// An old-layout chat, one with a checkout of its own, that was prepared and
/// never started is refused at its first start: nothing is created, and the
/// refusal carries a reason the window reports once instead of retrying.
#[test]
fn an_old_layout_chat_that_never_started_is_refused_and_creates_nothing() {
    let (temporary, repository) = test_repository();
    let alt = add_alternative_storage(&repository, temporary.path(), "external-volume");
    fs::set_permissions(&alt.base, fs::Permissions::from_mode(0o700)).unwrap();
    let (_, base_oid, base_branch) = ChatWorkspace::canonical_base(&repository).unwrap();
    let identity = "34343434343434343434343434343434";
    let plan = ChatWorkspace::plan_at_with_identity_in_storage(
        &repository,
        34,
        &base_oid,
        &base_branch,
        identity,
        &alt.storage,
    )
    .unwrap();
    let store = ChatStore::open(&repository).unwrap();

    let error = materialize_planned(&repository, identity, &plan, true).unwrap_err();
    assert_eq!(
        error.downcast_ref::<crate::ChatStartupRefusalReason>(),
        Some(&crate::ChatStartupRefusalReason::OldCheckoutNeverStarted),
        "{error:#}"
    );
    assert!(fs::symlink_metadata(&plan.path).is_err());
    assert!(!git_branch_exists(&repository, &plan.branch));
    assert!(!store.read_chat_workspace_materialized(identity).unwrap());

    // A base another account can change refuses even the plan.
    fs::set_permissions(&alt.base, fs::Permissions::from_mode(0o777)).unwrap();
    assert_storage_not_private(ChatWorkspace::plan_at_with_identity_in_storage(
        &repository,
        34,
        &base_oid,
        &base_branch,
        identity,
        &alt.storage,
    ));
    fs::set_permissions(&alt.base, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn creating_a_chat_pins_its_branch_reflog_against_expiry() {
    let (_temporary, repository, workspace) = create_workspace(90);
    for setting in ["reflogExpire", "reflogExpireUnreachable"] {
        let key = format!("gc.{CHAT_BRANCH_REFLOG_PATTERN}.{setting}");
        assert_eq!(
            git_in(&repository, &["config", "--local", "--get", &key]),
            "never"
        );
    }
    // Pinning again is nothing to do rather than a rewrite.
    retain_chat_branch_reflogs(
        &seeddesk_agent_git::AgentRepository::open(&repository.join(".git")).unwrap(),
    )
    .unwrap();

    // With the repository otherwise expiring every reflog entry at once, as a
    // garbage collection with the default clocks eventually does, the chat
    // branch keeps the record of where it began while canonical's goes.
    git_in(&repository, &["config", "gc.reflogExpire", "now"]);
    git_in(
        &repository,
        &["config", "gc.reflogExpireUnreachable", "now"],
    );
    commit_file(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { chat() }\n",
        "chat work",
    );
    git_in(&repository, &["reflog", "expire", "--all"]);
    let chat_reflog = git_in(&repository, &["reflog", "show", &workspace.branch]);
    assert!(
        chat_reflog.contains("Created from"),
        "the chat branch reflog lost its creation entry:\n{chat_reflog}"
    );
    assert_eq!(chat_reflog.lines().count(), 2, "{chat_reflog}");
    let canonical_reflog = git_in(&repository, &["reflog", "show", "main"]);
    assert!(
        canonical_reflog.is_empty(),
        "only the chat branches are pinned:\n{canonical_reflog}"
    );
}

/// Nothing moves while the base is open to others; `chmod` alone brings the
/// chat back.
fn assert_storage_not_private<T>(taken_up: Result<T>) {
    let error = taken_up.err().expect("a shared base takes up no chat");
    assert_eq!(
        error.downcast_ref::<crate::ChatStartupRefusalReason>(),
        Some(&crate::ChatStartupRefusalReason::StorageNotPrivate)
    );
    assert!(format!("{error:#}").contains("chmod o-w"), "{error:#}");
}

#[test]
fn a_recorded_chat_is_not_taken_up_below_a_base_others_can_write_to() {
    let (temporary, repository, created) = create_workspace(5);
    let base = temporary.path();
    let attach = || attach_workspace(&repository, &created);
    let attach_or_recreate = || attach_or_recreate_workspace(&repository, &created);
    let original = fs::metadata(base).unwrap().permissions();
    fs::set_permissions(base, fs::Permissions::from_mode(0o777)).unwrap();
    assert_storage_not_private(attach());
    assert_storage_not_private(attach_or_recreate());
    assert!(created.path.is_dir());

    fs::set_permissions(base, original).unwrap();
    git_in(
        &repository,
        &[
            "worktree",
            "remove",
            "--force",
            created.path.to_str().unwrap(),
        ],
    );
    fs::set_permissions(base, fs::Permissions::from_mode(0o777)).unwrap();
    assert_storage_not_private(attach_or_recreate());
    assert!(!created.path.exists());

    fs::set_permissions(base, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(attach_or_recreate().unwrap().path, created.path);
    attach().unwrap();
}

#[test]
fn a_workspace_chat_is_neither_taken_up_nor_removed_below_a_base_others_can_write_to() {
    let (temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let opened = opened_workspace_chat(&repository, 6);
    let record = seeddesk_worktree_record(&opened.base_oid, &opened.base_oid, true);
    let take_up = || {
        ChatWorkspace::attach_or_materialize_directory(
            &repository,
            6,
            &opened.identity,
            &opened.directory,
            &opened.branch,
            &opened.base_branch,
            &opened.base_oid,
            Some(&record),
        )
    };
    let base = temporary.path();
    fs::set_permissions(base, fs::Permissions::from_mode(0o777)).unwrap();
    assert_storage_not_private(take_up());

    assert_storage_not_private(remove_archived_directory(&store, &repository, &opened));
    assert!(opened.path.join(".git").exists());
    assert!(opened.private_git_directory.is_dir());

    fs::set_permissions(base, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(take_up().unwrap().has_worktree());
}
