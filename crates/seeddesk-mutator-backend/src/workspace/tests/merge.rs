use super::lifecycle_tests::helpers::{create_workspace, write_file};
use super::merge::*;
use super::*;
use crate::test_git::{commit_file_at, git_has_ref, git_head, git_in, git_path};
use crate::tests_prelude::*;

/// Resolve one merge source and carry it into a chat's worktree, which is
/// the pair of steps the window itself takes.
fn merge_source_into(workspace: &ChatWorkspace, source: MergeSource) -> Result<IncomingMerge> {
    let incoming = resolve_merge_source(source, &workspace.canonical_root)?;
    merge_into_worktree(
        &workspace.git_places(),
        &incoming,
        &source.describe("main"),
        &mut |_| {},
    )
}

fn merge_history_dir(workspace: &ChatWorkspace) -> PathBuf {
    workspace
        .common_git_directory
        .join("seeddesk")
        .join(seeddesk_workflow::merge_history::DIRECTORY_NAME)
}

#[track_caller]
fn single_json_entry<T: serde::de::DeserializeOwned>(directory: &Path) -> T {
    let entries = fs::read_dir(directory).unwrap().collect::<Vec<_>>();
    assert_eq!(entries.len(), 1);
    serde_json::from_slice(&fs::read(entries[0].as_ref().unwrap().path()).unwrap()).unwrap()
}

#[test]
fn merge_history_records_an_owned_conflict_and_its_later_resolution() {
    let (_temporary, repository, workspace) = create_workspace(91);
    commit_file(
        &repository,
        "clash.txt",
        "canonical\n",
        "canonical addition",
    );
    commit_file(&workspace.path, "clash.txt", "chat\n", "chat addition");
    assert!(matches!(
        merge_source_into(&workspace, MergeSource::Canonical).unwrap(),
        IncomingMerge::Conflicted { .. }
    ));
    let history = merge_history_dir(&workspace);
    // The chat host watches exactly where the history keeps the attempt.
    assert_eq!(
        fs::read_dir(workspace.merge_history_pending_directory())
            .unwrap()
            .count(),
        1
    );
    let row: seeddesk_workflow::merge_history::AttemptRecord =
        single_json_entry(&history.join("attempts"));
    assert_eq!(
        row.outcome,
        seeddesk_workflow::merge_history::Outcome::Conflicted
    );
    assert_eq!(row.chat.as_deref(), Some(workspace.identity.as_str()));
    assert_eq!(
        row.conflict_paths.unwrap().into_iter().collect::<Vec<_>>(),
        ["clash.txt"]
    );
    commit_file(
        &workspace.path,
        "clash.txt",
        "canonical and chat\n",
        "resolve clash",
    );
    let assessment = workspace.inspect().unwrap();
    assert!(!assessment.dirty);
    workspace.observe_merge_history(&assessment.head_oid);
    let resolution: seeddesk_workflow::merge_history::Resolution =
        single_json_entry(&history.join("resolutions"));
    assert_eq!(
        resolution.containing_commit.as_deref(),
        Some(assessment.head_oid.as_str())
    );
    assert!(matches!(
        merge_source_into(&workspace, MergeSource::Canonical).unwrap(),
        IncomingMerge::AlreadyCurrent { .. }
    ));
    assert_eq!(fs::read_dir(history.join("attempts")).unwrap().count(), 1);
}

#[test]
fn merge_history_failure_does_not_refuse_a_clean_merge() {
    let (_temporary, repository, workspace) = create_workspace(93);
    let history = merge_history_dir(&workspace);
    write_file(&history, "this is not a history directory");
    commit_file(&repository, "incoming.txt", "new work\n", "incoming work");
    assert!(matches!(
        merge_source_into(&workspace, MergeSource::Canonical).unwrap(),
        IncomingMerge::Merged { .. }
    ));
    assert_eq!(
        fs::read_to_string(workspace.path.join("incoming.txt")).unwrap(),
        "new work\n"
    );
    assert_eq!(
        fs::read_to_string(history).unwrap(),
        "this is not a history directory"
    );
}

#[test]
fn merging_canonical_in_carries_it_over_and_then_has_nothing_left_to_carry() {
    let (_temporary, repository, workspace) = create_workspace(60);
    commit_file(
        &repository,
        "CANONICAL.md",
        "canonical moved on\n",
        "canonical work",
    );

    let merge = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("a chat that has not diverged takes canonical by fast-forward");

    assert!(
        matches!(merge, IncomingMerge::Merged { .. }),
        "expected a merge, got {merge:?}"
    );
    assert_eq!(
        fs::read_to_string(workspace.path.join("CANONICAL.md")).unwrap(),
        "canonical moved on\n"
    );
    assert_eq!(merge_instruction(&merge, &canonical_described()), None);
    assert!(merge_notice(&merge, &canonical_described())
        .unwrap()
        .starts_with("Merged the canonical checkout's"));

    let again = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("a second merge of the same commit is answerable");
    assert!(
        matches!(again, IncomingMerge::AlreadyCurrent { .. }),
        "expected nothing to carry over, got {again:?}"
    );
    assert_eq!(merge_instruction(&again, &canonical_described()), None);
    // A chat that had committed nothing takes canonical by fast-forward,
    // so there is no chat-only range left to offer.
    let assessment = workspace.inspect().unwrap();
    assert!(!assessment.dirty);
    assert_eq!(assessment.eligibility, HotReloadEligibility::NoChanges);
}

#[test]
fn merging_canonical_in_joins_two_sides_that_moved_apart() {
    let (_temporary, repository, workspace) = create_workspace(61);
    commit_file(
        &repository,
        "CANONICAL.md",
        "canonical moved on\n",
        "canonical work",
    );
    commit_file(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { /* chat work */ }\n",
        "chat work",
    );

    let merge = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("two sides that touched different files merge by themselves");

    assert!(
        matches!(merge, IncomingMerge::Merged { .. }),
        "expected a merge, got {merge:?}"
    );
    assert_eq!(
        fs::read_to_string(workspace.path.join("CANONICAL.md")).unwrap(),
        "canonical moved on\n"
    );
    assert_eq!(
        fs::read_to_string(workspace.path.join("crates/seeddesk-desktop/src/main.rs")).unwrap(),
        "fn main() { /* chat work */ }\n"
    );
    // A branch that really had to be joined carries a merge commit. It is
    // still an ordinary previewable and approvable proposal: the manager
    // will merge this exact graph instead of replaying its patches.
    let assessment = workspace.inspect().unwrap();
    assert!(!assessment.dirty);
    assert_eq!(assessment.eligibility, HotReloadEligibility::HotReloadable);
    assert_eq!(
        git_in(
            &workspace.path,
            &["rev-list", "--parents", "-n", "1", "HEAD"]
        )
        .split_whitespace()
        .count(),
        3,
        "the joined revision has the merge commit and both parents"
    );
}

/// Refuses non-fast-forward merges before running Git when no identity is configured, leaving the
/// worktree untouched. Fast-forwards write no commit and succeed; setting an identity later applies
/// to the next merge without restart.
#[test]
fn a_merge_commit_waits_for_a_git_identity_and_takes_one_set_later() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, repository, workspace) = create_workspace(64);
    for key in ["user.name", "user.email"] {
        git_in(&repository, &["config", "--unset", key]);
    }
    commit_file_at(
        &repository,
        "CANONICAL.md",
        "canonical moved on\n",
        "canonical work",
    );
    let merge = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("a fast-forward needs no identity");
    assert!(matches!(merge, IncomingMerge::Merged { .. }), "{merge:?}");

    commit_file_at(
        &repository,
        "CANONICAL.md",
        "canonical moved again\n",
        "more canonical work",
    );
    let chat = commit_file_at(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { /* chat work */ }\n",
        "chat work",
    );
    let error = merge_source_into(&workspace, MergeSource::Canonical).unwrap_err();
    assert!(
        error
            .downcast_ref::<crate::agents::GitIdentityRefusal>()
            .is_some(),
        "{error:#}"
    );
    let refusal = format!("{error:#}");
    assert!(
        refusal.starts_with("Git does not know your name and email address yet."),
        "{refusal}"
    );
    assert!(
        refusal.ends_with("git config --global user.email \"you@example.com\", then try again."),
        "{refusal}"
    );
    assert_eq!(git_head(&workspace.path), chat);
    assert!(!git_path(&workspace.path, "MERGE_HEAD").exists());
    assert!(!workspace.inspect().unwrap().dirty);

    let home = PathBuf::from(std::env::var_os("HOME").expect("a home"));
    seeddesk_atomic_file::write(
        home.join(".gitconfig"),
        "[user]\n\tname = Ada Lovelace\n\temail = ada@example.invalid\n",
    )
    .unwrap();
    let merge = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("the identity set meanwhile commits the merge");
    assert!(matches!(merge, IncomingMerge::Merged { .. }), "{merge:?}");
    assert_eq!(
        git_in(
            &workspace.path,
            &["log", "-1", "--format=%P|%an <%ae>|%cn <%ce>"]
        )
        .split_once('|')
        .map(|(parents, identity)| (parents.split_whitespace().count(), identity.to_owned())),
        Some((
            2,
            "Ada Lovelace <ada@example.invalid>|Ada Lovelace <ada@example.invalid>".to_owned()
        ))
    );
}

#[test]
fn a_conflicting_merge_is_left_standing_for_the_chats_own_agent() {
    let (_temporary, repository, workspace) = create_workspace(62);
    commit_file(
        &repository,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { canonical() }\n",
        "canonical work",
    );
    commit_file(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { chat() }\n",
        "chat work",
    );

    let merge = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("a collision is an outcome, not a failure to report");

    let IncomingMerge::Conflicted { paths, .. } = &merge else {
        panic!("expected conflicts, got {merge:?}");
    };
    assert_eq!(paths, &["crates/seeddesk-desktop/src/main.rs".to_owned()]);
    // The merge is left in progress: that half-finished state is exactly
    // what the agent is being asked to finish.
    assert!(workspace.path.join(".git").exists());
    assert!(git_has_ref(&workspace.path, "MERGE_HEAD"));
    assert!(
        fs::read_to_string(workspace.path.join("crates/seeddesk-desktop/src/main.rs"))
            .unwrap()
            .contains("<<<<<<<")
    );
    assert_eq!(merge_notice(&merge, &canonical_described()), None);
    let instruction = merge_instruction(&merge, &canonical_described()).expect("the agent is told");
    assert!(instruction.contains("`crates/seeddesk-desktop/src/main.rs`"));
    assert!(instruction.contains("one file"));
    assert!(instruction.contains("MERGE_HEAD"));
    assert!(instruction.contains("main"));
}

#[test]
fn a_merge_git_will_not_start_leaves_the_worktree_alone_and_quotes_git() {
    let (_temporary, repository, workspace) = create_workspace(63);
    commit_file(
        &repository,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { canonical() }\n",
        "canonical work",
    );
    write_file(
        workspace.path.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() { /* still being written */ }\n",
    );

    let merge = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("a refusal is an outcome, not a failure to report");

    let IncomingMerge::Refused { reason, .. } = &merge else {
        panic!("expected a refusal, got {merge:?}");
    };
    assert!(!reason.is_empty(), "Git's own account of it is passed on");
    assert_eq!(
        fs::read_to_string(workspace.path.join("crates/seeddesk-desktop/src/main.rs")).unwrap(),
        "fn main() { /* still being written */ }\n",
        "a refused merge leaves the work in progress exactly as it was"
    );
    assert!(!git_has_ref(&workspace.path, "MERGE_HEAD"));
    assert_eq!(merge_notice(&merge, &canonical_described()), None);
    let instruction = merge_instruction(&merge, &canonical_described()).expect("the agent is told");
    assert!(instruction.contains(reason.as_str()));
    assert!(instruction.contains("Inspect `git status`"));
}

#[test]
fn merging_the_integration_in_carries_what_the_manager_is_still_landing() {
    let (_temporary, repository, workspace) = create_workspace(64);

    // A manager that has integrated nothing publishes no reference, and a
    // chat asked to merge that is told so rather than shown a Git error.
    let missing =
        resolve_merge_source(MergeSource::Integration, &workspace.canonical_root).unwrap_err();
    assert!(
        format!("{missing:#}").contains("no integration commit yet"),
        "an unstarted manager is an ordinary answer: {missing:#}"
    );

    // The manager's integration is canonical merged with approved work,
    // published through a reference in the shared Git directory.
    // Nothing of it has landed, so canonical itself has not moved.
    let canonical_head = git_head(&repository);
    git_in(&repository, &["branch", "integration-scratch"]);
    git_in(&repository, &["switch", "-q", "integration-scratch"]);
    commit_file(
        &repository,
        "INTEGRATED.md",
        "approved but not landed\n",
        "merge an approved proposal",
    );
    let integrated = git_head(&repository);
    git_in(&repository, &["switch", "-q", "main"]);
    git_in(
        &repository,
        &["update-ref", INTEGRATION_REFERENCE, &integrated],
    );
    assert_eq!(
        git_head(&repository),
        canonical_head,
        "integrating something must not have moved canonical"
    );

    assert_eq!(
        resolve_merge_source(MergeSource::Integration, &workspace.canonical_root).unwrap(),
        integrated,
        "the reference is read through the chat's own worktree, which shares the \
         repository's common Git directory with the manager"
    );
    let merge = merge_source_into(&workspace, MergeSource::Integration)
        .expect("a chat that has not diverged takes the integration by fast-forward");
    assert!(
        matches!(merge, IncomingMerge::Merged { .. }),
        "expected a merge, got {merge:?}"
    );
    assert_eq!(
        fs::read_to_string(workspace.path.join("INTEGRATED.md")).unwrap(),
        "approved but not landed\n"
    );
    let canonical = merge_source_into(&workspace, MergeSource::Canonical).unwrap();
    assert!(
        matches!(canonical, IncomingMerge::AlreadyCurrent { .. }),
        "expected nothing left to carry, got {canonical:?}"
    );
}

#[test]
fn every_merge_source_names_itself_in_what_it_reports() {
    for source in MergeSource::ALL {
        let described = source.describe("agent/example-mainbranch");
        let merged = IncomingMerge::Merged {
            incoming: "a".repeat(40),
        };
        assert!(merge_notice(&merged, &described)
            .unwrap()
            .contains(&described));
        let conflicted = IncomingMerge::Conflicted {
            incoming: "a".repeat(40),
            paths: vec!["src/lib.rs".to_owned()],
        };
        assert!(merge_instruction(&conflicted, &described)
            .unwrap()
            .contains(&described));
        assert!(!source.menu_label().is_empty());
    }
    assert_eq!(
        MergeSource::Canonical.describe("agent/example-mainbranch"),
        "the canonical checkout's agent/example-mainbranch",
        "canonical is named by the branch the chat was cut from"
    );
    assert_eq!(
        MergeSource::Integration.describe("agent/example-mainbranch"),
        "the Merge Manager's integration",
        "the integration belongs to no branch, so naming one would mislead"
    );
}

/// Only rolls back a stopped merge opened by this operation when the caller could not be notified.
/// Leaves pre-existing in-progress merges untouched and is a no-op when Git refused to start.
#[test]
fn only_a_merge_this_operation_stopped_is_rolled_back() {
    let (_temporary, repository, workspace) = create_workspace(819);
    commit_file(
        &repository,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { canonical() }\n",
        "canonical work",
    );
    commit_file(
        &workspace.path,
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { chat() }\n",
        "chat work",
    );
    let settled = MergeWorktreeState::read(&crate::chat_git_for_test(&workspace.path)).unwrap();
    assert!(!settled.merge_in_progress);

    let merge = merge_source_into(&workspace, MergeSource::Canonical).unwrap();
    let IncomingMerge::Conflicted { .. } = &merge else {
        panic!("expected a conflicted merge, got {merge:?}");
    };
    let stopped = MergeWorktreeState::read(&crate::chat_git_for_test(&workspace.path)).unwrap();
    assert!(stopped.merge_in_progress);

    assert!(!roll_back_stopped_merge(
        &workspace.git_places(),
        &IncomingMerge::Refused {
            incoming: stopped.head.clone().unwrap(),
            reason: "already merging".to_owned(),
        },
        &settled,
    )
    .unwrap());
    assert!(
        MergeWorktreeState::read(&crate::chat_git_for_test(&workspace.path))
            .unwrap()
            .merge_in_progress
    );

    assert!(!roll_back_stopped_merge(&workspace.git_places(), &merge, &stopped).unwrap());
    assert!(
        MergeWorktreeState::read(&crate::chat_git_for_test(&workspace.path))
            .unwrap()
            .merge_in_progress
    );

    let before_rollback = git_head(&workspace.path);
    assert!(roll_back_stopped_merge(&workspace.git_places(), &merge, &settled).unwrap());
    let after = MergeWorktreeState::read(&crate::chat_git_for_test(&workspace.path)).unwrap();
    assert!(!after.merge_in_progress);
    assert_eq!(after.head, Some(before_rollback));
    assert_eq!(after.head, settled.head);
}

/// Plants the stale CHERRY_PICK_HEAD marker left when the sandbox's read-only shared .git prevents
/// Git from deleting the pseudo-ref after a concluded cherry-pick.
fn plant_stale_cherry_pick_marker(workspace: &ChatWorkspace) -> PathBuf {
    let head = git_head(&workspace.path);
    let marker = git_path(&workspace.path, "CHERRY_PICK_HEAD");
    write_file(&marker, format!("{head}\n"));
    marker
}

#[test]
fn a_concluded_cherry_pick_marker_git_could_not_delete_does_not_stop_a_merge() {
    let (_temporary, repository, workspace) = create_workspace(65);
    commit_file(
        &repository,
        "CANONICAL.md",
        "canonical moved on\n",
        "canonical work",
    );
    let marker = plant_stale_cherry_pick_marker(&workspace);
    let auto_merge = git_path(&workspace.path, "AUTO_MERGE");
    write_file(
        &auto_merge,
        format!(
            "{}\n",
            git_in(&workspace.path, &["rev-parse", "HEAD^{tree}"])
        ),
    );

    let merge = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("a stale marker is settled rather than fatal");

    assert!(
        matches!(merge, IncomingMerge::Merged { .. }),
        "expected the merge to proceed past the stale marker, got {merge:?}"
    );
    assert!(
        !marker.exists(),
        "settling removes the marker exactly as a working --quit would have"
    );
    assert!(
        !auto_merge.exists(),
        "the concluded operation's automatic-merge leftover goes with it"
    );
    assert_eq!(
        fs::read_to_string(workspace.path.join("CANONICAL.md")).unwrap(),
        "canonical moved on\n"
    );
}

#[test]
fn a_cherry_pick_with_staged_work_is_left_for_the_agent_to_conclude() {
    let (_temporary, repository, workspace) = create_workspace(66);
    commit_file(
        &repository,
        "CANONICAL.md",
        "canonical moved on\n",
        "canonical work",
    );
    let marker = plant_stale_cherry_pick_marker(&workspace);
    // Staged, uncommitted work means the retained operation may genuinely
    // be waiting for somebody to conclude it; that call belongs to the
    // chat's agent, not to the window's merge.
    write_file(
        workspace.path.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() { /* resolved but not concluded */ }\n",
    );
    git_in(
        &workspace.path,
        &["add", "--", "crates/seeddesk-desktop/src/main.rs"],
    );

    let merge = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("git's own refusal is an outcome rather than a failure");

    assert!(
        matches!(&merge, IncomingMerge::Refused { reason, .. } if reason.contains("cherry-pick")),
        "expected git's own cherry-pick refusal, got {merge:?}"
    );
    assert!(
        marker.exists(),
        "an operation that may still be waiting is left alone"
    );
    assert_eq!(
        fs::read_to_string(workspace.path.join("crates/seeddesk-desktop/src/main.rs")).unwrap(),
        "fn main() { /* resolved but not concluded */ }\n",
        "the staged resolution is preserved"
    );
}

#[test]
fn a_sequencer_with_picks_still_to_run_is_never_settled() {
    let (_temporary, repository, workspace) = create_workspace(67);
    commit_file(
        &repository,
        "CANONICAL.md",
        "canonical moved on\n",
        "canonical work",
    );
    let marker = plant_stale_cherry_pick_marker(&workspace);
    let sequencer = git_path(&workspace.path, "sequencer");
    write_file(
        sequencer.join("todo"),
        format!("pick {} further work\n", git_head(&workspace.path)),
    );

    let merge = merge_source_into(&workspace, MergeSource::Canonical)
        .expect("git's own refusal is an outcome rather than a failure");

    assert!(
        matches!(merge, IncomingMerge::Refused { .. }),
        "expected git to refuse while picks remain queued, got {merge:?}"
    );
    assert!(
        marker.exists(),
        "a sequencer with picks still to run owns its marker"
    );
}

#[test]
fn a_merge_forecast_names_the_colliding_paths_without_touching_the_worktree() {
    let (_temporary, repository, workspace) = create_workspace(71);

    commit_file(
        &repository,
        "src/compositor.rs",
        "// canonical rewrite\n",
        "canonical rewrite",
    );
    commit_file(
        &workspace.path,
        "src/compositor.rs",
        "// chat rewrite\n",
        "chat rewrite",
    );
    let head = git_head(&workspace.path);

    // No published integration commit is an ordinary answer here: the
    // forecast measures against what has landed instead.
    let (source, incoming) = incoming_merge_target(&repository).unwrap();
    assert_eq!(source, MergeSource::Canonical);
    let forecast = forecast_incoming_merge(&repository, &head, source, &incoming).unwrap();
    assert_eq!(forecast.conflicts, ["src/compositor.rs"]);
    assert_eq!(forecast.conflict_count, 1);
    assert_eq!(forecast.head_oid, head);
    assert_eq!(forecast.incoming_oid, incoming);
    // The tree the trial merge wrote is a real object, which is what a gate
    // canonical overtook keys its jobs on.
    assert_eq!(
        git_in(&workspace.path, &["cat-file", "-t", &forecast.merged_tree]),
        "tree"
    );

    // The trial merge works on trees alone: no conflict markers, no
    // dirty file, and no merge in progress may be left behind.
    assert!(git_in(&workspace.path, &["status", "--porcelain"]).is_empty());
    assert!(!workspace.private_git_directory.join("MERGE_HEAD").exists());

    let refusal = merge_conflict_refusal(&forecast, &workspace.base_branch).unwrap();
    assert!(refusal.contains("src/compositor.rs"));
    assert!(refusal.contains("the canonical checkout's main"));
    assert!(refusal.contains("one file conflicted"));
    assert!(refusal.contains("The authoritative gate refused this commit"));
    assert!(refusal.contains(&format!("\n\n    git merge {incoming}\n\n")));
    assert!(refusal.contains("`make check` again"));
    assert!(!refusal.contains("heads-up"));
    let overtaken = merge_conflict_refusal_at(
        &forecast,
        &workspace.base_branch,
        MergeRefusalMoment::WhileGating,
    )
    .unwrap();
    assert!(overtaken.contains(&format!(
        "the canonical checkout's main moved to {} while the gate ran",
        crate::short_oid(&incoming)
    )));
    assert!(overtaken.contains(&format!("\n\n    git merge {incoming}\n\n")));
    assert!(overtaken.contains("Every job this gate passed keeps its proof"));
    assert!(overtaken.contains("src/compositor.rs"));
    assert!(!overtaken.contains("No gate ran"));
    assert_eq!(
        merge_conflict_status_clause(&forecast, &workspace.base_branch).as_deref(),
        Some("; currently conflicts with the canonical checkout's main (one file)")
    );
}

#[test]
fn a_published_integration_commit_is_what_the_forecast_measures_against() {
    let (_temporary, repository, workspace) = create_workspace(72);
    commit_file(
        &workspace.path,
        "src/compositor.rs",
        "// chat rewrite\n",
        "chat rewrite",
    );
    let head = git_head(&workspace.path);

    git_in(
        &repository,
        &["update-ref", INTEGRATION_REFERENCE, &workspace.base_oid],
    );
    commit_file(
        &repository,
        "src/compositor.rs",
        "// canonical rewrite\n",
        "canonical rewrite",
    );

    let (source, incoming) = incoming_merge_target(&repository).unwrap();
    assert_eq!(source, MergeSource::Integration);
    assert_eq!(incoming, workspace.base_oid);
    let forecast = forecast_incoming_merge(&repository, &head, source, &incoming).unwrap();
    assert!(forecast.conflicts.is_empty());
    assert_eq!(forecast.conflict_count, 0);
    assert!(merge_conflict_refusal(&forecast, "main").is_none());
    assert!(merge_conflict_status_clause(&forecast, "main").is_none());

    // While neither commit moves, the refresh reuses the previous answer
    // rather than measuring again: a marker no measurement would produce
    // comes back untouched.
    let mut marked = forecast.clone();
    marked.conflicts = vec!["marker-of-reuse".to_owned()];
    marked.conflict_count = 1;
    let reused = refresh_incoming_merge_forecast(&workspace, &head, Some(marked.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(reused, marked);

    let canonical_head = git_head(&repository);
    git_in(
        &repository,
        &["update-ref", INTEGRATION_REFERENCE, &canonical_head],
    );
    let measured = refresh_incoming_merge_forecast(&workspace, &head, Some(marked))
        .unwrap()
        .unwrap();
    assert_eq!(measured.incoming_oid, canonical_head);
    assert_eq!(measured.conflicts, ["src/compositor.rs"]);

    assert_eq!(
        refresh_incoming_merge_forecast(&workspace, "", None).unwrap(),
        None
    );
}

#[test]
fn a_forecast_refusal_counts_the_paths_past_its_cap() {
    let forecast = IncomingMergeForecast {
        head_oid: "a".repeat(40),
        incoming_oid: "b".repeat(40),
        source: MergeSource::Integration,
        conflicts: (0..MERGE_CONFLICT_PATHS_NAMED)
            .map(|index| format!("path-{index}"))
            .collect(),
        conflict_count: MERGE_CONFLICT_PATHS_NAMED + 2,
        merged_tree: "c".repeat(40),
    };
    let refusal = merge_conflict_refusal(&forecast, "main").unwrap();
    assert!(refusal.contains("the Merge Manager's integration"));
    assert!(refusal.contains(&format!(
        "{} files conflicted",
        MERGE_CONFLICT_PATHS_NAMED + 2
    )));
    assert!(refusal.contains("…and 2 more."));
    assert!(refusal.contains(&format!("git merge {}", "b".repeat(40))));
}

/// A chat is a child exactly when its base branch is another chat's private
/// branch; canonical's branch, a merge repair's own name and a branch that
/// only looks like a chat's are no parent.
#[test]
fn only_a_chat_branch_makes_a_chat_a_child() {
    let identity = "0123456789abcdef0123456789abcdef";
    assert_eq!(
        parent_chat_of(&format!("mutator/{identity}/chat-83")),
        Some(identity)
    );
    for base_branch in [
        "main",
        "merge-repair/0123456",
        "(detached)",
        "mutator/0123456789ABCDEF0123456789ABCDEF/chat-83",
        "mutator/0123456789abcdef/chat-83",
        &format!("mutator/{identity}/chat-"),
        &format!("mutator/{identity}/branch-83"),
    ] {
        assert_eq!(parent_chat_of(base_branch), None, "{base_branch}");
    }
}

/// A child chat bases, forecasts, and merges against its parent's branch tip and never uses Merge
/// Manager's integration, while an ordinary sibling chat still uses canonical.
#[test]
fn a_child_chat_takes_its_parents_branch_and_never_the_integration() {
    let (_temporary, repository, parent) = create_workspace(91);
    commit_file(&parent.path, "parent.txt", "parent\n", "the parent's work");
    let parent_tip = git_head(&parent.path);
    let mut child = ChatWorkspace::create(&repository, 92).unwrap();
    let canonical = resolve_merge_source(MergeSource::Canonical, &repository).unwrap();
    assert_ne!(canonical, parent_tip);
    assert_eq!(
        resolve_chat_merge_source(MergeSource::Canonical, &repository, &child.base_branch).unwrap(),
        canonical,
        "an ordinary chat's base is canonical"
    );
    assert!(child.parent_chat().is_none());

    child.base_branch = parent.branch.clone();
    assert_eq!(child.parent_chat(), Some(parent.identity.as_str()));
    assert_eq!(
        resolve_chat_merge_source(MergeSource::Canonical, &repository, &child.base_branch).unwrap(),
        parent_tip
    );
    let refused =
        resolve_chat_merge_source(MergeSource::Integration, &repository, &child.base_branch)
            .unwrap_err();
    assert!(
        format!("{refused:#}").contains("reaches canonical through its parent chat"),
        "{refused:#}"
    );
    assert_eq!(
        MergeSource::Canonical.describe(&child.base_branch),
        format!("your parent chat's branch `{}`", parent.branch)
    );

    let head = git_head(&child.path);
    let forecast = refresh_incoming_merge_forecast(&child, &head, None)
        .unwrap()
        .expect("a forecast");
    assert_eq!(forecast.source, MergeSource::Canonical);
    assert_eq!(forecast.incoming_oid, parent_tip);

    let merge = merge_into_worktree(
        &child.git_places(),
        &parent_tip,
        &MergeSource::Canonical.describe(&child.base_branch),
        &mut |_| {},
    )
    .unwrap();
    assert!(matches!(merge, IncomingMerge::Merged { .. }), "{merge:?}");
    assert!(child.path.join("parent.txt").is_file());
}

/// A parent whose branch is gone leaves its child nothing to merge, and says
/// so rather than reading canonical in its place.
#[test]
fn a_child_whose_parent_branch_is_gone_is_told_so() {
    let (_temporary, repository, mut child) = create_workspace(92);
    child.base_branch = "mutator/0123456789abcdef0123456789abcdef/chat-7".to_owned();
    let refused =
        resolve_chat_merge_source(MergeSource::Canonical, &repository, &child.base_branch)
            .unwrap_err();
    assert!(
        format!("{refused:#}").contains("no longer exists"),
        "{refused:#}"
    );
}

#[test]
fn unborn_chat_merge_verifies_its_branch_preserves_files_and_records_no_commit_pair() {
    let temporary = TempDir::new().unwrap();
    let source = temporary.path().join("source");
    let incoming = crate::test_git::commit_files(&source, &[("payload", "incoming data")]);
    for collision in [false, true] {
        // A chat's worktree is a linked worktree; this one is on its
        // chat branch before the branch has any commit.
        let home = temporary.path().join(if collision {
            "collision-home"
        } else {
            "empty-home"
        });
        fs::create_dir(&home).unwrap();
        git_in(&home, &["init", "-q", "-b", "main"]);
        git_in(&home, &["fetch", "-q", source.to_str().unwrap(), "main"]);
        let target = temporary
            .path()
            .join(if collision { "collision" } else { "empty" });
        git_in(
            &home,
            &[
                "worktree",
                "add",
                "-q",
                "--orphan",
                "-b",
                "mutator/own-chat",
                target.to_str().unwrap(),
            ],
        );
        assert!(MergeWorktreeState::read_for_branch(
            &crate::chat_git_for_test(&target),
            "mutator/own-chat"
        )
        .unwrap()
        .head
        .is_none());
        assert!(MergeWorktreeState::read_for_branch(
            &crate::chat_git_for_test(&target),
            "mutator/another-chat"
        )
        .is_err());
        if collision {
            write_file(target.join("payload"), "unsaved user data");
        }
        let result = merge_into_worktree_on_branch(
            &ChatGitPlaces::from_worktree_pointers(&target).unwrap(),
            &incoming,
            "incoming project",
            &mut |_| {},
        )
        .unwrap();
        if collision {
            assert!(matches!(result, IncomingMerge::Refused { .. }));
            assert_eq!(
                fs::read_to_string(target.join("payload")).unwrap(),
                "unsaved user data"
            );
            assert!(MergeWorktreeState::read(&crate::chat_git_for_test(&target))
                .unwrap()
                .head
                .is_none());
        } else {
            assert!(matches!(result, IncomingMerge::Merged { .. }));
            assert_eq!(
                MergeWorktreeState::read(&crate::chat_git_for_test(&target))
                    .unwrap()
                    .head,
                Some(incoming.clone())
            );
            assert_eq!(
                git_in(&target, &["symbolic-ref", "HEAD"]),
                "refs/heads/mutator/own-chat"
            );
            assert!(!home
                .join(".git/seeddesk")
                .join(seeddesk_workflow::merge_history::DIRECTORY_NAME)
                .join("attempts")
                .exists());
        }
    }
}

/// Merges into a chat run confined to the chat's places: a link the chat's
/// agent left at Git's merge state or at its `HEAD` log makes the merge fail
/// rather than write what the link points at.
#[test]
fn a_link_in_the_chats_git_directory_fails_a_merge_and_leaves_the_target_alone() {
    use std::os::unix::fs::symlink;
    for case in ["MERGE_MODE", "logs/HEAD"] {
        let (temporary, repository, workspace) = create_workspace(93);
        commit_file(
            &repository,
            "clash.txt",
            "canonical\n",
            "canonical addition",
        );
        if case == "MERGE_MODE" {
            // Git writes its merge state when a merge stops at a conflict.
            commit_file(&workspace.path, "clash.txt", "chat\n", "chat addition");
        }
        let link = workspace.private_git_directory.join(case);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        if fs::symlink_metadata(&link).is_ok() {
            fs::remove_file(&link).unwrap();
        }
        let marker = temporary.path().join("marker");
        write_file(&marker, "the person's file\n");
        symlink(&marker, &link).unwrap();

        let merge = merge_source_into(&workspace, MergeSource::Canonical);
        assert!(
            !matches!(merge, Ok(IncomingMerge::Merged { .. })),
            "{case}: {merge:?}"
        );
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            "the person's file\n",
            "{case}"
        );
    }
}

/// The empty file kept in the chat's branch reference folder keeps that
/// folder when Git packs every reference, so the next merge into the chat,
/// which may write only below that folder, still succeeds.
#[test]
fn the_kept_branch_folder_survives_packing_and_the_next_merge_succeeds() {
    let (_temporary, repository, workspace) = create_workspace(94);
    let folder = workspace
        .common_git_directory
        .join("refs/heads")
        .join(Path::new(&workspace.branch).parent().unwrap());
    // Every opening, merge and sandbox start of the chat keeps it.
    crate::held_branch_folders(&workspace.common_git_directory, &workspace.branch).unwrap();
    assert!(folder.join(super::git::BRANCH_KEEP_LOCK).is_file());
    git_in(&repository, &["pack-refs", "--all", "--prune"]);
    assert!(folder.is_dir(), "packing left the chat's branch folder");
    assert!(!folder
        .join(Path::new(&workspace.branch).file_name().unwrap())
        .exists());
    commit_file(&repository, "later.txt", "later\n", "canonical moves");
    assert!(matches!(
        merge_source_into(&workspace, MergeSource::Canonical).unwrap(),
        IncomingMerge::Merged { .. }
    ));
    assert!(git_has_ref(
        &repository,
        &format!("refs/heads/{}", workspace.branch)
    ));
}

#[test]
fn without_landlock_openings_and_merges_run_unconfined_and_say_so_once() {
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    crate::landlock_not_offered_for_test(true);
    let opened = super::lifecycle_tests::helpers::workspace_chat(&repository, 95)
        .open_worktree_at(&head, "main", &head);
    commit_file(&repository, "later.txt", "later\n", "canonical moves");
    let merged = opened
        .as_ref()
        .map_err(|error| format!("{error:#}"))
        .and_then(|opened| {
            merge_source_into(opened, MergeSource::Canonical).map_err(|error| format!("{error:#}"))
        });
    let status = opened
        .as_ref()
        .map_err(|error| format!("{error:#}"))
        .and_then(|opened| {
            let git = opened.chat_git().map_err(|error| format!("{error:#}"))?;
            git.stdout(
                git.tree().status(&["--porcelain"]),
                "read the chat's status",
            )
            .map_err(|error| format!("{error:#}"))
        });
    let lines = crate::unconfined_git_lines_for_test();
    crate::landlock_not_offered_for_test(false);
    let opened = opened.unwrap();
    assert!(matches!(merged.unwrap(), IncomingMerge::Merged { .. }));
    assert!(opened.path.join("later.txt").is_file());
    assert_eq!(status.unwrap(), "");
    assert_eq!(lines, 1);
    assert!(crate::recorded_diagnostics()
        .iter()
        .any(|line| line.starts_with("mutator_git_unconfined ")));
}

/// When a worktree is swapped for a symlink to an outside directory, the identity check refuses the
/// command pre-exec, and Landlock confinement independently blocks Git from reading or writing the
/// target.
#[test]
fn a_worktree_swapped_for_a_link_is_refused_and_confinement_keeps_git_out_of_its_target() {
    let (temporary, repository) = test_repository();
    let head = git_head(&repository);
    let opened = super::lifecycle_tests::helpers::workspace_chat(&repository, 96)
        .open_worktree_at(&head, "main", &head)
        .unwrap();
    let tracked = "notes.txt";
    crate::test_git::commit_file_at(&opened.path, tracked, "the chat's notes\n", "notes");
    let outside = temporary.path().join("outside");
    write_file(outside.join(tracked), "outside content\n");
    let mut git = opened.chat_git().unwrap();
    fs::rename(&opened.path, opened.directory.join("moved")).unwrap();
    std::os::unix::fs::symlink(&outside, &opened.path).unwrap();

    let refused = git
        .output(
            git.tree().reset(&["--hard", "--quiet", "HEAD"]),
            "reset the chat's worktree",
        )
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains(&format!(
            "The worktree folder {} was moved or replaced; SeedDesk ran no Git in it.",
            opened.path.display()
        )),
        "{refused:#}"
    );

    git.tree_mut().skip_identity_check_for_test();
    let reset = git
        .output(
            git.tree().reset(&["--hard", "--quiet", "HEAD"]),
            "reset through the link",
        )
        .unwrap();
    let stderr = String::from_utf8_lossy(&reset.stderr);
    assert!(!reset.status.success(), "{stderr}");
    assert!(stderr.contains("Permission denied"), "{stderr}");
    assert_eq!(
        fs::read_to_string(outside.join(tracked)).unwrap(),
        "outside content\n"
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);

    let diff = git
        .output(
            git.tree().diff(&["-p", "HEAD", "--"]),
            "diff through the link",
        )
        .unwrap();
    let stderr = String::from_utf8_lossy(&diff.stderr);
    assert!(!diff.status.success(), "{stderr}");
    assert!(stderr.contains("Permission denied"), "{stderr}");
    assert!(!String::from_utf8_lossy(&diff.stdout).contains("outside content"));
}

/// A validation repair's agent reads at once which jobs failed, what they
/// said and whose work it must keep, all from the manager's own record.
#[test]
fn a_repair_instruction_names_what_failed_and_the_proposals_it_tested() {
    use seeddesk_workflow::merge_manager_protocol::{
        BatchedProposal, GitOperationKind, ManagerPhase, RecordedRepairBackend, RepairModel,
        RepairRecord, RepairStatus, ValidationFailureContext,
    };
    let base_oid = "a".repeat(40);
    let identity = "0123456789abcdef0123456789abcdef";
    let proposals = (0..26)
        .map(|number| BatchedProposal {
            title: format!("Change {number}"),
            chat_id: if number == 1 {
                "a-terminal".to_owned()
            } else {
                format!("mutator/{identity}/chat-{number}")
            },
            commit_oid: format!("{number:040x}"),
        })
        .collect::<Vec<_>>();
    let record = |operation_id: &str, failure| RepairRecord {
        repositories: Vec::new(),
        operation_id: operation_id.to_owned(),
        operation: GitOperationKind::ValidationFailure,
        proposal_id: None,
        backend: RecordedRepairBackend::Claude,
        model: RepairModel::ClaudeOpus,
        exhausted_terminal_models: Vec::new(),
        unknown_usage_terminal_failures: Vec::new(),
        clean_validation_retry: false,
        returned_results: 0,
        failure,
        before_oid: base_oid.clone(),
        target_oid: base_oid.clone(),
        resulting_oid: None,
        status: RepairStatus::AwaitingEdits,
        attempt: 2,
        created_unix_ms: 1,
        repair_chat: None,
        instruction_id: None,
        notice: None,
    };
    let mut snapshot = crate::tests_prelude::test_manager_snapshot(ManagerPhase::RepairingInChat {
        operation_id: "repair-2".to_owned(),
        operation: GitOperationKind::ValidationFailure,
        proposal_id: None,
        base_oid: base_oid.clone(),
        incoming_oid: None,
        validation_output_path: Some("/state/validation/failed.log".into()),
        model: RepairModel::ClaudeOpus,
        attempt: 2,
        instruction_id: Some("instruction-1".to_owned()),
        notice: None,
        repair_chat: None,
        repositories: Vec::new(),
    });
    let failure = ValidationFailureContext {
        failed_jobs: vec!["tests-demo".to_owned(), "py-records".to_owned()],
        diagnostics: "Failed test diagnostic: tests::stubborn [tests-demo]\n```\n".to_owned(),
        proposals,
    };
    snapshot.repairs = vec![
        record("repair-1", None),
        record("repair-2", Some(failure.clone())),
    ];

    let instruction = crate::merge_repair_phase(&snapshot)
        .unwrap()
        .instruction
        .unwrap();
    assert_eq!(instruction.failure.as_deref(), Some(&failure));
    let text = merge_repair_instruction_text(&instruction);
    for fragment in [
        "Failed Test Jobs: tests-demo, py-records.",
        // Indented, so a fence in the gate's output stays part of the copy.
        "\n    Failed test diagnostic: tests::stubborn [tests-demo]\n    ```\n",
        "- Change 0: [its chat](chat:0123456789abcdef0123456789abcdef), commit 0000000000000000000000000000000000000000\n",
        "- Change 1: chat a-terminal, commit ",
        "- Change 23: ",
        "- …and 2 more.",
        "You are model 2 on this repair.",
        "or the gate failed again on what it handed back",
    ] {
        assert!(text.contains(fragment), "{fragment}: {text}");
    }
    assert!(!text.contains("Change 24"), "{text}");

    let plain = merge_repair_instruction_text(&crate::MergeRepairInstruction {
        failure: None,
        ..instruction
    });
    assert!(!plain.contains("Failed Test Jobs"), "{plain}");
    assert!(!plain.contains("carries these proposals"), "{plain}");
}
