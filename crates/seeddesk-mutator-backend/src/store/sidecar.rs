use super::*;
use crate::{diagnostic_line, sync_directory};
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const CHAT_SIDECAR_SCHEMA: u32 = 2;
/// More than a session or owner sidecar can honestly hold. Both carry one
/// small JSON object with internal identifiers, never user content.
pub const MAX_CHAT_SIDECAR_BYTES: u64 = 4096;
#[derive(Debug, Default)]
pub struct SidecarDurabilityState {
    /// A namespace mutation has committed in memory but its directory sync
    /// failed. The description is diagnostic only; one later successful
    /// directory sync durably fences every earlier mutation in this store.
    pub pending: Option<String>,
}

/// A visible namespace commit is not undone by a later failed durability
/// fence. This receipt describes metadata only, never build acceptance.
#[derive(Debug)]
pub enum PublicationOutcome {
    NotCommitted(anyhow::Error),
    Committed(PublicationDurability),
}

#[derive(Debug)]
pub enum PublicationDurability {
    Fenced,
    Pending(String),
}

impl PublicationOutcome {
    fn logical_result(self) -> Result<()> {
        match self {
            Self::NotCommitted(error) => Err(error),
            Self::Committed(_) => Ok(()),
        }
    }

    pub fn require_durable(self) -> Result<()> {
        match self {
            Self::NotCommitted(error) => Err(error),
            Self::Committed(PublicationDurability::Fenced) => Ok(()),
            Self::Committed(PublicationDurability::Pending(problem)) => bail!("{problem}"),
        }
    }

    /// Preserve an unconditional shared-directory fence at irreversible
    /// boundaries, even when this process's publication was already fenced.
    pub(super) fn fence_with(self, fence: impl FnOnce() -> Result<()>) -> Self {
        match self {
            Self::NotCommitted(_) => self,
            Self::Committed(_) => Self::Committed(match fence() {
                Ok(()) => PublicationDurability::Fenced,
                Err(error) => PublicationDurability::Pending(format!("{error:#}")),
            }),
        }
    }
}

/// Whether a staged sidecar's own bytes are fenced to the device before the
/// rename that publishes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StagedSidecarFence {
    /// Fsync staged bytes before rename so a crash never leaves a name pointing at unwritten
    /// blocks; required for all user-written or event-recording sidecars.
    BeforePublication,
    /// Skip per-file fsync to batch with one directory sync; only safe when loss/truncation
    /// degrades harmlessly to default.
    WithTheDirectory,
}
pub(super) trait ValidatedSidecar: serde::Serialize + serde::de::DeserializeOwned {
    const SUFFIX: &'static str;
    const MAX_BYTES: u64 = MAX_CHAT_SIDECAR_BYTES;
    const REMOVE_LABEL: &'static str = "chat sidecar";

    fn validate_sidecar(&self) -> Result<()>;

    fn oversize_error() -> String {
        format!("chat sidecar exceeds its {} byte limit", Self::MAX_BYTES)
    }
}

/// Open an existing regular file owned by this account without following
/// symlinks. Returns `Ok(None)` when absent.
pub(super) fn open_owned_sidecar(
    path: &Path,
    label: &str,
) -> Result<Option<(fs::File, fs::Metadata)>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("open {label}")),
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect {label}"))?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
        "{label} must be a regular file owned by this user"
    );
    Ok(Some((file, metadata)))
}

/// Best-effort bounded read of an owned regular sidecar, returning `None` on
/// absence, foreign ownership, non-regular file, or I/O error.
pub(super) fn read_owned_sidecar_bytes(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let (file, _) = open_owned_sidecar(path, "").ok()??;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

impl ChatStore {
    /// Atomically replace a sidecar via private temp file + rename so polling readers never observe
    /// partial writes and concurrent writers leave one complete file.
    pub fn replace_sidecar(&self, path: &Path, contents: &[u8]) -> Result<()> {
        self.replace_sidecar_observed(path, contents, |directory| {
            sync_directory(directory, "chat sidecar directory")
        })
    }

    pub fn replace_sidecar_observed(
        &self,
        path: &Path,
        contents: &[u8],
        sync_after_commit: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        self.replace_sidecar_outcome_observed(path, contents, sync_after_commit)
            .logical_result()
    }

    pub(super) fn replace_sidecar_outcome(
        &self,
        path: &Path,
        contents: &[u8],
    ) -> PublicationOutcome {
        self.replace_sidecar_outcome_observed(path, contents, |directory| {
            sync_directory(directory, "chat sidecar directory")
        })
    }

    pub(super) fn replace_sidecar_outcome_observed(
        &self,
        path: &Path,
        contents: &[u8],
        sync_after_commit: impl FnOnce(&Path) -> Result<()>,
    ) -> PublicationOutcome {
        match self.stage_sidecar(path, contents, StagedSidecarFence::BeforePublication) {
            Ok(temporary) => {
                self.publish_staged_sidecar_outcome(path, temporary, sync_after_commit)
            }
            Err(error) => PublicationOutcome::NotCommitted(error),
        }
    }

    /// Stream user-content JSON into its private stage, without retaining a second encoded copy.
    /// Callers run this on the filesystem worker or the isolated chat host.
    pub fn replace_content_json(&self, path: &Path, value: &impl serde::Serialize) -> Result<()> {
        let temporary =
            self.stage_sidecar_with(path, StagedSidecarFence::BeforePublication, |file| {
                let mut writer = io::BufWriter::new(file);
                serde_json::to_writer(&mut writer, value).context("encode saved content")?;
                writer.flush().context("flush saved content")
            })?;
        self.publish_staged_sidecar(path, temporary, |directory| {
            sync_directory(directory, "chat sidecar directory")
        })
    }

    fn publish_staged_sidecar(
        &self,
        path: &Path,
        temporary: PathBuf,
        sync_after_commit: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        self.publish_staged_sidecar_outcome(path, temporary, sync_after_commit)
            .logical_result()
    }

    fn publish_staged_sidecar_outcome(
        &self,
        path: &Path,
        temporary: PathBuf,
        sync_after_commit: impl FnOnce(&Path) -> Result<()>,
    ) -> PublicationOutcome {
        let mut durability = self
            .sidecar_durability
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(error) = fs::rename(&temporary, path)
            .with_context(|| format!("publish chat sidecar {}", path.display()))
        {
            drop(durability);
            let _ = fs::remove_file(&temporary);
            return PublicationOutcome::NotCommitted(error);
        }
        // Hold durability lock from rename through directory fsync so an older successful sync
        // cannot clear a newer failed sync's pending barrier.
        let fenced = Self::settle_sidecar_directory_sync_locked(
            &mut durability,
            format!("replace {}", path.display()),
            sync_after_commit(&self.directory),
        );
        PublicationOutcome::Committed(fenced)
    }

    /// Batch-publish chat position sidecars with one directory fence (no per-file fsync) to avoid
    /// multi-second UI stalls when renumbering hundreds of chats on drag or fan-out.
    /// Safe because each file holds only a validated decimal position that falls back to creation
    /// order on crash, and per-file fsyncs would not make multi-file renumbering atomic anyway.
    pub(super) fn replace_arrangement_sidecars(
        &self,
        writes: &[(PathBuf, Vec<u8>)],
    ) -> Vec<Result<()>> {
        self.replace_arrangement_sidecars_observed(writes, |directory| {
            sync_directory(directory, "chat sidecar directory")
        })
    }

    pub fn replace_arrangement_sidecars_observed(
        &self,
        writes: &[(PathBuf, Vec<u8>)],
        sync_after_commit: impl FnOnce(&Path) -> Result<()>,
    ) -> Vec<Result<()>> {
        // An arrangement that moved no chat is not a mutation and does not
        // reach for the mutation-order lock.
        if writes.is_empty() {
            return Vec::new();
        }
        // Staging is not a commit, so it runs before the mutation-order lock
        // is taken and leaves other sidecar writers alone until the renames.
        let staged: Vec<Result<PathBuf>> = writes
            .iter()
            .map(|(path, contents)| {
                self.stage_sidecar(path, contents, StagedSidecarFence::WithTheDirectory)
            })
            .collect();
        let mut durability = self
            .sidecar_durability
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut published = 0usize;
        let stored: Vec<Result<()>> = staged
            .into_iter()
            .zip(writes)
            .map(|(staged, (path, _))| {
                let temporary = staged?;
                match fs::rename(&temporary, path)
                    .with_context(|| format!("publish chat sidecar {}", path.display()))
                {
                    Ok(()) => {
                        published += 1;
                        Ok(())
                    }
                    Err(error) => {
                        let _ = fs::remove_file(&temporary);
                        Err(error)
                    }
                }
            })
            .collect();
        // Hold the mutation-order lock across all renames and the single directory fence that
        // settles them; skip fencing if nothing was published.
        if published > 0 {
            Self::settle_sidecar_directory_sync_locked(
                &mut durability,
                format!("arrange {published} chat positions"),
                sync_after_commit(&self.directory),
            );
        }
        stored
    }

    fn stage_sidecar(
        &self,
        path: &Path,
        contents: &[u8],
        fence: StagedSidecarFence,
    ) -> Result<PathBuf> {
        self.stage_sidecar_with(path, fence, |file| {
            file.write_all(contents).context("write chat sidecar")
        })
    }

    fn stage_sidecar_with(
        &self,
        path: &Path,
        fence: StagedSidecarFence,
        write: impl FnOnce(&mut fs::File) -> Result<()>,
    ) -> Result<PathBuf> {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("a chat sidecar path names a file")?;
        ensure!(
            path.parent() == Some(self.directory.as_path()),
            "a chat sidecar must live directly in the chat store"
        );
        let temporary = self.directory.join(format!(
            ".{name}.sidecar-{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&temporary)
            .with_context(|| format!("create chat sidecar stage {}", temporary.display()))?;
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect chat sidecar stage {}", temporary.display()))?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1,
            "chat sidecar stage {} is not a private owned regular file",
            temporary.display()
        );
        let prepared = write(&mut file)
            .and_then(|()| match fence {
                StagedSidecarFence::BeforePublication => {
                    file.sync_all().context("sync chat sidecar")
                }
                StagedSidecarFence::WithTheDirectory => Ok(()),
            })
            .with_context(|| format!("write chat sidecar {}", temporary.display()));
        if let Err(error) = prepared {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        let opened = file
            .metadata()
            .with_context(|| format!("reinspect chat sidecar stage {}", temporary.display()))?;
        let named = fs::symlink_metadata(&temporary).with_context(|| {
            format!("reinspect chat sidecar stage name {}", temporary.display())
        })?;
        ensure!(
            opened.is_file()
                && opened.uid() == unsafe { libc::geteuid() }
                && opened.nlink() == 1
                && named.is_file()
                && !named.file_type().is_symlink()
                && named.dev() == opened.dev()
                && named.ino() == opened.ino(),
            "chat sidecar stage {} was replaced before publication",
            temporary.display()
        );
        Ok(temporary)
    }

    pub fn remove_sidecar(&self, path: &Path, label: &str) -> Result<()> {
        self.remove_sidecar_outcome(path, label).logical_result()
    }

    pub(super) fn remove_sidecar_outcome(&self, path: &Path, label: &str) -> PublicationOutcome {
        let mut durability = self
            .sidecar_durability
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return PublicationOutcome::NotCommitted(
                    anyhow::Error::new(error).context(format!("remove {label} {}", path.display())),
                )
            }
        }
        // Sync even after ENOENT: a previous attempt may have completed the
        // unlink and failed only this durability fence. Treating the retry as
        // already done would allow a power loss to resurrect spent state.
        let fenced = Self::settle_sidecar_directory_sync_locked(
            &mut durability,
            format!("remove {label} {}", path.display()),
            sync_directory(&self.directory, "chat sidecar removal"),
        );
        PublicationOutcome::Committed(fenced)
    }

    /// Fsync the chat store directory after an external rename/removal; records any sync failure to
    /// settle on the next fence rather than failing the already-committed change.
    pub fn fence_sidecar_directory(&self, operation: &str) {
        let mut durability = self
            .sidecar_durability
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::settle_sidecar_directory_sync_locked(
            &mut durability,
            operation.to_owned(),
            sync_directory(&self.directory, "chat sidecar directory"),
        );
    }

    fn settle_sidecar_directory_sync_locked(
        durability: &mut SidecarDurabilityState,
        operation: String,
        result: Result<()>,
    ) -> PublicationDurability {
        match result {
            Ok(()) => {
                durability.pending = None;
                PublicationDurability::Fenced
            }
            Err(error) => {
                let detail = format!("{operation}: {error:#}");
                durability.pending = Some(detail.clone());
                let _ = diagnostic_line(format!(
                    "mutator_sidecar_directory_sync_deferred reason={}\n",
                    serde_json::to_string(&detail).unwrap_or_default()
                ));
                PublicationDurability::Pending(detail)
            }
        }
    }

    /// Unconditional sync: a prior process may have renamed and crashed before fsyncing, leaving no
    /// in-memory pending bit.
    pub fn ensure_sidecars_durable(&self) -> Result<()> {
        self.ensure_sidecars_durable_observed(|directory| {
            sync_directory(directory, "pending chat sidecar mutations")
        })
    }

    pub fn ensure_sidecars_durable_observed(
        &self,
        sync_pending: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let mut durability = self
            .sidecar_durability
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = durability.pending.clone();
        match sync_pending(&self.directory) {
            Ok(()) => {
                durability.pending = None;
                Ok(())
            }
            Err(error) => match pending {
                Some(pending) => Err(error)
                    .with_context(|| format!("sidecar durability remains pending after {pending}")),
                None => Err(error)
                    .context("could not fence sidecar mutations left by another Mutator process"),
            },
        }
    }

    /// Every chat holding a sidecar with this suffix, in identity order. A
    /// name that is not a chat's identity before the suffix is left out.
    pub(super) fn list_sidecar_chats(&self, suffix: &str) -> Result<Vec<String>> {
        let mut identities = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(identity) = name.to_str().and_then(|name| name.strip_suffix(suffix)) {
                if crate::is_chat_identity(identity) {
                    identities.push(identity.to_owned());
                }
            }
        }
        identities.sort();
        Ok(identities)
    }

    /// Read one of a chat's small JSON sidecars. `Ok(None)` means the chat has
    /// none; a sidecar that exists but cannot be trusted is an error, because
    /// acting on a half-understood one would run the wrong conversation.
    pub(super) fn read_sidecar<T: serde::de::DeserializeOwned>(
        &self,
        path: &Path,
    ) -> Result<Option<T>> {
        self.read_sidecar_within(path, MAX_CHAT_SIDECAR_BYTES)
    }

    /// [`Self::read_sidecar`] for a sidecar whose own bound, derived from what
    /// its fields may hold, is larger than [`MAX_CHAT_SIDECAR_BYTES`].
    pub(super) fn read_sidecar_within<T: serde::de::DeserializeOwned>(
        &self,
        path: &Path,
        limit: u64,
    ) -> Result<Option<T>> {
        let label = format!("chat sidecar {}", path.display());
        let Some((file, metadata)) = open_owned_sidecar(path, &label)? else {
            return Ok(None);
        };
        if metadata.len() > limit {
            bail!(
                "chat sidecar {} exceeds its {limit} byte limit",
                path.display()
            );
        }
        let mut bytes = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .with_context(|| format!("read {label}"))?;
        if bytes.len() as u64 > limit {
            bail!(
                "chat sidecar {} exceeds its {limit} byte limit",
                path.display()
            );
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("parse {label}"))
    }

    pub(super) fn validated_sidecar_path<T: ValidatedSidecar>(&self, identity: &str) -> PathBuf {
        self.directory.join(format!("{identity}{}", T::SUFFIX))
    }

    pub(super) fn read_validated_sidecar<T: ValidatedSidecar>(
        &self,
        identity: &str,
    ) -> Result<Option<T>> {
        crate::validate_chat_identity(identity)?;
        let record: Option<T> =
            self.read_sidecar_within(&self.validated_sidecar_path::<T>(identity), T::MAX_BYTES)?;
        if let Some(record) = &record {
            record.validate_sidecar()?;
        }
        Ok(record)
    }

    pub(super) fn encode_validated_sidecar<T: ValidatedSidecar>(record: &T) -> Result<Vec<u8>> {
        record.validate_sidecar()?;
        let bytes = serde_json::to_vec(record)?;
        ensure!(
            bytes.len() as u64 <= T::MAX_BYTES,
            "{}",
            T::oversize_error()
        );
        Ok(bytes)
    }

    pub(super) fn replace_validated_sidecar_outcome<T: ValidatedSidecar>(
        &self,
        identity: &str,
        record: &T,
    ) -> PublicationOutcome {
        let encoded = (|| -> Result<Vec<u8>> {
            crate::validate_chat_identity(identity)?;
            Self::encode_validated_sidecar(record)
        })();
        match encoded {
            Err(error) => PublicationOutcome::NotCommitted(error),
            Ok(bytes) => {
                self.replace_sidecar_outcome(&self.validated_sidecar_path::<T>(identity), &bytes)
            }
        }
    }

    pub(super) fn remove_validated_sidecar_outcome<T: ValidatedSidecar>(
        &self,
        identity: &str,
    ) -> PublicationOutcome {
        if let Err(error) = crate::validate_chat_identity(identity) {
            return PublicationOutcome::NotCommitted(error);
        }
        self.remove_sidecar_outcome(&self.validated_sidecar_path::<T>(identity), T::REMOVE_LABEL)
    }

    pub(super) fn write_validated_sidecar<T: ValidatedSidecar>(
        &self,
        identity: &str,
        record: &T,
        notify: bool,
    ) -> Result<()> {
        crate::validate_chat_identity(identity)?;
        let bytes = Self::encode_validated_sidecar(record)?;
        self.replace_sidecar(&self.validated_sidecar_path::<T>(identity), &bytes)?;
        self.ensure_sidecars_durable()?;
        if notify {
            self.publish_chat_change(identity);
        }
        Ok(())
    }

    pub(super) fn clear_validated_sidecar<T: ValidatedSidecar>(
        &self,
        identity: &str,
        notify: bool,
    ) -> Result<()> {
        crate::validate_chat_identity(identity)?;
        self.remove_sidecar(&self.validated_sidecar_path::<T>(identity), T::REMOVE_LABEL)?;
        self.ensure_sidecars_durable()?;
        if notify {
            self.publish_chat_change(identity);
        }
        Ok(())
    }

    pub(super) fn write_marker_sidecar(
        &self,
        identity: &str,
        path: &Path,
        present: bool,
        label: &str,
    ) -> Result<()> {
        if present {
            self.replace_sidecar(path, b"")?;
        } else {
            self.remove_sidecar(path, label)?;
        }
        self.publish_chat_change(identity);
        Ok(())
    }
}
