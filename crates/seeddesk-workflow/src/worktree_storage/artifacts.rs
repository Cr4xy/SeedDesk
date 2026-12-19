//! Placement and inventory of private workspace payloads. The small location
//! record lives with Git; payloads live beside the recorded checkout. Readers
//! never infer a new location from today's settings or from a missing checkout.
//!
//! Activation requires the chat owner, process-exclusion and lifecycle claims.
//! It copies before committing the routing record and leaves legacy discovery
//! intact until deletion succeeds. Inventory is shared by both archive reapers.

use super::validate_mutator_worktree_storage_marker;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

/// All recorded payload roots, for recovery and sandbox masking. Invalid
/// records remain errors rather than silently hiding one filesystem's data.
pub fn recorded_payload_roots(common: &Path) -> Result<Vec<PathBuf>> {
    let mut roots = BTreeSet::from([common.join("seeddesk")]);
    let records = common.join("seeddesk").join(LOCATION_DIRECTORY);
    if validate_owned_path(&records)? {
        for entry in fs::read_dir(records)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(identity) = name.to_str().and_then(|s| s.strip_suffix(".json")) {
                if let Some(placement) = read_placement(common, identity)? {
                    roots.insert(validate_worktree(common, identity, &placement.worktree)?);
                }
            }
        }
    }
    let integration = integration_destination(common)?
        .map(|(path, _)| path)
        .unwrap_or_else(|| common.join("seeddesk/merge-manager/integration-worktree"));
    if let Some(root) = integration
        .parent()
        .filter(|p| p.file_name().is_some_and(|s| s == PRIVATE_DIRECTORY))
    {
        roots.insert(root.to_path_buf());
    }
    Ok(roots.into_iter().collect())
}

/// The manager records its placement independently of chat and current
/// settings. Mutator's read-only investigation and warm-cache seeding use the
/// same record even after the legacy integration checkout was retired.
pub fn integration_worktree(common: &Path) -> Result<PathBuf> {
    Ok(integration_destination(common)?
        .filter(|(_, placed)| *placed)
        .map_or_else(
            || common.join("seeddesk/merge-manager/integration-worktree"),
            |(path, _)| path,
        ))
}

/// The daemon and sandbox readers share the complete placement grammar.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationPlacement {
    pub schema: u32,
    pub destination: PathBuf,
    pub copied: bool,
    pub placed: bool,
    pub legacy_inode: Option<(u64, u64)>,
}

/// Includes a pending copy so masking and reservations cover it before publication.
pub fn integration_destination(common: &Path) -> Result<Option<(PathBuf, bool)>> {
    Ok(
        read_integration_placement(&common.join("seeddesk/merge-manager"), common)?
            .map(|r| (r.destination, r.placed)),
    )
}

pub fn read_integration_placement(
    state: &Path,
    common: &Path,
) -> Result<Option<IntegrationPlacement>> {
    let path = state.join("integration-storage.json");
    if !validate_owned_path(&path)? {
        return Ok(None);
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1 && metadata.len() <= 8192,
        "invalid integration placement record"
    );
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 8192, "integration placement is too large");
    let record: IntegrationPlacement = serde_json::from_slice(&bytes)?;
    ensure!(
        record.schema == 1 && (!record.placed || record.copied),
        "invalid integration placement state"
    );
    let root = record
        .destination
        .parent()
        .context("integration placement has no parent")?;
    ensure!(
        record
            .destination
            .file_name()
            .is_some_and(|s| s == "integration-worktree")
            && root.file_name().is_some_and(|s| s == PRIVATE_DIRECTORY)
            && validate_owned_path(root)?,
        "invalid integration placement"
    );
    validate_mutator_worktree_storage_marker(
        root.parent()
            .context("integration placement has no storage")?,
        common,
    )?;
    Ok(Some(record))
}

/// Copy a protected immutable executable once on a destination filesystem,
/// then give each chat a hard link. The pool lock serializes publication and
/// retirement; its digest names bytes, never a path or a mutable source inode.
pub fn pooled_immutable_file(
    source: &File,
    root: &Path,
    common: Option<&Path>,
) -> Result<(File, seeddesk_core::lock_diagnostics::HeldFlock)> {
    use seeddesk_core::lock_diagnostics::{
        publish_lock_context, CrossProcessLockPurpose, LockMode, LockProvenance,
    };
    use sha2::{Digest, Sha256};
    use std::os::fd::AsRawFd;
    ensure!(
        root.file_name().is_some_and(|s| s == PRIVATE_DIRECTORY),
        "immutable pool must be in private workspace storage"
    );
    let root = match common {
        Some(common) => filesystem_pool_root(common, root)?,
        None => root.to_path_buf(),
    };
    let pool = ensure_directory(&root.join(RUNTIME_POOL))?;
    #[allow(clippy::disallowed_methods)]
    // host-open: a lock file opened read-write, which never waits on a pipe, and checked by its descriptor next
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(pool.join(".lock"))?;
    let lock_metadata = lock.metadata()?;
    ensure!(
        lock_metadata.is_file()
            && lock_metadata.uid() == unsafe { libc::geteuid() }
            && lock_metadata.nlink() == 1,
        "invalid immutable runtime pool lock"
    );
    let purpose = CrossProcessLockPurpose::RuntimePoolMutation;
    let lock = hold_runtime_pool_lock(lock, purpose)?;
    publish_lock_context(
        lock.file(),
        purpose,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
    )?;
    // descriptor-path: in-process this process reopens its own locked source
    let source_path = PathBuf::from(format!("/proc/self/fd/{}", source.as_raw_fd()));
    #[allow(clippy::disallowed_methods)]
    // host-open: a descriptor this process already holds and checked
    let mut input = File::open(&source_path)?;
    let before = input.metadata()?;
    ensure!(
        before.is_file()
            && before.uid() == unsafe { libc::geteuid() }
            && before.mode() & 0o777 == 0o500,
        "runtime pool source is not a protected executable"
    );
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 128 * 1024];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    let name: String = digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = pool.join(&name);
    if !validate_owned_path(&path)? {
        let stage = pool.join(format!(".{}", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            #[allow(clippy::disallowed_methods)]
            // host-open: copies from a descriptor this process holds into a fresh name in runtime pool below the private storage root, which no sandbox binds
            fs::copy(&source_path, &stage)?;
            let after = source.metadata()?;
            ensure!(
                after.is_file()
                    && after.uid() == before.uid()
                    && after.mode() == before.mode()
                    && after.len() == before.len()
                    && after.mtime() == before.mtime()
                    && after.mtime_nsec() == before.mtime_nsec(),
                "immutable runtime changed while being copied"
            );
            fs::set_permissions(&stage, fs::Permissions::from_mode(0o500))?;
            #[allow(clippy::disallowed_methods)]
            // host-open: the runtime pool below the private storage root, which no sandbox binds
            File::open(&stage)?.sync_all()?;
            fs::rename(&stage, &path)?;
            #[allow(clippy::disallowed_methods)]
            // host-open: the runtime pool below the private storage root, which no sandbox binds
            File::open(&pool)?.sync_all()?;
            Ok(())
        })();
        let _ = fs::remove_file(stage);
        result?;
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: the runtime pool below the private storage root, which no sandbox binds
    let result = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)?;
    let metadata = result.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == before.uid()
            && metadata.mode() & 0o777 == 0o500
            && metadata.len() == before.len(),
        "invalid immutable runtime pool entry"
    );
    Ok((result, lock))
}

/// Wait for a runtime pool lock, retrying an interrupted wait.
fn hold_runtime_pool_lock(
    mut lock: File,
    purpose: seeddesk_core::lock_diagnostics::CrossProcessLockPurpose,
) -> Result<seeddesk_core::lock_diagnostics::HeldFlock> {
    use seeddesk_core::lock_diagnostics::{HeldFlock, LockMode};
    loop {
        match HeldFlock::acquire(lock, LockMode::Exclusive, false, purpose)? {
            Ok(held) => return Ok(held),
            Err((unlocked, _)) => lock = unlocked,
        }
    }
}

pub const PRIVATE_DIRECTORY: &str = ".seeddesk-private";
pub use seeddesk_core::protected_places::LOCATION_DIRECTORY;
pub const RUNTIME_POOL: &str = "runtime-pool";
pub const CHAT_GROWTH_TARGET_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// Advisory, incarnation-bound allocation. Both allocators read this exact
/// grammar; a stale or incomplete observation restores the full reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatFilesystemUsage {
    pub schema: u32,
    #[serde(default)]
    pub filesystem_allocated_bytes: std::collections::BTreeMap<u64, u64>,
    pub allocated_bytes: u64,
    pub filesystem_device: u64,
    pub directory_inode: u64,
    pub directory_ctime: i64,
    pub directory_ctime_nsec: i64,
    /// Cached total chat size from the same walk, displayed beside its row and restored at startup
    /// without re-walking resting build trees. Optional; records omitting it remain complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_allocated_bytes: Option<u64>,
}

impl ChatFilesystemUsage {
    pub fn read(store: &Path, identity: &str) -> Option<Self> {
        validate_identity(identity).ok()?;
        #[allow(clippy::disallowed_methods)]
        // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(store.join(format!("{identity}.worktree-usage")))
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.len() > 4096
        {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 4096 {
            return None;
        }
        let record: Self = serde_json::from_slice(&bytes).ok()?;
        (record.schema == 2).then_some(record)
    }

    pub fn matches_worktree(&self, worktree: &Path) -> bool {
        fs::symlink_metadata(worktree).is_ok_and(|metadata| {
            metadata.is_dir()
                && metadata.dev() == self.filesystem_device
                && metadata.ino() == self.directory_inode
                && metadata.ctime() == self.directory_ctime
                && metadata.ctime_nsec() == self.directory_ctime_nsec
        })
    }
}

/// One immutable pool per repository and filesystem, even when Settings
/// contains several bases on that device. Only this tiny routing record stays
/// with Git. An unavailable recorded pool is an error, never a copy elsewhere.
fn filesystem_pool_root(common: &Path, requested: &Path) -> Result<PathBuf> {
    use seeddesk_core::lock_diagnostics::{
        publish_lock_context, CrossProcessLockPurpose, LockMode, LockProvenance,
    };
    ensure!(
        validate_owned_path(requested)?,
        "runtime storage is unavailable"
    );
    validate_mutator_worktree_storage_marker(
        requested
            .parent()
            .context("runtime storage has no repository")?,
        common,
    )?;
    let device = fs::metadata(requested)?.dev();
    let shared = ensure_directory(&common.join("seeddesk"))?;
    let records = ensure_directory(&shared.join("runtime-pools"))?;
    #[allow(clippy::disallowed_methods)]
    // host-open: a lock file opened read-write, which never waits on a pipe, and checked by its descriptor next
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(records.join(format!("{device}.lock")))?;
    let metadata = lock.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() } && metadata.nlink() == 1,
        "invalid runtime pool routing lock"
    );
    let purpose = CrossProcessLockPurpose::RuntimePoolMutation;
    let routing = hold_runtime_pool_lock(lock, purpose)?;
    publish_lock_context(
        routing.file(),
        purpose,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
    )?;
    let path = records.join(format!("{device}.json"));
    if validate_owned_path(&path)? {
        #[allow(clippy::disallowed_methods)]
        // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)?;
        ensure!(
            file.metadata()?.is_file() && file.metadata()?.len() <= 8192,
            "invalid runtime pool routing record"
        );
        let mut bytes = Vec::new();
        file.take(8193).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 8192,
            "runtime pool routing record is too large"
        );
        let root: PathBuf = serde_json::from_slice(&bytes)?;
        ensure!(
            root.file_name().is_some_and(|s| s == PRIVATE_DIRECTORY)
                && validate_owned_path(&root)?
                && fs::metadata(&root)?.dev() == device,
            "recorded runtime pool is unavailable"
        );
        validate_mutator_worktree_storage_marker(
            root.parent().context("runtime pool has no repository")?,
            common,
        )?;
        return Ok(root);
    }
    let stage = records.join(format!(".{device}-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        #[allow(clippy::disallowed_methods)]
        // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&stage)?;
        serde_json::to_writer(&mut file, requested)?;
        file.sync_all()?;
        fs::rename(&stage, &path)?;
        #[allow(clippy::disallowed_methods)]
        // host-open: a placement record in the shared state, which every sandbox masks or sees read-only
        File::open(records)?.sync_all()?;
        Ok(())
    })();
    let _ = fs::remove_file(stage);
    result?;
    Ok(requested.to_path_buf())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatStoreKind {
    Proof,
    Lab,
    Baseline,
    /// Legacy variant: no longer written, kept for accounting and removal of older gates.
    Checkpoints,
    AgentCache,
    Soak,
    Vm,
    /// Legacy variant: no longer written, kept for accounting and removal of older Mutators.
    RuntimeComponents,
}

impl ChatStoreKind {
    pub const ALL: [Self; 8] = [
        Self::Proof,
        Self::Lab,
        Self::Baseline,
        Self::Checkpoints,
        Self::AgentCache,
        Self::Soak,
        Self::Vm,
        Self::RuntimeComponents,
    ];

    pub const fn directory(self) -> &'static str {
        match self {
            Self::Proof => crate::merge_manager_protocol::MUTATOR_BUILD_PROOF_DIRECTORY,
            Self::Lab => "mutator-vm-labs",
            Self::Baseline => "mutator-vm-baselines",
            Self::Checkpoints => "gate-checkpoints",
            Self::AgentCache => crate::merge_manager_protocol::MUTATOR_AGENT_CACHE_DIRECTORY,
            Self::Soak => "mutator-flake-soaks",
            Self::Vm => "vm",
            Self::RuntimeComponents => "mutator-runtime-components",
        }
    }

    fn flat(self) -> bool {
        matches!(
            self,
            Self::Proof | Self::Lab | Self::Baseline | Self::RuntimeComponents
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Placement {
    schema: u32,
    worktree: PathBuf,
    /// False is a recoverable copy in progress, never authority to use a
    /// partially copied acceptance receipt or checkpoint.
    placed: bool,
}

pub fn validate_identity(identity: &str) -> Result<()> {
    ensure!(
        identity.len() == 32
            && identity
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid chat storage identity"
    );
    Ok(())
}

/// Check every component, including ancestors. A trusted leaf below a link
/// is not a trusted store. Missing paths are allowed only as an absent suffix.
pub fn validate_owned_path(path: &Path) -> Result<bool> {
    ensure!(path.is_absolute(), "storage path must be absolute");
    let mut current = PathBuf::new();
    let mut missing = false;
    for component in path.components() {
        ensure!(
            matches!(component, Component::RootDir | Component::Normal(_)),
            "storage path must be normalized"
        );
        current.push(component);
        if missing {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                ensure!(
                    !metadata.file_type().is_symlink(),
                    "storage path contains a symbolic link: {}",
                    current.display()
                );
                if current != path {
                    ensure!(
                        metadata.is_dir(),
                        "storage ancestor is not a directory: {}",
                        current.display()
                    );
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => missing = true,
            Err(error) => {
                return Err(error).with_context(|| format!("inspect storage {}", current.display()))
            }
        }
    }
    if !missing {
        ensure!(
            fs::symlink_metadata(path)?.uid() == unsafe { libc::geteuid() },
            "storage is not owned by this user: {}",
            path.display()
        );
    }
    Ok(!missing)
}

pub fn ensure_directory(path: &Path) -> Result<PathBuf> {
    if !validate_owned_path(path)? {
        let parent = path.parent().context("storage directory has no parent")?;
        ensure!(
            validate_owned_path(parent)? && parent.is_dir(),
            "storage parent is unavailable: {}",
            parent.display()
        );
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(e).with_context(|| format!("create private storage {}", path.display()))
            }
        }
    }
    ensure!(
        validate_owned_path(path)? && path.is_dir(),
        "private storage is not a real directory"
    );
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(path.to_path_buf())
}

fn location_path(common: &Path, identity: &str) -> Result<PathBuf> {
    validate_identity(identity)?;
    Ok(common
        .join("seeddesk")
        .join(LOCATION_DIRECTORY)
        .join(format!("{identity}.json")))
}

fn read_placement(common: &Path, identity: &str) -> Result<Option<Placement>> {
    let path = location_path(common, identity)?;
    if !validate_owned_path(&path)? {
        return Ok(None);
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1 && metadata.len() <= 8192,
        "invalid chat storage record"
    );
    let mut bytes = Vec::new();
    Read::by_ref(&mut file).take(8193).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 8192, "chat storage record is too large");
    let placement: Placement = serde_json::from_slice(&bytes)?;
    ensure!(placement.schema == 1, "unsupported chat storage record");
    validate_worktree(common, identity, &placement.worktree)?;
    Ok(Some(placement))
}

fn validate_worktree(common: &Path, identity: &str, worktree: &Path) -> Result<PathBuf> {
    validate_identity(identity)?;
    let storage = worktree.parent().context("chat storage has no parent")?;
    ensure!(
        validate_owned_path(storage)? && storage.is_dir(),
        "recorded chat storage is unavailable"
    );
    validate_mutator_worktree_storage_marker(storage, common)?;
    ensure!(
        worktree
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| {
                name.strip_prefix("chat-")
                    .and_then(|s| s.strip_suffix(&format!("-{identity}")))
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            }),
        "recorded worktree does not belong to this chat"
    );
    Ok(storage.join(PRIVATE_DIRECTORY))
}

fn write_placement(common: &Path, identity: &str, placement: &Placement) -> Result<()> {
    let shared = ensure_directory(&common.join("seeddesk"))?;
    let directory = ensure_directory(&shared.join(LOCATION_DIRECTORY))?;
    let path = location_path(common, identity)?;
    let temporary = directory.join(format!(".{identity}-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        #[allow(clippy::disallowed_methods)]
        // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(placement)?)?;
        file.sync_all()?;
        fs::rename(&temporary, &path)?;
        #[allow(clippy::disallowed_methods)]
        // host-open: a placement record in the shared state, which every sandbox masks or sees read-only
        File::open(&directory)?.sync_all()?;
        Ok(())
    })();
    let _ = fs::remove_file(temporary);
    result
}

/// Read-only routing. An unmigrated chat keeps its legacy stores until an
/// excluded host explicitly activates its recorded placement.
pub fn chat_payload_root(common: &Path, identity: &str) -> Result<PathBuf> {
    match read_placement(common, identity)? {
        Some(placement) if placement.placed => {
            validate_worktree(common, identity, &placement.worktree)
        }
        _ => Ok(common.join("seeddesk")),
    }
}

pub fn chat_store(common: &Path, identity: &str, kind: ChatStoreKind) -> Result<PathBuf> {
    let root = ensure_directory(&chat_payload_root(common, identity)?)?;
    ensure_directory(&root.join(kind.directory()))
}

#[derive(Clone, Debug)]
pub struct ChatArtifact {
    pub path: PathBuf,
    pub kind: ChatStoreKind,
    pub record: bool,
    pub worktree: bool,
}

/// Include both generations of the layout, even midway through migration or
/// after an earlier reaper removed the checkout. Shared images and pools have
/// no single chat owner and are deliberately not in this inventory.
pub fn chat_artifacts(common: &Path, identity: &str) -> Result<Vec<ChatArtifact>> {
    validate_identity(identity)?;
    let mut roots = vec![common.join("seeddesk")];
    if let Some(placement) = read_placement(common, identity)? {
        roots.push(validate_worktree(common, identity, &placement.worktree)?);
    }
    let mut artifacts = Vec::new();
    for root in roots {
        for kind in ChatStoreKind::ALL {
            let store = root.join(kind.directory());
            // Validate the parent before any caller traverses or removes it.
            validate_owned_path(&store)?;
            artifacts.push(ChatArtifact {
                path: store.join(identity),
                kind,
                record: false,
                worktree: false,
            });
            if kind == ChatStoreKind::Vm {
                artifacts.push(ChatArtifact {
                    path: store.join(format!("{identity}.failures")),
                    kind,
                    record: false,
                    worktree: false,
                });
                for suffix in ["run.json", "run.json.new"] {
                    artifacts.push(ChatArtifact {
                        path: store.join(format!("{identity}.{suffix}")),
                        kind,
                        record: true,
                        worktree: false,
                    });
                }
            }
        }
    }
    let mut members = Vec::new();
    for artifact in &artifacts {
        if artifact.kind == ChatStoreKind::Soak && !artifact.record {
            members.extend(soak_member_artifacts(common, identity, &artifact.path)?);
        }
    }
    members.extend(artifacts);
    let mut artifacts = members;
    let mut paths = std::collections::HashSet::new();
    artifacts.retain(|a| paths.insert(a.path.clone()));
    Ok(artifacts)
}

pub fn chat_artifacts_present(common: &Path, identity: &str) -> Result<bool> {
    if super::catalogs::archived_provider_state_reclaimable(common, identity)? {
        return Ok(true);
    }
    for artifact in chat_artifacts(common, identity)? {
        match fs::symlink_metadata(&artifact.path) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("inspect retained chat storage"),
        }
    }
    Ok(false)
}

fn soak_member_artifacts(
    common: &Path,
    identity: &str,
    directory: &Path,
) -> Result<Vec<ChatArtifact>> {
    #[derive(Deserialize)]
    struct Member {
        run_id: String,
        worktree_path: Option<PathBuf>,
    }
    #[derive(Deserialize)]
    struct Soak {
        schema: u32,
        chat_identity: String,
        operation_id: String,
        runs: Vec<Member>,
    }
    let path = directory.join("state.json");
    if !validate_owned_path(&path)? {
        return Ok(Vec::new());
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= 256 * 1024,
        "invalid private soak inventory"
    );
    let mut bytes = Vec::new();
    file.take(256 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 256 * 1024, "soak inventory is too large");
    let soak: Soak = serde_json::from_slice(&bytes)?;
    ensure!(
        soak.schema == 1 && soak.chat_identity == identity && soak.runs.len() <= 8,
        "soak inventory belongs to another chat"
    );
    validate_identity(&soak.operation_id)?;
    let mut result = Vec::new();
    for member in soak.runs {
        validate_identity(&member.run_id)?;
        // Run UUIDs alone never establish ownership: the broker's validated
        // parent status is what assigns each of these legacy stores to a chat.
        for kind in ChatStoreKind::ALL {
            result.push(ChatArtifact {
                path: common
                    .join("seeddesk")
                    .join(kind.directory())
                    .join(&member.run_id),
                kind,
                record: false,
                worktree: false,
            });
        }
        if let Some(worktree) = member.worktree_path {
            let storage = worktree.parent().context("soak worktree has no storage")?;
            ensure!(validate_owned_path(storage)?, "soak storage is unavailable");
            validate_mutator_worktree_storage_marker(storage, common)?;
            ensure!(
                worktree.file_name().and_then(|s| s.to_str())
                    == Some(&format!(
                        "seeddesk-soak-{}-{}",
                        &soak.operation_id[..12],
                        member.run_id
                    )),
                "soak worktree is outside its assigned location"
            );
            if let Some(placement) = read_placement(common, identity)? {
                ensure!(
                    placement.worktree.parent() == Some(storage),
                    "soak worktree is on another chat storage"
                );
            }
            result.push(ChatArtifact {
                path: worktree,
                kind: ChatStoreKind::Soak,
                record: false,
                worktree: true,
            });
        }
    }
    Ok(result)
}

/// Caller must hold lifecycle, owner, and process claims with pending integration/repair excluded.
/// Never delete the placement record here; it remains restoration authority and the retry path for
/// interrupted removals.
pub fn clear_chat_artifacts(common: &Path, identity: &str) -> Result<()> {
    clear_chat_artifacts_with_worktrees(common, identity, |_| {
        bail!("retained soak worktree requires fenced Git cleanup")
    })
}

pub fn clear_chat_artifacts_with_worktrees(
    common: &Path,
    identity: &str,
    mut remove_worktree: impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    let artifacts = chat_artifacts(common, identity)?;
    // Older QEMU workers did not inherit the chat process fence. Their
    // recovery record is an additional veto, never deletion authority: the
    // caller still holds every lifecycle claim even if this PID is absent.
    for artifact in artifacts.iter().filter(|a| a.record) {
        refuse_live_legacy_vm(&artifact.path)?;
    }
    super::catalogs::clear_remote_plugin_catalogs(common, identity)?;
    for artifact in artifacts.iter().filter(|a| a.worktree) {
        validate_owned_path(&artifact.path)?;
        remove_worktree(&artifact.path)?;
    }
    // Leave recovery records until *all* payload removals succeeded.
    for artifact in artifacts
        .iter()
        .filter(|a| !a.record && !a.worktree && a.kind != ChatStoreKind::Soak)
    {
        remove_artifact(artifact)?;
    }
    // Member stores precede their parent status. A failed legacy member
    // deletion must never discard the only record that assigns it to a chat.
    for artifact in artifacts
        .iter()
        .filter(|a| !a.record && !a.worktree && a.kind == ChatStoreKind::Soak)
    {
        remove_artifact(artifact)?;
    }
    for artifact in artifacts.iter().filter(|a| a.record) {
        remove_artifact(artifact)?;
    }
    Ok(())
}

fn refuse_live_legacy_vm(path: &Path) -> Result<()> {
    #[derive(Deserialize)]
    struct Process {
        qemu_pid: u32,
        qemu_start_ticks: u64,
    }
    if !validate_owned_path(path)? {
        return Ok(());
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= 16 * 1024,
        "invalid VM cleanup recovery record"
    );
    let mut bytes = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 16 * 1024,
        "VM cleanup recovery record is too large"
    );
    let Ok(process) = serde_json::from_slice::<Process>(&bytes) else {
        return Ok(());
    };
    if process.qemu_pid <= 1 {
        return Ok(());
    }
    let proc = Path::new("/proc").join(process.qemu_pid.to_string());
    match seeddesk_core::process_facts::reference(&proc, process.qemu_pid) {
        Ok(Some(live)) => ensure!(
            live.start_ticks != process.qemu_start_ticks,
            "the chat's previous VM is still exiting; cleanup remains pending"
        ),
        Ok(None) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).context("verify the previous VM has exited before cleanup")
        }
    }
    Ok(())
}

fn remove_artifact(artifact: &ChatArtifact) -> Result<()> {
    let path = &artifact.path;
    if !validate_owned_path(path)? {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(path)?;
    if artifact.record {
        ensure!(
            metadata.is_file(),
            "chat recovery record is not a regular file"
        );
        fs::remove_file(path)?;
    } else {
        ensure!(
            metadata.is_dir(),
            "chat payload is not an owned real directory"
        );
        if artifact.kind.flat() {
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let metadata = fs::symlink_metadata(entry.path())?;
                ensure!(
                    metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
                    "protected chat payload entry must be a regular file owned by the current user"
                );
            }
        }
        // std's Unix implementation traverses relative to opened directories
        // and unlinks symlinks as leaves. A top-level symlink was refused above.
        fs::remove_dir_all(path)
            .with_context(|| format!("retire private chat files {}", path.display()))?;
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: the folder of chat files this process just retired, below the private storage root, which no sandbox binds
    File::open(path.parent().context("chat payload has no parent")?)?.sync_all()?;
    Ok(())
}

/// Activates a new or quiescent chat by copying bytes (preserving sparse files and hard links)
/// before syncing the routing record; incomplete copies stay retryable chat inventory. Caller must
/// reap any orphan VM first.
pub fn activate_chat_storage(common: &Path, worktree: &Path, identity: &str) -> Result<()> {
    let root = validate_worktree(common, identity, worktree)?;
    let previous = read_placement(common, identity)?;
    if let Some(previous) = &previous {
        ensure!(
            previous.worktree == worktree,
            "chat storage placement changed"
        );
        if previous.placed {
            return Ok(());
        }
    }
    let placement = Placement {
        schema: 1,
        worktree: worktree.to_path_buf(),
        placed: false,
    };
    write_placement(common, identity, &placement)?;
    ensure_directory(&root)?;
    let legacy = common.join("seeddesk");
    // A valid or corrupt recovery record requires recovery, never migration
    // based on a PID or age observation. An absent record is safe only because
    // the caller holds the process-exclusion claim.
    ensure!(
        !legacy
            .join("vm")
            .join(format!("{identity}.run.json"))
            .try_exists()?,
        "the chat's previous VM still needs recovery before storage can move"
    );
    let mut links = std::collections::HashMap::new();
    for kind in ChatStoreKind::ALL {
        let destination_store = ensure_directory(&root.join(kind.directory()))?;
        let destination = ChatArtifact {
            path: destination_store.join(identity),
            kind,
            record: false,
            worktree: false,
        };
        remove_artifact(&destination)?;
        let source = legacy.join(kind.directory()).join(identity);
        if validate_owned_path(&source)? {
            copy_tree(&source, &destination.path, &mut links, Some(common))?;
            #[allow(clippy::disallowed_methods)]
            // host-open: this process's own new copy, which no sandbox binds until the copy is complete
            File::open(&destination_store)?.sync_all()?;
        }
        if kind == ChatStoreKind::Vm {
            let failures = format!("{identity}.failures");
            let destination = ChatArtifact {
                path: destination_store.join(&failures),
                kind,
                record: false,
                worktree: false,
            };
            remove_artifact(&destination)?;
            let source = legacy.join(kind.directory()).join(failures);
            if validate_owned_path(&source)? {
                copy_tree(&source, &destination.path, &mut links, Some(common))?;
                #[allow(clippy::disallowed_methods)]
                // host-open: this process's own new copy, which no sandbox binds until the copy is complete
                File::open(&destination_store)?.sync_all()?;
            }
        }
    }
    write_placement(
        common,
        identity,
        &Placement {
            placed: true,
            ..placement
        },
    )?;
    // Old processes and retained publication descriptors may still name the
    // legacy immutable data. Keep it discoverable until archive authority
    // retires it; new large writes use only the selected filesystem.
    Ok(())
}

fn copy_tree(
    source: &Path,
    destination: &Path,
    links: &mut std::collections::HashMap<(u64, u64), PathBuf>,
    common: Option<&Path>,
) -> Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    ensure!(
        metadata.uid() == unsafe { libc::geteuid() },
        "foreign entry in private chat storage"
    );
    if metadata.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(source)?, destination)?;
    } else if metadata.is_dir() {
        fs::create_dir(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_tree(
                &entry.path(),
                &destination.join(entry.file_name()),
                links,
                common,
            )?;
        }
        fs::set_permissions(destination, metadata.permissions())?;
        #[allow(clippy::disallowed_methods)]
        // host-open: this process's own new copy, which no sandbox binds until the copy is complete
        File::open(destination)?.sync_all()?;
    } else if metadata.is_file() {
        let inode = (metadata.dev(), metadata.ino());
        if let Some(first) = links.get(&inode) {
            fs::hard_link(first, destination)?;
        } else {
            if metadata.mode() & 0o777 == 0o500
                && destination
                    .parent()
                    .is_some_and(|p| fs::metadata(p).is_ok_and(|m| m.dev() == metadata.dev()))
            {
                let source = open_checked_entry(source)?;
                link_open_file(&source, destination)?;
            } else if metadata.mode() & 0o777 == 0o500 {
                if let Some(root) = destination
                    .ancestors()
                    .find(|p| p.file_name().is_some_and(|s| s == PRIVATE_DIRECTORY))
                {
                    let source = open_checked_entry(source)?;
                    let (pooled, _publication) = pooled_immutable_file(&source, root, common)?;
                    link_open_file(&pooled, destination)?;
                } else {
                    copy_sparse_file(source, destination)?;
                }
            } else {
                copy_sparse_file(source, destination)?;
            }
            #[allow(clippy::disallowed_methods)]
            // host-open: this process's own new copy, which no sandbox binds until the copy is complete
            File::open(destination)?.sync_all()?;
            if metadata.nlink() > 1 {
                links.insert(inode, destination.to_path_buf());
            }
        }
    } else {
        bail!("unsupported entry in private chat storage");
    }
    Ok(())
}

/// Opens a regular file just verified by [`copy_tree`] without waiting or following links; since
/// chat storage is writable by the chat, entries swapped after the check are refused rather than
/// waited on.
fn open_checked_entry(source: &Path) -> Result<File> {
    let (Some(parent), Some(name)) = (source.parent(), source.file_name()) else {
        bail!("a copied entry has a folder and a name");
    };
    let (file, _) = seeddesk_core::beneath::open_regular_file(parent, Path::new(name))
        .with_context(|| format!("open {} to copy it", source.display()))?;
    Ok(file)
}

fn link_open_file(source: &File, destination: &Path) -> Result<()> {
    use std::{
        ffi::CString,
        os::{fd::AsRawFd, unix::ffi::OsStrExt},
    };
    // descriptor-path: in-process linkat of this process's own held source
    let source_path = CString::new(format!("/proc/self/fd/{}", source.as_raw_fd()))?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    let result = unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            source_path.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::AT_SYMLINK_FOLLOW,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error()).context("link private immutable runtime");
    }
    Ok(())
}

/// Preserve sparse extents and timestamps, including across filesystems.
/// Extent discovery is an optimization; zero blocks stay holes even on a
/// filesystem without SEEK_DATA. Warm Cargo output keeps its original times.
fn copy_sparse_file(source: &Path, destination: &Path) -> Result<()> {
    use std::io::{Seek, SeekFrom};
    use std::os::fd::AsRawFd;
    let mut input = open_checked_entry(source)?;
    let metadata = input.metadata()?;
    #[allow(clippy::disallowed_methods)]
    // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)?;
    let mut buffer = vec![0_u8; 128 * 1024];
    let mut offset = 0_u64;
    let mut discover_extents = true;
    while offset < metadata.len() {
        let mut end = metadata.len();
        if discover_extents {
            let data =
                unsafe { libc::lseek(input.as_raw_fd(), offset.try_into()?, libc::SEEK_DATA) };
            if data < 0 {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::ENXIO) => break,
                    Some(libc::EINVAL | libc::EOPNOTSUPP) => discover_extents = false,
                    _ => return Err(error).context("find sparse file data"),
                }
            } else {
                offset = data as u64;
                let hole = unsafe { libc::lseek(input.as_raw_fd(), data, libc::SEEK_HOLE) };
                if hole < 0 {
                    return Err(io::Error::last_os_error()).context("find sparse file hole");
                }
                end = (hole as u64).min(metadata.len());
                ensure!(end > offset, "sparse file extent made no progress");
            }
        }
        input.seek(SeekFrom::Start(offset))?;
        output.seek(SeekFrom::Start(offset))?;
        while offset < end {
            let limit = buffer
                .len()
                .min((end - offset).try_into().unwrap_or(usize::MAX));
            let count = input.read(&mut buffer[..limit])?;
            ensure!(count > 0, "sparse file changed during migration");
            if buffer[..count].iter().all(|b| *b == 0) {
                output.seek(SeekFrom::Current(count as i64))?;
            } else {
                output.write_all(&buffer[..count])?;
            }
            offset += count as u64;
        }
    }
    output.set_len(metadata.len())?;
    output.set_permissions(metadata.permissions())?;
    output.set_times(
        fs::FileTimes::new()
            .set_modified(metadata.modified()?)
            .set_accessed(metadata.accessed()?),
    )?;
    output.sync_all()?;
    Ok(())
}

/// Copy a quiescent owned tree while retaining sparse extents, timestamps and
/// in-tree hard links. Publication and lifecycle exclusion belong to the caller.
pub fn copy_owned_tree(source: &Path, destination: &Path, common: &Path) -> Result<()> {
    ensure!(
        validate_owned_path(source)? && source.is_dir(),
        "copy source is not an owned real directory"
    );
    ensure!(
        !validate_owned_path(destination)?,
        "copy destination already exists"
    );
    copy_tree(
        source,
        destination,
        &mut std::collections::HashMap::new(),
        Some(common),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const CHAT: &str = "0123456789abcdef0123456789abcdef";

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let common = temporary.path().join("shared.git");
        fs::create_dir(&common).unwrap();
        let storage = temporary.path().join("selected-volume");
        fs::create_dir(&storage).unwrap();
        super::super::initialize_mutator_worktree_storage_marker(&storage, &common).unwrap();
        let worktree = storage.join(format!("chat-17-{CHAT}"));
        (temporary, common, worktree)
    }

    #[test]
    fn permanent_placement_history_has_no_directory_entry_ceiling() {
        let (temporary, common, worktree) = fixture();
        let storage = worktree.parent().unwrap();
        let records = common.join("seeddesk").join(LOCATION_DIRECTORY);
        fs::create_dir_all(&records).unwrap();
        for index in 0..8193_u32 {
            let identity = format!("{index:032x}");
            let placement = Placement {
                schema: 1,
                worktree: storage.join(format!("chat-17-{identity}")),
                placed: true,
            };
            seeddesk_atomic_file::write(
                records.join(format!("{identity}.json")),
                serde_json::to_vec(&placement).unwrap(),
            )
            .unwrap();
        }
        seeddesk_atomic_file::write(records.join(".publication-in-progress"), b"partial").unwrap();
        let other = temporary.path().join("second-volume");
        fs::create_dir(&other).unwrap();
        super::super::initialize_mutator_worktree_storage_marker(&other, &common).unwrap();
        let identity = "ffffffffffffffffffffffffffffffff";
        seeddesk_atomic_file::write(
            records.join(format!("{identity}.json")),
            serde_json::to_vec(&Placement {
                schema: 1,
                worktree: other.join(format!("chat-18-{identity}")),
                placed: true,
            })
            .unwrap(),
        )
        .unwrap();
        let integration_storage = temporary.path().join("integration-volume");
        fs::create_dir(&integration_storage).unwrap();
        super::super::initialize_mutator_worktree_storage_marker(&integration_storage, &common)
            .unwrap();
        let integration_root = integration_storage.join(PRIVATE_DIRECTORY);
        fs::create_dir(&integration_root).unwrap();
        let state = common.join("seeddesk/merge-manager");
        fs::create_dir(&state).unwrap();
        seeddesk_atomic_file::write(
            state.join("integration-storage.json"),
            serde_json::to_vec(&IntegrationPlacement {
                schema: 1,
                destination: integration_root.join("integration-worktree"),
                copied: true,
                placed: true,
                legacy_inode: None,
            })
            .unwrap(),
        )
        .unwrap();
        let expected: BTreeSet<_> = [
            common.join("seeddesk"),
            storage.join(PRIVATE_DIRECTORY),
            other.join(PRIVATE_DIRECTORY),
            integration_root.clone(),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            recorded_payload_roots(&common).unwrap(),
            expected.into_iter().collect::<Vec<_>>()
        );
        let (recorded_folders, recorded_error) =
            seeddesk_core::protected_places::recorded_storage_folders(&common);
        assert!(recorded_error.is_none(), "{recorded_error:?}");
        assert_eq!(
            recorded_folders,
            BTreeSet::from([storage.to_path_buf(), other.clone(), integration_root])
        );
        let record = records.join(format!("{identity}.json"));
        seeddesk_atomic_file::write(&record, b"invalid").unwrap();
        assert!(recorded_payload_roots(&common).is_err());
        fs::remove_file(&record).unwrap();
        symlink(records.join(format!("{:032x}.json", 0)), &record).unwrap();
        assert!(recorded_payload_roots(&common).is_err());
    }

    #[test]
    fn placement_survives_missing_worktrees_and_inventory_retires_both_layouts() {
        let (_temporary, common, worktree) = fixture();
        let legacy = common.join("seeddesk");
        fs::create_dir(&legacy).unwrap();
        for kind in ChatStoreKind::ALL {
            let payload = legacy.join(kind.directory()).join(CHAT);
            fs::create_dir_all(&payload).unwrap();
            seeddesk_atomic_file::write(payload.join("payload"), b"retained").unwrap();
        }
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        let placed = worktree.parent().unwrap().join(PRIVATE_DIRECTORY);
        assert_eq!(chat_payload_root(&common, CHAT).unwrap(), placed);
        assert!(!worktree.exists());
        for kind in ChatStoreKind::ALL {
            assert_eq!(
                fs::read(placed.join(kind.directory()).join(CHAT).join("payload")).unwrap(),
                b"retained"
            );
        }
        assert!(chat_artifacts_present(&common, CHAT).unwrap());
        clear_chat_artifacts(&common, CHAT).unwrap();
        assert!(!chat_artifacts_present(&common, CHAT).unwrap());
        assert!(location_path(&common, CHAT).unwrap().is_file());
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        assert_eq!(chat_payload_root(&common, CHAT).unwrap(), placed);
    }

    #[test]
    fn interrupted_retirement_keeps_discovery_and_never_follows_a_link() {
        let (temporary, common, worktree) = fixture();
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        let outside = temporary.path().join("unrelated");
        fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(outside.join("keep"), b"unrelated").unwrap();
        let store = chat_store(&common, CHAT, ChatStoreKind::Vm).unwrap();
        let scratch = store.join(CHAT);
        symlink(&outside, &scratch).unwrap();
        seeddesk_atomic_file::write(store.join(format!("{CHAT}.run.json")), b"recovery evidence")
            .unwrap();
        assert!(clear_chat_artifacts(&common, CHAT).is_err());
        assert!(location_path(&common, CHAT).unwrap().is_file());
        assert!(store.join(format!("{CHAT}.run.json")).is_file());
        assert!(outside.join("keep").is_file());
        fs::remove_file(&scratch).unwrap();
        fs::create_dir(&scratch).unwrap();
        symlink(&outside, scratch.join("nested-link")).unwrap();
        clear_chat_artifacts(&common, CHAT).unwrap();
        assert!(outside.join("keep").is_file());
        assert!(!chat_artifacts_present(&common, CHAT).unwrap());
    }

    #[test]
    fn migration_preserves_sparse_files_hard_links_and_warm_output_times() {
        use std::io::{Seek, SeekFrom};
        let (_temporary, common, worktree) = fixture();
        let source = common
            .join("seeddesk")
            .join(ChatStoreKind::AgentCache.directory())
            .join(CHAT);
        fs::create_dir_all(&source).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        let mut file = File::create(source.join("sparse")).unwrap();
        file.write_all(b"start").unwrap();
        file.seek(SeekFrom::Start(64 * 1024 * 1024)).unwrap();
        file.write_all(b"end").unwrap();
        let original = file.metadata().unwrap();
        fs::hard_link(source.join("sparse"), source.join("linked")).unwrap();
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        let destination = chat_store(&common, CHAT, ChatStoreKind::AgentCache)
            .unwrap()
            .join(CHAT);
        let copied = fs::metadata(destination.join("sparse")).unwrap();
        assert_eq!(copied.len(), original.len());
        assert!(copied.blocks() * 512 < 1024 * 1024);
        assert_eq!(copied.modified().unwrap(), original.modified().unwrap());
        assert_eq!(
            copied.ino(),
            fs::metadata(destination.join("linked")).unwrap().ino()
        );
    }

    #[test]
    fn immutable_payload_copies_are_shared_by_chats_on_the_selected_storage() {
        let (_temporary, common, worktree) = fixture();
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        let root = chat_payload_root(&common, CHAT).unwrap();
        let source = common.join("executable");
        seeddesk_atomic_file::write(&source, vec![42; 65536]).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o500)).unwrap();
        let source = File::open(source).unwrap();
        let (first, lock) = pooled_immutable_file(&source, &root, Some(&common)).unwrap();
        link_open_file(&first, &root.join("first-chat-reference")).unwrap();
        drop(lock);
        let other_storage = common.parent().unwrap().join("second-base");
        fs::create_dir(&other_storage).unwrap();
        super::super::initialize_mutator_worktree_storage_marker(&other_storage, &common).unwrap();
        let other_root = ensure_directory(&other_storage.join(PRIVATE_DIRECTORY)).unwrap();
        let (second, _lock) = pooled_immutable_file(&source, &other_root, Some(&common)).unwrap();
        link_open_file(&second, &other_root.join("second-chat-reference")).unwrap();
        assert_eq!(
            first.metadata().unwrap().ino(),
            second.metadata().unwrap().ino()
        );
        assert_eq!(first.metadata().unwrap().nlink(), 3);
    }

    #[test]
    fn migration_refuses_a_run_record_and_keeps_the_partial_location_discoverable() {
        let (_temporary, common, worktree) = fixture();
        let vm = common.join("seeddesk/vm");
        fs::create_dir_all(vm.join(CHAT)).unwrap();
        seeddesk_atomic_file::write(vm.join(CHAT).join("disk"), b"warm").unwrap();
        let record = vm.join(format!("{CHAT}.run.json"));
        seeddesk_atomic_file::write(&record, b"must recover first").unwrap();
        assert!(activate_chat_storage(&common, &worktree, CHAT).is_err());
        assert_eq!(
            chat_payload_root(&common, CHAT).unwrap(),
            common.join("seeddesk")
        );
        assert!(chat_artifacts_present(&common, CHAT).unwrap());
        fs::remove_file(record).unwrap();
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        assert_eq!(
            fs::read(
                chat_store(&common, CHAT, ChatStoreKind::Vm)
                    .unwrap()
                    .join(CHAT)
                    .join("disk")
            )
            .unwrap(),
            b"warm"
        );
    }

    #[test]
    fn a_partial_deletion_keeps_its_record_and_retries_the_remaining_payload() {
        let (_temporary, common, worktree) = fixture();
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        let proof = chat_store(&common, CHAT, ChatStoreKind::Proof)
            .unwrap()
            .join(CHAT);
        fs::create_dir(&proof).unwrap();
        seeddesk_atomic_file::write(proof.join("output"), b"retire first").unwrap();
        let cache = chat_store(&common, CHAT, ChatStoreKind::AgentCache)
            .unwrap()
            .join(CHAT);
        fs::create_dir_all(cache.join("busy")).unwrap();
        seeddesk_atomic_file::write(cache.join("busy/file"), b"retry later").unwrap();
        fs::set_permissions(cache.join("busy"), fs::Permissions::from_mode(0o500)).unwrap();
        let result = clear_chat_artifacts(&common, CHAT);
        // Restore permissions before any assertion so failure itself never
        // strands a fixture that its TempDir cannot remove.
        fs::set_permissions(cache.join("busy"), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err());
        assert!(!proof.exists());
        assert!(chat_artifacts_present(&common, CHAT).unwrap());
        assert!(location_path(&common, CHAT).unwrap().is_file());
        clear_chat_artifacts(&common, CHAT).unwrap();
        assert!(!chat_artifacts_present(&common, CHAT).unwrap());
    }

    #[test]
    fn legacy_soak_inventory_survives_failed_member_cleanup() {
        let (_temporary, common, worktree) = fixture();
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        let operation = "abababababababababababababababab";
        let member = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
        let soak = chat_store(&common, CHAT, ChatStoreKind::Soak)
            .unwrap()
            .join(CHAT);
        fs::create_dir(&soak).unwrap();
        let member_worktree = worktree
            .parent()
            .unwrap()
            .join(format!("seeddesk-soak-{}-{member}", &operation[..12]));
        fs::create_dir(&member_worktree).unwrap();
        seeddesk_atomic_file::write(
            soak.join("state.json"),
            serde_json::to_vec(&serde_json::json!({
                "schema": 1, "chat_identity": CHAT, "operation_id": operation,
                "runs": [{"run_id": member, "worktree_path": member_worktree}]
            }))
            .unwrap(),
        )
        .unwrap();
        let cache = common
            .join("seeddesk")
            .join(ChatStoreKind::AgentCache.directory())
            .join(member);
        fs::create_dir_all(&cache).unwrap();
        seeddesk_atomic_file::write(cache.join("retained"), b"member cache").unwrap();
        assert!(chat_artifacts(&common, CHAT)
            .unwrap()
            .iter()
            .any(|a| a.path == cache));
        let result = clear_chat_artifacts_with_worktrees(&common, CHAT, |_| {
            bail!("Git removal interrupted")
        });
        assert!(result.is_err());
        assert!(soak.join("state.json").exists());
        assert!(cache.exists());
        clear_chat_artifacts_with_worktrees(&common, CHAT, |path| {
            assert_eq!(path, member_worktree);
            fs::remove_dir_all(path)?;
            Ok(())
        })
        .unwrap();
        assert!(!cache.exists());
        assert!(!chat_artifacts_present(&common, CHAT).unwrap());
    }

    #[test]
    fn migration_crosses_filesystems_without_expanding_a_sparse_guest() {
        let (_temporary, common, _) = fixture();
        let volume = tempfile::tempdir_in("/dev/shm").unwrap();
        assert_ne!(
            fs::metadata(&common).unwrap().dev(),
            fs::metadata(volume.path()).unwrap().dev(),
            "this Linux test needs the independent shared-memory filesystem"
        );
        super::super::initialize_mutator_worktree_storage_marker(volume.path(), &common).unwrap();
        let worktree = volume.path().join(format!("chat-29-{CHAT}"));
        let vm = common.join("seeddesk/vm").join(CHAT);
        fs::create_dir_all(&vm).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        let file = File::create(vm.join("guest.qcow2")).unwrap();
        file.set_len(4 * 1024 * 1024 * 1024).unwrap();
        let proof = common
            .join("seeddesk")
            .join(ChatStoreKind::Proof.directory())
            .join(CHAT);
        fs::create_dir_all(&proof).unwrap();
        seeddesk_atomic_file::write(proof.join("executable"), vec![7; 8192]).unwrap();
        fs::set_permissions(proof.join("executable"), fs::Permissions::from_mode(0o500)).unwrap();
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        let root = chat_payload_root(&common, CHAT).unwrap();
        let guest = fs::metadata(root.join("vm").join(CHAT).join("guest.qcow2")).unwrap();
        assert_eq!(guest.len(), 4 * 1024 * 1024 * 1024);
        assert_eq!(guest.blocks(), 0);
        let runtime = fs::metadata(
            root.join(ChatStoreKind::Proof.directory())
                .join(CHAT)
                .join("executable"),
        )
        .unwrap();
        assert_eq!(runtime.dev(), guest.dev());
        assert_eq!(
            runtime.nlink(),
            2,
            "the destination pool owns the shared immutable inode"
        );
        clear_chat_artifacts(&common, CHAT).unwrap();
        assert!(!chat_artifacts_present(&common, CHAT).unwrap());
    }

    #[test]
    fn a_live_legacy_vm_record_vetoes_archive_retirement() {
        let (_temporary, common, worktree) = fixture();
        activate_chat_storage(&common, &worktree, CHAT).unwrap();
        let store = chat_store(&common, CHAT, ChatStoreKind::Vm).unwrap();
        fs::create_dir(store.join(CHAT)).unwrap();
        seeddesk_atomic_file::write(store.join(CHAT).join("guest"), b"still in use").unwrap();
        let pid = std::process::id();
        let live =
            seeddesk_core::process_facts::reference(&Path::new("/proc").join(pid.to_string()), pid)
                .unwrap()
                .unwrap();
        let record = store.join(format!("{CHAT}.run.json"));
        seeddesk_atomic_file::write(
            &record,
            serde_json::to_vec(
                &serde_json::json!({"qemu_pid": pid, "qemu_start_ticks": live.start_ticks}),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(clear_chat_artifacts(&common, CHAT)
            .unwrap_err()
            .to_string()
            .contains("still exiting"));
        assert!(store.join(CHAT).join("guest").is_file());
        assert!(record.exists());
        seeddesk_atomic_file::write(
            &record,
            serde_json::to_vec(&serde_json::json!({"qemu_pid": pid, "qemu_start_ticks": 0}))
                .unwrap(),
        )
        .unwrap();
        clear_chat_artifacts(&common, CHAT).unwrap();
        assert!(!record.exists());
    }
}
