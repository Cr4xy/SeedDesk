use anyhow::{bail, Context, Result};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionIdentity {
    pub(crate) user: String,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) home: PathBuf,
}
pub(crate) fn current_session_identity(home: &Path) -> Result<SessionIdentity> {
    if !home.is_absolute() {
        bail!("desktop HOME must be absolute");
    }
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let metadata = fs::symlink_metadata(home)
        .with_context(|| format!("inspect desktop HOME {}", home.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() || metadata.uid() != uid {
        bail!(
            "desktop HOME {} is not a real directory owned by UID {uid}",
            home.display()
        );
    }
    Ok(SessionIdentity {
        user: seeddesk::authentication::identity::by_uid(uid)?.user,
        uid,
        gid,
        home: home.to_path_buf(),
    })
}

/// The desktop identity of the account `uid`, as the system knows it: a
/// non-root account with a non-root primary group, an owned home at a
/// systemd-safe path, and the runtime directory its login gave it.
pub(crate) fn account_identity(uid: u32) -> Result<SessionIdentity> {
    if uid == 0 {
        bail!("SeedDesk never runs a desktop for root");
    }
    let account = seeddesk::authentication::identity::by_uid(uid)?;
    let user = account.user;
    if account.uid != uid
        || user == "root"
        || !seeddesk::authentication::identity::supported_name(&user)
    {
        bail!("the account for UID {uid} is not a valid non-root SeedDesk session user");
    }
    let gid = account.gid;
    if gid == 0 {
        bail!("desktop user {user:?} has the root primary group; SeedDesk requires a non-root desktop group");
    }
    let home = account.home;
    let home_text = home.to_str().context("desktop home is not UTF-8")?;
    if !home.is_absolute()
        || !home_text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'.'))
    {
        bail!(
            "desktop home {:?} is not an absolute systemd-safe path",
            home_text
        );
    }
    // Account preparation checks ownership and runtime access after the
    // credential drop. Fixed root callers consume only NSS metadata here.
    if unsafe { libc::geteuid() } != 0 {
        let home_metadata = fs::symlink_metadata(&home)
            .with_context(|| format!("desktop home {} is unavailable", home.display()))?;
        if !home_metadata.is_dir()
            || home_metadata.file_type().is_symlink()
            || home_metadata.uid() != uid
        {
            bail!(
                "desktop home {} is not a real directory owned by UID {uid}",
                home.display()
            );
        }
    }
    if unsafe { libc::geteuid() } != 0 {
        let runtime = PathBuf::from(format!("/run/user/{uid}"));
        let runtime_metadata = fs::metadata(&runtime).with_context(|| {
        format!(
            "desktop runtime directory {} is unavailable. Repair: restore the active logind desktop session. Verify: stat {}",
            runtime.display(),
            runtime.display()
        )
    })?;
        if !runtime_metadata.is_dir() || runtime_metadata.uid() != uid {
            bail!(
                "desktop runtime directory {} is not owned by UID {uid}",
                runtime.display()
            );
        }
    }
    Ok(SessionIdentity {
        user,
        uid,
        gid,
        home,
    })
}
