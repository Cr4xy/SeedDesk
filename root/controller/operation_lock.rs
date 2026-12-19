//! The operation lock is shared with the account, not a protected installation file.
use anyhow::{ensure, Context, Result};
use rustix::fs::{Mode, OFlags};
use std::{
    ffi::{CString, OsStr},
    fs::{File, OpenOptions, Permissions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Component, Path},
};

/// Whose the shared lock may be: root, which creates it, and the desktop
/// account, to which root hands it: the installed one or, before setup has
/// installed one, the account root acts for. That acting account's lock is
/// kept too, since setup gives the lock to the account it installs for. Anyone
/// else could open the lock, hold it for ever and write the acquisition record
/// readers show, so another owner's inode is refused and never locked, changed
/// or removed. Without an account only root's own inode is used.
#[derive(Clone, Copy)]
pub struct LockOwners {
    pub root: fn(u32) -> bool,
    pub account: Option<u32>,
    pub acting: Option<u32>,
}
impl LockOwners {
    /// Whom to hand an existing inode owned by `owner` to, if anyone.
    pub fn handover(self, owner: u32) -> Result<Option<u32>> {
        if self.account == Some(owner) {
            Ok(None)
        } else if (self.root)(owner) {
            Ok(self.account)
        } else if self.acting == Some(owner) {
            Ok(None)
        } else {
            anyhow::bail!(
                "SeedDesk's operation lock belongs to another account (UID {owner}), so SeedDesk \
                 cannot use it. Restart the computer, or remove {} as root, then try again.",
                crate::locations::LAUNCH_OPERATION_LOCK_PATH
            )
        }
    }
}

pub fn open(path: &Path, owners: LockOwners) -> Result<File> {
    let parent = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(
            path.parent()
                .context("SeedDesk's operation lock has no directory")?,
        )?;
    ensure!(
        parent.metadata()?.uid() == 0,
        "SeedDesk's operation lock directory is not root-owned."
    );
    let (file, _) = open_in(
        &parent,
        path.file_name()
            .context("SeedDesk's operation lock has no name")?,
        owners,
    )?;
    Ok(file)
}

/// The caller pins and verifies the host directory before handing it here.
/// Uninstall also uses this against its already verified scratch-root directory.
pub fn open_in(parent: &File, name: &OsStr, owners: LockOwners) -> Result<(File, bool)> {
    ensure!(
        parent.metadata()?.is_dir(),
        "SeedDesk's operation lock directory is not a directory."
    );
    ensure!(
        Path::new(name).components().count() == 1
            && matches!(
                Path::new(name).components().next(),
                Some(Component::Normal(_))
            ),
        "SeedDesk's operation lock name is invalid."
    );
    let name = CString::new(name.as_bytes())?;
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let open = |extra| -> io::Result<File> {
        Ok(rustix::fs::openat(
            parent,
            name.as_c_str(),
            flags | extra,
            Mode::from_raw_mode(0o600),
        )?
        .into())
    };
    // protected_regular forbids root's O_CREAT on another owner's existing file
    // in sticky /run/lock. Open first; only absence permits exclusive creation.
    let (file, created) = match open(OFlags::empty()) {
        Ok(file) => (file, false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match open(OFlags::CREATE | OFlags::EXCL) {
                Ok(file) => (file, true),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    (open(OFlags::empty())?, false)
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "SeedDesk's operation lock is not a regular file with one link."
    );
    // Hand the same inode over in place, owner before mode so the account can
    // open it throughout; neither change disturbs a lock already held on it,
    // by old or new SeedDesk.
    let handover = owners.handover(metadata.uid())?;
    if let Some(account) = handover {
        std::os::unix::fs::fchown(&file, Some(account), None)
            .context("give SeedDesk's operation lock to the desktop account")?;
    }
    if metadata.mode() & 0o7777 != 0o600 {
        file.set_permissions(Permissions::from_mode(0o600))
            .context("make SeedDesk's operation lock private")?;
    }
    let expected = handover.unwrap_or(metadata.uid());
    let metadata = file.metadata()?;
    ensure!(
        metadata.uid() == expected && metadata.mode() & 0o7777 == 0o600,
        "SeedDesk's operation lock did not become private to the desktop account."
    );
    Ok((file, created))
}
