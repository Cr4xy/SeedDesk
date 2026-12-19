//! Document-store mediation for file chooser results.
//!
//! The question is put in a File Explorer window the desktop launches, outside
//! the asking application's filesystem sandbox and answered through generation
//! policy. This module is the narrow return boundary: it identifies
//! the kernel process behind the private-bus sender, validates every selected
//! filesystem object, and, for a Flatpak caller, replaces host paths with
//! persistent document-portal grants before a public response is emitted.

#[path = "portal_documents/open_resource.rs"]
pub mod open_resource;
pub mod trash_resource;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsStr, OsString},
    fs,
    os::{
        fd::{AsFd, FromRawFd, OwnedFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
        },
    },
    path::{Component, Path, PathBuf},
    sync::{mpsc, Arc, OnceLock},
    thread,
};

use anyhow::{bail, Context, Result};
use seeddesk_core::{
    app_sandbox_launch,
    link_free::{open_link_free, stat_entry, ObjectKind},
    session_control::process_start_ticks,
};

use crate::{
    dbus::{Connection, Message, Value, PROPERTIES_INTERFACE},
    document_services::{authenticated_documents_owner, DOCUMENTS_NAME, DOCUMENT_SERVICES},
    portal::{self, FileChooserKind, FileChooserRequest, FileChooserSelection},
};

pub mod file_transfer;
pub mod open_access;
mod selected_open;
mod transfer_binding;
pub mod wallpaper;
use open_access::OpenAccess;
use selected_open::SelectedOpen;

const DOCUMENTS_PATH: &str = "/org/freedesktop/portal/documents";
const DOCUMENTS_INTERFACE: &str = "org.freedesktop.portal.Documents";
const DOCUMENTS_MINIMUM_VERSION: u32 = 4;
const DOCUMENT_FLAG_REUSE_EXISTING: u32 = 1;
const DOCUMENT_FLAG_PERSISTENT: u32 = 2;
const DOCUMENT_FLAG_AS_NEEDED_BY_APP: u32 = 4;
const DOCUMENT_FLAG_DIRECTORY: u32 = 8;
const MAX_DOCUMENT_ID_BYTES: usize = 255;
const ROLLBACK_WORKERS: usize = 2;
const ROLLBACK_QUEUE: usize = 64;

type DocumentPermissions = BTreeMap<String, BTreeSet<String>>;

/// Static failure-step tag for diagnosing refused file chooser requests without logging paths,
/// names, or bytes from an error chain; applications always see only a single refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Activate,
    Version,
    Suggestion,
    Lookup,
    Info,
    Open,
    AddFull,
    AddNamedFull,
    Validate,
    CallerGone,
    /// Asking the desktop to present the chooser, and hearing its answer.
    Ask,
    /// The bounded revalidation between document access and the response.
    Complete,
    /// The desktop answered something this request never asks for.
    Unexpected,
}

impl Step {
    fn label(self) -> &'static str {
        match self {
            Self::Activate => "activate",
            Self::Version => "version",
            Self::Suggestion => "suggestion",
            Self::Lookup => "lookup",
            Self::Info => "info",
            Self::Open => "open",
            Self::AddFull => "add_full",
            Self::AddNamedFull => "add_named_full",
            Self::Validate => "validate",
            Self::CallerGone => "caller_gone",
            Self::Ask => "ask",
            Self::Complete => "complete",
            Self::Unexpected => "unexpected",
        }
    }
}

impl std::fmt::Display for Step {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

impl std::error::Error for Step {}

pub fn failed_step(error: &anyhow::Error) -> &'static str {
    error
        .downcast_ref::<Step>()
        .copied()
        .map_or("unknown", Step::label)
}

/// Omit systemd unit hints so dbus-daemon starts helpers inside the launch's mount namespace;
/// user-systemd FUSE mounts are invisible to the sandbox.
pub fn publish(services: &Path) -> Result<()> {
    publish_with(services, |service| {
        service.executable.resolve("private-bus document service")
    })
}

fn publish_with(
    services: &Path,
    resolve: impl Fn(crate::document_services::DocumentService) -> Result<PathBuf>,
) -> Result<()> {
    fs::create_dir_all(services).context("prepare the document service directory")?;
    // Resolve both before publishing either: a refusal cannot leave one helper
    // from this generation beside a stale entry from an earlier generation.
    let executables = DOCUMENT_SERVICES
        .map(&resolve)
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    for (document_service, executable) in DOCUMENT_SERVICES.into_iter().zip(executables) {
        let service = services.join(format!("{}.service", document_service.name));
        let stated = format!(
            "[D-BUS Service]\nName={}\nExec={}\n",
            document_service.name,
            executable.display()
        );
        if fs::read_to_string(&service).ok().as_deref() != Some(stated.as_str()) {
            seeddesk_atomic_file::write(&service, stated).with_context(|| {
                format!("write the document service file {}", service.display())
            })?;
        }
    }
    Ok(())
}

/// Shadow distribution activation and stale generation entries after a failure.
/// A document request then fails within its private bus, without asking the
/// login user manager to mount documents in a different namespace.
pub fn publish_unavailable(services: &Path) -> Result<()> {
    for service in DOCUMENT_SERVICES {
        seeddesk_atomic_file::write(
            services.join(format!("{}.service", service.name)),
            format!("[D-BUS Service]\nName={}\nExec=/bin/false\n", service.name),
        )?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct DocumentEndpoint {
    socket: Arc<Path>,
    uid: u32,
    binding: Option<seeddesk_core::desktop_protocol::TransferBusBinding>,
}

impl DocumentEndpoint {
    pub fn new(socket: &Path, uid: u32) -> Self {
        Self {
            socket: Arc::from(socket),
            uid,
            binding: None,
        }
    }

    pub fn registered(
        binding: &seeddesk_core::desktop_protocol::TransferBusBinding,
    ) -> Result<Self> {
        binding.validate()?;
        Ok(Self {
            socket: Arc::from(PathBuf::from(OsString::from_vec(binding.socket.clone()))),
            uid: binding.uid,
            binding: Some(binding.clone()),
        })
    }

    fn connect(&self) -> Result<DocumentsConnection> {
        let mut connection = Connection::open(&self.socket, self.uid)
            .context("join the application bus for document access")?;
        let bus = self
            .binding
            .as_ref()
            .map(|binding| transfer_binding::BoundBus::authenticate(&mut connection, binding))
            .transpose()?;
        let destination = authenticated_documents_owner(&mut connection)
            .context(Step::Activate)
            .context("authenticate the application's document service")?;
        if let Some(bus) = &bus {
            bus.revalidate(&connection)?;
        }
        Ok(DocumentsConnection {
            connection,
            destination,
            bus,
        })
    }
}

struct DocumentsConnection {
    connection: Connection,
    destination: String,
    bus: Option<transfer_binding::BoundBus>,
}

impl DocumentsConnection {
    fn revalidate(&self) -> Result<()> {
        if let Some(bus) = &self.bus {
            bus.revalidate(&self.connection)?;
        }
        Ok(())
    }
}

impl Drop for DocumentsConnection {
    fn drop(&mut self) {
        seeddesk_core::socket_end::end_socket(&self.connection);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallerAccess {
    Native {
        pid: u32,
        start_ticks: u64,
    },
    Flatpak {
        pid: u32,
        start_ticks: u64,
        application_id: String,
    },
}

impl CallerAccess {
    fn process(&self) -> (u32, u64) {
        match self {
            Self::Native { pid, start_ticks }
            | Self::Flatpak {
                pid, start_ticks, ..
            } => (*pid, *start_ticks),
        }
    }

    fn still_alive(&self) -> bool {
        let (pid, expected) = self.process();
        fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| process_start_ticks(&stat).ok())
            == Some(expected)
    }
}

/// Classifies caller without trusting app-provided IDs: a differing root/mount namespace is a
/// nested sandbox whose Flatpak metadata via [`app_sandbox_launch::process_application_id`] gives
/// the ID (unknown sandboxes are refused, not given unusable host URIs). SeedDesk-sandboxed callers
/// arrive via their launch's bus proxy, whose PID carries launch identity but not app files.
pub fn classify_caller(pid: u32) -> Result<CallerAccess> {
    if pid == 0 {
        bail!("the file chooser caller has no process identity");
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))
        .context("read the file chooser caller identity")?;
    let start_ticks =
        process_start_ticks(&stat).context("parse the file chooser caller identity")?;
    if let Some(application_id) = app_sandbox_launch::process_application_id(pid)
        .context("read the file chooser caller sandbox identity")?
    {
        let after = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| process_start_ticks(&stat).ok());
        if after != Some(start_ticks) {
            bail!("the file chooser caller ended while its identity was checked");
        }
        return Ok(CallerAccess::Flatpak {
            pid,
            start_ticks,
            application_id,
        });
    }
    use std::os::unix::fs::MetadataExt;
    let caller_root = fs::metadata(format!("/proc/{pid}/root"))
        .context("inspect the file chooser caller filesystem")?;
    let service_root = fs::metadata("/").context("inspect the portal filesystem")?;
    let caller_mount = fs::metadata(format!("/proc/{pid}/ns/mnt"))
        .context("inspect the file chooser caller mount namespace")?;
    let service_mount =
        fs::metadata("/proc/self/ns/mnt").context("inspect the portal mount namespace")?;
    if (caller_root.dev(), caller_root.ino()) != (service_root.dev(), service_root.ino())
        || (caller_mount.dev(), caller_mount.ino()) != (service_mount.dev(), service_mount.ino())
    {
        bail!("the file chooser caller uses an unsupported filesystem sandbox");
    }
    Ok(CallerAccess::Native { pid, start_ticks })
}

/// Returns the PID whose root holds `caller`'s file view: SeedDesk-sandboxed calls arrive via a bus
/// proxy lacking the app's files, so the view is the sandbox's first process recorded by the launch
/// holder. Sandboxed callers with any other identity are refused there.
pub fn caller_view(caller: &CallerAccess) -> Result<u32> {
    caller_view_in(caller, app_sandbox_launch::current()?)
}

fn caller_view_in(
    caller: &CallerAccess,
    launch: Option<app_sandbox_launch::SandboxLaunch>,
) -> Result<u32> {
    match (caller, launch) {
        (CallerAccess::Flatpak { application_id, .. }, Some(launch)) => {
            if *application_id != launch.application_id {
                bail!("the caller is not this sandboxed launch's application");
            }
            Ok(launch.running_process()?.pid)
        }
        (CallerAccess::Native { pid, .. } | CallerAccess::Flatpak { pid, .. }, _) => Ok(*pid),
    }
}

#[cfg(test)]
fn flatpak_application_id(info: &str) -> Option<String> {
    app_sandbox_launch::flatpak_application_id(info)
}

fn valid_application_id(value: &str) -> bool {
    value.len() <= portal::MAX_FILE_CHOOSER_TEXT_BYTES
        && app_sandbox_launch::valid_application_id(value)
}

#[derive(Clone)]
enum Undo {
    Revoke {
        document_id: String,
        application_id: String,
        permissions: Vec<String>,
    },
}

#[derive(Clone)]
struct Rollback {
    endpoint: DocumentEndpoint,
    actions: Vec<Undo>,
}

struct RollbackJob(Rollback);

fn rollback_sender() -> &'static mpsc::SyncSender<RollbackJob> {
    static SENDER: OnceLock<mpsc::SyncSender<RollbackJob>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (sender, receiver) = mpsc::sync_channel::<RollbackJob>(ROLLBACK_QUEUE);
        let receiver = Arc::new(std::sync::Mutex::new(receiver));
        for index in 0..ROLLBACK_WORKERS {
            let receiver = receiver.clone();
            let _ = thread::Builder::new()
                .name(format!("seeddesk-document-rollback-{index}"))
                .spawn(move || loop {
                    let next = receiver
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .recv();
                    let Ok(RollbackJob(rollback)) = next else {
                        break;
                    };
                    rollback.run();
                });
        }
        sender
    })
}

impl Rollback {
    fn run(self) {
        let Ok(mut connection) = self.endpoint.connect() else {
            return;
        };
        for action in self.actions.into_iter().rev() {
            let message = match action {
                Undo::Revoke {
                    document_id,
                    application_id,
                    permissions,
                } => Message::call(
                    DOCUMENTS_NAME,
                    DOCUMENTS_PATH,
                    DOCUMENTS_INTERFACE,
                    "RevokePermissions",
                )
                .with_body(vec![
                    Value::Str(document_id),
                    Value::Str(application_id),
                    Value::strings(permissions),
                ]),
            };
            let _ = call(&mut connection, message);
        }
    }
}

/// A completed response whose document permissions are not durable until the
/// response bytes have reached the caller's bus. Dropping it first schedules
/// bounded rollback away from the desktop dispatch thread.
pub struct PreparedSelection {
    pub uris: Vec<String>,
    rollback: Option<Rollback>,
    /// Pin each resolved Open target until the success response is flushed.
    _opened: Vec<SelectedOpen>,
}

impl PreparedSelection {
    pub fn commit(&mut self) {
        self.rollback.take();
    }
}

impl Drop for PreparedSelection {
    fn drop(&mut self) {
        if let Some(rollback) = self.rollback.take() {
            match rollback_sender().try_send(RollbackJob(rollback)) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(RollbackJob(rollback)))
                | Err(mpsc::TrySendError::Disconnected(RollbackJob(rollback))) => {
                    // The queue is larger than every request this process
                    // admits; this is a fail-safe for dead executor threads.
                    rollback.run();
                }
            }
        }
    }
}

pub fn resolve_request_paths(
    endpoint: Option<&DocumentEndpoint>,
    access: &CallerAccess,
    request: &mut FileChooserRequest,
) -> Result<()> {
    resolve_suggestions(endpoint, access, request).context(Step::Suggestion)
}

fn resolve_suggestions(
    endpoint: Option<&DocumentEndpoint>,
    access: &CallerAccess,
    request: &mut FileChooserRequest,
) -> Result<()> {
    if let (Some(endpoint), Some(current)) = (endpoint, request.current_folder.as_mut()) {
        if let Some(resolved) = resolve_document_path(endpoint, access, current)? {
            let resolved = path_from_bytes(&resolved)?;
            let folder = if resolved.is_dir() {
                resolved
            } else {
                resolved
                    .parent()
                    .map(Path::to_owned)
                    .context("a document-store suggestion has no containing folder")?
            };
            *current = folder.as_os_str().as_bytes().to_vec();
        }
    }
    if let (Some(endpoint), Some(current)) = (endpoint, request.current_file.as_mut()) {
        if let Some(resolved) = resolve_document_path(endpoint, access, current)? {
            *current = resolved;
        }
    }
    Ok(())
}

/// Where a path inside the document portal's mount leads on the host: the
/// object the document holds, and the names below it when that object is a
/// folder.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DocumentLocation {
    host: PathBuf,
    /// Relative and made only of plain names; empty for the object itself.
    suffix: PathBuf,
}

impl DocumentLocation {
    fn joined(&self) -> PathBuf {
        if self.suffix.as_os_str().is_empty() {
            self.host.clone()
        } else {
            self.host.join(&self.suffix)
        }
    }
}

fn resolve_document_path(
    endpoint: &DocumentEndpoint,
    access: &CallerAccess,
    raw: &[u8],
) -> Result<Option<Vec<u8>>> {
    let Some(location) = resolve_document_location(endpoint, access, raw)? else {
        return Ok(None);
    };
    let bytes = location.joined().as_os_str().as_bytes().to_vec();
    bounded_path(&bytes)?;
    Ok(Some(bytes))
}

fn resolve_document_location(
    endpoint: &DocumentEndpoint,
    access: &CallerAccess,
    raw: &[u8],
) -> Result<Option<DocumentLocation>> {
    let path = path_from_bytes(raw)?;
    let mut prefixes = Vec::new();
    if matches!(access, CallerAccess::Flatpak { .. }) {
        prefixes.push(PathBuf::from("/run/flatpak/doc"));
        prefixes.push(PathBuf::from(format!("/run/user/{}/doc", endpoint.uid)));
    } else if let Ok(mountpoint) = documents_mountpoint(endpoint) {
        prefixes.push(mountpoint);
    }
    let Some(relative) = prefixes
        .iter()
        .find_map(|prefix| path.strip_prefix(prefix).ok())
    else {
        return Ok(None);
    };
    let mut components = relative.components();
    let Some(Component::Normal(document_id)) = components.next() else {
        return Ok(None);
    };
    // Document URIs repeat the exported basename after the ID; Info already includes it, so only
    // later components belong in suffix.
    let visible_basename = components
        .next()
        .map(|component| match component {
            Component::Normal(name) => Ok(name.to_owned()),
            _ => bail!("a document chooser path has an invalid visible file name"),
        })
        .transpose()?;
    let suffix = components
        .map(|component| match component {
            Component::Normal(name) => Ok(name.to_owned()),
            _ => bail!("a document chooser path contains a parent traversal"),
        })
        .collect::<Result<Vec<_>>>()?;
    let document_id = document_id
        .to_str()
        .filter(|id| valid_document_id(id))
        .context("a document chooser path has an invalid document identifier")?;
    let (host, permissions) = document_info(endpoint, document_id)?;
    if let CallerAccess::Flatpak { application_id, .. } = access {
        let granted = permissions.get(application_id).is_some_and(|permissions| {
            permissions.contains("read") || permissions.contains("write")
        });
        if !granted {
            bail!("the file chooser caller cannot access that document-store path");
        }
    }
    let host = path_from_bytes(&host)?;
    if visible_basename
        .as_deref()
        .is_some_and(|visible| host.file_name() != Some(visible))
    {
        bail!("a document chooser path names the wrong visible file");
    }
    let location = DocumentLocation {
        host,
        suffix: suffix.into_iter().collect(),
    };
    bounded_path(location.joined().as_os_str().as_bytes())?;
    Ok(Some(location))
}

#[cfg(any(test, feature = "test-support"))]
pub fn prepare_selection(
    endpoint: Option<&DocumentEndpoint>,
    access: &CallerAccess,
    request: &FileChooserRequest,
    selection: &FileChooserSelection,
) -> Result<PreparedSelection> {
    prepare_selection_with_access(endpoint, access, request, selection, OpenAccess::ReadOnly)
}

pub fn prepare_selection_with_access(
    endpoint: Option<&DocumentEndpoint>,
    access: &CallerAccess,
    request: &FileChooserRequest,
    selection: &FileChooserSelection,
    open_access: OpenAccess,
) -> Result<PreparedSelection> {
    if !access.still_alive() {
        return Err(anyhow::Error::new(Step::CallerGone))
            .context("the file chooser caller ended before its selection was returned");
    }
    let ValidatedSelection {
        paths,
        opened,
        save_folders,
    } = validated_selection(access, request, selection, open_access).context(Step::Validate)?;
    if !access.still_alive() {
        return Err(anyhow::Error::new(Step::CallerGone))
            .context("the file chooser caller ended while its selection was checked");
    }
    match access {
        CallerAccess::Native { .. } => Ok(PreparedSelection {
            uris: paths.iter().map(|path| file_uri(path)).collect(),
            rollback: None,
            _opened: opened,
        }),
        CallerAccess::Flatpak { application_id, .. } => {
            let endpoint = endpoint.context("document access is unavailable for this sandbox")?;
            require_documents_version(endpoint)
                .context(Step::Version)
                .context("check the document portal version")?;
            let mut prepared = PreparedSelection {
                uris: Vec::with_capacity(paths.len()),
                rollback: Some(Rollback {
                    endpoint: endpoint.clone(),
                    actions: Vec::new(),
                }),
                _opened: Vec::new(),
            };
            let mut save_folders = save_folders.into_iter();
            for (index, path) in paths.iter().enumerate() {
                let directory = matches!(
                    request.kind,
                    FileChooserKind::OpenFile {
                        directory: true,
                        ..
                    }
                );
                let for_save = matches!(
                    request.kind,
                    FileChooserKind::SaveFile | FileChooserKind::SaveFiles { .. }
                );
                let held = if for_save {
                    HeldTarget::SaveFolder(
                        save_folders
                            .next()
                            .context("a save target has no folder opened at validation")?,
                    )
                } else {
                    HeldTarget::Object(
                        opened
                            .get(index)
                            .context("a selected object was not opened at validation")?
                            .descriptor()?,
                    )
                };
                let (uri, undo) = register_document(
                    endpoint,
                    path,
                    application_id,
                    directory,
                    for_save || open_access == OpenAccess::Editable,
                    held,
                )?;
                if let Some(undo) = undo {
                    prepared
                        .rollback
                        .as_mut()
                        .expect("the provisional rollback exists while grants are made")
                        .actions
                        .push(undo);
                }
                prepared.uris.push(uri);
            }
            for target in &opened {
                target.revalidate()?;
            }
            prepared._opened = opened;
            if !access.still_alive() {
                return Err(anyhow::Error::new(Step::CallerGone))
                    .context("the file chooser caller ended while document access was prepared");
            }
            if prepared
                .rollback
                .as_ref()
                .is_some_and(|rollback| rollback.actions.is_empty())
            {
                prepared.rollback = None;
            }
            Ok(prepared)
        }
    }
}

#[cfg(test)]
fn validated_paths(
    request: &FileChooserRequest,
    selection: &FileChooserSelection,
) -> Result<Vec<PathBuf>> {
    validated_selection(&tests::native(), request, selection, OpenAccess::ReadOnly)
        .map(|validated| validated.paths)
}

struct ValidatedSelection {
    paths: Vec<PathBuf>,
    /// For an Open, each selected object, pinned in the order of `paths`.
    opened: Vec<SelectedOpen>,
    /// For a confined caller's Save, the folder each target is created or
    /// replaced in, opened with no link in its name, in the order of `paths`.
    save_folders: Vec<OwnedFd>,
}

/// Validates a chooser selection and opens its targets: native callers may follow links as the user
/// does, whereas confined callers open every path component link-free and grant access only to the
/// exact opened object so symlinks cannot redirect confinement.
fn validated_selection(
    access: &CallerAccess,
    request: &FileChooserRequest,
    selection: &FileChooserSelection,
    open_access: OpenAccess,
) -> Result<ValidatedSelection> {
    let confined = matches!(access, CallerAccess::Flatpak { .. });
    if open_access == OpenAccess::Editable
        && !matches!(
            request.kind,
            FileChooserKind::OpenFile {
                directory: false,
                ..
            }
        )
    {
        bail!("editable access requires an explicit file Open selection");
    }
    let count_ok = match &request.kind {
        FileChooserKind::OpenFile { multiple, .. } => {
            !selection.paths.is_empty() && (*multiple || selection.paths.len() == 1)
        }
        FileChooserKind::SaveFile => selection.paths.len() == 1,
        FileChooserKind::SaveFiles { files } => selection.paths.len() == files.len(),
    };
    if !count_ok {
        bail!("the desktop returned an invalid file chooser selection count");
    }
    if selection.choices.len() != request.choices.len()
        || !selection
            .choices
            .iter()
            .zip(&request.choices)
            .all(|((id, selected), choice)| {
                id == &choice.id
                    && if choice.options.is_empty() {
                        matches!(selected.as_str(), "true" | "false")
                    } else {
                        choice.options.iter().any(|(option, _)| option == selected)
                    }
            })
    {
        bail!("the desktop returned invalid file chooser choices");
    }
    if selection.current_filter.as_ref().is_some_and(|filter| {
        !request.filters.contains(filter) && request.current_filter.as_ref() != Some(filter)
    }) {
        bail!("the desktop returned an unknown file chooser filter");
    }
    if selection.overwrite_approved.len() > selection.paths.len()
        || selection
            .overwrite_approved
            .iter()
            .any(|path| !selection.paths.contains(path))
        || selection
            .overwrite_approved
            .iter()
            .collect::<BTreeSet<_>>()
            .len()
            != selection.overwrite_approved.len()
    {
        bail!("the desktop returned invalid overwrite approvals");
    }
    if matches!(request.kind, FileChooserKind::OpenFile { .. })
        && !selection.overwrite_approved.is_empty()
    {
        bail!("an open-file selection unexpectedly approved replacement");
    }
    let mut opened = Vec::new();
    let mut save_folders = Vec::new();
    let paths = selection
        .paths
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            let path = path_from_bytes(raw)?;
            match &request.kind {
                FileChooserKind::OpenFile { directory, .. } => {
                    let writable = open_access == OpenAccess::Editable;
                    let target = if confined {
                        let kind = if *directory {
                            ObjectKind::Folder
                        } else {
                            ObjectKind::File
                        };
                        let descriptor = open_link_free(&path, kind, writable)
                            .context("open the selected object without following a link")?;
                        SelectedOpen::from_descriptor(descriptor, &path, writable)?
                    } else {
                        SelectedOpen::resolve(&path, *directory, writable)?
                    };
                    let path = target.path.clone();
                    opened.push(target);
                    return Ok(path);
                }
                FileChooserKind::SaveFile | FileChooserKind::SaveFiles { .. } if confined => {
                    let approved = selection.overwrite_approved.contains(raw);
                    save_folders.push(confined_save_folder(&path, approved)?);
                }
                FileChooserKind::SaveFile | FileChooserKind::SaveFiles { .. } => {
                    match fs::symlink_metadata(&path) {
                        Ok(metadata) => {
                            if metadata.file_type().is_symlink() || !metadata.is_file() {
                                bail!("the selected save target has the wrong file type");
                            }
                            if !selection.overwrite_approved.contains(raw) {
                                bail!("a save target appeared without overwrite approval");
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            if !path.parent().is_some_and(Path::is_dir) {
                                bail!("the selected save folder is no longer available");
                            }
                        }
                        Err(error) => {
                            return Err(error).context("inspect the selected save target")
                        }
                    }
                }
            }
            if let FileChooserKind::SaveFiles { files } = &request.kind {
                let expected = files
                    .get(index)
                    .context("a save target has no input name")?;
                if path.file_name().map(OsStr::as_bytes) != Some(expected.as_slice()) {
                    bail!("the desktop changed a save target name unexpectedly");
                }
            }
            Ok(path)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(ValidatedSelection {
        paths,
        opened,
        save_folders,
    })
}

/// Opens a confined Save target's parent folder link-free and checks the target entry inside it:
/// regular file only when replacing is approved, absent for a new file, and never a symlink or
/// anything else.
fn confined_save_folder(path: &Path, replacing_approved: bool) -> Result<OwnedFd> {
    let name = path
        .file_name()
        .filter(|name| !name.is_empty())
        .context("a save target has no file name")?;
    let parent = path
        .parent()
        .context("a save target has no parent folder")?;
    let folder = open_link_free(parent, ObjectKind::Folder, false)
        .context("open the selected save folder without following a link")?;
    match stat_entry(folder.as_fd(), name) {
        Ok(stat) => {
            if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
                bail!("the selected save target has the wrong file type");
            }
            if !replacing_approved {
                bail!("a save target appeared without overwrite approval");
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect the selected save target"),
    }
    Ok(folder)
}

/// What a confined caller's document grant is given, opened at validation:
/// the selected object itself, or the folder a Save target is named in.
enum HeldTarget {
    Object(OwnedFd),
    SaveFolder(OwnedFd),
}

fn register_document(
    endpoint: &DocumentEndpoint,
    path: &Path,
    application_id: &str,
    directory: bool,
    writable: bool,
    held: HeldTarget,
) -> Result<(String, Option<Undo>)> {
    let path_bytes = path.as_os_str().as_bytes();
    bounded_path(path_bytes)?;
    let basename = path
        .file_name()
        .map(OsStr::as_bytes)
        .filter(|name| !name.is_empty() && !name.contains(&0))
        .context("a selected path has no file name")?;
    // Whether the target exists is read from the objects held, never by
    // following the name again.
    let exists = match &held {
        HeldTarget::Object(descriptor) => {
            use std::os::unix::fs::MetadataExt;
            fs::File::from(descriptor.try_clone()?)
                .metadata()
                .context("inspect the selected object")?
                .nlink()
                > 0
        }
        HeldTarget::SaveFolder(folder) => {
            match stat_entry(folder.as_fd(), OsStr::from_bytes(basename)) {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(error).context("inspect the selected save target"),
            }
        }
    };
    let prior = if exists {
        lookup_document(endpoint, path_bytes)
            .context(Step::Lookup)
            .context("look up an existing document-store entry")?
    } else {
        String::new()
    };
    let prior_permissions = if prior.is_empty() {
        BTreeSet::new()
    } else {
        document_info(endpoint, &prior)
            .context(Step::Info)
            .context("inspect an existing document-store entry")?
            .1
            .remove(application_id)
            .unwrap_or_default()
    };
    // Opening conveys only the capability the request names. Save targets
    // must be writable, while an ordinary open must not silently expand the
    // application's authority merely because the host file is writable.
    let permissions = document_permissions(writable);
    let mut flags =
        DOCUMENT_FLAG_REUSE_EXISTING | DOCUMENT_FLAG_PERSISTENT | DOCUMENT_FLAG_AS_NEEDED_BY_APP;
    if directory {
        flags |= DOCUMENT_FLAG_DIRECTORY;
    }
    let (document_id, _mountpoint) = match held {
        HeldTarget::SaveFolder(folder) => add_named_full(
            endpoint,
            folder,
            basename,
            flags,
            application_id,
            permissions,
        )
        .context(Step::AddNamedFull)
        .context("add a named document-store entry")?,
        HeldTarget::Object(descriptor) => {
            add_full_descriptor(endpoint, descriptor, flags, application_id, permissions)
                .context(Step::AddFull)
                .context("add a document-store entry")?
        }
    };
    if document_id.is_empty() {
        return Ok((file_uri(path), None));
    }
    if !valid_document_id(&document_id) {
        bail!("the document portal returned an invalid identifier");
    }
    let prior_permissions = if prior == document_id {
        prior_permissions
    } else {
        BTreeSet::new()
    };
    let missing = permissions
        .iter()
        .filter(|permission| !prior_permissions.contains(**permission))
        .map(|permission| (*permission).to_owned())
        .collect::<Vec<_>>();
    let undo = if missing.is_empty() {
        None
    } else {
        Some(Undo::Revoke {
            document_id: document_id.clone(),
            application_id: application_id.to_owned(),
            permissions: missing,
        })
    };
    // Flatpak deliberately exposes the host document store under this stable
    // sandbox path, not under the private bus's host-side runtime directory.
    let uri = file_uri(
        &Path::new("/run/flatpak/doc")
            .join(&document_id)
            .join(OsStr::from_bytes(basename)),
    );
    Ok((uri, undo))
}

fn document_permissions(for_save: bool) -> &'static [&'static str] {
    if for_save {
        &["read", "write", "grant-permissions"]
    } else {
        &["read", "grant-permissions"]
    }
}

fn require_documents_version(endpoint: &DocumentEndpoint) -> Result<()> {
    let mut connection = endpoint.connect()?;
    let reply = call(
        &mut connection,
        Message::call(DOCUMENTS_NAME, DOCUMENTS_PATH, PROPERTIES_INTERFACE, "Get").with_body(vec![
            Value::Str(DOCUMENTS_INTERFACE.to_owned()),
            Value::Str("version".to_owned()),
        ]),
    )?;
    match reply.body.as_slice() {
        [Value::Variant(value)]
            if value
                .as_i64()
                .is_some_and(|version| version >= i64::from(DOCUMENTS_MINIMUM_VERSION)) =>
        {
            Ok(())
        }
        _ => bail!("the document portal does not support directory-safe grants"),
    }
}

fn documents_mountpoint(endpoint: &DocumentEndpoint) -> Result<PathBuf> {
    let mut connection = endpoint.connect()?;
    let reply = call(
        &mut connection,
        Message::call(
            DOCUMENTS_NAME,
            DOCUMENTS_PATH,
            DOCUMENTS_INTERFACE,
            "GetMountPoint",
        ),
    )?;
    let bytes = reply
        .body
        .first()
        .and_then(Value::as_bytes)
        .context("the document portal returned no mount point")?;
    path_from_bytes_allow_terminal_nul(&bytes)
}

fn lookup_document(endpoint: &DocumentEndpoint, path: &[u8]) -> Result<String> {
    let mut connection = endpoint.connect()?;
    let reply = call(
        &mut connection,
        Message::call(
            DOCUMENTS_NAME,
            DOCUMENTS_PATH,
            DOCUMENTS_INTERFACE,
            "Lookup",
        )
        .with_body(vec![byte_string(path)]),
    )?;
    match reply.body.as_slice() {
        [Value::Str(document_id)] if document_id.is_empty() || valid_document_id(document_id) => {
            Ok(document_id.clone())
        }
        _ => bail!("the document portal returned an invalid lookup result"),
    }
}

fn document_info(
    endpoint: &DocumentEndpoint,
    document_id: &str,
) -> Result<(Vec<u8>, DocumentPermissions)> {
    let mut connection = endpoint.connect()?;
    let reply = call(
        &mut connection,
        Message::call(DOCUMENTS_NAME, DOCUMENTS_PATH, DOCUMENTS_INTERFACE, "Info")
            .with_body(vec![Value::Str(document_id.to_owned())]),
    )?;
    let [path, applications] = reply.body.as_slice() else {
        bail!("the document portal returned invalid document information");
    };
    let path = path
        .as_bytes()
        .context("document information has no path")?;
    bounded_path(path.strip_suffix(&[0]).unwrap_or(&path))?;
    let Value::Array { element, items } = applications else {
        bail!("document information has no application permissions");
    };
    if element != "{sas}" {
        bail!("document information has invalid application permissions");
    }
    let mut parsed = std::collections::BTreeMap::new();
    for item in items {
        let Value::DictEntry(application, permissions) = item else {
            bail!("document information contains an invalid permission entry");
        };
        let application = application
            .as_str()
            .filter(|value| valid_application_id(value))
            .context("document information contains an invalid application")?;
        let Value::Array { element, items } = permissions.as_ref() else {
            bail!("document information contains an invalid permission list");
        };
        if element != "s" {
            bail!("document information contains an invalid permission list");
        }
        let permissions = items
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .context("invalid document permission")
            })
            .collect::<Result<BTreeSet<_>>>()?;
        parsed.insert(application.to_owned(), permissions);
    }
    Ok((path.strip_suffix(&[0]).unwrap_or(&path).to_vec(), parsed))
}

fn add_full_descriptor(
    endpoint: &DocumentEndpoint,
    descriptor: OwnedFd,
    flags: u32,
    application_id: &str,
    permissions: &[&str],
) -> Result<(String, Option<PathBuf>)> {
    let mut message = Message::call(
        DOCUMENTS_NAME,
        DOCUMENTS_PATH,
        DOCUMENTS_INTERFACE,
        "AddFull",
    );
    let handle = message.attach_unix_fd(descriptor)?;
    message.body = vec![
        Value::Array {
            element: "h".to_owned(),
            items: vec![handle],
        },
        Value::Uint32(flags),
        Value::Str(application_id.to_owned()),
        Value::strings(
            permissions
                .iter()
                .map(|permission| (*permission).to_owned()),
        ),
    ];
    let mut connection = endpoint.connect()?;
    let reply = call(&mut connection, message)?;
    let [Value::Array { element, items }, extra] = reply.body.as_slice() else {
        bail!("the document portal returned an invalid AddFull result");
    };
    if element != "s" || items.len() != 1 {
        bail!("the document portal returned an invalid document ID list");
    }
    let document_id = items[0]
        .as_str()
        .context("the document portal returned a non-text document ID")?
        .to_owned();
    Ok((document_id, extra_mountpoint(extra)))
}

/// Grants `basename` in `folder`, the folder opened at validation, so the
/// grant names exactly that folder whatever its name holds by now.
fn add_named_full(
    endpoint: &DocumentEndpoint,
    folder: OwnedFd,
    basename: &[u8],
    flags: u32,
    application_id: &str,
    permissions: &[&str],
) -> Result<(String, Option<PathBuf>)> {
    let message = add_named_full_message(folder, basename, flags, application_id, permissions)?;
    let mut connection = endpoint.connect()?;
    let reply = call(&mut connection, message)?;
    let [Value::Str(document_id), extra] = reply.body.as_slice() else {
        bail!("the document portal returned an invalid AddNamedFull result");
    };
    Ok((document_id.clone(), extra_mountpoint(extra)))
}

fn add_named_full_message(
    folder: OwnedFd,
    basename: &[u8],
    flags: u32,
    application_id: &str,
    permissions: &[&str],
) -> Result<Message> {
    let mut message = Message::call(
        DOCUMENTS_NAME,
        DOCUMENTS_PATH,
        DOCUMENTS_INTERFACE,
        "AddNamedFull",
    );
    let handle = message.attach_unix_fd(folder)?;
    message.body = vec![
        handle,
        byte_string(basename),
        Value::Uint32(flags),
        Value::Str(application_id.to_owned()),
        Value::strings(
            permissions
                .iter()
                .map(|permission| (*permission).to_owned()),
        ),
    ];
    Ok(message)
}

fn extra_mountpoint(extra: &Value) -> Option<PathBuf> {
    let bytes = extra.entry("mountpoint")?.as_bytes()?;
    path_from_bytes_allow_terminal_nul(&bytes).ok()
}

fn call(connection: &mut DocumentsConnection, mut message: Message) -> Result<Message> {
    message.destination = Some(connection.destination.clone());
    connection.revalidate()?;
    let serial = connection.connection.send(message)?;
    let reply = connection.connection.await_reply(serial)?;
    connection.revalidate()?;
    Ok(reply)
}

fn open_path(path: &Path, directory: bool) -> Result<OwnedFd> {
    let name = CString::new(path.as_os_str().as_bytes()).context("a selected path contains NUL")?;
    // Use O_RDONLY | O_NONBLOCK rather than O_PATH: some v4 document helpers reject O_PATH, and
    // O_NONBLOCK prevents hanging on a FIFO.
    let flags = libc::O_RDONLY
        | libc::O_NONBLOCK
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | if directory { libc::O_DIRECTORY } else { 0 };
    // SAFETY: `name` is a complete NUL-terminated pathname and a successful
    // call returns a new descriptor owned by this process.
    let raw = unsafe { libc::open(name.as_ptr(), flags) };
    if raw < 0 {
        return Err(std::io::Error::last_os_error()).context("open a selected document");
    }
    // SAFETY: a successful `open` returned a new descriptor owned here.
    let descriptor = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `metadata` points to writable storage for one complete stat.
    if unsafe { libc::fstat(raw, metadata.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("inspect a selected document");
    }
    // SAFETY: successful `fstat` initialized the complete structure.
    let metadata = unsafe { metadata.assume_init() };
    let object_type = metadata.st_mode & libc::S_IFMT;
    if (directory && object_type != libc::S_IFDIR) || (!directory && object_type != libc::S_IFREG) {
        bail!("a selected document changed type while it was opened");
    }
    Ok(descriptor)
}

fn byte_array(bytes: &[u8]) -> Value {
    Value::Array {
        element: "y".to_owned(),
        items: bytes.iter().copied().map(Value::Byte).collect(),
    }
}

fn byte_string(bytes: &[u8]) -> Value {
    let mut bytes = bytes.to_vec();
    bytes.push(0);
    byte_array(&bytes)
}

fn path_from_bytes(raw: &[u8]) -> Result<PathBuf> {
    bounded_path(raw)?;
    Ok(PathBuf::from(OsString::from_vec(raw.to_vec())))
}

fn path_from_bytes_allow_terminal_nul(raw: &[u8]) -> Result<PathBuf> {
    path_from_bytes(raw.strip_suffix(&[0]).unwrap_or(raw))
}

fn bounded_path(raw: &[u8]) -> Result<()> {
    if raw.is_empty()
        || raw.len() > portal::MAX_FILE_CHOOSER_PATH_BYTES
        || raw.contains(&0)
        || !Path::new(OsStr::from_bytes(raw)).is_absolute()
    {
        bail!("a file chooser path is invalid");
    }
    Ok(())
}

fn valid_document_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_DOCUMENT_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            uri.push(char::from(*byte));
        } else {
            use std::fmt::Write;
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_services_activate_directly_inside_the_application_namespace() {
        let directory = tempfile::tempdir().unwrap();
        publish_with(directory.path(), |service| {
            Ok(PathBuf::from(service.executable.candidates[0]))
        })
        .unwrap();
        for service in DOCUMENT_SERVICES {
            assert_eq!(
                fs::read_to_string(directory.path().join(format!("{}.service", service.name)))
                    .unwrap(),
                format!(
                    "[D-BUS Service]\nName={}\nExec={}\n",
                    service.name, service.executable.candidates[0]
                )
            );
        }
    }

    #[test]
    fn document_activation_names_the_selected_lib_helpers() {
        let directory = tempfile::tempdir().unwrap();
        let fixture = directory.path().join("host");
        fs::create_dir_all(fixture.join("usr/lib")).unwrap();
        for service in DOCUMENT_SERVICES {
            seeddesk_atomic_file::write(
                fixture.join(service.executable.candidates[1].trim_start_matches('/')),
                b"fixture",
            )
            .unwrap();
        }
        let services = directory.path().join("services");
        publish_with(&services, |service| {
            seeddesk_core::system_executables::first_verified_path(
                service.executable.candidates,
                |path| {
                    let installed = fixture.join(path.strip_prefix("/").unwrap());
                    Ok(installed.is_file().then(|| path.to_owned()))
                },
            )
        })
        .unwrap();
        for service in DOCUMENT_SERVICES {
            assert_eq!(
                fs::read_to_string(services.join(format!("{}.service", service.name))).unwrap(),
                format!(
                    "[D-BUS Service]\nName={}\nExec={}\n",
                    service.name, service.executable.candidates[1]
                )
            );
        }
    }

    #[test]
    fn a_failure_names_its_step_and_nothing_else() {
        let refused = Err::<(), _>(anyhow::anyhow!(
            "the message bus refused a call: org.freedesktop.portal.Error.InvalidArgument"
        ))
        .context(Step::AddFull)
        .context("add a document-store entry")
        // The worker adds its own context before the answer is composed, so
        // the step has to survive every layer the real path stacks on it.
        .context("mediate the approved file chooser selection")
        .unwrap_err();
        assert_eq!(failed_step(&refused), "add_full");
        assert_eq!(
            failed_step(&anyhow::anyhow!("something else went wrong")),
            "unknown"
        );
    }

    #[test]
    fn flatpak_identity_comes_only_from_the_application_section() {
        let info = "[Instance]\nname=wrong\n[Application]\nname=org.example.Editor\n";
        assert_eq!(
            flatpak_application_id(info).as_deref(),
            Some("org.example.Editor")
        );
        assert_eq!(
            flatpak_application_id("[Application]\nname=not/a/name\n"),
            None
        );
        assert_eq!(
            flatpak_application_id("[Application]\nname=org.example.One\nname=org.example.Two\n"),
            None,
            "ambiguous sandbox metadata never chooses an identity"
        );
    }

    #[test]
    fn a_sandboxed_launchs_caller_is_seen_through_its_recorded_sandbox() {
        use app_sandbox_launch::{SandboxLaunch, SandboxProcess};
        let own = SandboxProcess::observe(std::process::id()).unwrap();
        let launch = |process| SandboxLaunch {
            directory: PathBuf::from("/run/seeddesk/launches/1f-sandbox"),
            application_id: "org.seeddesk.app.repo.notes_0a1b2c".to_owned(),
            process,
        };
        let proxy = |application_id: &str| CallerAccess::Flatpak {
            pid: 4_000_000,
            start_ticks: 1,
            application_id: application_id.to_owned(),
        };
        // The launch's own application is read in its sandbox, never in the
        // proxy that carried the call.
        assert_eq!(
            caller_view_in(
                &proxy("org.seeddesk.app.repo.notes_0a1b2c"),
                Some(launch(Some(own)))
            )
            .unwrap(),
            own.pid
        );
        assert!(caller_view_in(&proxy("org.example.Other"), Some(launch(Some(own)))).is_err());
        assert!(caller_view_in(
            &proxy("org.seeddesk.app.repo.notes_0a1b2c"),
            Some(launch(None))
        )
        .is_err());
        let ended = SandboxProcess {
            start_ticks: own.start_ticks + 1,
            ..own
        };
        assert!(caller_view_in(
            &proxy("org.seeddesk.app.repo.notes_0a1b2c"),
            Some(launch(Some(ended)))
        )
        .is_err());
        // Any other launch's caller is read in its own root.
        assert_eq!(
            caller_view_in(&proxy("org.example.Editor"), None).unwrap(),
            4_000_000
        );
        let native = CallerAccess::Native {
            pid: 4_000_001,
            start_ticks: 1,
        };
        assert_eq!(
            caller_view_in(&native, Some(launch(Some(own)))).unwrap(),
            4_000_001
        );
    }

    #[test]
    fn file_uris_preserve_raw_unix_names() {
        let path = PathBuf::from(OsString::from_vec(b"/tmp/a b/\xff".to_vec()));
        assert_eq!(file_uri(&path), "file:///tmp/a%20b/%FF");
    }

    #[test]
    fn open_grants_are_read_only_and_save_grants_are_writable() {
        assert_eq!(document_permissions(false), ["read", "grant-permissions"]);
        assert_eq!(
            document_permissions(true),
            ["read", "write", "grant-permissions"]
        );
    }

    #[test]
    fn document_ids_and_paths_are_bounded() {
        assert!(valid_document_id("abc_123-Z"));
        assert!(!valid_document_id("../escape"));
        assert!(bounded_path(b"/home/person/file").is_ok());
        assert!(bounded_path(b"relative").is_err());
        assert!(bounded_path(b"/bad\0path").is_err());
        assert_eq!(
            byte_string(b"name").as_bytes(),
            Some(vec![b'n', b'a', b'm', b'e', 0]),
            "Documents ay path and basename arguments use the D-Bus bytestring convention"
        );
    }

    pub fn request(kind: FileChooserKind, folder: &Path) -> FileChooserRequest {
        FileChooserRequest {
            parent_window: String::new(),
            title: "Choose".to_owned(),
            accept_label: None,
            modal: true,
            kind,
            filters: Vec::new(),
            current_filter: None,
            choices: Vec::new(),
            current_folder: Some(folder.as_os_str().as_bytes().to_vec()),
            current_file: None,
            current_name: None,
        }
    }

    /// A caller that sees the host's files itself. Validation reads only the
    /// kind of caller, so no live process is needed.
    pub fn native() -> CallerAccess {
        CallerAccess::Native {
            pid: std::process::id(),
            start_ticks: 0,
        }
    }

    pub fn confined() -> CallerAccess {
        CallerAccess::Flatpak {
            pid: std::process::id(),
            start_ticks: 0,
            application_id: "org.example.Editor".to_owned(),
        }
    }

    pub fn selection(path: &Path, replace_existing: bool) -> FileChooserSelection {
        let path = path.as_os_str().as_bytes().to_vec();
        FileChooserSelection {
            paths: vec![path.clone()],
            choices: Vec::new(),
            current_filter: None,
            overwrite_approved: replace_existing.then_some(path).into_iter().collect(),
        }
    }

    #[test]
    fn multiple_open_results_keep_every_selected_path_in_order() {
        let directory = tempfile::tempdir().unwrap();
        let paths = (0..33)
            .map(|index| {
                let path = directory.path().join(format!("file-{index:02}"));
                seeddesk_atomic_file::write(&path, b"file").unwrap();
                path
            })
            .collect::<Vec<_>>();
        let mut request = request(
            FileChooserKind::OpenFile {
                multiple: true,
                directory: false,
            },
            directory.path(),
        );
        let mut selected = selection(&paths[0], false);
        for count in [31, 32, 33] {
            selected.paths = paths[..count]
                .iter()
                .map(|path| path.as_os_str().as_bytes().to_vec())
                .collect();
            assert_eq!(
                validated_paths(&request, &selected).unwrap(),
                paths[..count]
            );
        }
        request.kind = FileChooserKind::OpenFile {
            multiple: false,
            directory: false,
        };
        assert!(validated_paths(&request, &selected).is_err());
    }

    #[test]
    fn native_results_are_exact_file_uris_and_validate_selected_types() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join(OsStr::from_bytes(b"chosen \xff.txt"));
        seeddesk_atomic_file::write(&file, b"contents").unwrap();
        let access = classify_caller(std::process::id()).unwrap();
        let prepared = prepare_selection(
            None,
            &access,
            &request(
                FileChooserKind::OpenFile {
                    multiple: false,
                    directory: false,
                },
                directory.path(),
            ),
            &selection(&file, false),
        )
        .unwrap();
        assert_eq!(prepared.uris, [file_uri(&file)]);

        assert!(prepare_selection(
            None,
            &access,
            &request(
                FileChooserKind::OpenFile {
                    multiple: false,
                    directory: true,
                },
                directory.path(),
            ),
            &selection(&file, false),
        )
        .is_err());
    }

    #[test]
    fn save_results_require_overwrite_consent_and_never_follow_a_symlink() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let existing = directory.path().join("existing.txt");
        seeddesk_atomic_file::write(&existing, b"old").unwrap();
        let save = request(FileChooserKind::SaveFile, directory.path());
        assert!(validated_paths(&save, &selection(&existing, false)).is_err());
        assert!(validated_paths(&save, &selection(&existing, true)).is_ok());

        let link = directory.path().join("link.txt");
        symlink(&existing, &link).unwrap();
        assert!(validated_paths(&save, &selection(&link, true)).is_err());

        let fresh = directory.path().join("fresh.txt");
        assert!(validated_paths(&save, &selection(&fresh, false)).is_ok());
    }

    #[test]
    fn document_descriptors_preserve_the_selected_object_type() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("selected.txt");
        seeddesk_atomic_file::write(&file, b"selected").unwrap();

        assert!(open_path(directory.path(), true).is_ok());
        assert!(open_path(directory.path(), false).is_err());
        assert!(open_path(&file, false).is_ok());
        assert!(open_path(&file, true).is_err());
    }

    #[test]
    fn overwrite_consent_is_bound_to_each_exact_save_files_destination() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first.txt");
        let second = directory.path().join("second.txt");
        seeddesk_atomic_file::write(&first, b"first").unwrap();
        seeddesk_atomic_file::write(&second, b"second").unwrap();
        let request = request(
            FileChooserKind::SaveFiles {
                files: vec![b"first.txt".to_vec(), b"second.txt".to_vec()],
            },
            directory.path(),
        );
        let mut selection = FileChooserSelection {
            paths: vec![
                first.as_os_str().as_bytes().to_vec(),
                second.as_os_str().as_bytes().to_vec(),
            ],
            choices: Vec::new(),
            current_filter: None,
            overwrite_approved: vec![first.as_os_str().as_bytes().to_vec()],
        };
        assert!(validated_paths(&request, &selection).is_err());
        selection
            .overwrite_approved
            .push(second.as_os_str().as_bytes().to_vec());
        assert!(validated_paths(&request, &selection).is_ok());
    }

    fn linked_folder() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let directory =
            tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let real = directory.path().join("real");
        fs::create_dir(&real).unwrap();
        seeddesk_atomic_file::write(real.join("file.txt"), b"chosen").unwrap();
        let linked = directory.path().join("linked");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        (directory, real, linked)
    }

    fn open_file_request(folder: &Path) -> FileChooserRequest {
        request(
            FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            folder,
        )
    }

    #[test]
    fn a_confined_callers_open_through_a_linked_folder_is_refused_and_a_native_caller_follows_it() {
        let (directory, real, linked) = linked_folder();
        let open = open_file_request(directory.path());
        let open_folder = request(
            FileChooserKind::OpenFile {
                multiple: false,
                directory: true,
            },
            directory.path(),
        );
        for access in [OpenAccess::ReadOnly, OpenAccess::Editable] {
            assert!(validated_selection(
                &confined(),
                &open,
                &selection(&linked.join("file.txt"), false),
                access
            )
            .is_err());
            let direct = validated_selection(
                &confined(),
                &open,
                &selection(&real.join("file.txt"), false),
                access,
            )
            .unwrap();
            assert_eq!(direct.paths, [real.join("file.txt")]);
            assert_eq!(direct.opened.len(), 1);
        }
        assert!(validated_selection(
            &confined(),
            &open_folder,
            &selection(&linked, false),
            OpenAccess::ReadOnly
        )
        .is_err());
        assert!(validated_selection(
            &confined(),
            &open_folder,
            &selection(&real, false),
            OpenAccess::ReadOnly
        )
        .is_ok());
        let native = validated_selection(
            &native(),
            &open,
            &selection(&linked.join("file.txt"), false),
            OpenAccess::ReadOnly,
        )
        .unwrap();
        assert_eq!(
            native.paths,
            [real.canonicalize().unwrap().join("file.txt")]
        );
    }

    #[test]
    fn a_confined_callers_save_into_a_linked_folder_is_refused_and_a_native_caller_follows_it() {
        let (directory, real, linked) = linked_folder();
        let save = request(FileChooserKind::SaveFile, directory.path());
        let fresh = |folder: &Path| selection(&folder.join("fresh.txt"), false);
        assert!(
            validated_selection(&confined(), &save, &fresh(&linked), OpenAccess::ReadOnly).is_err()
        );
        let direct =
            validated_selection(&confined(), &save, &fresh(&real), OpenAccess::ReadOnly).unwrap();
        assert_eq!(direct.paths, [real.join("fresh.txt")]);
        assert_eq!(direct.save_folders.len(), 1);
        assert!(
            validated_selection(&native(), &save, &fresh(&linked), OpenAccess::ReadOnly).is_ok()
        );
        // The target's own name: replacing needs approval, and a link is
        // never a save target for either caller.
        let existing = real.join("file.txt");
        let link = real.join("link.txt");
        std::os::unix::fs::symlink(&existing, &link).unwrap();
        for caller in [confined(), native()] {
            assert!(validated_selection(
                &caller,
                &save,
                &selection(&existing, false),
                OpenAccess::ReadOnly
            )
            .is_err());
            assert!(validated_selection(
                &caller,
                &save,
                &selection(&existing, true),
                OpenAccess::ReadOnly
            )
            .is_ok());
            assert!(validated_selection(
                &caller,
                &save,
                &selection(&link, true),
                OpenAccess::ReadOnly
            )
            .is_err());
            assert!(validated_selection(
                &caller,
                &save,
                &selection(&real, true),
                OpenAccess::ReadOnly
            )
            .is_err());
        }
    }

    #[test]
    fn a_confined_save_grants_the_folder_opened_at_validation() {
        use std::os::unix::fs::MetadataExt;
        let (directory, real, _) = linked_folder();
        let save = request(FileChooserKind::SaveFile, directory.path());
        let mut validated = validated_selection(
            &confined(),
            &save,
            &selection(&real.join("fresh.txt"), false),
            OpenAccess::ReadOnly,
        )
        .unwrap();
        let folder = validated.save_folders.pop().unwrap();
        let moved = directory.path().join("moved");
        fs::rename(&real, &moved).unwrap();
        fs::create_dir(&real).unwrap();
        let message = add_named_full_message(
            folder,
            b"fresh.txt",
            DOCUMENT_FLAG_REUSE_EXISTING,
            "org.example.Editor",
            document_permissions(true),
        )
        .unwrap();
        assert_eq!(message.unix_fd_count(), 1);
        let carried = fs::File::from(message.unix_fd(0).unwrap())
            .metadata()
            .unwrap();
        let validated_folder = fs::metadata(&moved).unwrap();
        let replacement = fs::metadata(&real).unwrap();
        assert_eq!(
            (carried.dev(), carried.ino()),
            (validated_folder.dev(), validated_folder.ino())
        );
        assert_ne!(carried.ino(), replacement.ino());
    }
}
