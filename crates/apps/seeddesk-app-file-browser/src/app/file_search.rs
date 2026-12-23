//! Unified live search across the open folder and its subfolders, shared by
//! File Explorer and file choosers.
use super::*;
use crate::file_search::{Coverage, Options, Problem};
use crate::file_search_worker::Command;

/// Delay between typing and starting a fresh recursive subfolder walk. Direct
/// folder matches update immediately during this window.
pub const SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(120);

/// Search state preserved across Back/Forward navigation and tab switches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedSearch {
    pub query: String,
    pub include_contents: bool,
    pub sorted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HistoryStop {
    pub directory: PathBuf,
    pub search: Option<SavedSearch>,
}

/// An in-flight file operation's effect on active search results once finished.
#[derive(Clone, Debug)]
pub(crate) enum SearchMutation {
    Remove(Vec<PathBuf>),
    Rename { from: PathBuf, to_name: String },
    Restart,
}

pub struct Search {
    pub root: PathBuf,
    /// Query text currently submitted (or scheduled) for the recursive worker.
    pub query: String,
    pub include_contents: bool,
    pub show_hidden: bool,
    pub kinds: files::Filter,
    pub coverage: Coverage,
    pub running: bool,
    pub complete: bool,
    pub error: Option<Problem>,
    /// False preserves breadth-first arrival order so visible rows do not jump.
    pub sorted: bool,
    /// Saved pre-search directory state so clearing search restores it at once.
    pub(super) base_listing: Option<crate::listing_model::Window>,
    pub(super) base_entries: Vec<Entry>,
    pub(super) base_scroll: ScrollView,
    pub(super) generation: u64,
    pub(super) received_first: bool,
    pub(super) pending_reset: bool,
    pub(super) pending_entries: Vec<Entry>,
    pub(super) pending_pruned: Vec<PathBuf>,
    pub(super) pending_replace: Vec<(PathBuf, Entry)>,
    pub(super) debounce_until: Option<std::time::Instant>,
    /// A result was renamed here, so the walker's own findings name a file
    /// that is gone and a narrower query has to walk again.
    pub(super) renamed: bool,
}

impl Search {
    pub(super) fn options(&self) -> Options {
        Options {
            query: crate::search::Query::new(&self.query),
            include_contents: self.include_contents,
            show_hidden: self.show_hidden,
            kinds: self.kinds.clone(),
        }
    }

    /// Take files out of the results, including ones not handed on yet.
    fn drop_found(&mut self, gone: Vec<PathBuf>) {
        if gone.is_empty() {
            return;
        }
        let gone_now: std::collections::HashSet<&PathBuf> = gone.iter().collect();
        self.pending_entries
            .retain(|entry| !gone_now.contains(&entry.path));
        // Results that replace everything shown hold no earlier file.
        if !self.pending_reset {
            self.pending_pruned.extend(gone);
        }
    }

    pub(super) fn has_pending_model_work(&self) -> bool {
        self.pending_reset
            || !self.pending_entries.is_empty()
            || !self.pending_pruned.is_empty()
            || !self.pending_replace.is_empty()
    }
}

impl App {
    pub fn searching(&self) -> bool {
        self.file_search.is_some()
    }

    pub fn search_running(&self) -> bool {
        self.file_search
            .as_ref()
            .is_some_and(|s| s.running || s.debounce_until.is_some())
    }

    /// Excludes SEARCH_DEBOUNCE: footage recording pauses its clock while true, starving the timer.
    pub fn search_walking(&self) -> bool {
        self.file_search.as_ref().is_some_and(|s| s.running)
    }

    pub fn search_sorted(&self) -> bool {
        self.file_search.as_ref().is_some_and(|s| s.sorted)
    }

    /// Whether the currently open directory supports recursive local search.
    /// Trash, remote/network mounts and projected devices filter the open
    /// folder locally instead.
    pub fn can_search_subfolders(&self) -> bool {
        self.search_available
            && !self.in_trash()
            && !self.projected_root()
            && !self.natively_listed_root()
            && !crate::network_locations_protocol::path_needs_worker(&self.directory)
    }

    pub const SEARCH_ACTION: WidgetSource = widget_source!(Action);

    pub(crate) fn current_history_stop(&self) -> HistoryStop {
        HistoryStop {
            directory: self.directory.clone(),
            search: self.saved_search(),
        }
    }

    pub(crate) fn saved_search(&self) -> Option<SavedSearch> {
        self.file_search.as_ref().map(|s| SavedSearch {
            query: self.filter.text().to_owned(),
            include_contents: s.include_contents,
            sorted: s.sorted,
        })
    }

    pub fn focus_search(&mut self, with_contents: bool) {
        if self.dialog.is_some() || self.network.panel_open() {
            return;
        }
        self.note_file_manager_input();
        self.context_menu = None;
        self.folder_keys = false;
        self.focus_pin(None);
        self.focus = Focus::Filter;
        self.filter.select_all();
        if with_contents && self.can_search_subfolders() && !self.search_contents {
            self.search_contents = true;
            if !self.filter.text().trim().is_empty() {
                self.on_search_changed(true);
            }
        }
    }

    /// Toggle whether search also looks inside regular text files.
    pub fn toggle_search_contents(&mut self) {
        if self.dialog.is_some() || self.network.panel_open() || !self.can_search_subfolders() {
            return;
        }
        self.note_file_manager_input();
        self.search_contents = !self.search_contents;
        if !self.filter.text().trim().is_empty() {
            self.on_search_changed(true);
        }
    }

    pub fn clear_search(&mut self) {
        if self.filter.is_empty() && !self.searching() {
            return;
        }
        self.note_file_manager_input();
        self.filter.set(String::new());
        if self.searching() {
            self.leave_file_search();
        } else {
            let keep = self.remember_selection();
            self.rebuild(keep);
        }
        self.focus = Focus::List;
    }

    /// React to any edit in the search box, content toggle, `show_hidden`, or
    /// chooser file-type filter. When `immediate` is true, starts a fresh
    /// subfolder walk right away without waiting for [`SEARCH_DEBOUNCE`].
    pub(super) fn on_search_changed(&mut self, immediate: bool) {
        let typed = self.filter.text().to_owned();
        if typed.trim().is_empty() {
            if self.searching() {
                self.leave_file_search();
            } else {
                self.rebuild_preserving_selection();
            }
            return;
        }
        if !self.can_search_subfolders() {
            self.cancel_file_search();
            self.rebuild_preserving_selection();
            return;
        }

        let new_options = Options {
            query: crate::search::Query::new(&typed),
            include_contents: self.search_contents,
            show_hidden: self.show_hidden,
            kinds: self.kinds.clone(),
        };

        let now = self.control_now();
        if let Some(search) = &mut self.file_search {
            let old_options = search.options();
            if new_options.refines(&old_options) {
                if search.debounce_until.is_some() {
                    search.query = typed;
                    if immediate {
                        self.flush_search_debounce();
                    } else {
                        search.debounce_until = Some(now + SEARCH_DEBOUNCE);
                        self.rebuild_preserving_selection();
                    }
                    return;
                }
                // A finished search inside files still holds what it found, so
                // only those files are read again.
                let include_contents = search.include_contents;
                if (search.running || (search.complete && include_contents))
                    && !(include_contents && search.renamed)
                {
                    let generation = search.generation;
                    search.query = typed;
                    search.running = true;
                    search.complete = false;
                    self.requests.push(Request::Search(Command::Refine {
                        generation,
                        query: new_options.query,
                    }));
                    if !include_contents {
                        self.rebuild_preserving_selection();
                    }
                    return;
                }
                if search.complete && !search.include_contents {
                    // Finished filename search refines entirely in memory.
                    search.query = typed;
                    self.rebuild_preserving_selection();
                    return;
                }
            }
        }

        self.begin_or_schedule_search(typed, immediate, false);
    }

    fn begin_or_schedule_search(&mut self, typed: String, immediate: bool, preserve_sorted: bool) {
        let (base_listing, base_entries, base_scroll, sorted) = match self.file_search.take() {
            Some(old) => (
                old.base_listing,
                old.base_entries,
                old.base_scroll,
                if preserve_sorted { old.sorted } else { false },
            ),
            None => (
                self.listing.shown.clone(),
                self.entries.clone(),
                self.scroll,
                false,
            ),
        };

        self.requests.retain(|r| !matches!(r, Request::Search(_)));
        self.requests.push(Request::Search(Command::Cancel));

        // While waiting for the first recursive batch (or during debounce),
        // immediately show filtered hits from the open directory so typing
        // feels instantaneous and never flashes blank.
        if let Some(base) = &base_listing {
            if self
                .listing
                .shown
                .as_ref()
                .is_none_or(|w| w.model != base.model)
            {
                self.install_listing_window(base.clone(), false);
            }
        }

        self.file_search = Some(Search {
            root: self.directory.clone(),
            query: typed,
            include_contents: self.search_contents,
            show_hidden: self.show_hidden,
            kinds: self.kinds.clone(),
            coverage: Coverage::default(),
            running: immediate,
            complete: false,
            error: None,
            sorted,
            base_listing,
            base_entries,
            base_scroll,
            generation: allocate_listing_request(),
            received_first: false,
            pending_reset: false,
            pending_entries: Vec::new(),
            pending_pruned: Vec::new(),
            pending_replace: Vec::new(),
            renamed: false,
            debounce_until: (!immediate).then(|| self.control_now() + SEARCH_DEBOUNCE),
        });

        self.rebuild_preserving_selection();

        if immediate {
            self.dispatch_search_start();
        }
    }

    fn dispatch_search_start(&mut self) {
        let Some(search) = &self.file_search else {
            return;
        };
        let command = Command::Start {
            generation: search.generation,
            root: search.root.clone(),
            options: search.options(),
        };
        self.requests.retain(|r| !matches!(r, Request::Search(_)));
        self.requests.push(Request::Search(command));
    }

    /// Launch any debounced search immediately (for Enter, Refresh, or tests).
    pub fn flush_search_debounce(&mut self) -> bool {
        let Some(search) = &mut self.file_search else {
            return false;
        };
        if search.debounce_until.take().is_none() {
            return false;
        }
        search.running = true;
        self.dispatch_search_start();
        true
    }

    pub(super) fn search_debounce_wait(
        &self,
        now: std::time::Instant,
    ) -> Option<std::time::Duration> {
        let deadline = self.file_search.as_ref()?.debounce_until?;
        Some(deadline.saturating_duration_since(now))
    }

    pub(super) fn poll_search_debounce(&mut self, now: std::time::Instant) -> bool {
        let due = self
            .file_search
            .as_ref()
            .and_then(|s| s.debounce_until)
            .is_some_and(|deadline| now >= deadline);
        if due {
            self.flush_search_debounce()
        } else {
            false
        }
    }

    /// Restart the active search (e.g. on F5 Refresh or after Move/Undo).
    pub(super) fn restart_active_search(&mut self) {
        if !self.searching() {
            return;
        }
        let typed = self.filter.text().to_owned();
        if typed.trim().is_empty() {
            self.leave_file_search();
            return;
        }
        self.begin_or_schedule_search(typed, true, true);
    }

    pub(super) fn restore_saved_search(&mut self, saved: SavedSearch) {
        self.filter.set(saved.query);
        self.search_contents = saved.include_contents;
        if self.can_search_subfolders() && !self.filter.text().trim().is_empty() {
            self.on_search_changed(true);
            if let Some(search) = &mut self.file_search {
                search.sorted = saved.sorted;
            }
            if saved.sorted {
                self.rebuild_preserving_selection();
            }
        } else {
            self.rebuild_preserving_selection();
        }
    }

    fn take_cancelled_search(&mut self) -> Option<Search> {
        let search = self.file_search.take()?;
        self.pending_search_mutation = None;
        self.requests.retain(|r| !matches!(r, Request::Search(_)));
        self.requests.push(Request::Search(Command::Cancel));
        self.stable_rows.reset();
        if self.sort.column == Column::Location {
            self.sort = self.sort_of_place();
        }
        Some(search)
    }

    pub(crate) fn cancel_file_search(&mut self) {
        self.take_cancelled_search();
    }

    pub fn leave_file_search(&mut self) {
        self.note_file_manager_input();
        let Some(search) = self.take_cancelled_search() else {
            return;
        };
        self.filter.set(String::new());
        if self.directory == search.root {
            if let Some(base) = search.base_listing {
                self.reset_listing_model();
                self.install_listing_window(base, true);
                self.scroll = search.base_scroll;
                self.clamp_scroll();
                self.listing.source_current = true;
                self.rebuild_listing_model();
                // Trigger a quiet refresh so any files mutated during search
                // are reflected in the restored folder view.
                self.reload();
                return;
            }
            if !search.base_entries.is_empty() {
                self.reset_listing_model();
                self.entries = search.base_entries;
                self.scroll = search.base_scroll;
                self.rebuild_after_refresh(SelectionMemory::default());
                self.reload();
                return;
            }
        }
        self.enter(&search.root);
    }

    /// Reveal the chosen search result in its containing folder, preserving
    /// this search in Back history.
    pub fn open_search_containing(&mut self) {
        self.note_file_manager_input();
        let Some(entry) = self.single_selection().cloned() else {
            return;
        };
        if entry.hidden() {
            self.show_hidden = true;
        }
        let path = entry.path;
        let Some(parent) = path.parent() else {
            return;
        };
        self.back.push(self.current_history_stop());
        self.forward.clear();
        self.select_folder(parent);
        self.enter(parent);
        self.listing_selection = Some(path);
    }

    pub fn search_batch(
        &mut self,
        generation: u64,
        entries: Vec<Entry>,
        pruned: Vec<PathBuf>,
        coverage: Coverage,
        complete: bool,
        first: bool,
    ) -> bool {
        let Some(s) = &mut self.file_search else {
            return false;
        };
        if s.generation != generation {
            return false;
        }
        s.coverage = coverage;
        s.complete = complete;
        s.running = !complete;
        s.error = None;
        if first {
            s.received_first = true;
            s.pending_reset = true;
            s.pending_entries = entries;
            s.pending_pruned.clear();
            s.pending_replace.clear();
        } else {
            s.pending_entries.extend(entries);
        }
        s.drop_found(pruned);
        if s.has_pending_model_work() {
            self.service_listing_model();
            // When tests run without a ListingLane, update the legacy vector
            // directly so pure-App unit tests stay responsive too.
            if !self.main_listing_available && !self.uses_listing_model() {
                self.apply_legacy_search_pending();
            }
        }
        self.restore_tab_view();
        true
    }

    pub fn search_failed(&mut self, generation: u64, reason: Problem) -> bool {
        let Some(s) = &mut self.file_search else {
            return false;
        };
        if s.generation != generation {
            return false;
        }
        s.running = false;
        s.complete = false;
        s.error = Some(reason);
        true
    }

    fn apply_legacy_search_pending(&mut self) {
        let Some(s) = &mut self.file_search else {
            return;
        };
        let reset = std::mem::take(&mut s.pending_reset);
        let entries = std::mem::take(&mut s.pending_entries);
        let pruned = std::mem::take(&mut s.pending_pruned);
        let replace = std::mem::take(&mut s.pending_replace);
        let keep = self.remember_selection();
        if reset {
            self.entries = entries;
        } else {
            self.entries.extend(entries);
        }
        if !pruned.is_empty() {
            self.entries.retain(|e| !pruned.contains(&e.path));
        }
        for (from, to) in replace {
            if let Some(slot) = self.entries.iter_mut().find(|e| e.path == from) {
                *slot = to;
            }
        }
        self.rebuild_after_refresh(keep);
    }

    pub(super) fn mutate_search_results(
        &mut self,
        remove: Vec<PathBuf>,
        replace: Vec<(PathBuf, Entry)>,
    ) {
        let Some(s) = &mut self.file_search else {
            return;
        };
        s.drop_found(remove);
        s.renamed |= !replace.is_empty();
        s.pending_replace.extend(replace);
        if self.uses_listing_model() {
            self.service_listing_model();
        } else {
            self.apply_legacy_search_pending();
        }
    }

    pub(super) fn search_worker_stopped(&mut self) -> bool {
        self.search_available = false;
        let Some(s) = &mut self.file_search else {
            return false;
        };
        s.running = false;
        s.complete = false;
        s.debounce_until = None;
        s.error = Some(
            ui::key("The filename search helper stopped. These results are partial. Close and reopen this window to search again.").into(),
        );
        s.generation = allocate_listing_request();
        true
    }

    /// Relative folder location of `entry` below the active search root, shown
    /// in the Location column and beneath names in preview/grid views.
    pub fn entry_location(&self, entry: &Entry) -> String {
        match &self.file_search {
            Some(s) => files::relative_location(&entry.path, &s.root),
            None => String::new(),
        }
    }

    /// Kept for callers reading the shown name of an entry (always its name;
    /// the Location column carries the relative folder path separately).
    pub fn entry_display_name(&self, entry: &Entry) -> String {
        entry.name.clone()
    }

    /// Where the words being searched or filtered for stand in a shown name.
    pub(crate) fn found_in_name(&self, name: &str) -> Vec<std::ops::Range<usize>> {
        if self.filter.is_empty() {
            return Vec::new();
        }
        crate::search::Query::new(self.filter.text()).found_in(name)
    }

    pub fn search_status_text(&self) -> String {
        let Some(s) = &self.file_search else {
            return String::new();
        };
        let count = self.row_count();
        let mut parts = vec![ui::plural(
            "search.figures.matches",
            count,
            &[("count", &crate::regional::integer(count))],
        )];
        if s.running || s.debounce_until.is_some() {
            parts.push(ui::text("Searching…").to_owned());
        } else if let Some(error) = &s.error {
            parts.push(error.display());
        } else {
            let withheld = if s.include_contents {
                s.coverage.withheld
            } else {
                0
            };
            for (raw, key) in [
                (s.coverage.skipped, "search.figures.skipped"),
                (s.coverage.unreadable, "search.figures.unreadable"),
                (withheld, "search.figures.withheld"),
            ] {
                if raw > 0 {
                    let n = usize::try_from(raw).unwrap_or(usize::MAX);
                    parts.push(ui::plural(
                        key,
                        n,
                        &[("count", &crate::regional::integer(n))],
                    ));
                }
            }
        }
        parts.join(" · ")
    }

    pub fn search_problem_detail(&self) -> Option<String> {
        let s = self.file_search.as_ref()?;
        s.error
            .as_ref()
            .or(s.coverage.problem.as_ref())
            .map(Problem::display)
    }

    pub(super) fn note_search_mutation(&mut self, request: &Request) {
        if !self.searching() {
            return;
        }
        self.pending_search_mutation = match request {
            Request::Delete { path } => Some(SearchMutation::Remove(vec![path.clone()])),
            Request::DeleteMany { paths } => Some(SearchMutation::Remove(paths.clone())),
            Request::PermanentDelete { prepared } => Some(SearchMutation::Remove(
                prepared.paths().map(Path::to_path_buf).collect(),
            )),
            Request::Rename { path, name } => Some(SearchMutation::Rename {
                from: path.clone(),
                to_name: name.clone(),
            }),
            Request::RenameMany { .. }
            | Request::Move { .. }
            | Request::MoveMany { .. }
            | Request::CrossVolumeMove { .. }
            | Request::Undo => Some(SearchMutation::Restart),
            _ => None,
        };
    }

    pub(super) fn finish_search_mutation(&mut self, failed: bool) {
        let Some(mutation) = self.pending_search_mutation.take() else {
            return;
        };
        if !self.searching() {
            return;
        }
        if failed {
            self.restart_active_search();
            return;
        }
        match mutation {
            SearchMutation::Remove(paths) => {
                let removed_directory = self
                    .rows()
                    .any(|entry| entry.is_directory() && paths.contains(&entry.path));
                if removed_directory {
                    self.restart_active_search();
                } else {
                    self.mutate_search_results(paths, Vec::new());
                }
            }
            SearchMutation::Rename { from, to_name } => {
                let Some(parent) = from.parent() else {
                    self.restart_active_search();
                    return;
                };
                let existing = self.rows().find(|entry| entry.path == from).cloned();
                if let Some(mut entry) = existing {
                    if entry.is_directory() {
                        self.restart_active_search();
                        return;
                    }
                    entry.path = parent.join(&to_name);
                    entry.name = to_name;
                    self.mutate_search_results(Vec::new(), vec![(from, entry)]);
                } else {
                    self.restart_active_search();
                }
            }
            SearchMutation::Restart => self.restart_active_search(),
        }
    }
}

#[cfg(test)]
#[path = "file_search_tests.rs"]
mod tests;
