//! Bounded runtime exports prepared privately and published at worker acceptance.
//!
//! Policy supplies the catalog contents. The resource owner supplies its exact
//! executable and keeps accepted catalogs leased while their consumers can still
//! use them. Preparing or dropping a candidate never changes the active pointer.

use std::{
    collections::BTreeSet,
    ffi::{CString, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::{fs::MetadataExt, fs::OpenOptionsExt, fs::PermissionsExt, net::UnixStream},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::spawner::ChildCommand;

pub const MAX_EXPORTS: usize = 64;
pub const MAX_EXPORT_PATH_BYTES: usize = 256;
pub const MAX_EXPORT_DEPTH: usize = 4;
pub const MAX_EXPORT_FILE_BYTES: usize = 64 * 1024;
pub const MAX_EXPORT_BYTES: usize = 256 * 1024;
/// Catalog declarations can use this name for their own executable links.
pub const RETAINED_WORKER_EXPORT: &str = "worker";
pub const MAX_LAUNCH_ARGUMENTS: usize = 64;
const MAX_CATALOG_OPEN_ATTEMPTS: usize = 8;
const MAX_LAUNCHER_BYTES: u64 = 256 * 1024 * 1024;
/// The fixed account executable can execute one generation-declared recipe
/// without consulting or starting its broker.
pub const ACCEPTANCE_FD_ENV: &str = "SEEDDESK_RUNTIME_ACCEPTANCE_FD";
pub const EXEC_ARGUMENT: &str = "--seeddesk-runtime-export-exec";

/// Acceptance and retirement are independent of a compatible worker binding.
/// Only the resource owner holds the sending endpoint.
#[derive(Debug)]
pub struct AcceptanceOwner {
    socket: crate::socket_end::EndOnDrop<UnixStream>,
    accepted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcceptanceState {
    Prepared,
    Active,
    Retired,
}

#[derive(Debug)]
pub struct AcceptanceObserver {
    socket: crate::socket_end::EndOnDrop<UnixStream>,
    state: AcceptanceState,
}

pub fn acceptance_pair() -> io::Result<(AcceptanceOwner, AcceptanceObserver)> {
    let (owner, observer) = UnixStream::pair()?;
    owner.set_nonblocking(true)?;
    observer.set_nonblocking(true)?;
    Ok((
        AcceptanceOwner {
            socket: crate::socket_end::EndOnDrop::new(owner),
            accepted: false,
        },
        AcceptanceObserver {
            socket: crate::socket_end::EndOnDrop::new(observer),
            state: AcceptanceState::Prepared,
        },
    ))
}

impl AcceptanceOwner {
    /// Publish acceptance once. Dropping the owner revokes it for every copy
    /// of the endpoint, including one temporarily inherited across a fork.
    pub fn accept(&mut self) -> io::Result<()> {
        if !self.accepted {
            self.socket.write_all(&[1])?;
            self.accepted = true;
        }
        Ok(())
    }
}

impl AcceptanceObserver {
    /// Transfer the observer to the worker's inherited-descriptor list. The
    /// parent closes its copy after spawning; the worker adopts the endpoint.
    #[must_use]
    pub fn into_descriptor(self) -> OwnedFd {
        self.socket.into_inner().into()
    }

    pub fn from_descriptor(descriptor: OwnedFd) -> io::Result<Self> {
        let socket = crate::socket_end::EndOnDrop::new(UnixStream::from(descriptor));
        socket.peer_addr()?;
        socket.set_nonblocking(true)?;
        let descriptor = socket.as_raw_fd();
        // SAFETY: fcntl reads and updates only this owned descriptor's flags.
        let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        if flags < 0
            || unsafe { libc::fcntl(descriptor, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            socket,
            state: AcceptanceState::Prepared,
        })
    }

    /// Observe queued acceptance or owner loss without waiting. A closed or
    /// invalid channel is retired even if acceptance was queued just before it.
    pub fn state(&mut self) -> io::Result<AcceptanceState> {
        if self.state == AcceptanceState::Retired {
            return Ok(self.state);
        }
        let mut byte = [0];
        loop {
            match self.socket.read(&mut byte) {
                Ok(0) => {
                    self.state = AcceptanceState::Retired;
                    return Ok(self.state);
                }
                Ok(1) if byte[0] == 1 && self.state == AcceptanceState::Prepared => {
                    self.state = AcceptanceState::Active;
                }
                Ok(_) => {
                    self.state = AcceptanceState::Retired;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid runtime acceptance signal",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(self.state),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    self.state = AcceptanceState::Retired;
                    return Err(error);
                }
            }
        }
    }
}

impl AsRawFd for AcceptanceObserver {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.socket.as_raw_fd()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeExport {
    pub path: String,
    pub contents: ExportContents,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExportContents {
    File {
        bytes: Vec<u8>,
    },
    /// A relative link stays inside the catalog; an absolute link names a
    /// separately owned endpoint. Neither form grants authority to that object.
    Link {
        target: PathBuf,
    },
    /// Publish the resource owner's readable executable entry, retaining its
    /// exact inode and checking that identity again before execution.
    Executable,
    /// A launch recipe interpreted by the resource owner's fixed descriptor
    /// launcher. The program must be an executable retained in this catalog.
    Launch(ExportLaunch),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportLaunch {
    pub executable: String,
    pub arguments: Vec<String>,
    /// Opt in to append a bounded caller-supplied argv to this fixed prefix.
    /// The declared generation helper validates those values; they grant no
    /// caller identity or permission. Existing fixed recipes reject additions.
    #[serde(default, skip_serializing_if = "is_false")]
    pub forward_arguments: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl ExportLaunch {
    fn validate(&self) -> Result<()> {
        relative_path(&self.executable)?;
        validate_launch_arguments(&self.arguments)?;
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_EXPORT_FILE_BYTES,
            "runtime launch recipe is too large"
        );
        Ok(())
    }
}

fn relative_path(path: &str) -> Result<&Path> {
    ensure!(
        !path.is_empty() && path.len() <= MAX_EXPORT_PATH_BYTES && !path.contains('\0'),
        "runtime export path exceeds its bounds"
    );
    let path = Path::new(path);
    let mut depth = 0;
    for component in path.components() {
        ensure!(
            matches!(component, Component::Normal(_)),
            "runtime export path must contain only relative names"
        );
        depth += 1;
    }
    ensure!(depth <= MAX_EXPORT_DEPTH, "runtime export path is too deep");
    Ok(path)
}

pub fn validate_exports(exports: &[RuntimeExport]) -> Result<()> {
    ensure!(exports.len() <= MAX_EXPORTS, "too many runtime exports");
    let mut paths = BTreeSet::new();
    let mut bytes = 0usize;
    for export in exports {
        let path = relative_path(&export.path)?;
        ensure!(paths.insert(path), "duplicate runtime export path");
        match &export.contents {
            ExportContents::File { bytes: contents } => {
                ensure!(
                    contents.len() <= MAX_EXPORT_FILE_BYTES,
                    "runtime export file is too large"
                );
                bytes = bytes
                    .checked_add(contents.len())
                    .context("runtime export size overflow")?;
            }
            ExportContents::Link { target } => {
                let target = target
                    .to_str()
                    .context("runtime export link is not UTF-8")?;
                ensure!(
                    !target.is_empty()
                        && target.len() <= MAX_EXPORT_PATH_BYTES
                        && !target.contains('\0'),
                    "runtime export link exceeds its bounds"
                );
                if !Path::new(target).is_absolute() {
                    relative_path(target)?;
                }
                bytes = bytes
                    .checked_add(target.len())
                    .context("runtime export size overflow")?;
            }
            ExportContents::Executable => {}
            ExportContents::Launch(launch) => {
                launch.validate()?;
                ensure!(
                    exports.iter().any(|entry| entry.path == launch.executable
                        && matches!(entry.contents, ExportContents::Executable)),
                    "runtime launch executable is not retained in this catalog"
                );
                bytes = bytes
                    .checked_add(serde_json::to_vec(launch)?.len())
                    .context("runtime export size overflow")?;
            }
        }
    }
    ensure!(
        bytes <= MAX_EXPORT_BYTES,
        "runtime exports exceed their aggregate bound"
    );
    for path in &paths {
        for ancestor in path
            .ancestors()
            .skip(1)
            .filter(|path| !path.as_os_str().is_empty())
        {
            ensure!(
                !paths.contains(ancestor),
                "runtime export overlaps another export's directory"
            );
        }
    }
    Ok(())
}

#[derive(Debug)]
struct ExportDirectory {
    directory: tempfile::TempDir,
    // Pin the recorded inode even if the process entry disappears. A reused
    // PID or descriptor can never satisfy its identity while this file is held.
    _executable: ExportExecutable,
}

/// An exact worker image and its readable process entry. The broker itself
/// may protect its credentials, so its /proc descriptors are not a public
/// activation route. The owned worker remains readable until its retirement.
#[derive(Debug)]
pub struct ExportExecutable {
    image: File,
    access: PathBuf,
}

impl ExportExecutable {
    /// The caller retains the unreaped child/process reservation for `pid`.
    pub fn for_process(pid: u32) -> Result<Self> {
        ensure!(pid > 0, "runtime export process is invalid");
        let access = PathBuf::from(format!("/proc/{pid}/exe"));
        let image = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&access)
            .context("retain the runtime worker's exact executable")?;
        executable_identity(&image)?;
        Ok(Self { image, access })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutableIdentity {
    device: u64,
    inode: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedLaunch {
    launch: ExportLaunch,
    image: ExecutableIdentity,
}

/// One fixed descriptor launcher for a broker session. Its executable remains
/// reachable without exposing the credential-protected broker's /proc entry.
/// Keep this lease independently of replaceable workers and their catalogs.
#[derive(Debug)]
pub struct ExportLauncher {
    directory: tempfile::TempDir,
}

impl ExportLauncher {
    pub fn prepare(source: File, storage: &Path) -> Result<Self> {
        ensure!(
            storage.is_absolute(),
            "runtime launcher store must be absolute"
        );
        executable_identity(&source)?;
        let length = source.metadata()?.len();
        ensure!(
            length <= MAX_LAUNCHER_BYTES,
            "runtime launcher is too large"
        );
        let directory = tempfile::Builder::new()
            .prefix("runtime-export-launcher-")
            .tempdir_in(storage)?;
        let target = directory.path().join("launcher");
        // Copy via child process so concurrent forks cannot inherit a writable fd (ETXTBSY).
        let mut clone = crate::executable_copy::clone_command(&target)?;
        clone.stdin(std::process::Stdio::from(source.try_clone()?));
        match clone.spawn() {
            Ok(mut child) => ensure!(child.wait()?.success(), "runtime launcher clone failed"),
            Err(_) => {
                let copied = crate::executable_copy::command(&target, Some(MAX_LAUNCHER_BYTES))
                    .stdin(std::process::Stdio::from(source))
                    .output()?;
                ensure!(copied.status.success(), "runtime launcher copy failed");
            }
        }
        ensure!(
            fs::metadata(&target)?.len() == length,
            "runtime launcher copy changed size"
        );
        fs::set_permissions(&target, fs::Permissions::from_mode(0o500))?;
        Ok(Self { directory })
    }

    #[must_use]
    pub fn executable(&self) -> PathBuf {
        self.directory.path().join("launcher")
    }
}

/// Exact catalog custody. Clone this into an admitted consumer before retiring
/// its publication; the last lease removes only this catalog's private tree.
#[derive(Clone, Debug)]
pub struct ExportLease(Arc<ExportDirectory>);

impl ExportLease {
    #[must_use]
    pub fn directory(&self) -> &Path {
        self.0.directory.path()
    }
}

/// A single prepared pointer rename. All directory creation, catalog writes and
/// executable retention happen before this is committed.
#[derive(Debug)]
pub struct PreparedExports {
    lease: ExportLease,
    staged_pointer: tempfile::TempPath,
    publication: PathBuf,
    expected_epoch: u64,
    epoch: u64,
}

#[derive(Debug)]
pub struct ActiveExports {
    lease: ExportLease,
    epoch: u64,
}

impl ActiveExports {
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[must_use]
    pub fn lease(&self) -> ExportLease {
        self.lease.clone()
    }
}

impl PreparedExports {
    /// Stage in `storage` without copying the worker image; recipes record the held inode and
    /// activation verifies it still matches.
    /// `publication` is a resource-owned discovery pointer on any filesystem whose parent directory
    /// must already exist.
    pub fn prepare(
        executable: ExportExecutable,
        storage: &Path,
        publication: &Path,
        expected_epoch: u64,
        epoch: u64,
        exports: &[RuntimeExport],
    ) -> Result<Self> {
        validate_exports(exports)?;
        ensure!(
            epoch != 0 && epoch != expected_epoch,
            "runtime export epoch is invalid"
        );
        ensure!(
            storage.is_absolute() && publication.is_absolute() && executable.access.is_absolute(),
            "runtime export roots must be absolute"
        );
        let parent = publication
            .parent()
            .context("runtime publication has no parent")?;
        let identity = executable_identity(&executable.image)?;
        let directory = tempfile::Builder::new()
            .prefix("runtime-exports-")
            .tempdir_in(storage)
            .context("prepare private runtime exports")?;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
        for export in exports {
            let path = directory.path().join(&export.path);
            let parent = path.parent().context("runtime export has no parent")?;
            fs::create_dir_all(parent)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            match &export.contents {
                ExportContents::File { bytes } => {
                    seeddesk_atomic_file::write(&path, bytes)?;
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                }
                ExportContents::Link { target } => std::os::unix::fs::symlink(target, &path)?,
                ExportContents::Executable => {
                    std::os::unix::fs::symlink(&executable.access, &path)?;
                }
                ExportContents::Launch(launch) => {
                    let recipe = serde_json::to_vec(&PreparedLaunch {
                        launch: launch.clone(),
                        image: identity,
                    })?;
                    ensure!(
                        recipe.len() <= MAX_EXPORT_FILE_BYTES,
                        "runtime launch recipe is too large"
                    );
                    seeddesk_atomic_file::write(&path, &recipe)?;
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                }
            }
        }
        let pointer = tempfile::Builder::new()
            .prefix(".runtime-export-pointer-")
            .tempfile_in(parent)?
            .into_temp_path();
        fs::remove_file(&pointer)?;
        std::os::unix::fs::symlink(directory.path(), &pointer)?;
        Ok(Self {
            lease: ExportLease(Arc::new(ExportDirectory {
                directory,
                _executable: executable,
            })),
            staged_pointer: pointer,
            publication: publication.to_path_buf(),
            expected_epoch,
            epoch,
        })
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        self.lease.directory()
    }

    /// The owner checks its in-memory epoch at the accepted-worker transition.
    /// A stale preparation is discarded before touching active discovery.
    pub fn commit(self, active_epoch: u64) -> Result<ActiveExports> {
        ensure!(
            active_epoch == self.expected_epoch,
            "runtime export preparation is stale"
        );
        fs::rename(&self.staged_pointer, &self.publication)
            .context("commit accepted runtime exports")?;
        Ok(ActiveExports {
            lease: self.lease,
            epoch: self.epoch,
        })
    }
}

/// An admitted activation owns the selected executable's inode. Unlinking a
/// retired catalog cannot change this program or invalidate its descriptor.
pub struct OpenedExport {
    pub executable: File,
    pub arguments: Vec<String>,
}

impl OpenedExport {
    fn launch(&self) -> ChildCommand<'_> {
        let mut launch = ChildCommand::new(&self.executable);
        launch
            .args(&self.arguments)
            .envs(std::env::vars_os())
            // `.` keeps the directory this process stands in, even one that
            // has since been removed.
            .current_dir(".");
        launch
    }

    /// Replace the descriptor launcher, retaining the inode until exec has
    /// acquired it. No extra process remains after the helper starts.
    pub fn exec(self) -> io::Error {
        let launch = self.launch();
        match launch.prepare() {
            Ok(prepared) => prepared.exec(),
            Err(error) => error,
        }
    }
}

/// Dispatch the exact fixed executable mode. Malformed requests fail here and
/// can never fall through into broker startup. Execution preserves the private
/// bus daemon's environment, credentials, namespace and process group.
pub fn execute_request(arguments: &[OsString]) -> Result<()> {
    let [argument, publication, recipe, forwarded @ ..] = arguments else {
        bail!("runtime export execution needs one publication and recipe");
    };
    ensure!(
        argument == EXEC_ARGUMENT,
        "invalid runtime export execution mode"
    );
    let recipe = recipe
        .to_str()
        .context("runtime export recipe is not UTF-8")?;
    ensure!(
        forwarded.len() <= MAX_LAUNCH_ARGUMENTS,
        "too many runtime launch arguments"
    );
    let mut bytes = 0usize;
    for argument in forwarded {
        bytes = bytes
            .checked_add(argument.len())
            .context("runtime launch size overflow")?;
        ensure!(
            bytes <= MAX_EXPORT_FILE_BYTES,
            "runtime launch arguments are too large"
        );
    }
    let forwarded = forwarded
        .iter()
        .map(|argument| {
            argument
                .to_str()
                .map(str::to_owned)
                .context("runtime launch argument is not UTF-8")
        })
        .collect::<Result<Vec<_>>>()?;
    let opened = open_launch_with_arguments(Path::new(publication), recipe, &forwarded)?;
    Err(opened.exec()).context("execute the retained runtime export")
}

/// Retry full acquisition if retirement unlinks files or changes publication between opening the
/// recipe and executable.
/// No helper runs and no authority is issued before acquisition finishes.
pub fn open_launch(publication: &Path, recipe: &str) -> Result<OpenedExport> {
    open_launch_with(publication, recipe, || {})
}

/// Append literal arguments only when the accepted recipe explicitly opts in.
/// No shell parsing or environment substitution occurs. The combined prefix
/// and caller arguments share the existing count and byte bounds.
pub fn open_launch_with_arguments(
    publication: &Path,
    recipe: &str,
    arguments: &[String],
) -> Result<OpenedExport> {
    validate_launch_arguments(arguments)?;
    open_launch_with_forwarded(publication, recipe, arguments, || {})
}

fn open_launch_with(
    publication: &Path,
    recipe: &str,
    before_executable: impl FnMut(),
) -> Result<OpenedExport> {
    open_launch_with_forwarded(publication, recipe, &[], before_executable)
}

fn validate_launch_arguments(arguments: &[String]) -> Result<()> {
    ensure!(
        arguments.len() <= MAX_LAUNCH_ARGUMENTS,
        "too many runtime launch arguments"
    );
    let bytes = arguments.iter().try_fold(0usize, |size, argument| {
        ensure!(
            !argument.contains('\0'),
            "runtime launch argument contains NUL"
        );
        size.checked_add(argument.len())
            .context("runtime launch size overflow")
    })?;
    ensure!(
        bytes <= MAX_EXPORT_FILE_BYTES,
        "runtime launch arguments are too large"
    );
    Ok(())
}

fn open_launch_with_forwarded(
    publication: &Path,
    recipe: &str,
    forwarded: &[String],
    mut before_executable: impl FnMut(),
) -> Result<OpenedExport> {
    let recipe = relative_path(recipe)?;
    ensure!(
        publication.is_absolute(),
        "runtime publication must be absolute"
    );
    for _ in 0..MAX_CATALOG_OPEN_ATTEMPTS {
        let attempt = (|| -> Result<Option<OpenedExport>> {
            let directory = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
                .open(publication)?;
            let description = open_catalog_file(&directory, recipe, false)?;
            ensure!(
                description.metadata()?.len() <= MAX_EXPORT_FILE_BYTES as u64,
                "runtime launch recipe is too large"
            );
            let mut bytes = Vec::new();
            description
                .take((MAX_EXPORT_FILE_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() <= MAX_EXPORT_FILE_BYTES,
                "runtime launch recipe is too large"
            );
            let prepared: PreparedLaunch = serde_json::from_slice(&bytes)?;
            let mut launch = prepared.launch;
            launch.validate()?;
            ensure!(
                forwarded.is_empty() || launch.forward_arguments,
                "runtime launch recipe does not accept arguments"
            );
            ensure!(
                launch.arguments.len().saturating_add(forwarded.len()) <= MAX_LAUNCH_ARGUMENTS,
                "too many runtime launch arguments"
            );
            let prefix_bytes = launch.arguments.iter().map(String::len).sum::<usize>();
            let forwarded_bytes = forwarded.iter().map(String::len).sum::<usize>();
            ensure!(
                prefix_bytes.saturating_add(forwarded_bytes) <= MAX_EXPORT_FILE_BYTES,
                "runtime launch arguments are too large"
            );
            launch.arguments.extend_from_slice(forwarded);
            before_executable();
            let executable = open_catalog_file(&directory, Path::new(&launch.executable), true)?;
            // Keeping directory open prevents inode reuse from fooling this post-open check.
            let held = directory.metadata()?;
            let selected = fs::metadata(publication)?;
            if (held.dev(), held.ino()) != (selected.dev(), selected.ino()) {
                return Ok(None);
            }
            ensure!(
                executable_identity(&executable)? == prepared.image,
                "runtime launch executable identity changed"
            );
            Ok(Some(OpenedExport {
                executable,
                arguments: launch.arguments,
            }))
        })();
        match attempt {
            Ok(Some(opened)) => return Ok(opened),
            Ok(None) => {}
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    bail!("runtime export could not be opened while its catalog was changing")
}

fn open_catalog_file(directory: &File, path: &Path, executable: bool) -> Result<File> {
    let path = CString::new(path.as_os_str().as_encoded_bytes())?;
    let descriptor = unsafe {
        // SAFETY: directory is live, path is terminated, and openat returns a
        // new descriptor which is immediately given one File owner below.
        libc::openat(
            directory.as_raw_fd(),
            path.as_ptr(),
            libc::O_RDONLY
                | libc::O_CLOEXEC
                | if executable { 0 } else { libc::O_NOFOLLOW }
                | libc::O_NONBLOCK,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let file = unsafe {
        // SAFETY: openat just returned this owned, previously unowned fd.
        File::from_raw_fd(descriptor)
    };
    ensure!(
        file.metadata()?.is_file(),
        "runtime export is not a regular file"
    );
    Ok(file)
}

fn executable_identity(source: &File) -> Result<ExecutableIdentity> {
    let identity = source.metadata()?;
    ensure!(
        identity.is_file() && identity.mode() & 0o111 != 0,
        "runtime export executable is invalid"
    );
    Ok(ExecutableIdentity {
        device: identity.dev(),
        inode: identity.ino(),
    })
}

#[cfg(test)]
#[path = "activation_exports_tests.rs"]
mod tests;
