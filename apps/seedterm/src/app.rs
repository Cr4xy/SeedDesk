//! Renderer-independent window state; main.rs handles Wayland surfaces so behavior here is
//! unit-testable without a surface.

#[path = "composition.rs"]
mod composition;

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget_source;
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use seeddesk_app_drawing::text::Text;
use seeddesk_app_widgets::find_bar::{self, Asked, Toward};
use seeddesk_app_widgets::menu;
use seeddesk_app_widgets::status_line::{Status, Words};
use seeddesk_app_widgets::tabs::{self, Part};
use seeddesk_app_widgets::tooltip;
use seeddesk_ui::{ButtonInteraction, ButtonState};

use crate::font::{CellMetrics, Fonts};
use crate::hyperlink::{self, Link};
use crate::keys::{self, Key, Modifiers};
use crate::layout::{self, Layout};
use crate::pty::Pty;
use crate::screen::{MouseTracking, Screen};
use crate::search::{Navigation, Search};
use crate::theme;

/// The most ordinary input and replies held for a shell that is not reading.
/// New ordinary input that will not fit is refused whole. Owned pastes are
/// paced separately without a fixed limit.
const MAX_PENDING_BYTES: usize = 1024 * 1024;

/// Per-turn work budget (1 unit per parsed byte or REP cell; fractional unit per bulk-edited cell).
/// Remaining output waits for the next turn; never a content limit.
const MAX_WORK_PER_TURN: usize = 512 * 1024;

pub const WHEEL_ROWS: isize = 3;

/// How long `DEC 2026` synchronized output may hold repaints before forcing a
/// frame if a misbehaving program never sends `\x1b[?2026l`.
const SYNC_OUTPUT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(150);

/// The characters a double-click counts as part of one word. Letters and
/// digits, and the punctuation that holds a path, a URL or a flag together —
/// double-clicking a filename should select the filename.
const WORD_CHARACTERS: &str = "_-./+~:@%=,#$?&";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    OfferClipboard,
    /// Ask for the clipboard's contents; they come back through
    /// [`App::pasted`].
    RequestPaste(PasteDestination),
    Bell,
    Retitle,
    /// Hand one web address to whatever this machine opens addresses with.
    /// Only [`hyperlink`] ever names one, so only `http` and `https` reach
    /// here.
    OpenLink(String),
    /// A tab has been picked up off the strip and is being carried. The
    /// Wayland half starts the drag that decides where it lands.
    DragTab(u64),
    /// Open another SeedTerm window starting in the active tab's directory.
    NewWindow,
    /// Detach an existing tab into a new SeedTerm window of its own.
    MoveTabToNewWindow(u64),
}

/// Where a clipboard request was made, independent of later focus changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteDestination {
    /// The tab on show when the paste was asked for. Hiding it retires the
    /// request, even if the tab is shown again before the text arrives.
    Tab(Held<u64>),
    /// Deliberate local filename insertion, separate from literal text Paste.
    FileArguments(u64),
    /// One opening of the search field; closing it retires that destination.
    Search(u64),
}

/// One destination an unfinished input was begun for, and which of its
/// lifetimes that was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held<S> {
    subject: S,
    epoch: u64,
}

/// Tracks current destination and monotonic change count so returning to a prior destination still
/// invalidates earlier in-flight requests.
#[derive(Clone, Copy, Debug)]
struct Lifetime<S> {
    current: Option<S>,
    epoch: u64,
}

impl<S> Default for Lifetime<S> {
    fn default() -> Self {
        Self {
            current: None,
            epoch: 0,
        }
    }
}

impl<S: Copy + PartialEq> Lifetime<S> {
    fn observe(&mut self, now: Option<S>) {
        if now != self.current {
            self.current = now;
            self.epoch = self.epoch.wrapping_add(1);
        }
    }

    fn hold(&self) -> Option<Held<S>> {
        self.current.map(|subject| Held {
            subject,
            epoch: self.epoch,
        })
    }

    fn holds(&self, held: Held<S>) -> bool {
        self.current == Some(held.subject) && self.epoch == held.epoch
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySubject {
    Tab(u64),
    Find(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    OpenLink,
    CopyLink,
    Copy,
    Paste,
    PasteFileNames,
    Find,
    ResetDisplay,
    NewTab,
    NewWindow,
    MoveTabToNewWindow,
    CloseOtherTabs,
    CloseTab,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuKind {
    Grid { link: Option<String> },
    Tab { tab_id: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenu {
    /// Logical-pixel anchor point where the menu opened.
    pub anchor: (i32, i32),
    pub kind: ContextMenuKind,
    pub highlighted: Option<usize>,
    pub pressed: Option<usize>,
    pub viewport: menu::Viewport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Tab(u64),
    CloseTab(u64),
    NewTab,
    /// A part of the search bar, the bar between its controls included.
    Search(find_bar::Part),
    Scrollbar,
    Grid,
    MenuItem(usize),
    MenuPanel,
    ConfirmClose,
    ConfirmKeep,
    Retry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetryOffer {
    Start(u64),
    Link(String),
}

impl Control {
    /// Whether this is a button, which is what decides both the hover tint and
    /// the pointing hand.
    const fn is_button(self) -> bool {
        matches!(
            self,
            Self::Tab(_)
                | Self::CloseTab(_)
                | Self::NewTab
                | Self::Search(
                    find_bar::Part::Earlier
                        | find_bar::Part::Later
                        | find_bar::Part::MatchCase
                        | find_bar::Part::WholeWord
                        | find_bar::Part::Close
                )
                | Self::ConfirmClose
                | Self::ConfirmKeep
                | Self::Retry
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grain {
    Character,
    Word,
    Line,
}

/// One end of a selection, named so that it survives the scrollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Spot {
    pub line: u64,
    pub column: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Spot,
    pub head: Spot,
    pub grain: Grain,
}

impl Selection {
    /// The two ends in reading order.
    #[must_use]
    pub fn ends(&self) -> (Spot, Spot) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// Whether one cell is inside the selection. The end column is exclusive,
    /// so a selection of nothing selects nothing.
    #[must_use]
    pub fn holds(&self, line: u64, column: usize) -> bool {
        let (start, end) = self.ends();
        let after_start = line > start.line || (line == start.line && column >= start.column);
        let before_end = line < end.line || (line == end.line && column < end.column);
        after_start && before_end
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        let (start, end) = self.ends();
        start == end
    }
}

/// Identifies Tab by stable ID rather than strip index because another tab's shell can exit while
/// the prompt is open; a vanished tab closes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseIntent {
    Tab(u64),
    OtherTabs(u64),
    Window,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirm {
    pub intent: CloseIntent,
    pub question: String,
    /// What is still running, under it.
    pub detail: String,
    question_message: Option<crate::locale::Description>,
    detail_message: Option<crate::locale::Description>,
}

enum Outgoing {
    Input { bytes: Vec<u8>, sent: usize },
    Paste(keys::PasteEncoder),
    Exact { bytes: Vec<u8>, sent: usize },
}
struct InputQueue {
    blocks: VecDeque<Outgoing>,
    ordinary: usize,
    write_left: usize,
    encode_left: usize,
}
impl Default for InputQueue {
    fn default() -> Self {
        Self {
            blocks: VecDeque::new(),
            ordinary: 0,
            write_left: MAX_PENDING_BYTES,
            encode_left: MAX_PENDING_BYTES,
        }
    }
}
impl InputQueue {
    /// Returns a zero-copy slice of queued input after `from` (pastes without bracketed-paste
    /// envelopes), capped at `limit` bytes on a whole-character boundary.
    fn waiting_after(&self, from: Shown, limit: usize) -> Option<(&[u8], Shown)> {
        let mut place = from;
        loop {
            let waiting: &[u8] = match self.blocks.get(place.block)? {
                Outgoing::Input { bytes, sent } | Outgoing::Exact { bytes, sent } => {
                    &bytes[(*sent).min(bytes.len())..]
                }
                Outgoing::Paste(encoder) => encoder.raw(),
            };
            let Some(rest) = waiting.get(place.at..).filter(|rest| !rest.is_empty()) else {
                place = Shown {
                    block: place.block + 1,
                    at: 0,
                };
                continue;
            };
            let mut end = rest.len().min(limit.max(1));
            if end < rest.len() {
                if let Err(error) = std::str::from_utf8(&rest[..end]) {
                    if error.error_len().is_none() {
                        end = if error.valid_up_to() > 0 {
                            error.valid_up_to()
                        } else {
                            // A character longer than the limit is still
                            // taken whole.
                            (end..=rest.len().min(end + 3))
                                .find(|&whole| std::str::from_utf8(&rest[..whole]).is_ok())
                                .unwrap_or(end)
                        };
                    }
                }
            }
            return Some((
                &rest[..end],
                Shown {
                    block: place.block,
                    at: place.at + end,
                },
            ));
        }
    }
    fn begin_turn(&mut self) {
        self.write_left = MAX_PENDING_BYTES;
        self.encode_left = MAX_PENDING_BYTES;
    }
    fn input(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > MAX_PENDING_BYTES.saturating_sub(self.ordinary) {
            return false;
        }
        let mut owned = Vec::new();
        if owned.try_reserve_exact(bytes.len()).is_err() || self.blocks.try_reserve(1).is_err() {
            return false;
        }
        owned.extend_from_slice(bytes);
        self.ordinary += bytes.len();
        self.blocks.push_back(Outgoing::Input {
            bytes: owned,
            sent: 0,
        });
        true
    }
    fn paste(&mut self, bytes: Vec<u8>, bracketed: bool) -> bool {
        let Ok(encoder) = keys::PasteEncoder::new(bytes, bracketed) else {
            return false;
        };
        if self.blocks.try_reserve(1).is_err() {
            return false;
        }
        self.blocks.push_back(Outgoing::Paste(encoder));
        true
    }
    fn exact(&mut self, mut bytes: Vec<u8>, bracketed: bool) -> bool {
        if self
            .blocks
            .try_reserve(if bracketed { 3 } else { 1 })
            .is_err()
        {
            return false;
        }
        if bracketed {
            if bytes.try_reserve(12).is_err() {
                return false;
            }
            // These syntax bytes contain no literal ESC, so the generated
            // filenames cannot terminate their own bracketed-paste envelope.
            drop(bytes.splice(0..0, b"\x1b[200~".iter().copied()));
            bytes.extend_from_slice(b"\x1b[201~");
        }
        self.blocks.push_back(Outgoing::Exact { bytes, sent: 0 });
        true
    }

    fn flush(&mut self, mut write: impl FnMut(&[u8]) -> std::io::Result<usize>) {
        while self.write_left > 0 {
            let Some(block) = self.blocks.front_mut() else {
                break;
            };
            let (bytes, sent, ordinary) = match block {
                Outgoing::Input { bytes, sent } => (bytes.as_slice(), sent, true),
                Outgoing::Exact { bytes, sent } => (bytes.as_slice(), sent, false),
                Outgoing::Paste(encoder) => {
                    if encoder.finished() {
                        self.blocks.pop_front();
                        continue;
                    }
                    if encoder.sent == encoder.bytes.len() && self.encode_left == 0 {
                        break;
                    }
                    self.encode_left = self
                        .encode_left
                        .saturating_sub(encoder.fill(self.encode_left));
                    if encoder.bytes.is_empty() {
                        if self.encode_left == 0 {
                            break;
                        }
                        continue;
                    }
                    (encoder.bytes.as_slice(), &mut encoder.sent, false)
                }
            };
            if *sent == bytes.len() {
                self.blocks.pop_front();
                continue;
            }
            let end = bytes.len().min(sent.saturating_add(self.write_left));
            match write(&bytes[*sent..end]) {
                Ok(0) => break,
                Ok(n) => {
                    let n = n.min(end - *sent);
                    *sent += n;
                    self.write_left -= n;
                    if ordinary {
                        self.ordinary -= n;
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => {
                    self.blocks.clear();
                    self.ordinary = 0;
                    break;
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct ReportedPress {
    tab: u64,
    button: u8,
    cell: (usize, usize),
}

/// The work a start does on its worker: find the directory, open the
/// pseudoterminal and start the program in it.
type StartWork = Box<
    dyn FnOnce(
            &std::sync::atomic::AtomicBool,
            u16,
            u16,
            (u16, u16),
            Option<PathBuf>,
        ) -> std::io::Result<Pty>
        + Send,
>;

enum StartRecipe {
    /// A login shell, optionally in a directory and with an editable line
    /// waiting for its first prompt.
    Shell {
        directory: Option<StartDirectory>,
        draft: Option<String>,
    },
    /// One exact command line, with no shell between it and the terminal;
    /// `agent` when the launch was asked for to run an agent, which marks the
    /// tab's group ([`crate::tab_group`]).
    Command {
        directory: Option<PathBuf>,
        command: Vec<OsString>,
        agent: bool,
    },
}

/// Where a shell starts: a path the launch named, wherever the shell of the
/// tab it was opened beside is working when the start runs, or where a tab
/// of a window saved to start again was working when it was saved.
enum StartDirectory {
    Path(PathBuf),
    Beside(crate::pty::DirectorySource),
    /// From a saved window; if the directory no longer exists when checked on the start worker,
    /// falls back to SeedTerm's working directory like an unreadable Beside tab.
    Saved(PathBuf),
}

impl StartDirectory {
    fn try_clone(&self) -> Option<Self> {
        match self {
            Self::Path(path) => Some(Self::Path(path.clone())),
            Self::Beside(source) => source.try_clone().ok().map(Self::Beside),
            Self::Saved(path) => Some(Self::Saved(path.clone())),
        }
    }

    fn resolve(self) -> Option<PathBuf> {
        match self {
            Self::Path(path) => Some(path),
            Self::Beside(source) => source.resolve(),
            Self::Saved(path) => crate::pty::DirectorySource::Command(path).resolve(),
        }
    }
}

impl StartRecipe {
    /// One start's work, leaving the recipe for another try. A directory that
    /// cannot be copied for it is treated as one that cannot be read: the
    /// shell starts wherever SeedTerm itself is working.
    fn work(&self) -> StartWork {
        #[cfg(feature = "footage")]
        return self.recording_work();
        #[cfg(not(feature = "footage"))]
        match self {
            Self::Shell { directory, draft } => {
                let directory = directory.as_ref().and_then(StartDirectory::try_clone);
                let draft = draft.clone();
                Box::new(
                    move |stop: &std::sync::atomic::AtomicBool,
                          columns: u16,
                          rows: u16,
                          pixels: (u16, u16),
                          commands: Option<PathBuf>| {
                        let directory = directory.and_then(StartDirectory::resolve);
                        if stop.load(std::sync::atomic::Ordering::Acquire) {
                            return Err(std::io::Error::new(
                                ErrorKind::Interrupted,
                                "The terminal start was cancelled.",
                            ));
                        }
                        Pty::open(
                            columns,
                            rows,
                            pixels,
                            directory.as_deref(),
                            commands.as_deref(),
                            draft.as_deref(),
                        )
                    },
                )
            }
            Self::Command {
                directory,
                command,
                agent,
            } => {
                let directory = directory.clone();
                let command = command.clone();
                let agent = *agent;
                Box::new(
                    move |_: &std::sync::atomic::AtomicBool,
                          columns: u16,
                          rows: u16,
                          pixels: (u16, u16),
                          _: Option<PathBuf>| {
                        Pty::open_command_sized(
                            columns,
                            rows,
                            pixels,
                            directory.as_deref(),
                            &command,
                            agent,
                        )
                    },
                )
            }
        }
    }
}

#[cfg(feature = "footage")]
impl StartRecipe {
    /// Under the `footage` feature, opens `crate::sealed_shell` instead of host programs so
    /// recordings never expose the host machine's environment.
    fn recording_work(&self) -> StartWork {
        match self {
            Self::Shell { directory, draft } => {
                let directory = directory.as_ref().and_then(StartDirectory::try_clone);
                let draft = draft.clone();
                Box::new(
                    move |_: &std::sync::atomic::AtomicBool, _: u16, _: u16, _: (u16, u16), _| {
                        let directory = directory.and_then(StartDirectory::resolve);
                        crate::sealed_shell::recording_terminal(
                            directory.as_deref(),
                            draft.as_deref(),
                        )
                    },
                )
            }
            Self::Command { .. } => Box::new(|_: &std::sync::atomic::AtomicBool, _, _, _, _| {
                Err(std::io::Error::other(
                    "A recording runs no program: SeedTerm's recording shell plays only the \
                     commands its script names.",
                ))
            }),
        }
    }
}

/// Text as a terminal echoes what is typed at it: control characters in
/// caret notation, so nothing in it can act on the screen it is written to.
fn echoed(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\r' | '\n' => shown.push_str("\r\n"),
            '\t' => shown.push('\t'),
            '\u{7f}' => shown.push_str("^?"),
            control if control < ' ' => {
                shown.push('^');
                shown.push(char::from(control as u8 + 0x40));
            }
            control if ('\u{80}'..='\u{9f}').contains(&control) => shown.push('\u{fffd}'),
            other => shown.push(other),
        }
    }
    shown
}

/// How much of what waits for a failed start's shell has been written into
/// its tab: which queued block, and how far into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Shown {
    block: usize,
    at: usize,
}

pub struct Tab {
    /// This tab's own name, which never changes and is never reused, so that
    /// the event loop can keep a source per shell while tabs come and go.
    pub id: u64,
    pub screen: Screen,
    pty: Option<Pty>,
    start: Option<crate::startup::Start>,
    /// What the shell or command was started from, kept until it has started
    /// so that a start that failed can be tried again.
    recipe: Option<StartRecipe>,
    echo: Option<Shown>,
    command_start: bool,
    operation_sequence: u64,
    file_arguments: Option<crate::startup::Task<Vec<u8>>>,
    pub hold_completed: bool,
    inspected_program: Option<Option<String>>,
    pending: InputQueue,
    output: Vec<u8>,
    output_offset: usize,
    /// A name the window gives this tab when the program has not named it.
    pub fallback: String,
    /// Why this tab has no shell, when it has none.
    pub trouble: Option<String>,
    /// Whether this tab rang its bell while somebody was looking at another
    /// one. Cleared when the tab is opened.
    pub rang: bool,
    pub ended_title: Option<String>,
    ended_message: Option<crate::locale::Description>,
    trouble_detail: Option<(&'static str, String)>,
    /// True during `crate::tab_handoff`: tab stays visible with a frozen screen, and its PTY must
    /// be neither read nor written so the receiving SeedTerm owns the stream.
    pub leaving: bool,
    sync_output_since: Option<std::time::Instant>,
    /// What [`Tab::running_program`] answers in a test. A detached tab has no
    /// shell behind it, so there is nothing for it to read; the real reading
    /// is `pty.rs`'s own, against a real pseudoterminal.
    #[cfg(test)]
    pub pretend_running: Option<String>,
    #[cfg(test)]
    input_sink: Option<Vec<u8>>,
}

impl Tab {
    fn detached(id: u64, columns: usize, rows: usize, fallback: String) -> Self {
        Self {
            id,
            screen: Screen::new(columns, rows),
            pty: None,
            start: None,
            recipe: None,
            echo: None,
            command_start: false,
            operation_sequence: 0,
            file_arguments: None,
            hold_completed: false,
            inspected_program: None,
            pending: InputQueue::default(),
            output: Vec::new(),
            output_offset: 0,
            fallback,
            trouble: None,
            rang: false,
            ended_title: None,
            ended_message: None,
            trouble_detail: None,
            leaving: false,
            sync_output_since: None,
            #[cfg(test)]
            pretend_running: None,
            #[cfg(test)]
            input_sink: None,
        }
    }

    /// What this window names to show this tab of another launch's, while
    /// its shell runs ([`crate::pty::CarriedShell::content`]).
    #[must_use]
    pub fn hosted_content(&self) -> Option<&str> {
        self.pty.as_ref()?.hosted_content()
    }

    pub fn directory_source(&self) -> std::io::Result<Option<crate::pty::DirectorySource>> {
        let pty = match &self.pty {
            Some(pty) => pty.directory_source()?,
            None => None,
        };
        if let Some(path) = self.screen.cwd.clone() {
            return Ok(Some(crate::pty::DirectorySource::Osc7 {
                path,
                fallback: pty.map(Box::new),
            }));
        }
        Ok(pty)
    }

    #[cfg(test)]
    pub(crate) fn run_for_test(&mut self, pty: Pty) {
        self.pty = Some(pty);
    }

    #[cfg(test)]
    pub(crate) fn send_for_test(&mut self, bytes: &[u8]) {
        self.send(bytes);
    }

    #[cfg(test)]
    pub(crate) fn capture_input(&mut self) {
        self.input_sink = Some(Vec::new());
    }
    #[cfg(test)]
    pub(crate) fn captured_input(&self) -> &[u8] {
        self.input_sink.as_deref().unwrap_or_default()
    }

    /// The master end of this tab's pseudoterminal, for the event loop to
    /// watch.
    #[must_use]
    ///
    /// None while the tab is leaving for another SeedTerm: nothing here reads
    /// it then, so nothing here may wait for it to be readable.
    pub fn master(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        if self.leaving {
            return None;
        }
        self.pty.as_ref().map(Pty::fd)
    }

    /// This tab's shell, taken away from it: what a tab carried to another
    /// SeedTerm hands back ([`Pty::let_go`]).
    pub fn take_pty(&mut self) -> Option<Pty> {
        self.pty.take()
    }

    pub fn is_direct_command(&self) -> bool {
        self.command_start
    }
    pub fn completed(&self) -> bool {
        self.ended_title.is_some()
    }

    pub fn starting(&self) -> bool {
        self.start.is_some()
    }

    #[must_use]
    pub fn can_retry(&self) -> bool {
        self.pty.is_none()
            && self.start.is_none()
            && self.trouble.is_some()
            && self.recipe.is_some()
    }

    /// True when queued input would be lost on close: shell is starting, failed to start, or has
    /// not yet received its startup draft ahead of queued input.
    fn holds_unsent_input(&self) -> bool {
        self.has_input()
            && match &self.pty {
                Some(pty) => !pty.accepts_input(),
                None => self.start.is_some() || self.trouble.is_some(),
            }
    }

    /// Writes the start error and queued input into the screen so it can be read and copied; paces
    /// queued input per-turn via the output path so large pastes never freeze the window.
    fn show_start_failure(&mut self) {
        let mut shown = String::new();
        if let Some(trouble) = &self.trouble {
            shown.push_str(&echoed(trouble));
            shown.push_str("\r\n");
        }
        shown.push_str(crate::locale::text(
            "Text typed here is kept until this tab starts:",
        ));
        shown.push_str("\r\n");
        self.output.extend_from_slice(shown.as_bytes());
        self.echo = Some(Shown::default());
    }

    /// Hand the screen the next part of what waits for a failed start's
    /// shell, once it has taken the last: at most `budget` bytes a turn, so
    /// neither the work nor the copy grows with what is waiting.
    fn echo_waiting(&mut self, budget: usize) {
        let Some(from) = self.echo else {
            return;
        };
        if self.has_output() {
            return;
        }
        if let Some((part, next)) = self.pending.waiting_after(from, budget) {
            let shown = echoed(&String::from_utf8_lossy(part));
            self.output.extend_from_slice(shown.as_bytes());
            self.echo = Some(next);
        }
    }

    pub fn echo_pending(&self) -> bool {
        self.echo
            .is_some_and(|from| self.pending.waiting_after(from, 1).is_some())
    }
    pub fn operation_sequence(&self) -> u64 {
        self.operation_sequence
    }
    pub fn has_pending_operation(&self) -> bool {
        self.starting() || self.file_arguments.is_some()
    }
    pub fn pending_fd(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.start
            .as_ref()
            .map(crate::startup::Start::fd)
            .or_else(|| self.file_arguments.as_ref().map(crate::startup::Task::fd))
    }

    pub fn has_output(&self) -> bool {
        self.output_offset < self.output.len()
    }

    /// Supply bytes already read from a PTY, without a host process or timing dependency.
    #[cfg(test)]
    pub(crate) fn hold_output_for_test(&mut self, bytes: &[u8]) {
        self.output.extend_from_slice(bytes);
    }

    #[must_use]
    pub fn title(&self) -> &str {
        self.ended_title
            .as_deref()
            .or(self
                .screen
                .title
                .as_deref()
                .filter(|title| !title.trim().is_empty()))
            .unwrap_or(&self.fallback)
    }

    /// The program this tab is waiting for, when a close would take one down
    /// with it. A shell sitting at its prompt answers nothing.
    #[must_use]
    pub fn running_program(&self) -> Option<String> {
        if let Some(program) = &self.inspected_program {
            return program.clone();
        }
        #[cfg(test)]
        if let Some(program) = self.pretend_running.clone() {
            return Some(program);
        }
        self.pty.as_ref().and_then(Pty::foreground_program)
    }

    /// Where this tab is working, for a tab opened beside it to start there.
    #[must_use]
    #[cfg(test)]
    pub fn working_directory(&self) -> Option<PathBuf> {
        self.pty.as_ref().and_then(Pty::working_directory)
    }

    /// Returns the shell's working directory (`OSC 7`, falling back to kernel cwd) for session
    /// restore, or the requested start directory if not yet started.
    #[must_use]
    pub fn startup_directory(&self) -> Option<PathBuf> {
        if let Some(cwd) = self.screen.cwd.clone() {
            return Some(cwd);
        }
        if let Some(pty) = &self.pty {
            return pty.current_directory();
        }
        match self.recipe.as_ref()? {
            StartRecipe::Shell {
                directory: Some(StartDirectory::Path(path) | StartDirectory::Saved(path)),
                ..
            }
            | StartRecipe::Command {
                directory: Some(path),
                ..
            } => Some(path.clone()),
            StartRecipe::Shell { .. } | StartRecipe::Command { .. } => None,
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        #[cfg(test)]
        if let Some(sink) = &mut self.input_sink {
            sink.extend_from_slice(bytes);
        }
        // A tab whose start failed keeps what is typed at it for the shell
        // a Retry starts.
        if self.pty.is_none() && self.start.is_none() && !self.can_retry() {
            return;
        }
        self.enqueue(bytes);
        self.flush();
    }

    fn enqueue(&mut self, bytes: &[u8]) -> bool {
        self.pending.input(bytes)
    }

    fn send_paste(&mut self, bytes: Vec<u8>) -> bool {
        if self.pty.is_none() && self.start.is_none() && !self.can_retry() {
            return true;
        }
        self.pending.paste(bytes, self.screen.modes.bracketed_paste)
    }

    pub fn has_input(&self) -> bool {
        !self.pending.blocks.is_empty()
    }

    /// Whether this tab has something its shell can take now, which is when
    /// the event loop should wait for the shell to be ready for it. A shell
    /// that has not yet shown the prompt its startup draft waits for is not.
    pub fn wants_write(&self) -> bool {
        !self.leaving
            && self.pty.as_ref().is_some_and(|pty| {
                pty.has_startup_write() || (pty.accepts_input() && self.has_input())
            })
    }

    fn flush(&mut self) {
        if self.leaving {
            return;
        }
        if let Some(pty) = &mut self.pty {
            // The startup draft goes first: what was typed or pasted while the
            // shell was starting stays queued behind it until it is written.
            if !pty.flush_startup_input() {
                return;
            }
            self.pending.flush(|bytes| pty.write(bytes));
        } else if self.start.is_none() && self.trouble.is_none() {
            self.pending = InputQueue::default();
        }
    }

    /// Read whatever the shell has written and give it to the screen. Answers
    /// whether anything arrived, and whether the shell has ended.
    fn poll(&mut self) -> (bool, bool) {
        self.poll_within(MAX_WORK_PER_TURN)
    }
    fn poll_within(&mut self, budget: usize) -> (bool, bool) {
        if self.leaving {
            return (false, false);
        }
        self.pending.begin_turn();
        self.echo_waiting(budget);
        let mut arrived = false;
        let mut buffer = [0_u8; 16 * 1024];
        let mut work = 0;
        let mut drained = false;
        let mut ended = loop {
            if work >= budget {
                break false;
            }
            if self.has_output() {
                let (consumed, used) = self
                    .screen
                    .feed_within(&self.output[self.output_offset..], budget - work);
                self.output_offset += consumed;
                work = work.saturating_add(used);
                arrived |= consumed > 0;
                if !self.has_output() {
                    self.output.clear();
                    self.output_offset = 0;
                }
                continue;
            }
            let Some(pty) = self.pty.as_mut() else {
                break true;
            };
            match pty.read(&mut buffer) {
                Ok(0) => break true,
                Ok(count) => {
                    self.output.extend_from_slice(&buffer[..count]);
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    drained = true;
                    break false;
                }
                Err(_) => break true,
            }
        };
        // Close after output drains if the shell exited, even if background children still hold the
        // PTY open.
        if !ended
            && drained
            && self
                .pty
                .as_mut()
                .is_some_and(|pty| pty.finished().is_some())
        {
            ended = true;
        }
        if !ended {
            let reply = self.screen.take_reply();
            if !reply.is_empty() {
                self.send(&reply);
            }
            self.flush();
        }
        (arrived, ended)
    }
}

/// What the first byte of a carried tab says it was written as
/// ([`Tab::carry`]).
const CARRIED_TAB_VERSION: u8 = 1;

impl Tab {
    /// Returns why this tab cannot yet move to another SeedTerm; blocks only on transient
    /// process-local in-flight work (startup or pending input).
    #[must_use]
    pub fn not_yet_carriable(&self) -> Option<&'static str> {
        if self.start.is_some() || self.file_arguments.is_some() {
            Some("This tab is still starting. Move it once its shell is running.")
        } else if self.trouble.is_some() {
            Some("A tab whose shell did not start stays in its own SeedTerm. Close it, or try it again here.")
        } else if self.has_input() || self.pty.as_ref().is_some_and(|pty| !pty.accepts_input()) {
            Some("This tab is still handing typed text to its shell. Move it again in a moment.")
        } else {
            None
        }
    }

    /// Captures `Pty::carry` and a `Screen::snapshot` (for off-thread `TabSnapshot::encode`)
    /// without mutating this tab until the target SeedTerm confirms; errors if `not_yet_carriable`
    /// or shell cannot be carried.
    pub fn carry(&self) -> Result<(Option<crate::pty::CarriedShell>, TabSnapshot), String> {
        if let Some(reason) = self.not_yet_carriable() {
            return Err(reason.to_owned());
        }
        let shell = match &self.pty {
            Some(pty) => Some(
                pty.carry()
                    .map_err(|error| format!("The tab could not be moved: {error}"))?,
            ),
            None => None,
        };
        let mut out = crate::wire::Writer::default();
        out.u8(CARRIED_TAB_VERSION);
        out.str(&self.fallback);
        out.option(self.ended_title.as_deref(), crate::wire::Writer::str);
        out.bool(self.rang);
        out.bool(self.hold_completed);
        out.bool(self.command_start);
        out.bytes(&self.output[self.output_offset..]);
        Ok((
            shell,
            TabSnapshot {
                head: out.into_bytes(),
                screen: self.screen.snapshot(),
            },
        ))
    }

    pub fn adopt(
        id: u64,
        arrived: ArrivedTab,
        shell: Option<crate::pty::CarriedShell>,
    ) -> Result<Self, String> {
        if arrived.ended_title.is_some() == shell.is_some() {
            return Err("The tab arrived damaged: its shell is both running and ended.".to_owned());
        }
        let pty = match shell {
            Some(shell) => Some(
                Pty::adopt(shell)
                    .map_err(|error| format!("The tab's shell could not be taken over: {error}"))?,
            ),
            None => None,
        };
        let screen = arrived.screen;
        let mut tab = Self::detached(id, screen.columns, screen.rows, arrived.fallback);
        tab.screen = screen;
        tab.pty = pty;
        tab.ended_title = arrived.ended_title;
        tab.rang = arrived.rang;
        tab.hold_completed = arrived.hold_completed;
        tab.command_start = arrived.command_start;
        tab.output = arrived.output;
        Ok(tab)
    }
}

pub struct TabSnapshot {
    head: Vec<u8>,
    screen: crate::screen::ScreenSnapshot,
}

impl TabSnapshot {
    /// The bytes [`ArrivedTab::decode`] reads.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = crate::wire::Writer::default();
        out.bytes(&self.head);
        out.bytes(&self.screen.encode());
        out.into_bytes()
    }
}

/// A tab another SeedTerm sent, read back off the window's thread and not
/// yet any window's.
pub struct ArrivedTab {
    fallback: String,
    ended_title: Option<String>,
    rang: bool,
    hold_completed: bool,
    command_start: bool,
    output: Vec<u8>,
    screen: Screen,
}

impl ArrivedTab {
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let damaged = |error: crate::wire::Malformed| error.to_string();
        let mut outer = crate::wire::Reader::new(bytes);
        let head = outer.bytes().map_err(damaged)?;
        let screen = Screen::decode(outer.bytes().map_err(damaged)?).map_err(damaged)?;
        outer.finish().map_err(damaged)?;
        let mut input = crate::wire::Reader::new(head);
        if input.u8().map_err(damaged)? != CARRIED_TAB_VERSION {
            return Err("The tab came from a SeedTerm that describes tabs differently.".to_owned());
        }
        let fallback = input.string().map_err(damaged)?;
        let ended_title = input.option(crate::wire::Reader::string).map_err(damaged)?;
        let rang = input.bool().map_err(damaged)?;
        let hold_completed = input.bool().map_err(damaged)?;
        let command_start = input.bool().map_err(damaged)?;
        let output = input.bytes().map_err(damaged)?.to_vec();
        input.finish().map_err(damaged)?;
        Ok(Self {
            fallback,
            ended_title,
            rang,
            hold_completed,
            command_start,
            output,
            screen,
        })
    }
}

type CloseResults = Vec<(u64, Option<String>)>;
struct CloseCheck {
    intent: CloseIntent,
    tabs: Vec<u64>,
    task: crate::startup::Task<CloseResults>,
}

pub struct App {
    composition: composition::State,
    /// Visible `Ctrl+Shift+U` hex preedit shown at the live cursor while active.
    pub unicode_preedit: Option<String>,
    pub(crate) reader: crate::terminal_text::Document,
    pub(crate) composition_text: Text,
    pub moved_controls:
        std::cell::RefCell<seeddesk_ui::moved_controls::MovedControls<Control, Rect, bool>>,
    /// The grid's own faces.
    pub fonts: Fonts,
    /// The window's own words: its tab names, the question a close asks and
    /// the search bar.
    pub text: Text,
    /// The private directory of SeedDesk application commands inherited by
    /// every shell this window opens.
    application_commands: Option<PathBuf>,
    start_pool: crate::startup::Pool,
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// The window's size in device pixels, and how many of them make one
    /// logical pixel.
    pub width: i32,
    pub height: i32,
    pub scale: i32,
    /// The grid's font size, in logical pixels.
    pub text_size: i32,
    desktop_text_size: bool,
    /// `(base_text_size, was_desktop_text_size)` captured when a touchpad pinch gesture begins.
    pinch_base: Option<(i32, bool)>,
    pub metrics: CellMetrics,
    pub focused: bool,
    smooth_scroll: Option<(u64, u8, i32, f64)>,
    /// Where the pointer is, in device pixels.
    pub pointer: Option<(f64, f64)>,
    pub hovered: Option<Control>,
    /// Hover timer for showing the full title of a truncated or clipped tab on the shell clock.
    pub tab_hover: tooltip::Hover<u64>,
    pub buttons: ButtonInteraction<Control>,
    stable_tabs: seeddesk_ui::stable_list::StableList<Vec<u64>>,
    dragging: Option<Drag>,
    /// A press that went down on a tab and has not yet moved far enough to be
    /// carrying it.
    tab_press: Option<u64>,
    tab_reorder: seeddesk_app_widgets::reorder::Reorder,
    /// The tab this window is being asked to give up, while a drag carries it.
    /// It stays in this window until it lands somewhere, so a drag that ends
    /// nowhere leaves everything as it was.
    pub carried: Option<u64>,
    /// Where a tab being carried over this window would land on its strip.
    pub drop_mark: Option<usize>,
    pub tab_scroll: i32,
    /// Which modifiers are held, which the pointer needs as well as the
    /// keyboard: Shift over the grid selects text even while the program is
    /// watching the mouse.
    modifiers: Modifiers,
    /// Whether a mouse button is down over a grid the program is watching.
    mouse_press: Option<ReportedPress>,
    /// Next shell-clock deadline for drag-to-scroll while selecting past grid edges.
    drag_scroll_next: Option<std::time::Instant>,
    pub selection: Option<Selection>,
    /// The tab whose live following this selection press temporarily paused.
    selection_followed: Option<u64>,
    /// Hovered link under Shift for underlining; retained between frames solely to detect changes
    /// for redraw, while clicks re-read the link afresh.
    pub link: Option<Link>,
    /// The address a press went down on, held until the release decides
    /// whether that press was a click on it or the start of a selection.
    pressed_link: Option<Link>,
    pub search: Search,
    reconciling_tabs: bool,
    /// Names this opening of the search field for delayed clipboard replies.
    search_opened: u64,
    /// The tab on show, kept apart from where the keys go: a paste is for the
    /// tab that was on show when it was asked for.
    shown: Lifetime<u64>,
    /// Where typed text goes, for a Ctrl+Shift+U entry to finish only where it
    /// began.
    keys: Lifetime<KeySubject>,
    retry_offer: Option<RetryOffer>,
    pub menu: Option<ContextMenu>,
    pub confirm: Option<Confirm>,
    close_check: Option<CloseCheck>,
    close_sequence: u64,
    close_pool: crate::startup::Pool,
    /// What a copy put on the clipboard, held until the other side asks.
    pub clipboard: Option<String>,
    pub effects: Vec<Effect>,
    /// A failure the person should see, written across the bottom until the
    /// next key or press.
    pub status: Status,
    pub cursor_on: bool,
    /// Set while the window is flashing because a program rang the bell.
    pub flash: bool,
    pub redraw: bool,
    /// Set when output arrived or the cursor turned over, which change a part
    /// of the window ([`App::take_damage`]).
    pub output_changed: bool,
    /// The window as it last said it looked.
    pub told: Option<crate::repaint::Shown>,
    pub exit: bool,
    /// Process-wide counter of opened tabs used to assign unique tab IDs across all windows.
    /// Shared across windows because moved tabs keep their ID and the event loop keys one source
    /// per shell by ID.
    opened: Rc<Cell<u64>>,
}

/// Compact fingerprint of terminal text, cursor and selection state for
/// recognising look-only repaints (`Desk::damage_look`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextStateStamp {
    tab: Option<u64>,
    identity: (u64, u64),
    cursor: (usize, usize),
    selection: Option<Selection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    Text,
    Scrollbar(seeddesk_app_widgets::scrollbar::Hold),
}

pub const NEW_TAB_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
pub const CLOSE_TAB_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
pub const SELECT_TAB_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
pub const CONFIRM_CLOSE_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
pub const SEARCH_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
pub const SCROLLBAR_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
pub const SELECT_TEXT_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
pub const RETRY_START_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
/// What a Shift+click on a web address runs.
pub const OPEN_LINK_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
pub const MENU_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);
pub const KEY_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);

impl App {
    #[must_use]
    pub fn new(
        mut fonts: Fonts,
        text: Text,
        application_commands: impl Into<Option<PathBuf>>,
        opened: Rc<Cell<u64>>,
        start_pool: crate::startup::Pool,
    ) -> Self {
        let text_size = seeddesk_ui::appearance::metric(theme::role_default_text_size());
        let metrics = fonts.cell(text_size);
        Self {
            composition: Default::default(),
            unicode_preedit: None,
            reader: Default::default(),
            composition_text: Text::monospace().expect("the shipped code face is readable"),
            moved_controls: Default::default(),
            fonts,
            text,
            application_commands: application_commands.into(),
            tabs: Vec::new(),
            active: 0,
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            scale: 1,
            text_size,
            desktop_text_size: true,
            pinch_base: None,
            metrics,
            focused: true,
            smooth_scroll: None,
            pointer: None,
            hovered: None,
            tab_hover: tooltip::Hover::new(),
            buttons: ButtonInteraction::new(),
            stable_tabs: seeddesk_ui::stable_list::StableList::default(),
            dragging: None,
            tab_press: None,
            tab_reorder: Default::default(),
            carried: None,
            drop_mark: None,
            tab_scroll: 0,
            modifiers: Modifiers::default(),
            mouse_press: None,
            drag_scroll_next: None,
            selection: None,
            selection_followed: None,
            link: None,
            pressed_link: None,
            search: Search::default(),
            reconciling_tabs: false,
            search_opened: 0,
            shown: Lifetime::default(),
            keys: Lifetime::default(),
            retry_offer: None,
            menu: None,
            confirm: None,
            close_check: None,
            close_sequence: 0,
            close_pool: crate::startup::Pool::default(),
            clipboard: None,
            effects: Vec::new(),
            status: Status::new(),
            cursor_on: true,
            flash: false,
            redraw: true,
            output_changed: false,
            told: None,
            exit: false,
            opened,
            start_pool,
        }
    }

    fn next_tab_number(&mut self) -> u64 {
        let number = self.opened.get().saturating_add(1);
        self.opened.set(number);
        number
    }

    /// A window with one tab and no shell behind it, for the tests that are
    /// about everything except the shell.
    #[cfg(test)]
    #[must_use]
    pub fn for_test() -> Self {
        let fonts = Fonts::load().expect("the embedded faces are fonts");
        let text = fonts.chrome_text().expect("the embedded faces are fonts");
        let mut app = Self::new(
            fonts,
            text,
            PathBuf::from("/test/seedterm-application-commands"),
            Rc::new(Cell::new(0)),
            crate::startup::Pool::default(),
        );
        app.open_detached_tab();
        app
    }

    #[cfg(test)]
    pub fn open_detached_tab(&mut self) {
        let layout = layout::compute(self);
        let number = self.next_tab_number();
        self.tabs.push(Tab::detached(
            number,
            layout.columns,
            layout.rows,
            crate::locale::message("Terminal {number}", &[("number", &number.to_string())]),
        ));
        self.show_new_tab();
    }

    /// Every creation path publishes its new active subject through this boundary.
    fn show_new_tab(&mut self) {
        self.smooth_scroll = None;
        self.active = self.tabs.len() - 1;
        self.redraw = true;
        self.reconcile_search(None);
        self.settle_subjects();
        self.settle_start_failure();
    }

    #[must_use]
    pub fn tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// Sync `shown` and `keys` lifetimes on every mutation and query so transient switches still
    /// invalidate delayed pastes or Ctrl+Shift+U entries.
    /// Kept separate so moving key focus (e.g. search field to terminal) does not misroute or
    /// invalidate a pending paste for the shown tab.
    pub fn settle_subjects(&mut self) {
        // A question about closing stands over the tab, and asking it retires
        // what was meant for the tab before it, whatever the answer.
        let shown = if self.exit || self.confirm.is_some() {
            None
        } else {
            self.tab().map(|tab| tab.id)
        };
        self.shown.observe(shown);
        let keys = if self.exit || self.confirm.is_some() {
            None
        } else if self.search.bar.has_keys() {
            Some(KeySubject::Find(self.search_opened))
        } else {
            shown.map(KeySubject::Tab)
        };
        self.keys.observe(keys);
    }

    pub fn key_subject(&mut self) -> Option<Held<KeySubject>> {
        self.settle_subjects();
        self.keys.hold()
    }

    #[cfg(test)]
    pub fn tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    /// Open a shell tab in the active tab's working directory, falling back to SeedTerm's cwd if
    /// unreadable; returns whether it started.
    pub fn open_tab(&mut self) -> bool {
        let source = match self
            .tab()
            .and_then(|tab| tab.pty.as_ref())
            .map(Pty::directory_source)
            .transpose()
        {
            Ok(source) => source.flatten(),
            Err(error) => {
                self.report(error.to_string());
                return false;
            }
        };
        self.open_tab_beside(source)
    }

    /// Open a shell tab in the directory resolved from `source` (or SeedTerm's cwd when absent).
    pub fn open_tab_beside(&mut self, source: Option<crate::pty::DirectorySource>) -> bool {
        self.start_from(StartRecipe::Shell {
            directory: source.map(StartDirectory::Beside),
            draft: None,
        })
    }

    /// Open a shell tab in saved `directory` (or default cwd if `None`), validating the directory
    /// on the start worker via `StartDirectory::Saved`, never here.
    pub fn open_tab_in(&mut self, directory: Option<PathBuf>) -> bool {
        self.start_from(StartRecipe::Shell {
            directory: directory.map(StartDirectory::Saved),
            draft: None,
        })
    }

    /// Redirect an unstarted plain shell at `index` with no typed input to `directory` (never moves
    /// running shells, command launches, or drafts).
    /// Drops the replaced start like a closed tab so any late-spawned shell it still produces goes
    /// to the reaper.
    pub fn start_pending_shell_in(&mut self, index: usize, directory: PathBuf) -> bool {
        let Some(tab) = self.tabs.get(index) else {
            return false;
        };
        let plain = matches!(tab.recipe, Some(StartRecipe::Shell { draft: None, .. }));
        if !plain || tab.start.is_none() || tab.pty.is_some() || tab.has_input() || tab.leaving {
            return false;
        }
        let recipe = StartRecipe::Shell {
            directory: Some(StartDirectory::Saved(directory)),
            draft: None,
        };
        let layout = layout::compute(self);
        let Ok(start) = self.spawn_start(recipe.work(), &layout) else {
            return false;
        };
        let tab = &mut self.tabs[index];
        tab.start = Some(start);
        tab.recipe = Some(recipe);
        // A new operation, watched apart from the start it replaces.
        tab.operation_sequence = tab.operation_sequence.wrapping_add(1);
        true
    }

    /// Accept a first-shell start; its filesystem and exec handshake run on a worker.
    pub fn open_initial_tab(&mut self, directory: Option<&Path>, draft: Option<&str>) -> bool {
        self.start_from(StartRecipe::Shell {
            directory: directory.map(|path| StartDirectory::Path(path.to_path_buf())),
            draft: draft.map(str::to_owned),
        })
    }

    /// Execute the exact argv, with no intermediate shell or text parsing.
    pub fn open_initial_command(&mut self, directory: Option<&Path>, command: &[OsString]) -> bool {
        self.open_initial_command_for(directory, command, false)
    }

    /// Execute exact argv with no shell; when `agent` is true, marks the tab's group so the Test
    /// Jobs page tracks its processes (never set for other tabs).
    pub fn open_initial_command_for(
        &mut self,
        directory: Option<&Path>,
        command: &[OsString],
        agent: bool,
    ) -> bool {
        self.start_from(StartRecipe::Command {
            directory: directory.map(Path::to_path_buf),
            command: command.to_vec(),
            agent,
        })
    }

    /// Install the deliberate exit policy before the event loop can observe
    /// even an immediately completed direct command.
    pub fn open_initial_command_held(
        &mut self,
        directory: Option<&Path>,
        command: &[OsString],
    ) -> bool {
        if !self.open_initial_command(directory, command) {
            return false;
        }
        self.tabs[self.active].hold_completed = true;
        true
    }

    /// Open a tab for `recipe`, keeping the recipe so that a start that fails
    /// can be tried again exactly as it was first asked for.
    fn start_from(&mut self, recipe: StartRecipe) -> bool {
        let command = matches!(recipe, StartRecipe::Command { .. });
        let work = recipe.work();
        self.begin_start_with(work, command, Some(recipe))
    }

    #[cfg(test)]
    fn begin_start(
        &mut self,
        work: impl FnOnce(
                &std::sync::atomic::AtomicBool,
                u16,
                u16,
                Option<PathBuf>,
            ) -> std::io::Result<Pty>
            + Send
            + 'static,
        command: bool,
    ) -> bool {
        self.begin_start_with(
            Box::new(move |stop, columns, rows, _, commands| work(stop, columns, rows, commands)),
            command,
            None,
        )
    }

    fn begin_start_with(
        &mut self,
        work: StartWork,
        command: bool,
        recipe: Option<StartRecipe>,
    ) -> bool {
        let layout = layout::compute(self);
        let start = match self.spawn_start(work, &layout) {
            Ok(start) => start,
            Err(error) => {
                self.report(error.to_string());
                return false;
            }
        };
        let number = self.next_tab_number();
        let mut tab = Tab::detached(
            number,
            layout.columns,
            layout.rows,
            crate::locale::message("Terminal {number}", &[("number", &number.to_string())]),
        );
        tab.start = Some(start);
        tab.command_start = command;
        tab.recipe = recipe;
        self.tabs.push(tab);
        self.selection = None;
        self.effects.push(Effect::Retitle);
        self.show_new_tab();
        true
    }

    fn spawn_start(
        &self,
        work: StartWork,
        layout: &Layout,
    ) -> std::io::Result<crate::startup::Start> {
        let columns = u16::try_from(layout.columns).unwrap_or(u16::MAX);
        let rows = u16::try_from(layout.rows).unwrap_or(u16::MAX);
        let pixels = grid_pixels(layout);
        let commands = self.application_commands.clone();
        crate::startup::Start::spawn(&self.start_pool, move |stop| {
            work(stop, columns, rows, pixels, commands)
        })
    }

    /// Try a failed start again, in the same tab and from the same recipe.
    /// What was typed at the tab while it had no shell is still waiting, and
    /// goes to the shell once it has started.
    pub fn retry_start(&mut self, id: u64) -> bool {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return false;
        };
        let tab = &self.tabs[index];
        if tab.pty.is_some() || tab.start.is_some() || tab.trouble.is_none() {
            return false;
        }
        let Some(work) = tab.recipe.as_ref().map(StartRecipe::work) else {
            return false;
        };
        let layout = layout::compute(self);
        match self.spawn_start(work, &layout) {
            Ok(start) => {
                let tab = &mut self.tabs[index];
                tab.start = Some(start);
                tab.echo = None;
                tab.operation_sequence = tab.operation_sequence.wrapping_add(1);
                tab.trouble = None;
                tab.trouble_detail = None;
                self.withdraw_start_failure();
                self.redraw = true;
                true
            }
            Err(error) => {
                self.report(error.to_string());
                false
            }
        }
    }

    fn receive_starts(&mut self) -> bool {
        let mut changed = false;
        let mut failures = Vec::new();
        let pixels = grid_pixels(&layout::compute(self));
        for tab in &mut self.tabs {
            let Some(result) = tab.start.as_ref().and_then(crate::startup::Start::take) else {
                continue;
            };
            tab.start.take();
            changed = true;
            match result {
                Ok(pty) => {
                    pty.resize_pixels(
                        u16::try_from(tab.screen.columns).unwrap_or(u16::MAX),
                        u16::try_from(tab.screen.rows).unwrap_or(u16::MAX),
                        pixels,
                    );
                    tab.pty = Some(pty);
                    tab.echo = None;
                    // A shell that started needs no second try, and its
                    // recipe may be holding the directory of another tab's
                    // shell open.
                    tab.recipe = None;
                }
                Err(error) => {
                    let prefix = if tab.command_start {
                        "This tab has no command."
                    } else {
                        "This tab has no shell."
                    };
                    tab.trouble = Some(format!("{} {error}", crate::locale::text(prefix)));
                    tab.trouble_detail = Some((prefix, error.to_string()));
                    tab.show_start_failure();
                    failures.push((tab.id, error.to_string()));
                }
            }
        }
        let shown = self.tab().map(|tab| tab.id);
        for (id, failure) in failures {
            if Some(id) == shown {
                self.offer_start_retry();
            } else {
                self.report(failure);
            }
        }
        self.redraw |= changed;
        changed
    }

    #[must_use]
    pub fn failed_start(&self) -> Option<&Tab> {
        self.tab().filter(|tab| tab.can_retry())
    }

    /// Say why the tab on show has no shell, with a Retry beside it. The
    /// notice stays while that tab is on show, through keys and presses, since
    /// the tab stays without a shell until the person tries again or closes it.
    fn offer_start_retry(&mut self) {
        let Some((id, trouble)) = self
            .failed_start()
            .map(|tab| (tab.id, tab.trouble.clone().unwrap_or_default()))
        else {
            return;
        };
        self.report(trouble);
        self.retry_offer = Some(RetryOffer::Start(id));
    }

    fn withdraw_start_failure(&mut self) {
        if matches!(self.retry_offer, Some(RetryOffer::Start(_))) {
            self.retry_offer = None;
            if self.status.clear() {
                self.moved_controls.borrow_mut().reset();
                self.refit();
            }
        }
    }

    fn settle_start_failure(&mut self) {
        let shown = self.failed_start().map(|tab| tab.id);
        let offered = match self.retry_offer {
            Some(RetryOffer::Start(id)) => Some(id),
            _ => None,
        };
        if offered.is_some() && offered != shown {
            self.withdraw_start_failure();
        }
        if shown.is_some() && offered != shown {
            self.offer_start_retry();
        }
    }

    #[must_use]
    pub fn retry_offered(&self) -> Option<&RetryOffer> {
        if self.status.is_empty() {
            return None;
        }
        self.retry_offer.as_ref().filter(|offer| match offer {
            RetryOffer::Start(id) => self.failed_start().map(|tab| tab.id) == Some(*id),
            RetryOffer::Link(_) => true,
        })
    }

    fn retry(&mut self) {
        match self.retry_offered().cloned() {
            Some(RetryOffer::Start(id)) => {
                self.retry_start(id);
            }
            Some(RetryOffer::Link(address)) => {
                self.retry_offer = None;
                self.clear_notice();
                self.effects.push(Effect::OpenLink(address));
            }
            None => {}
        }
    }

    /// Say that the link at `address` could not be opened, and why, with a
    /// Retry that asks for it again. The address is on the screen the person
    /// clicked, so the notice names the reason rather than repeating it.
    pub fn report_link_failure(&mut self, address: String, reason: &str) {
        self.report_localized("Could not open that link.", Some(reason.to_owned()));
        self.retry_offer = Some(RetryOffer::Link(address));
    }

    /// Unconditionally close a tab and its shell (ending the window if last), used directly when a
    /// shell exits on its own.
    /// User-initiated closes must go through `Self::request_close_tab` first so running programs
    /// prompt for confirmation.
    pub fn close_tab(&mut self, index: usize) {
        let Some(id) = self.tabs.get(index).map(|tab| tab.id) else {
            return;
        };
        drop(self.take_tab(id));
    }

    /// Remove and return a live tab (shell, screen, scrollback, pending input) for both closing and
    /// moving to another window.
    /// Ends this window if the last tab was taken.
    #[must_use]
    pub fn take_tab(&mut self, id: u64) -> Option<Tab> {
        let index = self.tabs.iter().position(|tab| tab.id == id)?;
        let tab = self.tabs.remove(index);
        // The glyphs drawn only for the tab that left go with it, whether it
        // closed or was carried to another window.
        self.fonts
            .reconcile_tabs(self.tabs.iter().map(|tab| tab.id));
        if matches!(self.buttons.armed(), Some(Control::Tab(pressed) | Control::CloseTab(pressed)) if *pressed == id)
        {
            self.buttons.cancel();
            self.stable_tabs.release();
        }
        if self.tab_press == Some(id) {
            self.tab_press = None;
            self.tab_reorder.cancel();
        }
        if self.carried == Some(id) {
            self.carried = None;
        }
        self.forget_stale_question();
        self.forget_stale_menu();
        self.selection = None;
        self.redraw = true;
        if self.tabs.is_empty() {
            self.search.close();
            self.exit = true;
            self.settle_subjects();
            return Some(tab);
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        } else if index < self.active {
            self.active -= 1;
        }
        self.effects.push(Effect::Retitle);
        self.reconcile_search(None);
        self.settle_subjects();
        self.settle_start_failure();
        Some(tab)
    }

    /// Adopt a tab carried from another SeedTerm process at `before` under a fresh local ID; errors
    /// if `Tab::adopt` fails.
    pub fn adopt_carried(
        &mut self,
        arrived: ArrivedTab,
        shell: Option<crate::pty::CarriedShell>,
        before: usize,
    ) -> Result<u64, String> {
        let id = self.next_tab_number();
        let tab = Tab::adopt(id, arrived, shell)?;
        self.adopt_tab(tab, before);
        Ok(id)
    }

    /// Insert an adopted tab at `before` and show it; calls `refit` so the arriving tab updates to
    /// this window's size and notifies its shell of the resize.
    pub fn adopt_tab(&mut self, tab: Tab, before: usize) {
        let index = before.min(self.tabs.len());
        self.tabs.insert(index, tab);
        self.smooth_scroll = None;
        self.active = index;
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.rang = false;
        }
        self.drop_mark = None;
        self.refit();
        self.effects.push(Effect::Retitle);
        self.settle_subjects();
        self.settle_start_failure();
    }

    /// Strip index where a carried tab drops: before the tab whose left half contains the pointer,
    /// or after the last tab elsewhere (including over the terminal grid).
    #[must_use]
    pub fn drop_index(&self, x: f64, y: f64) -> usize {
        layout::compute(self)
            .tabs
            .landing(x, y)
            .unwrap_or(self.tabs.len())
    }

    /// Refuses carried tab drops while a close-confirmation prompt is active so an unacknowledged
    /// tab cannot land behind the modal.
    #[must_use]
    pub const fn takes_a_carried_tab(&self) -> bool {
        self.confirm.is_none()
    }

    pub fn tab_carried_over(&mut self, x: f64, y: f64) -> bool {
        let mark = Some(self.drop_index(x, y));
        let moved = mark != self.drop_mark;
        self.drop_mark = mark;
        self.redraw |= moved;
        moved
    }

    pub fn tab_carried_away(&mut self) -> bool {
        let changed = self.drop_mark.take().is_some();
        self.redraw |= changed;
        changed
    }

    pub fn tab_drag_ended(&mut self) {
        if self.carried.take().is_some() || self.drop_mark.take().is_some() {
            self.redraw = true;
        }
    }

    pub fn request_close_tab(&mut self, index: usize) {
        let Some(id) = self.tabs.get(index).map(|tab| tab.id) else {
            return;
        };
        if self.tabs[index].pty.is_some() {
            self.begin_close_check(CloseIntent::Tab(id));
        } else {
            self.request_close_tab_now(index);
        }
    }

    fn request_close_tab_now(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let question_message = tab_close_question(tab);
        let Some(program) = tab.running_program() else {
            // Text typed at a tab whose shell has not started yet exists
            // nowhere else, so closing the tab asks before throwing it away.
            if tab.holds_unsent_input() {
                let detail_message = crate::locale::Description::bounded(crate::locale::owned(
                    "What was typed in this tab has not reached a shell yet, and closing the tab discards it.",
                    &[],
                    None,
                ));
                let id = tab.id;
                self.ask_with(CloseIntent::Tab(id), question_message, detail_message);
            } else {
                self.close_tab(index);
            }
            return;
        };
        let detail_message = if program.len() > 4096 {
            crate::locale::Description::with_detail(
                crate::locale::owned(
                    "The following program is still running in this tab. Closing the tab ends it.",
                    &[],
                    None,
                ),
                program,
            )
        } else {
            crate::locale::Description::bounded(crate::locale::owned(
                "{program} is still running in it, and closing the tab ends it.",
                &[("program", &program)],
                None,
            ))
        };
        let id = tab.id;
        self.ask_with(CloseIntent::Tab(id), question_message, detail_message);
    }

    /// Ask `intent`'s question in words that follow a change of language.
    fn ask_with(
        &mut self,
        intent: CloseIntent,
        question_message: crate::locale::Description,
        detail_message: crate::locale::Description,
    ) {
        self.ask(intent, question_message.render(), detail_message.render());
        if let Some(asked) = &mut self.confirm {
            asked.question_message = Some(question_message);
            asked.detail_message = Some(detail_message);
        }
    }

    pub fn request_close_other_tabs(&mut self, keep_id: u64) {
        if self.tabs.len() <= 1 || !self.tabs.iter().any(|tab| tab.id == keep_id) {
            return;
        }
        if self
            .tabs
            .iter()
            .any(|tab| tab.id != keep_id && tab.pty.is_some())
        {
            self.begin_close_check(CloseIntent::OtherTabs(keep_id));
        } else {
            self.request_close_other_tabs_now(keep_id);
        }
    }

    fn request_close_other_tabs_now(&mut self, keep_id: u64) {
        if self.tabs.len() <= 1 || !self.tabs.iter().any(|tab| tab.id == keep_id) {
            return;
        }
        let running: Vec<String> = self
            .tabs
            .iter()
            .filter(|tab| tab.id != keep_id)
            .filter_map(Tab::running_program)
            .collect();
        let Some(first) = running.first() else {
            if self
                .tabs
                .iter()
                .any(|tab| tab.id != keep_id && tab.holds_unsent_input())
            {
                self.ask_with(
                    CloseIntent::OtherTabs(keep_id),
                    crate::locale::Description::bounded(crate::locale::owned(
                        "Close other tabs?",
                        &[],
                        None,
                    )),
                    crate::locale::Description::bounded(crate::locale::owned(
                        "What was typed in another tab that has no shell yet has not reached one, and closing the other tabs discards it.",
                        &[],
                        None,
                    )),
                );
            } else {
                self.close_other_tabs(keep_id);
            }
            return;
        };
        let detail_message = if first.len() > 4096 {
            let message = if running.len() == 1 {
                crate::locale::owned(
                    "The following program is still running. Closing the other tabs ends it.",
                    &[],
                    None,
                )
            } else {
                crate::locale::owned(
                    "close.other_tabs_programs",
                    &[],
                    Some((running.len() - 1) as u64),
                )
            };
            crate::locale::Description::with_detail(message, first.clone())
        } else {
            crate::locale::Description::bounded(match running.len() {
                1 => crate::locale::owned(
                    "{first} is still running, and closing the other tabs ends it.",
                    &[("first", first)],
                    None,
                ),
                count => crate::locale::owned(
                    "{first} and other programs are still running in other tabs",
                    &[("first", first)],
                    Some((count - 1) as u64),
                ),
            })
        };
        self.ask_with(
            CloseIntent::OtherTabs(keep_id),
            crate::locale::Description::bounded(crate::locale::owned(
                "Close other tabs?",
                &[],
                None,
            )),
            detail_message,
        );
    }

    fn close_other_tabs(&mut self, keep_id: u64) {
        if !self.tabs.iter().any(|tab| tab.id == keep_id) {
            return;
        }
        let others: Vec<u64> = self
            .tabs
            .iter()
            .filter(|tab| tab.id != keep_id)
            .map(|tab| tab.id)
            .collect();
        self.reconciling_tabs = true;
        for id in others {
            drop(self.take_tab(id));
        }
        self.reconciling_tabs = false;
        self.reconcile_search(None);
        self.settle_subjects();
    }

    /// Close the window, prompting first if any tab has a running shell; the prompt reports the
    /// total count of running tabs rather than only the active one.
    pub fn request_close_window(&mut self) {
        if self.tabs.iter().any(|tab| tab.pty.is_some()) {
            self.begin_close_check(CloseIntent::Window);
        } else {
            self.request_close_window_now();
        }
    }

    fn request_close_window_now(&mut self) {
        let running: Vec<String> = self.tabs.iter().filter_map(Tab::running_program).collect();
        let Some(first) = running.first() else {
            if self.tabs.iter().any(Tab::holds_unsent_input) {
                self.ask_with(
                    CloseIntent::Window,
                    crate::locale::Description::bounded(crate::locale::owned(
                        "Close SeedTerm?",
                        &[],
                        None,
                    )),
                    crate::locale::Description::bounded(crate::locale::owned(
                        "What was typed in a tab that has no shell yet has not reached one, and closing SeedTerm discards it.",
                        &[],
                        None,
                    )),
                );
            } else {
                self.exit = true;
            }
            return;
        };
        let detail_message = if first.len() > 4096 {
            let message = if running.len() == 1 {
                crate::locale::owned(
                    "The following program is still running. Closing SeedTerm ends it.",
                    &[],
                    None,
                )
            } else {
                crate::locale::owned(
                    "close.other_programs",
                    &[],
                    Some((running.len() - 1) as u64),
                )
            };
            crate::locale::Description::with_detail(message, first.clone())
        } else {
            crate::locale::Description::bounded(match running.len() {
                1 => crate::locale::owned(
                    "{first} is still running, and closing SeedTerm ends it.",
                    &[("first", first)],
                    None,
                ),
                count => crate::locale::owned(
                    "{first} and other programs are still running",
                    &[("first", first)],
                    Some((count - 1) as u64),
                ),
            })
        };
        let detail = detail_message.render();
        self.ask(
            CloseIntent::Window,
            crate::locale::text("Close SeedTerm?").to_owned(),
            detail,
        );
        if let Some(asked) = &mut self.confirm {
            asked.question_message = Some(crate::locale::Description::bounded(
                crate::locale::owned("Close SeedTerm?", &[], None),
            ));
            asked.detail_message = Some(detail_message);
        }
    }

    fn begin_close_check(&mut self, intent: CloseIntent) {
        self.close_check.take();
        let mut sources = Vec::new();
        for tab in &self.tabs {
            match intent {
                CloseIntent::Tab(id) if id != tab.id => continue,
                CloseIntent::OtherTabs(keep_id) if tab.id == keep_id => continue,
                _ => {}
            }
            if let Some(pty) = &tab.pty {
                match pty.close_source() {
                    Ok(Some(source)) => sources.push((tab.id, source)),
                    Ok(None) => {}
                    Err(error) => {
                        self.report(error.to_string());
                        return;
                    }
                }
            }
        }
        let task = match crate::startup::Task::spawn(&self.close_pool, move |stop| {
            let mut results = Vec::new();
            for (id, source) in sources {
                if stop.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                results.push((id, source.inspect()?));
            }
            Ok(results)
        }) {
            Ok(task) => task,
            Err(error) => {
                self.report(error.to_string());
                return;
            }
        };
        self.close_sequence = self.close_sequence.wrapping_add(1);
        self.close_check = Some(CloseCheck {
            intent,
            tabs: self.tabs.iter().map(|tab| tab.id).collect(),
            task,
        });
    }
    pub fn close_check_sequence(&self) -> Option<u64> {
        self.close_check.as_ref().map(|_| self.close_sequence)
    }
    pub fn close_check_fd(&self) -> Option<(u64, std::os::fd::BorrowedFd<'_>)> {
        self.close_check
            .as_ref()
            .map(|check| (self.close_sequence, check.task.fd()))
    }
    fn receive_close_check(&mut self) {
        let Some(result) = self
            .close_check
            .as_ref()
            .and_then(|check| check.task.take())
        else {
            return;
        };
        let check = self.close_check.take().expect("completed close check");
        let results = match result {
            Ok(results) => results,
            Err(error) => {
                self.ask_with(
                    check.intent,
                    crate::locale::Description::bounded(crate::locale::owned(
                        "Close without checking shell jobs?",
                        &[],
                        None,
                    )),
                    crate::locale::Description::with_detail(
                        crate::locale::owned(
                            "The shell's jobs could not be checked. Closing may end running or suspended work.",
                            &[],
                            None,
                        ),
                        error.to_string(),
                    ),
                );
                return;
            }
        };
        if matches!(
            check.intent,
            CloseIntent::Window | CloseIntent::OtherTabs(_)
        ) && check.tabs != self.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>()
        {
            self.report_localized(
                "The terminals changed while closing was being checked. Close again to check them.",
                None,
            );
            return;
        }
        for (id, program) in results {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
                tab.inspected_program = Some(program);
            }
        }
        match check.intent {
            CloseIntent::Tab(id) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    self.request_close_tab_now(index);
                }
            }
            CloseIntent::OtherTabs(keep_id) => self.request_close_other_tabs_now(keep_id),
            CloseIntent::Window => self.request_close_window_now(),
        }
        for tab in &mut self.tabs {
            tab.inspected_program = None;
        }
    }

    fn ask(&mut self, intent: CloseIntent, question: String, detail: String) {
        self.clear_notice();
        self.close_menu();
        self.tab_hover.dismiss();
        // A question replaces whatever was being dragged or selected under it,
        // so the press that answers it cannot also finish something else.
        self.dragging = None;
        self.drag_scroll_next = None;
        self.buttons.cancel();
        self.smooth_scroll = None;
        self.confirm = Some(Confirm {
            intent,
            question,
            detail,
            question_message: None,
            detail_message: None,
        });
        self.redraw = true;
        self.settle_subjects();
    }

    pub fn confirm_close(&mut self) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        self.redraw = true;
        match confirm.intent {
            CloseIntent::Window => self.exit = true,
            CloseIntent::OtherTabs(keep_id) => self.close_other_tabs(keep_id),
            CloseIntent::Tab(id) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    self.close_tab(index);
                }
            }
        }
        self.settle_subjects();
    }

    pub fn cancel_close(&mut self) {
        self.close_check.take();
        if self.confirm.take().is_some() {
            self.redraw = true;
        }
        self.settle_subjects();
    }

    /// Take away a question about a tab that has gone. A shell ending on its
    /// own is the ordinary way that happens, and closing what is no longer
    /// there would close whichever tab had taken its place.
    fn forget_stale_question(&mut self) {
        let stale = match self.confirm.as_ref().map(|confirm| confirm.intent) {
            Some(CloseIntent::Tab(id)) => !self.tabs.iter().any(|tab| tab.id == id),
            Some(CloseIntent::OtherTabs(keep_id)) => {
                self.tabs.len() <= 1 || !self.tabs.iter().any(|tab| tab.id == keep_id)
            }
            Some(CloseIntent::Window) => self.tabs.is_empty(),
            None => false,
        };
        if stale {
            self.confirm = None;
            self.redraw = true;
        }
    }

    pub fn select_tab(&mut self, index: usize) {
        if index >= self.tabs.len() || index == self.active {
            return;
        }
        self.close_menu();
        self.smooth_scroll = None;
        self.active = index;
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.rang = false;
        }
        self.selection = None;
        // Another tab is another scrollback: what was found in the last one
        // stands nowhere in this one.
        self.find();
        self.redraw = true;
        self.effects.push(Effect::Retitle);
        self.settle_subjects();
        self.settle_start_failure();
    }

    fn step_tab(&mut self, step: tabs::Step) {
        if self.tabs.len() < 2 {
            return;
        }
        self.select_tab(tabs::stepped(self.active, self.tabs.len(), step));
    }

    #[must_use]
    pub fn window_title(&self) -> String {
        match self.tab() {
            Some(tab) => format!("{} — SeedTerm", tab.title()),
            None => "SeedTerm".to_owned(),
        }
    }

    pub(crate) fn refresh_reader(&mut self) {
        if let Some(tab) = self.tabs.get(self.active) {
            self.reader.reconcile(tab.id, &tab.screen);
        }
    }

    fn retire_ended_tabs(&mut self, ended: Vec<u64>) -> bool {
        self.reconciling_tabs = true;
        let mut changed = false;
        for id in ended {
            if self
                .tabs
                .iter()
                .any(|tab| tab.id == id && tab.completed() && !tab.hold_completed)
            {
                drop(self.take_tab(id));
                changed = true;
            }
        }
        self.reconciling_tabs = false;
        self.reconcile_search(None);
        changed
    }

    /// Read every shell, and close the tabs whose shells have ended. Answers
    /// whether anything changed.
    pub fn poll_shells(&mut self) -> bool {
        self.receive_file_arguments();
        self.receive_close_check();
        let mut changed = self.receive_starts();
        let mut any_arrived = false;
        let mut ended = Vec::new();
        let mut extension_notice = false;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let running = tab.pty.is_some();
            let (arrived, finished) = tab.poll();
            any_arrived |= arrived;
            if index == self.active {
                extension_notice |= tab.screen.take_extension_notice().is_some();
            }
            if running && finished && tab.trouble.is_none() {
                let message = if tab.title().len() > 4096 {
                    crate::locale::Description::with_detail(
                        crate::locale::owned("This tab has ended.", &[], None),
                        tab.title().into(),
                    )
                } else {
                    crate::locale::Description::bounded(crate::locale::owned(
                        "{title} (ended)",
                        &[("title", tab.title())],
                        None,
                    ))
                };
                tab.ended_title = Some(message.render());
                tab.ended_message = Some(message);
                tab.pty.take();
                tab.flush();
                changed = true;
            }
            if tab.completed() && !tab.hold_completed {
                ended.push(tab.id);
            }
            if tab.screen.bell {
                tab.screen.bell = false;
                if index == self.active {
                    if !seeddesk_ui::appearance::reduced_motion() {
                        self.flash = true;
                        self.redraw = true;
                        self.effects.push(Effect::Bell);
                    }
                } else {
                    // A bell in a tab nobody is looking at is a message about
                    // that tab, so it waits on the tab rather than flashing a
                    // window the person is using for something else.
                    tab.rang = true;
                }
            }
        }
        if extension_notice {
            self.report_owned(crate::locale::owned("Some accents and other combining marks in this tab's output were left out: the tab already holds as many as it can keep. The text around them is unchanged.", &[], None), None);
        }
        if let Some(ended) = self.stable_tabs.offer(ended) {
            changed |= self.retire_ended_tabs(ended);
        }
        if changed {
            self.redraw = true;
        }
        self.output_changed |= any_arrived;
        changed |= any_arrived;
        if changed {
            self.effects.push(Effect::Retitle);
        }
        self.reconcile_search(None);
        self.refresh_reader();
        changed
    }

    #[cfg(test)]
    pub fn flush_shells(&mut self) {
        for tab in &mut self.tabs {
            tab.flush();
        }
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        if width == self.width && height == self.height {
            return;
        }
        self.close_menu();
        self.width = width.max(1);
        self.height = height.max(1);
        self.refit();
    }

    pub fn rescaled(&mut self, scale: i32) {
        let scale = scale.max(1);
        if scale == self.scale {
            return;
        }
        self.close_menu();
        self.scale = scale;
        self.remeasure();
        self.refit();
    }

    pub fn zoom(&mut self, steps: i32) -> bool {
        self.desktop_text_size = false;
        let wanted =
            (self.text_size + steps).clamp(theme::MINIMUM_TEXT_SIZE, theme::MAXIMUM_TEXT_SIZE);
        if wanted == self.text_size {
            return false;
        }
        self.text_size = wanted;
        self.remeasure();
        self.refit();
        true
    }

    /// Touchpad pinch-to-zoom over the terminal window, scaling cleanly from
    /// the gesture's starting text size and restoring it if cancelled.
    pub fn pinch(&mut self, pinch: &seeddesk_app_window::shell::Pinch) -> bool {
        use seeddesk_app_window::shell::Pinch;
        if self.confirm.is_some() || self.menu.is_some() {
            self.pinch_base = None;
            return false;
        }
        match *pinch {
            Pinch::Began { .. } => {
                self.pinch_base = Some((self.text_size, self.desktop_text_size));
                false
            }
            Pinch::Moved { scale, .. } => {
                let Some((base, _)) = self.pinch_base else {
                    return false;
                };
                if !(scale.is_finite() && scale > 0.0) {
                    return false;
                }
                let wanted = ((f64::from(base) * scale).round() as i32)
                    .clamp(theme::MINIMUM_TEXT_SIZE, theme::MAXIMUM_TEXT_SIZE);
                if wanted == self.text_size {
                    return false;
                }
                self.desktop_text_size = false;
                self.text_size = wanted;
                self.remeasure();
                self.refit();
                true
            }
            Pinch::Ended { cancelled } => {
                let Some((base, was_desktop)) = self.pinch_base.take() else {
                    return false;
                };
                if !cancelled {
                    return false;
                }
                self.desktop_text_size = was_desktop;
                if self.text_size == base {
                    return false;
                }
                self.text_size = base;
                self.remeasure();
                self.refit();
                true
            }
        }
    }

    /// Updates hover-tooltip tracking for truncated/clipped tabs on the shell clock.
    pub fn update_tab_hover(&mut self, now: std::time::Instant) {
        let target = if self.confirm.is_some()
            || self.menu.is_some()
            || self.carried.is_some()
            || self.dragging.is_some()
            || self.link.is_some()
        {
            None
        } else if let Some(Control::Tab(id)) = self.hovered {
            let layout = layout::compute(self);
            self.tabs
                .iter()
                .position(|tab| tab.id == id)
                .filter(|&index| layout::tab_title_truncated(self, &layout.tabs, index))
                .map(|_| id)
        } else {
            None
        };
        if self.tab_hover.pointer_over(target, now) {
            self.redraw = true;
        }
    }

    #[must_use]
    pub fn tab_tooltip_wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        self.tab_hover.wait(now)
    }

    pub fn step_tab_tooltip(&mut self, now: std::time::Instant) -> bool {
        if !self.tab_hover.tick(now) {
            return false;
        }
        let valid = self.tab_hover.shown().copied().is_some_and(|id| {
            let layout = layout::compute(self);
            self.tabs
                .iter()
                .position(|tab| tab.id == id)
                .is_some_and(|index| layout::tab_title_truncated(self, &layout.tabs, index))
        });
        if valid {
            self.redraw = true;
            true
        } else {
            self.tab_hover.dismiss();
            false
        }
    }

    /// Surface-local logical focus rectangle for desktop magnification:
    /// modal close confirmation, active context menu item/panel, focused Find
    /// query field, or the active terminal cursor cell (or `offscreen` when
    /// scrolled up away from the live cursor).
    #[must_use]
    pub fn focus_geometry(&self) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        use seeddesk_ui::accessibility::geometry::FocusGeometry;
        use seeddesk_ui::composition::CursorRectangle;

        let rect = |r: Rect| CursorRectangle {
            x: r.x,
            y: r.y,
            width: r.width.max(1),
            height: r.height.max(1),
        };
        let layout = layout::compute(self);
        if let Some(dialog) = &layout.dialog {
            if !dialog.frame.panel.is_empty() {
                return Some(FocusGeometry::visible(
                    "confirm-dialog",
                    rect(dialog.frame.panel),
                ));
            }
        }
        if let (Some(open), Some(placed)) = (self.menu.as_ref(), layout.menu.as_ref()) {
            if let Some(index) = open.highlighted {
                if let Some(row) = placed.frame.rows.get(index).filter(|r| !r.is_empty()) {
                    return Some(FocusGeometry::visible(
                        format!("context-menu-item-{index}"),
                        rect(*row),
                    ));
                }
            }
            if !placed.frame.panel.is_empty() {
                return Some(FocusGeometry::visible(
                    "context-menu",
                    rect(placed.frame.panel),
                ));
            }
        }
        if self.search.bar.is_open() && self.search.bar.has_keys() {
            if let Some(bar) = layout.search {
                if !bar.bar.query.area.is_empty() {
                    return Some(FocusGeometry::visible(
                        format!("field-{}", self.search.bar.field().focus_identity()),
                        rect(bar.bar.query.area),
                    ));
                }
            }
        }
        let tab = self.tab()?;
        let target = format!("terminal-tab-{}", tab.id);
        let screen = &tab.screen;
        if !screen.at_bottom() {
            return Some(FocusGeometry::offscreen(target));
        }
        let cursor = screen.cursor_position();
        let Some(row) = cursor
            .row
            .checked_sub(screen.first_visible_row())
            .filter(|row| *row < layout.rows)
        else {
            return Some(FocusGeometry::offscreen(target));
        };
        let line = screen.visible_line(row);
        let column = if cursor.column > 0
            && line.is_some_and(|line| line.cell(cursor.column).is_wide_tail())
        {
            cursor.column - 1
        } else {
            cursor.column
        };
        let width = if line
            .is_some_and(|line| column + 1 < line.columns() && line.cell(column + 1).is_wide_tail())
        {
            2
        } else {
            1
        };
        let device = layout.cell_box(row, column, width).intersect(layout.grid);
        if device.is_empty() {
            return Some(FocusGeometry::offscreen(target));
        }
        let scale = self.scale.max(1);
        let (x, y) = (device.x.div_euclid(scale), device.y.div_euclid(scale));
        let logical = Rect::new(
            x,
            y,
            ((device.right() + scale - 1).div_euclid(scale) - x).max(1),
            ((device.bottom() + scale - 1).div_euclid(scale) - y).max(1),
        );
        Some(FocusGeometry::visible(target, rect(logical)))
    }

    /// Deterministic hash over every structural property that can change
    /// `inspect::appearance_inventory` or `command_table()`. Visual-only state
    /// (cursor blink, hover highlight, visual bell, link hover, tab tooltip,
    /// in-screen cell edits with unchanged scrollback geometry, selection drag
    /// while non-empty) is intentionally excluded so AT-SPI reuses cached
    /// controls without re-walking the window.
    #[must_use]
    pub fn controls_revision(&self, appearance_stamp: (u32, u64, bool)) -> u64 {
        struct Hasher(u64);
        impl Hasher {
            fn bytes(&mut self, bytes: &[u8]) {
                for &b in bytes {
                    self.0 ^= u64::from(b);
                    self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
                }
            }
            fn u64(&mut self, v: u64) {
                self.bytes(&v.to_le_bytes());
            }
            fn i32(&mut self, v: i32) {
                self.bytes(&v.to_le_bytes());
            }
            fn str(&mut self, s: &str) {
                self.u64(s.len() as u64);
                self.bytes(s.as_bytes());
            }
        }
        let mut h = Hasher(0xcbf2_9ce4_8422_2325);

        h.i32(self.width);
        h.i32(self.height);
        h.i32(self.scale);
        h.i32(self.text_size);
        h.i32(self.metrics.advance);
        h.i32(self.metrics.ascent);
        h.i32(self.metrics.height);
        h.u64(u64::from(self.focused));
        h.u64(self.active as u64);
        h.i32(self.tab_scroll);
        h.u64(u64::from(
            self.selection
                .is_some_and(|selection| !selection.is_empty()),
        ));

        h.u64(self.tabs.len() as u64);
        for tab in &self.tabs {
            h.u64(tab.id);
            h.str(tab.title());
            h.u64(
                u64::from(tab.rang)
                    | (u64::from(tab.ended_title.is_some()) << 1)
                    | (u64::from(tab.is_direct_command()) << 2)
                    | (u64::from(tab.pty.is_some()) << 3)
                    | (u64::from(tab.hold_completed) << 4)
                    | (u64::from(tab.can_retry()) << 5),
            );
        }
        if let Some(tab) = self.tab() {
            h.u64(u64::from(tab.screen.maximum_view() > 0));
            h.u64(tab.screen.first_visible_row() as u64);
            h.u64(tab.screen.total_rows() as u64);
        }

        let bar = &self.search.bar;
        h.u64(u64::from(bar.is_open()));
        if bar.is_open() {
            h.u64(u64::from(bar.has_keys()));
            h.str(bar.query());
            h.str(&bar.readout());
            let opts = bar.options();
            h.u64(
                u64::from(opts.match_case)
                    | (u64::from(opts.whole_word) << 1)
                    | (u64::from(bar.enabled(find_bar::Part::Earlier)) << 2)
                    | (u64::from(bar.enabled(find_bar::Part::Later)) << 3),
            );
        }

        h.u64(u64::from(!self.status.is_empty()));
        if let Some(words) = self.status.words() {
            h.str(&words.text);
        }
        match self.retry_offered() {
            None => h.u64(0),
            Some(RetryOffer::Start(id)) => {
                h.u64(1);
                h.u64(*id);
            }
            Some(RetryOffer::Link(_)) => h.u64(2),
        }

        h.u64(u64::from(self.confirm.is_some()));
        if let Some(confirm) = &self.confirm {
            h.str(&confirm.question);
            h.str(&confirm.detail);
        }

        h.u64(u64::from(self.menu.is_some()));
        if let Some(open) = &self.menu {
            h.i32(open.anchor.0);
            h.i32(open.anchor.1);
            match &open.kind {
                ContextMenuKind::Grid { link } => {
                    h.u64(1);
                    h.u64(u64::from(link.is_some()));
                    if let Some(address) = link {
                        h.str(address);
                    }
                }
                ContextMenuKind::Tab { tab_id } => {
                    h.u64(2);
                    h.u64(*tab_id);
                }
            }
        }

        let now = seeddesk_ui::clock::behaviour();
        let moved = self.moved_controls.borrow();
        let inactive: Vec<Rect> = moved.inactive_rects(now).copied().collect();
        h.u64(inactive.len() as u64);
        for area in inactive {
            h.i32(area.x);
            h.i32(area.y);
            h.i32(area.width);
            h.i32(area.height);
        }

        h.u64(
            seeddesk_app_services::regional::preferences()
                .language
                .index() as u64,
        );
        h.u64(u64::from(appearance_stamp.0));
        h.u64(appearance_stamp.1);
        h.u64(u64::from(appearance_stamp.2));
        let adopted = seeddesk_ui::appearance::current();
        h.u64(u64::from(adopted.schema));
        h.u64(adopted.revision);
        h.u64(u64::from(adopted.preferences.text_size.percent()));
        h.str(&adopted.preferences.accent.stored());
        h.0
    }

    /// Snapshot of terminal text/caret/selection identity used alongside
    /// [`Self::controls_revision`] to recognise pure look-only repaints
    /// (cursor blink, pointer hover, visual bell, tooltips) for `Desk::damage_look`.
    #[must_use]
    pub fn text_state_stamp(&self) -> TextStateStamp {
        let Some(tab) = self.tab() else {
            return TextStateStamp {
                tab: None,
                identity: (0, 0),
                cursor: (0, 0),
                selection: self.selection,
            };
        };
        let cursor = tab.screen.cursor_position();
        TextStateStamp {
            tab: Some(tab.id),
            identity: tab.screen.identity(),
            cursor: (cursor.row, cursor.column),
            selection: self.selection,
        }
    }

    pub fn appearance_changed(&mut self) {
        self.pointer_left();
        let _ = self.status.refresh_language();
        for tab in &mut self.tabs {
            if let Some(message) = &tab.ended_message {
                tab.ended_title = Some(message.render());
            }
            if let Some((key, detail)) = &tab.trouble_detail {
                tab.trouble = Some(format!("{} {detail}", crate::locale::text(key)));
            }
            tab.fallback =
                crate::locale::message("Terminal {number}", &[("number", &tab.id.to_string())]);
        }
        if let Some(asked) = &mut self.confirm {
            if let Some(message) = &asked.question_message {
                asked.question = message.render();
            }
            if let Some(message) = &asked.detail_message {
                asked.detail = message.render();
            }
        }
        self.effects.push(Effect::Retitle);
        self.dragging = None;
        if self.desktop_text_size {
            self.text_size = seeddesk_ui::appearance::metric(theme::role_default_text_size());
        }
        self.remeasure();
        self.refit();
    }

    fn remeasure(&mut self) {
        // Masks drawn at the size or in the face this window no longer uses
        // would never be drawn again.
        self.fonts.retire_typography(self.text_size * self.scale);
        self.metrics = self.fonts.cell(self.text_size * self.scale);
    }

    fn refit(&mut self) {
        let layout = layout::compute(self);
        let columns = u16::try_from(layout.columns).unwrap_or(u16::MAX);
        let rows = u16::try_from(layout.rows).unwrap_or(u16::MAX);
        let pixels = grid_pixels(&layout);
        for tab in &mut self.tabs {
            tab.screen.resize(layout.columns, layout.rows);
            if let Some(pty) = tab.pty.as_ref() {
                pty.resize_pixels(columns, rows, pixels);
            }
        }
        self.selection = None;
        self.reconcile_search(None);
        self.redraw = true;
    }

    pub fn set_unicode_preedit(&mut self, preedit: Option<String>) -> bool {
        if self.unicode_preedit == preedit {
            return false;
        }
        self.unicode_preedit = preedit;
        self.redraw = true;
        true
    }

    /// Track `DEC 2026` synchronized-output start times on the shell clock.
    pub fn settle_sync(&mut self, now: std::time::Instant) {
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if tab.screen.modes.synchronized_output {
                tab.sync_output_since.get_or_insert(now);
            } else if tab.sync_output_since.take().is_some() && index == self.active {
                self.output_changed = true;
            }
        }
    }

    #[must_use]
    pub fn holding_sync_output(&self, now: std::time::Instant) -> bool {
        self.tab().is_some_and(|tab| {
            tab.screen.modes.synchronized_output
                && tab
                    .sync_output_since
                    .is_some_and(|since| now.saturating_duration_since(since) < SYNC_OUTPUT_TIMEOUT)
        })
    }

    #[must_use]
    pub fn sync_output_wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        let tab = self.tab()?;
        if !tab.screen.modes.synchronized_output {
            return None;
        }
        let since = tab.sync_output_since?;
        let deadline = since + SYNC_OUTPUT_TIMEOUT;
        (now < deadline).then(|| deadline.saturating_duration_since(now))
    }

    pub(crate) fn report_localized(&mut self, key: &'static str, detail: Option<String>) {
        self.report_owned(crate::locale::owned(key, &[], None), detail);
    }

    pub(crate) fn report_owned(
        &mut self,
        message: seeddesk_app_services::regional::OwnedMessage,
        detail: Option<String>,
    ) {
        let _ = layout::compute(self);
        self.retry_offer = None;
        let (component, key) = (message.component(), message.key());
        self.status
            .say_owned_with_detail(
                message,
                seeddesk_app_widgets::status_line::Tone::Trouble,
                detail.unwrap_or_default(),
            )
            .unwrap_or_else(|_| panic!("invalid {component} message: {key}"));
        self.refit();
    }
    pub fn report(&mut self, trouble: impl Into<String>) {
        // Capture the layout before the exceptional arrival, even if no frame
        // has yet queried it, then keep the screen and PTY in sync with it.
        let _ = layout::compute(self);
        self.retry_offer = None;
        self.status.say(Words::trouble(trouble));
        self.refit();
    }

    fn clear_notice(&mut self) {
        // A tab with no shell keeps saying so, with its Retry, for as long as
        // it is on show: a key typed at it is kept for the shell, not taken
        // as having read the notice.
        if matches!(self.retry_offered(), Some(RetryOffer::Start(_))) {
            return;
        }
        self.retry_offer = None;
        if self.status.clear() {
            // This is the person's own key/action, not an automatic arrival.
            self.moved_controls.borrow_mut().reset();
            self.refit();
        }
        // Another notice may have stood in for a failed start's own; with it
        // gone, the tab on show says again why it has no shell.
        self.settle_start_failure();
    }

    pub fn set_modifiers(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
    }

    pub fn key(&mut self, key: Key, modifiers: Modifiers, typed: Option<&str>) -> bool {
        if self.tab_hover.dismiss() {
            self.redraw = true;
        }
        if self.close_check.take().is_some() && key == Key::Escape {
            return true;
        }

        self.cancel_composition();
        self.modifiers = modifiers;
        self.clear_notice();
        // A question about closing something is the one thing in this window
        // that takes the whole keyboard: every other key would be answering it
        // by accident, and one of the two answers cannot be taken back.
        if self.confirm.is_some() {
            self.window_shortcut(key, modifiers, typed);
            return true;
        }
        if self.menu.is_some() {
            return self.menu_key(key, typed);
        }
        let (_, symbol) = crate::commands::press(key, modifiers, typed);
        if let Some(Asked::Step(toward)) = self.search.bar.asked(symbol, modifiers) {
            // Keyboard navigation owns its newest pending direction independently
            // of a pointer press that began while the controls were disabled.
            self.step_hit(toward);
            return true;
        }
        if self.window_shortcut(key, modifiers, typed) {
            return true;
        }
        if self.search_key(key, modifiers, typed) {
            return true;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        // Typing puts the view back on the live screen, because a key that
        // reaches a prompt nobody can see is a key that seems to have done
        // nothing.
        let bytes = keys::encode(key, modifiers, typed, &tab.screen.modes);
        if bytes.is_empty() {
            return false;
        }
        let moved = tab.screen.scroll_to_bottom();
        tab.send(&bytes);
        let cursor_restored = !self.cursor_on;
        self.cursor_on = true;
        self.output_changed |= cursor_restored;
        self.redraw |= moved;
        moved || cursor_restored
    }

    /// Window shortcuts mostly use Ctrl+Shift to avoid terminal sequences (e.g. Ctrl+C). Exceptions
    /// are zoom/tab-walk keys, Ctrl+Tab/Shift+Tab, Ctrl+T (takes readline ^T; use Esc t), and
    /// Ctrl+W (takes ^W; use Esc Backspace); Ctrl+Shift+T/W also work, and closing prompts while a
    /// program runs.
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        let mut table = crate::commands::definitions();
        let alternate = self.tab().is_some_and(|tab| tab.screen.modes.alternate);
        for entry in &mut table.commands {
            entry.enabled = self.confirm.is_none();
            // Inside full-screen programs (e.g. Vim, nano, htop), let plain
            // Ctrl+W and Ctrl+T reach the program while keeping Ctrl+Shift+W/T.
            if alternate && matches!(entry.action, 1 | 2) {
                entry.shortcuts.retain(|shortcut| shortcut.shift);
            }
        }
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::{
            commands::{Command as E, Shortcut},
            keys::Key as K,
        };
        table.commands.retain(|entry| entry.action != 5);
        let find = seeddesk_app_widgets::commands::find_commands(
            &self.search.bar,
            crate::locale::text("Find"),
        )
        .map(|asked| match asked {
            Asked::Open => 5,
            Asked::Step(Toward::Earlier) => 21,
            Asked::Step(Toward::Later) => 22,
            Asked::Close => 23,
            asked => seeddesk_app_widgets::commands::find_id(asked),
        });
        table
            .commands
            .extend(find.commands.into_iter().map(|mut entry| {
                entry.enabled &= self.confirm.is_none() && self.tab().is_some();
                entry
            }));
        table.commands.extend(
            [
                E::new(
                    31,
                    crate::locale::text("Scroll up one page"),
                    Common::ChevronUp,
                )
                .shortcut(Shortcut::named(K::PageUp).shift()),
                E::new(
                    32,
                    crate::locale::text("Scroll down one page"),
                    Common::ChevronDown,
                )
                .shortcut(Shortcut::named(K::PageDown).shift()),
                E::new(
                    33,
                    crate::locale::text("Start of scrollback"),
                    Common::ChevronUp,
                )
                .shortcut(Shortcut::named(K::Home).shift()),
                E::new(
                    34,
                    crate::locale::text("Latest output"),
                    Common::ChevronDown,
                )
                .shortcut(Shortcut::named(K::End).shift()),
            ]
            .map(|mut c| {
                c.enabled = self.confirm.is_none() && self.tab().is_some();
                c
            }),
        );
        table.commands.extend(
            [
                (
                    35,
                    crate::locale::text("Previous prompt"),
                    Common::ChevronUp,
                    K::Up,
                ),
                (
                    36,
                    crate::locale::text("Next prompt"),
                    Common::ChevronDown,
                    K::Down,
                ),
            ]
            .map(|(action, label, icon, key)| {
                let mut entry = E::new(action, label, icon)
                    .enabled(self.confirm.is_none() && !alternate && self.tab().is_some());
                if !alternate {
                    entry = entry.shortcut(Shortcut::named(key).ctrl().shift());
                }
                entry
            }),
        );
        // What each of these leaves alone matters as much as what it does,
        // so each says so beside its name.
        let tab = self.tab();
        table.commands.extend([
            E::new(
                crate::commands::RESET_DISPLAY,
                crate::locale::text("Reset display"),
                Common::Redo,
            )
            .detail(crate::locale::text(
                "Puts colours, cursor and screen modes back to normal after a program left them garbled. The shell, the text on screen and the scrollback stay.",
            ))
            .enabled(self.confirm.is_none() && tab.is_some()),
            E::new(
                crate::commands::HOLD_OUTPUT,
                crate::locale::text("Keep tab open when the command ends"),
                Common::Grip,
            )
            .detail(crate::locale::text(
                "For a tab running one command instead of a shell: its last output stays on screen after the command ends, until you close the tab.",
            ))
            .checked(tab.is_some_and(|tab| tab.hold_completed))
            .enabled(
                self.confirm.is_none()
                    && tab.is_some_and(|tab| {
                        tab.is_direct_command() && !tab.hold_completed && !tab.completed()
                    }),
            ),
            E::new(
                crate::commands::INSERT_FILENAMES,
                crate::locale::text("Paste file names"),
                Common::Paste,
            )
            .detail(crate::locale::text(
                "Types the files copied in a file manager as quoted paths for a POSIX shell on this computer, without pressing Enter. Paste inserts copied text as it is.",
            ))
            .enabled(self.confirm.is_none() && tab.is_some_and(|tab| tab.pty.is_some())),
        ]);
        for (index, tab) in self.tabs.iter().enumerate() {
            let mut entry = seeddesk_app_widgets::commands::Command::new(
                100 + index as u32,
                if tab.title().len() > 4096 {
                    format!(
                        "{}\n{}",
                        crate::locale::text("Show the following tab."),
                        tab.title()
                    )
                } else {
                    crate::locale::message("Show tab: {title}", &[("title", tab.title())])
                },
                seeddesk_app_drawing::icon::Common::New,
            )
            .enabled(self.confirm.is_none());
            if let Some(digit) = char::from_digit(index as u32 + 1, 10) {
                entry =
                    entry.shortcut(seeddesk_app_widgets::commands::Shortcut::letter(digit).alt());
            }
            table.commands.push(entry);
        }
        table.commands.extend(
            seeddesk_app_widgets::commands::ordering::commands(
                seeddesk_app_widgets::reorder::Axis::Horizontal,
                self.confirm.is_none().then_some(self.active),
                self.tabs.len(),
                crate::locale::text("tab"),
            )
            .commands,
        );
        if self.confirm.is_some() {
            for entry in &mut table.commands {
                entry.enabled = false;
            }
            let mut current = crate::commands::confirmation().commands;
            current.append(&mut table.commands);
            table.commands = current;
        } else if self.menu.is_some() {
            for entry in &mut table.commands {
                entry.enabled = false;
            }
        }
        table
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        match action {
            crate::commands::RESET_DISPLAY => {
                if self.confirm.is_some() {
                    return false;
                }
                let Some(tab) = self.tabs.get_mut(self.active) else {
                    return false;
                };
                tab.screen.reset_display();
                self.smooth_scroll = None;
                self.redraw = true;
                return true;
            }
            crate::commands::HOLD_OUTPUT => {
                let Some(tab) = self
                    .tabs
                    .get_mut(self.active)
                    .filter(|tab| tab.is_direct_command())
                else {
                    return false;
                };
                tab.hold_completed = true;
                return true;
            }
            crate::commands::INSERT_FILENAMES => {
                if self.confirm.is_some() {
                    return false;
                }
                let Some(tab) = self.tab().filter(|tab| tab.pty.is_some()) else {
                    return false;
                };
                self.effects
                    .push(Effect::RequestPaste(PasteDestination::FileArguments(
                        tab.id,
                    )));
                return true;
            }
            _ => {}
        }

        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        if let Some(asked) = seeddesk_app_widgets::commands::find_action(action) {
            self.search_asked(asked);
            return true;
        }
        if let Some(movement) = seeddesk_app_widgets::commands::ordering::movement(
            action,
            seeddesk_app_widgets::reorder::Axis::Horizontal,
            self.active,
            self.tabs.len(),
        ) {
            movement.apply(&mut self.tabs);
            self.active = movement.index(self.active);
            self.redraw = true;
            return true;
        }
        match action {
            crate::commands::KEEP_OPEN => self.cancel_close(),
            crate::commands::CLOSE_CONFIRMED => self.confirm_close(),
            1 => {
                self.open_tab();
            }
            2 => {
                self.request_close_tab(self.active);
            }
            3 => self.copy_selection(),
            4 => self.request_paste(),
            5 => self.open_search(),
            6 => {
                self.zoom(1);
            }
            7 => {
                self.zoom(-1);
            }
            8 => {
                self.text_size = seeddesk_ui::appearance::metric(theme::role_default_text_size());
                self.desktop_text_size = true;
                self.remeasure();
                self.refit();
            }
            9 => self.step_tab(tabs::Step::Next),
            10 => self.step_tab(tabs::Step::Previous),
            11 => self.effects.push(Effect::NewWindow),
            21 => self.step_hit(Toward::Earlier),
            22 => self.step_hit(Toward::Later),
            23 => self.close_search(),
            31..=36 => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    let page = tab.screen.rows.saturating_sub(1) as isize;
                    let moved = match action {
                        31 => tab.screen.scroll_view(page),
                        32 => tab.screen.scroll_view(-page),
                        33 => tab.screen.scroll_view(isize::MAX),
                        34 => tab.screen.scroll_to_bottom(),
                        35 => tab.screen.jump_previous_prompt(),
                        _ => tab.screen.jump_next_prompt(),
                    };
                    self.redraw |= moved;
                }
            }
            index if index >= 100 => {
                self.select_tab(index as usize - 100);
            }
            _ => return false,
        }
        true
    }
    fn window_shortcut(&mut self, key: Key, modifiers: Modifiers, typed: Option<&str>) -> bool {
        let (press, symbol) = crate::commands::press(key, modifiers, typed);
        if let Some(entry) = self.command_table().matching(&press, symbol) {
            self.run_table_command(entry.action);
            return true;
        }
        false
    }

    /// Open the search, or bring the keys back to it with what is typed
    /// there selected. What is selected on the screen is what it starts out
    /// looking for, when that is a piece of one line.
    pub fn open_search(&mut self) {
        let seed = self.selected_text();
        let seed = seed.as_deref().and_then(find_bar::seed);
        let was_open = self.search.bar.is_open();
        self.search.bar.open(seed);
        if !was_open {
            self.search_opened = self.search_opened.wrapping_add(1);
            self.refit();
        }
        self.find();
        self.redraw = true;
        self.settle_subjects();
    }

    pub fn close_search(&mut self) {
        if self.search.bar.is_open() {
            self.search.close();
            self.refit();
        }
        self.redraw = true;
        self.settle_subjects();
    }

    /// Reconcile only the final active subject. Background tabs never invalidate it.
    pub fn reconcile_search(&mut self, navigation: Option<Navigation>) {
        if self.reconciling_tabs {
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            self.search.close();
            return;
        };
        let before = self.search.bar.readout();
        if self.search.subject_replaced(tab.id, &tab.screen)
            && matches!(self.buttons.armed(), Some(Control::Search(_)))
        {
            self.buttons.cancel();
            self.search.release();
        }
        if let Some(line) = self.search.reconcile(tab.id, &tab.screen, navigation) {
            self.show_line(line);
        }
        if let Some(trouble) = self.search.trouble.take() {
            self.report(trouble);
        }
        self.redraw |= before != self.search.bar.readout();
    }
    pub fn receive_search(&mut self, receipt: crate::search::Receipt) {
        self.redraw |= self.search.receive(receipt);
        self.reconcile_search(None);
    }

    fn search_key(&mut self, key: Key, modifiers: Modifiers, typed: Option<&str>) -> bool {
        let (press, symbol) = crate::commands::press(key, modifiers, typed);
        if matches!(key, Key::Enter | Key::KeypadEnter | Key::Function(3)) {
            self.search.keyboard_navigation();
        }
        let find = seeddesk_app_widgets::commands::find_commands(
            &self.search.bar,
            crate::locale::text("Find"),
        );
        if let Some(entry) = find.matching(&press, symbol) {
            if entry.enabled {
                self.search_asked(entry.action);
            }
            return true;
        }
        // Shared text input intercepts the field's own editing keys before this runs; only
        // externally composed characters (e.g. Ctrl+Shift+U) reach this branch.
        if self.search.bar.has_keys()
            && key == Key::Character
            && !modifiers.control
            && !modifiers.logo
        {
            if let Some(text) = typed {
                if self.search.bar.field_mut().insert(text) {
                    self.find();
                }
                self.redraw = true;
                return true;
            }
        }
        false
    }

    fn search_asked(&mut self, asked: Asked) {
        match asked {
            Asked::Open => self.open_search(),
            Asked::Step(toward) => self.step_hit(toward),
            Asked::Close => self.close_search(),
            Asked::Leave | Asked::Toggle(_) | Asked::Replacing(_) => {
                self.search.bar.answer(asked);
                if matches!(asked, Asked::Toggle(_)) {
                    self.find();
                }
                self.redraw = true;
            }
        }
    }

    pub fn find(&mut self) {
        if matches!(self.buttons.armed(), Some(Control::Search(_))) {
            self.buttons.cancel();
            self.search.release();
        }
        self.reconcile_search(Some(Navigation::Reveal));
        self.redraw = true;
    }

    /// Keep only the newest navigation until a result for the current revision arrives.
    pub fn step_hit(&mut self, toward: Toward) {
        self.search.keyboard_navigation();
        self.reconcile_search(Some(Navigation::Step(toward)));
        self.redraw = true;
    }

    fn show_line(&mut self, line: u64) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let Some(row) = tab.screen.row_of(line) else {
            return;
        };
        let first = tab.screen.first_visible_row();
        let last = first + tab.screen.rows.saturating_sub(1);
        if row >= first && row <= last {
            return;
        }
        // Put the line a third of the way down, so that what is around it is
        // visible too.
        let wanted = row.saturating_sub(tab.screen.rows / 3);
        let above = tab.screen.total_rows().saturating_sub(tab.screen.rows);
        let view = above.saturating_sub(wanted.min(above));
        let delta =
            isize::try_from(view).unwrap_or(0) - isize::try_from(tab.screen.view).unwrap_or(0);
        tab.screen.scroll_view(delta);
    }

    pub fn takes_dropped_files(&self) -> bool {
        self.confirm.is_none() && self.tab().is_some_and(|tab| !tab.completed())
    }

    #[must_use]
    pub fn menu_title(&self) -> &'static str {
        match self.menu.as_ref().map(|menu| &menu.kind) {
            Some(ContextMenuKind::Tab { .. }) => "Tab menu",
            _ => "Terminal menu",
        }
    }

    #[must_use]
    pub fn menu_rows(&self, kind: &ContextMenuKind) -> Vec<menu::Row<MenuAction>> {
        match kind {
            ContextMenuKind::Grid { link } => {
                let has_tab = self.tab().is_some();
                let has_pty = self.tab().is_some_and(|tab| tab.pty.is_some());
                let has_selection = self
                    .selection
                    .is_some_and(|selection| !selection.is_empty());
                let mut items = Vec::new();
                if link.is_some() {
                    items.push((
                        menu::Item::new(MenuAction::OpenLink, crate::locale::text("Open link")),
                        false,
                    ));
                    items.push((
                        menu::Item::new(
                            MenuAction::CopyLink,
                            crate::locale::text("Copy link address"),
                        ),
                        false,
                    ));
                }
                items.push((
                    menu::Item::new(MenuAction::Copy, crate::locale::text("Copy selection"))
                        .enabled(has_selection),
                    link.is_some(),
                ));
                items.push((
                    menu::Item::new(MenuAction::Paste, crate::locale::text("Paste"))
                        .enabled(has_tab),
                    false,
                ));
                items.push((
                    menu::Item::new(
                        MenuAction::PasteFileNames,
                        crate::locale::text("Paste file names"),
                    )
                    .enabled(has_pty),
                    false,
                ));
                items.push((
                    menu::Item::new(MenuAction::Find, crate::locale::text("Find")).enabled(has_tab),
                    true,
                ));
                items.push((
                    menu::Item::new(
                        MenuAction::ResetDisplay,
                        crate::locale::text("Reset display"),
                    )
                    .enabled(has_tab),
                    false,
                ));
                items.push((
                    menu::Item::new(MenuAction::NewTab, crate::locale::text("New tab")),
                    true,
                ));
                items.push((
                    menu::Item::new(MenuAction::NewWindow, crate::locale::text("New window")),
                    false,
                ));
                menu::grouped(items)
            }
            ContextMenuKind::Tab { tab_id } => {
                let exists = self.tabs.iter().any(|tab| tab.id == *tab_id);
                let can_split = exists && self.tabs.len() > 1;
                menu::grouped([
                    (
                        menu::Item::new(MenuAction::NewTab, crate::locale::text("New tab")),
                        false,
                    ),
                    (
                        menu::Item::new(
                            MenuAction::MoveTabToNewWindow,
                            crate::locale::text("Move to new window"),
                        )
                        .enabled(can_split),
                        false,
                    ),
                    (
                        menu::Item::new(
                            MenuAction::CloseOtherTabs,
                            crate::locale::text("Close other tabs"),
                        )
                        .enabled(can_split),
                        true,
                    ),
                    (
                        menu::Item::new(MenuAction::CloseTab, crate::locale::text("Close tab"))
                            .enabled(exists)
                            .danger(true),
                        false,
                    ),
                ])
            }
        }
    }

    pub fn close_menu(&mut self) -> bool {
        if self.menu.take().is_some() {
            self.redraw = true;
            true
        } else {
            false
        }
    }

    fn forget_stale_menu(&mut self) {
        let stale = match self.menu.as_ref().map(|menu| &menu.kind) {
            Some(ContextMenuKind::Tab { tab_id }) => !self.tabs.iter().any(|tab| tab.id == *tab_id),
            Some(ContextMenuKind::Grid { .. }) => self.tabs.is_empty(),
            None => false,
        };
        if stale {
            self.close_menu();
        }
    }

    fn open_menu_at(
        &mut self,
        x: f64,
        y: f64,
        kind: ContextMenuKind,
        highlight_first: bool,
    ) -> bool {
        if self.confirm.is_some() {
            return false;
        }
        self.clear_notice();
        self.tab_hover.dismiss();
        self.dragging = None;
        self.drag_scroll_next = None;
        self.buttons.cancel();
        self.tab_press = None;
        self.tab_reorder.cancel();
        self.pressed_link = None;
        let scale = f64::from(self.scale.max(1));
        let anchor = ((x / scale).round() as i32, (y / scale).round() as i32);
        let highlighted = if highlight_first {
            menu::step(&self.menu_rows(&kind), None, true)
        } else {
            None
        };
        self.menu = Some(ContextMenu {
            anchor,
            kind,
            highlighted,
            pressed: None,
            viewport: menu::Viewport::new(),
        });
        self.link = None;
        self.redraw = true;
        true
    }

    pub fn open_keyboard_menu(&mut self) -> bool {
        if self.confirm.is_some() {
            return false;
        }
        if self.menu.is_some() {
            return self.close_menu();
        }
        let layout = layout::compute(self);
        let (x, y) = if let Some(tab) = self.tab() {
            let cursor = tab.screen.cursor_position();
            let row = cursor
                .row
                .saturating_sub(tab.screen.first_visible_row())
                .min(layout.rows.saturating_sub(1));
            let cell = layout.cell_box(row, cursor.column, 1);
            (f64::from(cell.x), f64::from(cell.bottom()))
        } else {
            (f64::from(layout.grid.x), f64::from(layout.grid.y))
        };
        let link = self
            .link_at_point(&layout, x, f64::from(layout.grid.y).max(y - 1.0))
            .map(|link| link.address);
        self.open_menu_at(x, y, ContextMenuKind::Grid { link }, true)
    }

    fn menu_key(&mut self, key: Key, typed: Option<&str>) -> bool {
        let Some(open) = self.menu.as_ref() else {
            return false;
        };
        let rows = self.menu_rows(&open.kind);
        let scale = self.scale.max(1);
        let logical = Rect::new(0, 0, self.width.max(1) / scale, self.height.max(1) / scale);
        let style = menu::MenuStyle::standard();
        match key {
            Key::Escape => {
                self.close_menu();
            }
            Key::Down | Key::Up | Key::Home | Key::End => {
                let next = match key {
                    Key::Down => menu::step(&rows, open.highlighted, true),
                    Key::Up => menu::step(&rows, open.highlighted, false),
                    Key::Home => menu::step(&rows, None, true),
                    Key::End => menu::step(&rows, None, false),
                    _ => None,
                };
                if let Some(menu) = self.menu.as_mut() {
                    menu.highlighted = next;
                    menu.pressed = None;
                    if let Some(index) = next {
                        menu.viewport.reveal(&rows, index, logical, &style);
                    }
                    self.redraw = true;
                }
            }
            Key::Enter | Key::KeypadEnter => {
                if let Some(action) = open
                    .highlighted
                    .and_then(|index| rows.get(index))
                    .and_then(menu::Row::action)
                {
                    let kind = self.menu.take().expect("open menu").kind;
                    self.redraw = true;
                    self.run_menu_action(action, kind);
                }
            }
            Key::Character if typed == Some(" ") => {
                if let Some(action) = open
                    .highlighted
                    .and_then(|index| rows.get(index))
                    .and_then(menu::Row::action)
                {
                    let kind = self.menu.take().expect("open menu").kind;
                    self.redraw = true;
                    self.run_menu_action(action, kind);
                }
            }
            _ => {}
        }
        true
    }

    fn run_menu_action(&mut self, action: MenuAction, kind: ContextMenuKind) {
        match action {
            MenuAction::OpenLink => {
                if let ContextMenuKind::Grid {
                    link: Some(address),
                } = kind
                {
                    self.effects.push(Effect::OpenLink(address));
                }
            }
            MenuAction::CopyLink => {
                if let ContextMenuKind::Grid {
                    link: Some(address),
                } = kind
                {
                    self.clipboard = Some(address);
                    self.effects.push(Effect::OfferClipboard);
                }
            }
            MenuAction::Copy => self.copy_selection(),
            MenuAction::Paste => {
                self.settle_subjects();
                if let Some(shown) = self.shown.hold() {
                    self.effects
                        .push(Effect::RequestPaste(PasteDestination::Tab(shown)));
                }
            }
            MenuAction::PasteFileNames => {
                self.run_table_command(crate::commands::INSERT_FILENAMES);
            }
            MenuAction::Find => self.open_search(),
            MenuAction::ResetDisplay => {
                self.run_table_command(crate::commands::RESET_DISPLAY);
            }
            MenuAction::NewTab => {
                self.open_tab();
            }
            MenuAction::NewWindow => {
                self.effects.push(Effect::NewWindow);
            }
            MenuAction::MoveTabToNewWindow => {
                if let ContextMenuKind::Tab { tab_id } = kind {
                    if self.tabs.len() > 1 && self.tabs.iter().any(|tab| tab.id == tab_id) {
                        self.effects.push(Effect::MoveTabToNewWindow(tab_id));
                    }
                }
            }
            MenuAction::CloseOtherTabs => {
                if let ContextMenuKind::Tab { tab_id } = kind {
                    self.request_close_other_tabs(tab_id);
                }
            }
            MenuAction::CloseTab => {
                if let ContextMenuKind::Tab { tab_id } = kind {
                    if let Some(index) = self.tabs.iter().position(|tab| tab.id == tab_id) {
                        self.request_close_tab(index);
                    }
                }
            }
        }
    }

    /// Computes direction and repeat interval for drag-to-scroll while a text selection drag is
    /// held above or below the visible grid.
    fn drag_scroll_step(&self) -> Option<(isize, std::time::Duration)> {
        if !matches!(self.dragging, Some(Drag::Text))
            || self.confirm.is_some()
            || self.menu.is_some()
        {
            return None;
        }
        let (_, y) = self.pointer?;
        let layout = layout::compute(self);
        let tab = self.tab()?;
        let row_height = f64::from(layout.cell.height.max(1));
        let (direction, distance) = if y < f64::from(layout.grid.y) {
            if tab.screen.first_visible_row() == 0 {
                return None;
            }
            (1_isize, (f64::from(layout.grid.y) - y) / row_height)
        } else if y >= f64::from(layout.grid.bottom()) {
            if tab.screen.at_bottom() {
                return None;
            }
            (-1_isize, (y - f64::from(layout.grid.bottom())) / row_height)
        } else {
            return None;
        };
        let rows = if distance >= 8.0 {
            3
        } else if distance >= 4.0 {
            2
        } else {
            1
        };
        let millis = (90.0 / (1.0 + distance * 0.5)).clamp(20.0, 90.0).round() as u64;
        Some((direction * rows, std::time::Duration::from_millis(millis)))
    }

    #[must_use]
    pub fn drag_scroll_wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        let (_, interval) = self.drag_scroll_step()?;
        let due = self.drag_scroll_next.unwrap_or(now + interval);
        Some(due.saturating_duration_since(now))
    }

    pub fn step_drag_scroll(&mut self, now: std::time::Instant) -> bool {
        let Some((delta, interval)) = self.drag_scroll_step() else {
            self.drag_scroll_next = None;
            return false;
        };
        let due = match self.drag_scroll_next {
            Some(due) => due,
            None => {
                self.drag_scroll_next = Some(now + interval);
                return false;
            }
        };
        if now < due {
            return false;
        }
        self.drag_scroll_next = Some(now + interval);
        let moved = self
            .tabs
            .get_mut(self.active)
            .is_some_and(|tab| tab.screen.scroll_view(delta));
        if moved {
            if let Some((x, y)) = self.pointer {
                let layout = layout::compute(self);
                self.extend_selection(&layout, x, y);
            }
            self.redraw = true;
        }
        moved
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        self.pointer = Some((x, y));
        let layout = layout::compute(self);
        if self.menu.is_some() {
            let hovered = control_at(self, &layout, x, y);
            let scale = f64::from(self.scale.max(1));
            let logical = Rect::new(
                0,
                0,
                self.width.max(1) / self.scale.max(1),
                self.height.max(1) / self.scale.max(1),
            );
            let style = menu::MenuStyle::standard();
            let mut changed = hovered != self.hovered;
            self.hovered = hovered;
            if let (Some(open), Some(placed)) = (self.menu.as_mut(), layout.menu.as_ref()) {
                if open.viewport.held() {
                    changed |= open.viewport.drag(
                        &placed.frame,
                        &placed.rows,
                        logical,
                        &style,
                        x / scale,
                        y / scale,
                    );
                } else {
                    let lit = match hovered {
                        Some(Control::MenuItem(index))
                            if placed.rows.get(index).is_some_and(menu::Row::choosable) =>
                        {
                            Some(index)
                        }
                        _ => None,
                    };
                    if open.highlighted != lit {
                        open.highlighted = lit;
                        changed = true;
                    }
                }
            }
            self.redraw |= changed;
            return changed;
        }
        if !layout.grid.holds(x, y) {
            self.smooth_scroll = None;
        }
        let retired = self.stable_tabs.pointer(layout.tabs.holds(x, y));
        let retired = retired.is_some_and(|ended| self.retire_ended_tabs(ended));
        let layout = layout::compute(self);
        let hovered = control_at(self, &layout, x, y);
        let availability = self
            .search
            .pointer(layout.search.is_some_and(|bar| bar.area.holds(x, y)));
        let changed = hovered != self.hovered || availability;
        self.hovered = hovered;
        let picked_up = self.pick_up_pressed_tab(x, y);
        if self.confirm.is_none()
            && !self
                .moved_controls
                .borrow()
                .enabled(&Control::Grid, seeddesk_ui::clock::behaviour())
        {
            self.redraw |= changed || picked_up || retired;
            return changed || picked_up || retired;
        }
        let dragged = match self.dragging {
            Some(Drag::Text) => {
                if layout.grid.holds(x, y) {
                    self.drag_scroll_next = None;
                }
                self.extend_selection(&layout, x, y)
            }
            Some(Drag::Scrollbar(hold)) => self.ride_scrollbar(&layout, x, y, hold),
            None => self.report_mouse(
                &layout,
                x,
                y,
                MouseReport::Motion {
                    held: self.mouse_press.and_then(|press| {
                        self.tab()
                            .filter(|tab| press.tab == tab.id)
                            .map(|_| press.button)
                    }),
                },
            ),
        };
        if matches!(self.dragging, Some(Drag::Text)) {
            self.output_changed |= dragged;
            self.redraw |= changed || picked_up || retired;
        } else {
            self.redraw |= changed || dragged || picked_up || retired;
        }
        changed || dragged || picked_up || retired
    }

    /// Returns whether a tab press moved past the drag threshold. The tab stays in place until drop
    /// so a cancelled drag leaves the window unchanged.
    fn pick_up_pressed_tab(&mut self, x: f64, y: f64) -> bool {
        let Some(press) = self.tab_press else {
            return false;
        };
        let strip = layout::compute(self).tabs;
        strip.reorder_motion(&mut self.tab_reorder, x, y);
        if !self.tab_reorder.dragging() {
            return false;
        }
        self.tab_reorder.cancel();
        self.tab_press = None;
        // The press is no longer about to select this tab, so its button goes
        // back to rest rather than staying held down under the pointer.
        self.buttons.cancel();
        self.carried = Some(press);
        self.effects.push(Effect::DragTab(press));
        true
    }

    pub fn pointer_left(&mut self) -> bool {
        self.smooth_scroll = None;
        self.pointer = None;
        let dismissed_tip = self.tab_hover.dismiss();
        let retired = self.stable_tabs.pointer(false);
        let retired = retired.is_some_and(|ended| self.retire_ended_tabs(ended));
        let availability = self.search.pointer(false);
        let changed = self.hovered.take().is_some() || dismissed_tip || retired || availability;
        self.redraw |= changed;
        changed
    }

    /// Returns the URL under one grid point regardless of modifier keys (used by the right-click
    /// menu so links can be opened or copied directly).
    fn link_at_point(&self, layout: &Layout, x: f64, y: f64) -> Option<Link> {
        if !layout.grid.holds(x, y) {
            return None;
        }
        let tab = self.tab()?;
        let (row, column) = layout.cell_at(x, y);
        hyperlink::at(
            &tab.screen,
            tab.screen.number_of(tab.screen.first_visible_row() + row),
            column,
        )
    }

    /// Returns the URL under the pointer only while Shift is held, disambiguating link clicks from
    /// normal text clicks and preventing accidental browser launches.
    #[must_use]
    pub fn link_under_pointer(&self) -> Option<Link> {
        if !self.modifiers.shift || self.confirm.is_some() || self.menu.is_some() {
            return None;
        }
        let (x, y) = self.pointer?;
        let layout = layout::compute(self);
        self.link_at_point(&layout, x, y)
    }

    /// Recomputes the hovered link once per event-loop turn (covering pointer, Shift, scroll,
    /// resize, and output changes). Hides links during scrollbar or text drags, while keeping the
    /// underline until a press leaves its cell.
    pub fn refresh_link(&mut self) {
        let selecting = self.menu.is_some()
            || match self.dragging {
                Some(Drag::Scrollbar(_)) => true,
                Some(Drag::Text) => self
                    .selection
                    .is_some_and(|selection| !selection.is_empty()),
                None => false,
            };
        let found = if selecting {
            None
        } else {
            self.link_under_pointer()
        };
        if found != self.link {
            self.link = found;
            self.redraw = true;
        }
    }

    pub fn press(&mut self, clicks: u32) -> bool {
        if self.tab_hover.dismiss() {
            self.redraw = true;
        }
        let layout = layout::compute(self);
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let target = control_at(self, &layout, x, y);
        if self.menu.is_some() {
            let scale = f64::from(self.scale.max(1));
            let logical = Rect::new(
                0,
                0,
                self.width.max(1) / self.scale.max(1),
                self.height.max(1) / self.scale.max(1),
            );
            let style = menu::MenuStyle::standard();
            match target {
                Some(Control::MenuItem(index)) => {
                    if let (Some(open), Some(placed)) = (self.menu.as_mut(), layout.menu.as_ref()) {
                        if placed.rows.get(index).is_some_and(menu::Row::choosable) {
                            open.highlighted = Some(index);
                            open.pressed = Some(index);
                            self.redraw = true;
                        }
                    }
                    return true;
                }
                Some(Control::MenuPanel) => {
                    if let (Some(open), Some(placed)) = (self.menu.as_mut(), layout.menu.as_ref()) {
                        open.viewport.press(
                            &placed.frame,
                            &placed.rows,
                            logical,
                            &style,
                            x / scale,
                            y / scale,
                        );
                        self.redraw = true;
                    }
                    return true;
                }
                _ => {
                    self.close_menu();
                    return true;
                }
            }
        }
        if (self.confirm.is_none() && layout.inactive.iter().any(|rect| rect.holds(x, y)))
            || !self
                .moved_controls
                .borrow_mut()
                .press(target.as_ref(), seeddesk_ui::clock::behaviour())
        {
            self.buttons.cancel();
            return true;
        }
        if let Some(Control::Search(part)) = target {
            self.search.press(part);
        }
        if layout.tabs.holds(x, y) {
            self.stable_tabs.press(());
        }
        self.buttons
            .press(target.filter(|control| control.is_button()));
        self.pressed_link = None;
        self.tab_press = None;
        self.tab_reorder.cancel();
        match target {
            // A press on a tab is a press until it moves, and then it is that
            // tab being carried. The close button inside it is not: nobody
            // drags a window by its close button.
            Some(Control::Tab(id)) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    let tab = &self.tabs[index];
                    self.tab_press = Some(tab.id);
                    self.tab_reorder.press_with_threshold(
                        index,
                        self.tabs.len(),
                        x,
                        y,
                        f64::from(theme::role_drag_threshold()) * f64::from(self.scale.max(1)),
                    );
                }
            }
            Some(Control::Scrollbar) => {
                let pressed = layout
                    .track
                    .and_then(|track| layout::bar_of(self, track).press(x, y));
                if let Some(press) = pressed {
                    self.dragging = Some(Drag::Scrollbar(press.hold));
                    if press.offset.is_some() {
                        self.ride_scrollbar(&layout, x, y, press.hold);
                    }
                }
            }
            Some(Control::Grid) => {
                if self.report_mouse(&layout, x, y, MouseReport::Press { button: 0 }) {
                    self.mouse_press = self.tab().map(|tab| ReportedPress {
                        tab: tab.id,
                        button: 0,
                        cell: layout.cell_at(x, y),
                    });
                    self.redraw = true;
                    return true;
                }
                // A Shift+click on an address opens it and a Shift+drag from
                // one still selects text, so which of the two this press was
                // is only known when the button comes up.
                self.pressed_link = self.link_under_pointer();
                self.start_selection(&layout, x, y, clicks);
            }
            Some(Control::Search(find_bar::Part::Query)) => {
                self.search.bar.give_keys(true);
                self.settle_subjects();
            }
            Some(_) | None => {}
        }
        self.redraw = true;
        true
    }

    pub fn release(&mut self) -> bool {
        let layout = layout::compute(self);
        if self.menu.is_some() {
            let target = self
                .pointer
                .and_then(|(x, y)| control_at(self, &layout, x, y));
            let released_bar = self
                .menu
                .as_mut()
                .is_some_and(|open| open.viewport.release());
            let pressed = self.menu.as_mut().and_then(|open| open.pressed.take());
            if !released_bar {
                if let (Some(index), Some(Control::MenuItem(over)), Some(placed)) =
                    (pressed, target, layout.menu.as_ref())
                {
                    if index == over {
                        if let Some(action) = placed.rows.get(index).and_then(menu::Row::action) {
                            let kind = self.menu.take().expect("open menu").kind;
                            self.redraw = true;
                            self.run_menu_action(action, kind);
                            return true;
                        }
                    }
                }
            }
            self.redraw = true;
            return true;
        }
        let protected = self
            .pointer
            .is_some_and(|(x, y)| layout.inactive.iter().any(|rect| rect.holds(x, y)));
        let pressed = self.pressed_link.take();
        self.tab_press = None;
        let target = self
            .pointer
            .and_then(|(x, y)| control_at(self, &layout, x, y));
        let gesture_accepted = target.is_some_and(|control| {
            self.moved_controls
                .borrow_mut()
                .release(&control, seeddesk_ui::clock::behaviour())
        });
        let mut activated = self
            .buttons
            .release(target.as_ref())
            .filter(|_| gesture_accepted);
        let search_allowed = self.search.release();
        if matches!(activated, Some(Control::Search(_))) && !search_allowed {
            activated = None;
        }
        self.tab_reorder.cancel();
        let drag = self.dragging.take();
        self.drag_scroll_next = None;
        let was_dragging = drag.is_some();
        let held = self.mouse_press.is_some_and(|press| press.button == 0);
        if matches!(drag, Some(Drag::Text))
            && self.selection.is_none_or(|selection| selection.is_empty())
        {
            self.restore_selection_following();
        }
        self.selection_followed = None;
        if self.complete_mouse_press_for(&layout, Some(0)) {
            self.redraw = true;
            return true;
        }
        // Re-reads link_under_pointer() on release instead of trusting press-time state alone, so a
        // URL overwritten by program output mid-click can never open.
        if let Some(link) = pressed.filter(|_| gesture_accepted) {
            if self.selection.is_none_or(|selection| selection.is_empty())
                && self.link_under_pointer().as_ref() == Some(&link)
            {
                self.effects.push(Effect::OpenLink(link.address));
            }
        }
        match activated {
            Some(Control::NewTab) => {
                self.open_tab();
            }
            Some(Control::Tab(id)) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    self.select_tab(index);
                }
            }
            Some(Control::CloseTab(id)) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    self.request_close_tab(index);
                }
            }
            Some(Control::ConfirmClose) => {
                self.run_table_command(crate::commands::CLOSE_CONFIRMED);
            }
            Some(Control::ConfirmKeep) => {
                self.run_table_command(crate::commands::KEEP_OPEN);
            }
            Some(Control::Retry) => {
                self.retry();
            }
            Some(Control::Search(part)) => {
                if let Some(asked) = self.search.bar.pressed(part) {
                    self.search_asked(asked);
                }
            }
            _ => {}
        }
        self.stable_tabs.release();
        if let Some(ended) = self.stable_tabs.take_ready() {
            self.retire_ended_tabs(ended);
        }
        if !protected && gesture_accepted && (activated.is_some() || was_dragging || held) {
            self.clear_notice();
        }
        self.search.settle_availability();
        self.redraw = true;
        true
    }

    fn restore_selection_following(&mut self) {
        if let Some(id) = self.selection_followed.take() {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
                tab.screen.scroll_to_bottom();
            }
        }
    }

    pub fn cancel_press(&mut self) -> bool {
        self.search.release();
        self.search.settle_availability();
        let mouse = self.complete_mouse_press_for(&layout::compute(self), None);
        if self.selection.is_none_or(|selection| selection.is_empty()) {
            self.restore_selection_following();
        }
        self.selection_followed = None;
        self.drag_scroll_next = None;
        if let Some(open) = self.menu.as_mut() {
            open.pressed = None;
            open.viewport.release();
        }
        self.stable_tabs.release();
        if let Some(ended) = self.stable_tabs.take_ready() {
            self.retire_ended_tabs(ended);
        }
        self.pressed_link = None;
        self.tab_press = None;
        let changed =
            self.tab_reorder.cancel() | self.buttons.cancel() | self.dragging.take().is_some();
        self.redraw |= changed || mouse;
        changed || mouse
    }

    /// A middle click closes a tab, or reports button 1 to a program watching the mouse (short
    /// clicks; SeedDesk reserves held middle-click for autoscroll). Terminal content without mouse
    /// tracking intentionally has no middle-click paste.
    #[cfg(test)]
    pub fn secondary(&mut self, middle: bool) -> bool {
        if middle {
            self.middle_press()
        } else {
            self.right_press()
        }
    }

    pub fn middle_press(&mut self) -> bool {
        if self.tab_hover.dismiss() {
            self.redraw = true;
        }
        if self.confirm.is_some() {
            return false;
        }
        if self.menu.is_some() {
            self.close_menu();
            return true;
        }
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let layout = layout::compute(self);
        match control_at(self, &layout, x, y) {
            Some(Control::Tab(id) | Control::CloseTab(id)) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    self.request_close_tab(index);
                }
                true
            }
            Some(Control::Grid) => {
                if self.report_mouse(&layout, x, y, MouseReport::Press { button: 1 }) {
                    self.mouse_press = self.tab().map(|tab| ReportedPress {
                        tab: tab.id,
                        button: 1,
                        cell: layout.cell_at(x, y),
                    });
                    self.redraw = true;
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub fn middle_release(&mut self) -> bool {
        let layout = layout::compute(self);
        if self.complete_mouse_press_for(&layout, Some(1)) {
            self.redraw = true;
            return true;
        }
        false
    }

    /// Right-click forwards button 2 to mouse-tracking programs unless Shift is held; otherwise it
    /// opens the grid or tab context menu.
    pub fn right_press(&mut self) -> bool {
        if self.tab_hover.dismiss() {
            self.redraw = true;
        }
        if self.confirm.is_some() {
            return false;
        }
        let Some((x, y)) = self.pointer else {
            return false;
        };
        // Dismiss any existing menu before hit-testing what lies behind the click so right-clicking
        // elsewhere moves the menu straight to the new target.
        let had_menu = self.close_menu();
        let layout = layout::compute(self);
        match control_at(self, &layout, x, y) {
            Some(Control::Tab(id) | Control::CloseTab(id)) => {
                self.open_menu_at(x, y, ContextMenuKind::Tab { tab_id: id }, false)
            }
            Some(Control::Grid) => {
                if self.report_mouse(&layout, x, y, MouseReport::Press { button: 2 }) {
                    self.mouse_press = self.tab().map(|tab| ReportedPress {
                        tab: tab.id,
                        button: 2,
                        cell: layout.cell_at(x, y),
                    });
                    self.redraw = true;
                    return true;
                }
                let link = self.link_at_point(&layout, x, y).map(|link| link.address);
                self.open_menu_at(x, y, ContextMenuKind::Grid { link }, false)
            }
            _ => had_menu,
        }
    }

    pub fn right_release(&mut self) -> bool {
        let layout = layout::compute(self);
        if self.complete_mouse_press_for(&layout, Some(2)) {
            self.redraw = true;
            return true;
        }
        false
    }

    /// Convert a continuous gesture only after its accumulated travel reaches
    /// a row. Fractions belong to this visible grid and this gesture alone.
    pub fn scroll_axis(&mut self, discrete: i32, pixels: f64, stopped: bool) {
        if self.tab_hover.dismiss() {
            self.redraw = true;
        }
        if discrete != 0 {
            self.smooth_scroll = None;
            self.scroll_by(-(discrete as isize) * WHEEL_ROWS);
            return;
        }
        let eligible = self.confirm.is_none()
            && self.focused
            && self
                .moved_controls
                .borrow()
                .enabled(&Control::Grid, seeddesk_ui::clock::behaviour())
            && self
                .pointer
                .is_some_and(|(x, y)| layout::compute(self).grid.holds(x, y));
        let id = self.tab().map(|tab| tab.id).filter(|_| eligible);
        let Some(id) = id else {
            self.smooth_scroll = None;
            return;
        };
        if !pixels.is_finite() {
            self.smooth_scroll = None;
            return;
        }
        let modes = &self.tab().expect("eligible grid").screen.modes;
        let route = u8::from(modes.alternate)
            | ((modes.mouse() as u8) << 1)
            | (u8::from(self.modifiers.shift) << 4);
        let height = self.metrics.height;
        let previous = self
            .smooth_scroll
            .filter(|(tab, old_route, old_height, _)| {
                *tab == id && *old_route == route && *old_height == height
            })
            .map_or(0.0, |(_, _, _, rows)| rows);
        let total = previous - pixels;
        let row_height = f64::from(self.metrics.height.max(1));
        let rows = (total / row_height) as isize;
        self.smooth_scroll =
            (!stopped).then_some((id, route, height, total - rows as f64 * row_height));
        if rows != 0 {
            self.scroll_by(rows);
        }
    }

    pub fn scroll_by(&mut self, rows: isize) -> bool {
        if self.confirm.is_none()
            && self.menu.is_none()
            && self.pointer.is_some_and(|(x, y)| {
                self.moved_controls
                    .borrow()
                    .blocked_at(seeddesk_ui::clock::behaviour(), |rect| rect.holds(x, y))
            })
        {
            return true;
        }
        if self.confirm.is_some() {
            return false;
        }
        if self.menu.is_some() {
            if let Some((x, y)) = self.pointer {
                let layout = layout::compute(self);
                if let (Some(open), Some(placed)) = (self.menu.as_mut(), layout.menu.as_ref()) {
                    if placed.device.holds(x, y) {
                        let scale = self.scale.max(1);
                        let logical =
                            Rect::new(0, 0, self.width.max(1) / scale, self.height.max(1) / scale);
                        let moved = open.viewport.wheel(
                            &placed.rows,
                            logical,
                            &menu::MenuStyle::standard(),
                            seeddesk_app_widgets::scroll_view::Wheel::notches(if rows > 0 {
                                -1
                            } else {
                                1
                            }),
                        );
                        self.redraw |= moved;
                        return moved;
                    }
                }
            }
            self.close_menu();
            return true;
        }
        if let Some((x, y)) = self.pointer {
            let strip = layout::compute(self).tabs;
            if strip.holds(x, y) {
                self.tab_scroll = strip.wheeled(rows < 0);
                let moved = self.tab_scroll != strip.offset;
                self.redraw |= moved;
                return moved;
            }
        }
        if let Some((x, y)) = self.pointer {
            let layout = layout::compute(self);
            if self.report_wheel(&layout, x, y, rows) {
                return false;
            }
        }
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        // Alternate screen has no scrollback, so when mouse tracking is off, translate wheel turns
        // into Up/Down arrow keys (required by less, man, etc.).
        if tab.screen.modes.alternate && tab.screen.modes.mouse() == MouseTracking::Off {
            let key = if rows > 0 { Key::Up } else { Key::Down };
            let mut bytes = Vec::new();
            for _ in 0..rows.unsigned_abs().min(16) {
                bytes.extend_from_slice(&keys::encode(
                    key,
                    Modifiers::default(),
                    None,
                    &tab.screen.modes,
                ));
            }
            tab.send(&bytes);
            return false;
        }
        let moved = tab.screen.scroll_view(rows);
        if moved && matches!(self.dragging, Some(Drag::Text)) {
            if let Some((x, y)) = self.pointer {
                let layout = layout::compute(self);
                self.extend_selection(&layout, x, y);
            }
        }
        self.redraw |= moved;
        moved
    }

    fn start_selection(&mut self, layout: &Layout, x: f64, y: f64, clicks: u32) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        self.selection_followed = tab.screen.following().then_some(tab.id);
        tab.screen.anchor_view();
        let (row, column) = if clicks <= 1 {
            layout.boundary_at(x, y)
        } else {
            layout.cell_at(x, y)
        };
        let line = tab.screen.number_of(tab.screen.first_visible_row() + row);
        let grain = match clicks {
            0 | 1 => Grain::Character,
            2 => Grain::Word,
            _ => Grain::Line,
        };
        let (anchor, head) = self.grain_ends(line, column, grain);
        self.selection = Some(Selection {
            anchor,
            head,
            grain,
        });
        self.dragging = Some(Drag::Text);
    }

    fn extend_selection(&mut self, layout: &Layout, x: f64, y: f64) -> bool {
        let Some(selection) = self.selection else {
            return false;
        };
        let Some(tab) = self.tabs.get(self.active) else {
            return false;
        };
        let (row, column) = if selection.grain == Grain::Character {
            layout.boundary_at(x, y)
        } else {
            layout.cell_at(x, y)
        };
        let line = tab.screen.number_of(tab.screen.first_visible_row() + row);
        let (start, end) = self.grain_ends(line, column, selection.grain);
        // A word or line drag keeps whichever end of the word is further from
        // the anchor, so widening never eats into what is already selected.
        let here = Spot { line, column };
        let head = if here < selection.anchor { start } else { end };
        let changed = head != selection.head;
        self.selection = Some(Selection { head, ..selection });
        changed
    }

    fn grain_ends(&self, line: u64, column: usize, grain: Grain) -> (Spot, Spot) {
        let Some(tab) = self.tabs.get(self.active) else {
            return (Spot { line, column }, Spot { line, column });
        };
        match grain {
            Grain::Character => (Spot { line, column }, Spot { line, column }),
            Grain::Line => (
                Spot { line, column: 0 },
                Spot {
                    line,
                    column: tab.screen.columns,
                },
            ),
            Grain::Word => {
                let Some(row) = tab.screen.row_of(line) else {
                    return (Spot { line, column }, Spot { line, column });
                };
                let Some(text) = tab.screen.line(row) else {
                    return (Spot { line, column }, Spot { line, column });
                };
                let head_of = |column: usize| {
                    if text.cell(column).is_wide_tail() {
                        column.saturating_sub(1)
                    } else {
                        column
                    }
                };
                let past_glyph = |column: usize| {
                    (column
                        + if text.cell(column + 1).is_wide_tail() {
                            2
                        } else {
                            1
                        })
                    .min(text.columns())
                };
                let column = head_of(column);
                let is_word = |column: usize| {
                    let character = text.cell(column).character;
                    character.is_alphanumeric() || WORD_CHARACTERS.contains(character)
                };
                if !is_word(column) {
                    return (
                        Spot { line, column },
                        Spot {
                            line,
                            column: past_glyph(column),
                        },
                    );
                }
                let mut start = column;
                while start > 0 && is_word(head_of(start - 1)) {
                    start = head_of(start - 1);
                }
                let mut end = past_glyph(column);
                while end < text.columns() && is_word(end) {
                    end = past_glyph(end);
                }
                (
                    Spot {
                        line,
                        column: start,
                    },
                    Spot { line, column: end },
                )
            }
        }
    }

    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.selection?;
        if selection.is_empty() {
            return None;
        }
        let tab = self.tab()?;
        let (start, end) = selection.ends();
        let mut text = String::new();
        let mut line = start.line;
        while line <= end.line {
            let Some(row) = tab.screen.row_of(line) else {
                line += 1;
                continue;
            };
            let Some(content) = tab.screen.line(row) else {
                break;
            };
            let from = if line == start.line { start.column } else { 0 };
            let to = if line == end.line {
                end.column
            } else {
                content.columns()
            };
            text.push_str(&content.selection_text(from, to, line < end.line));
            // A line the terminal wrapped is one line: joining the two halves
            // with a newline would paste a command back as two commands.
            if line < end.line && !content.wrapped {
                text.push('\n');
            }
            line += 1;
        }
        (!text.is_empty()).then_some(text)
    }

    pub fn copy_selection(&mut self) {
        if let Some(text) = self.selected_text() {
            self.clipboard = Some(text);
            self.effects.push(Effect::OfferClipboard);
        }
    }

    fn request_paste(&mut self) {
        self.settle_subjects();
        let destination = if self.search.bar.has_keys() {
            PasteDestination::Search(self.search_opened)
        } else if let Some(shown) = self.shown.hold() {
            PasteDestination::Tab(shown)
        } else {
            return;
        };
        self.effects.push(Effect::RequestPaste(destination));
    }

    /// Checks whether an async clipboard reply (or failure) still targets the same search opening
    /// or continuously visible tab; stale replies are dropped silently so notices never appear over
    /// the wrong context.
    pub fn paste_still_wanted(&mut self, destination: PasteDestination) -> bool {
        self.settle_subjects();
        match destination {
            PasteDestination::Search(opened) => {
                self.search.bar.is_open() && self.search_opened == opened
            }
            PasteDestination::Tab(shown) => self.confirm.is_none() && self.shown.holds(shown),
            PasteDestination::FileArguments(id) => {
                self.confirm.is_none() && self.tab().is_some_and(|tab| tab.id == id)
            }
        }
    }

    pub fn pasted(&mut self, destination: PasteDestination, text: &str) {
        match destination {
            PasteDestination::Search(opened) => {
                if self.search.bar.is_open()
                    && self.search_opened == opened
                    && self.search.bar.field_mut().insert(text)
                {
                    self.find();
                    self.redraw = true;
                }
            }
            PasteDestination::Tab(shown) => {
                self.pasted_bytes(shown, text.as_bytes().to_vec());
            }
            PasteDestination::FileArguments(_) => {}
        }
    }

    /// Insert exact local paths in POSIX-shell syntax. No Enter is appended;
    /// a copied Cut is only a reference and is never acknowledged or mutated.
    pub fn cancel_file_arguments(&mut self) {
        for tab in &mut self.tabs {
            if tab.file_arguments.take().is_some() {
                tab.operation_sequence = tab.operation_sequence.wrapping_add(1);
            }
        }
    }

    pub fn insert_file_arguments(
        &mut self,
        id: u64,
        format: &'static str,
        content: seeddesk_app_ui::clipboard::ContentBytes,
    ) {
        if self.confirm.is_some() || self.tab().is_none_or(|tab| tab.id != id) {
            return;
        }
        let task = match crate::startup::Task::spawn(&self.start_pool, move |_| {
            let bytes = content.try_contiguous().map_err(|_| {
                std::io::Error::other("There is not enough memory to insert those filenames.")
            })?;
            parse_file_arguments(format, &bytes)
        }) {
            Ok(task) => task,
            Err(error) => {
                self.report(error.to_string());
                return;
            }
        };
        self.tabs[self.active].operation_sequence =
            self.tabs[self.active].operation_sequence.wrapping_add(1);
        self.tabs[self.active].file_arguments = Some(task);
    }

    fn receive_file_arguments(&mut self) {
        let active = self.tab().map(|tab| tab.id);
        let mut failures = Vec::new();
        for tab in &mut self.tabs {
            let Some(result) = tab
                .file_arguments
                .as_ref()
                .and_then(crate::startup::Task::take)
            else {
                continue;
            };
            tab.file_arguments.take();
            if active != Some(tab.id) || self.confirm.is_some() {
                continue;
            }
            match result {
                Ok(bytes) => {
                    #[cfg(test)]
                    if tab.pty.is_none() {
                        if let Some(sink) = &mut tab.input_sink {
                            if tab.screen.modes.bracketed_paste {
                                sink.extend_from_slice(b"\x1b[200~");
                            }
                            sink.extend_from_slice(&bytes);
                            if tab.screen.modes.bracketed_paste {
                                sink.extend_from_slice(b"\x1b[201~");
                            }
                        }
                    }
                    if !tab.pending.exact(bytes, tab.screen.modes.bracketed_paste) {
                        failures.push(
                            "There is not enough memory to insert those filenames.".to_owned(),
                        );
                    }
                }
                Err(error) => failures.push(error.to_string()),
            }
        }
        for failure in failures {
            self.report(failure);
        }
    }

    pub fn pasted_bytes(&mut self, shown: Held<u64>, bytes: Vec<u8>) {
        if !self.paste_still_wanted(PasteDestination::Tab(shown)) {
            return;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if !tab.send_paste(bytes) {
            self.report(crate::locale::text(
                "SeedTerm could not hold that much text in memory, so nothing was pasted.",
            ));
            return;
        }
        tab.screen.scroll_to_bottom();
        self.redraw = true;
    }

    fn ride_scrollbar(
        &mut self,
        layout: &Layout,
        x: f64,
        y: f64,
        hold: seeddesk_app_widgets::scrollbar::Hold,
    ) -> bool {
        let Some(track) = layout.track else {
            return false;
        };
        // The bar counts rows down from the top of the scrollback; the screen
        // counts how far back from the bottom it is looking.
        let offset = hold.offset(layout::bar_of(self, track), x, y);
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        let above = tab.screen.total_rows().saturating_sub(tab.screen.rows);
        let wanted = usize::try_from(offset).unwrap_or(0);
        let view = above.saturating_sub(wanted.min(above));
        let delta =
            isize::try_from(view).unwrap_or(0) - isize::try_from(tab.screen.view).unwrap_or(0);
        tab.screen.scroll_view(delta)
    }

    fn report_wheel(&mut self, layout: &Layout, x: f64, y: f64, rows: isize) -> bool {
        if self.modifiers.shift || !layout.grid.holds(x, y) {
            return false;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        if tab.screen.modes.mouse() == MouseTracking::Off || !tab.screen.at_bottom() {
            return false;
        }
        let (row, column) = layout.cell_at(x, y);
        let report = if rows > 0 {
            MouseReport::WheelUp
        } else {
            MouseReport::WheelDown
        };
        // One report per notch, which is what a program counts.
        let notches = (rows.unsigned_abs() / WHEEL_ROWS.unsigned_abs()).clamp(1, 8);
        let modifiers = self.modifiers;
        let mut bytes = Vec::new();
        for _ in 0..notches {
            bytes.extend_from_slice(&mouse_report(report, modifiers, row, column, &tab.screen));
        }
        if bytes.is_empty() {
            return false;
        }
        tab.send(&bytes);
        true
    }

    fn complete_mouse_press_for(&mut self, layout: &Layout, button: Option<u8>) -> bool {
        if let Some(expected) = button {
            if self
                .mouse_press
                .is_none_or(|press| press.button != expected)
            {
                return false;
            }
        }
        let Some(press) = self.mouse_press.take() else {
            return false;
        };
        let cell = self
            .pointer
            .map_or(press.cell, |(x, y)| layout.cell_at(x, y));
        let modifiers = self.modifiers;
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == press.tab) else {
            return false;
        };
        if tab.screen.modes.mouse() == MouseTracking::Off {
            return false;
        }
        let row = cell.0.min(tab.screen.rows.saturating_sub(1));
        let column = cell.1.min(tab.screen.columns.saturating_sub(1));
        tab.send(&mouse_report(
            MouseReport::Release {
                button: press.button,
            },
            modifiers,
            row,
            column,
            &tab.screen,
        ));
        true
    }

    fn report_mouse(&mut self, layout: &Layout, x: f64, y: f64, report: MouseReport) -> bool {
        let held = self
            .mouse_press
            .is_some_and(|press| self.tab().is_some_and(|tab| press.tab == tab.id));
        let modifiers = self.modifiers;
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        let tracking = tab.screen.modes.mouse();
        if tracking == MouseTracking::Off || !tab.screen.at_bottom() {
            return false;
        }
        // Shift is what a person holds to take the pointer back from a
        // program that is watching it, which is how every terminal lets text
        // be selected or the context menu opened inside `vim` or `htop`.
        if modifiers.shift {
            return false;
        }
        let motion_wanted = match tracking {
            MouseTracking::Motion => true,
            MouseTracking::Drag => held,
            MouseTracking::Off | MouseTracking::Buttons => false,
        };
        if matches!(report, MouseReport::Motion { .. }) && !motion_wanted {
            return false;
        }
        if !layout.grid.holds(x, y) {
            return false;
        }
        let (row, column) = layout.cell_at(x, y);
        let bytes = mouse_report(report, modifiers, row, column, &tab.screen);
        if bytes.is_empty() {
            return false;
        }
        tab.send(&bytes);
        true
    }

    /// The cursor blink. Answers whether the window has to be drawn again.
    /// Whether the cursor turns over on its own: the window has the keyboard
    /// and its program shows a blinking cursor, or a turn left it hidden.
    #[must_use]
    pub fn blinking(&self) -> bool {
        let blinks = self
            .tab()
            .is_some_and(|tab| tab.screen.modes.cursor_blinks && tab.screen.modes.cursor_visible);
        (blinks && self.focused) || !self.cursor_on
    }

    pub fn blink(&mut self) -> bool {
        let blinks = self
            .tab()
            .is_some_and(|tab| tab.screen.modes.cursor_blinks && tab.screen.modes.cursor_visible);
        if !blinks || !self.focused {
            let changed = !self.cursor_on;
            self.cursor_on = true;
            self.output_changed |= changed;
            return changed;
        }
        self.cursor_on = !self.cursor_on;
        self.output_changed = true;
        true
    }

    pub fn focus_changed(&mut self, focused: bool) {
        self.cancel_composition();
        if !focused {
            self.close_menu();
        }
        if focused == self.focused {
            return;
        }
        self.smooth_scroll = None;
        self.focused = focused;
        self.cursor_on = true;
        if let Some(tab) = self.tabs.get_mut(self.active) {
            if tab.screen.modes.focus_events {
                let bytes = if focused {
                    &b"\x1b[I"[..]
                } else {
                    &b"\x1b[O"[..]
                };
                tab.send(bytes);
            }
        }
        self.redraw = true;
    }

    #[must_use]
    pub fn button_state(&self, control: Control) -> ButtonState {
        self.buttons.state(
            &control,
            self.hovered.as_ref(),
            self.moved_controls
                .borrow()
                .enabled(&control, seeddesk_ui::clock::behaviour()),
        )
    }

    /// Returns tab metadata for the shared strip, including the bell mark on background tabs that
    /// remains visible until the tab is opened.
    #[must_use]
    pub fn strip_tabs(&self) -> Vec<tabs::Tab<'_>> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                tabs::Tab::new(tab.title())
                    .chosen(index == self.active)
                    .marked(tab.rang.then_some(theme::role_text_success()))
            })
            .collect()
    }

    /// [`App::strip_tabs`], each part in the state the pointer has put it in.
    #[must_use]
    pub fn painted_tabs(&self) -> Vec<tabs::Tab<'_>> {
        self.strip_tabs()
            .into_iter()
            .enumerate()
            .map(|(index, tab)| {
                if self.tabs[index].ended_title.is_some() {
                    tab.state(ButtonState::Disabled)
                        .close_state(ButtonState::Disabled)
                } else {
                    tab.state(self.button_state(Control::Tab(self.tabs[index].id)))
                        .close_state(self.button_state(Control::CloseTab(self.tabs[index].id)))
                }
            })
            .collect()
    }

    #[must_use]
    pub fn scrollbar_lit(&self) -> bool {
        self.hovered == Some(Control::Scrollbar)
            || matches!(self.dragging, Some(Drag::Scrollbar(_)))
    }

    #[must_use]
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        let hovered = self.hovered?;
        hovered.is_button().then(|| self.button_state(hovered))
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseReport {
    Press { button: u8 },
    Release { button: u8 },
    Motion { held: Option<u8> },
    WheelUp,
    WheelDown,
}

fn grid_pixels(layout: &Layout) -> (u16, u16) {
    (
        u16::try_from(layout.grid.width.max(0)).unwrap_or(u16::MAX),
        u16::try_from(layout.grid.height.max(0)).unwrap_or(u16::MAX),
    )
}

fn mouse_report(
    report: MouseReport,
    modifiers: Modifiers,
    row: usize,
    column: usize,
    screen: &Screen,
) -> Vec<u8> {
    use crate::screen::MouseEncoding;
    // Buttons 0, 1, 2 are left, middle, right; 32 is added while the pointer
    // moves (35 when no button is held); 64 and 65 are wheel up/down; Shift,
    // Alt and Ctrl set bits +4, +8 and +16; 3 is "released" in legacy encoding.
    let modifier_bits = if modifiers.shift { 4 } else { 0 }
        + if modifiers.alt { 8 } else { 0 }
        + if modifiers.control { 16 } else { 0 };
    let (button, releasing) = match report {
        MouseReport::Press { button } => (usize::from(button) | modifier_bits, false),
        MouseReport::Release { button } => (usize::from(button) | modifier_bits, true),
        MouseReport::Motion { held } => (
            held.map_or(35, |button| 32 + usize::from(button)) | modifier_bits,
            false,
        ),
        MouseReport::WheelUp => (64 | modifier_bits, false),
        MouseReport::WheelDown => (65 | modifier_bits, false),
    };
    let (mut column, mut row) = (column + 1, row + 1);
    match screen.modes.mouse_encoding {
        MouseEncoding::Sgr => {
            let final_byte = if releasing { 'm' } else { 'M' };
            format!("\x1b[<{button};{column};{row}{final_byte}").into_bytes()
        }
        MouseEncoding::Legacy => {
            // The original encoding adds 32 to every field and cannot name a
            // position past 223. Beyond that it says nothing rather than
            // naming the wrong cell.
            if releasing {
                column = column.min(223);
                row = row.min(223);
            }
            if column > 223 || row > 223 {
                return Vec::new();
            }
            let code = if releasing { 3 | modifier_bits } else { button };
            let byte = |value: usize| u8::try_from(value + 32).unwrap_or(32);
            vec![0x1b, b'[', b'M', byte(code), byte(column), byte(row)]
        }
    }
}

pub const CONTROL_HIT_TEST: seeddesk_app_drawing::widget::WidgetSource = widget_source!(HitTest);

fn tab_close_question(tab: &Tab) -> crate::locale::Description {
    if tab.title().len() > 4096 {
        crate::locale::Description::with_detail(
            crate::locale::owned("Close this tab?", &[], None),
            tab.title().into(),
        )
    } else {
        crate::locale::Description::bounded(crate::locale::owned(
            "Close {title}?",
            &[("title", tab.title())],
            None,
        ))
    }
}

fn control_at(app: &App, layout: &Layout, x: f64, y: f64) -> Option<Control> {
    // A question about closing something covers the window it is asked in, and
    // nothing behind it can be reached until it has been answered.
    if let Some(dialog) = &layout.dialog {
        if dialog.close().holds(x, y) {
            return Some(Control::ConfirmClose);
        }
        if dialog.keep().holds(x, y) {
            return Some(Control::ConfirmKeep);
        }
        return None;
    }
    if let Some(open) = &layout.menu {
        if let Some(index) = open.device.item_at(&open.rows, x, y) {
            return Some(Control::MenuItem(index));
        }
        if open.device.holds(x, y) {
            return Some(Control::MenuPanel);
        }
    }
    match layout.tabs.part_at(x, y) {
        Some(part @ (Part::Tab(index) | Part::Close(index))) => {
            let tab = app.tabs.get(index)?;
            if tab.ended_title.is_some() {
                return None;
            }
            return Some(if matches!(part, Part::Tab(_)) {
                Control::Tab(tab.id)
            } else {
                Control::CloseTab(tab.id)
            });
        }
        Some(Part::NewTab) => return Some(Control::NewTab),
        Some(Part::Empty) => return None,
        None => {}
    }
    if layout.inactive.iter().any(|rect| rect.holds(x, y)) {
        return None;
    }
    if layout.retry.is_some_and(|area| area.holds(x, y)) {
        return Some(Control::Retry);
    }
    if let Some(part) = layout.search.and_then(|bar| bar.part_at(x, y)) {
        return Some(Control::Search(part));
    }
    if layout.track.is_some_and(|track| track.holds(x, y)) {
        return Some(Control::Scrollbar);
    }
    if layout.grid.holds(x, y) {
        return Some(Control::Grid);
    }
    None
}

impl seeddesk_app_widgets::field_input::Host for App {
    /// The search box, while it has the keys. It is laid out in logical
    /// pixels, as the shared bar lays out everything of its own, and pressed
    /// in them too: the pointer reaches the field as the compositor sent it.
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        if self.confirm.is_some() || self.menu.is_some() || !self.search.bar.has_keys() {
            return None;
        }
        let bar = crate::layout::compute(self).search?;
        self.text.set_scale(self.scale.max(1));
        Some(seeddesk_app_widgets::text_field_view!(
            self.search.bar.field(),
            &self.text,
            bar.bar.query.text,
            seeddesk_app_widgets::theme::text_size()
        ))
    }
    fn text_field_mut(&mut self) -> Option<&mut seeddesk_app_widgets::field::Field> {
        if self.confirm.is_some() || self.menu.is_some() || !self.search.bar.has_keys() {
            return None;
        }
        Some(self.search.bar.field_mut())
    }
    fn text_field_changed(&mut self) {
        self.find();
        self.redraw = true;
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if self.confirm.is_some() || self.menu.is_some() || !self.search.bar.is_open() {
            return false;
        }
        let Some(bar) = crate::layout::compute(self).search else {
            return false;
        };
        if !self.moved_controls.borrow().enabled(
            &Control::Search(find_bar::Part::Query),
            seeddesk_ui::clock::behaviour(),
        ) {
            return false;
        }
        if bar.bar.query.area.holds(x, y) {
            self.search.bar.give_keys(true);
            self.redraw = true;
            self.settle_subjects();
            return true;
        }
        false
    }
}

/// Decode only an actual typed local-file list. Never silently insert a subset.
fn parse_file_arguments(format: &str, bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let files = seeddesk_app_ui::file_exchange::try_pasted_files(format, bytes)
        .map_err(|_| {
            std::io::Error::other("There is not enough memory to insert those filenames.")
        })?
        .ok_or_else(|| {
            std::io::Error::other("The clipboard does not contain a list of local files.")
        })?;
    let list = if format == seeddesk_app_ui::file_exchange::COPIED_FILES {
        bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(&[][..], |at| &bytes[at + 1..])
    } else {
        bytes
    };
    let references = list
        .split(|b| *b == b'\n')
        .filter(|line| {
            let line = line.trim_ascii();
            !line.is_empty() && !line.starts_with(b"#")
        })
        .count();
    if references != files.paths.len() {
        return Err(std::io::Error::other(
            "Some file locations are not local filenames. Nothing was inserted.",
        ));
    }
    quote_local_paths(&files.paths).map_err(std::io::Error::other)
}

/// Literal LF stays inside quotes so command substitution cannot strip it.
fn quote_local_paths(paths: &[PathBuf]) -> Result<Vec<u8>, &'static str> {
    use std::os::unix::ffi::OsStrExt;
    let mut out = Vec::new();
    for path in paths {
        let bytes = path.as_os_str().as_bytes();
        if !path.is_absolute() || bytes.contains(&0) {
            return Err("Only absolute local filenames can be inserted.");
        }
        let mut extra = usize::from(!out.is_empty());
        for (index, part) in bytes.split(|b| *b == b'\n').enumerate() {
            let added = if std::str::from_utf8(part).is_ok()
                && !part.iter().any(|b| b.is_ascii_control())
            {
                part.len().checked_add(2).and_then(|n| {
                    n.checked_add(
                        part.iter()
                            .filter(|b| **b == b'\'')
                            .count()
                            .saturating_mul(3),
                    )
                })
            } else {
                part.len().checked_mul(4).and_then(|n| n.checked_add(14))
            };
            extra = extra
                .checked_add(added.ok_or("There is not enough memory to insert those filenames.")?)
                .and_then(|n| n.checked_add(if index > 0 { 3 } else { 0 }))
                .ok_or("There is not enough memory to insert those filenames.")?;
        }
        out.try_reserve(extra)
            .map_err(|_| "There is not enough memory to insert those filenames.")?;
        if !out.is_empty() {
            out.push(b' ');
        }
        for (index, part) in bytes.split(|b| *b == b'\n').enumerate() {
            if index > 0 {
                out.extend_from_slice(b"'\n'");
            }
            if std::str::from_utf8(part).is_ok() && !part.iter().any(|b| b.is_ascii_control()) {
                out.push(b'\'');
                for byte in part {
                    if *byte == b'\'' {
                        out.extend_from_slice(b"'\\''");
                    } else {
                        out.push(*byte);
                    }
                }
                out.push(b'\'');
            } else {
                out.extend_from_slice(b"\"$(printf '");
                for byte in part {
                    out.extend_from_slice(&[
                        b'\\',
                        b'0' + (byte >> 6),
                        b'0' + ((byte >> 3) & 7),
                        b'0' + (byte & 7),
                    ]);
                }
                out.extend_from_slice(b"')\"");
            }
        }
    }
    if out.is_empty() {
        return Err("The clipboard contains no local filenames.");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{
        App, CloseIntent, Control, Effect, Grain, MouseReport, MouseTracking, PasteDestination,
        Selection, Spot, Tab, MAX_PENDING_BYTES, WHEEL_ROWS,
    };
    use crate::keys::Key;
    use crate::layout;
    use crate::screen::Screen;
    use crate::test_support::{
        app, canonical_dir, click_cell, click_rect, control, control_shift, fill_scrollback,
        paste_request, plain, point_at_cell, screen_of, shift, type_chars, window, write,
        ManualClock,
    };
    use seeddesk_app_widgets::find_bar::Toward;
    use std::ffi::OsString;

    /// Fullwidth punctuation whose code points match BackSpace, Tab, Return and Escape.
    const LOOKALIKES: [&str; 4] = ["（", "）", "－", "；"];

    fn tabs(n: usize) -> App {
        let mut a = window();
        for _ in 1..n {
            a.open_detached_tab();
        }
        a
    }
    fn ids(a: &App) -> Vec<u64> {
        a.tabs.iter().map(|t| t.id).collect()
    }
    fn spot(line: u64, column: usize) -> Spot {
        Spot { line, column }
    }
    fn move_to(a: &mut App, x: i32, y: i32) {
        a.pointer_moved(f64::from(x), f64::from(y));
    }
    fn line0(a: &App) -> String {
        let s = screen_of(a);
        s.line(0).unwrap().text(0, s.columns)
    }

    #[track_caller]
    fn deliver_find(a: &mut App) {
        let receipt = a.search.take_receipt().expect("one controlled lookup");
        a.receive_search(receipt);
    }

    #[track_caller]
    fn controlled_find(a: &mut App, query: &str) {
        a.search.controlled();
        a.open_search();
        a.search.bar.field_mut().set(query);
        a.find();
        deliver_find(a);
        deliver_find(a);
    }

    fn scroll_away(a: &mut App) {
        fill_scrollback(a, 100, "line\r\n");
        a.scroll_by(10);
        assert!(!screen_of(a).at_bottom());
    }

    fn running(a: &mut App, index: usize, program: &str) {
        a.tabs.get_mut(index).expect("a tab").pretend_running = Some(program.to_owned());
    }

    fn press_answer(a: &mut App, close: bool) {
        let d = layout::compute(a).dialog.expect("a question");
        click_rect(a, if close { d.close() } else { d.keep() });
    }

    fn carry_tab(a: &mut App, index: usize) {
        let r = layout::compute(a).tabs.slots[index].area;
        let (x, y) = (f64::from(r.x) + 4.0, f64::from(r.centre_y()));
        a.pointer_moved(x, y);
        a.press(1);
        a.pointer_moved(
            x + f64::from(crate::theme::role_drag_threshold()) + 1.0,
            y + 40.0,
        );
    }

    fn resize_columns(a: &mut App, columns: i32) {
        let l = layout::compute(a);
        a.resized(a.width - l.grid.width + columns * l.cell.advance, a.height);
        assert_eq!(
            (layout::compute(a).columns, screen_of(a).columns),
            (columns as usize, columns as usize)
        );
    }

    fn click_slot_close(a: &mut App, index: usize) -> crate::geom::Rect {
        let r = layout::compute(a).tabs.slots[index].close.expect("close");
        let (x, y) = r.middle();
        a.pointer_moved(x, y);
        r
    }

    #[test]
    fn tabs_lifecycle_titles_reordering_carrying_and_resize() {
        let mut a = window();
        assert_eq!(
            (
                a.tabs.len(),
                a.tab().unwrap().title(),
                a.window_title().as_str()
            ),
            (1, "Terminal 1", "Terminal 1 — SeedTerm")
        );
        write(&mut a, "\x1b]0;make -j8\x07");
        assert_eq!(
            (a.tab().unwrap().title(), a.window_title().as_str()),
            ("make -j8", "make -j8 — SeedTerm")
        );

        let mut a = tabs(3);
        assert_eq!((a.tabs.len(), a.active), (3, 2));
        a.select_tab(0);
        assert_eq!(a.active, 0);
        a.close_tab(0);
        assert_eq!((a.tabs.len(), a.active), (2, 0));
        a.select_tab(1);
        a.close_tab(0);
        assert_eq!(a.active, 0);
        a.close_tab(0);
        assert!(a.exit, "the window ends with its last tab");

        let mut a = tabs(3);
        let active = a.tabs[a.active].id;
        assert!(a.window_shortcut(Key::Left, control_shift(), None));
        assert_eq!((a.active, a.tabs[1].id), (1, active));
        assert!(a.run_table_command(seeddesk_app_widgets::commands::ordering::BACKWARD));
        assert_eq!(a.tabs[0].id, active);
        assert!(a.window_shortcut(Key::Right, control_shift(), None));
        assert_eq!((a.active, a.tabs[1].id), (1, active));

        let mut a = tabs(3);
        let first = a.tabs[0].id;
        let r = layout::compute(&a).tabs.slots[0].area;
        move_to(&mut a, r.x + 4, r.centre_y());
        a.press(1);
        move_to(&mut a, r.x + 5, r.centre_y());
        assert!(a.carried.is_none());
        a.release();
        assert_eq!(a.active, 0);
        assert!(!a.take_effects().contains(&Effect::DragTab(first)));
        carry_tab(&mut a, 0);
        assert_eq!((a.carried, a.tabs.len()), (Some(first), 3));
        assert_eq!(a.take_effects(), vec![Effect::DragTab(first)]);
        a.release();
        assert_eq!(a.active, 0);

        let l = layout::compute(&a);
        let sy = f64::from(l.strip.centre_y());
        for s in &l.tabs.slots {
            assert_eq!(a.drop_index(f64::from(s.area.x), sy), s.index);
            assert_eq!(a.drop_index(f64::from(s.area.right() - 1), sy), s.index + 1);
        }
        assert_eq!(a.drop_index(f64::from(l.strip.right()) - 1.0, sy), 3);
        assert_eq!(
            a.drop_index(f64::from(l.grid.x) + 1.0, f64::from(l.grid.centre_y())),
            3
        );
        let s1 = l.tabs.slots[1].area;
        assert!(a.tab_carried_over(f64::from(s1.x) + 1.0, f64::from(s1.centre_y())));
        assert_eq!(a.drop_mark, Some(1));
        assert!(!a.tab_carried_over(f64::from(s1.x) + 2.0, f64::from(s1.centre_y())));
        assert!(a.tab_carried_away() && a.drop_mark.is_none());

        let mut from = tabs(2);
        write(&mut from, "\x1b]0;a running build\x07scrollback");
        let carried = from.tabs[1].id;
        let mut into = window();
        let tab = from.take_tab(carried).expect("the tab");
        assert!(from.tabs.len() == 1 && !from.exit);
        into.adopt_tab(tab, 0);
        assert_eq!((into.tabs.len(), into.active), (2, 0));
        let adopted = into.tab().expect("a tab");
        assert_eq!((adopted.id, adopted.title()), (carried, "a running build"));
        assert!(adopted
            .screen
            .visible_line(0)
            .is_some_and(|l| l.text(0, l.columns()).contains("scrollback")));
        let il = layout::compute(&into);
        assert_eq!(
            (adopted.screen.columns, adopted.screen.rows),
            (il.columns, il.rows)
        );
        let only = from.tabs[0].id;
        let tab = from.take_tab(only).expect("the tab");
        assert!(from.tabs.is_empty() && from.exit && tab.id == only);

        let mut src = window();
        write(&mut src, "cafe\u{301}.txt");
        let id = src.tab().unwrap().id;
        let mut dst = window();
        dst.adopt_tab(src.take_tab(id).unwrap(), 0);
        assert_eq!(line0(&dst), "cafe\u{301}.txt");
        write(&mut dst, "\u{308}");
        assert_eq!(line0(&dst), "cafe\u{301}.txt\u{308}");

        // Ended tabs keep their slots during hover/press; explicit removal does not retarget press.
        let mut a = app(940, 400);
        a.open_detached_tab();
        a.open_detached_tab();
        let all = ids(&a);
        let close_area = click_slot_close(&mut a, 1);
        a.press(1);
        a.tabs[0].ended_title = Some("ended".to_owned());
        a.poll_shells();
        assert_eq!(a.tabs.len(), 3);
        assert_eq!(
            layout::compute(&a).tabs.slots[1].close.expect("close"),
            close_area
        );
        a.release();
        assert_eq!(
            (ids(&a), a.tabs[0].title()),
            (vec![all[0], all[2]], "ended")
        );
        a.pointer_left();
        assert_eq!(ids(&a), [all[2]]);

        let mut a = app(940, 400);
        a.open_detached_tab();
        a.open_detached_tab();
        let all = ids(&a);
        click_slot_close(&mut a, 1);
        a.press(1);
        a.close_tab(0);
        a.release();
        assert_eq!(ids(&a), [all[1], all[2]]);

        // Resizing updates all tabs; refit/zoom preserve untouched output; held output drains before exit.
        let mut a = tabs(2);
        a.resized(400, 300);
        let l = layout::compute(&a);
        for t in &a.tabs {
            assert_eq!((t.screen.columns, t.screen.rows), (l.columns, l.rows));
        }

        let mut a = window();
        resize_columns(&mut a, 10);
        write(&mut a, "abcdefghij");
        resize_columns(&mut a, 5);
        resize_columns(&mut a, 10);
        assert_eq!(line0(&a), "abcdefghij");
        a.zoom(1);
        a.zoom(-1);
        assert_eq!(line0(&a), "abcdefghij");

        let mut tab = Tab::detached(1, 20, 4, "detached".into());
        tab.output = b"x\x1b[90b\x1b[31mz".to_vec();
        assert_eq!(tab.poll_within(8), (true, false));
        assert!(tab.has_output());
        let last = tab.screen.total_rows() - 1;
        assert_eq!(
            tab.screen.line(last).unwrap().cell(0).style,
            crate::colour::Style::PLAIN
        );
        while tab.has_output() {
            assert!(tab.poll_within(8).0);
        }
        assert!(tab.poll_within(8).1);
    }

    #[test]
    fn close_confirmation_guards_running_programs_and_input() {
        let mut a = tabs(2);
        a.request_close_tab(1);
        assert!(a.confirm.is_none() && a.tabs.len() == 1);

        let mut a = tabs(2);
        running(&mut a, 1, "cargo");
        a.request_close_tab(1);
        let c = a.confirm.as_ref().expect("a question");
        assert!(c.intent == CloseIntent::Tab(a.tabs[1].id) && c.detail.contains("cargo"));
        assert_eq!(a.tabs.len(), 2);
        a.cancel_close();
        assert!(a.confirm.is_none() && a.tabs.len() == 2);
        a.request_close_tab(1);
        a.confirm_close();
        assert!(a.confirm.is_none() && a.tabs.len() == 1);

        let mut a = window();
        a.request_close_window();
        assert!(a.exit);

        let mut a = tabs(3);
        running(&mut a, 0, "make");
        running(&mut a, 2, "ssh");
        a.request_close_window();
        let c = a.confirm.as_ref().expect("a question");
        assert!(
            c.intent == CloseIntent::Window
                && c.detail.contains("make")
                && c.detail.contains("1 other")
                && !a.exit
        );
        a.confirm_close();
        assert!(a.exit);

        let mut a = window();
        running(&mut a, 0, "cargo");
        a.request_close_tab(0);
        for (m, t) in [(control_shift(), "t"), (control(), "t"), (plain(), "y")] {
            a.key(Key::Character, m, Some(t));
        }
        assert!(a.tabs.len() == 1 && a.confirm.is_some());
        let (esc, sym) = crate::commands::press(Key::Escape, plain(), None);
        assert_eq!(
            a.command_table().matching(&esc, sym).unwrap().action,
            crate::commands::KEEP_OPEN
        );
        assert!(!a.run_table_command(1));
        a.key(Key::Escape, plain(), None);
        assert!(a.confirm.is_none() && a.tabs.len() == 1);
        a.request_close_tab(0);
        a.key(Key::Enter, plain(), None);
        assert!(a.confirm.is_none() && a.exit);

        let mut a = tabs(2);
        running(&mut a, 1, "cargo");
        a.request_close_tab(1);
        assert!(!a.takes_a_carried_tab());
        let tab = layout::compute(&a).tabs.slots[0].area;
        move_to(&mut a, tab.x + 2, tab.y + 2);
        assert_eq!(a.hovered, None);
        a.press(1);
        a.release();
        assert_eq!(a.active, 1);
        point_at_cell(&mut a, 0, 0);
        a.press(1);
        a.release();
        assert!(a.selection.is_none());
        press_answer(&mut a, false);
        assert!(a.confirm.is_none() && a.tabs.len() == 2);
        a.request_close_tab(1);
        press_answer(&mut a, true);
        assert!(a.confirm.is_none() && a.tabs.len() == 1);

        // Earlier tab closing shifts indices without forgetting confirm; target tab ending clears confirm.
        let mut a = tabs(3);
        running(&mut a, 2, "cargo");
        a.request_close_tab(2);
        a.close_tab(0);
        assert!(a.confirm.is_some());
        a.confirm_close();
        assert_eq!(a.tabs.len(), 1);

        let mut a = tabs(2);
        running(&mut a, 1, "cargo");
        a.request_close_tab(1);
        a.close_tab(1);
        assert!(a.confirm.is_none());
    }

    #[test]
    fn fullwidth_lookalikes_stay_characters_everywhere() {
        const PAIRS: [(Key, &str); 4] = [
            (Key::Backspace, "（"),
            (Key::Tab, "）"),
            (Key::Enter, "－"),
            (Key::Escape, "；"),
        ];
        for (named, text) in PAIRS {
            let (key, ksym) = crate::commands::press(named, plain(), None);
            let (typed, tsym) = crate::commands::press(Key::Character, plain(), Some(text));
            assert!(
                key.named.is_some() && typed.named.is_none() && tsym != ksym,
                "{text:?}"
            );
            assert_eq!(tsym, 0x0100_0000 | u32::from(text.chars().next().unwrap()));
            assert_eq!(typed.text.as_deref(), Some(text));
        }
        assert_eq!(
            crate::commands::press(Key::Character, plain(), Some("é")).1,
            0xe9
        );
        assert_eq!(crate::commands::press(Key::Character, plain(), None).1, 0);

        for text in LOOKALIKES {
            let mut a = window();
            running(&mut a, 0, "cargo");
            a.request_close_tab(0);
            a.key(Key::Character, plain(), Some(text));
            assert!(
                a.confirm.is_some() && !a.exit && a.tabs.len() == 1,
                "{text:?}"
            );
        }
        let mut a = window();
        running(&mut a, 0, "cargo");
        a.request_close_tab(0);
        a.key(Key::Escape, plain(), None);
        assert!(a.confirm.is_none() && !a.exit);
        a.request_close_tab(0);
        a.key(Key::Enter, plain(), None);
        assert!(a.exit);

        let mut a = window();
        a.open_search();
        for text in LOOKALIKES {
            a.key(Key::Character, plain(), Some(text));
            assert!(
                a.search.bar.is_open() && a.search.bar.has_keys(),
                "{text:?}"
            );
        }
        assert_eq!(a.search.bar.field().text(), LOOKALIKES.concat());
        a.key(Key::Tab, plain(), None);
        assert!(a.search.bar.is_open() && !a.search.bar.has_keys());
        a.tabs[0].capture_input();
        for text in LOOKALIKES {
            a.key(Key::Character, plain(), Some(text));
            assert!(a.search.bar.is_open(), "{text:?}");
        }
        assert_eq!(a.tabs[0].captured_input(), LOOKALIKES.concat().as_bytes());
        a.key(Key::Escape, plain(), None);
        assert!(!a.search.bar.is_open());

        let mut a = window();
        a.tabs[0].capture_input();
        for text in LOOKALIKES {
            a.key(Key::Character, plain(), Some(text));
        }
        for key in [Key::Backspace, Key::Tab, Key::Enter, Key::Escape] {
            a.key(key, plain(), None);
        }
        let mut expected = LOOKALIKES.concat().into_bytes();
        expected.extend_from_slice(b"\x7f\t\r\x1b");
        assert_eq!(a.tabs[0].captured_input(), expected);
        assert!(!a.exit && !a.search.bar.is_open());
    }

    #[test]
    fn shortcuts_tab_navigation_zoom_and_theme_face() {
        let mut a = window();
        a.key(Key::Character, control_shift(), Some("t"));
        assert_eq!(a.tabs.len(), 2);
        a.key(Key::Character, control_shift(), Some("w"));
        assert_eq!(a.tabs.len(), 1);
        a.key(Key::Character, control_shift(), Some("f"));
        assert!(a.search.bar.is_open());
        a.key(Key::Escape, plain(), None);
        assert!(!a.search.bar.is_open());

        let mut a = window();
        assert!(!a.key(Key::Character, control(), Some("c")));
        assert!(a.tabs.len() == 1 && !a.search.bar.is_open());
        a.key(Key::Character, control(), Some("t"));
        assert_eq!((a.tabs.len(), a.active), (2, 1));
        assert!(screen_of(&a).title.is_none());

        let mut a = tabs(3);
        a.select_tab(1);
        a.key(Key::Character, control(), Some("w"));
        assert_eq!((a.tabs.len(), a.active), (2, 1));
        running(&mut a, 1, "cargo");
        let id = a.tabs[1].id;
        a.key(Key::Character, control(), Some("w"));
        assert_eq!(
            a.confirm.as_ref().expect("confirm").intent,
            CloseIntent::Tab(id)
        );
        assert_eq!(a.tabs.len(), 2);
        a.key(Key::Enter, plain(), None);
        assert!(a.confirm.is_none() && a.tabs.len() == 1 && a.tabs.iter().all(|t| t.id != id));

        let mut a = tabs(3);
        a.select_tab(0);
        for (label, key, mods, expected) in [
            ("plain tab stays", Key::Tab, plain(), 0),
            ("shift tab stays", Key::Tab, shift(), 0),
            ("ctrl+tab -> 1", Key::Tab, control(), 1),
            ("ctrl+tab -> 2", Key::Tab, control(), 2),
            ("ctrl+tab wraps -> 0", Key::Tab, control(), 0),
            ("ctrl+shift+tab wraps -> 2", Key::Tab, control_shift(), 2),
            ("ctrl+shift+tab -> 1", Key::Tab, control_shift(), 1),
            ("ctrl+pgdn -> 2", Key::PageDown, control(), 2),
            ("ctrl+pgdn wraps -> 0", Key::PageDown, control(), 0),
            ("ctrl+pgdn -> 1", Key::PageDown, control(), 1),
            ("ctrl+pgup -> 0", Key::PageUp, control(), 0),
            ("ctrl+pgup wraps -> 2", Key::PageUp, control(), 2),
        ] {
            a.key(key, mods, None);
            assert_eq!(a.active, expected, "{label}");
        }

        let mut a = window();
        let cols = layout::compute(&a).columns;
        a.key(Key::Character, control(), Some("+"));
        a.key(Key::Character, control(), Some("+"));
        let larger = layout::compute(&a);
        assert!(larger.cell.advance > 0 && larger.columns < cols);
        assert_eq!(screen_of(&a).columns, larger.columns);
        a.key(Key::Character, control(), Some("0"));
        assert_eq!(layout::compute(&a).columns, cols);
        for _ in 0..200 {
            a.zoom(1);
        }
        assert!(a.text_size == crate::theme::MAXIMUM_TEXT_SIZE && !a.zoom(1));
        for _ in 0..200 {
            a.zoom(-1);
        }
        assert_eq!(a.text_size, crate::theme::MINIMUM_TEXT_SIZE);

        use crate::font::tests::coding_in;
        use seeddesk_ui::appearance::{theme::Face as ThemeFace, MonospaceFont};
        let mut a = window();
        let orig = layout::compute(&a);
        let theme = coding_in(ThemeFace::JetbrainsMono, MonospaceFont::Regular);
        a.appearance_changed();
        let themed = layout::compute(&a);
        assert!(themed.cell != orig.cell && themed.columns != orig.columns);
        assert_eq!(screen_of(&a).columns, themed.columns);
        drop(theme);
        a.appearance_changed();
        let back = layout::compute(&a);
        assert_eq!(
            (back.cell, back.columns, screen_of(&a).columns),
            (orig.cell, orig.columns, orig.columns)
        );
    }

    #[test]
    fn a_new_tab_starts_where_the_tab_being_shown_is_working() {
        let (_guard, dir) = canonical_dir("new-tab-directory");
        let mut a = window();
        let cmd = ["/bin/sh", "-c", "exec sleep infinity"].map(OsString::from);
        assert!(a.open_initial_command(Some(&dir), &cmd));
        a.tab().unwrap().start.as_ref().unwrap().wait();
        a.receive_starts();
        assert_eq!(a.tab().and_then(Tab::working_directory), Some(dir.clone()));
        a.key(Key::Character, control(), Some("t"));
        assert_eq!((a.tabs.len(), a.active), (3, 2));
        a.tab().unwrap().start.as_ref().unwrap().wait();
        a.receive_starts();
        assert_eq!(a.tab().and_then(Tab::working_directory), Some(dir));
    }

    #[test]
    fn scrollback_wheel_scrollbar_and_live_output_pinning() {
        let mut a = window();
        for i in 0..200 {
            write(&mut a, &format!("line {i}\r\n"));
        }
        assert!(screen_of(&a).at_bottom());
        a.key(Key::PageUp, shift(), None);
        assert!(!screen_of(&a).at_bottom());
        a.key(Key::Home, shift(), None);
        assert_eq!(screen_of(&a).view, screen_of(&a).maximum_view());
        a.key(Key::Character, plain(), Some("x"));
        assert!(screen_of(&a).at_bottom());

        let mut a = window();
        fill_scrollback(&mut a, 200, "line\r\n");
        assert!(a.scroll_by(WHEEL_ROWS));
        assert_eq!(screen_of(&a).view, usize::try_from(WHEEL_ROWS).unwrap_or(0));
        a.scroll_by(-WHEEL_ROWS);
        assert!(screen_of(&a).at_bottom() && !a.scroll_by(-WHEEL_ROWS));

        let mut alt = window();
        write(&mut alt, "\x1b[?1049h");
        assert!(!alt.scroll_by(3) && screen_of(&alt).at_bottom());

        let mut a = window();
        fill_scrollback(&mut a, 500, "line\r\n");
        let track = layout::compute(&a).track.expect("a track");
        move_to(&mut a, track.x + 1, track.y + 1);
        a.press(1);
        assert_eq!(screen_of(&a).view, screen_of(&a).maximum_view());
        move_to(&mut a, track.x + 1, track.bottom() - 1);
        a.release();
        assert!(screen_of(&a).at_bottom());

        let mut a = app(600, 200);
        let l = layout::compute(&a);
        fill_scrollback(&mut a, l.rows, "one two\r\n");
        let area = l.cell_box(0, 0, 1);
        point_at_cell(&mut a, 0, 0);
        a.press(1);
        let first = screen_of(&a).first_visible_row();
        write(&mut a, "new output\r\n");
        assert_eq!(screen_of(&a).first_visible_row(), first);
        move_to(&mut a, area.x + l.cell.advance * 3, area.y + 1);
        a.release();
        assert_eq!(a.selected_text().as_deref(), Some("one"));
        a.tab_mut().unwrap().screen.scroll_view(isize::MIN);
        assert!(!screen_of(&a).following());
        let first = screen_of(&a).first_visible_row();
        write(&mut a, "more output\r\n");
        assert_eq!(screen_of(&a).first_visible_row(), first);
        a.key(Key::Character, plain(), Some("x"));
        assert!(screen_of(&a).following());
        a.press(2);
        a.release();
        assert!(!screen_of(&a).following());
        a.run_table_command(34);
        assert!(screen_of(&a).following());
        a.press(2);
        a.release();
        let dst = paste_request(&mut a);
        a.pasted(dst, "hello");
        assert!(screen_of(&a).following());

        // Empty click only restores following that it paused.
        let mut a = app(600, 200);
        click_cell(&mut a, 0, 0, 1);
        assert!(screen_of(&a).following());
        a.tab_mut().unwrap().screen.anchor_view();
        a.press(1);
        a.release();
        assert!(!screen_of(&a).following());
    }

    #[test]
    fn selection_and_clipboard_copy_variants() {
        let mut a = window();
        write(&mut a, "one two/three four");
        click_cell(&mut a, 0, 5, 2);
        assert_eq!(a.selected_text().as_deref(), Some("two/three"));
        assert_eq!(a.selection.expect("a selection").grain, Grain::Word);
        click_cell(&mut a, 0, 5, 3);
        assert_eq!(a.selected_text().as_deref(), Some("one two/three four"));
        assert!(a.clipboard.is_none() && !a.take_effects().contains(&Effect::OfferClipboard));

        let mut a = window();
        write(&mut a, "a漢字b 🌍!");
        for col in 0..6 {
            click_cell(&mut a, 0, col, 2);
            assert_eq!(a.selected_text().as_deref(), Some("a漢字b"), "col {col}");
        }
        for col in [7, 8] {
            click_cell(&mut a, 0, col, 2);
            assert_eq!(a.selected_text().as_deref(), Some("🌍"), "col {col}");
        }

        let mut a = window();
        write(&mut a, "abcdefghij");
        a.take_effects();
        point_at_cell(&mut a, 0, 2);
        a.press(1);
        point_at_cell(&mut a, 0, 6);
        a.release();
        assert_eq!(a.selected_text().as_deref(), Some("cdef"));
        assert!(a.clipboard.is_none() && !a.take_effects().contains(&Effect::OfferClipboard));

        // Selection across soft-wrapped line comes out without newline; wide-glyph padding dropped.
        let mut a = window();
        let cols = screen_of(&a).columns;
        write(
            &mut a,
            &std::iter::repeat_n('a', cols + 5).collect::<String>(),
        );
        point_at_cell(&mut a, 0, 0);
        a.press(1);
        point_at_cell(&mut a, 1, 5);
        a.release();
        let sel = a.selected_text().expect("a selection");
        assert!(!sel.contains('\n') && sel.len() == cols + 5);

        for (input, expected) in [("hello world", "hello world"), ("hello界", "hello界")] {
            let mut a = window();
            a.tab_mut().unwrap().screen.resize(6, 4);
            write(&mut a, input);
            a.selection = Some(Selection {
                anchor: spot(0, 0),
                head: spot(1, 5),
                grain: Grain::Character,
            });
            assert_eq!(a.selected_text().as_deref(), Some(expected), "{input}");
        }

        struct CopyCase(
            &'static str,
            &'static str,
            Option<usize>,
            Option<&'static str>,
        );
        const COPY_CASES: &[CopyCase] = &[
            CopyCase("plain word", "copy me", Some(1), Some("copy")),
            CopyCase(
                "decomposed mark",
                "cafe\u{301} next",
                Some(3),
                Some("cafe\u{301}"),
            ),
            CopyCase("nothing selected", "", None, None),
        ];
        for &CopyCase(label, output, click_col, expected) in COPY_CASES {
            let mut a = window();
            if !output.is_empty() {
                write(&mut a, output);
            }
            if let Some(col) = click_col {
                click_cell(&mut a, 0, col, 2);
            }
            a.take_effects();
            a.key(Key::Character, control_shift(), Some("c"));
            assert_eq!(a.clipboard.as_deref(), expected, "{label}");
            let fx = a.take_effects();
            assert_eq!(
                fx.contains(&Effect::OfferClipboard),
                expected.is_some(),
                "{label}"
            );
            if expected.is_none() {
                assert!(fx.is_empty(), "{label}");
            }
        }
    }

    #[test]
    fn paste_routing_retirement_and_queue_pacing() {
        let mut a = window();
        let dst = paste_request(&mut a);
        assert!(matches!(dst, PasteDestination::Tab(s) if s.subject == a.tabs[0].id));
        scroll_away(&mut a);
        a.pasted(dst, "hello");
        assert!(screen_of(&a).at_bottom());

        let mut a = window();
        a.open_search();
        let dst = paste_request(&mut a);
        assert!(matches!(dst, PasteDestination::Search(_)));
        a.pasted(dst, "needle");
        assert_eq!(a.search.bar.query(), "needle");

        // Dropped while requesting tab is hidden, or hidden and shown again.
        let mut a = window();
        scroll_away(&mut a);
        let dst = paste_request(&mut a);
        let id = a.tabs[0].id;
        a.open_detached_tab();
        scroll_away(&mut a);
        a.tabs.swap(0, 1);
        a.select_tab(0);
        a.open_search();
        a.pasted(dst, "hello");
        assert_eq!((a.active, a.tabs[1].id, a.search.bar.query()), (0, id, ""));
        assert!(
            a.tabs[0].id != id && !a.tabs[0].screen.at_bottom() && !a.tabs[1].screen.at_bottom()
        );

        let mut a = window();
        let dst = paste_request(&mut a);
        a.open_detached_tab();
        a.select_tab(0);
        scroll_away(&mut a);
        a.report("Earlier trouble.");
        a.pasted(dst, "hello");
        assert!(a.active == 0 && !screen_of(&a).at_bottom() && a.status.is_trouble());

        // Close confirmation retires pending paste even when kept open; fresh paste works.
        let mut a = window();
        let dst = paste_request(&mut a);
        running(&mut a, 0, "vim");
        a.request_close_tab(0);
        assert!(a.confirm.is_some());
        a.cancel_close();
        scroll_away(&mut a);
        a.report("Earlier trouble.");
        assert!(!a.paste_still_wanted(dst));
        a.pasted(dst, "hello");
        assert!(!screen_of(&a).at_bottom() && !a.tabs[0].has_input());
        assert_eq!(a.status.text(), "Earlier trouble.");
        let fresh = paste_request(&mut a);
        a.pasted(fresh, "hello");
        assert!(screen_of(&a).at_bottom());

        // Paste follows tab across strip reorder; closed tab with reused index drops paste.
        let mut a = window();
        scroll_away(&mut a);
        a.open_detached_tab();
        let dst = paste_request(&mut a);
        let id = a.tab().unwrap().id;
        scroll_away(&mut a);
        a.tabs.swap(0, 1);
        a.active = 0;
        a.settle_subjects();
        a.pasted(dst, "hello");
        assert!(
            a.tabs[0].id == id && a.tabs[0].screen.at_bottom() && !a.tabs[1].screen.at_bottom()
        );

        let mut a = window();
        let dst = paste_request(&mut a);
        a.open_detached_tab();
        a.close_tab(0);
        scroll_away(&mut a);
        a.pasted(dst, "hello");
        assert!(!screen_of(&a).at_bottom() && a.status.is_empty());

        // Search paste survives focus move to tab, but closing search (even if reopened) drops it.
        let mut a = window();
        a.open_search();
        let dst = paste_request(&mut a);
        a.key(Key::Tab, plain(), None);
        a.open_detached_tab();
        scroll_away(&mut a);
        assert!(!a.search.bar.has_keys());
        a.pasted(dst, "needle");
        assert!(a.search.bar.query() == "needle" && !screen_of(&a).at_bottom());

        for reopen in [false, true] {
            let mut a = window();
            a.open_search();
            let dst = paste_request(&mut a);
            a.close_search();
            if reopen {
                a.open_search();
            }
            scroll_away(&mut a);
            a.pasted(dst, "needle");
            assert!(a.search.bar.query().is_empty() && !screen_of(&a).at_bottom());
        }

        let mut a = window();
        let id = a.tabs[0].id;
        assert!(a.tabs[0].pty.is_none());
        let PasteDestination::Tab(shown) = paste_request(&mut a) else {
            panic!("the paste was for the tab");
        };
        a.pasted_bytes(shown, b"a new paste".to_vec());
        assert!(!a.tabs[0].has_input() && !a.status.is_trouble());
        assert!(a.tabs[0].pending.paste(b"remaining paste".to_vec(), true));
        assert!(a.tabs[0].pending.input(b"later typing") && a.tabs[0].has_input());
        a.flush_shells();
        assert!(!a.tabs[0].has_input() && a.tabs[0].pending.ordinary == 0 && a.tabs[0].id == id);

        // Large paste pacing and ordering across short, WouldBlock, and Interrupted writes.
        let bp = crate::screen::Modes {
            bracketed_paste: true,
            ..Default::default()
        };
        for size in [2 * 1024 * 1024, 5 * 1024 * 1024] {
            let mut q = super::InputQueue::default();
            let text = format!("{}\né終", "x".repeat(size));
            assert!(
                q.input(b"before") && q.paste(text.as_bytes().to_vec(), true) && q.input(b"after")
            );
            let (mut out, mut calls) = (Vec::new(), 0);
            while !q.blocks.is_empty() {
                let before = out.len();
                q.begin_turn();
                q.flush(|bytes| {
                    calls += 1;
                    if calls % 3 == 0 {
                        return Err(std::io::ErrorKind::WouldBlock.into());
                    }
                    if calls % 7 == 0 {
                        return Err(std::io::ErrorKind::Interrupted.into());
                    }
                    let n = bytes.len().min(32768);
                    out.extend_from_slice(&bytes[..n]);
                    Ok(n)
                });
                assert!(out.len() - before <= MAX_PENDING_BYTES);
            }
            let mut expected = b"before".to_vec();
            expected.extend(crate::keys::paste(&text, &bp));
            expected.extend(b"after");
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn search_matching_navigation_and_field_input() {
        let mut a = window();
        for i in 0..40 {
            write(&mut a, &format!("line {i} apple\r\n"));
        }
        write(&mut a, "no fruit here\r\n");
        a.open_search();
        type_chars(&mut a, "apple");
        assert_eq!(
            (
                a.search.hits.len(),
                a.search.bar.readout().as_str(),
                a.search.bar.current_index()
            ),
            (40, "40 of 40", Some(39))
        );
        for (m, want) in [(plain(), 38), (shift(), 39), (shift(), 0)] {
            a.key(Key::Enter, m, None);
            assert_eq!(a.search.bar.current_index(), Some(want));
        }

        let mut a = window();
        write(&mut a, "Makefile\r\n");
        a.open_search();
        type_chars(&mut a, "makef");
        assert_eq!(a.search.hits.len(), 1);
        a.key(Key::Character, plain(), Some("z"));
        assert!(a.search.hits.is_empty() && a.search.bar.current_index().is_none());
        assert_eq!(a.search.bar.readout(), "No matches");

        let mut a = window();
        for i in 0..3 {
            write(&mut a, &format!("apple {i}\r\n"));
        }
        a.key(Key::Function(3), plain(), None);
        assert!(!a.search.bar.is_open());
        a.open_search();
        type_chars(&mut a, "apple");
        assert_eq!(a.search.bar.current_index(), Some(2));
        a.key(Key::Function(3), plain(), None);
        assert_eq!(a.search.bar.current_index(), Some(1));
        a.key(Key::Function(3), shift(), None);
        assert_eq!(a.search.bar.current_index(), Some(2));
        a.key(Key::Tab, plain(), None);
        assert!(a.search.bar.is_open() && !a.search.bar.has_keys() && a.search.hits.len() == 3);
        a.key(Key::Function(3), plain(), None);
        assert_eq!(a.search.bar.current_index(), Some(1));

        let mut a = window();
        write(&mut a, "cargo build\r\n");
        a.selection = Some(Selection {
            anchor: spot(0, 0),
            head: spot(0, 5),
            grain: Grain::Character,
        });
        a.key(Key::Character, control_shift(), Some("F"));
        assert_eq!((a.search.bar.query(), a.search.hits.len()), ("cargo", 1));

        let mut a = window();
        write(&mut a, "the needle\r\n");
        fill_scrollback(&mut a, 300, "hay\r\n");
        assert!(screen_of(&a).at_bottom());
        a.open_search();
        type_chars(&mut a, "needle");
        assert!(!screen_of(&a).at_bottom());
        let row = screen_of(&a).row_of(a.search.hits[0].line).expect("kept");
        let first = screen_of(&a).first_visible_row();
        assert!(row >= first && row < first + screen_of(&a).rows);

        let mut a = window();
        a.open_search();
        let mut input = seeddesk_app_widgets::field_input::Input::new(Default::default());
        let m = seeddesk_ui::TextFieldModifiers::default();
        for typed in ["a", "b"] {
            assert!(input.key(&mut a, u32::from(typed.as_bytes()[0]), Some(typed), m));
        }
        assert!(input.key(&mut a, 0xff08, None, m));
        assert_eq!(
            (a.search.bar.query(), screen_of(&a).cursor_position().column),
            ("a", 0)
        );
    }

    #[test]
    fn controlled_search_reconciliation_and_geometry() {
        let mut a = window();
        write(&mut a, "one\r\none\r\none");
        let survivor = a.tab().unwrap().id;
        a.open_detached_tab();
        write(&mut a, "empty");
        let removed = a.tab().unwrap().id;
        controlled_find(&mut a, "one");
        assert!(a.search.hits.is_empty());
        let tab = a.take_tab(removed).unwrap();
        assert_eq!(
            (a.tab().unwrap().id, a.search.bar.readout().as_str()),
            (survivor, "Searching…")
        );
        deliver_find(&mut a);
        assert_eq!(a.search.bar.matches().len(), 3);
        a.key(Key::Function(3), plain(), None);
        assert_eq!(a.search.bar.current_index(), Some(1));
        let mut dst = window();
        controlled_find(&mut dst, "one");
        dst.adopt_tab(a.take_tab(survivor).unwrap(), 0);
        deliver_find(&mut dst);
        assert_eq!(dst.search.bar.matches().len(), 3);
        dst.adopt_tab(tab, 0);
        deliver_find(&mut dst);
        assert!(dst.search.hits.is_empty());

        let mut a = window();
        write(&mut a, "one");
        controlled_find(&mut a, "one");
        assert_eq!(a.search.bar.matches().len(), 1);
        a.open_detached_tab();
        let empty = a.tab().unwrap().id;
        assert_eq!(a.search.bar.readout(), "Searching…");
        deliver_find(&mut a);
        assert!(a.search.hits.is_empty());
        let detached = a.take_tab(empty).unwrap();
        assert_eq!(a.search.bar.readout(), "Searching…");
        deliver_find(&mut a);
        assert_eq!(a.search.bar.matches().len(), 1);
        a.adopt_tab(detached, 1);
        assert_eq!(
            (a.search.bar.query(), a.search.bar.readout().as_str()),
            ("one", "Searching…")
        );
        deliver_find(&mut a);
        assert!(a.search.hits.is_empty());

        let mut a = app(1000, 300);
        write(&mut a, "one");
        controlled_find(&mut a, "one");
        assert_eq!(a.search.bar.matches().len(), 1);
        let qrect = |a: &App| layout::compute(a).search.unwrap().bar.query.area;
        let query = qrect(&a);
        for bytes in [
            b"\r\nnoise".as_slice(),
            b"\r\none\r\none\r\none\r\none\r\none\r\none\r\none\r\none\r\none",
        ] {
            a.tab_mut().unwrap().screen.feed(bytes);
            assert_eq!(qrect(&a), query);
            a.reconcile_search(None);
            assert!(a.search.bar.readout().starts_with("Previous results:") && qrect(&a) == query);
            deliver_find(&mut a);
            assert_eq!(qrect(&a), query);
        }
        assert_eq!(a.search.bar.matches().len(), 10);

        // Background output keeps active anchor and skips starting a lookup.
        let mut a = window();
        a.tab_mut().unwrap().screen.resize(20, 2);
        write(&mut a, "one\r\none\r\none");
        a.open_detached_tab();
        let bg = a.active;
        a.select_tab(0);
        controlled_find(&mut a, "one");
        a.step_hit(Toward::Earlier);
        assert_eq!(a.search.bar.current_index(), Some(1));
        let scans = a.search.scans;
        for _ in 0..3 {
            a.tabs[bg].screen.feed(b"noise\r\n");
            a.poll_shells();
            a.step_hit(Toward::Earlier);
        }
        assert_eq!(
            (a.search.scans, a.search.bar.current_index()),
            (scans, Some(1))
        );
        let first = screen_of(&a).number_of(screen_of(&a).first_visible_row());
        a.tab_mut().unwrap().screen.feed(b"\r\none");
        a.poll_shells();
        deliver_find(&mut a);
        assert_eq!(a.search.bar.current_index(), Some(1));
        assert_eq!(
            screen_of(&a).number_of(screen_of(&a).first_visible_row()),
            first
        );

        // Disabled Find button press stays inactive while output arrives until pointer leaves.
        use seeddesk_app_widgets::find_bar::Part;
        let mut a = window();
        controlled_find(&mut a, "one");
        let bar = layout::compute(&a).search.unwrap();
        let earlier = bar
            .bar
            .parts()
            .into_iter()
            .find(|(p, _)| *p == Part::Earlier)
            .unwrap()
            .1;
        let s = f64::from(bar.scale);
        a.pointer_moved(f64::from(earlier.x + 1) * s, f64::from(earlier.y + 1) * s);
        a.press(1);
        write(&mut a, "one\r\none");
        a.poll_shells();
        deliver_find(&mut a);
        assert!(!a.search.bar.enabled(Part::Earlier));
        let selected = a.search.bar.current_index();
        a.release();
        assert!(a.search.bar.current_index() == selected && !a.search.bar.enabled(Part::Earlier));
        a.pointer_left();
        assert!(a.search.bar.enabled(Part::Earlier));
        a.key(Key::Enter, plain(), None);
        assert_eq!(a.search.bar.current_index(), Some(0));
    }

    #[test]
    fn pointer_controls_and_shift_click_links() {
        let mut a = window();
        let l = layout::compute(&a);
        let nt = l.tabs.new_tab.expect("new-tab");
        move_to(&mut a, nt.x + 2, nt.centre_y());
        assert!(a.hovered == Some(Control::NewTab) && a.hovered_button_state().is_some());
        click_slot_close(&mut a, 0);
        assert_eq!(a.hovered, Some(Control::CloseTab(a.tabs[0].id)));
        move_to(&mut a, l.grid.x + 1, l.grid.y + 1);
        assert!(a.hovered == Some(Control::Grid) && a.hovered_button_state().is_none());
        a.pointer_left();
        assert_eq!(a.hovered, None);

        let mut a = tabs(2);
        click_slot_close(&mut a, 1);
        a.press(1);
        let grid = layout::compute(&a).grid;
        move_to(&mut a, grid.x + 1, grid.y + 1);
        a.release();
        assert_eq!(a.tabs.len(), 2);
        click_slot_close(&mut a, 1);
        a.press(1);
        a.release();
        assert_eq!(a.tabs.len(), 1);

        let mut a = tabs(2);
        let label = layout::compute(&a).tabs.slots[1].label;
        move_to(&mut a, label.x + 1, label.centre_y());
        a.take_effects();
        assert!(a.secondary(true) && a.tabs.len() == 1);
        let fx = a.take_effects();
        assert!(
            fx.contains(&Effect::Retitle)
                && !fx.iter().any(|e| matches!(e, Effect::RequestPaste(_)))
        );
        point_at_cell(&mut a, 0, 0);
        a.take_effects();
        assert!(!a.secondary(true) && a.take_effects().is_empty());

        const U: &str = "https://example.com/a";
        const L1: &str = "see https://example.com/a now";
        const L2: &str = "https://example.com/a  https://example.com/b";
        const L3: &str = "make: *** [Makefile:37: build] Error 101";
        type LinkCase = (
            &'static str,
            &'static str,
            bool,
            (usize, usize),
            Option<&'static str>,
            Option<&'static str>,
            Option<&'static str>,
        );
        const LINK_CASES: &[LinkCase] = &[
            (
                "shift click opens",
                L1,
                true,
                (6, 6),
                Some(U),
                Some(U),
                None,
            ),
            ("click without shift", L1, false, (6, 6), None, None, None),
            (
                "shift drag selects",
                L1,
                true,
                (4, 12),
                Some(U),
                None,
                Some("https://"),
            ),
            (
                "release on other url",
                L2,
                true,
                (3, 25),
                Some(U),
                None,
                None,
            ),
            ("ordinary output", L3, true, (8, 8), None, None, None),
        ];
        for &(label, text, with_shift, (pcol, rcol), hovered, opened, selected) in LINK_CASES {
            let mut a = window();
            write(&mut a, text);
            if with_shift {
                a.set_modifiers(shift());
            }
            point_at_cell(&mut a, 0, pcol);
            a.refresh_link();
            assert_eq!(
                a.link.as_ref().map(|l| l.address.as_str()),
                hovered,
                "{label}"
            );
            a.take_effects();
            a.press(1);
            if rcol != pcol {
                point_at_cell(&mut a, 0, rcol);
            }
            a.release();
            let fx = a.take_effects();
            match opened {
                Some(url) => assert_eq!(fx, vec![Effect::OpenLink(url.into())], "{label}"),
                None => assert!(
                    !fx.iter().any(|e| matches!(e, Effect::OpenLink(_))),
                    "{label}"
                ),
            }
            if let Some(sel) = selected {
                assert_eq!(a.selected_text().as_deref(), Some(sel), "{label}");
            }
        }

        // Wrapped addresses open whole and ignore padding; printed spaces split addresses.
        let click_no_link = |a: &mut App, row: usize, col: usize| {
            point_at_cell(a, row, col);
            a.refresh_link();
            assert!(a.link.is_none());
            a.take_effects();
            a.press(1);
            a.release();
            assert!(a.take_effects().is_empty());
        };
        for (addr, widened, end_col, padding) in [
            ("https://example.co/漢x", false, 3, 19..20),
            ("https://example.com/abcd", true, 4, 20..40),
        ] {
            let mut a = window();
            resize_columns(&mut a, 20);
            write(&mut a, &format!("{addr} rest"));
            if widened {
                resize_columns(&mut a, 40);
            }
            a.set_modifiers(shift());
            for (r, c) in [(0, 5), (1, 0), (1, 1)] {
                point_at_cell(&mut a, r, c);
                a.refresh_link();
                let link = a.link.as_ref().expect("full hovered address");
                assert_eq!(
                    (link.address.as_str(), link.start, link.end),
                    (addr, spot(0, 0), spot(1, end_col))
                );
                a.take_effects();
                a.press(1);
                a.release();
                assert_eq!(a.take_effects(), vec![Effect::OpenLink(addr.into())]);
            }
            for col in padding {
                click_no_link(&mut a, 0, col);
            }
        }

        let mut a = window();
        resize_columns(&mut a, 20);
        write(&mut a, "https://example.co/ 漢x");
        resize_columns(&mut a, 40);
        a.set_modifiers(shift());
        point_at_cell(&mut a, 0, 5);
        a.refresh_link();
        assert_eq!(a.link.as_ref().unwrap().end, spot(0, 19));
        a.take_effects();
        a.press(1);
        a.release();
        assert_eq!(
            a.take_effects(),
            vec![Effect::OpenLink("https://example.co/".into())]
        );
        for (r, c) in [(0, 19), (1, 0)] {
            click_no_link(&mut a, r, c);
        }

        let mut a = window();
        write(&mut a, U);
        a.set_modifiers(shift());
        point_at_cell(&mut a, 0, 3);
        a.refresh_link();
        a.press(1);
        a.refresh_link();
        assert!(a.link.is_some());
        point_at_cell(&mut a, 0, 10);
        a.refresh_link();
        assert!(a.link.is_none());
        a.release();
        point_at_cell(&mut a, 0, 3);
        a.refresh_link();
        assert!(a.link.is_some());
        a.set_modifiers(plain());
        a.refresh_link();
        assert!(a.link.is_none() && a.redraw);
    }

    #[test]
    fn mouse_reporting_encodings_and_release_hygiene() {
        use MouseReport::{Motion, Press, Release, WheelDown, WheelUp};
        const M3: &[u8] = b"\x1b[?1003h";
        const M3S: &[u8] = b"\x1b[?1003h\x1b[?1006h";
        const M0: &[u8] = b"\x1b[?1000h";
        const M0S: &[u8] = b"\x1b[?1000h\x1b[?1006h";
        struct RCase(
            &'static str,
            (usize, usize),
            &'static [u8],
            MouseReport,
            (usize, usize),
            &'static [u8],
        );
        const REPORT_CASES: &[RCase] = &[
            RCase(
                "sgr motion unheld",
                (80, 24),
                M3S,
                Motion { held: None },
                (2, 4),
                b"\x1b[<35;5;3M",
            ),
            RCase(
                "sgr motion held left",
                (80, 24),
                M3S,
                Motion { held: Some(0) },
                (2, 4),
                b"\x1b[<32;5;3M",
            ),
            RCase(
                "sgr motion held right",
                (80, 24),
                M3S,
                Motion { held: Some(2) },
                (2, 4),
                b"\x1b[<34;5;3M",
            ),
            RCase(
                "legacy motion unheld",
                (80, 24),
                M3,
                Motion { held: None },
                (0, 0),
                b"\x1b[MC!!",
            ),
            RCase(
                "legacy motion held",
                (80, 24),
                M3,
                Motion { held: Some(0) },
                (0, 0),
                b"\x1b[M@!!",
            ),
            RCase(
                "sgr wheel up",
                (80, 24),
                M0S,
                WheelUp,
                (0, 0),
                b"\x1b[<64;1;1M",
            ),
            RCase(
                "sgr wheel down",
                (80, 24),
                M0S,
                WheelDown,
                (0, 0),
                b"\x1b[<65;1;1M",
            ),
            RCase(
                "sgr press left",
                (80, 24),
                M0S,
                Press { button: 0 },
                (2, 4),
                b"\x1b[<0;5;3M",
            ),
            RCase(
                "sgr press middle",
                (80, 24),
                M0S,
                Press { button: 1 },
                (2, 4),
                b"\x1b[<1;5;3M",
            ),
            RCase(
                "sgr press right",
                (80, 24),
                M0S,
                Press { button: 2 },
                (2, 4),
                b"\x1b[<2;5;3M",
            ),
            RCase(
                "sgr release left",
                (80, 24),
                M0S,
                Release { button: 0 },
                (2, 4),
                b"\x1b[<0;5;3m",
            ),
            RCase(
                "sgr release right",
                (80, 24),
                M0S,
                Release { button: 2 },
                (2, 4),
                b"\x1b[<2;5;3m",
            ),
            RCase(
                "legacy press origin",
                (300, 300),
                M0,
                Press { button: 0 },
                (0, 0),
                b"\x1b[M\x20\x21\x21",
            ),
            RCase(
                "legacy press oob",
                (300, 300),
                M0,
                Press { button: 0 },
                (250, 250),
                b"",
            ),
        ];
        for &RCase(label, (cols, rows), seq, kind, (row, col), expected) in REPORT_CASES {
            let mut screen = Screen::new(cols, rows);
            screen.feed(seq);
            assert_eq!(
                super::mouse_report(kind, plain(), row, col, &screen),
                expected,
                "{label}"
            );
        }
        {
            let mut screen = Screen::new(80, 24);
            screen.feed(M0S);
            let alt_ctrl = crate::keys::Modifiers {
                alt: true,
                control: true,
                ..plain()
            };
            assert_eq!(
                super::mouse_report(Press { button: 2 }, alt_ctrl, 2, 4, &screen),
                b"\x1b[<26;5;3M",
                "right press with Alt(+8) + Ctrl(+16) reports button 26"
            );
            assert_eq!(
                super::mouse_report(Release { button: 2 }, control(), 2, 4, &screen),
                b"\x1b[<18;5;3m",
                "right release with Ctrl(+16) reports button 18"
            );
        }

        let mut a = window();
        write(&mut a, "\x1b[?1000h\x1b[?1006h");
        assert_eq!(screen_of(&a).modes.mouse(), MouseTracking::Buttons);
        fill_scrollback(&mut a, 200, "line\r\n");
        point_at_cell(&mut a, 1, 1);
        assert!(!a.scroll_by(WHEEL_ROWS) && screen_of(&a).at_bottom());
        point_at_cell(&mut a, 2, 4);
        a.press(1);
        assert!(a.selection.is_none());
        a.release();

        let mut a = window();
        write(&mut a, "select me\x1b[?1000h");
        a.set_modifiers(shift());
        point_at_cell(&mut a, 0, 1);
        a.press(2);
        a.release();
        assert_eq!(a.selected_text().as_deref(), Some("select"));

        // Reported presses release once across chrome, cancel, tab switch, and mode disable.
        let esc_count = |t: &Tab| {
            t.input_sink
                .as_ref()
                .unwrap()
                .iter()
                .filter(|&&b| b == 0x1b)
                .count()
        };
        for sgr in [false, true] {
            for cancel in [false, true] {
                for scrollbar in [false, true] {
                    let mut a = window();
                    write(
                        &mut a,
                        if sgr {
                            "\x1b[?1002h\x1b[?1006h"
                        } else {
                            "\x1b[?1002h"
                        },
                    );
                    a.tabs[0].input_sink = Some(Vec::new());
                    point_at_cell(&mut a, 2, 4);
                    a.press(1);
                    let l = layout::compute(&a);
                    let r = if scrollbar {
                        l.track.unwrap_or(l.thumb)
                    } else {
                        l.tabs.area
                    };
                    move_to(&mut a, r.x, r.y);
                    a.set_modifiers(shift());
                    if cancel {
                        a.cancel_press();
                    }
                    a.release();
                    assert_eq!((esc_count(&a.tabs[0]), a.mouse_press.is_none()), (2, true));
                }
            }
        }
        let mut a = window();
        write(&mut a, "\x1b[?1002h\x1b[?1006h");
        a.tabs[0].input_sink = Some(Vec::new());
        point_at_cell(&mut a, 0, 0);
        a.press(1);
        a.open_detached_tab();
        write(&mut a, "\x1b[?1002h\x1b[?1006h");
        a.tabs[1].input_sink = Some(Vec::new());
        point_at_cell(&mut a, 1, 1);
        a.release();
        assert!(a.tabs[1].input_sink.as_ref().unwrap().is_empty() && esc_count(&a.tabs[0]) == 2);
        a.select_tab(0);
        point_at_cell(&mut a, 0, 0);
        a.press(1);
        write(&mut a, "\x1b[?1002l");
        let before = a.tabs[0].input_sink.as_ref().unwrap().len();
        a.release();
        assert_eq!(a.tabs[0].input_sink.as_ref().unwrap().len(), before);
    }

    #[test]
    fn bell_cursor_blink_focus_and_tiny_window() {
        let mut a = tabs(2);
        a.select_tab(0);
        a.tabs[1].screen.feed(b"\x07");
        a.poll_shells();
        assert!(a.tabs[1].rang && !a.flash);
        a.select_tab(1);
        assert!(!a.tabs[1].rang);

        let mut a = window();
        a.take_effects();
        write(&mut a, "\x07");
        a.poll_shells();
        assert!(a.flash && a.take_effects().contains(&Effect::Bell));

        let mut a = window();
        a.focus_changed(true);
        assert!(a.cursor_on);
        a.blink();
        assert!(!a.cursor_on);
        a.blink();
        assert!(a.cursor_on);
        a.focus_changed(false);
        a.blink();
        assert!(a.cursor_on);

        let mut a = window();
        write(&mut a, "\x1b[?1004h");
        a.focus_changed(false);
        a.focus_changed(true);
        assert!(screen_of(&a).modes.focus_events);

        let mut a = window();
        a.resized(1, 1);
        write(&mut a, "hello\r\nworld\r\n");
        point_at_cell(&mut a, 0, 0);
        a.press(3);
        a.release();
        a.open_search();
        a.key(Key::Character, plain(), Some("h"));
        a.scroll_by(5);
        assert_eq!(layout::compute(&a).columns, 1);
    }

    #[test]
    fn a_notice_protects_pointer_aim_but_keeps_focused_keys_and_pastes() {
        let Some(env) = seeddesk_app_storage::test_support::isolated_test("terminal-notice") else {
            return;
        };
        ManualClock::install(&env, seeddesk_ui::clock::behaviour());
        let mut a = window();
        a.take_effects();
        a.open_search();
        a.report("Something went wrong");
        assert!(a.status.is_trouble() && a.status.text() == "Something went wrong");
        let moved = layout::compute(&a);
        assert!(!moved.inactive.is_empty());
        let search = moved.search.unwrap();
        click_rect(&mut a, search.device(search.bar.close));
        assert!(a.search.bar.is_open());
        a.pasted(PasteDestination::Search(a.search_opened), "pasted");
        assert_eq!(a.search.bar.field().text(), "pasted");
        assert!(!layout::compute(&a).inactive.is_empty());
        a.key(Key::Character, plain(), Some("a"));
        assert!(a.status.is_empty() && a.search.bar.field().text() == "pasteda");
    }

    #[test]
    fn alternate_screen_passes_ctrl_w_and_ctrl_t_through_while_shifted_commands_stay_active() {
        let mut a = tabs(2);
        a.tabs[0].capture_input();
        a.select_tab(0);
        let (ctrl_w, sym_w) = crate::commands::press(Key::Character, control(), Some("w"));
        let (ctrl_t, sym_t) = crate::commands::press(Key::Character, control(), Some("t"));
        let (ctrl_shift_w, sym_sw) =
            crate::commands::press(Key::Character, control_shift(), Some("W"));
        let (ctrl_shift_t, sym_st) =
            crate::commands::press(Key::Character, control_shift(), Some("T"));
        let (ctrl_shift_n, sym_sn) =
            crate::commands::press(Key::Character, control_shift(), Some("N"));

        // Normal screen: Ctrl+W and Ctrl+T are both bound in the command table.
        let normal = a.command_table();
        assert_eq!(normal.matching(&ctrl_w, sym_w).map(|e| e.action), Some(2));
        assert_eq!(normal.matching(&ctrl_t, sym_t).map(|e| e.action), Some(1));

        // Alternate screen: plain Ctrl+W/Ctrl+T pass through to the program, while
        // Ctrl+Shift+W/Ctrl+Shift+T remain active tab commands.
        write(&mut a, "\x1b[?1049h");
        let alt = a.command_table();
        assert_eq!(alt.matching(&ctrl_w, sym_w), None);
        assert_eq!(alt.matching(&ctrl_t, sym_t), None);
        assert_eq!(
            alt.matching(&ctrl_shift_w, sym_sw).map(|e| e.action),
            Some(2)
        );
        assert_eq!(
            alt.matching(&ctrl_shift_t, sym_st).map(|e| e.action),
            Some(1)
        );
        assert_eq!(
            alt.matching(&ctrl_shift_n, sym_sn).map(|e| e.action),
            Some(11)
        );

        a.key(Key::Character, control(), Some("w"));
        assert_eq!(a.tabs.len(), 2);
        assert_eq!(a.tabs[0].captured_input(), &[0x17]);

        // Leaving alternate screen restores plain Ctrl+W and Ctrl+T.
        write(&mut a, "\x1b[?1049l");
        let restored = a.command_table();
        assert_eq!(restored.matching(&ctrl_w, sym_w).map(|e| e.action), Some(2));
        assert_eq!(restored.matching(&ctrl_t, sym_t).map(|e| e.action), Some(1));
    }

    #[test]
    fn typing_resets_cursor_blink_and_unicode_preedit_paints_visibly() {
        let mut a = window();
        a.focus_changed(true);
        a.blink();
        assert!(!a.cursor_on);
        a.key(Key::Character, plain(), Some("x"));
        assert!(a.cursor_on);

        let mut before = vec![0u8; (a.width * a.height * 4) as usize];
        {
            let mut canvas = crate::paint::canvas(&mut before, a.width, a.height);
            crate::paint::frame(&mut canvas, &mut a);
        }

        assert!(a.set_unicode_preedit(Some("u2603".to_owned())));
        assert_eq!(
            a.take_damage(),
            seeddesk_app_drawing::frames::Damage::Everything
        );

        let mut after = vec![0u8; (a.width * a.height * 4) as usize];
        {
            let mut canvas = crate::paint::canvas(&mut after, a.width, a.height);
            crate::paint::frame(&mut canvas, &mut a);
        }
        assert_ne!(before, after, "unicode preedit must paint visibly");
    }

    #[test]
    fn synchronized_output_wait_and_new_window_effect() {
        let mut a = window();
        a.take_effects();
        assert!(a.run_table_command(11));
        assert!(a.take_effects().contains(&Effect::NewWindow));

        let t0 = std::time::Instant::now();
        write(&mut a, "\x1b[?2026hhello");
        a.output_changed = true;
        a.settle_sync(t0);
        assert!(a.holding_sync_output(t0));
        assert_eq!(a.sync_output_wait(t0), Some(super::SYNC_OUTPUT_TIMEOUT));

        let t_end = t0 + super::SYNC_OUTPUT_TIMEOUT;
        assert!(!a.holding_sync_output(t_end));
        assert_eq!(a.sync_output_wait(t_end), None);
    }

    #[test]
    fn right_and_middle_mouse_buttons_report_to_apps_and_shift_right_opens_context_menu() {
        let mut a = window();
        write(&mut a, "https://example.com/docs\x1b[?1002h\x1b[?1006h");
        a.tabs[0].capture_input();

        // Plain right-click drag in mouse tracking reports button 2 press, drag, release.
        point_at_cell(&mut a, 0, 2);
        assert!(a.right_press());
        assert!(a.menu.is_none());
        point_at_cell(&mut a, 0, 5);
        assert!(a.right_release());
        assert_eq!(
            a.tabs[0].captured_input(),
            b"\x1b[<2;3;1M\x1b[<34;6;1M\x1b[<2;6;1m"
        );

        // Middle click reports button 1 press and release.
        a.tabs[0].capture_input();
        point_at_cell(&mut a, 0, 1);
        assert!(a.middle_press());
        assert!(a.middle_release());
        assert_eq!(a.tabs[0].captured_input(), b"\x1b[<1;2;1M\x1b[<1;2;1m");

        // Shift+right-click bypasses mouse tracking and opens the grid context menu with link items.
        a.set_modifiers(shift());
        point_at_cell(&mut a, 0, 2);
        assert!(a.right_press());
        assert!(a.menu.is_some());
        let menu = layout::compute(&a).menu.expect("laid out context menu");
        assert!(menu.rows.iter().any(|row| {
            row.item()
                .is_some_and(|item| item.action == super::MenuAction::OpenLink)
        }));
        assert!(menu.rows.iter().any(|row| {
            row.item()
                .is_some_and(|item| item.action == super::MenuAction::CopyLink)
        }));
    }

    #[test]
    fn context_menu_grid_and_tab_actions_keyboard_navigation_and_inspection() {
        let mut a = tabs(3);
        write(&mut a, "visit https://seeddesk.example/path");
        point_at_cell(&mut a, 0, 8);
        assert!(a.right_press());
        assert!(a.menu.is_some());

        // Inspect over the open menu reports the menu and its item.
        let laid = layout::compute(&a).menu.expect("open menu");
        let copy_link_idx = laid
            .rows
            .iter()
            .position(|row| {
                row.item()
                    .is_some_and(|item| item.action == super::MenuAction::CopyLink)
            })
            .expect("Copy link address row");
        let item_rect = laid.device.rows[copy_link_idx];
        let payload = crate::inspect::payload(
            &a,
            f64::from(item_rect.centre_x()),
            f64::from(item_rect.centre_y()),
        )
        .expect("inspect hit");
        assert!(payload.nodes.iter().any(|n| n.role == "menu"));
        assert!(payload.nodes.iter().any(|n| n.role == "menu-item"));

        // Click Copy link address -> copies URL and closes menu.
        a.take_effects();
        click_rect(&mut a, item_rect);
        assert!(a.menu.is_none());
        assert_eq!(
            a.clipboard.as_deref(),
            Some("https://seeddesk.example/path")
        );
        assert!(a.take_effects().contains(&Effect::OfferClipboard));

        // Keyboard menu navigation: open_keyboard_menu -> Down -> Escape closes cleanly.
        assert!(a.open_keyboard_menu());
        let first = a.menu.as_ref().unwrap().highlighted;
        assert!(first.is_some());
        a.key(Key::Down, plain(), None);
        assert_ne!(a.menu.as_ref().unwrap().highlighted, first);
        a.key(Key::Escape, plain(), None);
        assert!(a.menu.is_none());

        // Tab context menu: Close other tabs closes idle sibling tabs cleanly; prompts if busy.
        let keep_id = a.tabs[1].id;
        let slot = layout::compute(&a).tabs.slots[1].area;
        move_to(&mut a, slot.centre_x(), slot.centre_y());
        assert!(a.right_press());
        let laid = layout::compute(&a).menu.expect("tab menu");
        let close_others = laid
            .rows
            .iter()
            .position(|row| {
                row.item()
                    .is_some_and(|item| item.action == super::MenuAction::CloseOtherTabs)
            })
            .expect("Close other tabs");
        // Mark tab 0 as running a program so Close other tabs asks before closing.
        running(&mut a, 0, "vim");
        click_rect(&mut a, laid.device.rows[close_others]);
        assert!(a.menu.is_none());
        assert_eq!(
            a.confirm.as_ref().map(|c| c.intent),
            Some(CloseIntent::OtherTabs(keep_id))
        );
        a.confirm_close();
        assert_eq!(ids(&a), vec![keep_id]);
    }

    #[test]
    fn drag_to_scroll_and_wheel_while_selecting_extend_selection_into_scrollback() {
        let mut a = window();
        fill_scrollback(&mut a, 120, "scrollback-line\r\n");
        let layout = layout::compute(&a);
        assert!(screen_of(&a).at_bottom());

        // Start selection drag near the middle of the visible grid.
        point_at_cell(&mut a, 5, 4);
        a.press(1);
        let initial_head = a.selection.unwrap().head;

        // Move pointer above the grid and step drag-to-scroll on a deterministic clock.
        let t0 = std::time::Instant::now();
        move_to(
            &mut a,
            layout.grid.x + 10,
            layout.grid.y - layout.cell.height * 2,
        );
        assert!(a.drag_scroll_wait(t0).is_some());
        assert!(!a.step_drag_scroll(t0), "first call arms the next deadline");
        let wait = a.drag_scroll_wait(t0).unwrap();
        assert!(a.step_drag_scroll(t0 + wait));
        assert!(
            !screen_of(&a).at_bottom(),
            "drag-to-scroll above grid must scroll into scrollback"
        );
        let scrolled_head = a.selection.unwrap().head;
        assert!(
            scrolled_head.line < initial_head.line,
            "selection head must follow the scrolled view upward"
        );

        // Wheel scroll while still dragging immediately extends selection further upward.
        assert!(a.scroll_by(WHEEL_ROWS));
        assert!(a.selection.unwrap().head.line < scrolled_head.line);
        a.release();
        assert_eq!(a.drag_scroll_wait(t0 + wait), None);
    }

    #[test]
    fn osc8_tooltip_osc7_cwd_osc133_shortcuts_and_partial_selection_damage() {
        // OSC 8 explicit link shows anti-spoofing target URI tooltip on Shift-hover
        // and integrates with the right-click context menu.
        let mut a = window();
        write(
            &mut a,
            "open \x1b]8;;https://real.example/path\x1b\\https://fake.example\x1b]8;;\x1b\\ now",
        );
        a.set_modifiers(shift());
        point_at_cell(&mut a, 0, 7);
        a.refresh_link();
        let link = a.link.as_ref().expect("explicit OSC 8 link under pointer");
        assert!(link.explicit);
        assert_eq!(link.address, "https://real.example/path");
        let tip = layout::compute(&a)
            .link_tooltip
            .expect("explicit link renders target URI tooltip");
        assert!(tip.lines.join("").contains("https://real.example/path"));

        // OSC 7 updates startup_directory and directory_source cleanly.
        write(&mut a, "\x1b]7;file://localhost/tmp\x07");
        assert_eq!(
            a.tabs[0].startup_directory().as_deref(),
            Some(std::path::Path::new("/tmp"))
        );
        let resolved = a.tabs[0].directory_source().unwrap().unwrap().resolve();
        assert_eq!(resolved.as_deref(), Some(std::path::Path::new("/tmp")));

        // OSC 133 Previous/Next prompt shortcuts work in normal screen and yield in alt screen.
        let mut a = window();
        for i in 0..40 {
            if i % 10 == 0 {
                write(&mut a, "\x1b]133;A\x07$ prompt\x1b]133;B\x07\r\n");
            } else {
                write(&mut a, "output line\r\n");
            }
        }
        let (prev_press, prev_sym) = crate::commands::press(Key::Up, control_shift(), None);
        assert_eq!(
            a.command_table()
                .matching(&prev_press, prev_sym)
                .map(|e| e.action),
            Some(35)
        );
        assert!(a.run_table_command(35));
        assert!(!screen_of(&a).at_bottom());
        write(&mut a, "\x1b[?1049h");
        assert_eq!(a.command_table().matching(&prev_press, prev_sym), None);

        // Selection drag repaints only the damaged rows (Damage::Area), pixel-identical to full paint.
        let mut a = window();
        write(
            &mut a,
            "alpha bravo charlie\r\ndelta echo foxtrot\r\ngolf hotel india\r\n",
        );
        let l = layout::compute(&a);
        let mut partial = vec![0u8; (a.width * a.height * 4) as usize];
        {
            let mut canvas = crate::paint::canvas(&mut partial, a.width, a.height);
            crate::paint::frame(&mut canvas, &mut a);
        }
        a.painted(true);
        assert_eq!(
            a.take_damage(),
            seeddesk_app_drawing::frames::Damage::Nothing
        );

        point_at_cell(&mut a, 0, 2);
        a.press(1);
        let _ = a.take_damage();
        {
            let mut canvas = crate::paint::canvas(&mut partial, a.width, a.height);
            crate::paint::frame(&mut canvas, &mut a);
        }
        a.painted(true);

        // Dragging one cell right produces partial Damage::Area strictly smaller than the whole grid.
        point_at_cell(&mut a, 0, 8);
        let damage = a.take_damage();
        let area = match damage {
            seeddesk_app_drawing::frames::Damage::Area(area) => area,
            other => panic!("expected partial Damage::Area during selection drag, got {other:?}"),
        };
        assert!(
            area.height < l.grid.height / 2,
            "single-row selection drag should only damage a small band, got {area:?} vs grid {:?}",
            l.grid
        );
        {
            let mut canvas = crate::paint::damaged_canvas(&mut partial, a.width, a.height, area);
            crate::paint::frame(&mut canvas, &mut a);
        }
        a.painted(false);

        let mut whole = vec![0u8; (a.width * a.height * 4) as usize];
        {
            let mut canvas = crate::paint::canvas(&mut whole, a.width, a.height);
            crate::paint::frame(&mut canvas, &mut a);
        }
        assert_eq!(
            partial, whole,
            "partial selection-drag frame must match whole repaint pixel-for-pixel"
        );
    }
}

#[cfg(test)]
#[path = "tab_lifecycle_tests.rs"]
mod tab_lifecycle_tests;
