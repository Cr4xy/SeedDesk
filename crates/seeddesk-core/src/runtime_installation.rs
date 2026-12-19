//! Account installation prepared in full before the controller stops a session.
//! Each installation is a transaction: a complete validated copy is staged, then
//! exchanged atomically with the previous one, which is kept for rollback. The
//! controller decides when to install. Sandbox guards also prepare account
//! storage during legacy sessions, without adopting their existing socket tree.
use crate::{
    locations::{self, RuntimeLocations},
    lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode},
    runtime_trust::{verify_entry, RuntimeEntry},
    spawner::{ChildCommand, ChildValue, Slot},
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::{AsFd, AsRawFd, FromRawFd},
    },
    path::{Component, Path, PathBuf},
    process::Stdio,
};

pub struct PreparedInstallation {
    layout: RuntimeLocations,
    staging: tempfile::TempDir,
    user_runtime_hash: String,
    _lock: HeldFlock,
    _root: File,
}

/// An installation's old bytes remain available for rollback, including when a
/// process dies just after the atomic exchange. Cleanup retains this predecessor.
pub struct InstalledRuntime {
    pub artifacts: PathBuf,
    pub previous: Option<PathBuf>,
    installed_identity: (u64, u64),
    layout: RuntimeLocations,
    _lock: HeldFlock,
    _root: File,
}

impl PreparedInstallation {
    /// The controller supplies the complete artifact map and validates the copies
    /// with its own probes/catalog before this returns. No source is executed here.
    pub fn prepare(
        layout: RuntimeLocations,
        files: &BTreeMap<PathBuf, PathBuf>,
        validate: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Self> {
        let opened = files
            .iter()
            .map(|(name, source)| {
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                    .open(source)?;
                Ok((name.clone(), file))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        Self::prepare_open_files(layout, &opened, validate)
    }

    /// Migration passes read-only root snapshot descriptors across the full
    /// credential drop. Account preparation never follows a root staging path.
    pub fn prepare_open_files(
        layout: RuntimeLocations,
        files: &BTreeMap<PathBuf, File>,
        validate: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Self> {
        Self::prepare_open_files_with_saved_build_meta(layout, files, None, |artifact| {
            validate(artifact)?;
            Ok(None)
        })
    }

    /// Stage an account installation, hashing verified payloads in canonical UTF-8 POSIX order.
    /// Optionally writes artifact/.saved-build-meta.json only after validate succeeds and before
    /// syncing.
    pub fn prepare_open_files_with_saved_build_meta(
        layout: RuntimeLocations,
        files: &BTreeMap<PathBuf, File>,
        saved_build_meta: Option<crate::saved_builds::SavedBuildMetaInput>,
        validate: impl FnOnce(&Path) -> Result<Option<Vec<u32>>>,
    ) -> Result<Self> {
        let uid = layout.uid();
        ensure!(
            unsafe { libc::geteuid() } == uid,
            "account installation must run as the desktop account"
        );
        let root = prepare_storage(&layout)?;
        let anchor = descriptor_path(&root);
        let lock_path = anchor.join(locations::ACCOUNT_INSTALLATION_LOCK_NAME);
        let lock_file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&lock_path)?;
        verify_entry(
            &layout,
            &layout
                .private_root()
                .join(locations::ACCOUNT_INSTALLATION_LOCK_NAME),
            RuntimeEntry::RegularFile,
        )?;
        let lock = HeldFlock::acquire(
            lock_file,
            LockMode::Exclusive,
            false,
            CrossProcessLockPurpose::LauncherLaunch,
        )?
        .map_err(|(_, why)| anyhow::anyhow!("account installation lock: {why:?}"))?;
        let retained = fs::read_to_string(anchor.join("artifact/.rollback-predecessor")).ok();
        reclaim_transactions(
            &root,
            locations::ACCOUNT_INSTALLATION_STAGING_PREFIX,
            retained.as_deref(),
        )?;
        // The staging directory becomes the artifact directory, which the trust
        // check refuses when group- or other-writable. Its mode is explicit:
        // a user service inherits its manager's login umask, often 002.
        let staging = tempfile::Builder::new()
            .prefix(locations::ACCOUNT_INSTALLATION_STAGING_PREFIX)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&anchor)?;
        fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700))?;
        ensure!(
            files.len() <= crate::canonical_build::MAX_KEPT_BUILD_ENTRIES,
            "account installation has too many artifacts"
        );
        let mut ordered = Vec::with_capacity(files.len());
        for (relative, source) in files {
            ensure!(
                !relative.as_os_str().is_empty()
                    && !relative.is_absolute()
                    && relative
                        .components()
                        .all(|part| matches!(part, Component::Normal(_))),
                "unsafe account installation artifact name"
            );
            let posix = relative
                .to_str()
                .context("account installation artifact name must be valid UTF-8")?;
            ensure!(
                !crate::saved_builds::is_excluded_artifact_path(posix),
                "account installation input cannot contain reserved artifact path {posix}"
            );
            ordered.push((posix, relative, source));
        }
        ordered.sort_by(|left, right| left.0.cmp(right.0));
        let mut hasher = crate::saved_builds::UserRuntimeHasher::new();
        let mut total = 0u64;
        for (posix, relative, source) in ordered {
            let destination = staging.path().join(relative);
            create_private_tree(destination.parent().context("artifact parent")?)?;
            let copied =
                copy_regular_descriptor(source, &destination, &root, Some((posix, &mut hasher)))?;
            total = total
                .checked_add(copied)
                .context("account installation size overflow")?;
            ensure!(
                total <= crate::canonical_build::MAX_KEPT_BUILD_BYTES,
                "account installation is too large"
            );
        }
        let user_runtime_hash = hasher.finish();
        for relative in [
            "sdscheduler",
            "seeddesk",
            "seeddeskctl",
            "seeddesk-desktop",
            "seeddesk-renderer",
            "xserver/Xwayland",
        ] {
            let executable = staging.path().join(relative);
            let metadata = fs::symlink_metadata(&executable)
                .with_context(|| format!("account installation is missing {relative}"))?;
            ensure!(
                metadata.is_file() && metadata.mode() & 0o111 != 0,
                "account installation requires executable {relative}"
            );
        }
        for default in [
            locations::INITIAL_APPLICATIONS_DIRECTORY,
            locations::ACTIVE_APPLICATIONS_DIRECTORY,
            locations::GENERATION_SNAPSHOTS_DIRECTORY,
            locations::SESSION_PROGRAM_DIRECTORY,
        ] {
            let relative = layout
                .resolve(default)
                .strip_prefix(layout.resolve(locations::ARTIFACT_DIRECTORY))?
                .to_path_buf();
            create_private_tree(&staging.path().join(relative))?;
        }
        let session_relative = layout
            .resolve(locations::SESSION_PROGRAM_PATH)
            .strip_prefix(layout.resolve(locations::ARTIFACT_DIRECTORY))?
            .to_path_buf();
        ensure!(
            !staging.path().join(&session_relative).exists(),
            "the session program is installed from the checked controller"
        );
        total += copy_regular(
            &staging.path().join("seeddeskctl"),
            &staging.path().join(session_relative),
            &root,
        )?;
        ensure!(
            total <= crate::canonical_build::MAX_KEPT_BUILD_BYTES
                && files.len() < crate::canonical_build::MAX_KEPT_BUILD_ENTRIES,
            "account runtime including its session program exceeds its bounds"
        );
        write_private_file(
            staging.path().join(".rollback-predecessor"),
            staging
                .path()
                .file_name()
                .context("staging name")?
                .as_bytes(),
        )?;
        // The nonce exists before any activation receipt can name these bytes.
        // Directory inode reuse can never resurrect a predecessor's receipt.
        write_installation_nonce(staging.path())?;
        let public_staging = layout
            .private_root()
            .join(staging.path().file_name().context("staging name")?);
        let probed_contracts = validate(&public_staging)
            .context("validate the complete account runtime before stopping anything")?;
        if let Some(meta_input) = saved_build_meta {
            let resolved_contracts = probed_contracts.or(meta_input.spoken_login_contracts);
            if let Some(contracts) = resolved_contracts {
                let normalized = crate::saved_builds::normalize_spoken_login_contracts(&contracts)?;
                let meta = crate::saved_builds::SavedBuildMeta {
                    version: 1,
                    user_runtime_hash: user_runtime_hash.clone(),
                    build_id: meta_input.build_id,
                    commit_subject: crate::saved_builds::sanitize_commit_subject(
                        &meta_input.commit_subject,
                    ),
                    acceptance: meta_input.acceptance,
                    spoken_login_contracts: normalized,
                };
                meta.validate()?;
                let mut bytes = serde_json::to_vec(&meta)?;
                bytes.push(b'\n');
                write_private_file(
                    staging
                        .path()
                        .join(locations::ACCOUNT_SAVED_BUILD_META_NAME),
                    bytes,
                )?;
            }
        }
        sync_tree(staging.path())?;
        root.sync_all()?;
        Ok(Self {
            layout,
            staging,
            user_runtime_hash,
            _lock: lock,
            _root: root,
        })
    }

    #[must_use]
    pub fn user_runtime_hash(&self) -> &str {
        &self.user_runtime_hash
    }

    pub fn artifacts(&self) -> PathBuf {
        self.layout.private_root().join(
            self.staging
                .path()
                .file_name()
                .expect("named staging directory"),
        )
    }

    /// One rename (or exchange) is the only publication. Every error returned
    /// here precedes it, so refusal leaves the previous installation untouched.
    pub fn commit(self) -> Result<InstalledRuntime> {
        let public_destination = self.layout.resolve(locations::ARTIFACT_DIRECTORY);
        let destination = descriptor_path(&self._root).join(
            public_destination
                .file_name()
                .context("artifact directory name")?,
        );
        // The installed directory must pass the same trust check that
        // publication and rollback make, or it would be published unusable.
        verify_entry(&self.layout, &self.artifacts(), RuntimeEntry::Directory)
            .context("check the complete account runtime before publishing it")?;
        // Withdraw while the predecessor is still installed. A crash around an
        // exchange must never leave an old receipt selecting restored storage.
        self.layout.withdraw_activation()?;
        let metadata = fs::metadata(self.staging.path())?;
        let installed_identity = (metadata.dev(), metadata.ino());
        let previous = match fs::symlink_metadata(&destination) {
            Ok(_) => {
                verify_entry(&self.layout, &public_destination, RuntimeEntry::Directory)?;
                let previous = self
                    .layout
                    .private_root()
                    .join(self.staging.path().file_name().context("staging name")?);
                exchange(self.staging.path(), &destination)?;
                let _retained = self.staging.keep();
                Some(previous)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::rename(self.staging.path(), &destination)
                    .context("publish the complete account runtime")?;
                None
            }
            Err(error) => return Err(error).context("inspect the previous account runtime"),
        };
        // A failed durability sync is a committed installation, never a refusal.
        if let Err(error) = self._root.sync_all() {
            tracing::warn!(event = "account_runtime_sync_failed", error = %error, "the complete runtime switched; the previous bytes remain available");
        }
        if let Err(error) = reclaim_transactions(
            &self._root,
            locations::ACCOUNT_INSTALLATION_STAGING_PREFIX,
            previous
                .as_ref()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str()),
        ) {
            tracing::warn!(event = "account_runtime_cleanup_deferred", error = %error, "the runtime switched; older copies will be reclaimed at the next installation");
        }
        Ok(InstalledRuntime {
            artifacts: public_destination,
            previous,
            installed_identity,
            layout: self.layout,
            _lock: self._lock,
            _root: self._root,
        })
    }
}

impl InstalledRuntime {
    pub fn rollback(&mut self) -> Result<()> {
        verify_entry(&self.layout, &self.artifacts, RuntimeEntry::Directory)?;
        let current = fs::metadata(&self.artifacts)?;
        ensure!(
            (current.dev(), current.ino()) == self.installed_identity,
            "the installed runtime changed before rollback"
        );
        if let Some(previous) = &self.previous {
            verify_entry(&self.layout, previous, RuntimeEntry::Directory)?;
        }
        self.layout.withdraw_activation()?;
        let anchor = descriptor_path(&self._root);
        let destination = anchor.join(
            self.artifacts
                .file_name()
                .context("artifact directory name")?,
        );
        let Some(previous) = &self.previous else {
            // A first installation restores absence. Retain its failed bytes
            // for the ordinary transaction cleanup; imported data lives apart.
            let retired = tempfile::Builder::new()
                .prefix(locations::ACCOUNT_INSTALLATION_STAGING_PREFIX)
                .tempdir_in(&anchor)?;
            fs::rename(&destination, retired.path())
                .context("withdraw the failed first account runtime")?;
            let _retained = retired.keep();
            if let Err(error) = self._root.sync_all() {
                tracing::warn!(event="account_runtime_rollback_sync_failed", error=%error, "the failed first runtime was withdrawn");
            }
            return Ok(());
        };
        // A rollback also retires the restored artifact's old identity: even a
        // saved receipt must not verify again merely through this exchange.
        write_installation_nonce(&descriptor_path(&open_directory(previous)?))?;
        let restored = fs::metadata(previous)?;
        exchange(
            &anchor.join(previous.file_name().context("previous directory name")?),
            &destination,
        )?;
        self.installed_identity = (restored.dev(), restored.ino());
        if let Err(error) = self._root.sync_all() {
            tracing::warn!(event="account_runtime_rollback_sync_failed", error=%error, "the complete previous runtime was restored");
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "fault-injection"))]
#[doc(hidden)]
pub fn seed_fixture_installation_nonce(layout: &RuntimeLocations) -> Result<()> {
    ensure!(
        layout.uid() == unsafe { libc::geteuid() },
        "fixture nonce requires the account"
    );
    let artifact = layout.resolve(locations::ARTIFACT_DIRECTORY);
    verify_entry(layout, &artifact, RuntimeEntry::Directory)?;
    write_installation_nonce(&descriptor_path(&open_directory(&artifact)?))
}

fn write_installation_nonce(artifacts: &Path) -> Result<()> {
    write_private_file(
        artifacts.join(locations::ACCOUNT_ARTIFACT_NONCE_NAME),
        uuid::Uuid::new_v4().simple().to_string(),
    )
}

fn account_storage_directory(uid: u32, owner: u32, mode: u32) -> bool {
    mode & libc::S_IFMT == libc::S_IFDIR && owner == uid && mode & 0o022 == 0
}

pub fn prepare_storage(layout: &RuntimeLocations) -> Result<File> {
    let mut real = 0;
    let mut effective = 0;
    let mut saved = 0;
    ensure!(
        unsafe { libc::getresuid(&mut real, &mut effective, &mut saved) } == 0,
        "read the account install credentials"
    );
    require_account_uids(layout.uid(), (real, effective, saved))?;
    let home = layout.home();
    let mut directory = open_directory(home)?;
    ensure!(
        directory.metadata()?.uid() == layout.uid(),
        "account home owner changed"
    );
    for part in Path::new(locations::ACCOUNT_RUNTIME_ROOT_RELATIVE).components() {
        let Component::Normal(part) = part else {
            anyhow::bail!("invalid account runtime component");
        };
        directory = create_child_directory(&directory, part, 0o700)?;
        let metadata = directory.metadata()?;
        ensure!(
            account_storage_directory(layout.uid(), metadata.uid(), metadata.mode()),
            "{} must be a real account-owned directory with no group/other writer",
            home.join(locations::ACCOUNT_RUNTIME_ROOT_RELATIVE)
                .display()
        );
    }
    verify_entry(layout, layout.private_root(), RuntimeEntry::Directory)?;
    let data = create_child_directory(
        &directory,
        std::ffi::OsStr::new(locations::ACCOUNT_DATA_DIRECTORY_NAME),
        0o700,
    )?;
    verify_entry(layout, &layout.data_directory(), RuntimeEntry::Directory)?;
    for (path, mode) in [
        (layout.resolve(locations::STATE_DIRECTORY), 0o700),
        (layout.resolve(locations::REPORT_DIRECTORY), 0o700),
        (layout.resolve(locations::PERFORMANCE_DIRECTORY), 0o755),
        (
            layout.resolve(locations::APPLICATION_CRASH_DIRECTORY),
            0o750,
        ),
        (layout.resolve(locations::STAGED_DIRECTORY), 0o700),
    ] {
        create_child_directory(
            if path.parent() == Some(layout.data_directory().as_path()) {
                &data
            } else {
                &directory
            },
            path.file_name().context("account data directory name")?,
            mode,
        )?;
        verify_entry(layout, &path, RuntimeEntry::Directory)?;
    }
    Ok(directory)
}

/// Refuse an unrecorded pre-existing socket tree, even if it has safe modes.
/// The boot/inode receipt lives in the protected persistent root. A kept-login
/// restart reuses only the exact directory this preparation created this boot.
pub fn prepare_socket_directory(layout: &RuntimeLocations) -> Result<()> {
    prepare_socket_directory_for(layout, SocketDirectoryUse::Adopt)
}

/// Retire the unrecorded legacy private-bus tree at the account launch boundary.
/// A kept-login restart reuses only the exact recorded directory.
pub fn prepare_session_socket_directory(layout: &RuntimeLocations) -> Result<()> {
    prepare_socket_directory_for(layout, SocketDirectoryUse::Start)
}

/// Legacy desktops already use this directory for private buses. A sandbox
/// hides a safe existing directory without granting it adoption provenance.
pub(crate) fn prepare_socket_directory_for_mask(layout: &RuntimeLocations) -> Result<()> {
    prepare_socket_directory_for(layout, SocketDirectoryUse::Mask)
}

#[derive(Clone, Copy)]
enum SocketDirectoryUse {
    Mask,
    Adopt,
    Start,
}

fn prepare_socket_directory_for(
    layout: &RuntimeLocations,
    usage: SocketDirectoryUse,
) -> Result<()> {
    let root = prepare_storage(layout)?;
    let lock_path = descriptor_path(&root).join("socket-directory.lock");
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&lock_path)?;
    verify_entry(
        layout,
        &layout.private_root().join("socket-directory.lock"),
        RuntimeEntry::RegularFile,
    )?;
    let _lock = HeldFlock::acquire(
        lock_file,
        LockMode::Exclusive,
        false,
        CrossProcessLockPurpose::AccountSocketPreparation,
    )?
    .map_err(|(_, why)| anyhow::anyhow!("account socket preparation lock: {why:?}"))?;
    let parent = open_directory(layout.xdg_runtime_directory())?;
    let metadata = parent.metadata()?;
    ensure!(
        metadata.uid() == layout.uid() && metadata.mode() & 0o077 == 0,
        "the account XDG runtime must be a private account-owned directory"
    );
    let name = layout
        .runtime_directory()
        .file_name()
        .context("socket directory name")?;
    let receipt = descriptor_path(&root).join("socket-directory-v1.json");
    let component = CString::new(name.as_bytes())?;
    let mut created = unsafe { libc::mkdirat(parent.as_raw_fd(), component.as_ptr(), 0o700) } == 0;
    if !created && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
        return Err(io::Error::last_os_error()).context("create the account socket directory");
    }
    let mut directory = open_child_directory(&parent, name)?;
    if created {
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    verify_entry(layout, layout.runtime_directory(), RuntimeEntry::Directory)?;
    if !created && matches!(usage, SocketDirectoryUse::Mask) {
        return Ok(());
    }
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let metadata = directory.metadata()?;
    let mut identity = (boot.clone(), metadata.dev(), metadata.ino());
    let matches_receipt = || -> Result<bool> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&receipt)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == layout.uid()
                && metadata.nlink() == 1
                && metadata.mode() & 0o7777 == 0o600
                && metadata.len() <= 4096,
            "invalid account socket directory receipt"
        );
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes)?;
        let recorded: (String, u64, u64) = serde_json::from_slice(&bytes)?;
        Ok(recorded == identity)
    };
    if !created && !matches_receipt().unwrap_or(false) {
        ensure!(
            matches!(usage, SocketDirectoryUse::Start),
            "the account socket directory was not created by this SeedDesk preparation this boot"
        );
        let parent_path = descriptor_path(&parent);
        fs::rename(
            parent_path.join(name),
            parent_path.join(format!("seeddesk.legacy-{}", uuid::Uuid::new_v4())),
        )
        .context("retire the stale private-bus runtime directory")?;
        ensure!(
            unsafe { libc::mkdirat(parent.as_raw_fd(), component.as_ptr(), 0o700) } == 0,
            "create a fresh account session runtime directory: {}",
            io::Error::last_os_error()
        );
        directory = open_child_directory(&parent, name)?;
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
        let metadata = directory.metadata()?;
        identity = (boot, metadata.dev(), metadata.ino());
        created = true;
    }
    if created {
        write_private_file(&receipt, serde_json::to_vec(&identity)?)?;
        parent.sync_all()?;
        root.sync_all()?;
    }
    Ok(())
}

/// Publish protected account data with fixed permissions, independent of umask.
/// Check and sync the staged descriptor before the atomic rename; callers retain
/// their directory descriptor and validate the resolved destination themselves.
pub fn write_private_file(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> Result<()> {
    let mut staged = seeddesk_atomic_file::Replacing::create(path)?;
    staged
        .file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    staged.write_all(bytes.as_ref())?;
    let metadata = staged.file().metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.nlink() == 1
            && metadata.mode() & 0o7777 == 0o600,
        "account publication must be a private account-owned file"
    );
    staged.file().sync_all()?;
    staged.commit_with_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// All newly created internal directories get explicit owner-only modes,
/// independent of the process umask. Never chmod an existing foreign entry.
pub fn create_private_tree(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir(),
                "internal directory must not be a link or other entry"
            );
            return Ok(());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if let Some(parent) = path.parent() {
        create_private_tree(parent)?;
    }
    fs::DirBuilder::new().mode(0o700).create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Called only while holding the corresponding transaction lock. Keep one
/// complete predecessor for rollback; abandoned staging and older copies go.
/// A bounded pass refuses unexpected names/types rather than following links.
pub(crate) fn reclaim_transactions(
    root: &File,
    prefix: &str,
    retained: Option<&str>,
) -> Result<()> {
    let anchor = descriptor_path(root);
    let mut entries = Vec::new();
    for entry in fs::read_dir(&anchor)?.take(128) {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with(prefix) {
            continue;
        }
        let metadata = entry.metadata()?;
        ensure!(
            entry.file_type()?.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o022 == 0,
            "unsafe runtime transaction directory"
        );
        entries.push((metadata.mtime(), metadata.mtime_nsec(), entry.path()));
    }
    entries.sort();
    for (_, _, path) in entries {
        if retained.is_some_and(|name| path.file_name().is_some_and(|part| part == name)) {
            continue;
        }
        remove_transaction_tree(&path, &mut 0, 0)?;
    }
    Ok(())
}

fn remove_transaction_tree(path: &Path, entries: &mut usize, depth: usize) -> Result<()> {
    *entries += 1;
    ensure!(
        *entries <= crate::canonical_build::MAX_KEPT_BUILD_ENTRIES + 256 && depth <= 64,
        "runtime cleanup exceeds its tree bounds"
    );
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        fs::remove_file(path)?;
        return Ok(());
    }
    ensure!(
        metadata.uid() == unsafe { libc::geteuid() },
        "runtime cleanup directory has a foreign owner"
    );
    // Older copied trees may lack owner write/search. Repair only the owned
    // directory being reclaimed, never a link or the retained predecessor.
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(path)? {
        remove_transaction_tree(&entry?.path(), entries, depth + 1)?;
    }
    fs::remove_dir(path)?;
    Ok(())
}

fn require_account_uids(uid: u32, ids: (u32, u32, u32)) -> Result<()> {
    ensure!(ids == (uid, uid, uid),
        "account storage requires the full credential drop; real, effective and saved UIDs must match its owner");
    Ok(())
}

pub(crate) fn copy_regular(source: &Path, target: &Path, directory: &File) -> Result<u64> {
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(source)?;
    copy_regular_descriptor(&input, target, directory, None)
}

fn copy_regular_descriptor(
    input: &File,
    target: &Path,
    directory: &File,
    hash_entry: Option<(&str, &mut crate::saved_builds::UserRuntimeHasher)>,
) -> Result<u64> {
    let before = input.metadata()?;
    ensure!(
        before.is_file() && before.len() <= crate::canonical_build::MAX_KEPT_BUILD_FILE_BYTES,
        "account runtime input must be a bounded regular file"
    );
    let copier = anchored_copier(
        directory,
        target,
        Some(crate::canonical_build::MAX_KEPT_BUILD_FILE_BYTES),
    )?;
    use std::io::{Seek, SeekFrom};
    let mut source = input.try_clone()?;
    source.seek(SeekFrom::Start(0))?;
    let mut copier = copier.prepare()?;
    copier.command().stdin(Stdio::from(source));
    let status = copier.spawn()?.wait()?;
    ensure!(status.success(), "copy the account runtime artifact");
    let after = input.metadata()?;
    let copied = File::open(target)?;
    ensure!(
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.len() == after.len()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec()
            && copied.metadata()?.len() == before.len(),
        "account runtime input changed during copying"
    );
    let executable = before.mode() & 0o111 != 0;
    copied.set_permissions(fs::Permissions::from_mode(if executable {
        0o500
    } else {
        0o400
    }))?;
    if let Some((posix, hasher)) = hash_entry {
        hasher.update_file_at(posix, before.len(), executable, &copied)?;
    }
    copied.sync_all()?;
    Ok(before.len())
}

pub(crate) fn exchange(left: &Path, right: &Path) -> Result<()> {
    let left = CString::new(left.as_os_str().as_bytes())?;
    let right = CString::new(right.as_os_str().as_bytes())?;
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            left.as_ptr(),
            libc::AT_FDCWD,
            right.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error())
            .context("atomically exchange account runtime installations");
    }
    Ok(())
}
pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?
        .sync_all()
        .context("sync the account runtime directory")
}
pub(crate) fn sync_tree(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        }
    }
    sync_directory(path)
}

/// All account writes are anchored to directories opened component by component
/// without symlinks. Replacing a home path cannot redirect a prepared writer.
pub fn open_directory(path: &Path) -> Result<File> {
    ensure!(path.is_absolute(), "directory anchor must be absolute");
    // Ancestors need search permission, never permission to list their contents.
    // Reopen the pinned final inode for callers that read, chmod or sync it.
    let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open("/")?;
    for component in path.components().skip(1) {
        let Component::Normal(name) = component else {
            anyhow::bail!("unsafe directory anchor");
        };
        let name = CString::new(name.as_bytes())?;
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("open directory without symlinks");
        }
        directory = unsafe { File::from_raw_fd(fd) };
    }
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(descriptor_path(&directory))
        .context("reopen the pinned directory for reading and syncing")
}
pub fn open_child_directory(parent: &File, name: &std::ffi::OsStr) -> Result<File> {
    let name = CString::new(name.as_bytes())?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error()).context("open directory without symlinks");
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
pub fn create_child_directory(parent: &File, name: &std::ffi::OsStr, mode: u32) -> Result<File> {
    let component = CString::new(name.as_bytes())?;
    let result = unsafe { libc::mkdirat(parent.as_raw_fd(), component.as_ptr(), mode) };
    if result != 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
        return Err(io::Error::last_os_error()).context("create anchored directory");
    }
    let directory = open_child_directory(parent, name)?;
    if result == 0 {
        directory.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    Ok(directory)
}
/// This process's own path of `directory`, for opening below it here. A child
/// never receives it: [`anchored_copier`] hands the directory over at a slot.
pub fn descriptor_path(directory: &File) -> PathBuf {
    // descriptor-path: in-process this process's own name of a directory it
    // holds, for its own opens below it.
    PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
}
/// Runs crate::executable_copy::command for target below descriptor_path(directory), passing a
/// read-only fd only to the copying child at Slot::ANCHOR_DIRECTORY.
/// The parent never opens executable destinations for writing.
pub fn anchored_copier<'a>(
    directory: &'a File,
    target: &Path,
    limit: Option<u64>,
) -> Result<ChildCommand<'a>> {
    let relative = target
        .strip_prefix(descriptor_path(directory))
        .ok()
        .filter(|relative| {
            relative.components().next().is_some()
                && relative
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
        })
        .context("a copy's destination lies below its anchor directory")?;
    let destination = ChildValue::path(Slot::ANCHOR_DIRECTORY)
        .then("/")
        .then(relative)
        .render();
    let mut copier: ChildCommand<'a> = ChildCommand::from_command(
        &crate::executable_copy::command(Path::new(&destination), limit),
    );
    copier.inherit(directory.as_fd(), Slot::ANCHOR_DIRECTORY);
    Ok(copier)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNTIME_BINARIES: [&str; 6] = [
        "sdscheduler",
        "seeddesk",
        "seeddeskctl",
        "seeddesk-desktop",
        "seeddesk-renderer",
        "xserver/Xwayland",
    ];

    #[track_caller]
    pub(super) fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[track_caller]
    pub(super) fn mode_bits(path: &Path, mask: u32) -> u32 {
        fs::metadata(path).unwrap().mode() & mask
    }

    #[track_caller]
    pub(super) fn test_account() -> (tempfile::TempDir, RuntimeLocations) {
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
        (home, layout)
    }

    #[track_caller]
    fn commit_install(
        layout: &RuntimeLocations,
        files: &BTreeMap<PathBuf, PathBuf>,
    ) -> InstalledRuntime {
        PreparedInstallation::prepare(layout.clone(), files, |_| Ok(()))
            .unwrap()
            .commit()
            .unwrap()
    }

    #[track_caller]
    fn run_under_umasks(env_var: &str, test_name: &str, body: impl FnOnce()) {
        if let Ok(mode) = std::env::var(env_var) {
            unsafe {
                libc::umask(u32::from_str_radix(&mode, 8).unwrap());
            }
            body();
        } else {
            // umask is process-wide: each test runs alone in a child.
            // 002 is what a user service inherits from a login with user groups.
            for mode in ["002", "022", "077"] {
                assert!(
                    std::process::Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", test_name])
                        .env(env_var, mode)
                        .status()
                        .unwrap()
                        .success(),
                    "umask {mode}"
                );
            }
        }
    }

    #[track_caller]
    pub(super) fn fixture_with(
        content: impl Fn(&str) -> Vec<u8>,
    ) -> (
        tempfile::TempDir,
        RuntimeLocations,
        BTreeMap<PathBuf, PathBuf>,
    ) {
        let (home, layout) = test_account();
        let source = home.path().join("source");
        fs::create_dir(&source).unwrap();
        let mut files = BTreeMap::new();
        for name in RUNTIME_BINARIES {
            let path = source.join(name.replace('/', "-"));
            seeddesk_atomic_file::write(&path, content(name)).unwrap();
            chmod(&path, 0o700);
            files.insert(name.into(), path);
        }
        (home, layout, files)
    }

    #[track_caller]
    fn fixture() -> (
        tempfile::TempDir,
        RuntimeLocations,
        BTreeMap<PathBuf, PathBuf>,
    ) {
        fixture_with(|_| b"first".to_vec())
    }

    #[test]
    fn storage_preparation_searches_home_ancestors_without_listing_them() {
        let uid = unsafe { libc::geteuid() };
        for relative in ["ancestor", "ancestor/next", "ancestor/next/home"] {
            for (mode, expected) in [(0o711, true), (0o111, true), (0o1777, true), (0o777, false)] {
                let fixture = tempfile::tempdir().unwrap();
                let home = fixture.path().join("ancestor/next/home");
                fs::create_dir_all(&home).unwrap();
                for path in home.ancestors().take_while(|path| *path != fixture.path()) {
                    chmod(path, 0o700);
                }
                // Build the fixture's XDG directory before restricting the home.
                let layout = RuntimeLocations::test_account(uid, &home);
                let path = fixture.path().join(relative);
                chmod(&path, mode);
                // The home itself must remain private and readable; only its
                // preceding infrastructure may be sticky or search-only.
                let expected = expected && (path != home || mode == 0o711);
                let prepared = prepare_storage(&layout);
                // Restore traversal for cleanup even if an assertion fails.
                chmod(&path, 0o700);
                assert_eq!(prepared.is_ok(), expected, "{relative} {mode:o}");
                if let Ok(directory) = prepared {
                    // Returned handles retain their read/fsync/chmod contract.
                    assert_eq!(
                        unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_GETFL) } & libc::O_PATH,
                        0
                    );
                    directory.sync_all().unwrap();
                    directory
                        .set_permissions(fs::Permissions::from_mode(0o700))
                        .unwrap();
                    fs::read_dir(descriptor_path(&directory)).unwrap();
                }
            }
        }
    }

    #[test]
    fn storage_preparation_refuses_unsafe_existing_components() {
        let components = [
            ".local",
            ".local/share",
            ".local/share/seeddesk",
            ".local/share/seeddesk/runtime",
            ".local/share/seeddesk/runtime/data",
            ".local/share/seeddesk/runtime/data/state",
            ".local/share/seeddesk/runtime/data/reports",
            ".local/share/seeddesk/runtime/data/performance",
            ".local/share/seeddesk/runtime/data/application-crashes",
            ".local/share/seeddesk/runtime/staged",
        ];
        for relative in components {
            for obstruction in [
                "missing",
                "safe",
                "group-writable",
                "other-writable",
                "sticky-writable",
                "unreadable",
                "symlink",
                "file",
            ] {
                let (home, layout) = test_account();
                let path = home.path().join(relative);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                // Fixture directory creation never inherits the test runner's umask.
                for parent in path
                    .parent()
                    .unwrap()
                    .ancestors()
                    .take_while(|p| *p != home.path())
                {
                    chmod(parent, 0o700);
                }
                match obstruction {
                    "missing" => {}
                    "file" => {
                        seeddesk_atomic_file::write(&path, b"obstruction").unwrap();
                    }
                    "symlink" => {
                        std::os::unix::fs::symlink(home.path(), &path).unwrap();
                    }
                    _ => {
                        fs::create_dir(&path).unwrap();
                        chmod(
                            &path,
                            match obstruction {
                                "group-writable" => 0o770,
                                "other-writable" => 0o702,
                                "sticky-writable" => 0o1777,
                                "unreadable" => 0o300,
                                _ => 0o700,
                            },
                        );
                    }
                }
                assert_eq!(
                    prepare_storage(&layout).is_ok(),
                    matches!(obstruction, "missing" | "safe"),
                    "{relative} {obstruction}"
                );
                if obstruction == "unreadable" {
                    chmod(&path, 0o700);
                }
            }
        }
    }

    #[test]
    fn storage_requires_account_ownership_and_safe_modes_including_local() {
        let cases = [
            (0, libc::S_IFDIR | 0o700),
            (1000, libc::S_IFDIR | 0o700),
            (1001, libc::S_IFDIR | 0o700),
            (1000, libc::S_IFDIR | 0o770),
            (1000, libc::S_IFDIR | 0o702),
            (1000, libc::S_IFREG | 0o600),
            (1000, libc::S_IFLNK | 0o777),
        ];
        let expected: Vec<_> = cases
            .iter()
            .map(|(owner, mode)| account_storage_directory(1000, *owner, *mode))
            .collect();
        assert_eq!(expected, [false, true, false, false, false, false, false]);
    }

    #[test]
    fn socket_preparation_waits_for_a_real_concurrent_holder() {
        use std::sync::mpsc;
        let (_home, layout) = test_account();
        prepare_storage(&layout).unwrap();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(layout.private_root().join("socket-directory.lock"))
            .unwrap();
        let holder = HeldFlock::acquire(
            file,
            LockMode::Exclusive,
            false,
            CrossProcessLockPurpose::AccountSocketPreparation,
        )
        .unwrap()
        .unwrap();
        let (sender, receiver) = mpsc::channel();
        let waiting = layout.clone();
        let worker = std::thread::spawn(move || {
            sender
                .send(unsafe { libc::syscall(libc::SYS_gettid) })
                .unwrap();
            prepare_socket_directory(&waiting)
        });
        let tid = receiver.recv().unwrap();
        // Synchronize on entry into the real blocking flock, never a sleep or
        // a guess that the other thread has reached preparation. The watchdog
        // catches a stuck fixture; elapsed time is not the outcome assertion.
        let deadline = seeddesk_test_seal::hang_guard::deadline(std::time::Duration::from_secs(20));
        let syscall = format!("/proc/self/task/{tid}/syscall");
        let blocked = loop {
            if worker.is_finished() || seeddesk_test_seal::hang_guard::passed(deadline) {
                break false;
            }
            let current = fs::read_to_string(&syscall).unwrap_or_default();
            let mut fields = current.split_whitespace();
            if fields.next().and_then(|s| s.parse::<libc::c_long>().ok()) == Some(libc::SYS_flock) {
                fields.next(); // descriptor
                if fields.next() == Some("0x2") {
                    break true;
                }
            }
            std::thread::yield_now();
        };
        drop(holder);
        let result = worker.join().unwrap();
        assert!(
            blocked,
            "preparation must wait in flock while the holder keeps its lock: {result:?}"
        );
        result.unwrap();
        prepare_socket_directory(&layout).unwrap();
        assert_eq!(
            CrossProcessLockPurpose::AccountSocketPreparation.contention(),
            crate::lock_diagnostics::ContentionHandling::WaitsOut
        );
    }

    #[test]
    fn socket_preparation_refuses_unrecorded_symlink_and_open_directories() {
        let (home, layout) = test_account();
        fs::create_dir(layout.runtime_directory()).unwrap();
        assert!(prepare_socket_directory(&layout).is_err());
        prepare_socket_directory_for_mask(&layout).unwrap();
        assert!(!layout
            .private_root()
            .join("socket-directory-v1.json")
            .exists());
        assert!(prepare_socket_directory(&layout).is_err());
        let hunt_guard = || {
            crate::runtime_trust::protected_host_command_for(
                "/bin/true",
                Some(layout.clone()),
                &[],
                &[],
            )
        };
        assert!(hunt_guard().is_ok());
        for mode in [0o770, 0o702] {
            chmod(layout.runtime_directory(), mode);
            assert!(hunt_guard().is_err());
        }
        chmod(layout.runtime_directory(), 0o700);
        for mode in [0o750, 0o770, 0o702] {
            chmod(layout.xdg_runtime_directory(), mode);
            assert!(hunt_guard().is_err());
        }
        chmod(layout.xdg_runtime_directory(), 0o700);
        fs::remove_dir(layout.runtime_directory()).unwrap();
        std::os::unix::fs::symlink(home.path(), layout.runtime_directory()).unwrap();
        assert!(prepare_socket_directory(&layout).is_err());
        assert!(hunt_guard().is_err());
        fs::remove_file(layout.runtime_directory()).unwrap();
        seeddesk_atomic_file::write(layout.runtime_directory(), b"ordinary file").unwrap();
        assert!(hunt_guard().is_err());
        fs::remove_file(layout.runtime_directory()).unwrap();
        fs::remove_dir(layout.xdg_runtime_directory()).unwrap();
        std::os::unix::fs::symlink(home.path(), layout.xdg_runtime_directory()).unwrap();
        assert!(hunt_guard().is_err());
        fs::remove_file(layout.xdg_runtime_directory()).unwrap();
        let foreign = RuntimeLocations::test_account(layout.uid() + 1, home.path());
        assert!(crate::runtime_trust::protected_host_command_for(
            "/bin/true",
            Some(foreign),
            &[],
            &[],
        )
        .is_err());
        prepare_socket_directory_for_mask(&layout).unwrap();
        assert_eq!(mode_bits(layout.runtime_directory(), 0o777), 0o700);
        prepare_socket_directory(&layout).unwrap();
        let inode = fs::metadata(layout.runtime_directory()).unwrap().ino();
        let _pinned = File::open(layout.runtime_directory()).unwrap();
        prepare_socket_directory(&layout).unwrap();
        assert_eq!(
            fs::metadata(layout.runtime_directory()).unwrap().ino(),
            inode
        );
        chmod(layout.runtime_directory(), 0o777);
        assert!(prepare_socket_directory(&layout).is_err());
        chmod(layout.runtime_directory(), 0o700);
        fs::remove_dir(layout.runtime_directory()).unwrap();
        fs::create_dir(layout.runtime_directory()).unwrap();
        assert!(prepare_socket_directory(&layout).is_err());
    }
    #[test]
    fn installation_reclaims_abandoned_copies_and_keeps_the_recorded_rollback() {
        let (_home, layout, files) = fixture();
        drop(commit_install(&layout, &files));
        let installed = commit_install(&layout, &files);
        let previous = installed.previous.clone().unwrap();
        drop(installed);
        for index in 0..4 {
            let abandoned = layout
                .private_root()
                .join(format!(".install-abandoned-{index}"));
            fs::create_dir(&abandoned).unwrap();
            chmod(&abandoned, 0o500);
        }
        drop(PreparedInstallation::prepare(layout.clone(), &files, |_| Ok(())).unwrap());
        assert!(previous.is_dir());
        assert_eq!(
            fs::read_dir(layout.private_root())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(locations::ACCOUNT_INSTALLATION_STAGING_PREFIX))
                .count(),
            1
        );
    }
    #[test]
    fn private_directory_creation_preserves_explicit_modes() {
        run_under_umasks(
            "SEEDDESK_TEST_PRIVATE_DIRECTORY_UMASK",
            "runtime_installation::tests::private_directory_creation_preserves_explicit_modes",
            || {
                let (home, layout) = test_account();
                chmod(home.path(), 0o700);
                let path = home.path().join("nested/leaf");
                create_private_tree(&path).unwrap();
                assert_eq!(mode_bits(&path, 0o777), 0o700);
                assert_eq!(mode_bits(path.parent().unwrap(), 0o777), 0o700);
                prepare_storage(&layout).unwrap();
                prepare_session_socket_directory(&layout).unwrap();
                let receipt = layout.private_root().join("socket-directory-v1.json");
                assert_eq!(mode_bits(&receipt, 0o7777), 0o600);
                verify_entry(&layout, &receipt, RuntimeEntry::RegularFile).unwrap();
                prepare_socket_directory(&layout).unwrap();
                let name = "generation-control.sock";
                let listener =
                    std::os::unix::net::UnixListener::bind(layout.runtime_directory().join(name))
                        .unwrap();
                let peer =
                    std::os::unix::net::UnixStream::connect(layout.runtime_directory().join(name))
                        .unwrap();
                crate::runtime_trust::verify_broker_peer(&layout, name, &peer).unwrap();
                peer.shutdown(std::net::Shutdown::Both).unwrap();
                listener
                    .accept()
                    .unwrap()
                    .0
                    .shutdown(std::net::Shutdown::Both)
                    .unwrap();
                let report = layout
                    .resolve(locations::REPORT_DIRECTORY)
                    .join("private-evidence");
                verify_entry(&layout, report.parent().unwrap(), RuntimeEntry::Directory).unwrap();
                write_private_file(&report, b"evidence").unwrap();
                assert_eq!(mode_bits(&report, 0o7777), 0o600);
                verify_entry(&layout, &report, RuntimeEntry::RegularFile).unwrap();
                for (name, mode) in [
                    (locations::STATE_DIRECTORY, 0o700),
                    (locations::REPORT_DIRECTORY, 0o700),
                    (locations::PERFORMANCE_DIRECTORY, 0o755),
                    (locations::APPLICATION_CRASH_DIRECTORY, 0o750),
                    (locations::STAGED_DIRECTORY, 0o700),
                ] {
                    assert_eq!(mode_bits(&layout.resolve(name), 0o777), mode);
                }
            },
        );
    }
    #[test]
    fn installed_runtime_publishes_and_rolls_back_under_every_login_umask() {
        run_under_umasks(
            "SEEDDESK_TEST_INSTALLATION_UMASK",
            "runtime_installation::tests::installed_runtime_publishes_and_rolls_back_under_every_login_umask",
            || {
                let (home, layout, files) = fixture();
                chmod(home.path(), 0o700);
                let artifact = layout.resolve(locations::ARTIFACT_DIRECTORY);
                for _ in 0..2 {
                    let mut installed = commit_install(&layout, &files);
                    assert_eq!(mode_bits(&artifact, 0o777), 0o700);
                    layout.publish_activation().unwrap();
                    if installed.previous.is_some() {
                        installed.rollback().unwrap();
                        layout.publish_activation().unwrap();
                    }
                }
            },
        );
    }
    #[test]
    fn account_writes_refuse_a_retained_root_or_different_account_credential() {
        assert!(require_account_uids(1000, (1000, 1000, 1000)).is_ok());
        for ids in [
            (0, 1000, 1000),
            (1000, 0, 1000),
            (1000, 1000, 0),
            (1001, 1000, 1000),
        ] {
            assert!(require_account_uids(1000, ids).is_err());
        }
    }
    #[test]
    fn upgrade_requires_sdscheduler_but_can_restore_a_predecessor_without_it() {
        let (_home, layout, mut files) = fixture();
        drop(commit_install(&layout, &files));
        let scheduler = layout.resolve(locations::SDSCHEDULER_PATH);
        // A runtime installed before sdscheduler was introduced remains a
        // valid predecessor during preparation and after a failed trial.
        fs::remove_file(&scheduler).unwrap();
        layout.publish_activation().unwrap();
        layout.verify_activation().unwrap();
        let source = files.remove(Path::new("sdscheduler")).unwrap();
        let refusal = PreparedInstallation::prepare(layout.clone(), &files, |_| Ok(()))
            .err()
            .unwrap();
        assert!(format!("{refusal:#}").contains("missing sdscheduler"));
        layout.verify_activation().unwrap();
        files.insert("sdscheduler".into(), source);
        let mut installed = commit_install(&layout, &files);
        assert!(scheduler.is_file());
        layout.publish_activation().unwrap();
        installed.rollback().unwrap();
        assert!(!scheduler.exists());
        layout.publish_activation().unwrap();
        layout.verify_activation().unwrap();
    }

    #[test]
    fn refused_or_abandoned_preparation_keeps_the_old_complete_runtime() {
        let (_home, layout, files) = fixture();
        drop(commit_install(&layout, &files));
        let path = layout.resolve(locations::BROKER_PATH);
        let identity = fs::metadata(&path).unwrap().ino();
        assert!(
            PreparedInstallation::prepare(layout.clone(), &files, |_| anyhow::bail!(
                "refused probe"
            ))
            .is_err()
        );
        drop(PreparedInstallation::prepare(layout.clone(), &files, |_| Ok(())).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert_eq!(fs::metadata(path).unwrap().ino(), identity);
        let mut invalid = files.clone();
        invalid.insert("../escape".into(), files[Path::new("seeddesk")].clone());
        assert!(PreparedInstallation::prepare(layout, &invalid, |_| Ok(())).is_err());
    }
    #[test]
    fn first_installation_rollback_withdraws_programs_and_keeps_imported_data() {
        let (_home, layout, files) = fixture();
        let mut installed = commit_install(&layout, &files);
        assert!(installed.previous.is_none());
        let opened = File::open(layout.resolve(locations::BROKER_PATH)).unwrap();
        let witness = layout.resolve(locations::STATE_DIRECTORY).join("imported");
        write_private_file(&witness, b"retained data").unwrap();
        layout.publish_activation().unwrap();
        installed.rollback().unwrap();
        assert!(!installed.artifacts.exists());
        assert!(!layout
            .private_root()
            .join(locations::RUNTIME_LAYOUT_RECEIPT_NAME)
            .exists());
        assert_eq!(fs::read(&witness).unwrap(), b"retained data");
        assert_eq!(opened.metadata().unwrap().len(), 5);
        let retired: Vec<_> = fs::read_dir(layout.private_root())
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| {
                entry
                    .file_name()
                    .as_bytes()
                    .starts_with(locations::ACCOUNT_INSTALLATION_STAGING_PREFIX.as_bytes())
            })
            .collect();
        assert_eq!(retired.len(), 1);
        assert_eq!(
            fs::read(retired[0].path().join("seeddesk")).unwrap(),
            b"first"
        );
        drop(installed);
        let _next = PreparedInstallation::prepare(layout, &files, |_| Ok(())).unwrap();
        assert!(
            !retired[0].path().exists(),
            "the next preparation reclaims failed bytes"
        );
        assert_eq!(fs::read(witness).unwrap(), b"retained data");
    }
    #[test]
    fn one_exchange_switches_every_artifact_and_retains_the_old_inodes_for_rollback() {
        let (_home, layout, files) = fixture();
        drop(commit_install(&layout, &files));
        layout.publish_activation().unwrap();
        let receipt_path = layout
            .private_root()
            .join(locations::RUNTIME_LAYOUT_RECEIPT_NAME);
        let old_receipt = fs::read(&receipt_path).unwrap();
        let old = File::open(layout.resolve(locations::BROKER_PATH)).unwrap();
        for source in files.values() {
            seeddesk_atomic_file::write(source, b"second").unwrap();
            chmod(source, 0o700);
        }
        let prepared = PreparedInstallation::prepare(layout.clone(), &files, |staging| {
            assert_eq!(fs::read(staging.join("seeddesk")).unwrap(), b"second");
            Ok(())
        })
        .unwrap();
        assert_eq!(
            fs::read(layout.resolve(locations::BROKER_PATH)).unwrap(),
            b"first"
        );
        layout.verify_activation().unwrap();
        let mut installed = prepared.commit().unwrap();
        assert!(
            !receipt_path.exists(),
            "exchange withdraws predecessor activation"
        );
        for name in files.keys() {
            assert_eq!(fs::read(installed.artifacts.join(name)).unwrap(), b"second");
            assert_eq!(
                fs::read(installed.previous.as_ref().unwrap().join(name)).unwrap(),
                b"first"
            );
        }
        assert_eq!(
            old.metadata().unwrap().ino(),
            fs::metadata(installed.previous.as_ref().unwrap().join("seeddesk"))
                .unwrap()
                .ino()
        );
        layout.publish_activation().unwrap();
        installed.rollback().unwrap();
        assert!(
            !receipt_path.exists(),
            "rollback withdraws replacement activation"
        );
        write_private_file(&receipt_path, old_receipt).unwrap();
        assert!(
            layout.verify_activation().is_err(),
            "restored inode cannot revive old activation"
        );
        assert_eq!(
            fs::read(layout.resolve(locations::BROKER_PATH)).unwrap(),
            b"first"
        );
    }
}

#[cfg(test)]
#[test]
fn first_account_launch_retires_private_bus_tree_and_kept_login_reuses_the_receipt() {
    let (_home, layout) = tests::test_account();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(layout.runtime_directory())
        .unwrap();
    seeddesk_atomic_file::write(
        layout.runtime_directory().join("legacy-bus"),
        b"old endpoint",
    )
    .unwrap();
    let previous = fs::metadata(layout.runtime_directory()).unwrap().ino();
    prepare_session_socket_directory(&layout).unwrap();
    let current = fs::metadata(layout.runtime_directory()).unwrap().ino();
    assert_ne!(previous, current);
    assert!(!layout.runtime_directory().join("legacy-bus").exists());
    let retired: Vec<_> = fs::read_dir(layout.xdg_runtime_directory())
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("seeddesk.legacy-")
        })
        .collect();
    assert_eq!(retired.len(), 1);
    assert_eq!(
        fs::read(retired[0].path().join("legacy-bus")).unwrap(),
        b"old endpoint"
    );
    prepare_session_socket_directory(&layout).unwrap();
    assert_eq!(
        fs::metadata(layout.runtime_directory()).unwrap().ino(),
        current
    );
    assert_eq!(
        fs::read_dir(layout.xdg_runtime_directory())
            .unwrap()
            .count(),
        2
    );
}

#[cfg(test)]
#[test]
fn account_launch_retires_a_receipt_from_another_boot_device_or_inode() {
    for field in 0..3 {
        let (_home, layout) = tests::test_account();
        prepare_session_socket_directory(&layout).unwrap();
        let receipt = layout.private_root().join("socket-directory-v1.json");
        let mut old: (String, u64, u64) =
            serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
        match field {
            0 => old.0 = "previous-boot".into(),
            1 => old.1 += 1,
            _ => old.2 += 1,
        }
        write_private_file(&receipt, serde_json::to_vec(&old).unwrap()).unwrap();
        let pinned = open_directory(layout.runtime_directory()).unwrap();
        assert!(prepare_socket_directory(&layout).is_err());
        prepare_session_socket_directory(&layout).unwrap();
        let fresh = fs::metadata(layout.runtime_directory()).unwrap().ino();
        assert_ne!(fresh, pinned.metadata().unwrap().ino());
        prepare_session_socket_directory(&layout).unwrap();
        assert_eq!(
            fresh,
            fs::metadata(layout.runtime_directory()).unwrap().ino()
        );
    }
}

#[cfg(test)]
#[test]
fn prepare_open_files_writes_saved_build_meta_with_canonical_hash_after_validate() {
    let (_home, layout, paths) = tests::fixture_with(|name| format!("bytes-{name}").into_bytes());
    let files: BTreeMap<PathBuf, File> = paths
        .into_iter()
        .map(|(name, path)| (name, File::open(path).unwrap()))
        .collect();
    let expected_hash = crate::saved_builds::hash_open_files(&files).unwrap();
    let meta_input = crate::saved_builds::SavedBuildMetaInput {
        build_id: "0123456789abcdef0123456789abcdef01234567".into(),
        commit_subject: "subject line\nignored body".into(),
        acceptance: crate::saved_builds::Acceptance::Gated,
        spoken_login_contracts: None,
    };
    let prepared = PreparedInstallation::prepare_open_files_with_saved_build_meta(
        layout.clone(),
        &files,
        Some(meta_input.clone()),
        |staging| {
            // `.saved-build-meta.json` must not be written before validate finishes.
            assert!(!staging
                .join(locations::ACCOUNT_SAVED_BUILD_META_NAME)
                .exists());
            Ok(Some(vec![2, 1, 1]))
        },
    )
    .unwrap();
    assert_eq!(prepared.user_runtime_hash(), expected_hash);
    let installed = prepared.commit().unwrap();
    let meta = crate::saved_builds::read_active_saved_build_meta(&layout)
        .unwrap()
        .expect("saved-build metadata written after validate");
    assert_eq!(meta.user_runtime_hash, expected_hash);
    assert_eq!(meta.commit_subject, "subject line");
    assert_eq!(meta.spoken_login_contracts, vec![1, 2]);
    assert_eq!(meta.acceptance, crate::saved_builds::Acceptance::Gated);
    drop(installed);

    // Omitting contracts cleanly omits `.saved-build-meta.json` without failing installation.
    let prepared_no_contracts = PreparedInstallation::prepare_open_files_with_saved_build_meta(
        layout.clone(),
        &files,
        Some(meta_input),
        |_| Ok(None),
    )
    .unwrap();
    let installed_no_contracts = prepared_no_contracts.commit().unwrap();
    assert!(crate::saved_builds::read_active_saved_build_meta(&layout)
        .unwrap()
        .is_none());
    drop(installed_no_contracts);
}
