//! The host filesystem an agent or build sandbox starts from: the host's own
//! root, read-only, with every entry outside the kept system paths masked
//! where it stands. Masking rather than rebuilding keeps each directory above
//! a kept path the host's own root-owned one, which the root library's trust
//! checks of system paths require of every path component, `/` included.

use crate::gate::DescriptorBinds;
use crate::{Create, EntryKind, HeldDirectory};
use anyhow::{Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    os::fd::AsFd,
    path::{Path, PathBuf},
    process::Command,
};

/// Kept host paths; /sys must stay whole so sealed tests can mount their own sysfs.
const KEPT_HOST_PATHS: &[&str] = &[
    "/usr",
    "/etc",
    "/sys",
    "/var/cache/fontconfig",
    "/var/lib/dpkg/status",
    "/var/lib/dpkg/info",
    "/var/lib/pacman/local",
    // Pacman's preflight reads the sync database too. The host root is
    // already read-only, so exposing it does not grant package changes.
    "/var/lib/pacman/sync",
    "/var/lib/dbus/machine-id",
];

/// Replaced by the sandbox's own mounts right after the root is set up.
const REPLACED_HOST_PATHS: &[&str] = &["/dev", "/proc", "/tmp", "/run"];

/// The host `/etc` entries a Quarantine review cell exposes besides the
/// generated identity files and the certificate bundle.
const QUARANTINE_ETC_ENTRIES: &[&str] = &[
    "/etc/ld.so.cache",
    "/etc/alternatives",
    "/etc/localtime",
    "/etc/os-release",
];

/// Host paths where supported distributions store the trusted certificate
/// bundle, checked in order for Quarantine review cells.
const QUARANTINE_CERTIFICATE_BUNDLES: [&str; 2] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
];

const QUARANTINE_SYS_FILES: &[&str] = &[
    "/sys/devices/system/cpu/online",
    "/sys/devices/system/cpu/possible",
];

/// Non-process, non-symlink `/proc` entries left uncovered inside a Quarantine
/// cell.
const QUARANTINE_KEPT_PROC_ENTRIES: &[&str] = &["meminfo", "sys", "version"];

/// Start sandbox from host root read-only and mask non-kept entries (tmpfs for directories,
/// /dev/null otherwise); leave symlinks intact so their targets are kept or masked in place.
pub(super) fn host_root(command: &mut Command) -> Result<()> {
    command.args(["--ro-bind", "/", "/"]);
    mask_unkept(
        command,
        Path::new("/"),
        KEPT_HOST_PATHS,
        REPLACED_HOST_PATHS,
    )
}

/// Starts from an empty root because Quarantine cell programs do not run root-owned ancestor trust
/// checks.
pub(super) fn quarantine_root(command: &mut Command) -> Result<()> {
    let host = Path::new("/");
    command.args(["--ro-bind", "/usr", "/usr"]);
    crate::asset_repositories::sandbox_root::bind_system_aliases(command)
        .map_err(anyhow::Error::msg)?;
    for entry in QUARANTINE_ETC_ENTRIES {
        bind_quarantine_etc_entry(command, host, Path::new(entry))?;
    }
    let bundle = certificate_bundle(host)?;
    command
        .arg("--ro-bind")
        .arg(&bundle)
        .arg("/etc/ssl/certs/ca-certificates.crt");
    command.args([
        "--symlink",
        "certs/ca-certificates.crt",
        "/etc/ssl/cert.pem",
    ]);
    for path in QUARANTINE_SYS_FILES {
        if fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
            command.args(["--ro-bind", path, path]);
        }
    }
    command
        .args(["--dev", "/dev"])
        .args(["--tmpfs", "/dev/shm"])
        .args(["--proc", "/proc"]);
    mask_quarantine_proc(command)?;
    command
        .args(["--tmpfs", "/tmp"])
        .args(["--tmpfs", "/run"])
        .args(["--tmpfs", "/var/tmp"]);
    Ok(())
}

fn resolve_lexical(base: &Path, target: &Path) -> PathBuf {
    use std::path::Component;
    let mut resolved = if target.is_absolute() {
        PathBuf::from("/")
    } else {
        base.to_path_buf()
    };
    for component in target.components() {
        match component {
            Component::RootDir => resolved = PathBuf::from("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => resolved.push(part),
            Component::Prefix(_) => {}
        }
    }
    resolved
}

/// Expose a Quarantine `/etc` entry, skipping missing/dangling links: preserve symlinks targeting
/// under `/usr`, and ro-bind everything else so bwrap resolves targets outside `/usr`.
fn bind_quarantine_etc_entry(
    command: &mut Command,
    host_root: &Path,
    destination: &Path,
) -> Result<()> {
    let relative = destination.strip_prefix("/").unwrap_or(destination);
    let host_path = host_root.join(relative);
    match fs::metadata(&host_path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect the host entry {}", host_path.display()));
        }
    }
    let metadata = fs::symlink_metadata(&host_path)
        .with_context(|| format!("inspect the host entry {}", host_path.display()))?;
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(&host_path)
            .with_context(|| format!("read the host link {}", host_path.display()))?;
        let resolved = resolve_lexical(destination.parent().unwrap_or(Path::new("/")), &target);
        if resolved.starts_with("/usr") && resolved != Path::new("/usr") {
            command.arg("--symlink").arg(&target).arg(destination);
            return Ok(());
        }
    }
    command.arg("--ro-bind").arg(&host_path).arg(destination);
    Ok(())
}

fn certificate_bundle(host_root: &Path) -> Result<PathBuf> {
    for candidate in QUARANTINE_CERTIFICATE_BUNDLES {
        let path = host_root.join(candidate.trim_start_matches('/'));
        if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0) {
            return Ok(path);
        }
    }
    Err(
        anyhow::Error::new(crate::ChatStartupRefusalReason::CertificatesMissing).context(format!(
            "Quarantine review requires a non-empty certificate bundle at {} or {}",
            QUARANTINE_CERTIFICATE_BUNDLES[0], QUARANTINE_CERTIFICATE_BUNDLES[1],
        )),
    )
}

/// Cover every top-level `/proc` entry except numeric process folders,
/// symlinks (`self`, `thread-self`, `mounts`, `net`), and
/// [`QUARANTINE_KEPT_PROC_ENTRIES`].
fn mask_quarantine_proc(command: &mut Command) -> Result<()> {
    let mut entries = fs::read_dir("/proc")
        .context("list the host directory /proc")?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .context("list the host directory /proc")?;
    entries.sort();
    for path in entries {
        let Some(name) = path.file_name() else {
            continue;
        };
        let bytes = name.as_encoded_bytes();
        if !bytes.is_empty() && bytes.iter().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if name
            .to_str()
            .is_some_and(|name| QUARANTINE_KEPT_PROC_ENTRIES.contains(&name))
        {
            continue;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect the host entry {}", path.display()));
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            command.arg("--tmpfs").arg(&path);
        } else {
            command.arg("--ro-bind").arg("/dev/null").arg(&path);
        }
    }
    Ok(())
}

fn mask_unkept(
    command: &mut Command,
    directory: &Path,
    kept: &[&str],
    replaced: &[&str],
) -> Result<()> {
    let mut entries = fs::read_dir(directory)
        .with_context(|| format!("list the host directory {}", directory.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    for path in entries {
        if kept
            .iter()
            .chain(replaced)
            .any(|whole| path.starts_with(whole))
        {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("inspect the host entry {}", path.display()))?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() && kept.iter().any(|whole| Path::new(whole).starts_with(&path)) {
            mask_unkept(command, &path, kept, replaced)?;
        } else if metadata.is_dir() {
            command.arg("--tmpfs").arg(&path);
        } else {
            command.arg("--ro-bind").arg("/dev/null").arg(&path);
        }
    }
    Ok(())
}

impl super::ChatWorkspace {
    pub(super) const fn sandbox_state_relative(&self) -> &'static str {
        match self.layout {
            super::WorkspaceLayout::Workspace => ".sandbox",
            super::WorkspaceLayout::Worktree => ".artifacts/agent-sandbox",
        }
    }

    /// The chat's private sandbox state, held below the chat's directory:
    /// the chat's own sandboxes write the folders inside it.
    pub fn sandbox_state_directory(&self) -> Result<HeldDirectory> {
        HeldDirectory::open(&self.directory, "chat directory")?
            .child(self.sandbox_state_relative(), Create::IfMissing)
    }
}

/// One enclosing directory bound into the chat sandbox whose children must be
/// mounted by the chat-sandbox assembly rather than handed to Bubblewrap.
///
/// Chat-private roots carry a [`HeldDirectory`] so the host can prepare mount
/// points beneath them without following links. Person-shared folders carry
/// none: they may belong to another user, and SeedDesk never creates, removes
/// or changes entries inside them.
struct SandboxRoot {
    /// Where the sandbox shows this folder.
    shown: PathBuf,
    /// The folder's link-free path on the host, which the assembly opens.
    real: PathBuf,
    /// Present for chat-private roots only.
    held: Option<HeldDirectory>,
    /// Whether the assembly mounts this root itself (`true`) or Bubblewrap
    /// binds it directly (`false`).
    by_assembly: bool,
}

/// One mount already planned in the chat-sandbox assembly, recorded so
/// [`mounted_input_matches`] recognizes symlinks already carried inside a
/// read-only folder mount that the assembly made instead of Bubblewrap.
struct AssembledMount {
    /// Where the sandbox shows this mount (normalized under any home alias).
    destination: PathBuf,
    /// Present only for read-only folder mounts: the host folder whose live
    /// entries are visible at `destination`.
    read_only_folder_source: Option<PathBuf>,
}

/// Every chat-private and person-shared directory bound into a chat sandbox so
/// far, in bind order, together with the assembly that mounts every bind
/// landing strictly below any of them.
///
/// Adding a new root removes every earlier root whose sandbox path lies at or
/// below the new one, because the new bind covers them. Consequently, of all
/// roots strictly enclosing any destination, at most one is bound by
/// Bubblewrap itself, and the innermost one is what the sandbox shows there.
#[derive(Default)]
pub(super) struct SandboxRoots {
    assembly: super::assembly::ChatSandboxAssembly,
    roots: Vec<SandboxRoot>,
    assembled_mounts: Vec<AssembledMount>,
    /// Optional `(named_home, resolved_home)` alias when `$HOME` resolves
    /// through a symlink, so canonicalized Settings directories and grants
    /// match chat-private roots recorded under named `$HOME`.
    home_alias: Option<(PathBuf, PathBuf)>,
}

impl SandboxRoots {
    /// Record that `named_home` resolves through a symlink to `resolved_home`,
    /// so paths under either spelling match the same sandbox roots.
    pub(super) fn set_home_alias(&mut self, named_home: PathBuf, resolved_home: PathBuf) {
        if named_home != resolved_home {
            self.home_alias = Some((named_home, resolved_home));
        }
    }

    fn normalize<'a>(&self, path: &'a Path) -> std::borrow::Cow<'a, Path> {
        if let Some((named, resolved)) = &self.home_alias {
            if let Ok(rest) = path.strip_prefix(named) {
                return std::borrow::Cow::Owned(resolved.join(rest));
            }
        }
        std::borrow::Cow::Borrowed(path)
    }

    /// Mutable access to the assembly for entries that name their own held
    /// folder directly (Git pointers and the pinned build client).
    pub(super) fn assembly_mut(&mut self) -> &mut super::assembly::ChatSandboxAssembly {
        &mut self.assembly
    }

    /// The assembly's arguments up to its `--`, once every sandbox bind has
    /// been planned.
    pub(super) fn assembly_arguments(&self) -> Vec<seeddesk_core::spawner::ChildValue> {
        self.assembly.arguments()
    }

    /// Record a chat-private directory that Bubblewrap already bound itself.
    pub(super) fn record_already_bound_private(
        &mut self,
        shown: &Path,
        held: HeldDirectory,
    ) -> Result<()> {
        let real = super::assembly::held_folder_path(&held)?;
        self.record_root(shown, real, Some(held), false);
        Ok(())
    }

    /// Bind a chat-private folder at `destination` (writable or read-only):
    /// through the assembly when `destination` lies strictly below an existing
    /// root, or from its descriptor via Bubblewrap otherwise, and record it as
    /// a chat-private root.
    pub(super) fn bind_private_folder(
        &mut self,
        command: &Command,
        binds: &mut DescriptorBinds,
        held: HeldDirectory,
        destination: &Path,
        writable: bool,
    ) -> Result<()> {
        let real = super::assembly::held_folder_path(&held)?;
        if self.mount_below(binds, command, held.descriptor(), destination, writable)? {
            self.record_root(destination, real, Some(held), true);
        } else {
            held.bind(binds, command, destination, writable)?;
            self.record_root(destination, real, Some(held), false);
        }
        Ok(())
    }

    /// Bind an account-level store folder at `destination`: through the
    /// assembly when `destination` lies strictly below an existing root (the
    /// agent cache), or from its descriptor via Bubblewrap otherwise. Recorded
    /// without a chat-private held folder so nothing is prepared inside the
    /// shared store.
    pub(super) fn bind_account_store(
        &mut self,
        command: &Command,
        binds: &mut DescriptorBinds,
        held: &HeldDirectory,
        destination: &Path,
        writable: bool,
    ) -> Result<()> {
        let real = super::assembly::held_folder_path(held)?;
        if self.mount_below(binds, command, held.descriptor(), destination, writable)? {
            self.record_root(destination, real, None, true);
        } else {
            held.bind(binds, command, destination, writable)?;
            self.record_root(destination, real, None, false);
        }
        Ok(())
    }

    /// Bind a person-shared file or folder (Settings read-only directory or
    /// chat path grant) at `destination` from its opened descriptor.
    ///
    /// When a read-only shared folder is bound by Bubblewrap itself and
    /// strictly encloses a writable grant, the assembly first mounts the
    /// folder read-only onto itself and Bubblewrap binds it with `writable =
    /// true`, so Bubblewrap keeps the read-only flag without recursively
    /// remounting the writable entry inside read-only.
    pub(super) fn bind_person_entry(
        &mut self,
        command: &Command,
        binds: &mut DescriptorBinds,
        source: std::os::fd::BorrowedFd<'_>,
        destination: &Path,
        writable: bool,
        encloses_writable_grant: bool,
    ) -> Result<()> {
        let (kind, _) = seeddesk_core::mount_assembly::describe(source)
            .with_context(|| format!("inspect {}", destination.display()))?;
        let real = super::assembly::descriptor_path(source)
            .with_context(|| format!("find where {} is", destination.display()))?;
        let by_assembly = self.mount_below(binds, command, source, destination, writable)?;
        if !by_assembly {
            if !writable
                && kind == seeddesk_core::mount_assembly::Kind::Folder
                && encloses_writable_grant
            {
                self.assembly.mount_self_read_only(source, destination)?;
                binds
                    .bind(command, source, destination, true)
                    .with_context(|| format!("bind {} in the sandbox", destination.display()))?;
            } else {
                binds
                    .bind(command, source, destination, writable)
                    .with_context(|| format!("bind {} in the sandbox", destination.display()))?;
            }
        }
        if kind == seeddesk_core::mount_assembly::Kind::Folder {
            self.record_root(destination, real, None, by_assembly);
        } else if !by_assembly {
            self.cover(destination);
        }
        Ok(())
    }

    fn cover(&mut self, destination: &Path) {
        let covered = self.normalize(destination).into_owned();
        self.roots
            .retain(|earlier| !earlier.shown.starts_with(&covered));
        self.assembled_mounts
            .retain(|earlier| !earlier.destination.starts_with(&covered));
    }

    fn record_root(
        &mut self,
        shown: &Path,
        real: PathBuf,
        held: Option<HeldDirectory>,
        by_assembly: bool,
    ) {
        let shown = self.normalize(shown).into_owned();
        self.roots
            .retain(|earlier| !earlier.shown.starts_with(&shown));
        if !by_assembly {
            self.assembled_mounts
                .retain(|earlier| !earlier.destination.starts_with(&shown));
        }
        self.roots.push(SandboxRoot {
            shown,
            real,
            held,
            by_assembly,
        });
    }

    /// The Bubblewrap-bound enclosing root and the innermost enclosing root
    /// strictly above `normalized_destination`, if any root encloses it.
    fn enclosing<'a>(
        roots: &'a [SandboxRoot],
        normalized_destination: &Path,
    ) -> Option<(&'a SandboxRoot, &'a SandboxRoot)> {
        let mut bubblewrap: Option<&SandboxRoot> = None;
        let mut innermost: Option<&SandboxRoot> = None;
        for root in roots {
            if normalized_destination != root.shown
                && normalized_destination.starts_with(&root.shown)
            {
                if !root.by_assembly {
                    debug_assert!(
                        bubblewrap.is_none(),
                        "at most one Bubblewrap-bound root encloses {}",
                        normalized_destination.display()
                    );
                    bubblewrap = Some(root);
                }
                if innermost.is_none_or(|current| {
                    root.shown.as_os_str().len() >= current.shown.as_os_str().len()
                }) {
                    innermost = Some(root);
                }
            }
        }
        match (bubblewrap, innermost) {
            (Some(bubblewrap), Some(innermost)) => Some((bubblewrap, innermost)),
            (None, None) => None,
            (None, Some(_)) => {
                unreachable!("an assembled root always has an enclosing Bubblewrap-bound root")
            }
            (Some(_), None) => unreachable!(),
        }
    }

    /// Whether `destination` lies strictly below any recorded root.
    fn has_enclosing(&self, destination: &Path) -> bool {
        let normalized = self.normalize(destination);
        Self::enclosing(&self.roots, normalized.as_ref()).is_some()
    }

    /// Mount `source`, an opened file or folder, at `destination` through the
    /// assembly when `destination` lies strictly below a root. Answers whether
    /// it did.
    fn mount_below(
        &mut self,
        binds: &mut DescriptorBinds,
        command: &Command,
        source: std::os::fd::BorrowedFd<'_>,
        destination: &Path,
        writable: bool,
    ) -> Result<bool> {
        let normalized = self.normalize(destination).into_owned();
        let Some((bwrap_root, innermost)) = Self::enclosing(&self.roots, &normalized) else {
            return Ok(false);
        };
        let (kind, _) = seeddesk_core::mount_assembly::describe(source)
            .with_context(|| format!("inspect the source of {}", destination.display()))?;
        let bwrap_folder = bwrap_root.real.clone();
        let bwrap_place = relative_place(&bwrap_root.shown, &normalized)?;
        if let Some(held) = &innermost.held {
            let prepare_at = relative_place(&innermost.shown, &normalized)?;
            self.assembly.mount_prepared(
                binds,
                command,
                kind,
                writable,
                source,
                held,
                &prepare_at,
                &bwrap_folder,
                &bwrap_place,
                destination,
            )?;
        } else {
            self.assembly.mount_existing(
                binds,
                command,
                kind,
                writable,
                source,
                &bwrap_folder,
                &bwrap_place,
                destination,
            )?;
        }
        let read_only_folder_source = (!writable
            && kind == seeddesk_core::mount_assembly::Kind::Folder)
            .then(|| super::assembly::descriptor_path(source))
            .transpose()?;
        self.assembled_mounts
            .retain(|earlier| !earlier.destination.starts_with(&normalized));
        self.assembled_mounts.push(AssembledMount {
            destination: normalized,
            read_only_folder_source,
        });
        Ok(true)
    }
}

fn relative_place(root: &Path, destination: &Path) -> Result<PathBuf> {
    let stripped = destination.strip_prefix(root).with_context(|| {
        format!(
            "{} left its enclosing root {}",
            destination.display(),
            root.display()
        )
    })?;
    Ok(stripped.components().collect())
}

/// Bind `source` read-only at `destination`: through the assembly when
/// `destination` lies strictly below a root, by name otherwise.
fn read_only_bind(
    command: &mut Command,
    binds: &mut DescriptorBinds,
    roots: Option<&mut SandboxRoots>,
    source: &Path,
    destination: &Path,
) -> Result<()> {
    if let Some(roots) = roots {
        if roots.has_enclosing(destination) {
            let opened = seeddesk_core::mount_assembly::open_without_links(source)
                .with_context(|| format!("open sandbox input {}", source.display()))?;
            roots.mount_below(binds, command, opened.as_fd(), destination, false)?;
            return Ok(());
        }
        roots.cover(destination);
    }
    command.arg("--ro-bind").arg(source).arg(destination);
    Ok(())
}

/// Bind the published `file` read-only at `destination`: through the
/// assembly when `destination` lies strictly below a root, from its
/// descriptor otherwise.
fn read_only_file(
    command: &mut Command,
    binds: &mut DescriptorBinds,
    roots: Option<&mut SandboxRoots>,
    file: &fs::File,
    destination: &Path,
) -> Result<()> {
    if let Some(roots) = roots {
        if roots.mount_below(binds, command, file.as_fd(), destination, false)? {
            return Ok(());
        }
        roots.cover(destination);
    }
    HeldDirectory::bind_file(binds, command, file, destination)
}

/// A selected symlink grants its target, never all of the target's parent.
pub(super) fn read_only_input(
    command: &mut Command,
    binds: &DescriptorBinds,
    path: &Path,
) -> Result<()> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    let resolved = fs::canonicalize(path)
        .with_context(|| format!("resolve sandbox input {}", path.display()))?;
    // Directory symlinks and links inside an allowed directory can refer to
    // this exact installation by its original absolute path as well.
    if resolved != path {
        let alias_is_mounted = mounted_input_matches(command, binds, None, path, &resolved);
        command.arg("--ro-bind").arg(&resolved).arg(&resolved);
        // Leave symlinks inside read-only mounts intact and bind only the target; mounting over an
        // absolute symlink there makes bwrap try to create it via oldroot.
        if alias_is_mounted {
            return Ok(());
        }
    }
    // Bind target before alias; bwrap cannot create a missing symlink target after mounting onto an
    // alias inside a read-only mount.
    command.arg("--ro-bind").arg(&resolved).arg(path);
    Ok(())
}

/// Restore the alias `path` as [`read_only_input`] does, but from `source`,
/// a published copy of its target's content, so the sandbox never binds a
/// file its producer may rename over.
pub(super) fn read_only_published_alias(
    command: &mut Command,
    binds: &DescriptorBinds,
    path: &Path,
    source: &Path,
) -> Result<()> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    let resolved = fs::canonicalize(path)
        .with_context(|| format!("resolve sandbox input {}", path.display()))?;
    if resolved != path {
        let alias_is_mounted = mounted_input_matches(command, binds, None, path, &resolved);
        command.arg("--ro-bind").arg(source).arg(&resolved);
        if alias_is_mounted {
            return Ok(());
        }
    }
    command.arg("--ro-bind").arg(source).arg(path);
    Ok(())
}

/// [`read_only_input`], mounting through the assembly each bind whose
/// destination lies strictly below one of `roots`.
pub(super) fn read_only_input_in(
    command: &mut Command,
    binds: &mut DescriptorBinds,
    mut roots: Option<&mut SandboxRoots>,
    path: &Path,
) -> Result<()> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    let resolved = fs::canonicalize(path)
        .with_context(|| format!("resolve sandbox input {}", path.display()))?;
    if resolved != path {
        let alias_is_mounted =
            mounted_input_matches(command, binds, roots.as_deref(), path, &resolved);
        read_only_bind(command, binds, roots.as_deref_mut(), &resolved, &resolved)?;
        if alias_is_mounted {
            return Ok(());
        }
    }
    read_only_bind(command, binds, roots, &resolved, path)
}

/// Bind one provider-selected read-only input (`source` -> `destination`),
/// snapshotting regular files into `input-snapshots` so an atomic replacement
/// on the host never leaves a stale unlinked inode or clobbers an earlier
/// snapshot from [`read_only_home_inputs`]. The snapshot is bound from the
/// file SeedDesk opened in the chat's held sandbox state. A destination
/// strictly below one of `roots` is mounted through the assembly.
pub(super) fn read_only_provider_input(
    command: &mut Command,
    binds: &mut DescriptorBinds,
    mut roots: Option<&mut SandboxRoots>,
    source: &Path,
    destination: &Path,
    private: &HeldDirectory,
) -> Result<()> {
    if !source.is_file() {
        read_only_input_in(command, binds, roots.as_deref_mut(), source)?;
        if source != destination {
            let resolved = fs::canonicalize(source)
                .with_context(|| format!("resolve selected provider input {}", source.display()))?;
            read_only_bind(command, binds, roots, &resolved, destination)?;
        }
        return Ok(());
    }
    let resolved = match fs::canonicalize(source) {
        Ok(resolved) => resolved,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("resolve selected provider input {}", source.display()))
        }
    };
    let contents = match fs::read(&resolved) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read selected provider input {}", source.display()))
        }
    };
    let snapshots = private.child("input-snapshots", Create::IfMissing)?;
    let snapshot = published_input_file(&snapshots, "input", &contents)?;
    if resolved != source {
        let alias_is_mounted =
            mounted_input_matches(command, binds, roots.as_deref(), source, &resolved);
        read_only_file(command, binds, roots.as_deref_mut(), &snapshot, &resolved)?;
        if !alias_is_mounted {
            read_only_file(command, binds, roots.as_deref_mut(), &snapshot, source)?;
        }
    } else {
        read_only_file(command, binds, roots.as_deref_mut(), &snapshot, source)?;
    }
    if source != destination {
        read_only_file(command, binds, roots, &snapshot, destination)?;
    }
    Ok(())
}

/// Home files can be atomically replaced while Bubblewrap is resolving a
/// bind, or while an earlier bind of the same input remains mounted. Publish
/// them like identity files: a stable source per content, never renamed over.
/// Directories still expose their live entries; no parent of an allowed file
/// becomes readable merely to keep that one file mountable. A destination
/// strictly below one of `roots` is mounted through the assembly.
///
/// An input below one of `hidden`, the provider state a brokered build masks
/// after these binds, is left out: the mask would cover it again, and the
/// check before the program starts would then find a place it holds gone and
/// refuse every build of an account with, say, a `~/.claude/CLAUDE.md`.
///
/// An input at or below one of `tool_state_places` is left out as well, so
/// cargo inputs already bound for `CARGO_HOME` are mounted once rather than
/// repeated here.
pub(super) fn read_only_home_inputs(
    command: &mut Command,
    binds: &mut DescriptorBinds,
    mut roots: Option<&mut SandboxRoots>,
    home: &Path,
    private: &HeldDirectory,
    hidden: &[PathBuf],
    tool_state_places: &[PathBuf],
) -> Result<()> {
    let snapshots = private.child("input-snapshots", Create::IfMissing)?;
    let is_hidden = |place: &Path| hidden.iter().any(|mask| place.starts_with(mask));
    for path in super::environment::readable_agent_home_paths(home) {
        if tool_state_places
            .iter()
            .any(|place| path.starts_with(place))
        {
            continue;
        }
        if is_hidden(&path) || fs::canonicalize(&path).is_ok_and(|resolved| is_hidden(&resolved)) {
            continue;
        }
        if !path.is_file() {
            read_only_input_in(command, binds, roots.as_deref_mut(), &path)?;
            continue;
        }
        let resolved = match fs::canonicalize(&path) {
            Ok(resolved) => resolved,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("resolve home input snapshot"),
        };
        let contents = match fs::read(&resolved) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("read home input snapshot"),
        };
        let source = published_input_file(&snapshots, "input", &contents)?;
        if resolved != path {
            let alias_is_mounted =
                mounted_input_matches(command, binds, roots.as_deref(), &path, &resolved);
            read_only_file(command, binds, roots.as_deref_mut(), &source, &resolved)?;
            if alias_is_mounted {
                continue;
            }
        }
        read_only_file(command, binds, roots.as_deref_mut(), &source, &path)?;
    }
    Ok(())
}

/// Whether a mount the argument list or the chat-sandbox assembly already
/// shows `path` as a link to `resolved`. The list is read with every
/// descriptor bind spliced in, as the launch receives it. A descriptor-bound
/// source is always SeedDesk's own folder or published file, never a host
/// link's target, so a path below its destination shows no host link; a
/// read-only live folder mount in the assembly inside that folder does carry
/// the host's links.
fn mounted_input_matches(
    command: &Command,
    binds: &DescriptorBinds,
    roots: Option<&SandboxRoots>,
    path: &Path,
    resolved: &Path,
) -> bool {
    let spliced = binds.spliced_arguments(command);
    let arguments = spliced
        .iter()
        .map(|argument| argument.as_os_str())
        .collect::<Vec<_>>();
    let bwrap = Path::new("/usr/bin/bwrap").as_os_str();
    let mut index = if command.get_program() == bwrap {
        0
    } else if let Some(index) = arguments.iter().position(|argument| *argument == bwrap) {
        index + 1
    } else {
        return false;
    };
    let mut matches = false;
    while index < arguments.len() {
        let option = arguments[index];
        // Start at the actual Bubblewrap executable, after the controller's
        // `run-background --` prefix, and stop before its command payload.
        // Wrapper arguments never establish a mounted alias.
        if option == "--" {
            break;
        }
        if matches!(option.to_str(), Some("--ro-bind" | "--bind" | "--dev-bind"))
            && index + 2 < arguments.len()
        {
            let source = Path::new(arguments[index + 1]);
            let destination = Path::new(arguments[index + 2]);
            if let Ok(relative) = path.strip_prefix(destination) {
                matches = option == "--ro-bind"
                    && fs::canonicalize(source.join(relative))
                        .is_ok_and(|mounted| mounted == resolved);
            }
            index += 3;
        } else if matches!(option.to_str(), Some("--ro-bind-fd" | "--bind-fd"))
            && index + 2 < arguments.len()
        {
            if path.starts_with(Path::new(arguments[index + 2])) {
                matches = false;
            }
            index += 3;
        } else if matches!(option.to_str(), Some("--tmpfs" | "--proc" | "--dev"))
            && index + 1 < arguments.len()
        {
            if path.starts_with(Path::new(arguments[index + 1])) {
                matches = false;
            }
            index += 2;
        } else {
            index += 1;
        }
    }
    if let Some(roots) = roots {
        let normalized_path = roots.normalize(path);
        for mount in &roots.assembled_mounts {
            if let Ok(relative) = normalized_path.strip_prefix(&mount.destination) {
                if !relative.as_os_str().is_empty() {
                    matches = mount
                        .read_only_folder_source
                        .as_ref()
                        .is_some_and(|source| {
                            fs::canonicalize(source.join(relative))
                                .is_ok_and(|mounted| mounted == resolved)
                        });
                }
            }
        }
    }
    matches
}

/// Environment variables whose certificate files the sandbox binds into every
/// chat. Shared with path-access write checks so folders holding a configured
/// certificate bundle ask before becoming writable.
pub(crate) const CERTIFICATE_VARIABLES: [&str; 4] = [
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
];

/// Certificate files the environment names, wherever they lie.
pub(super) fn system_inputs(command: &mut Command, binds: &DescriptorBinds) -> Result<()> {
    for variable in CERTIFICATE_VARIABLES {
        if let Some(value) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
            let path = PathBuf::from(value);
            anyhow::ensure!(
                path.is_absolute() && path.is_file(),
                "{variable} must name a certificate file by absolute path"
            );
            read_only_input(command, binds, &path)?;
        }
    }
    Ok(())
}

pub(super) fn tool_home(home: &Path, variable: &str, default: &str) -> Result<PathBuf> {
    let path = std::env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(default));
    let path = super::environment::namespace_independent_state_path(&path)?;
    anyhow::ensure!(
        path.is_absolute() && path != Path::new("/") && path != home,
        "{variable} must name a dedicated tool directory by absolute path"
    );
    Ok(path)
}

/// Select the checkout's pinned compiler, the explicitly selected runtime and
/// rustup's default toolchain. Other installed releases are not ambient
/// filesystem inputs.
pub fn rust_inputs(home: &Path, checkout: &Path) -> Result<Vec<PathBuf>> {
    rust_inputs_in(
        &tool_home(home, "RUSTUP_HOME", ".rustup")?,
        Some(checkout),
        std::env::var("RUSTUP_TOOLCHAIN").ok(),
    )
}

/// Binds the toolchains dir so a long-lived supervisor sees newly installed pinned releases across
/// checkout changes without exposing other rustup state.
pub fn rust_inputs_following_checkout(home: &Path) -> Result<Vec<PathBuf>> {
    rust_inputs_in(&tool_home(home, "RUSTUP_HOME", ".rustup")?, None, None)
}

/// With a fixed checkout, keep its pin, explicit selection and default only.
/// Without one fixed checkout, keep the compiler directory across pin changes.
fn rust_inputs_in(
    root: &Path,
    checkout: Option<&Path>,
    selected: Option<String>,
) -> Result<Vec<PathBuf>> {
    let mut paths = vec![root.join("settings.toml")];
    let Some(checkout) = checkout else {
        paths.push(root.join("toolchains"));
        return Ok(paths);
    };
    let mut channels = BTreeSet::new();
    for (manifest, key) in [
        (
            super::beneath::checkout_text(checkout, "rust-toolchain.toml", 64 * 1024),
            "channel",
        ),
        (
            fs::read_to_string(root.join("settings.toml")).ok(),
            "default_toolchain",
        ),
    ] {
        if let Some(manifest) = manifest {
            for line in manifest.lines() {
                if let Some(value) = line
                    .trim()
                    .strip_prefix(key)
                    .and_then(|rest| rest.trim().strip_prefix('='))
                {
                    channels.insert(value.trim().trim_matches('"').to_owned());
                }
            }
        }
    }
    channels.extend(selected);
    for entry in fs::read_dir(root.join("toolchains")).into_iter().flatten() {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if channels
            .iter()
            .any(|channel| name == *channel || name.starts_with(&format!("{channel}-")))
        {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

/// Minimal account and loopback databases for a Quarantine sandbox:
/// `/etc/passwd`, `/etc/group`, `/etc/nsswitch.conf`, and `/etc/hosts`,
/// without reading host Git config or binding `.gitconfig`.
pub(super) fn quarantine_identity_inputs(
    command: &mut Command,
    binds: &mut DescriptorBinds,
    home: &Path,
    private: &HeldDirectory,
) -> Result<()> {
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let user = std::env::var("USER")
        .ok()
        .filter(|user| {
            !user.is_empty()
                && user
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        .unwrap_or_else(|| "seeddesk".into());
    let passwd = format!(
        "root:x:0:0:root:/root:/bin/sh\n{user}:x:{uid}:{gid}:SeedDesk:{}:/bin/sh\n",
        home.display()
    );
    let group = format!("root:x:0:\nseeddesk:x:{gid}:\n");
    for (name, contents, destination) in [
        ("passwd", passwd.as_str(), Path::new("/etc/passwd")),
        ("group", group.as_str(), Path::new("/etc/group")),
        (
            "nsswitch.conf",
            "passwd: files\ngroup: files\nhosts: files\n",
            Path::new("/etc/nsswitch.conf"),
        ),
        (
            "hosts",
            "127.0.0.1 localhost\n::1 localhost\n",
            Path::new("/etc/hosts"),
        ),
    ] {
        let source = published_input_file(private, name, contents.as_bytes())?;
        HeldDirectory::bind_file(binds, command, &source, destination)?;
    }
    Ok(())
}

/// The `alpm` account of the host's `/etc/passwd`, as a line of its own, or nothing. Arch's pacman
/// resolves its configured `DownloadUser` before every command, so even the read-only dependency
/// check `pacman -T` fails where that account has no name.
fn pacman_download_account(host_passwd: &str) -> String {
    host_passwd
        .lines()
        .find(|line| line.starts_with("alpm:"))
        .map(|line| format!("{line}\n"))
        .unwrap_or_default()
}

/// Account databases and Git identity contain no authentication configuration.
pub(super) fn identity_inputs(
    command: &mut Command,
    binds: &mut DescriptorBinds,
    home: &Path,
    private: &HeldDirectory,
) -> Result<()> {
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let user = std::env::var("USER")
        .ok()
        .filter(|user| {
            !user.is_empty()
                && user
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        .unwrap_or_else(|| "seeddesk".into());
    let host_passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let passwd = format!(
        "root:x:0:0:root:/root:/bin/sh\n{user}:x:{uid}:{gid}:SeedDesk:{}:/bin/sh\n{}",
        home.display(),
        pacman_download_account(&host_passwd)
    );
    let group = format!("root:x:0:\nseeddesk:x:{gid}:\n");
    for (name, contents, destination) in [
        ("passwd", passwd.as_str(), Path::new("/etc/passwd")),
        ("group", group.as_str(), Path::new("/etc/group")),
        (
            "nsswitch.conf",
            "passwd: files\ngroup: files\nhosts: files dns\n",
            Path::new("/etc/nsswitch.conf"),
        ),
    ] {
        let source = published_input_file(private, name, contents.as_bytes())?;
        HeldDirectory::bind_file(binds, command, &source, &identity_mount_point(destination)?)?;
    }
    // The same identity a chat must have to start, read afresh for each
    // sandbox, so one the person sets later reaches the next one.
    let identity = seeddesk_agent_git::PersonIdentity::read();
    let mut config = String::from("[user]\n");
    for (key, value) in [("name", &identity.name), ("email", &identity.email)] {
        if let Some(value) = value {
            let escaped = value
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n");
            config.push_str(&format!("\t{key} = \"{escaped}\"\n"));
        }
    }
    // Private commits cannot maintain the read-only common store.
    config.push_str("[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n");
    let source = published_input_file(private, "gitconfig", config.as_bytes())?;
    HeldDirectory::bind_file(binds, command, &source, &home.join(".gitconfig"))?;
    // Includes and credential helpers inherited through Git's environment
    // must not smuggle the host configuration back into the namespace.
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_SYSTEM")
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS");
    Ok(())
}

/// Follow symlinks (e.g., Fedora authselect's /etc/nsswitch.conf) because bwrap refuses to mount
/// onto a symlink destination.
fn identity_mount_point(destination: &Path) -> Result<PathBuf> {
    if fs::symlink_metadata(destination).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        fs::canonicalize(destination)
            .with_context(|| format!("resolve the identity file {}", destination.display()))
    } else {
        Ok(destination.to_path_buf())
    }
}

/// Nested sandboxes must bind native Git from the parent's pin, never the already-installed adapter
/// as its own underlying Git.
pub(super) fn private_git(
    command: &mut Command,
    binds: &mut DescriptorBinds,
    private: &HeldDirectory,
    directories: &[PathBuf],
) -> Result<()> {
    const NATIVE: &str = "/run/seeddesk-native-git";
    let native = if Path::new(NATIVE).is_file() {
        Path::new(NATIVE)
    } else {
        Path::new("/usr/bin/git")
    };
    let adapter = published_file(
        private,
        "private-git",
        include_bytes!("../../../../scripts/mutator_git.py"),
        0o755,
    )?;
    command.arg("--ro-bind").arg(native).arg(NATIVE);
    HeldDirectory::bind_file(binds, command, &adapter, Path::new("/usr/bin/git"))?;
    command.env(
        "SEEDDESK_PRIVATE_GIT_DIRECTORIES",
        serde_json::to_string(directories)?,
    );
    Ok(())
}

/// Content-addressed and never unlinked or renamed over: kernel refuses bwrap binds onto or over a
/// mount whose source inode was unlinked.
fn published_input_file(private: &HeldDirectory, name: &str, contents: &[u8]) -> Result<fs::File> {
    published_file(private, name, contents, 0o644)
}

#[cfg(test)]
thread_local! {
    /// Runs once in [`published_file`] between linking a new file into place
    /// and removing its stage name, while the file has both names.
    static PUBLISHED_LINK_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// Chat sandboxes can write private, so open O_NOFOLLOW, verify exact contents, replace
/// symlinks/non-regular entries, and tolerate nlink>1 while a concurrent publisher removes its
/// stage link.
fn published_file(
    private: &HeldDirectory,
    name: &str,
    contents: &[u8],
    mode: u32,
) -> Result<fs::File> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let digest = Sha256::digest(contents)
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let published = format!("{name}-{digest}");
    let path = private.path().join(&published);
    for _ in 0..3 {
        match private.entry(&published)? {
            Some(EntryKind::File) => {
                let Some(mut file) =
                    private.open_regular_shared(&published, contents.len() as u64)?
                else {
                    continue;
                };
                let mut existing = Vec::with_capacity(contents.len());
                Read::by_ref(&mut file)
                    .take(contents.len() as u64 + 1)
                    .read_to_end(&mut existing)
                    .with_context(|| format!("read {}", path.display()))?;
                anyhow::ensure!(
                    existing == contents,
                    "{} does not hold what SeedDesk published there: remove it",
                    path.display()
                );
                return Ok(file);
            }
            Some(_) => private.remove_file(&published)?,
            None => {}
        }
        // Use hard_link instead of rename so an already-published file is never unlinked under a
        // concurrent reader.
        let staged = format!(
            ".{name}-{digest}.{}.{}.partial",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let linked = private
            .create_new(&staged, mode)
            .and_then(|mut file| {
                file.write_all(contents)
                    .with_context(|| format!("write {}", private.path().join(&staged).display()))
            })
            .and_then(|()| private.link(&staged, &published));
        #[cfg(test)]
        if let Some(hook) = PUBLISHED_LINK_HOOK.with(|hook| hook.borrow_mut().take()) {
            hook();
        }
        let removed = private.remove_file(&staged);
        linked.with_context(|| format!("publish the sandbox input file {name}"))?;
        removed.with_context(|| format!("remove the staged sandbox input file {name}"))?;
    }
    anyhow::bail!("{} kept changing while it was published", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(path: &Path) -> HeldDirectory {
        fs::create_dir_all(path).unwrap();
        HeldDirectory::open(path, "test folder").unwrap()
    }

    fn launch(command: Command, binds: DescriptorBinds) -> std::process::Output {
        crate::gate::SandboxCommand::with_binds(command, binds)
            .output()
            .unwrap()
    }

    /// Every read-only bind's source and destination, a descriptor bind's
    /// source named by what its descriptor holds open in this process.
    fn bound(command: &Command, binds: &DescriptorBinds) -> Vec<(PathBuf, PathBuf)> {
        let arguments = binds.spliced_arguments(command);
        arguments
            .windows(3)
            .filter_map(|triple| match triple[0].to_str() {
                Some("--ro-bind") => Some((PathBuf::from(&triple[1]), PathBuf::from(&triple[2]))),
                Some("--ro-bind-fd") => Some((
                    // descriptor-path: in-process names this test's own copy of the bound file
                    fs::read_link(format!("/proc/self/fd/{}", triple[1].to_str().unwrap()))
                        .unwrap(),
                    PathBuf::from(&triple[2]),
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn home_file_mounts_keep_their_source_when_the_producer_replaces_the_file() {
        use std::os::unix::fs::MetadataExt;

        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("home");
        let private = held(&temporary.path().join("private"));
        fs::create_dir_all(home.join(".codex")).unwrap();
        let document = home.join(".codex/AGENTS.md");
        let unlisted = home.join(".codex/private-data");
        seeddesk_atomic_file::write(&document, "first version").unwrap();
        seeddesk_atomic_file::write(&unlisted, "private data").unwrap();

        let mut command = Command::new("/usr/bin/bwrap");
        command.args(["--unshare-pid", "--die-with-parent", "--ro-bind", "/", "/"]);
        command.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs"]);
        command.arg(&home);
        let mut binds = DescriptorBinds::default();
        read_only_home_inputs(&mut command, &mut binds, None, &home, &private, &[], &[]).unwrap();
        let source_for_document = |command: &Command, binds: &DescriptorBinds| {
            bound(command, binds)
                .into_iter()
                .filter(|(_, destination)| *destination == document)
                .map(|(source, _)| source)
                .next_back()
                .unwrap()
        };
        let first = source_for_document(&command, &binds);
        let held = fs::File::open(&first).unwrap();
        // A deterministic replacement between construction of two binds.
        // The old implementation left the first bind's inode unlinked.
        seeddesk_atomic_file::write(&document, "second version").unwrap();
        assert_eq!(held.metadata().unwrap().nlink(), 1);
        assert_eq!(fs::read_to_string(&first).unwrap(), "first version");
        read_only_home_inputs(&mut command, &mut binds, None, &home, &private, &[], &[]).unwrap();
        let second = source_for_document(&command, &binds);
        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(&second).unwrap(), "second version");

        command.args(["--", "/usr/bin/python3", "-c",
            "import pathlib, sys; document, unlisted = map(pathlib.Path, sys.argv[1:]); assert document.read_text() == 'second version'; assert not unlisted.exists()"])
            .arg(&document).arg(&unlisted);
        let output = launch(command, binds);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Brokered builds mask provider state after home inputs, so descriptor-bound
    /// `~/.claude/CLAUDE.md` and `~/.codex/AGENTS.md` must be omitted instead of being masked and
    /// refusing builds before start.
    #[test]
    fn a_build_leaves_out_the_home_inputs_its_provider_state_masks_cover() {
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("home");
        let private = held(&temporary.path().join("private"));
        let claude = home.join(".claude/CLAUDE.md");
        let codex = home.join(".codex/AGENTS.md");
        let kept = home.join(".local/state/seeddesk-task-manager/frame-stalls-v3.json");
        for file in [&claude, &codex, &kept] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(file, "{}").unwrap();
        }
        let masks = [home.join(".claude"), home.join(".codex")].map(|path| {
            crate::gate::ProviderStateMask {
                path,
                kind: crate::gate::ProviderStateKind::Directory,
            }
        });
        let hidden = masks
            .iter()
            .map(|mask| mask.path.clone())
            .collect::<Vec<_>>();

        let mut command = Command::new("/usr/bin/bwrap");
        command.args(["--unshare-pid", "--die-with-parent", "--ro-bind", "/", "/"]);
        command.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs"]);
        command.arg(&home);
        let mut binds = DescriptorBinds::default();
        read_only_home_inputs(
            &mut command,
            &mut binds,
            None,
            &home,
            &private,
            &hidden,
            &[],
        )
        .unwrap();
        let destinations = bound(&command, &binds)
            .into_iter()
            .map(|(_, destination)| destination)
            .collect::<Vec<_>>();
        assert!(!destinations.contains(&claude), "{destinations:?}");
        assert!(!destinations.contains(&codex), "{destinations:?}");
        assert!(destinations.contains(&kept), "{destinations:?}");

        crate::append_provider_state_masks(&mut command, &masks);
        command.arg("--");
        seeddesk_tool_sandbox::check_held_places(&mut command, &binds.places());
        command.arg("/usr/bin/test").arg("-f").arg(&kept);
        let output = launch(command, binds);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn the_pinned_selected_and_default_toolchains_are_restored_and_no_other() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("rustup");
        let checkout = temporary.path().join("checkout");
        for toolchain in [
            "1.99.0-x86_64-unknown-linux-gnu",
            "stable-x86_64-unknown-linux-gnu",
            "nightly-x86_64-unknown-linux-gnu",
            "1.97.1-x86_64-unknown-linux-gnu",
            "beta-x86_64-unknown-linux-gnu",
        ] {
            fs::create_dir_all(root.join("toolchains").join(toolchain)).unwrap();
        }
        fs::create_dir(&checkout).unwrap();
        seeddesk_atomic_file::write(
            checkout.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.99.0\"\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            root.join("settings.toml"),
            "default_toolchain = \"stable-x86_64-unknown-linux-gnu\"\nprofile = \"default\"\n",
        )
        .unwrap();
        let restored = rust_inputs_in(&root, Some(&checkout), Some("beta".to_owned())).unwrap();
        assert_eq!(restored[0], root.join("settings.toml"));
        let mut names = restored
            .iter()
            .skip(1)
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names,
            [
                "1.99.0-x86_64-unknown-linux-gnu",
                "beta-x86_64-unknown-linux-gnu",
                "stable-x86_64-unknown-linux-gnu",
            ]
        );
    }

    #[test]
    fn checkout_toolchain_pin_must_be_a_small_regular_file() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("rustup");
        let checkout = temporary.path().join("checkout");
        for toolchain in [
            "1.99.0-x86_64-unknown-linux-gnu",
            "stable-x86_64-unknown-linux-gnu",
        ] {
            fs::create_dir_all(root.join("toolchains").join(toolchain)).unwrap();
        }
        fs::create_dir(&checkout).unwrap();
        seeddesk_atomic_file::write(
            root.join("settings.toml"),
            "default_toolchain = \"stable-x86_64-unknown-linux-gnu\"\n",
        )
        .unwrap();

        let restored_names = || {
            let restored = rust_inputs_in(&root, Some(&checkout), None).unwrap();
            assert_eq!(restored[0], root.join("settings.toml"));
            let mut names = restored
                .iter()
                .skip(1)
                .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            names.sort();
            names
        };

        let pin = checkout.join("rust-toolchain.toml");
        let pin_text = "[toolchain]\nchannel = \"1.99.0\"\n";

        let outside = temporary.path().join("outside-pin.toml");
        seeddesk_atomic_file::write(&outside, pin_text).unwrap();
        std::os::unix::fs::symlink(&outside, &pin).unwrap();
        assert_eq!(restored_names(), ["stable-x86_64-unknown-linux-gnu"]);
        fs::remove_file(&pin).unwrap();

        let oversized = format!("{pin_text}# {}\n", "a".repeat(64 * 1024));
        assert!(oversized.len() > 64 * 1024);
        seeddesk_atomic_file::write(&pin, oversized).unwrap();
        assert_eq!(restored_names(), ["stable-x86_64-unknown-linux-gnu"]);
        fs::remove_file(&pin).unwrap();

        // Named pipe is refused without blocking and adds no compiler.
        let fifo = std::ffi::CString::new(pin.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(restored_names(), ["stable-x86_64-unknown-linux-gnu"]);
        fs::remove_file(&pin).unwrap();

        seeddesk_atomic_file::write(&pin, pin_text).unwrap();
        assert_eq!(
            restored_names(),
            [
                "1.99.0-x86_64-unknown-linux-gnu",
                "stable-x86_64-unknown-linux-gnu",
            ]
        );
    }

    #[test]
    fn only_entries_outside_the_kept_paths_and_their_ancestors_are_masked() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        for directory in [
            "usr/bin",
            "etc",
            "home/person",
            "var/lib/dpkg/info",
            "var/lib/private-service",
            "var/mail",
            "run",
        ] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        for file in [
            "usr/bin/tool",
            "home/person/secret",
            "var/lib/dpkg/status",
            "var/lib/dpkg/lock",
            "var/mail/person",
            "swapfile",
        ] {
            seeddesk_atomic_file::write(root.join(file), b"host bytes").unwrap();
        }
        std::os::unix::fs::symlink("usr/bin", root.join("bin")).unwrap();
        let path = |relative: &str| root.join(relative).to_str().unwrap().to_owned();
        let kept = [
            path("usr"),
            path("var/lib/dpkg/status"),
            path("var/lib/dpkg/info"),
        ];
        let replaced = [path("run")];
        let kept = kept.iter().map(String::as_str).collect::<Vec<_>>();
        let replaced = replaced.iter().map(String::as_str).collect::<Vec<_>>();
        let mut command = Command::new("/usr/bin/bwrap");
        mask_unkept(&mut command, root, &kept, &replaced).unwrap();
        let arguments = command
            .get_args()
            .map(|argument| argument.to_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        let masked = arguments
            .iter()
            .filter_map(|argument| argument.strip_prefix(root.to_str().unwrap()))
            .map(|relative| relative.trim_start_matches('/').to_owned())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            masked,
            [
                "etc",
                "home",
                "swapfile",
                "var/lib/dpkg/lock",
                "var/lib/private-service",
                "var/mail"
            ]
            .map(str::to_owned)
            .into_iter()
            .collect::<BTreeSet<_>>(),
            "{arguments:?}"
        );
        let swapfile = arguments
            .iter()
            .position(|a| a.ends_with("swapfile"))
            .unwrap();
        assert_eq!(arguments[swapfile - 1], "/dev/null");
        let home = arguments.iter().position(|a| a.ends_with("/home")).unwrap();
        assert_eq!(arguments[home - 1], "--tmpfs");
    }

    #[test]
    fn every_directory_above_a_kept_path_is_the_callers_own() {
        // The root library trusts system paths only if every ancestor (including `/`) is owned by
        // root (or the caller in an SDScheduler job, whose `/var` is run-local); `host_root` masks
        // in place so `/`, `/usr`, and `/etc` keep those owners.
        use std::os::unix::fs::MetadataExt;
        let mut command = Command::new("/usr/bin/bwrap");
        command.args(["--unshare-pid", "--die-with-parent", "--cap-drop", "ALL"]);
        host_root(&mut command).unwrap();
        command.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
        command.args([
            "--chdir",
            "/",
            "--",
            "/usr/bin/python3",
            "-c",
            "import os, sys\n\
             for path, device, inode in zip(sys.argv[1::3], sys.argv[2::3], sys.argv[3::3]):\n\
             \tfound = os.stat(path)\n\
             \tassert (found.st_dev, found.st_ino) == (int(device), int(inode)), path\n\
             for path in ('/', '/usr', '/etc'):\n\
             \tassert os.stat(path).st_uid != os.getuid(), path\n\
             assert os.path.exists('/etc/os-release')\n\
             assert not any(os.scandir('/var/log'))\n",
        ]);
        for path in ["/", "/usr", "/etc", "/var", "/var/lib"] {
            let seen = fs::metadata(path).unwrap();
            command
                .arg(path)
                .arg(seen.dev().to_string())
                .arg(seen.ino().to_string());
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn a_sealed_test_can_mount_its_own_sysfs_inside_the_whitelisted_root() {
        // Restoring `/sys` piecemeal causes nested sysfs mounts in sealed tests to fail with "this
        // machine must allow user namespaces".
        let mut command = Command::new("/usr/bin/bwrap");
        command.args(["--unshare-pid", "--die-with-parent", "--cap-drop", "ALL"]);
        host_root(&mut command).unwrap();
        command.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
        system_inputs(&mut command, &DescriptorBinds::default()).unwrap();
        command.args([
            "--chdir",
            "/",
            "--",
            "/usr/bin/unshare",
            "--user",
            "--map-root-user",
            "--mount",
            "--net",
            "--pid",
            "--ipc",
            "--fork",
            // Uses raw mount(2) rather than util-linux 2.41 mount(8), which uses fsmount() before
            // remounting ro and triggers kernel "Mount too revealing" under ro /sys.
            "/usr/bin/python3",
            "-c",
            "import ctypes, os\n\
             os.mkdir('/tmp/sysfs')\n\
             libc = ctypes.CDLL(None, use_errno=True)\n\
             # MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC\n\
             if libc.mount(b'sysfs', b'/tmp/sysfs', b'sysfs', 15, None):\n\
             \traise SystemExit(os.strerror(ctypes.get_errno()))\n",
        ]);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn a_symlink_inside_read_only_software_restores_its_target_before_its_alias() {
        let temporary = tempfile::tempdir().unwrap();
        let software = temporary.path().join("selected-software");
        let backing = temporary.path().join("certificate-store");
        fs::create_dir(&software).unwrap();
        fs::create_dir(&backing).unwrap();
        let certificate = backing.join("selected-certificate");
        let private = backing.join("unlisted-private-file");
        seeddesk_atomic_file::write(&certificate, b"selected certificate").unwrap();
        seeddesk_atomic_file::write(&private, b"private data").unwrap();
        let alias = software.join("certificate-link");
        std::os::unix::fs::symlink(&certificate, &alias).unwrap();
        let mut command = Command::new("/usr/bin/bwrap");
        command.args(["--unshare-pid", "--die-with-parent", "--cap-drop", "ALL"]);
        host_root(&mut command).unwrap();
        command.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
        system_inputs(&mut command, &DescriptorBinds::default()).unwrap();
        // OpenSSL's real absolute alias is also carried by read-only /usr/lib.
        let system_certificate = Path::new("/usr/lib/ssl/cert.pem");
        if system_certificate.is_file() {
            read_only_input(
                &mut command,
                &DescriptorBinds::default(),
                system_certificate,
            )
            .unwrap();
        }
        command.arg("--ro-bind").arg(&software).arg(&software);
        read_only_input(&mut command, &DescriptorBinds::default(), &alias).unwrap();
        command.args(["--chdir", "/", "--", "/usr/bin/python3", "-c",
            "import pathlib, sys; alias, private = map(pathlib.Path, sys.argv[1:]); assert alias.read_bytes() == b'selected certificate'; assert not private.exists()"])
            .arg(&alias).arg(&private);
        assert!(command.status().unwrap().success());
    }

    #[test]
    fn a_wrapped_sandbox_preserves_a_resolver_alias_and_only_its_runtime_file() {
        let temporary = tempfile::tempdir().unwrap();
        let etc = temporary.path().join("etc");
        let runtime = temporary.path().join("run/resolver");
        fs::create_dir(&etc).unwrap();
        fs::create_dir_all(&runtime).unwrap();
        let target = runtime.join("stub-resolv.conf");
        let private = runtime.join("unlisted-control-socket");
        let alias = etc.join("resolv.conf");
        seeddesk_atomic_file::write(&target, b"nameserver 127.0.0.53\n").unwrap();
        seeddesk_atomic_file::write(&private, b"private runtime state").unwrap();
        for executable in [Some("/usr/bin/bwrap"), None] {
            let mut wrapper = Command::new("fixture-wrapper");
            wrapper.args(["--ro-bind", "/", "/", "--"]);
            if let Some(executable) = executable {
                wrapper.arg(executable);
            }
            std::os::unix::fs::symlink(&target, &alias).unwrap();
            assert!(!mounted_input_matches(
                &wrapper,
                &DescriptorBinds::default(),
                None,
                &alias,
                &target
            ));
            fs::remove_file(&alias).unwrap();
        }
        for relative in [false, true] {
            let link = if relative {
                PathBuf::from("../run/resolver/stub-resolv.conf")
            } else {
                target.clone()
            };
            std::os::unix::fs::symlink(link, &alias).unwrap();
            for wrapped in [false, true] {
                // env has the same pre-Bubblewrap separator as the controller,
                // without depending on the host's installed SeedDesk runtime.
                let mut command = if wrapped {
                    let mut command = Command::new("/usr/bin/env");
                    command.args(["--", "/usr/bin/bwrap"]);
                    command
                } else {
                    Command::new("/usr/bin/bwrap")
                };
                command.args(["--unshare-pid", "--die-with-parent", "--cap-drop", "ALL"]);
                host_root(&mut command).unwrap();
                command.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
                command.arg("--ro-bind").arg(&etc).arg(&etc);
                command.arg("--tmpfs").arg(runtime.parent().unwrap());
                read_only_input(&mut command, &DescriptorBinds::default(), &alias).unwrap();
                // Payload arguments that resemble mount options confer no
                // authority on this command's already selected resolver.
                command.args(["--chdir", "/", "--", "/usr/bin/python3", "-c",
                    "import pathlib, sys; alias, private = map(pathlib.Path, sys.argv[1:3]); assert alias.is_symlink(); assert alias.read_bytes() == b'nameserver 127.0.0.53\\n'; assert not private.exists()"])
                    .arg(&alias).arg(&private).arg("--tmpfs").arg(&etc);
                assert!(mounted_input_matches(
                    &command,
                    &DescriptorBinds::default(),
                    None,
                    &alias,
                    &target
                ));
                let output = command.output().unwrap();
                assert!(
                    output.status.success(),
                    "wrapped={wrapped}, relative={relative}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            fs::remove_file(&alias).unwrap();
        }
    }

    /// Fedora keeps `/etc/nsswitch.conf` as a link into `/etc/authselect`, and
    /// binding the sandbox's own file onto the link made every Mutator sandbox
    /// there die with "Can't mount on symlink destination".
    #[test]
    fn an_identity_file_behind_a_link_binds_onto_the_links_target() {
        let temporary = tempfile::tempdir().unwrap();
        let etc = temporary.path().join("etc");
        fs::create_dir_all(etc.join("authselect")).unwrap();
        let target = etc.join("authselect/nsswitch.conf");
        seeddesk_atomic_file::write(&target, b"passwd: sss files\n").unwrap();
        let alias = etc.join("nsswitch.conf");
        std::os::unix::fs::symlink("authselect/nsswitch.conf", &alias).unwrap();
        let plain = etc.join("passwd");
        seeddesk_atomic_file::write(&plain, b"host:x:0:0::/:/bin/sh\n").unwrap();
        assert_eq!(identity_mount_point(&alias).unwrap(), target);
        assert_eq!(identity_mount_point(&plain).unwrap(), plain);

        let source =
            published_input_file(&held(temporary.path()), "nsswitch.conf", b"passwd: files\n")
                .unwrap();
        let mut command = Command::new("bwrap");
        let mut binds = DescriptorBinds::default();
        command.args(["--unshare-pid", "--die-with-parent"]);
        command.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
        HeldDirectory::bind_file(
            &mut binds,
            &command,
            &source,
            &identity_mount_point(&alias).unwrap(),
        )
        .unwrap();
        command.args(["--", "/usr/bin/python3", "-c",
            "import pathlib, sys; alias = pathlib.Path(sys.argv[1]); assert alias.is_symlink(); assert alias.read_bytes() == b'passwd: files\\n'"])
            .arg(&alias);
        let output = launch(command, binds);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn only_pacmans_download_account_is_taken_from_the_host() {
        let alpm = "alpm:x:946:946:Arch Linux Package Management:/:/usr/bin/nologin\n";
        let host = format!("root:x:0:0::/root:/bin/bash\nalpmish:x:7:7::/:/bin/sh\n{alpm}person:x:1000:1000::/home/person:/bin/sh\n");
        assert_eq!(pacman_download_account(&host), alpm);
        assert_eq!(pacman_download_account("root:x:0:0::/root:/bin/bash\n"), "");
    }

    /// Security guard: sandboxes can write the published-files folder, so any symlink left at a
    /// published name must be replaced rather than followed or mounted.
    #[test]
    fn a_link_at_a_published_identity_name_is_replaced_by_the_published_file() {
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("home");
        fs::create_dir(&home).unwrap();
        let identity = held(&temporary.path().join("identity"));
        let target = temporary.path().join("target");
        seeddesk_atomic_file::write(&target, b"marker line\n").unwrap();

        let mut command = Command::new("bwrap");
        let mut binds = DescriptorBinds::default();
        identity_inputs(&mut command, &mut binds, &home, &identity).unwrap();
        let passwd = bound(&command, &binds)
            .into_iter()
            .find(|(_, destination)| destination.ends_with("passwd"))
            .unwrap()
            .0;
        let expected = fs::read(&passwd).unwrap();
        fs::remove_file(&passwd).unwrap();
        std::os::unix::fs::symlink(&target, &passwd).unwrap();

        let mut command = Command::new("bwrap");
        let mut binds = DescriptorBinds::default();
        command.args(["--unshare-pid", "--die-with-parent"]);
        command.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
        command.arg("--tmpfs").arg(&home);
        identity_inputs(&mut command, &mut binds, &home, &identity).unwrap();
        assert!(fs::symlink_metadata(&passwd).unwrap().file_type().is_file());
        assert_eq!(fs::read(&passwd).unwrap(), expected);
        command.args(["--", "/bin/cat", "/etc/passwd"]);
        let output = launch(command, binds);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, expected);
        assert_eq!(fs::read(&target).unwrap(), b"marker line\n");
    }

    #[test]
    fn a_published_name_holding_other_bytes_is_refused() {
        let temporary = tempfile::tempdir().unwrap();
        let private = held(temporary.path());
        published_input_file(&private, "input", b"published").unwrap();
        let name = fs::read_dir(temporary.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("input-")
            })
            .unwrap();
        seeddesk_atomic_file::write(&name, b"different").unwrap();
        let error = published_input_file(&private, "input", b"published").unwrap_err();
        assert!(
            format!("{error:#}").contains(&name.display().to_string()),
            "{error:#}"
        );
        assert_eq!(fs::read(&name).unwrap(), b"different");
    }

    /// A publisher's stage name is a second link to the file it published
    /// until it removes it, and another sandbox of the same chat may start
    /// in that moment: it uses the published file all the same.
    #[test]
    fn a_second_publisher_uses_a_file_the_first_has_not_finished_publishing() {
        use std::os::unix::fs::MetadataExt;
        let temporary = tempfile::tempdir().unwrap();
        let private = std::rc::Rc::new(held(temporary.path()));
        let second = std::rc::Rc::new(std::cell::RefCell::new(None));
        {
            let private = private.clone();
            let second = second.clone();
            PUBLISHED_LINK_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    let file = published_input_file(&private, "input", b"shared").unwrap();
                    assert_eq!(file.metadata().unwrap().nlink(), 2);
                    *second.borrow_mut() = Some(file);
                }));
            });
        }
        let first = published_input_file(&private, "input", b"shared").unwrap();
        let second = second.borrow_mut().take().expect("the hook ran");
        let (first, second) = (first.metadata().unwrap(), second.metadata().unwrap());
        assert_eq!((first.dev(), first.ino()), (second.dev(), second.ino()));
        assert_eq!(first.nlink(), 1);
        assert!(fs::read_dir(temporary.path()).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".partial")));
    }

    /// Race guard: kernel refuses to bind a source unlinked after lookup, which killed parked gate
    /// sandboxes on loaded hosts when another sandbox prepared simultaneously; open FDs model
    /// bwrap's lookup.
    #[test]
    fn preparing_a_sandbox_never_unlinks_the_identity_files_another_one_binds() {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("home");
        let private_path = temporary.path().join("identity");
        let private = held(&private_path);
        let sources_of = |command: &Command, binds: &DescriptorBinds| -> Vec<PathBuf> {
            bound(command, binds)
                .into_iter()
                .map(|(source, _)| source)
                .collect()
        };
        let mut first = Command::new("bwrap");
        let mut first_binds = DescriptorBinds::default();
        identity_inputs(&mut first, &mut first_binds, &home, &private).unwrap();
        let sources = sources_of(&first, &first_binds);
        assert_eq!(sources.len(), 4, "{sources:?}");
        let looked_up = sources
            .iter()
            .map(|source| {
                fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_PATH)
                    .open(source)
                    .unwrap()
            })
            .collect::<Vec<_>>();

        let mut second = Command::new("bwrap");
        let mut second_binds = DescriptorBinds::default();
        identity_inputs(&mut second, &mut second_binds, &home, &private).unwrap();
        assert_eq!(
            sources_of(&second, &second_binds),
            sources,
            "the same identity binds the same files"
        );
        for (source, file) in sources.iter().zip(&looked_up) {
            let held = file.metadata().unwrap();
            assert_eq!(
                held.nlink(),
                1,
                "{} was replaced under a sandbox binding it",
                source.display()
            );
            assert_eq!(fs::metadata(source).unwrap().ino(), held.ino());
        }

        let mut moved = Command::new("bwrap");
        let mut moved_binds = DescriptorBinds::default();
        identity_inputs(
            &mut moved,
            &mut moved_binds,
            &temporary.path().join("elsewhere"),
            &private,
        )
        .unwrap();
        assert_ne!(sources_of(&moved, &moved_binds)[0], sources[0]);
        assert_eq!(looked_up[0].metadata().unwrap().nlink(), 1);
        assert!(fs::read_dir(&private_path).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".partial")));
    }

    /// Replacing an identity file unlinks the outer sandbox's bind source, causing nested job
    /// sandboxes to fail with "No such file or directory" on `/newroot/etc/passwd` and hang tests;
    /// outer sandbox passes FDs through.
    #[test]
    fn a_sandbox_inside_a_running_one_binds_its_identity_after_the_chat_prepares_another() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::ffi::OsStrExt;
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("home");
        let private = held(&temporary.path().join("identity"));
        fs::create_dir(&home).unwrap();
        let sandbox = |inner: &[&std::ffi::OsStr]| {
            let mut command = Command::new("bwrap");
            let mut binds = DescriptorBinds::default();
            command.args(["--unshare-pid", "--die-with-parent"]);
            command.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
            command.arg("--tmpfs").arg(&home);
            identity_inputs(&mut command, &mut binds, &home, &private).unwrap();
            command.arg("--");
            seeddesk_tool_sandbox::check_held_places(&mut command, &binds.places());
            command.args(inner);
            (command, binds)
        };

        let nested = temporary.path().join("nested-arguments");
        let (job, job_binds) = sandbox(&[
            "/bin/sh".as_ref(),
            "-c".as_ref(),
            "echo ready; read go; exec xargs -0 -a \"$0\" bwrap".as_ref(),
            nested.as_os_str(),
        ]);
        // Prepare nested sandbox binds before starting `outer` so `outer` receives each FD at a
        // known slot referenced by `inner_arguments`.
        let inner = sandbox(&["/bin/true".as_ref()]);
        let mut inner_arguments = inner.1.spliced_arguments(&inner.0);
        let mut outer = crate::gate::SandboxCommand::with_binds(job, job_binds);
        let mut handed = 0;
        for index in 1..inner_arguments.len() {
            if inner_arguments[index - 1] == "--ro-bind-fd" {
                let descriptor = inner_arguments[index].to_str().unwrap().parse().unwrap();
                let slot = seeddesk_core::spawner::SlotRange::BOUND_FILES
                    .slot(handed)
                    .unwrap();
                handed += 1;
                outer.inherit(descriptor, slot);
                inner_arguments[index] = slot.number().to_string().into();
            }
        }
        let mut outer = outer
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(outer.stdout.as_mut().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n", "the outer sandbox never started");

        let mut moved = Command::new("bwrap");
        let mut moved_binds = DescriptorBinds::default();
        identity_inputs(
            &mut moved,
            &mut moved_binds,
            &temporary.path().join("elsewhere"),
            &private,
        )
        .unwrap();
        let mut arguments = Vec::new();
        for argument in &inner_arguments {
            arguments.extend_from_slice(argument.as_bytes());
            arguments.push(0);
        }
        seeddesk_atomic_file::write(&nested, arguments).unwrap();

        outer.stdin.take().unwrap().write_all(b"go\n").unwrap();
        let output = outer.wait_with_output().unwrap();
        drop(inner);
        assert!(
            output.status.success(),
            "a sandbox inside the running one could not bind its identity: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// systemd-resolved atomically renames `stub-resolv.conf`, unlinking an outer sandbox's bound
    /// inode and breaking nested mounts ("No such file or directory"); bind a content-addressed
    /// copy instead.
    #[test]
    fn a_sandbox_inside_a_running_one_binds_the_resolver_after_it_is_replaced() {
        use std::io::{BufRead, BufReader, Write};
        let temporary = tempfile::tempdir().unwrap();
        let etc = temporary.path().join("etc");
        let runtime = temporary.path().join("run");
        let published = temporary.path().join("published");
        fs::create_dir(&etc).unwrap();
        fs::create_dir_all(runtime.join("resolve")).unwrap();
        fs::create_dir(&published).unwrap();
        let target = runtime.join("resolve/stub-resolv.conf");
        let alias = etc.join("resolv.conf");
        seeddesk_atomic_file::write(&target, b"nameserver 127.0.0.53\n").unwrap();
        std::os::unix::fs::symlink("../run/resolve/stub-resolv.conf", &alias).unwrap();
        let binding = seeddesk_core::sandbox::published_resolver_binding_for(
            &alias,
            &runtime,
            &runtime.join("seeddesk"),
            &published,
        )
        .unwrap()
        .unwrap();
        assert_eq!(binding.destination, target);
        assert!(binding.source.starts_with(&published));

        let mut outer = Command::new("bwrap");
        outer.args(["--unshare-pid", "--die-with-parent"]);
        outer.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
        outer.arg("--tmpfs").arg(&runtime);
        outer.arg("--dir").arg(&binding.parent);
        outer
            .arg("--ro-bind")
            .arg(&binding.source)
            .arg(&binding.destination);
        outer.args([
            "--",
            "/bin/sh",
            "-c",
            "echo ready; read go; exec bwrap --unshare-pid --die-with-parent \
             --ro-bind / / --dev /dev --proc /proc --tmpfs \"$0\" --dir \"$1\" \
             --ro-bind \"$2\" \"$2\" -- cat \"$2\"",
        ]);
        outer
            .arg(&runtime)
            .arg(&binding.parent)
            .arg(&binding.destination);
        let mut outer = outer
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(outer.stdout.take().unwrap());
        let mut ready = String::new();
        stdout.read_line(&mut ready).unwrap();
        assert_eq!(ready, "ready\n", "the outer sandbox never started");

        let first = fs::File::open(&binding.source).unwrap();
        seeddesk_atomic_file::write(&target, b"nameserver 127.0.0.54\n").unwrap();
        let changed = seeddesk_core::sandbox::published_resolver_binding_for(
            &alias,
            &runtime,
            &runtime.join("seeddesk"),
            &published,
        )
        .unwrap()
        .unwrap();
        assert_ne!(changed.source, binding.source);
        assert_eq!(
            std::os::unix::fs::MetadataExt::nlink(&first.metadata().unwrap()),
            1,
            "a published copy is never renamed over"
        );

        outer.stdin.take().unwrap().write_all(b"go\n").unwrap();
        let mut resolved = String::new();
        std::io::Read::read_to_string(&mut stdout, &mut resolved).unwrap();
        let output = outer.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "a sandbox inside the running one could not bind the resolver: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(resolved, "nameserver 127.0.0.53\n");
    }

    #[test]
    fn read_only_provider_input_snapshots_regular_files_across_atomic_replace() {
        let temporary = tempfile::tempdir().unwrap();
        let host_file = temporary.path().join("config.json");
        let dest_file = temporary.path().join("sandbox/config.json");
        let private_path = temporary.path().join("private");
        let private = held(&private_path);
        seeddesk_atomic_file::write(&host_file, b"{\"v\":1}\n").unwrap();

        let mut command = Command::new("/usr/bin/bwrap");
        let mut binds = DescriptorBinds::default();
        read_only_provider_input(
            &mut command,
            &mut binds,
            None,
            &host_file,
            &dest_file,
            &private,
        )
        .unwrap();
        seeddesk_atomic_file::write(&host_file, b"{\"v\":2}\n").unwrap();

        let args = binds.spliced_arguments(&command);
        let snapshots_dir = private_path.join("input-snapshots");
        let bound_sources = bound(&command, &binds);
        assert!(
            !bound_sources.is_empty(),
            "expected at least one --ro-bind mount: {args:?}"
        );
        for (source, _destination) in &bound_sources {
            assert!(
                source.starts_with(&snapshots_dir),
                "provider input must bind immutable snapshot, not raw host path: {}",
                source.display()
            );
            assert_eq!(fs::read(source).unwrap(), b"{\"v\":1}\n");
        }
        assert!(bound_sources.iter().any(|(_, dst)| dst == &dest_file));
    }

    #[test]
    fn quarantine_certificate_bundle_selects_first_non_empty_bundle_or_refuses() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let first = root.join(QUARANTINE_CERTIFICATE_BUNDLES[0].trim_start_matches('/'));
        let second = root.join(QUARANTINE_CERTIFICATE_BUNDLES[1].trim_start_matches('/'));
        fs::create_dir_all(first.parent().unwrap()).unwrap();
        fs::create_dir_all(second.parent().unwrap()).unwrap();

        let error = certificate_bundle(root).unwrap_err();
        let reason = error.downcast_ref::<crate::ChatStartupRefusalReason>();
        assert_eq!(
            reason,
            Some(&crate::ChatStartupRefusalReason::CertificatesMissing)
        );
        let explanation = reason.unwrap().explanation();
        let rendered = format!("{error:#}");
        for candidate in QUARANTINE_CERTIFICATE_BUNDLES {
            assert!(explanation.contains(candidate), "{explanation}");
            assert!(rendered.contains(candidate), "{rendered}");
        }

        seeddesk_atomic_file::write(&second, b"-----BEGIN CERTIFICATE-----\n").unwrap();
        assert_eq!(certificate_bundle(root).unwrap(), second);

        std::os::unix::fs::symlink("gone.crt", &first).unwrap();
        assert_eq!(certificate_bundle(root).unwrap(), second);
        fs::remove_file(&first).unwrap();

        seeddesk_atomic_file::write(&first, b"").unwrap();
        assert_eq!(certificate_bundle(root).unwrap(), second);

        seeddesk_atomic_file::write(&first, b"-----BEGIN CERTIFICATE-----\n").unwrap();
        assert_eq!(certificate_bundle(root).unwrap(), first);
    }

    #[test]
    fn quarantine_etc_rule_keeps_usr_links_binds_other_entries_and_skips_missing() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fs::create_dir_all(root.join("usr/lib")).unwrap();
        fs::create_dir_all(root.join("var")).unwrap();
        fs::create_dir_all(root.join("etc")).unwrap();
        seeddesk_atomic_file::write(root.join("usr/lib/os-release"), b"ID=test\n").unwrap();
        seeddesk_atomic_file::write(root.join("var/custom-tz"), b"TZif2").unwrap();
        seeddesk_atomic_file::write(root.join("etc/ld.so.cache"), b"cache").unwrap();

        std::os::unix::fs::symlink("../usr/lib/os-release", root.join("etc/os-release")).unwrap();
        std::os::unix::fs::symlink("../var/custom-tz", root.join("etc/localtime")).unwrap();
        std::os::unix::fs::symlink("../usr/lib/gone", root.join("etc/dangling")).unwrap();

        let args_for = |destination: &str| -> Vec<String> {
            let mut command = Command::new("/usr/bin/bwrap");
            bind_quarantine_etc_entry(&mut command, root, Path::new(destination)).unwrap();
            command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };

        assert_eq!(
            args_for("/etc/os-release"),
            ["--symlink", "../usr/lib/os-release", "/etc/os-release"]
        );
        assert_eq!(
            args_for("/etc/localtime"),
            [
                "--ro-bind",
                root.join("etc/localtime").to_str().unwrap(),
                "/etc/localtime",
            ]
        );
        assert_eq!(
            args_for("/etc/ld.so.cache"),
            [
                "--ro-bind",
                root.join("etc/ld.so.cache").to_str().unwrap(),
                "/etc/ld.so.cache",
            ]
        );
        assert!(args_for("/etc/dangling").is_empty());
        assert!(args_for("/etc/missing").is_empty());
    }
}
