//! Durable complete-runtime output for the exact canonical commit.
//!
//! A canonical generation bundle intentionally contains only the desktop
//! worker and application payloads. An interactive acceptance guest also
//! needs the broker, controller, pinned X server, and black-box probes from
//! the same gate. This store retains every executable a gate handed over as
//! the complete runtime of the commit it accepted, an app-only landing's
//! included. Pristine Mutator chats copy the result as their inherited proof,
//! and `sudo make run-fast` installs it directly when the clean canonical
//! checkout still stands at exactly that commit, instead of rebuilding
//! unchanged artifacts. The repository's canonical-operation
//! lock still couples source, build output, launch, and landing, while this
//! immutable store has its own short reader/writer lock. A long canonical
//! operation therefore never prevents a new chat from copying the already
//! accepted baseline it started from, and publication or pruning can never
//! tear a copy in progress.
//!
//! The store is a commit-keyed snapshot of build output rather than a
//! signature over it, so it also holds runtimes that no gate ever judged:
//! `sudo make run-fast` and Mutator's **Restart SeedDesk** control both build
//! the complete runtime for a clean canonical commit nothing has built yet,
//! and keep it here so the next launch or restart installs it instead of
//! compiling it again. [`CanonicalBuildAcceptance`] is what keeps that honest:
//! every entry says which kind it is, and every reader that means "a gate
//! accepted this" treats a merely built entry as absent.
//!
//! A restart reads none of that. The installed restart worker is older than
//! the build it installs, so it knows this store only through the frozen
//! restart handoff, which stays in the root package (`src/restart_handoff.rs`):
//! where an entry lives, that it is a flat directory of regular files holding
//! `seeddeskctl`, and nothing about its receipt. Every kind of entry written
//! here has to keep satisfying that. The values and the presence rule this
//! module shares with the handoff are stated below, and the root package's
//! `src/restart_handoff_agreement.rs` holds them to the frozen file.
//!
//! That is also why every entry is one build. The kept `seeddeskctl` installs
//! the entry under its own build identity, a login under the receipt's
//! runtime revision, and `run-fast` under its kept merge manager's, and each
//! launch refuses an installation whose broker, controller or application
//! catalog answers with another. So every executable an entry keeps that
//! carries a build identity carries the same one, the receipt's runtime
//! revision, and retention refuses anything else rather than keep a build no
//! launch can install.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};

use crate::{
    build_identity::{stamped_build_id, stamped_build_id_of},
    desktop_protocol::{
        validate_repository_catalog, RepositoryCatalog, MAX_GENERATION_ARTIFACT_BYTES,
        MAX_PROTOCOL_MESSAGE_BYTES,
    },
    lock_diagnostics::{
        acquire_flock, clear_lock_provenance_at, publish_lock_context, publish_lock_holder_at,
        read_lock_context_at, read_lock_provenance_at, CrossProcessLockPurpose, HeldFlock,
        LockAttempt, LockHolderSetEntry, LockMode, LockProvenance,
    },
    repository_apps::GateScope,
    system::owner_is_immutable_root,
};

/// Where the store lives is part of the frozen restart handoff: an installed
/// restart worker finds the build it restarts into here, so this can never move.
pub const CANONICAL_BUILD_STORE_RELATIVE: &str = "seeddesk/canonical-builds";
/// The one executable every kept build holds, the controller a restart runs.
pub const KEPT_BUILD_CONTROLLER: &str = "seeddeskctl";
/// The most files a kept build may hold, as the frozen restart handoff bounds
/// it.
pub const MAX_KEPT_BUILD_ENTRIES: usize = 4096;
/// The largest file a kept build may hold, as the frozen restart handoff bounds
/// it.
pub const MAX_KEPT_BUILD_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// The most bytes a kept build may hold in all, as the frozen restart handoff
/// bounds it.
pub const MAX_KEPT_BUILD_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const CANONICAL_BUILD_RECEIPT_NAME: &str = ".seeddesk-canonical-build-receipt";
const CANONICAL_BUILD_STORE_LOCK_RELATIVE: &str = "seeddesk/canonical-builds.lock";
const CANONICAL_BUILD_RECEIPT_VERSION: &str = "seeddesk-canonical-build-proof-v2";
/// Separate receipt version so older readers reject ungated builds instead of treating a missing
/// field as acceptance; keep v2 byte-for-byte stable.
const UNGATED_CANONICAL_BUILD_RECEIPT_VERSION: &str = "seeddesk-canonical-build-proof-ungated-v1";
const MAX_CANONICAL_BUILD_RECEIPT_BYTES: u64 = 4096;
const INCOMING_PREFIX: &str = ".incoming-";

/// Shared runtime data, retained alongside the executables: the CJK face and
/// the shared app toolkit's added-language catalogs.
pub use seeddesk_ui_contract::fonts::{CJK_ASSET, LOCALE_CATALOGS_ASSET};

/// Shared runtime data and build tools are never generation applications.
pub fn generation_application_name(name: &str) -> Option<&str> {
    if name == CJK_ASSET || name == LOCALE_CATALOGS_ASSET || name == "seeddesk-theme-check" {
        return None;
    }
    name.strip_prefix("seeddesk-")
        .filter(|artifact| *artifact != "desktop" && *artifact != "renderer")
}

/// Outputs of *this* build only (`outputs_required_of`; apps are dynamic via catalog gate). Next
/// commits may change it; must stay in sync with `scripts/runtime_components.py compose` (tested by
/// `tests/vm/test_runtime_components.py`).
pub const REQUIRED_CANONICAL_BUILD_OUTPUTS: &[&str] = &[
    CJK_ASSET,
    LOCALE_CATALOGS_ASSET,
    "Xwayland",
    "sdscheduler",
    "seeddesk",
    "seeddesk-app-catalog",
    "seeddesk-desktop",
    "seeddesk-merge-manager",
    "seeddesk-mutator",
    "seeddesk-recorder",
    "seeddesk-renderer",
    "seeddesk_vm_shutdown_probe",
    "seeddesk_vm_wayland_probe",
    "seeddeskctl",
];

/// Outputs a process may require of a build that is not its own: what the
/// frozen restart handoff fixes by name, and nothing else. Everything a
/// particular consumer needs beside it, that consumer looks for itself.
const FROZEN_BUILD_OUTPUTS: &[&str] = &[KEPT_BUILD_CONTROLLER];

/// Older running processes must not reject newer commits that remove outputs, so only the matching
/// build enforces REQUIRED_CANONICAL_BUILD_OUTPUTS.
fn outputs_required_of(runtime_head_oid: &str) -> &'static [&'static str] {
    if judging_build().as_deref() == Some(runtime_head_oid) {
        REQUIRED_CANONICAL_BUILD_OUTPUTS
    } else {
        FROZEN_BUILD_OUTPUTS
    }
}

/// The build whose list this process holds: the identity stamped into its own
/// image, never an inherited environment's.
fn judging_build() -> Option<String> {
    #[cfg(test)]
    if let Some(build) = TEST_JUDGING_BUILD.with_borrow(Clone::clone) {
        return Some(build);
    }
    stamped_build_id()
}

#[cfg(test)]
thread_local! {
    static TEST_JUDGING_BUILD: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Distinguishes gate-accepted runtimes from ungated exact-commit builds: both are installable by
/// restart, but only `Gated` is acceptance evidence for chat inheritance, Markdown-only landings,
/// and `Super+W` publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanonicalBuildAcceptance {
    /// Retained by an authoritative gate; `GateScope` names the judged range (app-only landings
    /// name changed apps even though the retained runtime is complete; older receipts name the
    /// route).
    Gated(GateScope),
    /// The complete runtime was built for this exact clean canonical commit
    /// so a launch or a restart has something to install. No gate judged it.
    Built,
}

impl CanonicalBuildAcceptance {
    /// The scope of the gate that accepted this runtime, and nothing for one
    /// that no gate judged. Readers that mean acceptance use this, so a built
    /// entry is absent to them rather than silently counted.
    #[must_use]
    pub fn gated_scope(&self) -> Option<&GateScope> {
        match self {
            Self::Gated(scope) => Some(scope),
            Self::Built => None,
        }
    }

    #[must_use]
    pub fn is_gated(&self) -> bool {
        matches!(self, Self::Gated(_))
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Gated(scope) => scope.validate(),
            Self::Built => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
    mode: u32,
    owner: u32,
    bytes: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
    changed_seconds: i64,
    changed_nanoseconds: i64,
}

impl FileIdentity {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            owner: metadata.uid(),
            bytes: metadata.len(),
            modified_seconds: metadata.mtime(),
            modified_nanoseconds: metadata.mtime_nsec(),
            changed_seconds: metadata.ctime(),
            changed_nanoseconds: metadata.ctime_nsec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReleaseSnapshot {
    directory: FileIdentity,
    artifacts: BTreeMap<OsString, FileIdentity>,
}

/// Keep _holder first so it drops before lock releases; take the canonical-operation lock before
/// the store lock (readers never nest them).
#[derive(Debug)]
struct CanonicalBuildStoreGuard {
    _holder: Option<LockHolderSetEntry>,
    lock: HeldFlock,
}

impl CanonicalBuildStoreGuard {
    fn acquire(git_common_directory: &Path, mode: LockMode) -> Result<Self> {
        require_owned_directory_any_mode(git_common_directory, "Git common directory")?;
        let shared = git_common_directory.join("seeddesk");
        require_owned_directory_any_mode(&shared, "shared SeedDesk state directory")?;
        let path = git_common_directory.join(CANONICAL_BUILD_STORE_LOCK_RELATIVE);
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open canonical baseline store lock {}", path.display()))?;
        let opened = file.metadata()?;
        let named = fs::symlink_metadata(&path)?;
        ensure!(
            opened.is_file()
                && opened.uid() == effective_uid()
                && opened.permissions().mode() & 0o077 == 0
                && named.is_file()
                && !named.file_type().is_symlink()
                && named.uid() == effective_uid()
                && named.dev() == opened.dev()
                && named.ino() == opened.ino(),
            "canonical baseline store lock has unsafe identity, ownership, or permissions"
        );

        let purpose = match mode {
            LockMode::Shared => CrossProcessLockPurpose::CanonicalBuildBaselineRead,
            LockMode::Exclusive => CrossProcessLockPurpose::CanonicalBuildBaselineMutation,
        };
        let lock = match HeldFlock::acquire(file, mode, true, purpose)
            .context("offer for the canonical baseline store lock")?
        {
            Ok(lock) => lock,
            Err((file, LockAttempt::Contended)) => {
                let detail = canonical_store_lock_contention_detail(&path);
                match mode {
                    LockMode::Shared => eprintln!(
                        "Waiting to copy the accepted canonical runtime; its retained baseline is being updated, and chat creation continues automatically once that short update finishes. Requested purpose={}; published acquisition context: {detail}",
                        purpose.as_str()
                    ),
                    LockMode::Exclusive => eprintln!(
                        "Waiting to update retained canonical runtimes; one or more new chats are copying a baseline, and this operation continues automatically once those copies finish. Requested purpose={}; published acquisition context: {detail}",
                        purpose.as_str()
                    ),
                }
                wait_for_store_lock(file, mode, purpose)?
            }
            Err((file, _interrupted)) => wait_for_store_lock(file, mode, purpose)?,
        };

        let holder = match mode {
            LockMode::Shared => Some(
                publish_lock_holder_at(&path, purpose, mode)
                    .context("publish canonical baseline reader")?,
            ),
            LockMode::Exclusive => {
                clear_lock_provenance_at(&path)
                    .context("clear retired canonical baseline reader records")?;
                publish_lock_context(
                    lock.file(),
                    purpose,
                    mode,
                    LockProvenance::ExclusiveAcquisition,
                )
                .context("publish canonical baseline store mutation")?;
                None
            }
        };
        Ok(Self {
            _holder: holder,
            lock,
        })
    }

    /// Downgrades exclusive lock to shared without blocking readers. Because Linux implements
    /// `flock` conversion as release-and-reacquire, callers must revalidate the pinned proof
    /// afterward against racing mutations.
    fn downgrade_to_reader(mut self, lock_path: &Path) -> Result<Self> {
        let purpose = CrossProcessLockPurpose::CanonicalBuildBaselineRead;
        loop {
            // A conversion of the lock this guard already holds, which still
            // ends it for every copy of its descriptor when it drops.
            #[allow(clippy::disallowed_methods)]
            let attempt = acquire_flock(self.lock.file(), LockMode::Shared, false, purpose)
                .context("downgrade canonical baseline publication to a reader")?;
            match attempt {
                LockAttempt::Acquired => break,
                LockAttempt::Interrupted => {}
                LockAttempt::Contended => {
                    bail!("a blocking canonical baseline store lock reported contention")
                }
            }
        }
        self._holder = Some(
            publish_lock_holder_at(lock_path, purpose, LockMode::Shared)
                .context("publish retained canonical baseline reader")?,
        );
        Ok(self)
    }
}

fn wait_for_store_lock(
    mut file: File,
    mode: LockMode,
    purpose: CrossProcessLockPurpose,
) -> Result<HeldFlock> {
    loop {
        match HeldFlock::acquire(file, mode, false, purpose)
            .context("wait for canonical baseline store")?
        {
            Ok(lock) => return Ok(lock),
            Err((unlocked, LockAttempt::Interrupted)) => file = unlocked,
            Err(_contended) => {
                bail!("a blocking canonical baseline store lock reported contention")
            }
        }
    }
}

fn canonical_store_lock_contention_detail(path: &Path) -> String {
    let mut contexts = read_lock_context_at(path)
        .ok()
        .flatten()
        .into_iter()
        .collect::<Vec<_>>();
    contexts.extend(read_lock_provenance_at(path).unwrap_or_default());
    if contexts.is_empty() {
        return "unavailable".to_owned();
    }
    contexts
        .iter()
        .take(8)
        .map(|context| context.describe())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Pinned, validated complete-build proof; the open directory `descriptor` anchors returned
/// artifact paths to the validated inode even if a same-UID process renames the store path
/// afterward.
#[derive(Debug)]
pub struct CanonicalBuildProof {
    path: PathBuf,
    descriptor: File,
    head_oid: String,
    runtime_head_oid: String,
    acceptance: CanonicalBuildAcceptance,
    _store_guard: Option<CanonicalBuildStoreGuard>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CanonicalBuildReceipt {
    runtime_head_oid: String,
    acceptance: CanonicalBuildAcceptance,
}

impl CanonicalBuildProof {
    /// Open the retained proof for one exact commit, or report ordinary
    /// absence. A path that exists but is malformed is an error, never absence.
    pub fn open(git_common_directory: &Path, head_oid: &str) -> Result<Option<Self>> {
        validate_commit_oid(head_oid)?;
        let guard = CanonicalBuildStoreGuard::acquire(git_common_directory, LockMode::Shared)?;
        let Some(mut proof) = Self::open_locked(git_common_directory, head_oid)? else {
            return Ok(None);
        };
        proof._store_guard = Some(guard);
        Ok(Some(proof))
    }

    /// Open a proof while the caller already owns the store's exclusive side.
    fn open_locked(git_common_directory: &Path, head_oid: &str) -> Result<Option<Self>> {
        validate_commit_oid(head_oid)?;
        let store = canonical_build_store(git_common_directory);
        match fs::symlink_metadata(&store) {
            Ok(_) => require_owned_directory(&store, 0o700, "canonical build store")?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect canonical build store {}", store.display()))
            }
        }
        let path = store.join(head_oid);
        let descriptor = match open_owned_directory(&path, 0o700, "canonical build proof") {
            Ok(descriptor) => descriptor,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(None)
            }
            Err(error) => return Err(error),
        };
        let pinned = PathBuf::from(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            descriptor.as_raw_fd()
        ));
        let receipt = read_receipt(&pinned.join(CANONICAL_BUILD_RECEIPT_NAME), head_oid)?;
        let proof = Self {
            path,
            descriptor,
            head_oid: head_oid.to_owned(),
            runtime_head_oid: receipt.runtime_head_oid,
            acceptance: receipt.acceptance,
            _store_guard: None,
        };
        proof.validate_contents()?;
        Ok(Some(proof))
    }

    #[must_use]
    pub fn head_oid(&self) -> &str {
        &self.head_oid
    }

    #[must_use]
    pub fn acceptance(&self) -> &CanonicalBuildAcceptance {
        &self.acceptance
    }

    /// The scope of the gate that accepted this runtime, and `None` for one
    /// that was built without a gate. A caller that means acceptance reads
    /// this and treats `None` exactly as it treats a missing entry.
    #[must_use]
    pub fn gated_scope(&self) -> Option<&GateScope> {
        self.acceptance.gated_scope()
    }

    /// The revision embedded in the retained executables. Documentation-only
    /// landings advance `head_oid` while deliberately preserving this value.
    #[must_use]
    pub fn runtime_head_oid(&self) -> &str {
        &self.runtime_head_oid
    }

    /// Every frozen executable, in canonical byte-name order.
    pub fn artifact_paths(&self) -> Result<Vec<(OsString, PathBuf)>> {
        self.validate_contents()
    }

    /// Returns store pathnames in byte-name order for child processes that cannot use this
    /// process's pinned fd; paths remain valid while `self` is held because its store lease blocks
    /// pruning.
    pub fn artifact_store_paths(&self) -> Result<Vec<(OsString, PathBuf)>> {
        Ok(self
            .validate_contents()?
            .into_iter()
            .map(|(name, _)| {
                let path = self.path.join(&name);
                (name, path)
            })
            .collect())
    }

    fn pinned_path(&self) -> PathBuf {
        PathBuf::from(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            self.descriptor.as_raw_fd()
        ))
    }

    fn validate_contents(&self) -> Result<Vec<(OsString, PathBuf)>> {
        validate_opened_directory(&self.path, &self.descriptor, 0o700, "canonical build proof")?;
        let receipt = self.pinned_path().join(CANONICAL_BUILD_RECEIPT_NAME);
        ensure!(
            read_receipt(&receipt, &self.head_oid)?
                == (CanonicalBuildReceipt {
                    runtime_head_oid: self.runtime_head_oid.clone(),
                    acceptance: self.acceptance.clone(),
                }),
            "canonical build receipt changed after the proof was opened"
        );

        let mut artifacts = Vec::new();
        let mut present = BTreeMap::<OsString, ()>::new();
        for entry in fs::read_dir(self.pinned_path())
            .with_context(|| format!("list canonical build proof {}", self.path.display()))?
        {
            let entry = entry?;
            let name = entry.file_name();
            if name == OsStr::new(CANONICAL_BUILD_RECEIPT_NAME) {
                continue;
            }
            let metadata = fs::symlink_metadata(entry.path())
                .with_context(|| format!("inspect retained canonical artifact {name:?}"))?;
            ensure!(
                !metadata.file_type().is_symlink()
                    && metadata.is_file()
                    && metadata.uid() == effective_uid()
                    && metadata.permissions().mode() & 0o777 == 0o500
                    && metadata.len() <= MAX_GENERATION_ARTIFACT_BYTES,
                "retained canonical artifact {name:?} has unsafe type, ownership, permissions, or size"
            );
            present.insert(name.clone(), ());
            artifacts.push((name, entry.path()));
        }
        for required in outputs_required_of(&self.runtime_head_oid) {
            ensure!(
                present.contains_key(OsStr::new(required)),
                "canonical build proof omitted required release output {required}"
            );
        }
        artifacts.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(artifacts)
    }
}

/// Atomically retains a gate's complete release directory for `head_oid` (including app-only gates'
/// stamped components), refusing mixed build identities (e.g., stale root executables from prior
/// validations). Reuses an existing valid proof and refuses invalid final paths rather than
/// deleting them, cleaning only its private incoming dir.
pub fn retain_canonical_build(
    git_common_directory: &Path,
    release_directory: &Path,
    head_oid: &str,
    scope: &GateScope,
) -> Result<CanonicalBuildProof> {
    retain_canonical_build_acceptance(
        git_common_directory,
        release_directory,
        head_oid,
        &CanonicalBuildAcceptance::Gated(scope.clone()),
    )
}

/// Retains an ungated runtime built as the desktop user (used by `sudo make run-fast` and Mutator's
/// restart fallback) for a clean commit; recorded as `Built` so acceptance readers ignore it.
pub fn retain_ungated_canonical_build(
    git_common_directory: &Path,
    release_directory: &Path,
    head_oid: &str,
) -> Result<CanonicalBuildProof> {
    retain_canonical_build_acceptance(
        git_common_directory,
        release_directory,
        head_oid,
        &CanonicalBuildAcceptance::Built,
    )
}

fn retain_canonical_build_acceptance(
    git_common_directory: &Path,
    release_directory: &Path,
    head_oid: &str,
    acceptance: &CanonicalBuildAcceptance,
) -> Result<CanonicalBuildProof> {
    validate_commit_oid(head_oid)?;
    acceptance.validate()?;
    if let Some(existing) = CanonicalBuildProof::open(git_common_directory, head_oid)? {
        // A second gate on the same commit (e.g., launch after landing) reuses the existing gated
        // proof so the receipt continues naming the gate that produced those retained bytes.
        if !supersedes(acceptance, existing.acceptance()) {
            return Ok(existing);
        }
    }
    let guard = CanonicalBuildStoreGuard::acquire(git_common_directory, LockMode::Exclusive)?;
    let proof = retain_canonical_build_locked(
        git_common_directory,
        release_directory,
        head_oid,
        head_oid,
        acceptance,
    )?;
    attach_canonical_store_reader(git_common_directory, proof, guard)
}

/// Only a gated acceptance replaces an ungated `Built` entry so restarts and inheritance get
/// gate-verified bytes; gated proofs are never overwritten by another gate or an ungated build.
fn supersedes(incoming: &CanonicalBuildAcceptance, existing: &CanonicalBuildAcceptance) -> bool {
    incoming.is_gated() && !existing.is_gated()
}

/// Retains a proof under the caller's exclusive store lock (used by Markdown-only landings after
/// copying the base to avoid nested `flock` self-deadlock). Every retained executable with a build
/// identity must match `runtime_head_oid` on the copied bytes.
fn retain_canonical_build_locked(
    git_common_directory: &Path,
    release_directory: &Path,
    head_oid: &str,
    runtime_head_oid: &str,
    acceptance: &CanonicalBuildAcceptance,
) -> Result<CanonicalBuildProof> {
    validate_commit_oid(head_oid)?;
    validate_commit_oid(runtime_head_oid)?;
    acceptance.validate()?;
    ensure_canonical_build_store(git_common_directory)?;
    let mut replacing = false;
    if let Some(existing) = CanonicalBuildProof::open_locked(git_common_directory, head_oid)? {
        if !supersedes(acceptance, existing.acceptance()) {
            return Ok(existing);
        }
        // Let the pinned descriptor go before the directory beneath it is
        // moved aside. Nobody else can hold one: readers take the store's
        // shared side and this caller holds its exclusive side.
        drop(existing);
        replacing = true;
    }

    let store = canonical_build_store(git_common_directory);
    let incoming = store.join(format!(
        "{INCOMING_PREFIX}{}",
        uuid::Uuid::new_v4().simple()
    ));
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder.create(&incoming).with_context(|| {
        format!(
            "create incoming canonical build proof {}",
            incoming.display()
        )
    })?;

    let result = (|| {
        let destination = open_owned_directory(&incoming, 0o700, "incoming canonical build proof")?;
        let source = open_trusted_release_directory(release_directory)?;
        let before = release_snapshot(release_directory, &source)?;
        require_complete_release(&before, runtime_head_oid)?;
        for (name, identity) in &before.artifacts {
            copy_artifact(
                release_directory,
                &source,
                &incoming,
                &destination,
                name,
                identity,
            )?;
        }
        let after = release_snapshot(release_directory, &source)?;
        ensure!(
            after == before,
            "accepted release output changed while its canonical proof was retained"
        );
        require_one_build_identity(&destination, before.artifacts.keys(), runtime_head_oid)?;
        write_receipt(
            &incoming,
            &destination,
            head_oid,
            runtime_head_oid,
            acceptance,
        )?;
        destination
            .sync_all()
            .context("sync incoming canonical build proof")?;
        publish_proof_directory(&store, head_oid, &incoming, replacing)?;
        sync_directory(&store, "canonical build store")?;
        CanonicalBuildProof::open_locked(git_common_directory, head_oid)?
            .context("published canonical build proof disappeared")
    })();

    if result.is_err() && incoming.exists() {
        let _ = clear_proof_directory(&incoming);
    }
    result
}

/// Refuses mixed build identities by requiring every executable in `destination` with an embedded
/// identity slot to match `runtime_head_oid`; binaries without an identity slot (e.g., pinned X
/// server) pass.
fn require_one_build_identity<'a>(
    destination: &File,
    names: impl IntoIterator<Item = &'a OsString>,
    runtime_head_oid: &str,
) -> Result<()> {
    let root = PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        destination.as_raw_fd()
    ));
    for name in names {
        let kept = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(root.join(name))
            .with_context(|| format!("open retained artifact {name:?}"))?;
        let carried = stamped_build_id_of(&kept)
            .with_context(|| format!("read the build identity of retained artifact {name:?}"))?;
        if let Some(carried) = carried {
            ensure!(
                carried == runtime_head_oid,
                "release output {name:?} carries build identity {carried}, not {runtime_head_oid}: a kept build must be one build, and no launch installs one whose executables name two"
            );
        }
    }
    Ok(())
}

/// Atomically publishes `incoming` under `head_oid`: on replacement, moves the old dir aside with
/// `INCOMING_PREFIX` and deletes it only after the new dir is in place, so failures leave the store
/// intact and interrupted backups are cleaned by pruning.
fn publish_proof_directory(
    store: &Path,
    head_oid: &str,
    incoming: &Path,
    replacing: bool,
) -> Result<()> {
    let final_path = store.join(head_oid);
    if !replacing {
        return fs::rename(incoming, &final_path)
            .with_context(|| format!("publish canonical build proof for {head_oid}"));
    }
    let aside = store.join(format!(
        "{INCOMING_PREFIX}superseded-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::rename(&final_path, &aside)
        .with_context(|| format!("retire the superseded canonical build for {head_oid}"))?;
    if let Err(error) = fs::rename(incoming, &final_path) {
        let _ = fs::rename(&aside, &final_path);
        return Err(error)
            .with_context(|| format!("publish accepted canonical build proof for {head_oid}"));
    }
    sync_directory(store, "canonical build store")?;
    clear_proof_directory(&aside)
}

fn attach_canonical_store_reader(
    git_common_directory: &Path,
    mut proof: CanonicalBuildProof,
    writer: CanonicalBuildStoreGuard,
) -> Result<CanonicalBuildProof> {
    let lock_path = git_common_directory.join(CANONICAL_BUILD_STORE_LOCK_RELATIVE);
    proof._store_guard = Some(writer.downgrade_to_reader(&lock_path)?);
    // A flock conversion is not atomic on Linux. Revalidate through the
    // pinned directory after the shared side is established so a mutation
    // which won that small conversion race can only make this call fail.
    proof.validate_contents()?;
    Ok(proof)
}

/// Carries forward a retained runtime for a Markdown-only `head_oid` by copying binaries from
/// `base_head` while recording both `head_oid` and the older embedded `runtime_head_oid` in the
/// receipt.
pub fn retain_unchanged_canonical_build(
    git_common_directory: &Path,
    base_head: &str,
    head_oid: &str,
) -> Result<CanonicalBuildProof> {
    validate_commit_oid(base_head)?;
    validate_commit_oid(head_oid)?;
    if let Some(existing) = CanonicalBuildProof::open(git_common_directory, head_oid)? {
        return Ok(existing);
    }
    let guard = CanonicalBuildStoreGuard::acquire(git_common_directory, LockMode::Exclusive)?;
    if let Some(existing) = CanonicalBuildProof::open_locked(git_common_directory, head_oid)? {
        return attach_canonical_store_reader(git_common_directory, existing, guard);
    }
    // Markdown-only landings skip gating only because the carried runtime was gated; an ungated
    // `Built` base has no acceptance to carry forward and is treated as absent.
    let base = CanonicalBuildProof::open_locked(git_common_directory, base_head)?
        .filter(|base| base.acceptance().is_gated())
        .context("the Markdown-only landing has no retained canonical base runtime")?;
    ensure_canonical_build_store(git_common_directory)?;
    let store = canonical_build_store(git_common_directory);
    let composition = store.join(format!(
        "{INCOMING_PREFIX}documentation-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder.create(&composition).with_context(|| {
        format!(
            "create Markdown-only runtime copy {}",
            composition.display()
        )
    })?;

    let result = (|| {
        for (name, source) in base.artifact_paths()? {
            copy_carried_artifact(&source, &composition, &name)?;
        }
        retain_canonical_build_locked(
            git_common_directory,
            &composition,
            head_oid,
            base.runtime_head_oid(),
            base.acceptance(),
        )
    })();
    if composition.exists() {
        let cleanup = clear_proof_directory(&composition);
        if result.is_ok() {
            cleanup?;
        }
    }
    let proof = result?;
    attach_canonical_store_reader(git_common_directory, proof, guard)
}

/// Make the executable protocol adapter paired with one validated catalog.
/// The document is compact one-line JSON and its validated text fields contain
/// no line breaks, so a quoted here-document cannot be terminated by content.
pub fn repository_catalog_executable_bytes(catalog: &RepositoryCatalog) -> Result<Vec<u8>> {
    validate_repository_catalog(catalog)?;
    let document = serde_json::to_string(catalog)?;
    ensure!(
        document.len() <= MAX_PROTOCOL_MESSAGE_BYTES,
        "repository app catalog exceeds its protocol limit"
    );
    Ok(format!(
        "#!/bin/sh\nset -eu\ntest \"$#\" -eq 1\ncase \"$1\" in\n  --seeddesk-build-id) printf '%s\\n' '{}' ;;\n  --seeddesk-app-catalog) /bin/cat <<'SEEDDESK_REPOSITORY_CATALOG'\n{}\nSEEDDESK_REPOSITORY_CATALOG\n    ;;\n  *) exit 2 ;;\nesac\n",
        catalog.build_id, document
    )
    .into_bytes())
}

fn copy_carried_artifact(source_path: &Path, directory: &Path, name: &OsStr) -> Result<()> {
    ensure!(
        !name.is_empty()
            && Path::new(name).file_name() == Some(name)
            && name != OsStr::new(".")
            && name != OsStr::new("..")
            && name != OsStr::new(CANONICAL_BUILD_RECEIPT_NAME),
        "a carried canonical runtime named an invalid artifact"
    );
    let mut source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(source_path)
        .with_context(|| format!("open carried canonical runtime artifact {name:?}"))?;
    let before = source.metadata()?;
    ensure!(
        before.is_file()
            && before.permissions().mode() & 0o111 != 0
            && trusted_release_owner(&before)
            && before.len() <= MAX_GENERATION_ARTIFACT_BYTES,
        "carried canonical runtime artifact {name:?} has unsafe type, ownership, permissions, or size"
    );
    let identity = FileIdentity::from_metadata(&before);
    let path = directory.join(name);
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o500)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("create carried canonical runtime artifact {name:?}"))?;
    let copied = io::copy(
        &mut Read::by_ref(&mut source).take(MAX_GENERATION_ARTIFACT_BYTES + 1),
        &mut output,
    )?;
    ensure!(
        copied == identity.bytes && FileIdentity::from_metadata(&source.metadata()?) == identity,
        "carried canonical runtime artifact {name:?} changed while it was copied"
    );
    output.set_permissions(fs::Permissions::from_mode(0o500))?;
    output.sync_all()?;
    Ok(())
}

/// Prunes retained proofs for all commits except `keep_head`; safe because existing chats already
/// copied their own snapshots and shared proofs serve only future pristine chats.
pub fn prune_canonical_builds(git_common_directory: &Path, keep_head: &str) -> Result<()> {
    validate_commit_oid(keep_head)?;
    let _guard = CanonicalBuildStoreGuard::acquire(git_common_directory, LockMode::Exclusive)?;
    let store = canonical_build_store(git_common_directory);
    match fs::symlink_metadata(&store) {
        Ok(_) => require_owned_directory(&store, 0o700, "canonical build store")?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect canonical build store {}", store.display()))
        }
    }
    let mut retired = Vec::new();
    for entry in fs::read_dir(&store)
        .with_context(|| format!("list canonical build store {}", store.display()))?
    {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("canonical build store contains a non-UTF-8 entry"))?;
        if name == keep_head {
            continue;
        }
        if name.starts_with(INCOMING_PREFIX) {
            require_owned_directory(&entry.path(), 0o700, "stale incoming canonical proof")?;
            retired.push(entry.path());
            continue;
        }
        validate_commit_oid(&name)
            .with_context(|| format!("canonical build store contains unexpected entry {name:?}"))?;
        // Superseded debris can be incomplete after an interrupted upgrade.
        // Deletion still validates the directory and every entry before
        // removing anything; requiring a valid receipt here would make that
        // harmless debris permanently block later canonical builds.
        require_owned_directory(&entry.path(), 0o700, "retired canonical build proof")?;
        retired.push(entry.path());
    }
    for path in retired {
        clear_proof_directory(&path)?;
    }
    sync_directory(&store, "canonical build store")
}

fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}

fn validate_commit_oid(oid: &str) -> Result<()> {
    ensure!(
        matches!(oid.len(), 40 | 64)
            && oid
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "canonical build proof requires a lowercase 40- or 64-digit commit OID"
    );
    Ok(())
}

fn canonical_build_store(git_common_directory: &Path) -> PathBuf {
    git_common_directory.join(CANONICAL_BUILD_STORE_RELATIVE)
}

/// The directory a build kept for `commit` occupies, whether or not one is,
/// where the frozen restart handoff looks for it.
pub fn kept_build_directory(git_common_directory: &Path, commit: &str) -> Result<PathBuf> {
    ensure!(
        matches!(commit.len(), 40 | 64)
            && commit
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "a kept build is named by a full lowercase hexadecimal commit"
    );
    Ok(canonical_build_store(git_common_directory).join(commit))
}

/// Checks whether `commit` has a handoff-ready kept build per the frozen restart rule (real
/// non-symlink dir containing an executable regular `KEPT_BUILD_CONTROLLER`). Returns `false` if
/// absent, or `Err` if the dir lacks the controller because rebuilding cannot repair it.
pub fn kept_build_is_present(git_common_directory: &Path, commit: &str) -> Result<bool> {
    let directory = kept_build_directory(git_common_directory, commit)?;
    let metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect the kept build {}", directory.display()))
        }
    };
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "the kept build {} is not a directory",
        directory.display()
    );
    let controller = directory.join(KEPT_BUILD_CONTROLLER);
    let controller_metadata = fs::symlink_metadata(&controller)
        .with_context(|| format!("the kept build {} has no controller", directory.display()))?;
    ensure!(
        controller_metadata.file_type().is_file() && controller_metadata.mode() & 0o111 != 0,
        "the kept build's controller {} is not an executable regular file",
        controller.display()
    );
    Ok(true)
}

fn ensure_canonical_build_store(git_common_directory: &Path) -> Result<()> {
    require_owned_directory_any_mode(git_common_directory, "Git common directory")?;
    let shared = git_common_directory.join("seeddesk");
    require_owned_directory_any_mode(&shared, "shared SeedDesk state directory")?;
    let store = canonical_build_store(git_common_directory);
    match fs::symlink_metadata(&store) {
        Ok(_) => require_owned_directory(&store, 0o700, "canonical build store"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            builder
                .create(&store)
                .with_context(|| format!("create canonical build store {}", store.display()))?;
            sync_directory(&shared, "shared SeedDesk state directory")?;
            require_owned_directory(&store, 0o700, "canonical build store")
        }
        Err(error) => {
            Err(error).with_context(|| format!("inspect canonical build store {}", store.display()))
        }
    }
}

fn open_owned_directory(path: &Path, mode: u32, label: &str) -> Result<File> {
    let descriptor = open_owned_directory_any_mode(path, label)?;
    validate_opened_directory(path, &descriptor, mode, label)?;
    Ok(descriptor)
}

fn open_owned_directory_any_mode(path: &Path, label: &str) -> Result<File> {
    let descriptor = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open {label} {}", path.display()))?;
    let opened = descriptor.metadata()?;
    let named = fs::symlink_metadata(path)
        .with_context(|| format!("reinspect {label} {}", path.display()))?;
    ensure!(
        opened.is_dir()
            && opened.uid() == effective_uid()
            && named.is_dir()
            && !named.file_type().is_symlink()
            && named.uid() == effective_uid()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "{label} {} has unsafe identity or ownership",
        path.display()
    );
    Ok(descriptor)
}

/// Open release output controlled either by the desktop user or by immutable
/// root. The latter is the protected quarantine `sudo make run` asks its
/// unprivileged gate to test and later installs byte-for-byte.
fn open_trusted_release_directory(path: &Path) -> Result<File> {
    let descriptor = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open accepted release output directory {}", path.display()))?;
    let opened = descriptor.metadata()?;
    let named = fs::symlink_metadata(path).with_context(|| {
        format!(
            "reinspect accepted release output directory {}",
            path.display()
        )
    })?;
    ensure!(
        opened.is_dir()
            && named.is_dir()
            && !named.file_type().is_symlink()
            && named.dev() == opened.dev()
            && named.ino() == opened.ino()
            && trusted_release_owner(&opened)
            && trusted_release_owner(&named),
        "accepted release output directory {} has unsafe identity, ownership, or permissions",
        path.display()
    );
    Ok(descriptor)
}

/// Refuses group/world-writable (`0o022`) on root-owned quarantine output; allows group-writable on
/// desktop-user Cargo output (normal under private-group umasks) while still refusing
/// world-writable.
fn trusted_release_owner(metadata: &fs::Metadata) -> bool {
    let mode = metadata.permissions().mode();
    if owner_is_immutable_root(metadata.uid()) {
        return mode & 0o022 == 0;
    }
    metadata.uid() == effective_uid() && mode & 0o002 == 0
}

fn require_owned_directory(path: &Path, mode: u32, label: &str) -> Result<()> {
    let descriptor = open_owned_directory(path, mode, label)?;
    drop(descriptor);
    Ok(())
}

fn require_owned_directory_any_mode(path: &Path, label: &str) -> Result<()> {
    let descriptor = open_owned_directory_any_mode(path, label)?;
    drop(descriptor);
    Ok(())
}

fn validate_opened_directory(path: &Path, descriptor: &File, mode: u32, label: &str) -> Result<()> {
    let opened = descriptor.metadata()?;
    let named = fs::symlink_metadata(path)
        .with_context(|| format!("reinspect {label} {}", path.display()))?;
    ensure!(
        opened.is_dir()
            && opened.uid() == effective_uid()
            && opened.permissions().mode() & 0o777 == mode
            && named.is_dir()
            && !named.file_type().is_symlink()
            && named.uid() == effective_uid()
            && named.permissions().mode() & 0o777 == mode
            && named.dev() == opened.dev()
            && named.ino() == opened.ino(),
        "{label} {} has unsafe identity, ownership, or permissions",
        path.display()
    );
    Ok(())
}

fn release_snapshot(path: &Path, descriptor: &File) -> Result<ReleaseSnapshot> {
    let directory = descriptor.metadata()?;
    let pinned = PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        descriptor.as_raw_fd()
    ));
    let mut artifacts = BTreeMap::new();
    for entry in fs::read_dir(&pinned)
        .with_context(|| format!("list accepted release output {}", path.display()))?
    {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        if metadata.permissions().mode() & 0o111 == 0 {
            continue;
        }
        ensure!(
            trusted_release_owner(&metadata) && metadata.len() <= MAX_GENERATION_ARTIFACT_BYTES,
            "accepted release output {:?} has unsafe ownership or size",
            entry.file_name()
        );
        ensure!(
            entry.file_name() != OsStr::new(CANONICAL_BUILD_RECEIPT_NAME),
            "accepted release output uses the canonical proof's reserved receipt name"
        );
        artifacts.insert(entry.file_name(), FileIdentity::from_metadata(&metadata));
    }
    ensure!(
        !artifacts.is_empty(),
        "accepted release output contains no executable artifacts"
    );
    Ok(ReleaseSnapshot {
        directory: FileIdentity::from_metadata(&directory),
        artifacts,
    })
}

fn require_complete_release(snapshot: &ReleaseSnapshot, runtime_head_oid: &str) -> Result<()> {
    for required in outputs_required_of(runtime_head_oid) {
        ensure!(
            snapshot.artifacts.contains_key(OsStr::new(required)),
            "accepted release output omitted required artifact {required}"
        );
    }
    Ok(())
}

fn copy_artifact(
    source_directory: &Path,
    source_descriptor: &File,
    destination_directory: &Path,
    destination_descriptor: &File,
    name: &OsStr,
    expected: &FileIdentity,
) -> Result<()> {
    let source_root = PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        source_descriptor.as_raw_fd()
    ));
    let destination_root = PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        destination_descriptor.as_raw_fd()
    ));
    let source_path = source_root.join(name);
    let destination_path = destination_root.join(name);
    let mut source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&source_path)
        .with_context(|| {
            format!(
                "open accepted release artifact {} / {name:?}",
                source_directory.display()
            )
        })?;
    let opened = source.metadata()?;
    ensure!(
        opened.is_file()
            && opened.permissions().mode() & 0o111 != 0
            && FileIdentity::from_metadata(&opened) == *expected,
        "accepted release artifact {name:?} changed before it was copied"
    );
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o500)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&destination_path)
        .with_context(|| {
            format!(
                "create retained artifact {} / {name:?}",
                destination_directory.display()
            )
        })?;
    let copied = io::copy(
        &mut Read::by_ref(&mut source).take(MAX_GENERATION_ARTIFACT_BYTES + 1),
        &mut destination,
    )?;
    ensure!(
        copied == expected.bytes,
        "accepted release artifact {name:?} changed length while it was copied"
    );
    ensure!(
        FileIdentity::from_metadata(&source.metadata()?) == *expected,
        "accepted release artifact {name:?} changed while it was copied"
    );
    destination.set_permissions(fs::Permissions::from_mode(0o500))?;
    destination.sync_all()?;
    Ok(())
}

fn receipt_contents(
    head_oid: &str,
    runtime_head_oid: &str,
    acceptance: &CanonicalBuildAcceptance,
) -> Vec<u8> {
    match acceptance {
        CanonicalBuildAcceptance::Gated(scope) => format!(
            "{CANONICAL_BUILD_RECEIPT_VERSION}\nhead {head_oid}\nruntime-head {runtime_head_oid}\nscope {}\n",
            encoded_scope(scope)
        ),
        CanonicalBuildAcceptance::Built => format!(
            "{UNGATED_CANONICAL_BUILD_RECEIPT_VERSION}\nhead {head_oid}\nruntime-head {runtime_head_oid}\n"
        ),
    }
    .into_bytes()
}

fn encoded_scope(scope: &GateScope) -> String {
    match scope {
        GateScope::Full => "full".to_owned(),
        GateScope::Desktop { .. } => "desktop".to_owned(),
        GateScope::Mutator => "mutator".to_owned(),
        GateScope::DesktopMutator { application_ids } => std::iter::once("desktop_mutator")
            .chain(application_ids.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        GateScope::MutatorApps { application_ids } => {
            format!("mutator_apps {}", application_ids.join(" "))
        }
        GateScope::Apps {
            application_ids,
            theme_references,
        } => {
            let mut encoded = String::from("apps");
            for identifier in application_ids.iter().chain(theme_references) {
                encoded.push(' ');
                encoded.push_str(identifier);
            }
            encoded
        }
    }
}

fn write_receipt(
    directory: &Path,
    descriptor: &File,
    head_oid: &str,
    runtime_head_oid: &str,
    acceptance: &CanonicalBuildAcceptance,
) -> Result<()> {
    let pinned = PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        descriptor.as_raw_fd()
    ));
    let path = pinned.join(CANONICAL_BUILD_RECEIPT_NAME);
    let contents = receipt_contents(head_oid, runtime_head_oid, acceptance);
    ensure!(
        contents.len() as u64 <= MAX_CANONICAL_BUILD_RECEIPT_BYTES,
        "canonical build receipt exceeds its size limit"
    );
    let mut receipt = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("create canonical build receipt in {}", directory.display()))?;
    receipt.write_all(&contents)?;
    receipt.set_permissions(fs::Permissions::from_mode(0o400))?;
    receipt.sync_all()?;
    Ok(())
}

fn read_receipt(path: &Path, expected_head: &str) -> Result<CanonicalBuildReceipt> {
    let mut receipt = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open canonical build receipt {}", path.display()))?;
    let metadata = receipt.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == effective_uid()
            && metadata.permissions().mode() & 0o777 == 0o400
            && metadata.len() <= MAX_CANONICAL_BUILD_RECEIPT_BYTES,
        "canonical build receipt has unsafe type, ownership, permissions, or size"
    );
    let mut contents = Vec::new();
    Read::by_ref(&mut receipt)
        .take(MAX_CANONICAL_BUILD_RECEIPT_BYTES + 1)
        .read_to_end(&mut contents)?;
    let contents = String::from_utf8(contents).context("canonical build receipt is not UTF-8")?;
    let mut lines = contents.lines();
    let version = lines
        .next()
        .context("canonical build receipt omitted its version")?;
    let expected_head_line = format!("head {expected_head}");
    // Unknown receipt versions are strictly refused so older readers reject ungated receipts
    // (`UNGATED_CANONICAL_BUILD_RECEIPT_VERSION`) instead of mistaking a missing field for gate
    // acceptance, keeping the gated format unchanged.
    ensure!(
        matches!(
            version,
            CANONICAL_BUILD_RECEIPT_VERSION | UNGATED_CANONICAL_BUILD_RECEIPT_VERSION
        ),
        "canonical build receipt is in an unsupported format"
    );
    ensure!(
        lines.next() == Some(expected_head_line.as_str()),
        "canonical build receipt does not name the exact commit"
    );
    let runtime_head_oid = lines
        .next()
        .and_then(|line| line.strip_prefix("runtime-head "))
        .context("canonical build receipt omitted its runtime revision")?
        .to_owned();
    validate_commit_oid(&runtime_head_oid)
        .context("canonical build receipt has an invalid runtime revision")?;
    let acceptance = if version == UNGATED_CANONICAL_BUILD_RECEIPT_VERSION {
        CanonicalBuildAcceptance::Built
    } else {
        let encoded = lines
            .next()
            .and_then(|line| line.strip_prefix("scope "))
            .context("canonical build receipt omitted its scope")?;
        CanonicalBuildAcceptance::Gated(decoded_scope(encoded)?)
    };
    ensure!(
        lines.next().is_none(),
        "canonical build receipt contains trailing data"
    );
    Ok(CanonicalBuildReceipt {
        runtime_head_oid,
        acceptance,
    })
}

/// A receipt's scope line: `full`, or `apps` with the applications, from a
/// gate today, or one of the routes an older gate recorded.
fn decoded_scope(encoded: &str) -> Result<GateScope> {
    let mut fields = encoded.split_whitespace();
    let route = fields.next().unwrap_or_default();
    let identifiers = fields.map(str::to_owned).collect::<Vec<_>>();
    match route {
        "full" if identifiers.is_empty() => Ok(GateScope::Full),
        "desktop" if identifiers.is_empty() => GateScope::desktop(Vec::new()),
        "mutator" if identifiers.is_empty() => Ok(GateScope::Mutator),
        "mutator_apps" => GateScope::mutator_apps(identifiers),
        "desktop_mutator" => GateScope::desktop_mutator(identifiers),
        "apps" => {
            let (themes, apps): (Vec<String>, Vec<String>) = identifiers
                .into_iter()
                .partition(|id| id.starts_with("repository:"));
            GateScope::assets(apps, themes)
                .context("canonical build receipt has an invalid asset scope")
        }
        _ => bail!("canonical build receipt has an unsupported scope"),
    }
}

fn clear_proof_directory(path: &Path) -> Result<()> {
    require_owned_directory(path, 0o700, "retired canonical build proof")?;
    let mut files = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        ensure!(
            !metadata.file_type().is_symlink()
                && metadata.is_file()
                && metadata.uid() == effective_uid(),
            "refusing to clear unexpected canonical proof entry {:?}",
            entry.file_name()
        );
        files.push(entry.path());
    }
    for file in files {
        fs::remove_file(&file)
            .with_context(|| format!("remove retired canonical proof file {}", file.display()))?;
    }
    fs::remove_dir(path)
        .with_context(|| format!("remove retired canonical build proof {}", path.display()))
}

fn sync_directory(path: &Path, label: &str) -> Result<()> {
    let directory = open_owned_directory_any_mode(path, label)?;
    directory
        .sync_all()
        .with_context(|| format!("sync {label} {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    #[test]
    fn composed_scopes_preserve_their_full_obligation_in_receipts() {
        for scope in [
            GateScope::mutator_apps(["example".to_owned()]).unwrap(),
            GateScope::desktop_mutator(Vec::new()).unwrap(),
            GateScope::desktop_mutator(["example".to_owned()]).unwrap(),
        ] {
            let (_temporary, git_common, release) = store_fixture();
            let head = "a".repeat(40);
            let proof = retain_canonical_build(&git_common, &release, &head, &scope).unwrap();
            assert_eq!(proof.gated_scope(), Some(&scope));
            assert_eq!(decoded_scope(&encoded_scope(&scope)).unwrap(), scope);
        }
    }

    #[track_caller]
    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[track_caller]
    fn artifact_bytes(proof: &CanonicalBuildProof, wanted: &str) -> Vec<u8> {
        let (_, path) = proof
            .artifact_paths()
            .unwrap()
            .into_iter()
            .find(|(name, _)| name == wanted)
            .unwrap();
        fs::read(path).unwrap()
    }

    #[track_caller]
    fn artifact_text(proof: &CanonicalBuildProof, wanted: &str) -> String {
        String::from_utf8(artifact_bytes(proof, wanted)).unwrap()
    }

    #[track_caller]
    fn assert_not_retained(git_common: &Path, head: &str) {
        assert!(CanonicalBuildProof::open(git_common, head)
            .unwrap()
            .is_none());
    }

    #[track_caller]
    fn write_complete_release(path: &Path) {
        fs::create_dir(path).unwrap();
        // Explicitly set `0o775` instead of inheriting the test process umask so the fixture
        // matches Cargo release output under a private-group umask on any machine.
        chmod(path, 0o775);
        for name in REQUIRED_CANONICAL_BUILD_OUTPUTS
            .iter()
            .copied()
            .chain(["seeddesk-app-example", "future-executable"])
        {
            let artifact = path.join(name);
            seeddesk_atomic_file::write(&artifact, format!("accepted {name}")).unwrap();
            chmod(&artifact, 0o775);
        }
        seeddesk_atomic_file::write(path.join("ignored-metadata"), "not executable").unwrap();
    }

    #[track_caller]
    fn store_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let git_common = temporary.path().join("git");
        fs::create_dir(&git_common).unwrap();
        fs::create_dir(git_common.join("seeddesk")).unwrap();
        let release = temporary.path().join("release");
        write_complete_release(&release);
        (temporary, git_common, release)
    }

    #[test]
    fn store_pathnames_name_the_same_frozen_bytes_as_the_pinned_paths() {
        let (_temporary, git_common, release) = store_fixture();
        let head = "b".repeat(40);
        let proof = retain_canonical_build(&git_common, &release, &head, &GateScope::Full).unwrap();
        let pinned = proof.artifact_paths().unwrap();
        let ordinary = proof.artifact_store_paths().unwrap();
        assert_eq!(
            pinned.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            ordinary.iter().map(|(name, _)| name).collect::<Vec<_>>()
        );
        for ((name, pinned_path), (_, ordinary_path)) in pinned.iter().zip(&ordinary) {
            assert!(
                !ordinary_path.starts_with("/proc"),
                "{name:?} is still a pinned path: {}",
                ordinary_path.display()
            );
            assert_eq!(
                ordinary_path,
                &git_common
                    .join(CANONICAL_BUILD_STORE_RELATIVE)
                    .join(&head)
                    .join(name)
            );
            assert_eq!(
                fs::read(pinned_path).unwrap(),
                fs::read(ordinary_path).unwrap(),
                "{name:?} differs between its pinned and ordinary path"
            );
        }
    }

    #[test]
    fn a_complete_proof_is_atomic_read_only_and_independent() {
        let (_temporary, git_common, release) = store_fixture();
        let head = "a".repeat(40);
        let proof =
            retain_canonical_build(&git_common, &release, &head, &GateScope::Mutator).unwrap();
        assert_eq!(proof.head_oid(), head);
        assert_eq!(proof.gated_scope(), Some(&GateScope::Mutator));
        let paths = proof.artifact_paths().unwrap();
        assert!(paths.iter().any(|(name, _)| name == "future-executable"));
        assert!(!paths.iter().any(|(name, _)| name == "ignored-metadata"));

        seeddesk_atomic_file::write(release.join("seeddesk-desktop"), "later bytes").unwrap();
        let frozen = paths
            .iter()
            .find(|(name, _)| name == "seeddesk-desktop")
            .unwrap();
        assert_eq!(
            fs::read_to_string(&frozen.1).unwrap(),
            "accepted seeddesk-desktop"
        );
        assert_eq!(
            fs::metadata(&frozen.1).unwrap().permissions().mode() & 0o777,
            0o500
        );
        let receipt = proof.pinned_path().join(CANONICAL_BUILD_RECEIPT_NAME);
        assert_eq!(
            fs::metadata(receipt).unwrap().permissions().mode() & 0o777,
            0o400
        );
        let reused =
            retain_canonical_build(&git_common, &release, &head, &GateScope::Full).unwrap();
        assert_eq!(
            reused.gated_scope(),
            Some(&GateScope::Mutator),
            "a later full gate may reuse exact output without rewriting its original receipt"
        );
    }

    #[test]
    fn a_desktop_route_retains_a_complete_generation_proof() {
        let (_temporary, git_common, release) = store_fixture();
        let head = "8".repeat(40);
        let scope = GateScope::desktop(["paint".to_owned()]).unwrap();
        let proof = retain_canonical_build(&git_common, &release, &head, &scope).unwrap();

        assert_eq!(
            proof.gated_scope(),
            Some(&GateScope::desktop(Vec::new()).unwrap()),
            "the durable proof records the complete-generation route, not its transient app set"
        );
        assert!(proof
            .artifact_paths()
            .unwrap()
            .iter()
            .any(|(name, _)| name == "seeddesk-desktop"));
    }

    #[test]
    fn markdown_only_landing_reuses_runtime_with_truthful_provenance() {
        let (_temporary, git_common, release) = store_fixture();
        let base = "4".repeat(40);
        let head = "5".repeat(40);
        let base_proof =
            retain_canonical_build(&git_common, &release, &base, &GateScope::Mutator).unwrap();
        let base_desktop = artifact_bytes(&base_proof, "seeddesk-desktop");
        drop(base_proof);

        seeddesk_atomic_file::write(release.join("seeddesk-desktop"), "unaccepted later output")
            .unwrap();
        let proof = retain_unchanged_canonical_build(&git_common, &base, &head).unwrap();
        assert_eq!(proof.head_oid(), head);
        assert_eq!(proof.runtime_head_oid(), base);
        assert_eq!(proof.gated_scope(), Some(&GateScope::Mutator));
        let aliased_desktop = artifact_bytes(&proof, "seeddesk-desktop");
        assert_eq!(aliased_desktop, base_desktop);
        assert_ne!(aliased_desktop, b"unaccepted later output");

        drop(proof);
        prune_canonical_builds(&git_common, &head).unwrap();
        let reopened = CanonicalBuildProof::open(&git_common, &head)
            .unwrap()
            .expect("the Markdown-only proof survives pruning its source proof");
        assert_eq!(reopened.runtime_head_oid(), base);
    }

    #[test]
    fn a_build_no_gate_accepted_says_so_and_is_never_acceptance() {
        let (_temporary, git_common, release) = store_fixture();
        let head = "3".repeat(40);
        let proof = retain_ungated_canonical_build(&git_common, &release, &head).unwrap();

        assert_eq!(proof.head_oid(), head);
        assert_eq!(proof.runtime_head_oid(), head);
        assert_eq!(proof.acceptance(), &CanonicalBuildAcceptance::Built);
        assert!(!proof.acceptance().is_gated());
        assert_eq!(
            proof.gated_scope(),
            None,
            "a reader asking which gate accepted this must get the same answer as for a commit nothing is kept for"
        );
        assert_eq!(
            artifact_text(&proof, "seeddesk-desktop"),
            "accepted seeddesk-desktop",
            "the runtime itself is the complete output for the commit either way"
        );
        drop(proof);

        let reopened = CanonicalBuildProof::open(&git_common, &head)
            .unwrap()
            .expect("the built runtime survives being reopened");
        assert_eq!(reopened.acceptance(), &CanonicalBuildAcceptance::Built);
    }

    #[test]
    fn a_gate_replaces_a_build_and_a_build_never_replaces_a_gate() {
        let (_temporary, git_common, release) = store_fixture();
        let head = "2".repeat(40);
        drop(retain_ungated_canonical_build(&git_common, &release, &head).unwrap());
        seeddesk_atomic_file::write(release.join("seeddesk-desktop"), "the accepted bytes")
            .unwrap();

        let accepted =
            retain_canonical_build(&git_common, &release, &head, &GateScope::Full).unwrap();
        assert_eq!(accepted.gated_scope(), Some(&GateScope::Full));
        assert_eq!(
            artifact_text(&accepted, "seeddesk-desktop"),
            "the accepted bytes",
            "the gate's own output replaces the bytes nothing judged"
        );
        drop(accepted);
        assert!(
            !fs::read_dir(canonical_build_store(&git_common))
                .unwrap()
                .any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(INCOMING_PREFIX)),
            "the superseded build is removed rather than left in the store"
        );

        seeddesk_atomic_file::write(release.join("seeddesk-desktop"), "a later unjudged build")
            .unwrap();
        let unchanged = retain_ungated_canonical_build(&git_common, &release, &head).unwrap();
        assert_eq!(
            unchanged.gated_scope(),
            Some(&GateScope::Full),
            "building a commit a gate already accepted must not retire that acceptance"
        );
        assert_eq!(
            artifact_text(&unchanged, "seeddesk-desktop"),
            "the accepted bytes"
        );
    }

    #[test]
    fn a_markdown_landing_treats_a_build_no_gate_accepted_as_no_base_at_all() {
        let (_temporary, git_common, release) = store_fixture();
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        drop(retain_ungated_canonical_build(&git_common, &release, &base).unwrap());

        let documentation =
            retain_unchanged_canonical_build(&git_common, &base, &head).unwrap_err();
        assert!(format!("{documentation:#}").contains("no retained canonical base runtime"));
        assert_not_retained(&git_common, &head);
    }

    /// A receipt from before the two kinds existed names no kind. Only gates
    /// wrote the store then, so that is what it says.
    #[test]
    fn a_receipt_without_a_kind_is_read_as_a_gates_acceptance() {
        let head = "c".repeat(40);
        let gated = receipt_contents(
            &head,
            &head,
            &CanonicalBuildAcceptance::Gated(GateScope::Full),
        );
        assert_eq!(
            String::from_utf8(gated).unwrap(),
            format!(
                "{CANONICAL_BUILD_RECEIPT_VERSION}\nhead {head}\nruntime-head {head}\nscope full\n"
            ),
            "an accepted entry keeps the exact bytes it had before this kind existed"
        );

        let temporary = tempfile::tempdir().unwrap();
        let written = |contents: &str| {
            let path = temporary.path().join(CANONICAL_BUILD_RECEIPT_NAME);
            let _ = fs::remove_file(&path);
            seeddesk_atomic_file::write(&path, contents).unwrap();
            chmod(&path, 0o400);
            read_receipt(&path, &head)
        };
        assert_eq!(
            written(&format!(
                "{UNGATED_CANONICAL_BUILD_RECEIPT_VERSION}\nhead {head}\nruntime-head {head}\n"
            ))
            .unwrap(),
            CanonicalBuildReceipt {
                runtime_head_oid: head.clone(),
                acceptance: CanonicalBuildAcceptance::Built,
            }
        );
        for unknown in [
            format!("seeddesk-canonical-build-proof-v1\nhead {head}\nscope mutator\n"),
            format!(
                "seeddesk-canonical-build-proof-v9\nhead {head}\nruntime-head {head}\nscope full\n"
            ),
        ] {
            let refused = written(&unknown).unwrap_err();
            assert!(format!("{refused:#}").contains("unsupported format"));
        }
        let built_with_a_scope = written(&format!(
            "{UNGATED_CANONICAL_BUILD_RECEIPT_VERSION}\nhead {head}\nruntime-head {head}\nscope full\n"
        ))
        .unwrap_err();
        assert!(format!("{built_with_a_scope:#}").contains("trailing data"));
    }

    /// Run `work` as a process of `build` would, with its compiled-in list.
    fn as_build<T>(build: &str, work: impl FnOnce() -> T) -> T {
        struct Restore(Option<String>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_JUDGING_BUILD.replace(self.0.take());
            }
        }
        let _restore = Restore(TEST_JUDGING_BUILD.replace(Some(build.to_owned())));
        work()
    }

    #[test]
    fn a_partial_release_never_becomes_a_final_proof() {
        for missing in REQUIRED_CANONICAL_BUILD_OUTPUTS {
            let (_temporary, git_common, release) = store_fixture();
            fs::remove_file(release.join(missing)).unwrap();
            let head = "b".repeat(40);
            for result in as_build(&head, || {
                [
                    retain_canonical_build(&git_common, &release, &head, &GateScope::Full),
                    retain_ungated_canonical_build(&git_common, &release, &head),
                ]
            }) {
                let error = result.unwrap_err();
                assert!(
                    format!("{error:#}").contains(&format!("omitted required artifact {missing}"))
                );
            }
            assert!(!canonical_build_store(&git_common).join(head).exists());
        }
    }

    /// Guards cross-version compatibility: older running processes still keep, open, and carry
    /// forward a newer build that removed non-controller executables, while the newer build still
    /// enforces its own output list.
    #[test]
    fn an_older_process_never_holds_a_newer_build_to_its_own_list() {
        let older = "a".repeat(40);
        let head = "b".repeat(40);
        let documentation = "c".repeat(40);
        let removed = "seeddesk-recorder";
        assert!(REQUIRED_CANONICAL_BUILD_OUTPUTS.contains(&removed));
        assert!(REQUIRED_CANONICAL_BUILD_OUTPUTS.contains(&KEPT_BUILD_CONTROLLER));
        assert_eq!(
            as_build(&older, || outputs_required_of(&head)),
            [KEPT_BUILD_CONTROLLER]
        );
        assert_eq!(
            as_build(&head, || outputs_required_of(&head)),
            REQUIRED_CANONICAL_BUILD_OUTPUTS
        );

        let (_temporary, git_common, release) = store_fixture();
        fs::remove_file(release.join(removed)).unwrap();
        as_build(&older, || {
            let retained =
                retain_canonical_build(&git_common, &release, &head, &GateScope::Full).unwrap();
            assert_eq!(retained.gated_scope(), Some(&GateScope::Full));
            drop(retained);
            let opened = CanonicalBuildProof::open(&git_common, &head)
                .unwrap()
                .expect("the older reader opens what the older manager kept");
            assert!(opened
                .artifact_store_paths()
                .unwrap()
                .iter()
                .all(|(name, _)| name != removed));
            drop(opened);
            let carried =
                retain_unchanged_canonical_build(&git_common, &head, &documentation).unwrap();
            assert_eq!(carried.runtime_head_oid(), head);
        });
        for kept in [&head, &documentation] {
            let error = as_build(&head, || CanonicalBuildProof::open(&git_common, kept))
                .expect_err("the build's own list names the missing output");
            assert!(
                format!("{error:#}")
                    .contains(&format!("omitted required release output {removed}")),
                "{error:#}"
            );
        }
    }

    /// What every version agrees on still refuses a broken build, whichever
    /// process judges it: no controller, two identities, nothing executable.
    #[test]
    fn an_older_process_still_refuses_a_broken_newer_build() {
        let older = "a".repeat(40);
        let head = "b".repeat(40);
        let refused = |git_common: &Path, release: &Path, expected: &str| {
            as_build(&older, || {
                for result in [
                    retain_canonical_build(git_common, release, &head, &GateScope::Full),
                    retain_ungated_canonical_build(git_common, release, &head),
                ] {
                    let message = format!("{:#}", result.unwrap_err());
                    assert!(message.contains(expected), "{message}");
                }
                assert_not_retained(git_common, &head);
            });
        };

        let (_temporary, git_common, release) = store_fixture();
        fs::remove_file(release.join(KEPT_BUILD_CONTROLLER)).unwrap();
        refused(
            &git_common,
            &release,
            "omitted required artifact seeddeskctl",
        );

        let (_temporary, git_common, release) = store_fixture();
        write_stamped(&release.join("seeddesk"), &older);
        refused(&git_common, &release, "carries build identity");

        let (_temporary, git_common, release) = store_fixture();
        for entry in fs::read_dir(&release).unwrap() {
            chmod(&entry.unwrap().path(), 0o664);
        }
        refused(&git_common, &release, "contains no executable artifacts");

        // A kept entry that lost its controller answers for no build.
        let (_temporary, git_common, release) = store_fixture();
        drop(retain_canonical_build(&git_common, &release, &head, &GateScope::Full).unwrap());
        fs::remove_file(
            canonical_build_store(&git_common)
                .join(&head)
                .join(KEPT_BUILD_CONTROLLER),
        )
        .unwrap();
        let error = as_build(&older, || CanonicalBuildProof::open(&git_common, &head)).unwrap_err();
        assert!(
            format!("{error:#}").contains("omitted required release output seeddeskctl"),
            "{error:#}"
        );
    }

    #[test]
    fn release_output_every_account_could_rewrite_is_never_retained() {
        let (_temporary, git_common, release) = store_fixture();
        let head = "1".repeat(40);
        chmod(&release, 0o777);
        let error =
            retain_canonical_build(&git_common, &release, &head, &GateScope::Full).unwrap_err();
        assert!(format!("{error:#}").contains("has unsafe identity, ownership, or permissions"));

        chmod(&release, 0o775);
        chmod(&release.join("seeddesk-desktop"), 0o777);
        let error =
            retain_canonical_build(&git_common, &release, &head, &GateScope::Full).unwrap_err();
        assert!(format!("{error:#}").contains("has unsafe ownership or size"));
        assert!(!canonical_build_store(&git_common).join(head).exists());
    }

    #[track_caller]
    fn write_stamped(path: &Path, identity: &str) {
        seeddesk_atomic_file::write(
            path,
            crate::build_identity::stamped_executable_image(identity),
        )
        .unwrap();
        chmod(path, 0o775);
    }

    #[track_caller]
    fn carried_identities(proof: &CanonicalBuildProof) -> BTreeMap<OsString, Option<String>> {
        proof
            .artifact_paths()
            .unwrap()
            .into_iter()
            .map(|(name, path)| {
                let carried = stamped_build_id_of(&File::open(path).unwrap()).unwrap();
                (name, carried)
            })
            .collect()
    }

    /// Guards against stale root executables left beside a changed app by an earlier build: an
    /// app-only landing must hand over a complete runtime stamped with one identity and be refused
    /// if any executable carries another build.
    #[test]
    fn an_app_only_landing_keeps_its_complete_runtime_only_as_one_build() {
        let (_temporary, git_common, release) = store_fixture();
        let base = "7".repeat(40);
        let head = "6".repeat(40);
        let scope = GateScope::apps(["example".to_owned()]).unwrap();
        for name in ["seeddesk", "seeddesk-merge-manager", "seeddeskctl"] {
            write_stamped(&release.join(name), &base);
        }
        write_stamped(&release.join("seeddesk-app-example"), &head);

        let error = retain_canonical_build(&git_common, &release, &head, &scope).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains(&format!("carries build identity {base}, not {head}")),
            "{message}"
        );
        assert_not_retained(&git_common, &head);
        assert_eq!(
            fs::read_dir(canonical_build_store(&git_common))
                .unwrap()
                .count(),
            0,
            "a refused retention leaves nothing behind in the store"
        );

        for name in ["seeddesk", "seeddesk-merge-manager", "seeddeskctl"] {
            write_stamped(&release.join(name), &head);
        }
        let proof = retain_canonical_build(&git_common, &release, &head, &scope).unwrap();
        assert_eq!(proof.gated_scope(), Some(&scope));
        assert_eq!(proof.runtime_head_oid(), head);
        let identities = carried_identities(&proof);
        for name in [
            "seeddesk",
            "seeddesk-merge-manager",
            "seeddeskctl",
            "seeddesk-app-example",
        ] {
            assert_eq!(
                identities[OsStr::new(name)].as_deref(),
                Some(head.as_str()),
                "{name}"
            );
        }
        assert!(
            identities
                .values()
                .all(|carried| carried.as_deref().is_none_or(|carried| carried == head)),
            "{identities:?}"
        );
    }

    /// Verifies mixed-identity output is rejected for both gated and ungated builds, while a
    /// single-identity build is kept and a Markdown-only landing carries it forward under its
    /// embedded byte revision.
    #[test]
    fn a_kept_build_never_answers_with_two_identities() {
        let (_temporary, git_common, release) = store_fixture();
        let base = "4".repeat(40);
        let head = "5".repeat(40);
        write_stamped(&release.join("seeddesk-merge-manager"), &base);

        for refused in [
            retain_canonical_build(&git_common, &release, &head, &GateScope::Full),
            retain_ungated_canonical_build(&git_common, &release, &head),
        ] {
            let message = format!("{:#}", refused.unwrap_err());
            assert!(message.contains("carries build identity"), "{message}");
        }
        assert_not_retained(&git_common, &head);

        drop(retain_canonical_build(&git_common, &release, &base, &GateScope::Full).unwrap());
        let carried = retain_unchanged_canonical_build(&git_common, &base, &head).unwrap();
        assert_eq!(carried.runtime_head_oid(), base);
        assert_eq!(
            carried_identities(&carried)[OsStr::new("seeddesk-merge-manager")].as_deref(),
            Some(base.as_str())
        );
    }

    #[test]
    fn the_catalog_adapter_answers_with_its_catalog_and_build() {
        let temporary = tempfile::tempdir().unwrap();
        let head = "6".repeat(40);
        let catalog = RepositoryCatalog {
            schema: crate::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
            build_id: head.clone(),
            applications: vec![crate::desktop_protocol::RepositoryApplication {
                id: "example".to_owned(),
                repository: None,
                title: "Example".to_owned(),
                description: "Changed example app".to_owned(),
                keywords: Vec::new(),
                locales: Default::default(),
                artifact: "app-example".to_owned(),
                icon_png: Vec::new(),
                width: 640,
                height: 480,
                background: false,
                open_path: false,
                command_argv: false,
                xwayland: false,
                type_ahead: false,
                noninteractive: false,
                unlisted: false,
                open_types: Vec::new(),
                open_extensions: Vec::new(),
                places: Vec::new(),
                capabilities: Default::default(),
            }],
        };
        let adapter = temporary.path().join("seeddesk-app-catalog");
        seeddesk_atomic_file::write(
            &adapter,
            repository_catalog_executable_bytes(&catalog).unwrap(),
        )
        .unwrap();
        chmod(&adapter, 0o700);
        let catalog_output = std::process::Command::new(&adapter)
            .arg("--seeddesk-app-catalog")
            .output()
            .unwrap();
        assert!(catalog_output.status.success());
        assert_eq!(
            serde_json::from_slice::<RepositoryCatalog>(&catalog_output.stdout).unwrap(),
            catalog
        );
        let catalog_build = std::process::Command::new(&adapter)
            .arg("--seeddesk-build-id")
            .output()
            .unwrap();
        assert!(catalog_build.status.success());
        assert_eq!(
            String::from_utf8(catalog_build.stdout).unwrap().trim(),
            head
        );
    }

    #[test]
    fn pruning_keeps_only_the_exact_canonical_commit() {
        let (_temporary, git_common, release) = store_fixture();
        let old = "c".repeat(40);
        let current = "d".repeat(40);
        drop(retain_canonical_build(&git_common, &release, &old, &GateScope::Mutator).unwrap());
        drop(retain_canonical_build(&git_common, &release, &current, &GateScope::Full).unwrap());
        prune_canonical_builds(&git_common, &current).unwrap();
        assert_not_retained(&git_common, &old);
        assert!(CanonicalBuildProof::open(&git_common, &current)
            .unwrap()
            .is_some());
    }

    #[test]
    fn an_open_proof_leases_its_files_until_the_copy_finishes() {
        let (_temporary, git_common, release) = store_fixture();
        let old = "1".repeat(40);
        let current = "2".repeat(40);
        drop(retain_canonical_build(&git_common, &release, &old, &GateScope::Full).unwrap());
        drop(retain_canonical_build(&git_common, &release, &current, &GateScope::Full).unwrap());

        let reader = CanonicalBuildProof::open(&git_common, &old)
            .unwrap()
            .expect("the old accepted runtime remains available before pruning");
        let lock_path = git_common.join(CANONICAL_BUILD_STORE_LOCK_RELATIVE);
        let writer = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&lock_path)
            .unwrap();
        let writer = match HeldFlock::acquire(
            writer,
            LockMode::Exclusive,
            true,
            CrossProcessLockPurpose::CanonicalBuildBaselineMutation,
        )
        .unwrap()
        {
            Err((writer, LockAttempt::Contended)) => writer,
            other => panic!(
                "pruning must not unlink a baseline while a new chat is copying it: {other:?}"
            ),
        };
        assert_eq!(
            artifact_text(&reader, "seeddesk-desktop"),
            "accepted seeddesk-desktop"
        );

        // Keep a dup'd fd alive to simulate a forked child inheriting the description, proving drop
        // unlocks explicitly rather than relying on last-fd close.
        let reader_file = reader._store_guard.as_ref().unwrap().lock.file();
        let inherited_fd = unsafe { libc::dup(reader_file.as_raw_fd()) };
        assert!(inherited_fd >= 0, "duplicate baseline lease descriptor");
        let inherited = unsafe { File::from_raw_fd(inherited_fd) };
        let mut inheritor = std::process::Command::new("/bin/sleep")
            .arg("infinity")
            .spawn()
            .unwrap();
        drop(inherited);
        drop(reader);
        // What the kernel answers about the released lease, with no holder
        // injected in its way: an offer, which only an end of every copy of
        // the description lets through at once.
        let released = crate::lock_diagnostics::contention::with_seed(None, || {
            HeldFlock::acquire(
                writer,
                LockMode::Exclusive,
                true,
                CrossProcessLockPurpose::CanonicalBuildBaselineMutation,
            )
        })
        .unwrap()
        .map(drop)
        .map_err(|(_, attempt)| attempt);
        inheritor.kill().unwrap();
        inheritor.wait().unwrap();
        assert_eq!(
            released,
            Ok(()),
            "the short baseline lease must end with the copy even when a fork inherited its descriptor"
        );

        prune_canonical_builds(&git_common, &current).unwrap();
        assert!(!canonical_build_store(&git_common).join(old).exists());
    }

    #[test]
    fn pruning_removes_an_incomplete_superseded_proof() {
        let (_temporary, git_common, release) = store_fixture();
        let old = "e".repeat(40);
        let current = "f".repeat(40);
        let store = canonical_build_store(&git_common);
        fs::create_dir(&store).unwrap();
        chmod(&store, 0o700);
        let incomplete = store.join(&old);
        fs::create_dir(&incomplete).unwrap();
        chmod(&incomplete, 0o700);
        seeddesk_atomic_file::write(incomplete.join("unfinished"), "partial").unwrap();
        drop(retain_canonical_build(&git_common, &release, &current, &GateScope::Full).unwrap());

        prune_canonical_builds(&git_common, &current).unwrap();

        assert!(!incomplete.exists());
        assert!(CanonicalBuildProof::open(&git_common, &current)
            .unwrap()
            .is_some());
    }
}
