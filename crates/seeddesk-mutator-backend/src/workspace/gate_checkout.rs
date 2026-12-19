//! The SeedDesk checkout a chat's gate builds in while the chat has no
//! SeedDesk worktree of its own.
//!
//! A workspace chat may work in asset repositories without ever opening a
//! SeedDesk worktree, or open no worktree at all and only run diagnostics,
//! as a chat that records scenes does. A gate still needs SeedDesk to build
//! and test those repositories' apps against, and it gates them against
//! canonical's committed state, where such a chat's diagnostics run too: the
//! build broker keeps a checkout of canonical's committed
//! `HEAD` beside the chat's workspace, at `<storage>/chat-N-<identity>.gate`,
//! made by the chat's first operation, and moves it to canonical's newest
//! commit as each gate starts. Besides a
//! gate only `make footage-base` moves it, which a chat with accepted work is
//! refused, so between two gates it stands on the commit the last one gated,
//! which is what the chat's offers name as the SeedDesk side of its work.
//!
//! The checkout is the broker's, never the agent's: an agent sees worktree
//! storage read-only, so it reads this checkout and cannot edit it, and the
//! gate builds in it exactly as it builds in a chat's own worktree. It is a
//! linked worktree of the canonical repository, detached at the commit it
//! stands on, attached to its own private Git directory the way every chat
//! worktree is. Archive cleanup removes it with the chat's workspace.

use super::beneath::HeldDirectory;
use super::git::{ChatGit, ChatGitPlaces, TreeWrites, MAX_GIT_TOPOLOGY_FILE_BYTES};
use super::model::{ChatWorkspace, WorkspaceLayout};
use anyhow::{ensure, Context, Result};
use seeddesk_workflow::worktree_storage::removal::make_tree_removable;
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// Opens `path` on `private` in `common` below its holding folder: `.git` must match the
/// host-written pointer, and writes are confined to the checkout and `private`.
fn gate_checkout_git(common: &Path, path: &Path, private: &Path) -> Result<ChatGit> {
    let places = ChatGitPlaces {
        common: common.to_path_buf(),
        private: private.to_path_buf(),
        worktree: path.to_path_buf(),
        branch: String::new(),
        pointer: ChatWorkspace::workspace_pointers(private, path).0,
        lfs: false,
    };
    Ok(ChatGit::new(
        places.open()?.into_tree(),
        TreeWrites::GateCheckout,
    ))
}

const MAX_POINTER_BYTES: u64 = MAX_GIT_TOPOLOGY_FILE_BYTES;

fn read_bounded(mut file: fs::File, name: &str, folder: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_POINTER_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {}", folder.join(name).display()))?;
    Ok(bytes)
}

/// Preserve inode when contents match so sandboxes holding commondir/gitdir by descriptor are not
/// refused across gates.
fn replace_unless_equal(folder: &HeldDirectory, name: &str, contents: &[u8]) -> Result<()> {
    if let Ok(Some(existing)) = folder.open_regular_shared(name, MAX_POINTER_BYTES) {
        if read_bounded(existing, name, folder.path())? == contents {
            return Ok(());
        }
    }
    folder.replace(name, contents)
}

const GATE_CHECKOUT_SUFFIX: &str = ".gate";

impl ChatWorkspace {
    /// Where this chat's gate checkout is, beside its workspace. Only a
    /// workspace chat has one: a chat created before workspaces always has
    /// its SeedDesk worktree.
    pub fn gate_checkout_path(&self) -> Option<PathBuf> {
        if self.layout != WorkspaceLayout::Workspace {
            return None;
        }
        let leaf = self.directory.file_name()?.to_str()?;
        Some(
            self.directory
                .with_file_name(format!("{leaf}{GATE_CHECKOUT_SUFFIX}")),
        )
    }

    /// Where this chat's gates run, without looking at it: its SeedDesk
    /// worktree once it has one, its gate checkout otherwise.
    pub fn gated_checkout_path(&self) -> PathBuf {
        if self.has_worktree() {
            return self.path.clone();
        }
        self.gate_checkout_path()
            .unwrap_or_else(|| self.path.clone())
    }

    /// The commit the gate checkout stands on, or `None` before the chat's
    /// first gate or diagnostic made it.
    pub fn gate_checkout_head(&self) -> Option<String> {
        let view = self.gate_checkout().ok().flatten()?;
        gate_checkout_git(
            &view.common_git_directory,
            &view.path,
            &view.private_git_directory,
        )
        .and_then(|git| git.head_if_born())
        .ok()
        .flatten()
    }

    /// Returns the checkout this chat builds in: its SeedDesk worktree, or else its `gate_checkout`
    /// as left by the last gate or created by the first diagnostic (`None` if neither exists).
    pub fn gated_checkout(&self) -> Result<Option<ChatWorkspace>> {
        if self.has_worktree() {
            return Ok(Some(self.clone()));
        }
        self.gate_checkout()
    }

    /// The gate checkout as a workspace the broker's sandbox and inspection
    /// understand, when it exists and is this chat's.
    pub fn gate_checkout(&self) -> Result<Option<ChatWorkspace>> {
        let Some(path) = self.gate_checkout_path() else {
            return Ok(None);
        };
        if fs::symlink_metadata(path.join(".git")).is_err() {
            return Ok(None);
        }
        let private = Self::reserved_private_git_directory(&self.common_git_directory, &path)?;
        let view = self.gate_checkout_view(path, private)?;
        view.validate_git_topology()?;
        Ok(Some(view))
    }

    /// Make or move the gate checkout so that it stands on `commit` with
    /// nothing in it but that commit's files and the outputs earlier gates
    /// left in ignored directories, and answer it.
    pub fn prepare_gate_checkout(&self, commit: &str) -> Result<ChatWorkspace> {
        ensure!(
            !self.has_worktree(),
            "this chat gates in its own SeedDesk worktree"
        );
        let path = self
            .gate_checkout_path()
            .context("only a workspace chat gates without a SeedDesk worktree")?;
        let private = Self::reserve_private_git_directory(&self.common_git_directory, &path)?;
        let (dot_git, commondir, gitdir) = Self::workspace_pointers(&private, &path);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => ensure!(
                metadata.is_dir() && !metadata.file_type().is_symlink(),
                "this chat's gate checkout {} is not a directory",
                path.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&path)
                    .with_context(|| format!("create the gate checkout {}", path.display()))?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            }
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", path.display()));
            }
        }
        // Sandboxes write both the checkout and its private Git dir, so hold both via
        // `HeldDirectory` and write through the held handles: symlinks at either path must be
        // replaced, never followed.
        let held_private = HeldDirectory::open(&private, "gate checkout Git directory")?;
        let held_checkout = HeldDirectory::open(&path, "gate checkout")?;
        let existing = match held_checkout.entry(".git")? {
            Some(super::beneath::EntryKind::File) => {
                held_checkout.open_regular_shared(".git", MAX_POINTER_BYTES)?
            }
            _ => None,
        };
        if let Some(existing) = existing {
            ensure!(
                read_bounded(existing, ".git", &path)? == dot_git,
                "{} is not this chat's gate checkout",
                path.display()
            );
        }
        for (folder, name, contents) in [
            (&held_private, "commondir", commondir.as_slice()),
            (&held_private, "gitdir", gitdir.as_slice()),
            (&held_private, "HEAD", format!("{commit}\n").as_bytes()),
            (&held_checkout, ".git", dot_git.as_slice()),
        ] {
            replace_unless_equal(folder, name, contents)?;
        }
        drop(held_checkout);
        drop(held_private);
        // The checkout opens below its folder with the pointer just written.
        let git = gate_checkout_git(&self.common_git_directory, &path, &private)?;
        for (command, description) in [
            (
                git.tree().reset(&["--hard", "--quiet"]),
                "check canonical's commit out in the gate checkout",
            ),
            (
                git.tree().clean(&["-d", "--force", "--quiet"]),
                "remove what is not canonical's from the gate checkout",
            ),
        ] {
            let output = git.output(command, description)?;
            ensure!(
                output.status.success(),
                "{description} failed with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        match fs::remove_file(private.join(super::directory::RESERVED_LOCK_FILE)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("unlock the gate checkout"),
        }
        let view = self.gate_checkout_view(path, private)?;
        view.validate_git_topology()?;
        Ok(view)
    }

    fn gate_checkout_view(&self, path: PathBuf, private: PathBuf) -> Result<ChatWorkspace> {
        let (dot_git, commondir, gitdir) = Self::workspace_pointers(&private, &path);
        let head = gate_checkout_git(&self.common_git_directory, &path, &private)?
            .head_if_born()?
            .with_context(|| format!("the gate checkout {} has no commit", path.display()))?;
        let mut view = self.clone();
        view.directory = path.clone();
        view.path = path;
        view.layout = WorkspaceLayout::Worktree;
        view.worktree_open = true;
        view.private_git_directory = private;
        view.worktree_git_pointer = dot_git;
        view.common_directory_pointer = commondir;
        view.worktree_directory_pointer = gitdir;
        view.base_oid = head;
        Ok(view)
    }
}

pub fn gate_checkout_remains(directory: &Path) -> bool {
    let gate_checkout = directory
        .file_name()
        .and_then(|leaf| leaf.to_str())
        .is_some_and(|leaf| {
            fs::symlink_metadata(directory.with_file_name(format!("{leaf}{GATE_CHECKOUT_SUFFIX}")))
                .is_ok()
        });
    // The staging folder worktrees are opened in lies beside it.
    gate_checkout
        || super::directory::opening_folder_path(directory)
            .is_some_and(|path| fs::symlink_metadata(path).is_ok())
}

/// Remove checkout files before running Git so Git never runs in a gate-writable directory.
pub fn remove_gate_checkout(
    common_git_directory: &Path,
    directory: &Path,
    leases: &[&seeddesk_core::lock_diagnostics::HeldFlock],
) -> Result<()> {
    let Some(leaf) = directory.file_name().and_then(|leaf| leaf.to_str()) else {
        return Ok(());
    };
    let name = format!("{leaf}{GATE_CHECKOUT_SUFFIX}");
    let path = directory.with_file_name(&name);
    let private = common_git_directory.join("worktrees").join(&name);
    make_tree_removable(&path)?;
    remove_leftover(&path, "gate checkout")?;
    if fs::symlink_metadata(private.join("gitdir")).is_ok() {
        let repository = seeddesk_agent_git::AgentRepository::open(common_git_directory)?;
        let output = super::git::maintenance_output_with_leases(
            &repository,
            repository.worktree_remove(&[
                "--force",
                path.to_str()
                    .context("the gate checkout's path is not UTF-8")?,
            ]),
            None,
            leases,
            "forget an archived chat's gate checkout",
        )?;
        ensure!(
            output.status.success(),
            "remove the archived gate checkout {} failed with {}: {}",
            path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    remove_leftover(&private, "gate checkout Git directory")
}

/// Remove `leftover`, a folder or anything else at its name, without
/// following a link.
fn remove_leftover(leftover: &Path, label: &str) -> Result<()> {
    match fs::symlink_metadata(leftover) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            fs::remove_dir_all(leftover)
                .with_context(|| format!("remove the archived {label} {}", leftover.display()))
        }
        Ok(_) => fs::remove_file(leftover)
            .with_context(|| format!("remove the archived {label} {}", leftover.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("inspect {}", leftover.display())),
    }
}
