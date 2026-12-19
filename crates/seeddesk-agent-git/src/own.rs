//! Ordinary Git commands for repositories only SeedDesk or the person writes.
//!
//! [`own_git_directory`] and [`own_repository_git`] are for the SeedDesk
//! checkout and for clones in the app-repository store. Any folder an agent,
//! a gate, a soak or a sweep writes goes through [`crate::AgentTree`].

use crate::{files, Error, Result, GIT_PATH};
use std::{
    ffi::OsStr,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

/// Settings switched off on every [`own_repository_git`] start: repository
/// configuration can name programs under these keys, and none of SeedDesk's
/// ordinary checkout or clone reads needs them.
const OWN_SETTINGS: [(&str, &str); 5] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("log.showSignature", "false"),
    // Empty clears any configured credential helper or askpass program.
    ("credential.helper", ""),
    ("core.askPass", ""),
];

/// Variables describing where the person's own global and system Git
/// configuration live, kept across [`crate::remove_git_environment`].
const PERSON_CONFIG_VARIABLES: [&str; 3] = [
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
];

/// Resolve the Git directory of a repository that only SeedDesk or the person
/// writes, without starting Git.
///
/// Use this only for the SeedDesk checkout and for clones in the
/// app-repository store. Any folder an agent, a gate, a soak or a sweep
/// writes goes through [`crate::AgentTree`].
pub fn own_git_directory(repository: &Path) -> Result<PathBuf> {
    let repository = std::path::absolute(repository).map_err(|error| {
        Error::io(
            format!("resolve repository {}", repository.display()),
            error,
        )
    })?;
    resolve_own(&repository).map(|(git_dir, _)| git_dir)
}

/// Build a `git -C <repository>` command for a repository that only SeedDesk
/// or the person writes: names `GIT_DIR` (and `GIT_WORK_TREE` for a checkout)
/// itself so Git never searches for a repository, refuses a linked worktree,
/// and switches off repository-named programs under Git's own setting names.
///
/// Use this only for the SeedDesk checkout and for clones in the
/// app-repository store. Any folder an agent, a gate, a soak or a sweep
/// writes goes through [`crate::AgentTree`].
pub fn own_repository_git(repository: &Path) -> Result<Command> {
    let repository = std::path::absolute(repository).map_err(|error| {
        Error::io(
            format!("resolve repository {}", repository.display()),
            error,
        )
    })?;
    let (git_dir, has_work_tree) = resolve_own(&repository)?;
    let preserved: Vec<(&str, std::ffi::OsString)> = PERSON_CONFIG_VARIABLES
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (*name, value)))
        .collect();

    let mut command = Command::new(GIT_PATH);
    crate::remove_git_environment(&mut command);
    for (name, value) in preserved {
        command.env(name, value);
    }
    command.env("GIT_DIR", &git_dir);
    if has_work_tree {
        command.env("GIT_WORK_TREE", &repository);
    }
    command
        .env("GIT_ALLOW_PROTOCOL", "https")
        .env("GIT_TERMINAL_PROMPT", "0");
    command.env("GIT_CONFIG_COUNT", OWN_SETTINGS.len().to_string());
    for (index, (key, value)) in OWN_SETTINGS.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    // Keep `-C` so the worktree-administration lock finds the repository.
    command.arg("-C").arg(&repository);
    Ok(command)
}

fn resolve_own(repository: &Path) -> Result<(PathBuf, bool)> {
    let dot_git = repository.join(".git");
    let (git_dir, has_work_tree) = match fs::symlink_metadata(&dot_git) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => (repository.to_path_buf(), false),
        Err(error) => {
            return Err(Error::io(
                format!("inspect Git entry {}", dot_git.display()),
                error,
            ));
        }
        Ok(metadata) if metadata.is_dir() => (dot_git, true),
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let target = fs::metadata(&dot_git).map_err(|error| {
                Error::io(
                    format!("inspect Git directory link {}", dot_git.display()),
                    error,
                )
            })?;
            if !target.is_dir() {
                return Err(Error::new(format!(
                    "{} must be a directory or a regular .git pointer file",
                    dot_git.display()
                )));
            }
            (dot_git, true)
        }
        Ok(metadata) if metadata.is_file() => {
            let pointer = files::read_git_topology_file(&dot_git, "repository .git pointer")?;
            let pointed = parse_gitdir_pointer(&pointer, &dot_git)?;
            let target = if pointed.is_absolute() {
                pointed
            } else {
                std::path::absolute(repository.join(pointed)).map_err(|error| {
                    Error::io(
                        format!("resolve Git directory named by {}", dot_git.display()),
                        error,
                    )
                })?
            };
            (target, true)
        }
        Ok(_) => {
            return Err(Error::new(format!(
                "{} must be a directory or a regular .git pointer file",
                dot_git.display()
            )));
        }
    };

    let metadata = fs::metadata(&git_dir).map_err(|error| {
        Error::io(
            format!("inspect Git directory {}", git_dir.display()),
            error,
        )
    })?;
    if !metadata.is_dir() || metadata.uid() != files::account() {
        return Err(Error::new(format!(
            "Git directory {} must be a directory owned by uid {}",
            git_dir.display(),
            files::account()
        )));
    }
    if fs::symlink_metadata(git_dir.join("commondir")).is_ok() {
        return Err(Error::new(format!(
            "{}: this is a linked worktree; SeedDesk reads it through `AgentTree`",
            repository.display()
        )));
    }
    let head = git_dir.join("HEAD");
    if !fs::metadata(&head).is_ok_and(|metadata| metadata.is_file()) {
        return Err(Error::new(format!(
            "{} is not a Git repository: {} has no HEAD",
            repository.display(),
            git_dir.display()
        )));
    }
    Ok((git_dir, has_work_tree))
}

fn parse_gitdir_pointer(pointer: &[u8], shown: &Path) -> Result<PathBuf> {
    let line = pointer.strip_suffix(b"\n").unwrap_or(pointer);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let Some(path) = line.strip_prefix(b"gitdir: ") else {
        return Err(Error::new(format!(
            "{} does not start with `gitdir: `",
            shown.display()
        )));
    };
    if path.is_empty() || path.contains(&b'\n') || path.contains(&0) {
        return Err(Error::new(format!(
            "{} names an invalid Git directory",
            shown.display()
        )));
    }
    Ok(PathBuf::from(OsStr::from_bytes(path)))
}
