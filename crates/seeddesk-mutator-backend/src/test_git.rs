//! Shared hermetic Git test helpers for `seeddesk-mutator-backend` unit tests.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn hermetic_git() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
    command
}

#[track_caller]
pub(crate) fn git_in(directory: &Path, arguments: &[&str]) -> String {
    let output = hermetic_git()
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[track_caller]
pub(crate) fn git_dir_with_input(
    git_dir: &Path,
    arguments: &[&str],
    input: Option<&str>,
) -> String {
    let mut child = hermetic_git()
        .arg("--git-dir")
        .arg(git_dir)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    if let Some(input) = input {
        stdin.write_all(input.as_bytes()).unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[track_caller]
pub(crate) fn init_bare_repo(path: &Path, branch: &str) -> String {
    let output = hermetic_git()
        .args(["init", "--quiet", "--bare"])
        .arg(format!("--initial-branch={branch}"))
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git init --bare failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    format!("file://{}", path.display())
}

#[track_caller]
pub(crate) fn write_repo_file(directory: &Path, relative: &str, content: impl AsRef<[u8]>) {
    let target = directory.join(relative);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&target, content.as_ref()).unwrap();
}

#[track_caller]
pub(crate) fn commit_all(directory: &Path, message: &str) -> String {
    git_in(directory, &["add", "--all"]);
    git_in(
        directory,
        &["commit", "--quiet", "--allow-empty", "-m", message],
    );
    git_head(directory)
}

#[track_caller]
pub(crate) fn commit_files(directory: &Path, files: &[(&str, &str)]) -> String {
    if !directory.join(".git").exists() {
        fs::create_dir_all(directory).unwrap();
        git_in(directory, &["init", "--quiet", "--initial-branch=main"]);
    }
    for (path, content) in files {
        write_repo_file(directory, path, content.as_bytes());
    }
    commit_all(directory, "change")
}

#[track_caller]
pub(crate) fn commit_empty(directory: &Path, message: &str) -> String {
    if !directory.join(".git").exists() {
        fs::create_dir_all(directory).unwrap();
        git_in(directory, &["init", "--quiet", "--initial-branch=main"]);
    }
    git_in(
        directory,
        &["commit", "--quiet", "--allow-empty", "-m", message],
    );
    git_head(directory)
}

#[track_caller]
pub(crate) fn git_head(directory: &Path) -> String {
    git_in(directory, &["rev-parse", "HEAD"])
}

#[track_caller]
pub(crate) fn git_succeeds(directory: &Path, arguments: &[&str]) -> bool {
    hermetic_git()
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .output()
        .unwrap()
        .status
        .success()
}

#[track_caller]
pub(crate) fn git_symbolic_head(directory: &Path) -> Option<String> {
    let output = hermetic_git()
        .arg("-C")
        .arg(directory)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap().trim().to_owned())
}

#[track_caller]
pub(crate) fn git_branch_exists(directory: &Path, branch: &str) -> bool {
    git_succeeds(
        directory,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
}

#[track_caller]
pub(crate) fn git_has_ref(directory: &Path, reference: &str) -> bool {
    git_succeeds(directory, &["rev-parse", "--verify", "--quiet", reference])
}

#[track_caller]
pub(crate) fn git_path(directory: &Path, name: &str) -> PathBuf {
    PathBuf::from(git_in(
        directory,
        &["rev-parse", "--path-format=absolute", "--git-path", name],
    ))
}

#[track_caller]
pub(crate) fn git_dir_abs(directory: &Path) -> PathBuf {
    PathBuf::from(git_in(directory, &["rev-parse", "--absolute-git-dir"]))
}

#[track_caller]
pub(crate) fn commit_file_at(
    directory: &Path,
    relative: &str,
    content: impl AsRef<[u8]>,
    message: &str,
) -> String {
    write_repo_file(directory, relative, content);
    git_in(directory, &["add", "--", relative]);
    git_in(directory, &["commit", "--quiet", "-m", message]);
    git_head(directory)
}

#[track_caller]
pub(crate) fn commit_files_with_message(
    directory: &Path,
    files: &[(&str, &str)],
    message: &str,
) -> String {
    for (path, content) in files {
        write_repo_file(directory, path, content.as_bytes());
        git_in(directory, &["add", "--", path]);
    }
    git_in(directory, &["commit", "--quiet", "-m", message]);
    git_head(directory)
}

#[track_caller]
pub(crate) fn merge_side_branch(
    directory: &Path,
    side_branch: &str,
    from: Option<&str>,
    return_branch: &str,
    files: &[(&str, &str)],
    side_message: &str,
    merge_message: &str,
) -> String {
    match from {
        Some(start) => git_in(directory, &["checkout", "-q", "-b", side_branch, start]),
        None => git_in(directory, &["checkout", "-q", "-b", side_branch]),
    };
    let side_tip = commit_files_with_message(directory, files, side_message);
    git_in(directory, &["checkout", "-q", return_branch]);
    git_in(
        directory,
        &["merge", "-q", "--no-ff", "-m", merge_message, side_branch],
    );
    side_tip
}
