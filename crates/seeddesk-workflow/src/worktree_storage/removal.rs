//! Giving a checkout back to its owner before it is removed.
//!
//! A chat's gate pins every asset repository it reads at one commit, in a
//! read-only snapshot below its checkout's `target/`
//! (`scripts/asset_repository_pins.py`), and nothing inside a directory without
//! write permission can be unlinked. `git worktree remove --force` stops at
//! the first entry it cannot remove, having already deleted part of the
//! checkout — possibly its `.git` link — and its registration either way, and
//! `remove_dir_all` stops the same way, so every remover of a chat's checkout
//! first gives its directories back to their owner.

use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsStr,
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const WORKSPACE_SEEDDESK_WORKTREE: &str = "SeedDesk";

/// Relative paths SeedDesk creates in a chat workspace (instructions, Makefile, sandbox state,
/// Cargo target, remote-run cache); archive deletes only these and worktrees, keeping everything
/// else.
pub const GENERATED_WORKSPACE_ENTRIES: [&str; 5] = [
    "AGENTS.md",
    "Makefile",
    ".sandbox",
    "target",
    // gate-output: archive cleanup only moves this folder away and deletes it
    ".artifacts/remote-runs",
];

/// What the folder that archive cleanup moves an entry into before deleting
/// it adds to the chat directory's name: `<chat directory>.removing`, beside
/// the chat's directory, where no sandbox can write.
const RETIRING_SUFFIX: &str = ".removing";

pub fn retiring_folder_path(directory: &Path) -> Option<PathBuf> {
    let leaf = directory.file_name()?.to_str()?;
    Some(directory.with_file_name(format!("{leaf}{RETIRING_SUFFIX}")))
}

fn owned_real_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            Ok(metadata.file_type().is_dir() && metadata.uid() == unsafe { libc::geteuid() })
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Delete whatever an interrupted cleanup left in the retiring folder beside
/// `directory`, and the folder. Nothing in it is anyone's: only cleanup moves
/// anything there.
pub fn clear_retiring_folder(directory: &Path) -> Result<()> {
    let Some(retiring) = retiring_folder_path(directory) else {
        return Ok(());
    };
    match fs::symlink_metadata(&retiring) {
        Ok(metadata) if metadata.file_type().is_dir() => {
            make_tree_removable(&retiring)?;
            fs::remove_dir_all(&retiring)
                .with_context(|| format!("remove the retiring folder {}", retiring.display()))
        }
        Ok(_) => fs::remove_file(&retiring)
            .with_context(|| format!("remove the retiring folder {}", retiring.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("inspect {}", retiring.display())),
    }
}

/// Renames `relative` into the retiring folder in one step before unlinking without following
/// symlinks, so interrupted cleanup never leaves a partial worktree for Restore; skips non-real-dir
/// parents, prunes emptied parents, and assumes caller holds chat claims.
pub fn retire_workspace_entry(directory: &Path, relative: &Path) -> Result<bool> {
    ensure!(
        owned_real_directory(directory)
            .with_context(|| format!("inspect {}", directory.display()))?,
        "The archived chat's directory {} is not its own real directory and was kept.",
        directory.display()
    );
    let Some(name) = relative.file_name() else {
        bail!("{} names no workspace entry", relative.display());
    };
    let parents = relative
        .parent()
        .into_iter()
        .flat_map(Path::ancestors)
        .filter(|parent| !parent.as_os_str().is_empty())
        .collect::<Vec<_>>();
    for parent in parents.iter().rev() {
        if !owned_real_directory(&directory.join(parent))
            .with_context(|| format!("inspect {}", directory.join(parent).display()))?
        {
            return Ok(false);
        }
    }
    let entry = directory.join(relative);
    match fs::symlink_metadata(&entry) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("inspect {}", entry.display())),
    }
    let retiring = retiring_folder_path(directory)
        .with_context(|| format!("{} has no usable name", directory.display()))?;
    clear_retiring_folder(directory)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&retiring)
        .with_context(|| format!("create the retiring folder {}", retiring.display()))?;
    fs::rename(&entry, retiring.join(name)).with_context(|| {
        format!(
            "move {} out of the archived chat's directory",
            entry.display()
        )
    })?;
    clear_retiring_folder(directory)?;
    // `parents` runs from the deepest folder up.
    for parent in parents {
        match fs::remove_dir(directory.join(parent)) {
            Ok(()) => {}
            Err(error) if directory_not_empty(&error) => break,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("remove {}", directory.join(parent).display()))
            }
        }
    }
    Ok(true)
}

fn directory_not_empty(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST))
}

pub fn remove_workspace_directory_if_empty(directory: &Path) -> Result<bool> {
    match fs::remove_dir(directory) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) if directory_not_empty(&error) => Ok(false),
        Err(error) => Err(error).with_context(|| format!("remove {}", directory.display())),
    }
}

/// Reports true for SeedDesk worktrees, generated entries, or retiring residue (ignoring user/agent
/// files and asset-repo worktrees tracked via clones); uninspectable paths or non-real dirs count
/// as present so cleanup retries.
pub fn workspace_holds_reclaimable_entries(directory: &Path) -> bool {
    let present = |path: &Path| !matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound);
    if retiring_folder_path(directory).is_some_and(|retiring| present(&retiring)) {
        return true;
    }
    match fs::symlink_metadata(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Ok(metadata) if metadata.file_type().is_dir() => {}
        _ => return true,
    }
    std::iter::once(WORKSPACE_SEEDDESK_WORKTREE)
        .chain(GENERATED_WORKSPACE_ENTRIES)
        .any(|relative| present(&directory.join(relative)))
}

/// Checks immediate entries of `directory` for non-SeedDesk files; treats a missing directory as
/// empty and an unreadable directory as non-empty.
pub fn workspace_holds_other_entries(directory: &Path) -> bool {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let generated = |name: &OsStr| {
        name == OsStr::new(WORKSPACE_SEEDDESK_WORKTREE)
            || GENERATED_WORKSPACE_ENTRIES.iter().any(|relative| {
                Path::new(relative)
                    .components()
                    .next()
                    .is_some_and(|first| first.as_os_str() == name)
            })
    };
    for entry in entries {
        match entry {
            Ok(entry) if generated(&entry.file_name()) => {}
            _ => return true,
        }
    }
    false
}

/// Validates a Git checkout via `seeddesk_agent_git::AgentTree::open` without trusting registration
/// or asking Git its repo: a `.git` pointing elsewhere keeps it, missing/mismatched private dir or
/// `None` from `run` marks interrupted-removal residue, and only the branch is queried.
pub fn validate_checkout_identity(
    checkout: &Path,
    common_directory: &Path,
    branch: &str,
    mut run: impl FnMut(seeddesk_agent_git::GitCommand) -> Result<Option<String>>,
) -> Result<bool> {
    let metadata = match fs::symlink_metadata(checkout) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("inspect archived chat checkout"),
    };
    ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == unsafe { libc::geteuid() }
            && fs::canonicalize(checkout)? == checkout,
        "The archived chat's SeedDesk checkout is not its owned real directory and was kept."
    );
    if fs::symlink_metadata(checkout.join(".git")).is_err() {
        return Ok(false);
    }
    let Ok(pointer) =
        seeddesk_agent_git::read_git_topology_file(&checkout.join(".git"), "worktree Git pointer")
    else {
        return Ok(false);
    };
    let repository = seeddesk_agent_git::AgentRepository::open(common_directory)?;
    let mut ours = b"gitdir: ".to_vec();
    ours.extend_from_slice(repository.path().as_os_str().as_encoded_bytes());
    ours.extend_from_slice(b"/worktrees/");
    ensure!(
        pointer.starts_with(&ours),
        "The archived chat's SeedDesk checkout belongs to another repository and was kept."
    );
    let Ok(tree) = seeddesk_agent_git::AgentTree::open(
        &repository,
        seeddesk_agent_git::Place::Path(checkout),
        seeddesk_agent_git::Leaf::BackPointer,
    ) else {
        return Ok(false);
    };
    let actual = run(tree.symbolic_ref(&["--quiet", "--short", "HEAD"])?)?;
    ensure!(actual.as_deref().map(str::trim) == Some(branch),
        "The archived chat's SeedDesk checkout is on another branch or has a detached HEAD and was kept.");
    Ok(true)
}

/// Adds owner `rwx` on user-owned dirs under `root` so removal can unlink files (whose modes stay
/// unchanged); never follows symlinks, skips foreign-owned dirs for removal to report, and ignores
/// missing `root`.
pub fn make_tree_removable(root: &Path) -> Result<()> {
    let effective_uid = unsafe { libc::geteuid() };
    // An explicit stack, because a legal tree can be deeper than a thread's.
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let metadata = match fs::symlink_metadata(&directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", directory.display()))
            }
        };
        if !metadata.is_dir() || metadata.uid() != effective_uid {
            continue;
        }
        let mode = metadata.mode() & 0o7777;
        if mode & 0o700 != 0o700 {
            // Only a directory this user owns changes, so a path replaced
            // since its inspection names nothing this user's own processes
            // could not have changed themselves.
            fs::set_permissions(&directory, fs::Permissions::from_mode(mode | 0o700))
                .with_context(|| format!("give {} write permission", directory.display()))?;
        }
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("list {}", directory.display()))
            }
        };
        for entry in entries {
            let entry = entry.with_context(|| format!("list {}", directory.display()))?;
            if entry
                .file_type()
                .with_context(|| format!("inspect {}", entry.path().display()))?
                .is_dir()
            {
                directories.push(entry.path());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    /// A read-only snapshot like the gate's, below a checkout's `target/`,
    /// can be removed once the tree is given back, and nothing a link in it
    /// points to changes.
    #[test]
    fn a_tree_with_read_only_directories_becomes_removable_without_following_links() {
        let temporary = tempfile::tempdir().unwrap();
        let checkout = temporary.path().join("SeedDesk");
        let snapshot = checkout.join("target/app-repository-snapshots/apps/0123abcd");
        fs::create_dir_all(snapshot.join("app/src")).unwrap();
        seeddesk_atomic_file::write(snapshot.join("app/src/main.rs"), "fn main() {}\n").unwrap();
        seeddesk_atomic_file::write(snapshot.join("Cargo.toml"), "[workspace]\n").unwrap();
        let unreadable = snapshot.join("app/unreadable");
        fs::create_dir(&unreadable).unwrap();
        seeddesk_atomic_file::write(unreadable.join("kept"), "kept\n").unwrap();
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, snapshot.join("app/link")).unwrap();
        for (path, mode) in [
            (snapshot.join("app/src/main.rs"), 0o444),
            (snapshot.join("Cargo.toml"), 0o444),
            (unreadable.clone(), 0o000),
            (snapshot.join("app/src"), 0o555),
            (snapshot.join("app"), 0o555),
            (snapshot.clone(), 0o555),
            (outside.clone(), 0o555),
        ] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }

        make_tree_removable(&checkout).unwrap();

        assert_eq!(mode(&snapshot), 0o755);
        assert_eq!(mode(&snapshot.join("app/src")), 0o755);
        assert_eq!(mode(&unreadable), 0o700);
        assert_eq!(
            mode(&snapshot.join("Cargo.toml")),
            0o444,
            "files keep theirs"
        );
        assert_eq!(mode(&outside), 0o555, "a link is never followed");
        fs::remove_dir_all(&checkout).unwrap();
        assert!(!checkout.exists());
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, contents).unwrap();
    }

    fn retire_generated(directory: &Path) {
        for relative in GENERATED_WORKSPACE_ENTRIES {
            retire_workspace_entry(directory, Path::new(relative)).unwrap();
        }
    }

    #[test]
    fn retiring_generated_entries_keeps_everything_else_and_follows_no_link() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("chat-3-abc");
        let outside = temporary.path().join("outside");
        write(&outside.join("kept.txt"), "outside\n");
        write(&directory.join("AGENTS.md"), "generated\n");
        write(&directory.join(".sandbox/cargo/credentials"), "state\n");
        write(&directory.join("target/debug/app"), "binary\n");
        let read_only = directory.join("target/debug/snapshot");
        write(&read_only.join("Cargo.toml"), "[package]\n");
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();
        write(
            &directory.join(".artifacts/remote-runs/run/output.log"),
            "log\n",
        );
        write(&directory.join(".artifacts/evidence.json"), "{}\n");
        std::os::unix::fs::symlink(outside.join("kept.txt"), directory.join("Makefile")).unwrap();
        write(&directory.join("notes.md"), "mine\n");
        write(&directory.join("videos/raw/take.mp4"), "frames\n");
        std::os::unix::fs::symlink(&outside, directory.join("elsewhere")).unwrap();

        retire_generated(&directory);

        let mut left = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(left, [".artifacts", "elsewhere", "notes.md", "videos"]);
        assert_eq!(
            fs::read_dir(directory.join(".artifacts"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>(),
            ["evidence.json"],
            "the agent's own evidence stays"
        );
        assert_eq!(
            fs::read_to_string(directory.join("videos/raw/take.mp4")).unwrap(),
            "frames\n"
        );
        assert_eq!(
            fs::read_to_string(outside.join("kept.txt")).unwrap(),
            "outside\n",
            "a link is removed as a link"
        );
        assert!(!retiring_folder_path(&directory).unwrap().exists());
        assert!(!workspace_holds_reclaimable_entries(&directory));
        assert!(workspace_holds_other_entries(&directory));
        assert!(!remove_workspace_directory_if_empty(&directory).unwrap());
        assert!(directory.join("notes.md").is_file());
    }

    #[test]
    fn an_emptied_workspace_goes_and_an_entry_below_a_link_is_not_ours() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("chat-4-abc");
        write(&directory.join("AGENTS.md"), "generated\n");
        write(
            &directory.join(".artifacts/remote-runs/run/output.log"),
            "log\n",
        );
        assert!(workspace_holds_reclaimable_entries(&directory));
        assert!(!workspace_holds_other_entries(&directory));

        retire_generated(&directory);
        assert!(remove_workspace_directory_if_empty(&directory).unwrap());
        assert!(!directory.exists());
        assert!(!workspace_holds_reclaimable_entries(&directory));
        assert!(!workspace_holds_other_entries(&directory));

        let linked = temporary.path().join("chat-5-abc");
        let outside = temporary.path().join("outside");
        write(&outside.join("remote-runs/kept"), "kept\n");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(&outside, linked.join(".artifacts")).unwrap();
        assert!(!retire_workspace_entry(&linked, Path::new(".artifacts/remote-runs")).unwrap());
        assert!(outside.join("remote-runs/kept").is_file());
    }

    #[test]
    fn what_an_interrupted_cleanup_left_is_deleted_by_the_next() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("chat-6-abc");
        write(&directory.join("notes.md"), "mine\n");
        let retiring = retiring_folder_path(&directory).unwrap();
        assert_eq!(retiring, temporary.path().join("chat-6-abc.removing"));
        write(&retiring.join("SeedDesk/half/removed.rs"), "fn main() {}\n");
        fs::set_permissions(
            retiring.join("SeedDesk/half"),
            fs::Permissions::from_mode(0o555),
        )
        .unwrap();
        assert!(workspace_holds_reclaimable_entries(&directory));

        clear_retiring_folder(&directory).unwrap();

        assert!(!retiring.exists());
        assert!(!workspace_holds_reclaimable_entries(&directory));
        assert!(directory.join("notes.md").is_file());
    }

    #[test]
    fn a_missing_tree_or_a_link_to_one_is_nothing_to_do() {
        let temporary = tempfile::tempdir().unwrap();
        make_tree_removable(&temporary.path().join("gone")).unwrap();
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o555)).unwrap();
        let link = temporary.path().join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        make_tree_removable(&link).unwrap();

        assert_eq!(mode(&outside), 0o555);
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
    }
}
