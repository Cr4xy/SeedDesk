use super::lifecycle_tests::helpers::*;
use super::*;
use crate::test_git::{commit_file_at, git_head, git_in};
use crate::tests_prelude::*;

fn sandbox_git(workspace: &ChatWorkspace, arguments: &[&str]) -> (i32, String) {
    let mut command = vec![
        "-c",
        "cd \"$1\" || exit; shift; mkdir -p target; git \"$@\" >target/private-git-output 2>&1; printf '%s' \"$?\" >target/private-git-status", // atomic-write: exempt captured output, read after the sandbox exits
        "private-git-test",
        workspace.path.to_str().unwrap(),
    ];
    command.extend_from_slice(arguments);
    assert!(run_sandboxed(workspace, "/bin/sh", &command));
    let status = fs::read_to_string(workspace.path.join("target/private-git-status"))
        .unwrap()
        .parse()
        .unwrap();
    let output = fs::read_to_string(workspace.path.join("target/private-git-output")).unwrap();
    (status, output)
}

fn successful_git(workspace: &ChatWorkspace, arguments: &[&str]) -> String {
    let (status, output) = sandbox_git(workspace, arguments);
    assert_eq!(status, 0, "git {arguments:?}: {output}");
    assert!(!output.contains("packed-refs.lock"), "{output}");
    assert!(!output.contains("gc.pid.lock"), "{output}");
    output
}

fn no_operation(workspace: &ChatWorkspace) {
    for name in [
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "AUTO_MERGE",
        "sequencer",
        "MERGE_HEAD",
    ] {
        assert!(
            !workspace.private_git_directory.join(name).exists(),
            "{name}"
        );
    }
    assert!(successful_git(workspace, &["status"]).contains("nothing to commit"));
}

#[test]
fn ordinary_sandbox_pick_sequence_and_merge_complete_without_shared_writes() {
    let (_temporary, repository, workspace) = create_workspace(73);
    commit_file_at(&workspace.path, "CHAT.md", "chat\n", "chat");
    let first = commit_file_at(&repository, "FIRST.md", "one\n", "one");
    let second = commit_file_at(&repository, "SECOND.md", "two\n", "two");
    git_in(&repository, &["pack-refs", "--all"]);
    let packed = fs::read(workspace.common_git_directory.join("packed-refs")).unwrap();
    let canonical = fs::read(workspace.common_git_directory.join("HEAD")).unwrap();
    successful_git(
        &workspace,
        &[
            "-C",
            workspace.path.to_str().unwrap(),
            "cherry-pick",
            &first,
            &second,
        ],
    );
    no_operation(&workspace);
    assert_eq!(
        fs::read_to_string(workspace.path.join("SECOND.md")).unwrap(),
        "two\n"
    );
    let next = commit_file_at(&repository, "NEXT.md", "next\n", "next");
    // Even a repository configured to request maintenance cannot make sandbox
    // commits acquire the shared maintenance lock.
    git_in(&repository, &["config", "gc.auto", "1"]);
    git_in(&repository, &["config", "maintenance.auto", "true"]);
    assert_eq!(
        successful_git(&workspace, &["config", "--get", "gc.auto"]).trim(),
        "0"
    );
    assert_eq!(
        successful_git(&workspace, &["config", "--get", "maintenance.auto"]).trim(),
        "false"
    );
    successful_git(&workspace, &["merge", "--no-edit", &next]);
    no_operation(&workspace);
    assert_eq!(
        fs::read(workspace.common_git_directory.join("packed-refs")).unwrap(),
        packed
    );
    assert_eq!(
        fs::read(workspace.common_git_directory.join("HEAD")).unwrap(),
        canonical
    );
    assert_eq!(git_head(&repository), next);
    assert_ne!(
        sandbox_git(&workspace, &["update-ref", "refs/heads/forbidden", "HEAD"]).0,
        0
    );
    assert_ne!(
        sandbox_git(&workspace, &["update-ref", "-d", "refs/heads/main"]).0,
        0
    );
    assert_eq!(git_head(&repository), next);
}

#[test]
fn sandbox_quit_preserves_conflicts_and_abort_restores_the_tree() {
    let (_temporary, repository, workspace) = create_workspace(74);
    let file = "crates/seeddesk-desktop/src/main.rs";
    let before = commit_file_at(&workspace.path, file, "fn chat() {}\n", "chat");
    let incoming = commit_file_at(&repository, file, "fn incoming() {}\n", "incoming");
    let (status, output) = sandbox_git(&workspace, &["cherry-pick", &incoming]);
    assert_ne!(status, 0, "{output}");
    let marker = workspace.private_git_directory.join("CHERRY_PICK_HEAD");
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        format!("{incoming}\n")
    );
    let index = fs::read(workspace.private_git_directory.join("index")).unwrap();
    let tree = fs::read(workspace.path.join(file)).unwrap();
    successful_git(&workspace, &["cherry-pick", "--quit"]);
    assert!(!marker.exists());
    assert_eq!(
        fs::read(workspace.private_git_directory.join("index")).unwrap(),
        index
    );
    assert_eq!(fs::read(workspace.path.join(file)).unwrap(), tree);
    assert!(!git_in(&workspace.path, &["ls-files", "--unmerged"]).is_empty());
    assert_eq!(git_head(&workspace.path), before);
    git_in(&workspace.path, &["reset", "--hard", "HEAD"]);
    assert_ne!(sandbox_git(&workspace, &["cherry-pick", &incoming]).0, 0);
    successful_git(&workspace, &["cherry-pick", "--abort"]);
    no_operation(&workspace);
    assert_eq!(
        fs::read_to_string(workspace.path.join(file)).unwrap(),
        "fn chat() {}\n"
    );
}

#[test]
fn sandbox_continue_and_no_commit_keep_native_operation_semantics() {
    let (_temporary, repository, workspace) = create_workspace(75);
    let file = "crates/seeddesk-desktop/src/main.rs";
    commit_file_at(&workspace.path, file, "fn chat() {}\n", "chat");
    let incoming = commit_file_at(&repository, file, "fn incoming() {}\n", "incoming");
    assert_ne!(sandbox_git(&workspace, &["cherry-pick", &incoming]).0, 0);
    write_file(workspace.path.join(file), "fn resolved() {}\n");
    git_in(&workspace.path, &["add", file]);
    successful_git(
        &workspace,
        &["-c", "core.editor=true", "cherry-pick", "--continue"],
    );
    no_operation(&workspace);
    let incoming = commit_file_at(&repository, "NO_COMMIT.md", "pending\n", "pending");
    let before = git_head(&workspace.path);
    successful_git(&workspace, &["cherry-pick", "--no-commit", &incoming]);
    assert_eq!(git_head(&workspace.path), before);
    assert!(!git_in(&workspace.path, &["diff", "--cached", "--name-only"]).is_empty());
    successful_git(&workspace, &["commit", "-m", "finish pending import"]);
    no_operation(&workspace);
    successful_git(&workspace, &["revert", "--no-edit", "HEAD"]);
    no_operation(&workspace);
    assert!(!workspace.path.join("NO_COMMIT.md").exists());
}

#[test]
fn sandbox_quit_clears_old_completed_picks_but_preserves_symlink_markers() {
    let (_temporary, repository, workspace) = create_workspace(76);
    commit_file_at(&workspace.path, "CHAT.md", "chat\n", "chat");
    let incoming = commit_file_at(&repository, "IMPORT.md", "import\n", "import");
    assert!(run_sandboxed(
        &workspace,
        "/bin/sh",
        &[
            "-c",
            "/run/seeddesk-native-git cherry-pick \"$1\"",
            "native-pick",
            &incoming,
        ]
    ));
    let marker = workspace.private_git_directory.join("CHERRY_PICK_HEAD");
    assert!(
        marker.is_file(),
        "native Git must reproduce the read-only cleanup gap"
    );
    let before = git_head(&workspace.path);
    successful_git(&workspace, &["cherry-pick", "--quit"]);
    no_operation(&workspace);
    assert_eq!(git_head(&workspace.path), before);
    let keep = workspace.path.join("target/keep-marker-target");
    write_file(&keep, format!("{incoming}\n"));
    std::os::unix::fs::symlink(&keep, &marker).unwrap();
    let (status, output) = sandbox_git(&workspace, &["cherry-pick", "--quit"]);
    assert_ne!(status, 0, "{output}");
    assert!(fs::symlink_metadata(&marker)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read_to_string(keep).unwrap(), format!("{incoming}\n"));
}

#[test]
fn sandbox_commit_forwards_inherited_descriptors_to_native_hooks() {
    let (_temporary, _repository, workspace) = create_workspace(77);
    write_executable(
        workspace.common_git_directory.join("hooks/pre-commit"),
        0o755,
        "#!/bin/sh\ncat <&3 >target/hook-descriptor\n", // atomic-write: exempt fixture output is read only after the hook and Git exit
    );
    write_file(workspace.path.join("WITH_FD.md"), "inherited\n");
    assert!(run_sandboxed(
        &workspace,
        "/bin/sh",
        &[
            "-c",
            "mkdir -p target; exec 3<WITH_FD.md; git add WITH_FD.md && git commit -m inherited",
        ]
    ));
    assert_eq!(
        fs::read_to_string(workspace.path.join("target/hook-descriptor")).unwrap(),
        "inherited\n"
    );
    no_operation(&workspace);
}

#[test]
fn workspace_asset_worktree_uses_the_same_private_git_completion() {
    seeddesk_test_seal::seal_test!();
    let fixture = super::app_worktrees_tests::AssetRepositoryFixture::new();
    let assets = fixture.add("git-fixture-assets", &[("BASE.md", "base\n")]);
    git_in(&assets.clone, &["config", "user.name", "Fixture"]);
    git_in(
        &assets.clone,
        &["config", "user.email", "fixture@example.invalid"],
    );
    let (_temporary, repository) = test_repository();
    let mut workspace = opened_workspace_chat(&repository, 78);
    let request = workspace.app_worktree_request(&assets).unwrap();
    let app = workspace
        .materialize_app_worktree(&fixture.locations, &assets, &request)
        .unwrap();
    workspace.app_worktrees.push(app.clone());
    commit_file_at(&app.path, "CHAT.md", "chat\n", "chat");
    let source = commit_file_at(&assets.clone, "IMPORT.md", "import\n", "import");
    successful_git(
        &workspace,
        &["-C", app.path.to_str().unwrap(), "cherry-pick", &source],
    );
    assert!(!app.private_git_directory.join("CHERRY_PICK_HEAD").exists());
    assert!(!app.private_git_directory.join("AUTO_MERGE").exists());
    let next = commit_file_at(&assets.clone, "NEXT.md", "next\n", "next");
    successful_git(
        &workspace,
        &[
            "-C",
            app.path.to_str().unwrap(),
            "merge",
            "--no-edit",
            &next,
        ],
    );
    assert!(app.path.join("NEXT.md").is_file());
    assert_eq!(git_head(&assets.clone), next);
}
