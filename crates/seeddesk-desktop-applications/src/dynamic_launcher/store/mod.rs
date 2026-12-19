//! Unprivileged, ownership-checked launcher publication. This module knows no
//! catalog or authorization policy; metadata is an opaque caller snapshot.
//!
//! A complete immutable revision precedes publication. The exported symlink is
//! created exclusively once and never overwritten by replacement. Only the
//! private `current` link switches. Reads and mutations share one kernel lock;
//! callers must run these blocking operations away from the desktop event loop.
//! There is no startup scan, clock, periodic writer, or recursive deletion.

mod fs;
#[cfg(test)]
mod tests;

use fs::Dir;
use seeddesk_core::lock_diagnostics::{
    publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockMode, LockProvenance,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub const MAX_METADATA_BYTES: usize = 32 * 1024;
pub const MAX_PNG_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ENTRY_BYTES: usize = 64 * 1024;
pub const MAX_INSTALLATIONS: usize = 4096;
pub const MAX_REVISIONS: usize = 16;
pub const MAX_STAGED_ICONS: usize = 32;
/// Logical file bytes and observed allocated data share this aggregate limit.
/// Filesystem metadata overhead is additional and bounded by the object cap.
pub const MAX_STORE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_STORE_OBJECTS: usize = 8192;
const PRIVATE: &str = "seeddesk-dynamic-launchers";
const MAX_RECEIPT_BYTES: usize = 256 * 1024;

#[derive(Debug)]
pub enum StoreError {
    InvalidInput,
    NotFound,
    /// A destination, ownership receipt, revision, or linkage disagrees.
    Conflict,
    Capacity,
    Render(String),
    /// No publication point was crossed by this call. A complete abandoned
    /// revision can remain; callers may discard a known revision explicitly.
    Io(io::Error),
}
impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput => f.write_str("invalid launcher store input"),
            Self::NotFound => f.write_str("owned launcher was not found"),
            Self::Conflict => f.write_str("launcher ownership or destination changed"),
            Self::Capacity => f.write_str("launcher store capacity reached"),
            Self::Render(e) => write!(f, "render launcher: {e}"),
            Self::Io(e) => write!(f, "launcher store: {e}"),
        }
    }
}
impl std::error::Error for StoreError {}
impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::AlreadyExists
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::InvalidData => Self::Conflict,
            io::ErrorKind::StorageFull => Self::Capacity,
            _ => Self::Io(e),
        }
    }
}
type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Copy)]
pub struct InstallationId<'a> {
    /// Opaque stable owner and installation keys, at most 256 UTF-8 bytes each.
    pub owner: &'a str,
    pub installation_key: &'a str,
    pub app_id: &'a str,
    pub desktop_file_id: &'a str,
}
pub struct InstallRequest<'a> {
    pub id: InstallationId<'a>,
    pub metadata: &'a [u8],
    /// Already decoded and bounded by the caller; this layer checks size and signature.
    pub png: &'a [u8],
    /// None creates exclusively; replacement requires the exact current revision.
    pub expected_revision: Option<&'a Revision>,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Revision(String);
impl Revision {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    fn valid(&self) -> bool {
        self.0.strip_prefix("r-").is_some_and(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// A complete private current revision exists, but the public export is absent.
    Prepared,
    Published,
    Removed,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// Durability of the publication/removal point; cleanup has its own issue.
pub enum Durability {
    Synced,
    NeedsSync,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiptIssue {
    ExportUnavailable,
    DirectorySync,
    CleanupPending,
    /// A concurrent replacement was captured and could not be restored without
    /// overwriting another object; its bytes remain in the private slot.
    ForeignObjectRetained,
}
#[derive(Clone, Debug)]
pub struct MutationReceipt {
    pub revision: Revision,
    pub phase: Phase,
    pub durability: Durability,
    pub issue: Option<ReceiptIssue>,
}
#[derive(Debug)]
pub struct OwnedBundle {
    pub revision: Revision,
    pub phase: Phase,
    pub entry: String,
    pub icon_path: PathBuf,
    pub png: Vec<u8>,
    pub metadata: Vec<u8>,
    pointer: LinkStamp,
}
/// Receipt metadata only. No entry/icon payload is read or decoded. Sizes are
/// bounded reservation hints; the later full read must verify the exact
/// revision/content again before returning bytes or executing anything.
pub struct OwnedDescription {
    pub revision: Revision,
    pub phase: Phase,
    pub entry_bytes: u32,
    pub icon_bytes: u32,
    pub metadata: Vec<u8>,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Identity {
    owner: String,
    key: String,
    app_id: String,
    desktop_file_id: String,
}
impl Identity {
    fn new(id: InstallationId<'_>) -> Result<Self> {
        let safe = |s: &str, max| {
            !s.is_empty()
                && s.len() <= max
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && s.as_bytes()[0].is_ascii_alphanumeric()
        };
        if id.owner.is_empty()
            || id.owner.len() > 256
            || id.installation_key.is_empty()
            || id.installation_key.len() > 256
            || !safe(id.app_id, 255)
            || !safe(id.desktop_file_id, 255)
            || !id.desktop_file_id.ends_with(".desktop")
        {
            return Err(StoreError::InvalidInput);
        }
        Ok(Self {
            owner: id.owner.into(),
            key: id.installation_key.into(),
            app_id: id.app_id.into(),
            desktop_file_id: id.desktop_file_id.into(),
        })
    }
    fn slot(&self) -> String {
        format!(
            "{}-{}",
            seeddesk_core::digest::hex(seeddesk_core::digest::sha256(self.owner.as_bytes())),
            seeddesk_core::digest::hex(seeddesk_core::digest::sha256(
                &serde_json::to_vec(self).expect("serialize bounded launcher identity"),
            ))
        )
    }
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
    digest: [u8; 32],
}
impl Stamp {
    fn new(meta: &std::fs::Metadata, bytes: &[u8]) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime: meta.mtime(),
            mtime_ns: meta.mtime_nsec(),
            ctime: meta.ctime(),
            ctime_ns: meta.ctime_nsec(),
            digest: seeddesk_core::digest::sha256(bytes),
        }
    }
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct LinkStamp {
    dev: u64,
    ino: u64,
    uid: u32,
}
impl LinkStamp {
    fn at(dir: &Dir, name: &str) -> Result<Self> {
        let st = dir.stat(name)?;
        // SAFETY: geteuid has no preconditions.
        if st.st_mode & libc::S_IFMT != libc::S_IFLNK || st.st_uid != unsafe { libc::geteuid() } {
            return Err(StoreError::Conflict);
        }
        Ok(Self {
            dev: st.st_dev,
            ino: st.st_ino,
            uid: st.st_uid,
        })
    }
}
#[derive(Deserialize, Serialize)]
struct OwnerReceipt {
    schema: u32,
    identity: Identity,
    export: LinkStamp,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RemovalReceipt {
    schema: u32,
    identity: Identity,
    revision: Revision,
    pointer: LinkStamp,
}
#[derive(Deserialize, Serialize)]
struct BundleReceipt {
    schema: u32,
    identity: Identity,
    revision: Revision,
    entry: Stamp,
    icon: Stamp,
    pointer: LinkStamp,
    metadata: Vec<u8>,
}
/// A receipt is a reference, never authorization. The staging store reconfirms
/// the inode, UID, size and digest before returning or discarding the bytes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IconReceipt {
    id: String,
    stamp: Stamp,
}
impl IconReceipt {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn digest(&self) -> [u8; 32] {
        self.stamp.digest
    }
    pub fn encoded_length(&self) -> u64 {
        self.stamp.len
    }
    fn valid(&self) -> bool {
        self.id.len() == 32
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }
}

pub struct OwnedStore {
    root: PathBuf,
    private: Dir,
    slots: Dir,
    staged: Dir,
    applications: Dir,
    #[cfg(test)]
    failure: std::sync::Mutex<Option<FailurePoint>>,
}
#[derive(Clone, Copy, Eq, PartialEq)]
enum FailurePoint {
    BeforePublication,
    PointerSync,
    ExportSync,
    RemovalSync,
    Cleanup,
}
impl OwnedStore {
    pub fn data_root(&self) -> &Path {
        &self.root
    }

    fn reserve_capacity(&self, bytes: u64, objects: usize) -> Result<()> {
        let mut remaining = MAX_STORE_OBJECTS;
        let used = self.private.charged_bytes(&mut remaining, 3)?;
        if objects > remaining
            || used
                .checked_add(bytes)
                .is_none_or(|total| total > MAX_STORE_BYTES)
        {
            return Err(StoreError::Capacity);
        }
        Ok(())
    }
    /// The caller supplies the session's trusted absolute data root. Every
    /// component is opened without following links. No environment is read.
    pub fn open(data_root: &Path) -> Result<Self> {
        if data_root.as_os_str().len() > 2048 {
            return Err(StoreError::InvalidInput);
        }
        let root = Dir::absolute(data_root)?;
        let private = root.ensure(PRIVATE, 0o700)?;
        private.private()?;
        let slots = private.ensure("installations", 0o700)?;
        let staged = private.ensure("icons", 0o700)?;
        slots.private()?;
        staged.private()?;
        let applications = root.ensure("applications", 0o755)?;
        Ok(Self {
            root: data_root.to_owned(),
            private,
            slots,
            staged,
            applications,
            #[cfg(test)]
            failure: std::sync::Mutex::new(None),
        })
    }
    fn lock(&self) -> Result<HeldFlock> {
        // Reconfirm cached absolute paths still match our pinned directory FDs.
        let root = Dir::absolute(&self.root)?;
        let private = root.child(PRIVATE)?;
        if !private.same(&self.private)?
            || !root.child("applications")?.same(&self.applications)?
            || !private.child("installations")?.same(&self.slots)?
            || !private.child("icons")?.same(&self.staged)?
        {
            return Err(StoreError::Conflict);
        }
        private.private()?;
        let mut file = self.private.lock_file()?;
        let meta = file.metadata()?;
        let purpose = CrossProcessLockPurpose::DynamicLauncherStore;
        let held = loop {
            match HeldFlock::acquire(file, LockMode::Exclusive, false, purpose)? {
                Ok(held) => break held,
                Err((again, _)) => file = again,
            }
        };
        let named = self.private.stat("store.lock")?;
        if named.st_dev != meta.dev() || named.st_ino != meta.ino() {
            return Err(StoreError::Conflict);
        }
        publish_lock_context(
            held.file(),
            purpose,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
        )?;
        Ok(held)
    }
    fn checkpoint(&self, point: FailurePoint) -> io::Result<()> {
        #[cfg(test)]
        {
            let mut failure = self.failure.lock().expect("test failure injection lock");
            if *failure == Some(point) {
                *failure = None;
                return Err(io::Error::other("injected store failure"));
            }
        }
        let _ = point;
        Ok(())
    }
    fn slot_path(&self, id: &Identity) -> PathBuf {
        self.root
            .join(PRIVATE)
            .join("installations")
            .join(id.slot())
    }
    fn export_target(&self, id: &Identity) -> PathBuf {
        self.slot_path(id).join("current/entry.desktop")
    }
    fn ownership(&self, slot: &Dir, id: &Identity) -> Result<OwnerReceipt> {
        slot.private()?;
        let (bytes, _) = slot.read("owner", 4096)?;
        let owner: OwnerReceipt =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::Conflict)?;
        if owner.schema != 1 || owner.identity != *id {
            return Err(StoreError::Conflict);
        }
        self.exact_link(slot, "export-proof", id, &owner.export)?;
        Ok(owner)
    }
    fn exact_link(&self, dir: &Dir, name: &str, id: &Identity, stamp: &LinkStamp) -> Result<()> {
        if LinkStamp::at(dir, name)? != *stamp || dir.read_link(name)? != self.export_target(id) {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }
    fn exact_export(&self, id: &Identity) -> Result<bool> {
        let slot = self.slots.child(&id.slot())?;
        let owner = self.ownership(&slot, id)?;
        match self.applications.stat(&id.desktop_file_id) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
            Ok(_) => {
                self.exact_link(&self.applications, &id.desktop_file_id, id, &owner.export)?;
                Ok(true)
            }
        }
    }
    fn current(&self, slot: &Dir) -> Result<Option<Revision>> {
        match slot.read_link("current") {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
            Ok(target) => {
                LinkStamp::at(slot, "current")?;
                let revision = Revision(target.to_str().ok_or(StoreError::Conflict)?.into());
                if !revision.valid() {
                    return Err(StoreError::Conflict);
                }
                Ok(Some(revision))
            }
        }
    }
    fn removal_proof(
        &self,
        slot: &Dir,
        id: &Identity,
        expected: &Revision,
    ) -> Result<RemovalReceipt> {
        let (bytes, _) = slot.read("removed", 4096)?;
        let proof: RemovalReceipt =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::Conflict)?;
        if proof.schema != 1
            || proof.identity != *id
            || proof.revision != *expected
            || LinkStamp::at(slot, "removal-pointer")? != proof.pointer
            || slot.read_link("removal-pointer")? != Path::new(expected.as_str())
        {
            return Err(StoreError::Conflict);
        }
        Ok(proof)
    }
    /// Keep exact revision evidence after cleanup has removed `current`.
    /// Unreceipted debris is retained; an expected revision supplied by a
    /// caller is never itself evidence that the revision was removed.
    fn retain_removal_proof(&self, slot: &Dir, id: &Identity, expected: &Revision) -> Result<()> {
        match slot.stat("removed") {
            Ok(_) => {
                self.removal_proof(slot, id, expected)?;
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        if self.current(slot)?.as_ref() != Some(expected) {
            return Err(StoreError::Conflict);
        }
        // An additional user object prevents deletion, but does not invalidate
        // the exact owned revision evidence retained before cleanup begins.
        let receipt = self.check_revision(slot, id, expected, true)?;
        if LinkStamp::at(slot, "current")? != receipt.pointer {
            return Err(StoreError::Conflict);
        }
        match slot.hard_link("current", slot, "removal-pointer") {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
        if LinkStamp::at(slot, "removal-pointer")? != receipt.pointer
            || slot.read_link("removal-pointer")? != Path::new(expected.as_str())
        {
            return Err(StoreError::Conflict);
        }
        slot.write(
            "removed",
            &serde_json::to_vec(&RemovalReceipt {
                schema: 1,
                identity: id.clone(),
                revision: expected.clone(),
                pointer: receipt.pointer,
            })
            .map_err(|_| StoreError::InvalidInput)?,
        )?;
        slot.sync()?;
        Ok(())
    }
    fn bundle_receipt(
        &self,
        slot: &Dir,
        id: &Identity,
        revision: &Revision,
    ) -> Result<(Dir, BundleReceipt)> {
        if !revision.valid() {
            return Err(StoreError::InvalidInput);
        }
        let dir = slot.child(revision.as_str())?;
        let (encoded, _) = dir.read("receipt", MAX_RECEIPT_BYTES)?;
        let receipt: BundleReceipt =
            serde_json::from_slice(&encoded).map_err(|_| StoreError::Conflict)?;
        if receipt.schema != 1
            || receipt.identity != *id
            || receipt.revision != *revision
            || receipt.metadata.len() > MAX_METADATA_BYTES
            || !(1..=MAX_ENTRY_BYTES as u64).contains(&receipt.entry.len)
            || !(1..=MAX_PNG_BYTES as u64).contains(&receipt.icon.len)
        {
            return Err(StoreError::Conflict);
        }
        if LinkStamp::at(&dir, "pointer")? != receipt.pointer
            || dir.read_link("pointer")? != Path::new(revision.as_str())
        {
            return Err(StoreError::Conflict);
        }
        Ok((dir, receipt))
    }
    fn revision(&self, slot: &Dir, id: &Identity, revision: &Revision) -> Result<OwnedBundle> {
        let (dir, receipt) = self.bundle_receipt(slot, id, revision)?;
        let (entry, em) = dir.read("entry.desktop", MAX_ENTRY_BYTES)?;
        let (png, im) = dir.read("icon.png", MAX_PNG_BYTES)?;
        if Stamp::new(&em, &entry) != receipt.entry || Stamp::new(&im, &png) != receipt.icon {
            return Err(StoreError::Conflict);
        }
        Ok(OwnedBundle {
            revision: revision.clone(),
            phase: Phase::Prepared,
            entry: String::from_utf8(entry).map_err(|_| StoreError::Conflict)?,
            icon_path: self.slot_path(id).join(revision.as_str()).join("icon.png"),
            png,
            metadata: receipt.metadata,
            pointer: receipt.pointer,
        })
    }
    pub fn read(&self, id: InstallationId<'_>) -> Result<OwnedBundle> {
        let id = Identity::new(id)?;
        let _lock = self.lock()?;
        self.read_inner(&id)
    }
    pub fn describe(&self, id: InstallationId<'_>) -> Result<OwnedDescription> {
        let id = Identity::new(id)?;
        let _lock = self.lock()?;
        let slot = self.slots.child(&id.slot())?;
        let owner = self.ownership(&slot, &id)?;
        let revision = self.current(&slot)?.ok_or(StoreError::NotFound)?;
        let (_, receipt) = self.bundle_receipt(&slot, &id, &revision)?;
        if LinkStamp::at(&slot, "current")? != receipt.pointer {
            return Err(StoreError::Conflict);
        }
        let phase = self.phase(&slot, &id, &owner)?;
        Ok(OwnedDescription {
            revision,
            phase,
            entry_bytes: receipt.entry.len as u32,
            icon_bytes: receipt.icon.len as u32,
            metadata: receipt.metadata,
        })
    }
    /// Exact retained removal evidence also works after known partial cleanup
    /// removed `current`. It is never inferred from a caller-supplied revision.
    pub fn removed_revision(&self, id: InstallationId<'_>) -> Result<Revision> {
        let id = Identity::new(id)?;
        let _lock = self.lock()?;
        let slot = self.slots.child(&id.slot())?;
        slot.private()?;
        let (bytes, _) = slot.read("removed", 4096)?;
        let proof: RemovalReceipt =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::Conflict)?;
        if !proof.revision.valid() {
            return Err(StoreError::Conflict);
        }
        self.removal_proof(&slot, &id, &proof.revision)?;
        Ok(proof.revision)
    }
    fn phase(&self, slot: &Dir, id: &Identity, owner: &OwnerReceipt) -> Result<Phase> {
        if self.exact_export(id)? {
            Ok(Phase::Published)
        } else if slot.stat("detached-export").is_ok() {
            self.exact_link(slot, "detached-export", id, &owner.export)?;
            Ok(Phase::Removed)
        } else {
            Ok(Phase::Prepared)
        }
    }
    fn read_inner(&self, id: &Identity) -> Result<OwnedBundle> {
        let slot = self.slots.child(&id.slot())?;
        let owner = self.ownership(&slot, id)?;
        let revision = self.current(&slot)?.ok_or(StoreError::NotFound)?;
        let mut bundle = self.revision(&slot, id, &revision)?;
        if LinkStamp::at(&slot, "current")? != bundle.pointer {
            return Err(StoreError::Conflict);
        }
        bundle.phase = self.phase(&slot, id, &owner)?;
        Ok(bundle)
    }
    pub fn install<F, E>(
        &self,
        request: InstallRequest<'_>,
        render_entry: F,
    ) -> Result<MutationReceipt>
    where
        F: FnOnce(&Path) -> std::result::Result<String, E>,
        E: fmt::Display,
    {
        let id = Identity::new(request.id)?;
        if request.metadata.len() > MAX_METADATA_BYTES || !valid_png(request.png) {
            return Err(StoreError::InvalidInput);
        }
        let _lock = self.lock()?;
        let slot_name = id.slot();
        let existing = match self.slots.child(&slot_name) {
            Ok(slot) => Some(slot),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(expected) = request.expected_revision {
            let old = self.read_inner(&id)?;
            if old.revision != *expected || old.phase != Phase::Published {
                return Err(StoreError::Conflict);
            }
        } else {
            // Neither an existing private identity nor a public collision is
            // authority to replace. Failed initial staging is reclaimed explicitly.
            if let Some(slot) = &existing {
                let owner = self.ownership(slot, &id)?;
                if self.current(slot)?.is_some() {
                    return Err(StoreError::Conflict);
                }
                self.exact_link(slot, "export", &id, &owner.export)?;
            }
            match self.applications.stat(&id.desktop_file_id) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
                Ok(_) => return Err(StoreError::Conflict),
            }
            if existing.is_none()
                && self.slots.entries(MAX_INSTALLATIONS)?.len() >= MAX_INSTALLATIONS
            {
                return Err(StoreError::Capacity);
            }
        }
        let revision = Revision(format!("r-{}", uuid::Uuid::new_v4().simple()));
        let icon_path = self.slot_path(&id).join(revision.as_str()).join("icon.png");
        let entry = render_entry(&icon_path).map_err(|e| StoreError::Render(e.to_string()))?;
        if entry.is_empty() || entry.len() > MAX_ENTRY_BYTES || entry.contains('\0') {
            return Err(StoreError::InvalidInput);
        }
        // Count staged icons, old revisions, and debris under the publication lock while keeping
        // recovery, reads, and removal available at capacity.
        // Never auto-sweep old icon paths that readers may still hold.
        self.reserve_capacity(
            request.png.len() as u64 + entry.len() as u64 + MAX_RECEIPT_BYTES as u64 + 64 * 1024,
            16,
        )?;
        let slot = match existing {
            Some(slot) => slot,
            None => {
                self.slots.mkdir(&slot_name, 0o700)?;
                self.slots.sync()?;
                let slot = self.slots.child(&slot_name)?;
                slot.link("export", &self.export_target(&id))?;
                slot.hard_link("export", &slot, "export-proof")?;
                let owner = OwnerReceipt {
                    schema: 1,
                    identity: id.clone(),
                    export: LinkStamp::at(&slot, "export")?,
                };
                slot.write(
                    "owner",
                    &serde_json::to_vec(&owner).map_err(|_| StoreError::InvalidInput)?,
                )?;
                slot.sync()?;
                slot
            }
        };
        if slot.entries(MAX_REVISIONS + 8)?.len() >= MAX_REVISIONS + 3 {
            return Err(StoreError::Capacity);
        }
        slot.mkdir(revision.as_str(), 0o700)?;
        let dir = slot.child(revision.as_str())?;
        let icon = dir.write("icon.png", request.png)?;
        let entry_meta = dir.write("entry.desktop", entry.as_bytes())?;
        let next = format!("next-{}", &revision.as_str()[2..]);
        slot.link(&next, Path::new(revision.as_str()))?;
        slot.hard_link(&next, &dir, "pointer")?;
        let receipt = BundleReceipt {
            schema: 1,
            identity: id.clone(),
            revision: revision.clone(),
            entry: Stamp::new(&entry_meta, entry.as_bytes()),
            icon: Stamp::new(&icon, request.png),
            pointer: LinkStamp::at(&dir, "pointer")?,
            metadata: request.metadata.to_vec(),
        };
        let encoded = serde_json::to_vec(&receipt).map_err(|_| StoreError::InvalidInput)?;
        dir.write("receipt", &encoded)?;
        dir.sync()?;
        slot.sync()?;
        self.checkpoint(FailurePoint::BeforePublication)?;
        // Reconfirm export linkage after rendering (which is outside store policy).
        if let Some(expected) = request.expected_revision {
            let old = self.read_inner(&id)?;
            if old.revision != *expected || old.phase != Phase::Published {
                return Err(StoreError::Conflict);
            }
        }
        slot.move_to(&next, &slot, "current", request.expected_revision.is_some())?;
        let phase = if request.expected_revision.is_some() {
            Phase::Published
        } else {
            Phase::Prepared
        };
        let mut outcome = MutationReceipt {
            revision,
            phase,
            durability: Durability::Synced,
            issue: None,
        };
        if self
            .checkpoint(FailurePoint::PointerSync)
            .and_then(|()| slot.sync())
            .is_err()
        {
            outcome.durability = Durability::NeedsSync;
            outcome.issue = Some(ReceiptIssue::DirectorySync);
            return Ok(outcome);
        }
        if phase == Phase::Prepared {
            self.publish_export(&id, &mut outcome);
        }
        Ok(outcome)
    }
    fn publish_export(&self, id: &Identity, outcome: &mut MutationReceipt) {
        // Rename is exclusive even for dangling destinations. The exported
        // inode was recorded and privately anchored before becoming visible.
        let publish = (|| -> Result<()> {
            let slot = self.slots.child(&id.slot())?;
            let owner = self.ownership(&slot, id)?;
            self.exact_link(&slot, "export", id, &owner.export)?;
            slot.move_to("export", &self.applications, &id.desktop_file_id, false)?;
            Ok(())
        })();
        if publish.is_err() {
            outcome.issue = Some(ReceiptIssue::ExportUnavailable);
            return;
        }
        outcome.phase = Phase::Published;
        if self
            .checkpoint(FailurePoint::ExportSync)
            .and_then(|()| self.applications.sync())
            .and_then(|()| self.slots.child(&id.slot())?.sync())
            .is_err()
        {
            outcome.durability = Durability::NeedsSync;
            outcome.issue = Some(ReceiptIssue::DirectorySync);
        }
    }
    /// Retry only an exact current revision. A missing initial export may be
    /// created exclusively; a changed/foreign export is always preserved.
    pub fn recover(&self, id: InstallationId<'_>, expected: &Revision) -> Result<MutationReceipt> {
        let id = Identity::new(id)?;
        let _lock = self.lock()?;
        let bundle = self.read_inner(&id)?;
        if bundle.revision != *expected || bundle.phase == Phase::Removed {
            return Err(StoreError::Conflict);
        }
        let mut outcome = MutationReceipt {
            revision: expected.clone(),
            phase: bundle.phase,
            durability: Durability::Synced,
            issue: None,
        };
        let slot = self.slots.child(&id.slot())?;
        if slot.sync().and_then(|()| self.applications.sync()).is_err() {
            outcome.durability = Durability::NeedsSync;
            outcome.issue = Some(ReceiptIssue::DirectorySync);
        } else if outcome.phase == Phase::Prepared {
            self.publish_export(&id, &mut outcome);
        }
        Ok(outcome)
    }
    /// Remove the exact public or still-private export, then receipt-verified
    /// launcher/icon objects. App data and lower XDG layers are never visited.
    pub fn remove(&self, id: InstallationId<'_>, expected: &Revision) -> Result<MutationReceipt> {
        let id = Identity::new(id)?;
        let _lock = self.lock()?;
        let bundle = self.read_inner(&id)?;
        if bundle.phase == Phase::Removed {
            return Err(StoreError::NotFound);
        }
        if bundle.revision != *expected {
            return Err(StoreError::Conflict);
        }
        let slot = self.slots.child(&id.slot())?;
        let owner = self.ownership(&slot, &id)?;
        if bundle.phase == Phase::Prepared {
            // Abort only a still-private, exactly anchored original export.
            // An absent formerly-public link is not proof that it is ours to
            // recreate or that another object's bytes may be collected.
            match self.applications.stat(&id.desktop_file_id) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
                Ok(_) => return Err(StoreError::Conflict),
            }
            self.exact_link(&slot, "export", &id, &owner.export)?;
            slot.move_to("export", &slot, "detached-export", false)?;
        } else {
            // Capture without replacement before inspecting/deleting. A concurrent
            // user replacement is restored exclusively, or retained in this slot
            // if another object appeared in its old place. No foreign bytes are deleted.
            self.applications
                .move_to(&id.desktop_file_id, &slot, "detached-export", false)?;
            if self
                .exact_link(&slot, "detached-export", &id, &owner.export)
                .is_err()
            {
                if slot
                    .move_to(
                        "detached-export",
                        &self.applications,
                        &id.desktop_file_id,
                        false,
                    )
                    .is_ok()
                {
                    return Err(StoreError::Conflict);
                }
                return Ok(MutationReceipt {
                    revision: expected.clone(),
                    phase: Phase::Removed,
                    durability: Durability::NeedsSync,
                    issue: Some(ReceiptIssue::ForeignObjectRetained),
                });
            }
        }
        let mut outcome = MutationReceipt {
            revision: expected.clone(),
            phase: Phase::Removed,
            durability: Durability::Synced,
            issue: None,
        };
        // Sync unlink before deleting bundle so a crash cannot resurrect a dangling export.
        if self.retain_removal_proof(&slot, &id, expected).is_err()
            || self
                .checkpoint(FailurePoint::RemovalSync)
                .and_then(|()| self.applications.sync())
                .and_then(|()| slot.sync())
                .is_err()
        {
            outcome.durability = Durability::NeedsSync;
            outcome.issue = Some(ReceiptIssue::DirectorySync);
            return Ok(outcome);
        }
        if self.cleanup_removed(&slot, &id, expected).is_err()
            || self
                .slots
                .unlink(&id.slot(), true)
                .and_then(|()| self.slots.sync())
                .is_err()
        {
            outcome.issue = Some(ReceiptIssue::CleanupPending);
        }
        Ok(outcome)
    }
    fn cleanup_removed(&self, slot: &Dir, id: &Identity, expected: &Revision) -> Result<()> {
        self.checkpoint(FailurePoint::Cleanup)?;
        let removal = self.removal_proof(slot, id, expected)?;
        let entries = slot.entries(MAX_REVISIONS + 8)?;
        // Refuse unknown entries before deleting anything. No recursive walk.
        if entries.iter().any(|n| {
            n != "owner"
                && n != "export-proof"
                && n != "current"
                && n != "detached-export"
                && n != "removed"
                && n != "removal-pointer"
                && !Revision(n.clone()).valid()
                && !n
                    .strip_prefix("next-")
                    .is_some_and(|suffix| Revision(format!("r-{suffix}")).valid())
        }) {
            return Err(StoreError::Conflict);
        }
        // Validate every intact bundle first, keeping current usable if a
        // foreign object prevents collection. Missing files after a partial
        // cleanup are accepted only with the still-intact revision receipt.
        for name in entries.iter().filter(|n| Revision((*n).clone()).valid()) {
            self.check_discard(slot, id, &Revision(name.clone()), true)?;
        }
        if let Some(current) = self.current(slot)? {
            let receipt = self.check_discard(slot, id, &current, true)?;
            if current != *expected
                || receipt.pointer != removal.pointer
                || LinkStamp::at(slot, "current")? != receipt.pointer
            {
                return Err(StoreError::Conflict);
            }
            slot.unlink("current", false)?;
            slot.sync()?;
        }
        for name in entries.iter().filter(|n| Revision((*n).clone()).valid()) {
            self.discard_checked(slot, id, &Revision(name.clone()), true)?;
        }
        slot.unlink("detached-export", false)?;
        slot.unlink("export-proof", false)?;
        slot.unlink("owner", false)?;
        if LinkStamp::at(slot, "removal-pointer")? != removal.pointer {
            return Err(StoreError::Conflict);
        }
        slot.unlink("removal-pointer", false)?;
        let (bytes, meta) = slot.read("removed", 4096)?;
        self.remove_exact(slot, "removed", &Stamp::new(&meta, &bytes), 4096)?;
        slot.sync()?;
        Ok(())
    }
    /// Finish a prior removal after the public unlink crossed its publication
    /// point. A newly created user export prevents cleanup conservatively.
    pub fn finish_removal(
        &self,
        id: InstallationId<'_>,
        expected: &Revision,
    ) -> Result<MutationReceipt> {
        let id = Identity::new(id)?;
        let _lock = self.lock()?;
        if !expected.valid() {
            return Err(StoreError::InvalidInput);
        }
        match self.applications.stat(&id.desktop_file_id) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
            Ok(_) => return Err(StoreError::Conflict),
        }
        let slot = self.slots.child(&id.slot())?;
        if self
            .current(&slot)?
            .is_some_and(|current| current != *expected)
        {
            return Err(StoreError::Conflict);
        }
        let owner = self.ownership(&slot, &id)?;
        self.exact_link(&slot, "detached-export", &id, &owner.export)?;
        self.retain_removal_proof(&slot, &id, expected)?;
        let mut outcome = MutationReceipt {
            revision: expected.clone(),
            phase: Phase::Removed,
            durability: Durability::Synced,
            issue: None,
        };
        if self.applications.sync().and_then(|()| slot.sync()).is_err() {
            outcome.durability = Durability::NeedsSync;
            outcome.issue = Some(ReceiptIssue::DirectorySync);
        } else if self.cleanup_removed(&slot, &id, expected).is_err()
            || self
                .slots
                .unlink(&id.slot(), true)
                .and_then(|()| self.slots.sync())
                .is_err()
        {
            outcome.issue = Some(ReceiptIssue::CleanupPending);
        }
        Ok(outcome)
    }
    /// Explicit bounded collection of one known non-current revision. Old icons
    /// stay readable until this call, so clients can finish reading an old entry.
    #[cfg(test)]
    pub fn discard_revision(&self, id: InstallationId<'_>, revision: &Revision) -> Result<()> {
        let id = Identity::new(id)?;
        let _lock = self.lock()?;
        let slot = self.slots.child(&id.slot())?;
        self.ownership(&slot, &id)?;
        if self.current(&slot)?.as_ref() == Some(revision) {
            return Err(StoreError::Conflict);
        }
        // Commit any unsynced current pointer update before discarding an old revision.
        slot.sync()?;
        self.discard_inner(&slot, &id, revision)
    }
    #[cfg(test)]
    fn discard_inner(&self, slot: &Dir, id: &Identity, revision: &Revision) -> Result<()> {
        self.check_discard(slot, id, revision, false)?;
        self.discard_checked(slot, id, revision, false)
    }
    fn check_discard(
        &self,
        slot: &Dir,
        id: &Identity,
        revision: &Revision,
        partial: bool,
    ) -> Result<BundleReceipt> {
        let receipt = self.check_revision(slot, id, revision, partial)?;
        let dir = slot.child(revision.as_str())?;
        if dir.entries(5)?.iter().any(|part| {
            !["entry.desktop", "icon.png", "pointer", "receipt"].contains(&part.as_str())
        }) {
            return Err(StoreError::Conflict);
        }
        Ok(receipt)
    }
    fn check_revision(
        &self,
        slot: &Dir,
        id: &Identity,
        revision: &Revision,
        partial: bool,
    ) -> Result<BundleReceipt> {
        if !revision.valid() {
            return Err(StoreError::InvalidInput);
        }
        let dir = slot.child(revision.as_str())?;
        let (bytes, _) = dir.read("receipt", MAX_RECEIPT_BYTES)?;
        let receipt: BundleReceipt =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::Conflict)?;
        if receipt.schema != 1 || receipt.identity != *id || receipt.revision != *revision {
            return Err(StoreError::Conflict);
        }
        if LinkStamp::at(&dir, "pointer")? != receipt.pointer
            || dir.read_link("pointer")? != Path::new(revision.as_str())
        {
            return Err(StoreError::Conflict);
        }
        let next = format!("next-{}", &revision.as_str()[2..]);
        match slot.stat(&next) {
            Ok(_)
                if LinkStamp::at(slot, &next)? == receipt.pointer
                    && slot.read_link(&next)? == Path::new(revision.as_str()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(StoreError::Conflict),
        }
        for (part, stamp, limit) in [
            ("entry.desktop", &receipt.entry, MAX_ENTRY_BYTES),
            ("icon.png", &receipt.icon, MAX_PNG_BYTES),
        ] {
            match dir.read(part, limit) {
                Ok((bytes, meta)) if Stamp::new(&meta, &bytes) == *stamp => (),
                Err(e) if partial && e.kind() == io::ErrorKind::NotFound => (),
                _ => return Err(StoreError::Conflict),
            }
        }
        Ok(receipt)
    }
    fn discard_checked(
        &self,
        slot: &Dir,
        id: &Identity,
        revision: &Revision,
        partial: bool,
    ) -> Result<()> {
        let receipt = self.check_discard(slot, id, revision, partial)?;
        let dir = slot.child(revision.as_str())?;
        for (part, stamp, limit) in [
            ("entry.desktop", &receipt.entry, MAX_ENTRY_BYTES),
            ("icon.png", &receipt.icon, MAX_PNG_BYTES),
        ] {
            if partial && matches!(dir.stat(part), Err(e) if e.kind()==io::ErrorKind::NotFound) {
                continue;
            }
            self.remove_exact(&dir, part, stamp, limit)?;
        }
        let next = format!("next-{}", &revision.as_str()[2..]);
        match slot.unlink(&next, false) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        dir.unlink("pointer", false)?;
        let (bytes, meta) = dir.read("receipt", MAX_RECEIPT_BYTES)?;
        self.remove_exact(
            &dir,
            "receipt",
            &Stamp::new(&meta, &bytes),
            MAX_RECEIPT_BYTES,
        )?;
        dir.sync()?;
        slot.unlink(revision.as_str(), true)?;
        slot.sync()?;
        Ok(())
    }
    fn remove_exact(&self, dir: &Dir, name: &str, stamp: &Stamp, limit: usize) -> Result<()> {
        let (before, meta) = dir.read(name, limit)?;
        if Stamp::new(&meta, &before) != *stamp {
            return Err(StoreError::Conflict);
        }
        let captured = format!("delete-{}", uuid::Uuid::new_v4().simple());
        dir.move_to(name, dir, &captured, false)?;
        let verify = dir.read(&captured, limit).map(|(bytes, meta)| {
            let mut actual = Stamp::new(&meta, &bytes);
            // A rename updates ctime; every other recorded property must match.
            actual.ctime = stamp.ctime;
            actual.ctime_ns = stamp.ctime_ns;
            actual == *stamp
        });
        if !matches!(verify, Ok(true)) {
            let _ = dir.move_to(&captured, dir, name, false);
            return Err(StoreError::Conflict);
        }
        dir.unlink(&captured, false)?;
        Ok(())
    }
    /// Inspect only this one owned slot, with a fixed entry and byte budget.
    /// Complete orphan revisions can be discarded explicitly after a retry.
    #[cfg(test)]
    pub fn revisions(&self, id: InstallationId<'_>) -> Result<Vec<Revision>> {
        let id = Identity::new(id)?;
        let _lock = self.lock()?;
        let slot = self.slots.child(&id.slot())?;
        self.ownership(&slot, &id)?;
        let mut revisions = Vec::new();
        for name in slot.entries(MAX_REVISIONS + 8)? {
            let revision = Revision(name);
            if revision.valid() && self.revision(&slot, &id, &revision).is_ok() {
                revisions.push(revision);
            }
        }
        Ok(revisions)
    }
    pub fn stage_icon(&self, png: &[u8]) -> Result<IconReceipt> {
        if !valid_png(png) {
            return Err(StoreError::InvalidInput);
        }
        let _lock = self.lock()?;
        if self.staged.entries(MAX_STAGED_ICONS)?.len() >= MAX_STAGED_ICONS {
            return Err(StoreError::Capacity);
        }
        self.reserve_capacity(png.len() as u64 + 64 * 1024, 1)?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let meta = self.staged.write(&id, png)?;
        self.staged.sync()?;
        Ok(IconReceipt {
            id,
            stamp: Stamp::new(&meta, png),
        })
    }
    fn staged_icon(&self, receipt: &IconReceipt) -> Result<Vec<u8>> {
        if !receipt.valid() {
            return Err(StoreError::InvalidInput);
        }
        let (bytes, meta) = self.staged.read(&receipt.id, MAX_PNG_BYTES)?;
        if Stamp::new(&meta, &bytes) != receipt.stamp {
            return Err(StoreError::Conflict);
        }
        Ok(bytes)
    }
    pub fn read_icon(&self, receipt: &IconReceipt) -> Result<Vec<u8>> {
        let _lock = self.lock()?;
        self.staged_icon(receipt)
    }
    pub fn discard_icon(&self, receipt: &IconReceipt) -> Result<()> {
        let _lock = self.lock()?;
        self.staged_icon(receipt)?;
        self.remove_exact(&self.staged, &receipt.id, &receipt.stamp, MAX_PNG_BYTES)?;
        self.staged.sync()?;
        Ok(())
    }
}
fn valid_png(bytes: &[u8]) -> bool {
    bytes.len() <= MAX_PNG_BYTES && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}
