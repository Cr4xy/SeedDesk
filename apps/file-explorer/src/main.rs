//! File Explorer shares seeddesk-app-file-browser across normal browsing, portal chooser
//! (chooser_window), and resource_choice_window modes. Drops execute moves on the receiving window
//! without the source deleting anything, and clipboard/drag file lists transfer asynchronously so
//! large selections never stall the UI.

#![forbid(unsafe_code)]

use seeddesk_app_file_browser::explorer_locale as ui;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use seeddesk_app_file_browser::animation::{self, Beat};
use seeddesk_app_file_browser::app::{App, Clip, DropAction, Request, WindowClipboard};
use seeddesk_app_file_browser::drag::Drag;
use seeddesk_app_file_browser::frames::Damage;
use seeddesk_app_file_browser::shell::calloop::{
    channel,
    timer::{TimeoutAction, Timer},
    LoopHandle,
};
use seeddesk_app_file_browser::shell::{
    self, Application, CursorShape, Desk, DndAction, DragEnd, DropTaking, DropWish, Frame,
    FrameTrigger, Key, Launches, PointerEvent, PointerEventKind, Shell, WindowId, BTN_EXTRA,
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
};
use seeddesk_app_file_browser::status_line::Words;
use seeddesk_app_file_browser::watch::WatchBatch;
use seeddesk_app_file_browser::worker::Event;
use seeddesk_app_file_browser::{
    drag, inspect, owned_work, paint, pinned, places, preferences, preview, sizes, split_pane,
    text, theme, trash, watch, worker,
};
use seeddesk_app_file_browser::{notifications, tray};
use seeddesk_app_ui::clipboard::{
    ContentReceived, ContentRetirement, CopyIntent, OutOfMemory, PasteFailure, PrepareFailure,
    PreparedContent, Received, SelectionReceipt, SharedContentRetirement,
};
use seeddesk_app_ui::inventory::InventoryAnswer;

mod chooser_locale;
mod chooser_window;
#[cfg(test)]
mod conflict_window_tests;
mod directory_follow;
mod file_lists;
mod file_manager_host;
#[cfg(test)]
mod hover_window_tests;
#[cfg(test)]
mod keymap_tests;
#[cfg(test)]
mod marquee_window_tests;
#[cfg(test)]
mod performance;
#[cfg(test)]
mod pinned_window_tests;
mod portal_chooser;
#[cfg(test)]
mod properties_window_tests;
mod reading;
#[cfg(test)]
mod reading_window_tests;
// Part of the backend's API (Refresh, poll without a clock, the request
// variable's name) serves its tests rather than the task window.
#[allow(dead_code)]
mod resource_choice_backend;
mod resource_choice_window;
mod startup_state;

#[cfg(test)]
use seeddesk_app_file_browser::shell::{Keysym, Modifiers};

/// The window label, which matches the catalog title.
const TITLE: &str = "File Explorer";
const SPACE_POLL: Duration = Duration::from_secs(60);
/// How long the waiting mark takes to turn once.
const SPINNER_TURN: Duration = Duration::from_millis(2400);
const STATE_DIRECTORY: &str = "seeddesk-file-explorer";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerButton {
    Primary,
    Secondary,
    /// The wheel pressed down: a folder opened in a tab behind, or a tab
    /// closed.
    Middle,
    /// The two buttons at the side of a mouse.
    Back,
    Forward,
}

const fn pointer_button(button: u32) -> Option<PointerButton> {
    match button {
        BTN_LEFT => Some(PointerButton::Primary),
        BTN_RIGHT => Some(PointerButton::Secondary),
        BTN_MIDDLE => Some(PointerButton::Middle),
        BTN_SIDE => Some(PointerButton::Back),
        BTN_EXTRA => Some(PointerButton::Forward),
        _ => None,
    }
}

fn no_files() -> Clip {
    Clip {
        paths: Vec::new(),
        cut: false,
    }
}

fn main() {
    use seeddesk_app_file_browser::agent_view;
    if let Err(error) =
        agent_view::protect(std::env::var_os(agent_view::CHAT_ENVIRONMENT).as_deref())
    {
        eprintln!(
            "file-explorer: the agent view could not keep the programs it starts away from its window, so it did not open: {error}"
        );
        std::process::exit(1);
    }
    let arguments = std::env::args_os().skip(1).collect::<Vec<_>>();
    // A launch helper inherits the window's holder-owned session bus and
    // reaps its program independently, so closing this window ends neither.
    // Only the ordinary window enters the holder; the helper uses that entry.
    if let [flag, program] = arguments.as_slice() {
        if flag == worker::LAUNCH_ARGUMENT {
            std::process::exit(worker::launch(Path::new(program)));
        }
    }
    let startup = shell::Arguments::new("file-explorer").path().start();
    if let Err(reason) = seeddesk_app_file_browser::private_bus::enter(TITLE) {
        eprintln!("file-explorer: {reason}");
    }
    let request = std::env::var(portal_chooser::DESKTOP_REQUEST_ENV).unwrap_or_default();
    let outcome = match portal_chooser::ticket_in(&request) {
        Some(ticket) => chooser_window::run(ticket, startup.path.as_deref()),
        // Which program opens a link or a file is a window of its own, with
        // no browser and no file-manager service behind it.
        None => match resource_choice_backend::ticket_in(&request) {
            Some(ticket) => resource_choice_window::run(ticket),
            None => run(startup.path.as_deref()),
        },
    };
    shell::finish("file-explorer", outcome);
}

/// Where this session mounts remote places. A look at one can wait for its
/// server, so nothing is asked of it before the window is up.
const MOUNTED: &str = "/run/seeddesk-filesystems";

/// What a window opens on: a folder, and the file in it to choose.
#[derive(Debug, PartialEq, Eq)]
struct Start {
    folder: PathBuf,
    file: Option<PathBuf>,
}

impl Start {
    const fn folder(folder: PathBuf) -> Self {
        Self { folder, file: None }
    }

    /// A folder opens itself and an ordinary file the folder it lies in.
    /// Anything else, a socket, a pipe or a device included, is refused.
    fn at(path: &Path) -> std::io::Result<Self> {
        let path = std::path::absolute(path)?;
        if path.starts_with(MOUNTED) || path.is_dir() {
            return Ok(Self::folder(path));
        }
        match path.parent() {
            Some(folder) if path.is_file() => Ok(Self {
                folder: folder.to_path_buf(),
                file: Some(path),
            }),
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                format!("{} is not a directory or an ordinary file", path.display()),
            )),
        }
    }
}

fn run(requested_start: Option<&Path>) -> Result<(), Box<dyn std::error::Error>> {
    let home = places::home();
    let start = match requested_start {
        Some(path) => Start::at(path)?,
        None => Start::folder(
            std::env::current_dir()
                .ok()
                .filter(|path| path.starts_with(MOUNTED) || path.is_dir())
                .unwrap_or_else(|| home.clone()),
        ),
    };

    let title = window_title();
    let window = shell::Window::new(&title, theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT)
        .minimum(theme::MINIMUM_WIDTH, theme::MINIMUM_HEIGHT);
    shell::run(
        seeddesk_app_ui::this_application!(),
        window,
        |desk, window| Explorer::open(desk, window, home, start),
    )
}

fn window_title() -> String {
    std::env::var(seeddesk_app_file_browser::agent_view::CHAT_ENVIRONMENT)
        .ok()
        .and_then(|chat| chat.parse::<u64>().ok())
        .map_or_else(
            || ui::text(TITLE).to_owned(),
            |chat| {
                ui::format(
                    "File Explorer — Chat {chat}: agent view",
                    &[("chat", &(chat).to_string())],
                )
            },
        )
}

fn browser(text: text::Text, home: PathBuf, start: PathBuf, kept: &Kept) -> App {
    let mut app = App::new(text, home, start);
    if let Some(preferences) = &kept.preferences {
        app.remember_preferences_in(preferences);
    }
    if let Some(sidebar) = &kept.sidebar {
        app.remember_sidebar_in(sidebar);
    }
    if let Some(pinned) = &kept.pinned {
        app.remember_pinned_in(pinned);
    }
    app
}

/// What every window of File Explorer keeps for the next one, whether it
/// browses or answers another program's file question.
#[derive(Default)]
struct Kept {
    sidebar: Option<split_pane::Memory>,
    preferences: Option<preferences::Memory>,
    pinned: Option<pinned::Store>,
}

impl Kept {
    fn of_session() -> Self {
        Self {
            sidebar: split_pane::Memory::of_session(STATE_DIRECTORY),
            preferences: preferences::Memory::of_session(STATE_DIRECTORY),
            pinned: pinned::Store::of_session(STATE_DIRECTORY),
        }
    }
}

/// Both variants drive the same underlying browser so toolbar, threads, watch, drags, and clipboard
/// cannot drift between normal browsing and portal chooser mode.
enum Browser {
    Own(Box<App>),
    Answering(Box<chooser_window::Answering>),
}

impl Deref for Browser {
    type Target = App;

    fn deref(&self) -> &App {
        match self {
            Self::Own(app) => app,
            Self::Answering(answering) => &answering.chooser.browser,
        }
    }
}

impl DerefMut for Browser {
    fn deref_mut(&mut self) -> &mut App {
        match self {
            Self::Own(app) => app,
            Self::Answering(answering) => &mut answering.chooser.browser,
        }
    }
}

impl Browser {
    fn answering(&self) -> Option<&chooser_window::Answering> {
        match self {
            Self::Own(_) => None,
            Self::Answering(answering) => Some(answering),
        }
    }

    fn answering_mut(&mut self) -> Option<&mut chooser_window::Answering> {
        match self {
            Self::Own(_) => None,
            Self::Answering(answering) => Some(answering),
        }
    }

    fn take_requests(&mut self) -> Vec<Request> {
        match self {
            Self::Own(app) => app.take_requests(),
            Self::Answering(answering) => answering.chooser.take_requests(),
        }
    }

    /// One answer from the worker thread, which the question around the
    /// browser reads first for the checks it asked for itself.
    fn worker_event(&mut self, event: Event) -> bool {
        match self {
            Self::Own(app) => app.worker_event(event),
            Self::Answering(answering) => answering.chooser.worker_event(event),
        }
    }

    fn host(&self) -> &dyn seeddesk_app_file_browser::field_input::Host {
        match self {
            Self::Own(app) => &**app,
            Self::Answering(answering) => &answering.chooser,
        }
    }

    fn host_mut(&mut self) -> &mut dyn seeddesk_app_file_browser::field_input::Host {
        match self {
            Self::Own(app) => &mut **app,
            Self::Answering(answering) => &mut answering.chooser,
        }
    }
}

impl seeddesk_app_file_browser::field_input::Host for Browser {
    fn text_field(&self) -> Option<seeddesk_app_file_browser::field_input::View<'_>> {
        self.host().text_field()
    }
    fn text_field_mut(&mut self) -> Option<&mut seeddesk_app_file_browser::field::Field> {
        self.host_mut().text_field_mut()
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        self.host_mut().focus_text_field_at(x, y)
    }
    fn text_field_changed(&mut self) {
        self.host_mut().text_field_changed();
    }
    fn copy_field_text(&self) -> Option<String> {
        self.host().copy_field_text()
    }
    fn select_cut(&mut self) {
        self.host_mut().select_cut();
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        self.host_mut().insert_field_text(text)
    }
    fn paste_field_text(&mut self, text: &str) -> bool {
        self.host_mut().paste_field_text(text)
    }
    fn text_field_paste_failed(&mut self, failure: PasteFailure) {
        self.host_mut().text_field_paste_failed(failure);
    }
    fn refused_sensitive_copy(&mut self) {
        self.host_mut().refused_sensitive_copy();
    }
}

enum ClipboardAction {
    Window(WindowClipboard),
    Files(file_lists::Retained<Clip>),
}

/// What the tray icon of work in progress says.
#[derive(PartialEq)]
struct TrayWork {
    busy: String,
    percent: Option<u8>,
    can_stop: bool,
    colour: u32,
}

struct Explorer {
    notifications: notifications::Client,
    tray: Option<tray::Item>,
    tray_shows: Option<TrayWork>,
    #[cfg(test)]
    tray_made: usize,
    app: Browser,
    /// Present only for ordinary browsing windows, never a file question.
    file_manager: Option<file_manager_host::Connection>,
    window: WindowId,
    commands: Sender<Request>,
    measures: std::sync::Arc<seeddesk_app_file_browser::size_frontier::Frontier<sizes::WorkJob>>,
    size_bound: usize,
    sizes_available: bool,
    pictures: std::sync::Arc<preview::Frontier>,
    /// What follows changes to the directory currently shown, with an owner
    /// of its own for each navigation.
    follower: directory_follow::Follower<Shell<Self>>,
    /// When that directory is read, and read again.
    reading: reading::Reading,
    /// The frame on screen was drawn while the folder was being read, which a
    /// screen reader was told.
    drawn_reading: bool,
    /// Hears when another window pins something. Kept for as long as it is
    /// to hear.
    _pinned_watch: Option<watch::AsyncWatcher>,
    clipboard_actions: Vec<ClipboardAction>,
    file_lists: file_lists::FileLists,
    copy_intent: Option<CopyIntent>,
    listing_copy: Option<(u64, CopyIntent)>,
    /// What the paste whose list is being read was read from, so a cut that
    /// begins moving takes exactly that off the clipboard.
    paste_receipt: Option<SelectionReceipt>,
    /// The source waiting while its drop's list is read. The browser keeps
    /// the destination and action captured when that drop began.
    drop_reading: Option<shell::DropCompletion>,
    /// A paste asked for while this window's own copy was still being
    /// written, read as soon as that copy is on the clipboard.
    paste_waits_for_copy: bool,
    /// Batched launch requests awaiting a Wayland compositor activation token; only launch dispatch
    /// waits, while ordinary input and drawing continue.
    launches: Launches<Vec<Request>>,
    /// Retained whole so the Wayland drag icon can be repainted whenever the drag crosses onto an
    /// output with a different scale factor.
    carried: Option<file_lists::Retained<Drag>>,
    next_button: u64,
    held_button: Option<u64>,
    preparing_drag: Option<u64>,
    /// Exact source offer retained until its stable drop owner settles.
    dropped_completion: Option<(u64, shell::DropCompletion)>,
    dirty: bool,
    /// The beat turning the waiting marks, and when they were last drawn. It
    /// runs while one is on screen, so an idle window wakes for nothing.
    spinner: Beat,
    turned: Option<Instant>,
}

#[cfg(test)]
fn finish_fixture_listing(app: &mut App) {
    for request in app.take_requests() {
        if let Request::ListDirectory {
            owner: seeddesk_app_file_browser::app::ListOwner::Main,
            request,
            path,
        } = request
        {
            let entries = seeddesk_app_file_browser::files::list(&path);
            app.directory_listed(request, path, entries);
        }
    }
}

impl Explorer {
    fn open(
        desk: &mut Desk<Self>,
        window: WindowId,
        home: PathBuf,
        start: Start,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut app = browser(text::Text::new()?, home, start.folder, &Kept::of_session());
        if let Some(file) = &start.file {
            app.choose_when_listed(file);
        }
        Self::start(desk, window, Browser::Own(Box::new(app)))
    }

    #[cfg(test)]
    fn fixture_open(
        desk: &mut Desk<Self>,
        window: WindowId,
        home: PathBuf,
        start: PathBuf,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut app = browser(text::Text::new()?, home, start, &Kept::default());
        finish_fixture_listing(&mut app);
        Self::start(desk, window, Browser::Own(Box::new(app)))
    }

    fn start(
        desk: &mut Desk<Self>,
        window: WindowId,
        mut app: Browser,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let handle = desk.handle();
        let (events, incoming) = channel::channel();
        let commands = worker::spawn(move |event| events.send(event).is_ok());
        handle
            .insert_source(incoming, |event, _, shell: &mut Shell<Self>| {
                if let channel::Event::Msg(event) = event {
                    shell.app.worker_event(&mut shell.desk, event);
                }
            })
            .map_err(|error| format!("cannot listen to the disk worker: {error}"))?;

        if let Browser::Answering(answering) = &mut app {
            let (events, incoming) = channel::channel();
            handle
                .insert_source(incoming, |event, _, shell: &mut Shell<Self>| {
                    if let channel::Event::Msg(event) = event {
                        let explorer = &mut shell.app;
                        if let Browser::Answering(answering) = &mut explorer.app {
                            explorer.dirty |= answering.source_event(event);
                            explorer.noted(&shell.desk, FrameTrigger::Service);
                        }
                    }
                })
                .map_err(|error| format!("cannot listen for file lists: {error}"))?;
            answering.listen_sources(events);
        }

        // Adding a directory up and converting a file into a picture are
        // both slower than a frame and neither may hold the other up, so
        // each has its own thread and its own way back into this loop.
        let (measurements, measured) = channel::channel();
        let size_bound =
            seeddesk_app_file_browser::listing_model::Configuration::browser().page_rows;
        app.use_bounded_sizes();
        let measures = sizes::spawn_prepared(
            app.generation(),
            std::num::NonZeroUsize::new(size_bound).expect("a listing page has rows"),
            move |measured| measurements.send(measured).is_ok(),
        );
        handle
            .insert_source(measured, |event, _, shell: &mut Shell<Self>| {
                if let channel::Event::Msg(measured) = event {
                    let explorer = &mut shell.app;
                    explorer.size_report(measured);
                    explorer.noted(&shell.desk, FrameTrigger::Service);
                    explorer.flush_requests(&mut shell.desk);
                }
            })
            .map_err(|error| format!("cannot listen for directory sizes: {error}"))?;
        // Preview workers share one channel sender behind a Mutex rather than duplicating it; a
        // worker that panics leaves the sender usable.
        let (made, previews) = channel::channel();
        let made = std::sync::Mutex::new(made);
        let pictures = preview::spawn(app.generation(), move |preview| {
            made.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .send(preview)
                .is_ok()
        });
        handle
            .insert_source(previews, |event, _, shell: &mut Shell<Self>| {
                if let channel::Event::Msg(made) = event {
                    let explorer = &mut shell.app;
                    explorer.dirty |= explorer.app.previewed(made);
                    explorer.noted(&shell.desk, FrameTrigger::Service);
                }
            })
            .map_err(|error| format!("cannot listen for previews: {error}"))?;
        let pinned_watch = app.pinned_document().and_then(|document| {
            follow_pinned(handle, document)
                .inspect_err(|error| {
                    eprintln!("file-explorer: cannot follow the pinned folders: {error}");
                })
                .ok()
        });
        let follower = directory_follow::Follower::new(
            handle.clone(),
            seeddesk_app_file_browser::network_locations_protocol::path_needs_worker,
            |shell: &mut Shell<Self>, generation, batch| {
                let now = shell.desk.now();
                shell.app.directory_changed(generation, &batch, now);
                shell.app.flush_requests(&mut shell.desk);
            },
        );
        handle
            .insert_source(
                Timer::from_duration(SPACE_POLL),
                |_, _, shell: &mut Shell<Self>| {
                    if let Some(request) = shell.app.app.measure_space_request() {
                        shell.app.request(request);
                    }
                    TimeoutAction::ToDuration(SPACE_POLL)
                },
            )
            .map_err(|error| format!("cannot watch this filesystem's free space: {error}"))?;
        let notifications =
            notifications::Client::listen(desk, ui::text(TITLE), |_: &mut Explorer, _, event| {
                // The finished transfer the notice is about is shown in this
                // window, which is where somebody coming back looks for it.
                if let notifications::Event::Unavailable(reason)
                | notifications::Event::Undelivered { reason, .. } = event
                {
                    eprintln!("file-explorer: {reason}");
                }
            })?;
        let file_manager = if matches!(&app, Browser::Own(_)) {
            Some(file_manager_host::Connection::start(desk)?)
        } else {
            None
        };
        let (file_lists_done, file_lists_answered) = channel::channel::<file_lists::Answer>();
        desk.handle()
            .insert_source(file_lists_answered, |event, _, shell: &mut Shell<Self>| {
                if let channel::Event::Msg(answer) = event {
                    let (id, done) = answer.into_parts();
                    let explorer = &mut shell.app;
                    explorer.file_list_done(&mut shell.desk, id, done);
                    explorer.noted(&shell.desk, FrameTrigger::Service);
                }
            })
            .map_err(|error| format!("cannot listen for lists of files: {error}"))?;
        let mut explorer = Self {
            notifications,
            tray: None,
            tray_shows: None,
            #[cfg(test)]
            tray_made: 0,
            app,
            file_manager,
            window,
            commands,
            measures,
            size_bound,
            sizes_available: true,
            pictures,
            follower,
            reading: reading::Reading::default(),
            drawn_reading: false,
            _pinned_watch: pinned_watch,
            clipboard_actions: Vec::new(),
            file_lists: file_lists::FileLists::new(file_lists_done),
            copy_intent: None,
            listing_copy: None,
            paste_receipt: None,
            drop_reading: None,
            paste_waits_for_copy: false,
            launches: Launches::default(),
            carried: None,
            next_button: 0,
            held_button: None,
            preparing_drag: None,
            dropped_completion: None,
            dirty: false,
            spinner: Beat::new(Duration::ZERO),
            turned: None,
        };
        explorer.flush_requests(desk);
        Ok(explorer)
    }

    /// Attribute the frame about to be drawn to `trigger` in the window's
    /// stall record, when what arrived changed anything.
    fn noted(&self, desk: &Desk<Self>, trigger: FrameTrigger) {
        if self.dirty {
            desk.note(self.window, trigger);
        }
    }

    /// Move the directory watch after navigation, or with `force` try again what could not be
    /// followed.
    /// Symlink-prefix and other eligibility checks belong to the owner and must never run on the
    /// window thread.
    fn follow_directory(&mut self, now: Instant, force: bool) {
        let directory = &self.app.directory;
        let places = || {
            if self.app.in_trash() {
                trash::home_folders()
            } else {
                vec![directory.clone()]
            }
        };
        if self.follower.follow(directory, places, force) {
            self.reading.opened(now);
        }
    }

    /// One batch from the owner of navigation `generation`. Superseded
    /// navigations cannot refresh or claim the newly opened folder.
    fn directory_changed(&mut self, generation: u64, batch: &WatchBatch, now: Instant) {
        let heard = self.follower.heard(generation, batch, &self.app.directory);
        if heard.followed && self.reading.followed() {
            self.read_again();
        } else if heard.changed {
            self.reading.changed(now);
        }
    }

    /// Read the open folder again because it may have changed. Nothing is
    /// drawn for that until the answer differs from what is shown.
    fn read_again(&mut self) {
        self.app.reload();
        // A file written, added or removed here may change what Git says
        // about this folder, and a `.git` made here starts a repository.
        self.app.refresh_git();
    }

    /// Whether the open folder is shown, read and followed by nothing, so
    /// that only reading it again finds out what changed. The Trash of other
    /// volumes is followed by nothing either, but a Trash changes rarely
    /// enough that coming back to the window is soon enough for it.
    fn unfollowed(&self) -> bool {
        !self.follower.arming() && !self.follower.active(&self.app.directory) && self.disk_shown()
    }

    /// The panel shows the disk rather than an app's own place, and no
    /// reading of it is under way.
    fn disk_shown(&self) -> bool {
        !self.app.reading_directory()
            && self
                .app
                .answering()
                .is_none_or(|answering| answering.chooser.showing_place().is_none())
    }

    /// Start either an internal listing drag or a Wayland external drag carried out by the window
    /// shell from the originating press.
    fn begin_drag(&mut self, desk: &mut Desk<Self>) {
        let ready = self.app.take_listing_drag().or_else(|| {
            let drag = self.app.take_drag()?;
            match ContentRetirement::acquire() {
                Some(cleanup) => Some((drag, cleanup.into_shared())),
                None => {
                    owned_work::retire(drag);
                    None
                }
            }
        });
        let Some((drag, cleanup)) = ready else {
            return;
        };
        let Some(generation) = self.held_button else {
            cleanup.retire(drag);
            return;
        };
        let icon = paint::drag_icon_size(&self.app, &drag);
        self.preparing_drag = Some(generation);
        if let Some(done) = self.file_lists.run(file_lists::Retained::shared(
            file_lists::Job::Drag {
                generation,
                drag,
                icon,
            },
            cleanup,
        )) {
            self.file_list_answer(desk, done);
        }
    }

    /// Decode arrived drop paths immediately for short lists or off-thread for long ones, keeping
    /// the source waiting via completion while the browser retains the original destination and
    /// action.
    fn finish_drop(
        &mut self,
        desk: &mut Desk<Self>,
        dropped: Result<Received, PasteFailure>,
        completion: shell::DropCompletion,
    ) {
        self.dirty = true;
        match dropped {
            Ok(received) => {
                let Some(cleanup) = ContentRetirement::acquire() else {
                    self.app
                        .drop_failed(ui::owned("What was dropped could not be read.", &[]));
                    return;
                };
                let Some(preparation) = self.app.drop_preparation() else {
                    return;
                };
                self.drop_reading = Some(completion);
                let job = file_lists::Job::Drop {
                    content: received.into_content().content,
                    preparation,
                };
                if let Some(done) = self.file_lists.run(file_lists::Retained::new(job, cleanup)) {
                    self.file_list_answer(desk, done);
                }
            }
            // The content path has no fixed byte limit; TooLong reports an
            // allocation/representation failure, distinct from Unreadable.
            Err(PasteFailure::TooLong) => self.app.drop_failed(ui::owned(
                "There is not enough free memory to take that many dropped files.",
                &[],
            )),
            Err(PasteFailure::Unsuitable) => self.app.drop_failed(ui::owned(
                "What was dropped there is not a list of files.",
                &[],
            )),
            Err(PasteFailure::Unreadable) => {
                self.app
                    .drop_failed(ui::owned("What was dropped could not be read.", &[]));
            }
        }
    }

    /// The paths of a dropped list have been read: take them, with the
    /// destination and action kept by the browser, unless its source stopped waiting.
    fn read_drop(
        &mut self,
        desk: &mut Desk<Self>,
        completion: shell::DropCompletion,
        paths: Result<Option<Box<seeddesk_app_file_browser::app::PreparedDrop>>, OutOfMemory>,
        cleanup: SharedContentRetirement,
    ) {
        self.dirty = true;
        if !completion.is_pending() {
            self.app.abandon_drop();
            cleanup.retire(paths);
            return;
        }
        match paths {
            Ok(Some(prepared)) => match self.app.adopt_prepared_drop(prepared) {
                Ok(owner) => {
                    self.dropped_completion = Some((owner, completion));
                    self.flush_requests(desk);
                }
                Err(prepared) => cleanup.retire(prepared),
            },
            Ok(None) => self.app.drop_failed(ui::owned(
                "What was dropped there is not a list of files.",
                &[],
            )),
            Err(OutOfMemory) => self.app.drop_failed(ui::owned(
                "There is not enough free memory to take that many dropped files.",
                &[],
            )),
        }
    }

    /// Admission and progress never settle the source; the model publishes
    /// one terminal receipt under the originating drop owner.
    fn settle_drop(&mut self) {
        if self
            .dropped_completion
            .as_ref()
            .is_some_and(|(_, completion)| !completion.is_pending())
        {
            self.app.abandon_drop();
        }
        let Some((owner, success)) = self.app.take_drop_receipt() else {
            return;
        };
        if self
            .dropped_completion
            .as_ref()
            .is_some_and(|(held, _)| *held == owner)
        {
            let (_, completion) = self.dropped_completion.take().expect("matching drop owner");
            completion.finish(success);
        }
    }

    fn refuse_drop(&mut self) {
        self.app.abandon_drop();
        self.settle_drop();
        // Also reject an offer whose model admission never existed, and one
        // whose list is still being read.
        self.dropped_completion = None;
        self.drop_reading = None;
        self.file_lists.forget(file_lists::Kind::Drop);
    }

    /// Keep the real cleanup reservation beside the export it admitted.
    fn queue_clipboard(&mut self, action: WindowClipboard, cleanup: Option<ContentRetirement>) {
        self.clipboard_actions.push(match action {
            WindowClipboard::Files(clip) => ClipboardAction::Files(file_lists::Retained::new(
                clip,
                cleanup.expect("file export was admitted before collecting its paths"),
            )),
            action => ClipboardAction::Window(action),
        });
    }

    /// Take up what a menu row just chosen asks of the clipboard, while the
    /// press or key that chose it is still the window's newest input.
    fn capture_menu_clipboard(&mut self) {
        let Some((wanted, cleanup)) = self.app.take_menu_clipboard() else {
            return;
        };
        self.queue_clipboard(wanted, cleanup);
    }

    fn capture_listing_copy(&mut self, desk: &mut Desk<Self>) {
        let Some(export) = self.app.take_listing_copy_started() else {
            return;
        };
        self.file_lists.forget(file_lists::Kind::Copy);
        self.copy_intent = None;
        self.listing_copy = desk
            .clipboard()
            .intend_copy()
            .map(|intent| (export, intent));
        if self.listing_copy.is_none() {
            self.app.cancel_listing_file_copy(export);
        }
    }

    fn settle_clipboard(&mut self, desk: &mut Desk<Self>) {
        if let Some(text) = self.app.network.copy.take() {
            self.queue_clipboard(WindowClipboard::Offer(text), None);
        }
        if let Some((export, clip, cleanup)) = self.app.take_listing_file_copy() {
            match self.listing_copy.take() {
                Some((wanted, intent)) if wanted == export => {
                    self.copy_intent = Some(intent);
                    if let Some(done) = self.file_lists.run(file_lists::Retained::shared(
                        file_lists::Job::Copy(clip),
                        cleanup,
                    )) {
                        self.file_list_answer(desk, done);
                    }
                }
                other => {
                    self.listing_copy = other;
                    cleanup.retire(clip);
                }
            }
        }
        if let Some((export, paths, cleanup)) = self.app.take_listing_path_copy() {
            match self.listing_copy.take() {
                Some((wanted, intent)) if wanted == export => {
                    self.copy_intent = Some(intent);
                    if let Some(done) = self.file_lists.run(file_lists::Retained::shared(
                        file_lists::Job::CopyPaths(paths),
                        cleanup,
                    )) {
                        self.file_list_answer(desk, done);
                    }
                }
                other => {
                    self.listing_copy = other;
                    cleanup.retire(paths);
                }
            }
        }
        if self
            .listing_copy
            .as_ref()
            .is_some_and(|(export, _)| !self.app.listing_copy_pending(*export))
        {
            self.listing_copy = None;
        }
        if let Some(action) = self.app.take_copied_paths() {
            self.queue_clipboard(action, None);
        }
        for action in std::mem::take(&mut self.clipboard_actions) {
            let action = match action {
                ClipboardAction::Files(clip) => {
                    if let Some(intent) = desk.clipboard().intend_copy() {
                        self.copy_intent = Some(intent);
                        if let Some(done) = self.file_lists.run(clip.map(file_lists::Job::Copy)) {
                            self.file_list_answer(desk, done);
                        }
                    }
                    continue;
                }
                ClipboardAction::Window(action) => action,
            };
            match action {
                WindowClipboard::Offer(text) | WindowClipboard::Took(text) => {
                    // Text copied now takes the place of files still being
                    // written for an earlier copy.
                    self.file_lists.forget(file_lists::Kind::Copy);
                    self.copy_intent = None;
                    if desk.clipboard().copy(text) {
                        // Files this window copied or cut are no longer what
                        // a paste would bring once text has taken their place.
                        self.dirty |= self.app.window_clipboard_replaced();
                    }
                }
                WindowClipboard::Wanted => {
                    use seeddesk_app_file_browser::field_input::Host as _;
                    match self.app.text_field() {
                        Some(view) => {
                            let token = view.field.token();
                            desk.clipboard().paste(token);
                        }
                        None => {
                            self.app.window_paste_failed();
                            self.dirty = true;
                        }
                    }
                }
                WindowClipboard::Files(_) => unreachable!("file exports retain their admission"),
                WindowClipboard::WantedFiles => {
                    if self.file_lists.awaits(file_lists::Kind::Copy) || self.listing_copy.is_some()
                    {
                        self.paste_waits_for_copy = true;
                    } else {
                        self.read_pasted_files(desk);
                    }
                }
            }
        }
        // Text copied since takes the place of a copy a paste waited for.
        if self.paste_waits_for_copy
            && !self.file_lists.awaits(file_lists::Kind::Copy)
            && self.listing_copy.is_none()
        {
            self.read_pasted_files(desk);
        }
    }

    fn read_pasted_files(&mut self, desk: &mut Desk<Self>) {
        self.paste_waits_for_copy = false;
        // A newer paste takes the place of one whose list is still being read.
        self.file_lists.forget(file_lists::Kind::Paste);
        self.paste_receipt = None;
        if !desk.clipboard().paste_for_window_with_companions(
            drag::PASTED_FILES_CONTENT,
            drag::PASTED_FILES_CONTENT_COMPANIONS,
        ) {
            self.paste_files(desk, no_files(), None, None);
        }
    }

    fn finish_paste(&mut self, desk: &mut Desk<Self>, pasted: Result<Received, PasteFailure>) {
        match pasted {
            Ok(received) => {
                let Some(cleanup) = ContentRetirement::acquire() else {
                    self.paste_failed(ui::owned("The clipboard could not be read.", &[]));
                    return;
                };
                let Some(preparation) = self.app.paste_preparation() else {
                    return;
                };
                let ContentReceived {
                    format,
                    content,
                    companions,
                    receipt,
                } = received.into_content();
                self.paste_receipt = Some(receipt);
                let job = file_lists::Job::Paste {
                    format,
                    content,
                    companions,
                    preparation,
                };
                if let Some(done) = self.file_lists.run(file_lists::Retained::new(job, cleanup)) {
                    self.file_list_answer(desk, done);
                }
            }
            Err(PasteFailure::Unsuitable) => self.paste_files(desk, no_files(), None, None),
            Err(PasteFailure::Unreadable) => {
                self.paste_failed(ui::owned("The clipboard could not be read.", &[]))
            }
            // No fixed byte limit; this is allocation/representation failure.
            Err(PasteFailure::TooLong) => self.paste_failed(ui::owned(
                "There is not enough free memory to paste that many files.",
                &[],
            )),
        }
    }

    fn file_list_done(&mut self, desk: &mut Desk<Self>, id: u64, done: file_lists::Reply) {
        if let Some(done) = self.file_lists.finished(id, done) {
            self.file_list_answer(desk, done);
        }
        if self.paste_waits_for_copy
            && !self.file_lists.awaits(file_lists::Kind::Copy)
            && self.listing_copy.is_none()
        {
            self.read_pasted_files(desk);
        }
    }

    fn file_list_answer(&mut self, desk: &mut Desk<Self>, reply: file_lists::Reply) {
        let done = match reply {
            file_lists::Reply::Complete(done) => done,
            file_lists::Reply::Unavailable(kind) => {
                match kind {
                    file_lists::Kind::Drag => {
                        self.preparing_drag = None;
                        self.app
                            .notice
                            .say(Words::trouble(ui::text("listing.selection.unavailable")));
                        self.dirty = true;
                    }
                    file_lists::Kind::Copy => {
                        if let Some(intent) = self.copy_intent.take() {
                            self.copied(desk, intent, Err(PrepareFailure::Unavailable));
                        }
                    }
                    file_lists::Kind::Paste => {
                        if self.paste_receipt.take().is_some() {
                            self.paste_failed(ui::owned("The clipboard could not be read.", &[]));
                        }
                    }
                    file_lists::Kind::Drop => {
                        if self.drop_reading.take().is_some() {
                            self.app
                                .drop_failed(ui::owned("What was dropped could not be read.", &[]));
                            self.dirty = true;
                        }
                    }
                }
                return;
            }
        };
        let (done, cleanup) = done.into_parts();
        match done {
            file_lists::Done::Dragged {
                generation,
                prepared,
            } => {
                if self.preparing_drag != Some(generation) || self.held_button != Some(generation) {
                    cleanup.retire(prepared);
                    return;
                }
                self.preparing_drag = None;
                match prepared {
                    Ok(prepared) => {
                        let (drag, carrying) = *prepared;
                        if desk.carrying() {
                            desk.end_drag();
                        }
                        if desk.start_drag(self.window, carrying) {
                            drop(
                                self.carried
                                    .replace(file_lists::Retained::shared(drag, cleanup)),
                            );
                        } else {
                            cleanup.retire(drag);
                        }
                    }
                    Err(_) => {
                        self.app
                            .notice
                            .say(Words::trouble(ui::text("listing.selection.unavailable")));
                        self.dirty = true;
                    }
                }
            }
            file_lists::Done::PathsCopied(prepared) => {
                if let Some(intent) = self.copy_intent.take() {
                    match prepared {
                        Ok(prepared) => {
                            if desk.clipboard().offer_prepared(intent, prepared) {
                                self.dirty |= self.app.window_clipboard_replaced();
                            }
                        }
                        Err(file_lists::PathCopyError::Path(error)) => {
                            self.app.path_copy_failed(error);
                            self.dirty = true;
                        }
                        Err(file_lists::PathCopyError::Prepare(error)) => {
                            self.copied(desk, intent, Err(error));
                        }
                    }
                } else {
                    cleanup.retire(prepared);
                }
            }
            file_lists::Done::Copied(prepared) => {
                if let Some(intent) = self.copy_intent.take() {
                    self.copied(desk, intent, prepared);
                } else {
                    cleanup.retire(prepared);
                }
            }
            file_lists::Done::Pasted(clip) => {
                if let Some(receipt) = self.paste_receipt.take() {
                    match clip {
                        Ok(clip) => {
                            if let Some(mut prepared) = clip {
                                let cut = prepared.cut();
                                if self.app.adopt_prepared_paste(&mut prepared) && cut {
                                    desk.clipboard().clear_receipt(&receipt);
                                }
                                cleanup.retire(prepared);
                                self.dirty = true;
                            } else {
                                self.paste_files(desk, no_files(), Some(receipt), None);
                            }
                        }
                        Err(OutOfMemory) => self.paste_failed(ui::owned(
                            "There is not enough free memory to paste that many files.",
                            &[],
                        )),
                    }
                } else {
                    cleanup.retire(clip);
                }
            }
            file_lists::Done::Dropped(paths) => {
                if let Some(completion) = self.drop_reading.take() {
                    self.read_drop(desk, completion, paths, cleanup);
                } else {
                    cleanup.retire(paths);
                }
            }
        }
    }

    /// Offer a copy whose list of files has been written, unless something
    /// copied since has taken its place.
    fn copied(
        &mut self,
        desk: &mut Desk<Self>,
        intent: CopyIntent,
        prepared: Result<PreparedContent, PrepareFailure>,
    ) {
        match prepared {
            Ok(prepared) => {
                desk.clipboard().offer_prepared(intent, prepared);
            }
            Err(PrepareFailure::OutOfMemory) => {
                // Nothing this window cut is on its way to the clipboard,
                // so no row stays drawn as cut.
                self.app.window_clipboard_replaced();
                self.app
                    .notice
                    .say_owned(
                        ui::owned(
                            "There is not enough free memory to put that many files on the clipboard.",
                            &[],
                        ),
                        seeddesk_app_file_browser::status_line::Tone::Trouble,
                    )
                    .expect("validated Explorer notice");
                self.dirty = true;
            }
            Err(PrepareFailure::Unavailable) => {
                self.app.window_clipboard_replaced();
                self.app.notice.say_owned(
                    ui::owned("Those files could not be put on the clipboard. Try copying them again.", &[]),
                    seeddesk_app_file_browser::status_line::Tone::Trouble,
                ).expect("validated Explorer clipboard refusal");
                self.dirty = true;
            }
            Err(PrepareFailure::Unofferable) => {}
        }
    }

    /// Hand pasted files to the browser to copy or move; for a cut, clear the clipboard only if it
    /// still holds the exact selection receipt read from so newer copies are never clobbered.
    fn paste_files(
        &mut self,
        desk: &mut Desk<Self>,
        clip: Clip,
        read: Option<SelectionReceipt>,
        cleanup: Option<SharedContentRetirement>,
    ) {
        let cut = clip.cut;
        self.dirty = true;
        if let Err(clip) = self.app.try_paste_files_from_window(clip) {
            if let Some(cleanup) = cleanup {
                cleanup.retire(clip);
            }
            return;
        }
        if !cut {
            return;
        }
        if let Some(read) = read {
            desk.clipboard().clear_receipt(&read);
        }
    }

    fn paste_failed(&mut self, message: impl Into<ui::Presented>) {
        self.app.window_file_paste_failed(message);
        self.dirty = true;
    }

    fn request(&mut self, request: Request) {
        if let Err(refusal) = self.commands.send(request) {
            // Told as the worker's own refusal, so a check the question
            // around the browser is waiting on ends as well.
            self.app
                .worker_event(Event::RequestUndelivered(Box::new(refusal.0)));
            // A worker that has gone is a window that can still browse files.
            // What must not happen is a window that waits forever for one:
            // whatever it was waiting for is over, and said to be.
            self.app.busy = None;
            self.app.notice.say(Words::trouble(
                "This window can no longer reach its disk worker. Close and reopen File \
                 Explorer to use file operations, Trash, or volumes.",
            ));
            self.dirty = true;
        }
    }

    /// Dispatch queued requests at the end of every turn before drawing (as well as after events)
    /// so scrolled-past entries are never requested.
    fn flush_requests(&mut self, desk: &mut Desk<Self>) {
        self.flush_requests_from_input(desk, false);
    }

    fn size_report(&mut self, report: sizes::PreparedReport) {
        match report {
            sizes::PreparedReport::Changed(session) => {
                self.dirty |= self.app.listing_inputs_changed(session);
            }
            sizes::PreparedReport::LegacyMeasured(value) => {
                self.dirty |= self.app.measured(value);
            }
            sizes::PreparedReport::Rechecking(token) => {
                self.app.size_page_rechecking(&token);
            }
            sizes::PreparedReport::Drained(token) => {
                self.dirty |= self.app.size_page_drained(&token);
            }
            sizes::PreparedReport::Stopped => {
                self.sizes_available = false;
                self.app.size_page_ended();
            }
        }
    }

    /// Hand work to the worker. Launch work caused by a key or a press waits
    /// for the compositor's launch token for that key or press, which the
    /// program it starts is handed so that it may take the focus.
    fn flush_requests_from_input(&mut self, desk: &mut Desk<Self>, from_input: bool) {
        self.settle_file_manager(desk);
        self.flush_launches();
        let now = desk.now();
        self.follow_directory(now, false);
        let mut requests = self.app.take_requests();
        requests.extend(self.app.take_git_question());
        let requests = self.reading.admit(
            requests,
            self.follower.arming(),
            self.follower.active(&self.app.directory),
            now,
        );
        let launching = requests
            .iter()
            .any(|request| matches!(request, Request::Open { .. } | Request::Run { .. }));
        if from_input && launching {
            self.launches.ask(desk, self.window, None, requests);
            // A token that cannot be asked for at all is not waited for.
            self.flush_launches();
        } else {
            self.send_requests(requests, None);
        }
        self.settle_drop();
        self.app.queue_visible_work();
        // What is on screen is asked for first, so a window scrolled past a
        // hundred folders answers the ones being looked at rather than the
        // hundred behind them.
        if self.sizes_available {
            self.app
                .admit_visible_sizes(&self.measures, self.size_bound);
        }
        self.app.admit_visible_previews(&self.pictures);
    }

    /// Hand over the launch work whose token has arrived, or that has waited
    /// for one long enough, without ever blocking the event that caused it.
    fn flush_launches(&mut self) {
        for (requests, token) in self.launches.ready(Instant::now()) {
            self.send_requests(requests, token);
        }
    }

    fn send_requests(&mut self, requests: Vec<Request>, mut activation_token: Option<String>) {
        for mut request in requests {
            match &mut request {
                Request::Open {
                    activation_token: carried,
                    ..
                }
                | Request::Run {
                    activation_token: carried,
                    ..
                } => *carried = activation_token.take(),
                _ => {}
            }
            self.request(request);
        }
    }

    /// Keep the tray icon of work in progress in step with it. It is made
    /// again only when what it says changed, not on every turn of the loop.
    fn show_work_in_tray(&mut self, desk: &mut Desk<Self>) {
        let Some(busy) = &self.app.busy else {
            self.tray = None;
            self.tray_shows = None;
            return;
        };
        let shows = TrayWork {
            busy: busy.clone(),
            percent: self.app.busy_progress,
            can_stop: self.app.transfer_active,
            colour: seeddesk_ui::appearance::theme::with(|t| {
                t.palette.widgets.app_file_explorer_tray_busy.argb()
            }),
        };
        if self.tray.is_some() && self.tray_shows.as_ref() == Some(&shows) {
            return;
        }
        let badge = shows
            .percent
            .map_or("…".into(), seeddesk_app_file_browser::regional::integer);
        let mut state = tray::State::new(
            "file-explorer",
            format!("{} · {}", ui::text(TITLE), shows.busy),
            tray::Icon::badge(&badge, shows.colour),
        );
        state.item_is_menu = true;
        state.tooltip.clone_from(&shows.busy);
        if shows.can_stop {
            state.menu = self.app.command_table().tray_menu([(1, 111)]);
        }
        if let Some(item) = &self.tray {
            item.update(state);
        } else {
            self.tray = tray::Item::listen(desk, state, |explorer: &mut Explorer, desk, event| {
                if matches!(event, tray::Event::Menu(1)) {
                    explorer.app.window_command(111);
                    desk.redraw(explorer.window);
                }
            })
            .ok();
        }
        self.tray_shows = Some(shows);
        #[cfg(test)]
        {
            self.tray_made += 1;
        }
    }

    /// Turn the waiting marks that are on screen, at the rate of the display
    /// showing them, and draw nothing but them.
    fn follow_spinner(&mut self, desk: &mut Desk<Self>, now: Instant) {
        let marks = match &self.app {
            Browser::Own(app) => paint::spinners(app),
            Browser::Answering(answering) => {
                seeddesk_app_file_browser::chooser::paint::spinners(&answering.chooser)
            }
        };
        if marks.is_empty() {
            self.spinner.stop();
            self.turned = None;
            return;
        }
        self.spinner.run(now);
        if self
            .turned
            .is_some_and(|turned| now.saturating_duration_since(turned) < animation::frame())
        {
            return;
        }
        self.turned = Some(now);
        self.app
            .turn_spinner(f64::from(self.spinner.phase(now, SPINNER_TURN)));
        desk.note(self.window, FrameTrigger::Animation);
        for mark in marks {
            desk.damage_look(self.window, Damage::Area(mark));
        }
    }

    fn spinner_wait(&self, now: Instant) -> Option<Duration> {
        let turned = self.turned?;
        Some((turned + animation::frame()).saturating_duration_since(now))
    }

    /// Forward a worker event to the browser and emit a desktop notification for finished transfers
    /// only when this window lacks keyboard focus.
    fn worker_event(&mut self, desk: &mut Desk<Self>, event: Event) {
        let notification = match &event {
            Event::FileOperation { event, .. } => {
                completion_notice(event.as_ref(), desk.keyboard_focus() == Some(self.window))
            }
            _ => None,
        };
        let changed = self.app.worker_event(event);
        self.dirty |= changed;
        if changed {
            if let Some(note) = notification {
                if let Err(reason) = self.notifications.show("file-operation", note) {
                    eprintln!("file-explorer: {reason}");
                }
            }
        }
        if self.drawn_reading && !self.app.reading_directory() {
            self.drawn_reading = false;
            self.dirty = true;
        }
        self.noted(desk, FrameTrigger::Service);
        self.flush_requests(desk);
    }
}

impl Application for Explorer {
    fn command_toolbar(
        &self,
        _: WindowId,
    ) -> Option<seeddesk_app_file_browser::commands::ToolbarArea> {
        // An in-panel question stands in front of the toolbar.
        let question_stands = self
            .app
            .answering()
            .is_some_and(chooser_window::Answering::question_stands);
        (self.app.dialog.is_none() && !self.app.network.panel_open() && !question_stands).then(
            || seeddesk_app_file_browser::commands::ToolbarArea {
                area: seeddesk_app_file_browser::layout::command_strip(&self.app),
                icons_only: true,
            },
        )
    }

    fn commands(&self, _: WindowId) -> seeddesk_app_file_browser::commands::Table<u32> {
        let mut table = self.app.command_table();
        if let Some(answering) = self.app.answering() {
            answering.add_commands(&mut table);
        }
        table
    }
    fn command(&mut self, desk: &mut Desk<Self>, _: WindowId, action: u32) -> bool {
        if let Some(answering) = self.app.answering_mut() {
            if let Some(changed) = answering.command(desk, self.window, action) {
                return changed;
            }
        }
        let cleanup = matches!(action, 100 | 101)
            .then(ContentRetirement::acquire)
            .flatten();
        self.app.set_listing_copy_cleanup(cleanup);
        let (handled, clip) = self.app.window_command(action);
        let cleanup = self.app.take_unused_listing_copy_cleanup();
        self.capture_listing_copy(desk);
        if let Some(clip) = clip {
            self.queue_clipboard(clip, cleanup);
        }
        self.flush_requests_from_input(desk, true);
        self.settle_clipboard(desk);
        handled
    }
    fn about(&self) -> Option<seeddesk_app_file_browser::about::Info> {
        Some(seeddesk_app_file_browser::app_about!("icon.png"))
    }

    /// A browsing window keeps its tabs when the person saves it to start
    /// again ([`startup_state`]); a window answering another program's file
    /// question keeps nothing, since that question is over once answered.
    fn keeps_startup_state(&self) -> bool {
        matches!(self.app, Browser::Own(_))
    }

    fn startup_state(&self, window: WindowId) -> Option<serde_json::Value> {
        match &self.app {
            Browser::Own(app) if window == self.window => startup_state::of(app),
            _ => None,
        }
    }

    fn restore_startup_state(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        state: serde_json::Value,
    ) {
        let Browser::Own(app) = &mut self.app else {
            return;
        };
        if window != self.window || !startup_state::restore(app, &state) {
            return;
        }
        self.flush_requests(desk);
        desk.redraw(window);
    }

    type Fields<'a> = Option<&'a mut Browser>;

    /// The browser's fields, and a question's name to save under. While the
    /// asking program's own extra questions have the keyboard, no field has
    /// it.
    fn fields(&mut self, _: WindowId) -> Option<&mut Browser> {
        let strip = self
            .app
            .answering()
            .is_some_and(chooser_window::Answering::questions_have_keys);
        (!strip).then_some(&mut self.app)
    }

    fn paint(&mut self, window: WindowId, frame: &mut Frame<'_>) {
        // The shell paints the same buttons once this returns.
        self.app.host_paints_commands = self.command_toolbar(window).is_some();
        self.drawn_reading = self.app.reading_directory();
        let mut canvas = frame.canvas();
        match &mut self.app {
            Browser::Own(app) => paint::frame(&mut canvas, app),
            Browser::Answering(answering) => answering.paint(&mut canvas),
        }
        let shown = match &self.app {
            Browser::Own(app) => app.file_manager_properties(),
            Browser::Answering(_) => None,
        };
        if let Some(connection) = &mut self.file_manager {
            connection.painted(shown);
        }
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        match &mut self.app {
            Browser::Own(app) => app.resized(width, height),
            Browser::Answering(answering) => answering.resized(width, height),
        }
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.app.text.set_scale(scale);
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        if self.app.answering().is_none() {
            desk.set_title(self.window, &window_title());
        }
        if layout_changed {
            self.app.appearance_changed();
            if let Some(answering) = self.app.answering_mut() {
                answering.appearance_changed();
            }
        }
    }

    /// A key while the asking program's own extra questions have the
    /// keyboard, which no field is offered.
    fn key_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        key: &Key<'_>,
    ) -> bool {
        if !self
            .app
            .answering()
            .is_some_and(chooser_window::Answering::questions_have_keys)
        {
            return false;
        }
        if self.key(desk, window, key) {
            desk.redraw(window);
        }
        true
    }

    fn key(&mut self, desk: &mut Desk<Self>, window: WindowId, key: &Key<'_>) -> bool {
        let Some((pressed, typed)) = key.pressed() else {
            // A function key the browser has no name for can still be the
            // shortcut of one of its commands, as F4 is.
            let action = self
                .commands(window)
                .matching(&key.press(), key.command_keysym())
                .filter(|command| command.enabled && !key.repeat)
                .map(|command| command.action);
            return action.is_some_and(|action| self.command(desk, window, action));
        };
        // A held Enter opens once, however long it is held.
        if key.repeat && !pressed.repeats_while_held() {
            return false;
        }
        let (press, symbol) =
            seeddesk_app_file_browser::commands::press(pressed, typed.as_deref(), key.modifiers);
        let copying = self
            .app
            .command_table()
            .matching(&press, symbol)
            .is_some_and(|command| matches!(command.action, 100 | 101));
        let cleanup = copying.then(ContentRetirement::acquire).flatten();
        self.app.set_listing_copy_cleanup(cleanup);
        let (handled, clipboard) = match self.app.answering_mut() {
            Some(answering) => {
                answering.key(desk, self.window, pressed, key.modifiers, typed.as_deref())
            }
            None => self
                .app
                .window_key(pressed, key.modifiers, typed.as_deref()),
        };
        let cleanup = self.app.take_unused_listing_copy_cleanup();
        self.capture_listing_copy(desk);
        if let Some(clipboard) = clipboard {
            self.queue_clipboard(clipboard, cleanup);
        }
        self.capture_menu_clipboard();
        self.flush_requests_from_input(desk, true);
        // Settle clipboard now while this key's Wayland serial is current.
        self.settle_clipboard(desk);
        handled
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        match &event.kind {
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.next_button = self
                    .next_button
                    .checked_add(1)
                    .expect("pointer generation exhausted");
                self.held_button = Some(self.next_button);
                self.preparing_drag = None;
                self.file_lists.forget(file_lists::Kind::Drag);
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.held_button = None;
                self.preparing_drag = None;
                self.file_lists.forget(file_lists::Kind::Drag);
            }
            _ => {}
        }
        let hovering = matches!(
            event.kind,
            PointerEventKind::Enter { .. }
                | PointerEventKind::Motion { .. }
                | PointerEventKind::Leave { .. }
        );
        if hovering {
            let (x, y) = event.position;
            let left = matches!(event.kind, PointerEventKind::Leave { .. });
            let repaint = match &mut self.app {
                Browser::Answering(answering) => answering.hover(event),
                Browser::Own(app) if left => app.leave_pointer(),
                Browser::Own(app) => app.move_pointer(x, y),
            };
            if !left {
                // Walking away from a row that is being held is what turns
                // holding it into carrying it somewhere else.
                self.begin_drag(desk);
            }
            if matches!(repaint, Damage::Area(_)) {
                // Only what is lit under the pointer changed, which a screen
                // reader is not told about.
                desk.damage_look(self.window, repaint);
            } else {
                desk.damage(self.window, repaint);
            }
            return false;
        }
        if let Some(answering) = self.app.answering_mut() {
            let changed = answering.pointer(desk, self.window, event);
            if matches!(event.kind, PointerEventKind::Release { .. }) {
                // What a release opens is vouched for by the press it ends.
                self.capture_listing_copy(desk);
                self.capture_menu_clipboard();
                self.flush_requests_from_input(desk, true);
                self.settle_clipboard(desk);
            }
            return changed;
        }
        let (x, y) = event.position;
        match &event.kind {
            PointerEventKind::Press { button, .. } => match pointer_button(*button) {
                Some(PointerButton::Primary) => {
                    self.app.pointer_moved(x, y) | self.app.press_with_modifiers(desk.modifiers())
                }
                Some(PointerButton::Secondary) => {
                    self.app.pointer_moved(x, y) | self.app.secondary_press()
                }
                Some(PointerButton::Middle) => {
                    self.app.pointer_moved(x, y) | self.app.middle_press()
                }
                Some(side @ (PointerButton::Back | PointerButton::Forward)) => {
                    self.app.pointer_moved(x, y)
                        | self.app.history_button(side == PointerButton::Forward)
                }
                None => false,
            },
            PointerEventKind::Release { button, time, .. } if *button == BTN_LEFT => {
                let changed = self.app.pointer_moved(x, y) | self.app.release(*time);
                self.capture_listing_copy(desk);
                self.capture_menu_clipboard();
                // What a release opens is vouched for by the press it ends.
                self.flush_requests_from_input(desk, true);
                self.settle_clipboard(desk);
                changed
            }
            PointerEventKind::Axis { .. } if self.app.sidebar_split.is_held() => false,
            PointerEventKind::Axis { vertical, .. } => self
                .app
                .scroll_wheel(seeddesk_app_file_browser::scroll_view::Wheel::of(vertical)),
            _ => false,
        }
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        match &self.app {
            Browser::Own(app) => app.cursor(),
            Browser::Answering(answering) => answering.cursor(),
        }
    }

    /// Coming back to the window is when somebody expects it to be current:
    /// a file changed in a folder below this one, which nothing here follows,
    /// may have changed what Git says about the folder that leads to it.
    fn keyboard_focus(&mut self, desk: &mut Desk<Self>, _: WindowId, focused: bool) -> bool {
        if focused {
            if self.unfollowed() || (self.app.in_trash() && self.disk_shown()) {
                self.app.reload();
            }
            self.app.refresh_git();
            // A drive may have come or gone, and a pinned folder with it.
            self.app.refresh_pinned();
            self.flush_requests(desk);
        }
        true
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        [
            self.launches.wait(now),
            self.app.status_wait(now),
            self.spinner_wait(now),
            self.reading.wait(now),
            self.app
                .answering()
                .and_then(|answering| answering.place_source_wait(now)),
            self.file_manager
                .as_ref()
                .is_some_and(file_manager_host::Connection::report_waits)
                .then_some(Duration::ZERO),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        if let Some(connection) = &mut self.file_manager {
            connection.report_shown(desk, self.window);
        }
        self.dirty |= self.app.expire_status_controls(now) | self.app.poll_network_close();
        self.show_work_in_tray(desk);
        if let Some(answering) = self.app.answering_mut() {
            self.dirty |= answering.poll(desk, self.window);
        }
        self.settle_clipboard(desk);
        self.begin_drag(desk);
        if self.reading.settled(now) {
            self.read_again();
        }
        let wanted = desk.keyboard_focus() == Some(self.window) && self.unfollowed();
        if self.reading.refresh(wanted, now) {
            // It may have become possible to follow it since.
            self.follow_directory(now, true);
            self.app.reload();
        }
        if self.app.exit {
            self.refuse_drop();
            if self.app.request_file_close() {
                desk.close(self.window);
            } else {
                // A queued network close cannot consume a newer file result.
                self.app.exit = false;
            }
        }
        // What is about to be drawn is what the background threads are asked
        // about, so this happens before the frame rather than after
        // whichever event happened to change it.
        let moved = self.app.advance_marquee(now);
        if moved != Damage::Nothing {
            desk.note(self.window, FrameTrigger::Animation);
            // What is chosen is told once the box is let go of, not for every frame it is drawn.
            desk.damage_look(self.window, moved);
        }
        self.flush_requests(desk);
        self.follow_spinner(desk, now);
        if std::mem::take(&mut self.dirty) {
            desk.redraw(self.window);
        }
        seeddesk_app_file_browser::footage::hold_while(self.app.recording_waits());
    }

    fn pasted(&mut self, desk: &mut Desk<Self>, pasted: Result<Received, PasteFailure>) {
        self.finish_paste(desk, pasted);
    }

    /// Negotiate Wayland drag-over: return None outside targets so the compositor shows the refuse
    /// cursor, prefer Move (falling back to Copy), and never feed drag coordinates to the ordinary
    /// pointer handler (avoiding selection or nested drags).
    fn drag_over(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
        offered: &[String],
    ) -> Option<DropWish> {
        let question_stands = self
            .app
            .answering()
            .is_some_and(chooser_window::Answering::question_stands);
        let Some(format) = drag::FILE_LIST.choose(offered).filter(|_| !question_stands) else {
            // Only files can land here, so nothing shows where they would.
            self.dirty |= self.app.drag_left();
            return None;
        };
        self.dirty |= self.app.drag_moved(x, y);
        self.app.drop_target()?;
        // Files dropped on the Trash are moved to Trash; nothing is copied
        // there.
        let trash = self.app.drop_target().is_some_and(|target| target.trash());
        // Pinned folders stay where they are, so nothing is told to let go of
        // them as after a move.
        let pins = self.app.drop_target().is_some_and(|target| target.pins());
        Some(DropWish {
            format: format.to_owned(),
            actions: if trash {
                DndAction::Move
            } else {
                DndAction::Move | DndAction::Copy
            },
            preferred: if pins {
                DndAction::Copy
            } else {
                DndAction::Move
            },
        })
    }

    /// Follow the compositor-negotiated Wayland DnD action, which can change while the pointer
    /// moves rather than matching this window's own preference.
    fn drag_action(&mut self, _: &mut Desk<Self>, _: WindowId, action: DndAction) -> bool {
        self.app.drag_action(drop_action(action))
    }

    fn drag_left(&mut self, _: &mut Desk<Self>, _: WindowId) -> bool {
        self.app.drag_left()
    }

    /// Request the dropped payload on release; the target is captured beforehand because async
    /// transfer takes long enough for the drag to leave before paths arrive.
    fn drop_here(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        _: f64,
        _: f64,
        _: &[String],
        action: DndAction,
    ) -> DropTaking {
        self.dirty |= self.app.drag_action(drop_action(action));
        if !self.app.drop_began() {
            // Nothing was standing under the pointer to take them, so the
            // window it came from is let go of rather than left waiting.
            return DropTaking::Refused;
        }
        DropTaking::Read(drag::FILE_LIST_CONTENT)
    }

    fn receive_drop_with_completion(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        action: DndAction,
        dropped: Result<Received, PasteFailure>,
        completion: shell::DropCompletion,
    ) {
        if window != self.window || self.dropped_completion.is_some() || self.drop_reading.is_some()
        {
            owned_work::retire(dropped);
            return;
        }
        if !completion.is_pending() || (action != DndAction::Copy && action != DndAction::Move) {
            self.app.abandon_drop();
            owned_work::retire(dropped);
            return;
        }
        // What this drop does was kept when it began; the agreement of any
        // newer drag standing over the window is that drag's own.
        self.finish_drop(desk, dropped, completion);
    }

    fn paint_drag_icon(&mut self, frame: &mut Frame<'_>) {
        if let Some(drag) = &self.carried {
            paint::drag_icon(&mut frame.canvas(), &self.app, drag.get());
        }
    }

    fn drag_ended(&mut self, _: &mut Desk<Self>, _: DragEnd) {
        drop(self.carried.take());
        self.app.drag_ended();
    }

    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        self.refuse_drop();
        if let Some(answering) = self.app.answering_mut() {
            answering.chooser.retire_choice_authority();
        }
        if !self.app.request_file_close() || !self.app.request_network_close() {
            self.dirty = true;
            self.flush_requests(desk);
            desk.redraw(window);
            return;
        }
        match self.app.answering_mut() {
            // Closing the window is answering nothing, which the program
            // waiting on the question is told about on the way out.
            Some(answering) => answering.dismiss(desk, window),
            None => desk.close(window),
        }
    }

    fn closing(&mut self, _: &mut Desk<Self>) {
        self.measures.close();
        self.pictures.close();
        self.refuse_drop();
        if let Some(mut connection) = self.file_manager.take() {
            connection.close();
        }
        if let Some(answering) = self.app.answering_mut() {
            answering.closing();
        }
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        match &self.app {
            Browser::Own(app) => inspect::payload(app, x, y),
            Browser::Answering(answering) => answering.inspect(x, y),
        }
    }

    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        match &self.app {
            Browser::Own(app) => inspect::inventory(app, max_nodes),
            Browser::Answering(answering) => answering.inventory(max_nodes),
        }
    }
}

/// Read the pinned folders again whenever their document changes. Asking to
/// follow it answers once as well, which closes the gap since it was read.
fn follow_pinned(
    handle: &LoopHandle<'static, Shell<Explorer>>,
    document: &Path,
) -> std::io::Result<watch::AsyncWatcher> {
    let watcher = watch::AsyncWatcher::new()?;
    watcher.on_loop(handle, |_, shell: &mut Shell<Explorer>| {
        shell.app.app.refresh_pinned();
        shell.app.flush_requests(&mut shell.desk);
    })?;
    watcher.file(0, document);
    Ok(watcher)
}

/// Treat anything other than an explicit Move—including an empty negotiated action—as Copy so files
/// are never removed from a source that did not agree to a move.
fn drop_action(action: DndAction) -> DropAction {
    if action.contains(DndAction::Move) {
        DropAction::Move
    } else {
        DropAction::Copy
    }
}

#[cfg(test)]
mod tests {
    include!("style_gallery.rs");
    use super::{
        drag, pointer_button, PointerButton, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
    };

    #[test]
    fn a_paste_into_the_list_takes_the_form_that_says_whether_to_move() {
        let offered = vec![
            "text/plain;charset=utf-8".to_owned(),
            "text/uri-list".to_owned(),
            "x-special/gnome-copied-files".to_owned(),
        ];
        assert_eq!(
            drag::PASTED_FILES.choose(&offered),
            Some("x-special/gnome-copied-files")
        );
        assert_eq!(
            drag::PASTED_FILES.choose(&offered[..2]),
            Some("text/uri-list"),
            "a list without the copy-or-cut word is still a list of files"
        );
        assert_eq!(
            drag::PASTED_FILES.choose(&[
                "text/plain;charset=utf-8".to_owned(),
                "UTF8_STRING".to_owned()
            ]),
            None,
            "text is never pasted into the list as files"
        );
    }

    #[test]
    fn switching_devices_keeps_the_scrolled_sidebar_still_while_space_is_read() {
        use seeddesk_app_file_browser::devices::Space;
        use seeddesk_app_file_browser::layout;
        use seeddesk_app_file_browser::removable_devices_protocol::VolumeState;
        use seeddesk_app_file_browser::shell::{self, test::TestWindow};
        use std::sync::mpsc;

        let scratch =
            seeddesk_app_file_browser::test_support::Directory::new("sidebar-device-scroll");
        let mounts: Vec<_> = (0..10)
            .map(|index| {
                let path = scratch.join(format!("volume-{index}"));
                std::fs::create_dir(&path).unwrap();
                (format!("Volume {index}"), path)
            })
            .collect();
        let volumes: Vec<_> = mounts
            .iter()
            .map(|(title, path)| (title.as_str(), VolumeState::Mounted, Some(path.as_path())))
            .collect();
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(super::TITLE, 720, 480),
            |desk, id| {
                super::Explorer::fixture_open(desk, id, scratch.path.clone(), scratch.path.clone())
                    .unwrap()
            },
        );
        let (commands, requests) = mpsc::channel();
        // Hold checks until the click's pending state has been observed,
        // keeping the actual router connected throughout the fixture.
        let _original_commands =
            window.with(|explorer, _| std::mem::replace(&mut explorer.commands, commands));
        let measure = |window: &mut TestWindow<super::Explorer>| {
            window.with(|explorer, desk| {
                let path = explorer.app.directory.clone();
                explorer.app.space_read(Some(Space {
                    mount: path.display().to_string(),
                    path,
                    total: 1000,
                    available: 750,
                }));
                desk.redraw_all();
            });
        };
        window.with(|explorer, desk| {
            explorer.app.removable_read(Ok(
                seeddesk_app_file_browser::test_support::device_service_reply(&volumes),
            ));
            desk.redraw_all();
        });
        measure(&mut window);
        let sidebar = layout::compute(&window.app().app).sidebar;
        window.hover(sidebar.content).wheel(100, false);
        let before = layout::compute(&window.app().app).sidebar;
        assert!(!before.bar.track.is_empty());
        assert!(window.app().app.sidebar_scroll.offset() > 0);
        let last = before.volumes.last().unwrap().area;
        assert!(last.bottom() <= before.content.bottom());

        let assert_still = |window: &TestWindow<super::Explorer>| {
            let current = layout::compute(&window.app().app).sidebar;
            assert_eq!(
                current.content, before.content,
                "the viewport changed height"
            );
            assert_eq!(current.volumes, before.volumes, "the device rows jumped");
            assert_eq!(current.bar, before.bar, "the scrollbar jumped");
        };
        for index in [8, 9, 8] {
            let row = before.volumes[index].area;
            assert_eq!(row.intersect(before.content), row);
            let leaving = window.app().app.directory.clone();
            let destination = mounts[index].1.as_path();
            window.click(f64::from(row.x + 10), f64::from(row.centre_y()));
            assert_eq!(window.app().app.directory, leaving, "the check is held");
            assert_still(&window);
            let mut checks: Vec<_> = requests
                .try_iter()
                .filter(|request| matches!(request, super::Request::InspectNavigation { .. }))
                .collect();
            assert_eq!(checks.len(), 1, "the click starts one navigation check");
            let check = checks.pop().unwrap();
            let identity = match &check {
                super::Request::InspectNavigation { request, path } => {
                    assert_eq!(path, destination);
                    *request
                }
                _ => unreachable!(),
            };
            let Ok(answer) = super::worker::check_answer(check) else {
                panic!("the navigation inspection is a check");
            };
            let events = vec![answer];
            assert!(
                matches!(events.as_slice(), [super::Event::NavigationInspected { request, path, directory: Ok(true) }]
                    if *request == identity && path == destination),
                "the real worker answers the clicked directory and exact request"
            );
            window.with(|explorer, desk| {
                for event in events {
                    explorer.worker_event(desk, event);
                }
            });
            assert_eq!(window.app().app.directory, destination);
            assert!(
                window.app().app.space.is_none(),
                "the new reading is pending"
            );
            assert_still(&window);
            measure(&mut window);
            assert_still(&window);
        }
        // An unavailable reading must not change the scroll geometry either.
        window.with(|explorer, desk| {
            explorer.app.space_read(None);
            desk.redraw_all();
        });
        assert_still(&window);
    }

    #[test]
    fn continuous_axis_packets_scroll_only_the_file_list_destination() {
        use seeddesk_app_file_browser::layout;
        use seeddesk_app_file_browser::removable_devices_protocol::VolumeState;
        use seeddesk_app_file_browser::scroll_view::Wheel;
        use seeddesk_app_file_browser::shell::{self, test::TestWindow};
        let scratch =
            seeddesk_app_file_browser::test_support::Directory::new("continuous-file-scroll");
        for index in 0..100 {
            seeddesk_atomic_file::write(scratch.join(format!("file-{index:03}.txt")), "x").unwrap();
        }
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(super::TITLE, 720, 480),
            |desk, id| {
                super::Explorer::fixture_open(desk, id, scratch.path.clone(), scratch.path.clone())
                    .unwrap()
            },
        );
        let mounts: Vec<_> = (0..10)
            .map(|index| {
                (
                    format!("Volume {index}"),
                    scratch.join(format!("volume-{index}")),
                )
            })
            .collect();
        let volumes: Vec<_> = mounts
            .iter()
            .map(|(title, path)| (title.as_str(), VolumeState::Mounted, Some(path.as_path())))
            .collect();
        window.with(|explorer, desk| {
            explorer.app.removable_read(Ok(
                seeddesk_app_file_browser::test_support::device_service_reply(&volumes),
            ));
            desk.redraw_all();
        });
        let extent = layout::sidebar_extent(&window.app().app);
        assert!(extent.scrolls());
        let sidebar_area = layout::compute(&window.app().app).sidebar.content;
        window.hover(sidebar_area).swipe(15.5, false);
        let mut sidebar = window.app().app.sidebar_scroll;
        assert!(sidebar.offset() > 0);
        let mut continued = sidebar;
        assert!(continued.wheel(Wheel::pixels(0.5), 1, 1.0, extent));
        assert_eq!(
            continued.offset(),
            sidebar.offset() + 1,
            "the gesture retains its fraction"
        );
        // Changing destinations retires that gesture's accumulator and
        // derived extent, while keeping its offset and pointer hold.
        sidebar.reset_wheel();
        let row = layout::compute(&window.app().app).list.rows[0].0;
        window.hover(row);
        let height = window.app().app.view.row_height();
        for _ in 0..((height / 15) + 2) {
            window.swipe(15.0, false);
        }
        assert!(window.app().app.scroll.offset() > 0);
        assert_eq!(window.app().app.sidebar_scroll, sidebar);
        let before = window.app().app.scroll.offset();
        window.wheel(1, false);
        assert!(
            window.app().app.scroll.offset() > before,
            "real wheel notches still work"
        );
        assert_eq!(window.app().app.sidebar_scroll, sidebar);
    }

    #[test]
    fn a_hover_repaints_two_rows_and_leaves_the_window_a_whole_repaint_would() {
        use seeddesk_app_file_browser::frames::Damage;
        use seeddesk_app_file_browser::geom::Rect;
        use seeddesk_app_file_browser::layout;
        use seeddesk_app_file_browser::shell::{self, test::TestWindow};

        let scratch =
            seeddesk_app_file_browser::test_support::Directory::new("file-explorer-hover");
        for name in ["alpha.txt", "beta.txt", "gamma.txt", "delta.txt"] {
            seeddesk_atomic_file::write(scratch.join(name), "x").expect("a file");
        }
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(super::TITLE, 720, 480),
            |desk, window| {
                super::Explorer::fixture_open(
                    desk,
                    window,
                    scratch.path.clone(),
                    scratch.path.clone(),
                )
                .expect("File Explorer's window opens on a scratch directory")
            },
        );
        window.set_scale(2);
        let rows: Vec<Rect> = layout::compute(&window.app().app)
            .list
            .rows
            .iter()
            .map(|(row, _)| *row)
            .collect();
        assert!(rows.len() >= 4, "every file has a row");
        let covers = |outer: Rect, inner: Rect| inner.intersect(outer) == inner;

        window.hover(rows[1]);
        window.hover(rows[2]);
        let Damage::Area(repainted) = window.repainted() else {
            panic!(
                "a hover repaints part of the window, not {:?}",
                window.repainted()
            );
        };
        assert!(covers(repainted, rows[1]) && covers(repainted, rows[2]));
        assert!(!covers(repainted, rows[0]) && !covers(repainted, rows[3]));

        let shown = window.frame();
        assert!(
            shown == window.repaint(),
            "the rows repainted fit the window around them pixel for pixel"
        );
    }

    #[test]
    fn a_hover_is_painted_and_not_described_to_a_screen_reader_again() {
        use seeddesk_app_file_browser::frames::Damage;
        use seeddesk_app_file_browser::geom::Rect;
        use seeddesk_app_file_browser::shell::{self, test::TestWindow};
        use seeddesk_app_file_browser::{inspect, layout};

        let scratch =
            seeddesk_app_file_browser::test_support::Directory::new("file-explorer-hover-reader");
        for name in ["alpha.txt", "beta.txt", "gamma.txt", "delta.txt"] {
            seeddesk_atomic_file::write(scratch.join(name), "x").expect("a file");
        }
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(super::TITLE, 720, 480),
            |desk, window| {
                super::Explorer::fixture_open(
                    desk,
                    window,
                    scratch.path.clone(),
                    scratch.path.clone(),
                )
                .expect("File Explorer's window opens on a scratch directory")
            },
        );
        window.set_scale(2);
        window.screen_reader();
        let rows: Vec<Rect> = layout::compute(&window.app().app)
            .list
            .rows
            .iter()
            .map(|(row, _)| *row)
            .collect();
        assert!(rows.len() >= 4, "every file has a row");
        let told = |window: &TestWindow<super::Explorer>| {
            seeddesk_app_ui::inventory::semantic(|| {
                serde_json::to_value(inspect::inventory(&window.app().app, u32::MAX))
                    .expect("a description is plain data")
            })
        };

        window.hover(rows[1]);
        let described = window.described();
        let before = told(&window);
        window.hover(rows[2]);
        assert!(
            matches!(window.repainted(), Damage::Area(_)),
            "the row the pointer came to is painted"
        );
        assert_eq!(
            told(&window),
            before,
            "a description that names the lit row makes a hover a change \
             (Desk::damage), no longer a look (Desk::damage_look)"
        );
        assert_eq!(
            window.described(),
            described,
            "a hover says nothing new and is not described again"
        );

        window.click_in(rows[2]);
        assert!(
            window.described() > described,
            "a chosen row is told to the reader"
        );
        assert_ne!(told(&window), before);
    }

    #[test]
    fn german_file_explorer_headless_menu_and_inline_rename_preserve_opaque_names() {
        use seeddesk_app_file_browser::regional::{self, Language, Preferences};
        use seeddesk_app_file_browser::shell::{self, test::TestWindow, Application};
        use seeddesk_app_file_browser::{app::ContextMenuAction, layout};
        let scratch =
            seeddesk_app_file_browser::test_support::Directory::new("german-explorer-window");
        let filename = "Rename {name} Größe.txt";
        let contents = b"Cancel {count}\nRename\n";
        seeddesk_atomic_file::write(scratch.join(filename), contents).unwrap();
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(super::TITLE, 720, 480),
            |desk, window| {
                super::Explorer::fixture_open(
                    desk,
                    window,
                    scratch.path.clone(),
                    scratch.path.clone(),
                )
                .unwrap()
            },
        );
        let preferences = Preferences {
            language: Language::German,
            ..Preferences::default()
        };
        let identity = regional::with_preferences(&preferences, || {
            window.with(|explorer, desk| {
                explorer.appearance_changed(desk, true);
                desk.redraw_all();
            });
            assert_eq!(window.title(), "Dateimanager");
            let row = layout::compute(&window.app().app).list.rows[0].0;
            window
                .hover(row)
                .press(super::BTN_RIGHT)
                .release(super::BTN_RIGHT);
            let placed = layout::compute(&window.app().app);
            let menu = placed.context_menu.as_ref().unwrap();
            assert_eq!(
                menu.placed.panel.intersect(placed.window),
                menu.placed.panel
            );
            let (area, _, label) = menu
                .choices()
                .into_iter()
                .find(|(_, action, _)| *action == ContextMenuAction::Rename)
                .unwrap();
            assert_eq!(label, "Umbenennen");
            window.click_in(area);
            let dialog = window.app().app.dialog.as_ref().unwrap();
            assert_eq!(dialog.title, "Umbenennen");
            assert_eq!(dialog.field.as_ref().unwrap().text(), filename);
            let identity = dialog.identity();
            window.type_text("Cancel {name} neuer Name");
            assert!(window.frame() == window.repaint());
            identity
        });
        let german_frame = window.frame();
        window.with(|explorer, desk| {
            explorer.appearance_changed(desk, true);
            desk.redraw_all();
        });
        assert_eq!(window.title(), "File Explorer");
        let dialog = window.app().app.dialog.as_ref().unwrap();
        assert_eq!(dialog.identity(), identity);
        assert_eq!(dialog.title, "Rename");
        assert_eq!(
            dialog.field.as_ref().unwrap().text(),
            "Cancel {name} neuer Name.txt"
        );
        assert!(german_frame != window.frame());
        assert!(window.frame() == window.repaint());
        assert_eq!(std::fs::read(scratch.join(filename)).unwrap(), contents);
    }

    #[test]
    fn copy_path_puts_the_entrys_absolute_path_on_the_clipboard() {
        use seeddesk_app_file_browser::shell::{self, test::TestWindow};
        use seeddesk_app_file_browser::{app::ContextMenuAction, layout};
        let scratch = seeddesk_app_file_browser::test_support::Directory::new("explorer-copy-path");
        seeddesk_atomic_file::write(scratch.join("notes.txt"), "hello").unwrap();
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(super::TITLE, 720, 480),
            |desk, window| {
                super::Explorer::fixture_open(
                    desk,
                    window,
                    scratch.path.clone(),
                    scratch.path.clone(),
                )
                .unwrap()
            },
        );
        let row = layout::compute(&window.app().app).list.rows[0].0;
        window
            .hover(row)
            .press(super::BTN_RIGHT)
            .release(super::BTN_RIGHT);
        let placed = layout::compute(&window.app().app);
        let (area, ..) = placed
            .context_menu
            .as_ref()
            .unwrap()
            .choices()
            .into_iter()
            .find(|(_, action, _)| *action == ContextMenuAction::CopyPath)
            .unwrap();
        window.click_in(area);
        let expected = scratch.join("notes.txt");
        assert!(expected.is_absolute());
        assert_eq!(window.copied_text().as_deref(), expected.to_str());
    }

    #[test]
    fn the_primary_secondary_and_middle_pointer_buttons_keep_their_distinct_meanings() {
        assert_eq!(pointer_button(BTN_LEFT), Some(PointerButton::Primary));
        assert_eq!(pointer_button(BTN_RIGHT), Some(PointerButton::Secondary));
        assert_eq!(pointer_button(BTN_MIDDLE), Some(PointerButton::Middle));
        assert_eq!(pointer_button(BTN_SIDE), Some(PointerButton::Back));
        assert_eq!(pointer_button(BTN_EXTRA), Some(PointerButton::Forward));
        assert_eq!(pointer_button(BTN_EXTRA + 1), None);
    }

    #[test]
    fn f4_opens_a_terminal_in_the_open_folder_once_and_not_behind_a_question() {
        use seeddesk_app_file_browser::shell::{self, test::TestWindow, Keysym};
        let scratch = seeddesk_app_file_browser::test_support::Directory::new("explorer-f4");
        scratch.write("notes.txt", "hello");
        let mut window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(super::TITLE, 720, 480),
            |desk, window| {
                super::Explorer::fixture_open(
                    desk,
                    window,
                    scratch.path.clone(),
                    scratch.path.clone(),
                )
                .unwrap()
            },
        );
        let (commands, requests) = std::sync::mpsc::channel();
        let _worker =
            window.with(|explorer, _| std::mem::replace(&mut explorer.commands, commands));
        let terminals = || {
            requests
                .try_iter()
                .filter(|request| {
                    matches!(request, super::Request::OpenSeedTerm { directory }
                        if *directory == scratch.path)
                })
                .count()
        };
        window.press_key(seeddesk_app_file_browser::keys::Key::F2);
        assert!(window.app().app.renaming());
        window.key(Keysym::F4);
        assert_eq!(terminals(), 0, "a name is being typed");
        window.key(Keysym::Escape);
        window.key(Keysym::F4);
        assert_eq!(terminals(), 1);
    }

    #[test]
    fn preferences_hold_for_both_windows_and_a_saved_window_keeps_its_own_view() {
        use seeddesk_app_file_browser::{files, preferences, views::View};
        let scratch = seeddesk_app_file_browser::test_support::Directory::new("explorer-prefs");
        let file = scratch.join("preferences.json");
        let open = || {
            super::browser(
                super::text::Text::new().unwrap(),
                scratch.path.clone(),
                scratch.path.clone(),
                &super::Kept {
                    preferences: Some(preferences::Memory::at(&file)),
                    ..super::Kept::default()
                },
            )
        };
        let memory = preferences::Memory::at(&file);
        let mut first = super::browser(
            super::text::Text::new().unwrap(),
            scratch.path.clone(),
            scratch.path.clone(),
            &super::Kept {
                preferences: Some(memory.clone()),
                ..super::Kept::default()
            },
        );
        first.set_view(View::Preview);
        first.sort_by(files::Column::Modified);
        memory.finish_for_test();
        let chooser = super::chooser_window::panel_for_test(
            &scratch.path,
            &super::Kept {
                preferences: Some(preferences::Memory::at(&file)),
                ..super::Kept::default()
            },
        );
        let mut next = open();
        for app in [&chooser.browser, &next] {
            assert_eq!(app.view, View::Preview);
            assert_eq!(app.sort, files::Sort::new(files::Column::Modified, false));
        }
        let before = std::fs::read(&file).unwrap();
        let saved = serde_json::json!({"v": 1, "tabs": [], "front": 0, "view": "grid"});
        assert!(super::startup_state::restore(&mut next, &saved));
        assert_eq!(next.view, View::Grid, "the saved window's view wins");
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(open().view, View::Preview, "and is not kept for others");
    }

    #[test]
    fn a_file_opens_its_folder_with_that_file_chosen_and_special_files_are_refused() {
        use super::Start;
        let scratch = seeddesk_app_file_browser::test_support::Directory::new("start-at-file");
        for name in ["a.txt", "notes.txt", ".profile"] {
            scratch.write(name, "hello");
        }
        assert_eq!(
            Start::at(&scratch.path).unwrap(),
            Start::folder(scratch.path.clone())
        );
        for name in ["notes.txt", ".profile"] {
            let start = Start::at(&scratch.join(name)).unwrap();
            assert_eq!(start.folder, scratch.path);
            let mut app = super::browser(
                super::text::Text::new().unwrap(),
                scratch.path.clone(),
                start.folder,
                &super::Kept::default(),
            );
            app.choose_when_listed(start.file.as_deref().unwrap());
            super::finish_fixture_listing(&mut app);
            let chosen: Vec<_> = app.selections().map(|entry| entry.name.clone()).collect();
            assert_eq!(chosen, [name]);
        }
        let _socket = std::os::unix::net::UnixListener::bind(scratch.join("socket")).unwrap();
        for refused in [
            scratch.join("socket"),
            scratch.join("missing"),
            "/dev/null".into(),
        ] {
            assert_eq!(
                Start::at(&refused).unwrap_err().kind(),
                std::io::ErrorKind::NotADirectory,
                "{}",
                refused.display()
            );
        }
        assert_eq!(
            Start::at(std::path::Path::new("/run/seeddesk-filesystems/x")).unwrap(),
            Start::folder("/run/seeddesk-filesystems/x".into()),
            "a remote place is looked at once the window is up"
        );
    }

    #[test]
    fn file_explorer_remembers_where_its_divider_was_left() {
        use seeddesk_app_file_browser::layout;
        let scratch =
            seeddesk_app_file_browser::test_support::Directory::new("file-explorer-divider");
        let memory = super::split_pane::Memory::at(scratch.join("panes.json"));
        let open = || {
            super::browser(
                super::text::Text::new().expect("the font"),
                scratch.path.clone(),
                scratch.path.clone(),
                &super::Kept {
                    sidebar: Some(memory.clone()),
                    ..super::Kept::default()
                },
            )
        };
        let mut first = open();
        let placed = layout::compute(&first).sidebar.area.width;
        let grip = layout::compute(&first).split.grip;
        let (x, y) = (f64::from(grip.centre_x()), f64::from(grip.centre_y()));
        first.pointer_moved(x, y);
        assert!(first.press());
        first.pointer_moved(x + 50.0, y);
        assert!(first.release(1));
        assert_eq!(layout::compute(&first).sidebar.area.width, placed + 50);

        let mut second = open();
        assert_eq!(
            layout::compute(&second).sidebar.area.width,
            placed + 50,
            "the next window opens where it was left"
        );
        let x = f64::from(layout::compute(&second).split.grip.centre_x());
        for time in [5_000, 5_100] {
            second.pointer_moved(x, y);
            second.press();
            second.release(time);
        }
        assert_eq!(layout::compute(&second).sidebar.area.width, placed);
        assert_eq!(
            layout::compute(&open()).sidebar.area.width,
            placed,
            "put back for the next window too"
        );
    }
}

#[cfg(test)]
seeddesk_app_file_browser::app_about_test!("icon.png");
fn completion_notice(event: &worker::Event, focused: bool) -> Option<notifications::Notification> {
    let worker::Event::Done(outcome) = event else {
        return None;
    };
    (!focused).then(|| {
        notifications::Notification::new(
            if outcome.failed {
                ui::text("File operation failed")
            } else {
                ui::text("File operation finished")
            },
            outcome.display_message(),
        )
    })
}

#[cfg(test)]
mod notification_tests {
    use super::*;
    #[test]
    fn only_an_unfocused_completion_needs_a_desktop_notice() {
        use seeddesk_app_file_browser::app::Outcome;
        let progress = worker::Event::Progress { percent: 99 };
        assert!(completion_notice(&progress, false).is_none());
        let done = worker::Event::Done(Outcome {
            message: "Copied 2 files.".into(),
            ..Outcome::default()
        });
        assert!(completion_notice(&done, true).is_none());
        let notice = completion_notice(&done, false).unwrap();
        assert_eq!(notice.body, "Copied 2 files.");
        let failed = worker::Event::Done(Outcome {
            message: "The destination is full.".into(),
            failed: true,
            ..Outcome::default()
        });
        assert_eq!(
            completion_notice(&failed, false).unwrap().summary,
            "File operation failed"
        );
    }
}
