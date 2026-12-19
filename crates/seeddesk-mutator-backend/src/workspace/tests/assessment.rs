use super::assessment::*;
use super::lifecycle_tests::helpers::{create_workspace, write_file};
use super::merge::*;
use super::*;
use crate::dependency_approvals::DependencyApprovalLists;
use crate::test_git::{
    commit_file_at, commit_files, commit_files_with_message, git_has_ref, git_head, git_in,
    git_succeeds, merge_side_branch,
};
use crate::tests_prelude::*;

#[test]
fn workspace_observation_does_not_refresh_the_git_index() {
    let (_temporary, repository, workspace) = create_workspace(78);
    let index = git_in(
        &workspace.path,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    let index = Path::new(index.trim());
    let before = fs::read(index).unwrap();
    // Replace a tracked inode without changing its contents. A normal status
    // now refreshes cached stat data even though the worktree is clean.
    let source = workspace.path.join("crates/seeddesk-desktop/src/main.rs");
    let replacement = workspace.path.join("replacement");
    seeddesk_atomic_file::write(&replacement, fs::read(&source).unwrap()).unwrap();
    fs::rename(replacement, source).unwrap();

    assert!(!workspace.inspect().unwrap().dirty);
    assert!(
        fs::read(index).unwrap() == before,
        "workspace inspection wrote the index"
    );

    // Prove the fixture required a refresh; this direct command intentionally
    // opts in to Git's ordinary cache write.
    let refreshed = Command::new("git")
        .arg("-C")
        .arg(&workspace.path)
        .args(["status", "--porcelain"])
        .env("GIT_OPTIONAL_LOCKS", "1")
        .output()
        .unwrap();
    assert!(refreshed.status.success(), "{refreshed:?}");
    assert!(
        fs::read(index).unwrap() != before,
        "the fixture did not require a refresh"
    );

    // The ordinary status helper observes the main checkout without refreshing
    // its index either.
    let repo_index = git_in(
        &repository,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    let repo_index = Path::new(repo_index.trim());
    let repo_before = fs::read(repo_index).unwrap();
    let repo_source = repository.join("crates/seeddesk-desktop/src/main.rs");
    let repo_replacement = repository.join("replacement");
    seeddesk_atomic_file::write(&repo_replacement, fs::read(&repo_source).unwrap()).unwrap();
    fs::rename(repo_replacement, repo_source).unwrap();
    assert!(checkout_git_status(
        &repository,
        &["status", "--porcelain"],
        "observe status through the exit-status helper",
    )
    .unwrap());
    assert!(
        fs::read(repo_index).unwrap() == repo_before,
        "status observation wrote the index"
    );
    let repo_refreshed = Command::new("git")
        .arg("-C")
        .arg(&repository)
        .args(["status", "--porcelain"])
        .env("GIT_OPTIONAL_LOCKS", "1")
        .output()
        .unwrap();
    assert!(repo_refreshed.status.success(), "{repo_refreshed:?}");
    assert!(
        fs::read(repo_index).unwrap() != repo_before,
        "the main checkout fixture did not require a refresh"
    );
}

#[test]
fn an_application_change_joined_by_the_desktop_is_previewed_as_a_generation() {
    let (_temporary, _repository, workspace) = create_workspace(77);
    commit_file_at(
        &workspace.path,
        "apps/first-app/src/main.rs",
        "fn main() { println!(\"changed app\"); }\n",
        "change an app",
    );
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::registry(["first-app".to_owned()]).unwrap()
    );

    commit_file_at(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"changed desktop\"); }\n",
        "change desktop",
    );
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Bundle
    );
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::HotReloadable
    );
}

#[test]
fn workspace_requires_commits_and_classifies_stable_broker_paths() {
    let (_temporary, _repository, workspace) = create_workspace(8);
    write_file(
        workspace.path.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() { println!(\"generation\"); }\n",
    );
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::CommitRequired
    );
    git_in(
        &workspace.path,
        &["add", "crates/seeddesk-desktop/src/main.rs"],
    );
    git_in(
        &workspace.path,
        &["commit", "-q", "-m", "generation change"],
    );
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::HotReloadable
    );

    write_file(
        workspace.path.join("src/compositor.rs"),
        "// changed stable broker\n",
    );
    let assessment = workspace.inspect().unwrap();
    assert_eq!(
        assessment.eligibility,
        HotReloadEligibility::CommitRequired,
        "an uncommitted stable change still needs a commit before any action"
    );
    assert!(assessment
        .changed_paths
        .iter()
        .any(|path| path == "src/compositor.rs"));

    git_in(&workspace.path, &["add", "src/compositor.rs"]);
    git_in(&workspace.path, &["commit", "-q", "-m", "broker change"]);
    let assessment = workspace.inspect().unwrap();
    assert!(matches!(
        assessment.eligibility,
        HotReloadEligibility::MergeWithoutPreview { ref stable_paths, .. }
            if stable_paths.iter().any(|path| path == "src/compositor.rs")
    ));
}

/// Markdown a standing program embeds is a change to that program: it has no
/// documentation offer, and no inherited runtime holds its new contents.
#[test]
fn embedded_markdown_is_a_stable_change_with_a_complete_runtime() {
    let (_temporary, repository) = test_repository();
    commit_files_with_message(
        &repository,
        &[
            ("GUIDE.md", "first\n"),
            (
                "src/compositor.rs",
                "pub fn run() { let _ = include_str!(\"../GUIDE.md\"); }\n",
            ),
        ],
        "embed the guide",
    );
    let workspace = ChatWorkspace::create(&repository, 109).unwrap();
    let base = workspace.base_oid.clone();

    commit_file_at(
        &workspace.path,
        "README.md",
        "documentation\n",
        "documentation",
    );
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::DocumentationOnly
    );
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Documentation
    );
    assert_eq!(
        crate::preview_since(&workspace, &base).unwrap(),
        PreviewScope::Documentation
    );

    commit_file_at(&workspace.path, "GUIDE.md", "second\n", "reword the guide");
    let eligibility = workspace.inspect().unwrap().eligibility;
    assert!(
        matches!(
            &eligibility,
            HotReloadEligibility::MergeWithoutPreview { stable_paths, .. }
                if stable_paths == &["GUIDE.md"]
        ),
        "{eligibility:?}"
    );
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Bundle
    );
    assert_eq!(
        crate::preview_since(&workspace, &base).unwrap(),
        PreviewScope::Bundle
    );
}

#[test]
fn markdown_only_workspace_is_gate_free_and_does_not_widen_mixed_work() {
    let (_temporary, _repository, workspace) = create_workspace(108);
    write_file(workspace.path.join("README.md"), "documentation\n");
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::CommitRequired
    );
    git_in(&workspace.path, &["add", "README.md"]);
    git_in(&workspace.path, &["commit", "-q", "-m", "documentation"]);
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::DocumentationOnly
    );
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Documentation
    );

    commit_file_at(
        &workspace.path,
        "crates/seeddesk-mutator/src/main.rs",
        "fn main() { println!(\"changed\"); }\n",
        "Mutator",
    );
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Bundle
    );
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::HotReloadable
    );
}

#[test]
fn base_advance_counts_the_commits_the_base_branch_landed_since_the_chat_forked() {
    let (_temporary, repository, workspace) = create_workspace(41);
    assert_eq!(
        workspace.inspect().unwrap().base_advance,
        BaseAdvance::Commits(0),
        "a chat starts level with the branch its work will merge into"
    );

    commit_file_at(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"chat work\"); }\n",
        "chat work",
    );
    assert_eq!(
        workspace.inspect().unwrap().base_advance,
        BaseAdvance::Commits(0),
        "the chat's own commits are not commits its base stands ahead by"
    );

    for landed in ["first landed", "second landed"] {
        commit_file_at(&repository, "landed", format!("{landed}\n"), landed);
    }
    assert_eq!(
        workspace.inspect().unwrap().base_advance,
        BaseAdvance::Commits(2),
        "everything the base branch gained stands ahead of this chat"
    );
}

#[test]
fn automatic_protocol_merge_refuses_a_rewritten_canonical_history() {
    let (_temporary, repository, workspace) = create_workspace(44);
    let original_head = commit_file_at(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"chat work\"); }\n",
        "chat work",
    );
    let tree = git_in(&repository, &["rev-parse", "HEAD^{tree}"]);
    let rewritten = git_in(
        &repository,
        &["commit-tree", &tree, "-m", "rewritten canonical"],
    );

    let outcome = automatically_merge_worktree(
        &workspace.git_places(),
        &workspace.base_oid,
        &rewritten,
        "current main",
    )
    .unwrap();
    assert!(matches!(
        outcome,
        IncomingMerge::Refused { ref reason, .. }
            if reason.contains("no longer descends")
    ));
    assert_eq!(git_head(&workspace.path), original_head);
    assert!(!git_has_ref(&workspace.path, "MERGE_HEAD"));
}

/// An accepted commit that already carries current canonical leaves its agent
/// nothing to do about the mismatch, so the person is told directly and the
/// agent is handed no turn that would only repeat it.
#[test]
fn an_already_current_accepted_commit_tells_the_person_and_asks_the_agent_nothing() {
    let merge = IncomingMerge::AlreadyCurrent {
        incoming: "a".repeat(40),
    };
    assert_eq!(
        automatic_merge_instruction(&merge, "main", crate::BuildReadiness::Ready),
        None
    );
    let notice = automatic_merge_notice(&merge, "main", crate::BuildReadiness::Ready)
        .expect("the person is told what the remaining mismatch needs");
    assert!(
        notice.contains("SeedDesk that is running is older"),
        "{notice}"
    );
    assert!(
        notice.contains("another build cannot change that"),
        "{notice}"
    );
    assert!(notice.contains("Restart SeedDesk"), "{notice}");
    assert!(notice.contains("Mutator title bar"), "{notice}");
    assert!(
        notice.contains("hold Shift on Try this version"),
        "{notice}"
    );
    assert!(notice.contains("Merge untested"), "{notice}");
    assert!(
        !notice.contains("make check") && !notice.contains("Tell the user"),
        "a notice for the person carries no instruction for an agent: {notice}"
    );
}

/// Handshake mismatches are outside the chat's reach, but the gate attestation behind Merge
/// untested is not; telling an unaccepted commit not to re-run `make check` would strand it with
/// neither offer.
#[test]
fn an_already_current_protocol_update_still_asks_an_unbuilt_commit_for_its_gate() {
    let merge = IncomingMerge::AlreadyCurrent {
        incoming: "a".repeat(40),
    };
    let instruction = automatic_merge_instruction(&merge, "main", crate::BuildReadiness::Required)
        .expect("the agent is told what the commit is still missing");
    assert!(instruction.contains("already contains the current canonical"));
    assert!(instruction.contains("cannot change the protocol"));
    assert!(instruction.contains("has not passed the authoritative check"));
    assert!(instruction.contains("run `make check`"));
    assert!(
        !instruction.contains("Do not run `make check`"),
        "{instruction}"
    );
    assert!(instruction.contains("Restart SeedDesk"));
    assert!(instruction.contains("Merge untested"));
    assert_eq!(
        automatic_merge_notice(&merge, "main", crate::BuildReadiness::Required),
        None,
        "the agent relays the mismatch alongside the gate it still owes"
    );
}

#[test]
fn a_vanished_base_branch_leaves_the_distance_unknown_without_failing_the_inspection() {
    let (_temporary, repository, workspace) = create_workspace(42);
    commit_file_at(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"generation\"); }\n",
        "generation change",
    );
    git_in(&repository, &["branch", "-m", "main", "renamed-away"]);

    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.base_advance, BaseAdvance::Unknown);
    assert_eq!(
        assessment.eligibility,
        HotReloadEligibility::HotReloadable,
        "a base branch nothing can count against must not cost the chat its own verdict"
    );
}

#[test]
fn base_advance_summary_names_the_distance_without_guessing_at_one() {
    assert_eq!(BaseAdvance::Commits(0).summary(), "up to date");
    assert_eq!(BaseAdvance::Commits(1).summary(), "1 commit ahead");
    assert_eq!(BaseAdvance::Commits(12).summary(), "12 commits ahead");
    assert_eq!(
        BaseAdvance::Unknown.summary(),
        "distance unknown",
        "a base nothing counted must never read as a base standing level"
    );
}

#[test]
fn stable_boundary_merge_history_is_offered_for_unreviewed_merge() {
    let (_temporary, _repository, workspace) = create_workspace(28);
    commit_file_at(
        &workspace.path,
        "src/compositor.rs",
        "// stable primary change\n",
        "stable primary",
    );
    // The side parts from the chat's own commit, so both lines are this
    // chat's work. A side that parted at the base would be work the chat
    // took in rather than made, which the range subtracts instead.
    merge_side_branch(
        &workspace.path,
        "mutator-test-stable-merge-side",
        None,
        &workspace.branch,
        &[("src/bin/seeddesk.rs", "// stable side change\n")],
        "stable side",
        "merge stable side",
    );

    // A stable-boundary range has no Try, but its graph shape does not
    // change whether the exact revision can be merged after approval.
    let assessment = workspace.inspect().unwrap();
    let HotReloadEligibility::MergeWithoutPreview { stable_paths, .. } = assessment.eligibility
    else {
        panic!("stable merge history should remain mergeable: {assessment:?}");
    };
    assert!(stable_paths.contains(&"src/compositor.rs".to_owned()));
    assert!(stable_paths.contains(&"src/bin/seeddesk.rs".to_owned()));
}

#[test]
fn generation_only_merge_history_remains_previewable() {
    let (_temporary, _repository, workspace) = create_workspace(18);
    commit_file_at(
        &workspace.path,
        "docs/PRIMARY.md",
        "primary branch\n",
        "primary change",
    );
    merge_side_branch(
        &workspace.path,
        "mutator-test-merge-side",
        None,
        &workspace.branch,
        &[(
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { println!(\"side\"); }\n",
        )],
        "side change",
        "merge side",
    );

    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.eligibility, HotReloadEligibility::HotReloadable);
}

#[test]
fn long_generation_history_remains_previewable() {
    let (_temporary, _repository, workspace) = create_workspace(19);
    commit_file_at(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"long history\"); }\n",
        "first change",
    );
    for index in 1..=520 {
        let message = format!("empty follow-up {index}");
        git_in(
            &workspace.path,
            &["commit", "-q", "--allow-empty", "-m", &message],
        );
    }

    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.eligibility, HotReloadEligibility::HotReloadable);
}

#[test]
fn workspace_rejects_previewable_symlinks_and_gitlinks() {
    let (_temporary, repository, workspace) = create_workspace(14);
    let safe_path = workspace.path.join("crates/seeddesk-desktop/src/main.rs");
    fs::remove_file(&safe_path).unwrap();
    std::os::unix::fs::symlink("../compositor.rs", &safe_path).unwrap();
    git_in(
        &workspace.path,
        &["add", "crates/seeddesk-desktop/src/main.rs"],
    );
    git_in(&workspace.path, &["commit", "-q", "-m", "unsafe symlink"]);
    assert!(matches!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::ManualRequired { reasons }
            if reasons.iter().any(|reason| reason.contains("120000"))
    ));

    let gitlink_workspace = ChatWorkspace::create(&repository, 15).unwrap();
    git_in(
        &gitlink_workspace.path,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &gitlink_workspace.base_oid,
            "crates/seeddesk-desktop/src/main.rs",
        ],
    );
    git_in(
        &gitlink_workspace.path,
        &["commit", "-q", "-m", "unsafe gitlink"],
    );
    let head_oid = git_head(&gitlink_workspace.path);
    let reasons = gitlink_workspace
        .unsafe_hot_reload_tree_entries(
            &head_oid,
            &["crates/seeddesk-desktop/src/main.rs".to_owned()],
        )
        .unwrap();
    assert!(reasons.iter().any(|reason| reason.contains("160000")));
}

/// A range that changes what the broker is built from cannot be
/// previewed: the preview hands a generation to the broker that is
/// already running, and that broker keeps the code it started with.
#[test]
fn a_range_that_changes_the_broker_is_offered_no_preview() {
    let (_temporary, _repository, workspace) = create_workspace(21);
    commit_file_at(
        &workspace.path,
        "src/compositor.rs",
        "// rewritten\n",
        "change the broker",
    );

    assert!(matches!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::MergeWithoutPreview { stable_paths, .. }
            if stable_paths == vec!["src/compositor.rs".to_owned()]
    ));
}

/// Gate, VM harness, account Makefile, and ignore policy are not compiled into any running process
/// (derived rather than hardcoded) so previews stay accurate; the root Makefile is a separate
/// explicit sudo entry.
#[test]
fn a_range_that_changes_only_the_gate_is_previewable() {
    let (_temporary, _repository, workspace) = create_workspace(22);
    commit_files_with_message(
        &workspace.path,
        &[
            ("scripts/check.sh", "# gate\n"),
            ("tests/vm/vm_test.py", "# harness\n"),
            ("scripts/account.mk", "check:\n"),
            (".gitignore", "target\n"),
        ],
        "change the gate",
    );

    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::HotReloadable
    );
}

/// Dirty is answered before anything is read out of Git, because there is
/// no committed revision to classify yet.
#[test]
fn an_uncommitted_change_is_classified_without_reading_a_revision() {
    assert_eq!(
        classify_hot_reload(
            Path::new("/nonexistent"),
            "",
            "",
            &["src/compositor.rs".to_owned()],
            true,
        ),
        HotReloadEligibility::CommitRequired
    );
    assert_eq!(
        classify_hot_reload(Path::new("/nonexistent"), "", "", &[], false),
        HotReloadEligibility::NoChanges
    );
    assert!(matches!(
        classify_hot_reload(
            Path::new("/nonexistent"),
            "",
            "",
            &["tests/vm/cache/README.md".to_owned()],
            false,
        ),
        HotReloadEligibility::ManualRequired { .. }
    ));
}

/// Every ignored file (such as `.claude/scheduled_tasks.lock`, which once withheld offers until
/// explicitly allowlisted) leaves the chat clean, whereas untracked files still mark it dirty.
#[test]
fn workspace_ignores_every_ignored_file_but_not_untracked_ones() {
    let (_temporary, _repository, workspace) = create_workspace(11);
    write_file(workspace.path.join("ignored-input"), "not in the commit\n");
    write_file(
        workspace.path.join(".claude/settings.local.json"),
        "{ \"permissions\": {} }\n",
    );
    let assessment = workspace.inspect().unwrap();
    assert!(!assessment.dirty);
    assert_eq!(assessment.eligibility, HotReloadEligibility::NoChanges);

    write_file(workspace.path.join("untracked.txt"), "not committed\n");
    let assessment = workspace.inspect().unwrap();
    assert!(assessment.dirty);
    assert_eq!(assessment.eligibility, HotReloadEligibility::CommitRequired);
    assert_eq!(assessment.changed_paths, vec!["untracked.txt".to_owned()]);
}

#[test]
fn workspace_classifier_exposes_both_sides_of_stable_path_renames() {
    let (_temporary, _repository, workspace) = create_workspace(12);
    fs::create_dir_all(workspace.path.join("docs")).unwrap();
    git_in(
        &workspace.path,
        &["mv", "src/compositor.rs", "docs/moved-broker.rs"],
    );
    git_in(&workspace.path, &["commit", "-q", "-m", "move broker"]);

    let assessment = workspace.inspect().unwrap();
    assert!(matches!(
        assessment.eligibility,
        HotReloadEligibility::MergeWithoutPreview { ref stable_paths, .. }
            if stable_paths == &vec!["src/compositor.rs".to_owned()]
    ));
    assert!(assessment
        .changed_paths
        .iter()
        .any(|path| path == "src/compositor.rs"));
    assert!(assessment
        .changed_paths
        .iter()
        .any(|path| path == "docs/moved-broker.rs"));
}

#[test]
fn workspace_rejects_tracked_files_hidden_by_the_shared_vm_cache_mount() {
    let (_temporary, _repository, workspace) = create_workspace(13);
    write_file(
        workspace.path.join("tests/vm/cache/forced-input"),
        "must not be hidden during validation\n",
    );
    git_in(
        &workspace.path,
        &["add", "-f", "tests/vm/cache/forced-input"],
    );
    git_in(
        &workspace.path,
        &["commit", "-q", "-m", "force tracked cache input"],
    );

    let assessment = workspace.inspect().unwrap();
    assert!(matches!(
        assessment.eligibility,
        HotReloadEligibility::ManualRequired { .. }
    ));
    assert_eq!(
        assessment.changed_paths,
        vec!["tests/vm/cache/forced-input".to_owned()]
    );
}

/// Merges from canonical or merge-manager integration carry already-gated proposals not yet on the
/// base branch; attributing them to this chat would misclassify a package edit as a stable-broker
/// change and contradict its Changes card.
#[test]
fn work_this_chat_merged_in_is_not_its_own_change() {
    let (_temporary, _repository, workspace) = create_workspace(33);
    commit_file_at(
        &workspace.path,
        "crates/seeddesk-mutator/src/main.rs",
        "fn main() { println!(\"chat work\"); }\n",
        "Mutator work",
    );

    // Somebody else's work, on a line that parted where this chat began and
    // that changes the stable broker.
    let integration_tip = merge_side_branch(
        &workspace.path,
        "mutator-test-integration",
        Some(&workspace.base_oid),
        &workspace.branch,
        &[
            ("src/compositor.rs", "// another chat's broker change\n"),
            (
                "crates/seeddesk-desktop/src/main.rs",
                "fn main() { println!(\"another chat\"); }\n",
            ),
        ],
        "another chat's work",
        "merge integration",
    );
    git_in(
        &workspace.path,
        &[
            "update-ref",
            seeddesk_workflow::chat_range::INTEGRATION_REFERENCE,
            &integration_tip,
        ],
    );

    let before = crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get();
    let assessment = workspace.inspect().unwrap();
    let walked = crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get() - before;
    assert_eq!(
        assessment.changed_paths,
        vec!["crates/seeddesk-mutator/src/main.rs".to_owned()],
        "{assessment:?}"
    );
    assert_eq!(assessment.eligibility, HotReloadEligibility::HotReloadable);
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Bundle
    );

    // The walk over the range's merges depends only on its objects and the
    // accounted references: while those stand still it is not made again,
    // and a moved integration makes it again.
    let processes = || {
        let before = crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get();
        let inspected = workspace.inspect().unwrap();
        (
            inspected,
            crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get() - before,
        )
    };
    let (again, remembered) = processes();
    assert_eq!(again, assessment);
    assert!(
        walked > remembered,
        "a walk costs {walked} processes, a remembered answer {remembered}"
    );
    assert_eq!(processes().1, remembered);
    git_in(
        &workspace.path,
        &[
            "update-ref",
            seeddesk_workflow::chat_range::INTEGRATION_REFERENCE,
            &workspace.branch,
        ],
    );
    let (_, walked) = processes();
    let (_, remembered) = processes();
    assert!(
        walked > remembered,
        "a walk costs {walked} processes, a remembered answer {remembered}"
    );
    assert_eq!(processes().1, remembered);
}

/// A chat that does some of its own work on another line and merges it back
/// still owns all of it: only a side which parted at or below the base can be
/// work that arrived from outside this chat.
#[test]
fn a_side_line_of_this_chats_own_work_stays_in_its_range() {
    let (_temporary, _repository, workspace) = create_workspace(34);
    commit_file_at(
        &workspace.path,
        "crates/seeddesk-mutator/src/main.rs",
        "fn main() { println!(\"chat work\"); }\n",
        "Mutator work",
    );
    merge_side_branch(
        &workspace.path,
        "mutator-test-own-side",
        None,
        &workspace.branch,
        &[(
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { println!(\"this chat too\"); }\n",
        )],
        "more of this chat",
        "merge this chat's own side",
    );

    let assessment = workspace.inspect().unwrap();
    assert_eq!(
        assessment.changed_paths,
        vec![
            "crates/seeddesk-desktop/src/main.rs".to_owned(),
            "crates/seeddesk-mutator/src/main.rs".to_owned(),
        ],
        "{assessment:?}"
    );
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Bundle
    );
}

#[test]
fn a_remerged_dropped_side_keeps_its_code_and_root_files_in_workspace_inspection() {
    let (_temporary, repository) = test_repository();
    write_file(
        repository.join("root/boundary-v1.json"),
        "{\"version\":1}\n",
    );
    write_file(
        repository.join("root/Cargo.toml"),
        "[package]\nname = \"seeddesk-root\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    git_in(&repository, &["add", "--all"]);
    git_in(
        &repository,
        &["commit", "-q", "-m", "physical root boundary"],
    );
    let workspace = ChatWorkspace::create(&repository, 1034).unwrap();
    let base = workspace.base_oid.clone();

    let a1 = commit_file_at(&workspace.path, "docs/note.md", "a1\n", "A1");
    let a1_tree = git_in(&repository, &["rev-parse", &format!("{a1}^{{tree}}")]);

    git_in(&repository, &["checkout", "-q", "-b", "side-x", &base]);
    commit_file_at(
        &repository,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"side x\"); }\n",
        "X code",
    );
    let side_x = commit_file_at(
        &repository,
        "root/setup.sh",
        "#!/bin/sh\necho x\n",
        "X root",
    );
    git_in(&repository, &["checkout", "-q", "main"]);

    let m1 = git_in(
        &repository,
        &[
            "commit-tree",
            &a1_tree,
            "-p",
            &a1,
            "-p",
            &side_x,
            "-m",
            "M1",
        ],
    );
    let i1 = git_in(
        &repository,
        &["commit-tree", &a1_tree, "-p", &m1, "-m", "I1"],
    );
    git_in(
        &repository,
        &[
            "update-ref",
            &seeddesk_workflow::chat_range::accounted_reference(&i1).unwrap(),
            &i1,
        ],
    );
    git_in(
        &repository,
        &[
            "update-ref",
            seeddesk_workflow::chat_range::INTEGRATION_REFERENCE,
            &i1,
        ],
    );

    git_in(&workspace.path, &["reset", "-q", "--hard", &side_x]);
    let m2_contents = commit_file_at(&workspace.path, "docs/note.md", "m2\n", "M2 contents");
    let m2_tree = git_in(
        &repository,
        &["rev-parse", &format!("{m2_contents}^{{tree}}")],
    );
    let m2 = git_in(
        &repository,
        &[
            "commit-tree",
            &m2_tree,
            "-p",
            &m1,
            "-p",
            &side_x,
            "-m",
            "M2",
        ],
    );
    git_in(&workspace.path, &["reset", "-q", "--hard", &m2]);

    let assessment = workspace.inspect().unwrap();
    assert!(
        assessment
            .changed_paths
            .contains(&"crates/seeddesk-desktop/src/main.rs".to_owned()),
        "{assessment:?}"
    );
    assert_ne!(
        assessment.eligibility,
        HotReloadEligibility::DocumentationOnly,
        "{assessment:?}"
    );
    assert!(
        matches!(
            &assessment.root_code_changes,
            seeddesk_workflow::preview_closure::RootCodeChanges::Known { paths }
                if paths.iter().any(|path| path == "root/setup.sh")
        ),
        "{:?}",
        assessment.root_code_changes
    );
}

#[test]
fn hand_merged_branch_matches_manager_range_and_clears_after_merging_main() {
    let (_temporary, repository) = test_repository();
    let c1 = git_head(&repository);
    let _c2 = commit_file_at(&repository, "docs/c2.md", "c2\n", "C2");
    let workspace = ChatWorkspace::create(&repository, 1035).unwrap();

    git_in(&repository, &["checkout", "-q", "-b", "branch-s", &c1]);
    let branch_s = commit_file_at(
        &repository,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"branch S\"); }\n",
        "S work",
    );
    git_in(&repository, &["checkout", "-q", "main"]);
    git_in(
        &repository,
        &["merge", "-q", "--no-ff", "-m", "land S", &branch_s],
    );

    git_in(
        &workspace.path,
        &["merge", "-q", "--no-ff", "-m", "hand-merge S", &branch_s],
    );

    let assessment = workspace.inspect().unwrap();
    let checkout_git = CheckoutGit {
        checkout: &repository,
    };
    let merged = seeddesk_workflow::chat_range::merged_in_commits(
        &checkout_git,
        &assessment.proposal_base_oid,
        &assessment.head_oid,
        None,
    )
    .unwrap();
    let raw_diff = crate::checkout_git_stdout(
        &repository,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &assessment.proposal_base_oid,
            &assessment.head_oid,
            "--",
        ],
        "list raw range paths",
    )
    .unwrap();
    let manager_paths = seeddesk_workflow::chat_range::paths_less_merged_in(
        &checkout_git,
        &assessment.proposal_base_oid,
        seeddesk_workflow::chat_range::OwnTree::Commit(&assessment.head_oid),
        crate::nul_paths(&raw_diff).map(ToOwned::to_owned).collect(),
        &merged,
    )
    .unwrap();
    assert_eq!(assessment.changed_paths, manager_paths);
    assert!(
        assessment
            .changed_paths
            .contains(&"crates/seeddesk-desktop/src/main.rs".to_owned()),
        "{:?}",
        assessment.changed_paths
    );

    git_in(
        &workspace.path,
        &["merge", "-q", "--no-ff", "-m", "catch up main", "main"],
    );
    let after_catch_up = workspace.inspect().unwrap();
    assert!(
        !after_catch_up
            .changed_paths
            .contains(&"crates/seeddesk-desktop/src/main.rs".to_owned()),
        "{:?}",
        after_catch_up.changed_paths
    );
}

#[test]
fn child_chat_merging_hand_made_canonical_commit_keeps_only_its_own_file() {
    let (_temporary, repository) = test_repository();
    let parent = ChatWorkspace::create(&repository, 1036).unwrap();
    let parent_tip = commit_file_at(&parent.path, "docs/parent.md", "parent\n", "parent work");
    let child = ChatWorkspace::create_forked(
        &repository,
        1037,
        Some(&parent_tip),
        &parent.branch,
        &parent_tip,
        &[],
    )
    .unwrap();
    commit_file_at(&child.path, "docs/child.md", "child\n", "child work");

    let _hand_made = commit_file_at(
        &repository,
        "docs/hand-made.md",
        "hand-made on main\n",
        "hand-made canonical commit",
    );
    git_in(
        &child.path,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge main",
            "main-worktree/HEAD",
        ],
    );
    assert_eq!(
        child.inspect().unwrap().changed_paths,
        vec!["docs/child.md".to_owned()]
    );

    // Main later changes that commit's file; the hand-made commit stays
    // accounted through canonical's branch log.
    commit_file_at(
        &repository,
        "docs/hand-made.md",
        "edited later on main\n",
        "main edits hand-made file",
    );
    assert_eq!(
        child.inspect().unwrap().changed_paths,
        vec!["docs/child.md".to_owned()]
    );
}

/// A chat created before the canonical history was rewritten records a base
/// commit the repository no longer holds. Its branch, carried onto the new
/// history, still meets its base branch, and that is what it is measured
/// against: inspection — which is also the gate's check of its source —
/// classifies exactly the chat's own change instead of failing inside Git.
#[test]
fn a_chat_whose_recorded_base_was_rewritten_away_is_measured_from_its_base_branch() {
    let (_temporary, repository, workspace) = create_workspace(35);
    commit_file_at(
        &workspace.path,
        "crates/seeddesk-mutator/src/main.rs",
        "fn main() { println!(\"chat work\"); }\n",
        "Mutator work",
    );

    let (recorded, rewritten) = rewrite_canonical_history(&repository, &[&workspace.path]);
    assert_eq!(workspace.base_oid, recorded);

    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.proposal_base_oid, rewritten);
    assert_eq!(
        assessment.changed_paths,
        vec!["crates/seeddesk-mutator/src/main.rs".to_owned()],
        "{assessment:?}"
    );
    assert_eq!(assessment.eligibility, HotReloadEligibility::HotReloadable);
    assert_eq!(assessment.base_advance, BaseAdvance::Commits(0));
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        PreviewScope::Bundle
    );
}

/// With the base branch gone as well, nothing is left to measure the chat
/// against, and inspection says so in words rather than as a Git exit status.
#[test]
fn a_chat_without_its_recorded_base_or_its_base_branch_says_what_is_missing() {
    let (_temporary, repository, mut workspace) = create_workspace(36);
    rewrite_canonical_history(&repository, &[&workspace.path]);
    workspace.base_branch = "a-branch-that-was-deleted".to_owned();

    let error = format!("{:#}", workspace.inspect().unwrap_err());
    assert!(
        error.contains("starting commit is no longer in the repository")
            && error.contains("a-branch-that-was-deleted"),
        "{error}"
    );
    assert!(!error.contains("exit status"), "{error}");
}

/// In a crisscross merge where plain `git merge-base` picks a newer shared side commit that lacks
/// the recorded base, measure from the merge base that still contains it; refuse only if the base
/// branch truly lost or never shared it.
#[test]
fn a_crisscross_history_is_measured_from_the_meeting_point_above_its_recorded_base() {
    let (_temporary, repository) = test_repository();
    commit_file_at(&repository, "floor", "floor\n", "the recorded base");
    let workspace = ChatWorkspace::create(&repository, 37).unwrap();
    let floor = workspace.base_oid.clone();

    // The side line forks below the recorded base and is the newest commit,
    // so Git's own order puts it first among the meeting points.
    git_in(&repository, &["checkout", "-q", "-b", "beside", "HEAD~1"]);
    write_file(repository.join("beside"), "beside\n");
    git_in(&repository, &["add", "beside"]);
    let committed = Command::new("git")
        .arg("-C")
        .arg(&repository)
        .args(["commit", "-q", "-m", "beside the recorded base"])
        .env("GIT_AUTHOR_DATE", "2099-01-01T00:00:00+0000")
        .env("GIT_COMMITTER_DATE", "2099-01-01T00:00:00+0000")
        .output()
        .unwrap();
    assert!(committed.status.success(), "{committed:?}");
    let beside = git_head(&repository);
    git_in(&repository, &["checkout", "-q", "main"]);

    commit_file_at(
        &workspace.path,
        "crates/seeddesk-mutator/src/main.rs",
        "fn main() { println!(\"chat work\"); }\n",
        "Mutator work",
    );
    git_in(&workspace.path, &["merge", "-q", "--no-edit", "beside"]);
    git_in(
        &repository,
        &["merge", "-q", "--no-edit", "--no-ff", "beside"],
    );
    let head = git_head(&workspace.path);

    // The shape that used to be refused: plain merge-base names the side
    // line, the first of all meeting points, and it lacks the recorded base.
    let all = git_in(
        &repository,
        &["merge-base", "--all", &head, "refs/heads/main"],
    );
    assert_eq!(
        all.lines().collect::<Vec<_>>(),
        vec![beside.as_str(), floor.as_str()]
    );
    assert_eq!(
        git_in(&repository, &["merge-base", &head, "refs/heads/main"]),
        beside
    );
    assert!(!git_succeeds(
        &repository,
        &["merge-base", "--is-ancestor", &floor, &beside],
    ));

    assert_eq!(
        proposal_base_oid(&repository, "main", &floor, &head).unwrap(),
        floor
    );
    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.proposal_base_oid, floor);
    assert!(
        assessment
            .changed_paths
            .contains(&"crates/seeddesk-mutator/src/main.rs".to_owned()),
        "{assessment:?}"
    );

    let lost = format!(
        "{:#}",
        proposal_base_oid(&repository, "beside", &floor, &head).unwrap_err()
    );
    assert!(
        lost.contains("beside history no longer descends from this chat's recorded base"),
        "{lost}"
    );
    let unrelated = git_in(
        &repository,
        &[
            "commit-tree",
            &format!("{floor}^{{tree}}"),
            "-m",
            "unrelated",
        ],
    );
    git_in(&repository, &["branch", "unrelated", &unrelated]);
    let unrelated = format!(
        "{:#}",
        proposal_base_oid(&repository, "unrelated", &floor, &head).unwrap_err()
    );
    assert!(
        unrelated.contains("unrelated history no longer descends from this chat's recorded base"),
        "{unrelated}"
    );
    assert!(!unrelated.contains("exit status"), "{unrelated}");
    assert_eq!(
        proposal_base_oid(&repository, "a-branch-that-was-deleted", &floor, &head).unwrap(),
        floor
    );
}

/// The standing-closure walk reads hundreds of files and is re-queried on periodic refreshes and
/// Try activations, so results are memoized strictly by the exact ordered pair of full commit IDs.
#[test]
fn standing_closure_answers_are_remembered_under_both_commit_ids() {
    let answers = StandingClosureAnswers::new();
    let (base, head, other) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    let comparisons = std::cell::Cell::new(0);
    let compare = |paths: &[&str]| -> anyhow::Result<Vec<String>> {
        comparisons.set(comparisons.get() + 1);
        Ok(paths.iter().map(|path| (*path).to_owned()).collect())
    };

    let first = answers
        .answer(&base, &head, || compare(&["src/compositor.rs"]))
        .unwrap();
    assert_eq!(first, ["src/compositor.rs"]);
    assert_eq!(
        answers
            .answer(&base, &head, || panic!(
                "an exact pair is answered from memory"
            ))
            .unwrap(),
        first
    );
    assert_eq!(comparisons.get(), 1);

    assert!(answers
        .answer(&base, &other, || compare(&[]))
        .unwrap()
        .is_empty());
    assert!(answers
        .answer(&other, &head, || compare(&[]))
        .unwrap()
        .is_empty());
    assert!(answers
        .answer(&head, &base, || compare(&[]))
        .unwrap()
        .is_empty());
    assert_eq!(comparisons.get(), 4);
    assert_eq!(
        answers
            .answer(&base, &head, || panic!(
                "other pairs do not displace this one"
            ))
            .unwrap(),
        first
    );

    assert!(answers
        .answer(&other, &other, || anyhow::bail!("objects missing"))
        .is_err());
    assert!(answers.answer(&other, &other, || compare(&[])).is_ok());
    assert_eq!(comparisons.get(), 5);

    // A name that can come to mean another commit is never a key.
    let abbreviated = &head[..12];
    answers.answer("HEAD", &head, || compare(&[])).unwrap();
    answers.answer("HEAD", &head, || compare(&[])).unwrap();
    answers.answer(&base, abbreviated, || compare(&[])).unwrap();
    answers.answer(&base, abbreviated, || compare(&[])).unwrap();
    assert_eq!(comparisons.get(), 9);
}

/// What a press re-reads just before activation: HEAD's commit and whether
/// anything uncommitted lies beside it, from one `git status`, and a header
/// is believed only where Git writes headers.
#[test]
fn a_workspace_position_is_head_and_cleanliness_from_one_status() {
    let oid = "1".repeat(40);
    let other = "2".repeat(40);
    let clean = format!("# branch.oid {oid}\0# branch.head main\0");
    assert_eq!(
        WorkspacePosition::from_porcelain_v2(&clean),
        WorkspacePosition {
            head_oid: Some(oid.clone()),
            dirty: false
        }
    );
    let untracked = format!("{clean}? notes.txt\0");
    assert_eq!(
        WorkspacePosition::from_porcelain_v2(&untracked),
        WorkspacePosition {
            head_oid: Some(oid.clone()),
            dirty: true
        }
    );
    assert_eq!(
        WorkspacePosition::from_porcelain_v2("# branch.oid (initial)\0# branch.head main\0"),
        WorkspacePosition {
            head_oid: None,
            dirty: false
        }
    );
    let spoofed = format!("{clean}? x\0# branch.oid {other}\0");
    assert_eq!(
        WorkspacePosition::from_porcelain_v2(&spoofed),
        WorkspacePosition {
            head_oid: Some(oid),
            dirty: true
        }
    );

    let (_temporary, _repository, workspace) = create_workspace(62);
    let assessment = workspace.inspect().unwrap();
    assert_eq!(
        workspace.position().unwrap(),
        WorkspacePosition {
            head_oid: Some(assessment.head_oid.clone()),
            dirty: false
        }
    );
    write_file(workspace.path.join("stray.txt"), "uncommitted\n");
    assert_eq!(
        workspace.position().unwrap(),
        WorkspacePosition {
            head_oid: Some(assessment.head_oid),
            dirty: true
        }
    );
}

/// The imported side has no approval or acceptance of its own. This chat must
/// offer and land it, even when its merge contributed no conflict resolution.
#[test]
fn unlanded_imports_keep_their_preview_and_stable_classification() {
    use crate::{candidate_action_for_state, BuildReadiness, CandidateAction, CandidateRequest};
    for (id, path, stable, app) in [
        (101, "tools/import.py", false, false),
        (102, "apps/first-app/src/main.rs", false, true),
        (103, "src/compositor.rs", true, false),
    ] {
        let (_temporary, _repository, workspace) = create_workspace(id);
        merge_side_branch(
            &workspace.path,
            "external",
            Some(&workspace.base_oid),
            &workspace.branch,
            &[(path, "// imported work\n")],
            "CLI change",
            "import CLI change",
        );
        git_in(&workspace.path, &["branch", "-D", "external"]);
        for cleanup in [false, true] {
            if cleanup {
                commit_file_at(
                    &workspace.path,
                    "docs/cleanup.md",
                    "cleanup\n",
                    "Markdown cleanup",
                );
            }
            let assessment = workspace.inspect().unwrap();
            let mut expected = vec![path.to_owned()];
            if cleanup {
                expected.push("docs/cleanup.md".to_owned());
            }
            expected.sort();
            assert_eq!(assessment.changed_paths, expected);
            assert!(!assessment.dirty);
            if stable {
                assert!(matches!(
                    assessment.eligibility,
                    HotReloadEligibility::MergeWithoutPreview { .. }
                ));
            } else {
                assert_eq!(assessment.eligibility, HotReloadEligibility::HotReloadable);
            }
            assert_eq!(
                chat_preview_scope(&workspace).unwrap(),
                if app {
                    PreviewScope::registry(["first-app".to_owned()]).unwrap()
                } else {
                    PreviewScope::Bundle
                }
            );
            let action = |ready, build| {
                candidate_action_for_state(
                    ready,
                    &assessment,
                    build,
                    None,
                    None,
                    None,
                    CandidateRequest::Ordinary,
                )
            };
            assert_eq!(action(false, BuildReadiness::Ready), None);
            assert_eq!(action(true, BuildReadiness::Required), None);
            assert_eq!(
                action(true, BuildReadiness::Ready),
                Some(if stable {
                    CandidateAction::MergeUnreviewed
                } else {
                    CandidateAction::Try
                })
            );
        }
    }
}

#[test]
fn source_the_running_classifier_cannot_read_keeps_an_unreviewed_merge_offer() {
    let (_temporary, _repository, workspace) = create_workspace(879);
    commit_file_at(
        &workspace.path,
        "src/compositor.rs",
        "#[path = \"/outside/pencil.rs\"]\nmod pencil;\n",
        "source beyond the running classifier",
    );
    let assessment = workspace.inspect().unwrap();
    assert!(matches!(&assessment.eligibility,
        HotReloadEligibility::MergeWithoutPreview { source_refusal: Some(reason), .. }
        if reason.contains("absolute module path")));
    let action = |a: &WorkspaceAssessment, build, request| {
        crate::candidate_action_for_state(true, a, build, None, None, None, request)
    };
    for request in [
        crate::CandidateRequest::Ordinary,
        crate::CandidateRequest::UnreviewedMerge,
        crate::CandidateRequest::AutomaticMerge,
    ] {
        assert_eq!(
            action(&assessment, crate::BuildReadiness::Ready, request),
            Some(crate::CandidateAction::MergeUnreviewed)
        );
        assert_eq!(
            action(&assessment, crate::BuildReadiness::Required, request),
            None
        );
    }
    let failed = classify_hot_reload(
        &workspace.path,
        &workspace.base_oid,
        &"f".repeat(40),
        &["src/compositor.rs".to_owned()],
        false,
    );
    assert!(matches!(failed, HotReloadEligibility::InspectionFailed(_)));
    let failed = WorkspaceAssessment {
        eligibility: failed,
        ..assessment
    };
    assert_eq!(
        action(
            &failed,
            crate::BuildReadiness::Ready,
            crate::CandidateRequest::AutomaticMerge
        ),
        None
    );
}

/// `make gate-info`, an accepted gate, and `inspect_gate` all derive offers from this host
/// assessment: app-only ranges offer Try for that app's registry entry, while broker-crate changes
/// offer Merge untested naming the changed crate file.
#[test]
fn the_offer_names_try_for_an_app_and_the_broker_crate_file_that_withholds_it() {
    let (_temporary, repository) = test_repository();
    // A crate the broker is built from, as the walk follows one: named by the
    // root manifest and called from the broker's own source.
    commit_files_with_message(
        &repository,
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"seeddesk\"\n[dependencies]\nfixture-shelf = { path = \"crates/fixture-shelf\" }\n",
            ),
            (
                "crates/fixture-shelf/Cargo.toml",
                "[package]\nname = \"fixture-shelf\"\n",
            ),
            ("crates/fixture-shelf/src/lib.rs", "pub fn shelve() {}\n"),
            (
                "src/bin/seeddesk.rs",
                "fn main() { seeddesk::compositor::run(); fixture_shelf::shelve() }\n",
            ),
        ],
        "a crate the broker is built from",
    );
    let workspace = ChatWorkspace::create(&repository, 2041).unwrap();

    commit_file_at(
        &workspace.path,
        "apps/first-app/src/main.rs",
        "fn main() { println!(\"changed app\"); }\n",
        "change an app",
    );
    let report = crate::OfferReport::inspect(&workspace, None);
    assert_eq!(
        report.offer,
        crate::RangeOffer::Try {
            preview: PreviewScope::registry(["first-app".to_owned()]).unwrap()
        }
    );
    assert_eq!(report.accepted, Some(false));
    let human = report.human();
    assert!(
        human.contains("Try this version, previewing the application first-app"),
        "{human}"
    );
    assert!(human.contains("Accepted: no."), "{human}");
    assert_eq!(report.json()["offer"], "try");

    commit_file_at(
        &workspace.path,
        "crates/fixture-shelf/src/lib.rs",
        "pub fn shelve() { let _ = 1; }\n",
        "change the broker's crate",
    );
    let report = crate::OfferReport::inspect(&workspace, None);
    assert_eq!(
        report.offer,
        crate::RangeOffer::MergeUnreviewed {
            stable_paths: vec!["crates/fixture-shelf/src/lib.rs".to_owned()],
            source_refusal: None,
        }
    );
    let human = report.human();
    assert!(
        human.contains("Merge untested, never Try this version"),
        "{human}"
    );
    assert!(
        human.contains("\n  crates/fixture-shelf/src/lib.rs\n"),
        "{human}"
    );
    let json = report.json();
    assert_eq!(json["offer"], "merge_unreviewed");
    assert_eq!(
        json["stable_paths"],
        serde_json::json!(["crates/fixture-shelf/src/lib.rs"])
    );
}

#[test]
fn the_desktop_protocol_is_read_from_the_core_and_from_a_branch_that_predates_it() {
    let (_temporary, repository) = test_repository();
    git_in(&repository, &["rm", "-q", DESKTOP_PROTOCOL_SOURCES[0]]);
    git_in(&repository, &["commit", "-q", "-m", "legacy protocol"]);
    let legacy = DesktopProtocolCompatibility {
        contract_key: None,
        api_version: DESKTOP_API_VERSION,
        state_schema: DESKTOP_STATE_SCHEMA,
    };
    // The fixture keeps the contract where a branch from before the root
    // split has it.
    let before_split = git_head(&repository);
    assert_eq!(
        desktop_protocol_compatibility_at(&repository, &before_split).unwrap(),
        legacy
    );

    write_file(
        repository.join(DESKTOP_PROTOCOL_SOURCES[0]),
        format!(
            "pub const DESKTOP_API_VERSION: u32 = {};\n\
             pub const DESKTOP_STATE_SCHEMA: u32 = {};\n",
            DESKTOP_API_VERSION + 7,
            DESKTOP_STATE_SCHEMA + 9
        ),
    );
    git_in(&repository, &["add", DESKTOP_PROTOCOL_SOURCES[0]]);
    git_in(&repository, &["rm", "-q", DESKTOP_PROTOCOL_SOURCES[1]]);
    git_in(&repository, &["commit", "-q", "-m", "split the core"]);
    let after_split = git_head(&repository);
    assert_eq!(
        desktop_protocol_compatibility_at(&repository, &after_split).unwrap(),
        DesktopProtocolCompatibility {
            contract_key: None,
            api_version: DESKTOP_API_VERSION + 7,
            state_schema: DESKTOP_STATE_SCHEMA + 9,
        }
    );
    // Reading one revision never looks at another's layout.
    assert_eq!(
        desktop_protocol_compatibility_at(&repository, &before_split).unwrap(),
        legacy
    );

    git_in(&repository, &["rm", "-q", DESKTOP_PROTOCOL_SOURCES[0]]);
    git_in(&repository, &["commit", "-q", "-m", "no contract"]);
    let error = desktop_protocol_compatibility_at(&repository, &git_head(&repository))
        .unwrap_err()
        .to_string();
    assert!(error.contains("holds no desktop protocol"), "{error}");
}

#[test]
fn exact_contract_inspection_distinguishes_colliding_epochs_and_immutable_revisions() {
    let (_temporary, repository) = test_repository();
    let before = git_head(&repository);
    let current = desktop_protocol_compatibility_at(&repository, &before).unwrap();
    assert_eq!(current, DesktopProtocolCompatibility::current());
    let path = "crates/seeddesk-core/src/model.rs";
    let original = fs::read_to_string(repository.join(path)).unwrap();
    assert!(original.contains("pub x: f64"));
    let head = commit_file_at(
        &repository,
        path,
        original.replace("pub x: f64", "pub x: u32"),
        "colliding numeric epochs",
    );
    let changed = desktop_protocol_compatibility_at(&repository, &head).unwrap();
    assert_eq!(
        (changed.api_version, changed.state_schema),
        (current.api_version, current.state_schema)
    );
    assert_ne!(changed.contract_key, current.contract_key);
    assert_eq!(
        desktop_protocol_compatibility_at(&repository, &before).unwrap(),
        current
    );
    let protocol_path = "crates/seeddesk-core/src/desktop_protocol.rs";
    let protocol = fs::read_to_string(repository.join(protocol_path)).unwrap();
    let declaration = "pub const DESKTOP_CONTRACT_ALGORITHM: u32 = 6;";
    assert!(protocol.contains(declaration));
    for unsupported in [5, 7] {
        let head = commit_file_at(
            &repository,
            protocol_path,
            protocol.replace(
                declaration,
                &format!("pub const DESKTOP_CONTRACT_ALGORITHM: u32 = {unsupported};"),
            ),
            "unsupported contract projection",
        );
        let refused = desktop_protocol_compatibility_at(&repository, &head).unwrap();
        assert_eq!(
            (refused.api_version, refused.state_schema),
            (current.api_version, current.state_schema)
        );
        assert!(refused.contract_key.is_none());
    }
}

#[test]
fn the_committed_repository_derives_with_its_real_build_producer() {
    let repository = source_checkout();
    let revision = git_head(&repository);
    let common = PathBuf::from(git_in(
        &repository,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ));
    let identity = committed_contract_identity(&common, &revision).unwrap();
    for path in [
        "crates/seeddesk-core/build.rs",
        "crates/seeddesk-desktop-contract/build.rs",
        "crates/seeddesk-contract-source/src/lib.rs",
        "crates/seeddesk-ui-contract/src/composition.rs",
        "src/locations.conf",
        "config/host-requirements.json",
        "config/pam/seeddesk-unlock",
        "Cargo.lock",
    ] {
        assert!(
            identity.inputs.iter().any(|input| input == path),
            "missing {path}"
        );
    }
    // The contract rests on the toolkit's plain data, never on the toolkit:
    // no shaping, painting, theme or bundled font is a contract input.
    for package in [
        "crates/seeddesk-ui/",
        "crates/seeddesk-text/",
        "crates/seeddesk-appearance/",
        "crates/seeddesk-interaction/",
        "crates/seeddesk-accessibility/",
    ] {
        assert!(
            !identity
                .inputs
                .iter()
                .any(|input| input.starts_with(package)),
            "{package} is a contract input"
        );
    }
}

#[test]
fn checkouts_hold_uncommitted_work_checks_directory_nested_checkouts_and_unreadable_git() {
    let (temporary, repository) = test_repository();
    let common = repository.join(".git");
    assert!(!checkouts_hold_uncommitted_work(&common, Path::new("")));
    assert!(!checkouts_hold_uncommitted_work(
        &common,
        &temporary.path().join("missing-chat-directory")
    ));

    // Legacy chat layout: the chat directory itself is the checkout.
    let legacy = ChatWorkspace::create(&repository, 41).unwrap();
    assert!(!checkouts_hold_uncommitted_work(&common, &legacy.path));

    // Ignored files alone do not count as uncommitted work, matching WorkspacePosition.
    commit_file_at(
        &legacy.path,
        ".gitignore",
        "ignored.tmp\n",
        "ignore scratch",
    );
    write_file(legacy.path.join("ignored.tmp"), "scratch\n");
    assert!(!checkouts_hold_uncommitted_work(&common, &legacy.path));

    let untracked = legacy.path.join("notes.txt");
    write_file(&untracked, "draft\n");
    assert!(checkouts_hold_uncommitted_work(&common, &legacy.path));
    fs::remove_file(&untracked).unwrap();
    assert!(!checkouts_hold_uncommitted_work(&common, &legacy.path));

    let tracked = legacy.path.join("crates/seeddesk-desktop/src/main.rs");
    let original = fs::read_to_string(&tracked).unwrap();
    write_file(&tracked, format!("{original}// edit\n"));
    assert!(checkouts_hold_uncommitted_work(&common, &legacy.path));
    git_in(
        &legacy.path,
        &["add", "crates/seeddesk-desktop/src/main.rs"],
    );
    assert!(checkouts_hold_uncommitted_work(&common, &legacy.path));
    git_in(&legacy.path, &["commit", "-q", "-m", "commit edit"]);
    assert!(!checkouts_hold_uncommitted_work(&common, &legacy.path));

    // Workspace chat layout: the directory holds the SeedDesk worktree.
    let head = git_head(&repository);
    let workspace = ChatWorkspace::create_workspace_with_identity(
        &repository,
        42,
        "0000000000000000000000000000a042",
        "main",
        &head,
        None,
    )
    .unwrap();
    let workspace_dir = workspace.directory.clone();
    write_file(workspace_dir.join("AGENTS.md"), "# workspace\n");
    assert!(
        !checkouts_hold_uncommitted_work(&common, &workspace_dir),
        "a workspace directory with no opened checkout yet is clean"
    );

    let opened = workspace.open_worktree_at(&head, "main", &head).unwrap();
    assert!(opened.worktree_open);
    assert!(!checkouts_hold_uncommitted_work(&common, &workspace_dir));
    write_file(opened.path.join("dirty.txt"), "uncommitted\n");
    assert!(checkouts_hold_uncommitted_work(&common, &workspace_dir));
    fs::remove_file(opened.path.join("dirty.txt")).unwrap();
    assert!(!checkouts_hold_uncommitted_work(&common, &workspace_dir));

    // A broken pointer where the SeedDesk worktree stands counts
    // conservatively as holding uncommitted work.
    let legacy_broken = ChatWorkspace::create(&repository, 43).unwrap();
    write_file(
        legacy_broken.path.join(".git"),
        "gitdir: /nonexistent/gitdir\n",
    );
    assert!(checkouts_hold_uncommitted_work(
        &common,
        &legacy_broken.path
    ));
}

/// Unconfigured Git repositories created inside a chat folder are archived as plain files without
/// prompting about edits, and SeedDesk never runs Git inside them (preventing arbitrary repo config
/// execution).
#[test]
fn a_repository_the_chat_made_is_kept_by_archiving_and_runs_no_git() {
    let (_temporary, repository) = test_repository();
    let common = repository.join(".git");
    let head = git_head(&repository);
    let workspace = ChatWorkspace::create_workspace_with_identity(
        &repository,
        44,
        "0000000000000000000000000000a044",
        "main",
        &head,
        None,
    )
    .unwrap();
    let opened = workspace.open_worktree_at(&head, "main", &head).unwrap();
    let made = opened.directory.join("made-by-the-agent");
    commit_files(&made, &[("README.md", "made\n")]);
    let markers = opened.directory.join("markers");
    fs::create_dir(&markers).unwrap();
    let marker = opened.directory.join("marker");
    write_file(
        &marker,
        format!("#!/bin/sh\n: > '{}/ran'\nexit 1\n", markers.display()),
    );
    fs::set_permissions(
        &marker,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .unwrap();
    git_in(
        &made,
        &["config", "core.fsmonitor", marker.to_str().unwrap()],
    );
    write_file(made.join("draft.md"), "uncommitted\n");
    assert!(!checkouts_hold_uncommitted_work(&common, &opened.directory));
    assert_eq!(fs::read_dir(&markers).unwrap().count(), 0);
}

/// The list of freshness exceptions as `scripts/dependency_security.py` lays
/// it out, holding `entries`, between lines the rule must not read.
fn freshness_script(entries: &[(&str, &str)], after: &str) -> String {
    let mut script = String::from(
        "from dataclasses import dataclass\n\n# Only the person approves an entry.\n\
         FRESHNESS_EXCEPTIONS: tuple[FreshnessException, ...] = (\n",
    );
    for (name, version) in entries {
        script.push_str(&format!(
            "    FreshnessException(\n        \"{name}\",\n        \"{version}\",\n        \"Approved by the maintainer.\",\n    ),\n"
        ));
    }
    script.push_str(&format!(")\n\n{after}\n"));
    script
}

const AUDITS_BASE: &str = "# cargo-vet audits file\n\n[[audits.alpha]]\nwho = \"Reviewer\"\ncriteria = \"safe-to-run\"\nversion = \"1.0.0\"\n";

fn young_list() -> DependencyApprovalLists {
    DependencyApprovalLists {
        young_releases: true,
        unestablished_crates: false,
    }
}

fn unestablished_list() -> DependencyApprovalLists {
    DependencyApprovalLists {
        young_releases: false,
        unestablished_crates: true,
    }
}

fn refused() -> HotReloadEligibility {
    HotReloadEligibility::PreviewUnavailable {
        reason: crate::gate::RELEASE_AWAITS_APPROVAL_BEFORE_PREVIEW.to_owned(),
    }
}

fn seeddesk_range_rule(
    base: &[(&str, &str)],
    head: &[(&str, &str)],
    changed: &[&str],
    lists: DependencyApprovalLists,
) -> HotReloadEligibility {
    let (_temporary, repository) = test_repository();
    let base_oid = commit_files(&repository, base);
    let head_oid = commit_files(&repository, head);
    let changed = changed
        .iter()
        .map(|path| (*path).to_owned())
        .collect::<Vec<_>>();
    without_preview_of_new_admissions(
        HotReloadEligibility::HotReloadable,
        Some((&repository, &base_oid, &head_oid, &changed)),
        &[],
        lists,
    )
}

#[test]
fn a_new_freshness_exception_beside_an_app_lockfile_is_offered_no_preview() {
    let base = freshness_script(&[("rustls", "0.23.45")], "AFTER = 1");
    let head = freshness_script(
        &[("rustls", "0.23.45"), ("serde_json", "1.0.157")],
        "AFTER = 1",
    );
    let script = "scripts/dependency_security.py";
    let lockfile = "apps/notepad/Cargo.lock";
    let both = [script, lockfile];
    let base_files = [(script, base.as_str()), (lockfile, "# lock 1\n")];
    let head_files = [(script, head.as_str()), (lockfile, "# lock 2\n")];
    assert_eq!(
        seeddesk_range_rule(&base_files, &head_files, &both, young_list()),
        refused()
    );
    // Without the list, the repository's own entry admits the release.
    assert_eq!(
        seeddesk_range_rule(
            &base_files,
            &head_files,
            &both,
            DependencyApprovalLists::default()
        ),
        HotReloadEligibility::HotReloadable
    );
    // Without an app lockfile, no preview builds the release.
    assert_eq!(
        seeddesk_range_rule(
            &base_files,
            &[(script, head.as_str())],
            &[script],
            young_list()
        ),
        HotReloadEligibility::HotReloadable
    );
    // The root lockfile is no app lockfile: such a range has no preview anyway.
    assert_eq!(
        seeddesk_range_rule(
            &[(script, base.as_str()), ("Cargo.lock", "# lock 1\n")],
            &[(script, head.as_str()), ("Cargo.lock", "# lock 2\n")],
            &[script, "Cargo.lock"],
            young_list()
        ),
        HotReloadEligibility::HotReloadable
    );
}

#[test]
fn pruning_a_freshness_exception_or_editing_around_the_list_keeps_the_preview() {
    let script = "scripts/dependency_security.py";
    let lockfile = "apps/notepad/Cargo.lock";
    let base = freshness_script(
        &[("rustls", "0.23.45"), ("serde_json", "1.0.157")],
        "AFTER = 1",
    );
    for head in [
        freshness_script(&[("rustls", "0.23.45")], "AFTER = 1"),
        freshness_script(
            &[("rustls", "0.23.45"), ("serde_json", "1.0.157")],
            "AFTER = 2\nFreshnessException(\"late\", \"9.9.9\", \"not in the list\")",
        ),
    ] {
        assert_eq!(
            seeddesk_range_rule(
                &[(script, base.as_str()), (lockfile, "# lock 1\n")],
                &[(script, head.as_str()), (lockfile, "# lock 2\n")],
                &[script, lockfile],
                young_list(),
            ),
            HotReloadEligibility::HotReloadable,
            "{head}"
        );
    }
}

#[test]
fn a_freshness_exception_list_the_rule_cannot_find_counts_as_new() {
    let script = "scripts/dependency_security.py";
    let lockfile = "apps/notepad/Cargo.lock";
    let base = freshness_script(&[("rustls", "0.23.45")], "AFTER = 1");
    let relaid = base.replace(
        "FRESHNESS_EXCEPTIONS: tuple[FreshnessException, ...] = (",
        "FRESHNESS_EXCEPTIONS = (",
    );
    assert_eq!(
        seeddesk_range_rule(
            &[(script, base.as_str()), (lockfile, "# lock 1\n")],
            &[(script, relaid.as_str()), (lockfile, "# lock 2\n")],
            &[script, lockfile],
            young_list(),
        ),
        refused()
    );
}

#[test]
fn a_new_crate_audit_beside_an_app_lockfile_is_offered_no_preview() {
    let audits = "supply-chain/audits.toml";
    let lockfile = "apps/notepad/Cargo.lock";
    let added = format!(
        "{AUDITS_BASE}\n[[audits.beta]]\nwho = \"Reviewer\"\ncriteria = \"safe-to-run\"\nversion = \"2.0.0\"\n"
    );
    let rule = |base: &str, head: &str, lists: DependencyApprovalLists| {
        seeddesk_range_rule(
            &[(audits, base), (lockfile, "# lock 1\n")],
            &[(audits, head), (lockfile, "# lock 2\n")],
            &[audits, lockfile],
            lists,
        )
    };
    assert_eq!(rule(AUDITS_BASE, &added, unestablished_list()), refused());
    // The young-release list alone does not ask about audits.
    assert_eq!(
        rule(AUDITS_BASE, &added, young_list()),
        HotReloadEligibility::HotReloadable
    );
    assert_eq!(
        rule(&added, AUDITS_BASE, unestablished_list()),
        HotReloadEligibility::HotReloadable
    );
    let commented = format!("{AUDITS_BASE}# Reviewed again for the next release.\n\n");
    assert_eq!(
        rule(AUDITS_BASE, &commented, unestablished_list()),
        HotReloadEligibility::HotReloadable
    );
    // A file the base lacks reads as empty, so every line of it is new.
    assert_eq!(
        seeddesk_range_rule(
            &[(lockfile, "# lock 1\n")],
            &[(audits, AUDITS_BASE), (lockfile, "# lock 2\n")],
            &[audits, lockfile],
            unestablished_list(),
        ),
        refused()
    );
}

#[test]
fn an_asset_repository_that_admits_a_release_beside_its_lockfile_is_offered_no_preview() {
    let (_temporary, clone) = test_repository();
    let base = commit_files(
        &clone,
        &[
            ("supply-chain/audits.toml", AUDITS_BASE),
            ("seeddesk-app-repository.toml", "name = \"our-apps\"\n"),
            ("hello/Cargo.lock", "# lock 1\n"),
        ],
    );
    let work = |head: &str, changed: &[&str]| super::app_worktrees::AppWorktreeWork {
        repository: "our-apps".to_owned(),
        commits: 1,
        uncommitted: false,
        head_oid: Some(head.to_owned()),
        base_oid: Some(base.clone()),
        changed_paths: changed.iter().map(|path| (*path).to_owned()).collect(),
        manual_integration_reasons: Vec::new(),
        path: clone.clone(),
        clone: clone.clone(),
        base_branch: "main".to_owned(),
    };
    let rule = |one: super::app_worktrees::AppWorktreeWork, lists: DependencyApprovalLists| {
        without_preview_of_new_admissions(HotReloadEligibility::HotReloadable, None, &[one], lists)
    };
    let audited = commit_files(
        &clone,
        &[
            (
                "supply-chain/audits.toml",
                &format!("{AUDITS_BASE}\n[[audits.beta]]\ncriteria = \"safe-to-run\"\n"),
            ),
            ("hello/Cargo.lock", "# lock 2\n"),
        ],
    );
    let audit_paths = ["hello/Cargo.lock", "supply-chain/audits.toml"];
    assert_eq!(
        rule(work(&audited, &audit_paths), unestablished_list()),
        refused()
    );
    assert_eq!(
        rule(
            work(&audited, &audit_paths),
            DependencyApprovalLists::default()
        ),
        HotReloadEligibility::HotReloadable
    );
    git_in(&clone, &["reset", "--quiet", "--hard", &base]);
    let unguarded = commit_files(
        &clone,
        &[
            (
                "seeddesk-app-repository.toml",
                "name = \"our-apps\"\ndependency_policy = false\n",
            ),
            ("hello/Cargo.lock", "# lock 2\n"),
        ],
    );
    let setting_paths = ["hello/Cargo.lock", "seeddesk-app-repository.toml"];
    assert_eq!(
        rule(work(&unguarded, &setting_paths), young_list()),
        refused()
    );
    // The same setting without a lockfile the preview builds keeps it.
    assert_eq!(
        rule(
            work(&unguarded, &["seeddesk-app-repository.toml"]),
            young_list()
        ),
        HotReloadEligibility::HotReloadable
    );
}

#[test]
fn the_rule_changes_nothing_but_a_previewable_range() {
    let stable = HotReloadEligibility::MergeWithoutPreview {
        stable_paths: vec!["src/compositor.rs".to_owned()],
        source_refusal: None,
    };
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let changed = vec![
        "scripts/dependency_security.py".to_owned(),
        "apps/notepad/Cargo.lock".to_owned(),
    ];
    for eligibility in [
        stable,
        HotReloadEligibility::DocumentationOnly,
        HotReloadEligibility::CommitRequired,
    ] {
        assert_eq!(
            without_preview_of_new_admissions(
                eligibility.clone(),
                // A head that does not exist would count as gaining a line.
                Some((&repository, &head, &"0".repeat(40), &changed)),
                &[],
                young_list(),
            ),
            eligibility
        );
    }
    // A read that fails counts as gaining a line.
    assert_eq!(
        without_preview_of_new_admissions(
            HotReloadEligibility::HotReloadable,
            Some((&repository, &head, &"0".repeat(40), &changed)),
            &[],
            young_list(),
        ),
        refused()
    );
}

/// The rule reaches the offer through the inspection itself, so the window,
/// the press paths and `make gate-info` all see it, and before the gate the
/// disabled control still says what the commit is missing.
#[test]
fn an_inspected_range_admitting_a_young_release_offers_only_merge_untested() {
    use crate::{
        blocked_try_reason_for_state, candidate_action_for_state, BuildReadiness, CandidateAction,
        CandidateRequest, UNREVIEWED_MERGE_HINT,
    };
    let (_temporary, _repository, workspace) = create_workspace(2042);
    commit_files_with_message(
        &workspace.path,
        &[
            (
                "scripts/dependency_security.py",
                &freshness_script(&[("serde_json", "1.0.157")], "AFTER = 1"),
            ),
            ("apps/first-app/Cargo.lock", "# lock\n"),
        ],
        "adopt a young release",
    );
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::HotReloadable
    );
    let _lists = crate::dependency_approvals::HeldApprovalLists::new(young_list());
    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.eligibility, refused());

    let action = |request| {
        candidate_action_for_state(
            true,
            &assessment,
            BuildReadiness::Ready,
            None,
            None,
            None,
            request,
        )
    };
    assert_eq!(action(CandidateRequest::Ordinary), None);
    assert_eq!(
        action(CandidateRequest::UnreviewedMerge),
        Some(CandidateAction::MergeUnreviewed)
    );

    let reason = crate::gate::RELEASE_AWAITS_APPROVAL_BEFORE_PREVIEW;
    let before_gate = blocked_try_reason_for_state(
        true,
        &assessment,
        BuildReadiness::Required,
        false,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        before_gate,
        format!(
            "{reason}. This exact commit has not passed the authoritative check. In this chat, run make check after committing every intended change."
        )
    );
    assert!(!before_gate.contains(UNREVIEWED_MERGE_HINT));
    let after_gate = blocked_try_reason_for_state(
        true,
        &assessment,
        BuildReadiness::Ready,
        false,
        None,
        None,
        Some(CandidateAction::MergeUnreviewed),
    )
    .unwrap();
    assert!(after_gate.starts_with(reason), "{after_gate}");
    assert_eq!(after_gate.matches(UNREVIEWED_MERGE_HINT).count(), 1);
}
