//! Shared/worktree storage discovery, selection, and capacity reporting.

use crate::diagnostic_line;
use crate::is_chat_identity;
use crate::is_gate_log_name;
use crate::open_chat_log_header;
use crate::retained_gate_log_paths;
use crate::themed;
use crate::ChatStore;
use crate::Color;
use crate::MutatorSettingsStore;
use crate::CHAT_ACTIVITY_SUFFIX;
use crate::CHAT_ARCHIVED_SUFFIX;
use crate::CHAT_LOG_SUFFIX;
use crate::CHAT_SPAWNED_BY_SUFFIX;
use crate::CHAT_STORE_DIRECTORY_NAME;
use crate::GATE_LOG_DIRECTORY_NAME;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::HeldFlock;
use seeddesk_core::storage_base::BasePermissionProblem;
use seeddesk_workflow::worktree_storage::{
    initialize_mutator_worktree_storage_marker, mutator_worktree_storage_has_repository_shape,
    validate_mutator_worktree_storage_marker, MUTATOR_WORKTREE_STORAGE_ROOT_NAME,
};
use std::{
    collections::BTreeSet,
    ffi::{CString, OsStr},
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

use super::model::ChatWorkspace;
use super::paths::{
    create_or_verify_private_subdirectory, create_or_verify_real_subdirectory,
    hard_link_open_file_at, open_owned_real_directory, refuse_shared_worktree_storage_base,
    require_owned_real_directory, require_real_directory, require_real_subdirectory,
    require_trusted_worktree_storage_base,
};

/// Thresholds for low and critical workspace disk warnings: set tens of gigabytes above full
/// because a chat checkout, Cargo output, and gate artifacts require tens of GBs to finish.
pub(super) const WORKSPACE_SPACE_LOW_BYTES: u64 =
    seeddesk_workflow::worktree_storage::disk::HEALTHY_FREE_BYTES;
pub(super) const WORKSPACE_SPACE_CRITICAL_BYTES: u64 = 100 * 1024 * 1024 * 1024;
/// Initial speculative allowance, decaying over the first hour. Actual blocks
/// and live job write budgets are accounted separately.
pub(super) const WORKTREE_CHAT_GROWTH_TARGET_BYTES: u64 =
    seeddesk_workflow::worktree_storage::artifacts::CHAT_GROWTH_TARGET_BYTES;
/// Warning (yellow) and critical (red) colors for sidebar space warnings, reusing the
/// decision-pending and retained-workspace palette colors so no legend is needed.
pub(super) fn workspace_space_low_color() -> Color {
    themed(|palette| palette.sidebar.workspace_space_low)
}
pub(super) fn workspace_space_critical_color() -> Color {
    themed(|palette| palette.sidebar.workspace_space_critical)
}
/// Diagnostic VM bundles are durable but confer no acceptance. Keeping them
/// under a different store, receipt grammar, and broker-state field prevents
/// a failed or build-only revision from ever enabling Try or Merge.
#[cfg(any(test, feature = "test-support"))]
pub const VM_LAB_DIRECTORY_NAME: &str =
    seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Lab.directory();
/// A chat's independent copy of the complete canonical runtime it started
/// from. Unlike acceptance, this remains valid as the base of a later
/// app-only VM composition after the chat's first commit.
#[cfg(any(test, feature = "test-support"))]
pub const VM_BASELINE_DIRECTORY_NAME: &str =
    seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Baseline.directory();
/// Durable status for consent-gated Full Repository flake soaks. The shared
/// state tree is masked from agent and build sandboxes, so recovery records
/// and broker-sampled load remain broker-owned evidence.
#[cfg(any(test, feature = "test-support"))]
pub const SOAK_STATE_STORE_DIRECTORY_NAME: &str =
    seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Soak.directory();
pub const AGENT_CACHE_STORE_DIRECTORY_NAME: &str = crate::SHARED_AGENT_CACHE_STORE_DIRECTORY_NAME;
/// Read-only directory mounted where the chat store would be, holding hard links to
/// [`agent_chat_log_paths`]. Lives beside the store so hard links stay on one filesystem, and
/// inside the shared state tree because sandboxes mask that tree.
pub const AGENT_CHAT_VIEW_DIRECTORY_NAME: &str = "mutator-agent-chat-view";
/// Retry limit when a concurrent launch or store replacement alters a view entry mid-link;
/// exhausting attempts only leaves a current store file for the next launch to reconcile.
const AGENT_CHAT_VIEW_LINK_ATTEMPTS: u32 = 3;
/// The merge manager's state directory below the shared state tree, which an
/// agent sandbox shows read-only at its own path.
pub const MERGE_MANAGER_DIRECTORY_NAME: &str = "merge-manager";

pub fn shared_seeddesk_state_directory(common_git_directory: &Path) -> Result<PathBuf> {
    require_owned_real_directory(common_git_directory, "common Git directory")?;
    let shared_state_directory = create_or_verify_real_subdirectory(
        common_git_directory,
        Path::new("seeddesk"),
        "shared SeedDesk Git state directory",
    )?;
    require_owned_real_directory(
        &shared_state_directory,
        "shared SeedDesk Git state directory",
    )?;
    Ok(shared_state_directory)
}

/// Private provider-state container (`<common>/seeddesk/mutator-provider-state/`), restricted to
/// `0700` so per-chat credential mirrors and native provider state never inherit a permissive
/// umask.
pub fn ensure_private_provider_state_directory(common_git_directory: &Path) -> Result<PathBuf> {
    let shared_state_directory = shared_seeddesk_state_directory(common_git_directory)?;
    create_or_verify_private_subdirectory(
        &shared_state_directory,
        Path::new("mutator-provider-state"),
        "retained private provider state",
    )
}

impl super::ChatWorkspace {
    pub fn private_store(
        &self,
        kind: seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind,
    ) -> Result<PathBuf> {
        let directory = seeddesk_workflow::worktree_storage::artifacts::ensure_directory(
            &self.private_state_directory.join(kind.directory()),
        )?;
        Ok(directory)
    }
}

pub fn ensure_vm_acceptance_lock(common_git_directory: &Path) -> Result<PathBuf> {
    ensure_shared_pool_file(
        common_git_directory,
        "vm-acceptance.lock",
        "shared VM acceptance lock",
    )
}

/// The shared proof store (`<common>/seeddesk/proofs/`), created before a
/// sandbox binds it read-only: SDScheduler alone writes it, and a missing
/// store is an empty one, so creating it is always safe.
pub fn ensure_proof_store(common_git_directory: &Path) -> Result<PathBuf> {
    let shared_state_directory = shared_seeddesk_state_directory(common_git_directory)?;
    let store = create_or_verify_real_subdirectory(
        &shared_state_directory,
        Path::new(seeddesk_core::gate_history::PROOF_STORE_DIRECTORY_NAME),
        "shared Test Job proof store",
    )?;
    require_owned_real_directory(&store, "shared Test Job proof store")?;
    Ok(store)
}

/// Shared runtime component store (`<common>/seeddesk/component-outputs/`), created before sandbox
/// RO binding beside the proof store; gates record passing component outputs by job key, and
/// missing means empty.
pub fn ensure_component_store(common_git_directory: &Path) -> Result<PathBuf> {
    let shared_state_directory = shared_seeddesk_state_directory(common_git_directory)?;
    let store = create_or_verify_real_subdirectory(
        &shared_state_directory,
        Path::new(seeddesk_core::gate_history::COMPONENT_STORE_DIRECTORY_NAME),
        "shared runtime component store",
    )?;
    require_owned_real_directory(&store, "shared runtime component store")?;
    Ok(store)
}

/// Non-authoritative tree-check memo cache (`<common>/seeddesk/tree-check-cache/`), bound writable
/// into gates for `scripts/tree_check_memo.py` so `proofs/` stays strictly read-only to sandboxes.
pub fn ensure_tree_check_cache(common_git_directory: &Path) -> Result<PathBuf> {
    let shared_state_directory = shared_seeddesk_state_directory(common_git_directory)?;
    let store = create_or_verify_real_subdirectory(
        &shared_state_directory,
        Path::new(seeddesk_core::gate_history::TREE_CHECK_CACHE_DIRECTORY_NAME),
        "shared tree-check memo cache",
    )?;
    require_owned_real_directory(&store, "shared tree-check memo cache")?;
    Ok(store)
}

/// The failure record an authoritative gate in this checkout appends to.
pub fn ensure_gate_history_record(common_git_directory: &Path) -> Result<PathBuf> {
    ensure_shared_pool_file(
        common_git_directory,
        seeddesk_core::gate_history::RECORD_FILE_NAME,
        "shared authoritative gate failure record",
    )
}

fn ensure_shared_pool_file(
    common_git_directory: &Path,
    name: &str,
    description: &str,
) -> Result<PathBuf> {
    let shared_state_directory = shared_seeddesk_state_directory(common_git_directory)?;
    let path = shared_state_directory.join(name);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("open exact {description} {}", path.display()))?;
    if !file.metadata()?.is_file() {
        bail!("{description} {} is not a regular file", path.display());
    }
    Ok(path)
}

/// Resolve and validate the canonical checkout root and its common Git
/// directory without starting Git. Every durable per-repository facility —
/// chat worktrees and the shared chat-history store alike — derives its
/// location from this exact topology.
pub fn resolve_canonical_repository(canonical_root: &Path) -> Result<(PathBuf, PathBuf)> {
    let canonical_root = fs::canonicalize(canonical_root).with_context(|| {
        format!(
            "resolve canonical SeedDesk checkout {}",
            canonical_root.display()
        )
    })?;
    if fs::symlink_metadata(canonical_root.join(".git")).is_err() {
        bail!(
            "SEEDDESK_PROJECT_ROOT={} must name the checkout root",
            canonical_root.display()
        );
    }
    let common_git_directory = seeddesk_agent_git::own_git_directory(&canonical_root)?;
    let common_git_directory = fs::canonicalize(&common_git_directory).with_context(|| {
        format!(
            "resolve canonical common Git directory {}",
            common_git_directory.display()
        )
    })?;
    require_owned_real_directory(&common_git_directory, "canonical common Git directory")?;
    Ok((canonical_root, common_git_directory))
}

/// The default directory for private chat worktrees of one canonical
/// checkout. Configured bases use the same two-level shape elsewhere.
pub fn worktree_storage_directory(canonical_root: &Path) -> Result<PathBuf> {
    let (canonical_root, common_git_directory) = resolve_canonical_repository(canonical_root)?;
    let (parent, _) = worktree_storage_names(&canonical_root)?;
    create_worktree_storage_at_base(&canonical_root, &common_git_directory, parent)
}

fn create_worktree_storage_at_base(
    canonical_root: &Path,
    common_git_directory: &Path,
    base: &Path,
) -> Result<PathBuf> {
    require_trusted_worktree_storage_base(base)?;
    let repository_name = worktree_storage_names(canonical_root)?.1;
    let storage_root = create_or_verify_real_subdirectory(
        base,
        Path::new(MUTATOR_WORKTREE_STORAGE_ROOT_NAME),
        "Mutator worktree storage root",
    )?;
    require_owned_real_directory(&storage_root, "Mutator worktree storage root")?;
    fs::set_permissions(&storage_root, fs::Permissions::from_mode(0o700)).with_context(|| {
        format!(
            "restrict Mutator worktree storage root {}",
            storage_root.display()
        )
    })?;
    let storage = create_or_verify_real_subdirectory(
        &storage_root,
        Path::new(repository_name),
        "repository-specific Mutator worktree storage",
    )?;
    require_owned_real_directory(&storage, "repository-specific Mutator worktree storage")?;
    fs::set_permissions(&storage, fs::Permissions::from_mode(0o700)).with_context(|| {
        format!(
            "restrict repository-specific Mutator worktree storage {}",
            storage.display()
        )
    })?;
    initialize_mutator_worktree_storage_marker(&storage, common_git_directory)?;
    Ok(storage)
}

pub(super) const WORKTREE_STORAGE_ROOT_NAME: &str = MUTATOR_WORKTREE_STORAGE_ROOT_NAME;

/// Returns `(parent, repo_name)` used by [`worktree_storage_directory`]. Path derivation is kept
/// separate from directory creation so pre-chat sidebar disk warnings always measure the exact
/// filesystem a new chat will land on.
pub fn worktree_storage_names(canonical_root: &Path) -> Result<(&Path, &str)> {
    let repository_name = canonical_root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("repository");
    let parent = canonical_root
        .parent()
        .context("canonical checkout has no parent for Mutator worktrees")?;
    Ok((parent, repository_name))
}

/// Where [`worktree_storage_directory`] puts one canonical checkout's chat
/// worktrees, derived from that checkout's path alone. It says nothing about
/// whether the directory exists yet.
pub(super) fn worktree_storage_path(canonical_root: &Path) -> Result<PathBuf> {
    let (parent, repository_name) = worktree_storage_names(canonical_root)?;
    Ok(worktree_storage_path_at_base(parent, repository_name))
}

pub fn worktree_storage_path_at_base(base: &Path, repository_name: &str) -> PathBuf {
    base.join(WORKTREE_STORAGE_ROOT_NAME).join(repository_name)
}

/// Resolve, validate, and initialize one base a person added in Settings.
/// The returned base is canonical and is what is persisted; later selection
/// never recreates it if it disappears.
pub fn prepare_worktree_storage_base(
    canonical_root: &Path,
    requested_base: &Path,
) -> Result<PathBuf> {
    let (canonical_root, common_git_directory) = resolve_canonical_repository(canonical_root)?;
    let base = fs::canonicalize(requested_base)
        .with_context(|| format!("resolve worktree storage base {}", requested_base.display()))?;
    require_trusted_worktree_storage_base(&base)?;
    ensure!(
        base != Path::new("/"),
        "the filesystem root cannot be a worktree storage base"
    );
    let default_base = worktree_storage_names(&canonical_root)?.0;
    ensure!(
        base != default_base,
        "{} is already the default worktree storage base",
        base.display()
    );
    let default_storage = worktree_storage_path(&canonical_root)?;
    ensure!(
        !base.starts_with(&canonical_root) && !base.starts_with(&default_storage),
        "{} cannot be a worktree storage base because it is inside this checkout or its default worktree storage",
        base.display()
    );
    create_worktree_storage_at_base(&canonical_root, &common_git_directory, &base)?;
    Ok(base)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeStorageLocation {
    pub base: PathBuf,
    pub storage: PathBuf,
    pub is_default: bool,
    pub placement_candidate: bool,
    /// Device holding the deepest existing part of `storage`. Reservations
    /// are shared by every configured location on this device.
    pub filesystem_device: Option<u64>,
    pub available_bytes: Option<u64>,
    pub growth_reservation_bytes: u64,
    pub shared_growth_reservation_bytes: u64,
    /// Signed so two overcommitted filesystems still have a meaningful order.
    pub projected_available_bytes: Option<i128>,
    pub unavailable_reason: Option<String>,
    pub unsafe_base: Option<BasePermissionProblem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeGrowthProjection {
    pub storage: PathBuf,
    pub filesystem_device: Option<u64>,
    pub growth_bytes: u64,
}

/// Inspects every placement candidate without letting one missing alternative hide usable
/// locations. `observe` is injectable so tests on a single filesystem can prove ordering by
/// distinct free-space and device readings.
pub(super) fn worktree_storage_locations_observed(
    project_root: &Path,
    configured_bases: &[PathBuf],
    mut observe: impl FnMut(&Path) -> Result<(u64, u64)>,
) -> Result<Vec<WorktreeStorageLocation>> {
    let (canonical_root, common_git_directory) = resolve_canonical_repository(project_root)?;
    let (default_base, repository_name) = worktree_storage_names(&canonical_root)?;
    let mut candidates = Vec::with_capacity(configured_bases.len().saturating_add(1));
    candidates.push((default_base.to_path_buf(), true));
    candidates.extend(
        configured_bases
            .iter()
            .filter(|base| base.as_path() != default_base)
            .cloned()
            .map(|base| (base, false)),
    );
    let mut locations = Vec::with_capacity(candidates.len());
    for (base, is_default) in candidates {
        let storage = worktree_storage_path_at_base(&base, repository_name);
        let inspected = (|| -> Result<(u64, u64)> {
            if is_default {
                let storage_root = storage
                    .parent()
                    .context("default Mutator worktree storage has no root")?;
                require_trusted_worktree_storage_base(&base)?;
                let target = match fs::symlink_metadata(storage_root) {
                    Ok(_) => {
                        require_owned_real_directory(
                            storage_root,
                            "Mutator worktree storage root",
                        )?;
                        match fs::symlink_metadata(&storage) {
                            Ok(_) => {
                                require_owned_real_directory(&storage, "Mutator worktree storage")?;
                                validate_mutator_worktree_storage_marker(
                                    &storage,
                                    &common_git_directory,
                                )?;
                                storage.as_path()
                            }
                            Err(error) if error.kind() == io::ErrorKind::NotFound => storage_root,
                            Err(error) => {
                                return Err(error).with_context(|| {
                                    format!(
                                        "inspect default Mutator worktree storage {}",
                                        storage.display()
                                    )
                                })
                            }
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => base.as_path(),
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!(
                                "inspect default Mutator worktree storage root {}",
                                storage_root.display()
                            )
                        })
                    }
                };
                return observe(target);
            } else {
                let resolved = fs::canonicalize(&base)
                    .with_context(|| format!("resolve worktree storage base {}", base.display()))?;
                ensure!(
                    resolved == base,
                    "worktree storage base {} no longer resolves to its saved location",
                    base.display()
                );
                require_trusted_worktree_storage_base(&base)?;
                ensure!(
                    mutator_worktree_storage_has_repository_shape(&storage, repository_name),
                    "worktree storage {} does not have the repository's storage shape",
                    storage.display()
                );
                validate_mutator_worktree_storage_marker(&storage, &common_git_directory)?;
            }
            observe(&storage)
        })();
        match inspected {
            Ok((available_bytes, filesystem_device)) => locations.push(WorktreeStorageLocation {
                base,
                storage,
                is_default,
                placement_candidate: true,
                filesystem_device: Some(filesystem_device),
                available_bytes: Some(available_bytes),
                growth_reservation_bytes: 0,
                shared_growth_reservation_bytes: 0,
                projected_available_bytes: Some(i128::from(available_bytes)),
                unavailable_reason: None,
                unsafe_base: None,
            }),
            Err(error) => locations.push(WorktreeStorageLocation {
                base,
                storage,
                is_default,
                placement_candidate: true,
                filesystem_device: None,
                available_bytes: None,
                growth_reservation_bytes: 0,
                shared_growth_reservation_bytes: 0,
                projected_available_bytes: None,
                unavailable_reason: Some(format!("{error:#}")),
                unsafe_base: error.downcast_ref::<BasePermissionProblem>().copied(),
            }),
        }
    }
    Ok(locations)
}

/// Identity line is written once and never rewritten (moves go to placement records), so
/// process-wide caching is valid.
static RECORDED_CHAT_WORKTREES: std::sync::Mutex<
    std::collections::BTreeMap<PathBuf, RecordedChatWorktrees>,
> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// One chat-history store's recorded `(worktree, branch)` by chat identity.
type RecordedChatWorktrees = std::collections::BTreeMap<String, (PathBuf, String)>;

/// The distinct worktree storage directories stored chats recorded, without
/// opening the chat store: measuring free space needs the roots, never the
/// store's cleanup, and must create nothing.
pub(super) fn recorded_chat_worktree_storages(
    canonical: &Path,
    common: &Path,
) -> Result<Vec<PathBuf>> {
    let relative = Path::new("seeddesk").join(CHAT_STORE_DIRECTORY_NAME);
    match fs::symlink_metadata(common.join(&relative)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        _ => {}
    }
    let directory =
        require_real_subdirectory(common, &relative, "shared Mutator chat-history store")?;
    require_owned_real_directory(&directory, "shared Mutator chat-history store")?;
    let logs = crate::chat_logs_in(&directory)?;
    let mut cache = RECORDED_CHAT_WORKTREES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let recorded = cache.entry(directory).or_default();
    record_chat_worktrees(recorded, &logs, |_, _| {});
    // Group by storage directory and stop at the first chat whose worktree validates: each
    // directory only needs one valid chat to yield the same set.
    let mut by_storage =
        std::collections::BTreeMap::<&Path, Vec<(&String, &(PathBuf, String))>>::new();
    for (identity, recorded) in recorded.iter() {
        if let Some(storage) = recorded.0.parent() {
            by_storage
                .entry(storage)
                .or_default()
                .push((identity, recorded));
        }
    }
    let mut storages = Vec::with_capacity(by_storage.len());
    for chats in by_storage.values() {
        for (identity, (worktree, branch)) in chats {
            if let Ok(storage) = ChatWorkspace::recorded_location_in_repository(
                canonical, common, identity, worktree, branch,
            ) {
                storages.push(storage);
                break;
            }
        }
    }
    Ok(storages)
}

pub fn worktree_storage_locations_unreserved(
    project_root: &Path,
    configured_bases: &[PathBuf],
) -> Result<Vec<WorktreeStorageLocation>> {
    let mut locations =
        worktree_storage_locations_observed(project_root, configured_bases, |path| {
            let metadata = fs::metadata(path)
                .with_context(|| format!("identify the filesystem holding {}", path.display()))?;
            Ok((available_bytes(path)?, metadata.dev()))
        })?;
    let (canonical, common) = resolve_canonical_repository(project_root)?;
    let mut roots =
        seeddesk_workflow::worktree_storage::artifacts::recorded_payload_roots(&common)?;
    // Genuinely shared caches remain shared, including when Git and the
    // canonical checkout are on different filesystems.
    roots.push(canonical.join("tests/vm/cache"));
    roots.push(common.clone());
    roots.extend(recorded_chat_worktree_storages(&canonical, &common)?);
    for root in roots {
        let Ok(metadata) = fs::metadata(&root) else {
            continue;
        };
        if locations
            .iter()
            .any(|l| l.filesystem_device == Some(metadata.dev()))
        {
            continue;
        }
        let available = available_bytes(&root);
        locations.push(WorktreeStorageLocation {
            base: root.clone(),
            storage: root,
            is_default: false,
            placement_candidate: false,
            filesystem_device: Some(metadata.dev()),
            available_bytes: available.as_ref().ok().copied(),
            growth_reservation_bytes: 0,
            shared_growth_reservation_bytes: 0,
            projected_available_bytes: available.as_ref().ok().map(|b| i128::from(*b)),
            unavailable_reason: available.err().map(|e| format!("{e:#}")),
            unsafe_base: None,
        });
    }
    if let Some((destination, _)) =
        seeddesk_workflow::worktree_storage::artifacts::integration_destination(&common)?
    {
        let root = destination
            .parent()
            .context("integration placement has no root")?;
        let device = fs::metadata(root)?.dev();
        // Integration is one shared builder, so reserve one additional build's
        // headroom, once per filesystem, not once per chat or storage base.
        for location in &mut locations {
            if location.filesystem_device == Some(device) {
                location.shared_growth_reservation_bytes = WORKTREE_CHAT_GROWTH_TARGET_BYTES;
            }
        }
    }
    Ok(locations)
}

pub fn apply_worktree_growth_reservations(
    locations: &mut [WorktreeStorageLocation],
    projections: impl IntoIterator<Item = WorktreeGrowthProjection>,
) {
    for location in locations.iter_mut() {
        location.growth_reservation_bytes = location.shared_growth_reservation_bytes;
        location.projected_available_bytes = location.available_bytes.map(i128::from);
    }
    for projection in projections {
        let reservation = projection.growth_bytes;
        if reservation == 0 {
            continue;
        }
        for location in locations.iter_mut().filter(|location| {
            projection.storage == location.storage
                || projection
                    .filesystem_device
                    .zip(location.filesystem_device)
                    .is_some_and(|(projection_device, location_device)| {
                        projection_device == location_device
                    })
        }) {
            location.growth_reservation_bytes = location
                .growth_reservation_bytes
                .saturating_add(reservation);
        }
    }
    for location in locations {
        location.projected_available_bytes = location
            .available_bytes
            .map(|available| i128::from(available) - i128::from(location.growth_reservation_bytes));
    }
}

#[cfg(test)]
pub(super) fn projection_for_chat_header(
    store: &ChatStore,
    header: &crate::ChatLogHeader,
    locations: &[WorktreeStorageLocation],
) -> Option<WorktreeGrowthProjection> {
    projection_for_chat(store, &header.uuid, &header.worktree, locations)
}

fn projection_for_chat(
    store: &ChatStore,
    identity: &str,
    worktree: &Path,
    locations: &[WorktreeStorageLocation],
) -> Option<WorktreeGrowthProjection> {
    if store.read_chat_archived(identity) {
        return None;
    }
    let storage = worktree.parent()?.to_path_buf();
    let filesystem_device = fs::metadata(&storage)
        .ok()
        .map(|metadata| metadata.dev())
        .or_else(|| {
            locations
                .iter()
                .find(|location| location.storage == storage)
                .and_then(|location| location.filesystem_device)
        });
    Some(WorktreeGrowthProjection {
        storage,
        filesystem_device,
        growth_bytes: store
            .shared_state_directory
            .parent()
            .map_or(WORKTREE_CHAT_GROWTH_TARGET_BYTES, |common| {
                seeddesk_workflow::worktree_storage::placement::growth_bytes(common, identity)
            }),
    })
}

/// Extracts the chat identity from a worktree leaf named `chat-<number>-<identity>` (used by the
/// placement walk and when parsing paths pasted into messages).
pub fn chat_worktree_leaf_identity(name: &OsStr) -> Option<&str> {
    let name = name.to_str()?;
    let (prefix, identity) = name.rsplit_once('-')?;
    (prefix
        .strip_prefix("chat-")
        .is_some_and(|chat| !chat.is_empty() && chat.bytes().all(|byte| byte.is_ascii_digit()))
        && is_chat_identity(identity))
    .then_some(identity)
}

/// Syncs `recorded` with current `logs`, pruning vanished chats and reading new identity lines.
/// Unreadable or still-incomplete identity lines are not cached so later calls retry and
/// `unreadable` receives the error.
fn record_chat_worktrees(
    recorded: &mut RecordedChatWorktrees,
    logs: &[(String, PathBuf)],
    mut unreadable: impl FnMut(&str, anyhow::Error),
) {
    let present = logs
        .iter()
        .map(|(identity, _)| identity.as_str())
        .collect::<BTreeSet<_>>();
    recorded.retain(|identity, _| present.contains(identity.as_str()));
    for (identity, path) in logs {
        if recorded.contains_key(identity) {
            continue;
        }
        match open_chat_log_header(path) {
            Ok(Some(header)) => {
                recorded.insert(identity.clone(), (header.worktree, header.branch));
            }
            Ok(None) => {}
            Err(error) => unreadable(identity, error),
        }
    }
}

/// Returns each published chat's recorded worktree from its immutable identity line. Opens each log
/// once per process (sharing the cache with [`recorded_chat_worktree_storages`]) to avoid O(store)
/// reads on every placement.
fn published_chat_worktrees(store: &ChatStore) -> Result<Vec<(String, PathBuf)>> {
    let logs = store.scan_chat_logs()?;
    let mut cache = RECORDED_CHAT_WORKTREES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let recorded = cache.entry(store.directory.clone()).or_default();
    record_chat_worktrees(recorded, &logs, |identity, error| {
        let _ = diagnostic_line(format!(
            "mutator_worktree_projection_chat_unreadable chat={} reason={}\n",
            identity,
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    });
    Ok(logs
        .into_iter()
        .filter_map(|(identity, _)| {
            let worktree = recorded.get(&identity)?.0.clone();
            Some((identity, worktree))
        })
        .collect())
}

/// Collects durable growth projections across published chats, in-flight transcript stages, and
/// created worktree leaves, deduplicating by chat identity because the three overlap during
/// creation.
pub fn stored_worktree_growth_projections(
    store: &ChatStore,
    locations: &[WorktreeStorageLocation],
) -> Result<Vec<WorktreeGrowthProjection>> {
    stored_worktree_growth_projections_observed(store, locations, || {})
}

pub(super) fn stored_worktree_growth_projections_observed(
    store: &ChatStore,
    locations: &[WorktreeStorageLocation],
    after_published_scan: impl FnOnce(),
) -> Result<Vec<WorktreeGrowthProjection>> {
    use seeddesk_workflow::worktree_storage::placement;
    let common = store
        .shared_state_directory
        .parent()
        .context("chat store has no repository")?;
    let mut projected = BTreeSet::new();
    let mut projections = Vec::new();
    {
        let mut add = |identity: &str, worktree: &Path, stable: bool| {
            if !projected.insert(identity.to_owned()) {
                return;
            }
            let Some(projection) = projection_for_chat(store, identity, worktree, locations) else {
                return;
            };
            let worktree_device = projection.filesystem_device;
            let growth_bytes = projection.growth_bytes;
            projections.push(projection);
            // New chats route future payload growth to their recorded storage
            // from creation. Only legacy chats can still grow beside Git.
            if !stable {
                if let Ok(root) = seeddesk_workflow::worktree_storage::artifacts::chat_payload_root(
                    common, identity,
                ) {
                    if let Ok(metadata) = fs::metadata(&root) {
                        if Some(metadata.dev()) != worktree_device {
                            projections.push(WorktreeGrowthProjection {
                                storage: root,
                                filesystem_device: Some(metadata.dev()),
                                growth_bytes,
                            });
                        }
                    }
                }
            }
        };
        for (identity, record) in placement::inventory(common)? {
            add(&identity, &record.worktree, true);
        }
        // Lock-free ordering: writers commit reservation before releasing creation claim, so
        // concurrent publication cannot drop an entry between scans.
        let published = published_chat_worktrees(store)?;
        after_published_scan();
        for (identity, worktree) in published {
            add(&identity, &worktree, false);
        }
        for entry in fs::read_dir(store.stage_directory()?)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(identity) = crate::staged_chat_identity(&name) else {
                continue;
            };
            if let Ok(Some(header)) = open_chat_log_header(&entry.path()) {
                add(identity, &header.worktree, false);
            }
        }
    }
    for location in locations
        .iter()
        .filter(|location| location.available_bytes.is_some())
    {
        let entries = match fs::read_dir(&location.storage) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(identity) = chat_worktree_leaf_identity(&name) else {
                continue;
            };
            if projected.insert(identity.to_owned()) {
                if store.read_chat_archived(identity) {
                    continue;
                }
                projections.push(WorktreeGrowthProjection {
                    storage: location.storage.clone(),
                    filesystem_device: location.filesystem_device,
                    growth_bytes: placement::growth_bytes(common, identity),
                });
            }
        }
    }
    Ok(projections)
}

pub fn worktree_storage_locations(
    project_root: &Path,
    configured_bases: &[PathBuf],
) -> Result<Vec<WorktreeStorageLocation>> {
    let store = ChatStore::open(project_root)?;
    worktree_storage_locations_with_store(project_root, configured_bases, &store)
}

/// Capacity workers already own a store. Reuse it rather than running store
/// initialization or cleanup as part of the periodic observation.
pub fn worktree_storage_locations_with_store(
    project_root: &Path,
    configured_bases: &[PathBuf],
    store: &ChatStore,
) -> Result<Vec<WorktreeStorageLocation>> {
    let mut locations = worktree_storage_locations_unreserved(project_root, configured_bases)?;
    let projections = stored_worktree_growth_projections(store, &locations)?;
    apply_worktree_growth_reservations(&mut locations, projections);
    Ok(locations)
}

pub fn best_worktree_storage_location(
    locations: &[WorktreeStorageLocation],
) -> Option<&WorktreeStorageLocation> {
    let mut best = None;
    for location in locations {
        if !location.placement_candidate {
            continue;
        }
        let Some(available) = location.available_bytes else {
            continue;
        };
        let projected = location
            .projected_available_bytes
            .unwrap_or_else(|| i128::from(available));
        if best.is_none_or(|current: &WorktreeStorageLocation| {
            seeddesk_workflow::worktree_storage::disk::placement_rank(available, projected)
                > seeddesk_workflow::worktree_storage::disk::placement_rank(
                    current.available_bytes.unwrap_or(0),
                    current
                        .projected_available_bytes
                        .unwrap_or_else(|| i128::from(current.available_bytes.unwrap_or(0))),
                )
        }) {
            best = Some(location);
        }
    }
    best
}

/// Choose and return the exact storage directory a new chat will keep for its
/// lifetime. The default is first, so equal readings prefer it; configured
/// bases retain their Settings order for later ties.
pub fn select_worktree_storage_directory(project_root: &Path) -> Result<PathBuf> {
    let store = MutatorSettingsStore::open(project_root)?;
    let bases = store.validated_worktree_storage_bases()?;
    let locations = worktree_storage_locations(project_root, &bases)?;
    let Some(selected) = best_worktree_storage_location(&locations) else {
        let unavailable = locations
            .iter()
            .filter_map(|location| {
                location
                    .unavailable_reason
                    .as_ref()
                    .map(|reason| format!("{}: {reason}", location.base.display()))
            })
            .collect::<Vec<_>>();
        let mut reasons = unavailable
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        if unavailable.len() > 3 {
            reasons.push_str(&format!("; and {} more", unavailable.len() - 3));
        }
        bail!(
            "none of the configured worktree storage locations is available{}",
            if reasons.is_empty() {
                String::new()
            } else {
                format!(": {reasons}")
            }
        );
    };
    for skipped in locations
        .iter()
        .filter(|location| location.available_bytes.is_none())
    {
        let _ = diagnostic_line(format!(
            "mutator_worktree_storage_skipped base={} reason={}\n",
            skipped.base.display(),
            serde_json::to_string(
                skipped
                    .unavailable_reason
                    .as_deref()
                    .unwrap_or("unavailable")
            )
            .unwrap_or_default()
        ));
    }
    Ok(selected.storage.clone())
}

/// Caller must hold returned flock until the new chat's durable placement record is published.
pub(super) fn reserve_worktree_storage_directory(
    project_root: &Path,
    store: &ChatStore,
) -> Result<(PathBuf, HeldFlock)> {
    let lock = store.lock_worktree_placement()?;
    let storage = select_worktree_storage_directory(project_root)?;
    Ok((storage, lock))
}

/// Available bytes on the filesystem where a new chat's worktree would be created. Resolves the
/// path link-for-link like chat creation and stats its deepest existing ancestor, since the storage
/// dir arrives with the first chat and may cross a mount.
#[cfg(any(test, feature = "test-support"))]
pub fn available_workspace_bytes(project_root: &Path) -> Result<u64> {
    let store = MutatorSettingsStore::open(project_root)?;
    let bases = store.validated_worktree_storage_bases()?;
    let locations = worktree_storage_locations(project_root, &bases)?;
    best_worktree_storage_location(&locations)
        .and_then(|location| location.projected_available_bytes)
        .map(|available| u64::try_from(available.max(0)).unwrap_or(u64::MAX))
        .context("none of the configured worktree storage locations is available")
}

/// Bytes an unprivileged process can still write to `path`'s filesystem. Deliberately uses
/// `f_bavail` instead of `f_bfree` because root-reserved blocks cannot be spent on chats.
pub fn available_bytes(path: &Path) -> Result<u64> {
    let target = CString::new(path.as_os_str().as_bytes())
        .with_context(|| format!("{} contains a NUL byte", path.display()))?;
    let mut filesystem = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    let result = unsafe { libc::statvfs(target.as_ptr(), filesystem.as_mut_ptr()) };
    if result != 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("measure the filesystem holding {}", path.display()));
    }
    // SAFETY: statvfs filled the structure, which it reports by returning zero.
    let filesystem = unsafe { filesystem.assume_init() };
    // Both counts are already the declared environment's `u64`; a target
    // where they were not would fail to compile here rather than silently
    // report a truncated filesystem.
    Ok(filesystem.f_bavail.saturating_mul(filesystem.f_frsize))
}

pub(super) fn validated_worktree_storage_directory(
    canonical_root: &Path,
    common_git_directory: &Path,
    requested: &Path,
) -> Result<PathBuf> {
    if requested == worktree_storage_path(canonical_root)? {
        return worktree_storage_directory(canonical_root);
    }
    let requested = fs::canonicalize(requested).with_context(|| {
        format!(
            "resolve selected Mutator worktree storage {}",
            requested.display()
        )
    })?;
    let (_, repository_name) = worktree_storage_names(canonical_root)?;
    ensure!(
        mutator_worktree_storage_has_repository_shape(&requested, repository_name),
        "selected Mutator worktree storage {} does not have the repository's storage shape",
        requested.display()
    );
    // Creation below a recorded or selected storage runs the private-base
    // rule first, as every other route below a chat's storage does.
    refuse_shared_worktree_storage_base(
        requested
            .parent()
            .and_then(Path::parent)
            .context("selected Mutator worktree storage has no base")?,
    )?;
    validate_mutator_worktree_storage_marker(&requested, common_git_directory)?;
    Ok(requested)
}

/// Recovers the path Git already committed to an idempotent chat branch. Capacity is deliberately
/// omitted: once `git worktree add` picks a location, retries must use it even if another
/// filesystem becomes roomier.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn linked_worktree_for_branch(
    canonical_root: &Path,
    branch: &str,
) -> Result<Option<PathBuf>> {
    let output = super::git::checkout_git_stdout(
        canonical_root,
        &["worktree", "list", "--porcelain"],
        "locate an existing private chat worktree",
    )?;
    let reference = format!("refs/heads/{branch}");
    for record in output.split("\n\n") {
        let mut path = None;
        let mut recorded_branch = None;
        for line in record.lines() {
            if let Some(value) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(value));
            } else if let Some(value) = line.strip_prefix("branch ") {
                recorded_branch = Some(value);
            }
        }
        if recorded_branch == Some(reference.as_str()) {
            return path
                .context("Git listed a private chat branch without its worktree path")
                .map(Some);
        }
    }
    Ok(None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceSpaceWarning {
    Low,
    Critical,
}

impl WorkspaceSpaceWarning {
    pub fn of(available: u64) -> Option<Self> {
        if available < WORKSPACE_SPACE_CRITICAL_BYTES {
            Some(Self::Critical)
        } else if available < WORKSPACE_SPACE_LOW_BYTES {
            Some(Self::Low)
        } else {
            None
        }
    }

    pub fn color(self) -> Color {
        match self {
            Self::Low => workspace_space_low_color(),
            Self::Critical => workspace_space_critical_color(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentChatFile {
    /// A durable transcript or provider-activity journal. One that is not an
    /// owned regular file fails the launch rather than disappearing.
    Journal,
    /// The empty marker of a retired chat, carried only when it is an owned
    /// regular file.
    ArchiveMarker,
    /// The marker naming the chat that prepared this one, carried only when
    /// it is an owned regular file. It is written once, when the chat is
    /// prepared, and never rewritten, so its link stays the store's file.
    DescentMarker,
    /// The bounded record of repositories this chat opened.
    Worktrees,
    /// The plan the chat's agent keeps (`crate::plan`), its own words within
    /// the plan's bounds, which another chat reads as it reads a transcript.
    Plan,
    /// Retained output of an authoritative gate attempt, stored in the broker's directory (not the
    /// store). Treated as evidence only: an unlinkable file is omitted rather than blocking agent
    /// launch.
    GateLog,
}

fn agent_chat_file_info(name: &str) -> Option<(Option<&str>, AgentChatFile)> {
    if is_gate_log_name(name) {
        let identity = name.split_once('.').map(|(prefix, _)| prefix);
        return Some((
            identity.filter(|id| is_chat_identity(id)),
            AgentChatFile::GateLog,
        ));
    }
    let (identity, kind) = match name
        .strip_suffix(CHAT_ACTIVITY_SUFFIX)
        .or_else(|| name.strip_suffix(CHAT_LOG_SUFFIX))
    {
        Some(identity) => (identity, AgentChatFile::Journal),
        None => match name.strip_suffix(CHAT_ARCHIVED_SUFFIX) {
            Some(identity) => (identity, AgentChatFile::ArchiveMarker),
            None if name.ends_with(crate::store::CHAT_WORKTREES_SUFFIX) => (
                name.strip_suffix(crate::store::CHAT_WORKTREES_SUFFIX)?,
                AgentChatFile::Worktrees,
            ),
            None if name.ends_with(crate::store::CHAT_PLAN_SUFFIX) => (
                name.strip_suffix(crate::store::CHAT_PLAN_SUFFIX)?,
                AgentChatFile::Plan,
            ),
            None => (
                name.strip_suffix(CHAT_SPAWNED_BY_SUFFIX)?,
                AgentChatFile::DescentMarker,
            ),
        },
    };
    is_chat_identity(identity).then_some((Some(identity), kind))
}

fn agent_chat_file_kind(name: &str) -> Option<AgentChatFile> {
    agent_chat_file_info(name).map(|(_, kind)| kind)
}

fn agent_view_source(shared_state_directory: &Path, name: &str) -> Option<PathBuf> {
    let (identity, kind) = agent_chat_file_info(name)?;
    if let Some(identity) = identity {
        let store = shared_state_directory.join(CHAT_STORE_DIRECTORY_NAME);
        if crate::store::has_quarantine_sidecar(&store, identity) {
            return None;
        }
    }
    let directory = match kind {
        AgentChatFile::Journal
        | AgentChatFile::ArchiveMarker
        | AgentChatFile::DescentMarker
        | AgentChatFile::Worktrees
        | AgentChatFile::Plan => CHAT_STORE_DIRECTORY_NAME,
        AgentChatFile::GateLog => GATE_LOG_DIRECTORY_NAME,
    };
    Some(shared_state_directory.join(directory).join(name))
}

fn is_owned_regular_file(metadata: &Metadata) -> bool {
    metadata.is_file()
        && !metadata.file_type().is_symlink()
        && metadata.uid() == unsafe { libc::geteuid() }
}

fn same_inode(first: &Metadata, second: &Metadata) -> bool {
    first.dev() == second.dev() && first.ino() == second.ino()
}

/// Selects agent-visible files for [`sync_agent_chat_view`]: bind-mounting the store RO would still
/// let sandboxes connect to its Unix sockets for host control, so only owned regular files are
/// linked. Includes archive markers (so flake-claim surveys ignore retired chats), descent markers
/// (for `--prepared-by` without stale transcript guesses), and broker gate logs.
pub(super) fn agent_chat_log_paths(
    shared_state_directory: &Path,
) -> Result<(PathBuf, Vec<PathBuf>)> {
    let (directory, mut logs) = agent_chat_store_paths(shared_state_directory)?;
    logs.extend(retained_gate_log_paths(shared_state_directory));
    logs.sort();
    Ok((directory, logs))
}

fn agent_chat_store_paths(shared_state_directory: &Path) -> Result<(PathBuf, Vec<PathBuf>)> {
    require_real_directory(shared_state_directory, "shared SeedDesk state directory")?;
    let directory = shared_state_directory.join(CHAT_STORE_DIRECTORY_NAME);
    match fs::symlink_metadata(&directory) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((directory, Vec::new()))
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "inspect shared Mutator chat-history store {} for agent review",
                    directory.display()
                )
            })
        }
    }
    require_owned_real_directory(&directory, "shared Mutator chat-history store")?;
    let mut logs = Vec::new();
    for entry in fs::read_dir(&directory).with_context(|| {
        format!(
            "list shared Mutator chat-history store {} for agent review",
            directory.display()
        )
    })? {
        let entry = entry.with_context(|| {
            format!(
                "list shared Mutator chat-history store {} for agent review",
                directory.display()
            )
        })?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((identity, kind)) = agent_chat_file_info(name) else {
            continue;
        };
        // Mutual isolation: never expose any quarantined (or unreadable-quarantine)
        // chat's transcript, journal, markers, worktrees, plan, or logs to other chats.
        if let Some(identity) = identity {
            if crate::store::has_quarantine_sidecar(&directory, identity) {
                continue;
            }
        }
        let path = directory.join(name);
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("inspect agent-visible chat log {}", path.display()))?;
        match kind {
            // A foreign marker already reads as unarchived rather than hiding
            // the chat, so it must not fail an agent launch either: leave it
            // out and let a survey treat that chat as working.
            AgentChatFile::ArchiveMarker | AgentChatFile::DescentMarker
                if !is_owned_regular_file(&metadata) =>
            {
                continue
            }
            AgentChatFile::ArchiveMarker | AgentChatFile::DescentMarker => {}
            AgentChatFile::Worktrees => ensure!(
                is_owned_regular_file(&metadata) && metadata.len() <= 16 * 1024,
                "agent-visible worktree record must be an owned bounded regular file"
            ),
            // A plan is evidence like a gate log: one that is not an owned
            // regular file within its bound is left out rather than stopping
            // an agent from starting.
            AgentChatFile::Plan
                if !is_owned_regular_file(&metadata)
                    || metadata.len() > crate::store::MAX_AGENT_VISIBLE_PLAN_BYTES =>
            {
                continue
            }
            AgentChatFile::Plan => {}
            AgentChatFile::Journal => ensure!(
                is_owned_regular_file(&metadata),
                "agent-visible chat journal {} must be an owned regular file",
                path.display()
            ),
            // Gate logs are only ever taken from the broker's own directory.
            AgentChatFile::GateLog => continue,
        }
        logs.push(path);
    }
    Ok((directory, logs))
}

fn open_agent_chat_view(shared_state_directory: &Path) -> Result<(PathBuf, File)> {
    let label = "agent chat-history view";
    let view = create_or_verify_real_subdirectory(
        shared_state_directory,
        Path::new(AGENT_CHAT_VIEW_DIRECTORY_NAME),
        label,
    )?;
    require_owned_real_directory(&view, label)?;
    fs::set_permissions(&view, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("restrict {label} {}", view.display()))?;
    let view_directory = open_owned_real_directory(&view, label)?;
    Ok((view, view_directory))
}

/// Eagerly hard-links a new gate log into the agent view on creation so already-running sandboxes
/// (parked on that gate or investigating it) read it without waiting for a later agent launch.
pub fn publish_gate_log_to_agent_view(shared_state_directory: &Path, source: &Path) -> Result<()> {
    let name = source
        .file_name()
        .with_context(|| format!("gate log {} has no name", source.display()))?;
    let (view, view_directory) = open_agent_chat_view(shared_state_directory)?;
    link_agent_chat_file(source, &view, &view_directory, name)
}

/// Eagerly links a newly prepared chat's transcript and descent marker into the agent view (leaving
/// absent files unlinked) so the preparing agent's `chat_transcript.py --status` sees it
/// immediately without waiting for another launch.
pub fn publish_chat_to_agent_view(shared_state_directory: &Path, identity: &str) -> Result<()> {
    ensure!(
        is_chat_identity(identity),
        "only a chat's own identity names its files"
    );
    let store = shared_state_directory.join(CHAT_STORE_DIRECTORY_NAME);
    if crate::store::has_quarantine_sidecar(&store, identity) {
        return Ok(());
    }
    let (view, view_directory) = open_agent_chat_view(shared_state_directory)?;
    for suffix in [
        CHAT_LOG_SUFFIX,
        CHAT_SPAWNED_BY_SUFFIX,
        crate::store::CHAT_WORKTREES_SUFFIX,
        crate::store::CHAT_PLAN_SUFFIX,
    ] {
        let name = format!("{identity}{suffix}");
        link_agent_chat_file(
            &store.join(&name),
            &view,
            &view_directory,
            OsStr::new(&name),
        )?;
    }
    Ok(())
}

/// Publish archive or restore into every running agent's shared history view.
pub fn publish_chat_archive_to_agent_view(
    shared_state_directory: &Path,
    identity: &str,
) -> Result<()> {
    ensure!(
        is_chat_identity(identity),
        "only a chat's own identity names its files"
    );
    let store = shared_state_directory.join(CHAT_STORE_DIRECTORY_NAME);
    if crate::store::has_quarantine_sidecar(&store, identity) {
        return Ok(());
    }
    let name = format!("{identity}{CHAT_ARCHIVED_SUFFIX}");
    let (view, view_directory) = open_agent_chat_view(shared_state_directory)?;
    link_agent_chat_file(
        &store.join(&name),
        &view,
        &view_directory,
        OsStr::new(&name),
    )
}

/// Remove a retired gate log's view entry while it still links `retired`,
/// the inode just removed from the broker's directory, so the view does not
/// keep its bytes on disk until the next agent launch.
#[cfg(any(test, feature = "test-support"))]
pub fn withdraw_gate_log_from_agent_view(
    shared_state_directory: &Path,
    name: &OsStr,
    retired: &Metadata,
) -> Result<()> {
    let linked = shared_state_directory
        .join(AGENT_CHAT_VIEW_DIRECTORY_NAME)
        .join(name);
    if path_holds_inode(&linked, retired)? {
        remove_view_entry(&linked)?;
    }
    Ok(())
}

/// Hard-link view avoids bwrap's 9000-arg limit while sharing live transcript inodes; lock-free
/// updates leave entries absent or current.
pub(super) fn sync_agent_chat_view(
    shared_state_directory: &Path,
    logs: &[PathBuf],
) -> Result<PathBuf> {
    let (view, view_directory) = open_agent_chat_view(shared_state_directory)?;
    let mut selected = BTreeSet::new();
    for log in logs {
        let name = log
            .file_name()
            .with_context(|| format!("agent-visible chat file {} has no name", log.display()))?;
        let linked = link_agent_chat_file(log, &view, &view_directory, name);
        match linked {
            Err(error)
                if name.to_str().and_then(agent_chat_file_kind) == Some(AgentChatFile::GateLog) =>
            {
                let _ = diagnostic_line(format!(
                    "mutator_gate_log_view_link_failed log={} reason={}\n",
                    name.to_string_lossy(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                continue;
            }
            linked => linked?,
        }
        selected.insert(name.to_os_string());
    }
    let label = "agent chat-history view";
    for entry in fs::read_dir(&view).with_context(|| format!("list {label} {}", view.display()))? {
        let name = entry
            .with_context(|| format!("list {label} {}", view.display()))?
            .file_name();
        if !selected.contains(&name) && !linked_after_listing(shared_state_directory, &view, &name)?
        {
            remove_view_entry(&view.join(&name))?;
        }
    }
    Ok(view)
}

/// Make `view/name` a hard link to the owned regular file at `source_path`
/// now, or remove it when nothing is held there any longer.
fn link_agent_chat_file(
    source_path: &Path,
    view: &Path,
    view_directory: &File,
    name: &OsStr,
) -> Result<()> {
    let linked_path = view.join(name);
    for _ in 0..AGENT_CHAT_VIEW_LINK_ATTEMPTS {
        let Some((source, source_metadata)) = open_agent_chat_source(source_path)? else {
            return remove_view_entry(&linked_path);
        };
        match name.to_str().and_then(agent_chat_file_kind) {
            Some(AgentChatFile::Worktrees) => ensure!(
                source_metadata.len() <= 16 * 1024,
                "worktree record exceeds its bound"
            ),
            Some(AgentChatFile::Plan) => ensure!(
                source_metadata.len() <= crate::store::MAX_AGENT_VISIBLE_PLAN_BYTES,
                "plan exceeds its bound"
            ),
            _ => {}
        }
        match fs::symlink_metadata(&linked_path) {
            Ok(linked) if same_inode(&linked, &source_metadata) => return Ok(()),
            Ok(_) => {
                // Verify source still holds the opened inode before unlinking so a stale fd never
                // overwrites a concurrent launch's newer link.
                if !path_holds_inode(source_path, &source_metadata)? {
                    continue;
                }
                remove_view_entry(&linked_path)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", linked_path.display()))
            }
        }
        match hard_link_open_file_at(&source, view_directory, name) {
            Ok(()) => return Ok(()),
            // A concurrent launch linked the name first, or the store dropped
            // the file after it was opened. Either way, look again.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
                ) => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "link {} into the agent chat-history view",
                        source_path.display()
                    )
                })
            }
        }
    }
    Ok(())
}

/// O_PATH | O_NOFOLLOW pins the inode without opening sockets/FIFOs or granting content access,
/// preventing TOCTOU replacement before link.
fn open_agent_chat_source(path: &Path) -> Result<Option<(File, Metadata)>> {
    let source = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("open agent-visible {}", path.display()))
        }
    };
    let metadata = source
        .metadata()
        .with_context(|| format!("inspect agent-visible {}", path.display()))?;
    Ok(is_owned_regular_file(&metadata).then_some((source, metadata)))
}

fn path_holds_inode(path: &Path, expected: &Metadata) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(same_inode(&metadata, expected)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

/// Returns true if an unselected view entry should stay because a concurrent launch or broker
/// created and linked it after this launch listed the sources.
fn linked_after_listing(shared_state_directory: &Path, view: &Path, name: &OsStr) -> Result<bool> {
    let Some(source) = name
        .to_str()
        .and_then(|name| agent_view_source(shared_state_directory, name))
    else {
        return Ok(false);
    };
    let linked_path = view.join(name);
    let linked = match fs::symlink_metadata(&linked_path) {
        Ok(linked) => linked,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {}", linked_path.display()))
        }
    };
    Ok(is_owned_regular_file(&linked) && path_holds_inode(&source, &linked)?)
}

fn remove_view_entry(path: &Path) -> Result<()> {
    let removed = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
    };
    match removed {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("remove {} from the agent chat-history view", path.display())),
    }
}

/// Return None if any top-level socket exists (legacy layout), since a read-only bind does not
/// block connecting to a Unix socket.
pub(super) fn agent_merge_manager_directory(
    shared_state_directory: &Path,
) -> Result<Option<PathBuf>> {
    let directory = shared_state_directory.join(MERGE_MANAGER_DIRECTORY_NAME);
    let metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "inspect merge-manager state directory {} for agent review",
                    directory.display()
                )
            })
        }
    };
    // A mount follows a symbolic link to whatever it names, so show only the
    // manager's own real directory.
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        return Ok(None);
    }
    for entry in fs::read_dir(&directory).with_context(|| {
        format!(
            "list merge-manager state directory {} for agent review",
            directory.display()
        )
    })? {
        let entry = entry.with_context(|| {
            format!(
                "list merge-manager state directory {} for agent review",
                directory.display()
            )
        })?;
        let file_type = entry.file_type().with_context(|| {
            format!(
                "inspect merge-manager state entry {} for agent review",
                entry.path().display()
            )
        })?;
        if file_type.is_socket() {
            return Ok(None);
        }
    }
    Ok(Some(directory))
}

/// Returns the repository's check-history directory, creating it on first read so gate appends are
/// visible; returns `None` rather than blocking agent launch if it is not an owned real directory.
pub(super) fn agent_check_history_directory(shared_state_directory: &Path) -> Option<PathBuf> {
    let label = "repository check history";
    let directory = create_or_verify_real_subdirectory(
        shared_state_directory,
        Path::new(seeddesk_workflow::check_history::DIRECTORY_NAME),
        label,
    )
    .and_then(|directory| require_owned_real_directory(&directory, label).map(|()| directory));
    match directory {
        Ok(directory) => Some(directory),
        Err(error) => {
            let _ = crate::diagnostic_line(format!(
                "mutator_check_history_unshown reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            None
        }
    }
}

/// Returns the asset-repository builder directory (`crate::asset_repositories::builder`), creating
/// it on first read so pre-build chats see later logs/handovers; returns `None` rather than
/// blocking launch if not an owned real directory.
pub(super) fn agent_asset_repository_builds_directory(
    shared_state_directory: &Path,
) -> Option<PathBuf> {
    let label = "asset repository builds";
    let directory = create_or_verify_real_subdirectory(
        shared_state_directory,
        Path::new(crate::asset_repositories::builder::BUILDER_DIRECTORY_NAME),
        label,
    )
    .and_then(|directory| require_owned_real_directory(&directory, label).map(|()| directory));
    match directory {
        Ok(directory) => Some(directory),
        Err(error) => {
            let _ = crate::diagnostic_line(format!(
                "mutator_asset_repository_builds_unshown reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            None
        }
    }
}

/// Merge facts are permanent investigation data, exposed read-only to agents.
pub(super) fn agent_merge_history_directory(shared_state_directory: &Path) -> Option<PathBuf> {
    match seeddesk_workflow::merge_history::directory(shared_state_directory).and_then(
        |directory| {
            require_owned_real_directory(&directory, "repository merge history")?;
            Ok(directory)
        },
    ) {
        Ok(directory) => Some(directory),
        Err(error) => {
            let _ =
                crate::diagnostic_line(format!("mutator_merge_history_unshown reason={error:#}\n"));
            None
        }
    }
}

/// The flake hunt's state directory, shown read-only to every chat once a
/// hunt or a claim has created it. Nothing is created for a chat to see.
pub(super) fn agent_flake_hunt_directory(shared_state_directory: &Path) -> Option<PathBuf> {
    agent_state_directory(
        shared_state_directory,
        crate::flake_hunt::HUNT_DIRECTORY,
        "flake hunt state",
        "mutator_flake_hunt_unshown",
    )
}

/// The Release Gate's runs and their check worktrees, shown read-only to
/// every chat once a check has created them, so a chat asked about a failed
/// run reads its record, output and artifacts.
pub(super) fn agent_release_checks_directory(shared_state_directory: &Path) -> Option<PathBuf> {
    agent_state_directory(
        shared_state_directory,
        crate::release_checks::HOME_DIRECTORY,
        "Release Gate state",
        "mutator_release_checks_unshown",
    )
}

/// A directory of the shared state that exists and this account owns, or
/// `None` with the reason logged under `unshown` when it cannot be shown.
fn agent_state_directory(
    shared_state_directory: &Path,
    name: &str,
    label: &str,
    unshown: &str,
) -> Option<PathBuf> {
    let directory = shared_state_directory.join(name);
    let shown = match fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => Err(anyhow::Error::from(error)),
        Ok(_) => require_owned_real_directory(&directory, label),
    };
    match shown {
        Ok(()) => Some(directory),
        Err(error) => {
            let _ = crate::diagnostic_line(format!(
                "{unshown} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            None
        }
    }
}

/// Uses recorded chat headers rather than Settings so removing a base from Settings never hides
/// existing sibling worktrees.
pub(super) fn agent_worktree_storage_paths(
    canonical_root: &Path,
    current_storage: &Path,
    logs: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    agent_worktree_storage_paths_observed(
        canonical_root,
        current_storage,
        logs,
        resolve_canonical_repository,
        require_trusted_worktree_storage_base,
    )
}

pub(super) fn agent_worktree_storage_paths_observed(
    canonical_root: &Path,
    current_storage: &Path,
    logs: &[PathBuf],
    resolve_repository: impl FnOnce(&Path) -> Result<(PathBuf, PathBuf)>,
    mut require_trusted_base: impl FnMut(&Path) -> Result<()>,
) -> Result<Vec<PathBuf>> {
    // Resolve the repository once for the whole catalog. This used to happen
    // inside `recorded_location` for every chat header, and each resolution
    // launches two bounded sandboxed Git commands.
    let (canonical_root, common_git_directory) = resolve_repository(canonical_root)?;
    let mut storages = vec![current_storage.to_path_buf()];
    for log in logs.iter().filter(|path| {
        path.file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| name.strip_suffix(CHAT_LOG_SUFFIX))
            .is_some_and(is_chat_identity)
    }) {
        let header = match open_chat_log_header(log) {
            Ok(Some(header)) => header,
            Ok(None) => continue,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_agent_worktree_catalog_skipped log={} reason={}\n",
                    log.display(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                continue;
            }
        };
        match ChatWorkspace::recorded_location_in_repository(
            &canonical_root,
            &common_git_directory,
            &header.uuid,
            &header.worktree,
            &header.branch,
        ) {
            Ok(storage) => storages.push(storage),
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_agent_worktree_catalog_skipped chat={} reason={}\n",
                    header.uuid,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }
    storages.sort();
    storages.dedup();
    // Skip `current_storage` because the chat host already enforces the private-base rule on it in
    // `host/runtime/state.rs` before touching storage; other deduplicated storage directories are
    // checked once each.
    storages.retain(|storage| {
        if storage == current_storage {
            return true;
        }
        let trusted = storage
            .parent()
            .and_then(Path::parent)
            .context("sibling worktree storage has no base")
            .and_then(&mut require_trusted_base);
        match trusted {
            Ok(()) => true,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_agent_worktree_catalog_skipped storage={} reason={}\n",
                    storage.display(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                false
            }
        }
    });
    Ok(storages)
}

/// Refuses a payload root whose storage base another account could modify (checked before the
/// guardian's orphan VM sweep removes under it). `<common>/seeddesk` always passes; other roots are
/// `<base>/.seeddesk-mutator-worktrees/<repo>/.seeddesk-private` (base 3 levels up).
pub(crate) fn require_trusted_payload_root(common: &Path, root: &Path) -> Result<()> {
    if root == common.join("seeddesk") {
        return Ok(());
    }
    let base = root
        .ancestors()
        .nth(3)
        .context("recorded payload root has no storage base")?;
    require_trusted_worktree_storage_base(base)
}

/// The merge manager's integration worktree, when it may be shown to an agent
/// or copied from: in the common Git directory, or below a storage base only
/// this account can change.
pub(crate) fn trusted_integration_worktree(common: &Path) -> Result<Option<PathBuf>> {
    let integration = seeddesk_workflow::worktree_storage::artifacts::integration_worktree(common)?;
    if integration == common.join("seeddesk/merge-manager/integration-worktree") {
        return Ok(Some(integration));
    }
    // `<base>/.seeddesk-mutator-worktrees/<repository>/.seeddesk-private/integration-worktree`
    let trusted = integration
        .ancestors()
        .nth(4)
        .context("integration worktree has no storage base")
        .and_then(require_trusted_worktree_storage_base);
    match trusted {
        Ok(()) => Ok(Some(integration)),
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_integration_worktree_skipped reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            Ok(None)
        }
    }
}
