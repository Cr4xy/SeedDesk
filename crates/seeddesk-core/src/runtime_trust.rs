//! Trust for desktop-owned installations, separate from fixed root software.
//!
//! Account ownership is meaningful only together with the resolved location and
//! the sandbox mounts which hide that tree from every source-running worker.
//! This is not a boundary against the person who owns the desktop account.
use crate::locations::RuntimeLocations;
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};
mod broker_peer;
pub use broker_peer::verify_broker_peer;

/// Finish mounts after all writable grants, hiding sockets/bytes (restoring only read-only
/// performance data) and covering aliases from containing-directory binds.
/// Prepare and verify both protected trees before any writable parent can be exposed.
pub fn protect_sandbox(
    command: &mut std::process::Command,
    layout: &RuntimeLocations,
    performance: bool,
) -> Result<()> {
    crate::runtime_installation::prepare_socket_directory_for_mask(layout)?;
    protect_writable_ancestry(command, layout)?;
    let arguments = command
        .get_args()
        .map(std::ffi::OsStr::to_os_string)
        .collect::<Vec<_>>();
    let mut hidden = std::collections::BTreeSet::new();
    for root in [layout.private_root(), layout.runtime_directory()] {
        if fs::symlink_metadata(root).is_ok() {
            hidden.insert(root.to_path_buf());
        }
        for mount in arguments.windows(3) {
            if !["--bind", "--ro-bind", "--dev-bind"]
                .iter()
                .any(|flag| mount[0] == *flag)
            {
                continue;
            }
            let source = Path::new(&mount[1]);
            let destination = Path::new(&mount[2]);
            // Resolve source aliases on the host, before the sandbox exists.
            let source = fs::canonicalize(source).unwrap_or_else(|_| source.into());
            if source.starts_with(root) {
                hidden.insert(destination.to_path_buf());
            } else if source != destination && root.starts_with(&source) {
                let mapped = destination.join(root.strip_prefix(source)?);
                // A containing directory may be mounted even before the runtime
                // exists. Its current host inode is the source of truth.
                if fs::symlink_metadata(root).is_ok() {
                    hidden.insert(mapped);
                }
            }
        }
    }
    // Keep only outer masks: a child is already hidden by its parent.
    let mut outer: Vec<PathBuf> = Vec::new();
    for path in hidden {
        ensure!(
            path != Path::new("/"),
            "a runtime mask cannot replace the sandbox filesystem root"
        );
        if outer.iter().any(|parent| path.starts_with(parent)) {
            continue;
        }
        command.arg("--tmpfs").arg(&path);
        let records = layout.resolve(crate::locations::PERFORMANCE_DIRECTORY);
        if performance && records.starts_with(&path) && fs::symlink_metadata(&records).is_ok() {
            command.arg("--dir").arg(&records);
        }
        command.arg("--remount-ro").arg(&path);
        outer.push(path);
    }
    if performance {
        let records = layout.resolve(crate::locations::PERFORMANCE_DIRECTORY);
        if fs::symlink_metadata(&records).is_ok() {
            verify_entry(layout, &records, RuntimeEntry::Directory)?;
            command.arg("--ro-bind").arg(&records).arg(&records);
        }
    }
    Ok(())
}

// A writable containing bind must not allow renaming an account-owned ancestor
// over the protected tree. Pin each ancestor as a mount point: Linux refuses
// to rename or unlink it with EBUSY. Keep unrelated entries writable, including
// newly created build/cache directories, without enumerating racing siblings.
fn protect_writable_ancestry(
    command: &mut std::process::Command,
    layout: &RuntimeLocations,
) -> Result<()> {
    let mounts = command
        .get_args()
        .map(std::ffi::OsStr::to_os_string)
        .collect::<Vec<_>>();
    for protected in [layout.private_root(), layout.runtime_directory()] {
        for mount in mounts
            .windows(3)
            .filter(|mount| mount[0] == "--bind" || mount[0] == "--dev-bind")
        {
            let source = fs::canonicalize(&mount[1]).unwrap_or_else(|_| PathBuf::from(&mount[1]));
            if !protected.starts_with(&source) || protected == source {
                continue;
            }
            let mut parent = protected.parent();
            let mut parents = Vec::new();
            while let Some(path) = parent {
                if !path.starts_with(&source) {
                    break;
                }
                if fs::symlink_metadata(path).is_ok_and(|m| {
                    layout.uid() == m.uid()
                        && (layout.uid() != 0 || path.starts_with(layout.home()))
                }) {
                    parents.push(path);
                }
                if path == source {
                    break;
                }
                parent = path.parent();
            }
            for parent in parents.into_iter().rev() {
                let destination = Path::new(&mount[2]).join(parent.strip_prefix(&source)?);
                command.arg("--bind").arg(parent).arg(&destination);
            }
        }
    }
    Ok(())
}

/// Run hunt jobs with a read-only host base, private /run and /tmp, and
/// exactly the writable build/state grants selected by the trusted launcher.
/// Keep network, devices and cgroup placement, as the gate does.
pub fn protected_host_command(
    program: &str,
    writable: &[PathBuf],
    read_only: &[PathBuf],
    hide_state: impl FnOnce(&mut std::process::Command),
) -> Result<std::process::Command> {
    let mut command = protected_host_command_with_mounts_for(
        program,
        Some(protection_layout()?),
        writable,
        read_only,
        hide_state,
    )?;
    command.env(
        "SEEDDESK_PERFORMANCE",
        RuntimeLocations::from_session_or_host()?.resolve(crate::locations::PERFORMANCE_DIRECTORY),
    );
    Ok(command)
}
/// Explicit fixture layout; production launchers use protected_host_command.
#[cfg(any(test, feature = "harness-clock"))]
#[doc(hidden)]
pub fn protected_host_command_for(
    program: &str,
    layout: Option<RuntimeLocations>,
    writable: &[PathBuf],
    read_only: &[PathBuf],
) -> Result<std::process::Command> {
    protected_host_command_with_mounts_for(program, layout, writable, read_only, |_| {})
}

fn protected_host_command_with_mounts_for(
    program: &str,
    layout: Option<RuntimeLocations>,
    writable: &[PathBuf],
    read_only: &[PathBuf],
    hide_state: impl FnOnce(&mut std::process::Command),
) -> Result<std::process::Command> {
    let mut command = crate::sandbox::background_namespace_command(Path::new("/usr/bin/bwrap"))?;
    command.args([
        "--unshare-user-try",
        "--unshare-ipc",
        "--unshare-pid",
        "--unshare-uts",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/tmp",
        "--tmpfs",
        "/run",
    ]);
    // Like a gate, hide personal files before restoring explicit build grants.
    // NSS, rather than a caller's HOME, identifies the account's real home.
    let home = match layout.as_ref().map(|layout| layout.home()) {
        Some(home) => home.to_path_buf(),
        None => crate::authentication::identity::by_uid(unsafe { libc::geteuid() })?.home,
    };
    ensure!(
        home.is_absolute() && home != Path::new("/"),
        "unsafe hunt account home"
    );
    command.arg("--tmpfs").arg(home);
    if fs::symlink_metadata("/dev/kvm").is_ok_and(|metadata| {
        metadata.file_type().is_char_device()
            && crate::system::owner_is_immutable_root(metadata.uid())
    }) {
        command.args(["--dev-bind", "/dev/kvm", "/dev/kvm"]);
    }
    if let Some(resolver) = crate::sandbox::resolver_binding(Path::new("/etc/resolv.conf"))? {
        command
            .arg("--dir")
            .arg(resolver.parent)
            .arg("--ro-bind")
            .arg(resolver.source)
            .arg(resolver.destination);
    }
    // Restore read-only parents before their narrower writable grants. The
    // common Git directory, for example, contains the hunt's writable state.
    let contains_write = |path: &PathBuf| {
        writable
            .iter()
            .any(|write| write != path && write.starts_with(path))
    };
    for path in read_only.iter().filter(|path| contains_write(path)) {
        ensure!(
            path.is_absolute() && path != Path::new("/"),
            "unsafe hunt read grant"
        );
        command.arg("--ro-bind").arg(path).arg(path);
    }
    for path in writable {
        ensure!(
            path.is_absolute() && path != Path::new("/"),
            "unsafe hunt write grant"
        );
        command.arg("--bind").arg(path).arg(path);
    }
    // Claims grant automatic merging. A containing write grant must never let
    // source jobs edit them or rename their directory over this mount point.
    for path in read_only.iter().filter(|path| !contains_write(path)) {
        ensure!(
            path.is_absolute() && path != Path::new("/"),
            "unsafe hunt read grant"
        );
        command.arg("--ro-bind").arg(path).arg(path);
    }
    // Apply the gate's provider-state masks after restoring readable tools.
    // Runtime protection remains the final mount guard.
    hide_state(&mut command);
    if let Some(layout) = layout {
        crate::runtime_installation::prepare_storage(&layout)?;
        protect_sandbox(&mut command, &layout, true)?;
    }
    command.arg("--").arg(program);
    Ok(command)
}

fn protection_layout() -> Result<RuntimeLocations> {
    let uid = unsafe { libc::geteuid() };
    ensure!(uid != 0, "runtime protection requires the desktop account");
    RuntimeLocations::for_uid(uid).context("locate the account runtime to protect it")
}

pub fn protect_account_sandbox(
    command: &mut std::process::Command,
    performance: bool,
) -> Result<()> {
    if performance {
        command.env("SEEDDESK_PERFORMANCE", performance_directory()?);
    }
    let layout = protection_layout()?;
    crate::runtime_installation::prepare_storage(&layout)?;
    protect_sandbox(command, &layout, performance)?;
    Ok(())
}

#[derive(Clone, Copy)]
pub enum RuntimeEntry {
    Directory,
    RegularFile,
    Executable,
}

pub fn owner_matches(layout: &RuntimeLocations, owner: u32) -> bool {
    owner == layout.uid()
}

/// Inspect every component, with no symlink escape or group/other writer. Below
/// the account root every inode belongs to that account; preceding infrastructure
/// may be root-owned. System/package callers must retain their root verifier.
pub fn verify_entry(layout: &RuntimeLocations, path: &Path, kind: RuntimeEntry) -> Result<()> {
    ensure!(
        layout.contains(path),
        "the managed path is outside the resolved SeedDesk runtime"
    );
    let mut current = PathBuf::from("/");
    let parts = path.components().skip(1).collect::<Vec<_>>();
    for (index, part) in parts.iter().enumerate() {
        let Component::Normal(part) = part else {
            anyhow::bail!("unsafe runtime path component");
        };
        current.push(part);
        let metadata = fs::symlink_metadata(&current)
            .with_context(|| format!("inspect managed runtime {}", current.display()))?;
        let managed = current.starts_with(layout.private_root())
            || current.starts_with(layout.runtime_directory());
        let owner = if managed {
            owner_matches(layout, metadata.uid())
        } else {
            crate::system::owner_is_immutable_root(metadata.uid()) || layout.uid() == metadata.uid()
        };
        // Sticky root/account-owned parents prevent other users renaming immediate children while
        // keeping home/managed trees strict.
        let sticky_infrastructure = !managed
            && layout.home() != current.as_path()
            && owner
            && metadata.is_dir()
            && metadata.mode() & 0o1000 != 0;
        ensure!(
            !metadata.file_type().is_symlink()
                && owner
                && (metadata.mode() & 0o022 == 0 || sticky_infrastructure),
            "managed runtime {} must have its resolved owner and no group/other writer or symlink",
            current.display()
        );
        if index + 1 != parts.len() || matches!(kind, RuntimeEntry::Directory) {
            ensure!(
                metadata.is_dir(),
                "managed runtime {} is not a directory",
                current.display()
            );
        } else {
            ensure!(
                metadata.is_file() && metadata.nlink() == 1,
                "managed runtime {} is not a regular file",
                current.display()
            );
            if matches!(kind, RuntimeEntry::Executable) {
                ensure!(
                    metadata.permissions().mode() & 0o111 != 0,
                    "managed runtime {} is not executable",
                    current.display()
                );
            }
        }
    }
    Ok(())
}

pub fn verify_desktop_entry(path: &Path, kind: RuntimeEntry) -> Result<()> {
    let layout = RuntimeLocations::from_session()?;
    verify_entry(&layout, path, kind)
}

/// The launcher publishes this resolved path to workers before masking runtime
/// state. It is a readable diagnostic location, never a layout authority.
pub fn performance_directory() -> Result<PathBuf> {
    Ok(RuntimeLocations::from_session()?.resolve(crate::locations::PERFORMANCE_DIRECTORY))
}

#[cfg(test)]
#[path = "runtime_trust_tests.rs"]
mod tests;
