//! Trusted host programs, shared by the controller, broker and desktop.
//!
//! Distribution aliases are resolved before execution. Installed SeedDesk
//! artifacts keep the separate strict verifier that refuses all symlinks.

use crate::system::owner_is_immutable_root;
use anyhow::{bail, Context, Result};
use std::{
    collections::VecDeque,
    ffi::OsString,
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

pub const RUNUSER_PATH: &str = "/usr/sbin/runuser";
pub const APPARMOR_PARSER_PATH: &str = "/usr/sbin/apparmor_parser";

/// Known locations in preference order; the existing Ubuntu location stays first.
#[derive(Clone, Copy)]
pub struct SystemExecutable {
    pub candidates: &'static [&'static str],
}

pub const UDISKS_DAEMON: SystemExecutable = SystemExecutable {
    candidates: &["/usr/libexec/udisks2/udisksd", "/usr/lib/udisks2/udisksd"],
};
pub const DOCUMENT_PORTAL: SystemExecutable = SystemExecutable {
    candidates: &[
        "/usr/libexec/xdg-document-portal",
        "/usr/lib/xdg-document-portal",
    ],
};
pub const PERMISSION_STORE: SystemExecutable = SystemExecutable {
    candidates: &[
        "/usr/libexec/xdg-permission-store",
        "/usr/lib/xdg-permission-store",
    ],
};

/// Distribution-installed GVfs processes. Backends and USB monitors share one
/// service-owned bus; these are path aliases, never alternate transports.
pub const GVFS_DAEMON: SystemExecutable = SystemExecutable {
    candidates: &["/usr/libexec/gvfsd", "/usr/lib/gvfsd"],
};
pub const GVFS_FUSE: SystemExecutable = SystemExecutable {
    candidates: &["/usr/libexec/gvfsd-fuse", "/usr/lib/gvfsd-fuse"],
};
pub const GVFS_MTP: SystemExecutable = SystemExecutable {
    candidates: &["/usr/libexec/gvfsd-mtp", "/usr/lib/gvfsd-mtp"],
};
pub const GVFS_GPHOTO2: SystemExecutable = SystemExecutable {
    candidates: &["/usr/libexec/gvfsd-gphoto2", "/usr/lib/gvfsd-gphoto2"],
};
pub const GVFS_SMB: SystemExecutable = SystemExecutable {
    candidates: &["/usr/libexec/gvfsd-smb", "/usr/lib/gvfsd-smb"],
};
pub const GVFS_DAV: SystemExecutable = SystemExecutable {
    candidates: &["/usr/libexec/gvfsd-dav", "/usr/lib/gvfsd-dav"],
};
pub const GVFS_NFS: SystemExecutable = SystemExecutable {
    candidates: &["/usr/libexec/gvfsd-nfs", "/usr/lib/gvfsd-nfs"],
};
pub const GVFS_SMB_BROWSE: SystemExecutable = SystemExecutable {
    candidates: &["/usr/libexec/gvfsd-smb-browse", "/usr/lib/gvfsd-smb-browse"],
};
pub const GVFS_MTP_MONITOR: SystemExecutable = SystemExecutable {
    candidates: &[
        "/usr/libexec/gvfs-mtp-volume-monitor",
        "/usr/lib/gvfs-mtp-volume-monitor",
    ],
};
pub const GVFS_GPHOTO2_MONITOR: SystemExecutable = SystemExecutable {
    candidates: &[
        "/usr/libexec/gvfs-gphoto2-volume-monitor",
        "/usr/lib/gvfs-gphoto2-volume-monitor",
    ],
};

impl SystemExecutable {
    pub fn resolve(self, label: &str) -> Result<PathBuf> {
        resolve_system_executable_candidates(self.candidates, label)
    }

    pub fn resolve_with_context(
        self,
        label: &str,
        context: impl Fn(&Path) -> String,
    ) -> Result<PathBuf> {
        resolve_with_context(
            self.candidates,
            label,
            StableSystemEntryKind::Executable,
            context,
        )
    }
}

/// A protected system resource with administrator-before-vendor precedence.
#[derive(Clone, Copy)]
pub struct SystemRegularFile {
    pub candidates: &'static [&'static str],
}

pub const POLKIT_PAM: SystemRegularFile = SystemRegularFile {
    candidates: &["/etc/pam.d/polkit-1", "/usr/lib/pam.d/polkit-1"],
};

/// Native GIO modules needed for remote files and USB volume discovery.
pub const GVFS_DBUS_MODULE: SystemRegularFile = SystemRegularFile {
    candidates: &[
        "/usr/lib/x86_64-linux-gnu/gio/modules/libgvfsdbus.so",
        "/usr/lib/gio/modules/libgvfsdbus.so",
        "/usr/lib64/gio/modules/libgvfsdbus.so",
    ],
};
pub const GVFS_REMOTE_VOLUME_MONITOR_MODULE: SystemRegularFile = SystemRegularFile {
    candidates: &[
        "/usr/lib/x86_64-linux-gnu/gio/modules/libgioremote-volume-monitor.so",
        "/usr/lib/gio/modules/libgioremote-volume-monitor.so",
        "/usr/lib64/gio/modules/libgioremote-volume-monitor.so",
    ],
};

impl SystemRegularFile {
    pub fn resolve_with_context(
        self,
        label: &str,
        context: impl Fn(&Path) -> String,
    ) -> Result<PathBuf> {
        resolve_with_context(
            self.candidates,
            label,
            StableSystemEntryKind::RegularFile,
            context,
        )
    }
}

fn resolve_with_context(
    candidates: &[&str],
    label: &str,
    kind: StableSystemEntryKind,
    context: impl Fn(&Path) -> String,
) -> Result<PathBuf> {
    let mut found = false;
    let result = first_verified_path(candidates, |path| {
        let result = resolved_system_path_with(&HostFilesystem, path, label, kind);
        if !matches!(result, Ok(None)) {
            found = true;
        }
        result.with_context(|| context(path))
    });
    if found {
        result
    } else {
        result.with_context(|| context(Path::new(candidates.first().copied().unwrap_or("/"))))
    }
}

/// Resolve a caller-supplied ordered list through the same trusted walk as
/// the product's known system programs. Only absence permits a fallback.
pub fn resolve_system_executable_candidates(candidates: &[&str], label: &str) -> Result<PathBuf> {
    first_verified_path(candidates, |path| {
        resolved_system_executable_with(&HostFilesystem, path, label)
    })
}

/// Pure ordered selection where None falls through only on absence and errors stop selection so an
/// unsafe preferred entry is never hidden by a fallback. Reads no filesystem or environment; the
/// caller supplies probing and policy.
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

/// Linux ignores symlink modes, so link replacement is prevented by verifying each containing
/// directory.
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

/// The same strict verification with the broker's existing diagnostic wording.
pub fn verify_stable_system_application_executable(path: &Path, label: &str) -> Result<()> {
    verify_stable_system_path_with_messages(
        &HostFilesystem,
        path,
        label,
        StableSystemEntryKind::Executable,
        VerificationMessages::Broker,
    )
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
    verify_stable_system_path_with_messages(
        filesystem,
        path,
        label,
        leaf_kind,
        VerificationMessages::Controller,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VerificationMessages {
    Controller,
    Broker,
}

fn verify_stable_system_path_with_messages(
    filesystem: &impl SystemFilesystem,
    path: &Path,
    label: &str,
    leaf_kind: StableSystemEntryKind,
    messages: VerificationMessages,
) -> Result<()> {
    if !path.is_absolute() {
        if messages == VerificationMessages::Broker {
            bail!("system application {label:?} executable must be absolute");
        }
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
        if messages == VerificationMessages::Broker {
            if components.len() < 2 {
                bail!("system application {label:?} executable cannot be the filesystem root");
            }
            bail!("system application {label:?} executable has an unsafe path component");
        }
        bail!("{label} {} is not a clean absolute path", path.display());
    }

    let root_metadata = filesystem
        .metadata(Path::new("/"))
        .context("inspect system application root")?;
    validate_entry_with_messages(
        filesystem,
        Path::new("/"),
        root_metadata,
        StableSystemEntryKind::Directory,
        label,
        messages,
    )?;
    let mut current = PathBuf::from("/");
    for (index, component) in components.iter().skip(1).enumerate() {
        let std::path::Component::Normal(component) = component else {
            unreachable!("clean system path components were checked above");
        };
        current.push(component);
        let metadata = filesystem
            .metadata(&current)
            .with_context(|| match messages {
                VerificationMessages::Controller => {
                    format!("inspect {label} path component {}", current.display())
                }
                VerificationMessages::Broker => format!(
                    "inspect system application {label:?} path component {}",
                    current.display()
                ),
            })?;
        validate_entry_with_messages(
            filesystem,
            &current,
            metadata,
            if index + 2 == components.len() {
                leaf_kind
            } else {
                StableSystemEntryKind::Directory
            },
            label,
            messages,
        )?;
    }
    Ok(())
}

fn validate_entry_with_messages(
    filesystem: &impl SystemFilesystem,
    path: &Path,
    metadata: StablePathMetadata,
    kind: StableSystemEntryKind,
    label: &str,
    messages: VerificationMessages,
) -> Result<()> {
    let result = validate_entry_with(filesystem, path, metadata, kind, label);
    if result.is_ok() || messages == VerificationMessages::Controller {
        return result;
    }
    // Verification above is shared; only the broker's original explanation of
    // the failed predicate differs from the controller's diagnostic.
    if path == Path::new("/") {
        bail!("system application {label:?} filesystem root is not root-owned and immutable");
    }
    if metadata.is_symlink
        || !filesystem.immutable_owner(metadata.uid)
        || metadata.mode & 0o022 != 0
    {
        bail!(
            "system application {label:?} path component {} must be a non-symlink owned by root and not writable by group or other",
            path.display()
        );
    }
    match kind {
        StableSystemEntryKind::Directory => bail!(
            "system application {label:?} path component {} is not a directory",
            path.display()
        ),
        StableSystemEntryKind::Executable => bail!(
            "system application {label:?} executable {} is not an executable regular file",
            path.display()
        ),
        StableSystemEntryKind::RegularFile => result,
    }
}

pub fn validate_stable_system_path_entry(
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
        owner_is_immutable_root(metadata.uid),
    )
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
