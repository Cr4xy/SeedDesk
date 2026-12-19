//! Trusted host programs the root controller runs.
//!
//! Distribution aliases are resolved before execution. Installed SeedDesk
//! artifacts keep the separate strict verifier that refuses all symlinks.

use crate::owner_is_immutable_root;
use anyhow::{bail, Context, Result};
use std::{
    collections::VecDeque,
    ffi::OsString,
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

pub const APPARMOR_PARSER_PATH: &str = "/usr/sbin/apparmor_parser";

/// Pure ordered selection: a probe returns None for absence, a verified path
/// for success, or an error that stops selection. An unsafe preferred entry
/// must never be hidden by a later fallback. No filesystem or environment is
/// read here; the caller supplies the whole probing and verification policy.
pub fn first_verified_path(
    candidates: &[&str],
    mut probe: impl FnMut(&Path) -> Result<Option<PathBuf>>,
) -> Result<PathBuf> {
    for candidate in candidates {
        if let Some(path) = probe(Path::new(candidate))? {
            return Ok(path);
        }
    }
    bail!(
        "no file was found at the known locations: {}",
        candidates.join(", ")
    )
}

/// Resolve every alias through immutable-root-owned links in protected
/// directories, then apply the strict verifier to the real executable.
/// Linux symlink modes do not control replacement: the verified containing
/// directory protects each link. Relative targets start at that directory.
pub fn resolved_system_executable(path: impl AsRef<Path>, label: &str) -> Result<PathBuf> {
    let path = path.as_ref();
    resolved_system_executable_with(&HostFilesystem, path, label)?.with_context(|| {
        format!(
            "resolve system application {label:?} executable {}",
            path.display()
        )
    })
}

trait SystemFilesystem {
    fn metadata(&self, path: &Path) -> io::Result<StablePathMetadata>;
    fn read_link(&self, path: &Path) -> io::Result<PathBuf>;
    fn immutable_owner(&self, uid: u32) -> bool {
        owner_is_immutable_root(uid)
    }
}

struct HostFilesystem;
impl SystemFilesystem for HostFilesystem {
    fn metadata(&self, path: &Path) -> io::Result<StablePathMetadata> {
        fs::symlink_metadata(path).map(|metadata| StablePathMetadata::from_metadata(&metadata))
    }
    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        fs::read_link(path)
    }
}

fn resolved_system_executable_with(
    filesystem: &impl SystemFilesystem,
    path: &Path,
    label: &str,
) -> Result<Option<PathBuf>> {
    resolved_system_path_with(filesystem, path, label, StableSystemEntryKind::Executable)
}

fn resolved_system_path_with(
    filesystem: &impl SystemFilesystem,
    path: &Path,
    label: &str,
    leaf_kind: StableSystemEntryKind,
) -> Result<Option<PathBuf>> {
    let components = path.components().collect::<Vec<_>>();
    if components.len() < 2
        || !matches!(components.first(), Some(Component::RootDir))
        || components
            .iter()
            .skip(1)
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        bail!("{label} {} is not a clean absolute path", path.display());
    }
    let mut pending = components
        .iter()
        .skip(1)
        .map(|component| (component.as_os_str().to_owned(), false))
        .collect::<VecDeque<(OsString, bool)>>();
    let mut current = PathBuf::from("/");
    validate_entry_with(
        filesystem,
        &current,
        filesystem.metadata(&current)?,
        StableSystemEntryKind::Directory,
        label,
    )?;
    let mut links = 0;
    while let Some((component, link_target)) = pending.pop_front() {
        if component == ".." {
            current.pop();
            continue;
        }
        current.push(component);
        let metadata = match filesystem.metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !link_target => {
                return Ok(None)
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect {label} path component {}", current.display())
                })
            }
        };
        if metadata.is_symlink {
            if !filesystem.immutable_owner(metadata.uid) {
                bail!(
                    "{label} symlink {} is owned by mutable UID {}, not root",
                    current.display(),
                    metadata.uid
                );
            }
            links += 1;
            if links > 40 {
                bail!("{label} {} follows too many symlinks", path.display());
            }
            let target = filesystem
                .read_link(&current)
                .with_context(|| format!("read {label} symlink {}", current.display()))?;
            current.pop();
            if target.is_absolute() {
                current = PathBuf::from("/");
            }
            let mut expanded = VecDeque::new();
            for component in target.components() {
                match component {
                    Component::RootDir | Component::CurDir => {}
                    Component::Normal(name) => expanded.push_back((name.to_owned(), true)),
                    Component::ParentDir => expanded.push_back((OsString::from(".."), true)),
                    Component::Prefix(_) => bail!("{label} symlink target is not a system path"),
                }
            }
            expanded.append(&mut pending);
            pending = expanded;
        } else {
            validate_entry_with(
                filesystem,
                &current,
                metadata,
                if pending.is_empty() {
                    leaf_kind
                } else {
                    StableSystemEntryKind::Directory
                },
                label,
            )?;
        }
    }
    verify_stable_system_path_with(filesystem, &current, label, leaf_kind)?;
    Ok(Some(current))
}

fn validate_entry_with(
    filesystem: &impl SystemFilesystem,
    path: &Path,
    metadata: StablePathMetadata,
    kind: StableSystemEntryKind,
    label: &str,
) -> Result<()> {
    validate_entry_with_owner(
        path,
        metadata,
        kind,
        label,
        filesystem.immutable_owner(metadata.uid),
    )
}

#[derive(Clone, Copy, Debug)]
pub struct StablePathMetadata {
    pub uid: u32,
    pub mode: u32,
    pub is_symlink: bool,
    pub is_file: bool,
    pub is_directory: bool,
}

impl StablePathMetadata {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            uid: metadata.uid(),
            mode: metadata.permissions().mode(),
            is_symlink: metadata.file_type().is_symlink(),
            is_file: metadata.is_file(),
            is_directory: metadata.is_dir(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StableSystemEntryKind {
    Directory,
    RegularFile,
    Executable,
}

pub fn verify_stable_system_executable(path: &Path, label: &str) -> Result<()> {
    verify_stable_system_path(path, label, StableSystemEntryKind::Executable)
}

pub fn verify_stable_system_regular_file(path: &Path, label: &str) -> Result<()> {
    verify_stable_system_path(path, label, StableSystemEntryKind::RegularFile)
}

fn verify_stable_system_path(
    path: &Path,
    label: &str,
    leaf_kind: StableSystemEntryKind,
) -> Result<()> {
    verify_stable_system_path_with(&HostFilesystem, path, label, leaf_kind)
}

fn verify_stable_system_path_with(
    filesystem: &impl SystemFilesystem,
    path: &Path,
    label: &str,
    leaf_kind: StableSystemEntryKind,
) -> Result<()> {
    if !path.is_absolute() {
        bail!("{label} {} is not an absolute path", path.display());
    }
    let components = path.components().collect::<Vec<_>>();
    if components.len() < 2
        || !matches!(components.first(), Some(std::path::Component::RootDir))
        || components
            .iter()
            .skip(1)
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        bail!("{label} {} is not a clean absolute path", path.display());
    }

    let root_metadata = filesystem
        .metadata(Path::new("/"))
        .context("inspect system application root")?;
    validate_entry_with(
        filesystem,
        Path::new("/"),
        root_metadata,
        StableSystemEntryKind::Directory,
        label,
    )?;
    let mut current = PathBuf::from("/");
    for (index, component) in components.iter().skip(1).enumerate() {
        let std::path::Component::Normal(component) = component else {
            unreachable!("clean system path components were checked above");
        };
        current.push(component);
        let metadata = filesystem
            .metadata(&current)
            .with_context(|| format!("inspect {label} path component {}", current.display()))?;
        validate_entry_with(
            filesystem,
            &current,
            metadata,
            if index + 2 == components.len() {
                leaf_kind
            } else {
                StableSystemEntryKind::Directory
            },
            label,
        )?;
    }
    Ok(())
}

fn validate_entry_with_owner(
    path: &Path,
    metadata: StablePathMetadata,
    kind: StableSystemEntryKind,
    label: &str,
    immutable_owner: bool,
) -> Result<()> {
    if metadata.is_symlink {
        bail!("{label} path component {} is a symlink", path.display());
    }
    if !immutable_owner {
        bail!(
            "{label} path component {} is owned by mutable UID {}, not root",
            path.display(),
            metadata.uid
        );
    }
    if metadata.mode & 0o022 != 0 {
        bail!(
            "{label} path component {} is writable by group or other users",
            path.display()
        );
    }
    match kind {
        StableSystemEntryKind::Executable => {
            if !metadata.is_file || metadata.mode & 0o111 == 0 {
                bail!(
                    "{label} {} is not an executable regular file",
                    path.display()
                );
            }
        }
        StableSystemEntryKind::RegularFile => {
            if !metadata.is_file {
                bail!("{label} {} is not a regular file", path.display());
            }
        }
        StableSystemEntryKind::Directory => {
            if !metadata.is_directory {
                bail!("{label} parent {} is not a directory", path.display());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "system_executables_tests.rs"]
mod tests;
