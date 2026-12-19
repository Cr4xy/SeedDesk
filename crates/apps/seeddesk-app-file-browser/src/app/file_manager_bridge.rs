//! Minimal raw-path and lifetime bridge for an ordinary file-manager host.
use super::*;

/// How an outside request to show a folder started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileManagerNavigation {
    /// The folder is being read; this listing shows its items.
    Listing(u64),
    /// A worker is first looking at whether the folder is one.
    Inspecting,
}

impl App {
    /// Explicit inputs change this even when the clicked row or destination
    /// is unchanged. Automatic landing and a background listing never do.
    pub const fn file_manager_revision(&self) -> u64 {
        self.intent_revision
    }

    pub(super) fn note_file_manager_input(&mut self) {
        super::listing_ui::retire_choice(self.listing.chosen_paths.take());
        self.cancel_listing_reveal();
        self.intent_revision = self
            .intent_revision
            .checked_add(1)
            .expect("browser intent revision exhausted");
    }

    /// No external navigation/properties request may change an owned operation
    /// or consent question. Transfer consent is included via pending_work.
    pub fn file_manager_deferred(&self) -> bool {
        self.dialog.is_some() || self.foreground_pending() || self.network.panel_open()
    }

    /// Cancels active search and allocates a fresh listing ID (avoiding stale reads). Non-current
    /// folders inspect via worker first, returning Inspecting until file_manager_navigation_arrived
    /// reports the listing; None means rejected.
    pub fn navigate_for_file_manager(
        &mut self,
        directory: &Path,
        show_hidden: bool,
    ) -> Option<FileManagerNavigation> {
        if self.file_manager_deferred() {
            return None;
        }
        let before = self.listing_identity();
        self.filter.set(String::new());
        if show_hidden {
            self.show_hidden = true;
        }
        self.go(directory);
        if self.navigation_pending_to(directory) {
            return Some(FileManagerNavigation::Inspecting);
        }
        if self.directory != directory || self.searching() {
            return None;
        }
        if self.listing_identity() == before && before.is_some() {
            self.requests.retain(|request| {
                !matches!(
                    request,
                    Request::ListDirectory {
                        owner: ListOwner::Main,
                        ..
                    }
                )
            });
            self.requests.push(Request::CancelMainListing);
            self.pending_listing_request = None;
            self.directory_loading = false;
            self.listing_dirty = false;
            self.reload();
        }
        self.navigating = true;
        self.listing_selection = None;
        self.file_manager_listing = None;
        self.focus = Focus::List;
        self.listing_identity().map(FileManagerNavigation::Listing)
    }

    /// Polls an Inspecting navigation: None while still inspecting, Some(Some(id)) once the folder
    /// listing starts, or Some(None) if not a directory or superseded by a newer navigation.
    pub fn file_manager_navigation_arrived(&mut self, directory: &Path) -> Option<Option<u64>> {
        if self.navigation_pending_to(directory) {
            return None;
        }
        if self.directory != directory || self.searching() {
            return Some(None);
        }
        self.listing_selection = None;
        self.file_manager_listing = None;
        self.focus = Focus::List;
        Some(self.listing_identity())
    }

    fn navigation_pending_to(&self, directory: &Path) -> bool {
        self.pending_navigation
            .as_ref()
            .is_some_and(|(_, wanted)| wanted == directory)
    }

    /// Result only for a read this browser accepted as its own. Foreign or
    /// superseded replies never enter this observation.
    pub fn file_manager_listing_outcome(&self, request: u64) -> Option<Result<(), &str>> {
        let (identity, outcome) = self.file_manager_listing.as_ref()?;
        (*identity == request).then(|| outcome.as_ref().map(|_| ()).map_err(String::as_str))
    }

    /// Replace the whole highlighted set from exact raw paths in current rows.
    /// Missing entries remain missing; no fallback row is selected. Return the
    /// missing paths in request order and scroll the first actual match.
    pub fn select_file_manager_paths(&mut self, paths: &[PathBuf]) -> Vec<PathBuf> {
        self.clear_selection();
        let mut missing = Vec::new();
        for path in paths {
            let Some(index) = self
                .shown
                .iter()
                .position(|index| self.entries[*index].path == *path)
            else {
                missing.push(path.clone());
                continue;
            };
            if self.selected.is_none() {
                self.selected = Some(index);
                self.selection_anchor = Some(index);
            }
            self.selected_rows.insert(index);
        }
        self.chosen_by_the_person = false;
        self.scroll_to_selection();
        missing
    }
}
