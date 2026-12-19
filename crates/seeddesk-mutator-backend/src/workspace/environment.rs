//! Trusted environment paths, executables, and agent-home allowlists.

use anyhow::{bail, Context, Result};
use seeddesk_core::desktop_protocol::TRUSTED_CONTROLLER_PATH;
use std::{
    collections::BTreeSet,
    fs::{self},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub(super) const TRUSTED_CONTROLLER_ENV: &str = "SEEDDESK_CONTROLLER_PATH";
pub const PREPARE_CHAT_SOCKET_ENV: &str = "SEEDDESK_MUTATOR_PREPARE_CHAT_SOCKET";
pub const PREPARE_CHAT_CREDENTIAL_ENV: &str = "SEEDDESK_MUTATOR_PREPARE_CHAT_CREDENTIAL";
pub const PREPARE_CHAT_AGENT_ENV: &str = "SEEDDESK_MUTATOR_PREPARE_CHAT_AGENT";
pub const PREPARE_CHAT_CLIENT_ENV: &str = "SEEDDESK_MUTATOR_PREPARE_CHAT_CLIENT";
pub const PICTURE_PORTAL_SOCKET_ENV: &str = "SEEDDESK_MUTATOR_PICTURE_SOCKET";
pub const PICTURE_PORTAL_CREDENTIAL_ENV: &str = "SEEDDESK_MUTATOR_PICTURE_CREDENTIAL";
pub const PICTURE_PORTAL_CLIENT_ENV: &str = "SEEDDESK_MUTATOR_SEND_PICTURE_CLIENT";
pub const AGENT_CHAT_LOGS_ENV: &str = "SEEDDESK_MUTATOR_CHAT_LOGS";
pub const AGENT_WORKTREES_ENV: &str = "SEEDDESK_MUTATOR_WORKTREES";
/// A workspace chat's directory: the agent's working directory, holding the
/// worktrees the chat opened. Absent for a chat whose directory is its
/// worktree.
pub const AGENT_WORKSPACE_ENV: &str = "SEEDDESK_MUTATOR_WORKSPACE";
/// The read-only copy of canonical's committed state a workspace chat reads:
/// the `current` link, which always names the newest copy.
pub const CANONICAL_SOURCE_ENV: &str = "SEEDDESK_MUTATOR_CANONICAL_SOURCE";
/// Canonical's read-only copy of one exact commit, and that commit, offered to
/// an authoritative gate alone: `scripts/gate_machinery.py` runs the gate with
/// canonical's newest gate machinery when it fits the branch.
pub const GATE_MACHINERY_ENV: &str = "SEEDDESK_GATE_MACHINERY";
pub const GATE_MACHINERY_COMMIT_ENV: &str = "SEEDDESK_GATE_MACHINERY_COMMIT";
/// Canonical's provisioned VM cache mounted at its own path in every agent/build sandbox (never
/// below a chat's worktree).
/// Read-only except in guest-booting builds, where `SEEDDESK_VALIDATION_VM_CACHE` names the same
/// path.
pub const SHARED_VM_CACHE_ENV: &str = "SEEDDESK_SHARED_VM_CACHE";
pub const BUILD_BROKER_SOCKET_ENV: &str = "SEEDDESK_MUTATOR_BUILD_SOCKET";
pub const BUILD_BROKER_CREDENTIAL_ENV: &str = "SEEDDESK_MUTATOR_BUILD_CREDENTIAL";
pub const BUILD_BROKER_CLIENT_ENV: &str = "SEEDDESK_MUTATOR_BUILD_CLIENT";
pub const DIAGNOSTIC_PORTAL_SOCKET_ENV: &str = "SEEDDESK_MUTATOR_DIAGNOSTICS_SOCKET";
pub const DIAGNOSTIC_PORTAL_CREDENTIAL_ENV: &str = "SEEDDESK_MUTATOR_DIAGNOSTICS_CREDENTIAL";
pub const DIAGNOSTIC_PORTAL_CLIENT_ENV: &str = "SEEDDESK_MUTATOR_DIAGNOSTICS_CLIENT";
pub const BUILD_BROKER_ACTIVE_ENV: &str = "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE";
pub const ISOLATED_VALIDATION_ENV: &str = "SEEDDESK_ISOLATED_VALIDATION";
pub(super) const VALIDATION_VM_CACHE_ENV: &str = "SEEDDESK_VALIDATION_VM_CACHE";
pub(super) const VALIDATION_VM_LOCK_ENV: &str = "SEEDDESK_VALIDATION_VM_LOCK";
pub(super) const ARTIFACT_HANDOFF_SOCKET_ENV: &str = "SEEDDESK_ARTIFACT_HANDOFF_SOCKET";
pub(super) const ARTIFACT_HANDOFF_CREDENTIAL_ENV: &str = "SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL";
pub(super) const ARTIFACT_QUARANTINE_ENV: &str = "SEEDDESK_ARTIFACT_QUARANTINE";
pub(super) const ARTIFACT_QUARANTINE_PATH: &str =
    seeddesk_core::locations::ARTIFACT_QUARANTINE_PATH;

pub fn required_file(variable: &str) -> Result<PathBuf> {
    let path = required_absolute_path(variable)?;
    if !path.is_file() {
        bail!("{variable}={} is not a regular file", path.display());
    }
    Ok(path)
}

pub fn trusted_controller() -> Result<PathBuf> {
    // A chat host a hosted headless window started runs no privileged
    // operation, and a test machine need not have SeedDesk installed: it
    // takes the broker stand-in its launcher names.
    #[cfg(any(test, feature = "test-support"))]
    if std::env::var_os(crate::hosted_hooks::HOSTED_CHAT_HOST).is_some() {
        return Ok(std::env::var_os(crate::hosted_hooks::HOSTED_CONTROLLER)
            .map_or_else(|| PathBuf::from("/bin/false"), PathBuf::from));
    }
    let path = required_absolute_path(TRUSTED_CONTROLLER_ENV)?;
    let expected = seeddesk_core::locations::RuntimeLocations::from_session()?
        .resolve(TRUSTED_CONTROLLER_PATH);
    if path != expected {
        bail!(
            "{TRUSTED_CONTROLLER_ENV}={} does not match SeedDesk's resolved trusted controller {}",
            path.display(),
            expected.display()
        );
    }
    validate_installed_executable_path(&path, "trusted SeedDesk controller")?;
    Ok(path)
}

pub(super) fn validate_installed_executable_path(path: &Path, label: &str) -> Result<()> {
    seeddesk_core::runtime_trust::verify_desktop_entry(
        path,
        seeddesk_core::runtime_trust::RuntimeEntry::Executable,
    )
    .with_context(|| format!("verify installed {label}"))
}

pub(super) fn optional_file(variable: &str) -> Result<Option<PathBuf>> {
    let Some(value) = std::env::var_os(variable) else {
        return Ok(None);
    };
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        bail!("{variable} must be an absolute path");
    }
    if !path.is_file() {
        bail!("{variable}={} is not a regular file", path.display());
    }
    Ok(Some(path))
}

pub fn merge_manager_executable() -> Result<Option<PathBuf>> {
    if let Some(path) = optional_file("SEEDDESK_MERGE_MANAGER_PATH")? {
        return Ok(Some(path));
    }
    let current = std::env::current_exe().context("locate running Mutator executable")?;
    let sibling = current
        .parent()
        .context("running Mutator executable has no parent")?
        .join("merge-manager");
    if !sibling.exists() {
        return Ok(None);
    }
    let metadata = fs::metadata(&sibling)
        .with_context(|| format!("inspect merge-manager sibling {}", sibling.display()))?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        bail!(
            "merge-manager sibling {} is not a regular executable file",
            sibling.display()
        );
    }
    Ok(Some(sibling))
}

pub fn required_directory(variable: &str) -> Result<PathBuf> {
    let path = required_absolute_path(variable)?;
    if !path.is_dir() {
        bail!("{variable}={} is not a directory", path.display());
    }
    Ok(path)
}

pub(super) fn required_absolute_path(variable: &str) -> Result<PathBuf> {
    let path = PathBuf::from(
        std::env::var_os(variable).with_context(|| format!("{variable} is missing"))?,
    );
    if !path.is_absolute() {
        bail!("{variable} must be an absolute path");
    }
    Ok(path)
}

/// Must reject / as well as relative paths: a tmpfs over / would hide the toolchain before
/// allowlist binds.
pub fn agent_home_directory() -> Result<PathBuf> {
    let home = PathBuf::from(
        std::env::var_os("HOME").context("HOME is required for isolated agent state")?,
    );
    if !home.is_absolute() {
        bail!("HOME must be absolute for isolated agent state");
    }
    if home == Path::new("/") {
        bail!("HOME must not be the filesystem root for isolated agent state");
    }
    Ok(home)
}

pub fn shared_build_cache_directory() -> Result<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    {
        // Tests override HOME; the non-_in helper uses NSS and would touch the host account's
        // store.
        seeddesk_core::sandbox::shared_build_cache_directory_in(&agent_home_directory()?)
    }
    #[cfg(not(any(test, feature = "test-support")))]
    seeddesk_core::sandbox::shared_build_cache_directory()
}

pub fn dependency_record_cache_directory() -> Result<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    {
        // As for the shared build cache: the host account's store is no
        // test's to write.
        seeddesk_core::sandbox::dependency_record_cache_directory_in(&agent_home_directory()?)
    }
    #[cfg(not(any(test, feature = "test-support")))]
    seeddesk_core::sandbox::dependency_record_cache_directory()
}

pub fn crate_standing_table_directory() -> Result<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    {
        // As for the shared build cache: the host account's table is no
        // test's to create or bind.
        seeddesk_core::sandbox::crate_standing_table_directory_in(&agent_home_directory()?)
    }
    #[cfg(not(any(test, feature = "test-support")))]
    seeddesk_core::sandbox::crate_standing_table_directory()
}

/// Home-relative paths every chat sandbox reads by name. What stands here is
/// read by every chat, so no chat may be able to write it; a test in
/// `store::path_access` checks every entry against the write refusal.
pub(crate) const AGENT_HOME_INPUTS: &[&str] = &[
    ".cargo/bin",
    ".cargo/registry/src",
    ".cargo/registry/index",
    ".cargo/registry/cache",
    ".cargo/git/db",
    ".cargo/git/checkouts",
    ".codex/AGENTS.md",
    ".codex/skills",
    ".claude/CLAUDE.md",
    ".claude/skills",
    // Host `GEMINI.md` files are injected by `agy` as top-precedence
    // `<RULE[user_global]>`, which can contradict Mutator's own
    // `AGENTS.md` (for example forbidding `ask_question` or mandating
    // CLI-only timers). Keep user skills, omit host global `GEMINI.md`.
    ".gemini/skills",
    ".gemini/config/skills",
    ".local/state/seeddesk-task-manager/frame-stalls-v3.json",
];

/// Explicit home-installed software, instructions and public dependency inputs.
/// Shared provider profiles, histories and ordinary application state are absent.
pub fn readable_agent_home_paths(home: &Path) -> Vec<PathBuf> {
    let mut paths = BTreeSet::new();
    for relative in AGENT_HOME_INPUTS {
        let path = home.join(relative);
        if fs::metadata(&path).is_ok_and(|metadata| provider_state_inode_is_mountable(&metadata)) {
            paths.insert(path);
        }
    }
    paths.into_iter().collect()
}

pub(super) fn namespace_independent_state_path(path: &Path) -> Result<PathBuf> {
    if path.starts_with("/proc") || path.starts_with("/dev/fd") {
        fs::canonicalize(path)
            .with_context(|| format!("resolve process-relative agent state {}", path.display()))
    } else {
        Ok(path.to_owned())
    }
}

/// Unlinked (nlink == 0) stale bind-mount inodes remain readable in outer sandboxes but fail nested
/// Bubblewrap binds.
fn provider_state_inode_is_mountable(metadata: &fs::Metadata) -> bool {
    metadata.nlink() != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn descriptor_relative_state_is_resolved_before_building_a_nested_sandbox() {
        use std::os::fd::AsRawFd;
        let temporary = tempfile::tempdir().unwrap();
        let directory = File::open(temporary.path()).unwrap();
        // descriptor-path: in-process the test resolves its own descriptor's name with canonicalize
        let logical = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
        assert_eq!(
            namespace_independent_state_path(&logical).unwrap(),
            temporary.path()
        );
        assert_eq!(
            namespace_independent_state_path(Path::new("/ordinary/state")).unwrap(),
            Path::new("/ordinary/state")
        );
    }

    #[test]
    fn an_unlinked_provider_state_inode_is_not_a_nested_mount_source() {
        let temporary = tempfile::tempdir().unwrap();
        let state = temporary.path().join("provider-state");
        seeddesk_atomic_file::write(&state, "old state\n").unwrap();
        let held = File::open(&state).unwrap();
        assert!(provider_state_inode_is_mountable(&held.metadata().unwrap()));

        fs::remove_file(&state).unwrap();
        let unlinked = held.metadata().unwrap();
        assert_eq!(unlinked.nlink(), 0);
        assert!(!provider_state_inode_is_mountable(&unlinked));
    }
}
