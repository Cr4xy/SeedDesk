//! Account-side saved-build recording (`record-ready-build`) and frozen v1
//! saved build controller commands (`--saved-build-controller-v1 verify-saved-build | load-saved-build |
//! load-saved-build-worker`).

use crate::{
    artifacts::probe::{
        current_account_identity, generation_build_id, verify_generation_bundle_paths_with_probe,
        ArtifactProbeSandbox,
    },
    launch::{
        account::{
            application_paths, prepare_open_files, require_account_mode, restart_after_rollback,
            select_session_program, verify_account_build_ids, verify_calling_login, wait_for_build,
            wait_for_build_observing,
        },
        restart_trial::Trial,
    },
};
use anyhow::{bail, ensure, Context, Result};
use clap::{Parser, Subcommand};
use seeddesk::{
    locations::{self, RuntimeLocations},
    lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode},
    process_priority::PriorityOutcome,
    runtime_installation::{
        create_child_directory, descriptor_path, open_child_directory, open_directory,
    },
    saved_builds::{
        self, acquire_install_lock, acquire_installations_lock, active_user_runtime_hash,
        compute_saved_build_id, copy_open_file_into_staging, ensure_private_relative_parent,
        evict_oldest_saved_builds, format_split_brain_notice, format_split_brain_recovery_command,
        hash_clean_artifact_dir, hash_open_files, is_split_brain_notice, is_valid_hex32,
        is_valid_hex64, is_valid_previous_root_state_id, is_valid_root_state_id,
        normalize_spoken_login_contracts, now_utc_rfc3339, open_clean_artifact_files,
        pin_saved_build_for_load, precreate_load_lock_at, probe_install_lock_free,
        read_active_artifact_nonce, read_current_root_state, read_loaded_build, read_nonce_at,
        read_saved_build_meta_at, read_saved_build_record_at, read_suppress_ready_record,
        remove_entry_tree_at, remove_suppress_ready_record, renameat_in,
        retire_saved_build_entry_at, sweep_transient_saved_build_dirs,
        try_lock_saved_build_for_eviction, write_loaded_build, write_saved_build_record_at,
        write_suppress_ready_record, Acceptance, CurrentRootState, EvictionProbe, LoadedBuild,
        SavedBuildMetaInput, SavedBuildRecord, SuppressReadyRecord, INCOMING_PREFIX,
        MAX_SAVED_BUILDS,
    },
};
use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr, OsString},
    fs::{self, File},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(crate) const CONTROLLER_V1_FLAG: &str = "--saved-build-controller-v1";
const WORKER_UNIT_NAME: &str = "seeddesk-load-saved-build";
const FREE_SPACE_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;
const REQUIRED_RUNTIME_EXECUTABLES: &[&str] = &[
    "sdscheduler",
    "seeddesk",
    "seeddeskctl",
    "seeddesk-desktop",
    "seeddesk-renderer",
    "xserver/Xwayland",
];

#[derive(Parser, Debug, PartialEq, Eq)]
#[command(name = "seeddeskctl --saved-build-controller-v1")]
struct SavedBuildControllerV1Cli {
    #[command(subcommand)]
    command: SavedBuildControllerV1Command,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
enum SavedBuildControllerV1Command {
    VerifySavedBuild {
        #[arg(long)]
        saved_build: String,
    },
    LoadSavedBuild {
        #[arg(long)]
        saved_build: String,
        #[arg(long, allow_hyphen_values = true)]
        previous_root_state_id: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        expected_root_state_id: Option<String>,
    },
    LoadSavedBuildWorker {
        #[arg(long)]
        saved_build: String,
        #[arg(long, allow_hyphen_values = true)]
        previous_root_state_id: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        expected_root_state_id: Option<String>,
    },
}

pub(crate) fn execute_controller_v1(arguments: &[OsString]) -> Result<()> {
    let mut argv = Vec::with_capacity(arguments.len());
    argv.push(OsString::from("seeddeskctl"));
    argv.extend(arguments.iter().skip(1).cloned());
    let parsed = SavedBuildControllerV1Cli::try_parse_from(argv)?;
    match parsed.command {
        SavedBuildControllerV1Command::VerifySavedBuild { saved_build } => {
            verify_saved_build(&saved_build)
        }
        SavedBuildControllerV1Command::LoadSavedBuild {
            saved_build,
            previous_root_state_id,
            expected_root_state_id,
        } => load_saved_build(
            &saved_build,
            previous_root_state_id.as_deref(),
            expected_root_state_id.as_deref(),
        ),
        SavedBuildControllerV1Command::LoadSavedBuildWorker {
            saved_build,
            previous_root_state_id,
            expected_root_state_id,
        } => load_saved_build_worker(
            &saved_build,
            previous_root_state_id.as_deref(),
            expected_root_state_id.as_deref(),
        ),
    }
}

/// Record the running ready saved build asynchronously after authenticated `READY=1`.
pub(crate) fn record_ready_build(expected_artifact_nonce: &str, root_state_id: &str) -> Result<()> {
    require_account_mode()?;
    let uid = unsafe { libc::geteuid() };
    let layout = RuntimeLocations::for_uid(uid)?;
    record_ready_build_with(
        &layout,
        uid,
        expected_artifact_nonce,
        root_state_id,
        read_current_root_state,
        |id| match seeddesk::privileged_service::root_state_ready(id) {
            Ok(PriorityOutcome::Applied) => {}
            Ok(outcome) => eprintln!(
                "seeddesk: privileged root-state heartbeat for {} returned {outcome:?}",
                &id[..12]
            ),
            Err(error) => eprintln!(
                "seeddesk: privileged root-state heartbeat for {} failed: {error}",
                &id[..12]
            ),
        },
    )
}

struct StagingCleanupGuard<'a> {
    installations_dir: &'a File,
    name: OsString,
    uid: u32,
    active: bool,
}

impl Drop for StagingCleanupGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = remove_entry_tree_at(self.installations_dir, &self.name, self.uid);
        }
    }
}

fn validate_existing_saved_build(
    installations_dir: &File,
    saved_build_id: &str,
    expected_uid: u32,
) -> Option<(File, SavedBuildRecord)> {
    let saved_build_dir =
        open_child_directory(installations_dir, OsStr::new(saved_build_id)).ok()?;
    let meta = saved_build_dir.metadata().ok()?;
    if !meta.is_dir() || meta.uid() != expected_uid || meta.mode() & 0o077 != 0 {
        return None;
    }
    let record = read_saved_build_record_at(&saved_build_dir, expected_uid, Some(saved_build_id))
        .ok()
        .flatten()?;
    let artifact_dir = open_child_directory(&saved_build_dir, OsStr::new("artifact")).ok()?;
    let artifact_meta = artifact_dir.metadata().ok()?;
    if !artifact_meta.is_dir()
        || artifact_meta.uid() != expected_uid
        || artifact_meta.mode() & 0o077 != 0
    {
        return None;
    }
    let ctl_path = descriptor_path(&artifact_dir).join("seeddeskctl");
    let ctl_meta = fs::symlink_metadata(&ctl_path).ok()?;
    if !ctl_meta.is_file()
        || ctl_meta.uid() != expected_uid
        || ctl_meta.nlink() != 1
        || ctl_meta.mode() & 0o100 == 0
        || ctl_meta.mode() & 0o022 != 0
    {
        return None;
    }
    Some((saved_build_dir, record))
}

fn clear_stale_suppress_and_split_brain_notice(
    layout: &RuntimeLocations,
    user_runtime_hash: &str,
    root_state_id: &str,
) {
    let mismatching = match read_suppress_ready_record(layout) {
        Ok(Some(suppress)) => !suppress.matches_pair(user_runtime_hash, root_state_id),
        Ok(None) => false,
        Err(_) => false,
    };
    if !mismatching {
        return;
    }
    let _ = remove_suppress_ready_record(layout);
    if let Ok(Some(notice)) = seeddesk::root_work::login_notice(layout) {
        if is_split_brain_notice(&notice) {
            let _ = seeddesk::root_work::publish_login_notice(layout, "");
        }
    }
}

fn fallback_build_id(open_files: &BTreeMap<PathBuf, File>) -> Result<String> {
    if let Some(broker_fd) = open_files.get(Path::new("seeddesk")) {
        if let Ok(Some(stamped)) = seeddesk::build_identity::stamped_build_id_of(broker_fd) {
            if stamped != seeddesk::build_identity::UNIDENTIFIED_BUILD_ID
                && seeddesk::desktop_protocol::validate_build_identity(&stamped).is_ok()
            {
                return Ok(stamped);
            }
        }
    }
    let fallback = seeddesk::build_identity::identified_build_id()?;
    seeddesk::desktop_protocol::validate_build_identity(fallback)?;
    Ok(fallback.to_owned())
}

fn verify_active_matches_capture(
    layout: &RuntimeLocations,
    uid: u32,
    expected_artifact_nonce: &str,
    root_state_id: &str,
    read_root: &impl Fn() -> CurrentRootState,
) -> Result<Option<File>> {
    let artifact_path = layout.resolve(locations::ARTIFACT_DIRECTORY);
    let artifact_dir = match open_directory(&artifact_path) {
        Ok(dir) => dir,
        Err(_) => return Ok(None),
    };
    let artifact_meta = artifact_dir.metadata()?;
    if !artifact_meta.is_dir() || artifact_meta.uid() != uid || artifact_meta.mode() & 0o022 != 0 {
        return Ok(None);
    }
    if read_nonce_at(&artifact_dir, uid)?.as_deref() != Some(expected_artifact_nonce) {
        return Ok(None);
    }
    if !read_root().matches_expected(root_state_id) {
        return Ok(None);
    }
    Ok(Some(artifact_dir))
}

fn record_ready_build_with(
    layout: &RuntimeLocations,
    uid: u32,
    expected_artifact_nonce: &str,
    root_state_id: &str,
    read_root: impl Fn() -> CurrentRootState,
    notify_root_ready: impl FnOnce(&str),
) -> Result<()> {
    ensure!(
        is_valid_hex32(expected_artifact_nonce),
        "invalid expected artifact nonce"
    );
    ensure!(
        is_valid_root_state_id(root_state_id),
        "invalid root state id"
    );

    let install_lock = acquire_install_lock(
        layout,
        LockMode::Shared,
        false,
        CrossProcessLockPurpose::SavedBuildsStore,
    )?
    .map_err(|attempt| anyhow::anyhow!("acquire install.lock (Shared): {attempt:?}"))?;

    let Some(artifact_dir) = verify_active_matches_capture(
        layout,
        uid,
        expected_artifact_nonce,
        root_state_id,
        &read_root,
    )?
    else {
        return Ok(());
    };

    let sidecar_meta = match read_saved_build_meta_at(&artifact_dir, uid) {
        Ok(meta) => meta,
        Err(error) => {
            eprintln!("seeddesk: ignoring malformed artifact/.saved-build-meta.json ({error:#}); using fallback hash");
            None
        }
    };

    if let Some(ref meta) = sidecar_meta {
        match read_suppress_ready_record(layout) {
            Ok(Some(suppress)) if suppress.matches_pair(&meta.user_runtime_hash, root_state_id) => {
                return Ok(());
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!(
                    "seeddesk: refusing to record saved build because {} is unreadable: {error:#}",
                    layout
                        .resolve(locations::SUPPRESS_READY_RECORD_PATH)
                        .display()
                );
                return Ok(());
            }
        }
        let saved_build_id = compute_saved_build_id(&meta.user_runtime_hash, root_state_id)?;
        let (inst_dir, inst_lock) = acquire_installations_lock(layout, LockMode::Exclusive)?;
        if let Some((saved_build_dir, mut existing)) =
            validate_existing_saved_build(&inst_dir, &saved_build_id, uid)
        {
            let _ = sweep_transient_saved_build_dirs(&inst_dir, uid);
            let _ = precreate_load_lock_at(&saved_build_dir, uid);
            existing.last_ran_at = now_utc_rfc3339()?;
            write_saved_build_record_at(&saved_build_dir, &existing)?;
            clear_stale_suppress_and_split_brain_notice(
                layout,
                &meta.user_runtime_hash,
                root_state_id,
            );
            drop(inst_lock);
            drop(inst_dir);
            drop(artifact_dir);
            drop(install_lock);
            if !root_state_id.is_empty() {
                notify_root_ready(root_state_id);
            }
            return Ok(());
        }
        // Drop installations.lock before opening payload fds while keeping
        // install.lock (Shared) held continuously.
        drop(inst_lock);
        drop(inst_dir);
    }

    // Pin read-only payload file descriptors while holding install.lock (Shared),
    // then drop install.lock immediately before any ~740 MiB hashing or copying.
    let open_files = open_clean_artifact_files(&artifact_dir, uid)?;
    drop(artifact_dir);
    drop(install_lock);

    let (inst_dir, inst_lock) = acquire_installations_lock(layout, LockMode::Exclusive)?;
    let _ = sweep_transient_saved_build_dirs(&inst_dir, uid);

    let (user_runtime_hash, build_id, commit_subject, acceptance) = match sidecar_meta {
        Some(meta) => (
            meta.user_runtime_hash,
            meta.build_id,
            meta.commit_subject,
            meta.acceptance,
        ),
        None => {
            let computed_hash = hash_open_files(&open_files)?;
            let build_id = fallback_build_id(&open_files)?;
            let acceptance = if build_id.ends_with("-dirty") {
                Acceptance::Dirty
            } else {
                Acceptance::Unknown
            };
            (computed_hash, build_id, String::new(), acceptance)
        }
    };

    match read_suppress_ready_record(layout) {
        Ok(Some(suppress)) if suppress.matches_pair(&user_runtime_hash, root_state_id) => {
            return Ok(());
        }
        Ok(_) => {}
        Err(error) => {
            eprintln!(
                "seeddesk: refusing to record saved build because {} is unreadable: {error:#}",
                layout
                    .resolve(locations::SUPPRESS_READY_RECORD_PATH)
                    .display()
            );
            return Ok(());
        }
    }

    let saved_build_id = compute_saved_build_id(&user_runtime_hash, root_state_id)?;
    let now = now_utc_rfc3339()?;

    if let Some((saved_build_dir, mut existing)) =
        validate_existing_saved_build(&inst_dir, &saved_build_id, uid)
    {
        // Repeat boot of a pre-feature build or concurrent recorder finished first.
        let _ = precreate_load_lock_at(&saved_build_dir, uid);
        existing.last_ran_at = now;
        write_saved_build_record_at(&saved_build_dir, &existing)?;
    } else {
        // If a corrupt/partial `<saved_build_id>` entry occupies the destination, move
        // it aside via `.evicting-*` (only if not pinned by `.load.lock`).
        if fs::symlink_metadata(descriptor_path(&inst_dir).join(&saved_build_id)).is_ok() {
            if let Ok(corrupt_dir) = open_child_directory(&inst_dir, OsStr::new(&saved_build_id)) {
                match try_lock_saved_build_for_eviction(&corrupt_dir, uid) {
                    Ok(EvictionProbe::Pinned) => {
                        eprintln!(
                            "seeddesk: skipping replacement of corrupt saved build {saved_build_id} because it is pinned by an active load"
                        );
                        return Ok(());
                    }
                    Ok(EvictionProbe::Unpinned(_pin_guard)) => {
                        retire_saved_build_entry_at(&inst_dir, OsStr::new(&saved_build_id), uid)?;
                    }
                    Err(_) => {
                        retire_saved_build_entry_at(&inst_dir, OsStr::new(&saved_build_id), uid)?;
                    }
                }
            } else {
                retire_saved_build_entry_at(&inst_dir, OsStr::new(&saved_build_id), uid)?;
            }
        }

        let incoming_name = OsString::from(format!(
            "{INCOMING_PREFIX}{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut cleanup = StagingCleanupGuard {
            installations_dir: &inst_dir,
            name: incoming_name.clone(),
            uid,
            active: true,
        };
        let incoming_dir = create_child_directory(&inst_dir, &incoming_name, 0o700)?;
        let staged_artifact = create_child_directory(&incoming_dir, OsStr::new("artifact"), 0o700)?;
        for (relative, source_file) in &open_files {
            let meta = source_file.metadata()?;
            let executable = meta.mode() & 0o111 != 0;
            let (parent_dir, leaf) = ensure_private_relative_parent(&staged_artifact, relative)?;
            copy_open_file_into_staging(source_file, &parent_dir, leaf, executable)?;
            parent_dir.sync_all()?;
        }
        staged_artifact.sync_all()?;
        precreate_load_lock_at(&incoming_dir, uid)?;
        let spoken_login_contracts =
            normalize_spoken_login_contracts(seeddesk::spawner::SPOKEN_LOGIN_CONTRACTS)?;
        let record = SavedBuildRecord {
            version: 1,
            saved_build_id: saved_build_id.clone(),
            user_runtime_hash: user_runtime_hash.clone(),
            root_state_id: root_state_id.to_owned(),
            first_ran_at: now.clone(),
            last_ran_at: now,
            build_id,
            commit_subject,
            acceptance,
            spoken_login_contracts,
        };
        write_saved_build_record_at(&incoming_dir, &record)?;
        incoming_dir.sync_all()?;
        drop(staged_artifact);
        drop(incoming_dir);

        renameat_in(&inst_dir, &incoming_name, OsStr::new(&saved_build_id))?;
        cleanup.active = false;
        let _ = inst_dir.sync_all();

        if let Err(error) =
            evict_oldest_saved_builds(&inst_dir, uid, &saved_build_id, MAX_SAVED_BUILDS)
        {
            eprintln!(
                "seeddesk: could not evict oldest saved builds after recording {saved_build_id}: {error:#}"
            );
        }
    }

    drop(inst_lock);
    drop(inst_dir);

    // Drop installations.lock before reacquiring install.lock to preserve lock order.
    if read_suppress_ready_record(layout)
        .ok()
        .flatten()
        .is_some_and(|suppress| !suppress.matches_pair(&user_runtime_hash, root_state_id))
    {
        if let Ok(Ok(_install_lock)) = acquire_install_lock(
            layout,
            LockMode::Shared,
            false,
            CrossProcessLockPurpose::SavedBuildsStore,
        ) {
            if verify_active_matches_capture(
                layout,
                uid,
                expected_artifact_nonce,
                root_state_id,
                &read_root,
            )
            .ok()
            .flatten()
            .is_some()
            {
                clear_stale_suppress_and_split_brain_notice(
                    layout,
                    &user_runtime_hash,
                    root_state_id,
                );
            }
        }
    }

    if !root_state_id.is_empty() {
        notify_root_ready(root_state_id);
    }
    Ok(())
}

fn check_free_disk_space(path: &Path, required_bytes: u64) -> Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c_path` is NUL-terminated and `stat` is writable for `libc::statvfs`.
    if unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("inspect free disk space at {}", path.display()));
    }
    // SAFETY: `statvfs` succeeded and initialized `stat`.
    let stat = unsafe { stat.assume_init() };
    let available = u128::from(stat.f_bavail).saturating_mul(u128::from(stat.f_frsize));
    ensure!(
        available >= u128::from(required_bytes),
        "insufficient free disk space under {} to stage the saved build (need at least {} MiB)",
        path.display(),
        required_bytes.div_ceil(1024 * 1024)
    );
    Ok(())
}

fn verify_required_executables_in_open_files(files: &BTreeMap<PathBuf, File>) -> Result<u64> {
    for required in REQUIRED_RUNTIME_EXECUTABLES {
        let file = files
            .get(Path::new(required))
            .with_context(|| format!("saved build is missing required executable {required}"))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.mode() & 0o111 != 0,
            "saved build executable {required} is not executable"
        );
    }
    // Peak staging space sums payload files in `.install-<uuid>/artifact/`,
    // `session/seeddesk-session` (`seeddeskctl` copy), and the duplicated generation bundle
    // (`seeddesk-desktop`, `seeddesk-renderer`, `applications/*`) in `.generation-next-<uuid>`.
    let mut peak_bytes = 0u64;
    for (relative, file) in files {
        let len = file.metadata()?.len();
        peak_bytes = peak_bytes
            .checked_add(len)
            .context("saved build size overflow")?;
        let duplicated_in_staging = relative == Path::new("seeddeskctl")
            || relative == Path::new("seeddesk-desktop")
            || relative == Path::new("seeddesk-renderer")
            || relative.starts_with(Path::new("applications"));
        if duplicated_in_staging {
            peak_bytes = peak_bytes
                .checked_add(len)
                .context("saved build staging size overflow")?;
        }
    }
    Ok(peak_bytes)
}

fn best_effort_predecessor_user_hash(layout: &RuntimeLocations, uid: u32) -> String {
    if let Ok(Some(meta)) = saved_builds::read_active_saved_build_meta(layout) {
        return meta.user_runtime_hash;
    }
    match hash_clean_artifact_dir(&layout.resolve(locations::ARTIFACT_DIRECTORY), uid) {
        Ok(hash) => hash,
        Err(error) => {
            eprintln!(
                "seeddesk: active artifact/ could not be hashed for predecessor metadata ({error:#}); continuing recovery"
            );
            String::new()
        }
    }
}

fn verify_saved_build(saved_build_id: &str) -> Result<()> {
    ensure!(is_valid_hex64(saved_build_id), "invalid saved build id");
    require_account_mode()?;
    let identity = current_account_identity()?;
    let layout = RuntimeLocations::for_account(identity.uid, &identity.home)?;

    // Non-blocking exclusive probe on install.lock, dropped immediately so
    // install.lock is never held across probing or draining. Never connect to
    // restart-trial-v1.sock.
    ensure!(
        probe_install_lock_free(&layout)?,
        "another SeedDesk installation or restart is currently in progress"
    );

    let in_live_session = verify_calling_login().is_ok();
    let mut running_login_contract = None;
    if in_live_session {
        let state = seeddesk::session_supervisor::broker_state(layout.runtime_directory())
            .context("query live session supervisor state")?;
        ensure!(
            state.restart_pid == 0,
            "another SeedDesk restart is already in progress in this login"
        );
        ensure!(
            state.ready && state.token != 0,
            "the registered SeedDesk broker is not ready; wait for it to finish starting before loading a saved build"
        );
        running_login_contract =
            seeddesk::session_supervisor::login_contract(layout.runtime_directory())
                .context("query running login contract")?;
    }

    let (inst_dir, inst_lock) = acquire_installations_lock(&layout, LockMode::Shared)?;
    let saved_build_dir = open_child_directory(&inst_dir, OsStr::new(saved_build_id))
        .with_context(|| format!("saved build {saved_build_id} was not found"))?;
    let saved_build_meta = saved_build_dir.metadata()?;
    ensure!(
        saved_build_meta.is_dir()
            && saved_build_meta.uid() == identity.uid
            && saved_build_meta.mode() & 0o077 == 0,
        "saved build directory {saved_build_id} has unsafe ownership or permissions"
    );
    let saved_build =
        read_saved_build_record_at(&saved_build_dir, identity.uid, Some(saved_build_id))?
            .with_context(|| {
                format!("saved build {saved_build_id} has no valid saved-build.json")
            })?;
    let saved_build_artifact_fd = open_child_directory(&saved_build_dir, OsStr::new("artifact"))
        .with_context(|| format!("saved build {saved_build_id} has no artifact directory"))?;
    let open_files = open_clean_artifact_files(&saved_build_artifact_fd, identity.uid)?;
    let total_bytes = verify_required_executables_in_open_files(&open_files)?;
    let actual_hash = hash_open_files(&open_files)?;
    ensure!(
        actual_hash == saved_build.user_runtime_hash,
        "saved build {saved_build_id} payload integrity check failed (hash mismatch)"
    );

    let space_anchor = if layout.private_root().is_dir() {
        layout.private_root().to_path_buf()
    } else {
        identity.home.clone()
    };
    check_free_disk_space(
        &space_anchor,
        total_bytes.saturating_add(FREE_SPACE_HEADROOM_BYTES),
    )?;

    let saved_build_artifact_dir = layout
        .resolve(locations::SAVED_BUILDS_DIRECTORY)
        .join(saved_build_id)
        .join("artifact");
    let probe = ArtifactProbeSandbox::new(identity.clone(), [identity.home.clone()])
        .with_visible_artifacts(saved_build_artifact_dir.clone());
    verify_account_build_ids(
        &saved_build_artifact_dir,
        &saved_build.build_id,
        |path, name| generation_build_id(&probe, path, name),
    )?;
    let applications = application_paths(&saved_build_artifact_dir, open_files.keys().cloned());
    verify_generation_bundle_paths_with_probe(
        &saved_build_artifact_dir.join("seeddesk-desktop"),
        &saved_build_artifact_dir.join("seeddesk-renderer"),
        &applications,
        Some(&saved_build.build_id),
        &probe,
    )?;

    drop(open_files);
    drop(saved_build_artifact_fd);
    drop(saved_build_dir);
    drop(inst_lock);
    drop(inst_dir);

    let predecessor_artifact_nonce = read_active_artifact_nonce(&layout).ok().flatten();
    let predecessor_user_runtime_hash = best_effort_predecessor_user_hash(&layout, identity.uid);
    let live_restart_supported = in_live_session
        && running_login_contract
            .is_some_and(|version| saved_build.spoken_login_contracts.contains(&version));

    let summary = serde_json::json!({
        "version": 1,
        "saved_build_id": saved_build.saved_build_id,
        "build_id": saved_build.build_id,
        "user_runtime_hash": saved_build.user_runtime_hash,
        "root_state_id": saved_build.root_state_id,
        "in_live_session": in_live_session,
        "running_login_contract": running_login_contract,
        "live_restart_supported": live_restart_supported,
        "predecessor_artifact_nonce": predecessor_artifact_nonce,
        "predecessor_user_runtime_hash": predecessor_user_runtime_hash,
    });
    println!("{summary}");
    Ok(())
}

/// Write split-brain recovery markers while the caller ALREADY holds exclusive
/// `install.lock` (e.g. through `PreparedAccountRuntime` or
/// `InstalledAccountRuntime`). Never re-acquires `install.lock`.
fn record_post_root_switch_failure_locked(
    layout: &RuntimeLocations,
    target_root_state_id: &str,
    target_user_runtime_hash: &str,
    previous_root_state_id: &str,
    predecessor_user_runtime_hash: &str,
    live_root_state: &CurrentRootState,
) {
    if live_root_state.matches_expected(target_root_state_id)
        && is_valid_hex64(target_root_state_id)
        && is_valid_hex64(predecessor_user_runtime_hash)
        && predecessor_user_runtime_hash != target_user_runtime_hash
    {
        let marker = SuppressReadyRecord {
            version: 1,
            user_runtime_hash: predecessor_user_runtime_hash.to_owned(),
            root_state_id: target_root_state_id.to_owned(),
            previous_root_state_id: previous_root_state_id.to_owned(),
        };
        if let Err(error) = write_suppress_ready_record(layout, &marker) {
            eprintln!("seeddesk: could not write suppress-ready-record.json: {error:#}");
        }
    }
    let notice = format_split_brain_notice(target_root_state_id, previous_root_state_id);
    if let Err(error) = seeddesk::root_work::publish_login_notice(layout, &notice) {
        eprintln!("seeddesk: could not publish split-brain recovery notice: {error:#}");
    }
    let recovery = format_split_brain_recovery_command(previous_root_state_id);
    eprintln!("seeddesk: {notice}\nTo restore the previous host root state, run:\n  {recovery}");
}

/// Acquire a fresh exclusive `install.lock` and write split-brain recovery
/// markers when no `PreparedAccountRuntime` / `InstalledAccountRuntime` guard
/// is live.
fn record_post_root_switch_failure_unlocked(
    layout: &RuntimeLocations,
    target_root_state_id: &str,
    target_user_runtime_hash: &str,
    previous_root_state_id: &str,
    predecessor_user_runtime_hash: &str,
) {
    record_post_root_switch_failure_unlocked_with(
        layout,
        target_root_state_id,
        target_user_runtime_hash,
        previous_root_state_id,
        predecessor_user_runtime_hash,
        read_current_root_state,
    );
}

fn record_post_root_switch_failure_unlocked_with(
    layout: &RuntimeLocations,
    target_root_state_id: &str,
    target_user_runtime_hash: &str,
    previous_root_state_id: &str,
    predecessor_user_runtime_hash: &str,
    read_root: impl Fn() -> CurrentRootState,
) {
    let _lock = match acquire_install_lock(
        layout,
        LockMode::Exclusive,
        false,
        CrossProcessLockPurpose::LauncherLaunch,
    ) {
        Ok(Ok(lock)) => Some(lock),
        Ok(Err(attempt)) => {
            eprintln!(
                "seeddesk: could not acquire install.lock for split-brain recovery markers: {attempt:?}"
            );
            None
        }
        Err(error) => {
            eprintln!(
                "seeddesk: could not open install.lock for split-brain recovery markers: {error:#}"
            );
            None
        }
    };
    let live_root = read_root();
    record_post_root_switch_failure_locked(
        layout,
        target_root_state_id,
        target_user_runtime_hash,
        previous_root_state_id,
        predecessor_user_runtime_hash,
        &live_root,
    );
}

fn loaded_build_identity(layout: &RuntimeLocations) -> Option<(u64, u64, i64, i64)> {
    let meta = fs::symlink_metadata(layout.resolve(locations::LOADED_BUILD_PATH)).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
}

/// Reconcile a non-zero `systemd-run` exit for `load-saved-build-worker` after a root
/// switch under exclusive `install.lock`. Skips recovery markers only when
/// active `artifact/` proves `commit()` ran during this attempt (fresh nonce,
/// live verified activation receipt, matching active runtime hash) AND
/// `loaded-build.json` was freshly written for `saved build`; avoids duplicate
/// writes/stderr if the worker already recorded matching split-brain markers;
/// writes them otherwise (including root-only switches where `user_runtime_hash`
/// is unchanged).
fn reconcile_detached_worker_failure_with(
    layout: &RuntimeLocations,
    saved_build: &SavedBuildRecord,
    previous_root_state_id: &str,
    predecessor_user_runtime_hash: &str,
    predecessor_nonce: Option<&str>,
    predecessor_loaded_identity: Option<(u64, u64, i64, i64)>,
    read_root: impl Fn() -> CurrentRootState,
) -> bool {
    let _lock = match acquire_install_lock(
        layout,
        LockMode::Exclusive,
        false,
        CrossProcessLockPurpose::LauncherLaunch,
    ) {
        Ok(Ok(lock)) => Some(lock),
        Ok(Err(attempt)) => {
            eprintln!(
                "seeddesk: could not acquire install.lock to reconcile detached worker failure: {attempt:?}"
            );
            None
        }
        Err(error) => {
            eprintln!(
                "seeddesk: could not open install.lock to reconcile detached worker failure: {error:#}"
            );
            None
        }
    };
    let live_root = read_root();
    let current_nonce = read_active_artifact_nonce(layout).ok().flatten();
    let committed_this_attempt = match (predecessor_nonce, current_nonce.as_deref()) {
        (Some(prev), Some(curr)) => curr != prev,
        (None, Some(_)) => true,
        _ => false,
    };
    let current_loaded_identity = loaded_build_identity(layout);
    let loaded_build_fresh =
        current_loaded_identity.is_some() && current_loaded_identity != predecessor_loaded_identity;
    let active_hash = active_user_runtime_hash(layout, true).ok().flatten();
    if live_root.matches_expected(&saved_build.root_state_id)
        && committed_this_attempt
        && loaded_build_fresh
        && layout.verify_activation().is_ok()
        && active_hash.as_deref() == Some(saved_build.user_runtime_hash.as_str())
        && read_loaded_build(layout)
            .ok()
            .flatten()
            .is_some_and(|loaded| {
                loaded.saved_build_id == saved_build.saved_build_id
                    && loaded.matches(&saved_build.user_runtime_hash, &live_root)
            })
    {
        return false;
    }
    let expected_notice =
        format_split_brain_notice(&saved_build.root_state_id, previous_root_state_id);
    let notice_already_present = seeddesk::root_work::login_notice(layout)
        .ok()
        .flatten()
        .is_some_and(|existing| existing == expected_notice);
    let needs_suppress = live_root.matches_expected(&saved_build.root_state_id)
        && is_valid_hex64(&saved_build.root_state_id)
        && is_valid_hex64(predecessor_user_runtime_hash)
        && predecessor_user_runtime_hash != saved_build.user_runtime_hash;
    let suppress_already_present = !needs_suppress
        || read_suppress_ready_record(layout)
            .ok()
            .flatten()
            .is_some_and(|existing| {
                existing.user_runtime_hash == predecessor_user_runtime_hash
                    && existing.root_state_id == saved_build.root_state_id
                    && existing.previous_root_state_id == previous_root_state_id
            });
    if notice_already_present && suppress_already_present {
        return false;
    }
    record_post_root_switch_failure_locked(
        layout,
        &saved_build.root_state_id,
        &saved_build.user_runtime_hash,
        previous_root_state_id,
        predecessor_user_runtime_hash,
        &live_root,
    );
    true
}

fn finalize_committed_saved_build_locked(
    layout: &RuntimeLocations,
    saved_build: &SavedBuildRecord,
    uid: u32,
) -> Result<()> {
    let now = now_utc_rfc3339()?;
    write_loaded_build(
        layout,
        &LoadedBuild {
            version: 1,
            saved_build_id: saved_build.saved_build_id.clone(),
            user_runtime_hash: saved_build.user_runtime_hash.clone(),
            root_state_id: saved_build.root_state_id.clone(),
            build_id: saved_build.build_id.clone(),
            loaded_at: now.clone(),
        },
    )?;
    let _ = remove_suppress_ready_record(layout);
    let _ = seeddesk::root_work::publish_login_notice(layout, "");

    // Lock order: install.lock is held before acquiring installations.lock.
    match acquire_installations_lock(layout, LockMode::Exclusive) {
        Ok((inst_dir, _inst_lock)) => {
            match open_child_directory(&inst_dir, OsStr::new(&saved_build.saved_build_id)) {
                Ok(saved_build_dir) => match read_saved_build_record_at(&saved_build_dir, uid, Some(&saved_build.saved_build_id))
                {
                    Ok(Some(mut record)) => {
                        record.last_ran_at = now;
                        if let Err(error) = write_saved_build_record_at(&saved_build_dir, &record) {
                            eprintln!(
                                "seeddesk: could not update last_ran_at for saved build {}: {error:#}",
                                saved_build.saved_build_id
                            );
                        }
                    }
                    Ok(None) => eprintln!(
                        "seeddesk: saved build {} disappeared before last_ran_at update",
                        saved_build.saved_build_id
                    ),
                    Err(error) => eprintln!(
                        "seeddesk: could not read saved-build.json to update last_ran_at for {}: {error:#}",
                        saved_build.saved_build_id
                    ),
                },
                Err(error) => eprintln!(
                    "seeddesk: saved build {} could not be reopened for last_ran_at update: {error:#}",
                    saved_build.saved_build_id
                ),
            }
        }
        Err(error) => eprintln!(
            "seeddesk: could not lock installations store to update last_ran_at: {error:#}"
        ),
    }
    Ok(())
}

fn pin_and_open_saved_build(
    layout: &RuntimeLocations,
    uid: u32,
    saved_build_id: &str,
    expected_root_state_id: Option<&str>,
) -> Result<(SavedBuildRecord, BTreeMap<PathBuf, File>, HeldFlock)> {
    ensure!(is_valid_hex64(saved_build_id), "invalid saved build id");
    if let Some(expected) = expected_root_state_id {
        ensure!(
            is_valid_root_state_id(expected),
            "invalid --expected-root-state-id"
        );
    }
    let (inst_dir, inst_lock) = acquire_installations_lock(layout, LockMode::Shared)?;
    let (saved_build_dir, load_lock_guard) =
        pin_saved_build_for_load(&inst_dir, saved_build_id, uid)?;
    let saved_build = read_saved_build_record_at(&saved_build_dir, uid, Some(saved_build_id))?
        .with_context(|| format!("saved build {saved_build_id} has no valid saved-build.json"))?;
    if let Some(expected) = expected_root_state_id {
        ensure!(
            expected == saved_build.root_state_id,
            "requested --expected-root-state-id does not match saved build {saved_build_id}"
        );
    }
    let saved_build_artifact_fd = open_child_directory(&saved_build_dir, OsStr::new("artifact"))
        .with_context(|| format!("saved build {saved_build_id} has no artifact directory"))?;
    let open_files = open_clean_artifact_files(&saved_build_artifact_fd, uid)?;
    drop(saved_build_artifact_fd);
    drop(saved_build_dir);
    // Drop installations.lock (Shared) while keeping load_lock_guard (LOCK_SH on .load.lock).
    drop(inst_lock);
    drop(inst_dir);
    Ok((saved_build, open_files, load_lock_guard))
}

fn pin_and_open_saved_build_with_recovery_using(
    layout: &RuntimeLocations,
    uid: u32,
    saved_build_id: &str,
    previous_root_state_id: Option<&str>,
    expected_root_state_id: Option<&str>,
    read_root: impl Fn() -> CurrentRootState,
) -> Result<(SavedBuildRecord, BTreeMap<PathBuf, File>, HeldFlock)> {
    match pin_and_open_saved_build(layout, uid, saved_build_id, expected_root_state_id) {
        Ok(opened) => Ok(opened),
        Err(error) => {
            if let Some(prev) = previous_root_state_id {
                let switched_target = match expected_root_state_id {
                    Some(expected) if is_valid_hex64(expected) && prev != expected => {
                        Some(expected.to_owned())
                    }
                    None => match read_root() {
                        CurrentRootState::Valid(live_id) if live_id != prev => Some(live_id),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(target_root) = switched_target {
                    let predecessor_user_hash = best_effort_predecessor_user_hash(layout, uid);
                    record_post_root_switch_failure_unlocked_with(
                        layout,
                        &target_root,
                        "",
                        prev,
                        &predecessor_user_hash,
                        read_root,
                    );
                }
            }
            Err(error)
        }
    }
}

fn verify_pre_commit_saved_build_state(
    prepared_user_hash: &str,
    saved_build: &SavedBuildRecord,
    live_root: &CurrentRootState,
) -> Result<()> {
    ensure!(
        prepared_user_hash == saved_build.user_runtime_hash,
        "saved build {} changed or failed integrity verification during staging",
        saved_build.saved_build_id
    );
    ensure!(
        live_root.matches_expected(&saved_build.root_state_id),
        "host root state changed concurrently before user-space commit (expected {:?}, observed {:?})",
        saved_build.root_state_id,
        live_root
    );
    Ok(())
}

fn load_saved_build(
    saved_build_id: &str,
    previous_root_state_id: Option<&str>,
    expected_root_state_id: Option<&str>,
) -> Result<()> {
    if let Some(prev) = previous_root_state_id {
        ensure!(
            is_valid_previous_root_state_id(prev),
            "invalid --previous-root-state-id"
        );
    }
    require_account_mode()?;
    let identity = current_account_identity()?;
    let layout = RuntimeLocations::for_account(identity.uid, &identity.home)?;
    let (saved_build, open_files, _load_lock_guard) = pin_and_open_saved_build_with_recovery_using(
        &layout,
        identity.uid,
        saved_build_id,
        previous_root_state_id,
        expected_root_state_id,
        read_current_root_state,
    )?;
    let prev_root = previous_root_state_id.unwrap_or(saved_build.root_state_id.as_str());
    let root_switched =
        !saved_build.root_state_id.is_empty() && prev_root != saved_build.root_state_id;
    let predecessor_user_hash = if root_switched {
        best_effort_predecessor_user_hash(&layout, identity.uid)
    } else {
        String::new()
    };

    let in_live_login = verify_calling_login().is_ok();
    if in_live_login {
        let state = match seeddesk::session_supervisor::broker_state(layout.runtime_directory()) {
            Ok(state) => state,
            Err(error) => {
                if root_switched {
                    record_post_root_switch_failure_unlocked(
                        &layout,
                        &saved_build.root_state_id,
                        &saved_build.user_runtime_hash,
                        prev_root,
                        &predecessor_user_hash,
                    );
                }
                return Err(error)
                    .context("query live session supervisor before loading saved build");
            }
        };
        if !state.ready || state.token == 0 || state.restart_pid != 0 {
            if root_switched {
                record_post_root_switch_failure_unlocked(
                    &layout,
                    &saved_build.root_state_id,
                    &saved_build.user_runtime_hash,
                    prev_root,
                    &predecessor_user_hash,
                );
            }
            bail!(
                "refusing to overwrite the active runtime while the live SeedDesk broker is not ready or another restart is in progress"
            );
        }
        let running_contract =
            match seeddesk::session_supervisor::login_contract(layout.runtime_directory()) {
                Ok(contract) => contract,
                Err(error) => {
                    if root_switched {
                        record_post_root_switch_failure_unlocked(
                            &layout,
                            &saved_build.root_state_id,
                            &saved_build.user_runtime_hash,
                            prev_root,
                            &predecessor_user_hash,
                        );
                    }
                    return Err(error)
                        .context("query running login contract before loading saved build");
                }
            };
        if running_contract
            .is_some_and(|version| saved_build.spoken_login_contracts.contains(&version))
        {
            drop(open_files);
            let bus = match crate::session::login::account_user_manager_bus(
                Path::new(crate::session::login::ACCOUNT_RUNTIME_ROOT),
                identity.uid,
            ) {
                Ok(bus) => bus,
                Err(error) => {
                    if root_switched {
                        record_post_root_switch_failure_unlocked(
                            &layout,
                            &saved_build.root_state_id,
                            &saved_build.user_runtime_hash,
                            prev_root,
                            &predecessor_user_hash,
                        );
                    }
                    return Err(error);
                }
            };
            let predecessor_nonce = read_active_artifact_nonce(&layout).ok().flatten();
            let predecessor_loaded_identity = loaded_build_identity(&layout);
            let controller = layout
                .resolve(locations::SAVED_BUILDS_DIRECTORY)
                .join(saved_build_id)
                .join("artifact")
                .join("seeddeskctl");
            let status = Command::new(seeddesk::SYSTEMD_RUN_PATH)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("XDG_RUNTIME_DIR", format!("/run/user/{}", identity.uid))
                .env(
                    "DBUS_SESSION_BUS_ADDRESS",
                    format!("unix:path={}", bus.display()),
                )
                .stdin(Stdio::null())
                .current_dir("/")
                .args([
                    "--user",
                    "--quiet",
                    "--wait",
                    "--collect",
                    "--service-type=exec",
                    &format!("--unit={WORKER_UNIT_NAME}"),
                    "--property=SyslogIdentifier=seeddesk",
                    "--property=KillMode=control-group",
                    "--",
                ])
                .arg(&controller)
                .arg(CONTROLLER_V1_FLAG)
                .arg("load-saved-build-worker")
                .arg("--saved-build")
                .arg(saved_build_id)
                .arg("--previous-root-state-id")
                .arg(prev_root)
                .arg("--expected-root-state-id")
                .arg(&saved_build.root_state_id)
                .status();
            let status = match status {
                Ok(status) => status,
                Err(error) => {
                    if root_switched {
                        record_post_root_switch_failure_unlocked(
                            &layout,
                            &saved_build.root_state_id,
                            &saved_build.user_runtime_hash,
                            prev_root,
                            &predecessor_user_hash,
                        );
                    }
                    return Err(error).context("start detached saved-build worker via systemd-run");
                }
            };
            if !status.success() {
                if root_switched {
                    let _ = reconcile_detached_worker_failure_with(
                        &layout,
                        &saved_build,
                        prev_root,
                        &predecessor_user_hash,
                        predecessor_nonce.as_deref(),
                        predecessor_loaded_identity,
                        read_current_root_state,
                    );
                }
                bail!(
                    "loading saved build {saved_build_id} failed; see journalctl --user -u {WORKER_UNIT_NAME}"
                );
            }
            return Ok(());
        }
    }

    // In-place next-login path: outside a live SeedDesk login, or inside a live
    // login whose login contract is incompatible with (or unknown to) the target saved build.
    let prepared = match prepare_open_files(
        &open_files,
        &saved_build.build_id,
        Some(SavedBuildMetaInput::from_saved_build(&saved_build)),
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            if root_switched {
                record_post_root_switch_failure_unlocked(
                    &layout,
                    &saved_build.root_state_id,
                    &saved_build.user_runtime_hash,
                    prev_root,
                    &predecessor_user_hash,
                );
            }
            return Err(error);
        }
    };
    let live_root = read_current_root_state();
    if let Err(error) =
        verify_pre_commit_saved_build_state(prepared.user_runtime_hash(), &saved_build, &live_root)
    {
        if root_switched {
            record_post_root_switch_failure_locked(
                &layout,
                &saved_build.root_state_id,
                &saved_build.user_runtime_hash,
                prev_root,
                &predecessor_user_hash,
                &live_root,
            );
        }
        drop(prepared);
        return Err(error);
    }
    let mut installed = match prepared.commit() {
        Ok(installed) => installed,
        Err(error) => {
            if root_switched {
                record_post_root_switch_failure_unlocked(
                    &layout,
                    &saved_build.root_state_id,
                    &saved_build.user_runtime_hash,
                    prev_root,
                    &predecessor_user_hash,
                );
            }
            return Err(error);
        }
    };
    if let Err(error) = installed.layout.publish_activation() {
        match installed.rollback() {
            Ok(()) => {
                if installed.layout.resolve(locations::BROKER_PATH).is_file() {
                    let _ = select_session_program(&installed.layout);
                    let _ = installed.layout.publish_activation();
                }
            }
            Err(rollback_err) => {
                eprintln!(
                    "seeddesk: could not restore previous installed runtime after activation publication failed: {rollback_err:#}"
                );
            }
        }
        if root_switched {
            let live_root = read_current_root_state();
            record_post_root_switch_failure_locked(
                &installed.layout,
                &saved_build.root_state_id,
                &saved_build.user_runtime_hash,
                prev_root,
                &predecessor_user_hash,
                &live_root,
            );
        }
        return Err(error).context("publish activation receipt for loaded saved build");
    }

    finalize_committed_saved_build_locked(&installed.layout, &saved_build, identity.uid)?;
    drop(installed);
    if in_live_login {
        if root_switched {
            println!(
                "Saved build {} (build {}) was installed. The host system package seeddesk-host-install switched immediately; log out and log back in to start the desktop runtime.",
                saved_build.saved_build_id, saved_build.build_id
            );
        } else {
            println!(
                "Saved build {} (build {}) was installed without closing open applications. Log out and log back in for it to take effect.",
                saved_build.saved_build_id, saved_build.build_id
            );
        }
    } else {
        println!(
            "Saved build {} (build {}) is ready and will start on the next SeedDesk login.",
            saved_build.saved_build_id, saved_build.build_id
        );
    }
    Ok(())
}

fn load_saved_build_worker(
    saved_build_id: &str,
    previous_root_state_id: Option<&str>,
    expected_root_state_id: Option<&str>,
) -> Result<()> {
    if let Some(prev) = previous_root_state_id {
        ensure!(
            is_valid_previous_root_state_id(prev),
            "invalid --previous-root-state-id"
        );
    }
    require_account_mode()?;
    let identity = current_account_identity()?;
    let layout = RuntimeLocations::for_account(identity.uid, &identity.home)?;
    let (saved_build, open_files, _load_lock_guard) = pin_and_open_saved_build_with_recovery_using(
        &layout,
        identity.uid,
        saved_build_id,
        previous_root_state_id,
        expected_root_state_id,
        read_current_root_state,
    )?;
    let prev_root = previous_root_state_id.unwrap_or(saved_build.root_state_id.as_str());
    let root_switched =
        !saved_build.root_state_id.is_empty() && prev_root != saved_build.root_state_id;
    let predecessor_user_hash = if root_switched {
        best_effort_predecessor_user_hash(&layout, identity.uid)
    } else {
        String::new()
    };

    let pre_prepare = (|| -> Result<(String, seeddesk::session_supervisor::BrokerState)> {
        layout.verify_activation()?;
        let old_build = crate::generation::protocol::broker_build_identity(&layout)?;
        let original = seeddesk::session_supervisor::broker_state(layout.runtime_directory())?;
        ensure!(
            original.ready && original.token != 0 && original.restart_pid == 0,
            "the registered account broker is not ready to load a saved build"
        );
        Ok((old_build, original))
    })();
    let (old_build, original) = match pre_prepare {
        Ok(pair) => pair,
        Err(error) => {
            if root_switched {
                record_post_root_switch_failure_unlocked(
                    &layout,
                    &saved_build.root_state_id,
                    &saved_build.user_runtime_hash,
                    prev_root,
                    &predecessor_user_hash,
                );
            }
            return Err(error);
        }
    };

    let prepared = match prepare_open_files(
        &open_files,
        &saved_build.build_id,
        Some(SavedBuildMetaInput::from_saved_build(&saved_build)),
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            if root_switched {
                record_post_root_switch_failure_unlocked(
                    &layout,
                    &saved_build.root_state_id,
                    &saved_build.user_runtime_hash,
                    prev_root,
                    &predecessor_user_hash,
                );
            }
            return Err(error);
        }
    };

    // Pre-commit checks run while `prepared` holds exclusive `install.lock`.
    let pre_commit = (|| -> Result<Trial> {
        let live_root = read_current_root_state();
        verify_pre_commit_saved_build_state(
            prepared.user_runtime_hash(),
            &saved_build,
            &live_root,
        )?;
        let current_state = seeddesk::session_supervisor::broker_state(layout.runtime_directory())?;
        ensure!(
            current_state.token == original.token && current_state.restart_pid == 0,
            "the account broker changed while staging the saved build"
        );
        Trial::open(layout.runtime_directory(), original.token)
    })();
    let mut trial = match pre_commit {
        Ok(trial) => trial,
        Err(error) => {
            if root_switched {
                let live_root = read_current_root_state();
                record_post_root_switch_failure_locked(
                    &layout,
                    &saved_build.root_state_id,
                    &saved_build.user_runtime_hash,
                    prev_root,
                    &predecessor_user_hash,
                    &live_root,
                );
            }
            drop(prepared);
            return Err(error);
        }
    };

    let mut installed = match prepared.commit() {
        Ok(installed) => installed,
        Err(error) => {
            drop(trial);
            if root_switched {
                record_post_root_switch_failure_unlocked(
                    &layout,
                    &saved_build.root_state_id,
                    &saved_build.user_runtime_hash,
                    prev_root,
                    &predecessor_user_hash,
                );
            }
            return Err(error);
        }
    };

    let layout = installed.layout.clone();
    let mut restart_requested = false;
    let result = (|| {
        layout.publish_activation()?;
        restart_requested = true;
        let token = seeddesk::session_supervisor::restart_broker(layout.runtime_directory())?;
        wait_for_build_observing(&layout, &saved_build.build_id, Some(token), || {
            trial.failure()
        })
    })();

    if let Err(error) = result {
        let mut failures = Vec::new();
        let holder_waiting = trial.holder_waiting();
        if let Err(err) = layout.withdraw_activation() {
            failures.push(format!("withdraw activation: {err:#}"));
        }
        let restore_ok = match installed.rollback() {
            Ok(()) => true,
            Err(err) => {
                failures.push(format!("restore installed build: {err:#}"));
                false
            }
        };
        let mut published_ok = false;
        if restore_ok {
            match layout.publish_activation() {
                Ok(()) => published_ok = true,
                Err(err) => failures.push(format!("publish restored activation: {err:#}")),
            }
        }
        // Write split-brain markers before trial.restored() and predecessor restart under held
        // install.lock.
        if root_switched {
            let live_root = read_current_root_state();
            record_post_root_switch_failure_locked(
                &layout,
                &saved_build.root_state_id,
                &saved_build.user_runtime_hash,
                prev_root,
                &predecessor_user_hash,
                &live_root,
            );
        }
        if published_ok {
            if let Err(err) = trial.restored() {
                failures.push(format!("release restart trial: {err:#}"));
            }
        }
        drop(trial);
        let failure_detail = if failures.is_empty() {
            String::new()
        } else {
            format!("; {}", failures.join("; "))
        };
        if !published_ok {
            return Err(error).context(format!(
                "loading saved build {} failed and the previous build could not be restored{failure_detail}",
                saved_build.saved_build_id
            ));
        }
        let mut previous = None;
        if restart_after_rollback(
            restart_requested,
            holder_waiting,
            seeddesk::session_supervisor::broker_state(layout.runtime_directory())
                .is_ok_and(|state| state.ready),
        ) {
            previous =
                seeddesk::session_supervisor::restart_broker(layout.runtime_directory()).ok();
        }
        wait_for_build(&layout, &old_build, previous)
            .context("restore the previous account broker after failed saved-build load")?;
        return Err(error).context(if restart_requested {
            format!(
                "saved build {} failed to reach readiness; the previous build was restored locked{failure_detail}",
                saved_build.saved_build_id
            )
        } else {
            format!(
                "saved build {} was refused before SeedDesk restarted; the previous build stays running{failure_detail}",
                saved_build.saved_build_id
            )
        });
    }

    // Readiness succeeded! Still holding `installed` (install.lock Exclusive)
    // and `_load_lock_guard` (.load.lock Shared): update loaded-build.json,
    // clear split-brain state, and refresh last_ran_at before dropping locks.
    finalize_committed_saved_build_locked(&layout, &saved_build, identity.uid)?;
    drop(trial);
    drop(installed);
    println!(
        "Account SeedDesk is ready with saved build {} (build {})",
        saved_build.saved_build_id, saved_build.build_id
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk::{
        runtime_installation::{prepare_storage, write_private_file},
        saved_builds::SavedBuildMeta,
    };
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    fn seed_active_artifact(
        layout: &RuntimeLocations,
        build_id: &str,
        nonce: &str,
        broker_bytes: &[u8],
        write_meta: bool,
    ) -> String {
        prepare_storage(layout).unwrap();
        let artifact = layout.resolve(locations::ARTIFACT_DIRECTORY);
        let _ = fs::remove_dir_all(&artifact);
        fs::create_dir_all(artifact.join("xserver")).unwrap();
        fs::create_dir_all(artifact.join("session")).unwrap();
        fs::set_permissions(&artifact, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(artifact.join("xserver"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(artifact.join("session"), fs::Permissions::from_mode(0o700)).unwrap();
        let broker_image = if broker_bytes.is_empty() {
            seeddesk::build_identity::stamped_executable_image(build_id)
        } else {
            broker_bytes.to_vec()
        };
        for (rel, bytes) in [
            ("seeddesk", broker_image.as_slice()),
            ("seeddeskctl", b"ctl-bytes".as_slice()),
            ("seeddesk-desktop", b"desktop-bytes".as_slice()),
            ("seeddesk-renderer", b"renderer-bytes".as_slice()),
            ("sdscheduler", b"sched-bytes".as_slice()),
            ("xserver/Xwayland", b"xwayland-bytes".as_slice()),
            (
                "session/seeddesk-session",
                b"excluded-session-copy".as_slice(),
            ),
        ] {
            let path = artifact.join(rel);
            seeddesk_atomic_file::write(&path, bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
        }
        write_private_file(artifact.join(locations::ACCOUNT_ARTIFACT_NONCE_NAME), nonce).unwrap();
        let uid = layout.uid();
        let user_hash = hash_clean_artifact_dir(&artifact, uid).unwrap();
        if write_meta {
            let meta = SavedBuildMeta {
                version: 1,
                user_runtime_hash: user_hash.clone(),
                build_id: build_id.to_owned(),
                commit_subject: "test subject".into(),
                acceptance: Acceptance::Gated,
                spoken_login_contracts: vec![1],
            };
            write_private_file(
                artifact.join(locations::ACCOUNT_SAVED_BUILD_META_NAME),
                serde_json::to_vec(&meta).unwrap(),
            )
            .unwrap();
        }
        user_hash
    }

    #[test]
    fn controller_v1_cli_parses_empty_pending_and_hex_root_ids() {
        let saved_build_id = "a".repeat(64);
        let prev_id = "b".repeat(64);
        let parsed = SavedBuildControllerV1Cli::try_parse_from([
            "seeddeskctl",
            "verify-saved-build",
            "--saved-build",
            &saved_build_id,
        ])
        .unwrap();
        assert_eq!(
            parsed.command,
            SavedBuildControllerV1Command::VerifySavedBuild {
                saved_build: saved_build_id.clone()
            }
        );

        for prev in ["", "pending", prev_id.as_str()] {
            let parsed = SavedBuildControllerV1Cli::try_parse_from([
                "seeddeskctl",
                "load-saved-build",
                "--saved-build",
                &saved_build_id,
                "--previous-root-state-id",
                prev,
                "--expected-root-state-id",
                "",
            ])
            .unwrap();
            assert_eq!(
                parsed.command,
                SavedBuildControllerV1Command::LoadSavedBuild {
                    saved_build: saved_build_id.clone(),
                    previous_root_state_id: Some(prev.to_owned()),
                    expected_root_state_id: Some(String::new()),
                }
            );
        }
    }

    #[test]
    fn record_ready_build_persists_once_updates_last_ran_at_and_handles_fallback_and_corrupt_dest()
    {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        let build_id = "0123456789abcdef0123456789abcdef01234567";
        let nonce = "0123456789abcdef0123456789abcdef";
        let root_id = "c".repeat(64);
        let user_hash = seed_active_artifact(&layout, build_id, nonce, &[], true);
        let saved_build_id = compute_saved_build_id(&user_hash, &root_id).unwrap();

        let notified = RefCell::new(Vec::new());
        record_ready_build_with(
            &layout,
            uid,
            nonce,
            &root_id,
            || CurrentRootState::Valid(root_id.clone()),
            |id| notified.borrow_mut().push(id.to_owned()),
        )
        .unwrap();
        assert_eq!(notified.borrow().as_slice(), std::slice::from_ref(&root_id));
        let saved_build_dir = open_directory(
            &layout
                .resolve(locations::SAVED_BUILDS_DIRECTORY)
                .join(&saved_build_id),
        )
        .unwrap();
        let first_record = read_saved_build_record_at(&saved_build_dir, uid, Some(&saved_build_id))
            .unwrap()
            .unwrap();
        assert_eq!(first_record.build_id, build_id);
        assert_eq!(first_record.commit_subject, "test subject");
        assert_eq!(first_record.acceptance, Acceptance::Gated);
        assert!(
            !layout
                .resolve(locations::SAVED_BUILDS_DIRECTORY)
                .join(&saved_build_id)
                .join("artifact/session/seeddesk-session")
                .exists(),
            "excluded session program must not be copied into saved build"
        );
        // Modify first_ran_at slightly older so repeat boot proves preservation.
        let mut aged = first_record.clone();
        aged.first_ran_at = "2026-01-01T00:00:00Z".into();
        aged.last_ran_at = "2026-01-01T00:00:00Z".into();
        write_saved_build_record_at(&saved_build_dir, &aged).unwrap();
        drop(saved_build_dir);

        // Repeat boot via fast path keeps first_ran_at and refreshes last_ran_at.
        record_ready_build_with(
            &layout,
            uid,
            nonce,
            &root_id,
            || CurrentRootState::Valid(root_id.clone()),
            |id| notified.borrow_mut().push(id.to_owned()),
        )
        .unwrap();
        let saved_build_dir = open_directory(
            &layout
                .resolve(locations::SAVED_BUILDS_DIRECTORY)
                .join(&saved_build_id),
        )
        .unwrap();
        let refreshed = read_saved_build_record_at(&saved_build_dir, uid, Some(&saved_build_id))
            .unwrap()
            .unwrap();
        assert_eq!(refreshed.first_ran_at, "2026-01-01T00:00:00Z");
        assert_ne!(refreshed.last_ran_at, "2026-01-01T00:00:00Z");
        drop(saved_build_dir);

        // Corrupt the destination saved build directory and remove `.saved-build-meta.json`
        // to test fallback-hash path + corrupt `<saved_build_id>` replacement without ENOTEMPTY.
        fs::remove_file(
            layout
                .resolve(locations::ARTIFACT_DIRECTORY)
                .join(locations::ACCOUNT_SAVED_BUILD_META_NAME),
        )
        .unwrap();
        fs::remove_file(
            layout
                .resolve(locations::SAVED_BUILDS_DIRECTORY)
                .join(&saved_build_id)
                .join("saved-build.json"),
        )
        .unwrap();
        record_ready_build_with(
            &layout,
            uid,
            nonce,
            &root_id,
            || CurrentRootState::Valid(root_id.clone()),
            |_| {},
        )
        .unwrap();
        let saved_build_dir = open_directory(
            &layout
                .resolve(locations::SAVED_BUILDS_DIRECTORY)
                .join(&saved_build_id),
        )
        .unwrap();
        let repaired = read_saved_build_record_at(&saved_build_dir, uid, Some(&saved_build_id))
            .unwrap()
            .unwrap();
        assert_eq!(repaired.build_id, build_id);
        assert_eq!(repaired.acceptance, Acceptance::Unknown);
    }

    #[test]
    fn record_ready_build_honors_split_brain_suppress_and_clears_only_mismatching_prefix() {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        let build_id = "0123456789abcdef0123456789abcdef01234567";
        let nonce = "fedcba9876543210fedcba9876543210";
        let target_root = "d".repeat(64);
        let prev_root = "e".repeat(64);
        let user_hash = seed_active_artifact(&layout, build_id, nonce, &[], true);
        let saved_build_id = compute_saved_build_id(&user_hash, &target_root).unwrap();

        // Matching suppress marker prevents recording and op 8 while staying on disk.
        write_suppress_ready_record(
            &layout,
            &SuppressReadyRecord {
                version: 1,
                user_runtime_hash: user_hash.clone(),
                root_state_id: target_root.clone(),
                previous_root_state_id: prev_root.clone(),
            },
        )
        .unwrap();
        let split_notice = format_split_brain_notice(&target_root, &prev_root);
        seeddesk::root_work::publish_login_notice(&layout, &split_notice).unwrap();

        let called_op8 = std::cell::Cell::new(false);
        record_ready_build_with(
            &layout,
            uid,
            nonce,
            &target_root,
            || CurrentRootState::Valid(target_root.clone()),
            |_| called_op8.set(true),
        )
        .unwrap();
        assert!(!called_op8.get());
        assert!(!layout
            .resolve(locations::SAVED_BUILDS_DIRECTORY)
            .join(&saved_build_id)
            .exists());
        assert!(read_suppress_ready_record(&layout).unwrap().is_some());

        // Now root moved back to prev_root -> mismatching suppress marker IS removed
        // and split-brain notice IS cleared, while the saved build for prev_root is recorded!
        let restored_saved_build_id = compute_saved_build_id(&user_hash, &prev_root).unwrap();
        record_ready_build_with(
            &layout,
            uid,
            nonce,
            &prev_root,
            || CurrentRootState::Valid(prev_root.clone()),
            |_| called_op8.set(true),
        )
        .unwrap();
        assert!(called_op8.get());
        assert!(layout
            .resolve(locations::SAVED_BUILDS_DIRECTORY)
            .join(&restored_saved_build_id)
            .is_dir());
        assert!(read_suppress_ready_record(&layout).unwrap().is_none());
        assert!(seeddesk::root_work::login_notice(&layout)
            .unwrap()
            .is_none());

        // Unrelated Refresh::prepare notice is preserved even when a stale suppress
        // marker is removed.
        let unrelated = "Host setup needs attention. Run sudo make run-fast.";
        seeddesk::root_work::publish_login_notice(&layout, unrelated).unwrap();
        write_suppress_ready_record(
            &layout,
            &SuppressReadyRecord {
                version: 1,
                user_runtime_hash: "1".repeat(64),
                root_state_id: target_root,
                previous_root_state_id: prev_root.clone(),
            },
        )
        .unwrap();
        record_ready_build_with(
            &layout,
            uid,
            nonce,
            &prev_root,
            || CurrentRootState::Valid(prev_root.clone()),
            |_| {},
        )
        .unwrap();
        assert!(read_suppress_ready_record(&layout).unwrap().is_none());
        assert_eq!(
            seeddesk::root_work::login_notice(&layout)
                .unwrap()
                .as_deref(),
            Some(unrelated)
        );
    }

    #[test]
    fn post_root_switch_failure_writes_suppress_only_for_distinct_runtime_and_live_target_root() {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        prepare_storage(&layout).unwrap();
        let target_root = "a".repeat(64);
        let prev_root = "b".repeat(64);
        let pred_hash = "1".repeat(64);
        let target_hash = "2".repeat(64);

        // When live root != Valid(target), do not write bogus suppress marker,
        // still publish visible recovery notice.
        record_post_root_switch_failure_locked(
            &layout,
            &target_root,
            &target_hash,
            &prev_root,
            &pred_hash,
            &CurrentRootState::Pending,
        );
        assert!(read_suppress_ready_record(&layout).unwrap().is_none());
        let notice = seeddesk::root_work::login_notice(&layout).unwrap().unwrap();
        assert!(notice.starts_with(saved_builds::SPLIT_BRAIN_PREFIX));
        assert!(notice.contains(&prev_root));

        // When predecessor_hash == target_hash (root-only switch), no hybrid pair exists.
        record_post_root_switch_failure_locked(
            &layout,
            &target_root,
            &target_hash,
            "pending",
            &target_hash,
            &CurrentRootState::Valid(target_root.clone()),
        );
        assert!(read_suppress_ready_record(&layout).unwrap().is_none());
        let notice = seeddesk::root_work::login_notice(&layout).unwrap().unwrap();
        assert!(notice.contains("sudo make run-fast"));

        // Distinct hashes with live Valid(target) writes suppress-ready-record.json.
        record_post_root_switch_failure_locked(
            &layout,
            &target_root,
            &target_hash,
            &prev_root,
            &pred_hash,
            &CurrentRootState::Valid(target_root.clone()),
        );
        let suppress = read_suppress_ready_record(&layout).unwrap().unwrap();
        assert_eq!(suppress.user_runtime_hash, pred_hash);
        assert_eq!(suppress.root_state_id, target_root);
        assert_eq!(suppress.previous_root_state_id, prev_root);
    }

    #[test]
    fn finalize_committed_saved_build_writes_loaded_pin_clears_split_brain_and_updates_last_ran_at()
    {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        let user_hash = "5".repeat(64);
        let root_id = "6".repeat(64);
        let saved_build_id = compute_saved_build_id(&user_hash, &root_id).unwrap();
        let (inst_dir, inst_lock) =
            acquire_installations_lock(&layout, LockMode::Exclusive).unwrap();
        let saved_build_dir =
            create_child_directory(&inst_dir, OsStr::new(&saved_build_id), 0o700).unwrap();
        let record = SavedBuildRecord {
            version: 1,
            saved_build_id: saved_build_id.clone(),
            user_runtime_hash: user_hash.clone(),
            root_state_id: root_id.clone(),
            first_ran_at: "2026-01-01T00:00:00Z".into(),
            last_ran_at: "2026-01-01T00:00:00Z".into(),
            build_id: "0123456789abcdef0123456789abcdef01234567".into(),
            commit_subject: "loaded".into(),
            acceptance: Acceptance::Gated,
            spoken_login_contracts: vec![1],
        };
        write_saved_build_record_at(&saved_build_dir, &record).unwrap();
        drop(saved_build_dir);
        drop(inst_lock);
        drop(inst_dir);

        write_suppress_ready_record(
            &layout,
            &SuppressReadyRecord {
                version: 1,
                user_runtime_hash: "7".repeat(64),
                root_state_id: root_id.clone(),
                previous_root_state_id: String::new(),
            },
        )
        .unwrap();
        seeddesk::root_work::publish_login_notice(&layout, "stale notice").unwrap();

        finalize_committed_saved_build_locked(&layout, &record, uid).unwrap();
        let loaded = read_loaded_build(&layout).unwrap().unwrap();
        assert_eq!(loaded.saved_build_id, saved_build_id);
        assert_eq!(loaded.user_runtime_hash, user_hash);
        assert_eq!(loaded.root_state_id, root_id);
        assert!(read_suppress_ready_record(&layout).unwrap().is_none());
        assert!(seeddesk::root_work::login_notice(&layout)
            .unwrap()
            .is_none());
        let saved_build_dir = open_directory(
            &layout
                .resolve(locations::SAVED_BUILDS_DIRECTORY)
                .join(&saved_build_id),
        )
        .unwrap();
        let updated = read_saved_build_record_at(&saved_build_dir, uid, Some(&saved_build_id))
            .unwrap()
            .unwrap();
        assert_eq!(updated.first_ran_at, "2026-01-01T00:00:00Z");
        assert_ne!(updated.last_ran_at, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn corrupt_suppress_ready_record_fails_closed_in_both_record_phases() {
        for with_meta in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let uid = unsafe { libc::geteuid() };
            let layout = RuntimeLocations::test_account(uid, home.path());
            let build_id = "0123456789abcdef0123456789abcdef01234567";
            let nonce = "0123456789abcdef0123456789abcdef";
            let root_id = "c".repeat(64);
            let user_hash = seed_active_artifact(&layout, build_id, nonce, &[], with_meta);
            let saved_build_id = compute_saved_build_id(&user_hash, &root_id).unwrap();
            let suppress_path = layout.resolve(locations::SUPPRESS_READY_RECORD_PATH);
            write_private_file(&suppress_path, b"{corrupt").unwrap();

            let notified = RefCell::new(Vec::new());
            record_ready_build_with(
                &layout,
                uid,
                nonce,
                &root_id,
                || CurrentRootState::Valid(root_id.clone()),
                |id| notified.borrow_mut().push(id.to_owned()),
            )
            .unwrap();
            assert!(
                notified.borrow().is_empty(),
                "op 8 must not fire on corrupt suppress marker (with_meta={with_meta})"
            );
            assert!(
                !layout
                    .resolve(locations::SAVED_BUILDS_DIRECTORY)
                    .join(&saved_build_id)
                    .exists(),
                "saved build must not be persisted on corrupt suppress marker (with_meta={with_meta})"
            );
            assert!(
                suppress_path.is_file(),
                "corrupt suppress marker must stay untouched"
            );
        }
    }

    #[test]
    fn early_pin_failure_and_detached_worker_failure_record_post_root_switch_recovery() {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = RuntimeLocations::test_account(uid, home.path());
        let build_id = "0123456789abcdef0123456789abcdef01234567";
        let nonce = "0123456789abcdef0123456789abcdef";
        let prev_root = "b".repeat(64);
        let target_root = "a".repeat(64);
        let pred_hash = seed_active_artifact(&layout, build_id, nonce, &[], true);
        let missing_saved_build = "9".repeat(64);

        // 1. Early `pin_and_open_saved_build` failure after root switch writes both
        // suppress-ready-record.json and login-build-notice-v1.
        let err = pin_and_open_saved_build_with_recovery_using(
            &layout,
            uid,
            &missing_saved_build,
            Some(&prev_root),
            Some(&target_root),
            || CurrentRootState::Valid(target_root.clone()),
        );
        assert!(err.is_err());
        let suppress = read_suppress_ready_record(&layout).unwrap().unwrap();
        assert_eq!(suppress.user_runtime_hash, pred_hash);
        assert_eq!(suppress.root_state_id, target_root);
        assert_eq!(suppress.previous_root_state_id, prev_root);
        let notice = seeddesk::root_work::login_notice(&layout).unwrap().unwrap();
        assert!(notice.starts_with(saved_builds::SPLIT_BRAIN_PREFIX));
        assert!(notice.contains(&prev_root));

        // 2. Root-only switch failure (`predecessor_user_hash == saved_build.user_runtime_hash`):
        // must still publish login-build-notice-v1 and return true.
        remove_suppress_ready_record(&layout).unwrap();
        seeddesk::root_work::publish_login_notice(&layout, "").unwrap();
        let root_only_saved_build = SavedBuildRecord {
            version: 1,
            saved_build_id: compute_saved_build_id(&pred_hash, &target_root).unwrap(),
            user_runtime_hash: pred_hash.clone(),
            root_state_id: target_root.clone(),
            first_ran_at: "2026-01-01T00:00:00Z".into(),
            last_ran_at: "2026-01-01T00:00:00Z".into(),
            build_id: build_id.into(),
            commit_subject: "root-only".into(),
            acceptance: Acceptance::Gated,
            spoken_login_contracts: vec![1],
        };
        assert!(reconcile_detached_worker_failure_with(
            &layout,
            &root_only_saved_build,
            &prev_root,
            &pred_hash,
            Some(nonce),
            None,
            || CurrentRootState::Valid(target_root.clone()),
        ));
        assert!(read_suppress_ready_record(&layout).unwrap().is_none());
        assert!(seeddesk::root_work::login_notice(&layout)
            .unwrap()
            .unwrap()
            .contains(&prev_root));
        // Calling a second time avoids duplicate writes/stderr once matching markers exist.
        assert!(!reconcile_detached_worker_failure_with(
            &layout,
            &root_only_saved_build,
            &prev_root,
            &pred_hash,
            Some(nonce),
            None,
            || CurrentRootState::Valid(target_root.clone()),
        ));

        // 3. Stale `loaded-build.json` matching target `saved_build_id` while active
        // `artifact/` still holds a DIFFERENT predecessor hash must NOT suppress
        // split-brain recovery markers.
        seeddesk::root_work::publish_login_notice(&layout, "").unwrap();
        let other_target_hash = "d".repeat(64);
        let other_saved_build = SavedBuildRecord {
            version: 1,
            saved_build_id: compute_saved_build_id(&other_target_hash, &target_root).unwrap(),
            user_runtime_hash: other_target_hash.clone(),
            root_state_id: target_root.clone(),
            first_ran_at: "2026-01-01T00:00:00Z".into(),
            last_ran_at: "2026-01-01T00:00:00Z".into(),
            build_id: build_id.into(),
            commit_subject: "stale-pin-different-hash".into(),
            acceptance: Acceptance::Gated,
            spoken_login_contracts: vec![1],
        };
        write_loaded_build(
            &layout,
            &LoadedBuild {
                version: 1,
                saved_build_id: other_saved_build.saved_build_id.clone(),
                user_runtime_hash: other_saved_build.user_runtime_hash.clone(),
                root_state_id: other_saved_build.root_state_id.clone(),
                build_id: build_id.into(),
                loaded_at: "2026-11-29T00:00:00Z".into(),
            },
        )
        .unwrap();
        let stale_other_identity = loaded_build_identity(&layout);
        assert!(reconcile_detached_worker_failure_with(
            &layout,
            &other_saved_build,
            &prev_root,
            &pred_hash,
            Some(nonce),
            stale_other_identity,
            || CurrentRootState::Valid(target_root.clone()),
        ));
        let suppress = read_suppress_ready_record(&layout).unwrap().unwrap();
        assert_eq!(suppress.user_runtime_hash, pred_hash);
        assert_eq!(suppress.root_state_id, target_root);
        assert!(seeddesk::root_work::login_notice(&layout)
            .unwrap()
            .unwrap()
            .contains(&prev_root));

        // 4. Stale `loaded-build.json` on a root-only switch: even with a fresh artifact nonce
        //    (post-commit crash before activation or rollback), an unchanged `loaded-build.json`
        //    identity must still trigger recovery.
        remove_suppress_ready_record(&layout).unwrap();
        seeddesk::root_work::publish_login_notice(&layout, "").unwrap();
        write_loaded_build(
            &layout,
            &LoadedBuild {
                version: 1,
                saved_build_id: root_only_saved_build.saved_build_id.clone(),
                user_runtime_hash: root_only_saved_build.user_runtime_hash.clone(),
                root_state_id: root_only_saved_build.root_state_id.clone(),
                build_id: build_id.into(),
                loaded_at: "2026-11-29T00:00:00Z".into(),
            },
        )
        .unwrap();
        let stale_root_only_identity = loaded_build_identity(&layout);
        let fresh_nonce = "fedcba9876543210fedcba9876543210";
        write_private_file(
            layout
                .resolve(locations::ARTIFACT_DIRECTORY)
                .join(locations::ACCOUNT_ARTIFACT_NONCE_NAME),
            fresh_nonce,
        )
        .unwrap();
        // Scenario A: activation withdrawn (post-commit crash before publish_activation).
        assert!(reconcile_detached_worker_failure_with(
            &layout,
            &root_only_saved_build,
            &prev_root,
            &pred_hash,
            Some(nonce),
            stale_root_only_identity,
            || CurrentRootState::Valid(target_root.clone()),
        ));
        assert!(seeddesk::root_work::login_notice(&layout)
            .unwrap()
            .unwrap()
            .contains(&prev_root));
        // Scenario B: activation published (e.g. after rollback), but `loaded-build.json`
        // was never freshly written during this attempt.
        seeddesk::root_work::publish_login_notice(&layout, "").unwrap();
        layout.publish_activation().unwrap();
        assert!(reconcile_detached_worker_failure_with(
            &layout,
            &root_only_saved_build,
            &prev_root,
            &pred_hash,
            Some(nonce),
            stale_root_only_identity,
            || CurrentRootState::Valid(target_root.clone()),
        ));
        assert!(seeddesk::root_work::login_notice(&layout)
            .unwrap()
            .unwrap()
            .contains(&prev_root));

        // 5. Genuine worker finalization: fresh artifact nonce, live verified
        // activation receipt, matching active hash, AND freshly replaced
        // `loaded-build.json` -> reconcile skips split-brain markers.
        seeddesk::root_work::publish_login_notice(&layout, "").unwrap();
        write_loaded_build(
            &layout,
            &LoadedBuild {
                version: 1,
                saved_build_id: root_only_saved_build.saved_build_id.clone(),
                user_runtime_hash: root_only_saved_build.user_runtime_hash.clone(),
                root_state_id: root_only_saved_build.root_state_id.clone(),
                build_id: build_id.into(),
                loaded_at: "2026-11-29T00:01:00Z".into(),
            },
        )
        .unwrap();
        assert_ne!(loaded_build_identity(&layout), stale_root_only_identity);
        assert!(!reconcile_detached_worker_failure_with(
            &layout,
            &root_only_saved_build,
            &prev_root,
            &pred_hash,
            Some(nonce),
            stale_root_only_identity,
            || CurrentRootState::Valid(target_root.clone()),
        ));
        assert!(seeddesk::root_work::login_notice(&layout)
            .unwrap()
            .is_none());
    }

    #[test]
    fn verify_required_executables_accounts_for_generation_and_session_staging_duplication() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = BTreeMap::new();
        for (rel, len) in [
            ("sdscheduler", 10usize),
            ("seeddesk", 20),
            ("seeddeskctl", 100),
            ("seeddesk-desktop", 200),
            ("seeddesk-renderer", 300),
            ("xserver/Xwayland", 40),
            ("applications/settings", 400),
        ] {
            let path = dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(&path, vec![b'x'; len]).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
            files.insert(PathBuf::from(rel), File::open(&path).unwrap());
        }
        let peak = verify_required_executables_in_open_files(&files).unwrap();
        // Raw total: 10+20+100+200+300+40+400 = 1070.
        // Duplicated in staging: 100+200+300+400 = 1000. Peak = 2070.
        assert_eq!(peak, 2070);
    }
}
