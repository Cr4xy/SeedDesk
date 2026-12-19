pub(crate) use crate::system_executables::{
    verify_stable_system_executable, verify_stable_system_regular_file,
};
use anyhow::{ensure, Context, Result};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

pub(crate) fn running_root_controller() -> Result<&'static str> {
    let path = crate::locations::MAINTENANCE_CONTROLLER_PATH;
    verify_stable_system_executable(Path::new(path), "installed root maintenance controller")?;
    let installed = fs::symlink_metadata(path)?;
    let current = fs::metadata("/proc/self/exe")?;
    ensure!(
        (installed.dev(), installed.ino()) == (current.dev(), current.ino()),
        "Use sudo {path} from your terminal; this is another controller inode."
    );
    Ok(path)
}

pub(crate) fn require_trusted_operational_controller(_operation: &str) -> Result<()> {
    running_root_controller().map(|_| ())
}

/// Each program is run by its path, so the check follows the same root-owned
/// links the kernel will, as Fedora's /usr/bin/dnf to dnf5 and /sbin to
/// usr/bin, and strictly verifies the executable they reach.
pub(crate) fn require_operational_executables(operation: &str, programs: &[&str]) -> Result<()> {
    for program in programs {
        crate::system_executables::resolved_system_executable(program, "host program")
            .with_context(|| {
                format!("{operation} needs the installed host package providing {program}")
            })?;
    }
    Ok(())
}
