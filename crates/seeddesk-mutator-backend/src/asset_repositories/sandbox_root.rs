//! Shared installed-system binds and inside paths for bubblewrap sandboxes
//! built from an empty root (the external build's prefetch, the Git LFS
//! download, and the Quarantine review cell).

use std::{fs, path::Path, process::Command};

/// Where an empty-root sandbox finds the host egress proxy's socket and the
/// running Mutator image that bridges connections to it.
pub(super) const EGRESS_SOCKET_INSIDE: &str = "/run/seeddesk-egress.sock";
pub(super) const MUTATOR_BIN_INSIDE: &str = "/run/seeddesk-mutator-bin";

pub(super) const SYSTEM_RO_ALIASES: [&str; 3] = ["/bin", "/lib", "/lib64"];
pub(super) const SYSTEM_ETC_RO_PATHS: [&str; 9] = [
    "/etc/ld.so.cache",
    "/etc/alternatives",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/pki",
    "/etc/nsswitch.conf",
    "/etc/hosts",
    "/etc/services",
    "/etc/protocols",
];

/// Bind or recreate the top-level merged-`/usr` aliases (`/bin`, `/lib`,
/// `/lib64`) read-only inside an empty-root bubblewrap sandbox.
pub(crate) fn bind_system_aliases(command: &mut Command) -> Result<(), String> {
    for path in SYSTEM_RO_ALIASES {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            let target = fs::read_link(path)
                .map_err(|error| format!("read system alias {path}: {error}"))?;
            command.arg("--symlink").arg(target).arg(path);
        } else if metadata.is_dir() {
            command.args(["--ro-bind", path, path]);
        }
    }
    Ok(())
}

pub(super) fn bind_installed_system(command: &mut Command) -> Result<(), String> {
    command.args(["--ro-bind", "/usr", "/usr"]);
    bind_system_aliases(command)?;
    for path in SYSTEM_ETC_RO_PATHS {
        if Path::new(path).exists() {
            command.args(["--ro-bind", path, path]);
        }
    }
    Ok(())
}
