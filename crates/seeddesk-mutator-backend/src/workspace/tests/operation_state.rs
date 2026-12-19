use super::lifecycle_tests::helpers::*;
use super::*;
use crate::test_git::{commit_file_at, git_head, git_in, git_path, git_succeeds};
use crate::tests_prelude::*;

/// Bypass the ordinary adapter to exercise fallback recovery of old Git state.
/// The real agent mounts keep common metadata read-only, with only this chat's
/// objects, worktree metadata and branch writable.
fn sandbox_git(workspace: &ChatWorkspace, args: &[&str]) -> String {
    let mut arguments = vec![
        "-c",
        "mkdir -p target; /run/seeddesk-native-git -c gc.auto=0 \"$@\" >target/operation-output 2>&1; exit 0", // atomic-write: exempt captured output, read after the sandbox exits
        "git-operation",
    ];
    arguments.extend_from_slice(args);
    assert!(run_sandboxed(workspace, "/bin/sh", &arguments));
    fs::read_to_string(workspace.path.join("target/operation-output")).unwrap()
}

#[test]
fn gate_settles_a_real_read_only_common_directory_pick_before_a_following_merge() {
    let (_temporary, repository, workspace) = create_workspace(68);
    let before = commit_file_at(&workspace.path, "CHAT.md", "chat work\n", "chat work");
    let repair = commit_file_at(&repository, "REPAIR.md", "repair\n", "repair");
    let output = sandbox_git(&workspace, &["cherry-pick", &repair]);
    assert!(
        output.contains("packed-refs.lock") && output.contains("Read-only file system"),
        "{output}"
    );
    let picked = git_head(&workspace.path);
    assert_ne!(
        picked, before,
        "Git made the commit despite its cleanup failure"
    );
    assert!(git_path(&workspace.path, "CHERRY_PICK_HEAD").is_file());
    assert!(git_path(&workspace.path, "AUTO_MERGE").is_file());
    assert!(git_in(&workspace.path, &["status", "--porcelain"]).is_empty());
    assert!(git_in(&workspace.path, &["status"]).contains("currently cherry-picking"));

    let mut notices = Vec::new();
    let (accepted_head, preview) = crate::gate::prepare_brokered_build(&workspace, |notice| {
        notices.push(notice);
        Ok(())
    })
    .unwrap();
    assert_eq!(accepted_head, picked);
    assert_eq!(
        preview,
        seeddesk_core::repository_apps::PreviewScope::Documentation
    );
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("CHERRY_PICK_HEAD, AUTO_MERGE"));
    assert!(!git_path(&workspace.path, "CHERRY_PICK_HEAD").exists());
    assert!(!git_path(&workspace.path, "AUTO_MERGE").exists());
    assert!(!git_in(&workspace.path, &["status"]).contains("cherry-picking"));
    let incoming = commit_file_at(&repository, "NEXT.md", "next\n", "another branch advanced");
    git_in(&workspace.path, &["merge", "--no-edit", &incoming]);
    assert!(workspace.path.join("NEXT.md").is_file());
    assert!(
        settle_concluded_sequencer_markers(&crate::chat_git_for_test(&workspace.path))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_real_conflicted_pick_is_refused_and_its_aborted_leftover_is_settled() {
    let (_temporary, repository, workspace) = create_workspace(69);
    let file = "crates/seeddesk-desktop/src/main.rs";
    let before = commit_file_at(&workspace.path, file, "fn chat() {}\n", "chat");
    let repair = commit_file_at(&repository, file, "fn repair() {}\n", "repair");
    sandbox_git(&workspace, &["cherry-pick", &repair]);
    let pick_marker = git_path(&workspace.path, "CHERRY_PICK_HEAD");
    let retained = fs::read(&pick_marker).unwrap();
    let unmerged = git_in(&workspace.path, &["ls-files", "--unmerged"]);
    assert!(!unmerged.is_empty());
    let error = crate::gate::prepare_brokered_build(&workspace, |_| {
        panic!("unfinished pick cannot report cleanup")
    })
    .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("index has unresolved conflicts"),
        "{message}"
    );
    assert!(message.contains(pick_marker.to_str().unwrap()), "{message}");
    assert_eq!(fs::read(&pick_marker).unwrap(), retained);
    let merge = merge_into_worktree(&workspace.git_places(), &repair, "repair", &mut |_| {
        panic!("unfinished pick cannot be cleared")
    })
    .unwrap();
    assert!(
        matches!(merge, IncomingMerge::Refused { reason, .. } if reason.contains("unresolved conflicts"))
    );
    assert_eq!(
        git_in(&workspace.path, &["ls-files", "--unmerged"]),
        unmerged
    );
    assert_eq!(git_head(&workspace.path), before);

    let output = sandbox_git(&workspace, &["cherry-pick", "--abort"]);
    assert!(output.contains("packed-refs.lock"), "{output}");
    assert!(pick_marker.is_file());
    assert_eq!(git_head(&workspace.path), before);
    crate::gate::prepare_brokered_build(&workspace, |_| Ok(())).unwrap();
    assert!(!pick_marker.exists());
    assert_eq!(git_head(&workspace.path), before);
    assert_eq!(
        fs::read_to_string(workspace.path.join(file)).unwrap(),
        "fn chat() {}\n"
    );
}

#[test]
fn active_operations_and_dirty_trees_keep_every_marker_and_name_the_state() {
    let (_temporary, _repository, workspace) = create_workspace(70);
    let head = git_head(&workspace.path);
    let pick = git_path(&workspace.path, "CHERRY_PICK_HEAD");
    write_file(&pick, &head);
    for state in [
        "MERGE_HEAD",
        "sequencer",
        "rebase-merge",
        "rebase-apply",
        "BISECT_START",
        "index.lock",
    ] {
        let path = git_path(&workspace.path, state);
        write_file(&path, &head);
        let message = format!(
            "{:#}",
            settle_concluded_sequencer_markers(&crate::chat_git_for_test(&workspace.path))
                .unwrap_err()
        );
        assert!(
            message.contains(path.to_str().unwrap()),
            "{state}: {message}"
        );
        assert!(pick.exists());
        fs::remove_file(path).unwrap();
    }
    let file = workspace.path.join("crates/seeddesk-desktop/src/main.rs");
    let original = fs::read(&file).unwrap();
    write_file(&file, "uncommitted\n");
    assert!(
        settle_concluded_sequencer_markers(&crate::chat_git_for_test(&workspace.path)).is_err()
    );
    git_in(&workspace.path, &["add", "."]);
    assert!(
        settle_concluded_sequencer_markers(&crate::chat_git_for_test(&workspace.path)).is_err()
    );
    write_file(&file, original);
    git_in(&workspace.path, &["add", "."]);
    write_file(workspace.path.join("untracked"), "pending\n");
    assert!(
        settle_concluded_sequencer_markers(&crate::chat_git_for_test(&workspace.path)).is_err()
    );
    assert!(pick.exists());
}

#[test]
fn revert_and_auto_merge_leftovers_are_settled_even_without_a_pick_marker() {
    let (_temporary, _repository, workspace) = create_workspace(71);
    for name in ["REVERT_HEAD", "AUTO_MERGE"] {
        let path = git_path(&workspace.path, name);
        let before = git_head(&workspace.path);
        write_file(&path, &before);
        let notice = settle_concluded_sequencer_markers(&crate::chat_git_for_test(&workspace.path))
            .unwrap()
            .unwrap();
        assert!(notice.contains(name));
        assert!(!path.exists());
        assert_eq!(git_head(&workspace.path), before);
    }
}

#[test]
fn a_delegated_merge_reports_cleanup_once_and_preserves_both_histories() {
    let (_temporary, repository, workspace) = create_workspace(72);
    let proposal_oid = commit_file_at(&workspace.path, "CHAT.md", "proposal\n", "proposal");
    let integration_oid = commit_file_at(
        &repository,
        "INTEGRATION.md",
        "integration\n",
        "integration",
    );
    let conflict = ProposalConflictMerge {
        repositories: Vec::new(),
        operation_id: "52525252-2323-4545-8787-525252525252".to_owned(),
        proposal_id: "proposal-marker-cleanup".to_owned(),
        proposal_oid: proposal_oid.clone(),
        integration_oid: integration_oid.clone(),
        model: AgentModel::CodexSol,
        notice: None,
    };
    let pick = git_path(&workspace.path, "CHERRY_PICK_HEAD");
    write_file(&pick, &proposal_oid);
    let mut notices = Vec::new();
    let outcome = merge_proposal_conflict_into_worktree(
        &workspace.git_places(),
        &conflict,
        "delegated integration",
        &mut |line| notices.push(line),
    )
    .unwrap();
    assert!(matches!(outcome, IncomingMerge::Merged { .. }));
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("Cleared leftover Git operation markers"));
    assert!(!pick.exists());
    for ancestor in [&proposal_oid, &integration_oid] {
        assert!(git_succeeds(
            &workspace.path,
            &["merge-base", "--is-ancestor", ancestor, "HEAD"],
        ));
    }
    // An idempotent delegation still settles a later leftover, even though
    // no further merge is needed, and reports nothing after it is settled.
    write_file(&pick, &proposal_oid);
    let outcome = merge_proposal_conflict_into_worktree(
        &workspace.git_places(),
        &conflict,
        "delegated integration",
        &mut |line| notices.push(line),
    )
    .unwrap();
    assert!(matches!(outcome, IncomingMerge::AlreadyCurrent { .. }));
    assert_eq!(notices.len(), 2);
    merge_proposal_conflict_into_worktree(
        &workspace.git_places(),
        &conflict,
        "delegated integration",
        &mut |_| panic!("already settled"),
    )
    .unwrap();
}
