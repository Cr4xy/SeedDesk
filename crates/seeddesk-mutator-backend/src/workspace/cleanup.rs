//! Crash-durable archived-workspace and empty-chat cleanup.

use crate::mixed_agent_ended_message;
use crate::open_chat_log;
use crate::pinned_directory_path;
use crate::read_frontend_draft_file;
use crate::sync_directory;
use crate::transcript_stage_may_publish_identity;
use crate::validate_chat_identity;
use crate::AgentModel;
use crate::ChatProcessExclusion;
use crate::ChatStore;
use crate::EmptyChatDeletionState;
use crate::PreparedMessagesRead;
use crate::Speaker;
use crate::WorkspaceLifecycleClaim;
use crate::CHAT_ATTACHMENT_DIRECTORY_NAME;
use crate::EMPTY_CHAT_DELETION_COMMITTED;
use crate::FRONTEND_DRAFT_FILE_PREFIX;
use crate::FRONTEND_DRAFT_FILE_SUFFIX;
use crate::FRONTEND_DRAFT_V2_FILE_PREFIX;
use crate::MIXED_HISTORY_ATTACHMENT_NAME;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    remove_lock_provenance_at, CrossProcessLockPurpose, HeldFlock,
};
use seeddesk_workflow::worktree_storage::removal::{
    self as workspace_entries, make_tree_removable,
};
use std::{
    ffi::OsStr,
    fs::{self},
    io::{self},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use super::command::{
    bounded_command_output_with_descriptors, AuxiliaryDescriptors,
    MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
};
use super::copy::{
    open_pinned_workspace_directory, read_pinned_workspace_directory, remove_workspace_entry,
};
use super::directory::directory_is_worktree;
use super::git::{checkout_git_status, checkout_git_stdout, WORKSPACE_GIT_COMMAND_TIMEOUT};
use super::model::{ChatWorkspace, SEEDDESK_REPOSITORY_NAME};
use super::paths::require_owned_real_directory;
use super::storage::AGENT_CACHE_STORE_DIRECTORY_NAME;

/// Limits one cleanup attempt's sidecar draft scan, never total retained chats. Hitting the entry
/// bound preserves the chat; running out of time under load decides nothing and leaves deletion
/// pending for a later pass.
pub(super) const MAX_EMPTY_CHAT_DRAFT_DIRECTORY_SCANS: usize = 65_536;
pub(super) const MAX_EMPTY_CHAT_DRAFT_SCAN_TIME: Duration = Duration::from_millis(100);
/// The only transcript message deletion may write in an empty single-agent chat; cleanup matches
/// this exact sentence so stopping to quiesce the workspace does not turn the chat into an archive
/// entry.
pub const EMPTY_CHAT_STOPPED_MESSAGE: &str =
    "You stopped this chat's agent and every process it had launched. \
     Write to this chat to take its recorded conversation up again.";

/// Removes a dormant archived chat's checkout, caches, build proof, and VM state while keeping its
/// branch (and user/agent files beside worktrees) for restore. Caller must hold the exclusive
/// ownership claim throughout so the absent-agent condition cannot race another window.
pub struct ArchivedWorkspaceRemoval<'a> {
    pub canonical_root: &'a Path,
    pub identity: &'a str,
    pub path: &'a Path,
    pub branch: &'a str,
    pub base_branch: &'a str,
    pub base_oid: &'a str,
    /// Whether the chat has the workspace layout, whose directory holds its
    /// worktrees beside the person's own files, rather than being the
    /// checkout itself, as a chat from before workspaces is.
    pub worktrees_on_demand: bool,
    pub process_exclusion: &'a ChatProcessExclusion,
    pub lifecycle: &'a WorkspaceLifecycleClaim,
}

fn clear_archived_workspace_artifacts(
    common_git_directory: &Path,
    identity: &str,
    canonical_root: &Path,
    leases: &[&HeldFlock],
) -> Result<()> {
    seeddesk_workflow::worktree_storage::artifacts::clear_chat_artifacts_with_worktrees(
        common_git_directory,
        identity,
        |path| {
            // Delete worktree files without following symlinks before running Git so Git never
            // enters an untrusted dir.
            if path.try_exists()? {
                make_tree_removable(path)?;
                fs::remove_dir_all(path).with_context(|| {
                    format!("retire archived soak member worktree {}", path.display())
                })?;
            }
            remove_absent_worktree_metadata(canonical_root, path, leases)?;
            Ok(())
        },
    )
}

fn validate_removal_checkout(
    canonical_root: &Path,
    common: &Path,
    checkout: &Path,
    branch: &str,
    leases: &[&HeldFlock],
) -> Result<bool> {
    let intact = seeddesk_workflow::worktree_storage::removal::validate_checkout_identity(
        checkout,
        common,
        branch,
        |command| {
            let mut command = command.into_command();
            let output = bounded_command_output_with_descriptors(
                &mut command,
                "inspect archived chat checkout identity",
                WORKSPACE_GIT_COMMAND_TIMEOUT,
                MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
                AuxiliaryDescriptors::leases(leases),
            )?;
            Ok(output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
        },
    )?;
    ensure!(!intact || registered_worktree(canonical_root, checkout, leases)?,
        "The archived chat's SeedDesk checkout still has a Git identity but is no longer registered and was kept.");
    Ok(intact)
}

pub fn remove_archived_chat_workspace(removal: ArchivedWorkspaceRemoval<'_>) -> Result<bool> {
    let ArchivedWorkspaceRemoval {
        canonical_root,
        identity,
        path,
        branch,
        base_branch,
        base_oid,
        worktrees_on_demand,
        process_exclusion,
        lifecycle,
    } = removal;
    let (canonical_root, common_git_directory, _) =
        ChatWorkspace::recorded_location(canonical_root, identity, path, branch)?;
    let inherited_leases = [&process_exclusion.file, &lifecycle.file];
    let path_present = match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect archived workspace {}", path.display()))
        }
    };

    let identity_checkout = if directory_is_worktree(path) {
        path.to_owned()
    } else {
        path.join(SEEDDESK_REPOSITORY_NAME)
    };
    validate_removal_checkout(
        &canonical_root,
        &common_git_directory,
        &identity_checkout,
        branch,
        &inherited_leases,
    )?;

    // Archive state, the ownership/process fence, and the lifecycle claim are
    // the authority for artifact retirement. Do this even when an older
    // Mutator already removed the checkout but stranded its large stores.
    clear_archived_workspace_artifacts(
        &common_git_directory,
        identity,
        &canonical_root,
        &inherited_leases,
    )?;

    let quarantine_cell_removed = if let Some(storage) =
        crate::store::existing_quarantine_storage_directory(&canonical_root)?
    {
        let cell_existed = storage
            .join("cells")
            .join(identity)
            .symlink_metadata()
            .is_ok();
        crate::store::remove_quarantine_cell(&storage, identity)?;
        cell_existed
    } else {
        false
    };

    // Workspace chats place their worktree in a subdirectory rather than at `path` itself; a `path`
    // checkout that Git no longer registers is the remnant of an interrupted earlier removal.
    let worktree = path.join(SEEDDESK_REPOSITORY_NAME);
    let checkout = path_present
        && directory_is_worktree(path)
        && registered_worktree(&canonical_root, path, &inherited_leases)?;
    if !checkout {
        let recorded = if worktrees_on_demand {
            ChatStore::open(&canonical_root)?
                .read_chat_worktrees(identity)
                .context("read which worktrees the archived chat opened")?
        } else {
            crate::ChatWorktrees::default()
        };
        // Retire asset-repo worktrees first by deleting files from the chat directory before
        // removing each clone's private Git dir; Git is never given a path inside the
        // agent-writable chat directory.
        super::app_worktrees::retire_archived_app_worktrees(identity, path, &recorded)?;
        super::gate_checkout::remove_gate_checkout(&common_git_directory, path, &inherited_leases)?;
        // Also removes the worktree opening staging folder (including interrupted-opening
        // leftovers) and remnants from interrupted entry removals.
        super::directory::remove_opening_folder(path)?;
        workspace_entries::clear_retiring_folder(path)?;
        if !path_present {
            remove_absent_worktree_metadata(&canonical_root, path, &inherited_leases)?;
            remove_absent_worktree_metadata(&canonical_root, &worktree, &inherited_leases)?;
            remove_kept_private_git_directory(&common_git_directory, path)?;
            return Ok(quarantine_cell_removed);
        }
        if worktrees_on_demand {
            remove_archived_workspace_directory(
                &canonical_root,
                &common_git_directory,
                path,
                &worktree,
                branch,
                recorded
                    .repository(SEEDDESK_REPOSITORY_NAME)
                    .is_some_and(|record| record.opened),
                &inherited_leases,
            )?;
        } else {
            remove_archived_checkout_remains(
                &canonical_root,
                &common_git_directory,
                path,
                &worktree,
                branch,
                &inherited_leases,
            )?;
        }
        // A chat from before workspaces was itself the checkout, whose
        // registration an earlier removal Git stopped may have left.
        if fs::symlink_metadata(path).is_err() {
            remove_absent_worktree_metadata(&canonical_root, path, &inherited_leases)?;
        }
        return Ok(true);
    }
    let workspace = ChatWorkspace::attach(
        &canonical_root,
        identity,
        path,
        branch,
        base_branch,
        base_oid,
    )?;
    // Delete worktree files before pruning Git metadata so Git never enters an agent-writable
    // directory.
    make_tree_removable(&workspace.path)?;
    fs::remove_dir_all(&workspace.path).with_context(|| {
        format!(
            "remove archived Mutator Git worktree {}",
            workspace.path.display()
        )
    })?;
    remove_absent_worktree_metadata(
        &workspace.canonical_root,
        &workspace.path,
        &inherited_leases,
    )?;
    Ok(true)
}

/// Removes SeedDesk-created entries (deleting an unlinked `SeedDesk` dir only if `opened` recorded
/// it) and forgets the worktree. Entries are renamed and unlinked without following symlinks so Git
/// never operates in an agent-writable folder; user/agent files stay for Restore.
fn remove_archived_workspace_directory(
    canonical_root: &Path,
    common_git_directory: &Path,
    directory: &Path,
    worktree: &Path,
    branch: &str,
    opened: bool,
    leases: &[&HeldFlock],
) -> Result<bool> {
    require_owned_real_directory(directory, "archived Mutator chat workspace")?;
    let intact = validate_removal_checkout(
        canonical_root,
        common_git_directory,
        worktree,
        branch,
        leases,
    )?;
    if intact || opened || registered_worktree(canonical_root, worktree, leases)? {
        workspace_entries::retire_workspace_entry(directory, Path::new(SEEDDESK_REPOSITORY_NAME))?;
    }
    if fs::symlink_metadata(worktree).is_err() {
        remove_absent_worktree_metadata(canonical_root, worktree, leases)?;
    }
    for relative in workspace_entries::GENERATED_WORKSPACE_ENTRIES {
        workspace_entries::retire_workspace_entry(directory, Path::new(relative))?;
    }
    let removed = workspace_entries::remove_workspace_directory_if_empty(directory)?;
    remove_kept_private_git_directory(common_git_directory, directory)?;
    Ok(removed)
}

/// Removes pre-workspace checkout remains from an interrupted removal. Files are unlinked first
/// without following symlinks so Git never runs in an agent-writable folder and only prunes the
/// absent worktree in the common Git dir.
fn remove_archived_checkout_remains(
    canonical_root: &Path,
    common_git_directory: &Path,
    directory: &Path,
    worktree: &Path,
    branch: &str,
    leases: &[&HeldFlock],
) -> Result<()> {
    require_owned_real_directory(directory, "archived Mutator chat checkout")?;
    validate_removal_checkout(
        canonical_root,
        common_git_directory,
        worktree,
        branch,
        leases,
    )?;
    make_tree_removable(directory)?;
    fs::remove_dir_all(directory)
        .with_context(|| format!("remove the archived chat checkout {}", directory.display()))?;
    remove_absent_worktree_metadata(canonical_root, worktree, leases)?;
    remove_kept_private_git_directory(common_git_directory, directory)
}

/// Remove the private Git directory a workspace chat kept for a worktree it
/// never opened, or kept after its worktree was removed: one that names no
/// checkout. A directory Git attached a worktree to is left for Git.
fn remove_kept_private_git_directory(common_git_directory: &Path, directory: &Path) -> Result<()> {
    let Some(leaf) = directory.file_name() else {
        return Ok(());
    };
    let _administration =
        seeddesk_core::lock_diagnostics::git_worktree_administration_lock(common_git_directory)?;
    let private = common_git_directory.join("worktrees").join(leaf);
    match fs::symlink_metadata(&private) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("inspect {}", private.display())),
        Ok(_) => {}
    }
    require_owned_real_directory(&private, "kept private Mutator Git directory")?;
    if fs::symlink_metadata(private.join("gitdir")).is_ok() {
        return Ok(());
    }
    fs::remove_dir_all(&private).with_context(|| {
        format!(
            "remove the kept private Git directory {}",
            private.display()
        )
    })
}

fn registered_worktree(canonical_root: &Path, path: &Path, leases: &[&HeldFlock]) -> Result<bool> {
    let mut command = seeddesk_agent_git::own_repository_git(canonical_root)?;
    command
        .args(["worktree", "list", "--porcelain", "-z"])
        .stdin(Stdio::null());
    let output = bounded_command_output_with_descriptors(
        &mut command,
        "list registered Git worktrees",
        WORKSPACE_GIT_COMMAND_TIMEOUT,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
        AuxiliaryDescriptors::leases(leases),
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        bail!(
            "list registered Git worktrees failed with {}{}",
            output.status,
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            }
        );
    }
    let expected = path.as_os_str().as_bytes();
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|field| field.strip_prefix(b"worktree "))
        .any(|registered| registered == expected))
}

fn remove_absent_worktree_metadata(
    canonical_root: &Path,
    path: &Path,
    leases: &[&HeldFlock],
) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => bail!(
            "refusing to remove Git metadata while Mutator worktree {} exists",
            path.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect absent Mutator worktree"),
    }
    if !registered_worktree(canonical_root, path, leases)? {
        return Ok(false);
    }
    let (_, common) = super::storage::resolve_canonical_repository(canonical_root)?;
    let repository = seeddesk_agent_git::AgentRepository::open(&common)?;
    let output = super::git::maintenance_output_with_leases(
        &repository,
        repository.worktree_remove(&[
            "--force",
            path.to_str()
                .context("an absent Mutator worktree's path is not UTF-8")?,
        ]),
        None,
        leases,
        "remove metadata for one absent Mutator Git worktree",
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        bail!(
            "remove metadata for absent Mutator Git worktree {} failed with {}{}",
            path.display(),
            output.status,
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            }
        );
    }
    ensure!(
        !registered_worktree(canonical_root, path, leases)?,
        "Git reported removing absent Mutator worktree {}, but its registration remains",
        path.display()
    );
    Ok(true)
}

pub(super) fn empty_chat_deletion_stop_message(text: &str) -> bool {
    text == EMPTY_CHAT_STOPPED_MESSAGE
        || AgentModel::DURABLE
            .into_iter()
            .any(|model| text == mixed_agent_ended_message(model, "you stopped it"))
}

/// Checks whether any frontend durably owns an unsent draft (`None` if `budget` expires). Reads
/// lock-free because checkpoints replace atomically, and fails closed on unreadable or overlarge
/// directories rather than risking draft loss.
pub(super) fn chat_has_durable_frontend_draft(
    store: &ChatStore,
    identity: &str,
    budget: Duration,
) -> Result<Option<bool>> {
    // The scan's time slice is the product's own budget: behaviour time.
    let started = seeddesk_core::clock::behaviour();
    let mut entries = fs::read_dir(&store.directory).with_context(|| {
        format!(
            "scan frontend drafts in chat store {}",
            store.directory.display()
        )
    })?;
    let mut scanned = 0_usize;
    loop {
        if scanned >= MAX_EMPTY_CHAT_DRAFT_DIRECTORY_SCANS {
            return Ok(Some(true));
        }
        if seeddesk_core::clock::behaviour_since(started) >= budget {
            return Ok(None);
        }
        let Some(entry) = entries.next() else {
            return Ok(Some(false));
        };
        scanned = scanned.saturating_add(1);
        let Ok(entry) = entry else {
            return Ok(Some(true));
        };
        let name = entry.file_name();
        let Some(frontend) = name
            .to_str()
            .and_then(|name| {
                name.strip_prefix(FRONTEND_DRAFT_FILE_PREFIX)
                    .or_else(|| name.strip_prefix(FRONTEND_DRAFT_V2_FILE_PREFIX))
                    .or_else(|| name.strip_prefix(".frontend-drafts-v3-"))
            })
            .and_then(|name| name.strip_suffix(FRONTEND_DRAFT_FILE_SUFFIX))
            .filter(|frontend| {
                uuid::Uuid::try_parse(frontend)
                    .is_ok_and(|uuid| uuid.hyphenated().to_string() == *frontend)
            })
        else {
            continue;
        };
        let checkpoint = match read_frontend_draft_file(store, frontend) {
            Ok(checkpoint) => checkpoint,
            Err(_) => return Ok(Some(true)),
        };
        if checkpoint.chats.contains_key(identity)
            || checkpoint
                .questions
                .values()
                .any(|question| question.chat == identity)
            || checkpoint.broadcast.as_ref().is_some_and(|editor| {
                editor
                    .stages
                    .iter()
                    .any(|stage| stage.chat_identity == identity)
                    || editor
                        .pictures
                        .iter()
                        .any(|picture| picture.attachment_chat.as_deref() == Some(identity))
            })
        {
            return Ok(Some(true));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EmptyChatDisposal {
    Disposable,
    /// It holds something worth keeping, or what it holds cannot be proved.
    Retained,
    /// This pass ran out of time before it could tell; a later one will.
    Undecided,
}

/// Re-read every durable source of conversational meaning after the host has
/// stopped. A message or prepared opening racing the archive action wins: the
/// deletion marker is canceled and the ordinary archive keeps that work.
pub(super) fn empty_chat_deletion_is_still_disposable(
    store: &ChatStore,
    identity: &str,
    draft_scan_budget: Duration,
) -> Result<EmptyChatDisposal> {
    let Some(log) = open_chat_log(&store.log_path(identity))? else {
        return Ok(EmptyChatDisposal::Retained);
    };
    ensure!(
        log.header.uuid == identity,
        "empty-chat deletion transcript names another chat"
    );
    let only_deletion_stop = match log.messages.as_slice() {
        [] => true,
        [message] => {
            message.speaker == Speaker::System
                && message.item_id.is_none()
                && empty_chat_deletion_stop_message(&message.text)
        }
        _ => false,
    };
    if !only_deletion_stop
        || log.transcript_messages_total != log.messages.len()
        || log.transcript_base != 0
        || !log.truncated_transcript_ordinals.is_empty()
        || log.has_spoken_ever
        || log.spoken_title.is_some()
        || log.header.repair.is_some()
        || log.header.duplicated_from.is_some()
        || log.header.duplicated_messages.is_some()
        || log.header.duplicate_request_id.is_some()
        || store.read_chat_name(identity).is_some()
        || store.read_chat_merged(identity).is_some()
        || !store.read_chat_fleet(identity).is_default()
    {
        return Ok(EmptyChatDisposal::Retained);
    }
    match store.read_chat_prepared_state(identity) {
        PreparedMessagesRead::Loaded(prepared) if prepared.is_empty() => {}
        PreparedMessagesRead::Loaded(_) | PreparedMessagesRead::Deferred => {
            return Ok(EmptyChatDisposal::Retained)
        }
    }
    if store.read_prepared_chat_request(identity)?.is_some()
        || !store.read_chat_queued(identity)?.is_empty()
    {
        return Ok(EmptyChatDisposal::Retained);
    }
    Ok(
        match chat_has_durable_frontend_draft(store, identity, draft_scan_budget)? {
            Some(false) => EmptyChatDisposal::Disposable,
            Some(true) => EmptyChatDisposal::Retained,
            None => EmptyChatDisposal::Undecided,
        },
    )
}

/// Inspects or removes an empty chat's attachments. Before deletion commits, any unexpected file
/// cancels to protect concurrent frontend drafts; on idempotent retry after the log is gone,
/// bounded owned regular entries are reclaimed.
pub(super) fn remove_empty_chat_attachments(
    store: &ChatStore,
    identity: &str,
    log_present: bool,
    remove: bool,
) -> Result<bool> {
    validate_chat_identity(identity)?;
    let attachment_store = store
        .shared_state_directory
        .join(CHAT_ATTACHMENT_DIRECTORY_NAME);
    let store_metadata = match fs::symlink_metadata(&attachment_store) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "inspect shared Mutator attachment store {}",
                    attachment_store.display()
                )
            })
        }
    };
    ensure!(
        store_metadata.is_dir()
            && !store_metadata.file_type().is_symlink()
            && store_metadata.uid() == unsafe { libc::geteuid() },
        "shared Mutator attachment store is not an owned real directory"
    );
    let path = attachment_store.join(identity);
    let directory = match open_pinned_workspace_directory(&path, "empty chat attachment directory")
    {
        Ok(directory) => directory,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(true)
        }
        Err(error) => return Err(error),
    };
    let opened = directory.metadata()?;
    let named = fs::symlink_metadata(&path)?;
    ensure!(
        opened.is_dir()
            && opened.uid() == unsafe { libc::geteuid() }
            && named.is_dir()
            && !named.file_type().is_symlink()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "empty chat attachment directory changed while it was pinned"
    );
    let pinned = pinned_directory_path(&directory);
    let mut leaves = Vec::new();
    for entry in read_pinned_workspace_directory(&directory, "empty chat attachment directory")? {
        let entry = entry.context("list empty chat attachment directory")?;
        leaves
            .try_reserve(1)
            .context("reserve attachment cleanup entries")?;
        let leaf = entry.file_name();
        let metadata = fs::symlink_metadata(pinned.join(&leaf))?;
        ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == unsafe { libc::geteuid() },
            "empty chat attachment directory contains an unsafe entry"
        );
        if log_present && leaf != OsStr::new(MIXED_HISTORY_ATTACHMENT_NAME) {
            return Ok(false);
        }
        if log_present {
            let transcript = fs::symlink_metadata(store.log_path(identity))?;
            if metadata.dev() != transcript.dev() || metadata.ino() != transcript.ino() {
                return Ok(false);
            }
        }
        leaves.push(leaf);
    }
    if !remove {
        return Ok(true);
    }
    for leaf in leaves {
        fs::remove_file(pinned.join(&leaf)).with_context(|| {
            format!(
                "remove deleted chat attachment {}",
                path.join(&leaf).display()
            )
        })?;
    }
    directory.sync_all()?;
    let named_final = fs::symlink_metadata(&path)?;
    ensure!(
        named_final.is_dir()
            && !named_final.file_type().is_symlink()
            && named_final.dev() == opened.dev()
            && named_final.ino() == opened.ino(),
        "empty chat attachment directory was replaced during cleanup"
    );
    fs::remove_dir(&path)
        .with_context(|| format!("remove empty chat attachment directory {}", path.display()))?;
    sync_directory(&attachment_store, "shared Mutator attachment store")?;
    Ok(true)
}

pub(super) fn remove_empty_chat_branch(
    canonical_root: &Path,
    identity: &str,
    path: &Path,
    branch: &str,
    process_exclusion: &ChatProcessExclusion,
    lifecycle: &WorkspaceLifecycleClaim,
) -> Result<()> {
    let (canonical_root, common_git_directory, _) =
        ChatWorkspace::recorded_location(canonical_root, identity, path, branch)?;
    let reference = format!("refs/heads/{branch}");
    if !checkout_git_status(
        &canonical_root,
        &["show-ref", "--verify", "--quiet", &reference],
        "locate empty chat branch",
    )? {
        return Ok(());
    }
    let expression = format!("{reference}^{{commit}}");
    let expected = checkout_git_stdout(
        &canonical_root,
        &["rev-parse", "--verify", &expression],
        "resolve empty chat branch",
    )?
    .trim()
    .to_owned();
    let repository = seeddesk_agent_git::AgentRepository::open(&common_git_directory)?;
    let output = super::git::maintenance_output_with_leases(
        &repository,
        repository.update_ref(&["--no-deref", "-d", &reference, &expected]),
        None,
        &[&process_exclusion.file, &lifecycle.file],
        "delete empty chat Git branch",
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        bail!(
            "delete empty chat branch {branch} failed with {}{}",
            output.status,
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            }
        );
    }
    ensure!(
        !checkout_git_status(
            &canonical_root,
            &["show-ref", "--verify", "--quiet", &reference],
            "verify empty chat branch deletion",
        )?,
        "Git reported deleting empty chat branch {branch}, but the reference remains"
    );
    remove_branch_keep_lock(&common_git_directory, branch)
}

/// Remove the chat's [`super::git::BRANCH_KEEP_LOCK`] once its branch is
/// gone, and then its reference folder if that is empty, as Git would have
/// removed the folder with the reference.
fn remove_branch_keep_lock(common_git_directory: &Path, branch: &str) -> Result<()> {
    let Some(parent) = Path::new(branch)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Ok(());
    };
    let relative = Path::new("refs/heads").join(parent);
    let common = super::HeldDirectory::open(common_git_directory, "repository Git directory")?;
    let folder = match common.child(&relative, super::Create::Never) {
        Ok(folder) => folder,
        Err(_) if !common_git_directory.join(&relative).exists() => return Ok(()),
        Err(error) => return Err(error),
    };
    if folder.entry(super::git::BRANCH_KEEP_LOCK)?.is_some() {
        folder.remove_file(super::git::BRANCH_KEEP_LOCK)?;
    }
    if folder.entries()?.next().is_none() {
        let holder = common.child(
            relative.parent().context("a branch folder has no parent")?,
            super::Create::Never,
        )?;
        match fs::remove_dir(
            holder.pinned_path().join(
                relative
                    .file_name()
                    .context("a branch folder has no name")?,
            ),
        ) {
            Ok(()) => {}
            // Another branch of the chat arrived meanwhile.
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ENOTEMPTY | libc::EEXIST | libc::ENOENT)
                ) => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "remove the empty chat branch folder {}",
                        common_git_directory.join(&relative).display()
                    )
                })
            }
        }
    }
    Ok(())
}

pub(super) fn remove_empty_chat_sidecars(store: &ChatStore, identity: &str) -> Result<()> {
    {
        let _placement = store.lock_worktree_placement()?;
        seeddesk_workflow::worktree_storage::placement::retire(
            store
                .shared_state_directory
                .parent()
                .context("chat store has no repository")?,
            identity,
        )?;
    }
    for model in AgentModel::DURABLE {
        match model.backend() {
            Some(crate::Backend::Codex) => {
                store.remove_sidecar(
                    &crate::CodexSessionContext::path(store, identity, model),
                    "deleted Codex account record",
                )?;
                store.remove_sidecar(
                    &crate::CodexSessionContext::legacy_path(store, identity, model),
                    "deleted legacy Codex account record",
                )?;
            }
            Some(crate::Backend::Claude) => {
                store.remove_sidecar(
                    &crate::ClaudeSessionContext::path(store, identity, model),
                    "deleted Claude account record",
                )?;
                store.remove_sidecar(
                    &crate::ClaudeSessionContext::legacy_path(store, identity, model),
                    "deleted legacy Claude account record",
                )?;
            }
            Some(crate::Backend::Gemini) => {
                store.remove_sidecar(
                    &crate::GeminiSessionContext::path(store, identity, model),
                    "deleted Gemini account record",
                )?;
            }
            None => {}
        }
    }
    for (path, label) in [
        (store.name_path(identity), "deleted chat name"),
        (
            store.subagent_limit_path(identity),
            "deleted subagent limit",
        ),
        (
            store.subagent_handoff_path(identity),
            "deleted subagent handoff",
        ),
        (store.session_path(identity), "deleted chat session"),
        (store.mixed_path(identity), "deleted mixed-chat sessions"),
        (store.owner_path(identity), "deleted chat owner"),
        (store.activity_path(identity), "deleted provider activity"),
        (
            store.directory.join(format!("{identity}.questions")),
            "deleted agent questions",
        ),
        (store.order_path(identity), "deleted chat order"),
        (
            store.excused_path(identity),
            "deleted chat attention excuse",
        ),
        (store.priority_path(identity), "deleted chat priority mark"),
        (
            store.scheduler_standing_path(identity),
            "deleted chat scheduler standing",
        ),
        (
            store.auto_merge_path(identity),
            "deleted chat auto merge mode",
        ),
        (
            store.keep_worktree_path(identity),
            "deleted chat keep-worktree choice",
        ),
        (store.done_path(identity), "deleted chat done mark"),
        (
            store.subtree_collapsed_path(identity),
            "deleted folded chat tree",
        ),
        (
            store.coordinator_path(identity),
            "deleted chat coordinator setting",
        ),
        (
            store.keep_going_path(identity),
            "deleted chat Keep Going setting",
        ),
        (
            store.kept_submission_path(identity),
            "deleted chat kept submission",
        ),
        (store.group_path(identity), "deleted chat group"),
        (
            store.spawned_by_path(identity),
            "deleted chat descent marker",
        ),
        (store.chat_links_path(identity), "deleted chat links"),
        (
            store.command_line_origin_path(identity),
            "deleted chat command-line origin marker",
        ),
        (
            store.command_line_start_path(identity),
            "deleted chat command-line start request",
        ),
        (
            store.terminal_preparer_path(identity),
            "deleted chat terminal preparer record",
        ),
        (
            store.terminal_messages_path(identity),
            "deleted chat messages from its terminal",
        ),
        (store.prepared_path(identity), "deleted prepared messages"),
        (
            store.scripted_turn_path(identity),
            "deleted scripted first turn",
        ),
        (
            store.workspace_materialized_path(identity),
            "deleted workspace materialization marker",
        ),
        (
            store.worktrees_path(identity),
            "deleted chat worktree record",
        ),
        (
            store.startup_refusal_path(identity),
            "deleted chat startup refusal",
        ),
        (store.queued_path(identity), "deleted queued messages"),
        (store.starts_path(identity), "deleted chat starts"),
        (
            store.start_accounts_path(identity),
            "deleted chat start accounts",
        ),
        (store.spend_path(identity), "deleted chat spend"),
        (
            store.spend_recovery_path(identity),
            "deleted chat fresh-cost record",
        ),
        (
            store.worktree_usage_path(identity),
            "deleted chat worktree usage",
        ),
        (store.merged_path(identity), "deleted chat merge marker"),
        (
            store.prepare_chat_path(identity),
            "deleted prepare-chat transaction",
        ),
        (
            store.diagnostic_path(identity),
            "deleted diagnostic transaction",
        ),
        (
            store.archive_request_path(identity),
            "deleted chat archive request",
        ),
        (
            store.taken_archive_request_path(identity),
            "deleted chat archive request",
        ),
    ] {
        store.remove_sidecar(&path, label)?;
    }
    store.remove_sandbox_standing_dir(identity)?;
    Ok(())
}

pub fn remove_chat_agent_cache(
    shared_state_directory: &Path,
    identity: &str,
    label: &str,
) -> Result<()> {
    validate_chat_identity(identity)?;
    require_owned_real_directory(
        shared_state_directory,
        "shared SeedDesk Git state directory",
    )?;
    let cache_store = shared_state_directory.join(AGENT_CACHE_STORE_DIRECTORY_NAME);
    let cache_store_metadata = match fs::symlink_metadata(&cache_store) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect private Mutator agent-cache store"),
    };
    ensure!(
        cache_store_metadata.is_dir()
            && !cache_store_metadata.file_type().is_symlink()
            && cache_store_metadata.uid() == unsafe { libc::geteuid() },
        "private Mutator agent-cache store is not an owned real directory"
    );
    let cache = cache_store.join(identity);
    let metadata = match fs::symlink_metadata(&cache) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("inspect {label}")),
    };
    ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == unsafe { libc::geteuid() },
        "{label} is not an owned real directory"
    );
    remove_workspace_entry(&cache).with_context(|| format!("remove {label}"))?;
    sync_directory(&cache_store, "private Mutator agent-cache store")
}

pub(super) fn remove_empty_chat_agent_cache(store: &ChatStore, identity: &str) -> Result<()> {
    remove_chat_agent_cache(
        &store.shared_state_directory,
        identity,
        "deleted chat agent cache",
    )
}

pub fn delete_empty_archived_chat(
    removal: ArchivedWorkspaceRemoval<'_>,
    store: &ChatStore,
) -> Result<WorkspaceCleanupOutcome> {
    delete_empty_archived_chat_within(removal, store, MAX_EMPTY_CHAT_DRAFT_SCAN_TIME)
}

pub(super) fn delete_empty_archived_chat_within(
    removal: ArchivedWorkspaceRemoval<'_>,
    store: &ChatStore,
    draft_scan_budget: Duration,
) -> Result<WorkspaceCleanupOutcome> {
    let identity = removal.identity;
    let Some(deletion_state) = store.read_empty_chat_deletion_state(identity) else {
        return Ok(WorkspaceCleanupOutcome::Nothing);
    };
    if !store.read_chat_archived(identity) {
        return Ok(WorkspaceCleanupOutcome::Nothing);
    }
    store.ensure_sidecars_durable()?;
    if transcript_stage_may_publish_identity(store, identity) {
        // A committed `.ready` alias may still recreate the final log name.
        // Let the ordinary bounded publication janitor retire it before any
        // branch or transcript deletion begins.
        return Ok(WorkspaceCleanupOutcome::Nothing);
    }
    let log_present = match fs::symlink_metadata(store.log_path(identity)) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file()
                    && !metadata.file_type().is_symlink()
                    && metadata.uid() == unsafe { libc::geteuid() },
                "empty-chat transcript is not an owned regular file"
            );
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error).context("inspect empty-chat transcript"),
    };
    if deletion_state == EmptyChatDeletionState::Pending {
        let disposal = if log_present {
            empty_chat_deletion_is_still_disposable(store, identity, draft_scan_budget)?
        } else {
            EmptyChatDisposal::Disposable
        };
        // A never-used chat's folder can still hold files the person saved
        // there. Such a chat is archived like any other rather than deleted,
        // so those files stay where the person put them.
        let disposal = if disposal == EmptyChatDisposal::Disposable
            && removal.worktrees_on_demand
            && workspace_entries::workspace_holds_other_entries(removal.path)
        {
            EmptyChatDisposal::Retained
        } else {
            disposal
        };
        if disposal == EmptyChatDisposal::Undecided {
            return Ok(WorkspaceCleanupOutcome::Deferred);
        }
        if disposal == EmptyChatDisposal::Retained {
            store.remove_sidecar(
                &store.deleting_path(identity),
                "empty-chat deletion request",
            )?;
            // The chat is a listed archive entry again, which every window
            // has to show at once rather than at its rotation's leisure.
            store.publish_chat_change(identity);
            return Ok(WorkspaceCleanupOutcome::EmptyChatDeletionCanceled);
        }
        if !remove_empty_chat_attachments(store, identity, log_present, false)? {
            store.remove_sidecar(
                &store.deleting_path(identity),
                "empty-chat deletion request",
            )?;
            store.publish_chat_change(identity);
            return Ok(WorkspaceCleanupOutcome::EmptyChatDeletionCanceled);
        }
        // Commit marker before deleting resources so concurrent writers refuse updates and crash
        // recovery can resume cleanup.
        store.replace_sidecar(
            &store.deleting_path(identity),
            EMPTY_CHAT_DELETION_COMMITTED,
        )?;
        store.ensure_sidecars_durable()?;
    }
    ensure!(
        remove_empty_chat_attachments(store, identity, log_present, true)?,
        "an attachment appeared after empty-chat deletion committed"
    );

    remove_archived_chat_workspace(ArchivedWorkspaceRemoval {
        canonical_root: removal.canonical_root,
        identity,
        path: removal.path,
        branch: removal.branch,
        base_branch: removal.base_branch,
        base_oid: removal.base_oid,
        worktrees_on_demand: removal.worktrees_on_demand,
        process_exclusion: removal.process_exclusion,
        lifecycle: removal.lifecycle,
    })?;
    remove_empty_chat_branch(
        removal.canonical_root,
        identity,
        removal.path,
        removal.branch,
        removal.process_exclusion,
        removal.lifecycle,
    )?;
    remove_empty_chat_agent_cache(store, identity)?;
    remove_empty_chat_sidecars(store, identity)?;
    store.remove_sidecar(&store.archived_path(identity), "deleted chat archive flag")?;
    remove_lock_provenance_at(&store.process_lock_path(identity))
        .context("remove deleted chat process provenance")?;
    for (path, label) in [
        (
            store.owner_lock_path(identity),
            "deleted chat ownership lock",
        ),
        (
            store.process_lock_path(identity),
            "deleted chat process fence",
        ),
        (
            store.workspace_lock_path(identity),
            "deleted chat workspace lifecycle lock",
        ),
    ] {
        store.remove_sidecar(&path, label)?;
    }
    // Delete transcript only after all other resources are durably gone, and delete the intent
    // marker last, so crashes resume cleanup.
    store.ensure_sidecars_durable()?;
    store.remove_sidecar(&store.log_path(identity), "deleted chat transcript")?;
    store.ensure_sidecars_durable()?;
    store.remove_sidecar(&store.deleting_path(identity), "completed chat deletion")?;
    store.ensure_sidecars_durable()?;
    Ok(WorkspaceCleanupOutcome::EmptyChatDeleted)
}

pub struct ArchivedChatReclaim<'a> {
    pub canonical_root: &'a Path,
    pub identity: &'a str,
    pub path: &'a Path,
    pub branch: &'a str,
    pub base_branch: &'a str,
    pub base_oid: &'a str,
    pub worktrees_on_demand: bool,
    pub deleting: bool,
}

/// Claims process exclusion then workspace lifecycle, settling pending archive requests before
/// deciding (honoring restores) and again after work finishes before releasing so waiting presses
/// apply immediately. Chats keeping worktrees retain checkouts and artifacts while disposable
/// remote catalogs are still reclaimed.
pub fn reclaim_archived_chat(
    store: &ChatStore,
    reclaim: ArchivedChatReclaim<'_>,
) -> Result<WorkspaceCleanupOutcome> {
    reclaim_archived_chat_observed(store, reclaim, || {})
}

/// [`reclaim_archived_chat`], calling `after_removal` once the removal's own
/// work is done and before the archive changes it kept waiting are settled.
pub fn reclaim_archived_chat_observed(
    store: &ChatStore,
    reclaim: ArchivedChatReclaim<'_>,
    after_removal: impl FnOnce(),
) -> Result<WorkspaceCleanupOutcome> {
    let identity = reclaim.identity;
    let Some(quiescence) = store.claim_chat_quiescence(identity)? else {
        // A crashed host's provider or build sandbox is still writing. The
        // next bounded cleanup pass retries after that exact process tree
        // exits.
        return Ok(WorkspaceCleanupOutcome::Deferred);
    };
    let Some(lifecycle) =
        store.claim_workspace_lifecycle(identity, CrossProcessLockPurpose::WorkspaceRemoval)?
    else {
        return Ok(WorkspaceCleanupOutcome::Deferred);
    };
    // A refused Restore is reported once the pass is done, however it ends,
    // which may be what finishes the fold that refused it.
    let refused_before = store.settle_chat_archive_requests_reporting(identity, &lifecycle)?;
    let mut refused_after = None;
    let pass = (|| -> Result<WorkspaceCleanupOutcome> {
        if !store.read_chat_archived(identity) {
            return Ok(WorkspaceCleanupOutcome::Nothing);
        }
        let deleting = reclaim.deleting && store.read_chat_deleting(identity);
        let keep_worktree = !deleting && store.chat_keeps_worktree(identity)?;
        let removal = ArchivedWorkspaceRemoval {
            canonical_root: reclaim.canonical_root,
            identity,
            path: reclaim.path,
            branch: reclaim.branch,
            base_branch: reclaim.base_branch,
            base_oid: reclaim.base_oid,
            worktrees_on_demand: reclaim.worktrees_on_demand,
            process_exclusion: &quiescence._processes,
            lifecycle: &lifecycle,
        };
        let common = store
            .shared_state_directory
            .parent()
            .context("shared state has no common Git directory")?;
        // Catalogs are disposable even when the checkout is kept or its historical
        // storage volume has gone. Native state and restoration authority stay.
        let outcome = seeddesk_workflow::worktree_storage::catalogs::clear_remote_plugin_catalogs(
            common, identity,
        )
        .and_then(|_| {
            if keep_worktree {
                Ok(WorkspaceCleanupOutcome::Nothing)
            } else if deleting {
                delete_empty_archived_chat(removal, store)
            } else {
                // If already gone, the merge-manager daemon (sharing these claims) or an earlier
                // pass reclaimed it; still report `ArchivedWorkspaceRemoved` because the daemon
                // writes nothing to the chat store to notify windows.
                remove_archived_chat_workspace(removal)
                    .map(|_| WorkspaceCleanupOutcome::ArchivedWorkspaceRemoved)
            }
        });
        // Rebuildable provider caches and unfinished database journals go under
        // the same claims, whether or not the checkout is kept. They neither wait
        // for nor hold back the removal; a problem with them is reported after it.
        let slimmed = if deleting {
            Ok(Default::default())
        } else {
            seeddesk_workflow::worktree_storage::catalogs::slim_archived_provider_state(
                common, identity,
            )
        };
        after_removal();
        // A failed removal still owes the presses it kept waiting.
        let settled = match store.settle_chat_archive_requests_reporting(identity, &lifecycle) {
            Ok(refused) => {
                refused_after = refused;
                Ok(())
            }
            Err(error) => Err(error),
        };
        let outcome = outcome?;
        settled?;
        slimmed?;
        Ok(outcome)
    })();
    match refused_before.or(refused_after) {
        None => pass,
        Some(refused) => Err(match pass {
            Ok(_) => refused,
            Err(error) => anyhow::anyhow!("{refused:#}; and the cleanup pass failed: {error:#}"),
        }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceCleanupOutcome {
    /// Flock release does not trigger file watches, so callers must poll-retry on Deferred.
    Deferred,
    Nothing,
    /// The archived chat's checkout is gone, whether this pass removed it or
    /// found it already removed.
    ArchivedWorkspaceRemoved,
    EmptyChatDeleted,
    EmptyChatDeletionCanceled,
}

#[derive(Debug)]
pub struct WorkspaceCleanupResult {
    pub identity: String,
    pub path: PathBuf,
    pub outcome: std::result::Result<WorkspaceCleanupOutcome, String>,
}
