//! An idle chat host observes its workspace only once something the
//! observation reads changed, and every such change is seen.

use super::*;
use crate::host::runtime::{ChatHostRuntime, WorkspaceObservationResult};
use crate::tests_prelude::*;
use crate::workspace::inspections;

fn spawns() -> u64 {
    crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get()
}

#[track_caller]
fn prepare_expecting_spawns(tree: &WorkingTree, expected: u64, detail: &str) {
    let before = spawns();
    tree.prepare();
    assert_eq!(spawns() - before, expected, "{detail}");
}

#[test]
fn the_working_tree_watch_follows_every_directory_git_does_not_ignore() {
    seeddesk_test_seal::seal_test!();
    let temporary = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(temporary.path()).unwrap();
    // The watch reads a chat's worktree: a linked worktree of a repository,
    // opened through its recorded pointers.
    let repository = base.join("repository");
    fs::create_dir(&repository).unwrap();
    run_git(&repository, &["init", "-q"]);
    run_git(
        &repository,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let root = base.join("worktree");
    run_git(
        &repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "chat",
            root.to_str().unwrap(),
        ],
    );
    for directory in [
        "src",
        "target/debug",
        "ignored-files",
        "scripts/__pycache__",
    ] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    seeddesk_atomic_file::write(root.join(".gitignore"), "/target/\n*.pyc\n__pycache__/\n")
        .unwrap();
    seeddesk_atomic_file::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    seeddesk_atomic_file::write(root.join("ignored-files/old.pyc"), "").unwrap();
    let tree = WorkingTree::new().unwrap();
    assert!(tree.follow(vec![
        crate::ChatGitPlaces::from_worktree_pointers(&root).unwrap()
    ]));
    assert!(
        !tree.covers(),
        "nothing is watched before the first observation"
    );

    prepare_expecting_spawns(&tree, 1, "one Git process lists what is ignored");
    assert!(tree.covers());
    prepare_expecting_spawns(&tree, 0, "an unchanged watch is not read again");
    assert!(!tree.take(), "watching changes nothing");

    seeddesk_atomic_file::write(root.join("src/main.rs"), "fn main() { work() }\n").unwrap();
    assert!(tree.take(), "a tracked file's edit is seen");
    assert!(!tree.take());
    seeddesk_atomic_file::write(root.join("target/debug/output"), "build output").unwrap();
    seeddesk_atomic_file::write(root.join("scripts/__pycache__/cached.pyc"), "").unwrap();
    assert!(!tree.take(), "ignored directories are not watched");
    // Only an ignore rule makes a directory ignored: a new source file
    // beside ignored ones is untracked work.
    seeddesk_atomic_file::write(root.join("ignored-files/new.rs"), "").unwrap();
    assert!(tree.take());

    // A new directory is seen, and is watched once the next observation
    // has brought the watch up to date, before it reads the worktree.
    fs::create_dir(root.join("src/module")).unwrap();
    assert!(tree.take());
    prepare_expecting_spawns(&tree, 1, "new directory refreshes ignored list");
    seeddesk_atomic_file::write(root.join("src/module/lib.rs"), "").unwrap();
    assert!(tree.take(), "a file in the new directory is seen");
    fs::remove_dir_all(root.join("src/module")).unwrap();
    assert!(tree.take());
    assert!(tree.covers());
}

#[track_caller]
fn resting_chat(id: u64) -> (TempDir, ChatHostRuntime) {
    let (temporary, mut host, chat) = test_hosted_single_chat(id);
    crate::hosted_hooks::harness_clock(temporary.path());
    host.session.retains_dormant_build = true;
    let mut runtime = test_chat_host_runtime(
        host,
        chat,
        "98989898-7676-4545-8323-101010101011",
        "0f1e2d3c4b5a69780f1e2d3c4b5a6979",
        &format!("i-{id}.sock"),
    );
    assert!(runtime
        .core
        .apply_and_record(crate::TranscriptRecord::User {
            item: None,
            text: "Implement the chat's work.".to_owned(),
            at_unix_ms: None,
        }));
    runtime.core.status = crate::ChatStatus::Ready;
    runtime.refresh_before_dispatch = false;
    (temporary, runtime)
}

#[track_caller]
fn watched_resting_chat(id: u64) -> (TempDir, ChatHostRuntime, ChatWorkspace) {
    let (temporary, mut runtime) = resting_chat(id);
    let workspace = runtime.host.session.workspace.clone();
    runtime.observation_inputs = ObservationInputs::watching(&workspace);
    observe(&mut runtime);
    (temporary, runtime, workspace)
}

#[track_caller]
fn start_observation(runtime: &mut ChatHostRuntime) -> WorkspaceObservationResult {
    runtime.next_workspace_refresh = seeddesk_core::clock::behaviour();
    assert!(
        runtime.request_workspace_observation(false),
        "an observation starts"
    );
    runtime.workspace_observation_receiver.recv().unwrap()
}

#[track_caller]
fn finish_observation(runtime: &mut ChatHostRuntime, result: WorkspaceObservationResult) {
    runtime.workspace_observation_sender.send(result).unwrap();
    runtime.poll_workspace_observation_result();
}

#[track_caller]
fn observe(runtime: &mut ChatHostRuntime) {
    let result = start_observation(runtime);
    assert!(
        result.settled,
        "the fixture's observation settles: {:?} {:?}",
        result
            .outcome
            .as_ref()
            .map(|observation| match observation {
                crate::host::runtime::WorkspaceObservation::Local { assessment, .. } =>
                    format!("{:?}", assessment.eligibility),
                _ => "shared".to_owned(),
            }),
        crate::recorded_diagnostics()
            .into_iter()
            .filter(|line| line.contains("failed"))
            .collect::<Vec<_>>()
    );
    finish_observation(runtime, result);
    assert!(runtime.workspace_observation_pending.is_none());
}

/// Ask for an observation the way every window poll does, and say whether
/// one started. Nothing a request that starts none does runs Git.
#[track_caller]
fn requested(runtime: &mut ChatHostRuntime) -> bool {
    runtime.next_workspace_refresh = seeddesk_core::clock::behaviour();
    let before = spawns();
    runtime
        .observation_inputs
        .take(&runtime.host.session.workspace, false);
    let state = describe(runtime);
    let started = runtime.request_workspace_observation(false);
    if !started {
        assert_eq!(
            spawns(),
            before,
            "a request that observes nothing runs no Git: {state}"
        );
        assert!(runtime.workspace_observation_pending.is_none());
    } else {
        let result = runtime.workspace_observation_receiver.recv().unwrap();
        finish_observation(runtime, result);
    }
    started
}

fn describe(runtime: &ChatHostRuntime) -> String {
    let inputs = &runtime.observation_inputs;
    format!(
        "changed={} references={} files={} tree={:?} build={:?}/{} epoch={:?}/{} barrier={} diagnostics={:?}",
        inputs.changed,
        inputs.references.is_some(),
        inputs.files.is_some(),
        inputs.tree.as_ref().map(|tree| tree.covers()),
        inputs.observed_build_revision,
        runtime.host.session.build_broker.build_state().revision,
        inputs.observed_epoch,
        runtime.host.session.workspace_observation_epoch,
        runtime.refresh_before_dispatch,
        crate::recorded_diagnostics()
            .into_iter()
            .filter(|line| line.contains("unwatched") || line.contains("failed"))
            .collect::<Vec<_>>()
    )
}

#[test]
fn an_unchanged_idle_chat_observes_nothing_until_an_input_changes() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, workspace) = watched_resting_chat(2411);
    let worktree = workspace.path.clone();

    let inspected = inspections::of(&worktree);
    for _ in 0..5 {
        assert!(
            !requested(&mut runtime),
            "an unchanged chat is not observed"
        );
    }
    assert_eq!(inspections::of(&worktree), inspected);

    seeddesk_atomic_file::write(
        worktree.join("README.md"),
        "an edit while the agent rests\n",
    )
    .unwrap();
    assert!(requested(&mut runtime));
    assert!(runtime.host.session.workspace_assessment.dirty);
    assert!(!requested(&mut runtime));

    // The merge manager rewriting its integration to the commit it already
    // names changes nothing; moving it does.
    let integration = "refs/seeddesk/merge-manager/integration";
    run_git(&worktree, &["update-ref", integration, &workspace.base_oid]);
    assert!(requested(&mut runtime), "a new integration is observed");
    run_git(&worktree, &["update-ref", integration, &workspace.base_oid]);
    assert!(!requested(&mut runtime), "the same integration is not");
    run_git(&worktree, &["update-ref", "-d", integration]);
    assert!(requested(&mut runtime));

    // A directory made while the agent rests, and a file made in it after
    // the observation that saw the directory, are both seen.
    fs::create_dir(worktree.join("notes")).unwrap();
    assert!(requested(&mut runtime));
    assert!(!requested(&mut runtime));
    seeddesk_atomic_file::write(worktree.join("notes/plan.md"), "later\n").unwrap();
    assert!(requested(&mut runtime));
    assert!(runtime
        .host
        .session
        .workspace_assessment
        .changed_paths
        .contains(&"notes/plan.md".to_owned()));
    assert!(!requested(&mut runtime));

    runtime.host.session.workspace_observation_epoch += 1;
    assert!(requested(&mut runtime));
    assert!(!requested(&mut runtime));
}

#[test]
fn an_unsettled_or_rejected_observation_is_repeated() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, workspace) = watched_resting_chat(2412);

    seeddesk_atomic_file::write(workspace.path.join("README.md"), "edited\n").unwrap();
    assert!(runtime.observation_inputs.take(&workspace, false));
    let mut result = start_observation(&mut runtime);
    result.settled = false;
    finish_observation(&mut runtime, result);
    assert!(
        requested(&mut runtime),
        "an unsettled answer is asked again"
    );

    seeddesk_atomic_file::write(workspace.path.join("README.md"), "edited again\n").unwrap();
    assert!(runtime.observation_inputs.take(&workspace, false));
    let result = start_observation(&mut runtime);
    // The workspace moved on while it was read: the answer is set aside.
    runtime.host.session.workspace_observation_epoch += 1;
    finish_observation(&mut runtime, result);
    assert!(requested(&mut runtime), "a set-aside answer is asked again");
    assert!(!requested(&mut runtime));
}

#[test]
fn a_chat_whose_watches_cannot_cover_it_observes_on_every_request() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = resting_chat(2413);
    assert!(runtime.observation_inputs.tree.is_none());
    for _ in 0..3 {
        let result = start_observation(&mut runtime);
        finish_observation(&mut runtime, result);
    }
}

/// This chat's own running build rewrites its release outputs continually;
/// only once no build runs does a change there call for an observation.
#[test]
fn release_outputs_written_by_a_running_build_call_for_no_observation() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = resting_chat(2414);
    let workspace = runtime.host.session.workspace.clone();
    let release = workspace.path.join("target/release/deps");
    fs::create_dir_all(&release).unwrap();
    runtime.observation_inputs = ObservationInputs::watching(&workspace);
    observe(&mut runtime);

    for round in 0..5 {
        seeddesk_atomic_file::write(release.join(format!("output-{round}")), "built").unwrap();
        assert!(!runtime.observation_inputs.take(&workspace, true));
    }
    runtime.next_workspace_refresh = seeddesk_core::clock::behaviour();
    assert!(!runtime.request_workspace_observation(false));

    seeddesk_atomic_file::write(release.join("changed-afterwards"), "edited").unwrap();
    assert!(runtime.observation_inputs.take(&workspace, false));
    assert!(requested(&mut runtime));
}
