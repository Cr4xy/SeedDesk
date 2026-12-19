use std::{
    collections::{BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

/// A root-owned, ordinary executable which selects SeedDesk's AppArmor
/// user-namespace exception. It grants no host credentials or filesystem access.
pub const USER_NAMESPACE_EXEC: &str = crate::locations::USER_NAMESPACE_EXEC;

/// Returns the AppArmor user-ns entry when this account may run it; other accounts, un-packaged
/// hosts, and sandboxes hiding it run directly.
/// The host's user-namespace policy then governs them, as entry descendants already inherit the
/// exception.
fn namespace_entry(entry: &Path) -> Option<&Path> {
    use rustix::fs::{accessat, Access, AtFlags, CWD};
    (entry.is_file() && accessat(CWD, entry, Access::EXEC_OK, AtFlags::EACCESS).is_ok())
        .then_some(entry)
}

pub fn namespace_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    namespace_command_at(Path::new(USER_NAMESPACE_EXEC), program)
}

/// [`namespace_command`] for an entry at `entry`, which a test can make usable or not.
pub fn namespace_command_at(
    entry: &Path,
    program: impl AsRef<std::ffi::OsStr>,
) -> std::process::Command {
    if let Some(entry) = namespace_entry(entry) {
        let mut command = std::process::Command::new(entry);
        command.arg(program);
        command
    } else {
        std::process::Command::new(program)
    }
}

pub fn background_namespace_command(program: &Path) -> std::io::Result<std::process::Command> {
    background_namespace_command_at(Path::new(USER_NAMESPACE_EXEC), program)
}

fn background_namespace_command_at(
    entry: &Path,
    program: &Path,
) -> std::io::Result<std::process::Command> {
    if let Some(entry) = namespace_entry(entry) {
        let mut command = crate::gate_priority::background_work_command(entry)?;
        command.arg(program);
        Ok(command)
    } else {
        crate::gate_priority::background_work_command(program)
    }
}

/// One immutable compiler payload store for every builder of this repository,
/// irrespective of the filesystem holding its writable compilation targets.
pub fn compiler_cache_directory(common_git_directory: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let mut directory = common_git_directory.to_path_buf();
    for component in ["seeddesk", "compiler-cache"] {
        directory.push(component);
        match fs::DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("create shared dependency compilation cache"),
        }
        let metadata = fs::symlink_metadata(&directory)?;
        if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
            bail!("shared dependency compilation cache must be an owned real directory");
        }
    }
    Ok(directory)
}

/// Where [`dependency_record_cache_directory`] lies below an account home.
/// Keep it in step with `scripts/dependency_record_cache.py` and its own copy
/// in `root/scripts/`.
pub const DEPENDENCY_RECORDS_RELATIVE: &str = ".cache/seeddesk/dependency-records";

/// Uses NSS home rather than /tmp or $HOME because sandboxes and logins isolate /tmp and redirect
/// $HOME.
pub fn dependency_record_cache_directory() -> Result<PathBuf> {
    dependency_record_cache_directory_in(&account_home()?)
}

/// Where [`dependency_record_cache_directory`] lies, without creating it:
/// for observers that only read what the cache's clients publish there.
pub fn dependency_record_cache_path() -> Result<PathBuf> {
    Ok(account_home()?.join(DEPENDENCY_RECORDS_RELATIVE))
}

/// Create missing ancestors privately below home and verify the store and its v1 dir are private
/// and account-owned.
/// Sandboxes bind the store itself, so v1 keeps the permissions the Python client validates.
pub fn dependency_record_cache_directory_in(home: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let store = private_store_below(home, DEPENDENCY_RECORDS_RELATIVE)
        .context("the shared public dependency cache")?;
    let version = store.join("v1");
    create_owned_directory(&version).context("the shared public dependency cache")?;
    if fs::symlink_metadata(&version)?.permissions().mode() & 0o077 != 0 {
        bail!("the shared public dependency cache must be a private owned directory");
    }
    Ok(store)
}

/// Where the crates.io crate standing table lies below an account home. Keep
/// it in step with `PUBLISHED_RELATIVE` in `scripts/crate_standing.py` and in
/// its own copy in `root/scripts/`.
pub const CRATE_STANDING_RELATIVE: &str = ".cache/seeddesk/crate-standing";

/// Account's crates.io standing table (table under CRATE_STANDING_RELATIVE), created eagerly so
/// read-only sandbox binds always find it.
/// Only unsandboxed processes rebuild it; sandboxes bind table read-only while the rebuild lock and
/// DB dump stay outside.
pub fn crate_standing_table_directory() -> Result<PathBuf> {
    crate_standing_table_directory_in(&account_home()?)
}

/// [`crate_standing_table_directory`] below `home`: missing ancestors are
/// created private, and the folder and its `table` must be private
/// directories this account owns.
pub fn crate_standing_table_directory_in(home: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let folder =
        private_store_below(home, CRATE_STANDING_RELATIVE).context("the crate standing table")?;
    let table = folder.join("table");
    create_owned_directory(&table).context("the crate standing table")?;
    if fs::symlink_metadata(&table)?.permissions().mode() & 0o077 != 0 {
        bail!("the crate standing table must be a private owned directory");
    }
    Ok(table)
}

/// Durable person dependency approval lists owned by the Merge Manager,
/// separate from writable public-record caches.
pub const DEPENDENCY_APPROVALS_RELATIVE: &str = ".local/share/seeddesk/dependency-approvals/v1";

/// Where the account's dependency approval lists live, without creating the
/// directory: file existence is the switch, so reading must never create it.
pub fn dependency_approvals_path() -> Result<PathBuf> {
    Ok(dependency_approvals_path_in(&account_home()?))
}

#[must_use]
pub fn dependency_approvals_path_in(home: &Path) -> PathBuf {
    home.join(DEPENDENCY_APPROVALS_RELATIVE)
}

/// The account's NSS home: every sandbox and remote runner names the same.
fn account_home() -> Result<PathBuf> {
    Ok(crate::authentication::identity::by_uid(unsafe { libc::geteuid() })?.home)
}

/// Create `relative` below `home` through real directories this account
/// owns, the last of them private.
fn private_store_below(home: &Path, relative: &str) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if !home.is_absolute() || home == Path::new("/") {
        bail!("an account store needs an absolute account home other than /");
    }
    let mut directory = home.to_path_buf();
    for component in Path::new(relative).components() {
        directory.push(component);
        create_owned_directory(&directory)?;
    }
    if fs::symlink_metadata(&directory)?.permissions().mode() & 0o077 != 0 {
        bail!("{} must be a private directory", directory.display());
    }
    Ok(directory)
}

fn create_owned_directory(directory: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).with_context(|| format!("create {}", directory.display())),
    }
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "{} must be a real directory this account owns",
            directory.display()
        );
    }
    Ok(())
}

/// Where [`shared_build_cache_directory`] lies below an account home. Keep it
/// in step with `scripts/shared_build_cache.py`.
pub const SHARED_BUILD_CACHE_RELATIVE: &str = ".cache/seeddesk/shared-build-cache";

/// Content-hashed public build inputs (re-verified on reuse) shared writable across sandboxes,
/// isolating them from unsandboxed programs in ~/.cache/seeddesk.
/// Uses NSS home rather than HOME or XDG_CACHE_HOME so all sandboxes and remote runners share the
/// same store.
pub fn shared_build_cache_directory() -> Result<PathBuf> {
    shared_build_cache_directory_in(&account_home()?)
}

/// [`shared_build_cache_directory`] below `home`: missing ancestors are
/// created private, and the store itself must be a private directory this
/// account owns.
pub fn shared_build_cache_directory_in(home: &Path) -> Result<PathBuf> {
    private_store_below(home, SHARED_BUILD_CACHE_RELATIVE).context("the shared build cache")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolverBinding {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub parent: PathBuf,
}

/// Preserve /etc/resolv.conf when it depends on /run without exposing /run or its resolver dir
/// (protecting SeedDesk's control socket).
/// Binds a published content copy via published_resolver_binding_for, never the live file itself.
pub fn resolver_binding(resolv_conf: &Path) -> Result<Option<ResolverBinding>> {
    published_resolver_binding_for(
        resolv_conf,
        Path::new("/run"),
        Path::new(crate::locations::RUNTIME_DIRECTORY),
        &resolver_copy_directory()?,
    )
}

/// Bind-mount a content-addressed copy rather than /run/... directly: systemd-resolved renames over
/// resolv.conf, breaking nested sandboxes on the unlinked inode.
pub fn published_resolver_binding_for(
    resolv_conf: &Path,
    runtime_root: &Path,
    private_runtime: &Path,
    published: &Path,
) -> Result<Option<ResolverBinding>> {
    let Some(mut binding) = resolver_binding_for(resolv_conf, runtime_root, private_runtime)?
    else {
        return Ok(None);
    };
    let contents = fs::read(&binding.source)
        .with_context(|| format!("read resolver file {}", binding.source.display()))?;
    binding.source = publish_resolver_copy(published, &contents)?;
    Ok(Some(binding))
}

/// This account's private directory of published resolver copies, in the
/// temporary directory every sandbox setup of this process can write to.
fn resolver_copy_directory() -> Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let uid = unsafe { libc::geteuid() };
    let directory = std::env::temp_dir().join(format!("seeddesk-resolver-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("create the private resolver copy directory"),
    }
    let metadata = fs::symlink_metadata(&directory)?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.permissions().mode() & 0o077 != 0 {
        bail!("the resolver copy directory must be a private owned directory");
    }
    Ok(directory)
}

/// Publish a content-named resolver copy below directory without replacing existing entries.
/// Writes a temp file whole and links it into place so concurrent sandboxes bind the exact content
/// they resolved.
fn publish_resolver_copy(directory: &Path, contents: &[u8]) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let digest = Sha256::digest(contents)
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let published = directory.join(format!("resolver-{digest}"));
    if fs::symlink_metadata(&published).is_ok_and(|metadata| metadata.is_file()) {
        return Ok(published);
    }
    let staged = directory.join(format!(
        ".resolver-{digest}.{}.{}.partial",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let linked = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&staged)
        .and_then(|mut file| file.write_all(contents))
        .and_then(|()| match fs::hard_link(&staged, &published) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            linked => linked,
        });
    let removed = fs::remove_file(&staged);
    linked.context("publish the sandbox's resolver copy")?;
    removed.context("remove the staged resolver copy")?;
    Ok(published)
}

pub fn resolver_binding_for(
    resolv_conf: &Path,
    runtime_root: &Path,
    private_runtime: &Path,
) -> Result<Option<ResolverBinding>> {
    let metadata = fs::symlink_metadata(resolv_conf)
        .with_context(|| format!("inspect resolver configuration {}", resolv_conf.display()))?;
    if !metadata.file_type().is_symlink() {
        return Ok(None);
    }

    let runtime_root = normalize_absolute_path(runtime_root)?;
    let private_runtime = normalize_absolute_path(private_runtime)?;
    if !private_runtime.starts_with(&runtime_root) || private_runtime == runtime_root {
        bail!(
            "private runtime {} must be strictly below {}",
            private_runtime.display(),
            runtime_root.display()
        );
    }
    let destination = first_runtime_path_in_resolution(resolv_conf, &runtime_root)?;
    let source = fs::canonicalize(resolv_conf)
        .with_context(|| format!("resolve resolver configuration {}", resolv_conf.display()))?;
    let source_metadata = fs::metadata(&source)
        .with_context(|| format!("inspect resolver file {}", source.display()))?;
    if !source_metadata.is_file() {
        bail!("resolver target {} is not a regular file", source.display());
    }

    // Canonicalizing catches aliases whose final file remains in the runtime;
    // lexical traversal also catches aliases that enter it and later leave.
    let destination = if let Some(destination) = destination {
        destination
    } else if source.starts_with(&runtime_root) {
        source.clone()
    } else {
        return Ok(None);
    };
    if source.starts_with(&private_runtime) || destination.starts_with(&private_runtime) {
        bail!(
            "refusing to expose SeedDesk runtime state as resolver configuration: {}",
            source.display()
        );
    }
    let parent = destination
        .parent()
        .context("resolver target must be a file below /run")?
        .to_owned();
    Ok(Some(ResolverBinding {
        source,
        destination,
        parent,
    }))
}

fn first_runtime_path_in_resolution(path: &Path, runtime_root: &Path) -> Result<Option<PathBuf>> {
    let path = normalize_absolute_path(path)?;
    let mut pending = path
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(component) => Some(component.to_owned()),
            _ => None,
        })
        .collect::<VecDeque<_>>();
    let mut resolved = PathBuf::from("/");
    let mut expansions = BTreeSet::new();
    let mut expansion_count = 0_u8;
    while let Some(component) = pending.pop_front() {
        resolved.push(component);
        let metadata = fs::symlink_metadata(&resolved)
            .with_context(|| format!("inspect resolver path component {}", resolved.display()))?;
        if !metadata.file_type().is_symlink() {
            continue;
        }
        let link = fs::read_link(&resolved)
            .with_context(|| format!("read resolver symlink {}", resolved.display()))?;
        let target = if link.is_absolute() {
            link
        } else {
            resolved
                .parent()
                .context("resolver symlink has no parent")?
                .join(link)
        };
        let mut expanded = normalize_absolute_path(&target)?;
        for component in &pending {
            expanded.push(component);
        }
        expanded = normalize_absolute_path(&expanded)?;
        if expanded.starts_with(runtime_root) {
            return Ok(Some(expanded));
        }
        expansion_count = expansion_count.saturating_add(1);
        if expansion_count > 40 {
            bail!("resolver symlink chain exceeded 40 expansions");
        }
        if !expansions.insert(expanded.clone()) {
            bail!(
                "resolver symlink chain contains a cycle at {}",
                resolved.display()
            );
        }
        pending = expanded
            .components()
            .filter_map(|component| match component {
                std::path::Component::Normal(component) => Some(component.to_owned()),
                _ => None,
            })
            .collect();
        resolved = PathBuf::from("/");
    }
    Ok(None)
}

fn normalize_absolute_path(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        bail!("path {} is not absolute", path.display());
    }
    let mut normalized = PathBuf::from("/");
    for component in path.components().skip(1) {
        match component {
            std::path::Component::Normal(component) => normalized.push(component),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::RootDir => {}
            std::path::Component::Prefix(_) => {
                bail!("path {} contains an unsupported prefix", path.display())
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        normalized.push("/");
    }
    Ok(normalized)
}

#[cfg(test)]
#[path = "sandbox_tests.rs"]
mod tests;
