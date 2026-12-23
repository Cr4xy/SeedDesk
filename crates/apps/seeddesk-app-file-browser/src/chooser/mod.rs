//! Desktop-wide file chooser standing around File Explorer's window browser (shared by portal,
//! Mutator, and all apps, keeping File Explorer's threads/menus/keys). App-supplied non-filesystem
//! places (`Chooser::offer_place`) return `Chosen::Item` because they have no path.

pub mod inspect;
pub mod layout;
pub mod paint;

#[cfg(test)]
mod browser_inventory_tests;
#[cfg(test)]
mod filter_list_tests;
#[cfg(test)]
mod listing_tests;

use std::path::{Path, PathBuf};

use crate::app::App;
use crate::combobox::Combobox;

use crate::field::Field;
use crate::files;
use crate::frames::Damage;
use crate::geom::Rect;
use crate::keys::Key;
use crate::listing_model::{Handle, PathFilter, Query};
use crate::listing_worker::SelectionPurpose;
use crate::theme;
use crate::widget::WidgetSource;
use crate::widget_source;
use seeddesk_app_ui::clipboard::SharedContentRetirement;
use seeddesk_ui::ButtonState;

pub use seeddesk_app_services::file_chooser::{Item, Place, Purpose};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Showing {
    Disk,
    Place(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chosen {
    /// A file on the filesystem. In [`Purpose::Save`] it may not exist yet,
    /// and if it did exist the overwrite was already agreed to.
    Path(PathBuf),
    Item {
        place: usize,
        id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    /// Clipboard operations must go through the owning window; copy/cut carry selected text and
    /// async paste must be answered via `Chooser::paste_into_name`.
    Clipboard(Clipboard),
    Chose(Chosen),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clipboard {
    Offer(String),
    /// Put this on the clipboard; it has already been taken out of the field.
    Took(String),
    Wanted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Browser,
    Place(usize),
    Item(usize),
    PlaceScrollbar,
    PlaceRetry,
    PlaceCopy,
    NameField,
    Filter(usize),
    /// The closed list of filters, one of its open rows, and the rest of the
    /// open list.
    FilterBox,
    FilterOption(usize),
    FilterList,
    Confirm,
    Cancel,
    /// The dimmed window behind the panel, which dismisses it.
    Scrim,
}

/// Where Tab stops in the panel, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabStop {
    Name,
    Files,
    Retry,
    Filter,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Replacing {
    /// What the panel answers with once the person agrees: the file itself,
    /// or the folder a set of files is about to be written into.
    answer: PathBuf,
    /// The files already there that agreeing replaces. Saving over one file,
    /// that file and nothing else.
    existing: Vec<PathBuf>,
}

/// What a finished folder choice is waiting for confirmation to share with a
/// sandboxed program.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Sharing {
    answer: PathBuf,
    /// The broad or proposed folder the question names.
    folder: PathBuf,
    /// The folder the panel was showing when it asked.
    shown_in: PathBuf,
    /// Which of the two buttons has the keyboard: 0 keeps choosing, 1 shares.
    focused: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Question {
    Replace(Replacing),
    Share(Sharing),
}

impl Replacing {
    fn one(path: PathBuf) -> Self {
        Self {
            existing: vec![path.clone()],
            answer: path,
        }
    }

    /// Whether the question is about files inside the answer rather than
    /// the answer itself.
    fn inside(&self) -> bool {
        !matches!(self.existing.as_slice(), [only] if *only == self.answer)
    }
}

/// In-flight file-worker check for a Save destination: `path` may first be the typed name (a
/// potential folder to navigate into) while `choice` is the candidate destination. Holds the Save
/// button only while `choice` stays current.
#[derive(Clone, Debug)]
struct Inspecting {
    request: u64,
    path: PathBuf,
    choice: PathBuf,
}

/// What the window says while [`CheckingReplacements`] is asked, told apart from any other notice
/// by which message it is and never by its words.
fn checking_destinations() -> crate::regional::OwnedMessage {
    crate::explorer_locale::owned("Checking destinations…", &[])
}

#[derive(Clone, Debug)]
struct CheckingReplacements {
    request: u64,
    folder: PathBuf,
    directory: PathBuf,
}

/// Chooser inputs that must still describe a completed terminal answer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ListingChoice {
    choices: u64,
    intent: u64,
    showing: Showing,
    name: String,
    filter: usize,
    several: bool,
    query: Query,
    /// Directory visit generation; refreshes preserve it, while navigations (even to the same path)
    /// advance it.
    directory: u64,
}

struct FollowingName {
    choices: u64,
    intent: u64,
    name: String,
    model: Option<Handle>,
}

struct GatheredChoice {
    choice: ListingChoice,
    model: Option<Handle>,
    paths: Option<Vec<PathBuf>>,
    cleanup: Option<SharedContentRetirement>,
}

impl Drop for GatheredChoice {
    fn drop(&mut self) {
        if let Some(paths) = self.paths.take() {
            self.cleanup
                .take()
                .expect("admitted chooser answer")
                .retire(paths);
        }
    }
}

enum Worker {
    /// A thread of the panel's own, which [`Chooser::poll`] hands requests to
    /// and reads answers from: a panel standing over a window that runs no
    /// browser of its own, which only this module's tests stand up.
    #[cfg(test)]
    Own {
        requests: std::sync::mpsc::Sender<crate::app::Request>,
        events: std::sync::mpsc::Receiver<crate::worker::Event>,
    },
    /// Window-owned worker used in production: the host window drives the browser's threads by
    /// polling `Chooser::take_requests` and delivering results via `Chooser::worker_event`.
    Window,
}

#[derive(Default)]
struct PlaceState {
    stable: crate::stable_list::StableList<Place, Option<String>>,
    removed: std::collections::HashSet<String>,
    unavailable: std::collections::HashSet<String>,
    status: Option<String>,
    retry: bool,
    busy: bool,
    reserved: bool,
    remove_strip_after_retry: bool,
}

struct InitialListing {
    path: PathBuf,
    request: u64,
    choices: u64,
    intent_revision: u64,
}

pub struct Chooser {
    worker: Worker,
    pub browser: App,
    purpose: Purpose,
    /// The name a file is saved under. Empty when opening.
    pub name: Field,
    /// The name the app suggested, given back after a folder written into
    /// the name field was gone to instead of saved as.
    suggested: String,
    following_name: Option<FollowingName>,
    filters: Vec<files::Filter>,
    active_filter: usize,
    filter_list: Combobox,
    /// Whether Tab stands on the closed list of filters.
    filter_focused: bool,
    filter_wheel: crate::scroll_view::ScrollView,
    /// Whether something the host added to the panel has the keys.
    pub keys_elsewhere: bool,
    places: Vec<Place>,
    place_states: Vec<PlaceState>,
    place_retry: Option<String>,
    retry_focused: bool,
    retry_guard: seeddesk_ui::moved_controls::MovedControls<Target, Rect, (bool, bool)>,
    showing: Showing,
    selected_item: Option<usize>,
    place_scroll: crate::scroll_view::ScrollView,
    place_reveal: bool,
    question: Option<Question>,
    /// When set, answering with this proposed folder, the home folder or a
    /// folder containing either asks once more inside the panel before sharing.
    confirm_before_sharing: Option<PathBuf>,
    /// SeedDesk's own places whose protected card follows after the chooser's
    /// walk, and places the asking app already has a kept yes for.
    seeddesk_places: Vec<PathBuf>,
    kept_places: Vec<PathBuf>,
    inspecting: Option<Inspecting>,
    replacement_names: Option<Vec<std::ffi::OsString>>,
    checking_replacements: Option<CheckingReplacements>,
    outcome: Option<Outcome>,
    confirmation_busy: bool,
    gathering: Option<ListingChoice>,
    gathered: Option<GatheredChoice>,
    confirmation_blocked: bool,
    /// Whether the name field or the browser has the keys.
    naming: bool,
    heading: Option<String>,
    verb: Option<String>,
    pub pointer: Option<(i32, i32)>,
    pub press: seeddesk_ui::ButtonInteraction<Target>,
    /// The panel's own layout, as of the last frame. Kept so that a press and
    /// an inspection read the same answer painting did rather than working it
    /// out again from a window size that may have changed between them.
    laid_out: layout::Layout,
    /// The host's body placement also applies when input recomputes layout.
    scrolling_body: Option<(i32, i32, i32)>,
    /// True when the panel fills the whole window rather than overlaying an app, omitting the
    /// dimmed scrim around it (which would otherwise look like a spurious border).
    fills_window: bool,
    /// Whether multi-selection is accepted as the chooser answer; the embedded browser itself still
    /// allows selecting multiple rows (e.g. for copy or delete) regardless.
    answers_several: bool,
    initial_listing: Option<InitialListing>,
}

impl Chooser {
    #[cfg(test)]
    #[must_use]
    pub(crate) fn new(
        text: crate::text::Text,
        purpose: Purpose,
        home: PathBuf,
        directory: PathBuf,
    ) -> Self {
        let mut browser = App::new(text, home, directory);
        let initial = browser.take_requests();
        let (events, receiver) = std::sync::mpsc::channel();
        let worker = crate::worker::spawn(move |event| events.send(event).is_ok());
        for request in initial {
            let _ = worker.send(request);
        }
        Self::around(
            browser,
            purpose,
            Worker::Own {
                requests: worker,
                events: receiver,
            },
        )
    }

    /// Wraps an existing window's browser so File Explorer keeps its threads, directory watch,
    /// menus, drags, and clipboard while adding only the chooser question. Hosts must wire
    /// `take_requests`, `worker_event`, `window_key`, `press_with_modifiers`, and
    /// `secondary_press`.
    #[must_use]
    pub fn in_window(browser: App, purpose: Purpose) -> Self {
        Self::around(browser, purpose, Worker::Window)
    }

    fn around(mut browser: App, purpose: Purpose, worker: Worker) -> Self {
        browser.look_confirm = look_confirm(purpose, purpose.verb());
        // Until it is told otherwise the question takes one answer.
        browser.allow_marquee(false);
        let initial_listing = browser
            .listing_identity()
            .filter(|_| browser.directory != browser.home)
            .map(|request| InitialListing {
                path: browser.directory.clone(),
                request,
                choices: browser.choices(),
                intent_revision: browser.file_manager_revision(),
            });
        Self {
            worker,
            browser,
            purpose,
            name: Field::default(),
            suggested: String::new(),
            following_name: None,
            filters: vec![files::Filter::everything()],
            active_filter: 0,
            filter_list: Combobox::new(),
            filter_focused: false,
            filter_wheel: crate::scroll_view::ScrollView::new(),
            keys_elsewhere: false,
            places: Vec::new(),
            place_states: Vec::new(),
            place_retry: None,
            retry_focused: false,
            retry_guard: seeddesk_ui::moved_controls::MovedControls::default(),
            showing: Showing::Disk,
            selected_item: None,
            place_scroll: crate::scroll_view::ScrollView::new(),
            place_reveal: false,
            question: None,
            confirm_before_sharing: None,
            seeddesk_places: Vec::new(),
            kept_places: Vec::new(),
            inspecting: None,
            replacement_names: None,
            checking_replacements: None,
            outcome: None,
            confirmation_busy: false,
            gathering: None,
            gathered: None,
            confirmation_blocked: false,
            naming: purpose.names_a_file(),
            heading: None,
            verb: None,
            pointer: None,
            press: seeddesk_ui::ButtonInteraction::new(),
            laid_out: layout::Layout::default(),
            scrolling_body: None,
            fills_window: false,
            answers_several: false,
            initial_listing,
        }
    }

    /// Ask once more inside the panel before answering with `proposed`, the
    /// home folder or any folder containing either.
    pub fn ask_before_sharing(&mut self, proposed: PathBuf) {
        self.confirm_before_sharing = Some(proposed);
    }

    /// Leave out the in-window broad-folder question when every answered path
    /// holds or lies in one of `seeddesk_places` and lies in no path of
    /// `kept_places`, because the desktop's own protected card will follow.
    pub fn defer_to_protected_card(
        &mut self,
        seeddesk_places: Vec<PathBuf>,
        kept_places: Vec<PathBuf>,
    ) {
        self.seeddesk_places = seeddesk_places;
        self.kept_places = kept_places;
    }

    fn deferred_to_protected_card(&self, folder: &Path) -> bool {
        self.seeddesk_places
            .iter()
            .any(|place| folder.starts_with(place) || place.starts_with(folder))
            && !self.kept_places.iter().any(|kept| folder.starts_with(kept))
    }

    fn must_confirm_sharing(&self, folder: &Path) -> bool {
        self.confirm_before_sharing
            .as_ref()
            .is_some_and(|proposed| {
                (proposed.starts_with(folder) || self.browser.home.starts_with(folder))
                    && !self.deferred_to_protected_card(folder)
            })
    }

    fn matching_broad_folder(&self, path: &Path) -> Option<PathBuf> {
        if self.must_confirm_sharing(path) {
            return Some(path.to_path_buf());
        }
        if let Some(gathered) = self
            .gathered
            .as_ref()
            .filter(|gathered| self.gathered_is_current(gathered))
        {
            if let Some(found) = gathered
                .paths
                .as_ref()
                .into_iter()
                .flatten()
                .find(|candidate| self.must_confirm_sharing(candidate))
            {
                return Some(found.clone());
            }
        } else if !self.browser.uses_listing_model()
            && self.answers_several
            && self.browser.chosen_selection().is_some()
        {
            if let Some(entry) = self
                .browser
                .selections()
                .find(|entry| entry.is_directory() && self.must_confirm_sharing(&entry.path))
            {
                return Some(entry.path.clone());
            }
        }
        None
    }

    /// A set-saving folder choice checks every supplied name in one worker
    /// request before finishing or asking permission to replace anything.
    pub fn check_replacements_when_choosing_folder(&mut self, names: Vec<std::ffi::OsString>) {
        self.replacement_names = Some(names);
        self.answers_several = false;
        self.browser.allow_marquee(false);
        self.stop_checking_replacements();
    }

    pub fn replacement_names_for_folder(&self) -> Option<&[std::ffi::OsString]> {
        self.replacement_names.as_deref()
    }

    pub fn checking_replacements(&self) -> bool {
        self.checking_replacements.is_some()
    }

    /// A host's finite answer exchange affects only the finishing control.
    pub fn set_confirm_busy(&mut self, busy: bool) {
        self.confirmation_busy = busy;
    }

    pub fn confirm_busy(&self) -> bool {
        self.confirmation_busy || self.gathering.is_some()
    }

    /// An unconfirmed terminal exchange cannot safely be repeated.
    pub fn set_confirm_blocked(&mut self, blocked: bool) {
        self.confirmation_blocked = blocked;
    }

    pub fn confirm_enabled(&self) -> bool {
        let pending = self.showing == Showing::Disk
            && self.purpose != Purpose::Save
            && self.browser.uses_listing_model()
            && self.browser.listing_selection_pending();
        !self.confirm_busy()
            && !self.confirmation_blocked
            && !self.inspecting_choice()
            && !self.checking_replacements()
            && (pending
                || (!self.browser.listing_selection_pending()
                    && ((!self.several_where_one_is_asked()
                        && self.listing_answer_count().is_some_and(|count| count > 0))
                        || self.displayed_choice().is_some()
                        || self.opens_a_directory())))
    }

    fn recompute_layout(&mut self) {
        let window = self.laid_out.window;
        self.laid_out = match self.scrolling_body {
            Some((height, offset, gutter)) => {
                layout::compute_scrolling_body(self, window, height, offset, gutter)
            }
            None => layout::compute(self, window),
        };
    }

    fn retire_stale_share(&mut self) -> bool {
        if self
            .question
            .take_if(|question| {
                matches!(question, Question::Share(share) if share.shown_in != self.browser.directory)
            })
            .is_some()
        {
            self.recompute_layout();
            return true;
        }
        false
    }

    fn retire_pending_choice(&mut self) {
        self.cancel_listing_choice();
        self.inspecting = None;
        let had_question = self.question.take().is_some();
        self.outcome = None;
        self.stop_checking_replacements();
        if had_question {
            self.recompute_layout();
        }
    }

    /// Call at close/cancel entry before deferral prompts so canceling them cannot restore an
    /// earlier Save.
    pub fn retire_choice_authority(&mut self) {
        self.initial_listing = None;
        self.retire_pending_choice();
    }

    fn stop_checking_replacements(&mut self) {
        if self.checking_replacements.take().is_some()
            && self.browser.notice.descriptor() == Some(&checking_destinations())
        {
            self.browser.notice.clear();
        }
    }

    /// Whether the file worker is still checking the destination that is the
    /// choice now, which holds the Save button until it answers.
    fn inspecting_choice(&self) -> bool {
        self.inspecting.as_ref().is_some_and(|inspecting| {
            self.would_choose() == Some(Chosen::Path(inspecting.choice.clone()))
        })
    }

    /// A check of a destination that is no longer the choice holds nothing:
    /// its answer is about a path nobody is saving to any more, and a later
    /// question about that same path has an identity of its own.
    fn retire_changed_inspection(&mut self) {
        if self.inspecting.as_ref().is_some_and(|inspecting| {
            self.would_choose() != Some(Chosen::Path(inspecting.choice.clone()))
        }) {
            self.inspecting = None;
        }
    }

    fn invalidate_changed_replacement_choice(&mut self) {
        if self.checking_replacements.as_ref().is_some_and(|checking| {
            checking.directory != self.browser.directory
                || self.would_choose() != Some(Chosen::Path(checking.folder.clone()))
        }) {
            self.stop_checking_replacements();
        }
    }

    pub fn fill_the_window(&mut self) {
        self.fills_window = true;
    }

    /// Take several files or folders as one Open answer. Save questions
    /// always ask for a single destination.
    pub fn answer_several(&mut self, several: bool) {
        self.answers_several = several
            && matches!(self.purpose, Purpose::Open | Purpose::Folder)
            && self.replacement_names.is_none();
        self.browser.allow_marquee(self.answers_several);
    }

    #[must_use]
    pub const fn answers_several(&self) -> bool {
        self.answers_several
    }

    /// Whether several rows are selected where the question takes one, which
    /// is no answer yet: the screen would say several and the answer would
    /// be only one of them.
    fn several_where_one_is_asked(&self) -> bool {
        self.showing == Showing::Disk
            && !self.purpose.names_a_file()
            && !self.answers_several
            && self.browser.selection_count() > 1
    }

    #[must_use]
    pub const fn fills_the_window(&self) -> bool {
        self.fills_window
    }

    pub fn lay_out(&mut self, window: Rect) -> &layout::Layout {
        self.poll();
        self.laid_out = match self.scrolling_body {
            Some((height, offset, gutter)) => {
                layout::compute_scrolling_body(self, window, height, offset, gutter)
            }
            None => layout::compute(self, window),
        };
        let mut controls = Vec::new();
        if !self.laid_out.place_retry.is_empty() {
            controls.push((Target::PlaceRetry, self.laid_out.place_retry));
        }
        if !self.laid_out.place_copy.is_empty() {
            controls.push((Target::PlaceCopy, self.laid_out.place_copy));
        }
        self.retry_guard.observe(
            (
                !self.laid_out.place_retry.is_empty(),
                !self.laid_out.place_copy.is_empty(),
            ),
            controls,
            self.browser.control_now(),
        );
        &self.laid_out
    }

    /// Keep the finish controls fixed while a host scrolls browser and extra rows.
    pub fn lay_out_scrolling_body(
        &mut self,
        window: Rect,
        browser_height: i32,
        offset: i32,
        gutter: i32,
    ) -> &layout::Layout {
        self.scrolling_body = Some((browser_height, offset, gutter));
        self.lay_out(window)
    }

    /// Hosts call this on their ordinary UI tick; no remote I/O runs here.
    pub fn poll(&mut self) -> bool {
        let closing = self.browser.poll_network_close()
            | self
                .browser
                .expire_status_controls(self.browser.control_now());
        if self.browser.exit {
            self.outcome = Some(Outcome::Cancelled);
        }
        let name_changed = self.follow_listing_name();
        self.invalidate_changed_replacement_choice();
        self.retire_changed_inspection();
        let retired_share = self.retire_stale_share();
        if let Some(path) = self.browser.take_resolved_choice() {
            match self.confirm_with_path(Some(path)) {
                Outcome::Nothing => {}
                outcome => self.outcome = Some(outcome),
            }
        }
        let places = self.settle_place() | self.retry_guard.expire(self.browser.control_now());
        let changed = name_changed
            | retired_share
            | places
            | closing
            | match self.worker {
                // The window this panel stands in turns the browser's waiting
                // mark, carries out what it asked for and hands its answers in.
                Worker::Window => false,
                #[cfg(test)]
                Worker::Own { .. } => self.poll_own_worker(),
            };
        // A worker owned by this panel can finish the selection during this
        // tick. Apply its name before the host waits for another event.
        changed
            | self.follow_listing_name()
            | self.finish_listing_choice()
            | self.retire_stale_share()
    }

    #[cfg(test)]
    fn poll_own_worker(&mut self) -> bool {
        let mut changed = self.browser.spinning();
        if changed {
            self.browser.advance_spinner();
        }
        // Drain outgoing navigation requests before events so same-folder re-entry is not settled
        // by stale checks.
        let requests = self.take_requests();
        let mut answers = Vec::new();
        if let Worker::Own { events, .. } = &self.worker {
            while let Ok(event) = events.try_recv() {
                answers.push(event);
            }
        }
        for event in answers {
            self.worker_event(event);
            changed = true;
        }
        for request in requests.into_iter().chain(self.take_requests()) {
            if let Err(refused) = self.send_to_worker(request) {
                self.browser.worker_send_failed(&refused);
            }
        }
        if self.outcome.is_none() {
            if let Some(text) = self.browser.network.copy.take() {
                self.outcome = Some(Outcome::Clipboard(Clipboard::Offer(text)));
                changed = true;
            }
        }
        changed
    }

    /// Drains pending browser worker requests for `Chooser::in_window` hosts. Navigating away also
    /// cancels any in-flight replacement check for the left folder so stale answers are ignored.
    pub fn take_requests(&mut self) -> Vec<crate::app::Request> {
        let requests = self.browser.take_requests();
        if requests
            .iter()
            .any(|request| matches!(request, crate::app::Request::ListDirectory { .. }))
        {
            // Preserve share prompt across same-folder re-reads so network folder updates cannot
            // dismiss it.
            let kept_share = self.question.take_if(|question| {
                matches!(question, Question::Share(share) if share.shown_in == self.browser.directory)
            });
            self.retire_pending_choice();
            self.question = kept_share;
        }
        self.retire_stale_share();
        requests
    }

    /// Hand one request to whoever carries the panel's work out. A request
    /// for the window it stands in waits with the browser's own for the
    /// window to take them.
    #[allow(clippy::result_large_err)]
    fn send_to_worker(&mut self, request: crate::app::Request) -> Result<(), crate::app::Request> {
        match &self.worker {
            #[cfg(test)]
            Worker::Own { requests, .. } => requests.send(request).map_err(|refused| refused.0),
            Worker::Window => {
                self.browser.queue_request(request);
                Ok(())
            }
        }
    }

    fn initial_listing_current(&self, initial: &InitialListing) -> bool {
        initial.path == self.browser.directory
            && self.browser.listing_identity() == Some(initial.request)
            && self.browser.choices() == initial.choices
            && self.browser.file_manager_revision() == initial.intent_revision
            && self.showing == Showing::Disk
    }

    /// Shows the home folder in place of a start folder that could not be
    /// opened. A name chosen for a folder that could not be opened is not
    /// carried into the home folder.
    fn fallback_initial_listing(&mut self, reason: &str) {
        self.browser.fallback_to_home();
        self.retire_stale_share();
        self.suggested.clear();
        self.following_name = None;
        self.name.set(String::new());
        self.browser.say(crate::localization::format_with_detail(
            "chooser.fallback",
            &[("reason", reason)],
            "The folder could not be opened. Showing your home folder instead.",
            reason,
        ));
    }

    fn say_worker_stopped(&mut self) {
        self.browser.say(crate::localization::text(
            "The file worker stopped. Close and reopen this chooser.",
        ));
    }

    pub fn worker_event(&mut self, event: crate::worker::Event) -> bool {
        use crate::worker::Event;
        if matches!(&event, Event::ListingReady(_)) {
            let initial = self
                .initial_listing
                .as_ref()
                .filter(|initial| self.initial_listing_current(initial))
                .map(|initial| initial.request);
            let changed = self.browser.worker_event(event);
            if let Some(request) = initial {
                if let Some(outcome) = self.browser.file_manager_listing_outcome(request) {
                    let reason = outcome.err().map(str::to_owned);
                    self.initial_listing = None;
                    if let Some(reason) = reason {
                        self.fallback_initial_listing(&reason);
                        return true;
                    }
                }
            }
            return changed | self.retire_stale_share();
        }
        if let Event::DirectoryListed {
            request,
            path,
            entries,
        } = &event
        {
            let fallback = self
                .initial_listing
                .as_ref()
                .filter(|initial| {
                    initial.request == *request
                        && initial.path == *path
                        && self.browser.reading_directory()
                        && self.initial_listing_current(initial)
                })
                .and_then(|_| entries.as_ref().err().cloned());
            if self
                .initial_listing
                .as_ref()
                .is_some_and(|initial| initial.request == *request)
            {
                self.initial_listing = None;
            }
            let changed = self.browser.worker_event(event);
            if let Some(reason) = fallback {
                self.fallback_initial_listing(&reason);
                return true;
            }
            return changed | self.retire_stale_share();
        }
        match event {
            Event::WorkerStopped(source) => {
                if source != crate::worker::WorkerSource::MainListing {
                    self.stop_checking_replacements();
                }
                // The file worker answers destination checks and the router
                // carries them there: either stopping means no answer comes.
                if matches!(
                    source,
                    crate::worker::WorkerSource::File | crate::worker::WorkerSource::Router
                ) {
                    self.inspecting = None;
                }
                self.browser.worker_stopped(source);
                true
            }
            Event::RequestUndelivered(request)
                if matches!(request.as_ref(), crate::app::Request::InspectReplacements { request, .. }
                    if self.checking_replacements.as_ref().is_some_and(|checking| checking.request == *request)) =>
            {
                self.stop_checking_replacements();
                self.say_worker_stopped();
                true
            }
            Event::RequestUndelivered(request)
                if matches!(request.as_ref(), crate::app::Request::InspectOwnedPath { request, .. }
                    if self.inspecting.as_ref().is_some_and(|inspecting| inspecting.request == *request)) =>
            {
                self.inspecting = None;
                self.say_worker_stopped();
                true
            }
            Event::ReplacementsInspected {
                request,
                folder,
                existing,
            } => {
                self.finish_listing_choice();
                self.invalidate_changed_replacement_choice();
                if self.checking_replacements.as_ref().is_some_and(|checking| {
                    checking.request == request && checking.folder == folder
                }) {
                    self.stop_checking_replacements();
                    self.browser.notice.clear();
                    match existing {
                        Ok(existing) if existing.is_empty() => {
                            self.outcome = Some(Outcome::Chose(Chosen::Path(folder)));
                        }
                        Ok(existing) => self.ask_to_replace(folder, existing),
                        Err(reason) => self.browser.say(reason),
                    }
                }
                true
            }
            Event::OwnedPathInspected {
                request,
                path,
                exists,
                directory,
            } => {
                self.retire_changed_inspection();
                let asked = self
                    .inspecting
                    .take_if(|inspecting| inspecting.request == request && inspecting.path == path);
                if let Some(Inspecting { choice, .. }) = asked {
                    if self.would_choose() == Some(Chosen::Path(choice.clone())) {
                        match exists {
                            Ok(true) if directory => self.go_to_named_folder(&path),
                            // The name as typed is no folder: the destination
                            // itself is looked at next.
                            Ok(_) if path != choice => self.inspect(choice.clone(), choice),
                            Ok(true) => {
                                self.question = Some(Question::Replace(Replacing::one(path)));
                                self.recompute_layout();
                            }
                            Ok(false) => self.outcome = Some(Outcome::Chose(Chosen::Path(path))),
                            Err(error) => self.browser.say(&error),
                        }
                    }
                }
                true
            }
            event => {
                let changed = self.browser.worker_event(event);
                changed | self.retire_stale_share()
            }
        }
    }

    pub fn take_outcome(&mut self) -> Option<Outcome> {
        self.finish_listing_choice();
        self.outcome.take()
    }

    #[must_use]
    pub const fn layout(&self) -> &layout::Layout {
        &self.laid_out
    }

    #[must_use]
    pub fn hovered(&self) -> Option<Target> {
        let (x, y) = self.pointer?;
        if self
            .retry_guard
            .blocked_at(self.browser.control_now(), |rect| {
                rect.holds(f64::from(x), f64::from(y))
            })
        {
            return None;
        }
        self.laid_out
            .target(f64::from(x), f64::from(y))
            .filter(|target| match target {
                Target::Item(index) => self.item_available(*index),
                Target::PlaceRetry => self.retry_enabled(),
                _ => true,
            })
    }

    #[must_use]
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        let target = self.hovered()?;
        if target == Target::Browser {
            let (x, y) = self.pointer?;
            let over_source = self
                .laid_out
                .sources
                .first()
                .is_some_and(|source| source.holds(f64::from(x), f64::from(y)));
            if !over_source && self.showing_place().is_none() {
                return self.browser.hovered_button_state();
            }
        }
        let enabled = match target {
            Target::Browser
            | Target::Place(_)
            | Target::Filter(_)
            | Target::FilterBox
            | Target::FilterOption(_)
            | Target::Cancel => true,
            Target::PlaceRetry => self.retry_enabled(),
            Target::PlaceCopy => {
                self.place_state()
                    .is_some_and(|state| state.status.is_some())
                    && self
                        .retry_guard
                        .enabled(&Target::PlaceCopy, self.browser.control_now())
            }
            Target::Confirm => self.confirm_enabled(),
            Target::Item(_)
            | Target::PlaceScrollbar
            | Target::NameField
            | Target::FilterList
            | Target::Scrim => return None,
        };
        Some(self.press.state(&target, Some(&target), enabled))
    }

    /// Returns the active cursor shape, including resize arrows over or while dragging the
    /// browser's sidebar divider; prefer this over `Chooser::hovered_button_state`.
    #[must_use]
    pub fn cursor(&self) -> seeddesk_app_ui::CursorShape {
        if let Some(divider) = self.browser.divider_cursor() {
            return divider;
        }
        if self.hovered() == Some(Target::Browser)
            && self.showing_place().is_none()
            && self.browser.over_column_divider()
        {
            return seeddesk_app_ui::CursorShape::ColumnResize;
        }
        seeddesk_app_ui::CursorShape::for_button(self.hovered_button_state())
    }

    /// Updates the pointer position and returns `true` if hover state changed and a redraw is
    /// needed.
    pub fn pointer_moved(&mut self, at: Option<(i32, i32)>) -> bool {
        self.move_pointer(at) != Damage::Nothing
    }

    /// [`Self::pointer_moved`], answering what of the panel looks different: a
    /// pointer going from row to row of the browser repaints those two rows.
    pub fn move_pointer(&mut self, at: Option<(i32, i32)>) -> Damage {
        if self.pointer == at {
            return Damage::Nothing;
        }
        let whole = |redraw: bool| {
            if redraw {
                Damage::Everything
            } else {
                Damage::Nothing
            }
        };
        // The browser answers for what is lit in it, and behind the panel
        // nothing ever is.
        let lit = |panel: &Self| {
            panel
                .hovered()
                .filter(|target| !matches!(target, Target::Browser | Target::Scrim))
        };
        let before = lit(self);
        self.pointer = at;
        let mut moved = whole(before != lit(self));
        if let Some(Target::FilterOption(index)) = self.hovered() {
            moved = moved.with(whole(self.filter_list.highlight(index, self.filters.len())));
        }
        if self.showing_place().is_some() {
            if let Some((x, y)) = at {
                if self.place_scroll.drag(
                    self.laid_out.place_bar,
                    f64::from(x),
                    f64::from(y),
                    self.laid_out.place_extent,
                ) {
                    self.finish_place_scroll();
                    moved = Damage::Everything;
                }
            } else {
                moved = moved.with(whole(self.place_scroll.release()));
            }
        }
        match (at, self.showing_place()) {
            // Keep forwarding pointer moves to the browser even outside its bounds while the
            // sidebar divider or a browser press is held, so row drags and held scrollbars/dividers
            // track until release.
            (Some((x, y)), None)
                if (self.laid_out.browser.holds(f64::from(x), f64::from(y))
                    && !self.filter_list_holds(f64::from(x), f64::from(y)))
                    || self.browser.sidebar_split.is_held()
                    || self.press.armed() == Some(&Target::Browser) =>
            {
                moved = moved.with(self.browser.move_pointer(f64::from(x), f64::from(y)));
                if self.question_stands() {
                    // Behind an in-panel question the divider is out of
                    // reach, so it is not lit as though it could be held.
                    moved = moved.with(whole(self.browser.sidebar_split.leave()));
                }
            }
            _ => {
                moved = moved.with(whole(self.browser.sidebar_split.leave()));
                if self.browser.pointer.is_some() {
                    moved = moved.with(self.browser.leave_pointer());
                }
            }
        }
        moved.with(whole(self.settle_place()))
    }

    pub fn pointer_left(&mut self) -> bool {
        self.leave_pointer() != Damage::Nothing
    }

    /// The pointer left the panel, answered like [`Self::move_pointer`].
    pub fn leave_pointer(&mut self) -> Damage {
        let panel = self.move_pointer(None);
        panel.with(self.browser.leave_pointer())
    }

    pub fn call_it(&mut self, heading: impl Into<String>, verb: impl Into<String>) {
        self.heading = Some(heading.into());
        self.verb = Some(verb.into());
        self.browser.look_confirm = look_confirm(self.purpose, self.verb());
    }

    #[must_use]
    pub fn heading(&self) -> &str {
        self.heading
            .as_deref()
            .unwrap_or_else(|| self.purpose.title())
    }

    #[must_use]
    pub fn verb(&self) -> &str {
        self.verb.as_deref().unwrap_or_else(|| self.purpose.verb())
    }

    /// The primary button's current label. While an in-panel question stands,
    /// this names its confirming action instead of repeating the panel's verb.
    #[must_use]
    pub fn action_label(&self) -> &str {
        match &self.question {
            Some(Question::Replace(_)) => crate::localization::text("Replace"),
            Some(Question::Share(_)) => crate::localization::text("Share folder"),
            None => self.verb(),
        }
    }

    #[must_use]
    pub fn cancellation_label(&self) -> &str {
        match &self.question {
            Some(Question::Replace(_)) => crate::localization::text("Keep existing"),
            Some(Question::Share(_)) => crate::localization::text("Choose another folder"),
            None => crate::localization::text("Cancel"),
        }
    }

    #[must_use]
    pub fn replacement_title(&self) -> &'static str {
        match &self.question {
            Some(Question::Share(_)) => crate::localization::text("Share this folder?"),
            Some(Question::Replace(replacing)) if replacing.existing.len() > 1 => {
                crate::localization::text("Replace existing files?")
            }
            _ => crate::localization::text("Replace existing file?"),
        }
    }

    /// Consequence beneath the existing file or shared folder name; folder-target writes name the
    /// chosen folder because the person chose it, not the individual file names.
    #[must_use]
    pub fn replacement_detail(&self) -> String {
        if matches!(&self.question, Some(Question::Share(_))) {
            return crate::localization::text(
                "The program that asks can read everything in it from now on.",
            )
            .to_owned();
        }
        let Some(Question::Replace(replacing)) = self
            .question
            .as_ref()
            .filter(|question| matches!(question, Question::Replace(r) if r.inside()))
        else {
            return crate::localization::text("Its current contents will be overwritten.")
                .to_owned();
        };
        let place = files::display_name(&replacing.answer);
        if replacing.existing.len() == 1 {
            crate::localization::format_with_detail(
                "chooser.replace.one",
                &[("place", &place)],
                "Replace the existing file?",
                &place,
            )
        } else {
            crate::localization::format_with_detail(
                "chooser.replace.many",
                &[("place", &place)],
                "Replace the existing files?",
                &place,
            )
        }
    }

    fn question_dialog_width() -> i32 {
        seeddesk_ui::appearance::metric(480)
    }

    fn share_line_width(&self, panel: Rect) -> i32 {
        let style = crate::dialog::DialogStyle::standard();
        let width = Self::question_dialog_width();
        if panel.is_empty() {
            (width - style.padding * 2).max(1)
        } else {
            crate::dialog::content_width(panel, width, &style).max(1)
        }
    }

    fn replacement_message_in(&self, panel: Rect) -> String {
        if let Some(Question::Share(share)) = &self.question {
            let style = crate::dialog::DialogStyle::standard();
            let width = self.share_line_width(panel);
            let fit = |raw: &str| {
                let single_line = crate::hidden_characters::on_one_line(raw);
                self.browser
                    .text
                    .ellipsize(&single_line, style.text_size, width)
            };
            let name = fit(&files::display_name(&share.folder));
            let detail = self.replacement_detail();
            return match share.folder.parent().map(Self::within_label) {
                Some(within) => format!("{name}\n{}\n{detail}", fit(&within)),
                None => format!("{name}\n{detail}"),
            };
        }
        match self.replacement_name() {
            Some(name) => format!("{name}\n{}", self.replacement_detail()),
            None => self.replacement_detail(),
        }
    }

    #[must_use]
    pub fn replacement_message(&self) -> String {
        self.replacement_message_in(self.laid_out.panel)
    }

    #[must_use]
    pub fn replacement_answers(&self) -> [crate::dialog::Button<'_>; 2] {
        match &self.question {
            Some(Question::Share(_)) => [
                crate::dialog::Button::primary(self.cancellation_label()),
                crate::dialog::Button::plain(self.action_label()),
            ],
            _ => [
                crate::dialog::Button::plain(self.cancellation_label()),
                crate::dialog::Button::danger(self.action_label()),
            ],
        }
    }

    #[must_use]
    pub fn replacement_spec<'a>(
        &'a self,
        message: &'a str,
        answers: &'a [crate::dialog::Button<'a>],
    ) -> crate::dialog::Spec<'a> {
        crate::dialog::Spec::new(self.replacement_title(), message, answers)
            .width(Self::question_dialog_width())
            .focused(self.question_focused())
    }

    pub(crate) fn with_replacement_spec_in<R>(
        &self,
        panel: Rect,
        run: impl FnOnce(&crate::dialog::Spec<'_>) -> R,
    ) -> R {
        let message = self.replacement_message_in(panel);
        let answers = self.replacement_answers();
        run(&self.replacement_spec(&message, &answers))
    }

    pub(crate) fn with_replacement_spec<R>(
        &self,
        run: impl FnOnce(&crate::dialog::Spec<'_>) -> R,
    ) -> R {
        self.with_replacement_spec_in(self.laid_out.panel, run)
    }

    pub(crate) fn source_target(index: usize) -> Target {
        if index == 0 {
            Target::Browser
        } else {
            Target::Place(index - 1)
        }
    }

    pub(crate) fn source_label(&self, index: usize) -> String {
        if index == 0 {
            crate::localization::text("Files").to_owned()
        } else {
            self.places()[index - 1].label.clone()
        }
    }

    pub(crate) fn place_copy_enabled(&self) -> bool {
        self.retry_guard
            .enabled(&Target::PlaceCopy, self.browser.control_now())
    }

    /// The existing destination or shared folder as the short name a person
    /// chose, or how many replaced files there are when there are several.
    #[must_use]
    pub fn replacement_name(&self) -> Option<String> {
        match self.question.as_ref()? {
            Question::Replace(replacing) => Some(match replacing.existing.as_slice() {
                [only] => files::display_name(only),
                several => crate::localization::plural("chooser.files", several.len() as u64, &[]),
            }),
            Question::Share(share) => Some(files::display_name(&share.folder)),
        }
    }

    /// Restricts offered file kinds (most wanted first); the first filter is selected initially and
    /// supplies the default extension for untyped Save names.
    pub fn offer(&mut self, filters: Vec<files::Filter>) {
        if filters.is_empty() {
            return;
        }
        self.filters = filters;
        self.active_filter = 0;
        self.close_filter_list();
        self.browser.show_only(self.filters[0].clone());
    }

    /// Offer one place of the app's own, listed in the sidebar under the
    /// directories.
    pub fn offer_place(&mut self, place: Place) {
        self.place_states.push(PlaceState::default());
        self.places.push(place);
    }

    /// Replace only this reserved place. A protected list retains its rows;
    /// removed items lose authority immediately and never acquire it mid-hover.
    pub fn update_place(&mut self, index: usize, place: Place) {
        self.settle_place();
        let Some(state) = self.place_states.get_mut(index) else {
            return;
        };
        if let Some(place) = state.stable.offer(place) {
            self.apply_place(index, place);
        } else {
            let live = state.stable.pending().expect("deferred place");
            state.removed.extend(
                self.places[index]
                    .items
                    .iter()
                    .filter(|shown| !live.items.iter().any(|item| item.id == shown.id))
                    .map(|item| item.id.clone()),
            );
        }
        self.lay_out(self.laid_out.window);
    }

    fn apply_place(&mut self, index: usize, place: Place) {
        if self.showing == Showing::Place(index) {
            let selected = self
                .selected_item
                .and_then(|selected| self.places[index].items.get(selected))
                .map(|item| item.id.clone());
            self.selected_item = selected
                .and_then(|id| place.items.iter().position(|item| item.id == id))
                .or_else(|| {
                    (self.places[index].items.is_empty() && !place.items.is_empty()).then_some(0)
                });
        }
        self.place_states[index].unavailable.clear();
        self.place_states[index].removed.clear();
        self.places[index] = place;
    }

    fn settle_place(&mut self) -> bool {
        let showing = self.showing_place();
        let over = self
            .pointer
            .is_some_and(|(x, y)| self.laid_out.place_area.holds(f64::from(x), f64::from(y)));
        let mut ready = Vec::new();
        for (index, state) in self.place_states.iter_mut().enumerate() {
            if let Some(place) = state.stable.pointer(showing == Some(index) && over) {
                ready.push((index, place));
            }
            if !state.stable.protected() {
                state.unavailable.clear();
                state.removed.clear();
            }
        }
        let changed = !ready.is_empty();
        for (index, place) in ready {
            self.apply_place(index, place);
        }
        if changed {
            self.lay_out(self.laid_out.window);
        }
        changed
    }

    pub fn set_place_status(&mut self, label: &str, text: Option<String>, retry: bool) {
        if let Some(index) = self.places.iter().position(|place| place.label == label) {
            let state = &mut self.place_states[index];
            state.reserved |= text.is_some();
            if text.is_none() && state.remove_strip_after_retry {
                state.reserved = false;
                state.remove_strip_after_retry = false;
            }
            state.status = text;
            state.retry = retry;
            self.lay_out(self.laid_out.window);
        }
    }
    pub fn set_place_busy(&mut self, label: &str, busy: bool) {
        if let Some(index) = self.places.iter().position(|place| place.label == label) {
            let state = &mut self.place_states[index];
            state.busy = busy;
            if busy && state.stable.protected() {
                state
                    .unavailable
                    .extend(self.places[index].items.iter().map(|item| item.id.clone()));
            }
        }
    }
    pub fn take_place_retry(&mut self) -> Option<String> {
        self.place_retry.take()
    }
    fn place_state(&self) -> Option<&PlaceState> {
        self.place_states.get(self.showing_place()?)
    }
    /// Only a newer result's confirmed removal changes the row's words.
    /// A row held inactive by checking keeps its name until the list settles.
    pub(crate) fn item_label(&self, index: usize) -> Option<String> {
        let item = self.items().get(index)?;
        let gone = self.place_state().is_some_and(|state| {
            state.removed.contains(&item.id)
                || state
                    .stable
                    .pending()
                    .is_some_and(|place| !place.items.iter().any(|live| live.id == item.id))
        });
        Some(if gone {
            crate::localization::format_with_detail(
                "chooser.unavailable",
                &[("item", &item.label)],
                "Unavailable",
                &item.label,
            )
        } else {
            item.label.clone()
        })
    }
    pub(crate) fn item_available(&self, index: usize) -> bool {
        let Some(item) = self.items().get(index) else {
            return false;
        };
        self.place_state().is_none_or(|state| {
            !state.busy
                && !state.unavailable.contains(&item.id)
                && !state.removed.contains(&item.id)
                && state
                    .stable
                    .pending()
                    .is_none_or(|place| place.items.iter().any(|live| live.id == item.id))
        })
    }
    pub(crate) fn retry_enabled(&self) -> bool {
        self.retry_available()
            && self
                .retry_guard
                .enabled(&Target::PlaceRetry, self.browser.control_now())
    }
    fn retry_available(&self) -> bool {
        self.place_state()
            .is_some_and(|state| state.retry && !state.busy)
    }
    fn request_place_retry(&mut self) {
        if self.retry_available() {
            let index = self.showing_place().expect("retry belongs to place");
            self.place_retry = Some(self.places[index].label.clone());
            self.place_states[index].remove_strip_after_retry = true;
            self.place_states[index].busy = true;
            self.place_states[index].retry = false;
            self.retry_focused = false;
        }
    }
    pub fn place_wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        [self.retry_guard.wait(now), self.browser.status_wait(now)]
            .into_iter()
            .flatten()
            .min()
    }

    #[must_use]
    pub fn places(&self) -> &[Place] {
        &self.places
    }

    #[must_use]
    pub const fn purpose(&self) -> Purpose {
        self.purpose
    }

    #[must_use]
    pub fn filters(&self) -> &[files::Filter] {
        &self.filters
    }

    #[must_use]
    pub const fn active_filter(&self) -> usize {
        self.active_filter
    }

    #[must_use]
    pub const fn showing_place(&self) -> Option<usize> {
        match self.showing {
            Showing::Place(index) => Some(index),
            Showing::Disk => None,
        }
    }

    #[must_use]
    pub const fn selected_item(&self) -> Option<usize> {
        self.selected_item
    }

    /// Whether typing goes into the name field just now.
    #[must_use]
    pub const fn name_has_keys(&self) -> bool {
        self.naming && !self.keys_elsewhere && !self.filter_has_keys()
    }

    /// Whether the list of filters has the keys, open or closed.
    #[must_use]
    pub const fn filter_has_keys(&self) -> bool {
        self.filter_focused || self.filter_list.is_open()
    }

    /// Whether the list of filters stands open, so that the next press
    /// belongs to it wherever it falls.
    #[must_use]
    pub const fn filter_list_open(&self) -> bool {
        self.laid_out.filter_options.is_some()
    }

    /// Whether a point lies on the open list of filters.
    #[must_use]
    pub fn filter_list_holds(&self, x: f64, y: f64) -> bool {
        self.laid_out
            .filter_options
            .is_some_and(|list| list.frame.holds(x, y))
    }

    fn close_filter_list(&mut self) -> bool {
        self.laid_out.filter_options = None;
        self.filter_wheel.reset_wheel();
        self.filter_list.close()
    }

    fn open_filter_list(&mut self) {
        let count = self.filters.len();
        // How far it scrolls to the chosen filter depends on how many rows it
        // has room for, which is known once it stands somewhere.
        self.filter_list.open(self.active_filter, count, count);
        if let Some(list) = layout::filter_options(self, &self.laid_out) {
            self.filter_list.open(self.active_filter, count, list.rows);
        }
        self.place_filter_list();
    }

    fn place_filter_list(&mut self) {
        self.laid_out.filter_options = layout::filter_options(self, &self.laid_out);
    }

    /// A key for the list of filters, and whether it was one. Enter and
    /// Escape belong to it only while it is open.
    fn filter_key(
        &mut self,
        key: Key,
        modifiers: seeddesk_ui::TextFieldModifiers,
        typed: Option<&str>,
    ) -> bool {
        let (key, typed) = match key {
            Key::Space => (Key::Character, Some(" ")),
            key => (key, typed),
        };
        if let Some(list) = self.laid_out.filter_options {
            if let Some(meant) = crate::combobox::key(key, typed) {
                let response = self.filter_list.key(meant, list.count(), list.rows);
                if let crate::combobox::Response::Chosen(index) = response {
                    self.use_filter(index);
                }
                self.place_filter_list();
                return true;
            }
            self.close_filter_list();
        }
        if !self.filter_focused || modifiers.control || modifiers.alt {
            return false;
        }
        match key {
            Key::Down | Key::Right => self.use_filter(self.active_filter + 1),
            Key::Up | Key::Left => self.use_filter(self.active_filter.saturating_sub(1)),
            Key::Character if typed == Some(" ") => self.open_filter_list(),
            // Nothing typed here may reach the files or the name behind.
            Key::Character
            | Key::Backspace
            | Key::Delete
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown => {}
            _ => return false,
        }
        true
    }

    fn tab_stops(&self) -> Vec<TabStop> {
        let mut stops = Vec::new();
        if self.purpose.names_a_file() {
            stops.push(TabStop::Name);
        }
        stops.push(TabStop::Files);
        if self.place_state().is_some_and(|state| state.retry) {
            stops.push(TabStop::Retry);
        }
        if !self.laid_out.filter_box.is_empty() {
            stops.push(TabStop::Filter);
        }
        stops
    }

    fn tab_stop(&self) -> TabStop {
        if self.filter_focused {
            TabStop::Filter
        } else if self.retry_focused {
            TabStop::Retry
        } else if self.naming {
            TabStop::Name
        } else {
            TabStop::Files
        }
    }

    fn stand_on(&mut self, stop: TabStop) {
        self.filter_focused = stop == TabStop::Filter;
        self.retry_focused = stop == TabStop::Retry;
        match stop {
            TabStop::Name => self.naming = true,
            TabStop::Files => self.naming = false,
            // Enter goes on meaning what it meant in the name or the files.
            TabStop::Retry | TabStop::Filter => {}
        }
    }

    /// Tab, or Shift+Tab: to the next place in the panel that takes keys.
    /// False at the last one, for a host with more to walk to.
    pub fn step_by_tab(&mut self, backwards: bool) -> bool {
        self.close_filter_list();
        let stops = self.tab_stops();
        let at = stops
            .iter()
            .position(|stop| *stop == self.tab_stop())
            .unwrap_or(0);
        let next = if backwards {
            at.checked_sub(1)
        } else {
            Some(at + 1)
        };
        match next.and_then(|next| stops.get(next)) {
            Some(stop) => {
                self.stand_on(*stop);
                true
            }
            None => false,
        }
    }

    /// Tab, or Shift+Tab, comes into the panel from what stands beside it.
    pub fn enter_by_tab(&mut self, backwards: bool) {
        let stops = self.tab_stops();
        if let Some(stop) = if backwards {
            stops.last()
        } else {
            stops.first()
        } {
            self.stand_on(*stop);
        }
    }

    /// The keys went to something the host added.
    pub fn give_up_keys(&mut self) {
        self.close_filter_list();
        self.filter_focused = false;
        self.retry_focused = false;
    }

    /// Whether the name field has the keys rather than the browser.
    #[must_use]
    pub const fn naming(&self) -> bool {
        self.naming
    }

    /// Suggest the name a **Save as** opens with. Given the filter's own
    /// extension when it has none of the ones offered.
    pub fn suggest(&mut self, name: &str) {
        self.following_name = None;
        name.clone_into(&mut self.suggested);
        let suggested = self.filters[self.active_filter].ended_the_right_way(name);
        self.name.set(suggested);
        self.name.select_all();
    }

    /// Where the name field points exactly as typed: a folder pasted or
    /// typed there is where the file should go rather than what it should be
    /// called. Whether it is one is the file worker's to answer.
    fn named_path(&self) -> Option<PathBuf> {
        let typed = self.name.text().trim();
        if typed.is_empty() {
            return None;
        }
        let path = self
            .browser
            .directory
            .join(crate::app::expand_home(typed, &self.browser.home));
        (!self.browser.remote.projected(&path)).then_some(path)
    }

    /// Ask the file worker about `path` on behalf of the destination
    /// `choice`; the question holds the Save button while `choice` is the
    /// choice.
    fn inspect(&mut self, path: PathBuf, choice: PathBuf) {
        let request = crate::app::allocate_listing_request();
        self.inspecting = Some(Inspecting {
            request,
            path: path.clone(),
            choice,
        });
        if self
            .send_to_worker(crate::app::Request::InspectOwnedPath { request, path })
            .is_err()
        {
            self.inspecting = None;
            self.say_worker_stopped();
        }
    }

    fn go_to_named_folder(&mut self, folder: &Path) {
        self.browser.go(folder);
        let name = if self.suggested.is_empty() {
            String::new()
        } else {
            self.filters[self.active_filter].ended_the_right_way(&self.suggested)
        };
        self.name.set(name);
        self.name.select_all();
    }

    pub fn use_filter(&mut self, index: usize) {
        if index >= self.filters.len() || index == self.active_filter {
            return;
        }
        let previous = self.filters[self.active_filter].clone();
        self.active_filter = index;
        self.browser.show_only(self.filters[index].clone());
        if self.purpose.names_a_file() && !self.name.is_empty() {
            let renamed = self.filters[index].renamed_from(&previous, self.name.text());
            if renamed != self.name.text() {
                self.name.set(renamed);
            }
        }
    }

    fn reset_place_view(&mut self) {
        self.initial_listing = None;
        for state in &mut self.place_states {
            state.stable.release();
        }
        self.retry_guard.reset();
        self.retry_focused = false;
        self.place_reveal = false;
        self.place_scroll.reset();
        self.place_scroll.release();
    }

    fn finish_place_scroll(&mut self) {
        self.press.cancel();
        self.lay_out(self.laid_out.window);
    }

    pub fn show_disk(&mut self) {
        self.reset_place_view();
        self.showing = Showing::Disk;
        self.selected_item = None;
    }

    pub fn show_place(&mut self, index: usize) {
        self.cancel_listing_choice();
        if self.browser.searching() {
            self.browser.leave_file_search();
        }
        if index >= self.places.len() {
            return;
        }
        self.reset_place_view();
        self.showing = Showing::Place(index);
        self.selected_item = (!self.places[index].items.is_empty()).then_some(0);
    }

    #[must_use]
    pub fn items(&self) -> &[Item] {
        match self.showing {
            Showing::Place(index) => self
                .places
                .get(index)
                .map_or(&[][..], |place| place.items.as_slice()),
            Showing::Disk => &[],
        }
    }

    pub fn select_item(&mut self, index: usize) {
        if index < self.items().len() {
            self.selected_item = Some(index);
            self.place_reveal = true;
            if !self.laid_out.window.is_empty() {
                self.lay_out(self.laid_out.window);
            }
        }
    }

    /// Whether any in-panel question (overwrite or folder-share confirmation)
    /// stands in front of the browser and controls.
    #[must_use]
    pub const fn question_stands(&self) -> bool {
        self.question.is_some()
    }

    pub(crate) const fn confirming_folder_share(&self) -> bool {
        matches!(self.question, Some(Question::Share(_)))
    }

    pub(crate) const fn question_focused(&self) -> Option<usize> {
        match &self.question {
            Some(Question::Share(share)) => Some(share.focused),
            _ => None,
        }
    }

    /// Whether the panel is waiting to be told it may replace what is
    /// already there, and what it answers with once it is: the file a
    /// **Save as** names, or the folder a set of files is written into.
    #[must_use]
    pub fn replacing(&self) -> Option<&Path> {
        match &self.question {
            Some(Question::Replace(replacing)) => Some(replacing.answer.as_path()),
            _ => None,
        }
    }

    /// The exact files agreeing to the standing overwrite question replaces.
    /// Empty when no overwrite question stands.
    #[must_use]
    pub fn replacing_files(&self) -> &[PathBuf] {
        match &self.question {
            Some(Question::Replace(replacing)) => replacing.existing.as_slice(),
            _ => &[],
        }
    }

    /// Prompt to replace `existing` files before answering `Chosen::Path(answer)` (used by apps
    /// writing multiple files into a chosen folder; Save As prompts on its own). No-op if
    /// `existing` is empty.
    pub fn ask_to_replace(&mut self, answer: PathBuf, existing: Vec<PathBuf>) {
        if existing.is_empty() {
            return;
        }
        self.question = Some(Question::Replace(Replacing { answer, existing }));
        // The question is modal at once, not one frame later, as when the
        // panel asks it itself.
        let window = self.laid_out.window;
        self.lay_out(window);
    }

    pub fn answer_replace(&mut self, replace: bool) -> Outcome {
        self.finish_listing_choice();
        let Some(Question::Replace(Replacing { answer: path, .. })) = self
            .question
            .take_if(|question| matches!(question, Question::Replace(_)))
        else {
            return Outcome::Nothing;
        };
        // Relayout immediately so a fast second click cannot hit the old Save button before the
        // next frame.
        let window = self.laid_out.window;
        self.lay_out(window);
        if replace && !(self.purpose == Purpose::Save && self.browser.remote.projected(&path)) {
            Outcome::Chose(Chosen::Path(path))
        } else {
            Outcome::Nothing
        }
    }

    /// Answer the folder-share confirmation question. Agreeing finishes the
    /// panel directly without re-entering the folder check.
    pub fn answer_share(&mut self, share: bool) -> Outcome {
        self.finish_listing_choice();
        self.retire_stale_share();
        let Some(Question::Share(Sharing { answer, .. })) = self
            .question
            .take_if(|question| matches!(question, Question::Share(_)))
        else {
            return Outcome::Nothing;
        };
        if !share {
            drop(self.gathered.take());
        }
        self.recompute_layout();
        if share {
            Outcome::Chose(Chosen::Path(answer))
        } else {
            Outcome::Nothing
        }
    }

    /// What the panel would choose right now, without asking to replace
    /// anything. Nothing when there is no answer to give.
    #[must_use]
    pub fn would_choose(&self) -> Option<Chosen> {
        if self.browser.dialog.is_some() {
            return None;
        }
        self.displayed_choice()
    }

    // The footer keeps describing the same selection during an inline edit.
    // Only would_choose can supply an answer to the caller.
    fn displayed_choice(&self) -> Option<Chosen> {
        if self.browser.network.panel_open()
            || (self.browser.dialog.is_some() && !self.browser.renaming())
            || self.browser.exit
        {
            return None;
        }
        if self.showing == Showing::Disk
            && self.purpose == Purpose::Save
            && self.browser.projected_root()
        {
            return None;
        }
        if let Showing::Place(place) = self.showing {
            let index = self.selected_item?;
            if !self.item_available(index) {
                return None;
            }
            let item = self.places.get(place)?.items.get(index)?;
            return Some(Chosen::Item {
                place,
                id: item.id.clone(),
            });
        }
        if self.several_where_one_is_asked() {
            return None;
        }
        if self.purpose == Purpose::Folder && self.listing_folder_pending() {
            return None;
        }
        if self.purpose.names_a_file() {
            if self.browser.searching() {
                let entry = self.browser.chosen_selection()?;
                return (!entry.is_directory() && self.name.text() == entry.name)
                    .then(|| Chosen::Path(entry.path.clone()));
            }
            // Must stay in sync with confine_save_suggestions in seeddesk-desktop's
            // file_chooser.rs.
            let typed = self.name.text().trim();
            if typed.is_empty() {
                return None;
            }
            let named = self.filters[self.active_filter].ended_the_right_way(typed);
            // `~` means the home folder here as it does in Open's field and
            // the address bar, rather than a folder called `~` in this one.
            let path = self
                .browser
                .directory
                .join(crate::app::expand_home(&named, &self.browser.home));
            return (!self.browser.remote.projected(&path)).then_some(Chosen::Path(path));
        }
        if self.purpose.names_a_folder() {
            // Use an explicitly chosen folder row if any, otherwise the current directory; ignoring
            // auto-highlighted first rows prevents saving into an unintended subfolder on
            // navigation.
            let selected_folder = if self.browser.uses_listing_model() {
                if self.listing_answer_count().is_some_and(|count| count > 0) {
                    // When count > 0, return None rather than falling back to the current folder if
                    // the representative is unavailable.
                    return self
                        .browser
                        .listing_selected_directory()
                        .map(|entry| Chosen::Path(entry.path.clone()));
                }
                None
            } else if self.browser.selection_was_chosen() {
                self.browser.selections().find(|entry| entry.is_directory())
            } else {
                None
            };
            if let Some(entry) = selected_folder {
                return Some(Chosen::Path(entry.path.clone()));
            }
            return (!self.browser.searching()
                && (!self.browser.projected_root()
                    || self.browser.remote_readable_path(&self.browser.directory)))
            .then(|| Chosen::Path(self.browser.directory.clone()));
        }
        // Open, like Folder, answers only a row the person chose: arriving
        // somewhere highlights a row of its own accord, which is no choice.
        if !self.browser.selection_was_chosen() {
            return None;
        }
        let entry = self.browser.selection()?;
        (entry.kind != files::Kind::Directory
            && entry.facts_known()
            && self.browser.remote_readable_path(&entry.path)
            && self.projected_file_allowed(entry))
        .then(|| Chosen::Path(entry.path.clone()))
    }

    fn listing_folder_pending(&self) -> bool {
        self.browser.uses_listing_model()
            && (self.browser.listing_selection_pending() || self.browser.reading_directory())
    }

    fn projected_file_allowed(&self, entry: &files::Entry) -> bool {
        !self.browser.remote.projected(&entry.path)
            || (entry.kind == files::Kind::File && !entry.link)
    }

    fn path_filter(&self) -> PathFilter {
        if self.purpose == Purpose::Folder {
            PathFilter::Directories
        } else {
            PathFilter::Files
        }
    }

    fn within_label(path: &Path) -> String {
        let display = path.display().to_string();
        crate::localization::format_with_detail(
            "chooser.within",
            &[("path", &display)],
            "Folder",
            &display,
        )
    }

    /// The complete filesystem answer, in displayed row order. The legacy
    /// Chosen::Path answer remains its first path, for single-path callers.
    #[must_use]
    pub fn answer_paths(&self) -> Vec<PathBuf> {
        if self.browser.uses_listing_model() && self.purpose != Purpose::Save {
            return self
                .gathered
                .as_ref()
                .filter(|gathered| self.gathered_is_current(gathered))
                .and_then(|gathered| gathered.paths.clone())
                .unwrap_or_default();
        }
        if self.purpose == Purpose::Save && self.browser.projected_root() {
            return Vec::new();
        }
        if self.browser.projected_root()
            && !self.browser.remote_readable_path(&self.browser.directory)
        {
            return Vec::new();
        }
        if self.showing != Showing::Disk || self.several_where_one_is_asked() {
            return Vec::new();
        }
        if self.purpose.names_a_folder() {
            if self.browser.chosen_selection().is_some() {
                let selected: Vec<_> = self
                    .browser
                    .selections()
                    .filter(|entry| entry.is_directory())
                    .map(|entry| entry.path.clone())
                    .collect();
                if self.answers_several && !selected.is_empty() {
                    return selected;
                }
                if let Some(entry) = self
                    .browser
                    .chosen_selection()
                    .filter(|entry| entry.is_directory())
                {
                    return vec![entry.path.clone()];
                }
            }
            if self.browser.searching() {
                return Vec::new();
            }
            return vec![self.browser.directory.clone()];
        }
        if self.answers_several {
            let selected: Vec<_> = self
                .browser
                .selections()
                .filter(|entry| !entry.is_directory() && self.projected_file_allowed(entry))
                .map(|entry| entry.path.clone())
                .collect();
            if !selected.is_empty() {
                return selected;
            }
        }
        match self.would_choose() {
            Some(Chosen::Path(path)) => vec![path],
            _ => Vec::new(),
        }
    }

    /// Folder that would be chosen right now (shown beside the panel verb), or `None` while the
    /// listing is still loading, an app place is active, or the panel is not choosing a folder.
    #[must_use]
    pub fn answering_folder(&self) -> Option<PathBuf> {
        if !self.purpose.names_a_folder() {
            return None;
        }
        match self.displayed_choice()? {
            Chosen::Path(path) => Some(path),
            Chosen::Item { .. } => None,
        }
    }

    /// That folder as the panel states it: its own name, then where it is.
    /// The name comes first because a line too long for its place is
    /// shortened from the end, and the name is the half nobody can guess.
    #[must_use]
    pub fn answering_folder_words(&self) -> Option<(String, Option<String>)> {
        if self.purpose != Purpose::Folder
            || self.showing != Showing::Disk
            || self.several_where_one_is_asked()
            || self.listing_folder_pending()
        {
            return None;
        }
        let count = self.listing_answer_count().unwrap_or_else(|| {
            self.browser
                .selections()
                .filter(|entry| entry.is_directory())
                .count()
        });
        if self.answers_several && count > 1 {
            return Some((
                crate::localization::plural("chooser.folders", count as u64, &[]),
                Some(Self::within_label(&self.browser.directory)),
            ));
        }
        let folder = self.answering_folder()?;
        Some((
            files::display_name(&folder),
            folder.parent().map(Self::within_label),
        ))
    }

    /// Whether pressing the verb would go into a directory rather than
    /// choose. An **Open** panel with a directory selected has something to do
    /// even though it has nothing to answer with yet.
    #[must_use]
    pub fn opens_a_directory(&self) -> bool {
        self.showing_place().is_none()
            && !self.purpose.names_a_file()
            && !self.purpose.names_a_folder()
            && !self.several_where_one_is_asked()
            && self
                .browser
                .selection()
                .is_some_and(|entry| entry.kind == files::Kind::Directory)
    }

    fn listing_choice(&self) -> ListingChoice {
        ListingChoice {
            choices: self.browser.choices(),
            intent: self.browser.file_manager_revision(),
            showing: self.showing,
            name: self.name.text().to_owned(),
            filter: self.active_filter,
            several: self.answers_several,
            query: self.browser.listing_query(),
            directory: self.browser.directory_generation(),
        }
    }

    fn gathered_is_current(&self, gathered: &GatheredChoice) -> bool {
        gathered.choice == self.listing_choice()
            && gathered.model == self.browser.listing_model()
            && !self.browser.listing_selection_pending()
            && !self.browser.reading_directory()
            && !self.browser.exit
            && !self.confirmation_blocked
    }

    /// Exact eligible selection size, without reading off-page row payloads.
    fn listing_answer_count(&self) -> Option<usize> {
        if self.showing != Showing::Disk || self.purpose == Purpose::Save {
            return None;
        }
        if matches!(self.purpose, Purpose::Folder | Purpose::Open)
            && !self.browser.selection_was_chosen()
        {
            return Some(0);
        }
        self.browser.listing_selected_count(self.path_filter())
    }

    fn cancel_listing_choice(&mut self) {
        self.gathering = None;
        drop(self.gathered.take());
        if matches!(self.outcome, Some(Outcome::Chose(_))) {
            self.outcome = None;
        }
    }

    fn finish_listing_choice(&mut self) -> bool {
        if self.gathering.is_none() && self.gathered.is_none() {
            return false;
        }
        let current = self.listing_choice();
        let invalidated = self
            .gathered
            .as_ref()
            .is_some_and(|gathered| !self.gathered_is_current(gathered));
        if invalidated {
            drop(self.gathered.take());
            self.stop_checking_replacements();
            if self.question.take().is_some() {
                self.recompute_layout();
            }
            if matches!(self.outcome, Some(Outcome::Chose(_))) {
                self.outcome = None;
            }
        }
        let Some(choice) = self.gathering.as_ref() else {
            return invalidated;
        };
        if *choice != current || self.browser.exit || self.confirmation_blocked {
            self.cancel_listing_choice();
            // The browser's gather goes with the chooser's, so the window
            // never keeps saying it prepares a choice nobody waits for.
            self.browser.cancel_listing_paths();
            self.discard_browser_choice();
            return true;
        }
        if let Some((paths, cleanup)) = self.browser.take_listing_choice() {
            self.gathering = None;
            if !self.answers_several && self.browser.selection_count() > 1 {
                cleanup.retire(paths);
                return true;
            }
            if self.opens_a_directory() {
                let path = self.browser.selection().unwrap().path.clone();
                cleanup.retire(paths);
                self.browser.go(&path);
                return true;
            }
            if self.purpose == Purpose::Open && !self.browser.selection_was_chosen() {
                cleanup.retire(paths);
                return true;
            }
            if self.purpose == Purpose::Folder && !self.browser.selection_was_chosen() {
                cleanup.retire(paths);
                self.finish_folder_fallback();
                return true;
            }
            if let Some(first) = paths.first().cloned() {
                self.gathered = Some(GatheredChoice {
                    choice: current,
                    model: self.browser.listing_model(),
                    paths: Some(paths),
                    cleanup: Some(cleanup),
                });
                let outcome = self.finish_choice(Chosen::Path(first), false);
                if outcome != Outcome::Nothing {
                    self.outcome = Some(outcome);
                }
            } else {
                cleanup.retire(paths);
                self.finish_folder_fallback();
            }
            return true;
        }
        if !self.browser.listing_selection_pending() {
            self.gathering = None;
            return true;
        }
        invalidated
    }

    fn finish_folder_fallback(&mut self) {
        if self.purpose == Purpose::Folder {
            if let Some(chosen) = self.would_choose() {
                let outcome = self.finish_choice(chosen, false);
                if outcome != Outcome::Nothing {
                    self.outcome = Some(outcome);
                }
            }
        }
    }

    fn discard_browser_choice(&mut self) {
        if let Some((paths, cleanup)) = self.browser.take_listing_choice() {
            cleanup.retire(paths);
        }
    }

    /// Move the complete worker answer and its admitted cleanup custody into
    /// the host. The same reservation follows any converted terminal payload.
    pub fn take_retained_answer_paths(
        &mut self,
    ) -> Option<(Vec<PathBuf>, SharedContentRetirement)> {
        let mut gathered = self.gathered.take()?;
        self.gathered_is_current(&gathered).then(|| {
            (
                gathered.paths.take().expect("gathered chooser paths"),
                gathered.cleanup.take().expect("admitted chooser answer"),
            )
        })
    }

    /// Transfer the final answer to a caller that explicitly owns its paths.
    /// Window hosts use the retained form to carry cleanup through their job.
    pub fn take_answer_paths(&mut self) -> Vec<PathBuf> {
        if let Some((paths, _cleanup)) = self.take_retained_answer_paths() {
            return paths;
        }
        if self.browser.uses_listing_model() {
            Vec::new()
        } else {
            self.answer_paths()
        }
    }

    /// Trigger the confirming action; saving over an existing file pauses to prompt, exposed via
    /// [`Chooser::replacing`] and resolved with [`Chooser::answer_replace`].
    pub fn confirm(&mut self) -> Outcome {
        self.confirm_with_path(None)
    }

    fn confirm_with_path(&mut self, opened: Option<PathBuf>) -> Outcome {
        self.retire_changed_inspection();
        if opened.is_some() && self.purpose.names_a_folder() {
            self.browser
                .say(crate::localization::text("Choose a folder."));
            return Outcome::Nothing;
        }
        if self.confirm_busy()
            || (self.purpose == Purpose::Save && self.browser.listing_selection_pending())
            || self.confirmation_blocked
            || self.browser.network.panel_open()
            || self.inspecting_choice()
            || self.checking_replacements()
        {
            return Outcome::Nothing;
        }
        self.retire_stale_share();
        // Confirming answers a standing Replace prompt, whereas a folder-share prompt intentionally
        // ignores generic confirm and requires its own button, key, or palette entry.
        match &self.question {
            Some(Question::Replace(_)) => return self.answer_replace(true),
            Some(Question::Share(_)) => return Outcome::Nothing,
            None => {}
        }
        if self.showing == Showing::Disk {
            // A question the browser is asking stands in front of the panel's
            // own; finishing behind it would answer something nobody can see.
            if self.browser.dialog.is_some() {
                return Outcome::Nothing;
            }
            // If the path bar holds an unnavigated path, navigate there instead of confirming with
            // the stale listing; placing this in `confirm_with_path` covers verb, Enter, and
            // double-click.
            if self.browser.untaken_path().is_some() {
                self.browser.take_typed_path();
                return Outcome::Nothing;
            }
        }
        // A directory selected in an Open panel means "go in", not "open a
        // directory as a file", and a link not looked at yet may lead to one.
        if opened.is_none()
            && self.showing == Showing::Disk
            && !self.purpose.names_a_file()
            && !self.purpose.names_a_folder()
            && !self.browser.listing_selection_pending()
        {
            if let Some(entry) = self.browser.selection() {
                if !self.several_where_one_is_asked() && entry.kind == files::Kind::Directory {
                    let path = entry.path.clone();
                    self.browser.go(&path);
                    return Outcome::Nothing;
                }
                if entry.link && entry.facts == files::Facts::Pending {
                    let entry = entry.clone();
                    self.browser.resolve_link(&entry, true);
                    return Outcome::Nothing;
                }
            }
        }
        if opened.is_none()
            && self.showing == Showing::Disk
            && self.purpose != Purpose::Save
            && self.browser.uses_listing_model()
            && (self.browser.listing_selection_pending()
                || (!self.several_where_one_is_asked()
                    && self.listing_answer_count().is_some_and(|count| count > 0)))
        {
            let choice = self.listing_choice();
            let filter = self.path_filter();
            self.discard_browser_choice();
            if self
                .browser
                .gather_listing_paths(SelectionPurpose::Chooser, filter)
            {
                self.gathering = Some(choice);
                drop(self.gathered.take());
                return Outcome::Nothing;
            }
        }
        let explicit = opened.is_some();
        let Some(chosen) = opened.map(Chosen::Path).or_else(|| self.would_choose()) else {
            let several = self.several_where_one_is_asked();
            self.browser.say(match self.purpose {
                Purpose::Open if several => crate::localization::text("Choose one file to open."),
                Purpose::Open => crate::localization::text("Choose a file to open."),
                Purpose::Save if self.browser.searching() => {
                    crate::explorer_locale::text(
                        "Choose a file from the search results, or open a folder to save a new file there.",
                    )
                }
                Purpose::Save => crate::localization::text("Type a name to save it under."),
                Purpose::Folder if several => crate::localization::text("Choose one folder."),
                Purpose::Folder => crate::localization::text("Choose a folder."),
            });
            return Outcome::Nothing;
        };
        self.finish_choice(chosen, explicit)
    }

    fn finish_choice(&mut self, chosen: Chosen, explicit: bool) -> Outcome {
        if let Chosen::Path(path) = &chosen {
            if self.purpose.names_a_folder() {
                if let Some(folder) = self.matching_broad_folder(path) {
                    self.question = Some(Question::Share(Sharing {
                        answer: path.clone(),
                        folder,
                        shown_in: self.browser.directory.clone(),
                        focused: 0,
                    }));
                    self.recompute_layout();
                    return Outcome::Nothing;
                }
                if let Some(names) = &self.replacement_names {
                    let request = crate::app::allocate_listing_request();
                    self.checking_replacements = Some(CheckingReplacements {
                        request,
                        folder: path.clone(),
                        directory: self.browser.directory.clone(),
                    });
                    let _ = self
                        .browser
                        .notice
                        .say_owned(checking_destinations(), crate::status_line::Tone::Quiet);
                    if self
                        .send_to_worker(crate::app::Request::InspectReplacements {
                            request,
                            folder: path.clone(),
                            names: names.clone(),
                        })
                        .is_err()
                    {
                        self.stop_checking_replacements();
                        self.say_worker_stopped();
                    }
                    return Outcome::Nothing;
                }
            }
            // Always query the file worker on Save to detect existing targets or a folder path
            // pasted into the name field, navigating into the folder and restoring the suggested
            // name instead of overwriting.
            if self.purpose.names_a_file() {
                let named =
                    (self.showing == Showing::Disk && !explicit && !self.browser.searching())
                        .then(|| self.named_path())
                        .flatten()
                        .filter(|named| named != path);
                self.inspect(named.unwrap_or_else(|| path.clone()), path.clone());
                return Outcome::Nothing;
            }
        }
        Outcome::Chose(chosen)
    }

    pub fn press(&mut self) -> bool {
        self.press_with_modifiers(seeddesk_ui::TextFieldModifiers::default())
    }

    pub fn press_with_modifiers(&mut self, modifiers: seeddesk_ui::TextFieldModifiers) -> bool {
        let hovered = self.hovered();
        if self.browser.renaming() && !self.browser.network.panel_open() {
            self.press.cancel();
            return self.browser.press_with_modifiers(modifiers);
        }
        if let Some(index) = self.showing_place().filter(|_| {
            self.pointer
                .is_some_and(|(x, y)| self.laid_out.place_area.holds(f64::from(x), f64::from(y)))
        }) {
            let identity = if let Some(Target::Item(item)) = hovered {
                self.items().get(item).map(|item| item.id.clone())
            } else {
                None
            };
            self.place_states[index].stable.press(identity);
        }
        let on_filters = matches!(
            hovered,
            Some(Target::FilterBox | Target::FilterOption(_) | Target::FilterList)
        );
        if !on_filters {
            self.filter_focused = false;
            if self.close_filter_list() {
                // It only puts the list away: nothing behind it is pressed.
                self.press.cancel();
                return true;
            }
        }
        if hovered == Some(Target::PlaceScrollbar) {
            if let Some((x, y)) = self.pointer {
                self.place_scroll.press(
                    self.laid_out.place_bar,
                    f64::from(x),
                    f64::from(y),
                    self.laid_out.place_extent,
                );
                self.finish_place_scroll();
                return true;
            }
        }
        if hovered != Some(Target::Confirm) {
            self.stop_checking_replacements();
        }
        let mut changed = self.press.press(hovered);
        if hovered == Some(Target::Browser) && self.showing_place().is_none() {
            self.naming = false;
            let taken = self.browser.press_with_modifiers(modifiers);
            if !taken && self.browser.dialog.is_some() {
                // Words of a question nothing can be pressed on: the press is
                // left for selecting them.
                self.press.cancel();
                return false;
            }
        } else {
            // A press anywhere but on the divider beside the browser's
            // sidebar gives back the keys it may have had.
            changed |= self.browser.sidebar_split.give_keys_back();
        }
        changed
    }

    /// Push the secondary button down: the browser's menu about whatever is
    /// under the pointer, the same menu File Explorer's own list opens.
    /// Anywhere else it only puts away a menu that was already standing.
    pub fn secondary_press(&mut self) -> bool {
        if self.question_stands() || self.showing_place().is_some() {
            return false;
        }
        if self.hovered() == Some(Target::Browser) {
            self.naming = false;
            return self.browser.secondary_press();
        }
        self.browser.context_menu.take().is_some()
    }

    /// Go back or forward in the browser, as a mouse's side buttons do.
    /// Nothing moves behind a question or behind an app's own list.
    pub fn step_history(&mut self, forward: bool) -> bool {
        if self.question_stands() || self.showing_place().is_some() {
            return false;
        }
        self.initial_listing = None;
        self.stop_checking_replacements();
        self.browser.history_button(forward)
    }

    /// The answer a confirmed larger look gives, under the same rules as a
    /// double click on the file.
    fn finish_look(&mut self) -> Outcome {
        match self.browser.take_look_choice() {
            Some(path) if self.browser.remote_readable_path(&path) => {
                self.confirm_with_path(Some(path))
            }
            _ => Outcome::Nothing,
        }
    }

    pub fn middle_press(&mut self) -> bool {
        if self.question_stands() || self.showing_place().is_some() {
            return false;
        }
        self.hovered() == Some(Target::Browser) && self.browser.middle_press()
    }

    /// Release the primary button; `time` is the event timestamp in milliseconds used by the
    /// embedded browser for double-click detection.
    pub fn release(&mut self, time: u32) -> Outcome {
        let captured = self
            .showing_place()
            .and_then(|index| self.place_states[index].stable.release().flatten());
        if self.place_scroll.release() {
            self.press.cancel();
            return Outcome::Nothing;
        }
        if self.browser.sidebar_split.is_held() {
            // The divider was taken hold of in the browser, and is let go of
            // wherever the pointer has taken it, inside the browser or not.
            self.press.cancel();
            self.browser.release_for_chooser(time);
            return Outcome::Nothing;
        }
        let hovered = self.hovered();
        // A press that went down in the browser is the browser's to finish,
        // wherever the button comes up: a scrollbar it held is let go of, and
        // a row walked away from is not clicked.
        if self.press.armed() == Some(&Target::Browser)
            && hovered != Some(Target::Browser)
            && self.showing_place().is_none()
        {
            self.press.cancel();
            self.browser.release_for_chooser(time);
            return Outcome::Nothing;
        }
        let Some(target) = self.press.release(hovered.as_ref()) else {
            self.press.cancel();
            self.settle_place();
            return Outcome::Nothing;
        };
        if let Target::Item(index) = target {
            if captured.as_ref() != self.items().get(index).map(|item| &item.id) {
                return Outcome::Nothing;
            }
        }
        if target == Target::Browser && self.showing_place().is_none() {
            self.naming = false;
            let before = self.browser.choices();
            let opened_file = self.browser.release_for_chooser(time);
            self.name_follows_choice(before);
            // In an embedded chooser, opening a file confirms the panel for the host app rather
            // than launching the system's default file handler.
            return if opened_file.is_some() {
                self.confirm_with_path(opened_file)
            } else {
                self.finish_look()
            };
        }
        self.activate(target)
    }

    /// Move the showing list by whole rows, without moving a hidden browser.
    pub fn scroll_by(&mut self, rows: isize) -> bool {
        if rows == 0 || self.question_stands() {
            return false;
        }
        if self.showing_place().is_some() {
            let moved = self
                .place_scroll
                .scroll_by(rows, self.laid_out.place_extent);
            if moved {
                self.finish_place_scroll();
            }
            return moved;
        }
        if self.browser.network.panel_open() {
            return crate::network::scroll(&mut self.browser, rows);
        }
        let before = self.browser.scroll;
        self.browser.scroll_by(rows);
        self.browser.scroll != before
    }

    pub fn reset_wheel(&mut self) {
        self.place_scroll.reset_wheel();
        self.filter_wheel.reset_wheel();
        self.browser.reset_wheel_routing();
    }

    pub fn wheel(&mut self, wheel: crate::scroll_view::Wheel) -> bool {
        if self.question_stands() {
            return false;
        }
        if let Some(list) = self.laid_out.filter_options.filter(|list| {
            self.pointer
                .is_some_and(|(x, y)| list.frame.holds(f64::from(x), f64::from(y)))
        }) {
            let extent = crate::scroll_view::Extent::new(list.count(), list.rows);
            if self.filter_wheel.offset() != list.first {
                self.filter_wheel.set(list.first, extent);
            }
            let row = list
                .option(list.first)
                .map_or(theme::row_height(), |row| row.height);
            self.filter_wheel.wheel(wheel, 3, f64::from(row), extent);
            self.filter_list.scroll(
                self.filter_wheel.offset() as isize - list.first as isize,
                list.count(),
                list.rows,
            );
            self.place_filter_list();
            return true;
        }
        if self.showing_place().is_some() {
            let moved = self.place_scroll.wheel(
                wheel,
                3,
                f64::from((theme::preview_row_height() / 2).max(1)),
                self.laid_out.place_extent,
            );
            if moved {
                self.finish_place_scroll();
            }
            moved
        } else {
            self.browser.scroll_wheel(wheel)
        }
    }

    pub fn scroll_wheel(&mut self, notches: f64) -> bool {
        if notches == 0.0 || !notches.is_finite() {
            return false;
        }
        let rows = (notches.abs() * self.browser.view.wheel_rows() as f64)
            .round()
            .max(1.0) as isize;
        self.scroll_by(if notches > 0.0 { rows } else { -rows })
    }

    pub const PRESS_ACTION: WidgetSource = widget_source!(Action);

    pub fn activate(&mut self, target: Target) -> Outcome {
        if target != Target::Confirm {
            self.stop_checking_replacements();
        }
        self.retire_stale_share();
        if let Some(question) = &self.question {
            return match (question, target) {
                (Question::Replace(_), Target::Confirm) => self.answer_replace(true),
                (Question::Replace(_), Target::Cancel) => self.answer_replace(false),
                (Question::Share(_), Target::Confirm) => self.answer_share(true),
                (Question::Share(_), Target::Cancel) => self.answer_share(false),
                (
                    _,
                    Target::Browser
                    | Target::Place(_)
                    | Target::Item(_)
                    | Target::PlaceScrollbar
                    | Target::PlaceRetry
                    | Target::PlaceCopy
                    | Target::NameField
                    | Target::Filter(_)
                    | Target::FilterBox
                    | Target::FilterOption(_)
                    | Target::FilterList
                    | Target::Scrim,
                ) => Outcome::Nothing,
            };
        }
        match target {
            Target::PlaceCopy => self
                .place_state()
                .and_then(|state| state.status.clone())
                .map_or(Outcome::Nothing, |text| {
                    Outcome::Clipboard(Clipboard::Offer(text))
                }),
            Target::PlaceRetry => {
                if self.retry_enabled() {
                    self.request_place_retry();
                }
                Outcome::Nothing
            }
            Target::PlaceScrollbar => Outcome::Nothing,
            Target::Scrim | Target::Cancel => self.request_close(),
            Target::Confirm => self.confirm(),
            Target::NameField => {
                self.initial_listing = None;
                self.naming = true;
                Outcome::Nothing
            }
            Target::Filter(index) | Target::FilterOption(index) => {
                self.initial_listing = None;
                self.close_filter_list();
                self.use_filter(index);
                Outcome::Nothing
            }
            Target::FilterBox => {
                self.initial_listing = None;
                if !self.close_filter_list() {
                    self.open_filter_list();
                }
                Outcome::Nothing
            }
            Target::FilterList => Outcome::Nothing,
            Target::Place(index) => {
                self.show_place(index);
                Outcome::Nothing
            }
            Target::Item(index) => {
                if self.item_available(index) {
                    self.select_item(index);
                }
                Outcome::Nothing
            }
            Target::Browser => {
                self.naming = false;
                self.show_disk();
                Outcome::Nothing
            }
        }
    }

    /// The host window is closing, including while a network modal has input.
    /// Keep unsaved settings behind the existing asynchronous close question.
    pub fn request_close(&mut self) -> Outcome {
        self.retire_choice_authority();
        if self.browser.request_network_close() {
            Outcome::Cancelled
        } else {
            Outcome::Nothing
        }
    }

    /// The panel's current actions, shared by its labels, keys and palette.
    pub fn commands(&self) -> crate::commands::Table<Target> {
        use crate::commands::{Command, Shortcut, Table};
        use crate::icon::Common;
        let available = !self.browser.network.panel_open() && self.browser.dialog.is_none();
        let mut confirm = Command::new(
            Target::Confirm,
            self.action_label(),
            Common::Command(crate::icon::CommandIcon::Check),
        )
        .enabled(available && !self.inspecting_choice() && !self.checking_replacements());
        let mut cancel = Command::new(Target::Cancel, self.cancellation_label(), Common::Close)
            .enabled(available);
        match &self.question {
            Some(Question::Share(share)) => {
                if share.focused == 1 {
                    confirm
                        .shortcuts
                        .push(Shortcut::named(Key::Enter).any_modifiers());
                } else {
                    cancel
                        .shortcuts
                        .push(Shortcut::named(Key::Enter).any_modifiers());
                }
                cancel
                    .shortcuts
                    .push(Shortcut::named(Key::Escape).any_modifiers());
            }
            Some(Question::Replace(_)) => {
                confirm
                    .shortcuts
                    .push(Shortcut::named(Key::Enter).any_modifiers());
                cancel
                    .shortcuts
                    .push(Shortcut::named(Key::Escape).any_modifiers());
            }
            None => {
                if !self.browser_takes(Key::Enter) {
                    confirm
                        .shortcuts
                        .push(Shortcut::named(Key::Enter).any_modifiers());
                }
                if !self.browser_takes(Key::Escape) {
                    cancel
                        .shortcuts
                        .push(Shortcut::named(Key::Escape).any_modifiers());
                }
            }
        }
        let mut table = Table::new([confirm, cancel]);
        if !self.question_stands() {
            if self.place_state().is_some_and(|state| state.retry) {
                table.commands.push(
                    Command::new(
                        Target::PlaceRetry,
                        crate::localization::text("Retry"),
                        Common::Open,
                    )
                    .enabled(available && self.retry_enabled()),
                );
            }
            if self
                .place_state()
                .is_some_and(|state| state.status.is_some())
            {
                table.commands.push(
                    Command::new(
                        Target::PlaceCopy,
                        crate::localization::text("Copy list status"),
                        Common::Open,
                    )
                    .enabled(
                        available
                            && self
                                .retry_guard
                                .enabled(&Target::PlaceCopy, self.browser.control_now()),
                    ),
                );
            }
            table
                .commands
                .extend(self.places.iter().enumerate().map(|(index, place)| {
                    Command::new(Target::Place(index), &place.label, Common::Open)
                        .enabled(available)
                        .checked(self.showing == Showing::Place(index))
                }));
            table
                .commands
                .extend(self.filters.iter().enumerate().map(|(index, filter)| {
                    Command::new(Target::Filter(index), &filter.label, Common::Grip)
                        .enabled(available)
                        .checked(self.active_filter == index)
                }));
        }
        for entry in &mut table.commands {
            entry.group = self.heading().to_owned();
        }
        table
    }

    /// Run a current panel action, rechecking modal availability.
    pub fn command(&mut self, action: Target) -> Outcome {
        if self
            .commands()
            .get(action)
            .is_some_and(|entry| entry.enabled)
        {
            self.activate(action)
        } else {
            Outcome::Nothing
        }
    }

    pub const TYPING_ACTION: WidgetSource = widget_source!(Action);

    pub fn key(
        &mut self,
        key: Key,
        modifiers: seeddesk_ui::TextFieldModifiers,
        typed: Option<&str>,
    ) -> Outcome {
        self.key_in(key, modifiers, typed, false).0
    }

    /// Handle a key in [`Chooser::in_window`], returning any file-list or text-field clipboard
    /// operations for the host window to perform.
    pub fn window_key(
        &mut self,
        key: Key,
        modifiers: seeddesk_ui::TextFieldModifiers,
        typed: Option<&str>,
    ) -> (Outcome, Option<crate::app::WindowClipboard>) {
        self.key_in(key, modifiers, typed, true)
    }

    fn browser_key(
        &mut self,
        key: Key,
        modifiers: seeddesk_ui::TextFieldModifiers,
        typed: Option<&str>,
        window: bool,
    ) -> Option<crate::app::WindowClipboard> {
        if window {
            self.browser.window_key(key, modifiers, typed).1
        } else {
            self.browser.key(key, modifiers, typed);
            None
        }
    }

    fn matching_command(
        &self,
        key: Key,
        modifiers: seeddesk_ui::TextFieldModifiers,
    ) -> Option<Target> {
        let press = crate::keys::KeyPress {
            named: Some(key),
            letter: None,
            text: None,
            modifiers,
        };
        self.commands()
            .matching_press(&press)
            .map(|entry| entry.action)
    }

    fn key_in(
        &mut self,
        key: Key,
        modifiers: seeddesk_ui::TextFieldModifiers,
        typed: Option<&str>,
        window: bool,
    ) -> (Outcome, Option<crate::app::WindowClipboard>) {
        self.initial_listing = None;
        if key != Key::Enter || self.browser_takes(key) {
            self.stop_checking_replacements();
        }
        if self.browser.network.panel_open() {
            if window {
                return (
                    Outcome::Nothing,
                    self.browser.window_key(key, modifiers, typed).1,
                );
            }
            let outcome = match self.browser.network_panel_key(key, modifiers, typed) {
                Some(crate::app::WindowClipboard::Offer(text)) => {
                    Outcome::Clipboard(Clipboard::Offer(text))
                }
                Some(crate::app::WindowClipboard::Took(text)) => {
                    Outcome::Clipboard(Clipboard::Took(text))
                }
                Some(crate::app::WindowClipboard::Wanted) => Outcome::Clipboard(Clipboard::Wanted),
                // The panel's fields only ever hold text; files are copied
                // from the file list, which a panel over an app never hands
                // a window.
                Some(
                    crate::app::WindowClipboard::Files(_)
                    | crate::app::WindowClipboard::WantedFiles,
                )
                | None => Outcome::Nothing,
            };
            return (outcome, None);
        }
        self.retire_stale_share();
        if self.question_stands() {
            if let Some(Question::Share(share)) = &mut self.question {
                if matches!(key, Key::Tab | Key::Left | Key::Right) {
                    share.focused = 1 - share.focused;
                    return (Outcome::Nothing, None);
                }
            }
            let outcome = self
                .matching_command(key, modifiers)
                .map_or(Outcome::Nothing, |action| self.command(action));
            return (outcome, None);
        }
        // Let the sidebar divider handle F8 and its navigation keys (including Enter/Escape/Tab)
        // before the panel treats them as confirm, dismiss, or naming.
        if self.showing == Showing::Disk && self.browser.divider_key(key, modifiers.control) {
            return (Outcome::Nothing, None);
        }
        if !self.browser_in_front() {
            if self.filter_key(key, modifiers, typed) {
                return (Outcome::Nothing, None);
            }
            // With nowhere else to go, Tab walks the browser's own fields.
            if key == Key::Tab && !modifiers.control && !modifiers.alt && self.tab_stops().len() > 1
            {
                if !self.step_by_tab(modifiers.shift) {
                    self.enter_by_tab(modifiers.shift);
                }
                return (Outcome::Nothing, None);
            }
        }
        // Focused browser controls get Enter and Escape before the panel does, so pressing Enter in
        // the path bar navigates instead of saving into the folder being left.
        if self.retry_focused
            && self.place_state().is_some_and(|state| state.retry)
            && (key == Key::Enter || key == Key::Character && typed == Some(" "))
        {
            // A moved pointer target is guarded; keyboard input to the
            // focused control keeps reaching it during the interval.
            self.request_place_retry();
            return (Outcome::Nothing, None);
        }
        if self.showing == Showing::Disk
            && self.browser.dialog.is_none()
            && self.browser.context_menu.is_none()
            && modifiers.control
            && key == Key::Character
            && typed.is_some_and(|t| t.eq_ignore_ascii_case("f"))
        {
            self.naming = false;
            self.browser.focus_search(modifiers.shift);
            return (Outcome::Nothing, None);
        }
        // Enter alone answers the question; with Alt it is about the chosen files.
        if key == Key::Enter
            && modifiers.alt
            && !(modifiers.control || modifiers.logo)
            && self.showing == Showing::Disk
            && !self.browser_in_front()
        {
            self.browser.open_properties();
            return (Outcome::Nothing, None);
        }
        if self.browser_takes(key) {
            let before = self.browser.choices();
            let clipboard = self.browser_key(key, modifiers, typed, window);
            // Stepping a larger look from file to file chooses each of them.
            self.name_follows_choice(before);
            return (self.finish_look(), clipboard);
        }
        if key == Key::Escape && self.showing == Showing::Disk && self.browser.searching() {
            self.browser.clear_search();
            return (Outcome::Nothing, None);
        }
        if key == Key::Enter && self.choose_highlighted_file() {
            return (Outcome::Nothing, None);
        }
        if let Some(action) = self.matching_command(key, modifiers) {
            return (self.command(action), None);
        }
        if self.naming {
            return (self.name_key(key, modifiers, typed), None);
        }
        if let Showing::Place(_) = self.showing {
            self.place_key(key);
            return (Outcome::Nothing, None);
        }
        let before = self.browser.choices();
        let clipboard = self.browser_key(key, modifiers, typed, window);
        self.name_follows_choice(before);
        (Outcome::Nothing, clipboard)
    }

    fn name_follows_choice(&mut self, before: u64) {
        if self.browser.choices() != before && self.purpose.names_a_file() {
            self.following_name = None;
            if let Some(entry) = self.browser.listing_chosen_selection() {
                if entry.kind != files::Kind::Directory {
                    self.name.set(entry.name.clone());
                }
                return;
            }
            if self.browser.listing_selection_pending() {
                self.following_name = Some(FollowingName {
                    choices: self.browser.choices(),
                    intent: self.browser.file_manager_revision(),
                    name: self.name.text().to_owned(),
                    model: self.browser.listing_model(),
                });
            }
        }
    }

    fn follow_listing_name(&mut self) -> bool {
        let Some(following) = self.following_name.as_ref() else {
            return false;
        };
        if following.choices != self.browser.choices()
            || following.intent != self.browser.file_manager_revision()
            || following.name != self.name.text()
            || self.showing != Showing::Disk
        {
            self.following_name = None;
            return false;
        }
        if self.browser.listing_selection_pending() {
            return false;
        }
        let applied = following.model != self.browser.listing_model();
        self.following_name = None;
        if !applied {
            return false;
        }
        if let Some(entry) = self
            .browser
            .listing_chosen_selection()
            .filter(|entry| !entry.is_directory())
        {
            self.name.set(entry.name.clone());
            return true;
        }
        false
    }

    /// Enter on an auto-highlighted file row in Open mode converts it to an explicit choice without
    /// confirming (needed in single-file folders where arrows cannot move); the next Enter
    /// confirms, while directories still open.
    fn choose_highlighted_file(&mut self) -> bool {
        if self.purpose != Purpose::Open
            || self.showing != Showing::Disk
            || self.naming
            || self.question_stands()
            || self.browser.dialog.is_some()
            || self.browser.context_menu.is_some()
            || self.browser.selection_was_chosen()
            || self.several_where_one_is_asked()
        {
            return false;
        }
        let Some(index) = self.browser.selected else {
            return false;
        };
        if !self
            .browser
            .selection()
            .is_some_and(|entry| entry.kind != files::Kind::Directory)
        {
            return false;
        }
        self.browser.select(index);
        true
    }

    fn browser_takes(&self, key: Key) -> bool {
        use crate::app::Focus;
        if self.showing != Showing::Disk {
            return false;
        }
        if self.browser.dialog.is_some() || self.browser.context_menu.is_some() {
            return true;
        }
        if key == Key::Escape && self.browser.carrying_tab() {
            return true;
        }
        if self.naming {
            return false;
        }
        if key == Key::Escape && (self.browser.searching() || !self.browser.filter.is_empty()) {
            return true;
        }
        matches!(
            (self.browser.focus, key),
            (Focus::Path, Key::Enter | Key::Escape) | (Focus::Filter, Key::Enter | Key::Escape)
        )
    }

    fn name_key(
        &mut self,
        key: Key,
        modifiers: seeddesk_ui::TextFieldModifiers,
        typed: Option<&str>,
    ) -> Outcome {
        if let Some(command) = crate::keys::text_field_key(key, typed, modifiers) {
            if let crate::field::Outcome::Command(command) = self.name.key(command, modifiers) {
                return match command {
                    seeddesk_ui::TextFieldCommand::Copy => {
                        Outcome::Clipboard(Clipboard::Offer(self.name.selected().to_owned()))
                    }
                    seeddesk_ui::TextFieldCommand::Cut => {
                        Outcome::Clipboard(Clipboard::Took(self.name.take_selection()))
                    }
                    seeddesk_ui::TextFieldCommand::Paste => Outcome::Clipboard(Clipboard::Wanted),
                    _ => Outcome::Nothing,
                };
            }
            return Outcome::Nothing;
        }
        if let (Key::Character, Some(text)) = (key, typed) {
            self.name.insert(text);
        }
        Outcome::Nothing
    }

    pub fn paste_into_name(&mut self, text: &str) {
        self.initial_listing = None;
        if self.browser.network.panel_open() {
            self.browser.network.paste(text);
            return;
        }
        if self.naming {
            self.name.insert(text);
        }
    }

    fn place_key(&mut self, key: Key) {
        let count = self.items().len();
        if count == 0 {
            return;
        }
        let current = self.selected_item.unwrap_or(0);
        self.selected_item = Some(match key {
            Key::Up => current.saturating_sub(1),
            Key::Down => (current + 1).min(count - 1),
            Key::Home => 0,
            Key::End => count - 1,
            Key::PageUp => current.saturating_sub(self.laid_out.place_extent.viewport.max(1)),
            Key::PageDown => current
                .saturating_add(self.laid_out.place_extent.viewport.max(1))
                .min(count - 1),
            _ => return,
        });
        self.select_item(self.selected_item.unwrap_or(0));
    }
}

/// What a larger look at a file can answer: an **Open** question is about the
/// file itself; a name to save under or a folder is not.
fn look_confirm(purpose: Purpose, verb: &str) -> crate::app::LookConfirm {
    if purpose == Purpose::Open {
        crate::app::LookConfirm::Choose(verb.to_owned())
    } else {
        crate::app::LookConfirm::Nothing
    }
}

/// Size the panel to 6/7 of the window (clamped to maximums) so the parent app remains visible
/// behind it and does not look replaced.
#[must_use]
pub fn panel_in(window: Rect) -> Rect {
    let width = (window.width * 6 / 7).clamp(0, PANEL_MAXIMUM_WIDTH);
    let height = (window.height * 6 / 7).clamp(0, PANEL_MAXIMUM_HEIGHT);
    Rect::centred_in(window, width, height)
}

/// The largest a panel grows, however large the window is. Past this a file
/// list is further to read across than it is worth.
const PANEL_MAXIMUM_WIDTH: i32 = 900;
const PANEL_MAXIMUM_HEIGHT: i32 = 620;

pub fn footer_height() -> i32 {
    seeddesk_ui::appearance::metric(40)
}
/// And the strip above it, which only a **Save as** has.
pub fn name_height() -> i32 {
    seeddesk_ui::appearance::metric(34)
}
pub fn title_height() -> i32 {
    seeddesk_ui::appearance::metric(34)
}

/// Which field has the keys in a panel: the shared field input asks this
/// before the panel's own key handling runs, so every [`crate::field_input::Host`]
/// method answers from the same rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldOwner {
    /// No field: a replacement question, or the divider holding the keys.
    Nothing,
    /// The browser's own field — a question it asks, the network editor, or
    /// its path and filter boxes.
    Browser,
    /// The name being saved under.
    Name,
}

impl Chooser {
    fn browser_in_front(&self) -> bool {
        self.browser.network.panel_open()
            || (self.showing == Showing::Disk
                && (self.browser.dialog.is_some() || self.browser.context_menu.is_some()))
    }

    /// Who the typing goes to. A question or menu the browser has open stands
    /// in front of the name being saved under, so its field takes the keys
    /// even while the name keeps its turn for when the question goes.
    fn field_owner(&self) -> FieldOwner {
        if self.question_stands() {
            return FieldOwner::Nothing;
        }
        if self.browser_in_front() {
            return FieldOwner::Browser;
        }
        // While the divider beside the browser's sidebar or the list of
        // filters has the keys, no field has them: the arrows, Home and End
        // move the divider or through the list.
        if self.browser.sidebar_split.has_keys() || self.filter_has_keys() {
            return FieldOwner::Nothing;
        }
        if self.naming && self.purpose.names_a_file() {
            return FieldOwner::Name;
        }
        if self.showing != Showing::Disk {
            return FieldOwner::Nothing;
        }
        FieldOwner::Browser
    }
}

impl crate::field_input::Host for Chooser {
    fn text_field(&self) -> Option<crate::field_input::View<'_>> {
        match self.field_owner() {
            FieldOwner::Nothing => None,
            FieldOwner::Browser => self.browser.text_field(),
            FieldOwner::Name => Some(crate::field_input::View {
                field: &self.name,
                text: &self.browser.text,
                area: crate::controls::field_text_area(self.laid_out.name),
                size: crate::theme::text_size(),
            }),
        }
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        // A press beside the open list of filters only puts it away.
        if self.question_stands() || self.filter_list_open() {
            return false;
        }
        // Whatever stands in front of the panel takes a press for its own
        // field, and the name keeps its turn for when it goes.
        if self.field_owner() == FieldOwner::Browser && self.browser_in_front() {
            return self.browser.focus_text_field_at(x, y);
        }
        // A press anywhere but on the divider gives its keys back to whatever
        // the press lands on; one on the divider takes them again when the
        // browser reads it.
        self.browser.sidebar_split.give_keys_back();
        if self.purpose.names_a_file() && self.laid_out.name.holds(x, y) {
            self.initial_listing = None;
            self.stand_on(TabStop::Name);
            return true;
        }
        if self.showing == Showing::Disk
            && self.laid_out.browser.holds(x, y)
            && self.browser.focus_text_field_at(x, y)
        {
            self.initial_listing = None;
            self.stand_on(TabStop::Files);
            true
        } else {
            false
        }
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        match self.field_owner() {
            FieldOwner::Nothing => None,
            FieldOwner::Browser => self.browser.text_field_mut(),
            FieldOwner::Name => Some(&mut self.name),
        }
    }
    fn text_field_changed(&mut self) {
        self.following_name = None;
        self.initial_listing = None;
        self.retire_changed_inspection();
        if self.field_owner() == FieldOwner::Browser {
            self.browser.text_field_changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Chooser, Chosen, Clipboard, Item, Outcome, Place, Purpose, Target, Worker};
    use crate::canvas::Canvas;
    use crate::files;
    use crate::files::Entry;
    use crate::geom::Rect;
    use crate::keys::Key;
    use crate::test_helpers::{
        alt, control, directory_listed_event, entry_of, fixture_app, new_chooser, plain, raw_app,
        shift, Directory,
    };
    use crate::text::Text;
    use crate::widget::Hierarchy;
    use std::fs;
    use std::path::PathBuf;

    fn own_events(chooser: &Chooser) -> &std::sync::mpsc::Receiver<crate::worker::Event> {
        match &chooser.worker {
            Worker::Own { events, .. } => events,
            Worker::Window => panic!("this panel has no worker of its own"),
        }
    }

    fn set_events(
        chooser: &mut Chooser,
        receiver: std::sync::mpsc::Receiver<crate::worker::Event>,
    ) {
        match &mut chooser.worker {
            Worker::Own { events, .. } => *events = receiver,
            Worker::Window => panic!("this panel has no worker of its own"),
        }
    }

    fn set_requests(chooser: &mut Chooser, sender: std::sync::mpsc::Sender<crate::app::Request>) {
        match &mut chooser.worker {
            Worker::Own { requests, .. } => *requests = sender,
            Worker::Window => panic!("this panel has no worker of its own"),
        }
    }

    const WINDOW: Rect = Rect::new(0, 0, 900, 620);

    #[track_caller]
    fn initial_listing_fixture(name: &str, purpose: Purpose) -> (Directory, Chooser, u64) {
        let scratch = Directory::new(name);
        let start = scratch.path.join("unavailable-start");
        let browser = raw_app(&scratch.path, &start);
        let request = browser
            .listing_identity()
            .expect("the named start is queued, never checked before creating the chooser");
        let mut chooser = Chooser::in_window(browser, purpose);
        chooser.lay_out(WINDOW);
        (scratch, chooser, request)
    }

    #[test]
    fn an_initial_folder_failure_falls_back_only_after_its_owned_listing_finishes() {
        let (scratch, mut chooser, request) =
            initial_listing_fixture("initial-fallback", Purpose::Open);
        let start = chooser.browser.directory.clone();
        assert_eq!(start, scratch.path.join("unavailable-start"));
        assert!(chooser.take_requests().iter().any(|asked| matches!(asked,
            crate::app::Request::ListDirectory { request: identity, path, .. } if *identity == request && path == &start)));
        assert!(!chooser.confirm_enabled());
        chooser.deliver_listed(
            request,
            start.clone(),
            Err(format!("{}: The drive is offline", start.display())),
        );
        assert_eq!(chooser.browser.directory, scratch.path);
        assert_eq!(
            chooser.browser.notice.text(),
            format!(
                "Could not open {}: The drive is offline. Showing your home folder instead.",
                start.display()
            )
        );
        assert!(
            chooser.take_requests().iter().any(|asked| matches!(asked,
            crate::app::Request::ListDirectory { path, .. } if path == &scratch.path)),
            "fallback uses the same asynchronous listing lane"
        );
        assert!(chooser.initial_listing.is_none());
    }

    #[test]
    fn confirming_a_broad_folder_while_the_initial_listing_loads_handles_verb_and_enter_failures() {
        // After a press on the verb, a failed initial listing moves home,
        // retires the question about the start folder, and the next press asks
        // about the home folder.
        let (scratch, mut chooser, request) =
            initial_listing_fixture("initial-share-verb", Purpose::Folder);
        let start = chooser.browser.directory.clone();
        chooser.ask_before_sharing(start.clone());
        let verb = chooser.layout().confirm;
        assert_eq!(chooser.click_rect(verb, 100), Outcome::Nothing);
        assert!(chooser.question_stands());
        assert_eq!(
            chooser.replacement_name().as_deref(),
            Some("unavailable-start")
        );
        assert!(chooser.take_outcome().is_none());

        chooser.deliver_listed(request, start, Err("The drive is offline".into()));
        assert_eq!(chooser.browser.directory, scratch.path);
        assert!(!chooser.question_stands());
        assert!(chooser.take_outcome().is_none());

        let verb = chooser.layout().confirm;
        assert_eq!(chooser.click_rect(verb, 200), Outcome::Nothing);
        assert!(chooser.question_stands());
        assert_eq!(
            chooser.replacement_name(),
            Some(files::display_name(&scratch.path))
        );
        assert!(chooser.take_outcome().is_none());

        // After Enter, which retires automatic fallback to home, both the panel
        // and the question remain with the start folder.
        let (_scratch, mut chooser, request) =
            initial_listing_fixture("initial-share-enter", Purpose::Folder);
        let start = chooser.browser.directory.clone();
        chooser.ask_before_sharing(start.clone());
        assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
        assert!(chooser.question_stands());
        assert_eq!(
            chooser.replacement_name().as_deref(),
            Some("unavailable-start")
        );
        assert!(chooser.initial_listing.is_none());

        chooser.deliver_listed(request, start.clone(), Err("The drive is offline".into()));
        assert_eq!(chooser.browser.directory, start);
        assert!(chooser.question_stands());
        assert_eq!(
            chooser.replacement_name().as_deref(),
            Some("unavailable-start")
        );
        assert!(chooser.take_outcome().is_none());
    }

    #[test]
    fn a_suggested_name_is_not_carried_into_the_home_folder_fallback() {
        let (_, mut chooser, request) = initial_listing_fixture("initial-name", Purpose::Save);
        chooser.suggest("readline.py");
        assert_eq!(chooser.name.text(), "readline.py");
        let start = chooser.browser.directory.clone();
        chooser.deliver_listed(request, start, Err("The drive is offline".into()));
        let home = chooser.browser.directory.clone();
        let home_request = chooser
            .browser
            .listing_identity()
            .expect("the fallback lists the home folder");
        chooser.deliver_listed(home_request, home, Ok(crate::files::Listing::default()));
        assert_eq!(chooser.name.text(), "");
        assert!(!chooser.confirm_enabled(), "nothing to save under yet");
        chooser.name.set("notes.txt");
        assert!(chooser.confirm_enabled(), "a typed name can be saved");
    }

    #[test]
    fn a_successful_initial_listing_retires_fallback_authority() {
        let (_, mut chooser, request) = initial_listing_fixture("initial-success", Purpose::Open);
        let path = chooser.browser.directory.clone();
        chooser.deliver_listed(request, path.clone(), Ok(crate::files::Listing::default()));
        assert!(chooser.initial_listing.is_none());
        chooser.deliver_listed(request, path.clone(), Err("late failure".into()));
        assert_eq!(chooser.browser.directory, path);
        assert!(!chooser
            .browser
            .notice
            .text()
            .contains("Showing your home folder"));
    }

    #[test]
    fn initial_fallback_never_redirects_after_navigation_selection_name_or_source_input() {
        for action in [
            "navigation",
            "pending-navigation",
            "selection",
            "name",
            "source",
            "cancel",
        ] {
            let (scratch, mut chooser, mut request) =
                initial_listing_fixture(&format!("initial-fence-{action}"), Purpose::Save);
            let start = chooser.browser.directory.clone();
            match action {
                "navigation" => {
                    chooser.browser.go(&scratch.path);
                    chooser.browser.finish_fixture_checks();
                    // Back returns to the exact same start path, but with a
                    // different request. Path equality alone proves nothing.
                    chooser.browser.go_back();
                    assert_eq!(chooser.browser.directory, start);
                    assert_ne!(chooser.browser.listing_identity(), Some(request));
                }
                "pending-navigation" => {
                    chooser.browser.go(&scratch.path);
                    assert_eq!(chooser.browser.directory, start);
                    assert_eq!(chooser.browser.listing_identity(), Some(request));
                }
                "selection" => {
                    // A chooser can surround an already-running browser.
                    // Leave retained rows visible while its new read waits.
                    chooser.browser.worker_event(directory_listed_event(
                        request,
                        start.clone(),
                        Ok(vec![entry_of(start.join("kept.txt"), files::Kind::File, 1)].into()),
                    ));
                    chooser.browser.reload();
                    request = chooser.browser.listing_identity().unwrap();
                    chooser = Chooser::in_window(chooser.browser, Purpose::Save);
                    let before = chooser.browser.choices();
                    chooser.browser.select(0);
                    assert_ne!(chooser.browser.choices(), before);
                }
                "name" => {
                    chooser.window_key(Key::Character, plain(), Some("report.txt"));
                    assert_eq!(chooser.name.text(), "report.txt");
                }
                "source" => {
                    chooser.offer_place(Place {
                        label: "Recent".into(),
                        when_empty: "Checking".into(),
                        items: Vec::new(),
                    });
                    chooser.show_place(0);
                }
                "cancel" => {
                    assert_eq!(chooser.request_close(), Outcome::Cancelled);
                }
                _ => unreachable!(),
            }
            chooser.deliver_listed(request, start.clone(), Err("offline".into()));
            assert_eq!(
                chooser.browser.directory, start,
                "{action} retired fallback authority"
            );
            assert!(!chooser
                .browser
                .notice
                .text()
                .contains("Showing your home folder"));
            if action == "pending-navigation" {
                chooser.browser.finish_fixture_checks();
                assert_eq!(
                    chooser.browser.directory, scratch.path,
                    "only the deliberate navigation's matching reply may redirect"
                );
            }
        }
    }

    #[test]
    fn repeatedly_opening_and_cancelling_an_unread_start_creates_no_reader_threads() {
        let scratch = Directory::new("initial-cancel");
        let start = scratch.path.join("unavailable-start");
        for _ in 0..100 {
            let browser = raw_app(&scratch.path, &start);
            let mut chooser = Chooser::in_window(browser, Purpose::Open);
            assert!(
                matches!(chooser.worker, Worker::Window),
                "the shared window owns the single listing lane"
            );
            let requests = chooser.take_requests();
            assert_eq!(
                requests
                    .iter()
                    .filter(|request| matches!(request, crate::app::Request::ListDirectory { .. }))
                    .count(),
                1
            );
            assert_eq!(chooser.request_close(), Outcome::Cancelled);
        }
    }

    #[track_caller]
    fn panel(name: &str, purpose: Purpose) -> (Directory, Chooser) {
        let scratch = Directory::new(name);
        fs::create_dir(scratch.path.join("Bilder")).expect("a folder");
        scratch.write("holiday.png", "0");
        scratch.write("notes.txt", "0");
        scratch.write("clip.mp4", "0");
        let mut chooser = new_chooser(purpose, &scratch.path);
        chooser.browser.finish_fixture_listing();
        chooser.lay_out(WINDOW);
        (scratch, chooser)
    }

    #[test]
    fn host_scrolling_body_geometry_survives_input_layout_between_paints() {
        let (_scratch, mut chooser) = panel("host-body-layout", Purpose::Open);
        let first = chooser.lay_out_scrolling_body(WINDOW, 180, 37, 12).clone();
        assert_eq!(*chooser.lay_out(WINDOW), first);
        chooser.pointer_moved(Some((first.confirm.centre_x(), first.confirm.centre_y())));
        assert_eq!(*chooser.layout(), first);
        assert_eq!(
            chooser.layout().target(
                f64::from(first.confirm.centre_x()),
                f64::from(first.confirm.centre_y())
            ),
            Some(Target::Confirm)
        );
        let next = chooser.lay_out_scrolling_body(WINDOW, 160, 51, 12).clone();
        assert_eq!(*chooser.lay_out(WINDOW), next);
        assert_ne!(first.browser, next.browser);
    }

    fn request_listing(chooser: &mut Chooser, path: &std::path::Path) -> u64 {
        chooser.browser.go(path);
        let requests = chooser
            .browser
            .take_requests()
            .into_iter()
            .filter_map(|request| match request {
                crate::app::Request::ListDirectory { request, .. } => Some(request),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(requests.len(), 1);
        requests[0]
    }

    #[track_caller]
    fn folder_check_fixture(
        name: &str,
    ) -> (
        Directory,
        Chooser,
        std::sync::mpsc::Receiver<crate::app::Request>,
    ) {
        let scratch = Directory::new(name);
        let mut chooser = new_chooser(Purpose::Folder, &scratch.path);
        let (worker, requests) = std::sync::mpsc::channel();
        let (_, events) = std::sync::mpsc::channel();
        chooser.worker = Worker::Own {
            requests: worker,
            events,
        };
        chooser.check_replacements_when_choosing_folder(vec!["one.txt".into(), "two.txt".into()]);
        chooser.lay_out(WINDOW);
        (scratch, chooser, requests)
    }

    fn start_folder_check(
        chooser: &mut Chooser,
        requests: &std::sync::mpsc::Receiver<crate::app::Request>,
    ) -> u64 {
        assert_eq!(chooser.confirm(), Outcome::Nothing);
        assert!(chooser.checking_replacements());
        assert!(!chooser.confirm_enabled());
        let crate::app::Request::InspectReplacements { request, names, .. } =
            requests.try_recv().unwrap()
        else {
            panic!("one batch request");
        };
        assert_eq!(
            names,
            vec![
                std::ffi::OsString::from("one.txt"),
                std::ffi::OsString::from("two.txt")
            ]
        );
        assert_eq!(
            chooser.confirm(),
            Outcome::Nothing,
            "no duplicate while checking"
        );
        assert!(requests.try_recv().is_err());
        request
    }

    #[test]
    fn folder_replacements_wait_for_one_worker_batch_and_explicit_approval() {
        let (scratch, mut chooser, requests) = folder_check_fixture("replacement-batch");
        let request = start_folder_check(&mut chooser, &requests);
        chooser.worker_event(crate::worker::Event::ReplacementsInspected {
            request,
            folder: scratch.path.clone(),
            existing: Ok(vec![scratch.path.join("one.txt")]),
        });
        assert_eq!(chooser.replacing(), Some(scratch.path.as_path()));
        assert_eq!(chooser.replacing_files(), &[scratch.path.join("one.txt")]);
        assert!(chooser.take_outcome().is_none());
        assert_eq!(
            chooser.answer_replace(true),
            Outcome::Chose(Chosen::Path(scratch.path.clone()))
        );
    }

    #[test]
    fn folder_check_errors_leave_the_choice_open_and_empty_results_finish() {
        let (scratch, mut chooser, requests) = folder_check_fixture("replacement-error");
        let request = start_folder_check(&mut chooser, &requests);
        chooser.worker_event(crate::worker::Event::ReplacementsInspected {
            request,
            folder: scratch.path.clone(),
            existing: Err("Permission denied".into()),
        });
        assert!(chooser.take_outcome().is_none());
        assert!(chooser.replacing().is_none());
        assert!(chooser.browser.notice.text().contains("Permission denied"));
        assert!(chooser.confirm_enabled());
        let retry = start_folder_check(&mut chooser, &requests);
        chooser.worker_event(crate::worker::Event::ReplacementsInspected {
            request: retry,
            folder: scratch.path.clone(),
            existing: Ok(Vec::new()),
        });
        assert_eq!(
            chooser.take_outcome(),
            Some(Outcome::Chose(Chosen::Path(scratch.path.clone())))
        );
    }

    #[test]
    fn folder_check_cancel_and_navigation_discard_late_and_superseded_answers() {
        let (scratch, mut chooser, requests) = folder_check_fixture("replacement-stale");
        let old = start_folder_check(&mut chooser, &requests);
        assert_eq!(chooser.press_key(Key::Escape), Outcome::Cancelled);
        chooser.worker_event(crate::worker::Event::ReplacementsInspected {
            request: old,
            folder: scratch.path.clone(),
            existing: Ok(Vec::new()),
        });
        assert!(chooser.take_outcome().is_none());
        let current = start_folder_check(&mut chooser, &requests);
        chooser.worker_event(crate::worker::Event::ReplacementsInspected {
            request: old,
            folder: scratch.path.clone(),
            existing: Ok(vec![scratch.path.join("one.txt")]),
        });
        assert!(chooser.checking_replacements());
        let other = PathBuf::from("/run/seeddesk-filesystems/fixture/other");
        let listing = request_listing(&mut chooser, &other);
        chooser
            .browser
            .directory_listed(listing, other, Ok(Vec::new()));
        chooser.worker_event(crate::worker::Event::ReplacementsInspected {
            request: current,
            folder: scratch.path.clone(),
            existing: Ok(Vec::new()),
        });
        assert!(!chooser.checking_replacements());
        assert!(chooser.take_outcome().is_none());
        assert!(chooser.replacing().is_none());
    }

    #[test]
    fn queued_navigation_retires_owned_save_inspection_even_after_returning_to_the_same_choice() {
        let (scratch, mut chooser) = panel("owned-save-queued", Purpose::Save);
        std::os::unix::fs::symlink("Bilder", scratch.path.join("via-link")).unwrap();
        chooser.suggest("via-link/fresh.txt");
        let chosen = scratch.path.join("via-link/fresh.txt");
        assert!(crate::network_locations_protocol::path_needs_worker(
            &chosen
        ));
        let (requests, held) = std::sync::mpsc::channel();
        set_requests(&mut chooser, requests);
        assert_eq!(chooser.confirm(), Outcome::Nothing);
        let (old, path) = held
            .try_iter()
            .find_map(|request| match request {
                crate::app::Request::InspectOwnedPath { request, path } => Some((request, path)),
                _ => None,
            })
            .expect("the Save gesture asks about its owned destination");
        assert_eq!(path, chosen);
        let (sender, receiver) = std::sync::mpsc::channel();
        set_events(&mut chooser, receiver);
        chooser.browser.go(&scratch.path.join("Bilder"));
        chooser.browser.go(&scratch.path);
        sender
            .send(crate::worker::Event::OwnedPathInspected {
                request: old,
                path: path.clone(),
                exists: Ok(false),
                directory: false,
            })
            .unwrap();
        chooser.poll();
        assert!(chooser.inspecting.is_none());
        assert!(chooser.take_outcome().is_none());
        assert!(chooser.replacing().is_none());
        chooser.browser.finish_fixture_listing();
        chooser.confirm();
        let fresh = held
            .try_iter()
            .find_map(|request| match request {
                crate::app::Request::InspectOwnedPath {
                    request,
                    path: found,
                } if found == path => Some(request),
                _ => None,
            })
            .expect("a fresh gesture owns a different inspection");
        assert_ne!(fresh, old);
        chooser.worker_event(crate::worker::Event::OwnedPathInspected {
            request: old,
            path: path.clone(),
            exists: Ok(false),
            directory: false,
        });
        assert!(chooser.inspecting.is_some());
        assert!(chooser.take_outcome().is_none());
        chooser.worker_event(crate::worker::Event::OwnedPathInspected {
            request: fresh,
            path: path.clone(),
            exists: Ok(false),
            directory: false,
        });
        assert_eq!(
            chooser.take_outcome(),
            Some(Outcome::Chose(Chosen::Path(path)))
        );
    }

    #[test]
    fn queued_navigation_invalidates_a_folder_check_before_its_reply() {
        let (scratch, mut chooser, requests) = folder_check_fixture("replacement-queued");
        let old = start_folder_check(&mut chooser, &requests);
        let (sender, receiver) = std::sync::mpsc::channel();
        set_events(&mut chooser, receiver);
        // Go away and back before the tick, leaving a navigation request
        // queued while the choice once again names the original folder.
        chooser.browser.go(std::path::Path::new(
            "/run/seeddesk-filesystems/fixture/other",
        ));
        chooser.browser.go(&scratch.path);
        sender
            .send(crate::worker::Event::ReplacementsInspected {
                request: old,
                folder: scratch.path.clone(),
                existing: Ok(Vec::new()),
            })
            .unwrap();
        chooser.poll();
        assert!(!chooser.checking_replacements());
        assert!(chooser.take_outcome().is_none());
        assert!(chooser.replacing().is_none());
    }

    #[test]
    fn chooser_listings_end_when_the_file_route_retires() {
        use crate::worker::{Event, WorkerSource};
        use seeddesk_app_ui::inventory::ContentState;
        for source in [
            WorkerSource::File,
            WorkerSource::MainListing,
            WorkerSource::Router,
        ] {
            for path in [
                PathBuf::from("/run/seeddesk-filesystems/fixture/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                PathBuf::from(crate::trash::VIEW),
            ] {
                let trash = path == std::path::Path::new(crate::trash::VIEW);
                if (source == WorkerSource::MainListing && trash)
                    || (source == WorkerSource::File && !trash)
                {
                    continue;
                }
                let (_scratch, mut chooser) = panel("lost-listing", Purpose::Open);
                chooser.browser.go(&path);
                assert_eq!(chooser.browser.location_state(), ContentState::Pending);
                assert!(chooser.worker_event(Event::WorkerStopped(source)));
                assert_eq!(chooser.browser.location_state(), ContentState::Failed);
                assert!(!chooser.browser.spinning());
                chooser.browser.reload();
                assert_eq!(chooser.browser.location_state(), ContentState::Failed);
                assert!(!chooser.browser.spinning());
            }
        }
    }

    #[test]
    fn stale_same_path_worker_delivery_does_not_complete_a_new_chooser_navigation() {
        use seeddesk_app_ui::inventory::ContentState;
        let (_scratch, mut chooser) = panel("listing-reply-owner", Purpose::Open);
        let (sender, receiver) = std::sync::mpsc::channel();
        set_events(&mut chooser, receiver);
        let a = PathBuf::from("/run/seeddesk-filesystems/fixture/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let b = PathBuf::from("/run/seeddesk-filesystems/fixture/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        let first = request_listing(&mut chooser, &a);
        let _second = request_listing(&mut chooser, &b);
        let third = request_listing(&mut chooser, &a);
        sender
            .send(directory_listed_event(
                first,
                a.clone(),
                Ok(crate::files::Listing::default()),
            ))
            .unwrap();
        chooser.poll();
        assert_eq!(chooser.browser.location_state(), ContentState::Pending);
        sender
            .send(directory_listed_event(
                third,
                a,
                Ok(crate::files::Listing::default()),
            ))
            .unwrap();
        chooser.poll();
        assert_eq!(chooser.browser.location_state(), ContentState::Ready);
    }

    #[test]
    fn replacing_a_browser_cannot_reuse_a_queued_listing_identity() {
        use seeddesk_app_ui::inventory::ContentState;
        let (scratch, mut chooser) = panel("listing-replaced-browser", Purpose::Open);
        let (sender, receiver) = std::sync::mpsc::channel();
        set_events(&mut chooser, receiver);
        let path =
            PathBuf::from("/run/seeddesk-filesystems/fixture/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let previous = request_listing(&mut chooser, &path);
        // Keep this actual Chooser event receiver while replacing its browser.
        // Both Apps issue their first asynchronous request for the same path.
        chooser.browser = fixture_app(&scratch.path);
        chooser.lay_out(WINDOW);
        let current = request_listing(&mut chooser, &path);
        assert_ne!(previous, current);
        sender
            .send(directory_listed_event(
                previous,
                path.clone(),
                Ok(crate::files::Listing::default()),
            ))
            .unwrap();
        chooser.poll();
        assert_eq!(chooser.browser.location_state(), ContentState::Pending);
        sender
            .send(directory_listed_event(
                current,
                path,
                Ok(crate::files::Listing::default()),
            ))
            .unwrap();
        chooser.poll();
        assert_eq!(chooser.browser.location_state(), ContentState::Ready);
    }

    fn inventory(chooser: &Chooser) -> seeddesk_app_ui::inventory::Inventory {
        chooser.default_inventory()
    }

    /// Before first layout, the browser's initial coordinates lie on the host window; probing them
    /// would hit host controls behind the panel and expose them as the panel's in the inventory.
    #[test]
    fn only_a_point_the_panel_covers_is_probed_for_its_controls() {
        let scratch = Directory::new("probes-inside-panel");
        let mut chooser = new_chooser(Purpose::Save, &scratch.path);
        assert!(super::inspect::inventory_points(&chooser).is_empty());
        assert!(!inventory(&chooser).nodes_complete);

        chooser.lay_out(WINDOW);
        let panel = chooser.layout().panel;
        let points = super::inspect::inventory_points(&chooser);
        assert!(!points.is_empty());
        for (x, y) in points {
            assert!(panel.holds(x, y), "({x}, {y}) lies outside {panel:?}");
        }
    }

    /// A panel asking which *folder* answers the folder that is highlighted,
    /// or the one it is showing when nothing is, and lists no file at all.
    #[test]
    fn several_folder_answers_follow_only_explicit_rows_in_display_order() {
        let directory = PathBuf::from("/run/seeddesk-filesystems/fixture/folder-answer");
        let browser = raw_app(&directory, &directory);
        let mut chooser = Chooser::in_window(browser, Purpose::Folder);
        let request = request_listing(&mut chooser, &directory);
        let entries = [
            ("b", files::Kind::Directory),
            ("a", files::Kind::Directory),
            ("z.txt", files::Kind::File),
        ]
        .into_iter()
        .map(|(name, kind)| entry_of(directory.join(name), kind, 0))
        .collect::<Vec<_>>();
        chooser.deliver_listed(request, directory.clone(), Ok(entries.into()));
        chooser.lay_out(WINDOW);
        chooser.answer_several(true);
        assert!(chooser.answers_several());
        assert_eq!(
            chooser.answer_paths(),
            vec![directory.clone()],
            "automatic highlight is not a chosen folder"
        );
        chooser.browser.select(0);
        chooser.browser.press_key_mod(Key::End, shift());
        assert_eq!(
            chooser.answer_paths(),
            vec![directory.join("a"), directory.join("b")]
        );
        assert_eq!(
            chooser.would_choose(),
            Some(Chosen::Path(directory.join("a")))
        );
        assert_eq!(
            chooser.confirm(),
            Outcome::Chose(Chosen::Path(directory.join("a")))
        );
        let words = chooser.answering_folder_words().unwrap();
        assert_eq!(words.0, format!("{} folders", crate::regional::integer(2)));
        assert_eq!(words.1, Some(format!("in {}", directory.display())));
        chooser.answer_several(false);
        assert!(chooser.answer_paths().is_empty());
        assert!(chooser.would_choose().is_none());
        chooser.browser.clear_selection();
        // Returning from an empty filter lands on the first row automatically,
        // without turning that keyboard starting point into a person's choice.
        let kinds = chooser.browser.kinds().clone();
        chooser.browser.filter.set("no-such-entry");
        chooser.browser.show_only(kinds.clone());
        assert!(chooser.browser.selection().is_none());
        chooser.browser.filter.set("");
        chooser.browser.show_only(kinds);
        assert!(chooser.browser.selection().is_some());
        assert!(chooser.browser.chosen_selection().is_none());
        assert_eq!(chooser.answer_paths(), vec![directory.clone()]);
        chooser.answer_several(true);
        chooser.check_replacements_when_choosing_folder(vec!["saved.txt".into()]);
        assert!(
            !chooser.answers_several(),
            "SaveFiles remains a single folder"
        );
        chooser.purpose = Purpose::Save;
        chooser.answer_several(true);
        assert!(!chooser.answers_several(), "SaveFile remains a single path");
    }

    #[test]
    fn a_folder_panel_answers_a_folder_rather_than_going_into_it() {
        let (scratch, mut chooser) = panel("folder-purpose", Purpose::Folder);
        chooser.offer(vec![files::Filter::only_folders()]);
        settle(&mut chooser, |chooser| !chooser.browser.reading_directory());
        assert_eq!(chooser.heading(), "Choose a folder");
        assert_eq!(chooser.verb(), "Choose");
        assert!(
            !chooser.opens_a_directory(),
            "the verb answers a folder here, so it never means going into one"
        );
        assert!(
            chooser.browser.rows().all(Entry::is_directory),
            "a folder panel lists no file that could not be chosen"
        );
        // Arriving highlights the first row so the keys have somewhere to
        // start, and nobody chose it: the answer is still the folder that was
        // walked into, which is what the panel says beside its verb.
        assert_eq!(
            chooser.browser.selection().map(|entry| entry.name.as_str()),
            Some("Bilder"),
            "the listing opens with its first row highlighted"
        );
        assert_eq!(
            chooser.would_choose(),
            Some(Chosen::Path(scratch.path.clone())),
            "a row the panel highlighted itself is not a folder anybody chose"
        );
        assert_eq!(chooser.answering_folder(), Some(scratch.path.clone()));
        // A folder the person chose is the folder the verb takes, rather than
        // a way into it.
        assert_eq!(click(&mut chooser, "Bilder", 1_000), Outcome::Nothing);
        assert_eq!(
            chooser.answering_folder(),
            Some(scratch.path.join("Bilder"))
        );
        assert_eq!(
            chooser.confirm(),
            Outcome::Chose(Chosen::Path(scratch.path.join("Bilder")))
        );

        // And a folder with nothing in it answers itself, which is how
        // somebody walks into the right place and says so.
        let empty = Directory::new("folder-purpose-empty");
        let mut chooser = new_chooser(Purpose::Folder, &empty.path);
        settle(&mut chooser, |chooser| !chooser.browser.reading_directory());
        assert_eq!(
            chooser.would_choose(),
            Some(Chosen::Path(empty.path.clone())),
            "with nothing to highlight the folder being looked at is the answer"
        );
    }

    /// The verb of a folder panel is only as clear as what it would answer
    /// with, so the panel says it: in the strip a Save panel names its file
    /// in, reported to an inventory, and following a folder somebody chose.
    #[test]
    fn a_folder_panel_says_which_folder_its_verb_would_answer_with() {
        let root = Directory::new("folder-answer-line");
        let folder = root.join("folder-answer-line");
        fs::create_dir_all(folder.join("Bilder")).expect("a folder");
        root.write("folder-answer-line/holiday.png", "0");
        root.write("folder-answer-line/notes.txt", "0");
        root.write("folder-answer-line/clip.mp4", "0");
        let mut chooser = new_chooser(Purpose::Folder, &folder);
        chooser.browser.finish_fixture_listing();
        chooser.lay_out(WINDOW);
        chooser.offer(vec![files::Filter::only_folders()]);
        settle(&mut chooser, |chooser| chooser.would_choose().is_some());
        let layout = chooser.layout().clone();
        assert!(!layout.answer.is_empty() && !layout.answer_label.is_empty());
        assert!(
            layout.panel.x <= layout.answer_label.x
                && layout.answer.right() <= layout.panel.right(),
            "the line stands inside the panel: {layout:?}"
        );
        assert!(
            layout.browser.bottom() <= layout.answer.y
                && layout.answer.bottom() <= layout.confirm.y,
            "the line stands between the listing and the verb: {layout:?}"
        );
        assert_eq!(
            layout.target(
                f64::from(layout.answer.x + 2),
                f64::from(layout.answer.centre_y())
            ),
            None,
            "a statement is not something to press"
        );

        // An inventory bounds how long a label is, which is one more reason
        // the name leads.
        let said = |chooser: &Chooser, name: &str| {
            let observed = inventory(chooser);
            assert!(observed.nodes_complete, "{observed:?}");
            let lines: Vec<_> = observed
                .nodes
                .iter()
                .filter(|node| node.role == "text")
                .map(|node| node.label.clone())
                .collect();
            assert!(
                lines
                    .iter()
                    .any(|line| line.starts_with(&format!("{name} in /"))),
                "{lines:?}"
            );
        };
        assert_eq!(
            chooser.answering_folder_words(),
            Some((
                "folder-answer-line".to_owned(),
                folder.parent().map(|parent| crate::localization::format(
                    "chooser.within",
                    &[("path", &parent.display().to_string())]
                ))
            ))
        );
        said(&chooser, "folder-answer-line");
        assert_eq!(click(&mut chooser, "Bilder", 1_000), Outcome::Nothing);
        chooser.lay_out(WINDOW);
        said(&chooser, "Bilder");
        seeddesk_app_ui::assert_inventory_sources!(inventory(&chooser), |x, y| {
            let mut hierarchy = Hierarchy::new();
            super::inspect::nodes(&chooser, &mut hierarchy, x, y);
            hierarchy.finish(x, y)
        });

        let mut pixels = vec![0_u8; (WINDOW.width * WINDOW.height * 4) as usize];
        let mut canvas = Canvas::new(&mut pixels, WINDOW.width, WINDOW.height, 1);
        super::paint::frame(&mut canvas, &chooser);

        // No other panel has the strip.
        let (_scratch, open) = panel("folder-answer-line-open", Purpose::Open);
        assert!(open.layout().answer.is_empty());
        assert_eq!(open.answering_folder(), None);
    }

    /// A window that *is* the question has no app behind it to keep visible.
    #[test]
    fn a_panel_filling_its_window_dims_nothing_and_cannot_be_dismissed_beside_itself() {
        let (_scratch, mut chooser) = panel("fills-window", Purpose::Open);
        let over_an_app = chooser.lay_out(WINDOW).clone();
        assert_eq!(over_an_app.scrim, WINDOW);
        assert!(over_an_app.panel.width < WINDOW.width);
        assert_eq!(
            over_an_app.target(2.0, 2.0),
            Some(Target::Scrim),
            "a panel over an app is dismissed beside itself"
        );

        chooser.fill_the_window();
        let whole = chooser.lay_out(WINDOW).clone();
        assert!(chooser.fills_the_window());
        assert_eq!(whole.panel, WINDOW);
        assert!(whole.scrim.is_empty(), "there is nothing behind it to dim");
        assert_ne!(whole.target(2.0, 2.0), Some(Target::Scrim));
    }

    #[test]
    fn a_filter_made_from_portal_rules_offers_what_those_rules_offer() {
        let globbed = files::Filter::offering(
            "Text documents",
            vec![seeddesk_ui::file_chooser::FilterRule::Glob(
                "*.txt".to_owned(),
            )],
        );
        assert!(globbed.offers_name("notes.txt"));
        assert!(!globbed.offers_name("holiday.png"));
        assert_eq!(globbed.default_extension(), Some("txt"));
        let typed = files::Filter::offering(
            "PNG images",
            vec![seeddesk_ui::file_chooser::FilterRule::MimeType(
                "image/png".to_owned(),
            )],
        );
        assert!(typed.offers_name("holiday.png"));
        assert!(!typed.offers_name("notes.txt"));
        assert!(files::Filter::only_folders().offers_folders_only());
        assert!(!files::Filter::everything().offers_folders_only());
    }

    #[test]
    fn inventory_tracks_name_focus_disabled_save_and_overwrite_modal() {
        let (_scratch, mut chooser) = panel("inventory-dialog", Purpose::Save);
        chooser.name.set("");
        let before = inventory(&chooser);
        assert!(before.nodes_complete, "{before:?}");
        assert!(before
            .nodes
            .iter()
            .any(|node| node.label == "Save" && !node.interaction.enabled));
        let area = chooser.layout().name;
        chooser.pointer_moved(Some((area.x + 2, area.y + 2)));
        chooser.press();
        chooser.release(1);
        let focused = inventory(&chooser);
        assert!(focused
            .nodes
            .iter()
            .any(|node| node.role == "text-field" && node.interaction.focused == Some(true)));
        chooser.name.set("notes.txt");
        saving(&mut chooser, Chooser::confirm);
        let overwrite = inventory(&chooser);
        assert!(overwrite.nodes_complete, "{overwrite:?}");
        let buttons: Vec<_> = overwrite
            .nodes
            .iter()
            .filter(|node| node.interaction.supports_press)
            .map(|node| node.label.as_str())
            .collect();
        assert_eq!(buttons.len(), 2, "{buttons:?}");
        assert!(buttons.contains(&"Replace") && buttons.contains(&"Keep existing"));
        seeddesk_app_ui::assert_inventory_sources!(overwrite, |x, y| {
            let mut hierarchy = Hierarchy::new();
            super::inspect::nodes(&chooser, &mut hierarchy, x, y);
            hierarchy.finish(x, y)
        });
    }

    #[test]
    fn a_panel_over_its_apps_window_covers_the_words_behind_it() {
        use crate::text::Align;
        let (_scratch, chooser) = panel("panel-covers", Purpose::Open);
        assert!(!chooser.fills_the_window());
        let scrim = chooser.layout().scrim;
        let (width, height) = (WINDOW.width, WINDOW.height);
        let mut bytes = vec![0_u8; (width * height * 4) as usize];
        let shown = |with_panel: bool, bytes: &mut Vec<u8>| {
            crate::shown_text::recording(Vec::new(), (1, (width, height)), || {
                let mut canvas = Canvas::new(bytes, width, height, 1);
                chooser.browser.text.draw_in(
                    &mut canvas,
                    crate::geom::Rect::new(scrim.x, scrim.y, 100, 20),
                    Align::Left,
                    "Behind",
                    crate::theme::text_size(),
                    0xffff_ffff,
                );
                if with_panel {
                    crate::chooser::paint::frame(&mut canvas, &chooser);
                }
            })
            .1
        };
        let over = |shown: &seeddesk_ui::shown_text::ShownText| {
            shown
                .stack_at(scrim.x as f32 + 5.0, scrim.y as f32 + 10.0)
                .join("\n")
        };
        let alone = over(&shown(false, &mut bytes));
        assert!(alone.contains("Behind"), "{alone}");
        let covered = shown(true, &mut bytes);
        assert!(
            !seeddesk_ui::shown_text::TextSelection::takes_press(
                &covered,
                scrim.x as f32 + 5.0,
                scrim.y as f32 + 10.0,
                true
            ),
            "{}",
            over(&covered)
        );
    }

    #[test]
    fn the_name_field_stands_in_a_frame_and_takes_the_caret_where_its_letters_are() {
        use crate::field_input::Host as _;
        let (_scratch, mut chooser) = panel("name-frame", Purpose::Save);
        chooser.name.set("holiday.png");
        let area = chooser.layout().name;
        assert!(chooser.focus_text_field_at(f64::from(area.x + 1), f64::from(area.centre_y())));
        let content = chooser.text_field().unwrap().area;
        assert_eq!(content, crate::controls::field_text_area(area));
        assert!(content.x > area.x && content.right() < area.right());

        let (width, height) = (WINDOW.width, WINDOW.height);
        let mut bytes = vec![0_u8; (width * height * 4) as usize];
        crate::chooser::paint::frame(&mut Canvas::new(&mut bytes, width, height, 1), &chooser);
        crate::frame_png::keep(&bytes, width, height, 1);
        let pixel = |x: i32, y: i32| {
            let at = ((y * width + x) * 4) as usize;
            u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
        };
        assert_eq!(
            pixel(area.centre_x(), area.y),
            crate::theme::field_edge_focused(),
            "the field being typed in has its frame lit"
        );
        // The gap between the frame and the first letter stays empty.
        let inside = pixel(area.x + 3, area.centre_y());
        assert!((area.y + 4..area.bottom() - 4).all(|y| pixel(area.x + 3, y) == inside));
    }

    #[test]
    fn a_larger_look_answers_an_open_question_with_the_file_looked_at() {
        use crate::test_helpers::plain;
        for by_pointer in [false, true] {
            let (scratch, mut chooser) = panel("chooser-look-open", Purpose::Open);
            chooser.call_it("Attach a file", "Attach");
            select(&mut chooser, "clip.mp4");
            assert_eq!(chooser.press_char(plain(), " "), Outcome::Nothing);
            assert_eq!(chooser.press_key(Key::Right), Outcome::Nothing);
            chooser.browser.work_now();
            let dialog = chooser.browser.dialog.as_ref().expect("the look");
            assert_eq!(dialog.title, "holiday.png");
            assert_eq!(dialog.buttons(), ["Close", "Attach"]);
            chooser.browser.take_requests();
            let outcome = if by_pointer {
                let frame = chooser.browser.layout_now().dialog.unwrap().frame;
                chooser.click_rect(frame.buttons[1], 1)
            } else {
                chooser.press_key(Key::Enter)
            };
            assert_eq!(
                outcome,
                Outcome::Chose(Chosen::Path(scratch.join("holiday.png")))
            );
            assert!(chooser.browser.dialog.is_none());
            assert!(
                !chooser
                    .browser
                    .has_request(|request| matches!(request, crate::app::Request::Open { .. })),
                "no program is started"
            );
        }
    }

    #[test]
    fn a_larger_look_in_a_save_question_only_closes_and_names_the_file_stepped_to() {
        use crate::test_helpers::plain;
        let (_scratch, mut chooser) = panel("chooser-look-save", Purpose::Save);
        chooser.press_key(Key::Tab);
        select(&mut chooser, "clip.mp4");
        chooser.press_char(plain(), " ");
        chooser.press_key(Key::Right);
        chooser.browser.work_now();
        assert_eq!(chooser.name.text(), "holiday.png");
        let dialog = chooser.browser.dialog.as_ref().expect("the look");
        assert_eq!(dialog.buttons(), ["Close"]);
        chooser.browser.take_requests();
        assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
        assert!(chooser.browser.dialog.is_none());
        assert!(chooser.replacing().is_none() && !chooser.inspecting_choice());
        assert!(!chooser
            .browser
            .has_request(|request| matches!(request, crate::app::Request::Open { .. })));
    }

    #[test]
    fn side_buttons_walk_the_browsers_history_but_not_behind_a_question() {
        let (scratch, mut chooser) = panel("chooser-side-buttons", Purpose::Folder);
        assert!(!chooser.step_history(false), "nowhere to go back to");
        chooser.browser.go(&scratch.join("Bilder"));
        chooser.browser.finish_fixture_checks();
        assert!(chooser.step_history(false));
        assert_eq!(chooser.browser.directory, scratch.path);
        assert!(chooser.step_history(true));
        assert_eq!(chooser.browser.directory, scratch.join("Bilder"));
        chooser.browser.finish_fixture_listing();
        chooser.ask_to_replace(scratch.join("Bilder"), vec![scratch.join("Bilder/notes")]);
        assert!(chooser.question_stands());
        assert!(!chooser.step_history(false));
        assert_eq!(chooser.browser.directory, scratch.join("Bilder"));
    }

    fn names(chooser: &Chooser) -> Vec<String> {
        chooser.browser.row_names()
    }

    #[track_caller]
    fn select(chooser: &mut Chooser, name: &str) {
        let index = names(chooser)
            .iter()
            .position(|drawn| drawn == name)
            .unwrap_or_else(|| panic!("{name} is not listed: {:?}", names(chooser)));
        chooser.browser.select(index);
    }

    /// Pumps worker-thread events until `until` holds; the 60s deadline only catches a hung worker
    /// so loaded machines never flake.
    fn settle(chooser: &mut Chooser, until: impl Fn(&Chooser) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            chooser.lay_out(WINDOW);
            if until(chooser) {
                return;
            }
            let event = deadline
                .checked_duration_since(std::time::Instant::now())
                .and_then(|remaining| own_events(chooser).recv_timeout(remaining).ok());
            let Some(event) = event else {
                panic!(
                    "the panel never settled; it is in {} showing {:?}; name {:?}, selected {:?}, \
                     chosen {:?}, pending {}, reading {}, choices {}, intent {}, following {:?}",
                    chooser.browser.directory.display(),
                    names(chooser),
                    chooser.name.text(),
                    chooser.browser.selection().map(|entry| entry.name.as_str()),
                    chooser
                        .browser
                        .chosen_selection()
                        .map(|entry| entry.name.as_str()),
                    chooser.browser.listing_selection_pending(),
                    chooser.browser.reading_directory(),
                    chooser.browser.choices(),
                    chooser.browser.file_manager_revision(),
                    chooser.following_name.as_ref().map(|following| (
                        following.choices,
                        following.intent,
                        following.name.as_str(),
                        following.model == chooser.browser.listing_model(),
                    )),
                );
            };
            chooser.worker_event(event);
        }
    }

    /// Runs `finish` and, if `chooser.inspecting` is active, waits for the file worker's async
    /// exists/directory check to settle the outcome.
    fn saving(chooser: &mut Chooser, finish: impl FnOnce(&mut Chooser) -> Outcome) -> Outcome {
        let outcome = finish(chooser);
        if outcome != Outcome::Nothing || chooser.inspecting.is_none() {
            return outcome;
        }
        settle(chooser, |chooser| {
            chooser.inspecting.is_none() && !chooser.browser.fixture_navigation_pending()
        });
        chooser.take_outcome().unwrap_or(Outcome::Nothing)
    }

    #[track_caller]
    fn click(chooser: &mut Chooser, name: &str, time: u32) -> Outcome {
        let (_, row) = chooser.browser.row_of_name(name);
        chooser.click_rect(row, time)
    }

    fn choose_save_row(chooser: &mut Chooser, name: &str, time: u32) {
        let before = chooser.browser.choices();
        assert_eq!(click(chooser, name, time), Outcome::Nothing);
        assert_ne!(
            chooser.browser.choices(),
            before,
            "the displayed {name} row was chosen"
        );
        assert!(chooser.following_name.is_some() || chooser.name.text() == name);
        settle(chooser, |chooser| chooser.name.text() == name);
    }

    #[test]
    fn a_filter_offers_the_kinds_it_names_and_every_directory() {
        let (_scratch, mut chooser) = panel("filter", Purpose::Open);
        chooser.offer(vec![
            files::Filter::named("Pictures", ["png", "JPG"]),
            files::Filter::everything(),
        ]);
        let listed = names(&chooser);
        assert!(listed.contains(&"holiday.png".to_owned()));
        assert!(
            listed.contains(&"Bilder".to_owned()),
            "a directory is how the browser reaches a picture"
        );
        assert!(!listed.contains(&"notes.txt".to_owned()));
        assert!(!listed.contains(&"clip.mp4".to_owned()));

        chooser.use_filter(1);
        assert!(names(&chooser).contains(&"notes.txt".to_owned()));
    }

    #[test]
    fn an_extension_is_matched_whatever_case_it_is_written_in() {
        let filter = files::Filter::named("Pictures", [".PNG"]);
        assert!(filter.offers_name("holiday.png"));
        assert!(filter.offers_name("HOLIDAY.PNG"));
        assert!(!filter.offers_name("holiday.txt"));
        assert!(!filter.offers_name("holiday"));
    }

    #[test]
    fn a_saved_name_is_given_the_filters_own_ending() {
        let (_scratch, mut chooser) = panel("ending", Purpose::Save);
        chooser.offer(vec![files::Filter::named("Pictures", ["png", "jpg"])]);
        chooser.name.set("holiday");
        let Some(Chosen::Path(path)) = chooser.would_choose() else {
            panic!("a Save panel with a name chooses a path");
        };
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("holiday.png")
        );

        chooser.name.set("holiday.jpg");
        let Some(Chosen::Path(path)) = chooser.would_choose() else {
            panic!("a path");
        };
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("holiday.jpg")
        );
    }

    /// A typed `~/` saves under the home folder, wherever the panel is
    /// looking, as Open's field and the address bar read it.
    #[test]
    fn a_saved_name_typed_from_home_saves_under_the_home_folder() {
        let (scratch, mut chooser) = panel("save-home", Purpose::Save);
        chooser.browser.go(&scratch.path.join("Bilder"));
        chooser.browser.finish_fixture_checks();
        chooser.browser.finish_fixture_listing();
        assert_eq!(chooser.browser.directory, scratch.path.join("Bilder"));
        chooser.name.set("~/fresh.txt");
        let outcome = saving(&mut chooser, Chooser::confirm);
        assert_eq!(
            outcome,
            Outcome::Chose(Chosen::Path(scratch.path.join("fresh.txt"))),
            "not a folder called ~ inside the one being looked at"
        );
    }

    #[test]
    fn switching_the_filter_takes_a_typed_name_with_it() {
        let (_scratch, mut chooser) = panel("switch", Purpose::Save);
        chooser.offer(vec![
            files::Filter::named("Pictures", ["png"]),
            files::Filter::named("Film", ["mp4"]),
        ]);
        chooser.suggest("holiday");
        assert_eq!(chooser.name.text(), "holiday.png");
        chooser.use_filter(1);
        assert_eq!(chooser.name.text(), "holiday.mp4");
    }

    #[test]
    fn saving_over_a_file_asks_first() {
        let (scratch, mut chooser) = panel("replace", Purpose::Save);
        chooser.name.set("notes.txt");
        assert_eq!(saving(&mut chooser, Chooser::confirm), Outcome::Nothing);
        assert_eq!(
            chooser.replacing(),
            Some(scratch.path.join("notes.txt").as_path())
        );

        assert_eq!(chooser.action_label(), "Replace");
        assert_eq!(chooser.cancellation_label(), "Keep existing");
        assert!(chooser.layout().replacement.is_some());
        assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);
        assert!(
            chooser.replacing().is_none(),
            "refusing puts the question away"
        );
        assert!(chooser.layout().replacement.is_none());

        chooser.name.set("notes.txt");
        assert_eq!(saving(&mut chooser, Chooser::confirm), Outcome::Nothing);
        assert_eq!(
            chooser.press_key(Key::Enter),
            Outcome::Chose(Chosen::Path(scratch.path.join("notes.txt")))
        );
    }

    /// The bug this confirmation used to have was specifically a pointer bug:
    /// the chooser remembered its question but kept drawing and pressing the
    /// original Save button, so no visible control could answer yes.
    #[test]
    fn the_overwrite_question_has_pointer_answers_and_blocks_the_browser() {
        let (scratch, mut chooser) = panel("replace-pointer", Purpose::Save);
        chooser.name.set("notes.txt");
        let old_save = chooser.layout().confirm;
        assert_eq!(saving(&mut chooser, Chooser::confirm), Outcome::Nothing);
        let layout = chooser.layout().clone();
        let question = layout.replacement.clone().expect("an overwrite question");

        let middle = |rect: Rect| {
            (
                f64::from(rect.x) + f64::from(rect.width) / 2.0,
                f64::from(rect.y) + f64::from(rect.height) / 2.0,
            )
        };
        let (save_x, save_y) = middle(old_save);
        assert_eq!(
            layout.target(save_x, save_y),
            None,
            "a fast second click must not approve an as-yet unseen question"
        );
        let (name_x, name_y) = middle(layout.name);
        assert_eq!(layout.target(name_x, name_y), None);
        let (x, y) = middle(question.confirm());
        assert_eq!(layout.target(x, y), Some(Target::Confirm));
        chooser.pointer_moved(Some((x as i32, y as i32)));
        assert!(chooser.press());
        assert_eq!(
            chooser.release(1),
            Outcome::Chose(Chosen::Path(scratch.path.join("notes.txt")))
        );
    }

    #[test]
    fn point_at_names_the_overwrite_choice() {
        let (_scratch, mut chooser) = panel("replace-inspection", Purpose::Save);
        chooser.name.set("notes.txt");
        assert_eq!(saving(&mut chooser, Chooser::confirm), Outcome::Nothing);
        let layout = chooser.lay_out(WINDOW).clone();
        let question = layout.replacement.expect("an overwrite question");
        let (x, y) = (
            f64::from(question.confirm().x) + f64::from(question.confirm().width) / 2.0,
            f64::from(question.confirm().y) + f64::from(question.confirm().height) / 2.0,
        );
        let mut hierarchy = Hierarchy::new();
        assert!(super::inspect::nodes(&chooser, &mut hierarchy, x, y));
        let payload = hierarchy.finish(x, y).expect("an answer");
        let labels: Vec<&str> = payload
            .nodes
            .iter()
            .map(|node| node.label.as_str())
            .collect();
        assert!(labels.contains(&"Replace existing file?"), "{labels:?}");
        assert_eq!(labels.last().copied(), Some("Replace"));
    }

    #[test]
    fn the_overwrite_question_is_visibly_a_dialog_with_a_dangerous_action() {
        let (_scratch, mut chooser) = panel("replace-paint", Purpose::Save);
        chooser.name.set("notes.txt");
        assert_eq!(saving(&mut chooser, Chooser::confirm), Outcome::Nothing);
        let question = chooser
            .layout()
            .replacement
            .clone()
            .expect("an overwrite question");
        let width = usize::try_from(WINDOW.width).expect("a width");
        let height = usize::try_from(WINDOW.height).expect("a height");
        let mut bytes = vec![0_u8; width * height * 4];
        let mut canvas = Canvas::new(&mut bytes, WINDOW.width, WINDOW.height, 1);
        canvas.clear(0xff00ff00);
        super::paint::frame(&mut canvas, &chooser);

        assert_eq!(
            canvas.pixel(
                question.frame.panel.x + question.frame.panel.width / 2,
                question.frame.panel.y + 4
            ),
            crate::theme::role_dialog(),
            "the overwrite question has a panel of its own"
        );
        assert_eq!(
            canvas.pixel(question.confirm().x + 4, question.confirm().centre_y()),
            crate::theme::role_button_danger(),
            "Replace is drawn as the destructive choice"
        );
    }

    /// In Folder mode, the app supplies conflicting filenames because the chooser only returns the
    /// folder; the chooser still requires overwrite confirmation before returning it.
    #[test]
    fn a_set_of_files_saved_into_a_folder_asks_about_those_already_there() {
        let (scratch, mut chooser) = panel("replace-into-folder", Purpose::Folder);
        let folder = scratch.path.join("Bilder");
        let existing = vec![folder.join("one.txt"), folder.join("two.txt")];
        chooser.ask_to_replace(folder.clone(), Vec::new());
        assert!(
            chooser.replacing().is_none(),
            "nothing is asked about no files"
        );

        chooser.ask_to_replace(folder.clone(), existing.clone());
        assert_eq!(chooser.replacing(), Some(folder.as_path()));
        assert_eq!(chooser.replacing_files(), existing.as_slice());
        assert_eq!(chooser.replacement_title(), "Replace existing files?");
        assert_eq!(chooser.replacement_name().as_deref(), Some("2 files"));
        let detail = chooser.replacement_detail();
        assert!(detail.contains("Bilder"), "{detail}");
        assert!(detail.starts_with("They are already in"), "{detail}");
        assert_eq!(chooser.action_label(), "Replace");
        assert_eq!(chooser.cancellation_label(), "Keep existing");

        // The question is modal at once: the browser behind it is out of
        // reach before any frame has been drawn.
        let layout = chooser.layout().clone();
        let question = layout.replacement.clone().expect("the question stands");
        let browser = layout.browser;
        assert_eq!(
            layout.target(f64::from(browser.centre_x()), f64::from(browser.centre_y())),
            None
        );

        assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);
        assert!(chooser.replacing().is_none(), "keeping them puts it away");
        assert!(chooser.replacing_files().is_empty());

        chooser.ask_to_replace(folder.clone(), existing);
        let (x, y) = (
            f64::from(question.confirm().centre_x()),
            f64::from(question.confirm().centre_y()),
        );
        chooser.pointer_moved(Some((x as i32, y as i32)));
        assert!(chooser.press());
        assert_eq!(
            chooser.release(1),
            Outcome::Chose(Chosen::Path(folder)),
            "agreeing answers with the folder"
        );
    }

    #[test]
    fn the_overwrite_question_names_one_file_already_in_a_folder() {
        let (scratch, mut chooser) = panel("replace-one-in-folder", Purpose::Folder);
        let folder = scratch.path.join("Bilder");
        chooser.ask_to_replace(folder.clone(), vec![folder.join("one.txt")]);
        assert_eq!(chooser.replacement_title(), "Replace existing file?");
        assert_eq!(chooser.replacement_name().as_deref(), Some("one.txt"));
        let detail = chooser.replacement_detail();
        assert!(detail.starts_with("It is already in Bilder."), "{detail}");

        // Saving over the one file a Save as names still says only what
        // becomes of it, because that file is what the person chose.
        let (_scratch, mut saving) = panel("replace-detail", Purpose::Save);
        saving.name.set("notes.txt");
        assert_eq!(
            self::saving(&mut saving, Chooser::confirm),
            Outcome::Nothing
        );
        assert_eq!(
            saving.replacement_detail(),
            "Its current contents will be overwritten."
        );
        assert_eq!(saving.replacing_files().len(), 1);
    }

    #[test]
    fn the_question_about_a_folder_draws_its_whole_sentence() {
        let (scratch, mut chooser) = panel("replace-into-folder-paint", Purpose::Folder);
        let folder = scratch.path.join("Bilder");
        chooser.ask_to_replace(
            folder.clone(),
            vec![folder.join("one.txt"), folder.join("two.txt")],
        );
        let question = chooser
            .layout()
            .replacement
            .clone()
            .expect("an overwrite question");
        let width = usize::try_from(WINDOW.width).expect("a width");
        let height = usize::try_from(WINDOW.height).expect("a height");
        let mut bytes = vec![0_u8; width * height * 4];
        let mut canvas = Canvas::new(&mut bytes, WINDOW.width, WINDOW.height, 1);
        canvas.clear(0xff00ff00);
        super::paint::frame(&mut canvas, &chooser);
        let shown = &question.frame.lines;
        assert!(shown.len() > 2, "{shown:?}");
        assert_eq!(shown[0].1, "2 files");
        let said = shown[1..]
            .iter()
            .map(|(_, line)| line.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(said, chooser.replacement_detail());
        for (line, (row, _)) in shown.iter().enumerate() {
            let written = (row.x..row.right()).any(|x| {
                (row.y..row.bottom()).any(|y| canvas.pixel(x, y) != crate::theme::role_dialog())
            });
            assert!(written, "line {line} of the detail is blank");
        }
        drop(canvas);
        crate::frame_png::keep(&bytes, WINDOW.width, WINDOW.height, 1);
    }

    #[test]
    fn saving_under_a_new_name_finishes_without_asking() {
        let (scratch, mut chooser) = panel("new-name", Purpose::Save);
        chooser.name.set("fresh.txt");
        assert_eq!(
            saving(&mut chooser, Chooser::confirm),
            Outcome::Chose(Chosen::Path(scratch.path.join("fresh.txt")))
        );
        assert!(chooser.replacing().is_none());
    }

    /// A folder pasted over the suggested name is where the file should go:
    /// saving made a file called after the folder instead.
    #[test]
    fn a_folder_in_the_name_field_is_gone_to_and_the_suggestion_comes_back() {
        let (scratch, mut chooser) = panel("folder-name", Purpose::Save);
        chooser.suggest("report.txt");
        let folder = scratch.path.join("Bilder");
        chooser.name.set(format!("  {}  ", folder.display()));
        assert_eq!(saving(&mut chooser, Chooser::confirm), Outcome::Nothing);
        assert_eq!(chooser.browser.directory, folder);
        assert_eq!(chooser.name.text(), "report.txt");
        assert!(chooser.replacing().is_none());

        chooser.browser.go(&scratch.path);
        chooser.browser.finish_fixture_checks();
        settle(&mut chooser, |chooser| !chooser.browser.reading_directory());
        chooser.name.set("Bilder");
        assert_eq!(saving(&mut chooser, Chooser::confirm), Outcome::Nothing);
        assert_eq!(chooser.browser.directory, folder);
        assert_eq!(chooser.name.text(), "report.txt");
        settle(&mut chooser, |chooser| !chooser.browser.reading_directory());
        assert_eq!(
            saving(&mut chooser, Chooser::confirm),
            Outcome::Chose(Chosen::Path(folder.join("report.txt")))
        );
    }

    /// A Save destination behind a link, which only the file worker checks,
    /// and the identity of the question the panel sent about it.
    fn inspect_linked(
        chooser: &mut Chooser,
        receiver: &std::sync::mpsc::Receiver<crate::app::Request>,
        path: &std::path::Path,
    ) -> u64 {
        chooser.name.set(path.to_string_lossy());
        crate::field_input::Host::text_field_changed(chooser);
        assert_eq!(chooser.confirm(), Outcome::Nothing);
        assert!(!chooser.confirm_enabled(), "the check holds Save");
        match receiver.try_recv().unwrap() {
            crate::app::Request::InspectOwnedPath {
                request,
                path: asked,
            } => {
                assert_eq!(asked, path);
                request
            }
            other => panic!("expected an owned destination check, got {other:?}"),
        }
    }

    fn inspected(request: u64, path: &std::path::Path) -> crate::worker::Event {
        crate::worker::Event::OwnedPathInspected {
            request,
            path: path.to_path_buf(),
            exists: Ok(false),
            directory: false,
        }
    }

    #[test]
    fn an_obsolete_destination_check_never_holds_a_newer_save() {
        let (scratch, mut chooser) = panel("obsolete-inspection", Purpose::Save);
        let linked = scratch.path.join("linked");
        std::os::unix::fs::symlink(scratch.path.join("Bilder"), &linked).unwrap();
        let (requests, receiver) = std::sync::mpsc::channel();
        set_requests(&mut chooser, requests);
        let remote = linked.join("report.txt");
        let first = inspect_linked(&mut chooser, &receiver, &remote);

        // The person chooses another destination while the old check is slow.
        // Save is theirs at once; its own check cannot be settled by the old one.
        let local = scratch.path.join("local.txt");
        chooser.name.set(local.to_string_lossy());
        crate::field_input::Host::text_field_changed(&mut chooser);
        assert!(chooser.confirm_enabled());
        assert_eq!(chooser.confirm(), Outcome::Nothing);
        let local_request = match receiver.try_recv().unwrap() {
            crate::app::Request::InspectOwnedPath { request, path } => {
                assert_eq!(path, local);
                request
            }
            other => panic!("the newer Save owns a destination check: {other:?}"),
        };
        assert_ne!(local_request, first);
        chooser.worker_event(inspected(first, &remote));
        assert!(
            chooser.inspecting_choice(),
            "the old reply cannot finish the newer Save"
        );
        assert_eq!(chooser.outcome, None);
        chooser.worker_event(inspected(local_request, &local));
        assert_eq!(
            chooser.take_outcome(),
            Some(Outcome::Chose(Chosen::Path(local)))
        );

        chooser.outcome = None;
        assert!(chooser.worker_event(inspected(first, &remote)));
        assert_eq!(chooser.outcome, None);

        // Back to the first destination, a new question is asked; the old
        // answer about the same path is not mistaken for its answer.
        let second = inspect_linked(&mut chooser, &receiver, &remote);
        assert_ne!(first, second);
        chooser.worker_event(inspected(first, &remote));
        assert!(
            !chooser.confirm_enabled(),
            "only the newer answer settles it"
        );
        assert_eq!(chooser.outcome, None);
        chooser.worker_event(inspected(second, &remote));
        assert_eq!(
            chooser.take_outcome(),
            Some(Outcome::Chose(Chosen::Path(remote)))
        );
    }

    #[test]
    fn a_destination_check_that_will_never_be_answered_releases_save() {
        let (scratch, mut chooser) = panel("lost-inspection", Purpose::Save);
        let linked = scratch.path.join("linked");
        std::os::unix::fs::symlink(scratch.path.join("Bilder"), &linked).unwrap();
        let (requests, receiver) = std::sync::mpsc::channel();
        set_requests(&mut chooser, requests);
        let path = linked.join("report.txt");

        inspect_linked(&mut chooser, &receiver, &path);
        chooser.worker_event(crate::worker::Event::WorkerStopped(
            crate::worker::WorkerSource::MainListing,
        ));
        assert!(!chooser.confirm_enabled());
        chooser.worker_event(crate::worker::Event::WorkerStopped(
            crate::worker::WorkerSource::File,
        ));
        assert!(chooser.confirm_enabled());

        let request = inspect_linked(&mut chooser, &receiver, &path);
        chooser.worker_event(crate::worker::Event::RequestUndelivered(Box::new(
            crate::app::Request::InspectOwnedPath {
                request: request + 1,
                path: path.clone(),
            },
        )));
        assert!(
            !chooser.confirm_enabled(),
            "another question's loss holds nothing"
        );
        assert!(
            chooser.worker_event(crate::worker::Event::RequestUndelivered(Box::new(
                crate::app::Request::InspectOwnedPath {
                    request,
                    path: path.clone(),
                },
            )))
        );
        assert!(chooser.confirm_enabled());
        assert!(chooser
            .browser
            .notice
            .text()
            .contains("file worker stopped"));
    }

    #[test]
    fn a_worker_inspected_folder_restores_the_save_name_instead_of_asking_to_replace() {
        let (scratch, mut chooser) = panel("worker-folder-name", Purpose::Save);
        let folder = scratch.path.join("linked-folder");
        std::os::unix::fs::symlink(scratch.path.join("Bilder"), &folder).unwrap();
        chooser.suggest("report.txt");
        chooser.name.set(folder.to_string_lossy());
        let (requests, receiver) = std::sync::mpsc::channel();
        set_requests(&mut chooser, requests);
        assert_eq!(chooser.confirm(), Outcome::Nothing);
        assert_eq!(
            chooser
                .inspecting
                .as_ref()
                .map(|inspecting| &inspecting.path),
            Some(&folder)
        );
        let request = receiver.try_recv().unwrap();
        let Ok(reply) = crate::worker::check_answer(request) else {
            panic!("the inspection is a check");
        };
        assert!(matches!(&reply, crate::worker::Event::OwnedPathInspected {
            path, exists: Ok(true), directory: true, ..
        } if path == &folder));
        chooser.worker_event(reply);
        assert!(chooser.inspecting.is_none());
        chooser.browser.finish_fixture_checks();
        assert_eq!(chooser.browser.directory, folder);
        assert_eq!(chooser.name.text(), "report.txt");
        assert!(chooser.replacing().is_none());
        assert_eq!(chooser.outcome, None);
    }

    #[test]
    fn confirming_a_directory_goes_into_it() {
        let (scratch, mut chooser) = panel("into", Purpose::Open);
        select(&mut chooser, "Bilder");
        assert_eq!(chooser.confirm(), Outcome::Nothing);
        chooser.browser.finish_fixture_checks();
        assert_eq!(chooser.browser.directory, scratch.path.join("Bilder"));
    }

    /// Lands the listing on its first row of its own accord, as arriving
    /// or leaving an empty filter does: somewhere to start, no choice.
    fn land_on_first_row(chooser: &mut Chooser) {
        let kinds = chooser.browser.kinds().clone();
        chooser.browser.filter.set("no-such-entry");
        chooser.browser.show_only(kinds.clone());
        chooser.browser.filter.set("");
        chooser.browser.show_only(kinds);
        assert!(chooser.browser.selection().is_some());
        assert!(!chooser.browser.selection_was_chosen());
    }

    /// An auto-highlighted first row is not a user choice (ignored by Enter, the verb, and
    /// `would_choose`); first Enter selects it and second confirms, enabling keyboard-only
    /// confirmation in single-file folders.
    #[test]
    fn open_answers_only_a_row_the_person_chose() {
        let scratch = Directory::new("open-arrival");
        scratch.write("notes.txt", "0");
        let mut chooser = new_chooser(Purpose::Open, &scratch.path);
        chooser.browser.finish_fixture_listing();
        chooser.lay_out(WINDOW);
        land_on_first_row(&mut chooser);
        assert_eq!(chooser.would_choose(), None);
        assert_eq!(
            chooser.confirm(),
            Outcome::Nothing,
            "the verb answers nothing"
        );
        assert!(!chooser.browser.selection_was_chosen());
        assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
        assert!(
            chooser.browser.selection_was_chosen(),
            "Enter chose the row"
        );
        assert_eq!(
            chooser.press_key(Key::Enter),
            Outcome::Chose(Chosen::Path(scratch.path.join("notes.txt")))
        );

        // A row the person clicked answers at once.
        let mut chooser = new_chooser(Purpose::Open, &scratch.path);
        chooser.browser.finish_fixture_listing();
        chooser.lay_out(WINDOW);
        land_on_first_row(&mut chooser);
        assert_eq!(click(&mut chooser, "notes.txt", 1_000), Outcome::Nothing);
        assert_eq!(
            chooser.press_key(Key::Enter),
            Outcome::Chose(Chosen::Path(scratch.path.join("notes.txt")))
        );
    }

    #[test]
    fn opening_answers_the_file_that_was_chosen() {
        let (scratch, mut chooser) = panel("open", Purpose::Open);
        select(&mut chooser, "notes.txt");
        assert_eq!(
            chooser.confirm(),
            Outcome::Chose(Chosen::Path(scratch.path.join("notes.txt")))
        );
    }

    /// A double click in an Open panel answers that panel. It must not ask the
    /// machine's default handler to open the file and leave the host app's
    /// question standing.
    #[test]
    fn double_clicking_a_file_answers_the_open_panel() {
        let (scratch, mut chooser) = panel("double-click-file", Purpose::Open);
        assert_eq!(click(&mut chooser, "notes.txt", 1_000), Outcome::Nothing);
        assert_eq!(
            click(&mut chooser, "notes.txt", 1_150),
            Outcome::Chose(Chosen::Path(scratch.path.join("notes.txt")))
        );
        assert!(
            chooser.browser.take_requests().is_empty(),
            "the embedded browser tried to open the chosen file itself"
        );
    }

    #[test]
    fn double_clicking_a_directory_enters_it_without_finishing_the_panel() {
        let (scratch, mut chooser) = panel("double-click-directory", Purpose::Open);
        assert_eq!(click(&mut chooser, "Bilder", 1_000), Outcome::Nothing);
        assert_eq!(click(&mut chooser, "Bilder", 1_150), Outcome::Nothing);
        chooser.browser.finish_fixture_checks();
        assert_eq!(chooser.browser.directory, scratch.path.join("Bilder"));
    }

    /// Navigating in a filtered Save panel auto-highlights an existing matching file; treating that
    /// highlight as chosen would silently replace the typed suggestion and prompt to overwrite the
    /// wrong file.
    #[test]
    fn a_typed_save_name_follows_only_a_new_deliberate_file_choice() {
        let (scratch, mut chooser) = panel("save-name-choice", Purpose::Save);
        for n in 0..100 {
            seeddesk_atomic_file::write(scratch.path.join(format!("z-{n:03}.txt")), "0").unwrap();
        }
        chooser.naming = false;
        chooser.press_key(Key::F5);
        settle(&mut chooser, |c| !c.browser.reading_directory());
        choose_save_row(&mut chooser, "notes.txt", 1000);
        assert_eq!(chooser.name.text(), "notes.txt");
        chooser.name.set("draft.txt");
        let toolbar = crate::layout::compute(&chooser.browser).toolbar;
        let next = toolbar
            .views()
            .find(|(_, view)| *view != chooser.browser.view)
            .unwrap()
            .0;
        chooser.pointer_moved(Some((next.centre_x(), next.centre_y())));
        chooser.press();
        chooser.release(2000);
        assert_eq!(chooser.name.text(), "draft.txt");
        let table = crate::layout::table(&chooser.browser);
        assert!(!table.bar.thumb.is_empty());
        let thumb = table.bar.thumb;
        chooser.pointer_moved(Some((thumb.centre_x(), thumb.centre_y())));
        chooser.press();
        chooser.release(3000);
        assert_eq!(chooser.name.text(), "draft.txt");
        chooser.naming = false;
        chooser.press_key(Key::F5);
        settle(&mut chooser, |c| !c.browser.reading_directory());
        assert_eq!(chooser.name.text(), "draft.txt");
        choose_save_row(&mut chooser, "notes.txt", 4000);
        assert_eq!(chooser.name.text(), "notes.txt");
        chooser.name.set("draft.txt");
        let index = chooser.browser.selected.unwrap();
        let (key, target) = if index + 1 < chooser.browser.row_count() {
            (Key::Down, index + 1)
        } else {
            (Key::Up, index - 1)
        };
        let expected_name = chooser.browser.row(target).unwrap().name.clone();
        let choices = chooser.browser.choices();
        chooser.key(key, plain(), None);
        assert!(chooser.browser.choices() > choices);
        settle(&mut chooser, |c| c.name.text() == expected_name);
        assert_eq!(
            chooser
                .browser
                .listing_chosen_selection()
                .map(|entry| entry.name.as_str()),
            Some(expected_name.as_str())
        );
        chooser.browser.select(chooser.browser.row_count() - 1);
        chooser.name.set("draft.txt");
        chooser.press_key(Key::Down);
        assert_eq!(
            chooser.name.text(),
            "draft.txt",
            "an arrow at the end chose nothing new"
        );
        let choices = chooser.browser.choices();
        chooser.browser.scroll_by(-1000);
        assert_eq!(chooser.browser.scroll.offset(), 0);
        chooser.press_key(Key::End);
        assert!(chooser.browser.scroll.offset() > 0);
        assert_eq!(chooser.browser.choices(), choices);
        assert_eq!(chooser.name.text(), "draft.txt");
    }

    #[test]
    fn walking_into_a_directory_never_renames_what_a_save_panel_is_about() {
        let (scratch, mut chooser) = panel("save-name-while-walking", Purpose::Save);
        seeddesk_atomic_file::write(scratch.path.join("Bilder/sunset.png"), "0")
            .expect("a picture");
        chooser.offer(vec![files::Filter::named("Pictures", ["png"])]);
        chooser.suggest("screenshot");
        assert_eq!(chooser.name.text(), "screenshot.png");

        assert_eq!(click(&mut chooser, "Bilder", 1_000), Outcome::Nothing);
        assert_eq!(click(&mut chooser, "Bilder", 1_150), Outcome::Nothing);
        chooser.browser.finish_fixture_checks();
        assert_eq!(chooser.browser.directory, scratch.path.join("Bilder"));
        settle(&mut chooser, |chooser| {
            names(chooser) == vec!["sunset.png".to_owned()]
        });
        assert_eq!(
            chooser.browser.selection().map(|entry| entry.name.as_str()),
            Some("sunset.png"),
            "a directory opens with its first row highlighted, which is the \
             whole reason the name has to be careful about what it follows"
        );
        assert_eq!(chooser.name.text(), "screenshot.png");

        // Re-visiting via keyboard tests the sharper case: the remembered folder highlights its
        // first row immediately on arrival rather than later on a worker reply.
        assert!(
            !chooser.naming(),
            "pressing a row hands the keys to the listing"
        );
        let out_of_here = |chooser: &Chooser| {
            chooser.browser.directory == scratch.path
                && chooser.browser.selection().map(|entry| entry.name.as_str()) == Some("Bilder")
        };
        assert_eq!(chooser.press_key(Key::Backspace), Outcome::Nothing);
        chooser.browser.finish_fixture_checks();
        settle(&mut chooser, out_of_here);
        assert_eq!(chooser.name.text(), "screenshot.png");

        assert_eq!(chooser.key(Key::Left, alt(), None), Outcome::Nothing);
        assert_eq!(chooser.browser.directory, scratch.path.join("Bilder"));
        assert_eq!(
            chooser.browser.selection().map(|entry| entry.name.as_str()),
            Some("sunset.png"),
            "the remembered listing is highlighted as the panel arrives"
        );
        assert_eq!(
            chooser.name.text(),
            "screenshot.png",
            "going back somewhere is not choosing the file that was already there"
        );

        // And the same arrival by pointer, which is the other half of the
        // panel that reads the highlight.
        assert_eq!(chooser.press_key(Key::Backspace), Outcome::Nothing);
        chooser.browser.finish_fixture_checks();
        settle(&mut chooser, out_of_here);
        assert_eq!(click(&mut chooser, "Bilder", 2_000), Outcome::Nothing);
        assert_eq!(click(&mut chooser, "Bilder", 2_150), Outcome::Nothing);
        chooser.browser.finish_fixture_checks();
        assert_eq!(chooser.browser.directory, scratch.path.join("Bilder"));
        assert_eq!(
            chooser.browser.selection().map(|entry| entry.name.as_str()),
            Some("sunset.png")
        );
        assert_eq!(
            chooser.name.text(),
            "screenshot.png",
            "walking into a folder is not choosing the file that was already there"
        );

        settle(&mut chooser, |chooser| {
            names(chooser) == vec!["sunset.png".to_owned()]
        });
        choose_save_row(&mut chooser, "sunset.png", 3_000);
        assert_eq!(chooser.name.text(), "sunset.png");
    }

    #[test]
    fn the_wheel_scrolls_a_long_embedded_file_listing() {
        let (scratch, mut chooser) = panel("wheel", Purpose::Open);
        for index in 0..80 {
            scratch.write(format!("file-{index:02}.txt"), "0");
        }
        chooser.browser.go(&scratch.path);
        chooser.browser.finish_fixture_listing();
        chooser.lay_out(WINDOW);
        assert!(chooser.browser.row_count() > chooser.browser.page());
        assert_eq!(chooser.browser.scroll.offset(), 0);
        assert!(chooser.scroll_wheel(1.0));
        assert!(chooser.browser.scroll.offset() > 0);
        assert!(chooser.scroll_wheel(-1.0));
        assert_eq!(chooser.browser.scroll.offset(), 0);
    }

    /// Sidebar divider starts at the browser's default (nothing remembered), handles pointer
    /// drag/release outside the browser, and after F8 takes arrow keys before the name field until
    /// Enter/Tab return focus without saving.
    #[test]
    fn the_browsers_divider_moves_inside_a_panel() {
        use crate::field_input::Host as _;
        let (_scratch, mut chooser) = panel("divider", Purpose::Save);
        chooser.suggest("report.txt");
        let width = |chooser: &Chooser| crate::layout::compute(&chooser.browser).sidebar.area.width;
        assert_eq!(
            width(&chooser),
            seeddesk_ui::appearance::metric(210),
            "a panel starts where the browser places the divider"
        );
        let grip = crate::layout::compute(&chooser.browser).split.grip;
        let y = grip.centre_y();
        chooser.pointer_moved(Some((grip.centre_x(), y)));
        assert_eq!(chooser.cursor(), seeddesk_app_ui::CursorShape::ColumnResize);
        chooser.press();
        assert!(chooser.browser.sidebar_split.is_held());
        let outside = chooser.layout().panel.right() + 40;
        chooser.pointer_moved(Some((outside, y)));
        assert_eq!(chooser.release(100), Outcome::Nothing);
        assert!(!chooser.browser.sidebar_split.is_held(), "let go outside");
        assert_eq!(
            crate::layout::compute(&chooser.browser).list.area.width,
            crate::theme::sidebar_sizes().other_least,
            "the list keeps its least"
        );

        assert!(
            chooser.browser.sidebar_split.has_keys(),
            "taking hold of it handed it the keys"
        );
        assert_eq!(chooser.press_key(Key::Tab), Outcome::Nothing);
        assert!(
            !chooser.browser.sidebar_split.has_keys(),
            "Tab gave them back"
        );
        assert!(!chooser.naming());
        assert_eq!(chooser.press_key(Key::Tab), Outcome::Nothing);
        assert!(chooser.naming(), "and the next Tab is the panel's again");
        assert!(
            chooser.text_field().is_some(),
            "the name field has the keys"
        );

        let before = width(&chooser);
        assert_eq!(chooser.press_key(Key::F8), Outcome::Nothing);
        assert!(chooser.text_field().is_none(), "the divider has them now");
        assert_eq!(chooser.press_key(Key::Left), Outcome::Nothing);
        assert_eq!(width(&chooser), before - seeddesk_ui::appearance::metric(8));
        assert_eq!(
            chooser.press_key(Key::Enter),
            Outcome::Nothing,
            "Enter gives the divider's keys back rather than saving"
        );
        assert!(!chooser.browser.sidebar_split.has_keys());
        assert_eq!(chooser.name.text(), "report.txt");
        assert!(
            chooser.text_field().is_some(),
            "the name field has the keys again"
        );
    }

    #[test]
    fn scrolling_network_settings_asks_the_chooser_host_to_redraw() {
        let (_scratch, mut chooser) = panel("network-wheel", Purpose::Open);
        chooser.browser.resized(480, 320);
        chooser.browser.network.edit(false);
        assert!(chooser.scroll_wheel(1.0));
        assert_eq!(chooser.browser.scroll.offset(), 0);
        assert!(chooser.scroll_wheel(-1.0));
        assert!(!chooser.scroll_wheel(-1.0));
    }

    /// The network panel a hosted browser opens is identified the way File
    /// Explorer's is, so the same selector drives it inside any app.
    #[test]
    fn a_hosted_network_panel_carries_the_same_identities() {
        let (_scratch, mut chooser) = panel("network-identities", Purpose::Open);
        chooser.browser.network.edit(false);
        chooser.browser.network.assume_settled();
        let observed = inventory(&chooser);
        assert!(observed.nodes_complete, "{observed:?}");
        let identity = chooser.browser.network.panel_control_id().unwrap();
        let panel = observed
            .nodes
            .iter()
            .position(|node| node.control_id.as_deref() == Some(identity.as_str()))
            .expect("the panel's node carries the opening's identity");
        assert_eq!(observed.nodes[panel].role, "dialog");
        let server = observed
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some("network-control-10"))
            .expect("the server field");
        assert_eq!(server.parent, Some(panel));
        assert_eq!(server.role, "text-field");
        assert_eq!(server.label, "Server or address");
    }

    #[test]
    fn confirming_with_nothing_chosen_says_so_rather_than_finishing() {
        let (_scratch, mut chooser) = panel("nothing", Purpose::Save);
        assert_eq!(chooser.confirm(), Outcome::Nothing);
        assert!(!chooser.browser.notice.text().is_empty());
    }

    fn click_the_path_bar(chooser: &mut Chooser) {
        // The steps of a long path fill the bar, and a press on one of them
        // goes to it; the bar's own edge is always the bar.
        let bar = crate::layout::compute(&chooser.browser).toolbar.path;
        chooser.pointer_moved(Some((bar.right() - 2, bar.centre_y())));
        chooser.press();
        assert_eq!(chooser.release(500), Outcome::Nothing);
        assert_eq!(chooser.browser.focus, crate::app::Focus::Path);
        assert!(!chooser.naming(), "the path bar has the keys now");
    }

    fn type_a_location(chooser: &mut Chooser, path: &std::path::Path) {
        let typed = path.to_string_lossy().into_owned();
        assert_eq!(chooser.press_char(plain(), &typed), Outcome::Nothing);
        assert_eq!(chooser.browser.path.text(), typed);
    }

    /// The bug this exists for: a location typed into the path bar of a Save
    /// panel, then Enter. Enter was read as "finish", so the file was saved
    /// into the folder being left while the path bar said somewhere else.
    #[test]
    fn enter_in_the_path_bar_goes_there_rather_than_saving_where_it_was() {
        let (scratch, mut chooser) = panel("path-bar-enter", Purpose::Save);
        chooser.suggest("report.txt");
        click_the_path_bar(&mut chooser);
        type_a_location(&mut chooser, &scratch.path.join("Bilder"));

        assert_eq!(
            chooser.press_key(Key::Enter),
            Outcome::Nothing,
            "Enter in the path bar means go there, never finish"
        );
        chooser.browser.finish_fixture_checks();
        assert_eq!(chooser.browser.directory, scratch.path.join("Bilder"));
        assert_eq!(chooser.browser.focus, crate::app::Focus::List);

        settle(&mut chooser, |chooser| chooser.would_choose().is_some());
        assert_eq!(
            saving(&mut chooser, |chooser| chooser.press_key(Key::Enter)),
            Outcome::Chose(Chosen::Path(scratch.path.join("Bilder/report.txt")))
        );
    }

    /// The same mistake by pointer: a location typed and not yet taken, then
    /// the verb. Every way of finishing passes through `confirm`, so none of
    /// them may answer with the folder the path bar no longer names.
    #[test]
    fn the_verb_takes_a_typed_location_before_it_finishes() {
        let (scratch, mut chooser) = panel("path-bar-verb", Purpose::Save);
        chooser.suggest("report.txt");
        click_the_path_bar(&mut chooser);
        type_a_location(&mut chooser, &scratch.path.join("Bilder"));

        let verb = chooser.layout().confirm;
        assert_eq!(
            chooser.click_rect(verb, 900),
            Outcome::Nothing,
            "the first press goes where the path bar says"
        );
        chooser.browser.finish_fixture_checks();
        assert_eq!(chooser.browser.directory, scratch.path.join("Bilder"));

        settle(&mut chooser, |chooser| chooser.would_choose().is_some());
        let verb = chooser.layout().confirm;
        assert_eq!(
            saving(&mut chooser, |chooser| chooser.click_rect(verb, 1_800)),
            Outcome::Chose(Chosen::Path(scratch.path.join("Bilder/report.txt")))
        );

        // A path bar that was clicked and left saying where the panel already
        // is has nothing to take, so it does not cost a second press.
        let (scratch, mut chooser) = panel("path-bar-unchanged", Purpose::Save);
        chooser.suggest("report.txt");
        click_the_path_bar(&mut chooser);
        assert_eq!(
            saving(&mut chooser, Chooser::confirm),
            Outcome::Chose(Chosen::Path(scratch.path.join("report.txt")))
        );
    }

    #[test]
    fn a_typed_location_that_is_not_a_folder_never_finishes_the_panel() {
        let (scratch, mut chooser) = panel("path-bar-nowhere", Purpose::Save);
        chooser.suggest("report.txt");
        click_the_path_bar(&mut chooser);
        type_a_location(&mut chooser, &scratch.path.join("no-such-folder"));
        assert_eq!(chooser.confirm(), Outcome::Nothing);
        chooser.browser.finish_fixture_checks();
        assert_eq!(chooser.browser.directory, scratch.path);
        assert!(
            chooser.browser.notice.text().contains("no-such-folder"),
            "{:?}",
            chooser.browser.notice.text()
        );
    }

    #[test]
    fn escape_leaves_a_field_before_it_dismisses_the_panel() {
        let (scratch, mut chooser) = panel("escape-fields", Purpose::Open);
        click_the_path_bar(&mut chooser);
        type_a_location(&mut chooser, &scratch.path.join("Bilder"));
        assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);
        assert_eq!(chooser.browser.focus, crate::app::Focus::List);
        assert_eq!(chooser.browser.directory, scratch.path);
        assert_eq!(
            chooser.browser.path.text(),
            scratch.path.to_string_lossy(),
            "an abandoned location is put back to where the panel is"
        );

        assert_eq!(chooser.press_char(plain(), "hol"), Outcome::Nothing);
        assert_eq!(chooser.browser.focus, crate::app::Focus::Filter);
        assert_eq!(names(&chooser), vec!["holiday.png".to_owned()]);
        assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);
        assert!(chooser.browser.filter.is_empty());
        assert!(names(&chooser).contains(&"notes.txt".to_owned()));

        assert_eq!(chooser.press_key(Key::Escape), Outcome::Cancelled);
    }

    #[test]
    fn enter_in_the_search_box_focuses_the_list_before_confirming() {
        let (scratch, mut chooser) = panel("filter-enter", Purpose::Open);
        assert_eq!(chooser.press_char(plain(), "notes"), Outcome::Nothing);
        assert_eq!(chooser.browser.focus, crate::app::Focus::Filter);
        assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
        assert_eq!(chooser.browser.focus, crate::app::Focus::List);
        assert_eq!(
            chooser.press_key(Key::Enter),
            Outcome::Chose(Chosen::Path(scratch.path.join("notes.txt")))
        );
    }

    /// Browser-owned dialogs (e.g., New directory) take Enter/Escape and block the panel's verb
    /// behind them so Enter creates the directory instead of saving.
    #[test]
    fn a_question_the_browser_asks_is_answered_before_the_panel_is() {
        let (scratch, mut chooser) = panel("browser-dialog", Purpose::Save);
        chooser.suggest("report.txt");
        chooser
            .browser
            .activate(crate::layout::Target::NewFolder, false);
        assert!(
            chooser.browser.dialog.is_some(),
            "a name is being asked for"
        );

        assert_eq!(
            chooser.confirm(),
            Outcome::Nothing,
            "the verb is behind the question"
        );
        assert_eq!(chooser.press_key(Key::Escape), Outcome::Nothing);
        assert!(
            chooser.browser.dialog.is_none(),
            "Escape put the question away, not the panel"
        );

        chooser
            .browser
            .activate(crate::layout::Target::NewFolder, false);
        assert_eq!(chooser.press_char(plain(), "Fresh"), Outcome::Nothing);
        assert_eq!(chooser.name.text(), "report.txt");
        assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
        let made = scratch.path.join("Fresh");
        settle(&mut chooser, |_| made.is_dir());
    }

    /// The shell dispatches typing to the panel's active field-input host before `Chooser` sees
    /// keys, so browser dialogs must claim field ownership over the save name and restore it on
    /// close.
    #[test]
    fn the_shell_types_a_new_directory_name_into_its_question_not_the_save_name() {
        use crate::shell::test::TestWindow;
        use crate::shell::{Application, Desk, Frame, Keysym, Window, WindowId};
        struct Panel(Chooser);
        impl Application for Panel {
            type Fields<'a> = &'a mut Chooser;
            fn fields(&mut self, _: WindowId) -> Self::Fields<'_> {
                &mut self.0
            }
            fn paint(&mut self, _: WindowId, _: &mut Frame<'_>) {}
            fn key(
                &mut self,
                _: &mut Desk<Self>,
                _: WindowId,
                key: &crate::shell::Key<'_>,
            ) -> bool {
                let Some((named, text)) = key.pressed() else {
                    return false;
                };
                self.0.key(named, key.modifiers, text.as_deref());
                true
            }
        }

        let scratch = Directory::new("new-directory-shell-keys");
        fs::create_dir(scratch.path.join("target")).unwrap();
        std::os::unix::fs::symlink("target", scratch.path.join("via-link")).unwrap();
        let directory = scratch.path.join("via-link");
        assert!(crate::network_locations_protocol::path_needs_worker(
            &directory
        ));
        let mut chooser = Chooser::new(
            Text::new().unwrap(),
            Purpose::Save,
            scratch.path.clone(),
            directory.clone(),
        );
        chooser.lay_out(WINDOW);
        chooser.suggest("report.txt");
        assert!(chooser.naming, "a save starts on its name");
        chooser
            .browser
            .activate(crate::layout::Target::NewFolder, false);
        assert!(chooser.browser.dialog.is_some());
        let mut window = TestWindow::open(
            seeddesk_app_ui::stall::SeedDeskComponent::from_id("chooser-fixture").unwrap(),
            Window::new("Save as", WINDOW.width, WINDOW.height),
            |_, _| Panel(chooser),
        );
        window.type_text("Fresh");
        let panel = &window.app().0;
        assert_eq!(
            panel.name.text(),
            "report.txt",
            "the save name is untouched"
        );
        assert_eq!(
            panel
                .browser
                .dialog
                .as_ref()
                .unwrap()
                .field
                .as_ref()
                .unwrap()
                .text(),
            "Fresh"
        );
        assert!(panel.naming, "the name keeps its turn behind the question");

        window.key(Keysym::Escape);
        assert!(window.app().0.browser.dialog.is_none());
        window.type_text("x");
        assert_ne!(
            window.app().0.name.text(),
            "report.txt",
            "with the question gone, typing is the name's again"
        );

        // Hold the actual Create request after Enter. The shell asks the
        // shared field-input host before Chooser sees each subsequent key.
        let (requests, held) = std::sync::mpsc::channel();
        let _original_worker = match &window.app().0.worker {
            Worker::Own { requests, .. } => requests.clone(),
            Worker::Window => panic!("this fixture owns its worker"),
        };
        let (_event_sender, events) = std::sync::mpsc::channel();
        set_events(&mut window.app_mut().0, events);
        set_requests(&mut window.app_mut().0, requests);
        window
            .app_mut()
            .0
            .browser
            .activate(crate::layout::Target::NewFolder, false);
        window.type_text("Held").key(Keysym::Return);
        window.app_mut().0.poll();
        let request = held
            .try_iter()
            .find(|request| matches!(request, crate::app::Request::FileOperation(_)))
            .expect("the name's Create is dispatched");
        let crate::app::Request::FileOperation(operation) = &request else {
            panic!("the admitted file operation must reach the worker");
        };
        assert!(matches!(operation.clone().into_parts().1,
            crate::app::Request::Create { directory: found, name, folder: true }
                if found == directory && name == "Held"));
        let before = window
            .app()
            .0
            .browser
            .dialog
            .as_ref()
            .unwrap()
            .field
            .clone();
        use crate::field_input::Host as _;
        assert!(window.app().0.browser.dialog.as_ref().unwrap().busy());
        assert!(window.app().0.text_field().is_none());
        assert!(window.app_mut().0.text_field_mut().is_none());
        let save_name = window.app().0.name.clone();
        window
            .key(Keysym::Left)
            .key(Keysym::Right)
            .key(Keysym::BackSpace)
            .type_text("ignored");
        assert_eq!(
            window.app().0.browser.dialog.as_ref().unwrap().field,
            before,
            "the busy name stays visible and unchanged"
        );
        assert_eq!(
            window.app().0.name,
            save_name,
            "keys cannot fall through to the save name"
        );
        assert!(
            held.try_recv().is_err(),
            "no second operation was dispatched"
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        sender.send(request).unwrap();
        drop(sender);
        let (events, answers) = std::sync::mpsc::channel();
        crate::worker::run(&receiver, &move |event| events.send(event).is_ok());
        for event in answers.try_iter() {
            window.app_mut().0.worker_event(event);
        }
        assert!(window.app().0.browser.dialog.is_none());
        assert!(directory.join("Held").is_dir());
        window.type_text("x");
        assert_ne!(
            window.app().0.name,
            save_name,
            "editing returns after completion"
        );
    }

    #[test]
    fn escape_dismisses_and_enter_finishes() {
        let (_scratch, mut chooser) = panel("keys", Purpose::Open);
        assert_eq!(chooser.press_key(Key::Escape), Outcome::Cancelled);
        select(&mut chooser, "notes.txt");
        assert!(matches!(
            chooser.press_key(Key::Enter),
            Outcome::Chose(Chosen::Path(_))
        ));
    }

    #[test]
    fn app_places_do_not_expose_hidden_filesystem_fields() {
        use crate::field_input::Host as _;
        let (_scratch, mut chooser) = panel("hidden-fields", Purpose::Open);
        chooser.offer_place(Place {
            label: "Library".into(),
            when_empty: "Empty".into(),
            items: (0..3)
                .map(|i| Item {
                    id: i.to_string(),
                    label: i.to_string(),
                    detail: String::new(),
                })
                .collect(),
        });
        let toolbar = crate::layout::compute(&chooser.browser).toolbar;
        let centre = |r: Rect| (f64::from(r.x + r.width / 2), f64::from(r.y + r.height / 2));
        let (x, y) = centre(toolbar.filter);
        assert!(chooser.focus_text_field_at(x, y));
        assert!(chooser.text_field().is_some());
        chooser.show_place(0);
        chooser.lay_out(WINDOW);
        assert!(chooser.text_field().is_none());
        assert!(chooser.text_field_mut().is_none());
        for rect in [toolbar.path, toolbar.filter] {
            let (x, y) = centre(rect);
            assert!(!chooser.focus_text_field_at(x, y));
        }
        let mut input = crate::field_input::Input::new(crate::field_input::Clipboard::default());
        assert!(!input.key(&mut chooser, 0xff57, None, plain()));
        chooser.press_key(Key::End);
        assert_eq!(chooser.selected_item(), Some(2));
        chooser.show_disk();
        chooser.lay_out(WINDOW);
        let (x, y) = centre(crate::layout::compute(&chooser.browser).toolbar.filter);
        assert!(chooser.focus_text_field_at(x, y));
        assert!(chooser.text_field().is_some());
    }

    #[test]
    fn an_apps_own_place_answers_an_item_rather_than_a_path() {
        let (_scratch, mut chooser) = panel("place", Purpose::Open);
        chooser.offer_place(Place {
            label: "Notepad files".to_owned(),
            when_empty: "No saved Notepad files yet.".to_owned(),
            items: vec![
                Item {
                    id: "a1".to_owned(),
                    label: "Shopping".to_owned(),
                    detail: "Notepad file".to_owned(),
                },
                Item {
                    id: "b2".to_owned(),
                    label: "Ideas".to_owned(),
                    detail: "Notepad file".to_owned(),
                },
            ],
        });
        chooser.show_place(0);
        chooser.lay_out(WINDOW);
        assert_eq!(chooser.items().len(), 2);
        chooser.select_item(1);
        assert_eq!(
            chooser.confirm(),
            Outcome::Chose(Chosen::Item {
                place: 0,
                id: "b2".to_owned()
            })
        );
    }

    fn recent_place(ids: &[&str]) -> Place {
        Place {
            label: "Recent files".into(),
            when_empty: "Nothing yet".into(),
            items: ids
                .iter()
                .map(|id| Item {
                    id: (*id).into(),
                    label: (*id).into(),
                    detail: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn checking_rows_keep_their_names_and_only_confirmed_removals_are_unavailable() {
        let (_scratch, mut chooser) = panel("recent-checking-labels", Purpose::Open);
        chooser.offer_place(recent_place(&["first", "second"]));
        chooser.show_place(0);
        chooser.lay_out(WINDOW);
        let row = chooser.layout().items[0].0;
        chooser.pointer_moved(Some((row.x + 2, row.y + 2)));
        chooser.set_place_busy("Recent files", true);
        assert!(!chooser.item_available(0) && !chooser.item_available(1));
        assert_eq!(chooser.item_label(0).as_deref(), Some("first"));
        assert_eq!(chooser.item_label(1).as_deref(), Some("second"));

        chooser.update_place(0, recent_place(&["second"]));
        assert_eq!(
            chooser.item_label(0).as_deref(),
            Some("first — Unavailable")
        );
        assert_eq!(chooser.item_label(1).as_deref(), Some("second"));
        chooser.set_place_busy("Recent files", false);
        assert_eq!(
            chooser.items().len(),
            2,
            "hover retains both original slots"
        );
        assert!(!chooser.item_available(0) && !chooser.item_available(1));
        assert_eq!(
            chooser.item_label(0).as_deref(),
            Some("first — Unavailable")
        );
        assert_eq!(chooser.item_label(1).as_deref(), Some("second"));

        chooser.pointer_moved(None);
        assert_eq!(chooser.items().len(), 1);
        assert_eq!(chooser.items()[0].id, "second");
        assert!(chooser.item_available(0));
        assert_eq!(chooser.item_label(0).as_deref(), Some("second"));
    }

    #[test]
    fn recent_arrivals_preserve_hover_and_held_identity_in_both_worker_modes() {
        for window_worker in [false, true] {
            let (_scratch, mut chooser) = panel("recent-stable", Purpose::Open);
            if window_worker {
                chooser.worker = Worker::Window;
            }
            chooser.offer_place(recent_place(&["first", "second"]));
            chooser.set_place_status("Recent files", Some("Checking recent files…".into()), false);
            chooser.show_place(0);
            chooser.lay_out(WINDOW);
            let row = chooser.layout().items[0].0;
            chooser.pointer_moved(Some((row.x + 2, row.y + 2)));
            assert_eq!(chooser.hovered(), Some(Target::Item(0)));
            chooser.press();
            let geometry = chooser.layout().items.clone();
            chooser.update_place(0, recent_place(&["second"]));
            assert_eq!(chooser.layout().items, geometry);
            assert_eq!(chooser.items()[0].id, "first");
            assert!(!chooser.item_available(0));
            chooser.update_place(0, recent_place(&["newest", "second"]));
            assert_eq!(
                chooser.release(0),
                Outcome::Nothing,
                "a vanished press never chooses its replacement"
            );
            assert_eq!(
                chooser.items()[0].id,
                "first",
                "hover still protects the list"
            );
            chooser.pointer_moved(None);
            assert_eq!(chooser.items()[0].id, "newest");
            chooser.select_item(1);
            chooser.update_place(0, recent_place(&["second", "newest"]));
            assert_eq!(
                chooser.selected_item(),
                Some(0),
                "selection follows the item, not the row number"
            );
            assert_eq!(
                chooser.confirm(),
                Outcome::Chose(Chosen::Item {
                    place: 0,
                    id: "second".into()
                })
            );
        }
    }

    #[test]
    fn recent_status_keeps_reserved_geometry_and_retry_is_reachable_by_key_and_pointer() {
        let (_scratch, mut chooser) = panel("recent-retry", Purpose::Open);
        chooser
            .browser
            .set_control_clock_for_test(std::time::Instant::now());
        chooser.offer_place(recent_place(&["kept"]));
        chooser.set_place_status("Recent files", Some("Checking recent files…".into()), false);
        chooser.set_place_busy("Recent files", true);
        chooser.show_place(0);
        chooser.lay_out(WINDOW);
        let rows = chooser.layout().items.clone();
        let reason = format!("1 unreadable: {}", "unavailable path ".repeat(80));
        chooser.set_place_status("Recent files", Some(reason.clone()), true);
        chooser.set_place_busy("Recent files", false);
        assert_eq!(chooser.layout().items, rows);
        assert!(!chooser.layout().place_retry.is_empty());
        assert!(
            !chooser.retry_enabled(),
            "an automatically introduced Retry is guarded"
        );
        chooser
            .retry_guard
            .expire(chooser.browser.control_now() + seeddesk_ui::appearance::TARGET_SETTLE);
        assert_eq!(
            chooser.activate(Target::PlaceCopy),
            Outcome::Clipboard(Clipboard::Offer(reason))
        );
        chooser.press_key(Key::Tab);
        assert!(chooser.retry_focused);
        assert_eq!(chooser.press_key(Key::Enter), Outcome::Nothing);
        assert_eq!(chooser.take_place_retry().as_deref(), Some("Recent files"));
        assert!(chooser.place_state().unwrap().busy);
        chooser.set_place_status(
            "Recent files",
            Some("1 unreadable: still offline".into()),
            true,
        );
        chooser.set_place_busy("Recent files", false);
        chooser
            .retry_guard
            .expire(chooser.browser.control_now() + seeddesk_ui::appearance::TARGET_SETTLE);
        let retry = chooser.layout().place_retry;
        chooser.pointer_moved(Some((retry.x + 2, retry.y + 2)));
        assert_eq!(chooser.hovered(), Some(Target::PlaceRetry));
        chooser.press();
        assert_eq!(chooser.release(0), Outcome::Nothing);
        assert_eq!(chooser.take_place_retry().as_deref(), Some("Recent files"));
        chooser.set_place_status("Recent files", None, false);
        chooser.set_place_busy("Recent files", false);
        assert!(
            !chooser.place_state().unwrap().reserved,
            "a successful deliberate Retry may remove the strip"
        );
    }

    #[test]
    fn recent_strip_inventory_matches_its_visible_viewport_and_guarded_buttons() {
        let (_scratch, mut chooser) = panel("recent-strip-inventory", Purpose::Open);
        let now = std::time::Instant::now();
        chooser.browser.set_control_clock_for_test(now);
        chooser.offer_place(recent_place(&["kept"]));
        chooser.show_place(0);
        chooser.set_place_status(
            "Recent files",
            Some("The drive could not be read.".into()),
            true,
        );
        for offset in [0, 12, 80] {
            chooser.lay_out_scrolling_body(WINDOW, 800, offset, 12);
            let layout = chooser.layout();
            for (area, label, enabled) in [
                (layout.place_retry, "Retry", chooser.retry_enabled()),
                (
                    layout.place_copy,
                    "Copy list status",
                    chooser.retry_guard.enabled(&Target::PlaceCopy, now),
                ),
                (layout.place_status, "The drive could not be read.", false),
            ] {
                assert!(area.is_empty() || area.intersect(layout.body) == area);
                if area.is_empty() {
                    continue;
                }
                let mut hierarchy = crate::widget::Hierarchy::new();
                super::inspect::nodes(
                    &chooser,
                    &mut hierarchy,
                    f64::from(area.centre_x()),
                    f64::from(area.centre_y()),
                );
                let payload = hierarchy
                    .finish(f64::from(area.centre_x()), f64::from(area.centre_y()))
                    .unwrap();
                assert!(payload
                    .nodes
                    .iter()
                    .any(|node| node.label == label && node.interactive == enabled));
            }
        }
    }

    #[test]
    fn a_guarded_recent_retry_keeps_receiving_input_when_focused_by_keyboard() {
        let (_scratch, mut chooser) = panel("recent-focused-retry", Purpose::Open);
        chooser
            .browser
            .set_control_clock_for_test(std::time::Instant::now());
        chooser.offer_place(Place {
            label: "Recent".into(),
            when_empty: "No files".into(),
            items: Vec::new(),
        });
        chooser.show_place(0);
        chooser.lay_out(WINDOW);
        chooser.set_place_status("Recent", Some("1 unreadable: drive offline".into()), true);
        chooser.lay_out(WINDOW);
        assert!(!chooser.retry_enabled());
        assert_eq!(chooser.activate(Target::PlaceRetry), Outcome::Nothing);
        assert!(chooser.take_place_retry().is_none());
        assert_eq!(
            chooser.window_key(Key::Tab, plain(), None).0,
            Outcome::Nothing
        );
        assert!(chooser.retry_focused);
        assert_eq!(
            chooser.window_key(Key::Enter, plain(), None).0,
            Outcome::Nothing
        );
        assert_eq!(chooser.take_place_retry().as_deref(), Some("Recent"));
    }

    #[test]
    fn supplied_places_scroll_reveal_and_keep_absolute_row_targets() {
        let (_scratch, mut chooser) = panel("place-viewport", Purpose::Open);
        chooser.offer_place(Place {
            label: "Library".into(),
            when_empty: "Empty".into(),
            items: (0..100)
                .map(|index| Item {
                    id: index.to_string(),
                    label: format!("Document {index}"),
                    detail: String::new(),
                })
                .collect(),
        });
        chooser.show_place(0);
        chooser.select_item(99);
        chooser.lay_out(Rect::new(0, 0, 700, 400));
        assert!(
            chooser.layout().items.iter().any(|(_, index)| *index == 99),
            "selection before the first layout is revealed"
        );
        chooser.show_place(0);
        chooser.lay_out(Rect::new(0, 0, 700, 400));
        let capacity = chooser.layout().items.len();
        assert!(capacity > 0 && capacity < 100);
        assert!(!chooser.layout().place_bar.thumb.is_empty());
        let disk = chooser.browser.scroll;
        assert!(chooser.scroll_by(20));
        assert_eq!(chooser.layout().items[0].1, 20);
        chooser.lay_out(chooser.layout().window);
        assert_eq!(
            chooser.layout().items[0].1,
            20,
            "painting does not snap back to the selection"
        );
        assert_eq!(chooser.browser.scroll, disk);
        chooser.press_key(Key::End);
        assert_eq!(chooser.selected_item(), Some(99));
        assert_eq!(chooser.layout().items.last().unwrap().1, 99);
        let (row, index) = *chooser.layout().items.last().unwrap();
        assert_eq!(
            chooser
                .layout()
                .target(f64::from(row.x + 2), f64::from(row.y + 2)),
            Some(Target::Item(index))
        );
        chooser.press_key(Key::PageUp);
        assert_eq!(chooser.selected_item(), Some(99 - capacity));
        chooser.press_key(Key::Home);
        chooser.press_key(Key::PageDown);
        assert_eq!(chooser.selected_item(), Some(capacity));
        chooser.select_item(50);
        assert!(chooser.layout().items.iter().any(|(_, index)| *index == 50));
        chooser.scroll_by(20);
        chooser.lay_out(Rect::new(0, 0, 700, 350));
        assert!(
            !chooser.layout().items.iter().any(|(_, index)| *index == 50),
            "resize preserves an intentional scroll away from the selection"
        );
        chooser.show_disk();
        chooser.show_place(0);
        chooser.lay_out(chooser.layout().window);
        assert_eq!(chooser.layout().items[0].1, 0);
    }

    #[test]
    fn supplied_place_scrollbar_drags_and_releases_outside_its_track() {
        let (_scratch, mut chooser) = panel("place-scrollbar", Purpose::Open);
        chooser.offer_place(Place {
            label: "Library".into(),
            when_empty: "Empty".into(),
            items: (0..100)
                .map(|index| Item {
                    id: index.to_string(),
                    label: index.to_string(),
                    detail: String::new(),
                })
                .collect(),
        });
        chooser.show_place(0);
        chooser.lay_out(WINDOW);
        let bar = chooser.layout().place_bar;
        chooser.pointer_moved(Some((bar.thumb.x + 1, bar.thumb.y + 1)));
        assert_eq!(chooser.hovered(), Some(Target::PlaceScrollbar));
        chooser.press();
        assert!(chooser.place_scroll.held());
        chooser.pointer_moved(Some((bar.track.x - 100, bar.track.bottom() + 100)));
        assert!(chooser.place_scroll.offset() > 0);
        assert_eq!(chooser.release(0), Outcome::Nothing);
        assert!(!chooser.place_scroll.held());
        let offset = chooser.place_scroll.offset();
        chooser.pointer_moved(Some((bar.track.x, bar.track.y)));
        assert_eq!(chooser.place_scroll.offset(), offset);
        assert!(super::inspect::inventory_points(&chooser).contains(&(
            f64::from(bar.track.x) + f64::from(bar.track.width) / 2.0,
            f64::from(bar.track.y) + f64::from(bar.track.height) / 2.0
        )));
    }

    #[test]
    fn an_empty_place_says_so_instead_of_showing_an_empty_list() {
        let (_scratch, mut chooser) = panel("empty-place", Purpose::Open);
        chooser.offer_place(Place {
            label: "Notepad files".to_owned(),
            when_empty: "No saved Notepad files yet.".to_owned(),
            items: Vec::new(),
        });
        chooser.show_place(0);
        let layout = chooser.lay_out(WINDOW).clone();
        assert!(layout.items.is_empty());
        assert!(!layout.when_empty.is_empty());
        assert_eq!(chooser.confirm(), Outcome::Nothing);
    }

    #[test]
    fn the_source_tabs_appear_only_when_there_is_a_choice() {
        let (_scratch, mut chooser) = panel("tabs", Purpose::Open);
        assert!(chooser.lay_out(WINDOW).sources.is_empty());
        chooser.offer_place(Place {
            label: "Notepad files".to_owned(),
            when_empty: "Nothing yet.".to_owned(),
            items: Vec::new(),
        });
        assert_eq!(chooser.lay_out(WINDOW).sources.len(), 2);
    }

    #[test]
    fn one_filter_is_stated_rather_than_offered() {
        let (_scratch, mut chooser) = panel("one-filter", Purpose::Open);
        chooser.offer(vec![files::Filter::named("Pictures", ["png"])]);
        assert!(chooser.lay_out(WINDOW).filters.is_empty());
        chooser.offer(vec![
            files::Filter::named("Pictures", ["png"]),
            files::Filter::everything(),
        ]);
        assert_eq!(chooser.lay_out(WINDOW).filters.len(), 2);
    }

    /// Everything the pointer can press was laid out, and everything laid out
    /// is pressable at its own middle. This is the property that keeps
    /// painting, pressing, and Point at... from drifting apart.
    #[test]
    fn everything_laid_out_is_what_the_pointer_finds() {
        let (_scratch, mut chooser) = panel("hit-test", Purpose::Save);
        chooser.offer(vec![
            files::Filter::named("Pictures", ["png"]),
            files::Filter::everything(),
        ]);
        chooser.offer_place(Place {
            label: "Notepad files".to_owned(),
            when_empty: "Nothing yet.".to_owned(),
            items: Vec::new(),
        });
        let layout = chooser.lay_out(WINDOW).clone();
        let middle = |rect: Rect| {
            (
                f64::from(rect.x) + f64::from(rect.width) / 2.0,
                f64::from(rect.y) + f64::from(rect.height) / 2.0,
            )
        };
        for (rect, expected) in [
            (layout.cancel, Target::Cancel),
            (layout.confirm, Target::Confirm),
            (layout.name, Target::NameField),
            (layout.filters[0], Target::Filter(0)),
            (layout.filters[1], Target::Filter(1)),
            (layout.sources[0], Target::Browser),
            (layout.sources[1], Target::Place(0)),
        ] {
            assert!(!rect.is_empty(), "{expected:?} was not laid out");
            let (x, y) = middle(rect);
            assert_eq!(layout.target(x, y), Some(expected), "at {x},{y}");
        }
        assert_eq!(layout.target(2.0, 2.0), Some(Target::Scrim));
        assert_eq!(layout.target(-1.0, -1.0), None);
    }

    #[test]
    fn an_app_can_call_the_panel_something_more_particular() {
        let (_scratch, mut chooser) = panel("naming", Purpose::Open);
        assert_eq!(chooser.heading(), "Open a file");
        assert_eq!(chooser.verb(), "Open");
        chooser.call_it("Import media", "Import");
        assert_eq!(chooser.heading(), "Import media");
        assert_eq!(chooser.verb(), "Import");

        let layout = chooser.lay_out(WINDOW).clone();
        let mut hierarchy = Hierarchy::new();
        let (x, y) = (
            f64::from(layout.confirm.x) + f64::from(layout.confirm.width) / 2.0,
            f64::from(layout.confirm.y) + f64::from(layout.confirm.height) / 2.0,
        );
        assert!(super::inspect::nodes(&chooser, &mut hierarchy, x, y));
        let payload = hierarchy.finish(x, y).expect("an answer");
        assert_eq!(payload.nodes[1].label, "Import");
        assert!(payload.nodes[0].label.starts_with("Import media — "));
    }

    /// The clipboard belongs to the window, not to a field, so the panel asks
    /// rather than reaching for it.
    #[test]
    fn the_name_field_asks_the_window_for_the_clipboard() {
        let (_scratch, mut chooser) = panel("clipboard", Purpose::Save);
        chooser.name.set("holiday.png");
        chooser.name.select_all();
        assert_eq!(
            chooser.press_char(control(), "c"),
            Outcome::Clipboard(Clipboard::Offer("holiday.png".to_owned()))
        );
        assert_eq!(
            chooser.press_char(control(), "x"),
            Outcome::Clipboard(Clipboard::Took("holiday.png".to_owned()))
        );
        assert!(chooser.name.is_empty(), "a cut takes the text out");
        assert_eq!(
            chooser.press_char(control(), "v"),
            Outcome::Clipboard(Clipboard::Wanted)
        );
        chooser.paste_into_name("fresh.png");
        assert_eq!(chooser.name.text(), "fresh.png");
    }

    /// The panel stands over the app rather than replacing it, so the window
    /// behind is still there to be dimmed.
    #[test]
    fn the_panel_never_fills_the_whole_window() {
        for (width, height) in [(400, 300), (900, 620), (3840, 2160)] {
            let panel = super::panel_in(Rect::new(0, 0, width, height));
            assert!(
                panel.width < width && panel.height < height,
                "{width}x{height}"
            );
            assert!(panel.x > 0 && panel.y > 0);
        }
    }

    /// A report runs from the app's own window down through the panel to what
    /// is under the pointer, and every level of it names a real place in this
    /// browser or shared controls.
    #[test]
    fn point_at_describes_the_panel_and_the_browser_under_it() {
        let (_scratch, mut chooser) = panel("inspect", Purpose::Open);
        let layout = chooser.lay_out(WINDOW).clone();
        let (x, y) = (
            f64::from(layout.confirm.x) + f64::from(layout.confirm.width) / 2.0,
            f64::from(layout.confirm.y) + f64::from(layout.confirm.height) / 2.0,
        );
        let mut hierarchy = Hierarchy::new();
        hierarchy.push_rect("Notepad", "window", false, WINDOW, &[]);
        assert!(super::inspect::nodes(&chooser, &mut hierarchy, x, y));
        let payload = hierarchy.finish(x, y).expect("an answer");
        let roles: Vec<&str> = payload.nodes.iter().map(|node| node.role).collect();
        assert_eq!(roles, ["window", "dialog", "button"]);
        assert_eq!(payload.nodes[2].label, "Open");
        for source in &payload.nodes[2].sources {
            assert!(
                crate::source_location::in_shared_crate(&source.path()),
                "{}",
                source.path()
            );
        }

        // A point on the dimmed window behind is the app's own to describe.
        let mut behind = Hierarchy::new();
        assert!(!super::inspect::nodes(&chooser, &mut behind, 2.0, 2.0));
    }

    #[test]
    fn pointing_into_the_browser_reaches_the_row_under_the_pointer() {
        let (_scratch, mut chooser) = panel("inspect-row", Purpose::Open);
        let layout = chooser.lay_out(WINDOW).clone();
        let browser = crate::layout::compute(&chooser.browser);
        let (rect, _) = browser.list.rows[0];
        let (x, y) = (
            f64::from(rect.x) + f64::from(rect.width) / 2.0,
            f64::from(rect.y) + f64::from(rect.height) / 2.0,
        );
        assert!(layout.browser.holds(x, y), "the row is inside the browser");
        let mut hierarchy = Hierarchy::new();
        assert!(super::inspect::nodes(&chooser, &mut hierarchy, x, y));
        let payload = hierarchy.finish(x, y).expect("an answer");
        let roles: Vec<&str> = payload.nodes.iter().map(|node| node.role).collect();
        assert_eq!(roles[0], "dialog");
        assert!(roles.contains(&"list"), "{roles:?}");
    }

    /// Painting the panel writes pixels over the app's window and leaves the
    /// dimmed part of it still readable as something behind rather than a
    /// blank.
    #[test]
    fn the_panel_is_drawn_over_a_dimmed_window() {
        let (_scratch, mut chooser) = panel("paint", Purpose::Save);
        chooser.lay_out(WINDOW);
        let width = usize::try_from(WINDOW.width).expect("a width");
        let height = usize::try_from(WINDOW.height).expect("a height");
        let mut bytes = vec![0_u8; width * height * 4];
        let mut canvas = Canvas::new(&mut bytes, WINDOW.width, WINDOW.height, 1);
        canvas.clear(0xff00ff00);
        super::paint::frame(&mut canvas, &chooser);

        let panel = chooser.layout().panel;
        assert_ne!(
            canvas.pixel(panel.x + panel.width / 2, panel.y + panel.height / 2),
            0xff00ff00,
            "the panel drew nothing"
        );
        let behind = canvas.pixel(2, 2);
        assert_ne!(behind, 0xff00ff00, "the window behind was not dimmed");
        assert_ne!(behind, 0xff000000, "the window behind was blacked out");
    }

    #[test]
    fn a_panel_at_every_size_draws_without_running_off_the_window() {
        for (width, height) in [(480, 320), (700, 500), (1280, 800)] {
            let (_scratch, mut chooser) = panel(&format!("size-{width}x{height}"), Purpose::Save);
            let window = Rect::new(0, 0, width, height);
            chooser.lay_out(window);
            let bytes_wide = usize::try_from(width).expect("a width");
            let bytes_high = usize::try_from(height).expect("a height");
            let mut bytes = vec![0_u8; bytes_wide * bytes_high * 4];
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            canvas.clear(0xff101010);
            super::paint::frame(&mut canvas, &chooser);
            let panel = chooser.layout().panel;
            assert!(panel.x >= 0 && panel.y >= 0, "{width}x{height}");
            assert!(
                panel.right() <= width && panel.bottom() <= height,
                "{width}x{height}"
            );
        }
    }
}

#[cfg(test)]
mod file_search_tests;
