use crate::{
    agent_home_directory, diagnostic_line, prepare_worktree_storage_base, report_lock_contention,
    resolve_canonical_repository, shared_seeddesk_state_directory, sync_directory,
    worktree_storage_directory, worktree_storage_names, worktree_storage_path_at_base,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::{
    lock_diagnostics::{
        publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockAttempt, LockMode,
        LockProvenance,
    },
    vm_slots::{MAX_MUTATOR_SETTINGS_BYTES, MUTATOR_SETTINGS_FILE_NAME},
};
use seeddesk_workflow::gate_slots::{
    valid_test_worker_cpu_target, MAX_TEST_WORKER_CPU_TARGET_PERCENT,
    MIN_TEST_WORKER_CPU_TARGET_PERCENT,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Durable Mutator settings file and lock beside chat/usage stores in shared Git state; all
/// repository windows share it for Test Worker Pool and sandbox-mount choices.
pub const MUTATOR_SETTINGS_LOCK_NAME: &str = ".mutator-settings.lock";
pub use seeddesk_core::vm_slots::MUTATOR_SETTINGS_SCHEMA;
pub const MAX_MUTATOR_SETTINGS_TEMP_SCANS: usize = 256;
pub const MAX_MUTATOR_SETTINGS_TEMP_CLEANUPS: usize = 64;
/// How many extra read-only directories a repository's chats may carry. The
/// list is an allow list the user curates, not a dump of `$HOME`.
pub const MAX_AGENT_READ_ONLY_MOUNTS: usize = 32;
/// Longer than any honest absolute directory path this host can need.
pub const MAX_AGENT_READ_ONLY_MOUNT_BYTES: usize = 4096;
/// A handful of independent filesystems is useful; an unbounded list would
/// turn every New chat capacity poll and sandbox launch into an unbounded host
/// filesystem walk.
pub const MAX_WORKTREE_STORAGE_BASES: usize = 16;
/// Storage bases and read-only mounts share the host's honest absolute-path
/// ceiling. Colons are refused separately because the agent environment uses
/// the platform path-list encoding for its read-only worktree catalog.
pub const MAX_WORKTREE_STORAGE_BASE_BYTES: usize = MAX_AGENT_READ_ONLY_MOUNT_BYTES;
pub const DEFAULT_LIVE_CHAT_HOST_LIMIT: usize = 256;
pub const MAX_LIVE_CHAT_HOST_LIMIT: usize = 4096;

pub const fn default_live_chat_host_limit() -> usize {
    DEFAULT_LIVE_CHAT_HOST_LIMIT
}

/// The live chat limits Settings steps through: every count up to 8, then
/// steps that grow with the count, so a few presses reach either end of
/// 1–4096 and every stop is a round number.
const LIVE_CHAT_HOST_LIMIT_STOPS: &[usize] = &[
    1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 16, 20, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024,
    1536, 2048, 3072, 4096,
];

pub fn stepped_live_chat_host_limit(limit: usize, raise: bool) -> usize {
    if raise {
        LIVE_CHAT_HOST_LIMIT_STOPS
            .iter()
            .copied()
            .find(|stop| *stop > limit)
            .unwrap_or(limit)
    } else {
        LIVE_CHAT_HOST_LIMIT_STOPS
            .iter()
            .rev()
            .copied()
            .find(|stop| *stop < limit)
            .unwrap_or(limit)
    }
}

fn validate_live_chat_host_limit(limit: usize) -> Result<usize> {
    ensure!(
        (1..=MAX_LIVE_CHAT_HOST_LIMIT).contains(&limit),
        "The live chat limit must be between 1 and 4096."
    );
    Ok(limit)
}

/// Whether the person's Mutator settings turn Maintainer Mode on, read from
/// the file so that a choice made in any window applies at once. A file that
/// cannot be read or trusted turns it off.
#[must_use]
pub fn maintainer_mode(shared_state_directory: &Path) -> bool {
    #[derive(Deserialize)]
    struct MaintainerSetting {
        schema: u32,
        #[serde(default)]
        maintainer_mode: bool,
    }
    matches!(
        seeddesk_core::vm_slots::read_mutator_settings::<MaintainerSetting>(
            shared_state_directory
        ),
        Ok(Some((_, setting)))
            if setting.schema == MUTATOR_SETTINGS_SCHEMA && setting.maintainer_mode
    )
}

/// Mirror Maintainer Mode to home (MAINTAINER_MODE_PATH) for Settings and desktop update warnings
/// that cannot read repo settings; leave unchanged values untouched so file watchers do not wake.
pub fn publish_maintainer_mode(home: &Path, on: bool) -> Result<()> {
    use seeddesk_ui::network_activity::{
        maintainer_mode_path, read_maintainer_mode, MaintainerModeDocument,
    };
    let path = maintainer_mode_path(home);
    if read_maintainer_mode(home) == on && fs::symlink_metadata(&path).is_ok() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let bytes = serde_json::to_vec(&MaintainerModeDocument::new(on))?;
    seeddesk_atomic_file::write(&path, bytes)
        .with_context(|| format!("publish Maintainer Mode in {}", path.display()))
}

/// Settings publication is atomic. Host admission reads the same repository
/// setting in every guardian and host, including after a live limit change.
pub fn read_live_chat_host_limit(directory: &Path) -> Result<usize> {
    let limit =
        match seeddesk_core::vm_slots::read_mutator_settings::<MutatorSettingsFile>(directory)? {
            Some((_, settings)) => {
                ensure!(
                    settings.schema == MUTATOR_SETTINGS_SCHEMA,
                    "Unsupported Mutator settings schema."
                );
                settings.live_chat_host_limit
            }
            None => DEFAULT_LIVE_CHAT_HOST_LIMIT,
        };
    validate_live_chat_host_limit(limit)
}
/// The person's own OpenAI-compatible endpoint for Pi chats: its address and
/// the model it serves. The endpoint key is held beside the Mutator's private
/// Pi agent directory, never in this shared file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PiProviderConfig {
    pub base_url: String,
    pub model_id: String,
}

/// Durable per-repository settings shared across all windows, holding Test Worker Pool choices and
/// read-only host mounts restored after the home allowlist.
#[derive(Clone, Debug)]
pub struct MutatorSettingsStore {
    pub path: PathBuf,
    pub canonical_root: PathBuf,
    pub common_git_directory: PathBuf,
    pub durability: Arc<Mutex<Option<String>>>,
    pub cleanup_cursor: Arc<Mutex<Option<fs::ReadDir>>>,
}

/// Snapshot of settings for the UI panel, read under one store lock so CPU target and both
/// directory lists come from a single publication without cross-window tearing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelSettings {
    pub mounts: Vec<PathBuf>,
    /// The Test Worker Pool's CPU target somebody chose, in percent, or `None`
    /// while the pool uses its default.
    pub cpu_target_percent: Option<u8>,
    pub worktree_storage_bases: Vec<PathBuf>,
}

/// Preserve unknown fields across mixed-version builds sharing the file, and decode via
/// crate::RecordedBackend so retired "cursor" entries are ignored while unknown providers still
/// fail.
fn deserialize_recorded_backends<'de, D>(
    deserializer: D,
) -> std::result::Result<std::collections::BTreeSet<crate::Backend>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let recorded = Vec::<crate::RecordedBackend>::deserialize(deserializer)?;
    Ok(recorded
        .into_iter()
        .filter_map(crate::RecordedBackend::active)
        .collect())
}

/// A model a newer build added, which this build cannot name, reads as no
/// remembered model rather than as a settings file this build cannot read.
fn deserialize_recorded_model<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<crate::AgentModel>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let recorded = Option::<Box<serde_json::value::RawValue>>::deserialize(deserializer)?;
    Ok(recorded.and_then(|raw| serde_json::from_str(raw.get()).ok()))
}

fn deserialize_recorded_provider_paths<'de, D>(
    deserializer: D,
) -> std::result::Result<std::collections::BTreeMap<crate::Backend, PathBuf>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let recorded =
        std::collections::BTreeMap::<crate::RecordedBackend, PathBuf>::deserialize(deserializer)?;
    Ok(recorded
        .into_iter()
        .filter_map(|(backend, path)| backend.active().map(|active| (active, path)))
        .collect())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MutatorSettingsFile {
    pub schema: u32,
    #[serde(default = "default_live_chat_host_limit")]
    pub live_chat_host_limit: usize,
    /// Explicit opt-in. Older files and new installations enable no provider.
    #[serde(default, deserialize_with = "deserialize_recorded_backends")]
    pub enabled_providers: std::collections::BTreeSet<crate::Backend>,
    /// An absent path uses executable discovery. A changed path disables that
    /// provider until the person checks the new installation.
    #[serde(default, deserialize_with = "deserialize_recorded_provider_paths")]
    pub provider_paths: std::collections::BTreeMap<crate::Backend, PathBuf>,
    /// The person's own OpenAI-compatible endpoint for Pi chats; absent until
    /// they save one in Settings → Providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_provider: Option<crate::PiProviderConfig>,
    /// A provider remains usable for chats with automatic usage polling off.
    /// Older settings keep the existing polling choice for enabled providers.
    #[serde(default, deserialize_with = "deserialize_recorded_backends")]
    pub usage_polling_disabled: std::collections::BTreeSet<crate::Backend>,
    pub read_only_mounts: Vec<String>,
    /// Additional base directories considered for new chat worktrees. The
    /// canonical checkout's sibling base is implicit and cannot be removed.
    #[serde(default)]
    pub worktree_storage_bases: Vec<String>,
    /// Scheduler CPU target in percent (`None` = pool default, including pre-existing files);
    /// replaces separate VM/gate capacities which older windows may still write and this build
    /// ignores.
    #[serde(default)]
    pub cpu_target_percent: Option<u8>,
    /// Build a complete generation's preview only when a VM job needs it or
    /// the person requests it. Older settings keep that existing behaviour.
    #[serde(default = "default_build_previews_on_demand")]
    pub build_previews_on_demand: bool,
    /// Hold root-code changes for manual Merge untested instead of auto-merging (defaults to on for
    /// older settings); read by merge manager and chat hosts via
    /// seeddesk_workflow::preview_closure::root_code_stops_automatic_merges.
    #[serde(default = "default_root_code_stops_automatic_merges")]
    pub root_code_stops_automatic_merges: bool,
    /// Allow terminal chats to auto-start prepared Mutator chats instead of waiting for the user to
    /// open them; defaults to off so only a user press starts an agent.
    #[serde(default)]
    pub terminal_chats_start_mutator_chats: bool,
    /// Push landed work to each repository's `origin` (defaults to off so nothing publishes without
    /// opt-in); read by the merge manager via seeddesk_workflow::origin_push::pushes_landed_work.
    #[serde(default)]
    pub push_landed_work_to_origin: bool,
    /// Enable maintainer UI and tools (Review PR, Harness wishlist, Flake hunt, Release Gate, agent
    /// maintainer tools); defaults to off and is read by chat hosts via [`maintainer_mode`].
    #[serde(default)]
    pub maintainer_mode: bool,
    /// The wall-clock millisecond a five-minute attention silence runs out
    /// at, or `None` while none stands. Absent from older files, which means
    /// attention is announced.
    #[serde(default)]
    pub attention_silenced_until_unix_ms: Option<u64>,
    /// Keep attention silenced until the person enables it again, across
    /// windows and restarts.
    #[serde(default)]
    pub attention_silenced_until_enabled: bool,
    /// Last update-chat model (falls back to picker's first model if absent or no longer offered);
    /// models unknown to this build are left in the file for the build that wrote them.
    #[serde(
        default,
        deserialize_with = "deserialize_recorded_model",
        skip_serializing_if = "Option::is_none"
    )]
    pub upgrade_chat_model: Option<crate::AgentModel>,
}

/// The typed choices and the untouched JSON values from one locked read.
struct SettingsTransaction {
    settings: MutatorSettingsFile,
    fields: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>>,
}

pub const fn default_build_previews_on_demand() -> bool {
    true
}

pub const fn default_root_code_stops_automatic_merges() -> bool {
    seeddesk_workflow::preview_closure::ROOT_CODE_STOPS_AUTOMATIC_MERGES_BY_DEFAULT
}

impl MutatorSettingsFile {
    pub fn attention_silence(&self) -> AttentionSilence {
        if self.attention_silenced_until_enabled {
            AttentionSilence::UntilEnabled
        } else {
            self.attention_silenced_until_unix_ms
                .map_or(AttentionSilence::Enabled, AttentionSilence::Temporary)
        }
    }
}

/// The fingerprint of one published settings file: the inode a publication
/// installed, its length, and when it was written.
pub type SettingsRevision = (u64, u64, i64, i64);

impl MutatorSettingsStore {
    pub fn open(canonical_root: &Path) -> Result<Self> {
        let (canonical_root, common_git_directory) = resolve_canonical_repository(canonical_root)?;
        let shared_state_directory = shared_seeddesk_state_directory(&common_git_directory)?;
        let store = Self {
            path: shared_state_directory.join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root,
            common_git_directory,
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        let lock = store.lock(CrossProcessLockPurpose::MutatorSettingsInitialize)?;
        store.cleanup_temporary_files_locked()?;
        drop(lock);
        Ok(store)
    }

    pub fn provider_choice_snapshot(
        &self,
        backend: crate::Backend,
    ) -> Result<(bool, Option<SettingsRevision>)> {
        let _lock = self.lock(CrossProcessLockPurpose::MutatorSettingsRead)?;
        let settings = self.load_locked()?;
        Ok((
            settings.enabled_providers.contains(&backend),
            self.revision(),
        ))
    }

    pub fn finish_provider_setup(
        &self,
        backend: crate::Backend,
        expected: Option<SettingsRevision>,
    ) -> Result<()> {
        self.update_fallible(|settings| {
            ensure!(self.revision() == expected,
                "Settings changed while {} was being checked. Check and enable it again to confirm your current choice.", backend.label());
            settings.enabled_providers.insert(backend);
            Ok(())
        }).map(|_| ())
    }

    pub fn set_provider_enabled(&self, backend: crate::Backend, enabled: bool) -> Result<()> {
        self.update(|settings| {
            if enabled {
                settings.enabled_providers.insert(backend);
            } else {
                settings.enabled_providers.remove(&backend);
            }
        })
        .map(|_| ())
    }

    pub fn set_provider_path(&self, backend: crate::Backend, path: Option<PathBuf>) -> Result<()> {
        if let Some(path) = &path {
            ensure!(
                path.is_absolute() && path.as_os_str().len() <= MAX_AGENT_READ_ONLY_MOUNT_BYTES,
                "Choose an absolute executable path, or clear the field to find {} automatically.",
                backend.label()
            );
            crate::agents::verify_provider_executable(backend, path)?;
        }
        self.update(|settings| {
            if settings.provider_paths.get(&backend) != path.as_ref() {
                settings.enabled_providers.remove(&backend);
            }
            match path {
                Some(path) => {
                    settings.provider_paths.insert(backend, path);
                }
                None => {
                    settings.provider_paths.remove(&backend);
                }
            }
        })
        .map(|_| ())
    }

    pub fn require_provider_enabled(&self, backend: crate::Backend) -> Result<()> {
        ensure!(self.load()?.enabled_providers.contains(&backend),
            "{} is disabled. Open Mutator Settings → Providers to set it up and enable it. This chat keeps its recorded model and conversation.", backend.label());
        Ok(())
    }

    pub fn require_model_enabled(&self, model: crate::AgentModel) -> Result<()> {
        let backend = model.active_backend()?;
        self.require_provider_enabled(backend)
    }

    pub fn require_agent_enabled(&self, agent: crate::ChatAgent) -> Result<()> {
        match agent {
            crate::ChatAgent::Single { model } => self.require_model_enabled(model),
            crate::ChatAgent::Mixed => Ok(()),
        }
    }

    pub fn require_usage_polling(&self, backend: crate::Backend) -> Result<()> {
        let settings = self.load()?;
        ensure!(
            settings.enabled_providers.contains(&backend)
                && !settings.usage_polling_disabled.contains(&backend),
            "Automatic usage polling is off for {}.",
            backend.label()
        );
        Ok(())
    }

    pub fn set_usage_polling(&self, backend: crate::Backend, enabled: bool) -> Result<()> {
        self.update(|settings| {
            if enabled {
                settings.usage_polling_disabled.remove(&backend);
            } else {
                settings.usage_polling_disabled.insert(backend);
            }
        })
        .map(|_| ())
    }

    pub fn load(&self) -> Result<MutatorSettingsFile> {
        let _lock = self.lock(CrossProcessLockPurpose::MutatorSettingsRead)?;
        self.load_locked()
    }

    /// The published settings, read by a caller that already holds the
    /// repository-wide settings lock.
    fn load_locked(&self) -> Result<MutatorSettingsFile> {
        Ok(self.load_transaction_locked()?.settings)
    }

    fn load_transaction_locked(&self) -> Result<SettingsTransaction> {
        self.cleanup_temporary_files_locked()?;
        self.ensure_durable_locked()?;
        let parent = self
            .path
            .parent()
            .context("Mutator settings path has a parent directory")?;
        let raw = match seeddesk_core::vm_slots::read_mutator_settings::<
            Box<serde_json::value::RawValue>,
        >(parent)?
        {
            Some((_, raw)) => raw,
            None => {
                return Ok(SettingsTransaction {
                    fields: Default::default(),
                    settings: MutatorSettingsFile {
                        schema: MUTATOR_SETTINGS_SCHEMA,
                        live_chat_host_limit: default_live_chat_host_limit(),
                        enabled_providers: Default::default(),
                        provider_paths: Default::default(),
                        pi_provider: None,
                        usage_polling_disabled: Default::default(),
                        read_only_mounts: Vec::new(),
                        worktree_storage_bases: Vec::new(),
                        cpu_target_percent: None,
                        build_previews_on_demand: default_build_previews_on_demand(),
                        root_code_stops_automatic_merges: default_root_code_stops_automatic_merges(
                        ),
                        terminal_chats_start_mutator_chats: false,
                        push_landed_work_to_origin:
                            seeddesk_workflow::origin_push::PUSH_LANDED_WORK_BY_DEFAULT,
                        maintainer_mode: false,
                        attention_silenced_until_unix_ms: None,
                        attention_silenced_until_enabled: false,
                        upgrade_chat_model: None,
                    },
                });
            }
        };
        // Parse typed struct first so serde rejects duplicate known keys before BTreeMap collapses
        // duplicates.
        let settings: MutatorSettingsFile = serde_json::from_str(raw.get())
            .with_context(|| format!("parse Mutator settings {}", self.path.display()))?;
        let fields = serde_json::from_str(raw.get()).context("retain Mutator settings fields")?;
        if settings.schema != MUTATOR_SETTINGS_SCHEMA {
            bail!(
                "Mutator settings {} declares schema {}; this Mutator supports schema {MUTATOR_SETTINGS_SCHEMA}",
                self.path.display(),
                settings.schema
            );
        }
        if settings.read_only_mounts.len() > MAX_AGENT_READ_ONLY_MOUNTS {
            bail!(
                "Mutator settings {} lists {} read-only mounts; at most {MAX_AGENT_READ_ONLY_MOUNTS} are kept",
                self.path.display(),
                settings.read_only_mounts.len()
            );
        }
        if settings.worktree_storage_bases.len() > MAX_WORKTREE_STORAGE_BASES {
            bail!(
                "Mutator settings {} list {} additional worktree storage bases; at most {MAX_WORKTREE_STORAGE_BASES} are kept",
                self.path.display(),
                settings.worktree_storage_bases.len()
            );
        }
        validate_stored_worktree_storage_bases(&settings.worktree_storage_bases)?;
        validate_live_chat_host_limit(settings.live_chat_host_limit)?;
        for path in settings.provider_paths.values() {
            ensure!(
                path.is_absolute() && path.as_os_str().len() <= MAX_AGENT_READ_ONLY_MOUNT_BYTES,
                "A saved provider path must be an absolute path within the settings path limit."
            );
        }
        if settings
            .cpu_target_percent
            .is_some_and(|percent| !valid_test_worker_cpu_target(u64::from(percent)))
        {
            bail!(
                "Mutator settings {} name a CPU target outside {MIN_TEST_WORKER_CPU_TARGET_PERCENT} through {MAX_TEST_WORKER_CPU_TARGET_PERCENT} percent",
                self.path.display()
            );
        }
        Ok(SettingsTransaction { settings, fields })
    }

    /// Atomic read-modify-write under the settings lock; the sole write path so concurrent edits to
    /// different settings across windows never overwrite each other.
    pub fn update(
        &self,
        change: impl FnOnce(&mut MutatorSettingsFile),
    ) -> Result<MutatorSettingsFile> {
        self.update_observed(change, |parent| {
            sync_directory(parent, "Mutator settings directory")
        })
    }

    /// [`Self::update`], with the fence that makes the publication durable
    /// supplied by the caller so a test can watch one fail.
    pub fn update_observed(
        &self,
        change: impl FnOnce(&mut MutatorSettingsFile),
        sync_after_commit: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<MutatorSettingsFile> {
        let _lock = self.lock(CrossProcessLockPurpose::MutatorSettingsWrite)?;
        let mut document = self.load_transaction_locked()?;
        change(&mut document.settings);
        self.save_locked(&document, sync_after_commit)?;
        Ok(document.settings)
    }

    /// Update settings under the same lock while allowing a relationship
    /// between two settings to refuse the publication.
    fn update_fallible(
        &self,
        change: impl FnOnce(&mut MutatorSettingsFile) -> Result<()>,
    ) -> Result<MutatorSettingsFile> {
        let _lock = self.lock(CrossProcessLockPurpose::MutatorSettingsWrite)?;
        let mut document = self.load_transaction_locked()?;
        change(&mut document.settings)?;
        self.save_locked(&document, |parent| {
            sync_directory(parent, "Mutator settings directory")
        })?;
        Ok(document.settings)
    }

    fn save_locked(
        &self,
        document: &SettingsTransaction,
        sync_after_commit: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let mut settings = document.settings.clone();
        settings.schema = MUTATOR_SETTINGS_SCHEMA;
        let known: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
            serde_json::from_slice(&serde_json::to_vec(&settings)?)?;
        let mut fields = document.fields.clone();
        fields.extend(known);
        let mut contents = serde_json::to_vec_pretty(&fields).context("encode Mutator settings")?;
        contents.push(b'\n');
        if contents.len() as u64 > MAX_MUTATOR_SETTINGS_BYTES {
            bail!("encoded Mutator settings exceed {MAX_MUTATOR_SETTINGS_BYTES} bytes");
        }
        let parent = self
            .path
            .parent()
            .context("Mutator settings path has a parent directory")?;
        self.cleanup_temporary_files_locked()?;
        self.ensure_durable_locked()?;
        let temporary = parent.join(format!(
            ".{MUTATOR_SETTINGS_FILE_NAME}.{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&temporary)
            .with_context(|| format!("create Mutator settings stage {}", temporary.display()))?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1,
            "Mutator settings stage is not a private owned regular file"
        );
        if let Err(error) = file.write_all(&contents).and_then(|()| file.sync_all()) {
            let _ = fs::remove_file(&temporary);
            let _ = sync_directory(parent, "failed Mutator settings stage cleanup");
            return Err(error)
                .with_context(|| format!("write Mutator settings {}", temporary.display()));
        }
        let opened = file.metadata()?;
        let named = fs::symlink_metadata(&temporary)?;
        ensure!(
            opened.is_file()
                && opened.uid() == unsafe { libc::geteuid() }
                && opened.nlink() == 1
                && named.is_file()
                && !named.file_type().is_symlink()
                && named.dev() == opened.dev()
                && named.ino() == opened.ino(),
            "Mutator settings stage was replaced before publication"
        );
        if let Err(error) = fs::rename(&temporary, &self.path) {
            let _ = fs::remove_file(&temporary);
            let _ = sync_directory(parent, "failed Mutator settings stage cleanup");
            return Err(error)
                .with_context(|| format!("publish Mutator settings {}", self.path.display()));
        }
        // Update in-memory durability state even if fsync fails, because the rename is already
        // visible on disk.
        let mut durability = self
            .durability
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match sync_after_commit(parent) {
            Ok(()) => *durability = None,
            Err(error) => {
                let detail = format!("{error:#}");
                *durability = Some(detail.clone());
                let _ = diagnostic_line(format!(
                    "mutator_settings_directory_sync_deferred reason={}\n",
                    serde_json::to_string(&detail).unwrap_or_default()
                ));
            }
        }
        Ok(())
    }

    /// Serialize settings publication and janitor work across every Mutator
    /// process. The lock file carries advisory acquisition context; the
    /// directory entries and their fsync remain authoritative.
    pub fn lock(&self, purpose: CrossProcessLockPurpose) -> Result<HeldFlock> {
        let parent = self
            .path
            .parent()
            .context("Mutator settings path has a parent directory")?;
        let path = parent.join(MUTATOR_SETTINGS_LOCK_NAME);
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open Mutator settings lock {}", path.display()))?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1,
            "Mutator settings lock {} is not a private owned regular file",
            path.display()
        );
        let mut contention_reported = false;
        loop {
            match HeldFlock::acquire(file, LockMode::Exclusive, !contention_reported, purpose)
                .context("lock Mutator settings store")?
            {
                Ok(lock) => {
                    publish_lock_context(
                        lock.file(),
                        purpose,
                        LockMode::Exclusive,
                        LockProvenance::ExclusiveAcquisition,
                    )
                    .context("publish Mutator settings lock acquisition")?;
                    return Ok(lock);
                }
                Err((returned, LockAttempt::Contended)) => {
                    report_lock_contention(&path, purpose);
                    contention_reported = true;
                    file = returned;
                }
                Err((returned, _)) => file = returned,
            }
        }
    }

    pub fn settings_temporary_name(name: &OsStr) -> bool {
        let Some(name) = name.to_str() else {
            return false;
        };
        let prefix = format!(".{MUTATOR_SETTINGS_FILE_NAME}.");
        let Some(nonce) = name
            .strip_prefix(&prefix)
            .and_then(|name| name.strip_suffix(".tmp"))
        else {
            return false;
        };
        nonce.len() == 32
            && nonce
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }

    /// Remove exact private stages left by a process death. The repository-
    /// wide settings lock proves no current writer can still own one.
    pub fn cleanup_temporary_files_locked(&self) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("Mutator settings path has a parent directory")?;
        let mut removed = 0_usize;
        let mut scanned = 0_usize;
        let mut cursor = self
            .cleanup_cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut entries = match cursor.take() {
            Some(entries) => entries,
            None => fs::read_dir(parent).context("list Mutator settings directory")?,
        };
        loop {
            if removed >= MAX_MUTATOR_SETTINGS_TEMP_CLEANUPS
                || scanned >= MAX_MUTATOR_SETTINGS_TEMP_SCANS
            {
                *cursor = Some(entries);
                break;
            }
            let Some(entry) = entries.next() else {
                *cursor = None;
                break;
            };
            scanned = scanned.saturating_add(1);
            let Ok(entry) = entry else {
                continue;
            };
            if !Self::settings_temporary_name(&entry.file_name()) {
                continue;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.is_file()
                || metadata.file_type().is_symlink()
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.nlink() != 1
            {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                removed = removed.saturating_add(1);
            }
        }
        if removed > 0 {
            sync_directory(parent, "Mutator settings temporary cleanup")?;
        }
        Ok(())
    }

    /// Fence a committed rename even when it came from a predecessor process
    /// whose in-memory pending bit died with it.
    fn ensure_durable_locked(&self) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("Mutator settings path has a parent directory")?;
        let mut durability = self
            .durability
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = durability.clone();
        match sync_directory(parent, "pending Mutator settings publication") {
            Ok(()) => {
                *durability = None;
                Ok(())
            }
            Err(error) => match pending {
                Some(pending) => Err(error).with_context(|| {
                    format!("Mutator settings durability remains pending after {pending}")
                }),
                None => Err(error)
                    .context("could not fence Mutator settings left by another Mutator process"),
            },
        }
    }

    /// The configured host directories every agent sandbox of this repository
    /// restores read-only, expanded against the resolved `$HOME` and rebuilt
    /// without following links on any entry.
    pub fn stored_read_only_mounts(&self) -> Result<Vec<PathBuf>> {
        let settings = self.load()?;
        stored_read_only_mounts_from(&settings.read_only_mounts)
    }

    /// The host directories every agent sandbox of this repository restores
    /// read-only, each opened without following symbolic links. Missing,
    /// linked or disallowed entries are refused rather than skipped: a chat
    /// that was told a path would be there must not start without it.
    ///
    /// Every refusal of an entry carries
    /// [`crate::ChatStartupRefusalReason::ReadOnlyDirectory`] as its root
    /// cause with a plain sentence naming the folder right above it, so the
    /// chat explains the problem once and stops retrying. Failures to open or
    /// read the settings file itself keep ordinary retry.
    pub fn opened_read_only_mounts(&self) -> Result<Vec<OpenedReadOnlyMount>> {
        let settings = self.load()?;
        let paths = stored_read_only_mounts_from(&settings.read_only_mounts)
            .map_err(|error| read_only_directory_refusal(format!("{error:#}")))?;
        let mut opened = Vec::with_capacity(paths.len());
        for path in paths {
            let file = match super::path_access::open_person_named_path(
                &path,
                crate::PathKind::Directory,
            ) {
                Ok(file) => file,
                Err(refusal) => {
                    let message = match refusal {
                            super::path_access::PersonNamedOpenRefusal::Missing => {
                                format!("read-only mount {} cannot be found", path.display())
                            }
                            super::path_access::PersonNamedOpenRefusal::Link => format!(
                                "{} now leads somewhere else through a link, so chats cannot start with it. Remove it under Read-only directories in the Mutator's General settings, then add the folder where it really is.",
                                path.display()
                            ),
                            super::path_access::PersonNamedOpenRefusal::Kind => {
                                format!(
                                    "read-only mount {} must be a real directory",
                                    path.display()
                                )
                            }
                            super::path_access::PersonNamedOpenRefusal::Other(error) => {
                                format!("open read-only mount {}: {error}", path.display())
                            }
                        };
                    return Err(read_only_directory_refusal(message));
                }
            };
            if let Err(error) =
                refuse_hidden_mutator_paths(&path, &self.canonical_root, &self.common_git_directory)
            {
                return Err(read_only_directory_refusal(format!("{error:#}")));
            }
            opened.push(OpenedReadOnlyMount { path, file });
        }
        Ok(opened)
    }

    /// The settings drawn in the panel, read under one store lock so the CPU
    /// target and both directory lists always come from the same
    /// publication.
    pub fn validated_panel_settings(&self) -> Result<PanelSettings> {
        let settings = self.load()?;
        // Keep missing directories unvalidated here despite the method name so the user can still
        // see and remove broken entries.
        let mounts = settings
            .read_only_mounts
            .iter()
            .map(PathBuf::from)
            .collect();
        let worktree_storage_bases =
            validate_stored_worktree_storage_bases(&settings.worktree_storage_bases)?;
        Ok(PanelSettings {
            mounts,
            cpu_target_percent: settings.cpu_target_percent,
            worktree_storage_bases,
        })
    }

    pub fn validated_worktree_storage_bases(&self) -> Result<Vec<PathBuf>> {
        let settings = self.load()?;
        validate_stored_worktree_storage_bases(&settings.worktree_storage_bases)
    }

    /// Validate and initialize the storage base before publishing it in settings, so a failed
    /// publish only leaves a harmless marked empty dir rather than publishing an unverified path.
    pub fn add_worktree_storage_base(&self, raw: impl AsRef<OsStr>) -> Result<Vec<PathBuf>> {
        let requested = expand_worktree_storage_base_path(raw.as_ref())?;
        let base = prepare_worktree_storage_base(&self.canonical_root, &requested)?;
        let listed = base
            .to_str()
            .context("worktree storage base is not valid UTF-8")?
            .to_owned();
        let repository_name = worktree_storage_names(&self.canonical_root)?.1.to_owned();
        let storage = worktree_storage_path_at_base(&base, &repository_name);
        let settings = self.update_fallible(|settings| {
            if !settings
                .worktree_storage_bases
                .iter()
                .any(|existing| existing == &listed)
            {
                if settings.worktree_storage_bases.len() >= MAX_WORKTREE_STORAGE_BASES {
                    bail!(
                        "at most {MAX_WORKTREE_STORAGE_BASES} additional worktree storage bases can be configured"
                    );
                }
                ensure_storage_does_not_overlap_saved_mounts(
                    &storage,
                    &settings.read_only_mounts,
                )?;
                for existing in
                    validate_stored_worktree_storage_bases(&settings.worktree_storage_bases)?
                {
                    let existing_storage =
                        worktree_storage_path_at_base(&existing, &repository_name);
                    ensure!(
                        !paths_overlap(&storage, &existing_storage),
                        "worktree storage {} overlaps the configured location {}",
                        storage.display(),
                        existing_storage.display()
                    );
                }
                settings.worktree_storage_bases.push(listed);
            }
            Ok(())
        })?;
        validate_stored_worktree_storage_bases(&settings.worktree_storage_bases)
    }

    /// Stop considering one base for new chats. Its repository marker and all
    /// chat headers remain, so existing and archived chats stay bound there.
    pub fn remove_worktree_storage_base(&self, base: &Path) -> Result<Vec<PathBuf>> {
        let listed = base
            .to_str()
            .context("worktree storage base is not valid UTF-8")?;
        let settings = self.update(|settings| {
            settings
                .worktree_storage_bases
                .retain(|existing| existing != listed);
        })?;
        validate_stored_worktree_storage_bases(&settings.worktree_storage_bases)
    }

    /// Remove a saved identity under the store lock without requiring any
    /// configured directory to still exist. Sandbox launch validates separately.
    pub fn remove_read_only_mount(&self, saved_identity: &Path) -> Result<Vec<PathBuf>> {
        let settings = self.update(|settings| {
            settings
                .read_only_mounts
                .retain(|raw| Path::new(raw) != saved_identity);
        })?;
        Ok(settings
            .read_only_mounts
            .iter()
            .map(PathBuf::from)
            .collect())
    }

    /// Validate one newly typed read-only directory without following links
    /// and add it to settings, leaving every other stored entry exactly as it
    /// was saved.
    pub fn add_read_only_mount(&self, typed: impl AsRef<OsStr>) -> Result<Vec<PathBuf>> {
        let path = validate_agent_read_only_mount(
            typed.as_ref(),
            &self.canonical_root,
            &self.common_git_directory,
        )?;
        let listed = path
            .to_str()
            .context("read-only directory paths must be valid UTF-8")?
            .to_owned();
        let repository_name = worktree_storage_names(&self.canonical_root)?.1.to_owned();
        let settings = self.update_fallible(|settings| {
            ensure!(
                !settings
                    .read_only_mounts
                    .iter()
                    .any(|existing| existing == &listed),
                "{} is already mounted.",
                path.display()
            );
            if settings.read_only_mounts.len() >= MAX_AGENT_READ_ONLY_MOUNTS {
                bail!("at most {MAX_AGENT_READ_ONLY_MOUNTS} read-only directories can be mounted");
            }
            let bases = validate_stored_worktree_storage_bases(&settings.worktree_storage_bases)?;
            for base in &bases {
                let storage = worktree_storage_path_at_base(base, &repository_name);
                ensure_storage_does_not_overlap_mounts(&storage, std::slice::from_ref(&path))?;
            }
            settings.read_only_mounts.push(listed.clone());
            settings.read_only_mounts.sort();
            settings.read_only_mounts.dedup();
            Ok(())
        })?;
        Ok(settings
            .read_only_mounts
            .iter()
            .map(PathBuf::from)
            .collect())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_read_only_mounts(&self, mounts: &[PathBuf]) -> Result<Vec<PathBuf>> {
        if mounts.len() > MAX_AGENT_READ_ONLY_MOUNTS {
            bail!("at most {MAX_AGENT_READ_ONLY_MOUNTS} read-only directories can be mounted");
        }
        let mut validated = Vec::with_capacity(mounts.len());
        for path in mounts {
            validated.push(validate_agent_read_only_mount(
                path.as_os_str(),
                &self.canonical_root,
                &self.common_git_directory,
            )?);
        }
        validated.sort();
        validated.dedup();
        let listed = validated
            .iter()
            .map(|path| {
                path.to_str()
                    .context("read-only directory paths must be valid UTF-8")
                    .map(str::to_owned)
            })
            .collect::<Result<Vec<_>>>()?;
        let repository_name = worktree_storage_names(&self.canonical_root)?.1.to_owned();
        self.update_fallible(|settings| {
            let bases = validate_stored_worktree_storage_bases(&settings.worktree_storage_bases)?;
            for base in &bases {
                let storage = worktree_storage_path_at_base(base, &repository_name);
                ensure_storage_does_not_overlap_mounts(&storage, &validated)?;
            }
            settings.read_only_mounts = listed;
            Ok(())
        })?;
        Ok(validated)
    }

    pub fn set_attention_silence(&self, silence: AttentionSilence) -> Result<()> {
        self.update(|settings| {
            settings.attention_silenced_until_enabled = silence == AttentionSilence::UntilEnabled;
            settings.attention_silenced_until_unix_ms = match silence {
                AttentionSilence::Temporary(until) => Some(until),
                AttentionSilence::Enabled | AttentionSilence::UntilEnabled => None,
            };
        })?;
        Ok(())
    }

    /// Remember the model an update chat was started on, so the next update
    /// chat is prepared on it. An unchanged choice publishes nothing.
    pub fn remember_upgrade_chat_model(&self, model: crate::AgentModel) -> Result<()> {
        if self.load()?.upgrade_chat_model != Some(model) {
            self.update(|settings| settings.upgrade_chat_model = Some(model))?;
        }
        Ok(())
    }

    /// Every guardian reads the limit at each chat-host start, so a new limit
    /// applies to the next chat that opens in any window. Chats already open
    /// keep their hosts when it is lowered.
    pub fn set_live_chat_host_limit(&self, limit: usize) -> Result<()> {
        let limit = validate_live_chat_host_limit(limit)?;
        self.update(|settings| settings.live_chat_host_limit = limit)?;
        Ok(())
    }

    /// Each new acceptance gate reads this choice; running gates and retained
    /// acceptances keep the runtime decision they already made.
    pub fn set_build_previews_on_demand(&self, enabled: bool) -> Result<()> {
        self.update(|settings| settings.build_previews_on_demand = enabled)?;
        Ok(())
    }

    /// The chat hosts and the merge manager read this choice from the file at
    /// each automatic merge, so it applies to the next one in every window.
    pub fn set_root_code_stops_automatic_merges(&self, enabled: bool) -> Result<()> {
        self.update(|settings| settings.root_code_stops_automatic_merges = enabled)?;
        Ok(())
    }

    /// The prepare-chat command reads this choice when it prepares a chat,
    /// and every window again before it starts one.
    pub fn set_terminal_chats_start_mutator_chats(&self, enabled: bool) -> Result<()> {
        self.update(|settings| settings.terminal_chats_start_mutator_chats = enabled)?;
        Ok(())
    }

    /// Chat hosts read this choice through [`maintainer_mode`] when they start
    /// an agent and when it calls a maintainer's tool.
    pub fn set_maintainer_mode(&self, enabled: bool) -> Result<()> {
        self.update(|settings| settings.maintainer_mode = enabled)?;
        Ok(())
    }

    /// The merge manager reads this choice from the file before each push,
    /// so it applies to the next one.
    pub fn set_push_landed_work_to_origin(&self, enabled: bool) -> Result<()> {
        self.update(|settings| settings.push_landed_work_to_origin = enabled)?;
        Ok(())
    }

    /// Choose this machine's CPU target for the scheduler, in percent, or
    /// return to its default when `percent` is `None`. The scheduler reads it
    /// from these settings; a job already running keeps running.
    pub fn set_cpu_target(&self, percent: Option<u8>) -> Result<()> {
        if percent.is_some_and(|percent| !valid_test_worker_cpu_target(u64::from(percent))) {
            bail!(
                "The CPU target must be between {MIN_TEST_WORKER_CPU_TARGET_PERCENT} and {MAX_TEST_WORKER_CPU_TARGET_PERCENT} percent"
            );
        }
        let _lock = self.lock(CrossProcessLockPurpose::MutatorSettingsWrite)?;
        let mut document = self.load_transaction_locked()?;
        document.settings.cpu_target_percent = percent;
        self.save_locked(&document, |parent| {
            sync_directory(parent, "Mutator settings directory")
        })
    }

    /// Lock-free stat fingerprint for 1s cross-window polling without opening or locking the file;
    /// saves replace by rename so even sub-tick changes get a new inode.
    pub fn revision(&self) -> Option<SettingsRevision> {
        let metadata = fs::symlink_metadata(&self.path).ok()?;
        Some((
            metadata.ino(),
            metadata.len(),
            metadata.mtime(),
            metadata.mtime_nsec(),
        ))
    }
}

/// Blocked even for read-only mounts because binding them exposes host Unix sockets and kernel
/// pseudo-filesystems.
const SYSTEM_RUNTIME_FOLDERS: &[&str] = &[
    "/proc", "/sys", "/dev", "/run", "/var/run", "/tmp", "/var/tmp",
];

/// Only individual child mounts are exempt; parent folders stay blocked so newly plugged drives do
/// not appear writable inside the sandbox.
const MOUNTED_BELOW_RUNTIME: &[&str] = &[
    "/run/media",
    seeddesk_core::locations::SESSION_FILESYSTEMS_DIRECTORY,
];

pub(crate) fn named_and_resolved_homes() -> Result<Vec<PathBuf>> {
    let named_home = agent_home_directory()?;
    Ok(match fs::canonicalize(&named_home) {
        Ok(resolved) if resolved != named_home => vec![named_home, resolved],
        _ => vec![named_home],
    })
}

/// One Settings read-only directory opened through no symbolic link for a chat
/// sandbox to bind by descriptor.
#[derive(Debug)]
pub struct OpenedReadOnlyMount {
    pub path: PathBuf,
    pub file: fs::File,
}

fn read_only_directory_refusal(message: String) -> anyhow::Error {
    anyhow::Error::new(crate::ChatStartupRefusalReason::ReadOnlyDirectory).context(message)
}

fn resolved_agent_home() -> Result<PathBuf> {
    let home = agent_home_directory()?;
    fs::canonicalize(&home).with_context(|| format!("resolve home directory {}", home.display()))
}

/// Expand `raw` with the resolved `$HOME`, rebuild it from its path components
/// (dropping trailing/doubled `/` and `.` without following links), and check
/// its form and byte limits.
fn normalize_read_only_mount_path(
    raw: &OsStr,
    parent_dir_sentence: impl FnOnce(&Path) -> String,
) -> Result<PathBuf> {
    if raw.as_bytes().len() > MAX_AGENT_READ_ONLY_MOUNT_BYTES {
        bail!("the read-only directory path is too long");
    }
    if raw.as_bytes().contains(&0) {
        bail!("read-only mount paths must not contain NUL");
    }
    let expanded =
        expand_home_relative_path_with(raw, "read-only mount paths", resolved_agent_home)?;
    if expanded
        .as_os_str()
        .as_bytes()
        .split(|&byte| byte == b'/')
        .any(|segment| segment == b"..")
    {
        bail!("{}", parent_dir_sentence(Path::new(raw)));
    }
    let rebuilt: PathBuf = expanded.components().collect();
    if !rebuilt.is_absolute() {
        bail!("{} must be an absolute directory", rebuilt.display());
    }
    if !rebuilt.components().all(|component| {
        matches!(
            component,
            std::path::Component::RootDir | std::path::Component::Normal(_)
        )
    }) {
        bail!("{}", parent_dir_sentence(Path::new(raw)));
    }
    if rebuilt.as_os_str().as_bytes().len() > MAX_AGENT_READ_ONLY_MOUNT_BYTES {
        bail!("the read-only directory path is too long");
    }
    if rebuilt.as_os_str().as_bytes().contains(&0) {
        bail!("read-only mount paths must not contain NUL");
    }
    Ok(rebuilt)
}

fn stored_read_only_mounts_from(raw_mounts: &[String]) -> Result<Vec<PathBuf>> {
    let mut mounts = raw_mounts
        .iter()
        .map(|raw| {
            normalize_read_only_mount_path(OsStr::new(raw), |entry| {
                format!(
                    "{} has .. in it, so chats cannot start with it. Remove it under Read-only directories in the Mutator's General settings, then add the folder's full path.",
                    entry.display()
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;
    mounts.sort();
    mounts.dedup();
    Ok(mounts)
}

/// Validate one typed host directory the user asked every chat sandbox to see
/// read-only, without following symbolic links on the entry itself.
///
/// The typed path may be absolute, begin with `~/`, or be relative to `$HOME`
/// (expanded with the resolved `$HOME`). After rebuilding from its parts to
/// drop trailing or doubled `/` and `.` segments, it must contain no `..`, be
/// valid UTF-8, pass [`refuse_hidden_mutator_paths`], and open as a real
/// directory through no symbolic link. A link anywhere in the path is refused
/// with its real target named.
pub fn validate_agent_read_only_mount(
    raw: impl AsRef<OsStr>,
    canonical_root: &Path,
    common_git_directory: &Path,
) -> Result<PathBuf> {
    let raw = raw.as_ref();
    ensure!(
        raw.to_str().is_some(),
        "read-only directory paths must be valid UTF-8"
    );
    let path = normalize_read_only_mount_path(raw, |_| {
        "Type the folder's full path, without .. in it.".to_owned()
    })?;
    ensure!(
        path.to_str().is_some(),
        "read-only directory paths must be valid UTF-8"
    );
    refuse_hidden_mutator_paths(&path, canonical_root, common_git_directory)?;
    match super::path_access::open_person_named_path(&path, crate::PathKind::Directory) {
        Ok(_file) => Ok(path),
        Err(super::path_access::PersonNamedOpenRefusal::Missing) => {
            bail!("read-only mount {} cannot be found", path.display())
        }
        Err(super::path_access::PersonNamedOpenRefusal::Link) => {
            let typed = Path::new(raw).display();
            match fs::canonicalize(&path) {
                Ok(real) => bail!(
                    "{typed} leads to {} through a link. Add {} itself only if every chat should read that folder.",
                    real.display(),
                    real.display()
                ),
                Err(_) => bail!("{typed} leads through a link whose target cannot be found."),
            }
        }
        Err(super::path_access::PersonNamedOpenRefusal::Kind) => {
            bail!(
                "read-only mount {} must be a real directory",
                path.display()
            )
        }
        Err(super::path_access::PersonNamedOpenRefusal::Other(error)) => {
            Err(anyhow::Error::new(error)
                .context(format!("open read-only mount {}", path.display())))
        }
    }
}

/// Sandbox security boundary shared by global read-only mounts and per-chat file access: refuses
/// paths inside or above hidden roots (/, $HOME,
/// canonical/worktrees/git/state/quarantine/app-repos, provider_state_places, and non-$HOME
/// runtime/tmp except individual mounts under MOUNTED_BELOW_RUNTIME).
pub fn refuse_hidden_mutator_paths(
    path: &Path,
    canonical_root: &Path,
    common_git_directory: &Path,
) -> Result<()> {
    if path == Path::new("/") {
        bail!("the filesystem root cannot be mounted into a chat");
    }
    let homes = named_and_resolved_homes()?;
    if homes
        .iter()
        .any(|home| path == home || home.starts_with(path))
    {
        bail!(
            "{} cannot be mounted; chats already replace $HOME with an allow list",
            path.display()
        );
    }
    let worktree_storage = worktree_storage_directory(canonical_root)?;
    let shared_state = shared_seeddesk_state_directory(common_git_directory)?;
    let storage_root = worktree_storage
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| worktree_storage.clone());
    let quarantine_storage =
        canonical_root.with_file_name(crate::store::QUARANTINE_STORAGE_ROOT_NAME);
    for (forbidden, label) in [
        (canonical_root, "the canonical SeedDesk checkout"),
        (worktree_storage.as_path(), "Mutator chat worktree storage"),
        (storage_root.as_path(), "Mutator worktree storage"),
        (shared_state.as_path(), "shared Mutator state"),
        (common_git_directory, "the repository Git directory"),
        (
            quarantine_storage.as_path(),
            "the Quarantine's private storage, which holds sign-in copies and the material its reviews read",
        ),
    ] {
        if paths_overlap(path, forbidden) {
            bail!(
                "{} cannot be mounted; it would expose {label}",
                path.display()
            );
        }
    }
    for home in &homes {
        let store = seeddesk_asset_repositories::locations::Locations::under_home(home)
            .store()
            .to_path_buf();
        let resolved = fs::canonicalize(&store)
            .ok()
            .filter(|resolved| resolved != &store);
        for forbidden in std::iter::once(store.as_path()).chain(resolved.as_deref()) {
            if paths_overlap(path, forbidden) {
                bail!(
                    "{} cannot be mounted; it would expose the app repositories' store, which holds repositories that chats must not see; choose a folder without it",
                    path.display()
                );
            }
        }
        let runtime_root = home.join(seeddesk_core::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
        if path.starts_with(&runtime_root) {
            bail!(
                "{} cannot be mounted; it lies in SeedDesk's own runtime folder, which no chat sees",
                path.display()
            );
        }
    }
    // User `$HOME` is allowed even when placed under `/tmp` in sealed tests; only individual
    // drives/session mounts beneath `MOUNTED_BELOW_RUNTIME` are exempt, never folders above them.
    let mounted_below_runtime = MOUNTED_BELOW_RUNTIME.iter().any(|root| {
        path.strip_prefix(root).is_ok_and(|below| {
            below
                .components()
                .all(|component| matches!(component, std::path::Component::Normal(_)))
                && below.components().count() >= 2
        })
    });
    if !homes.iter().any(|home| path.starts_with(home)) && !mounted_below_runtime {
        for folder in SYSTEM_RUNTIME_FOLDERS {
            ensure!(
                !paths_overlap(path, Path::new(folder)),
                "{} cannot be shared with a chat: temporary and system runtime folders lead \
                 outside its sandbox.",
                path.display()
            );
        }
    }
    let too_broad = |candidate: &Path| {
        !candidate.is_absolute()
            || candidate == Path::new("/")
            || homes
                .iter()
                .any(|home| candidate == home || home.starts_with(candidate))
    };
    for home in &homes {
        for place in crate::gate::provider_state_places(home, |name| std::env::var_os(name))
            .into_iter()
            .filter(|place| place.refused_to_chats)
        {
            if too_broad(&place.path) {
                continue;
            }
            let resolved = fs::canonicalize(&place.path)
                .ok()
                .filter(|resolved| resolved != &place.path && !too_broad(resolved));
            for forbidden in std::iter::once(place.path.as_path()).chain(resolved.as_deref()) {
                ensure!(
                    !paths_overlap(path, forbidden),
                    "{} cannot be shared with a chat: it holds the agents' own account state, which \
                     each chat keeps privately.",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn paths_overlap(first: &Path, second: &Path) -> bool {
    first == second || first.starts_with(second) || second.starts_with(first)
}

fn ensure_storage_does_not_overlap_mounts(storage: &Path, mounts: &[PathBuf]) -> Result<()> {
    for mount in mounts {
        ensure!(
            !paths_overlap(storage, mount),
            "{} cannot be used for worktree storage because the read-only chat mount {} overlaps it",
            storage.display(),
            mount.display()
        );
    }
    Ok(())
}

fn ensure_storage_does_not_overlap_saved_mounts(
    storage: &Path,
    raw_mounts: &[String],
) -> Result<()> {
    let mounts = raw_mounts.iter().map(PathBuf::from).collect::<Vec<_>>();
    ensure_storage_does_not_overlap_mounts(storage, &mounts)
}

fn validate_stored_worktree_storage_bases(raw_bases: &[String]) -> Result<Vec<PathBuf>> {
    ensure!(
        raw_bases.len() <= MAX_WORKTREE_STORAGE_BASES,
        "at most {MAX_WORKTREE_STORAGE_BASES} additional worktree storage bases can be configured"
    );
    let mut bases = Vec::with_capacity(raw_bases.len());
    for raw in raw_bases {
        ensure!(
            raw.len() <= MAX_WORKTREE_STORAGE_BASE_BYTES,
            "worktree storage base paths must be at most {MAX_WORKTREE_STORAGE_BASE_BYTES} bytes"
        );
        ensure!(
            !raw.as_bytes().contains(&0),
            "worktree storage base paths must not contain NUL"
        );
        ensure!(
            !raw.contains(':'),
            "worktree storage base paths must not contain a colon"
        );
        ensure!(
            !raw.chars().any(char::is_control),
            "worktree storage base paths must not contain control characters"
        );
        let path = PathBuf::from(raw);
        ensure!(
            path.is_absolute()
                && path.components().all(|component| matches!(
                    component,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )),
            "saved worktree storage base {} must be a canonical absolute path",
            path.display()
        );
        ensure!(
            !bases.iter().any(|existing| existing == &path),
            "saved worktree storage base {} is listed more than once",
            path.display()
        );
        bases.push(path);
    }
    Ok(bases)
}

fn expand_worktree_storage_base_path(raw: &OsStr) -> Result<PathBuf> {
    let displayed = raw
        .to_str()
        .context("worktree storage base paths must be valid UTF-8")?;
    ensure!(
        raw.as_bytes().len() <= MAX_WORKTREE_STORAGE_BASE_BYTES,
        "worktree storage base paths must be at most {MAX_WORKTREE_STORAGE_BASE_BYTES} bytes"
    );
    ensure!(
        !displayed.as_bytes().contains(&0),
        "worktree storage base paths must not contain NUL"
    );
    ensure!(
        !displayed.contains(':'),
        "worktree storage base paths must not contain a colon"
    );
    ensure!(
        !displayed.chars().any(char::is_control),
        "worktree storage base paths must not contain control characters"
    );
    let raw = PathBuf::from(raw);
    ensure!(
        !raw.as_os_str().is_empty(),
        "worktree storage base paths must not be empty"
    );
    if raw.is_absolute() {
        return Ok(raw);
    }
    let home = agent_home_directory()?;
    let mut components = raw.components();
    let Some(first) = components.next() else {
        bail!("worktree storage base paths must not be empty");
    };
    match first {
        std::path::Component::Normal(component) if component == OsStr::new("~") => {
            let mut expanded = home;
            for component in components {
                let std::path::Component::Normal(component) = component else {
                    bail!("worktree storage base paths under ~/ must not contain '..'");
                };
                expanded.push(component);
            }
            Ok(expanded)
        }
        std::path::Component::Normal(_) => Ok(home.join(raw)),
        _ => bail!("worktree storage base paths must be absolute or under ~/"),
    }
}

/// Expand a mount path before validation: `~`, `~/…`, and bare relative paths resolve under
/// `$HOME`; `~name/…` is refused rather than guessed.
pub fn expand_agent_read_only_mount_path(raw: &OsStr) -> Result<PathBuf> {
    expand_home_relative_path(raw, "read-only mount paths")
}

/// [`expand_agent_read_only_mount_path`] for any path the person types for a
/// chat sandbox, whose refusals name what was typed as `what`.
pub fn expand_home_relative_path(raw: &OsStr, what: &str) -> Result<PathBuf> {
    expand_home_relative_path_with(raw, what, agent_home_directory)
}

fn expand_home_relative_path_with(
    raw: &OsStr,
    what: &str,
    home: impl FnOnce() -> Result<PathBuf>,
) -> Result<PathBuf> {
    let raw = PathBuf::from(raw);
    if raw.as_os_str().is_empty() {
        bail!("{what} must not be empty");
    }
    if raw.is_absolute() {
        return Ok(raw);
    }
    let home = home()?;
    let Some(text) = raw.to_str() else {
        bail!(
            "{} must be UTF-8 when it is relative to $HOME",
            raw.display()
        );
    };
    if text == "~" {
        return Ok(home);
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return Ok(home.join(rest));
    }
    if text.starts_with('~') {
        bail!(
            "{} names another home directory; use ~/… for this user's $HOME",
            raw.display()
        );
    }
    Ok(home.join(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn maintainer_mode_is_published_for_the_session_and_rewritten_only_when_it_changes() {
        let home = tempfile::tempdir().unwrap();
        let path = seeddesk_ui::network_activity::maintainer_mode_path(home.path());
        assert!(!seeddesk_ui::network_activity::read_maintainer_mode(
            home.path()
        ));
        publish_maintainer_mode(home.path(), false).unwrap();
        assert!(path.is_file());
        assert!(!seeddesk_ui::network_activity::read_maintainer_mode(
            home.path()
        ));
        publish_maintainer_mode(home.path(), true).unwrap();
        assert!(seeddesk_ui::network_activity::read_maintainer_mode(
            home.path()
        ));
        let inode = fs::metadata(&path).unwrap().ino();
        publish_maintainer_mode(home.path(), true).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        publish_maintainer_mode(home.path(), false).unwrap();
        assert!(!seeddesk_ui::network_activity::read_maintainer_mode(
            home.path()
        ));
    }

    #[test]
    fn mutator_settings_reject_fifos_and_growth_past_the_read_limit() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join(MUTATOR_SETTINGS_FILE_NAME);
        let store = MutatorSettingsStore {
            path: path.clone(),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        let fifo_name = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
        let started = seeddesk_test_seal::hang_guard::now();
        assert!(store.load().is_err());
        assert!(
            seeddesk_test_seal::hang_guard::since(started) < test_budget(Duration::from_secs(1))
        );

        fs::remove_file(&path).unwrap();
        let mut oversized = br#"{"schema":1,"read_only_mounts":[]}"#.to_vec();
        oversized.resize(MAX_MUTATOR_SETTINGS_BYTES as usize + 1, b' ');
        seeddesk_atomic_file::write(&path, oversized).unwrap();
        assert!(store.load().is_err());
    }

    #[test]
    fn the_root_code_stop_saved_here_is_the_one_every_automatic_merge_reads() {
        use seeddesk_workflow::preview_closure::{
            root_code_stops_automatic_merges, ROOT_CODE_STOP_SETTING,
        };
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        assert!(store.load().unwrap().root_code_stops_automatic_merges);
        seeddesk_atomic_file::write(&store.path, r#"{"schema":1,"read_only_mounts":[]}"#).unwrap();
        assert!(store.load().unwrap().root_code_stops_automatic_merges);
        assert!(root_code_stops_automatic_merges(temporary.path()));

        store.set_root_code_stops_automatic_merges(false).unwrap();
        assert!(!store.load().unwrap().root_code_stops_automatic_merges);
        let fields: std::collections::BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(
            fields[ROOT_CODE_STOP_SETTING],
            serde_json::Value::Bool(false)
        );
        assert!(!root_code_stops_automatic_merges(temporary.path()));

        store.set_root_code_stops_automatic_merges(true).unwrap();
        assert!(root_code_stops_automatic_merges(temporary.path()));
    }

    #[test]
    fn terminal_chats_start_mutator_chats_only_once_the_person_turns_it_on() {
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        assert!(!store.load().unwrap().terminal_chats_start_mutator_chats);
        seeddesk_atomic_file::write(&store.path, r#"{"schema":1,"read_only_mounts":[]}"#).unwrap();
        assert!(!store.load().unwrap().terminal_chats_start_mutator_chats);

        store.set_terminal_chats_start_mutator_chats(true).unwrap();
        assert!(store.load().unwrap().terminal_chats_start_mutator_chats);
        let fields: std::collections::BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(
            fields["terminal_chats_start_mutator_chats"],
            serde_json::Value::Bool(true)
        );

        store.set_terminal_chats_start_mutator_chats(false).unwrap();
        assert!(!store.load().unwrap().terminal_chats_start_mutator_chats);
    }

    #[test]
    fn landed_work_is_pushed_only_once_the_person_turns_it_on() {
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        assert!(!store.load().unwrap().push_landed_work_to_origin);
        assert!(!seeddesk_workflow::origin_push::pushes_landed_work(
            temporary.path()
        ));
        seeddesk_atomic_file::write(&store.path, r#"{"schema":1,"read_only_mounts":[]}"#).unwrap();
        assert!(!store.load().unwrap().push_landed_work_to_origin);

        store.set_push_landed_work_to_origin(true).unwrap();
        assert!(store.load().unwrap().push_landed_work_to_origin);
        assert!(seeddesk_workflow::origin_push::pushes_landed_work(
            temporary.path()
        ));
        let fields: std::collections::BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(
            fields[seeddesk_workflow::origin_push::PUSH_LANDED_WORK_SETTING],
            serde_json::Value::Bool(true)
        );

        store.set_push_landed_work_to_origin(false).unwrap();
        assert!(!store.load().unwrap().push_landed_work_to_origin);
        assert!(!seeddesk_workflow::origin_push::pushes_landed_work(
            temporary.path()
        ));
    }

    #[test]
    fn the_live_chat_limit_saved_here_is_the_one_every_guardian_reads() {
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        assert_eq!(
            read_live_chat_host_limit(temporary.path()).unwrap(),
            DEFAULT_LIVE_CHAT_HOST_LIMIT
        );
        store.set_live_chat_host_limit(12).unwrap();
        assert_eq!(store.load().unwrap().live_chat_host_limit, 12);
        assert_eq!(read_live_chat_host_limit(temporary.path()).unwrap(), 12);
        for refused in [0, MAX_LIVE_CHAT_HOST_LIMIT + 1] {
            assert!(store.set_live_chat_host_limit(refused).is_err());
            assert_eq!(read_live_chat_host_limit(temporary.path()).unwrap(), 12);
        }

        assert_eq!(stepped_live_chat_host_limit(1, false), 1);
        assert_eq!(stepped_live_chat_host_limit(1, true), 2);
        assert_eq!(stepped_live_chat_host_limit(8, true), 10);
        assert_eq!(
            stepped_live_chat_host_limit(DEFAULT_LIVE_CHAT_HOST_LIMIT, true),
            384
        );
        assert_eq!(
            stepped_live_chat_host_limit(DEFAULT_LIVE_CHAT_HOST_LIMIT, false),
            192
        );
        assert_eq!(stepped_live_chat_host_limit(300, true), 384);
        assert_eq!(stepped_live_chat_host_limit(300, false), 256);
        assert_eq!(
            stepped_live_chat_host_limit(MAX_LIVE_CHAT_HOST_LIMIT, true),
            MAX_LIVE_CHAT_HOST_LIMIT
        );
        let mut limit = 1;
        let mut presses = 0;
        while limit < MAX_LIVE_CHAT_HOST_LIMIT {
            limit = stepped_live_chat_host_limit(limit, true);
            presses += 1;
        }
        assert!(presses < 32, "{presses} presses reach the highest limit");
    }

    #[test]
    fn retained_future_settings_count_towards_the_publication_size_bound() {
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        let write = |size| {
            seeddesk_atomic_file::write(
                &store.path,
                format!(
                    "{{\"schema\":1,\"read_only_mounts\":[],\"future\":\"{}\"}}",
                    "x".repeat(size)
                ),
            )
            .unwrap();
        };
        write(MAX_MUTATOR_SETTINGS_BYTES as usize - 1024);
        store.set_build_previews_on_demand(false).unwrap();
        let fields: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(
            fields["future"].get().len(),
            MAX_MUTATOR_SETTINGS_BYTES as usize - 1024 + 2
        );
        write(MAX_MUTATOR_SETTINGS_BYTES as usize - 100);
        let before = fs::read(&store.path).unwrap();
        assert!(store.set_build_previews_on_demand(false).is_err());
        assert_eq!(fs::read(&store.path).unwrap(), before);
        assert!(!fs::read_dir(temporary.path()).unwrap().any(|entry| {
            MutatorSettingsStore::settings_temporary_name(&entry.unwrap().file_name())
        }));
    }
    #[test]
    fn concurrent_settings_saves_publish_one_complete_durable_file() {
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        let save = |store: MutatorSettingsStore, value: &'static str| {
            thread::spawn(move || {
                store
                    .update(|settings| settings.read_only_mounts = vec![value.to_owned()])
                    .unwrap();
            })
        };
        let a = save(store.clone(), "/first");
        let b = save(store.clone(), "/second");
        a.join().unwrap();
        b.join().unwrap();
        let loaded = store.load().unwrap();
        assert!(loaded.read_only_mounts == ["/first"] || loaded.read_only_mounts == ["/second"]);
        assert!(fs::read_dir(temporary.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .all(|entry| !MutatorSettingsStore::settings_temporary_name(&entry.file_name())));
    }

    #[test]
    fn settings_janitor_bounds_and_eventually_removes_only_exact_private_temps() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join(MUTATOR_SETTINGS_FILE_NAME);
        let store = MutatorSettingsStore {
            path,
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        for index in 0..=MAX_MUTATOR_SETTINGS_TEMP_CLEANUPS {
            seeddesk_atomic_file::write(
                temporary
                    .path()
                    .join(format!(".{MUTATOR_SETTINGS_FILE_NAME}.{index:032x}.tmp")),
                b"abandoned",
            )
            .unwrap();
        }
        let malformed = temporary
            .path()
            .join(format!(".{MUTATOR_SETTINGS_FILE_NAME}.not-a-nonce.tmp"));
        seeddesk_atomic_file::write(&malformed, b"preserve").unwrap();
        let symlink = temporary.path().join(format!(
            ".{MUTATOR_SETTINGS_FILE_NAME}.ffffffffffffffffffffffffffffffff.tmp"
        ));
        std::os::unix::fs::symlink(&malformed, &symlink).unwrap();

        let lock = store
            .lock(CrossProcessLockPurpose::MutatorSettingsInitialize)
            .unwrap();
        store.cleanup_temporary_files_locked().unwrap();
        let remaining_after_one = fs::read_dir(temporary.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| MutatorSettingsStore::settings_temporary_name(&entry.file_name()))
            .count();
        assert!(
            remaining_after_one >= 2,
            "one valid temp and the hostile symlink remain"
        );
        store.cleanup_temporary_files_locked().unwrap();
        drop(lock);
        assert!(malformed.exists());
        assert!(symlink.is_symlink());
        assert_eq!(
            fs::read_dir(temporary.path())
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    MutatorSettingsStore::settings_temporary_name(&entry.file_name())
                        && !entry.path().is_symlink()
                })
                .count(),
            0
        );
    }
    #[test]
    fn missing_saved_mounts_are_listed_and_removed_without_validating_survivors() {
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        let first = temporary.path().join("missing-first");
        let second = temporary.path().join("missing-second");
        store
            .update(|settings| {
                settings.read_only_mounts = vec![
                    first.display().to_string(),
                    second.display().to_string(),
                    first.display().to_string(),
                ];
            })
            .unwrap();
        assert_eq!(
            store.validated_panel_settings().unwrap().mounts,
            [first.clone(), second.clone(), first.clone()]
        );
        let first_error = store.opened_read_only_mounts().unwrap_err();
        let (first_reason, first_detail) =
            crate::ChatStartupRefusalReason::of(&first_error).expect("missing mount refusal");
        assert_eq!(
            first_reason,
            crate::ChatStartupRefusalReason::ReadOnlyDirectory
        );
        assert!(
            first_detail
                .as_deref()
                .is_some_and(|detail| detail.contains(&first.display().to_string())),
            "{first_detail:?}"
        );
        assert_eq!(
            store.remove_read_only_mount(&first).unwrap().as_slice(),
            std::slice::from_ref(&second)
        );
        assert_eq!(
            store.validated_panel_settings().unwrap().mounts.as_slice(),
            std::slice::from_ref(&second)
        );
        let second_error = store.opened_read_only_mounts().unwrap_err();
        let (second_reason, second_detail) = crate::ChatStartupRefusalReason::of(&second_error)
            .expect("sandbox launch stays strict");
        assert_eq!(
            second_reason,
            crate::ChatStartupRefusalReason::ReadOnlyDirectory
        );
        assert!(
            second_detail
                .as_deref()
                .is_some_and(|detail| detail.contains(&second.display().to_string())),
            "{second_detail:?}"
        );
        assert!(store.remove_read_only_mount(&second).unwrap().is_empty());
        assert!(store.opened_read_only_mounts().unwrap().is_empty());
    }

    #[test]
    fn read_only_mounts_open_link_free_refuse_links_dotdot_and_runtime_and_preserve_saved_entries()
    {
        seeddesk_test_seal::seal_test!();
        let (_repository, root) = test_repository();
        let store = MutatorSettingsStore::open(&root).unwrap();
        let home = fs::canonicalize(agent_home_directory().unwrap()).unwrap();
        let data = tempfile::tempdir_in(&home).unwrap();
        let data_root = fs::canonicalize(data.path()).unwrap();

        // 1. A stored folder opens with its exact `(dev, ino)`, and duplicates
        //    with trailing `/` collapse to one opened entry without the slash.
        let parent = data_root.join("parent");
        let target = parent.join("specs");
        fs::create_dir_all(&target).unwrap();
        let expected_meta = fs::metadata(&target).unwrap();
        store
            .update(|settings| {
                settings.read_only_mounts = vec![
                    format!("{}/", target.display()),
                    target.display().to_string(),
                ];
            })
            .unwrap();
        let opened = store.opened_read_only_mounts().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].path, target);
        let opened_meta = opened[0].file.metadata().unwrap();
        assert_eq!(
            (opened_meta.dev(), opened_meta.ino()),
            (expected_meta.dev(), expected_meta.ino())
        );

        // 2. Replacing the folder itself with a link refuses startup with
        //    ReadOnlyDirectory naming the stored path.
        let elsewhere = data_root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::remove_dir(&target).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &target).unwrap();
        let link_error = store.opened_read_only_mounts().unwrap_err();
        let (reason, detail) =
            crate::ChatStartupRefusalReason::of(&link_error).expect("link refusal");
        assert_eq!(reason, crate::ChatStartupRefusalReason::ReadOnlyDirectory);
        let detail = detail.expect("link refusal detail");
        assert!(detail.contains(&target.display().to_string()), "{detail}");
        assert!(
            detail.contains("leads somewhere else through a link"),
            "{detail}"
        );

        // 3. With that replaced entry still stored, adding a new real folder
        //    succeeds and leaves the replaced entry's stored string unchanged.
        let raw_array = || -> Vec<String> {
            let fields: serde_json::Value =
                serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
            fields["read_only_mounts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap().to_owned())
                .collect()
        };
        store
            .update(|settings| {
                settings.read_only_mounts = vec![target.display().to_string()];
            })
            .unwrap();
        let before_entries = raw_array();
        let fresh = data_root.join("fresh");
        fs::create_dir_all(&fresh).unwrap();
        let mounts = store.add_read_only_mount(&fresh).unwrap();
        assert!(mounts.contains(&fresh));
        let after_entries = raw_array();
        assert!(
            after_entries.contains(&before_entries[0]),
            "existing stored string must be preserved verbatim: {after_entries:?}"
        );
        assert!(after_entries.contains(&fresh.display().to_string()));

        // Adding a typed path that is a link refuses naming its real target
        // and leaves the settings file byte-identical.
        let bytes_before = fs::read(&store.path).unwrap();
        let typed_link_error = store.add_read_only_mount(&target).unwrap_err();
        let typed_link_text = format!("{typed_link_error:#}");
        assert!(
            typed_link_text.contains(&elsewhere.display().to_string()),
            "{typed_link_text}"
        );
        assert!(
            typed_link_text.contains("only if every chat should read that folder"),
            "{typed_link_text}"
        );
        assert_eq!(fs::read(&store.path).unwrap(), bytes_before);

        // Adding an already-mounted entry or a non-UTF-8 path refuses without
        // rewriting the settings file.
        let dup_error = store.add_read_only_mount(&fresh).unwrap_err();
        assert!(format!("{dup_error:#}").contains("already mounted"));
        assert_eq!(fs::read(&store.path).unwrap(), bytes_before);
        let non_utf8 = OsStr::from_bytes(b"/tmp/\xffinvalid");
        assert!(store.add_read_only_mount(non_utf8).is_err());
        assert_eq!(fs::read(&store.path).unwrap(), bytes_before);

        // 4. Replacing a parent directory with a link to another folder
        //    holding a same-named child refuses the same way.
        let decoys = data_root.join("decoys");
        fs::create_dir_all(decoys.join("specs")).unwrap();
        fs::remove_file(&target).unwrap();
        fs::remove_dir(&parent).unwrap();
        std::os::unix::fs::symlink(&decoys, &parent).unwrap();
        store
            .update(|settings| {
                settings.read_only_mounts = vec![target.display().to_string()];
            })
            .unwrap();
        let parent_link_error = store.opened_read_only_mounts().unwrap_err();
        let (reason, detail) =
            crate::ChatStartupRefusalReason::of(&parent_link_error).expect("parent link refusal");
        assert_eq!(reason, crate::ChatStartupRefusalReason::ReadOnlyDirectory);
        let detail = detail.expect("parent link refusal detail");
        assert!(detail.contains(&target.display().to_string()), "{detail}");
        assert!(
            detail.contains("leads somewhere else through a link"),
            "{detail}"
        );

        // 5. A stored entry containing `..` is refused with the exact sentence
        //    and ReadOnlyDirectory reason.
        let dotdot = format!("{}/../fresh", data_root.display());
        store
            .update(|settings| {
                settings.read_only_mounts = vec![dotdot.clone()];
            })
            .unwrap();
        let dotdot_error = store.opened_read_only_mounts().unwrap_err();
        let (reason, detail) =
            crate::ChatStartupRefusalReason::of(&dotdot_error).expect("dotdot refusal");
        assert_eq!(reason, crate::ChatStartupRefusalReason::ReadOnlyDirectory);
        assert_eq!(
            detail.as_deref(),
            Some(
                format!(
                    "{dotdot} has .. in it, so chats cannot start with it. Remove it under Read-only directories in the Mutator's General settings, then add the folder's full path."
                )
                .as_str()
            )
        );

        // 6. A folder below SeedDesk's own runtime root is refused for both
        //    Settings read-only directories and per-chat read grants.
        let runtime_child = home
            .join(seeddesk_core::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE)
            .join("state");
        fs::create_dir_all(&runtime_child).unwrap();
        let mount_err = validate_agent_read_only_mount(
            runtime_child.as_os_str(),
            &store.canonical_root,
            &store.common_git_directory,
        )
        .unwrap_err();
        assert!(
            format!("{mount_err:#}").contains("SeedDesk's own runtime folder"),
            "{mount_err:#}"
        );
        let grant_err = crate::resolve_chat_path_grant(
            runtime_child.as_os_str(),
            crate::PathAccess::Read,
            &store.canonical_root,
            &store.common_git_directory,
        )
        .unwrap_err();
        assert!(
            format!("{grant_err:#}").contains("SeedDesk's own runtime folder"),
            "{grant_err:#}"
        );
    }
    #[test]
    fn every_settings_writer_preserves_unknown_raw_values_and_other_windows_choices() {
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        let original = r#"{"schema":1,"read_only_mounts":[],"future_bool":true,"future_null":null,"future_text":"a\u0062\n","future_array":[1, false, {"x":1e400}],"future_number":123456789012345678901234567890,"future_duplicate":0,"future_duplicate":2.000e+400}"#;
        seeddesk_atomic_file::write(&store.path, original).unwrap();
        let raw = |store: &MutatorSettingsStore| -> std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> {
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap()
        };
        let before = raw(&store);
        let other = store.clone();
        store.set_build_previews_on_demand(false).unwrap();
        other
            .update_fallible(|settings| {
                settings.build_previews_on_demand = false;
                Ok(())
            })
            .unwrap();
        store.set_cpu_target(Some(75)).unwrap();
        other
            .update_observed(
                |settings| settings.build_previews_on_demand = false,
                |parent| sync_directory(parent, "test settings"),
            )
            .unwrap();
        let after = raw(&store);
        for (key, value) in before.iter().filter(|(key, _)| key.starts_with("future_")) {
            assert_eq!(after[key].get(), value.get(), "{key}");
        }
        // Another build publishes an extension after both handles have saved.
        // The next save must re-read its raw value under the shared lock.
        let mut changed = after;
        changed.insert(
            "future_text".into(),
            serde_json::value::RawValue::from_string(r#""changed\u0061""#.into()).unwrap(),
        );
        seeddesk_atomic_file::write(&store.path, serde_json::to_vec(&changed).unwrap()).unwrap();
        store.set_build_previews_on_demand(false).unwrap();
        other.set_cpu_target(Some(75)).unwrap();
        assert_eq!(raw(&store)["future_text"].get(), r#""changed\u0061""#);
        let choices = other.load().unwrap();
        assert!(!choices.build_previews_on_demand);
        assert_eq!(choices.cpu_target_percent, Some(75));
        let bytes = fs::read(&store.path).unwrap();
        assert!(other
            .finish_provider_setup(crate::Backend::Codex, None)
            .is_err());
        assert_eq!(fs::read(&store.path).unwrap(), bytes);
        seeddesk_atomic_file::write(
            &store.path,
            br#"{"schema":1,"schema":1,"read_only_mounts":[]}"#,
        )
        .unwrap();
        let invalid = fs::read(&store.path).unwrap();
        assert!(store.set_build_previews_on_demand(false).is_err());
        assert_eq!(fs::read(&store.path).unwrap(), invalid);
        for refused in [
            r#"{"schema":999,"read_only_mounts":[],"future_text":"keep"}"#,
            r#"{"schema":1,"read_only_mounts":[],"cpu_target_percent":"bad","future_text":"keep"}"#,
        ] {
            seeddesk_atomic_file::write(&store.path, refused).unwrap();
            assert!(store.set_build_previews_on_demand(false).is_err());
            assert!(other.set_cpu_target(Some(75)).is_err());
            assert_eq!(fs::read(&store.path).unwrap(), refused.as_bytes());
        }
    }

    #[test]
    fn the_remembered_update_chat_model_round_trips_and_survives_an_older_build() {
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        assert_eq!(store.load().unwrap().upgrade_chat_model, None);
        let model = AgentModel::ALL[AgentModel::ALL.len() - 1];
        store.remember_upgrade_chat_model(model).unwrap();
        assert_eq!(
            store.clone().load().unwrap().upgrade_chat_model,
            Some(model)
        );
        let bytes = fs::read(&store.path).unwrap();
        store.remember_upgrade_chat_model(model).unwrap();
        assert_eq!(
            fs::read(&store.path).unwrap(),
            bytes,
            "an unchanged choice is not rewritten"
        );

        seeddesk_atomic_file::write(
            &store.path,
            r#"{"schema":1,"read_only_mounts":[],"upgrade_chat_model":"a-model-from-a-newer-build"}"#,
        )
        .unwrap();
        assert_eq!(store.load().unwrap().upgrade_chat_model, None);
        store.set_build_previews_on_demand(false).unwrap();
        let raw: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(
            raw["upgrade_chat_model"].get(),
            r#""a-model-from-a-newer-build""#
        );
    }

    #[test]
    fn settings_files_naming_retired_cursor_still_load_and_reject_unknown_providers() {
        let temporary = tempfile::tempdir().unwrap();
        let store = MutatorSettingsStore {
            path: temporary.path().join(MUTATOR_SETTINGS_FILE_NAME),
            canonical_root: temporary.path().to_path_buf(),
            common_git_directory: temporary.path().to_path_buf(),
            durability: Arc::new(Mutex::new(None)),
            cleanup_cursor: Arc::new(Mutex::new(None)),
        };
        seeddesk_atomic_file::write(
            &store.path,
            r#"{
                "schema": 1,
                "read_only_mounts": [],
                "enabled_providers": ["codex", "cursor", "claude"],
                "provider_paths": {"cursor": "/usr/local/bin/agent", "codex": "/usr/bin/codex"},
                "usage_polling_disabled": ["cursor", "gemini"]
            }"#,
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(
            loaded.enabled_providers,
            BTreeSet::from([Backend::Codex, Backend::Claude])
        );
        assert!(loaded.provider_paths.contains_key(&Backend::Codex));
        assert_eq!(loaded.provider_paths.len(), 1);
        assert_eq!(
            loaded.usage_polling_disabled,
            BTreeSet::from([Backend::Gemini])
        );
        assert!(store.require_model_enabled(AgentModel::CursorSol).is_err());
        assert!(store
            .require_agent_enabled(ChatAgent::chosen(AgentModel::CursorAuto))
            .is_err());

        seeddesk_atomic_file::write(
            &store.path,
            r#"{"schema":1,"read_only_mounts":[],"enabled_providers":["unknown_provider"]}"#,
        )
        .unwrap();
        assert!(store.load().is_err());
    }
}

/// How long the temporary step of the sign's three-state silence lasts.
pub const ATTENTION_SILENCE_MILLIS: u64 = 5 * 60 * 1000;

/// The person's shared choice to keep the attention feed quiet, independent
/// of whether any chat needs attention. A secondary press on the sign cycles
/// enabled, silenced for five minutes, and silenced until enabled again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttentionSilence {
    Enabled,
    /// Silenced until this wall-clock millisecond. It is a moment rather than
    /// a remaining duration because the windows that read it are not the
    /// window that wrote it.
    Temporary(u64),
    UntilEnabled,
}

impl AttentionSilence {
    pub fn current(self, now_unix_ms: u64) -> Self {
        match self {
            Self::Temporary(until) if !attention_silence_stands(until, now_unix_ms) => {
                Self::Enabled
            }
            current => current,
        }
    }

    pub fn next(self, now_unix_ms: u64) -> Self {
        match self.current(now_unix_ms) {
            Self::Enabled => Self::Temporary(now_unix_ms.saturating_add(ATTENTION_SILENCE_MILLIS)),
            Self::Temporary(_) => Self::UntilEnabled,
            Self::UntilEnabled => Self::Enabled,
        }
    }

    pub fn silenced(self) -> bool {
        self != Self::Enabled
    }
}

/// Upper-bound check rejects implausibly distant timestamps from backwards clock jumps.
pub fn attention_silence_stands(until_unix_ms: u64, now_unix_ms: u64) -> bool {
    (1..=ATTENTION_SILENCE_MILLIS).contains(&until_unix_ms.saturating_sub(now_unix_ms))
}
