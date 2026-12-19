use anyhow::{bail, Context, Result};
use seeddesk::desktop_protocol::{
    MAX_APPLICATIONS, MAX_GENERATION_ARTIFACT_BYTES, MAX_GENERATION_BUNDLE_BYTES,
};
use seeddesk::generation_bundle::{
    DESKTOP_BUNDLE_ENTRY, GENERATION_ARTIFACT_WORKERS, RENDERER_BUNDLE_ENTRY,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::{fs, io};
use uuid::Uuid;
/// Marks candidate bundle rejection, mapped by `main` to `CONTROLLER_BUNDLE_REJECTION_EXIT_CODE` to
/// separate bad bundles from controller failures.
/// Includes artifact probe failures for any reason, treating unprobed candidates as rejections.
#[derive(Debug)]
pub(crate) struct BundleRejection;

impl std::fmt::Display for BundleRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("generation bundle failed verification")
    }
}
pub(crate) fn publish_content_addressed_bundle(
    temporary_bundle: &Path,
    final_bundle: &Path,
    candidate_id: &str,
) -> Result<()> {
    match fs::symlink_metadata(final_bundle) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::rename(temporary_bundle, final_bundle).with_context(|| {
                format!(
                    "atomically publish immutable generation bundle {}",
                    final_bundle.display()
                )
            })?;
        }
        Err(error) => return Err(error).context("inspect content-addressed generation bundle"),
        Ok(_) => {
            let existing_valid = generation_bundle_content_id(final_bundle)
                .is_ok_and(|actual| actual == candidate_id)
                && validate_sealed_generation_bundle(final_bundle).is_ok();
            if existing_valid {
                discard_generation_bundle(temporary_bundle)?;
                return Ok(());
            }

            let parent = final_bundle
                .parent()
                .context("content-addressed generation bundle has no parent")?;
            let quarantine = parent.join(format!(".corrupt-{candidate_id}-{}", Uuid::new_v4()));
            fs::rename(final_bundle, &quarantine)
                .context("quarantine corrupt content-addressed generation bundle")?;
            if let Err(error) = fs::rename(temporary_bundle, final_bundle) {
                let _ = fs::rename(&quarantine, final_bundle);
                return Err(error).context("replace corrupt content-addressed generation bundle");
            }
            if let Err(error) = discard_generation_bundle(&quarantine) {
                eprintln!(
                    "SeedDesk warning: repaired candidate {candidate_id}, but could not remove quarantine {}: {error:#}",
                    quarantine.display()
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn discard_generation_bundle(bundle: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(bundle)
        .with_context(|| format!("inspect discarded bundle {}", bundle.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        fs::remove_file(bundle)
            .with_context(|| format!("remove unsafe bundle entry {}", bundle.display()))?;
        return Ok(());
    }
    make_directory_tree_writable(bundle)?;
    fs::remove_dir_all(bundle)
        .with_context(|| format!("remove discarded bundle {}", bundle.display()))?;
    Ok(())
}

/// Sets every directory in `directory` to mode 0700 via no-follow descriptors so an account can
/// remove a sealed tree without `CAP_DAC_OVERRIDE`.
/// Traverses with no depth limit and never follows symlinks at the root or below, leaving link
/// targets untouched.
pub(crate) fn make_directory_tree_writable(directory: &Path) -> Result<()> {
    let top =
        open_directory_nofollow(libc::AT_FDCWD, &path_name(directory)?).with_context(|| {
            format!(
                "open directory {} without following links",
                directory.display()
            )
        })?;
    unseal_directory(&top)
}

fn path_name(path: &Path) -> Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).context("path holds a NUL byte")
}

fn open_directory_nofollow(
    parent: std::os::fd::RawFd,
    name: &std::ffi::CStr,
) -> io::Result<fs::File> {
    use std::os::fd::FromRawFd;
    // SAFETY: a live directory descriptor (or AT_FDCWD) and a NUL-terminated
    // name; the returned descriptor is owned on success.
    let fd = unsafe {
        libc::openat(
            parent,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

fn unseal_directory(directory: &fs::File) -> Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    directory.set_permissions(fs::Permissions::from_mode(0o700))?;
    // descriptor-path: in-process lists this process's own pinned directory
    for entry in fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))? {
        let name = std::ffi::CString::new(entry?.file_name().as_bytes())
            .context("directory entry holds a NUL byte")?;
        let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: a live directory descriptor, a NUL-terminated leaf and a
        // writable stat buffer.
        if unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                &mut metadata,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(io::Error::last_os_error()).context("inspect a directory entry");
        }
        if metadata.st_mode & libc::S_IFMT != libc::S_IFDIR {
            continue;
        }
        match open_directory_nofollow(directory.as_raw_fd(), &name) {
            Ok(child) => unseal_directory(&child)?,
            // Replaced by a link or a file since it was inspected: never
            // followed, so nothing of it changes.
            Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {}
            Err(error) => return Err(error).context("open a directory without following links"),
        }
    }
    Ok(())
}

/// Makes verified bundle files read-only and flushes them together so the filesystem can batch
/// journal transactions.
/// Prior copies leave files unsynced; callers still sync directories before renaming the bundle
/// into the catalog.
pub(crate) fn seal_generation_bundle(
    bundle: &Path,
    applications: &BTreeMap<String, PathBuf>,
) -> Result<()> {
    let application_directory = bundle.join("applications");
    let files = [
        bundle.join(DESKTOP_BUNDLE_ENTRY),
        bundle.join(RENDERER_BUNDLE_ENTRY),
    ]
    .into_iter()
    .chain(
        applications
            .keys()
            .map(|artifact| application_directory.join(artifact)),
    )
    .collect::<Vec<_>>();
    seeddesk::ordered_parallel::try_map_in_order(&files, GENERATION_ARTIFACT_WORKERS, |file| {
        set_file_permissions_and_sync(file, 0o500)
    })?;
    fs::set_permissions(&application_directory, fs::Permissions::from_mode(0o500))?;
    fs::set_permissions(bundle, fs::Permissions::from_mode(0o500))?;
    Ok(())
}

pub(crate) fn set_file_permissions_and_sync(path: &Path, mode: u32) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open generation file {} to seal it", path.display()))?;
    if !file.metadata()?.is_file() {
        bail!("generation file {} is not regular", path.display());
    }
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    file.sync_all()
        .with_context(|| format!("sync sealed generation file {}", path.display()))
}

pub(crate) fn generation_bundle_content_id(bundle: &Path) -> Result<String> {
    let applications = generation_bundle_application_paths(bundle)?;
    generation_content_id_from_paths(
        &bundle.join(DESKTOP_BUNDLE_ENTRY),
        &bundle.join(RENDERER_BUNDLE_ENTRY),
        &applications,
    )
}

/// Content-ID hashing lives in `seeddesk::generation_bundle` because the Mutator predicts this
/// exact ID and rejects mismatched previews.
/// Only the bundle size policy enforced during publication belongs to the controller.
pub(crate) fn generation_content_id_from_paths(
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
) -> Result<String> {
    validate_generation_bundle_sizes(desktop, renderer, applications)?;
    seeddesk::generation_bundle::generation_bundle_content_id(desktop, renderer, applications)
}

pub(crate) fn generation_bundle_application_paths(
    bundle: &Path,
) -> Result<BTreeMap<String, PathBuf>> {
    let metadata = fs::symlink_metadata(bundle)
        .with_context(|| format!("inspect generation bundle {}", bundle.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!(
            "generation bundle {} is not a real directory",
            bundle.display()
        );
    }
    let mut top_entries = BTreeSet::new();
    for entry in fs::read_dir(bundle)
        .with_context(|| format!("read generation bundle {}", bundle.display()))?
    {
        if top_entries.len() >= 3 {
            bail!("generation bundle contains more than its three permitted entries");
        }
        let name = entry
            .context("read generation bundle entry")?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("generation bundle entry name is not UTF-8"))?;
        top_entries.insert(name);
    }
    let expected = BTreeSet::from([
        "applications".to_owned(),
        DESKTOP_BUNDLE_ENTRY.to_owned(),
        RENDERER_BUNDLE_ENTRY.to_owned(),
    ]);
    if top_entries != expected {
        bail!("generation bundle contains entries {top_entries:?}, expected exactly {expected:?}");
    }
    require_regular_file_nofollow(&bundle.join(DESKTOP_BUNDLE_ENTRY))?;
    require_regular_file_nofollow(&bundle.join(RENDERER_BUNDLE_ENTRY))?;
    let application_directory = bundle.join("applications");
    let application_metadata = fs::symlink_metadata(&application_directory)
        .context("inspect generation application directory")?;
    if application_metadata.file_type().is_symlink() || !application_metadata.is_dir() {
        bail!("generation application bundle is not a real directory");
    }
    let mut applications = BTreeMap::new();
    for entry in
        fs::read_dir(&application_directory).context("read generation application bundle")?
    {
        if applications.len() >= MAX_APPLICATIONS {
            bail!("generation application bundle contains more than {MAX_APPLICATIONS} artifacts");
        }
        let entry = entry.context("read generation application entry")?;
        let artifact = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("generation application artifact is not UTF-8"))?;
        if !valid_application_artifact_name(&artifact) {
            bail!("generation application artifact name {artifact:?} is unsafe");
        }
        require_regular_file_nofollow(&entry.path())?;
        if applications.insert(artifact, entry.path()).is_some() {
            bail!("generation application bundle contains a duplicate artifact");
        }
    }
    Ok(applications)
}

pub(crate) fn validate_sealed_generation_bundle(
    bundle: &Path,
) -> Result<BTreeMap<String, PathBuf>> {
    let applications = generation_bundle_application_paths(bundle)?;
    for (path, label, directory) in [
        (bundle.to_path_buf(), "generation bundle", true),
        (
            bundle.join("applications"),
            "generation application directory",
            true,
        ),
        (
            bundle.join(DESKTOP_BUNDLE_ENTRY),
            "desktop generation executable",
            false,
        ),
        (
            bundle.join(RENDERER_BUNDLE_ENTRY),
            "render daemon executable",
            false,
        ),
    ] {
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("inspect sealed {label} {}", path.display()))?;
        if metadata.file_type().is_symlink()
            || if directory {
                !metadata.is_dir()
            } else {
                !metadata.is_file()
            }
            || metadata.permissions().mode() & 0o777 != 0o500
        {
            bail!(
                "sealed {label} {} does not have exact mode 0500",
                path.display()
            );
        }
    }
    for (artifact, path) in &applications {
        let metadata = fs::symlink_metadata(path)
            .with_context(|| format!("inspect sealed application {artifact:?}"))?;
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.permissions().mode() & 0o777 != 0o500
        {
            bail!("sealed application {artifact:?} does not have exact mode 0500");
        }
    }
    Ok(applications)
}

pub(crate) fn require_regular_file_nofollow(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect generation file {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!(
            "generation file {} is not a real regular file",
            path.display()
        );
    }
    Ok(())
}

pub(crate) fn validate_generation_bundle_sizes(
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
) -> Result<()> {
    if applications.len() > MAX_APPLICATIONS {
        bail!("generation supplies more than {MAX_APPLICATIONS} bundled artifacts");
    }
    let mut aggregate = bounded_generation_artifact_size(desktop, "desktop generation")?
        .checked_add(bounded_generation_artifact_size(renderer, "render daemon")?)
        .context("generation bundle byte count overflow")?;
    if aggregate > MAX_GENERATION_BUNDLE_BYTES {
        bail!(
            "generation bundle is {aggregate} bytes, exceeding the aggregate limit of {MAX_GENERATION_BUNDLE_BYTES}"
        );
    }
    for (artifact, path) in applications {
        aggregate = aggregate
            .checked_add(bounded_generation_artifact_size(
                path,
                &format!("bundled application {artifact:?}"),
            )?)
            .context("generation bundle byte count overflow")?;
        if aggregate > MAX_GENERATION_BUNDLE_BYTES {
            bail!(
                "generation bundle is {aggregate} bytes, exceeding the aggregate limit of {MAX_GENERATION_BUNDLE_BYTES}"
            );
        }
    }
    Ok(())
}

fn bounded_generation_artifact_size(path: &Path, label: &str) -> Result<u64> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {label} size at {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("{label} {} is not a real regular file", path.display());
    }
    if metadata.len() > MAX_GENERATION_ARTIFACT_BYTES {
        bail!(
            "{label} {} is {} bytes, exceeding the per-artifact limit of {MAX_GENERATION_ARTIFACT_BYTES}",
            path.display(),
            metadata.len()
        );
    }
    Ok(metadata.len())
}

pub(crate) fn valid_application_artifact_name(artifact: &str) -> bool {
    !artifact.is_empty()
        && artifact.len() <= 64
        && artifact.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
}
