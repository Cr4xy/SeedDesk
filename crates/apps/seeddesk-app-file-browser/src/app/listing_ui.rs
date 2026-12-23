//! Window-owned bounded listing payloads. Models and queries belong to workers.
use super::*;
use crate::listing_intents::DesiredSelection;
use crate::listing_model::{Handle, Query, SelectionChange, Window};
use crate::listing_worker::{
    Command, Commands, ExportTicket, Job, Replies, Reply, SelectionPurpose,
};
use crate::size_frontier;
use seeddesk_app_ui::clipboard::{ContentRetirement, SharedContentRetirement};

type ChosenPaths = (u64, u64, Handle, Vec<PathBuf>, SharedContentRetirement);
struct PathIntent {
    purpose: SelectionPurpose,
    filter: crate::listing_model::PathFilter,
    choices: u64,
    intent: u64,
    ticket: ExportTicket,
    export: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Read(u64),
    Provisional(u64),
    Search,
    Query,
    Page,
    Select,
    Inputs,
    Reveal,
    Paths(SelectionPurpose),
}

struct Pending {
    identity: u64,
    kind: Kind,
    choices: u64,
    intent: u64,
    selection_revision: Option<u64>,
    cut_generation: u64,
    export: Option<u64>,
    inputs: Option<crate::listing_model::InputRevision>,
}

#[derive(Clone, Copy)]
pub(super) enum DeferredAction {
    Open,
    Rename,
    Properties,
}

struct RememberedModel {
    window: Window,
    source_count: usize,
}

struct RenameSelection {
    path: PathBuf,
    /// Only this read can predate the successful rename. Later filesystem
    /// notifications must not keep postponing the new selection.
    preceding_read: Option<u64>,
}

struct PendingRowAction {
    view: Handle,
    query: Query,
    target: u64,
    change: Option<SelectionChange>,
    activate: Option<u64>,
}

/// The folders on screen the measuring thread was last asked for.
struct SizePage {
    token: size_frontier::Token,
    paths: Vec<PathBuf>,
    rechecking: bool,
}

#[derive(Default)]
pub(super) struct ListingUi {
    pub shown: Option<Window>,
    remembered: HashMap<PathBuf, RememberedModel>,
    deferred: Option<(Window, bool)>,
    pub(super) commands: Commands,
    replies: Replies,
    active: Option<Pending>,
    query_dirty: bool,
    refresh: Option<u64>,
    renamed: Option<RenameSelection>,
    reread: bool,
    awaiting_read: Option<u64>,
    pub(super) source_current: bool,
    failed_inputs: Option<crate::listing_model::InputRevision>,
    failed_view: Option<(Query, usize)>,
    #[cfg(test)]
    received_windows: usize,
    #[cfg(test)]
    max_received_rows: usize,
    context: crate::listing_model::WindowContext,
    paths: Option<PathIntent>,
    desired: Option<DesiredSelection>,
    reveal: Option<(crate::listing_worker::PathsInput, u64, u64)>,
    pending_row: Option<PendingRowAction>,
    clipboard: Option<(u64, Clip, SharedContentRetirement)>,
    path_copy: Option<(u64, Vec<PathBuf>, SharedContentRetirement)>,
    copy_started: Option<u64>,
    input_cleanup: Option<ContentRetirement>,
    private_clip: Option<(Arc<Clip>, SharedContentRetirement)>,
    dialog_cleanup: Option<(u64, SharedContentRetirement)>,
    bounded_sizes: bool,
    measuring: Option<SizePage>,
    pub chosen_paths: Option<ChosenPaths>,
    prepared_drag: Option<(Drag, SharedContentRetirement)>,
    pub drag: Option<Entry>,
    activate: Option<(DeferredAction, u64)>,
}

fn retire_with<T: Send + 'static>(cleanup: Option<SharedContentRetirement>, value: T) {
    if let Some(cleanup) = cleanup {
        cleanup.retire(value);
    } else {
        crate::owned_work::retire(value);
    }
}

fn replace_retained<T: Send + 'static>(
    slot: &mut Option<(T, SharedContentRetirement)>,
    next: (T, SharedContentRetirement),
) {
    if let Some((old, held)) = slot.replace(next) {
        held.retire(old);
    }
}

fn replace_keyed_retained<K, T: Send + 'static>(
    slot: &mut Option<(K, T, SharedContentRetirement)>,
    next: (K, T, SharedContentRetirement),
) {
    if let Some((_, old, held)) = slot.replace(next) {
        held.retire(old);
    }
}

fn is_copy_export(purpose: SelectionPurpose) -> bool {
    matches!(
        purpose,
        SelectionPurpose::Clipboard { .. } | SelectionPurpose::CopyPath
    )
}

fn selection_unavailable_key(purpose: SelectionPurpose) -> &'static str {
    if matches!(purpose, SelectionPurpose::Clipboard { .. }) {
        "Those files could not be put on the clipboard. Try copying them again."
    } else {
        "listing.selection.unavailable"
    }
}

fn prepend_vec<T>(old: &mut Vec<T>, new: &mut Vec<T>) {
    let mut merged = std::mem::take(old);
    merged.append(new);
    *new = merged;
}

fn trim_vec<T>(vec: &mut Vec<T>, skip: usize, keep: usize) {
    vec.truncate(skip + keep);
    vec.drain(..skip);
}

fn window_row(window: &Window, index: usize) -> Option<&crate::listing_model::Row<Entry>> {
    (index as u64)
        .checked_sub(window.start)
        .and_then(|offset| window.rows.get(offset as usize))
}

impl ListingUi {
    fn clear_pending_work(&mut self) {
        self.commands.clear();
        self.active = None;
        self.desired = None;
        self.reveal = None;
        self.pending_row = None;
        self.query_dirty = false;
        self.refresh = None;
        self.renamed = None;
        self.awaiting_read = None;
        self.source_current = false;
        self.paths = None;
        self.activate = None;
        drop(self.deferred.take());
    }
}

pub(super) fn retire_choice(choice: Option<ChosenPaths>) {
    if let Some((_, _, model, paths, cleanup)) = choice {
        drop(model);
        cleanup.retire(paths);
    }
}

pub(super) fn discard_reply(reply: Reply) {
    match reply {
        Reply::Window(window) => drop(window),
        Reply::Revealed {
            missing, cleanup, ..
        } => cleanup.retire(missing),
        Reply::Paths {
            paths,
            clipboard_offer,
            cleanup,
            ..
        } => cleanup.retire((paths, clipboard_offer)),
    }
}

pub(super) fn discard_response(response: crate::listing_worker::Response) {
    if let Ok(reply) = response.into_result() {
        discard_reply(reply);
    }
}

impl Drop for ListingUi {
    fn drop(&mut self) {
        self.commands.clear();
        // A model's last owner frees it on the retirement worker, so these
        // drops stay cheap on the window thread.
        drop(self.shown.take());
        drop(self.deferred.take());
        retire_choice(self.chosen_paths.take());
        if let Some((_, clip, cleanup)) = self.clipboard.take() {
            cleanup.retire(clip);
        }
        if let Some((_, paths, cleanup)) = self.path_copy.take() {
            cleanup.retire(paths);
        }
        if let Some((clip, cleanup)) = self.private_clip.take() {
            cleanup.retire(clip);
        }
        if let Some((drag, cleanup)) = self.prepared_drag.take() {
            cleanup.retire(drag);
        }
    }
}

impl App {
    pub fn use_bounded_sizes(&mut self) {
        self.listing.bounded_sizes = true;
    }

    pub(super) fn bounded_sizes(&self) -> bool {
        self.listing.bounded_sizes || self.uses_listing_model()
    }

    /// Submits visible folders to the measuring thread without preempting an active page,
    /// unless only rechecks of already-shown sizes remain while a newly visible folder has none.
    pub fn admit_visible_sizes(
        &mut self,
        measures: &size_frontier::Frontier<sizes::WorkJob>,
        bound: usize,
    ) {
        let generation = self.generation.load(Ordering::Relaxed);
        measures.advance(generation);
        if self
            .listing
            .measuring
            .as_ref()
            .is_some_and(|page| page.token.generation() != generation)
        {
            self.size_page_ended();
        }
        let mut jobs = match &self.listing.measuring {
            Some(page) if !page.rechecking => return,
            _ => self.visible_sizes(bound),
        };
        if let Some(page) = &self.listing.measuring {
            if jobs.iter().all(|job| self.shows_remembered(job.path())) {
                return;
            }
            measures.cancel(&page.token);
            self.size_page_ended();
            jobs = self.visible_sizes(bound);
        }
        let paths: Vec<PathBuf> = jobs.iter().map(|job| job.path().to_path_buf()).collect();
        if let size_frontier::Offer::Accepted(token) = measures.offer(generation, jobs) {
            self.measuring.extend(paths.iter().cloned());
            self.listing.measuring = Some(SizePage {
                token,
                paths,
                rechecking: false,
            });
        }
        // Anything else is unaccepted. The next ordinary tick retries only
        // its viewport.
    }

    pub fn size_page_rechecking(&mut self, token: &size_frontier::Token) {
        if let Some(page) = &mut self.listing.measuring {
            page.rechecking |= page.token == *token;
        }
    }

    pub fn size_page_drained(&mut self, token: &size_frontier::Token) -> bool {
        let held = self
            .listing
            .measuring
            .as_ref()
            .is_some_and(|page| page.token == *token);
        if held {
            self.size_page_ended();
        }
        held
    }

    pub fn size_page_ended(&mut self) {
        for path in self
            .listing
            .measuring
            .take()
            .into_iter()
            .flat_map(|page| page.paths)
        {
            self.measuring.remove(&path);
        }
    }

    fn shows_remembered(&self, path: &Path) -> bool {
        self.folders.get(path).is_some_and(|fact| fact.remembered)
    }

    /// The folders on screen that are still to be measured, at most `limit`
    /// and those showing no remembered size first.
    fn visible_sizes(&self, limit: usize) -> Vec<sizes::WorkJob> {
        let mut jobs = if self.uses_listing_model() {
            self.visible_prepared_sizes()
        } else {
            self.visible_legacy_sizes()
        };
        jobs.sort_by_key(|job| self.shows_remembered(job.path()));
        jobs.truncate(limit);
        jobs
    }

    fn awaits_size(&self, entry: &Entry) -> bool {
        entry.is_directory()
            && entry.facts_known()
            && !self.measuring.contains(&entry.path)
            && self.folders.get(&entry.path).is_none_or(|fact| !fact.done)
    }

    fn visible_prepared_sizes(&self) -> Vec<sizes::WorkJob> {
        let Some(window) = &self.listing.shown else {
            return Vec::new();
        };
        if self.listing_inputs_pending()
            || window.inputs.closed()
            || window.inputs.revision().failed
        {
            return Vec::new();
        }
        if self.natively_listed_root() || self.searching() {
            return Vec::new();
        }
        let generation = self.generation.load(Ordering::Relaxed);
        layout::table(self)
            .drawn()
            .filter_map(|index| {
                let offset = (index as u64).checked_sub(window.start)? as usize;
                let row = window.rows.get(offset)?;
                self.awaits_size(&row.value).then(|| {
                    sizes::WorkJob::Prepared(sizes::PreparedJob {
                        path: row.value.path.clone(),
                        generation,
                        row: row.id,
                        session: window.inputs.clone(),
                    })
                })
            })
            .collect()
    }

    fn visible_legacy_sizes(&self) -> Vec<sizes::WorkJob> {
        if self.natively_listed_root() || self.searching() {
            return Vec::new();
        }
        let generation = self.generation.load(Ordering::Relaxed);
        layout::table(self)
            .drawn()
            .filter_map(|index| self.row(index))
            .filter(|entry| self.awaits_size(entry))
            .map(|entry| {
                sizes::WorkJob::Legacy(sizes::Job {
                    path: entry.path.clone(),
                    generation,
                })
            })
            .collect()
    }

    pub(super) fn remember_listing_model(&mut self, window: &Window, source_count: u64) {
        let directory = self.directory.clone();
        if source_count > REMEMBERED_ENTRY_LIMIT as u64 {
            self.forget_listing(&directory);
            return;
        }
        self.remembered.remove(&directory);
        self.listing.remembered.insert(
            directory.clone(),
            RememberedModel {
                window: window.clone(),
                source_count: source_count as usize,
            },
        );
        self.remembered_order.retain(|kept| *kept != directory);
        self.remembered_order.push_back(directory);
        self.trim_remembered_listings();
    }

    pub(super) fn remembered_model_entries(&self) -> usize {
        self.listing
            .remembered
            .values()
            .map(|cached| cached.source_count)
            .sum()
    }

    #[cfg(test)]
    pub(super) fn remembered_model_count(&self) -> usize {
        self.listing.remembered.len()
    }

    pub(super) fn forget_remembered_model(&mut self, directory: &Path) -> Option<usize> {
        self.listing
            .remembered
            .remove(directory)
            .map(|cached| cached.source_count)
    }

    pub(super) fn clear_remembered_models(&mut self) {
        self.listing.remembered.clear();
    }

    /// Cached payload is provisional. A different query is prepared on the
    /// reader before publication, then the same navigation reads fresh source.
    pub(super) fn adopt_remembered_listing(&mut self, directory: &Path) -> bool {
        if self.natively_listed_root() || !self.main_listing_available {
            return false;
        }
        let Some(cached) = self.listing.remembered.get(directory) else {
            return false;
        };
        let window = cached.window.clone();
        self.showing_remembered = true;
        if window.query == self.listing_query() {
            self.install_listing_window(window, true);
            self.clear_selection();
            if self.row_count() > 0 {
                self.land_on(0);
            }
            self.reload();
        } else {
            self.directory_loading = true;
            let request = self.begin_listing();
            self.listing_job(
                Job::Query {
                    model: window.model.clone(),
                    query: self.listing_query(),
                    start: 0,
                },
                Kind::Provisional(request),
                allocate_listing_request(),
            );
        }
        true
    }

    /// A tab shown again brings the listing it was left with, whose choice
    /// the new reading then keeps as any refresh does.
    pub(super) fn adopt_tab_listing(&mut self, window: Window) -> bool {
        if self.natively_listed_root() || !self.main_listing_available {
            return false;
        }
        self.showing_remembered = true;
        self.install_listing_window(window, true);
        self.reload();
        true
    }

    /// Whether the open folder, or a search of it, has been read whole and
    /// nothing is still on its way to the rows or the choice.
    pub(super) fn listing_settled(&self) -> bool {
        let read = match &self.file_search {
            Some(search) => search.complete && !search.has_pending_model_work(),
            None => !self.reading_directory() && !self.showing_remembered,
        };
        read && !self.listing_busy()
    }

    pub(crate) fn uses_listing_model(&self) -> bool {
        self.listing.shown.is_some()
    }

    pub(crate) fn listing_selection_pending(&self) -> bool {
        self.listing_busy()
    }

    pub(crate) fn listing_selected_count(
        &self,
        filter: crate::listing_model::PathFilter,
    ) -> Option<usize> {
        let summary = self.listing.shown.as_ref()?.summary;
        Some(match filter {
            crate::listing_model::PathFilter::Everything => summary.selected,
            crate::listing_model::PathFilter::Directories => summary.selected_folders,
            crate::listing_model::PathFilter::Files => summary.selected - summary.selected_folders,
        } as usize)
    }

    pub(crate) fn listing_selected_directory(&self) -> Option<&Entry> {
        if self.listing_selection_pending() || !self.listing_query_matches() {
            return None;
        }
        self.listing
            .shown
            .as_ref()?
            .selected_directory
            .as_ref()
            .map(|(_, row)| &row.value)
    }

    pub(crate) const fn selection_was_chosen(&self) -> bool {
        self.chosen_by_the_person
    }

    /// The accepted deliberate focus, even before its selection reply arrives.
    /// An unloaded navigation target never borrows the old committed focus.
    pub(crate) fn listing_chosen_selection(&self) -> Option<&Entry> {
        if !self.chosen_by_the_person || !self.listing_query_matches() {
            return None;
        }
        let Some(window) = &self.listing.shown else {
            return self.chosen_selection();
        };
        if let Some(desired) = &self.listing.desired {
            if desired.origin() != &window.model {
                return None;
            }
            let index = usize::try_from(desired.cursor()?).ok()?;
            return self.is_selected(index).then(|| self.row(index)).flatten();
        }
        self.chosen_selection()
    }

    pub(crate) fn listing_query(&self) -> Query {
        if let Some(search) = &self.file_search {
            let wants_hidden = search.show_hidden
                || crate::search::Query::new(&search.query)
                    .words()
                    .iter()
                    .any(|w| w.starts_with('.'));
            Query {
                sort: self.sort,
                directories_first: self.directories_first,
                arrival_order: !search.sorted && search.received_first,
                show_hidden: wants_hidden,
                kinds: self.kinds.clone(),
                search: if search.include_contents && search.received_first {
                    crate::search::Query::default()
                } else {
                    crate::search::Query::new(self.filter.text())
                },
            }
        } else {
            Query {
                sort: self.sort,
                directories_first: self.directories_first,
                arrival_order: false,
                show_hidden: self.show_hidden,
                kinds: self.kinds.clone(),
                search: crate::search::Query::new(self.filter.text()),
            }
        }
    }

    pub(super) fn reset_listing_model(&mut self) {
        if let Some(window) = &self.listing.shown {
            window.inputs.close();
        }
        self.listing.clear_pending_work();
        self.listing.reread = false;
        self.listing.failed_inputs = None;
        self.listing.failed_view = None;
        drop(self.listing.shown.take());
        retire_choice(self.listing.chosen_paths.take());
        self.listing.drag = None;
    }

    /// Returns whether shown rows or selection are still settling.
    /// Streaming row facts (folder sizes, link targets) do not count as busy; selection
    /// verification tracks chosen-row facts.
    pub(super) fn listing_busy(&self) -> bool {
        self.listing.query_dirty
            || self.listing.refresh.is_some()
            || self.listing.deferred.is_some()
            || self.listing.paths.is_some()
            || self.listing.desired.is_some()
            || self.listing.reveal.is_some()
            || self.listing.pending_row.is_some()
            || self
                .listing
                .active
                .as_ref()
                .is_some_and(|pending| !matches!(pending.kind, Kind::Page | Kind::Inputs))
    }

    pub(super) fn listing_model_stopped(&mut self) -> bool {
        let changed = self.uses_listing_model() || self.listing.active.is_some();
        self.listing.clear_pending_work();
        if changed {
            self.showing_remembered = false;
            self.listing_succeeded = false;
            self.notice
                .say(Words::trouble(ui::text("The folder reader stopped")));
        }
        changed
    }

    pub(super) fn listing_request_refused(&mut self, request: &Request) -> Option<bool> {
        match request {
            Request::Listing(slot) if *slot == self.listing.commands => {
                drop(slot.take());
                Some(self.listing_model_stopped())
            }
            _ => None,
        }
    }

    pub(super) fn listing_query_pending(&self) -> bool {
        self.listing.query_dirty
            || self.listing.refresh.is_some()
            // A completed same-query refresh can keep the old row geometry
            // under the pointer after its directory read has finished.
            || self
                .listing
                .deferred
                .as_ref()
                .is_some_and(|(_, refresh)| !refresh || !self.listing_query_matches())
            || self.listing.active.as_ref().is_some_and(|pending| {
                matches!(
                    pending.kind,
                    Kind::Read(_) | Kind::Provisional(_) | Kind::Query
                )
            })
    }

    /// Whether the listing model has yet to answer the newest choice.
    pub(super) fn choice_pending(&self) -> bool {
        self.listing.desired.is_some()
    }

    pub(super) fn listing_query_matches(&self) -> bool {
        self.listing
            .shown
            .as_ref()
            .is_none_or(|window| window.query == self.listing_query())
    }

    #[cfg(test)]
    pub(super) fn listing_receipt_rows(&self) -> (usize, usize) {
        (
            self.listing.received_windows,
            self.listing.max_received_rows,
        )
    }

    #[cfg(test)]
    pub(super) fn bump_listing_cut_generation(&mut self) -> bool {
        if self.listing.context.cut.is_none() {
            return false;
        }
        self.listing.context.cut_generation = self
            .listing
            .context
            .cut_generation
            .checked_add(1)
            .expect("clipboard generation exhausted");
        true
    }

    pub(super) fn listing_capacity_identity(&self) -> Option<u64> {
        self.listing
            .active
            .as_ref()
            .map(|pending| pending.identity)
            .or(self.pending_listing_request)
    }

    fn listing_inputs_pending(&self) -> bool {
        self.listing.shown.as_ref().is_some_and(|window| {
            let revision = window.inputs.revision();
            !window.inputs.closed()
                && window.inputs_revision != revision
                && self.listing.failed_inputs != Some(revision)
        })
    }

    pub(super) fn listing_inputs_ready(
        &mut self,
        notices: crate::listing_worker::InputNotices,
    ) -> bool {
        let Some(session) = notices.take() else {
            return false;
        };
        self.listing_inputs_changed(session)
    }

    pub fn listing_inputs_changed(&mut self, session: crate::listing_model::FactsSession) -> bool {
        if self
            .listing
            .shown
            .as_ref()
            .is_none_or(|window| window.inputs != session)
        {
            // Its Window receipt compares atomic revisions when it arrives.
            return false;
        }
        let pending = self.listing_inputs_pending();
        self.service_listing_model();
        pending
    }

    pub(super) fn listing_viewport_pending(&self) -> bool {
        self.uses_listing_model()
            && self.listing.failed_view.is_none()
            && layout::table(self)
                .drawn()
                .any(|index| self.row(index).is_none())
    }

    /// The model's reader is busy reading the open folder again.
    pub(super) fn listing_refreshing(&self) -> bool {
        self.listing
            .active
            .as_ref()
            .is_some_and(|pending| matches!(pending.kind, Kind::Read(_)))
    }

    pub(super) fn listing_working(&self) -> bool {
        self.listing.active.is_some()
    }

    pub(crate) fn cancel_listing_paths(&mut self) -> bool {
        let row = self.listing.pending_row.take().is_some();
        let action = self.listing.activate.take().is_some();
        if row || action {
            self.listing.activate = None;
            self.say_quiet_key("listing.row.cancelled");
        }
        let pending = self.listing.paths.take().is_some();
        let active = self
            .listing
            .active
            .as_ref()
            .is_some_and(|pending| matches!(pending.kind, Kind::Paths(_)));
        if !pending && !active {
            return row || action;
        }
        self.note_file_manager_input();
        if active {
            self.cancel_listing_job();
        }
        crate::owned_work::retire(self.listing.drag.take());
        if !self.notice.is_trouble() {
            self.notice.clear();
        }
        self.service_listing_model();
        true
    }

    fn cancel_listing_job(&mut self) {
        self.listing.commands.clear();
        // Replace commands after clearing so the old notifier consumes its cleared slot; cancel
        // uses a separate job to preserve source.
        self.listing.commands = Commands::default();
        self.listing.active = None;
        let cancel = Commands::default();
        cancel.replace(Command {
            identity: allocate_listing_request(),
            job: Job::Cancel,
            replies: Replies::default(),
        });
        self.requests.push(Request::Listing(cancel));
    }

    pub(super) fn abandon_listing_drag(&mut self) {
        if let Some((drag, cleanup)) = self.listing.prepared_drag.take() {
            cleanup.retire(drag);
        }
        let drag = self.listing.drag.take();
        if drag.is_some() {
            let pending = self
                .listing
                .paths
                .as_ref()
                .is_some_and(|paths| paths.purpose == SelectionPurpose::Drag);
            let active = self
                .listing
                .active
                .as_ref()
                .is_some_and(|pending| pending.kind == Kind::Paths(SelectionPurpose::Drag));
            if pending || active {
                self.cancel_listing_paths();
            }
        }
        crate::owned_work::retire(drag);
    }

    fn listing_job(&mut self, mut job: Job, kind: Kind, identity: u64) {
        if !matches!(kind, Kind::Paths(_)) {
            job = Job::WithContext {
                context: self.listing.context.clone(),
                job: Box::new(job),
            };
        }
        self.listing.active = Some(Pending {
            identity,
            kind,
            choices: self.choices,
            intent: self.intent_revision,
            cut_generation: self.listing.context.cut_generation,
            export: if matches!(kind, Kind::Paths(_)) {
                self.listing.paths.as_ref().map(|paths| paths.export)
            } else {
                None
            },
            selection_revision: self
                .listing
                .desired
                .as_ref()
                .map(DesiredSelection::revision),
            inputs: self
                .listing
                .shown
                .as_ref()
                .map(|window| window.inputs.revision()),
        });
        let command = Command {
            identity,
            job,
            replies: self.listing.replies.clone(),
        };
        if self.listing.commands.replace(command) {
            self.requests
                .push(Request::Listing(self.listing.commands.clone()));
        }
    }

    pub(super) fn rebuild_listing_model(&mut self) -> bool {
        if self.listing.shown.is_none() {
            return false;
        }
        self.invalidate_pending_row();
        self.listing.query_dirty = true;
        self.service_listing_model();
        true
    }

    /// An explicit rename owns the refreshed selection unless another input
    /// supersedes it. A read held back during editing still has the old name.
    pub(super) fn follow_rename(&mut self, path: PathBuf) {
        self.stable_rows.discard_pending();
        drop(self.listing.deferred.take());
        if self.uses_listing_model() && !self.natively_listed_root() {
            self.listing_selection = None;
            self.listing.renamed = Some(RenameSelection {
                path,
                preceding_read: self.pending_listing_request,
            });
        } else {
            self.listing_selection = Some(path);
        }
    }

    pub(super) fn refresh_listing_model(&mut self, request: u64) -> bool {
        if !self.uses_listing_model() || self.natively_listed_root() {
            return false;
        }
        self.invalidate_pending_row();
        self.listing.refresh = Some(request);
        self.service_listing_model();
        true
    }

    pub(super) fn reread_listing_model(&mut self) {
        self.listing.reread = self.uses_listing_model();
    }

    /// A replacement carries every accepted gesture in this displayed domain.
    /// Viewport jobs never supersede mutation or terminal work.
    pub(super) fn service_listing_model(&mut self) {
        if !self.main_listing_available {
            return;
        }
        if self.listing.deferred.is_some() {
            self.settle_listing_model();
            return;
        }
        // A fresh search batch can establish a ListingModel even when no
        // directory model was open yet (superseding any obsolete directory read).
        if self.listing.shown.is_none() {
            if self
                .listing
                .active
                .as_ref()
                .is_some_and(|pending| pending.kind == Kind::Search)
            {
                return;
            }
            if let Some(search) = self.file_search.as_mut().filter(|s| s.pending_reset) {
                search.pending_reset = false;
                let entries = std::mem::take(&mut search.pending_entries);
                let query = self.listing_query();
                self.listing_job(
                    Job::FromArrival {
                        entries,
                        query,
                        configuration: crate::listing_model::Configuration::browser(),
                        previous: None,
                    },
                    Kind::Search,
                    allocate_listing_request(),
                );
            }
            return;
        }
        let Some(window) = self.listing.shown.as_ref() else {
            return;
        };
        let query = self.listing_query();
        let drawn_start = layout::table(self).drawn().start;
        let view_failed = self
            .listing
            .failed_view
            .as_ref()
            .is_some_and(|(failed_query, start)| *failed_query == query && *start == drawn_start);
        let inputs_pending = self.listing_inputs_pending() && window.query == query;
        if view_failed
            && self.listing.refresh.is_none()
            && !self.listing.query_dirty
            && self.listing.desired.is_none()
            && self.listing.paths.is_none()
            && self.listing.reveal.is_none()
            && !inputs_pending
        {
            return;
        }
        if self.listing.failed_view.is_some() && !view_failed {
            self.listing.failed_view = None;
        }
        let revision = self
            .listing
            .desired
            .as_ref()
            .map(DesiredSelection::revision);
        if let Some(pending) = &self.listing.active {
            // Never supersede an in-flight Read or incremental Search batch:
            // the queued delta entries live inside that job and the next batch
            // drains immediately in listing_ready.
            if matches!(pending.kind, Kind::Read(_) | Kind::Search)
                || (matches!(pending.kind, Kind::Query | Kind::Provisional(_))
                    && self.listing.awaiting_read.is_some()
                    && self.listing.refresh.is_none())
            {
                return;
            }
            let search_pending = self
                .file_search
                .as_ref()
                .is_some_and(|search| search.has_pending_model_work());
            let revealing_cut = pending.kind == Kind::Reveal && self.listing.reveal.is_none();
            let newer_selection = revision != pending.selection_revision;
            let newer_query = self.listing.query_dirty
                || search_pending
                || (window.query != query && !view_failed && pending.kind != Kind::Query)
                || self.listing.refresh.is_some();
            let newer_context = !matches!(pending.kind, Kind::Paths(_))
                && !revealing_cut
                && pending.cut_generation != self.listing.context.cut_generation;
            let newer_reveal = self.listing.reveal.is_some() && pending.kind != Kind::Reveal;
            let newer_inputs = inputs_pending
                && !matches!(pending.kind, Kind::Query | Kind::Provisional(_))
                && !revealing_cut
                && (pending.kind != Kind::Inputs
                    || pending.inputs != Some(window.inputs.revision()));
            if !newer_selection && !newer_query && !newer_context && !newer_reveal && !newer_inputs
            {
                return;
            }
        }
        let model = self
            .listing
            .desired
            .as_ref()
            .map_or_else(|| window.model.clone(), |desired| desired.origin().clone());
        let start = self
            .listing
            .pending_row
            .as_ref()
            .filter(|action| self.listing_row(action.target as usize).is_none())
            .map_or_else(
                || layout::table(self).drawn().next().unwrap_or(0) as u64,
                |action| action.target,
            );
        let mut job = if let Some(search) = self
            .file_search
            .as_mut()
            .filter(|s| s.has_pending_model_work())
        {
            if search.pending_reset {
                search.pending_reset = false;
                let entries = std::mem::take(&mut search.pending_entries);
                search.pending_pruned.clear();
                search.pending_replace.clear();
                self.listing.query_dirty = false;
                Some((
                    Job::FromArrival {
                        entries,
                        query,
                        configuration: crate::listing_model::Configuration::browser(),
                        previous: Some(model),
                    },
                    Kind::Search,
                ))
            } else if !search.pending_pruned.is_empty() || !search.pending_replace.is_empty() {
                let remove = std::mem::take(&mut search.pending_pruned);
                let replace = std::mem::take(&mut search.pending_replace);
                Some((
                    Job::MutateEntries {
                        model,
                        remove,
                        replace,
                        start,
                    },
                    Kind::Search,
                ))
            } else {
                let entries = std::mem::take(&mut search.pending_entries);
                Some((
                    Job::AppendArrival {
                        model,
                        entries,
                        start,
                    },
                    Kind::Search,
                ))
            }
        } else if let Some(request) = self.listing.refresh.take() {
            let configuration = crate::listing_model::Configuration::browser();
            self.listing.query_dirty = false;
            let renamed = self
                .listing
                .renamed
                .as_ref()
                .map(|target| target.path.clone());
            let read = if self.listing.reread {
                Job::Reread {
                    directory: self.directory.clone(),
                    query,
                    configuration,
                    previous: Some(model),
                    renamed,
                }
            } else {
                Job::Read {
                    directory: self.directory.clone(),
                    query,
                    configuration,
                    previous: Some(model),
                    renamed,
                }
            };
            Some((read, Kind::Read(request)))
        } else if self.listing.query_dirty || (window.query != query && !view_failed) {
            self.listing.query_dirty = false;
            Some((
                Job::Query {
                    model,
                    query,
                    start,
                },
                Kind::Query,
            ))
        } else if inputs_pending {
            Some((
                Job::Inputs {
                    model,
                    session: window.inputs.clone(),
                    start,
                },
                Kind::Inputs,
            ))
        } else if let Some((paths, choices, intent)) = &self.listing.reveal {
            if *choices != self.choices || *intent != self.intent_revision {
                self.listing.reveal = None;
                return;
            }
            Some((
                Job::SelectPaths {
                    model,
                    paths: paths.clone(),
                    multiple: true,
                },
                Kind::Reveal,
            ))
        } else if let Some(desired) = &self.listing.desired {
            Some((
                Job::Desired {
                    desired: desired.clone(),
                    start,
                },
                Kind::Select,
            ))
        } else if self
            .listing
            .pending_row
            .as_ref()
            .is_some_and(|action| self.listing_row(action.target as usize).is_none())
        {
            Some((
                Job::PageRange {
                    model,
                    start,
                    count: 1,
                },
                Kind::Page,
            ))
        } else if window.cut_generation != self.listing.context.cut_generation {
            Some((
                Job::PageRange {
                    model,
                    start,
                    count: layout::table(self).drawn().count(),
                },
                Kind::Page,
            ))
        } else if let Some(paths) = &self.listing.paths {
            if paths.choices != self.choices || paths.intent != self.intent_revision {
                self.listing.paths = None;
                return;
            }
            Some((
                Job::Paths {
                    model,
                    filter: paths.filter,
                    purpose: paths.purpose,
                    ticket: paths.ticket.clone(),
                },
                Kind::Paths(paths.purpose),
            ))
        } else {
            let end = layout::table(self)
                .drawn()
                .last()
                .map_or(start, |last| last as u64 + 1);
            let held_end = window.start + window.rows.len() as u64;
            if start < window.start || (end > held_end && held_end < window.summary.count) {
                if self.listing.active.is_some() {
                    return;
                }
                let next = if start >= window.start && start < held_end {
                    held_end
                } else {
                    start
                };
                Some((
                    Job::PageRange {
                        model,
                        start: next,
                        count: (end - next) as usize,
                    },
                    Kind::Page,
                ))
            } else {
                None
            }
        };
        if let Some((ref mut command, kind)) = job {
            if matches!(
                kind,
                Kind::Read(_) | Kind::Provisional(_) | Kind::Search | Kind::Query | Kind::Inputs
            ) {
                if let Some(desired) = &self.listing.desired {
                    *command = Job::AfterDesired {
                        desired: desired.clone(),
                        job: Box::new(command.clone()),
                    };
                }
            }
        }
        if let Some((job, kind)) = job {
            if !matches!(kind, Kind::Paths(_))
                && self
                    .listing
                    .active
                    .as_ref()
                    .is_some_and(|pending| matches!(pending.kind, Kind::Paths(_)))
                && self.listing.paths.as_ref().is_some_and(|paths| {
                    paths.choices == self.choices && paths.intent == self.intent_revision
                })
            {
                // A fresh read may supersede an already claimed gather. Keep
                // the one terminal intent, with new custody for its retry.
                if let Some(cleanup) = ContentRetirement::acquire() {
                    self.listing.paths.as_mut().unwrap().ticket = ExportTicket::new(cleanup);
                } else {
                    let message = self
                        .listing
                        .paths
                        .take()
                        .map_or("listing.selection.unavailable", |p| {
                            selection_unavailable_key(p.purpose)
                        });
                    self.notice.say(Words::trouble(ui::text(message)));
                }
            }
            self.listing_job(job, kind, allocate_listing_request());
        }
    }

    pub(super) fn listing_ready(&mut self, replies: Replies) -> bool {
        let Some(response) = replies.take() else {
            return false;
        };
        let initial = self.pending_listing_request == Some(response.identity);
        let pending = if self
            .listing
            .active
            .as_ref()
            .is_some_and(|pending| pending.identity == response.identity)
        {
            self.listing.active.take()
        } else if initial {
            Some(Pending {
                identity: response.identity,
                kind: Kind::Read(response.identity),
                choices: self.choices,
                intent: self.intent_revision,
                selection_revision: None,
                cut_generation: self.listing.context.cut_generation,
                export: None,
                inputs: None,
            })
        } else {
            discard_response(response);
            return false;
        };
        let pending = pending.unwrap();
        self.listing_waiting_capacity = false;
        let read = match pending.kind {
            Kind::Read(request) | Kind::Provisional(request) => Some(request),
            Kind::Query => self.listing.awaiting_read,
            _ => None,
        };
        // A read already in flight at rename time may still show the old
        // name. Discard it before it can select a fallback or report failure.
        if read.is_some()
            && self
                .listing
                .renamed
                .as_ref()
                .is_some_and(|target| target.preceding_read == read)
        {
            discard_response(response);
            self.listing.awaiting_read = None;
            self.listing_dirty = false;
            self.directory_loading = false;
            self.reload();
            return true;
        }
        let result = match response.into_result() {
            Ok(Reply::Revealed {
                window,
                missing,
                cleanup,
            }) => {
                if pending.kind != Kind::Reveal
                    || pending.choices != self.choices
                    || pending.intent != self.intent_revision
                    || self.listing.reveal.is_none()
                    || window.query != self.listing_query()
                {
                    cleanup.retire(missing);
                    self.service_listing_model();
                    return false;
                }
                self.listing.reveal = None;
                self.chosen_by_the_person = false;
                if !missing.is_empty() {
                    self.notice.say(Words::trouble(ui::plural(
                        "file_manager.items.missing",
                        missing.len(),
                        &[("count", &crate::regional::integer(missing.len()))],
                    )));
                }
                cleanup.retire(missing);
                Ok(Reply::Window(window))
            }
            result => result,
        };
        match result {
            Err(reason) => {
                if matches!(pending.kind, Kind::Query | Kind::Page) {
                    self.listing.failed_view =
                        Some((self.listing_query(), layout::table(self).drawn().start));
                }
                let directory = self.directory.clone();
                self.forget_listing(&directory);
                if let Kind::Provisional(request) = pending.kind {
                    self.listing.awaiting_read = None;
                    self.listing.query_dirty = false;
                    self.showing_remembered = false;
                    self.requests.push(Request::ListDirectory {
                        owner: ListOwner::Main,
                        request,
                        path: directory,
                    });
                    return true;
                }
                self.listing.activate = None;
                self.listing.desired = None;
                self.listing.paths = None;
                self.listing.pending_row = None;
                self.listing.reveal = None;
                if pending.kind == Kind::Inputs {
                    if let Some(window) = &self.listing.shown {
                        let revision = window.inputs.revision();
                        self.listing.failed_inputs = Some(revision);
                        window.inputs.acknowledge(revision);
                    }
                    self.listing.source_current = false;
                }
                if let Some(window) = &self.listing.shown {
                    self.selected = window.cursor.as_ref().map(|(index, _)| *index as usize);
                    self.selection_anchor = window.anchor.map(|index| index as usize);
                }
                if let Some(request) = read {
                    self.listing.awaiting_read = None;
                    self.listing.source_current = false;
                    self.showing_remembered = false;
                    self.navigating = false;
                    self.pending_listing_request = None;
                    self.directory_loading = false;
                    self.listing_waiting_capacity = false;
                    self.listing.renamed = None;
                    self.file_manager_listing = Some((request, Err(reason.clone())));
                }
                if !matches!(pending.kind, Kind::Paths(_) | Kind::Select | Kind::Reveal) {
                    self.listing_succeeded = false;
                }
                drop(self.listing.deferred.take());
                self.notice.say(Words::trouble(reason));
            }
            Ok(Reply::Window(mut window)) => {
                #[cfg(test)]
                {
                    self.listing.received_windows += 1;
                    self.listing.max_received_rows =
                        self.listing.max_received_rows.max(window.rows.len());
                }
                if usize::try_from(window.summary.count).is_err() {
                    drop(window);
                    self.listing_succeeded = false;
                    self.notice.say(Words::trouble(ui::text(
                        "This folder has more rows than this machine can address.",
                    )));
                    return true;
                }
                if self
                    .listing
                    .desired
                    .as_ref()
                    .is_some_and(|desired| !desired.acknowledged(&window))
                {
                    drop(window);
                    self.service_listing_model();
                    return true;
                }
                // Off-thread queries can finish after newer filter/sort input; keep their source
                // but only publish the current query.
                // Prevents the initial default query from briefly becoming an actionable chooser
                // listing.
                if window.query != self.listing_query() {
                    self.listing.awaiting_read = read;
                    self.listing.query_dirty = false;
                    self.listing_job(
                        Job::Query {
                            model: window.model.clone(),
                            query: self.listing_query(),
                            start: layout::table(self).drawn().next().unwrap_or(0) as u64,
                        },
                        match pending.kind {
                            Kind::Provisional(request) => Kind::Provisional(request),
                            _ => Kind::Query,
                        },
                        allocate_listing_request(),
                    );
                    drop(window);
                    return true;
                }
                if window.cut_generation != self.listing.context.cut_generation {
                    if self.listing.context.cut.is_none() {
                        window.cut.clear();
                        window.cut_generation = self.listing.context.cut_generation;
                    } else {
                        self.listing.awaiting_read = read;
                        self.listing_job(
                            Job::PageRange {
                                model: window.model.clone(),
                                start: window.start,
                                count: window.rows.len().max(1),
                            },
                            match pending.kind {
                                Kind::Read(_) => Kind::Query,
                                kind => kind,
                            },
                            allocate_listing_request(),
                        );
                        return true;
                    }
                }
                if let Kind::Provisional(request) = pending.kind {
                    self.install_listing_window(window, true);
                    self.clear_selection();
                    if self.row_count() > 0 {
                        self.land_on(0);
                    }
                    self.listing.refresh = Some(request);
                    self.service_listing_model();
                    return true;
                }
                self.listing.failed_view = None;
                if let Some(request) = read {
                    self.listing.awaiting_read = None;
                    self.pending_listing_request = None;
                    self.showing_remembered = false;
                    self.directory_loading = false;
                    self.listing_waiting_capacity = false;
                    self.file_manager_listing = Some((request, Ok(())));
                    self.shown_listing = Some(request);
                    self.listing.source_current = true;
                    self.listing.failed_inputs = None;
                    self.listing.reread = false;
                    if let Some(problems) = &window.source.problems {
                        let directory = self.directory.clone();
                        self.forget_listing(&directory);
                        self.say_trouble_detail(
                            ui::key("Not everything in this directory could be read. What could be read is shown; refresh to try again."),
                            problems.clone(),
                        );
                    }
                }
                self.listing_succeeded = self.listing.source_current
                    && window.source.complete()
                    && self.listing.failed_inputs.is_none();
                if pending.kind == Kind::Page && self.listing.pending_row.is_none() {
                    if let Some(old) = self.listing.shown.as_mut().filter(|old| {
                        old.model == window.model
                            && old.query == window.query
                            && old.cut_generation == window.cut_generation
                            && old.start + old.rows.len() as u64 == window.start
                    }) {
                        window.start = old.start;
                        prepend_vec(&mut old.rows, &mut window.rows);
                        prepend_vec(&mut old.selected, &mut window.selected);
                        prepend_vec(&mut old.measurements, &mut window.measurements);
                        prepend_vec(&mut old.cut, &mut window.cut);
                    }
                    let drawn = layout::table(self).drawn();
                    let skip = (drawn.start as u64)
                        .saturating_sub(window.start)
                        .min(window.rows.len() as u64) as usize;
                    let keep = drawn
                        .end
                        .saturating_sub(window.start as usize + skip)
                        .min(window.rows.len() - skip);
                    trim_vec(&mut window.rows, skip, keep);
                    trim_vec(&mut window.selected, skip, keep);
                    trim_vec(&mut window.measurements, skip, keep);
                    if !window.cut.is_empty() {
                        trim_vec(&mut window.cut, skip, keep);
                    }
                    window.start += skip as u64;
                }
                if self.renaming() && self.drawn_rows_differ(&window) {
                    drop(self.listing.deferred.replace((window, read.is_some())));
                } else if read.is_some() && !self.navigating && self.stable_rows.protected() {
                    drop(self.listing.deferred.replace((window, true)));
                } else if matches!(pending.kind, Kind::Query | Kind::Search)
                    && (self.press.armed().is_some() || self.marquee.is_some())
                {
                    drop(self.listing.deferred.replace((window, false)));
                } else {
                    let replace_targets = match pending.kind {
                        Kind::Read(_) | Kind::Provisional(_) | Kind::Query | Kind::Reveal => true,
                        // New facts or appended search rows only replace what
                        // is under the pointer when drawn rows actually differ.
                        Kind::Inputs | Kind::Search => self.drawn_rows_differ(&window),
                        Kind::Page | Kind::Select | Kind::Paths(_) => false,
                    };
                    self.install_listing_window(window, replace_targets);
                }
                if pending.kind == Kind::Reveal {
                    self.scroll_to_selection();
                }
                if read.is_some() && self.listing.deferred.is_none() {
                    self.finish_listing_selection();
                }
                self.navigating = false;
                if std::mem::take(&mut self.listing_dirty) {
                    self.reload();
                }
            }
            Ok(Reply::Paths {
                model,
                purpose,
                paths,
                cut_context,
                clipboard_offer,
                cleanup,
            }) => {
                let current = self.listing.shown.as_ref().is_some_and(|window| {
                    window.model == model && window.query == self.listing_query()
                });
                if !current
                    || pending.kind != Kind::Paths(purpose)
                    || pending.choices != self.choices
                    || pending.intent != self.intent_revision
                    || self.listing.desired.is_some()
                    || self.listing.query_dirty
                    || self.listing.refresh.is_some()
                    || self.listing.paths.as_ref().map(|paths| paths.export) != pending.export
                    || (matches!(purpose, SelectionPurpose::Clipboard { .. })
                        && pending.cut_generation != self.listing.context.cut_generation)
                {
                    cleanup.retire((paths, clipboard_offer));
                    if self.listing.paths.as_ref().map(|paths| paths.export) == pending.export {
                        self.listing.paths = None;
                    }
                } else {
                    self.listing.paths = None;
                    if matches!(purpose, SelectionPurpose::Clipboard { .. }) {
                        self.set_listing_cut_context(cut_context);
                    }
                    self.listing_paths_ready(
                        purpose,
                        pending.export.unwrap(),
                        paths,
                        clipboard_offer,
                        cleanup,
                    );
                }
            }
            Ok(Reply::Revealed { .. }) => {
                unreachable!("revealed windows use the checked window consumer")
            }
        }
        self.service_listing_model();
        self.finish_listing_activation();
        self.restore_tab_view();
        self.continue_look_step();
        true
    }

    fn finish_listing_activation(&mut self) {
        if self.listing_busy() || self.dialog.is_some() {
            return;
        }
        let Some((action, intent)) = self.listing.activate.take() else {
            return;
        };
        if intent != self.intent_revision {
            return;
        }
        match action {
            DeferredAction::Open => self.open_selection(),
            DeferredAction::Rename => self.begin_rename(),
            DeferredAction::Properties => self.begin_properties(),
        }
    }

    /// Whether `window` would put a different entry where the shown listing
    /// draws a row now, or change how many entries there are. A drawn row the
    /// replacement does not carry yet is no target until a page brings it.
    fn drawn_rows_differ(&self, window: &Window) -> bool {
        let Some(shown) = self.listing.shown.as_ref() else {
            return true;
        };
        shown.summary.count != window.summary.count
            || layout::table(self).drawn().any(|index| {
                matches!(
                    (window_row(shown, index), window_row(window, index)),
                    (Some(old), Some(new)) if old.value.path != new.value.path
                )
            })
    }

    pub(super) fn install_listing_window(&mut self, window: Window, replace_targets: bool) {
        let menu = replace_targets.then(|| self.menu_subject()).flatten();
        window.inputs.acknowledge(window.inputs_revision);
        if self.listing.source_current
            && window.source.complete()
            && !self.directory_loading
            && !self.showing_remembered
        {
            self.remember_listing_model(&window, window.source_count);
        }
        if self.listing.pending_row.as_ref().is_some_and(|action| {
            replace_targets
                || self
                    .listing
                    .shown
                    .as_ref()
                    .is_none_or(|old| old.model != action.view)
                || action.query != window.query
        }) {
            self.invalidate_pending_row();
        }
        self.listing.desired = None;
        if window.automatic_selection
            && replace_targets
            && self
                .listing
                .shown
                .as_ref()
                .is_some_and(|old| old.model != window.model)
            && (self.listing.paths.is_some() || self.listing.activate.is_some())
        {
            self.listing.paths = None;
            self.listing.activate = None;
            self.say_quiet_key("listing.choice.changed");
        }
        if window.automatic_selection {
            self.chosen_by_the_person = false;
        }
        self.selected = window.cursor.as_ref().map(|(index, _)| *index as usize);
        self.selection_anchor = window.anchor.map(|index| index as usize);
        // The complete fact history stays in the worker's model. The UI keeps
        // only the shown page and the bounded focus/selection metadata used
        // by existing size text and tooltips.
        self.folders.clear();
        let generation = self.generation.load(Ordering::Relaxed);
        for fact in window
            .measurements
            .iter()
            .flatten()
            .chain(window.cursor_measurement.iter())
            .chain(window.selected_measurements.iter().flatten())
        {
            self.folders.insert(
                fact.path.clone(),
                Measured {
                    path: fact.path.clone(),
                    bytes: fact.bytes,
                    items: fact.items,
                    done: fact.done,
                    complete: fact.complete,
                    remembered: fact.remembered,
                    generation,
                },
            );
        }
        if replace_targets {
            // Only a press aimed at the replaced rows is withdrawn. Sidebar,
            // toolbar and status controls do not move with the list, so a
            // press there still lands.
            if self.pressed_empty_list
                || matches!(self.press.armed(), Some(Target::Row(_) | Target::Scrollbar))
            {
                self.cancel_press();
                self.pressed_empty_list = false;
                self.press_at = None;
            }
            self.last_click = None;
            self.drop_target = None;
        }
        drop(self.listing.shown.replace(window));
        // These vectors serve explicit legacy deliveries (Trash and bounded
        // search pages); local prepared listings never retain compatibility copies.
        crate::owned_work::retire((
            std::mem::take(&mut self.entries),
            std::mem::take(&mut self.shown),
            std::mem::take(&mut self.selected_rows),
        ));
        if replace_targets {
            self.keep_menu(menu);
            if self.context_menu.is_none()
                && matches!(self.press.armed(), Some(Target::ContextMenu(_)))
            {
                self.cancel_press();
                self.press_at = None;
            }
        }
        self.clamp_scroll();
        if let Some(mut action) = self.listing.pending_row.take() {
            if self.listing_row(action.target as usize).is_none() {
                action.view = self.listing_model().expect("installed model");
                self.listing.pending_row = Some(action);
            } else {
                let cursor = self.selected;
                if let Some(change) = action.change {
                    if matches!(change, SelectionChange::Range { .. }) {
                        self.select_listing_model(SelectionChange::Cursor(action.target));
                    }
                    self.select_listing_model(change);
                    if let Some(cursor) = cursor.filter(|cursor| *cursor as u64 != action.target) {
                        self.select_listing_model(SelectionChange::Cursor(cursor as u64));
                    }
                    self.scroll_to_selection();
                }
                if action.activate == Some(self.intent_revision) {
                    self.listing.activate =
                        action.activate.map(|intent| (DeferredAction::Open, intent));
                }
            }
        }
    }

    pub(super) fn settle_listing_model(&mut self) -> bool {
        // A completed refresh can satisfy an explicit action under a resting
        // pointer. A held press still owns its original identity and geometry.
        if self.renaming()
            || self.press.armed().is_some()
            || self.marquee.is_some()
            || self
                .listing
                .deferred
                .as_ref()
                .is_some_and(|(_, refresh)| *refresh && self.stable_rows.protected())
                && self.listing.paths.is_none()
                && self.listing.activate.is_none()
                && self.listing.reveal.is_none()
                && self.listing.renamed.is_none()
                && self.listing.refresh.is_none()
                && !self.listing.query_dirty
                && self.listing_query_matches()
        {
            return false;
        }
        let Some((window, refresh)) = self.listing.deferred.take() else {
            return false;
        };
        self.install_listing_window(window, true);
        if refresh {
            self.finish_listing_selection();
        }
        self.service_listing_model();
        self.finish_listing_activation();
        true
    }

    fn finish_listing_selection(&mut self) {
        if self.listing.renamed.take().is_some() {
            // The refreshed model already carries the selected row.
            self.scroll_to_selection();
        } else if let Some(path) = self.listing_selection.take() {
            self.reveal_one_listing_path(path);
        }
    }

    pub(super) fn file_navigation_index(&self) -> Option<usize> {
        self.listing
            .desired
            .as_ref()
            .map_or(self.selected, |desired| {
                desired.cursor().map(|index| index as usize)
            })
    }

    pub(super) fn select_listing_model(&mut self, change: SelectionChange) -> bool {
        self.listing.renamed = None;
        if self.listing.shown.is_none() {
            return false;
        }
        if self.listing.active.as_ref().is_some_and(|pending| {
            matches!(
                pending.kind,
                Kind::Read(_) | Kind::Provisional(_) | Kind::Query
            )
        }) {
            let pending = self.listing.active.take().unwrap();
            self.listing.commands.clear();
            match pending.kind {
                Kind::Read(request) | Kind::Provisional(request) => {
                    self.listing.refresh = Some(request)
                }
                Kind::Query => {
                    if let Some(request) = self.listing.awaiting_read.take() {
                        self.listing.refresh = Some(request);
                    } else {
                        self.listing.query_dirty = true;
                    }
                }
                _ => unreachable!(),
            }
        }
        if let Some((window, refresh)) = self.listing.deferred.take() {
            drop(window);
            if refresh {
                self.directory_loading = true;
                let request = self.begin_listing();
                self.listing.refresh = Some(request);
            } else {
                self.listing.query_dirty = true;
            }
        }
        if matches!(
            change,
            SelectionChange::Only(_)
                | SelectionChange::All
                | SelectionChange::Clear
                | SelectionChange::Range {
                    additive: false,
                    ..
                }
        ) {
            self.invalidate_pending_row();
        }
        let desired = self.listing.desired.get_or_insert_with(|| {
            DesiredSelection::new(self.listing.shown.as_ref().expect("displayed listing"))
        });
        if let Err(pending) = desired.change(change) {
            self.wait_for_listing_row(pending.index, Some(change), false);
            return true;
        }
        let cursor = desired.cursor();
        let anchor = desired.anchor();
        self.selected = match cursor {
            Some(index) if self.listing_row(index as usize).is_some() => Some(index as usize),
            Some(_) => self
                .listing
                .shown
                .as_ref()
                .and_then(|window| window.cursor.as_ref().map(|(index, _)| *index as usize)),
            None => None,
        };
        self.selection_anchor = anchor.map(|index| index as usize);
        self.service_listing_model();
        true
    }

    pub(crate) fn gather_listing_paths(
        &mut self,
        purpose: SelectionPurpose,
        filter: crate::listing_model::PathFilter,
    ) -> bool {
        let Some(_) = &self.listing.shown else {
            return false;
        };
        if !self.main_listing_available {
            self.notice
                .say(Words::trouble(ui::text("The folder reader stopped")));
            return true;
        }
        let cleanup = if is_copy_export(purpose) {
            self.listing
                .input_cleanup
                .take()
                .or_else(ContentRetirement::acquire)
        } else {
            ContentRetirement::acquire()
        };
        let Some(cleanup) = cleanup else {
            self.notice
                .say(Words::trouble(ui::text(selection_unavailable_key(purpose))));
            return true;
        };
        self.listing.activate = None;
        if let Some(action) = &mut self.listing.pending_row {
            action.activate = None;
        }
        if self
            .listing
            .active
            .as_ref()
            .is_some_and(|pending| matches!(pending.kind, Kind::Paths(_)))
        {
            self.listing.active = None;
        }
        let export = allocate_listing_request();
        self.listing.paths = Some(PathIntent {
            purpose,
            filter,
            choices: self.choices,
            intent: self.intent_revision,
            ticket: ExportTicket::new(cleanup),
            export,
        });
        retire_choice(self.listing.chosen_paths.take());
        if is_copy_export(purpose) {
            self.listing.copy_started = Some(export);
        }
        self.say_quiet_key("listing.selection.pending");
        self.service_listing_model();
        true
    }

    /// Resolve the protocol's existing input on the worker. The input is
    /// retained across an intervening refresh, until an exact reply commits.
    pub(crate) fn reveal_listing_paths(
        &mut self,
        paths: Vec<PathBuf>,
        cleanup: SharedContentRetirement,
    ) -> bool {
        if !self.uses_listing_model() || !self.main_listing_available {
            cleanup.retire(paths);
            self.notice
                .say(Words::trouble(ui::text("listing.selection.unavailable")));
            return false;
        }
        self.invalidate_pending_row();
        self.listing.desired = None;
        self.listing.paths = None;
        self.listing.activate = None;
        self.listing.reveal = Some((
            crate::listing_worker::PathsInput::new(paths, cleanup),
            self.choices,
            self.intent_revision,
        ));
        self.service_listing_model();
        true
    }

    pub(super) fn reveal_one_listing_path(&mut self, path: PathBuf) {
        if let Some(cleanup) = ContentRetirement::acquire() {
            self.reveal_listing_paths(vec![path], cleanup.into_shared());
        } else {
            self.notice
                .say(Words::trouble(ui::text("listing.selection.unavailable")));
        }
    }

    pub(super) fn cancel_listing_reveal(&mut self) {
        self.listing.reveal = None;
    }

    fn listing_paths_ready(
        &mut self,
        purpose: SelectionPurpose,
        export: u64,
        paths: Vec<PathBuf>,
        clipboard_offer: Option<Clip>,
        cleanup: SharedContentRetirement,
    ) {
        if matches!(
            purpose,
            SelectionPurpose::Trash | SelectionPurpose::PermanentDelete
        ) && self.refuse_unverified()
        {
            cleanup.retire((paths, clipboard_offer));
            return;
        }
        match purpose {
            SelectionPurpose::CopyPath => {
                replace_keyed_retained(&mut self.listing.path_copy, (export, paths, cleanup));
            }
            SelectionPurpose::PermanentDelete => {
                self.prepare_permanent_paths_retained(paths, cleanup)
            }
            SelectionPurpose::Trash => {
                self.prepare_trash_paths(paths);
                self.listing.dialog_cleanup = self
                    .dialog
                    .as_ref()
                    .map(|dialog| (dialog.identity, cleanup));
            }
            SelectionPurpose::Archive => {
                if self.archive_action() == Some(ArchiveAction::Extract) {
                    if let Some(entry) = self.single_selection().cloned() {
                        self.begin_extract(entry);
                    }
                    cleanup.retire(paths);
                } else {
                    self.prepare_archive_paths(paths);
                    self.listing.dialog_cleanup = self
                        .dialog
                        .as_ref()
                        .map(|dialog| (dialog.identity, cleanup));
                }
            }
            SelectionPurpose::Properties => {
                self.show_properties(crate::deletion::Paths::retained(paths, cleanup), None);
            }
            SelectionPurpose::Rename => {
                self.prepare_bulk_rename(paths.clone());
                cleanup.retire(paths);
            }
            SelectionPurpose::Drag => {
                if let Some(entry) = self.listing.drag.take().filter(|_| !paths.is_empty()) {
                    replace_retained(
                        &mut self.listing.prepared_drag,
                        (Drag::of_paths(entry, paths), cleanup),
                    );
                } else {
                    cleanup.retire(paths);
                }
            }
            SelectionPurpose::Chooser => {
                let model = self.listing.shown.as_ref().unwrap().model.clone();
                retire_choice(self.listing.chosen_paths.replace((
                    self.choices,
                    self.intent_revision,
                    model,
                    paths,
                    cleanup,
                )));
            }
            SelectionPurpose::Clipboard { cut } => {
                if paths.is_empty() {
                    cleanup.retire((paths, clipboard_offer));
                    return;
                }
                let count = paths.len();
                let single = (count == 1).then(|| files::display_name(&paths[0]));
                let clip = Clip { paths, cut };
                let Some(offered) = clipboard_offer else {
                    cleanup.retire(clip);
                    return;
                };
                let old = self.clip.take();
                self.retire_listing_private_clip(old);
                let clip = Arc::new(clip);
                self.clip = Some(Arc::clone(&clip));
                self.listing.private_clip = Some((clip, cleanup.clone()));
                replace_keyed_retained(&mut self.listing.clipboard, (export, offered, cleanup));
                self.clip_notice(cut, single.as_deref(), count);
            }
        }
    }

    pub(super) fn clear_listing_cut(&mut self) {
        self.set_listing_cut_context(None);
    }

    fn set_listing_cut_context(&mut self, cut: Option<crate::listing_model::CutContext>) {
        self.listing.context.cut_generation = self
            .listing
            .context
            .cut_generation
            .checked_add(1)
            .expect("clipboard generation exhausted");
        self.listing.context.cut = cut;
        if self.listing.context.cut.is_none() {
            for window in self
                .listing
                .shown
                .iter_mut()
                .chain(self.listing.deferred.iter_mut().map(|(window, _)| window))
            {
                window.cut.clear();
                window.cut_generation = self.listing.context.cut_generation;
            }
        }
        self.service_listing_model();
    }

    pub(crate) fn listing_cut(&self, path: &Path) -> Option<bool> {
        let window = self.listing.shown.as_ref()?;
        Some(
            self.listing.context.cut.is_some()
                && window.cut_generation == self.listing.context.cut_generation
                && window
                    .rows
                    .iter()
                    .position(|row| row.value.path == path)
                    .and_then(|index| window.cut.get(index))
                    .copied()
                    .unwrap_or(false),
        )
    }

    /// A completed copy retains its original input and cleanup custody.
    pub fn take_listing_file_copy(&mut self) -> Option<(u64, Clip, SharedContentRetirement)> {
        self.listing.clipboard.take()
    }

    pub fn take_listing_path_copy(
        &mut self,
    ) -> Option<(u64, Vec<PathBuf>, SharedContentRetirement)> {
        self.listing.path_copy.take()
    }

    pub fn take_listing_copy_started(&mut self) -> Option<u64> {
        self.listing.copy_started.take()
    }

    fn copy_export_in_flight(&self, export: u64) -> bool {
        self.listing
            .paths
            .as_ref()
            .is_some_and(|paths| paths.export == export && is_copy_export(paths.purpose))
    }

    pub fn listing_copy_pending(&self, export: u64) -> bool {
        self.copy_export_in_flight(export)
            || self
                .listing
                .clipboard
                .as_ref()
                .is_some_and(|(ready, ..)| *ready == export)
            || self
                .listing
                .path_copy
                .as_ref()
                .is_some_and(|(ready, ..)| *ready == export)
    }

    pub fn cancel_listing_file_copy(&mut self, export: u64) {
        if self.copy_export_in_flight(export) {
            self.cancel_listing_paths();
        }
    }

    /// A host reserves custody before its input can collect any selected paths.
    pub fn set_listing_copy_cleanup(&mut self, cleanup: Option<ContentRetirement>) {
        self.window_file_copy_admitted = cleanup.is_some();
        self.listing.input_cleanup = cleanup;
    }

    pub fn take_unused_listing_copy_cleanup(&mut self) -> Option<ContentRetirement> {
        self.window_file_copy_admitted = true;
        self.listing.input_cleanup.take()
    }

    pub fn take_listing_drag(&mut self) -> Option<(Drag, SharedContentRetirement)> {
        self.listing.prepared_drag.take()
    }

    pub(super) fn retire_listing_private_clip(&mut self, public: Option<Arc<Clip>>) {
        if let Some((held, cleanup)) = self.listing.private_clip.take() {
            cleanup.retire((public, held));
        } else {
            crate::owned_work::retire(public);
        }
    }

    fn take_listing_dialog_cleanup(&mut self, identity: u64) -> Option<SharedContentRetirement> {
        if self
            .listing
            .dialog_cleanup
            .as_ref()
            .is_some_and(|(owner, _)| *owner == identity)
        {
            self.listing
                .dialog_cleanup
                .take()
                .map(|(_, cleanup)| cleanup)
        } else {
            None
        }
    }

    pub(super) fn retire_listing_dialog(&mut self, dialog: Dialog) {
        self.retire_listing_dialog_value(dialog.identity, dialog);
    }

    pub(super) fn retire_listing_dialog_value<T: Send + 'static>(
        &mut self,
        identity: u64,
        value: T,
    ) {
        let cleanup = self.take_listing_dialog_cleanup(identity);
        retire_with(cleanup, value);
    }

    pub(super) fn submit_listing_dialog(&mut self, identity: u64, request: Request) {
        let cleanup = self
            .listing
            .dialog_cleanup
            .as_ref()
            .filter(|(owner, _)| *owner == identity)
            .map(|(_, cleanup)| cleanup.clone());
        if let Some(refused) = self.ask_retaining(request) {
            retire_with(cleanup, refused);
        }
    }

    pub(crate) fn take_listing_choice(
        &mut self,
    ) -> Option<(Vec<PathBuf>, SharedContentRetirement)> {
        let (choices, intent, model, paths, cleanup) = self.listing.chosen_paths.take()?;
        if choices == self.choices
            && intent == self.intent_revision
            && !self.listing_busy()
            && self
                .listing
                .shown
                .as_ref()
                .is_some_and(|window| window.model == model && window.query == self.listing_query())
        {
            Some((paths, cleanup))
        } else {
            drop(model);
            cleanup.retire(paths);
            None
        }
    }

    pub(super) fn listing_row(&self, index: usize) -> Option<&Entry> {
        let window = self.listing.shown.as_ref()?;
        let id = index as u64;
        window_row(window, index).map(|row| &row.value).or_else(|| {
            window
                .cursor
                .iter()
                .chain(&window.selected_sample)
                .find(|(row_index, _)| *row_index == id)
                .map(|(_, row)| &row.value)
        })
    }

    pub(super) fn row_index(&self, path: &Path) -> Option<usize> {
        if let Some(window) = &self.listing.shown {
            window
                .rows
                .iter()
                .enumerate()
                .map(|(offset, row)| (window.start + offset as u64, row))
                .chain(
                    window
                        .cursor
                        .iter()
                        .chain(&window.selected_sample)
                        .map(|(index, row)| (*index, row)),
                )
                .find(|(_, row)| row.value.path == path)
                .map(|(index, _)| index as usize)
        } else {
            self.rows().position(|entry| entry.path == path)
        }
    }

    pub(super) fn listing_selected(&self, index: usize) -> bool {
        let Some(window) = &self.listing.shown else {
            return false;
        };
        let index = index as u64;
        let published = index
            .checked_sub(window.start)
            .and_then(|offset| window.selected.get(offset as usize))
            .copied()
            .or_else(|| {
                window
                    .cursor
                    .as_ref()
                    .filter(|(cursor, _)| *cursor == index)
                    .map(|_| window.cursor_selected)
            })
            .unwrap_or_else(|| {
                window
                    .selected_sample
                    .iter()
                    .any(|(selected, _)| *selected == index)
            });
        self.listing
            .desired
            .as_ref()
            .map_or(published, |desired| desired.selected(index, published))
    }

    pub(crate) fn listing_model(&self) -> Option<Handle> {
        self.listing
            .shown
            .as_ref()
            .map(|window| window.model.clone())
    }

    pub(super) fn defer_listing_activation(&mut self) -> bool {
        if !self.uses_listing_model() || !self.listing_busy() {
            return false;
        }
        if let Some(target) = self
            .file_navigation_index()
            .filter(|target| self.row(*target).is_none())
        {
            self.listing.paths = None;
            self.listing.activate = None;
            self.wait_for_listing_row(target as u64, None, true);
        } else {
            self.defer_listing_action(DeferredAction::Open);
        }
        true
    }

    pub(super) fn defer_listing_action(&mut self, action: DeferredAction) -> bool {
        if !self.uses_listing_model() || !self.listing_busy() {
            return false;
        }
        self.listing.paths = None;
        if let Some(row) = &mut self.listing.pending_row {
            row.activate = None;
        }
        if self
            .listing
            .active
            .as_ref()
            .is_some_and(|pending| matches!(pending.kind, Kind::Paths(_)))
        {
            self.cancel_listing_job();
        }
        self.listing.activate = Some((action, self.intent_revision));
        self.service_listing_model();
        self.finish_listing_activation();
        true
    }

    fn invalidate_pending_row(&mut self) {
        if self.listing.pending_row.take().is_some() {
            self.say_quiet_key("listing.row.cancelled");
        }
    }

    fn wait_for_listing_row(
        &mut self,
        target: u64,
        change: Option<SelectionChange>,
        activate: bool,
    ) {
        let window = self.listing.shown.as_ref().expect("displayed model");
        let view = self
            .listing
            .desired
            .as_ref()
            .map_or(&window.model, DesiredSelection::origin);
        if let Some(action) = &mut self.listing.pending_row {
            if action.target != target
                || action.view != *view
                || change.is_some_and(|change| action.change.is_some_and(|old| old != change))
            {
                self.say_quiet_key("listing.row.wait");
                return;
            }
            if let Some(change) = change {
                action.change = if matches!(change, SelectionChange::Toggle(_))
                    && action.change == Some(change)
                {
                    None
                } else {
                    Some(change)
                };
            }
            if activate {
                action.activate = Some(self.intent_revision);
            }
        } else {
            self.listing.pending_row = Some(PendingRowAction {
                view: view.clone(),
                query: window.query.clone(),
                target,
                change,
                activate: activate.then_some(self.intent_revision),
            });
        }
        self.service_listing_model();
    }

    pub(super) fn listing_summary(&self) -> Option<String> {
        let stats = self
            .listing
            .deferred
            .as_ref()
            .map(|(window, _)| window)
            .or(self.listing.shown.as_ref())?
            .summary;
        Some(self.format_folder_summary(SummaryCounts {
            count: stats.count as usize,
            total: stats.total as usize,
            bytes: stats.bytes,
            counted: stats.bytes_complete(),
            remembered: stats.bytes_remembered(),
            selected: stats.selected as usize,
            selected_bytes: stats.selected_bytes,
            selected_counted: stats.selected_bytes_complete(),
            selected_remembered: stats.selected_bytes_remembered(),
        }))
    }
}
