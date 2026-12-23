//! Shared remote places, native listings, and single-file pulls. Connected writable shares act as
//! ordinary folders except file-content writes go through the session owner's native write.

use crate::explorer_locale as ui;
use crate::gvfs_protocol as wire;
use crate::removable_devices_protocol::{self as removable, TransferDevice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub mount: wire::Mount,
    pub root: PathBuf,
}

/// Where the logical address of a mount without a readable path begins.
const ADDRESS: &str = "remote://";

/// A logical address with `.` and `..` taken by their words, never above the
/// mount it names, or `None` for an ordinary path.
pub(crate) fn resolve_address(path: &Path) -> Option<PathBuf> {
    /// The service, the mount and its epoch.
    const MOUNT: usize = 3;
    let rest = path.to_str()?.strip_prefix(ADDRESS)?;
    let mut kept: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => kept.truncate(kept.len().saturating_sub(1).max(MOUNT.min(kept.len()))),
            part => kept.push(part),
        }
    }
    Some(PathBuf::from(format!("{ADDRESS}{}", kept.join("/"))))
}

impl Place {
    pub fn of(mount: &wire::Mount) -> Self {
        // A backend without an ordinary readable path still has a logical
        // native object namespace. This address is never handed to an app as
        // a file, and is never used for a filesystem mutation.
        let root = mount.actual_root.clone().unwrap_or_else(|| {
            PathBuf::from(format!(
                "{ADDRESS}{}/{}/{}",
                mount.handle.service, mount.handle.id, mount.handle.epoch
            ))
        });
        Self {
            mount: mount.clone(),
            root,
        }
    }

    pub fn object(&self, path: &Path) -> Option<wire::ObjectRef> {
        object_below(&self.root, &self.mount.handle, path)
    }

    pub fn readable_path(&self) -> bool {
        self.mount.actual_root.is_some()
            && self.mount.capabilities.read_only_projection
            && self.mount.capabilities.stream_read == Some(true)
            && self.mount.transport != wire::Transport::Gphoto
    }
}

pub use seeddesk_app_services::share_paths::object_below;

fn projected_below(root: &Path, path: &Path) -> bool {
    fn lexical(path: &Path) -> PathBuf {
        let mut clean = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir if clean.file_name().is_some() => {
                    clean.pop();
                }
                Component::ParentDir if clean.has_root() => {}
                component => clean.push(component.as_os_str()),
            }
        }
        clean
    }
    lexical(path).starts_with(lexical(root))
}

pub use seeddesk_app_services::share_paths::changeable_roots;

/// One immutable source for the complete historical projection predicate.
/// Capturing it does not copy roots; adding a new root or changing which
/// shares are writable retires old proofs.
#[derive(Clone, Debug, Default)]
pub(crate) struct FileRequestPolicy {
    roots: Arc<BTreeSet<PathBuf>>,
    /// Current writable shares inside the fenced roots: ordinary folders while
    /// they stay connected, fenced again once they are gone.
    changeable: Arc<BTreeMap<PathBuf, wire::MountHandle>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileRequestRefusal {
    ReadOnly,
    ImportFile,
    ImportSingle,
}

impl FileRequestPolicy {
    fn observe(&mut self, snapshot: &wire::Snapshot) {
        for root in snapshot
            .mounts
            .iter()
            .map(|mount| Place::of(mount).root)
            .chain(
                snapshot
                    .bridge
                    .iter()
                    .map(|bridge| bridge.actual_root.clone()),
            )
        {
            if !self.roots.contains(&root) {
                Arc::make_mut(&mut self.roots).insert(root);
            }
        }
        let changeable = changeable_roots(snapshot);
        if *self.changeable != changeable {
            self.changeable = Arc::new(changeable);
        }
    }

    pub(crate) fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.roots, &other.roots) && Arc::ptr_eq(&self.changeable, &other.changeable)
    }

    pub(crate) fn changeable_object(&self, path: &Path) -> Option<wire::ObjectRef> {
        let (root, mount) = self
            .changeable
            .iter()
            .find(|(root, _)| projected_below(root, path))?;
        object_below(root, mount, path)
    }

    pub(crate) fn empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub(crate) fn projected(&self, path: &Path) -> bool {
        path.to_str().is_some_and(|p| p.starts_with(ADDRESS))
            || (self.roots.iter().any(|root| projected_below(root, path))
                && !self
                    .changeable
                    .keys()
                    .any(|root| projected_below(root, path)))
    }

    pub(crate) fn refusal(&self, request: &crate::app::Request) -> Option<FileRequestRefusal> {
        use crate::app::Request;
        use FileRequestRefusal::{ImportFile, ImportSingle, ReadOnly};
        let (from, into, moving, single) = match request {
            Request::Copy { from, into } => (std::slice::from_ref(from), into, false, true),
            Request::Move { from, into } => (std::slice::from_ref(from), into, true, true),
            Request::CopyMany { from, into } => (from.as_slice(), into, false, false),
            Request::MoveMany { from, into } => (from.as_slice(), into, true, false),
            // Moving to Trash changes where every source is.
            Request::DeleteMany { paths } => {
                return paths
                    .iter()
                    .any(|path| self.projected(path))
                    .then_some(ReadOnly);
            }
            _ => return None,
        };
        if self.projected(into) {
            return Some(ReadOnly);
        }
        from.iter()
            .any(|path| self.projected(path))
            .then_some(if moving {
                ReadOnly
            } else if single {
                ImportFile
            } else {
                ImportSingle
            })
    }
}

/// Historical projection roots fence POSIX copy even after unplug or owner loss.
#[derive(Clone, Debug, Default)]
pub(crate) struct CopyFence {
    roots: FileRequestPolicy,
}
impl CopyFence {
    pub(crate) fn observe(&mut self, snapshot: &wire::Snapshot) {
        if removable::validate_transfer_snapshot(snapshot).is_err() {
            return;
        }
        self.roots.observe(snapshot);
    }
    pub(crate) fn projected(&self, path: &Path) -> bool {
        self.roots.projected(path)
    }
    pub(crate) fn changeable_destination(&self, into: &Path) -> Option<wire::ObjectRef> {
        self.roots.changeable_object(into)
    }
    pub(crate) fn rejects(&self, request: &crate::app::Request) -> bool {
        match request {
            crate::app::Request::Copy { from, .. } => self.projected(from),
            crate::app::Request::CopyMany { from, .. } => {
                from.iter().any(|path| self.projected(path))
            }
            crate::app::Request::CrossVolumeMove { from, into } => {
                self.projected(into) || from.iter().any(|path| self.projected(path))
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AcceptedWatch {
    pub service: String,
    pub revision: u64,
    pub readiness: wire::Readiness,
    pub discovery: wire::Completeness,
}

/// What a phone or camera row says about its device, in the window's own
/// language for what SeedDesk itself says; the device service's reasons are
/// shown as it gave them.
pub fn transfer_status(device: &TransferDevice) -> &str {
    match &device.state {
        removable::TransferState::Connecting => ui::text("Connecting…"),
        removable::TransferState::Ready if device.can_open() => {
            ui::text("Connected · open to browse and change files")
        }
        removable::TransferState::Ready => ui::text("Import selected files to a local folder"),
        removable::TransferState::NotOffering { hint } if hint == removable::UNLOCK_HINT => {
            ui::text(removable::UNLOCK_HINT)
        }
        _ => device.status(),
    }
}

#[derive(Debug, Default)]
pub struct State {
    pub snapshot: Option<wire::Snapshot>,
    pub failure: Option<wire::Failure>,
    pub current: bool,
    pub rows: Vec<TransferDevice>,
    stable: crate::stable_list::StableList<Vec<TransferDevice>>,
    ids: BTreeMap<(wire::DeviceHandle, Option<wire::MountHandle>), u64>,
    roots: FileRequestPolicy,
    watch_receipt: Option<String>,
    pub(crate) watch_serial: u64,
    pub(crate) accepted_watch: Option<AcceptedWatch>,
    pub import_mode: Option<wire::MountHandle>,
    pub last_import: Option<wire::Import>,
    pub(crate) import_request: Option<(wire::ObjectRef, PathBuf)>,
}

impl State {
    pub fn press(&mut self) {
        self.stable.press(());
    }
    pub fn release(&mut self) {
        self.stable.release();
    }
    pub fn observe(&mut self, model: &removable::Snapshot, from_watch: bool) -> bool {
        let old = self.snapshot.clone();
        let old_failure = self.failure.clone();
        let old_current = self.current;
        let old_receipt = self.watch_receipt.clone();
        let failure = model.gvfs_failure.clone();
        if let Some(snapshot) = model.gvfs.as_ref() {
            if removable::validate_transfer_snapshot(snapshot).is_err() {
                self.unavailable();
                return true;
            }
            if (!from_watch && self.snapshot.is_none())
                || self.snapshot.as_ref().is_some_and(|held| {
                    (held.service != snapshot.service && !from_watch)
                        || (held.service == snapshot.service && held.revision > snapshot.revision)
                        || (held.service == snapshot.service
                            && held.revision == snapshot.revision
                            && held != snapshot)
                })
            {
                return false;
            }
            self.snapshot = Some(snapshot.clone());
            self.failure = failure;
            self.current =
                self.failure.is_none() && matches!(snapshot.readiness, wire::Readiness::Ready);
            if from_watch {
                self.watch_serial = self
                    .watch_serial
                    .checked_add(1)
                    .expect("remote Watch serial exhausted");
                self.accepted_watch = self.failure.is_none().then(|| AcceptedWatch {
                    service: snapshot.service.clone(),
                    revision: snapshot.revision,
                    readiness: snapshot.readiness.clone(),
                    discovery: snapshot.discovery.clone(),
                });
                self.watch_receipt = self.current.then(|| {
                    serde_json::json!({
                        "registered": true,
                        "service": snapshot.service,
                        "revision": snapshot.revision,
                        "discovery": snapshot.discovery,
                    })
                    .to_string()
                });
            }
            self.roots.observe(snapshot);
            let mut rows =
                removable::transfer_rows(snapshot, &model.service, self.failure.as_ref());
            rows.sort_by(|a, b| a.native.handle.cmp(&b.native.handle));
            let mut counts = BTreeMap::new();
            for row in &rows {
                *counts.entry(Self::row_key(row)).or_insert(0_u32) += 1;
            }
            self.ids.retain(|key, _| counts.get(key) == Some(&1));
            static NEXT: AtomicU64 = AtomicU64::new(1);
            for (key, count) in counts {
                if count == 1 && key.0.validate().is_ok() {
                    self.ids.entry(key).or_insert_with(|| {
                        crate::app::next_checked_id(&NEXT, "remote row identity exhausted")
                    });
                }
            }
            if let Some(rows) = self.stable.offer(rows) {
                self.rows = rows;
            }
        } else {
            self.failure = failure;
            self.unavailable();
        }
        old != self.snapshot
            || old_failure != self.failure
            || old_current != self.current
            || old_receipt != self.watch_receipt
    }

    pub fn settle(&mut self, over: bool) -> bool {
        if let Some(rows) = self.stable.pointer(over) {
            self.rows = rows;
            true
        } else {
            false
        }
    }

    pub fn unavailable(&mut self) {
        self.current = false;
        self.watch_receipt = None;
        self.accepted_watch = None;
    }

    pub fn observer_value(&self) -> seeddesk_app_ui::inventory::Value {
        seeddesk_app_ui::inventory::Value::resource(
            "transfer.observer",
            self.watch_receipt
                .as_deref()
                .filter(|_| self.current)
                .unwrap_or(""),
            self.snapshot.as_ref().map_or("", |s| s.service.as_str()),
        )
    }

    fn row_key(row: &TransferDevice) -> (wire::DeviceHandle, Option<wire::MountHandle>) {
        (
            row.native.handle.clone(),
            row.mount.as_ref().map(|mount| mount.handle.clone()),
        )
    }
    pub fn row_id(&self, index: usize) -> Option<u64> {
        self.ids.get(&Self::row_key(self.rows.get(index)?)).copied()
    }

    pub fn live(&self, index: usize) -> Option<TransferDevice> {
        if !self.current {
            return None;
        }
        let shown = self.rows.get(index)?;
        let snapshot = self.snapshot.as_ref()?;
        removable::transfer_rows(snapshot, &shown.attachment.service, None)
            .into_iter()
            .find(|row| {
                Self::row_key(row) == Self::row_key(shown)
                    && self.ids.contains_key(&Self::row_key(row))
                    && row.primary_label() == shown.primary_label()
            })
    }

    pub fn note(&self) -> &str {
        if let Some(failure) = &self.failure {
            return &failure.message;
        }
        match self.snapshot.as_ref() {
            None => ui::text("Waiting for the phone and camera service…"),
            Some(wire::Snapshot {
                readiness: wire::Readiness::Failed { failure },
                ..
            }) => &failure.message,
            Some(_) if !self.current => ui::text("The phone and camera service is unavailable."),
            Some(snapshot) => match &snapshot.readiness {
                wire::Readiness::Starting => ui::text("Starting the phone and camera service…"),
                wire::Readiness::Failed { failure } => &failure.message,
                wire::Readiness::Ready => match &snapshot.discovery {
                    wire::Completeness::Complete
                        if self
                            .rows
                            .iter()
                            .any(|row| row.protocol == removable::TransferProtocol::Ptp) =>
                    {
                        ui::text("Cameras: import selected files to a local folder")
                    }
                    wire::Completeness::Complete if !self.rows.is_empty() => {
                        ui::text("Open a phone to browse and change its files")
                    }
                    wire::Completeness::Complete => ui::text("No phones or cameras connected"),
                    wire::Completeness::Partial { .. } => {
                        ui::text("Some devices could not be listed.")
                    }
                    wire::Completeness::Failed { failure } => &failure.message,
                },
            },
        }
    }

    pub fn status_text(&self) -> String {
        let Some(status) = &self.last_import else {
            return self.note().into();
        };
        // Paths and the service's own reasons are inserted whole; past what
        // a sentence holds they stand on their own line under it.
        let with = |key: &str, name: &str, value: String| {
            ui::format_or_detail(key, &[(name, &value)], "Import", value.clone())
        };
        if self.import_request.is_none()
            && matches!(
                status.state,
                wire::ImportState::Running
                    | wire::ImportState::Cancelling
                    | wire::ImportState::Finishing
            )
        {
            return with(
                "Import outcome unconfirmed · check {path}",
                "path",
                status.partial.display().to_string(),
            );
        }
        match &status.state {
            wire::ImportState::Running => ui::format(
                "Importing · {size} copied",
                &[("size", &crate::files::format_size(status.bytes))],
            ),
            wire::ImportState::Cancelling => {
                ui::text("Cancelling import · keeping partial output").into()
            }
            wire::ImportState::Finishing => {
                ui::text("Finishing import · publishing local file").into()
            }
            wire::ImportState::Complete if status.published => with(
                "Imported {name} locally",
                "name",
                status
                    .destination
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            ),
            wire::ImportState::Complete => {
                ui::text("Import completion could not be confirmed").into()
            }
            wire::ImportState::Cancelled => with(
                "Cancelled · partial file: {path}",
                "path",
                status.partial.display().to_string(),
            ),
            wire::ImportState::Failed { failure } => {
                with("Import failed: {reason}", "reason", failure.message.clone())
            }
        }
    }

    pub fn place(&self, path: &Path) -> Option<Place> {
        self.place_for(path, None)
    }

    pub fn place_for(&self, path: &Path, selected: Option<&wire::MountHandle>) -> Option<Place> {
        if !self.current {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        let mut candidates = snapshot
            .mounts
            .iter()
            .filter(|m| {
                selected.is_none_or(|handle| &m.handle == handle)
                    && m.device.as_ref().is_none_or(|handle| {
                        snapshot
                            .devices
                            .iter()
                            .any(|device| &device.handle == handle && device.failure.is_none())
                    })
                    && m.handle.service == snapshot.service
                    && matches!(m.readiness, wire::Readiness::Ready)
            })
            .map(Place::of)
            .filter(|place| place.object(path).is_some())
            .collect::<Vec<_>>();
        candidates.sort_by_key(|place| std::cmp::Reverse(place.root.components().count()));
        let first = candidates.first()?;
        if candidates
            .get(1)
            .is_some_and(|second| second.root == first.root)
        {
            return None;
        }
        Some(first.clone())
    }

    pub fn projected(&self, path: &Path) -> bool {
        self.roots.projected(path)
    }

    pub(crate) fn file_request_policy(&self) -> FileRequestPolicy {
        self.roots.clone()
    }

    pub fn chooser_path(&self, path: &Path) -> bool {
        if !self.projected(path) {
            return true;
        }
        self.place(path).is_some_and(|place| place.readable_path())
    }
}

pub fn completeness_name(value: &wire::Completeness) -> &'static str {
    match value {
        wire::Completeness::Complete => "complete",
        wire::Completeness::Partial { .. } => "partial",
        wire::Completeness::Failed { .. } => "failed",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Open,
    Import,
    Disconnect(wire::MountHandle),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    pub(crate) identity: u64,
    pub(crate) device: wire::DeviceHandle,
    pub(crate) intent: Intent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completed {
    pub snapshot: wire::Snapshot,
    pub root: Option<PathBuf>,
    pub mount: Option<wire::MountHandle>,
    pub failure: Option<wire::Failure>,
}

/// This return is a native terminal result, never a first asynchronous ack.
pub fn operate(operation: &Operation) -> Result<Completed, String> {
    operate_with(
        operation,
        |request| wire::call(request, &wire::FRAME_CLOCK),
        pause_status,
    )
}

fn operate_with(
    operation: &Operation,
    mut call: impl FnMut(&wire::Request) -> Result<wire::Reply, String>,
    mut wait: impl FnMut(),
) -> Result<Completed, String> {
    let request = match &operation.intent {
        Intent::Disconnect(mount) => wire::Request::Unmount {
            mount: mount.clone(),
        },
        _ => wire::Request::Mount {
            device: operation.device.clone(),
        },
    };
    let mut reply = call(&request)?;
    let mount = reply.mount.clone();
    loop {
        if let Some(failure) = reply.failure.take() {
            return Ok(Completed {
                snapshot: reply.snapshot,
                root: None,
                mount,
                failure: Some(failure),
            });
        }
        removable::validate_transfer_snapshot(&reply.snapshot)?;
        if reply.snapshot.service != operation.device.service {
            return Err(ui::text("That device connection changed. Choose it again.").into());
        }
        match &operation.intent {
            Intent::Disconnect(handle) => {
                if let Some(mount) = reply.snapshot.mounts.iter().find(|m| &m.handle == handle) {
                    if let wire::Readiness::Failed { failure } = &mount.readiness {
                        return Ok(Completed {
                            failure: Some(failure.clone()),
                            snapshot: reply.snapshot,
                            root: None,
                            mount: Some(handle.clone()),
                        });
                    }
                } else {
                    return Ok(Completed {
                        snapshot: reply.snapshot,
                        root: None,
                        mount: Some(handle.clone()),
                        failure: None,
                    });
                }
            }
            _ => {
                let handle = mount
                    .as_ref()
                    .ok_or(ui::text("The device did not return its connection."))?;
                let current = reply
                    .snapshot
                    .mounts
                    .iter()
                    .find(|m| &m.handle == handle)
                    .ok_or(ui::text(
                        "That device disconnected before it could be opened.",
                    ))?;
                if current.device.as_ref() != Some(&operation.device) {
                    return Err(ui::text(
                        "The device connection changed before it finished connecting.",
                    )
                    .into());
                }
                match &current.readiness {
                    wire::Readiness::Ready => {
                        let place = Place::of(current);
                        let allowed = match operation.intent {
                            Intent::Open => place.readable_path(),
                            Intent::Import => {
                                current.capabilities.native_list && current.capabilities.native_pull
                            }
                            _ => false,
                        };
                        if !allowed {
                            return Err(ui::text("This device does not offer that way of reading files. Import supported files to a local folder.").into());
                        }
                        return Ok(Completed {
                            root: Some(place.root),
                            snapshot: reply.snapshot,
                            mount,
                            failure: None,
                        });
                    }
                    wire::Readiness::Failed { failure } => {
                        return Ok(Completed {
                            failure: Some(failure.clone()),
                            snapshot: reply.snapshot,
                            root: None,
                            mount,
                        })
                    }
                    wire::Readiness::Starting => {
                        if current.challenge.is_some() {
                            return Err(ui::text("The device needs permission. Unlock it and allow file transfer, then try again.").into());
                        }
                    }
                }
            }
        }
        wait();
        reply = call(&wire::Request::Snapshot)?;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Discovery {
    Replied(wire::Snapshot),
    Restarting,
}

/// Explicit recovery may hand off to a new supervised service incarnation.
/// Only the application's Watch receiver can confirm that recovery is ready.
pub fn discover(service: &str) -> Result<Discovery, String> {
    discover_with(service, |request| wire::call(request, &wire::FRAME_CLOCK))
}
fn discover_with(
    service: &str,
    mut call: impl FnMut(&wire::Request) -> Result<wire::Reply, String>,
) -> Result<Discovery, String> {
    if !wire::valid_epoch(service) {
        return Err(ui::text("The source list has no current connection.").into());
    }
    let held = match call(&wire::Request::Snapshot) {
        Ok(reply) => reply,
        Err(_) => return Ok(Discovery::Restarting),
    };
    if held.snapshot.service != service {
        return Ok(Discovery::Restarting);
    }
    let restarting = matches!(held.snapshot.readiness, wire::Readiness::Failed { .. });
    let reply = match call(&wire::Request::Discover) {
        Ok(reply) => reply,
        Err(_) => return Ok(Discovery::Restarting),
    };
    if restarting {
        return Ok(Discovery::Restarting);
    }
    if let Some(failure) = reply.failure {
        return Err(failure.message);
    }
    removable::validate_transfer_snapshot(&reply.snapshot)?;
    if reply.snapshot.service != service {
        return Ok(Discovery::Restarting);
    }
    Ok(Discovery::Replied(reply.snapshot))
}

fn pause_status() {
    #[allow(clippy::disallowed_methods)]
    // sleep: exempt the remote owner exposes bounded status requests, not a
    // subscription. Only the admitted worker waits; the UI keeps drawing.
    std::thread::sleep(std::time::Duration::from_millis(100));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<crate::files::Entry>,
    pub completeness: wire::Completeness,
}

/// The router may abandon an exact scan while its page request is blocked.
/// Ending the socket acts on every inherited descriptor copy.
#[derive(Default)]
pub struct ScanCustody {
    current: std::sync::Mutex<(u64, Option<std::sync::Arc<wire::Lease>>)>,
}
impl ScanCustody {
    pub fn select(&self, request: u64) {
        let old = {
            let mut current = self.current.lock().unwrap();
            current.0 = request;
            current.1.take()
        };
        if let Some(old) = old {
            old.end();
        }
    }
    pub fn hold(&self, request: u64, lease: std::sync::Arc<wire::Lease>) -> bool {
        let mut current = self.current.lock().unwrap();
        if current.0 != request || request == 0 {
            lease.end();
            return false;
        }
        if let Some(old) = current.1.replace(lease) {
            old.end();
        }
        true
    }
    pub fn release(&self, request: u64) {
        let old = {
            let mut current = self.current.lock().unwrap();
            if current.0 != request {
                return;
            }
            current.1.take()
        };
        if let Some(old) = old {
            old.end();
        }
    }
}
impl Drop for ScanCustody {
    fn drop(&mut self) {
        if let Some(lease) = self.current.get_mut().unwrap().1.take() {
            lease.end();
        }
    }
}

/// Follow one listing to its end through as many pages as the folder needs,
/// with the exact object identity on every page. A partial list never becomes
/// a complete folder.
pub fn list(
    path: &Path,
    object: &wire::ObjectRef,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Listing>, String> {
    let custody = ScanCustody::default();
    custody.select(1);
    list_owned(path, object, cancelled, 1, &custody)
}

pub fn list_owned(
    path: &Path,
    object: &wire::ObjectRef,
    cancelled: &dyn Fn() -> bool,
    request: u64,
    custody: &ScanCustody,
) -> Result<Option<Listing>, String> {
    object.validate()?;
    if cancelled() {
        return Ok(None);
    }
    wire::capabilities(&object.mount.service, &wire::FRAME_CLOCK)?;
    list_scoped(
        path,
        object,
        cancelled,
        request,
        custody,
        |request, peer| match peer {
            Some(peer) => wire::call_with_lease(request, peer, &wire::FRAME_CLOCK),
            None => wire::call(request, &wire::FRAME_CLOCK),
        },
    )
}

fn list_scoped(
    path: &Path,
    object: &wire::ObjectRef,
    cancelled: &dyn Fn() -> bool,
    request: u64,
    custody: &ScanCustody,
    mut call: impl FnMut(&wire::Request, Option<&std::os::fd::OwnedFd>) -> Result<wire::Reply, String>,
) -> Result<Option<Listing>, String> {
    if cancelled() {
        return Ok(None);
    }
    let (lease, peer) = wire::Lease::pair()?;
    let lease = std::sync::Arc::new(lease);
    if !custody.hold(request, std::sync::Arc::clone(&lease)) {
        return Ok(None);
    }
    struct Held<'a> {
        custody: &'a ScanCustody,
        request: u64,
        lease: std::sync::Arc<wire::Lease>,
    }
    impl Drop for Held<'_> {
        fn drop(&mut self) {
            self.lease.end();
            self.custody.release(self.request);
        }
    }
    let _held = Held {
        custody,
        request,
        lease,
    };
    let mut peer = Some(peer);
    list_with(path, object, cancelled, |request| {
        let wire::Request::Enumerate { object, cursor } = request else {
            unreachable!("the page loop only enumerates");
        };
        let request = wire::Request::EnumerateLeased {
            object: object.clone(),
            cursor: cursor.clone(),
        };
        if let Some(peer) = peer.take() {
            call(&request, Some(&peer))
        } else {
            call(&request, None)
        }
    })
}

fn list_with(
    path: &Path,
    object: &wire::ObjectRef,
    cancelled: &dyn Fn() -> bool,
    mut call: impl FnMut(&wire::Request) -> Result<wire::Reply, String>,
) -> Result<Option<Listing>, String> {
    object.validate()?;
    let mut cursor = None;
    let mut entries = Vec::new();
    let mut names = BTreeSet::new();
    let mut completeness = wire::Completeness::Complete;
    loop {
        if cancelled() {
            return Ok(None);
        }
        let reply = call(&wire::Request::Enumerate {
            object: object.clone(),
            cursor: cursor.clone(),
        })?;
        if let Some(failure) = reply.failure {
            return Err(failure.message);
        }
        let page = reply
            .enumeration
            .ok_or(ui::text("The device did not return a folder listing."))?;
        if page.object != *object || reply.snapshot.service != object.mount.service {
            return Err(
                ui::text("The folder connection changed while it was being listed.").into(),
            );
        }
        match (&completeness, &page.completeness) {
            (wire::Completeness::Failed { .. }, _) => {}
            (_, wire::Completeness::Failed { .. }) => completeness = page.completeness.clone(),
            (wire::Completeness::Complete, wire::Completeness::Partial { failure })
                if page.cursor.is_none() || failure.is_some() =>
            {
                completeness = page.completeness.clone()
            }
            _ => {}
        }
        for entry in page.entries {
            if entry.name.is_empty()
                || entry.name.contains('/')
                || wire::validate_relative(&entry.name).is_err()
                || !names.insert(entry.name.clone())
            {
                return Err(ui::text(
                    "The device returned an ambiguous file name. Refresh the folder to try again.",
                )
                .into());
            }
            entries.push(crate::files::Entry {
                path: path.join(&entry.name),
                name: entry.display_name,
                kind: match entry.kind {
                    wire::ObjectKind::File => crate::files::Kind::File,
                    wire::ObjectKind::Directory => crate::files::Kind::Directory,
                    wire::ObjectKind::Other => crate::files::Kind::Other,
                },
                link: false,
                size: entry.size.unwrap_or(0),
                total: None,
                modified: entry.modified,
                preview_revision: None,
                executable: false,
                facts: crate::files::Facts::Known,
            });
        }
        if let Some(next) = page.cursor {
            if next.offset as usize != entries.len()
                || next.offset == 0
                || next.handle.service != object.mount.service
                || next.handle.validate().is_err()
                || cursor.as_ref().is_some_and(|old: &wire::ListingCursor| {
                    old.handle != next.handle || old.offset >= next.offset
                })
            {
                return Err(ui::text("The device could not continue this folder listing.").into());
            }
            cursor = Some(next);
        } else {
            return Ok(Some(Listing {
                entries,
                completeness,
            }));
        }
    }
}

/// A caller-held directory capability, never a service-side path lookup.
pub fn destination_directory(path: &Path) -> Result<std::fs::File, String> {
    if !path.is_absolute() {
        return Err(ui::text("Choose a local folder by its full path.").into());
    }
    rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(|error| {
        ui::format(
            "Could not open the destination folder: {error}",
            &[("error", &error.to_string())],
        )
    })
}

pub fn pull(
    object: &wire::ObjectRef,
    destination: &Path,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(&wire::Import) -> bool,
) -> Result<wire::Import, String> {
    let parent = destination
        .parent()
        .ok_or(ui::text("Choose a local destination folder."))?;
    let directory = destination_directory(parent)?;
    let request = wire::Request::Import {
        object: object.clone(),
        destination: destination.to_path_buf(),
    };
    let mut reply = wire::call_with_directory(&request, &directory, &wire::FRAME_CLOCK)?;
    let mut handle = None;
    let mut cancel_sent = false;
    let mut last_was_cancel = false;
    loop {
        if let Some(failure) = reply.failure.take() {
            let publishing = reply.import.as_ref().is_some_and(|status| {
                status.source == *object
                    && status.destination == destination
                    && handle.as_ref() == Some(&status.handle)
                    && matches!(
                        status.state,
                        wire::ImportState::Finishing | wire::ImportState::Complete
                    )
            });
            if !(last_was_cancel && publishing && failure.kind == wire::FailureKind::Busy) {
                return Err(failure.message);
            }
        }
        let status = reply
            .import
            .take()
            .ok_or(ui::text("The device did not return the import's state."))?;
        if status.source != *object
            || status.destination != destination
            || status.handle.service != object.mount.service
            || handle.as_ref().is_some_and(|held| held != &status.handle)
        {
            return Err(ui::text("The import returned a different file or connection. Its completion could not be confirmed.").into());
        }
        status.handle.validate()?;
        handle = Some(status.handle.clone());
        let listening = progress(&status);
        if !matches!(
            status.state,
            wire::ImportState::Running
                | wire::ImportState::Cancelling
                | wire::ImportState::Finishing
        ) {
            return Ok(status);
        }
        let request = if (!listening || cancelled.load(Ordering::Relaxed))
            && !cancel_sent
            && matches!(status.state, wire::ImportState::Running)
        {
            cancel_sent = true;
            wire::Request::CancelImport {
                import: status.handle,
            }
        } else {
            wire::Request::ImportStatus {
                import: status.handle,
            }
        };
        last_was_cancel = matches!(request, wire::Request::CancelImport { .. });
        pause_status();
        reply = wire::call(&request, &wire::FRAME_CLOCK)?;
    }
}
