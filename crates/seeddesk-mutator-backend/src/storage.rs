//! Accounts for a Mutator chat's disk usage across its worktree, provider cache,
//! transcript/attachments, retained bundles, and guest overlay, deduplicating hard links. Shared
//! Git objects, repo-wide caches, and shared directory metadata are deliberately excluded.

use crate::events::mpsc::{Receiver, SyncSender};
#[cfg(test)]
use crate::vm_controller::VM_STATE_DIRECTORY_NAME;
use crate::{
    is_chat_identity, read_git_topology_file, staged_chat_identity, ChatStore,
    ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME, ATTACHMENT_BUNDLE_STAGE_PREFIX,
    ATTACHMENT_BUNDLE_STAGE_SUFFIX, ATTACHMENT_FILE_STAGE_PREFIX, ATTACHMENT_FILE_STAGE_SUFFIX,
    CHAT_ATTACHMENT_DIRECTORY_NAME, CHAT_CHANGE_NOTICE_DIRECTORY_NAME, CHAT_STAGE_DIRECTORY_NAME,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_workflow::worktree_storage::peaks::StoragePhase;
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

/// Refresh cadence (15s) for recursive metadata walks across large build trees: slow enough to stay
/// off sidebar frame/status clocks while tracking active builds.
pub const CHAT_STORAGE_REFRESH_INTERVAL: Duration = Duration::from_secs(15);
/// A transiently changing or unavailable directory gets another chance
/// sooner than an ordinary refresh, but never on every Wayland turn.
pub const CHAT_STORAGE_RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// How often an idle scheduler checks for a newly discovered or invalidated
/// chat. This keeps the no-work path out of the frame clock without making a
/// new row wait for the ordinary measurement interval.
pub const CHAT_STORAGE_IDLE_RECHECK_INTERVAL: Duration = Duration::from_secs(1);
const DISK_BLOCK_BYTES: u64 = 512;
const STORAGE_WORKER_NICE: libc::c_int = 10;

#[derive(Debug)]
pub struct ChatStorageUsage {
    allocated_bytes: Option<u64>,
    /// Raw checkout allocation, retained independently from the complete chat
    /// total and the apportioned per-filesystem placement observations.
    worktree_allocated_bytes: Option<u64>,
    filesystem_allocated_bytes: BTreeMap<u64, u64>,
    next_measurement: Option<Instant>,
    /// Suppresses periodic re-walks while the chat is idle; re-walking resting build trees every
    /// interval kept a CPU core busy in unused windows.
    resting: bool,
    last_failure: Option<String>,
    /// Bumped on ownership changes so an in-flight reading from before an archive or restore cannot
    /// suppress measuring a replacement checkout at the same path.
    generation: u64,
}

impl ChatStorageUsage {
    pub fn placement_changed(&self, reading: &ChatStorageReading) -> bool {
        self.filesystem_allocated_bytes != reading.filesystem_allocated_bytes
    }

    /// A newly listed chat is measured as soon as the one bounded worker can
    /// reach it. Until then the row shows no invented zero.
    pub fn pending() -> Self {
        Self {
            allocated_bytes: None,
            worktree_allocated_bytes: None,
            filesystem_allocated_bytes: BTreeMap::new(),
            next_measurement: Some(seeddesk_core::clock::behaviour()),
            resting: false,
            last_failure: None,
            generation: 0,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.next_measurement
    }
    pub fn stop_refreshing(&mut self) {
        self.next_measurement = None;
        self.resting = false;
    }

    pub fn rest(&mut self) {
        self.next_measurement = None;
        self.resting = true;
    }

    pub fn is_resting(&self) -> bool {
        self.resting
    }

    pub fn resume(&mut self) {
        if std::mem::take(&mut self.resting) {
            self.next_measurement = Some(seeddesk_core::clock::behaviour());
        }
    }

    pub fn is_due(&self, now: Instant) -> bool {
        self.next_measurement.is_some_and(|next| now >= next)
    }

    /// Ask for a fresh reading after a known ownership change, while keeping
    /// the last truthful figure visible until the worker replaces it.
    pub fn refresh_now(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.next_measurement = Some(seeddesk_core::clock::behaviour());
        self.resting = false;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Adopt one complete measurement, answering whether the drawn figure
    /// changed and whether this recovers a previously reported failure.
    pub fn record(&mut self, reading: ChatStorageReading, now: Instant) -> (bool, bool) {
        let changed = self.allocated_bytes != Some(reading.allocated_bytes)
            || self.worktree_allocated_bytes != Some(reading.worktree_allocated_bytes);
        let recovered = self.last_failure.take().is_some();
        self.allocated_bytes = Some(reading.allocated_bytes);
        self.worktree_allocated_bytes = Some(reading.worktree_allocated_bytes);
        self.filesystem_allocated_bytes = reading.filesystem_allocated_bytes;
        self.next_measurement = Some(now + CHAT_STORAGE_REFRESH_INTERVAL);
        (changed, recovered)
    }

    /// Pace a failed reading and answer whether its diagnostic is new. The
    /// last complete figure remains visible; a partial walk is never shown as
    /// the chat having become smaller.
    pub fn record_failure(&mut self, failure: String, now: Instant) -> bool {
        let changed = self.last_failure.as_deref() != Some(failure.as_str());
        self.last_failure = Some(failure);
        self.next_measurement = Some(now + CHAT_STORAGE_RETRY_INTERVAL);
        changed
    }

    pub fn label(&self) -> Option<String> {
        self.allocated_bytes.map(storage_bytes_label)
    }

    pub fn compact_label(&self) -> Option<String> {
        self.allocated_bytes.map(storage_bytes_compact_label)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn worktree_allocated_bytes(&self) -> Option<u64> {
        self.worktree_allocated_bytes
    }

    pub fn restore_worktree_allocated_bytes(&mut self, allocated_bytes: Option<u64>) {
        self.worktree_allocated_bytes = allocated_bytes;
        self.filesystem_allocated_bytes.clear();
    }

    pub fn restore_filesystem_allocated_bytes(&mut self, bytes: BTreeMap<u64, u64>) {
        self.filesystem_allocated_bytes = bytes;
    }

    /// Restores the sidecar reading and puts the chat into rest immediately, avoiding minutes of
    /// multi-core build-tree re-walks across ~100 resting chats at window startup until resume
    /// fires.
    pub fn restore_allocated_bytes(&mut self, allocated_bytes: Option<u64>) {
        if let Some(bytes) = allocated_bytes {
            self.allocated_bytes = Some(bytes);
            self.rest();
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn allocated_bytes(&self) -> Option<u64> {
        self.allocated_bytes
    }
}

/// One complete accounting pass. The total is what a person sees beside the
/// chat; placement uses separate apportioned observations for each filesystem,
/// while the raw worktree subtotal remains available for checkout diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatStorageReading {
    pub phase: StoragePhase,
    pub allocated_bytes: u64,
    pub worktree_allocated_bytes: u64,
    pub filesystem_allocated_bytes: BTreeMap<u64, u64>,
    pub worktree_filesystem_device: u64,
    pub worktree_directory_inode: u64,
    pub worktree_directory_ctime: i64,
    pub worktree_directory_ctime_nsec: i64,
}

/// Formats allocated bytes using binary (1024) thresholds with decimal-looking unit names
/// intentionally, matching Mutator filesystem and build-size UI accounting.
pub fn storage_bytes_label(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    const TIB: u64 = GIB * 1024;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{:.1} KB", bytes as f64 / KIB as f64)
    } else if bytes < GIB {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    } else if bytes < TIB {
        format!("{:.1} GB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.1} TB", bytes as f64 / TIB as f64)
    }
}

/// `bytes` in the fewest characters that still compare at a glance: a whole
/// number with a one-letter unit, and one decimal under ten of that unit, so
/// a chat of 2.1 GB is not read as one of 2 GB beside one of 20 GB.
pub fn storage_bytes_compact_label(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit > 0 && value < 9.95 {
        format!("{value:.1}{}", UNITS[unit])
    } else {
        format!("{value:.0}{}", UNITS[unit])
    }
}

pub struct ChatStorageRequest {
    pub serial: u64,
    pub identity: String,
    pub workspace_path: PathBuf,
    pub generation: u64,
}

/// One complete measurement, still tied to the workspace path that was read
/// so an archive/recreation race cannot put an old checkout's figure on the
/// replacement row.
pub struct ChatStorageResult {
    pub serial: u64,
    pub identity: String,
    pub workspace_path: PathBuf,
    pub generation: u64,
    pub outcome: Result<ChatStorageReading, String>,
}

/// Start one persistent worker. Requests are issued one at a time and both
/// channels are bounded by the frontend, so a slow disk means stale figures,
/// never a blocked Wayland thread or an accumulating thread per chat.
pub fn spawn_chat_storage_worker(
    store: ChatStore,
    common_git_directory: PathBuf,
    requests: Receiver<ChatStorageRequest>,
    results: SyncSender<ChatStorageResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-chat-storage".to_owned())
        .spawn(move || {
            // A walk of a build tree is the window's least urgent work: on
            // Linux a thread's niceness is its own, so this one yields to
            // the threads that draw and answer the person.
            // SAFETY: gettid and setpriority take and return plain integers.
            unsafe {
                let thread = libc::gettid();
                libc::setpriority(
                    libc::PRIO_PROCESS,
                    thread as libc::id_t,
                    STORAGE_WORKER_NICE,
                );
            }
            while let Ok(request) = requests.recv() {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let reading = measure_chat_storage(&store, &common_git_directory, &request)?;
                    if let Err(error) = store.write_chat_worktree_usage(
                        &request.identity,
                        &seeddesk_workflow::worktree_storage::artifacts::ChatFilesystemUsage {
                            schema: crate::CHAT_SIDECAR_SCHEMA,
                            allocated_bytes: reading.worktree_allocated_bytes,
                            filesystem_device: reading.worktree_filesystem_device,
                            directory_inode: reading.worktree_directory_inode,
                            directory_ctime: reading.worktree_directory_ctime,
                            directory_ctime_nsec: reading.worktree_directory_ctime_nsec,
                            filesystem_allocated_bytes: reading.filesystem_allocated_bytes.clone(),
                            chat_allocated_bytes: Some(reading.allocated_bytes),
                        },
                    ) {
                        let _ = crate::diagnostic_line(format!(
                            "mutator_chat_worktree_usage_unstored chat={} reason={}\n",
                            request.identity,
                            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                        ));
                    }
                    // Do not seed lifetime statistics from the tiny remnants
                    // of a workspace already cleaned before peak tracking began.
                    if reading.worktree_filesystem_device != 0 {
                        if let Err(error) = seeddesk_workflow::worktree_storage::peaks::observe(
                            &common_git_directory,
                            &request.identity,
                            reading.phase,
                            reading.allocated_bytes,
                            &reading.filesystem_allocated_bytes,
                            crate::now_unix_ms(),
                        ) {
                            let _ = crate::diagnostic_line(format!(
                                "mutator_chat_storage_peak_unstored reason={error:#}\n"
                            ));
                        }
                    }
                    Ok::<_, anyhow::Error>(reading)
                }))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("chat storage measurement panicked")))
                .map_err(|error| format!("{error:#}"));
                let result = ChatStorageResult {
                    serial: request.serial,
                    identity: request.identity,
                    workspace_path: request.workspace_path,
                    generation: request.generation,
                    outcome,
                };
                if results.send(result).is_err() {
                    break;
                }
            }
        })
        .map(|_| ())
        .context("start chat storage worker")
}

fn measure_chat_storage(
    store: &ChatStore,
    common_git_directory: &Path,
    request: &ChatStorageRequest,
) -> Result<ChatStorageReading> {
    ensure!(
        is_chat_identity(&request.identity),
        "invalid chat identity for storage measurement"
    );
    let identity = request.identity.as_str();
    let shared = &store.shared_state_directory;
    let mut usage = AllocatedDiskUsage::default();

    let inspect_worktree = || -> Result<Option<fs::Metadata>> {
        match fs::symlink_metadata(&request.workspace_path) {
            Ok(metadata) => {
                ensure!(
                    metadata.is_dir() && !metadata.file_type().is_symlink(),
                    "chat worktree root is not a real directory"
                );
                Ok(Some(metadata))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).context("inspect chat worktree for storage measurement"),
        }
    };
    let worktree_before = inspect_worktree()?;
    usage.add_tree(&request.workspace_path)?;
    let worktree_allocated_bytes = usage.bytes;
    let worktree_after = inspect_worktree()?;
    let stamp = |m: &fs::Metadata| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec());
    ensure!(
        worktree_before.as_ref().map(stamp) == worktree_after.as_ref().map(stamp),
        "chat worktree root changed during storage measurement"
    );
    if let Some(private_git) =
        linked_worktree_git_directory(&request.workspace_path, common_git_directory)?
    {
        usage.add_tree(&private_git)?;
    }

    usage.add_tree(&shared.join(CHAT_ATTACHMENT_DIRECTORY_NAME).join(identity))?;
    for artifact in seeddesk_workflow::worktree_storage::artifacts::chat_artifacts(
        common_git_directory,
        identity,
    )? {
        usage.add_tree(&artifact.path)?;
        if matches!(
            artifact.kind,
            seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Vm
                | seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Lab
                | seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Baseline
        ) && artifact.path.try_exists()?
        {
            usage.phase = StoragePhase::VmPayloads;
        }
        if artifact.worktree {
            if let Some(private) =
                linked_worktree_git_directory(&artifact.path, common_git_directory)?
            {
                usage.add_tree(&private)?;
            }
        }
    }
    usage.add_tree(
        &shared
            .join(seeddesk_workflow::worktree_storage::artifacts::LOCATION_DIRECTORY)
            .join(format!("{identity}.json")),
    )?;
    usage.add_tree(
        &shared
            .join(CHAT_CHANGE_NOTICE_DIRECTORY_NAME)
            .join(identity),
    )?;
    usage.add_selected_children(&store.directory, |name| {
        chat_store_entry_belongs_to(name, identity)
    })?;

    usage.add_selected_children(&shared.join(crate::GATE_LOG_DIRECTORY_NAME), |name| {
        name.to_str()
            .and_then(crate::gate_log_name_parts)
            .is_some_and(|(chat, _)| chat == identity)
    })?;
    usage.add_selected_children(&shared.join("mutator-agent-chat-view"), |name| {
        chat_store_entry_belongs_to(name, identity)
    })?;

    // Publication stages are not underneath their final per-chat directory,
    // but they still reserve real blocks for that chat while in flight.
    usage.add_selected_children(&store.directory.join(CHAT_STAGE_DIRECTORY_NAME), |name| {
        staged_chat_identity(name) == Some(identity)
    })?;
    let attachment_stages = shared
        .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
        .join(ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME);
    usage.add_selected_children(&attachment_stages, |name| {
        attachment_stage_belongs_to(name, identity)
    })?;

    Ok(ChatStorageReading {
        phase: usage.phase,
        allocated_bytes: usage.bytes,
        worktree_allocated_bytes,
        filesystem_allocated_bytes: usage.filesystem_bytes,
        worktree_filesystem_device: worktree_before.as_ref().map_or(0, MetadataExt::dev),
        worktree_directory_inode: worktree_before.as_ref().map_or(0, MetadataExt::ino),
        worktree_directory_ctime: worktree_before.as_ref().map_or(0, MetadataExt::ctime),
        worktree_directory_ctime_nsec: worktree_before.as_ref().map_or(0, MetadataExt::ctime_nsec),
    })
}

fn chat_store_entry_belongs_to(name: &OsStr, identity: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.starts_with(identity.as_bytes())
        || bytes
            .strip_prefix(b".")
            .is_some_and(|body| body.starts_with(identity.as_bytes()))
}

fn attachment_stage_belongs_to(name: &OsStr, identity: &str) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    [
        (
            ATTACHMENT_BUNDLE_STAGE_PREFIX,
            ATTACHMENT_BUNDLE_STAGE_SUFFIX,
        ),
        (ATTACHMENT_FILE_STAGE_PREFIX, ATTACHMENT_FILE_STAGE_SUFFIX),
    ]
    .into_iter()
    .any(|(prefix, suffix)| {
        name.strip_prefix(prefix)
            .and_then(|body| body.strip_suffix(suffix))
            .is_some_and(|body| {
                body.starts_with(identity) && body[identity.len()..].starts_with('-')
            })
    })
}

/// Resolves a linked checkout's Git admin directory while treating the pointer as untrusted input:
/// admits only an owned real directory directly under this repo's worktrees directory.
fn linked_worktree_git_directory(
    workspace: &Path,
    common_git_directory: &Path,
) -> Result<Option<PathBuf>> {
    let pointer_path = workspace.join(".git");
    let metadata = match fs::symlink_metadata(&pointer_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = common_git_directory.join("worktrees");
            if !seeddesk_workflow::worktree_storage::artifacts::validate_owned_path(&parent)? {
                return Ok(None);
            }
            // A workspace chat's directory holds no `.git`; its private Git
            // directory carries the directory's own name, and so does a
            // retained one Git named after the checkout it was made for.
            if let Some(leaf) = workspace.file_name() {
                let named = parent.join(leaf);
                if seeddesk_workflow::worktree_storage::artifacts::validate_owned_path(&named)? {
                    return Ok(Some(named));
                }
            }
            for (count, entry) in fs::read_dir(&parent)?.enumerate() {
                ensure!(count < 8192, "private Git directory scan exceeds its bound");
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let path = entry.path();
                // A private Git directory kept for a worktree that is not
                // open yet names no checkout.
                if !path.join("gitdir").exists() {
                    continue;
                }
                let pointer =
                    read_git_topology_file(&path.join("gitdir"), "retained worktree backlink")?;
                if pointer.strip_suffix(b"\n").unwrap_or(&pointer)
                    == pointer_path.as_os_str().as_bytes()
                {
                    ensure!(
                        seeddesk_workflow::worktree_storage::artifacts::validate_owned_path(&path)?,
                        "retained private Git directory is unavailable"
                    );
                    return Ok(Some(path));
                }
            }
            return Ok(None);
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!("inspect linked-worktree pointer {}", pointer_path.display())
            })
        }
    };
    ensure!(metadata.is_file(), "linked-worktree pointer is not a file");
    let mut bytes = read_git_topology_file(&pointer_path, "linked-worktree pointer")?;
    while matches!(bytes.last(), Some(b'\n' | b'\r')) {
        bytes.pop();
    }
    let path = bytes
        .strip_prefix(b"gitdir: ")
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(OsStr::from_bytes(path)))
        .context("linked-worktree pointer has invalid contents")?;
    ensure!(
        path.is_absolute(),
        "linked-worktree pointer is not absolute"
    );

    let expected_parent = fs::canonicalize(common_git_directory.join("worktrees"))
        .context("resolve common linked-worktree directory")?;
    let resolved = fs::canonicalize(&path).with_context(|| {
        format!(
            "resolve private linked-worktree directory {}",
            path.display()
        )
    })?;
    let resolved_metadata = fs::symlink_metadata(&resolved)?;
    ensure!(
        resolved.parent() == Some(expected_parent.as_path())
            && resolved_metadata.is_dir()
            && !resolved_metadata.file_type().is_symlink()
            && resolved_metadata.uid() == unsafe { libc::geteuid() },
        "private linked-worktree directory is outside the repository or is not an owned real directory"
    );
    Ok(Some(resolved))
}

/// In-process GNU du semantics: counts 512-byte allocated blocks once per inode, counting
/// symlinks/special entries by their own inode without following them.
#[derive(Default)]
struct AllocatedDiskUsage {
    bytes: u64,
    seen: HashSet<(u64, u64)>,
    filesystem_bytes: BTreeMap<u64, u64>,
    phase: StoragePhase,
}

impl AllocatedDiskUsage {
    fn add_tree(&mut self, root: &Path) -> Result<()> {
        let mut pending = vec![root.to_path_buf()];
        while let Some(path) = pending.pop() {
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("inspect chat storage entry {}", path.display()))
                }
            };
            if metadata.is_dir() && path.file_name().is_some_and(|name| name == "target") {
                self.phase = self.phase.max(StoragePhase::BuildOutputs);
            }
            // Apportions filesystem placement by allocated / nlink so shared runtime inodes aren't
            // double-charged across chats, while the chat's displayed total still counts the full
            // inode.
            let allocated = metadata.blocks().saturating_mul(DISK_BLOCK_BYTES);
            let contribution = if metadata.is_file() {
                allocated / metadata.nlink().max(1)
            } else {
                allocated
            };
            let subtotal = self.filesystem_bytes.entry(metadata.dev()).or_default();
            *subtotal = subtotal.saturating_add(contribution);
            // Tracks only nlink > 1 inodes for deduplication; single-link files cannot repeat
            // across disjoint roots, avoiding a resident-set explosion on large build trees.
            if metadata.nlink() > 1 && !self.seen.insert((metadata.dev(), metadata.ino())) {
                continue;
            }
            self.bytes = self
                .bytes
                .saturating_add(metadata.blocks().saturating_mul(DISK_BLOCK_BYTES));
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                continue;
            }
            for entry in fs::read_dir(&path)
                .with_context(|| format!("list chat storage directory {}", path.display()))?
            {
                pending.push(
                    entry
                        .with_context(|| {
                            format!("read chat storage directory entry in {}", path.display())
                        })?
                        .path(),
                );
            }
        }
        Ok(())
    }

    fn add_selected_children(
        &mut self,
        directory: &Path,
        mut selected: impl FnMut(&OsStr) -> bool,
    ) -> Result<()> {
        let metadata = match fs::symlink_metadata(directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "inspect shared chat storage directory {}",
                        directory.display()
                    )
                })
            }
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            bail!(
                "shared chat storage location {} is not a real directory",
                directory.display()
            );
        }
        for entry in fs::read_dir(directory).with_context(|| {
            format!("list shared chat storage directory {}", directory.display())
        })? {
            let entry = entry.with_context(|| {
                format!("read shared chat storage entry in {}", directory.display())
            })?;
            if selected(&entry.file_name()) {
                self.add_tree(&entry.path())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use crate::{
        AGENT_CACHE_STORE_DIRECTORY_NAME, BUILD_PROOF_DIRECTORY_NAME,
        SOAK_STATE_STORE_DIRECTORY_NAME, VM_BASELINE_DIRECTORY_NAME, VM_LAB_DIRECTORY_NAME,
    };
    use std::os::unix::fs::symlink;

    #[test]
    fn storage_labels_are_compact_and_scale_at_binary_boundaries() {
        assert_eq!(storage_bytes_label(0), "0 B");
        assert_eq!(storage_bytes_label(512), "512 B");
        assert_eq!(storage_bytes_label(1536), "1.5 KB");
        assert_eq!(storage_bytes_label(12 * 1024 * 1024), "12.0 MB");
        assert_eq!(storage_bytes_label(35 * 1024 * 1024 * 1024), "35.0 GB");
        assert_eq!(storage_bytes_label(2 * 1024_u64.pow(4)), "2.0 TB");
    }

    #[test]
    fn hard_links_are_charged_once_and_symbolic_link_targets_are_never_followed() {
        let temporary = tempfile::tempdir().unwrap();
        let first = temporary.path().join("first");
        seeddesk_atomic_file::write(&first, vec![7_u8; 64 * 1024]).unwrap();
        let second = temporary.path().join("second");
        fs::hard_link(&first, &second).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let large = outside.path().join("large");
        seeddesk_atomic_file::write(&large, vec![9_u8; 1024 * 1024]).unwrap();
        symlink(&large, temporary.path().join("link")).unwrap();

        let mut usage = AllocatedDiskUsage::default();
        usage.add_tree(&first).unwrap();
        usage.add_tree(&second).unwrap();
        let one_file = fs::metadata(&first).unwrap().blocks() * DISK_BLOCK_BYTES;
        assert_eq!(usage.bytes, one_file, "one inode is one allocation");

        usage.add_tree(&temporary.path().join("link")).unwrap();
        assert!(
            usage.bytes < one_file + fs::metadata(&large).unwrap().blocks() * DISK_BLOCK_BYTES,
            "the target outside the chat must not be charged through a symlink"
        );
    }

    #[test]
    fn a_measurement_covers_every_chat_owned_store_and_excludes_its_neighbours() {
        let (temporary, mut store) = test_chat_store();
        let identity = "0123456789abcdef0123456789abcdef";
        let other = "fedcba9876543210fedcba9876543210";
        let common = temporary.path().join("common.git");
        store.shared_state_directory = common.join("seeddesk");
        fs::create_dir_all(&store.shared_state_directory).unwrap();
        let private_parent = common.join("worktrees");
        let private_git = private_parent.join("chat-worktree");
        fs::create_dir_all(&private_git).unwrap();
        let workspace = temporary.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        seeddesk_atomic_file::write(
            workspace.join(".git"),
            format!("gitdir: {}\n", private_git.display()),
        )
        .unwrap();

        let write_owned = |path: &Path, byte: u8| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(path, vec![byte; 16 * 1024]).unwrap();
        };
        let mut owned_paths = vec![workspace.join("target/output"), private_git.join("index")];
        owned_paths.extend([
            store
                .shared_state_directory
                .join(VM_STATE_DIRECTORY_NAME)
                .join(format!("{identity}.run.json")),
            store
                .shared_state_directory
                .join(CHAT_CHANGE_NOTICE_DIRECTORY_NAME)
                .join(identity),
            store.log_path(identity),
            store
                .directory
                .join(format!(".{identity}.spend.sidecar-draft.tmp")),
            store
                .directory
                .join(CHAT_STAGE_DIRECTORY_NAME)
                .join(format!(
                    ".stage-v2-{identity}-{}{}",
                    "a".repeat(32),
                    ".incomplete"
                )),
            store
                .shared_state_directory
                .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
                .join(ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME)
                .join(format!(
                    "{ATTACHMENT_BUNDLE_STAGE_PREFIX}{identity}-draft{ATTACHMENT_BUNDLE_STAGE_SUFFIX}"
                ))
                .join("payload"),
            store
                .shared_state_directory
                .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
                .join(ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME)
                .join(format!(
                    "{ATTACHMENT_FILE_STAGE_PREFIX}{identity}-draft{ATTACHMENT_FILE_STAGE_SUFFIX}"
                ))
                .join("payload"),
        ]);
        owned_paths.extend(
            [
                CHAT_ATTACHMENT_DIRECTORY_NAME,
                AGENT_CACHE_STORE_DIRECTORY_NAME,
                BUILD_PROOF_DIRECTORY_NAME,
                VM_LAB_DIRECTORY_NAME,
                VM_BASELINE_DIRECTORY_NAME,
                SOAK_STATE_STORE_DIRECTORY_NAME,
                VM_STATE_DIRECTORY_NAME,
                "gate-checkpoints",
            ]
            .into_iter()
            .map(|directory| {
                store
                    .shared_state_directory
                    .join(directory)
                    .join(identity)
                    .join("owned")
            }),
        );

        let request = ChatStorageRequest {
            serial: 1,
            identity: identity.to_owned(),
            workspace_path: workspace.clone(),
            generation: 0,
        };
        let mut measured = measure_chat_storage(&store, &common, &request).unwrap();
        for (index, path) in owned_paths.iter().enumerate() {
            write_owned(path, u8::try_from(index + 1).unwrap());
            let next = measure_chat_storage(&store, &common, &request).unwrap();
            assert!(
                next.allocated_bytes > measured.allocated_bytes,
                "chat-owned allocation at {} was not counted",
                path.display()
            );
            measured = next;
        }

        for directory in [
            CHAT_ATTACHMENT_DIRECTORY_NAME,
            AGENT_CACHE_STORE_DIRECTORY_NAME,
            BUILD_PROOF_DIRECTORY_NAME,
            VM_LAB_DIRECTORY_NAME,
            VM_BASELINE_DIRECTORY_NAME,
            SOAK_STATE_STORE_DIRECTORY_NAME,
            VM_STATE_DIRECTORY_NAME,
        ] {
            write_owned(
                &store
                    .shared_state_directory
                    .join(directory)
                    .join(other)
                    .join("not-owned"),
                99,
            );
        }
        write_owned(&store.log_path(other), 21);
        write_owned(
            &store
                .directory
                .join(format!(".{other}.spend.sidecar-draft.tmp")),
            26,
        );

        seeddesk_atomic_file::write(store.log_path(other), vec![0_u8; 2 * 1024 * 1024]).unwrap();
        write_owned(
            &store
                .shared_state_directory
                .join(BUILD_PROOF_DIRECTORY_NAME)
                .join(other)
                .join("larger-neighbour"),
            24,
        );
        assert_eq!(
            measure_chat_storage(&store, &common, &request).unwrap(),
            measured,
            "another chat's files must never change this chat's figure"
        );

        seeddesk_atomic_file::write(workspace.join("more"), vec![8_u8; 128 * 1024]).unwrap();
        assert!(
            measure_chat_storage(&store, &common, &request)
                .unwrap()
                .worktree_allocated_bytes
                > measured.worktree_allocated_bytes,
            "new allocation in the chat's worktree must change its figure"
        );
    }

    #[test]
    fn a_failed_refresh_never_replaces_the_last_complete_figure() {
        let now = seeddesk_core::clock::behaviour();
        let mut usage = ChatStorageUsage::pending();
        assert_eq!(usage.label(), None);
        assert_eq!(
            usage.record(
                ChatStorageReading {
                    phase: StoragePhase::Workspace,
                    allocated_bytes: 3 * 1024 * 1024,
                    worktree_allocated_bytes: 2 * 1024 * 1024,
                    filesystem_allocated_bytes: BTreeMap::new(),
                    worktree_filesystem_device: 1,
                    worktree_directory_inode: 2,
                    worktree_directory_ctime: 3,
                    worktree_directory_ctime_nsec: 4,
                },
                now,
            ),
            (true, false)
        );
        assert_eq!(usage.label().as_deref(), Some("3.0 MB"));
        assert_eq!(usage.worktree_allocated_bytes(), Some(2 * 1024 * 1024));
        assert!(usage.record_failure("temporarily unavailable".to_owned(), now));
        assert_eq!(usage.allocated_bytes(), Some(3 * 1024 * 1024));
        assert!(!usage.record_failure("temporarily unavailable".to_owned(), now));
        assert_eq!(
            usage.record(
                ChatStorageReading {
                    phase: StoragePhase::Workspace,
                    allocated_bytes: 4 * 1024 * 1024,
                    worktree_allocated_bytes: 3 * 1024 * 1024,
                    filesystem_allocated_bytes: BTreeMap::new(),
                    worktree_filesystem_device: 1,
                    worktree_directory_inode: 2,
                    worktree_directory_ctime: 3,
                    worktree_directory_ctime_nsec: 4,
                },
                now,
            ),
            (true, true)
        );
    }

    #[test]
    fn absent_checkout_accounting_includes_checkpoints_failures_and_sparse_hard_links() {
        use std::io::{Seek, SeekFrom, Write};
        let (_temporary, repository) = test_repository();
        let workspace = crate::ChatWorkspace::create(&repository, 17).unwrap();
        let store = ChatStore::open(&repository).unwrap();
        // A checklist an older gate left behind still belongs to the chat.
        let checkpoint = workspace
            .private_store(
                seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Checkpoints,
            )
            .unwrap()
            .join(&workspace.identity);
        fs::create_dir(&checkpoint).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        let mut sparse = fs::File::create(checkpoint.join("sparse")).unwrap();
        sparse.write_all(b"start").unwrap();
        sparse.seek(SeekFrom::Start(32 * 1024 * 1024)).unwrap();
        sparse.write_all(b"end").unwrap();
        let vm = workspace
            .private_store(seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Vm)
            .unwrap()
            .join(&workspace.identity);
        fs::create_dir(&vm).unwrap();
        fs::hard_link(checkpoint.join("sparse"), vm.join("failed-disk")).unwrap();
        // No run record and no checkout: both stores still belong to this chat.
        fs::remove_dir_all(&workspace.path).unwrap();
        let request = ChatStorageRequest {
            serial: 1,
            identity: workspace.identity.clone(),
            workspace_path: workspace.path.clone(),
            generation: 0,
        };
        let first =
            measure_chat_storage(&store, &workspace.common_git_directory, &request).unwrap();
        assert_eq!(first.worktree_allocated_bytes, 0);
        assert!(first.allocated_bytes >= sparse.metadata().unwrap().blocks() * 512);
        assert!(first.allocated_bytes < 1024 * 1024);
        fs::remove_file(vm.join("failed-disk")).unwrap();
        let second =
            measure_chat_storage(&store, &workspace.common_git_directory, &request).unwrap();
        assert_eq!(
            first.allocated_bytes, second.allocated_bytes,
            "the second hard link never counted the sparse data twice"
        );
    }

    #[test]
    fn a_known_ownership_change_invalidates_an_in_flight_generation() {
        let mut usage = ChatStorageUsage::pending();
        let generation = usage.generation();
        usage.refresh_now();
        assert_ne!(usage.generation(), generation);
        assert!(usage.is_due(seeddesk_core::clock::behaviour()));
    }
}
