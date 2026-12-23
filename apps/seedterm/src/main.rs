//! Terminal app delegating windowing to `seeddesk_app_window::shell` and cross-process tab moves to
//! `tab_handoff`, keeping terminal logic compositor-free. With feature `footage`, tabs use
//! `sealed_shell` and machine command/shell spawning is unused.

#![deny(unsafe_code)]
#![cfg_attr(feature = "footage", allow(dead_code))]

mod app;
mod app_launcher;
mod boxdraw;
mod click_sequence;
#[cfg(test)]
mod clipboard_paste_tests;
mod close_job;
mod colour;
mod commands;
#[cfg(test)]
mod composition_tests;
mod font;
mod geom;
mod grid;
mod hyperlink;
mod inspect;
mod keys;
mod launch;
mod layout;
mod locale;
#[cfg(test)]
mod locale_tests;
mod paint;
mod parser;
/// Opt-in performance workloads; run through scripts/performance.py.
#[cfg(test)]
mod performance;
mod pty;
mod repaint;
#[cfg(test)]
mod repaint_tests;
mod screen;
#[cfg(any(feature = "footage", test))]
mod sealed_shell;
mod search;
mod startup;
mod startup_state;
mod tab_group;
mod tab_handoff;
mod terminal_text;
#[cfg(test)]
pub(crate) mod test_support;
mod theme;
#[cfg(test)]
mod unicode_adapter_tests;
mod unicode_input;
mod wire;

use std::cell::Cell;
use std::collections::HashSet;
use std::error::Error;
use std::ffi::OsString;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::frames::Damage;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_ui::clipboard::{PasteFailure, Received, Want};
use seeddesk_app_ui::inventory::{Inventory, InventoryAnswer};
use seeddesk_app_ui::paste::PendingPaste;
use seeddesk_app_window::hosted_content::Loan;
use seeddesk_app_window::shell::calloop::generic::Generic;
use seeddesk_app_window::shell::calloop::{Interest, Mode, PostAction, RegistrationToken};
use seeddesk_app_window::shell::{
    self, Application, CursorShape, Desk, DndAction, Drag, DragEnd, DropCompletion, DropTaking,
    DropWish, Frame, FrameTrigger, Keysym, Launches, Modifiers, NoFields, Pinch, PointerEvent,
    PointerEventKind, Shell, WindowId, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT,
};

use crate::app::{App, Effect, Held, KeySubject, PasteDestination};
use crate::click_sequence::ClickSequence;
use crate::font::Fonts;
use crate::geom::Rect;
use crate::keys::{Key, Modifiers as KeyModifiers};
use crate::unicode_input::{Outcome as UnicodeInputOutcome, UnicodeInput};

const TITLE: &str = "SeedTerm";

const fn in_device(area: Rect, scale: i32) -> Rect {
    Rect::new(
        area.x * scale,
        area.y * scale,
        area.width * scale,
        area.height * scale,
    )
}

const fn in_logical(area: Rect, scale: i32) -> Rect {
    let (x, y) = (area.x.div_euclid(scale), area.y.div_euclid(scale));
    Rect::new(
        x,
        y,
        (area.right() + scale - 1).div_euclid(scale) - x,
        (area.bottom() + scale - 1).div_euclid(scale) - y,
    )
}

const BLINK: Duration = Duration::from_millis(500);
const FLASH: Duration = Duration::from_millis(120);

/// Legacy MIME accepted only to report why cross-process tab transfer is unsupported.
const CARRIED_TAB_MIME: &str = "application/x-seedterm-tab";

/// PID-scoped MIME type for in-process tab drags: a tab holds a live shell/PTY in this process's
/// memory, so only same-process windows take it directly while other SeedTerms fetch via
/// `tab_handoff::HANDOFF_MIME`.
fn own_carried_tab_mime() -> &'static str {
    use std::sync::OnceLock;
    static MIME: OnceLock<String> = OnceLock::new();
    MIME.get_or_init(|| format!("{CARRIED_TAB_MIME};pid={}", std::process::id()))
}

/// The most a drag's handoff form holds: the name of an offer's directory.
const HANDOFF_WANT: Want = Want::new(&[tab_handoff::HANDOFF_MIME], 256);

const OLD_SEEDTERM: &str = "That tab's SeedTerm cannot hand its tabs over. Tabs of a SeedTerm \
                            opened from SeedDesk now can move to any SeedTerm window.";

const NO_RENDEZVOUS: &str = "This SeedTerm cannot take tabs from other SeedTerms. A SeedTerm \
                             opened from SeedDesk now can.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragOutcome {
    /// Nothing took it, so it becomes a window of its own — which is what
    /// dragging a tab out of a window means.
    NothingTookIt,
    LeaveItWhereItIs,
}

fn main() {
    if let Some(application) = app_launcher::invoked_application() {
        if std::env::args_os().len() != 1 {
            eprintln!("{application}: SeedDesk application commands accept no arguments");
            std::process::exit(2);
        }
        if let Err(error) = app_launcher::launch(&application) {
            eprintln!("{application}: {error}");
            std::process::exit(1);
        }
        return;
    }
    let (startup, hold) = launch::start();
    // Read once, before anything starts: no tab inherits it. It decides
    // for every tab whether the tab gets a control group of its own.
    let agent = tab_group::launched_for_agent(std::env::var_os(tab_group::PURPOSE_ENV).as_deref());
    tab_group::remember_launch(agent);
    let directory = launch::working_directory(startup.path).unwrap_or_else(|refusal| {
        eprintln!("seedterm: {refusal}");
        std::process::exit(2);
    });
    if let Err(error) = seeddesk_app_services::private_bus::enter("SeedTerm") {
        eprintln!("seedterm: {error}");
        // A recording's shell is sealed and needs no bus.
        #[cfg(not(feature = "footage"))]
        std::process::exit(1);
    }
    // A recording's sealed shell runs none of SeedDesk's application
    // commands, so a SeedTerm built for footage prepares none.
    #[cfg(feature = "footage")]
    let prepared = app_launcher::Startup {
        application_commands: None,
        draft: None,
    };
    #[cfg(not(feature = "footage"))]
    let prepared = match app_launcher::prepare() {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("seedterm: {error}");
            std::process::exit(1);
        }
    };
    let outcome = run(prepared, directory, startup.command, hold, agent);
    // Every window is gone. A shell whose start was still under way when its
    // tab closed has now been handed back, so the shells can all be waited for.
    pty::finish_retirements();
    // A browser a link asked for may still be starting; its opener is
    // waited for, never cut short, and nothing is left for the session to
    // reap.
    seeddesk_app_services::open_file::finish_openers();
    shell::finish("seedterm", outcome);
}

fn run(
    prepared: app_launcher::Startup,
    directory: Option<PathBuf>,
    command: Option<Vec<OsString>>,
    hold: bool,
    agent: bool,
) -> Result<(), Box<dyn Error>> {
    let app_launcher::Startup {
        application_commands,
        draft,
    } = prepared;
    // Starts outlive the windows that asked for them: a start that finishes
    // after its tab or window has gone still hands back a shell, which must
    // reach the reaper before this process ends.
    let starts = crate::startup::Pool::default();
    let windows_starts = starts.clone();
    let outcome = shell::run(
        seeddesk_app_ui::this_application!(),
        new_window(),
        |desk, first| {
            let mut terminal = Terminal::new(application_commands, windows_starts);
            let index = terminal.add_pane(first, faces()?);
            let app = &mut terminal.panes[index].app;
            let started = match command.as_deref() {
                Some(command) if hold => {
                    app.open_initial_command_held(directory.as_deref(), command)
                }
                // Only this first tab can be the one the launch was asked
                // for; every tab opened later is the person's.
                Some(command) => app.open_initial_command_for(directory.as_deref(), command, agent),
                None => app.open_initial_tab(directory.as_deref(), draft.as_deref()),
            };
            if !started {
                // There is nothing a terminal can do without its initial
                // process, and the tab that failed carries the reason on its
                // face.
                eprintln!("seedterm: no initial process could be started");
            }
            terminal.watch_shells(desk);
            Ok(terminal)
        },
    );
    starts.finish();
    outcome
}

/// What every window of this SeedTerm is when it opens. Each one draws at most
/// once per frame the compositor shows, so that a program printing as fast as
/// it can cannot make a window draw faster than the screen can show.
fn new_window() -> shell::Window {
    shell::Window::new(TITLE, theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT)
        .minimum(theme::MINIMUM_WIDTH, theme::MINIMUM_HEIGHT)
        .paced()
}

fn faces() -> Result<(Fonts, Text), Box<dyn Error>> {
    let fonts = Fonts::load()?;
    let text = fonts.chrome_text()?;
    Ok((fonts, text))
}

/// Per-window terminal state; keyboard, clipboard, and shell event sources live once on `Terminal`
/// because the desktop has only one of each.
struct Pane {
    window: WindowId,
    app: App,
    /// Shell-clock deadline that ends this window's visual bell.
    flash_until: Option<Instant>,
    /// Appearance `(schema, revision, settling)` last observed from `Desk::appearance()`.
    appearance_stamp: (u32, u64, bool),
    /// Last controls revision and text/selection stamp sent with damage, so look-only updates
    /// (cursor blink, pointer hover, visual bell, tooltips) use `Desk::damage_look`.
    last_controls_revision: Option<u64>,
    last_text_stamp: Option<crate::app::TextStateStamp>,
}

/// In-flight tab drag; the tab stays in its source window throughout and only moves on drop (or
/// gets its own window if dropped over nothing).
struct TabDrag {
    from: WindowId,
    tab: u64,
    /// Set once the tab has landed in a window, so the end of the drag knows
    /// it has nothing left to do with it.
    landed: bool,
}

enum FetchError {
    /// Refusal message sent by the source SeedTerm.
    Refused(String),
    /// Local transport or decoding error detail.
    Failed(String),
}

enum Handoff {
    /// The tab this process was sending is the other SeedTerm's now, with
    /// the loan this one keeps for its shell, or, on any error, still this
    /// one's.
    Sent {
        tab: u64,
        outcome: std::io::Result<Option<Loan>>,
    },
    Fetched {
        key: u64,
        outcome: Result<Box<Landing>, FetchError>,
    },
}

struct Landing {
    tab: crate::app::ArrivedTab,
    shell: Option<crate::pty::CarriedShell>,
    receipt: tab_handoff::Receipt,
}

/// A tab dropped on one of this process's windows by another SeedTerm, on its
/// way here. The drop is finished only once the tab is this window's, so the
/// SeedTerm it came from is told the move happened only when it did.
struct Fetching {
    key: u64,
    window: WindowId,
    before: usize,
    completion: DropCompletion,
}

struct Handoffs {
    rendezvous: PathBuf,
    offer: Option<(tab_handoff::Offer, RegistrationToken)>,
    leaving: Option<(WindowId, u64)>,
    /// Where on which window a drop asked for a tab to be fetched, between
    /// the drop and the arrival of what names it.
    dropping: Option<(WindowId, usize)>,
    fetching: Vec<Fetching>,
    next_fetch: u64,
    lend: Arc<dyn Fn() -> Option<Loan> + Send + Sync>,
    sender: seeddesk_wait::Sender<Handoff>,
    receiver: seeddesk_wait::Receiver<Handoff>,
    watched: Option<RegistrationToken>,
}

impl Handoffs {
    fn new(rendezvous: PathBuf) -> std::io::Result<Self> {
        let (sender, receiver) = seeddesk_wait::sync_channel(8)?;
        Ok(Self {
            rendezvous,
            offer: None,
            leaving: None,
            dropping: None,
            fetching: Vec::new(),
            next_fetch: 0,
            lend: Arc::new(Loan::lend),
            sender,
            receiver,
            watched: None,
        })
    }
}

struct Terminal {
    panes: Vec<Pane>,
    /// Shift+clicked addresses awaiting a compositor activation token so the browser raises over
    /// the clicked window, paired with the source `WindowId` for error reporting.
    launches: Launches<(WindowId, String)>,
    /// The addresses handed to the opener and not yet answered for, each
    /// with the window that asked, so that a failure is reported there. The
    /// opener itself is the shared supervisor's to reap, answered or not.
    opening: Vec<Opening>,
    /// The input-method convention a toolkit-backed terminal would receive
    /// from its toolkit. SeedTerm reads the keyboard itself, so the bounded
    /// hexadecimal composition state lives beside its keys instead.
    unicode_input: UnicodeInput,
    /// The window and the destination in it that an unfinished entry began
    /// for. When either changes before the entry is finished, the entry is
    /// given up rather than finished somewhere it was not begun.
    unicode_subject: Option<(WindowId, Held<KeySubject>)>,
    shells: Vec<(u64, RegistrationToken)>,
    writes: Vec<(u64, RegistrationToken)>,
    starts: Vec<(u64, u64, RegistrationToken)>,
    close_checks: Vec<(WindowId, u64, RegistrationToken)>,
    start_pool: crate::startup::Pool,
    reader_enabled: bool,
    searches: Vec<(WindowId, RegistrationToken)>,
    /// The window and destination that asked for the clipboard, so a delayed
    /// reply follows that request even after focus moves elsewhere.
    pasting_into: PendingPaste<(WindowId, PasteDestination)>,
    clicks: ClickSequence,
    /// The private directory of SeedDesk application commands every shell this
    /// process opens inherits, kept because a new window opens shells too.
    application_commands: Option<PathBuf>,
    /// How many tabs this process has opened, shared by every window: a tab
    /// carries its name from one window to another, and the event loop keeps
    /// one source per shell.
    tabs_opened: Rc<Cell<u64>>,
    drag: Option<TabDrag>,
    handoffs: Option<Handoffs>,
    /// The window and active tab awaiting a dropped `text/uri-list` payload.
    file_drop: Option<(WindowId, u64)>,
    next_blink: Option<Instant>,
    restoring: Option<startup_state::Restoring>,
}

impl Terminal {
    fn new(application_commands: Option<PathBuf>, start_pool: crate::startup::Pool) -> Self {
        Self {
            panes: Vec::new(),
            launches: Launches::default(),
            opening: Vec::new(),
            unicode_input: UnicodeInput::default(),
            unicode_subject: None,
            shells: Vec::new(),
            writes: Vec::new(),
            starts: Vec::new(),
            close_checks: Vec::new(),
            start_pool,
            reader_enabled: false,
            searches: Vec::new(),
            pasting_into: PendingPaste::default(),
            clicks: ClickSequence::default(),
            application_commands,
            tabs_opened: Rc::new(Cell::new(0)),
            drag: None,
            handoffs: tab_handoff::rendezvous().and_then(|rendezvous| {
                Handoffs::new(rendezvous)
                    .map_err(|error| {
                        eprintln!("seedterm: tabs cannot move to other SeedTerms: {error}");
                    })
                    .ok()
            }),
            file_drop: None,
            next_blink: None,
            restoring: None,
        }
    }

    fn turn_cursors(&mut self, desk: &mut Desk<Self>, now: Instant) {
        if !self.panes.iter().any(|pane| pane.app.blinking()) {
            self.next_blink = None;
            return;
        }
        match self.next_blink {
            Some(at) if now >= at => {
                desk.note_all(FrameTrigger::Clock);
                for pane in &mut self.panes {
                    pane.app.blink();
                }
                self.next_blink = Some(now + BLINK);
            }
            Some(_) => {}
            None => self.next_blink = Some(now + BLINK),
        }
    }

    fn index_of(&self, window: WindowId) -> Option<usize> {
        self.panes.iter().position(|pane| pane.window == window)
    }

    fn pane(&self, window: WindowId) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.window == window)
    }

    fn pane_mut(&mut self, window: WindowId) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|pane| pane.window == window)
    }

    fn add_pane(&mut self, window: WindowId, (fonts, text): (Fonts, Text)) -> usize {
        self.panes.push(Pane {
            window,
            app: App::new(
                fonts,
                text,
                self.application_commands.clone(),
                Rc::clone(&self.tabs_opened),
                self.start_pool.clone(),
            ),
            flash_until: None,
            appearance_stamp: (0, 0, false),
            last_controls_revision: None,
            last_text_stamp: None,
        });
        self.panes
            .last_mut()
            .unwrap()
            .app
            .reader
            .enable(self.reader_enabled);
        self.panes.len() - 1
    }

    fn open_window(&mut self, desk: &mut Desk<Self>) -> Result<usize, Box<dyn Error>> {
        let faces = faces()?;
        let window = desk.open(new_window())?;
        Ok(self.add_pane(window, faces))
    }

    fn close_ended_windows(&self, desk: &mut Desk<Self>) {
        for pane in self.panes.iter().filter(|pane| pane.app.exit) {
            desk.close(pane.window);
        }
    }

    /// Opens saved tabs up to the startup concurrency limit and restores the saved front tab;
    /// remaining tabs resume on later turns as finished starts wake the loop
    /// (`startup::Task::spawn`).
    fn continue_restoring(&mut self) {
        let Some(window) = self.restoring.as_ref().map(|restoring| restoring.window) else {
            return;
        };
        let Some(index) = self.index_of(window) else {
            self.restoring = None;
            return;
        };
        let Some(restoring) = self.restoring.as_mut() else {
            return;
        };
        let app = &mut self.panes[index].app;
        let mut opened = false;
        while self.start_pool.admits() {
            let Some(opening) = restoring.waiting.pop_front() else {
                break;
            };
            if app.open_tab_in(opening.directory) {
                opened = true;
                if opening.front {
                    restoring.front = app.tabs.last().map(|tab| tab.id);
                }
            }
        }
        // Each tab that opens comes to the front as it does; the saved front
        // one is put back in front after them.
        if opened {
            if let Some(front) = restoring
                .front
                .and_then(|id| app.tabs.iter().position(|tab| tab.id == id))
            {
                app.select_tab(front);
            }
        }
        if restoring.waiting.is_empty() {
            self.restoring = None;
        }
    }

    fn watch_shells(&mut self, desk: &mut Desk<Self>) {
        let live: HashSet<u64> = self
            .panes
            .iter()
            .flat_map(|pane| {
                pane.app
                    .tabs
                    .iter()
                    .filter(|tab| tab.master().is_some())
                    .map(|tab| tab.id)
            })
            .collect();
        let mut retired = Vec::new();
        self.shells.retain(|(id, token)| {
            if live.contains(id) {
                true
            } else {
                retired.push(*token);
                false
            }
        });
        for token in retired {
            desk.handle().remove(token);
        }

        let writing: HashSet<u64> = self
            .panes
            .iter()
            .flat_map(|pane| {
                pane.app
                    .tabs
                    .iter()
                    .filter(|tab| tab.wants_write())
                    .map(|tab| tab.id)
            })
            .collect();
        self.writes.retain(|(id, token)| {
            if writing.contains(id) {
                true
            } else {
                desk.handle().remove(*token);
                false
            }
        });
        let mut write_errors = Vec::new();
        for (index, pane) in self.panes.iter().enumerate() {
            for tab in &pane.app.tabs {
                if !writing.contains(&tab.id) || self.writes.iter().any(|(id, _)| *id == tab.id) {
                    continue;
                }
                let Some(master) = tab.master() else {
                    continue;
                };
                match master.try_clone_to_owned() {
                    Ok(fd) => {
                        let source = Generic::new(fd, Interest::WRITE, Mode::Level);
                        match desk
                            .handle()
                            .insert_source(source, |_, _, _| Ok(PostAction::Continue))
                        {
                            Ok(token) => self.writes.push((tab.id, token)),
                            Err(error) => write_errors.push((index, error.to_string())),
                        }
                    }
                    Err(error) => write_errors.push((index, error.to_string())),
                }
            }
        }
        for (index, error) in write_errors {
            self.panes[index]
                .app
                .report_localized("A shell's queued input cannot be watched.", Some(error));
        }

        let watched: HashSet<u64> = self.shells.iter().map(|(id, _)| *id).collect();
        let mut wanted = Vec::new();
        for (index, pane) in self.panes.iter().enumerate() {
            for tab in &pane.app.tabs {
                if watched.contains(&tab.id) {
                    continue;
                }
                let Some(master) = tab.master() else {
                    continue;
                };
                match master.try_clone_to_owned() {
                    Ok(fd) => wanted.push((index, tab.id, fd)),
                    Err(error) => {
                        eprintln!("seedterm: a shell cannot be watched: {error}");
                    }
                }
            }
        }
        for (index, id, fd) in wanted {
            // The source's only job is to wake the loop. What is read, and how
            // much of it, is the window's own decision on the turn after.
            let source = Generic::new(fd, Interest::READ, Mode::Level);
            match desk
                .handle()
                .insert_source(source, |_, _, _| Ok(PostAction::Continue))
            {
                Ok(token) => self.shells.push((id, token)),
                Err(error) => {
                    if let Some(pane) = self.panes.get_mut(index) {
                        pane.app.report_localized(
                            "A shell cannot be watched.",
                            Some(error.to_string()),
                        );
                    }
                }
            }
        }
    }

    fn watch_close_checks(&mut self, desk: &mut Desk<Self>) {
        self.close_checks.retain(|(window, sequence, token)| {
            let live = self.panes.iter().any(|pane| {
                pane.window == *window && pane.app.close_check_sequence() == Some(*sequence)
            });
            if !live {
                desk.handle().remove(*token);
            }
            live
        });
        for pane in &self.panes {
            let Some((sequence, fd)) = pane.app.close_check_fd() else {
                continue;
            };
            if self
                .close_checks
                .iter()
                .any(|(window, old, _)| *window == pane.window && *old == sequence)
            {
                continue;
            }
            match fd.try_clone_to_owned().and_then(|fd| {
                desk.handle()
                    .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, _, _| {
                        Ok(PostAction::Continue)
                    })
                    .map_err(|e| std::io::Error::other(e.to_string()))
            }) {
                Ok(token) => self.close_checks.push((pane.window, sequence, token)),
                Err(error) => eprintln!("seedterm: a close check cannot be watched: {error}"),
            }
        }
    }

    fn watch_starts(&mut self, desk: &mut Desk<Self>) {
        self.starts.retain(|(id, sequence, token)| {
            let live = self.panes.iter().any(|pane| {
                pane.app.tabs.iter().any(|tab| {
                    tab.id == *id
                        && tab.operation_sequence() == *sequence
                        && tab.has_pending_operation()
                })
            });
            if !live {
                desk.handle().remove(*token);
            }
            live
        });
        for pane in &self.panes {
            for tab in &pane.app.tabs {
                if self
                    .starts
                    .iter()
                    .any(|(id, sequence, _)| *id == tab.id && *sequence == tab.operation_sequence())
                {
                    continue;
                }
                let Some(fd) = tab.pending_fd() else {
                    continue;
                };
                match fd.try_clone_to_owned().and_then(|fd| {
                    desk.handle()
                        .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, _, _| {
                            Ok(PostAction::Continue)
                        })
                        .map_err(|error| std::io::Error::other(error.to_string()))
                }) {
                    Ok(token) => self.starts.push((tab.id, tab.operation_sequence(), token)),
                    Err(error) => {
                        eprintln!("seedterm: a terminal start cannot be watched: {error}")
                    }
                }
            }
        }
    }

    /// The worker's channel wakes only its owning window. Closing Find removes
    /// its source; the cancelled worker releases its snapshot without a join.
    fn watch_searches(&mut self, desk: &mut Desk<Self>) {
        self.searches.retain(|(window, token)| {
            let live = self
                .panes
                .iter()
                .any(|pane| pane.window == *window && pane.app.search.bar.is_open());
            if !live {
                desk.handle().remove(*token);
            }
            live
        });
        for pane in &mut self.panes {
            let Some(incoming) = pane.app.search.take_incoming() else {
                continue;
            };
            let window = pane.window;
            // A close/open pair in one turn replaces the old source as well.
            self.searches.retain(|(old, token)| {
                if *old == window {
                    desk.handle().remove(*token);
                    false
                } else {
                    true
                }
            });
            match desk
                .handle()
                .insert_source(incoming, move |event, _, shell: &mut Shell<Self>| {
                    if let Some(pane) = shell.app.pane_mut(window) {
                        match event {
                            seeddesk_app_window::shell::calloop::channel::Event::Msg(receipt) => {
                                pane.app.receive_search(receipt)
                            }
                            seeddesk_app_window::shell::calloop::channel::Event::Closed => {
                                pane.app.search.worker_failed();
                                pane.app.reconcile_search(None);
                            }
                        }
                        shell.desk.redraw(window);
                    }
                }) {
                Ok(token) => self.searches.push((window, token)),
                Err(error) => {
                    pane.app.search.worker_failed();
                    pane.app.report_localized(
                        "SeedTerm could not receive its Find results.",
                        Some(error.to_string()),
                    );
                }
            }
        }
    }

    fn settle_effects(&mut self, desk: &mut Desk<Self>) {
        for index in 0..self.panes.len() {
            let window = self.panes[index].window;
            for effect in self.panes[index].app.take_effects() {
                match effect {
                    Effect::OfferClipboard => self.offer_clipboard(desk, index),
                    Effect::RequestPaste(destination) => {
                        self.request_paste(desk, window, destination);
                    }
                    Effect::Bell => self.flash(desk, index),
                    Effect::Retitle => {
                        desk.set_title(window, &self.panes[index].app.window_title());
                    }
                    // The credential the browser needs to come to the front
                    // arrives on a later turn, so the address waits for it
                    // rather than anything here waiting.
                    Effect::OpenLink(address) => {
                        self.launches.ask(desk, window, None, (window, address));
                    }
                    Effect::DragTab(tab) => self.carry_tab(desk, index, tab),
                    Effect::NewWindow => self.open_new_window(desk, index),
                    Effect::MoveTabToNewWindow(tab) => {
                        self.move_tab_to_new_window(desk, index, tab)
                    }
                }
            }
        }
    }

    fn move_tab_to_new_window(&mut self, desk: &mut Desk<Self>, from: usize, tab_id: u64) {
        if self
            .panes
            .get(from)
            .is_none_or(|pane| pane.app.tabs.len() < 2)
        {
            return;
        }
        let Some(tab) = self.panes[from].app.take_tab(tab_id) else {
            return;
        };
        match self.open_window(desk) {
            Ok(index) => self.panes[index].app.adopt_tab(tab, 0),
            Err(error) => {
                self.panes[from].app.adopt_tab(tab, 0);
                self.panes[from].app.report_localized(
                    "Another window could not be opened.",
                    Some(error.to_string()),
                );
            }
        }
    }

    fn open_new_window(&mut self, desk: &mut Desk<Self>, from: usize) {
        let source = match self
            .panes
            .get(from)
            .and_then(|pane| pane.app.tab())
            .map(crate::app::Tab::directory_source)
            .transpose()
        {
            Ok(source) => source.flatten(),
            Err(_) => None,
        };
        match self.open_window(desk) {
            Ok(index) => {
                if !self.panes[index].app.open_tab_beside(source) {
                    self.panes[index].app.exit = true;
                    if let Some(pane) = self.panes.get_mut(from) {
                        pane.app
                            .report_localized("Another window could not be opened.", None);
                    }
                }
            }
            Err(error) => {
                if let Some(pane) = self.panes.get_mut(from) {
                    pane.app.report_localized(
                        "Another window could not be opened.",
                        Some(error.to_string()),
                    );
                }
            }
        }
    }

    fn carry_tab(&mut self, desk: &mut Desk<Self>, index: usize, tab: u64) {
        if self.drag.is_some() {
            return;
        }
        let window = self.panes[index].window;
        // Same-process drags still send the tab's ID bytes to satisfy the drag offer even though
        // the target window moves the live tab directly; cross-process drags offer a socket name
        // via `HANDOFF_MIME`.
        let number = tab.to_string().into_bytes();
        let mut payloads = vec![(own_carried_tab_mime().to_owned(), number.clone())];
        if let Some(name) = self.open_offer(desk) {
            payloads.push((tab_handoff::HANDOFF_MIME.to_owned(), name.into_bytes()));
        }
        payloads.push((CARRIED_TAB_MIME.to_owned(), number));
        let drag = Drag::new(payloads, DndAction::Move)
            .icon(theme::tab_maximum_width(), theme::tab_strip_height());
        if desk.start_drag(window, drag) {
            self.drag = Some(TabDrag {
                from: window,
                tab,
                landed: false,
            });
        } else {
            // No drag is no drag: the tab stays where it is rather than
            // appearing to have been picked up.
            self.close_offer(desk);
            self.panes[index].app.tab_drag_ended();
        }
    }

    fn open_offer(&mut self, desk: &mut Desk<Self>) -> Option<String> {
        let handoffs = self.handoffs.as_mut()?;
        if let Some((_, token)) = handoffs.offer.take() {
            desk.handle().remove(token);
        }
        let opened = tab_handoff::Offer::open(&handoffs.rendezvous).and_then(|offer| {
            let watched = offer.as_fd().try_clone_to_owned()?;
            let token = desk
                .handle()
                .insert_source(
                    Generic::new(watched, Interest::READ, Mode::Level),
                    |_, _, _| Ok(PostAction::Continue),
                )
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            Ok((offer, token))
        });
        match opened {
            Ok((offer, token)) => {
                let name = offer.name().to_owned();
                handoffs.offer = Some((offer, token));
                Some(name)
            }
            Err(error) => {
                // The tab still moves between this SeedTerm's own windows.
                eprintln!("seedterm: a carried tab cannot be offered to other SeedTerms: {error}");
                None
            }
        }
    }

    fn close_offer(&mut self, desk: &mut Desk<Self>) {
        if let Some((_, token)) = self
            .handoffs
            .as_mut()
            .and_then(|handoffs| handoffs.offer.take())
        {
            desk.handle().remove(token);
        }
    }

    fn settle_handoffs(&mut self, desk: &mut Desk<Self>) {
        let Some(handoffs) = self.handoffs.as_mut() else {
            return;
        };
        if handoffs.watched.is_none() {
            match handoffs
                .receiver
                .as_fd()
                .try_clone_to_owned()
                .and_then(|fd| {
                    desk.handle()
                        .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, _, _| {
                            Ok(PostAction::Continue)
                        })
                        .map_err(|error| std::io::Error::other(error.to_string()))
                }) {
                Ok(token) => handoffs.watched = Some(token),
                Err(error) => {
                    eprintln!("seedterm: tabs cannot move to other SeedTerms: {error}");
                    self.handoffs = None;
                    return;
                }
            }
        }
        self.serve_offer();
        while let Some(event) = self
            .handoffs
            .as_ref()
            .and_then(|handoffs| handoffs.receiver.try_recv().ok())
        {
            match event {
                Handoff::Sent { tab, outcome } => self.sent(tab, outcome),
                Handoff::Fetched { key, outcome } => self.fetched(key, outcome),
            }
        }
    }

    /// Tell the desktop which windows show a tab another SeedTerm started, so
    /// that the tab's programs use the clipboard from there exactly while it
    /// is the tab on show.
    fn name_shown_content(&self, desk: &mut Desk<Self>) {
        for pane in &self.panes {
            let content = pane.app.tabs.get(pane.app.active);
            desk.show_hosted_content(
                pane.window,
                content.and_then(crate::app::Tab::hosted_content),
            );
        }
    }

    /// Another SeedTerm has come for the tab being carried: send it there.
    /// It stays on show here, read by nobody, until that SeedTerm has it.
    fn serve_offer(&mut self) {
        loop {
            let Some(handoffs) = self.handoffs.as_mut() else {
                return;
            };
            let Some((offer, _)) = handoffs.offer.as_ref() else {
                return;
            };
            let stream = match offer.accept() {
                Ok(Some(stream)) => stream,
                Ok(None) => return,
                Err(error) => {
                    eprintln!("seedterm: a carried tab's offer failed: {error}");
                    return;
                }
            };
            // One tab is carried at a time, and only once. Anyone else who
            // comes for it is turned away by the closed connection.
            if handoffs.leaving.is_some() {
                continue;
            }
            let Some((window, id)) = self.drag.as_ref().map(|drag| (drag.from, drag.tab)) else {
                continue;
            };
            let sender = handoffs.sender.clone();
            let lend = Arc::clone(&handoffs.lend);
            let Some(pane) = self.pane_mut(window) else {
                continue;
            };
            let Some(tab) = pane.app.tabs.iter_mut().find(|tab| tab.id == id) else {
                continue;
            };
            let (mut shell, snapshot) = match tab.carry() {
                Ok(carried) => carried,
                Err(reason) => {
                    // Said where the tab was dropped, which is where the
                    // person is looking.
                    let _ = std::thread::Builder::new()
                        .name("seedterm-tab-handoff".to_owned())
                        .spawn(move || {
                            let _ = tab_handoff::refuse(stream, &reason);
                        });
                    // Dropped on an incompatible window; keep the tab here instead of opening a new
                    // window.
                    if let Some(drag) = self.drag.as_mut() {
                        drag.landed = true;
                    }
                    continue;
                }
            };
            tab.leaving = true;
            let spawned = std::thread::Builder::new()
                .name("seedterm-tab-handoff".to_owned())
                .spawn(move || {
                    // Lend and serialize off-thread; shells from another SeedTerm already hold a
                    // loan.
                    let mut loan = None;
                    if let Some(shell) = shell.as_mut().filter(|shell| shell.content.is_none()) {
                        loan = lend();
                        shell.content = loan.as_ref().map(|loan| loan.token().to_owned());
                    }
                    let carried = tab_handoff::Carried {
                        shell,
                        tab: snapshot.encode(),
                    };
                    let outcome = tab_handoff::send(stream, &carried).map(|()| loan);
                    drop(carried);
                    let _ = sender.send(Handoff::Sent { tab: id, outcome });
                });
            if let Err(error) = spawned {
                if let Some(tab) = pane.app.tabs.iter_mut().find(|tab| tab.id == id) {
                    tab.leaving = false;
                }
                pane.app.report_localized(
                    "The tab could not move to the other SeedTerm.",
                    Some(error.to_string()),
                );
                continue;
            }
            if let Some(handoffs) = self.handoffs.as_mut() {
                handoffs.leaving = Some((window, id));
            }
            // It has somewhere to go, so the end of the drag must not give it
            // a window of its own, however that end is reported.
            if let Some(drag) = self.drag.as_mut() {
                drag.landed = true;
            }
        }
    }

    fn sent(&mut self, id: u64, outcome: std::io::Result<Option<Loan>>) {
        if let Some(handoffs) = self.handoffs.as_mut() {
            handoffs.leaving = None;
        }
        let Some(pane) = self
            .panes
            .iter_mut()
            .find(|pane| pane.app.tabs.iter().any(|tab| tab.id == id))
        else {
            return;
        };
        match outcome {
            Ok(loan) => {
                if let Some(mut tab) = pane.app.take_tab(id) {
                    // Its shell runs on in the other SeedTerm, and stays
                    // this process's child until it ends.
                    if let Some(pty) = tab.take_pty() {
                        pty.let_go(loan);
                    }
                }
            }
            Err(error) => {
                if let Some(tab) = pane.app.tabs.iter_mut().find(|tab| tab.id == id) {
                    tab.leaving = false;
                }
                pane.app.redraw = true;
                pane.app.report_localized(
                    "The tab could not move to the other SeedTerm.",
                    Some(error.to_string()),
                );
            }
        }
    }

    fn fetched(&mut self, key: u64, outcome: Result<Box<Landing>, FetchError>) {
        let Some(handoffs) = self.handoffs.as_mut() else {
            return;
        };
        let Some(position) = handoffs
            .fetching
            .iter()
            .position(|fetching| fetching.key == key)
        else {
            // Its window has gone. Dropping what arrived unanswered leaves
            // the tab with the SeedTerm it came from.
            return;
        };
        let fetching = handoffs.fetching.remove(position);
        let Some(pane) = self.pane_mut(fetching.window) else {
            return;
        };
        let refused_plain = |pane: &mut Pane, completion: DropCompletion, reason: String| {
            pane.app.tab_carried_away();
            pane.app.redraw = true;
            pane.app.report(reason);
            completion.finish(false);
        };
        let refused_localized = |pane: &mut Pane,
                                 completion: DropCompletion,
                                 key: &'static str,
                                 detail: Option<String>| {
            pane.app.tab_carried_away();
            pane.app.redraw = true;
            pane.app.report_localized(key, detail);
            completion.finish(false);
        };
        let Landing {
            tab,
            shell,
            receipt,
        } = match outcome {
            Ok(landing) => *landing,
            Err(FetchError::Refused(reason)) => {
                return refused_plain(pane, fetching.completion, reason)
            }
            Err(FetchError::Failed(detail)) => {
                return refused_localized(
                    pane,
                    fetching.completion,
                    "The tab could not move here.",
                    Some(detail),
                )
            }
        };
        let id = match pane.app.adopt_carried(tab, shell, fetching.before) {
            Ok(id) => id,
            Err(reason) => return refused_plain(pane, fetching.completion, reason),
        };
        if let Err(error) = receipt.taken() {
            // Sender stopped waiting and may still own the tab; drop it without hanging its shell.
            if let Some(mut tab) = pane.app.take_tab(id) {
                if let Some(pty) = tab.take_pty() {
                    pty.let_go(None);
                }
            }
            return refused_localized(
                pane,
                fetching.completion,
                "The tab could not move here: its SeedTerm stopped answering.",
                Some(error.to_string()),
            );
        }
        fetching.completion.finish(true);
    }

    fn land_carried_tab(&mut self, desk: &Desk<Self>, window: WindowId, x: f64, y: f64) {
        let Some(target) = self.index_of(window) else {
            return;
        };
        let Some((from, tab)) = self
            .drag
            .as_ref()
            .and_then(|drag| Some((self.index_of(drag.from)?, drag.tab)))
        else {
            return;
        };
        let scale = f64::from(desk.scale(window).max(1));
        let mut before = self.panes[target].app.drop_index(x * scale, y * scale);
        if from == target {
            let Some(was) = self.panes[target]
                .app
                .tabs
                .iter()
                .position(|candidate| candidate.id == tab)
            else {
                return;
            };
            if let Some(movement) = seeddesk_app_widgets::reorder::Move::before(
                was,
                before,
                self.panes[target].app.tabs.len(),
            ) {
                before = movement.to;
            } else {
                if let Some(drag) = self.drag.as_mut() {
                    drag.landed = true;
                }
                self.panes[target].app.tab_carried_away();
                return;
            }
        }
        let Some(carried) = self.panes[from].app.take_tab(tab) else {
            return;
        };
        self.panes[target].app.adopt_tab(carried, before);
        if let Some(drag) = self.drag.as_mut() {
            drag.landed = true;
        }
    }

    /// Finalizes a drag: an unclaimed tab (dropped on the desktop or another app) opens in a new
    /// window, except a window's sole tab stays put.
    fn end_drag(&mut self, desk: &mut Desk<Self>, outcome: DragOutcome) {
        // A SeedTerm that came for the tab has been answered by now, or is
        // being; nobody else may come for it.
        self.close_offer(desk);
        let Some(drag) = self.drag.take() else {
            return;
        };
        if outcome == DragOutcome::NothingTookIt && !drag.landed {
            self.detach_carried_tab(desk, &drag);
        }
        for pane in &mut self.panes {
            pane.app.tab_drag_ended();
        }
    }

    /// Accepts an incompatible cross-process tab drop only to display why it cannot be transferred
    /// (preventing a silent no-op or unwanted tear-off window).
    fn refuse_another_seedterms_tab(&mut self, window: WindowId, reason_key: &'static str) {
        let Some(pane) = self.pane_mut(window) else {
            return;
        };
        pane.app.report_localized(reason_key, None);
    }

    fn detach_carried_tab(&mut self, desk: &mut Desk<Self>, drag: &TabDrag) {
        let Some(from) = self.index_of(drag.from) else {
            return;
        };
        if self.panes[from].app.tabs.len() < 2 {
            return;
        }
        let Some(tab) = self.panes[from].app.take_tab(drag.tab) else {
            return;
        };
        match self.open_window(desk) {
            Ok(index) => self.panes[index].app.adopt_tab(tab, 0),
            Err(error) => {
                // The tab goes back where it came from rather than being
                // dropped on the floor with the shell still running in it.
                self.panes[from].app.adopt_tab(tab, 0);
                self.panes[from].app.report_localized(
                    "Another window could not be opened.",
                    Some(error.to_string()),
                );
            }
        }
    }

    /// Launches links once their activation token arrives or times out, then tracks each opener
    /// until exit because missing/broken browser associations are only reported then.
    fn open_ready_links(&mut self, desk: &mut Desk<Self>, now: Instant) {
        let mut answered = Vec::new();
        self.opening.retain_mut(|opening| {
            let Some(outcome) = opening.pending.take() else {
                return true;
            };
            if let Some(token) = opening.watch.take() {
                desk.handle().remove(token);
            }
            answered.push((
                opening.window,
                std::mem::take(&mut opening.address),
                outcome,
            ));
            false
        });
        for (window, address, outcome) in answered {
            if let (Err(reason), Some(pane)) = (outcome, self.pane_mut(window)) {
                pane.app.report_link_failure(address, &reason);
            }
        }
        for ((window, address), token) in self.launches.ready(now) {
            // Passes the link as a single `OsStr` argument to the shared opener so untrusted
            // program output cannot inject shell commands, opener flags, or scheme handlers.
            match seeddesk_app_services::open_file::start_open_resource(
                std::ffi::OsStr::new(&address),
                token.as_deref(),
            ) {
                Ok(pending) => {
                    let watch = pending
                        .fd()
                        .try_clone_to_owned()
                        .and_then(|fd| {
                            desk.handle()
                                .insert_source(
                                    Generic::new(fd, Interest::READ, Mode::Level),
                                    |_, _, _| Ok(PostAction::Continue),
                                )
                                .map_err(|error| std::io::Error::other(error.to_string()))
                        })
                        .map_err(|error| {
                            eprintln!("seedterm: a link's opener cannot be watched: {error}");
                        })
                        .ok();
                    self.opening.push(Opening {
                        window,
                        address,
                        pending,
                        watch,
                    });
                }
                Err(reason) => {
                    if let Some(pane) = self.pane_mut(window) {
                        pane.app.report_link_failure(address, &reason);
                    }
                }
            }
        }
    }

    fn flash(&mut self, desk: &mut Desk<Self>, index: usize) {
        if seeddesk_ui::appearance::reduced_motion() {
            self.panes[index].app.flash = false;
            self.panes[index].flash_until = None;
            return;
        }
        self.panes[index].app.flash = true;
        self.panes[index].app.redraw = true;
        self.panes[index].flash_until = Some(desk.now() + FLASH);
    }

    /// Put what one window copied on the clipboard, which owns its own copy of
    /// the text: that window may have closed by the time somebody asks for it.
    fn offer_clipboard(&self, desk: &mut Desk<Self>, index: usize) {
        if let Some(text) = self.panes[index].app.clipboard.clone() {
            desk.clipboard().copy(text);
        }
    }

    /// Starts a non-blocking pipe read from the clipboard owner with a large paste limit so copied
    /// images/large text are accepted without stalling any window.
    fn request_paste(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        destination: PasteDestination,
    ) {
        for pane in &mut self.panes {
            pane.app.cancel_file_arguments();
        }
        self.pasting_into.request(
            desk.clipboard(),
            if matches!(destination, PasteDestination::FileArguments(_)) {
                seeddesk_app_ui::file_exchange::PASTED_FILES_CONTENT
            } else {
                Want::LARGE_TEXT
            },
            (window, destination),
        );
    }

    fn paste(&mut self, pasted: Result<Received, PasteFailure>) {
        // The window that asked may have closed while the other client was
        // getting round to answering, and text pasted into a window that has
        // gone belongs nowhere else.
        let Some(((window, destination), pasted)) = self.pasting_into.take(pasted) else {
            return;
        };
        let Some(pane) = self.pane_mut(window) else {
            return;
        };
        let app = &mut pane.app;
        // A tab hidden since the paste was asked for, or a search field closed
        // since, takes neither the text nor a word about why none came.
        if !app.paste_still_wanted(destination) {
            return;
        }
        match pasted {
            // Whatever is on the clipboard is text as far as a terminal is
            // concerned; bytes that are not valid text become the replacement
            // character rather than stopping the paste.
            Ok(received) => match destination {
                PasteDestination::Tab(shown) => app.pasted_bytes(shown, received.bytes),
                PasteDestination::FileArguments(id) => {
                    let content = received.into_content();
                    app.insert_file_arguments(id, content.format, content.content);
                }
                PasteDestination::Search(_) => {
                    app.pasted(destination, &received.into_repaired_text())
                }
            },
            Err(PasteFailure::Unsuitable) => {}
            Err(PasteFailure::Unreadable) => {
                app.report_localized("The clipboard could not be read.", None);
            }
            Err(PasteFailure::TooLong) => {
                app.report_localized("There is not enough memory to paste that much text.", None);
            }
        }
    }

    fn settle_fields(&mut self, desk: &mut Desk<Self>, now: Instant) {
        let focus = desk.keyboard_focus();
        let mut field = focus
            .and_then(|window| self.pane_mut(window))
            .map(|pane| &mut pane.app);
        if desk.fields().poll(&mut field, now) {
            desk.redraw_all();
        }
        if let Some(pasted) = desk.clipboard().take_pasted() {
            self.paste(pasted);
        }
    }
}

impl Application for Terminal {
    fn accessibility_controls_revision(&self, window: WindowId) -> Option<u64> {
        self.pane(window)
            .map(|pane| pane.app.controls_revision(pane.appearance_stamp))
    }

    fn focus_geometry(
        &self,
        window: WindowId,
    ) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        self.pane(window)?.app.focus_geometry()
    }

    fn accessibility_enabled(&mut self, enabled: bool) {
        self.reader_enabled = enabled;
        for pane in &mut self.panes {
            pane.app.reader.enable(enabled);
        }
    }

    fn accessibility_snapshot(
        &mut self,
        _: &Desk<Self>,
        window: WindowId,
        snapshot: &mut seeddesk_app_window::accessibility::WindowSnapshot,
    ) {
        let Some(pane) = self.pane_mut(window) else {
            return;
        };
        pane.app.refresh_reader();
        if pane.app.confirm.is_some() {
            return;
        }
        if let Some(tab) = pane.app.tab() {
            if let Some(state) = pane.app.reader.state(&tab.screen, pane.app.selection) {
                snapshot.arrival(terminal_text::CONTROL, tab.id);
                snapshot.owner_text(terminal_text::CONTROL, state);
            }
        }
    }

    fn accessibility_text(
        &mut self,
        _: &Desk<Self>,
        window: WindowId,
        control: &str,
        query: &seeddesk_app_window::accessibility::TextQuery,
    ) -> Result<
        seeddesk_app_window::accessibility::TextAnswer,
        seeddesk_app_window::accessibility::TextError,
    > {
        use seeddesk_app_window::accessibility::TextError;
        let pane = self.pane_mut(window).ok_or(TextError::Unavailable)?;
        if control != terminal_text::CONTROL || pane.app.confirm.is_some() {
            return Err(TextError::Unavailable);
        }
        pane.app.refresh_reader();
        let placed = layout::compute(&pane.app);
        let tab = pane.app.tab().ok_or(TextError::Unavailable)?;
        pane.app
            .reader
            .answer(query, &tab.screen, &placed, pane.app.scale)
    }

    fn accessibility_text_updates(
        &mut self,
        window: WindowId,
    ) -> Vec<seeddesk_app_window::accessibility::TextUpdate> {
        let Some(pane) = self.pane_mut(window) else {
            return Vec::new();
        };
        pane.app.refresh_reader();
        pane.app.reader.drain()
    }

    fn accessibility_action(
        &mut self,
        _: &mut Desk<Self>,
        window: WindowId,
        target: &seeddesk_app_window::accessibility::Target,
        action: &seeddesk_app_window::accessibility::Action,
    ) -> Option<bool> {
        use seeddesk_app_window::accessibility::Action;
        if target.control_id.as_deref() != Some(terminal_text::CONTROL) {
            return None;
        }
        let pane = self.pane_mut(window)?;
        if pane.app.confirm.is_some() {
            return Some(false);
        }
        pane.app.refresh_reader();
        match action {
            Action::Selection(anchor, cursor) => {
                let (Some(anchor), Some(head)) =
                    (pane.app.reader.spot(*anchor), pane.app.reader.spot(*cursor))
                else {
                    return Some(false);
                };
                pane.app.selection = Some(app::Selection {
                    anchor,
                    head,
                    grain: app::Grain::Character,
                });
                if let Some(tab) = pane.app.tabs.get_mut(pane.app.active) {
                    tab.screen.anchor_view();
                }
                pane.app.redraw = true;
                Some(true)
            }
            Action::Caret(_) | Action::Replace(_) | Action::Insert(_, _) | Action::Delete(_, _) => {
                Some(false)
            }
            _ => None,
        }
    }

    fn about(&self) -> Option<seeddesk_app_window::about::Info> {
        Some(seeddesk_app_window::app_about!("icon.png"))
    }

    fn keeps_startup_state(&self) -> bool {
        true
    }

    fn startup_state(&self, window: WindowId) -> Option<serde_json::Value> {
        let app = &self.pane(window)?.app;
        let directories: Vec<Option<PathBuf>> = app
            .tabs
            .iter()
            .map(crate::app::Tab::startup_directory)
            .collect();
        Some(startup_state::encode(&directories, app.active))
    }

    /// Reuses the already-opening first tab for the first saved tab only if it shares the cwd or
    /// hasn't spawned its shell yet; never moves or closes an already-running shell.
    fn restore_startup_state(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        state: serde_json::Value,
    ) {
        let Some(saved) = startup_state::decode(&state) else {
            return;
        };
        let Some(pane) = self.pane_mut(window) else {
            return;
        };
        let app = &mut pane.app;
        let first_stands = match saved.tabs.first() {
            Some(None) => true,
            Some(Some(directory)) => {
                app.start_pending_shell_in(0, directory.clone())
                    || app
                        .tabs
                        .first()
                        .and_then(crate::app::Tab::startup_directory)
                        .as_ref()
                        == Some(directory)
            }
            None => false,
        };
        let first = app.tabs.first().map(|tab| tab.id);
        let (waiting, first_is_front) = saved.openings(first_stands);
        self.restoring = Some(startup_state::Restoring {
            window,
            waiting,
            front: first.filter(|_| first_is_front),
        });
        self.continue_restoring();
        self.settle_effects(desk);
        desk.redraw(window);
    }

    /// SeedTerm lays out in buffer pixels, so pointer hits must be scaled here.
    type Fields<'a> = NoFields;

    const ROUTES_ITS_OWN_FIELDS: bool = true;

    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }

    fn text_input_context(
        &mut self,
        window: WindowId,
    ) -> Option<seeddesk_ui::composition::Context> {
        self.pane_mut(window)?.app.composition_context()
    }
    fn text_input_transaction(
        &mut self,
        _: &mut Desk<Self>,
        window: WindowId,
        transaction: &seeddesk_ui::composition::Transaction,
    ) -> bool {
        self.unicode_input.cancel();
        for pane in &mut self.panes {
            pane.app.set_unicode_preedit(None);
        }
        self.pane_mut(window)
            .is_some_and(|pane| pane.app.composition_transaction(transaction))
    }
    fn text_input_reset(&mut self, _: &mut Desk<Self>, window: WindowId) {
        if let Some(pane) = self.pane_mut(window) {
            pane.app.cancel_composition();
        }
    }

    fn paint(&mut self, window: WindowId, frame: &mut Frame<'_>) {
        let Some(pane) = self.pane_mut(window) else {
            return;
        };
        // The window is painted in the buffer's own pixels, which is what its
        // layout measures, so the canvas over them is drawn at a scale of one.
        let (width, height, scale) = (frame.width(), frame.height(), frame.scale());
        let (repaint, whole) = (frame.repaint(), frame.is_whole());
        // The glyph cache keeps what this frame draws, and what it no longer
        // needs is let go only once the frame has finished borrowing it.
        let showing = pane.app.tab().map(|tab| tab.id);
        let size = pane.app.text_size * pane.app.scale;
        pane.app.fonts.begin_paint(showing, size);
        let mut canvas = match repaint {
            Damage::Area(area) => {
                paint::damaged_canvas(frame.pixels(), width, height, in_device(area, scale))
            }
            Damage::Nothing | Damage::Everything => paint::canvas(frame.pixels(), width, height),
        };
        paint::frame(&mut canvas, &mut pane.app);
        pane.app.fonts.end_paint();
        pane.app.painted(whole);
    }

    fn resized(&mut self, desk: &mut Desk<Self>, window: WindowId, width: i32, height: i32) {
        let scale = desk.scale(window).max(1);
        if let Some(pane) = self.pane_mut(window) {
            pane.app.resized(width * scale, height * scale);
        }
    }

    fn scale_changed(&mut self, desk: &mut Desk<Self>, window: WindowId, scale: i32) {
        // Wayland configures windows in logical pixels but requires drawing at `width * scale`
        // buffer pixels to avoid compositor upscaling blur.
        let (width, height) = desk.size(window);
        if let Some(pane) = self.pane_mut(window) {
            pane.app.rescaled(scale);
            pane.app.resized(width * scale, height * scale);
        }
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        let snapshot = desk.appearance().snapshot();
        let stamp = (
            snapshot.schema,
            snapshot.revision,
            desk.appearance().settling(),
        );
        for pane in &mut self.panes {
            pane.appearance_stamp = stamp;
            if layout_changed {
                pane.app.appearance_changed();
            }
            pane.app.redraw = true;
        }
        self.settle_effects(desk);
    }

    fn commands(&self, window: WindowId) -> seeddesk_app_widgets::commands::Table<u32> {
        self.pane(window)
            .map_or_else(Default::default, |pane| pane.app.command_table())
    }
    fn command(&mut self, desk: &mut Desk<Self>, window: WindowId, action: u32) -> bool {
        let changed = self
            .pane_mut(window)
            .is_some_and(|pane| pane.app.run_table_command(action));
        self.settle_effects(desk);
        changed
    }

    fn key(&mut self, desk: &mut Desk<Self>, window: WindowId, key: &shell::Key<'_>) -> bool {
        let Some(index) = self.index_of(window) else {
            return false;
        };
        if key.command_keysym() == Keysym::Menu.raw()
            && !key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.logo
        {
            return self.panes[index].app.open_keyboard_menu();
        }
        let interpreted = interpret(Keysym::new(key.command_keysym()), key.utf8(), key.modifiers);
        if self.panes[index].app.menu.is_some() {
            return interpreted.as_ref().is_some_and(|(pressed, typed)| {
                self.panes[index]
                    .app
                    .key(*pressed, key.modifiers, typed.as_deref())
            });
        }
        if let Some((pressed, typed)) = &interpreted {
            // An entry begun in one tab, or in the search field, is given up
            // once the keys go somewhere else, even if they have come back
            // since: what follows is an ordinary key for wherever they are now.
            let subject = self.panes[index]
                .app
                .key_subject()
                .map(|held| (window, held));
            if self.unicode_input.composing() && self.unicode_subject != subject {
                self.unicode_input.cancel();
                for pane in &mut self.panes {
                    pane.app.set_unicode_preedit(None);
                }
            }
            match self
                .unicode_input
                .key(*pressed, key.modifiers, typed.as_deref())
            {
                UnicodeInputOutcome::Consumed => {
                    self.unicode_subject = subject;
                    let preedit = self.unicode_input.preedit();
                    return self.panes[index].app.set_unicode_preedit(preedit);
                }
                UnicodeInputOutcome::Commit(text) => {
                    self.panes[index].app.set_unicode_preedit(None);
                    let changed = self.panes[index].app.key(
                        Key::Character,
                        KeyModifiers::default(),
                        Some(&text),
                    );
                    if self.panes[index].app.blinking() {
                        self.next_blink = Some(desk.now() + BLINK);
                    }
                    return changed;
                }
                UnicodeInputOutcome::Unhandled => {
                    self.panes[index].app.set_unicode_preedit(None);
                }
            }
        }
        if desk.fields().key(
            &mut self.panes[index].app,
            key.command_keysym(),
            key.utf8(),
            key.modifiers,
        ) {
            desk.redraw_all();
            return true;
        }
        let changed = interpreted.as_ref().is_some_and(|(pressed, typed)| {
            self.panes[index]
                .app
                .key(*pressed, key.modifiers, typed.as_deref())
        });
        if interpreted.is_some() && self.panes[index].app.blinking() {
            self.next_blink = Some(desk.now() + BLINK);
        }
        changed
    }

    fn keyboard_focus(&mut self, desk: &mut Desk<Self>, window: WindowId, focused: bool) -> bool {
        if !focused {
            self.unicode_input.cancel();
            for pane in &mut self.panes {
                pane.app.set_unicode_preedit(None);
            }
        }
        let Some(pane) = self.pane_mut(window) else {
            return false;
        };
        desk.fields().focus(&mut pane.app, focused);
        pane.app.focus_changed(focused);
        true
    }

    fn modifiers_changed(&mut self, _: &mut Desk<Self>, modifiers: Modifiers, _: u32) -> bool {
        let modifiers = seeddesk_app_widgets::keys::modifiers(modifiers);
        for pane in &mut self.panes {
            pane.app.set_modifiers(modifiers);
        }
        false
    }

    fn keyboard_removed(&mut self, _: &mut Desk<Self>) -> bool {
        self.unicode_input.cancel();
        for pane in &mut self.panes {
            pane.app.set_unicode_preedit(None);
        }
        false
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, window: WindowId, event: &PointerEvent) -> bool {
        let Some(index) = self.index_of(window) else {
            return false;
        };
        // Converts pointer coords from Wayland logical pixels to buffer pixels once for the
        // terminal grid, while passing logical pixels to the shared search bar.
        let window_scale = desk.scale(window).max(1);
        let scale = f64::from(window_scale);
        let (x, y) = (event.position.0 * scale, event.position.1 * scale);
        let (logical_x, logical_y) = event.position;
        let shift = desk.modifiers().shift;
        let field_took_it = {
            let fields = desk.fields();
            let app = &mut self.panes[index].app;
            match &event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    fields.motion(app, logical_x)
                }
                PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                    fields.press(app, logical_x, logical_y, shift)
                }
                PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                    fields.release(app)
                }
                _ => false,
            }
        };
        if field_took_it {
            self.panes[index].app.settle_subjects();
            return true;
        }

        let had_menu = self.panes[index].app.menu.is_some();
        let mut handled = false;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.panes[index].app.pointer_moved(x, y);
                self.panes[index].app.update_tab_hover(desk.now());
            }
            PointerEventKind::Leave { .. } => {
                self.clicks.clear();
                self.panes[index].app.cancel_press();
                self.panes[index].app.pointer_left();
            }
            PointerEventKind::Press { button, time, .. } if *button == BTN_LEFT => {
                // A left press while dragging means the compositor refused the drag; end it now.
                if self.drag.is_some() {
                    desk.end_drag();
                    self.end_drag(desk, DragOutcome::LeaveItWhereItIs);
                }
                self.panes[index].app.pointer_moved(x, y);
                let clicks = self.clicks.press(*time, x, y, window_scale);
                let pressed = self.panes[index].app.press(clicks);
                handled = had_menu && pressed;
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                // Finish highlighting; copying needs an explicit command.
                let released = self.panes[index].app.release();
                handled = had_menu && released;
            }
            PointerEventKind::Press { button, .. } if *button == BTN_MIDDLE => {
                self.panes[index].app.pointer_moved(x, y);
                handled = self.panes[index].app.middle_press();
            }
            PointerEventKind::Release { button, .. } if *button == BTN_MIDDLE => {
                handled = self.panes[index].app.middle_release();
            }
            PointerEventKind::Press { button, .. } if *button == BTN_RIGHT => {
                self.panes[index].app.pointer_moved(x, y);
                handled = self.panes[index].app.right_press();
            }
            PointerEventKind::Release { button, .. } if *button == BTN_RIGHT => {
                handled = self.panes[index].app.right_release();
            }
            PointerEventKind::Axis { vertical, .. } => {
                self.panes[index].app.scroll_axis(
                    vertical.discrete,
                    vertical.absolute * scale,
                    vertical.stop,
                );
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => {}
        }
        // An address is only a link while Shift is held, and holding it does
        // not move the pointer, so what is under it is worked out again here
        // for the pointer's shape rather than waiting for the next frame.
        self.panes[index].app.refresh_link();
        self.panes[index].app.settle_subjects();
        handled
    }

    fn pinch(&mut self, _: &mut Desk<Self>, window: WindowId, pinch: &Pinch) -> bool {
        self.pane_mut(window)
            .is_some_and(|pane| pane.app.pinch(pinch))
    }

    fn cursor(&self, window: WindowId) -> CursorShape {
        self.pane(window).map_or(CursorShape::Default, |pane| {
            if pane.app.link.is_some() {
                CursorShape::Hand
            } else {
                CursorShape::for_button(pane.app.hovered_button_state())
            }
        })
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        if self.panes.iter().any(|pane| {
            pane.app
                .tabs
                .iter()
                .any(|tab| tab.has_output() || tab.echo_pending())
        }) {
            Some(Duration::ZERO)
        } else {
            self.launches
                .wait(now)
                .into_iter()
                .chain(
                    self.panes
                        .iter()
                        .filter_map(|pane| pane.app.moved_controls.borrow().wait(now)),
                )
                .chain(
                    self.panes
                        .iter()
                        .filter_map(|pane| pane.app.sync_output_wait(now)),
                )
                .chain(
                    self.panes
                        .iter()
                        .filter_map(|pane| pane.app.drag_scroll_wait(now)),
                )
                .chain(
                    self.panes
                        .iter()
                        .filter_map(|pane| pane.app.tab_tooltip_wait(now)),
                )
                .chain(self.panes.iter().filter_map(|pane| {
                    pane.flash_until.map(|at| at.saturating_duration_since(now))
                }))
                .chain(self.next_blink.map(|at| at.saturating_duration_since(now)))
                .min()
        }
    }

    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        let appearance_snapshot = desk.appearance().snapshot();
        let appearance_stamp = (
            appearance_snapshot.schema,
            appearance_snapshot.revision,
            desk.appearance().settling(),
        );
        self.turn_cursors(desk, now);
        for pane in &mut self.panes {
            pane.appearance_stamp = appearance_stamp;
            if pane.flash_until.is_some_and(|at| now >= at)
                || (pane.app.flash && seeddesk_ui::appearance::reduced_motion())
            {
                pane.flash_until = None;
                if pane.app.flash {
                    pane.app.flash = false;
                    pane.app.redraw = true;
                    desk.note(pane.window, FrameTrigger::Clock);
                }
            }
            if pane.app.step_tab_tooltip(now) {
                desk.note(pane.window, FrameTrigger::Clock);
            }
            pane.app.redraw |= pane.app.moved_controls.get_mut().expire(now);
            pane.app.step_drag_scroll(now);
            pane.app.poll_shells();
            pane.app.reconcile_search(None);
            pane.app.settle_subjects();
        }
        self.continue_restoring();
        self.settle_fields(desk, now);
        self.watch_searches(desk);
        self.watch_close_checks(desk);
        self.watch_starts(desk);
        self.settle_handoffs(desk);
        self.watch_shells(desk);
        self.settle_effects(desk);
        self.open_ready_links(desk, now);
        self.close_ended_windows(desk);
        self.name_shown_content(desk);
        // Hold footage clock until pending tab starts settle for deterministic recordings.
        seeddesk_app_window::footage::hold_while(self.panes.iter().any(|pane| {
            pane.app
                .tabs
                .iter()
                .any(crate::app::Tab::has_pending_operation)
        }));
        // Everything that could have moved an address under the pointer — the
        // pointer, Shift, the view, a resize, a program writing — has now
        // happened, so this is the one place the drawn link is settled.
        for pane in &mut self.panes {
            pane.app.settle_sync(now);
            pane.app.refresh_link();
            if pane.app.holding_sync_output(now) {
                continue;
            }
            let scale = desk.scale(pane.window).max(1);
            let damage = pane.app.take_damage();
            if damage == Damage::Nothing {
                continue;
            }
            let controls = pane.app.controls_revision(pane.appearance_stamp);
            let text_stamp = pane.app.text_state_stamp();
            let look_only = pane.last_controls_revision == Some(controls)
                && pane.last_text_stamp == Some(text_stamp);
            pane.last_controls_revision = Some(controls);
            pane.last_text_stamp = Some(text_stamp);
            match damage {
                Damage::Nothing => {}
                Damage::Area(area) => {
                    let logical = Damage::Area(in_logical(area, scale));
                    if look_only {
                        desk.damage_look(pane.window, logical);
                    } else {
                        desk.damage(pane.window, logical);
                    }
                }
                Damage::Everything => {
                    if look_only {
                        desk.damage_look(pane.window, Damage::Everything);
                    } else {
                        desk.redraw(pane.window);
                    }
                }
            }
        }
    }

    fn close_requested(&mut self, _: &mut Desk<Self>, window: WindowId) {
        // Delegates compositor close requests (title bar, Alt+F4, switcher) to
        // `request_close_window()` so running programs trigger a confirmation prompt instead of
        // immediate close.
        if let Some(pane) = self.pane_mut(window) {
            pane.app.request_close_window();
        }
    }

    fn window_closed(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        let Some(index) = self.index_of(window) else {
            return;
        };
        // Letting the window's terminal go is what ends it: the shells in its
        // tabs, and the pseudoterminals those shells are talking through, all
        // end with it.
        let pane = self.panes.remove(index);
        drop(pane);
        if self.drag.as_ref().is_some_and(|drag| drag.from == window) {
            self.drag = None;
        }
        if self.file_drop.is_some_and(|(w, _)| w == window) {
            self.file_drop = None;
        }
        // A tab on its way here has nowhere left to go: dropping its drop's
        // completion tells the SeedTerm it came from that it never left.
        if let Some(handoffs) = self.handoffs.as_mut() {
            handoffs
                .fetching
                .retain(|fetching| fetching.window != window);
            if handoffs
                .dropping
                .is_some_and(|(dropped_on, _)| dropped_on == window)
            {
                handoffs.dropping = None;
            }
        }
        self.launches.retain(|(asked, _)| *asked != window);
        // Its openers carry on and are still reaped; only their answers have
        // nowhere left to go.
        self.opening.retain_mut(|opening| {
            if opening.window != window {
                return true;
            }
            if let Some(token) = opening.watch.take() {
                desk.handle().remove(token);
            }
            false
        });
        self.watch_close_checks(desk);
        self.watch_starts(desk);
        self.watch_shells(desk);
        self.watch_searches(desk);
    }

    fn pasted(&mut self, _: &mut Desk<Self>, pasted: Result<Received, PasteFailure>) {
        self.paste(pasted);
    }

    fn drag_over(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        x: f64,
        y: f64,
        offered: &[String],
    ) -> Option<DropWish> {
        let index = self.index_of(window)?;
        let ours = self.drag.is_some() && offered.iter().any(|mime| mime == own_carried_tab_mime());
        if ours {
            if !self.panes[index].app.takes_a_carried_tab() {
                // A window standing on a question takes nothing in. Refusing
                // ends the drag over nothing, so the tab gets a window of its
                // own rather than joining one that may be about to close.
                return None;
            }
            let scale = f64::from(desk.scale(window).max(1));
            if self.panes[index].app.tab_carried_over(x * scale, y * scale) {
                desk.redraw(window);
            }
            return Some(DropWish::moving(own_carried_tab_mime()));
        }
        if self.handoffs.is_some() && offered.iter().any(|mime| mime == tab_handoff::HANDOFF_MIME) {
            if !self.panes[index].app.takes_a_carried_tab() {
                return None;
            }
            let scale = f64::from(desk.scale(window).max(1));
            if self.panes[index].app.tab_carried_over(x * scale, y * scale) {
                desk.redraw(window);
            }
            return Some(DropWish::moving(tab_handoff::HANDOFF_MIME));
        }
        if offered.iter().any(|mime| mime == CARRIED_TAB_MIME) {
            // Accepted only to show a refusal reason on drop, so no drop mark is drawn.
            return Some(DropWish::moving(CARRIED_TAB_MIME));
        }
        if self.panes[index].app.takes_dropped_files() {
            if let Some(wish) =
                DropWish::copy_of(seeddesk_app_ui::file_exchange::FILE_LIST_CONTENT, offered)
            {
                return Some(wish);
            }
        }
        None
    }

    fn drag_left(&mut self, desk: &mut Desk<Self>, _: WindowId) -> bool {
        for pane in &mut self.panes {
            if pane.app.tab_carried_away() {
                desk.redraw(pane.window);
            }
        }
        false
    }

    /// Handles drops on a window: in-process tab drags move the live shell directly and reply
    /// `Taken` without reading drag bytes; cross-process drags fetch via `HANDOFF_MIME`; file
    /// drops read `text/uri-list` and quote local paths into the active tab.
    fn drop_here(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        x: f64,
        y: f64,
        offered: &[String],
        _: DndAction,
    ) -> DropTaking {
        if self.drag.is_some() {
            self.land_carried_tab(desk, window, x, y);
            return DropTaking::Taken;
        }
        let handoff = offered.iter().any(|mime| mime == tab_handoff::HANDOFF_MIME);
        if handoff && self.handoffs.is_some() {
            let Some(index) = self.index_of(window) else {
                return DropTaking::Refused;
            };
            let scale = f64::from(desk.scale(window).max(1));
            let before = self.panes[index].app.drop_index(x * scale, y * scale);
            if let Some(handoffs) = self.handoffs.as_mut() {
                handoffs.dropping = Some((window, before));
            }
            self.file_drop = None;
            return DropTaking::Read(HANDOFF_WANT);
        }
        if offered.iter().any(|mime| mime == CARRIED_TAB_MIME) {
            self.refuse_another_seedterms_tab(
                window,
                if handoff { NO_RENDEZVOUS } else { OLD_SEEDTERM },
            );
            return DropTaking::Taken;
        }
        if seeddesk_app_ui::file_exchange::FILE_LIST_CONTENT
            .choose(offered)
            .is_some()
        {
            if let Some(index) = self.index_of(window) {
                if self.panes[index].app.takes_dropped_files() {
                    if let Some(tab_id) = self.panes[index].app.tab().map(|tab| tab.id) {
                        self.file_drop = Some((window, tab_id));
                        return DropTaking::Read(seeddesk_app_ui::file_exchange::FILE_LIST_CONTENT);
                    }
                }
            }
        }
        DropTaking::Refused
    }

    fn receive_drop_with_completion(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        _: DndAction,
        dropped: Result<Received, PasteFailure>,
        completion: DropCompletion,
    ) {
        if let Some((_, tab_id)) = self.file_drop.take().filter(|(w, _)| *w == window) {
            match dropped {
                Ok(received) => {
                    if let Some(pane) = self.pane_mut(window) {
                        pane.app.close_menu();
                        let content = received.into_content();
                        pane.app
                            .insert_file_arguments(tab_id, content.format, content.content);
                        desk.redraw(window);
                        completion.finish(true);
                    } else {
                        completion.finish(false);
                    }
                }
                Err(failure) => {
                    completion.finish(false);
                    if let Some(pane) = self.pane_mut(window) {
                        pane.app.report_localized(
                            match failure {
                                PasteFailure::TooLong => {
                                    "There is not enough memory to insert those filenames."
                                }
                                _ => "Those dropped files could not be read.",
                            },
                            None,
                        );
                        desk.redraw(window);
                    }
                }
            }
            return;
        }
        let Some(handoffs) = self.handoffs.as_mut() else {
            completion.finish(false);
            return;
        };
        let before = handoffs
            .dropping
            .take()
            .filter(|(dropped_on, _)| *dropped_on == window)
            .map(|(_, before)| before);
        let name = dropped
            .ok()
            .filter(|received| received.format == tab_handoff::HANDOFF_MIME)
            .and_then(|received| String::from_utf8(received.bytes).ok());
        let (Some(before), Some(name)) = (before, name) else {
            completion.finish(false);
            if let Some(pane) = self.pane_mut(window) {
                pane.app.tab_carried_away();
                pane.app.report_localized(
                    "The tab could not move here: the drop did not say where it was.",
                    None,
                );
            }
            desk.redraw(window);
            return;
        };
        let key = handoffs.next_fetch;
        handoffs.next_fetch += 1;
        let rendezvous = handoffs.rendezvous.clone();
        let sender = handoffs.sender.clone();
        let spawned = std::thread::Builder::new()
            .name("seedterm-tab-fetch".to_owned())
            .spawn(move || {
                // Reading the screen back grows with the scrollback, so it
                // happens here rather than on the window's thread.
                let outcome = tab_handoff::fetch(&rendezvous, &name)
                    .map_err(|error| match tab_handoff::refusal(&error) {
                        Some(reason) => FetchError::Refused(reason.to_owned()),
                        None => FetchError::Failed(error.to_string()),
                    })
                    .and_then(|tab_handoff::Arrived { carried, receipt }| {
                        Ok(Box::new(Landing {
                            tab: crate::app::ArrivedTab::decode(&carried.tab)
                                .map_err(FetchError::Failed)?,
                            shell: carried.shell,
                            receipt,
                        }))
                    });
                let _ = sender.send(Handoff::Fetched { key, outcome });
            });
        match spawned {
            Ok(_) => handoffs.fetching.push(Fetching {
                key,
                window,
                before,
                completion,
            }),
            Err(error) => {
                completion.finish(false);
                if let Some(pane) = self.pane_mut(window) {
                    pane.app.tab_carried_away();
                    pane.app
                        .report_localized("The tab could not move here.", Some(error.to_string()));
                }
                desk.redraw(window);
            }
        }
    }

    fn paint_drag_icon(&mut self, frame: &mut Frame<'_>) {
        let Some(drag) = self.drag.as_ref() else {
            return;
        };
        let Some(pane) = self.pane(drag.from) else {
            return;
        };
        let Some(tab) = pane.app.tabs.iter().find(|tab| tab.id == drag.tab) else {
            return;
        };
        let (width, height, scale) = (frame.width(), frame.height(), frame.scale());
        paint::carried_tab(
            &mut paint::canvas(frame.pixels(), width, height),
            &pane.app.text,
            tab.title(),
            scale,
        );
    }

    fn drag_ended(&mut self, desk: &mut Desk<Self>, ended: DragEnd) {
        let outcome = match ended {
            // A carried tab that nothing took: dropped on the desktop or on
            // another program's window, and both mean a window of its own.
            DragEnd::Cancelled => DragOutcome::NothingTookIt,
            // On `DragEnd::Finished`, either the target already took the tab or another SeedTerm
            // accepted the drop only to show a refusal, so no tear-off window is created.
            DragEnd::Finished(_) => DragOutcome::LeaveItWhereItIs,
        };
        self.end_drag(desk, outcome);
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        window: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        self.pane(window)
            .and_then(|pane| inspect::payload(&pane.app, x, y))
    }

    fn inventory(
        &mut self,
        desk: &Desk<Self>,
        window: WindowId,
        max_nodes: u32,
    ) -> impl InventoryAnswer {
        let snapshot = desk.appearance().snapshot();
        let stamp = (
            snapshot.schema,
            snapshot.revision,
            desk.appearance().settling(),
        );
        self.pane_mut(window)
            .map(|pane| {
                pane.appearance_stamp = stamp;
                inspect::appearance_inventory(&pane.app, max_nodes, desk.appearance())
            })
            .filter(Inventory::is_available)
    }
}

/// Interprets a key press into `(Key, Option<text>)`, returning `None` if unhandled. With Control
/// held, reads `typed_text` from the keysym rather than the keymap's control character so `keys`
/// can encode the byte.
fn interpret(
    keysym: Keysym,
    utf8: Option<&str>,
    modifiers: KeyModifiers,
) -> Option<(Key, Option<String>)> {
    if let Some(key) = named_key(keysym) {
        return Some((key, None));
    }
    let typed = seeddesk_app_widgets::keys::typed_text(keysym.raw(), utf8, modifiers)?;
    Some((Key::Character, Some(typed)))
}

fn named_key(keysym: Keysym) -> Option<Key> {
    Some(match keysym {
        Keysym::Return => Key::Enter,
        Keysym::KP_Enter => Key::KeypadEnter,
        Keysym::BackSpace => Key::Backspace,
        Keysym::Tab | Keysym::ISO_Left_Tab => Key::Tab,
        Keysym::Escape => Key::Escape,
        Keysym::Up | Keysym::KP_Up => Key::Up,
        Keysym::Down | Keysym::KP_Down => Key::Down,
        Keysym::Left | Keysym::KP_Left => Key::Left,
        Keysym::Right | Keysym::KP_Right => Key::Right,
        Keysym::Home | Keysym::KP_Home => Key::Home,
        Keysym::End | Keysym::KP_End => Key::End,
        Keysym::Page_Up | Keysym::KP_Page_Up => Key::PageUp,
        Keysym::Page_Down | Keysym::KP_Page_Down => Key::PageDown,
        Keysym::Insert | Keysym::KP_Insert => Key::Insert,
        Keysym::Delete | Keysym::KP_Delete => Key::Delete,
        Keysym::F1 => Key::Function(1),
        Keysym::F2 => Key::Function(2),
        Keysym::F3 => Key::Function(3),
        Keysym::F4 => Key::Function(4),
        Keysym::F5 => Key::Function(5),
        Keysym::F6 => Key::Function(6),
        Keysym::F7 => Key::Function(7),
        Keysym::F8 => Key::Function(8),
        Keysym::F9 => Key::Function(9),
        Keysym::F10 => Key::Function(10),
        Keysym::F11 => Key::Function(11),
        Keysym::F12 => Key::Function(12),
        _ => return None,
    })
}

struct Opening {
    window: WindowId,
    address: String,
    pending: seeddesk_app_services::open_file::PendingOpen,
    watch: Option<RegistrationToken>,
}

#[cfg(test)]
mod tests {
    use super::{interpret, named_key, Key, KeyModifiers, Keysym, Want};
    pub(super) use crate::test_support::test_window as window;

    #[test]
    fn only_a_window_with_the_keyboard_wakes_to_turn_its_cursor_over() {
        use super::{Application, BLINK};
        let mut window = window();
        window.focus(true);
        assert_eq!(window.app().next_blink, Some(window.now() + BLINK));
        window.advance(BLINK);
        assert_eq!(
            window.app().next_blink,
            Some(window.now() + BLINK),
            "it turned over, and waits for the next turn"
        );
        window.focus(false);
        assert_eq!(window.app().next_blink, None, "an unfocused window sleeps");
        let now = window.now();
        window.with(|terminal, _| {
            assert_eq!(
                Application::wait(terminal, now),
                terminal.launches.wait(now)
            );
        });
    }

    #[test]
    fn held_output_keeps_the_loop_awake_until_the_bytes_are_drained() {
        use super::{Application, Duration};
        let mut window = window();
        // Unfocused, so the cursor's own turns wake nothing.
        window.focus(false);
        let now = window.now();
        window.with(|terminal, _| {
            let ordinary = terminal.launches.wait(now);
            assert_ne!(ordinary, Some(Duration::ZERO));
            terminal.panes[0].app.tabs[0].hold_output_for_test(b"held output");
            assert!(terminal.panes[0].app.tabs[0].has_output());
            assert_eq!(Application::wait(terminal, now), Some(Duration::ZERO));
            terminal.panes[0].app.poll_shells();
            assert!(!terminal.panes[0].app.tabs[0].has_output());
            assert_eq!(
                terminal.panes[0].app.tabs[0]
                    .screen
                    .line(0)
                    .unwrap()
                    .text(0, 11),
                "held output"
            );
            assert_eq!(
                Application::wait(terminal, now),
                terminal.launches.wait(now)
            );
            assert_eq!(Application::wait(terminal, now), ordinary);
        });
    }

    #[test]
    fn ended_visual_tabs_do_not_keep_ready_pty_sources() {
        use super::*;
        use std::os::unix::net::UnixStream;
        let calls = Rc::new(Cell::new(0));
        let mut window = window();
        let id = window.app().panes[0].app.tabs[0].id;
        window.with(|terminal, desk| {
            let (read, write) = UnixStream::pair().unwrap();
            drop(write);
            let count = Rc::clone(&calls);
            let token = desk
                .handle()
                .insert_source(
                    Generic::new(read, Interest::READ, Mode::Level),
                    move |_, _, _| {
                        count.set(count.get() + 1);
                        Ok(PostAction::Continue)
                    },
                )
                .unwrap();
            terminal.shells.push((id, token));
        });
        window.dispatch();
        assert_eq!(calls.get(), 0);
        assert!(window.app().shells.is_empty());
        assert_eq!(window.app().panes[0].app.tabs[0].id, id);
    }

    /// Two SeedTerms sharing one place for carried tabs, as two launches
    /// from the desktop do; each is a window of its own, as in two
    /// processes, here in one.
    fn two_seedterms(
        rendezvous: &std::path::Path,
    ) -> (
        seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
        seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
    ) {
        let mut pair = [window(), window()];
        for seedterm in &mut pair {
            seedterm.with(|terminal, _| {
                let mut handoffs = super::Handoffs::new(rendezvous.to_path_buf()).unwrap();
                handoffs.lend = std::sync::Arc::new(|| None);
                terminal.handoffs = Some(handoffs);
            });
        }
        let [source, target] = pair;
        (source, target)
    }

    fn carry_a_running_tab(
        source: &mut seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
    ) -> u64 {
        use std::ffi::OsString;
        let id = source.with(|terminal, _| {
            let app = &mut terminal.panes[0].app;
            app.open_detached_tab();
            let pty = crate::pty::Pty::open_command(
                80,
                24,
                Some(std::path::Path::new("/")),
                &[OsString::from("/bin/cat")],
            )
            .unwrap();
            let tab = app.tabs.last_mut().unwrap();
            tab.run_for_test(pty);
            tab.screen.feed(b"written before the move");
            tab.id
        });
        source.dispatch();
        carry_out(source, 1);
        id
    }

    fn carry_out(
        source: &mut seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
        index: usize,
    ) {
        let area = crate::layout::compute(&source.app().panes[0].app)
            .tabs
            .slots[index]
            .area;
        let (x, y) = (f64::from(area.x) + 4.0, f64::from(area.centre_y()));
        source.move_to(x, y).press(super::BTN_LEFT);
        source.move_to(x + 40.0, y + 80.0).dispatch();
        assert!(source.carried().is_some(), "the tab is being carried");
    }

    fn drop_on(
        source: &seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
        target: &mut seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
    ) {
        use super::{tab_handoff::HANDOFF_MIME, DndAction, DropTaking, CARRIED_TAB_MIME};
        let (_, drag) = source.carried().unwrap();
        let payloads: Vec<(String, Vec<u8>)> = [HANDOFF_MIME, CARRIED_TAB_MIME]
            .into_iter()
            .map(|format| (format.to_owned(), drag.payload(format).unwrap().to_vec()))
            .collect();
        let formats: Vec<&str> = payloads.iter().map(|(format, _)| format.as_str()).collect();
        let wish = target
            .drag_over(30.0, 10.0, &formats)
            .expect("the tab can land here");
        assert_eq!(wish.format, HANDOFF_MIME);
        assert!(matches!(
            target.drop_at(30.0, 10.0, payloads, DndAction::Move),
            DropTaking::Read(_)
        ));
        // What the drop carried reaches the window on the loop's next turn.
        target.turn();
        assert_eq!(
            target.app().handoffs.as_ref().unwrap().fetching.len(),
            1,
            "the target went to fetch the tab"
        );
    }

    fn when_ready(
        window: &mut seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
        fd: impl Fn(&super::Terminal) -> std::os::fd::OwnedFd,
    ) {
        let fd = fd(window.app());
        seeddesk_wait::ready(
            &fd,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever,
        )
        .unwrap();
        window.dispatch();
    }

    fn offer(terminal: &super::Terminal) -> std::os::fd::OwnedFd {
        use std::os::fd::AsFd;
        let handoffs = terminal.handoffs.as_ref().unwrap();
        handoffs
            .offer
            .as_ref()
            .unwrap()
            .0
            .as_fd()
            .try_clone_to_owned()
            .unwrap()
    }

    fn answers(terminal: &super::Terminal) -> std::os::fd::OwnedFd {
        use std::os::fd::AsFd;
        let handoffs = terminal.handoffs.as_ref().unwrap();
        handoffs.receiver.as_fd().try_clone_to_owned().unwrap()
    }

    #[test]
    fn a_tab_dropped_on_another_seedterms_window_moves_there_with_its_shell_running() {
        use super::DndAction;
        let directory = seeddesk_app_storage::test_support::Directory::new("seedterm-handoff");
        let (mut source, mut target) = two_seedterms(&directory.path);
        let carried = carry_a_running_tab(&mut source);
        drop_on(&source, &mut target);

        when_ready(&mut source, offer);
        {
            let tab = source.app().panes[0]
                .app
                .tabs
                .iter()
                .find(|tab| tab.id == carried);
            assert!(
                tab.is_some_and(|tab| tab.leaving),
                "it left before it was taken"
            );
        }
        when_ready(&mut target, answers);
        assert_eq!(
            target.drop_adopted(),
            Some(true),
            "the drop finished once adopted"
        );
        when_ready(&mut source, answers);
        source.end_carried(Some(DndAction::Move));

        let app = &source.app().panes[0].app;
        assert_eq!(app.tabs.len(), 1, "the source let the tab go");
        assert!(app.tabs.iter().all(|tab| tab.id != carried));
        let app = &target.app().panes[0].app;
        assert_eq!(
            app.tabs.len(),
            2,
            "the target has its own tab and the carried one"
        );
        let arrived = &app.tabs[app.active];
        assert!(
            arrived.master().is_some(),
            "the carried tab is the one on show"
        );
        assert_eq!(
            arrived.screen.line(0).unwrap().text(0, 23),
            "written before the move",
            "the screen came with it"
        );

        let shown = target.app().panes[0].app.active;
        target.with(|terminal, _| terminal.panes[0].app.tabs[shown].send_for_test(b"over here\n"));
        loop {
            let app = &target.app().panes[0].app;
            let lines = (0..app.tabs[shown].screen.rows)
                .filter(|row| {
                    app.tabs[shown]
                        .screen
                        .line(*row)
                        .is_some_and(|line| line.text(0, line.columns()).contains("over here"))
                })
                .count();
            // The terminal's echo of the typing, and `cat`'s copy of it.
            if lines >= 2 {
                break;
            }
            when_ready(&mut target, |terminal| {
                terminal.panes[0].app.tabs[shown]
                    .master()
                    .expect("the carried shell runs")
                    .try_clone_to_owned()
                    .unwrap()
            });
        }
        let empty = std::fs::read_dir(&directory.path).unwrap().next().is_none();
        assert!(empty, "every offer is gone once its drag has ended");
    }

    #[track_caller]
    fn complete_handoff(
        source: &mut seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
        target: &mut seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
    ) {
        when_ready(source, offer);
        when_ready(target, answers);
        when_ready(source, answers);
        source.end_carried(Some(super::DndAction::Move));
    }

    /// Verifies that only the originating SeedTerm retains the shell's loan across multi-hop tab
    /// moves, intermediaries keep nothing, and only the currently showing window names the loan.
    #[test]
    fn a_carried_tabs_loan_follows_it_and_is_named_only_while_it_is_shown() {
        let directory = seeddesk_app_storage::test_support::Directory::new("seedterm-handoff");
        let (mut source, mut target) = two_seedterms(&directory.path);
        let (_, mut last) = two_seedterms(&directory.path);
        let (loan, mut lent) = super::Loan::for_test("the tab's loan");
        let held = std::sync::Mutex::new(Some(loan));
        source.with(|terminal, _| {
            terminal.handoffs.as_mut().unwrap().lend =
                std::sync::Arc::new(move || held.lock().unwrap().take());
        });
        let lent_again = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let noticed = std::sync::Arc::clone(&lent_again);
        target.with(|terminal, _| {
            terminal.handoffs.as_mut().unwrap().lend = std::sync::Arc::new(move || {
                noticed.store(true, std::sync::atomic::Ordering::SeqCst);
                None
            });
        });
        carry_a_running_tab(&mut source);
        source.turn();
        assert_eq!(source.hosted_content(), None, "its own tab is its own");
        drop_on(&source, &mut target);
        complete_handoff(&mut source, &mut target);
        source.turn();
        target.turn();
        assert_eq!(source.hosted_content(), None);
        assert_eq!(target.hosted_content(), Some("the tab's loan"));

        let carried = target.app().panes[0].app.active;
        target.with(|terminal, _| terminal.panes[0].app.active = 1 - carried);
        target.turn();
        assert_eq!(target.hosted_content(), None, "another tab is shown");
        target.with(|terminal, _| terminal.panes[0].app.active = carried);
        target.turn();
        assert_eq!(target.hosted_content(), Some("the tab's loan"));

        carry_out(&mut target, carried);
        drop_on(&target, &mut last);
        complete_handoff(&mut target, &mut last);
        target.turn();
        last.turn();
        assert_eq!(target.hosted_content(), None, "the tab moved on");
        assert_eq!(last.hosted_content(), Some("the tab's loan"));
        assert!(
            !lent_again.load(std::sync::atomic::Ordering::SeqCst),
            "a SeedTerm lent a shell it did not start"
        );

        // Closing it ends the shell, which its parent reaps before it gives
        // the loan up.
        last.with(|terminal, _| {
            let app = &mut terminal.panes[0].app;
            let id = app.tabs[app.active].id;
            drop(app.take_tab(id));
        });
        last.turn();
        assert_eq!(last.hosted_content(), None, "the tab closed");
        assert_eq!(std::io::Read::read(&mut lent, &mut [0]).unwrap(), 0);
    }

    #[test]
    fn a_tab_that_cannot_leave_yet_says_why_where_it_was_dropped_and_stays() {
        let directory = seeddesk_app_storage::test_support::Directory::new("seedterm-handoff");
        let (mut source, mut target) = two_seedterms(&directory.path);
        let carried = carry_a_running_tab(&mut source);
        // Its start failed: what Retry would start lives in this process.
        source.with(|terminal, _| {
            let tab = terminal.panes[0]
                .app
                .tabs
                .iter_mut()
                .find(|tab| tab.id == carried)
                .unwrap();
            tab.trouble = Some("The shell could not be started.".to_owned());
        });
        drop_on(&source, &mut target);
        when_ready(&mut source, offer);
        when_ready(&mut target, answers);
        assert_eq!(target.drop_adopted(), Some(false));
        source.end_carried(None);

        assert_eq!(source.app().panes.len(), 1, "it got no window of its own");
        assert_eq!(source.app().panes[0].app.tabs.len(), 2, "it stayed");
        assert_eq!(target.app().panes[0].app.tabs.len(), 1);
        let said = target.app().panes[0].app.status.text();
        assert!(said.contains("stays in its own SeedTerm"), "{said}");
    }

    #[test]
    fn a_tab_whose_new_seedterm_never_takes_it_stays_where_it_was_and_keeps_running() {
        let directory = seeddesk_app_storage::test_support::Directory::new("seedterm-handoff");
        let (mut source, mut target) = two_seedterms(&directory.path);
        let carried = carry_a_running_tab(&mut source);
        drop_on(&source, &mut target);
        // The window the tab was dropped on is gone before the tab arrives.
        target.with(|terminal, _| terminal.handoffs.as_mut().unwrap().fetching.clear());
        assert_eq!(target.drop_adopted(), Some(false));

        when_ready(&mut source, offer);
        when_ready(&mut target, answers);
        when_ready(&mut source, answers);
        source.end_carried(None);

        let app = &source.app().panes[0].app;
        assert_eq!(
            app.tabs.len(),
            2,
            "the tab never left, and got no window of its own"
        );
        let tab = app.tabs.iter().find(|tab| tab.id == carried).unwrap();
        assert!(!tab.leaving, "it is read and written here again");
        assert!(tab.master().is_some(), "its shell still runs");
        assert_eq!(target.app().panes[0].app.tabs.len(), 1);
    }

    #[test]
    fn the_named_keys_are_the_ones_the_window_answers() {
        assert_eq!(named_key(Keysym::Return), Some(Key::Enter));
        assert_eq!(named_key(Keysym::KP_Enter), Some(Key::KeypadEnter));
        assert_eq!(named_key(Keysym::ISO_Left_Tab), Some(Key::Tab));
        assert_eq!(named_key(Keysym::Page_Down), Some(Key::PageDown));
        assert_eq!(named_key(Keysym::F7), Some(Key::Function(7)));
        assert_eq!(named_key(Keysym::F12), Some(Key::Function(12)));
        assert_eq!(
            named_key(Keysym::a),
            None,
            "a letter is a letter, not a named key"
        );
    }

    #[test]
    fn a_named_key_is_never_confused_with_the_text_it_would_type() {
        // Return types a carriage return and Escape an escape; reading either
        // as text would send it twice, or the wrong one.
        assert_eq!(
            interpret(Keysym::Return, Some("\r"), KeyModifiers::default()),
            Some((Key::Enter, None))
        );
        assert_eq!(
            interpret(Keysym::Escape, Some("\u{1b}"), KeyModifiers::default()),
            Some((Key::Escape, None))
        );
        assert_eq!(
            interpret(Keysym::a, Some("a"), KeyModifiers::default()),
            Some((Key::Character, Some("a".to_owned())))
        );
        assert_eq!(
            interpret(Keysym::Shift_L, None, KeyModifiers::default()),
            None
        );
    }

    #[test]
    fn clipboard_text_keeps_seedterms_preference_order() {
        let offered = vec![
            "text/html".to_owned(),
            "text/plain".to_owned(),
            "text/plain;charset=utf-8".to_owned(),
        ];
        assert_eq!(
            Want::LARGE_TEXT.choose(&offered),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(
            Want::LARGE_TEXT.choose(&["text/html".to_owned()]),
            None,
            "a terminal pastes text and nothing else"
        );
    }

    #[test]
    fn configured_russian_control_chords_reach_the_terminal_encoder_as_exact_bytes() {
        use super::{shell, Application, Modifiers};
        use seeddesk_app_widgets::keys::{
            self as common_keys,
            test::{xkb, US_RU},
        };
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = xkb::Keymap::new_from_string(
            &context,
            US_RU.into(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap();
        let mut state = xkb::State::new(&map);
        let ctrl = 1 << map.mod_get_index(xkb::MOD_NAME_CTRL);
        state.update_mask(ctrl, 0, 0, 0, 0, 1);
        let mut window = window();
        let id = window.window();
        window.with(|terminal, desk| {
            terminal.panes[0].app.tabs[0].capture_input();
            for (name, expected) in [("COPY", b'c'), ("BRKT", b'[')] {
                let code = map.key_by_name(name).unwrap();
                let active = state.key_get_one_sym(code);
                let utf8 = state.key_get_utf8(code);
                let modifiers = KeyModifiers {
                    control: true,
                    ..Default::default()
                };
                let command =
                    common_keys::command_keysym(&state, code.raw() - 8, active.raw(), modifiers);
                assert_eq!(command, u32::from(expected));
                let event = shell::KeyEvent {
                    time: 1,
                    raw_code: code.raw() - 8,
                    keysym: active,
                    utf8: Some(utf8.clone()),
                };
                let key = shell::Key {
                    event: &event,
                    command: Some(command),
                    modifiers,
                    seat: Modifiers {
                        ctrl: true,
                        ..Default::default()
                    },
                    repeat: false,
                };
                terminal.key(desk, id, &key);
                if name == "COPY" {
                    assert_eq!(terminal.panes[0].app.tabs[0].captured_input(), &[0x03]);
                }
                assert_eq!(state.key_get_one_sym(code), active);
                assert_eq!(state.key_get_utf8(code), utf8);
            }
            assert_eq!(
                terminal.panes[0].app.tabs[0].captured_input(),
                &[0x03, 0x1b]
            );
            state.update_mask(0, 0, 0, 0, 0, 1);
            let code = map.key_by_name("COPY").unwrap();
            let active = state.key_get_one_sym(code);
            let modifiers = KeyModifiers::default();
            let command =
                common_keys::command_keysym(&state, code.raw() - 8, active.raw(), modifiers);
            let event = shell::KeyEvent {
                time: 2,
                raw_code: code.raw() - 8,
                keysym: active,
                utf8: Some(state.key_get_utf8(code)),
            };
            let key = shell::Key {
                event: &event,
                command: Some(command),
                modifiers,
                seat: Modifiers::default(),
                repeat: false,
            };
            terminal.key(desk, id, &key);
            let mut expected = vec![0x03, 0x1b];
            expected.extend_from_slice("с".as_bytes());
            assert_eq!(terminal.panes[0].app.tabs[0].captured_input(), expected);
        });
    }

    #[test]
    fn ctrl_shift_n_opens_a_second_window() {
        use super::{shell, Application, Modifiers};
        let mut window = window();
        let id = window.window();
        window.with(|terminal, desk| {
            let event = shell::KeyEvent {
                time: 1,
                raw_code: 0,
                keysym: Keysym::N,
                utf8: None,
            };
            let key = shell::Key {
                event: &event,
                command: Some(Keysym::N.raw()),
                modifiers: KeyModifiers {
                    control: true,
                    shift: true,
                    ..Default::default()
                },
                seat: Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                repeat: false,
            };
            terminal.key(desk, id, &key);
        });
        window.turn();
        assert_eq!(window.app().panes.len(), 2);
        assert_eq!(window.app().panes[1].app.tabs.len(), 1);
    }

    #[test]
    fn unicode_input_shows_preedit_and_clears_on_commit_or_cancel() {
        use super::{shell, Application, Modifiers};
        let mut window = window();
        let id = window.window();
        let press = |window: &mut seeddesk_app_window::shell::test::TestWindow<super::Terminal>,
                     keysym: Keysym,
                     utf8: Option<&str>,
                     modifiers: KeyModifiers| {
            window.with(|terminal, desk| {
                let event = shell::KeyEvent {
                    time: 1,
                    raw_code: 0,
                    keysym,
                    utf8: utf8.map(str::to_owned),
                };
                let key = shell::Key {
                    event: &event,
                    command: Some(keysym.raw()),
                    modifiers,
                    seat: Modifiers {
                        ctrl: modifiers.control,
                        shift: modifiers.shift,
                        alt: modifiers.alt,
                        logo: modifiers.logo,
                        ..Default::default()
                    },
                    repeat: false,
                };
                terminal.key(desk, id, &key);
            });
        };
        window.with(|terminal, _| terminal.panes[0].app.tabs[0].capture_input());
        let ctrl_shift = KeyModifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        press(&mut window, Keysym::U, None, ctrl_shift);
        assert_eq!(
            window.app().panes[0].app.unicode_preedit.as_deref(),
            Some("u")
        );
        for (sym, ch) in [
            (Keysym::_2, "2"),
            (Keysym::_6, "6"),
            (Keysym::_0, "0"),
            (Keysym::_3, "3"),
        ] {
            press(&mut window, sym, Some(ch), KeyModifiers::default());
        }
        assert_eq!(
            window.app().panes[0].app.unicode_preedit.as_deref(),
            Some("u2603")
        );
        press(
            &mut window,
            Keysym::Return,
            Some("\r"),
            KeyModifiers::default(),
        );
        assert_eq!(window.app().panes[0].app.unicode_preedit, None);
        assert_eq!(
            window.app().panes[0].app.tabs[0].captured_input(),
            "☃".as_bytes()
        );

        press(&mut window, Keysym::U, None, ctrl_shift);
        press(&mut window, Keysym::a, Some("a"), KeyModifiers::default());
        assert_eq!(
            window.app().panes[0].app.unicode_preedit.as_deref(),
            Some("ua")
        );
        press(&mut window, Keysym::Escape, None, KeyModifiers::default());
        assert_eq!(window.app().panes[0].app.unicode_preedit, None);
        assert_eq!(
            window.app().panes[0].app.tabs[0].captured_input(),
            "☃".as_bytes()
        );
    }

    #[test]
    fn synchronized_output_defers_damage_until_end_sequence_or_timeout() {
        let mut window = window();
        window.turn();
        let before = window.painted();
        window.with(|terminal, _| {
            terminal.panes[0].app.tabs[0]
                .screen
                .feed(b"\x1b[?2026hpartial");
            terminal.panes[0].app.output_changed = true;
        });
        window.turn();
        assert_eq!(
            window.painted(),
            before,
            "partial synchronized frame must not paint before end sequence or timeout"
        );
        let now = window.now();
        assert!(window.app().panes[0].app.holding_sync_output(now));
        let wait = window.app().panes[0]
            .app
            .sync_output_wait(now)
            .expect("synchronized output arms a safety timeout");
        assert!(wait <= std::time::Duration::from_millis(150));
        window.with(|terminal, _| {
            terminal.panes[0].app.tabs[0]
                .screen
                .feed(b" frame\x1b[?2026l");
            terminal.panes[0].app.output_changed = true;
        });
        window.turn();
        assert!(!window.app().panes[0].app.holding_sync_output(window.now()));
        assert!(
            window.painted() > before,
            "ending synchronized output must flush the deferred frame"
        );

        // A stalled producer that never sends ?2026l still flushes after the safety timeout.
        let before_timeout = window.painted();
        window.with(|terminal, _| {
            terminal.panes[0].app.tabs[0]
                .screen
                .feed(b"\x1b[?2026hstalled");
            terminal.panes[0].app.output_changed = true;
        });
        window.turn();
        assert_eq!(window.painted(), before_timeout);
        window.advance(std::time::Duration::from_millis(160));
        assert!(
            window.painted() > before_timeout,
            "synchronized output safety timeout must flush the stalled frame"
        );
    }

    #[test]
    fn dropping_local_files_quotes_paths_into_active_tab_as_copy_not_move() {
        use super::{DndAction, DropTaking};
        use seeddesk_app_ui::file_exchange::URI_LIST;

        let mut window = window();
        window.with(|terminal, _| terminal.panes[0].app.tabs[0].capture_input());
        window.turn();

        let wish = window
            .drag_over(80.0, 80.0, &[URI_LIST])
            .expect("SeedTerm accepts text/uri-list file drops");
        assert_eq!(wish.format, URI_LIST);
        assert_eq!(wish.preferred, DndAction::Copy);

        let payload = b"file:///tmp/hello%20world.txt\r\nfile:///tmp/it's.rs\r\n".to_vec();
        assert!(matches!(
            window.drop_at(
                80.0,
                80.0,
                vec![(URI_LIST.to_owned(), payload)],
                DndAction::Copy
            ),
            DropTaking::Read(_)
        ));
        window.turn();
        assert_eq!(window.drop_adopted(), Some(true));

        // Wait for the background path-quoting task to finish and flush into captured_input.
        let fd = window.app().panes[0].app.tabs[0]
            .pending_fd()
            .map(|fd| fd.try_clone_to_owned().unwrap());
        if let Some(fd) = fd {
            let _ = seeddesk_wait::ready(
                &fd,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever,
            );
        }
        window.turn();
        window.with(|terminal, _| terminal.panes[0].app.flush_shells());
        assert_eq!(
            window.app().panes[0].app.tabs[0].captured_input(),
            b"'/tmp/hello world.txt' '/tmp/it'\\''s.rs'"
        );
    }

    #[test]
    fn menu_key_and_right_click_open_context_menu_and_move_tab_to_new_window() {
        use super::{shell, Application, Modifiers, BTN_RIGHT};
        let mut window = window();
        let id = window.window();
        window.with(|terminal, _| terminal.panes[0].app.open_detached_tab());
        window.turn();
        assert_eq!(window.app().panes[0].app.tabs.len(), 2);

        // Right-clicking tab 1 opens the tab context menu and Move to new window detaches it.
        let slot = crate::layout::compute(&window.app().panes[0].app)
            .tabs
            .slots[1]
            .area;
        window
            .move_to(f64::from(slot.centre_x()), f64::from(slot.centre_y()))
            .press(BTN_RIGHT)
            .release(BTN_RIGHT);
        assert!(window.app().panes[0].app.menu.is_some());
        let laid = crate::layout::compute(&window.app().panes[0].app)
            .menu
            .expect("tab context menu");
        let move_idx = laid
            .rows
            .iter()
            .position(|row| {
                row.item()
                    .is_some_and(|item| item.action == crate::app::MenuAction::MoveTabToNewWindow)
            })
            .expect("Move to new window item");
        let item_rect = laid.device.rows[move_idx];
        window.click(
            f64::from(item_rect.centre_x()),
            f64::from(item_rect.centre_y()),
        );
        window.turn();
        assert_eq!(window.app().panes.len(), 2);
        assert_eq!(window.app().panes[0].app.tabs.len(), 1);
        assert_eq!(window.app().panes[1].app.tabs.len(), 1);

        // Menu key toggles the grid context menu on and off.
        window.with(|terminal, desk| {
            let event = shell::KeyEvent {
                time: 1,
                raw_code: 0,
                keysym: Keysym::Menu,
                utf8: None,
            };
            let key = shell::Key {
                event: &event,
                command: Some(Keysym::Menu.raw()),
                modifiers: KeyModifiers::default(),
                seat: Modifiers::default(),
                repeat: false,
            };
            terminal.key(desk, id, &key);
        });
        assert!(window.app().panes[0].app.menu.is_some());
    }

    #[test]
    fn visual_bell_runs_on_shell_clock_and_respects_reduced_motion() {
        use super::FLASH;
        use seeddesk_ui::appearance::{self, Snapshot};
        use std::time::Duration;
        let previous = appearance::current();
        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(previous);
        appearance::adopt(Snapshot::default());

        let mut window = window();
        window.with(|terminal, _| {
            terminal.panes[0].app.tabs[0].screen.feed(b"\x07");
            terminal.panes[0].app.poll_shells();
        });
        window.turn();
        assert!(window.app().panes[0].app.flash);
        assert!(window.app().panes[0].flash_until.is_some());

        // Still flashing just before FLASH elapses, ended once FLASH arrives.
        window.advance(FLASH - Duration::from_millis(10));
        assert!(window.app().panes[0].app.flash);
        window.advance(Duration::from_millis(15));
        assert!(!window.app().panes[0].app.flash);
        assert!(window.app().panes[0].flash_until.is_none());

        // Reduced motion suppresses the flashing overlay while keeping background tab marks.
        let mut reduced = Snapshot::default();
        reduced.preferences.reduced_motion = true;
        appearance::adopt(reduced);
        window.with(|terminal, _| {
            let app = &mut terminal.panes[0].app;
            app.open_detached_tab();
            app.select_tab(0);
            app.tabs[0].screen.feed(b"\x07");
            app.tabs[1].screen.feed(b"\x07");
            app.poll_shells();
        });
        window.turn();
        assert!(!window.app().panes[0].app.flash);
        assert!(window.app().panes[0].flash_until.is_none());
        assert!(window.app().panes[0].app.tabs[1].rang);
    }

    #[test]
    fn focus_geometry_tracks_cursor_scrollback_search_menu_and_confirm() {
        use super::Application;
        let mut window = window();
        let id = window.window();
        window.set_scale(2).resize(640, 400).focus(true).turn();

        let initial = window.app().focus_geometry(id).expect("terminal cursor");
        assert!(initial.valid());
        assert!(initial.target.starts_with("terminal-tab-"));
        let r0 = initial.rectangle.expect("visible cursor cell");

        // Moving the cursor moves the reported logical focus rectangle.
        window.with(|terminal, _| {
            terminal.panes[0].app.tabs[0].screen.feed(b"hello");
        });
        let moved = window.app().focus_geometry(id).expect("moved cursor");
        let r1 = moved.rectangle.expect("visible moved cursor");
        assert!(r1.x > r0.x);

        // Scrolling into scrollback reports offscreen instead of a stale cell.
        window.with(|terminal, _| {
            let screen = &mut terminal.panes[0].app.tabs[0].screen;
            for _ in 0..80 {
                screen.feed(b"scrollback\r\n");
            }
            screen.scroll_view(10);
        });
        let scrolled = window.app().focus_geometry(id).expect("scrolled terminal");
        assert!(scrolled.valid() && scrolled.offscreen && scrolled.rectangle.is_none());

        // Focusing Find reports the logical search field.
        window.with(|terminal, _| {
            terminal.panes[0].app.open_search();
        });
        let search = window.app().focus_geometry(id).expect("search field");
        assert!(search.valid() && search.target.starts_with("field-"));
        assert!(search.rectangle.is_some());

        // Opening the keyboard context menu reports the highlighted menu item.
        window.with(|terminal, _| {
            terminal.panes[0].app.open_keyboard_menu();
        });
        let menu = window.app().focus_geometry(id).expect("context menu");
        assert!(menu.valid() && menu.target.starts_with("context-menu-item-"));
        assert!(menu.rectangle.is_some());

        // Opening a modal close confirmation overrides everything behind it.
        window.with(|terminal, _| {
            let app = &mut terminal.panes[0].app;
            app.tabs[0].pretend_running = Some("vim".into());
            app.request_close_window();
        });
        let confirm = window.app().focus_geometry(id).expect("confirm dialog");
        assert!(confirm.valid() && confirm.target == "confirm-dialog");
        assert!(confirm.rectangle.is_some());
    }

    #[test]
    fn accessibility_controls_revision_skips_look_only_changes_and_matches_inventory() {
        use super::{Application, Terminal, BLINK};
        let mut window = window();
        let id = window.window();
        window.focus(true).turn();

        let snapshot = |window: &mut seeddesk_app_window::shell::test::TestWindow<Terminal>| {
            let mut result = None;
            window.with(|terminal, desk| {
                let rev = terminal
                    .accessibility_controls_revision(id)
                    .expect("controls revision");
                let inv = serde_json::to_value(crate::inspect::appearance_inventory(
                    &terminal.panes[0].app,
                    128,
                    desk.appearance(),
                ))
                .expect("serializable inventory");
                result = Some((rev, inv));
            });
            result.unwrap()
        };

        let (rev0, inv0) = snapshot(&mut window);

        // Cursor blink and in-screen text edits keep controls revision and inventory identical.
        window.advance(BLINK);
        window.with(|terminal, _| {
            terminal.panes[0].app.tabs[0].screen.feed(b"typed text");
        });
        let (rev_blink, inv_blink) = snapshot(&mut window);
        assert_eq!(rev_blink, rev0);
        assert_eq!(inv_blink, inv0);

        // Structural changes (new tab, Find bar, modal dialog) bump the revision.
        window.with(|terminal, _| terminal.panes[0].app.open_detached_tab());
        window.turn();
        let (rev_tab, inv_tab) = snapshot(&mut window);
        assert_ne!(rev_tab, rev0);
        assert_ne!(inv_tab, inv0);

        window.with(|terminal, _| terminal.panes[0].app.open_search());
        window.turn();
        let (rev_search, inv_search) = snapshot(&mut window);
        assert_ne!(rev_search, rev_tab);
        assert_ne!(inv_search, inv_tab);
    }

    #[test]
    fn truncated_tab_tooltip_appears_after_hover_delay_and_dismisses_on_leave() {
        use seeddesk_app_widgets::tooltip;
        use std::time::Duration;
        let mut window = window();
        let long_title =
            "very-long-directory-name/subproject/feature-branch/deeply-nested-terminal-title";
        window.with(|terminal, _| {
            let app = &mut terminal.panes[0].app;
            app.tabs[0].screen.title = Some(long_title.to_owned());
            for _ in 0..4 {
                app.open_detached_tab();
            }
        });
        window.turn();

        let layout = crate::layout::compute(&window.app().panes[0].app);
        assert!(crate::layout::tab_title_truncated(
            &window.app().panes[0].app,
            &layout.tabs,
            0
        ));
        let slot = layout.tabs.slots[0].label;
        window.move_to(f64::from(slot.centre_x()), f64::from(slot.centre_y()));
        assert!(crate::layout::compute(&window.app().panes[0].app)
            .tab_tooltip
            .is_none());

        window.advance(tooltip::DELAY - Duration::from_millis(10));
        assert!(crate::layout::compute(&window.app().panes[0].app)
            .tab_tooltip
            .is_none());

        window.advance(Duration::from_millis(15));
        let shown = crate::layout::compute(&window.app().panes[0].app)
            .tab_tooltip
            .expect("truncated tab tooltip shown after delay");
        assert!(shown.lines.concat().contains("very-long-directory-name"));

        // Moving off the tab dismisses the tooltip.
        window.move_to(10.0, 200.0);
        assert!(crate::layout::compute(&window.app().panes[0].app)
            .tab_tooltip
            .is_none());
    }

    #[test]
    fn touchpad_pinch_zooms_text_size_and_restores_on_cancel() {
        use super::{Application, Pinch};
        let mut window = window();
        let id = window.window();
        let base = window.app().panes[0].app.text_size;

        window.with(|terminal, desk| {
            terminal.pinch(desk, id, &Pinch::Began { at: (100.0, 100.0) });
            assert!(terminal.pinch(
                desk,
                id,
                &Pinch::Moved {
                    scale: 1.4,
                    moved: (0.0, 0.0),
                },
            ));
            terminal.pinch(desk, id, &Pinch::Ended { cancelled: false });
        });
        let zoomed = window.app().panes[0].app.text_size;
        assert!(
            zoomed > base,
            "pinch out enlarged font ({base} -> {zoomed})"
        );

        window.with(|terminal, desk| {
            terminal.pinch(desk, id, &Pinch::Began { at: (100.0, 100.0) });
            assert!(terminal.pinch(
                desk,
                id,
                &Pinch::Moved {
                    scale: 0.6,
                    moved: (0.0, 0.0),
                },
            ));
            assert!(terminal.panes[0].app.text_size < zoomed);
            assert!(terminal.pinch(desk, id, &Pinch::Ended { cancelled: true }));
        });
        assert_eq!(window.app().panes[0].app.text_size, zoomed);
    }
}

#[cfg(test)]
seeddesk_app_window::app_about_test!("icon.png");
