//! Pure state machine for Notepad's window: receives keys, pointer events, and clock ticks, and
//! returns shell Effect values (clipboard, new windows, links) without touching Wayland so all
//! behaviour is directly unit-testable.

#[path = "snapshot.rs"]
pub(crate) mod snapshot;

#[path = "caret_commands.rs"]
mod caret_commands;
#[path = "closed_tabs.rs"]
mod closed_tabs;
#[path = "composition.rs"]
mod composition;
#[path = "context_menu.rs"]
pub(crate) mod context_menu;
#[path = "existing_controls.rs"]
mod existing_controls;
#[path = "go_to_line.rs"]
mod go_to_line;
#[path = "local_deletion.rs"]
mod local_deletion;
#[path = "search.rs"]
mod search;
#[path = "semantic_text.rs"]
mod semantic_text;
#[path = "spelling_review.rs"]
mod spelling_review;
#[path = "tab_commands.rs"]
mod tab_commands;
#[path = "text_tools.rs"]
mod text_tools;
#[path = "zoom.rs"]
mod zoom;

use seeddesk_app_drawing::widget_source;
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use seeddesk_app_drawing::geom::Rect;
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldKey, TextFieldModifiers};

use seeddesk_app_documents::document::{self, question, Leaving, Question, Recent, Unsaved};
use seeddesk_app_documents::rich_text;
use seeddesk_app_services::file_chooser::Purpose;
use seeddesk_app_services::file_question::{self, Answer};
use seeddesk_app_storage::watch::{AsyncWatcher, WatchStatus, Watched};
use seeddesk_app_widgets::find_bar::{self, Asked, FindBar, Offers, Toward};
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView};
use seeddesk_app_widgets::split_pane::{self, Kept, Orientation, SplitPane};
use seeddesk_app_widgets::status_line::{Status, Words};
use seeddesk_app_widgets::tooltip::Hover;
use seeddesk_app_window::shell::{PointerEventKind, BTN_LEFT};

use crate::dialog::{ActionAnswer, Ask, Confirm, Modal, NamePrompt, PendingAction};
use crate::diff::DiffRow;
use crate::document::{display_width, Cursor, Document, LineEnding, Motion};
use crate::field::FieldRequest;
use crate::highlight::Syntax;
use crate::inspect::WidgetSource;
use crate::persistence::{Command as StoreCommand, Outcome, Persistence};
use crate::store::{
    Backing, DiskSignature, Protected, Protection, Record, Recovery, RecoveryState, RecoveryText,
    Store, StoredLineEnding,
};
use crate::view::{self, Control, Layout};
use crate::wrap::{Row, Rows};

const AUTOSAVE_IDLE: Duration = Duration::from_millis(400);

/// How often the files behind the tabs that the shared watcher cannot follow —
/// every remote one, which changes where the kernel sees nothing — are looked
/// at again.
const DISK_POLL: Duration = Duration::from_millis(1000);

/// How often a file followed behind a link is checked for the link having been turned to another.
const LINK_POLL: Duration = Duration::from_secs(10);

/// How often a remote file is read whole although its size and times say nothing happened to it,
/// which not every server keeps true.
const REMOTE_FULL_READ: Duration = Duration::from_secs(30);

const STATUS_LIFETIME: Duration = Duration::from_secs(8);

const DOUBLE_CLICK_MILLISECONDS: u32 = 400;

const DOUBLE_CLICK_RADIUS: f64 = 5.0;

const WHEEL_LINES: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    OfferClipboard(String),
    /// Delete only after the clipboard accepted this exact selection.
    CutClipboard {
        text: String,
        cut: PendingCut,
    },
    RequestPaste(PasteDestination),
    OpenWindow,
    OpenLink(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasteDestination {
    Document(String),
    /// One box of the search bar, as it was opened.
    FindBar(u64, find_bar::Entry),
    NamePrompt(u64),
    Spelling((u64, u64)),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingCut {
    tab: String,
    revision: crate::document::Version,
    selections: Vec<Range<usize>>,
}

#[derive(Clone)]
struct TextDropOrigin {
    id: String,
    version: crate::document::Version,
    selection_revision: u64,
    cursors: Vec<Cursor>,
}

/// A web address under the pointer, which a **Ctrl**+click opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub address: String,
    /// Where it is written in the characters of the tab in front, when they
    /// are what the window shows. A link on a rendered page is drawn as one
    /// already, and needs no place of its own.
    pub written: Option<Range<usize>>,
    /// The complete rendered label, before the destination is considered.
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Pointed {
    Web(Link),
    /// A link to somewhere other than a web page — a file beside the
    /// document, a mail address — which Notepad does not open.
    Elsewhere,
}

/// What a press on a rendered page went down on and letting go there carries out.
#[derive(Clone, Debug)]
enum PagePress {
    Link(Pointed),
    /// The box of the task written here.
    Task(usize),
}

/// Only http/https URLs naming a host as a single word are opened; any other scheme names a local
/// program and an untrusted document must never choose which program a click launches.
fn parsed_web_address(target: &str) -> Option<url::Url> {
    // Browsers normalize backslashes in special URLs, and strip some control
    // characters. Refuse those ambiguous forms instead of displaying one
    // authority and letting the browser interpret another.
    if target
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    let parsed = url::Url::parse(target).ok()?;
    (matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()).then_some(parsed)
}

fn is_web_address(target: &str) -> bool {
    parsed_web_address(target).is_some()
}

fn address_label(label: &str) -> Option<url::Url> {
    let label = label.trim();
    if label.contains("://") {
        return parsed_web_address(label);
    }
    let address = format!("https://{label}");
    let parsed = parsed_web_address(&address)?;
    // Ordinary descriptive words such as “documentation” are not a claim
    // to be a web address. Dotted names, IP literals and ports are.
    (parsed
        .host_str()
        .is_some_and(|host| host.contains('.') || host.contains(':'))
        || parsed.port().is_some())
    .then_some(parsed)
}

fn deceptive_link(link: &Link) -> Option<(url::Url, bool)> {
    let destination = parsed_web_address(&link.address)?;
    let authority = link
        .address
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    let login = authority.contains('@');
    let misleading = link
        .label
        .as_deref()
        .and_then(address_label)
        .is_some_and(|label| label != destination);
    Some((destination, login || misleading))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Open,
    Reload,
    Save,
    SaveAs,
    Print,
    Rename,
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
    NewWindow,
    Undo,
    Redo,
    Copy,
    Cut,
    Paste,
    SelectAll,
    Find,
    FindNext,
    FindPrevious,
    ToggleWrap,
    RenderMarkdown,
    /// Open the list of what the text in front can be coloured as.
    ChooseSyntax,
    ReplaceInFile,
    ReplaceInSelection,
    IndentLines,
    UnindentLines,
    /// Sort the selected lines and keep one of each.
    SortLines,
    CountWordsInFile,
    CountWordsInSelection,
    CancelTextOperation,
    CheckSpellingFile,
    CheckSpellingSelection,
    ClearRecentFiles,
    DeleteLocalNote,
    CancelLocalNoteDeletion,
    ShowDifferences,
    CompareWithLeft,
    CompareWithRight,
    CancelComparison,
    FocusReference,
    FocusDraft,
    PreviousDiffPart,
    NextDiffPart,
    /// Step to the change after the caret's in a comparison of texts.
    NextDifference,
    /// Step to the change before the caret's in a comparison of texts.
    PreviousDifference,
    /// Show unchanged lines a captured comparison left out around the
    /// change the caret is in.
    ShowMoreLines,
    /// Show every unchanged line of the file the caret is in.
    ShowWholeFile,
    /// Open the version of the file the caret is in as a tab of its own.
    OpenVersion,
    SideBySide,
    Wipe,
    Blend,
    Difference,
    PreviousRegion,
    NextRegion,
    PictureBackground,
    FitPicture,
    ActualPixels,
    GoToLine,
    ReopenClosedTab,
    CloseOtherTabs,
    CloseTabsToRight,
    /// Copy the whole path of the tab's file.
    CopyPath,
    /// Select the word at the caret, or one more place the selection stands.
    SelectNextOccurrence,
    AddCaretAbove,
    AddCaretBelow,
    DuplicateLines,
    DeleteLines,
    ToggleLineComment,
    MoveLinesUp,
    MoveLinesDown,
    ZoomIn,
    ZoomOut,
    ResetZoom,
}

impl Command {
    pub fn picture_only(self) -> bool {
        matches!(
            self,
            Command::SideBySide
                | Command::Wipe
                | Command::Blend
                | Command::Difference
                | Command::PreviousRegion
                | Command::NextRegion
                | Command::PictureBackground
                | Command::FitPicture
                | Command::ActualPixels
        )
    }

    pub const TOOLBAR: &'static [Self] = &[
        Self::Open,
        Self::Save,
        Self::SaveAs,
        Self::Print,
        Self::Rename,
        Self::Find,
        Self::ToggleWrap,
    ];

    pub const fn is_toggle(self) -> bool {
        matches!(
            self,
            Self::ToggleWrap
                | Self::RenderMarkdown
                | Self::SideBySide
                | Self::Wipe
                | Self::Blend
                | Self::Difference
        )
    }

    /// Whether the toolbar draws this toggle as a checkbox with its label.
    pub const fn is_checkbox(self) -> bool {
        matches!(self, Self::RenderMarkdown)
    }

    pub const fn allowed_in_viewer(self) -> bool {
        !matches!(
            self,
            Self::NewTab
                | Self::NewWindow
                | Self::Open
                | Self::Save
                | Self::SaveAs
                | Self::Rename
                | Self::DeleteLocalNote
                | Self::ClearRecentFiles
                | Self::Cut
                | Self::Paste
                | Self::Undo
                | Self::Redo
                | Self::ReplaceInFile
                | Self::ReplaceInSelection
                | Self::IndentLines
                | Self::UnindentLines
                | Self::SortLines
                | Self::CheckSpellingFile
                | Self::CheckSpellingSelection
                | Self::ReopenClosedTab
                | Self::SelectNextOccurrence
                | Self::AddCaretAbove
                | Self::AddCaretBelow
        ) && !self.edits_lines()
    }

    /// Whether this changes the lines the carets are on.
    pub const fn edits_lines(self) -> bool {
        matches!(
            self,
            Self::DuplicateLines
                | Self::DeleteLines
                | Self::ToggleLineComment
                | Self::MoveLinesUp
                | Self::MoveLinesDown
        )
    }

    pub fn label(self) -> &'static str {
        crate::messages::text(match self {
            Self::PreviousDiffPart => "Previous part",
            Self::NextDiffPart => "Next part",
            Self::ShowMoreLines => "Show more lines",
            Self::ShowWholeFile => "Show the whole file",
            Self::OpenVersion => "Open this version",
            Self::SideBySide => "Side by side",
            Self::Wipe => "Wipe",
            Self::Blend => "Blend",
            Self::Difference => "Difference",
            Self::PreviousRegion | Self::PreviousDifference => "Previous change",
            Self::NextRegion | Self::NextDifference => "Next change",
            Self::PictureBackground => "Change background",
            Self::FitPicture => "Fit image",
            Self::ActualPixels => "Actual pixels",

            Self::CheckSpellingFile => "Check English spelling in this file",
            Self::CheckSpellingSelection => "Check English spelling in the selection",
            Self::ClearRecentFiles => "Clear recent files",
            Self::DeleteLocalNote => "Delete saved Notepad file…",
            Self::CancelLocalNoteDeletion => "Cancel note deletion",
            Self::ShowDifferences => "Show differences",
            Self::CompareWithLeft => "Compare with left side",
            Self::CompareWithRight => "Compare with right side",
            Self::CancelComparison => "Cancel comparison read",
            Self::FocusReference => "Focus reference pane",
            Self::FocusDraft => "Focus draft pane",
            Self::Help => "Help",
            Self::Open => "Open…",
            Self::Reload => "Reload from disk",
            Self::Save => "Save",
            Self::SaveAs => "Save as…",
            Self::Print => "Print…",
            Self::Rename => "Rename…",
            Self::Find => "Find…",
            Self::FindNext => "Find next",
            Self::FindPrevious => "Find previous",
            Self::ToggleWrap => "Wrap lines",
            Self::RenderMarkdown => "Render Markdown",
            Self::ChooseSyntax => "Choose syntax…",
            Self::ReplaceInFile => "Replace in this file…",
            Self::ReplaceInSelection => "Replace in selection…",
            Self::IndentLines => "Indent lines",
            Self::UnindentLines => "Unindent lines",
            Self::SortLines => "Sort selected lines, one of each",
            Self::CountWordsInFile => "Count words in this file",
            Self::CountWordsInSelection => "Count words in selection",
            Self::CancelTextOperation => "Cancel text command",
            Self::NewTab => "New tab",
            Self::CloseTab => "Close tab",
            Self::NextTab => "Next tab",
            Self::PreviousTab => "Previous tab",
            Self::NewWindow => "New window",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::Copy => "Copy",
            Self::Cut => "Cut",
            Self::Paste => "Paste",
            Self::SelectAll => "Select all",
            Self::GoToLine => "Go to line…",
            Self::ReopenClosedTab => "Reopen closed tab",
            Self::CloseOtherTabs => "Close other tabs",
            Self::CloseTabsToRight => "Close tabs to the right",
            Self::CopyPath => "Copy path",
            Self::SelectNextOccurrence => "Select next occurrence",
            Self::AddCaretAbove => "Add caret above",
            Self::AddCaretBelow => "Add caret below",
            Self::DuplicateLines => "Duplicate lines",
            Self::DeleteLines => "Delete lines",
            Self::ToggleLineComment => "Toggle line comment",
            Self::MoveLinesUp => "Move lines up",
            Self::MoveLinesDown => "Move lines down",
            Self::ZoomIn => "Zoom in",
            Self::ZoomOut => "Zoom out",
            Self::ResetZoom => "Reset zoom",
        })
    }
}

/// Shared window key vocabulary: keys that type characters arrive as text/letter instead, so a
/// KeyPress never names Key::Character.
pub use seeddesk_app_widgets::keys::Key;

pub use seeddesk_app_widgets::keys::KeyPress;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiskKind {
    Changed,
    Gone,
    Unreadable { since: String, temporary: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskChange {
    pub kind: DiskKind,
    pub message: crate::messages::Notice,
    pub reloadable: bool,
    pub signature: Option<DiskSignature>,
}

/// The files behind the tabs, as the shared watcher follows them. Asking
/// to follow a file and hearing back never touch storage on the window: the
/// watcher's own worker classifies and arms each one.
struct DiskWatch {
    watcher: AsyncWatcher,
    /// Every tab's file asked to be followed, by the path the tab has it under.
    /// A file the watcher does not follow yet, or cannot, is looked at on the
    /// timer instead.
    followed: HashMap<PathBuf, Followed>,
    generation: u64,
}

struct Followed {
    watched: Watched,
    /// The request's generation.
    generation: u64,
    link: Option<FollowedLink>,
}

/// A path through links whose own file is on this machine: that file is followed, and now and
/// then the links are looked at, which may have been turned to another.
struct FollowedLink {
    target: PathBuf,
    next_check: Instant,
}

impl DiskWatch {
    fn new(watcher: AsyncWatcher) -> Self {
        Self {
            watcher,
            followed: HashMap::new(),
            generation: 0,
        }
    }

    fn path_of(&self, watched: Watched) -> Option<PathBuf> {
        self.followed
            .iter()
            .find(|(_, followed)| followed.watched == watched)
            .map(|(path, _)| path.clone())
    }

    /// Whether changes to the file a tab has at `path` are heard of by themselves.
    fn follows(&self, path: &Path) -> bool {
        self.followed
            .get(path)
            .is_some_and(|followed| self.watcher.follows(followed.watched))
    }

    fn follow(&mut self, path: PathBuf, link: Option<FollowedLink>) {
        self.generation = self.generation.wrapping_add(1);
        let followed = Followed {
            watched: self.watcher.file(
                self.generation,
                link.as_ref().map_or(&path, |link| &link.target),
            ),
            generation: self.generation,
            link,
        };
        if let Some(before) = self.followed.insert(path, followed) {
            self.watcher.forget(before.watched);
        }
    }

    /// Take in where a worker found `path` to lead: the file on this machine behind its links, or
    /// nothing for a path that is its own file or leads to a server.
    fn leads_to(&mut self, path: &Path, target: Option<PathBuf>, now: Instant) {
        let Some(followed) = self.followed.get_mut(path) else {
            return;
        };
        let next_check = now + LINK_POLL;
        match (&mut followed.link, target) {
            (None, None) => {}
            (Some(link), Some(target)) if link.target == target => link.next_check = next_check,
            (_, target) => self.follow(
                path.to_owned(),
                target.map(|target| FollowedLink { target, next_check }),
            ),
        }
    }
}

enum Probe {
    /// A file on a server, read whole by the remote worker.
    Remote,
    Local(crate::disk::Outcome),
    /// A file on this machine that the path reaches through links.
    Linked {
        target: PathBuf,
        outcome: crate::disk::Outcome,
    },
}

/// The byte ranges of a row's left line that went out and of its right line that came in.
type ChangedParts = (Vec<Range<usize>>, Vec<Range<usize>>);

/// How many rows' differing words are kept at once: far more than any window shows.
const KEPT_PARTS: usize = 1024;

/// In a Comparison, tab.document becomes the editable right side (disk) while left holds the
/// pre-comparison document with its undo history intact so declining restores it unchanged.
pub struct Comparison {
    reference_focus: bool,
    pub left: Document,
    pub(crate) editor_cache: std::cell::RefCell<crate::editor::Cache>,
    /// What each line of the left side starts inside, for its colours.
    pub(crate) carries: std::cell::RefCell<crate::highlight::Carries>,
    /// What the file on disk looked like when the right side was read from
    /// it, which is what a later change on disk is noticed against.
    pub right_disk: DiskSignature,
    /// The rows the two sides are drawn on, measured for the right side's
    /// revision and the left side's.
    rows: Vec<DiffRow>,
    /// The runs of changed rows among them, which the change keys step through.
    changes: Vec<Range<usize>>,
    /// The change a step last showed, which the caret stands for while it stays there: a change
    /// with no line on the caret's side leaves it on a line outside the change.
    stepped: Option<SteppedChange>,
    measured: Option<(u64, u64)>,
    /// The words that differ on the changed rows shown since the rows were measured, which both
    /// sides of a row are marked from.
    parts: std::cell::RefCell<HashMap<usize, std::rc::Rc<ChangedParts>>>,
    #[cfg(test)]
    pub(crate) parts_found: std::cell::Cell<usize>,
    /// The left side's widest line, which never changes while it stands.
    left_longest: usize,
    pub(crate) numbers: Option<snapshot::Numbers>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SteppedChange {
    index: usize,
    /// Where the step put the caret, and on which side.
    caret: usize,
    reference: bool,
    /// The row the window was scrolled to.
    scroll: usize,
}

impl Comparison {
    fn new(left: Document, right_disk: DiskSignature) -> Self {
        let left_longest = left.longest_width();
        Self {
            left,
            reference_focus: false,
            editor_cache: Default::default(),
            carries: Default::default(),
            right_disk,
            rows: Vec::new(),
            changes: Vec::new(),
            stepped: None,
            measured: None,
            parts: Default::default(),
            #[cfg(test)]
            parts_found: Default::default(),
            left_longest,
            numbers: None,
        }
    }

    fn measure(&mut self, right: &Document) -> bool {
        let key = (self.left.revision(), right.revision());
        if self.measured == Some(key) {
            return false;
        }
        let left_lines: Vec<&str> = (0..self.left.line_count())
            .map(|index| self.left.line(index))
            .collect();
        let right_lines: Vec<&str> = (0..right.line_count())
            .map(|index| right.line(index))
            .collect();
        let rows = crate::diff::align(&left_lines, &right_lines);
        self.take_rows(rows, key);
        true
    }

    fn take_rows(&mut self, rows: Vec<DiffRow>, key: (u64, u64)) {
        self.changes = crate::diff::changes(&rows);
        self.rows = rows;
        self.stepped = None;
        self.measured = Some(key);
        self.parts.get_mut().clear();
    }

    pub fn rows(&self) -> &[DiffRow] {
        &self.rows
    }

    /// What differs between the two lines standing on one row, found once for as long as the rows
    /// stay as they are. Nothing when only one side has a line there.
    pub fn changed_parts(&self, row: usize, right: &Document) -> Option<std::rc::Rc<ChangedParts>> {
        let diff = self.rows.get(row)?;
        let (left, right_line) = (diff.left?, diff.right?);
        let current = self.measured == Some((self.left.revision(), right.revision()));
        if let Some(parts) = self.parts.borrow().get(&row).filter(|_| current) {
            return Some(parts.clone());
        }
        #[cfg(test)]
        self.parts_found.set(self.parts_found.get() + 1);
        let parts = std::rc::Rc::new(crate::diff::changed_parts(
            self.left.line(left),
            right.line(right_line),
        ));
        if current {
            let mut kept = self.parts.borrow_mut();
            if kept.len() >= KEPT_PARTS {
                kept.clear();
            }
            kept.insert(row, parts.clone());
        }
        Some(parts)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentState {
    Ready,
    Loading,
    Unreadable(crate::messages::Notice),
    Damaged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ComparisonKey {
    left_revision: u64,
    right_revision: u64,
    left_modified: bool,
    right_modified: bool,
    left_ending: StoredLineEnding,
    right_ending: StoredLineEnding,
    record: Record,
    right_disk: DiskSignature,
}

fn recovery_text(document: &Document) -> RecoveryText {
    RecoveryText {
        text: document.text().to_owned(),
        ending: document.line_ending().into(),
        encoding: document.encoding(),
        modified: document.is_modified(),
    }
}
/// What a snapshot's JSON holds beside its texts: the format's prefix, its
/// version stamp and the indentation of its fields.
const SNAPSHOT_FRAME_BYTES: u64 = 4096;

/// Lower bound on text's JSON-encoded string length in one pass without encoding: serde_json
/// encodes control bytes as 6 bytes (\u0000), except \b/\t/\n/\f/\r/"/\ which take 2, and all
/// other bytes as 1.
pub(crate) fn json_string_len(text: &str) -> u64 {
    2 + text
        .bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | 0x08 | b'\t' | b'\n' | 0x0c | b'\r' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum::<u64>()
}

pub(crate) fn encoded_len(saved: &Recovery) -> u64 {
    let texts = match &saved.view {
        RecoveryState::Ordinary { document } => json_string_len(&document.text),
        RecoveryState::Comparing { left, right, .. } => {
            json_string_len(&left.text).saturating_add(json_string_len(&right.text))
        }
    };
    let record = serde_json::to_vec_pretty(&saved.record).map_or(0, |record| record.len());
    texts
        .saturating_add(record as u64)
        .saturating_add(SNAPSHOT_FRAME_BYTES)
}

fn recovered_document(saved: &RecoveryText) -> Document {
    let mut document = Document::new(&saved.text, saved.ending.into());
    document.set_encoding(saved.encoding);
    if saved.modified {
        document.mark_unsaved();
    }
    document
}

/// An unfinished protection attempt, retained until every phase succeeds.
pub struct ProtectionFailure {
    failures: u32,
    next_retry: Instant,
    since: Instant,
    reason: crate::messages::Notice,
    /// Whether the text reached the store and only bookkeeping did not.
    text_safe: bool,
}

fn retry_cadence() -> seeddesk_app_services::refresh::Cadence {
    seeddesk_app_services::refresh::Cadence::every(Duration::from_secs(30))
        .retrying(Duration::from_secs(1), Duration::from_secs(30))
}

/// What a tab's text was last known to be saved as, and by which save:
/// ticket 0 for what the tab was opened as.
#[derive(Clone, Debug)]
struct Binding {
    ticket: u64,
    backing: Backing,
    disk: Option<DiskSignature>,
}

/// A save that wrote nothing, after its tab was put back.
#[derive(Clone, Debug)]
struct FailedSave {
    destination: PathBuf,
    /// The save whose binding the tab holds again.
    restored: u64,
}

pub struct Tab {
    pub record: Record,
    pub snapshot: Option<String>,
    pub(crate) diff_pages: Option<snapshot::Pages>,
    pub pictures: Option<Box<crate::pictures::View>>,
    pub content_state: ContentState,
    pub recovery_notice: Option<crate::messages::Notice>,
    pub save_failure: Option<crate::messages::Notice>,
    pub protection_failure: Option<ProtectionFailure>,
    recorded: bool,
    save_ticket: u64,
    last_save_receipt: Option<(PathBuf, u64, DiskSignature)>,
    /// A name the person chose in File Explorer because nothing stood there,
    /// which no save of this tab has created yet. Saves to it, Retry
    /// included, only create it: whatever appeared there meanwhile stays.
    chosen_free: Option<PathBuf>,
    /// Last free path created by this tab plus the newest save ticket captured before creation
    /// finished; saves held for protection or queued behind that create replace that file instead
    /// of failing create_new.
    created_free: Option<(PathBuf, u64)>,
    /// While a save that moved this tab is unanswered, what the tab was bound
    /// to before it: a failed save puts the tab back, so a Save as that wrote
    /// nothing leaves the tab on the file that still holds its text.
    bound_before_save: Option<Binding>,
    /// The save that failed last and the binding it put the tab back to.
    /// Its Retry tries the same destination again; Save saves the tab's own.
    failed_save: Option<FailedSave>,
    comparison_request: u64,
    /// The versions the person agreed to lose to the Reload under way.
    reload_consent: Option<ShownVersions>,
    authoring_request: u64,
    pub document: Document,
    pub(crate) editor_cache: std::cell::RefCell<crate::editor::Cache>,
    /// What each line of the document starts inside, for its colours.
    pub(crate) carries: std::cell::RefCell<crate::highlight::Carries>,
    /// What the person chose to read the text as, in place of what its name and first lines say.
    pub syntax_override: Option<Syntax>,
    pub disk_change: Option<DiskChange>,
    pub comparison: Option<Comparison>,
    pub render_markdown: bool,
    /// The rendered page, measured for one revision, width and text size.
    markdown: Option<(MarkdownKey, crate::markdown::Page)>,
    /// How far down the rendered page is scrolled, in pixels, and its thumb
    /// while the pointer holds it.
    pub markdown_scroll: ScrollView,
    /// The line of the characters the rendered page is to be scrolled to as
    /// soon as it has been measured, which is the line that was at the top
    /// when the rendering was turned on.
    page_line: Option<usize>,
    /// What is selected on the rendered page, as its fixed end and its
    /// moving end in the page's own text. A search on the page selects the
    /// match it shows, so this is also where the next one is counted from.
    pub page_selection: Option<(usize, usize)>,
    /// Tracks which revision/comparison is safely in the store to skip redundant writes; legacy
    /// content stores the left side of a comparison while stored_snapshot tracks both documents and
    /// metadata.
    stored_revision: Option<(bool, u64)>,
    stored_comparison: Option<ComparisonKey>,
    stored_snapshot: Option<((bool, u64), Option<ComparisonKey>)>,
    recovery_authoritative: bool,
    last_edit: Option<Instant>,
    /// The protection on its way to the store, and the newest one waiting
    /// behind it with whatever waits for that.
    protecting: Option<u64>,
    protect_next: Option<(bool, Option<Record>, AfterProtect)>,
    /// Closing waits for this tab's protection; a failure asks instead.
    close_waits_protection: bool,
    /// A change of view waiting for the store to have its snapshot.
    transition: Option<u64>,
    pub(crate) longest: usize,
    longest_version: Option<crate::document::Version>,
    rows: Rows,
    scroll_row: usize,
    scroll_column: usize,
}

fn tab_notice(record: &Record) -> Option<crate::messages::Notice> {
    record.modified.then(|| {
        crate::messages::notice(
            "The unsaved edits in this tab are gone: its recovery text is missing.",
            &[],
        )
    })
}

fn fill_missing_tab(tab: &mut Tab, document: Document, signature: DiskSignature) {
    if tab
        .record
        .disk
        .is_some_and(|known| known.hash != signature.hash)
    {
        tab.content_state = ContentState::Unreadable(crate::messages::notice("The recovery text is missing and the original file changed. Its stored version cannot be restored.", &[]));
        return;
    }
    tab.document = document;
    tab.record
        .sync_document(&tab.document, Some(signature), false);
    tab.content_state = ContentState::Ready;
    tab.measure();
}

/// The versions of both texts a tab shows: its own and a comparison's left side.
pub type ShownVersions = (crate::document::Version, Option<crate::document::Version>);

type MarkdownKey = (u64, i32, i32, i32, crate::content_colours::PageColours);

/// A view scrolled `pixels` down, which the window keeps within the page the
/// next time it is laid out.
fn scrolled_to(pixels: i32) -> ScrollView {
    ScrollView::at(usize::try_from(pixels).unwrap_or(0))
}

/// How far `rows` rows scroll in a window `viewport` rows tall: until the
/// last row stands at the top, so the end of a file can be read in the middle
/// of the window rather than only at its foot.
#[must_use]
fn text_rows(rows: usize, viewport: usize) -> Extent {
    let viewport = viewport.max(1);
    Extent::new(rows.saturating_sub(1) + viewport, viewport)
}

/// How far lines as wide as `longest` scroll across a window `viewport`
/// columns wide: far enough for the caret after the end of the widest, and
/// not at all while lines are broken to fit.
#[must_use]
fn text_columns(longest: usize, viewport: usize, wrapping: bool) -> Extent {
    let viewport = viewport.max(1);
    if wrapping {
        Extent::new(0, viewport)
    } else {
        Extent::new(longest + 1, viewport)
    }
}

/// Scrollbar extent for content rows/columns in viewport: dragging the thumb reaches the content
/// edge, whereas keys/carets scroll past it up to text_rows and text_columns.
#[must_use]
pub fn text_bar(content: usize, viewport: usize) -> Extent {
    Extent::new(content.max(1), viewport.max(1))
}

impl Tab {
    /// Where the failed save the tab was put back from was to write, when
    /// that is not the tab's own file.
    pub(crate) fn failed_save_destination(&self) -> Option<&Path> {
        let failed = self.failed_save.as_ref()?;
        (!matches!(&self.record.backing, Backing::File { path } if *path == failed.destination))
            .then_some(failed.destination.as_path())
    }

    fn new(record: Record, mut document: Document) -> Self {
        document.set_encoding(record.encoding);
        let revision = document.revision();
        let mut tab = Self {
            record,
            snapshot: None,
            diff_pages: None,
            pictures: None,
            content_state: ContentState::Ready,
            recovery_notice: None,
            save_failure: None,
            protection_failure: None,
            recorded: true,
            save_ticket: 0,
            last_save_receipt: None,
            chosen_free: None,
            created_free: None,
            bound_before_save: None,
            failed_save: None,
            comparison_request: 0,
            reload_consent: None,
            authoring_request: 0,
            document,
            editor_cache: Default::default(),
            carries: Default::default(),
            syntax_override: None,
            disk_change: None,
            comparison: None,
            render_markdown: false,
            markdown: None,
            markdown_scroll: ScrollView::new(),
            page_line: None,
            page_selection: None,
            stored_revision: Some((false, revision)),
            stored_comparison: None,
            stored_snapshot: None,
            recovery_authoritative: false,
            last_edit: None,
            protecting: None,
            protect_next: None,
            close_waits_protection: false,
            transition: None,
            longest: 0,
            longest_version: None,
            rows: Rows::new(),
            scroll_row: 0,
            scroll_column: 0,
        };
        // A file that arrives with one very long line needs its scrollbar
        // from the moment it is shown, not from the first keystroke.
        tab.measure();
        tab
    }

    /// What the text is read as: what the person chose, or else what it seems to be.
    pub fn syntax(&self) -> Syntax {
        self.syntax_override
            .unwrap_or_else(|| self.detected_syntax())
    }

    pub fn detected_syntax(&self) -> Syntax {
        Syntax::of_document(&self.record.name(), &self.document)
    }

    /// Whether this tab is showing its Markdown rendered right now. A
    /// comparison always shows the characters, because that is what it
    /// compares.
    pub fn rendering(&self) -> bool {
        self.render_markdown && self.syntax() == Syntax::Markdown && self.comparison.is_none()
    }

    pub fn page(&self) -> Option<&crate::markdown::Page> {
        self.markdown.as_ref().map(|(_, page)| page)
    }

    /// Whether the page was laid out from the text as it is now.
    fn page_is_current(&self) -> bool {
        self.markdown
            .as_ref()
            .is_some_and(|((revision, ..), _)| *revision == self.document.revision())
    }

    pub fn page_selected(&self) -> Option<Range<usize>> {
        let (anchor, caret) = self.page_selection?;
        let length = self.page()?.text.len();
        let range = anchor.min(caret).min(length)..anchor.max(caret).min(length);
        (!range.is_empty()).then_some(range)
    }

    pub fn page_selected_text(&self) -> Option<&str> {
        let range = self.page_selected()?;
        self.page()?.text.get(range)
    }

    /// The document the store keeps for this tab: its own text, which is the
    /// left side while a comparison is open.
    fn draft(&self) -> (bool, &Document) {
        self.comparison
            .as_ref()
            .map_or((false, &self.document), |comparison| {
                (true, &comparison.left)
            })
    }

    fn shown_versions(&self) -> ShownVersions {
        (
            self.document.version(),
            self.comparison.as_ref().map(|view| view.left.version()),
        )
    }

    /// The edited texts a Reload as `read` replaces: the left side of a
    /// comparison, then the text beside it or the tab's only one.
    fn reload_replaces<'a>(&'a self, read: &'a Document) -> impl Iterator<Item = &'a Document> {
        self.comparison
            .as_ref()
            .map(|view| &view.left)
            .into_iter()
            .chain([&self.document])
            .filter(|document| document.is_modified() && !document.same_file(read))
    }

    fn comparison_key(&self) -> Option<ComparisonKey> {
        self.comparison.as_ref().map(|comparison| ComparisonKey {
            left_revision: comparison.left.revision(),
            right_revision: self.document.revision(),
            left_modified: comparison.left.is_modified(),
            right_modified: self.document.is_modified(),
            left_ending: comparison.left.line_ending().into(),
            right_ending: self.document.line_ending().into(),
            record: self.record.clone(),
            right_disk: comparison.right_disk,
        })
    }

    fn recovery(&self) -> Recovery {
        Recovery {
            record: self.record.clone(),
            view: self.comparison.as_ref().map_or_else(
                || RecoveryState::Ordinary {
                    document: recovery_text(&self.document),
                },
                |comparison| RecoveryState::Comparing {
                    left: recovery_text(&comparison.left),
                    right: recovery_text(&self.document),
                    right_disk: comparison.right_disk,
                },
            ),
        }
    }

    /// What this tab says beneath its name, in its tooltip and on the status
    /// line: the description captured text arrived with, such as the path of
    /// the file a followed link read it from, or else its record's own.
    pub fn subtitle(&self) -> String {
        self.snapshot
            .clone()
            .unwrap_or_else(|| self.record.subtitle())
    }

    /// Whether this tab is holding something the user could still lose.
    pub fn needs_attention(&self) -> bool {
        if self.snapshot.is_some() {
            return false;
        }
        if self.comparison.is_some() {
            // Your own version stands beside the file, and nothing has
            // decided between them yet.
            return true;
        }
        match self.record.backing {
            Backing::File { .. } => self.document.is_modified(),
            // A local file's text is stored as it is typed, so the mark means
            // the other thing that can be lost: it has never been saved by
            // hand, and closing the tab would take it away.
            Backing::Local { .. } => {
                !self.record.backing.survives_close() && !self.document.text().trim().is_empty()
            }
        }
    }

    pub fn close_needs_asking(&self) -> bool {
        self.needs_attention()
    }

    /// Whether the left side of a comparison has the keyboard.
    fn reference_focus(&self) -> bool {
        self.comparison
            .as_ref()
            .is_some_and(|view| view.reference_focus)
    }

    /// The characters a search looks through: the tab's own, or the left side's of a comparison
    /// while that side has the keyboard.
    fn searched(&self) -> &Document {
        self.comparison
            .as_ref()
            .filter(|view| view.reference_focus)
            .map_or(&self.document, |view| &view.left)
    }

    /// The widest line, in display columns, kept for the scrollbar. While a
    /// comparison is open both sides scroll together, so it is the widest of
    /// either.
    pub fn longest_line(&self) -> usize {
        self.comparison.as_ref().map_or(self.longest, |comparison| {
            self.longest.max(comparison.left_longest)
        })
    }

    /// Break this tab's lines at `width` display columns, or draw them whole
    /// when `width` is nothing. While a comparison is open the lines stand on
    /// the rows the comparison put them on instead.
    fn fit(&mut self, width: Option<usize>) {
        if let Some(comparison) = self.comparison.as_mut() {
            if comparison.measure(&self.document) || !self.rows.aligning() {
                let lines: Vec<Option<usize>> =
                    comparison.rows().iter().map(|row| row.right).collect();
                self.rows.align(&self.document, &lines);
            }
            return;
        }
        self.rows.measure(&self.document, width);
    }

    pub fn row_count(&self) -> usize {
        self.rows.count(&self.document)
    }

    pub fn row(&self, index: usize) -> Row {
        self.rows.row(&self.document, index)
    }

    pub fn row_of(&self, offset: usize) -> usize {
        let position = self.document.position_of(offset);
        self.rows
            .row_at_byte(&self.document, position.line, position.byte)
    }

    pub fn row_bytes(&self, row: Row) -> Range<usize> {
        self.rows.source_span(&self.document, row)
    }

    pub fn row_column(&self, row: Row, byte: usize) -> usize {
        let span = self.row_bytes(row);
        crate::document::display_column_from(
            &self.document.line(row.line)[span.clone()],
            byte.saturating_sub(span.start).min(span.len()),
            row.start,
        )
    }

    /// Visual display column of an offset including wrapped-row hanging indent, so vertical Up/Down
    /// across wrapped lines preserves visual screen column rather than raw text column.
    pub fn column_of(&self, offset: usize) -> usize {
        let position = self.document.position_of(offset);
        let row = self.row(self.row_of(offset));
        self.row_column(row, position.byte)
            .saturating_sub(row.start)
            + row.indent
    }

    pub fn row_start(&self, index: usize) -> usize {
        let row = self.row(index);
        self.document.line_start(row.line) + row.start_byte
    }

    /// Where one row ends in the text, not counting the spaces a line break
    /// was taken at, which is where **End** belongs.
    pub fn row_end(&self, index: usize) -> usize {
        self.row_ends(index).1
    }

    /// The offset one row and one column across the window stand on. The
    /// columns a row hangs in from the edge hold no text, so a place in them
    /// is the row's start.
    pub fn offset_in_row(&self, index: usize, column: usize) -> usize {
        let row = self.row(index);
        let column = column.saturating_sub(row.indent);
        let span = self.row_bytes(row);
        let offset = self.document.line_start(row.line)
            + span.start
            + crate::document::byte_at_column_from(
                &self.document.line(row.line)[span],
                row.start + column,
                row.start,
            );
        let (last, kept) = self.row_ends(index);
        // Past the end of a row a line break was taken at, the caret belongs
        // beside the last word on it. The spaces the break swallowed are drawn
        // nowhere, and a caret among them would look like it had jumped a row.
        if offset >= last {
            kept
        } else {
            offset
        }
    }

    /// Both ends of one row: just past its last character, and just past its
    /// last character that is drawn. Those differ only on a row a line break
    /// was taken at.
    fn row_ends(&self, index: usize) -> (usize, usize) {
        let row = self.row(index);
        let line = self.document.line(row.line);
        let span = self.row_bytes(row);
        let (start, end) = (span.start, span.end);
        let kept = if end < line.len() {
            line[span].trim_end().len()
        } else {
            end - start
        };
        let line_start = self.document.line_start(row.line);
        (line_start + end, line_start + start + kept)
    }

    pub fn fit_markdown(
        &mut self,
        fonts: &mut crate::font::Fonts,
        width: i32,
        size: i32,
        scale: i32,
    ) {
        // The page keeps the colours it was laid out in, so a change of theme
        // lays it out again.
        let key = (
            self.document.revision(),
            width,
            size,
            scale,
            crate::content_colours::page_colours(),
        );
        if self
            .markdown
            .as_ref()
            .is_none_or(|(measured, _)| *measured != key)
        {
            // A page measured again for another width keeps the same words at
            // the top of the window, wherever they are now drawn.
            let kept = self
                .markdown
                .as_ref()
                .map(|(_, page)| page.line_at_y(self.markdown_scroll.pixels()));
            let page = crate::markdown::lay_out(self.document.text(), fonts, width, size, scale);
            // What is selected stands in the page's words, which a ticked box leaves as they were.
            if self
                .markdown
                .as_ref()
                .is_some_and(|((revision, ..), old)| *revision != key.0 && old.text != page.text)
            {
                self.page_selection = None;
            }
            if let Some(line) = kept {
                self.markdown_scroll = scrolled_to(page.y_of_line(line));
            }
            self.markdown = Some((key, page));
        }
        if let (Some(line), Some((_, page))) = (self.page_line.take(), self.markdown.as_ref()) {
            self.markdown_scroll = scrolled_to(page.y_of_line(line as f64));
        }
    }

    fn measure(&mut self) {
        if self.longest_version == Some(self.document.version()) {
            return;
        }
        self.editor_cache.get_mut().carry(&self.document);
        self.longest = self.document.longest_width();
        self.longest_version = Some(self.document.version());
    }

    pub fn protection_notice(&self) -> Option<String> {
        self.protection_failure.as_ref().map(|failure| {
            let _ = failure.since;
            crate::messages::context("This tab's latest text is not protected against a crash: {reason}. Notepad will keep trying; you can also choose Retry.", &[], "reason", failure.reason.clone(), "This tab's latest text is not protected against a crash. Notepad will keep trying; you can also choose Retry.").render()
        })
    }

    fn touched(&mut self, now: Instant) {
        self.last_edit = Some(now);
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Drag {
    Select {
        anchor: usize,
        whole_words: bool,
    },
    /// Selecting immutable reference text independently of the draft.
    ReferenceSelect {
        anchor: usize,
        whole_words: bool,
    },
    /// Placing a caret on every row the pointer crosses while **Alt** is
    /// held, at the column it crossed that row at.
    Carets {
        /// The carets there were before the press.
        base: Vec<Cursor>,
        /// The caret placed on each row crossed so far, by row.
        touched: std::collections::BTreeMap<usize, usize>,
        /// The row and the column across the window the pointer was last at.
        last: (usize, f64),
    },
    PageSelect {
        anchor: usize,
        whole_words: bool,
    },
    Scroll {
        vertical: bool,
    },
}

/// Where the + button and an empty-strip double-click open a tab.
pub const NEW_TAB_ACTION: WidgetSource = widget_source!(Action);
pub const TAB_ACTION: WidgetSource = widget_source!(Action);
pub const CLOSE_TAB_ACTION: WidgetSource = widget_source!(Action);
pub const COMMAND_ACTION: WidgetSource = widget_source!(Action);
pub const RELOAD_ACTION: WidgetSource = widget_source!(Action);
/// Retry reading a protected note without changing its bytes.
pub const RETRY_NOTE_ACTION: WidgetSource = widget_source!(Action);
pub const RETRY_FAILED_SAVE_ACTION: WidgetSource = widget_source!(Action);
/// Save readable damaged text under a new note identity.
pub const SAVE_NEW_NOTE_ACTION: WidgetSource = widget_source!(Action);
pub const DISCARD_RECOVERED_ACTION: WidgetSource = widget_source!(Action);
pub const KEEP_MINE_ACTION: WidgetSource = widget_source!(Action);
pub const COMPARISON_ACTION: WidgetSource = widget_source!(Action);
/// Where a captured comparison shows more of a file, from the mark in its
/// gutter.
pub const EXPANDER_ACTION: WidgetSource = widget_source!(Action);
pub const PAGE_ACTION: WidgetSource = widget_source!(Action);
pub const SCROLL_ACTION: WidgetSource = widget_source!(Action);
pub const CARET_ACTION: WidgetSource = widget_source!(Action);
pub const EDIT_ACTION: WidgetSource = widget_source!(Action);
pub const FIELD_ACTION: WidgetSource = widget_source!(Action);
pub const PANEL_ACTION: WidgetSource = widget_source!(Action);
pub use search::FIND_ACTION;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownTab {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub marked: bool,
    pub available: bool,
}

struct DiskProbe {
    id: String,
    path: PathBuf,
    known: Option<DiskSignature>,
    comparison: Option<ComparisonKey>,
    task: seeddesk_app_storage::saved::OperationTask<Probe>,
    again: bool,
}
struct DiskFailure {
    failures: u32,
    next_retry: Instant,
    since: String,
    temporary: bool,
    observed: Option<(u64, u64)>,
    dismissed: bool,
}

struct LocalOpen {
    path: PathBuf,
    task: seeddesk_app_storage::saved::OperationTask<
        Result<(Document, DiskSignature), crate::messages::Notice>,
    >,
    focus: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComparisonAction {
    Show,
    WithLeft,
    WithRight,
    Reload,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingRead {
    Comparison,
    Reload,
}
#[derive(Clone)]
struct ComparisonRequest {
    id: String,
    path: PathBuf,
    ticket: u64,
    document: crate::document::Version,
    left: Option<crate::document::Version>,
    save_ticket: u64,
    action: ComparisonAction,
}
/// A file read on a worker, already built into a document there.
type ComparisonResult = Result<(Document, DiskSignature), crate::messages::Notice>;

/// Look at a tab's file, first finding out on this worker whether it is on
/// a server, which the remote worker reads whole instead. A link is followed
/// here alone: what it leads to may be a server that no longer answers.
fn probe_file(
    path: &Path,
    known: Option<DiskSignature>,
    force: bool,
    refused: Option<(u64, u64)>,
) -> Probe {
    if !crate::remote::is_remote(path) {
        return Probe::Local(crate::disk::probe(path, known, force, refused));
    }
    match crate::disk::local_target(path) {
        Some(target) => Probe::Linked {
            outcome: crate::disk::probe(&target, known, force, refused),
            target,
        },
        None => Probe::Remote,
    }
}

fn read_document(path: &Path, shown: Shown) -> ComparisonResult {
    read_text_file(path, shown).map(|(text, signature)| (text.document(), signature))
}
struct ComparisonRead {
    request: ComparisonRequest,
    task: seeddesk_app_storage::saved::OperationTask<LaneRead>,
    queued: Option<ComparisonRequest>,
}

enum LaneRead {
    Read(Box<ComparisonResult>),
    /// A Reload of a file on a server or through a link, found out on the
    /// lane's worker; the remote reader reads it whole instead.
    Remote,
}

fn lane_read(path: &Path, reload: bool, shown: Shown) -> LaneRead {
    if reload && crate::remote::is_remote(path) {
        LaneRead::Remote
    } else {
        LaneRead::Read(Box::new(read_document(path, shown)))
    }
}

enum StoreWait {
    /// A change whose only consequence is a failure to report.
    Report,
    Protect(Box<ProtectWait>),
    NewTab(NewTab),
    Reopen,
    Opened {
        path: PathBuf,
        document: Box<Document>,
        focus: Option<u64>,
    },
    View(Box<ViewWait>),
    Forgot,
}

/// How many characters are selected. Every frame asks, so only what a selection gained or lost
/// since the last one is counted, however much is selected.
#[derive(Default)]
struct SelectedCount(Cell<Option<(crate::document::Version, Range<usize>, usize)>>);

impl SelectedCount {
    fn count(&self, document: &Document, range: Range<usize>) -> usize {
        let version = document.version();
        let passed = |from: usize, to: usize| {
            let between = &document.text()[from.min(to)..from.max(to)];
            let count = between.chars().count() as isize;
            if from <= to {
                count
            } else {
                -count
            }
        };
        let (before, count) = match self.0.take() {
            Some((of, before, count)) if of == version => (before, count),
            _ => (range.start..range.start, 0),
        };
        let gained = passed(before.end, range.end) - passed(before.start, range.start);
        let count = count.saturating_add_signed(gained);
        self.0.set(Some((version, range, count)));
        count
    }
}

enum NewTab {
    Shown,
    /// Damaged text kept as a new note: it is saved as soon as it has a tab.
    Saving(String),
}

struct ProtectWait {
    id: String,
    /// The revision whose text is stored; none when only the record is.
    revision: Option<(bool, u64)>,
    comparison_key: Option<ComparisonKey>,
    snapshot_key: ((bool, u64), Option<ComparisonKey>),
    modified: bool,
    snapshot_needed: bool,
    asked: Protected,
    then: AfterProtect,
}

enum AfterProtect {
    Nothing,
    SaveLocal {
        title: String,
        was_saved: bool,
        closing: bool,
        revision: crate::document::Version,
    },
    Rename {
        name: String,
        close_after: bool,
    },
    /// A comparison's save, written only once the comparison is protected.
    Save(Box<crate::saves::Job>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Safety {
    Safe,
    Pending,
    Failed,
    /// Changed since it was last stored, with nothing on its way yet.
    Stale,
}

/// A change of what a tab shows that is only made once the store has the
/// snapshot it leads to.
struct ViewWait {
    id: String,
    document: crate::document::Version,
    left: Option<crate::document::Version>,
    change: ViewChange,
}

enum ViewChange {
    Show {
        right: Document,
        signature: DiskSignature,
    },
    Accept,
    Decline,
    WithLeft {
        right: Document,
        signature: DiskSignature,
    },
    WithRight {
        right: Document,
        signature: DiskSignature,
    },
    Reload {
        document: Document,
        signature: DiskSignature,
        undoable: bool,
    },
}

struct TabLoad {
    record: Record,
    purpose: LoadPurpose,
    task: seeddesk_app_storage::saved::OperationTask<RawLoad>,
}

enum LoadPurpose {
    Retry,
    Library,
}

/// Pre-built Document states (comparison snapshot, stored text, and needed file) assembled off the
/// UI thread so constructing the tab on the window never blocks on storage.
pub struct RawLoad {
    recovery: crate::store::Result<Option<Restored>>,
    content: crate::store::Result<Option<Stored>>,
    file: Option<ComparisonResult>,
    /// Whether the tab's file is on a server or through a link, found out
    /// where the rest was read, since finding out can wait on the server.
    remote: bool,
}

struct Restored {
    record: Record,
    view: RestoredView,
}

enum RestoredView {
    Ordinary(Document),
    Comparing {
        left: Document,
        right: Box<Document>,
        right_disk: DiskSignature,
    },
}

/// A tab's stored text, built for its record's line ending.
struct Stored {
    document: Document,
    damaged: bool,
}

fn needs_file(
    record: &Record,
    remote: bool,
    recovery: &crate::store::Result<Option<Restored>>,
    content: &crate::store::Result<Option<Stored>>,
) -> bool {
    if !matches!(record.backing, Backing::File { .. }) {
        return false;
    }
    let stored = match (recovery, content) {
        (Ok(None), Ok(stored)) => stored,
        _ => return false,
    };
    !remote
        && stored
            .as_ref()
            .is_none_or(|stored| !stored.damaged && !record.modified)
}

fn read_raw(store: &Store, record: &Record, shown: Shown) -> RawLoad {
    let recovery = store.read_recovery(&record.id).map(|saved| {
        saved.map(|saved| Restored {
            record: saved.record,
            view: match saved.view {
                RecoveryState::Ordinary { document } => {
                    RestoredView::Ordinary(recovered_document(&document))
                }
                RecoveryState::Comparing {
                    left,
                    right,
                    right_disk,
                } => RestoredView::Comparing {
                    left: recovered_document(&left),
                    right: Box::new(recovered_document(&right)),
                    right_disk,
                },
            },
        })
    });
    let content = store.read_content(&record.id).map(|stored| {
        stored.map(|content| Stored {
            document: Document::new(&content.text, record.line_ending.into()),
            damaged: content.damaged,
        })
    });
    let remote = match &record.backing {
        Backing::File { path } => crate::remote::is_remote(path),
        Backing::Local { .. } => false,
    };
    let file = match &record.backing {
        Backing::File { path } if needs_file(record, remote, &recovery, &content) => {
            Some(read_document(path, shown))
        }
        Backing::File { .. } | Backing::Local { .. } => None,
    };
    RawLoad {
        recovery,
        content,
        file,
        remote,
    }
}

/// A store read for a window about to open: the tabs it took over and what
/// each holds. Reading it can wait on storage, so it happens before the
/// window exists.
pub struct Opened {
    store: Store,
    records: Vec<(Record, RawLoad)>,
    wrap: bool,
    recovered: usize,
}

impl Opened {
    pub fn read(mut store: Store) -> Result<Self, crate::messages::Notice> {
        let records = store.adopt()?;
        let wrap = store.wrap();
        let recovered = store.recovered_notes();
        let records = records
            .into_iter()
            .map(|record| {
                let raw = read_raw(&store, &record, Shown::at_start(wrap));
                (record, raw)
            })
            .collect();
        Ok(Self {
            store,
            records,
            wrap,
            recovered,
        })
    }
}

struct OpenRequest {
    path: PathBuf,
    focus: Option<u64>,
    selected: Option<std::fs::File>,
}

/// Project an existing functional outcome into the current language. Sources
/// stay in their batch/tab records; Status continues to own tone and expiry.
enum StatusProjection {
    OpenFailures,
    EarlierSave(String),
}

/// The print operation observed when this particular Close was requested.
/// Discovery and preview cannot grant permission to retire an admitted Print.
#[derive(Clone, Copy)]
struct PrintAtClose {
    latest: Option<seeddesk_app_documents::printing::SubmissionTicket>,
    pending: Option<seeddesk_app_documents::printing::SubmissionTicket>,
}

enum FileAsked {
    Paths(file_question::Asked),
    Selected(file_question::AskedSelection),
}
impl FileAsked {
    fn poll(&mut self) -> Option<Result<file_question::SelectedFiles, Answer>> {
        match self {
            Self::Paths(asked) => asked.poll().map(Err),
            Self::Selected(asked) => asked.poll(),
        }
    }
}
type FileQuestion = (Purpose, Option<(String, u64)>, FileAsked);

pub struct App {
    pub(crate) editor_affinities: Vec<(usize, seeddesk_ui::text_layout::Affinity)>,
    pub(crate) editor_goals: Vec<(usize, i32)>,
    composition: composition::State,
    pub moved_controls:
        seeddesk_ui::moved_controls::MovedControls<Control, Rect, Option<(String, Vec<Control>)>>,
    pub notice_scroll: ScrollView,
    pub notice_extent: Extent,
    pub notice_viewport: Rect,
    pub print: seeddesk_app_documents::printing::Flow,
    remote: crate::remote::Worker,
    saves: crate::saves::Writes,
    save_questions: VecDeque<(Box<crate::saves::Job>, crate::saves::Problem)>,
    save_order: seeddesk_app_documents::document::save_order::Service,
    closing_window: bool,
    selected: SelectedCount,
    /// The last tab of a temporary window was closed, which closes the window
    /// unless something arrives to be read in it first.
    emptied: bool,
    close_print: Option<PrintAtClose>,
    closing_tabs: HashSet<String>,
    closing: tab_commands::Closing,
    closed_tabs: closed_tabs::ClosedTabs,
    pub context_menu: Option<context_menu::ContextMenu>,
    /// Whether the key held down put a menu or a panel away: what it repeats
    /// was meant for that, not for the text behind it.
    pub(crate) key_spent: bool,
    zoom: zoom::Zoom,
    local_open: Option<LocalOpen>,
    local_queue: VecDeque<OpenRequest>,
    remote_opens: HashMap<PathBuf, Option<u64>>,
    /// Where the carets stood in the files a window saved to start
    /// automatically had open, until each file's tab is there to take one.
    pub(crate) startup_carets: crate::startup_state::Carets,
    focus_intent: u64,
    open_failures: Vec<(PathBuf, crate::messages::Notice)>,
    status_projection: Option<StatusProjection>,
    #[cfg(test)]
    open_start_failure: Option<PathBuf>,
    /// The free memory this window's checks and the readers it starts see in
    /// a test: nothing for "the machine does not say", which is never
    /// refused, so no test reads the machine's free memory.
    #[cfg(test)]
    pub(crate) free_memory: Option<u64>,
    next_save_ticket: u64,
    find_opening: u64,
    name_opening: u64,
    pub store: Persistence,
    /// Wakes the window's loop, cloned into every worker whose answer the window waits for.
    pub wake: crate::wake::Wake,
    store_waits: HashMap<u64, StoreWait>,
    tab_loads: Vec<TabLoad>,
    close_protection: bool,
    /// A name for a Notepad file on its way to the store.
    naming: Option<String>,
    pub(crate) split_recall: Option<(split_pane::Memory, split_pane::Recall)>,
    pub tabs: Vec<Tab>,
    pub shown_tabs: Vec<ShownTab>,
    stable_tabs: seeddesk_ui::stable_list::StableList<Vec<ShownTab>>,
    pub tab_geometry: Option<seeddesk_app_widgets::tabs::TabStrip>,
    automatic_tabs: bool,
    pending_focus: Option<(String, u64)>,
    pub active: usize,
    pub width: i32,
    pub height: i32,
    pub scale: i32,
    /// Vertical scroll offset in visual screen rows (not file lines, which differ when wrapped),
    /// plus scrollbar thumb drag state.
    pub scroll_row: ScrollView,
    /// How far across it is scrolled, in display columns.
    pub scroll_column: ScrollView,
    pub tab_scroll: i32,
    /// Whether long lines are broken to fit the window. This changes only what
    /// the window draws: the text keeps its own line breaks and a file is
    /// written back exactly as long as it was read.
    pub wrap: bool,
    pub modal: Option<Modal>,
    pub find: FindBar,
    search: search::Search,
    /// Whether what the search found stands in the rendered page's words
    /// rather than in the characters of the file.
    pub find_on_page: bool,
    /// Whether what the search found stands in the left side of a comparison, which is searched
    /// while that side has the keyboard.
    pub find_in_reference: bool,
    /// The **Open** or **Save as** question File Explorer is answering for
    /// this window, and which of the two it is. While it stands the window
    /// waits for the answer, as a window behind any file dialog does.
    asked: Option<FileQuestion>,
    comparison_reads: HashMap<String, ComparisonRead>,
    authoring: crate::tools::Worker,
    pub authoring_report: Option<crate::tools::Report>,
    /// What the person last asked a text command to do, so the status line
    /// can say what its result means and where it worked.
    text_tool_asked: Option<text_tools::Asked>,
    pending_text_drop: Option<TextDropOrigin>,
    deletion: local_deletion::Deletion,
    semantic_text: semantic_text::Access,
    pub(crate) spelling_panel: crate::spelling_panel::SpellingPanel,
    spelling: crate::spelling::Spelling,
    spelling_origin: Option<spelling_review::Origin>,
    recent: Recent,
    library: crate::chooser::Library,
    pub hovered: Option<Control>,
    tab_rest: Hover<usize>,
    pub focused: bool,
    pub redraw: bool,
    /// The controls the pointer left or came to since the window was last drawn. Where it stands
    /// changes how they look and nothing else, so only they are drawn again.
    pub looks: Vec<Control>,
    pub effects: Vec<Effect>,
    buttons: ButtonInteraction<Control>,
    pointer: Option<(f64, f64)>,
    drag: Option<Drag>,
    pub tab_reorder: seeddesk_app_widgets::reorder::Reorder,
    status: Status,
    presentation_language: seeddesk_app_services::regional::Language,
    viewport_rows: usize,
    viewport_columns: usize,
    /// What the window last broke long lines with, which an edit breaks them with again.
    text_fit: Option<crate::wrap::Fit>,
    /// How many columns the left side of a comparison shows, which the divider makes fewer or more
    /// than the right side's.
    pub(crate) reference_columns: usize,
    /// How tall a rendered page's window is and one line of its text, in
    /// pixels, which is how far its keys scroll it.
    page_view: i32,
    page_line: i32,
    last_editor_click: Option<(u32, usize, u32)>,
    last_empty_tab_strip_click: Option<(u32, f64, f64)>,
    /// Whether the press on a comparison's gutter mark was made with
    /// **Shift** held, which shows every line it stands for.
    expander_shows_all: bool,
    /// The stable identity of the tab where a middle-button press began.
    middle_pressed_tab: Option<String>,
    last_poll: Option<Instant>,
    /// What follows the file behind every tab, so the disk is looked at when
    /// one changes rather than every [`DISK_POLL`]. Without it, every file is
    /// looked at on that timer.
    disk_watch: Option<DiskWatch>,
    disk_probes: HashMap<String, DiskProbe>,
    disk_failures: HashMap<PathBuf, DiskFailure>,
    /// When each remote file was last read whole.
    remote_reads: HashMap<PathBuf, Instant>,
    disk_zone: seeddesk_app_services::localtime::TimeZone,
    #[cfg(test)]
    manual_probes: bool,
    /// The column a run of **Up** or **Down** through broken lines started in,
    /// kept beside the offset it was remembered at. Anything else the caret
    /// does moves it off that offset, which is what drops the column.
    preferred_column: Option<(usize, usize)>,
    pub compare_split: SplitPane,
    /// Whether **Ctrl** is held, which makes an address under the pointer a
    /// link to follow rather than text to click into.
    control_held: bool,
    pub link: Option<Link>,
    /// The web address a **Ctrl**+press went down on, which letting go on
    /// the same address opens.
    pressed_link: Option<Link>,
    page_press: Option<PagePress>,
    /// The task of a rendered page whose box the pointer is on, by where it is written.
    pub task: Option<usize>,
    /// The text behind the rendered page in front was changed while it was shown, so the page
    /// measured next stays where it is, whatever a search open over it finds.
    page_edited: bool,
}

impl App {
    /// Rebuild owned presentation while leaving document and field drafts intact.
    pub fn refresh_language(&mut self) {
        let language = seeddesk_app_services::regional::preferences().language;
        if language == self.presentation_language {
            return;
        }
        self.presentation_language = language;
        self.close_context_menu();
        self.status
            .refresh_language()
            .unwrap_or_else(|_| panic!("notepad retained catalog status is invalid"));
        if self.status.words().is_some() {
            let projection = match &self.status_projection {
                Some(StatusProjection::OpenFailures) => Some(self.open_failure_summary()),
                Some(StatusProjection::EarlierSave(id)) => self
                    .tabs
                    .iter()
                    .find(|tab| &tab.record.id == id)
                    .and_then(earlier_save_summary),
                None => None,
            };
            if let Some(words) = projection {
                self.status.reword(words);
            }
        } else {
            self.status_projection = None;
        }
        if self
            .asked
            .as_ref()
            .is_some_and(|(purpose, _, _)| !purpose.names_a_file())
        {
            self.library.refresh();
        }
        if let Some(mut modal) = self.modal.take() {
            match &mut modal {
                Modal::Name(prompt) => {
                    (prompt.title, prompt.detail) = match &prompt.ask {
                        Ask::Name => name_words(),
                        Ask::Line => self.go_to_line_words(&prompt.target),
                    };
                    if let Some(error) = &prompt.complaint_notice {
                        prompt.complaint = Some(error.render());
                    }
                }
                Modal::Confirm(confirm) => {
                    confirm.question.refresh_language();
                }
                Modal::Action { question, action } => {
                    reword_action(question, action);
                }
            }
            self.modal = Some(modal);
        }
        self.sync_tabs(true);
        self.redraw = true;
    }

    /// Start a window: take over every tab no other window is holding.
    #[cfg(test)]
    pub fn start(store: Store) -> Result<Self, crate::messages::Notice> {
        let opened = seeddesk_app_storage::memory::with_free(None, || Opened::read(store))?;
        Self::start_opened(opened, None)
    }

    /// Start a window from a store read before it opened, handing the store
    /// to its own worker, which `workers` keeps for the whole run.
    pub fn start_opened(
        opened: Opened,
        workers: Option<&seeddesk_app_storage::owned_work::RunWorkers>,
    ) -> Result<Self, crate::messages::Notice> {
        let Opened {
            store,
            records,
            wrap,
            recovered,
        } = opened;
        let unkept = store.is_unkept();
        #[cfg(test)]
        let save_order = store.save_order_for_test()?;
        #[cfg(not(test))]
        let save_order = seeddesk_app_documents::document::save_order::Service::session();
        let store = Persistence::new(store, workers)?;
        let wake = crate::wake::Wake::default();
        let spelling = crate::spelling::Spelling::new(wake.clone());
        let mut app = Self {
            composition: Default::default(),
            editor_affinities: Vec::new(),
            editor_goals: Vec::new(),
            moved_controls: Default::default(),
            notice_scroll: ScrollView::new(),
            notice_extent: Extent::default(),
            notice_viewport: Rect::EMPTY,
            print: if unkept || cfg!(test) {
                Default::default()
            } else {
                seeddesk_app_documents::printing::Flow::for_app("seeddesk-notepad")
            },
            remote: crate::remote::Worker::new(),
            saves: crate::saves::Writes::new(wake.clone(), workers),
            save_questions: VecDeque::new(),
            save_order,
            closing_window: false,
            selected: SelectedCount::default(),
            emptied: false,
            close_print: None,
            closing_tabs: HashSet::new(),
            closing: Default::default(),
            closed_tabs: Default::default(),
            context_menu: None,
            key_spent: false,
            zoom: Default::default(),
            local_open: None,
            local_queue: VecDeque::new(),
            remote_opens: HashMap::new(),
            startup_carets: Default::default(),
            focus_intent: 0,
            open_failures: Vec::new(),
            status_projection: None,
            #[cfg(test)]
            open_start_failure: None,
            #[cfg(test)]
            free_memory: None,
            next_save_ticket: 0,
            find_opening: 0,
            name_opening: 0,
            library: crate::chooser::Library::new(store.library_reader()),
            store,
            store_waits: HashMap::new(),
            authoring: crate::tools::Worker::new(wake.clone()),
            wake,
            tab_loads: Vec::new(),
            close_protection: false,
            naming: None,
            split_recall: None,
            tabs: Vec::new(),
            shown_tabs: Vec::new(),
            stable_tabs: Default::default(),
            tab_geometry: None,
            automatic_tabs: false,
            pending_focus: None,
            active: 0,
            width: 960,
            height: 680,
            scale: 1,
            scroll_row: ScrollView::new(),
            scroll_column: ScrollView::new(),
            tab_scroll: 0,
            wrap,
            modal: None,
            find: FindBar::new().offering(Offers::BOTH).offering_replace(),
            search: Default::default(),
            find_on_page: false,
            find_in_reference: false,
            asked: None,
            comparison_reads: HashMap::new(),
            authoring_report: None,
            text_tool_asked: None,
            pending_text_drop: None,
            deletion: Default::default(),
            semantic_text: Default::default(),
            spelling_panel: Default::default(),
            spelling,
            spelling_origin: None,
            recent: if unkept || cfg!(test) {
                Recent::unkept()
            } else {
                Recent::of_app("seeddesk-notepad")
            },
            hovered: None,
            tab_rest: Hover::new(),
            focused: false,
            redraw: true,
            looks: Vec::new(),
            effects: Vec::new(),
            buttons: ButtonInteraction::new(),
            pointer: None,
            drag: None,
            tab_reorder: Default::default(),
            status: Status::new(),
            presentation_language: seeddesk_app_services::regional::preferences().language,
            viewport_rows: 20,
            viewport_columns: 80,
            text_fit: None,
            reference_columns: 80,
            page_view: 400,
            page_line: 20,
            last_editor_click: None,
            last_empty_tab_strip_click: None,
            expander_shows_all: false,
            middle_pressed_tab: None,
            last_poll: None,
            disk_watch: AsyncWatcher::new().ok().map(DiskWatch::new),
            disk_probes: HashMap::new(),
            disk_failures: HashMap::new(),
            remote_reads: HashMap::new(),
            disk_zone: seeddesk_app_services::localtime::TimeZone::local(),
            #[cfg(test)]
            manual_probes: false,
            preferred_column: None,
            compare_split: SplitPane::new(
                "comparison",
                Orientation::SideBySide,
                Kept::First,
                view::comparison_sizes,
            ),
            control_held: false,
            link: None,
            pressed_link: None,
            page_press: None,
            task: None,
            page_edited: false,
        };
        let mut trouble = Vec::new();
        if recovered > 0 {
            trouble.push(crate::messages::plural_notice(
                "recovery.notes",
                recovered as u64,
                &[("count", &(recovered).to_string())],
            ));
        }
        for (record, raw) in records {
            let (tab, complaint) = app.build_tab(record, raw);
            if let Some(complaint) = complaint {
                trouble.push(complaint);
            }
            app.tabs.push(tab);
        }
        if let Some(first) = trouble.first() {
            app.report_trouble(first.clone());
        }
        app.sync_tabs(true);
        Ok(app)
    }

    /// Constructs a tab solely from pre-read RawLoad data without performing any blocking store or
    /// disk I/O.
    fn build_tab(
        &mut self,
        record: Record,
        raw: RawLoad,
    ) -> (Tab, Option<crate::messages::Notice>) {
        let RawLoad {
            recovery,
            content,
            file,
            remote,
        } = raw;
        let empty = |record: &Record| Document::new("", record.line_ending.into());
        match recovery {
            Ok(Some(restored)) => {
                let mut restored_record = restored.record;
                restored_record.sequence = record.sequence;
                restored_record.open = true;
                restored_record.recovered |= record.recovered;
                let mut tab = match restored.view {
                    RestoredView::Ordinary(document) => Tab::new(restored_record, document),
                    RestoredView::Comparing {
                        left,
                        right,
                        right_disk,
                    } => {
                        let mut tab = Tab::new(restored_record, *right);
                        tab.comparison = Some(Comparison::new(left, right_disk));
                        tab
                    }
                };
                tab.recovery_authoritative = true;
                tab.stored_revision = None;
                return (tab, None);
            }
            Err(error) => {
                let document = content
                    .ok()
                    .flatten()
                    .map_or_else(|| empty(&record), |stored| stored.document);
                let mut tab = Tab::new(record, document);
                tab.content_state = ContentState::Unreadable(error.clone());
                return (tab, Some(error));
            }
            Ok(None) => {}
        }
        let stored = match content {
            Ok(stored) => stored,
            Err(error) => {
                let mut tab = Tab::new(record, Document::new("", LineEnding::Lf));
                tab.content_state = ContentState::Unreadable(error.clone());
                return (tab, Some(error));
            }
        };
        if stored.as_ref().is_some_and(|stored| stored.damaged) {
            let stored = stored.expect("damaged text was read");
            let mut tab = Tab::new(record, stored.document);
            tab.content_state = ContentState::Damaged;
            return (tab, Some(crate::messages::notice("This note has damaged text. It is read only; copy it or save it as a new note. The original bytes are kept.", &[])));
        }
        let text = stored.map(|stored| stored.document);
        match &record.backing {
            Backing::Local { .. } => {
                let missing = text.is_none();
                let document = text.unwrap_or_else(|| empty(&record));
                let mut tab = Tab::new(record, document);
                if missing {
                    let message = crate::messages::notice("Can't read this note: its stored text is missing. Restore the file and choose Retry.", &[]);
                    tab.content_state = ContentState::Unreadable(message.clone());
                    return (tab, Some(message));
                }
                (tab, None)
            }
            Backing::File { path } => {
                let path = path.clone();
                let Some(mut retained) = text else {
                    let mut tab = Tab::new(record.clone(), empty(&record));
                    tab.content_state = ContentState::Loading;
                    tab.stored_revision = None;
                    if record.modified {
                        tab.recovery_notice = Some(crate::messages::notice("The unsaved edits in this tab are gone: its recovery text is missing. Checking the original file.", &[]));
                    }
                    if remote {
                        self.remote.submit(crate::remote::Job::Read {
                            shown: self.shown(None),
                            free: self.stated_free(),
                            path,
                            seen: None,
                            wake: self.wake.clone(),
                            intent: crate::remote::Read::Poll {
                                id: record.id.clone(),
                            },
                        });
                        return (tab, tab_notice(&record));
                    }
                    return match file.expect("a local file without stored text was read") {
                        Ok((document, signature)) => {
                            fill_missing_tab(&mut tab, document, signature);
                            (tab, tab_notice(&record))
                        }
                        Err(error) => {
                            tab.content_state = ContentState::Unreadable(error.clone());
                            (tab, Some(error))
                        }
                    };
                };
                if record.modified || remote {
                    if record.modified {
                        retained.mark_unsaved();
                    }
                    return (Tab::new(record, retained), None);
                }
                match file.expect("an unchanged local file was read again") {
                    Ok((document, signature)) => {
                        let mut synced = record.clone();
                        synced.sync_document(&document, Some(signature), false);
                        let kept = retained.text() == document.text();
                        // Most files are as they were left, and their records already say so.
                        if kept && synced != record {
                            self.store.submit(StoreCommand::Update(synced.clone()));
                        }
                        let mut tab = Tab::new(synced, document);
                        if !kept {
                            self.protect_changed_text(&mut tab);
                        }
                        (tab, None)
                    }
                    Err(error) => {
                        retained.mark_unsaved();
                        let mut tab = Tab::new(record, retained);
                        tab.disk_change = Some(DiskChange {
                            kind: DiskKind::Changed,
                            message: error.clone(),
                            reloadable: false,
                            signature: None,
                        });
                        (tab, Some(error))
                    }
                }
            }
        }
    }

    /// Store the text of a file that changed while it was closed together with the record of it,
    /// so neither is ever left beside the other's older half. The tab is about to take its place
    /// in the window, where the store's answer finds it.
    fn protect_changed_text(&mut self, tab: &mut Tab) {
        let revision = (false, tab.document.revision());
        let ticket = self.store.submit(StoreCommand::Protect(Protection {
            id: tab.record.id.clone(),
            recovery: None,
            content: Some(std::sync::Arc::from(tab.document.text())),
            record: Some(tab.record.clone()),
            remove_recovery: false,
        }));
        self.store_waits.insert(
            ticket,
            StoreWait::Protect(Box::new(ProtectWait {
                id: tab.record.id.clone(),
                revision: Some(revision),
                comparison_key: None,
                snapshot_key: (revision, None),
                modified: false,
                snapshot_needed: false,
                asked: Protected {
                    content: true,
                    record: true,
                    ..Protected::default()
                },
                then: AfterProtect::Nothing,
            })),
        );
        tab.stored_revision = None;
        tab.protecting = Some(ticket);
    }

    #[cfg(test)]
    pub(crate) fn load_tab_now(
        &mut self,
        record: Record,
    ) -> (Tab, Option<crate::messages::Notice>) {
        let shown = self.shown(None);
        let raw = stated(self.stated_free(), || {
            read_raw(&self.store.reader(), &record, shown)
        });
        self.build_tab(record, raw)
    }

    fn load_tab(&mut self, record: Record, purpose: LoadPurpose) {
        let reader = self.store.reader();
        let shown = self.shown(None);
        let free = self.stated_free();
        #[cfg(not(test))]
        let task = {
            let record = record.clone();
            seeddesk_app_storage::saved::OperationTask::start(
                move || Ok(stated(free, || read_raw(&reader, &record, shown))),
                self.wake.ringer(),
            )
        };
        #[cfg(test)]
        let task: Result<_, String> = Ok(seeddesk_app_storage::saved::OperationTask::ready(Ok(
            stated(free, || read_raw(&reader, &record, shown)),
        )));
        match task {
            Ok(task) => {
                self.tab_loads.push(TabLoad {
                    record,
                    purpose,
                    task,
                });
                self.poll_tab_loads();
            }
            Err(error) => self.report_trouble(error),
        }
    }

    fn poll_tab_loads(&mut self) {
        let mut index = 0;
        while index < self.tab_loads.len() {
            let Some(result) = self.tab_loads[index].task.poll() else {
                index += 1;
                continue;
            };
            let TabLoad {
                record, purpose, ..
            } = self.tab_loads.remove(index);
            let raw = match result {
                Ok(raw) => raw,
                Err(error) => {
                    self.report_trouble(error);
                    continue;
                }
            };
            let title = record.title();
            let id = record.id.clone();
            let (tab, complaint) = self.build_tab(record, raw);
            match purpose {
                LoadPurpose::Retry => {
                    let Some(at) = self.tab_index(&id) else {
                        continue;
                    };
                    self.tabs[at] = tab;
                }
                LoadPurpose::Library => {
                    self.closed_tabs.forget_note(&id);
                    self.tabs.push(tab);
                    self.sync_tabs(true);
                    self.select_tab(self.tabs.len() - 1);
                    if complaint.is_none() {
                        self.report(crate::messages::notice_arg(
                            "Opened {title}",
                            "title",
                            &title,
                            "The file was opened.",
                        ));
                    }
                }
            }
            if let Some(error) = complaint {
                self.report_trouble(error);
            }
            self.redraw = true;
        }
    }

    pub fn retry_note(&mut self) {
        let Some(record) = self.active_tab().map(|t| t.record.clone()) else {
            return;
        };
        if self
            .tab_loads
            .iter()
            .any(|load| load.record.id == record.id)
        {
            return;
        }
        self.load_tab(record, LoadPurpose::Retry);
        self.redraw = true;
    }

    /// Removing a recovered copy is deliberate and affects only Notepad's
    /// retained bytes, never an original disk file or a new saved destination.
    fn ask_discard_recovered_copy(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if !tab.record.recovered
            || !tab.record.backing.is_local()
            || self.saves.has_tab(&tab.record.id)
            || tab.transition.is_some()
            || self.local_note_deletion_blocks(&tab.record.id)
            || self
                .authoring
                .pending_edits(&tab.record.id, tab.authoring_request)
        {
            return;
        }
        let target = tab.record.id.clone();
        let question = Question::new(
            crate::messages::text("Discard this recovered copy?"),
            crate::messages::text("This removes Notepad's retained copy, including any damaged original bytes. It does not remove the original file on disk. This cannot be undone."),
            vec![
                question::Choice::new(Unsaved::Cancel, crate::messages::text("Cancel"), seeddesk_app_widgets::controls::Look::Plain),
                question::Choice::new(Unsaved::Discard, crate::messages::text("Discard recovered copy"), seeddesk_app_widgets::controls::Look::Danger),
            ],
            0,
        ).initially_focused(0);
        self.open_confirm_modal(target, question, None, true);
    }

    pub(super) fn open_confirm_modal(
        &mut self,
        target: String,
        question: Question<Unsaved>,
        deleting_local_note: Option<u64>,
        reset_pointer: bool,
    ) {
        self.modal = Some(Modal::Confirm(Confirm {
            question: Box::new(question),
            target,
            deleting_local_note,
        }));
        if reset_pointer {
            self.drag = None;
            self.buttons.cancel();
        }
        self.redraw = true;
    }

    pub fn save_new_note(&mut self) {
        if self.viewer() {
            return;
        }
        let Some(text) = self
            .active_tab()
            .filter(|t| t.content_state == ContentState::Damaged)
            .map(|t| t.document.text().to_owned())
        else {
            return;
        };
        self.create_local_tab(NewTab::Saving(text));
    }

    #[cfg(test)]
    pub fn scratch(name: &str) -> (Self, ScratchStore) {
        let scratch = ScratchStore::new(name);
        let store = Store::open(scratch.root.clone()).expect("a scratch store opens");
        let mut app = Self::start(store).expect("a window starts");
        app.saves.manual = true;
        app.manual_probes = true;
        (app, scratch)
    }

    pub fn resized(&mut self, width: i32, height: i32, scale: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.scale = scale.max(1);
        self.redraw = true;
    }

    /// Caches the tab strip's last measured scroll offset so switching tabs scrolls the strip only
    /// as far as needed to keep the active tab visible.
    pub fn keep_tab_scroll(&mut self, layout: &Layout) {
        self.tab_scroll = layout.tabs.offset;
    }

    /// What a layout is made from and may itself move: how far everything is scrolled, and the
    /// widest line the sideways scrollbar answers for.
    pub fn scrolled_to(&self) -> [usize; 6] {
        let tab = self.active_tab();
        [
            self.scroll_row.offset(),
            self.scroll_column.offset(),
            self.notice_scroll.offset(),
            self.tab_scroll.unsigned_abs() as usize,
            tab.map_or(0, |tab| tab.longest),
            tab.map_or(0, |tab| tab.markdown_scroll.offset()),
        ]
    }

    pub fn set_viewport(&mut self, rows: usize, columns: usize) {
        self.viewport_rows = rows.max(1);
        self.viewport_columns = columns.max(1);
    }

    pub fn set_page_viewport(&mut self, height: i32, line: i32) {
        self.page_view = height.max(1);
        self.page_line = line.max(1);
    }

    /// Break the active tab's lines again at `columns` columns. Once the window has been laid out
    /// at that width its own measure is used, so the rows are the ones the next layout finds
    /// already there; before that, columns are all there is to go by.
    pub fn fit_rows(&mut self, columns: usize) -> usize {
        if self.wrapping() {
            if let Some(fit) = self
                .text_fit
                .take_if(|fit| fit.columns.max(1) == columns.max(1))
            {
                let count = self.fit_rows_shaped(&fit);
                self.text_fit = Some(fit);
                return count;
            }
        }
        let width = self.wrapping().then(|| columns.max(1));
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return 0;
        };
        tab.fit(width);
        tab.row_count()
    }

    /// Lay the active tab's text out on the rows it is drawn on, and answer how many the window
    /// shows with what is being composed in it.
    pub fn lay_out_rows(&mut self, fit: crate::wrap::Fit) -> usize {
        let count = if self.wrapping() {
            let count = self.fit_rows_shaped(&fit);
            self.text_fit = Some(fit);
            count
        } else {
            self.fit_rows(fit.columns)
        };
        self.composition_row_count(count)
    }

    fn fit_rows_shaped(&mut self, fit: &crate::wrap::Fit) -> usize {
        let Some(tab) = self.active_tab_mut() else {
            return 0;
        };
        tab.rows
            .measure_shaped(&tab.document, fit, &tab.editor_cache);
        tab.row_count()
    }

    /// Whether the wrapped text takes more than `fits` rows at `fit`, without giving up the rows
    /// it is drawn on when those are narrower.
    pub fn overflows(&mut self, fit: &crate::wrap::Fit, fits: usize) -> bool {
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        if tab.document.line_count() > fits {
            tab.rows.forget_counts();
            return true;
        }
        // What is being composed stands in for rows of the text as it is broken at this width,
        // so while there is any the text really is broken at it.
        if self.composition_overlay().is_some() {
            let count = self.fit_rows_shaped(fit);
            return self.composition_row_count(count) > fits;
        }
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        tab.rows
            .count_shaped(&tab.document, fit, fits, &tab.editor_cache)
            > fits
    }

    /// What this window shows, for a read of a file into a document: a read
    /// that compares with `comparing` builds a comparison, which is never
    /// wrapped.
    pub(crate) fn shown(&self, comparing: Option<OtherSide>) -> Shown {
        Shown {
            rows: self.viewport_rows,
            wrap_columns: (self.wrap && comparing.is_none()).then_some(self.viewport_columns),
            comparing,
        }
    }

    pub(crate) fn stated_free(&self) -> Stated {
        #[cfg(test)]
        {
            self.free_memory
        }
        #[cfg(not(test))]
        {
            Stated
        }
    }

    /// Whether long lines are broken to fit right now. A comparison draws its
    /// lines whole whatever the choice, because its two sides scroll
    /// together row for row.
    pub fn wrapping(&self) -> bool {
        self.wrap && self.active_tab().is_none_or(|tab| tab.comparison.is_none())
    }

    pub fn toolbar_commands(&self) -> Vec<Command> {
        if let Some(view) = self.picture() {
            return view.toolbar();
        }
        let mut commands = if self
            .active_tab()
            .is_some_and(|tab| tab.diff_pages.is_some())
        {
            vec![
                Command::PreviousDiffPart,
                Command::NextDiffPart,
                Command::ShowMoreLines,
                Command::OpenVersion,
                Command::Find,
                Command::ToggleWrap,
            ]
        } else {
            Command::TOOLBAR.to_vec()
        };
        if self
            .active_tab()
            .is_some_and(|tab| tab.syntax() == Syntax::Markdown)
        {
            commands.push(Command::RenderMarkdown);
        }
        commands.push(Command::Help);
        commands
    }

    /// Show the tab in front's Markdown rendered, or its characters again,
    /// keeping the line at the top of the window at the top of the other.
    pub fn toggle_markdown(&mut self) {
        self.redraw = true;
        let top = self.scroll_row.offset();
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.syntax() != Syntax::Markdown || tab.comparison.is_some() {
            return;
        }
        if !tab.render_markdown {
            // Rendering is chosen for a tab and never starts by itself, so
            // the page is admitted here, before it is ever laid out.
            let needed = crate::markdown::page_bytes(
                tab.document.text().len() as u64,
                tab.document.line_count() as u64,
            );
            #[cfg(test)]
            let free = self.free_memory;
            #[cfg(not(test))]
            let free = Stated;
            let admitted = stated(free, || {
                seeddesk_app_storage::memory::require_stated(needed);
                seeddesk_app_storage::memory::admit(None, needed)
            });
            if let Err(shortfall) = admitted {
                let notice = crate::messages::notice(
                    "{file} is shown as text: rendering it needs about {needed} of memory, but only {free} is free.",
                    &[
                        ("file", &tab.record.name()),
                        ("needed", &seeddesk_app_storage::formatting::size(shortfall.needed)),
                        ("free", &seeddesk_app_storage::formatting::size(shortfall.free.unwrap_or(0))),
                    ],
                );
                self.report_trouble(notice);
                return;
            }
            // The page is laid out once the window measures it, and only then
            // is it known how far down it this line is drawn.
            let line = (top < tab.row_count()).then(|| tab.row(top).line);
            tab.render_markdown = true;
            tab.page_line = Some(line.unwrap_or(0));
            tab.page_selection = None;
            return;
        }
        let line = tab
            .page()
            .map_or(0.0, |page| page.line_at_y(tab.markdown_scroll.pixels()))
            .round();
        let last = tab.document.line_count().saturating_sub(1);
        // A negative line, which no page gives, would be the first.
        let line = (line as usize).min(last);
        tab.render_markdown = false;
        tab.page_line = None;
        self.fit_rows(self.viewport_columns);
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let start = tab.document.line_start(line);
        let top = tab.row_of(start);
        self.scroll_row = ScrollView::at(top);
        // The caret goes where the reading was, unless it is already on the
        // window, so the next key does not jump back to where it was left.
        let caret_row = tab.row_of(tab.document.caret());
        let rows = self.viewport_rows.max(1);
        if !(top..top + rows).contains(&caret_row) {
            tab.document.place_caret(start, false);
        }
        self.clamp_scroll();
        // What a search found stood in the page's words, and is found again
        // in the characters without moving anything.
        self.relook();
    }

    /// The rendered page in front was just measured, which is when a search
    /// open over it can look through its words.
    pub fn page_measured(&mut self) {
        let edited = std::mem::take(&mut self.page_edited);
        self.look(!edited);
    }

    /// Read the tab in front as `chosen`, or as what it seems to be. Its text stays as it is.
    pub fn choose_syntax(&mut self, chosen: Option<Syntax>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let next = chosen.unwrap_or_else(|| tab.detected_syntax());
        // The page goes first, while the text is still Markdown, so the reading place comes along.
        if next != Syntax::Markdown && tab.rendering() {
            self.toggle_markdown();
        }
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        tab.render_markdown &= next == Syntax::Markdown;
        tab.syntax_override = chosen;
        tab.carries = Default::default();
        if let Some(comparison) = &mut tab.comparison {
            comparison.carries = Default::default();
        }
        self.redraw = true;
    }

    /// Whether the boxes of the rendered page's tasks can be ticked: where the text behind them
    /// may be changed.
    fn ticks_tasks(&self) -> bool {
        !self.viewer()
            && self.active_tab().is_some_and(|tab| {
                tab.rendering()
                    && tab.snapshot.is_none()
                    && tab.content_state == ContentState::Ready
                    && !self.local_note_deletion_blocks(&tab.record.id)
                    && !self
                        .authoring
                        .pending_edits(&tab.record.id, tab.authoring_request)
            })
    }

    /// The task whose box is under one point of the window, by where it is written.
    fn task_at(&self, layout: &Layout, x: f64, y: f64) -> Option<usize> {
        if self.choosing()
            || !self.ticks_tasks()
            || !matches!(view::control_at(layout, x, y), Some(Control::Editor))
        {
            return None;
        }
        let (across, down) = view::page_point(self, layout, x, y)?;
        self.active_tab()?.page()?.task_at(across, down)
    }

    /// Tick the task written at `at`, or take its tick away, as one step **Undo** takes back.
    fn toggle_task(&mut self, at: usize) {
        use crate::authoring::{Edit, EditPlan};
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let mark = match tab.document.text().get(at..at + 3) {
            Some("[ ]") => "x",
            Some("[x]" | "[X]") => " ",
            _ => return,
        };
        let plan = EditPlan {
            edits: vec![Edit {
                range: at + 1..at + 2,
                replacement: mark.to_owned(),
            }],
            affected: 1,
            scope: at + 1..at + 2,
        };
        if tab
            .document
            .apply_authoring(tab.document.version(), plan)
            .is_ok()
        {
            tab.touched(Instant::now());
            self.after_edit();
        }
    }

    pub fn toggle_wrap(&mut self) {
        if !self.wrap {
            if let Err(notice) = self.admit_wrap() {
                self.report_trouble(notice);
                self.redraw = true;
                return;
            }
        }
        // The row at the top of the window is what the reader is looking at,
        // so it is the place to keep still while every row underneath moves.
        let anchor = self
            .active_tab()
            .map_or(0, |tab| tab.row_start(self.scroll_row.offset()));
        self.wrap = !self.wrap;
        self.scroll_column.reset();
        self.fit_rows(self.viewport_columns);
        self.scroll_row = ScrollView::at(self.active_tab().map_or(0, |tab| tab.row_of(anchor)));
        self.clamp_scroll();
        self.store_change(StoreCommand::SetWrap(self.wrap));
        self.redraw = true;
    }

    /// Checks memory admission before enabling word wrap using the largest wrap index +
    /// longest-line paragraph across all open non-comparison tabs (wrapping is applied per-tab on
    /// switch); nothing is cached across toggles.
    fn admit_wrap(&self) -> Result<(), crate::messages::Notice> {
        let columns = self.viewport_columns;
        let Some((needed, name)) = self
            .tabs
            .iter()
            .filter(|tab| tab.comparison.is_none())
            .map(|tab| {
                let figures = TextFigures::of(tab.document.text(), self.viewport_rows, false);
                (figures.wrapped(columns), tab)
            })
            .max_by_key(|(needed, _)| *needed)
            .map(|(needed, tab)| (needed, tab.record.name()))
        else {
            return Ok(());
        };
        stated(self.stated_free(), || {
            seeddesk_app_storage::memory::require_stated(needed);
            seeddesk_app_storage::memory::admit(None, needed)
        })
        .map_err(|shortfall| {
            crate::messages::notice(
                "Word wrap stays off: wrapping {file} needs about {needed} of memory, but only {free} is free.",
                &[
                    ("file", &name),
                    ("needed", &seeddesk_app_storage::formatting::size(shortfall.needed)),
                    ("free", &seeddesk_app_storage::formatting::size(shortfall.free.unwrap_or(0))),
                ],
            )
        })
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn picture(&self) -> Option<&crate::pictures::View> {
        self.active_tab()?.pictures.as_deref()
    }
    pub fn picture_mut(&mut self) -> Option<&mut crate::pictures::View> {
        self.active_tab_mut()?.pictures.as_deref_mut()
    }
    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    pub fn button_state(&self, control: &Control, enabled: bool) -> ButtonState {
        self.buttons.state(
            control,
            self.hovered.as_ref(),
            enabled
                && self
                    .moved_controls
                    .enabled(control, seeddesk_ui::clock::behaviour()),
        )
    }

    /// Logical pointer and command press for the shared toolbar painter.
    pub fn command_pointer(&self) -> (Option<(f64, f64)>, Option<Command>) {
        let pointer = self.pointer.map(|(x, y)| self.logical_point(x, y));
        let pressed = match self.buttons.armed() {
            Some(Control::Command(command)) => Some(*command),
            _ => None,
        };
        (pointer, pressed)
    }

    /// The ordinary button under the pointer, for the frontend's standard
    /// cursor. None while File Explorer asks which file, when no button of
    /// this window answers.
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        if self.choosing() {
            return None;
        }
        let control = self.hovered.as_ref()?;
        let enabled = match control {
            Control::CloseTab(_)
            | Control::NewTab
            | Control::RetryNote
            | Control::RetryProtection
            | Control::RetryFailedSave
            | Control::RetryDisk
            | Control::SaveNewNote
            | Control::DiscardRecoveredCopy
            | Control::ReloadFromDisk
            | Control::KeepMine
            | Control::ShowDifferences
            | Control::AcceptDisk
            | Control::DeclineDisk
            | Control::KeepComparing
            | Control::CompareWithLeft
            | Control::CompareWithRight
            | Control::ModalAccept
            | Control::ModalCancel
            | Control::ModalAnswer(_)
            | Control::ActionAnswer(_) => true,
            Control::Spelling(crate::spelling_panel::Part::Answer(answer)) => {
                self.spelling_panel.answer_enabled(*answer)
            }
            Control::Spelling(crate::spelling_panel::Part::Suggestion(_)) => true,
            Control::Spelling(_) => return None,
            Control::Command(command) => self.command_enabled(*command),
            Control::Expander(_) => self
                .active_tab()
                .and_then(|tab| tab.diff_pages.as_ref())
                .is_some_and(|pages| !pages.busy()),
            Control::Find(part) => self.find.enabled(*part),
            Control::Tab(_)
            | Control::EmptyTabStrip
            | Control::Editor
            | Control::Reference
            | Control::VerticalScrollbar
            | Control::HorizontalScrollbar
            | Control::NoticeScrollbar
            | Control::ComparisonDivider
            | Control::ModalField
            | Control::ModalPanel
            | Control::Scrim => return None,
        };
        Some(self.button_state(control, enabled))
    }

    /// Temporary windows are viewers; their memory store cannot promise
    /// recovery of authored text after the window disappears.
    pub fn viewer(&self) -> bool {
        self.store.is_unkept()
    }

    pub fn command_enabled(&self, command: Command) -> bool {
        if self.viewer() && !command.allowed_in_viewer() {
            return false;
        }
        if self.spelling_panel_open() {
            return command == Command::Help;
        }
        if matches!(command, Command::Help | Command::ClearRecentFiles) {
            return true;
        }
        if command == Command::ReopenClosedTab {
            return !self.closed_tabs.is_empty();
        }
        if command == Command::CancelLocalNoteDeletion {
            return !self.local_note_deletion_is_deleting()
                && (self.local_note_deletion_pending()
                    || self.local_note_deletion_confirmation().is_some());
        }
        let Some(tab) = self.active_tab() else {
            return false;
        };
        if let Some(view) = &tab.pictures {
            return view.enabled(command);
        }
        if command.picture_only() {
            return false;
        }
        if (tab.snapshot.is_some() || self.local_note_deletion_blocks(&tab.record.id))
            && matches!(
                command,
                Command::Save
                    | Command::SaveAs
                    | Command::Rename
                    | Command::Reload
                    | Command::Cut
                    | Command::Paste
                    | Command::Undo
                    | Command::Redo
                    | Command::ReplaceInFile
                    | Command::ReplaceInSelection
                    | Command::IndentLines
                    | Command::UnindentLines
                    | Command::SortLines
            )
        {
            return false;
        }
        if command == Command::Reload && self.saves.has_tab(&tab.record.id) {
            return false;
        }
        if self.reference_has_focus()
            && matches!(
                command,
                Command::Cut | Command::Paste | Command::Undo | Command::Redo
            )
        {
            return false;
        }
        if tab.content_state != ContentState::Ready
            && matches!(
                command,
                Command::Save
                    | Command::SaveAs
                    | Command::Rename
                    | Command::Reload
                    | Command::Undo
                    | Command::Redo
                    | Command::Cut
                    | Command::Paste
            )
        {
            return false;
        }
        match command {
            Command::PreviousDiffPart | Command::NextDiffPart => tab
                .diff_pages
                .as_ref()
                .is_some_and(|pages| pages.can_move(command == Command::NextDiffPart)),
            Command::NextDifference | Command::PreviousDifference => tab
                .comparison
                .as_ref()
                .is_some_and(|comparison| !comparison.changes.is_empty()),
            Command::ShowMoreLines => self.can_show_more(false),
            Command::ShowWholeFile => self.can_show_more(true),
            Command::OpenVersion => self.can_open_version(),
            Command::CheckSpellingFile | Command::CheckSpellingSelection => {
                tab.snapshot.is_none()
                    && tab.content_state == ContentState::Ready
                    && !tab.rendering()
                    && !self.reference_has_focus()
                    && !self.local_note_deletion_blocks(&tab.record.id)
                    && !self
                        .authoring
                        .pending_edits(&tab.record.id, tab.authoring_request)
                    && (command != Command::CheckSpellingSelection
                        || tab.document.selection().is_some())
            }
            Command::DeleteLocalNote => {
                !self.store.is_unkept() && self.local_note_deletion_enabled(&tab.record)
            }
            Command::ShowDifferences => {
                tab.comparison.is_none()
                    && tab.content_state == ContentState::Ready
                    && matches!(tab.record.backing, Backing::File { .. })
                    && tab
                        .disk_change
                        .as_ref()
                        .is_some_and(|change| change.reloadable)
            }
            Command::CompareWithLeft | Command::CompareWithRight => {
                tab.comparison.is_some()
                    && tab.content_state == ContentState::Ready
                    && tab
                        .disk_change
                        .as_ref()
                        .is_some_and(|change| change.reloadable)
            }
            Command::CancelComparison => self.comparison_pending(),
            Command::FocusReference => tab.comparison.is_some() && !self.reference_has_focus(),
            Command::FocusDraft => tab.comparison.is_some() && self.reference_has_focus(),
            Command::Rename => tab.record.backing.is_local(),
            Command::Reload => !tab.record.backing.is_local(),
            Command::RenderMarkdown => tab.comparison.is_none() && tab.syntax() == Syntax::Markdown,
            Command::Undo => tab.document.can_undo(),
            Command::Redo => tab.document.can_redo(),
            Command::ReplaceInFile
            | Command::ReplaceInSelection
            | Command::IndentLines
            | Command::UnindentLines
            | Command::SortLines
            | Command::CountWordsInFile
            | Command::CountWordsInSelection
            | Command::CancelTextOperation => self.text_tool_enabled(command),
            Command::CloseOtherTabs | Command::CloseTabsToRight | Command::CopyPath => {
                self.tab_command_enabled(command, &tab.record.id)
            }
            Command::ToggleLineComment => {
                self.caret_command_enabled() && self.text_tool_enabled(command)
            }
            Command::SelectNextOccurrence
            | Command::AddCaretAbove
            | Command::AddCaretBelow
            | Command::DuplicateLines
            | Command::DeleteLines
            | Command::MoveLinesUp
            | Command::MoveLinesDown => self.caret_command_enabled(),
            Command::ZoomIn | Command::ZoomOut | Command::ResetZoom => self.zoom_enabled(command),
            _ => true,
        }
    }

    pub fn window_title(&self) -> String {
        self.active_tab().map_or_else(
            || crate::messages::text("Notepad").to_owned(),
            |tab| {
                document::title(
                    &tab.record.title(),
                    tab.needs_attention(),
                    crate::messages::text("Notepad"),
                )
            },
        )
    }

    /// "Ln 4, Col 12 · LF", which is what the toolbar's right side shows of
    /// the text that has the keyboard; "Ln 4, Col 12 · 7 selected · LF" while
    /// some of it is selected, and how many carets there are when several.
    pub fn caret_readout(&self) -> String {
        if let Some(view) = self.picture() {
            return view.zoom_label();
        }
        let Some(tab) = self.active_tab() else {
            return String::new();
        };
        let document = tab.searched();
        let position = document.position_of(document.caret());
        let ending = match document.line_ending() {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
        };
        let count = |key, count: usize| {
            let count = seeddesk_app_services::regional::integer(count);
            Some(crate::messages::format(key, &[("count", &count)]))
        };
        let chosen = match (document.cursor_count(), document.selection()) {
            (2.., _) => count("{count} carets", document.cursor_count()),
            (_, Some(range)) => count("{count} selected", self.selected.count(document, range)),
            _ => None,
        };
        let ending = chosen.map_or_else(
            || ending.to_owned(),
            |chosen| format!("{chosen} · {ending}"),
        );
        crate::messages::format(
            "Ln {line}, Col {column} · {ending}",
            &[
                ("line", &(position.line + 1).to_string()),
                ("column", &(document.caret_column() + 1).to_string()),
                ("ending", &ending),
            ],
        )
    }

    pub fn status_words(&self) -> Words {
        if let Some(link) = &self.link {
            return Words::plain(link.address.clone());
        }
        self.status.or_else(|| {
            if let Some(view) = self.picture() {
                return Words::plain(view.status());
            }
            // Open, Save and Find have buttons of their own on the toolbar,
            // so the keys worth the room here are the ones nothing else says.
            Words::faint(
                self.command_table()
                    .commands
                    .iter()
                    .filter(|c| {
                        matches!(
                            c.action,
                            Command::Save
                                | Command::Find
                                | Command::NewTab
                                | Command::CloseTab
                                | Command::NewWindow
                        )
                    })
                    .map(|c| c.tooltip())
                    .collect::<Vec<_>>()
                    .join(" · "),
            )
        })
    }

    fn current_notice(&self) -> crate::messages::Notice {
        match self.status.owned_source() {
            Some((message, "")) => crate::messages::Notice::Owned(message.clone()),
            Some((message, detail)) => {
                crate::messages::Notice::Detail(message.clone(), detail.to_owned())
            }
            None => self.status_words().text.into(),
        }
    }

    pub fn report(&mut self, message: impl Into<crate::messages::Notice>) {
        self.report_notice(
            message.into(),
            seeddesk_app_widgets::status_line::Tone::Quiet,
        );
    }
    pub fn report_trouble(&mut self, message: impl Into<crate::messages::Notice>) {
        self.report_notice(
            message.into(),
            seeddesk_app_widgets::status_line::Tone::Trouble,
        );
    }
    fn report_notice(
        &mut self,
        notice: crate::messages::Notice,
        tone: seeddesk_app_widgets::status_line::Tone,
    ) {
        self.status_projection = None;
        match notice {
            crate::messages::Notice::Owned(message) => {
                self.status
                    .say_owned_for(message, tone, Instant::now(), STATUS_LIFETIME)
                    .unwrap_or_else(|_| panic!("notepad catalog status is invalid"));
            }
            crate::messages::Notice::External(text) => {
                self.say(Words::new(text, tone), Instant::now());
            }
            crate::messages::Notice::Detail(message, detail) => {
                self.status
                    .say_owned_with_detail_for(
                        message,
                        tone,
                        detail,
                        Instant::now(),
                        STATUS_LIFETIME,
                    )
                    .unwrap_or_else(|_| panic!("notepad catalog status is invalid"));
            }
        }
        self.redraw = true;
    }

    fn say(&mut self, words: Words, now: Instant) {
        self.status_projection = None;
        self.status.say_for(words, now, STATUS_LIFETIME);
        self.redraw = true;
    }

    pub fn update_status(&mut self, now: Instant) -> bool {
        let gone = self.status.tick(now);
        if gone {
            self.status_projection = None;
        }
        self.redraw |= gone;
        gone
    }

    pub fn status_wait(&self, now: Instant) -> Option<Duration> {
        self.status.wait(now)
    }

    pub fn sync_tabs(&mut self, explicit: bool) {
        let next: Vec<_> = self
            .tabs
            .iter()
            .map(|tab| ShownTab {
                id: tab.record.id.clone(),
                title: tab.record.title(),
                subtitle: tab.subtitle(),
                marked: tab.needs_attention(),
                available: true,
            })
            .collect();
        if explicit && !self.automatic_tabs {
            self.stable_tabs.discard_pending();
            self.show_tabs(next);
            return;
        }
        for shown in &mut self.shown_tabs {
            if let Some(tab) = next.iter().find(|tab| tab.id == shown.id) {
                *shown = tab.clone();
            } else {
                shown.available = false;
            }
        }
        if let Some(next) = self.stable_tabs.offer(next) {
            self.show_tabs(next);
        }
    }

    fn show_tabs(&mut self, next: Vec<ShownTab>) {
        if self.shown_tabs != next {
            self.tab_geometry = None;
            self.redraw = true;
        }
        self.shown_tabs = next;
        if let Some((id, ticket)) = self.pending_focus.take() {
            if ticket == self.focus_intent {
                if let Some(index) = self.tab_index(&id) {
                    self.select_tab(index);
                }
            }
        }
    }

    pub fn tabs_held(&self) -> bool {
        self.stable_tabs.protected()
    }

    fn tab_pointer(&mut self, over: bool) {
        if let Some(next) = self.stable_tabs.pointer(over) {
            self.show_tabs(next);
        }
    }

    fn release_tab_press(&mut self) {
        self.stable_tabs.release();
        if let Some(next) = self.stable_tabs.take_ready() {
            self.show_tabs(next);
        }
    }

    pub fn new_local_tab(&mut self) {
        if self.viewer() {
            return;
        }
        self.create_local_tab(NewTab::Shown);
    }

    /// Ask the store for a new Notepad file; its tab appears once it exists.
    fn create_local_tab(&mut self, purpose: NewTab) {
        let ticket = self.store.submit(StoreCommand::CreateLocal);
        self.store_waits.insert(ticket, StoreWait::NewTab(purpose));
        self.poll_store();
    }

    fn created_local(&mut self, result: crate::store::Result<Record>, purpose: NewTab) {
        let record = match result {
            Ok(record) => record,
            Err(error) => {
                self.report_trouble(error);
                return;
            }
        };
        self.tabs
            .push(Tab::new(record, Document::new("", LineEnding::Lf)));
        self.sync_tabs(true);
        self.select_tab(self.tabs.len() - 1);
        if let NewTab::Saving(text) = purpose {
            let index = self.active;
            self.tabs[index].document.replace_all(&text, LineEnding::Lf);
            self.tabs[index].stored_revision = None;
            self.save_active(false);
        }
    }

    fn reset_notice_ui(&mut self) {
        self.moved_controls.reset();
        self.notice_scroll = ScrollView::new();
    }

    pub fn select_tab(&mut self, index: usize) {
        self.reset_notice_ui();
        if index >= self.tabs.len() {
            return;
        }
        self.flush(false);
        self.remember_scroll();
        // Only the tab in front is measured, so the one leaving hands back the
        // rows it was broken into rather than holding them for a window size
        // it may never come back to.
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.rows.forget();
            tab.editor_cache.get_mut().clear();
            tab.markdown = None;
            if let Some(view) = tab.pictures.as_deref_mut() {
                view.cancel_hold();
            }
        }
        self.active = index;
        if self.picture().is_some() {
            self.close_find();
        }
        self.fit_rows(self.viewport_columns);
        self.restore_scroll();
        self.ensure_caret_visible();
        // A search is of the tab in front, so bringing another one forward
        // asks the same question of different text.
        self.relook();
        self.redraw = true;
    }

    fn remember_scroll(&mut self) {
        let (row, column) = (self.scroll_row.offset(), self.scroll_column.offset());
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.scroll_row = row;
            tab.scroll_column = column;
        }
    }

    fn restore_scroll(&mut self) {
        let (row, column) = self
            .tabs
            .get(self.active)
            .map_or((0, 0), |tab| (tab.scroll_row, tab.scroll_column));
        self.scroll_row = ScrollView::at(row);
        self.scroll_column = ScrollView::at(column);
        self.clamp_scroll();
    }

    pub fn close_tab(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get(index).filter(|tab| {
            self.saves.has_tab(&tab.record.id)
                || self.local_note_deletion_blocks(&tab.record.id)
                || self
                    .authoring
                    .pending_edits(&tab.record.id, tab.authoring_request)
                || tab.transition.is_some()
                || (tab.close_waits_protection
                    && (tab.protecting.is_some() || tab.protect_next.is_some()))
        }) {
            self.closing_tabs.insert(tab.record.id.clone());
            return;
        }
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let needs_asking = tab.close_needs_asking();
        let keeps_text = tab.record.backing.survives_close();
        // Saved Notepad files retain edits on close even before the idle autosave fires, so closing
        // waits for store protection; explicit discard bypasses this in close_tab_now.
        let id = tab.record.id.clone();
        let mut unsafe_text = false;
        if keeps_text && !needs_asking && !self.text_safe(index) {
            let waited = std::mem::replace(&mut self.tabs[index].close_waits_protection, true);
            if !waited || self.tab_safety(index) == Safety::Stale {
                self.protect(index, false);
            }
            let Some(index) = self.tab_index(&id) else {
                return;
            };
            if !self.text_safe(index) {
                if matches!(self.tab_safety(index), Safety::Pending | Safety::Stale) {
                    self.closing_tabs.insert(self.tabs[index].record.id.clone());
                    return;
                }
                unsafe_text = true;
            }
        }
        let Some(index) = self.tab_index(&id) else {
            return;
        };
        self.tabs[index].close_waits_protection = false;
        if needs_asking || unsafe_text {
            let tab = &self.tabs[index];
            let target = tab.record.id.clone();
            let question = Question::save_changes(&tab.record.title(), "text", Leaving::ClosingTab);
            self.open_confirm_modal(target, question, None, false);
            return;
        }
        self.close_tab_now(index);
    }

    fn close_tab_now(&mut self, index: usize) {
        self.close_tab_view(index, false);
    }

    fn close_tab_view(&mut self, index: usize, disposed: bool) {
        self.close_tab_view_with_discard(index, disposed, false);
    }

    fn close_tab_view_with_discard(&mut self, index: usize, disposed: bool, discard: bool) {
        if index >= self.tabs.len() {
            return;
        }
        // Save the active tab's scroll offset before removing any tab, since active scroll is
        // otherwise only flushed on tab switch and restoring index would otherwise reset it.
        self.remember_scroll();
        let tab = self.tabs.remove(index);
        if !disposed {
            self.remember_closed(&tab, discard);
        }
        // A Save as question belongs to the tab that asked it. Dropping it
        // withdraws File Explorer's question; settle_origin still refuses an
        // answer that was already on its way.
        if self.asked.as_ref().is_some_and(|(_, origin, _)| {
            origin.as_ref().is_some_and(|(id, _)| id == &tab.record.id)
        }) {
            self.asked = None;
            self.report_trouble(crate::messages::notice("The document that asked to save has closed or was replaced. Choose Save as again for the current document.", &[]));
        }
        self.sync_tabs(true);
        if !disposed {
            // After every protection asked for before it, in the store's order.
            self.store_change(StoreCommand::Close(tab.record.clone(), discard));
        }
        if self.tabs.is_empty() {
            if self.viewer() {
                self.emptied = true;
            } else {
                self.new_local_tab();
            }
            self.active = 0;
            self.redraw = true;
            return;
        }
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self.fit_rows(self.viewport_columns);
        self.restore_scroll();
        self.relook();
        self.redraw = true;
    }

    fn tab_index(&self, id: &str) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.record.id == id)
    }

    pub fn command_table(&self) -> seeddesk_app_documents::commands::Table<Command> {
        crate::commands::table(self)
    }
    /// The window table also contains the answers of its current modal panel.
    pub fn window_commands(&self) -> seeddesk_app_documents::commands::Table<u32> {
        self.window_commands_from(self.command_table())
    }
    pub fn window_commands_from(
        &self,
        table: seeddesk_app_documents::commands::Table<Command>,
    ) -> seeddesk_app_documents::commands::Table<u32> {
        use seeddesk_app_documents::commands::{
            Command as E, Shortcut, Table, DOCUMENT_COMMAND_START as START,
        };
        use seeddesk_app_drawing::icon::Common;
        let mut table = table.map(|action| action as u32);
        table.commands.extend(
            seeddesk_app_documents::commands::find_commands(
                &self.find,
                crate::messages::text("Find"),
            )
            .commands
            .into_iter()
            .filter(|entry| !matches!(entry.action, Asked::Open | Asked::Step(_)))
            .map(|entry| {
                seeddesk_app_documents::commands::Table::new([entry])
                    .map(seeddesk_app_documents::commands::find_id)
                    .commands
                    .remove(0)
            }),
        );
        table.commands.extend(
            seeddesk_app_documents::commands::ordering::commands(
                seeddesk_app_widgets::reorder::Axis::Horizontal,
                Some(self.active),
                self.tabs.len(),
                "tab",
            )
            .commands
            .into_iter()
            .map(|mut entry| {
                // Ctrl+Shift+Left/Right belongs to word selection here.
                // Keep the shared Super alias for moving tabs.
                entry.shortcuts.retain(|shortcut| shortcut.logo);
                entry
            }),
        );
        // While File Explorer asks which file, nothing of this window's runs:
        // the question is answered there.
        let modal = if self.spelling_panel_open() {
            Some(Table::new(
                crate::spelling_panel::SpellingPanel::answers(self.spelling_state())
                    .into_iter()
                    .enumerate()
                    .map(|(index, answer)| {
                        let mut entry = E::new(START + index as u32, answer.label(), Common::Grip);
                        entry.enabled = self.spelling_panel.answer_enabled(answer);
                        entry
                    }),
            ))
        } else if self.choosing() {
            Some(Table::new([]))
        } else {
            match &self.modal {
                Some(Modal::Action { question, .. }) => {
                    Some(question.commands().map(|index| START + index as u32))
                }
                Some(Modal::Confirm(confirm)) => Some(
                    confirm
                        .question
                        .commands()
                        .map(|index| START + index as u32),
                ),
                Some(Modal::Name(prompt)) => Some(Table::new([
                    E::new(START, prompt.accept_label(), Common::Save)
                        .shortcut(Shortcut::named(Key::Enter).any_modifiers()),
                    E::new(START + 1, crate::messages::text("Cancel"), Common::Close)
                        .shortcut(Shortcut::named(Key::Escape).any_modifiers()),
                ])),
                None => None,
            }
        };
        if let Some(modal) = modal {
            for entry in &mut table.commands {
                entry.enabled = false;
            }
            table.commands.extend(modal.commands);
        }
        table
    }

    pub fn run_window_command(&mut self, action: u32) -> bool {
        if !self
            .window_commands()
            .get(action)
            .is_some_and(|entry| entry.enabled)
        {
            return false;
        }
        if let Some(movement) = seeddesk_app_documents::commands::ordering::movement(
            action,
            seeddesk_app_widgets::reorder::Axis::Horizontal,
            self.active,
            self.tabs.len(),
        ) {
            self.reorder_tab(movement);
            return true;
        }
        if let Some(index) =
            action.checked_sub(seeddesk_app_documents::commands::DOCUMENT_COMMAND_START)
        {
            if self.spelling_panel_open() {
                if let Some(answer) =
                    crate::spelling_panel::SpellingPanel::answers(self.spelling_state())
                        .get(index as usize)
                        .copied()
                {
                    self.spelling_answer(answer);
                    return true;
                }
                return false;
            }
            match self.modal.take() {
                Some(Modal::Action { question, action }) => {
                    if let question::Outcome::Answered(answer) = question.command(index as usize) {
                        self.answer_action(answer, action);
                    } else {
                        self.modal = Some(Modal::Action { question, action });
                        return false;
                    }
                }
                Some(Modal::Confirm(confirm)) => {
                    if let question::Outcome::Answered(answer) =
                        confirm.question.command(index as usize)
                    {
                        self.answer_confirmation(
                            answer,
                            &confirm.target,
                            confirm.deleting_local_note,
                        );
                    } else {
                        self.modal = Some(Modal::Confirm(confirm));
                        return false;
                    }
                }
                Some(Modal::Name(prompt)) => {
                    if index == 0 {
                        self.modal = Some(Modal::Name(prompt));
                        self.accept_name();
                    } else {
                        self.keep_waiting_tabs();
                    }
                }
                None => return false,
            }
            self.redraw = true;
            return true;
        }
        if let Some(asked) = seeddesk_app_documents::commands::find_action(action) {
            self.find_asked(asked);
            return true;
        }
        if let Some(command) = self
            .command_table()
            .commands
            .iter()
            .find(|entry| entry.action as u32 == action)
            .map(|entry| entry.action)
        {
            self.run_command(command);
            return true;
        }
        false
    }

    pub fn command_available(&self, command: Command) -> bool {
        command == Command::Help
            || (self.command_enabled(command) && !self.choosing() && self.modal.is_none())
    }
    pub fn command_on_toolbar(&self, command: Command) -> bool {
        self.toolbar_commands().contains(&command)
    }

    pub fn run_command(&mut self, command: Command) {
        if !self.command_enabled(command) {
            return;
        }
        match command {
            Command::SideBySide
            | Command::Wipe
            | Command::Blend
            | Command::Difference
            | Command::PreviousRegion
            | Command::NextRegion
            | Command::PictureBackground
            | Command::FitPicture
            | Command::ActualPixels => {
                if let Some(view) = self.picture_mut() {
                    view.command(command);
                    self.redraw = true;
                }
            }
            Command::PreviousDiffPart | Command::NextDiffPart => {
                if let Some(view) = self.picture_mut() {
                    view.command(command);
                    self.redraw = true;
                    return;
                }
                self.move_diff_page(command == Command::NextDiffPart)
            }
            Command::NextDifference | Command::PreviousDifference => {
                self.step_difference(command == Command::NextDifference);
            }
            Command::ShowMoreLines => {
                if let Some(line) = self.gap_at_caret() {
                    self.show_more_of_file(
                        line,
                        crate::app::snapshot::More::Lines(crate::context::STEP),
                    );
                }
            }
            Command::ShowWholeFile => {
                if let Some(line) = self.gap_at_caret().or_else(|| self.right_caret_line()) {
                    self.show_more_of_file(line, crate::app::snapshot::More::WholeFile);
                }
            }
            Command::OpenVersion => self.open_version_at_caret(),
            Command::CheckSpellingFile | Command::CheckSpellingSelection => {
                self.cancel_composition();
                self.drag = None;
                self.buttons.cancel();
                self.tab_reorder.cancel();
                self.find.give_keys(false);
                self.begin_spelling_review(command == Command::CheckSpellingSelection);
            }
            Command::ClearRecentFiles => self.clear_recent_files(),
            Command::DeleteLocalNote => {
                if let Some(record) = self.active_tab().map(|tab| tab.record.clone()) {
                    self.request_local_note_deletion(&record);
                }
            }
            Command::CancelLocalNoteDeletion => {
                self.cancel_local_note_deletion();
            }
            Command::ShowDifferences => self.show_differences(),
            Command::CompareWithLeft => self.compare_with_left(),
            Command::CompareWithRight => self.compare_with_right(),
            Command::CancelComparison => self.cancel_comparison_read(),
            Command::FocusReference => {
                if let Some(range) = self
                    .active_tab()
                    .and_then(|tab| tab.comparison.as_ref())
                    .map(|comparison| {
                        comparison
                            .left
                            .selection()
                            .unwrap_or(comparison.left.caret()..comparison.left.caret())
                    })
                {
                    self.select_reference(range);
                    self.ensure_reference_visible();
                }
            }
            Command::FocusDraft => {
                self.focus_draft();
                self.redraw = true;
            }
            Command::Help => {
                seeddesk_app_window::about::help(seeddesk_app_window::app_about!("icon.png"))
            }
            Command::Open => self.open_panel(),
            Command::Reload => self.reload_active(),
            Command::Save => self.save_active(false),
            Command::SaveAs => self.save_as_panel(),
            Command::Print => {
                if let Some(document) = crate::printing::document(self) {
                    self.print.open(document);
                }
            }
            Command::Rename => self.rename_panel(),
            Command::NewTab => self.new_local_tab(),
            Command::CloseTab => self.close_tab(self.active),
            Command::NextTab => {
                if !self.tabs.is_empty() {
                    self.select_tab((self.active + 1) % self.tabs.len());
                }
            }
            Command::PreviousTab => {
                if !self.tabs.is_empty() {
                    self.select_tab((self.active + self.tabs.len() - 1) % self.tabs.len());
                }
            }
            Command::NewWindow => self.effects.push(Effect::OpenWindow),
            // A rendered page shows what either of these two brings back.
            Command::Undo | Command::Redo if self.changes_blocked() => {}
            Command::Cut | Command::Paste if self.editing_blocked() => {}
            Command::Undo => self.step_history(Document::undo),
            Command::Redo => self.step_history(Document::redo),
            Command::Copy | Command::Cut => {
                // Every caret's selection is copied, one to a line, which is
                // what pasting at as many carets shares out again. A rendered
                // page copies the words selected on it.
                let selected = self
                    .active_tab()
                    .map(|tab| {
                        if let Some(view) =
                            tab.comparison.as_ref().filter(|view| view.reference_focus)
                        {
                            view.left.selected_text().unwrap_or_default().to_owned()
                        } else if tab.rendering() {
                            tab.page_selected_text().unwrap_or_default().to_owned()
                        } else {
                            tab.document.selected_texts().join("\n")
                        }
                    })
                    .filter(|text| !text.is_empty());
                if let Some(text) = selected {
                    if command == Command::Cut {
                        let tab = self.active_tab().unwrap();
                        let cut = PendingCut {
                            tab: tab.record.id.clone(),
                            revision: tab.document.version(),
                            selections: tab.document.selections(),
                        };
                        self.effects.push(Effect::CutClipboard { text, cut });
                    } else {
                        self.effects.push(Effect::OfferClipboard(text));
                    }
                }
            }
            Command::Paste => self.request_paste(),
            Command::SelectAll => {
                if let Some(tab) = self.active_tab_mut() {
                    if let Some(view) = tab.comparison.as_mut().filter(|view| view.reference_focus)
                    {
                        view.left.select_all();
                    } else if tab.rendering() {
                        let length = tab.page().map_or(0, |page| page.text.len());
                        tab.page_selection = Some((0, length));
                    } else {
                        tab.document.select_all();
                    }
                }
                self.redraw = true;
            }
            Command::Find => self.open_find(),
            Command::FindNext => self.find_step(Toward::Later),
            Command::FindPrevious => self.find_step(Toward::Earlier),
            Command::ToggleWrap => self.toggle_wrap(),
            Command::RenderMarkdown => self.toggle_markdown(),
            Command::ChooseSyntax => self.open_syntax_menu(),
            Command::ReplaceInFile => self.open_replace(false),
            Command::ReplaceInSelection => self.open_replace(true),
            Command::IndentLines => self.run_text_tool(text_tools::Tool::Indent),
            Command::UnindentLines => self.run_text_tool(text_tools::Tool::Unindent),
            Command::SortLines => self.run_text_tool(text_tools::Tool::Sort),
            Command::CountWordsInFile => self.run_text_tool(text_tools::Tool::CountFile),
            Command::CountWordsInSelection => {
                self.run_text_tool(text_tools::Tool::CountSelection);
            }
            Command::CancelTextOperation => self.cancel_text_command(),
            Command::GoToLine => self.go_to_line_panel(),
            Command::ReopenClosedTab => self.reopen_closed_tab(),
            Command::CloseOtherTabs | Command::CloseTabsToRight | Command::CopyPath => {
                if let Some(id) = self.active_tab().map(|tab| tab.record.id.clone()) {
                    self.run_tab_command(command, &id);
                }
            }
            Command::ToggleLineComment => self.run_text_tool(text_tools::Tool::Comment),
            Command::SelectNextOccurrence
            | Command::AddCaretAbove
            | Command::AddCaretBelow
            | Command::DuplicateLines
            | Command::DeleteLines
            | Command::MoveLinesUp
            | Command::MoveLinesDown => self.run_caret_command(command),
            Command::ZoomIn | Command::ZoomOut | Command::ResetZoom => self.zoom_text(command),
        }
    }

    /// Resolve an offer before changing the document it came from.
    pub fn clipboard_answered(&mut self, accepted: bool, cut: Option<PendingCut>) {
        if !accepted {
            self.report_trouble(if cut.is_some() {
                crate::messages::notice("Notepad could not put the selected text on the clipboard, so it was not cut. Try again.", &[])
            } else {
                crate::messages::notice("Notepad could not put the selected text on the clipboard.", &[])
            });
            return;
        }
        let Some(cut) = cut else {
            return;
        };
        if self.local_note_deletion_blocks(&cut.tab) {
            return;
        }
        if self.viewer() {
            return;
        }
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if tab.record.id != cut.tab
            || tab.snapshot.is_some()
            || tab.content_state != ContentState::Ready
            || tab.rendering()
            || tab.document.version() != cut.revision
            || tab.document.selections() != cut.selections
        {
            return;
        }
        tab.document.delete_selections();
        tab.touched(Instant::now());
        self.after_edit();
    }

    fn paste_destination(&self) -> Option<PasteDestination> {
        if self.choosing() {
            return None;
        }
        if self.spelling_panel_open() {
            return matches!(
                self.spelling_state(),
                crate::spelling::ReviewState::Issue(_)
            )
            .then(|| PasteDestination::Spelling(self.spelling_panel.replacement.inner.token()));
        }
        if matches!(self.modal, Some(Modal::Name(_))) {
            return Some(PasteDestination::NamePrompt(self.name_opening));
        }
        if self.modal.is_some() {
            return None;
        }
        if let Some(entry) = self.find.typing() {
            return Some(PasteDestination::FindBar(self.find_opening, entry));
        }
        if self.reference_has_focus() {
            return None;
        }
        self.active_tab()
            .map(|tab| PasteDestination::Document(tab.record.id.clone()))
    }

    fn request_paste(&mut self) {
        if let Some(destination) = self.paste_destination() {
            self.effects.push(Effect::RequestPaste(destination));
        }
    }

    /// A late read, including its failure, has authority only here.
    pub fn paste_visible(&self, destination: &PasteDestination) -> bool {
        if self.choosing() || self.print.active() {
            return false;
        }
        match destination {
            PasteDestination::Spelling(token) => {
                self.spelling_panel_open()
                    && matches!(
                        self.spelling_state(),
                        crate::spelling::ReviewState::Issue(_)
                    )
                    && *token == self.spelling_panel.replacement.inner.token()
            }
            PasteDestination::Document(id) => {
                !self.viewer()
                    && !self.spelling_panel_open()
                    && self.modal.is_none()
                    && !self.reference_has_focus()
                    && !self.local_note_deletion_blocks(id)
                    && !self.typing_in_find()
                    && self.active_tab().is_some_and(|tab| {
                        &tab.record.id == id && tab.snapshot.is_none() && !tab.rendering()
                    })
            }
            PasteDestination::FindBar(opening, entry) => {
                *opening == self.find_opening
                    && !self.spelling_panel_open()
                    && self.modal.is_none()
                    && self.find.typing() == Some(*entry)
            }
            PasteDestination::NamePrompt(opening) => {
                !self.spelling_panel_open()
                    && *opening == self.name_opening
                    && matches!(self.modal, Some(Modal::Name(_)))
            }
        }
    }

    pub fn accepts_text_drop(&self, layout: &Layout, x: f64, y: f64) -> bool {
        !self.viewer()
            && self.pending_text_drop.is_none()
            && !self.choosing()
            && self.modal.is_none()
            && !self.spelling_panel_open()
            && !self.print.active()
            && !self.reference_has_focus()
            && self.active_tab().is_some_and(|tab| {
                tab.content_state == ContentState::Ready
                    && tab.snapshot.is_none()
                    && !tab.rendering()
                    && !self.local_note_deletion_blocks(&tab.record.id)
            })
            && matches!(view::control_at(layout, x, y), Some(Control::Editor))
            && view::offset_at(self, layout, x, y).is_some()
    }
    pub fn admit_text_drop(&mut self, layout: &Layout, x: f64, y: f64) -> bool {
        if !self.accepts_text_drop(layout, x, y) {
            return false;
        }
        let Some(offset) = view::offset_at(self, layout, x, y) else {
            return false;
        };
        self.cancel_composition();
        self.find.give_keys(false);
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        tab.document.place_caret(offset, false);
        let origin = TextDropOrigin {
            id: tab.record.id.clone(),
            version: tab.document.version(),
            selection_revision: tab.document.selection_revision(),
            cursors: tab.document.cursors(),
        };
        self.pending_text_drop = Some(origin);
        self.redraw = true;
        true
    }
    pub fn cancel_text_drop(&mut self) {
        self.pending_text_drop = None;
    }
    pub fn finish_text_drop(&mut self, text: &str) -> bool {
        if self.viewer() {
            self.pending_text_drop = None;
            return false;
        }
        let Some(origin) = self.pending_text_drop.take() else {
            return false;
        };
        if !self.active_tab().is_some_and(|tab| {
            tab.record.id == origin.id
                && tab.document.version() == origin.version
                && tab.document.selection_revision() == origin.selection_revision
                && tab.document.cursors() == origin.cursors
                && tab.content_state == ContentState::Ready
                && tab.snapshot.is_none()
                && !tab.rendering()
        }) {
            self.report_trouble(crate::messages::notice("The document changed while the dropped text was arriving. Drop it again where you want it.", &[]));
            return false;
        }
        if self.choosing()
            || self.modal.is_some()
            || self.spelling_panel_open()
            || self.print.active()
            || self.reference_has_focus()
        {
            return false;
        }
        if self.local_note_deletion_blocks(&origin.id) {
            return false;
        }
        if text.is_empty() {
            return true;
        }
        let normalized = text.replace("\r\n", "\n");
        let tab = self.active_tab_mut().expect("validated text drop document");
        tab.document.insert_grouped(&normalized);
        tab.touched(Instant::now());
        self.after_edit();
        true
    }

    #[cfg(test)]
    pub(crate) fn paste_for_test(&mut self, text: &str) {
        if let Some(destination) = self.paste_destination() {
            self.pasted(&destination, text);
        }
    }

    pub fn pasted(&mut self, destination: &PasteDestination, text: &str) {
        if !self.paste_visible(destination) || text.is_empty() {
            return;
        }
        // Documents hold LF internally and restore their own endings when
        // saved. Normalize clipboard CRLF just as loading a file does,
        // preserving any carriage return that is not part of a CRLF pair.
        let normalized = text.replace("\r\n", "\n");
        let text = normalized.as_str();
        if self.choosing() {
            return;
        }
        if self.spelling_panel_open() {
            self.spelling_panel.replacement.insert(text);
            self.redraw = true;
            return;
        }
        if let Some(Modal::Name(prompt)) = self.modal.as_mut() {
            prompt.field.insert(text);
            self.redraw = true;
            return;
        }
        if let Some(field) = self.find.typed_field_mut() {
            field.insert(text);
            self.find_typed();
            return;
        }
        if self.editing_blocked() {
            return;
        }
        if let Some(tab) = self.active_tab_mut() {
            // As many lines as there are carets are shared out, one to each. One line break at
            // the end closes the last line; any more are empty lines of their own.
            let lines: Vec<String> = text
                .strip_suffix('\n')
                .unwrap_or(text)
                .split('\n')
                .map(str::to_owned)
                .collect();
            if tab.document.cursor_count() > 1 && lines.len() == tab.document.cursor_count() {
                tab.document.insert_each(&lines);
            } else {
                tab.document.insert_grouped(text);
            }
            tab.touched(Instant::now());
        }
        self.after_edit();
    }

    fn open_panel(&mut self) {
        if self.viewer() {
            return;
        }
        let start = self.browse_start();
        // Another window may have opened something since. Both places are
        // read again on their workers; File Explorer shows them meanwhile
        // as last read, or as still being read.
        self.recent.reread();
        self.ask_which_file(Purpose::Open, &start, "");
    }

    fn save_as_panel(&mut self) {
        let start = self.browse_start();
        // The panel opens in a directory and is given a name inside it, so
        // this is the file's own name rather than a whole path.
        let suggestion =
            self.active_tab()
                .map_or_else(String::new, |tab| match &tab.record.backing {
                    Backing::File { path } => path
                        .file_name()
                        .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
                    Backing::Local { .. } => {
                        format!("{}.txt", sanitized_file_name(&tab.record.title()))
                    }
                });
        self.ask_which_file(Purpose::Save, &start, &suggestion);
    }

    /// Ask File Explorer which file. One question at a time: the person
    /// answers the one File Explorer is showing, or closes it, first.
    fn ask_which_file(&mut self, purpose: Purpose, start: &Path, suggestion: &str) {
        if self.choosing() {
            self.report_trouble(crate::messages::notice(
                "File Explorer is already asking which file. Answer or close it first.",
                &[],
            ));
            return;
        }
        let question =
            crate::chooser::question(purpose, start, suggestion, &self.library, &self.recent);
        self.modal = None;
        let origin = purpose
            .names_a_file()
            .then(|| {
                self.active_tab()
                    .map(|tab| (tab.record.id.clone(), tab.document.version().document))
            })
            .flatten();
        let asked = if purpose == Purpose::Open {
            FileAsked::Selected(question.ask_selected())
        } else {
            FileAsked::Paths(question.ask())
        };
        self.asked = Some((purpose, origin, asked));
        self.redraw = true;
    }

    #[must_use]
    pub fn choosing(&self) -> bool {
        self.asked.is_some()
    }

    fn rename_panel(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if !tab.record.backing.is_local() {
            self.report_trouble(crate::messages::notice(
                "Only Notepad's own files are renamed here; use Save as… for a file on disk.",
                &[],
            ));
            return;
        }
        let name = tab.record.title();
        let target = tab.record.id.clone();
        let (title, detail) = name_words();
        self.name_opening = self.name_opening.wrapping_add(1);
        self.modal = Some(Modal::Name(Box::new(NamePrompt {
            title,
            detail,
            field: crate::field::TextField::new(name),
            target,
            close_after: false,
            complaint: None,
            complaint_notice: None,
            ask: Ask::Name,
        })));
        self.redraw = true;
    }

    fn browse_start(&self) -> PathBuf {
        self.active_tab()
            .and_then(|tab| match &tab.record.backing {
                Backing::File { path } => path.parent().map(Path::to_path_buf),
                Backing::Local { .. } => None,
            })
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    fn save_active(&mut self, closing: bool) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        match tab.record.backing.clone() {
            Backing::File { path } => {
                self.submit_file_save(
                    self.active,
                    &path,
                    closing,
                    crate::remote::writes_in_place(&path),
                );
            }
            Backing::Local { name, saved } => {
                let index = self.active;
                if self.tabs[index].content_state != ContentState::Ready {
                    return;
                }
                if self.admit_save(index, None).is_none() {
                    return;
                }
                // Saving a local file is what makes Notepad keep it: the copy
                // in the store stops being a scratch buffer and becomes the
                // permanent one, once its text and record are both stored.
                let title = name.unwrap_or_else(|| self.suggest_local_name(index));
                let tab = &self.tabs[index];
                let mut record = tab.record.clone();
                record.recovered = false;
                record.backing = Backing::Local {
                    name: Some(title.clone()),
                    saved: true,
                };
                record.modified = tab.draft().0;
                let revision = tab.document.version();
                self.request_protection(
                    index,
                    true,
                    Some(record),
                    AfterProtect::SaveLocal {
                        title,
                        was_saved: saved,
                        closing,
                        revision,
                    },
                );
                self.poll_store();
            }
        }
    }

    fn suggest_local_name(&self, index: usize) -> String {
        let first = self.tabs.get(index).and_then(|tab| {
            let document = &tab.document;
            crate::store::name_from((0..document.line_count()).map(|line| document.line(line)))
        });
        match first {
            Some(line) => line,
            None => {
                // The library as last read: naming never waits on storage.
                let taken = self
                    .library
                    .source()
                    .cached()
                    .place
                    .items
                    .into_iter()
                    .map(|item| item.label)
                    .chain(self.tabs.iter().map(|tab| tab.record.title()))
                    .collect::<Vec<_>>();
                let mut number = 1;
                loop {
                    let candidate = crate::messages::format(
                        "Notepad file {number}",
                        &[("number", &(number).to_string())],
                    );
                    if !taken.contains(&candidate) {
                        return candidate;
                    }
                    number += 1;
                }
            }
        }
    }

    /// Explicit startup state; no intent or snapshot is retained while saving
    /// is preparing or unavailable. Retry only follows a deliberate action.
    pub fn save_preparation_status(&self) -> Option<crate::messages::Notice> {
        use seeddesk_app_documents::document::save_order::Status;
        match self.save_order.status() {
            Status::Ready(_) => None,
            Status::Preparing => Some(crate::messages::notice(
                "Preparing file saving. Try Save again when preparation finishes.",
                &[],
            )),
            Status::Unavailable(error) => Some(crate::messages::detail(
                "File saving could not be prepared. Retry preparation before saving.",
                &[],
                error,
            )),
        }
    }
    pub fn retry_save_preparation(&mut self) -> bool {
        let started = self.save_order.retry();
        self.redraw = true;
        started
    }

    /// Take a save's place in the order of saves, binding the tab to its
    /// new file. Its protection is asked for separately.
    fn admit_save(&mut self, index: usize, path: Option<&Path>) -> Option<u64> {
        if self
            .tabs
            .get(index)
            .is_some_and(|tab| self.local_note_deletion_blocks(&tab.record.id))
        {
            return None;
        }
        let ticket = self.next_save_ticket.checked_add(1)?;
        self.next_save_ticket = ticket;
        let tab = self.tabs.get_mut(index)?;
        let bound = tab
            .failed_save
            .take()
            .map_or(tab.save_ticket, |failed| failed.restored);
        tab.save_ticket = ticket;
        tab.save_failure = None;
        if let Some(path) = path {
            // Only the oldest unanswered save's binding is kept: the ones
            // after it wrote nothing yet either.
            if tab.bound_before_save.is_none() {
                tab.bound_before_save = Some(Binding {
                    ticket: bound,
                    backing: tab.record.backing.clone(),
                    disk: tab.record.disk,
                });
            }
            tab.record.backing = Backing::File { path: path.into() };
            tab.record.disk = None;
        }
        tab.document.mark_unsaved();
        Some(ticket)
    }

    fn current_record(&self, index: usize) -> Record {
        let tab = &self.tabs[index];
        let mut record = tab.record.clone();
        let (left, draft) = tab.draft();
        record.modified = left || draft.is_modified();
        record
    }

    #[cfg(test)]
    fn begin_save(&mut self, index: usize, path: Option<&Path>) -> Option<u64> {
        let ticket = self.admit_save(index, path)?;
        let id = self.tabs[index].record.id.clone();
        let comparison =
            self.tabs[index].comparison.is_some() || self.tabs[index].recovery_authoritative;
        let record = self.current_record(index);
        self.request_protection(index, true, Some(record), AfterProtect::Nothing);
        self.poll_store();
        let index = self.tab_index(&id)?;
        if comparison && self.tab_safety(index) == Safety::Failed && !self.text_safe(index) {
            self.tabs[index].save_failure = Some(self.current_notice());
            return None;
        }
        Some(ticket)
    }

    fn submit_file_save(&mut self, index: usize, path: &Path, closing: bool, in_place: bool) {
        if self
            .tabs
            .get(index)
            .is_none_or(|tab| tab.content_state != ContentState::Ready)
        {
            return;
        }
        // Every save, in place on a server or replacing a local file, takes
        // its place in the session's order of saves to its file.
        let owner = match self.save_order.status() {
            seeddesk_app_documents::document::save_order::Status::Ready(owner) => Some(owner),
            seeddesk_app_documents::document::save_order::Status::Preparing
            | seeddesk_app_documents::document::save_order::Status::Unavailable(_) => {
                // Only this deliberate Save asks to retry failed startup.
                // Even immediate readiness cannot admit this refused save.
                self.retry_save_preparation();
                if let Some(notice) = self.save_preparation_status() {
                    self.report_trouble(notice);
                }
                return;
            }
        };
        // A local intent exists only after its native cohort lease is ready.
        let intent = seeddesk_app_documents::document::save_order::Intent::capture();
        let expected = {
            let tab = &self.tabs[index];
            let known = if matches!(&tab.record.backing, Backing::File { path: bound } if bound == path)
            {
                tab.comparison.as_ref().map(|comparison| comparison.right_disk).or(tab.record.disk).or_else(|| tab.bound_before_save.as_ref().and_then(|before| {
                    matches!(&before.backing, Backing::File { path: bound } if bound == path).then_some(before.disk).flatten()
                }))
            } else {
                None
            };
            known.map_or(crate::saves::Expected::Any, crate::saves::Expected::Known)
        };
        let Some(ticket) = self.admit_save(index, Some(path)) else {
            return;
        };
        let tab = &self.tabs[index];
        let publication = if tab.chosen_free.as_deref() == Some(path) {
            seeddesk_app_documents::document::save_order::Publication::New
        } else {
            seeddesk_app_documents::document::save_order::Publication::Replace
        };
        let job = crate::saves::Job {
            ticket,
            intent,
            owner,
            path: path.into(),
            id: tab.record.id.clone(),
            revision: tab.document.version(),
            text: std::sync::Arc::from(tab.document.text()),
            ending: tab.document.line_ending(),
            encoding: tab.document.encoding(),
            closing,
            _claim: self.store.save_claim(),
            in_place,
            publication,
            expected,
            access_consent: None,
        };
        self.queue_file_save(index, job);
    }

    fn queue_file_save(&mut self, index: usize, job: crate::saves::Job) {
        let id = self.tabs[index].record.id.clone();
        let comparison =
            self.tabs[index].comparison.is_some() || self.tabs[index].recovery_authoritative;
        let in_place = job.in_place;
        let record = self.current_record(index);
        if comparison {
            // A comparison is written only once its protection, bound to the
            // new file, is stored; the snapshot taken now is what is written.
            self.request_protection(index, true, Some(record), AfterProtect::Save(Box::new(job)));
            self.poll_store();
            if self
                .tab_index(&id)
                .is_none_or(|index| self.tabs[index].save_failure.is_some())
            {
                return;
            }
        } else {
            // An ordinary draft is written whatever the store is doing.
            self.request_protection(index, true, Some(record), AfterProtect::Nothing);
            self.saves.submit(job);
            self.poll_store();
        }
        self.report(if in_place {
            crate::messages::notice(
                "Saving the remote file… Your local draft is kept until the server answers.",
                &[],
            )
        } else {
            crate::messages::notice("Saving the file…", &[])
        });
    }

    #[cfg(test)]
    fn write_remote(&mut self, index: usize, path: &Path, closing: bool) {
        // Force the existing remote writer in controlled local fixtures only.
        self.submit_file_save(index, path, closing, true);
    }

    fn put_back_after_failed_save(&mut self, index: usize) -> Option<Record> {
        let tab = &mut self.tabs[index];
        let before = tab.bound_before_save.take()?;
        // Something else bound the tab meanwhile: that binding stands.
        let Backing::File { path: destination } = &tab.record.backing else {
            return None;
        };
        let destination = destination.clone();
        tab.record.backing = before.backing;
        tab.record.disk = before.disk;
        tab.failed_save = Some(FailedSave {
            destination,
            restored: before.ticket,
        });
        Some(self.current_record(index))
    }

    /// When an older save ticket writes path, that file now holds the tab's text; if a newer save
    /// fails (or already failed), roll back to path instead of any older binding.
    fn earlier_save_wrote(
        &mut self,
        index: usize,
        ticket: u64,
        path: &Path,
        signature: DiskSignature,
    ) -> bool {
        let tab = &mut self.tabs[index];
        let written = |ticket| Binding {
            ticket,
            backing: Backing::File { path: path.into() },
            disk: Some(signature),
        };
        if let Some(before) = tab.bound_before_save.as_mut() {
            if before.ticket < ticket {
                *before = written(ticket);
            }
            return false;
        }
        let Some(failed) = tab
            .failed_save
            .as_mut()
            .filter(|failed| failed.restored < ticket)
        else {
            return false;
        };
        failed.restored = ticket;
        let binding = written(ticket);
        tab.record.backing = binding.backing;
        tab.record.disk = binding.disk;
        self.recent.note(path);
        let record = self.current_record(index);
        self.request_protection(index, true, Some(record), AfterProtect::Nothing);
        let note = crate::messages::notice_arg(
            "An earlier save finished at {path}, so this tab now uses that file.",
            "path",
            path.display(),
            "An earlier save finished, so this tab now uses the file it wrote.",
        );
        let tab = &mut self.tabs[index];
        tab.recovery_notice = Some(note);
        if let Some(message) = earlier_save_summary(tab) {
            let id = tab.record.id.clone();
            self.report_trouble(message);
            self.status_projection = Some(StatusProjection::EarlierSave(id));
        }
        true
    }

    fn remote_answers(&mut self, now: Instant) {
        while let Some(answer) = self.remote.take() {
            self.remote_answer_at(answer, now);
        }
    }

    fn remote_answer(&mut self, answer: crate::remote::Answer) {
        self.remote_answer_at(answer, Instant::now());
    }

    fn remote_answer_at(&mut self, answer: crate::remote::Answer, now: Instant) {
        use crate::remote::{Answer, Read};
        let was_automatic = self.automatic_tabs;
        self.automatic_tabs = true;
        // One reply is reconciled without consulting a worker's schedule.
        'reply: {
            match answer {
                Answer::Question { job, problem } => self.ask_save_permission(job, problem),
                Answer::Write {
                    path,
                    id,
                    revision,
                    ticket,
                    closing,
                    result,
                } => {
                    let Some(index) = self.tabs.iter().position(|tab| tab.record.id == id) else {
                        break 'reply;
                    };
                    if let Ok(signature) = &result {
                        self.tabs[index].last_save_receipt =
                            Some((path.clone(), ticket, *signature));
                    }
                    if result.is_ok() && self.tabs[index].chosen_free.as_ref() == Some(&path) {
                        // The name holds this tab's own file now.
                        self.tabs[index].chosen_free = None;
                        self.tabs[index].created_free = Some((path.clone(), self.next_save_ticket));
                    }
                    if self.tabs[index].save_ticket != ticket {
                        if let Ok(signature) = &result {
                            if self.earlier_save_wrote(index, ticket, &path, *signature) {
                                break 'reply;
                            }
                        }
                        if matches!(&self.tabs[index].record.backing, Backing::File { path: current } if current == &path)
                        {
                            break 'reply;
                        }
                        let note = match result {
                            Ok(_) => crate::messages::notice_arg(
                                "An earlier save finished at {path} on its own. This tab keeps the newer destination.",
                                "path",
                                path.display(),
                                "An earlier save finished on its own. This tab keeps the newer destination.",
                            ),
                            Err(error) => {
                                self.withdraw_close();
                                crate::messages::context(
                                    "An earlier save failed ({error}). This tab keeps the newer destination.",
                                    &[],
                                    "error",
                                    error,
                                    "An earlier save failed. This tab keeps the newer destination.",
                                )
                            }
                        };
                        self.tabs[index].recovery_notice = Some(note);
                        if let Some(message) = earlier_save_summary(&self.tabs[index]) {
                            self.report_trouble(message);
                            self.status_projection = Some(StatusProjection::EarlierSave(id));
                        }
                        break 'reply;
                    }
                    match result {
                        Err(error) => {
                            self.withdraw_close();
                            self.tabs[index].document.mark_unsaved();
                            self.tabs[index].save_failure = Some(error.clone());
                            let record = self.put_back_after_failed_save(index);
                            self.request_protection(index, true, record, AfterProtect::Nothing);
                            self.report_trouble(error);
                        }
                        Ok(signature) => {
                            let tab = &mut self.tabs[index];
                            tab.bound_before_save = None;
                            let unchanged = tab.document.version() == revision;
                            if unchanged {
                                tab.document.mark_saved();
                            }
                            self.recent.note(&path);
                            tab.record.backing = Backing::File { path };
                            if let Some(comparison) = tab.comparison.as_mut() {
                                comparison.right_disk = signature;
                            }
                            tab.record.sync_document(
                                &tab.document,
                                Some(signature),
                                tab.document.is_modified(),
                            );
                            tab.disk_change = None;
                            let record = tab.record.clone();
                            self.request_protection(
                                index,
                                true,
                                Some(record.clone()),
                                AfterProtect::Nothing,
                            );
                            if unchanged {
                                self.report(crate::messages::notice_arg(
                                    "Saved {title}",
                                    "title",
                                    record.title(),
                                    "The file was saved.",
                                ));
                                if closing {
                                    if self.saves.has_tab(&id) {
                                        self.closing_tabs.insert(id);
                                    } else {
                                        self.close_tab_now(index);
                                    }
                                }
                            } else {
                                self.report(crate::messages::notice("The earlier text was saved. Your newer edits still need saving.", &[]));
                            }
                        }
                    }
                }
                Answer::Unchanged { path, id } => {
                    if let Some(index) = self.tabs.iter().position(|tab| tab.record.id == id) {
                        self.disk_answers_again(index, &path);
                    }
                }
                Answer::Read {
                    path,
                    intent: Read::Open,
                    result,
                } => {
                    let focus = self.remote_opens.remove(&path).flatten();
                    if !self.tabs.iter().any(|tab| matches!(&tab.record.backing, Backing::File { path: open } if open == &path)) {
                        self.finish_local_open(path, result.map(|(text, signature)| (text.document(), signature)), focus);
                    }
                }
                Answer::Read {
                    path,
                    intent,
                    result,
                } => {
                    let (id, revision, fence) = match intent {
                        Read::Poll { id } => (id, None, None),
                        Read::Reload {
                            id,
                            revision,
                            request,
                            save_ticket,
                        } => (id, Some(revision), Some((request, save_ticket))),
                        Read::Open => unreachable!(),
                    };
                    let Some(index) = self.tabs.iter().position(|tab| tab.record.id == id && matches!(&tab.record.backing, Backing::File { path: open } if open == &path)) else { break 'reply; };
                    let tab = &self.tabs[index];
                    if fence.is_some_and(|(request, save_ticket)| {
                        request != tab.comparison_request || save_ticket != tab.save_ticket
                    }) {
                        break 'reply;
                    }
                    if result.is_ok() {
                        self.disk_answers_again(index, &path);
                    }
                    let tab = &mut self.tabs[index];
                    // The window asked for a reload itself and shows how it went. A look of its
                    // own is news only when something came of it.
                    self.redraw |= fence.is_some();
                    match result {
                        // Looked at again at the pace of any file that cannot be read, rather
                        // than asking a server that does not answer every second.
                        Err(error) if fence.is_none() => {
                            if tab.content_state == ContentState::Loading {
                                let notice = crate::messages::context("Loading this tab's text: {error}. Notepad will retry; you can also choose Retry.", &[], "error", error.clone(), "This tab's text could not be loaded. Notepad will retry; you can also choose Retry.");
                                self.redraw |= tab.recovery_notice.as_ref() != Some(&notice);
                                tab.recovery_notice = Some(notice);
                            }
                            self.disk_answer(
                                index,
                                &path,
                                crate::disk::Outcome::failure(error, true),
                                now,
                            );
                        }
                        Err(error) => {
                            if tab.content_state == ContentState::Loading {
                                tab.recovery_notice = Some(crate::messages::context("Loading this tab's text: {error}. Notepad will retry; you can also choose Retry.", &[], "error", error.clone(), "This tab's text could not be loaded. Notepad will retry; you can also choose Retry."));
                            }
                            tab.disk_change = Some(DiskChange {
                                kind: DiskKind::Changed,
                                message: error,
                                reloadable: false,
                                signature: None,
                            });
                        }
                        Ok((text, signature)) => {
                            if tab.content_state == ContentState::Loading {
                                fill_missing_tab(tab, text.document(), signature);
                                if tab.content_state == ContentState::Ready {
                                    self.request_protection(
                                        index,
                                        true,
                                        None,
                                        AfterProtect::Nothing,
                                    );
                                }
                                self.redraw = true;
                                break 'reply;
                            }
                            if tab.content_state != ContentState::Ready {
                                break 'reply;
                            }
                            if revision.is_some_and(|revision| revision == tab.document.revision())
                            {
                                self.finish_reload(index, text.document(), signature);
                            } else if revision.is_some() {
                                self.report_trouble(crate::messages::notice("You edited this draft while the remote reload was waiting. Your edits were kept; choose Reload again if you still want the remote copy.", &[]));
                            } else if tab.document.encoding() == text.encoding
                                && tab.document.file_text() == text
                            {
                                tab.record.disk = Some(signature);
                                self.redraw |= tab.disk_change.take().is_some();
                            } else if tab
                                .record
                                .disk
                                .is_some_and(|known| known.hash == signature.hash)
                            {
                                tab.record.disk = Some(signature);
                            } else {
                                let change = DiskChange {
                                    kind: DiskKind::Changed,
                                    message: if tab.document.is_modified() {
                                        crate::messages::notice("The remote file changed. Reloading replaces your newer edits; Undo brings them back.", &[])
                                    } else {
                                        crate::messages::notice(
                                            "The remote file changed. Reload to read it.",
                                            &[],
                                        )
                                    },
                                    reloadable: true,
                                    signature: Some(signature),
                                };
                                self.redraw |= tab.disk_change.as_ref() != Some(&change);
                                tab.disk_change = Some(change);
                            }
                        }
                    }
                }
            }
        }
        self.automatic_tabs = was_automatic;
        self.poll_store();
        self.sync_tabs(false);
    }

    fn write_file(&mut self, index: usize, path: &Path) {
        self.submit_file_save(index, path, false, crate::remote::writes_in_place(path));
    }

    #[cfg(test)]
    pub(crate) fn finish_saves_for_test(&mut self) {
        while self.saves.busy() {
            let paths = self.saves.paths();
            for path in paths {
                if let Some(answer) = self.saves.complete(&path) {
                    self.remote_answer(answer);
                }
            }
            while let Some(answer) = self.saves.take() {
                self.remote_answer(answer);
            }
        }
        self.finish_pending_tab_closes();
    }

    fn finish_pending_tab_closes(&mut self) {
        let ids: Vec<_> = self
            .closing_tabs
            .iter()
            .filter(|id| {
                !self.local_note_deletion_blocks(id)
                    && !self.saves.has_tab(id)
                    && self.tab_index(id).is_none_or(|index| {
                        let tab = &self.tabs[index];
                        !self.authoring.pending_edits(id, tab.authoring_request)
                            && tab.protecting.is_none()
                            && tab.protect_next.is_none()
                            && tab.transition.is_none()
                    })
            })
            .cloned()
            .collect();
        for id in ids {
            let index = self.tab_index(&id);
            // One question at a time: a tab that has to ask waits for the panel that is open.
            if self.modal.is_some()
                && index.is_some_and(|index| {
                    let tab = &self.tabs[index];
                    tab.close_needs_asking()
                        || (tab.record.backing.survives_close() && !self.text_safe(index))
                })
            {
                continue;
            }
            self.closing_tabs.remove(&id);
            if let Some(index) = index {
                self.close_tab(index);
            }
        }
    }

    /// All open callers enter here; reads run one at a time, in admission order.
    pub fn open_path(&mut self, path: &Path) {
        self.note_input();
        self.begin_open_requests();
        self.admit_open(path, true);
        self.start_next_open();
    }

    /// The first dropped file takes focus. Later files become background tabs.
    pub fn open_paths(&mut self, paths: Vec<PathBuf>) {
        self.open_paths_with_front(&paths, Some(0));
    }

    pub fn open_paths_with_front(&mut self, paths: &[PathBuf], front: Option<usize>) {
        self.note_input();
        self.begin_open_requests();
        for (index, path) in paths.iter().enumerate() {
            self.admit_open(path, Some(index) == front);
        }
        self.start_next_open();
    }

    /// Forget what could not be opened earlier, unless files asked for with it are still opening.
    fn begin_open_requests(&mut self) {
        if self.local_open.is_none() && self.local_queue.is_empty() && self.remote_opens.is_empty()
        {
            self.open_failures.clear();
        }
    }

    fn opening_status(&mut self, message: impl Into<crate::messages::Notice>) {
        if self.open_failures.is_empty() {
            self.report(message);
        } else {
            self.report_trouble(self.open_failure_summary());
            self.status_projection = Some(StatusProjection::OpenFailures);
        }
    }

    fn open_failure_summary(&self) -> String {
        let count = self.open_failures.len();
        let mut summary = crate::messages::plural(
            "open.failures",
            count as u64,
            &[("count", &seeddesk_app_services::regional::integer(count))],
        );
        for (path, reason) in &self.open_failures {
            // Paths and arbitrary external details have no formatter size limit.
            summary.push_str(&format!("\n\n{}:\n{}", path.display(), reason.render()));
        }
        summary
    }

    fn open_failed(&mut self, path: PathBuf, reason: crate::messages::Notice) {
        self.open_failures.push((path, reason));
        self.opening_status("");
        self.stay_open_empty();
    }

    fn admit_open(&mut self, path: &Path, foreground: bool) {
        self.admit_opened(path, foreground, None);
    }

    fn admit_opened(&mut self, path: &Path, foreground: bool, selected: Option<std::fs::File>) {
        let focus = foreground.then_some(self.focus_intent);
        if let Some(index) = self.tabs.iter().position(
            |tab| matches!(&tab.record.backing, Backing::File { path: open } if open == path),
        ) {
            if focus.is_some() {
                self.select_tab(index);
            }
            self.opening_status(crate::messages::notice_arg(
                "{path} is already open here",
                "path",
                path.display(),
                "The file is already open here.",
            ));
            return;
        }
        // A file read already and waiting for its text to be stored.
        if self
            .store_waits
            .values()
            .any(|wait| matches!(wait, StoreWait::Opened { path: opening, .. } if opening == path))
        {
            return;
        }
        if let Some(open) = self.local_open.as_mut().filter(|open| open.path == path) {
            if focus.is_some() {
                open.focus = focus;
            }
            return;
        }
        if let Some(open) = self.local_queue.iter_mut().find(|open| open.path == path) {
            if focus.is_some() {
                open.focus = focus;
            }
            return;
        }
        if let Some(open) = self.remote_opens.get_mut(path) {
            if focus.is_some() {
                *open = focus;
            }
            return;
        }
        if selected.is_none() && crate::remote::is_remote(path) {
            if self.remote.submit(crate::remote::Job::Read {
                shown: self.shown(None),
                free: self.stated_free(),
                path: path.into(),
                seen: None,
                wake: self.wake.clone(),
                intent: crate::remote::Read::Open,
            }) {
                self.remote_opens.insert(path.into(), focus);
                self.opening_status(crate::messages::notice("Opening the remote file…", &[]));
            } else {
                self.open_failed(
                    path.into(),
                    crate::messages::notice(
                        "Another remote file request is still running. Try again when it finishes.",
                        &[],
                    ),
                );
            }
        } else {
            self.local_queue.push_back(OpenRequest {
                path: path.into(),
                focus,
                selected,
            });
        }
    }

    fn start_next_open(&mut self) {
        while self.local_open.is_none() {
            let Some(OpenRequest {
                path,
                focus,
                selected,
            }) = self.local_queue.pop_front()
            else {
                break;
            };
            let reading = path.clone();
            #[cfg(test)]
            if self.open_start_failure.as_ref() == Some(&path) {
                self.open_failed(
                    path,
                    crate::messages::notice("The file reader could not start", &[]),
                );
                continue;
            }
            let shown = self.shown(None);
            let free = self.stated_free();
            match seeddesk_app_storage::saved::OperationTask::start(
                move || {
                    let result = stated(free, || match selected {
                        Some(file) => read_opened_text_file(&reading, file, shown),
                        None => read_text_file(&reading, shown),
                    });
                    Ok(result.map(|(text, signature)| (text.document(), signature)))
                },
                self.wake.ringer(),
            ) {
                Ok(task) => {
                    self.local_open = Some(LocalOpen { path, task, focus });
                    self.opening_status(crate::messages::notice("Opening the file…", &[]));
                }
                Err(error) => self.open_failed(path, error.into()),
            }
        }
    }

    fn finish_local_open(
        &mut self,
        path: PathBuf,
        result: Result<(Document, DiskSignature), crate::messages::Notice>,
        focus: Option<u64>,
    ) {
        match result {
            Err(error) => {
                if !crate::remote::is_remote(&path) && !path.exists() {
                    self.recent.forget(&path);
                }
                self.open_failed(path.clone(), error);
            }
            Ok((document, signature)) => {
                let ticket =
                    self.store
                        .submit(StoreCommand::OpenFile(crate::persistence::OpenFile {
                            path: path.clone(),
                            signature,
                            ending: document.line_ending(),
                            encoding: document.encoding(),
                            text: std::sync::Arc::from(document.text()),
                        }));
                self.store_waits.insert(
                    ticket,
                    StoreWait::Opened {
                        path,
                        document: Box::new(document),
                        focus,
                    },
                );
                self.poll_store();
            }
        }
    }

    fn opened_file(
        &mut self,
        path: PathBuf,
        document: Document,
        focus: Option<u64>,
        result: crate::store::Result<(Record, Option<crate::messages::Notice>)>,
    ) {
        match result {
            Ok((record, complaint)) => {
                self.closed_tabs.forget_file(&path);
                let mut tab = Tab::new(record, document);
                tab.recorded = complaint.is_none();
                if let Some(error) = &complaint {
                    tab.stored_revision = None;
                    tab.recovery_notice = Some(crate::messages::context("This tab is not protected against a crash: {error}. It will not be restored after a crash.", &[], "error", error.clone(), "This tab is not protected against a crash. It will not be restored after a crash."));
                    // Protection is retried like any other failed
                    // attempt: on its own pace, or now with Retry.
                    let now = Instant::now();
                    tab.protection_failure = Some(ProtectionFailure {
                        failures: 1,
                        since: now,
                        reason: error.clone(),
                        next_retry: now + retry_cadence().retry_after(1),
                        text_safe: false,
                    });
                }
                let id = tab.record.id.clone();
                self.tabs.push(tab);
                self.sync_tabs(false);
                if focus == Some(self.focus_intent) {
                    if self.shown_tabs.iter().any(|tab| tab.id == id) {
                        self.select_tab(self.tabs.len() - 1);
                    } else {
                        self.pending_focus = Some((id, self.focus_intent));
                    }
                }
                self.recent.note(&path);
                if let Some(error) = complaint {
                    self.report_trouble(crate::messages::with_detail(crate::messages::context("The file was opened, but it is not protected against a crash: {error}. It will not be restored after a crash.", &[], "error", error.clone(), "The file was opened without crash protection. It will not be restored after a crash."), path.display().to_string()));
                    if !self.open_failures.is_empty() {
                        self.opening_status("");
                    }
                } else {
                    self.opening_status(crate::messages::notice_arg(
                        "Opened {path}",
                        "path",
                        path.display(),
                        "The file was opened.",
                    ));
                }
            }
            Err(error) => self.open_failed(path, error),
        }
    }

    #[cfg(test)]
    pub(crate) fn finish_open_for_test(&mut self) {
        if let Some(LocalOpen { path, task, focus }) = self.local_open.take() {
            self.finish_local_open(
                path,
                task.finish_for_test()
                    .unwrap_or_else(|error| Err(error.into())),
                focus,
            );
            self.start_next_open();
        }
    }

    pub fn open_library(&mut self, id: &str) {
        let ticket = self.store.submit(StoreCommand::Reopen(id.to_owned()));
        self.store_waits.insert(ticket, StoreWait::Reopen);
        self.poll_store();
    }

    /// Ask the store for every tab whose text it does not have yet. Answers
    /// whether every tab is protected with what has already come back: a
    /// store on its own worker answers later, and the tabs say so meanwhile.
    pub fn flush(&mut self, force: bool) -> bool {
        for index in 0..self.tabs.len() {
            self.request_protection(index, force, None, AfterProtect::Nothing);
        }
        self.poll_store();
        (0..self.tabs.len()).all(|index| self.tab_safety(index) == Safety::Safe)
    }

    pub fn request_close(&mut self) -> bool {
        if !self.closing_window {
            self.close_print = Some(PrintAtClose {
                latest: self.print.submission_ticket(),
                pending: self.print.submission_pending(),
            });
            self.closing_window = true;
            self.close_protection = false;
        }
        if !self.print_allows_pending_close() {
            return false;
        }
        if self.local_note_deletion_is_deleting()
            || self.saves.busy()
            || self.tabs.iter().any(|tab| {
                self.authoring
                    .pending_edits(&tab.record.id, tab.authoring_request)
            })
        {
            return false;
        }
        // Every tab is protected once more on the way out, and the window
        // waits for the store to say so, usable all the while.
        if !self.close_protection {
            self.close_protection = true;
            self.flush(true);
        } else {
            for index in 0..self.tabs.len() {
                if self.tab_safety(index) == Safety::Stale {
                    self.request_protection(index, false, None, AfterProtect::Nothing);
                }
            }
            self.poll_store();
        }
        let safety: Vec<_> = (0..self.tabs.len())
            .map(|index| self.tab_safety(index))
            .collect();
        if self.store.busy()
            || safety
                .iter()
                .any(|safety| *safety != Safety::Safe && *safety != Safety::Failed)
        {
            return false;
        }
        self.withdraw_close();
        if safety.iter().all(|safety| *safety == Safety::Safe) {
            return true;
        }
        let reason = self
            .tabs
            .iter()
            .find_map(|tab| {
                tab.protection_failure
                    .as_ref()
                    .map(|failure| failure.reason.clone())
            })
            .unwrap_or_else(|| self.current_notice());
        self.report_trouble(crate::messages::context(
            "Cannot close: {reason}. Fix this and close again to retry.",
            &[],
            "reason",
            reason,
            "The window cannot close. Fix the problem and close again to retry.",
        ));
        false
    }

    fn print_allows_pending_close(&mut self) -> bool {
        use seeddesk_app_documents::printing::SubmissionOutcome;
        let Some(observed) = self.close_print else {
            return false;
        };
        if self.print.submission_ticket() != observed.latest {
            // A newer deliberate Print owns its result, even if it has already
            // settled by this poll. The older Close no longer has authority.
            self.withdraw_close();
            return false;
        }
        let Some(pending) = observed.pending else {
            return true;
        };
        let Some(receipt) = self
            .print
            .submission_receipt()
            .filter(|receipt| receipt.ticket == pending)
        else {
            return false;
        };
        match &receipt.outcome {
            SubmissionOutcome::Accepted { .. } | SubmissionOutcome::SavedPdf { .. } => true,
            SubmissionOutcome::Failed { .. } | SubmissionOutcome::SupersededPdf { .. } => {
                // Keep the exact final failure visible. A later explicit Close
                // may proceed after the person has dealt with that result.
                self.withdraw_close();
                false
            }
        }
    }

    /// The window stays open after all: something came up that the person has to see or answer.
    /// Closing it again is a new decision.
    fn withdraw_close(&mut self) {
        self.closing_window = false;
        self.close_print = None;
        self.close_protection = false;
    }

    /// Whether a window asked to close earlier closes now. It never closes over a question.
    pub fn close_ready(&mut self) -> bool {
        self.closing_window
            && self.modal.is_none()
            && self.save_questions.is_empty()
            && self.request_close()
    }

    /// Whether this temporary window lost its last tab and nothing is on its
    /// way into it. A file still opening, and a print the person has yet to
    /// see the end of, keep it open.
    pub fn closes_itself(&self) -> bool {
        self.emptied
            && self.tabs.is_empty()
            && !self.print.active()
            && !self.store.busy()
            && self.store_waits.is_empty()
            && self.local_open.is_none()
            && self.local_queue.is_empty()
            && self.remote_opens.is_empty()
    }

    pub(crate) fn opening(&self) -> bool {
        self.local_open.is_some()
            || !self.local_queue.is_empty()
            || !self.remote_opens.is_empty()
            || self
                .store_waits
                .values()
                .any(|wait| matches!(wait, StoreWait::Opened { .. }))
    }

    /// What arrived after the last tab closed could not be shown: the window
    /// stays to say so.
    pub(crate) fn stay_open_empty(&mut self) {
        self.emptied = false;
    }

    /// Whether the store has this tab's current text, as far as its outcomes
    /// have said. Record bookkeeping alone failing still leaves an ordinary
    /// draft's text safe; a comparison is safe only with both.
    fn tab_safety(&self, index: usize) -> Safety {
        let Some(tab) = self.tabs.get(index) else {
            return Safety::Safe;
        };
        if tab.protecting.is_some() || tab.protect_next.is_some() || tab.transition.is_some() {
            return Safety::Pending;
        }
        if tab.snapshot.is_some()
            || self.local_note_deletion_blocks(&tab.record.id)
            || tab.content_state != ContentState::Ready
        {
            return Safety::Safe;
        }
        if tab.protection_failure.is_some() {
            return Safety::Failed;
        }
        let (left, draft) = tab.draft();
        if tab.stored_revision == Some((left, draft.revision()))
            && tab.stored_comparison == tab.comparison_key()
            && !(tab.recovery_authoritative && !left)
        {
            Safety::Safe
        } else {
            Safety::Stale
        }
    }

    /// Whether this tab's text, at least, is in the store.
    fn text_safe(&self, index: usize) -> bool {
        match self.tab_safety(index) {
            Safety::Safe => true,
            Safety::Failed => self.tabs[index]
                .protection_failure
                .as_ref()
                .is_some_and(|failure| failure.text_safe),
            Safety::Pending | Safety::Stale => false,
        }
    }

    #[cfg(test)]
    fn flush_tab(&mut self, index: usize, force: bool) -> bool {
        self.request_protection(index, force, None, AfterProtect::Nothing);
        self.poll_store();
        self.text_safe(index)
    }

    fn protection_failed(
        &mut self,
        index: usize,
        now: Instant,
        reason: crate::messages::Notice,
        text_safe: bool,
    ) {
        let tab = &mut self.tabs[index];
        let first = tab.protection_failure.is_none();
        let failures = tab
            .protection_failure
            .as_ref()
            .map_or(1, |failure| failure.failures.saturating_add(1));
        let since = tab
            .protection_failure
            .as_ref()
            .map_or(now, |failure| failure.since);
        tab.protection_failure = Some(ProtectionFailure {
            failures,
            since,
            reason: reason.clone(),
            next_retry: now + retry_cadence().retry_after(failures),
            text_safe,
        });
        if first {
            self.report_trouble(reason);
        }
        self.redraw = true;
    }

    /// Try the active tab's failed save again, to the destination it failed
    /// to write: a failed Save as never turns into a save over the file the
    /// tab went back to.
    fn retry_failed_save(&mut self) {
        match self
            .active_tab()
            .and_then(Tab::failed_save_destination)
            .map(Path::to_path_buf)
        {
            Some(destination) => self.write_file(self.active, &destination),
            None => self.run_command(Command::Save),
        }
    }

    pub fn retry_protection(&mut self) {
        self.request_protection(self.active, true, None, AfterProtect::Nothing);
        self.poll_store();
    }

    /// Submits store protection in recovery dependency order; if a protection is already in flight
    /// for the tab, coalesces to only the newest queued request while never dropping an
    /// AfterProtect action.
    fn request_protection(
        &mut self,
        index: usize,
        force: bool,
        record: Option<Record>,
        then: AfterProtect,
    ) {
        let blocked = self
            .tabs
            .get(index)
            .is_some_and(|tab| self.local_note_deletion_blocks(&tab.record.id));
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if tab.protecting.is_some() || tab.transition.is_some() {
            let (was_forced, was_record, was_then) =
                tab.protect_next
                    .take()
                    .unwrap_or((false, None, AfterProtect::Nothing));
            let then = if matches!(then, AfterProtect::Nothing) {
                was_then
            } else {
                then
            };
            tab.protect_next = Some((force || was_forced, record.or(was_record), then));
            return;
        }
        let (force, record, then) =
            if let Some((was_forced, was_record, was_then)) = tab.protect_next.take() {
                (
                    force || was_forced,
                    record.or(was_record),
                    if matches!(then, AfterProtect::Nothing) {
                        was_then
                    } else {
                        then
                    },
                )
            } else {
                (force, record, then)
            };
        let (left, draft) = tab.draft();
        let revision = (left, draft.revision());
        if tab.snapshot.is_some() || blocked || tab.content_state != ContentState::Ready {
            // This text is not the tab's to store; a record asked for still is.
            let Some(record) = record else {
                return;
            };
            let id = tab.record.id.clone();
            let wait = ProtectWait {
                id: id.clone(),
                revision: None,
                comparison_key: tab.comparison_key(),
                snapshot_key: (revision, tab.comparison_key()),
                modified: record.modified,
                snapshot_needed: false,
                asked: Protected {
                    record: true,
                    ..Protected::default()
                },
                then,
            };
            let ticket = self.store.submit(StoreCommand::Protect(Protection {
                id,
                recovery: None,
                content: None,
                record: Some(record),
                remove_recovery: false,
            }));
            self.tabs[index].protecting = Some(ticket);
            self.store_waits
                .insert(ticket, StoreWait::Protect(Box::new(wait)));
            return;
        }
        let comparison_key = tab.comparison_key();
        let snapshot_needed = tab.recovery_authoritative
            || (!tab.record.backing.is_local() && draft.is_modified() && !tab.record.modified)
            || (left && tab.document.is_modified());
        let modified = record
            .as_ref()
            .map_or(left || draft.is_modified(), |record| record.modified);
        let failing = tab.protection_failure.is_some();
        let snapshot_key = (revision, comparison_key.clone());
        let recovery = (snapshot_needed
            && (tab.stored_snapshot.as_ref() != Some(&snapshot_key) || (force && !failing)))
            .then(|| tab.recovery());
        let content = (tab.stored_revision != Some(revision) || (force && !failing))
            .then(|| std::sync::Arc::<str>::from(draft.text()));
        let record = record.or_else(|| {
            (tab.record.modified != modified || !tab.recorded || snapshot_needed).then(|| {
                let mut record = tab.record.clone();
                record.modified = modified;
                record
            })
        });
        let remove_recovery =
            (tab.recovery_authoritative || recovery.is_some()) && tab.comparison.is_none();
        let protection = Protection {
            id: tab.record.id.clone(),
            recovery,
            content,
            record,
            remove_recovery,
        };
        let asked = Protected {
            recovery: protection.recovery.is_some(),
            content: protection.content.is_some(),
            record: protection.record.is_some(),
            removed: protection.remove_recovery,
            failure: None,
        };
        tab.last_edit = None;
        let wait = ProtectWait {
            id: protection.id.clone(),
            revision: Some(revision),
            comparison_key,
            snapshot_key,
            modified,
            snapshot_needed,
            asked,
            then,
        };
        if !(wait.asked.recovery || wait.asked.content || wait.asked.record || wait.asked.removed) {
            self.protected(wait, Protected::default(), Instant::now());
            return;
        }
        let ticket = self.store.submit(StoreCommand::Protect(protection));
        self.tabs[index].protecting = Some(ticket);
        self.store_waits
            .insert(ticket, StoreWait::Protect(Box::new(wait)));
    }

    fn protected(&mut self, wait: ProtectWait, done: Protected, now: Instant) {
        let Some(index) = self.tab_index(&wait.id) else {
            return;
        };
        self.tabs[index].protecting = None;
        let failure = self.apply_protection(index, &wait, done, now);
        let id = wait.id;
        self.after_protection(index, wait.then, failure);
        if let Some(index) = self.tab_index(&id) {
            if let Some((force, record, then)) = self.tabs[index].protect_next.take() {
                self.request_protection(index, force, record, then);
            }
        }
        self.redraw = true;
    }

    /// Note which steps reached the store, exactly for the revision they
    /// were taken from; anything newer stays to be stored. Answers the first
    /// failure and whether the text was safe despite it.
    fn apply_protection(
        &mut self,
        index: usize,
        wait: &ProtectWait,
        done: Protected,
        now: Instant,
    ) -> Option<(crate::messages::Notice, bool)> {
        let reason = done.failure.clone().unwrap_or_else(|| {
            crate::messages::notice("This tab's text could not be stored.", &[])
        });
        let tab = &mut self.tabs[index];
        if done.recovery {
            tab.stored_snapshot = Some(wait.snapshot_key.clone());
            tab.recovery_authoritative = true;
        }
        let failed_at =
            if (wait.asked.recovery && !done.recovery) || (wait.asked.content && !done.content) {
                Some(false)
            } else {
                if let Some(revision) = wait.revision {
                    tab.stored_revision = Some(revision);
                }
                if done.record {
                    tab.record.modified = wait.modified;
                    if !tab.recorded {
                        tab.recovery_notice = None;
                    }
                    tab.recorded = true;
                }
                if wait.asked.record && !done.record {
                    Some(!wait.snapshot_needed || done.recovery)
                } else {
                    if done.removed {
                        tab.recovery_authoritative = false;
                        tab.stored_snapshot = None;
                    }
                    (wait.asked.removed && !done.removed).then_some(true)
                }
            };
        if let Some(text_safe) = failed_at {
            self.protection_failed(index, now, reason.clone(), text_safe);
            return Some((reason, text_safe));
        }
        let tab = &mut self.tabs[index];
        tab.stored_comparison = wait.comparison_key.clone();
        tab.protection_failure = None;
        None
    }

    fn after_protection(
        &mut self,
        index: usize,
        then: AfterProtect,
        failure: Option<(crate::messages::Notice, bool)>,
    ) {
        match then {
            AfterProtect::Nothing => {}
            AfterProtect::Save(mut job) => match failure {
                Some((reason, false)) => {
                    self.withdraw_close();
                    self.tabs[index].save_failure = Some(reason);
                    if self.tabs[index].save_ticket == job.ticket {
                        if let Some(record) = self.put_back_after_failed_save(index) {
                            self.request_protection(
                                index,
                                true,
                                Some(record),
                                AfterProtect::Nothing,
                            );
                        }
                    }
                }
                Some((_, true)) | None => {
                    if let Some((path, ticket, signature)) = &self.tabs[index].last_save_receipt {
                        if path == &job.path && *ticket < job.ticket {
                            job.expected = crate::saves::Expected::Known(*signature);
                        }
                    }
                    // Captured to create a free name this tab's own save has
                    // created since: it replaces that file instead.
                    if matches!(&self.tabs[index].created_free, Some((path, captured)) if *path == job.path && job.ticket <= *captured)
                    {
                        job.publication =
                            seeddesk_app_documents::document::save_order::Publication::Replace;
                    }
                    self.saves.submit(*job)
                }
            },
            AfterProtect::SaveLocal {
                title,
                was_saved,
                closing,
                revision,
            } => {
                if let Some((reason, _)) = &failure {
                    self.withdraw_close();
                    self.tabs[index].save_failure = Some(reason.clone());
                    self.tabs[index].document.mark_unsaved();
                    return;
                }
                let tab = &mut self.tabs[index];
                tab.record.recovered = false;
                tab.record.backing = Backing::Local {
                    name: Some(title.clone()),
                    saved: true,
                };
                if tab.document.version() == revision {
                    tab.document.mark_saved();
                }
                let (left, draft) = tab.draft();
                tab.record.modified = left || draft.is_modified();
                // Explicit Save is complete only when text and its record
                // both reached the store; every failure above leaves it open.
                if failure.is_none() {
                    let (key, heading) = if was_saved {
                        ("Saved {title}", "The file was saved.")
                    } else {
                        (
                            "Kept {title} as a Notepad file",
                            "The text was kept as a Notepad file.",
                        )
                    };
                    self.report(crate::messages::notice_arg(key, "title", &title, heading));
                }
                if closing {
                    self.close_tab_now(index);
                }
            }
            AfterProtect::Rename { name, close_after } => {
                let target = self.tabs[index].record.id.clone();
                self.naming = None;
                if let Some((reason, _)) = failure {
                    if let Some(Modal::Name(prompt)) = &mut self.modal {
                        if prompt.target == target {
                            prompt.complaint = Some(reason.render());
                            prompt.complaint_notice = Some(reason);
                        }
                    }
                    return;
                }
                if matches!(&self.modal, Some(Modal::Name(prompt)) if prompt.target == target) {
                    self.modal = None;
                }
                self.tabs[index].record.backing = Backing::Local {
                    name: Some(name.clone()),
                    saved: true,
                };
                self.report(crate::messages::notice_arg(
                    "Kept {name} as a Notepad file",
                    "name",
                    &name,
                    "The text was kept as a Notepad file.",
                ));
                if close_after {
                    self.close_tab_now(index);
                }
            }
        }
    }

    /// Take the store's outcomes and act on each, oldest first.
    pub fn poll_store(&mut self) {
        self.poll_store_at(Instant::now());
    }

    fn poll_store_at(&mut self, now: Instant) {
        while let Some((ticket, outcome)) = self.store.take() {
            let Some(wait) = self.store_waits.remove(&ticket) else {
                continue;
            };
            match (wait, outcome) {
                (StoreWait::Report, Outcome::Done(Err(error))) => self.report_trouble(error),
                (StoreWait::Protect(wait), Outcome::Protected(done)) => {
                    self.protected(*wait, done, now);
                }
                (StoreWait::NewTab(purpose), Outcome::Created(result)) => {
                    self.created_local(result, purpose);
                }
                (StoreWait::Reopen, Outcome::Created(result)) => match result {
                    Ok(record) => self.load_tab(record, LoadPurpose::Library),
                    Err(error) => self.report_trouble(error),
                },
                (
                    StoreWait::Opened {
                        path,
                        document,
                        focus,
                    },
                    Outcome::Opened(result),
                ) => self.opened_file(path, *document, focus, result),
                (StoreWait::View(view), Outcome::Done(result)) => self.view_stored(*view, result),
                (StoreWait::Forgot, Outcome::Done(result)) => self.forgot_disposed_claim(result),
                _ => {}
            }
            self.redraw = true;
        }
    }

    pub fn store_woke(&mut self) {
        self.poll_store();
        self.poll_tab_loads();
        self.finish_pending_tab_closes();
        self.adopt_split_recall();
    }

    /// Take in where the comparison divider was left once its worker has
    /// read it. A divider the person moved meanwhile stays where they put it.
    fn adopt_split_recall(&mut self) {
        let Some(recalled) = self
            .split_recall
            .as_ref()
            .and_then(|(_, recall)| recall.poll())
        else {
            return;
        };
        let Some((memory, _)) = self.split_recall.take() else {
            return;
        };
        let split = &mut self.compare_split;
        if split.adopt_recalled(&memory, recalled.of(split.name())) {
            self.redraw = true;
        }
    }

    fn protect(&mut self, index: usize, force: bool) {
        self.request_protection(index, force, None, AfterProtect::Nothing);
        self.poll_store();
    }

    pub(crate) fn tab_ids(&self) -> Vec<String> {
        self.tabs.iter().map(|tab| tab.record.id.clone()).collect()
    }

    pub(crate) fn forget_disposed_claim(&mut self, id: String) {
        let ticket = self.store.submit(StoreCommand::ForgetDisposedClaim(id));
        self.store_waits.insert(ticket, StoreWait::Forgot);
        self.poll_store();
    }

    fn forgot_disposed_claim(&mut self, result: crate::store::Result<()>) {
        match result {
            Err(error) => self.report_trouble(crate::messages::detail(
                "The note was deleted, but its window reservation could not be updated.",
                &[],
                error.to_string(),
            )),
            Ok(()) => self.report(crate::messages::notice(
                "The saved local note was deleted.",
                &[],
            )),
        }
    }

    fn store_change(&mut self, command: StoreCommand) {
        let ticket = self.store.submit(command);
        self.store_waits.insert(ticket, StoreWait::Report);
        self.poll_store();
    }

    pub fn disk_watcher(&self) -> Option<AsyncWatcher> {
        self.disk_watch.as_ref().map(|watch| watch.watcher.clone())
    }

    /// Whether work the window will draw is under way, for a recording to
    /// wait for (`seeddesk_app_window::footage`). What a person or a network
    /// has to answer is not.
    pub fn recording_waits(&self) -> bool {
        self.tabs.iter().any(|tab| {
            tab.diff_pages.as_ref().is_some_and(snapshot::Pages::busy)
                || tab.pictures.as_ref().is_some_and(|view| view.busy())
        }) || self.store.busy()
            || !self.tab_loads.is_empty()
            || self.saves.busy()
            || !self.comparison_reads.is_empty()
            || self.authoring.busy()
            || self.search.busy()
            || self.spelling.busy()
            || self.local_note_deletion_pending()
            || !self.disk_probes.is_empty()
    }

    /// The next save or retry deadline, or a completion check while work runs that cannot wake
    /// the window itself. Followed local files do, and so does every worker handed [`App::wake`]
    /// and the store's own.
    pub fn maintenance_wait(&self, now: Instant) -> Option<Duration> {
        let unheard = self
            .tabs
            .iter()
            .any(|tab| tab.diff_pages.as_ref().is_some_and(snapshot::Pages::busy))
            || self.asked.is_some();
        let saves = self.tabs.iter().filter_map(|tab| {
            if tab.protecting.is_some() {
                return None;
            }
            let edit = tab.last_edit.map(|edit| edit + AUTOSAVE_IDLE);
            let retry = tab
                .protection_failure
                .as_ref()
                .map(|failure| failure.next_retry);
            match (edit, retry) {
                (Some(edit), Some(retry)) => Some(edit.max(retry)),
                (edit, retry) => edit.or(retry),
            }
        });
        // A file being looked at is waited for by the look's own ring: its deadline has passed,
        // and asking for it again would only spin.
        let looked_at = |path: &Path| {
            self.disk_probes.values().any(|probe| probe.path == path)
                || self.tabs.iter().any(|tab| {
                    matches!(&tab.record.backing, Backing::File { path: open } if open == path)
                        && self.remote.reading(&tab.record.id)
                })
        };
        let waits = |failure: &DiskFailure| failure.temporary && !failure.dismissed;
        let retries = self.disk_failures.iter().filter_map(|(path, failure)| {
            (waits(failure) && !looked_at(path)).then_some(failure.next_retry)
        });
        let links = self
            .disk_watch
            .iter()
            .flat_map(|watch| &watch.followed)
            .filter(|(path, _)| !looked_at(path))
            .filter_map(|(_, followed)| Some(followed.link.as_ref()?.next_check));
        let unfollowed = self.tabs.iter().any(|tab| {
            let Backing::File { path } = &tab.record.backing else {
                return false;
            };
            !looked_at(path)
                && !self.disk_failures.get(path).is_some_and(waits)
                && self
                    .disk_watch
                    .as_ref()
                    .is_none_or(|watch| !watch.follows(path))
        });
        saves
            .chain(retries)
            .chain(links)
            .map(|deadline| deadline.saturating_duration_since(now))
            .chain(unheard.then_some(super::TICK))
            .chain(self.recent.wait())
            .chain(unfollowed.then(|| {
                self.last_poll.map_or(Duration::ZERO, |last| {
                    (last + DISK_POLL).saturating_duration_since(now)
                })
            }))
            .min()
    }

    /// What the window says, and which commands it offers, for work under way in the background.
    /// Such work may end with nothing to show for itself, and that still shows here.
    fn work_shown(&self) -> impl PartialEq {
        (
            self.recent_files_status(),
            self.authoring_pending(),
            self.comparison_pending(),
            self.pending_read(),
            self.local_note_deletion_words(),
            self.local_note_deletion_confirmation_ticket(),
            self.closed_tabs.is_empty(),
            self.choosing(),
            self.active_tab()
                .is_some_and(|tab| self.saves.has_tab(&tab.record.id)),
        )
    }

    pub fn tick(&mut self, now: Instant) {
        let work = self.work_shown();
        self.tick_work(now);
        self.redraw |= work != self.work_shown();
    }

    fn tick_work(&mut self, now: Instant) {
        self.poll_diff_pages();
        for tab in &mut self.tabs {
            if let Some(view) = tab.pictures.as_mut() {
                self.redraw |= view.poll();
            }
        }
        self.refresh_language();
        let was_automatic = self.automatic_tabs;
        self.automatic_tabs = true;
        self.recent.poll();
        if let Some(reason) = self.recent.take_notice() {
            self.report_trouble(reason);
        }
        self.redraw |= self.moved_controls.expire(now);
        self.poll_store_at(now);
        self.poll_tab_loads();
        self.adopt_split_recall();
        let asking_open = self
            .asked
            .as_ref()
            .is_some_and(|(purpose, _, _)| !purpose.names_a_file());
        self.library.tick(now, asking_open);
        if let Some(result) = self.local_open.as_ref().and_then(|read| read.task.poll()) {
            let LocalOpen { path, focus, .. } = self.local_open.take().unwrap();
            self.finish_local_open(
                path,
                result.unwrap_or_else(|error| Err(error.into())),
                focus,
            );
            self.start_next_open();
        }
        self.remote_answers(now);
        self.poll_comparison_reads();
        self.poll_authoring();
        self.poll_search();
        self.poll_spelling();
        self.sync_spelling_panel();
        self.poll_local_note_deletion();
        self.present_local_note_deletion_confirmation();
        while let Some(answer) = self.saves.take() {
            self.remote_answer(answer);
        }
        self.finish_pending_tab_closes();
        self.close_waiting_tabs();
        if self.modal.is_none() && !self.choosing() {
            if let Some((job, problem)) = self.save_questions.pop_front() {
                self.ask_save_permission(job, problem);
            }
        }
        if let Some(answer) = self.asked.as_mut().and_then(|(_, _, asked)| asked.poll()) {
            let (purpose, origin, _) = self.asked.take().expect("answered file question");
            match answer {
                Err(answer) => self.settle_origin(purpose.names_a_file(), origin, answer),
                Ok(selected) => {
                    self.note_input();
                    self.begin_open_requests();
                    for (index, (receipt, file)) in selected.into_opened().into_iter().enumerate() {
                        self.admit_opened(receipt.path(), index == 0, Some(file));
                    }
                    self.start_next_open();
                }
            }
        }
        for index in 0..self.tabs.len() {
            let tab = &self.tabs[index];
            let idle = tab
                .last_edit
                .is_none_or(|edit| now.saturating_duration_since(edit) >= AUTOSAVE_IDLE);
            let retry_due = tab
                .protection_failure
                .as_ref()
                .is_none_or(|failure| now >= failure.next_retry);
            if idle
                && retry_due
                && tab.protecting.is_none()
                && (tab.last_edit.is_some() || tab.protection_failure.is_some())
            {
                self.request_protection(index, false, None, AfterProtect::Nothing);
            }
        }
        let due = self
            .last_poll
            .is_none_or(|last| now.duration_since(last) >= DISK_POLL);
        if due {
            self.last_poll = Some(now);
        }
        self.poll_disk_at(due, now);
        self.automatic_tabs = was_automatic;
        self.sync_tabs(false);
    }

    /// Returns local tab paths to probe: watcher-reported changes, newly opened tabs, and (when
    /// due) unwatched paths; when disk_watch is None, every file falls back to timer polling.
    fn files_to_look_at(
        &mut self,
        due: bool,
        now: Instant,
    ) -> Option<(HashSet<PathBuf>, HashSet<PathBuf>)> {
        let watch = self.disk_watch.as_mut()?;
        let mut look = HashSet::new();
        let batch = watch.watcher.changes();
        for armed in batch.armed {
            // Followed from now on, and looked at once: whatever happened to
            // it before it was followed is news nobody has heard yet. One the
            // watcher leaves alone is looked at on the timer instead.
            let current = watch.path_of(armed.watched).filter(|path| {
                watch.followed[path].generation == armed.generation
                    && armed.status != WatchStatus::Excluded
            });
            look.extend(current);
        }
        for change in batch.changes {
            if let Some(path) = watch.path_of(change.watched) {
                look.insert(path);
            }
        }
        if watch.watcher.stopped() {
            self.disk_watch = None;
            return None;
        }
        let open: HashSet<PathBuf> = self
            .tabs
            .iter()
            .filter_map(|tab| match &tab.record.backing {
                Backing::File { path } => Some(path.clone()),
                Backing::Local { .. } => None,
            })
            .collect();
        let DiskWatch {
            watcher, followed, ..
        } = &mut *watch;
        followed.retain(|path, followed| {
            let open = open.contains(path);
            if !open {
                watcher.forget(followed.watched);
            }
            open
        });
        for path in open {
            if !watch.followed.contains_key(&path) {
                watch.follow(path, None);
            }
        }
        // Whatever is not followed, while it is being armed or because it
        // cannot be, is still looked at on the timer, and a link now and then.
        let DiskWatch {
            watcher, followed, ..
        } = &*watch;
        let polling = followed
            .iter()
            .filter(|(_, followed)| {
                (due && !watcher.follows(followed.watched))
                    || followed
                        .link
                        .as_ref()
                        .is_some_and(|link| now >= link.next_check)
            })
            .map(|(path, _)| path.clone())
            .collect();
        Some((look, polling))
    }

    /// Test helper that disables the background watcher (manual_probes = true) and runs synchronous
    /// probes so tests do not race the watcher thread; watcher delivery is tested separately via
    /// barriers.
    #[cfg(test)]
    fn poll_disk(&mut self, due: bool) {
        self.disk_watch = None;
        self.manual_probes = true;
        self.poll_disk_at(due, Instant::now());
    }

    fn poll_disk_at(&mut self, due: bool, now: Instant) {
        self.finish_disk_probes(now);
        let look = self.files_to_look_at(due, now);
        let open: HashSet<_> = self
            .tabs
            .iter()
            .filter_map(|tab| match &tab.record.backing {
                Backing::File { path } => Some(path.clone()),
                _ => None,
            })
            .collect();
        self.disk_failures.retain(|path, _| open.contains(path));
        self.remote_reads.retain(|path, _| open.contains(path));
        self.disk_probes.retain(|id, probe| {
            open.contains(&probe.path) && self.tabs.iter().any(|tab| &tab.record.id == id)
        });
        for index in 0..self.tabs.len() {
            let tab = &self.tabs[index];
            if !matches!(
                tab.content_state,
                ContentState::Ready | ContentState::Loading
            ) {
                continue;
            }
            let Backing::File { path } = tab.record.backing.clone() else {
                continue;
            };
            // The server has yet to answer for this one, and may never.
            if self.remote.reading(&tab.record.id) {
                continue;
            }
            // Whether the file is on a server is found out by the probe's
            // worker: finding out can wait on the server itself.
            let event = look
                .as_ref()
                .is_some_and(|(events, _)| events.contains(&path));
            let polling = look
                .as_ref()
                .map_or(due, |(_, polling)| polling.contains(&path));
            let notified = event
                || (polling
                    && self
                        .disk_failures
                        .get(&path)
                        .is_none_or(|failure| !failure.temporary));
            let retry = self.disk_failures.get(&path).is_some_and(|failure| {
                failure.temporary && !failure.dismissed && now >= failure.next_retry
            });
            if !notified && !retry {
                continue;
            }
            if event {
                if let Some(failure) = self.disk_failures.get_mut(&path) {
                    failure.dismissed = false;
                }
            }
            let force = (event && self.disk_failures.contains_key(&path)) || retry;
            self.start_disk_probe(index, force);
        }
        #[cfg(test)]
        if self.manual_probes {
            self.finish_disk_probes(now);
        }
    }

    fn start_disk_probe(&mut self, index: usize, force: bool) {
        let tab = &self.tabs[index];
        let Backing::File { path } = tab.record.backing.clone() else {
            return;
        };
        if let Some(probe) = self.disk_probes.get_mut(&tab.record.id) {
            probe.again = true;
            return;
        }
        if force {
            self.remote_reads.remove(&path);
        }
        let known = tab
            .comparison
            .as_ref()
            .map_or(tab.record.disk, |comparison| Some(comparison.right_disk));
        let id = tab.record.id.clone();
        let comparison = tab.comparison_key();
        let refused = self
            .disk_failures
            .get(&path)
            .filter(|failure| !failure.temporary)
            .and_then(|failure| failure.observed);
        #[cfg(test)]
        if self.manual_probes {
            let task = seeddesk_app_storage::saved::OperationTask::ready(Ok(stated(
                self.stated_free(),
                || probe_file(&path, known, force, refused),
            )));
            self.disk_probes.insert(
                id.clone(),
                DiskProbe {
                    id,
                    path,
                    known,
                    comparison,
                    task,
                    again: false,
                },
            );
            return;
        }
        let reading = path.clone();
        let free = self.stated_free();
        let task = match seeddesk_app_storage::saved::OperationTask::start(
            move || Ok(stated(free, || probe_file(&reading, known, force, refused))),
            self.wake.ringer(),
        ) {
            Ok(task) => task,
            Err(reason) => seeddesk_app_storage::saved::OperationTask::ready(Ok(Probe::Local(
                crate::disk::Outcome::Unreadable {
                    reason: reason.into(),
                    temporary: true,
                    clock: seeddesk_app_services::localtime::clock(
                        seeddesk_app_services::localtime::now(),
                        &self.disk_zone,
                    ),
                    observed: None,
                },
            ))),
        };
        self.disk_probes.insert(
            id.clone(),
            DiskProbe {
                id,
                path,
                known,
                comparison,
                task,
                again: false,
            },
        );
    }

    fn finish_disk_probes(&mut self, now: Instant) {
        let ready: Vec<_> = self
            .disk_probes
            .iter()
            .filter_map(|(path, probe)| probe.task.poll().map(|result| (path.clone(), result)))
            .collect();
        for (id, result) in ready {
            let probe = self.disk_probes.remove(&id).unwrap();
            let path = probe.path.clone();
            let Some(index) = self.tab_index(&probe.id) else {
                continue;
            };
            let tab = &self.tabs[index];
            let known = tab
                .comparison
                .as_ref()
                .map_or(tab.record.disk, |comparison| Some(comparison.right_disk));
            if !matches!(&tab.record.backing, Backing::File { path: backing } if backing == &path)
                || known != probe.known
                || tab.comparison_key() != probe.comparison
            {
                if probe.again {
                    self.start_disk_probe(index, true);
                }
                continue;
            }
            let result = match result {
                Ok(Probe::Remote) => {
                    self.leads_to(&path, None, now);
                    self.poll_remote(index, path, now);
                    continue;
                }
                Ok(Probe::Local(outcome)) => {
                    self.leads_to(&path, None, now);
                    outcome
                }
                Ok(Probe::Linked { target, outcome }) => {
                    self.leads_to(&path, Some(target), now);
                    outcome
                }
                Err(reason) => crate::disk::Outcome::Unreadable {
                    reason: reason.into(),
                    temporary: true,
                    clock: seeddesk_app_services::localtime::clock(
                        seeddesk_app_services::localtime::now(),
                        &self.disk_zone,
                    ),
                    observed: None,
                },
            };
            self.disk_answer(index, &path, result, now);
            if probe.again {
                self.start_disk_probe(index, true);
            }
        }
    }

    fn leads_to(&mut self, path: &Path, target: Option<PathBuf>, now: Instant) {
        if let Some(watch) = &mut self.disk_watch {
            watch.leads_to(path, target, now);
        }
    }

    /// Ask the server for a tab's file. While its size and times are the ones last seen, and it
    /// was read whole a short while ago, that is all that is asked.
    fn poll_remote(&mut self, index: usize, path: PathBuf, now: Instant) {
        let tab = &self.tabs[index];
        let known = tab
            .comparison
            .as_ref()
            .map_or(tab.record.disk, |comparison| Some(comparison.right_disk));
        // A change already told of is not news, though the tab still stands on the older text.
        let seen = tab
            .disk_change
            .as_ref()
            .and_then(|change| change.signature)
            .or(known)
            .filter(|_| tab.content_state == ContentState::Ready)
            .filter(|_| {
                self.remote_reads
                    .get(&path)
                    .is_some_and(|read| now.saturating_duration_since(*read) < REMOTE_FULL_READ)
            });
        let asked = self.remote.submit(crate::remote::Job::Read {
            shown: self.shown(None),
            free: self.stated_free(),
            path: path.clone(),
            seen,
            wake: self.wake.clone(),
            intent: crate::remote::Read::Poll {
                id: tab.record.id.clone(),
            },
        });
        if asked && seen.is_none() {
            self.remote_reads.insert(path, now);
        }
    }

    /// The file could be looked at again after it could not: take the notice of that away.
    fn disk_answers_again(&mut self, index: usize, path: &Path) {
        if self.disk_failures.remove(path).is_none() {
            return;
        }
        let tab = &mut self.tabs[index];
        if tab
            .disk_change
            .as_ref()
            .is_some_and(|change| matches!(change.kind, DiskKind::Unreadable { .. }))
        {
            tab.disk_change = None;
            self.redraw = true;
        }
    }

    fn disk_answer(
        &mut self,
        index: usize,
        path: &Path,
        outcome: crate::disk::Outcome,
        now: Instant,
    ) {
        use crate::disk::Outcome;
        let (text, signature) = match outcome {
            Outcome::Unchanged => return,
            Outcome::Missing => {
                self.disk_failures.remove(path);
                if self.tabs[index]
                    .disk_change
                    .as_ref()
                    .is_some_and(|change| matches!(change.kind, DiskKind::Gone))
                {
                    return;
                }
                self.tabs[index].disk_change = Some(DiskChange {
                    kind: DiskKind::Gone,
                    message: crate::messages::notice_arg(
                        "{file} is gone from disk",
                        "file",
                        file_label(path),
                        "The file is gone from disk.",
                    ),
                    reloadable: false,
                    signature: None,
                });
                self.tabs[index].document.mark_unsaved();
                self.redraw = true;
                return;
            }
            Outcome::Unreadable {
                reason,
                temporary,
                clock,
                observed,
            } => {
                if self
                    .disk_failures
                    .get(path)
                    .is_some_and(|failure| failure.dismissed)
                {
                    return;
                }
                let failure = self
                    .disk_failures
                    .entry(path.into())
                    .or_insert(DiskFailure {
                        failures: 0,
                        next_retry: now,
                        since: clock,
                        temporary,
                        observed,
                        dismissed: false,
                    });
                failure.failures = failure.failures.saturating_add(1);
                failure.temporary = temporary;
                failure.observed = observed;
                failure.next_retry = now + retry_cadence().retry_after(failure.failures);
                let since = failure.since.clone();
                let message = if temporary {
                    crate::messages::with_detail(crate::messages::context("The file could not be read since {since}: {reason}. Notepad keeps checking.", &[("since", &since)], "reason", reason.clone(), "The file could not be read since {since}. Notepad keeps checking."), file_label(path))
                } else {
                    crate::messages::with_detail(crate::messages::context("The file changed on disk into something Notepad cannot read: {reason}.", &[], "reason", reason.clone(), "The file changed on disk into something Notepad cannot read."), file_label(path))
                };
                let change = DiskChange {
                    kind: DiskKind::Unreadable { since, temporary },
                    message,
                    reloadable: false,
                    signature: None,
                };
                self.redraw |= self.tabs[index].disk_change.as_ref() != Some(&change);
                self.tabs[index].disk_change = Some(change);
                return;
            }
            Outcome::Read { text, signature } => (text, signature),
        };
        self.disk_answers_again(index, path);
        let tab = &self.tabs[index];
        let comparing = tab.comparison.is_some();
        let known = tab
            .comparison
            .as_ref()
            .map_or(tab.record.disk, |comparison| Some(comparison.right_disk));
        if known.is_some_and(|known| known.hash == signature.hash) {
            // Only the timestamp moved; the file still says what it said.
            if let Some(tab) = self.tabs.get_mut(index) {
                match tab.comparison.as_mut() {
                    Some(comparison) => comparison.right_disk = signature,
                    None => tab.record.disk = Some(signature),
                }
            }
            return;
        }
        if comparing {
            if let Some(tab) = self.tabs.get_mut(index) {
                tab.disk_change = Some(DiskChange {
                    kind: DiskKind::Changed,
                    message: crate::messages::notice_arg(
                        "{file} changed on disk again while you were comparing",
                        "file",
                        file_label(path),
                        "The file changed on disk again while you were comparing.",
                    ),
                    reloadable: true,
                    signature: Some(signature),
                });
            }
            self.redraw = true;
            return;
        }
        let same_as_buffer = self.tabs.get(index).is_some_and(|tab| {
            tab.document.encoding() == text.encoding && tab.document.file_text() == text
        });
        if same_as_buffer {
            if let Some(tab) = self.tabs.get_mut(index) {
                tab.record.disk = Some(signature);
                // A background observation cannot certify that an explicit
                // Save completed or that unsaved work is safe to discard.
                tab.disk_change = None;
            }
            self.redraw = true;
            return;
        }
        let modified = self
            .tabs
            .get(index)
            .is_some_and(|tab| tab.document.is_modified());
        let (key, heading) = if modified {
            (
                "{file} changed on disk — reloading replaces what you typed; Undo brings it back",
                "The file changed on disk. Reloading replaces what you typed; Undo brings it back.",
            )
        } else {
            ("{file} changed on disk", "The file changed on disk.")
        };
        let message = crate::messages::notice_arg(key, "file", file_label(path), heading);
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.disk_change = Some(DiskChange {
                kind: DiskKind::Changed,
                message,
                reloadable: true,
                signature: Some(signature),
            });
        }
        self.redraw = true;
    }

    pub fn retry_disk(&mut self) {
        self.start_disk_probe(self.active, true);
    }

    fn dismiss_disk_failure(&mut self) {
        if let Some(Backing::File { path }) =
            self.tabs.get(self.active).map(|tab| &tab.record.backing)
        {
            if let Some(failure) = self.disk_failures.get_mut(path) {
                failure.temporary = false;
                failure.dismissed = true;
            }
        }
    }

    pub fn reload_active(&mut self) {
        self.reset_notice_ui();
        if self
            .active_tab()
            .is_some_and(|tab| self.saves.has_tab(&tab.record.id))
        {
            return;
        }
        if !self
            .active_tab()
            .is_some_and(|tab| matches!(tab.record.backing, Backing::File { .. }))
        {
            return;
        }
        if let Some(tab) = self.active_tab_mut() {
            tab.reload_consent = None;
        }
        // The file is read, or found to be the remote reader's, on a worker.
        // Its text replaces the tab only if the tab still holds what it held
        // when Reload was chosen.
        self.request_comparison(ComparisonAction::Reload);
    }

    fn finish_reload(&mut self, index: usize, document: Document, signature: DiskSignature) {
        let Some(Backing::File { path }) =
            self.tabs.get(index).map(|tab| tab.record.backing.clone())
        else {
            return;
        };
        let viewer = self.viewer();
        let undoable = !viewer && self.admits_undoable_reload(index, &document);
        let tab = &mut self.tabs[index];
        let consented = tab.reload_consent.take() == Some(tab.shown_versions());
        // Nothing can be edited in a viewer, so there is nothing to lose.
        if !undoable && !viewer && !consented && tab.reload_replaces(&document).next().is_some() {
            self.ask_reload(index, &path);
            return;
        }
        let tab = &self.tabs[index];
        if tab.comparison.is_some() || tab.recovery_authoritative {
            let mut record = tab.record.clone();
            record.sync_document(&document, Some(signature), false);
            self.store_next_view(
                index,
                Recovery {
                    record,
                    view: RecoveryState::Ordinary {
                        document: recovery_text(&document),
                    },
                },
                ViewChange::Reload {
                    document,
                    signature,
                    undoable,
                },
            );
            return;
        }
        self.reload_stored(index, path, document, signature, undoable);
    }

    /// Whether free memory holds what Undo keeps of a Reload as `read`.
    fn admits_undoable_reload(&self, index: usize, read: &Document) -> bool {
        let tab = &self.tabs[index];
        let needed = tab
            .reload_replaces(read)
            .chain([&tab.document])
            .fold(0_u64, |needed, replaced| {
                needed.saturating_add(replaced.reload_bytes(read))
            });
        stated(self.stated_free(), || {
            seeddesk_app_storage::memory::require_stated(needed);
            seeddesk_app_storage::memory::admit(None, needed)
        })
        .is_ok()
    }

    /// Ask before a Reload that Undo could not take back.
    fn ask_reload(&mut self, index: usize, path: &Path) {
        use seeddesk_app_documents::document::question::Choice;
        use seeddesk_app_widgets::controls::Look;
        let file = file_label(path);
        if self.modal.is_some() || self.choosing() {
            self.report_trouble(crate::messages::notice_arg(
                "{file} was not reloaded, so your edits are kept. Choose Reload again if you still want the file on disk.",
                "file",
                &file,
                "The file was not reloaded, so your edits are kept. Choose Reload again if you still want the file on disk.",
            ));
            return;
        }
        let tab = &self.tabs[index];
        let comparing = tab.comparison.is_some();
        let action = PendingAction::Reload {
            id: tab.record.id.clone(),
            file,
            versions: tab.shown_versions(),
        };
        let Some((title, message, proceed)) = action_words(&action) else {
            return;
        };
        let mut choices = vec![Choice::new(
            ActionAnswer::Cancel,
            crate::messages::text("Cancel"),
            Look::Plain,
        )];
        if !comparing {
            choices.push(Choice::new(
                ActionAnswer::Compare,
                compare_label(&action),
                Look::Plain,
            ));
        }
        choices.push(Choice::new(ActionAnswer::Proceed, proceed, Look::Danger));
        self.modal = Some(Modal::Action {
            question: Box::new(Question::new(title, message, choices, 0).initially_focused(0)),
            action,
        });
        self.redraw = true;
    }

    fn reload_stored(
        &mut self,
        index: usize,
        path: PathBuf,
        read: Document,
        signature: DiskSignature,
        undoable: bool,
    ) {
        let id = self.tabs[index].record.id.clone();
        let mut kept_edits = false;
        let mut record = None;
        if let Some(tab) = self.tabs.get_mut(index) {
            // The tab keeps its own document, and with it what reads it to
            // a screen reader; it adopts the text, lines and digest read and
            // built on a worker without building them again.
            let comparison = tab.comparison.take();
            if undoable {
                // The left side of a comparison is the tab's own text, with
                // its history; what was edited beside it is a step after it.
                if let Some(left) = comparison
                    .map(|comparison| comparison.left)
                    .filter(Document::is_modified)
                {
                    let right = std::mem::replace(&mut tab.document, left);
                    // Revisions count per document, so what was measured or
                    // stored of the other one says nothing about this one.
                    tab.longest_version = None;
                    tab.stored_revision = None;
                    tab.rows.forget();
                    if right.is_modified() {
                        kept_edits = tab.document.reload_prepared(right);
                    }
                }
                let edited = tab.document.is_modified();
                kept_edits |= tab.document.reload_prepared(read) && edited;
            } else if tab.document.same_file(&read) {
                tab.document.reload_prepared(read);
            } else {
                tab.document.replace_prepared(read);
            }
            tab.record
                .sync_document(&tab.document, Some(signature), false);
            tab.disk_change = None;
            tab.measure();
            record = Some(tab.record.clone());
        }
        self.request_protection(index, true, record, AfterProtect::Nothing);
        self.poll_store();
        if self
            .tab_index(&id)
            .is_none_or(|index| self.tab_safety(index) == Safety::Failed)
        {
            return;
        }
        self.after_edit();
        let (key, heading) = if kept_edits {
            (
                "Reloaded {file}. Undo restores your previous edits.",
                "The file was reloaded. Undo restores your previous edits.",
            )
        } else {
            ("Reloaded {file}", "The file was reloaded.")
        };
        self.report(crate::messages::notice_arg(
            key,
            "file",
            file_label(&path),
            heading,
        ));
    }

    pub fn keep_mine(&mut self) {
        self.cancel_comparison_read();
        self.dismiss_disk_failure();
        self.reset_notice_ui();
        let index = self.active;
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        self.redraw = true;
        let changed = tab.disk_change.take().is_some();
        if tab.content_state != ContentState::Ready {
            return;
        }
        if changed {
            tab.document.mark_unsaved();
        }
        // The stored record calls the tab edited only once the store has the text it is about.
        let record = self.current_record(index);
        self.request_protection(index, false, Some(record), AfterProtect::Nothing);
        self.poll_store();
    }

    fn request_comparison(&mut self, action: ComparisonAction) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.content_state != ContentState::Ready
            || (action == ComparisonAction::Show && tab.comparison.is_some())
            || (matches!(
                action,
                ComparisonAction::WithLeft | ComparisonAction::WithRight
            ) && tab.comparison.is_none())
        {
            return;
        }
        let Backing::File { path } = &tab.record.backing else {
            return;
        };
        tab.comparison_request = tab.comparison_request.wrapping_add(1);
        let request = ComparisonRequest {
            id: tab.record.id.clone(),
            path: path.clone(),
            ticket: tab.comparison_request,
            document: tab.document.version(),
            left: tab.comparison.as_ref().map(|view| view.left.version()),
            save_ticket: tab.save_ticket,
            action,
        };
        self.reset_notice_ui();
        if let Some(read) = self.comparison_reads.get_mut(&request.id) {
            read.queued = Some(request);
        } else {
            self.start_comparison_read(request);
        }
        self.redraw = true;
    }
    fn start_comparison_read(&mut self, request: ComparisonRequest) {
        let reload = request.action == ComparisonAction::Reload;
        // The side the comparison keeps is measured now, as it stands when
        // the read starts.
        let other = self
            .tabs
            .iter()
            .find(|tab| tab.record.id == request.id)
            .and_then(|tab| match request.action {
                ComparisonAction::Show | ComparisonAction::WithRight => {
                    Some(OtherSide::of(&tab.document))
                }
                ComparisonAction::WithLeft => tab
                    .comparison
                    .as_ref()
                    .map(|comparison| OtherSide::of(&comparison.left)),
                ComparisonAction::Reload => None,
            });
        let shown = self.shown(other);
        let free = self.stated_free();
        #[cfg(not(test))]
        let task = {
            let path = request.path.clone();
            seeddesk_app_storage::saved::OperationTask::start(
                move || Ok(stated(free, || lane_read(&path, reload, shown))),
                self.wake.ringer(),
            )
        };
        #[cfg(test)]
        let task: Result<_, String> = Ok(seeddesk_app_storage::saved::OperationTask::ready(Ok(
            stated(free, || lane_read(&request.path, reload, shown)),
        )));
        match task {
            Ok(task) => {
                self.comparison_reads.insert(
                    request.id.clone(),
                    ComparisonRead {
                        request,
                        task,
                        queued: None,
                    },
                );
            }
            Err(error) => self.report_trouble(error),
        }
    }
    fn poll_comparison_reads(&mut self) -> usize {
        self.comparison_reads
            .retain(|id, _| self.tabs.iter().any(|tab| &tab.record.id == id));
        let finished: Vec<_> = self
            .comparison_reads
            .iter()
            .filter_map(|(id, read)| read.task.poll().map(|result| (id.clone(), result)))
            .collect();
        let count = finished.len();
        for (id, result) in finished {
            let read = self
                .comparison_reads
                .remove(&id)
                .expect("completed comparison read");
            self.comparison_answer(
                read.request,
                result.unwrap_or_else(|error| LaneRead::Read(Box::new(Err(error.into())))),
            );
            if let Some(request) = read.queued {
                self.start_comparison_read(request);
            }
        }
        count
    }
    fn comparison_answer(&mut self, request: ComparisonRequest, read: LaneRead) {
        let Some(index) = self.tabs.iter().position(|tab| tab.record.id == request.id) else {
            return;
        };
        let tab = &self.tabs[index];
        if tab.comparison_request != request.ticket
            || tab.document.version() != request.document
            || tab.comparison.as_ref().map(|view| view.left.version()) != request.left
            || tab.save_ticket != request.save_ticket
            || !matches!(&tab.record.backing, Backing::File {path} if path == &request.path)
        {
            return;
        }
        let result = match read {
            LaneRead::Read(result) => *result,
            LaneRead::Remote => {
                let revision = tab.document.revision();
                if !self.remote.submit(crate::remote::Job::Read {
                    shown: self.shown(None),
                    free: self.stated_free(),
                    path: request.path,
                    seen: None,
                    wake: self.wake.clone(),
                    intent: crate::remote::Read::Reload {
                        id: request.id,
                        revision,
                        request: request.ticket,
                        save_ticket: request.save_ticket,
                    },
                }) {
                    self.report_trouble(crate::messages::notice("Another remote file request is still running. Try Reload again when it finishes.", &[]));
                }
                return;
            }
        };
        let (document, signature) = match result {
            Ok(result) => result,
            Err(error) => {
                self.report_trouble(error);
                return;
            }
        };
        match request.action {
            ComparisonAction::Show => self.finish_show_differences(index, document, signature),
            ComparisonAction::WithLeft => self.finish_compare_with_left(index, document, signature),
            ComparisonAction::WithRight => {
                self.finish_compare_with_right(index, document, signature)
            }
            ComparisonAction::Reload => self.finish_reload(index, document, signature),
        }
    }
    /// Only this tab's newest requested comparison owns its loading state.
    pub fn comparison_pending(&self) -> bool {
        self.pending_read().is_some()
    }

    pub fn pending_read(&self) -> Option<PendingRead> {
        let tab = self.active_tab()?;
        let read = self.comparison_reads.get(&tab.record.id)?;
        [Some(&read.request), read.queued.as_ref()]
            .into_iter()
            .flatten()
            .find(|request| request.ticket == tab.comparison_request)
            .map(|request| match request.action {
                ComparisonAction::Reload => PendingRead::Reload,
                ComparisonAction::Show
                | ComparisonAction::WithLeft
                | ComparisonAction::WithRight => PendingRead::Comparison,
            })
    }
    /// Cancel presentation immediately; an in-flight filesystem read may finish
    /// in its worker but has no authority to replace either retained version.
    pub fn cancel_comparison_read(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.comparison_request = tab.comparison_request.wrapping_add(1);
            if let Some(read) = self.comparison_reads.get_mut(&tab.record.id) {
                read.queued = None;
            }
        }
        self.redraw = true;
    }
    #[cfg(test)]
    pub(crate) fn finish_comparison_for_test(&mut self) {
        while !self.comparison_reads.is_empty() {
            assert!(
                self.poll_comparison_reads() > 0,
                "release the comparison read before its completion barrier"
            );
        }
    }

    /// Select only from the retained immutable reference. These operations
    /// change carets, never reference text/history or recovery contents.
    pub fn select_reference(&mut self, range: Range<usize>) -> bool {
        self.cancel_composition();
        self.find.give_keys(false);
        self.forget_caret_geometry();
        let Some(view) = self
            .active_tab_mut()
            .and_then(|tab| tab.comparison.as_mut())
        else {
            return false;
        };
        if range.start > range.end
            || range.end > view.left.text().len()
            || !view.left.text().is_char_boundary(range.start)
            || !view.left.text().is_char_boundary(range.end)
        {
            return false;
        }
        view.left.select_range(range);
        view.reference_focus = true;
        self.relook();
        self.redraw = true;
        true
    }
    pub fn move_reference_caret(&mut self, motion: Motion, extend: bool) {
        if let Some(view) = self
            .active_tab_mut()
            .and_then(|tab| tab.comparison.as_mut())
        {
            view.left.move_caret(motion, extend);
            view.reference_focus = true;
            self.relook();
            self.redraw = true;
        }
        self.ensure_reference_visible();
    }
    pub fn focus_draft(&mut self) {
        if self.reference_has_focus() {
            self.forget_caret_geometry();
        }
        if let Some(view) = self
            .active_tab_mut()
            .and_then(|tab| tab.comparison.as_mut())
        {
            view.reference_focus = false;
        }
        // A search is of the side that has the keyboard.
        self.relook();
    }
    pub fn reference_has_focus(&self) -> bool {
        self.active_tab().is_some_and(Tab::reference_focus)
    }
    #[cfg(test)]
    pub fn reference_selected_text(&self) -> Option<&str> {
        self.active_tab()?.comparison.as_ref()?.left.selected_text()
    }

    pub fn show_differences(&mut self) {
        self.request_comparison(ComparisonAction::Show);
    }

    fn finish_comparison_view(
        &mut self,
        index: usize,
        left: RecoveryText,
        right: Document,
        signature: DiskSignature,
        make_change: impl FnOnce(Document, DiskSignature) -> ViewChange,
    ) {
        let saved = Recovery {
            record: self.tabs[index].record.clone(),
            view: RecoveryState::Comparing {
                left,
                right: recovery_text(&right),
                right_disk: signature,
            },
        };
        self.store_next_view(index, saved, make_change(right, signature));
    }

    fn finish_show_differences(&mut self, index: usize, right: Document, signature: DiskSignature) {
        let left = recovery_text(&self.tabs[index].document);
        self.finish_comparison_view(index, left, right, signature, |right, signature| {
            ViewChange::Show { right, signature }
        });
    }

    fn show_differences_stored(&mut self, index: usize, right: Document, signature: DiskSignature) {
        let id = self.tabs[index].record.id.clone();
        if let Some(tab) = self.tabs.get_mut(index) {
            let left = std::mem::replace(&mut tab.document, right);
            tab.comparison = Some(Comparison::new(left, signature));
            tab.disk_change = None;
            tab.render_markdown = false;
            tab.measure();
        }
        self.protect(index, true);
        self.show_compared(&id);
    }

    fn show_compared(&mut self, id: &str) {
        if self.tab_index(id) == Some(self.active) {
            self.show_first_difference();
        } else {
            self.redraw = true;
        }
    }

    fn scroll_to_row(&mut self, row: usize) {
        self.scroll_row = ScrollView::at(row.saturating_sub(3));
        self.clamp_scroll();
        self.relook();
        self.redraw = true;
    }

    /// Select line `line`, counted from zero, of the tab in front, and scroll
    /// it to just below the top of the window with what leads up to it above.
    pub(crate) fn show_line(&mut self, line: usize) {
        self.scroll_column.reset();
        self.fit_rows(self.viewport_columns);
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let line = line.min(tab.document.line_count().saturating_sub(1));
        let start = tab.document.line_start(line);
        tab.document
            .select_range(start..tab.document.line_end(line));
        let row = tab.row_of(start);
        self.scroll_to_row(row);
    }

    fn show_first_difference(&mut self) {
        self.fit_rows(self.viewport_columns);
        if !self.show_difference(0) {
            self.scroll_column.reset();
            self.scroll_to_row(0);
        }
    }

    /// Show one of the comparison's changes just below the top of the window, with the caret of the
    /// side that has the keyboard on its first line there or the line nearest to it.
    fn show_difference(&mut self, index: usize) -> bool {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        let Some(comparison) = tab.comparison.as_mut() else {
            return false;
        };
        let Some(row) = comparison.changes.get(index).map(|change| change.start) else {
            return false;
        };
        let reference = comparison.reference_focus;
        let line = crate::diff::nearest_line(&comparison.rows, row, |row| {
            if reference {
                row.left
            } else {
                row.right
            }
        });
        let document = if reference {
            &mut comparison.left
        } else {
            &mut tab.document
        };
        if let Some(line) = line {
            document.place_caret(document.line_start(line), false);
        }
        let caret = document.caret();
        self.forget_caret_geometry();
        self.scroll_column.reset();
        self.scroll_to_row(row);
        let scroll = self.scroll_row.offset();
        if let Some(comparison) = self
            .active_tab_mut()
            .and_then(|tab| tab.comparison.as_mut())
        {
            comparison.stepped = Some(SteppedChange {
                index,
                caret,
                reference,
                scroll,
            });
        }
        true
    }

    /// The change a step last showed, while the caret has not moved since.
    fn stepped_change(&self) -> Option<SteppedChange> {
        let tab = self.active_tab()?;
        let comparison = tab.comparison.as_ref()?;
        let document = if comparison.reference_focus {
            &comparison.left
        } else {
            &tab.document
        };
        comparison.stepped.filter(|stepped| {
            stepped.reference == comparison.reference_focus
                && document.cursors() == [Cursor::at(stepped.caret)]
        })
    }

    /// Whether the window still stands as a step to a change left it. Its caret may be on a line
    /// far from the top of a tall change, and revealing it would scroll the change away.
    pub(crate) fn shows_stepped_change(&self) -> bool {
        self.stepped_change()
            .is_some_and(|stepped| stepped.scroll == self.scroll_row.offset())
    }

    /// Show the comparison's change after the one the caret is in, or the one before it, coming
    /// round at either end.
    fn step_difference(&mut self, later: bool) {
        self.cancel_composition();
        self.fit_rows(self.viewport_columns);
        let stepped = self.stepped_change();
        let Some(tab) = self.active_tab() else {
            return;
        };
        let Some(comparison) = tab.comparison.as_ref() else {
            return;
        };
        let changes = &comparison.changes;
        let row = match stepped {
            Some(stepped) => changes[stepped.index].start,
            None if comparison.reference_focus => {
                self.reference_caret_row().map_or(0, |(row, _)| row)
            }
            None => tab.row_of(tab.document.caret()),
        };
        let total = changes.len();
        let Some(index) = crate::diff::step(changes, row, later) else {
            return;
        };
        self.show_difference(index);
        self.report(crate::messages::notice(
            "Change {current} of {total}",
            &[
                (
                    "current",
                    &seeddesk_app_services::regional::integer(index + 1),
                ),
                ("total", &seeddesk_app_services::regional::integer(total)),
            ],
        ));
    }

    /// Store the snapshot a change of view leads to. The change is made once
    /// the store has it, and only if the tab still shows what it was taken
    /// from; until then the tab shows what it did, and stays usable.
    fn store_next_view(&mut self, index: usize, saved: Recovery, change: ViewChange) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if tab.transition.is_some() {
            return;
        }
        let wait = ViewWait {
            id: tab.record.id.clone(),
            document: tab.document.version(),
            left: tab.comparison.as_ref().map(|view| view.left.version()),
            change,
        };
        let ticket = self.store.submit(StoreCommand::WriteRecovery(saved));
        self.tabs[index].transition = Some(ticket);
        self.store_waits
            .insert(ticket, StoreWait::View(Box::new(wait)));
        self.poll_store();
    }

    fn view_stored(&mut self, view: ViewWait, result: crate::store::Result<()>) {
        let Some(index) = self.tab_index(&view.id) else {
            return;
        };
        self.tabs[index].transition = None;
        if let Err(error) = result {
            self.report_trouble(error);
            if self.tabs[index].protect_next.is_some() {
                self.request_protection(index, true, None, AfterProtect::Nothing);
            }
            return;
        }
        let tab = &mut self.tabs[index];
        tab.recovery_authoritative = true;
        if tab.document.version() != view.document
            || tab.comparison.as_ref().map(|view| view.left.version()) != view.left
        {
            // The tab changed while the snapshot was stored: the store now
            // holds a view nobody chose. Store what the tab shows instead.
            tab.stored_snapshot = None;
            self.protect(index, true);
            return;
        }
        match view.change {
            ViewChange::Show { right, signature } => {
                self.show_differences_stored(index, right, signature);
            }
            ViewChange::Accept => self.accept_stored(index),
            ViewChange::Decline => self.decline_stored(index),
            ViewChange::WithLeft { right, signature } => {
                self.compare_with_left_stored(index, right, signature);
            }
            ViewChange::WithRight { right, signature } => {
                self.compare_with_right_stored(index, right, signature);
            }
            ViewChange::Reload {
                document,
                signature,
                undoable,
            } => {
                if let Some(Backing::File { path }) =
                    self.tabs.get(index).map(|tab| tab.record.backing.clone())
                {
                    self.reload_stored(index, path, document, signature, undoable);
                }
            }
        }
    }

    pub fn accept_disk(&mut self) {
        self.reset_notice_ui();
        let index = self.active;
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        // A captured comparison has no file of this tab's to take or keep.
        let Some(comparison) = tab.comparison.as_ref().filter(|_| tab.snapshot.is_none()) else {
            return;
        };
        let mut record = tab.record.clone();
        record.sync_document(
            &tab.document,
            Some(comparison.right_disk),
            tab.document.is_modified(),
        );
        let saved = Recovery {
            record,
            view: RecoveryState::Ordinary {
                document: recovery_text(&tab.document),
            },
        };
        self.store_next_view(index, saved, ViewChange::Accept);
    }

    fn accept_stored(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let Some(comparison) = tab.comparison.take() else {
            return;
        };
        tab.disk_change = None;
        let edited = tab.document.is_modified();
        tab.record
            .sync_document(&tab.document, Some(comparison.right_disk), edited);
        let record = tab.record.clone();
        self.protect(index, true);
        if self.tab_safety(index) == Safety::Failed {
            return;
        }
        self.after_edit();
        if edited {
            self.report(crate::messages::notice(
                "Took the file from disk with your edits to it. Save to write them.",
                &[],
            ));
        } else {
            self.report(crate::messages::notice_arg(
                "Took {title} from disk",
                "title",
                record.title(),
                "The file on disk was accepted.",
            ));
        }
    }

    /// Take the left side of the comparison — the tab's own text, history
    /// and all — back, and put the comparison away. The file on disk stays as
    /// it is until the tab is saved over it.
    pub fn decline_disk(&mut self) {
        self.dismiss_disk_failure();
        self.reset_notice_ui();
        let index = self.active;
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        // A captured comparison has no file of this tab's to take or keep.
        let Some(comparison) = tab.comparison.as_ref().filter(|_| tab.snapshot.is_none()) else {
            return;
        };
        let mut record = tab.record.clone();
        let disk = tab
            .disk_change
            .as_ref()
            .and_then(|change| change.signature)
            .or(Some(comparison.right_disk));
        record.sync_document(&comparison.left, disk, true);
        let mut document = recovery_text(&comparison.left);
        document.modified = true;
        let saved = Recovery {
            record,
            view: RecoveryState::Ordinary { document },
        };
        self.store_next_view(index, saved, ViewChange::Decline);
    }

    fn decline_stored(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let Some(comparison) = tab.comparison.take() else {
            return;
        };
        tab.document = comparison.left;
        tab.document.mark_unsaved();
        let disk = tab
            .disk_change
            .take()
            .and_then(|change| change.signature)
            .or(Some(comparison.right_disk));
        tab.record.sync_document(&tab.document, disk, true);
        tab.measure();
        self.protect(index, true);
        if self.tab_safety(index) == Safety::Failed {
            return;
        }
        self.after_edit();
        self.report(crate::messages::notice(
            "Kept your version. Save to write it over the file on disk.",
            &[],
        ));
    }

    pub fn keep_comparing(&mut self) {
        self.dismiss_disk_failure();
        self.reset_notice_ui();
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if let Some(change) = tab.disk_change.take() {
            if let (Some(signature), Some(comparison)) = (change.signature, tab.comparison.as_mut())
            {
                comparison.right_disk = signature;
            }
            // The right side no longer says what the file does.
            tab.document.mark_unsaved();
        }
        self.protect(self.active, true);
        self.redraw = true;
    }

    pub fn compare_with_left(&mut self) {
        self.request_comparison(ComparisonAction::WithLeft);
    }

    fn finish_compare_with_left(
        &mut self,
        index: usize,
        right: Document,
        signature: DiskSignature,
    ) {
        let Some(left) = self
            .tabs
            .get(index)
            .and_then(|tab| tab.comparison.as_ref())
            .map(|comparison| recovery_text(&comparison.left))
        else {
            return;
        };
        self.finish_comparison_view(index, left, right, signature, |right, signature| {
            ViewChange::WithLeft { right, signature }
        });
    }

    fn apply_comparison_update(
        &mut self,
        index: usize,
        right: Document,
        signature: DiskSignature,
        keep_left: bool,
    ) {
        let id = self.tabs[index].record.id.clone();
        if let Some(tab) = self.tabs.get_mut(index) {
            let Some(comparison) = tab.comparison.take() else {
                return;
            };
            let left = if keep_left {
                tab.document = right;
                comparison.left
            } else {
                std::mem::replace(&mut tab.document, right)
            };
            tab.comparison = Some(Comparison::new(left, signature));
            tab.disk_change = None;
            tab.rows.forget();
            tab.measure();
        }
        self.protect(index, true);
        if self.tab_safety(index) == Safety::Failed {
            return;
        }
        self.show_compared(&id);
    }

    fn compare_with_left_stored(
        &mut self,
        index: usize,
        right: Document,
        signature: DiskSignature,
    ) {
        self.apply_comparison_update(index, right, signature, true);
    }

    /// The file changed again while it was being compared: compare what it
    /// is now with the right side, which moves over to become the left one.
    pub fn compare_with_right(&mut self) {
        self.request_comparison(ComparisonAction::WithRight);
    }

    fn finish_compare_with_right(
        &mut self,
        index: usize,
        right: Document,
        signature: DiskSignature,
    ) {
        let Some(left) = self
            .tabs
            .get(index)
            .filter(|tab| tab.comparison.is_some())
            .map(|tab| recovery_text(&tab.document))
        else {
            return;
        };
        self.finish_comparison_view(index, left, right, signature, |right, signature| {
            ViewChange::WithRight { right, signature }
        });
    }

    fn compare_with_right_stored(
        &mut self,
        index: usize,
        right: Document,
        signature: DiskSignature,
    ) {
        self.apply_comparison_update(index, right, signature, false);
    }

    /// Store everything and let go of every tab, so the next window gets them.
    pub fn finish(&mut self) {
        self.cancel_spelling();
        self.flush(true);
        // The store's worker finishes these after the window has gone.
        self.store.submit(StoreCommand::Release);
        self.poll_store();
    }

    /// Whether no text command can start now, saying why when so.
    fn authoring_refused(&mut self) -> bool {
        if self.active_tab().is_some_and(|tab| {
            self.authoring
                .pending_edits(&tab.record.id, tab.authoring_request)
        }) {
            self.report(crate::messages::notice("A text command is still running. Wait for its result or cancel it before starting another command.", &[]));
            return true;
        }
        self.editing_blocked()
    }

    /// Carry out a text command before returning, for one small enough to answer a keystroke.
    /// It takes the place of a word count still under way, as another request would.
    fn author_now(&mut self, action: &crate::tools::Action) {
        if self.authoring_refused() {
            return;
        }
        self.cancel_authoring();
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let before = tab.document.version();
        match action.run(tab.document.text()) {
            Ok(outcome) => self.finish_authoring(self.active, before, outcome),
            Err(error) => self.report_trouble(error),
        }
    }

    /// Ask for one deliberate current text scope. The GUI must pass an explicit
    /// range: a document action uses 0..len, a selection action uses its selection.
    pub fn request_authoring(&mut self, action: crate::tools::Action) {
        if self.authoring_refused() {
            return;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.authoring_request = tab.authoring_request.wrapping_add(1);
        let request = crate::tools::Request {
            origin: crate::tools::Origin {
                id: tab.record.id.clone(),
                version: tab.document.version(),
                selection_revision: tab.document.selection_revision(),
                ticket: tab.authoring_request,
            },
            text: std::sync::Arc::from(tab.document.text()),
            action: std::sync::Arc::new(action),
        };
        self.authoring_report = None;
        self.authoring.submit(request);
        self.redraw = true;
    }
    pub fn authoring_pending(&self) -> bool {
        self.active_tab().is_some_and(|tab| {
            self.authoring
                .pending(&tab.record.id, tab.authoring_request)
        })
    }
    pub fn cancel_authoring(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.authoring_request = tab.authoring_request.wrapping_add(1);
            self.authoring.cancel(&tab.record.id);
        }
        self.authoring_report = None;
        self.redraw = true;
    }
    fn poll_authoring(&mut self) {
        while let Some(answer) = self.authoring.take() {
            let Some(index) = self.tab_index(&answer.origin.id) else {
                continue;
            };
            let tab = &self.tabs[index];
            if tab.authoring_request != answer.origin.ticket
                || tab.content_state != ContentState::Ready
            {
                continue;
            }
            if tab.document.version() != answer.origin.version
                || tab.document.selection_revision() != answer.origin.selection_revision
            {
                self.report_trouble(crate::messages::notice("The text or selection changed while this command was waiting. Your draft was kept; run the command again.", &[]));
                continue;
            }
            let outcome = match answer.result {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.report_trouble(error);
                    continue;
                }
            };
            self.finish_authoring(index, answer.origin.version, outcome);
        }
    }

    /// Apply a text command's outcome to the document version it was worked out from.
    fn finish_authoring(
        &mut self,
        index: usize,
        before: crate::document::Version,
        outcome: crate::tools::Outcome,
    ) {
        let (scope, affected, words) = match outcome {
            crate::tools::Outcome::Edits(plan) => {
                let scope = plan.scope.clone();
                let Ok(affected) = self.tabs[index].document.apply_authoring(before, plan) else {
                    return;
                };
                if affected != 0 {
                    self.tabs[index].touched(Instant::now());
                    if index == self.active {
                        self.after_edit();
                    }
                }
                (scope, affected, None)
            }
            crate::tools::Outcome::Words { scope, words } => (scope, 0, Some(words)),
        };
        let tab = &self.tabs[index];
        self.authoring_report = Some(crate::tools::Report {
            id: tab.record.id.clone(),
            before,
            after: tab.document.version(),
            scope,
            affected,
            words,
        });
        self.redraw = true;
    }
    /// Forget only app-owned path suggestions. The existing Recent service
    /// reports write failure through tick/take_notice and retains retry state.
    pub fn clear_recent_files(&mut self) {
        self.recent.clear();
        self.redraw = true;
    }
    pub fn recent_files_status(&self) -> Option<String> {
        self.recent.status()
    }

    pub fn typing_in_find(&self) -> bool {
        self.find.has_keys()
    }

    fn show_current_match(&mut self) {
        let Some(range) = self.find.current() else {
            return;
        };
        let margin = view::PAGE_MARGIN * self.scale.max(1);
        let height = self.page_view;
        if let Some(tab) = self.tabs.get_mut(self.active).filter(|tab| tab.rendering()) {
            // A rendered page scrolls the match onto the window, a third of
            // the way down it, when it is not already there.
            if let Some((top, bottom)) = tab.page().and_then(|page| page.span_of(&range)) {
                let shown = tab.markdown_scroll.pixels() - margin;
                if top < shown || bottom > shown + height {
                    tab.markdown_scroll = scrolled_to(top + margin - height / 3);
                }
            }
            tab.page_selection = Some((range.start, range.end));
            self.redraw = true;
            return;
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            match tab.comparison.as_mut().filter(|view| view.reference_focus) {
                Some(comparison) => comparison.left.select_range(range),
                None => tab.document.select_range(range),
            }
        }
        self.show_selection();
    }

    /// Scroll as little as it takes to show what is selected.
    fn show_selection(&mut self) {
        self.fit_rows(self.viewport_columns);
        // The caret stands after the match, and only showing it would leave a match before the
        // window's left edge unseen.
        if !self.wrapping() {
            if let Some(tab) = self.active_tab() {
                let document = tab.searched();
                let start = document.selection_anchor();
                let line = document.position_of(start).line;
                let column = crate::document::display_column(
                    document.line(line),
                    start - document.line_start(line),
                );
                self.scroll_column.reveal(column, 1, self.caret_columns());
            }
        }
        self.ensure_caret_visible();
        self.redraw = true;
    }

    fn step_history(&mut self, step: impl FnOnce(&mut Document) -> bool) {
        let index = self.active;
        let mut rewritten = None;
        if let Some(tab) = self.tabs.get_mut(index) {
            if step(&mut tab.document) {
                tab.touched(Instant::now());
                // Stepping over a reload can change how the file is written,
                // which the record has to say for the text to come back so.
                let mut record = tab.record.clone();
                record.sync_document(&tab.document, record.disk, tab.document.is_modified());
                if tab.comparison.is_none()
                    && (record.line_ending, record.encoding)
                        != (tab.record.line_ending, tab.record.encoding)
                {
                    tab.record.line_ending = record.line_ending;
                    tab.record.encoding = record.encoding;
                    rewritten = Some(record);
                }
            }
        }
        if rewritten.is_some() {
            self.request_protection(index, true, rewritten, AfterProtect::Nothing);
            self.poll_store();
        }
        self.after_edit();
    }

    fn after_edit(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.measure();
            self.page_edited = tab.rendering();
        }
        // Text that moved took the matches with it, so they are found again
        // before anything is drawn over them.
        self.relook();
        // Must call fit_rows before ensure_caret_visible because edits invalidate wrapped rows;
        // repeating the same width is a cheap memoized check.
        self.fit_rows(self.viewport_columns);
        self.ensure_caret_visible();
        self.redraw = true;
    }

    pub fn ensure_caret_visible(&mut self) {
        if self.reference_has_focus() {
            self.ensure_reference_visible();
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let caret = tab.document.caret();
        let (row, column) = (tab.row_of(caret), tab.column_of(caret));
        let (rows, columns) = (self.rows_extent(), self.columns_extent());
        self.scroll_row.reveal(row, 1, rows);
        self.scroll_column.reveal(column, 1, columns);
    }

    pub(crate) fn clamp_scroll(&mut self) {
        if self.tabs.get(self.active).is_none() {
            return;
        }
        let (rows, columns) = (self.rows_extent(), self.columns_extent());
        self.scroll_row.clamp(rows);
        self.scroll_column.clamp(columns);
    }

    pub fn rows_extent(&self) -> Extent {
        text_rows(
            self.composition_row_count(self.active_tab().map_or(0, Tab::row_count)),
            self.viewport_rows,
        )
    }

    pub fn columns_extent(&self) -> Extent {
        text_columns(
            self.active_tab().map_or(0, Tab::longest_line),
            self.viewport_columns,
            self.wrapping(),
        )
    }

    /// [`App::columns_extent`] of the side of a comparison that has the keyboard.
    pub(super) fn caret_columns(&self) -> Extent {
        let columns = self.columns_extent();
        if self.reference_has_focus() {
            Extent::new(columns.content, self.reference_columns)
        } else {
            columns
        }
    }

    fn rows_bar(&self) -> Extent {
        text_bar(
            self.composition_row_count(self.active_tab().map_or(0, Tab::row_count)),
            self.viewport_rows,
        )
    }

    fn columns_bar(&self) -> Extent {
        text_bar(
            self.active_tab().map_or(0, Tab::longest_line),
            self.viewport_columns,
        )
    }

    /// How far the rendered page in front scrolls, in pixels: the page and
    /// the margin round it, of which the page's window shows its height.
    pub fn page_extent(&self) -> Extent {
        let margin = view::PAGE_MARGIN * self.scale.max(1);
        let height = self
            .active_tab()
            .and_then(Tab::page)
            .map_or(0, |page| page.height);
        Extent::pixels(height + 2 * margin, self.page_view)
    }

    /// One key as the compositor hands it on. The search reads it first, by
    /// its keysym, because F3 has no name of its own in a [`KeyPress`].
    pub fn key_event(&mut self, keysym: u32, utf8: Option<&str>, modifiers: TextFieldModifiers) {
        self.key_with(&KeyPress::read(keysym, utf8, modifiers), Some(keysym));
    }

    #[cfg(test)]
    pub fn key(&mut self, key: &KeyPress) {
        self.key_with(key, None);
    }

    pub fn note_input(&mut self) {
        self.focus_intent = self.focus_intent.wrapping_add(1);
    }

    pub fn note_key_input(&mut self, keysym: u32) {
        if !(0xffe1..=0xffee).contains(&keysym) && keysym != 0xfe03 {
            self.note_input();
        }
    }

    /// Forget which side of a byte each caret was drawn on and the column it was keeping. Both
    /// belong to the side that has the keyboard: the draft, or a comparison's reference.
    fn forget_caret_geometry(&mut self) {
        self.editor_affinities.clear();
        self.editor_goals.clear();
    }

    fn key_with(&mut self, key: &KeyPress, keysym: Option<u32>) {
        self.cancel_composition();
        self.forget_caret_geometry();
        if let Some(keysym) = keysym {
            self.note_key_input(keysym);
        } else {
            self.note_input();
        }
        self.redraw = true;
        self.dismiss_tab_tip();
        if self.choosing() {
            return;
        }
        if self.spelling_panel_open() {
            self.spelling_panel_key(key);
            return;
        }
        if self.modal.is_some() {
            self.modal_key(key);
            return;
        }
        if let Some(entry) = self.window_commands().matching_press(key) {
            if matches!(
                entry.action,
                seeddesk_app_documents::commands::ordering::BACKWARD
                    | seeddesk_app_documents::commands::ordering::FORWARD
            ) {
                if entry.enabled {
                    self.run_window_command(entry.action);
                }
                return;
            }
        }
        if key.named == Some(Key::Escape) {
            self.tab_reorder.cancel();
        }
        self.settle_replace();
        // Escape puts the search away, whichever of the two the typing was
        // going into; Enter, F3 and the arrows step while it has the keys.
        let keysym = keysym.or_else(|| find_keysym(key));
        let find = seeddesk_app_documents::commands::find_commands(
            &self.find,
            crate::messages::text("Find"),
        );
        if let Some(entry) = keysym.and_then(|symbol| find.matching(key, symbol)) {
            if entry.enabled || self.find_defers(entry.action) {
                self.find_asked(entry.action);
            }
            return;
        }
        if key.named == Some(Key::Escape) {
            self.cancel_comparison_read();
            self.cancel_authoring();
            self.cancel_spelling();
            self.focus_draft();
            if let Some(tab) = self.active_tab_mut() {
                tab.document.collapse_to_primary();
                tab.page_selection = None;
            }
            return;
        }
        if self.typing_in_find() && self.find_key(key) {
            return;
        }
        if self.typing_in_find() && key.named == Some(Key::Enter) {
            // Whatever is held with it, it breaks no line of the text behind the search box.
            return;
        }
        // The function keys have no name of their own in a [`KeyPress`] either.
        if let Some(entry) = self.command_table().matching(key, keysym.unwrap_or(0)) {
            let command = entry.action;
            if self.typing_in_find() && command.edits_lines() {
                // The lines behind the search box are not what is being typed in.
            } else if entry.enabled {
                self.run_command(command);
            } else if command.edits_lines() {
                self.explain_line_command(command);
            }
            return;
        }
        if self.reference_has_focus() {
            if let Some(motion) = key.named.and_then(|named| {
                navigation_motion(named, key.modifiers.control, self.viewport_rows.max(1))
            }) {
                self.move_reference_caret(motion, key.modifiers.shift);
            }
            return;
        }
        if self
            .active_tab()
            .is_some_and(|tab| self.local_note_deletion_blocks(&tab.record.id))
        {
            self.editing_blocked();
            return;
        }
        if self.active_tab().is_some_and(Tab::rendering) {
            self.page_key(key);
            return;
        }
        if self.active_tab().is_some_and(|t| {
            self.viewer() || t.snapshot.is_some() || t.content_state != ContentState::Ready
        }) && (!matches!(
            key.named,
            Some(
                Key::Left
                    | Key::Right
                    | Key::Up
                    | Key::Down
                    | Key::Home
                    | Key::End
                    | Key::PageUp
                    | Key::PageDown
            )
        ) || key.modifiers.alt)
        {
            self.editing_blocked();
            return;
        }
        if let Some(named) = key.named {
            self.named_key(named, key.modifiers);
            return;
        }
        if key.modifiers.control || key.modifiers.alt || key.modifiers.logo {
            return;
        }
        if let Some(text) = &key.text {
            let text = text.clone();
            if text.chars().any(|character| !character.is_control()) {
                if let Some(tab) = self.active_tab_mut() {
                    tab.document.insert(&text);
                    tab.touched(Instant::now());
                }
                self.after_edit();
            }
        }
    }

    fn page_key(&mut self, key: &KeyPress) {
        let line = self.page_line;
        let page = (self.page_view - line).max(line);
        let step = match key.named {
            Some(Key::Up) => -line,
            Some(Key::Down) => line,
            Some(Key::PageUp) => -page,
            Some(Key::PageDown) => page,
            Some(Key::Home) => i32::MIN / 2,
            Some(Key::End) => i32::MAX / 2,
            // A rendered page has no caret to move sideways and nothing for
            // the other keys of the shared vocabulary to do.
            Some(
                Key::Left
                | Key::Right
                | Key::Tab
                | Key::Escape
                | Key::F2
                | Key::F5
                | Key::F6
                | Key::F8
                | Key::Menu
                | Key::Space
                | Key::Plus
                | Key::Minus
                | Key::Character,
            ) => return,
            Some(Key::Enter | Key::Backspace | Key::Delete) => {
                self.editing_blocked();
                return;
            }
            None => {
                if !key.modifiers.control
                    && !key.modifiers.alt
                    && key
                        .text
                        .as_ref()
                        .is_some_and(|text| text.chars().any(|character| !character.is_control()))
                {
                    self.editing_blocked();
                }
                return;
            }
        };
        let extent = self.page_extent();
        if let Some(tab) = self.active_tab_mut() {
            tab.markdown_scroll
                .scroll_by(isize::try_from(step).unwrap_or(0), extent);
        }
    }

    /// Whether the text cannot be typed into, and say why.
    fn editing_blocked(&mut self) -> bool {
        if self.changes_blocked() {
            return true;
        }
        if self.active_tab().is_some_and(Tab::rendering) {
            self.report(crate::messages::notice(
                "Turn off Render Markdown to edit this file.",
                &[],
            ));
            return true;
        }
        false
    }

    /// Whether nothing at all may change the text, and say why.
    fn changes_blocked(&mut self) -> bool {
        if self.viewer() {
            self.report(crate::messages::notice("This temporary Notepad window is read only. Open an ordinary Notepad window to edit text.", &[]));
            return true;
        }
        if let Some(tab) = self.active_tab().filter(|tab| tab.snapshot.is_some()) {
            let notice = if tab.comparison.is_some() {
                "This captured comparison is read only."
            } else {
                "This captured text is read only."
            };
            self.report(crate::messages::notice(notice, &[]));
            return true;
        }
        if self
            .active_tab()
            .is_some_and(|tab| self.local_note_deletion_blocks(&tab.record.id))
        {
            self.report(crate::messages::notice(
                "This note is being deleted. Wait for the result before editing it.",
                &[],
            ));
            return true;
        }
        if self
            .active_tab()
            .is_some_and(|t| t.content_state != ContentState::Ready)
        {
            self.report_trouble(crate::messages::notice("This note is read only until its text can be read. Copy the text, choose Retry, or save damaged text as a new note.", &[]));
            true
        } else if self.reference_has_focus() {
            self.report(crate::messages::notice(
                "The reference is read only. Select the draft to edit it.",
                &[],
            ));
            true
        } else {
            false
        }
    }

    fn named_key(&mut self, named: Key, modifiers: TextFieldModifiers) {
        if named == Key::Tab {
            if self.typing_in_find() {
                // Find takes **Tab** itself; with **Shift** it leaves the box the same way,
                // rather than changing the text behind it.
                self.find_asked(Asked::Leave);
                return;
            }
            if modifiers.shift {
                self.run_text_tool(text_tools::Tool::Unindent);
                return;
            }
            if self.selection_spans_lines() {
                self.run_text_tool(text_tools::Tool::Indent);
                return;
            }
        }
        let extend = modifiers.shift;
        let word = modifiers.control;
        let rows = self.viewport_rows.max(1).saturating_sub(1);
        // Several carets each move through the text by its own lines; the
        // row-by-row paths below follow the one caret the window scrolls to.
        let several = self
            .active_tab()
            .is_some_and(|tab| tab.document.has_extra_carets());
        if !several && self.move_off_the_edge(named, extend) {
            self.after_edit();
            return;
        }
        // When wrapped, Up/Down move by visual screen rows rather than logical lines so a single
        // Down does not skip an entire multi-row wrapped paragraph.
        if self.wrapping() && !several {
            let by_rows = match named {
                Key::Up => Some(-1),
                Key::Down => Some(1),
                Key::PageUp => Some(-(rows.max(1) as isize)),
                Key::PageDown => Some(rows.max(1) as isize),
                _ => None,
            };
            if let Some(rows) = by_rows {
                self.move_rows(rows, extend);
                self.after_edit();
                return;
            }
            if matches!(named, Key::Home | Key::End) && !word && self.move_along_row(named, extend)
            {
                self.after_edit();
                return;
            }
        }
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        match named {
            Key::Enter => {
                tab.document.insert_new_line();
                tab.touched(Instant::now());
            }
            Key::Tab => {
                tab.document.insert("\t");
                tab.touched(Instant::now());
            }
            Key::Backspace => {
                tab.document.delete_backward(word);
                tab.touched(Instant::now());
            }
            Key::Delete => {
                tab.document.delete_forward(word);
                tab.touched(Instant::now());
            }
            other => {
                // Escape, and the keys the editor gives no meaning to.
                let Some(motion) = navigation_motion(other, word, rows.max(1)) else {
                    return;
                };
                tab.document.move_caret(motion, extend);
            }
        }
        self.after_edit();
    }

    /// Up on the first line/row jumps to text start and Down on the last jumps to text end instead
    /// of stopping; returns whether that edge jump occurred.
    fn move_off_the_edge(&mut self, named: Key, extend: bool) -> bool {
        let Some(tab) = self.tabs.get(self.active) else {
            return false;
        };
        let caret = tab.document.caret();
        // While lines are broken to fit, the ends of the text are the first
        // and last rows on the window rather than the first and last lines.
        let (first, last) = if self.wrapping() {
            let row = tab.row_of(caret);
            (row == 0, row + 1 >= tab.row_count())
        } else {
            let line = tab.document.position_of(caret).line;
            (line == 0, line + 1 >= tab.document.line_count())
        };
        let target = match named {
            Key::Up if first => 0,
            Key::Down if last => tab.document.text().len(),
            _ => return false,
        };
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        tab.document.place_caret(target, extend);
        // The caret was put somewhere of its own rather than carried down a
        // column, so the next **Up** or **Down** starts its run afresh.
        self.preferred_column = None;
        true
    }

    fn move_rows(&mut self, rows: isize, extend: bool) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let caret = tab.document.caret();
        // A run of Up or Down keeps the column it started in, so passing a
        // short row does not drag the caret left for good.
        let column = match self.preferred_column {
            Some((at, remembered)) if at == caret => remembered,
            _ => tab.column_of(caret),
        };
        let target = tab
            .row_of(caret)
            .saturating_add_signed(rows)
            .min(tab.row_count().saturating_sub(1));
        let offset = tab.offset_in_row(target, column);
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.document.place_caret(offset, extend);
        self.preferred_column = Some((tab.document.caret(), column));
    }

    /// Send the caret to one end of the row it is on. Answers whether that was
    /// somewhere the whole line's own ends are not, because on the first and
    /// last row of a line **Home** and **End** still belong to the line.
    fn move_along_row(&mut self, named: Key, extend: bool) -> bool {
        let Some(tab) = self.tabs.get(self.active) else {
            return false;
        };
        let index = tab.row_of(tab.document.caret());
        let row = tab.row(index);
        let width = display_width(tab.document.line(row.line));
        let offset = match named {
            Key::Home if row.start > 0 => tab.row_start(index),
            Key::End if row.end < width => tab.row_end(index),
            _ => return false,
        };
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        tab.document.place_caret(offset, extend);
        true
    }

    /// A key while the search box is what is being typed into. Answers
    /// whether the box took it, because a window shortcut still belongs to
    /// the window while a search is open.
    fn find_key(&mut self, key: &KeyPress) -> bool {
        if let Some(field_key) = field_key(key) {
            let request = self
                .find
                .typed_field_mut()
                .and_then(|field| crate::field::request(field.key(field_key, key.modifiers)));
            if let Some(request) = request {
                self.find_request(request);
            }
            self.find_typed();
            return true;
        }
        if key.modifiers.control || key.modifiers.alt || key.modifiers.logo {
            return false;
        }
        let Some(text) = &key.text else {
            return false;
        };
        if !text.chars().any(|character| !character.is_control()) {
            return false;
        }
        if let Some(field) = self.find.typed_field_mut() {
            field.insert(text);
        }
        self.find_typed();
        true
    }

    fn find_request(&mut self, request: FieldRequest) {
        let selected = self
            .find
            .typed_field()
            .filter(|field| field.has_selection())
            .map(|field| field.selected().to_owned());
        self.apply_field_clipboard(request, selected, |app| {
            if let Some(field) = app.find.typed_field_mut() {
                field.take_selection();
            }
        });
    }

    fn apply_field_clipboard(
        &mut self,
        request: FieldRequest,
        selected: Option<String>,
        cut: impl FnOnce(&mut Self),
    ) {
        match request {
            FieldRequest::Copy | FieldRequest::Cut => {
                if let Some(text) = selected {
                    self.effects.push(Effect::OfferClipboard(text));
                    if request == FieldRequest::Cut {
                        cut(self);
                    }
                }
            }
            FieldRequest::Paste => self.request_paste(),
        }
    }

    pub(super) fn field_key_press(
        &mut self,
        key: &KeyPress,
        ignore_logo: bool,
        mut field: impl FnMut(&mut Self) -> Option<&mut crate::field::TextField>,
    ) {
        if let Some(field_key) = field_key(key) {
            let request = field(self).and_then(|field| field.key(field_key, key.modifiers));
            if let Some(request) = request {
                self.field_request(request);
            }
            return;
        }
        if !key.modifiers.control && !key.modifiers.alt && (!ignore_logo || !key.modifiers.logo) {
            if let Some(text) = &key.text {
                if let Some(field) = field(self) {
                    field.insert(text);
                }
            }
        }
    }

    fn modal_key(&mut self, key: &KeyPress) {
        if let Some(action) = self
            .window_commands()
            .matching_press(key)
            .map(|entry| entry.action)
        {
            self.run_window_command(action);
            return;
        }
        if matches!(self.modal, Some(Modal::Name(_))) {
            self.field_key_press(key, false, |app| match app.modal.as_mut() {
                Some(Modal::Name(prompt)) => Some(&mut prompt.field),
                _ => None,
            });
            return;
        }
        let Some(named) = key.named else {
            return;
        };
        match self.modal.as_mut() {
            Some(Modal::Action { question, .. }) => match question.key(named, key.modifiers) {
                question::Outcome::Answered(answer) => {
                    let Some(Modal::Action { action, .. }) = self.modal.take() else {
                        unreachable!()
                    };
                    self.answer_action(answer, action);
                }
                question::Outcome::Changed => self.redraw = true,
                question::Outcome::Nothing => {}
            },
            // The shared question's keys: Enter gives the answer that has
            // the keys, which is **Save** until somebody moves off it, and
            // Tab and the arrows walk the answers.
            Some(Modal::Confirm(confirm)) => match confirm.question.key(named, key.modifiers) {
                question::Outcome::Answered(answer) => {
                    let target = confirm.target.clone();
                    let deleting_local_note = confirm.deleting_local_note;
                    self.modal = None;
                    self.answer_confirmation(answer, &target, deleting_local_note);
                }
                question::Outcome::Changed => self.redraw = true,
                question::Outcome::Nothing => {}
            },
            Some(Modal::Name(_)) | None => {}
        }
    }

    fn field_request(&mut self, request: FieldRequest) {
        let selected = if self.spelling_panel_open() {
            self.spelling_panel
                .replacement
                .selected_text()
                .map(str::to_owned)
        } else {
            match self.modal.as_ref() {
                Some(Modal::Name(prompt)) => prompt.field.selected_text().map(str::to_owned),
                _ => None,
            }
        };
        self.apply_field_clipboard(request, selected, |app| {
            if app.spelling_panel_open() {
                app.spelling_panel.replacement.insert("");
            } else if let Some(Modal::Name(prompt)) = app.modal.as_mut() {
                prompt.field.insert("");
            }
        });
    }

    /// Act on what File Explorer answered. A file chosen to save to was
    /// asked about there already if it was in the way.
    fn settle_origin(&mut self, saving: bool, origin: Option<(String, u64)>, answer: Answer) {
        match answer {
            Answer::Cancelled => {}
            Answer::Unavailable(reason) => self.report_trouble(reason),
            Answer::Files { files, replace, .. } => {
                let Some(path) = files.into_iter().next() else {
                    return;
                };
                if saving {
                    let Some(index) = origin.and_then(|(id, document)| {
                        self.tabs.iter().position(|tab| {
                            tab.record.id == id && tab.document.version().document == document
                        })
                    }) else {
                        self.report_trouble(crate::messages::notice("The document that asked to save has closed or was replaced. Choose Save as again for the current document.", &[]));
                        return;
                    };
                    self.tabs[index].chosen_free = (!replace.contains(&path)).then(|| path.clone());
                    self.write_file(index, &path);
                } else {
                    self.open_path(&path);
                }
            }
            Answer::Item { place, id } => match place {
                crate::chooser::LIBRARY_PLACE => self.open_library(&id),
                crate::chooser::RECENT_PLACE => self.open_path(&Recent::chosen(&id)),
                _ => {}
            },
        }
        self.redraw = true;
    }

    /// Converts compositor-scaled pointer coordinates back to logical pixels used by shared
    /// widgets; mixing scaled and logical units causes hit-testing to miss drawn controls.
    pub(crate) fn logical_point(&self, x: f64, y: f64) -> (f64, f64) {
        let scale = f64::from(self.scale.max(1));
        (x / scale, y / scale)
    }

    fn apply_name(
        &mut self,
        target: &str,
        name: &str,
        close_after: bool,
    ) -> Result<(), crate::messages::Notice> {
        let index = self
            .tab_index(target)
            .ok_or_else(|| crate::messages::notice("This tab has closed.", &[]))?;
        if self.local_note_deletion_blocks(target) {
            return Err(crate::messages::notice(
                "This note is being deleted. Wait for the result before editing it.",
                &[],
            ));
        }
        if name.is_empty() {
            return Err(crate::messages::notice("A Notepad file needs a name.", &[]));
        }
        // The name is kept once the store has the text and the record with
        // it; the question stays until then and says why if it cannot.
        let mut record = self.current_record(index);
        record.backing = Backing::Local {
            name: Some(name.to_owned()),
            saved: true,
        };
        self.naming = Some(target.to_owned());
        self.request_protection(
            index,
            true,
            Some(record),
            AfterProtect::Rename {
                name: name.to_owned(),
                close_after,
            },
        );
        self.poll_store();
        self.redraw = true;
        Ok(())
    }

    fn accept_name(&mut self) {
        match &self.modal {
            Some(Modal::Name(prompt)) => match prompt.ask {
                Ask::Line => return self.accept_line(),
                Ask::Name => {}
            },
            _ => return,
        }
        if self.naming.is_some() {
            return;
        }
        let Some(Modal::Name(prompt)) = &self.modal else {
            return;
        };
        let target = prompt.target.clone();
        let name = prompt.field.text().trim().to_owned();
        let close_after = prompt.close_after;
        if let Err(error) = self.apply_name(&target, &name, close_after) {
            if let Some(Modal::Name(prompt)) = &mut self.modal {
                prompt.complaint = Some(error.render());
                prompt.complaint_notice = Some(error);
            }
        }
        self.redraw = true;
    }

    pub fn answer(&mut self, answer: Unsaved, target: &str) {
        let Some(index) = self.tab_index(target) else {
            return;
        };
        match answer {
            Unsaved::Cancel => self.keep_waiting_tabs(),
            Unsaved::Discard => self.close_tab_view_with_discard(index, false, true),
            Unsaved::Save => {
                if index != self.active {
                    self.select_tab(index);
                }
                self.save_active(true);
            }
        }
        self.redraw = true;
    }

    /// Offers logical-pixel pointer events to the comparison divider first; modal panels and active
    /// File Explorer choosers block divider input and release any held divider drag.
    pub fn divider_pointer(
        &mut self,
        layout: &Layout,
        position: (f64, f64),
        kind: &PointerEventKind,
    ) -> split_pane::Pointed {
        let in_front = self.modal.is_some() || self.spelling_panel_open() || self.choosing();
        let Some(panes) = layout.comparison.filter(|_| !in_front) else {
            let mut redraw = self.compare_split.leave();
            if matches!(kind, PointerEventKind::Release { button, .. } if *button == BTN_LEFT) {
                redraw |= self.compare_split.release().redraw;
            }
            if layout.comparison.is_none() {
                redraw |= self.compare_split.give_keys_back();
            }
            self.redraw |= redraw;
            return split_pane::Pointed {
                taken: false,
                redraw,
            };
        };
        if !self
            .moved_controls
            .enabled(&Control::ComparisonDivider, seeddesk_ui::clock::behaviour())
        {
            self.compare_split.release();
            // A press anywhere the divider would have taken one goes to neither side. Motion and
            // letting go still reach the window, which may be in the middle of a drag.
            let (x, y) = {
                let scale = f64::from(self.scale.max(1));
                (position.0 * scale, position.1 * scale)
            };
            return split_pane::Pointed {
                taken: matches!(kind, PointerEventKind::Press { .. })
                    && panes.split.grip.holds(x, y),
                redraw: false,
            };
        }
        let pointed = self.compare_split.pointer_at(&panes.split, position, kind);
        self.redraw |= pointed.redraw;
        pointed
    }

    /// Routes F8 (to focus divider) and arrow keys while focused to the comparison divider;
    /// suppressed whenever a modal, spelling panel, or File Explorer chooser is open.
    pub fn divider_key(&mut self, layout: &Layout, key: Key, control: bool) -> bool {
        if self.modal.is_some() || self.spelling_panel_open() || self.choosing() {
            return false;
        }
        let Some(panes) = layout.comparison else {
            self.compare_split.give_keys_back();
            return false;
        };
        let taken =
            split_pane::key_in_window(&mut [(&mut self.compare_split, &panes.split)], key, control);
        self.redraw |= taken;
        taken
    }

    pub fn pointer_moved(&mut self, layout: &Layout, x: f64, y: f64) {
        self.pointer_moved_at(layout, x, y, Instant::now());
    }

    pub fn pointer_moved_at(&mut self, layout: &Layout, x: f64, y: f64, now: Instant) {
        self.pointer = Some((x, y));
        self.tab_pointer(layout.tabs.holds(x, y));
        if let Some(band) = &layout.notice {
            if let Some(bar) = band.scrollbar.filter(|_| {
                self.moved_controls
                    .enabled(&Control::NoticeScrollbar, seeddesk_ui::clock::behaviour())
            }) {
                self.redraw |= self.notice_scroll.drag(bar, x, y, band.extent);
            }
        }
        if self.choosing() {
            return;
        }
        if layout.tabs.reorder_motion(&mut self.tab_reorder, x, y) {
            self.redraw = true;
        }
        if self.tab_reorder.dragging() {
            self.buttons.cancel();
        }
        let control = view::control_at(layout, x, y);
        let tab = match control.as_ref() {
            Some(Control::Tab(id)) => layout.tab_ids.iter().position(|(shown, _)| shown == id),
            _ => None,
        };
        self.redraw |= self.tab_rest.pointer_over(tab, now);
        if self.hovered != control {
            let left = std::mem::replace(&mut self.hovered, control.clone());
            self.looks.extend(left.into_iter().chain(control));
        }
        if self.modal.is_none()
            && self.drag.is_some()
            && !self.moved_controls.enabled(
                if matches!(self.drag, Some(Drag::ReferenceSelect { .. })) {
                    &Control::Reference
                } else {
                    &Control::Editor
                },
                seeddesk_ui::clock::behaviour(),
            )
        {
            return;
        }
        match self.drag.clone() {
            Some(Drag::ReferenceSelect {
                anchor,
                whole_words,
            }) => {
                if let Some(offset) = view::reference_offset_at(self, layout, x, y) {
                    self.drag_reference_to(anchor, offset, whole_words);
                }
            }
            Some(Drag::Carets {
                base,
                mut touched,
                last,
            }) => {
                self.carets_to(layout, x, y, base, &mut touched, last);
            }
            Some(Drag::Select {
                anchor,
                whole_words,
            }) => {
                if let Some(offset) = view::offset_at(self, layout, x, y) {
                    let Some(tab) = self.tabs.get_mut(self.active) else {
                        return;
                    };
                    if whole_words {
                        let word = tab.document.word_at(offset);
                        let anchor_word = tab.document.word_at(anchor);
                        let range =
                            word.start.min(anchor_word.start)..word.end.max(anchor_word.end);
                        tab.document.select_range(range);
                    } else {
                        tab.document.select_range(anchor..offset);
                    }
                    self.redraw = true;
                }
            }
            Some(Drag::PageSelect {
                anchor,
                whole_words,
            }) => {
                if let Some(offset) = view::page_offset_at(self, layout, x, y) {
                    if let Some(tab) = self.tabs.get_mut(self.active) {
                        tab.page_selection = if whole_words {
                            tab.page().map(|page| {
                                word_span_endpoints(
                                    page.word_at(offset),
                                    page.word_at(anchor),
                                    offset < anchor,
                                )
                            })
                        } else {
                            Some((anchor, offset))
                        };
                    }
                    if offset != anchor {
                        // Words are being selected, whatever the press went down on.
                        self.page_press = None;
                    }
                    self.redraw = true;
                }
            }
            Some(Drag::Scroll { vertical }) => {
                self.redraw |= self.drive_scrollbar(layout, vertical, x, y, false);
            }
            None => {}
        }
    }

    pub fn update_tab_tip(&mut self, now: Instant) -> bool {
        if self.tab_tips_held() {
            return false;
        }
        let shown = self.tab_rest.tick(now);
        self.redraw |= shown;
        shown
    }

    /// Returns None while tab_tips_held() (drag, modal, spelling panel, or chooser) is active;
    /// returning a due delay for a suppressed tip would wake the event loop in a tight spin.
    pub fn tab_tip_wait(&self, now: Instant) -> Option<Duration> {
        if self.tab_tips_held() {
            return None;
        }
        self.tab_rest.wait(now)
    }

    fn tab_tips_held(&self) -> bool {
        self.drag.is_some()
            || self.modal.is_some()
            || self.spelling_panel_open()
            || self.choosing()
            || self.context_menu.is_some()
    }

    pub fn tab_tip(&self) -> Option<usize> {
        self.tab_rest.shown().copied()
    }

    pub fn tab_tip_text(&self) -> Option<String> {
        let shown = self.shown_tabs.get(self.tab_tip()?)?;
        let index = self.tab_index(&shown.id)?;
        Some(
            self.tab_path(index)
                .unwrap_or_else(|| self.tabs[index].subtitle()),
        )
    }

    fn dismiss_tab_tip(&mut self) {
        self.redraw |= self.tab_rest.dismiss();
    }

    pub fn pointer_left(&mut self) {
        self.tab_pointer(false);
        self.notice_scroll.release();
        self.tab_reorder.cancel();
        self.pointer = None;
        self.link = None;
        self.task = None;
        self.pressed_link = None;
        self.page_press = None;
        self.hovered = None;
        self.dismiss_tab_tip();
        self.buttons.cancel();
        self.last_editor_click = None;
        self.last_empty_tab_strip_click = None;
        self.middle_pressed_tab = None;
        self.redraw = true;
    }

    fn ask_save_permission(
        &mut self,
        mut job: Box<crate::saves::Job>,
        problem: crate::saves::Problem,
    ) {
        if self.modal.is_some() || self.choosing() {
            self.save_questions.push_back((job, problem));
            return;
        }
        use seeddesk_app_documents::document::{question::Choice, Question};
        use seeddesk_app_widgets::controls::Look;
        let Some(index) = self.tab_index(&job.id) else {
            return;
        };
        if self.tabs[index].save_ticket != job.ticket {
            return;
        }
        self.withdraw_close();
        self.tabs[index].document.mark_unsaved();
        let rollback = self.put_back_after_failed_save(index);
        self.request_protection(index, true, rollback, AfterProtect::Nothing);
        let access_question = match problem {
            crate::saves::Problem::Changed(_) => false,
            crate::saves::Problem::Access(change) => {
                job.access_consent.get_or_insert(*change);
                true
            }
            crate::saves::Problem::Failed(reason) => {
                self.report_trouble(reason);
                return;
            }
        };
        let compare = !access_question
            && matches!(&self.tabs[index].record.backing, Backing::File { path } if path == &job.path);
        let action = PendingAction::Save(job, access_question);
        let Some((title, message, proceed)) = action_words(&action) else {
            return;
        };
        let mut choices = vec![Choice::new(
            ActionAnswer::Cancel,
            crate::messages::text("Cancel"),
            Look::Plain,
        )];
        if compare {
            choices.push(Choice::new(
                ActionAnswer::Compare,
                crate::messages::text("Compare"),
                Look::Plain,
            ));
        }
        choices.push(Choice::new(ActionAnswer::Proceed, proceed, Look::Danger));
        self.modal = Some(Modal::Action {
            question: Box::new(Question::new(title, message, choices, 0)),
            action,
        });
        self.redraw = true;
    }

    fn follow_link(&mut self, link: Link) {
        let Some((_, asks)) = deceptive_link(&link) else {
            self.refuse_link();
            return;
        };
        if !asks {
            self.effects.push(Effect::OpenLink(link.address));
            return;
        }
        let action = PendingAction::OpenLink(link.address);
        let Some((title, message, proceed)) = action_words(&action) else {
            return;
        };
        let question = Question::new(
            title,
            message,
            vec![
                question::Choice::new(
                    ActionAnswer::Cancel,
                    crate::messages::text("Cancel"),
                    seeddesk_app_widgets::controls::Look::Plain,
                ),
                question::Choice::new(
                    ActionAnswer::Proceed,
                    proceed,
                    seeddesk_app_widgets::controls::Look::Primary,
                ),
            ],
            0,
        )
        .initially_focused(0);
        self.modal = Some(Modal::Action {
            question: Box::new(question),
            action,
        });
        self.redraw = true;
    }

    pub(crate) fn answer_action(&mut self, answer: ActionAnswer, action: PendingAction) {
        match action {
            PendingAction::Save(mut job, _) => {
                let Some(index) = self.tab_index(&job.id) else {
                    return;
                };
                if self.tabs[index].save_ticket != job.ticket
                    || self.tabs[index].document.version() != job.revision
                {
                    self.report_trouble(crate::messages::notice("This draft changed while the question was open. Review it and choose Save again.", &[]));
                    return;
                }
                match answer {
                    ActionAnswer::Cancel => {}
                    ActionAnswer::Compare => {
                        self.active = index;
                        self.request_comparison(ComparisonAction::Show);
                    }
                    ActionAnswer::Proceed => {
                        let Some(ticket) = self.admit_save(index, Some(&job.path)) else {
                            return;
                        };
                        job.ticket = ticket;
                        job.intent =
                            seeddesk_app_documents::document::save_order::Intent::capture();
                        self.queue_file_save(index, *job);
                    }
                }
            }
            PendingAction::Reload { id, versions, .. } => {
                let Some(index) = self.tab_index(&id) else {
                    return;
                };
                if answer == ActionAnswer::Cancel {
                    self.redraw = true;
                    return;
                }
                if index != self.active {
                    self.select_tab(index);
                }
                if answer == ActionAnswer::Compare {
                    self.request_comparison(ComparisonAction::Show);
                } else {
                    // The file is read again, so what is loaded is what it
                    // holds now; only these versions may be lost to it.
                    self.tabs[index].reload_consent = Some(versions);
                    self.request_comparison(ComparisonAction::Reload);
                }
            }
            PendingAction::OpenLink(address) => {
                if answer == ActionAnswer::Proceed {
                    self.effects.push(Effect::OpenLink(address));
                }
            }
        }
        self.redraw = true;
    }

    pub fn set_control_held(&mut self, held: bool) {
        self.control_held = held;
    }

    /// Resolves a Ctrl+click target at (x, y): rendered Markdown links use their target address,
    /// while literal URLs in text/words resolve to themselves.
    fn link_at(&self, layout: &Layout, x: f64, y: f64) -> Option<Pointed> {
        if self.choosing() || !matches!(view::control_at(layout, x, y), Some(Control::Editor)) {
            return None;
        }
        let tab = self.active_tab()?;
        if tab.rendering() {
            let (across, down) = view::page_point(self, layout, x, y)?;
            let page = tab.page()?;
            if let Some(target) = page.link_at(across, down) {
                return Some(if is_web_address(target) {
                    Pointed::Web(Link {
                        address: target.to_owned(),
                        written: None,
                        label: page.link_label_at(across, down).map(str::to_owned),
                    })
                } else {
                    Pointed::Elsewhere
                });
            }
            let (_, address) = rich_text::address_at(&page.text, page.character_at(across, down)?)?;
            return Some(Pointed::Web(Link {
                address,
                written: None,
                label: None,
            }));
        }
        let at = view::character_at(self, layout, x, y)?;
        let (written, address) = rich_text::address_at(tab.document.text(), at)?;
        Some(Pointed::Web(Link {
            address,
            written: Some(written),
            label: None,
        }))
    }

    /// Look again at what the pointer is on that a click follows: a web address while **Ctrl** is
    /// held, and on a rendered page, which has nothing to type into, a link or a task's box as it
    /// is. Answers whether the pointer is to look different.
    pub fn refresh_link(&mut self, layout: &Layout) -> bool {
        let rendering = self.active_tab().is_some_and(Tab::rendering);
        let at = self.pointer.filter(|_| {
            (self.drag.is_none() || self.page_press.is_some())
                && !self.print.active()
                && self.context_menu.is_none()
        });
        let found = at
            .filter(|_| self.control_held || rendering)
            .and_then(|(x, y)| match self.link_at(layout, x, y)? {
                Pointed::Web(link) => Some(link),
                Pointed::Elsewhere => None,
            });
        let task = at.and_then(|(x, y)| self.task_at(layout, x, y));
        let ticks = std::mem::replace(&mut self.task, task).is_some() != task.is_some();
        if found == self.link {
            return ticks;
        }
        self.link = found;
        self.redraw = true;
        true
    }

    /// Handles primary press with Ctrl held: captures web links for open-on-release, warns on
    /// unsupported link schemes, and returns false elsewhere for normal clicks.
    pub fn press_link(&mut self, layout: &Layout) -> bool {
        self.pressed_link = None;
        let Some((x, y)) = self.pointer else {
            return false;
        };
        match self.link_at(layout, x, y) {
            Some(Pointed::Web(link)) => {
                self.dismiss_tab_tip();
                self.last_editor_click = None;
                self.drag = None;
                self.pressed_link = Some(link);
                true
            }
            Some(Pointed::Elsewhere) => {
                self.refuse_link();
                true
            }
            None => false,
        }
    }

    fn refuse_link(&mut self) {
        self.report_trouble(crate::messages::notice(
            "This link does not lead to a web page, and Notepad opens only web pages.",
            &[],
        ));
    }

    /// The button came up again after going down on a link or a task's box of a rendered page:
    /// carry out what stands there, if it is still the same.
    fn release_on_page(&mut self, layout: &Layout, pressed: PagePress) {
        let Some((x, y)) = self.pointer else {
            return;
        };
        match pressed {
            PagePress::Task(at) if self.task_at(layout, x, y) == Some(at) => self.toggle_task(at),
            PagePress::Link(link) if self.link_at(layout, x, y).as_ref() == Some(&link) => {
                match link {
                    Pointed::Web(link) => self.follow_link(link),
                    Pointed::Elsewhere => self.refuse_link(),
                }
            }
            _ => {}
        }
    }

    /// Extends Alt-drag multi-caret placement across every row between the previous and current
    /// pointer positions so fast drags do not skip intermediate rows.
    fn carets_to(
        &mut self,
        layout: &Layout,
        x: f64,
        y: f64,
        base: Vec<Cursor>,
        touched: &mut std::collections::BTreeMap<usize, usize>,
        last: (usize, f64),
    ) {
        let Some((row, _)) = view::row_and_column_at(self, layout, x, y) else {
            return;
        };
        let across = (x - f64::from(layout.text.x)) / f64::from(layout.advance.max(1));
        let (from_row, from_across) = last;
        let Some(tab) = self.active_tab() else {
            return;
        };
        let rows = row.abs_diff(from_row);
        for step in 1..=rows.max(1) {
            let target = if row >= from_row {
                from_row + step.min(rows)
            } else {
                from_row - step.min(rows)
            };
            let fraction = if rows == 0 {
                1.0
            } else {
                step as f64 / rows as f64
            };
            let at = from_across + (across - from_across) * fraction;
            let column = self
                .scroll_column
                .offset()
                .saturating_add_signed(at.clamp(-1_000_000.0, 1_000_000.0).round() as isize);
            touched.insert(target, tab.offset_in_row(target, column));
        }
        let mut cursors = Vec::with_capacity(base.len() + touched.len());
        if let Some(current) = touched.get(&row) {
            cursors.push(Cursor::at(*current));
        }
        cursors.extend(base.iter().copied());
        cursors.extend(touched.values().map(|offset| Cursor::at(*offset)));
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.document.set_cursors(cursors);
        }
        self.drag = Some(Drag::Carets {
            base,
            touched: touched.clone(),
            last: (row, across),
        });
        self.redraw = true;
    }

    /// The primary button went down. `extend` says Shift is held, so a click
    /// in the editor keeps the selection's existing anchor. `time` is the
    /// input event's wrapping millisecond clock, independent of dispatch delay.
    #[cfg(test)]
    pub fn pointer_pressed(&mut self, layout: &Layout, time: u32, extend: bool) {
        self.pointer_pressed_with(layout, time, extend, false);
    }

    /// The primary button went down, with `add_caret` saying **Alt** is held:
    /// a click then puts one more caret where it lands, or takes away the one
    /// standing there, and a drag puts one on every row it crosses.
    pub fn pointer_pressed_with(
        &mut self,
        layout: &Layout,
        time: u32,
        extend: bool,
        add_caret: bool,
    ) {
        self.note_input();
        self.dismiss_tab_tip();
        let Some((x, y)) = self.pointer else {
            return;
        };
        if self.choosing() {
            return;
        }
        if layout.tabs.holds(x, y) {
            self.stable_tabs.press(());
        }
        if self.modal.is_none() && !self.spelling_panel_open() {
            layout.tabs.reorder_press(&mut self.tab_reorder, x, y);
        } else {
            self.tab_reorder.cancel();
        }
        let control = view::control_at(layout, x, y);
        if self.modal.is_none() && layout.inactive.iter().any(|rect| rect.holds(x, y))
            || !self
                .moved_controls
                .press(control.as_ref(), seeddesk_ui::clock::behaviour())
        {
            self.buttons.cancel();
            return;
        }
        if !matches!(control.as_ref(), Some(Control::Editor | Control::Reference))
            || matches!(control.as_ref(), Some(Control::Reference)) != self.reference_has_focus()
        {
            self.last_editor_click = None;
        }
        if !matches!(control.as_ref(), Some(Control::EmptyTabStrip)) {
            self.last_empty_tab_strip_click = None;
        }
        self.redraw = true;
        match control {
            Some(Control::Reference) => {
                self.press_reference(layout, x, y, time, extend);
            }
            Some(Control::Editor) => {
                self.focus_draft();
                // Clicking into the text is how the typing leaves the search
                // box while the band stays up.
                self.find.give_keys(false);
                if self.active_tab().is_some_and(Tab::rendering) {
                    self.press_page(layout, x, y, time, extend);
                    return;
                }
                let Some(offset) = view::offset_at(self, layout, x, y) else {
                    return;
                };
                if add_caret && !extend {
                    self.last_editor_click = None;
                    self.press_caret(layout, x, y, offset);
                    return;
                }
                let repeats = self.record_editor_click(time, offset, extend);
                let Some(tab) = self.tabs.get_mut(self.active) else {
                    return;
                };
                match repeats {
                    1 => {
                        let anchor = if extend {
                            tab.document.selection_anchor()
                        } else {
                            offset
                        };
                        tab.document.place_caret(offset, extend);
                        self.drag = Some(Drag::Select {
                            anchor,
                            whole_words: false,
                        });
                    }
                    2 => {
                        let word = tab.document.word_at(offset);
                        tab.document.select_range(word);
                        self.drag = Some(Drag::Select {
                            anchor: offset,
                            whole_words: true,
                        });
                    }
                    _ => {
                        let line = tab.document.position_of(offset).line;
                        let start = tab.document.line_start(line);
                        let end = (tab.document.line_end(line) + 1).min(tab.document.text().len());
                        tab.document.select_range(start..end);
                        self.drag = None;
                    }
                }
            }
            Some(
                control @ (Control::VerticalScrollbar
                | Control::HorizontalScrollbar
                | Control::ComparisonDivider),
            ) => {
                let vertical = control == Control::VerticalScrollbar;
                if self.drive_scrollbar(layout, vertical, x, y, true) {
                    self.drag = Some(Drag::Scroll { vertical });
                    self.redraw = true;
                }
            }
            Some(Control::NoticeScrollbar) => {
                if let Some(band) = &layout.notice {
                    if let Some(bar) = band.scrollbar {
                        self.notice_scroll.press(bar, x, y, band.extent);
                    }
                }
            }
            Some(Control::EmptyTabStrip) => {
                self.buttons.press(None);
                let radius = DOUBLE_CLICK_RADIUS * f64::from(self.scale.max(1));
                let double = self.last_empty_tab_strip_click.is_some_and(
                    |(when, previous_x, previous_y)| {
                        time.wrapping_sub(when) < DOUBLE_CLICK_MILLISECONDS
                            && (x - previous_x).hypot(y - previous_y) <= radius
                    },
                );
                if double {
                    self.last_empty_tab_strip_click = None;
                    self.new_local_tab();
                } else {
                    self.last_empty_tab_strip_click = Some((time, x, y));
                }
            }
            // A button of the search bar that could not be pressed then does nothing once it can.
            Some(Control::Find(part)) if !self.find.enabled(part) => {
                self.buttons.press(None);
            }
            Some(control) => {
                self.expander_shows_all = extend;
                self.buttons.press(Some(control));
            }
            None => {
                self.buttons.press(None);
            }
        }
    }

    pub(super) fn record_editor_click(&mut self, time: u32, offset: usize, extend: bool) -> u32 {
        let repeats = if extend {
            // Shift-click is an extension gesture of its own, even
            // when it follows a nearby ordinary click quickly.
            1
        } else {
            match self.last_editor_click {
                Some((when, place, count))
                    if time.wrapping_sub(when) < DOUBLE_CLICK_MILLISECONDS
                        && place.abs_diff(offset) <= 1 =>
                {
                    count + 1
                }
                _ => 1,
            }
        };
        self.last_editor_click = (!extend).then_some((time, offset, repeats));
        repeats
    }

    fn drive_scrollbar(
        &mut self,
        layout: &Layout,
        vertical: bool,
        x: f64,
        y: f64,
        press: bool,
    ) -> bool {
        let Some(bar) = (if vertical {
            layout.vertical
        } else {
            layout.horizontal
        }) else {
            return false;
        };
        let (rows, columns, page) = (self.rows_bar(), self.columns_bar(), self.page_extent());
        let (scroll, extent) = match (vertical, self.active_tab().is_some_and(Tab::rendering)) {
            (true, true) => match self.active_tab_mut() {
                Some(tab) => (&mut tab.markdown_scroll, page),
                None => return false,
            },
            (true, false) => (&mut self.scroll_row, rows),
            (false, _) => (&mut self.scroll_column, columns),
        };
        if press {
            scroll.press(bar, x, y, extent)
        } else {
            scroll.drag(bar, x, y, extent);
            true
        }
    }

    /// Primary press on a rendered Markdown page: single click starts selection (or extends with
    /// Shift), double-click selects the word, and triple-click selects the whole block. A single
    /// click on a link or a task's box also does what that is for, once the button comes up.
    fn press_page(&mut self, layout: &Layout, x: f64, y: f64, time: u32, extend: bool) {
        self.drag = None;
        self.page_press = None;
        if let Some(at) = self.task_at(layout, x, y).filter(|_| !extend) {
            self.last_editor_click = None;
            self.page_press = Some(PagePress::Task(at));
            return;
        }
        let link = self.link_at(layout, x, y).filter(|_| !extend);
        let Some(offset) = view::page_offset_at(self, layout, x, y) else {
            return;
        };
        let repeats = self.record_editor_click(time, offset, extend);
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let Some(page) = tab.page() else {
            return;
        };
        match repeats {
            1 => {
                let anchor = tab
                    .page_selection
                    .filter(|_| extend)
                    .map_or(offset, |(anchor, _)| anchor);
                tab.page_selection = Some((anchor, offset));
                self.drag = Some(Drag::PageSelect {
                    anchor,
                    whole_words: false,
                });
                self.page_press = link.map(PagePress::Link);
            }
            2 => {
                let word = page.word_at(offset);
                tab.page_selection = Some((word.start, word.end));
                self.drag = Some(Drag::PageSelect {
                    anchor: offset,
                    whole_words: true,
                });
            }
            _ => {
                let block = page.block_at(offset);
                tab.page_selection = Some((block.start, block.end));
            }
        }
    }

    fn press_caret(&mut self, layout: &Layout, x: f64, y: f64, offset: usize) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let base = tab.document.cursors();
        let on_one = base
            .iter()
            .any(|cursor| cursor.caret == offset && cursor.anchor == offset);
        if on_one && base.len() > 1 {
            tab.document.toggle_caret(offset);
            self.drag = None;
            return;
        }
        let Some((row, _)) = view::row_and_column_at(self, layout, x, y) else {
            return;
        };
        let across = (x - f64::from(layout.text.x)) / f64::from(layout.advance.max(1));
        let mut touched = std::collections::BTreeMap::new();
        touched.insert(row, offset);
        let mut cursors = vec![Cursor::at(offset)];
        cursors.extend(base.iter().copied());
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.document.set_cursors(cursors);
        }
        self.drag = Some(Drag::Carets {
            base,
            touched,
            last: (row, across),
        });
    }

    fn reorder_shown_tab(
        &mut self,
        layout: &Layout,
        movement: seeddesk_app_widgets::reorder::Move,
    ) {
        let mut ids: Vec<_> = layout.tab_ids.iter().map(|(id, _)| id.clone()).collect();
        let Some(id) = ids.get(movement.from).cloned() else {
            return;
        };
        let Some(from) = self.tab_index(&id) else {
            return;
        };
        if !movement.apply(&mut ids) {
            return;
        }
        let at = ids.iter().position(|shown| shown == &id).unwrap();
        let before = if movement.to > movement.from {
            // Moving right places this tab after the nearest surviving
            // predecessor; unavailable displayed slots hold no document.
            ids[..at]
                .iter()
                .rev()
                .find_map(|id| self.tab_index(id))
                .map_or(0, |index| index + 1)
        } else {
            // Moving left places it before the nearest surviving successor.
            ids[at + 1..]
                .iter()
                .find_map(|id| self.tab_index(id))
                .unwrap_or(self.tabs.len())
        };
        if let Some(movement) =
            seeddesk_app_widgets::reorder::Move::before(from, before, self.tabs.len())
        {
            self.reorder_tab(movement);
        }
    }

    fn reorder_tab(&mut self, movement: seeddesk_app_widgets::reorder::Move) {
        self.tab_reorder.cancel();
        if movement.apply(&mut self.tabs) {
            self.active = movement.index(self.active);
            self.redraw = true;
            let ids = self
                .tabs
                .iter()
                .map(|tab| tab.record.id.clone())
                .collect::<Vec<_>>();
            self.store_change(StoreCommand::Reorder(ids));
        }
        self.sync_tabs(true);
    }

    /// The primary button came up. A press only counts where it started.
    pub fn pointer_released(&mut self, layout: &Layout) {
        self.pointer_released_inner(layout);
        self.release_tab_press();
    }

    fn pointer_released_inner(&mut self, layout: &Layout) {
        if let Some(pressed) = self.pressed_link.take() {
            let here = self.pointer.and_then(|(x, y)| self.link_at(layout, x, y));
            if here == Some(Pointed::Web(pressed.clone())) {
                self.follow_link(pressed);
            }
            self.redraw = true;
            return;
        }
        if let Some(pressed) = self.page_press.take() {
            self.release_on_page(layout, pressed);
        }
        let was_reordering = self.tab_reorder.dragging();
        if let Some(movement) = self.tab_reorder.release(layout.tab_ids.len()) {
            self.reorder_shown_tab(layout, movement);
        }
        if was_reordering {
            self.buttons.cancel();
            self.redraw = true;
            return;
        }
        self.drag = None;
        self.notice_scroll.release();
        self.scroll_row.release();
        self.scroll_column.release();
        if let Some(tab) = self.active_tab_mut() {
            tab.markdown_scroll.release();
        }
        let Some((x, y)) = self.pointer else {
            self.buttons.cancel();
            return;
        };
        if self.choosing() {
            self.buttons.cancel();
            return;
        }
        let control = view::control_at(layout, x, y);
        let Some(activated) = self.buttons.release(control.as_ref()) else {
            return;
        };
        if !self
            .moved_controls
            .release(&activated, seeddesk_ui::clock::behaviour())
        {
            return;
        }
        self.redraw = true;
        match activated {
            Control::Spelling(crate::spelling_panel::Part::Answer(answer)) => {
                self.spelling_answer(answer)
            }
            Control::Spelling(crate::spelling_panel::Part::Suggestion(index)) => {
                self.spelling_panel.take_suggestion(index);
            }
            Control::Spelling(_) => {}
            Control::Tab(id) => {
                if let Some(index) = self.tab_index(&id) {
                    self.select_tab(index);
                    self.sync_tabs(true);
                }
            }
            Control::CloseTab(id) => {
                if let Some(index) = self.tab_index(&id) {
                    self.close_tab(index);
                }
            }
            Control::EmptyTabStrip => {}
            Control::NewTab => self.new_local_tab(),
            Control::Command(command) => self.run_command(command),
            Control::Expander(line) => self.show_more_of_file(
                line,
                if self.expander_shows_all {
                    crate::app::snapshot::More::All
                } else {
                    crate::app::snapshot::More::Lines(crate::context::STEP)
                },
            ),
            Control::RetryProtection => self.retry_protection(),
            Control::RetryFailedSave => self.retry_failed_save(),
            Control::RetryDisk => self.retry_disk(),
            Control::RetryNote => self.retry_note(),
            Control::SaveNewNote => self.save_new_note(),
            Control::DiscardRecoveredCopy => self.ask_discard_recovered_copy(),
            Control::ReloadFromDisk => self.reload_active(),
            Control::KeepMine => self.keep_mine(),
            Control::ShowDifferences => self.show_differences(),
            Control::AcceptDisk => self.accept_disk(),
            Control::DeclineDisk => self.decline_disk(),
            Control::KeepComparing => self.keep_comparing(),
            Control::CompareWithLeft => self.compare_with_left(),
            Control::CompareWithRight => self.compare_with_right(),
            Control::Find(find_bar::Part::Query) => {
                self.find.give_keys_to(find_bar::Entry::Query);
            }
            Control::Find(find_bar::Part::Replacement) => {
                self.find.give_keys_to(find_bar::Entry::Replacement);
            }
            Control::Find(part) => {
                if let Some(asked) = self.find.pressed(part) {
                    self.find_asked(asked);
                }
            }
            Control::Scrim | Control::ModalCancel => match self.modal.take() {
                Some(Modal::Confirm(confirm)) => self.answer_confirmation(
                    Unsaved::Cancel,
                    &confirm.target,
                    confirm.deleting_local_note,
                ),
                Some(Modal::Action { action, .. }) => {
                    self.answer_action(ActionAnswer::Cancel, action)
                }
                _ => self.keep_waiting_tabs(),
            },
            Control::ModalAccept => self.accept_name(),
            Control::ModalAnswer(answer) => {
                if let Some(Modal::Confirm(confirm)) = self.modal.take() {
                    self.answer_confirmation(answer, &confirm.target, confirm.deleting_local_note);
                }
            }
            Control::ActionAnswer(answer) => {
                if let Some(Modal::Action { action, .. }) = self.modal.take() {
                    self.answer_action(answer, action);
                }
            }
            Control::ModalField
            | Control::ModalPanel
            | Control::Editor
            | Control::Reference
            | Control::VerticalScrollbar
            | Control::HorizontalScrollbar
            | Control::NoticeScrollbar
            | Control::ComparisonDivider => {}
        }
    }

    /// Remember the tab where a middle-button press began. Closing waits for
    /// release on that same tab, just as an ordinary button activation does.
    pub fn middle_pointer_pressed(&mut self, layout: &Layout) {
        self.note_input();
        self.dismiss_tab_tip();
        self.middle_pressed_tab = None;
        self.last_editor_click = None;
        self.last_empty_tab_strip_click = None;
        let Some((x, y)) = self.pointer else {
            return;
        };
        if self.choosing() {
            return;
        }
        let index = match view::control_at(layout, x, y) {
            Some(Control::Tab(index) | Control::CloseTab(index)) => index,
            _ => return,
        };
        self.stable_tabs.press(());
        self.middle_pressed_tab = self.tab_index(&index).map(|_| index);
    }

    /// Close a tab only when the middle button is released over the tab where
    /// its press began. The regular close path still protects unsaved text.
    pub fn middle_pointer_released(&mut self, layout: &Layout) {
        self.middle_pointer_released_inner(layout);
        self.release_tab_press();
    }

    fn middle_pointer_released_inner(&mut self, layout: &Layout) {
        let Some(pressed) = self.middle_pressed_tab.take() else {
            return;
        };
        let Some((x, y)) = self.pointer else {
            return;
        };
        if self.choosing() {
            return;
        }
        let index = match view::control_at(layout, x, y) {
            Some(Control::Tab(index) | Control::CloseTab(index)) => index,
            _ => return,
        };
        if index == pressed {
            if let Some(index) = self.tab_index(&pressed) {
                self.close_tab(index);
            }
        }
    }

    /// One notch of the wheel. Positive `vertical` scrolls down the text.
    pub fn wheel(&mut self, layout: &Layout, horizontal: f64, vertical: f64) {
        if self.spelling_panel_open() {
            return;
        }

        if horizontal != 0.0 || vertical != 0.0 {
            self.note_input();
        }
        self.redraw = true;
        self.dismiss_tab_tip();
        let lines = (vertical.abs() * WHEEL_LINES as f64).round().max(1.0) as usize;
        if self.choosing() {
            return;
        }
        if let Some((x, y)) = self.pointer {
            if let Some(band) = layout.notice.as_ref().filter(|band| band.rect.holds(x, y)) {
                self.notice_scroll.scroll_by(
                    (vertical * f64::from(layout.line_height * 3)).round() as isize,
                    band.extent,
                );
                return;
            }
            if layout.tabs.holds(x, y) {
                self.tab_scroll = layout.tabs.wheeled(vertical + horizontal > 0.0);
                return;
            }
        }
        let toward = |forward: bool, distance: usize| {
            let distance = isize::try_from(distance).unwrap_or(isize::MAX);
            if forward {
                distance
            } else {
                -distance
            }
        };
        if self.active_tab().is_some_and(Tab::rendering) {
            let step = usize::try_from(self.page_line.max(1)).unwrap_or(1) * lines;
            let extent = self.page_extent();
            if let Some(tab) = self.active_tab_mut() {
                if vertical != 0.0 {
                    tab.markdown_scroll
                        .scroll_by(toward(vertical > 0.0, step), extent);
                }
            }
            return;
        }
        let (rows, columns) = (self.rows_extent(), self.columns_extent());
        if vertical != 0.0 {
            self.scroll_row
                .scroll_by(toward(vertical > 0.0, lines), rows);
        }
        let across = (horizontal.abs() * WHEEL_LINES as f64).round() as usize;
        if horizontal != 0.0 {
            self.scroll_column
                .scroll_by(toward(horizontal > 0.0, across), columns);
        }
        self.clamp_scroll();
    }
}

/// The keysym a key read by the shell stands for, as far as the search asks:
/// a named key, or a letter held with Control. F3 is never one of these, so
/// it reaches the search only through [`App::key_event`].
fn find_keysym(key: &KeyPress) -> Option<u32> {
    match (key.named, key.letter) {
        (Some(named), _) => Some(named.keysym(None)),
        (None, Some(letter)) if key.modifiers.control => {
            Some(seeddesk_app_window::shell::Keysym::from_char(letter).raw())
        }
        _ => None,
    }
}

fn name_words() -> (String, String) {
    (
        crate::messages::text("Name this Notepad file").to_owned(),
        crate::messages::text("Once it has a name, this Notepad file stays after you close its tab. Open it again from Notepad files.").to_owned(),
    )
}

fn field_key(key: &KeyPress) -> Option<TextFieldKey> {
    // A shortcut is made of the key's own letter, because Ctrl+C types a
    // control character and never the letter C.
    let letter = key.letter.map(String::from);
    seeddesk_app_widgets::keys::text_field_key(
        key.named.unwrap_or(Key::Character),
        letter.as_deref(),
        key.modifiers,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub rows: usize,
    /// The window's columns while word wrap is on, and nothing otherwise. A
    /// comparison is never wrapped.
    pub wrap_columns: Option<usize>,
    pub comparing: Option<OtherSide>,
}

impl Shown {
    /// What a window shows before it first measures itself, which is how tabs
    /// restored at start are read: 20 rows of 80 columns.
    pub fn at_start(wrap: bool) -> Self {
        Self {
            rows: 20,
            wrap_columns: wrap.then_some(80),
            comparing: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OtherSide {
    pub text_len: u64,
    pub lines: u64,
    /// At least how long its text is as a JSON string in the snapshot.
    pub encoded: u64,
}

impl OtherSide {
    pub fn of(document: &Document) -> Self {
        let text = document.text();
        Self {
            text_len: text.len() as u64,
            lines: document.line_count() as u64,
            encoded: json_string_len(text),
        }
    }
}

/// Free memory as a test states it for the App's own checks and the readers
/// it starts; nothing in a product build, which asks the machine.
#[cfg(test)]
pub(crate) type Stated = Option<u64>;
#[cfg(not(test))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stated;

pub(crate) fn stated<T>(free: Stated, work: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    {
        seeddesk_app_storage::memory::with_free(free, work)
    }
    #[cfg(not(test))]
    {
        let Stated = free;
        work()
    }
}

#[derive(Debug, Default)]
struct TextFigures {
    len: u64,
    breaks: u64,
    /// The held part of the long lines laid out whole whose row is over
    /// [`crate::editor::LARGE_ROW_BYTES`], the largest `rows + 1` of them.
    held: std::collections::BinaryHeap<std::cmp::Reverse<u64>>,
    /// The build part of the line with the largest held part among them.
    largest: (u64, u64),
    /// The paragraph part of the longest line of any kind.
    longest_paragraph: u64,
    longest: u64,
    /// At least how long the text is as a JSON string, when asked for.
    encoded: u64,
}

/// Lines no longer than this make no row over the cache's large-row bound:
/// 4 KiB of tabs shows as 16 KiB, at about 120 bytes a shown byte.
const LONG_LINE_BYTES: usize = 4 * 1024;

impl TextFigures {
    /// One pass over `text`, as a document will hold it once its CRLFs are
    /// line feeds: it counts the line breaks, the tabs of every line longer
    /// than [`LONG_LINE_BYTES`], and looks at every line drawn in pieces.
    fn of(text: &str, rows: usize, encoded: bool) -> Self {
        let mut figures = Self {
            len: text.len() as u64,
            encoded: if encoded { json_string_len(text) } else { 0 },
            ..Self::default()
        };
        let kept = rows.saturating_add(1);
        let mut lines = text.split('\n').peekable();
        while let Some(line) = lines.next() {
            let line = if lines.peek().is_some() {
                figures.breaks += 1;
                line.strip_suffix('\r').unwrap_or(line)
            } else {
                line
            };
            figures.longest = figures.longest.max(line.len() as u64);
            let layout = if line.len() > LONG_LINE_BYTES {
                crate::editor::line_layout_bytes(line)
            } else {
                let length = line.len() as u64;
                crate::editor::layout_bytes(length, length, false)
            };
            figures.longest_paragraph = figures.longest_paragraph.max(layout.paragraph());
            if line.len() <= LONG_LINE_BYTES
                || layout.row_held <= crate::editor::LARGE_ROW_BYTES
                || crate::editor::drawn_in_pieces(line)
            {
                continue;
            }
            let held = layout.held();
            if held > figures.largest.0 {
                figures.largest = (held, layout.building());
            }
            if figures.held.len() < kept {
                figures.held.push(std::cmp::Reverse(held));
            } else if figures
                .held
                .peek()
                .is_some_and(|smallest| smallest.0 < held)
            {
                figures.held.pop();
                figures.held.push(std::cmp::Reverse(held));
            }
        }
        figures
    }

    /// The document's copy and line index, and the long lines one window
    /// holds, one of them while it is built.
    fn drawn(&self) -> u64 {
        let held: u64 = self.held.iter().map(|held| held.0).sum();
        crate::document::document_bytes(self.len, self.breaks)
            .saturating_add(held)
            .saturating_add(self.largest.1)
    }

    /// The wrap index at `columns` and the paragraph of the longest line,
    /// which wrapping lays out whatever its kind.
    fn wrapped(&self, columns: usize) -> u64 {
        crate::wrap::index_bytes(self.len, self.breaks + 1, self.longest, columns)
            .saturating_add(self.longest_paragraph)
    }

    fn compared(&self, other: OtherSide) -> u64 {
        let texts = self.len.saturating_add(other.text_len);
        let snapshot = self
            .encoded
            .saturating_add(other.encoded)
            .saturating_add(SNAPSHOT_FRAME_BYTES);
        alignment_bytes(self.breaks + 1, other.lines)
            .saturating_add(texts.saturating_mul(2))
            .saturating_add(snapshot.saturating_mul(2))
    }
}

/// Peak memory for aligning left and right lines: ~113 B/line across both sides (64 B kept: 40 B
/// row + 16 B side layout + 8 B line map) plus 8*(2d+3) B per search round up to LINE_DIFFERENCES
/// (2,000, ~32 MB).
fn alignment_bytes(left: u64, right: u64) -> u64 {
    const PER_LINE: u64 = 113;
    const LINE_DIFFERENCES: u64 = 2000;
    let lines = left.saturating_add(right);
    let rounds = lines.min(LINE_DIFFERENCES);
    lines
        .saturating_mul(PER_LINE)
        .saturating_add(8 * (rounds + 1) * (rounds + 3))
}

/// Pre-checks memory budget for document, long-row cache, optional wrap index, and optional
/// comparison structures before allocating any of them.
fn admit_document(path: &Path, text: &str, shown: Shown) -> Result<(), crate::messages::Notice> {
    let figures = TextFigures::of(text, shown.rows, shown.comparing.is_some());
    let unwrapped = figures
        .drawn()
        .saturating_add(shown.comparing.map_or(0, |other| figures.compared(other)));
    let needed = unwrapped.saturating_add(
        shown
            .wrap_columns
            .map_or(0, |columns| figures.wrapped(columns)),
    );
    seeddesk_app_storage::memory::require_stated(needed);
    seeddesk_app_storage::memory::admit(None, needed).map_err(|shortfall| {
        match shortfall.free {
            Some(free) if shown.wrap_columns.is_some() && unwrapped <= free => {
                crate::messages::notice(
                    "{file} needs about {needed} of memory to open with word wrap on, but only {free} is free. Turn off word wrap to open it.",
                    &[
                        ("file", &file_label(path)),
                        ("needed", &seeddesk_app_storage::formatting::size(shortfall.needed)),
                        ("free", &seeddesk_app_storage::formatting::size(free)),
                    ],
                )
            }
            _ => memory_notice(path, shortfall, shown.comparing.is_some()),
        }
    })
}

pub(crate) fn memory_notice(
    path: &Path,
    shortfall: seeddesk_app_storage::memory::Shortfall,
    comparing: bool,
) -> crate::messages::Notice {
    let file = file_label(path);
    let needed = seeddesk_app_storage::formatting::size(shortfall.needed);
    match shortfall.free {
        Some(free) => {
            let free = seeddesk_app_storage::formatting::size(free);
            let args: [(&str, &str); 3] = [("file", &file), ("needed", &needed), ("free", &free)];
            if comparing {
                crate::messages::notice(
                    "Comparing {file} needs about {needed} of memory, but only {free} is free.",
                    &args,
                )
            } else {
                crate::messages::notice(
                    "{file} needs about {needed} of memory to open, but only {free} is free.",
                    &args,
                )
            }
        }
        None => crate::messages::notice(
            "{file} needs about {needed} of memory to open, more than is free.",
            &[("file", &file), ("needed", &needed)],
        ),
    }
}

pub fn read_text_file(
    path: &Path,
    shown: Shown,
) -> Result<(crate::representation::FileText, DiskSignature), crate::messages::Notice> {
    let file = seeddesk_app_storage::saved::open_regular(path)
        .map_err(|why| {
            crate::messages::notice_or_detail(
                "cannot open {path}: {why}",
                &[
                    ("path", &(path.display()).to_string()),
                    ("why", &(why).to_string()),
                ],
                "cannot open this file.",
                format!("{}\n{why}", path.display()),
            )
        })?
        .ok_or_else(|| {
            crate::messages::notice_arg(
                "cannot open {path}: it is not there",
                "path",
                path.display(),
                "cannot open this file: it is not there.",
            )
        })?;
    read_opened_text_file(path, file, shown)
}

/// Central file-read path with 3-stage memory admission: pre-read admits raw bytes + document copy
/// (factor 2), decode admits UTF-16 output, and admit_document checks layout/comparison structures.
fn read_opened_text_file(
    path: &Path,
    file: std::fs::File,
    shown: Shown,
) -> Result<(crate::representation::FileText, DiskSignature), crate::messages::Notice> {
    use seeddesk_app_storage::saved::Why;
    let (bytes, metadata) = seeddesk_app_storage::saved::read_regular_file_versioned_admitted(
        file, 2,
    )
    .map_err(|why| match why {
        Why::NeedsMemory(shortfall) => memory_notice(path, shortfall, shown.comparing.is_some()),
        why => crate::messages::notice_or_detail(
            "cannot read {path}: {why}",
            &[
                ("path", &path.display().to_string()),
                ("why", &why.to_string()),
            ],
            "cannot read this file.",
            format!("{}\n{why}", path.display()),
        ),
    })?;
    let signature = DiskSignature::of_metadata(&bytes, &metadata);
    let text = crate::representation::FileText::decode(bytes).map_err(|refusal| match refusal {
        crate::representation::Refusal::NeedsMemory(shortfall) => {
            memory_notice(path, shortfall, shown.comparing.is_some())
        }
        crate::representation::Refusal::NotText => crate::messages::notice_arg(
            "{file} is not text Notepad can edit",
            "file",
            file_label(path),
            "The file is not text Notepad can edit.",
        ),
    })?;
    admit_document(path, &text, shown)?;
    Ok((text, signature))
}

fn file_label(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn sanitized_file_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '-' | '_' | ' ' | '.') {
                character
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_owned();
    if trimmed.is_empty() {
        "notepad".to_owned()
    } else {
        trimmed
    }
}

#[cfg(test)]
pub use crate::test_support::ScratchStore;

pub(crate) struct FieldHost<'a> {
    pub app: &'a mut crate::measured::Measured,
    pub fonts: &'a crate::font::Fonts,
    pub layout: &'a Layout,
}
impl seeddesk_app_widgets::field_input::Host for FieldHost<'_> {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        if self.app.choosing() {
            return None;
        }
        let (field, rect) = if self.app.spelling_panel_open() {
            (
                &self.app.spelling_panel.replacement.inner,
                self.layout.spelling.as_ref()?.field?,
            )
        } else if let Some(modal) = &self.app.modal {
            match (modal, &self.layout.modal.as_ref()?.inner) {
                (Modal::Name(prompt), crate::view::PanelLayout::Name(name)) => {
                    (&prompt.field.inner, name.field)
                }
                _ => return None,
            }
        } else {
            // The search box is laid out in logical pixels already, as the
            // shared bar lays out everything of its own.
            let area = self.layout.find?.bar.entry_text(self.app.find.typing()?)?;
            self.fonts.text.set_scale(self.app.scale.max(1));
            return Some(seeddesk_app_widgets::text_field_view!(
                self.app.find.typed_field()?,
                &self.fonts.text,
                area,
                seeddesk_app_widgets::theme::text_size()
            ));
        };
        // The field is drawn in logical pixels by the shared control, so it
        // is pressed in them too: the pointer arrives here as the compositor
        // sent it.
        let scale = self.app.scale.max(1);
        self.fonts.text.set_scale(scale);
        Some(seeddesk_app_widgets::text_field_view!(
            field,
            &self.fonts.text,
            crate::view::field_area(crate::view::logical(rect, scale)),
            seeddesk_app_widgets::theme::text_size()
        ))
    }
    fn text_field_mut(&mut self) -> Option<&mut seeddesk_app_widgets::field::Field> {
        if self.app.choosing() {
            return None;
        }
        if self.app.spelling_panel_open() {
            return matches!(
                self.app.spelling_state(),
                crate::spelling::ReviewState::Issue(_)
            )
            .then(|| &mut self.app.spelling_panel.replacement.inner);
        }
        if self.app.modal.is_some() {
            return match &mut self.app.modal {
                Some(Modal::Name(prompt)) => Some(&mut prompt.field.inner),
                _ => None,
            };
        }
        // Reaching for the app to change it has the window laid out again, which only a field that
        // has the keys is worth.
        self.app.find.typing()?;
        self.app.find.typed_field_mut()
    }
    fn text_field_changed(&mut self) {
        if !self.app.choosing() && self.app.modal.is_none() && !self.app.spelling_panel_open() {
            self.app.find_typed();
        }
        self.app.redraw = true;
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if self.app.choosing() {
            return false;
        }
        if self.app.modal.is_some() || !self.app.find.is_open() {
            return false;
        }
        // Like everything the field is asked, `x` and `y` are logical, and
        // so are the search band's boxes.
        let pressed = self
            .layout
            .find
            .and_then(|band| band.bar.entry_at(x, y))
            .filter(|entry| {
                self.app.moved_controls.enabled(
                    &Control::Find(entry.part()),
                    seeddesk_ui::clock::behaviour(),
                )
            });
        if let Some(entry) = pressed {
            self.app.find.give_keys_to(entry);
        }
        pressed.is_some()
    }
}

fn navigation_motion(named: Key, word: bool, page_rows: usize) -> Option<Motion> {
    Some(match named {
        Key::Left => {
            if word {
                Motion::WordLeft
            } else {
                Motion::Left
            }
        }
        Key::Right => {
            if word {
                Motion::WordRight
            } else {
                Motion::Right
            }
        }
        Key::Up => Motion::Up(1),
        Key::Down => Motion::Down(1),
        Key::Home => {
            if word {
                Motion::DocumentStart
            } else {
                Motion::LineStart
            }
        }
        Key::End => {
            if word {
                Motion::DocumentEnd
            } else {
                Motion::LineEnd
            }
        }
        Key::PageUp => Motion::Up(page_rows),
        Key::PageDown => Motion::Down(page_rows),
        _ => return None,
    })
}

pub(super) fn word_span_endpoints(
    word: Range<usize>,
    anchor_word: Range<usize>,
    backward: bool,
) -> (usize, usize) {
    if backward {
        (anchor_word.end, word.start)
    } else {
        (anchor_word.start, word.end)
    }
}

fn access_change_words(change: &seeddesk_atomic_file::AccessChange) -> String {
    let mut effects = Vec::new();
    if change.before.owner != change.after.owner {
        effects.push(crate::messages::text(
            "The file would belong to your account instead of its previous owner.",
        ));
    }
    if change.before.group != change.after.group {
        effects.push(crate::messages::text(
            "A different group would control the file's group access.",
        ));
    }
    if change.before.acl != change.after.acl || change.before.mode != change.after.mode {
        effects.push(crate::messages::text(
            "The list of people allowed to read or change this file would differ.",
        ));
    }
    if change.before.security_label != change.after.security_label {
        effects.push(crate::messages::text("The system's security label would differ; this can change which services may use the file."));
    }
    effects.join("\n")
}

fn action_words(action: &PendingAction) -> Option<(&'static str, String, &'static str)> {
    Some(match action {
        PendingAction::OpenLink(address) => {
            let destination = parsed_web_address(address)?;
            (
                crate::messages::text("Open this link?"),
                crate::messages::format(
                    "This link opens {host}. Open this address?\n{address}",
                    &[
                        ("host", destination.host_str().unwrap_or("")),
                        ("address", address),
                    ],
                ),
                crate::messages::text("Open link"),
            )
        }
        PendingAction::Save(job, true) => {
            let change = job.access_consent.as_ref()?;
            (
                crate::messages::text("Saving would change this file’s access settings"),
                crate::messages::format(
                    "Notepad cannot keep the same access settings for {path}. Different people or services may be able to read the replacement. Save with the changed settings?\n{detail}",
                    &[
                        ("path", &job.path.display().to_string()),
                        ("detail", &access_change_words(change)),
                    ],
                ),
                crate::messages::text("Save with changed access"),
            )
        }
        PendingAction::Save(job, false) => (
            crate::messages::text("The file changed before it could be saved"),
            crate::messages::format(
                "Another version is now at {path}. Overwrite it with this draft, compare the versions, or cancel?",
                &[("path", &job.path.display().to_string())],
            ),
            crate::messages::text("Overwrite"),
        ),
        PendingAction::Reload { file, .. } => (
            crate::messages::text("Reload and lose your edits?"),
            crate::messages::format(
                "There is not enough free memory to keep your edits to {file} for Undo. Reloading replaces them with the file on disk, and they cannot be brought back.",
                &[("file", file)],
            ),
            crate::messages::text("Reload"),
        ),
    })
}

fn compare_label(action: &PendingAction) -> &'static str {
    crate::messages::text(if matches!(action, PendingAction::Reload { .. }) {
        "Show differences"
    } else {
        "Compare"
    })
}

fn reword_action(question: &mut Question<ActionAnswer>, action: &PendingAction) {
    let Some((title, message, proceed)) = action_words(action) else {
        return;
    };
    let labels: Vec<_> = question
        .choices()
        .iter()
        .map(|choice| match choice.answer {
            ActionAnswer::Proceed => proceed,
            ActionAnswer::Compare => compare_label(action),
            ActionAnswer::Cancel => crate::messages::text("Cancel"),
        })
        .collect();
    question.reword(title, message, &labels);
}

fn earlier_save_summary(tab: &Tab) -> Option<String> {
    let note = tab.recovery_notice.as_ref()?.render();
    Some(tab.save_failure.as_ref().map_or(note.clone(), |failure| {
        format!("{}\n{}", failure.render(), note)
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn maintenance_waits_for_edits_and_sleeps_after_protection_is_admitted() {
        use super::AUTOSAVE_IDLE;
        let (mut app, _scratch) = App::scratch("maintenance-deadlines");
        let now = seeddesk_ui::clock::behaviour();
        app.tick(now);
        assert_eq!(app.maintenance_wait(now), None, "an idle local tab");
        app.tabs[0].last_edit = Some(now);
        assert_eq!(app.maintenance_wait(now), Some(AUTOSAVE_IDLE));
        assert_eq!(
            app.maintenance_wait(now + AUTOSAVE_IDLE),
            Some(Duration::ZERO)
        );
        app.tabs[0].protecting = Some(1);
        assert_eq!(
            app.maintenance_wait(now + AUTOSAVE_IDLE),
            None,
            "the store wakes for its result; an overdue edit must not spin"
        );
    }

    #[test]
    fn earlier_save_notes_preserve_each_external_detail() {
        for reason in ["The helper could not start", "The helper stopped."] {
            for failure in ["The new destination failed", "The new destination stopped."] {
                let (mut app, scratch) = App::scratch("earlier-save-full-stops");
                let tab = &mut app.tabs[0];
                tab.save_ticket = 2;
                tab.save_failure = Some(failure.into());
                let answer = crate::remote::Answer::Write {
                    path: scratch.path("former-destination.txt"),
                    id: tab.record.id.clone(),
                    revision: tab.document.version(),
                    ticket: 1,
                    closing: false,
                    result: Err(reason.into()),
                };
                app.remote_answer(answer);
                let note = format!(
                    "An earlier save failed ({reason}). This tab keeps the newer destination."
                );
                assert_eq!(
                    app.tabs[0]
                        .recovery_notice
                        .as_ref()
                        .map(crate::messages::Notice::render)
                        .as_deref(),
                    Some(note.as_str())
                );
                let expected = format!("{failure}\n{note}");
                assert!(app.status_words().text.contains(&expected));
                assert!(!app.status_words().text.contains(".."));
            }
        }
    }

    #[test]
    fn batch_failures_reword_from_typed_sources_without_losing_details_or_expiry() {
        use seeddesk_app_services::regional::Language;
        let (mut app, scratch) =
            with_language(Language::English, || App::scratch("batch-language"));
        let path = scratch.path("Save Find ä {count}.txt");
        let external = "External ä 世界 {count}\n".repeat(500);
        with_language(Language::English, || {
            app.open_failed(
                path.clone(),
                crate::messages::notice("The file is not text Notepad can edit", &[]),
            );
            app.open_failed(scratch.path("raw.txt"), external.clone().into());
        });
        let moment = Instant::now();
        let expiry = app.status_wait(moment);
        with_language(Language::German, || {
            app.refresh_language();
            let words = app.status_words();
            assert!(words
                .text
                .starts_with("2 Dateien konnten nicht geöffnet werden."));
            assert!(words.text.contains("bearbeiten"));
            assert!(words.text.contains(&path.display().to_string()));
            assert!(words.text.ends_with(&external));
            assert_eq!(app.status_wait(moment), expiry);
            assert!(words.is_trouble());
            app.report(crate::messages::notice("Opening the file…", &[]));
        });
        with_language(Language::English, || {
            app.refresh_language();
            assert_eq!(app.status_words().text, "Opening the file…");
        });
    }

    #[test]
    fn superseded_save_errors_reword_from_tab_sources() {
        use seeddesk_app_services::regional::Language;
        let (mut app, scratch) =
            with_language(Language::English, || App::scratch("earlier-save-language"));
        let tab = &mut app.tabs[0];
        tab.save_ticket = 2;
        tab.save_failure = Some(crate::messages::notice(
            "The file reader could not start",
            &[],
        ));
        let id = tab.record.id.clone();
        let revision = tab.document.version();
        with_language(Language::English, || {
            app.remote_answer(crate::remote::Answer::Write {
                path: scratch.path("Untitled Save.txt"),
                id,
                revision,
                ticket: 1,
                closing: false,
                result: Err(crate::messages::notice(
                    "The file is not text Notepad can edit",
                    &[],
                )),
            })
        });
        with_language(Language::German, || {
            app.refresh_language();
            assert!(app
                .status_words()
                .text
                .contains("Ein früherer Speichervorgang ist fehlgeschlagen"));
            assert!(app
                .status_words()
                .text
                .contains("Dieser Tab behält das neuere Speicherziel."));
            assert!(app.status_words().text.contains("bearbeiten"));
            assert!(!app.status_words().text.contains("The file"));
        });
    }

    #[test]
    fn a_mixed_batch_keeps_every_refused_remote_request_after_local_success() {
        let (mut app, scratch) = App::scratch("mixed-open-admission");
        for index in 0..8 {
            assert!(app.remote.submit(crate::remote::Job::Read {
                shown: app.shown(None),
                free: app.stated_free(),
                path: scratch.path("missing-remote.txt"),
                seen: None,
                wake: Default::default(),
                intent: crate::remote::Read::Poll {
                    id: format!("pending-{index}")
                },
            }));
        }
        let remote = std::path::PathBuf::from("relative-remote.txt");
        assert!(crate::remote::is_remote(&remote));
        let local = scratch.path("local.txt");
        seeddesk_atomic_file::write(&local, "local").unwrap();
        app.open_paths(vec![remote, local]);
        app.finish_open_for_test();
        assert_eq!(app.tabs.last().unwrap().document.text(), "local");
        assert!(app.status_words().text.contains("relative-remote.txt"));
        assert!(app.status_words().text.contains("still running"));
    }

    #[test]
    fn queued_opens_continue_after_read_and_start_failures_and_keep_the_summary() {
        let (mut app, scratch) = App::scratch("queue-failures");
        let missing = scratch.path("missing.txt");
        let refused = scratch.path("refused.txt");
        let valid = scratch.path("valid.txt");
        seeddesk_atomic_file::write(&valid, "kept").unwrap();
        app.open_start_failure = Some(refused.clone());
        app.open_paths(vec![missing.clone(), refused.clone(), valid.clone(), valid]);
        app.finish_open_for_test();
        app.finish_open_for_test();
        assert_eq!(app.tabs.len(), 2);
        let summary = app.status_words().text;
        assert!(summary.contains("missing.txt"), "{summary}");
        assert!(summary.contains("refused.txt"), "{summary}");
        assert_eq!(app.tabs[1].document.text(), "kept");
    }

    #[test]
    fn the_help_toolbar_command_opens_this_apps_shared_menu() {
        let (mut app, _scratch) = App::scratch("about-menu");
        assert!(app.toolbar_commands().contains(&Command::Help));
        app.run_command(Command::Help);
        let (info, page) = seeddesk_app_window::about::take_request().expect("a Help request");
        assert_eq!(page, seeddesk_app_window::about::Page::Help);
        assert_eq!(info.component.id(), "notepad");
    }

    use super::{
        sanitized_file_name, App, Command, Effect, Key, Link, ScratchStore, DISK_POLL,
        STATUS_LIFETIME,
    };
    use crate::dialog::Modal;
    use crate::store::Backing;
    use crate::test_support::{
        alt_named, answer_explorer, block_dir_with_file, block_file_with_dir, chose,
        chose_replacing, click_at, ctrl_named, file_explorer, measured, named, open_app, open_file,
        open_window_sized, opened_app, reopen_after_release, restore_blocked_dir,
        restore_blocked_file, shifted, shortcut, type_text, typed, with_language,
    };
    use crate::view;
    use seeddesk_app_documents::document::Unsaved;
    use seeddesk_app_services::file_question::{stand_in, Answer};
    use seeddesk_app_storage::watch::WatchStatus;
    use seeddesk_app_widgets::find_bar::Toggle;
    use seeddesk_app_widgets::scroll_view::ScrollView;
    use seeddesk_app_widgets::status_line::{Tone, Words};
    use seeddesk_ui::TextFieldModifiers;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// A window with one line of text and a search open on it, with the
    /// caret at the start so the first match is the one in front.
    fn searching(name: &str, text: &str, query: &str) -> (App, super::ScratchStore) {
        let (mut app, scratch) = App::scratch(name);
        type_text(&mut app, text);
        app.key(&named(Key::Home));
        app.key(&shortcut('f'));
        type_text(&mut app, query);
        (app, scratch)
    }

    fn found(app: &App) -> &seeddesk_app_widgets::find_bar::FindBar {
        assert!(app.find.is_open(), "a search is open");
        &app.find
    }

    fn selected(app: &App) -> Option<&str> {
        app.active_tab().expect("a tab").document.selected_text()
    }

    #[test]
    fn tab_reorder_keeps_the_active_document() {
        let (mut app, _scratch) = App::scratch("reorder-tabs");
        app.new_local_tab();
        let active = app.tabs[app.active].record.id.clone();
        let mut key = named(Key::Left);
        key.modifiers.control = true;
        key.modifiers.shift = true;
        key.modifiers.logo = true;
        app.key(&key);
        assert_eq!(app.active, 0);
        assert_eq!(app.tabs[0].record.id, active);
        assert!(app.run_window_command(seeddesk_app_documents::commands::ordering::FORWARD));
        assert_eq!(app.active, 1);
        assert_eq!(app.tabs[1].record.id, active);
    }

    #[test]
    fn control_shift_arrows_select_words_without_moving_tabs() {
        for active in 0..3 {
            for direction in [Key::Left, Key::Right] {
                let (mut app, _scratch) =
                    App::scratch(&format!("select-words-{active}-{direction:?}"));
                app.new_local_tab();
                app.new_local_tab();
                app.select_tab(active);
                type_text(&mut app, "alpha beta");
                if direction == Key::Right {
                    app.key(&named(Key::Home));
                }
                let order: Vec<_> = app.tabs.iter().map(|tab| tab.record.id.clone()).collect();
                let mut key = shifted(direction);
                key.modifiers.control = true;
                assert!(
                    app.window_commands().matching_press(&key).is_none(),
                    "the shell must pass word selection through to the editor"
                );
                app.key(&key);
                assert_eq!(
                    selected(&app),
                    Some(if direction == Key::Left {
                        "beta"
                    } else {
                        "alpha"
                    })
                );
                app.key(&key);
                assert_eq!(selected(&app), Some("alpha beta"));
                assert_eq!(app.active, active);
                assert_eq!(
                    app.tabs
                        .iter()
                        .map(|tab| tab.record.id.clone())
                        .collect::<Vec<_>>(),
                    order
                );
            }
        }
    }

    #[test]
    fn a_window_starts_on_one_empty_local_file() {
        let (app, _scratch) = App::scratch("start");
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active, 0);
        assert_eq!(app.active_tab().expect("a tab").document.text(), "");
        assert!(app.active_tab().expect("a tab").record.backing.is_local());
    }

    #[test]
    fn the_plus_button_opens_one_more_local_file_and_shows_it() {
        let (mut app, _scratch) = App::scratch("plus-button");
        app.new_local_tab();
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 1, "the new tab is the one in front");
        assert!(app.tabs[1].record.backing.is_local());
        assert_ne!(app.tabs[0].record.id, app.tabs[1].record.id);
    }

    #[test]
    fn double_clicking_the_empty_tab_strip_opens_one_more_tab() {
        let (mut app, _scratch) = App::scratch("double-click-empty-tab-strip");
        let layout = measured(&mut app);
        let (x, y) = layout
            .tabs
            .empty
            .expect("one short tab leaves an empty strip")
            .middle();
        let first = 1_000;

        click_at(&mut app, &layout, x, y, first);
        assert_eq!(app.tabs.len(), 1, "one click does nothing");

        app.pointer_pressed(&layout, first + 100, false);
        app.pointer_released(&layout);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 1, "the new tab is in front");
    }

    #[test]
    fn editor_gestures_use_source_intervals_even_when_events_are_queued_together() {
        for (first, second, double) in [
            (1_000_u32, 2_000_u32, false),
            (1_000, 1_400, false),
            (1_000, 1_399, true),
            (u32::MAX - 99, 50, true),
            (1_000, 999, false),
        ] {
            let (mut app, _scratch) = App::scratch(&format!("editor-source-{first}-{second}"));
            type_text(&mut app, "alpha beta\nnext line");
            let layout = measured(&mut app);
            let x = f64::from(layout.text.x + 2 * layout.advance);
            let y = f64::from(layout.text.y + 1);
            click_at(&mut app, &layout, x, y, first);
            assert_eq!(selected(&app), None);

            // Simulate housekeeping reaching a much later dispatch time. The
            // queued input still carries its own earlier source timestamps.
            app.tick(Instant::now() + Duration::from_secs(10));
            app.pointer_pressed(&layout, second, false);
            app.pointer_released(&layout);
            assert_eq!(selected(&app), double.then_some("alpha"));
        }
    }

    #[test]
    fn empty_strip_gestures_use_source_intervals_and_keep_the_spatial_bound() {
        for (first, second, displacement, double) in [
            (1_000_u32, 2_000_u32, 0.0, false),
            (1_000, 1_400, 0.0, false),
            (1_000, 1_399, 0.0, true),
            (u32::MAX - 99, 50, 0.0, true),
            (1_000, 999, 0.0, false),
            (1_000, 1_100, 6.0, false),
        ] {
            let (mut app, _scratch) =
                App::scratch(&format!("strip-source-{first}-{second}-{displacement}"));
            let layout = measured(&mut app);
            let (x, y) = layout.tabs.empty.expect("a blank strip").middle();
            click_at(&mut app, &layout, x, y, first);
            app.tick(Instant::now() + Duration::from_secs(10));
            click_at(&mut app, &layout, x + displacement, y, second);
            assert_eq!(app.tabs.len(), if double { 2 } else { 1 });
        }
    }

    #[test]
    fn source_timed_editor_clicks_keep_word_drag_line_selection_and_target_resets() {
        let (mut app, _scratch) = App::scratch("editor-source-targets");
        type_text(&mut app, "alpha beta\nnext line");
        let layout = measured(&mut app);
        let x = f64::from(layout.text.x + 2 * layout.advance);
        let y = f64::from(layout.text.y + 1);
        click_at(&mut app, &layout, x, y, 1_000);
        app.pointer_pressed(&layout, 1_100, false);
        assert_eq!(selected(&app), Some("alpha"));
        app.pointer_moved(&layout, f64::from(layout.text.x + 8 * layout.advance), y);
        assert_eq!(selected(&app), Some("alpha beta"));
        app.pointer_released(&layout);
        click_at(&mut app, &layout, x, y, 1_200);
        assert_eq!(selected(&app), Some("alpha beta\n"));

        // A different control interrupts the editor sequence, and returning
        // from the editor must not finish the blank strip's earlier click.
        let (strip_x, strip_y) = layout.tabs.empty.expect("a blank strip").middle();
        click_at(&mut app, &layout, strip_x, strip_y, 1_250);
        click_at(&mut app, &layout, x, y, 1_300);
        assert_eq!(selected(&app), None);
        click_at(&mut app, &layout, strip_x, strip_y, 1_350);
        assert_eq!(app.tabs.len(), 1);
    }

    #[test]
    fn shift_click_selects_from_the_existing_caret_across_lines() {
        let (mut app, _scratch) = App::scratch("shift-click-selection");
        type_text(&mut app, "alpha\nbeta\ngamma");
        let layout = measured(&mut app);
        let point = |row: i32, column: i32| {
            (
                f64::from(layout.text.x + column * layout.advance),
                f64::from(layout.text.y + row * layout.line_height + 1),
            )
        };
        let first = 1_000;

        let (x, y) = point(0, 2);
        click_at(&mut app, &layout, x, y, first);

        // Even beside the first click and within the double-click interval,
        // Shift makes this an extension rather than a word-selecting click.
        let (x, y) = point(0, 3);
        app.pointer_moved(&layout, x, y);
        app.pointer_pressed(&layout, first + 100, true);
        app.pointer_released(&layout);
        assert_eq!(selected(&app), Some("p"));

        let (x, y) = point(2, 3);
        app.pointer_moved(&layout, x, y);
        app.pointer_pressed(&layout, first + 1_000, true);
        app.pointer_released(&layout);

        assert_eq!(selected(&app), Some("pha\nbeta\ngam"));
    }

    #[test]
    fn a_middle_click_closes_the_tab_where_it_began() {
        let (mut app, _scratch) = App::scratch("middle-click-tab");
        let first = app.tabs[0].record.id.clone();
        app.new_local_tab();
        let remaining = app.tabs[1].record.id.clone();
        let layout = measured(&mut app);
        let first_tab = &layout.tabs.slots[0];
        let first_x = f64::from(first_tab.area.x + 4);
        let y = f64::from(first_tab.area.y + 4);
        let second_tab = &layout.tabs.slots[1];
        let second_x = f64::from(second_tab.area.x + 4);

        app.pointer_moved(&layout, first_x, y);
        app.middle_pointer_pressed(&layout);
        app.pointer_moved(&layout, second_x, y);
        app.middle_pointer_released(&layout);
        assert_eq!(
            app.tabs.len(),
            2,
            "release on another tab cancels the click"
        );

        app.pointer_moved(&layout, first_x, y);
        app.middle_pointer_pressed(&layout);
        app.middle_pointer_released(&layout);

        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].record.id, remaining);
        assert!(app.tabs.iter().all(|tab| tab.record.id != first));
    }

    #[test]
    fn typing_lands_in_the_tab_in_front_and_nowhere_else() {
        let (mut app, _scratch) = App::scratch("typing");
        type_text(&mut app, "first");
        app.new_local_tab();
        type_text(&mut app, "second");
        assert_eq!(app.tabs[0].document.text(), "first");
        assert_eq!(app.tabs[1].document.text(), "second");
        app.select_tab(0);
        app.key(&named(Key::End));
        type_text(&mut app, "!");
        assert_eq!(app.tabs[0].document.text(), "first!");
    }

    #[test]
    fn enter_carries_the_indentation_of_the_line_it_left_on_to_the_next_one() {
        let (mut app, _scratch) = App::scratch("auto-indent");
        app.key(&named(Key::Tab));
        type_text(&mut app, "alpha");
        app.key(&named(Key::Enter));
        type_text(&mut app, "beta");
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "\talpha\n\tbeta"
        );
        app.key(&shifted(Key::Enter));
        type_text(&mut app, "gamma");
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "\talpha\n\tbeta\n\tgamma",
            "shift makes no difference to a line break"
        );
        app.key(&named(Key::Home));
        app.key(&named(Key::Enter));
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "\talpha\n\tbeta\n\t\n\tgamma",
            "a break in front of the text keeps that text where it stood"
        );
        app.key(&named(Key::Home));
        app.key(&named(Key::Enter));
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "\talpha\n\tbeta\n\t\n\n\tgamma",
            "and a break at the margin copies no indentation at all"
        );
    }

    #[test]
    fn every_tab_comes_back_in_the_next_window() {
        let scratch = ScratchStore::new("tabs-come-back");
        {
            let mut app = open_app(&scratch.root);
            type_text(&mut app, "one");
            app.new_local_tab();
            type_text(&mut app, "two");
            app.finish();
        }
        let mut next = open_app(&scratch.root);
        assert_eq!(next.tabs.len(), 2);
        assert_eq!(next.tabs[0].document.text(), "one");
        assert_eq!(next.tabs[1].document.text(), "two");
        next.finish();
    }

    #[test]
    fn a_second_window_starts_fresh_and_the_two_windows_tabs_are_kept_apart() {
        let scratch = ScratchStore::new("two-windows");
        let mut first = open_app(&scratch.root);
        type_text(&mut first, "in the first window");
        first.flush(true);

        let mut second = open_app(&scratch.root);
        assert_eq!(second.tabs.len(), 1);
        assert_eq!(
            second.tabs[0].document.text(),
            "",
            "the second window did not take the first window's tab"
        );
        type_text(&mut second, "in the second window");

        // Closing the second window leaves its tab for whoever comes next.
        second.finish();
        drop(second);
        let mut third = open_app(&scratch.root);
        assert_eq!(third.tabs.len(), 1);
        assert_eq!(third.tabs[0].document.text(), "in the second window");
        first.finish();
        third.finish();
    }

    #[test]
    fn closing_every_window_gathers_every_tab_into_the_next_one() {
        let scratch = ScratchStore::new("gathering");
        let mut first = open_app(&scratch.root);
        type_text(&mut first, "tab one");
        first.new_local_tab();
        type_text(&mut first, "tab two");

        let mut second = open_app(&scratch.root);
        type_text(&mut second, "tab three");
        second.new_local_tab();
        type_text(&mut second, "tab four");
        second.finish();
        drop(second);

        assert_eq!(first.tabs.len(), 2);
        first.finish();
        drop(first);

        let mut third = open_app(&scratch.root);
        let texts: Vec<&str> = third.tabs.iter().map(|tab| tab.document.text()).collect();
        assert_eq!(
            texts,
            vec!["tab one", "tab two", "tab three", "tab four"],
            "every tab came back, in the order they were made"
        );
        third.finish();
    }

    #[test]
    fn a_local_file_never_saved_by_hand_is_deleted_when_its_tab_closes() {
        let scratch = ScratchStore::new("unsaved-close");
        let mut app = open_app(&scratch.root);
        type_text(&mut app, "scratch text");
        app.new_local_tab();
        type_text(&mut app, "kept text");

        app.close_tab(0);
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));
        let target = match &app.modal {
            Some(Modal::Confirm(confirm)) => confirm.target.clone(),
            _ => unreachable!(),
        };
        app.modal = None;
        app.answer(Unsaved::Discard, &target);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].document.text(), "kept text");
        app.finish();
        drop(app);

        let mut next = open_app(&scratch.root);
        assert_eq!(next.tabs.len(), 1);
        assert_eq!(next.tabs[0].document.text(), "kept text");
        next.finish();
    }

    /// Notepad's own saved files have no path at all, so Notepad hands File
    /// Explorer them as a place of their own, and File Explorer hands one back
    /// by id. This is the whole reason a question carries places.
    #[test]
    fn the_library_is_offered_to_file_explorer_and_opened_by_id() {
        let (asked, _explorer) = file_explorer();
        let scratch = ScratchStore::new("library-place");
        let mut app = open_app(&scratch.root);
        type_text(&mut app, "Shopping\nmilk");
        app.run_command(Command::Save);
        app.finish_saves_for_test();
        app.close_tab(0);
        let library = app.store.library().expect("a library");
        assert_eq!(library.len(), 1);
        let id = library[0].id.clone();

        app.run_command(Command::Open);
        assert!(app.choosing());
        let question = asked
            .borrow()
            .last()
            .cloned()
            .expect("File Explorer was asked");
        let library = crate::chooser::LIBRARY_PLACE;
        assert_eq!(
            question.places().len(),
            2,
            "Notepad's own files are a place, and so are the files opened lately"
        );
        assert_eq!(question.places()[library].label, "Notepad files");
        assert_eq!(question.places()[library].items[0].label, "Shopping");
        assert_eq!(question.places()[library].items[0].id, id);

        answer_explorer(&mut app, Answer::Item { place: library, id });
        assert!(!app.choosing(), "the answer was taken");
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "Shopping\nmilk"
        );
        app.finish();
    }

    /// A library that cannot be read is offered as unreadable, with its
    /// reason and Retry, rather than as a library with no saved files. The
    /// rest of the question stays usable.
    #[test]
    fn an_unreadable_library_is_offered_as_unreadable_rather_than_empty() {
        let (asked, _explorer) = file_explorer();
        let (mut app, scratch) = App::scratch("library-unreadable");
        std::fs::remove_file(scratch.path("state.json")).unwrap();
        std::fs::create_dir(scratch.path("state.json")).unwrap();
        app.run_command(Command::Open);
        assert!(app.choosing());
        let question = asked
            .borrow()
            .last()
            .cloned()
            .expect("File Explorer was asked");
        let place = &question.places()[crate::chooser::LIBRARY_PLACE];
        assert!(place.items.is_empty());
        assert_ne!(place.when_empty, crate::chooser::LIBRARY_WHEN_EMPTY);
        assert!(
            place.when_empty.contains("Notepad files could not be read"),
            "{}",
            place.when_empty
        );
        let update = app.library.source().cached();
        assert!(update.retry && !update.busy);
        assert_eq!(
            question.places()[crate::chooser::RECENT_PLACE].label,
            "Recent files"
        );
    }

    #[test]
    fn save_as_offers_the_filesystem_alone_and_writes_the_file_chosen() {
        let (asked, _explorer) = file_explorer();
        let (mut app, scratch) = App::scratch("save-place");
        type_text(&mut app, "hello");
        app.run_command(Command::SaveAs);
        let question = asked
            .borrow()
            .last()
            .cloned()
            .expect("File Explorer was asked");
        assert!(question.places().is_empty());
        assert!(question.purpose().names_a_file());
        assert_eq!(
            question.name(),
            "Untitled.txt",
            "an unnamed Notepad file is offered under the name its tab shows"
        );

        let path = scratch.path("hello.txt");
        answer_explorer(&mut app, chose(&path));
        app.finish_saves_for_test();
        assert!(!app.choosing());
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file was written"),
            "hello"
        );
    }

    fn edited_file_and_failing_destination(
        name: &str,
    ) -> (App, ScratchStore, std::path::PathBuf, std::path::PathBuf) {
        let (mut app, scratch, original) = opened_app(name, "original.txt", "original");
        app.active_tab_mut().unwrap().document.select_all();
        type_text(&mut app, "edited");
        let destination = scratch.path("missing/copy.txt");
        (app, scratch, original, destination)
    }

    #[test]
    fn a_failed_save_as_leaves_the_tab_on_its_own_file_which_save_still_writes() {
        let (mut app, scratch, original, destination) =
            edited_file_and_failing_destination("failed-save-as-keeps-file");
        let disk = app.tabs[app.active].record.disk;
        assert!(disk.is_some());
        app.write_file(app.active, &destination);
        app.finish_saves_for_test();

        let tab = &app.tabs[app.active];
        assert!(matches!(&tab.record.backing, Backing::File { path } if *path == original));
        assert_eq!(
            tab.record.disk, disk,
            "changes to the file are still noticed"
        );
        assert!(tab.save_failure.is_some());
        assert!(tab.document.is_modified());
        assert_eq!(tab.document.text(), "edited");
        assert!(!destination.exists());
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "original");

        let mut app = reopen_after_release(app, &scratch);
        let index = tab_backed_by(&app, &original).expect("the tab is still on its own file");
        app.select_tab(index);
        app.run_command(Command::Save);
        app.finish_saves_for_test();
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "edited");
        assert!(!destination.exists());
    }

    #[test]
    fn retrying_a_failed_save_as_writes_its_destination_and_never_the_tabs_own_file() {
        let (mut app, scratch, original, destination) =
            edited_file_and_failing_destination("failed-save-as-retry");
        app.write_file(app.active, &destination);
        app.finish_saves_for_test();
        let layout = measured(&mut app);
        let band = layout.notice.expect("the failure is shown");
        assert!(band
            .buttons
            .iter()
            .any(|b| b.label == "Retry" && b.control == view::Control::RetryFailedSave));

        app.retry_failed_save();
        app.finish_saves_for_test();
        assert!(app.tabs[app.active].save_failure.is_some());
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "original");

        std::fs::create_dir(scratch.path("missing")).unwrap();
        app.retry_failed_save();
        app.finish_saves_for_test();
        let tab = &app.tabs[app.active];
        assert!(tab.save_failure.is_none());
        assert!(matches!(&tab.record.backing, Backing::File { path } if *path == destination));
        assert!(!tab.document.is_modified());
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), "edited");
        assert_eq!(std::fs::read_to_string(&original).unwrap(), "original");
    }

    fn tab_backed_by(app: &App, path: &std::path::Path) -> Option<usize> {
        app.tabs.iter().position(
            |tab| matches!(&tab.record.backing, Backing::File { path: open } if open == path),
        )
    }

    /// Two files open in one window, the first in front with an edit.
    fn two_files(name: &str) -> (App, ScratchStore, std::path::PathBuf, std::path::PathBuf) {
        let (mut app, scratch) = App::scratch(name);
        let first = open_file(&mut app, &scratch, "first.txt", "first");
        let second = open_file(&mut app, &scratch, "second.txt", "second");
        app.select_tab(tab_backed_by(&app, &first).unwrap());
        app.active_tab_mut().unwrap().document.select_all();
        type_text(&mut app, "first, edited");
        (app, scratch, first, second)
    }

    #[test]
    fn a_save_as_answer_saves_the_tab_that_asked_after_another_comes_to_the_front() {
        let (_asked, _explorer) = file_explorer();
        let (mut app, scratch, first, second) = two_files("save-as-origin-activation");
        let destination = scratch.path("destination.txt");
        seeddesk_atomic_file::write(&destination, "replaced only with approval").unwrap();
        app.run_command(Command::SaveAs);
        assert!(app.choosing());

        app.open_path(&second);
        assert_eq!(app.active, tab_backed_by(&app, &second).unwrap());
        // Reordering the tabs moves the asking tab to another index.
        let from = tab_backed_by(&app, &second).unwrap();
        app.reorder_tab(
            seeddesk_app_widgets::reorder::Move::before(from, 0, app.tabs.len()).unwrap(),
        );
        assert_eq!(tab_backed_by(&app, &second), Some(0));
        assert!(
            app.choosing(),
            "selecting or moving tabs keeps the question"
        );

        answer_explorer(&mut app, chose_replacing(&destination));
        app.finish_saves_for_test();
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "first, edited"
        );
        assert!(tab_backed_by(&app, &first).is_none());
        let asked = tab_backed_by(&app, &destination).expect("the asking tab took the file");
        assert_eq!(app.tabs[asked].document.text(), "first, edited");
        let other = tab_backed_by(&app, &second).expect("the other tab keeps its file");
        assert_eq!(app.tabs[other].document.text(), "second");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "second");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "first");
    }

    /// An earlier Save and close can finish while Save as is asking for the
    /// same tab. Its question is withdrawn with it, and an answer already on
    /// its way writes nothing and binds no other tab to the chosen file.
    #[test]
    fn closing_the_tab_that_asked_withdraws_its_save_as_question() {
        for answered_first in [false, true] {
            let (_asked, _explorer) = file_explorer();
            let (mut app, scratch, first, second) = two_files("save-as-origin-close");
            app.saves.manual = true;
            app.save_active(true);
            app.run_command(Command::SaveAs);
            assert!(app.choosing());
            let destination = scratch.path("destination.txt");
            if answered_first {
                assert!(stand_in::answer_waiting(chose(&destination)));
            }

            app.finish_saves_for_test();
            assert!(
                tab_backed_by(&app, &first).is_none(),
                "the earlier save closed it"
            );
            assert!(!app.choosing(), "its question went with it");
            assert!(
                !stand_in::answer_waiting(chose(&destination)),
                "File Explorer is no longer asked"
            );
            app.tick(Instant::now());
            app.finish_saves_for_test();
            assert!(!destination.exists());
            let other = tab_backed_by(&app, &second).expect("the other tab keeps its file");
            assert_eq!(app.tabs[other].document.text(), "second");
            assert_eq!(std::fs::read_to_string(&first).unwrap(), "first, edited");
            assert!(app
                .status_words()
                .text
                .contains("The document that asked to save has closed"));
        }
    }

    #[test]
    fn while_file_explorer_asks_the_window_waits_for_its_answer() {
        let (asked, _explorer) = file_explorer();
        let (mut app, _scratch) = App::scratch("waiting-for-file-explorer");
        type_text(&mut app, "kept");
        app.run_command(Command::Open);
        assert!(app.choosing());
        app.key(&typed("x"));
        assert_eq!(app.active_tab().expect("a tab").document.text(), "kept");
        assert!(app
            .window_commands()
            .commands
            .iter()
            .all(|entry| !entry.enabled));
        app.run_command(Command::SaveAs);
        assert_eq!(asked.borrow().len(), 1, "one question at a time");

        answer_explorer(
            &mut app,
            Answer::Unavailable("Unlock the desktop first.".to_owned()),
        );
        assert!(!app.choosing());
        assert!(
            app.status_words()
                .text
                .contains("Unlock the desktop first."),
            "{:?}",
            app.status_words()
        );
    }

    #[test]
    fn a_saved_local_file_outlives_its_tab_and_waits_in_the_library() {
        let scratch = ScratchStore::new("saved-local");
        let mut app = open_app(&scratch.root);
        type_text(&mut app, "Shopping\nmilk");
        app.run_command(Command::Save);
        app.finish_saves_for_test();
        assert!(matches!(
            app.tabs[0].record.backing,
            Backing::Local {
                saved: true,
                name: Some(ref name)
            } if name == "Shopping"
        ));
        assert!(
            !app.tabs[0].needs_attention(),
            "a saved file has nothing pending"
        );

        app.close_tab(0);
        assert!(app.modal.is_none(), "a saved file closes without asking");
        let library = app.store.library().expect("a library");
        assert_eq!(library.len(), 1);
        assert_eq!(library[0].title(), "Shopping");

        app.open_library(&library[0].id);
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "Shopping\nmilk"
        );
        app.finish();
    }

    #[test]
    fn a_failed_rename_keeps_the_name_and_backing_until_both_writes_succeed() {
        for content in [false, true] {
            for pointer in [false, true] {
                let (mut app, scratch) = App::scratch(&format!("rename-{content}-{pointer}"));
                type_text(&mut app, "text to keep");
                let backing = app.tabs[0].record.backing.clone();
                app.run_command(Command::Rename);
                let Some(Modal::Name(prompt)) = app.modal.as_mut() else {
                    panic!("name");
                };
                prompt.field.select_all();
                prompt.field.insert("new name");
                if content {
                    block_content(&scratch);
                } else {
                    block_records(&scratch);
                }
                if pointer {
                    let layout = measured(&mut app);
                    let view::PanelLayout::Name(name) = &layout.modal.as_ref().unwrap().inner
                    else {
                        panic!("name");
                    };
                    click_at(
                        &mut app,
                        &layout,
                        f64::from(name.accept.x + 2),
                        f64::from(name.accept.y + 2),
                        1000,
                    );
                } else {
                    app.run_window_command(
                        seeddesk_app_documents::commands::DOCUMENT_COMMAND_START,
                    );
                }
                let Some(Modal::Name(prompt)) = app.modal.as_ref() else {
                    panic!("failed rename stays open");
                };
                assert_eq!(prompt.field.text(), "new name");
                assert!(prompt.complaint.is_some());
                assert_eq!(app.tabs[0].record.backing, backing);
                assert!(!app.status_words().text.contains("Kept"));
                if content {
                    restore_content(&scratch);
                } else {
                    restore_records(&scratch);
                }
                app.run_window_command(seeddesk_app_documents::commands::DOCUMENT_COMMAND_START);
                assert!(app.modal.is_none());
                assert!(
                    matches!(&app.tabs[0].record.backing, Backing::Local { name: Some(name), saved: true } if name == "new name")
                );
                assert_eq!(
                    app.store
                        .read_content(&app.tabs[0].record.id)
                        .unwrap()
                        .as_deref(),
                    Some("text to keep")
                );
                assert!(app.tabs[0].document.is_modified());
            }
        }
    }

    /// A regular file in place of the content directory makes every content
    /// write fail, even when the tests run as a user who can bypass modes.
    #[track_caller]
    pub(super) fn block_content(scratch: &ScratchStore) {
        block_dir_with_file(scratch, "content");
    }

    #[track_caller]
    pub(super) fn restore_content(scratch: &ScratchStore) {
        restore_blocked_dir(scratch, "content");
    }

    #[track_caller]
    pub(super) fn block_records(scratch: &ScratchStore) {
        block_file_with_dir(scratch, "state.json");
    }

    #[track_caller]
    pub(super) fn restore_records(scratch: &ScratchStore) {
        restore_blocked_file(scratch, "state.json");
    }

    #[test]
    fn closing_a_saved_local_file_stores_edits_without_waiting_for_autosave() {
        let (mut app, _scratch) = App::scratch("immediate-local-close");
        type_text(&mut app, "Shopping\nmilk");
        app.key(&shortcut('s'));
        let id = app.tabs[0].record.id.clone();
        app.new_local_tab();
        app.select_tab(0);
        type_text(&mut app, " and bread");
        assert_eq!(
            app.store.read_content(&id).unwrap().as_deref(),
            Some("Shopping\nmilk")
        );

        // No tick or clock advancement between typing and Ctrl+W.
        app.key(&shortcut('w'));
        assert!(app.modal.is_none());
        assert!(app.tab_index(&id).is_none());
        assert_eq!(
            app.store.read_content(&id).unwrap().as_deref(),
            Some("Shopping\nmilk and bread")
        );
        app.open_library(&id);
        assert_eq!(
            app.active_tab().unwrap().document.text(),
            "Shopping\nmilk and bread"
        );
    }

    #[test]
    fn a_failed_local_save_keeps_saved_state_and_can_be_retried() {
        for saved in [false, true] {
            let (mut app, scratch) = App::scratch(if saved {
                "failed-local-save-again"
            } else {
                "failed-local-save-first"
            });
            type_text(&mut app, "Shopping\nmilk");
            if saved {
                app.key(&shortcut('s'));
                app.finish_saves_for_test();
            }
            let id = app.tabs[0].record.id.clone();
            let backing = app.tabs[0].record.backing.clone();
            let stored_revision = app.tabs[0].stored_revision;
            type_text(&mut app, " and bread");
            block_content(&scratch);

            app.key(&shortcut('s'));
            app.finish_saves_for_test();
            assert_eq!(app.tabs.len(), 1);
            assert_eq!(app.tabs[0].record.backing, backing);
            assert_eq!(app.tabs[0].stored_revision, stored_revision);
            assert!(app.tabs[0].document.is_modified());
            assert!(app.status_words().is_trouble());
            assert!(app
                .status_words()
                .text
                .contains("cannot store this tab's text"));

            restore_content(&scratch);
            app.key(&shortcut('s'));
            app.finish_saves_for_test();
            assert!(app.tabs[0].record.backing.survives_close());
            assert!(!app.tabs[0].document.is_modified());
            assert!(!app.tabs[0].record.modified);
            assert_eq!(
                app.tabs[0].stored_revision,
                Some((false, app.tabs[0].document.revision()))
            );
            assert!(!app.status_words().is_trouble());
            app.key(&shortcut('w'));
            app.open_library(&id);
            assert_eq!(
                app.active_tab().unwrap().document.text(),
                "Shopping\nmilk and bread"
            );
        }
    }

    #[test]
    fn a_failed_close_write_asks_and_a_failed_save_answer_keeps_the_tab() {
        let (mut app, scratch) = App::scratch("failed-local-close-save");
        type_text(&mut app, "Shopping\nmilk");
        app.key(&shortcut('s'));
        let id = app.tabs[0].record.id.clone();
        let stored_revision = app.tabs[0].stored_revision;
        app.new_local_tab();
        app.select_tab(0);
        type_text(&mut app, " and bread");
        block_content(&scratch);

        app.key(&shortcut('w'));
        let Some(Modal::Confirm(confirm)) = &app.modal else {
            panic!("a failed close write asks whether to save");
        };
        assert_eq!(confirm.target, id);
        assert_eq!(
            confirm.question.title(),
            "Save changes to \u{201c}Shopping\u{201d}?"
        );
        assert_eq!(
            confirm
                .question
                .choices()
                .iter()
                .map(|choice| choice.label.as_str())
                .collect::<Vec<_>>(),
            ["Don't save", "Cancel", "Save"]
        );
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tabs[0].stored_revision, stored_revision);
        assert!(app.status_words().is_trouble());

        app.key(&named(Key::Enter));
        assert_eq!(app.tabs.len(), 2, "a failed Save answer must not close");
        assert_eq!(app.tabs[0].stored_revision, stored_revision);
        assert!(app.tabs[0].document.is_modified());
        assert!(app.status_words().is_trouble());
        assert!(app
            .status_words()
            .text
            .contains("cannot store this tab's text"));

        app.key(&shortcut('w'));
        restore_content(&scratch);
        app.key(&named(Key::Enter));
        assert!(app.tab_index(&id).is_none());
        app.open_library(&id);
        assert_eq!(
            app.active_tab().unwrap().document.text(),
            "Shopping\nmilk and bread"
        );
    }

    #[test]
    fn dont_save_after_a_failed_local_close_write_still_closes() {
        let (mut app, scratch) = App::scratch("failed-local-close-discard");
        type_text(&mut app, "Shopping\nmilk");
        app.key(&shortcut('s'));
        let id = app.tabs[0].record.id.clone();
        app.new_local_tab();
        app.select_tab(0);
        type_text(&mut app, " and bread");
        block_content(&scratch);

        app.key(&shortcut('w'));
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));
        app.key(&named(Key::Tab));
        app.key(&named(Key::Enter));
        assert!(app.modal.is_none());
        assert!(app.tab_index(&id).is_none());
        restore_content(&scratch);
        assert_eq!(
            app.store.read_content(&id).unwrap().as_deref(),
            Some("Shopping\nmilk")
        );
        app.open_library(&id);
        assert_eq!(app.active_tab().unwrap().document.text(), "Shopping\nmilk");
    }

    #[test]
    fn local_close_bookkeeping_errors_do_not_complete_an_explicit_failed_save() {
        for save_answer in [false, true] {
            let (mut app, scratch) = App::scratch(if save_answer {
                "failed-local-save-bookkeeping"
            } else {
                "failed-local-close-bookkeeping"
            });
            type_text(&mut app, "Shopping\nmilk");
            app.key(&shortcut('s'));
            app.finish_saves_for_test();
            let id = app.tabs[0].record.id.clone();
            app.new_local_tab();
            app.select_tab(0);
            type_text(&mut app, " and bread");
            if save_answer {
                block_content(&scratch);
                app.key(&shortcut('w'));
                assert!(matches!(app.modal, Some(Modal::Confirm(_))));
                restore_content(&scratch);
            }
            block_records(&scratch);

            if save_answer {
                app.key(&named(Key::Enter));
            } else {
                app.key(&shortcut('w'));
            }
            assert!(app.modal.is_none());
            assert_eq!(
                app.tab_index(&id).is_some(),
                save_answer,
                "an explicit Save must keep its tab open after a record failure"
            );
            if save_answer {
                assert!(app.tabs[app.tab_index(&id).unwrap()].document.is_modified());
            }
            assert_eq!(
                app.store.read_content(&id).unwrap().as_deref(),
                Some("Shopping\nmilk and bread")
            );
            assert!(
                app.status_words().is_trouble(),
                "the bookkeeping failure stays visible"
            );
        }
    }

    #[test]
    fn a_failed_draft_record_update_is_retried_before_the_next_window_loads() {
        for edit_again in [false, true] {
            let (mut app, scratch, path) = opened_app(
                if edit_again {
                    "draft-record-retry-edit"
                } else {
                    "draft-record-retry-finish"
                },
                "notes.txt",
                b"from disk\n",
            );
            let index = app.active;
            let id = app.tabs[index].record.id.clone();
            type_text(&mut app, "new ");
            block_records(&scratch);

            assert!(app.flush_tab(index, false), "the content write succeeds");
            assert_eq!(
                app.store.read_content(&id).unwrap().as_deref(),
                Some("new from disk\n")
            );
            assert!(
                !app.tabs[index].record.modified,
                "the failed metadata was not cached"
            );
            assert!(app.status_words().is_trouble());

            restore_records(&scratch);
            if edit_again {
                type_text(&mut app, "more ");
                assert!(app.flush_tab(index, false));
                assert!(app.tabs[index].record.modified);
            }
            let expected = app.tabs[index].document.text().to_owned();
            app.finish();
            assert!(
                app.tabs[index].record.modified,
                "the forced flush retries metadata"
            );
            drop(app);

            let mut next = open_app(&scratch.root);
            let tab = &next.tabs[next.tab_index(&id).expect("the retained file tab")];
            assert_eq!(
                tab.document.text(),
                expected,
                "the draft wins over the older file"
            );
            assert!(tab.document.is_modified());
            assert_eq!(std::fs::read(&path).unwrap(), b"from disk\n");
            next.finish();
        }
    }

    #[test]
    fn pasting_crlf_uses_the_files_ending_and_preserves_lone_carriage_returns() {
        for (name, original, expected) in [
            ("paste-crlf", "before\r\n", "before\r\nx\r\ny\rz\r\n"),
            ("paste-lf", "before\n", "before\nx\ny\rz\n"),
        ] {
            let (mut app, _scratch, path) = opened_app(name, "notes.txt", original.as_bytes());
            app.key(&ctrl_named(Key::End));
            app.paste_for_test("x\r\ny\rz\r\n");
            assert_eq!(
                app.active_tab().unwrap().document.text(),
                "before\nx\ny\rz\n"
            );
            app.key(&shortcut('s'));
            app.finish_saves_for_test();
            assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());
        }
    }

    #[test]
    fn pasting_crlf_at_multiple_carets_normalizes_both_line_count_branches() {
        for (name, paste, expected) in [
            ("paste-crlf-matched", "x\r\nY\r", "xab\r\nY\rcd"),
            (
                "paste-crlf-mismatch",
                "x\r\nY\r\nZ",
                "x\r\nY\r\nZab\r\nx\r\nY\r\nZcd",
            ),
        ] {
            let (mut app, _scratch, path) = opened_app(name, "notes.txt", b"ab\r\ncd");
            app.active_tab_mut().unwrap().document.toggle_caret(3);
            assert_eq!(app.active_tab().unwrap().document.cursor_count(), 2);
            app.paste_for_test(paste);
            app.key(&shortcut('s'));
            app.finish_saves_for_test();
            assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());
        }
    }

    #[test]
    fn saving_a_file_writes_it_and_reading_it_back_finds_the_same_text() {
        let (mut app, _scratch, path) = opened_app("save-file", "notes.txt", b"from disk\n");
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "from disk\n"
        );

        app.key(&ctrl_named(Key::End));
        type_text(&mut app, "and more");
        assert!(app.active_tab().expect("a tab").needs_attention());
        app.run_command(Command::Save);
        app.finish_saves_for_test();
        assert!(!app.active_tab().expect("a tab").needs_attention());
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file"),
            "from disk\nand more"
        );
    }

    #[test]
    fn closing_a_changed_tab_asks_the_shared_question_and_enter_saves_it() {
        let (mut app, _scratch, path) = opened_app("save-changes", "letter.txt", b"Dear");
        assert_eq!(app.window_title(), "letter.txt \u{2014} Notepad");
        app.key(&ctrl_named(Key::End));
        type_text(&mut app, " friend");
        assert_eq!(app.window_title(), "\u{2022} letter.txt \u{2014} Notepad");

        let tabs = app.tabs.len();
        app.close_tab(app.active);
        let Some(Modal::Confirm(confirm)) = &app.modal else {
            panic!("closing a changed tab asks first");
        };
        assert_eq!(
            confirm.question.title(),
            "Save changes to \u{201c}letter.txt\u{201d}?"
        );
        let answers: Vec<&str> = confirm
            .question
            .choices()
            .iter()
            .map(|choice| choice.label.as_str())
            .collect();
        assert_eq!(answers, ["Don't save", "Cancel", "Save"]);

        app.key(&named(Key::Escape));
        assert!(app.modal.is_none());
        assert_eq!(app.tabs.len(), tabs);

        app.close_tab(app.active);
        app.key(&named(Key::Enter));
        app.finish_saves_for_test();
        assert!(app.modal.is_none());
        assert_eq!(app.tabs.len(), tabs - 1);
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file"),
            "Dear friend"
        );
    }

    /// Tab walks the answers, and Enter gives the one it reached.
    #[test]
    fn walking_to_dont_save_closes_the_tab_without_writing() {
        let (mut app, _scratch, path) = opened_app("dont-save", "draft.txt", b"kept");
        type_text(&mut app, "lost ");
        let tabs = app.tabs.len();
        app.close_tab(app.active);
        app.key(&named(Key::Tab));
        app.key(&named(Key::Enter));
        assert_eq!(app.tabs.len(), tabs - 1);
        assert_eq!(std::fs::read_to_string(&path).expect("the file"), "kept");
    }

    #[test]
    fn the_open_question_offers_the_files_opened_lately() {
        let (asked, _explorer) = file_explorer();
        let (mut app, scratch) = App::scratch("recent-files");
        app.recent = super::Recent::at(scratch.path("recent-files.json"));
        open_file(&mut app, &scratch, "shopping.txt", b"bread");
        let tab = app.active;
        app.close_tab(tab);
        assert!(!app
            .tabs
            .iter()
            .any(|tab| matches!(&tab.record.backing, Backing::File { .. })));

        app.run_command(Command::Open);
        let question = asked
            .borrow()
            .last()
            .cloned()
            .expect("File Explorer was asked");
        let recent = question.places()[crate::chooser::RECENT_PLACE].clone();
        assert_eq!(recent.label, "Recent files");
        assert_eq!(recent.items.len(), 1);
        assert_eq!(recent.items[0].label, "shopping.txt");
        answer_explorer(
            &mut app,
            Answer::Item {
                place: crate::chooser::RECENT_PLACE,
                id: recent.items[0].id.clone(),
            },
        );
        assert!(!app.choosing());
        app.finish_open_for_test();
        assert_eq!(app.active_tab().expect("a tab").document.text(), "bread");
    }

    #[test]
    fn remote_save_completion_preserves_edits_made_while_the_write_was_waiting() {
        let (mut app, scratch) = App::scratch("remote-write-revision");
        let path = scratch.path("remote.txt");
        type_text(&mut app, "first");
        app.write_remote(app.active, &path, false);
        type_text(&mut app, " second");
        app.finish_saves_for_test();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "first");
        assert_eq!(app.tabs[app.active].document.text(), "first second");
        assert!(app.tabs[app.active].document.is_modified());
        assert!(app.tabs[app.active].record.disk.is_some());
    }

    #[test]
    fn remote_reload_reply_never_erases_text_typed_after_the_request() {
        let (mut app, _scratch, path) = opened_app("remote-read-revision", "remote.txt", "old");
        let tab = &app.tabs[app.active];
        let revision = tab.document.revision();
        app.remote.submit(crate::remote::Job::Read {
            shown: app.shown(None),
            free: app.stated_free(),
            path: path.clone(),
            seen: None,
            wake: Default::default(),
            intent: crate::remote::Read::Reload {
                id: tab.record.id.clone(),
                revision,
                request: tab.comparison_request,
                save_ticket: tab.save_ticket,
            },
        });
        type_text(&mut app, "new");
        let expected = app.tabs[app.active].document.text().to_owned();
        let deadline = Instant::now() + Duration::from_secs(3);
        while app
            .remote
            .wait(deadline.saturating_duration_since(Instant::now()))
        {
            app.remote_answers(Instant::now());
            if app.status.text().contains("edits were kept") {
                break;
            }
        }
        assert_eq!(app.tabs[app.active].document.text(), expected);
        assert!(app.status.text().contains("edits were kept"));
    }

    #[test]
    fn a_file_changed_underneath_offers_to_be_reloaded() {
        let (mut app, _scratch, path) = opened_app("disk-change", "watched.txt", b"original");
        assert!(app.active_tab().expect("a tab").disk_change.is_none());
        let mut now = Instant::now();
        arm_file_watch(&mut app, &path, now);

        seeddesk_atomic_file::write(&path, b"someone else wrote this").expect("the file changed");
        wait_for_disk_change(&mut app, &path, &mut now);
        let change = app
            .active_tab()
            .expect("a tab")
            .disk_change
            .clone()
            .expect("the change was noticed");
        assert!(change.reloadable);
        assert!(change.message.contains("watched.txt"));

        app.reload_active();
        app.finish_comparison_for_test();
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "someone else wrote this"
        );
        assert!(app.active_tab().expect("a tab").disk_change.is_none());
    }

    #[test]
    fn a_followed_file_is_looked_at_the_moment_it_changes_rather_than_a_second_later() {
        let (mut app, _scratch, path) = opened_app("disk-followed", "watched.txt", b"original");
        let mut now = Instant::now();
        app.tick(now);
        assert!(app.active_tab().expect("a tab").disk_change.is_none());
        arm_file_watch(&mut app, &path, now);
        assert!(app.active_tab().expect("a tab").disk_change.is_none());
        seeddesk_atomic_file::write(&path, b"someone else wrote this").expect("the file changed");
        wait_for_disk_change(&mut app, &path, &mut now);
        assert!(
            app.active_tab().expect("a tab").disk_change.is_some(),
            "the change was noticed"
        );
        let shown = app.active_tab().expect("a tab").disk_change.clone();
        app.tick(now);
        assert_eq!(app.active_tab().expect("a tab").disk_change, shown);
    }

    fn wait_for_watch(app: &App) {
        use seeddesk_app_window::shell::calloop::{
            generic::Generic, EventLoop, Interest, Mode, PostAction,
        };
        let Some(watch) = app.disk_watch.as_ref() else {
            return;
        };
        let mut waiting: EventLoop<'static, bool> = EventLoop::try_new().unwrap();
        waiting
            .handle()
            .insert_source(
                Generic::new(watch.watcher.clone(), Interest::READ, Mode::Level),
                |_, _, ready: &mut bool| {
                    *ready = true;
                    Ok(PostAction::Remove)
                },
            )
            .unwrap();
        let mut ready = false;
        while !ready {
            waiting.dispatch(None, &mut ready).unwrap();
        }
    }

    fn arm_file_watch(app: &mut App, path: &Path, now: Instant) {
        app.tick(now);
        while app.disk_watch.as_ref().is_some_and(|watch| {
            watch.followed.get(path).is_some_and(|followed| {
                watch.watcher.status(followed.watched) == Some(WatchStatus::Pending)
            })
        }) {
            wait_for_watch(app);
            app.tick(now);
        }
        app.tick(now);
    }

    fn wait_for_disk_change(app: &mut App, path: &Path, now: &mut Instant) {
        assert!(app.active_tab().expect("a tab").disk_change.is_none());
        loop {
            let followed = app.disk_watch.as_ref().is_some_and(|watch| {
                watch
                    .followed
                    .get(path)
                    .is_some_and(|followed| watch.watcher.follows(followed.watched))
            });
            if !followed {
                *now += DISK_POLL;
                app.tick(*now);
                return;
            }
            wait_for_watch(app);
            app.tick(*now);
            if app.active_tab().expect("a tab").disk_change.is_some() {
                return;
            }
        }
    }

    #[test]
    fn keeping_your_own_version_stops_the_offer_until_the_file_moves_again() {
        let (mut app, _scratch, path) = opened_app("keep-mine", "watched.txt", b"original");
        let mut now = Instant::now();
        arm_file_watch(&mut app, &path, now);
        seeddesk_atomic_file::write(&path, b"changed once").expect("the file changed");
        wait_for_disk_change(&mut app, &path, &mut now);
        assert!(app.active_tab().expect("a tab").disk_change.is_some());

        app.keep_mine();
        assert!(app.active_tab().expect("a tab").disk_change.is_none());
        now += DISK_POLL;
        app.tick(now);
        assert!(
            app.active_tab().expect("a tab").disk_change.is_none(),
            "the same change was not announced twice"
        );

        seeddesk_atomic_file::write(&path, b"changed again").expect("the file changed");
        wait_for_disk_change(&mut app, &path, &mut now);
        assert!(app.active_tab().expect("a tab").disk_change.is_some());
    }

    #[test]
    fn a_file_that_disappears_says_so_and_offers_no_reload() {
        let (mut app, _scratch, path) = opened_app("disk-gone", "gone.txt", b"here for now");
        let mut now = Instant::now();
        arm_file_watch(&mut app, &path, now);
        std::fs::remove_file(&path).expect("the file went away");
        wait_for_disk_change(&mut app, &path, &mut now);
        let change = app
            .active_tab()
            .expect("a tab")
            .disk_change
            .clone()
            .expect("it was noticed");
        assert!(!change.reloadable);
        assert!(change.message.contains("gone"));
    }

    #[test]
    fn an_unreadable_file_is_refused_with_a_reason_rather_than_opened() {
        let (mut app, scratch) = App::scratch("unreadable");
        let path = scratch.path("binary.bin");
        seeddesk_atomic_file::write(&path, [0x80]).expect("invalid UTF-8 without a UTF-16 BOM");
        app.open_path(&path);
        app.finish_open_for_test();
        assert_eq!(app.tabs.len(), 1, "no tab was opened for it");
        let message = app.status_words().text;
        assert!(message.contains("not text"), "{message}");
    }

    #[test]
    fn a_status_message_goes_by_itself_once_its_time_is_up() {
        let (mut app, _scratch) = App::scratch("status-goes");
        let said = Instant::now();
        app.say(Words::quiet("Saved"), said);
        assert_eq!(app.status_words(), Words::quiet("Saved"));
        assert_eq!(
            app.status_wait(said),
            Some(STATUS_LIFETIME),
            "the window wakes for it to go"
        );
        app.redraw = false;
        assert!(!app.update_status(said + STATUS_LIFETIME - Duration::from_millis(1)));
        assert_eq!(app.status_words().text, "Saved", "it stands its whole time");
        assert!(!app.redraw);
        assert!(app.update_status(said + STATUS_LIFETIME + Duration::from_millis(1)));
        assert!(app.redraw, "and the window shows it gone");
        let resting = app.status_words();
        assert!(
            resting.text.starts_with("Save (Ctrl+S)"),
            "{}",
            resting.text
        );
        assert_eq!(resting.tone, Tone::Faint);
        assert_eq!(
            app.status_wait(said + STATUS_LIFETIME * 2),
            None,
            "nothing more to wake for"
        );
        app.say(Words::trouble("cannot save"), said);
        assert!(app.status_words().is_trouble());
        assert!(app.update_status(said + STATUS_LIFETIME + Duration::from_millis(1)));
        assert!(!app.status_words().is_trouble());
    }

    #[test]
    fn the_clipboard_leaves_and_arrives_through_the_shell() {
        let (mut app, _scratch) = App::scratch("clipboard");
        type_text(&mut app, "copy me");
        app.key(&shortcut('a'));
        app.key(&shortcut('c'));
        assert_eq!(
            app.effects.last(),
            Some(&Effect::OfferClipboard("copy me".to_owned()))
        );
        app.effects.clear();
        app.key(&named(Key::End));
        app.key(&shortcut('v'));
        assert_eq!(
            app.effects.last(),
            Some(&Effect::RequestPaste(app.paste_destination().unwrap()))
        );
        app.paste_for_test(" twice");
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "copy me twice"
        );
    }

    #[test]
    fn the_shortcuts_do_what_the_toolbar_does() {
        let (_, _explorer) = file_explorer();
        let (mut app, _scratch) = App::scratch("shortcuts");
        app.key(&shortcut('t'));
        assert_eq!(app.tabs.len(), 2);
        app.key(&shortcut('n'));
        assert_eq!(app.effects.last(), Some(&Effect::OpenWindow));
        app.key(&shortcut('o'));
        assert!(app.choosing(), "File Explorer asks which file");
        answer_explorer(&mut app, Answer::Cancelled);
        assert!(!app.choosing());
        app.key(&shortcut('w'));
        assert_eq!(app.tabs.len(), 1, "an empty tab closes without asking");
    }

    #[test]
    fn undo_and_redo_reach_the_tab_in_front() {
        let (mut app, _scratch) = App::scratch("undo");
        type_text(&mut app, "hello");
        app.key(&shortcut('z'));
        assert_eq!(app.active_tab().expect("a tab").document.text(), "");
        app.key(&shortcut('y'));
        assert_eq!(app.active_tab().expect("a tab").document.text(), "hello");
    }

    #[test]
    fn a_window_always_has_somewhere_to_type() {
        let (mut app, _scratch) = App::scratch("last-tab");
        app.close_tab(0);
        assert_eq!(app.tabs.len(), 1);
        assert!(app.tabs[0].document.text().is_empty());
    }

    #[test]
    fn breaking_long_lines_to_fit_changes_the_drawing_and_never_the_file() {
        let text = "one very long line that the window has no room to show in one go\n";
        let (mut app, _scratch, path) = opened_app("wrap-file", "long.txt", text.as_bytes());
        app.set_viewport(10, 20);

        app.run_command(Command::ToggleWrap);
        assert!(app.wrap);
        let tab = app.active_tab().expect("a tab");
        assert!(tab.row_count() > 2, "the line is drawn on several rows");
        assert_eq!(
            tab.document.line_count(),
            2,
            "but the text still holds the lines it arrived with"
        );

        app.run_command(Command::Save);
        app.finish_saves_for_test();
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file"),
            text,
            "and the file was written back exactly as it was read"
        );
    }

    #[test]
    fn up_and_down_cross_one_row_of_a_line_that_was_broken_to_fit() {
        let (mut app, _scratch) = App::scratch("wrap-motion");
        app.set_viewport(10, 20);
        type_text(&mut app, "alpha beta gamma delta epsilon");
        app.run_command(Command::ToggleWrap);
        let tab = app.active_tab().expect("a tab");
        assert_eq!(tab.row_count(), 2, "one line drawn as two rows");

        app.key(&named(Key::Home));
        assert_eq!(app.active_tab().expect("a tab").document.caret(), 17);
        app.key(&named(Key::Up));
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            0,
            "up crossed one row rather than one line"
        );
        app.key(&named(Key::End));
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            16,
            "end stopped beside the last word on the row"
        );
        app.key(&named(Key::Down));
        assert_eq!(app.active_tab().expect("a tab").document.text().len(), 30);
        assert!(app.active_tab().expect("a tab").document.caret() > 17);
    }

    #[test]
    fn alt_with_up_or_down_moves_the_caret_line_rather_than_the_caret() {
        let (mut app, _scratch) = App::scratch("move-lines");
        app.set_viewport(10, 40);
        type_text(&mut app, "alpha\nbeta\ngamma");
        app.key(&named(Key::Up));
        app.key(&alt_named(Key::Up));
        let text = |app: &App| app.active_tab().expect("a tab").document.text().to_owned();
        assert_eq!(text(&app), "beta\nalpha\ngamma");
        app.key(&alt_named(Key::Down));
        app.key(&alt_named(Key::Down));
        assert_eq!(text(&app), "alpha\ngamma\nbeta");
        let caret = app.active_tab().expect("a tab").document.caret();
        assert!(caret >= 12, "the caret went along with its line");
        app.run_command(Command::Undo);
        assert_eq!(text(&app), "alpha\nbeta\ngamma");
    }

    #[test]
    fn up_on_the_first_line_and_down_on_the_last_reach_the_ends_of_the_text() {
        let (mut app, _scratch) = App::scratch("edge-motion");
        app.set_viewport(10, 40);
        type_text(&mut app, "alpha\nbeta\ngamma");

        app.key(&named(Key::Home));
        assert_eq!(app.active_tab().expect("a tab").document.caret(), 11);
        app.key(&named(Key::Down));
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            16,
            "down off the last line landed on the last character"
        );
        app.key(&named(Key::Down));
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            16,
            "and there it stays"
        );

        app.key(&named(Key::Up));
        app.key(&named(Key::Up));
        assert_eq!(app.active_tab().expect("a tab").document.caret(), 5);
        app.key(&named(Key::Up));
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            0,
            "up off the first line landed on the first character"
        );
        app.key(&named(Key::Up));
        assert_eq!(app.active_tab().expect("a tab").document.caret(), 0);
    }

    #[test]
    fn the_ends_of_the_text_are_reached_off_the_first_and_last_broken_rows() {
        let (mut app, _scratch) = App::scratch("wrap-edge-motion");
        app.set_viewport(10, 12);
        type_text(&mut app, "alpha beta gamma");
        app.run_command(Command::ToggleWrap);
        assert_eq!(
            app.active_tab().expect("a tab").row_count(),
            2,
            "one line drawn as two rows"
        );

        app.key(&named(Key::Home));
        assert_eq!(app.active_tab().expect("a tab").document.caret(), 11);
        app.key(&named(Key::Up));
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            0,
            "up crossed a row rather than falling off the top"
        );
        app.key(&named(Key::Down));
        app.key(&named(Key::Down));
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            16,
            "down off the last row landed on the last character"
        );
        app.key(&named(Key::Up));
        app.key(&named(Key::Up));
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            0,
            "and up off the first row landed on the first"
        );
    }

    #[test]
    fn shift_off_an_edge_selects_to_the_end_of_the_text() {
        let (mut app, _scratch) = App::scratch("edge-selection");
        app.set_viewport(10, 40);
        type_text(&mut app, "alpha\nbeta\ngamma");
        app.key(&named(Key::Home));
        app.key(&shifted(Key::Down));
        assert_eq!(
            selected(&app),
            Some("gamma"),
            "shift and down off the last line took the rest of the text with it"
        );
    }

    #[test]
    fn a_run_of_down_through_broken_rows_keeps_the_column_it_started_in() {
        let (mut app, _scratch) = App::scratch("wrap-column");
        app.set_viewport(10, 12);
        type_text(&mut app, "aaaaaaaaaa bb cccccccccc");
        app.run_command(Command::ToggleWrap);
        app.key(&named(Key::Home));
        app.key(&named(Key::Up));
        app.key(&named(Key::Up));
        assert_eq!(app.active_tab().expect("a tab").document.caret(), 0);
        for _ in 0..8 {
            app.key(&named(Key::Right));
        }
        let column = app.active_tab().expect("a tab").column_of(8);
        assert_eq!(column, 8);
        app.key(&named(Key::Down));
        app.key(&named(Key::Down));
        assert_eq!(
            app.active_tab()
                .expect("a tab")
                .column_of(app.active_tab().expect("a tab").document.caret()),
            8,
            "the short row in between did not drag the caret left for good"
        );
    }

    #[test]
    fn the_rows_a_broken_line_carries_on_into_hang_under_its_first_word() {
        let (mut app, _scratch) = App::scratch("wrap-hanging");
        app.set_viewport(10, 12);
        type_text(&mut app, "    alpha beta gamma delta");
        app.run_command(Command::ToggleWrap);
        let tab = app.active_tab().expect("a tab");
        assert_eq!(tab.row_count(), 4);
        assert_eq!(
            tab.row(0).indent,
            0,
            "the row the line starts on has it all"
        );
        assert_eq!(
            tab.row(1).indent,
            4,
            "the rows carrying on hang under \"alpha\""
        );
        assert_eq!(tab.row_start(1), 10);
        assert_eq!(tab.column_of(10), 4);
        assert_eq!(tab.offset_in_row(1, 0), 10);
        assert_eq!(tab.offset_in_row(1, 4), 10);
        assert_eq!(tab.offset_in_row(1, 5), 11);

        app.key(&named(Key::Home));
        assert_eq!(app.active_tab().expect("a tab").document.caret(), 21);
        for _ in 0..3 {
            app.key(&named(Key::Up));
        }
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            4,
            "up the hanging edge lands on \"alpha\""
        );
        app.key(&named(Key::Right));
        app.key(&named(Key::Down));
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            11,
            "down from the second letter of \"alpha\" is the second letter of \"beta\""
        );

        app.active_tab_mut()
            .expect("a tab")
            .document
            .select_range(4..15);
        app.run_command(Command::Copy);
        assert!(app
            .effects
            .contains(&Effect::OfferClipboard("alpha beta ".to_owned())));
    }

    #[test]
    fn the_choice_to_break_long_lines_comes_back_in_the_next_window() {
        let scratch = ScratchStore::new("wrap-remembered");
        {
            let mut app = open_app(&scratch.root);
            assert!(
                !app.wrap,
                "long lines are left alone until that is asked for"
            );
            app.run_command(Command::ToggleWrap);
            app.finish();
        }
        let mut next = open_app(&scratch.root);
        assert!(next.wrap, "the window came back breaking them");
        next.run_command(Command::ToggleWrap);
        assert!(!next.wrap);
        next.finish();
    }

    #[test]
    fn ctrl_f_looks_for_what_is_typed_into_it_and_shows_the_first_one() {
        let (app, _scratch) = searching("find-typing", "one two one two one", "two");
        assert!(app.typing_in_find(), "the box is what is being typed into");
        assert_eq!(found(&app).matches().len(), 2);
        assert_eq!(found(&app).current(), Some(4..7));
        assert_eq!(found(&app).readout(), "1 of 2");
        assert_eq!(
            selected(&app),
            Some("two"),
            "the match it found is selected, so the text shows where it is"
        );
    }

    #[test]
    fn enter_walks_the_matches_and_comes_round_to_the_first() {
        let (mut app, _scratch) = searching("find-stepping", "a b a b a", "a");
        assert_eq!(found(&app).current(), Some(0..1));
        app.key(&named(Key::Enter));
        assert_eq!(found(&app).current(), Some(4..5));
        assert_eq!(found(&app).readout(), "2 of 3");
        app.key(&named(Key::Enter));
        assert_eq!(found(&app).current(), Some(8..9));
        app.key(&named(Key::Enter));
        assert_eq!(found(&app).current(), Some(0..1), "and round to the first");
        app.key(&shifted(Key::Enter));
        assert_eq!(
            found(&app).current(),
            Some(8..9),
            "and back round to the last"
        );
    }

    #[test]
    fn ctrl_g_takes_the_next_match_while_the_typing_is_in_the_text() {
        let (mut app, _scratch) = searching("find-again", "one two one two one", "two");
        app.key(&named(Key::Tab));
        assert!(!app.typing_in_find(), "the box handed the typing back");
        assert_eq!(found(&app).current(), Some(4..7));
        app.key(&shortcut('g'));
        assert_eq!(found(&app).current(), Some(12..15));
        app.key(&shortcut('g'));
        assert_eq!(found(&app).current(), Some(4..7), "round to the first");

        app.close_find();
        app.key(&shortcut('g'));
        assert!(app.find.is_open() && app.typing_in_find());
    }

    #[test]
    fn f3_and_shift_f3_step_whichever_way_wherever_the_typing_is() {
        const F3: u32 = 0xffc0;
        let shift = TextFieldModifiers {
            shift: true,
            ..TextFieldModifiers::default()
        };
        let (mut app, _scratch) = searching("find-f3", "a b a b a", "a");
        assert_eq!(found(&app).current(), Some(0..1));
        app.key_event(F3, None, TextFieldModifiers::default());
        assert_eq!(found(&app).current(), Some(4..5));
        app.key_event(F3, None, shift);
        assert_eq!(found(&app).current(), Some(0..1));
        app.key(&named(Key::Tab));
        app.key_event(F3, None, shift);
        assert_eq!(
            found(&app).current(),
            Some(8..9),
            "from the text too, and round to the last"
        );

        app.close_find();
        app.key_event(F3, None, TextFieldModifiers::default());
        assert!(app.find.is_open() && app.typing_in_find());
        assert_eq!(found(&app).query(), "a");
    }

    #[test]
    fn a_whole_word_is_something_the_search_is_asked_for() {
        let (mut app, _scratch) = searching("find-word", "cat concat cat_name cat", "cat");
        assert_eq!(found(&app).matches().len(), 4);
        app.toggle_find(Toggle::WholeWord);
        assert_eq!(found(&app).matches(), [0..3, 20..23]);
        assert!(
            app.typing_in_find(),
            "and the box keeps the typing, so the phrase can be changed"
        );
    }

    #[test]
    fn escape_puts_the_search_away_and_leaves_the_caret_on_what_it_found() {
        let (mut app, _scratch) = searching("find-escape", "alpha beta gamma", "gamma");
        assert_eq!(selected(&app), Some("gamma"));
        app.key(&named(Key::Escape));
        assert!(!app.find.is_open());
        assert_eq!(selected(&app), Some("gamma"), "the caret stayed on it");
        type_text(&mut app, "!");
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "alpha beta !",
            "and typing reaches the text again"
        );
    }

    #[test]
    fn a_query_that_stands_nowhere_says_so_and_leaves_the_text_alone() {
        let (app, _scratch) = searching("find-nothing", "alpha beta", "gamma");
        assert!(found(&app).nothing_found());
        assert_eq!(found(&app).readout(), "No matches");
        assert_eq!(selected(&app), None);
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            0,
            "and the caret never moved"
        );
    }

    #[test]
    fn a_search_looks_at_the_tab_in_front_and_follows_it_to_another() {
        let (mut app, _scratch) = App::scratch("find-tabs");
        type_text(&mut app, "needle here");
        app.new_local_tab();
        type_text(&mut app, "needle there and needle again");
        app.key(&named(Key::Home));
        app.key(&shortcut('f'));
        type_text(&mut app, "needle");
        assert_eq!(found(&app).matches().len(), 2);
        app.select_tab(0);
        assert_eq!(
            found(&app).matches().len(),
            1,
            "whichever tab is in front is the one being searched"
        );
    }

    #[test]
    fn the_matches_follow_the_text_as_it_is_edited() {
        let (mut app, _scratch) = searching("find-editing", "red red red", "red");
        assert_eq!(found(&app).matches().len(), 3);
        app.key(&named(Key::Tab));
        app.key(&named(Key::End));
        type_text(&mut app, " red");
        assert_eq!(
            found(&app).matches().len(),
            4,
            "what was typed is searched too"
        );
        for _ in 0..4 {
            app.key(&named(Key::Backspace));
        }
        assert_eq!(
            found(&app).matches().len(),
            3,
            "and what was taken away is not"
        );
    }

    #[test]
    fn matching_case_is_something_the_search_is_asked_for() {
        let (mut app, _scratch) = searching("find-case", "Cat cat CAT", "cat");
        assert_eq!(found(&app).matches().len(), 3);
        app.toggle_find(Toggle::MatchCase);
        assert_eq!(found(&app).matches().len(), 1);
        assert_eq!(selected(&app), Some("cat"));
        app.toggle_find(Toggle::MatchCase);
        assert_eq!(found(&app).matches().len(), 3);
    }

    #[test]
    fn ctrl_f_starts_out_looking_for_whatever_is_selected() {
        let (mut app, _scratch) = App::scratch("find-seed");
        type_text(&mut app, "gamma alpha gamma");
        app.active_tab_mut()
            .expect("a tab")
            .document
            .select_range(0..5);
        app.key(&shortcut('f'));
        assert_eq!(found(&app).query(), "gamma");
        assert_eq!(found(&app).matches().len(), 2);
        assert_eq!(
            found(&app).current(),
            Some(0..5),
            "and starts where the selection already was"
        );

        app.key(&shortcut('f'));
        type_text(&mut app, "alpha");
        assert_eq!(found(&app).query(), "alpha");
    }

    #[test]
    fn a_match_far_down_the_file_is_scrolled_to() {
        let mut text = "filler\n".repeat(200);
        text.push_str("the needle\n");
        let (mut app, _scratch, _path) = opened_app("find-scrolling", "long.txt", text.as_bytes());
        app.set_viewport(10, 40);
        assert_eq!(app.scroll_row.offset(), 0);

        app.key(&shortcut('f'));
        type_text(&mut app, "needle");
        assert_eq!(selected(&app), Some("needle"));
        assert_eq!(
            app.scroll_row.offset(),
            191,
            "the window scrolled down until the match was on it"
        );
    }

    #[test]
    fn a_window_shortcut_still_reaches_the_window_from_the_search_box() {
        let (mut app, _scratch) = searching("find-shortcuts", "text", "t");
        app.key(&shortcut('t'));
        assert_eq!(
            app.tabs.len(),
            2,
            "Ctrl+T made a tab rather than typing one"
        );
        app.key(&shortcut('n'));
        assert_eq!(app.effects.last(), Some(&Effect::OpenWindow));
        assert!(app.typing_in_find(), "and the box still has the typing");
    }

    #[test]
    fn the_clipboard_keys_in_the_search_box_reach_the_box_and_not_the_text() {
        let (mut app, _scratch) = searching("find-clipboard", "hello world", "world");
        app.effects.clear();
        app.key(&shortcut('a'));
        app.key(&shortcut('c'));
        assert_eq!(
            app.effects.last(),
            Some(&Effect::OfferClipboard("world".to_owned()))
        );
        app.key(&shortcut('v'));
        assert_eq!(
            app.effects.last(),
            Some(&Effect::RequestPaste(app.paste_destination().unwrap()))
        );
        app.paste_for_test("hello");
        assert_eq!(found(&app).query(), "hello", "the paste landed in the box");
        assert_eq!(
            app.active_tab().expect("a tab").document.text(),
            "hello world",
            "and the text was left exactly as it was"
        );
    }

    #[test]
    fn a_name_for_a_file_is_one_a_filesystem_will_take() {
        assert_eq!(sanitized_file_name("Shopping list"), "Shopping list");
        assert_eq!(sanitized_file_name("a/b:c"), "a-b-c");
        assert_eq!(sanitized_file_name("  ..  "), "notepad");
    }

    fn poll(app: &mut App, clock: &mut Instant) {
        app.manual_probes = true;
        *clock += Duration::from_secs(2);
        app.tick(*clock);
    }

    fn text(app: &App) -> &str {
        app.active_tab().expect("a tab").document.text()
    }

    #[test]
    fn closing_another_tab_leaves_the_tab_in_front_where_it_was_scrolled() {
        let (mut app, scratch) = App::scratch("close-keeps-scroll");
        let path = scratch.path("long.txt");
        seeddesk_atomic_file::write(&path, "line\n".repeat(400)).expect("a long file");
        app.new_local_tab();
        app.open_path(&path);
        app.finish_open_for_test();
        let _ = measured(&mut app);
        app.set_viewport(20, 80);
        app.scroll_row = ScrollView::at(250);
        app.clamp_scroll();
        assert_eq!(app.scroll_row.offset(), 250);

        app.close_tab(0);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(
            app.scroll_row.offset(),
            250,
            "the scrollbar did not jump back to the top"
        );
        assert!(app
            .active_tab()
            .is_some_and(|tab| tab.record.title() == "long.txt"));
    }

    #[test]
    fn alt_click_adds_a_caret_and_a_plain_click_goes_back_to_one() {
        let (mut app, _scratch) = App::scratch("alt-click");
        type_text(&mut app, "alpha\nbeta\ngamma");
        let layout = measured(&mut app);
        let at = |row: i32, column: i32| {
            (
                f64::from(layout.text.x + column * layout.advance) + 1.0,
                f64::from(layout.text.y + row * layout.line_height) + 2.0,
            )
        };
        let click = |app: &mut App, (x, y): (f64, f64), time: u32, alt: bool| {
            app.pointer_moved(&layout, x, y);
            app.pointer_pressed_with(&layout, time, false, alt);
            app.pointer_released(&layout);
        };
        click(&mut app, at(0, 0), 1_000, false);
        click(&mut app, at(1, 0), 3_000, true);
        click(&mut app, at(2, 0), 5_000, true);
        assert_eq!(app.active_tab().expect("a tab").document.cursor_count(), 3);
        type_text(&mut app, "- ");
        assert_eq!(text(&app), "- alpha\n- beta\n- gamma");

        click(&mut app, at(1, 4), 7_000, false);
        assert_eq!(
            app.active_tab().expect("a tab").document.cursor_count(),
            1,
            "a click without Alt is one caret again"
        );
    }

    #[test]
    fn an_alt_drag_puts_a_caret_on_every_row_it_crosses_upwards_too() {
        let (mut app, _scratch) = App::scratch("alt-drag");
        type_text(&mut app, "aaaa\nbbbb\ncccc\ndddd\neeee");
        let layout = measured(&mut app);
        let point = |row: i32, column: i32| {
            (
                f64::from(layout.text.x + column * layout.advance) + 1.0,
                f64::from(layout.text.y + row * layout.line_height) + 2.0,
            )
        };
        let (x, y) = point(0, 0);
        app.pointer_moved(&layout, x, y);
        app.pointer_pressed_with(&layout, 500, false, false);
        app.pointer_released(&layout);
        let (x, y) = point(4, 2);
        app.pointer_moved(&layout, x, y);
        app.pointer_pressed_with(&layout, 1_000, false, true);
        let (x, y) = point(1, 2);
        app.pointer_moved(&layout, x, y);
        app.pointer_released(&layout);
        let document = &app.active_tab().expect("a tab").document;
        assert_eq!(
            document.cursor_count(),
            5,
            "rows 1 to 4 each have one, beside the one at the start"
        );
        app.key(&typed("|"));
        assert_eq!(text(&app), "|aaaa\nbb|bb\ncc|cc\ndd|dd\nee|ee");
    }

    #[test]
    fn escape_goes_back_to_one_caret() {
        let (mut app, _scratch) = App::scratch("escape-carets");
        type_text(&mut app, "one\ntwo");
        app.active_tab_mut()
            .expect("a tab")
            .document
            .toggle_caret(0);
        assert_eq!(app.active_tab().expect("a tab").document.cursor_count(), 2);
        app.key(&named(Key::Escape));
        assert_eq!(app.active_tab().expect("a tab").document.cursor_count(), 1);
    }

    #[test]
    fn copying_at_several_carets_pastes_back_one_line_to_each() {
        let (mut app, _scratch) = App::scratch("multi-copy");
        type_text(&mut app, "ab\ncd");
        {
            let document = &mut app.active_tab_mut().expect("a tab").document;
            document.select_range(0..1);
            let mut cursors = document.cursors();
            cursors.push(crate::document::Cursor::selecting(3, 4));
            document.set_cursors(cursors);
        }
        app.key(&shortcut('x'));
        let Some(Effect::CutClipboard { text: offered, cut }) = app.effects.pop() else {
            panic!("cut offer");
        };
        assert_eq!(offered, "a\nc");
        assert_eq!(text(&app), "ab\ncd", "offering is not deletion");
        app.clipboard_answered(true, Some(cut));
        assert_eq!(text(&app), "b\nd");
        app.paste_for_test("a\nc");
        assert_eq!(text(&app), "ab\ncd", "each line went back to its own caret");
    }

    #[test]
    fn delayed_paste_checks_destination_visibility_at_delivery() {
        let (mut app, _scratch) = App::scratch("late-paste");
        type_text(&mut app, "A");
        let destination = app.paste_destination().unwrap();
        app.new_local_tab();
        type_text(&mut app, "B");
        app.pasted(&destination, "late");
        assert_eq!(text(&app), "B");
        app.select_tab(0);
        app.pasted(&destination, "late");
        assert_eq!(text(&app), "Alate");
        app.rename_panel();
        app.pasted(&destination, "wrong name");
        let Some(Modal::Name(prompt)) = &app.modal else {
            panic!("name");
        };
        assert!(!prompt.field.text().contains("wrong"));
        let old_name = app.paste_destination().unwrap();
        app.modal = None;
        app.rename_panel();
        app.pasted(&old_name, "old");
        let Some(Modal::Name(prompt)) = &app.modal else {
            panic!("reopened name prompt");
        };
        assert!(!prompt.field.text().contains("old"));
        app.modal = None;
        app.open_find();
        let find = app.paste_destination().unwrap();
        app.pasted(&destination, "wrong query");
        assert!(!app.find.query().contains("wrong"));
        app.close_find();
        app.open_find();
        app.pasted(&find, "old query");
        assert!(!app.find.query().contains("old"));
        app.close_find();
        type_text(&mut app, "new");
        app.active_tab_mut().unwrap().document.place_caret(0, false);
        app.pasted(&destination, "x\r\ny\rz");
        assert_eq!(text(&app), "x\ny\rzAlatenew");
        app.close_tab_now(0);
        let before = text(&app).to_owned();
        app.pasted(&destination, "closed");
        assert_eq!(text(&app), before);
    }

    #[test]
    fn a_save_as_question_hides_a_document_paste_until_it_ends() {
        let (_asked, _explorer) = file_explorer();
        let (mut app, _scratch) = App::scratch("paste-save-as-question");
        type_text(&mut app, "A");
        let destination = app.paste_destination().unwrap();
        app.run_command(Command::SaveAs);
        assert!(app.choosing());
        app.pasted(&destination, "hidden");
        assert_eq!(text(&app), "A");
        answer_explorer(&mut app, Answer::Cancelled);
        assert!(!app.choosing());
        app.pasted(&destination, "visible");
        assert_eq!(text(&app), "Avisible");
    }

    #[test]
    fn delayed_multicaret_paste_uses_the_current_carets() {
        use crate::document::Cursor;
        let (mut app, _scratch) = App::scratch("paste-current-carets");
        type_text(&mut app, "ab\ncd");
        let destination = app.paste_destination().unwrap();
        app.active_tab_mut()
            .unwrap()
            .document
            .set_cursors(vec![Cursor::at(1), Cursor::at(4)]);
        app.pasted(&destination, "one\r\ntwo");
        assert_eq!(text(&app), "aoneb\nctwod");
    }

    #[test]
    fn refused_and_stale_cuts_never_change_a_document() {
        let (mut app, _scratch) = App::scratch("cut-refusal");
        type_text(&mut app, "keep this");
        app.run_command(Command::SelectAll);
        app.run_command(Command::Cut);
        let Some(Effect::CutClipboard { cut, .. }) = app.effects.pop() else {
            panic!("cut");
        };
        let document = &app.active_tab().unwrap().document;
        let before = (
            document.text().to_owned(),
            document.selections(),
            document.revision(),
            document.can_undo(),
        );
        app.clipboard_answered(false, Some(cut.clone()));
        let document = &app.active_tab().unwrap().document;
        assert_eq!(document.text(), before.0);
        assert_eq!(document.selections(), before.1);
        assert_eq!(document.revision(), before.2);
        assert_eq!(document.can_undo(), before.3);
        assert!(app.status_words().text.contains("was not cut"));
        type_text(&mut app, "new edit");
        app.clipboard_answered(true, Some(cut));
        assert_eq!(text(&app), "new edit");
        app.run_command(Command::SelectAll);
        app.run_command(Command::Cut);
        let Some(Effect::CutClipboard { cut, .. }) = app.effects.pop() else {
            panic!("cut");
        };
        app.new_local_tab();
        app.clipboard_answered(true, Some(cut.clone()));
        assert_eq!(app.tabs[0].document.text(), "new edit");
        app.close_tab_now(0);
        app.clipboard_answered(true, Some(cut));
        assert_eq!(text(&app), "");
    }

    #[test]
    fn accepted_cut_deletes_once_and_undo_restores_it() {
        let (mut app, _scratch) = App::scratch("cut-accepted");
        type_text(&mut app, "keep this");
        app.run_command(Command::SelectAll);
        app.run_command(Command::Cut);
        let Some(Effect::CutClipboard { cut, .. }) = app.effects.pop() else {
            panic!("cut");
        };
        app.clipboard_answered(true, Some(cut.clone()));
        assert_eq!(text(&app), "");
        let revision = app.active_tab().unwrap().document.revision();
        app.clipboard_answered(true, Some(cut));
        assert_eq!(app.active_tab().unwrap().document.revision(), revision);
        app.run_command(Command::Undo);
        assert_eq!(text(&app), "keep this");
    }

    fn changed_on_disk(name: &str) -> (App, super::ScratchStore, std::path::PathBuf, Instant) {
        let (mut app, scratch) = App::scratch(name);
        app.disk_watch = None;
        let path = open_file(&mut app, &scratch, "compared.txt", "one\ntwo\nthree\n");
        type_text(&mut app, "mine ");
        let mut clock = Instant::now();
        seeddesk_atomic_file::write(&path, "one\n2\nthree\nfour\n").expect("the file changed");
        poll(&mut app, &mut clock);
        assert!(app.active_tab().expect("a tab").disk_change.is_some());
        (app, scratch, path, clock)
    }

    #[test]
    fn a_changed_file_can_be_shown_beside_your_own_text() {
        let (mut app, _scratch, _path, _clock) = changed_on_disk("compare-show");
        let layout = measured(&mut app);
        let band = layout.notice.expect("the band is up");
        let labels: Vec<&str> = band.buttons.iter().map(|button| button.label).collect();
        assert_eq!(labels, vec!["Show differences", "Reload", "Keep mine"]);

        app.show_differences();
        app.finish_comparison_for_test();
        let tab = app.active_tab().expect("a tab");
        let comparison = tab.comparison.as_ref().expect("a comparison");
        assert_eq!(comparison.left.text(), "mine one\ntwo\nthree\n");
        assert_eq!(
            tab.document.text(),
            "one\n2\nthree\nfour\n",
            "the right side is the file"
        );
        assert!(tab.disk_change.is_none());
        assert_eq!(crate::diff::tally(comparison.rows()), (2, 3));

        let layout = measured(&mut app);
        assert!(layout.comparison.is_some(), "two sides are measured");
        let labels: Vec<&str> = layout
            .notice
            .expect("the band answers the comparison")
            .buttons
            .iter()
            .map(|button| button.label)
            .collect();
        assert_eq!(labels, vec!["Accept", "Decline"]);
    }

    #[test]
    fn the_right_side_is_edited_and_saved_and_the_marks_follow_it() {
        let (mut app, _scratch, path, mut clock) = changed_on_disk("compare-edit");
        app.show_differences();
        app.finish_comparison_for_test();
        let before = crate::diff::tally(
            app.active_tab()
                .and_then(|tab| tab.comparison.as_ref())
                .expect("a comparison")
                .rows(),
        );
        app.key(&shortcut('a'));
        type_text(&mut app, "mine one\ntwo\nthree\n");
        let _ = measured(&mut app);
        let after = crate::diff::tally(
            app.active_tab()
                .and_then(|tab| tab.comparison.as_ref())
                .expect("a comparison")
                .rows(),
        );
        assert_ne!(before, after);
        assert_eq!(after, (0, 0), "the right side now says what the left does");

        app.key(&shortcut('s'));
        app.finish_saves_for_test();
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file"),
            "mine one\ntwo\nthree\n",
            "saving writes the right side"
        );
        poll(&mut app, &mut clock);
        assert!(
            app.active_tab().expect("a tab").disk_change.is_none(),
            "our own save is not a change on disk"
        );
        assert!(app.active_tab().expect("a tab").comparison.is_some());
    }

    #[test]
    fn accepting_takes_the_file_and_declining_takes_yours_back() {
        let (mut app, _scratch, _path, _clock) = changed_on_disk("compare-accept");
        app.show_differences();
        app.finish_comparison_for_test();
        app.accept_disk();
        let tab = app.active_tab().expect("a tab");
        assert!(tab.comparison.is_none());
        assert_eq!(tab.document.text(), "one\n2\nthree\nfour\n");
        assert!(!tab.document.is_modified());

        let (mut app, _scratch, _path, mut clock) = changed_on_disk("compare-decline");
        app.show_differences();
        app.finish_comparison_for_test();
        app.decline_disk();
        let tab = app.active_tab().expect("a tab");
        assert!(tab.comparison.is_none());
        assert_eq!(tab.document.text(), "mine one\ntwo\nthree\n");
        assert!(tab.document.is_modified(), "yours is not what is on disk");
        assert!(tab.document.can_undo(), "and it came back with its history");
        poll(&mut app, &mut clock);
        assert!(
            app.active_tab().expect("a tab").disk_change.is_none(),
            "the change that was declined is not announced again"
        );
    }

    #[test]
    fn a_file_that_changes_again_while_compared_offers_four_answers() {
        let (mut app, _scratch, path, mut clock) = changed_on_disk("compare-again");
        app.show_differences();
        app.finish_comparison_for_test();
        app.key(&shortcut('a'));
        type_text(&mut app, "right side edits");
        seeddesk_atomic_file::write(&path, "the newest\n").expect("the file changed again");
        poll(&mut app, &mut clock);
        let layout = measured(&mut app);
        let labels: Vec<&str> = layout
            .notice
            .expect("the band asks")
            .buttons
            .iter()
            .map(|button| button.label)
            .collect();
        assert_eq!(
            labels,
            vec![
                "Reload",
                "Keep this view",
                "Compare with left side",
                "Compare with right side"
            ]
        );

        app.compare_with_right();
        app.finish_comparison_for_test();
        let tab = app.active_tab().expect("a tab");
        let comparison = tab.comparison.as_ref().expect("still comparing");
        assert_eq!(
            comparison.left.text(),
            "right side edits",
            "the right side moved left"
        );
        assert_eq!(tab.document.text(), "the newest\n");

        seeddesk_atomic_file::write(&path, "newer still, again\n").expect("and again");
        poll(&mut app, &mut clock);
        app.compare_with_left();
        app.finish_comparison_for_test();
        let tab = app.active_tab().expect("a tab");
        let comparison = tab.comparison.as_ref().expect("still comparing");
        assert_eq!(
            comparison.left.text(),
            "right side edits",
            "the left side stayed"
        );
        assert_eq!(tab.document.text(), "newer still, again\n");

        seeddesk_atomic_file::write(&path, "short\n").expect("once more");
        poll(&mut app, &mut clock);
        app.keep_comparing();
        assert!(app.active_tab().expect("a tab").disk_change.is_none());
        poll(&mut app, &mut clock);
        assert!(
            app.active_tab().expect("a tab").disk_change.is_none(),
            "keeping the view stops the question"
        );

        seeddesk_atomic_file::write(&path, "reloaded text\n").expect("and a last time");
        poll(&mut app, &mut clock);
        app.reload_active();
        app.finish_comparison_for_test();
        let tab = app.active_tab().expect("a tab");
        assert!(tab.comparison.is_none(), "reloading ends the comparison");
        assert_eq!(tab.document.text(), "reloaded text\n");
    }

    #[test]
    fn a_window_closed_while_comparing_comes_back_with_your_version_and_asks_again() {
        let (mut app, scratch, path, _clock) = changed_on_disk("compare-restart");
        app.show_differences();
        app.finish_comparison_for_test();
        app.finish();
        let mut again = open_app(&scratch.root);
        let index = again
            .tabs
            .iter()
            .position(|tab| tab.record.title() == "compared.txt")
            .expect("the tab came back");
        again.select_tab(index);
        let tab = again.active_tab().expect("a tab");
        let comparison = tab.comparison.as_ref().expect("both versions came back");
        assert_eq!(comparison.left.text(), "mine one\ntwo\nthree\n");
        assert_eq!(text(&again), "one\n2\nthree\nfour\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text(&again));
        let layout = measured(&mut again);
        let labels: Vec<_> = layout
            .notice
            .expect("the restored comparison still asks for a decision")
            .buttons
            .iter()
            .map(|button| button.label)
            .collect();
        assert_eq!(labels, vec!["Accept", "Decline"]);
        seeddesk_atomic_file::write(&path, "a newer version on disk\n").unwrap();
        let mut clock = Instant::now();
        poll(&mut again, &mut clock);
        assert!(
            again.active_tab().expect("a tab").disk_change.is_some(),
            "another disk change is asked about without replacing either recovered version"
        );
        let tab = again.active_tab().expect("a tab");
        assert_eq!(
            tab.comparison.as_ref().unwrap().left.text(),
            "mine one\ntwo\nthree\n"
        );
        assert_eq!(tab.document.text(), "one\n2\nthree\nfour\n");
    }

    #[test]
    fn a_markdown_file_is_offered_its_rendering_and_is_read_only_while_rendered() {
        let (mut app, scratch) = App::scratch("markdown");
        open_file(&mut app, &scratch, "plain.txt", "text");
        assert!(!app.toolbar_commands().contains(&Command::RenderMarkdown));

        open_file(
            &mut app,
            &scratch,
            "README.md",
            "# Title\n\nSome **bold** text.\n",
        );
        assert!(app.toolbar_commands().contains(&Command::RenderMarkdown));
        let layout = measured(&mut app);
        assert!(layout.page.is_none());

        app.run_command(Command::RenderMarkdown);
        let layout = measured(&mut app);
        assert!(
            layout.page.is_some(),
            "the page is drawn instead of the text"
        );
        assert!(app
            .active_tab()
            .expect("a tab")
            .page()
            .is_some_and(|page| page.height > 0));
        app.key(&typed("x"));
        assert_eq!(
            text(&app),
            "# Title\n\nSome **bold** text.\n",
            "typing edits nothing"
        );
        app.key(&shortcut('v'));
        assert!(app.effects.is_empty(), "nor does pasting ask for anything");

        app.run_command(Command::RenderMarkdown);
        app.key(&typed("x"));
        assert!(
            text(&app).starts_with('x'),
            "with it off the text is typed into"
        );
    }

    fn long_markdown(app: &mut App, scratch: &ScratchStore) -> (String, view::Layout) {
        let mut text = String::new();
        for part in 0..40 {
            text.push_str(&format!("## Part{part}\n\n"));
            text.push_str(&"Words to read. ".repeat(12));
            text.push_str("\n\n```\ncode\n```\n\n");
        }
        open_file(app, scratch, "LONG.md", &text);
        let layout = measured(app);
        app.set_viewport(layout.visible_rows(), layout.visible_columns());
        app.set_page_viewport(layout.text.height, layout.line_height);
        (text, layout)
    }

    #[test]
    fn rendering_keeps_the_line_at_the_top_of_the_window_at_the_top() {
        let (mut app, scratch) = App::scratch("markdown-place");
        let (text, _) = long_markdown(&mut app, &scratch);
        let line_of = |heading: &str| {
            text.lines()
                .position(|line| line == heading)
                .expect("a heading")
        };
        let heading = line_of("## Part20");
        let tab = app.active_tab().expect("a tab");
        app.scroll_row = ScrollView::at(tab.row_of(tab.document.line_start(heading)));
        app.run_command(Command::RenderMarkdown);
        measured(&mut app);
        let tab = app.active_tab().expect("a tab");
        let page = tab.page().expect("measured");
        let drawn = page
            .pieces
            .iter()
            .find(|piece| piece.text == "Part20")
            .expect("the heading is drawn");
        let top = tab.markdown_scroll.pixels();
        assert!(
            drawn.baseline > top && drawn.baseline - top <= drawn.size * 2,
            "the heading that was at the top is at the top of the page"
        );

        let further = page.y_of_line(line_of("## Part31") as f64);
        app.tabs[app.active].markdown_scroll = super::scrolled_to(further);
        app.run_command(Command::RenderMarkdown);
        let tab = app.active_tab().expect("a tab");
        assert!(!tab.rendering());
        assert_eq!(tab.row(app.scroll_row.offset()).line, line_of("## Part31"));
        assert_eq!(
            tab.document.position_of(tab.document.caret()).line,
            line_of("## Part31"),
            "the caret, which was off the window, came along"
        );
    }

    #[test]
    fn a_rendered_page_is_searched_for_its_words_and_stays_rendered() {
        let (mut app, scratch) = App::scratch("markdown-find");
        let (_, _) = long_markdown(&mut app, &scratch);
        app.run_command(Command::RenderMarkdown);
        measured(&mut app);
        app.key(&shortcut('f'));
        for character in "part3".chars() {
            app.key(&typed(&character.to_string()));
        }
        measured(&mut app);
        let tab = app.active_tab().expect("a tab");
        assert!(tab.rendering(), "searching leaves the page rendered");
        let find = found(&app);
        assert!(app.find_on_page, "and searches the page");
        assert_eq!(find.matches().len(), 11);
        let page = tab.page().expect("measured");
        let first = find.current().expect("a match is shown");
        assert_eq!(&page.text[first.clone()].to_lowercase(), "part3");

        app.key(&named(Key::Enter));
        measured(&mut app);
        let tab = app.active_tab().expect("a tab");
        let find = found(&app);
        let second = find.current().expect("a match is shown");
        assert!(second.start > first.start);
        let (top, bottom) = tab
            .page()
            .and_then(|page| page.span_of(&second))
            .expect("drawn");
        let margin = view::PAGE_MARGIN;
        let shown = tab.markdown_scroll.pixels() - margin;
        assert!(
            top >= shown && bottom <= shown + app.page_view,
            "the match it moved to is on the window"
        );

        app.key(&shortcut('f'));
        app.key(&typed("#"));
        measured(&mut app);
        assert!(found(&app).nothing_found());

        app.run_command(Command::RenderMarkdown);
        let find = found(&app);
        assert!(!app.find_on_page);
        assert_eq!(find.matches().len(), 80, "every ## of every part");
    }

    #[test]
    fn a_tab_rested_on_says_where_its_file_is() {
        let (mut app, _scratch, _path) = opened_app("tab-tip", "notes.txt", "text");
        let layout = measured(&mut app);
        let slot = *layout.tabs.slot(app.active).expect("the tab is drawn");
        let (x, y) = (
            f64::from(slot.area.x + slot.area.width / 4),
            f64::from(slot.area.y + slot.area.height / 2),
        );
        let start = Instant::now();
        let delay = seeddesk_app_widgets::tooltip::DELAY;
        app.pointer_moved_at(&layout, x, y, start);
        assert!(!app.update_tab_tip(start), "not at once");
        assert!(!app.update_tab_tip(start + delay - Duration::from_millis(1)));
        assert!(app.update_tab_tip(start + delay));
        assert_eq!(
            app.tab_tip_wait(start + delay),
            None,
            "a tooltip showing is nothing more to wait for"
        );
        let shown = app.tab_tip_text().expect("a tooltip");
        assert!(std::path::Path::new(&shown).is_absolute());
        assert!(shown.ends_with("notes.txt"));
        let layout = measured(&mut app);
        let tip = layout.tab_tip.expect("the tooltip is laid out").area;
        assert!(tip.y >= slot.area.bottom(), "under the tab");
        assert!(tip.right() <= layout.window.right());

        app.key(&named(Key::Left));
        assert_eq!(app.tab_tip(), None, "a key puts it away");
        assert!(!app.update_tab_tip(start + Duration::from_secs(5)));
    }

    #[test]
    fn a_tab_of_text_read_from_a_followed_link_says_which_file_it_came_from() {
        use crate::app::snapshot::{Item, Text};
        let mut app = App::start(crate::store::Store::unkept()).unwrap();
        app.open_item(Item::Text(Text {
            name: "OFFICIAL_UPDATES.md".into(),
            subtitle: "/work/docs/OFFICIAL_UPDATES.md".into(),
            text: "# Updates\n".into(),
            line: Some(1),
        }))
        .unwrap();
        let layout = measured(&mut app);
        let slot = *layout.tabs.slot(app.active).expect("the tab is drawn");
        let (x, y) = (
            f64::from(slot.area.x + slot.area.width / 4),
            f64::from(slot.area.y + slot.area.height / 2),
        );
        let start = Instant::now();
        app.pointer_moved_at(&layout, x, y, start);
        assert!(app.update_tab_tip(start + seeddesk_app_widgets::tooltip::DELAY));
        assert_eq!(
            app.tab_tip_text().as_deref(),
            Some("/work/docs/OFFICIAL_UPDATES.md"),
            "the tooltip names the file the text was read from"
        );
        assert_eq!(
            app.active_tab().expect("a tab").subtitle(),
            "/work/docs/OFFICIAL_UPDATES.md",
            "and so does the status line"
        );
    }

    #[test]
    fn a_tab_tooltip_is_painted_over_the_shared_toolbar() {
        use seeddesk_app_drawing::canvas::Canvas;
        use seeddesk_app_widgets::tooltip;

        for (width, height) in [(960, 680), (420, 300)] {
            for scale in [1, 2] {
                let (app, _scratch, path) = opened_app(
                    "tab-tip-toolbar",
                    "a-note-file-with-a-long-name-that-wraps-the-whole-path-in-its-tooltip.txt",
                    "text",
                );
                let mut window = open_window_sized(app, width, height);
                window.set_scale(scale);
                let before = window.frame();
                window.with(|notepad, desk| {
                    let front = notepad.app.active;
                    notepad.app.tab_rest.pointer_over(Some(front), desk.now());
                });
                window.advance(tooltip::DELAY);
                let picture = window.frame();
                let notepad = window.app();
                let tip = notepad
                    .layout
                    .tab_tip
                    .clone()
                    .expect("the tooltip is shown");
                assert!(
                    tip.lines.len() > 1,
                    "the whole path wraps onto several lines"
                );
                assert_eq!(tip.lines.concat(), path.display().to_string());
                assert!(tip.area.y * scale < notepad.layout.toolbar.bottom());
                assert!(tip.area.bottom() <= height && tip.area.right() <= width);

                let mut expected = before.pixels;
                tip.paint(
                    &mut Canvas::new(&mut expected, picture.width, picture.height, scale),
                    &notepad.fonts.text,
                );
                for y in tip.area.y * scale..tip.area.bottom() * scale {
                    let start = ((y * picture.width + tip.area.x * scale) * 4) as usize;
                    let end = start + (tip.area.width * scale * 4) as usize;
                    assert_eq!(
                        &picture.pixels[start..end],
                        &expected[start..end],
                        "the tooltip's row {y} is fully visible at scale {scale} in {width}x{height}"
                    );
                }
                let answer = window
                    .inspect(f64::from(tip.area.x + 2), f64::from(tip.area.y + 2))
                    .expect("Point at sees the tooltip above the toolbar");
                let label = seeddesk_app_drawing::widget::label_of(&path.display().to_string());
                assert!(
                    answer["nodes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|node| node["role"] == "tooltip" && node["label"] == label),
                    "the tooltip is inspected at scale {scale} in {width}x{height}: {answer}"
                );
            }
        }
    }

    #[test]
    fn the_window_wakes_for_a_tab_tooltip_only_while_it_can_show() {
        let delay = seeddesk_app_widgets::tooltip::DELAY;
        let (mut app, _scratch) = App::scratch("tab-tip-wait");
        app.new_local_tab();
        let layout = measured(&mut app);
        let slot = *layout.tabs.slot(app.active).expect("the tab is drawn");
        app.pointer_moved(
            &layout,
            f64::from(slot.area.x + slot.area.width / 4),
            f64::from(slot.area.y + slot.area.height / 2),
        );
        let rested = Instant::now();
        let wait = app
            .tab_tip_wait(rested)
            .expect("the window wakes for the tooltip");
        assert!(wait <= delay, "no later than the rest it needs");
        let later = rested + delay * 2;
        assert_eq!(app.tab_tip_wait(later), Some(Duration::ZERO), "due now");

        app.run_command(Command::Rename);
        assert!(app.modal.is_some(), "the rename panel is open");
        assert!(!app.update_tab_tip(later));
        assert_eq!(app.tab_tip_wait(later), None);
    }

    #[test]
    fn words_on_a_rendered_page_are_selected_with_the_pointer_and_copied() {
        let (mut app, scratch) = App::scratch("markdown-select");
        long_markdown(&mut app, &scratch);
        app.run_command(Command::RenderMarkdown);
        let layout = measured(&mut app);
        let area = layout.page.expect("the page is drawn");
        let margin = view::PAGE_MARGIN;
        let tab = app.active_tab().expect("a tab");
        let page = tab.page().expect("measured");
        let scroll = tab.markdown_scroll.pixels();
        let point = |text: &str, right: bool| {
            let piece = page
                .pieces
                .iter()
                .find(|piece| piece.text == text)
                .expect("drawn");
            let x = area.x + margin + piece.x + if right { piece.width } else { 0 };
            let y = area.y + margin + piece.baseline - scroll - 2;
            (f64::from(x), f64::from(y))
        };
        let (from, to, word) = (
            point("Part0", false),
            point("to", true),
            point("read.", false),
        );

        app.pointer_moved(&layout, from.0, from.1);
        app.pointer_pressed(&layout, 1_000, false);
        app.pointer_moved(&layout, to.0, to.1);
        app.pointer_released(&layout);
        app.key(&shortcut('c'));
        assert_eq!(
            app.effects.last(),
            Some(&Effect::OfferClipboard("Part0\nWords to".to_owned())),
            "the words copy as they read, without the marks they were typed with"
        );

        app.pointer_moved(&layout, word.0 + 1.0, word.1);
        app.pointer_pressed(&layout, 5_000, false);
        app.pointer_released(&layout);
        app.pointer_pressed(&layout, 5_100, false);
        app.pointer_released(&layout);
        app.key(&shortcut('c'));
        assert_eq!(
            app.effects.last(),
            Some(&Effect::OfferClipboard("read".to_owned()))
        );

        app.key(&shortcut('a'));
        app.key(&shortcut('c'));
        let whole = app
            .active_tab()
            .and_then(|tab| tab.page())
            .map(|page| page.text.clone())
            .expect("measured");
        assert_eq!(app.effects.last(), Some(&Effect::OfferClipboard(whole)));
        assert!(
            app.active_tab().expect("a tab").rendering(),
            "and the page stayed rendered throughout"
        );
    }

    fn opened(app: &mut App) -> Vec<String> {
        app.effects
            .drain(..)
            .filter_map(|effect| match effect {
                Effect::OpenLink(address) => Some(address),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_ctrl_click_on_a_web_address_in_the_text_opens_it() {
        let (mut app, _scratch) = App::scratch("ctrl-click-text");
        type_text(&mut app, "see https://example.com/a now\nplain");
        let caret = app.active_tab().expect("a tab").document.caret();
        let layout = measured(&mut app);
        let at = |row: i32, column: i32| {
            (
                f64::from(layout.text.x + column * layout.advance) + 1.0,
                f64::from(layout.text.y + row * layout.line_height) + 2.0,
            )
        };
        let ctrl_click = |app: &mut App, from: (f64, f64), to: (f64, f64), time: u32| {
            app.pointer_moved(&layout, from.0, from.1);
            let taken = app.press_link(&layout);
            if !taken {
                app.pointer_pressed_with(&layout, time, false, false);
            }
            app.pointer_moved(&layout, to.0, to.1);
            app.pointer_released(&layout);
            taken
        };

        app.pointer_moved(&layout, at(0, 8).0, at(0, 8).1);
        app.refresh_link(&layout);
        assert_eq!(app.link, None);
        app.set_control_held(true);
        assert!(app.refresh_link(&layout));
        assert_eq!(
            app.link,
            Some(Link {
                address: "https://example.com/a".to_owned(),
                written: Some(4..25),
                label: None,
            })
        );

        assert!(ctrl_click(&mut app, at(0, 8), at(0, 20), 1_000));
        assert_eq!(opened(&mut app), ["https://example.com/a"]);
        assert_eq!(
            app.active_tab().expect("a tab").document.caret(),
            caret,
            "a click that opens a link leaves the caret where it was"
        );

        assert!(ctrl_click(&mut app, at(0, 8), at(1, 2), 3_000));
        assert!(opened(&mut app).is_empty());

        for place in [at(0, 1), at(0, 40), at(1, 2)] {
            assert!(!ctrl_click(&mut app, place, place, 5_000));
            assert!(opened(&mut app).is_empty());
        }

        app.set_control_held(false);
        app.pointer_moved(&layout, at(0, 8).0, at(0, 8).1);
        assert!(app.refresh_link(&layout));
        assert_eq!(app.link, None, "letting go of Ctrl takes the link away");
    }

    #[test]
    fn a_ctrl_click_on_a_rendered_page_opens_the_web_page_a_link_leads_to() {
        let (mut app, _scratch, _path) = opened_app(
            "ctrl-click-page",
            "LINKS.md",
            "Read [the site](https://e.org/a), the [notes](notes.md) or https://bare.example now.\n",
        );
        measured(&mut app);
        app.run_command(Command::RenderMarkdown);
        let layout = measured(&mut app);
        let area = layout.page.expect("the page is drawn");
        let margin = view::PAGE_MARGIN;
        let tab = app.active_tab().expect("a tab");
        let page = tab.page().expect("measured");
        let scroll = tab.markdown_scroll.pixels();
        let point = |text: &str| {
            let piece = page
                .pieces
                .iter()
                .find(|piece| piece.text == text)
                .expect("drawn");
            let x = area.x + margin + piece.x + piece.width / 2;
            let y = area.y + margin + piece.baseline - scroll - 2;
            (f64::from(x), f64::from(y))
        };
        let (site, notes, bare, read) = (
            point("site"),
            point("notes"),
            point("https://bare.example"),
            point("Read"),
        );
        let ctrl_click = |app: &mut App, (x, y): (f64, f64), time: u32| {
            app.pointer_moved(&layout, x, y);
            let taken = app.press_link(&layout);
            if !taken {
                app.pointer_pressed_with(&layout, time, false, false);
            }
            app.pointer_released(&layout);
            taken
        };

        app.set_control_held(true);
        app.pointer_moved(&layout, site.0, site.1);
        app.refresh_link(&layout);
        assert_eq!(
            app.link,
            Some(Link {
                address: "https://e.org/a".to_owned(),
                written: None,
                label: Some("the site".into()),
            }),
            "a rendered link is already drawn as one"
        );

        assert!(ctrl_click(&mut app, site, 1_000));
        assert_eq!(opened(&mut app), ["https://e.org/a"]);
        assert!(ctrl_click(&mut app, bare, 3_000));
        assert_eq!(opened(&mut app), ["https://bare.example"]);

        assert!(ctrl_click(&mut app, notes, 5_000));
        assert!(opened(&mut app).is_empty());
        app.pointer_moved(&layout, notes.0, notes.1);
        app.refresh_link(&layout);
        assert_eq!(app.link, None);

        assert!(!ctrl_click(&mut app, read, 7_000));
        assert!(opened(&mut app).is_empty());
        assert!(app.active_tab().expect("a tab").rendering());
    }
}

#[cfg(test)]
mod regular_file_regressions {
    use super::*;
    use crate::font::Fonts;
    use crate::test_support::{
        block_dir_with_file, click_rect, measured, open_app, open_file, opened_app,
        reopen_after_release, shortcut, typed, AppearanceGuard,
    };
    use crate::view;

    #[track_caller]
    fn complete_save(app: &mut App, path: &Path) {
        let answer = app.saves.complete(path).unwrap();
        app.remote_answer(answer);
    }

    #[track_caller]
    fn settle_active_save_as(app: &mut App, path: &Path, replace: Vec<PathBuf>) {
        let tab = app.active_tab().unwrap();
        let origin = (tab.record.id.clone(), tab.document.version().document);
        app.settle_origin(
            true,
            Some(origin),
            Answer::Files {
                files: vec![path.to_owned()],
                replace,
                filter: 0,
            },
        );
    }

    #[test]
    fn local_background_open_keeps_recovery_protection_and_reports_a_failed_copy() {
        for fails in [false, true] {
            let (mut app, scratch) = super::App::scratch(if fails {
                "local-open-copy-fails"
            } else {
                "local-open-copy-succeeds"
            });
            let path = scratch.path("opened.txt");
            seeddesk_atomic_file::write(&path, b"opened text").unwrap();
            if fails {
                app.store.content_failure = Some("store full".into());
            }
            app.open_path(&path);
            assert_eq!(app.tabs.len(), 1);
            app.finish_open_for_test();
            let tab = app.active_tab().unwrap();
            assert_eq!(tab.document.text(), "opened text");
            assert_eq!(tab.recorded, !fails);
            assert_eq!(tab.recovery_notice.is_some(), fails);
            assert_eq!(
                app.store.read_content(&tab.record.id).unwrap().as_deref(),
                (!fails).then_some("opened text")
            );
            if fails {
                assert!(app
                    .status_words()
                    .text
                    .contains("not protected against a crash"));
            }
            let restored = reopen_after_release(app, &scratch);
            assert_eq!(restored.tabs.len(), if fails { 1 } else { 2 });
        }
    }

    #[test]
    fn a_fifo_recovery_copy_is_unreadable_and_never_replaced() {
        let (app, scratch) = super::App::scratch("fifo-recovery-copy");
        let id = &app.tabs[0].record.id;
        let path = scratch.content_path(id);
        std::fs::remove_file(&path).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        assert!(app
            .store
            .read_content(id)
            .unwrap_err()
            .contains("regular file"));
        assert!(app.store.write_content(id, "replacement").is_err());
        use std::os::unix::fs::FileTypeExt;
        assert!(std::fs::metadata(path).unwrap().file_type().is_fifo());
    }

    #[test]
    fn a_text_file_past_the_old_byte_limit_opens_in_full() {
        let scratch = super::ScratchStore::new("large-text-open");
        let path = scratch.root.join("large.txt");
        let text = "x".repeat(8 * 1024 * 1024 + 1);
        seeddesk_atomic_file::write(&path, &text).unwrap();
        seeddesk_app_storage::memory::with_free(Some(64 << 20), || {
            assert_eq!(super::read_text_file(&path, unwrapped(20)).unwrap().0, text);
        });
    }

    #[test]
    fn a_fifo_or_device_is_refused_without_waiting_for_a_writer() {
        let scratch = super::ScratchStore::new("nonregular-open");
        let fifo = scratch.root.join("pipe");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        assert!(super::read_text_file(&fifo, unwrapped(20))
            .unwrap_err()
            .contains("regular file"));
        assert!(
            super::read_text_file(std::path::Path::new("/dev/zero"), unwrapped(20))
                .unwrap_err()
                .contains("regular file")
        );
    }

    fn sparse(path: &Path, length: u64) {
        seeddesk_atomic_file::write(path, b"").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(length)
            .unwrap();
    }

    fn unwrapped(rows: usize) -> super::Shown {
        super::Shown {
            rows,
            wrap_columns: None,
            comparing: None,
        }
    }

    fn read_under(
        name: &str,
        contents: &[u8],
        free: u64,
        shown: super::Shown,
    ) -> Result<String, String> {
        let scratch = super::ScratchStore::new(name);
        let path = scratch.root.join("file.txt");
        seeddesk_atomic_file::write(&path, contents).unwrap();
        seeddesk_app_storage::memory::with_free(Some(free), || {
            super::read_text_file(&path, shown)
                .map(|(text, _)| text.text)
                .map_err(|notice| notice.render())
        })
    }

    #[test]
    fn a_sparse_file_past_the_free_memory_is_refused_before_anything_is_allocated() {
        let scratch = super::ScratchStore::new("sparse-open");
        let path = scratch.root.join("sparse.txt");
        sparse(&path, 64 << 20);
        seeddesk_app_storage::memory::with_free(Some(16 << 20), || {
            let refused = super::read_text_file(&path, unwrapped(20)).unwrap_err();
            assert!(
                refused.contains("sparse.txt needs about") && refused.contains("to open"),
                "{refused}"
            );
            assert_eq!(seeddesk_app_storage::memory::largest_attempt(), 0);
        });
    }

    #[test]
    fn one_long_line_of_nul_bytes_is_refused_for_its_layout() {
        let refused =
            read_under("nul-line", &vec![0; 1 << 20], 16 << 20, unwrapped(20)).unwrap_err();
        assert!(refused.contains("of memory to open, but only"), "{refused}");
    }

    #[test]
    fn a_long_printable_line_opens_in_pieces_but_not_wrapped() {
        let line = vec![b'x'; 1 << 20];
        assert!(read_under("ascii-line", &line, 16 << 20, unwrapped(20)).is_ok());
        let wrapped = super::Shown {
            wrap_columns: Some(80),
            ..unwrapped(20)
        };
        let refused = read_under("ascii-line-wrapped", &line, 16 << 20, wrapped).unwrap_err();
        assert!(
            refused.contains("with word wrap on") && refused.contains("Turn off word wrap"),
            "{refused}"
        );
    }

    #[test]
    fn the_long_lines_one_window_holds_are_counted_together() {
        let text = vec![vec![0_u8; 64 * 1024]; 30].join(&b'\n');
        assert!(read_under("long-lines-20", &text, 64 << 20, unwrapped(20)).is_err());
        assert!(read_under("long-lines-1", &text, 64 << 20, unwrapped(1)).is_ok());
    }

    #[test]
    fn a_file_of_line_breaks_is_refused_for_its_line_index() {
        let refused =
            read_under("line-index", &vec![b'\n'; 1 << 20], 12 << 20, unwrapped(20)).unwrap_err();
        assert!(refused.contains("of memory to open"), "{refused}");
    }

    #[test]
    fn a_disk_look_past_the_free_memory_is_temporary_and_says_so() {
        let scratch = super::ScratchStore::new("sparse-probe");
        let path = scratch.root.join("sparse.txt");
        sparse(&path, 64 << 20);
        seeddesk_app_storage::memory::with_free(Some(16 << 20), || {
            match crate::disk::probe(&path, None, true, None) {
                crate::disk::Outcome::Unreadable {
                    reason, temporary, ..
                } => {
                    assert!(temporary);
                    assert!(reason.contains("sparse.txt needs about"), "{reason}");
                }
                other => panic!("{other:?}"),
            }
        });
    }

    #[test]
    fn showing_differences_past_the_free_memory_leaves_the_tab_as_it_was() {
        let text: String = (0..50_000).map(|line| format!("{line:08}\n")).collect();
        let (mut app, _scratch, path) = open_file_app("compare-memory", &text);
        seeddesk_atomic_file::write(&path, text.replacen("00000007", "changed!", 1)).unwrap();
        app.free_memory = Some(32 << 20);
        app.show_differences();
        app.finish_comparison_for_test();
        assert!(app.active_tab().unwrap().comparison.is_none());
        let status = app.status_words().text;
        assert!(
            status.contains("Comparing file.txt needs about"),
            "{status}"
        );
        app.free_memory = Some(128 << 20);
        app.show_differences();
        app.finish_comparison_for_test();
        assert!(app.active_tab().unwrap().comparison.is_some());
    }

    fn open_file_app(name: &str, text: &str) -> (App, super::ScratchStore, PathBuf) {
        crate::test_support::opened_app(name, "file.txt", text)
    }

    #[test]
    fn word_wrap_stays_off_when_the_largest_tab_does_not_fit() {
        let text: String = (0..40_000).map(|line| format!("{line:08}\n")).collect();
        let (mut app, scratch, _path) = open_file_app("wrap-memory", &text);
        app.free_memory = Some(10 << 20);
        app.toggle_wrap();
        assert!(!app.wrap);
        let status = app.status_words().text;
        assert!(
            status.starts_with("Word wrap stays off: wrapping file.txt"),
            "{status}"
        );
        crate::test_support::open_file(&mut app, &scratch, "small.txt", "small");
        assert_eq!(app.active_tab().unwrap().record.name(), "small.txt");
        app.toggle_wrap();
        assert!(!app.wrap);
        app.free_memory = Some(64 << 20);
        app.toggle_wrap();
        assert!(app.wrap);
    }

    #[test]
    fn render_leaves_a_page_past_the_free_memory_on_its_text() {
        let (mut app, _scratch, _path) =
            crate::test_support::opened_app("render-memory", "page.md", "a ".repeat(16 * 1024));
        app.free_memory = Some(4 << 20);
        app.toggle_markdown();
        assert!(!app.active_tab().unwrap().render_markdown);
        let status = app.status_words().text;
        assert!(status.starts_with("page.md is shown as text"), "{status}");
        app.free_memory = Some(64 << 20);
        app.toggle_markdown();
        assert!(app.active_tab().unwrap().render_markdown);
    }

    #[test]
    fn a_snapshots_counted_length_covers_its_json() {
        let (app, _scratch, _path) = open_file_app("snapshot-length", "text");
        let record = app.active_tab().unwrap().record.clone();
        let text = |text: &str| crate::store::RecoveryText {
            text: text.into(),
            ending: crate::store::StoredLineEnding::Lf,
            encoding: Default::default(),
            modified: true,
        };
        for (left, right) in [
            ("\0\u{1}\u{1f}", "quote \" and \\ backslash"),
            ("line\nbreaks\r\n\t\u{8}\u{c}", "é and ünïcödé"),
            ("\0".repeat(4096).as_str(), "\"".repeat(4096).as_str()),
        ] {
            let saved = Recovery {
                record: record.clone(),
                view: RecoveryState::Comparing {
                    left: text(left),
                    right: text(right),
                    right_disk: DiskSignature::of(b"disk", None),
                },
            };
            let written = seeddesk_app_storage::saved::to_bytes(&saved).unwrap().len() as u64;
            assert!(super::encoded_len(&saved) >= written, "{left:?} {right:?}");
        }
    }
    fn remove_first_by_save_answer(app: &mut App, path: PathBuf) {
        let tab = &app.tabs[0];
        let answer = crate::remote::Answer::Write {
            id: tab.record.id.clone(),
            revision: tab.document.version(),
            ticket: tab.save_ticket,
            path,
            closing: true,
            result: Ok(DiskSignature::of(b"", None)),
        };
        app.remote_answer(answer);
    }

    #[test]
    fn held_tab_close_keeps_geometry_and_identity_through_an_automatic_removal() {
        for unsaved in [false, true] {
            let (mut app, scratch) = App::scratch(&format!("tab-close-identity-{unsaved}"));
            app.new_local_tab();
            if unsaved {
                app.key(&typed("keep me"));
            }
            app.new_local_tab();
            let second = app.tabs[1].record.id.clone();
            let third = app.tabs[2].record.id.clone();
            let mut fonts = crate::font::Fonts::load().unwrap();
            let layout = crate::view::layout(&mut app, &mut fonts);
            let (x, y) = layout.tabs.slots[1].close.unwrap().middle();
            app.pointer_moved(&layout, x, y);
            app.pointer_pressed(&layout, 1000, false);
            remove_first_by_save_answer(&mut app, scratch.path("saved.txt"));
            let held = crate::view::layout(&mut app, &mut fonts);
            assert_eq!(held.tabs.slots.len(), 3);
            assert_eq!(layout.tabs.slots[1].close, held.tabs.slots[1].close);
            assert!(!app.shown_tabs[0].available);
            let ended = held.tabs.slots[0].area.middle();
            assert!(crate::view::control_at(&held, ended.0, ended.1).is_none());
            app.pointer_released(&held);
            if unsaved {
                let Some(Modal::Confirm(confirm)) = &app.modal else {
                    panic!("the same unsaved tab asks");
                };
                assert_eq!(confirm.target, second);
            } else {
                assert!(app.tab_index(&second).is_none());
            }
            assert!(app.tab_index(&third).is_some());
        }
    }

    #[test]
    fn tab_projection_waits_through_leave_until_release_and_late_focus_waits_with_it() {
        let (mut app, scratch) = App::scratch("tabs-held-through-leave");
        app.new_local_tab();
        app.new_local_tab();
        let mut fonts = crate::font::Fonts::load().unwrap();
        let layout = crate::view::layout(&mut app, &mut fonts);
        let (x, y) = layout.tabs.slots[1].close.unwrap().middle();
        app.pointer_moved(&layout, x, y);
        app.pointer_pressed(&layout, 1000, false);
        app.pointer_left();
        remove_first_by_save_answer(&mut app, scratch.path("saved.txt"));
        let ticket = app.focus_intent;
        app.finish_local_open(
            scratch.path("late.txt"),
            Ok((
                Document::from_file_text("late"),
                DiskSignature::of(b"late", None),
            )),
            Some(ticket),
        );
        assert_eq!(app.shown_tabs.len(), 3);
        assert_ne!(app.active_tab().unwrap().document.text(), "late");
        let held = crate::view::layout(&mut app, &mut fonts);
        assert_eq!(held.tabs.slots.len(), 3);
        app.pointer_released(&held);
        assert_eq!(app.active_tab().unwrap().document.text(), "late");
        assert_eq!(app.shown_tabs.len(), app.tabs.len());
        assert!(app.shown_tabs.iter().all(|tab| tab.available));
    }

    #[test]
    fn held_reorder_and_middle_close_resolve_shown_record_ids() {
        let (mut app, scratch) = App::scratch("tabs-reorder-identities");
        app.new_local_tab();
        app.new_local_tab();
        let second = app.tabs[1].record.id.clone();
        let third = app.tabs[2].record.id.clone();
        let mut fonts = crate::font::Fonts::load().unwrap();
        let layout = crate::view::layout(&mut app, &mut fonts);
        let (x, y) = layout.tabs.slots[2].label.middle();
        app.pointer_moved(&layout, x, y);
        app.middle_pointer_pressed(&layout);
        remove_first_by_save_answer(&mut app, scratch.path("saved.txt"));
        let held = crate::view::layout(&mut app, &mut fonts);
        app.middle_pointer_released(&held);
        assert!(app.tab_index(&third).is_none());
        assert!(app.tab_index(&second).is_some());
        app.new_local_tab();
        app.new_local_tab();
        let layout = crate::view::layout(&mut app, &mut fonts);
        let moved = app.tabs[1].record.id.clone();
        app.reorder_shown_tab(
            &layout,
            seeddesk_app_widgets::reorder::Move { from: 1, to: 2 },
        );
        assert_eq!(app.tabs[2].record.id, moved);
    }

    #[test]
    fn reorder_after_automatic_removal_uses_the_shown_neighbours() {
        let (mut app, scratch) = App::scratch("tabs-reorder-after-removal");
        app.new_local_tab();
        app.new_local_tab();
        let moved = app.tabs[1].record.id.clone();
        let neighbour = app.tabs[2].record.id.clone();
        let mut fonts = crate::font::Fonts::load().unwrap();
        let layout = crate::view::layout(&mut app, &mut fonts);
        let (x, y) = layout.tabs.slots[1].label.middle();
        app.pointer_moved(&layout, x, y);
        app.pointer_pressed(&layout, 1000, false);
        remove_first_by_save_answer(&mut app, scratch.path("saved.txt"));
        let held = crate::view::layout(&mut app, &mut fonts);
        assert!(!held.tab_ids[0].1);
        app.reorder_shown_tab(
            &held,
            seeddesk_app_widgets::reorder::Move { from: 1, to: 0 },
        );
        assert_eq!(
            app.tabs[0].record.id, moved,
            "a dead insertion neighbour leaves the nearest available placement"
        );
        app.reorder_shown_tab(
            &held,
            seeddesk_app_widgets::reorder::Move { from: 1, to: 2 },
        );
        assert_eq!(app.tabs[0].record.id, neighbour);
        assert_eq!(app.tabs[1].record.id, moved);
        app.pointer_released(&held);
    }

    #[test]
    fn reordering_skips_unavailable_neighbours_in_both_directions() {
        for right in [false, true] {
            let (mut app, _scratch) = App::scratch("reorder-dead-neighbour");
            for _ in 0..3 {
                app.new_local_tab();
            }
            let ids: Vec<_> = app.tabs.iter().map(|tab| tab.record.id.clone()).collect();
            let mut fonts = crate::font::Fonts::load().unwrap();
            let layout = crate::view::layout(&mut app, &mut fonts);
            app.close_tab_now(if right { 2 } else { 1 });
            app.reorder_shown_tab(
                &layout,
                seeddesk_app_widgets::reorder::Move {
                    from: if right { 0 } else { 3 },
                    to: if right { 2 } else { 1 },
                },
            );
            let expected = if right {
                vec![ids[1].clone(), ids[0].clone(), ids[3].clone()]
            } else {
                vec![ids[0].clone(), ids[3].clone(), ids[2].clone()]
            };
            assert_eq!(
                app.tabs
                    .iter()
                    .map(|tab| tab.record.id.clone())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }

    fn injected_probe(app: &mut App, path: &Path, outcome: crate::disk::Outcome) {
        let tab = app.active_tab().unwrap();
        app.disk_probes.insert(
            tab.record.id.clone(),
            DiskProbe {
                id: tab.record.id.clone(),
                path: path.into(),
                known: tab.record.disk,
                comparison: tab.comparison_key(),
                task: seeddesk_app_storage::saved::OperationTask::ready(Ok(Probe::Local(outcome))),
                again: false,
            },
        );
    }

    #[test]
    fn unreadable_probes_preserve_drafts_retry_pace_and_drop_stale_results() {
        let (mut app, scratch, path) = opened_app("disk-probe-failure", "file.txt", "original");
        app.files_to_look_at(false, Instant::now());
        let now = Instant::now();
        let failure = || crate::disk::Outcome::Unreadable {
            reason: "permission denied".into(),
            temporary: true,
            clock: "12:34".into(),
            observed: None,
        };
        injected_probe(&mut app, &path, failure());
        app.finish_disk_probes(now);
        assert!(!app.active_tab().unwrap().document.is_modified());
        assert!(app
            .active_tab()
            .unwrap()
            .disk_change
            .as_ref()
            .unwrap()
            .message
            .contains("since 12:34"));
        assert_eq!(
            app.disk_failures[&path].next_retry,
            now + Duration::from_secs(1)
        );
        app.disk_watch = None;
        app.poll_disk_at(true, now + Duration::from_millis(999));
        assert!(app.disk_probes.is_empty());
        assert_eq!(app.disk_failures[&path].failures, 1);
        injected_probe(&mut app, &path, failure());
        app.finish_disk_probes(now + Duration::from_secs(1));
        assert_eq!(
            app.disk_failures[&path].next_retry,
            now + Duration::from_secs(3)
        );
        app.key(&typed("edited "));
        app.poll_disk_at(true, now + Duration::from_secs(3));
        assert!(app.disk_failures.is_empty());
        assert!(app.active_tab().unwrap().disk_change.is_none());
        assert_eq!(app.active_tab().unwrap().document.text(), "edited original");
        assert!(app.active_tab().unwrap().document.is_modified());
        injected_probe(&mut app, &path, failure());
        app.active_tab_mut().unwrap().record.backing = Backing::File {
            path: scratch.path("other.txt"),
        };
        app.finish_disk_probes(now + Duration::from_secs(4));
        assert!(app.active_tab().unwrap().disk_change.is_none());
    }

    #[test]
    fn unfollowed_watcher_polls_keep_refusals_dismissed_and_retry_on_backoff() {
        let (mut app, scratch) = App::scratch("unfollowed-disk-polls");
        let directory = scratch.path("nested");
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("file.txt");
        seeddesk_atomic_file::write(&path, "original").unwrap();
        app.open_path(&path);
        app.finish_open_for_test();
        fn never_followed(_: &std::path::Path) -> bool {
            true
        }
        app.disk_watch = Some(DiskWatch::new(
            AsyncWatcher::with_classifier(never_followed).unwrap(),
        ));
        let now = Instant::now();
        seeddesk_atomic_file::write(&path, [0xff]).unwrap();
        app.poll_disk_at(true, now);
        assert!(!app.disk_failures[&path].temporary);
        app.keep_mine();
        for seconds in 1..=4 {
            app.poll_disk_at(true, now + Duration::from_secs(seconds));
            assert!(app.disk_failures[&path].dismissed);
            assert!(app.active_tab().unwrap().disk_change.is_none());
        }
        app.disk_failures.remove(&path);
        block_dir_with_file(&scratch, "nested");
        let start = now + Duration::from_secs(5);
        app.poll_disk_at(true, start);
        assert!(app.disk_failures[&path].temporary);
        assert_eq!(app.disk_failures[&path].failures, 1);
        app.poll_disk_at(true, start + Duration::from_millis(999));
        assert_eq!(app.disk_failures[&path].failures, 1);
        app.poll_disk_at(true, start + Duration::from_secs(1));
        assert_eq!(app.disk_failures[&path].failures, 2);
        assert_eq!(
            app.disk_failures[&path].next_retry,
            start + Duration::from_secs(3)
        );
        app.poll_disk_at(true, start + Duration::from_secs(2));
        assert_eq!(app.disk_failures[&path].failures, 2);
        app.poll_disk_at(true, start + Duration::from_secs(3));
        assert_eq!(app.disk_failures[&path].failures, 3);
    }

    #[test]
    fn a_file_that_stays_gone_does_not_redraw_again() {
        let (mut app, scratch) = App::scratch("disk-still-gone");
        let path = scratch.path("gone.txt");
        let now = Instant::now();
        app.disk_answer(0, &path, crate::disk::Outcome::Missing, now);
        assert!(app.redraw);
        app.redraw = false;
        app.disk_answer(
            0,
            &path,
            crate::disk::Outcome::Missing,
            now + Duration::from_secs(1),
        );
        assert!(!app.redraw);
    }

    #[test]
    fn disk_notice_retry_checks_the_file_without_replacing_the_draft() {
        let (mut app, _scratch, path) = opened_app("disk-retry-control", "file.txt", "original");
        app.key(&typed("edited "));
        app.disk_answer(
            app.active,
            &path,
            crate::disk::Outcome::Unreadable {
                reason: "temporary refusal".into(),
                temporary: true,
                clock: "12:34".into(),
                observed: None,
            },
            Instant::now(),
        );
        let layout = measured(&mut app);
        let button = &layout.notice.as_ref().unwrap().buttons[0];
        assert_eq!(button.control, Control::RetryDisk);
        let rect = button.rect;
        click_rect(&mut app, &layout, rect);
        assert!(app
            .disk_probes
            .contains_key(&app.active_tab().unwrap().record.id));
        assert_eq!(app.active_tab().unwrap().document.text(), "edited original");
        app.finish_disk_probes(Instant::now());
        assert!(app.active_tab().unwrap().disk_change.is_none());
        assert_eq!(app.active_tab().unwrap().document.text(), "edited original");
        assert!(app.active_tab().unwrap().document.is_modified());
    }

    #[test]
    fn invalid_utf8_is_refused_once_until_input_changes_or_retry() {
        let (mut app, _scratch, path) = opened_app("disk-format-refusal", "file.txt", "original");
        app.files_to_look_at(false, Instant::now());
        seeddesk_atomic_file::write(&path, [0x80]).unwrap();
        let outcome = crate::disk::probe(&path, None, true, None);
        let refused = match &outcome {
            crate::disk::Outcome::Unreadable {
                temporary: false,
                observed,
                ..
            } => *observed,
            _ => panic!("format refusal"),
        };
        assert!(matches!(
            crate::disk::probe(&path, None, false, refused),
            crate::disk::Outcome::Unchanged
        ));
        app.disk_answer(app.active, &path, outcome, Instant::now());
        assert!(!app.active_tab().unwrap().document.is_modified());
        app.keep_mine();
        assert!(app.disk_failures[&path].dismissed);
        assert!(!app.disk_failures[&path].temporary);
        seeddesk_atomic_file::write(&path, "replacement").unwrap();
        let outcome = crate::disk::probe(&path, None, false, refused);
        app.disk_answer(app.active, &path, outcome, Instant::now());
        assert!(
            app.active_tab()
                .unwrap()
                .disk_change
                .as_ref()
                .unwrap()
                .reloadable
        );
        assert_eq!(app.active_tab().unwrap().document.text(), "original");
        std::fs::remove_file(&path).unwrap();
        app.disk_answer(
            app.active,
            &path,
            crate::disk::probe(&path, None, true, None),
            Instant::now(),
        );
        assert!(matches!(
            app.active_tab().unwrap().disk_change.as_ref().unwrap().kind,
            DiskKind::Gone
        ));
    }

    #[test]
    fn filler_after_a_line_keeps_click_and_down_at_its_byte_end() {
        let (mut app, _scratch) = App::scratch("filler-row-end");
        let tab = app.active_tab_mut().unwrap();
        tab.document = Document::new("é\tend\nnext", LineEnding::Lf);
        tab.rows.align(&tab.document, &[Some(0), None, Some(1)]);
        let end = "é\tend".len();
        assert!(tab.row(1).filler);
        assert_eq!(tab.row(1).start_byte, end);
        assert_eq!(tab.row_start(1), end);
        for column in [0, 1, 10, 100] {
            assert_eq!(tab.offset_in_row(1, column), end);
        }
    }

    #[test]
    fn save_lanes_coalesce_only_waiting_work_and_fence_completion() {
        let (mut app, scratch) = App::scratch("save-lanes");
        let first = scratch.path("first.txt");
        app.key(&typed("one"));
        app.write_file(0, &first);
        app.key(&typed(" two"));
        app.write_file(0, &first);
        app.key(&typed(" three"));
        app.write_file(0, &first);
        app.new_local_tab();
        let second = scratch.path("second.txt");
        app.key(&typed("independent"));
        app.write_file(1, &second);
        complete_save(&mut app, &second);
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "independent");
        assert!(!app.tabs[1].document.is_modified());
        complete_save(&mut app, &first);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "one");
        assert!(app.tabs[0].document.is_modified());
        assert!(app.tabs[0].recovery_notice.is_none());
        assert!(!app.status_words().is_trouble());
        complete_save(&mut app, &first);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "one two three");
        assert!(!app.tabs[0].document.is_modified());
        assert!(!app.saves.busy());
        assert!(app.tabs[0].recovery_notice.is_none());
        assert!(!app.status_words().is_trouble());
    }

    #[test]
    fn same_destination_saves_keep_each_tabs_waiting_completion() {
        let (mut app, scratch) = App::scratch("save-two-tabs");
        let path = scratch.path("shared.txt");
        app.key(&typed("first"));
        app.write_file(0, &path);
        app.key(&typed(" newest"));
        app.write_file(0, &path);
        app.new_local_tab();
        app.key(&typed("second"));
        app.write_file(1, &path);
        let first_id = app.tabs[0].record.id.clone();
        let second_id = app.tabs[1].record.id.clone();
        complete_save(&mut app, &path);
        assert!(app.saves.has_tab(&first_id));
        assert!(app.saves.has_tab(&second_id));
        assert!(app.tabs[0].recovery_notice.is_none());
        complete_save(&mut app, &path);
        assert!(!app.tabs[0].document.is_modified());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first newest");
        assert!(app.saves.has_tab(&second_id));
        complete_save(&mut app, &path);
        assert!(!app.tabs[1].document.is_modified());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
        assert!(!app.saves.busy());
        assert!(!app.status_words().is_trouble());
        assert!(app
            .tabs
            .iter()
            .all(|tab| tab.save_failure.is_none() && tab.recovery_notice.is_none()));
    }

    #[test]
    fn save_as_to_a_free_name_only_creates_it_until_this_tab_has() {
        use seeddesk_app_documents::document::save_order::Publication;
        let (mut app, scratch) = App::scratch("save-as-free-name");
        let taken = scratch.path("taken.txt");
        app.key(&typed("mine"));
        settle_active_save_as(&mut app, &taken, Vec::new());
        assert_eq!(
            app.saves.job_for_test(&taken).unwrap().publication,
            Publication::New
        );
        seeddesk_atomic_file::write(&taken, "theirs").unwrap();
        complete_save(&mut app, &taken);
        let name_taken = seeddesk_app_services::localization::format(
            "save.name_taken",
            &[("name", "taken.txt")],
        );
        let failure = app.tabs[0].save_failure.clone().unwrap().render();
        assert!(failure.contains(&name_taken), "{failure}");
        assert!(app.tabs[0].document.is_modified());
        assert_eq!(app.tabs[0].document.text(), "mine");
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "theirs");
        app.retry_failed_save();
        assert_eq!(
            app.saves.job_for_test(&taken).unwrap().publication,
            Publication::New
        );
        app.finish_saves_for_test();
        assert!(app.tabs[0].save_failure.is_some());
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "theirs");
        settle_active_save_as(&mut app, &taken, vec![taken.clone()]);
        app.finish_saves_for_test();
        assert!(app.tabs[0].save_failure.is_none());
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "mine");

        app.new_local_tab();
        let free = scratch.path("free.txt");
        app.key(&typed("one"));
        settle_active_save_as(&mut app, &free, Vec::new());
        app.key(&typed(" two"));
        app.run_command(Command::Save);
        complete_save(&mut app, &free);
        assert_eq!(std::fs::read_to_string(&free).unwrap(), "one");
        assert_eq!(
            app.saves.job_for_test(&free).unwrap().publication,
            Publication::Replace
        );
        app.finish_saves_for_test();
        assert_eq!(std::fs::read_to_string(&free).unwrap(), "one two");
        assert!(!app.tabs[1].document.is_modified());
        assert!(app.tabs[1].save_failure.is_none());
        app.run_command(Command::Save);
        assert_eq!(
            app.saves.job_for_test(&free).unwrap().publication,
            Publication::Replace
        );
        app.finish_saves_for_test();
    }

    #[test]
    fn a_save_held_for_protection_replaces_the_free_name_its_tab_created() {
        use seeddesk_app_documents::document::save_order::Publication;
        let (mut app, scratch) = App::scratch("held-save-free-name");
        let free = scratch.path("free.txt");
        app.key(&typed("one"));
        settle_active_save_as(&mut app, &free, Vec::new());
        assert_eq!(
            app.saves.job_for_test(&free).unwrap().publication,
            Publication::New
        );
        app.tabs[0].recovery_authoritative = true;
        app.store.manual_for_test();
        app.key(&typed(" two"));
        app.run_command(Command::Save);
        assert!(app.tabs[0].save_failure.is_none());
        assert_eq!(
            app.saves.job_for_test(&free).unwrap().publication,
            Publication::New,
            "the held save is not in the lane yet"
        );
        complete_save(&mut app, &free);
        assert_eq!(std::fs::read_to_string(&free).unwrap(), "one");
        assert!(!app.saves.busy());
        while app.store.step_for_test() {
            app.poll_store();
        }
        assert_eq!(
            app.saves.job_for_test(&free).unwrap().publication,
            Publication::Replace
        );
        app.finish_saves_for_test();
        assert_eq!(std::fs::read_to_string(&free).unwrap(), "one two");
        assert!(app.tabs[0].save_failure.is_none());
        assert!(!app.tabs[0].document.is_modified());
    }

    #[test]
    fn replacing_a_waiting_save_keeps_the_latest_admission_last() {
        let (mut app, scratch) = App::scratch("save-admission-order");
        let path = scratch.path("shared.txt");
        app.key(&typed("first"));
        app.write_file(0, &path);
        app.key(&typed(" older"));
        app.write_file(0, &path);
        app.new_local_tab();
        app.key(&typed("second tab"));
        app.write_file(1, &path);
        app.select_tab(0);
        app.key(&typed(" latest"));
        app.write_file(0, &path);
        let first_id = app.tabs[0].record.id.clone();
        let second_id = app.tabs[1].record.id.clone();
        complete_save(&mut app, &path);
        assert!(app.saves.has_tab(&first_id));
        assert!(app.saves.has_tab(&second_id));
        complete_save(&mut app, &path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second tab");
        assert!(!app.tabs[1].document.is_modified());
        assert!(app.tabs[0].document.is_modified());
        complete_save(&mut app, &path);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "second tab",
            "another tab's unseen work is kept until confirmed"
        );
        let Some(Modal::Action { action, .. }) = app.modal.take() else {
            panic!("the later Save asks about the second tab's changed file")
        };
        app.answer_action(ActionAnswer::Proceed, action);
        app.finish_saves_for_test();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "first older latest"
        );
        assert!(!app.tabs[0].document.is_modified());
        assert!(!app.saves.busy());
    }

    #[test]
    fn closing_save_waits_for_an_earlier_destination_to_finish() {
        let (mut app, scratch) = App::scratch("save-close-destinations");
        let first = scratch.path("first.txt");
        let second = scratch.path("second.txt");
        let id = app.tabs[0].record.id.clone();
        app.key(&typed("snapshot"));
        app.submit_file_save(0, &first, false, false);
        app.submit_file_save(0, &second, true, false);
        complete_save(&mut app, &second);
        app.finish_pending_tab_closes();
        assert!(app.tab_index(&id).is_some());
        assert!(app.closing_tabs.contains(&id));
        assert!(app.saves.has_tab(&id));
        complete_save(&mut app, &first);
        app.finish_pending_tab_closes();
        assert!(app.tab_index(&id).is_none());
        assert_eq!(std::fs::read_to_string(first).unwrap(), "snapshot");
        assert_eq!(std::fs::read_to_string(second).unwrap(), "snapshot");
    }

    #[test]
    fn close_waits_for_save_without_releasing_claim_or_closing_newer_edits() {
        let (mut app, scratch) = App::scratch("save-close");
        let path = scratch.path("draft.txt");
        app.key(&typed("saved snapshot"));
        app.submit_file_save(0, &path, true, false);
        app.key(&typed(" newer"));
        assert!(!app.request_close());
        assert!(!app.close_ready());
        let other = open_app(&scratch.root);
        assert!(other
            .tabs
            .iter()
            .all(|tab| tab.record.id != app.tabs[0].record.id));
        drop(other);
        app.finish_saves_for_test();
        assert!(app.tabs[0].document.is_modified());
        assert_eq!(app.tabs[0].document.text(), "saved snapshot newer");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "saved snapshot");
        assert!(app.close_ready());
        let id = app.tabs[0].record.id.clone();
        app.finish();
        drop(app);
        let restored = open_app(&scratch.root);
        assert_eq!(
            restored
                .tabs
                .iter()
                .find(|tab| tab.record.id == id)
                .unwrap()
                .document
                .text(),
            "saved snapshot newer"
        );
    }

    #[test]
    fn delayed_opens_follow_only_the_latest_untouched_input_intent() {
        let (mut app, scratch) = App::scratch("open-focus-intent");
        let first = app.tabs[app.active].record.id.clone();
        let path = scratch.path("late.txt");
        let document = || Document::from_file_text("late");
        let signature = DiskSignature::of(b"late", None);
        let ticket = app.focus_intent;
        app.key(&typed("new intent"));
        app.finish_local_open(path.clone(), Ok((document(), signature)), Some(ticket));
        assert_eq!(app.tabs[app.active].record.id, first);
        assert_eq!(app.tabs.last().unwrap().document.text(), "late");
        let remote = scratch.path("remote.txt");
        app.remote_opens
            .insert(remote.clone(), Some(app.focus_intent));
        app.note_key_input(0xffe1);
        app.remote_answer(crate::remote::Answer::Read {
            path: remote,
            intent: crate::remote::Read::Open,
            result: Ok(("remote".into(), signature)),
        });
        assert_eq!(app.active_tab().unwrap().document.text(), "remote");
        let active = app.tabs[app.active].record.id.clone();
        app.remote_answer(crate::remote::Answer::Read {
            path: scratch.path("unretained.txt"),
            intent: crate::remote::Read::Open,
            result: Ok(("unretained".into(), signature)),
        });
        assert_eq!(app.tabs[app.active].record.id, active);
    }

    #[test]
    fn a_new_tab_stays_in_front_of_a_pending_open() {
        let (mut app, scratch) = App::scratch("new-tab-open-intent");
        let path = scratch.path("late.txt");
        seeddesk_atomic_file::write(&path, "late").unwrap();
        app.open_path(&path);
        app.key(&shortcut('t'));
        let active = app.active_tab().unwrap().record.id.clone();
        app.finish_open_for_test();
        assert_eq!(app.active_tab().unwrap().record.id, active);
        assert_eq!(app.tabs.last().unwrap().document.text(), "late");
    }

    #[test]
    fn a_replacement_tab_after_a_closing_save_does_not_retire_a_pending_open() {
        let (mut app, scratch) = App::scratch("replacement-tab-open-intent");
        app.key(&typed("saved text"));
        let saved = scratch.path("saved.txt");
        app.submit_file_save(0, &saved, true, false);
        let late = scratch.path("late.txt");
        seeddesk_atomic_file::write(&late, "late text").unwrap();
        app.open_path(&late);
        complete_save(&mut app, &saved);
        assert_eq!(app.tabs.len(), 1, "the closed tab was replaced");
        assert_eq!(app.active_tab().unwrap().document.text(), "");
        app.finish_open_for_test();
        assert_eq!(app.active_tab().unwrap().document.text(), "late text");
        assert!(
            matches!(&app.active_tab().unwrap().record.backing, Backing::File { path } if path == &late)
        );
    }

    #[test]
    fn a_newer_local_open_keeps_an_older_remote_open_behind_it() {
        let (mut app, scratch) = App::scratch("local-overtakes-remote");
        let remote = scratch.path("remote.txt");
        app.remote_opens
            .insert(remote.clone(), Some(app.focus_intent));
        open_file(&mut app, &scratch, "local.txt", "local");
        let active = app.active_tab().unwrap().record.id.clone();
        app.remote_answer(crate::remote::Answer::Read {
            path: remote.clone(),
            intent: crate::remote::Read::Open,
            result: Ok(("remote".into(), DiskSignature::of(b"remote", None))),
        });
        assert_eq!(app.active_tab().unwrap().record.id, active);
        assert_eq!(app.active_tab().unwrap().document.text(), "local");
        assert!(app.tabs.iter().any(
            |tab| matches!(&tab.record.backing, Backing::File {path} if path == &remote)
                && tab.document.text() == "remote"
        ));
    }

    #[test]
    fn duplicate_open_refreshes_foreground_intent_and_background_keeps_it() {
        let (mut app, scratch) = App::scratch("duplicate-open-intent");
        let path = scratch.path("pending.txt");
        app.admit_open(&path, true);
        let old = app.local_queue.front().unwrap().focus;
        app.note_input();
        app.admit_open(&path, true);
        let refreshed = app.local_queue.front().unwrap().focus;
        assert_ne!(old, refreshed);
        app.admit_open(&path, false);
        assert_eq!(app.local_queue.front().unwrap().focus, refreshed);
        let request = app.local_queue.pop_front().unwrap();
        app.finish_local_open(
            path,
            Ok((
                Document::from_file_text("latest"),
                DiskSignature::of(b"latest", None),
            )),
            request.focus,
        );
        assert_eq!(app.active_tab().unwrap().document.text(), "latest");
        let first = app.tabs[0].record.id.clone();
        app.select_tab(0);
        let ticket = app.focus_intent;
        app.note_input();
        app.select_tab(1);
        app.note_input();
        app.select_tab(0);
        app.finish_local_open(
            scratch.path("away-back.txt"),
            Ok((
                Document::from_file_text("away"),
                DiskSignature::of(b"away", None),
            )),
            Some(ticket),
        );
        assert_eq!(app.tabs[app.active].record.id, first);
    }
    #[test]
    fn an_automatic_notice_wraps_and_protects_the_controls_it_moves() {
        let Some(_environment) =
            seeddesk_app_storage::test_support::isolated_test("notepad-notice-move")
        else {
            return;
        };
        use std::sync::OnceLock;
        use std::time::{Instant, SystemTime};

        static TIME: OnceLock<Instant> = OnceLock::new();
        fn now() -> Instant {
            *TIME.get().unwrap()
        }
        TIME.set(seeddesk_ui::clock::behaviour()).unwrap();
        seeddesk_ui::clock::install(seeddesk_ui::clock::Source {
            behaviour: now,
            measurement: now,
            measurement_wall: || SystemTime::UNIX_EPOCH,
        });
        for font in seeddesk_ui::appearance::InterfaceFont::ALL {
            for size in seeddesk_ui::appearance::TextSize::CHECKED {
                for scale in [1, 2] {
                    let appearance = AppearanceGuard::new();
                    appearance.adopt_with(|next| {
                        next.preferences.interface_font = font;
                        next.preferences.text_size = size;
                    });
                    let (app, _scratch) = App::scratch("notice-move");
                    let mut app = crate::measured::Measured::new(app);
                    app.new_local_tab();
                    app.active_tab_mut().unwrap().document =
                        Document::new(&"hello world\n".repeat(100), LineEnding::Lf);
                    app.resized(420 * scale, 300 * scale, scale);
                    app.find.open(None);
                    let find_paste = app.paste_destination().unwrap();
                    let mut fonts = Fonts::load().unwrap();
                    let before = view::layout(&mut app, &mut fonts);
                    let tab = app.active_tab_mut().unwrap();
                    tab.comparison = Some(Comparison::new(
                        Document::new("old", LineEnding::Lf),
                        DiskSignature::of(b"new", None),
                    ));
                    tab.disk_change = Some(DiskChange {
                        kind: DiskKind::Changed,
                        message: "Changed again".into(),
                        reloadable: true,
                        signature: None,
                    });
                    let changed = view::layout(&mut app, &mut fonts);
                    let band = changed.notice.as_ref().unwrap();
                    assert_eq!(band.buttons.len(), 4);
                    assert!(band.message_rect.width > 0);
                    assert!(
                        band.rect.height <= (changed.status.area.y - changed.toolbar.bottom()) / 2
                    );
                    for (index, button) in band.buttons.iter().enumerate() {
                        assert!(
                            button.rect.x >= band.rect.x
                                && button.rect.right() <= band.rect.right()
                        );
                        assert!(band.buttons[..index]
                            .iter()
                            .all(|other| other.rect.overlap(button.rect).is_none()));
                        let visible = button.rect.intersect(band.viewport);
                        if !visible.is_empty() {
                            let (x, y) = visible.middle();
                            assert_eq!(
                                view::control_at(&changed, x, y),
                                None,
                                "inactive hits never reach the editor behind"
                            );
                        }
                    }
                    assert_ne!(before.find.unwrap().area, changed.find.unwrap().area);
                    let close = Control::Find(find_bar::Part::Close);
                    assert_eq!(app.button_state(&close, true), ButtonState::Disabled);
                    if !changed.find.unwrap().bar.query.area.is_empty() {
                        assert!(
                            seeddesk_app_widgets::field_input::Host::text_field(&FieldHost {
                                app: &mut app,
                                fonts: &fonts,
                                layout: &changed
                            })
                            .is_some()
                        );
                        assert!(seeddesk_app_widgets::field_input::Host::text_field_mut(
                            &mut FieldHost {
                                app: &mut app,
                                fonts: &fonts,
                                layout: &changed
                            }
                        )
                        .unwrap()
                        .insert("hello"));
                        app.pasted(&find_paste, " world");
                        assert_eq!(app.find.field().text(), "hello world");
                    }

                    let (x, y) = (
                        f64::from(changed.text.x + changed.text.width / 4),
                        f64::from(changed.text.centre_y()),
                    );
                    assert!(
                        view::offset_at(&app, &changed, x, y).unwrap() > 0,
                        "the drag must reach text: font {font:?}, size {size:?}, scale {scale}, text {:?}",
                        changed.text
                    );
                    let selection = app.active_tab().unwrap().document.selection();
                    app.drag = Some(Drag::Select {
                        anchor: 0,
                        whole_words: false,
                    });
                    app.pointer_moved(&changed, x, y);
                    assert_eq!(
                        app.active_tab().unwrap().document.selection(),
                        selection,
                        "a held editor drag stays inactive after the arrival"
                    );
                    app.drag = None;

                    app.find.give_keys(false);
                    app.active_tab_mut().unwrap().document.place_caret(0, false);
                    let document_paste = app.paste_destination().unwrap();
                    app.key(&typed("Q"));
                    app.pasted(&document_paste, "paste");
                    assert!(app
                        .active_tab()
                        .unwrap()
                        .document
                        .text()
                        .starts_with("Qpastehello"));
                    let unchanged = app.active_tab().unwrap().document.text().to_owned();
                    app.pointer = Some((x, y));
                    app.pointer_pressed(&changed, 0, false);
                    app.pointer_released(&changed);
                    assert_eq!(app.active_tab().unwrap().document.text(), unchanged);
                    assert_eq!(app.active_tab().unwrap().document.cursors()[0].caret, 6);

                    app.pointer = Some(band.viewport.middle());
                    let document = &mut app.active_tab_mut().unwrap().document;
                    let start = document.line_start(2) + 4;
                    document.place_caret(start, false);
                    app.key(
                        &seeddesk_app_documents::commands::press(Key::Up, None, Default::default())
                            .0,
                    );
                    assert!(app.active_tab().unwrap().document.cursors()[0].caret < start);
                    app.key(
                        &seeddesk_app_documents::commands::press(
                            Key::Home,
                            None,
                            Default::default(),
                        )
                        .0,
                    );
                    let document = &app.active_tab().unwrap().document;
                    assert_eq!(document.caret_column(), 0);

                    let now = seeddesk_ui::clock::behaviour();
                    assert!(app
                        .moved_controls
                        .expire(now + seeddesk_ui::appearance::TARGET_SETTLE));
                    let settled = view::layout(&mut app, &mut fonts);
                    let band = settled.notice.as_ref().unwrap();
                    for button in &band.buttons {
                        let visible = button.rect.intersect(band.viewport);
                        if !visible.is_empty() {
                            let (x, y) = visible.middle();
                            assert_eq!(
                                view::control_at(&settled, x, y),
                                Some(button.control.clone())
                            );
                        }
                    }
                    app.pointer = Some(band.viewport.middle());
                    app.wheel(&settled, 0.0, 4.0);
                    assert_eq!(app.notice_scroll.offset(), band.extent.furthest());
                    let offset = app.notice_scroll.offset();
                    app.key(
                        &seeddesk_app_documents::commands::press(
                            Key::Home,
                            None,
                            Default::default(),
                        )
                        .0,
                    );
                    assert_eq!(
                        app.notice_scroll.offset(),
                        offset,
                        "hover never routes caret keys to the notice"
                    );
                }
            }
        }
    }
}
#[cfg(test)]
#[path = "recovery_tests.rs"]
mod recovery_tests;

#[cfg(test)]
#[path = "print_close_tests.rs"]
mod print_close_tests;

#[cfg(test)]
#[path = "comparison_tests.rs"]
mod comparison_tests;
#[cfg(test)]
#[path = "everyday_tests.rs"]
mod everyday_tests;
#[cfg(test)]
#[path = "find_tests.rs"]
mod find_tests;

#[cfg(test)]
mod audit_viewer_link_tests {
    use super::*;

    fn link(address: &str, label: Option<&str>) -> Link {
        Link {
            address: address.into(),
            written: None,
            label: label.map(str::to_owned),
        }
    }

    #[test]
    fn link_policy_uses_parsed_destinations_and_rejects_ambiguous_input() {
        for address in [
            "https://",
            "https://exa mple.test",
            "javascript:alert(1)",
            "https://example.test/\n",
            "https://bank.example\\@evil.example/",
        ] {
            assert!(parsed_web_address(address).is_none(), "{address:?}");
        }
        for (address, label, asks) in [
            ("https://evil.example/", Some("https://bank.example/"), true),
            ("https://bank.example@evil.example/", None, true),
            ("https://@evil.example/", None, true),
            (
                "HTTPS://EXAMPLE.TEST:443/",
                Some("https://example.test/"),
                false,
            ),
            (
                "https://xn--bcher-kva.example/",
                Some("https://bücher.example/"),
                false,
            ),
            ("https://example.test/path", Some("documentation"), false),
            (
                "https://example.test/path",
                Some("https://example.test/other"),
                true,
            ),
        ] {
            let (_, found) = deceptive_link(&link(address, label)).unwrap();
            assert_eq!(found, asks, "{address}, {label:?}");
        }
    }

    #[test]
    fn a_deceptive_link_waits_for_explicit_permission_and_defaults_to_cancel() {
        let (mut app, _scratch) = App::scratch("deceptive-link-consent");
        let proposed = link("https://evil.example/", Some("https://bank.example/"));
        app.link = Some(proposed.clone());
        assert_eq!(app.status_words().text, "https://evil.example/");
        app.follow_link(proposed.clone());
        assert!(app
            .effects
            .iter()
            .all(|effect| !matches!(effect, Effect::OpenLink(_))));
        let Some(Modal::Action { question, action }) = app.modal.take() else {
            panic!("a question")
        };
        assert_eq!(
            question.choices()[question.focused()].answer,
            ActionAnswer::Cancel
        );
        assert!(question.message().contains("evil.example"));
        app.answer_action(ActionAnswer::Cancel, action);
        assert!(app
            .effects
            .iter()
            .all(|effect| !matches!(effect, Effect::OpenLink(_))));
        app.follow_link(proposed);
        let Some(Modal::Action { action, .. }) = app.modal.take() else {
            panic!("a question")
        };
        app.answer_action(ActionAnswer::Proceed, action);
        assert!(app.effects.iter().any(|effect| matches!(effect, Effect::OpenLink(address) if address == "https://evil.example/")));
    }

    #[test]
    fn a_temporary_window_cannot_author_or_claim_to_save_text() {
        let scratch = ScratchStore::new("temporary-viewer-read-only");
        let mut app = App::start(Store::unkept()).unwrap();
        let path =
            crate::test_support::open_file(&mut app, &scratch, "viewed.txt", "original text");
        assert_eq!(app.tabs.len(), 1);
        assert!(app.viewer());
        for command in [
            Command::NewTab,
            Command::NewWindow,
            Command::Open,
            Command::Save,
            Command::SaveAs,
            Command::Cut,
            Command::Paste,
            Command::Undo,
            Command::Redo,
            Command::ReplaceInFile,
        ] {
            assert!(!app.command_enabled(command), "{command:?}");
        }
        for command in [Command::Copy, Command::Find, Command::Print] {
            assert!(app.command_enabled(command), "{command:?}");
        }
        app.key(&crate::test_support::typed("new text"));
        app.key(&crate::test_support::named(Key::Delete));
        assert_eq!(app.active_tab().unwrap().document.text(), "original text");
        app.new_local_tab();
        assert_eq!(app.tabs.len(), 1);
        assert!(app.command_table().commands.iter().all(|entry| !matches!(
            entry.action,
            Command::Open | Command::NewTab | Command::Save
        )));
        app.close_tab(0);
        assert!(
            app.tabs.is_empty(),
            "no editable fallback appears after closing the last tab"
        );
        assert!(app.closes_itself());
        let layout = crate::test_support::measured(&mut app);
        assert!(layout.tabs.new_tab.is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original text");
    }
}

#[cfg(test)]
mod audit_file_operation_tests {
    use super::*;
    fn opened(name: &str) -> (App, ScratchStore, PathBuf) {
        crate::test_support::opened_app(name, "note.txt", b"original")
    }
    fn edit(app: &mut App) {
        app.tabs[app.active].document.insert("mine ");
    }
    #[test]
    fn an_outside_change_waits_for_an_explicit_overwrite_answer() {
        let (mut app, _scratch, path) = opened("save-outside-consent");
        edit(&mut app);
        let expected = app.tabs[app.active].document.text().to_owned();
        seeddesk_atomic_file::write(&path, b"outside").unwrap();
        app.write_file(app.active, &path);
        app.finish_saves_for_test();
        assert_eq!(std::fs::read(&path).unwrap(), b"outside");
        let Some(Modal::Action { question, action }) = app.modal.take() else {
            panic!("overwrite requires permission")
        };
        assert_eq!(
            question.choices()[question.focused()].answer,
            ActionAnswer::Cancel
        );
        assert!(question
            .choices()
            .iter()
            .any(|c| c.answer == ActionAnswer::Compare));
        app.answer_action(ActionAnswer::Cancel, action);
        assert!(app.active_tab().unwrap().document.is_modified());
        app.write_file(app.active, &path);
        app.finish_saves_for_test();
        let Some(Modal::Action { action, .. }) = app.modal.take() else {
            panic!("ask again")
        };
        app.answer_action(ActionAnswer::Proceed, action);
        app.finish_saves_for_test();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert!(!app.active_tab().unwrap().document.is_modified());
    }
    #[test]
    fn a_background_match_does_not_certify_an_unsaved_draft() {
        let (mut app, _scratch, path) = opened("matching-probe-stays-dirty");
        edit(&mut app);
        let text = app.active_tab().unwrap().document.text().to_owned();
        app.disk_answer(
            app.active,
            &path,
            crate::disk::Outcome::Read {
                text: crate::representation::FileText::decode(text.as_bytes().to_vec()).unwrap(),
                signature: DiskSignature::of(text.as_bytes(), None),
            },
            Instant::now(),
        );
        assert!(app.active_tab().unwrap().document.is_modified());
    }
    #[test]
    fn every_tab_on_one_path_gets_its_own_disk_check() {
        let (mut app, _scratch, path) = opened("duplicate-path-probes");
        let first = app.active;
        app.new_local_tab();
        let second = app.active;
        app.write_file(second, &path);
        app.finish_saves_for_test();
        seeddesk_atomic_file::write(&path, b"outside").unwrap();
        app.disk_probes.clear();
        app.start_disk_probe(first, true);
        app.start_disk_probe(second, true);
        assert_eq!(app.disk_probes.len(), 2);
        app.finish_disk_probes(Instant::now());
        assert!(app.tabs[first].disk_change.is_some());
        assert!(app.tabs[second].disk_change.is_some());
    }
    #[test]
    fn stale_probe_results_preserve_the_queued_recheck() {
        let (mut app, _scratch, _path) = opened("stale-probe-again");
        let index = app.active;
        app.disk_probes.clear();
        app.start_disk_probe(index, true);
        app.start_disk_probe(index, true);
        app.tabs[index].record.disk = Some(DiskSignature::of(b"new receipt", None));
        app.finish_disk_probes(Instant::now());
        assert!(app.disk_probes.contains_key(&app.tabs[index].record.id));
        app.finish_disk_probes(Instant::now());
        assert!(app.disk_probes.is_empty());
        assert_eq!(
            app.tabs[index].record.disk.unwrap().hash,
            crate::document::hash_bytes(b"original")
        );
    }
    #[test]
    fn keep_mine_invalidates_an_already_dispatched_remote_reload() {
        let (mut app, _scratch, path) = opened("keep-mine-remote-cancel");
        edit(&mut app);
        let tab = &app.tabs[app.active];
        let intent = crate::remote::Read::Reload {
            id: tab.record.id.clone(),
            revision: tab.document.revision(),
            request: tab.comparison_request,
            save_ticket: tab.save_ticket,
        };
        let before = tab.document.text().to_owned();
        app.keep_mine();
        app.remote_answer(crate::remote::Answer::Read {
            path,
            intent,
            result: Ok((
                crate::representation::FileText::decode(b"older".to_vec()).unwrap(),
                DiskSignature::of(b"older", None),
            )),
        });
        assert_eq!(app.active_tab().unwrap().document.text(), before);
    }
    #[test]
    fn reload_is_unavailable_while_a_save_is_pending() {
        let (mut app, _scratch, path) = opened("save-blocks-reload");
        edit(&mut app);
        app.write_file(app.active, &path);
        let request = app.active_tab().unwrap().comparison_request;
        assert!(!app.command_enabled(Command::Reload));
        app.reload_active();
        assert_eq!(app.active_tab().unwrap().comparison_request, request);
        app.finish_saves_for_test();
    }
    #[test]
    fn selected_open_keeps_the_accepted_file_after_its_name_is_replaced() {
        use seeddesk_app_services::file_question::{SelectedFiles, SelectionKind};
        let (mut app, scratch) = App::scratch("open-accepted-file");
        let path = scratch.path("selected.txt");
        seeddesk_atomic_file::write(&path, b"accepted").unwrap();
        let selected =
            SelectedFiles::capture(std::slice::from_ref(&path), SelectionKind::File, 0).unwrap();
        seeddesk_atomic_file::write(&path, b"replacement").unwrap();
        for (receipt, file) in selected.into_opened() {
            app.admit_opened(receipt.path(), true, Some(file));
        }
        app.start_next_open();
        app.finish_open_for_test();
        assert_eq!(app.active_tab().unwrap().document.text(), "accepted");
    }
    #[test]
    fn a_new_remote_name_is_never_replaced_without_chooser_consent() {
        let (mut app, scratch) = App::scratch("remote-free-name-consent");
        edit(&mut app);
        let path = scratch.path("new.txt");
        app.tabs[app.active].chosen_free = Some(path.clone());
        app.write_remote(app.active, &path, false);
        seeddesk_atomic_file::write(&path, b"outside").unwrap();
        app.finish_saves_for_test();
        assert_eq!(std::fs::read(&path).unwrap(), b"outside");
        assert!(app.active_tab().unwrap().save_failure.is_some());
    }
}
#[cfg(test)]
#[path = "band_tests.rs"]
mod band_tests;

#[cfg(test)]
#[path = "spelling_tests.rs"]
mod spelling_tests;

#[cfg(test)]
#[path = "cost_tests.rs"]
mod cost_tests;
#[cfg(test)]
#[path = "reliability_tests.rs"]
mod reliability_tests;

#[cfg(test)]
#[path = "syntax_tests.rs"]
mod syntax_tests;

#[cfg(test)]
#[path = "page_tests.rs"]
mod page_tests;
