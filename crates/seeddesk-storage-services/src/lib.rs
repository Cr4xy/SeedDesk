//! User-space removable, GVfs and network filesystem service backends.
pub mod gvfs;
pub mod network_locations;
pub mod removable_devices;
pub mod sshfs_helper;
pub mod udisks;

pub use seeddesk_core::dbus;
#[cfg(feature = "fault-injection")]
seeddesk_core::test_only_feature_marker!("seeddesk-storage-services/fault-injection");
use seeddesk_core::login_session::agent as login_agent;
pub use seeddesk_private_bus::{bus_call, SessionBus};

/// Atomically publish a private (`0o600`), durably synced file, creating missing parents.
pub(crate) fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::{fs, io::Write, os::unix::fs::PermissionsExt};
    let parent = path
        .parent()
        .context("the storage file path has no directory")?;
    fs::create_dir_all(parent)?;
    let mode = fs::Permissions::from_mode(0o600);
    let mut file = seeddesk_atomic_file::Replacing::create_exact(path)?;
    file.file().set_permissions(mode.clone())?;
    file.write_all(bytes)?;
    file.commit_synced_with_permissions(mode)?;
    Ok(())
}
