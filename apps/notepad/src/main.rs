//! In-memory `--owner` and `--diff-stdin` launches never restore tabs or touch ordinary persistent
//! Notepad state.
//! Logic lives in compositor-free modules (`app`, `view`, `store`, `inspect`); one shared clipboard
//! serves both fields and document.

#![forbid(unsafe_code)]

mod activation;
mod app;
mod authoring;
mod chooser;
mod commands;
#[cfg(test)]
mod composition_tests;
mod content_colours;
mod context;
mod css;
mod dialog;
mod diff;
mod disk;
mod document;
#[cfg(test)]
mod editing_tests;
mod editor;
mod field;
mod font;
mod grammar;
mod highlight;
mod image_diff;
mod image_gpu;
mod inspect;
#[cfg(test)]
mod localization_tests;
mod markdown;
mod measured;
mod messages;
mod owner;
mod paint_layout;
#[cfg(test)]
mod performance;
mod persistence;
mod pictures;
mod printing;
mod reel;
mod remote;
mod representation;
mod saves;
mod spelling;
mod spelling_panel;
mod startup_state;
mod store;
#[cfg(test)]
pub(crate) mod test_support;
mod tools;
mod view;
mod wake;
mod wrap;

use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::frames::Damage;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_ui::clipboard::{PasteFailure, Received, Want, MAX_FILE_LIST_BYTES};
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_app_widgets::keys::Key as NamedKey;
use seeddesk_app_widgets::split_pane;
use seeddesk_app_window::shell::calloop::{generic::Generic, Interest, Mode, PostAction};
use seeddesk_app_window::shell::{
    self, Application, CursorShape, Desk, DndAction, DropTaking, DropWish, Frame, FrameTrigger,
    Key, Launches, Modifiers, PointerEvent, PointerEventKind, Shell, WindowId, BTN_LEFT,
    BTN_MIDDLE, BTN_RIGHT,
};

use crate::app::{App, Effect, FieldHost, PasteDestination};
use crate::font::Fonts;
use crate::measured::Measured;
use crate::store::Store;
use crate::view::Layout;

/// The window label, which matches the catalog title.
const TITLE: &str = "Notepad";

/// The size asked for at startup, which is what `seeddesk-app.toml` requests.
const INITIAL_WIDTH: i32 = 960;
const INITIAL_HEIGHT: i32 = 680;
/// Below this a tab strip and a line of text stop being usable together.
const MINIMUM_WIDTH: u32 = 420;
const MINIMUM_HEIGHT: u32 = 300;

/// What a drop on the window opens: the standard list of files Wayland file
/// managers offer during a drag. Plain text has a separate, fenced edit recipient.
const DROPPED_FILES: Want = Want::new(
    &[seeddesk_app_ui::file_exchange::URI_LIST],
    MAX_FILE_LIST_BYTES,
);

/// How often finite work without a completion notification is checked.
const TICK: Duration = Duration::from_millis(250);

/// How far past its box a control may draw, in logical pixels.
const LOOK_EDGE: i32 = 4;

fn paste_trouble(failure: PasteFailure) -> crate::messages::Notice {
    match failure {
        PasteFailure::TooLong => {
            crate::messages::notice("That transfer is larger than Notepad can take in.", &[])
        }
        PasteFailure::Unsuitable => {
            crate::messages::notice("The transfer does not contain valid text.", &[])
        }
        PasteFailure::Unreadable => {
            crate::messages::notice("The transferred data could not be read.", &[])
        }
    }
}

fn main() {
    shell::finish("notepad", start());
}

fn start() -> Result<(), Box<dyn std::error::Error>> {
    let mut owner = None;
    let mut comparison = false;
    let mut pictures = None;
    let mut socket = None;
    let mut activation = None;
    let mut arguments = Vec::new();
    for argument in std::env::args_os().skip(1) {
        if let Some(name) = argument
            .to_str()
            .and_then(|arg| arg.strip_prefix("--owner="))
        {
            if owner.replace(name.to_owned()).is_some() {
                return Err("Notepad received more than one owner.".into());
            }
        } else if argument == "--diff-stdin" {
            if comparison {
                return Err("Notepad received more than one comparison option.".into());
            }
            comparison = true;
        } else {
            arguments.push(argument);
        }
    }
    let startup = shell::Arguments::new("notepad")
        .path()
        .command()
        .start_with(arguments);
    if let Some(command) = startup.command {
        for argument in command {
            let argument = argument
                .to_str()
                .ok_or("Notepad received an invalid command.")?;
            if let Some(name) = argument.strip_prefix("--owner=") {
                if owner.replace(name.to_owned()).is_some() {
                    return Err("Notepad received more than one owner.".into());
                }
            } else if let Some(value) = argument.strip_prefix("--compare-images=") {
                if pictures.replace(pictures::paths(value)?).is_some() {
                    return Err("Notepad received more than one comparison.".into());
                }
            } else if let Some(path) = argument.strip_prefix("--diff-socket=") {
                if socket.replace(PathBuf::from(path)).is_some() {
                    return Err("Notepad received more than one comparison.".into());
                }
            } else if let Some(token) = argument.strip_prefix("--activation-token=") {
                activation = Some(token.to_owned());
            } else {
                return Err("Notepad received an unknown command.".into());
            }
        }
    }
    if pictures.is_some()
        && (comparison || socket.is_some() || owner.is_some() || startup.path.is_some())
    {
        return Err("A picture pair opens on its own.".into());
    }
    if (comparison || socket.is_some()) && startup.path.is_some() {
        return Err("Choose either a file or a captured comparison to open.".into());
    }
    if comparison && socket.is_some() {
        return Err("Notepad received more than one comparison.".into());
    }
    let comparison = if let Some(socket) = socket {
        let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        // Read whole, then parsed: a reader handed the socket itself would
        // ask it for one byte at a time.
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut stream, &mut bytes)?;
        Some(serde_json::from_slice::<app::snapshot::Item>(&bytes)?)
    } else if comparison {
        Some(serde_json::from_reader::<_, app::snapshot::Item>(
            std::io::stdin().lock(),
        )?)
    } else {
        None
    };
    let mut request = owner::Request {
        owner: owner.clone().unwrap_or_default(),
        path: startup.path.map(|path| path.into_os_string().into_vec()),
        comparison,
        activation: activation.or_else(|| std::env::var("XDG_ACTIVATION_TOKEN").ok()),
    };
    let owner = if owner.is_some() {
        match owner::start(&request)? {
            owner::Started::Forwarded => return Ok(()),
            owner::Started::Window(owner) => Some(owner),
        }
    } else {
        None
    };
    run(&mut request, owner, pictures)
}

fn initial_window(request: &owner::Request, owner: Option<&owner::Owner>) -> shell::Window {
    let window = shell::Window::new(crate::messages::text(TITLE), INITIAL_WIDTH, INITIAL_HEIGHT)
        .minimum(MINIMUM_WIDTH, MINIMUM_HEIGHT);
    if owner::is_mutator_changes(owner.map(owner::Owner::name), request.comparison.as_ref()) {
        window.maximized()
    } else {
        window
    }
}

fn run(
    request: &mut owner::Request,
    owner: Option<owner::Owner>,
    pictures: Option<[PathBuf; 2]>,
) -> Result<(), Box<dyn std::error::Error>> {
    let unkept = pictures.is_some() || owner.is_some() || request.comparison.is_some();
    let window = initial_window(request, owner.as_ref());
    // The store is read before the window exists; once it does, the store
    // lives on a worker of its own, which this run keeps until every window
    // is gone, so what a closing window asked for still reaches the disk.
    let workers = seeddesk_app_storage::owned_work::RunWorkers::default();
    let opened = app::Opened::read(if unkept {
        Store::unkept()
    } else {
        Store::open_default()?
    })?;
    let result = shell::run(
        seeddesk_app_ui::this_application!(),
        window,
        |desk, window| {
            let mut owner = owner;
            let mut app = App::start_opened(opened, Some(&workers))?;
            if let Some(watcher) = app.disk_watcher() {
                desk.handle()
                    .insert_source(
                        Generic::new(watcher, Interest::READ, Mode::Level),
                        |_, _, _| Ok(PostAction::Continue),
                    )
                    .map_err(|error| error.error)?;
            }
            if let Some(owner) = &mut owner {
                owner.on_loop(desk.handle())?;
            }
            // The store's worker rings when an outcome is ready, so a new
            // tab, a finished protection or a waiting close need no beat.
            let (bell, rung) = shell::calloop::ping::make_ping()?;
            desk.handle()
                .insert_source(rung, |(), (), shell: &mut Shell<Notepad>| {
                    shell.app.app.store_woke();
                })
                .map_err(|error| error.error)?;
            // Load saved comparison divider position from state dir on a worker so slow storage
            // never blocks window open.
            // If the user moves the divider before the read finishes, the new position is written
            // immediately and wins.
            if let Some(memory) = (!unkept)
                .then(|| split_pane::Memory::of_session(crate::store::DIRECTORY))
                .flatten()
            {
                app.compare_split = app.compare_split.clone().attached_to(&memory);
                let ring = bell.clone();
                let recall = memory.recall_later(move || ring.ping());
                app.split_recall = Some((memory, recall));
            }
            let ring = bell.clone();
            app.wake.install(move || ring.ping());
            app.store.set_wake(move || bell.ping());
            if let Some(owner) = &mut owner {
                owner.set_wake(app.wake.clone());
            }
            if let Some(paths) = pictures {
                app.open_pictures(
                    crate::messages::text("Image comparison").to_owned(),
                    String::new(),
                    image_diff::Source::Local(paths),
                )?;
            } else if let Some(comparison) = request.comparison.take() {
                app.open_item(comparison)?;
            } else if let Some(path) = &request.path {
                app.open_path(&owner::path(path.clone()));
            }
            if let Some(token) = &request.activation {
                desk.activate_with_token(window, token);
            }
            let mut fonts = Fonts::load()?;
            fonts.set_wake(app.wake.clone());
            let layout = view::layout(&mut app, &mut fonts);
            Ok(Notepad {
                app: Measured::new(app),
                fonts,
                layout,
                laid_for: None,
                window,
                logical: (INITIAL_WIDTH, INITIAL_HEIGHT),
                scale: 1,
                launches: Launches::default(),
                started: Vec::new(),
                pending_paste: Default::default(),
                activation: if unkept {
                    None
                } else {
                    Some(activation::Listener::start(desk.now()))
                },
                owner,
            })
        },
    );
    workers.finish();
    result
}

/// Events, pastes, and ticks signal changes by setting `App::redraw`; `Application::poll` is the
/// single place that converts it into a redraw and title update.
/// Event handlers therefore return `false` after updating `App`.
struct Notepad {
    app: Measured,
    activation: Option<activation::Listener>,
    owner: Option<owner::Owner>,
    fonts: Fonts,
    /// Where everything is, measured in the pixels the window draws: what
    /// painting, the pointer and **Point at...** all read.
    layout: Layout,
    /// The window and the appearance the layout was measured in.
    laid_for: Option<LaidFor>,
    window: WindowId,
    /// The window's size in logical pixels, as the compositor last named it,
    /// and how many buffer pixels make one of them.
    logical: (i32, i32),
    scale: i32,
    /// Further Notepads **Ctrl+N** asked for and web pages a **Ctrl**+click
    /// did, waiting for the launch token the press earned.
    launches: Launches<Launch>,
    /// The Notepads and the openers of web pages this one started, let go of
    /// once each has ended.
    started: Vec<Started>,
    pending_paste: seeddesk_app_ui::paste::PendingPaste<PasteDestination>,
}

/// What a layout is measured in that the app itself does not hold.
#[derive(PartialEq)]
struct LaidFor {
    logical: (i32, i32),
    scale: i32,
    appearance: seeddesk_ui::appearance::Snapshot,
}

struct Started {
    child: Child,
    watched: bool,
}

/// What a press asked to have opened, once the compositor vouches for it.
enum Launch {
    Window,
    Link(String),
}

impl Notepad {
    fn keep_child(&mut self, desk: &mut Desk<Self>, child: Child) {
        let pid = child.id();
        let watched = seeddesk_wait::Process::of_child(&child)
            .ok()
            .is_some_and(|process| {
                desk.handle()
                    .insert_source(
                        Generic::new(process, Interest::READ, Mode::Level),
                        move |_, _, shell: &mut Shell<Notepad>| {
                            shell.app.started.retain_mut(|started| {
                                started.child.id() != pid
                                    || matches!(started.child.try_wait(), Ok(None))
                            });
                            Ok(PostAction::Remove)
                        },
                    )
                    .is_ok()
            });
        self.started.push(Started { child, watched });
    }

    fn receive_dropped(&mut self, dropped: Result<Received, PasteFailure>) -> bool {
        let received = match dropped {
            Ok(received) => received,
            Err(failure) => {
                self.app.cancel_text_drop();
                self.app.report_trouble(paste_trouble(failure));
                return false;
            }
        };
        if received.format == seeddesk_app_ui::file_exchange::URI_LIST {
            self.app.cancel_text_drop();
            let paths = seeddesk_app_ui::file_exchange::paths_in_uri_list(&received.bytes);
            if paths.is_empty() {
                self.app.report_trouble(crate::messages::notice(
                    "The drop does not contain a local file Notepad can open.",
                    &[],
                ));
                return false;
            }
            self.app.open_paths(paths);
            true
        } else {
            match received.into_text() {
                Ok(text) => self.app.finish_text_drop(&text),
                Err(failure) => {
                    self.app.cancel_text_drop();
                    self.app.report_trouble(paste_trouble(failure));
                    false
                }
            }
        }
    }

    fn has_modal_overlay(&self) -> bool {
        self.app.print.active()
            || self.app.modal.is_some()
            || self.app.spelling_panel_open()
            || self.app.choosing()
            || self.app.context_menu.is_some()
    }

    fn visible_tab_tip(&self) -> Option<&seeddesk_app_widgets::tooltip::Tooltip> {
        (!self.has_modal_overlay()).then_some(self.layout.tab_tip.as_ref())?
    }

    /// The menu over the window, with where it stands.
    fn shown_menu(
        &self,
    ) -> Option<(
        &app::context_menu::ContextMenu,
        &seeddesk_app_widgets::menu::Placed,
    )> {
        self.app
            .context_menu
            .as_ref()
            .zip(self.layout.menu.as_ref())
    }

    /// What is kept of the rows of every text the window holds, and whether its tab is in front.
    fn each_row_cache(&self, act: impl Fn(&mut crate::editor::Cache, bool)) {
        for (index, tab) in self.app.tabs.iter().enumerate() {
            let front = index == self.app.active;
            act(&mut tab.editor_cache.borrow_mut(), front);
            if let Some(comparison) = &tab.comparison {
                act(&mut comparison.editor_cache.borrow_mut(), front);
            }
        }
    }

    /// Bring the layout up to date, which costs nothing while nothing reached the app since it
    /// was last measured.
    fn remeasure(&mut self) {
        let laid_for = LaidFor {
            logical: self.logical,
            scale: self.scale,
            appearance: seeddesk_ui::appearance::current(),
        };
        if !self.app.stale() && self.laid_for.as_ref() == Some(&laid_for) {
            return;
        }
        self.laid_for = Some(laid_for);
        let (width, height) = self.logical;
        let app = self.app.unmoved();
        app.resized(width * self.scale, height * self.scale, self.scale);
        let before = app.scrolled_to();
        self.layout = view::layout(app, &mut self.fonts);
        let mut settled = true;
        if app.prepare_composition(&self.layout) {
            self.layout = view::layout(app, &mut self.fonts);
            settled &= !app.prepare_composition(&self.layout);
        }
        app.keep_tab_scroll(&self.layout);
        app.set_viewport(self.layout.visible_rows(), self.layout.visible_columns());
        app.set_page_viewport(self.layout.text.height, self.layout.line_height);
        if app.settle_zoom() {
            self.layout = view::layout(app, &mut self.fonts);
            settled = false;
        }
        if let Some(picture) = app.picture_mut() {
            // Whether a picture is being worked on is itself something its commands show.
            let busy = picture.busy();
            picture.prepare(self.layout.editor, self.scale);
            settled &= picture.busy() == busy;
        }
        settled &= app.scrolled_to() == before;
        self.app.laid_out(settled);
    }

    /// The part of the window that looks different for the pointer having left or come to
    /// `controls`, in logical pixels.
    fn look_damage(&self, controls: &[view::Control]) -> Damage {
        let scale = self.scale.max(1);
        controls.iter().fold(Damage::Nothing, |damage, control| {
            damage.with(match view::hover_area(&self.layout, control) {
                None => Damage::Everything,
                Some(area) if area.is_empty() => Damage::Nothing,
                // The edges of a control are drawn softly over what is around it.
                Some(area) => {
                    let (x, y) = (area.x.div_euclid(scale), area.y.div_euclid(scale));
                    let right = (area.right() + scale - 1).div_euclid(scale);
                    let bottom = (area.bottom() + scale - 1).div_euclid(scale);
                    Damage::area(Rect::new(
                        x - LOOK_EDGE,
                        y - LOOK_EDGE,
                        right - x + 2 * LOOK_EDGE,
                        bottom - y + 2 * LOOK_EDGE,
                    ))
                }
            })
        })
    }

    /// Every command as the layout shows it, or as it is now while the layout is behind.
    fn command_table(&self) -> std::rc::Rc<seeddesk_app_documents::commands::Table<app::Command>> {
        if self.app.stale() {
            std::rc::Rc::new(self.app.command_table())
        } else {
            self.layout.commands.clone()
        }
    }

    fn settle_effects(&mut self, desk: &mut Desk<Self>) {
        for effect in std::mem::take(&mut self.app.unmoved().effects) {
            match effect {
                // The shared clipboard hands what was copied to whoever
                // pastes it a pipe's worth at a time, under the serial of the
                // press that asked.
                Effect::OfferClipboard(text) => {
                    let accepted = desk.clipboard().copy(text);
                    self.app.clipboard_answered(accepted, None);
                }
                Effect::CutClipboard { text, cut } => {
                    let accepted = desk.clipboard().copy(text);
                    self.app.clipboard_answered(accepted, Some(cut));
                }
                // A large paste, which reads the text of a copied picture
                // when there is no copied text. It arrives in a later turn,
                // whatever the window's fields do meanwhile.
                Effect::RequestPaste(destination) => {
                    self.pending_paste
                        .request(desk.clipboard(), Want::LARGE_TEXT, destination);
                }
                Effect::OpenWindow => self.launches.ask(
                    desk,
                    self.window,
                    Some(seeddesk_app_ui::this_application_id!()),
                    Launch::Window,
                ),
                // Which program opens a web page is the machine's choice, so
                // the token names none; the browser that redeems it is the
                // window that comes to the front.
                Effect::OpenLink(address) => {
                    self.launches
                        .ask(desk, self.window, None, Launch::Link(address));
                }
            }
        }
    }

    /// Start one more Notepad, with the launch token the press that asked
    /// for it earned, if one came. It adopts no tab of this window's, because
    /// this window is holding them.
    fn start_another(&mut self, desk: &mut Desk<Self>, token: Option<String>) {
        let Ok(program) = std::env::current_exe() else {
            self.app.report_trouble(crate::messages::notice(
                "Notepad cannot find its own program to start again.",
                &[],
            ));
            return;
        };
        let mut command = Command::new(program);
        if let Some(owner) = &self.owner {
            command.arg(format!("--owner={}", owner.name()));
        }
        command
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID");
        if let Some(token) = token {
            command
                .env("XDG_ACTIVATION_TOKEN", &token)
                .env("DESKTOP_STARTUP_ID", token);
        }
        match command.spawn() {
            Ok(child) => {
                self.keep_child(desk, child);
                self.app.report(crate::messages::notice(
                    "Opened another Notepad window",
                    &[],
                ));
            }
            Err(error) => self.app.report_trouble(crate::messages::notice_arg(
                "cannot start another window: {error}",
                "error",
                error,
                "Another window could not be started.",
            )),
        }
    }

    /// Spawn the system opener non-blocking with the xdg-activation token so an existing browser
    /// raises the page.
    /// `address` is passed as a single argv argument, never interpreted by a shell.
    fn open_link(&mut self, desk: &mut Desk<Self>, address: &str, token: Option<&str>) {
        match seeddesk_app_services::open_file::spawn_opener(address, token) {
            Ok(opener) => self.keep_child(desk, opener),
            // The address is on the page the person clicked, so the trouble
            // names the opener rather than repeating it.
            Err(error) => self.app.report_trouble(crate::messages::notice_arg(
                "Could not open that link: {error}",
                "error",
                error,
                "The link could not be opened.",
            )),
        }
    }

    /// Work out again which address the pointer is on while **Ctrl** is
    /// held, and show the pointer that says so even when nothing moved it.
    fn refresh_link(&mut self, desk: &mut Desk<Self>) {
        if self.app.quietly(|app| app.refresh_link(&self.layout)) {
            let shape = self.cursor(self.window);
            desk.show_cursor(shape);
        }
    }
}

impl Application for Notepad {
    fn about(&self) -> Option<seeddesk_app_window::about::Info> {
        Some(seeddesk_app_window::app_about!("icon.png"))
    }

    /// A window saved to start automatically opens its files again, the one
    /// in front in front ([`startup_state`]). A temporary window keeps
    /// nothing: closing it discards what it showed, as it always does.
    fn keeps_startup_state(&self) -> bool {
        !self.app.viewer()
    }
    fn startup_state(&self, _: WindowId) -> Option<serde_json::Value> {
        startup_state::kept(&self.app)
    }
    fn restore_startup_state(&mut self, _: &mut Desk<Self>, _: WindowId, state: serde_json::Value) {
        startup_state::restore(&mut self.app, &state);
    }

    type Fields<'a> = seeddesk_app_documents::printing::Fields<'a, FieldHost<'a>>;

    fn fields(&mut self, _: WindowId) -> Self::Fields<'_> {
        if self.app.print.active() {
            seeddesk_app_documents::printing::Fields::Print(&mut self.app.unmoved().print)
        } else {
            seeddesk_app_documents::printing::Fields::App({
                FieldHost {
                    app: &mut self.app,
                    fonts: &self.fonts,
                    layout: &self.layout,
                }
            })
        }
    }

    fn text_input_context(&mut self, _: WindowId) -> Option<seeddesk_ui::composition::Context> {
        // Called every turn to locate the caret; save and restore `self.app.redraw` around
        // `remeasure()`.
        // Otherwise `remeasure()` sets `redraw`, triggering an infinite redraw-and-query loop while
        // focused.
        let changed = self.app.redraw;
        self.remeasure();
        self.app.unmoved().redraw = changed;
        self.app.unmoved().composition_context(&self.layout)
    }
    fn text_input_transaction(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        transaction: &seeddesk_ui::composition::Transaction,
    ) -> bool {
        let accepted = self.app.composition_transaction(transaction);
        if accepted {
            self.remeasure();
            if self.app.document_preedit().is_some() {
                self.app.reveal_composition();
            } else if transaction.update.commit.is_some()
                || transaction.update.delete_before > 0
                || transaction.update.delete_after > 0
            {
                self.app.scrolling(|app| app.reveal_shaped(&self.layout));
            }
            self.remeasure();
        }
        accepted
    }
    fn text_input_reset(&mut self, _: &mut Desk<Self>, _: WindowId) {
        self.app.quietly(App::cancel_composition);
    }

    fn paint(&mut self, window: WindowId, frame: &mut Frame<'_>) {
        let whole = frame.is_whole();
        self.fonts.begin_paint(whole);
        self.remeasure();
        // A repaint of a part of the window leaves the rest of it as it stands, so what is kept
        // for the rows elsewhere stays kept.
        if whole {
            self.each_row_cache(|cache, front| cache.begin_frame(front));
        }
        let toolbar = if self.command_toolbar(window).is_some() {
            view::ToolbarButtons::Shell
        } else {
            view::ToolbarButtons::Window
        };
        let (width, height, scale) = (frame.width(), frame.height(), frame.scale());
        let repaint = frame.repaint();
        // Notepad measures itself in the buffer's own pixels, so it paints on
        // a canvas of scale one and draws the shared controls through a view
        // of it at the screen's scale.
        let mut canvas = match repaint {
            Damage::Area(area) => Canvas::damaged(
                frame.pixels(),
                width,
                height,
                1,
                Rect::new(
                    area.x * scale,
                    area.y * scale,
                    area.width * scale,
                    area.height * scale,
                ),
            ),
            Damage::Nothing | Damage::Everything => Canvas::new(frame.pixels(), width, height, 1),
        };
        view::paint_with(
            &self.app,
            &self.layout,
            &mut self.fonts,
            &mut canvas,
            toolbar,
        );
        // Measuring marks the window changed, and this frame is that change:
        // left set, it would ask for another frame on every turn.
        self.app.unmoved().redraw = false;
        self.app.unmoved().print.paint(&mut frame.canvas());
        self.fonts.end_paint(whole);
        if whole {
            self.each_row_cache(|cache, _| cache.end_frame());
        }
    }

    fn paint_foreground(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        if let Some(tip) = self.visible_tab_tip() {
            tip.paint(&mut frame.canvas(), &self.fonts.text);
        }
        if let Some((menu, placed)) = self.shown_menu() {
            seeddesk_app_widgets::menu::paint(
                &mut frame.canvas(),
                &self.fonts.text,
                placed,
                &menu.rows,
                menu.lit,
                menu.pressed,
                &app::context_menu::style(),
                1.0,
            );
        }
    }

    fn inspect_foreground(
        &mut self,
        desk: &Desk<Self>,
        window: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        let covered = self
            .visible_tab_tip()
            .is_some_and(|tip| tip.area.holds(x, y))
            || self
                .shown_menu()
                .is_some_and(|(_, placed)| placed.holds(x, y));
        if !covered {
            return None;
        }
        self.inspect(desk, window, x, y)
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.logical = (width, height);
        self.remeasure();
        self.app.ensure_caret_visible();
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        // Text is drawn at the scale it will be shown at, so a window on a
        // dense output is crisp rather than magnified. The next frame
        // measures the window at it.
        self.scale = scale;
    }

    fn appearance_changed(&mut self, _: &mut Desk<Self>, layout_changed: bool) {
        self.app.refresh_language();
        if layout_changed {
            self.app.pointer_left();
            self.remeasure();
        }
    }

    fn command_toolbar(
        &self,
        _: WindowId,
    ) -> Option<seeddesk_app_documents::commands::ToolbarArea> {
        if self.has_modal_overlay() {
            return None;
        }
        if self.command_table().commands.iter().all(|c| !c.enabled) {
            return None;
        }
        Some(seeddesk_app_documents::commands::ToolbarArea {
            area: view::command_toolbar_area(
                self.layout.toolbar,
                self.layout.caret_readout,
                self.scale.max(1),
            ),
            icons_only: false,
        })
    }
    fn commands(&self, _: WindowId) -> seeddesk_app_documents::commands::Table<u32> {
        use seeddesk_app_documents::commands::{divider, printing, Shortcut};
        let mut table = divider(
            printing(
                self.app
                    .window_commands_from(self.command_table().as_ref().clone()),
                &self.app.print,
            ),
            self.layout.comparison.is_some() && !self.has_modal_overlay(),
        );
        // Only Changes sends paged comparisons to the Mutator window. Text
        // links and inline repair patches share that window, but keep Escape.
        if self
            .owner
            .as_ref()
            .is_some_and(|owner| owner.name() == owner::MUTATOR_OWNER)
            && self
                .app
                .active_tab()
                .is_some_and(|tab| tab.diff_pages.is_some() || tab.pictures.is_some())
            && !self.has_modal_overlay()
            && !self.app.find.is_open()
            && !self.app.compare_split.has_keys()
            && !self.app.tab_reorder.held()
        {
            if let Some(close) = table
                .commands
                .iter_mut()
                .find(|c| c.action == app::Command::CloseTab as u32)
            {
                close.shortcuts.push(Shortcut::named(NamedKey::Escape));
            }
        }
        table
    }
    fn command(&mut self, _: &mut Desk<Self>, window: WindowId, action: u32) -> bool {
        self.app.unmoved().note_input();
        if action == seeddesk_app_documents::commands::DIVIDER_COMMAND {
            if !self.commands(window).get(action).is_some_and(|c| c.enabled) {
                return false;
            }
            return {
                let taken =
                    self.app
                        .divider_key(&self.layout, seeddesk_app_widgets::keys::Key::F8, false);
                if taken {
                    self.remeasure();
                }
                taken
            };
        }
        if let Some(handled) = self.app.print.window_command(action) {
            return handled;
        }
        if self.commands(window).get(action).is_some_and(|c| {
            c.enabled && c.window == Some(seeddesk_app_documents::commands::WindowAction::Print)
        }) {
            if let Some(document) = printing::document(&self.app) {
                self.app.print.open(document);
                return true;
            }
            return false;
        }

        self.app.run_window_command(action)
    }

    fn key_before_commands(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        key: &shell::Key<'_>,
    ) -> bool {
        self.app.unmoved().note_key_input(key.keysym());
        false
    }

    fn key_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        key: &shell::Key<'_>,
    ) -> bool {
        self.app.unmoved().note_key_input(key.keysym());
        let press = key.press();
        if !key.repeat {
            self.app.unmoved().key_spent = false;
        } else if self.app.key_spent {
            return true;
        }
        if self.app.context_menu.is_some() {
            let named = press
                .named
                .or_else(|| NamedKey::from_keysym_as_command(key.keysym()));
            self.app.context_menu_key(named, key.repeat);
            self.app.key_spent = self.app.context_menu.is_none();
            self.remeasure();
            desk.redraw(window);
            return true;
        }
        let commands = self.commands(window);
        let matched = commands.matching(&press, key.keysym());
        if let Some(entry) =
            matched.filter(|c| c.action == seeddesk_app_documents::commands::DIVIDER_COMMAND)
        {
            if entry.enabled {
                self.command(desk, window, entry.action);
                desk.redraw(window);
            }
            return true;
        }
        if self.app.print.active() {
            let taken = self.app.print.key(key);
            desk.redraw(window);
            return taken;
        }
        if let Some(entry) = matched.filter(|c| {
            c.window == Some(seeddesk_app_documents::commands::WindowAction::Print)
                || (c.action == app::Command::CloseTab as u32
                    && press.named == Some(NamedKey::Escape))
        }) {
            if !key.repeat {
                self.command(desk, window, entry.action);
                desk.redraw(window);
            }
            return true;
        }
        // Comparison divider intercepts F8 and its movement keys before fields or editor text.
        // Moving the divider changes pane widths, so `remeasure()` must run immediately.
        let Some((pressed, _)) = key.pressed() else {
            return false;
        };
        let taken = self
            .app
            .quietly(|app| app.divider_key(&self.layout, pressed, key.modifiers.control));
        if taken {
            self.remeasure();
        }
        taken
    }

    fn key(&mut self, _: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        if self.app.print.active() {
            return true;
        }
        if self.app.picture().is_some() {
            if let Some(entry) = self
                .app
                .command_table()
                .matching(&key.press(), key.command_keysym())
            {
                if entry.enabled {
                    self.app.run_command(entry.action);
                }
            } else if self.app.picture_mut().is_some_and(|p| p.key(key)) {
                self.app.redraw = true;
            }
            return true;
        }
        if key.press().named == Some(NamedKey::Menu) {
            self.remeasure();
            if !key.repeat && self.app.open_context_menu_at_caret(&self.layout) {
                self.remeasure();
            }
            return true;
        }
        // Every held key acts again, Enter included: a held Enter goes on
        // breaking lines, as in any editor. The keysym goes along, because the
        // search's F3 has no name of its own once a key is read.
        self.remeasure();
        let asking = self.app.modal.is_some();
        let question = self.app.spelling_question();
        let visual = self.app.visual_key(&self.layout, key);
        if !visual {
            self.app
                .key_event(key.command_keysym(), key.utf8(), key.modifiers);
            // A key held down answers one question, never the one that follows it.
            self.app.key_spent |= asking && self.app.modal.is_none()
                || question.is_some() && self.app.spelling_question() != question;
        }
        self.remeasure();
        self.app.scrolling(|app| app.reveal_shaped(&self.layout));
        self.remeasure();
        visual
    }

    fn key_released(&mut self, _: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        if key.keysym() == 32
            && self
                .app
                .unmoved()
                .picture_mut()
                .is_some_and(|p| p.release_space())
        {
            self.app.redraw = true;
            return true;
        }
        false
    }

    fn keyboard_focus(&mut self, _: &mut Desk<Self>, _: WindowId, focused: bool) -> bool {
        self.app.cancel_composition();
        self.app.focused = focused;
        if !focused {
            self.app.close_context_menu();
            if let Some(picture) = self.app.picture_mut() {
                picture.cancel_hold();
            }
        }
        true
    }

    fn modifiers_changed(&mut self, desk: &mut Desk<Self>, modifiers: Modifiers, _: u32) -> bool {
        // Holding **Ctrl** turns the address under a pointer that has not
        // moved into a link, and letting go turns it back.
        self.app.unmoved().set_control_held(modifiers.ctrl);
        self.refresh_link(desk);
        false
    }

    fn pointer_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        event: &PointerEvent,
    ) -> bool {
        match &event.kind {
            PointerEventKind::Press { .. } => self.app.unmoved().note_input(),
            PointerEventKind::Axis {
                horizontal,
                vertical,
                ..
            } if horizontal.discrete != 0
                || horizontal.absolute != 0.0
                || vertical.discrete != 0
                || vertical.absolute != 0.0 =>
            {
                self.app.unmoved().note_input()
            }
            _ => {}
        }
        if self.app.print.active() {
            let taken = self.app.unmoved().print.pointer(event);
            desk.redraw(window);
            return taken;
        }
        if self
            .app
            .quietly(|app| app.context_menu_pointer(&self.layout, event))
        {
            self.remeasure();
            return true;
        }

        // Comparison divider grip takes pointer priority over pane edges beneath it and reads
        // logical coordinates directly.
        // Moving it changes pane widths, so `remeasure()` runs immediately.
        let pointed = self
            .app
            .quietly(|app| app.divider_pointer(&self.layout, event.position, &event.kind));
        if pointed.redraw {
            self.remeasure();
        }
        pointed.taken
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        if self.app.print.active() {
            return true;
        }

        // Scale logical pointer coordinates to buffer pixels once here for Notepad's layout.
        // Shared fields draw in logical pixels and already received the unscaled position from the
        // shell.
        let scale = f64::from(self.scale.max(1));
        let (x, y) = (event.position.0 * scale, event.position.1 * scale);
        let layout = &self.layout;
        if !self.app.tab_reorder.held()
            && self
                .app
                .unmoved()
                .picture_mut()
                .is_some_and(|picture| picture.pointer(x, y, &event.kind, desk.modifiers()))
        {
            self.app.redraw = true;
            return true;
        }
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.scrolling(|app| app.pointer_moved(layout, x, y));
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, time, .. } if *button == BTN_LEFT => {
                let modifiers = desk.modifiers();
                self.app.pointer_moved(layout, x, y);
                if !(modifiers.control && self.app.press_link(layout)) {
                    self.app
                        .pointer_pressed_with(layout, *time, modifiers.shift, modifiers.alt);
                }
            }
            PointerEventKind::Press { button, .. } if *button == BTN_MIDDLE => {
                self.app.pointer_moved(layout, x, y);
                self.app.middle_pointer_pressed(layout);
            }
            PointerEventKind::Press { button, .. } if *button == BTN_RIGHT => {
                // What opens no menu of Notepad's is left to the window's own Copy text.
                let opened = self.app.open_context_menu(layout, x, y);
                if opened {
                    self.remeasure();
                }
                return opened;
            }
            PointerEventKind::Axis { vertical, .. }
                if desk.modifiers().control && self.app.zooms_at(layout, x, y) =>
            {
                self.app
                    .zoom_wheel(seeddesk_app_widgets::scroll_view::Wheel::of(vertical));
                self.remeasure();
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(layout, x, y);
                self.app.pointer_released(layout);
            }
            PointerEventKind::Release { button, .. } if *button == BTN_MIDDLE => {
                self.app.pointer_moved(layout, x, y);
                self.app.middle_pointer_released(layout);
            }
            PointerEventKind::Axis {
                horizontal,
                vertical,
                ..
            } => {
                // A wheel reports notches; a touchpad reports distance.
                let notches = |discrete: i32, absolute: f64| {
                    if discrete == 0 {
                        absolute / 15.0
                    } else {
                        f64::from(discrete)
                    }
                };
                self.app.wheel(
                    layout,
                    notches(horizontal.discrete, horizontal.absolute),
                    notches(vertical.discrete, vertical.absolute),
                );
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => {}
        }
        // The shell asks for the pointer's shape once this returns.
        self.app.quietly(|app| app.refresh_link(&self.layout));
        false
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        // While File Explorer asks which file, nothing here answers the
        // pointer.
        if self.app.choosing() {
            return CursorShape::Default;
        }
        if self.app.link.is_some() || self.app.task.is_some() {
            return CursorShape::Hand;
        }
        self.app
            .compare_split
            .cursor()
            .unwrap_or_else(|| CursorShape::for_button(self.app.hovered_button_state()))
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        [
            self.app.moved_controls.wait(now),
            self.app.tab_tip_wait(now),
            self.app.status_wait(now),
            self.app.print.wait(),
            self.launches.wait(now),
            self.app.maintenance_wait(now),
            self.activation
                .as_ref()
                .and_then(|activation| activation.wait(now)),
            self.started
                .iter()
                .any(|started| !started.watched)
                .then_some(TICK),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        let waiting = self.app.redraw;
        self.app.quietly(|app| app.tick(now));
        if self.app.redraw && !waiting {
            desk.note_all(FrameTrigger::Clock);
        }
        // A file a saved window had open has just come back: its caret goes
        // where it stood, and the window scrolls to it.
        if startup_state::place_carets(self.app.unmoved()) {
            self.app.laid_out(false);
            self.remeasure();
            self.app.ensure_caret_visible();
        }
        // So has a tab closed a moment ago, with its view where that stood too.
        if self.app.unmoved().place_reopened() {
            self.app.laid_out(false);
            self.remeasure();
        }
        self.started
            .retain_mut(|started| matches!(started.child.try_wait(), Ok(None)));
        if let Some(owner) = &mut self.owner {
            let requests = owner.poll();
            owner.resume(desk.handle());
            for request in requests {
                if let Some(comparison) = request.prepared {
                    if let Err(error) = self.app.open_prepared_item(comparison) {
                        self.app.report_trouble(error);
                    }
                } else if let Some(path) = request.path {
                    self.app.open_path(&owner::path(path));
                }
                if let Some(token) = request.activation {
                    desk.activate_with_token(self.window, &token);
                }
                if request.from_changes {
                    desk.set_maximized(self.window, true);
                }
            }
        }
        if let Some(activation) = self.activation.as_mut() {
            for path in activation.poll(now, desk.handle()) {
                self.app.open_path(&path);
            }
        }
        if self.fonts.poll_paint() {
            desk.redraw(self.window);
        }
        if self.fonts.take_paint_failure() {
            self.app.report_trouble(crate::messages::notice("Notepad could not prepare the text because memory is exhausted. Close a large tab or another application, then resize this window to retry.", &[]));
        }
        if self.app.unmoved().print.poll() {
            desk.redraw_all();
        }
        if self.app.quietly(|app| {
            let expired = app.moved_controls.expire(now);
            app.redraw |= expired;
            expired | app.update_tab_tip(now) | app.update_status(now)
        }) {
            desk.note(self.window, FrameTrigger::Clock);
        }
        self.settle_effects(desk);
        // A temporary window ends with its last tab, unless another item has
        // already been handed to it.
        let receiving = self.owner.as_ref().is_some_and(owner::Owner::receiving);
        if self.app.quietly(App::close_ready) || (!receiving && self.app.closes_itself()) {
            desk.close(self.window);
        }
        for (launch, token) in self.launches.ready(now) {
            match launch {
                Launch::Window => self.start_another(desk, token),
                Launch::Link(address) => self.open_link(desk, &address, token.as_deref()),
            }
        }
        // Scrolling, typing and a tab changing all move what lies under a
        // pointer held still.
        self.refresh_link(desk);
        let app = self.app.unmoved();
        let looks = std::mem::take(&mut app.looks);
        if std::mem::take(&mut app.redraw) {
            let title = self.owner.as_ref().map_or_else(
                || self.app.window_title(),
                |owner| {
                    format!(
                        "{} — {} ({})",
                        self.app.window_title(),
                        owner.name(),
                        crate::messages::text("Temporary window")
                    )
                },
            );
            desk.set_title(self.window, &title);
            desk.redraw(self.window);
            // What a screen reader is told next stands where the window will show it.
            if self.app.reader_listens() {
                let changed = self.app.redraw;
                self.remeasure();
                self.app.unmoved().redraw = changed;
            }
        } else if !looks.is_empty() {
            desk.damage_look(self.window, self.look_damage(&looks));
        }
        seeddesk_app_window::footage::hold_while(
            self.fonts.paint_pending() || self.app.recording_waits(),
        );
    }

    fn closing(&mut self, _: &mut Desk<Self>) {
        // Closing the window closes no tab: everything it holds is stored and
        // released, and the next Notepad window picks all of it up.
        self.app.finish();
    }

    fn pasted(&mut self, _: &mut Desk<Self>, pasted: Result<Received, PasteFailure>) {
        let Some((destination, pasted)) = self.pending_paste.take(pasted) else {
            return;
        };
        if !self.app.paste_visible(&destination) {
            return;
        }
        match pasted.and_then(Received::into_text) {
            Ok(text) => self.app.pasted(&destination, &text),
            Err(failure) => self.app.report_trouble(paste_trouble(failure)),
        }
    }

    fn drag_over(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
        offered: &[String],
    ) -> Option<DropWish> {
        DropWish::copy_of(DROPPED_FILES, offered).or_else(|| {
            let scale = f64::from(self.scale.max(1));
            self.app
                .accepts_text_drop(&self.layout, x * scale, y * scale)
                .then(|| DropWish::copy_of(Want::LARGE_TEXT, offered))
                .flatten()
        })
    }
    fn drop_here(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
        offered: &[String],
        action: DndAction,
    ) -> DropTaking {
        if action != DndAction::Copy {
            return DropTaking::Refused;
        }
        if DROPPED_FILES.choose(offered).is_some() {
            self.app.cancel_text_drop();
            DropTaking::Read(DROPPED_FILES)
        } else {
            let scale = f64::from(self.scale.max(1));
            if Want::LARGE_TEXT.choose(offered).is_some()
                && self.app.admit_text_drop(&self.layout, x * scale, y * scale)
            {
                DropTaking::Read(Want::LARGE_TEXT)
            } else {
                DropTaking::Refused
            }
        }
    }
    fn receive_drop(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        action: DndAction,
        dropped: Result<Received, PasteFailure>,
    ) -> bool {
        if action != DndAction::Copy {
            self.app.cancel_text_drop();
            return false;
        }
        self.receive_dropped(dropped)
    }

    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        // Closing the Print dialog comes first. A Print withdrawn while it was
        // still being prepared sent nothing, so the window goes on to close,
        // asking about unsaved text in this same turn.
        if self.app.print.active()
            && self.app.print.try_dismiss()
                != seeddesk_app_documents::printing::Dismissal::Withdrawn
        {
            desk.redraw(window);
            return;
        }
        if self.app.request_close() {
            desk.close(window);
        } else {
            desk.redraw(window);
        }
    }

    fn accessibility_enabled(&mut self, enabled: bool) {
        self.app.unmoved().semantic_text_enabled(enabled);
    }
    /// Everything the controls are described from: the whole layout with its commands, and the
    /// few answers the inventory takes from the app itself. Where the caret stands, what is
    /// selected and what the text says reach a reader as text, so typing and scrolling leave
    /// this alone. While the layout is behind, nothing vouches for the last description.
    fn accessibility_controls_revision(&self, _: WindowId) -> Option<u64> {
        (!self.app.stale() && !self.app.print.active())
            .then(|| inspect::revision(&self.app, &self.layout))
            .flatten()
    }
    fn accessibility_snapshot(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        snapshot: &mut seeddesk_app_window::accessibility::WindowSnapshot,
    ) {
        self.app.unmoved().semantic_text_snapshot(snapshot);
    }
    fn accessibility_text(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        id: &str,
        query: &seeddesk_app_window::accessibility::TextQuery,
    ) -> Result<
        seeddesk_app_window::accessibility::TextAnswer,
        seeddesk_app_window::accessibility::TextError,
    > {
        self.app.semantic_text_query(id, query)
    }
    fn accessibility_text_updates(
        &mut self,
        _: WindowId,
    ) -> Vec<seeddesk_app_window::accessibility::TextUpdate> {
        self.app.unmoved().semantic_text_updates()
    }
    fn accessibility_action(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        target: &seeddesk_app_window::accessibility::Target,
        action: &seeddesk_app_window::accessibility::Action,
    ) -> Option<bool> {
        let id = target.control_id.as_deref()?;
        let result = self.app.semantic_text_action(id, action);
        if result == Some(true) {
            self.remeasure();
            desk.redraw(window);
        }
        result
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        seeddesk_app_documents::printing::inspect_or(&self.app.print, x, y, || {
            // The point arrives in logical pixels; the layout is in the pixels
            // the window drew, so the same scale the pointer uses applies here.
            let scale = f64::from(self.scale.max(1));
            inspect::payload(&self.app, &self.layout, x * scale, y * scale)
        })
    }

    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        seeddesk_app_documents::printing::inventory_or(&self.app.print, max_nodes, || {
            let mut inventory = inspect::inventory(&self.app, &self.layout, max_nodes);
            self.app
                .semantic_text_inventory(&self.layout, &mut inventory);
            inventory
        })
    }
}

#[cfg(test)]
seeddesk_app_window::app_about_test!("icon.png");

#[cfg(test)]
#[path = "open_tests.rs"]
mod open_tests;
