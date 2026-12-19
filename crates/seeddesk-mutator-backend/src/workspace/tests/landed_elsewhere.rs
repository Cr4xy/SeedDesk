use super::landed_elsewhere::*;
use super::lifecycle_tests::helpers::*;
use super::*;
use crate::test_git::{commit_file_at, git_head, git_in, git_succeeds};

/// The answer for the worktree as it stands, read the way a chat host reads
/// it: from a fresh inspection.
fn landed(workspace: &ChatWorkspace) -> Option<String> {
    let assessment = workspace.inspect().unwrap();
    workspace.own_work_on_canonical(&assessment).unwrap()
}

#[test]
fn a_repair_another_chat_cherry_picked_and_landed_is_this_chats_landing() {
    let (_temporary, repository, workspace) = create_workspace(41);
    let repair = commit_file_at(
        &workspace.path,
        "repair.txt",
        "repaired\n",
        "Repair the flake",
    );
    assert_eq!(landed(&workspace), None, "nothing of it has landed yet");

    // -x forces a distinct commit OID even within the same second as the original.
    git_in(&repository, &["cherry-pick", "-x", &repair]);
    let canonical = commit_file_at(&repository, "landed.txt", "later work\n", "Later work");
    assert!(
        !git_succeeds(
            &repository,
            &["merge-base", "--is-ancestor", &repair, "main"]
        ),
        "canonical holds a copy of the repair, never the chat's commit"
    );
    assert_eq!(
        landed(&workspace),
        None,
        "the chat's tree still holds the repair as its own change"
    );

    git_in(
        &workspace.path,
        &["merge", "-q", "--no-edit", "--no-ff", "main"],
    );
    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.eligibility, HotReloadEligibility::NoChanges);
    assert_eq!(
        workspace.own_work_on_canonical(&assessment).unwrap(),
        Some(canonical),
        "the canonical commit the chat met holds everything it committed"
    );
}

/// Another chat merges this chat's branch itself and lands it: the chat's
/// commits are in canonical's history, and the chat need not move at all.
#[test]
fn a_branch_another_chat_merged_and_landed_is_this_chats_landing() {
    let (_temporary, repository, workspace) = create_workspace(42);
    let work = commit_file_at(&workspace.path, "work.txt", "this chat's work\n", "Work");
    git_in(
        &repository,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "another chat's landing",
            &work,
        ],
    );
    assert_eq!(landed(&workspace), Some(work));
}

/// A chat that only took canonical in made nothing of its own, whether the
/// merge fast-forwarded it or made a merge commit: its tree is canonical's,
/// and only the branch's reflog says none of those commits are its own.
#[test]
fn taking_canonical_in_is_no_landing_of_work_of_its_own() {
    let (_temporary, repository, forwarded) = create_workspace(43);
    let merged = ChatWorkspace::create(&repository, 44).unwrap();
    let canonical = commit_file_at(
        &repository,
        "landed.txt",
        "somebody's work\n",
        "Landed work",
    );

    git_in(&forwarded.path, &["merge", "-q", "--ff-only", "main"]);
    assert_eq!(git_head(&forwarded.path), canonical);
    assert_eq!(landed(&forwarded), None);

    git_in(
        &merged.path,
        &["merge", "-q", "--no-edit", "--no-ff", "main"],
    );
    assert_ne!(git_head(&merged.path), merged.base_oid);
    assert_eq!(landed(&merged), None);
}

/// Work the chat committed and then reverted left nothing to land, even once
/// it has taken canonical in and stands on canonical's tree.
#[test]
fn work_reverted_by_the_chat_itself_is_no_landing() {
    let (_temporary, repository, workspace) = create_workspace(45);
    let tried = commit_file_at(&workspace.path, "work.txt", "tried\n", "Try something");
    git_in(&workspace.path, &["revert", "--no-edit", &tried]);
    commit_file_at(
        &repository,
        "landed.txt",
        "somebody's work\n",
        "Landed work",
    );
    git_in(
        &workspace.path,
        &["merge", "-q", "--no-edit", "--no-ff", "main"],
    );
    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.eligibility, HotReloadEligibility::NoChanges);
    assert_eq!(workspace.own_work_on_canonical(&assessment).unwrap(), None);
}

/// Work only the merge manager's integration holds empties the range too,
/// because that work is accounted for, but it has not landed.
#[test]
fn work_only_the_integration_holds_has_not_landed() {
    let (_temporary, repository, workspace) = create_workspace(46);
    let work = commit_file_at(&workspace.path, "work.txt", "this chat's work\n", "Work");
    git_in(
        &repository,
        &["checkout", "-q", "-b", "mutator-test-integration"],
    );
    // A copy of its own, as in the repair above, or the integration would
    // simply be this chat's commit and there would be nothing to merge.
    git_in(&repository, &["cherry-pick", "-x", &work]);
    git_in(
        &repository,
        &[
            "update-ref",
            seeddesk_workflow::chat_range::INTEGRATION_REFERENCE,
            "HEAD",
        ],
    );
    git_in(&repository, &["checkout", "-q", "main"]);
    git_in(
        &workspace.path,
        &[
            "merge",
            "-q",
            "--no-edit",
            "--no-ff",
            "mutator-test-integration",
        ],
    );
    let assessment = workspace.inspect().unwrap();
    assert_eq!(
        assessment.eligibility,
        HotReloadEligibility::NoChanges,
        "the integration accounts for the chat's work"
    );
    assert_eq!(workspace.own_work_on_canonical(&assessment).unwrap(), None);
}

/// A child's work reaches its parent's branch first. A child whose range
/// emptied because it took its parent's branch in has landed nowhere a Canon
/// badge may claim until canonical holds that work.
#[test]
fn a_childs_work_in_its_parents_branch_alone_has_not_landed() {
    let (_temporary, repository, parent) = create_workspace(47);
    let mut child = ChatWorkspace::create(&repository, 48).unwrap();
    child.base_branch = parent.branch.clone();
    let work = commit_file_at(&child.path, "child.txt", "the child's work\n", "Child work");
    git_in(
        &parent.path,
        &["merge", "-q", "--no-ff", "-m", "integrate the child", &work],
    );
    git_in(
        &child.path,
        &["merge", "-q", "--no-edit", "--no-ff", &parent.branch],
    );
    let assessment = child.inspect().unwrap();
    assert_eq!(assessment.eligibility, HotReloadEligibility::NoChanges);
    assert_eq!(child.own_work_on_canonical(&assessment).unwrap(), None);

    git_in(
        &repository,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "the parent's landing",
            &parent.branch,
        ],
    );
    git_in(
        &child.path,
        &["merge", "-q", "--no-edit", "--no-ff", "main"],
    );
    assert_eq!(landed(&child), Some(git_head(&repository)));
}

/// Only the reflog entries of commits made on the branch name the chat's own
/// work; every other way the branch moved names somebody else's.
#[test]
fn only_commits_made_on_the_branch_are_its_own() {
    let made = ["a", "b", "c", "d", "e"].map(|digit| digit.repeat(40));
    let other = ["1", "2", "3", "4", "5", "6"].map(|digit| digit.repeat(40));
    let reflog = [
        format!("{}\tcommit: Repair the flake", made[0]),
        format!("{}\tcommit (amend): Repair the flake", made[1]),
        format!("{}\tcherry-pick: Take another chat's repair", made[2]),
        format!("{}\trevert: Revert \"Repair the flake\"", made[3]),
        format!("{}\tcommit (initial): Start", made[4]),
        format!("{}\tcommit (merge): Merge branch 'main'", other[0]),
        format!("{}\tmerge main: Fast-forward", other[1]),
        format!(
            "{}\tmerge {}: Merge made by the 'ort' strategy.",
            other[2], other[0]
        ),
        format!("{}\treset: moving to HEAD~1", other[3]),
        format!(
            "{}\trebase (finish): refs/heads/x onto {}",
            other[4], other[0]
        ),
        format!("{}\tbranch: Created from {}", other[5], other[0]),
        "short\tcommit: a commit named by no full object id".to_owned(),
        format!("{}\tcommitted: not Git's word for a commit", other[0]),
    ]
    .join("\n");
    assert_eq!(commits_made_on_branch(&reflog), made.to_vec());
}

/// A branch that made more than 512 single-parent commits of its own is still
/// credited when another chat lands its work on canonical.
#[test]
fn more_than_512_own_commits_still_detect_landed_work() {
    let (_temporary, repository, workspace) = create_workspace(49);
    let mut tip = commit_file_at(&workspace.path, "work.txt", "step 0\n", "Step 0");
    let tree = git_in(&repository, &["rev-parse", &format!("{tip}^{{tree}}")]);
    let reference = format!("refs/heads/{}", workspace.branch);
    let mut updates = String::new();
    for step in 1..525 {
        tip = git_in(
            &repository,
            &[
                "commit-tree",
                &tree,
                "-p",
                &tip,
                "-m",
                &format!("step {step}"),
            ],
        );
        updates.push_str(&format!("start\nupdate {reference} {tip}\ncommit\n"));
    }
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(&repository)
        .args([
            "update-ref",
            "--create-reflog",
            "-m",
            "commit: step",
            "--stdin",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), updates.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
    let reflog = git_in(
        &repository,
        &["reflog", "show", "--format=%H%x09%gs", &reference, "--"],
    );
    assert!(commits_made_on_branch(&reflog).len() > 512);
    git_in(&workspace.path, &["reset", "-q", "--hard", "HEAD"]);
    git_in(
        &repository,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "another chat's landing",
            &tip,
        ],
    );
    assert_eq!(landed(&workspace), Some(tip));
}
