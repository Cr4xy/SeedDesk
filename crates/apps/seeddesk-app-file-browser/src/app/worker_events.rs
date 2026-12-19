//! Central worker-event handler shared by both File Explorer and file-chooser windows so neither
//! maintains a separate dispatch list that could silently drop events (Trash listings, transfer
//! progress, archive password prompts).

use super::App;
use crate::worker::Event;

impl App {
    /// Applies one worker event and returns whether the view changed. Event::OwnedPathInspected and
    /// Event::ReplacementsInspected belong to Chooser and are intentionally ignored here.
    pub fn worker_event(&mut self, event: Event) -> bool {
        // An answer can move the Permissions dialog's controls, or make them
        // or the status bar's busy-volume offer usable, which the person did
        // not just do.
        let offer = self.holder_offer_controls();
        let changed = self.guarding_permission_controls(|app| app.dispatch_worker_event(event));
        self.guard_holder_offer(offer) | changed
    }

    fn dispatch_worker_event(&mut self, event: Event) -> bool {
        match event {
            Event::ListingInputs(notices) => self.listing_inputs_ready(notices),
            Event::PermanentDeletePrepared {
                request,
                paths,
                result,
            } => self.permanent_delete_prepared_retained(request, paths, result),
            Event::ListingReady(replies) => self.listing_ready(replies),
            Event::HolderCancellation { identity, result } => {
                self.holder_cancellation_event(identity, *result)
            }
            Event::FilePermissionsInspected {
                inspection,
                path,
                result,
            } => self.permissions_inspected(inspection, path, result),
            Event::RemoteDiscovered {
                identity,
                service,
                result,
            } => self.remote_discovered(identity, &service, result),
            Event::RemoteCompleted { identity, result } => self.remote_completed(identity, result),
            Event::RemoteListed {
                request,
                path,
                object,
                result,
            } => self.remote_listed(request, path, object, result),
            Event::ListingCapacity { request, waiting } => self.listing_capacity(request, waiting),
            Event::SearchBatch {
                generation,
                entries,
                pruned,
                coverage,
                complete,
                first,
            } => self.search_batch(generation, entries, pruned, coverage, complete, first),
            Event::SearchFailed { generation, reason } => self.search_failed(generation, reason),
            Event::WorkerStopped(source) => self.worker_stopped(source),
            Event::DeviceHistoryReleased { identity } => self.device_history_released(identity),
            Event::DeviceOperation { identity, result } => {
                self.device_operation_event(identity, *result)
            }
            Event::DeviceControl(reply) => self.device_control_received(*reply),
            Event::RequestUndelivered(request) => self.worker_send_failed(&request),
            Event::FileOperation { identity, event } => self.file_operation_event(identity, *event),
            Event::Network(reply) => {
                self.network_received(reply);
                true
            }
            Event::NetworkOwned { identity, reply } => {
                self.network_owned_received(identity, reply);
                true
            }
            Event::OwnedPathInspected { .. } | Event::ReplacementsInspected { .. } => false,
            Event::DirectoryListed {
                request,
                path,
                entries,
            } => {
                self.directory_read(request, path, entries);
                true
            }
            Event::LinkFacts { request, entry } => self.link_facts(request, entry),
            Event::LinkResolved { request, entry } => self.link_resolved(request, entry),
            // The session's own device model, which arrives whenever it
            // changes rather than on a timer.
            Event::Removable(reply) => self.removable_read(*reply),
            Event::SpaceMeasured {
                request,
                path,
                space,
            } => self.space_measured(request, path, space),
            Event::Git {
                request,
                path,
                reading,
            } => self.git_read(request, path, reading),
            Event::PlacesDiscovered(found) => self.places_discovered(found),
            Event::NavigationInspected {
                request,
                path,
                directory,
            } => self.navigation_inspected(request, &path, directory),
            Event::PreviewRead {
                request,
                path,
                result,
            } => self.preview_read(request, &path, result),
            Event::DestinationInspected {
                request,
                path,
                exists,
            } => self.destination_inspected(request, &path, exists),
            Event::CouldNotOpen { path, reason } => {
                self.could_not_open(&path, &reason);
                true
            }
            Event::AskBeforeOpening { path, question } => {
                self.ask_before_opening(path, question);
                true
            }
            Event::TerminalOpened(result) => {
                self.terminal_opened(result);
                true
            }
            Event::History(available) => {
                if self.foreground_pending() {
                    return false;
                }
                self.undo_available = available;
                true
            }
            Event::TrashListed { request, listing } => {
                self.trash_listed(request, listing);
                true
            }
            Event::OpenWithProgramsOwned {
                request,
                path,
                result,
            } => self.open_with_programs_owned(request, &path, result),
            Event::OpenedWith { path, result } => {
                self.opened_with(&path, result);
                true
            }
            // Admitted file mutations arrive wrapped in `Event::FileOperation`, not top-level.
            Event::FilePermissionsApplied { .. }
            | Event::RemoteImport(_)
            | Event::CrossVolumeNeedsConsent { .. }
            | Event::TransferProgress { .. }
            | Event::ArchivePasswordNeeded { .. }
            | Event::Progress { .. } => false,
            Event::Done(outcome) => {
                self.finished(outcome);
                true
            }
        }
    }
}
