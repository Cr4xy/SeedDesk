//! The integration checkout's durable placement. Coordination stays with Git.
//! Only an idle singleton may migrate warm output; pending integration and
//! repair transactions retain the exact checkout they already reference.

use super::*;
use seeddesk_workflow::worktree_storage::{
    artifacts::{copy_owned_tree, ensure_directory, validate_owned_path, PRIVATE_DIRECTORY},
    initialize_mutator_worktree_storage_marker, MUTATOR_WORKTREE_STORAGE_ROOT_NAME,
};

const RECORD: &str = "integration-storage.json";

use seeddesk_workflow::worktree_storage::artifacts::{
    read_integration_placement as read_placement, IntegrationPlacement,
};

pub(super) fn recorded_integration_worktree(state: &Path, common: &Path) -> Result<PathBuf> {
    Ok(read_placement(state, common)?
        .filter(|r| r.placed)
        .map_or_else(|| state.join(SCRATCH_DIRECTORY_NAME), |r| r.destination))
}

fn write_placement(state: &Path, record: &IntegrationPlacement) -> Result<()> {
    let temporary = state.join(format!(".integration-storage-{}", Uuid::new_v4()));
    let result = (|| -> Result<()> {
        #[allow(clippy::disallowed_methods)]
        // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        serde_json::to_writer(&mut file, record)?;
        file.sync_all()?;
        fs::rename(&temporary, state.join(RECORD))?;
        #[allow(clippy::disallowed_methods)]
        // host-open: the manager's own state folder, which every sandbox hides
        File::open(state)?.sync_all()?;
        Ok(())
    })();
    let _ = fs::remove_file(temporary);
    result
}

#[derive(Deserialize)]
struct StorageSettings {
    schema: u32,
    #[serde(default)]
    worktree_storage_bases: Vec<PathBuf>,
}

fn integration_placement_claim(paths: &ManagerPaths) -> Result<HeldFlock> {
    let store = ensure_directory(
        &paths
            .shared_state_directory
            .join(MUTATOR_CHAT_STORE_DIRECTORY),
    )?;
    let path = store.join(".worktree-placement.lock");
    #[allow(clippy::disallowed_methods)]
    // host-open: the chat store's placement lock, opened read-write, which never waits on a pipe
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() } && metadata.nlink() == 1,
        "invalid workspace placement lock"
    );
    let purpose = CrossProcessLockPurpose::WorkspaceChatStarts;
    let mut reported = false;
    let mut file = file;
    let claim = loop {
        match HeldFlock::acquire(file, LockMode::Exclusive, !reported, purpose)? {
            Ok(claim) => break claim,
            Err((unclaimed, LockAttempt::Contended)) => {
                eprintln!(
                    "Integration storage is waiting for another workspace placement decision."
                );
                reported = true;
                file = unclaimed;
            }
            Err((unclaimed, _interrupted)) => file = unclaimed,
        }
    };
    publish_lock_context(
        claim.file(),
        purpose,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
    )?;
    Ok(claim)
}

/// Bounded metadata only: no build-tree walk during selection. Match chat
/// placement's additional-growth allowance, released by any raised done flag.
pub(super) fn chat_growth_reservations(
    paths: &ManagerPaths,
    storages: &[PathBuf],
) -> Result<HashMap<u64, u64>> {
    use seeddesk_workflow::worktree_storage::{
        artifacts::{chat_payload_root, validate_identity},
        placement,
    };
    let store = paths
        .shared_state_directory
        .join(MUTATOR_CHAT_STORE_DIRECTORY);
    let common = &paths.git_common_directory;
    let mut reservations = HashMap::<u64, u64>::new();
    let mut seen = HashSet::new();
    let mut records = placement::inventory(common)?
        .into_iter()
        .map(|(identity, record)| (identity, record.worktree, true))
        .collect::<Vec<_>>();
    for directory in [&store, &store.join(".transcript-stages-v2")] {
        if !validate_owned_path(directory)? {
            continue;
        }
        for (count, entry) in fs::read_dir(directory)?.enumerate() {
            ensure!(
                count < 32768,
                "workspace placement inventory exceeds its bound"
            );
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let identity = if let Some(identity) = name.strip_suffix(MUTATOR_CHAT_LOG_SUFFIX) {
                identity
            } else if let Some(stage) = name.strip_prefix(".stage-v2-") {
                stage.split('-').next().unwrap_or("")
            } else {
                continue;
            };
            if validate_identity(identity).is_err() {
                continue;
            }
            if let Ok(header) = read_mutator_workspace_header_at_path(&entry.path(), identity) {
                records.push((identity.to_owned(), header.worktree, false));
            }
        }
    }
    for (identity, worktree, stable) in records {
        if !seen.insert(identity.clone()) {
            continue;
        }
        if mutator_chat_archived(&store, &identity)? {
            continue;
        }
        let storage = worktree.parent().context("chat placement has no storage")?;
        validate_mutator_worktree_storage_marker(storage, common)?;
        let mut roots = vec![storage.to_path_buf()];
        if !stable {
            roots.push(chat_payload_root(common, &identity)?);
        }
        let mut devices = HashSet::new();
        for root in roots {
            let device = fs::metadata(root)?.dev();
            if devices.insert(device) {
                let total = reservations.entry(device).or_default();
                *total = total.saturating_add(placement::growth_bytes(common, &identity));
            }
        }
    }
    // Count created directories under the placement lock to reserve eager checkouts before
    // transcript publication.
    for storage in storages {
        for (count, entry) in fs::read_dir(storage)?.enumerate() {
            ensure!(
                count < 8192,
                "workspace storage inventory exceeds its bound"
            );
            let entry = entry?;
            let name = entry.file_name();
            let Some((number, identity)) = name
                .to_str()
                .and_then(|n| n.strip_prefix("chat-"))
                .and_then(|n| n.rsplit_once('-'))
            else {
                continue;
            };
            if number.is_empty()
                || !number.bytes().all(|b| b.is_ascii_digit())
                || validate_identity(identity).is_err()
                || !seen.insert(identity.to_owned())
            {
                continue;
            }
            let total = reservations
                .entry(fs::metadata(storage)?.dev())
                .or_default();
            if mutator_chat_archived(&store, identity)? {
                continue;
            }
            *total = total.saturating_add(placement::growth_bytes(common, identity));
        }
    }
    Ok(reservations)
}

/// Refuse a worktree storage base another account could change: the base of
/// the integration checkout, and the base of every archived chat's storage
/// before its cleanup changes anything below it.
pub(super) fn require_trusted_storage_base(base: &Path) -> Result<()> {
    ensure!(
        fs::canonicalize(base)? == base,
        "storage base changed its saved location"
    );
    let metadata = fs::symlink_metadata(base)?;
    ensure!(metadata.is_dir(), "storage base is not a directory");
    let account = unsafe { libc::geteuid() };
    if let Some(problem) = seeddesk_core::storage_base::permission_problem(
        metadata.uid(),
        metadata.mode(),
        account,
        || seeddesk_core::storage_base::group_write_is_private(base, metadata.gid(), account),
    ) {
        bail!(
            "worktree storage base {} is not safe to use: {problem}",
            base.display()
        );
    }
    Ok(())
}

fn choose_integration_storage(paths: &ManagerPaths) -> Result<PathBuf> {
    let mut bases = vec![paths
        .repository_root
        .parent()
        .context("repository has no parent")?
        .to_path_buf()];
    if let Some((_, settings)) = seeddesk_core::vm_slots::read_mutator_settings::<StorageSettings>(
        &paths.shared_state_directory,
    )? {
        ensure!(
            settings.schema == seeddesk_core::vm_slots::MUTATOR_SETTINGS_SCHEMA
                && settings.worktree_storage_bases.len() <= 16,
            "invalid integration storage settings"
        );
        bases.extend(settings.worktree_storage_bases);
    }
    let repository_name = paths
        .repository_root
        .file_name()
        .context("repository has no name")?;
    let mut candidates = Vec::new();
    for (index, base) in bases.into_iter().enumerate() {
        let inspected = (|| -> Result<(u64, PathBuf)> {
            require_trusted_storage_base(&base)?;
            let storage_parent = base.join(MUTATOR_WORKTREE_STORAGE_ROOT_NAME);
            let storage = storage_parent.join(repository_name);
            if index == 0 {
                ensure_directory(&storage_parent)?;
                ensure_directory(&storage)?;
                initialize_mutator_worktree_storage_marker(&storage, &paths.git_common_directory)?;
            } else {
                validate_mutator_worktree_storage_marker(&storage, &paths.git_common_directory)?;
            }
            let name = std::ffi::CString::new(storage.as_os_str().as_bytes())?;
            let mut filesystem = std::mem::MaybeUninit::<libc::statvfs>::uninit();
            ensure!(
                unsafe { libc::statvfs(name.as_ptr(), filesystem.as_mut_ptr()) } == 0,
                "cannot measure integration storage capacity"
            );
            let filesystem = unsafe { filesystem.assume_init() };
            let available = filesystem.f_bavail.saturating_mul(filesystem.f_frsize);
            Ok((available, storage))
        })();
        match inspected {
            Ok(candidate) => candidates.push(candidate),
            Err(error) => eprintln!("integration storage location unavailable: {error:#}"),
        }
    }
    let reservations = chat_growth_reservations(
        paths,
        &candidates
            .iter()
            .map(|(_, path)| path.clone())
            .collect::<Vec<_>>(),
    )?;
    // Reverse iteration preserves the default/settings order for equal room.
    let (_, storage) = candidates
        .into_iter()
        .rev()
        .max_by_key(|(available, storage)| {
            let reserved = fs::metadata(storage)
                .ok()
                .and_then(|m| reservations.get(&m.dev()))
                .copied()
                .unwrap_or(0);
            seeddesk_workflow::worktree_storage::disk::placement_rank(
                *available,
                i128::from(*available) - i128::from(reserved),
            )
        })
        .context("no configured integration storage location is available")?;
    let root = ensure_directory(&storage.join(PRIVATE_DIRECTORY))?;
    Ok(root.join(SCRATCH_DIRECTORY_NAME))
}

/// Called only under the daemon singleton, before it launches any worker.
pub(super) fn prepare_integration_storage(
    paths: &mut ManagerPaths,
    state: &mut PersistentState,
) -> Result<()> {
    let previous = read_placement(&paths.state_directory, &paths.git_common_directory)?;
    if let Some(record) = &previous {
        // `<base>/.seeddesk-mutator-worktrees/<repository>/.seeddesk-private/integration-worktree`
        let base = record
            .destination
            .ancestors()
            .nth(4)
            .context("recorded integration storage has no base")?;
        require_trusted_storage_base(base)?;
    }
    if previous.as_ref().is_some_and(|r| r.placed) {
        retire_legacy_integration(paths, previous.as_ref().expect("placed record"))?;
        state.integration.scratch_worktree = paths.scratch_worktree.clone();
        return Ok(());
    }
    let legacy = paths.state_directory.join(SCRATCH_DIRECTORY_NAME);
    if previous.is_none()
        && legacy.try_exists()?
        && (!matches!(
            state.phase,
            ManagerPhase::Idle
                | ManagerPhase::Starting
                | ManagerPhase::ShuttingDown
                | ManagerPhase::InspectingCanonical
        ) || state.pending_landing.is_some()
            || state.integration.pending_publication_oid.is_some()
            || state
                .proposals
                .iter()
                .any(|p| proposal_keeps_mutator_workspace(&p.status))
            || state.repairs.iter().any(|r| {
                matches!(
                    r.status,
                    RepairStatus::AwaitingEdits
                        | RepairStatus::AwaitingApproval
                        | RepairStatus::AwaitingDecision
                )
            })
            || state
                .integration
                .validated_oid
                .as_ref()
                .is_some_and(|oid| Some(oid) != state.canonical.observed_oid.as_ref()))
    {
        eprintln!("Integration storage migration is deferred: a pending transaction still owns the existing checkout. Its warm outputs are preserved; the next idle manager startup can move them.");
        return Ok(());
    }
    // Keep the same short decision lock as chat creation until our durable
    // destination is visible to their capacity accounting. Copying is outside it.
    let placement_claim = integration_placement_claim(paths)?;
    let mut record = match previous {
        Some(record) => record,
        None => IntegrationPlacement {
            schema: 1,
            destination: choose_integration_storage(paths)?,
            copied: false,
            placed: false,
            legacy_inode: fs::symlink_metadata(&legacy)
                .ok()
                .map(|m| (m.dev(), m.ino())),
        },
    };
    write_placement(&paths.state_directory, &record)?;
    drop(placement_claim);
    if !record.copied {
        if legacy.try_exists()? {
            ensure!(
                scratch_matches_manager_topology(paths)?,
                "integration migration requires the exact owned checkout"
            );
            ensure!(
                canonical_git_operation(&legacy)?.is_none(),
                "integration migration waits for the existing Git operation"
            );
        }
        write_placement(&paths.state_directory, &record)?;
        if validate_owned_path(&record.destination)? {
            // A prior interrupted copy is named by the durable migration
            // record and has never been published as a usable checkout.
            ensure!(
                record.destination.is_dir(),
                "integration copy is not a directory"
            );
            fs::remove_dir_all(&record.destination)?;
        }
        if legacy.try_exists()? {
            copy_owned_tree(&legacy, &record.destination, &paths.git_common_directory)?;
        }
        record.copied = true;
        write_placement(&paths.state_directory, &record)?;
    }
    if record.destination.try_exists()? {
        let output = run_git_os(
            &paths.repository_root,
            [
                OsString::from("worktree"),
                OsString::from("repair"),
                record.destination.as_os_str().to_os_string(),
            ],
        )?;
        require_git_success(&output, "retarget the copied integration worktree")?;
        let mut moved = paths.clone();
        moved.scratch_worktree = record.destination.clone();
        ensure!(
            scratch_matches_manager_topology(&moved)?,
            "copied integration worktree failed its identity check"
        );
    }
    record.placed = true;
    write_placement(&paths.state_directory, &record)?;
    paths.scratch_worktree = record.destination.clone();
    state.integration.scratch_worktree = paths.scratch_worktree.clone();
    retire_legacy_integration(paths, &record)?;
    Ok(())
}

fn retire_legacy_integration(paths: &ManagerPaths, record: &IntegrationPlacement) -> Result<()> {
    let legacy = paths.state_directory.join(SCRATCH_DIRECTORY_NAME);
    if !validate_owned_path(&legacy)? {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(&legacy)?;
    ensure!(
        record.placed
            && metadata.is_dir()
            && record.legacy_inode == Some((metadata.dev(), metadata.ino())),
        "legacy integration storage changed; its retirement remains pending"
    );
    fs::remove_dir_all(&legacy).context(
        "retire migrated integration files; the placement record retains this cleanup for retry",
    )?;
    #[allow(clippy::disallowed_methods)]
    // host-open: the manager's own state folder, which every sandbox hides
    File::open(&paths.state_directory)?.sync_all()?;
    Ok(())
}
