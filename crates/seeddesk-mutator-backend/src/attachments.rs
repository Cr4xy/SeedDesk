use crate::create_or_verify_real_subdirectory;
use crate::diagnostic_line;
use crate::hard_link_open_file_at;
use crate::is_chat_identity;
use crate::is_picture_mark;
use crate::open_owned_real_directory;
use crate::open_pinned_workspace_directory;
use crate::opening_messages;
use crate::read_pinned_workspace_directory;
use crate::report_lock_contention;
use crate::require_owned_real_directory;
use crate::require_real_subdirectory;
use crate::restrict_directory_durably;
use crate::staged_chat_identity;
use crate::sync_directory;
use crate::workspace_entry_name;
use crate::ChatAgent;
use crate::ChatStore;
use crate::ClipboardImageKind;
use crate::DraftChatLink;
use crate::DraftWishlistReference;
use crate::FleetEntry;
use crate::PreparedFleet;
use crate::WorkspaceEntrySnapshot;
use crate::MAX_CHAT_STAGE_JANITOR_BACKGROUND_PASSES;
use crate::MAX_CHAT_STAGE_JANITOR_SCANS_PER_OPEN;
use crate::{bounded_command_output_with_own_proc, AuxiliaryDescriptors, DrawnPicture};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::spawner::{Slot, SlotRange};
use seeddesk_core::{
    lock_diagnostics::{
        publish_lock_context, read_lock_context, CrossProcessLockPurpose, HeldFlock, LockAttempt,
        LockMode, LockProvenance,
    },
    widget_inspection::{validate_widget_selection, WidgetSelection},
};
use seeddesk_mutator_paint::{
    picture_thumbnail, PICTURE_INSET, PICTURE_MAX_WIDTH, PICTURE_ROWS, PICTURE_SAMPLE,
};

/// A video still is optional UI decoration, so a damaged container gets only
/// a short opportunity to produce one. Extraction happens on a bounded worker
/// and failure leaves the original attachment path visible.
pub const VIDEO_THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(8);
/// The decoder is asked for at most the sampled thumbnail dimensions below;
/// this generous compressed-output ceiling still prevents a broken encoder
/// stream from filling the frontend worker's memory.
pub const MAX_VIDEO_THUMBNAIL_PNG_BYTES: usize = 4 * 1024 * 1024;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::fd::AsFd;
use std::time::Duration;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
};

/// Priority order for pasted images (Print Screen is always `image/png`); byte signatures are
/// verified so a client claiming a wrong media type cannot hand the agent an unopenable file.
pub use seeddesk_mutator_paint::CLIPBOARD_IMAGE_KINDS;
/// Admission hints only: video bytes stay untouched and ffmpeg still checks for a video stream,
/// avoiding spawning a media process for generic files.
const VIDEO_ATTACHMENT_EXTENSIONS: &[&str] = &[
    "3g2", "3gp", "avi", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "ogv", "webm",
    "wmv",
];

pub fn is_video_attachment_leaf(leaf: &str) -> bool {
    let Some((stem, extension)) = leaf.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && VIDEO_ATTACHMENT_EXTENSIONS
            .iter()
            .any(|candidate| extension.eq_ignore_ascii_case(candidate))
}
/// Lives deliberately outside every worktree so attachments do not dirty commits or builds, and
/// must outlive the paste as long as transcripts reference them.
pub const CHAT_ATTACHMENT_DIRECTORY_NAME: &str = "mutator-attachments";
/// Private sibling namespace for attachment bundles which are not yet safe
/// for an agent to observe. An agent receives every chat's public directory,
/// never this staging directory ([`agent_attachment_store`]).
pub const ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME: &str = ".bundle-stages-v1";
pub const ATTACHMENT_BUNDLE_STAGE_PREFIX: &str = ".bundle-v1-";
pub const ATTACHMENT_BUNDLE_STAGE_SUFFIX: &str = ".writing";
pub const ATTACHMENT_BUNDLE_LOCK_NAME: &str = ".seeddesk-attachment.lock";
pub const ATTACHMENT_BUNDLE_JANITOR_LOCK_NAME: &str = ".janitor.lock";
pub const ATTACHMENT_FILE_STAGE_PREFIX: &str = ".file-v1-";
pub const ATTACHMENT_FILE_STAGE_SUFFIX: &str = ".pending";
pub const ATTACHMENT_FILE_STAGE_PAYLOAD_NAME: &str = "payload";
pub const ATTACHMENT_FILE_STAGE_INTENT_NAME: &str = "intent.json";
pub const ATTACHMENT_STAGE_REFERENCE_SCHEMA: u32 = 1;
pub const MAX_ATTACHMENT_STAGE_INTENT_BYTES: u64 = 4096;
/// One atomic, frontend-scoped checkpoint of complete unsent message fields.
/// Its owned regular-file and format checks protect recovery; content has no
/// size or count ceiling.
pub const FRONTEND_DRAFT_SCHEMA: u32 = 1;
pub const FRONTEND_DRAFT_V2_SCHEMA: u32 = 2;
pub const FRONTEND_DRAFT_V2_FILE_PREFIX: &str = ".frontend-drafts-v2-";
pub const FRONTEND_DRAFT_FILE_PREFIX: &str = ".frontend-drafts-v1-";
pub const FRONTEND_DRAFT_FILE_SUFFIX: &str = ".json";
pub const FRONTEND_DRAFT_LOCK_SUFFIX: &str = ".lock";
pub const MAX_ATTACHMENT_BUNDLE_LEAF_BYTES: usize = 192;
pub const MAX_ATTACHMENT_BUNDLE_JANITOR_SCANS_PER_PASS: usize = 32;
pub const MAX_ATTACHMENT_BUNDLE_JANITOR_REMOVALS_PER_PASS: usize = 8;
pub const MAX_ATTACHMENT_BUNDLE_JANITOR_TIME: Duration = Duration::from_millis(5);
/// Real-time janitor lock wait per pass; cannot use the session or behaviour clock lest a test's
/// frozen clock make waiting endless.
pub const ATTACHMENT_JANITOR_PATIENCE: Duration = Duration::from_millis(512);
pub const MIXED_HISTORY_ATTACHMENT_NAME: &str = "MIXED_CHAT_HISTORY.jsonl";
/// Per-model cap on prepared chats from one keystroke; each spawns a worktree, agent process, and
/// build directory, keeping simultaneous machine cost absorbable.
pub const MAX_PREPARED_STARTS: usize = 8;
/// Total prepared-chat cap across all models per keystroke; higher than `MAX_PREPARED_STARTS` so
/// multi-model attempts can run concurrently while bounding machine cost.
pub const MAX_PREPARED_FLEET_CHATS: usize = 16;

pub fn attachment_store_directory(shared_state_directory: &Path) -> Result<PathBuf> {
    let store = create_or_verify_real_subdirectory(
        shared_state_directory,
        Path::new(CHAT_ATTACHMENT_DIRECTORY_NAME),
        "shared Mutator attachment store",
    )?;
    require_owned_real_directory(&store, "shared Mutator attachment store")?;
    // Fenced once per process even after `EEXIST`, since a concurrent `mkdir` can become visible
    // before its parent-directory sync completes.
    restrict_directory_durably(&store, 0o700, "shared Mutator attachment store")?;
    Ok(store)
}

pub fn attachment_bundle_stage_directory(attachment_store: &Path) -> Result<PathBuf> {
    let stages = create_or_verify_real_subdirectory(
        attachment_store,
        Path::new(ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME),
        "private Mutator attachment-bundle staging store",
    )?;
    require_owned_real_directory(&stages, "private Mutator attachment-bundle staging store")?;
    restrict_directory_durably(
        &stages,
        0o700,
        "private Mutator attachment-bundle staging store",
    )?;
    Ok(stages)
}

pub fn validate_attachment_leaf(leaf: &str) -> Result<()> {
    ensure!(
        !leaf.is_empty() && leaf.len() <= MAX_ATTACHMENT_BUNDLE_LEAF_BYTES,
        "attachment filenames must contain 1..={MAX_ATTACHMENT_BUNDLE_LEAF_BYTES} bytes"
    );
    ensure!(
        leaf != "."
            && leaf != ".."
            && leaf
                .bytes()
                .all(|byte| { byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-') }),
        "attachment filenames may contain only ASCII letters, digits, dot, underscore, and dash"
    );
    Ok(())
}

pub fn open_attachment_lock(path: &Path, label: &str) -> Result<File> {
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {label} {}", path.display()))?;
    let opened = lock
        .metadata()
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    let named = fs::symlink_metadata(path)
        .with_context(|| format!("reinspect {label} {}", path.display()))?;
    ensure!(
        opened.is_file()
            && opened.uid() == unsafe { libc::geteuid() }
            && named.is_file()
            && !named.file_type().is_symlink()
            && named.uid() == unsafe { libc::geteuid() }
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "{label} {} has unsafe identity or ownership",
        path.display()
    );
    Ok(lock)
}

pub fn open_existing_attachment_lock(path: &Path, label: &str) -> Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {label} {}", path.display()))?;
    let opened = lock.metadata()?;
    let named = fs::symlink_metadata(path)?;
    ensure!(
        opened.is_file()
            && opened.uid() == unsafe { libc::geteuid() }
            && named.is_file()
            && !named.file_type().is_symlink()
            && named.uid() == unsafe { libc::geteuid() }
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "{label} {} has unsafe identity or ownership",
        path.display()
    );
    Ok(lock)
}

pub fn claim_attachment_lock(
    mut lock: File,
    nonblocking: bool,
    purpose: CrossProcessLockPurpose,
) -> Result<Option<HeldFlock>> {
    let mut waiting = false;
    loop {
        match HeldFlock::acquire(lock, LockMode::Exclusive, !waiting, purpose)
            .with_context(|| format!("claim {}", purpose.as_str()))?
        {
            Ok(held) => {
                publish_lock_context(
                    held.file(),
                    purpose,
                    LockMode::Exclusive,
                    LockProvenance::ExclusiveAcquisition,
                )
                .with_context(|| format!("publish {} lock acquisition", purpose.as_str()))?;
                return Ok(Some(held));
            }
            Err((_, LockAttempt::Contended | LockAttempt::Interrupted)) if nonblocking => {
                return Ok(None)
            }
            Err((returned, LockAttempt::Contended)) => {
                let published = read_lock_context(&returned)
                    .ok()
                    .flatten()
                    .map_or_else(|| "unavailable".to_owned(), |context| context.describe());
                let _ = diagnostic_line(format!(
                    "mutator_lock_contended requested={} published={}\n",
                    purpose.as_str(),
                    serde_json::to_string(&published)
                        .unwrap_or_else(|_| "\"unavailable\"".to_owned())
                ));
                waiting = true;
                lock = returned;
            }
            Err((returned, _)) => lock = returned,
        }
    }
}

pub use seeddesk_workflow::credential_mirror::pinned_directory_path;

/// Staged outside agent view until written, validated, and synced; retained flock distinguishes
/// live writers from SIGKILL remnants and atomic no-replace rename publishes all-or-nothing.
pub struct AttachmentBundle {
    attachment_store: PathBuf,
    stage_root: PathBuf,
    pub stage_path: Option<PathBuf>,
    public_path: PathBuf,
    directory: File,
    /// Taken by publication, which hands the one acquisition on.
    lock: Option<HeldFlock>,
    leaves: Vec<OsString>,
    bytes: u64,
}

impl AttachmentBundle {
    pub fn create(shared_state_directory: &Path, identity: &str) -> Result<Self> {
        ensure!(
            is_chat_identity(identity),
            "{identity:?} does not name a chat"
        );
        let attachment_store = attachment_store_directory(shared_state_directory)?;
        let stage_root = attachment_bundle_stage_directory(&attachment_store)?;
        let janitor_lock = open_attachment_lock(
            &stage_root.join(ATTACHMENT_BUNDLE_JANITOR_LOCK_NAME),
            "attachment-bundle janitor lock",
        )?;
        let _janitor_lock = claim_attachment_lock(
            janitor_lock,
            false,
            CrossProcessLockPurpose::AttachmentBundleCreation,
        )?;
        let public_path = attachment_store.join(identity);
        ensure!(
            !public_path.exists(),
            "chat attachment directory {} already exists",
            public_path.display()
        );
        let stage_path = stage_root.join(format!(
            "{ATTACHMENT_BUNDLE_STAGE_PREFIX}{identity}-{}{ATTACHMENT_BUNDLE_STAGE_SUFFIX}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(&stage_path)
            .with_context(|| format!("create attachment-bundle stage {}", stage_path.display()))?;
        let result = (|| -> Result<Self> {
            let directory =
                open_pinned_workspace_directory(&stage_path, "private attachment-bundle stage")?;
            let lock_path = pinned_directory_path(&directory).join(ATTACHMENT_BUNDLE_LOCK_NAME);
            let lock = claim_attachment_lock(
                open_attachment_lock(&lock_path, "attachment-bundle writer lock")?,
                false,
                CrossProcessLockPurpose::AttachmentBundleWriter,
            )?;
            sync_directory(&stage_path, "new attachment-bundle stage")?;
            sync_directory(&stage_root, "attachment-bundle staging store")?;
            Ok(Self {
                attachment_store,
                stage_root: stage_root.clone(),
                stage_path: Some(stage_path.clone()),
                public_path,
                directory,
                lock,
                leaves: Vec::new(),
                bytes: 0,
            })
        })();
        if result.is_err() {
            let _ = fs::remove_file(stage_path.join(ATTACHMENT_BUNDLE_LOCK_NAME));
            let _ = fs::remove_dir(&stage_path);
            let _ = sync_directory(&stage_root, "failed attachment-bundle creation cleanup");
        }
        result
    }

    pub fn public_path(&self) -> &Path {
        &self.public_path
    }

    fn admit_file(&self, leaf: &str) -> Result<()> {
        validate_attachment_leaf(leaf)?;
        ensure!(
            !self.leaves.iter().any(|name| name == OsStr::new(leaf)),
            "attachment bundle already contains {leaf}"
        );
        Ok(())
    }

    pub fn write_with<F>(&mut self, leaf: &str, maximum_bytes: u64, write: F) -> Result<PathBuf>
    where
        F: FnOnce(&mut dyn Write) -> Result<()>,
    {
        self.admit_file(leaf)?;
        self.leaves
            .try_reserve(1)
            .context("Not enough memory to record the attachment")?;
        let path = pinned_directory_path(&self.directory).join(leaf);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("create staged attachment {leaf}"))?;
        // Record leaf before creating the file so Drop cleans up partial writes on failure.
        self.leaves.push(OsString::from(leaf));
        let result = (|| -> Result<u64> {
            let written = {
                let mut limited = LimitedAttachmentWriter::new(&mut output, maximum_bytes);
                write(&mut limited).with_context(|| format!("write staged attachment {leaf}"))?;
                limited.written()
            };
            output
                .sync_all()
                .with_context(|| format!("sync staged attachment {leaf}"))?;
            let opened = output.metadata()?;
            let named = fs::symlink_metadata(&path)?;
            ensure!(
                opened.is_file()
                    && opened.uid() == unsafe { libc::geteuid() }
                    && opened.nlink() == 1
                    && opened.len() == written
                    && named.is_file()
                    && !named.file_type().is_symlink()
                    && named.dev() == opened.dev()
                    && named.ino() == opened.ino(),
                "staged attachment {leaf} changed before it was sealed"
            );
            self.bytes
                .checked_add(written)
                .context("attachment-bundle byte total overflowed")?;
            Ok(written)
        })();
        let written = match result {
            Ok(written) => written,
            Err(error) => {
                drop(output);
                let _ = fs::remove_file(&path);
                let _ = self.leaves.pop();
                let _ = self.directory.sync_all();
                return Err(error);
            }
        };
        self.bytes = self.bytes.saturating_add(written);
        Ok(self.public_path.join(leaf))
    }

    pub fn copy_owned_file(
        &mut self,
        source: &Path,
        leaf: &str,
        maximum_bytes: u64,
        label: &str,
    ) -> Result<PathBuf> {
        let named_before = fs::symlink_metadata(source)
            .with_context(|| format!("inspect {label} {}", source.display()))?;
        ensure!(
            named_before.is_file()
                && !named_before.file_type().is_symlink()
                && named_before.uid() == unsafe { libc::geteuid() }
                && (1..=2).contains(&named_before.nlink())
                && named_before.len() <= maximum_bytes,
            "{label} {} must be a bounded owned regular file with no unexpected aliases",
            source.display()
        );
        let mut input = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(source)
            .with_context(|| format!("open {label} {}", source.display()))?;
        let opened_before = input.metadata()?;
        let named_open = fs::symlink_metadata(source)?;
        let snapshot = WorkspaceEntrySnapshot::from_metadata(&opened_before);
        ensure!(
            snapshot == WorkspaceEntrySnapshot::from_metadata(&named_before)
                && snapshot == WorkspaceEntrySnapshot::from_metadata(&named_open),
            "{label} {} changed while it was opened",
            source.display()
        );
        let expected = opened_before.len();
        let destination = self.write_with(leaf, maximum_bytes, |output| {
            let copied = io::copy(
                &mut Read::take(&mut input, maximum_bytes.saturating_add(1)),
                output,
            )
            .with_context(|| format!("copy {label} {}", source.display()))?;
            ensure!(
                copied == expected && copied <= maximum_bytes,
                "{label} {} changed length while it was copied",
                source.display()
            );
            Ok(())
        })?;
        let opened_after = input.metadata()?;
        let named_after = fs::symlink_metadata(source)?;
        ensure!(
            snapshot == WorkspaceEntrySnapshot::from_metadata(&opened_after)
                && snapshot == WorkspaceEntrySnapshot::from_metadata(&named_after)
                && opened_after.nlink() == opened_before.nlink()
                && named_after.nlink() == opened_before.nlink()
                && named_after.uid() == unsafe { libc::geteuid() },
            "{label} {} changed while it was copied",
            source.display()
        );
        Ok(destination)
    }

    pub fn publish(mut self) -> Result<PublishedAttachmentBundle> {
        let stage_path = self
            .stage_path
            .as_ref()
            .context("attachment bundle was already published")?;
        let opened = self.directory.metadata()?;
        let named = fs::symlink_metadata(stage_path)?;
        ensure!(
            opened.is_dir()
                && opened.uid() == unsafe { libc::geteuid() }
                && named.is_dir()
                && !named.file_type().is_symlink()
                && named.dev() == opened.dev()
                && named.ino() == opened.ino(),
            "attachment-bundle stage was replaced before publication"
        );
        sync_directory(stage_path, "complete attachment-bundle stage")?;
        rename_noreplace(stage_path, &self.public_path, "publish attachment bundle")?;
        // Clear stage_path immediately after rename so Drop never deletes a published bundle if
        // sync fails.
        self.stage_path = None;
        let published = fs::symlink_metadata(&self.public_path)?;
        ensure!(
            published.is_dir()
                && !published.file_type().is_symlink()
                && published.dev() == opened.dev()
                && published.ino() == opened.ino(),
            "published attachment bundle does not name the staged directory"
        );
        // Once this succeeds, every already-synced file and the public
        // directory entry survive a power loss together.
        sync_directory(
            &self.attachment_store,
            "published attachment-bundle identity",
        )?;
        Ok(PublishedAttachmentBundle {
            public_path: self.public_path.clone(),
            directory: self.directory.try_clone()?,
            _lock: self.lock.take(),
        })
    }
}

impl Drop for AttachmentBundle {
    fn drop(&mut self) {
        let Some(stage_path) = self.stage_path.as_ref() else {
            return;
        };
        for leaf in self.leaves.iter().rev() {
            let _ = fs::remove_file(pinned_directory_path(&self.directory).join(leaf));
        }
        let _ = fs::remove_file(
            pinned_directory_path(&self.directory).join(ATTACHMENT_BUNDLE_LOCK_NAME),
        );
        let _ = fs::remove_dir(stage_path);
        let _ = sync_directory(&self.stage_root, "aborted attachment-bundle cleanup");
    }
}

pub struct PublishedAttachmentBundle {
    pub public_path: PathBuf,
    directory: File,
    _lock: Option<HeldFlock>,
}

impl PublishedAttachmentBundle {
    /// Call only after the referencing transcript/draft is durable; unlinking the lock exposes
    /// orphans to the janitor.
    pub fn commit(self) -> Result<()> {
        let lock_path = pinned_directory_path(&self.directory).join(ATTACHMENT_BUNDLE_LOCK_NAME);
        match fs::remove_file(&lock_path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("remove committed attachment lock {}", lock_path.display())
                })
            }
        }
        self.directory.sync_all().with_context(|| {
            format!(
                "sync committed attachment bundle {}",
                self.public_path.display()
            )
        })?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttachmentBundleCleanup {
    pub scanned: usize,
    pub removed: usize,
    pub more_possible: bool,
    /// Someone else held the janitor lock, so callers must wait via [`await_attachment_janitor`]
    /// rather than burning pass budget on microsecond refusals.
    pub janitor_busy: bool,
}

#[derive(Debug, Default)]
pub struct AttachmentBundleJanitorState {
    stages: Option<fs::ReadDir>,
    public: Option<fs::ReadDir>,
    /// Whether the traversal in progress has finished the staging store and
    /// is working through the public one, so a resumed pass does not list
    /// the staging store again.
    in_public: bool,
    /// How many whole traversals have begun, which lets a test prove that
    /// opening another store resumed the one in progress.
    pub sweeps_started: usize,
}

/// Process-wide janitor cursor and `running` flag shared across store opens so windows resume the
/// active sweep instead of spawning overlapping traversals.
#[derive(Debug, Default)]
pub struct ProcessAttachmentJanitor {
    pub state: Mutex<AttachmentBundleJanitorState>,
    running: AtomicBool,
    pub threads_started: AtomicUsize,
}

static PROCESS_ATTACHMENT_JANITORS: Mutex<BTreeMap<PathBuf, Arc<ProcessAttachmentJanitor>>> =
    Mutex::new(BTreeMap::new());

pub fn process_attachment_janitor(store: &ChatStore) -> Arc<ProcessAttachmentJanitor> {
    PROCESS_ATTACHMENT_JANITORS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(store.shared_state_directory.clone())
        .or_default()
        .clone()
}

pub fn continue_attachment_janitor(store: &ChatStore) {
    continue_attachment_janitor_with(store, &process_attachment_janitor(store), |name, work| {
        thread::Builder::new().name(name).spawn(work).map(drop)
    })
}

pub fn continue_attachment_janitor_with(
    store: &ChatStore,
    janitor: &Arc<ProcessAttachmentJanitor>,
    spawn: impl FnOnce(String, Box<dyn FnOnce() + Send>) -> io::Result<()>,
) {
    if janitor.running.swap(true, Ordering::AcqRel) {
        return;
    }
    let failed = |error: anyhow::Error| {
        let _ = diagnostic_line(format!(
            "mutator_attachment_janitor_failed reason={}\n",
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    };
    let pass = |store: &ChatStore, janitor: &ProcessAttachmentJanitor| {
        let mut state = janitor
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cleanup_abandoned_attachment_bundles(store, &mut state)
    };
    match pass(store, janitor) {
        Ok(cleanup) if cleanup.more_possible => {}
        Ok(_) => {
            janitor.running.store(false, Ordering::Release);
            return;
        }
        Err(error) => {
            janitor.running.store(false, Ordering::Release);
            failed(error);
            return;
        }
    }
    let background_store = store.clone();
    let background = janitor.clone();
    let work: Box<dyn FnOnce() + Send> = Box::new(move || {
        let mut finished = false;
        for _ in 0..MAX_CHAT_STAGE_JANITOR_BACKGROUND_PASSES {
            match pass(&background_store, &background) {
                // Wait for the lock holder instead of looping immediately, which would exhaust all
                // passes on refusals while the holder is descheduled.
                Ok(cleanup) if cleanup.janitor_busy => {
                    match await_attachment_janitor(&background_store) {
                        Ok(_) => continue,
                        Err(error) => failed(error),
                    }
                }
                Ok(cleanup) if cleanup.more_possible => continue,
                Ok(_) => {}
                Err(error) => failed(error),
            }
            finished = true;
            break;
        }
        if !finished {
            // The cursor stays where it stopped, so the next store open
            // resumes the traversal rather than beginning it again.
            let _ = diagnostic_line(
                "mutator_attachment_janitor_deferred reason=pass_limit\n".to_owned(),
            );
        }
        background.running.store(false, Ordering::Release);
    });
    janitor.threads_started.fetch_add(1, Ordering::AcqRel);
    if let Err(error) = spawn("mutator-attachment-janitor".to_owned(), work) {
        janitor.running.store(false, Ordering::Release);
        let _ = diagnostic_line(format!(
            "mutator_attachment_janitor_start_failed reason={}\n",
            serde_json::to_string(&error.to_string()).unwrap_or_default()
        ));
    }
}

/// Notified whenever the background janitor begins waiting for a janitor
/// lock someone else holds, so a test can let go at exactly that moment.
#[cfg(any(test, feature = "test-support"))]
pub static ATTACHMENT_JANITOR_AWAITED: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

pub fn await_attachment_janitor(store: &ChatStore) -> Result<bool> {
    let lock = store
        .shared_state_directory
        .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
        .join(ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME)
        .join(ATTACHMENT_BUNDLE_JANITOR_LOCK_NAME);
    #[cfg(any(test, feature = "test-support"))]
    ATTACHMENT_JANITOR_AWAITED.notify();
    seeddesk_wait::lock_free(
        &lock,
        &seeddesk_wait::Once::after(ATTACHMENT_JANITOR_PATIENCE),
    )
    .with_context(|| format!("wait for attachment janitor {}", lock.display()))
}

#[cfg(any(test, feature = "test-support"))]
pub fn attachment_janitor_is_running(janitor: &ProcessAttachmentJanitor) -> bool {
    janitor.running.load(Ordering::Acquire)
}

pub fn staged_attachment_bundle_identity(name: &OsStr) -> Option<&str> {
    let name = name.to_str()?;
    let body = name
        .strip_prefix(ATTACHMENT_BUNDLE_STAGE_PREFIX)?
        .strip_suffix(ATTACHMENT_BUNDLE_STAGE_SUFFIX)?;
    let (identity, nonce) = body.split_once('-')?;
    let lowercase_hex = |value: &str| {
        value.len() == 32
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    (lowercase_hex(identity) && lowercase_hex(nonce)).then_some(identity)
}

pub fn remove_abandoned_attachment_directory(
    path: &Path,
    directory: &File,
    allow_missing_lock: bool,
) -> Result<bool> {
    let opened = directory.metadata()?;
    let named = fs::symlink_metadata(path)?;
    ensure!(
        opened.is_dir()
            && opened.uid() == unsafe { libc::geteuid() }
            && named.is_dir()
            && !named.file_type().is_symlink()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "abandoned attachment directory changed while it was pinned"
    );
    let pinned = pinned_directory_path(directory);
    let mut leaves = Vec::new();
    let mut saw_lock = false;
    for entry in read_pinned_workspace_directory(directory, "abandoned attachment directory")? {
        let entry = entry.context("list abandoned attachment directory")?;
        leaves
            .try_reserve(1)
            .context("reserve attachment cleanup entries")?;
        let leaf = entry.file_name();
        let metadata = fs::symlink_metadata(pinned.join(&leaf))?;
        ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1,
            "abandoned attachment directory contains an unsafe entry"
        );
        if leaf == OsStr::new(ATTACHMENT_BUNDLE_LOCK_NAME) {
            saw_lock = true;
        }
        leaves.push(leaf);
    }
    if !saw_lock && !(allow_missing_lock && leaves.is_empty()) {
        // Only an empty stage (killed between mkdir and lock creation) is safe to remove without
        // lock evidence.
        return Ok(false);
    }
    for leaf in leaves.iter().rev() {
        fs::remove_file(pinned.join(leaf)).with_context(|| {
            format!(
                "remove abandoned attachment entry {}",
                path.join(leaf).display()
            )
        })?;
    }
    directory.sync_all()?;
    let named_final = fs::symlink_metadata(path)?;
    ensure!(
        named_final.is_dir()
            && !named_final.file_type().is_symlink()
            && named_final.dev() == opened.dev()
            && named_final.ino() == opened.ino(),
        "abandoned attachment directory was replaced during cleanup"
    );
    fs::remove_dir(path)
        .with_context(|| format!("remove abandoned attachment directory {}", path.display()))?;
    Ok(true)
}

pub fn transcript_stage_may_publish_identity(store: &ChatStore, identity: &str) -> bool {
    let Ok(stages) = store.stage_directory() else {
        return true;
    };
    // Bound by entry count only, not wall clock, so scheduler preemption cannot starve empty-chat
    // deletion.
    let Ok(entries) = fs::read_dir(stages) else {
        return true;
    };
    for (index, entry) in entries.enumerate() {
        if index >= MAX_CHAT_STAGE_JANITOR_SCANS_PER_OPEN {
            // Failing closed can retain an orphan for one more startup; it
            // cannot delete a ready transcript's attachments.
            return true;
        }
        let Ok(entry) = entry else {
            return true;
        };
        if staged_chat_identity(&entry.file_name()) == Some(identity) {
            return true;
        }
    }
    false
}

/// Incrementally remove only attachment transactions which the retained-lock
/// protocol proves have no live writer and no durable chat publication.
pub fn cleanup_abandoned_attachment_bundles(
    store: &ChatStore,
    state: &mut AttachmentBundleJanitorState,
) -> Result<AttachmentBundleCleanup> {
    // Avoid creating or fsyncing directories here; if the stage dir is absent, no remnant can
    // exist.
    let relative =
        Path::new(CHAT_ATTACHMENT_DIRECTORY_NAME).join(ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME);
    match fs::symlink_metadata(store.shared_state_directory.join(&relative)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(AttachmentBundleCleanup::default())
        }
        _ => {}
    }
    let stage_root = require_real_subdirectory(
        &store.shared_state_directory,
        &relative,
        "private Mutator attachment-bundle staging store",
    )?;
    let attachment_store = store
        .shared_state_directory
        .join(CHAT_ATTACHMENT_DIRECTORY_NAME);
    require_owned_real_directory(&attachment_store, "shared Mutator attachment store")?;
    require_owned_real_directory(
        &stage_root,
        "private Mutator attachment-bundle staging store",
    )?;
    let janitor_lock = open_attachment_lock(
        &stage_root.join(ATTACHMENT_BUNDLE_JANITOR_LOCK_NAME),
        "attachment-bundle janitor lock",
    )?;
    let Some(_janitor_lock) = claim_attachment_lock(
        janitor_lock,
        true,
        CrossProcessLockPurpose::AttachmentBundleJanitor,
    )?
    else {
        return Ok(AttachmentBundleCleanup {
            more_possible: true,
            janitor_busy: true,
            ..AttachmentBundleCleanup::default()
        });
    };
    // A pass's time slice is the janitor's own budget: behaviour time.
    let started = seeddesk_core::clock::behaviour();
    let mut cleanup = AttachmentBundleCleanup::default();

    if state.stages.is_none() && !state.in_public {
        state.sweeps_started = state.sweeps_started.saturating_add(1);
    }
    let mut stages =
        match (state.in_public, state.stages.take()) {
            (true, _) => None,
            (false, Some(entries)) => Some(entries),
            (false, None) => Some(fs::read_dir(&stage_root).with_context(|| {
                format!("list attachment-bundle stages {}", stage_root.display())
            })?),
        };
    while let Some(entries) = stages.as_mut() {
        if cleanup.scanned >= MAX_ATTACHMENT_BUNDLE_JANITOR_SCANS_PER_PASS
            || cleanup.removed >= MAX_ATTACHMENT_BUNDLE_JANITOR_REMOVALS_PER_PASS
            || seeddesk_core::clock::behaviour_since(started) >= MAX_ATTACHMENT_BUNDLE_JANITOR_TIME
        {
            cleanup.more_possible = true;
            state.stages = stages;
            return Ok(cleanup);
        }
        let Some(entry) = entries.next() else {
            state.in_public = true;
            break;
        };
        cleanup.scanned = cleanup.scanned.saturating_add(1);
        let Ok(entry) = entry else {
            continue;
        };
        if staged_attachment_bundle_identity(&entry.file_name()).is_none() {
            continue;
        }
        let path = stage_root.join(entry.file_name());
        let directory = match open_pinned_workspace_directory(&path, "attachment-bundle stage") {
            Ok(directory) => directory,
            Err(_) => continue,
        };
        let lock_path = pinned_directory_path(&directory).join(ATTACHMENT_BUNDLE_LOCK_NAME);
        let lock = match open_existing_attachment_lock(&lock_path, "attachment-bundle writer lock")
        {
            Ok(lock) => Some(lock),
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
            {
                None
            }
            Err(_) => continue,
        };
        let _lock = match lock {
            Some(lock) => match claim_attachment_lock(
                lock,
                true,
                CrossProcessLockPurpose::AttachmentBundleStageCleanup,
            ) {
                Ok(Some(held)) => Some(held),
                Ok(None) | Err(_) => continue,
            },
            None => None,
        };
        if remove_abandoned_attachment_directory(&path, &directory, true).unwrap_or(false) {
            cleanup.removed = cleanup.removed.saturating_add(1);
            let _ = sync_directory(&stage_root, "attachment-bundle stage cleanup");
        }
    }

    let mut public = match state.public.take() {
        Some(entries) => entries,
        None => fs::read_dir(&attachment_store)
            .with_context(|| format!("list attachment store {}", attachment_store.display()))?,
    };
    loop {
        if cleanup.scanned >= MAX_ATTACHMENT_BUNDLE_JANITOR_SCANS_PER_PASS
            || cleanup.removed >= MAX_ATTACHMENT_BUNDLE_JANITOR_REMOVALS_PER_PASS
            || seeddesk_core::clock::behaviour_since(started) >= MAX_ATTACHMENT_BUNDLE_JANITOR_TIME
        {
            cleanup.more_possible = true;
            state.public = Some(public);
            return Ok(cleanup);
        }
        let Some(entry) = public.next() else {
            state.in_public = false;
            break;
        };
        cleanup.scanned = cleanup.scanned.saturating_add(1);
        let Ok(entry) = entry else {
            continue;
        };
        let Some(identity) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_chat_identity(&identity) {
            continue;
        }
        let path = attachment_store.join(&identity);
        let directory = match open_pinned_workspace_directory(&path, "public chat attachments") {
            Ok(directory) => directory,
            Err(_) => continue,
        };
        let lock_path = pinned_directory_path(&directory).join(ATTACHMENT_BUNDLE_LOCK_NAME);
        let lock =
            match open_existing_attachment_lock(&lock_path, "published attachment-bundle lock") {
                Ok(lock) => lock,
                Err(_) => continue,
            };
        let _lock = match claim_attachment_lock(
            lock,
            true,
            CrossProcessLockPurpose::AttachmentBundlePublicationCleanup,
        ) {
            Ok(Some(held)) => held,
            Ok(None) | Err(_) => continue,
        };
        if store.log_path(&identity).exists() {
            // Publication completed; only the stale transaction marker is
            // left from a crash between its semantic commit and retirement.
            if fs::remove_file(&lock_path).is_ok() {
                let _ = directory.sync_all();
                cleanup.removed = cleanup.removed.saturating_add(1);
            }
            continue;
        }
        if transcript_stage_may_publish_identity(store, &identity) {
            continue;
        }
        if remove_abandoned_attachment_directory(&path, &directory, false).unwrap_or(false) {
            cleanup.removed = cleanup.removed.saturating_add(1);
            let _ = sync_directory(&attachment_store, "published attachment orphan cleanup");
        }
    }
    Ok(cleanup)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct AttachmentStageReference {
    schema: u32,
    pub chat_identity: String,
    pub transaction_id: String,
    pub leaf: String,
    pub bytes: u64,
    sha256: [u8; 32],
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DurableDraftPicture {
    pub mark: char,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_chat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<AttachmentStageReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget: Option<WidgetSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<DraftChatLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wishlist: Option<DraftWishlistReference>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DurableProvisionalCreation {
    pub number: u64,
    pub agent: ChatAgent,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DurableEditorDraft {
    pub text: String,
    pub caret: usize,
    pub anchor: usize,
    pub pictures: Vec<DurableDraftPicture>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<AttachmentStageReference>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurableChatDraft {
    /// Retained personal input intent; the claims store owns hunt authority.
    pub personal_opening: bool,
    pub provisional: Option<DurableProvisionalCreation>,
    pub editor: DurableEditorDraft,
    pub pending_submit: Option<PendingSharedSubmission>,
}

impl std::ops::Deref for DurableChatDraft {
    type Target = DurableEditorDraft;
    fn deref(&self) -> &Self::Target {
        &self.editor
    }
}
impl std::ops::DerefMut for DurableChatDraft {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.editor
    }
}

// Preserve the flat v1/v2 private-chat representation. The reusable editor
// type has its own closed object in v3 shared/question records.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateDraftWire {
    #[serde(default)]
    personal_opening: bool,
    #[serde(default)]
    provisional: Option<DurableProvisionalCreation>,
    text: String,
    caret: usize,
    anchor: usize,
    pictures: Vec<DurableDraftPicture>,
    #[serde(default)]
    stages: Vec<AttachmentStageReference>,
    #[serde(default)]
    pending_submit: Option<PendingSharedSubmission>,
}
impl<'de> Deserialize<'de> for DurableChatDraft {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let wire = PrivateDraftWire::deserialize(d)?;
        Ok(Self {
            personal_opening: wire.personal_opening,
            provisional: wire.provisional,
            pending_submit: wire.pending_submit,
            editor: DurableEditorDraft {
                text: wire.text,
                caret: wire.caret,
                anchor: wire.anchor,
                pictures: wire.pictures,
                stages: wire.stages,
            },
        })
    }
}
impl Serialize for DurableChatDraft {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(None)?;
        if self.personal_opening {
            map.serialize_entry("personal_opening", &true)?;
        }
        if let Some(value) = &self.provisional {
            map.serialize_entry("provisional", value)?;
        }
        map.serialize_entry("text", &self.text)?;
        map.serialize_entry("caret", &self.caret)?;
        map.serialize_entry("anchor", &self.anchor)?;
        map.serialize_entry("pictures", &self.pictures)?;
        if !self.stages.is_empty() {
            map.serialize_entry("stages", &self.stages)?;
        }
        if let Some(value) = &self.pending_submit {
            map.serialize_entry("pending_submit", value)?;
        }
        map.end()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DurableQuestionAnswer {
    pub choice: Option<usize>,
    pub editor: DurableEditorDraft,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DurableQuestionDraft {
    pub recovery_id: String,
    pub chat: String,
    pub card: crate::questions::QuestionCard,
    pub agent: ChatAgent,
    pub page: usize,
    pub answers: Vec<DurableQuestionAnswer>,
    /// Content may be unconfirmed, but this flag carries no send authority.
    #[serde(default)]
    pub unconfirmed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DurableFrontendDraftFile {
    schema: u32,
    pub frontend: String,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_chat: Option<String>,
    pub chats: BTreeMap<String, DurableChatDraft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broadcast: Option<DurableEditorDraft>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub questions: BTreeMap<String, DurableQuestionDraft>,
}

impl DurableFrontendDraftFile {
    pub fn empty(frontend: &str) -> Self {
        Self {
            schema: FRONTEND_DRAFT_SCHEMA,
            frontend: frontend.to_owned(),
            revision: 0,
            active_chat: None,
            chats: BTreeMap::new(),
            broadcast: None,
            questions: BTreeMap::new(),
        }
    }

    pub fn include_provisional_creation(&mut self) {
        self.schema = self.schema.max(FRONTEND_DRAFT_V2_SCHEMA);
    }

    pub fn include_unsent_surfaces(&mut self) {
        self.schema = 3;
    }

    pub fn has_content(&self) -> bool {
        !self.chats.is_empty() || self.broadcast.is_some() || !self.questions.is_empty()
    }

    pub fn validate(&self, expected_frontend: &str) -> Result<()> {
        ensure!(
            matches!(
                self.schema,
                FRONTEND_DRAFT_SCHEMA | FRONTEND_DRAFT_V2_SCHEMA | 3
            ),
            "unsupported frontend-draft schema"
        );
        ensure!(
            self.frontend == expected_frontend,
            "frontend-draft identity mismatch"
        );
        ensure!(
            uuid::Uuid::try_parse(&self.frontend)
                .is_ok_and(|uuid| uuid.hyphenated().to_string() == self.frontend),
            "frontend-draft identity is not a canonical UUID"
        );
        if let Some(identity) = &self.active_chat {
            ensure!(
                is_chat_identity(identity),
                "frontend draft has an invalid active chat identity"
            );
        }
        for (identity, draft) in &self.chats {
            if let Some(provisional) = &draft.provisional {
                ensure!(
                    self.schema >= FRONTEND_DRAFT_V2_SCHEMA && provisional.number > 0,
                    "frontend draft has an invalid provisional creation"
                );
            }
            ensure!(
                is_chat_identity(identity),
                "frontend draft has an invalid chat identity"
            );
            ensure!(
                draft.text.is_char_boundary(draft.caret)
                    && draft.text.is_char_boundary(draft.anchor),
                "frontend draft has an invalid caret or selection"
            );
            if let Some(pending) = &draft.pending_submit {
                ensure!(
                    uuid::Uuid::try_parse(&pending.request_id)
                        .is_ok_and(|uuid| uuid.hyphenated().to_string() == pending.request_id),
                    "frontend draft pending submit has an invalid request ID"
                );
                ensure!(
                    pending.after_explicit_stop.as_ref().is_none_or(|id| {
                        uuid::Uuid::try_parse(id)
                            .is_ok_and(|uuid| uuid.hyphenated().to_string() == *id)
                    }),
                    "frontend draft pending submit has an invalid Stop marker"
                );
                if let Some(opening) = &pending.opening {
                    if let Some(root) = &opening.child_start {
                        ensure!(
                            uuid::Uuid::try_parse(root)
                                .is_ok_and(|uuid| uuid.hyphenated().to_string() == *root)
                                && crate::child_start_submission_id(root, opening.sent)
                                    == pending.request_id,
                            "frontend child opening has an invalid stable submission identity"
                        );
                    }
                    ensure!(
                        !opening.prepared.is_empty(),
                        "frontend draft pending opening has an invalid message count"
                    );
                    ensure!(
                        opening.starts >= 1 && opening.starts <= MAX_PREPARED_STARTS,
                        "frontend draft pending opening has an invalid copy count"
                    );
                    ensure!(
                        opening
                            .origin
                            .is_none_or(|origin| origin.is_mixed() == opening.mixed),
                        "frontend draft pending opening disagrees with its origin model"
                    );
                    ensure!(
                        opening
                            .also
                            .iter()
                            .all(|entry| entry.chats >= 1 && entry.chats <= MAX_PREPARED_STARTS)
                            && opening.fleet().total() <= MAX_PREPARED_FLEET_CHATS,
                        "frontend draft pending opening has an invalid fleet"
                    );
                    let outgoing = opening_messages(&opening.prepared, opening.mixed);
                    ensure!(
                        opening.sent < outgoing.len()
                            && outgoing.get(opening.sent) == Some(&pending.text),
                        "frontend draft pending opening does not match its submitted message"
                    );
                }
            }
            validate_durable_editor(identity, &draft.editor)?;
        }
        ensure!(
            self.schema == 3 || (self.broadcast.is_none() && self.questions.is_empty()),
            "complete editor recovery requires schema 3"
        );
        if let Some(editor) = &self.broadcast {
            validate_durable_editor("", editor)?;
        }
        for (key, question) in &self.questions {
            ensure!(
                is_chat_identity(&question.chat)
                    && uuid::Uuid::try_parse(&question.recovery_id)
                        .is_ok_and(|id| id.hyphenated().to_string() == question.recovery_id)
                    && key == &format!("{}:{}", question.chat, question.recovery_id),
                "invalid recovered question owner"
            );
            crate::questions::validate_recovered_question_card(&question.card)?;
            ensure!(
                question.page < question.answers.len()
                    && question.answers.len() == question.card.questions.len(),
                "invalid recovered question page"
            );
            for (answer, definition) in question.answers.iter().zip(&question.card.questions) {
                ensure!(
                    answer
                        .choice
                        .is_none_or(|choice| choice < definition.options.len()),
                    "invalid recovered question choice"
                );
                validate_durable_editor(&question.chat, &answer.editor)?;
            }
        }
        Ok(())
    }

    pub fn stage_references(&self) -> Vec<AttachmentStageReference> {
        self.chats
            .values()
            .map(|draft| &draft.editor)
            .chain(self.broadcast.iter())
            .chain(
                self.questions
                    .values()
                    .flat_map(|question| question.answers.iter().map(|answer| &answer.editor)),
            )
            .flat_map(|draft| {
                draft
                    .pictures
                    .iter()
                    .filter_map(|picture| picture.stage.clone())
                    .chain(draft.stages.iter().cloned())
            })
            .collect()
    }
}

fn validate_durable_editor(identity: &str, draft: &DurableEditorDraft) -> Result<()> {
    ensure!(
        draft.text.is_char_boundary(draft.caret) && draft.text.is_char_boundary(draft.anchor),
        "invalid editor selection"
    );
    let mut marks = BTreeSet::new();
    for picture in &draft.pictures {
        ensure!(
            is_picture_mark(picture.mark) && draft.text.contains(picture.mark),
            "frontend draft picture has no matching editor mark"
        );
        ensure!(
            marks.insert(picture.mark),
            "frontend draft repeats a picture mark"
        );
        let kinds = usize::from(picture.leaf.is_some())
            .saturating_add(usize::from(picture.widget.is_some()))
            .saturating_add(usize::from(picture.chat.is_some()))
            .saturating_add(usize::from(picture.wishlist.is_some()));
        ensure!(
                    kinds == 1,
                    "frontend draft rich item must be exactly one attachment, widget, chat link, or wishlist reference"
                );
        if let Some(widget) = &picture.widget {
            validate_widget_selection(widget)?;
            ensure!(
                picture.stage.is_none(),
                "widget draft item carries an attachment stage"
            );
        }
        if let Some(entry) = &picture.wishlist {
            ensure!(
                is_chat_identity(&entry.id),
                "frontend draft wishlist reference has an invalid entry identity"
            );
            ensure!(
                crate::chat_title_text(&entry.title) == entry.title,
                "frontend draft wishlist reference has an invalid title"
            );
            ensure!(
                !entry.context.is_empty()
                    && entry.context.len() <= crate::harness_wishlist::MAX_REFERENCE_CONTEXT_BYTES,
                "frontend draft wishlist reference exceeds its context limit"
            );
            ensure!(
                picture.stage.is_none(),
                "wishlist draft item carries an attachment stage"
            );
        }
        if let Some(chat) = &picture.chat {
            ensure!(
                is_chat_identity(&chat.identity),
                "frontend draft chat link has an invalid identity"
            );
            ensure!(
                crate::chat_title_text(&chat.title) == chat.title,
                "frontend draft chat link has an invalid title"
            );
            ensure!(
                picture.stage.is_none(),
                "chat-link draft item carries an attachment stage"
            );
        }
        if let Some(owner) = &picture.attachment_chat {
            ensure!(is_chat_identity(owner), "invalid editor attachment owner");
        }
        let picture_owner = picture.attachment_chat.as_deref().unwrap_or(identity);
        if let Some(leaf) = &picture.leaf {
            ensure!(
                !picture_owner.is_empty(),
                "shared editor attachment omitted its owner"
            );
            validate_attachment_leaf(leaf)?;
        }
        if let Some(reference) = &picture.stage {
            validate_attachment_stage_reference(reference)?;
            ensure!(
                reference.chat_identity == picture_owner
                    && picture.leaf.as_deref() == Some(reference.leaf.as_str()),
                "frontend draft attachment stage names another picture"
            );
        }
    }
    for reference in &draft.stages {
        validate_attachment_stage_reference(reference)?;
        ensure!(
            (identity.is_empty() || reference.chat_identity == identity),
            "frontend draft stage belongs to another chat"
        );
    }
    Ok(())
}

pub fn frontend_draft_path(store: &ChatStore, frontend: &str) -> Result<PathBuf> {
    ensure!(
        uuid::Uuid::try_parse(frontend).is_ok_and(|uuid| uuid.hyphenated().to_string() == frontend),
        "invalid frontend-draft identity"
    );
    Ok(store.directory.join(format!(
        "{FRONTEND_DRAFT_FILE_PREFIX}{frontend}{FRONTEND_DRAFT_FILE_SUFFIX}"
    )))
}

pub fn frontend_draft_v2_path(store: &ChatStore, frontend: &str) -> Result<PathBuf> {
    frontend_draft_path(store, frontend)?;
    Ok(store.directory.join(format!(
        "{FRONTEND_DRAFT_V2_FILE_PREFIX}{frontend}{FRONTEND_DRAFT_FILE_SUFFIX}"
    )))
}

pub fn frontend_draft_v3_path(store: &ChatStore, frontend: &str) -> Result<PathBuf> {
    frontend_draft_path(store, frontend)?;
    Ok(store
        .directory
        .join(format!(".frontend-drafts-v3-{frontend}.json")))
}

fn frontend_draft_read_path(store: &ChatStore, frontend: &str) -> Result<PathBuf> {
    let rich = frontend_draft_v3_path(store, frontend)?;
    match fs::symlink_metadata(&rich) {
        Ok(_) => return Ok(rich),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect complete frontend recovery"),
    }
    let modern = frontend_draft_v2_path(store, frontend)?;
    match fs::symlink_metadata(&modern) {
        Ok(_) => Ok(modern),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            frontend_draft_path(store, frontend)
        }
        Err(error) => Err(error).context("inspect modern frontend draft"),
    }
}

pub fn frontend_draft_lock_path(store: &ChatStore, frontend: &str) -> Result<PathBuf> {
    Ok(store.directory.join(format!(
        "{FRONTEND_DRAFT_FILE_PREFIX}{frontend}{FRONTEND_DRAFT_LOCK_SUFFIX}"
    )))
}

pub fn claim_frontend_draft_lock(
    store: &ChatStore,
    frontend: &str,
    purpose: CrossProcessLockPurpose,
) -> Result<HeldFlock> {
    let path = frontend_draft_lock_path(store, frontend)?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("open frontend-draft lock {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
        "frontend-draft lock is not an owned regular file"
    );
    let mut contention_reported = false;
    loop {
        match HeldFlock::acquire(file, LockMode::Exclusive, !contention_reported, purpose)
            .context("claim frontend-draft lock")?
        {
            Ok(lock) => {
                publish_lock_context(
                    lock.file(),
                    purpose,
                    LockMode::Exclusive,
                    LockProvenance::ExclusiveAcquisition,
                )
                .context("publish frontend-draft lock acquisition")?;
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

pub fn read_frontend_draft_file(
    store: &ChatStore,
    frontend: &str,
) -> Result<DurableFrontendDraftFile> {
    let path = frontend_draft_read_path(store, frontend)?;
    read_frontend_draft_at_path(&path, frontend)
}

fn read_frontend_draft_at_path(path: &Path, frontend: &str) -> Result<DurableFrontendDraftFile> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == unsafe { libc::geteuid() },
            "frontend-draft checkpoint is not an owned regular file"
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(DurableFrontendDraftFile::empty(frontend));
        }
        Err(error) => return Err(error).context("inspect frontend-draft checkpoint"),
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "frontend recovery is not an owned private regular file"
    );
    let checkpoint: DurableFrontendDraftFile = serde_json::from_reader(io::BufReader::new(file))
        .context("decode frontend-draft checkpoint")?;
    checkpoint.validate(frontend)?;
    Ok(checkpoint)
}

pub fn replace_frontend_draft_file(
    store: &ChatStore,
    expected_revision: u64,
    checkpoint: &DurableFrontendDraftFile,
) -> Result<()> {
    replace_frontend_draft_file_observed(store, expected_revision, checkpoint, |store| {
        store.ensure_sidecars_durable()
    })
}

fn replace_frontend_draft_file_observed(
    store: &ChatStore,
    expected_revision: u64,
    checkpoint: &DurableFrontendDraftFile,
    mut fence: impl FnMut(&ChatStore) -> Result<()>,
) -> Result<()> {
    checkpoint.validate(&checkpoint.frontend)?;
    let _lock = claim_frontend_draft_lock(
        store,
        &checkpoint.frontend,
        CrossProcessLockPurpose::FrontendDraftCheckpoint,
    )?;
    let current_path = frontend_draft_read_path(store, &checkpoint.frontend)?;
    let current = read_frontend_draft_at_path(&current_path, &checkpoint.frontend)?;
    ensure!(
        current.revision == expected_revision && checkpoint.revision == expected_revision + 1,
        "stale frontend-draft revision (expected {expected_revision}, found {})",
        current.revision
    );
    // Serialize changed non-provisional drafts against empty-chat deletion; unchanged drafts in
    // current are already visible to the deletion worker.
    let mut draft_lifecycles = Vec::new();
    let mut claimed_owners = BTreeSet::new();
    for (identity, _) in checkpoint.chats.iter().filter(|(identity, draft)| {
        draft.provisional.is_none() && current.chats.get(*identity) != Some(*draft)
    }) {
        let lifecycle = store
            .claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceFrontendDraft)?;
        draft_lifecycles.push(lifecycle);
        claimed_owners.insert(identity.clone());
    }
    let mut additional_owners = BTreeSet::new();
    for (key, question) in &checkpoint.questions {
        if current.questions.get(key) != Some(question) {
            additional_owners.insert(question.chat.clone());
        }
    }
    if checkpoint.broadcast != current.broadcast {
        if let Some(editor) = &checkpoint.broadcast {
            additional_owners.extend(
                editor
                    .stages
                    .iter()
                    .map(|stage| stage.chat_identity.clone()),
            );
            additional_owners.extend(
                editor
                    .pictures
                    .iter()
                    .filter_map(|picture| picture.attachment_chat.clone()),
            );
        }
    }
    for identity in additional_owners {
        if !claimed_owners.contains(&identity) {
            draft_lifecycles.push(store.claim_retained_chat_write(
                &identity,
                CrossProcessLockPurpose::WorkspaceFrontendDraft,
            )?);
        }
    }
    let path = if checkpoint.schema == 3 {
        frontend_draft_v3_path(store, &checkpoint.frontend)?
    } else if checkpoint.schema == FRONTEND_DRAFT_V2_SCHEMA {
        frontend_draft_v2_path(store, &checkpoint.frontend)?
    } else {
        frontend_draft_path(store, &checkpoint.frontend)?
    };
    // Validate the target path before overwriting during migration so an unreadable file is not
    // clobbered.
    if path != current_path {
        read_frontend_draft_at_path(&path, &checkpoint.frontend)?;
    }
    let mut obsolete_files = Vec::new();
    for (schema, obsolete) in [
        (3, frontend_draft_v3_path(store, &checkpoint.frontend)?),
        (2, frontend_draft_v2_path(store, &checkpoint.frontend)?),
    ] {
        if schema <= checkpoint.schema {
            continue;
        }
        match fs::symlink_metadata(&obsolete) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        read_frontend_draft_at_path(&obsolete, &checkpoint.frontend)?;
        obsolete_files.push(obsolete);
    }
    store.replace_content_json(&path, checkpoint)?;
    if !obsolete_files.is_empty() {
        // The lower file must be durable before a preferred higher file goes.
        fence(store)?;
        for obsolete in obsolete_files {
            store.remove_sidecar(&obsolete, "superseded frontend recovery version")?;
        }
        fence(store)?;
    }
    Ok(())
}

/// Retire an empty recovery projection after its frontend and hosted chats
/// are gone. Useful and unreadable records keep their separately owned UUID
/// and remain available to a later guardian under its kernel lease.
pub fn retire_frontend_draft(store: &ChatStore, frontend: &str) -> Result<()> {
    retire_frontend_draft_observed(store, frontend, |store| store.ensure_sidecars_durable())
}

pub fn retire_frontend_draft_observed(
    store: &ChatStore,
    frontend: &str,
    final_fence: impl FnOnce(&ChatStore) -> Result<()>,
) -> Result<()> {
    let path = frontend_draft_path(store, frontend)?;
    let useful = match read_frontend_draft_file(store, frontend) {
        Ok(saved) => saved.has_content(),
        Err(_) => return final_fence(store),
    };
    let wishlist_useful = match crate::harness_wishlist::read_wishlist_recovery(store, frontend) {
        Ok(saved) => saved.has_content(),
        Err(_) => return final_fence(store),
    };
    if useful || wishlist_useful {
        return final_fence(store);
    }
    let lock_path = frontend_draft_lock_path(store, frontend)?;
    let lock = claim_frontend_draft_lock(
        store,
        frontend,
        CrossProcessLockPurpose::FrontendDraftRetirement,
    )?;
    store.remove_sidecar(
        &frontend_draft_v3_path(store, frontend)?,
        "spent complete frontend draft",
    )?;
    store.remove_sidecar(
        &store
            .directory
            .join(format!(".wishlist-comment-drafts-v1-{frontend}.json")),
        "spent wishlist comment recovery",
    )?;
    store.remove_sidecar(
        &frontend_draft_v2_path(store, frontend)?,
        "spent modern frontend draft",
    )?;
    store.remove_sidecar(&path, "spent frontend draft")?;
    store.remove_sidecar(&lock_path, "spent frontend-draft lock")?;
    store.remove_sidecar(
        &store
            .directory
            .join(format!(".frontend-recovery-lease-{frontend}.lock")),
        "spent frontend recovery ownership lease",
    )?;
    drop(lock);
    // remove_sidecar defers directory fsync on failure; establish the final fence before this last
    // process exits.
    final_fence(store)
}

pub fn validate_attachment_stage_reference(reference: &AttachmentStageReference) -> Result<()> {
    ensure!(
        reference.schema == ATTACHMENT_STAGE_REFERENCE_SCHEMA,
        "attachment stage uses unsupported schema {}",
        reference.schema
    );
    ensure!(
        is_chat_identity(&reference.chat_identity),
        "attachment stage has an invalid chat identity"
    );
    ensure!(
        reference.transaction_id.len() == 32
            && reference
                .transaction_id
                .bytes()
                .all(|byte| { byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) }),
        "attachment stage has an invalid transaction identity"
    );
    validate_attachment_leaf(&reference.leaf)?;
    Ok(())
}

pub fn attachment_file_stage_path(
    public_directory: &Path,
    reference: &AttachmentStageReference,
) -> Result<PathBuf> {
    validate_attachment_stage_reference(reference)?;
    let identity = public_directory
        .file_name()
        .and_then(OsStr::to_str)
        .context("chat attachment directory has no UTF-8 identity")?;
    ensure!(
        identity == reference.chat_identity,
        "attachment stage belongs to a different chat"
    );
    let attachment_store = public_directory
        .parent()
        .context("chat attachment directory has no attachment store")?;
    let stages = attachment_bundle_stage_directory(attachment_store)?;
    Ok(stages.join(format!(
        "{ATTACHMENT_FILE_STAGE_PREFIX}{}-{}{ATTACHMENT_FILE_STAGE_SUFFIX}",
        reference.chat_identity, reference.transaction_id
    )))
}

/// Sanitizes dropped filename so source filesystem encoding/punctuation cannot form
/// attachment-store syntax; tx prefix prevents collisions while bounded suffix preserves extensions
/// for the agent.
pub fn dropped_attachment_leaf(
    original: &OsStr,
    dropped_unix_ms: u64,
    transaction_id: &str,
) -> Result<String> {
    ensure!(
        transaction_id.len() == 32
            && transaction_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "dropped attachment has an invalid transaction identity"
    );
    let prefix = format!("file-{dropped_unix_ms}-{transaction_id}-");
    let available = MAX_ATTACHMENT_BUNDLE_LEAF_BYTES
        .checked_sub(prefix.len())
        .context("dropped attachment prefix exceeds the filename limit")?;
    let mut safe = String::new();
    safe.try_reserve(available)
        .context("reserve dropped attachment filename")?;
    let mut replaced = false;
    for byte in original.as_bytes() {
        if safe.len() >= available {
            break;
        }
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'.' | b'_' | b'-') {
            safe.push(char::from(*byte));
            replaced = false;
        } else if !replaced {
            safe.push('_');
            replaced = true;
        }
    }
    if safe.is_empty() {
        safe.push_str("file");
    }
    let leaf = format!("{prefix}{safe}");
    validate_attachment_leaf(&leaf)?;
    Ok(leaf)
}

fn unchanged_regular_file(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    before.is_file()
        && after.is_file()
        && before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.len() == after.len()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
}

pub struct PreparedAttachment {
    reference: AttachmentStageReference,
    public_directory: PathBuf,
    stage_root: PathBuf,
    pub stage_path: PathBuf,
    pub stage_directory: File,
    pub payload: File,
    /// Taken by a cleanup the frontend thread defers, which holds it on.
    lock: Option<HeldFlock>,
    pub checkpoint_committed: bool,
    published: bool,
}

impl PreparedAttachment {
    pub fn stage(
        public_directory: &Path,
        kind: &ClipboardImageKind,
        bytes: &[u8],
        pasted_unix_ms: u64,
    ) -> Result<Self> {
        Self::stage_named(public_directory, kind, bytes, pasted_unix_ms, "paste")
    }

    pub fn stage_agent_picture(
        public_directory: &Path,
        bytes: &[u8],
        sent_unix_ms: u64,
    ) -> Result<Self> {
        Self::stage_named(
            public_directory,
            &CLIPBOARD_IMAGE_KINDS[0],
            bytes,
            sent_unix_ms,
            "agent-picture",
        )
    }

    /// Pins source fd before reading and rechecks regular-file snapshot afterwards so a file
    /// modified mid-drop is rejected rather than attached as a torn revision mix.
    pub fn stage_dropped_file(
        public_directory: &Path,
        source_path: &Path,
        dropped_unix_ms: u64,
    ) -> Result<Self> {
        let original_name = source_path
            .file_name()
            .context("dropped file has no filename")?;
        ensure!(
            !original_name.as_bytes().is_empty(),
            "dropped file has an empty filename"
        );
        let mut source = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(source_path)
            .context("open dropped file")?;
        let before = source.metadata().context("inspect dropped file")?;
        ensure!(before.is_file(), "only a regular file can be attached");
        let transaction_id = uuid::Uuid::new_v4().simple().to_string();
        let leaf = dropped_attachment_leaf(original_name, dropped_unix_ms, &transaction_id)?;
        let prepared = Self::stage_reader(public_directory, transaction_id, leaf, &mut source)?;
        let after = source.metadata().context("reinspect dropped file")?;
        ensure!(
            unchanged_regular_file(&before, &after) && prepared.reference.bytes == before.len(),
            "the dropped file changed while it was being attached"
        );
        Ok(prepared)
    }

    fn stage_named(
        public_directory: &Path,
        kind: &ClipboardImageKind,
        bytes: &[u8],
        recorded_unix_ms: u64,
        prefix: &str,
    ) -> Result<Self> {
        let transaction_id = uuid::Uuid::new_v4().simple().to_string();
        let leaf = format!(
            "{prefix}-{recorded_unix_ms}-{transaction_id}.{}",
            kind.extension
        );
        Self::stage_reader(
            public_directory,
            transaction_id,
            leaf,
            io::Cursor::new(bytes),
        )
    }

    fn stage_reader(
        public_directory: &Path,
        transaction_id: String,
        leaf: String,
        mut source: impl Read,
    ) -> Result<Self> {
        let chat_identity = public_directory
            .file_name()
            .and_then(OsStr::to_str)
            .context("chat attachment directory has no UTF-8 identity")?;
        ensure!(
            is_chat_identity(chat_identity),
            "invalid chat attachment identity"
        );
        require_owned_real_directory(public_directory, "chat attachment directory")?;
        let attachment_store = public_directory
            .parent()
            .context("chat attachment directory has no attachment store")?;
        require_owned_real_directory(attachment_store, "shared Mutator attachment store")?;
        let stage_root = attachment_bundle_stage_directory(attachment_store)?;
        validate_attachment_leaf(&leaf)?;
        ensure!(
            !public_directory.join(&leaf).exists(),
            "randomized attachment destination unexpectedly exists"
        );
        let stage_path = stage_root.join(format!(
            "{ATTACHMENT_FILE_STAGE_PREFIX}{chat_identity}-{transaction_id}{ATTACHMENT_FILE_STAGE_SUFFIX}"
        ));
        let janitor_lock = open_attachment_lock(
            &stage_root.join(ATTACHMENT_BUNDLE_JANITOR_LOCK_NAME),
            "attachment-bundle janitor lock",
        )?;
        let _janitor_lock = claim_attachment_lock(
            janitor_lock,
            false,
            CrossProcessLockPurpose::AttachmentFileCreation,
        )?;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(&stage_path)
            .with_context(|| format!("create attachment-file stage {}", stage_path.display()))?;
        let result = (|| -> Result<Self> {
            let stage_directory =
                open_pinned_workspace_directory(&stage_path, "private attachment-file stage")?;
            let pinned = pinned_directory_path(&stage_directory);
            let lock = claim_attachment_lock(
                open_attachment_lock(
                    &pinned.join(ATTACHMENT_BUNDLE_LOCK_NAME),
                    "attachment-file writer lock",
                )?,
                false,
                CrossProcessLockPurpose::AttachmentFileWriter,
            )?;
            let payload_path = pinned.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME);
            let mut payload = OpenOptions::new()
                .create_new(true)
                .write(true)
                .read(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&payload_path)
                .context("create staged attachment payload")?;
            let mut hasher = Sha256::new();
            let mut copied = 0_u64;
            let mut buffer = [0_u8; 64 * 1024];
            loop {
                let read = match source.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error).context("read attachment source"),
                };
                let next = copied
                    .checked_add(read as u64)
                    .context("attachment byte count overflowed")?;
                payload
                    .write_all(&buffer[..read])
                    .context("write staged attachment payload")?;
                hasher.update(&buffer[..read]);
                copied = next;
            }
            let reference = AttachmentStageReference {
                schema: ATTACHMENT_STAGE_REFERENCE_SCHEMA,
                chat_identity: chat_identity.to_owned(),
                transaction_id,
                leaf,
                bytes: copied,
                sha256: hasher.finalize().into(),
            };
            payload
                .sync_all()
                .context("sync staged attachment payload")?;
            let payload_metadata = payload.metadata()?;
            let payload_named = fs::symlink_metadata(&payload_path)?;
            ensure!(
                payload_metadata.is_file()
                    && payload_metadata.uid() == unsafe { libc::geteuid() }
                    && payload_metadata.nlink() == 1
                    && payload_metadata.len() == reference.bytes
                    && payload_named.is_file()
                    && !payload_named.file_type().is_symlink()
                    && payload_named.dev() == payload_metadata.dev()
                    && payload_named.ino() == payload_metadata.ino(),
                "staged attachment payload changed before it was sealed"
            );
            let encoded = serde_json::to_vec(&reference).context("encode attachment intent")?;
            ensure!(
                encoded.len() as u64 <= MAX_ATTACHMENT_STAGE_INTENT_BYTES,
                "attachment intent exceeds its byte limit"
            );
            let intent_path = pinned.join(ATTACHMENT_FILE_STAGE_INTENT_NAME);
            let mut intent = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&intent_path)
                .context("create staged attachment intent")?;
            intent
                .write_all(&encoded)
                .context("write staged attachment intent")?;
            intent.sync_all().context("sync staged attachment intent")?;
            stage_directory
                .sync_all()
                .context("sync complete attachment-file stage")?;
            sync_directory(&stage_root, "attachment-file staging store")?;
            Ok(Self {
                reference,
                public_directory: public_directory.to_path_buf(),
                stage_root: stage_root.clone(),
                stage_path: stage_path.clone(),
                stage_directory,
                payload,
                lock,
                checkpoint_committed: false,
                published: false,
            })
        })();
        if result.is_err() {
            let _ = remove_attachment_file_stage_path(&stage_path);
            let _ = sync_directory(&stage_root, "failed attachment-file creation cleanup");
        }
        result
    }

    pub fn reference(&self) -> &AttachmentStageReference {
        &self.reference
    }

    pub fn final_path(&self) -> PathBuf {
        self.public_directory.join(&self.reference.leaf)
    }

    /// Cross this boundary only after a durable draft checkpoint contains
    /// `reference()`. From this point an error must retain the stage for
    /// deterministic startup recovery rather than rolling it back.
    pub fn checkpoint_committed(&mut self) {
        self.checkpoint_committed = true;
    }

    /// Publish a picture before appending the transcript record that names it.
    /// A crash in between can leave only an unreferenced private file, while
    /// the opposite order could leave a durable message pointing at nothing.
    pub fn publish_before_transcript(self) -> Result<PathBuf> {
        self.publish_inner()
    }

    fn publish_inner(mut self) -> Result<PathBuf> {
        validate_prepared_attachment_stage(
            &self.stage_path,
            &self.stage_directory,
            &mut self.payload,
            &self.reference,
        )?;
        let destination_directory =
            open_pinned_workspace_directory(&self.public_directory, "chat attachment directory")?;
        hard_link_open_file_at(
            &self.payload,
            &destination_directory,
            OsStr::new(&self.reference.leaf),
        )
        .with_context(|| format!("publish attachment {}", self.final_path().display()))?;
        let destination = pinned_directory_path(&destination_directory).join(&self.reference.leaf);
        let linked = fs::symlink_metadata(&destination)?;
        let payload = self.payload.metadata()?;
        ensure!(
            linked.is_file()
                && !linked.file_type().is_symlink()
                && linked.dev() == payload.dev()
                && linked.ino() == payload.ino()
                && linked.len() == self.reference.bytes,
            "published attachment does not name the staged payload"
        );
        destination_directory
            .sync_all()
            .context("sync published chat attachment")?;
        let final_path = self.final_path();
        self.published = true;
        if let Err(error) = remove_attachment_file_stage(&self.stage_path, &self.stage_directory) {
            let _ = diagnostic_line(format!(
                "mutator_attachment_stage_retirement_deferred transaction={} reason={}\n",
                self.reference.transaction_id,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        } else if let Err(error) =
            sync_directory(&self.stage_root, "attachment-file stage retirement")
        {
            let _ = diagnostic_line(format!(
                "mutator_attachment_stage_sync_deferred transaction={} reason={}\n",
                self.reference.transaction_id,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        Ok(final_path)
    }
}

impl Drop for PreparedAttachment {
    fn drop(&mut self) {
        if self.published || self.checkpoint_committed {
            return;
        }
        if seeddesk_mutator_paint::on_frontend_thread() {
            // Keep both the pinned directory and its lease until cleanup has
            // run. The janitor remains recovery if duplicating a descriptor or
            // starting the cleanup worker fails, just as after a process exit.
            let Ok(directory) = self.stage_directory.try_clone() else {
                return;
            };
            let lock = self.lock.take();
            let path = self.stage_path.clone();
            let root = self.stage_root.clone();
            seeddesk_mutator_paint::defer_io_cleanup(move || {
                let _lock = lock;
                let _ = remove_attachment_file_stage(&path, &directory);
                let _ = sync_directory(&root, "uncommitted attachment-file cleanup");
            });
            return;
        }
        let _ = remove_attachment_file_stage(&self.stage_path, &self.stage_directory);
        let _ = sync_directory(&self.stage_root, "uncommitted attachment-file cleanup");
    }
}

pub fn validate_prepared_attachment_stage(
    stage_path: &Path,
    stage_directory: &File,
    payload: &mut File,
    reference: &AttachmentStageReference,
) -> Result<()> {
    validate_attachment_stage_reference(reference)?;
    let opened_directory = stage_directory.metadata()?;
    let named_directory = fs::symlink_metadata(stage_path)?;
    ensure!(
        opened_directory.is_dir()
            && opened_directory.uid() == unsafe { libc::geteuid() }
            && named_directory.is_dir()
            && !named_directory.file_type().is_symlink()
            && named_directory.dev() == opened_directory.dev()
            && named_directory.ino() == opened_directory.ino(),
        "attachment-file stage changed identity"
    );
    let pinned = pinned_directory_path(stage_directory);
    let intent_path = pinned.join(ATTACHMENT_FILE_STAGE_INTENT_NAME);
    let intent = read_bounded_owned_file(
        &intent_path,
        MAX_ATTACHMENT_STAGE_INTENT_BYTES,
        "attachment-file intent",
    )?;
    let stored: AttachmentStageReference =
        serde_json::from_slice(&intent).context("parse attachment-file intent")?;
    ensure!(
        &stored == reference,
        "attachment-file intent does not match the draft checkpoint"
    );
    let payload_metadata = payload.metadata()?;
    let payload_path = pinned.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME);
    let named_payload = fs::symlink_metadata(&payload_path)?;
    ensure!(
        payload_metadata.is_file()
            && payload_metadata.uid() == unsafe { libc::geteuid() }
            && (1..=2).contains(&payload_metadata.nlink())
            && payload_metadata.len() == reference.bytes
            && named_payload.is_file()
            && !named_payload.file_type().is_symlink()
            && named_payload.dev() == payload_metadata.dev()
            && named_payload.ino() == payload_metadata.ino(),
        "attachment-file payload changed identity"
    );
    payload.seek(io::SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let copied = io::copy(
        &mut Read::take(payload, reference.bytes.saturating_add(1)),
        &mut AttachmentDigestWriter(&mut hasher),
    )?;
    ensure!(
        copied == reference.bytes && <[u8; 32]>::from(hasher.finalize()) == reference.sha256,
        "attachment-file payload does not match its durable digest"
    );
    Ok(())
}

pub fn open_bounded_owned_file(path: &Path, maximum: u64, label: &str) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {label} {}", path.display()))?;
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    ensure!(
        opened.is_file()
            && opened.uid() == unsafe { libc::geteuid() }
            && opened.nlink() == 1
            && opened.len() <= maximum
            && named.is_file()
            && !named.file_type().is_symlink()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "{label} is not a bounded private owned regular file"
    );
    Ok(file)
}

pub fn encode_content_json(value: &impl Serialize) -> Result<Vec<u8>> {
    struct ContentBuffer(Vec<u8>);
    impl Write for ContentBuffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.try_reserve(bytes.len()).map_err(|_| io::Error::other("There is not enough memory to send this message. Your message is preserved; try again."))?;
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = ContentBuffer(Vec::new());
    serde_json::to_writer(&mut buffer, value).context("encode message")?;
    buffer.0.try_reserve(1).context(
        "There is not enough memory to finish this message. Your message is preserved; try again.",
    )?;
    buffer.0.push(b'\n');
    Ok(buffer.0)
}

/// Read user content incrementally, reserving every growth fallibly. The
/// caller owns this read on a worker; no content-size policy is imposed here.
pub fn read_content_bytes(mut source: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = match source.read(&mut buffer) {
            Ok(0) => return Ok(bytes),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        bytes.try_reserve(read).map_err(|_| {
            io::Error::other(
                "There is not enough memory to read this content. Your existing data is unchanged.",
            )
        })?;
        bytes.extend_from_slice(&buffer[..read]);
    }
}

pub fn read_owned_file(path: &Path, label: &str) -> Result<Vec<u8>> {
    let mut file = open_bounded_owned_file(path, u64::MAX, label)?;
    let opened = file.metadata()?;
    let bytes = read_content_bytes(&mut file).with_context(|| format!("read {label}"))?;
    let after = file.metadata()?;
    ensure!(
        bytes.len() as u64 == opened.len() && unchanged_regular_file(&opened, &after),
        "{label} changed while it was read"
    );
    Ok(bytes)
}

pub fn read_bounded_owned_file(path: &Path, maximum: u64, label: &str) -> Result<Vec<u8>> {
    let mut file = open_bounded_owned_file(path, maximum, label)?;
    let opened = file
        .metadata()
        .with_context(|| format!("reinspect {label}"))?;
    ensure!(opened.len() <= maximum, "{label} grew before it was read");
    let mut bytes = Vec::new();
    bytes
        .try_reserve(opened.len() as usize)
        .with_context(|| format!("reserve {label}"))?;
    Read::by_ref(&mut file)
        .take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == opened.len() && bytes.len() as u64 <= maximum,
        "{label} changed while it was read"
    );
    Ok(bytes)
}

pub fn remove_attachment_file_stage(stage_path: &Path, stage_directory: &File) -> Result<()> {
    let opened = stage_directory.metadata()?;
    let named = fs::symlink_metadata(stage_path)?;
    ensure!(
        opened.is_dir()
            && opened.uid() == unsafe { libc::geteuid() }
            && named.is_dir()
            && !named.file_type().is_symlink()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "attachment-file stage changed before cleanup"
    );
    let pinned = pinned_directory_path(stage_directory);
    for leaf in [
        ATTACHMENT_FILE_STAGE_INTENT_NAME,
        ATTACHMENT_FILE_STAGE_PAYLOAD_NAME,
        ATTACHMENT_BUNDLE_LOCK_NAME,
    ] {
        match fs::remove_file(pinned.join(leaf)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove attachment-file stage entry"),
        }
    }
    stage_directory.sync_all()?;
    fs::remove_dir(stage_path).context("remove attachment-file stage directory")
}

pub fn remove_attachment_file_stage_path(stage_path: &Path) -> Result<()> {
    let directory = open_pinned_workspace_directory(stage_path, "attachment-file stage")?;
    remove_attachment_file_stage(stage_path, &directory)
}

pub fn recover_prepared_attachment(
    public_directory: &Path,
    reference: &AttachmentStageReference,
) -> Result<PathBuf> {
    let stage_path = attachment_file_stage_path(public_directory, reference)?;
    if !stage_path
        .join(ATTACHMENT_FILE_STAGE_INTENT_NAME)
        .try_exists()?
    {
        // Older windows may already have published this checkpoint. Finish
        // only their retirement; an intact private stage stays private.
        return publish_prepared_attachment(public_directory, reference);
    }
    let stage_directory =
        open_pinned_workspace_directory(&stage_path, "recoverable attachment-file stage")?;
    let pinned = pinned_directory_path(&stage_directory);
    let _lock = claim_attachment_lock(
        open_existing_attachment_lock(
            &pinned.join(ATTACHMENT_BUNDLE_LOCK_NAME),
            "recoverable attachment-file lock",
        )?,
        true,
        CrossProcessLockPurpose::AttachmentFileRecovery,
    )?
    .context("attachment-file stage still has a live writer")?;
    let mut payload = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(pinned.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME))?;
    validate_prepared_attachment_stage(&stage_path, &stage_directory, &mut payload, reference)?;
    Ok(stage_path.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME))
}

/// Resolve a logical attachment path for the window without exposing the
/// private payload through the agent-readable attachment store.
pub fn draft_attachment_source(path: &Path) -> Result<PathBuf> {
    match staged_attachment_reference(path)? {
        Some(reference) => recover_prepared_attachment(
            path.parent().context("attachment has no chat directory")?,
            &reference,
        ),
        None => Ok(path.to_owned()),
    }
}

fn staged_attachment_reference(path: &Path) -> Result<Option<AttachmentStageReference>> {
    let Some(directory) = path.parent() else {
        return Ok(None);
    };
    let Some(store) = directory.parent() else {
        return Ok(None);
    };
    if store.file_name() != Some(OsStr::new(CHAT_ATTACHMENT_DIRECTORY_NAME)) {
        return Ok(None);
    }
    let Some(identity) = directory
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|id| is_chat_identity(id))
    else {
        return Ok(None);
    };
    let Some(leaf) = path.file_name().and_then(OsStr::to_str) else {
        return Ok(None);
    };
    validate_attachment_leaf(leaf)?;
    let Some(rest) = leaf
        .strip_prefix("paste-")
        .or_else(|| leaf.strip_prefix("file-"))
    else {
        return Ok(None);
    };
    let Some((stamp, rest)) = rest.split_once('-') else {
        return Ok(None);
    };
    if stamp.is_empty() || !stamp.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(None);
    }
    let Some(transaction) = rest.get(..32).filter(|id| is_chat_identity(id)) else {
        return Ok(None);
    };
    let stage = store
        .join(ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME)
        .join(format!(
            "{ATTACHMENT_FILE_STAGE_PREFIX}{identity}-{transaction}{ATTACHMENT_FILE_STAGE_SUFFIX}"
        ));
    let intent = stage.join(ATTACHMENT_FILE_STAGE_INTENT_NAME);
    let bytes = match read_bounded_owned_file(
        &intent,
        MAX_ATTACHMENT_STAGE_INTENT_BYTES,
        "attachment-file intent",
    ) {
        Ok(bytes) => bytes,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    let reference: AttachmentStageReference = serde_json::from_slice(&bytes)?;
    validate_attachment_stage_reference(&reference)?;
    ensure!(
        reference.chat_identity == identity
            && reference.transaction_id == transaction
            && reference.leaf == leaf,
        "private attachment intent does not name the requested attachment"
    );
    Ok(Some(reference))
}

/// Send is the publication boundary. Only paths named in the submitted
/// content are published; other drafts in the same chat remain private.
pub fn publish_draft_attachments_in_text(store: &ChatStore, text: &str) -> Result<()> {
    visit_message_attachment_paths(store, text, |path| {
        if let Some(reference) = staged_attachment_reference(&path)? {
            publish_prepared_attachment(
                path.parent().context("attachment has no owner")?,
                &reference,
            )?;
        }
        Ok(())
    })
}

fn visit_message_attachment_paths(
    store: &ChatStore,
    text: &str,
    mut visit: impl FnMut(PathBuf) -> Result<()>,
) -> Result<()> {
    let root = store
        .shared_state_directory
        .join(CHAT_ATTACHMENT_DIRECTORY_NAME);
    let prefix = format!("{}/", root.display());
    for (at, _) in text.match_indices(&prefix) {
        let rest = &text[at + prefix.len()..];
        let Some((identity, rest)) = rest.split_once('/') else {
            continue;
        };
        if !is_chat_identity(identity) {
            continue;
        }
        let end = rest
            .find(|character: char| !crate::attachment_leaf_character(character))
            .unwrap_or(rest.len());
        let leaf = &rest[..end];
        if leaf.is_empty() {
            continue;
        }
        visit(root.join(identity).join(leaf))?;
    }
    Ok(())
}

pub fn publish_prepared_attachment(
    public_directory: &Path,
    reference: &AttachmentStageReference,
) -> Result<PathBuf> {
    let stage_path = attachment_file_stage_path(public_directory, reference)?;
    let stage_directory =
        match open_pinned_workspace_directory(&stage_path, "recoverable attachment-file stage") {
            Ok(directory) => directory,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
            {
                return validate_published_attachment(public_directory, reference);
            }
            Err(error) => return Err(error),
        };
    let pinned = pinned_directory_path(&stage_directory);
    let _lock = claim_attachment_lock(
        open_existing_attachment_lock(
            &pinned.join(ATTACHMENT_BUNDLE_LOCK_NAME),
            "recoverable attachment-file lock",
        )?,
        true,
        CrossProcessLockPurpose::AttachmentFileRecovery,
    )?
    .context("attachment-file stage still has a live writer")?;
    match fs::symlink_metadata(pinned.join(ATTACHMENT_FILE_STAGE_INTENT_NAME)) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Only locked retirement may accept a 2-link public inode; ordinary callers require
            // nlink == 1.
            let destination_directory =
                open_pinned_workspace_directory(public_directory, "chat attachment directory")?;
            let destination = pinned_directory_path(&destination_directory).join(&reference.leaf);
            let payload_path = pinned.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME);
            match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&payload_path)
            {
                Ok(mut payload) => {
                    validate_published_attachment_inode(
                        public_directory,
                        &destination,
                        &mut payload,
                        reference,
                        2,
                    )?;
                    let named = fs::symlink_metadata(&payload_path)?;
                    let opened = payload.metadata()?;
                    ensure!(
                        named.is_file()
                            && !named.file_type().is_symlink()
                            && named.dev() == opened.dev()
                            && named.ino() == opened.ino(),
                        "a surviving staged payload does not name the published attachment inode"
                    );
                    fs::remove_file(&payload_path).context("retire the staged attachment alias")?;
                    stage_directory.sync_all()?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    validate_published_attachment(public_directory, reference)?;
                }
                Err(error) => return Err(error).context("open partial staged attachment payload"),
            }
            let final_path = validate_published_attachment(public_directory, reference)?;
            remove_attachment_file_stage(&stage_path, &stage_directory)?;
            if let Some(root) = stage_path.parent() {
                sync_directory(root, "partial attachment-stage retirement")?;
            }
            return Ok(final_path);
        }
        Err(error) => return Err(error).context("inspect recoverable attachment intent"),
    }
    let mut payload = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(pinned.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME))
        .context("open recoverable attachment payload")?;
    validate_prepared_attachment_stage(&stage_path, &stage_directory, &mut payload, reference)?;
    let destination_directory =
        open_pinned_workspace_directory(public_directory, "chat attachment directory")?;
    let destination = pinned_directory_path(&destination_directory).join(&reference.leaf);
    match hard_link_open_file_at(
        &payload,
        &destination_directory,
        OsStr::new(&reference.leaf),
    ) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let linked = fs::symlink_metadata(&destination)?;
            let payload_metadata = payload.metadata()?;
            ensure!(
                linked.is_file()
                    && !linked.file_type().is_symlink()
                    && linked.dev() == payload_metadata.dev()
                    && linked.ino() == payload_metadata.ino(),
                "an attachment destination collision does not name its staged inode"
            );
        }
        Err(error) => return Err(error).context("recover published attachment"),
    }
    destination_directory
        .sync_all()
        .context("sync recovered chat attachment")?;
    let final_path = public_directory.join(&reference.leaf);
    if let Err(error) = remove_attachment_file_stage(&stage_path, &stage_directory) {
        let _ = diagnostic_line(format!(
            "mutator_attachment_stage_retirement_deferred transaction={} reason={}\n",
            reference.transaction_id,
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    } else if let Some(stage_root) = stage_path.parent() {
        let _ = sync_directory(stage_root, "recovered attachment-file stage retirement");
    }
    Ok(final_path)
}

pub fn validate_published_attachment(
    public_directory: &Path,
    reference: &AttachmentStageReference,
) -> Result<PathBuf> {
    let directory = open_pinned_workspace_directory(public_directory, "chat attachment directory")?;
    let path = pinned_directory_path(&directory).join(&reference.leaf);
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("open published attachment {}", reference.leaf))?;
    validate_published_attachment_inode(public_directory, &path, &mut file, reference, 1)?;
    directory
        .sync_all()
        .context("sync validated published attachment")?;
    Ok(public_directory.join(&reference.leaf))
}

fn validate_published_attachment_inode(
    public_directory: &Path,
    path: &Path,
    file: &mut File,
    reference: &AttachmentStageReference,
    links: u64,
) -> Result<()> {
    validate_attachment_stage_reference(reference)?;
    let identity = public_directory
        .file_name()
        .and_then(OsStr::to_str)
        .context("chat attachment directory has no UTF-8 identity")?;
    ensure!(
        identity == reference.chat_identity,
        "published attachment belongs to another chat"
    );
    file.seek(io::SeekFrom::Start(0))?;
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    ensure!(
        opened.is_file()
            && opened.uid() == unsafe { libc::geteuid() }
            && opened.nlink() == links
            && opened.len() == reference.bytes
            && named.is_file()
            && !named.file_type().is_symlink()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "published attachment has unsafe identity, ownership, or length"
    );
    let mut hasher = Sha256::new();
    let copied = io::copy(
        &mut Read::take(&mut *file, reference.bytes.saturating_add(1)),
        &mut AttachmentDigestWriter(&mut hasher),
    )?;
    ensure!(
        copied == reference.bytes && <[u8; 32]>::from(hasher.finalize()) == reference.sha256,
        "published attachment does not match its durable digest"
    );
    Ok(())
}

// sha2's output and I/O traits are independent in 0.11. Keep the bounded
// streaming copy so validating an attachment never allocates its full payload.
struct AttachmentDigestWriter<'a>(&'a mut Sha256);

impl Write for AttachmentDigestWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct LimitedAttachmentWriter<'a> {
    output: &'a mut File,
    maximum: u64,
    written: u64,
}

impl<'a> LimitedAttachmentWriter<'a> {
    fn new(output: &'a mut File, maximum: u64) -> Self {
        Self {
            output,
            maximum,
            written: 0,
        }
    }

    fn written(&self) -> u64 {
        self.written
    }
}

impl Write for LimitedAttachmentWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.written >= self.maximum && !bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "attachment exceeds its byte limit",
            ));
        }
        let room = self.maximum.saturating_sub(self.written) as usize;
        let admitted = bytes.len().min(room);
        let count = self.output.write(&bytes[..admitted])?;
        self.written = self.written.saturating_add(count as u64);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

pub fn rename_noreplace(source: &Path, destination: &Path, label: &str) -> Result<()> {
    let source_parent = source
        .parent()
        .with_context(|| format!("{label} source has no parent"))?;
    let destination_parent = destination
        .parent()
        .with_context(|| format!("{label} destination has no parent"))?;
    let source_directory =
        open_pinned_workspace_directory(source_parent, "rename source directory")?;
    let destination_directory =
        open_pinned_workspace_directory(destination_parent, "rename destination directory")?;
    let source_name = workspace_entry_name(
        source
            .file_name()
            .context("rename source has no filename")?,
        "rename source filename",
    )?;
    let destination_name = workspace_entry_name(
        destination
            .file_name()
            .context("rename destination has no filename")?,
        "rename destination filename",
    )?;
    let result = unsafe {
        libc::renameat2(
            source_directory.as_raw_fd(),
            source_name.as_ptr(),
            destination_directory.as_raw_fd(),
            destination_name.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("{label} {} to {}", source.display(), destination.display()));
    }
    Ok(())
}

/// Derived deterministically from chat identity across all windows so attachments added in one
/// window land where another window's agent reads.
pub fn chat_attachment_directory(shared_state_directory: &Path, identity: &str) -> Result<PathBuf> {
    if !is_chat_identity(identity) {
        bail!("{identity:?} does not name a chat");
    }
    let store = attachment_store_directory(shared_state_directory)?;
    let directory = create_or_verify_real_subdirectory(
        &store,
        Path::new(identity),
        "chat attachment directory",
    )?;
    require_owned_real_directory(&directory, "chat attachment directory")?;
    // Its name in the attachment store was fenced when it was created or
    // first seen by this process.
    restrict_directory_durably(&directory, 0o700, "chat attachment directory")?;
    Ok(directory)
}

/// Mounted whole and live read-only so agents reading other transcripts see attachments
/// immediately; `stages` is hidden under empty tmpfs so unsent drafts/writes stay invisible (mount
/// point must exist and is never removed).
pub fn agent_attachment_store(shared_state_directory: &Path) -> Result<(PathBuf, PathBuf)> {
    let store = attachment_store_directory(shared_state_directory)?;
    let stages = attachment_bundle_stage_directory(&store)?;
    Ok((store, stages))
}

/// Copy one chat's attachments into another chat's isolated attachment
/// directory and answer the two absolute directory names whose occurrences
/// in copied messages must be rewritten.
pub fn duplicate_chat_attachments(
    store: &ChatStore,
    source: &str,
    destination: &str,
) -> Result<(PathBuf, PathBuf, PublishedAttachmentBundle)> {
    let (source_directory, bundle) = prepare_chat_attachment_copy(store, source, destination)?;
    let destination_directory = bundle.public_path().to_path_buf();
    let published = bundle.publish()?;
    Ok((source_directory, destination_directory, published))
}

fn prepare_chat_attachment_copy(
    store: &ChatStore,
    source: &str,
    destination: &str,
) -> Result<(PathBuf, AttachmentBundle)> {
    let source_directory = store.attachment_directory(source)?;
    let source_pin =
        open_pinned_workspace_directory(&source_directory, "source chat attachment directory")?;
    let mut bundle = AttachmentBundle::create(&store.shared_state_directory, destination)?;
    for entry in read_pinned_workspace_directory(&source_pin, "source chat attachments")? {
        let entry = entry.context("list source chat attachments")?;
        let leaf = entry.file_name();
        if leaf == OsStr::new(MIXED_HISTORY_ATTACHMENT_NAME)
            || leaf == OsStr::new(ATTACHMENT_BUNDLE_LOCK_NAME)
        {
            continue;
        }
        let leaf = leaf
            .to_str()
            .context("source attachment filenames must be UTF-8")?;
        validate_attachment_leaf(leaf)?;
        let source_path = pinned_directory_path(&source_pin).join(leaf);
        let metadata = fs::symlink_metadata(&source_path)
            .with_context(|| format!("inspect source attachment {}", source_path.display()))?;
        ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1,
            "source chat attachment {} must be a singly-linked regular file owned by this user",
            source_path.display()
        );
        bundle.copy_owned_file(&source_path, leaf, u64::MAX, "source chat attachment")?;
    }
    Ok((source_directory, bundle))
}

/// Publishes destination attachments before the new chat's host starts so turn 1's sandbox sees
/// them; caller must hold the transaction until durable publication.
pub fn duplicate_chat_attachments_for_messages(
    store: &ChatStore,
    source: &str,
    destination: &str,
    messages: &[String],
) -> Result<(Vec<String>, PublishedAttachmentBundle)> {
    let (source_directory, mut bundle) = prepare_chat_attachment_copy(store, source, destination)?;
    let mut copied = BTreeSet::new();
    for message in messages {
        visit_message_attachment_paths(store, message, |path| {
            if path.parent() == Some(source_directory.as_path()) && copied.insert(path.clone()) {
                if let Some(reference) = staged_attachment_reference(&path)? {
                    let payload = recover_prepared_attachment(&source_directory, &reference)?;
                    bundle.copy_owned_file(
                        &payload,
                        &reference.leaf,
                        u64::MAX,
                        "opening draft attachment",
                    )?;
                }
            }
            Ok(())
        })?;
    }
    let destination_directory = bundle.public_path().to_path_buf();
    let bundle = bundle.publish()?;
    let source_text = source_directory.display().to_string();
    let destination_text = destination_directory.display().to_string();
    let messages = messages
        .iter()
        .map(|message| message.replace(&source_text, &destination_text))
        .collect();
    Ok((messages, bundle))
}

/// Hardlinks the append-only journal into this chat's attachment dir so long mixed chats pass the
/// durable prefix without copying or UI materialization (sandbox already scopes per chat).
pub fn ensure_mixed_history_attachment(store: &ChatStore, identity: &str) -> Result<PathBuf> {
    let source = store.log_path(identity);
    let attachments = store.attachment_directory(identity)?;
    let destination = attachments.join(MIXED_HISTORY_ATTACHMENT_NAME);
    let source_file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&source)
        .with_context(|| format!("open mixed-chat history {}", source.display()))?;
    let source_metadata = source_file
        .metadata()
        .with_context(|| format!("inspect mixed-chat history {}", source.display()))?;
    let source_named = fs::symlink_metadata(&source)
        .with_context(|| format!("reinspect mixed-chat history {}", source.display()))?;
    ensure!(
        source_metadata.is_file()
            && source_metadata.uid() == unsafe { libc::geteuid() }
            && source_named.is_file()
            && !source_named.file_type().is_symlink()
            && source_named.dev() == source_metadata.dev()
            && source_named.ino() == source_metadata.ino(),
        "mixed-chat history {} is not its exact owned regular file",
        source.display()
    );
    let attachment_directory =
        open_owned_real_directory(&attachments, "mixed-chat history attachment directory")?;
    let mut linked = false;
    match hard_link_open_file_at(
        &source_file,
        &attachment_directory,
        OsStr::new(MIXED_HISTORY_ATTACHMENT_NAME),
    ) {
        Ok(()) => linked = true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            // Inspect via the pinned dirfd to avoid TOCTOU if the directory is renamed after
            // EEXIST.
            let pinned_destination =
                pinned_directory_path(&attachment_directory).join(MIXED_HISTORY_ATTACHMENT_NAME);
            let existing = fs::symlink_metadata(&pinned_destination).with_context(|| {
                format!(
                    "inspect mixed-chat history attachment {}",
                    destination.display()
                )
            })?;
            ensure!(
                existing.is_file()
                    && !existing.file_type().is_symlink()
                    && existing.dev() == source_metadata.dev()
                    && existing.ino() == source_metadata.ino(),
                "mixed-chat history attachment {} does not name this chat's journal",
                destination.display()
            );
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "publish mixed-chat history attachment {}",
                    destination.display()
                )
            })
        }
    }
    if linked {
        // The provider may receive this path immediately. Fence the hard link
        // first so the prompt cannot survive a crash while its attachment
        // name disappears.
        attachment_directory
            .sync_all()
            .context("sync mixed-chat history attachment directory")?;
    }
    Ok(destination)
}

/// One kernel-owned recovery record. Authentication epochs never use this id.
pub struct FrontendRecoveryLease {
    pub identity: String,
    pub lease: HeldFlock,
}

pub fn try_claim_frontend_recovery(
    store: &ChatStore,
    identity: &str,
) -> Result<Option<FrontendRecoveryLease>> {
    frontend_draft_path(store, identity)?;
    let path = store
        .directory
        .join(format!(".frontend-recovery-lease-{identity}.lock"));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "recovery ownership lease is not private and regular"
    );
    match HeldFlock::acquire(
        file,
        LockMode::Exclusive,
        true,
        CrossProcessLockPurpose::FrontendRecoveryOwnership,
    )? {
        Ok(lease) => {
            // Recheck dev/ino after flock in case the retiring owner unlinked this lease before we
            // acquired it.
            if fs::symlink_metadata(&path).is_ok_and(|current| {
                current.dev() == metadata.dev() && current.ino() == metadata.ino()
            }) {
                Ok(Some(FrontendRecoveryLease {
                    identity: identity.to_owned(),
                    lease,
                }))
            } else {
                Ok(None)
            }
        }
        Err((_, LockAttempt::Contended)) => Ok(None),
        Err((_, other)) => bail!("could not claim frontend recovery: {other:?}"),
    }
}

/// Discover record identities without reading their unbounded editor bodies.
/// The guardian performs this once at launch; there is no periodic scanner.
pub fn available_frontend_recoveries(
    store: &ChatStore,
) -> Result<Vec<(std::time::SystemTime, String)>> {
    let mut identities: BTreeMap<String, std::time::SystemTime> = BTreeMap::new();
    for entry in fs::read_dir(&store.directory)? {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        let Some(identity) = name
            .to_str()
            .and_then(|name| {
                name.strip_prefix(FRONTEND_DRAFT_FILE_PREFIX)
                    .or_else(|| name.strip_prefix(FRONTEND_DRAFT_V2_FILE_PREFIX))
                    .or_else(|| name.strip_prefix(".frontend-drafts-v3-"))
                    .or_else(|| name.strip_prefix(".wishlist-comment-drafts-v1-"))
            })
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        if frontend_draft_path(store, identity).is_err() {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        identities
            .entry(identity.to_owned())
            .and_modify(|time| *time = (*time).max(modified))
            .or_insert(modified);
    }
    let mut records: Vec<_> = identities
        .into_iter()
        .map(|(identity, time)| (time, identity))
        .collect();
    records.sort_by(|a, b| b.cmp(a));
    Ok(records)
}

pub fn claim_available_frontend_recovery(store: &ChatStore) -> Result<FrontendRecoveryLease> {
    claim_frontend_recovery_candidates(
        store,
        available_frontend_recoveries(store).unwrap_or_default(),
    )
}

fn claim_frontend_recovery_candidates(
    store: &ChatStore,
    candidates: Vec<(std::time::SystemTime, String)>,
) -> Result<FrontendRecoveryLease> {
    for (_, identity) in candidates {
        let Ok(Some(lease)) = try_claim_frontend_recovery(store, &identity) else {
            continue;
        };
        // Recheck after acquiring the kernel lease: a retiring owner may have
        // consumed the record between enumeration and acquisition.
        let (Ok(saved), Ok(wishlist)) = (
            read_frontend_draft_file(store, &identity),
            crate::harness_wishlist::read_wishlist_recovery(store, &identity),
        ) else {
            continue;
        };
        if saved.has_content() || wishlist.has_content() {
            return Ok(lease);
        }
        retire_frontend_draft(store, &identity).ok();
    }
    let identity = uuid::Uuid::new_v4().hyphenated().to_string();
    try_claim_frontend_recovery(store, &identity)?.context("new recovery identity is already owned")
}

/// An explicit discard is permitted only while no guardian owns the record.
/// Its owner retires the lease only after removing the last record; claimers
/// recheck the inode after acquisition before they can use that identity.
pub fn discard_frontend_recovery(store: &ChatStore, identity: &str) -> Result<()> {
    let _lease = try_claim_frontend_recovery(store, identity)?.context(
        "These drafts belong to an open window. Close that window before discarding them.",
    )?;
    let _checkpoint_lock = claim_frontend_draft_lock(
        store,
        identity,
        CrossProcessLockPurpose::FrontendDraftRetirement,
    )?;
    for path in [
        frontend_draft_path(store, identity)?,
        frontend_draft_v2_path(store, identity)?,
        frontend_draft_v3_path(store, identity)?,
        store
            .directory
            .join(format!(".wishlist-comment-drafts-v1-{identity}.json")),
    ] {
        store.remove_sidecar(&path, "discarded frontend recovery")?;
    }
    store.remove_sidecar(
        &store
            .directory
            .join(format!(".frontend-recovery-lease-{identity}.lock")),
        "discarded frontend recovery ownership lease",
    )?;
    store.ensure_sidecars_durable()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PendingSharedSubmission {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_takeover: Option<String>,
    /// The explicit Stop this message follows. A later durable Stop cancels
    /// an older checkpoint instead of letting window recovery resend it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_explicit_stop: Option<String>,
    pub request_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening: Option<PendingSharedOpening>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingSharedOpening {
    /// The durable child-start obligation; ordinary prepared openings omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_start: Option<String>,
    pub prepared: Vec<String>,
    pub mixed: bool,
    pub sent: usize,
    /// The model which takes the chat this opening was written in. It is
    /// optional only so a frontend checkpoint written before prepared model
    /// retargeting continues to mean the same opening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ChatAgent>,
    /// Chats on the model of the chat the opening was written in, that chat
    /// included.
    pub starts: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<FleetEntry>,
}

impl PendingSharedOpening {
    pub fn fleet(&self) -> PreparedFleet {
        PreparedFleet {
            own: self.starts,
            also: self.also.clone(),
        }
    }
}

/// Pins validated fd read-only in bubblewrap (preventing TOCTOU swap/unlink) inside the
/// no-network/no-file tool sandbox via argv, with process-group kill on timeout or excess output.
pub fn video_thumbnail(path: &Path) -> Result<DrawnPicture> {
    video_thumbnail_with_timeout(path, VIDEO_THUMBNAIL_TIMEOUT)
}

pub fn video_thumbnail_with_timeout(path: &Path, timeout: Duration) -> Result<DrawnPicture> {
    let leaf = path
        .file_name()
        .and_then(OsStr::to_str)
        .context("the attached video has no UTF-8 filename")?;
    ensure!(
        is_video_attachment_leaf(leaf),
        "the attachment filename does not identify a supported video container"
    );
    let source = crate::attachments::draft_attachment_source(path)?;
    let file = open_bounded_owned_file(&source, u64::MAX, "transcript video")?;
    video_thumbnail_from_file(&file, timeout)
}

pub fn video_thumbnail_from_file(file: &File, timeout: Duration) -> Result<DrawnPicture> {
    let metadata = file.metadata().context("inspect attached video")?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() } && metadata.nlink() == 1,
        "the attached video is not a private regular file"
    );
    let slot = SlotRange::BOUND_FILES.slot(0)?;
    let sampled_width = PICTURE_MAX_WIDTH.saturating_mul(PICTURE_SAMPLE).max(1);
    let box_height = PICTURE_ROWS
        .saturating_mul(crate::input_line_height())
        .saturating_sub(PICTURE_INSET.saturating_mul(2));
    let sampled_height = box_height.saturating_mul(PICTURE_SAMPLE).max(1);
    let scale =
        format!("scale={sampled_width}:{sampled_height}:force_original_aspect_ratio=decrease");
    // The runner places the descriptors at their slots in bubblewrap, which
    // binds the video read-only for ffmpeg and installs the kernel wall; the
    // sandbox lives in bubblewrap's arguments, which the runner keeps.
    // Bubblewrap finds its child in /proc, so the runner gives it a /proc of
    // its own namespace.
    let wall = seeddesk_wait::kernel_wall::descriptor()
        .context("prepare the video decoder's kernel wall")?;
    let mut sandbox = seeddesk_tool_sandbox::ToolSandbox::new("/usr/bin/ffmpeg");
    let input = sandbox
        .placed_input(slot.number(), file, "video")
        .context("name the video for its decoder")?;
    sandbox
        .placed_kernel_wall(Slot::BWRAP_SECCOMP.number())
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .args(["-protocol_whitelist", "file,pipe"])
        .arg("-i")
        .arg(input)
        .args(["-map", "0:v:0", "-an", "-sn", "-dn", "-frames:v", "1"])
        .args(["-threads", "1", "-vf"])
        .arg(scale)
        .args(["-f", "image2pipe", "-c:v", "png", "pipe:1"]);
    let mut command = sandbox
        .command()
        .context("prepare the video decoder's sandbox")?;
    let output = bounded_command_output_with_own_proc(
        &mut command,
        "make a video attachment thumbnail",
        timeout,
        MAX_VIDEO_THUMBNAIL_PNG_BYTES,
        AuxiliaryDescriptors::opened(&[(file.as_fd(), slot), (wall.as_fd(), Slot::BWRAP_SECCOMP)]),
    )?;
    drop(wall);
    ensure!(
        !seeddesk_tool_sandbox::changed(output.status),
        "the attached video changed before its picture could be made"
    );
    ensure!(
        output.status.success(),
        "the video attachment has no drawable frame: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let png = &CLIPBOARD_IMAGE_KINDS[0];
    ensure!(
        output.stdout.starts_with(png.signature),
        "the video decoder did not produce a PNG"
    );
    picture_thumbnail(png, &output.stdout).context("draw the decoded video frame")
}

/// Scales into the exact same box as the draft message field so sent messages render identically to
/// drafts.
pub fn read_transcript_picture(path: &Path) -> Option<DrawnPicture> {
    let leaf = path.file_name()?.to_str()?;
    if is_video_attachment_leaf(leaf) {
        return video_thumbnail(path).ok();
    }
    let kind = CLIPBOARD_IMAGE_KINDS
        .iter()
        .find(|kind| leaf.ends_with(&format!(".{}", kind.extension)))?;
    let bytes = crate::attachments::draft_attachment_source(path)
        .and_then(|source| read_owned_file(&source, "transcript picture"))
        .inspect_err(|error| {
            let _ = diagnostic_line(format!(
                "mutator_transcript_picture_unavailable reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        })
        .ok()?;
    if !bytes.starts_with(kind.signature) {
        return None;
    }
    picture_thumbnail(kind, &bytes).ok()
}

/// Only still-image inlays reach this (videos stay unclickable); rechecks PNG form and signature so
/// a file swapped after render cannot hit decoder or clipboard under stale assumptions.
pub fn read_transcript_picture_file(path: &Path) -> Result<(&'static ClipboardImageKind, Vec<u8>)> {
    let leaf = path
        .file_name()
        .and_then(OsStr::to_str)
        .context("the attached picture has no file name")?;
    let kind = CLIPBOARD_IMAGE_KINDS
        .iter()
        .find(|kind| kind.mime_type == "image/png" && leaf.ends_with(".png"))
        .context("the attached item is not a drawable picture")?;
    let source = crate::attachments::draft_attachment_source(path)?;
    let bytes = read_owned_file(&source, "transcript picture")?;
    ensure!(
        bytes.starts_with(kind.signature),
        "the attached picture is no longer a PNG"
    );
    Ok((kind, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    fn quiet_attachment_store(chats: usize) -> (tempfile::TempDir, ChatStore) {
        let (temporary, store) = test_chat_store();
        let attachments = attachment_store_directory(&store.shared_state_directory).unwrap();
        attachment_bundle_stage_directory(&attachments).unwrap();
        for chat in 0..chats {
            fs::create_dir(attachments.join(format!("{chat:032x}"))).unwrap();
        }
        (temporary, store)
    }

    #[test]
    fn attachment_directories_are_fenced_once_per_process_not_once_per_call() {
        let (_temporary, store) = test_chat_store();
        let first = directory_syncs_on_this_thread();
        let attachments = attachment_store_directory(&store.shared_state_directory).unwrap();
        attachment_bundle_stage_directory(&attachments).unwrap();
        let chat =
            chat_attachment_directory(&store.shared_state_directory, &"4".repeat(32)).unwrap();
        assert!(
            directory_syncs_on_this_thread() > first,
            "creating the directories still makes their names and modes durable"
        );

        let steady = directory_syncs_on_this_thread();
        let mut state = AttachmentBundleJanitorState::default();
        for _ in 0..16 {
            attachment_store_directory(&store.shared_state_directory).unwrap();
            attachment_bundle_stage_directory(&attachments).unwrap();
            chat_attachment_directory(&store.shared_state_directory, &"4".repeat(32)).unwrap();
            let cleanup = cleanup_abandoned_attachment_bundles(&store, &mut state).unwrap();
            assert_eq!(cleanup.removed, 0);
        }
        assert_eq!(
            directory_syncs_on_this_thread(),
            steady,
            "verifying directories that did not change must not flush the drive"
        );

        // A mode that really changed is metadata worth a fence again.
        fs::set_permissions(&chat, fs::Permissions::from_mode(0o755)).unwrap();
        chat_attachment_directory(&store.shared_state_directory, &"4".repeat(32)).unwrap();
        assert_eq!(
            fs::metadata(&chat).unwrap().permissions().mode() & 0o7777,
            0o700
        );
        assert_eq!(directory_syncs_on_this_thread(), steady + 1);
    }

    #[test]
    fn a_janitor_pass_without_a_staging_store_creates_nothing() {
        let (_temporary, store) = test_chat_store();
        let before = directory_syncs_on_this_thread();
        let mut state = AttachmentBundleJanitorState::default();
        let cleanup = cleanup_abandoned_attachment_bundles(&store, &mut state).unwrap();
        assert_eq!(cleanup, AttachmentBundleCleanup::default());
        assert!(!store
            .shared_state_directory
            .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
            .exists());
        assert_eq!(directory_syncs_on_this_thread(), before);
    }

    #[test]
    fn opening_stores_while_the_attachment_janitor_runs_neither_restarts_nor_duplicates_it() {
        let (_temporary, store) =
            quiet_attachment_store(4 * MAX_ATTACHMENT_BUNDLE_JANITOR_SCANS_PER_PASS);
        let janitor = Arc::new(ProcessAttachmentJanitor::default());
        let mut background = Vec::new();
        continue_attachment_janitor_with(&store, &janitor, |_, work| {
            background.push(work);
            Ok(())
        });
        assert_eq!(background.len(), 1, "one pass cannot finish this store");
        assert!(attachment_janitor_is_running(&janitor));

        let other = store.clone();
        for _ in 0..16 {
            continue_attachment_janitor_with(&other, &janitor, |_, _| {
                panic!("a second janitor thread was started beside a running one")
            });
        }
        assert_eq!(janitor.threads_started.load(Ordering::Acquire), 1);
        assert_eq!(janitor.state.lock().unwrap().sweeps_started, 1);

        background.pop().unwrap()();
        assert!(!attachment_janitor_is_running(&janitor));
        let state = janitor.state.lock().unwrap();
        assert!(state.stages.is_none() && state.public.is_none() && !state.in_public);
        assert_eq!(
            state.sweeps_started, 1,
            "the running traversal was finished, never begun again"
        );
    }

    #[test]
    fn a_later_store_open_resumes_the_attachment_traversal_where_it_stopped() {
        let (_temporary, store) =
            quiet_attachment_store(4 * MAX_ATTACHMENT_BUNDLE_JANITOR_SCANS_PER_PASS);
        let janitor = Arc::new(ProcessAttachmentJanitor::default());
        // The background thread could not start, as it also stops at its
        // pass limit: the traversal is left part of the way through.
        continue_attachment_janitor_with(&store, &janitor, |_, _| {
            Err(io::Error::other("injected thread start failure"))
        });
        assert!(!attachment_janitor_is_running(&janitor));
        assert!(janitor.state.lock().unwrap().public.is_some());

        let mut background = Vec::new();
        continue_attachment_janitor_with(&store.clone(), &janitor, |_, work| {
            background.push(work);
            Ok(())
        });
        background.pop().unwrap()();
        let state = janitor.state.lock().unwrap();
        assert!(state.public.is_none() && !state.in_public);
        assert_eq!(state.sweeps_started, 1);
    }

    #[test]
    fn the_background_attachment_janitor_waits_out_another_holder_instead_of_giving_up() {
        use std::os::fd::AsFd;
        let (_temporary, store) =
            quiet_attachment_store(4 * MAX_ATTACHMENT_BUNDLE_JANITOR_SCANS_PER_PASS);
        // Another process's pass — or a paste staging its file — holding the
        // janitor lock for as long as this test says: every pass the
        // traversal makes meanwhile finds it busy.
        let stage_root = store
            .shared_state_directory
            .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
            .join(ATTACHMENT_BUNDLE_STAGE_DIRECTORY_NAME);
        let other_holder = claim_attachment_lock(
            open_attachment_lock(
                &stage_root.join(ATTACHMENT_BUNDLE_JANITOR_LOCK_NAME),
                "attachment-bundle janitor lock",
            )
            .unwrap(),
            true,
            CrossProcessLockPurpose::AttachmentBundleJanitor,
        )
        .unwrap()
        .expect("nothing else holds a fresh store's janitor");
        let janitor = Arc::new(ProcessAttachmentJanitor::default());
        let mut background = Vec::new();
        continue_attachment_janitor_with(&store, &janitor, |_, work| {
            background.push(work);
            Ok(())
        });
        assert_eq!(
            background.len(),
            1,
            "a busy janitor leaves the traversal to a thread"
        );

        // The other holder lets go only once the traversal is waiting for
        // it. Looking again at once instead spends every pass on refusals,
        // and the thread ends with the traversal unfinished before that.
        let awaited = ATTACHMENT_JANITOR_AWAITED.subscribe().unwrap();
        let traversal =
            seeddesk_wait::spawn(thread::Builder::new(), background.pop().unwrap()).unwrap();
        let deadline = test_deadline(Duration::from_secs(10));
        let first = seeddesk_wait::first_ready(
            &[
                (awaited.as_fd(), seeddesk_wait::Interest::Readable),
                (traversal.as_fd(), seeddesk_wait::Interest::Readable),
            ],
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
        )
        .unwrap();
        assert_eq!(
            first,
            Some(0),
            "the traversal never waited for the janitor lock another holder held"
        );
        drop(other_holder);
        traversal.join().unwrap();
        assert!(!attachment_janitor_is_running(&janitor));
        let state = janitor.state.lock().unwrap();
        assert!(
            state.stages.is_none() && state.public.is_none() && !state.in_public,
            "the traversal reached its end once the other holder let go"
        );
        assert_eq!(state.sweeps_started, 1);
    }

    #[test]
    fn attachment_bundles_are_invisible_until_one_complete_directory_publication() {
        let (_temporary, store) = test_chat_store();
        let identity = "31313131313131313131313131313131";
        let mut bundle = AttachmentBundle::create(&store.shared_state_directory, identity).unwrap();
        let final_file = bundle
            .write_with("one.log", 64, |output| {
                output.write_all(b"complete evidence")?;
                Ok(())
            })
            .unwrap();
        assert!(!bundle.public_path().exists());
        assert!(!final_file.exists());

        let published = bundle.publish().unwrap();
        assert_eq!(fs::read(&final_file).unwrap(), b"complete evidence");
        assert!(published
            .public_path
            .join(ATTACHMENT_BUNDLE_LOCK_NAME)
            .exists());
        published.commit().unwrap();
        assert!(!store
            .shared_state_directory
            .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
            .join(identity)
            .join(ATTACHMENT_BUNDLE_LOCK_NAME)
            .exists());
    }

    #[test]
    fn checkpointed_attachment_recovers_privately_until_send() {
        let (_temporary, store) = test_chat_store();
        let identity = "32323232323232323232323232323232";
        let directory = store.attachment_directory(identity).unwrap();
        let kind = test_png_kind();
        let bytes = b"\x89PNG\r\n\x1a\nrecover me";

        let uncommitted = PreparedAttachment::stage(&directory, &kind, bytes, 41).unwrap();
        let uncommitted_stage = uncommitted.stage_path.clone();
        assert!(!uncommitted.final_path().exists());
        drop(uncommitted);
        assert!(!uncommitted_stage.exists());

        let mut checkpointed = PreparedAttachment::stage(&directory, &kind, bytes, 42).unwrap();
        let reference = checkpointed.reference().clone();
        let final_path = checkpointed.final_path();
        checkpointed.checkpoint_committed();
        // This is the exact process-death state after the draft checkpoint
        // and before the public hard link: Drop deliberately retains it.
        drop(checkpointed);
        assert!(!final_path.exists());

        let recovered = recover_prepared_attachment(&directory, &reference).unwrap();
        assert_ne!(recovered, final_path);
        assert_eq!(fs::read(&recovered).unwrap(), bytes);
        assert!(!final_path.exists());
        assert_eq!(draft_attachment_source(&final_path).unwrap(), recovered);
        publish_draft_attachments_in_text(&store, &format!("look {}", final_path.display()))
            .unwrap();
        assert_eq!(fs::read(&final_path).unwrap(), bytes);
        assert!(!attachment_file_stage_path(&directory, &reference)
            .unwrap()
            .exists());
        publish_draft_attachments_in_text(&store, &format!("retry {}", final_path.display()))
            .unwrap();

        let mut published = PreparedAttachment::stage(&directory, &kind, bytes, 45).unwrap();
        let published_reference = published.reference().clone();
        published.checkpoint_committed();
        let published_path = published.publish_before_transcript().unwrap();
        // A crash can leave the old checkpoint stage token after ordinary
        // stage retirement. Digest validation makes that replay idempotent.
        assert_eq!(
            recover_prepared_attachment(&directory, &published_reference).unwrap(),
            published_path
        );
    }

    #[test]
    fn sending_selected_draft_files_preserves_other_drafts_and_retries_collisions() {
        let (temporary, store) = test_chat_store();
        let directory = store
            .attachment_directory("31313131313131313131313131313131")
            .unwrap();
        let mut paths = Vec::new();
        for (leaf, bytes) in [
            ("notes.txt", b"private text".as_slice()),
            ("clip.mp4", b"private video"),
            ("data.bin", b"private binary\0"),
        ] {
            let source = temporary.path().join(leaf);
            seeddesk_atomic_file::write(&source, bytes).unwrap();
            let mut prepared =
                PreparedAttachment::stage_dropped_file(&directory, &source, 57).unwrap();
            let path = prepared.final_path();
            prepared.checkpoint_committed();
            drop(prepared);
            assert!(!path.exists());
            assert_eq!(
                fs::read(draft_attachment_source(&path).unwrap()).unwrap(),
                bytes
            );
            paths.push((path, bytes));
        }
        let outside = temporary.path().join("outside");
        seeddesk_atomic_file::write(&outside, b"leave me alone").unwrap();
        std::os::unix::fs::symlink(&outside, &paths[0].0).unwrap();
        let text = format!("send {}", paths[0].0.display());
        assert!(publish_draft_attachments_in_text(&store, &text).is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"leave me alone");
        assert!(!paths[1].0.exists());
        fs::remove_file(&paths[0].0).unwrap();
        publish_draft_attachments_in_text(&store, &text).unwrap();
        publish_draft_attachments_in_text(&store, &text).unwrap();
        assert_eq!(fs::read(&paths[0].0).unwrap(), paths[0].1);
        assert!(!paths[1].0.exists() && !paths[2].0.exists());
        for (path, bytes) in &paths[1..] {
            publish_draft_attachments_in_text(&store, &format!("file {}", path.display())).unwrap();
            assert_eq!(&fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn opening_copies_include_referenced_private_bytes_without_publishing_the_source() {
        let (temporary, store) = test_chat_store();
        let source = "34343434343434343434343434343434";
        let destination = "35353535353535353535353535353535";
        let directory = store.attachment_directory(source).unwrap();
        let file = temporary.path().join("opening.txt");
        seeddesk_atomic_file::write(&file, b"opening attachment").unwrap();
        let mut prepared = PreparedAttachment::stage_dropped_file(&directory, &file, 59).unwrap();
        let path = prepared.final_path();
        prepared.checkpoint_committed();
        drop(prepared);
        let text = format!("Read {}", path.display());
        let (rewritten, bundle) =
            duplicate_chat_attachments_for_messages(&store, source, destination, &[text]).unwrap();
        let copied = store
            .attachment_directory(destination)
            .unwrap()
            .join(path.file_name().unwrap());
        assert_eq!(fs::read(&copied).unwrap(), b"opening attachment");
        assert!(rewritten[0].contains(copied.to_str().unwrap()));
        assert!(!path.exists());
        bundle.commit().unwrap();
    }

    #[test]
    fn attachment_retirement_recovers_only_the_locked_matching_inode() {
        for fault in [
            "none",
            "busy",
            "missing-lock",
            "foreign",
            "corrupt",
            "extra-link",
        ] {
            let (_temporary, store) = test_chat_store();
            let directory = store
                .attachment_directory("32323232323232323232323232323232")
                .unwrap();
            let mut prepared =
                PreparedAttachment::stage(&directory, &test_png_kind(), b"original", 52).unwrap();
            let reference = prepared.reference().clone();
            let stage = prepared.stage_path.clone();
            let pinned = pinned_directory_path(&prepared.stage_directory);
            fs::hard_link(
                pinned.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME),
                prepared.final_path(),
            )
            .unwrap();
            fs::remove_file(pinned.join(ATTACHMENT_FILE_STAGE_INTENT_NAME)).unwrap();
            prepared.checkpoint_committed();
            assert!(validate_published_attachment(&directory, &reference).is_err());
            if fault == "busy" {
                assert!(recover_prepared_attachment(&directory, &reference).is_err());
                drop(prepared);
                assert!(recover_prepared_attachment(&directory, &reference).is_ok());
                continue;
            }
            if fault == "missing-lock" {
                fs::remove_file(pinned.join(ATTACHMENT_BUNDLE_LOCK_NAME)).unwrap();
            }
            if fault == "foreign" {
                seeddesk_atomic_file::write(prepared.final_path(), b"original").unwrap();
            }
            if fault == "corrupt" {
                OpenOptions::new()
                    .write(true)
                    .open(prepared.final_path())
                    .unwrap()
                    .write_all(b"modified")
                    .unwrap();
            }
            if fault == "extra-link" {
                fs::hard_link(prepared.final_path(), directory.join("third-alias")).unwrap();
            }
            drop(prepared);
            let result = recover_prepared_attachment(&directory, &reference);
            if fault == "none" {
                assert_eq!(fs::read(result.unwrap()).unwrap(), b"original");
                assert!(!stage.exists());
                assert!(validate_published_attachment(&directory, &reference).is_ok());
            } else {
                assert!(result.is_err(), "{fault}");
                assert!(stage.exists());
            }
        }
    }

    #[test]
    fn a_dropped_regular_file_keeps_its_bytes_and_a_safe_recognizable_name() {
        let (temporary, store) = test_chat_store();
        let identity = "30303030303030303030303030303030";
        let source = temporary.path().join("notes (final) ü.txt");
        let bytes = b"arbitrary file bytes\0are not clipboard text";
        seeddesk_atomic_file::write(&source, bytes).unwrap();
        let directory = store.attachment_directory(identity).unwrap();

        let mut prepared = PreparedAttachment::stage_dropped_file(&directory, &source, 49).unwrap();
        assert!(prepared.reference().leaf.ends_with("-notes_final_.txt"));
        assert_eq!(prepared.reference().bytes, bytes.len() as u64);
        assert_eq!(
            fs::read(
                pinned_directory_path(&prepared.stage_directory)
                    .join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME)
            )
            .unwrap(),
            bytes
        );
        prepared.checkpoint_committed();
        let published = prepared.publish_before_transcript().unwrap();
        assert_eq!(fs::read(published).unwrap(), bytes);
        assert_eq!(
            fs::read(source).unwrap(),
            bytes,
            "Copy leaves the original in place"
        );
    }

    #[test]
    fn dropped_file_names_and_sources_stay_inside_the_attachment_contract() {
        let transaction = "0123456789abcdef0123456789abcdef";
        let long_name = vec![b'x'; 512];
        let leaf =
            dropped_attachment_leaf(OsStr::from_bytes(&long_name), u64::MAX, transaction).unwrap();
        assert_eq!(leaf.len(), MAX_ATTACHMENT_BUNDLE_LEAF_BYTES);
        validate_attachment_leaf(&leaf).unwrap();

        let (temporary, store) = test_chat_store();
        let identity = "40404040404040404040404040404040";
        let directory = store.attachment_directory(identity).unwrap();
        let source = temporary.path().join("source.bin");
        let oversized = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&source)
            .unwrap();
        let large_length = 64 * 1024 * 1024 + 1;
        oversized.set_len(large_length).unwrap();
        drop(oversized);
        let prepared = PreparedAttachment::stage_dropped_file(&directory, &source, 50).unwrap();
        assert_eq!(prepared.reference().bytes, large_length);
        let published = prepared.publish_before_transcript().unwrap();
        assert_eq!(fs::metadata(published).unwrap().len(), large_length);
        assert_eq!(fs::metadata(&source).unwrap().len(), large_length);

        fs::remove_file(&source).unwrap();
        seeddesk_atomic_file::write(temporary.path().join("target.bin"), b"target").unwrap();
        std::os::unix::fs::symlink(temporary.path().join("target.bin"), &source).unwrap();
        assert!(
            PreparedAttachment::stage_dropped_file(&directory, &source, 51).is_err(),
            "a symbolic-link item is not silently followed to another file"
        );
    }

    #[test]
    fn an_agent_picture_is_published_before_its_transcript_can_name_it() {
        let (_temporary, store) = test_chat_store();
        let identity = "39393939393939393939393939393939";
        let directory = store.attachment_directory(identity).unwrap();
        let prepared = PreparedAttachment::stage_agent_picture(&directory, SCREEN_PNG, 47).unwrap();
        let stage = prepared.stage_path.clone();
        assert!(prepared.reference().leaf.starts_with("agent-picture-47-"));
        assert!(prepared.reference().leaf.ends_with(".png"));
        assert!(!prepared.checkpoint_committed);

        let published = prepared.publish_before_transcript().unwrap();
        assert_eq!(fs::read(&published).unwrap(), SCREEN_PNG);
        assert!(!stage.exists());
    }

    #[test]
    fn prepared_attachment_recovery_refuses_tampered_payload_and_intent() {
        for tamper_intent in [false, true] {
            let (_temporary, store) = test_chat_store();
            let identity = if tamper_intent {
                "34343434343434343434343434343434"
            } else {
                "35353535353535353535353535353535"
            };
            let directory = store.attachment_directory(identity).unwrap();
            let mut prepared = PreparedAttachment::stage(
                &directory,
                &test_png_kind(),
                b"\x89PNG\r\n\x1a\noriginal",
                44,
            )
            .unwrap();
            let reference = prepared.reference().clone();
            let pinned = pinned_directory_path(&prepared.stage_directory);
            if tamper_intent {
                seeddesk_atomic_file::write(pinned.join(ATTACHMENT_FILE_STAGE_INTENT_NAME), b"{}")
                    .unwrap();
            } else {
                seeddesk_atomic_file::write(
                    pinned.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME),
                    b"same-size-bad-data",
                )
                .unwrap();
            }
            prepared.checkpoint_committed();
            drop(prepared);
            assert!(recover_prepared_attachment(&directory, &reference).is_err());
            assert!(!directory.join(&reference.leaf).exists());
        }
    }

    #[test]
    fn frontend_draft_active_chat_is_optional_and_strictly_validated() {
        let frontend = "550e8400-e29b-41d4-a716-446655440010";
        let without_selection = format!(
            r#"{{"schema":{FRONTEND_DRAFT_SCHEMA},"frontend":"{frontend}","revision":7,"chats":{{}}}}"#
        );
        let decoded: DurableFrontendDraftFile = serde_json::from_str(&without_selection).unwrap();
        assert_eq!(decoded.active_chat, None);
        decoded.validate(frontend).unwrap();

        let mut invalid = DurableFrontendDraftFile::empty(frontend);
        invalid.active_chat = Some("../not-a-chat".to_owned());
        assert!(invalid.validate(frontend).is_err());
    }

    #[test]
    fn frontend_draft_cas_separates_windows_and_refuses_stale_replacement() {
        let (_temporary, store) = test_chat_store();
        let first = "550e8400-e29b-41d4-a716-446655440001";
        let second = "550e8400-e29b-41d4-a716-446655440002";
        let mut first_checkpoint = DurableFrontendDraftFile::empty(first);
        first_checkpoint.revision = 1;
        let mut second_checkpoint = DurableFrontendDraftFile::empty(second);
        second_checkpoint.revision = 1;
        replace_frontend_draft_file(&store, 0, &first_checkpoint).unwrap();
        replace_frontend_draft_file(&store, 0, &second_checkpoint).unwrap();
        assert_eq!(
            read_frontend_draft_file(&store, first).unwrap().frontend,
            first
        );
        assert_eq!(
            read_frontend_draft_file(&store, second).unwrap().frontend,
            second
        );

        let mut stale = first_checkpoint.clone();
        stale.revision = 2;
        replace_frontend_draft_file(&store, 1, &stale).unwrap();
        assert!(replace_frontend_draft_file(&store, 1, &stale).is_err());
        assert_eq!(read_frontend_draft_file(&store, first).unwrap().revision, 2);
    }

    #[test]
    fn recovery_claim_skips_an_unreadable_newest_record_and_a_failed_claim() {
        let (_temporary, store) = test_chat_store();
        let good = "550e8400-e29b-41d4-a716-446655440061";
        let bad = "550e8400-e29b-41d4-a716-446655440062";
        let blocked = "550e8400-e29b-41d4-a716-446655440063";
        let mut saved = DurableFrontendDraftFile::empty(good);
        saved.revision = 1;
        saved.include_unsent_surfaces();
        saved.broadcast = Some(DurableEditorDraft {
            text: "recover this message".to_owned(),
            caret: 20,
            anchor: 20,
            pictures: Vec::new(),
            stages: Vec::new(),
        });
        replace_frontend_draft_file(&store, 0, &saved).unwrap();
        let bad_path = frontend_draft_v3_path(&store, bad).unwrap();
        let bytes = br#"{"schema":99}"#;
        seeddesk_atomic_file::write(&bad_path, bytes).unwrap();
        fs::File::open(&bad_path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(4_000_000_000),
            ))
            .unwrap();
        let owned = claim_available_frontend_recovery(&store).unwrap();
        assert_eq!(owned.identity, good);
        assert_eq!(fs::read(&bad_path).unwrap(), bytes);
        drop(owned);
        fs::create_dir(
            store
                .directory
                .join(format!(".frontend-recovery-lease-{blocked}.lock")),
        )
        .unwrap();
        let owned = claim_frontend_recovery_candidates(
            &store,
            vec![
                (std::time::UNIX_EPOCH, blocked.to_owned()),
                (std::time::UNIX_EPOCH, good.to_owned()),
            ],
        )
        .unwrap();
        assert_eq!(owned.identity, good);
    }

    #[test]
    fn a_record_retired_between_enumeration_and_claim_yields_a_fresh_identity() {
        let (_temporary, store) = test_chat_store();
        let vanished = "550e8400-e29b-41d4-a716-446655440064";
        let path = frontend_draft_v3_path(&store, vanished).unwrap();
        seeddesk_atomic_file::write(&path, b"unreadable record").unwrap();
        let listed = available_frontend_recoveries(&store).unwrap();
        fs::remove_file(&path).unwrap();
        let fresh = claim_frontend_recovery_candidates(&store, listed).unwrap();
        assert_ne!(fresh.identity, vanished);
        assert!(!store
            .directory
            .join(format!(".frontend-recovery-lease-{vanished}.lock"))
            .exists());
    }

    #[test]
    fn recovery_downgrade_fences_the_lower_record_before_retiring_the_higher_one() {
        let (_temporary, store) = test_chat_store();
        let identity = "550e8400-e29b-41d4-a716-446655440065";
        let mut ordinary = DurableFrontendDraftFile::empty(identity);
        ordinary.revision = 1;
        replace_frontend_draft_file(&store, 0, &ordinary).unwrap();
        let mut provisional = ordinary.clone();
        provisional.revision = 2;
        provisional.include_provisional_creation();
        let mut draft = durable_test_draft("provisional work", 16, 16);
        draft.provisional = Some(DurableProvisionalCreation {
            number: 1,
            agent: crate::ChatAgent::Mixed,
        });
        provisional.chats.insert("a".repeat(32), draft);
        replace_frontend_draft_file(&store, 1, &provisional).unwrap();
        let mut complete = provisional.clone();
        complete.revision = 3;
        complete.include_unsent_surfaces();
        complete.broadcast = Some(DurableEditorDraft {
            text: "shared".to_owned(),
            caret: 6,
            anchor: 6,
            pictures: Vec::new(),
            stages: Vec::new(),
        });
        replace_frontend_draft_file(&store, 2, &complete).unwrap();
        provisional.revision = 4;
        let v3 = frontend_draft_v3_path(&store, identity).unwrap();
        let v2 = frontend_draft_v2_path(&store, identity).unwrap();
        assert!(
            replace_frontend_draft_file_observed(&store, 3, &provisional, |_| {
                assert!(v3.exists());
                assert_eq!(
                    read_frontend_draft_at_path(&v2, identity).unwrap(),
                    provisional
                );
                bail!("injected lower-version directory fence failure")
            })
            .is_err()
        );
        assert_eq!(
            read_frontend_draft_file(&store, identity).unwrap(),
            complete
        );
        replace_frontend_draft_file(&store, 3, &provisional).unwrap();
        assert!(!v3.exists());
        assert_eq!(
            read_frontend_draft_file(&store, identity).unwrap(),
            provisional
        );
        ordinary.revision = 5;
        replace_frontend_draft_file(&store, 4, &ordinary).unwrap();
        assert!(!v2.exists());
        assert_eq!(
            read_frontend_draft_file(&store, identity).unwrap(),
            ordinary
        );
        assert!(frontend_draft_path(&store, identity).unwrap().exists());
    }

    #[test]
    fn same_schema_frontend_checkpoint_syncs_the_directory_once() {
        let (_temporary, store) = test_chat_store();
        let identity = "550e8400-e29b-41d4-a716-446655440070";
        let mut checkpoint = DurableFrontendDraftFile::empty(identity);
        checkpoint.revision = 1;
        replace_frontend_draft_file(&store, 0, &checkpoint).unwrap();
        let before = directory_syncs_on_this_thread();
        checkpoint.revision = 2;
        replace_frontend_draft_file(&store, 1, &checkpoint).unwrap();
        assert_eq!(directory_syncs_on_this_thread() - before, 1);
    }

    #[test]
    fn recovery_downgrade_never_overwrites_an_unreadable_lower_namespace() {
        let (_temporary, store) = test_chat_store();
        let identity = "550e8400-e29b-41d4-a716-446655440066";
        let mut rich = DurableFrontendDraftFile::empty(identity);
        rich.revision = 1;
        rich.include_unsent_surfaces();
        replace_frontend_draft_file(&store, 0, &rich).unwrap();
        let lower = frontend_draft_path(&store, identity).unwrap();
        seeddesk_atomic_file::write(&lower, b"keep unreadable bytes").unwrap();
        let mut desired = DurableFrontendDraftFile::empty(identity);
        desired.revision = 2;
        assert!(replace_frontend_draft_file(&store, 1, &desired).is_err());
        assert_eq!(fs::read(lower).unwrap(), b"keep unreadable bytes");
        assert_eq!(read_frontend_draft_file(&store, identity).unwrap(), rich);
    }

    #[test]
    fn clean_guardian_retirement_removes_empty_records_and_keeps_reachable_unsent_work() {
        let (_temporary, store) = test_chat_store();
        for frontend in [
            "550e8400-e29b-41d4-a716-446655440007",
            "550e8400-e29b-41d4-a716-446655440008",
            "550e8400-e29b-41d4-a716-446655440009",
        ] {
            let mut empty = DurableFrontendDraftFile::empty(frontend);
            empty.revision = 1;
            replace_frontend_draft_file(&store, 0, &empty).unwrap();
            assert!(frontend_draft_path(&store, frontend).unwrap().exists());
            assert!(frontend_draft_lock_path(&store, frontend).unwrap().exists());
            let owner = try_claim_frontend_recovery(&store, frontend)
                .unwrap()
                .unwrap();
            let lease_path = store
                .directory
                .join(format!(".frontend-recovery-lease-{frontend}.lock"));
            assert!(lease_path.exists());
            retire_frontend_draft(&store, frontend).unwrap();
            assert!(!frontend_draft_path(&store, frontend).unwrap().exists());
            assert!(!frontend_draft_lock_path(&store, frontend).unwrap().exists());
            assert!(!lease_path.exists());
            drop(owner);
        }

        let frontend = "550e8400-e29b-41d4-a716-44665544000a";
        let identity = "49494949494949494949494949494949";
        let mut retained = DurableFrontendDraftFile::empty(frontend);
        retained.revision = 1;
        retained.chats.insert(
            identity.to_owned(),
            durable_test_draft("unsent work", 11, 11),
        );
        replace_frontend_draft_file(&store, 0, &retained).unwrap();
        retire_frontend_draft(&store, frontend).unwrap();
        assert_eq!(
            read_frontend_draft_file(&store, frontend).unwrap(),
            retained
        );
        let claimed = claim_available_frontend_recovery(&store).unwrap();
        assert_eq!(claimed.identity, frontend);
        assert!(try_claim_frontend_recovery(&store, frontend)
            .unwrap()
            .is_none());
    }

    /// A stage's writer lock is held only by a live writer: its holder
    /// unlocks it on letting go, so a copy a concurrently forked child still
    /// carries until its exec never reads as a writer that is really there.
    #[test]
    fn a_released_attachment_lock_is_claimable_at_once_while_a_fork_holds_it() {
        // What the kernel answers about a released lock, with no holder
        // injected in its way.
        seeddesk_core::lock_diagnostics::contention::with_seed(
            None,
            released_lock_is_claimable_at_once,
        );
    }

    fn released_lock_is_claimable_at_once() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join(ATTACHMENT_BUNDLE_LOCK_NAME);
        let purpose = CrossProcessLockPurpose::AttachmentBundleStageCleanup;
        let open_claimant =
            || open_existing_attachment_lock(&path, "attachment-bundle writer lock").unwrap();
        let held = claim_attachment_lock(
            open_attachment_lock(&path, "attachment-bundle writer lock").unwrap(),
            true,
            purpose,
        )
        .unwrap()
        .unwrap();
        assert!(
            claim_attachment_lock(open_claimant(), true, purpose)
                .unwrap()
                .is_none(),
            "a held writer lock is a live writer"
        );
        let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
        drop(held);
        assert!(
            claim_attachment_lock(open_claimant(), true, purpose)
                .unwrap()
                .is_some(),
            "a released writer lock stayed held by a fork's copy"
        );
    }

    #[test]
    fn attachment_bundle_janitor_removes_only_uncommitted_public_bundles() {
        let (_temporary, store) = test_chat_store();
        let orphan = "37373737373737373737373737373737";
        let mut bundle = AttachmentBundle::create(&store.shared_state_directory, orphan).unwrap();
        bundle
            .write_with("packet.log", 64, |output| {
                output.write_all(b"complete but unreferenced")?;
                Ok(())
            })
            .unwrap();
        let public = bundle.public_path().to_path_buf();
        drop(bundle.publish().unwrap());
        // Bounded by wall clock as well as by entry counts, so a loaded host
        // can end several passes before one reaches this bundle. Drive the
        // janitor to the observable outcome, as the sibling test above does.
        let mut state = AttachmentBundleJanitorState::default();
        let deadline = test_deadline(Duration::from_secs(10));
        while public.exists() {
            cleanup_abandoned_attachment_bundles(&store, &mut state).unwrap();
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the janitor never removed the uncommitted public bundle"
            );
        }

        let retained = "38383838383838383838383838383838";
        let mut bundle = AttachmentBundle::create(&store.shared_state_directory, retained).unwrap();
        bundle
            .write_with("packet.log", 64, |output| {
                output.write_all(b"referenced")?;
                Ok(())
            })
            .unwrap();
        let retained_public = bundle.public_path().to_path_buf();
        drop(bundle.publish().unwrap());
        let recorder = store
            .create_recorder(&test_created_record(retained, 1))
            .unwrap();
        drop(recorder);
        state = AttachmentBundleJanitorState::default();
        let deadline = test_deadline(Duration::from_secs(10));
        while retained_public.join(ATTACHMENT_BUNDLE_LOCK_NAME).exists() {
            cleanup_abandoned_attachment_bundles(&store, &mut state).unwrap();
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the janitor never retired the committed bundle's stale lock"
            );
        }
        assert!(retained_public.join("packet.log").exists());
    }

    #[test]
    fn attachment_duplication_streams_large_files_and_has_no_file_count_cap() {
        let (_temporary, store) = test_chat_store();
        let source = "abababababababababababababababab";
        let destination = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
        let directory = store.attachment_directory(source).unwrap();
        for index in 0..321 {
            seeddesk_atomic_file::write(directory.join(format!("paste-{index}.png")), b"x")
                .unwrap();
        }
        let large = directory.join("file-322-large.bin");
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&large)
            .unwrap();
        let length = 64 * 1024 * 1024 + 1;
        file.set_len(length).unwrap();
        drop(file);
        let (_, copied, bundle) = duplicate_chat_attachments(&store, source, destination).unwrap();
        bundle.commit().unwrap();
        assert_eq!(
            fs::metadata(copied.join("file-322-large.bin"))
                .unwrap()
                .len(),
            length
        );
        assert_eq!(fs::metadata(large).unwrap().len(), length);
        for index in 0..321 {
            assert_eq!(
                fs::read(copied.join(format!("paste-{index}.png"))).unwrap(),
                b"x"
            );
        }
    }

    #[test]
    fn failed_attachment_duplication_removes_every_partial_destination() {
        let (_temporary, store) = test_chat_store();
        let source = "abababababababababababababababab";
        let destination = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
        let source_directory = store.attachment_directory(source).unwrap();
        seeddesk_atomic_file::write(source_directory.join("paste-valid.png"), b"x").unwrap();
        std::os::unix::fs::symlink(
            "paste-valid.png",
            source_directory.join("paste-foreign.png"),
        )
        .unwrap();
        let destination_directory = store
            .shared_state_directory
            .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
            .join(destination);
        assert!(duplicate_chat_attachments(&store, source, destination).is_err());
        assert!(
            !destination_directory.exists(),
            "a failed duplicate leaves no partial attachment transaction"
        );
    }

    #[test]
    fn every_fanout_chat_gets_rehomed_independent_copies_of_all_attachments() {
        let (_temporary, store) = test_chat_store();
        let source = "11111111111111111111111111111111";
        let first = "22222222222222222222222222222222";
        let second = "33333333333333333333333333333333";
        let source_directory = store.attachment_directory(source).unwrap();
        let picture = source_directory.join("paste-7.png");
        let document = source_directory.join("file-8-notes.txt");
        seeddesk_atomic_file::write(&picture, b"picture bytes").unwrap();
        seeddesk_atomic_file::write(&document, b"document bytes").unwrap();
        let opening = vec![
            format!("Inspect {} and {}.", picture.display(), document.display()),
            format!("Use {} as the visual reference.", picture.display()),
        ];

        let (first_opening, first_bundle) =
            duplicate_chat_attachments_for_messages(&store, source, first, &opening).unwrap();
        let (second_opening, second_bundle) =
            duplicate_chat_attachments_for_messages(&store, source, second, &opening).unwrap();
        first_bundle.commit().unwrap();
        second_bundle.commit().unwrap();

        let first_directory = store.attachment_directory(first).unwrap();
        let second_directory = store.attachment_directory(second).unwrap();
        let expected_opening = |directory: &Path| {
            opening
                .iter()
                .map(|message| {
                    message.replace(
                        &source_directory.display().to_string(),
                        &directory.display().to_string(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(first_opening, expected_opening(&first_directory));
        assert_eq!(second_opening, expected_opening(&second_directory));
        assert!(first_opening
            .iter()
            .chain(&second_opening)
            .all(|message| !message.contains(&source_directory.display().to_string())));

        for directory in [&first_directory, &second_directory] {
            assert_eq!(
                fs::read(directory.join("paste-7.png")).unwrap(),
                b"picture bytes"
            );
            assert_eq!(
                fs::read(directory.join("file-8-notes.txt")).unwrap(),
                b"document bytes"
            );
        }
        let picture_inodes = [&source_directory, &first_directory, &second_directory]
            .into_iter()
            .map(|directory| {
                let metadata = fs::metadata(directory.join("paste-7.png")).unwrap();
                (metadata.dev(), metadata.ino())
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(
            picture_inodes.len(),
            3,
            "every chat must own a distinct file rather than a shared inode"
        );

        seeddesk_atomic_file::write(first_directory.join("file-8-notes.txt"), b"changed child")
            .unwrap();
        assert_eq!(fs::read(&document).unwrap(), b"document bytes");
        assert_eq!(
            fs::read(second_directory.join("file-8-notes.txt")).unwrap(),
            b"document bytes"
        );
    }

    #[test]
    fn attachment_duplication_rejects_aliased_source_inodes() {
        let (_temporary, store) = test_chat_store();
        let source = "acacacacacacacacacacacacacacacac";
        let destination = "dededededededededededededededede";
        let source_directory = store.attachment_directory(source).unwrap();
        let picture = source_directory.join("paste.png");
        seeddesk_atomic_file::write(&picture, b"picture").unwrap();
        fs::hard_link(&picture, source_directory.join("outside-protocol-alias")).unwrap();
        assert!(duplicate_chat_attachments(&store, source, destination).is_err());
    }

    #[test]
    fn mixed_history_never_adopts_an_attachment_from_another_transcript() {
        let (_temporary, store) = test_chat_store();
        let identity = "20202020202020202020202020202020";
        let recorder = store
            .create_recorder(&test_created_record(identity, 20))
            .unwrap();
        drop(recorder);
        let attachments = store.attachment_directory(identity).unwrap();
        let destination = attachments.join(MIXED_HISTORY_ATTACHMENT_NAME);
        seeddesk_atomic_file::write(&destination, b"stale history from another inode").unwrap();

        let error = ensure_mixed_history_attachment(&store, identity)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("does not name this chat's journal"),
            "{error}"
        );
        assert_eq!(
            fs::read(destination).unwrap(),
            b"stale history from another inode"
        );
    }
}
