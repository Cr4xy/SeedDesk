//! The repositories and worktrees SeedDesk runs Git on, opened from host
//! records without asking Git where anything is.

use crate::{config, files, Error, Result};
use seeddesk_tool_sandbox::Identity;
use std::{
    ffi::OsStr,
    io,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
};

/// A trusted common Git directory: the SeedDesk checkout's `.git`, or an app
/// repository clone's `.git` in the app-repository store. Callers build it
/// only from a host record, never from what a worktree's files say.
#[derive(Clone, Debug)]
pub struct AgentRepository {
    path: PathBuf,
    directory: Arc<OwnedFd>,
}

impl AgentRepository {
    /// Hold the common Git directory at `common`: a real directory the
    /// account owns, a link at its last component refused.
    pub fn open(common: &Path) -> Result<Self> {
        let directory = open_owned_directory(common, "common Git directory")?;
        Ok(Self {
            path: common.to_path_buf(),
            directory: Arc::new(directory),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn descriptor(&self) -> BorrowedFd<'_> {
        self.directory.as_fd()
    }

    /// The repository's own configuration, includes not followed. `None`
    /// when the repository has none.
    fn configuration(&self) -> Result<Option<Vec<config::Entry>>> {
        let shown = self.path.join("config");
        let Some(text) = files::read_owned_file_at(
            self.descriptor(),
            config::name("config"),
            files::MAX_CONFIG_BYTES,
            &shown,
            "repository configuration",
        )?
        else {
            return Ok(None);
        };
        config::parse(&text, &shown).map(Some)
    }

    /// Returns every transitively included config file so sandboxed runs can expose them; Git stops
    /// at any include it cannot read.
    pub fn included_configuration_files(&self) -> Result<Vec<PathBuf>> {
        match self.configuration()? {
            Some(entries) => config::included_files(&entries, &self.path.join("config")),
            None => Ok(Vec::new()),
        }
    }

    fn refuse_worktree_configuration(&self) -> Result<()> {
        if self
            .configuration()?
            .is_some_and(|entries| config::worktree_config_enabled(&entries))
        {
            return Err(Error::new(format!(
                "Git's per-worktree configuration (`extensions.worktreeConfig`) is switched on in \
                 {}. SeedDesk does not run Git on a chat's worktree with it, because a chat's \
                 agent can write that file.",
                self.path.display()
            )));
        }
        Ok(())
    }
}

fn open_owned_directory(path: &Path, label: &str) -> Result<OwnedFd> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::new(format!("{label} {} has no parent", path.display())))?;
    let name = path
        .file_name()
        .ok_or_else(|| Error::new(format!("{label} {} has no name", path.display())))?;
    let parent = std::fs::File::open(parent).map_err(|error| {
        Error::io(
            format!("open the folder of {label} {}", path.display()),
            error,
        )
    })?;
    files::owned_folder_at(parent.as_fd(), name, path, label)
}

#[derive(Clone, Copy, Debug)]
pub enum Place<'a> {
    /// The chat host's form: the folder that holds the worktree, held by
    /// descriptor, its path for messages, and the worktree's name in it.
    Below {
        folder: BorrowedFd<'a>,
        folder_path: &'a Path,
        name: &'a OsStr,
    },
    /// The Merge Manager's form: the worktree's full path, opened with no
    /// link in any component.
    Path(&'a Path),
}

/// How the worktree's private Git directory is known to be its own.
#[derive(Clone, Copy, Debug)]
pub enum Leaf<'a> {
    /// The worktree's `.git` must hold exactly these bytes, the pointer
    /// recorded when the worktree was made.
    Recorded(&'a [u8]),
    /// The private directory's `gitdir` file must name the opened worktree
    /// (same device and inode), for a caller that records no pointer.
    BackPointer,
}

/// A linked worktree of an [`AgentRepository`], held by descriptor: its
/// `.git` names a private directory directly in `<common>/worktrees`, and
/// that private directory is this worktree's own.
#[derive(Debug)]
pub struct AgentTree {
    repository: AgentRepository,
    leaf: Vec<u8>,
    private_path: PathBuf,
    private: OwnedFd,
    worktree_path: PathBuf,
    worktree: OwnedFd,
    identity: Identity,
    lfs: Option<PathBuf>,
    check_identity: bool,
}

impl AgentTree {
    pub fn open(repository: &AgentRepository, place: Place<'_>, leaf: Leaf<'_>) -> Result<Self> {
        let (worktree, worktree_path) = match place {
            Place::Below {
                folder,
                folder_path,
                name,
            } => {
                let shown = folder_path.join(name);
                let worktree = files::owned_folder_at(folder, name, &shown, "worktree folder")?;
                (worktree, shown)
            }
            Place::Path(path) => {
                let worktree = files::open_without_links(path, libc::O_RDONLY | libc::O_DIRECTORY)
                    .map_err(|error| {
                        Error::io(format!("open the worktree {}", path.display()), error)
                    })?;
                if !files::is_owned_directory(worktree.as_fd()).map_err(|error| {
                    Error::io(format!("inspect the worktree {}", path.display()), error)
                })? {
                    return Err(Error::new(format!(
                        "the worktree {} must be a real directory owned by uid {}",
                        path.display(),
                        files::account()
                    )));
                }
                (worktree, path.to_path_buf())
            }
        };
        let pointer_path = worktree_path.join(".git");
        let pointer = files::read_owned_file_at(
            worktree.as_fd(),
            config::name(".git"),
            files::MAX_GIT_TOPOLOGY_FILE_BYTES,
            &pointer_path,
            "worktree Git pointer",
        )?
        .ok_or_else(|| {
            Error::new(format!(
                "{} is not a linked worktree: it has no .git file",
                worktree_path.display()
            ))
        })?;
        if let Leaf::Recorded(expected) = leaf {
            if pointer != expected {
                return Err(Error::new(format!(
                    "the worktree Git pointer {} no longer matches the one recorded when the \
                     worktree was made",
                    pointer_path.display()
                )));
            }
        }
        let leaf_name = pointed_leaf(&pointer, repository.path()).ok_or_else(|| {
            Error::new(format!(
                "the worktree Git pointer {} must name a private Git directory directly in {}",
                pointer_path.display(),
                repository.path().join("worktrees").display()
            ))
        })?;
        let worktrees_path = repository.path().join("worktrees");
        let worktrees = files::owned_folder_at(
            repository.descriptor(),
            config::name("worktrees"),
            &worktrees_path,
            "linked-worktree folder",
        )?;
        let private_path = worktrees_path.join(OsStr::from_bytes(&leaf_name));
        let private = files::owned_folder_at(
            worktrees.as_fd(),
            OsStr::from_bytes(&leaf_name),
            &private_path,
            "private Git directory",
        )?;
        let identity = Identity::of_descriptor(&worktree).map_err(|error| {
            Error::io(
                format!("inspect the worktree {}", worktree_path.display()),
                error,
            )
        })?;
        if let Leaf::BackPointer = leaf {
            require_back_pointer(&private, &private_path, identity, &worktree_path)?;
        }
        repository.refuse_worktree_configuration()?;
        Ok(Self {
            repository: repository.clone(),
            leaf: leaf_name,
            private_path,
            private,
            worktree_path,
            worktree,
            identity,
            lfs: None,
            check_identity: true,
        })
    }

    pub fn repository(&self) -> &AgentRepository {
        &self.repository
    }

    pub fn worktree_path(&self) -> &Path {
        &self.worktree_path
    }

    pub fn worktree_descriptor(&self) -> BorrowedFd<'_> {
        self.worktree.as_fd()
    }

    pub fn private_path(&self) -> &Path {
        &self.private_path
    }

    pub fn private_descriptor(&self) -> BorrowedFd<'_> {
        self.private.as_fd()
    }

    pub fn leaf(&self) -> &OsStr {
        OsStr::from_bytes(&self.leaf)
    }

    /// Sets the SeedDesk-located `git-lfs` filter program for this worktree's commands. Only
    /// co-developed app-repo chat worktrees enable it; external clones never do.
    pub fn name_lfs_filter(&mut self, program: PathBuf) {
        self.lfs = Some(program);
    }

    pub fn lfs_program(&self) -> Option<&Path> {
        self.lfs.as_deref()
    }

    /// Leave out the check that the worktree's name still leads to the held
    /// folder, so a test can show what the kernel's confinement does alone.
    #[cfg(any(test, feature = "test-support"))]
    pub fn skip_identity_check_for_test(&mut self) {
        self.check_identity = false;
    }

    /// The worktree's own `.gitmodules`, read below the held worktree without
    /// following a link; `None` when it has none.
    pub fn worktree_gitmodules(&self) -> Result<Option<Vec<u8>>> {
        files::read_owned_file_at(
            self.worktree.as_fd(),
            config::name(".gitmodules"),
            files::MAX_CONFIG_BYTES,
            &self.worktree_path.join(".gitmodules"),
            "worktree .gitmodules",
        )
    }

    /// Refuse when the worktree's name no longer leads to the folder this
    /// tree holds.
    pub fn check_in_place(&self) -> Result<()> {
        if !self.check_identity {
            return Ok(());
        }
        let moved = || {
            Error::new(format!(
                "The worktree folder {} was moved or replaced; SeedDesk ran no Git in it.",
                self.worktree_path.display()
            ))
        };
        let at_name = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&self.worktree_path)
        {
            Ok(file) => file,
            Err(error) if is_moved(&error) => return Err(moved()),
            Err(error) => {
                return Err(Error::io(
                    format!(
                        "inspect the worktree folder {}",
                        self.worktree_path.display()
                    ),
                    error,
                ))
            }
        };
        match Identity::of_descriptor(&at_name) {
            Ok(identity) if identity == self.identity => Ok(()),
            Ok(_) => Err(moved()),
            Err(error) => Err(Error::io(
                format!(
                    "inspect the worktree folder {}",
                    self.worktree_path.display()
                ),
                error,
            )),
        }
    }
}

fn is_moved(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)
    )
}

fn pointed_leaf(pointer: &[u8], common: &Path) -> Option<Vec<u8>> {
    let line = pointer.strip_suffix(b"\n").unwrap_or(pointer);
    let mut prefix = b"gitdir: ".to_vec();
    prefix.extend_from_slice(common.as_os_str().as_bytes());
    prefix.extend_from_slice(b"/worktrees/");
    let leaf = line.strip_prefix(prefix.as_slice())?;
    files::is_component(leaf).then(|| leaf.to_vec())
}

fn require_back_pointer(
    private: &OwnedFd,
    private_path: &Path,
    identity: Identity,
    worktree_path: &Path,
) -> Result<()> {
    let shown = private_path.join("gitdir");
    let named = files::read_owned_file_at(
        private.as_fd(),
        config::name("gitdir"),
        files::MAX_GIT_TOPOLOGY_FILE_BYTES,
        &shown,
        "worktree back pointer",
    )?
    .ok_or_else(|| Error::new(format!("{} does not exist", shown.display())))?;
    let named = named.strip_suffix(b"\n").unwrap_or(&named);
    let mismatch = || {
        Error::new(format!(
            "the private Git directory {} belongs to another worktree than {}",
            private_path.display(),
            worktree_path.display()
        ))
    };
    let folder = named.strip_suffix(b"/.git").ok_or_else(mismatch)?;
    let folder = files::open_without_links(Path::new(OsStr::from_bytes(folder)), libc::O_PATH)
        .map_err(|_| mismatch())?;
    match Identity::of_descriptor(&folder) {
        Ok(found) if found == identity => Ok(()),
        _ => Err(mismatch()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_pointer_to_one_leaf_of_the_common_directory_is_taken() {
        let common = Path::new("/home/person/project/.git");
        let leaf = |text: &str| pointed_leaf(text.as_bytes(), common);
        assert_eq!(
            leaf("gitdir: /home/person/project/.git/worktrees/chat-1\n"),
            Some(b"chat-1".to_vec())
        );
        assert_eq!(
            leaf("gitdir: /home/person/project/.git/worktrees/chat-1"),
            Some(b"chat-1".to_vec())
        );
        for refused in [
            "gitdir: /home/person/project/.git/worktrees/chat-1\n\n",
            "gitdir: /home/person/project/.git/worktrees/a/b\n",
            "gitdir: /home/person/project/.git/worktrees/..\n",
            "gitdir: /home/person/project/.git/worktrees/\n",
            "gitdir: /home/person/other/.git/worktrees/chat-1\n",
            "gitdir: ../.git/worktrees/chat-1\n",
            "gitdir:/home/person/project/.git/worktrees/chat-1\n",
        ] {
            assert_eq!(leaf(refused), None, "{refused:?}");
        }
    }
}
