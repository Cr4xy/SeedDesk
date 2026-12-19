//! A read-only copy of canonical's committed state, for chats to read.
//!
//! The canonical checkout may hold the person's uncommitted work, so no chat
//! sandbox is ever shown it. A chat created with a workspace has no worktree
//! of its own until it opens one, and still has to read SeedDesk: its
//! `AGENTS.md` above all. This module keeps that reading copy below the common
//! Git directory, in `seeddesk/canonical-source/`:
//!
//! - `commits/<commit>/` is one commit's complete tracked tree. It is built
//!   once in `staging/` and renamed into place whole, and it is never changed
//!   afterwards: every file and directory in it is read-only. Files the
//!   previous copy already held at the same blob are hard links to that
//!   copy's inodes, so advancing the copy writes only what changed.
//! - `current` is a symbolic link to the newest copy, replaced by a rename.
//!   A reader that resolved it keeps the commit it started on, because the
//!   copy it resolved stays in place for [`RETIRED_COPY_GRACE`] after
//!   canonical moved past it, and the latest [`RETAINED_RETIRED_COPIES`]
//!   stay regardless.
//!
//! The Mutator's guardian advances the copy whenever canonical moves, the way
//! the flake hunt's supervisor brings its worktree to canonical, and a chat
//! host makes sure a copy exists before it starts a workspace chat's agent.
//! Every refresh holds one lock, [`CrossProcessLockPurpose::CanonicalSourceCopy`];
//! ordinary readers take none. Long-lived services also retain a per-commit
//! shared pin, which retirement checks without delaying canonical publication.

use crate::{
    diagnostic_line, now_unix_ms, report_lock_contention, resolve_canonical_repository,
    shared_seeddesk_state_directory, sync_directory,
};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    clear_lock_provenance_at, publish_lock_context, publish_lock_holder_at,
    CrossProcessLockPurpose, HeldFlock, LockAttempt, LockHolderSetEntry, LockMode, LockProvenance,
};
use seeddesk_workflow::worktree_storage::removal::make_tree_removable;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

pub const CANONICAL_SOURCE_DIRECTORY_NAME: &str = "canonical-source";
const COMMITS_DIRECTORY_NAME: &str = "commits";
const STAGING_DIRECTORY_NAME: &str = "staging";
/// The link naming the newest copy. Readers resolve it once and keep the
/// commit it named.
pub const CURRENT_LINK_NAME: &str = "current";
const LOCK_NAME: &str = "copy.lock";
const HISTORY_NAME: &str = "history.json";
const CAPTURE_RETENTIONS_DIRECTORY_NAME: &str = "capture-retentions";
const MAX_CAPTURE_RETENTION_BYTES: u64 = 4096;
const HISTORY_SCHEMA: u32 = 1;
const MAX_HISTORY_BYTES: u64 = 64 * 1024;
const MAX_HISTORY_ENTRIES: usize = 64;
/// How long a copy canonical moved past stays readable, so a reader that
/// resolved `current` just before canonical moved finishes on its commit.
pub const RETIRED_COPY_GRACE: Duration = Duration::from_secs(60 * 60);
/// How many copies canonical moved past are kept whatever their age.
pub const RETAINED_RETIRED_COPIES: usize = 2;
/// The bound on one tree listing: far beyond any SeedDesk tree.
const MAX_TREE_LISTING_BYTES: usize = 64 * 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalSourceCopy {
    pub commit: String,
    pub path: PathBuf,
}

/// A service keeps this exact immutable copy until its child has been reaped.
/// The shared lease never blocks publication of a newer canonical copy.
pub struct PinnedCanonicalSource {
    pub copy: CanonicalSourceCopy,
    #[cfg_attr(not(test), allow(dead_code))]
    identity: (u64, u64),
    #[cfg_attr(not(test), allow(dead_code))]
    pin_path: PathBuf,
    _provenance: LockHolderSetEntry,
    #[cfg_attr(not(test), allow(dead_code))]
    lease: HeldFlock,
}

#[cfg(any(test, feature = "test-support"))]
impl PinnedCanonicalSource {
    /// The guardian retains the share until its direct service child is reaped.
    /// The inherited descriptor also keeps source through child cleanup after
    /// an abrupt guardian death, when no Rust drop runs in the guardian.
    #[allow(clippy::disallowed_methods)]
    pub fn share_with_service(
        &self,
    ) -> Result<(
        std::os::fd::RawFd,
        seeddesk_core::lock_diagnostics::ChildShare,
    )> {
        seeddesk_core::lock_diagnostics::publish_lock_provenance_at(
            &self.pin_path,
            CrossProcessLockPurpose::CanonicalSourceCopy,
            LockMode::Shared,
            LockProvenance::ForkInheritedProcessTreeOrigin,
        )?;
        Ok(self.lease.share_with_child())
    }

    pub fn script(&self, relative: &Path) -> Result<PathBuf> {
        ensure!(
            relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
            "a pinned source script needs a relative path without traversal"
        );
        let root = fs::symlink_metadata(&self.copy.path)?;
        ensure!(
            root.is_dir() && (root.dev(), root.ino()) == self.identity,
            "the pinned canonical source directory was replaced"
        );
        let mut path = self.copy.path.clone();
        for component in relative.components() {
            path.push(component.as_os_str());
            let metadata = fs::symlink_metadata(&path)?;
            ensure!(
                (metadata.is_dir() || metadata.is_file())
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && metadata.mode() & 0o222 == 0,
                "a pinned source script component is not immutable account-owned source"
            );
        }
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "the pinned service script is missing"
        );
        Ok(path)
    }
}

fn pin_file(directory: &Path, commit: &str) -> Result<(PathBuf, File)> {
    ensure!(is_commit(commit), "invalid canonical source pin identity");
    let pins = directory.join("pins");
    match fs::create_dir(&pins) {
        Ok(()) => fs::set_permissions(&pins, fs::Permissions::from_mode(0o700))?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    let parent = fs::symlink_metadata(&pins)?;
    ensure!(
        parent.is_dir() && parent.uid() == unsafe { libc::geteuid() } && parent.mode() & 0o077 == 0,
        "canonical source pins require a private owned directory"
    );
    let path = pins.join(format!("{commit}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.nlink() == 1
            && metadata.mode() & 0o077 == 0,
        "the canonical source pin is not a private owned regular inode"
    );
    Ok((path, file))
}

pub fn pin_canonical_source(canonical_root: &Path) -> Result<PinnedCanonicalSource> {
    refresh_canonical_source(canonical_root)?;
    let (_, common) = resolve_canonical_repository(canonical_root)?;
    let directory = canonical_source_directory(&common)?;
    let _selection = lock_copy(&directory)?;
    let copy =
        current_copy_in(&directory)?.context("canonical source disappeared before pinning")?;
    pin_copy(&directory, copy)
}

/// Retain the exact immutable program advertised by the installed service.
/// This never refreshes `current` or reconstructs a retired source. Selection
/// and the shared acquisition exclude retirement under the short copy lock.
#[cfg(any(test, feature = "test-support"))]
pub fn pin_canonical_source_program(
    canonical_root: &Path,
    program: &Path,
    expected_relative: &Path,
) -> Result<PinnedCanonicalSource> {
    ensure!(
        program.is_absolute()
            && program
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
            && !expected_relative.as_os_str().is_empty()
            && expected_relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "a service program needs its absolute immutable path and fixed relative name"
    );
    let (_, common) = resolve_canonical_repository(canonical_root)?;
    let directory = canonical_source_directory(&common)?;
    let _selection = lock_copy(&directory)?;
    let commits = directory.join(COMMITS_DIRECTORY_NAME);
    let metadata = fs::symlink_metadata(&commits)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "service programs require the trusted canonical snapshots directory"
    );
    let relative = program
        .strip_prefix(&commits)
        .context("the service program is outside canonical's immutable snapshots")?;
    let mut components = relative.components();
    let Some(Component::Normal(commit)) = components.next() else {
        bail!("the service program has no immutable snapshot identity");
    };
    let commit = commit.to_str().unwrap_or_default();
    ensure!(
        is_commit(commit) && components.as_path() == expected_relative,
        "the service program differs from its fixed helper in an immutable snapshot"
    );
    let pin = pin_copy(
        &directory,
        CanonicalSourceCopy {
            commit: commit.to_owned(),
            path: commits.join(commit),
        },
    )?;
    ensure!(
        pin.script(expected_relative)? == program,
        "the service program changed while acquiring its snapshot"
    );
    Ok(pin)
}

/// Caller retains lock_copy until the exact inode has its shared pin.
fn pin_copy(directory: &Path, copy: CanonicalSourceCopy) -> Result<PinnedCanonicalSource> {
    let metadata = fs::symlink_metadata(&copy.path)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o222 == 0,
        "canonical source pin requires an immutable owned directory"
    );
    let (path, file) = pin_file(directory, &copy.commit)?;
    // Selection and retirement share lock_copy, so an exclusive retirement
    // cannot race between selecting this inode and acquiring its shared pin.
    let lease = HeldFlock::acquire(
        file,
        LockMode::Shared,
        false,
        CrossProcessLockPurpose::CanonicalSourceCopy,
    )?
    .map_err(|_| anyhow::anyhow!("could not retain the selected canonical source"))?;
    let provenance = publish_lock_holder_at(
        &path,
        CrossProcessLockPurpose::CanonicalSourceCopy,
        LockMode::Shared,
    )?;
    Ok(PinnedCanonicalSource {
        copy,
        identity: (metadata.dev(), metadata.ino()),
        pin_path: path,
        _provenance: provenance,
        lease,
    })
}

pub fn canonical_source_directory(common: &Path) -> Result<PathBuf> {
    let shared = shared_seeddesk_state_directory(common)?;
    let directory = shared.join(CANONICAL_SOURCE_DIRECTORY_NAME);
    match fs::create_dir(&directory) {
        Ok(()) => sync_directory(&shared, "shared SeedDesk state directory")?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!("create the canonical source copy {}", directory.display())
            })
        }
    }
    crate::require_owned_real_directory(&directory, "canonical source copy")?;
    Ok(directory)
}

pub fn current_canonical_source_path(common: &Path) -> Result<PathBuf> {
    Ok(shared_seeddesk_state_directory(common)?
        .join(CANONICAL_SOURCE_DIRECTORY_NAME)
        .join(CURRENT_LINK_NAME))
}

pub fn current_canonical_source(common: &Path) -> Result<Option<CanonicalSourceCopy>> {
    let directory = shared_seeddesk_state_directory(common)?.join(CANONICAL_SOURCE_DIRECTORY_NAME);
    current_copy_in(&directory)
}

fn current_copy_in(directory: &Path) -> Result<Option<CanonicalSourceCopy>> {
    let link = directory.join(CURRENT_LINK_NAME);
    let target = match fs::read_link(&link) {
        Ok(target) => target,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read the canonical source link {}", link.display()))
        }
    };
    let mut components = target.components();
    let (Some(Component::Normal(commits)), Some(Component::Normal(commit)), None) =
        (components.next(), components.next(), components.next())
    else {
        bail!(
            "the canonical source link {} names {} rather than one copy",
            link.display(),
            target.display()
        );
    };
    let commit = commit.to_str().unwrap_or_default();
    ensure!(
        commits == COMMITS_DIRECTORY_NAME && is_commit(commit),
        "the canonical source link {} names {} rather than one copy",
        link.display(),
        target.display()
    );
    let path = directory.join(COMMITS_DIRECTORY_NAME).join(commit);
    if !path.is_dir() {
        return Ok(None);
    }
    Ok(Some(CanonicalSourceCopy {
        commit: commit.to_owned(),
        path,
    }))
}

fn is_commit(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Creates a copy only when missing (so workspace agents find `AGENTS.md`); advancing to newer
/// commits is the guardian's responsibility.
pub fn ensure_canonical_source(canonical_root: &Path) -> Result<CanonicalSourceCopy> {
    let (_, common) = resolve_canonical_repository(canonical_root)?;
    if let Some(copy) = current_canonical_source(&common)? {
        return Ok(copy);
    }
    refresh_canonical_source(canonical_root)
}

pub fn refresh_canonical_source(canonical_root: &Path) -> Result<CanonicalSourceCopy> {
    let (canonical_root, common) = resolve_canonical_repository(canonical_root)?;
    let directory = canonical_source_directory(&common)?;
    let observed = match read_head_without_git(&common) {
        Some(commit) => commit,
        None => canonical_head(&canonical_root)?,
    };
    if let Some(current) = current_copy_in(&directory)? {
        if current.commit == observed {
            return Ok(current);
        }
    }
    let _lock = lock_copy(&directory)?;
    // Whoever held the lock before may have brought it there already, and
    // canonical may have moved while this waited.
    let head = canonical_head(&canonical_root)?;
    let current = current_copy_in(&directory)?;
    if let Some(current) = current.as_ref().filter(|copy| copy.commit == head) {
        return Ok(current.clone());
    }
    let copy = build_copy(
        &canonical_root,
        &common,
        &directory,
        &head,
        current.as_ref(),
    )?;
    swap_current(&directory, &copy, current.as_ref())?;
    if let Err(error) = retire_old_copies(&directory, &copy.commit) {
        // A copy that could not be retired costs disk, never a reader.
        let _ = diagnostic_line(format!(
            "mutator_canonical_source_retirement_failed reason={}\n",
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    }
    let _ = diagnostic_line(format!(
        "mutator_canonical_source_advanced commit={}\n",
        copy.commit
    ));
    Ok(copy)
}

fn canonical_head(canonical_root: &Path) -> Result<String> {
    let head = crate::checkout_git_stdout(
        canonical_root,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        "read canonical's committed HEAD for its source copy",
    )?
    .trim()
    .to_owned();
    ensure!(is_commit(&head), "canonical's HEAD is not a commit");
    Ok(head)
}

/// Fast-path `HEAD` read without spawning `git` on every common-dir watch event; returns `None` to
/// fall back to Git on symref chains or non-loose/packed refs.
pub fn read_head_without_git(common: &Path) -> Option<String> {
    let read = |path: &Path| -> Option<String> {
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() > 4096 {
            return None;
        }
        fs::read_to_string(path).ok()
    };
    let head = read(&common.join("HEAD"))?;
    let head = head.trim();
    if is_commit(head) {
        return Some(head.to_owned());
    }
    let reference = head.strip_prefix("ref: ")?.trim();
    if !reference.starts_with("refs/heads/")
        || reference
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".." || part.starts_with('.'))
    {
        return None;
    }
    if let Some(loose) = read(&common.join(reference)) {
        let loose = loose.trim();
        return is_commit(loose).then(|| loose.to_owned());
    }
    let packed = fs::read_to_string(common.join("packed-refs")).ok()?;
    packed.lines().find_map(|line| {
        let (oid, name) = line.split_once(' ')?;
        (name == reference && is_commit(oid)).then(|| oid.to_owned())
    })
}

fn lock_copy(directory: &Path) -> Result<HeldFlock> {
    let path = directory.join(LOCK_NAME);
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("open the canonical source lock {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
        "the canonical source lock {} is not a private owned regular file",
        path.display()
    );
    let purpose = CrossProcessLockPurpose::CanonicalSourceCopy;
    let mut contention_reported = false;
    loop {
        match HeldFlock::acquire(file, LockMode::Exclusive, !contention_reported, purpose)
            .context("coordinate the canonical source copy")?
        {
            Ok(lock) => {
                publish_lock_context(
                    lock.file(),
                    purpose,
                    LockMode::Exclusive,
                    LockProvenance::ExclusiveAcquisition,
                )
                .context("publish the canonical source copy acquisition")?;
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

/// One entry of a commit's tree, as `git ls-tree -r` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeEntry {
    mode: String,
    object: String,
}

fn tree_listing(canonical_root: &Path, commit: &str) -> Result<BTreeMap<String, TreeEntry>> {
    let mut command = seeddesk_agent_git::own_repository_git(canonical_root)?;
    command
        .arg("--no-optional-locks")
        .args(["ls-tree", "-r", "-z", "--full-tree", commit]);
    let output = crate::bounded_command_output(
        &mut command,
        "list the tree of canonical's commit for its source copy",
        GIT_TIMEOUT,
        MAX_TREE_LISTING_BYTES,
    )?;
    ensure!(
        output.status.success(),
        "list the tree of canonical's commit {commit} failed with {}",
        output.status
    );
    let listing = String::from_utf8(output.stdout).context("git ls-tree returned non-UTF-8")?;
    let mut entries = BTreeMap::new();
    for record in listing.split_terminator('\0') {
        let (header, path) = record
            .split_once('\t')
            .context("git ls-tree returned a malformed record")?;
        let mut fields = header.split(' ');
        let (Some(mode), Some(_kind), Some(object), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            bail!("git ls-tree returned a malformed record");
        };
        ensure!(
            !path.is_empty()
                && Path::new(path)
                    .components()
                    .all(|component| matches!(component, Component::Normal(_))),
            "canonical's tree names an unsafe path"
        );
        entries.insert(
            path.to_owned(),
            TreeEntry {
                mode: mode.to_owned(),
                object: object.to_owned(),
            },
        );
    }
    Ok(entries)
}

fn build_copy(
    canonical_root: &Path,
    common: &Path,
    directory: &Path,
    commit: &str,
    previous: Option<&CanonicalSourceCopy>,
) -> Result<CanonicalSourceCopy> {
    let commits = directory.join(COMMITS_DIRECTORY_NAME);
    let destination = commits.join(commit);
    if destination.is_dir() {
        return Ok(CanonicalSourceCopy {
            commit: commit.to_owned(),
            path: destination,
        });
    }
    for path in [&commits, &directory.join(STAGING_DIRECTORY_NAME)] {
        if let Err(error) = fs::create_dir(path) {
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error).with_context(|| format!("create {}", path.display()));
            }
        }
    }
    // A staging directory left by a refresh that died is nobody's: the lock
    // this holds is the only way to be building one.
    remove_stale_staging(directory)?;
    let staging = directory
        .join(STAGING_DIRECTORY_NAME)
        .join(format!("{commit}-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&staging)
        .with_context(|| format!("create the copy's staging {}", staging.display()))?;
    // Build inside commits/ because moving a read-only dir across parents needs write perm on it,
    // whereas a same-dir rename does not.
    let tree = commits.join(format!(".building-{}", uuid::Uuid::new_v4().simple()));
    let built = (|| -> Result<()> {
        fs::create_dir(&tree)?;
        let entries = tree_listing(canonical_root, commit)?;
        let previous_entries = previous.and_then(|copy| {
            tree_listing(canonical_root, &copy.commit)
                .ok()
                .map(|e| (copy, e))
        });
        let mut written = Vec::new();
        for (path, entry) in &entries {
            let linked = previous_entries
                .as_ref()
                .filter(|(_, previous)| previous.get(path) == Some(entry))
                .filter(|_| matches!(entry.mode.as_str(), "100644" | "100755"))
                .is_some_and(|(copy, _)| {
                    let target = tree.join(path);
                    target
                        .parent()
                        .is_some_and(|parent| fs::create_dir_all(parent).is_ok())
                        && fs::hard_link(copy.path.join(path), &target).is_ok()
                });
            if !linked {
                written.push(path.as_str());
            }
        }
        if !written.is_empty() {
            let index = staging.join("index");
            let mut read_tree = Command::new("git");
            read_tree
                .env("GIT_INDEX_FILE", &index)
                .arg("--git-dir")
                .arg(common)
                .args(["read-tree", commit]);
            crate::command_stdout(
                &mut read_tree,
                "read canonical's tree into the copy's index",
            )?;
            let mut paths = Vec::new();
            for path in &written {
                paths.extend_from_slice(path.as_bytes());
                paths.push(0);
            }
            let mut checkout = Command::new("git");
            checkout
                .env("GIT_INDEX_FILE", &index)
                .arg("--git-dir")
                .arg(common)
                .arg("--work-tree")
                .arg(&tree)
                .args(["checkout-index", "--force", "--stdin", "-z"]);
            crate::command_stdout_with_input(
                &mut checkout,
                "write canonical's changed files into its source copy",
                &paths,
                GIT_TIMEOUT,
            )?;
        }
        make_read_only(&tree)?;
        fs::rename(&tree, &destination).with_context(|| {
            format!(
                "publish the canonical source copy {}",
                destination.display()
            )
        })?;
        sync_directory(&commits, "canonical source copies")
    })();
    let _ = fs::remove_dir_all(&staging);
    if built.is_err() && tree.exists() {
        // A tree that never became a copy is nobody's.
        let _ = make_tree_removable(&tree)
            .and_then(|()| fs::remove_dir_all(&tree).context("remove an unfinished copy"));
    }
    built?;
    Ok(CanonicalSourceCopy {
        commit: commit.to_owned(),
        path: destination,
    })
}

fn remove_stale_staging(directory: &Path) -> Result<()> {
    let staging = directory.join(STAGING_DIRECTORY_NAME);
    for entry in fs::read_dir(&staging).with_context(|| format!("list {}", staging.display()))? {
        let path = entry?.path();
        make_tree_removable(&path)?;
        fs::remove_dir_all(&path).with_context(|| format!("remove {}", path.display()))?;
    }
    let commits = directory.join(COMMITS_DIRECTORY_NAME);
    for entry in fs::read_dir(&commits).with_context(|| format!("list {}", commits.display()))? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(".building-"))
        {
            let path = entry.path();
            make_tree_removable(&path)?;
            fs::remove_dir_all(&path).with_context(|| format!("remove {}", path.display()))?;
        }
    }
    Ok(())
}

/// Take write permission away from every file and directory below `root`,
/// children before their directory. A file linked from an earlier copy is
/// already read-only and is left untouched.
fn make_read_only(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root).with_context(|| format!("list {}", root.display()))? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            make_read_only(&path)?;
        } else if metadata.is_file() && metadata.mode() & 0o222 != 0 {
            fs::set_permissions(&path, fs::Permissions::from_mode(metadata.mode() & 0o555))?;
        }
    }
    fs::set_permissions(root, fs::Permissions::from_mode(0o555))
        .with_context(|| format!("make {} read-only", root.display()))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct History {
    schema: u32,
    /// Copies canonical moved past, oldest first, with when it did.
    retired: Vec<RetiredCopy>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RetiredCopy {
    commit: String,
    retired_unix_ms: u64,
}

fn read_history(directory: &Path) -> History {
    let path = directory.join(HISTORY_NAME);
    let Ok(bytes) = crate::read_bounded_owned_file(&path, MAX_HISTORY_BYTES, "copy history") else {
        return History {
            schema: HISTORY_SCHEMA,
            retired: Vec::new(),
        };
    };
    serde_json::from_slice::<History>(&bytes)
        .ok()
        .filter(|history| history.schema == HISTORY_SCHEMA)
        .unwrap_or(History {
            schema: HISTORY_SCHEMA,
            retired: Vec::new(),
        })
}

fn swap_current(
    directory: &Path,
    copy: &CanonicalSourceCopy,
    previous: Option<&CanonicalSourceCopy>,
) -> Result<()> {
    if let Some(previous) = previous.filter(|previous| previous.commit != copy.commit) {
        let mut history = read_history(directory);
        history
            .retired
            .retain(|retired| retired.commit != copy.commit);
        history.retired.push(RetiredCopy {
            commit: previous.commit.clone(),
            retired_unix_ms: now_unix_ms(),
        });
        let excess = history.retired.len().saturating_sub(MAX_HISTORY_ENTRIES);
        history.retired.drain(..excess);
        seeddesk_atomic_file::write(
            directory.join(HISTORY_NAME),
            serde_json::to_vec(&history).context("encode the copy history")?,
        )
        .context("record the copy canonical moved past")?;
    }
    let staged = directory.join(format!(
        ".{CURRENT_LINK_NAME}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::os::unix::fs::symlink(
        Path::new(COMMITS_DIRECTORY_NAME).join(&copy.commit),
        &staged,
    )
    .with_context(|| format!("stage the canonical source link {}", staged.display()))?;
    if let Err(error) = fs::rename(&staged, directory.join(CURRENT_LINK_NAME)) {
        let _ = fs::remove_file(&staged);
        return Err(error).context("point the canonical source link at the new copy");
    }
    sync_directory(directory, "canonical source copy")
}

/// Preserve graph consumers while no central process owns their kernel pins.
fn capture_retains_copy(directory: &Path, commit: &str, copy: &Path) -> Result<bool> {
    let root = directory.join(CAPTURE_RETENTIONS_DIRECTORY_NAME);
    let retained = root.join(commit);
    for path in [&root, &retained] {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o077 == 0,
            "capture source retention needs a private owned directory"
        );
    }
    let source = fs::symlink_metadata(copy)?;
    if let Some(entry) = fs::read_dir(&retained)?.next() {
        let entry = entry?;
        let name = entry.file_name();
        let identity = name
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .context("capture source retention has an unknown record")?;
        ensure!(
            identity.len() == 64
                && identity
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
            "capture source retention has an invalid identity"
        );
        let metadata = fs::symlink_metadata(entry.path())?;
        ensure!(
            metadata.is_file() && metadata.nlink() == 1 && metadata.mode() & 0o077 == 0,
            "capture source retention is not a private regular record"
        );
        let bytes = crate::read_bounded_owned_file(
            &entry.path(),
            MAX_CAPTURE_RETENTION_BYTES,
            "capture source retention",
        )?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        ensure!(
            value["schema_version"] == 1
                && value["commit"] == commit
                && value["capture"]["kind"] == "diagnostic-capture"
                && value["capture"]["identity"] == identity
                && value["capture"]["payload_sha256"] == identity
                && value["source"]["device"].as_u64() == Some(source.dev())
                && value["source"]["inode"].as_u64() == Some(source.ino()),
            "capture source retention differs from its immutable copy"
        );
        let program = fs::symlink_metadata(copy.join("scripts/scheduler_diagnostic_source.py"))?;
        let checksum = value["program_binding"]["sha256"]
            .as_str()
            .unwrap_or_default();
        ensure!(
            program.is_file()
                && program.uid() == unsafe { libc::geteuid() }
                && program.mode() & 0o222 == 0
                && value["program_binding"]["device"].as_u64() == Some(program.dev())
                && value["program_binding"]["inode"].as_u64() == Some(program.ino())
                && checksum.len() == 64
                && checksum
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
            "capture source retention lost its immutable helper"
        );
        // One valid durable hold is enough. Malformed evidence refuses cleanup;
        // process death never turns a live capture graph into an unheld copy.
        return Ok(true);
    }
    Ok(false)
}

/// Remove copies beyond the grace/recent limits only after both live pins and
/// durable capture consumers have released them.
fn retire_old_copies(directory: &Path, current: &str) -> Result<()> {
    let history = read_history(directory);
    let now = now_unix_ms();
    let grace = u64::try_from(RETIRED_COPY_GRACE.as_millis()).unwrap_or(u64::MAX);
    let recent: Vec<&str> = history
        .retired
        .iter()
        .rev()
        .take(RETAINED_RETIRED_COPIES)
        .map(|retired| retired.commit.as_str())
        .collect();
    let commits = directory.join(COMMITS_DIRECTORY_NAME);
    for entry in fs::read_dir(&commits).with_context(|| format!("list {}", commits.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(commit) = name.to_str() else {
            continue;
        };
        if !is_commit(commit) || commit == current || recent.contains(&commit) {
            continue;
        }
        let retired_at = history
            .retired
            .iter()
            .rev()
            .find(|retired| retired.commit == commit)
            .map(|retired| retired.retired_unix_ms);
        let since = match retired_at {
            Some(retired_at) => retired_at,
            None => entry
                .metadata()?
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(now, |since| {
                    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
                }),
        };
        if now.saturating_sub(since) < grace {
            continue;
        }
        if capture_retains_copy(directory, commit, &entry.path())? {
            continue;
        }
        let (pin_path, file) = pin_file(directory, commit)?;
        let retirement = match HeldFlock::acquire(
            file,
            LockMode::Exclusive,
            true,
            CrossProcessLockPurpose::CanonicalSourceCopy,
        )? {
            Ok(lease) => lease,
            Err((_, LockAttempt::Contended | LockAttempt::Interrupted)) => continue,
            Err(_) => continue,
        };
        publish_lock_context(
            retirement.file(),
            CrossProcessLockPurpose::CanonicalSourceCopy,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
        )
        .with_context(|| format!("publish canonical source retirement {}", pin_path.display()))?;
        clear_lock_provenance_at(&pin_path)?;
        let path = entry.path();
        make_tree_removable(&path)?;
        fs::remove_dir_all(&path)
            .with_context(|| format!("retire the canonical source copy {}", path.display()))?;
    }
    Ok(())
}

/// Watches common Git dir and `refs/heads` (where Git atomically renames updated loose refs,
/// `HEAD`, and `packed-refs`); errors are logged and retried on next change without crashing the
/// guardian.
pub fn keep_canonical_source_current(canonical_root: PathBuf) {
    let common = match resolve_canonical_repository(&canonical_root) {
        Ok((_, common)) => common,
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_canonical_source_keeper_stopped reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            return;
        }
    };
    loop {
        // Watching starts before the look, so a move between the two wakes
        // the next wait.
        let changes = match watch_canonical_references(&common) {
            Ok(changes) => changes,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_canonical_source_keeper_stopped reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                return;
            }
        };
        if let Err(error) = refresh_canonical_source(&canonical_root) {
            let _ = diagnostic_line(format!(
                "mutator_canonical_source_refresh_failed reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        if changes.wait(&seeddesk_wait::Forever).is_err() {
            return;
        }
    }
}

pub fn watch_canonical_references(common: &Path) -> io::Result<seeddesk_wait::Changes> {
    let changes = seeddesk_wait::Changes::of(common)?;
    let heads = common.join("refs/heads");
    if heads.is_dir() {
        changes.watch(&heads)?;
    }
    if let Some(reference) = fs::read_to_string(common.join("HEAD"))
        .ok()
        .and_then(|head| head.trim().strip_prefix("ref: ").map(str::to_owned))
    {
        if let Some(parent) = common
            .join(reference)
            .parent()
            .filter(|parent| parent.is_dir())
        {
            changes.watch(parent)?;
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::{net::UnixListener, process::CommandExt};
    use std::process::Command;

    fn git(directory: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(repository: &Path, message: &str) -> String {
        git(repository, &["add", "-A"]);
        git(
            repository,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-q",
                "-m",
                message,
            ],
        );
        git(repository, &["rev-parse", "HEAD"])
    }

    fn repository() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("SeedDesk");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        seeddesk_atomic_file::write(root.join("AGENTS.md"), "read me first\n").unwrap();
        fs::create_dir_all(root.join("scripts")).unwrap();
        seeddesk_atomic_file::write(root.join("scripts/run.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(
            root.join("scripts/run.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        commit(&root, "first");
        let root = fs::canonicalize(&root).unwrap();
        let common = fs::canonicalize(root.join(".git")).unwrap();
        (temporary, root, common)
    }

    #[test]
    fn a_copy_is_the_commit_read_only_and_reachable_through_current() {
        let (_temporary, root, common) = repository();
        let head = git(&root, &["rev-parse", "HEAD"]);
        let copy = refresh_canonical_source(&root).unwrap();
        assert_eq!(copy.commit, head);
        let current = current_canonical_source_path(&common).unwrap();
        assert_eq!(
            fs::read_to_string(current.join("AGENTS.md")).unwrap(),
            "read me first\n"
        );
        let script = fs::metadata(current.join("scripts/run.sh")).unwrap();
        assert_eq!(script.mode() & 0o777, 0o555);
        let agents = fs::metadata(current.join("AGENTS.md")).unwrap();
        assert_eq!(agents.mode() & 0o777, 0o444);
        assert_eq!(
            fs::metadata(&copy.path).unwrap().mode() & 0o777,
            0o555,
            "a copy's directories must not be writable either"
        );
        assert!(!current.join(".git").exists());
    }

    #[test]
    fn uncommitted_canonical_work_never_reaches_the_copy() {
        let (_temporary, root, common) = repository();
        seeddesk_atomic_file::write(root.join("AGENTS.md"), "the person's unsaved draft\n")
            .unwrap();
        seeddesk_atomic_file::write(root.join("untracked.txt"), "private\n").unwrap();
        refresh_canonical_source(&root).unwrap();
        let current = current_canonical_source_path(&common).unwrap();
        assert_eq!(
            fs::read_to_string(current.join("AGENTS.md")).unwrap(),
            "read me first\n"
        );
        assert!(!current.join("untracked.txt").exists());
    }

    #[test]
    fn advancing_links_unchanged_files_and_keeps_the_reader_on_its_commit() {
        let (_temporary, root, common) = repository();
        let first = refresh_canonical_source(&root).unwrap();
        let reader = fs::canonicalize(current_canonical_source_path(&common).unwrap()).unwrap();
        seeddesk_atomic_file::write(root.join("AGENTS.md"), "read me second\n").unwrap();
        let second_commit = commit(&root, "second");
        let second = refresh_canonical_source(&root).unwrap();
        assert_eq!(second.commit, second_commit);
        assert_ne!(first.path, second.path);
        assert_eq!(
            fs::read_to_string(reader.join("AGENTS.md")).unwrap(),
            "read me first\n",
            "a reader keeps the commit it started on"
        );
        assert_eq!(
            fs::read_to_string(
                current_canonical_source_path(&common)
                    .unwrap()
                    .join("AGENTS.md")
            )
            .unwrap(),
            "read me second\n"
        );
        let unchanged_before = fs::metadata(first.path.join("scripts/run.sh")).unwrap();
        let unchanged_after = fs::metadata(second.path.join("scripts/run.sh")).unwrap();
        assert_eq!(
            unchanged_before.ino(),
            unchanged_after.ino(),
            "an unchanged file is linked from the previous copy rather than written again"
        );
        let changed_before = fs::metadata(first.path.join("AGENTS.md")).unwrap();
        let changed_after = fs::metadata(second.path.join("AGENTS.md")).unwrap();
        assert_ne!(changed_before.ino(), changed_after.ino());
    }

    #[test]
    fn copies_canonical_moved_past_long_ago_are_retired_and_recent_ones_kept() {
        let (_temporary, root, common) = repository();
        let mut copies = vec![refresh_canonical_source(&root).unwrap()];
        for round in 0..4 {
            seeddesk_atomic_file::write(root.join("AGENTS.md"), format!("round {round}\n"))
                .unwrap();
            commit(&root, &format!("round {round}"));
            copies.push(refresh_canonical_source(&root).unwrap());
        }
        assert!(copies.iter().all(|copy| copy.path.is_dir()));
        let directory = canonical_source_directory(&common).unwrap();
        let mut history = read_history(&directory);
        for retired in &mut history.retired {
            retired.retired_unix_ms = 1;
        }
        seeddesk_atomic_file::write(
            directory.join(HISTORY_NAME),
            serde_json::to_vec(&history).unwrap(),
        )
        .unwrap();
        seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
            retire_old_copies(&directory, &copies[4].commit).unwrap();
        });
        assert!(copies[4].path.is_dir(), "the current copy is never retired");
        assert!(copies[3].path.is_dir() && copies[2].path.is_dir());
        assert!(!copies[1].path.exists() && !copies[0].path.exists());
    }

    #[test]
    fn capture_retention_survives_process_pins_and_refuses_damaged_evidence() {
        let (_temporary, root, common) = repository();
        seeddesk_atomic_file::write(
            root.join("scripts/scheduler_diagnostic_source.py"),
            "# capture fixture\n",
        )
        .unwrap();
        commit(&root, "capture helper");
        let pin = pin_canonical_source(&root).unwrap();
        let copy = pin.copy.clone();
        let source = fs::metadata(&copy.path).unwrap();
        let program = fs::metadata(
            pin.script(Path::new("scripts/scheduler_diagnostic_source.py"))
                .unwrap(),
        )
        .unwrap();
        let directory = canonical_source_directory(&common).unwrap();
        let retentions = directory.join(CAPTURE_RETENTIONS_DIRECTORY_NAME);
        fs::create_dir(&retentions).unwrap();
        fs::set_permissions(&retentions, fs::Permissions::from_mode(0o700)).unwrap();
        let retained = retentions.join(&copy.commit);
        fs::create_dir(&retained).unwrap();
        fs::set_permissions(&retained, fs::Permissions::from_mode(0o700)).unwrap();
        let record = |identity: &str| {
            serde_json::json!({
                "schema_version": 1, "commit": copy.commit,
                "capture": {"kind": "diagnostic-capture", "identity": identity, "payload_sha256": identity},
                "source": {"device": source.dev(), "inode": source.ino()},
                "program_binding": {"device": program.dev(), "inode": program.ino(), "sha256": "c".repeat(64)}
            })
        };
        let first = retained.join(format!("{}.json", "a".repeat(64)));
        let second = retained.join(format!("{}.json", "b".repeat(64)));
        for (path, identity) in [(&first, "a".repeat(64)), (&second, "b".repeat(64))] {
            seeddesk_atomic_file::write(path, serde_json::to_vec(&record(&identity)).unwrap())
                .unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        for round in 0..4 {
            seeddesk_atomic_file::write(root.join("AGENTS.md"), format!("new {round}\n")).unwrap();
            commit(&root, &format!("new {round}"));
            refresh_canonical_source(&root).unwrap();
        }
        let current = current_copy_in(&directory).unwrap().unwrap();
        let mut history = read_history(&directory);
        for retired in &mut history.retired {
            retired.retired_unix_ms = 1;
        }
        seeddesk_atomic_file::write(
            directory.join(HISTORY_NAME),
            serde_json::to_vec(&history).unwrap(),
        )
        .unwrap();
        drop(pin);
        let retire = || {
            seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
                retire_old_copies(&directory, &current.commit)
            })
        };
        retire().unwrap();
        assert!(
            copy.path.is_dir(),
            "durable graph consumers survive the central process"
        );
        fs::remove_file(first).unwrap();
        retire().unwrap();
        assert!(copy.path.is_dir(), "each independent capture must settle");
        let mut damaged = record(&"b".repeat(64));
        damaged["source"]["inode"] = serde_json::json!(source.ino() + 1);
        seeddesk_atomic_file::write(&second, serde_json::to_vec(&damaged).unwrap()).unwrap();
        fs::set_permissions(&second, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(
            retire().is_err(),
            "damaged custody is not permission to retire"
        );
        assert!(copy.path.is_dir());
        fs::remove_file(second).unwrap();
        retire().unwrap();
        assert!(
            !copy.path.exists(),
            "settled consumers permit ordinary retirement"
        );
    }

    #[test]
    fn service_pin_keeps_its_exact_snapshot_while_canonical_advances_and_retires() {
        let (_temporary, root, common) = repository();
        let pinned = pin_canonical_source(&root).unwrap();
        let original = pinned.script(Path::new("AGENTS.md")).unwrap();
        for round in 0..4 {
            seeddesk_atomic_file::write(root.join("AGENTS.md"), format!("new {round}\n")).unwrap();
            commit(&root, &format!("new {round}"));
            refresh_canonical_source(&root).unwrap();
        }
        assert_eq!(fs::read_to_string(&original).unwrap(), "read me first\n");
        let directory = canonical_source_directory(&common).unwrap();
        let current = current_copy_in(&directory).unwrap().unwrap();
        let mut history = read_history(&directory);
        for retired in &mut history.retired {
            retired.retired_unix_ms = 1;
        }
        seeddesk_atomic_file::write(
            directory.join(HISTORY_NAME),
            serde_json::to_vec(&history).unwrap(),
        )
        .unwrap();
        seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
            retire_old_copies(&directory, &current.commit).unwrap();
        });
        assert!(
            original.is_file(),
            "the running service retains its whole source"
        );
        let path = pinned.copy.path.clone();
        drop(pinned);
        seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
            retire_old_copies(&directory, &current.commit).unwrap();
        });
        assert!(
            !path.exists(),
            "ending the service makes its old source eligible for retirement"
        );
    }

    #[test]
    fn capture_pin_selects_the_advertised_snapshot_and_outlives_service_restart() {
        let (_temporary, root, common) = repository();
        let service = pin_canonical_source(&root).unwrap();
        let relative = Path::new("scripts/run.sh");
        let program = service.script(relative).unwrap();
        seeddesk_atomic_file::write(root.join("AGENTS.md"), "next service\n").unwrap();
        commit(&root, "next service");
        let next = refresh_canonical_source(&root).unwrap();
        let capture = pin_canonical_source_program(&root, &program, relative).unwrap();
        assert_eq!(capture.copy.commit, service.copy.commit);
        assert_ne!(capture.copy.commit, next.commit);
        drop(service);
        for round in 0..4 {
            seeddesk_atomic_file::write(root.join("AGENTS.md"), format!("new {round}\n")).unwrap();
            commit(&root, &format!("new {round}"));
            refresh_canonical_source(&root).unwrap();
        }
        let directory = canonical_source_directory(&common).unwrap();
        let current = current_copy_in(&directory).unwrap().unwrap();
        let mut history = read_history(&directory);
        for retired in &mut history.retired {
            retired.retired_unix_ms = 1;
        }
        seeddesk_atomic_file::write(
            directory.join(HISTORY_NAME),
            serde_json::to_vec(&history).unwrap(),
        )
        .unwrap();
        seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
            retire_old_copies(&directory, &current.commit).unwrap();
        });
        assert!(capture.script(relative).unwrap().is_file());
        let path = capture.copy.path.clone();
        drop(capture);
        seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
            retire_old_copies(&directory, &current.commit).unwrap();
        });
        assert!(!path.exists());
        assert!(pin_canonical_source_program(&root, &program, relative).is_err());
    }

    #[test]
    fn capture_pin_refuses_checkout_current_traversal_and_replaced_snapshots() {
        let (_temporary, root, common) = repository();
        let service = pin_canonical_source(&root).unwrap();
        let relative = Path::new("scripts/run.sh");
        let program = service.script(relative).unwrap();
        assert!(pin_canonical_source_program(&root, &root.join(relative), relative).is_err());
        assert!(pin_canonical_source_program(
            &root,
            &current_canonical_source_path(&common)
                .unwrap()
                .join(relative),
            relative,
        )
        .is_err());
        assert!(pin_canonical_source_program(&root, &program, Path::new("AGENTS.md")).is_err());
        assert!(
            pin_canonical_source_program(&root, &program, Path::new("scripts/../AGENTS.md"))
                .is_err()
        );
        assert!(pin_canonical_source_program(
            &root,
            &service.copy.path.join("scripts/missing.py"),
            Path::new("scripts/missing.py")
        )
        .is_err());
        let capture = pin_canonical_source_program(&root, &program, relative).unwrap();
        let original = service.copy.path.with_extension("original");
        fs::rename(&service.copy.path, &original).unwrap();
        fs::create_dir(&service.copy.path).unwrap();
        assert!(capture.script(relative).is_err());
        assert!(pin_canonical_source_program(&root, &program, relative).is_err());
        fs::remove_dir(&service.copy.path).unwrap();
        fs::rename(original, &service.copy.path).unwrap();
        assert!(capture.script(relative).is_ok());
    }

    #[test]
    fn service_pin_refuses_snapshot_replacement_and_source_traversal() {
        let (_temporary, root, _common) = repository();
        let pinned = pin_canonical_source(&root).unwrap();
        assert!(pinned.script(Path::new("../AGENTS.md")).is_err());
        let original = pinned.copy.path.with_extension("original");
        fs::rename(&pinned.copy.path, &original).unwrap();
        fs::create_dir(&pinned.copy.path).unwrap();
        seeddesk_atomic_file::write(pinned.copy.path.join("AGENTS.md"), b"replacement").unwrap();
        assert!(pinned.script(Path::new("AGENTS.md")).is_err());
        fs::remove_file(pinned.copy.path.join("AGENTS.md")).unwrap();
        fs::remove_dir(&pinned.copy.path).unwrap();
        fs::rename(original, &pinned.copy.path).unwrap();
        assert!(pinned.script(Path::new("AGENTS.md")).is_ok());
    }

    #[test]
    fn service_pin_survives_guardian_death_while_service_cleans_up() {
        const ROOT: &str = "SEEDDESK_TEST_SOURCE_PIN_GUARDIAN_ROOT";
        const SOCKET: &str = "SEEDDESK_TEST_SOURCE_PIN_GUARDIAN_SOCKET";
        if let Some(root) = std::env::var_os(ROOT) {
            let pinned = pin_canonical_source(Path::new(&root)).unwrap();
            let (descriptor, share) = pinned.share_with_service().unwrap();
            let mut command = Command::new("/usr/bin/python3");
            command.args(["-B", "-c", "import signal,socket,sys; signal.signal(signal.SIGTERM,lambda *_:None); s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(b'R'); s.recv(1)"])
                .arg(std::env::var_os(SOCKET).unwrap());
            crate::inherit_file_descriptors(&mut command, &[descriptor]);
            let parent = std::process::id();
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != parent as libc::pid_t {
                        return Err(io::Error::from_raw_os_error(libc::ECHILD));
                    }
                    Ok(())
                });
            }
            let status = command.spawn().unwrap().wait().unwrap();
            drop(share);
            assert!(status.success());
            return;
        }

        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        struct PeerGuard(OwnedFd);
        impl Drop for PeerGuard {
            fn drop(&mut self) {
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        self.0.as_raw_fd(),
                        libc::SIGKILL,
                        0usize,
                        0,
                    );
                }
                readable(self.0.as_raw_fd());
            }
        }
        fn readable(fd: std::os::fd::RawFd) {
            let mut descriptor = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            loop {
                let result = unsafe { libc::poll(&mut descriptor, 1, -1) };
                if result > 0 {
                    return;
                }
                assert_eq!(
                    io::Error::last_os_error().kind(),
                    io::ErrorKind::Interrupted
                );
            }
        }
        let (_temporary, root, common) = repository();
        let copy = refresh_canonical_source(&root).unwrap();
        let socket = root.parent().unwrap().join("source-pin.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut guardian = ChildGuard(Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "canonical_source::tests::service_pin_survives_guardian_death_while_service_cleans_up", "--nocapture"])
            .env(ROOT, &root).env(SOCKET, &socket)
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null())
            .spawn().unwrap());
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, guardian.0.id(), 0) as i32 };
        assert!(pidfd >= 0);
        let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd) };
        let mut descriptors = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        loop {
            let result =
                unsafe { libc::poll(descriptors.as_mut_ptr(), descriptors.len() as _, -1) };
            if result > 0 {
                break;
            }
            assert_eq!(
                io::Error::last_os_error().kind(),
                io::ErrorKind::Interrupted
            );
        }
        assert_ne!(
            descriptors[0].revents & libc::POLLIN,
            0,
            "test guardian ended before the service was ready"
        );
        let (mut control, _) = listener.accept().unwrap();
        let service = PeerGuard(seeddesk_core::unix_socket::peer_pidfd(&control).unwrap());
        let mut ready = [0];
        control.read_exact(&mut ready).unwrap();
        assert_eq!(ready, [b'R']);
        guardian.0.kill().unwrap();
        guardian.0.wait().unwrap();
        for round in 0..4 {
            seeddesk_atomic_file::write(root.join("AGENTS.md"), format!("advance {round}\n"))
                .unwrap();
            commit(&root, &format!("advance {round}"));
            refresh_canonical_source(&root).unwrap();
        }
        let directory = canonical_source_directory(&common).unwrap();
        let current = current_copy_in(&directory).unwrap().unwrap();
        let mut history = read_history(&directory);
        for retired in &mut history.retired {
            retired.retired_unix_ms = 1;
        }
        seeddesk_atomic_file::write(
            directory.join(HISTORY_NAME),
            serde_json::to_vec(&history).unwrap(),
        )
        .unwrap();
        seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
            retire_old_copies(&directory, &current.commit).unwrap()
        });
        assert!(
            copy.path.is_dir(),
            "a service still cleaning up retains its source after guardian death"
        );
        control.write_all(b"X").unwrap();
        readable(service.0.as_raw_fd());
        seeddesk_core::lock_diagnostics::contention::with_seed(None, || {
            retire_old_copies(&directory, &current.commit).unwrap()
        });
        assert!(
            !copy.path.exists(),
            "source retires after the service actually exits"
        );
    }

    #[test]
    fn the_head_is_read_from_loose_and_packed_references_without_git() {
        let (_temporary, root, common) = repository();
        let head = git(&root, &["rev-parse", "HEAD"]);
        assert_eq!(
            read_head_without_git(&common).as_deref(),
            Some(head.as_str())
        );
        git(&root, &["pack-refs", "--all", "--prune"]);
        assert_eq!(
            read_head_without_git(&common).as_deref(),
            Some(head.as_str())
        );
        git(&root, &["checkout", "-q", "--detach"]);
        assert_eq!(
            read_head_without_git(&common).as_deref(),
            Some(head.as_str())
        );
    }
}
