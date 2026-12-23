//! Descriptor-pinned build artifacts, handoff, and output freezing.

use crate::gate::artifacts::types::{AppArtifactSizeAdvisory, BuildReceipt};
use crate::gate::protocol::{
    unix_peer_uid, BUILD_BROKER_REQUEST_TIMEOUT, BUILD_BROKER_STREAM_TIMEOUT,
};
use crate::hard_link_open_file_at;
use crate::ChatWorkspace;
use crate::WorkspaceEntrySnapshot;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::desktop_protocol::MAX_GENERATION_ARTIFACT_BYTES;
use seeddesk_core::repository_apps::{valid_repository_app_id, GateScope};
use seeddesk_core::socket_end::EndOnDrop;
use seeddesk_core::spawner::{ChildValue, Slot};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
        linux::net::SocketAddrExt,
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{SocketAddr as UnixSocketAddr, UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub const BUILD_PROOF_RECEIPT_NAME: &str = "receipt-v4";
pub const VM_LAB_RECEIPT_NAME: &str = "lab-receipt-v1";
pub const ARTIFACT_HANDOFF_PROTOCOL_MAGIC: &str = "seeddesk-artifact-handoff-v1";
/// Sent in place of a freeze request (`scripts/artifact-handoff.py client --deferred`) when no
/// runtime was built; handoffs that did not offer deferral ignore it so the gate fails rather than
/// pass with nothing frozen.
pub const ARTIFACT_HANDOFF_DEFERRED_REQUEST: &str = "deferred";
const ARTIFACT_HANDOFF_DEFERRED_RESPONSE: &[u8] = b"deferred\n";
pub const ARTIFACT_HANDOFF_REQUEST_MAX_BYTES: usize = 256;
const REPOSITORY_APP_ARTIFACT_PREFIX: &str = "seeddesk-app-";
const REPOSITORY_APP_CATALOG_ARTIFACT: &str = "seeddesk-app-catalog";

// Keep preview inputs flat so the existing proof lifetime and cleanup own them.
pub const APP_PREVIEW_PREFIX: &str = "app-preview-";

pub(in crate::gate) fn app_preview_payload_name(id: &str) -> String {
    format!("{APP_PREVIEW_PREFIX}payload-{id}")
}

pub(in crate::gate) fn app_preview_catalog_name(build: Option<&str>) -> String {
    match build {
        Some(build) => format!("{APP_PREVIEW_PREFIX}catalog-{build}.json"),
        None => format!("{APP_PREVIEW_PREFIX}catalog.json"),
    }
}

pub(in crate::gate) fn is_app_preview_document(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| name.starts_with("app-preview-catalog") && name.ends_with(".json"))
}

/// Retain the catalogs and only the payloads this registry transaction owns.
/// Missing payloads represent removals; the gate already validated its catalogs.
pub(in crate::gate) fn retain_app_preview(
    source: &Path,
    proof: &ProtectedArtifactDirectory,
    ids: &[String],
) -> Result<()> {
    use seeddesk_core::repository_apps::{
        APP_PREVIEW_BUILD_CATALOGS_RELATIVE, APP_PREVIEW_CATALOG_RELATIVE,
    };
    for id in ids {
        ensure!(
            valid_repository_app_id(id),
            "invalid preview application ID"
        );
        let payload = source.join("release").join(format!("seeddesk-app-{id}"));
        match fs::symlink_metadata(&payload) {
            Ok(_) => proof.store(OsStr::new(&app_preview_payload_name(id)), &payload)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspect preview payload"),
        }
    }
    let catalog = source.join(
        APP_PREVIEW_CATALOG_RELATIVE
            .strip_prefix("target/")
            .unwrap(),
    );
    let mut retained_catalog = false;
    if catalog.try_exists()? {
        retained_catalog = true;
        retain_preview_catalog(proof, &catalog, None)?;
    }
    let catalogs = source.join(
        APP_PREVIEW_BUILD_CATALOGS_RELATIVE
            .strip_prefix("target/")
            .unwrap(),
    );
    match fs::read_dir(&catalogs) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                let build = Path::new(&name)
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .filter(|build| crate::gate::live::build_id_commit(build) == Some(*build))
                    .context("preview catalog has an invalid build name")?;
                ensure!(
                    entry.path().extension() == Some(OsStr::new("json")),
                    "invalid preview catalog extension"
                );
                retain_preview_catalog(proof, &entry.path(), Some(build))?;
                retained_catalog = true;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("list preview catalogs"),
    }
    ensure!(
        ids.is_empty() || retained_catalog,
        "the accepted app catalog is missing; run make check again"
    );
    proof
        .descriptor
        .sync_all()
        .context("sync retained app preview")
}

fn retain_preview_catalog(
    proof: &ProtectedArtifactDirectory,
    path: &Path,
    build: Option<&str>,
) -> Result<()> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let before = WorkspaceEntrySnapshot::from_metadata(&file.metadata()?);
    ensure!(
        file.metadata()?.is_file(),
        "preview catalog is not a regular file"
    );
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(seeddesk_core::desktop_protocol::MAX_PROTOCOL_MESSAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= seeddesk_core::desktop_protocol::MAX_PROTOCOL_MESSAGE_BYTES,
        "preview catalog exceeds its protocol limit"
    );
    ensure!(
        before == WorkspaceEntrySnapshot::from_metadata(&file.metadata()?)
            && before == WorkspaceEntrySnapshot::from_metadata(&fs::symlink_metadata(path)?),
        "preview catalog changed while being retained"
    );
    proof.store_document(OsStr::new(&app_preview_catalog_name(build)), &bytes)
}

/// Omit ctime: hard-linking immutable baselines across stores updates ctime without changing
/// content.
fn immutable_baseline_unchanged(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    after.is_file()
        && after.dev() == before.dev()
        && after.ino() == before.ino()
        && after.uid() == before.uid()
        && after.mode() == before.mode()
        && after.len() == before.len()
        && after.mtime() == before.mtime()
        && after.mtime_nsec() == before.mtime_nsec()
}

fn app_artifact_size_advisory(
    name: &OsStr,
    path: &Path,
) -> Result<Option<AppArtifactSizeAdvisory>> {
    let Some(name) = name.to_str() else {
        return Ok(None);
    };
    let Some(application_id) = name.strip_prefix(REPOSITORY_APP_ARTIFACT_PREFIX) else {
        return Ok(None);
    };
    if name == REPOSITORY_APP_CATALOG_ARTIFACT || !valid_repository_app_id(application_id) {
        return Ok(None);
    }
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect repository app artifact {name:?}"))?;
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.permissions().mode() & 0o111 != 0
            && metadata.len() <= MAX_GENERATION_ARTIFACT_BYTES,
        "repository app artifact {name:?} is not a bounded executable regular file"
    );
    Ok(AppArtifactSizeAdvisory::new(application_id, metadata.len()))
}

/// Inspect only the app payloads an app-only gate named. Removed apps have no
/// executable to report; a stale or malformed output is still refused.
pub fn app_only_size_advisories(
    workspace: &ChatWorkspace,
    scope: &GateScope,
) -> Result<Vec<AppArtifactSizeAdvisory>> {
    ensure!(
        scope.is_apps(),
        "app size inspection requires an app-only gate"
    );
    let release = workspace.path.join("target/release");
    let mut advisories = Vec::new();
    for application_id in scope.application_ids() {
        let name = OsString::from(format!("{REPOSITORY_APP_ARTIFACT_PREFIX}{application_id}"));
        let path = release.join(&name);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                if let Some(advisory) = app_artifact_size_advisory(&name, &path)? {
                    advisories.push(advisory);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect repository app artifact {application_id:?}")
                });
            }
        }
    }
    Ok(advisories)
}

/// The slot a helper inherits a [`ProtectedArtifactDirectory`] at, and reads
/// the files below it by path from.
const INHERITED_SLOT: Slot = Slot::ANCHOR_DIRECTORY;

/// Release-output snapshot outside chat/build sandboxes, populated before the candidate harness
/// starts; holding its read-only fd open pins the snapshot for preview publication even if its
/// hidden name is replaced, with no separate manifest.
#[derive(Debug)]
pub struct ProtectedArtifactDirectory {
    pub path: PathBuf,
    pub(super) descriptor: File,
    /// A completed broker-owned proof survives the process that accepted it.
    /// Incomplete handoffs remain temporary and are removed on ordinary drop.
    persistent: AtomicBool,
}

impl ProtectedArtifactDirectory {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new() -> Result<Self> {
        let temporary = Path::new("/tmp");
        let metadata =
            fs::symlink_metadata(temporary).context("inspect host temporary directory")?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            bail!("host temporary directory is not a real directory");
        }
        let path = temporary.join(format!(
            "seeddesk-mutator-artifacts.{}",
            uuid::Uuid::new_v4().simple()
        ));
        Self::create(path)
    }

    pub fn create(path: PathBuf) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(&path)
            .with_context(|| format!("create protected artifact directory {}", path.display()))?;
        let result = (|| {
            let descriptor = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&path)
                .with_context(|| format!("pin protected artifact directory {}", path.display()))?;
            let metadata = descriptor.metadata()?;
            if !metadata.is_dir()
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.permissions().mode() & 0o777 != 0o700
            {
                bail!("protected artifact directory has unsafe ownership or permissions");
            }
            Ok(Self {
                path: path.clone(),
                descriptor,
                persistent: AtomicBool::new(false),
            })
        })();
        if result.is_err() {
            let _ = fs::remove_dir(&path);
        }
        result
    }

    pub(super) fn open(path: &Path) -> Result<Self> {
        let descriptor = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .with_context(|| format!("open durable build proof {}", path.display()))?;
        let metadata = descriptor.metadata()?;
        let path_metadata = fs::symlink_metadata(path)
            .with_context(|| format!("reinspect durable build proof {}", path.display()))?;
        if !metadata.is_dir()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.permissions().mode() & 0o777 != 0o700
            || path_metadata.file_type().is_symlink()
            || !path_metadata.is_dir()
            || path_metadata.dev() != metadata.dev()
            || path_metadata.ino() != metadata.ino()
        {
            bail!("durable build proof has unsafe identity, ownership, or permissions");
        }
        Ok(Self {
            path: path.to_path_buf(),
            descriptor,
            persistent: AtomicBool::new(false),
        })
    }

    pub fn pinned_path(&self) -> PathBuf {
        PathBuf::from(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            self.descriptor.as_raw_fd()
        ))
    }

    pub(super) fn keep_across_restarts(&self) {
        self.persistent.store(true, Ordering::Release);
    }

    pub fn store(&self, name: &OsStr, source_path: &Path) -> Result<()> {
        self.store_with_identity(name, source_path, None, false)
    }

    /// Copy a baseline executable into a fresh inode and stamp the composed
    /// runtime's identity before making the copy durable. Never write through
    /// the hard links shared by baseline and inherited acceptance stores.
    pub(super) fn store_restamped(
        &self,
        name: &OsStr,
        source_path: &Path,
        expected: &str,
        replacement: &str,
    ) -> Result<()> {
        self.store_with_identity(name, source_path, Some((expected, replacement)), true)
    }

    /// Copies a checkout's release output into a fresh inode and restamps `expected` to
    /// `replacement` before durability, so a single-build VM lab bundle can carry an app built from
    /// an asset repository commit.
    pub(super) fn store_release_restamped(
        &self,
        name: &OsStr,
        source_path: &Path,
        expected: &str,
        replacement: &str,
    ) -> Result<()> {
        self.store_with_identity(name, source_path, Some((expected, replacement)), false)
    }

    /// `baseline` names a protected immutable source, whose inode another
    /// store may share; any other source is a checkout's release output.
    fn store_with_identity(
        &self,
        name: &OsStr,
        source_path: &Path,
        identity: Option<(&str, &str)>,
        baseline: bool,
    ) -> Result<()> {
        if name == OsStr::new(BUILD_PROOF_RECEIPT_NAME) {
            bail!("release output uses the build proof's reserved receipt name");
        }
        let display = name.to_string_lossy();
        let named_before = fs::symlink_metadata(source_path)
            .with_context(|| format!("inspect release output {display:?}"))?;
        let mut source = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(source_path)
            .with_context(|| format!("open release output {display:?}"))?;
        let source_metadata = source.metadata()?;
        let named_open = fs::symlink_metadata(source_path)?;
        let source_snapshot = WorkspaceEntrySnapshot::from_metadata(&source_metadata);
        let unchanged = |metadata: &fs::Metadata| {
            if baseline {
                immutable_baseline_unchanged(&source_metadata, metadata)
            } else {
                source_snapshot == WorkspaceEntrySnapshot::from_metadata(metadata)
            }
        };
        if baseline {
            ensure!(
                source_metadata.uid() == unsafe { libc::geteuid() }
                    && source_metadata.mode() & 0o777 == 0o500,
                "restamping requires a protected immutable baseline"
            );
        }
        if !source_metadata.is_file()
            || named_before.file_type().is_symlink()
            || !unchanged(&named_before)
            || !unchanged(&named_open)
            || source_metadata.permissions().mode() & 0o111 == 0
        {
            bail!("release output {display:?} is not an executable regular file");
        }
        if source_metadata.len() > MAX_GENERATION_ARTIFACT_BYTES {
            bail!("release output {display:?} exceeds the per-file size limit");
        }
        let path = self.pinned_path().join(name);
        let mut output = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o500)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("create protected release output {}", path.display()))?;
        let copied = io::copy(
            &mut Read::take(&mut source, MAX_GENERATION_ARTIFACT_BYTES + 1),
            &mut output,
        )
        .with_context(|| format!("snapshot release output {display:?}"))?;
        if copied != source_metadata.len() {
            bail!("release output {display:?} changed length while being copied");
        }
        let opened_after = source.metadata()?;
        let named_after = fs::symlink_metadata(source_path)?;
        if !unchanged(&opened_after)
            || !unchanged(&named_after)
            || named_after.file_type().is_symlink()
        {
            bail!("release output {display:?} changed while being copied");
        }
        if let Some((expected, replacement)) = identity {
            let restamped =
                seeddesk_core::build_identity::restamp_build_id(&output, expected, replacement);
            if !matches!(restamped, Ok(true)) {
                // Never leave a copy that names the wrong build behind.
                let _ = fs::remove_file(&path);
            }
            ensure!(
                restamped?,
                "{} {display:?} has no build identity slot to stamp",
                if baseline {
                    "baseline release output"
                } else {
                    "release output"
                }
            );
        }
        output.set_permissions(fs::Permissions::from_mode(0o500))?;
        output.sync_all()?;
        Ok(())
    }

    /// Hard-links an already-frozen executable (or copies once across filesystems) so the
    /// destination survives source removal while sharing a read-only inode; linking via the open
    /// source fd prevents same-UID path replacement races.
    pub(super) fn link_immutable(
        &self,
        name: &OsStr,
        source_path: &Path,
        common: Option<&Path>,
    ) -> Result<()> {
        if name.is_empty()
            || Path::new(name).file_name() != Some(name)
            || name == OsStr::new(".")
            || name == OsStr::new("..")
            || name == OsStr::new(BUILD_PROOF_RECEIPT_NAME)
            || name == OsStr::new(VM_LAB_RECEIPT_NAME)
        {
            bail!("immutable release output has an invalid or reserved name");
        }
        let display = name.to_string_lossy();
        let named_before = fs::symlink_metadata(source_path)
            .with_context(|| format!("inspect immutable release output {display:?}"))?;
        #[cfg(test)]
        tests::after_immutable_lstat();
        let source = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(source_path)
            .with_context(|| format!("open immutable release output {display:?}"))?;
        let source_metadata = source.metadata()?;
        let named_open = fs::symlink_metadata(source_path)?;
        if !source_metadata.is_file()
            || named_before.file_type().is_symlink()
            || !immutable_baseline_unchanged(&source_metadata, &named_before)
            || !immutable_baseline_unchanged(&source_metadata, &named_open)
            || source_metadata.uid() != unsafe { libc::geteuid() }
            || source_metadata.permissions().mode() & 0o777 != 0o500
            || source_metadata.len() > MAX_GENERATION_ARTIFACT_BYTES
        {
            bail!("immutable release output {display:?} is not a protected executable");
        }

        if source_metadata.dev() != self.descriptor.metadata()?.dev() {
            let root = self
                .path
                .ancestors()
                .find(|path| {
                    path.file_name().is_some_and(|name| {
                        name == seeddesk_workflow::worktree_storage::artifacts::PRIVATE_DIRECTORY
                    })
                })
                .context("immutable destination has no private storage root")?;
            let (pooled, _publication) =
                seeddesk_workflow::worktree_storage::artifacts::pooled_immutable_file(
                    &source, root, common,
                )?;
            hard_link_open_file_at(&pooled, &self.descriptor, name)
                .with_context(|| format!("link copied immutable release output {display:?}"))?;
            return Ok(());
        }
        hard_link_open_file_at(&source, &self.descriptor, name)
            .with_context(|| format!("link immutable release output {display:?}"))?;
        let linked = fs::symlink_metadata(self.pinned_path().join(name))?;
        let opened_after = source.metadata()?;
        let named_after = fs::symlink_metadata(source_path)?;
        if linked.file_type().is_symlink()
            || !immutable_baseline_unchanged(&source_metadata, &linked)
            || !immutable_baseline_unchanged(&source_metadata, &opened_after)
            || named_after.file_type().is_symlink()
            || !immutable_baseline_unchanged(&source_metadata, &named_after)
        {
            bail!("immutable release output {display:?} changed while it was linked");
        }
        Ok(())
    }

    /// Stores a broker-generated executable (such as the app-only VM catalog adapter applying a
    /// gate delta over the canonical catalog) with the same size, name, mode (0o500), and
    /// durability checks as release outputs.
    pub(in crate::gate) fn store_bytes(&self, name: &OsStr, bytes: &[u8]) -> Result<()> {
        self.store_generated(name, bytes, 0o500)
    }

    pub(in crate::gate) fn store_document(&self, name: &OsStr, bytes: &[u8]) -> Result<()> {
        self.store_generated(name, bytes, 0o400)
    }

    fn store_generated(&self, name: &OsStr, bytes: &[u8], mode: u32) -> Result<()> {
        if name.is_empty()
            || Path::new(name).file_name() != Some(name)
            || name == OsStr::new(".")
            || name == OsStr::new("..")
            || name == OsStr::new(BUILD_PROOF_RECEIPT_NAME)
            || name == OsStr::new(VM_LAB_RECEIPT_NAME)
        {
            bail!("generated release output has an invalid or reserved name");
        }
        ensure!(
            bytes.len() as u64 <= MAX_GENERATION_ARTIFACT_BYTES,
            "generated release output exceeds the per-file size limit"
        );
        let path = self.pinned_path().join(name);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("create generated release output {}", path.display()))?;
        output.write_all(bytes)?;
        output.set_permissions(fs::Permissions::from_mode(mode))?;
        output.sync_all()?;
        Ok(())
    }

    /// Remove one executable this directory holds, so a composition can store
    /// its replacement under the same name; false when there was none.
    pub(super) fn remove(&self, name: &OsStr) -> Result<bool> {
        if name.is_empty()
            || Path::new(name).file_name() != Some(name)
            || name == OsStr::new(".")
            || name == OsStr::new("..")
            || name == OsStr::new(BUILD_PROOF_RECEIPT_NAME)
            || name == OsStr::new(VM_LAB_RECEIPT_NAME)
        {
            bail!("a protected release output to remove has an invalid or reserved name");
        }
        match fs::remove_file(self.pinned_path().join(name)) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| {
                format!(
                    "remove protected release output {:?}",
                    name.to_string_lossy()
                )
            }),
        }
    }

    pub fn publication_path(&self, name: &str) -> PathBuf {
        self.pinned_path().join(name)
    }

    /// The directory's own host path, for a name another process opens later: the desktop broker
    /// reads app previews itself, and `/proc/self/fd/N` would name one of its own descriptors
    /// there. Refuses when the path no longer leads to the pinned directory.
    pub fn host_path(&self) -> Result<&Path> {
        let pinned = self.descriptor.metadata()?;
        let named = fs::symlink_metadata(&self.path).with_context(|| {
            format!(
                "inspect protected artifact directory {}",
                self.path.display()
            )
        })?;
        ensure!(
            named.is_dir() && named.dev() == pinned.dev() && named.ino() == pinned.ino(),
            "protected artifact directory {} was replaced",
            self.path.display()
        );
        Ok(&self.path)
    }

    pub fn descriptor_fd(&self) -> RawFd {
        self.descriptor.as_raw_fd()
    }

    /// The pinned directory as a helper inherits it, at the slot
    /// [`Self::inherited_publication_path`] names it by.
    pub fn inherited(&self) -> (BorrowedFd<'_>, Slot) {
        (self.descriptor.as_fd(), INHERITED_SLOT)
    }

    /// Uses /proc/self via inherited fd because helpers run in a private PID namespace where the
    /// parent PID is invalid.
    fn inherited_path(&self) -> PathBuf {
        PathBuf::from(ChildValue::path(INHERITED_SLOT).render())
    }

    /// Only for a helper that opens the file itself; one that passes the name on to another process
    /// needs [`Self::host_path`].
    pub fn inherited_publication_path(&self, name: &str) -> PathBuf {
        self.inherited_path().join(name)
    }
}

impl Drop for ProtectedArtifactDirectory {
    fn drop(&mut self) {
        if self.persistent.load(Ordering::Acquire) {
            return;
        }
        let Ok(open_metadata) = self.descriptor.metadata() else {
            return;
        };
        let Ok(path_metadata) = fs::symlink_metadata(&self.path) else {
            return;
        };
        if path_metadata.file_type().is_symlink()
            || !path_metadata.is_dir()
            || path_metadata.dev() != open_metadata.dev()
            || path_metadata.ino() != open_metadata.ino()
        {
            return;
        }
        let _ = clear_protected_directory_contents(&self.path);
        let _ = fs::remove_dir(&self.path);
    }
}

/// Broker-owned release-output snapshot filled at post-release-build handoff and passed to a
/// namespace-local keeper; directory contents alone are the output contract with no second artifact
/// list to keep in sync.
pub struct BuildArtifactHandoff {
    /// Its abstract name stays bound while any copy of the listener is open,
    /// so it is ended, not merely closed, when the handoff is dropped.
    listener: EndOnDrop<UnixListener>,
    pub socket_name: String,
    pub credential: String,
    pub publication: Arc<ProtectedArtifactDirectory>,
    kind: ArtifactHandoffKind,
    /// Whether the gate may answer that it built no runtime: a chat's
    /// acceptance of a complete generation, whose runtime a press on Build
    /// preview builds when no VM job already did.
    accepts_deferral: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArtifactHandoffKind {
    Accepted,
    VmLab,
}

impl BuildArtifactHandoff {
    pub(in crate::gate) fn durable(path: &Path) -> Result<Self> {
        Self::with_publication(
            ProtectedArtifactDirectory::create(path.to_path_buf())?,
            ArtifactHandoffKind::Accepted,
        )
    }

    pub(in crate::gate) fn durable_vm_lab(path: &Path) -> Result<Self> {
        Self::with_publication(
            ProtectedArtifactDirectory::create(path.to_path_buf())?,
            ArtifactHandoffKind::VmLab,
        )
    }

    pub fn with_publication(
        publication: ProtectedArtifactDirectory,
        kind: ArtifactHandoffKind,
    ) -> Result<Self> {
        let socket_leaf = format!(
            "seeddesk-mutator-artifact-{}",
            uuid::Uuid::new_v4().simple()
        );
        let address = UnixSocketAddr::from_abstract_name(socket_leaf.as_bytes())
            .context("form private abstract artifact handoff address")?;
        let listener = UnixListener::bind_addr(&address)
            .context("bind private abstract artifact handoff socket")?;
        listener
            .set_nonblocking(true)
            .context("make artifact handoff listener nonblocking")?;

        Ok(Self {
            listener: EndOnDrop::new(listener),
            socket_name: format!("@{socket_leaf}"),
            credential: uuid::Uuid::new_v4().simple().to_string(),
            publication: Arc::new(publication),
            kind,
            accepts_deferral: false,
        })
    }

    pub(in crate::gate) fn accepting_deferral(mut self) -> Self {
        debug_assert_eq!(self.kind, ArtifactHandoffKind::Accepted);
        self.accepts_deferral = self.kind == ArtifactHandoffKind::Accepted;
        self
    }

    pub fn accepts_deferral(&self) -> bool {
        self.accepts_deferral
    }
}

/// The commit an acceptance's handoff freezes outputs for. A gate that takes a
/// clean canonical merge while it runs goes on with that merge, so the commit
/// is read when the gate hands over, never when the handoff began.
#[derive(Clone, Debug)]
pub struct HandoffHead(Arc<std::sync::Mutex<String>>);

impl HandoffHead {
    pub fn new(head: &str) -> Self {
        Self(Arc::new(std::sync::Mutex::new(head.to_owned())))
    }

    pub fn set(&self, head: &str) {
        if let Ok(mut current) = self.0.lock() {
            head.clone_into(&mut current);
        }
    }

    pub fn get(&self) -> Result<String> {
        self.0
            .lock()
            .map(|head| head.clone())
            .map_err(|_| anyhow::anyhow!("the handoff's commit lock was poisoned"))
    }
}

pub fn serve_build_artifact_handoff(
    handoff: BuildArtifactHandoff,
    workspace: ChatWorkspace,
    expected_head: HandoffHead,
    expected_scope: GateScope,
    cancelled: Arc<seeddesk_wait::Flag>,
    timing: Option<crate::gate::timing::BuildTiming>,
) -> Result<Option<(BuildReceipt, Arc<ProtectedArtifactDirectory>)>> {
    loop {
        if cancelled.is_raised() {
            return Ok(None);
        }
        match handoff.listener.accept() {
            Ok((stream, _)) => {
                // Every way out of this arm ends the connection, so a refused
                // or answered keeper reads its end at once.
                let mut stream = EndOnDrop::new(stream);
                if unix_peer_uid(&stream).context("read artifact handoff peer identity")?
                    != unsafe { libc::geteuid() }
                {
                    continue;
                }
                stream
                    .set_read_timeout(Some(crate::host_pressure::dilated(
                        BUILD_BROKER_REQUEST_TIMEOUT,
                    )))
                    .context("bound artifact handoff request read")?;
                stream
                    .set_write_timeout(Some(crate::host_pressure::dilated(
                        BUILD_BROKER_STREAM_TIMEOUT,
                    )))
                    .context("bound artifact handoff acknowledgement")?;
                let mut request = Vec::new();
                Read::by_ref(&mut *stream)
                    .take((ARTIFACT_HANDOFF_REQUEST_MAX_BYTES + 1) as u64)
                    .read_to_end(&mut request)
                    .context("read artifact handoff request")?;
                let expected_head = expected_head.get()?;
                let expected =
                    format!("{ARTIFACT_HANDOFF_PROTOCOL_MAGIC} {}\n", handoff.credential);
                let deferred = format!(
                    "{ARTIFACT_HANDOFF_PROTOCOL_MAGIC} {} {ARTIFACT_HANDOFF_DEFERRED_REQUEST}\n",
                    handoff.credential
                );
                if request.len() <= ARTIFACT_HANDOFF_REQUEST_MAX_BYTES
                    && handoff.accepts_deferral
                    && request == deferred.as_bytes()
                {
                    stream
                        .write_all(ARTIFACT_HANDOFF_DEFERRED_RESPONSE)
                        .context("acknowledge the deferred runtime")?;
                    let receipt = BuildReceipt::gated(&expected_head, expected_scope.clone())
                        .with_runtime_deferred();
                    return Ok(Some((receipt, Arc::clone(&handoff.publication))));
                }
                if request.len() > ARTIFACT_HANDOFF_REQUEST_MAX_BYTES
                    || request != expected.as_bytes()
                {
                    continue;
                }
                let retention = timing
                    .as_ref()
                    .map(|timing| timing.stage(crate::gate::timing::Stage::ArtifactRetention));
                let receipt =
                    freeze_build_artifacts(&workspace, &expected_head, &expected_scope, &handoff)?;
                send_artifact_descriptors(
                    &stream,
                    b"bundle\n",
                    &[handoff.publication.descriptor_fd()],
                )?;
                if let Some(retention) = retention {
                    retention.succeeded();
                }
                return Ok(Some((receipt, Arc::clone(&handoff.publication))));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                crate::gate::await_connection_or_stop(&*handoff.listener, &cancelled)
                    .context("wait for an artifact handoff request")?;
            }
            Err(error) => return Err(error).context("accept artifact handoff request"),
        }
    }
}

pub fn send_artifact_descriptors(
    stream: &UnixStream,
    payload: &[u8],
    descriptors: &[RawFd],
) -> Result<()> {
    let mut vector = libc::iovec {
        iov_base: payload.as_ptr().cast_mut().cast(),
        iov_len: payload.len(),
    };
    let descriptor_bytes = descriptors
        .len()
        .checked_mul(std::mem::size_of::<RawFd>())
        .context("artifact descriptor control size overflow")?;
    let descriptor_bytes = u32::try_from(descriptor_bytes)?;
    let control_bytes = usize::try_from(unsafe { libc::CMSG_SPACE(descriptor_bytes) })?;
    // `cmsghdr` may not be placed in byte-aligned storage. Rust promises a
    // `Vec<u8>` only one-byte alignment, so dereferencing CMSG_FIRSTHDR through
    // one is undefined behavior. Allocate in cmsghdr-sized/aligned units and
    // zero every byte so padding is never disclosed to the kernel.
    let control_units = control_bytes
        .checked_add(std::mem::size_of::<libc::cmsghdr>() - 1)
        .context("artifact descriptor control allocation overflow")?
        / std::mem::size_of::<libc::cmsghdr>();
    let mut control = (0..control_units)
        .map(|_| std::mem::MaybeUninit::<libc::cmsghdr>::zeroed())
        .collect::<Vec<_>>();
    let mut message = unsafe { std::mem::zeroed::<libc::msghdr>() };
    message.msg_iov = &raw mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = control_bytes;
    let header = unsafe { libc::CMSG_FIRSTHDR(&message) };
    if header.is_null() {
        bail!("could not form artifact descriptor control message");
    }
    unsafe {
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = usize::try_from(libc::CMSG_LEN(descriptor_bytes))?;
        std::ptr::copy_nonoverlapping(
            descriptors.as_ptr(),
            libc::CMSG_DATA(header).cast::<RawFd>(),
            descriptors.len(),
        );
    }
    let sent = unsafe { libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL) };
    if sent < 0 {
        return Err(io::Error::last_os_error()).context("send protected artifact descriptors");
    }
    if usize::try_from(sent)? != payload.len() {
        bail!("artifact descriptor acknowledgement was truncated");
    }
    Ok(())
}

pub fn release_output_paths(directory: &Path) -> Result<Vec<(OsString, PathBuf)>> {
    let mut output = Vec::new();
    for entry in fs::read_dir(directory)
        .with_context(|| format!("list trusted release output {}", directory.display()))?
    {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 {
            output.push((entry.file_name(), entry.path()));
        }
    }
    output.sort_by(|left, right| left.0.cmp(&right.0));
    ensure!(
        !output.is_empty(),
        "trusted release output contains no executable files"
    );
    Ok(output)
}

pub fn freeze_build_artifacts(
    workspace: &ChatWorkspace,
    expected_head: &str,
    expected_scope: &GateScope,
    handoff: &BuildArtifactHandoff,
) -> Result<BuildReceipt> {
    if expected_scope.is_apps() && handoff.kind == ArtifactHandoffKind::Accepted {
        retain_app_preview(
            &workspace.path.join("target"),
            &handoff.publication,
            expected_scope.application_ids(),
        )?;
        let mut advisories = Vec::new();
        for id in expected_scope.application_ids() {
            let payload = handoff
                .publication
                .publication_path(&app_preview_payload_name(id));
            if payload.try_exists()? {
                if let Some(advisory) =
                    app_artifact_size_advisory(OsStr::new(&format!("seeddesk-app-{id}")), &payload)?
                {
                    advisories.push(advisory);
                }
            }
        }
        return Ok(BuildReceipt::gated(expected_head, expected_scope.clone())
            .with_app_size_advisories(advisories));
    }
    let release = workspace.path.join("target/release");
    let mut app_size_advisories = Vec::new();
    for (name, source) in release_output_paths(&release)? {
        handoff
            .publication
            .store(&name, &source)
            .with_context(|| format!("retain release output {:?}", name.to_string_lossy()))?;
        // Measure the frozen copy rather than release output to prevent TOCTOU tampering.
        let protected_source = handoff.publication.pinned_path().join(&name);
        if let Some(advisory) = app_artifact_size_advisory(&name, &protected_source)? {
            app_size_advisories.push(advisory);
        }
        if handoff.kind == ArtifactHandoffKind::VmLab {
            let Some(name) = name.to_str() else {
                bail!("release output name is not UTF-8");
            };
            // Repository apps (except seeddesk-app-catalog) lack root fault instrumentation, so
            // copy their production bytes to {name}-fault.
            if name.starts_with("seeddesk-app-") && name != "seeddesk-app-catalog" {
                let fault_name = OsString::from(format!("{name}-fault"));
                handoff
                    .publication
                    .store(&fault_name, &source)
                    .with_context(|| format!("retain fault-generation app alias {name:?}"))?;
            }
        }
    }
    if handoff.kind == ArtifactHandoffKind::VmLab {
        // gate-output: each fault executable is opened without waiting and checked by its descriptor
        let fault_release = workspace.path.join(".artifacts/fault-target/release");
        if fault_release.is_dir() {
            for (name, source) in release_output_paths(&fault_release)? {
                let Some(name) = name.to_str() else {
                    bail!("fault release output name is not UTF-8");
                };
                if !name.starts_with("seeddesk") {
                    continue;
                }
                let fault_name = OsString::from(format!("{name}-fault"));
                handoff
                    .publication
                    .store(&fault_name, &source)
                    .with_context(|| format!("retain fault release output {name:?}"))?;
            }
        }
    }
    if handoff.kind == ArtifactHandoffKind::Accepted {
        let staged = workspace
            .path
            .join(crate::gate::preview::REPOSITORY_APPS_BESIDE_GENERATION);
        let release = staged.join("release");
        if release.try_exists()? && fs::read_dir(&release)?.next().is_some() {
            let ids = release_output_paths(&release)?
                .into_iter()
                .map(|(name, _)| {
                    name.to_str()
                        .and_then(|name| name.strip_prefix(REPOSITORY_APP_ARTIFACT_PREFIX))
                        .map(str::to_owned)
                        .context("invalid staged repository app name")
                })
                .collect::<Result<Vec<_>>>()?;
            retain_app_preview(&staged, &handoff.publication, &ids)?;
        }
    }
    handoff
        .publication
        .descriptor
        .sync_all()
        .context("sync protected release-output directory")?;
    Ok(BuildReceipt::gated(expected_head, expected_scope.clone())
        .with_app_size_advisories(app_size_advisories))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static DIRECTORY_SYNCS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many directory fences this thread has issued, so a test can prove that
/// work which changes nothing issues none.
#[cfg(any(test, feature = "test-support"))]
pub fn directory_syncs_on_this_thread() -> u64 {
    DIRECTORY_SYNCS.with(std::cell::Cell::get)
}

pub fn sync_directory(path: &Path, label: &str) -> Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    DIRECTORY_SYNCS.with(|syncs| syncs.set(syncs.get() + 1));
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open {label} {} for syncing", path.display()))?;
    let metadata = directory.metadata()?;
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!("{label} is not a real directory owned by this user");
    }
    directory
        .sync_all()
        .with_context(|| format!("sync {label} {}", path.display()))
}

pub fn clear_protected_directory_contents(path: &Path) -> Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            bail!(
                "refusing to clear unexpected protected build output {:?}",
                entry.file_name()
            );
        }
        entries.push(entry.path());
    }
    for entry in entries {
        fs::remove_file(&entry)
            .with_context(|| format!("clear protected build output {}", entry.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::time::{Duration, UNIX_EPOCH};

    thread_local! {
        static AFTER_IMMUTABLE_LSTAT: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    pub(super) fn after_immutable_lstat() {
        let action = AFTER_IMMUTABLE_LSTAT.with_borrow_mut(Option::take);
        if let Some(action) = action {
            action();
        }
    }

    struct ObservationHook;

    impl ObservationHook {
        fn new(action: impl FnOnce() + 'static) -> Self {
            AFTER_IMMUTABLE_LSTAT.with_borrow_mut(|hook| {
                assert!(hook.is_none());
                *hook = Some(Box::new(action));
            });
            Self
        }
    }

    impl Drop for ObservationHook {
        fn drop(&mut self) {
            AFTER_IMMUTABLE_LSTAT.with_borrow_mut(|hook| *hook = None);
        }
    }

    #[test]
    fn immutable_link_tolerates_another_stores_link_and_unlink_between_observations() {
        for unlink in [false, true] {
            let baseline = ProtectedArtifactDirectory::new().unwrap();
            let sibling = ProtectedArtifactDirectory::new().unwrap();
            let destination = ProtectedArtifactDirectory::new().unwrap();
            let name = OsStr::new("runtime");
            baseline.store_bytes(name, b"immutable runtime").unwrap();
            let source = baseline.path.join(name);
            let before = fs::symlink_metadata(&source).unwrap();
            let sibling_path = sibling.path.join(name);
            if unlink {
                fs::hard_link(&source, &sibling_path).unwrap();
            }
            let observed_source = source.clone();
            let _hook = ObservationHook::new(move || {
                if unlink {
                    fs::remove_file(sibling_path).unwrap();
                } else {
                    fs::hard_link(observed_source, sibling_path).unwrap();
                }
            });
            destination.link_immutable(name, &source, None).unwrap();
            let linked = destination.pinned_path().join(name);
            let after = fs::symlink_metadata(&linked).unwrap();
            assert!(immutable_baseline_unchanged(&before, &after));
            assert_eq!(after.nlink(), if unlink { 2 } else { 3 });
            assert_eq!(fs::read(linked).unwrap(), b"immutable runtime");
        }
    }

    #[test]
    fn immutable_link_refuses_path_mode_length_and_nanosecond_mtime_changes() {
        for mutation in ["path", "mode", "length", "mtime-nanoseconds"] {
            let baseline = ProtectedArtifactDirectory::new().unwrap();
            let destination = ProtectedArtifactDirectory::new().unwrap();
            let name = OsStr::new("runtime");
            baseline.store_bytes(name, b"immutable runtime").unwrap();
            let source = baseline.path.join(name);
            let modified = UNIX_EPOCH + Duration::new(10, 100);
            File::open(&source)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(modified))
                .unwrap();
            let observed_source = source.clone();
            let _hook = ObservationHook::new(move || match mutation {
                "path" => {
                    seeddesk_atomic_file::write(&observed_source, b"immutable runtime").unwrap();
                    fs::set_permissions(observed_source, fs::Permissions::from_mode(0o500))
                        .unwrap();
                }
                "mode" => {
                    // Lower permission bits stay protected; full mode must match.
                    fs::set_permissions(observed_source, fs::Permissions::from_mode(0o4500))
                        .unwrap();
                }
                "length" => {
                    fs::set_permissions(&observed_source, fs::Permissions::from_mode(0o700))
                        .unwrap();
                    OpenOptions::new()
                        .write(true)
                        .open(&observed_source)
                        .unwrap()
                        .set_len(1)
                        .unwrap();
                    fs::set_permissions(observed_source, fs::Permissions::from_mode(0o500))
                        .unwrap();
                }
                "mtime-nanoseconds" => {
                    File::open(observed_source)
                        .unwrap()
                        .set_times(
                            fs::FileTimes::new().set_modified(modified + Duration::from_nanos(1)),
                        )
                        .unwrap();
                }
                _ => unreachable!(),
            });
            assert!(
                destination.link_immutable(name, &source, None).is_err(),
                "{mutation}"
            );
            assert!(!destination.pinned_path().join(name).exists(), "{mutation}");
        }
    }
}
