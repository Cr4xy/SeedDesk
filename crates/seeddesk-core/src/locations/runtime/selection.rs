//! Committed installation selection, independent of a caller's environment.
use super::*;
use crate::runtime_trust::{verify_entry, RuntimeEntry};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;

const MAX_RECEIPT_BYTES: u64 = 4096;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u32,
    uid: u32,
    artifact: (u64, u64),
    data: (u64, u64),
    artifact_nonce: String,
    rollback_nonce: Option<String>,
}

impl RuntimeLocations {
    /// Select only a verified account installation.
    pub fn from_host() -> Result<Self> {
        let mode = crate::locations::broker_mode::read()?;
        ensure!(
            mode == crate::locations::broker_mode::LaunchMode::Account,
            "{}",
            crate::locations::broker_mode::MISSING_RECORD_GUIDANCE
        );
        Self::for_uid(unsafe { libc::geteuid() })?.committed_account()
    }

    fn committed_account(&self) -> Result<Self> {
        self.verify_activation()?;
        Ok(self.clone())
    }

    fn activation_path(&self) -> PathBuf {
        self.private_root().join(RUNTIME_LAYOUT_RECEIPT_NAME)
    }

    fn installation_identity(&self) -> Result<Receipt> {
        let uid = self.uid();
        let identity = |path: &Path| -> Result<(u64, u64)> {
            verify_entry(self, path, RuntimeEntry::Directory)?;
            let metadata = fs::symlink_metadata(path)?;
            Ok((metadata.dev(), metadata.ino()))
        };
        Ok(Receipt {
            version: 1,
            uid,
            artifact: identity(&self.resolve(ARTIFACT_DIRECTORY))?,
            data: identity(&self.data_directory())?,
            artifact_nonce: self.artifact_nonce()?,
            rollback_nonce: None,
        })
    }

    fn artifact_nonce(&self) -> Result<String> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = self
            .resolve(ARTIFACT_DIRECTORY)
            .join(ACCOUNT_ARTIFACT_NONCE_NAME);
        verify_entry(self, &path, RuntimeEntry::RegularFile)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == self.uid()
                && metadata.nlink() == 1
                && metadata.mode() & 0o7777 == 0o600
                && metadata.len() == 32,
            "the installed runtime nonce is unsafe"
        );
        let mut bytes = Vec::new();
        file.take(33).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() == 32
                && bytes
                    .iter()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)),
            "the installed runtime nonce is malformed"
        );
        Ok(String::from_utf8(bytes)?)
    }

    pub fn verify_activation(&self) -> Result<()> {
        let path = self.activation_path();
        verify_entry(self, &path, RuntimeEntry::RegularFile)?;
        let root = crate::runtime_installation::open_directory(self.private_root())?;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(
                crate::runtime_installation::descriptor_path(&root)
                    .join(RUNTIME_LAYOUT_RECEIPT_NAME),
            )?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == self.uid()
                && metadata.nlink() == 1
                && metadata.mode() & 0o7777 == 0o600
                && metadata.len() <= MAX_RECEIPT_BYTES,
            "runtime activation receipt must be a bounded private account-owned regular file at mode 0600"
        );
        let mut bytes = Vec::new();
        file.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_RECEIPT_BYTES,
            "runtime activation receipt grew while reading"
        );
        let recorded: Receipt =
            serde_json::from_slice(&bytes).context("read runtime activation receipt")?;
        let current = self.installation_identity()?;
        // Skip comparing st_dev because Btrfs subvolumes (e.g. /home) get new device IDs across
        // reboots; nonce and inodes suffice.
        ensure!(
            recorded.version == 1
                && recorded.uid == current.uid
                && recorded.artifact.1 == current.artifact.1
                && recorded.data.1 == current.data.1
                && recorded.artifact_nonce == current.artifact_nonce,
            "runtime activation receipt does not name this committed installation and data"
        );
        for executable in [
            TRUSTED_CONTROLLER_PATH,
            BROKER_PATH,
            DESKTOP_WORKER_PATH,
            X_SERVER_PATH,
            SESSION_PROGRAM_PATH,
        ] {
            verify_entry(self, &self.resolve(executable), RuntimeEntry::Executable)?;
        }
        Ok(())
    }

    /// Account activation calls this after committing installation and
    /// migration, before starting account mode. Never publish a receipt for staging directories.
    pub fn publish_activation(&self) -> Result<()> {
        ensure!(
            self.uid() == unsafe { libc::geteuid() },
            "only the runtime account can publish activation"
        );
        // Retain the v1 field for older strict readers; root rollback is retired.
        let receipt = self.installation_identity()?;
        for executable in [
            TRUSTED_CONTROLLER_PATH,
            BROKER_PATH,
            DESKTOP_WORKER_PATH,
            X_SERVER_PATH,
            SESSION_PROGRAM_PATH,
        ] {
            verify_entry(self, &self.resolve(executable), RuntimeEntry::Executable)?;
        }
        // Installation already created the protected directories with explicit
        // modes. Anchor publication there without following any path aliases.
        let root = crate::runtime_installation::open_directory(self.private_root())?;
        let root_metadata = root.metadata()?;
        ensure!(
            root_metadata.uid() == receipt.uid && root_metadata.mode() & 0o022 == 0,
            "runtime activation directory must remain protected"
        );
        let anchor = crate::runtime_installation::descriptor_path(&root);
        let mut staged = tempfile::NamedTempFile::new_in(&anchor)?;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        staged.write_all(&serde_json::to_vec(&receipt)?)?;
        let metadata = staged.as_file().metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == receipt.uid
                && metadata.nlink() == 1
                && metadata.mode() & 0o7777 == 0o600,
            "runtime activation receipt must be a private account-owned file"
        );
        staged.as_file().sync_all()?;
        staged.persist(anchor.join(RUNTIME_LAYOUT_RECEIPT_NAME))?;
        root.sync_all().context("persist runtime activation")?;
        self.verify_activation()
    }

    /// Withdraw before replacing either committed directory. Replacement
    /// also invalidates its identity. Installation and rollback withdraw first;
    /// each prepared artifact has a nonce independent of filesystem inode reuse.
    pub fn withdraw_activation(&self) -> Result<()> {
        ensure!(
            self.uid() == unsafe { libc::geteuid() },
            "only the runtime account can withdraw activation"
        );
        let root = match crate::runtime_installation::open_directory(self.private_root()) {
            Ok(root) => root,
            Err(error)
                if error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                    matches!(
                        error.raw_os_error(),
                        Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)
                    )
                }) =>
            {
                return Ok(())
            }
            Err(error) => return Err(error),
        };
        let metadata = root.metadata()?;
        ensure!(
            metadata.uid() == self.uid() && metadata.mode() & 0o022 == 0,
            "unsafe activation withdrawal directory"
        );
        match fs::remove_file(
            crate::runtime_installation::descriptor_path(&root).join(RUNTIME_LAYOUT_RECEIPT_NAME),
        ) {
            Ok(()) => root.sync_all().context("persist activation withdrawal"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn installed(home: &Path) -> RuntimeLocations {
        fs::set_permissions(home, fs::Permissions::from_mode(0o700)).unwrap();
        let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home);
        crate::runtime_installation::prepare_storage(&layout).unwrap();
        for executable in [
            TRUSTED_CONTROLLER_PATH,
            BROKER_PATH,
            DESKTOP_WORKER_PATH,
            X_SERVER_PATH,
            SESSION_PROGRAM_PATH,
        ] {
            let path = layout.resolve(executable);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
            seeddesk_atomic_file::write(&path, b"fixture executable").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        crate::runtime_installation::write_private_file(
            layout
                .resolve(ARTIFACT_DIRECTORY)
                .join(ACCOUNT_ARTIFACT_NONCE_NAME),
            b"0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        layout
    }

    #[test]
    fn activation_ignores_retired_rollback_evidence_and_preserves_receipt_shape() {
        let home = tempfile::tempdir().unwrap();
        let layout = installed(home.path());
        layout.publish_activation().unwrap();
        let path = layout.activation_path();
        let mut receipt: Receipt = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(receipt.rollback_nonce, None);
        receipt.rollback_nonce = Some("0123456789abcdef0123456789abcdef".into());
        crate::runtime_installation::write_private_file(
            &path,
            serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        layout.verify_activation().unwrap();
        layout.publish_activation().unwrap();
        let receipt: Receipt = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(receipt.rollback_nonce, None);
    }

    #[test]
    fn predecessor_activation_does_not_require_a_new_sdscheduler_binary() {
        let home = tempfile::tempdir().unwrap();
        let layout = installed(home.path());
        assert!(!layout.resolve(SDSCHEDULER_PATH).exists());
        layout.publish_activation().unwrap();
        layout.verify_activation().unwrap();
        layout.withdraw_activation().unwrap();
        layout.publish_activation().unwrap();
        layout.verify_activation().unwrap();
    }

    #[test]
    fn activation_survives_a_btrfs_reboot_that_renumbers_the_home_device_but_not_a_replacement() {
        // On a Fedora 44 guest, /home is a Btrfs
        // subvolume whose device number went from 50 to 53 across a reboot.
        let home = tempfile::tempdir().unwrap();
        let layout = installed(home.path());
        layout.publish_activation().unwrap();
        let path = layout.activation_path();
        let published: Receipt = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let rewrite = |change: &dyn Fn(&mut Receipt)| {
            let mut receipt: Receipt =
                serde_json::from_slice(&serde_json::to_vec(&published).unwrap()).unwrap();
            change(&mut receipt);
            crate::runtime_installation::write_private_file(
                &path,
                serde_json::to_vec(&receipt).unwrap(),
            )
            .unwrap();
        };
        rewrite(&|receipt| {
            receipt.artifact.0 ^= 3;
            receipt.data.0 ^= 3;
        });
        layout.verify_activation().unwrap();
        for change in [
            &(|receipt: &mut Receipt| receipt.artifact.1 += 1) as &dyn Fn(&mut Receipt),
            &|receipt: &mut Receipt| receipt.data.1 += 1,
            &|receipt: &mut Receipt| {
                receipt.artifact_nonce = "fedcba9876543210fedcba9876543210".into()
            },
            &|receipt: &mut Receipt| receipt.uid += 1,
        ] {
            rewrite(change);
            assert!(layout.verify_activation().is_err());
        }
    }

    #[test]
    fn withdrawal_accepts_unreachable_storage_without_following_links() {
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
        layout.withdraw_activation().unwrap();
        assert!(!layout.private_root().exists());
        fs::create_dir_all(layout.private_root().parent().unwrap()).unwrap();
        layout.withdraw_activation().unwrap();
        assert!(!layout.private_root().exists());

        let other_home = tempfile::tempdir().unwrap();
        let other = installed(other_home.path());
        other.publish_activation().unwrap();
        let original = fs::read(other.activation_path()).unwrap();
        std::os::unix::fs::symlink(other.private_root(), layout.private_root()).unwrap();
        layout.withdraw_activation().unwrap();
        assert!(layout.verify_activation().is_err());
        assert_eq!(fs::read(other.activation_path()).unwrap(), original);
        other.verify_activation().unwrap();
    }

    #[test]
    fn every_non_directory_runtime_component_has_no_accepted_receipt_to_withdraw() {
        for part in [
            ".local",
            ".local/share",
            ".local/share/seeddesk",
            ".local/share/seeddesk/runtime",
        ] {
            for linked in [false, true] {
                let home = tempfile::tempdir().unwrap();
                let layout = installed(home.path());
                layout.publish_activation().unwrap();
                let original = fs::read(layout.activation_path()).unwrap();
                let path = home.path().join(part);
                let retained = home.path().join("retained");
                fs::rename(&path, &retained).unwrap();
                if linked {
                    std::os::unix::fs::symlink(&retained, &path).unwrap();
                } else {
                    seeddesk_atomic_file::write(&path, b"not a directory").unwrap();
                }
                assert!(layout.verify_activation().is_err(), "accepted {part}");
                layout.withdraw_activation().unwrap();
                fs::remove_file(&path).unwrap();
                fs::rename(&retained, &path).unwrap();
                assert_eq!(fs::read(layout.activation_path()).unwrap(), original);
                layout.verify_activation().unwrap();
            }
        }
    }
    #[test]
    fn activation_writes_preserve_private_modes_under_login_umasks() {
        if let Ok(mode) = std::env::var("SEEDDESK_TEST_ACTIVATION_UMASK") {
            unsafe {
                libc::umask(u32::from_str_radix(&mode, 8).unwrap());
            }
        } else {
            // umask is process-wide: each fixture runs alone in a child.
            for mode in ["002", "022"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "locations::runtime::selection::tests::activation_writes_preserve_private_modes_under_login_umasks", "--nocapture"])
                    .env("SEEDDESK_TEST_ACTIVATION_UMASK", mode)
                    .output().unwrap();
                assert!(output.status.success(), "umask {mode}: {output:?}");
                assert!(String::from_utf8_lossy(&output.stdout)
                    .contains(&format!("activation publisher verified under umask {mode}")));
            }
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let layout = installed(home.path());
        for directory in layout
            .private_root()
            .ancestors()
            .take_while(|directory| directory.starts_with(home.path()))
        {
            assert_eq!(fs::metadata(directory).unwrap().mode() & 0o777, 0o700);
        }
        for _ in 0..2 {
            layout.publish_activation().unwrap();
            layout.verify_activation().unwrap();
            assert_eq!(
                fs::metadata(layout.activation_path()).unwrap().mode() & 0o7777,
                0o600
            );
        }
        layout.withdraw_activation().unwrap();
        assert!(!layout.activation_path().exists());
        assert!(layout.committed_account().is_err());
        layout.withdraw_activation().unwrap();
        layout.publish_activation().unwrap();
        layout.verify_activation().unwrap();
        for directory in [layout.private_root().to_path_buf(), layout.data_directory()] {
            assert_eq!(fs::metadata(directory).unwrap().mode() & 0o777, 0o700);
        }
        println!(
            "activation publisher verified under umask {}",
            std::env::var("SEEDDESK_TEST_ACTIVATION_UMASK").unwrap()
        );
    }

    #[test]
    fn committed_receipt_selects_account_and_replacement_invalidates_it() {
        let home = tempfile::tempdir().unwrap();
        let layout = installed(home.path());
        assert!(layout.committed_account().is_err());
        layout.publish_activation().unwrap();
        assert_eq!(layout.committed_account().unwrap(), layout);
        assert!(RuntimeLocations::session_selection(layout.clone(), Some("legacy")).is_err());
        assert!(RuntimeLocations::session_selection(layout.clone(), None).is_err());
        assert_eq!(
            RuntimeLocations::session_selection(layout.clone(), Some("account-v1")).unwrap(),
            layout
        );
        for directory in [layout.resolve(ARTIFACT_DIRECTORY), layout.data_directory()] {
            let old = layout.private_root().join("old-directory");
            fs::rename(&directory, &old).unwrap();
            fs::create_dir(&directory).unwrap();
            assert!(layout.committed_account().is_err());
            fs::remove_dir(&directory).unwrap();
            fs::rename(&old, &directory).unwrap();
            assert_eq!(layout.committed_account().unwrap(), layout);
        }
        layout.withdraw_activation().unwrap();
        assert!(layout.committed_account().is_err());
    }

    #[test]
    fn an_artifact_nonce_prevents_receipt_revival_with_the_same_directory_inode() {
        let home = tempfile::tempdir().unwrap();
        let layout = installed(home.path());
        layout.publish_activation().unwrap();
        let nonce = layout
            .resolve(ARTIFACT_DIRECTORY)
            .join(ACCOUNT_ARTIFACT_NONCE_NAME);
        crate::runtime_installation::write_private_file(
            &nonce,
            b"fedcba9876543210fedcba9876543210",
        )
        .unwrap();
        assert!(layout.verify_activation().is_err());
        layout.publish_activation().unwrap();
        layout.verify_activation().unwrap();
        crate::runtime_installation::write_private_file(&nonce, b"invalid").unwrap();
        assert!(layout.verify_activation().is_err());
    }

    #[test]
    fn unsafe_or_foreign_receipts_and_installed_entries_refuse_selection() {
        let home = tempfile::tempdir().unwrap();
        let layout = installed(home.path());
        layout.publish_activation().unwrap();
        let path = layout.activation_path();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(layout.verify_activation().is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut receipt = layout.installation_identity().unwrap();
        receipt.uid += 1;
        seeddesk_atomic_file::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert!(layout.committed_account().is_err());
        layout.publish_activation().unwrap();
        let broker = layout.resolve(BROKER_PATH);
        fs::set_permissions(&broker, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(layout.committed_account().is_err());
        fs::set_permissions(&broker, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&broker, &path).unwrap();
        assert!(layout.committed_account().is_err());
    }

    #[test]
    fn activation_receipt_requires_exact_private_mode_and_refuses_special_files_and_links() {
        let home = tempfile::tempdir().unwrap();
        let layout = installed(home.path());
        layout.publish_activation().unwrap();
        let path = layout.activation_path();
        for mode in [0o644, 0o400, 0o1600, 0o660] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(layout.verify_activation().is_err(), "mode {mode:o}");
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        layout.verify_activation().unwrap();
        let link = home.path().join("external-link");
        fs::hard_link(&path, &link).unwrap();
        assert!(layout.verify_activation().is_err());
        fs::remove_file(&link).unwrap();
        fs::remove_file(&path).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(layout.verify_activation().is_err());
    }
}
