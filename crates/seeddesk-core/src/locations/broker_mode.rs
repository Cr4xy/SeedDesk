//! Root-owned host launch authority. Account activation never selects root.
#[cfg(any(test, feature = "fault-injection"))]
use anyhow::ensure;
use anyhow::{Context, Result};
#[cfg(any(test, feature = "fault-injection"))]
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
};
use std::{fs::File, path::Path};

#[expect(
    dead_code,
    reason = "authority::read is the fixed-root entry; runtime uses read_paths with owner_is_immutable_root"
)]
#[path = "launch_mode.rs"]
pub(crate) mod authority;
pub use authority::{LaunchMode, MISSING_RECORD_GUIDANCE};
#[cfg(test)]
use std::io::Read;

/// Production has one fixed source of authority and no environment selector.
pub fn read() -> Result<LaunchMode> {
    account_selection(Path::new(authority::MODE))
}

/// Account readers also run inside user namespaces, where immutable root
/// ancestors are reported as the overflow UID. Fixed root programs retain
/// their literal root check in the initial namespace.
fn account_selection(mode: &Path) -> Result<LaunchMode> {
    authority::read_paths(mode, crate::system::owner_is_immutable_root).map_err(anyhow::Error::from)
        .context("SeedDesk's host launch record is unsafe or damaged. Repair /var/lib/seeddesk/broker-launch-mode-v1 before retrying; SeedDesk has not changed launch modes")
}

/// Open the parent through protected root-owned descriptors. Readers of fixed
/// host-package records use this without following account-owned ancestors.
pub fn open_protected_root_parent(path: &Path) -> Result<Option<File>> {
    Ok(authority::protected_parent(
        path,
        crate::system::owner_is_immutable_root,
    )?)
}

#[cfg(any(test, feature = "fault-injection"))]
fn writable_parent(path: &Path, owner: fn(u32) -> bool) -> Result<Option<File>> {
    Ok(authority::writable_parent(path, owner)?)
}
#[cfg(test)]
fn read_at(path: &Path, owner: fn(u32) -> bool) -> Result<LaunchMode> {
    Ok(authority::read_paths(path, owner)?)
}

/// Only fault fixtures publish host mode through the account runtime library.
/// Production publication belongs to the installed setup kit.
#[cfg(any(test, feature = "fault-injection"))]
pub fn publish_account_fixture() -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "only root can select account launch"
    );
    publish_at(
        Path::new(super::BROKER_LAUNCH_MODE_PATH),
        crate::system::owner_is_immutable_root,
    )
}

#[cfg(any(test, feature = "fault-injection"))]
fn publish_at(path: &Path, owner: fn(u32) -> bool) -> Result<()> {
    publish_bytes(path, owner, b"account-v1\n")
}

#[cfg(any(test, feature = "fault-injection"))]
fn publish_bytes(path: &Path, owner: fn(u32) -> bool, bytes: &[u8]) -> Result<()> {
    let parent = writable_parent(path, owner)?.context("host launch record parent is missing")?;
    let anchor = crate::runtime_installation::descriptor_path(&parent);
    let mut staged = tempfile::NamedTempFile::new_in(&anchor)?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    staged.write_all(bytes)?;
    let metadata = staged.as_file().metadata()?;
    ensure!(
        metadata.is_file()
            && owner(metadata.uid())
            && metadata.nlink() == 1
            && metadata.mode() & 0o7777 == 0o644,
        "unsafe staged host launch record"
    );
    staged.as_file().sync_all()?;
    staged.persist(anchor.join(path.file_name().context("host launch record name")?))?;
    parent.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn own(uid: u32) -> bool {
        uid == unsafe { libc::geteuid() }
    }

    /// Mutator publishes previews inside `unshare --user --map-current-user`, where root-owned
    /// `/usr` reads as the overflow UID. Guards against a literal root check rejecting the host's
    /// own ancestry.
    #[test]
    fn the_account_reader_accepts_root_ancestors_seen_from_a_user_namespace() {
        const CHILD: &str = "SEEDDESK_TEST_LAUNCH_MODE_IN_USER_NAMESPACE";
        let Some(witness) = std::env::var_os(CHILD) else {
            let witness = tempfile::tempdir().unwrap();
            let output = std::process::Command::new("/usr/bin/unshare")
                .args(["--user", "--map-current-user", "--"])
                .arg(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "locations::broker_mode::tests::the_account_reader_accepts_root_ancestors_seen_from_a_user_namespace",
                ])
                .env(CHILD, witness.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            // A filter that matched nothing would also succeed.
            assert_eq!(fs::read(witness.path().join("ran")).unwrap(), b"ran");
            return;
        };
        let absent = Path::new("/usr/lib/seeddesk-launch-mode-reader-fixture/mode");
        let refused = authority::read_paths(absent, |uid| uid == 0).unwrap_err();
        assert!(
            refused.to_string().contains("ancestry is not protected"),
            "{refused}"
        );
        assert_eq!(account_selection(absent).unwrap(), LaunchMode::Missing);
        seeddesk_atomic_file::write(Path::new(&witness).join("ran"), b"ran").unwrap();
    }

    #[test]
    fn readers_search_private_ancestors_without_listing_them() {
        let root = tempfile::tempdir().unwrap();
        let private = root.path().join("private");
        fs::create_dir(&private).unwrap();
        let mode = private.join("mode");
        publish_at(&mode, own).unwrap();
        struct RestorePermissions<'a>(&'a Path);
        impl Drop for RestorePermissions<'_> {
            fn drop(&mut self) {
                fs::set_permissions(self.0, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let _restore = RestorePermissions(&private);
        // Reproduce the account's search-only access to root-owned mode 0711
        // directories, without requiring a root fixture or changing credentials.
        fs::set_permissions(&private, fs::Permissions::from_mode(0o111)).unwrap();
        assert_eq!(read_at(&mode, own).unwrap(), LaunchMode::Account);
        assert_eq!(
            read_at(&private.join("missing"), own).unwrap(),
            LaunchMode::Missing
        );
        fs::set_permissions(&mode, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read_at(&mode, own).is_err());
    }

    #[test]
    fn a_missing_record_is_unconfigured_and_damage_never_downgrades() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mode");
        assert_eq!(read_at(&path, own).unwrap(), LaunchMode::Missing);
        seeddesk_atomic_file::write(&path, b"account-v1\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read_at(&path, own).unwrap(), LaunchMode::Account);
        for bytes in [
            b"legacy\n".as_slice(),
            b"account\n",
            b"",
            b"account-v1",
            b"account-v1\nlegacy\n",
        ] {
            seeddesk_atomic_file::write(&path, bytes).unwrap();
            assert!(read_at(&path, own).is_err());
        }
        seeddesk_atomic_file::write(&path, b"account-v1\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read_at(&path, own).is_err());
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(root.path().join("absent"), &path).unwrap();
        assert!(read_at(&path, own).is_err());
    }

    #[test]
    fn atomic_publication_is_exact_and_independent_of_an_old_record() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mode");
        seeddesk_atomic_file::write(&path, b"damaged").unwrap();
        let old = File::open(&path).unwrap();
        publish_at(&path, own).unwrap();
        assert_eq!(read_at(&path, own).unwrap(), LaunchMode::Account);
        let mut old_bytes = Vec::new();
        old.take(32).read_to_end(&mut old_bytes).unwrap();
        assert_eq!(old_bytes, b"damaged");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o644);
    }
}
