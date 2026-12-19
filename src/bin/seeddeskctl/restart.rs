//! Account restart and login refresh use only account-owned kept builds.
#[path = "restart/handoff.rs"]
mod handoff;
#[path = "restart/terminal.rs"]
mod terminal;
use crate::process::bounded_command_output;
use crate::session::identity::SessionIdentity;
use anyhow::{bail, ensure, Context, Result};
pub(crate) use handoff::accept_restart_handoff;
use seeddesk::canonical_build::CanonicalBuildProof;
use seeddesk::lock_diagnostics::{
    publish_lock_context, read_lock_context, CrossProcessLockPurpose, HeldFlock, LockAttempt,
    LockMode, LockProvenance,
};
use seeddesk::restart_handoff::{
    copy_kept_build, open_kept_build, CANONICAL_OPERATION_LOCK_RELATIVE,
};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
pub(crate) use terminal::launch_context;
const GIT_PATH: &str = "/usr/bin/git";
const RESTART_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_GIT_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_GIT_ERROR_BYTES: usize = 64 * 1024;
struct CanonicalSource {
    root: PathBuf,
    common_git_directory: PathBuf,
    head: String,
}
/// Whether canonical checkout reads require a clean tree: restarts refuse uncommitted changes to
/// guarantee exact committed source, whereas logins start the build kept for committed `HEAD`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Uncommitted {
    Refused,
    Allowed,
}

pub(crate) fn account_operation_lock(project: &Path, expected_head: &str) -> Result<HeldFlock> {
    let identity = crate::artifacts::probe::current_account_identity()?;
    let source = inspect_canonical_source(&identity, project, Uncommitted::Refused)?;
    ensure!(
        source.head == expected_head,
        "canonical source changed; nothing was restarted"
    );
    acquire_canonical_operation_lock(&source.common_git_directory, &identity)
}

/// The calling account controller copies the frozen flat directory without
/// interpreting a newer build's receipt. Its own controller checks that build.
pub(crate) fn stage_account_restart(
    project: &Path,
    expected_head: &str,
) -> Result<tempfile::TempDir> {
    let identity = crate::artifacts::probe::current_account_identity()?;
    let source = inspect_canonical_source(&identity, project, Uncommitted::Refused)?;
    ensure!(
        source.head == expected_head,
        "canonical source changed; nothing was restarted"
    );
    let _canonical = acquire_canonical_operation_lock(&source.common_git_directory, &identity)?;
    require_same_clean_source(&identity, &source)?;
    let layout = seeddesk::locations::RuntimeLocations::for_account(identity.uid, &identity.home)?;
    let staging = tempfile::Builder::new()
        .prefix(".account-restart-")
        .tempdir_in(layout.private_root())?;
    let destination = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(staging.path())?;
    let kept = open_kept_build(&source.common_git_directory, expected_head)?
        .context("no build is kept for the requested account restart")?;
    copy_kept_build(&kept, &destination)?;
    Ok(staging)
}

/// The detached worker also owns cleanup: its caller may disappear with the
/// broker it replaces, in which case the caller's TempDir destructor never runs.
pub(crate) struct AccountRestartStaging {
    path: PathBuf,
    identity: (u64, u64),
    _directory: std::fs::File,
}
impl Drop for AccountRestartStaging {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.is_dir() && (metadata.dev(), metadata.ino()) == self.identity
        }) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
pub(crate) fn account_restart_staging() -> Result<Option<AccountRestartStaging>> {
    let executable = std::env::current_exe()?;
    let parent = executable
        .parent()
        .context("account restart executable parent")?;
    if !parent
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(".account-restart-"))
    {
        return Ok(None);
    }
    let layout = seeddesk::locations::RuntimeLocations::for_uid(unsafe { libc::geteuid() })?;
    ensure!(
        parent.parent() == Some(layout.private_root()),
        "account restart staging is outside the protected account runtime"
    );
    seeddesk::runtime_trust::verify_entry(
        &layout,
        parent,
        seeddesk::runtime_trust::RuntimeEntry::Directory,
    )?;
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)?;
    let metadata = directory.metadata()?;
    Ok(Some(AccountRestartStaging {
        path: parent.to_path_buf(),
        identity: (metadata.dev(), metadata.ino()),
        _directory: directory,
    }))
}

pub(crate) fn account_build(project: &Path, expected_head: &str) -> Result<CanonicalBuildProof> {
    let identity = crate::artifacts::probe::current_account_identity()?;
    let source = inspect_canonical_source(&identity, project, Uncommitted::Refused)?;
    ensure!(
        source.head == expected_head,
        "canonical source changed; nothing was restarted"
    );
    CanonicalBuildProof::open(&source.common_git_directory, expected_head)?
        .context("no complete build is kept for the requested canonical source")
}

/// A login uses committed HEAD even while the checkout has local edits. Missing
/// kept output is ordinary: the installed account runtime remains available.
pub(crate) fn account_login_build(project: &Path) -> Result<Option<CanonicalBuildProof>> {
    let identity = crate::artifacts::probe::current_account_identity()?;
    let source = inspect_canonical_source(&identity, project, Uncommitted::Allowed)?;
    // A launch keeps this lock until the new login is ready. A login must not
    // wait for that launch: it starts the already installed compatible runtime.
    let Some(_canonical) =
        canonical_operation_lock(&source.common_git_directory, &identity, false)?
    else {
        return Ok(None);
    };
    let current = inspect_canonical_source(&identity, project, Uncommitted::Allowed)?;
    ensure!(
        current.head == source.head,
        "canonical HEAD changed during login preparation"
    );
    CanonicalBuildProof::open(&source.common_git_directory, &source.head)
}

/// Resolve the repository's canonical common Git directory without requiring a
/// clean working tree or rejecting linked worktrees (used for best-effort
/// gated-proof classification during `launch`).
pub(crate) fn git_common_directory(project: &Path) -> Result<PathBuf> {
    let identity = crate::artifacts::probe::current_account_identity()?;
    let root = fs::canonicalize(project)
        .with_context(|| format!("resolve project checkout {}", project.display()))?;
    let common = PathBuf::from(git_stdout(
        &identity,
        &root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    fs::canonicalize(common).context("resolve common Git directory")
}

pub(crate) fn commit_subject(project: &Path, revision: &str) -> Result<String> {
    let identity = crate::artifacts::probe::current_account_identity()?;
    let root = fs::canonicalize(project)
        .with_context(|| format!("resolve project checkout {}", project.display()))?;
    let raw = git_stdout(&identity, &root, &["show", "-s", "--format=%s", revision])?;
    Ok(seeddesk::saved_builds::sanitize_commit_subject(&raw))
}

fn inspect_canonical_source(
    identity: &SessionIdentity,
    requested_root: &Path,
    uncommitted: Uncommitted,
) -> Result<CanonicalSource> {
    let reported_root = PathBuf::from(git_stdout(
        identity,
        requested_root,
        &["rev-parse", "--show-toplevel"],
    )?);
    let root = fs::canonicalize(requested_root)
        .with_context(|| format!("resolve canonical checkout {}", requested_root.display()))?;
    ensure!(
        fs::canonicalize(&reported_root)? == root,
        "the running SeedDesk project path is not the Git worktree root"
    );
    let git_directory = PathBuf::from(git_stdout(
        identity,
        &root,
        &["rev-parse", "--absolute-git-dir"],
    )?);
    let common_git_directory = PathBuf::from(git_stdout(
        identity,
        &root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    let git_directory =
        fs::canonicalize(git_directory).context("resolve canonical Git directory")?;
    let common_git_directory =
        fs::canonicalize(common_git_directory).context("resolve common Git directory")?;
    ensure!(
        git_directory == common_git_directory,
        "SeedDesk can restart only from the primary canonical checkout, not a linked worktree"
    );
    let head = git_stdout(identity, &root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    validate_commit_oid(&head)?;
    if uncommitted == Uncommitted::Refused
        && !git_stdout(
            identity,
            &root,
            &["status", "--porcelain=v1", "--untracked-files=all"],
        )?
        .is_empty()
    {
        bail!("the canonical checkout has uncommitted changes; nothing was restarted");
    }
    Ok(CanonicalSource {
        root,
        common_git_directory,
        head,
    })
}

fn require_same_clean_source(identity: &SessionIdentity, source: &CanonicalSource) -> Result<()> {
    let head = git_stdout(
        identity,
        &source.root,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )?;
    let status = git_stdout(
        identity,
        &source.root,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )?;
    ensure!(
        head == source.head && status.is_empty(),
        "the canonical checkout changed while the restart was being prepared"
    );
    Ok(())
}

fn git_stdout(identity: &SessionIdentity, root: &Path, arguments: &[&str]) -> Result<String> {
    let mut command = Command::new(GIT_PATH);
    command
        .arg("-C")
        .arg(root)
        .args(arguments)
        .env_clear()
        .env("HOME", &identity.home)
        .env("USER", &identity.user)
        .env("LOGNAME", &identity.user)
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8");
    let output = bounded_command_output(
        &mut command,
        "inspect the canonical checkout for restart",
        RESTART_COMMAND_TIMEOUT,
        MAX_GIT_OUTPUT_BYTES,
        MAX_GIT_ERROR_BYTES,
        Some(identity),
    )?;
    ensure!(
        output.status.success(),
        "Git could not inspect the canonical checkout: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)
        .context("Git returned non-UTF-8 restart metadata")?
        .trim()
        .to_owned())
}

fn validate_commit_oid(oid: &str) -> Result<()> {
    ensure!(
        matches!(oid.len(), 40 | 64)
            && oid
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "Git returned an invalid canonical commit identity"
    );
    Ok(())
}

fn acquire_canonical_operation_lock(
    common: &Path,
    identity: &SessionIdentity,
) -> Result<HeldFlock> {
    canonical_operation_lock(common, identity, true)?
        .context("a waiting canonical operation returned without its lock")
}

fn canonical_operation_lock(
    common: &Path,
    identity: &SessionIdentity,
    wait: bool,
) -> Result<Option<HeldFlock>> {
    let path = common.join(CANONICAL_OPERATION_LOCK_RELATIVE);
    with_canonical_lock_identity(identity, || {
        let parent = path
            .parent()
            .context("canonical operation lock has no parent")?;
        let parent_metadata = fs::symlink_metadata(parent)
            .with_context(|| format!("inspect canonical lock directory {}", parent.display()))?;
        ensure!(
            !parent_metadata.file_type().is_symlink()
                && parent_metadata.is_dir()
                && parent_metadata.uid() == identity.uid
                && parent_metadata.permissions().mode() & 0o002 == 0,
            "canonical lock directory has unsafe ownership or permissions"
        );
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open canonical operation lock {}", path.display()))?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == identity.uid
                && metadata.permissions().mode() & 0o002 == 0,
            "canonical operation lock has unsafe ownership or permissions"
        );
        let lock = match HeldFlock::acquire(
            file,
            LockMode::Exclusive,
            true,
            CrossProcessLockPurpose::CanonicalRestart,
        )? {
            Ok(lock) => lock,
            Err((_file, LockAttempt::Contended)) if !wait => return Ok(None),
            Err((mut file, LockAttempt::Contended)) => {
                let detail = read_lock_context(&file)
                    .ok()
                    .flatten()
                    .map_or_else(|| "unavailable".to_owned(), |context| context.describe());
                eprintln!(
                    "Waiting to restart SeedDesk until the canonical build or merge finishes. Published acquisition context: {detail}"
                );
                loop {
                    match HeldFlock::acquire(
                        file,
                        LockMode::Exclusive,
                        false,
                        CrossProcessLockPurpose::CanonicalRestart,
                    )? {
                        Ok(lock) => break lock,
                        Err((unlocked, LockAttempt::Interrupted)) => file = unlocked,
                        Err(_contended) => {
                            bail!("a blocking canonical restart lock reported contention")
                        }
                    }
                }
            }
            Err(_interrupted) => {
                bail!("the canonical restart lock was interrupted before acquisition")
            }
        };
        publish_lock_context(
            lock.file(),
            CrossProcessLockPurpose::CanonicalRestart,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
        )?;
        Ok(Some(lock))
    })
}

fn with_canonical_lock_identity<T>(
    identity: &SessionIdentity,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    ensure!(
        unsafe { libc::geteuid() } == identity.uid
            && identity.uid != 0
            && unsafe { libc::getegid() } == identity.gid,
        "canonical source and locks are read only as the account"
    );
    operation()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detached_account_restart_reclaims_staging_and_preserves_a_replacement() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(".account-restart-fixture");
        std::fs::create_dir(&path).unwrap();
        let directory = std::fs::File::open(&path).unwrap();
        use std::os::unix::fs::MetadataExt;
        let metadata = directory.metadata().unwrap();
        let guard = super::AccountRestartStaging {
            path: path.clone(),
            identity: (metadata.dev(), metadata.ino()),
            _directory: directory,
        };
        seeddesk_atomic_file::write(path.join("copied-controller"), b"copied bytes").unwrap();
        drop(guard);
        assert!(!path.exists());
        std::fs::create_dir(&path).unwrap();
        let directory = std::fs::File::open(&path).unwrap();
        let metadata = directory.metadata().unwrap();
        let guard = super::AccountRestartStaging {
            path: path.clone(),
            identity: (metadata.dev(), metadata.ino()),
            _directory: directory,
        };
        let held = root.path().join("renamed");
        std::fs::rename(&path, &held).unwrap();
        std::fs::create_dir(&path).unwrap();
        seeddesk_atomic_file::write(path.join("new"), b"new bytes").unwrap();
        drop(guard);
        assert_eq!(std::fs::read(path.join("new")).unwrap(), b"new bytes");
        assert!(held.is_dir());
    }
    #[test]
    fn account_workers_acquire_the_canonical_lock_without_a_root_transition() {
        let identity = crate::artifacts::probe::current_account_identity().unwrap();
        assert_ne!(identity.uid, 0, "controller tests run as the account");
        let common = tempfile::tempdir().unwrap();
        let path = common.path().join(CANONICAL_OPERATION_LOCK_RELATIVE);
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent).unwrap();
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
        let lock = acquire_canonical_operation_lock(common.path(), &identity).unwrap();
        assert_eq!(lock.file().metadata().unwrap().uid(), identity.uid);
        assert!(
            canonical_operation_lock(common.path(), &identity, false)
                .unwrap()
                .is_none(),
            "login refresh must not wait for the launch that waits for it"
        );
        drop(lock);
        drop(acquire_canonical_operation_lock(common.path(), &identity).unwrap());

        let mut foreign = identity.clone();
        foreign.uid ^= 1;
        assert!(with_canonical_lock_identity::<()>(&foreign, || {
            panic!("foreign credentials must never enter the lock operation")
        })
        .is_err());
        foreign = identity;
        foreign.gid ^= 1;
        assert!(with_canonical_lock_identity::<()>(&foreign, || {
            panic!("foreign group must never enter the lock operation")
        })
        .is_err());
    }
}
