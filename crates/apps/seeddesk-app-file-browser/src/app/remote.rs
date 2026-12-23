//! Admission, model acceptance and read-only policy for native remote places.
use super::*;
use crate::gvfs_protocol as wire;
use crate::remote_places::{self, Intent, Operation};

impl App {
    fn refuse_remote(&mut self, message: &str) {
        self.stop_waiting();
        self.notice.say(Words::trouble(message));
    }

    pub(super) fn file_request_refused(&mut self, refusal: remote_places::FileRequestRefusal) {
        use remote_places::FileRequestRefusal;
        self.refuse_remote(match refusal {
            FileRequestRefusal::ReadOnly => ui::text("Files here cannot be changed. Import a file to a local folder before changing it."),
            FileRequestRefusal::ImportFile => ui::text("Use Import to copy an ordinary remote file to a local folder. A clipboard path cannot identify the current device connection."),
            FileRequestRefusal::ImportSingle => ui::text("Import one ordinary remote file at a time. Folders are not imported as a whole."),
        });
    }

    pub(crate) fn transfer_label(&self, index: usize) -> Option<&'static str> {
        let row = self.remote.rows.get(index)?;
        row.primary_label()
    }

    pub(crate) fn transfer_enabled(&self, target: Target) -> bool {
        if !self.worker_available || self.foreground_pending() || self.busy.is_some() {
            return false;
        }
        match target {
            Target::Transfer(index) => {
                self.remote.live(index).is_some() && self.transfer_label(index).is_some()
            }
            Target::TransferImport(index) => {
                self.remote.live(index).is_some_and(|row| row.can_import())
            }
            Target::TransferDisconnect(index) => self
                .remote
                .live(index)
                .is_some_and(|row| row.can_disconnect()),
            _ => false,
        }
    }
    pub(crate) fn retry_remote_discovery(&mut self) -> bool {
        if self.working() || !self.worker_available {
            return false;
        }
        let Some(snapshot) = &self.remote.snapshot else {
            return false;
        };
        if self.remote.current && matches!(snapshot.discovery, wire::Completeness::Complete) {
            return false;
        }
        let identity = next_foreground_identity();
        let service = snapshot.service.clone();
        let restart = matches!(snapshot.readiness, wire::Readiness::Failed { .. });
        let watch_serial = self.remote.watch_serial;
        let deadline = self.control_now() + std::time::Duration::from_secs(90);
        self.wait(ui::text("Refreshing phones and cameras…").into());
        self.pending_work = Some(PendingWork::RemoteDiscover {
            identity,
            service: service.clone(),
            watch_serial,
            restart,
            initiated: false,
            deadline,
        });
        self.foreground_work = Some((identity, WorkState::Pending));
        self.ask(Request::RemoteDiscover { identity, service });
        true
    }

    pub(crate) fn remote_discovered(
        &mut self,
        identity: u64,
        service: &str,
        result: Result<remote_places::Discovery, String>,
    ) -> bool {
        let Some(PendingWork::RemoteDiscover {
            identity: owned,
            service: held,
            initiated,
            ..
        }) = &mut self.pending_work
        else {
            return false;
        };
        if *owned != identity || held != service {
            return false;
        }
        if let Err(reason) = result {
            self.finish_remote_recovery(identity, Err(reason));
            return true;
        }
        *initiated = true;
        self.confirm_remote_recovery();
        true
    }

    fn settle_foreground_result<T>(
        &mut self,
        identity: u64,
        result: Result<T, String>,
    ) -> Option<T> {
        self.pending_work = None;
        self.stop_waiting();
        self.foreground_work = Some((
            identity,
            if result.is_ok() {
                WorkState::Succeeded
            } else {
                WorkState::Failed
            },
        ));
        match result {
            Ok(value) => Some(value),
            Err(reason) => {
                self.notice.say(Words::trouble(reason));
                None
            }
        }
    }

    fn finish_remote_recovery(&mut self, identity: u64, result: Result<(), String>) {
        if self.settle_foreground_result(identity, result).is_some() {
            self.notice.clear();
        }
    }

    pub(crate) fn confirm_remote_recovery(&mut self) -> bool {
        let Some(PendingWork::RemoteDiscover {
            identity,
            service,
            watch_serial,
            restart,
            initiated: true,
            ..
        }) = &self.pending_work
        else {
            return false;
        };
        let Some(watch) = &self.remote.accepted_watch else {
            return false;
        };
        if self.remote.watch_serial <= *watch_serial || (*restart && &watch.service == service) {
            return false;
        }
        let result = match (&watch.readiness, &watch.discovery) {
            (wire::Readiness::Starting, _) => return false,
            (wire::Readiness::Ready, wire::Completeness::Complete)
                if self.remote.current
                    && self.remote.snapshot.as_ref().is_some_and(|snapshot| {
                        snapshot.service == watch.service && snapshot.revision == watch.revision
                    }) =>
            {
                Ok(())
            }
            (wire::Readiness::Failed { failure }, _)
            | (_, wire::Completeness::Failed { failure })
            | (
                _,
                wire::Completeness::Partial {
                    failure: Some(failure),
                },
            ) => Err(failure.message.clone()),
            _ => return false,
        };
        let identity = *identity;
        self.finish_remote_recovery(identity, result);
        true
    }

    pub(crate) fn expire_remote_recovery(&mut self, now: std::time::Instant) -> bool {
        let Some(PendingWork::RemoteDiscover {
            identity, deadline, ..
        }) = &self.pending_work
        else {
            return false;
        };
        if now < *deadline {
            return false;
        }
        let identity = *identity;
        self.finish_remote_recovery(identity, Err(ui::text("The source service did not confirm recovery. Check its packages and use Refresh to try again.").into()));
        true
    }

    pub(crate) fn remote_action(&mut self, index: usize, intent: Intent) {
        if self.working() {
            return;
        }
        let Some(row) = self.remote.live(index) else {
            self.notice.say(Words::trouble(ui::text(
                "That device connection changed. Choose it again.",
            )));
            return;
        };
        let allowed = match &intent {
            Intent::Open => {
                row.can_open()
                    || (row.can_connect()
                        && matches!(row.primary_label(), Some("Connect" | "Retry")))
            }
            Intent::Import => {
                row.can_import() || (row.can_connect() && row.primary_label() == Some("Retry"))
            }
            Intent::Disconnect(mount) => {
                row.can_disconnect() && row.mount.as_ref().is_some_and(|m| &m.handle == mount)
            }
        };
        if !allowed {
            return;
        }
        if matches!(intent, Intent::Import)
            && row
                .mount
                .as_ref()
                .is_some_and(|mount| self.remote_browse.as_ref() == Some(&mount.handle))
        {
            if let Some(entry) = self
                .single_selection()
                .filter(|entry| entry.kind == files::Kind::File)
                .cloned()
            {
                self.begin_import(&entry);
                return;
            }
        }
        let identity = next_foreground_identity();
        let operation = Operation {
            identity,
            device: row.native.handle,
            intent,
        };
        self.wait(format!(
            "{} {}…",
            if matches!(operation.intent, Intent::Disconnect(_)) {
                "Disconnecting"
            } else {
                "Connecting"
            },
            row.title
        ));
        self.pending_work = Some(PendingWork::Remote(operation.clone()));
        self.work_began_in = Some((self.directory.clone(), self.searching()));
        self.foreground_work = Some((identity, WorkState::Pending));
        self.ask(Request::RemoteOperation(operation));
    }

    pub(crate) fn remote_primary(&mut self, index: usize) {
        if self.transfer_label(index).is_none() {
            return;
        }
        let Some(row) = self.remote.live(index) else {
            return;
        };
        let intent = if row.primary_label() == Some("Import")
            || (row.protocol == dev::TransferProtocol::Ptp && row.primary_label() == Some("Retry"))
        {
            Intent::Import
        } else {
            Intent::Open
        };
        self.remote_action(index, intent);
    }

    pub(crate) fn remote_disconnect(&mut self, index: usize) {
        if let Some(mount) = self.remote.live(index).and_then(|row| row.mount) {
            self.remote_action(index, Intent::Disconnect(mount.handle));
        }
    }

    pub(crate) fn remote_completed(
        &mut self,
        identity: u64,
        result: Result<remote_places::Completed, String>,
    ) -> bool {
        let Some(PendingWork::Remote(operation)) = &self.pending_work else {
            return false;
        };
        if operation.identity != identity {
            return false;
        }
        let operation = operation.clone();
        let result = result.and_then(|done| {
            if !self.remote.current
                || done.snapshot.service != operation.device.service
                || self.remote.snapshot.as_ref().is_none_or(|held| {
                    held.service != operation.device.service
                        || !held
                            .devices
                            .iter()
                            .any(|device| device.handle == operation.device)
                })
            {
                return Err(ui::text(
                    "The device connection changed before completion. Choose it again.",
                )
                .into());
            }
            if let Some(failure) = &done.failure {
                return Err(failure.message.clone());
            }
            match &operation.intent {
                Intent::Disconnect(handle)
                    if done
                        .snapshot
                        .mounts
                        .iter()
                        .any(|mount| &mount.handle == handle) =>
                {
                    Err(ui::text(
                        "The device is still connected. Its disconnection could not be confirmed.",
                    )
                    .into())
                }
                Intent::Disconnect(_) => Ok(done),
                _ => {
                    let mount = done.snapshot.mounts.iter().find(|m| {
                        Some(&m.handle) == done.mount.as_ref()
                            && m.device.as_ref() == Some(&operation.device)
                            && matches!(m.readiness, wire::Readiness::Ready)
                    });
                    let Some(mount) = mount else {
                        return Err(ui::text("The device did not finish connecting.").into());
                    };
                    let place = remote_places::Place::of(mount);
                    let allowed = match operation.intent {
                        Intent::Open => place.readable_path(),
                        Intent::Import => {
                            mount.capabilities.native_list && mount.capabilities.native_pull
                        }
                        _ => false,
                    };
                    if !allowed || done.root.as_ref() != Some(&place.root) {
                        return Err(ui::text(
                            "The device did not provide the requested way to read its files.",
                        )
                        .into());
                    }
                    Ok(done)
                }
            }
        });
        let result = result.and_then(|done| {
            if let Some(model) = &self.removable {
                let mut model = model.clone(); model.gvfs = Some(done.snapshot.clone()); model.gvfs_failure = None;
                self.remote.observe(&model, false);
            }
            if let Some(root) = &done.root {
                let mount = done.mount.as_ref().ok_or(ui::text("The device did not identify its connected folder."))?;
                if self.remote.place_for(root, Some(mount)).is_none() {
                    return Err(ui::text("That folder connection changed before it could be opened.").into());
                }
            } else if let Intent::Disconnect(handle) = &operation.intent {
                if self.remote.snapshot.as_ref().is_some_and(|snapshot| snapshot.mounts.iter().any(|mount| &mount.handle == handle)) {
                    return Err(ui::text("The current device list still shows that connection. Its retirement was not confirmed.").into());
                }
            }
            Ok(done)
        });
        if let Some(done) = self.settle_foreground_result(identity, result) {
            if let Some(root) = done.root {
                // Somebody who went elsewhere while it connected stays
                // there; the place is in the sidebar to open.
                if self.still_where_work_began() {
                    self.remote.import_mode = matches!(operation.intent, Intent::Import)
                        .then_some(done.mount.clone())
                        .flatten();
                    self.remote_browse = done.mount.clone();
                    self.go(&root);
                }
            } else {
                self.note_vanished_mounts();
            }
        }
        true
    }

    pub(crate) fn remote_listed(
        &mut self,
        request: u64,
        path: PathBuf,
        object: wire::ObjectRef,
        listing: Result<remote_places::Listing, String>,
    ) -> bool {
        if self
            .remote_place(&path)
            .and_then(|place| place.object(&path))
            .as_ref()
            != Some(&object)
        {
            self.directory_listed(
                request,
                path,
                Err(ui::text(
                    "That folder connection changed. Open it again from the current list.",
                )
                .into()),
            );
            return true;
        }
        match listing {
            Err(reason) => self.directory_listed(request, path, Err(reason)),
            Ok(listing) => {
                let main = self.pending_listing_request == Some(request) && self.directory == path;
                let complete = matches!(listing.completeness, wire::Completeness::Complete);
                if !main && !complete {
                    self.directory_listed(request, path, Err(ui::text("This remote folder was not completely listed. Refresh it to try again.").into()));
                    return true;
                }
                self.directory_listed(request, path, Ok(listing.entries));
                if main && !complete {
                    self.listing_succeeded = false;
                    self.notice.say(Words::trouble(match listing.completeness {
                        wire::Completeness::Partial { failure: Some(failure) } | wire::Completeness::Failed { failure } => ui::format_or_detail("remote.partial", &[("reason", &failure.message)], "Only part of this folder was listed. Import individual files; this is not a complete folder.", failure.message.clone()),
                        _ => ui::text("Only part of this folder was listed. Import individual files; this is not a complete folder.").into(),
                    }));
                }
            }
        }
        true
    }

    pub(crate) fn begin_import(&mut self, entry: &Entry) {
        if self.working() {
            return;
        }
        if self.reading_directory() || self.showing_remembered() {
            self.notice.say(Words::quiet(ui::text(
                "Wait for the current device folder to finish listing before choosing a file.",
            )));
            return;
        }
        let source = self
            .remote_place(&entry.path)
            .filter(|p| p.mount.capabilities.native_pull)
            .filter(|p| self.remote_browse.as_ref() == Some(&p.mount.handle))
            .and_then(|p| p.object(&entry.path));
        if entry.kind != files::Kind::File || entry.link || source.is_none() {
            self.notice.say(Words::trouble(ui::text(
                "Choose one ordinary file to import. Folders are not imported as a whole.",
            )));
            return;
        }
        let name = entry
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();
        if wire::validate_relative(&name).is_err() || name.is_empty() {
            return;
        }
        let field = Field::new(self.home.display().to_string());
        self.dialog = Some(Dialog::new(DialogKind::ImportDestination { source: source.unwrap(), name: name.clone() },
            ui::owned("Import {name}", &[("name", &name)]), ui::key("Choose a local destination folder. Existing names are kept. Cancelling preserves a named partial file; the device's original is unchanged."))
            .with_field(field).confirming(ui::key("Import")));
    }

    pub(crate) fn import_selection(&mut self) {
        let Some(entry) = self.single_selection().cloned() else {
            self.notice.say(Words::quiet(ui::text(
                "Choose one ordinary file to import.",
            )));
            return;
        };
        self.begin_import(&entry);
    }

    pub(crate) fn import_progress(&mut self, status: wire::Import) {
        if self
            .remote
            .import_request
            .as_ref()
            .is_none_or(|(source, destination)| {
                source != &status.source || destination != &status.destination
            })
            || self
                .remote
                .last_import
                .as_ref()
                .is_some_and(|prior| prior.handle != status.handle || prior.bytes > status.bytes)
        {
            return;
        }
        self.busy = Some(match &status.state {
            wire::ImportState::Running => {
                let done = files::format_size(status.bytes);
                match status.total.map(files::format_size) {
                    Some(total) => ui::format(
                        "Importing… {done} copied of {total}",
                        &[("done", &done), ("total", &total)],
                    ),
                    None => ui::format("Importing… {done} copied", &[("done", &done)]),
                }
            }
            wire::ImportState::Cancelling => {
                ui::text("Stopping import; keeping the partial file…").into()
            }
            wire::ImportState::Finishing => {
                ui::text("Finishing import; publishing the local file…").into()
            }
            wire::ImportState::Complete => ui::text("Publishing the completed local file…").into(),
            _ => ui::text("Finishing import…").into(),
        });
        self.busy_progress = status
            .total
            .filter(|total| *total != 0)
            .map(|total| ((u128::from(status.bytes) * 100 / u128::from(total)).min(100)) as u8);
        self.remote.last_import = Some(status);
    }

    pub(crate) fn import_outcome(&mut self, outcome: Outcome) -> Outcome {
        if let Some((source, destination)) = self.remote.import_request.take() {
            let confirmed = self.remote.last_import.as_ref().is_some_and(|status| {
                status.source == source
                    && status.destination == destination
                    && status.published
                    && matches!(status.state, wire::ImportState::Complete)
            });
            if !outcome.failed && !confirmed {
                return Outcome::localized(
                    ui::key("The import did not confirm a completed local file. Check the destination folder for a partial file."),
                    true,
                    None,
                    None,
                );
            }
        }
        outcome
    }

    pub(crate) fn remote_place(&self, path: &Path) -> Option<remote_places::Place> {
        if let Some(place) = self.remote.place_for(path, self.remote_browse.as_ref()) {
            return Some(place);
        }
        if self.remote_browse.as_ref().is_some_and(|selected| {
            self.remote
                .place_for(&self.directory, Some(selected))
                .is_some_and(|place| path.starts_with(place.root))
        }) {
            return None;
        }
        self.remote.place(path)
    }

    pub(crate) fn remote_readable_path(&self, path: &Path) -> bool {
        !self.remote.projected(path)
            || self
                .remote_place(path)
                .is_some_and(|place| place.readable_path())
    }

    /// Accept a logical mount chosen by a common-place caller. A shared mapped
    /// root alone never chooses which lease or selected URI owns the folder.
    pub fn open_remote_mount(&mut self, mount: &wire::MountHandle, path: &Path) -> bool {
        if self.remote.place_for(path, Some(mount)).is_none() {
            return false;
        }
        self.remote_browse = Some(mount.clone());
        self.go(path);
        true
    }

    pub fn projected_root(&self) -> bool {
        self.remote.projected(&self.directory)
    }

    /// True for projected places and connected writable shares: native enumeration reports partial
    /// listings and stays cancellable, whereas bridge reads do not.
    pub(crate) fn natively_listed(&self, path: &Path) -> bool {
        self.remote.projected(path)
            || self
                .remote
                .file_request_policy()
                .changeable_object(path)
                .is_some()
    }

    pub(crate) fn natively_listed_root(&self) -> bool {
        self.natively_listed(&self.directory)
    }

    /// One shared admission backstop covers menus, keys, drops and dialogs.
    /// Imports retain an ObjectRef; clipboard paths cannot retain its epoch.
    #[allow(clippy::result_large_err)]
    pub(crate) fn remote_request(&mut self, request: Request) -> Result<Request, Request> {
        if matches!(
            &request,
            Request::Copy { .. }
                | Request::CopyMany { .. }
                | Request::Move { .. }
                | Request::MoveMany { .. }
        ) {
            if let Some(refusal) = self.remote.file_request_policy().refusal(&request) {
                self.file_request_refused(refusal);
                return Err(request);
            }
            return Ok(request);
        }
        let projected = |p: &Path| self.remote.projected(p);
        let blocked = match &request {
            Request::Create { directory, .. } | Request::OpenSeedTerm { directory } => {
                projected(directory)
            }
            Request::Rename { path, .. } | Request::Delete { path } | Request::Run { path, .. } => {
                projected(path)
            }
            Request::CrossVolumeMove { from, into } => {
                projected(into) || from.iter().any(|p| projected(p))
            }
            Request::DeleteMany { paths } => paths.iter().any(|p| projected(p)),
            Request::RenameMany { renames } => renames.iter().any(|(p, _)| projected(p)),
            Request::PreparePermanentDelete(command) => command.paths().any(projected),
            Request::PermanentDelete { prepared } => prepared.paths().any(projected),
            Request::ExtractArchive { archive, into, .. } => projected(archive) || projected(into),
            Request::CreateArchive { destination, from } => {
                projected(destination) || from.iter().any(|p| projected(p))
            }
            Request::Restore {
                into: Some(into), ..
            } => projected(into),
            Request::Undo => self.projected_root(),
            Request::Pull { destination, .. } => projected(destination),
            Request::ComparePictures(paths) => paths.iter().any(|p| !self.remote_readable_path(p)),
            Request::Open { path, .. }
            | Request::OpenWith { path, .. }
            | Request::OpenWithProgramsOwned { path, .. } => !self.remote_readable_path(path),
            _ => false,
        };
        // Writable shares and phones take file contents only through their
        // owner's native write, which ordinary copies use. Archive work would
        // write through the bridge, which cannot report every failure.
        let policy = self.remote.file_request_policy();
        let share = |p: &Path| policy.changeable_object(p).is_some();
        let archive_into_share = match &request {
            Request::ExtractArchive { into, .. } => share(into),
            Request::CreateArchive { destination, .. } => share(destination),
            _ => false,
        };
        if archive_into_share {
            self.refuse_remote(ui::text("Archives cannot be made or unpacked directly on a network share or phone. Use a local folder, then copy the result there."));
            return Err(request);
        }
        if blocked {
            if matches!(&request, Request::PreparePermanentDelete(_)) {
                self.release_deletion_dialog();
            }
            self.refuse_remote(ui::text(
                "Files here cannot be changed. Import a file to a local folder before changing it.",
            ));
            return Err(request);
        }
        if matches!(&request, Request::Space { path } | Request::SpaceMeasured { path, .. } if self.remote.projected(path))
        {
            return Err(request);
        }
        match request {
            Request::InspectOwnedPath { request, path } if self.remote.projected(&path) => {
                Ok(Request::RefuseOwnedPathInspection { request, path })
            }
            Request::ListDirectory {
                owner,
                request,
                path,
            } if self.natively_listed(&path) => {
                let Some(object) = self
                    .remote_place(&path)
                    .filter(|p| p.mount.capabilities.native_list)
                    .filter(|p| {
                        path != self.directory
                            || self.remote_browse.as_ref() == Some(&p.mount.handle)
                    })
                    .and_then(|p| p.object(&path))
                else {
                    self.directory_listed(
                        request,
                        path.clone(),
                        Err(
                            ui::text("That remote folder is unavailable. Connect it again.").into(),
                        ),
                    );
                    return Err(Request::ListDirectory {
                        owner,
                        request,
                        path,
                    });
                };
                Ok(Request::RemoteListing {
                    owner,
                    request,
                    path,
                    object,
                })
            }
            request => Ok(request),
        }
    }
}
