//! The workspace layout: a chat directory with worktrees opened on demand.

use super::directory::{directory_is_worktree, private_git_directory_is_reserved};
use super::lifecycle_tests::helpers::{
    agent_true_cmd, build_helper_true_cmd, cmd_args, cmd_env, cmd_has_bind_source, make_fifo,
    opened_workspace_chat, remove_archived_directory, seeddesk_worktree_record, sorted_entry_names,
    workspace_chat, worktree_is_registered, write_executable, write_file,
    ALL_BUILD_SANDBOX_RESOURCES,
};
use super::*;
use crate::test_git::{
    commit_files, git_branch_exists, git_dir_abs, git_head, git_in, git_symbolic_head,
};
use crate::tests_prelude::*;
use crate::{ChatBuildBroker, ChatLogHeader, ChatWorktreeRecord};

#[test]
fn a_workspace_chat_starts_with_generated_files_a_kept_git_directory_and_no_worktree() {
    let (_temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 3);

    assert_eq!(workspace.layout, WorkspaceLayout::Workspace);
    assert!(!workspace.has_worktree());
    assert_eq!(workspace.path, workspace.directory.join("SeedDesk"));
    assert!(!workspace.path.exists(), "no worktree before the chat asks");
    assert!(!directory_is_worktree(&workspace.directory));
    assert_eq!(
        sorted_entry_names(&workspace.directory),
        ["AGENTS.md", "Makefile"]
    );
    let instructions = fs::read_to_string(workspace.directory.join("AGENTS.md")).unwrap();
    assert!(instructions.contains("`SeedDesk/AGENTS.md`"));
    assert!(instructions.contains("canonical-source/current/AGENTS.md"));
    assert!(instructions.contains(&workspace.branch));
    assert!(instructions.contains("open_worktree"));

    // The chat's private Git directory exists for the worktree it may open,
    // kept from pruning, and named after the chat's directory.
    assert_eq!(
        workspace.private_git_directory.file_name(),
        workspace.directory.file_name()
    );
    assert!(private_git_directory_is_reserved(
        &workspace.private_git_directory
    ));
    let listed = git_in(&repository, &["worktree", "list", "--porcelain"]);
    assert!(
        !listed.contains(workspace.directory.to_str().unwrap()),
        "Git must not list a worktree nobody opened:\n{listed}"
    );
    assert!(!git_branch_exists(&repository, &workspace.branch));
    workspace.validate_git_topology().unwrap();
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::NoWorktree
    );
}

#[test]
fn generated_workspace_files_replace_symlink_entries_and_leave_targets_intact() {
    let (temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 3);
    for name in ["AGENTS.md", "Makefile"] {
        let path = workspace.directory.join(name);
        let expected = fs::read(&path).unwrap();
        // Identical target content must not make regeneration keep the link;
        // different content must not be overwritten through it either.
        let target = temporary.path().join(name);
        let target_contents = if name == "AGENTS.md" {
            expected.clone()
        } else {
            b"person's document".to_vec()
        };
        write_file(&target, &target_contents);
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        workspace.write_workspace_files().unwrap();
        assert!(fs::symlink_metadata(&path).unwrap().is_file());
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert_eq!(fs::read(&target).unwrap(), target_contents);
    }
}

#[test]
fn generated_workspace_files_replace_fifo_and_endless_symlink_entries() {
    let (_temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 3);
    let instructions = workspace.directory.join("AGENTS.md");
    let expected = fs::read(&instructions).unwrap();
    fs::remove_file(&instructions).unwrap();
    make_fifo(&instructions);
    let makefile = workspace.directory.join("Makefile");
    fs::remove_file(&makefile).unwrap();
    std::os::unix::fs::symlink("/dev/zero", &makefile).unwrap();

    workspace.write_workspace_files().unwrap();

    assert_eq!(fs::read(instructions).unwrap(), expected);
    assert!(fs::symlink_metadata(makefile).unwrap().is_file());
}

#[test]
fn generated_workspace_files_refuse_a_symlink_workspace_parent() {
    let (temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 3);
    let elsewhere = temporary.path().join("moved-workspace");
    fs::rename(&workspace.directory, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &workspace.directory).unwrap();
    write_file(elsewhere.join("AGENTS.md"), b"person's document");

    assert!(workspace.write_workspace_files().is_err());

    assert_eq!(
        fs::read(elsewhere.join("AGENTS.md")).unwrap(),
        b"person's document"
    );
}

#[test]
fn opening_creates_the_branch_at_its_start_and_is_idempotent() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let opened = opened_workspace_chat(&repository, 4);
    assert!(opened.has_worktree());
    assert_eq!(opened.base_oid, head);
    assert_eq!(git_head(&opened.path), head);
    assert_eq!(
        git_symbolic_head(&opened.path).as_deref(),
        Some(opened.branch.as_str())
    );
    assert!(!private_git_directory_is_reserved(
        &opened.private_git_directory
    ));
    assert_eq!(
        fs::canonicalize(git_dir_abs(&opened.path)).unwrap(),
        opened.private_git_directory,
        "the worktree is attached to the directory the sandbox already binds"
    );
    // The branch's creation is in its reflog, which the changed-file list
    // reads.
    let reflog = git_in(
        &repository,
        &["reflog", "show", "--format=%gs", &opened.branch],
    );
    assert!(reflog.contains("branch: Created from"), "{reflog}");
    opened.validate_git_topology().unwrap();
    assert_eq!(
        opened.inspect().unwrap().eligibility,
        HotReloadEligibility::NoChanges
    );
    assert!(!opened.path.join("tests/vm/cache").exists());

    let again = opened.open_worktree_at(&head, "main", &head).unwrap();
    assert_eq!(again, opened);
}

#[test]
fn an_interrupted_opening_is_finished_and_a_foreign_directory_is_refused() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let unopened = workspace_chat(&repository, 5);
    // An earlier opening that created the branch and the worktree's pointer
    // and died before the checkout.
    git_in(
        &repository,
        &[
            "update-ref",
            &format!("refs/heads/{}", unopened.branch),
            &head,
            "",
        ],
    );
    write_file(
        unopened.path.join(".git"),
        format!("gitdir: {}\n", unopened.private_git_directory.display()),
    );
    let opened = unopened.open_worktree_at(&head, "main", &head).unwrap();
    assert!(opened
        .path
        .join("crates/seeddesk-desktop/src/main.rs")
        .is_file());
    assert!(!opened.inspect().unwrap().dirty);

    let other = workspace_chat(&repository, 6);
    write_file(other.path.join("notes.txt"), "the agent's own\n");
    let error = other.open_worktree_at(&head, "main", &head).unwrap_err();
    assert!(format!("{error:#}").contains("move them away"), "{error:#}");
    assert_eq!(
        fs::read_to_string(other.path.join("notes.txt")).unwrap(),
        "the agent's own\n"
    );

    // A branch that already moved past the start is somebody's work.
    let moved = workspace_chat(&repository, 7);
    commit_file(&opened.path, "LATER.md", "later\n", "later");
    let later = git_head(&opened.path);
    git_in(
        &repository,
        &[
            "update-ref",
            &format!("refs/heads/{}", moved.branch),
            &later,
            "",
        ],
    );
    assert!(moved.open_worktree_at(&head, "main", &head).is_err());
}

#[test]
fn stray_cargo_outputs_are_preserved_and_opening_can_retry_after_they_are_moved() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let workspace = workspace_chat(&repository, 6);
    let output = workspace.path.join("target/debug/scratch-output");
    write_file(&output, b"keep this Cargo output");

    // Older agent environments let an unrelated Cargo command create this
    // tree. Neither an opening nor a retry may adopt it or remove its files.
    for _ in 0..2 {
        let error = workspace
            .open_worktree_at(&head, "main", &head)
            .unwrap_err();
        let detail = format!("{error:#}");
        assert!(
            detail.contains(workspace.path.to_str().unwrap()),
            "{detail}"
        );
        assert!(detail.contains("already holds files"), "{detail}");
        assert!(detail.contains("Nothing was removed"), "{detail}");
        assert!(detail.contains("move them away"), "{detail}");
        assert_eq!(fs::read(&output).unwrap(), b"keep this Cargo output");
        assert!(!workspace.path.join(".git").exists());
        assert!(private_git_directory_is_reserved(
            &workspace.private_git_directory
        ));
        assert!(!workspace.private_git_directory.join("index").exists());
    }

    let saved = workspace.directory.join("saved-cargo-output");
    fs::rename(&workspace.path, &saved).unwrap();
    let opened = workspace.open_worktree_at(&head, "main", &head).unwrap();
    assert!(opened.has_worktree());
    assert_eq!(git_head(&opened.path), head);
    assert_eq!(
        fs::read(saved.join("target/debug/scratch-output")).unwrap(),
        b"keep this Cargo output"
    );

    // An empty plain directory has no contents to lose and remains safe to
    // use as the checkout directory.
    let empty = workspace_chat(&repository, 7);
    fs::create_dir(&empty.path).unwrap();
    assert!(empty
        .open_worktree_at(&head, "main", &head)
        .unwrap()
        .has_worktree());
}

#[test]
fn a_chat_prepared_with_work_opens_its_worktree_when_it_is_taken_up() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let identity = uuid::Uuid::new_v4().simple().to_string();
    let store = ChatStore::open(&repository).unwrap();
    let (planned, placement) =
        ChatWorkspace::plan_with_identity_reserved(&repository, 8, &identity, &store).unwrap();
    drop(placement);
    let requested = seeddesk_worktree_record(&head, &head, false);
    store.write_chat_worktree(&identity, &requested).unwrap();
    let header = ChatLogHeader {
        uuid: identity.clone(),
        chat: 8,
        agent: crate::ChatAgent::Mixed,
        branch: planned.branch.clone(),
        worktree: planned.path.clone(),
        base_branch: "main".to_owned(),
        base_oid: head.clone(),
        workspace_deferred: true,
        worktrees_on_demand: true,
        created_unix_ms: 1,
        repair: None,
        duplicated_from: None,
        duplicated_messages: None,
        duplicate_request_id: None,
    };

    let workspace = ChatWorkspace::open_stored_directory(&store, &repository, &header).unwrap();
    assert!(workspace.has_worktree());
    assert_eq!(workspace.directory, planned.path);
    assert_eq!(git_head(&workspace.path), head);
    assert_eq!(
        store
            .read_chat_worktrees(&identity)
            .unwrap()
            .repository(SEEDDESK_REPOSITORY_NAME),
        Some(&ChatWorktreeRecord {
            opened: true,
            ..requested
        })
    );
    let again = ChatWorkspace::open_stored_directory(&store, &repository, &header).unwrap();
    assert_eq!(again.path, workspace.path);
    assert!(again.has_worktree());
}

/// Archive removes SeedDesk-generated artifacts (worktree, sandbox state, build output) while
/// preserving user/agent files without following symlinks.
/// Restore rebuilds the worktree on its branch beside the kept files.
#[test]
fn archive_cleanup_keeps_saved_files_and_a_restore_rebuilds_the_worktree_beside_them() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let store = ChatStore::open(&repository).unwrap();
    let opened = opened_workspace_chat(&repository, 9);
    let identity = opened.identity.clone();
    store
        .write_chat_worktree(&identity, &seeddesk_worktree_record(&head, &head, true))
        .unwrap();
    commit_file(&opened.path, "WORK.md", "the chat's work\n", "chat work");
    let work = git_head(&opened.path);
    write_file(opened.path.join("uncommitted.txt"), "discarded\n");
    write_file(opened.directory.join("notes.md"), "the person's notes\n");
    write_file(
        opened.directory.join("videos/raw/take.mp4"),
        "the person's frames\n",
    );
    write_file(
        opened.directory.join(".sandbox/cargo/state"),
        "tool state\n",
    );
    write_file(opened.directory.join("target/debug/app"), "build output\n");
    let outside = tempfile::tempdir().unwrap();
    write_file(outside.path().join("kept.txt"), "outside\n");
    std::os::unix::fs::symlink(outside.path(), opened.directory.join("elsewhere")).unwrap();

    assert!(remove_archived_directory(&store, &repository, &opened).unwrap());
    assert_eq!(
        sorted_entry_names(&opened.directory),
        ["elsewhere", "notes.md", "videos"],
        "only what was saved there is left"
    );
    assert_eq!(
        fs::read_to_string(opened.directory.join("videos/raw/take.mp4")).unwrap(),
        "the person's frames\n"
    );
    assert_eq!(
        fs::read_to_string(outside.path().join("kept.txt")).unwrap(),
        "outside\n",
        "a link is never followed"
    );
    assert!(!opened.private_git_directory.exists());
    assert!(
        git_branch_exists(&repository, &opened.branch),
        "the work stays"
    );
    assert!(!worktree_is_registered(&repository, &opened.path));
    assert!(!crate::chat_workspace_is_present(
        &opened.directory,
        true,
        true
    ));

    // What a cleanup interrupted while it deleted the checkout left beside
    // the directory never stands in the worktree's way, and goes once the
    // worktree is back.
    let retiring = opened.directory.with_file_name(format!(
        "{}.removing",
        opened.directory.file_name().unwrap().to_str().unwrap()
    ));
    write_file(retiring.join("SeedDesk/half/removed.rs"), "fn main() {}\n");

    let restored = ChatWorkspace::attach_or_materialize_directory(
        &repository,
        9,
        &identity,
        &opened.directory,
        &opened.branch,
        "main",
        &head,
        Some(&seeddesk_worktree_record(&head, &head, true)),
    )
    .unwrap();
    assert!(restored.has_worktree());
    assert_eq!(git_head(&restored.path), work);
    assert!(!restored.path.join("uncommitted.txt").exists());
    assert!(restored.directory.join("AGENTS.md").is_file());
    assert_eq!(
        fs::read_to_string(restored.directory.join("notes.md")).unwrap(),
        "the person's notes\n"
    );
    assert!(restored.directory.join("videos/raw/take.mp4").is_file());
    assert!(!retiring.exists());
}

#[test]
fn archive_cleanup_removes_a_workspace_holding_nothing_of_the_persons() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let store = ChatStore::open(&repository).unwrap();
    let opened = opened_workspace_chat(&repository, 19);
    store
        .write_chat_worktree(
            &opened.identity,
            &seeddesk_worktree_record(&head, &head, true),
        )
        .unwrap();
    write_file(
        opened
            .directory
            .join(".artifacts/remote-runs/run/output.log"),
        "fetched\n",
    );

    assert!(remove_archived_directory(&store, &repository, &opened).unwrap());
    assert!(!opened.directory.exists());
    assert!(!opened.private_git_directory.exists());
    assert!(!worktree_is_registered(&repository, &opened.path));
    assert!(git_branch_exists(&repository, &opened.branch));
}

/// Every entry the workspace code generates in a chat's directory is one
/// archive removes, so a new one cannot quietly join the person's files.
#[test]
fn archive_removes_every_entry_the_workspace_code_generates() {
    let (_temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 29);
    let generated = seeddesk_workflow::worktree_storage::removal::GENERATED_WORKSPACE_ENTRIES;
    for entry in [
        super::directory::WORKSPACE_INSTRUCTIONS_FILE,
        super::directory::WORKSPACE_MAKEFILE,
        workspace.sandbox_state_relative(),
        crate::remote_runs::FETCH_DIRECTORY,
    ] {
        assert!(generated.contains(&entry), "{entry} is generated");
    }
    // The agent sandbox's Cargo target, which
    // `an_agent_sandbox_works_in_the_workspace_and_binds_what_a_late_worktree_needs`
    // pins at `<directory>/target`.
    assert!(generated.contains(&"target"));
    assert_eq!(
        seeddesk_workflow::worktree_storage::removal::WORKSPACE_SEEDDESK_WORKTREE,
        SEEDDESK_REPOSITORY_NAME
    );
}

/// A read-only asset repository snapshot like the ones a chat's gate keeps
/// below its checkout's `target/` (`scripts/asset_repository_pins.py`).
fn keep_read_only_snapshot(checkout: &Path) {
    let snapshot = checkout.join("target/app-repository-snapshots/apps/0123abcd");
    write_file(snapshot.join("app/Cargo.toml"), "[package]\n");
    for directory in [snapshot.join("app"), snapshot] {
        fs::set_permissions(
            &directory,
            std::os::unix::fs::PermissionsExt::from_mode(0o555),
        )
        .unwrap();
    }
}

/// Git aborts worktree removal at the first unremovable entry (e.g., read-only gate snapshots)
/// after deleting earlier entries and the registration.
/// Archive cleanup must reclaim both intact and partially removed checkouts across workspace and
/// legacy layouts.
#[test]
fn archive_cleanup_reclaims_read_only_snapshots_and_whatever_a_stopped_removal_left() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let store = ChatStore::open(&repository).unwrap();
    let mut chat_id = 10;
    for (link_left, registration_left) in
        [(true, true), (false, false), (true, false), (false, true)]
    {
        for workspace in [true, false] {
            chat_id += 1;
            let chat = if workspace {
                let opened = opened_workspace_chat(&repository, chat_id);
                store
                    .write_chat_worktree(
                        &opened.identity,
                        &seeddesk_worktree_record(&head, &head, true),
                    )
                    .unwrap();
                opened
            } else {
                ChatWorkspace::create(&repository, chat_id).unwrap()
            };
            keep_read_only_snapshot(&chat.path);
            let link = chat.path.join(".git");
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
            let shape = format!(
                "workspace {workspace}, link left {link_left}, registration left {registration_left}"
            );
            assert_eq!(
                worktree_is_registered(&repository, &chat.path),
                registration_left,
                "{shape}"
            );

            assert!(
                remove_archived_directory(&store, &repository, &chat).unwrap(),
                "{shape}"
            );
            assert!(!chat.directory.exists(), "{shape}");
            assert!(!worktree_is_registered(&repository, &chat.path), "{shape}");
            assert!(!private.exists(), "{shape}");
            assert!(
                git_branch_exists(&repository, &chat.branch),
                "the work stays: {shape}"
            );
        }
    }
}

#[test]
fn an_opened_worktree_whose_branch_is_gone_is_lost_work_never_a_fresh_start() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let opened = opened_workspace_chat(&repository, 10);
    git_in(
        &repository,
        &[
            "worktree",
            "remove",
            "--force",
            opened.path.to_str().unwrap(),
        ],
    );
    git_in(&repository, &["branch", "-D", &opened.branch]);
    let error = ChatWorkspace::attach_or_materialize_directory(
        &repository,
        10,
        &opened.identity,
        &opened.directory,
        &opened.branch,
        "main",
        &head,
        Some(&seeddesk_worktree_record(&head, &head, true)),
    )
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<crate::ChatStartupRefusalReason>(),
        Some(&crate::ChatStartupRefusalReason::BranchGone),
        "{error:#}"
    );
}

#[test]
fn a_duplicate_takes_the_source_worktree_and_a_source_without_one_gives_none() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let source = opened_workspace_chat(&repository, 11);
    commit_file(&source.path, "COMMITTED.md", "committed\n", "source work");
    write_file(source.path.join("dirty.txt"), "uncommitted\n");

    let duplicate = ChatWorkspace::duplicate(&source, 12).unwrap();
    assert_eq!(duplicate.layout, WorkspaceLayout::Workspace);
    assert!(duplicate.has_worktree());
    duplicate.validate_git_topology().unwrap();
    assert!(
        !duplicate.path.join("tests/vm/cache").exists(),
        "nothing is mounted below a chat's worktree for the VM cache"
    );
    assert_eq!(git_head(&duplicate.path), git_head(&source.path));
    assert_eq!(
        fs::read_to_string(duplicate.path.join("dirty.txt")).unwrap(),
        "uncommitted\n"
    );
    assert_eq!(duplicate.base_oid, source.base_oid);
    assert_eq!(
        duplicate.created_worktree_record().unwrap(),
        Some(seeddesk_worktree_record(
            &git_head(&source.path),
            &head,
            true
        ))
    );

    let empty = workspace_chat(&repository, 13);
    let empty_duplicate = ChatWorkspace::duplicate(&empty, 14).unwrap();
    assert!(!empty_duplicate.has_worktree());
    assert_eq!(empty_duplicate.created_worktree_record().unwrap(), None);
}

#[test]
fn a_merge_repair_chat_stands_on_the_repair_base_in_its_worktree() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let repair = ChatWorkspace::create_for_merge_repair(&repository, 15, &head).unwrap();
    assert_eq!(repair.layout, WorkspaceLayout::Workspace);
    assert!(repair.has_worktree());
    assert_eq!(git_head(&repair.path), head);
    assert_eq!(repair.base_oid, head);
    assert!(repair.base_branch.starts_with("merge-repair/"));
}

#[test]
fn an_agent_sandbox_works_in_the_workspace_and_binds_what_a_late_worktree_needs() {
    let (_temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 16);
    crate::canonical_source::ensure_canonical_source(&repository).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 16).unwrap();
    let command = agent_true_cmd(&workspace, 16, &broker);
    let arguments = cmd_args(&command)
        .into_iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(
        cmd_has_bind_source(&command, "--bind", &workspace.directory),
        "{arguments:?}"
    );
    assert!(cmd_has_bind_source(
        &command,
        "--bind",
        &workspace.private_git_directory
    ));
    assert!(
        !arguments
            .iter()
            .any(|argument| argument.ends_with("/SeedDesk/.git")),
        "a worktree that does not exist yet has no pointer to bind"
    );
    let chdir = arguments
        .iter()
        .position(|argument| argument == "--chdir")
        .unwrap();
    assert_eq!(arguments[chdir + 1], workspace.directory.to_str().unwrap());
    assert_eq!(
        command.get_current_dir(),
        Some(workspace.directory.as_path())
    );
    let copy = crate::canonical_source::canonical_source_directory(&workspace.common_git_directory)
        .unwrap();
    assert!(
        cmd_has_bind_source(&command, "--ro-bind", &copy),
        "{arguments:?}"
    );
    assert_eq!(
        cmd_env(&command, super::environment::AGENT_WORKSPACE_ENV),
        Some(workspace.directory.clone().into_os_string())
    );
    assert_eq!(
        cmd_env(&command, super::environment::CANONICAL_SOURCE_ENV),
        Some(copy.join("current").into_os_string())
    );
    assert_eq!(
        cmd_env(&command, super::environment::SHARED_VM_CACHE_ENV),
        Some(
            workspace
                .canonical_root
                .join("tests/vm/cache")
                .into_os_string()
        )
    );
    assert!(workspace
        .sandboxed_build_helper_command(Path::new("/usr/bin/make"), &[], 16)
        .is_err());

    // Cargo writes below the target it inherits, even when its manifest is
    // a scratch crate elsewhere. Exercise that write with the actual command
    // environment rather than merely checking the directory's spelling.
    let cargo_target = PathBuf::from(cmd_env(&command, "CARGO_TARGET_DIR").unwrap());
    write_file(cargo_target.join("debug/scratch-output"), b"Cargo output");
    assert!(
        !workspace.path.exists(),
        "Cargo created the future worktree"
    );
    assert_eq!(cargo_target, workspace.directory.join("target"));
    assert!(
        seeddesk_workflow::worktree_storage::removal::GENERATED_WORKSPACE_ENTRIES
            .contains(&"target"),
        "archive removes the agent's build output"
    );
    for name in ["SEEDDESK_PROJECT_ROOT", "SEEDDESK_MUTATOR_WORKTREE"] {
        assert_eq!(
            cmd_env(&command, name),
            Some(workspace.path.clone().into_os_string())
        );
    }

    let head = git_head(&repository);
    let opened = workspace.open_worktree_at(&head, "main", &head).unwrap();
    let opened_command = agent_true_cmd(&opened, 16, &broker);
    assert_eq!(
        cmd_env(&opened_command, "CARGO_TARGET_DIR").as_deref(),
        Some(cargo_target.as_os_str()),
        "later turns keep the same Cargo target after opening"
    );
    assert_eq!(
        fs::read(cargo_target.join("debug/scratch-output")).unwrap(),
        b"Cargo output"
    );

    // Legacy chats already use their directory as their worktree, so their
    // ordinary Cargo target and build environment keep the previous layout.
    let legacy = ChatWorkspace::create(&repository, 17).unwrap();
    let legacy_command = legacy.sandboxed_build_command(17).unwrap();
    assert_eq!(
        cmd_env(&legacy_command, "CARGO_TARGET_DIR").as_deref(),
        Some(legacy.path.join("target").as_os_str())
    );
}

/// Build sandboxes hide or mount read-only the workspace's scratch target, so each must point
/// CARGO_TARGET_DIR at its writable checkout's target.
/// Test Worker Pool measures build disk usage from that target and otherwise measured the masking
/// tmpfs.
#[test]
fn every_build_sandbox_names_the_target_of_the_checkout_it_writes() {
    let (_temporary, repository) = test_repository();
    let opened = opened_workspace_chat(&repository, 41);
    let scratch = opened.directory.join("target");
    assert_ne!(opened.path.join("target"), scratch);
    let target = |command: &Command| cmd_env(command, "CARGO_TARGET_DIR").map(PathBuf::from);
    for resources in ALL_BUILD_SANDBOX_RESOURCES {
        let command = build_helper_true_cmd(&opened, 41, resources);
        assert_eq!(
            target(&command),
            Some(opened.path.join("target")),
            "{resources:?}"
        );
    }
    crate::canonical_source::ensure_canonical_source(&repository).unwrap();
    let broker = ChatBuildBroker::start(&opened, 41).unwrap();
    let agent = agent_true_cmd(&opened, 41, &broker);
    assert_eq!(
        target(&agent),
        Some(scratch),
        "the agent keeps the scratch target it writes"
    );
}

/// This source tree, which stands in for canonical's copy: `make scene` runs
/// its `scripts/scene.py`.
fn canonical_copy() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct WorkspaceMakeHarness {
    _temporary: TempDir,
    workspace: PathBuf,
    client: PathBuf,
}

impl WorkspaceMakeHarness {
    fn new(subdirectory: Option<&str>, client_script: &str) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = match subdirectory {
            Some(name) => {
                let dir = temporary.path().join(name);
                fs::create_dir(&dir).unwrap();
                dir
            }
            None => temporary.path().to_path_buf(),
        };
        let client = workspace.join("fake-client");
        write_executable(&client, 0o755, client_script);
        Self {
            _temporary: temporary,
            workspace,
            client,
        }
    }

    fn root(&self) -> &Path {
        self._temporary.path()
    }

    fn write_makefile(&self, apps: &[String], gate_checkout: Option<&Path>) {
        write_file(
            self.workspace.join("Makefile"),
            super::directory::workspace_makefile(
                "SeedDesk",
                apps,
                gate_checkout,
                &canonical_copy(),
            ),
        );
    }

    fn run_make(&self, goal: &str, variables: &[&str], brokered: bool) -> std::process::Output {
        let mut command = std::process::Command::new("make");
        command
            .arg("--no-print-directory")
            .arg("-C")
            .arg(&self.workspace)
            .arg(goal)
            .args(variables)
            .env_remove("MAKEFLAGS");
        if brokered {
            command
                .env_remove("COMMIT")
                .env_remove("SEEDDESK_VM_BUILD_FAULT_TWINS")
                .env_remove("SEEDDESK_MUTATOR_WORKTREE")
                .env("SEEDDESK_MUTATOR_BUILD_CLIENT", &self.client)
                .env("SEEDDESK_MUTATOR_FLAKE_GATE_CLIENT", &self.client);
        }
        command.output().unwrap()
    }
}

fn output_stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn output_stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn output_lines(output: &std::process::Output) -> Vec<String> {
    output_stdout(output).lines().map(str::to_owned).collect()
}

/// Asset-repo-only chats run make scene with the script outside checkouts (recorded with
/// size/digest into a fresh folder each run, worktree clean).
/// With a SeedDesk worktree, make scene forwards to that worktree's Makefile.
#[test]
fn make_scene_records_a_script_without_changing_any_checkout() {
    seeddesk_test_seal::seal_test!();
    let harness =
        WorkspaceMakeHarness::new(Some("chat"), "#!/bin/sh\nprintf '%s\\n' client \"$@\"\n");
    let workspace = harness.workspace.clone();
    let gate_checkout = harness.root().join("chat 'one' $HOME.gate");
    let apps = workspace.join("our-apps");
    fs::create_dir(&gate_checkout).unwrap();
    commit_files(&apps, &[("README.md", "apps\n")]);
    harness.write_makefile(&["our-apps".to_owned()], Some(&gate_checkout));
    let make = |goal: &str, variables: &[&str]| harness.run_make(goal, variables, true);

    let text =
        "display 640x480@30\napp mutator\nchat \"Plan\" <<END\nyou: move it\nmove 1,2\nEND\n\
                # move 3,4\nmove 5,6\nask \"Plan\" \"move\"\nglide 7,8\n";
    write_file(workspace.join("drafts/my $(echo) demo.footage"), text);
    let script = "SCRIPT=drafts/my $(echo) demo.footage";
    let recorded = make("scene", &[script, "NAME=welcome", "VERIFY=1"]);
    assert!(recorded.status.success(), "{recorded:?}");
    let take = ".artifacts/footage/welcome/take-1";
    let footage = "make footage SCRIPT=\"$SEEDDESK_DIAGNOSTIC_INPUTS/script.footage\"";
    let line = format!("SEEDDESK_FOCUSED_EXPORT={take} {footage} OUT={take} VERIFY=1");
    let said = output_stdout(&recorded);
    assert!(
        said.ends_with(&format!(
            "client\n--seeddesk-mutator-focused-command-client\n{line}\n--inputs\n\
             external/scenes/welcome/inputs.json\n"
        )),
        "{said}"
    );
    // Only the lines that act at once are named, by their own number: not a
    // chat's message or a comment saying the word.
    assert_eq!(
        output_stderr(&recorded).lines().collect::<Vec<_>>(),
        [
            "make scene: warning: Line 8: `move` makes the pointer jump; use `glide`/`click TARGET` in scenes",
            "make scene: warning: Line 9: `ask` makes the message appear at once; `type` it into the chat's \
             field and `key enter` in scenes",
        ]
    );
    // The broker freezes exactly the script by this manifest.
    let inputs = crate::gate::diagnostic_inputs::DiagnosticInputs::read(
        &workspace,
        "external/scenes/welcome/inputs.json",
    )
    .unwrap();
    assert_eq!(inputs.files.len(), 1);
    assert_eq!(inputs.files[0].name, "script.footage");
    assert_eq!(
        inputs.files[0].source,
        "external/scenes/welcome/script.footage"
    );
    assert_eq!(inputs.files[0].size_bytes, text.len() as u64);
    inputs.snapshot(&workspace).unwrap();
    assert_eq!(
        fs::read_to_string(workspace.join("external/scenes/welcome/script.footage")).unwrap(),
        text
    );
    assert_eq!(git_in(&apps, &["status", "--porcelain"]), "");
    assert_eq!(fs::read_dir(&gate_checkout).unwrap().count(), 0);

    // The next recording gets the next free folder; a name of one that is
    // there is refused, since the recording would replace it.
    for existing in ["take-1", "take-3", "chosen"] {
        fs::create_dir_all(
            gate_checkout
                .join(".artifacts/footage/welcome")
                .join(existing),
        )
        .unwrap();
    }
    let next = make("scene", &[script, "NAME=welcome"]);
    assert!(next.status.success(), "{next:?}");
    assert!(
        output_stdout(&next).contains(&format!(
            "SEEDDESK_FOCUSED_EXPORT=.artifacts/footage/welcome/take-4 {footage} \
             OUT=.artifacts/footage/welcome/take-4\n"
        )),
        "{next:?}"
    );
    for (variables, message) in [
        (
            &[script, "NAME=welcome", "TAKE=chosen"][..],
            "would replace it",
        ),
        (
            &[script, "NAME=../welcome"][..],
            "NAME=../welcome must be one folder name",
        ),
        (
            &[script, "NAME=welcome", "TAKE=a b"][..],
            "TAKE=a b must be one folder name",
        ),
        (&[script][..], "usage: make scene"),
        (
            &["SCRIPT=missing.footage", "NAME=welcome"][..],
            "is not a script file",
        ),
    ] {
        let refused = make("scene", variables);
        assert_eq!(refused.status.code(), Some(2), "{refused:?}");
        assert!(output_stderr(&refused).contains(message), "{refused:?}");
        assert!(!output_stdout(&refused).contains("client"), "{refused:?}");
    }
    // A script that itself changes a worktree would make every recording
    // compile everything.
    write_file(apps.join("demo.footage"), text);
    let refused = make("scene", &["SCRIPT=our-apps/demo.footage", "NAME=welcome"]);
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert!(
        output_stderr(&refused).contains("is an uncommitted change of"),
        "{refused:?}"
    );

    for (variables, line) in [
        (&[][..], "make footage-base"),
        (&["COMMIT=0123abc"][..], "make footage-base COMMIT=0123abc"),
    ] {
        assert_eq!(
            output_stdout(&make("footage-base", variables)),
            format!("client\n--seeddesk-mutator-focused-command-client\n{line}\n")
        );
    }
    let refused = make("footage-base", &["COMMIT=main"]);
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(output_stdout(&refused), "");

    harness.write_makefile(&[], Some(&gate_checkout));
    let unopened = make("scene", &[script, "NAME=welcome"]);
    assert!(unopened.status.success(), "{unopened:?}");
    assert_eq!(output_stdout(&unopened), output_stdout(&next));
    assert_eq!(
        output_stdout(&make("footage-base", &["COMMIT=0123abc"])),
        "client\n--seeddesk-mutator-focused-command-client\nmake footage-base COMMIT=0123abc\n"
    );

    let worktree = workspace.join("SeedDesk");
    write_file(worktree.join(".git"), "gitdir: /nowhere\n");
    write_file(
        worktree.join("Makefile"),
        "focused: export LINE = $(value CMD)\nfocused: export FOLDER = $(value EXPORT)\n\
         focused: export MANIFEST = $(value INPUTS)\n\
         focused:\n\t@printf '%s\\n' \"$$LINE\" \"$$FOLDER\" \"$$MANIFEST\"\n",
    );
    for app_worktrees in [vec![], vec!["our-apps".to_owned()]] {
        harness.write_makefile(&app_worktrees, Some(&gate_checkout));
        let recorded = make("scene", &[script, "NAME=welcome"]);
        assert!(recorded.status.success(), "{recorded:?}");
        let said = output_stdout(&recorded);
        assert!(
            said.ends_with(&format!(
                "{footage} OUT={take}\n{take}\nexternal/scenes/welcome/inputs.json\n"
            )),
            "{said}"
        );
        let refused = make("footage-base", &[]);
        assert_eq!(refused.status.code(), Some(2));
        assert!(
            output_stderr(&refused).contains("its own SeedDesk worktree"),
            "{refused:?}"
        );
    }
}

/// Worktree-less chats run focused and single build job in the broker's checkout
/// (scene/footage-base in make_scene_records_a_script_without_changing_any_checkout); other goals
/// reach no client.
#[test]
fn the_workspace_makefile_runs_diagnostics_for_a_chat_without_any_worktree() {
    let harness = WorkspaceMakeHarness::new(None, "#!/bin/sh\nprintf '%s\\n' client \"$@\"\n");
    let gate_checkout = harness.root().join("chat.gate");
    harness.write_makefile(&[], Some(&gate_checkout));
    let make = |goal: &str, variables: &[&str]| {
        let output = harness.run_make(goal, variables, true);
        (
            output.status.code(),
            output_stdout(&output),
            output_stderr(&output),
        )
    };
    let asked = |line: &str| format!("client\n--seeddesk-mutator-focused-command-client\n{line}\n");
    let line = r#"echo "$HOME" 'a  b' $(echo hi)"#;
    let (status, said, _) = make("focused", &[&format!("CMD={line}")]);
    assert_eq!((status, said), (Some(0), asked(line)));
    let (_, said, _) = make(
        "focused",
        &["CMD=record", "EXPORT=.artifacts/footage/take-1"],
    );
    assert_eq!(
        said,
        asked("SEEDDESK_FOCUSED_EXPORT=.artifacts/footage/take-1 record")
    );
    let (status, said, refused) = make("job", &["ID=build-core"]);
    assert_eq!((status, said.as_str()), (Some(2), ""));
    assert!(
        refused.contains("make footage-base makes it first"),
        "{refused}"
    );
    write_file(gate_checkout.join(".git"), "gitdir: /nowhere\n");
    write_file(
        gate_checkout.join("scripts/test_jobs.py"),
        "import sys\nsys.exit(0 if sys.argv[-1].startswith('build-') else 2)\n",
    );
    let (status, said, _) = make("job", &["ID=build-core"]);
    assert_eq!((status, said), (Some(0), asked("make job ID=build-core")));
    let (status, said, _) = make("job", &["ID=tests-core"]);
    assert_eq!((status, said.as_str()), (Some(2), ""));
    for goal in [
        "check",
        "flake-gate",
        "test-vm",
        "vm-build",
        "test-all-profile",
        "gate-info",
        "fmt",
        "lockfiles",
        "build",
    ] {
        let (status, said, refused) = make(goal, &[]);
        assert_eq!((status, said.as_str()), (Some(2), ""), "{goal}");
        assert!(
            refused.contains(
                "make focused, make job ID=<build job>, make scene and make footage-base run in \
                 the checkout"
            ),
            "{goal}: {refused}"
        );
    }
}

#[test]
fn the_workspace_makefile_runs_every_goal_in_the_worktree_or_says_there_is_none() {
    let harness = WorkspaceMakeHarness::new(
        None,
        "#!/bin/sh\nprintf '%s\\n' client \"$@\"\n\
         [ -z \"${SEEDDESK_VM_BUILD_FAULT_TWINS:-}\" ] || echo \"twins=$SEEDDESK_VM_BUILD_FAULT_TWINS\"\n\
         exit 7\n",
    );
    let workspace = harness.workspace.as_path();
    harness.write_makefile(&[], None);
    let make = |goal: &str| harness.run_make(goal, &[], false);
    let refused = make("check");
    assert_eq!(refused.status.code(), Some(2));
    assert!(output_stderr(&refused).contains("no SeedDesk worktree yet"));

    // Asset-repo-only chats route gates, focused/VM/full-repo diagnostics, and maintenance goals to
    // the broker; gate-info switches from broker to local gate checkout once created.
    // The checkout path includes ' and $ to verify make and shell pass it literally.
    let gate_checkout = harness.root().join("chat 'one' $HOME.gate");
    harness.write_makefile(&["our-apps".to_owned()], Some(&gate_checkout));
    let brokered = |goal: &str, variables: &[&str]| harness.run_make(goal, variables, true);
    let assert_refused = |goal: &str, variables: &[&str], message: &str| {
        let refused = brokered(goal, variables);
        assert_eq!(refused.status.code(), Some(2), "{goal} {variables:?}");
        assert!(
            output_lines(&refused).is_empty(),
            "{goal} {variables:?}: {refused:?}"
        );
        assert!(
            output_stderr(&refused).contains(message),
            "{goal} {variables:?}: {}",
            output_stderr(&refused)
        );
    };
    let checked = brokered("check", &["GATE_PROFILE=1", "KEEP_GOING=1"]);
    assert_eq!(
        checked.status.code(),
        Some(2),
        "make reports the client's failure"
    );
    assert_eq!(
        output_lines(&checked),
        [
            "client",
            "--seeddesk-mutator-build-client",
            "--profile",
            "--keep-going"
        ]
    );
    assert_refused("check", &["KEEP_GOING=2"], "KEEP_GOING must be 0 or 1");
    assert_eq!(
        output_lines(&brokered("flake-gate", &[])),
        ["client", "--seeddesk-mutator-flake-gate-client"]
    );
    assert_eq!(
        output_lines(&brokered("flake-gate", &["KEEP_GOING=1"])),
        [
            "client",
            "--seeddesk-mutator-flake-gate-client",
            "--keep-going"
        ]
    );
    assert_refused("flake-gate", &["KEEP_GOING=2"], "KEEP_GOING must be 0 or 1");
    for goal in [
        "fmt",
        "flake-gate-info",
        "tree-check",
        "third-party-notices",
        "lockfiles",
    ] {
        let output = brokered(goal, &[]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(
            output_lines(&output),
            [
                "client",
                "--seeddesk-mutator-focused-command-client",
                &format!("make {goal}")
            ]
        );
    }
    assert_eq!(
        output_lines(&brokered("lockfiles", &["CHECK=1"])),
        [
            "client",
            "--seeddesk-mutator-focused-command-client",
            "make lockfiles CHECK=1"
        ]
    );
    // The command line reaches the broker exactly as written: make expands
    // no `$` in it, and no shell splits it.
    let line =
        r#"./scripts/cargo.sh test "$HOME" 'a  b' $(echo hi) \$x "$(shell touch make-ran-it)" $("#;
    let focused = brokered("focused", &[&format!("CMD={line}")]);
    assert_eq!(focused.status.code(), Some(2), "{focused:?}");
    assert_eq!(
        output_lines(&focused),
        ["client", "--seeddesk-mutator-focused-command-client", line]
    );
    assert!(
        !workspace.join("make-ran-it").exists(),
        "make expanded the line"
    );
    let with_inputs = brokered(
        "focused",
        &[&format!("CMD={line}"), "INPUTS=external/inputs.json"],
    );
    assert_eq!(
        output_lines(&with_inputs),
        [
            "client",
            "--seeddesk-mutator-focused-command-client",
            line,
            "--inputs",
            "external/inputs.json"
        ]
    );
    // Before any gate or diagnostic made the gate checkout, gate-info asks
    // the broker, which makes it at canonical as the first gate would.
    for (variables, expected) in [
        (&[][..], "make gate-info"),
        (
            &["GATE_INFO_FORMAT=json"][..],
            "make gate-info GATE_INFO_FORMAT=json",
        ),
        (&["GATE_INFO_FORMAT=yaml"][..], "make gate-info"),
    ] {
        assert_eq!(
            output_lines(&brokered("gate-info", variables)),
            [
                "client",
                "--seeddesk-mutator-focused-command-client",
                expected
            ]
        );
    }
    // Which jobs are builds is read in that checkout, so before it exists
    // make job asks nothing.
    assert_refused("job", &["ID=build-core"], "make gate-info makes it first");
    // Once the gate checkout exists, gate-info runs locally without asking the broker so it answers
    // while a gate is running and never moves the checkout.
    write_file(gate_checkout.join(".git"), "gitdir: /nowhere\n");
    write_file(
        gate_checkout.join("Makefile"),
        "gate-info:\n\t@echo \"gate-info in $$(basename \"$$(pwd)\") for $$(basename \"$$SEEDDESK_MUTATOR_WORKTREE\") as $(GATE_INFO_FORMAT)\"\n",
    );
    for (variables, format) in [(&[][..], ""), (&["GATE_INFO_FORMAT=json"][..], "json")] {
        let information = brokered("gate-info", variables);
        assert!(information.status.success(), "{information:?}");
        assert_eq!(
            output_lines(&information),
            [format!(
                "gate-info in chat 'one' $HOME.gate for chat 'one' $HOME.gate as {format}"
            )]
        );
    }
    // The gate checkout's admission rules judge a focused line before the
    // broker is asked (a checkout without them, as above, refuses nothing):
    // a line they refuse never reaches the client, and one they admit does.
    write_file(
        gate_checkout.join("scripts/focused_admission.py"),
        "import sys\nprint('admission', *sys.argv[1:], sep='\\n')\n\
         sys.exit(1 if sys.argv[-1].startswith('refused') else 0)\n",
    );
    let checkout = gate_checkout.to_str().unwrap();
    let refused = brokered("focused", &["CMD=refused $HOME"]);
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert_eq!(
        output_lines(&refused),
        ["admission", "--root", checkout, "--", "refused $HOME"]
    );
    let admitted = brokered("focused", &["CMD=admitted $HOME"]);
    assert_eq!(admitted.status.code(), Some(2), "{admitted:?}");
    assert_eq!(
        output_lines(&admitted),
        [
            "admission",
            "--root",
            checkout,
            "--",
            "admitted $HOME",
            "client",
            "--seeddesk-mutator-focused-command-client",
            "admitted $HOME"
        ]
    );
    // EXPORT names the folder the line's result comes back in, at its head.
    let exported = brokered(
        "focused",
        &["CMD=admitted $HOME", "EXPORT=.artifacts/footage/take-1"],
    );
    assert_eq!(
        output_lines(&exported),
        [
            "admission",
            "--root",
            checkout,
            "--export=.artifacts/footage/take-1",
            "--",
            "admitted $HOME",
            "client",
            "--seeddesk-mutator-focused-command-client",
            "SEEDDESK_FOCUSED_EXPORT=.artifacts/footage/take-1 admitted $HOME"
        ]
    );
    // make job validates against the gate checkout's definitions and only forwards build jobs to
    // the broker; non-build jobs, malformed names, ONLY, and REPEAT are refused before reaching the
    // client.
    write_file(
        gate_checkout.join("scripts/test_jobs.py"),
        "import sys\nprint('kind', *sys.argv[1:], sep='\\n')\n\
         sys.exit(0 if sys.argv[-1].startswith('build-') else 2)\n",
    );
    let build = brokered("job", &["ID=build-rust-mutator"]);
    assert_eq!(build.status.code(), Some(2), "{build:?}");
    assert_eq!(
        output_lines(&build),
        [
            "kind",
            "--root",
            checkout,
            "build-job",
            "build-rust-mutator",
            "client",
            "--seeddesk-mutator-focused-command-client",
            "make job ID=build-rust-mutator"
        ]
    );
    let tests = brokered("job", &["ID=tests-root-footage"]);
    assert_eq!(tests.status.code(), Some(2), "{tests:?}");
    assert_eq!(
        output_lines(&tests),
        [
            "kind",
            "--root",
            checkout,
            "build-job",
            "tests-root-footage"
        ]
    );
    for variables in [
        &[][..],
        &["ID=build-x;id"][..],
        &["ID=build core"][..],
        &["ID=build-core", "ONLY=a::b"][..],
        &["ID=build-core", "REPEAT=3"][..],
    ] {
        let refused = brokered("job", variables);
        assert_eq!(refused.status.code(), Some(2), "{variables:?}");
        assert!(
            output_lines(&refused).is_empty(),
            "{variables:?}: {refused:?}"
        );
    }
    // Every selection a SeedDesk worktree's make test-vm takes reaches the
    // client, which judges it before it asks the broker.
    for (variables, expected) in [
        (
            &["VM_MODE=desktop", "VM_CASE=sshfs"][..],
            &[
                "client",
                "--seeddesk-mutator-test-vm-client",
                "desktop",
                "sshfs",
            ][..],
        ),
        (
            &["VM_MODE=full"][..],
            &["client", "--seeddesk-mutator-test-vm-client", "full"][..],
        ),
        (
            &[
                "VM_MODE=desktop",
                "VM_CASE=appearance",
                "VM_REPEAT=25",
                "VM_REPEAT_FIRST=3",
                "VM_PROFILE=narrow",
                "VM_SEED=ab",
                "VM_REVISION=HEAD^",
            ][..],
            &[
                "client",
                "--seeddesk-mutator-test-vm-client",
                "desktop",
                "appearance",
                "VM_REPEAT=25",
                "VM_REPEAT_FIRST=3",
                "VM_PROFILE=narrow",
                "VM_SEED=ab",
                "VM_REVISION=HEAD^",
            ][..],
        ),
        (
            &["VM_MODE=full", "VM_REVISION=main@{1} ~2"][..],
            &[
                "client",
                "--seeddesk-mutator-test-vm-client",
                "full",
                "VM_REVISION=main@{1} ~2",
            ][..],
        ),
    ] {
        assert_eq!(output_lines(&brokered("test-vm", variables)), expected);
    }
    assert_eq!(
        output_lines(&brokered("vm-build", &[])),
        ["client", "--seeddesk-mutator-vm-build-client"]
    );
    assert_eq!(
        output_lines(&brokered("vm-build", &["FAULT_TWINS=1"])),
        ["client", "--seeddesk-mutator-vm-build-client", "twins=1"]
    );
    assert_refused("vm-build", &["FAULT_TWINS=2"], "FAULT_TWINS is 1 or unset.");
    assert_eq!(
        output_lines(&brokered("test-all-profile", &[])),
        ["client", "--seeddesk-mutator-test-all-profile-client"]
    );
    assert_eq!(
        output_lines(&brokered("test-all-profile", &["PROFILE_MODE=heavy"])),
        [
            "client",
            "--seeddesk-mutator-test-all-profile-client",
            "heavy"
        ]
    );
    for (goal, variables, message) in [
        (
            "test-all-profile",
            &["KEEP_GOING=1"][..],
            "do not take KEEP_GOING",
        ),
        (
            "test-all-profile",
            &["RECORDS_DIRECTORY=records"][..],
            "retained records",
        ),
        (
            "test-all-profile",
            &["VM_KEEP_GOING=1"][..],
            "do not take KEEP_GOING",
        ),
        (
            "test-all-profile",
            &["PROFILE_MODE=medium"][..],
            "PROFILE_MODE=light|heavy",
        ),
        (
            "test-vm",
            &["VM_MODE=desktop", "VM_KEEP_GOING=1"][..],
            "requires an open SeedDesk worktree",
        ),
    ] {
        assert_refused(goal, variables, message);
    }
    let refused = brokered("build", &[]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(output_stdout(&refused).is_empty());
    let said = output_stderr(&refused);
    assert!(said.contains("no SeedDesk worktree yet"), "{said}");
    assert!(
        said.contains(
            "make fmt, make flake-gate-info, make lockfiles, make tree-check and make \
             third-party-notices run for its worktrees in our-apps against canonical"
        ),
        "{said}"
    );
    harness.write_makefile(&[], None);

    let worktree = workspace.join("SeedDesk");
    write_file(worktree.join(".git"), "gitdir: /nowhere\n");
    write_file(
        worktree.join("Makefile"),
        "check gate-info flake-gate test-vm fmt flake-gate-info lockfiles tree-check third-party-notices:\n\t@echo \"$@ in $$(basename $$(pwd))\"\n\
         unexport CMD\n\
         focused: export SEEDDESK_FOCUSED_COMMAND = $(value CMD)\n\
         focused:\n\t@printf '%s\\n' \"focused in $$(basename $$(pwd)): $$SEEDDESK_FOCUSED_COMMAND\"\n",
    );
    for goal in [
        "check",
        "gate-info",
        "flake-gate",
        "test-vm",
        "fmt",
        "flake-gate-info",
        "lockfiles",
        "tree-check",
        "third-party-notices",
    ] {
        let forwarded = make(goal);
        assert!(forwarded.status.success(), "{forwarded:?}");
        assert_eq!(
            output_stdout(&forwarded).trim(),
            format!("{goal} in SeedDesk")
        );
    }
    let forwarded = harness.run_make("focused", &[&format!("CMD={line}")], false);
    assert!(forwarded.status.success(), "{forwarded:?}");
    assert_eq!(
        output_stdout(&forwarded).trim(),
        format!("focused in SeedDesk: {line}")
    );
    assert!(
        !workspace.join("make-ran-it").exists(),
        "make expanded the line"
    );
    assert!(
        !worktree.join("make-ran-it").exists(),
        "make expanded the line"
    );
}

#[test]
fn archive_cleanup_keeps_a_switched_detached_or_foreign_checkout_before_any_retirement() {
    for mode in ["switched", "detached", "foreign", "correct"] {
        let (_temporary, repository) = test_repository();
        let (_foreign_temporary, foreign) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let opened = opened_workspace_chat(&repository, 71);
        commit_file(&opened.path, "dirty-sentinel", "committed", "sentinel");
        if mode == "switched" {
            git_in(&opened.path, &["switch", "-c", "unrelated-fixture"]);
        }
        if mode == "detached" {
            git_in(&opened.path, &["switch", "--detach"]);
        }
        if mode == "foreign" {
            write_file(
                opened.path.join(".git"),
                format!("gitdir: {}\n", foreign.join(".git").display()),
            );
        }
        write_file(opened.path.join("dirty-sentinel"), "dirty");
        write_file(opened.path.join("untracked-sentinel"), "untracked");
        let proof = opened.vm_baseline_path.join("retained-proof");
        write_file(&proof, "retained");
        let result = remove_archived_directory(&store, &repository, &opened);
        if mode == "correct" {
            assert!(result.unwrap());
            assert!(!opened.directory.exists());
        } else {
            assert!(format!("{:#}", result.unwrap_err()).contains("was kept"));
            assert_eq!(
                fs::read(opened.path.join("dirty-sentinel")).unwrap(),
                b"dirty"
            );
            assert_eq!(
                fs::read(opened.path.join("untracked-sentinel")).unwrap(),
                b"untracked"
            );
            assert_eq!(fs::read(proof).unwrap(), b"retained");
        }
    }
}

/// Symlinks in chat Git dirs fail opening naming the link without touching external targets; once
/// removed, opening succeeds and keeps Git logs as regular files.
#[test]
fn a_link_in_a_chats_git_folders_fails_its_opening_and_leaves_the_target_alone() {
    use std::os::unix::fs::symlink;
    for case in ["branch reflog", "logs/HEAD", "logs/ORIG_HEAD"] {
        let (temporary, repository) = test_repository();
        let head = git_head(&repository);
        let workspace = workspace_chat(&repository, 41);
        let common = workspace.common_git_directory.clone();
        let link = match case {
            "branch reflog" => common.join("logs/refs/heads").join(&workspace.branch),
            "logs/HEAD" => workspace.private_git_directory.join("logs/HEAD"),
            _ => workspace.private_git_directory.join("logs/ORIG_HEAD"),
        };
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        let marker = temporary.path().join("marker");
        write_file(&marker, "the person's file\n");
        symlink(&marker, &link).unwrap();

        let opening = workspace.open_worktree_at(&head, "main", &head);
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            "the person's file\n",
            "{case}"
        );
        let opened = if case == "logs/ORIG_HEAD" {
            // `git reset` reports a failed `ORIG_HEAD` update and goes on:
            // the checkout itself stands, and the link's target is untouched.
            let opened = opening.unwrap();
            assert!(fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink());
            fs::remove_file(&link).unwrap();
            opened
        } else {
            let error = opening
                .err()
                .unwrap_or_else(|| panic!("{case}: the opening succeeded"));
            let detail = format!("{error:#}");
            // Git names the path as it opened it, below the common Git
            // directory.
            let named = link.strip_prefix(&common).unwrap();
            assert!(
                detail.contains(named.to_str().unwrap()) && detail.contains("Permission denied"),
                "{case}: the refusal names the link: {detail}"
            );
            fs::remove_file(&link).unwrap();
            workspace.open_worktree_at(&head, "main", &head).unwrap()
        };
        assert_eq!(git_head(&opened.path), head, "{case}");
        let branch_reflog = common.join("logs/refs/heads").join(&workspace.branch);
        assert!(
            fs::symlink_metadata(&branch_reflog).unwrap().is_file(),
            "{case}"
        );
        assert!(
            fs::read_to_string(&branch_reflog)
                .unwrap()
                .contains("branch: Created from"),
            "{case}"
        );
        let head_log = workspace.private_git_directory.join("logs/HEAD");
        assert!(fs::symlink_metadata(&head_log).unwrap().is_file(), "{case}");
        assert!(
            fs::read_to_string(&head_log)
                .unwrap()
                .contains("reset: moving to"),
            "{case}"
        );
        assert_eq!(fs::read_to_string(&marker).unwrap(), "the person's file\n");
    }
}

/// A link put at the worktree's name while it is being opened is never
/// replaced and never worked in: the finished worktree waits in the staging
/// folder, and the next opening moves it in without checking it out again.
#[test]
fn a_link_put_at_the_worktrees_name_during_its_opening_is_never_worked_in() {
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    let (temporary, repository) = test_repository();
    let head = git_head(&repository);
    let workspace = workspace_chat(&repository, 42);
    // A repository of the person's whose Git settings start a program.
    let foreign = temporary.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    git_in(&foreign, &["init", "-q", "-b", "main"]);
    write_file(foreign.join("kept.txt"), "kept\n");
    let started = temporary.path().join("fsmonitor-started");
    let monitor = temporary.path().join("fsmonitor");
    write_executable(
        &monitor,
        0o755,
        format!("#!/bin/sh\ntouch '{}'\n", started.display()),
    );
    git_in(
        &foreign,
        &["config", "core.fsmonitor", monitor.to_str().unwrap()],
    );
    fs::set_permissions(&foreign, fs::Permissions::from_mode(0o750)).unwrap();
    let tracked = "crates/seeddesk-desktop/src/main.rs";
    let staged_inode = std::rc::Rc::new(std::cell::Cell::new(0));
    {
        let foreign = foreign.clone();
        let staged_inode = staged_inode.clone();
        super::directory::BEFORE_WORKTREE_MOVE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |worktree: &Path| {
                let staged = super::directory::opening_folder_path(worktree.parent().unwrap())
                    .unwrap()
                    .join(worktree.file_name().unwrap());
                staged_inode.set(fs::metadata(staged.join(tracked)).unwrap().ino());
                symlink(&foreign, worktree).unwrap();
            }));
        });
    }

    let error = workspace
        .open_worktree_at(&head, "main", &head)
        .unwrap_err();
    let detail = format!("{error:#}");
    assert!(detail.contains("is in the way"), "{detail}");
    assert!(
        detail.contains(workspace.path.to_str().unwrap()),
        "{detail}"
    );
    assert!(!started.exists(), "no Git ran in the person's repository");
    assert_eq!(
        sorted_entry_names(&foreign),
        [".git", "kept.txt"],
        "nothing of the chat landed in the person's repository"
    );
    assert_eq!(
        fs::read_to_string(foreign.join("kept.txt")).unwrap(),
        "kept\n"
    );
    assert_eq!(
        fs::metadata(&foreign).unwrap().permissions().mode() & 0o7777,
        0o750
    );
    assert!(fs::symlink_metadata(&workspace.path)
        .unwrap()
        .file_type()
        .is_symlink());

    fs::remove_file(&workspace.path).unwrap();
    let opened = workspace.open_worktree_at(&head, "main", &head).unwrap();
    assert_eq!(git_head(&opened.path), head);
    assert_eq!(
        fs::metadata(opened.path.join(tracked)).unwrap().ino(),
        staged_inode.get(),
        "the staged checkout was moved in, not made again"
    );
    assert!(!opened.inspect().unwrap().dirty);
    let staging = super::directory::opening_folder_path(&workspace.directory).unwrap();
    assert_eq!(sorted_entry_names(&staging), Vec::<String>::new());
    assert!(!started.exists());
}

/// A link at the worktree's name before the opening is put back where it
/// was and refused, and what it points at is not touched.
#[test]
fn a_link_at_the_worktrees_name_before_its_opening_is_refused_and_put_back() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let (temporary, repository) = test_repository();
    let head = git_head(&repository);
    let workspace = workspace_chat(&repository, 43);
    let target = temporary.path().join("elsewhere");
    fs::create_dir(&target).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
    symlink(&target, &workspace.path).unwrap();

    let error = workspace
        .open_worktree_at(&head, "main", &head)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("is not a directory"),
        "{error:#}"
    );
    assert!(fs::symlink_metadata(&workspace.path)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read_link(&workspace.path).unwrap(), target);
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o7777,
        0o700
    );
    assert_eq!(sorted_entry_names(&target), Vec::<String>::new());
    let staging = super::directory::opening_folder_path(&workspace.directory).unwrap();
    assert_eq!(sorted_entry_names(&staging), Vec::<String>::new());
}
