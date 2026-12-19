//! Arms a nested repo at staged gitlink `nested` with `core.fsmonitor`, a clean filter via
//! `.gitattributes`, and `.gitmodules` (`ignore = none`) to catch any way Git starts configured
//! programs. File mtimes are pinned so Git's stat cache never depends on the clock.

use crate::{AgentRepository, AgentTree, GitCommand, Leaf, Place};
use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, SystemTime},
};

pub struct Fixture {
    _directory: tempfile::TempDir,
    pub root: PathBuf,
    pub common: PathBuf,
    pub chat_folder: PathBuf,
    pub worktree: PathBuf,
    /// The worktree's `.git`, as it was written when the worktree was made.
    pub pointer: Vec<u8>,
    pub outside: PathBuf,
    pub head: String,
    /// A commit on the branch `side`, which a merge into the worktree makes a
    /// real merge commit with.
    pub side: String,
    markers: PathBuf,
}

fn fixed_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

pub fn setup_git(directory: &Path, arguments: &[&str]) -> String {
    let mut command = Command::new(crate::GIT_PATH);
    crate::remove_git_environment(&mut command);
    let output = command
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(arguments)
        .output()
        .expect("run the fixture's Git");
    assert!(
        output.status.success(),
        "git {arguments:?} in {} failed: {}",
        directory.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

pub fn write(path: &Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    seeddesk_atomic_file::write(path, contents).unwrap();
    set_fixed_time(path);
}

pub fn set_fixed_time(path: &Path) {
    fs::File::open(path)
        .unwrap()
        .set_modified(fixed_time())
        .unwrap();
}

fn executable(path: &Path, script: &str) {
    write(path, script.as_bytes());
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Fixture {
    pub fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        let markers = root.join("markers");
        fs::create_dir(&markers).unwrap();
        let fsmonitor = root.join("marker-fsmonitor");
        executable(
            &fsmonitor,
            &format!(
                "#!/bin/sh\n: > '{}/fsmonitor-'\"$$\"\nexit 1\n",
                markers.display()
            ),
        );
        let filter = root.join("marker-filter");
        executable(
            &filter,
            &format!(
                "#!/bin/sh\n: > '{}/filter-'\"$$\"\nexec cat\n",
                markers.display()
            ),
        );
        let outside = root.join("outside");
        write(&outside.join("secret.txt"), b"outside content\n");

        let repository = root.join("repository");
        fs::create_dir(&repository).unwrap();
        setup_git(&repository, &["init", "--quiet"]);
        // The commit identity of a merge into the worktree, which the
        // repository's own configuration still gives.
        setup_git(&repository, &["config", "user.name", "Fixture"]);
        setup_git(
            &repository,
            &["config", "user.email", "fixture@example.invalid"],
        );
        write(&repository.join("file.txt"), b"one\n");
        write(&repository.join("shared.txt"), b"base\n");
        setup_git(&repository, &["add", "file.txt", "shared.txt"]);
        setup_git(&repository, &["commit", "--quiet", "-m", "base"]);
        let base = setup_git(&repository, &["rev-parse", "HEAD"]);
        setup_git(&repository, &["branch", "side", &base]);
        setup_git(&repository, &["branch", "chat", &base]);

        let chat_folder = root.join("chats/chat-1");
        fs::create_dir_all(&chat_folder).unwrap();
        let worktree = chat_folder.join("work");
        setup_git(
            &repository,
            &[
                "worktree",
                "add",
                "--quiet",
                worktree.to_str().unwrap(),
                "chat",
            ],
        );

        let nested = worktree.join("nested");
        fs::create_dir(&nested).unwrap();
        setup_git(&nested, &["init", "--quiet"]);
        write(&nested.join("inner.txt"), b"inner\n");
        write(&nested.join(".gitattributes"), b"* filter=marker\n");
        setup_git(&nested, &["add", "inner.txt", ".gitattributes"]);
        setup_git(&nested, &["commit", "--quiet", "-m", "inner"]);
        let inner = setup_git(&nested, &["rev-parse", "HEAD"]);
        setup_git(
            &nested,
            &["config", "core.fsmonitor", fsmonitor.to_str().unwrap()],
        );
        setup_git(
            &nested,
            &["config", "filter.marker.clean", filter.to_str().unwrap()],
        );
        setup_git(&nested, &["config", "filter.marker.required", "true"]);
        // An uncommitted change of the same size with another time, which
        // Git hashes, through the filter, to compare.
        write(&nested.join("inner.txt"), b"INNER\n");
        fs::File::open(nested.join("inner.txt"))
            .unwrap()
            .set_modified(fixed_time() + Duration::from_secs(60))
            .unwrap();

        write(
            &worktree.join(".gitmodules"),
            b"[submodule \"nested\"]\n\tpath = nested\n\turl = ./nested\n\tignore = none\n",
        );
        setup_git(&worktree, &["add", ".gitmodules"]);
        setup_git(
            &worktree,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{inner},nested"),
            ],
        );
        write(&worktree.join("file.txt"), b"two\n");
        setup_git(&worktree, &["add", "file.txt"]);
        setup_git(&worktree, &["commit", "--quiet", "-m", "chat work"]);
        let head = setup_git(&worktree, &["rev-parse", "HEAD"]);

        let side_tree = root.join("side");
        setup_git(
            &repository,
            &[
                "worktree",
                "add",
                "--quiet",
                side_tree.to_str().unwrap(),
                "side",
            ],
        );
        write(&side_tree.join("shared.txt"), b"side\n");
        setup_git(&side_tree, &["commit", "--quiet", "-am", "side work"]);
        let side = setup_git(&side_tree, &["rev-parse", "HEAD"]);

        let pointer = fs::read(worktree.join(".git")).unwrap();
        // Every file the worktree's index records carries the time it
        // recorded, so only the nested repository could look changed.
        for file in ["file.txt", ".gitmodules"] {
            set_fixed_time(&worktree.join(file));
        }
        setup_git(&worktree, &["update-index", "--refresh", "-q"]);
        Self {
            _directory: directory,
            common: repository.join(".git"),
            root,
            chat_folder,
            worktree,
            pointer,
            outside,
            head,
            side,
            markers,
        }
    }

    pub fn repository(&self) -> AgentRepository {
        AgentRepository::open(&self.common).unwrap()
    }

    pub fn tree(&self) -> AgentTree {
        self.open_tree().unwrap()
    }

    pub fn open_tree(&self) -> crate::Result<AgentTree> {
        let folder = fs::File::open(&self.chat_folder).unwrap();
        AgentTree::open(
            &self.repository(),
            Place::Below {
                folder: std::os::fd::AsFd::as_fd(&folder),
                folder_path: &self.chat_folder,
                name: OsStr::new("work"),
            },
            Leaf::Recorded(&self.pointer),
        )
    }

    pub fn marker_runs(&self) -> usize {
        fs::read_dir(&self.markers).unwrap().count()
    }

    pub fn assert_no_marker(&self, what: &str) {
        let ran = fs::read_dir(&self.markers)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(
            ran.is_empty(),
            "{what} started a program the repository named: {ran:?}"
        );
    }
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

pub fn run(command: GitCommand) -> Output {
    command.into_command().output().expect("start Git")
}
