use anyhow::{bail, Context, Result};
use seeddesk::desktop_protocol::TRUSTED_CONTROLLER_PATH;
#[cfg(test)]
pub(crate) use seeddesk::system_executables::{
    validate_stable_system_path_entry, StablePathMetadata, StableSystemEntryKind,
};
pub(crate) use seeddesk::system_executables::{
    verify_stable_system_executable, verify_stable_system_regular_file,
};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
pub(crate) fn verify_release_artifact(path: &Path, label: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("stat {label} artifact {}", path.display()))?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.permissions().mode() & 0o111 == 0
    {
        bail!(
            "{label} artifact {} is not an executable regular file",
            path.display()
        );
    }
    Ok(())
}

/// Refuses routine privileged operations unless `/proc/self/exe` is the fixed host-installed
/// controller. A checkout-built binary has already executed before Rust code runs, so no self-check
/// can make running a user-owned binary as root safe.
pub(crate) fn require_trusted_operational_controller(operation: &str) -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        let running = fs::metadata("/proc/self/exe")?;
        for path in root_controller_paths() {
            let path = Path::new(path);
            if let Ok(installed) = fs::symlink_metadata(path) {
                if installed.dev() == running.dev() && installed.ino() == running.ino() {
                    return verify_stable_system_executable(
                        path,
                        "installed root maintenance controller",
                    );
                }
            }
        }
        bail!("refuse {operation}: invoke sudo {} {operation}; repair missing root software with sudo make run-fast", seeddesk::locations::MAINTENANCE_CONTROLLER_PATH);
    }
    // A cleared build environment takes the verified account host layout;
    // an explicit session layout must still agree with it.
    let layout = seeddesk::locations::RuntimeLocations::from_session_or_host()?;
    let resolved = layout.resolve(TRUSTED_CONTROLLER_PATH);
    let trusted_path = resolved.as_path();
    seeddesk::runtime_trust::verify_entry(
        &layout,
        trusted_path,
        seeddesk::runtime_trust::RuntimeEntry::Executable,
    )
    .with_context(|| format!("refuse the {operation} operation: verify the protected account controller {} and use Restart SeedDesk to repair its installation", trusted_path.display()))?;
    let installed = fs::symlink_metadata(trusted_path)
        .with_context(|| format!("inspect installed controller {}", trusted_path.display()))?;
    let running = fs::metadata("/proc/self/exe").context("inspect the running controller inode")?;
    if installed.dev() != running.dev() || installed.ino() != running.ino() {
        bail!("refuse the {operation} operation from a different controller inode; invoke {} and use Restart SeedDesk if its installed version needs repair", trusted_path.display());
    }
    Ok(())
}

pub(crate) fn root_controller_paths() -> [&'static str; 1] {
    [seeddesk::locations::MAINTENANCE_CONTROLLER_PATH]
}

/// Each executable is run by its path, so the check follows the same
/// root-owned links the kernel will, as Fedora's /usr/bin/dnf to dnf5 and
/// /sbin to usr/bin, and strictly verifies the executable they reach.
pub(crate) fn require_operational_executables(operation: &str, executables: &[&str]) -> Result<()> {
    for executable in executables {
        seeddesk::system_executables::resolved_system_executable(
            executable,
            "privileged operational executable",
        )
        .with_context(|| {
            format!(
                "refuse the {operation} operation. Repair: reinstall the system package owning {executable}. Verify: sudo namei -l {executable}"
            )
        })?;
    }
    Ok(())
}
