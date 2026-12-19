//! Workspace planning, materialization, attachment, and duplication.

use crate::bounded_one_line;
use crate::diagnostic_line;
use crate::diagnostic_timing;
use crate::elapsed_milliseconds;
use crate::encode_gate_scope;
use crate::inherit_canonical_build;
use crate::is_chat_identity;
use crate::seed_managed_x_server_cache;
use crate::seed_vm_baseline_from_inherited_build;
use crate::short_oid;
use crate::validate_chat_identity;
use crate::ChatStartupRefusalReason;
use crate::ChatStore;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::HeldFlock;
use seeddesk_workflow::worktree_storage::{
    mutator_worktree_storage_has_repository_shape, validate_mutator_worktree_storage_marker,
};
#[cfg(any(test, feature = "test-support"))]
use std::ffi::OsStr;
use std::{
    fs,
    io::{self},
    path::{Path, PathBuf},
};

use super::copy::copy_workspace_contents;
#[cfg(any(test, feature = "test-support"))]
use super::git::retain_chat_branch_reflogs;
use super::git::{checkout_git_status, checkout_git_stdout, read_git_topology_file};
use super::model::{ChatWorkspace, PlannedChatWorkspace, WorkspaceLayout};
use super::paths::{
    create_or_verify_real_subdirectory, refuse_shared_worktree_storage_base,
    require_owned_real_directory, require_real_subdirectory,
};
#[cfg(any(test, feature = "test-support"))]
use super::storage::{linked_worktree_for_branch, select_worktree_storage_directory};
use super::storage::{
    reserve_worktree_storage_directory, resolve_canonical_repository,
    validated_worktree_storage_directory, worktree_storage_names,
};

/// Make the worktree `git worktree add <arguments>` names at `path`, a
/// folder that does not exist yet: the folder is made empty first and held,
/// so the run is confined to it and the common Git directory.
fn add_worktree_in_new_folder(
    repository: &seeddesk_agent_git::AgentRepository,
    path: &Path,
    arguments: &[&str],
    description: &str,
) -> Result<super::command::BoundedCommandOutput> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            ensure!(
                fs::read_dir(path)
                    .with_context(|| format!("inspect {}", path.display()))?
                    .next()
                    .is_none(),
                "{} already holds files; it is not made into a worktree",
                path.display()
            );
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("make the worktree folder {}", path.display()))
        }
    }
    let folder = super::HeldDirectory::open(path, "new worktree folder")?;
    super::git::maintenance_output(
        repository,
        repository.worktree_add(arguments),
        Some(&folder),
        description,
    )
}

impl ChatWorkspace {
    pub fn canonical_base(canonical_root: &Path) -> Result<(PathBuf, String, String)> {
        let (canonical_root, _) = resolve_canonical_repository(canonical_root)?;
        let base_oid = checkout_git_stdout(
            &canonical_root,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            "read canonical committed HEAD",
        )?
        .trim()
        .to_owned();
        let base_branch = checkout_git_stdout(
            &canonical_root,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
            "read canonical branch",
        )
        .map(|branch| branch.trim().to_owned())
        .unwrap_or_else(|_| "(detached)".to_owned());

        Ok((canonical_root, base_oid, base_branch))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn plan_with_identity(
        canonical_root: &Path,
        chat_id: u64,
        identity: &str,
    ) -> Result<PlannedChatWorkspace> {
        let (canonical_root, base_oid, base_branch) = Self::canonical_base(canonical_root)?;
        let storage = select_worktree_storage_directory(&canonical_root)?;
        Self::plan_at_with_identity_in_storage(
            &canonical_root,
            chat_id,
            &base_oid,
            &base_branch,
            identity,
            &storage,
        )
    }

    pub fn plan_with_identity_reserved(
        canonical_root: &Path,
        chat_id: u64,
        identity: &str,
        store: &ChatStore,
    ) -> Result<(PlannedChatWorkspace, HeldFlock)> {
        let (canonical_root, base_oid, base_branch) = Self::canonical_base(canonical_root)?;
        let (storage, placement) = reserve_worktree_storage_directory(&canonical_root, store)?;
        let planned = Self::plan_at_with_identity_in_storage(
            &canonical_root,
            chat_id,
            &base_oid,
            &base_branch,
            identity,
            &storage,
        )?;
        Ok((planned, placement))
    }

    pub fn plan_at_with_identity_reserved(
        canonical_root: &Path,
        chat_id: u64,
        requested_base_oid: &str,
        base_branch: &str,
        identity: &str,
        store: &ChatStore,
    ) -> Result<(PlannedChatWorkspace, HeldFlock)> {
        let (storage, placement) = reserve_worktree_storage_directory(canonical_root, store)?;
        let planned = Self::plan_at_with_identity_in_storage(
            canonical_root,
            chat_id,
            requested_base_oid,
            base_branch,
            identity,
            &storage,
        )?;
        Ok((planned, placement))
    }

    /// Plan a deferred chat in the storage selected for its lifetime.
    /// Materialization later passes this recorded directory back here instead
    /// of re-running capacity selection, whose answer may have changed.
    pub fn plan_at_with_identity_in_storage(
        canonical_root: &Path,
        chat_id: u64,
        requested_base_oid: &str,
        base_branch: &str,
        identity: &str,
        requested_storage: &Path,
    ) -> Result<PlannedChatWorkspace> {
        ensure!(chat_id > 0, "a private chat worktree cannot be chat zero");
        validate_chat_identity(identity)?;
        let (canonical_root, common_git_directory) = resolve_canonical_repository(canonical_root)?;
        let expression = format!("{requested_base_oid}^{{commit}}");
        let base_oid = checkout_git_stdout(
            &canonical_root,
            &["rev-parse", "--verify", &expression],
            "resolve the exact commit a deferred chat will start on",
        )?
        .trim()
        .to_owned();
        ensure!(
            base_oid == requested_base_oid,
            "a deferred chat's start did not resolve to the exact requested commit"
        );
        let branch = format!("mutator/{identity}/chat-{chat_id}");
        let storage = validated_worktree_storage_directory(
            &canonical_root,
            &common_git_directory,
            requested_storage,
        )?;
        let path = storage.join(format!("chat-{chat_id}-{identity}"));
        Ok(PlannedChatWorkspace {
            identity: identity.to_owned(),
            path,
            branch,
            base_branch: base_branch.to_owned(),
            base_oid,
        })
    }

    /// A chat worktree under an identity invented here. Ordinary chats plan
    /// an identity before this point; the eager callers left are tests and
    /// workflows which must immediately populate or fork a checkout.
    #[cfg(any(test, feature = "test-support"))]
    pub fn create(canonical_root: &Path, chat_id: u64) -> Result<Self> {
        Self::create_with_identity(
            canonical_root,
            chat_id,
            &uuid::Uuid::new_v4().simple().to_string(),
        )
    }

    /// Creates a worktree under a pre-assigned identity; planned chats are already listed and
    /// logged under it before materialization, so materialization must not invent a new one.
    #[cfg(any(test, feature = "test-support"))]
    pub fn create_with_identity(
        canonical_root: &Path,
        chat_id: u64,
        identity: &str,
    ) -> Result<Self> {
        let storage = select_worktree_storage_directory(canonical_root)?;
        Self::create_with_identity_in_storage(canonical_root, chat_id, identity, &storage)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn create_with_identity_in_storage(
        canonical_root: &Path,
        chat_id: u64,
        identity: &str,
        storage: &Path,
    ) -> Result<Self> {
        let (canonical_root, base_oid, base_branch) = Self::canonical_base(canonical_root)?;

        Self::create_forked_with_identity(
            &canonical_root,
            chat_id,
            &base_oid,
            &base_branch,
            &base_oid,
            identity,
            Some(storage),
        )
    }

    /// Creates a Merge Manager repair worktree on the exact integration `base_oid` instead of
    /// canonical `HEAD`, otherwise identical to a normal chat worktree so all diagnostics work.
    pub fn create_for_merge_repair(
        canonical_root: &Path,
        chat_id: u64,
        base_oid: &str,
    ) -> Result<Self> {
        let base_branch = format!("merge-repair/{}", short_oid(base_oid));
        Self::create_workspace_with_identity(
            canonical_root,
            chat_id,
            &uuid::Uuid::new_v4().simple().to_string(),
            &base_branch,
            base_oid,
            Some(&crate::ChatWorktreeRecord {
                repository: super::model::SEEDDESK_REPOSITORY_NAME.to_owned(),
                start_oid: base_oid.to_owned(),
                base_branch: base_branch.clone(),
                base_oid: base_oid.to_owned(),
                opened: false,
            }),
        )
    }

    /// Forks a chat at `start_oid` (or without a worktree if `None`, matching a parent that never
    /// opened one) and in `app_starts`, while keeping the parent's `base_oid` so proposal
    /// eligibility is measured from where work began rather than unlanded `start_oid` history.
    pub fn create_forked(
        canonical_root: &Path,
        chat_id: u64,
        start_oid: Option<&str>,
        base_branch: &str,
        base_oid: &str,
        app_starts: &[crate::ChatWorktreeRecord],
    ) -> Result<Self> {
        let mut workspace = Self::create_workspace_with_identity(
            canonical_root,
            chat_id,
            &uuid::Uuid::new_v4().simple().to_string(),
            base_branch,
            base_oid,
            start_oid
                .map(|start_oid| crate::ChatWorktreeRecord {
                    repository: super::model::SEEDDESK_REPOSITORY_NAME.to_owned(),
                    start_oid: start_oid.to_owned(),
                    base_branch: base_branch.to_owned(),
                    base_oid: base_oid.to_owned(),
                    opened: false,
                })
                .as_ref(),
        )?;
        workspace
            .open_app_worktrees_at(app_starts)
            .with_context(|| {
                format!(
                    "open the new chat's asset repository worktrees; it is retained at {}",
                    workspace.directory.display()
                )
            })?;
        Ok(workspace)
    }

    /// Idempotent create/recover for host retries after a pre-transcript crash: reuses an existing
    /// worktree/branch only when its full topology matches `identity` and untouched base commit.
    #[cfg(any(test, feature = "test-support"))]
    pub fn create_at_with_identity(
        canonical_root: &Path,
        chat_id: u64,
        requested_base_oid: &str,
        base_branch: &str,
        identity: &str,
    ) -> Result<Self> {
        Self::create_forked_with_identity(
            canonical_root,
            chat_id,
            requested_base_oid,
            base_branch,
            requested_base_oid,
            identity,
            None,
        )
    }

    /// Creates or recovers a worktree on `requested_start_oid` measured against `base_oid` (both
    /// equal for new chats; parent's tip and base for forked chats).
    #[cfg(any(test, feature = "test-support"))]
    fn create_forked_with_identity(
        canonical_root: &Path,
        chat_id: u64,
        requested_start_oid: &str,
        base_branch: &str,
        base_oid: &str,
        identity: &str,
        requested_storage: Option<&Path>,
    ) -> Result<Self> {
        validate_chat_identity(identity)?;
        let (canonical_root, common_git_directory) = resolve_canonical_repository(canonical_root)?;
        let expression = format!("{requested_start_oid}^{{commit}}");
        let start_oid = checkout_git_stdout(
            &canonical_root,
            &["rev-parse", "--verify", &expression],
            "resolve the exact commit a private chat worktree starts on",
        )?
        .trim()
        .to_owned();
        if start_oid != requested_start_oid {
            bail!("a chat worktree's start did not resolve to the exact requested commit");
        }

        // Per-chat ref subdir lets Bubblewrap bind only this branch's lock-file parent writable
        // without exposing other chats' refs.
        let branch = format!("mutator/{identity}/chat-{chat_id}");
        let linked_worktree = linked_worktree_for_branch(&canonical_root, &branch)?;
        if let Some(existing) = linked_worktree.as_ref() {
            if fs::symlink_metadata(existing).is_ok() {
                let workspace = Self::attach(
                    &canonical_root,
                    identity,
                    existing,
                    &branch,
                    base_branch,
                    base_oid,
                )?;
                workspace.ensure_pristine_start_for_recovered_creation(&start_oid)?;
                workspace.inherit_canonical_build_if_eligible();
                workspace.seed_managed_x_server_cache_if_available();
                return Ok(workspace);
            }
        }
        let mut placement_lock = None;
        let selected = match (linked_worktree.as_ref(), requested_storage) {
            (Some(existing), _) => existing
                .parent()
                .context("Git's missing private chat worktree has no storage directory")?
                .to_path_buf(),
            (None, Some(storage)) => storage.to_path_buf(),
            (None, None) => {
                let store = ChatStore::open(&canonical_root)?;
                let (storage, lock) = reserve_worktree_storage_directory(&canonical_root, &store)?;
                placement_lock = Some(lock);
                storage
            }
        };
        let storage = validated_worktree_storage_directory(
            &canonical_root,
            &common_git_directory,
            &selected,
        )?;
        let expected_leaf = format!("chat-{chat_id}-{identity}");
        let path = match linked_worktree {
            Some(existing) => {
                ensure!(
                    existing.is_absolute()
                        && existing.parent() == Some(storage.as_path())
                        && existing.file_name() == Some(OsStr::new(&expected_leaf)),
                    "Git's missing private chat worktree {} does not match chat {identity}",
                    existing.display()
                );
                existing
            }
            None => storage.join(expected_leaf),
        };

        if fs::symlink_metadata(&path).is_ok() {
            drop(placement_lock.take());
            let workspace = Self::attach(
                &canonical_root,
                identity,
                &path,
                &branch,
                base_branch,
                base_oid,
            )?;
            workspace.ensure_pristine_start_for_recovered_creation(&start_oid)?;
            workspace.inherit_canonical_build_if_eligible();
            workspace.seed_managed_x_server_cache_if_available();
            return Ok(workspace);
        }

        let branch_reference = format!("refs/heads/{branch}");
        let branch_exists = checkout_git_status(
            &canonical_root,
            &["show-ref", "--verify", "--quiet", &branch_reference],
            "check idempotent prepared-chat branch",
        )?;
        // Reflog pinning failure is non-fatal: chat startup proceeds (changed-file tracking
        // degrades to reading the branch as it stands) rather than blocking user work.
        let repository = seeddesk_agent_git::AgentRepository::open(&common_git_directory)?;
        if let Err(error) = retain_chat_branch_reflogs(&repository) {
            let _ = crate::diagnostic_line(format!(
                "mutator_chat_reflog_retention_failed chat={identity} error={error:#}\n"
            ));
        }

        let path_text = path
            .to_str()
            .context("a chat's worktree path is not UTF-8")?;
        let arguments: Vec<&str> = if branch_exists {
            vec!["--quiet", "--force", path_text, &branch]
        } else {
            vec!["--quiet", "-b", &branch, path_text, &start_oid]
        };
        let worktree_creation_started = seeddesk_core::clock::measurement();
        let output = add_worktree_in_new_folder(
            &repository,
            &path,
            &arguments,
            "create private Mutator Git worktree",
        )?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            bail!(
                "create private Mutator Git worktree {} failed with {}{}",
                path.display(),
                output.status,
                if stderr.is_empty() {
                    String::new()
                } else {
                    format!(": {stderr}")
                }
            );
        }
        // Release placement_lock before slow seeding; the created directory itself now reserves the
        // slot.
        drop(placement_lock.take());

        let _ = diagnostic_timing(format!(
            "mutator_git_worktree_created chat={} elapsed_ms={}\n",
            identity,
            elapsed_milliseconds(worktree_creation_started)
        ));

        seeddesk_workflow::worktree_storage::artifacts::activate_chat_storage(
            &common_git_directory,
            &path,
            identity,
        )?;
        let workspace = Self::from_checkout(
            canonical_root,
            common_git_directory,
            identity.to_owned(),
            path,
            branch,
            base_branch.to_owned(),
            base_oid.to_owned(),
        )?;
        workspace.ensure_pristine_start_for_recovered_creation(&start_oid)?;
        workspace.inherit_canonical_build_if_eligible();
        workspace.seed_managed_x_server_cache_if_available();
        Ok(workspace)
    }

    /// Best-effort optimization seeding canonical's passed build onto a pristine worktree; logs
    /// refusals to host diagnostics so a missing baseline is distinguishable from a later `make
    /// check` failure.
    pub fn inherit_canonical_build_if_eligible(&self) {
        if !self.has_worktree() {
            return;
        }
        let runtime_started = seeddesk_core::clock::measurement();
        let runtime_outcome = match inherit_canonical_build(self) {
            Ok(Some(receipt)) => {
                let selection = receipt
                    .gate_scope()
                    .map_or_else(|| "none".to_owned(), encode_gate_scope);
                let _ = diagnostic_line(format!(
                    "mutator_canonical_build_inherited chat={} revision={} selection={} runtime_revision={}\n",
                    self.identity, receipt.head_oid, selection, receipt.runtime_head_oid
                ));
                "inherited"
            }
            Ok(None) => "unavailable",
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_canonical_build_inheritance_failed chat={} revision={} reason={}\n",
                    self.identity,
                    self.base_oid,
                    bounded_one_line(&format!("{error:#}"), 1024, "no reason given")
                ));
                "failed"
            }
        };
        let _ = diagnostic_timing(format!(
            "mutator_canonical_runtime_inheritance_checked chat={} outcome={} elapsed_ms={}\n",
            self.identity,
            runtime_outcome,
            elapsed_milliseconds(runtime_started)
        ));

        let baseline_started = seeddesk_core::clock::measurement();
        let baseline_outcome = match seed_vm_baseline_from_inherited_build(self) {
            Ok(Some(receipt)) => {
                let _ = diagnostic_line(format!(
                    "mutator_vm_baseline_seeded chat={} revision={}\n",
                    self.identity, receipt.head_oid
                ));
                "inherited"
            }
            Ok(None) => "unavailable",
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_vm_baseline_seed_failed chat={} revision={} reason={}\n",
                    self.identity,
                    self.base_oid,
                    bounded_one_line(&format!("{error:#}"), 1024, "no reason given")
                ));
                "failed"
            }
        };
        let _ = diagnostic_timing(format!(
            "mutator_vm_baseline_inheritance_checked chat={} outcome={} elapsed_ms={}\n",
            self.identity,
            baseline_outcome,
            elapsed_milliseconds(baseline_started)
        ));
    }

    /// Best-effort optimization seeding the cached X server build (commit-independent, validated by
    /// recipe digest/receipt); logs refusals to host diagnostics so a cold `make vm-build` is
    /// explainable.
    pub(super) fn seed_managed_x_server_cache_if_available(&self) {
        if !self.has_worktree() {
            return;
        }
        let started = seeddesk_core::clock::measurement();
        let outcome = match seed_managed_x_server_cache(self) {
            Ok(Some(source)) => {
                let _ = diagnostic_line(format!(
                    "mutator_x_server_cache_seeded chat={} source={source}\n",
                    self.identity
                ));
                "inherited"
            }
            Ok(None) => "unavailable",
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_x_server_cache_seed_failed chat={} reason={}\n",
                    self.identity,
                    bounded_one_line(&format!("{error:#}"), 1024, "no reason given")
                ));
                "failed"
            }
        };
        let _ = diagnostic_timing(format!(
            "mutator_x_server_cache_inheritance_checked chat={} outcome={} elapsed_ms={}\n",
            self.identity,
            outcome,
            elapsed_milliseconds(started)
        ));
    }

    #[cfg(any(test, feature = "test-support"))]
    fn ensure_pristine_start_for_recovered_creation(&self, start_oid: &str) -> Result<()> {
        let git = self.chat_git()?;
        let head = git.head()?;
        ensure!(
            head == start_oid,
            "recovered prepared-chat worktree moved away from the commit it was assigned"
        );
        let status = git.stdout(
            git.tree()
                .status(&["--porcelain=v1", "--untracked-files=all"]),
            "verify recovered prepared-chat worktree is untouched",
        )?;
        ensure!(
            status.trim().is_empty(),
            "recovered prepared-chat worktree contains unexpected changes"
        );
        Ok(())
    }

    /// Duplicates `source` at its committed `HEAD` with non-generated working tree files overlaid,
    /// preserving `source`'s `base_oid` so proposal eligibility stays measured from where the work
    /// began.
    pub fn duplicate(source: &ChatWorkspace, chat_id: u64) -> Result<Self> {
        source.validate_git_topology()?;
        let identity = uuid::Uuid::new_v4().simple().to_string();
        // A duplicate is a new chat, so it has a workspace. It takes the
        // source's worktree — committed history and uncommitted files — when
        // the source has one; files elsewhere in a workspace stay with it.
        let source_head = if source.has_worktree() {
            Some(source.chat_git()?.head()?)
        } else {
            None
        };
        let app_starts = source.app_worktree_starts()?;
        let mut workspace = Self::create_workspace_with_identity(
            &source.canonical_root,
            chat_id,
            &identity,
            &source.base_branch,
            &source.base_oid,
            source_head
                .as_ref()
                .map(|head| crate::ChatWorktreeRecord {
                    repository: super::model::SEEDDESK_REPOSITORY_NAME.to_owned(),
                    start_oid: head.clone(),
                    base_branch: source.base_branch.clone(),
                    base_oid: source.base_oid.clone(),
                    opened: false,
                })
                .as_ref(),
        )?;
        if let Some(source_head) = source_head {
            copy_workspace_contents(&source.path, &workspace.path).with_context(|| {
                format!(
                    "copy source chat working directory; the partial duplicate is retained at {}",
                    workspace.path.display()
                )
            })?;
            let source_head_after = source.chat_git()?.head()?;
            if source_head_after != source_head {
                bail!(
                    "source chat changed commits while it was duplicated; the partial duplicate is retained at {}",
                    workspace.path.display()
                );
            }
            // The copy replaced everything but the worktree's Git pointer and
            // the cached X server among it.
            workspace.seed_managed_x_server_cache_if_available();
        }
        workspace
            .open_app_worktrees_at(&app_starts)
            .with_context(|| {
                format!(
                    "open the duplicate's asset repository worktrees; the partial duplicate is \
                 retained at {}",
                    workspace.directory.display()
                )
            })?;
        for source_worktree in &source.app_worktrees {
            let duplicate = workspace
                .app_worktree(&source_worktree.repository)
                .context("the duplicate lost an asset repository worktree it just opened")?
                .path
                .clone();
            copy_workspace_contents(&source_worktree.path, &duplicate).with_context(|| {
                format!(
                    "copy the source chat's {} worktree; the partial duplicate is retained at {}",
                    source_worktree.repository,
                    workspace.directory.display()
                )
            })?;
        }
        Ok(workspace)
    }

    /// Validates a chat's recorded storage root, path leaf, branch, and account-private storage
    /// base before restoring or removing anything, without requiring the directory itself to exist
    /// (archived chats delete it).
    pub(super) fn recorded_location(
        canonical_root: &Path,
        identity: &str,
        path: &Path,
        branch: &str,
    ) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let (canonical_root, common_git_directory) = resolve_canonical_repository(canonical_root)?;
        let storage = Self::recorded_location_in_trusted_base(
            &canonical_root,
            &common_git_directory,
            identity,
            path,
            branch,
        )?;
        Ok((canonical_root, common_git_directory, storage))
    }

    /// Must be called (or `refuse_shared_worktree_storage_base`) before modifying recorded storage;
    /// refuses shared bases with `StorageNotPrivate` so the window reports it once instead of
    /// retrying endlessly.
    pub(crate) fn recorded_location_in_trusted_base(
        canonical_root: &Path,
        common_git_directory: &Path,
        identity: &str,
        path: &Path,
        branch: &str,
    ) -> Result<PathBuf> {
        let storage = Self::recorded_location_in_repository(
            canonical_root,
            common_git_directory,
            identity,
            path,
            branch,
        )?;
        let base = storage
            .parent()
            .and_then(Path::parent)
            .context("recorded Mutator worktree storage has no base")?;
        refuse_shared_worktree_storage_base(base)?;
        Ok(storage)
    }

    /// Validates a recorded location using pre-resolved `canonical_root`/`common_git_directory`,
    /// avoiding per-header sandboxed Git process spawns when scanning every durable chat header.
    pub(super) fn recorded_location_in_repository(
        canonical_root: &Path,
        common_git_directory: &Path,
        identity: &str,
        path: &Path,
        branch: &str,
    ) -> Result<PathBuf> {
        let storage = path
            .parent()
            .context("recorded Mutator worktree has no storage directory")?
            .to_path_buf();
        let (_, repository_name) = worktree_storage_names(canonical_root)?;
        if !path.is_absolute()
            || !mutator_worktree_storage_has_repository_shape(&storage, repository_name)
        {
            bail!(
                "recorded Mutator worktree {} is outside a repository worktree storage directory",
                path.display()
            );
        }
        let resolved_storage = fs::canonicalize(&storage).with_context(|| {
            format!(
                "resolve recorded Mutator worktree storage {}",
                storage.display()
            )
        })?;
        ensure!(
            resolved_storage == storage,
            "recorded Mutator worktree storage {} is not canonical",
            storage.display()
        );
        validate_mutator_worktree_storage_marker(&storage, common_git_directory)?;
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(&format!("-{identity}")))
        {
            return Err(
                anyhow::Error::new(ChatStartupRefusalReason::RecordDamaged).context(format!(
                    "recorded Mutator worktree {} is not named for chat {identity}",
                    path.display()
                )),
            );
        }
        if !branch.starts_with(&format!("mutator/{identity}/")) {
            return Err(
                anyhow::Error::new(ChatStartupRefusalReason::RecordDamaged).context(format!(
                    "recorded branch {branch} does not belong to chat {identity}"
                )),
            );
        }
        Ok(storage)
    }

    /// Attaches a stored worktree after verifying identity, branch/detached-HEAD, and
    /// `validate_git_topology`—never binds an unverified recorded path writable in the sandbox.
    pub fn attach(
        canonical_root: &Path,
        identity: &str,
        path: &Path,
        branch: &str,
        base_branch: &str,
        base_oid: &str,
    ) -> Result<Self> {
        let (canonical_root, common_git_directory, storage) =
            Self::recorded_location(canonical_root, identity, path, branch)?;
        let path = fs::canonicalize(path).with_context(|| {
            format!(
                "resolve the recorded Mutator worktree {}; it is gone if the chat's checkout was removed",
                path.display()
            )
        })?;
        if path.parent() != Some(storage.as_path()) {
            return Err(anyhow::Error::new(ChatStartupRefusalReason::WorkspaceMoved).context(format!(
                "recorded Mutator worktree {} resolves outside this repository's worktree storage {}",
                path.display(),
                storage.display()
            )));
        }
        require_owned_real_directory(&path, "recorded Mutator worktree")?;
        super::chat_branch::require_own_chat_head(
            &super::git::ChatGit::open_for_reading(&common_git_directory, &path)?,
            super::model::SEEDDESK_REPOSITORY_NAME,
            identity,
            branch,
        )?;
        Self::from_checkout(
            canonical_root,
            common_git_directory,
            identity.to_owned(),
            path,
            branch.to_owned(),
            base_branch.to_owned(),
            base_oid.to_owned(),
        )
    }

    /// Attaches a stored checkout or recreates it from its retained branch if archived;
    /// intentionally restores committed history only, as archived dirty/untracked files were
    /// disposable.
    pub fn attach_or_recreate(
        canonical_root: &Path,
        identity: &str,
        path: &Path,
        branch: &str,
        base_branch: &str,
        base_oid: &str,
    ) -> Result<Self> {
        match fs::symlink_metadata(path) {
            Ok(_) => {
                return Self::attach(
                    canonical_root,
                    identity,
                    path,
                    branch,
                    base_branch,
                    base_oid,
                )
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect recorded Mutator worktree {}", path.display())
                })
            }
        }

        let (canonical_root, _, _) =
            Self::recorded_location(canonical_root, identity, path, branch)?;
        let branch_reference = format!("refs/heads/{branch}");
        if !checkout_git_status(
            &canonical_root,
            &["show-ref", "--verify", "--quiet", &branch_reference],
            "verify archived Mutator branch",
        )? {
            return Err(anyhow::Error::new(ChatStartupRefusalReason::BranchGone).context(format!(
                "archived chat {identity} cannot restore its workspace because branch {branch} is gone"
            )));
        }
        let (_, common_git_directory) = resolve_canonical_repository(&canonical_root)?;
        let repository = seeddesk_agent_git::AgentRepository::open(&common_git_directory)?;
        let output = add_worktree_in_new_folder(
            &repository,
            path,
            &[
                "--quiet",
                "--force",
                path.to_str()
                    .context("a chat's worktree path is not UTF-8")?,
                branch,
            ],
            "restore archived Mutator Git worktree",
        )?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            bail!(
                "restore archived Mutator Git worktree {} failed with {}{}",
                path.display(),
                output.status,
                if stderr.is_empty() {
                    String::new()
                } else {
                    format!(": {stderr}")
                }
            );
        }
        Self::attach(
            &canonical_root,
            identity,
            path,
            branch,
            base_branch,
            base_oid,
        )
        .with_context(|| {
            format!(
                "validate restored archived Mutator worktree {}",
                path.display()
            )
        })
    }

    /// Attaches, recreates, or materializes a chat; `may_create` must come from the deferred bit +
    /// missing materialization marker (never inferred from a missing path, so archived chats with
    /// lost branches error instead of resetting), and unstarted legacy checkouts refuse with
    /// `OldCheckoutNeverStarted` so the window won't retry.
    pub fn attach_recreate_or_materialize(
        canonical_root: &Path,
        identity: &str,
        path: &Path,
        branch: &str,
        base_branch: &str,
        base_oid: &str,
        may_create: bool,
    ) -> Result<Self> {
        if may_create {
            return Err(
                anyhow::Error::new(ChatStartupRefusalReason::OldCheckoutNeverStarted).context(
                    format!(
                        "chat {identity} was prepared with a checkout of its own at {}, which is no longer made",
                        path.display()
                    ),
                ),
            );
        }
        Self::attach_or_recreate(
            canonical_root,
            identity,
            path,
            branch,
            base_branch,
            base_oid,
        )
    }

    /// Derive and validate everything the sandbox mounts from an existing
    /// private checkout: its Git topology, its private VM cache mountpoint,
    /// and its build receipt location.
    pub fn from_checkout(
        canonical_root: PathBuf,
        common_git_directory: PathBuf,
        identity: String,
        path: PathBuf,
        branch: String,
        base_branch: String,
        base_oid: String,
    ) -> Result<Self> {
        if !is_chat_identity(&identity) {
            bail!("{identity:?} does not name a Mutator chat");
        }
        create_or_verify_real_subdirectory(
            &canonical_root,
            Path::new("tests/vm/cache"),
            "shared immutable VM cache",
        )?;

        // The private directory is the one the worktree's own pointer names,
        // read without following a link; Git is never asked where it is.
        let pointer = read_git_topology_file(&path.join(".git"), "Mutator worktree Git pointer")?;
        let private_git_directory = PathBuf::from(
            std::str::from_utf8(&pointer)
                .ok()
                .and_then(|pointer| pointer.strip_prefix("gitdir: "))
                .and_then(|pointer| pointer.strip_suffix('\n'))
                .context("the Mutator worktree Git pointer names no Git directory")?,
        );
        let private_git_directory =
            fs::canonicalize(&private_git_directory).with_context(|| {
                format!(
                    "resolve private Mutator Git directory {}",
                    private_git_directory.display()
                )
            })?;
        require_owned_real_directory(&private_git_directory, "private Mutator Git directory")?;
        let worktrees_directory = require_real_subdirectory(
            &common_git_directory,
            Path::new("worktrees"),
            "common linked-worktree directory",
        )?;
        if private_git_directory.parent() != Some(worktrees_directory.as_path()) {
            bail!(
                "private Mutator Git directory {} is outside the canonical linked-worktree directory {}",
                private_git_directory.display(),
                worktrees_directory.display()
            );
        }
        let worktree_git_pointer =
            read_git_topology_file(&path.join(".git"), "Mutator worktree Git pointer")?;
        let common_directory_pointer = read_git_topology_file(
            &private_git_directory.join("commondir"),
            "Mutator common-directory pointer",
        )?;
        let worktree_directory_pointer = read_git_topology_file(
            &private_git_directory.join("gitdir"),
            "Mutator worktree-directory pointer",
        )?;
        use seeddesk_workflow::worktree_storage::artifacts::{
            chat_payload_root, chat_store, ChatStoreKind,
        };
        let private_state_directory = chat_payload_root(&common_git_directory, &identity)?;
        let build_proof_path =
            chat_store(&common_git_directory, &identity, ChatStoreKind::Proof)?.join(&identity);
        let vm_lab_path =
            chat_store(&common_git_directory, &identity, ChatStoreKind::Lab)?.join(&identity);
        let vm_baseline_path =
            chat_store(&common_git_directory, &identity, ChatStoreKind::Baseline)?.join(&identity);

        let workspace = Self {
            identity,
            canonical_root,
            directory: path.clone(),
            path,
            layout: WorkspaceLayout::Worktree,
            worktree_open: true,
            common_git_directory,
            private_git_directory,
            private_state_directory,
            worktree_git_pointer,
            common_directory_pointer,
            worktree_directory_pointer,
            build_proof_path,
            vm_lab_path,
            vm_baseline_path,
            branch,
            base_branch,
            base_oid,
            app_worktrees: Vec::new(),
        };
        workspace.validate_git_topology()?;
        Ok(workspace)
    }

    pub fn validate_git_topology(&self) -> Result<()> {
        for (path, label) in [
            (
                self.common_git_directory.as_path(),
                "canonical common Git directory",
            ),
            (
                self.private_git_directory.as_path(),
                "private Mutator Git directory",
            ),
        ] {
            require_owned_real_directory(path, label)?;
            if fs::canonicalize(path)? != path {
                bail!("Mutator Git topology changed: {label} is no longer canonical");
            }
        }
        let expected_worktrees_directory = self.common_git_directory.join("worktrees");
        if self.private_git_directory.parent() != Some(expected_worktrees_directory.as_path()) {
            bail!(
                "Mutator Git topology changed: private Git directory left the canonical linked-worktree directory"
            );
        }
        // A workspace chat that has not opened its worktree has only its
        // private Git directory, kept for the worktree it may open.
        if !self.worktree_open {
            return Ok(());
        }
        for (path, expected, label) in [
            (
                self.path.join(".git"),
                self.worktree_git_pointer.as_slice(),
                "Mutator worktree Git pointer",
            ),
            (
                self.private_git_directory.join("commondir"),
                self.common_directory_pointer.as_slice(),
                "Mutator common-directory pointer",
            ),
            (
                self.private_git_directory.join("gitdir"),
                self.worktree_directory_pointer.as_slice(),
                "Mutator worktree-directory pointer",
            ),
        ] {
            if read_git_topology_file(&path, label)?.as_slice() != expected {
                bail!(
                    "Mutator Git topology changed: {label} no longer matches its creation identity"
                );
            }
        }

        // The worktree opens as a linked worktree of the recorded common
        // Git directory, on its own private directory there, without asking
        // Git where either is (`seeddesk_agent_git::AgentTree::open`).
        let opened = self.chat_git()?;
        if opened.tree().private_path() != self.private_git_directory {
            bail!(
                "Mutator Git topology changed: private directory is {}, expected {}",
                opened.tree().private_path().display(),
                self.private_git_directory.display()
            );
        }
        Ok(())
    }
}
