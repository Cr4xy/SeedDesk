//! Install provenance and account host checks share the installation footprint table.
#[path = "footprint_table.rs"]
mod shared;
use anyhow::{ensure, Context, Result};
pub(crate) use shared::*;
use std::fs::{self, File};
#[cfg(test)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
#[cfg(test)]
use std::process::Command;

/// Controller launch lock serializes updates; alternate roots are test-only.
pub(crate) struct Installer {
    root: PathBuf,
    build: String,
    record: InstallRecord,
    trusted_owner: fn(u32) -> bool,
    record_writable: bool,
    provenance_lost: bool,
}

impl Installer {
    pub(crate) fn new(root: &Path, build: &str) -> Result<Self> {
        Self::with_owner(root, build, seeddesk::owner_is_immutable_root)
    }

    pub(crate) fn with_owner(
        root: &Path,
        build: &str,
        trusted_owner: fn(u32) -> bool,
    ) -> Result<Self> {
        ensure!(root.is_absolute(), "installation root must be absolute");
        seeddesk::desktop_protocol::validate_build_identity(build)?;
        validate_entries(FOOTPRINT)?;
        let private = private_root()?;
        let mut installer = Self {
            root: root.to_owned(),
            build: build.to_owned(),
            record: empty_record(),
            trusted_owner,
            record_writable: true,
            provenance_lost: false,
        };
        let private_path = installer.path(private.path)?;
        let origin = match fs::symlink_metadata(&private_path) {
            Ok(_) => Origin::PredatesRecord,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Origin::Created,
            Err(error) => return Err(error).context("inspect private installation root"),
        };
        installer.ensure_directory(private.path)?;
        installer.read_provenance();
        installer.update(private.path, origin, WriteState::Complete, None);
        Ok(installer)
    }

    fn read_provenance(&mut self) {
        let result = (|| -> Result<()> {
            let path = self.path(RECORD_PATH)?;
            // A retained bad record is also a durable warning that first
            // observations were lost. Never claim creation after that loss.
            self.provenance_lost = fs::read_dir(path.parent().context("record has no parent")?)?
                .collect::<std::io::Result<Vec<_>>>()?
                .iter()
                .any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(CORRUPT_PREFIX)
                });
            match load_record(&path, self.trusted_owner)? {
                LoadedRecord::Current(record) => self.record = record,
                LoadedRecord::Newer(version) => {
                    self.record_writable = false;
                    eprintln!("SeedDesk warning: the install record uses newer version {version}. It will be left untouched; Use the matching newer controller to inspect or uninstall it.");
                }
                LoadedRecord::Corrupt(error) => {
                    self.provenance_lost = true;
                    let backups = fs::read_dir(path.parent().context("record has no parent")?)?
                        .collect::<std::io::Result<Vec<_>>>()?
                        .iter()
                        .filter(|entry| {
                            entry
                                .file_name()
                                .as_encoded_bytes()
                                .starts_with(CORRUPT_PREFIX.as_bytes())
                        })
                        .count();
                    ensure!(backups < MAX_CORRUPT_RECORD_BACKUPS,
                        "{MAX_CORRUPT_RECORD_BACKUPS} damaged install record backups already exist. Inspect them before removing them; the damaged current record is left untouched");
                    let backup = path.with_file_name(format!(
                        "{CORRUPT_PREFIX}{}",
                        uuid::Uuid::new_v4().simple()
                    ));
                    fs::rename(&path, &backup).context("keep the damaged install record aside")?;
                    // Sync the backup before publishing a replacement record.
                    File::open(path.parent().context("record has no parent")?)?.sync_all()?;
                    eprintln!("SeedDesk warning: the install record is damaged ({error:#}). Kept it at {}. Ownership remains conservative; inspect the backup before uninstalling.", backup.display());
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.record_writable = false;
            self.provenance_lost = true;
            eprintln!("SeedDesk warning: install provenance could not be read or preserved: {error:#}. No replacement record will be saved. Check {private_root} permissions and free space before uninstalling.", private_root = seeddesk::locations::PRIVATE_ROOT);
        }
    }

    pub(crate) fn path(&self, absolute: &str) -> Result<PathBuf> {
        let path = Path::new(absolute);
        ensure!(
            path.is_absolute()
                && path
                    .components()
                    .all(|part| matches!(part, Component::RootDir | Component::Normal(_))),
            "invalid footprint path"
        );
        Ok(self.root.join(path.strip_prefix("/")?))
    }

    /// Check every traversed component; fixture roots fence all filesystem I/O.
    pub(crate) fn ensure_directory(&self, absolute: &str) -> Result<()> {
        check_directory(&self.root, absolute, self.trusted_owner, true).map(|_| ())
    }

    fn update(&mut self, path: &str, origin: Origin, state: WriteState, sha256: Option<String>) {
        let origin = self
            .record
            .entries
            .get(path)
            .map_or(origin, |old| old.origin);
        let origin = if self.provenance_lost {
            Origin::PredatesRecord
        } else {
            origin
        };
        self.record.entries.insert(
            path.to_owned(),
            RecordedEntry {
                origin,
                state,
                sha256,
                build: self.build.to_owned(),
            },
        );
        if !self.record_writable {
            return;
        }
        let result = (|| -> Result<()> {
            atomic_write(
                &self.path(RECORD_PATH)?,
                &serde_json::to_vec_pretty(&self.record)?,
                0o600,
            )
            .context("persist SeedDesk install provenance")
        })();
        if let Err(error) = result {
            // Do not publish a later complete receipt after a failed
            // write-ahead observation. The existing record stays conservative.
            self.record_writable = false;
            eprintln!("SeedDesk warning: install provenance could not be saved: {error:#}. Check {private_root} permissions and free space before uninstalling.", private_root = seeddesk::locations::PRIVATE_ROOT);
        }
    }

    #[cfg(test)]
    pub(crate) fn install_unlock_policy(&self) -> Result<()> {
        // Once the package owns publication, runtime launches only verify.
        // The explicit sudo host step is the only policy refresh writer.
        if self.root == Path::new("/")
            && Path::new("/usr/lib/seeddesk/unlock/default-service").exists()
        {
            if !crate::process::status(
                Command::new("/usr/lib/seeddesk/spawner/seeddesk-spawner")
                    .arg("--unlock-policy-status"),
            ) {
                eprintln!("SeedDesk's private unlock policy needs refreshing. Logins continue; run sudo make run-fast, or configure /etc/pam.d/seeddesk-unlock.");
            }
            return Ok(());
        }
        seeddesk::authentication::install_default_service_at(&self.root, unsafe { libc::geteuid() })
            .map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn verify_executable(&self, absolute: &str) -> Result<()> {
        if self.root == Path::new("/") {
            return crate::trust::verify_stable_system_executable(
                Path::new(absolute),
                "installed SeedDesk executable",
            );
        }
        let path = self.path(absolute)?;
        check_directory(
            &self.root,
            Path::new(absolute)
                .parent()
                .context("executable has no parent")?
                .to_str()
                .context("invalid parent")?,
            self.trusted_owner,
            false,
        )?;
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && (self.trusted_owner)(metadata.uid())
                && metadata.mode() & 0o022 == 0
                && metadata.mode() & 0o111 != 0,
            "{} is not a protected installed executable",
            path.display()
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "footprint_tests.rs"]
mod tests;
