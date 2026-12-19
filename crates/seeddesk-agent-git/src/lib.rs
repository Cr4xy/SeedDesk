//! Git on a folder a chat's agent or a gate's code can write.
//!
//! SeedDesk runs Git as the person, outside every sandbox, on a chat's
//! worktree, its private Git directory, its app worktrees, its gate
//! checkout and a submitted worktree the Merge Manager checks. Each of those
//! is writable from a chat's sandboxes, and Git reads configuration in a
//! repository's reach, which can name programs. Every such command is built
//! here, by four rules:
//!
//! 1. SeedDesk names the Git directories; Git never discovers them.
//!    [`AgentRepository`] is a common Git directory taken from a host
//!    record. [`AgentTree`] is a linked worktree of it, held by descriptor,
//!    whose `.git` names a private directory directly in
//!    `<common>/worktrees` that is the worktree's own. A command gets
//!    `GIT_DIR`, always `GIT_COMMON_DIR` (without it Git would take
//!    configuration and objects from wherever the private directory's
//!    `commondir` file points), and `GIT_WORK_TREE` only when it reads or
//!    writes the work tree.
//! 2. Configuration comes only from host-only files: the common directory's
//!    `config`, which no sandbox can write, and the fixed [`SETTINGS`], given
//!    through `GIT_CONFIG_COUNT` so every Git that Git starts carries them
//!    too. No system or global file is read, and a repository that switches
//!    on per-worktree configuration (`extensions.worktreeConfig`) is refused.
//! 3. Git never starts a second Git inside a nested repository: every
//!    command that reads the work tree carries `--ignore-submodules=dirty`,
//!    and nothing that always looks inside one is offered.
//! 4. The commands are a fixed vocabulary ([`Verb`]). Each adds its fixed
//!    flags and refuses options that start a program or name another place;
//!    a command in a worktree names commits only by full object id or `HEAD`.
//!    Shared branch names are resolved with [`AgentRepository`]'s commands,
//!    never through the private directory, whose ref store follows its
//!    `commondir` file even when `GIT_COMMON_DIR` is set.
//!
//! The kernel confinement of the chat host's and the Mutator window's runs
//! (Landlock) lives in the Mutator backend's `ConfinedGit`, which takes its
//! places from an [`AgentTree`]: a command whose [`Verb::writes`] or
//! [`Verb::reads_work_tree`] is confined there. This crate starts no process
//! but those that read and check the person's commit identity
//! ([`PersonIdentity`]).

mod command;
mod config;
mod files;
mod identity;
mod own;
mod repository;

#[cfg(any(test, feature = "test-support"))]
pub mod fixture;

#[cfg(test)]
mod tests;

pub use command::{
    git_version, is_full_object_id, lfs_filter_settings, remove_git_environment, submodule_names,
    GitCommand, Scope, Verb, GIT_PATH, LFS_FILTER_SETTINGS, SETTINGS,
};
pub use files::{read_git_topology_file, MAX_GIT_TOPOLOGY_FILE_BYTES};
pub use identity::{check_person_identity, IdentityProblem, IdentitySaveError, PersonIdentity};
pub use own::{own_git_directory, own_repository_git};
pub use repository::{AgentRepository, AgentTree, Leaf, Place};

#[derive(Debug)]
pub struct Error {
    message: String,
}

impl Error {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub(crate) fn io(context: impl Into<String>, error: std::io::Error) -> Self {
        Self::new(format!("{}: {error}", context.into()))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
