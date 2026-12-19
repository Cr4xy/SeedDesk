//! Session-owned staged data, independent of the public Request and launcher.
//!
//! Registered launches share the spawner's session /tmp
//! (root/spawner/mounts.rs::prepare_session). Nothing empties that /tmp when
//! the session ends: what stays there is removed only by the host's own /tmp
//! cleanup, usually at boot. A published/uncertain batch is left in place, not
//! removed here, and stays until that cleanup. There is no new daemon, timer or
//! broker operation. This lifetime is usable only after the helper's exact
//! execution domain and the consumer's file view have been authenticated.
use super::{
    attachments::{Batch, Error},
    owned_directory::{self, Object},
    publication::Fence,
    MAX_ATTACHMENTS,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{Read, Write},
    os::{
        fd::OwnedFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
};

// Six JSON bytes per raw basename byte, sixteen NAME_MAX basenames, generated
// folder names, object identities and fixed-size binding: under 32 KiB. No
// subject/body/recipient or attachment content is stored in this receipt.
const MAX_RECEIPT_BYTES: u64 = 32 * 1024;

/// Authenticated generation-policy digest binding broker/helper/caller incarnation, parent,
/// recipe/transport, token, and envelope.
/// Shape/equality never establish authority; this leaf cannot manufacture or reauthorize it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub operation: [u8; 16],
    pub context: [u8; 32],
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attachment {
    relative: Vec<u8>,
    object: Object,
    bytes: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

/// Read-only custody evidence, not a delivery receipt. Retain this exact value
/// in the authenticated operation; never trust a fresh manifest from disk as an
/// authority or a reason to redispatch. Paths remain byte strings throughout.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    version: u32,
    component: String,
    directory: Object,
    binding: Binding,
    bytes: u64,
    attachments: Vec<Attachment>,
    file_view: Option<crate::file_view::Reference>,
}
impl Receipt {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    pub fn binding(&self) -> Binding {
        self.binding
    }
    pub fn file_view(&self) -> Option<&crate::file_view::Reference> {
        self.file_view.as_ref()
    }
}

/// Native adapter only: construction proves storage facts, not session/caller identity;
/// authenticate the broker launch domain before using /tmp.
/// Never substitute TMPDIR or a public caller's pathname.
pub struct SessionTemporary {
    directory: Arc<File>,
    path: PathBuf,
}
impl SessionTemporary {
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_fixture(path: &Path) -> Result<Self, Error> {
        // The fixture owns this directory. This bypasses only host filesystem
        // classification, and supplies no session-domain/runtime evidence.
        Self::open_with(path, |_| Ok(()))
    }

    pub fn open() -> Result<Self, Error> {
        Self::open_with(Path::new("/tmp"), |directory| {
            let metadata = directory
                .metadata()
                .map_err(|_| Error::StorageUnavailable)?;
            if metadata.mode() & 0o7777 != 0o1777
                || !seeddesk_core::system::owner_is_immutable_root(metadata.uid())
            {
                return Err(Error::StorageUnavailable);
            }
            seeddesk_core::system::require_writable_local_disk(directory)
                .map_err(|_| Error::StorageUnavailable)
        })
    }

    fn open_with(
        path: &Path,
        validate: impl FnOnce(&File) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let directory = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(|_| Error::StorageUnavailable)?;
        validate(&directory)?;
        Ok(Self {
            directory: Arc::new(directory),
            path: path.into(),
        })
    }

    pub fn stage(
        &self,
        files: Vec<OwnedFd>,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Batch, Error> {
        self.revalidate_root()?;
        let batch = Batch::stage_pinned(&self.path, self.directory.clone(), files, cancelled)?;
        self.revalidate_root()?;
        Ok(batch)
    }

    fn revalidate_root(&self) -> Result<(), Error> {
        let named = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&self.path)
            .map_err(|_| Error::Changed)?;
        if Object::of(&named).map_err(|_| Error::Changed)?
            != Object::of(&self.directory).map_err(|_| Error::Changed)?
        {
            return Err(Error::Changed);
        }
        Ok(())
    }

    pub fn prepare(&self, batch: Batch, binding: Binding, fence: Fence) -> Result<Custody, Error> {
        self.revalidate_root()?;
        if batch
            .directory
            .parent_object()
            .map_err(|_| Error::StorageUnavailable)?
            != Object::of(&self.directory).map_err(|_| Error::StorageUnavailable)?
        {
            return Err(Error::Changed);
        }
        let custody = Custody::prepare(batch, binding, fence)?;
        self.revalidate_root()?;
        Ok(custody)
    }

    /// Probe exact persisted custody after a lost reply/reload, without copying,
    /// launching, renewing activation, granting access or changing a default.
    pub fn verify(&self, expected: &Receipt) -> Result<Vec<PathBuf>, Error> {
        self.revalidate_root()?;
        let suffix = expected
            .component
            .strip_prefix("compose-")
            .ok_or(Error::Changed)?;
        if suffix.len() != 32
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || expected.version != 2
            || expected.attachments.len() > MAX_ATTACHMENTS
            || expected.attachments.is_empty() != expected.file_view.is_none()
        {
            return Err(Error::Changed);
        }
        let name = CString::new(expected.component.as_str()).map_err(|_| Error::Changed)?;
        let directory =
            owned_directory::open(&self.directory, &name, libc::O_RDONLY | libc::O_DIRECTORY)
                .map_err(|_| Error::Changed)?;
        if Object::of(&directory).map_err(|_| Error::Changed)? != expected.directory {
            return Err(Error::Changed);
        }
        let file = owned_directory::open(&directory, c"receipt.json", libc::O_RDONLY)
            .map_err(|_| Error::Changed)?;
        if !file.metadata().map_err(|_| Error::Changed)?.is_file() {
            return Err(Error::Changed);
        }
        let mut bytes = Vec::new();
        file.take(MAX_RECEIPT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Changed)?;
        if bytes.len() as u64 > MAX_RECEIPT_BYTES
            || serde_json::from_slice::<Receipt>(&bytes).map_err(|_| Error::Changed)? != *expected
        {
            return Err(Error::Changed);
        }
        let mut paths = Vec::with_capacity(expected.attachments.len());
        let mut total = 0u64;
        for (index, attachment) in expected.attachments.iter().enumerate() {
            let prefix = format!("{index}/");
            let name = attachment
                .relative
                .strip_prefix(prefix.as_bytes())
                .ok_or(Error::Changed)?;
            if name.is_empty()
                || name.len() > 255
                || name.contains(&b'/')
                || name == b"."
                || name == b".."
            {
                return Err(Error::Changed);
            }
            let folder = CString::new(index.to_string()).unwrap();
            let folder =
                owned_directory::open(&directory, &folder, libc::O_RDONLY | libc::O_DIRECTORY)
                    .map_err(|_| Error::Changed)?;
            let name = CString::new(name).map_err(|_| Error::Changed)?;
            let file = owned_directory::open(&folder, &name, libc::O_RDONLY)
                .map_err(|_| Error::Changed)?;
            let metadata = file.metadata().map_err(|_| Error::Changed)?;
            // SAFETY: geteuid reads the helper's account identity.
            if !metadata.is_file()
                || metadata.mode() & 0o7777 != 0o400
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.nlink() != 1
                || metadata.len() != attachment.bytes
                || (metadata.mtime(), metadata.mtime_nsec()) != attachment.modified
                || (metadata.ctime(), metadata.ctime_nsec()) != attachment.changed
                || Object::of(&file).map_err(|_| Error::Changed)? != attachment.object
            {
                return Err(Error::Changed);
            }
            total = total.checked_add(metadata.len()).ok_or(Error::Changed)?;
            paths.push(
                self.path
                    .join(&expected.component)
                    .join(OsStr::from_bytes(&attachment.relative)),
            );
        }
        if total != expected.bytes {
            return Err(Error::Changed);
        }
        if let Some(reference) = &expected.file_view {
            crate::file_view::Verified::for_self(reference).map_err(|_| Error::Changed)?;
        }
        self.revalidate_root()?;
        Ok(paths)
    }
}

pub struct Custody {
    batch: Batch,
    receipt: Receipt,
    fence: Fence,
}
impl Custody {
    /// Establish custody before acquiring the fence's unique publication ticket.
    /// A process crash even before publication leaves the batch to the host's /tmp cleanup.
    fn prepare(mut batch: Batch, binding: Binding, fence: Fence) -> Result<Self, Error> {
        batch.revalidate()?;
        let attachments = batch
            .files()
            .iter()
            .zip(batch.paths())
            .map(|(file, path)| {
                let metadata = file.metadata().map_err(|_| Error::Changed)?;
                Ok(Attachment {
                    relative: path
                        .strip_prefix(batch.directory.path())
                        .map_err(|_| Error::Changed)?
                        .as_os_str()
                        .as_bytes()
                        .to_vec(),
                    object: Object::of(file).map_err(|_| Error::Changed)?,
                    bytes: metadata.len(),
                    modified: (metadata.mtime(), metadata.mtime_nsec()),
                    changed: (metadata.ctime(), metadata.ctime_nsec()),
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let file_view = if batch.files().is_empty() {
            None
        } else {
            let manifest = crate::file_view::Manifest::capture(batch.paths(), batch.files())
                .and_then(|manifest| manifest.encode())
                .map_err(|_| Error::Changed)?;
            let mut file = batch
                .directory
                .create_file_view()
                .map_err(|_| Error::StorageUnavailable)?;
            file.write_all(&manifest)
                .map_err(|_| Error::StorageUnavailable)?;
            file.set_permissions(fs::Permissions::from_mode(0o400))
                .map_err(|_| Error::StorageUnavailable)?;
            Some(
                crate::file_view::Reference::seal(
                    &batch.directory.path().join("file-view.json"),
                    &file,
                )
                .map_err(|_| Error::Changed)?,
            )
        };
        let receipt = Receipt {
            version: 2,
            component: batch
                .directory
                .component()
                .to_str()
                .map_err(|_| Error::Changed)?
                .into(),
            directory: batch.directory.object(),
            binding,
            bytes: batch.bytes(),
            attachments,
            file_view,
        };
        let bytes = serde_json::to_vec(&receipt).map_err(|_| Error::StorageUnavailable)?;
        if bytes.len() as u64 > MAX_RECEIPT_BYTES {
            return Err(Error::StorageUnavailable);
        }
        let mut file = batch
            .directory
            .create_receipt()
            .map_err(|_| Error::StorageUnavailable)?;
        file.write_all(&bytes)
            .map_err(|_| Error::StorageUnavailable)?;
        file.set_permissions(fs::Permissions::from_mode(0o400))
            .map_err(|_| Error::StorageUnavailable)?;
        batch.revalidate()?;
        Ok(Self {
            batch,
            receipt,
            fence,
        })
    }
    pub fn receipt(&self) -> &Receipt {
        &self.receipt
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn uris(&self) -> Vec<String> {
        self.batch.uris()
    }
    pub fn revalidate(&self) -> Result<(), Error> {
        self.batch.revalidate()
    }
}
impl Drop for Custody {
    fn drop(&mut self) {
        // This atomic retirement forbids a late publication after cleanup.
        // Otherwise /tmp's existing session owner retains the files even after
        // helper/caller exit. Close, Response and launcher exit are irrelevant.
        if !self.fence.claim_rollback() {
            self.batch.directory.retain();
        }
    }
}

#[cfg(test)]
#[path = "email_custody_tests.rs"]
mod tests;
