//! What an archived chat leaves in the clones, and retiring it.
//!
//! A workspace chat opens a worktree in a repository's clone at
//! `<workspace>/<name>/`, on its own branch, and holds the clone while it
//! does. Its agent's sandbox also reserves a private Git directory in every
//! clone, `<clone>/.git/worktrees/<workspace leaf>`, for a worktree the chat
//! may open later. Once the chat is archived all of it goes: every private
//! Git directory and every hold, so a repository the person removed can be
//! retired. Removing the chat's private Git directory is what makes the clone
//! forget its worktree, as `git worktree prune` would; the caller removes the
//! worktree's files first ([`registered_chat_worktrees`]) and keeps the rest
//! of the chat's directory. Git is never handed a path in the chat's
//! directory, because the chat's own agent can write it. The chat's branches stay in the clones, as its SeedDesk
//! branch stays in SeedDesk's repository.
//!
//! The Mutator window and the merge manager both remove archived chats'
//! workspaces, whichever reaches one first, under the chat's own lifecycle
//! claims, so both retire what the chat kept here through these two calls and
//! the two are one idempotent operation.

use crate::holds::{self, HoldKind};
use crate::locations::Locations;
use crate::name::RepositoryName;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub fn private_git_directory(clone: &Path, workspace: &Path) -> Option<PathBuf> {
    let leaf = workspace.file_name()?;
    Some(clone.join(".git").join("worktrees").join(leaf))
}

/// Every clone in the store, by name, whatever the configuration lists now: a
/// chat keeps what it opened in a repository the person removed since.
fn clones(locations: &Locations) -> io::Result<Vec<(RepositoryName, PathBuf)>> {
    let entries = match fs::read_dir(locations.store()) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut clones = Vec::new();
    for entry in entries {
        let entry = entry?;
        // The store's own entries start with a dot, which no name does.
        let Some(name) = entry
            .file_name()
            .to_str()
            .and_then(|name| RepositoryName::parse(name).ok())
        else {
            continue;
        };
        let clone = locations.clone_directory(&name);
        clones.push((name, clone));
    }
    clones.sort();
    Ok(clones)
}

/// Whether chat `identity` holds the clone of `name` for its worktree. Probes only the single hold
/// path (no directory listing) because a clone may carry tens of thousands of holds and this runs
/// for every archived chat listed in a window.
fn holds_for(locations: &Locations, name: &RepositoryName, identity: &str) -> io::Result<bool> {
    if !holds::valid_holder(identity) {
        // Nothing can hold a clone under a name no holder can have.
        return Ok(false);
    }
    holds::has_hold(locations, name, HoldKind::ChatWorktree, identity)
}

/// Whether archived chat `identity` may still have a reservation or hold in any clone when its
/// workspace is already gone. Returns `true` on read errors so cleanup does not prematurely assume
/// nothing remains to retire.
pub fn archived_chat_may_remain(locations: &Locations, identity: &str, workspace: &Path) -> bool {
    let clones = match clones(locations) {
        Ok(clones) => clones,
        Err(_) => return true,
    };
    clones.iter().any(|(name, clone)| {
        private_git_directory(clone, workspace)
            .is_some_and(|private| fs::symlink_metadata(private).is_ok())
            || holds_for(locations, name, identity).unwrap_or(true)
    })
}

/// The most a private Git directory's `gitdir` can honestly hold: one path.
const MAX_GITDIR_BYTES: u64 = 4096;

/// List repositories whose clone's private `gitdir` names `<workspace>/<name>/.git` (unopened
/// reservations register none, and nothing inside `workspace` is read). Archive cleanup removes
/// these folders before [`retire_archived_chat`] unregisters them so unrelated folders of the same
/// name stay untouched.
pub fn registered_chat_worktrees(
    locations: &Locations,
    workspace: &Path,
) -> io::Result<Vec<RepositoryName>> {
    use std::io::Read;
    use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
    let mut registered = Vec::new();
    for (name, clone) in clones(locations)? {
        let Some(private) = private_git_directory(&clone, workspace) else {
            continue;
        };
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(private.join("gitdir"))
        {
            Ok(file) => file,
            // A link where `gitdir` belongs registers nothing.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) || error.raw_os_error() == Some(libc::ELOOP) =>
            {
                continue
            }
            Err(error) => return Err(error),
        };
        if !file.metadata()?.is_file() {
            continue;
        }
        let mut contents = Vec::new();
        file.take(MAX_GITDIR_BYTES + 1).read_to_end(&mut contents)?;
        let expected = workspace.join(name.as_str()).join(".git");
        if contents.strip_suffix(b"\n").unwrap_or(&contents) == expected.as_os_str().as_bytes() {
            registered.push(name);
        }
    }
    Ok(registered)
}

#[derive(Debug)]
pub struct RetirementFailure {
    pub repository: RepositoryName,
    pub error: io::Error,
}

/// Never pass a chat-directory path to Git because the agent controls it and Git resolves symlinks
/// before selecting a worktree.
pub fn retire_archived_chat(
    locations: &Locations,
    identity: &str,
    workspace: &Path,
) -> io::Result<Vec<RetirementFailure>> {
    let mut failures = Vec::new();
    for (name, clone) in clones(locations)? {
        let cloned = fs::symlink_metadata(clone.join(".git"))
            .is_ok_and(|metadata| metadata.file_type().is_dir());
        if cloned {
            if let Err(error) = retire_in(&clone, workspace) {
                failures.push(RetirementFailure {
                    repository: name.clone(),
                    error,
                });
            }
        }
        holds::release(locations, &name, HoldKind::ChatWorktree, identity)?;
    }
    Ok(failures)
}

/// Remove the chat's private Git directory in `clone`. The agent cannot
/// replace that entry, since its sandbox binds the directory itself at its
/// own path and the clone around it read-only; what it wrote inside, links
/// included, is removed without following them.
fn retire_in(clone: &Path, workspace: &Path) -> io::Result<()> {
    let Some(private) = private_git_directory(clone, workspace) else {
        return Ok(());
    };
    let metadata = match fs::symlink_metadata(&private) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !metadata.file_type().is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a real directory, so it is left as it is",
            private.display()
        )));
    }
    // A worktree's own administration, a kept reservation, or what a worktree
    // removed some other way left behind: in every case the clone forgets the
    // worktree once this directory is gone.
    match fs::remove_dir_all(&private) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::holds::{Binding, HoldOutcome};

    fn name(text: &str) -> RepositoryName {
        RepositoryName::parse(text).unwrap()
    }

    /// A store with two clones, `opened` holding the chat's worktree
    /// directory and hold and `reserved` only its reservation, and a third
    /// clone the chat never touched.
    struct Store {
        directory: tempfile::TempDir,
        locations: Locations,
        workspace: PathBuf,
    }

    impl Store {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let locations = Locations::under_home(directory.path());
            let workspace = directory.path().join("storage/chat-7-abc");
            for repository in ["opened", "reserved", "untouched"] {
                fs::create_dir_all(locations.clone_directory(&name(repository)).join(".git"))
                    .unwrap();
            }
            for repository in ["opened", "reserved"] {
                let clone = locations.clone_directory(&name(repository));
                fs::create_dir_all(private_git_directory(&clone, &workspace).unwrap()).unwrap();
            }
            let opened = locations.clone_directory(&name("opened"));
            let private = private_git_directory(&opened, &workspace).unwrap();
            seeddesk_atomic_file::write(private.join("gitdir"), "worktree").unwrap();
            fs::create_dir_all(workspace.join("opened")).unwrap();
            seeddesk_atomic_file::write(workspace.join("opened/.git"), "gitdir: elsewhere")
                .unwrap();
            assert_eq!(
                holds::hold(
                    &locations,
                    &name("opened"),
                    HoldKind::ChatWorktree,
                    "abc",
                    Binding::Durable,
                    1,
                )
                .unwrap(),
                HoldOutcome::Held
            );
            Self {
                directory,
                locations,
                workspace,
            }
        }
    }

    #[test]
    fn an_archived_chat_leaves_no_worktree_reservation_or_hold_in_any_clone() {
        let store = Store::new();
        assert!(archived_chat_may_remain(
            &store.locations,
            "abc",
            &store.workspace
        ));
        let failures = retire_archived_chat(&store.locations, "abc", &store.workspace).unwrap();
        assert!(failures.is_empty(), "{failures:?}");
        for repository in ["opened", "reserved", "untouched"] {
            let clone = store.locations.clone_directory(&name(repository));
            assert!(!private_git_directory(&clone, &store.workspace)
                .unwrap()
                .exists());
            assert!(holds::holds(&store.locations, &name(repository))
                .unwrap()
                .is_empty());
        }
        assert!(!archived_chat_may_remain(
            &store.locations,
            "abc",
            &store.workspace
        ));
        assert!(store.directory.path().join("storage").exists());
    }

    /// Only a clone whose private Git directory names the chat's folder of
    /// the repository's name as its worktree registers that folder; a
    /// reservation, a `gitdir` naming somewhere else, and a link do not.
    #[test]
    fn only_a_folder_its_clone_registers_is_the_chats_worktree() {
        let store = Store::new();
        assert!(
            registered_chat_worktrees(&store.locations, &store.workspace)
                .unwrap()
                .is_empty()
        );
        let opened = store.locations.clone_directory(&name("opened"));
        let private = private_git_directory(&opened, &store.workspace).unwrap();
        seeddesk_atomic_file::write(
            private.join("gitdir"),
            format!("{}\n", store.workspace.join("opened/.git").display()),
        )
        .unwrap();
        let reserved = store.locations.clone_directory(&name("reserved"));
        let elsewhere = private_git_directory(&reserved, &store.workspace).unwrap();
        std::os::unix::fs::symlink(private.join("gitdir"), elsewhere.join("gitdir")).unwrap();
        assert_eq!(
            registered_chat_worktrees(&store.locations, &store.workspace).unwrap(),
            [name("opened")]
        );
    }

    #[test]
    fn a_private_git_directory_that_is_a_link_is_reported_and_its_hold_still_released() {
        let store = Store::new();
        let opened = store.locations.clone_directory(&name("opened"));
        let private = private_git_directory(&opened, &store.workspace).unwrap();
        let outside = store.directory.path().join("outside");
        fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(outside.join("kept"), "kept").unwrap();
        fs::remove_dir_all(&private).unwrap();
        std::os::unix::fs::symlink(&outside, &private).unwrap();
        let failures = retire_archived_chat(&store.locations, "abc", &store.workspace).unwrap();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(failures[0].repository, name("opened"));
        assert_eq!(fs::read_to_string(outside.join("kept")).unwrap(), "kept");
        let reserved = store.locations.clone_directory(&name("reserved"));
        assert!(!private_git_directory(&reserved, &store.workspace)
            .unwrap()
            .exists());
        for repository in ["opened", "reserved", "untouched"] {
            assert!(holds::holds(&store.locations, &name(repository))
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn a_chat_whose_workspace_is_already_gone_is_retired_quietly() {
        let store = Store::new();
        fs::remove_dir_all(&store.workspace).unwrap();
        let opened = store.locations.clone_directory(&name("opened"));
        assert!(private_git_directory(&opened, &store.workspace)
            .unwrap()
            .join("gitdir")
            .exists());
        let failures = retire_archived_chat(&store.locations, "abc", &store.workspace).unwrap();
        assert!(failures.is_empty(), "{failures:?}");
        for repository in ["opened", "reserved", "untouched"] {
            let clone = store.locations.clone_directory(&name(repository));
            assert!(
                fs::symlink_metadata(private_git_directory(&clone, &store.workspace).unwrap())
                    .is_err()
            );
            assert!(holds::holds(&store.locations, &name(repository))
                .unwrap()
                .is_empty());
        }
        assert!(!archived_chat_may_remain(
            &store.locations,
            "abc",
            &store.workspace
        ));
    }

    #[test]
    fn an_archived_chats_hold_is_found_by_its_own_path_among_thousands_of_others() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(directory.path());
        let workspace = directory.path().join("storage/chat-9-abc");
        let repository = name("busy");
        fs::create_dir_all(locations.clone_directory(&repository).join(".git")).unwrap();
        let held = locations.holds_directory(&repository);
        fs::create_dir_all(&held).unwrap();
        for index in 0..5_000 {
            seeddesk_atomic_file::write(
                held.join(format!("gate.canonical-check-{index}.json")),
                "not a record this or any version can read",
            )
            .unwrap();
        }
        fs::create_dir(held.join("gate.not-even-a-file.json")).unwrap();
        assert!(!archived_chat_may_remain(&locations, "abc", &workspace));
        holds::hold(
            &locations,
            &repository,
            HoldKind::ChatWorktree,
            "abc",
            Binding::Durable,
            1,
        )
        .unwrap();
        // With the holds no longer listable, only a look at one record's own
        // path can still answer.
        let listable = fs::metadata(&held).unwrap().permissions();
        fs::set_permissions(&held, fs::Permissions::from_mode(0o300)).unwrap();
        let found = holds_for(&locations, &repository, "abc");
        let other = holds_for(&locations, &repository, "other");
        let invalid = holds_for(&locations, &repository, "a/b");
        let remains = archived_chat_may_remain(&locations, "abc", &workspace);
        fs::set_permissions(&held, listable).unwrap();
        assert!(found.unwrap());
        assert!(!other.unwrap());
        assert!(!invalid.unwrap());
        assert!(remains);
    }

    #[test]
    fn a_store_that_does_not_exist_keeps_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(directory.path());
        let workspace = directory.path().join("chat-1-x");
        assert!(!archived_chat_may_remain(&locations, "x", &workspace));
        assert!(retire_archived_chat(&locations, "x", &workspace)
            .unwrap()
            .is_empty());
    }
}
