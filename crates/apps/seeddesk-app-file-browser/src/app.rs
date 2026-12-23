//! Pure state-machine model with no drawing or bus I/O, allowing full headless testing without a
//! compositor, disk, or password.

use crate::explorer_locale as ui;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use seeddesk_app_ui::inventory::WorkState;
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldCommand, TextFieldModifiers};

use crate::archive;
use crate::devices::{self, Volume};
use crate::drag::Drag;
use crate::field::{Field, Outcome as FieldOutcome};
use crate::files::{self, Column, Entry, Sort};
use crate::frames::Damage;
use crate::geom::Rect;
use crate::keys::{text_field_key, Key};
use crate::layout::{self, Target};
use crate::localtime::TimeZone;
use crate::places::{self, Place};
use crate::preview::{self, Preview};
use crate::removable_devices_protocol as dev;
use crate::scroll_view::{Extent, ScrollView};
use crate::sizes::{self, Measured};
use crate::split_pane::{self, Kept, Orientation, SplitPane};
use crate::status_line::{Status, Tone, Words};
use crate::text::Text;
use crate::theme;
use crate::views::View;
use crate::widget::WidgetSource;
use crate::widget_source;

mod archive_flow;
mod column_flow;
mod conflict_flow;
pub(crate) use conflict_flow::choice_label;
pub use conflict_flow::Question;
mod drop_flow;
mod pinned_flow;
use drop_flow::DropWork;
mod holders_dialog;
mod holders_flow;
mod marquee;
pub use holders_dialog::HolderPresentation;
use holders_flow::HolderRecovery;
pub use holders_flow::{HolderCancellation, HolderPhase, HolderView};
mod permissions_dialog;
mod permissions_flow;
mod properties_flow;
mod trash_rows;
pub use drop_flow::{DropPreparation, PastePreparation, PreparedDrop, PreparedPaste};
pub use permissions_dialog::{
    PermissionPresentation, PERMISSION_BITS, PERMISSION_CLASSES, PERMISSION_COLUMNS,
};
pub use permissions_flow::{PermissionPhase, PermissionView};
pub use properties_flow::{PropertiesPresentation, PropertiesView};

pub const CRUMB_SEPARATOR: &str = "\u{203a}";
/// What marks a directory's size as a floor rather than a total: it is still
/// being added up, or something below it could not be read.
pub const AT_LEAST: &str = "\u{2265} ";
/// What marks a directory's size as remembered from an earlier walk: shown at
/// once while the directory is added up again, and replaced by that total.
pub const APPROXIMATELY: &str = "\u{2248} ";

/// Sizes whose words take the most room: a full number of digits before the
/// point in an ordinary unit, and the largest size of all.
const WIDEST_SIZES: [u64; 3] = [888_800_000, 888_800_000_000_000, u64::MAX];

/// The mark before a size that is not simply the total: remembered, or a
/// floor. A remembered size may be more than the folder now holds, so it is
/// never called a floor.
pub(crate) const fn size_mark(remembered: bool, complete: bool) -> &'static str {
    if remembered {
        APPROXIMATELY
    } else if complete {
        ""
    } else {
        AT_LEAST
    }
}
/// How far in from a toolbar field's edge its text starts, which is what a
/// click has to be measured against to land on the right character. A
/// toolbar field is the standard one, so this is its inset.
pub const FIELD_TEXT_INSET: i32 = crate::controls::FIELD_TEXT_INSET;
/// The same, for the wider field in a dialog.
pub const DIALOG_FIELD_TEXT_INSET: i32 = 8;

/// Cache cap (32 dirs) for instant back-navigation: deep enough for tree/sibling walking without
/// caching an entire remote filesystem.
const REMEMBERED_DIRECTORIES: usize = 32;
/// Global entry cap (20,000) across cached listings because a directory count alone cannot bound
/// memory when one folder is huge; oldest listings evict first.
const REMEMBERED_ENTRIES: usize = 20_000;
/// Listings over 5,000 entries are not cached at all so one huge directory does not evict all other
/// cached listings.
const REMEMBERED_ENTRY_LIMIT: usize = 5_000;
const DOUBLE_CLICK_MILLISECONDS: u32 = 400;
const DOUBLE_CLICK_SLACK: i32 = 4;
pub const PREVIEW_BYTES: usize = 16 * 1024;
pub const PREVIEW_LINES: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    List,
    Path,
    Filter,
}

/// Clipboard requests to the owning window. App::key uses a private clipboard for hosts without
/// one; File Explorer uses window_key so text and files cross the Wayland window boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowClipboard {
    Offer(String),
    /// Put the selected text on the window's clipboard after removing it from
    /// the field.
    Took(String),
    /// Read text from the window's clipboard and return it with
    /// [`App::paste_from_window`].
    Wanted,
    Files(Clip),
    /// Read files from the window's clipboard and return them with
    /// [`App::paste_files_from_window`].
    WantedFiles,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PasteTarget {
    Path,
    Filter,
    Dialog(DialogKind),
}

pub use seeddesk_app_ui::file_clipboard::Clip;

/// Resolved drop destination for an incoming drag: drags carry only paths so the receiving window
/// performs the move and computes DropTarget beforehand to show or reject the drop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropTarget {
    pub into: PathBuf,
    pub name: String,
    /// The row or place drawn as the landing place, when the pointer is on
    /// one. Nothing means the open folder itself, which the list shows.
    pub mark: Option<Target>,
}

impl DropTarget {
    /// Whether this landing is the Trash, where a drop means Move to Trash.
    /// The Trash is a view of every Trash folder rather than a folder files
    /// can be moved or copied into.
    pub fn trash(&self) -> bool {
        self.into == Path::new(crate::trash::VIEW)
    }

    /// Whether this landing is between the pinned folders, where a drop pins
    /// the folders in it and neither moves nor copies anything.
    pub fn pins(&self) -> bool {
        self.into == Path::new(pinned_flow::VIEW)
    }
}

/// Negotiated drop action between windows: inter-browser drags move, whereas copy-only sources must
/// copy so their files stay intact. Deciding is owned by compositor negotiation, not this state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DropAction {
    #[default]
    Move,
    Copy,
}

impl DropAction {
    pub fn hint(self) -> &'static str {
        match self {
            Self::Move => ui::text("Move into"),
            Self::Copy => ui::text("Copy into"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveAction {
    Compress,
    Extract,
}

/// Cache key pairing path with file revision so modified files invalidate stale previews while
/// unchanged files keep cached ones across directory rereads.
#[derive(Clone, Debug)]
pub struct Stamp {
    pub path: PathBuf,
    revision: Option<files::PreviewRevision>,
    size: u64,
}

impl Stamp {
    pub(crate) fn of(entry: &Entry) -> Self {
        Self {
            path: entry.path.clone(),
            revision: entry.preview_revision,
            size: entry.size,
        }
    }

    #[cfg(test)]
    pub(crate) fn unrevised(path: PathBuf, size: u64) -> Self {
        Self {
            path,
            revision: None,
            size,
        }
    }
}

/// What a [`Stamp`] names, also answered by an entry still in the list
/// ([`Drawn`]), so a row is looked up on every frame without copying its path.
pub(crate) trait Stamped {
    fn parts(&self) -> (&Path, Option<files::PreviewRevision>, u64);
}

impl Stamped for Stamp {
    fn parts(&self) -> (&Path, Option<files::PreviewRevision>, u64) {
        (&self.path, self.revision, self.size)
    }
}

/// The file of a row, as its preview is kept.
pub(crate) struct Drawn<'a>(pub &'a Entry);

impl Stamped for Drawn<'_> {
    fn parts(&self) -> (&Path, Option<files::PreviewRevision>, u64) {
        (&self.0.path, self.0.preview_revision, self.0.size)
    }
}

impl std::hash::Hash for dyn Stamped + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl PartialEq for dyn Stamped + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn Stamped + '_ {}

// A stamp is found by anything that names the same file, so it has to hash
// and compare as they do.
impl std::hash::Hash for Stamp {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl PartialEq for Stamp {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for Stamp {}

impl<'a> std::borrow::Borrow<dyn Stamped + 'a> for Stamp {
    fn borrow(&self) -> &(dyn Stamped + 'a) {
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogKind {
    ImportDestination {
        source: crate::gvfs_protocol::ObjectRef,
        name: String,
    },
    ConfirmCrossVolume {
        paths: Vec<PathBuf>,
        into: PathBuf,
    },
    /// A running operation met a taken name and waits for what to do about it.
    Conflict {
        question: Box<Question>,
    },
    NetworkClose,
    /// Opening an encrypted volume. The service attachment is what makes a
    /// passphrase typed for one disk unable to reach the disk that later
    /// inherited its device node.
    Passphrase {
        device: String,
        attachment: dev::Attachment,
    },
    /// Putting a whole drive away, with everything it is about to touch on
    /// the screen first. The scope is the service's own plan, not this
    /// window's guess at one.
    ConfirmRemoval {
        drive: dev::Attachment,
        action: dev::Removal,
        scope: dev::RemovalScope,
        stale: bool,
    },
    DevicePreferences,
    NewFolder,
    NewFile,
    Rename {
        path: PathBuf,
    },
    /// Several entries renamed at once by what is typed into its two fields
    /// ([`crate::bulk_rename`]), in the order the list shows them.
    RenameMany {
        paths: Vec<PathBuf>,
    },
    /// What a pinned folder is called in the sidebar, never on the disk.
    PinLabel {
        id: crate::pinned::Id,
    },
    ConfirmDelete {
        paths: Vec<PathBuf>,
    },
    ConfirmPermanent {
        paths: Vec<PathBuf>,
        items: Vec<crate::trash::Item>,
    },
    RestoreTo {
        items: Vec<crate::trash::Item>,
    },
    CreateArchive {
        paths: Vec<PathBuf>,
    },
    ExtractArchive {
        archive: PathBuf,
    },
    /// Retrying an encrypted archive without ever putting its passphrase in a
    /// process argument.
    ArchivePassphrase {
        archive: PathBuf,
        into: PathBuf,
    },
    ConfirmRun {
        path: PathBuf,
    },
    /// Opening a file shown as a picture that this machine opens as
    /// something else.
    ConfirmDisguised {
        path: PathBuf,
    },
    OpenWith {
        path: PathBuf,
    },
    /// What the chosen items are, and the access of a single one, read and
    /// changed on the worker. What it shows is the open [`PropertiesView`]
    /// and [`App::file_permissions`] view, never a copy.
    Properties,
    /// What keeps one busy volume in use, as the device service found it.
    /// What it shows is the open [`App::volume_holders`] view.
    VolumeHolders,
    Notice,
    Preview,
    /// The larger look at one file Space opens: its picture, when it is one,
    /// stands in the dialog's body, and its first lines, when it is text,
    /// are the message.
    Look {
        path: PathBuf,
        picture: Option<Arc<crate::picture::Picture>>,
        /// Nothing has been read yet, so only that it is being read is shown.
        loading: bool,
    },
}

/// A control of a dialog the keys can stand on, named by what it is: an
/// answer keeps the keys when another one beside it comes or goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogStop {
    Cancel,
    Alternative,
    Confirm,
    /// One of the answers of a question with more than three.
    Choice(crate::conflict::Choice),
    Checkbox,
    /// The formats a new archive can have, which Left and Right go through.
    ArchiveFormat,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dialog {
    /// Allocated at creation; clones describe the same dialog lifetime.
    identity: u64,
    /// The admitted name edit; keeping this in the live dialog fences late replies.
    name_attempt: Option<u64>,
    /// The neighbour in the pinned listing, only for a Tab submission.
    rename_next: Option<usize>,
    rename_failed: bool,
    /// The created or renamed path and explicit-input revision at admission.
    name_selection: Option<(u64, PathBuf)>,
    waiting: bool,
    deletion_preparation: Option<crate::deletion::Preparation>,
    prepared_deletion: Option<crate::deletion::PreparedDeletion>,
    /// The one program-list request this dialog is still waiting for.
    open_with_query: Option<u64>,
    pub(crate) settings_choices: Vec<crate::document::question::Choice<crate::document::Unsaved>>,
    pub(crate) settings_focused: Option<usize>,
    /// What Tab has brought the keys to, when it is not the field.
    key_focus: Option<DialogStop>,
    create_directory: Option<PathBuf>,
    pub kind: DialogKind,
    localized: [Option<crate::regional::OwnedMessage>; 6],
    localized_details: [Option<String>; 6],
    localized_parts: [Vec<ui::MessagePart>; 6],
    pub title: String,
    pub message: String,
    /// How far a message too long for the panel is scrolled, in lines.
    pub message_scroll: ScrollView,
    pub field: Option<Field>,
    /// The other unlock input. `field` always owns keyboard/clipboard editing.
    pub(crate) unlock_other: Option<Field>,
    pub(crate) auto_lock_focused: bool,
    /// The button that does what was asked. Empty when the dialog only has
    /// to be read.
    pub confirm: String,
    /// Whether Enter gives up rather than pressing `confirm`: confirming is
    /// a choice made deliberately, with the pointer or by walking to it with
    /// Tab, and is drawn no louder than giving up, which the keys start on.
    pub enter_cancels: bool,
    /// A second answer that is neither confirming nor giving up, drawn between
    /// the two. Empty when the question has only the two answers.
    pub alternative: String,
    pub cancel: String,
    pub danger: bool,
    /// Whether the answer is kept for what follows ([`Dialog::apply_all_label`]).
    pub(crate) apply_all: bool,
    pub complaint: Option<String>,
    /// The list of programs a dialog that asks which program to use shows,
    /// with the field above it narrowing the list rather than naming a file.
    pub chooser: Option<ProgramChooser>,
    pub(crate) permission_focus: u32,
    /// The new item's place a worker found free, so confirming again makes
    /// it rather than asking once more.
    checked_destination: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramChooser {
    /// What the machine says the file is, as the desktop was told it. Empty
    /// until the desktop has answered.
    pub mime_type: String,
    /// Every program the desktop offered, best guess first.
    pub programs: Vec<crate::open_with::Program>,
    pub omitted: usize,
    /// Indices into `programs`, in the order they are drawn: the ones the
    /// filter leaves, in the desktop's order.
    pub shown: Vec<usize>,
    pub selected: usize,
    /// How far the list is scrolled, in rows: the first shown row its
    /// viewport begins at.
    pub scroll: ScrollView,
    /// **Always open with this application.** Off unless somebody turns it
    /// on, every time the dialog opens.
    pub always: bool,
    pub loading: bool,
    /// Whether the last question went unanswered: the desktop failed to say
    /// or did not say in time. The list is empty then, not because no program
    /// opens the file, and the dialog offers to ask again.
    pub failed: bool,
    /// The filter `shown` was computed for, so a key that changed nothing
    /// does not compute it again.
    pub query: String,
}

impl ProgramChooser {
    fn loading() -> Self {
        Self {
            mime_type: String::new(),
            programs: Vec::new(),
            omitted: 0,
            shown: Vec::new(),
            selected: 0,
            scroll: ScrollView::new(),
            always: false,
            loading: true,
            failed: false,
            query: String::new(),
        }
    }

    fn offer(&mut self, answer: crate::open_with::Programs, query: &str) {
        self.mime_type = answer.mime_type;
        self.programs = answer.programs;
        self.omitted = answer.omitted;
        self.loading = false;
        self.refilter(query);
    }

    /// Filters programs by query using crate::search (prefix before substring, name before detail,
    /// desktop order for ties) and resets selection to 0.
    pub fn refilter(&mut self, query: &str) {
        self.query = query.to_owned();
        let search = crate::search::Query::new(query);
        let mut ranked = self
            .programs
            .iter()
            .enumerate()
            .filter_map(|(index, program)| {
                Some((
                    search.rank_any([program.name.as_str(), program.detail.as_str()])?,
                    index,
                ))
            })
            .collect::<Vec<_>>();
        ranked.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        self.shown = ranked.into_iter().map(|(_, index)| index).collect();
        self.selected = 0;
        self.scroll.reset();
    }

    pub fn chosen(&self) -> Option<&crate::open_with::Program> {
        self.shown
            .get(self.selected)
            .and_then(|index| self.programs.get(*index))
    }

    pub fn can_remember(&self) -> bool {
        self.chosen()
            .is_some_and(|program| program.takes_file && program.association_id().is_some())
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.shown.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.shown.len() - 1;
        let target = (self.selected as isize + delta).clamp(0, last as isize);
        self.selected = target as usize;
    }

    pub fn extent(&self, rows: usize) -> Extent {
        Extent::new(self.shown.len(), rows.max(1))
    }
}

static NEXT_DIALOG: AtomicU64 = AtomicU64::new(1);
static NEXT_OPEN_WITH_QUERY: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_checked_id(counter: &AtomicU64, exhausted: &str) -> u64 {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            next.checked_add(1)
        })
        .expect(exhausted)
}

fn allocate_open_with_query() -> u64 {
    next_checked_id(&NEXT_OPEN_WITH_QUERY, "Open With query identity exhausted")
}

impl Dialog {
    pub fn identity(&self) -> u64 {
        self.identity
    }

    pub fn busy(&self) -> bool {
        self.name_attempt.is_some() || self.waiting
    }

    /// Whether this dialog names a new archive, whose format it offers.
    pub(crate) fn makes_archive(&self) -> bool {
        matches!(self.kind, DialogKind::CreateArchive { .. })
    }

    fn is_listing_dialog(&self) -> bool {
        matches!(
            self.kind,
            DialogKind::ConfirmDelete { .. }
                | DialogKind::CreateArchive { .. }
                | DialogKind::ConfirmPermanent { .. }
        )
    }

    fn new(
        kind: DialogKind,
        title: impl Into<ui::Presented>,
        message: impl Into<ui::Presented>,
    ) -> Self {
        let title = title.into();
        let message = message.into();
        let identity = next_checked_id(&NEXT_DIALOG, "dialog identity exhausted");
        Self {
            identity,
            name_attempt: None,
            rename_next: None,
            rename_failed: false,
            name_selection: None,
            waiting: false,
            deletion_preparation: None,
            prepared_deletion: None,
            open_with_query: None,
            settings_choices: Vec::new(),
            settings_focused: None,
            key_focus: None,
            create_directory: None,
            kind,
            localized: [
                title.message,
                message.message,
                Some(ui::key("OK")),
                None,
                Some(ui::key("Cancel")),
                None,
            ],
            localized_details: [title.detail, message.detail, None, None, None, None],
            localized_parts: [
                title.parts,
                message.parts,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ],
            title: title.text,
            message: message.text,
            message_scroll: ScrollView::new(),
            field: None,
            unlock_other: None,
            auto_lock_focused: false,
            confirm: ui::text("OK").to_owned(),
            enter_cancels: false,
            alternative: String::new(),
            cancel: ui::text("Cancel").to_owned(),
            danger: false,
            apply_all: false,
            complaint: None,
            chooser: None,
            permission_focus: permissions_dialog::FIRST_PERMISSION,
            checked_destination: None,
        }
    }

    fn close_only(
        kind: DialogKind,
        title: impl Into<ui::Presented>,
        message: impl Into<ui::Presented>,
    ) -> Self {
        let mut dialog = Self::new(kind, title, message).cancelling(ui::key("Close"));
        dialog.set_label(2, String::new().into());
        dialog
    }

    pub(crate) fn passphrase_field(&self) -> Option<&Field> {
        if self.auto_lock_focused {
            self.unlock_other.as_ref()
        } else {
            self.field.as_ref()
        }
    }

    pub(crate) fn auto_lock_field(&self) -> Option<&Field> {
        if self.auto_lock_focused {
            self.field.as_ref()
        } else {
            self.unlock_other.as_ref()
        }
    }

    fn focus_auto_lock(&mut self, focused: bool) {
        if self.unlock_other.is_some() && self.auto_lock_focused != focused {
            std::mem::swap(&mut self.field, &mut self.unlock_other);
            self.auto_lock_focused = focused;
        }
    }

    fn with_field(mut self, field: Field) -> Self {
        self.field = Some(field);
        self
    }

    fn with_selected_field(self, mut field: Field) -> Self {
        field.select_all();
        self.with_field(field)
    }

    fn confirming(mut self, label: impl Into<ui::Presented>) -> Self {
        self.set_label(2, label.into());
        self
    }

    /// [`Dialog::confirming`] for an answer nobody should give by pressing
    /// Enter out of habit: Enter gives up instead ([`Dialog::enter_cancels`]).
    fn confirming_deliberately(self, label: impl Into<ui::Presented>) -> Self {
        let mut dialog = self.confirming(label);
        dialog.enter_cancels = true;
        dialog.key_focus = Some(DialogStop::Cancel);
        dialog
    }

    fn with_alternative(mut self, label: impl Into<ui::Presented>) -> Self {
        self.set_label(3, label.into());
        self
    }

    /// What giving up is called, for a dialog where "Cancel" is the wrong
    /// word — one that only shows a state and offers to change it.
    fn cancelling(mut self, label: impl Into<ui::Presented>) -> Self {
        self.set_label(4, label.into());
        self
    }

    fn clear_label(&mut self, slot: usize) {
        self.set_label(slot, ui::Presented::from(String::new()));
        self.localized[slot] = None;
        self.localized_details[slot] = None;
        self.localized_parts[slot] = Vec::new();
    }

    fn set_label(&mut self, slot: usize, value: ui::Presented) {
        self.localized[slot] = value.message;
        self.localized_details[slot] = value.detail;
        self.localized_parts[slot] = value.parts;
        *match slot {
            0 => &mut self.title,
            1 => &mut self.message,
            2 => &mut self.confirm,
            3 => &mut self.alternative,
            4 => &mut self.cancel,
            _ => unreachable!("dialog label slot"),
        } = value.text;
    }
    fn set_complaint(&mut self, value: Option<ui::Presented>) {
        self.localized[5] = value.as_ref().and_then(|value| value.message.clone());
        self.localized_details[5] = value.as_ref().and_then(|value| value.detail.clone());
        self.localized_parts[5] = value
            .as_ref()
            .map_or_else(Vec::new, |value| value.parts.clone());
        self.complaint = value.map(|value| value.text);
    }
    fn localized_slot(&self, slot: usize) -> Option<ui::Presented> {
        if !self.localized_parts[slot].is_empty() {
            return Some(ui::Presented::from_parts(
                self.localized_parts[slot].clone(),
            ));
        }
        let message = self.localized[slot].clone()?;
        Some(self.localized_details[slot].clone().map_or_else(
            || message.clone().into(),
            |detail| ui::Presented::with_detail(message.clone(), detail),
        ))
    }

    fn refresh_language(&mut self) {
        for slot in 0..5 {
            if let Some(value) = self.localized_slot(slot) {
                self.set_label(slot, value);
            }
        }
        if let Some(value) = self.localized_slot(5) {
            self.set_complaint(Some(value));
        }
    }

    /// The buttons this dialog shows, in the order they are drawn: giving up
    /// on the left, doing what was asked on the right, anything in between in
    /// between.
    pub fn buttons(&self) -> Vec<&str> {
        if !self.settings_choices.is_empty() {
            return self
                .settings_choices
                .iter()
                .map(|choice| choice.label.as_str())
                .collect();
        }
        if let Some(question) = self.conflict() {
            let mut buttons = vec![self.cancel.as_str()];
            for choice in question.choices() {
                buttons.push(choice_label(choice));
            }
            return buttons;
        }
        [
            self.cancel.as_str(),
            self.alternative.as_str(),
            self.confirm.as_str(),
        ]
        .into_iter()
        .filter(|label| !label.is_empty())
        .collect()
    }

    pub fn confirm_index(&self) -> Option<usize> {
        if !self.settings_choices.is_empty() {
            return self
                .settings_choices
                .iter()
                .position(|choice| choice.answer == crate::document::Unsaved::Save);
        }
        (!self.confirm.is_empty()).then(|| {
            usize::from(!self.cancel.is_empty()) + usize::from(!self.alternative.is_empty())
        })
    }

    fn stop_index(&self, stop: DialogStop) -> Option<usize> {
        match stop {
            DialogStop::Cancel => (!self.cancel.is_empty()).then_some(0),
            DialogStop::Alternative => self.alternative_index(),
            DialogStop::Confirm => self.confirm_index(),
            DialogStop::Choice(choice) => self
                .conflict()?
                .choices()
                .iter()
                .position(|other| *other == choice)
                .map(|at| at + usize::from(!self.cancel.is_empty())),
            DialogStop::Checkbox | DialogStop::ArchiveFormat => None,
        }
    }

    /// What the keys stand on, while it is still there to be pressed.
    pub(crate) fn key_stop(&self) -> Option<DialogStop> {
        self.key_focus
            .filter(|stop| self.key_stops().contains(stop))
    }

    /// The answer drawn as having the keys.
    pub(crate) fn focused_answer(&self) -> Option<usize> {
        self.settings_focused
            .or_else(|| self.stop_index(self.key_stop()?))
    }

    /// Every control but the field that can be pressed now, as they follow
    /// one another down the dialog.
    fn key_stops(&self) -> Vec<DialogStop> {
        let answers = layout::dialog_answers(self);
        let remembers = self
            .chooser
            .as_ref()
            .is_some_and(ProgramChooser::can_remember)
            || self.apply_all_label().is_some();
        let choices = self
            .conflict()
            .map(Question::choices)
            .unwrap_or_default()
            .into_iter()
            .map(DialogStop::Choice);
        let formats = self.makes_archive() && !self.busy();
        formats
            .then_some(DialogStop::ArchiveFormat)
            .into_iter()
            .chain(remembers.then_some(DialogStop::Checkbox))
            .chain(
                [
                    DialogStop::Cancel,
                    DialogStop::Alternative,
                    DialogStop::Confirm,
                ]
                .into_iter()
                .chain(choices)
                .filter(|stop| {
                    self.stop_index(*stop)
                        .and_then(|index| answers.get(index))
                        .is_some_and(|answer| answer.enabled)
                }),
            )
            .collect()
    }

    pub fn alternative_index(&self) -> Option<usize> {
        if !self.settings_choices.is_empty() {
            return self
                .settings_choices
                .iter()
                .position(|choice| choice.answer == crate::document::Unsaved::Discard);
        }
        (!self.alternative.is_empty()).then(|| usize::from(!self.cancel.is_empty()))
    }
}

/// Display context for the admitted file operation; no pathname reinspection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOperationKind {
    Copy,
    ArchiveCreation,
    ArchiveExtraction,
    Import,
    CrossVolumeMove,
    PermanentDeletion,
    Other,
}

/// A mutation admitted by one browser, with identity carried through every
/// derived worker event. The fields are private so a nested or unrelated
/// request cannot be published under this ownership contract.
#[derive(Clone, Debug)]
pub struct FileOperation {
    identity: u64,
    request: Box<Request>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl PartialEq for FileOperation {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity && self.request == other.request
    }
}
impl Eq for FileOperation {}

static NEXT_FOREGROUND_OPERATION: AtomicU64 = AtomicU64::new(1);

fn next_foreground_identity() -> u64 {
    next_checked_id(
        &NEXT_FOREGROUND_OPERATION,
        "foreground operation identity exhausted",
    )
}

/// One admitted foreground owner across both worker lanes.
#[derive(Clone, Debug)]
enum PendingWork {
    RemoteDiscover {
        identity: u64,
        service: String,
        watch_serial: u64,
        restart: bool,
        initiated: bool,
        deadline: std::time::Instant,
    },
    Remote(crate::remote_places::Operation),
    File(u64),
    Device {
        operation: DeviceOperation,
        awaiting_history: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceOperation {
    identity: u64,
    request: dev::Request,
    service: String,
}

impl DeviceOperation {
    pub(crate) fn accepts(request: &dev::Request) -> bool {
        request.waits_on_disk_work() || matches!(request, dev::Request::PlanRemoval { .. })
    }

    fn releases_history(&self) -> bool {
        matches!(
            self.request,
            dev::Request::Unmount { .. }
                | dev::Request::Lock { .. }
                | dev::Request::Remove { .. }
                | dev::Request::UnmountImage { .. }
        )
    }

    pub(crate) fn into_parts(self) -> (u64, dev::Request) {
        (self.identity, self.request)
    }
}

impl FileOperation {
    fn accepts(request: &Request) -> bool {
        matches!(
            request,
            Request::Create { .. }
                | Request::ApplyFilePermissions { .. }
                | Request::Rename { .. }
                | Request::RenameMany { .. }
                | Request::Restore { .. }
                | Request::PurgeTrash { .. }
                | Request::PermanentDelete { .. }
                | Request::Undo
                | Request::Copy { .. }
                | Request::Move { .. }
                | Request::Delete { .. }
                | Request::CopyMany { .. }
                | Request::MoveMany { .. }
                | Request::CrossVolumeMove { .. }
                | Request::DeleteMany { .. }
                | Request::CreateArchive { .. }
                | Request::ExtractArchive { .. }
                | Request::Pull { .. }
        )
    }

    fn new(request: Request) -> Self {
        assert!(
            Self::accepts(&request),
            "only finite file mutations are owned work"
        );
        let identity = next_foreground_identity();
        Self {
            identity,
            request: Box::new(request),
            cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub(crate) fn into_parts(self) -> (u64, Request) {
        (self.identity, *self.request)
    }

    pub(crate) fn cancellation(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.cancelled)
    }

    pub(crate) fn copies(&self) -> bool {
        matches!(
            *self.request,
            Request::Copy { .. }
                | Request::CopyMany { .. }
                | Request::Pull { .. }
                | Request::CrossVolumeMove { .. }
        )
    }
}

/// The main browser and lazy tree branches have independent listing lanes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListOwner {
    Main,
    Tree,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    RemoteOperation(crate::remote_places::Operation),
    RemoteDiscover {
        identity: u64,
        service: String,
    },
    RemoteListing {
        owner: ListOwner,
        request: u64,
        path: PathBuf,
        object: crate::gvfs_protocol::ObjectRef,
    },
    Pull {
        object: crate::gvfs_protocol::ObjectRef,
        destination: PathBuf,
    },
    /// The refusal of one [`Self::InspectOwnedPath`] question about a
    /// device's projected folder, answered under the same `request`.
    RefuseOwnedPathInspection {
        request: u64,
        path: PathBuf,
    },
    CrossVolumeMove {
        from: Vec<PathBuf>,
        into: PathBuf,
    },
    Search(crate::file_search_worker::Command),
    /// Only the central App admission can construct this finite mutation.
    FileOperation(FileOperation),
    InspectProperties(crate::file_properties::Inspect),
    InspectFilePermissions {
        inspection: u64,
        path: PathBuf,
    },
    ApplyFilePermissions {
        inspection: u64,
        selection: crate::file_permissions::Selection,
        mode: u32,
    },
    DeviceOperation(DeviceOperation),
    CancelHolderQuery(HolderCancellation),
    /// The reply is emitted only after the file worker releases real Undo holds.
    ReleaseDeviceHistory {
        identity: u64,
    },
    ClearHistory,
    Network(crate::network_locations_protocol::Request),
    NetworkOwned(crate::network::Command),
    /// Something asked of the session's removable-device service. Every
    /// mount, unlock, removal and disk image goes through it, so that two
    /// windows cannot start the same operation twice.
    Device(dev::Request),
    InspectReplacements {
        request: u64,
        folder: PathBuf,
        names: Vec<std::ffi::OsString>,
    },
    /// Whether something stands at a path, and whether it is a folder. The
    /// answer carries `request`, so it is told apart from an answer to an
    /// earlier question about the same path.
    InspectOwnedPath {
        request: u64,
        path: PathBuf,
    },
    /// Find out what one link in the shown folder leads to before opening it,
    /// ahead of the details being filled in for the rest.
    ResolveLink {
        request: u64,
        path: PathBuf,
    },
    InspectNavigation {
        request: u64,
        path: PathBuf,
    },
    ReadPreview {
        request: u64,
        path: PathBuf,
    },
    InspectDestination {
        request: u64,
        path: PathBuf,
    },
    /// The first free form of a suggested name, numbered in front of one of its bytes.
    FindFreeName {
        request: u64,
        folder: PathBuf,
        name: String,
        numbered_before: usize,
    },
    CancelMainListing,
    Listing(crate::listing_worker::Commands),
    ListDirectory {
        owner: ListOwner,
        request: u64,
        path: PathBuf,
    },
    Create {
        directory: PathBuf,
        name: String,
        folder: bool,
    },
    Rename {
        path: PathBuf,
        name: String,
    },
    /// Rename every entry to its name, in order, as one Undo step. Nothing is
    /// renamed when any destination is already taken.
    RenameMany {
        renames: Vec<(PathBuf, String)>,
    },
    TrashList {
        request: u64,
    },
    Restore {
        items: Vec<crate::trash::Item>,
        into: Option<PathBuf>,
    },
    PurgeTrash {
        items: Vec<crate::trash::Item>,
    },
    PreparePermanentDelete(crate::deletion::Prepare),
    PermanentDelete {
        prepared: crate::deletion::PreparedDeletion,
    },
    Undo,
    DiscoverPlaces {
        home: PathBuf,
        generation: u64,
    },
    /// Read, change or look for the folders pinned to the sidebar.
    Pinned(crate::pinned::Ask),
    Copy {
        from: PathBuf,
        into: PathBuf,
    },
    Move {
        from: PathBuf,
        into: PathBuf,
    },
    Delete {
        path: PathBuf,
    },
    CopyMany {
        from: Vec<PathBuf>,
        into: PathBuf,
    },
    MoveMany {
        from: Vec<PathBuf>,
        into: PathBuf,
    },
    DeleteMany {
        paths: Vec<PathBuf>,
    },
    CreateArchive {
        from: Vec<PathBuf>,
        destination: PathBuf,
    },
    ExtractArchive {
        archive: PathBuf,
        into: PathBuf,
        password: Option<String>,
    },
    Open {
        path: PathBuf,
        /// A one-use compositor proof when this request came directly from
        /// physical input. The renderer adds it at the Wayland boundary; the
        /// browser state remains useful without a display connection.
        activation_token: Option<String>,
        /// What the window knows of the file that its type is held against
        /// before anything opens it; nothing once the person has answered
        /// the question that disagreement raised.
        checks: crate::open_file::Checks,
    },
    Run {
        path: PathBuf,
        activation_token: Option<String>,
    },
    ComparePictures([PathBuf; 2]),
    /// Open SeedTerm in this directory. Every terminal File Explorer opens is
    /// SeedTerm, whichever terminal `xdg-terminals.list` names.
    OpenSeedTerm {
        directory: PathBuf,
    },
    /// Ask the desktop which programs could open one file, for one exact
    /// dialog query, including retries.
    OpenWithProgramsOwned {
        request: u64,
        path: PathBuf,
    },
    OpenWith {
        path: PathBuf,
        mime_type: String,
        program: crate::open_with::Program,
        always: bool,
    },
    Space {
        path: PathBuf,
    },
    /// A model-issued measurement, with authority for this navigation only.
    SpaceMeasured {
        request: u64,
        path: PathBuf,
    },
    /// What Git says about the folder at `path`, answered by
    /// [`crate::worker::Event::Git`] under `request` until the next one. No
    /// path stops asking about the last.
    Git {
        request: u64,
        path: Option<PathBuf>,
    },
}

const BRIEF_NOTICE: std::time::Duration = std::time::Duration::from_secs(8);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub owned_message: Option<crate::regional::OwnedMessage>,
    pub external_detail: Option<String>,
    /// Independent owned reports and opaque details; never read by operation admission.
    pub message_parts: Vec<ui::MessagePart>,
    pub message: String,
    pub failed: bool,
    /// Whether the message is worth only a moment: something to know that is
    /// no failure, such as an item that cannot be undone. The status line
    /// says it briefly and then goes back to what it says at rest.
    pub brief: bool,
    pub open: Option<PathBuf>,
}

impl Outcome {
    pub fn localized(
        message: impl Into<ui::Presented>,
        failed: bool,
        open: Option<PathBuf>,
        detail: Option<String>,
    ) -> Self {
        let mut message = message.into();
        if !message.parts.is_empty() {
            if let Some(detail) = &detail {
                message.parts.push(ui::MessagePart::Raw(detail.clone()));
            }
        }
        let detail = match (message.detail, detail) {
            (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
            (a, b) => a.or(b),
        };
        let mut value = Self {
            message: message.text,
            owned_message: message.message,
            external_detail: detail,
            message_parts: message.parts,
            failed,
            brief: false,
            open,
        };
        value.message = value.display_message();
        value
    }
    pub fn presentation(&self) -> ui::Presented {
        if !self.message_parts.is_empty() {
            return ui::Presented::from_parts(self.message_parts.clone());
        }
        self.owned_message.clone().map_or_else(
            || self.message.clone().into(),
            |message| {
                self.external_detail.clone().map_or_else(
                    || message.clone().into(),
                    |detail| ui::Presented::with_detail(message.clone(), detail),
                )
            },
        )
    }
    pub fn display_message(&self) -> String {
        if !self.message_parts.is_empty() {
            return crate::status_line::render_parts(
                &self.message_parts,
                crate::regional::preferences().language,
            )
            .expect("validated Explorer outcome parts");
        }
        let Some(message) = &self.owned_message else {
            return self.message.clone();
        };
        let heading = ui::render(message);
        self.external_detail
            .as_ref()
            .map_or_else(|| heading.clone(), |detail| format!("{heading}\n{detail}"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum DeviceRowKey {
    Transfer(u64),
    Managed(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    Import,
    NewFolder,
    NewFile,
    OpenTerminal,
    Open,
    OpenWith,
    SetBackground,
    Rename,
    /// Show what the chosen items are, and change the read, write and execute
    /// boxes of a single one where it is the person's own file or folder.
    Properties,
    Trash,
    PermanentDelete,
    Restore,
    RestoreTo,
    EmptyTrash,
    Undo,
    /// Open a supported disk image read-only, as a device in the sidebar.
    /// The file itself is never written to.
    MountImage,
    /// Put the absolute path of what the menu is about on the clipboard as
    /// text, one path a line when several entries are chosen. Last, so the
    /// numbers of the actions before it stay what they were.
    CopyPath,
    /// Open the folder the menu is about in a tab of its own, behind the one
    /// being shown.
    OpenInNewTab,
    OpenContaining,
    ComparePictures,
    /// Directories before files, or among them by the same order.
    DirectoriesFirst,
    /// The clipboard and archive rows, which run the same commands as their
    /// keys ([`commands::id`]) and have no number of their own there.
    Cut,
    Copy,
    Paste,
    Archive,
    /// Keep the chosen folder in the sidebar, let go of it, and keep the open
    /// folder there.
    Pin,
    Unpin,
    PinHere,
    /// One place up or down among the pinned folders.
    MovePinUp,
    MovePinDown,
}

impl ContextMenuAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::NewFolder => ui::text("New Directory"),
            Self::NewFile => ui::text("New File"),
            Self::OpenTerminal => ui::text("Open Terminal Here"),
            Self::Open => ui::text("Open"),
            Self::Import => ui::text("Import to local folder…"),
            Self::ComparePictures => ui::text("Compare in Notepad"),
            Self::OpenWith => ui::text("Open with…"),
            Self::SetBackground => ui::text("Set as desktop background"),
            Self::Rename => ui::text("Rename"),
            Self::Properties => ui::text("properties.command"),
            Self::Trash => ui::text("Move to Trash (Delete)"),
            Self::PermanentDelete => ui::text("Delete Permanently…"),
            Self::Restore => ui::text("Restore to Original Location"),
            Self::RestoreTo => ui::text("Restore to Directory…"),
            Self::EmptyTrash => ui::text("Empty Trash…"),
            Self::Undo => ui::text("Undo (Ctrl+Z)"),
            Self::MountImage => ui::text("Mount Disk Image (read-only)"),
            Self::CopyPath => ui::text("Copy path"),
            Self::OpenInNewTab => ui::text("tabs.open_folder"),
            Self::OpenContaining => ui::text("Open containing folder"),
            Self::DirectoriesFirst => ui::text("menu.directories_first"),
            Self::Cut => ui::text("menu.cut"),
            Self::Copy => ui::text("menu.copy"),
            Self::Paste => ui::text("menu.paste"),
            Self::Archive => ui::text("Archive"),
            Self::Pin => ui::text("pinned.pin"),
            Self::Unpin => ui::text("pinned.unpin"),
            Self::PinHere => ui::text("pinned.pin_here"),
            Self::MovePinUp => ui::text("pinned.up"),
            Self::MovePinDown => ui::text("pinned.down"),
        }
    }

    /// Which rows stand together: a rule parts two rows of different groups,
    /// so opening, creating, the clipboard, naming, access, erasing, undoing
    /// and what is about the folder itself are told apart at a glance.
    const fn group(self) -> u8 {
        match self {
            Self::MountImage => 0,
            Self::Open
            | Self::OpenContaining
            | Self::OpenInNewTab
            | Self::OpenWith
            | Self::ComparePictures
            | Self::SetBackground
            | Self::Import => 1,
            Self::NewFolder | Self::NewFile => 2,
            Self::Cut | Self::Copy | Self::Paste => 3,
            Self::Rename | Self::CopyPath | Self::Archive | Self::Pin => 4,
            Self::Trash => 5,
            Self::Restore | Self::RestoreTo => 6,
            Self::PermanentDelete => 7,
            Self::EmptyTrash => 8,
            Self::Undo => 9,
            Self::OpenTerminal | Self::PinHere | Self::DirectoriesFirst => 10,
            Self::MovePinUp | Self::MovePinDown | Self::Unpin => 11,
            Self::Properties => 12,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAbout {
    Directory,
    /// One drawn entry, by its place among the drawn rows.
    Entry(usize),
    /// Whatever is chosen, from the toolbar's **Actions** button. The pointer
    /// is nowhere near the entries it acts on, so this menu leaves the choice
    /// exactly as it found it.
    Selection,
    /// One row of the sidebar, held whole in [`App::sidebar_menu`] because
    /// the rows there can change under an open menu.
    Sidebar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextMenu {
    pub about: MenuAbout,
    /// Its opening point in this browser's surface-local coordinates.
    pub at: (i32, i32),
    /// The row of [`App::menu`] the arrow keys have reached, before the
    /// pointer reaches one.
    pub selected: Option<usize>,
}

/// What an open menu acts on and offers, compared across replaced rows.
struct MenuSubject {
    /// The entry of [`MenuAbout::Entry`].
    entry: Option<PathBuf>,
    chosen: Chosen,
    /// The choice was still on its way to the listing model.
    choosing: bool,
    rows: Vec<ContextMenuAction>,
}

/// Which entries are chosen. New rows add nothing to a choice, they only take
/// from it or choose one entry instead, so the paths matter only while they
/// are few enough for every one to be known here.
#[derive(PartialEq, Eq)]
struct Chosen {
    count: usize,
    paths: Vec<PathBuf>,
}

pub use seeddesk_app_ui::request_id::allocate_listing_request;

pub struct App {
    pub remote: crate::remote_places::State,
    remote_browse: Option<crate::gvfs_protocol::MountHandle>,
    pub file_search: Option<file_search::Search>,
    pub search_contents: bool,
    pending_search_mutation: Option<file_search::SearchMutation>,
    search_available: bool,
    pub network: crate::network::Network,
    directory_loading: bool,
    listing_dirty: bool,
    /// An item to select when the current listing includes it.
    /// Navigation or a later explicit selection retires this intent.
    listing_selection: Option<PathBuf>,
    pending_listing_request: Option<u64>,
    pending_work: Option<PendingWork>,
    /// Questions the file worker asked while a dialog that stands on its own
    /// was open ([`App::raise_question`]), oldest first.
    waiting_questions: std::collections::VecDeque<Dialog>,
    /// Folder and search-active flag when foreground work started; post-work navigation
    /// (extract/unlock/import) only runs if the window is still there.
    work_began_in: Option<(PathBuf, bool)>,
    foreground_work: Option<(u64, WorkState)>,
    /// What the status line said before the running operation asked something.
    busy_before_question: Option<conflict_flow::Interrupted>,
    /// The operation the person stopped by giving up its question, which needs no further dialog.
    stopped_at_question: Option<u64>,
    drop_work: Option<DropWork>,
    holder_recovery: HolderRecovery,
    file_permissions: Option<PermissionView>,
    properties: Option<PropertiesView>,
    file_operation_kind: Option<FileOperationKind>,
    file_cancellation: Option<(u64, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    file_close_waiting: Option<u64>,
    file_close_receipt: Option<(u64, Outcome)>,
    listing_waiting_capacity: bool,
    worker_available: bool,
    listing_available: bool,
    main_listing_available: bool,
    listing_succeeded: bool,
    /// What the reading behind rows held back under the pointer covered.
    deferred_coverage: files::Coverage,
    /// The reading whose rows are shown, which the details of its links
    /// arriving later belong to.
    shown_listing: Option<u64>,
    pending_navigation: Option<(u64, PathBuf)>,
    /// The entry to choose once the folder [`App::pending_navigation`] is
    /// going to has been entered and its rows have arrived.
    navigation_selection: Option<PathBuf>,
    /// A file whose first part is being read to show it, with what to say
    /// above it.
    pending_preview: Option<(u64, Entry, Option<String>)>,
    /// The file the larger look is about, shown or still being read.
    look: Option<look_flow::Looking>,
    /// A step to another file waiting for the rows on the way there.
    look_step: Option<look_flow::Step>,
    /// What confirming a look does here: a file explorer opens the file, a
    /// file question answers with it.
    pub look_confirm: look_flow::Confirm,
    look_choice: Option<PathBuf>,
    /// The window's tabs; the shown one is the window's own state.
    pub(crate) tabs: tabs_flow::Tabs,
    /// The tab being dragged along the strip to another place.
    pub(crate) tab_reorder: seeddesk_app_widgets::reorder::Reorder,
    tab_restore: Option<tabs_flow::TabRestore>,
    /// A new item's place being looked at before it is made: the question,
    /// the dialog that asked it and the place.
    checking_destination: Option<(u64, u64, PathBuf)>,
    /// The name a dialog suggests, while a worker looks for one nothing has.
    suggested_name: Option<archive_flow::Suggested>,
    #[cfg(test)]
    fixture_checks_inline: bool,
    /// The link somebody opened, being looked at before it is opened, and
    /// whether opening it answers a file question rather than opening it.
    resolving_link: Option<(u64, PathBuf, bool)>,
    /// A file a looked-at link turned out to lead to, waiting to answer the
    /// file question this browser stands in.
    resolved_choice: Option<PathBuf>,
    stable_rows: crate::stable_list::StableList<Vec<Entry>, Option<PathBuf>>,
    listing: listing_ui::ListingUi,
    /// True when awaiting a navigation listing rather than a background refresh: navigations bypass
    /// pointer-hold stabilization so the requested directory does not appear twice (dimmed then
    /// real).
    navigating: bool,
    /// What earlier visits found, so walking back into a directory shows it
    /// at once rather than an empty window while a remote server answers.
    /// Bounded, oldest dropped first; see [`REMEMBERED_DIRECTORIES`].
    remembered: HashMap<PathBuf, Vec<Entry>>,
    remembered_order: VecDeque<PathBuf>,
    /// Whether the rows on screen came out of that memory and have not been
    /// confirmed against the directory itself yet.
    showing_remembered: bool,
    /// Sidebar scroll offset in logical pixels; because max extent depends on window height (known
    /// only to layout), every move supplies the current extent.
    pub sidebar_scroll: ScrollView,
    wheel_target: Option<WheelTarget>,
    /// Sidebar divider state (drag, F8 keyboard move, double-click reset); File Explorer persists
    /// it via App::remember_sidebar_in.
    pub sidebar_split: SplitPane,
    /// How wide the sidebar was when the pointer took hold of the divider, so
    /// letting go of it no further off than a double click may wander is a
    /// click rather than a move.
    divider_held_at: i32,
    /// Top-left origin in the host surface ((0,0) in File Explorer; offset when embedded in a
    /// dialog). Painting, hit-testing, and Point-at all read this so they stay aligned.
    origin: (i32, i32),
    pub width: i32,
    pub height: i32,
    /// The font, which the layout measures with so that where a control is
    /// drawn and where it can be pressed are worked out from the same widths.
    pub text: Text,
    pub zone: TimeZone,
    pub home: PathBuf,
    pub places: Vec<Place>,
    /// The permanent role of each of [`App::places`], at the same position
    /// ([`places::HOME`] and the rest). The sidebar's tree names a place by
    /// its role and path, never by where it stands in the list.
    place_roles: Vec<usize>,
    /// Background discovery state for well-known places; layout only updates when stable_places
    /// releases so rows do not shift while the user interacts with the sidebar.
    place_discovery: places::Discovery,
    stable_places: crate::stable_list::StableList<()>,
    /// Whether the sidebar has laid out its line about places that could
    /// not be found. It is laid out and taken away with the places, so
    /// that it cannot move a row out from under a press either.
    places_line: bool,
    pinned: pinned_flow::Pinned,
    pub folder_tree: crate::tree::Tree<(usize, PathBuf)>,
    folder_press: Option<(usize, PathBuf)>,
    pending_folder_branches: Vec<(u64, (usize, PathBuf))>,
    pub(crate) folder_keys: bool,
    pub directory: PathBuf,
    pub trash_items: Vec<crate::trash::Item>,
    trash_places: trash_rows::Places,
    /// The order chosen in Trash, where that is by what only Trash has.
    trash_sort: Option<Sort>,
    trash_failure_sources: Vec<ui::Presented>,
    pub undo_available: bool,
    trash_loading: bool,
    entries: Vec<Entry>,
    shown: Vec<usize>,
    /// The row with the keyboard cursor. In a multiple-selection window it
    /// can stand on an unselected row after Ctrl-click removes that row.
    pub selected: Option<usize>,
    /// Every chosen row, in drawn order. `selected` is kept separately because
    /// a range needs one moving end even when that end has just been toggled
    /// out of the set.
    selected_rows: BTreeSet<usize>,
    selection_anchor: Option<usize>,
    /// True only when the user chose the selection; auto-highlighting row 0 on directory entry must
    /// not be treated as an intentional file pick.
    chosen_by_the_person: bool,
    choices: u64,
    /// Counts the directories this view entered, so leaving one and coming
    /// back to it counts twice, while reading the shown one again never does.
    directory_generation: u64,
    /// Explicit selection/navigation/search input, independent of row contents.
    intent_revision: u64,
    file_manager_listing: Option<(u64, Result<(), String>)>,
    pub sort: Sort,
    pub view: View,
    pub show_hidden: bool,
    /// Whether directories stand before files whatever the list is ordered
    /// by.
    pub directories_first: bool,
    /// The last order that is not a search's own: what the list goes back to
    /// when a search ordered by folder ends, and what is remembered.
    pub(crate) folder_sort: Sort,
    /// How wide the person made the list's columns.
    pub(crate) column_widths: column_flow::ColumnWidths,
    /// Where how this window shows files is written down, when it is.
    preferences: Option<crate::preferences::Memory>,
    /// Which files this browser is willing to offer at all. A file explorer
    /// offers everything; a panel looking for footage offers footage.
    kinds: files::Filter,
    pub filter: Field,
    pub path: Field,
    pub focus: Focus,
    /// How far the file list is scrolled, in lines: rows of the list, or rows
    /// of tiles in the grid, whose first entry is the offset times the tiles
    /// across.
    pub scroll: ScrollView,
    back: Vec<file_search::HistoryStop>,
    forward: Vec<file_search::HistoryStop>,
    pub volumes: Vec<Volume>,
    stable_devices: crate::stable_list::StableList<Vec<Volume>, Option<DeviceRowKey>>,
    device_unavailable: HashSet<DeviceRowKey>,
    stable_trash: crate::stable_list::StableList<crate::trash::Listing>,
    trash_live: HashMap<PathBuf, usize>,
    trash_unavailable: HashSet<PathBuf>,
    trash_menu_items: Option<Vec<crate::trash::Item>>,
    device_row_ids: crate::removable::RowIdentities,
    /// Live session device snapshot; when present and reachable, all windows render Devices from
    /// this shared model so they cannot disagree.
    pub removable: Option<dev::Snapshot>,
    // Only the serial watch stream adopts a service. Keep this fence even
    // while a failed read leaves the displayed model unavailable.
    removable_epoch: Option<String>,
    removable_revision: u64,
    /// Where the last model had each device mounted, and what it was called.
    /// A mount point that is in this list and not in the next one went away
    /// under whatever was standing in it.
    device_mounts: Vec<(PathBuf, String)>,
    pub space: Option<devices::Space>,
    pending_space: Option<(u64, u64)>,
    /// What Git said about the open folder, the question it answers, and
    /// that question while the window has not taken it yet.
    git: Option<crate::git::Reading>,
    git_request: Option<u64>,
    git_question: Option<Request>,
    folders: HashMap<PathBuf, Measured>,
    measuring: HashSet<PathBuf>,
    /// The made pictures as the last frames drew them.
    pub(crate) thumbnails: preview::cache::Thumbnails,
    /// The pictures and quoted text that have been made.
    previews: preview::cache::Cache,
    /// The files whose previews are asked for and not made yet, and whether
    /// each was asked for a tile ([`preview::Job::whole`]).
    making: HashMap<Stamp, bool>,
    /// Which reading of the window the background threads are working for.
    /// Walking somewhere else moves it on, which is what abandons the work
    /// that was started for a directory nobody is looking at any more.
    generation: Arc<AtomicU64>,
    size_jobs: Vec<sizes::Job>,
    preview_jobs: Vec<preview::Job>,
    pub notice: Status,
    pub dialog: Option<Dialog>,
    status_controls: seeddesk_ui::moved_controls::MovedControls<Target, Rect, bool>,
    #[cfg(test)]
    control_time: Option<std::time::Instant>,
    name_controls: Option<(
        u64,
        seeddesk_ui::moved_controls::MovedControls<Target, Rect, u8>,
    )>,
    pub context_menu: Option<ContextMenu>,
    /// How far a menu taller than the window is scrolled.
    pub(crate) menu_view: crate::menu::Viewport,
    /// What a [`MenuAbout::Sidebar`] menu acts on.
    sidebar_menu: Option<menu_flow::SidebarSubject>,
    /// Trash is to be emptied, after asking, once its list has arrived: the
    /// input revision that asked, so anything done since withdraws it.
    empty_trash_when_listed: Option<u64>,
    /// What a chosen menu row puts on or wants from the window's clipboard,
    /// until the window takes it ([`App::take_menu_clipboard`]).
    menu_clipboard: Option<menu_flow::MenuClipboard>,
    /// What this window last copied or cut. Where the owning window supplies
    /// the clipboard, this is only what it last put there, kept so that cut
    /// rows can be drawn as cut; pasting always reads the clipboard itself.
    pub clip: Option<Arc<Clip>>,
    text_clip: String,
    copied_paths: Option<String>,
    window_paste: Option<PasteTarget>,
    /// Directory open when Ctrl+V requested files from the window clipboard; async paste lands here
    /// even if the user navigated away meanwhile.
    window_file_paste: Option<PathBuf>,
    /// The owning window reserved cleanup before this input could export a
    /// file list. Legacy hosts retain their existing clipboard path.
    window_file_copy_admitted: bool,
    pub pointer: Option<(i32, i32)>,
    pub press: ButtonInteraction<Target>,
    /// Where the primary button went down on a list row, while that press is
    /// still both a click and the beginning of a drag out of the window.
    press_at: Option<(i32, i32)>,
    /// The modifiers that belonged to the pointer press. Selection is decided
    /// when that press is released, and a key released in between must not
    /// turn the gesture into a different kind of click.
    press_modifiers: TextFieldModifiers,
    pressed_empty_list: bool,
    /// The box being drawn over the list, from the press on its empty part.
    pub(crate) marquee: Option<marquee::Marquee>,
    marquee_allowed: bool,
    /// A drag the pointer has begun and the window's Wayland half has not yet
    /// taken up. It is taken with [`App::take_drag`] in the same turn of the
    /// loop, because starting a drag needs the press's own serial.
    drag: Option<Drag>,
    pub busy: Option<String>,
    busy_message: Option<crate::regional::OwnedMessage>,
    busy_detail: Option<String>,
    busy_parts: Vec<ui::MessagePart>,
    transfer_shown: transfer_flow::TransferShown,
    /// Whole-percentage progress when measurable; None means unmeasured (shows spinner instead of
    /// guessing a progress bar).
    pub busy_progress: Option<u8>,
    pub transfer_active: bool,
    pub transfer_cancel_requested: bool,
    pub busy_device: Option<String>,
    /// A file is being handed to whatever opens it, until the worker says how
    /// that went (`Request::Open`).
    handing_to_handler: bool,
    spinner: f64,
    /// The window this browser stands in paints its command buttons over the
    /// toolbar itself, so they are not painted under them as well.
    pub host_paints_commands: bool,
    drop_target: Option<DropTarget>,
    /// Captured (DropTarget, DropAction) at drop time; must survive drag_left while awaiting async
    /// path transfer and stay isolated from any newer hovering drag.
    dropping: Option<(DropTarget, DropAction)>,
    drop_action: DropAction,
    last_click: Option<(u32, i32, i32, Target)>,
    requests: Vec<Request>,
    pub exit: bool,
}

impl Drop for App {
    fn drop(&mut self) {
        let clip = self.clip.take();
        self.retire_listing_private_clip(clip);
        crate::owned_work::retire(self.drag.take());
        self.retire_if_listing_dialog();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WheelTarget {
    Network,
    Chooser,
    Dialog,
    Menu,
    Sidebar,
    List,
    Tabs,
}

/// A selection named by stable paths while the drawn order is rebuilt.
///
/// Rows are only positions in the current filter and sort. Paths are what let
/// every selected item, the keyboard cursor, and the range anchor follow the
/// same entries through a refresh or a change of view order.
#[derive(Default)]
struct SelectionMemory {
    paths: HashSet<PathBuf>,
    cursor: Option<PathBuf>,
    anchor: Option<PathBuf>,
    /// Whether there was a visible list in which an empty selection could
    /// have been deliberate. When an empty directory gains its first item,
    /// the old single-selection behavior still lands on that item.
    had_rows: bool,
}

/// Resolved primary-button release awaiting action: split from activation so embedded choosers
/// return double-clicked files to their host while File Explorer opens them, sharing all prior
/// click logic.
struct CompletedPress {
    target: Target,
    double: bool,
    modifiers: TextFieldModifiers,
}

impl App {
    pub fn appearance_changed(&mut self) {
        let _ = self.notice.refresh_language();
        if self.notice.descriptor() == Some(&ui::key("trash.unreadable.heading")) {
            let detail = self.trash_failure_detail();
            let _ = self.notice.reword_owned_detail(detail);
        }
        self.network.refresh_language();
        self.rebuild_devices();
        if let Some(dialog) = &mut self.dialog {
            dialog.refresh_language();
            if dialog.kind == DialogKind::NetworkClose {
                if let Some(question) = &mut self.network.close_question {
                    question.refresh_language();
                    dialog.title = question.title().into();
                    dialog.message = question.message().into();
                    dialog.settings_choices = question.choices().to_vec();
                }
            }
        }
        if !self.busy_parts.is_empty() {
            self.busy = Some(
                crate::status_line::render_parts(
                    &self.busy_parts,
                    crate::regional::preferences().language,
                )
                .expect("validated Explorer work parts"),
            );
        } else if let Some(message) = &self.busy_message {
            self.busy = Some(
                ui::MessagePart::Owned {
                    message: message.clone(),
                    detail: self.busy_detail.clone().unwrap_or_default(),
                }
                .render(crate::regional::preferences().language)
                .expect("validated Explorer work message"),
            );
        }
        self.word_transfer(self.control_now());
        for (place, role) in self.places.iter_mut().zip(&self.place_roles) {
            if let Some(key) = places::generated_name(*role) {
                place.name = ui::text(key).into();
                self.folder_tree
                    .reword(&(*role, place.path.clone()), &place.name);
            }
        }
        self.pointer_left();
        self.clamp_scroll();
    }

    #[cfg(test)]
    pub(crate) fn finish_fixture_listing(&mut self) {
        if self.in_trash() || crate::network_locations_protocol::path_needs_worker(&self.directory)
        {
            return;
        }
        self.finish_fixture_creations();
        while self.directory_loading {
            let Some(request) = self.pending_listing_request else {
                break;
            };
            self.requests.retain(|r| !matches!(r, Request::ListDirectory { owner: ListOwner::Main, request: held, .. } if *held == request));
            self.requests
                .retain(|r| !matches!(r, Request::CancelMainListing));
            let path = self.directory.clone();
            let entries = files::list(&path);
            self.directory_listed(request, path, entries);
        }
    }

    #[cfg(test)]
    fn finish_fixture_creations(&mut self) {
        let (creations, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.requests)
            .into_iter()
            .partition(|request| {
                matches!(request, Request::FileOperation(operation)
                    if matches!(*operation.request, Request::Create { .. }))
            });
        self.requests = rest;
        if creations.is_empty() {
            return;
        }
        let (send, work) = std::sync::mpsc::channel();
        for creation in creations {
            send.send(creation).expect("the fixture worker's queue");
        }
        drop(send);
        let (events, answers) = std::sync::mpsc::channel();
        crate::worker::run(&work, &move |event| events.send(event).is_ok());
        for event in answers.try_iter() {
            self.worker_event(event);
        }
    }

    #[cfg(test)]
    pub(crate) const fn fixture_navigation_pending(&self) -> bool {
        self.pending_navigation.is_some()
    }

    #[cfg(test)]
    pub(crate) fn finish_fixture_checks(&mut self) {
        let (checks, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.requests)
            .into_iter()
            .partition(|request| {
                matches!(
                    request,
                    Request::InspectNavigation { .. }
                        | Request::ReadPreview { .. }
                        | Request::InspectDestination { .. }
                        | Request::FindFreeName { .. }
                )
            });
        self.requests = rest;
        for check in checks {
            if let Ok(answer) = crate::worker::check_answer(check) {
                self.worker_event(answer);
            }
        }
    }

    /// Leave the checks this window asks waiting for a worker, as the real
    /// window does, rather than answering them as they are asked.
    #[cfg(test)]
    pub(crate) fn hold_fixture_checks(&mut self) {
        self.fixture_checks_inline = false;
    }

    #[cfg(test)]
    pub(crate) fn fixture(text: Text, home: PathBuf, start: PathBuf) -> Self {
        let mut app = Self::new(text, home, start);
        app.fixture_checks_inline = true;
        app.finish_fixture_listing();
        app.finish_fixture_places();
        app
    }

    pub fn new(text: Text, home: PathBuf, start: PathBuf) -> Self {
        let mut app = Self {
            network: crate::network::Network::default(),
            remote: crate::remote_places::State::default(),
            remote_browse: None,
            directory_loading: false,
            listing_dirty: false,
            listing_selection: None,
            pending_listing_request: None,
            pending_work: None,
            waiting_questions: std::collections::VecDeque::new(),
            busy_before_question: None,
            stopped_at_question: None,
            work_began_in: None,
            foreground_work: None,
            drop_work: None,
            holder_recovery: HolderRecovery::default(),
            file_permissions: None,
            properties: None,
            file_operation_kind: None,
            file_cancellation: None,
            file_close_waiting: None,
            file_close_receipt: None,
            listing_waiting_capacity: false,
            worker_available: true,
            listing_available: true,
            main_listing_available: true,
            listing_succeeded: false,
            deferred_coverage: files::Coverage::default(),
            shown_listing: None,
            resolving_link: None,
            pending_navigation: None,
            navigation_selection: None,
            pending_preview: None,
            look: None,
            look_step: None,
            look_confirm: look_flow::Confirm::default(),
            look_choice: None,
            tabs: tabs_flow::Tabs::default(),
            tab_reorder: seeddesk_app_widgets::reorder::Reorder::default(),
            tab_restore: None,
            checking_destination: None,
            suggested_name: None,
            #[cfg(test)]
            fixture_checks_inline: false,
            resolved_choice: None,
            file_search: None,
            search_contents: false,
            pending_search_mutation: None,
            search_available: true,
            stable_rows: crate::stable_list::StableList::default(),
            listing: listing_ui::ListingUi::default(),
            navigating: false,
            remembered: HashMap::new(),
            remembered_order: VecDeque::new(),
            showing_remembered: false,
            sidebar_scroll: ScrollView::new(),
            wheel_target: None,
            sidebar_split: SplitPane::new(
                "sidebar",
                Orientation::SideBySide,
                Kept::First,
                crate::theme::sidebar_sizes,
            ),
            divider_held_at: 0,
            origin: (0, 0),
            width: crate::theme::INITIAL_WIDTH,
            height: crate::theme::INITIAL_HEIGHT,
            text,
            zone: TimeZone::local(),
            folder_tree: crate::tree::Tree::new(Vec::new()).expect("No places yet"),
            pinned: pinned_flow::Pinned::default(),
            folder_press: None,
            pending_folder_branches: Vec::new(),
            folder_keys: false,
            places: Vec::new(),
            place_roles: Vec::new(),
            place_discovery: places::Discovery::new(home.clone()),
            stable_places: crate::stable_list::StableList::default(),
            places_line: false,
            home,
            directory: start.clone(),
            trash_items: Vec::new(),
            trash_places: trash_rows::Places::new(),
            trash_sort: None,
            trash_failure_sources: Vec::new(),
            undo_available: false,
            trash_loading: false,
            entries: Vec::new(),
            shown: Vec::new(),
            selected: None,
            selected_rows: BTreeSet::new(),
            selection_anchor: None,
            chosen_by_the_person: false,
            choices: 0,
            directory_generation: 0,
            intent_revision: 0,
            file_manager_listing: None,
            sort: Sort::default(),
            view: View::default(),
            show_hidden: false,
            directories_first: true,
            folder_sort: Sort::default(),
            column_widths: column_flow::ColumnWidths::default(),
            preferences: None,
            kinds: files::Filter::everything(),
            filter: Field::default(),
            path: Field::new(start.to_string_lossy().into_owned()),
            focus: Focus::List,
            scroll: ScrollView::new(),
            back: Vec::new(),
            forward: Vec::new(),
            volumes: Vec::new(),
            stable_devices: crate::stable_list::StableList::default(),
            device_unavailable: HashSet::new(),
            stable_trash: crate::stable_list::StableList::default(),
            trash_live: HashMap::new(),
            trash_unavailable: HashSet::new(),
            trash_menu_items: None,
            device_row_ids: crate::removable::RowIdentities::default(),
            removable: None,
            removable_epoch: None,
            removable_revision: 0,
            device_mounts: Vec::new(),
            space: None,
            pending_space: None,
            git: None,
            git_request: None,
            git_question: None,
            folders: HashMap::new(),
            measuring: HashSet::new(),
            thumbnails: preview::cache::Thumbnails::default(),
            previews: preview::cache::Cache::default(),
            making: HashMap::new(),
            generation: Arc::new(AtomicU64::new(1)),
            size_jobs: Vec::new(),
            preview_jobs: Vec::new(),
            notice: Status::new(),
            dialog: None,
            name_controls: None,
            status_controls: seeddesk_ui::moved_controls::MovedControls::default(),
            #[cfg(test)]
            control_time: None,
            context_menu: None,
            menu_view: crate::menu::Viewport::new(),
            sidebar_menu: None,
            empty_trash_when_listed: None,
            menu_clipboard: None,
            clip: None,
            text_clip: String::new(),
            copied_paths: None,
            window_paste: None,
            window_file_paste: None,
            window_file_copy_admitted: true,
            pointer: None,
            press: ButtonInteraction::new(),
            press_at: None,
            press_modifiers: TextFieldModifiers::default(),
            pressed_empty_list: false,
            marquee: None,
            marquee_allowed: true,
            drag: None,
            busy: None,
            busy_message: None,
            busy_detail: None,
            busy_parts: Vec::new(),
            transfer_shown: transfer_flow::TransferShown::default(),
            busy_progress: None,
            transfer_active: false,
            transfer_cancel_requested: false,
            busy_device: None,
            handing_to_handler: false,
            spinner: 0.0,
            host_paints_commands: false,
            drop_target: None,
            dropping: None,
            drop_action: DropAction::default(),
            last_click: None,
            requests: Vec::new(),
            exit: false,
        };
        // Home, the whole machine and the Trash are known without asking
        // anything, so the window is usable at once; the well-known
        // directories arrive from the background as they are found.
        app.show_places();
        app.discover_places();
        app.select_folder(&start);
        // Mark initial load as requested navigation so the worker's listing is not treated as an
        // unrequested refresh and held back by pointer stabilization.
        app.navigating = true;
        app.status_controls
            .observe(false, std::iter::empty(), seeddesk_ui::clock::behaviour());
        if let Some(request) = app.measure_space_request() {
            app.requests.push(request);
        }
        app.ask_git();
        app.reload();
        app
    }

    pub fn rows(&self) -> impl Iterator<Item = &Entry> {
        self.listing
            .shown
            .iter()
            .flat_map(|window| window.rows.iter().map(|row| &row.value))
            .chain(
                self.shown
                    .iter()
                    .filter_map(|index| self.entries.get(*index)),
            )
    }

    pub fn row_count(&self) -> usize {
        self.listing
            .shown
            .as_ref()
            .map_or(self.shown.len(), |window| window.summary.count as usize)
    }

    pub fn row(&self, index: usize) -> Option<&Entry> {
        if self.listing.shown.is_some() {
            return self.listing_row(index);
        }
        self.entries.get(*self.shown.get(index)?)
    }

    pub fn selection(&self) -> Option<&Entry> {
        let index = self.selected?;
        self.is_selected(index).then(|| self.row(index)).flatten()
    }

    /// Selection only when explicitly chosen by the user. Save-as must use this instead of
    /// selection() so an auto-highlighted first row in a filtered list never silently overwrites an
    /// existing file.
    #[must_use]
    pub fn chosen_selection(&self) -> Option<&Entry> {
        self.chosen_by_the_person
            .then(|| self.selection())
            .flatten()
    }

    /// Selected entries whose payload is resident, in displayed order.
    /// Complete action output is gathered on the listing worker.
    pub fn selections(&self) -> impl Iterator<Item = &Entry> {
        self.listing
            .shown
            .iter()
            .flat_map(|window| {
                window
                    .selected_sample
                    .iter()
                    .map(|(_, row)| &row.value)
                    .chain(
                        window
                            .rows
                            .iter()
                            .zip(&window.selected)
                            .filter(move |_| window.summary.selected > 3)
                            .filter_map(|(row, selected)| selected.then_some(&row.value)),
                    )
            })
            .chain(
                self.selected_rows
                    .iter()
                    .filter_map(|index| self.row(*index)),
            )
    }

    pub fn is_selected(&self, index: usize) -> bool {
        if self.listing.shown.is_some() {
            return self.listing_selected(index);
        }
        self.selected_rows.contains(&index)
    }

    pub fn selection_count(&self) -> usize {
        self.listing
            .shown
            .as_ref()
            .map_or(self.selected_rows.len(), |window| {
                window.summary.selected as usize
            })
    }

    fn single_selection(&self) -> Option<&Entry> {
        (self.selection_count() == 1)
            .then(|| self.selections().next())
            .flatten()
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.selections().map(|entry| entry.path.clone()).collect()
    }

    /// Single selected archive extracts; any other non-empty selection compresses, keeping one
    /// compact toolbar slot instead of squeezing the path bar.
    pub fn archive_action(&self) -> Option<ArchiveAction> {
        if self.projected_root()
            || self.in_trash()
            || (self.selection_count() == 0 && !self.listing_selection_pending())
        {
            return None;
        }
        if self
            .single_selection()
            .is_some_and(|entry| !entry.is_directory() && archive::is_archive(&entry.path))
        {
            Some(ArchiveAction::Extract)
        } else if self.searching() {
            None
        } else {
            Some(ArchiveAction::Compress)
        }
    }

    pub fn archive_action_enabled(&self) -> bool {
        self.busy.is_none() && self.archive_action().is_some()
    }

    pub fn archive_action_label(&self) -> &'static str {
        if self.uses_listing_model() && self.listing_selection_pending() {
            return ui::text("Archive");
        }
        match self.archive_action() {
            Some(ArchiveAction::Compress) => ui::text("Compress"),
            Some(ArchiveAction::Extract) => ui::text("Extract"),
            None => ui::text("Archive"),
        }
    }

    /// How many entries the list can show at once, which in the grid counts
    /// across the window as well as down it.
    pub fn page(&self) -> usize {
        layout::table(self).page()
    }

    pub fn columns(&self) -> usize {
        layout::table(self).across.max(1)
    }

    pub const VIEW_ACTION: WidgetSource = widget_source!(Action);

    /// Switches view mode while preserving filter, sort order, and selection.
    pub fn set_view(&mut self, view: View) {
        self.marquee = None;
        if self.view == view {
            return;
        }
        self.view = view;
        self.remember_preference(move |kept| kept.set_view(view));
        self.say_quiet_key(ui::view_description_key(view));
        self.scroll_to_selection();
    }

    /// Choose `file` once the folder it lies in, which is being read, is
    /// listed. A file whose name hides it is shown along with its kind.
    pub fn choose_when_listed(&mut self, file: &Path) {
        self.show_hidden |= file
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."));
        self.listing_selection = Some(file.to_path_buf());
    }

    pub const HIDDEN_ACTION: WidgetSource = widget_source!(Action);

    /// Toggles dot-file visibility while preserving surviving selection, filter, sort order, and
    /// scroll position.
    pub fn toggle_hidden(&mut self) {
        self.note_file_manager_input();
        let keep = self.remember_selection();
        self.show_hidden = !self.show_hidden;
        let shown = self.show_hidden;
        self.remember_preference(move |kept| kept.show_hidden = shown);
        if self.searching() {
            self.on_search_changed(true);
        } else {
            self.rebuild(keep);
        }
        self.say_quiet_key(if self.show_hidden {
            "Showing hidden files — the ones whose names start with a dot."
        } else {
            "Hiding hidden files."
        });
    }

    /// Puts directories before files, or among them by the same order.
    pub fn toggle_directories_first(&mut self) {
        self.note_file_manager_input();
        let keep = self.remember_selection();
        self.directories_first = !self.directories_first;
        let first = self.directories_first;
        self.remember_preference(move |kept| kept.directories_first = first);
        self.rebuild(keep);
        self.say_quiet_key(if first {
            "menu.directories_first.on"
        } else {
            "menu.directories_first.off"
        });
    }

    /// Show files as the person last chose to, and write down what they
    /// choose from now on. Taking up what was kept writes nothing.
    pub fn remember_preferences_in(&mut self, memory: &crate::preferences::Memory) {
        let kept = memory.recall();
        self.view = kept.view();
        self.sort = kept.sort();
        self.folder_sort = self.sort;
        self.show_hidden = kept.show_hidden;
        self.directories_first = kept.directories_first;
        self.column_widths = column_flow::ColumnWidths::kept(&kept);
        self.preferences = Some(memory.clone());
    }

    fn remember_preference(
        &self,
        change: impl FnOnce(&mut crate::preferences::Preferences) + Send + 'static,
    ) {
        if let Some(memory) = &self.preferences {
            memory.change_later(change);
        }
    }

    pub fn crumb_width(&self, name: &str) -> i32 {
        let separator = self
            .text
            .measure(CRUMB_SEPARATOR, crate::theme::text_size());
        self.text.measure(name, crate::theme::text_size()) + separator + 8
    }

    pub fn chip_width(&self, label: &str) -> i32 {
        crate::theme::small_button_width(&self.text, label)
    }

    pub fn label_button_width(&self, label: &str) -> i32 {
        crate::theme::button_width(&self.text, label)
    }

    /// Sized to the widest size there can be, a folder's mark before it, rather than to current
    /// entries, so the column's width stays fixed across directory changes.
    pub fn size_column_width(&self) -> i32 {
        let widest = |texts: &[String]| {
            texts
                .iter()
                .map(|text| self.text.measure(text, crate::theme::text_size()))
                .max()
                .unwrap_or(0)
        };
        let sizes = WIDEST_SIZES.map(files::format_size);
        let marked = [AT_LEAST, APPROXIMATELY]
            .map(|mark| sizes.each_ref().map(|size| format!("{mark}{size}")))
            .concat();
        widest(&marked) + crate::theme::role_padding() * 2
    }

    pub fn modified_column_width(&self) -> i32 {
        self.text.measure(
            &crate::regional::date_time(crate::localtime::Civil {
                year: 2026,
                month: 8,
                day: 16,
                hour: 10,
                minute: 0,
            }),
            crate::theme::text_size(),
        ) + crate::theme::role_padding() * 2
    }

    fn begin_wait(
        &mut self,
        message: impl Into<ui::Presented>,
        progress: Option<u8>,
        device: Option<&str>,
    ) {
        if self.pending_work.is_some() {
            return;
        }
        self.set_busy_owned(message);
        self.busy_progress = progress;
        self.busy_device = device.map(str::to_owned);
        if device.is_some() {
            self.spinner = 0.0;
        }
    }

    fn wait(&mut self, what: String) {
        self.begin_wait(what, None, None);
    }

    fn wait_owned(&mut self, message: impl Into<ui::Presented>) {
        self.begin_wait(message, None, None);
    }

    fn wait_for_owned(&mut self, device: &str, message: impl Into<ui::Presented>) {
        self.begin_wait(message, None, Some(device));
    }

    fn wait_measured_owned(&mut self, message: impl Into<ui::Presented>) {
        self.begin_wait(message, Some(0), None);
    }

    fn set_busy_owned(&mut self, message: impl Into<ui::Presented>) {
        let message = message.into();
        self.busy = Some(message.text);
        self.busy_message = message.message;
        self.busy_detail = message.detail;
        self.busy_parts = message.parts;
    }

    fn clear_busy_fields(&mut self) {
        self.busy_message = None;
        self.busy_detail = None;
        self.busy_parts.clear();
        self.transfer_shown = transfer_flow::TransferShown::default();
        self.busy = None;
        self.busy_progress = None;
        self.busy_device = None;
    }

    fn say_owned(&mut self, message: impl Into<ui::Presented>, tone: Tone) -> Result<(), String> {
        let message = message.into();
        if !message.parts.is_empty() {
            return self.notice.say_parts(message.parts, tone);
        }
        if let Some(source) = message.message {
            self.notice
                .say_owned_with_detail(source, tone, message.detail.unwrap_or_default())
        } else {
            self.notice.say(Words::new(message.text, tone));
            Ok(())
        }
    }

    fn say_owned_with_detail(
        &mut self,
        message: impl Into<ui::Presented>,
        tone: Tone,
        detail: String,
    ) -> Result<(), String> {
        let mut message = message.into();
        if !message.parts.is_empty() {
            if !detail.is_empty() {
                message.parts.push(ui::MessagePart::Raw(detail));
            }
            return self.say_owned(message, tone);
        }
        message.detail = Some(
            message
                .detail
                .map_or_else(|| detail.clone(), |first| format!("{first}\n{detail}")),
        );
        self.say_owned(message, tone)
    }

    pub(super) fn say_quiet(&mut self, message: impl Into<ui::Presented>) {
        self.say_owned(message, Tone::Quiet)
            .expect("validated Explorer notice");
    }

    pub(super) fn say_trouble(&mut self, message: impl Into<ui::Presented>) {
        self.say_owned(message, Tone::Trouble)
            .expect("validated Explorer notice");
    }

    pub(super) fn say_success(&mut self, message: impl Into<ui::Presented>) {
        self.say_owned(message, Tone::Success)
            .expect("validated Explorer notice");
    }

    pub(super) fn say_quiet_key(&mut self, key: &'static str) {
        self.say_quiet(ui::key(key));
    }

    pub(super) fn say_trouble_key(&mut self, key: &'static str) {
        self.say_trouble(ui::key(key));
    }

    pub(super) fn say_trouble_detail(&mut self, message: impl Into<ui::Presented>, detail: String) {
        self.say_owned_with_detail(message, Tone::Trouble, detail)
            .expect("validated Explorer notice");
    }

    fn stop_waiting(&mut self) {
        self.handing_to_handler = false;
        self.transfer_active = false;
        self.transfer_cancel_requested = false;
        self.clear_busy_fields();
    }

    /// Whether a waiting mark is on screen. Reading a folder, and work with a
    /// percentage of its own, show none.
    #[must_use]
    pub fn spinning(&self) -> bool {
        !crate::paint::spinners(self).is_empty()
    }

    /// True while reading/drawing/searching or launching a file handler, so footage recordings wait
    /// from the instant a file is opened before the desktop replies.
    pub fn recording_waits(&self) -> bool {
        self.trash_loading
            || self.directory_loading
            || self.listing_working()
            || self.search_walking()
            || self.handing_to_handler
    }

    /// Updates progress; drops late percentages arriving after busy cleared so a finished status
    /// never shows a stale progress meter.
    pub fn progressed(&mut self, percent: u8) -> bool {
        if self.busy.is_none() {
            return false;
        }
        let percent = percent.min(100);
        if self.busy_progress == Some(percent) {
            return false;
        }
        self.busy_progress = Some(percent);
        true
    }

    fn settle_network_rows(&mut self) -> bool {
        let places = layout::compute(self).sidebar.content;
        self.settle_network_rows_in(places)
    }

    fn settle_network_rows_in(&mut self, places: Rect) -> bool {
        let area = if self.network.panel_open() {
            crate::network::panel(self)
        } else {
            places
        };
        let over = self
            .pointer
            .is_some_and(|(x, y)| area.holds(f64::from(x), f64::from(y)));
        self.network.pointer(over)
    }

    /// Turn every waiting mark to `phase`, in turns.
    pub fn turn_spinner(&mut self, phase: f64) {
        self.spinner = phase.rem_euclid(1.0);
    }

    #[cfg(test)]
    pub fn advance_spinner(&mut self) {
        let now = self.control_now();
        self.status_controls.expire(now);
        self.turn_spinner(self.spinner + 1.0 / 40.0);
        if let Some((_, guard)) = &mut self.name_controls {
            guard.expire(now);
        }
    }

    fn sidebar_pointed_at(&self) -> bool {
        let area = layout::compute(self).sidebar.area;
        self.pointer
            .is_some_and(|(x, y)| area.holds(f64::from(x), f64::from(y)))
    }

    fn settle_device_rows(&mut self) -> bool {
        let over = self.sidebar_pointed_at();
        self.settle_sidebar_rows(over)
    }

    /// `over` is whether the pointer is in the sidebar.
    fn settle_sidebar_rows(&mut self, over: bool) -> bool {
        let remote = self.remote.settle(over) | self.settle_places(over) | self.settle_pins(over);
        if let Some(read) = self.stable_devices.pointer(over) {
            return self.apply_device_rows(read) || remote;
        }
        remote
    }

    fn cancel_press(&mut self) -> bool {
        self.marquee = None;
        let canceled = self.press.cancel();
        self.folder_press = None;
        self.stable_devices.release();
        self.stable_places.release();
        self.release_pins();
        self.remote.release();
        self.stable_trash.release();
        self.settle_device_rows() | (self.in_trash() && self.settle_file_rows()) | canceled
    }

    fn device_press_key(&self, target: Target) -> Option<DeviceRowKey> {
        if let Target::Transfer(index)
        | Target::TransferImport(index)
        | Target::TransferDisconnect(index) = target
        {
            return self.remote.row_id(index).map(DeviceRowKey::Transfer);
        }
        let index = match target {
            Target::Volume(index)
            | Target::VolumeAction(index)
            | Target::VolumeSecondary(index) => index,
            _ => return None,
        };
        let row = self.volumes.get(index)?;
        self.device_key(row)
    }

    fn device_key(&self, row: &Volume) -> Option<DeviceRowKey> {
        self.device_row_ids.get(row).map(DeviceRowKey::Managed)
    }

    fn latest_device_rows(&self) -> &[Volume] {
        self.stable_devices
            .pending()
            .map_or(self.volumes.as_slice(), Vec::as_slice)
    }

    /// Status follows the live identity even while its old operation is held.
    pub(crate) fn live_device_row(&self, shown: &Volume) -> Option<&Volume> {
        self.latest_device_rows().iter().find(|live| {
            live.whole_drive == shown.whole_drive
                && shown.attachment.is_some()
                && live.attachment == shown.attachment
        })
    }

    /// A held row retains geometry, but loses authority as soon as its current
    /// attachment, mount or offered operation is no longer there.
    pub(crate) fn device_row_available(&self, shown: &Volume) -> bool {
        if self
            .device_key(shown)
            .is_some_and(|key| self.device_unavailable.contains(&key))
        {
            return false;
        }
        self.latest_device_rows().iter().any(|live| {
            live.whole_drive == shown.whole_drive
                && live.removal == shown.removal
                && live.carries_the_system == shown.carries_the_system
                && live.activity == shown.activity
                && shown.attachment.is_some()
                && live.attachment == shown.attachment
                && live.state == shown.state
                && live.open_path() == shown.open_path()
        })
    }

    fn settle_file_rows(&mut self) -> bool {
        if self.renaming() {
            return false;
        }
        let body = layout::compute(self).list.body;
        self.settle_file_rows_in(body)
    }

    fn settle_file_rows_in(&mut self, body: Rect) -> bool {
        if self.renaming() {
            return false;
        }
        let over = self
            .pointer
            .is_some_and(|(x, y)| body.holds(f64::from(x), f64::from(y)));
        if self.listing.shown.is_some() {
            self.stable_rows.pointer(over);
            return self.settle_listing_model();
        }
        if self.in_trash() {
            if self.context_menu.is_none() {
                self.trash_menu_items = None;
            }
            let protected = over || self.context_menu.is_some();
            if let Some(listing) = self.stable_trash.pointer(protected) {
                self.display_trash_listing(listing);
                return true;
            }
            return false;
        }
        if let Some(entries) = self.stable_rows.pointer(over) {
            if !self.searching() {
                // Rows held back under the pointer keep what their reading
                // said about the directory; settling them never makes a
                // partial reading complete.
                let coverage = std::mem::take(&mut self.deferred_coverage);
                self.apply_listing(
                    self.directory.clone(),
                    Ok(files::Listing { entries, coverage }),
                );
            }
            true
        } else {
            false
        }
    }

    pub fn spinner_phase(&self) -> f64 {
        self.spinner
    }

    /// Guards against starting a second operation while one is active so it cannot act on stale
    /// pre-mutation state.
    fn working(&mut self) -> bool {
        self.work_in_progress()
    }

    fn work_in_progress(&mut self) -> bool {
        if self.busy.is_some() || self.pending_work.is_some() {
            self.say_quiet_key("One thing at a time — this is still working.");
            return true;
        }
        false
    }

    pub fn folder_style(&self) -> crate::tree::Style {
        crate::tree::Style {
            height: crate::theme::sidebar_row_height(),
            ..Default::default()
        }
    }
    fn folder_event(&mut self, event: crate::tree::Event<(usize, PathBuf)>) -> bool {
        match event {
            crate::tree::Event::None => {}
            crate::tree::Event::Load(key) => {
                let request = allocate_listing_request();
                self.pending_folder_branches.push((request, key.clone()));
                self.ask(Request::ListDirectory {
                    owner: crate::app::ListOwner::Tree,
                    request,
                    path: key.1,
                });
            }
            crate::tree::Event::Selected(key) | crate::tree::Event::Activated(key) => {
                self.go(&key.1)
            }
            _ => {}
        }
        let sidebar = layout::compute(self).sidebar;
        if let Some(index) = self.folder_tree.navigation_index() {
            let heading = crate::theme::sidebar_heading_height().max(0) as u64;
            let old = self.sidebar_scroll.offset() as u64;
            let tree_offset = old.saturating_sub(heading);
            let viewport =
                sidebar.content.height - i32::try_from(heading.saturating_sub(old)).unwrap_or(0);
            match self
                .folder_tree
                .reveal_row(index, tree_offset, viewport, &self.folder_style())
            {
                Ok(top) => {
                    let top = if top == tree_offset {
                        old
                    } else {
                        top + heading
                    };
                    self.sidebar_scroll.set(
                        usize::try_from(top).unwrap_or(usize::MAX),
                        layout::sidebar_extent(self),
                    );
                }
                Err(error) => self.notice.say(Words::trouble(error)),
            }
        }
        self.sidebar_scroll.clamp(layout::sidebar_extent(self));
        true
    }
    pub fn take_requests(&mut self) -> Vec<Request> {
        // However the dialog before it closed, a question the worker waits on is never left out
        // of sight.
        self.raise_waiting_question();
        self.requests.extend(
            std::mem::take(&mut self.network.owned_requests)
                .into_iter()
                .map(Request::NetworkOwned),
        );
        for request in std::mem::take(&mut self.network.requests) {
            self.requests.push(Request::Network(request));
        }
        if let Some(path) = self.network.terminal.take() {
            self.requests
                .push(Request::OpenSeedTerm { directory: path });
        }
        std::mem::take(&mut self.requests)
    }

    /// Queue something for the browser's threads that the file panel around
    /// it asked for itself, for the window that carries out both to take
    /// with the browser's own ([`crate::chooser::Chooser::in_window`]).
    pub(crate) fn queue_request(&mut self, request: Request) {
        let request = match request {
            Request::Space { path } => {
                if path != self.directory {
                    return;
                }
                let Some(request) = self.measure_space_request() else {
                    return;
                };
                request
            }
            request => request,
        };
        self.requests.push(request);
    }

    pub fn network_received(
        &mut self,
        reply: Result<crate::network_locations_protocol::Reply, String>,
    ) {
        self.settle_network_rows();
        self.network.received(reply.clone());
        self.open_network_reply(&reply);
        self.poll_network_close();
    }

    /// A location already connected opens from what this window knows of it;
    /// the folder itself is still looked at before the window goes there.
    fn open_network_location(&mut self, index: usize) {
        self.network.open(index);
        if self.network.navigation_authorized() {
            let known = crate::network_locations_protocol::Reply {
                connections: self.network.connections.clone(),
                ..Default::default()
            };
            self.open_network_reply(&Ok(known));
            self.network.look_again();
        }
    }

    fn open_network_reply(
        &mut self,
        reply: &Result<crate::network_locations_protocol::Reply, String>,
    ) {
        let open_path = self
            .network
            .open_when_connected
            .as_ref()
            .filter(|_| self.network.navigation_authorized())
            .and_then(|id| {
                reply
                    .as_ref()
                    .ok()?
                    .connections
                    .iter()
                    .find(|connection| {
                        &connection.location.id == id
                            && connection.state
                                == crate::network_locations_protocol::State::Connected
                    })
                    .cloned()
            });
        if let Some(connection) = open_path {
            let opened = if connection.location.transport()
                == crate::network_locations_protocol::Transport::Sshfs
            {
                self.go(&connection.local_path);
                true
            } else {
                connection
                    .native
                    .as_ref()
                    .filter(|native| native.failure.is_none())
                    .and_then(|native| native.mount.as_ref())
                    .filter(|mount| {
                        matches!(mount.readiness, crate::gvfs_protocol::Readiness::Ready)
                            && mount.capabilities.native_list
                            && mount.capabilities.native_pull
                    })
                    .is_some_and(|mount| {
                        let place = crate::remote_places::Place::of(mount);
                        self.remote
                            .place_for(&place.root, Some(&mount.handle))
                            .is_some_and(|current| {
                                current.mount == *mount
                                    && self
                                        .network
                                        .native_navigation_authorized(&connection, &current.mount)
                                    && self.open_remote_mount(&mount.handle, &place.root)
                            })
                    })
            };
            if opened {
                self.network.cancel_connection();
                self.network.close_panel();
            }
        }
    }

    pub fn network_owned_received(
        &mut self,
        identity: crate::network::SubmissionId,
        reply: Result<crate::network_locations_protocol::Reply, String>,
    ) {
        self.settle_network_rows();
        if !self.network.received_owned(identity, reply.clone()) {
            return;
        }
        self.observe_network_retry();
        self.open_network_reply(&reply);
        self.poll_network_close();
    }

    /// Closing waits for admitted writes without waiting on the window thread.
    pub fn request_network_close(&mut self) -> bool {
        self.network.cancel_connection();
        if !self.network.saving() && !self.network.unsaved() {
            return true;
        }
        self.network.closing = true;
        self.poll_network_close();
        false
    }

    pub(super) fn status_bar_controls(&self) -> [(Target, Rect); 2] {
        let status = layout::compute(self).status;
        [
            (Target::NetworkRetry, status.retry),
            (Target::CancelTransfer, status.cancel),
        ]
    }

    fn observe_network_retry(&mut self) {
        let controls = self
            .status_bar_controls()
            .into_iter()
            .filter(|(_, rect)| !rect.is_empty());
        self.status_controls.observe(
            self.network.hidden_failure().is_some(),
            controls,
            self.control_now(),
        );
    }
    pub(crate) fn control_now(&self) -> std::time::Instant {
        #[cfg(test)]
        if let Some(now) = self.control_time {
            return now;
        }
        seeddesk_ui::clock::behaviour()
    }
    #[cfg(test)]
    pub(crate) fn set_control_clock_for_test(&mut self, now: std::time::Instant) {
        self.control_time = Some(now);
    }
    pub fn network_retry_enabled(&self) -> bool {
        self.network.hidden_failure().is_some()
            && self
                .status_controls
                .enabled(&Target::NetworkRetry, self.control_now())
    }
    pub fn file_operation_cancellable(&self) -> bool {
        self.file_operation_pending()
            && self.transfer_active
            && (self.remote.import_request.is_none()
                || self.remote.last_import.as_ref().is_none_or(|status| {
                    !status.published
                        && !matches!(
                            status.state,
                            crate::gvfs_protocol::ImportState::Finishing
                                | crate::gvfs_protocol::ImportState::Complete
                        )
                }))
            && !self.transfer_cancel_requested
    }
    pub(crate) fn cancel_transfer_enabled(&self) -> bool {
        self.file_operation_cancellable()
            && self
                .status_controls
                .enabled(&Target::CancelTransfer, self.control_now())
    }
    pub fn status_wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        self.status_controls
            .wait(now)
            .into_iter()
            .chain(self.notice.wait(now))
            .chain(
                self.name_controls
                    .as_ref()
                    .filter(|(owner, _)| {
                        self.dialog
                            .as_ref()
                            .is_some_and(|dialog| dialog.identity == *owner)
                    })
                    .and_then(|(_, guard)| guard.next_deadline())
                    .map(|deadline| deadline.saturating_duration_since(now)),
            )
            .chain(match &self.pending_work {
                Some(PendingWork::RemoteDiscover { deadline, .. }) => {
                    Some(deadline.saturating_duration_since(now))
                }
                _ => None,
            })
            .chain(self.search_debounce_wait(now))
            .chain(self.transfer_wait(now))
            .chain(self.marquee_wait(now))
            .min()
    }
    pub fn expire_status_controls(&mut self, now: std::time::Instant) -> bool {
        #[cfg(test)]
        if self.control_time.is_some() {
            self.control_time = Some(now);
        }
        let changed = self.status_controls.expire(now) | self.notice.tick(now);
        let name_changed = self
            .name_controls
            .as_mut()
            .is_some_and(|(_, guard)| guard.expire(now));
        let search_changed = self.poll_search_debounce(now);
        let transfer_changed = self.expire_transfer(now);
        changed
            | name_changed
            | search_changed
            | transfer_changed
            | self.expire_remote_recovery(now)
    }

    /// Keep the existing close question above the suspended network editor.
    pub fn poll_network_close(&mut self) -> bool {
        if !self.network.closing || self.network.saving() {
            return false;
        }
        if !self.network.unsaved() {
            self.network.closing = false;
            self.network.close_saving = false;
            if self
                .dialog
                .as_ref()
                .is_some_and(|dialog| dialog.kind == DialogKind::NetworkClose)
            {
                self.dialog = None;
            }
            self.exit = true;
            return true;
        }
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.kind == DialogKind::NetworkClose)
        {
            if self.network.close_saving {
                if self.network.error.is_empty() {
                    self.network.save_for_close();
                    if self.network.saving() {
                        return true;
                    }
                }
                self.network.close_saving = false;
                self.dialog.as_mut().unwrap().waiting = false;
                self.set_dialog_complaint(
                    (!self.network.error.is_empty()).then(|| self.network.error_presentation()),
                );
            }
            return false;
        }
        if self.dialog.is_some() {
            return false;
        }
        self.network.suspend();
        let question = crate::document::Question::save_settings(
            ui::text("the network location settings"),
            ui::text("the window closes"),
        );
        let mut dialog = Dialog::new(
            DialogKind::NetworkClose,
            question.title(),
            question.message(),
        )
        .confirming(ui::key("Save"))
        .with_alternative(ui::key("Don't save"))
        .cancelling(ui::key("Cancel"));
        dialog.settings_choices = question.choices().to_vec();
        dialog.settings_focused = Some(question.focused());
        self.network.close_question = Some(question);
        // The complaint keeps its source so a later language change
        // rewords it with the rest of the question.
        dialog.set_complaint(
            (!self.network.error.is_empty()).then(|| self.network.error_presentation()),
        );
        self.dialog = Some(dialog);
        true
    }

    /// Accept only the reply to the listing this view still owns. The path
    /// alone cannot distinguish leaving a directory and returning to it.
    pub const fn listing_identity(&self) -> Option<u64> {
        self.pending_listing_request
    }

    /// Visit generation: increments on every directory entry (including re-entering the same path)
    /// and stays fixed across refreshes so selections stay bound to the visit.
    pub(crate) const fn directory_generation(&self) -> u64 {
        self.directory_generation
    }

    pub fn directory_listed(
        &mut self,
        request: u64,
        path: PathBuf,
        entries: Result<Vec<Entry>, String>,
    ) {
        self.directory_read(request, path, entries.map(files::Listing::from));
    }

    pub fn directory_read(
        &mut self,
        request: u64,
        path: PathBuf,
        listing: Result<files::Listing, String>,
    ) {
        if let Some(index) = self
            .pending_folder_branches
            .iter()
            .position(|(token, _)| *token == request)
        {
            let (_, key) = self.pending_folder_branches.remove(index);
            if path != key.1 {
                let _ = self.folder_tree.complete(
                    &key,
                    Err("The folder reader answered for another folder".into()),
                );
                return;
            }
            // A branch read only in part is never shown as a complete empty
            // one: with no readable folder in it, it says why and can be
            // opened again to retry.
            let children = listing.and_then(|listing| {
                let problems = listing.problems();
                let children = listing
                    .entries
                    .into_iter()
                    .filter(|e| e.is_directory() && !e.hidden())
                    .map(|e| crate::tree::Node::lazy((key.0, e.path), e.name))
                    .collect::<Vec<_>>();
                match problems {
                    Some(problems) if children.is_empty() => Err(problems),
                    _ => Ok(children),
                }
            });
            if let Err(error) = self.folder_tree.complete(&key, children) {
                self.notice.say(Words::trouble(error));
            }
            self.sidebar_scroll.clamp(layout::sidebar_extent(self));
            return;
        }

        if self.pending_listing_request != Some(request)
            || !self.directory_loading
            || path != self.directory
        {
            return;
        }
        let result = listing.as_ref().map(|_| ()).map_err(Clone::clone);
        if listing.is_ok() {
            self.shown_listing = Some(request);
        }
        self.pending_listing_request = None;
        self.listing_waiting_capacity = false;
        let dirty = std::mem::take(&mut self.listing_dirty);
        let selection = dirty.then(|| self.listing_selection.take()).flatten();
        self.apply_listing(path, listing);
        self.file_manager_listing = Some((request, result));
        if dirty {
            self.listing_selection = selection;
            self.reload();
        }
    }

    #[cfg(test)]
    fn apply_directory_listing(&mut self, path: PathBuf, entries: Result<Vec<Entry>, String>) {
        self.apply_listing(path, entries.map(files::Listing::from));
    }

    fn apply_listing(&mut self, path: PathBuf, listing: Result<files::Listing, String>) {
        if self.searching() {
            return;
        }
        if path != self.directory {
            return;
        }
        self.directory_loading = false;
        self.listing_succeeded = listing.as_ref().is_ok_and(files::Listing::complete);
        // A listing this window's own navigation asked for is not a change
        // arriving under somebody's hand: it is the directory they asked to
        // see. A background refresh retains the usable rows under the pointer.
        let asked_for = std::mem::take(&mut self.navigating);
        let provisional = std::mem::take(&mut self.showing_remembered);
        let (entries, problems) = match listing {
            Ok(listing) => {
                let problems = listing.problems();
                let coverage = listing.coverage.clone();
                let mut entries = self.retain_unread(listing);
                for entry in &mut entries {
                    entry.total = self.folders.get(&entry.path).map(|measured| measured.bytes);
                }
                if !asked_for && !provisional {
                    self.deferred_coverage = coverage;
                    let Some(entries) = self.stable_rows.offer(entries) else {
                        return;
                    };
                    (entries, problems)
                } else {
                    (entries, problems)
                }
            }
            Err(reason) => {
                self.listing_selection = None;
                self.stable_rows.discard_pending();
                self.forget_listing(&path);
                self.say_trouble_detail(
                    ui::key("Directory unreadable. The last read is still shown."),
                    reason,
                );
                return;
            }
        };
        let before = self
            .rows()
            .map(|entry| (entry.path.clone(), entry.kind, entry.executable))
            .collect::<Vec<_>>();
        let menu = self.menu_subject();
        let keep = self.remember_selection();
        match &problems {
            // A partial reading is never remembered as the directory, nor
            // left to stand in for a complete one remembered earlier.
            Some(problems) => {
                self.forget_listing(&path);
                self.say_trouble_detail(
                    ui::key("Not everything in this directory could be read. What could be read is shown; refresh to try again."),
                    problems.clone(),
                );
            }
            None => self.remember_listing(&path, &entries),
        }
        self.entries = entries;
        self.rebuild_after_refresh(keep);
        if asked_for && self.selected.is_none() && !self.shown.is_empty() {
            self.land_on(0);
        }
        let after = self
            .rows()
            .map(|entry| (entry.path.clone(), entry.kind, entry.executable))
            .collect::<Vec<_>>();
        if before != after {
            self.cancel_press();
            self.let_go_of_scrollbars();
            self.keep_menu(menu);
            self.last_click = None;
            self.drop_target = None;
        }
        if let Some(path) = self.listing_selection.take() {
            if let Some(index) = self
                .shown
                .iter()
                .position(|index| self.entries[*index].path == path)
            {
                let revision = self.intent_revision;
                self.select(index);
                self.intent_revision = revision;
            }
        }
        self.restore_tab_view();
    }

    /// Applies deferred symlink target facts for shown_listing while keeping row order stable under
    /// a held press or hovered pointer; returns whether UI changed.
    pub fn link_facts(&mut self, request: u64, facts: Entry) -> bool {
        if self.shown_listing != Some(request)
            || self.searching()
            || facts.path.parent() != Some(self.directory.as_path())
        {
            return false;
        }
        let merge = |entries: &mut [Entry]| {
            let mut changed = false;
            for entry in entries.iter_mut() {
                if entry.path == facts.path && entry.link && entry.facts == files::Facts::Pending {
                    *entry = Entry {
                        name: entry.name.clone(),
                        total: entry.total,
                        ..facts.clone()
                    };
                    changed = true;
                }
            }
            changed
        };
        let mut entries = self.stable_rows.pending().unwrap_or(&self.entries).clone();
        if !merge(&mut entries) {
            return false;
        }
        if let Some(remembered) = self.remembered.get_mut(&self.directory) {
            merge(remembered);
        }
        if let Some(entries) = self.stable_rows.offer(entries) {
            let keep = self.remember_selection();
            self.entries = entries;
            self.rebuild_after_refresh(keep);
        }
        true
    }

    /// Ask what one link leads to before opening it, or before answering a
    /// file question with it when `for_choice`. Only the newest such question
    /// is answered.
    pub(crate) fn resolve_link(&mut self, entry: &Entry, for_choice: bool) {
        let request = allocate_listing_request();
        self.resolving_link = Some((request, entry.path.clone(), for_choice));
        self.say_quiet(ui::owned(
            "Checking where {name} leads…",
            &[("name", &entry.name.to_string())],
        ));
        self.ask(Request::ResolveLink {
            request,
            path: entry.path.clone(),
        });
    }

    pub(crate) fn take_resolved_choice(&mut self) -> Option<PathBuf> {
        self.resolved_choice.take()
    }

    /// The link somebody opened has been looked at. It opens as what it
    /// leads to, provided the window still shows its folder and nothing else
    /// has been opened since. Answers whether the window looks different.
    pub fn link_resolved(&mut self, request: u64, entry: Entry) -> bool {
        let Some(for_choice) = self
            .resolving_link
            .as_ref()
            .filter(|(asked, path, _)| *asked == request && *path == entry.path)
            .map(|(_, _, for_choice)| *for_choice)
        else {
            return false;
        };
        self.resolving_link = None;
        if let Some(shown) = self.shown_listing {
            self.link_facts(shown, entry.clone());
        }
        let in_scope = if let Some(search) = &self.file_search {
            entry.path.starts_with(&search.root)
        } else {
            entry.path.parent() == Some(self.directory.as_path())
        };
        if !in_scope {
            return true;
        }
        if self.searching() && entry.facts_known() {
            self.mutate_search_results(Vec::new(), vec![(entry.path.clone(), entry.clone())]);
        }
        if !entry.facts_known() {
            self.refuse_unverified_entry(&entry);
        } else if entry.is_directory() || !for_choice {
            self.open_entry(entry);
        } else if self.remote_readable_path(&entry.path) {
            self.resolved_choice = Some(entry.path);
        }
        true
    }

    /// The rows one reading leaves standing. When the directory would not
    /// hand over every name, a row shown before whose name was not read again
    /// is not proven gone: it stays, saying it could not be read again.
    fn retain_unread(&self, listing: files::Listing) -> Vec<Entry> {
        let files::Listing {
            mut entries,
            coverage,
        } = listing;
        if coverage.skipped == 0 {
            return entries;
        }
        let read = entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<HashSet<_>>();
        let before = self.stable_rows.pending().unwrap_or(&self.entries);
        entries.extend(
            before
                .iter()
                .filter(|entry| entry.path.parent() == Some(self.directory.as_path()))
                .filter(|entry| !read.contains(&entry.path))
                .map(|entry| Entry {
                    facts: files::Facts::Unreadable(
                        ui::text("This entry could not be read again.").into(),
                    ),
                    ..entry.clone()
                }),
        );
        entries
    }

    /// True while directory or Trash listing is in flight so empty-directory placeholders are not
    /// shown before loading finishes.
    pub const fn reading_directory(&self) -> bool {
        self.directory_loading || self.trash_loading
    }

    /// Whether nothing of the open folder has been read yet, so that an empty
    /// list says it is being read rather than that the folder is empty. Read
    /// again later, it keeps saying what it said.
    pub(crate) fn unread(&self) -> bool {
        self.navigating || !self.in_trash() && self.shown_listing.is_none()
    }

    /// True while displaying cached entries before the disk/remote read returns; rows remain
    /// interactive while the UI warns they may be stale.
    pub const fn showing_remembered(&self) -> bool {
        self.showing_remembered
    }

    fn remember_listing(&mut self, path: &Path, entries: &[Entry]) {
        if entries.len() > REMEMBERED_ENTRY_LIMIT {
            self.forget_listing(path);
            return;
        }
        if self
            .remembered
            .insert(path.to_path_buf(), entries.to_vec())
            .is_none()
        {
            self.remembered_order.push_back(path.to_path_buf());
        } else {
            // Remembering a directory again makes it the newest, so the one
            // being walked in and out of is not the one that is dropped.
            self.remembered_order.retain(|kept| kept != path);
            self.remembered_order.push_back(path.to_path_buf());
        }
        self.forget_remembered_model(path);
        self.trim_remembered_listings();
    }

    fn trim_remembered_listings(&mut self) {
        let mut held: usize = self
            .remembered
            .values()
            .map(|entries| entries.len())
            .sum::<usize>()
            + self.remembered_model_entries();
        while self.remembered_order.len() > REMEMBERED_DIRECTORIES || held > REMEMBERED_ENTRIES {
            let Some(oldest) = self.remembered_order.pop_front() else {
                break;
            };
            held -= self
                .remembered
                .remove(&oldest)
                .map_or(0, |entries| entries.len());
            held -= self.forget_remembered_model(&oldest).unwrap_or(0);
        }
    }

    fn forget_listing(&mut self, path: &Path) {
        let legacy = self.remembered.remove(path).is_some();
        let model = self.forget_remembered_model(path).is_some();
        if legacy || model {
            self.remembered_order.retain(|kept| kept != path);
        }
    }

    pub fn generation(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.generation)
    }

    /// Bumps generation so background directory-size walks and preview jobs for the previous
    /// directory abort cooperatively.
    fn move_on(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.pending_space = None;
        self.measuring.clear();
        self.making.clear();
        self.size_jobs.clear();
        self.preview_jobs.clear();
        self.abandon_loading_look();
    }

    /// Queues previews and folder-size walks only for currently visible rows so huge directories
    /// stay cheap until scrolled.
    pub fn queue_visible_work(&mut self) {
        self.service_listing_model();
        if self.projected_root() {
            // Native folder totals cannot be certified by FUSE traversal.
            // Native-only backends also cannot feed filesystem previews.
            if !self.remote_readable_path(&self.directory) {
                return;
            }
        }
        let generation = self.generation.load(Ordering::Relaxed);
        // Taken out while the rows are read, which are this window's as well.
        let mut previews = std::mem::take(&mut self.previews);
        let mut making = std::mem::take(&mut self.making);
        let mut measuring = std::mem::take(&mut self.measuring);
        let (mut preview_jobs, mut size_jobs) = (Vec::new(), Vec::new());
        previews.look_again();
        let rows: &Self = self;
        let measured = !(rows.searching() || rows.bounded_sizes() || rows.projected_root());
        let whole = rows.view != View::List;
        for entry in layout::table(rows)
            .drawn()
            .filter_map(|index| rows.row(index))
        {
            if entry.kind == files::Kind::Directory {
                // A walk that was abandoned half way left a number behind and
                // no answer, so what is asked about again is anything without
                // a finished measurement.
                if measured
                    && !rows
                        .folders
                        .get(&entry.path)
                        .is_some_and(|measured| measured.done)
                    && measuring.insert(entry.path.clone())
                {
                    size_jobs.push(sizes::Job {
                        path: entry.path.clone(),
                        generation,
                    });
                }
                continue;
            }
            if entry.kind != files::Kind::File {
                continue;
            }
            let file = Drawn(entry);
            if previews.show(&file, whole)
                || making
                    .get(&file as &dyn Stamped)
                    .is_some_and(|asked| *asked || !whole)
            {
                continue;
            }
            let stamp = Stamp::of(entry);
            making.insert(stamp.clone(), whole);
            preview_jobs.push(preview::Job {
                stamp,
                generation,
                look: None,
                whole,
            });
        }
        self.previews = previews;
        self.making = making;
        self.measuring = measuring;
        self.preview_jobs.append(&mut preview_jobs);
        self.size_jobs.append(&mut size_jobs);
    }

    /// Hand the preview threads what has come into view, and take back what
    /// was scrolled past before they came to it, to be asked for again when
    /// it is scrolled back to.
    pub fn admit_visible_previews(&mut self, frontier: &preview::Frontier) {
        let jobs = std::mem::take(&mut self.preview_jobs);
        let dropped = if self.making.is_empty() {
            frontier.show(jobs, |_| false)
        } else {
            let shown: HashSet<&Path> = layout::table(self)
                .drawn()
                .filter_map(|index| self.row(index))
                .map(|entry| entry.path.as_path())
                .collect();
            frontier.show(jobs, |job| {
                shown.contains(job.stamp.path.as_path())
                    && self.making.get(&job.stamp) == Some(&job.whole)
            })
        };
        for job in dropped {
            // Asked for since as a tile, it is still on its way.
            if self.making.get(&job.stamp) == Some(&job.whole) {
                self.making.remove(&job.stamp);
            }
        }
    }

    pub fn take_size_jobs(&mut self) -> Vec<sizes::Job> {
        std::mem::take(&mut self.size_jobs)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn take_preview_jobs(&mut self) -> Vec<preview::Job> {
        std::mem::take(&mut self.preview_jobs)
    }

    pub fn folder_size(&self, path: &Path) -> Option<&Measured> {
        self.folders.get(path)
    }

    pub fn measuring(&self, path: &Path) -> bool {
        self.measuring.contains(path)
    }

    pub fn measured(&mut self, measured: Measured) -> bool {
        if self.uses_listing_model() {
            return false;
        }
        if self.searching() {
            return false;
        }
        if measured.generation != self.generation.load(Ordering::Relaxed) {
            return false;
        }
        if measured.done {
            self.measuring.remove(&measured.path);
        }
        let bytes = measured.bytes;
        let path = measured.path.clone();
        if self.folders.get(&path) == Some(&measured) {
            return false;
        }
        self.folders.insert(path.clone(), measured);
        // The size a row draws and the size the order is worked out from are
        // the same number, so a list ordered by size follows the measurements
        // in as they arrive.
        let mut entries = self.stable_rows.pending().unwrap_or(&self.entries).clone();
        let mut changed = false;
        for entry in &mut entries {
            if entry.path == path {
                entry.total = Some(bytes);
                changed = true;
            }
        }
        if changed {
            if self.sort.column == Column::Size {
                if let Some(entries) = self.stable_rows.offer(entries) {
                    let keep = self.remember_selection();
                    self.entries = entries;
                    self.rebuild_after_refresh(keep);
                }
            } else {
                for entry in &mut self.entries {
                    if entry.path == path {
                        entry.total = Some(bytes);
                    }
                }
                if let Some(pending) = self.stable_rows.pending_mut() {
                    *pending = entries;
                }
            }
        }
        true
    }

    pub fn preview_of(&self, entry: &Entry) -> Option<&Preview> {
        self.previews.get(&Drawn(entry))
    }

    pub fn awaiting_preview(&self, entry: &Entry) -> bool {
        self.making.contains_key(&Drawn(entry) as &dyn Stamped)
    }

    /// Caches preview under its original file-revision Stamp and drops replies for directories
    /// already left. Whether the window looks any different for it: a row's small mark shows
    /// pictures only, and what was scrolled past shows nothing.
    pub fn previewed(&mut self, made: preview::Made) -> bool {
        if made.look {
            return self.looked(made);
        }
        if made.generation != self.generation.load(Ordering::Relaxed) {
            return false;
        }
        let settled = made.settled();
        // A mark's answer that says nothing to the tile asked for since
        // leaves that question standing.
        if !self
            .making
            .get(&made.stamp)
            .is_some_and(|whole| settled || !whole)
        {
            return false;
        }
        self.making.remove(&made.stamp);
        let seen = self.view != View::List || matches!(made.preview, Preview::Picture(_));
        let shown = seen
            && layout::table(self)
                .drawn()
                .filter_map(|index| self.row(index))
                .any(|entry| entry.path == made.stamp.path);
        self.previews.insert(made.stamp, made.preview, settled);
        shown
    }

    pub(crate) fn ask(&mut self, request: Request) {
        drop(self.ask_retaining(request));
    }

    /// Return unadmitted ownership to a caller that has background cleanup
    /// custody. Legacy callers keep their existing `ask` behavior.
    fn ask_retaining(&mut self, request: Request) -> Option<Request> {
        let request = match request {
            Request::Space { path } => {
                if path != self.directory {
                    return Some(Request::Space { path });
                }
                let Some(request) = self.measure_space_request() else {
                    return Some(Request::Space { path });
                };
                request
            }
            request => request,
        };
        let request = match self.remote_request(request) {
            Ok(request) => request,
            Err(request) => return Some(request),
        };
        self.ask_admitted_remote(request)
    }

    fn ask_admitted_remote(&mut self, request: Request) -> Option<Request> {
        let unavailable = match &request {
            Request::ListDirectory {
                owner: ListOwner::Main,
                ..
            }
            | Request::RemoteListing {
                owner: ListOwner::Main,
                ..
            } => !self.main_listing_available,
            Request::ListDirectory {
                owner: ListOwner::Tree,
                ..
            }
            | Request::RemoteListing {
                owner: ListOwner::Tree,
                ..
            }
            | Request::TrashList { .. } => !self.listing_available,
            Request::PreparePermanentDelete(_) => !self.worker_available,
            _ => false,
        };
        if unavailable {
            self.worker_send_failed(&request);
            return Some(request);
        }
        let foreground = FileOperation::accepts(&request)
            || matches!(&request, Request::Device(request) if DeviceOperation::accepts(request));
        if foreground && !self.worker_available {
            self.stop_waiting();
            self.say_trouble_key(
                "This window can no longer reach its workers. Close and reopen File Explorer.",
            );
            return Some(request);
        }
        if foreground && self.pending_work.is_some() {
            self.say_quiet_key("One thing at a time — this is still working.");
            return Some(request);
        }
        if matches!(
            request,
            Request::Copy { .. }
                | Request::CopyMany { .. }
                | Request::Pull { .. }
                | Request::CrossVolumeMove { .. }
                | Request::CreateArchive { .. }
                | Request::ExtractArchive { .. }
                | Request::PermanentDelete { .. }
                | Request::PurgeTrash { .. }
                | Request::Delete { .. }
                | Request::DeleteMany { .. }
                | Request::Restore { .. }
        ) {
            self.transfer_active = true;
            self.transfer_cancel_requested = false;
        }
        if let Request::Pull {
            object,
            destination,
        } = &request
        {
            self.remote.import_request = Some((object.clone(), destination.clone()));
            self.remote.last_import = None;
        }
        let request = if FileOperation::accepts(&request) {
            self.file_operation_kind = Some(match &request {
                Request::Copy { .. } | Request::CopyMany { .. } => FileOperationKind::Copy,
                Request::CreateArchive { .. } => FileOperationKind::ArchiveCreation,
                Request::ExtractArchive { .. } => FileOperationKind::ArchiveExtraction,
                Request::Pull { .. } => FileOperationKind::Import,
                Request::CrossVolumeMove { .. } => FileOperationKind::CrossVolumeMove,
                Request::PermanentDelete { .. } | Request::PurgeTrash { .. } => {
                    FileOperationKind::PermanentDeletion
                }
                _ => FileOperationKind::Other,
            });
            self.note_search_mutation(&request);
            let operation = FileOperation::new(request);
            self.file_cancellation = Some((operation.identity, operation.cancellation()));
            self.file_close_receipt = None;
            self.pending_work = Some(PendingWork::File(operation.identity));
            self.work_began_in = Some((self.directory.clone(), self.searching()));
            self.foreground_work = Some((operation.identity, WorkState::Pending));
            Request::FileOperation(operation)
        } else if let Request::Device(inner) = request {
            if DeviceOperation::accepts(&inner) {
                let Some(service) = self.removable_epoch.clone() else {
                    self.finish_device_work();
                    self.say_trouble_key(
                        "The device list has not arrived yet. Wait for it before opening a device or image.",
                    );
                    return Some(Request::Device(inner));
                };
                if inner
                    .expected_service()
                    .is_some_and(|expected| expected != service)
                    || inner.validate().is_err()
                {
                    self.finish_device_work();
                    self.say_trouble_key(
                        "The device connection changed. Choose it again from the current list.",
                    );
                    return Some(Request::Device(inner));
                }
                let operation = DeviceOperation {
                    identity: next_foreground_identity(),
                    service,
                    request: inner,
                };
                let awaiting_history = operation.releases_history();
                self.foreground_work = Some((operation.identity, WorkState::Pending));
                self.pending_work = Some(PendingWork::Device {
                    operation: operation.clone(),
                    awaiting_history,
                });
                self.work_began_in = Some((self.directory.clone(), self.searching()));
                if awaiting_history {
                    Request::ReleaseDeviceHistory {
                        identity: operation.identity,
                    }
                } else {
                    Request::DeviceOperation(operation)
                }
            } else {
                Request::Device(inner)
            }
        } else {
            request
        };
        self.requests.push(request);
        None
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.notice.say(Words::quiet(text));
    }

    #[must_use]
    pub const fn kinds(&self) -> &files::Filter {
        &self.kinds
    }

    pub fn show_only(&mut self, kinds: files::Filter) {
        let keep = self.remember_selection();
        self.kinds = kinds;
        if self.searching() {
            self.on_search_changed(true);
        } else {
            self.rebuild(keep);
        }
    }

    #[must_use]
    pub const fn area(&self) -> Rect {
        Rect::new(self.origin.0, self.origin.1, self.width, self.height)
    }

    /// Put this browser inside `area` rather than across a whole window. What
    /// an **Open** or **Save as** panel does when it has decided where it is.
    pub fn placed_in(&mut self, area: Rect) {
        self.origin = (area.x, area.y);
        self.width = area.width.max(1);
        self.height = area.height.max(1);
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.origin = (0, 0);
        self.width = width.max(1);
        self.height = height.max(1);
        self.scroll_to_selection();
        if let Some(placed) = layout::compute(self).dialog {
            if let Some(dialog) = &mut self.dialog {
                dialog.message_scroll.set(
                    placed
                        .frame
                        .message_first
                        .saturating_mul(placed.frame.message_line_height),
                    placed.frame.message_extent,
                );
            }
        }
    }

    /// Binds sidebar divider position to persistent memory; only File Explorer calls this so
    /// embedded choosers start at the default split.
    pub fn remember_sidebar_in(&mut self, memory: &split_pane::Memory) {
        self.sidebar_split = self.sidebar_split.clone().remembered_in(memory);
        self.clamp_scroll();
    }

    fn divider_reachable(&self) -> bool {
        self.dialog.is_none() && self.context_menu.is_none() && !self.network.panel_open()
    }

    /// Handles F8-mode keyboard resizing for the sidebar divider; outer chooser panels must call
    /// this before consuming Enter, Escape, or Tab.
    pub fn divider_key(&mut self, key: Key, control: bool) -> bool {
        if !self.divider_reachable() {
            self.sidebar_split.give_keys_back();
            return false;
        }
        let split = layout::split(self);
        let taken =
            split_pane::key_in_window(&mut [(&mut self.sidebar_split, &split)], key, control);
        if taken {
            // A wider or narrower list holds another number of tiles to a
            // row, which is what the list's scroll is counted in.
            self.clamp_scroll();
        }
        taken
    }

    #[must_use]
    pub fn cursor(&self) -> seeddesk_app_ui::CursorShape {
        self.divider_cursor()
            .or_else(|| {
                self.over_column_divider()
                    .then_some(seeddesk_app_ui::CursorShape::ColumnResize)
            })
            .unwrap_or_else(|| {
                seeddesk_app_ui::CursorShape::for_button(self.hovered_button_state())
            })
    }

    /// The cursor of a divider that is held, or of the sidebar's under the
    /// pointer: it stays wherever the pointer takes it, in a file question's
    /// window too.
    #[must_use]
    pub fn divider_cursor(&self) -> Option<seeddesk_app_ui::CursorShape> {
        self.column_widths
            .held()
            .then_some(seeddesk_app_ui::CursorShape::ColumnResize)
            .or_else(|| self.sidebar_split.cursor())
    }

    fn divider_motion(&mut self, x: f64, y: f64) -> split_pane::Pointed {
        if !self.divider_reachable() && !self.sidebar_split.is_held() {
            return split_pane::Pointed {
                taken: false,
                redraw: self.sidebar_split.leave(),
            };
        }
        let split = layout::split(self);
        let pointed = self.sidebar_split.motion(&split, x, y);
        if pointed.taken && pointed.redraw {
            self.clamp_scroll();
        }
        pointed
    }

    /// Offers press to the divider (taking focus back elsewhere); double-click reset is detected on
    /// release because embedded hosts pass timestamps only on release.
    fn press_divider(&mut self) -> split_pane::Pointed {
        let Some((x, y)) = self.pointer else {
            return split_pane::Pointed::default();
        };
        if !self.divider_reachable() {
            return split_pane::Pointed::default();
        }
        let split = layout::split(self);
        let pointed = self
            .sidebar_split
            .take_hold(&split, f64::from(x), f64::from(y));
        if pointed.taken {
            self.divider_held_at = split.kept_pane().width;
        }
        pointed
    }

    /// Releases divider; a double-click that moved it within double-click slack resets it to the
    /// default width.
    fn release_divider(&mut self, time: u32) -> bool {
        let modifiers = std::mem::take(&mut self.press_modifiers);
        self.sidebar_split.release();
        let now = layout::split(self).kept_pane().width;
        if (now - self.divider_held_at).abs() > DOUBLE_CLICK_SLACK {
            self.last_click = None;
        } else if self.was_double_click(time, Target::Divider, modifiers) {
            self.sidebar_split.give_keys_back();
            self.sidebar_split.put_back();
        }
        self.clamp_scroll();
        true
    }

    pub fn in_trash(&self) -> bool {
        self.directory == Path::new(crate::trash::VIEW)
    }

    pub fn trash_listed(&mut self, request: u64, listing: crate::trash::Listing) {
        if self.pending_listing_request != Some(request) || !self.trash_loading || !self.in_trash()
        {
            return;
        }
        self.pending_listing_request = None;
        self.apply_trash_listing(listing);
    }

    fn apply_trash_listing(&mut self, mut listing: crate::trash::Listing) {
        self.trash_loading = false;
        if !self.in_trash() {
            return;
        }
        self.listing_succeeded = listing.failures.is_empty();
        listing.retain_unreadable(self.live_trash_items());
        let latest: HashMap<&Path, &crate::trash::Item> = listing
            .items
            .iter()
            .map(|item| (item.entry.path.as_path(), item))
            .collect();
        self.trash_unavailable.extend(
            self.trash_items
                .iter()
                .filter(|item| latest.get(item.entry.path.as_path()).copied() != Some(*item))
                .map(|item| item.entry.path.clone()),
        );
        self.trash_failure_sources = listing.failure_sources();
        if !listing.failures.is_empty() {
            let detail = self.trash_failure_detail();
            self.say_trouble_detail(ui::key("trash.unreadable.heading"), detail);
        } else if self.notice.text().is_empty()
            || self.notice.descriptor() == Some(&ui::key("Reading Trash…"))
        {
            self.say_quiet_key(
                "Trash on mounted volumes. Use Actions to restore or empty it; open an item for its original location.",
            );
        }
        if self.navigating {
            self.stable_trash.reset();
            self.display_trash_listing(listing);
        } else {
            self.settle_file_rows();
            if let Some(listing) = self.stable_trash.offer(listing) {
                self.display_trash_listing(listing);
            }
        }
        self.trash_live = self
            .live_trash_items()
            .iter()
            .enumerate()
            .map(|(i, item)| (item.entry.path.clone(), i))
            .collect();
        self.empty_listed_trash();
    }

    fn trash_failure_detail(&self) -> String {
        std::iter::once(ui::render(&ui::counted(
            "trash.unreadable.summary",
            self.trash_failure_sources.len(),
            &[],
        )))
        .chain(
            self.trash_failure_sources
                .iter()
                .map(ui::Presented::display),
        )
        .collect::<Vec<_>>()
        .join("\n")
    }

    fn display_trash_listing(&mut self, listing: crate::trash::Listing) {
        self.navigating = false;
        // Only the stale-row mask is cleared here. Whether a row may be
        // restored or deleted travels with its item, so a row whose payload
        // could not be looked at stays read-only in the list it arrives with.
        self.trash_unavailable.clear();
        let keep = self.remember_selection();
        self.trash_items = listing.items;
        self.index_trash_rows();
        self.entries = self.trash_items.iter().map(|i| i.entry.clone()).collect();
        self.rebuild_after_refresh(keep);
        self.restore_tab_view();
    }

    fn live_trash_items(&self) -> &[crate::trash::Item] {
        self.stable_trash
            .pending()
            .map_or(self.trash_items.as_slice(), |listing| {
                listing.items.as_slice()
            })
    }

    fn live_trash_item(&self, path: &Path) -> Option<&crate::trash::Item> {
        self.trash_live
            .get(path)
            .and_then(|i| self.live_trash_items().get(*i))
    }

    fn trash_item_available(&self, item: &crate::trash::Item) -> bool {
        !self.trash_unavailable.contains(&item.entry.path)
            && self.live_trash_item(&item.entry.path) == Some(item)
    }

    pub(crate) fn file_row_available(&self, index: usize) -> bool {
        if self.uses_listing_model() {
            let held = self.press.armed() == Some(&Target::Row(index));
            // A refresh keeps the published identity until its replacement
            // arrives. Loaded gestures compose into that read's selection.
            return (self.listing_query_matches() || held) && self.row(index).is_some();
        }
        self.row(index)
            .is_some_and(|entry| self.entry_available(entry))
    }

    pub(crate) fn entry_available(&self, entry: &Entry) -> bool {
        !self.in_trash()
            || (!self.trash_unavailable.contains(&entry.path)
                && self
                    .live_trash_item(&entry.path)
                    .is_some_and(|item| item.entry == *entry))
    }

    /// Whether the Trash row drawn for `entry` is one whose payload could not
    /// be looked at when it was listed: shown and open to inspection, never
    /// restored or deleted.
    pub(crate) fn trash_entry_read_only(&self, entry: &Entry) -> bool {
        self.in_trash()
            && self
                .live_trash_item(&entry.path)
                .is_some_and(|item| item.entry == *entry && !item.can_modify())
    }

    /// Checks whether all Trash items targeted by an open menu or selection can be modified
    /// (unreadable payloads are display-only).
    fn trash_choice_modifiable(&self) -> bool {
        match &self.trash_menu_items {
            Some(items) => items.iter().all(crate::trash::Item::can_modify),
            None => self
                .selected_trash()
                .iter()
                .all(crate::trash::Item::can_modify),
        }
    }

    fn refuse_unreadable_trash(&mut self, items: &[crate::trash::Item]) -> bool {
        if items.iter().all(crate::trash::Item::can_modify) {
            return false;
        }
        self.say_trouble_key("trash.readonly.refused");
        true
    }

    fn capture_trash_menu(&mut self) {
        self.trash_menu_items =
            (self.in_trash() && self.context_menu.is_some()).then(|| self.selected_trash());
        self.settle_file_rows();
    }

    fn trash_menu_available(&self) -> bool {
        self.context_menu.is_none()
            || self
                .trash_menu_items
                .as_ref()
                .is_none_or(|items| items.iter().all(|item| self.trash_item_available(item)))
    }

    fn file_target_available(&self, target: Option<Target>) -> Option<Target> {
        target.filter(
            |target| !matches!(target, Target::Row(index) if !self.file_row_available(*index)),
        )
    }

    fn begin_listing(&mut self) -> u64 {
        let request = allocate_listing_request();
        self.pending_listing_request = Some(request);
        self.listing_waiting_capacity = false;
        self.listing_succeeded = false;
        request
    }

    /// Successful, current content, rather than remembered rows or a stopped
    /// spinner. A partial Trash result is a failure even if it has some rows.
    pub fn location_state(&self) -> seeddesk_app_ui::inventory::ContentState {
        use seeddesk_app_ui::inventory::ContentState;
        if let Some(search) = &self.file_search {
            return if search.error.is_some() || search.coverage.unreadable > 0 {
                ContentState::Failed
            } else if search.running || search.debounce_until.is_some() || !search.complete {
                ContentState::Pending
            } else {
                ContentState::Ready
            };
        }
        if self.reading_directory()
            || self.showing_remembered()
            || self.listing_query_pending()
            || self.listing_viewport_pending()
        {
            ContentState::Pending
        } else if self.listing_succeeded {
            ContentState::Ready
        } else {
            ContentState::Failed
        }
    }

    pub fn reload(&mut self) {
        if self.searching() {
            return;
        }
        if self.in_trash() {
            if !self.trash_loading {
                self.trash_loading = true;
                let request = self.begin_listing();
                self.ask(Request::TrashList { request });
            }
            return;
        }
        if self.directory_loading {
            self.listing_dirty = true;
            return;
        }
        self.directory_loading = true;
        let request = self.begin_listing();
        if self.refresh_listing_model(request) {
            return;
        }
        self.ask(Request::ListDirectory {
            owner: ListOwner::Main,
            request,
            path: self.directory.clone(),
        });
    }

    fn reread(&mut self) {
        self.reread_listing_model();
        self.folders.clear();
        self.previews.clear();
        self.remembered.clear();
        self.clear_remembered_models();
        self.remembered_order.clear();
        self.showing_remembered = false;
        self.move_on();
        self.ask_git();
        self.reload();
    }

    fn remember_selection(&self) -> SelectionMemory {
        SelectionMemory {
            paths: self
                .selected_rows
                .iter()
                .filter_map(|index| self.row(*index))
                .map(|entry| entry.path.clone())
                .collect(),
            cursor: self
                .selected
                .and_then(|index| self.row(index))
                .map(|entry| entry.path.clone()),
            anchor: self
                .selection_anchor
                .and_then(|index| self.row(index))
                .map(|entry| entry.path.clone()),
            had_rows: !self.shown.is_empty(),
        }
    }

    fn rebuild_preserving_selection(&mut self) {
        let keep = self.remember_selection();
        self.rebuild(keep);
    }

    /// Rebuilds list after a refresh while preserving the user's current scroll offset (clamped),
    /// rather than snapping back to an off-screen selection.
    fn rebuild_after_refresh(&mut self, keep: SelectionMemory) {
        let scroll = self.scroll;
        self.rebuild(keep);
        self.scroll = scroll;
        self.clamp_scroll();
    }

    fn rebuild(&mut self, keep: SelectionMemory) {
        if self.rebuild_listing_model() {
            return;
        }
        self.scroll.reset_wheel();
        let search = crate::search::Query::new(self.filter.text());
        let search_content_results = self
            .file_search
            .as_ref()
            .is_some_and(|s| s.received_first && s.include_contents);
        let wants_hidden = self.show_hidden || self.filter.text().trim_start().starts_with('.');
        let mut shown: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                if self.searching() {
                    wants_hidden || !entry.hidden()
                } else {
                    self.in_trash() || self.show_hidden || !entry.hidden()
                }
            })
            .filter(|(_, entry)| self.kinds.offers(entry))
            .filter(|(_, entry)| search_content_results || search.matches(&entry.name))
            .map(|(index, _)| index)
            .collect();
        if !self.searching() || self.search_sorted() {
            let entries = &self.entries;
            let order = self.sort;
            let first = self.directories_first;
            shown.sort_by(|left, right| {
                let (left, right) = (&entries[*left], &entries[*right]);
                match self.trash_order(left, right) {
                    Some(compared) => files::compare_by(left, right, order, first, || compared),
                    None => {
                        files::compare_rooms(left, left.room(), right, right.room(), order, first)
                    }
                }
            });
        }
        self.shown = shown;
        let locate = |path: &Path| {
            self.shown
                .iter()
                .position(|index| self.entries[*index].path == path)
        };
        let had_selection = !keep.paths.is_empty();
        let selected_rows = reconcile_selection(
            self.shown
                .iter()
                .map(|index| self.entries[*index].path.as_path()),
            keep.paths,
        );
        let cursor = keep.cursor.as_deref().and_then(locate);
        let anchor = keep.anchor.as_deref().and_then(locate);
        self.selected_rows = selected_rows;
        self.selected = cursor.or_else(|| self.selected_rows.iter().next().copied());
        self.selection_anchor = anchor.or(self.selected);
        // Falls back to selecting row 0 if previously selected items vanished or the directory was
        // previously empty; an intentionally cleared selection stays empty.
        if (had_selection || !keep.had_rows)
            && self.selected_rows.is_empty()
            && !self.shown.is_empty()
        {
            self.land_on(0);
        }
        self.scroll_to_selection();
    }

    pub const NAVIGATE_ACTION: WidgetSource = widget_source!(Action);

    fn select_folder(&mut self, path: &Path) {
        for index in 0..self.place_roles.len() {
            let id = (self.place_roles[index], path.to_path_buf());
            self.folder_tree.select(&id);
            if self.folder_tree.selected() == Some(&id) {
                return;
            }
        }
        self.folder_tree.deselect();
    }

    pub const PLACES_ACTION: WidgetSource = widget_source!(Action);

    pub(crate) fn place_of(&self, role: usize) -> Option<&Place> {
        let position = self.place_roles.iter().position(|each| *each == role)?;
        self.places.get(position)
    }

    pub(crate) fn place_role(&self, position: usize) -> Option<usize> {
        self.place_roles.get(position).copied()
    }

    /// Whether the sidebar lays out its line about places that could not be
    /// found ([`App::places_trouble`] says what it says now).
    pub(crate) const fn places_line(&self) -> bool {
        self.places_line
    }

    pub(crate) fn places_trouble(&self) -> Option<places::Trouble> {
        self.place_discovery.trouble()
    }

    pub(crate) fn places_checking(&self) -> bool {
        self.place_discovery.checking()
    }

    fn discover_places(&mut self) {
        let generation = self.place_discovery.begin();
        self.requests.push(Request::DiscoverPlaces {
            home: self.home.clone(),
            generation,
        });
        self.offer_places();
    }

    pub(crate) fn places_discovered(&mut self, discovered: places::Discovered) -> bool {
        match self.place_discovery.apply(discovered) {
            places::Applied::Unchanged => false,
            places::Applied::Changed => {
                self.offer_places();
                true
            }
            places::Applied::Outdated => {
                self.discover_places();
                true
            }
        }
    }

    /// The places changed: show them now, unless somebody is using the
    /// sidebar, when they wait until the pointer leaves it and no button is
    /// held there ([`crate::stable_list`]).
    fn offer_places(&mut self) {
        if self.stable_places.offer(()).is_some() {
            self.show_places();
        }
    }

    fn settle_places(&mut self, over: bool) -> bool {
        if self.stable_places.pointer(over).is_some() {
            self.show_places();
            return true;
        }
        false
    }

    /// Rebuilds sidebar places while preserving expanded tree folders and selection by stable role,
    /// never reusing another place's identity.
    fn show_places(&mut self) {
        let mut shown = vec![(
            places::HOME,
            Place {
                name: ui::text("Home").into(),
                path: self.home.clone(),
            },
        )];
        shown.extend(self.place_discovery.found());
        shown.push((
            places::COMPUTER,
            Place {
                name: ui::text("Computer").into(),
                path: PathBuf::from("/"),
            },
        ));
        shown.push((
            places::TRASH,
            Place {
                name: ui::text("Trash").into(),
                path: PathBuf::from(crate::trash::VIEW),
            },
        ));
        let roots = shown
            .iter()
            .map(|(role, place)| {
                let id = (*role, place.path.clone());
                if *role == places::TRASH {
                    crate::tree::Node::leaf(id, &place.name)
                } else {
                    crate::tree::Node::lazy(id, &place.name)
                }
            })
            .collect();
        if self.folder_tree.set_roots(roots).is_err() {
            // Roles are unique, so this cannot happen; the sidebar keeps
            // what it showed rather than show something it cannot name.
            return;
        }
        self.pending_folder_branches.retain(|(_, key)| {
            shown
                .iter()
                .any(|(role, place)| *role == key.0 && key.1.starts_with(&place.path))
        });
        self.place_roles = shown.iter().map(|(role, _)| *role).collect();
        self.places = shown.into_iter().map(|(_, place)| place).collect();
        self.places_line = self.place_discovery.trouble().is_some();
        if self.folder_tree.selected().is_none() {
            let directory = self.directory.clone();
            self.select_folder(&directory);
        }
        self.sidebar_scroll.clamp(layout::sidebar_extent(self));
    }

    #[cfg(test)]
    pub(crate) fn finish_fixture_places(&mut self) {
        let asked = self
            .requests
            .iter()
            .filter_map(|request| match request {
                Request::DiscoverPlaces { home, generation } => Some((home.clone(), *generation)),
                _ => None,
            })
            .collect::<Vec<_>>();
        self.requests
            .retain(|request| !matches!(request, Request::DiscoverPlaces { .. }));
        for (home, generation) in asked {
            for discovered in places::discover_now(&home, generation) {
                self.places_discovered(discovered);
            }
        }
    }

    /// A chooser's initial listing failed before any deliberate navigation.
    /// Validate home through the same listing lane, without an eager stat.
    pub(crate) fn fallback_to_home(&mut self) {
        let home = self.home.clone();
        self.select_folder(&home);
        self.enter(&home);
    }

    /// The absolute, plain path `typed` names from the open folder: relative
    /// names start there, and `.` and `..` are taken by their words. Trash is
    /// no folder to start from, so there they start at home.
    fn resolve_path(&self, typed: &Path) -> PathBuf {
        use std::path::Component;
        if typed == Path::new(crate::trash::VIEW) {
            return typed.to_path_buf();
        }
        if let Some(address) = crate::remote_places::resolve_address(typed) {
            return address;
        }
        let base = if self.in_trash() {
            &self.home
        } else {
            &self.directory
        };
        let joined = base.join(typed);
        if let Some(address) = crate::remote_places::resolve_address(&joined) {
            return address;
        }
        let mut resolved = PathBuf::new();
        for part in joined.components() {
            match part {
                Component::CurDir => {}
                // The root has no parent and stays.
                Component::ParentDir => {
                    resolved.pop();
                }
                part => resolved.push(part),
            }
        }
        resolved
    }

    pub fn go(&mut self, path: &Path) {
        let resolved = self.resolve_path(path);
        let path = resolved.as_path();
        self.note_file_manager_input();
        self.network.cancel_connection();
        self.select_folder(path);

        self.navigation_selection = None;
        if path == self.directory {
            self.pending_navigation = None;
            if self.searching() {
                self.back.push(self.current_history_stop());
                self.forward.clear();
                self.leave_file_search();
            } else {
                self.reload();
            }
            return;
        }
        // Trash, managed session paths, and natively listed device/share paths enter directly; all
        // other paths wait for worker stat via InspectNavigation.
        if (path == Path::new(crate::trash::VIEW))
            || managed_session_path(path)
            || self.natively_listed(path)
        {
            self.back.push(self.current_history_stop());
            self.forward.clear();
            self.enter(path);
            return;
        }
        let request = allocate_listing_request();
        self.pending_navigation = Some((request, path.to_path_buf()));
        self.ask_check(Request::InspectNavigation {
            request,
            path: path.to_path_buf(),
        });
    }

    pub(crate) fn navigation_inspected(
        &mut self,
        request: u64,
        path: &Path,
        directory: Result<bool, String>,
    ) -> bool {
        if self
            .pending_navigation
            .as_ref()
            .is_none_or(|(asked, wanted)| *asked != request || wanted != path)
        {
            return false;
        }
        self.pending_navigation = None;
        let selection = self.navigation_selection.take();
        if !matches!(directory, Ok(true)) {
            // The sidebar marked where this was going; it goes nowhere.
            let here = self.directory.clone();
            self.select_folder(&here);
        }
        match directory {
            Ok(true) => {
                self.pin_opened(path);
                self.back.push(self.current_history_stop());
                self.forward.clear();
                self.enter(path);
                self.listing_selection = selection;
            }
            Ok(false) if self.pin_could_not_open(path, None) => {}
            Err(reason) if self.pin_could_not_open(path, Some(&reason)) => {}
            Ok(false) => {
                self.say_trouble_detail(ui::key("path.unopenable"), path.display().to_string());
            }
            Err(reason) => {
                self.say_trouble_detail(
                    ui::key("path.unopenable"),
                    format!("{}\n{reason}", path.display()),
                );
            }
        }
        true
    }

    /// Checks asynchronously whether path is free before creating; returns false once
    /// checked_destination matches, and creation still re-checks atomically against races.
    fn check_destination(&mut self, mut dialog: Dialog, place: &Path) -> bool {
        if dialog.checked_destination.as_deref() == Some(place) {
            return false;
        }
        let request = allocate_listing_request();
        dialog.waiting = true;
        self.checking_destination = Some((request, dialog.identity, place.to_path_buf()));
        self.dialog = Some(dialog);
        self.ask_check(Request::InspectDestination {
            request,
            path: place.to_path_buf(),
        });
        true
    }

    /// A new item's place has been looked at for the dialog still asking.
    /// Something already there is said in the dialog; a free place makes the
    /// item as if confirmed again.
    pub(crate) fn destination_inspected(
        &mut self,
        request: u64,
        path: &Path,
        exists: Result<bool, String>,
    ) -> bool {
        let Some((asked, owner, place)) = self.checking_destination.take() else {
            return false;
        };
        if asked != request || place != path {
            self.checking_destination = Some((asked, owner, place));
            return false;
        }
        let Some(dialog) = self
            .dialog
            .as_mut()
            .filter(|dialog| dialog.identity == owner)
        else {
            return false;
        };
        dialog.waiting = false;
        let typed = files::display_name(path);
        match exists {
            Ok(true) => self.set_dialog_complaint(Some(
                ui::owned(
                    "Something here is already called {typed}.",
                    &[("typed", &typed)],
                )
                .into(),
            )),
            Err(reason) => self.set_dialog_complaint(Some(reason.into())),
            Ok(false) => {
                dialog.checked_destination = Some(path.to_path_buf());
                self.confirm_dialog();
            }
        }
        true
    }

    /// Ask a worker one question a person is waiting on. Test fixtures
    /// answer it at once, the way the worker would.
    fn ask_check(&mut self, request: Request) {
        self.ask(request);
        #[cfg(test)]
        if self.fixture_checks_inline {
            self.finish_fixture_checks();
        }
    }

    /// Returns path typed in the path bar when Focus::Path has unsubmitted text, so callers do not
    /// mistake the old underlying listing for what the user thinks is open.
    #[must_use]
    pub fn untaken_path(&self) -> Option<PathBuf> {
        if self.focus != Focus::Path {
            return None;
        }
        let typed = self.resolve_path(&expand_home(self.path.text(), &self.home));
        (typed != self.directory).then_some(typed)
    }

    pub fn take_typed_path(&mut self) {
        if self.path.text() == "cmd" {
            self.open_terminal_here();
        } else {
            let typed = expand_home(self.path.text(), &self.home);
            self.go(&typed);
        }
        self.path.set(self.directory.to_string_lossy().into_owned());
        self.focus = Focus::List;
    }

    fn enter(&mut self, path: &Path) {
        self.enter_showing(path, None);
    }

    /// [`App::enter`], showing `listing` until the folder has been read.
    fn enter_showing(&mut self, path: &Path, listing: Option<crate::listing_model::Window>) {
        self.marquee = None;
        self.tab_restore = None;
        self.directory_generation = self.directory_generation.wrapping_add(1);
        self.reset_listing_model();
        self.cancel_file_search();
        self.network.cancel_connection();
        self.requests.retain(|request| {
            !matches!(
                request,
                Request::CancelMainListing
                    | Request::Space { .. }
                    | Request::SpaceMeasured { .. }
                    | Request::ListDirectory {
                        owner: ListOwner::Main,
                        ..
                    }
            )
        });
        self.requests.push(Request::CancelMainListing);
        self.listing_dirty = false;
        self.listing_selection = None;
        self.directory_loading = false;
        self.trash_loading = false;
        self.pending_listing_request = None;
        self.listing_waiting_capacity = false;
        self.listing_succeeded = false;
        self.shown_listing = None;
        self.pending_navigation = None;
        self.navigation_selection = None;
        self.stable_rows.reset();
        self.stable_trash.reset();
        self.trash_live.clear();
        self.trash_unavailable.clear();
        self.trash_menu_items = None;
        self.navigating = true;
        self.context_menu = None;
        self.notice.clear();
        self.move_on();
        self.directory = path.to_path_buf();
        if !self.searching() {
            self.sort = self.sort_of_place();
        }
        self.remote_browse = self.remote_place(path).map(|place| place.mount.handle);
        // Shows cached listing immediately as provisional while awaiting fresh disk/remote results,
        // avoiding a blank flash on remote filesystems.
        match self.remembered.get(path) {
            Some(entries) => {
                self.entries = entries.clone();
                self.showing_remembered = true;
            }
            None => {
                self.entries.clear();
                self.showing_remembered = false;
            }
        }
        self.rebuild(SelectionMemory::default());
        self.space = None;
        if let Some(request) = self.measure_space_request() {
            self.requests.push(request);
        }
        self.git = None;
        self.ask_git();
        self.path.set(self.directory.to_string_lossy().into_owned());
        self.filter.set(String::new());
        self.scroll.reset();
        self.clear_selection();
        if self.in_trash() {
            self.entries.clear();
            self.shown.clear();
            self.trash_items.clear();
            self.trash_places.clear();
            self.showing_remembered = false;
            self.say_quiet_key("Reading Trash…");
        }
        let adopted = listing.is_some_and(|held| self.adopt_tab_listing(held))
            || self.adopt_remembered_listing(path);
        if !adopted {
            self.reload();
            if !self.shown.is_empty() {
                self.land_on(0);
            }
        }
        self.settle_file_rows();
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn can_go_up(&self) -> bool {
        !self.in_trash() && files::parent(&self.directory).is_some()
    }

    fn step_history(&mut self, forward: bool) {
        self.note_file_manager_input();
        let stop = if forward {
            self.forward.pop()
        } else {
            self.back.pop()
        };
        if let Some(stop) = stop {
            let current = self.current_history_stop();
            if forward {
                self.back.push(current);
            } else {
                self.forward.push(current);
            }
            self.select_folder(&stop.directory);
            self.enter(&stop.directory);
            if let Some(search) = stop.search {
                self.restore_saved_search(search);
            }
        }
    }

    pub fn go_back(&mut self) {
        self.step_history(false);
    }

    pub fn go_forward(&mut self) {
        self.step_history(true);
    }

    /// A mouse's own Back or Forward button, which does what the command
    /// does and nothing while that cannot run.
    pub fn history_button(&mut self, forward: bool) -> bool {
        let command = if forward {
            commands::id::FORWARD
        } else {
            commands::id::BACK
        };
        self.window_command(command).0
    }

    pub fn go_up(&mut self) {
        if self.in_trash() {
            return;
        }
        let Some(parent) = files::parent(&self.directory) else {
            return;
        };
        let leaving = self.directory.clone();
        self.go(&parent);
        // Defers selecting the exited directory until the parent's async navigation and listing
        // arrive, because current rows still belong to the child.
        if self
            .pending_navigation
            .as_ref()
            .is_some_and(|(_, wanted)| *wanted == parent)
        {
            self.navigation_selection = Some(leaving);
        } else if self.directory == parent {
            self.listing_selection = Some(leaving);
        }
    }

    pub const OPEN_ACTION: WidgetSource = widget_source!(Action);

    pub fn open_selection(&mut self) {
        if self.defer_listing_activation() {
            return;
        }
        if self.in_trash() {
            if let Some(item) = self.selected_trash().first() {
                if !self.trash_item_available(item) {
                    return;
                }
                let original = item
                    .original
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| ui::text("Unavailable").into());
                let mut message = ui::Presented::with_detail(
                    ui::key(if item.original.is_some() {
                        "trash.original.available"
                    } else {
                        "trash.original.unavailable"
                    }),
                    format!(
                        "{}\n{}",
                        if item.original.is_some() {
                            original.as_str()
                        } else {
                            ""
                        },
                        item.deleted
                    ),
                );
                if let Some(problem) = item.problem_source() {
                    message = ui::combine(message, problem);
                }
                self.dialog = Some(Dialog::close_only(
                    DialogKind::Notice,
                    &item.entry.name,
                    message,
                ));
            }
            return;
        }
        let Some(entry) = self.single_selection().cloned() else {
            if self.selection_count() > 1 {
                self.say_quiet_key("Choose one item to open.");
            }
            return;
        };
        self.open_entry(entry);
    }

    /// Unresolved symlinks are probed via resolve_link ahead of background row details so they open
    /// according to their target type.
    fn open_entry(&mut self, entry: Entry) {
        match &entry.facts {
            files::Facts::Known => {}
            files::Facts::Pending if entry.link => {
                self.resolve_link(&entry, false);
                return;
            }
            files::Facts::Pending | files::Facts::Unreadable(_) => {
                self.refuse_unverified();
                return;
            }
        }
        if entry.is_directory() {
            self.go(&entry.path);
            return;
        }
        if let Some(place) = self.remote_place(&entry.path) {
            if entry.kind != files::Kind::File || entry.link {
                self.notice.say(Words::trouble(ui::text(
                    "This device item cannot be opened or imported here.",
                )));
                return;
            }
            if self.remote_browse.as_ref() != Some(&place.mount.handle) {
                self.notice.say(Words::trouble(ui::text(
                    "That file belongs to an earlier device connection. Open the device again.",
                )));
                return;
            }
            if self.remote.import_mode.as_ref() == Some(&place.mount.handle)
                || !place.readable_path()
            {
                self.begin_import(&entry);
                return;
            }
            let checks = self.open_checks(&entry, false);
            self.hand_to_handler(entry.path, &entry.name, checks);
            return;
        }
        if self.remote.projected(&entry.path) {
            self.notice.say(Words::trouble(ui::text(
                "That device connection is no longer current. Choose it again.",
            )));
            return;
        }
        // Archives are a native File Explorer operation. Opening one begins
        // extraction instead of handing it to a MIME association which may
        // or may not happen to have another archive program installed.
        if archive::is_archive(&entry.path) {
            self.begin_extract(entry);
            return;
        }
        let checks = self.open_checks(&entry, entry.executable);
        self.hand_to_handler(entry.path, &entry.name, checks);
    }

    fn open_checks(&self, entry: &Entry, could_run: bool) -> crate::open_file::Checks {
        crate::open_file::Checks {
            could_run,
            shows_picture: matches!(self.preview_of(entry), Some(Preview::Picture(_))),
        }
    }

    /// The worker found the file's type and the window's view of it at odds,
    /// and opened nothing: the person decides.
    pub(crate) fn ask_before_opening(
        &mut self,
        path: PathBuf,
        question: crate::open_file::Question,
    ) {
        self.launch_answered();
        match question {
            crate::open_file::Question::Run {
                usual_program_runs_it,
            } => self.ask_before_running(path, usual_program_runs_it),
            crate::open_file::Question::NotAPicture { kind } => {
                self.ask_before_opening_disguised(path, &kind);
            }
        }
    }

    /// Prompts before running an executable: sanitizes name via on_one_line after the warning to
    /// prevent bidi/control spoofing, requires deliberate Run (Enter cancels), offers Open for
    /// scripts, and warns when Open also executes (Windows/JAR/AppImage).
    fn ask_before_running(&mut self, path: PathBuf, usual_program_runs_it: bool) {
        let name = crate::hidden_characters::on_one_line(&files::display_name(&path)).into_owned();
        let message = if usual_program_runs_it {
            ui::owned("This file is a program. A program started from here can do anything you can do to your own files, so only run one you trust. Open first asks which application should open it, and for this kind of file that application runs the program as well, so only open it if you trust it too.\n\nFile: {name}", &[("name", &name)])
        } else {
            ui::owned("This file is a program. A program started from here can do anything you can do to your own files, so only run one you trust. Open hands it to the application this machine uses for its kind of file instead, such as a text editor for a script.\n\nFile: {name}", &[("name", &name)])
        };
        let dialog = Dialog::new(
            DialogKind::ConfirmRun { path },
            ui::owned("Run {name}?", &[("name", &name)]),
            message,
        )
        .confirming_deliberately(ui::key("Run"))
        .with_alternative(ui::key("Open"));
        self.raise_question(dialog);
    }

    /// Security prompt when a file renders a picture preview but its real MIME type opens as
    /// something else (polyglot/disguised file); shows sanitized name and defaults Enter to cancel.
    fn ask_before_opening_disguised(&mut self, path: PathBuf, kind: &str) {
        let name = crate::hidden_characters::on_one_line(&files::display_name(&path)).into_owned();
        self.raise_question(
            Dialog::new(
                DialogKind::ConfirmDisguised { path },
                ui::owned("Open {name} as {kind}?", &[("name", &name), ("kind", kind)]),
                ui::owned("This file shows a picture, but this machine opens it as {kind}, not as a picture. A file made to look like a picture can be a program, so only open it if you trust where it came from.\n\nFile: {name}", &[("name", &name), ("kind", kind)]),
            )
            .confirming_deliberately(ui::key("Open")),
        );
    }

    fn hand_to_handler(&mut self, path: PathBuf, name: &str, checks: crate::open_file::Checks) {
        if !self.begin_launch(ui::owned("Opening {name}…", &[("name", name)])) {
            return;
        }
        self.handing_to_handler = true;
        self.ask(Request::Open {
            path,
            activation_token: None,
            checks,
        });
    }

    /// Whether something can be opened or started now. A copy or a move under way changes nothing
    /// about that; another opening, or a drive at work, does.
    pub(crate) fn can_launch(&self) -> bool {
        self.file_operation_pending() || (self.busy.is_none() && self.pending_work.is_none())
    }

    /// Say what is being opened, unless the status line is about running work, which keeps it.
    fn begin_launch(&mut self, message: impl Into<ui::Presented>) -> bool {
        if !self.can_launch() {
            return !self.working();
        }
        if self.pending_work.is_none() {
            self.wait_owned(message);
        }
        true
    }

    /// An opening was answered. Work that runs beside it goes on as it was.
    fn launch_answered(&mut self) {
        self.handing_to_handler = false;
        if self.pending_work.is_none() {
            self.stop_waiting();
        }
    }

    /// How an opening went. Beside running work only a failure is worth a word, and one that the
    /// status line has no room for then.
    fn say_launched(&mut self, said: Result<ui::Presented, ui::Presented>) {
        match (said, self.pending_work.is_some()) {
            (Ok(message), false) => self.say_success(message),
            (Ok(_), true) => {}
            (Err(reason), false) => self.say_trouble(reason),
            (Err(reason), true) => {
                let notice = Dialog::close_only(
                    DialogKind::Notice,
                    ui::key("Could not open this file"),
                    reason,
                );
                self.raise_or_queue(notice);
            }
        }
    }

    /// Show `dialog` now, or after the one the person is in.
    fn raise_or_queue(&mut self, dialog: Dialog) {
        if self.dialog.is_some() {
            self.waiting_questions.push_back(dialog);
        } else {
            self.dialog = Some(dialog);
        }
    }

    pub fn could_not_open(&mut self, path: &Path, reason: &str) {
        self.launch_answered();
        let entry = self
            .rows()
            .find(|entry| entry.path == path)
            .cloned()
            .unwrap_or_else(|| files::Entry {
                path: path.to_path_buf(),
                name: files::display_name(path),
                kind: files::Kind::File,
                link: false,
                size: 0,
                total: None,
                modified: None,
                preview_revision: None,
                executable: false,
                facts: crate::files::Facts::Known,
            });
        self.preview(&entry, Some(reason.to_owned()));
    }

    fn preview(&mut self, entry: &Entry, complaint: Option<String>) {
        if self.remote.projected(&entry.path) || managed_session_path(&entry.path) {
            let mut dialog = Dialog::new(
                DialogKind::Notice,
                ui::key("Could not open this file"),
                ui::key("Choose an application with Open With to read this file."),
            );
            if let Some(complaint) = complaint {
                dialog.set_complaint(Some(complaint.into()));
            }
            self.raise_or_queue(dialog);
            return;
        }
        let request = allocate_listing_request();
        self.pending_preview = Some((request, entry.clone(), complaint));
        self.ask_check(Request::ReadPreview {
            request,
            path: entry.path.clone(),
        });
    }

    /// The first part of a file asked for to show it has been read. Only the
    /// newest question is answered, and only while nothing else was opened.
    pub(crate) fn preview_read(
        &mut self,
        request: u64,
        path: &Path,
        body: Result<String, PreviewFailure>,
    ) -> bool {
        if self
            .pending_preview
            .as_ref()
            .is_none_or(|(asked, entry, _)| *asked != request || entry.path != path)
        {
            return false;
        }
        let Some((_, entry, complaint)) = self.pending_preview.take() else {
            return false;
        };
        // A question of the running operation keeps its place; what is said here follows it.
        let question = self
            .dialog
            .take_if(|dialog| dialog.conflict().is_some() && complaint.is_some());
        if self.dialog.is_some() {
            return false;
        }
        self.show_preview(&entry, body);
        if let (Some(dialog), Some(complaint)) = (self.dialog.as_mut(), complaint) {
            dialog.set_complaint(Some(complaint.into()));
        }
        if let Some(question) = question {
            if let Some(shown) = self.dialog.replace(question) {
                self.waiting_questions.push_back(shown);
            }
        }
        true
    }

    pub(super) fn entry_date_and_size(&self, entry: &Entry) -> (String, String) {
        let date = entry.modified.map_or_else(
            || ui::text("no date").to_owned(),
            |at| crate::localtime::format(at, &self.zone),
        );
        let size =
            unknown_details(entry).map_or_else(|| files::format_size(entry.size), str::to_owned);
        (date, size)
    }

    fn show_preview(&mut self, entry: &Entry, body: Result<String, PreviewFailure>) {
        let mut dialog = match body {
            Ok(text) => Dialog::close_only(
                DialogKind::Preview,
                entry.name.clone(),
                preview_lines(&text, PREVIEW_LINES),
            ),
            Err(reason) => {
                let (date, size) = self.entry_date_and_size(entry);
                let message: ui::Presented = match reason {
                    PreviewFailure::External(detail) => ui::Presented::with_detail(
                        ui::owned("preview.refusal", &[("size", &size), ("date", &date)]),
                        detail,
                    ),
                    PreviewFailure::NotRegular | PreviewFailure::NotText => {
                        let why = if reason == PreviewFailure::NotRegular {
                            "it is not a regular file"
                        } else {
                            "it holds bytes that are not text"
                        };
                        ui::owned("preview.owned.refusal", &[("size", &size), ("date", &date)])
                            .with_message_argument("reason", ui::key(why))
                            .into()
                    }
                };
                Dialog::close_only(DialogKind::Notice, entry.name.clone(), message)
            }
        };
        dialog.set_complaint(None);
        self.dialog = Some(dialog);
    }

    /// Marks selection as user-initiated (unlike land_on's automatic highlight) and increments
    /// choice counter.
    fn record_choice(&mut self) {
        self.chosen_by_the_person = true;
        self.choices = self.choices.wrapping_add(1);
    }

    pub fn select(&mut self, index: usize) {
        if index < self.row_count() {
            self.note_file_manager_input();
            self.listing_selection = None;
            self.place_selection(index);
            self.record_choice();
        }
    }

    pub(crate) const fn choices(&self) -> u64 {
        self.choices
    }

    fn place_selection(&mut self, index: usize) {
        if index < self.row_count() {
            self.listing_selection = None;
            self.selected = Some(index);
            if !self.select_listing_model(crate::listing_model::SelectionChange::Only(index as u64))
            {
                self.selected_rows.clear();
                self.selected_rows.insert(index);
            }
            self.selection_anchor = Some(index);
            self.scroll_to_selection();
        }
    }

    /// Automatically highlights a row (e.g. row 0 on entry) without setting chosen_by_the_person so
    /// Save-as panels do not treat it as an explicit pick.
    fn land_on(&mut self, index: usize) {
        // Automatic placement preserves an owned listing's pending selection.
        let selection = self.listing_selection.take();
        self.place_selection(index);
        self.listing_selection = selection;
        self.chosen_by_the_person = false;
    }

    pub fn clear_selection(&mut self) {
        self.listing_selection = None;
        self.chosen_by_the_person = false;
        self.selected = None;
        self.selected_rows.clear();
        self.selection_anchor = None;
        self.select_listing_model(crate::listing_model::SelectionChange::Clear);
    }

    fn select_range(&mut self, index: usize, additive: bool) {
        self.note_file_manager_input();
        if index >= self.row_count() {
            return;
        }
        self.listing_selection = None;
        self.place_range(index, additive);
        self.record_choice();
    }

    /// Place a range without recording a new deliberate choice.
    fn place_range(&mut self, index: usize, additive: bool) {
        if index >= self.row_count() {
            return;
        }
        self.listing_selection = None;
        if self.select_listing_model(crate::listing_model::SelectionChange::Range {
            target: index as u64,
            additive,
        }) {
            self.scroll_to_selection();
            return;
        }
        let anchor = self
            .selection_anchor
            .or(self.selected)
            .filter(|anchor| *anchor < self.shown.len())
            .unwrap_or(index);
        if !additive {
            self.selected_rows.clear();
        }
        let (first, last) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        self.selected_rows.extend(first..=last);
        self.selected = Some(index);
        self.selection_anchor = Some(anchor);
        self.scroll_to_selection();
    }

    /// Add one row to a disjoint selection, or remove it when it was already
    /// there. The row remains the keyboard cursor either way.
    fn toggle_selection(&mut self, index: usize) {
        self.note_file_manager_input();
        if index >= self.row_count() {
            return;
        }
        self.listing_selection = None;
        self.record_choice();
        if !self.select_listing_model(crate::listing_model::SelectionChange::Toggle(index as u64)) {
            if !self.selected_rows.remove(&index) {
                self.selected_rows.insert(index);
            }
            self.selected = Some(index);
            self.selection_anchor = Some(index);
        }
        self.scroll_to_selection();
    }

    fn select_all(&mut self) {
        self.note_file_manager_input();
        self.listing_selection = None;
        if self.row_count() == 0 {
            self.clear_selection();
            return;
        }
        self.record_choice();
        if self.select_listing_model(crate::listing_model::SelectionChange::All) {
            return;
        }
        self.selected_rows = (0..self.shown.len()).collect();
        let cursor = self
            .selected
            .filter(|index| *index < self.shown.len())
            .unwrap_or(0);
        self.selected = Some(cursor);
        self.selection_anchor = Some(cursor);
        self.scroll_to_selection();
    }

    fn walk_list(&mut self, key: Key, modifiers: TextFieldModifiers) {
        match layout::table(self).moved(key, self.file_navigation_index()) {
            Some(target) => self.move_selection_to(target, modifiers),
            None if self.row_count() == 0 => self.clear_selection(),
            None => {}
        }
    }

    fn move_selection_to(&mut self, target: usize, modifiers: TextFieldModifiers) {
        self.note_file_manager_input();
        if self.row_count() == 0 {
            self.clear_selection();
            return;
        }
        let target = target.min(self.row_count() - 1);
        if self.file_navigation_index() == Some(target) {
            if modifiers.shift {
                self.place_range(target, modifiers.control);
            } else if modifiers.control {
                self.selection_anchor = Some(target);
                self.scroll_to_selection();
            } else {
                self.place_selection(target);
            }
            return;
        }
        if modifiers.shift {
            self.select_range(target, modifiers.control);
        } else if modifiers.control {
            // Ctrl moves only the keyboard cursor, ready for Ctrl+Space to
            // toggle a row without disturbing the existing choices.
            self.selected = Some(target);
            self.selection_anchor = Some(target);
            self.select_listing_model(crate::listing_model::SelectionChange::Cursor(target as u64));
            self.scroll_to_selection();
        } else {
            self.select(target);
        }
    }

    /// Scrolls in whole row/grid-line units rather than items or pixels so the top row of a grid is
    /// never clipped mid-tile.
    pub fn scroll_to_selection(&mut self) {
        let table = layout::table(self);
        let extent = table.extent();
        if let Some(selected) = self.file_navigation_index() {
            self.scroll.reveal(table.line_of(selected), 1, extent);
        }
        self.scroll.clamp(extent);
    }

    pub fn clamp_scroll(&mut self) {
        self.scroll.clamp(layout::table(self).extent());
    }

    fn wheel_target(&self, include_tabs: bool) -> WheelTarget {
        if self.network.panel_open() {
            WheelTarget::Network
        } else if self.dialog.as_ref().is_some_and(|d| d.chooser.is_some()) {
            WheelTarget::Chooser
        } else if self.dialog.is_some() {
            WheelTarget::Dialog
        } else if self.context_menu.is_some() {
            WheelTarget::Menu
        } else if self.pointer_over_sidebar() && layout::sidebar_extent(self).scrolls() {
            WheelTarget::Sidebar
        } else if include_tabs && self.pointer_over_tab_strip() {
            WheelTarget::Tabs
        } else {
            WheelTarget::List
        }
    }

    /// Move the list by whole rows of entries, which in the grid is a row of
    /// tiles rather than one tile.
    pub fn scroll_by(&mut self, rows: isize) {
        if self.renaming() && !self.network.panel_open() {
            return;
        }
        self.cancel_removal_review_press();
        self.tab_restore = None;
        match self.wheel_target(false) {
            WheelTarget::Network => {
                crate::network::scroll(self, rows);
            }
            WheelTarget::Chooser => {
                let viewport = self.chooser_viewport();
                if let Some(chooser) = self
                    .dialog
                    .as_mut()
                    .and_then(|dialog| dialog.chooser.as_mut())
                {
                    let extent = chooser.extent(viewport);
                    chooser.scroll.scroll_by(rows, extent);
                }
            }
            WheelTarget::Dialog => {
                let frame = layout::compute(self).dialog.expect("an open dialog").frame;
                if let Some(dialog) = self.dialog.as_mut() {
                    let first = frame
                        .message_first
                        .saturating_mul(frame.message_line_height);
                    dialog.message_scroll.set(first, frame.message_extent);
                    dialog.message_scroll.scroll_by(
                        rows.saturating_mul(frame.message_line_height as isize),
                        frame.message_extent,
                    );
                }
            }
            WheelTarget::Menu => {
                self.wheel_menu(crate::scroll_view::Wheel::notches(
                    i32::try_from(rows.signum()).unwrap_or(0),
                ));
            }
            WheelTarget::Sidebar => self.scroll_sidebar_by(rows),
            WheelTarget::List | WheelTarget::Tabs => {
                let extent = layout::table(self).extent();
                self.scroll.scroll_by(rows, extent);
            }
        }
    }

    /// Route a packet before converting it: each destination measures its
    /// own rows or pixels and keeps its own continuous remainder.
    pub fn reset_wheel_routing(&mut self) {
        self.wheel_target = None;
        self.scroll.reset_wheel();
    }

    pub fn scroll_wheel(&mut self, wheel: crate::scroll_view::Wheel) -> bool {
        if self.renaming() && !self.network.panel_open() {
            return false;
        }
        self.tab_restore = None;
        let target = self.wheel_target(true);
        if self.wheel_target != Some(target) {
            self.scroll.reset_wheel();
            self.sidebar_scroll.reset_wheel();
            self.network.reset_wheel();
            self.tabs.wheel.reset();
            if let Some(dialog) = &mut self.dialog {
                dialog.message_scroll.reset_wheel();
                if let Some(chooser) = &mut dialog.chooser {
                    chooser.scroll.reset_wheel();
                }
            }
            self.wheel_target = Some(target);
        }
        match target {
            WheelTarget::Network => crate::network::wheel(self, wheel),
            WheelTarget::Chooser => {
                let viewport = self.chooser_viewport();
                let chooser = self
                    .dialog
                    .as_mut()
                    .and_then(|d| d.chooser.as_mut())
                    .expect("chooser");
                let extent = chooser.extent(viewport);
                chooser
                    .scroll
                    .wheel(wheel, 3, f64::from(layout::chooser_row_height()), extent)
            }
            WheelTarget::Dialog => {
                let retired = self.cancel_removal_review_press();
                let frame = layout::compute(self).dialog.expect("dialog").frame;
                let dialog = self.dialog.as_mut().expect("dialog");
                dialog.message_scroll.clamp(frame.message_extent);
                dialog.message_scroll.wheel_lines(
                    wheel,
                    3,
                    frame.message_line_height,
                    frame.message_extent,
                ) || retired
            }
            WheelTarget::Menu => self.wheel_menu(wheel),
            WheelTarget::Sidebar => {
                let extent = layout::sidebar_extent(self);
                self.sidebar_scroll.wheel(
                    wheel,
                    3 * usize::try_from(theme::sidebar_row_height()).unwrap_or(1),
                    1.0,
                    extent,
                )
            }
            WheelTarget::Tabs => self.wheel_tab_strip(wheel),
            WheelTarget::List => {
                let extent = layout::table(self).extent();
                let scrolled = self.scroll.wheel(
                    wheel,
                    self.view.wheel_rows() as usize,
                    f64::from(self.view.row_height()),
                    extent,
                );
                self.follow_marquee();
                scrolled
            }
        }
    }

    fn pointer_over_tab_strip(&self) -> bool {
        let Some((x, y)) = self.pointer else {
            return false;
        };
        layout::compute(self)
            .tabs
            .is_some_and(|strip| strip.holds(f64::from(x), f64::from(y)))
    }

    /// Scroll the strip of tabs along under the wheel: a notch moves it as
    /// far as the shared strip turns, a touchpad as far as it was stroked.
    /// The shown tab stays on the strip however far it is turned.
    fn wheel_tab_strip(&mut self, wheel: crate::scroll_view::Wheel) -> bool {
        let Some(strip) = layout::compute(self).tabs else {
            return false;
        };
        let scroll = if wheel.notches != 0 {
            let mut turned = strip.clone();
            for _ in 0..wheel.notches.unsigned_abs() {
                turned.offset = turned.wheeled(wheel.notches > 0);
            }
            turned.offset
        } else {
            let distance = self.tabs.wheel.distance(wheel, 1, 1.0);
            let distance =
                i32::try_from(distance).unwrap_or(if distance < 0 { i32::MIN } else { i32::MAX });
            strip.offset.saturating_add(distance).clamp(0, strip.travel)
        };
        self.tabs.scroll = scroll;
        // Keep where the strip actually stands, the shown tab kept on it,
        // so the next turn starts from what the person sees.
        let Some(turned) = layout::compute(self).tabs else {
            return false;
        };
        self.tabs.scroll = turned.offset;
        turned.offset != strip.offset
    }

    fn pointer_over_sidebar(&self) -> bool {
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let layout = layout::compute(self);
        layout.sidebar.content.holds(f64::from(x), f64::from(y))
            || layout.sidebar.bar.track.holds(f64::from(x), f64::from(y))
    }

    pub fn scroll_sidebar_by(&mut self, rows: isize) {
        let step = isize::try_from(crate::theme::sidebar_row_height().max(1)).unwrap_or(1);
        let extent = layout::sidebar_extent(self);
        self.sidebar_scroll
            .scroll_by(rows.saturating_mul(step), extent);
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        self.move_pointer(x, y) != Damage::Nothing
    }

    /// Updates pointer position and returns Damage: two target rects when only hover changed, or
    /// full redraw otherwise.
    pub fn move_pointer(&mut self, x: f64, y: f64) -> Damage {
        if let Some(damage) =
            self.draw_marquee((crate::geom::whole_pixel(x), crate::geom::whole_pixel(y)))
        {
            return damage;
        }
        if self.column_widths.held() {
            // As with the sidebar's divider, nothing the pointer passes over
            // meanwhile is hovered or carried.
            self.pointer = Some((crate::geom::whole_pixel(x), crate::geom::whole_pixel(y)));
            return if self.drag_column_divider() {
                Damage::Everything
            } else {
                Damage::Nothing
            };
        }
        let divider = self.divider_motion(x, y);
        let position = Some((crate::geom::whole_pixel(x), crate::geom::whole_pixel(y)));
        let whole = |redraw: bool| {
            if redraw {
                Damage::Everything
            } else {
                Damage::Nothing
            }
        };
        if divider.taken {
            // A held divider follows the pointer, and nothing it passes over
            // is hovered, scrolled or carried meanwhile.
            self.pointer = position;
            return whole(divider.redraw);
        }
        // What was under the pointer and what is under it now are both read
        // off one layout: nothing between the two moments moved anything.
        let layout = layout::compute(self);
        let left = self.hovered_in(&layout);
        self.pointer = position;
        if let (Some(dialog), Some(placed)) = (&mut self.dialog, &layout.dialog) {
            if dialog.message_scroll.held() {
                let frame = &placed.frame;
                let before = dialog.message_scroll.offset();
                dialog
                    .message_scroll
                    .drag(frame.message_bar, x, y, frame.message_extent);
                let offset = dialog.message_scroll.offset() / frame.message_line_height
                    * frame.message_line_height;
                dialog.message_scroll.set(offset, frame.message_extent);
                return whole(before != dialog.message_scroll.offset());
            }
        }
        if self.menu_view.held() {
            return whole(self.drag_menu(x, y));
        }
        if self.settle_all_rows(&layout) {
            return Damage::Everything;
        }
        let reordering = self.carry_tab(&layout, x, y);
        let entered = self.hovered_in(&layout);
        let hover = if left == entered {
            Damage::Nothing
        } else {
            [left, entered]
                .into_iter()
                .flatten()
                .try_fold(Damage::Nothing, |damage, target| {
                    Some(damage.with(Damage::area(layout.hover_area(target)?)))
                })
                .unwrap_or(Damage::Everything)
        };
        let changed = whole(divider.redraw || reordering).with(hover);
        // A scrollbar is held rather than pressed: while it is held, the list
        // follows the pointer even when the pointer has left the bar.
        if self.press.armed() == Some(&Target::SidebarScrollbar) {
            let bar = layout.sidebar.bar;
            let extent = layout::sidebar_extent(self);
            return whole(self.sidebar_scroll.drag(bar, x, y, extent)).with(changed);
        }
        if self.press.armed() == Some(&Target::Scrollbar) {
            let table = layout.list.table;
            return whole(self.scroll.drag(table.bar, x, y, table.extent())).with(changed);
        }
        // Both have to happen: a pointer that has walked far enough begins a
        // drag whether or not it also crossed onto something else.
        let began = self.begin_drag();
        whole(began).with(changed)
    }

    /// Transitions a travelled row press into a pending Drag; the Wayland frontend retrieves it via
    /// take_drag() in the same event turn to supply the seat serial and drag icon surface.
    fn begin_drag(&mut self) -> bool {
        if self.projected_root() {
            return false;
        }
        let (Some((from_x, from_y)), Some((x, y))) = (self.press_at, self.pointer) else {
            return false;
        };
        let threshold = crate::theme::role_drag_threshold();
        if (x - from_x).abs() < threshold && (y - from_y).abs() < threshold {
            return false;
        }
        // The press has travelled, so it is no longer waiting to become a
        // drag: either it becomes one here or whatever it was holding has
        // been let go of already.
        self.press_at = None;
        let Some(&Target::Row(index)) = self.press.armed() else {
            return false;
        };
        let Some(entry) = self.row(index).cloned() else {
            return false;
        };
        // Clears press state once a drag starts: the gesture cannot become a click, and the
        // compositor delivers the eventual release to the drop target, not this window.
        self.cancel_press();
        self.note_carried(&entry);
        // Taking hold of any row in a multiple selection carries the whole
        // selection. Taking hold of an unselected row chooses and carries
        // only that row, exactly as an ordinary click would have.
        self.focus = Focus::List;
        if self.uses_listing_model() {
            if !self.is_selected(index) {
                self.select(index);
            }
            self.listing.drag = Some(entry);
            self.gather_listing_paths(
                crate::listing_worker::SelectionPurpose::Drag,
                crate::listing_model::PathFilter::Everything,
            );
            return true;
        }
        let entries = if self.is_selected(index) {
            self.selections().cloned().collect()
        } else {
            self.select(index);
            vec![entry.clone()]
        };
        self.drag = Some(Drag::of_many(entry, entries));
        true
    }

    pub fn take_drag(&mut self) -> Option<Drag> {
        self.drag.take()
    }

    /// Handles external drag motion separately from normal pointer tracking so hovering drags never
    /// trigger row selection, press arming, or outbound drags.
    pub fn drag_moved(&mut self, x: f64, y: f64) -> bool {
        let offered = self.offer_pinning(true);
        let target = self.drop_target_at(x, y);
        if target == self.drop_target {
            return offered;
        }
        self.drop_target = target;
        true
    }

    pub fn drag_left(&mut self) -> bool {
        self.offer_pinning(false) | self.drop_target.take().is_some()
    }

    /// What the two windows have agreed a drop here would do. Answers whether
    /// the window looks different for it, because the window says which of
    /// the two it is while the pointer is still over it.
    pub fn drag_action(&mut self, action: DropAction) -> bool {
        if self.drop_action == action {
            return false;
        }
        self.drop_action = action;
        self.drop_target.is_some()
    }

    pub fn drop_action(&self) -> DropAction {
        self.drop_action
    }

    pub fn drop_target(&self) -> Option<&DropTarget> {
        self.drop_target.as_ref()
    }

    fn drop_target_at(&self, x: f64, y: f64) -> Option<DropTarget> {
        // A panel that only chooses a file changes nothing on the disk, and a
        // window already doing one thing must not be given a second.
        if self.projected_root()
            || self.dialog.is_some()
            || self.network.panel_open()
            || self.busy.is_some()
        {
            return None;
        }
        let layout = layout::compute(self);
        if self.context_menu.is_none() {
            if let Some(pinned) = self.pinned_drop_at(&layout, x, y) {
                return pinned;
            }
        }
        match layout.target_at(x, y) {
            // Drops onto a folder target that folder except in Trash: folders in Trash lack restore
            // metadata, so drops there target the Trash root itself instead of a deleted subfolder.
            Some(Target::Row(index)) => {
                let entry = self.row(index)?;
                if entry.is_directory() && !self.in_trash() {
                    return Some(DropTarget {
                        into: entry.path.clone(),
                        name: entry.name.clone(),
                        mark: Some(Target::Row(index)),
                    });
                }
                self.open_folder_drop(&layout, x, y)
            }
            Some(Target::NetworkLocation(index)) => {
                if self.network.connections.get(index)?.location.read_only {
                    return None;
                }
                let (into, name) = self.sidebar_folder(Target::NetworkLocation(index))?;
                Some(DropTarget {
                    into,
                    name,
                    mark: Some(Target::NetworkLocation(index)),
                })
            }
            // The buttons on a device's row are part of the row to whoever is
            // carrying files: nothing is pressed by a drop.
            Some(
                Target::Volume(index)
                | Target::VolumeAction(index)
                | Target::VolumeSecondary(index),
            ) => {
                let volume = self.volumes.get(index)?;
                if volume.read_only || self.device_row_busy(volume) {
                    return None;
                }
                let (into, name) = self.sidebar_folder(Target::Volume(index))?;
                Some(DropTarget {
                    into,
                    name,
                    mark: Some(Target::Volume(index)),
                })
            }
            // A step or a tab that is the open folder is no other place to
            // put files; the list itself takes those.
            Some(Target::Crumb(index)) => {
                let (_, path, name) = layout.toolbar.crumbs.get(index)?;
                self.drop_elsewhere(path, name.clone(), Target::Crumb(index))
            }
            Some(Target::Tab(index) | Target::TabClose(index)) => {
                let path = self.tab_directories().get(index)?.to_path_buf();
                let name = self.tab_titles().into_iter().nth(index)?;
                self.drop_elsewhere(&path, name, Target::Tab(index))
            }
            Some(Target::Folder(index, _)) => {
                let row = self.folder_tree.row_at(index)?;
                let node = row.node?;
                Some(DropTarget {
                    into: node.id.1.clone(),
                    name: node.label.clone(),
                    mark: Some(if row.depth == 0 {
                        Target::Place(node.id.0)
                    } else {
                        Target::Folder(index, false)
                    }),
                })
            }
            Some(Target::Place(role)) => {
                let place = self.place_of(role)?;
                Some(DropTarget {
                    into: place.path.clone(),
                    name: place.name.clone(),
                    mark: Some(Target::Place(role)),
                })
            }
            _ => self.open_folder_drop(&layout, x, y),
        }
    }

    /// A landing in another folder the window names, unless files cannot be
    /// put there: a device read only through its owner, or a location
    /// connected read-only.
    fn drop_elsewhere(&self, into: &Path, name: String, mark: Target) -> Option<DropTarget> {
        let read_only = || {
            crate::network::location_of(self, into)
                .and_then(|index| self.network.connections.get(index))
                .is_some_and(|connection| connection.location.read_only)
        };
        (into != self.directory && !self.remote.projected(into) && !read_only()).then(|| {
            DropTarget {
                into: into.to_path_buf(),
                name,
                mark: Some(mark),
            }
        })
    }

    fn open_folder_drop(&self, layout: &layout::Layout, x: f64, y: f64) -> Option<DropTarget> {
        if self.searching() {
            return None;
        }
        layout.list.area.holds(x, y).then(|| DropTarget {
            into: self.directory.clone(),
            name: if self.in_trash() {
                ui::text("Trash").into()
            } else {
                files::display_name(&self.directory)
            },
            mark: None,
        })
    }

    /// Captures drop_target and drop_action at release before async path transfer begins, so
    /// subsequent drag_left or new hovering drags cannot alter the drop.
    pub fn drop_began(&mut self) -> bool {
        // A second read cannot replace the first drop's captured destination.
        if self.dropping.is_some() || self.drop_work.is_some() {
            self.drop_target = None;
            return false;
        }
        // Files are moved to Trash, never copied there.
        self.dropping = self
            .drop_target
            .take()
            .filter(|target| !target.trash() || self.drop_action == DropAction::Move)
            .map(|target| (target, self.drop_action));
        self.take_pins(
            self.dropping
                .as_ref()
                .is_some_and(|(target, _)| target.pins()),
        );
        self.offer_pinning(false);
        self.dropping.is_some()
    }

    pub fn drop_failed(&mut self, reason: impl Into<ui::Presented>) {
        self.dropping = None;
        self.take_pins(false);
        self.say_trouble(reason);
    }

    pub const SCROLL_ACTION: WidgetSource = widget_source!(Action);

    /// Take hold of whichever scrollbar was pressed, where the pointer is: on
    /// its thumb where it was pressed, or beside it with the thumb brought to
    /// the pointer at once.
    fn hold_scrollbar(&mut self, sidebar: bool) {
        let Some((x, y)) = self.pointer else {
            return;
        };
        self.tab_restore = None;
        let (x, y) = (f64::from(x), f64::from(y));
        if sidebar {
            let bar = layout::compute(self).sidebar.bar;
            let extent = layout::sidebar_extent(self);
            self.sidebar_scroll.press(bar, x, y, extent);
        } else {
            let table = layout::table(self);
            self.scroll.press(table.bar, x, y, table.extent());
        }
    }

    fn let_go_of_scrollbars(&mut self) {
        self.scroll.release();
        self.sidebar_scroll.release();
        self.menu_view.release();
        if let Some(dialog) = &mut self.dialog {
            dialog.message_scroll.release();
        }
    }

    fn clear_press_tracking(&mut self) {
        self.press_at = None;
        self.marquee = None;
        self.pressed_empty_list = false;
        self.press_modifiers = TextFieldModifiers::default();
        self.tab_reorder.cancel();
        self.forget_untaken_drag();
    }

    /// Let every list that held still under the pointer move on where the
    /// pointer has left it. `layout` is the window as it stands: what moves
    /// here are rows, and the panes they lie in stay where they are.
    fn settle_all_rows(&mut self, layout: &layout::Layout) -> bool {
        let over = |area: Rect, app: &Self| {
            app.pointer
                .is_some_and(|(x, y)| area.holds(f64::from(x), f64::from(y)))
        };
        let files = self.settle_file_rows_in(layout.list.body);
        let places = self.settle_network_rows_in(layout.sidebar.content);
        let sidebar = over(layout.sidebar.area, self);
        files | places | self.settle_sidebar_rows(sidebar)
    }

    pub fn pointer_left(&mut self) -> bool {
        self.leave_pointer() != Damage::Nothing
    }

    /// The pointer left the window. What of it looks different for that:
    /// as a rule only what was lit under it.
    pub fn leave_pointer(&mut self) -> Damage {
        let layout = layout::compute(self);
        let left = self.hovered_in(&layout);
        self.let_go_of_scrollbars();
        let was_armed = self.cancel_press();
        // A held divider stays held: the button is still down, and its
        // release comes back to this window.
        let was_on_divider = self.sidebar_split.leave();
        self.clear_press_tracking();
        self.pointer = None;
        self.stable_rows.release();
        if self.settle_all_rows(&layout) | was_armed | was_on_divider {
            return Damage::Everything;
        }
        left.map_or(Damage::Nothing, |target| {
            layout
                .hover_area(target)
                .map_or(Damage::Everything, Damage::area)
        })
    }

    /// Right-clicking the file list opens a row or directory context menu; right-clicking anywhere
    /// else only dismisses an open menu.
    pub fn secondary_press(&mut self) -> bool {
        if !self.file_manager_deferred() {
            self.note_file_manager_input();
        }
        // Another button while the divider is held changes nothing about
        // where it is, and nothing else either.
        if self.sidebar_split.is_held() || self.column_widths.held() {
            return false;
        }
        let gave_back = self.sidebar_split.give_keys_back();
        let changed = self.secondary_press_on_the_list();
        self.settle_file_rows() | changed | gave_back
    }

    fn secondary_press_on_the_list(&mut self) -> bool {
        let canceled = self.cancel_press();
        self.let_go_of_scrollbars();
        self.clear_press_tracking();
        self.last_click = None;

        let previous = self.context_menu.take();
        // The network panel stands over the list: a press inside it is
        // about the panel, never about the file it covers.
        if self.dialog.is_some() || self.network.panel_open() {
            return canceled || previous.is_some();
        }
        let Some((x, y)) = self.pointer else {
            return canceled || previous.is_some();
        };
        let layout = layout::compute(self);
        let (px, py) = (f64::from(x), f64::from(y));
        // Only the part of a row that is in sight answers: the row the
        // bottom of the list cuts through reaches on under the status bar.
        if layout.sidebar.area.holds(px, py) {
            return match self.sidebar_subject_at(&layout, px, py) {
                Some(subject) => self.open_sidebar_menu(subject, (x, y)),
                None => canceled || previous.is_some(),
            };
        }
        let on_row = layout
            .list
            .rows
            .iter()
            .find(|(row, _)| row.intersect(layout.list.body).holds(px, py))
            .map(|(_, index)| *index);
        if on_row.is_some_and(|index| !self.file_row_available(index)) {
            return true;
        }
        let about = match on_row {
            Some(index) => MenuAbout::Entry(index),
            None if layout.list.body.holds(px, py) => MenuAbout::Directory,
            None => return canceled || previous.is_some(),
        };

        self.focus = Focus::List;
        match about {
            // The toolbar button opens the menu about the choice; a press in
            // the list never does.
            MenuAbout::Directory | MenuAbout::Selection | MenuAbout::Sidebar => {
                self.clear_selection();
            }
            // Right-clicking an already-selected row keeps the whole selection; right-clicking an
            // unselected row selects only that row.
            MenuAbout::Entry(index) => {
                if !self.is_selected(index) {
                    self.select(index);
                }
            }
        }
        self.menu_view.reset();
        self.context_menu = Some(ContextMenu {
            about,
            at: (x, y),
            selected: None,
        });
        if self.menu_rows().is_empty() {
            self.context_menu = None;
            return canceled || previous.is_some();
        }
        self.capture_trash_menu();
        true
    }

    /// Retires any unconsumed drag when the initiating press ends, since a compositor will not
    /// grant a drag without an active press serial.
    fn forget_untaken_drag(&mut self) {
        crate::owned_work::retire(self.drag.take());
        self.abandon_listing_drag();
    }

    fn device_row_busy(&self, volume: &Volume) -> bool {
        volume.activity.is_some() || self.busy_device.as_deref() == Some(volume.title.as_str())
    }

    fn target_at_in(
        &self,
        pointer: Option<(i32, i32)>,
        layout: Option<&layout::Layout>,
    ) -> Option<Target> {
        let (x, y) = pointer?;
        let (fx, fy) = (f64::from(x), f64::from(y));
        if self
            .status_controls
            .blocked_at(self.control_now(), |rect| rect.holds(fx, fy))
        {
            return None;
        }
        if self.network.panel_open() {
            return crate::network::controls(self)
                .into_iter()
                .find(|(_, r, _)| r.holds(fx, fy))
                .map(|(id, _, _)| Target::Network(id));
        }
        let target = match layout {
            Some(layout) => layout.target_at(fx, fy),
            None => layout::compute(self).target_at(fx, fy),
        };
        self.file_target_available(target)
    }

    pub fn target_at(&self, pointer: Option<(i32, i32)>) -> Option<Target> {
        self.target_at_in(pointer, None)
    }

    pub fn hovered(&self) -> Option<Target> {
        self.target_at_in(self.pointer, None)
    }

    /// What is under the pointer now, read off `layout`, which is this
    /// window's as it stands: what one frame asks of every part it draws,
    /// without laying the window out again for each.
    pub fn hovered_in(&self, layout: &layout::Layout) -> Option<Target> {
        self.target_at_in(self.pointer, Some(layout))
    }

    /// The ordinary button under the pointer, for every hosting frontend's
    /// shared cursor. Rows, fields, breadcrumbs, column headings and the
    /// scrollbar keep their ordinary pointer because they are not buttons.
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        let target = self.hovered()?;
        let enabled = match target {
            Target::FilterClear => !self.filter.is_empty(),
            Target::SearchContents => self.can_search_subfolders(),
            Target::Back => self.can_go_back(),
            Target::Forward => self.can_go_forward(),
            Target::CancelTransfer => self.cancel_transfer_enabled(),
            Target::NetworkRetry => self.network_retry_enabled(),
            Target::PlacesRetry => self.places_trouble().is_some(),
            Target::InspectHolders(_) => self.holder_offer_enabled(),
            Target::Up => self.can_go_up(),
            Target::Actions => true,
            Target::Refresh
            | Target::NewFolder
            | Target::NewFile
            | Target::ViewButton(_)
            | Target::HiddenToggle
            | Target::ContextMenu(_) => true,
            Target::Tab(_) | Target::TabClose(_) | Target::NewTab => self.tabs_available(),
            Target::DialogButton(_) | Target::PermissionBit(_) | Target::ArchiveFormat(_) => {
                self.dialog_control_enabled(target)
            }
            Target::Network(control) => self.network.enabled(control),
            Target::NetworkManager | Target::NetworkAdd => true,
            Target::NetworkLocation(index) => self.network.connection_enabled(index),
            Target::NetworkDisconnect(index) => {
                self.network.can_disconnect(index) && self.network.connection_enabled(index)
            }
            Target::DialogCheckbox => {
                self.dialog_control_enabled(target)
                    && self.dialog.as_ref().is_some_and(|dialog| {
                        dialog.apply_all_label().is_some()
                            || dialog
                                .chooser
                                .as_ref()
                                .is_some_and(ProgramChooser::can_remember)
                    })
            }
            Target::Archive => self.archive_action_enabled(),
            Target::DevicePreferences => self.removable.is_some(),
            target @ (Target::Transfer(_)
            | Target::TransferImport(_)
            | Target::TransferDisconnect(_)) => self.transfer_enabled(target),
            Target::VolumeAction(index) => self.volumes.get(index).is_some_and(|volume| {
                self.device_row_available(volume)
                    && self.volume_action(volume).is_some()
                    && !self.device_row_busy(volume)
            }),
            Target::VolumeSecondary(index) => self.volumes.get(index).is_some_and(|volume| {
                self.device_row_available(volume)
                    && !self.device_row_busy(volume)
                    && self.removal_label(volume).is_some()
            }),
            Target::Crumb(_)
            | Target::PathField
            | Target::FilterField
            | Target::Heading(_)
            | Target::Row(_)
            | Target::Place(_)
            | Target::Pinned(_)
            | Target::PinnedGap(_)
            | Target::Folder(..)
            | Target::Volume(_)
            | Target::Scrollbar
            | Target::SidebarScrollbar
            | Target::Divider
            | Target::ColumnDivider(_)
            | Target::DialogAutoLock
            | Target::DialogField
            | Target::DialogRow(_) => return None,
        };
        Some(self.press.state(&target, Some(&target), enabled))
    }

    pub fn press(&mut self) -> bool {
        self.press_with_modifiers(TextFieldModifiers::default())
    }

    /// Handles primary press while retaining modifiers for release; single-selection chooser panels
    /// pass modifiers through without multi-select.
    pub fn press_with_modifiers(&mut self, modifiers: TextFieldModifiers) -> bool {
        if self.renaming() && !self.network.panel_open() {
            // The shell already offered a press inside the field to its input
            // controller. Consume an outside press even if the name is invalid.
            self.cancel_press();
            self.clear_press_tracking();
            if self.hovered() == Some(Target::DialogField) {
                self.place_dialog_caret();
            } else {
                self.confirm_dialog();
            }
            return true;
        }
        if !self.file_manager_deferred() {
            self.note_file_manager_input();
        }
        let over_folders = self.pointer.is_some_and(|(x, y)| {
            matches!(
                layout::compute(self).target_at(f64::from(x), f64::from(y)),
                Some(Target::Folder(..) | Target::Place(_))
            )
        });
        self.folder_keys = over_folders;
        let pin = match self.hovered() {
            Some(Target::Pinned(id)) => Some(id),
            _ => None,
        };
        self.focus_pin(pin);
        // As after a click in the list, the keys belong to what was pressed.
        if pin.is_some() {
            self.focus = Focus::List;
        }

        let divider = self.press_divider();
        if divider.taken {
            // The divider is held rather than pressed, as a scrollbar is:
            // nothing under the edges of its grip is clicked, chosen or
            // carried by this press.
            self.cancel_press();
            self.clear_press_tracking();
            self.press_modifiers = modifiers;
            return true;
        }
        if let Some(Target::ColumnDivider(index)) = self.hovered() {
            self.cancel_press();
            self.clear_press_tracking();
            self.let_go_of_scrollbars();
            self.press_modifiers = modifiers;
            self.press_column_divider(index);
            return true;
        }
        self.press_beside_the_divider(modifiers) | divider.redraw
    }

    fn press_beside_the_divider(&mut self, modifiers: TextFieldModifiers) -> bool {
        self.forget_untaken_drag();
        self.let_go_of_scrollbars();
        self.press_modifiers = modifiers;
        let placed = layout::compute(self).dialog;
        if let (Some(dialog), Some(placed), Some((x, y))) = (&mut self.dialog, placed, self.pointer)
        {
            let frame = placed.frame;
            if dialog.message_scroll.press(
                frame.message_bar,
                f64::from(x),
                f64::from(y),
                frame.message_extent,
            ) {
                let offset = dialog.message_scroll.offset() / frame.message_line_height
                    * frame.message_line_height;
                dialog.message_scroll.set(offset, frame.message_extent);
                self.press.cancel();
                self.press_at = None;
                self.pressed_empty_list = false;
                return true;
            }
        }
        let hovered = self.hovered();
        if self.sidebar_pointed_at() {
            let identity = hovered.and_then(|target| self.device_press_key(target));
            self.stable_devices.press(identity);
            // A place found meanwhile would move the rows below it, and the
            // folder rows are pressed by where they stand.
            self.stable_places.press(());
            self.hold_pins();
            if matches!(
                hovered,
                Some(
                    Target::Transfer(_) | Target::TransferImport(_) | Target::TransferDisconnect(_)
                )
            ) {
                self.remote.press();
            }
        }

        if self.dialog.is_some()
            && self.name_controls.as_ref().is_some_and(|(owner, guard)| {
                self.dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.identity == *owner)
                    && self.pointer.is_some_and(|(x, y)| {
                        guard.blocked_at(self.control_now(), |area| {
                            area.holds(f64::from(x), f64::from(y))
                        })
                    })
            })
        {
            self.cancel_press();
            return true;
        }
        if hovered.is_some_and(|target| {
            matches!(
                target,
                Target::DialogAutoLock
                    | Target::DialogField
                    | Target::DialogButton(_)
                    | Target::DialogCheckbox
                    | Target::PermissionBit(_)
                    | Target::ArchiveFormat(_)
            ) && !self.dialog_control_enabled(target)
        }) {
            self.cancel_press();
            return true;
        }
        let identity = match hovered {
            Some(Target::Row(index)) => self.row(index).map(|entry| entry.path.clone()),
            _ => None,
        };
        if self.in_trash()
            && hovered.is_some_and(|target| matches!(target, Target::Row(_) | Target::Scrollbar))
        {
            self.stable_trash.press(());
        }
        self.stable_rows.press(identity);
        self.folder_press = match hovered {
            Some(Target::Folder(index, _)) => self
                .folder_tree
                .row_at(index)
                .and_then(|row| row.node.map(|node| node.id.clone())),
            _ => None,
        };
        if self.context_menu.is_some() {
            if matches!(hovered, Some(Target::ContextMenu(_))) {
                return self.press.press(hovered);
            }
            let layout = layout::compute(self);
            let inside_menu = self.pointer.is_some_and(|(x, y)| {
                layout
                    .context_menu
                    .as_ref()
                    .is_some_and(|menu| menu.placed.holds(f64::from(x), f64::from(y)))
            });
            if inside_menu {
                let canceled = self.cancel_press();
                return self.press_menu_bar() | canceled;
            }
            self.context_menu = None;
            self.cancel_press();
            self.clear_press_tracking();
            self.settle_file_rows();
            return true;
        }
        let list = layout::compute(self).list;
        self.pressed_empty_list = hovered.is_none()
            && self.pointer.is_some_and(|(x, y)| {
                let (x, y) = (f64::from(x), f64::from(y));
                list.body.holds(x, y) && !list.rows.iter().any(|(area, _)| area.holds(x, y))
            });
        self.marquee = None;
        if self.pressed_empty_list {
            self.press_marquee(modifiers);
        }
        match hovered {
            Some(Target::Network(control)) => self.network.press(control),
            Some(Target::NetworkLocation(index) | Target::NetworkDisconnect(index)) => self
                .network
                .press(crate::network::Network::connection_control(index)),
            _ => {}
        }
        let changed = self.press.press(hovered);
        self.tab_reorder.cancel();
        if matches!(self.press.armed(), Some(Target::Tab(_))) {
            self.press_tab();
        }
        // A press on a row is a click until the pointer walks away from where
        // it landed, and a drag afterwards. Where it landed is remembered
        // here so that the walking can be measured against it.
        self.press_at = match self.press.armed() {
            Some(Target::Row(_)) if !self.in_trash() => self.pointer,
            _ => None,
        };
        if self.press.armed() == Some(&Target::Scrollbar) {
            self.hold_scrollbar(false);
            return true;
        }
        if self.press.armed() == Some(&Target::SidebarScrollbar) {
            self.hold_scrollbar(true);
            return true;
        }
        // Drawing a box is this press's own drag: without that it would select text.
        changed | self.marquee.is_some()
    }

    pub fn release(&mut self, time: u32) -> bool {
        let (changed, completed) = self.complete_press(time);
        if let Some(completed) = completed {
            self.activate_with_modifiers(completed.target, completed.double, completed.modifiers);
        }
        self.stable_rows.release();
        self.settle_all_rows(&layout::compute(self)) | changed
    }

    /// Handles primary release inside an embedded chooser: directories navigate in-place while a
    /// double-clicked file returns to the host panel.
    pub(crate) fn release_for_chooser(&mut self, time: u32) -> Option<PathBuf> {
        let chosen = self.resolve_chooser_press(time);
        self.settle_all_rows(&layout::compute(self));
        chosen
    }

    fn resolve_chooser_press(&mut self, time: u32) -> Option<PathBuf> {
        let (_, completed) = self.complete_press(time);
        let completed = completed?;
        if completed.double {
            if let Target::Row(index) = completed.target {
                // The completed press validated this observed raw identity.
                // Its selection transaction may still be preparing; the old
                // singleton cache must never answer for the clicked file.
                let entry = self.row(index).cloned();
                self.focus = Focus::List;
                self.select(index);
                if let Some(entry) = entry {
                    if entry.is_directory() {
                        self.go(&entry.path);
                    } else if entry.link && entry.facts == files::Facts::Pending {
                        // Whether this answers the question or is a folder
                        // to go into is known only once it is looked at.
                        self.resolve_link(&entry, true);
                    } else {
                        return self.remote_readable_path(&entry.path).then_some(entry.path);
                    }
                    return None;
                }
            }
        }
        self.activate_with_modifiers(completed.target, completed.double, completed.modifiers);
        None
    }

    fn complete_press(&mut self, time: u32) -> (bool, Option<CompletedPress>) {
        if self.sidebar_split.is_held() {
            return (self.release_divider(time), None);
        }
        if self.column_widths.held() {
            self.release_column_divider(time);
            return (true, None);
        }
        if self.release_tab() {
            return (true, None);
        }
        if self
            .dialog
            .as_mut()
            .is_some_and(|dialog| dialog.message_scroll.release())
        {
            self.press.cancel();
            self.clear_press_tracking();
            return (true, None);
        }
        if self.menu_view.release() {
            self.press.cancel();
            self.clear_press_tracking();
            return (true, None);
        }
        self.let_go_of_scrollbars();
        self.press_at = None;
        self.forget_untaken_drag();
        let modifiers = std::mem::take(&mut self.press_modifiers);
        let pressed_empty_list = std::mem::take(&mut self.pressed_empty_list);
        let marquee = self.marquee.take().filter(|_| !self.renaming());
        let hovered = self.hovered();
        let network_control = match hovered {
            Some(Target::Network(control)) => Some(control),
            Some(Target::NetworkLocation(index) | Target::NetworkDisconnect(index)) => {
                Some(crate::network::Network::connection_control(index))
            }
            _ => None,
        };
        let network_release = self.network.release(network_control);
        let device = self.stable_devices.release().flatten();
        self.stable_places.release();
        self.release_pins();
        self.remote.release();
        self.stable_trash.release();
        let captured = self.stable_rows.release().flatten();
        let folder = self.folder_press.take();
        let Some(mut target) = self.press.release(hovered.as_ref()) else {
            let canceled = self.cancel_press();
            if let Some(marquee) = marquee.filter(|marquee| marquee.drawn()) {
                self.choose_marquee(marquee);
                return (true, None);
            }
            let released_on_empty_list = pressed_empty_list
                && hovered.is_none()
                && self.pointer.is_some_and(|(x, y)| {
                    layout::compute(self)
                        .list
                        .body
                        .holds(f64::from(x), f64::from(y))
                });
            if released_on_empty_list && modifiers == TextFieldModifiers::default() {
                let changed = self.selection_count() > 0 || self.selected.is_some();
                self.clear_selection();
                self.last_click = None;
                return (changed || canceled, None);
            }
            return (canceled, None);
        };
        if matches!(
            target,
            Target::Volume(_)
                | Target::VolumeAction(_)
                | Target::VolumeSecondary(_)
                | Target::Transfer(_)
                | Target::TransferImport(_)
                | Target::TransferDisconnect(_)
        ) && (device.is_none() || self.device_press_key(target) != device)
        {
            return (true, None);
        }
        if network_control.is_some() && !network_release {
            return (true, None);
        }
        if let Target::Folder(index, _) = target {
            let live = self
                .folder_tree
                .row_at(index)
                .and_then(|row| row.node.map(|node| &node.id));
            if folder.as_ref() != live || folder.is_none() {
                return (true, None);
            }
        }
        if let (Target::Row(_), Some(path)) = (target, captured.as_ref()) {
            let Some(index) = self.row_index(path) else {
                return (true, None);
            };
            target = Target::Row(index);
        }
        if self.slow_name_click(target, time, modifiers) {
            self.begin_rename();
            return (true, None);
        }
        let double = self.was_double_click(time, target, modifiers);
        (
            true,
            Some(CompletedPress {
                target,
                double,
                modifiers,
            }),
        )
    }

    fn was_double_click(
        &mut self,
        time: u32,
        target: Target,
        modifiers: TextFieldModifiers,
    ) -> bool {
        if modifiers.shift || modifiers.control || modifiers.logo || modifiers.alt {
            self.last_click = None;
            return false;
        }
        let (x, y) = self.pointer.unwrap_or((0, 0));
        let double = self
            .last_click
            .is_some_and(|(last, last_x, last_y, last_target)| {
                last_target == target
                    && time.wrapping_sub(last) <= DOUBLE_CLICK_MILLISECONDS
                    && (x - last_x).abs() <= DOUBLE_CLICK_SLACK
                    && (y - last_y).abs() <= DOUBLE_CLICK_SLACK
            });
        // A double click is one gesture: the third click starts a new one
        // rather than counting as another double.
        self.last_click = if double {
            None
        } else {
            Some((time, x, y, target))
        };
        double
    }

    pub fn activate(&mut self, target: Target, double: bool) {
        self.activate_with_modifiers(target, double, TextFieldModifiers::default());
    }

    fn activate_with_modifiers(
        &mut self,
        target: Target,
        double: bool,
        modifiers: TextFieldModifiers,
    ) {
        if !self.status_controls.enabled(&target, self.control_now()) {
            return;
        }
        match target {
            Target::Tab(index) => self.show_tab(index),
            Target::TabClose(index) => self.close_tab(index),
            Target::NewTab => self.new_tab(),
            Target::NetworkRetry => {
                if self.network_retry_enabled() {
                    self.status_controls.reset();
                    self.network.show();
                }
            }
            Target::Network(id) => crate::network::activate_control(self, id),
            Target::NetworkLocation(index) => self.open_network_location(index),
            Target::NetworkDisconnect(index) => self.network.disconnect(index),
            Target::NetworkManager => self.network.show(),
            Target::CancelTransfer => {
                if !self.cancel_transfer_enabled() {
                    return;
                }
                // What stopping leaves behind depends on what is stopping, and
                // it is never instant: the line says what will be true once it
                // has stopped.
                let stopping = crate::paint::stopping_key(self.file_operation_kind());
                if self.cancel_file_operation() {
                    self.set_busy_owned(ui::key(stopping));
                }
            }
            Target::NetworkAdd => self.network.edit(false),
            Target::Transfer(index) => self.remote_primary(index),
            Target::TransferImport(index) => {
                self.remote_action(index, crate::remote_places::Intent::Import)
            }
            Target::TransferDisconnect(index) => self.remote_disconnect(index),
            Target::Actions => {
                if self.context_menu.take().is_some() {
                    self.settle_file_rows();
                } else {
                    // The pointer is on the toolbar, nowhere near the entries
                    // these rows act on, so the choice stands as it is.
                    let r = layout::compute(self).toolbar.rect(Target::Actions);
                    self.menu_view.reset();
                    self.context_menu = Some(ContextMenu {
                        about: MenuAbout::Selection,
                        at: (r.x, r.bottom()),
                        selected: None,
                    });
                    if self.menu_rows().is_empty() {
                        self.context_menu = None;
                    } else {
                        self.capture_trash_menu();
                    }
                }
            }
            Target::Back => self.go_back(),
            Target::Forward => self.go_forward(),
            Target::Up => self.go_up(),
            Target::NewFolder => self.begin_new_folder(),
            Target::NewFile => self.begin_new_file(),
            Target::Archive => self.begin_archive_action(),
            Target::ContextMenu(action) => self.activate_context_menu(action),
            Target::FilterClear => self.clear_search(),
            Target::SearchContents => self.toggle_search_contents(),
            Target::Refresh => {
                if self.searching() {
                    self.restart_active_search();
                    return;
                }
                let retry_source = self.retry_remote_discovery();
                self.notice.clear();
                self.reread();
                self.ask(Request::Space {
                    path: self.directory.clone(),
                });
                self.say_quiet_key(if retry_source {
                    "Refreshing the phone and camera source list…"
                } else {
                    "Reread this directory."
                });
            }
            Target::ViewButton(view) => self.set_view(view),
            Target::HiddenToggle => self.toggle_hidden(),
            Target::Crumb(index) => {
                // The index is a step as laid out, which a path too long for
                // the bar has dropped steps from the front of; the full trail
                // would name a different directory.
                let crumbs = layout::compute(self).toolbar.crumbs;
                if let Some((_, path, _)) = crumbs.get(index) {
                    self.go(path);
                }
            }
            Target::PathField => {
                // The first click on a path bar selects the whole path, which
                // is what makes replacing it one gesture. Clicking again in
                // the field it already has is a click at a place in the text.
                if self.focus == Focus::Path {
                    self.place_caret(Focus::Path);
                } else {
                    self.focus = Focus::Path;
                    self.path.select_all();
                }
            }
            Target::FilterField => {
                let already = self.focus == Focus::Filter;
                self.focus = Focus::Filter;
                if already || !self.filter.is_empty() {
                    self.place_caret(Focus::Filter);
                }
            }
            Target::Heading(column) => self.sort_by(column),
            Target::Row(index) => {
                if !self.file_row_available(index) {
                    return;
                }
                self.focus = Focus::List;
                if double {
                    self.select(index);
                    self.open_selection();
                } else if modifiers.shift {
                    self.select_range(index, modifiers.control);
                } else if modifiers.control {
                    self.toggle_selection(index);
                } else {
                    self.select(index);
                }
            }
            Target::Folder(index, disclosure) => {
                if let Some(id) = self
                    .folder_tree
                    .row_at(index)
                    .and_then(|r| r.node.map(|node| node.id.clone()))
                {
                    self.folder_keys = true;
                    let event = if disclosure {
                        self.folder_tree.toggle(&id)
                    } else {
                        self.folder_tree.select(&id);
                        crate::tree::Event::Selected(id)
                    };
                    self.folder_event(event);
                }
            }
            Target::Place(role) => {
                if let Some(place) = self.place_of(role) {
                    self.go(&place.path.clone());
                }
            }
            Target::Pinned(id) => self.open_pin(id),
            Target::PlacesRetry => {
                if self.place_discovery.trouble().is_some() {
                    self.discover_places();
                }
            }
            Target::DevicePreferences => {
                self.open_device_preferences();
            }
            Target::Volume(index) | Target::VolumeAction(index) => {
                self.volume_primary(index);
            }
            Target::VolumeSecondary(index) => {
                self.volume_secondary(index);
            }
            // Held and moved rather than clicked.
            Target::Scrollbar
            | Target::SidebarScrollbar
            | Target::Divider
            | Target::ColumnDivider(_)
            // Only ever where something carried would land.
            | Target::PinnedGap(_) => {}
            Target::DialogField => {
                self.focus_unlock_input(false);
                self.place_dialog_caret();
            }
            Target::DialogAutoLock => {
                self.focus_unlock_input(true);
                self.place_dialog_caret();
            }
            Target::DialogButton(index) => self.dialog_button(index),
            Target::PermissionBit(bit) => self.press_permission_bit(bit),
            Target::ArchiveFormat(index) => self.choose_archive_format(index),
            Target::InspectHolders(identity) => self.begin_volume_holders(identity),
            Target::DialogRow(row) => {
                if let Some(chooser) = self
                    .dialog
                    .as_mut()
                    .and_then(|dialog| dialog.chooser.as_mut())
                {
                    if row < chooser.shown.len() {
                        chooser.selected = row;
                    }
                }
                if double {
                    self.confirm_dialog();
                }
            }
            Target::DialogCheckbox => {
                if let Some(dialog) = self
                    .dialog
                    .as_mut()
                    .filter(|dialog| dialog.apply_all_label().is_some())
                {
                    dialog.apply_all = !dialog.apply_all;
                }
                if let Some(chooser) = self
                    .dialog
                    .as_mut()
                    .and_then(|dialog| dialog.chooser.as_mut())
                {
                    if chooser.can_remember() {
                        chooser.always = !chooser.always;
                    }
                }
            }
        }
    }

    pub const SORT_ACTION: WidgetSource = widget_source!(Action);

    pub fn sort_by(&mut self, column: Column) {
        self.note_file_manager_input();
        let keep = self.remember_selection();
        if let Some(search) = &mut self.file_search {
            if !search.sorted {
                search.sorted = true;
                self.sort = Sort::new(column, column.natural_order());
            } else {
                self.sort = self.sort.toggled(column, column.natural_order());
            }
        } else {
            self.sort = self.sort.toggled(column, column.natural_order());
        }
        // Only a search has folders to order by, so that order ends with it,
        // and only Trash has what its own columns say.
        let trash_only = matches!(self.sort.column, Column::Original | Column::Deleted);
        if self.in_trash() {
            self.trash_sort = trash_only.then_some(self.sort);
        }
        if self.sort.column != Column::Location && !trash_only && self.sort != self.folder_sort {
            let sort = self.sort;
            self.folder_sort = sort;
            self.remember_preference(move |kept| kept.set_sort(sort));
        }
        self.rebuild(keep);
    }

    pub const VOLUME_ACTION: WidgetSource = widget_source!(Action);

    /// The word on a volume's first button in this window, or the room it
    /// keeps while something is happening to the volume; see
    /// [`Volume::primary_room`].
    #[must_use]
    pub fn volume_action_room(&self, volume: &Volume) -> Option<&'static str> {
        volume.primary_room()
    }

    #[must_use]
    pub fn volume_action(&self, volume: &Volume) -> Option<&'static str> {
        volume
            .activity
            .is_none()
            .then(|| self.volume_action_room(volume))
            .flatten()
    }

    #[must_use]
    pub fn removal_room(&self, volume: &Volume) -> Option<&'static str> {
        crate::removable::secondary_room(volume)
    }

    #[must_use]
    pub fn removal_label(&self, volume: &Volume) -> Option<&'static str> {
        crate::removable::secondary_label(volume)
    }

    pub fn volume_primary(&mut self, index: usize) {
        let Some(volume) = self.volumes.get(index).cloned() else {
            return;
        };
        if !self.device_row_available(&volume) {
            return;
        }
        // Opening a mounted volume is only going somewhere, and going
        // somewhere is always allowed.
        if !volume.state.mounted() && self.working() {
            return;
        }
        // A row is acted on by its service attachment, so a press cannot
        // reach a disk that arrived after the row was drawn.
        let Some(ask) = crate::removable::primary(&volume) else {
            return;
        };
        match ask {
            crate::removable::Ask::Unlock(attachment) => {
                self.ask_passphrase(&volume, attachment);
            }
            crate::removable::Ask::Open(attachment) => {
                // Going where it is already mounted needs nothing of the
                // service; going anywhere else is its answer to give.
                if let Some(at) = volume.open_path() {
                    let path = PathBuf::from(at);
                    self.go(&path);
                } else {
                    self.start_device_work(
                        &volume,
                        "Opening {name}…",
                        crate::removable::Ask::Open(attachment).request(None),
                    );
                }
            }
            ask => {
                let label = match ask {
                    crate::removable::Ask::Mount(_) => "Mounting {name}…",
                    _ => "Working on {name}…",
                };
                self.start_device_work(&volume, label, ask.request(None));
            }
        }
    }

    /// Prompts for the volume passphrase in this window's own protected field beside the device
    /// row, preventing duplicate prompts across windows.
    fn ask_passphrase(&mut self, volume: &Volume, attachment: dev::Attachment) {
        let named = if volume.device.is_empty() {
            volume.title.clone()
        } else {
            volume.device.clone()
        };
        let mut dialog = Dialog::new(
            DialogKind::Passphrase {
                device: volume.device.clone(),
                attachment,
            },
            ui::format_presented(
                "Unlock {name}",
                &[("name", &(volume.title).to_string())],
                "Unlock",
                volume.title.clone(),
            ),
            ui::Presented::with_detail(
                ui::key("device.encrypted.detail"),
                format!("{}\n{}", named, volume.detail),
            ),
        )
        .with_field(Field::secret())
        .confirming(ui::key("Unlock"));
        dialog.unlock_other = Some(Field::new("0"));
        self.dialog = Some(dialog);
    }

    fn focus_unlock_input(&mut self, auto_lock: bool) {
        if let Some(dialog) = &mut self.dialog {
            dialog.key_focus = None;
            if dialog.auto_lock_focused != auto_lock {
                dialog.focus_auto_lock(auto_lock);
                self.window_paste = None;
            }
        }
    }

    fn start_device_work(&mut self, volume: &Volume, doing: &'static str, request: dev::Request) {
        self.wait_for_owned(
            &volume.title,
            ui::format_presented(
                doing,
                &[("name", &volume.title)],
                "Device information",
                volume.title.clone(),
            ),
        );
        self.ask(Request::Device(request));
    }

    pub const VOLUME_SECONDARY_ACTION: WidgetSource = widget_source!(Action);

    pub fn volume_secondary(&mut self, index: usize) {
        let Some(volume) = self.volumes.get(index).cloned() else {
            return;
        };
        if !self.device_row_available(&volume) {
            return;
        }
        // Defense-in-depth guard: refuses system volumes and non-disk-manager windows here rather
        // than relying solely on layout hiding the button.
        if self.removal_label(&volume).is_none() {
            return;
        }
        if self.working() {
            return;
        }
        let Some(ask) = crate::removable::secondary(&volume) else {
            return;
        };
        // Whole-drive removals plan first and only leave the drive after user confirmation
        // (leave_before_reviewed_removal), so cancelling keeps the current directory.
        if !matches!(ask, crate::removable::Ask::Plan(_)) {
            self.leave_before_removal(&volume);
        }
        let doing = match &ask {
            crate::removable::Ask::Unmount(_) => "Unmounting {name}…",
            crate::removable::Ask::Lock(_) => "Locking {name}…",
            crate::removable::Ask::CloseImage(_) => "Closing {name}…",
            crate::removable::Ask::Plan(_) => "Checking {name}…",
            _ => "Working on {name}…",
        };
        self.start_device_work(&volume, doing, ask.request(None));
    }

    /// Navigates away and cancels size/preview holds before unmount/lock so this window does not
    /// cause EBUSY (external open files still refuse cleanly to protect unwritten data);
    /// whole-drive actions leave all mounts on that drive.
    fn leave_before_removal(&mut self, row: &Volume) {
        let mut mounts: Vec<PathBuf> = row.open_path().map(PathBuf::from).into_iter().collect();
        if row.whole_drive && row.drive.is_some() {
            mounts.extend(
                self.volumes
                    .iter()
                    .filter(|other| !other.whole_drive && other.drive == row.drive)
                    .filter_map(|other| other.open_path().map(PathBuf::from)),
            );
            // Also leaves hidden drive mounts omitted from the sidebar list (e.g. udisks2 may
            // classify a disk-image filesystem as a system mount).
            if let (Some(snapshot), Some(drive)) = (self.removable.as_ref(), row.drive.as_ref()) {
                mounts.extend(
                    snapshot
                        .volumes
                        .iter()
                        .filter(|volume| &volume.drive == drive)
                        .filter_map(|volume| volume.mount_point.clone()),
                );
            }
        }
        let standing_inside = mounts.iter().any(|at| self.directory.starts_with(at));
        self.leave_removal_directory(standing_inside);
    }

    fn leave_before_reviewed_removal(&mut self, scope: &dev::RemovalScope) {
        let standing_inside = scope
            .volumes
            .iter()
            .filter_map(|volume| volume.mount_point.as_ref())
            .any(|at| self.directory.starts_with(at));
        self.leave_removal_directory(standing_inside);
    }

    fn leave_removal_directory(&mut self, standing_inside: bool) {
        if standing_inside {
            let home = self.home.clone();
            // Home is the departure, even if its own listing later fails.
            // Ordinary go() checks a directory asynchronously first; removal
            // must retire this listing and its native lease before disk work.
            self.back.push(self.current_history_stop());
            self.forward.clear();
            self.select_folder(&home);
            self.enter(&home);
        } else {
            self.move_on();
        }
    }

    /// Displays the device service's removal plan before execution so shared-power impacts (e.g.
    /// multi-slot card readers powering down another card) warn before data loss.
    fn ask_removal(&mut self, plan: dev::RemovalPlan, scope: Option<dev::RemovalScope>) {
        self.finish_device_work();
        let Some(action) = plan.action else {
            self.say_quiet(ui::removal_presentation(&plan));
            return;
        };
        let Some(scope) = scope else {
            self.notice
                .say(Words::trouble(dev::LEGACY_REMOVAL_REFUSAL.to_owned()));
            return;
        };
        self.cancel_press();
        self.dialog = Some(
            Dialog::new(
                DialogKind::ConfirmRemoval {
                    drive: plan.drive.clone(),
                    action,
                    scope,
                    stale: false,
                },
                ui::key(ui::removal_key(action)),
                ui::removal_presentation(&plan),
            )
            .confirming(ui::key(ui::removal_key(action))),
        );
    }

    pub const DEVICE_PREFERENCES_ACTION: WidgetSource = widget_source!(Action);

    /// Configures auto-mount and auto-open separately: auto-open defaults off so arriving media
    /// never steals focus over active typing.
    pub fn open_device_preferences(&mut self) {
        let Some(snapshot) = self.removable.as_ref() else {
            self.say_quiet_key(crate::removable::SERVICE_UNAVAILABLE);
            return;
        };
        let preferences = snapshot.preferences;
        let mounting = ui::key(if preferences.automatic_mount {
            "New USB drives, memory cards and other removable media are mounted as soon as they are connected."
        } else {
            "Removable media is not mounted until you ask for it."
        });
        let windows = ui::key(if preferences.open_window {
            "A window is opened on each one."
        } else {
            "No window is opened; the arrival notice and this list are how you reach them."
        });
        self.dialog = Some(
            Dialog::new(
                DialogKind::DevicePreferences,
                ui::key("Removable devices"),
                ui::key("device.preferences.message")
                    .with_message_argument("mounting", mounting)
                    .with_message_argument("windows", windows),
            )
            .confirming(ui::key(if preferences.automatic_mount {
                "Stop Mounting Automatically"
            } else {
                "Mount Automatically"
            }))
            .with_alternative(ui::key(if preferences.open_window {
                "Stop Opening Windows"
            } else {
                "Open Windows Automatically"
            }))
            .cancelling(ui::key("Close")),
        );
    }

    pub const DIALOG_ACTION: WidgetSource = widget_source!(Action);

    fn dialog_button(&mut self, index: usize) {
        if !self.dialog_control_enabled(Target::DialogButton(index)) {
            return;
        }
        let Some(dialog) = &self.dialog else { return };
        if let Some(question) = dialog.conflict() {
            match index
                .checked_sub(1)
                .and_then(|at| question.choices().get(at).copied())
            {
                Some(choice) => self.answer_conflict(choice),
                None => self.cancel_dialog(),
            }
            return;
        }
        if dialog.confirm_index() == Some(index) {
            self.confirm_dialog();
        } else if dialog.alternative_index() == Some(index) {
            self.take_alternative();
        } else {
            self.cancel_dialog();
        }
    }

    /// Executes the dialog's middle alternative action; if a dialog without one somehow reaches
    /// here, closes safely instead of acting.
    pub fn take_alternative(&mut self) {
        if self.properties_dialog_open() {
            self.take_properties_alternative();
            return;
        }
        if self.holders_dialog_open() {
            self.stop_holders_search();
            return;
        }
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.kind, DialogKind::OpenWith { .. }))
        {
            self.retry_open_with();
            return;
        }
        self.window_paste = None;
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        match dialog.kind {
            DialogKind::NetworkClose => {
                if self.network.saving() {
                    self.dialog = Some(dialog);
                    return;
                }
                self.network.discard_drafts();
                self.network.closing = false;
                self.exit = true;
            }
            DialogKind::ConfirmRun { path } => {
                let name = files::display_name(&path);
                self.hand_to_handler(path, &name, crate::open_file::Checks::default());
            }
            DialogKind::DevicePreferences => {
                self.set_device_preferences(|preferences| {
                    preferences.open_window = !preferences.open_window;
                });
            }
            DialogKind::ConfirmPermanent { paths, items, .. } => {
                self.retire_listing_dialog_value(dialog.identity, (paths, items));
            }
            DialogKind::ConfirmDelete { paths } | DialogKind::CreateArchive { paths } => {
                self.retire_listing_dialog_value(dialog.identity, paths);
            }
            DialogKind::ConfirmRemoval { .. }
            | DialogKind::ConfirmDisguised { .. }
            | DialogKind::ImportDestination { .. }
            | DialogKind::Passphrase { .. }
            | DialogKind::NewFolder
            | DialogKind::NewFile
            | DialogKind::Rename { .. }
            | DialogKind::RenameMany { .. }
            | DialogKind::PinLabel { .. }
            | DialogKind::RestoreTo { .. }
            | DialogKind::ExtractArchive { .. }
            | DialogKind::ArchivePassphrase { .. }
            | DialogKind::OpenWith { .. }
            | DialogKind::Notice
            | DialogKind::ConfirmCrossVolume { .. }
            | DialogKind::Conflict { .. }
            | DialogKind::Properties
            | DialogKind::VolumeHolders
            | DialogKind::Preview
            | DialogKind::Look { .. } => {}
        }
    }

    /// Sends preference changes to the device service without local optimistic mutation, preventing
    /// cross-window drift if saving fails.
    fn set_device_preferences(&mut self, change: impl FnOnce(&mut dev::Preferences)) {
        let Some(snapshot) = self.removable.as_ref() else {
            return;
        };
        let mut preferences = snapshot.preferences;
        change(&mut preferences);
        self.ask(Request::Device(dev::Request::SetPreferences {
            preferences,
        }));
    }

    /// Dismisses the dialog; cancelled passphrase prompts are recorded as closed so refreshes do
    /// not re-prompt until user retry or device re-arrival.
    pub fn cancel_dialog(&mut self) {
        let renaming = self.renaming();
        if renaming {
            // Keep a worker's explanation available after leaving the field.
            if let Some(reason) = self
                .dialog
                .as_ref()
                .filter(|edit| edit.rename_failed)
                .and_then(|edit| {
                    edit.localized_slot(5)
                        .or_else(|| edit.complaint.clone().map(Into::into))
                })
            {
                self.say_trouble(reason);
            }
        }
        self.cancel_dialog_now();
        if renaming {
            self.settle_file_rows();
        }
        self.raise_waiting_question();
    }

    fn retire_if_listing_dialog(&mut self) -> bool {
        if self.dialog.as_ref().is_some_and(Dialog::is_listing_dialog) {
            if let Some(dialog) = self.dialog.take() {
                self.retire_listing_dialog(dialog);
            }
            return true;
        }
        false
    }

    pub(super) fn foreground_dialog_refusal(&self) -> Option<ui::Presented> {
        if !self.worker_available {
            Some(
                ui::key(
                    "This window can no longer reach its workers. Close and reopen File Explorer.",
                )
                .into(),
            )
        } else if self.busy.is_some() || self.pending_work.is_some() {
            Some(ui::key("One thing at a time — this is still working.").into())
        } else {
            None
        }
    }

    fn cancel_dialog_now(&mut self) {
        if self.properties_dialog_open() {
            self.close_properties_dialog();
            return;
        }
        if self.holders_dialog_open() {
            self.close_holders_dialog();
            return;
        }
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.kind, DialogKind::ConfirmCrossVolume { .. }))
        {
            self.dialog = None;
            self.cross_volume_cancelled();
            return;
        }
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.conflict().is_some())
        {
            self.stop_at_conflict();
            return;
        }
        self.window_paste = None;
        if self.close_look() || self.retire_if_listing_dialog() {
            return;
        }
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.kind == DialogKind::NetworkClose)
        {
            self.network.closing = false;
            self.network.close_saving = false;
            self.network.resume();
            self.network.close_question = None;
            self.dialog = None;
            return;
        }
        if let Some(Dialog {
            kind: DialogKind::Passphrase { attachment, .. },
            ..
        }) = self.dialog.take()
        {
            self.ask(Request::Device(dev::Request::DeclineUnlock {
                volume: attachment,
            }));
        }
    }

    fn confirm_name_dialog(&mut self) -> bool {
        let Some(dialog) = &self.dialog else {
            return false;
        };
        let directory = dialog
            .create_directory
            .as_ref()
            .unwrap_or(&self.directory)
            .clone();
        let asynchronous = matches!(
            dialog.kind,
            DialogKind::Rename { .. } | DialogKind::NewFile | DialogKind::NewFolder
        );
        if !asynchronous {
            return false;
        }
        if dialog.busy() {
            return true;
        }
        let typed = dialog
            .field
            .as_ref()
            .map_or_else(String::new, |field| field.text().to_owned());
        if let DialogKind::Rename { path } = &dialog.kind {
            if path.file_name().is_some_and(|name| {
                name.to_string_lossy()
                    .chars()
                    .filter(|c| !c.is_control())
                    .eq(typed.chars())
            }) {
                self.finish_rename(dialog.rename_next, None);
                return true;
            }
        }
        let refusal = files::name_complaint(&typed)
            .map(Into::into)
            .or_else(|| self.foreground_dialog_refusal());
        if let Some(reason) = refusal {
            let dialog = self.dialog.as_mut().unwrap();
            dialog.rename_next = None;
            dialog.set_complaint(Some(reason));
            return true;
        }
        self.window_paste = None;
        let request = match &self.dialog.as_ref().unwrap().kind {
            DialogKind::Rename { path } => {
                let path = path.clone();
                self.set_busy_owned(ui::key("Renaming…"));
                Request::Rename { path, name: typed }
            }
            kind => {
                let folder = *kind == DialogKind::NewFolder;
                self.dialog.as_mut().unwrap().create_directory = Some(directory.clone());
                self.wait_owned(ui::key("Creating…"));
                Request::Create {
                    directory,
                    name: typed,
                    folder,
                }
            }
        };
        let target = match &request {
            Request::Create {
                directory, name, ..
            } => Some(directory.join(name)),
            Request::Rename { path, name } => Some(path.with_file_name(name)),
            _ => None,
        };
        self.ask(request);
        let admitted = self.pending_file_identity();
        let revision = self.intent_revision;
        if let Some(dialog) = &mut self.dialog {
            dialog.name_attempt = admitted;
            dialog.name_selection = admitted.and(target.map(|path| (revision, path)));
        }
        true
    }

    pub(crate) fn dialog_control_enabled(&self, target: Target) -> bool {
        let Some(dialog) = &self.dialog else {
            return true;
        };
        if dialog.confirm_index().map(Target::DialogButton) == Some(target)
            && !self.removal_review_complete()
        {
            return false;
        }
        if dialog.kind == DialogKind::Properties && !self.permission_control_enabled(target) {
            return false;
        }
        if dialog.kind == DialogKind::VolumeHolders && !self.holder_control_enabled(target) {
            return false;
        }
        if dialog.kind == DialogKind::NetworkClose
            && self.network.saving()
            && (dialog.confirm_index().map(Target::DialogButton) == Some(target)
                || dialog.alternative_index().map(Target::DialogButton) == Some(target))
        {
            return false;
        }
        if let (Some(question), Target::DialogButton(index)) = (dialog.conflict(), target) {
            let offered = index
                .checked_sub(1)
                .and_then(|at| question.choices().get(at).copied());
            if offered.is_some_and(|choice| !question.conflict.allows(choice)) {
                return false;
            }
        }
        if dialog.busy()
            && (matches!(
                target,
                Target::DialogField | Target::DialogAutoLock | Target::ArchiveFormat(_)
            ) || dialog.confirm_index().map(Target::DialogButton) == Some(target))
        {
            return false;
        }
        self.name_controls
            .as_ref()
            .filter(|(owner, _)| *owner == dialog.identity)
            .is_none_or(|(_, guard)| guard.enabled(&target, self.control_now()))
    }

    fn removal_review_complete(&self) -> bool {
        if !self.dialog.as_ref().is_some_and(|dialog| {
            matches!(dialog.kind, DialogKind::ConfirmRemoval { stale: false, .. })
        }) {
            return true;
        }
        layout::compute(self).dialog.is_some_and(|placed| {
            let frame = placed.frame;
            frame
                .message_first
                .saturating_add(frame.lines.len())
                .saturating_mul(frame.message_line_height)
                >= frame.message_extent.content
                && frame
                    .lines
                    .iter()
                    .all(|(line, _)| line.intersect(frame.message) == *line)
        })
    }

    fn cancel_removal_review_press(&mut self) -> bool {
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.kind, DialogKind::ConfirmRemoval { .. }))
        {
            self.cancel_press()
        } else {
            false
        }
    }

    fn name_complaint(&mut self, identity: u64, reason: impl Into<ui::Presented>) -> bool {
        let Some(dialog) = &self.dialog else {
            return false;
        };
        if dialog.name_attempt != Some(identity) {
            return false;
        }
        let dialog = self.dialog.as_mut().unwrap();
        dialog.name_attempt = None;
        dialog.rename_next = None;
        self.set_dialog_complaint(Some(reason.into()));
        true
    }

    fn set_dialog_complaint(&mut self, reason: Option<ui::Presented>) {
        self.change_dialog_guarded(|dialog| dialog.set_complaint(reason));
    }

    pub(super) fn observe_dialog_controls(
        &mut self,
        owner: u64,
        before: Vec<(Target, Rect)>,
        after: Vec<(Target, Rect)>,
    ) {
        let now = self.control_now();
        let mut guard = self
            .name_controls
            .take()
            .filter(|(old, _)| *old == owner)
            .map_or_else(Default::default, |(_, guard)| guard);
        guard.observe(0, before, now);
        guard.observe(1, after, now);
        self.name_controls = Some((owner, guard));
        self.cancel_press();
    }

    fn change_dialog_guarded(&mut self, change: impl FnOnce(&mut Dialog)) {
        let Some(owner) = self.dialog.as_ref().map(Dialog::identity) else {
            return;
        };
        if self.renaming() {
            change(self.dialog.as_mut().unwrap());
            return;
        }
        let controls = |app: &Self| {
            let placed = layout::compute(app).dialog.unwrap();
            placed
                .frame
                .buttons
                .into_iter()
                .enumerate()
                .map(|(index, area)| (Target::DialogButton(index), area))
                .chain([
                    (Target::DialogField, placed.field),
                    (Target::DialogAutoLock, placed.auto_lock),
                ])
                .collect::<Vec<_>>()
        };
        let before = controls(self);
        change(self.dialog.as_mut().unwrap());
        let after = controls(self);
        self.observe_dialog_controls(owner, before, after);
    }

    fn reject_dialog(&mut self, mut dialog: Dialog, reason: impl Into<ui::Presented>) {
        dialog.set_complaint(Some(reason.into()));
        self.dialog = Some(dialog);
    }

    fn start_extract(&mut self, archive: PathBuf, into: PathBuf, password: Option<String>) {
        if self.working() {
            return;
        }
        self.wait_measured_owned(ui::owned(
            "Extracting {name}…",
            &[("name", &files::display_name(&archive))],
        ));
        self.ask(Request::ExtractArchive {
            archive,
            into,
            password,
        });
    }

    pub(super) fn volume_title(
        &self,
        attachment: &dev::Attachment,
        fallback: impl FnOnce() -> String,
    ) -> String {
        self.volumes
            .iter()
            .find(|volume| volume.attachment.as_ref() == Some(attachment))
            .map_or_else(fallback, |volume| volume.title.clone())
    }

    pub fn confirm_dialog(&mut self) {
        self.confirm_dialog_now();
        self.raise_waiting_question();
    }

    fn confirm_dialog_now(&mut self) {
        if !self.removal_review_complete()
            || self.dialog.as_ref().is_some_and(|dialog| {
                matches!(dialog.kind, DialogKind::ConfirmRemoval { .. }) && dialog.busy()
            })
        {
            return;
        }
        if self.properties_dialog_open() {
            self.apply_permissions_draft();
            return;
        }
        if self.holders_dialog_open() {
            self.close_holders_dialog();
            return;
        }
        if self.confirm_bulk_rename() || self.confirm_look() {
            return;
        }
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.kind == DialogKind::NetworkClose)
        {
            if self.network.saving() {
                return;
            }
            self.network.save_for_close();
            self.network.close_saving = self.network.saving();
            if let Some(dialog) = &mut self.dialog {
                dialog.waiting = self.network.saving();
                dialog.set_complaint(
                    (!self.network.error.is_empty()).then(|| self.network.error_presentation()),
                );
            }
            return;
        }
        if self.confirm_name_dialog() {
            return;
        }
        self.window_paste = None;
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let typed = dialog
            .field
            .as_ref()
            .map(|field| field.text().to_owned())
            .unwrap_or_default();
        match &mut dialog.kind {
            DialogKind::ConfirmPermanent { items, .. } => {
                if self.working() || self.refuse_unreadable_trash(items) {
                    self.retire_listing_dialog(dialog);
                    return;
                }
                let request = if items.is_empty() {
                    let Some(prepared) = dialog.prepared_deletion.take() else {
                        self.retire_listing_dialog(dialog);
                        return;
                    };
                    Request::PermanentDelete { prepared }
                } else {
                    Request::PurgeTrash {
                        items: std::mem::take(items),
                    }
                };
                self.set_busy_owned(ui::key("Permanently deleting…"));
                self.submit_listing_dialog(dialog.identity, request);
                self.retire_listing_dialog(dialog);
                return;
            }
            DialogKind::ConfirmDelete { paths } => {
                if self.working() {
                    self.retire_listing_dialog(dialog);
                    return;
                }
                let paths = std::mem::take(paths);
                let message = trash_move_waiting(&paths);
                if paths.len() == 1 {
                    self.wait_owned(message);
                } else {
                    self.wait_measured_owned(message);
                }
                let request = if paths.len() == 1 {
                    Request::Delete {
                        path: paths.into_iter().next().expect("one path"),
                    }
                } else {
                    Request::DeleteMany { paths }
                };
                self.submit_listing_dialog(dialog.identity, request);
                self.retire_listing_dialog(dialog);
                return;
            }
            DialogKind::CreateArchive { .. } => {
                if let Err(reason) = archive::check_creation_name_presented(&typed) {
                    self.reject_dialog(dialog, reason);
                    return;
                }
                let destination = self.directory.join(&typed);
                if dialog.checked_destination.as_deref() != Some(destination.as_path()) {
                    self.check_destination(dialog, &destination);
                    return;
                }
                if self.working() {
                    self.retire_listing_dialog(dialog);
                    return;
                }
                let DialogKind::CreateArchive { paths } = &mut dialog.kind else {
                    unreachable!("archive dialog")
                };
                let paths = std::mem::take(paths);
                let message = if let [path] = paths.as_slice() {
                    ui::owned(
                        "Compressing {name}…",
                        &[("name", &files::display_name(path))],
                    )
                } else {
                    ui::counted("archive.compress.count", paths.len(), &[])
                };
                self.wait_measured_owned(message);
                self.submit_listing_dialog(
                    dialog.identity,
                    Request::CreateArchive {
                        from: paths,
                        destination,
                    },
                );
                self.retire_listing_dialog(dialog);
                return;
            }
            _ => {}
        }
        match dialog.kind.clone() {
            DialogKind::ImportDestination { source, name } => {
                let folder = expand_home(typed.trim(), &self.home);
                if !folder.is_absolute()
                    || self.remote.projected(&folder)
                    || self.remote_place(&self.directory).is_none_or(|p| {
                        p.mount.handle != source.mount || !p.mount.capabilities.native_pull
                    })
                {
                    self.reject_dialog(
                        dialog,
                        ui::text("Choose a local folder while this device is connected."),
                    );
                    return;
                }
                self.wait(ui::format("Importing {name}…", &[("name", &name)]));
                self.ask(Request::Pull {
                    object: source,
                    destination: folder.join(&name),
                });
            }
            DialogKind::ConfirmCrossVolume { paths, into } => {
                self.confirm_cross_volume(paths, into)
            }
            // It has no one answer that confirming could mean.
            DialogKind::Conflict { .. } => self.dialog = Some(dialog),
            DialogKind::Passphrase { device, attachment } => {
                let typed = dialog
                    .passphrase_field()
                    .map(|field| field.text().to_owned())
                    .unwrap_or_default();
                let Some(auto_lock_minutes) = dialog
                    .auto_lock_field()
                    .and_then(|field| field.text().trim().parse::<u32>().ok())
                else {
                    self.reject_dialog(dialog, ui::key("auto-lock.invalid"));
                    return;
                };
                if typed.is_empty() {
                    self.reject_dialog(
                        dialog,
                        ui::key("A passphrase is needed to open this volume."),
                    );
                    return;
                }
                let title = self.volume_title(&attachment, || device.clone());
                self.wait_for_owned(
                    &title,
                    ui::format_presented(
                        "Unlocking {title}…",
                        &[("title", &title)],
                        "Device information",
                        title.clone(),
                    ),
                );
                self.ask(Request::Device(dev::Request::Unlock {
                    volume: attachment,
                    passphrase: typed,
                    auto_lock_minutes,
                }));
            }
            DialogKind::ConfirmRemoval {
                drive,
                action,
                scope,
                stale,
            } => {
                if stale || !self.removal_scope_current(&scope) {
                    self.ask(Request::Device(dev::Request::PlanRemoval { drive }));
                    return;
                }
                let title = self.volume_title(&drive, || ui::text("this drive").to_owned());
                self.leave_before_reviewed_removal(&scope);
                self.wait_for_owned(
                    &title,
                    ui::format_presented(
                        ui::activity_key(action.activity()),
                        &[("name", &title)],
                        "Device information",
                        title.clone(),
                    ),
                );
                self.ask(Request::Device(dev::Request::Remove {
                    drive,
                    action,
                    scope,
                }));
                dialog.waiting = true;
                self.dialog = Some(dialog);
            }
            DialogKind::DevicePreferences => {
                self.set_device_preferences(|preferences| {
                    preferences.automatic_mount = !preferences.automatic_mount;
                });
            }
            DialogKind::NewFolder | DialogKind::NewFile => {
                unreachable!("new names are admitted before taking the dialog")
            }
            DialogKind::Rename { .. } | DialogKind::RenameMany { .. } => {
                unreachable!("name edits are admitted before taking the dialog")
            }
            DialogKind::PinLabel { id } => self.label_pin(id, &typed),
            DialogKind::ConfirmPermanent { .. } => {
                unreachable!("permanent payload moves before cloning")
            }
            DialogKind::RestoreTo { items } => {
                if self.working() || self.refuse_unreadable_trash(&items) {
                    return;
                }
                let into = expand_home(&typed, &self.home);
                if !into.is_absolute() {
                    self.reject_dialog(
                        dialog,
                        ui::key("Enter the full path of an existing directory."),
                    );
                    return;
                }
                self.set_busy_owned(ui::key("Restoring…"));
                self.ask(Request::Restore {
                    items,
                    into: Some(into),
                });
            }
            DialogKind::ConfirmDelete { .. } | DialogKind::CreateArchive { .. } => {
                unreachable!("selected paths are moved before cloning the dialog kind")
            }
            DialogKind::ExtractArchive { archive } => {
                if let Some(message) = files::name_complaint(&typed) {
                    self.reject_dialog(dialog, message);
                    return;
                }
                // A name that is taken is asked about with both items in view once the archive
                // is extracted.
                let into = archive.parent().unwrap_or(&self.directory).join(&typed);
                self.start_extract(archive, into, None);
            }
            DialogKind::ArchivePassphrase { archive, into } => {
                if typed.is_empty() {
                    self.reject_dialog(
                        dialog,
                        ui::key("A passphrase is needed to extract this archive."),
                    );
                    return;
                }
                if typed.contains('\n') || typed.contains('\r') {
                    self.reject_dialog(
                        dialog,
                        ui::key("An archive passphrase cannot contain a line break."),
                    );
                    return;
                }
                self.start_extract(archive, into, Some(typed));
            }
            DialogKind::ConfirmDisguised { path } => {
                let name = files::display_name(&path);
                self.hand_to_handler(path, &name, crate::open_file::Checks::default());
            }
            DialogKind::ConfirmRun { path } => {
                let name = files::display_name(&path);
                if !self.begin_launch(ui::owned("Starting {name}…", &[("name", &name)])) {
                    return;
                }
                self.ask(Request::Run {
                    path,
                    activation_token: None,
                });
            }
            DialogKind::OpenWith { path } => {
                let Some(chooser) = dialog.chooser.as_ref() else {
                    return;
                };
                if chooser.loading {
                    self.reject_dialog(
                        dialog,
                        ui::key("Still asking which programs open this file. Wait a moment, then try again."),
                    );
                    return;
                }
                if chooser.failed {
                    self.dialog = Some(dialog);
                    return;
                }
                let Some(program) = chooser.chosen().cloned() else {
                    self.reject_dialog(
                        dialog,
                        ui::key("No program matches what you typed. Change the filter, then choose one."),
                    );
                    return;
                };
                let always = chooser.always && chooser.can_remember();
                let mime_type = chooser.mime_type.clone();
                if !self.begin_launch(ui::format_presented(
                    "Opening {name} with {application}…",
                    &[
                        ("name", &files::display_name(&path)),
                        ("application", &program.name),
                    ],
                    "File operation information",
                    format!("{}\n{}", path.display(), program.name),
                )) {
                    self.dialog = Some(dialog);
                    return;
                }
                self.ask(Request::OpenWith {
                    path,
                    mime_type,
                    program,
                    always,
                });
            }
            DialogKind::Notice | DialogKind::Preview | DialogKind::Look { .. } => {}
            DialogKind::Properties => {
                unreachable!("permissions are applied before taking their dialog")
            }
            DialogKind::VolumeHolders => {
                unreachable!("a holders dialog closes before taking its dialog")
            }
            DialogKind::NetworkClose => {
                unreachable!("network close is settled before taking its dialog")
            }
        }
    }

    #[cfg(test)]
    fn select_named(&mut self, name: &str) {
        if self.directory_loading {
            self.listing_selection = Some(self.directory.join(name));
            return;
        }
        if let Some(index) = self
            .shown
            .iter()
            .position(|index| self.entries[*index].name == name)
        {
            self.select(index);
        }
    }

    pub fn measure_space_request(&mut self) -> Option<Request> {
        // Trash is no folder `df` knows, and a place listed through its owner
        // has no path of its own to ask about.
        if self.in_trash() || self.projected_root() || self.natively_listed_root() {
            return None;
        }
        let request = allocate_listing_request();
        self.pending_space = Some((request, self.generation.load(Ordering::Relaxed)));
        Some(Request::SpaceMeasured {
            request,
            path: self.directory.clone(),
        })
    }

    fn space_measured(
        &mut self,
        request: u64,
        path: PathBuf,
        space: Option<devices::Space>,
    ) -> bool {
        if self.pending_space != Some((request, self.generation.load(Ordering::Relaxed)))
            || path != self.directory
            || self.projected_root()
        {
            return false;
        }
        self.pending_space = None;
        self.space_read(space)
    }

    pub fn space_read(&mut self, space: Option<devices::Space>) -> bool {
        let fresh = space.filter(|space| space.path == self.directory);
        if fresh == self.space {
            return false;
        }
        self.space = fresh;
        true
    }

    pub fn ask_archive_password(&mut self, archive: PathBuf, into: PathBuf, wrong: bool) {
        self.stop_waiting();
        let name = files::display_name(&archive);
        let destination = files::display_name(&into);
        let mut dialog = Dialog::new(
            DialogKind::ArchivePassphrase { archive, into },
            ui::key("Archive passphrase"),
            ui::owned(
                "{name} is protected. Type its passphrase to extract it into {destination}.",
                &[("name", &name), ("destination", &destination)],
            ),
        )
        .with_field(Field::secret())
        .confirming(ui::key("Extract"));
        if wrong {
            dialog.set_complaint(Some(
                ui::key("That passphrase did not open this archive.").into(),
            ));
        }
        self.raise_question(dialog);
    }

    /// What a running operation asks stands in front of what was only being looked at.
    /// A running operation's question about a taken name keeps its place: the next one follows.
    pub(super) fn raise_question(&mut self, dialog: Dialog) {
        if self
            .dialog
            .as_ref()
            .is_some_and(|open| open.conflict().is_some())
        {
            self.waiting_questions.push_back(dialog);
            return;
        }
        if self.properties_dialog_open() {
            self.close_properties_dialog();
        }
        self.dialog = Some(dialog);
    }

    pub(super) fn raise_waiting_question(&mut self) {
        if self.dialog.is_some() {
            return;
        }
        if let Some(dialog) = self.waiting_questions.pop_front() {
            self.cancel_press();
            self.dialog = Some(dialog);
            self.guard_conflict();
        }
    }

    pub fn terminal_opened(&mut self, result: Result<String, String>) {
        self.launch_answered();
        self.say_launched(match result {
            Ok(opened) => Ok(ui::format_presented(
                "Opened {opened} here.",
                &[("opened", &opened)],
                "Program information",
                opened.clone(),
            )),
            Err(reason) => Err(reason.into()),
        });
    }

    pub fn finished(&mut self, outcome: Outcome) {
        if self.pending_work.is_none() {
            self.apply_finished(outcome);
            return;
        }
        // Owned work reports under its own identity, so this is a program opened beside it.
        self.launch_answered();
        if outcome.failed {
            self.say_launched(Err(outcome.presentation()));
        }
    }

    pub fn file_operation_event(&mut self, identity: u64, event: crate::worker::Event) -> bool {
        use crate::worker::Event;
        if self.pending_file_identity() != Some(identity) {
            return false;
        }
        if (self.file_close_waiting == Some(identity) || self.transfer_cancel_requested)
            && matches!(
                event,
                Event::ArchivePasswordNeeded { .. } | Event::CrossVolumeNeedsConsent { .. }
            )
        {
            return self.file_operation_event(
                identity,
                Event::Done(Outcome {
                    message: ui::text(
                        "Operation stopped before further input. Nothing further was changed.",
                    )
                    .into(),
                    failed: true,
                    ..Outcome::default()
                }),
            );
        }
        match event {
            Event::FilePermissionsApplied { inspection, result } => {
                self.permissions_applied(inspection, result);
            }
            Event::CrossVolumeNeedsConsent { from, into } => {
                return self.cross_volume_question(identity, from, into)
            }
            Event::Conflict(question) => return self.conflict_question(identity, *question),
            Event::History(available) => self.undo_available = available,
            Event::RemoteImport(status) => self.import_progress(status),
            Event::Progress { percent } => {
                self.progressed(percent);
            }
            Event::TransferProgress(transfer) => self.transfer_progressed(transfer),
            Event::Deleted { entries } => self.deletion_progressed(entries),
            Event::ArchivePasswordNeeded {
                archive,
                into,
                wrong,
            } => {
                if self.remote.import_request.is_some() {
                    return false;
                }
                self.pending_work = None;
                self.foreground_work = Some((identity, WorkState::NeedsInput));
                self.ask_archive_password(archive, into, wrong);
            }
            Event::Done(outcome) => {
                let outcome = self.import_outcome(outcome);
                // Its question can only still be open when the worker is gone.
                self.withdraw_conflict();
                let stopped_at_question = self.stopped_at_question.take() == Some(identity);
                let name_selection = self
                    .dialog
                    .as_ref()
                    .filter(|dialog| {
                        !outcome.failed
                            && dialog.name_attempt == Some(identity)
                            && self.file_close_waiting != Some(identity)
                            && !self.transfer_cancel_requested
                    })
                    .and_then(|dialog| dialog.name_selection.as_ref())
                    .filter(|(revision, path)| {
                        *revision == self.intent_revision
                            && path.parent() == Some(self.directory.as_path())
                    })
                    .map(|(_, path)| path.clone());
                self.complete_drop(identity, !outcome.failed);
                if self.file_close_waiting.take() == Some(identity) {
                    self.file_close_receipt = Some((identity, outcome.clone()));
                }
                self.file_cancellation = None;
                self.pending_work = None;
                let state = if outcome.failed {
                    WorkState::Failed
                } else {
                    WorkState::Succeeded
                };
                if self.renaming()
                    && self
                        .dialog
                        .as_ref()
                        .is_some_and(|edit| edit.name_attempt == Some(identity))
                {
                    if outcome.failed {
                        self.name_complaint(identity, outcome.presentation());
                        self.pending_search_mutation = None;
                        self.stop_waiting();
                        self.dialog.as_mut().unwrap().rename_failed = true;
                    } else {
                        let next = self.dialog.as_ref().and_then(|edit| edit.rename_next);
                        if let Some(path) =
                            name_selection.filter(|_| next.is_none() && !self.searching())
                        {
                            self.follow_rename(path);
                        }
                        self.finish_rename(next, Some(outcome));
                    }
                    self.foreground_work = Some((identity, state));
                    return true;
                }
                if outcome.failed
                    && !self.dialog.as_ref().is_some_and(|dialog| {
                        dialog.name_attempt == Some(identity)
                            && matches!(dialog.kind, DialogKind::RenameMany { .. })
                    })
                {
                    self.name_complaint(identity, outcome.presentation());
                } else if self
                    .dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.name_attempt == Some(identity))
                {
                    self.dialog = None;
                    self.name_controls = None;
                }
                if stopped_at_question {
                    // They said so themselves a moment ago, so the status line is enough.
                    self.clear_busy_fields();
                }
                self.apply_finished(outcome);
                if let Some(path) = name_selection.filter(|path| {
                    self.reading_directory() && path.parent() == Some(self.directory.as_path())
                }) {
                    self.listing_selection = Some(path);
                }
                self.foreground_work = Some((identity, state));
            }
            _ => return false,
        }
        true
    }

    fn record_close_failure(&mut self, identity: u64) {
        if self.file_close_waiting.take() == Some(identity) {
            self.file_close_receipt = Some((
                identity,
                Outcome::localized(
                    ui::key("The result is not known because the file helper stopped. Check the folder before trying again."),
                    true,
                    None,
                    None,
                ),
            ));
        }
    }

    pub fn file_operation_send_failed(&mut self, request: &Request) -> bool {
        let Request::FileOperation(operation) = request else {
            return false;
        };
        if self.pending_file_identity() != Some(operation.identity) {
            return false;
        }
        self.complete_drop(operation.identity, false);
        self.withdraw_conflict();
        self.record_close_failure(operation.identity);
        self.file_cancellation = None;
        self.pending_search_mutation = None;
        self.permissions_unconfirmed();
        self.pending_work = None;
        self.remote.import_request = None;
        self.foreground_work = Some((operation.identity, WorkState::Failed));
        self.stop_waiting();
        let reason = "This window can no longer reach its disk worker. Close and reopen File Explorer to use file operations, Trash, or volumes.";
        self.name_complaint(operation.identity, ui::key(reason));
        self.say_trouble_key(reason);
        true
    }

    fn pending_file_identity(&self) -> Option<u64> {
        match &self.pending_work {
            Some(PendingWork::File(identity)) => Some(*identity),
            _ => None,
        }
    }

    pub fn foreground_pending(&self) -> bool {
        self.pending_work.is_some()
    }

    pub fn file_operation_pending(&self) -> bool {
        self.pending_file_identity().is_some()
    }

    pub fn file_operation_kind(&self) -> Option<FileOperationKind> {
        self.file_operation_pending()
            .then_some(self.file_operation_kind)
            .flatten()
    }

    pub fn cancel_file_operation(&mut self) -> bool {
        let Some(identity) = self.pending_file_identity() else {
            return false;
        };
        if !self.file_operation_cancellable() {
            return false;
        }
        let Some((owner, cancelled)) = &self.file_cancellation else {
            return false;
        };
        if *owner != identity {
            return false;
        }
        cancelled.store(true, Ordering::Relaxed);
        self.transfer_cancel_requested = true;
        self.withdraw_conflict();
        self.complete_drop(identity, false);
        true
    }

    pub fn request_file_close(&mut self) -> bool {
        self.release_deletion_dialog();
        let Some(identity) = self.pending_file_identity() else {
            return true;
        };
        self.file_close_waiting = Some(identity);
        self.withdraw_conflict();
        self.cancel_file_operation();
        false
    }

    pub fn file_close_waiting(&self) -> Option<u64> {
        self.file_close_waiting
            .filter(|identity| self.pending_file_identity() == Some(*identity))
    }
    pub fn file_close_receipt(&self) -> Option<(u64, &Outcome)> {
        self.file_close_receipt
            .as_ref()
            .map(|(identity, outcome)| (*identity, outcome))
    }

    pub fn listing_waiting_capacity(&self) -> bool {
        self.listing_waiting_capacity
    }
    pub fn listing_capacity(&mut self, request: u64, waiting: bool) -> bool {
        if self.listing_capacity_identity() != Some(request) {
            return false;
        }
        let changed = self.listing_waiting_capacity != waiting;
        self.listing_waiting_capacity = waiting;
        changed
    }

    pub fn foreground_work_state(&self) -> Option<(u64, WorkState)> {
        self.foreground_work
    }

    pub(super) fn still_where_work_began(&mut self) -> bool {
        let began = self.work_began_in.take();
        self.pending_navigation.is_none()
            && began.is_none_or(|(directory, searching)| {
                directory == self.directory && searching == self.searching()
            })
    }

    fn apply_finished(&mut self, mut outcome: Outcome) {
        self.pending_work = None;
        if outcome.failed && self.busy.is_some() && self.dialog.is_none() {
            self.dialog = Some(Dialog::close_only(
                DialogKind::Notice,
                ui::key("File operation needs attention"),
                outcome.presentation(),
            ));
        }
        self.stop_waiting();
        match outcome.open.take() {
            Some(open) if self.still_where_work_began() => {
                self.pending_search_mutation = None;
                let revision = self.intent_revision;
                self.go(&open);
                self.intent_revision = revision;
            }
            _ if self.searching() => self.finish_search_mutation(outcome.failed),
            _ => self.reload(),
        }
        let tone = if outcome.failed {
            Tone::Trouble
        } else if outcome.brief {
            Tone::Quiet
        } else {
            Tone::Success
        };
        if outcome.brief && !outcome.failed {
            let parts = outcome.presentation().into_parts();
            self.notice
                .say_parts_for(parts, tone, self.control_now(), BRIEF_NOTICE)
                .expect("validated brief operation outcome");
        } else if !outcome.message_parts.is_empty() {
            self.notice
                .say_parts(outcome.message_parts, tone)
                .expect("validated operation outcome parts");
        } else if let Some(message) = outcome.owned_message {
            self.say_owned_with_detail(message, tone, outcome.external_detail.unwrap_or_default())
                .expect("validated operation outcome");
        } else if !outcome.message.is_empty() {
            self.notice.say(Words::new(outcome.message, tone));
        }
    }

    pub fn service_manages_devices(&self) -> bool {
        self.removable
            .as_ref()
            .is_some_and(dev::Snapshot::management_available)
    }

    fn clear_device_connection(&mut self) -> bool {
        let mut changed = self.removable.is_some() || self.remote.current;
        self.removable = None;
        changed |= self.holder_connection_lost();
        self.remote.unavailable();
        changed |= self.rebuild_devices();
        changed |= self.note_vanished_mounts();
        changed
    }

    pub(super) fn snapshot_conflicts(&self, snapshot: &dev::Snapshot) -> bool {
        self.removable.as_ref().is_some_and(|held| {
            held.service == snapshot.service
                && held.revision == snapshot.revision
                && held != snapshot
        })
    }

    fn mark_removal_stale(&mut self, complaint: ui::Presented, clear_waiting: bool) {
        self.change_dialog_guarded(|dialog| {
            if clear_waiting {
                dialog.waiting = false;
            }
            if let DialogKind::ConfirmRemoval { stale, .. } = &mut dialog.kind {
                *stale = true;
            }
            dialog.set_label(2, ui::key("Review Changes").into());
            dialog.set_complaint(Some(complaint));
        });
    }

    pub fn device_note(&self) -> Option<String> {
        self.removable.as_ref().map_or_else(
            || Some(ui::text(crate::removable::SERVICE_UNAVAILABLE).to_owned()),
            crate::removable::management_note,
        )
    }

    pub fn removable_read(&mut self, reply: Result<dev::Reply, String>) -> bool {
        let reply = match reply.and_then(|reply| {
            reply.snapshot.validate()?;
            Ok(reply)
        }) {
            Ok(reply) => reply,
            Err(_) => {
                return self.clear_device_connection();
            }
        };
        let holders = self.observe_holder_reply(&reply, true);
        self.accept_device_snapshot(reply.snapshot, true) | holders
    }

    fn accept_device_snapshot(&mut self, snapshot: dev::Snapshot, from_watch: bool) -> bool {
        if self.removable_epoch.as_ref() != Some(&snapshot.service) {
            if !from_watch {
                return false;
            }
            self.removable_epoch = Some(snapshot.service.clone());
            self.removable_revision = snapshot.revision;
        } else if snapshot.revision < self.removable_revision || self.snapshot_conflicts(&snapshot)
        {
            return false;
        } else {
            self.removable_revision = snapshot.revision;
        }
        let mut changed = self.removable.as_ref() != Some(&snapshot);
        changed |= self.remote.observe(&snapshot, from_watch);
        if from_watch {
            changed |= self.confirm_remote_recovery();
        }
        self.removable = Some(snapshot);
        let stale = self.dialog.as_ref().is_some_and(|dialog| {
            matches!(&dialog.kind, DialogKind::ConfirmRemoval { scope, stale: false, .. }
                if !self.removal_scope_current(scope))
        });
        if stale {
            self.mark_removal_stale(
                ui::Presented::from(dev::REMOVAL_SCOPE_CHANGED.to_owned()),
                false,
            );
            changed = true;
        }
        changed |= self.rebuild_devices();
        changed |= self.note_vanished_mounts();
        changed
    }

    fn removal_scope_current(&self, held: &dev::RemovalScope) -> bool {
        self.removable.as_ref().is_some_and(|snapshot| {
            snapshot.management_available()
                && snapshot.service == held.drive.service
                && snapshot
                    .drives
                    .iter()
                    .find(|drive| drive.attachment == held.drive)
                    .is_some_and(|drive| {
                        dev::removal_scope(drive, &snapshot.volumes, &snapshot.drives) == *held
                    })
        })
    }

    pub fn device_control_received(&mut self, result: Result<dev::Reply, String>) -> bool {
        let result = result.and_then(|reply| {
            reply.snapshot.validate()?;
            if reply.plan.is_some()
                || reply.scope.is_some()
                || reply.opened.is_some()
                || reply.opened_image.is_some()
                || reply.holders.is_some()
            {
                return Err(ui::text(
                    "The device service returned an unexpected action. Nothing was opened.",
                )
                .into());
            }
            Ok(reply)
        });
        match result {
            Ok(reply) => {
                if self.removable_epoch.as_ref() != Some(&reply.snapshot.service) {
                    return false;
                }
                let holders = self.observe_holder_reply(&reply, false);
                let mut changed = self.accept_device_snapshot(reply.snapshot, false) | holders;
                if self.pending_work.is_none() {
                    if let Some(error) = reply.error {
                        self.notice.say(Words::trouble(error));
                        changed = true;
                    } else if let Some(message) = reply.message {
                        self.notice.say(Words::success(message));
                        changed = true;
                    }
                }
                changed
            }
            Err(reason) => {
                if self.pending_work.is_some() {
                    return false;
                }
                self.notice.say(Words::trouble(reason));
                true
            }
        }
    }

    pub fn device_history_released(&mut self, identity: u64) -> bool {
        let Some(PendingWork::Device {
            operation,
            awaiting_history,
        }) = &mut self.pending_work
        else {
            return false;
        };
        if operation.identity != identity || !*awaiting_history {
            return false;
        }
        *awaiting_history = false;
        self.undo_available = false;
        self.requests
            .push(Request::DeviceOperation(operation.clone()));
        true
    }

    pub fn device_operation_event(
        &mut self,
        identity: u64,
        result: Result<dev::Reply, String>,
    ) -> bool {
        let Some(PendingWork::Device {
            operation,
            awaiting_history: false,
        }) = &self.pending_work
        else {
            return false;
        };
        if operation.identity != identity {
            return false;
        }
        let request = operation.request.clone();
        let admitted_service = operation.service.clone();
        let current_service = self.removable_epoch.clone();
        let result = result.and_then(|reply| {
            reply.snapshot.validate()?;
            reply.validate_removal_for(&request)?;
            if self.snapshot_conflicts(&reply.snapshot) {
                return Err(
                    ui::text("The device service changed its answer without updating the list. Check the device list before trying again.")
                        .into(),
                );
            }
            if reply.error.is_none()
                && (request
                    .attachment()
                    .is_some_and(|target| target.service != reply.snapshot.service)
                    || admitted_service != reply.snapshot.service
                    || current_service
                        .as_ref()
                        .is_some_and(|service| *service != reply.snapshot.service))
            {
                return Err(
                    ui::text("The device service changed before this operation finished. Choose the device again.")
                        .into(),
                );
            }
            if reply.error.is_some() && (reply.plan.is_some() || reply.opened.is_some()) {
                return Err(
                    ui::text("The device service returned an action with a refusal. Nothing was opened.")
                        .into(),
                );
            }
            if let Some(plan) = &reply.plan {
                if !matches!(&request, dev::Request::PlanRemoval { drive } if *drive == plan.drive)
                {
                    return Err(
                        ui::text("The device service answered for a different removal. Choose the device again.")
                            .into(),
                    );
                }
            } else if reply.error.is_none()
                && matches!(request, dev::Request::PlanRemoval { .. })
            {
                return Err(
                    ui::text("The device service did not provide a removal plan. Choose the device again.")
                        .into(),
                );
            }
            if let dev::Request::InspectHolders { .. } = &request {
                if reply.opened.is_some() || reply.opened_image.is_some() || reply.plan.is_some() {
                    return Err(ui::text("The holder inspection returned an unrelated action.").into());
                }
                if reply.error.is_none() {
                    reply.holders.as_ref().ok_or(ui::text("The device did not return a holder inspection. Ask again."))?
                        .validate_for(&request, &reply.snapshot.service)?;
                } else if reply.holders.is_some() { return Err(ui::text("The holder inspection returned rows with a refusal.").into()); }
            } else if reply.holders.is_some() { return Err(ui::text("The device returned an unrelated holder inspection.").into()); }
            Ok(reply)
        });
        self.pending_work = None;
        let state = match result {
            Err(reason) => {
                self.holder_operation_failed(identity, &reason);
                self.finish_device_work();
                self.notice.say(Words::trouble(reason));
                WorkState::Failed
            }
            Ok(reply) => {
                let failed = reply.error.is_some();
                self.observe_holder_reply(&reply, false);
                self.accept_device_snapshot(reply.snapshot.clone(), false);
                if !failed {
                    if let Err(reason) = self.current_device_effect(&request, &reply) {
                        self.holder_operation_failed(identity, &reason);
                        self.finish_device_work();
                        self.notice.say(Words::trouble(reason));
                        self.finish_removal_confirmation(&request, true);
                        self.foreground_work = Some((identity, WorkState::Failed));
                        return true;
                    }
                }
                self.holder_operation_reply(identity, &reply);
                if let Some(plan) = reply.plan {
                    self.ask_removal(plan, reply.scope);
                }
                if let Some(at) = reply.opened.filter(|_| self.still_where_work_began()) {
                    let revision = self.intent_revision;
                    self.go(&at);
                    self.intent_revision = revision;
                }
                self.finish_device_work();
                if let Some(error) = reply.error {
                    self.notice.say(Words::trouble(error));
                } else if let Some(message) = reply.message {
                    self.notice.say(Words::success(message));
                }
                if failed {
                    WorkState::Failed
                } else {
                    WorkState::Succeeded
                }
            }
        };
        self.foreground_work = Some((identity, state));
        self.finish_removal_confirmation(&request, state == WorkState::Failed);
        true
    }

    fn finish_removal_confirmation(&mut self, request: &dev::Request, failed: bool) {
        let dev::Request::Remove { scope, .. } = request else {
            return;
        };
        if !self.dialog.as_ref().is_some_and(|dialog| {
            matches!(&dialog.kind, DialogKind::ConfirmRemoval { scope: held, .. } if held == scope)
        }) {
            return;
        }
        if !failed {
            self.dialog = None;
            self.name_controls = None;
            return;
        }
        let reason = self.notice.text().to_owned();
        self.mark_removal_stale(reason.into(), true);
    }

    fn current_device_effect(
        &self,
        request: &dev::Request,
        reply: &dev::Reply,
    ) -> Result<(), String> {
        let uncertain = || {
            ui::text("The device answered, but its connection changed before this window could use the result. Check the current device list before trying again.")
                .to_owned()
        };
        let snapshot = self.removable.as_ref().ok_or_else(uncertain)?;
        if snapshot.service != reply.snapshot.service {
            return Err(uncertain());
        }
        if let Some(target) = request.attachment() {
            let current = snapshot
                .drives
                .iter()
                .map(|drive| &drive.attachment)
                .chain(snapshot.volumes.iter().map(|volume| &volume.attachment))
                .find(|subject| subject.hardware == target.hardware);
            let removes = matches!(
                request,
                dev::Request::Remove { .. } | dev::Request::UnmountImage { .. }
            );
            if current.is_some_and(|subject| subject != target) || (!removes && current.is_none()) {
                return Err(uncertain());
            }
        }
        if reply
            .scope
            .as_ref()
            .is_some_and(|scope| !self.removal_scope_current(scope))
        {
            return Err(uncertain());
        }
        if let Some(plan) = &reply.plan {
            let current = snapshot
                .drives
                .iter()
                .find(|drive| drive.attachment == plan.drive)
                .ok_or_else(uncertain)?;
            if snapshot.revision > reply.snapshot.revision
                && dev::plan_removal(current, &snapshot.volumes, &snapshot.drives) != *plan
            {
                return Err(uncertain());
            }
        }
        if let Some(opened) = &reply.opened {
            let volume = snapshot.volumes.iter().find(|volume| {
                volume.mount_point.as_ref() == Some(opened)
                    && volume.state.mounted()
                    && match request {
                        dev::Request::Open { volume: target }
                        | dev::Request::Mount { volume: target }
                        | dev::Request::Unlock { volume: target, .. } => {
                            &volume.attachment == target
                        }
                        dev::Request::MountImage { .. } => {
                            reply.opened_image.as_ref().is_some_and(|image| {
                                &volume.drive == image
                                    && snapshot.drives.iter().any(|drive| {
                                        &drive.attachment == image && drive.image.is_some()
                                    })
                                    && reply.snapshot.drives.iter().any(|drive| {
                                        &drive.attachment == image && drive.image.is_some()
                                    })
                                    && reply.snapshot.volumes.iter().any(|prior| {
                                        prior.attachment == volume.attachment
                                            && &prior.drive == image
                                            && prior.state.mounted()
                                            && prior.mount_point.as_ref() == Some(opened)
                                    })
                            })
                        }
                        _ => false,
                    }
            });
            if volume.is_none() {
                return Err(uncertain());
            }
        }
        Ok(())
    }

    pub fn worker_stopped(&mut self, source: crate::worker::WorkerSource) -> bool {
        if source == crate::worker::WorkerSource::DeviceWatch {
            if let Some(PendingWork::RemoteDiscover {
                identity, service, ..
            }) = &self.pending_work
            {
                let identity = *identity;
                let service = service.clone();
                self.remote_discovered(
                    identity,
                    &service,
                    Err(
                        ui::text("The source watcher stopped before recovery could be confirmed.")
                            .into(),
                    ),
                );
            }
            self.clear_device_connection();
            self.notice.say(Words::trouble(ui::text(
                "This window lost its device watcher. Reopen it to follow devices again.",
            )));
            return true;
        }
        if source == crate::worker::WorkerSource::Search {
            return self.search_worker_stopped();
        }
        if source == crate::worker::WorkerSource::Router {
            self.search_worker_stopped();
        }
        if matches!(
            source,
            crate::worker::WorkerSource::Network | crate::worker::WorkerSource::Router
        ) {
            self.network.unconfirmed(None);
            self.observe_network_retry();
        }
        if source == crate::worker::WorkerSource::Network {
            return true;
        }
        let mut changed = false;
        use crate::worker::WorkerSource;
        if matches!(source, WorkerSource::MainListing | WorkerSource::Router) {
            changed |= self.listing_model_stopped();
            changed |= self.main_listing_available;
            self.main_listing_available = false;
            if self.directory_loading {
                if let Some(request) = self.pending_listing_request {
                    changed |= self.listing_failed(request, None);
                }
            }
            if source == WorkerSource::MainListing {
                return changed;
            }
        }
        if matches!(source, WorkerSource::File | WorkerSource::Router) {
            changed |= self.deletion_worker_stopped();
            changed |= self.listing_available;
            self.listing_available = false;
            if self.trash_loading {
                if let Some(request) = self.pending_listing_request {
                    changed |= self.listing_failed(request, None);
                }
            }
            for (_, key) in std::mem::take(&mut self.pending_folder_branches) {
                let _ = self
                    .folder_tree
                    .complete(&key, Err(ui::text("The folder reader stopped").into()));
            }
        }

        if !self.worker_available {
            return changed;
        }
        self.worker_available = false;
        self.withdraw_conflict();
        self.unconfirmed_drop();
        self.holder_connection_lost();
        self.permissions_unconfirmed();
        self.remote.import_request = None;
        let identity = match self.pending_work.take() {
            Some(PendingWork::Remote(operation)) => Some(operation.identity),
            Some(PendingWork::RemoteDiscover { identity, .. }) => Some(identity),
            Some(PendingWork::File(identity)) => Some(identity),
            Some(PendingWork::Device { operation, .. }) => Some(operation.identity),
            None => None,
        };
        if let Some(identity) = identity {
            self.record_close_failure(identity);
            self.file_cancellation = None;
            self.foreground_work = Some((identity, WorkState::Failed));
            self.name_complaint(
                identity,
                ui::key("The result is not known because the file helper stopped. Check the folder before trying again."),
            );
        }
        self.stop_waiting();
        if identity.is_some() || !self.notice.is_trouble() {
            self.say_trouble_key(
                "This window lost a worker before it could confirm its queued work. Check the files and reopen File Explorer.",
            );
        }
        true
    }

    fn listing_failed(&mut self, request: u64, path: Option<&Path>) -> bool {
        if self.pending_listing_request != Some(request)
            || path.is_some_and(|path| path != self.directory)
        {
            return false;
        }
        self.directory_loading = false;
        self.listing_dirty = false;
        self.listing_selection = None;
        self.trash_loading = false;
        self.pending_listing_request = None;
        self.file_manager_listing = Some((
            request,
            Err(ui::text("The file reader stopped before finishing this folder.").into()),
        ));
        self.listing_succeeded = false;
        self.showing_remembered = false;
        self.navigating = false;
        self.stable_rows.discard_pending();
        self.say_trouble_key(
            "The file reader stopped. The last read is still shown. Close and reopen this window to read it again.",
        );
        true
    }

    pub fn worker_send_failed(&mut self, request: &Request) -> bool {
        if let Some(changed) = self.listing_request_refused(request) {
            return changed;
        }
        if let Request::PreparePermanentDelete(command) = request {
            return self.permanent_delete_prepared(
                command.request,
                Vec::new(),
                Err(ui::key("delete.worker_stopped").into()),
            );
        }
        if let Request::DiscoverPlaces { home, generation } = request {
            return self.places_discovered(places::Discovered {
                scope: home.clone(),
                generation: *generation,
                finding: places::Finding::Settings(Err(ui::text(
                    "The search for your folders stopped. Close and reopen this window to look again.",
                )
                .into())),
            });
        }
        if let Request::CancelHolderQuery(command) = request {
            return self.holder_cancellation_event(command.identity, Err(ui::text("The cancellation could not reach its helper. The inspection may still be running.").into()));
        }
        if let Request::InspectProperties(command) = request {
            return self.properties_found(command.unstarted(ui::text("properties.reader_stopped")));
        }
        if let Request::InspectFilePermissions { inspection, path } = request {
            return self.permissions_inspected(
                *inspection,
                path.clone(),
                Err(ui::text(
                    "The file helper stopped before confirming the result. Inspect the item again.",
                )
                .into()),
            );
        }
        if matches!(request, Request::Search(_)) {
            return self.search_worker_stopped();
        }
        if let Request::NetworkOwned(command) = request {
            self.network.unconfirmed(Some(command.identity));
            self.observe_network_retry();
            return true;
        }
        if let Request::RemoteDiscover { identity, service } = request {
            return self.remote_discovered(*identity, service, Err(ui::text("The source worker stopped before it confirmed this refresh. Reopen the window to try again.").into()));
        }
        if let Request::RemoteOperation(operation) = request {
            return self.remote_completed(operation.identity, Err(ui::text("The device worker stopped before it confirmed this action. Reopen the window to try again.").into()));
        }
        match request {
            Request::ListDirectory { request, path, .. }
            | Request::RemoteListing { request, path, .. }
                if self.directory_loading =>
            {
                if self.listing_failed(*request, Some(path)) {
                    return true;
                }
            }
            Request::TrashList { request }
                if self.trash_loading && self.listing_failed(*request, None) =>
            {
                return true;
            }
            _ => {}
        }
        if let Request::ListDirectory { request, .. } | Request::RemoteListing { request, .. } =
            request
        {
            if let Some(i) = self
                .pending_folder_branches
                .iter()
                .position(|(token, _)| token == request)
            {
                let (_, key) = self.pending_folder_branches.remove(i);
                let _ = self
                    .folder_tree
                    .complete(&key, Err(ui::text("The folder reader stopped").into()));
                return true;
            }
        }

        if self.file_operation_send_failed(request) {
            return true;
        }
        let Some(PendingWork::Device {
            operation,
            awaiting_history,
        }) = &self.pending_work
        else {
            return false;
        };
        let matches = match request {
            Request::ReleaseDeviceHistory { identity } => {
                *awaiting_history && *identity == operation.identity
            }
            Request::DeviceOperation(sent) => !*awaiting_history && sent == operation,
            _ => false,
        };
        if !matches {
            return false;
        }
        let identity = operation.identity;
        self.holder_operation_failed(
            identity,
            ui::text(
                "The device request could not reach its helper. Ask again for the current volume.",
            ),
        );
        self.pending_work = None;
        self.foreground_work = Some((identity, WorkState::Failed));
        self.finish_device_work();
        self.say_trouble_key(
            "This window can no longer reach its device worker. Close and reopen File Explorer.",
        );
        true
    }

    fn note_vanished_mounts(&mut self) -> bool {
        if self.remote_browse.as_ref().is_some_and(|handle| {
            !self.remote.current
                || self.remote.snapshot.as_ref().is_none_or(|snapshot| {
                    !snapshot.mounts.iter().any(|m| {
                        &m.handle == handle
                            && matches!(m.readiness, crate::gvfs_protocol::Readiness::Ready)
                    })
                })
        }) {
            let home = self.home.clone();
            self.go(&home);
            self.notice.say(Words::trouble(ui::text("The remote connection changed while it was open. This window returned to your home folder.")));
            return true;
        }
        let mut current: Vec<(PathBuf, String)> = self
            .latest_device_rows()
            .iter()
            .filter(|volume| !volume.whole_drive)
            .filter_map(|volume| {
                volume
                    .open_path()
                    .map(|at| (PathBuf::from(at), volume.title.clone()))
            })
            .collect();
        if let Some(snapshot) = self.removable.as_ref() {
            for volume in &snapshot.volumes {
                if let Some(at) = volume.mount_point.as_ref() {
                    if !current.iter().any(|(known, _)| known == at) {
                        current.push((at.clone(), volume.title.clone()));
                    }
                }
            }
        }
        if self.remote.current {
            if let Some(snapshot) = &self.remote.snapshot {
                for mount in &snapshot.mounts {
                    current.push((
                        crate::remote_places::Place::of(mount).root,
                        mount.title.clone(),
                    ));
                }
            }
        }
        let gone = std::mem::replace(&mut self.device_mounts, current);
        if gone != self.device_mounts {
            self.look_for_pins();
        }
        let Some((_, title)) = gone.into_iter().find(|(at, _)| {
            !self.device_mounts.iter().any(|(kept, _)| kept == at)
                && (self.directory.starts_with(at)
                    || (!crate::network_locations_protocol::path_needs_worker(&self.directory)
                        && !self.remote.projected(&self.directory)
                        && files::contains(at, &self.directory)))
        }) else {
            return false;
        };
        let home = self.home.clone();
        self.go(&home);
        self.say_trouble(ui::Presented::with_detail(
            ui::key("device.disconnected.returned.home"),
            format!("{}\n{}", title, home.display()),
        ));
        true
    }

    fn finish_device_work(&mut self) {
        if self.busy_device.is_some() {
            self.clear_busy_fields();
        }
    }

    fn rebuild_devices(&mut self) -> bool {
        let read = self
            .removable
            .as_ref()
            .map(crate::removable::rows)
            .unwrap_or_default();
        let changed = read != self.latest_device_rows();
        self.settle_device_rows();
        if let Some(read) = self.stable_devices.offer(read) {
            return self.apply_device_rows(read) || changed;
        }
        let unavailable: Vec<_> = self
            .volumes
            .iter()
            .filter(|shown| !self.device_row_available(shown))
            .filter_map(|shown| self.device_key(shown))
            .collect();
        self.device_unavailable.extend(unavailable);
        changed
    }

    fn apply_device_rows(&mut self, read: Vec<Volume>) -> bool {
        let invalidated = !self.device_unavailable.is_empty();
        self.device_unavailable.clear();
        if read == self.volumes {
            return invalidated;
        }
        self.device_row_ids.accept(&read);
        self.volumes = read;
        true
    }

    pub(crate) fn device_row_identity(&self, index: usize) -> Option<u64> {
        self.device_row_ids.get(self.volumes.get(index)?)
    }

    pub const TYPING_ACTION: WidgetSource = widget_source!(Action);

    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, text: Option<&str>) -> bool {
        self.key_with_clipboard(key, modifiers, text, false).0
    }

    pub fn window_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
    ) -> (bool, Option<WindowClipboard>) {
        self.key_with_clipboard(key, modifiers, text, true)
    }

    pub(crate) fn network_panel_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
    ) -> Option<WindowClipboard> {
        if matches!(key, Key::PageDown | Key::PageUp) {
            self.scroll_by(if key == Key::PageDown { 6 } else { -6 });
            return None;
        }
        let result = self.network.key(key, modifiers, text);
        crate::network::reveal_field(self);
        result
    }

    fn key_with_clipboard(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
        window_clipboard: bool,
    ) -> (bool, Option<WindowClipboard>) {
        if key == Key::Escape && self.dialog.is_none() && self.cancel_listing_paths() {
            return (true, None);
        }
        if key == Key::Escape && self.marquee.take().is_some() {
            self.pressed_empty_list = false;
            return (true, None);
        }
        if key == Key::Escape && self.carrying_tab() {
            self.tab_reorder.cancel();
            return (true, None);
        }
        if self.network.panel_open() {
            return (true, self.network_panel_key(key, modifiers, text));
        }
        if self.dialog.is_some() {
            let answered = self.dialog_key(key, modifiers, text, window_clipboard);
            self.sync_chooser_filter();
            self.sync_bulk_rename();
            return answered;
        }
        if self.context_menu.is_some() {
            return (self.context_menu_key(key, modifiers), None);
        }
        if key == Key::Menu
            && self.focus == Focus::List
            && !(modifiers.control || modifiers.alt || modifiers.logo)
        {
            return (self.open_keyboard_menu(), None);
        }
        if modifiers.control
            && key == Key::Character
            && text.is_some_and(|t| t.eq_ignore_ascii_case("f"))
        {
            self.focus_search(modifiers.shift);
            return (true, None);
        }
        if key == Key::Escape && self.searching() && self.focus == Focus::List {
            self.clear_search();
            return (true, None);
        }
        if self.tab_count() > 1 {
            if let Some(step) = crate::tabs::step_key(key, modifiers) {
                self.step_tab(step);
                return (true, None);
            }
        }
        if self.divider_key(key, modifiers.control) {
            return (true, None);
        }
        match self.focus {
            Focus::Path | Focus::Filter => self.field_key(key, modifiers, text, window_clipboard),
            Focus::List => self.list_key(key, modifiers, text, window_clipboard),
        }
    }

    fn dialog_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
        window_clipboard: bool,
    ) -> (bool, Option<WindowClipboard>) {
        if self.rename_key(key, modifiers) || self.look_key(key, modifiers, text) {
            return (true, None);
        }
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.kind == DialogKind::NetworkClose)
        {
            let outcome = self
                .network
                .close_question
                .as_mut()
                .expect("the shared settings question owns its keys")
                .key(key, modifiers);
            self.dialog.as_mut().unwrap().settings_focused = self
                .network
                .close_question
                .as_ref()
                .map(crate::document::Question::focused);
            if let crate::document::question::Outcome::Answered(answer) = outcome {
                match answer {
                    crate::document::Unsaved::Save => self.confirm_dialog(),
                    crate::document::Unsaved::Discard => {
                        if !self.network.saving() {
                            self.take_alternative();
                        }
                    }
                    crate::document::Unsaved::Cancel => self.cancel_dialog(),
                }
            }
            return (true, None);
        }
        if self.properties_dialog_open() {
            // A window hands Space over as the character it types.
            let key = if key == Key::Character && text == Some(" ") {
                Key::Space
            } else {
                key
            };
            if self.properties_key(key, modifiers) {
                return (true, None);
            }
        }
        if self.holders_dialog_open() {
            if let Some(handled) = self.holder_key(key, modifiers) {
                return (handled, None);
            }
        } else if self.dialog_stop_key(key, modifiers, text) {
            return (true, None);
        }
        match key {
            Key::Tab
                if self
                    .dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.unlock_other.is_some()) =>
            {
                let focused = self.dialog.as_ref().unwrap().auto_lock_focused;
                self.focus_unlock_input(!focused);
                (true, None)
            }
            Key::Escape => {
                self.cancel_dialog();
                (true, None)
            }
            Key::Up | Key::Down | Key::PageUp | Key::PageDown
                if self
                    .dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.chooser.is_some()) =>
            {
                let rows = self.chooser_viewport();
                if let Some(chooser) = self
                    .dialog
                    .as_mut()
                    .and_then(|dialog| dialog.chooser.as_mut())
                {
                    let page = isize::try_from(rows.max(1)).unwrap_or(1);
                    let delta = match key {
                        Key::Up => -1,
                        Key::Down => 1,
                        Key::PageUp => -page,
                        _ => page,
                    };
                    chooser.move_selection(delta);
                    let extent = chooser.extent(rows);
                    chooser.scroll.reveal(chooser.selected, 1, extent);
                }
                (true, None)
            }
            Key::PageDown | Key::PageUp | Key::Up | Key::Down | Key::Home | Key::End
                if matches!(key, Key::PageDown | Key::PageUp)
                    || self
                        .dialog
                        .as_ref()
                        .is_some_and(|dialog| dialog.field.is_none()) =>
            {
                self.cancel_removal_review_press();
                let frame = layout::compute(self).dialog.expect("an open dialog").frame;
                let page = frame.lines.len().saturating_sub(1).max(1) as isize;
                match key {
                    Key::Home => {
                        self.dialog
                            .as_mut()
                            .expect("an open dialog")
                            .message_scroll
                            .reset();
                    }
                    Key::End => self.scroll_by(isize::MAX),
                    Key::Up => self.scroll_by(-3),
                    Key::Down => self.scroll_by(3),
                    Key::PageUp => self.scroll_by(-page),
                    _ => self.scroll_by(page),
                }
                (true, None)
            }
            Key::Enter => {
                let only_readable = self
                    .dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.confirm.is_empty());
                if only_readable {
                    self.cancel_dialog();
                    self.window_paste = None;
                } else if self
                    .dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.enter_cancels)
                {
                    self.cancel_dialog();
                } else {
                    self.confirm_dialog();
                }
                (true, None)
            }
            other => {
                if self.dialog.as_ref().is_some_and(Dialog::busy) {
                    return (false, None);
                }
                let paste_target = self
                    .dialog
                    .as_ref()
                    .map(|dialog| PasteTarget::Dialog(dialog.kind.clone()));
                let Some(field) = self
                    .dialog
                    .as_mut()
                    .filter(|dialog| dialog.key_stop().is_none())
                    .and_then(|dialog| dialog.field.as_mut())
                else {
                    return (false, None);
                };
                let revision = field.content_revision();
                let answer = apply_field_key(
                    field,
                    &mut self.text_clip,
                    &mut self.window_paste,
                    paste_target,
                    other,
                    modifiers,
                    text,
                    window_clipboard,
                );
                if field.content_revision() != revision {
                    self.rename_edited();
                }
                answer
            }
        }
    }

    /// Tab and Shift+Tab walk a question's field, check box and answers, and
    /// Enter or Space presses the answer they stand on. A dialog with two
    /// fields keeps Tab for going between them.
    fn dialog_stop_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
    ) -> bool {
        if modifiers.control || modifiers.alt || modifiers.logo {
            return false;
        }
        // A window hands Space over as the character it types.
        let key = if key == Key::Character && text == Some(" ") {
            Key::Space
        } else {
            key
        };
        let reviewed = self.removal_review_complete();
        let Some(dialog) = &mut self.dialog else {
            return false;
        };
        let standing = dialog.key_stop();
        match key {
            Key::Tab if dialog.unlock_other.is_none() => {
                let mut stops: Vec<Option<DialogStop>> = dialog
                    .key_stops()
                    .into_iter()
                    .filter(|stop| reviewed || *stop != DialogStop::Confirm)
                    .map(Some)
                    .collect();
                if dialog.field.is_some() {
                    stops.insert(0, None);
                }
                if stops.is_empty() {
                    return true;
                }
                // With nothing chosen yet in a question without a field, the
                // keys are on the answer Enter gives.
                let from = standing.or_else(|| {
                    dialog
                        .field
                        .is_none()
                        .then_some(if dialog.confirm.is_empty() {
                            DialogStop::Cancel
                        } else {
                            DialogStop::Confirm
                        })
                });
                let count = stops.len();
                let next = match stops.iter().position(|stop| *stop == from) {
                    Some(at) if modifiers.shift => (at + count - 1) % count,
                    Some(at) => (at + 1) % count,
                    None if modifiers.shift => count - 1,
                    None => 0,
                };
                dialog.key_focus = stops[next];
                self.window_paste = None;
                true
            }
            Key::Space if standing == Some(DialogStop::Checkbox) => {
                self.activate(Target::DialogCheckbox, false);
                true
            }
            Key::Enter | Key::Space => match standing {
                Some(DialogStop::Cancel) => {
                    self.cancel_dialog();
                    true
                }
                Some(DialogStop::Alternative) => {
                    self.take_alternative();
                    true
                }
                Some(DialogStop::Confirm) => {
                    if reviewed {
                        self.confirm_dialog();
                    }
                    true
                }
                Some(DialogStop::Choice(choice)) => {
                    self.answer_conflict(choice);
                    true
                }
                Some(DialogStop::Checkbox | DialogStop::ArchiveFormat) | None => false,
            },
            key if standing == Some(DialogStop::ArchiveFormat) => self.archive_format_key(key),
            key => self.conflict_key(key),
        }
    }

    fn field_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
        window_clipboard: bool,
    ) -> (bool, Option<WindowClipboard>) {
        match key {
            Key::Escape => {
                if self.focus == Focus::Filter {
                    self.clear_search();
                } else if self.focus == Focus::Path {
                    let restored = self.directory.to_string_lossy().into_owned();
                    if self.path.text() != restored {
                        self.path.set(restored);
                        self.note_file_manager_input();
                    }
                }
                self.focus = Focus::List;
                (true, None)
            }
            Key::Enter => {
                if self.focus == Focus::Path {
                    self.take_typed_path();
                } else if self.focus == Focus::Filter {
                    self.flush_search_debounce();
                    if (self.searching() || !self.filter.is_empty())
                        && !self.chosen_by_the_person
                        && self.row_count() > 0
                    {
                        self.select(self.selected.unwrap_or(0));
                    }
                }
                self.focus = Focus::List;
                (true, None)
            }
            Key::Tab => {
                self.focus = if self.focus == Focus::Path {
                    Focus::Filter
                } else {
                    Focus::List
                };
                (true, None)
            }
            Key::Down | Key::Up if self.focus == Focus::Filter => {
                self.focus = Focus::List;
                self.list_key(key, modifiers, None, window_clipboard)
            }
            other => {
                let filtering = self.focus == Focus::Filter;
                let paste_target = Some(if filtering {
                    PasteTarget::Filter
                } else {
                    PasteTarget::Path
                });
                let before = self.focused_field().text().to_owned();
                let field = if filtering {
                    &mut self.filter
                } else {
                    &mut self.path
                };
                let result = apply_field_key(
                    field,
                    &mut self.text_clip,
                    &mut self.window_paste,
                    paste_target,
                    other,
                    modifiers,
                    text,
                    window_clipboard,
                );
                if self.focused_field().text() != before {
                    self.note_file_manager_input();
                    if filtering {
                        self.on_search_changed(false);
                    }
                }
                result
            }
        }
    }

    pub fn paste_from_window(&mut self, text: &str) -> bool {
        if self.network.panel_open() {
            return self.network.paste(text);
        }
        let Some(target) = self.window_paste.take() else {
            return false;
        };
        match target {
            PasteTarget::Path | PasteTarget::Filter
                if self.dialog.is_none()
                    && matches!(
                        (&target, self.focus),
                        (PasteTarget::Path, Focus::Path) | (PasteTarget::Filter, Focus::Filter)
                    ) =>
            {
                let before = self.focused_field().text().to_owned();
                let changed = self.focused_field().insert(text);
                if self.focused_field().text() != before {
                    self.note_file_manager_input();
                }
                if changed && matches!(target, PasteTarget::Filter) {
                    self.on_search_changed(false);
                }
                changed
            }
            PasteTarget::Dialog(kind) => {
                let changed = self
                    .dialog
                    .as_mut()
                    .filter(|dialog| dialog.kind == kind && !dialog.busy())
                    .and_then(|dialog| dialog.field.as_mut())
                    .is_some_and(|field| field.insert(text));
                if changed {
                    self.rename_edited();
                    self.sync_chooser_filter();
                    self.sync_bulk_rename();
                }
                changed
            }
            PasteTarget::Path | PasteTarget::Filter => false,
        }
    }

    pub fn window_paste_failed(&mut self) {
        self.window_paste = None;
    }

    fn place_caret(&mut self, which: Focus) {
        let Some((x, _)) = self.pointer else { return };
        let layout = layout::compute(self);
        let area = match which {
            Focus::Path => layout.toolbar.path.inset_xy(FIELD_TEXT_INSET, 0),
            Focus::Filter => layout.toolbar.search.text,
            Focus::List => return,
        };
        let index = crate::controls::field_index_at(&self.text, self.field_of(which), area, x);
        match which {
            Focus::Path => self.path.place_caret(index, false),
            Focus::Filter => self.filter.place_caret(index, false),
            Focus::List => {}
        }
    }

    fn place_dialog_caret(&mut self) {
        if !self.dialog_control_enabled(Target::DialogField) {
            return;
        }
        let Some((x, _)) = self.pointer else { return };
        let layout = layout::compute(self);
        let Some(area) = layout
            .rename
            .map(crate::controls::field_text_area)
            .or_else(|| {
                layout.dialog.as_ref().map(|placed| {
                    let auto_lock = self
                        .dialog
                        .as_ref()
                        .is_some_and(|dialog| dialog.auto_lock_focused);
                    (if auto_lock {
                        placed.auto_lock
                    } else {
                        placed.field
                    })
                    .inset_xy(DIALOG_FIELD_TEXT_INSET, 0)
                })
            })
        else {
            return;
        };
        let Some(field) = self
            .dialog
            .as_ref()
            .and_then(|dialog| dialog.field.as_ref())
        else {
            return;
        };
        let index = crate::controls::field_index_at(&self.text, field, area, x);
        if let Some(field) = self
            .dialog
            .as_mut()
            .and_then(|dialog| dialog.field.as_mut())
        {
            field.place_caret(index, false);
        }
    }

    fn field_of(&self, which: Focus) -> &Field {
        match which {
            Focus::Filter => &self.filter,
            _ => &self.path,
        }
    }

    fn focused_field(&mut self) -> &mut Field {
        if self.focus == Focus::Filter {
            &mut self.filter
        } else {
            &mut self.path
        }
    }

    fn list_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
        window_clipboard: bool,
    ) -> (bool, Option<WindowClipboard>) {
        // The key its menu names for Rename, while the keys stand on a pin.
        if key == Key::F2 && modifiers == TextFieldModifiers::default() {
            if let Some((id, _)) = self.keyed_pin() {
                self.begin_pin_label(id);
                return (true, None);
            }
        }
        let (press, symbol) = crate::commands::press(key, text, modifiers);
        if let Some(c) = self.command_table().matching(&press, symbol) {
            let action = c.action;
            return self.run_command(action, window_clipboard);
        }
        (self.plain_list_key(key, modifiers, text), None)
    }

    pub fn paste_files_from_window(&mut self, clip: Clip) -> bool {
        self.try_paste_files_from_window(clip).is_ok()
    }

    pub(super) fn clear_clip(&mut self) -> bool {
        let clip = self.clip.take();
        let was_cut = clip.as_ref().is_some_and(|clip| clip.cut);
        self.retire_listing_private_clip(clip);
        self.clear_listing_cut();
        was_cut
    }

    pub(super) fn clip_notice(&mut self, cut: bool, single_name: Option<&str>, count: usize) {
        let message = match single_name {
            Some(name) => ui::owned(
                if cut {
                    "Cut {name} — paste with Ctrl+V."
                } else {
                    "Copied {name} — paste with Ctrl+V."
                },
                &[("name", name)],
            ),
            None => ui::counted(
                if cut {
                    "clip.cut.count"
                } else {
                    "clip.copy.count"
                },
                count,
                &[],
            ),
        };
        self.say_quiet(message);
    }

    pub fn try_paste_files_from_window(&mut self, clip: Clip) -> Result<(), Clip> {
        let Some(into) = self.window_file_paste.take() else {
            return Err(clip);
        };
        if self.clip.as_deref().is_some_and(|held| *held != clip) {
            self.clear_clip();
        }
        if self.searching() || self.working() {
            return Err(clip);
        }
        if clip.paths.is_empty() {
            self.say_quiet_key("There are no files on the clipboard to paste.");
            return Err(clip);
        }
        self.paste_into(clip, into)
    }

    pub fn window_file_paste_failed(&mut self, reason: impl Into<ui::Presented>) {
        self.window_file_paste = None;
        self.say_trouble(reason);
    }

    pub fn window_clipboard_replaced(&mut self) -> bool {
        self.clear_clip()
    }

    pub fn set_window_file_copy_admitted(&mut self, admitted: bool) {
        self.window_file_copy_admitted = admitted;
    }

    fn plain_list_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
    ) -> bool {
        if self.dialog.is_none() && !modifiers.control && !modifiers.alt {
            if self.pinned_key(key) || self.folder_keys && self.key_into_pins(key) {
                return true;
            }
            if matches!(key, Key::Escape | Key::Tab) {
                self.focus_pin(None);
            }
        }
        if self.folder_keys && self.dialog.is_none() && !modifiers.control && !modifiers.alt {
            if matches!(
                key,
                Key::Up
                    | Key::Down
                    | Key::Left
                    | Key::Right
                    | Key::Home
                    | Key::End
                    | Key::PageUp
                    | Key::PageDown
                    | Key::Enter
            ) {
                let event = self.folder_tree.key(key);
                return self.folder_event(event);
            }
            if matches!(key, Key::Escape | Key::Tab) {
                self.folder_keys = false;
            }
        }

        match key {
            Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End => {
                self.walk_list(key, modifiers);
            }
            Key::Enter => self.open_selection(),
            Key::Left | Key::Right if self.view.tiled() => self.walk_list(key, modifiers),
            Key::Left | Key::Right => return false,
            Key::Escape => {
                if self.searching() || !self.filter.is_empty() {
                    self.clear_search();
                } else {
                    return false;
                }
            }
            Key::Tab => self.focus = Focus::Filter,
            Key::Backspace | Key::Delete | Key::F2 | Key::F5 => return false,
            Key::Space
                if !modifiers.control
                    && !modifiers.alt
                    && self.filter.is_empty()
                    && self.begin_look() => {}
            Key::Menu | Key::F6 | Key::F8 | Key::Space | Key::Plus | Key::Minus => return false,
            Key::Character
                if text == Some(" ") && !modifiers.control && !modifiers.alt && !modifiers.logo =>
            {
                return self.filter.is_empty() && self.begin_look();
            }
            Key::Character => {
                let Some(typed) = text else { return false };
                if modifiers.logo {
                    return false;
                }
                if modifiers.alt && typed.eq_ignore_ascii_case("a") {
                    self.activate(Target::Actions, false);
                    return true;
                }
                if modifiers.control {
                    return false;
                }
                self.focus = Focus::Filter;
                self.note_file_manager_input();
                self.filter.insert(typed);
                self.on_search_changed(false);
            }
        }
        true
    }

    fn clip_selection(&mut self, cut: bool) -> (bool, Option<Clip>) {
        if self.projected_root() {
            self.notice.say(Words::quiet(ui::text(
                "Use Import to copy one ordinary device file to a local folder.",
            )));
            return (true, None);
        }
        if self.in_trash() {
            self.say_quiet_key("Restore items before copying or moving them.");
            return (true, None);
        }
        if self.gather_listing_paths(
            crate::listing_worker::SelectionPurpose::Clipboard { cut },
            crate::listing_model::PathFilter::Everything,
        ) {
            return (true, None);
        }
        let paths = self.selected_paths();
        if paths.is_empty() {
            return (false, None);
        }
        let count = paths.len();
        let single = (count == 1)
            .then(|| self.selections().next().map(|entry| entry.name.clone()))
            .flatten();
        let clip = Clip { paths, cut };
        self.clear_clip();
        self.clip = Some(Arc::new(clip.clone()));
        self.clip_notice(cut, single.as_deref(), count);
        (true, Some(clip))
    }

    fn paste(&mut self) -> bool {
        if self.in_trash() || self.searching() {
            return false;
        }
        if self.working() {
            return true;
        }
        let Some(clip) = self.clip.as_deref().cloned() else {
            return false;
        };
        if clip.paths.is_empty() {
            self.clear_clip();
            return false;
        }
        let into = self.directory.clone();
        self.paste_into(clip, into).is_ok()
    }

    fn paste_into(&mut self, clip: Clip, into: PathBuf) -> Result<(), Clip> {
        let cut = clip.cut;
        let count = clip.paths.len();
        let (request, waiting) = paste_request_and_waiting(clip, into);
        if let Some(request) = self.ask_retaining(request) {
            let paths = match request {
                Request::Move { from, .. } | Request::Copy { from, .. } => vec![from],
                Request::MoveMany { from, .. } | Request::CopyMany { from, .. } => from,
                _ => unreachable!("a rejected paste retains its original file request"),
            };
            return Err(Clip { paths, cut });
        }
        self.set_busy_owned(waiting);
        self.busy_progress = (count != 1).then_some(0);
        self.busy_device = None;
        if cut {
            self.clear_clip();
        }
        Ok(())
    }

    fn begin_new_folder(&mut self) {
        self.begin_creating(
            DialogKind::NewFolder,
            "New directory",
            "New directory",
            "create.directory.destination",
        );
    }

    fn begin_new_file(&mut self) {
        self.begin_creating(
            DialogKind::NewFile,
            "New file",
            "New file.txt",
            "create.text.destination",
        );
    }

    pub const ARCHIVE_ACTION: WidgetSource = widget_source!(Action);

    fn begin_archive_action(&mut self) {
        if self.projected_root() || self.working() {
            return;
        }
        if self.gather_listing_paths(
            crate::listing_worker::SelectionPurpose::Archive,
            crate::listing_model::PathFilter::Everything,
        ) {
            return;
        }
        match self.archive_action() {
            Some(ArchiveAction::Compress) => self.begin_compress(),
            Some(ArchiveAction::Extract) => {
                if let Some(entry) = self.single_selection().cloned() {
                    self.begin_extract(entry);
                }
            }
            None => self.say_quiet_key("Choose something to archive."),
        }
    }

    fn begin_compress(&mut self) {
        if self.gather_listing_paths(
            crate::listing_worker::SelectionPurpose::Archive,
            crate::listing_model::PathFilter::Everything,
        ) {
            return;
        }
        self.prepare_archive_paths(self.selected_paths());
    }

    fn begin_creating(
        &mut self,
        kind: DialogKind,
        title: &'static str,
        suggestion: &'static str,
        what: &'static str,
    ) {
        if self.projected_root() || self.searching() {
            return;
        }
        self.context_menu = None;
        if self.in_trash() || self.working() {
            return;
        }
        self.dialog = Some(
            Dialog::new(
                kind,
                ui::key(title),
                ui::Presented::with_detail(ui::key(what), self.directory.display().to_string()),
            )
            .with_selected_field(Field::new(ui::text(suggestion)))
            .confirming(ui::key("Create")),
        );
    }

    pub const CONTEXT_MENU_ACTION: WidgetSource = widget_source!(Action);

    fn activate_context_menu(&mut self, action: ContextMenuAction) {
        if self
            .context_menu
            .is_some_and(|menu| menu.about == MenuAbout::Sidebar)
        {
            self.activate_sidebar_menu(action);
            return;
        }
        if self.projected_root()
            && !matches!(action, ContextMenuAction::Open | ContextMenuAction::Import)
        {
            return;
        }
        if self.searching()
            && matches!(
                action,
                ContextMenuAction::NewFolder
                    | ContextMenuAction::NewFile
                    | ContextMenuAction::OpenTerminal
                    | ContextMenuAction::Restore
                    | ContextMenuAction::RestoreTo
                    | ContextMenuAction::EmptyTrash
            )
        {
            self.context_menu = None;
            return;
        }
        let item_action = matches!(
            action,
            ContextMenuAction::Restore
                | ContextMenuAction::RestoreTo
                | ContextMenuAction::PermanentDelete
        );
        if item_action && !self.trash_menu_available() {
            self.say_quiet_key(
                "The chosen Trash items changed. Choose them again before restoring or deleting them.",
            );
            return;
        }
        let captured = if item_action && self.context_menu.is_some() {
            self.trash_menu_items.take()
        } else {
            None
        };
        let about = self.context_menu.take().map(|menu| menu.about);
        self.last_click = None;
        let entry = match about {
            Some(MenuAbout::Entry(index)) => Some(index),
            Some(MenuAbout::Directory | MenuAbout::Selection | MenuAbout::Sidebar) | None => None,
        };
        match action {
            ContextMenuAction::Cut => self.run_menu_clipboard(commands::id::CUT),
            ContextMenuAction::Copy => self.run_menu_clipboard(commands::id::COPY),
            ContextMenuAction::Paste => self.run_menu_clipboard(commands::id::PASTE),
            ContextMenuAction::Archive => self.begin_archive_action(),
            ContextMenuAction::DirectoriesFirst => self.toggle_directories_first(),
            ContextMenuAction::ComparePictures => {
                if let Some(paths) = self.picture_pair() {
                    if self.begin_launch(ui::key("Opening picture comparison…")) {
                        self.ask(Request::ComparePictures(paths));
                    }
                }
            }
            ContextMenuAction::OpenInNewTab => self.open_selection_in_new_tab(),
            ContextMenuAction::NewFolder => self.begin_new_folder(),
            ContextMenuAction::Import => self.import_selection(),
            ContextMenuAction::NewFile => self.begin_new_file(),
            ContextMenuAction::OpenTerminal => self.open_terminal_here(),
            ContextMenuAction::Open => {
                if let Some(index) = entry {
                    self.select(index);
                }
                self.open_selection();
            }
            ContextMenuAction::OpenContaining => {
                if let Some(index) = entry {
                    self.select(index);
                }
                self.open_search_containing();
            }
            ContextMenuAction::OpenWith => {
                if let Some(index) = entry.or_else(|| self.chosen_index()) {
                    self.begin_open_with(index);
                }
            }
            ContextMenuAction::SetBackground => {
                if let Some(index) = entry.or_else(|| self.chosen_index()) {
                    self.set_desktop_background(index);
                }
            }
            ContextMenuAction::Rename => {
                if let Some(index) = entry {
                    self.select(index);
                }
                self.begin_rename();
            }
            ContextMenuAction::Properties => {
                if let Some(index) = entry {
                    self.select(index);
                }
                self.begin_properties();
            }
            ContextMenuAction::Trash => self.begin_delete(),
            ContextMenuAction::PermanentDelete => self.begin_permanent_items(false, captured),
            ContextMenuAction::EmptyTrash => self.begin_permanent(true),
            ContextMenuAction::Restore => self.restore_items(false, captured),
            ContextMenuAction::RestoreTo => self.restore_items(true, captured),
            ContextMenuAction::Undo => self.undo(),
            ContextMenuAction::MountImage => {
                if let Some(index) = entry.or_else(|| self.chosen_disk_image()) {
                    self.mount_disk_image(index);
                }
            }
            ContextMenuAction::CopyPath => self.copy_paths(entry),
            ContextMenuAction::Pin => {
                if let Some(path) = self.menu_folder(entry) {
                    self.pin_folder(path);
                }
            }
            ContextMenuAction::Unpin => {
                if let Some(path) = self.menu_folder(entry) {
                    self.unpin_folder(&path);
                }
            }
            ContextMenuAction::PinHere => {
                if self.can_pin_open_folder() {
                    self.pin_folder(self.directory.clone());
                }
            }
            // Rows of a pinned folder's own menu alone.
            ContextMenuAction::MovePinUp | ContextMenuAction::MovePinDown => {}
        }
        self.settle_file_rows();
    }

    fn copy_paths(&mut self, entry: Option<usize>) {
        if self.uses_listing_model() {
            self.gather_listing_paths(
                crate::listing_worker::SelectionPurpose::CopyPath,
                crate::listing_model::PathFilter::Everything,
            );
            return;
        }
        let mut paths = self.selected_paths();
        if paths.is_empty() {
            paths.extend(
                entry
                    .and_then(|index| self.rows().nth(index))
                    .map(|e| e.path.clone()),
            );
        }
        match crate::drag::try_path_text(&paths) {
            Ok(text) if !text.is_empty() => self.copied_paths = Some(text),
            Ok(_) => (),
            Err(error) => self.path_copy_failed(error),
        }
    }

    pub fn path_copy_failed(&mut self, error: crate::drag::PathTextError) {
        match error {
            crate::drag::PathTextError::NotText(path) => {
                self.say_trouble(ui::owned(
                    "The path of {name} contains characters that cannot be copied as text.",
                    &[(
                        "name",
                        &crate::hidden_characters::on_one_line(&files::display_name(&path)),
                    )],
                ));
            }
            crate::drag::PathTextError::OutOfMemory => {
                self.notice
                    .say(Words::trouble(ui::text("listing.selection.unavailable")));
            }
        }
    }

    pub fn take_copied_paths(&mut self) -> Option<WindowClipboard> {
        self.copied_paths.take().map(WindowClipboard::Offer)
    }

    fn disk_image(&self, index: usize) -> bool {
        if !self.service_manages_devices() {
            return false;
        }
        self.row(index)
            .is_some_and(|entry| entry.kind == files::Kind::File && dev::is_disk_image(&entry.path))
    }

    fn chosen_index(&self) -> Option<usize> {
        let entry = self.single_selection()?;
        self.row_index(&entry.path)
    }

    fn chosen_disk_image(&self) -> Option<usize> {
        let index = self.chosen_index()?;
        self.disk_image(index).then_some(index)
    }

    fn mount_disk_image(&mut self, index: usize) {
        let Some(entry) = self.row(index).cloned() else {
            return;
        };
        if self.working() {
            return;
        }
        let Some(service) = self.removable_epoch.clone() else {
            self.say_trouble_key(
                "The device list has not arrived yet. Try again when it is available.",
            );
            return;
        };
        let name = files::display_name(&entry.path);
        self.wait_for_owned(&name, ui::owned("Opening {name}…", &[("name", &name)]));
        self.ask(Request::Device(dev::Request::MountImage {
            service,
            path: entry.path,
        }));
    }

    fn open_terminal_here(&mut self) {
        if self.in_trash() || self.searching() {
            return;
        }
        self.open_terminal_in(self.directory.clone());
    }

    fn open_terminal_in(&mut self, directory: PathBuf) {
        if !self.begin_launch(ui::key("Opening SeedTerm here…")) {
            return;
        }
        self.ask(Request::OpenSeedTerm { directory });
    }

    fn picture_pair(&self) -> Option<[PathBuf; 2]> {
        if self.in_trash()
            || self.projected_root()
            || self.selection_count() != 2
            || !self.selection_verified()
        {
            return None;
        }
        let mut selected = self.selections();
        let pair = [selected.next()?, selected.next()?];
        pair.iter()
            .all(|entry| {
                entry.kind == files::Kind::File
                    && entry.path.extension().is_some_and(|extension| {
                        crate::picture::extensions()
                            .any(|ext| extension.eq_ignore_ascii_case(std::ffi::OsStr::new(ext)))
                    })
            })
            .then(|| pair.map(|entry| entry.path.clone()))
    }

    fn chosen(&self) -> Chosen {
        let count = self.selection_count();
        Chosen {
            count,
            paths: if count <= 3 {
                self.selected_paths()
            } else {
                Vec::new()
            },
        }
    }

    fn selected_trash(&self) -> Vec<crate::trash::Item> {
        let paths = self.selected_paths();
        let paths: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        self.trash_items
            .iter()
            .filter(|i| paths.contains(i.entry.path.as_path()))
            .cloned()
            .collect()
    }

    fn undo(&mut self) {
        if self.working() {
            return;
        }
        if !self.undo_available {
            self.say_quiet_key(
                "Nothing to undo in this window. Deleted items can still be restored from Trash.",
            );
            return;
        }
        self.set_busy_owned(ui::key("Checking files before Undo…"));
        self.ask(Request::Undo);
    }

    fn trash_still_loading(&mut self) -> bool {
        if self.in_trash() && self.trash_loading {
            self.say_quiet_key("Still reading Trash — try again once its list is here.");
            return true;
        }
        false
    }

    fn restore_items(&mut self, elsewhere: bool, captured: Option<Vec<crate::trash::Item>>) {
        if !self.in_trash() || self.working() || self.trash_still_loading() {
            return;
        }
        let items = captured.unwrap_or_else(|| self.selected_trash());
        if items.is_empty() {
            self.say_quiet_key("Choose items to restore.");
            return;
        }
        if self.refuse_unreadable_trash(&items) {
            return;
        }
        if elsewhere {
            self.dialog = Some(
                Dialog::new(
                    DialogKind::RestoreTo { items },
                    ui::key("Restore to Directory"),
                    ui::key("Enter an existing directory. Original names are kept; existing items will never be replaced."),
                )
                .with_field(Field::new(self.home.to_string_lossy().into_owned()))
                .confirming(ui::key("Restore")),
            );
        } else {
            self.set_busy_owned(ui::key("Restoring…"));
            self.ask(Request::Restore { items, into: None });
        }
    }

    fn begin_permanent(&mut self, empty: bool) {
        self.begin_permanent_items(empty, None);
    }

    fn begin_permanent_items(&mut self, empty: bool, captured: Option<Vec<crate::trash::Item>>) {
        if (empty && !self.in_trash()) || self.working() {
            return;
        }
        if !self.in_trash() {
            if self.gather_listing_paths(
                crate::listing_worker::SelectionPurpose::PermanentDelete,
                crate::listing_model::PathFilter::Everything,
            ) || self.refuse_unverified()
            {
                return;
            }
            self.prepare_permanent_paths(self.selected_paths());
            return;
        }
        if self.trash_still_loading() {
            return;
        }
        let mut unreadable = 0;
        let items = if self.in_trash() {
            if empty {
                let (items, left): (Vec<_>, Vec<_>) = self
                    .trash_items
                    .iter()
                    .cloned()
                    .partition(crate::trash::Item::can_modify);
                unreadable = left.len();
                items
            } else {
                captured.unwrap_or_else(|| self.selected_trash())
            }
        } else {
            Vec::new()
        };
        if !empty && self.refuse_unreadable_trash(&items) {
            return;
        }
        if items.is_empty() && unreadable > 0 {
            self.say_trouble(ui::counted("trash.empty.unreadable.only", unreadable, &[]));
            return;
        }
        self.show_permanent_confirmation(empty, Vec::new(), items, None, unreadable);
    }

    fn background_image(&self, index: usize) -> bool {
        self.row(index).is_some_and(|entry| {
            entry.kind == files::Kind::File
                && entry
                    .path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        matches!(
                            extension.to_ascii_lowercase().as_str(),
                            "png"
                                | "jpg"
                                | "jpeg"
                                | "webp"
                                | "bmp"
                                | "gif"
                                | "tif"
                                | "tiff"
                                | "avif"
                        )
                    })
        })
    }

    fn set_desktop_background(&mut self, index: usize) {
        if self.working() || !self.background_image(index) {
            return;
        }
        let Some(entry) = self.row(index).cloned() else {
            return;
        };
        self.wait_owned(ui::key("Opening Settings to prepare this background…"));
        self.ask(Request::OpenWith {
            path: entry.path,
            mime_type: "application/octet-stream".into(),
            program: crate::open_with::Program {
                kind: crate::open_with::ProgramKind::App,
                program: "settings".into(),
                name: "Settings".into(),
                detail: ui::text("Import and apply this desktop background").into(),
                claims: false,
                takes_file: true,
                default: false,
            },
            always: false,
        });
    }

    pub const OPEN_WITH_ACTION: WidgetSource = widget_source!(Action);

    fn begin_open_with(&mut self, index: usize) {
        let Some(entry) = self.row(index).cloned() else {
            return;
        };
        let mut dialog = Dialog::new(
            DialogKind::OpenWith {
                path: entry.path.clone(),
            },
            ui::owned("Open {name} with…", &[("name", &entry.name)]),
            ui::key("Choose a program. Typing narrows the list."),
        )
        .with_field(Field::new(""))
        .confirming(ui::key("Open"));
        dialog.chooser = Some(ProgramChooser::loading());
        let request = allocate_open_with_query();
        dialog.open_with_query = Some(request);
        self.cancel_press();
        self.dialog = Some(dialog);
        self.ask(Request::OpenWithProgramsOwned {
            request,
            path: entry.path,
        });
    }

    pub fn open_with_programs_owned(
        &mut self,
        request: u64,
        path: &Path,
        result: Result<crate::open_with::Programs, String>,
    ) -> bool {
        let Some(dialog) = self.dialog.as_mut() else {
            return false;
        };
        if dialog.kind
            != (DialogKind::OpenWith {
                path: path.to_path_buf(),
            })
            || dialog.open_with_query != Some(request)
        {
            return false;
        }
        let query = dialog
            .field
            .as_ref()
            .map(|field| field.text().to_owned())
            .unwrap_or_default();
        if !dialog
            .chooser
            .as_ref()
            .is_some_and(|chooser| chooser.loading)
        {
            return false;
        }
        dialog.open_with_query = None;
        match result {
            Ok(answer) => dialog
                .chooser
                .as_mut()
                .expect("checked above")
                .offer(answer, &query),
            Err(reason) => self.change_dialog_guarded(|dialog| {
                let chooser = dialog.chooser.as_mut().expect("checked above");
                chooser.loading = false;
                chooser.failed = true;
                dialog.set_complaint(Some(reason.into()));
                dialog.set_label(3, ui::key("Retry").into());
            }),
        }
        true
    }

    fn retry_open_with(&mut self) {
        let Some(dialog) = self.dialog.as_mut() else {
            return;
        };
        let DialogKind::OpenWith { path } = &dialog.kind else {
            return;
        };
        if !dialog
            .chooser
            .as_ref()
            .is_some_and(|chooser| chooser.failed)
        {
            return;
        }
        let path = path.clone();
        let request = allocate_open_with_query();
        dialog.open_with_query = Some(request);
        dialog.chooser = Some(ProgramChooser::loading());
        dialog.set_complaint(None);
        dialog.clear_label(3);
        let identity = dialog.identity;
        if let Some((owner, guard)) = &mut self.name_controls {
            if *owner == identity {
                guard.reset();
            }
        }
        self.ask(Request::OpenWithProgramsOwned { request, path });
    }

    pub fn opened_with(&mut self, path: &Path, result: Result<crate::open_with::Opened, String>) {
        self.launch_answered();
        let name = files::display_name(path);
        match result {
            Ok(opened) => {
                let base = ui::format_presented(
                    if opened.took_file {
                        "Opened {name} with {application}."
                    } else {
                        "Started {application}. It cannot be handed a file, so open {name} from inside it."
                    },
                    &[("name", &name), ("application", &opened.application)],
                    "File operation information",
                    format!("{}\n{}", path.display(), opened.application),
                );
                let message = if matches!(opened.remembered, Some(Ok(()))) {
                    ui::combine(base, ui::key("open.with.remembered").into())
                } else {
                    base
                };
                self.say_launched(match opened.remembered {
                    Some(Err(reason)) => Err(ui::combine(message, reason.into())),
                    _ => Ok(message),
                });
            }
            Err(reason) => self.say_launched(Err(reason.into())),
        }
    }

    fn sync_chooser_filter(&mut self) {
        let Some(dialog) = self.dialog.as_mut() else {
            return;
        };
        let (Some(chooser), Some(field)) = (dialog.chooser.as_mut(), dialog.field.as_ref()) else {
            return;
        };
        if chooser.query != field.text() {
            chooser.refilter(field.text());
        }
    }

    fn chooser_viewport(&self) -> usize {
        layout::compute(self)
            .dialog
            .map_or(1, |dialog| layout::chooser_rows(dialog.list))
    }

    pub fn chooser_remembers(&self) -> bool {
        self.dialog
            .as_ref()
            .and_then(|dialog| dialog.chooser.as_ref())
            .is_some_and(|chooser| chooser.always && chooser.can_remember())
    }

    fn begin_rename(&mut self) {
        if self.defer_listing_action(listing_ui::DeferredAction::Rename) {
            return;
        }
        if self.projected_root() {
            return;
        }
        if self.in_trash() || self.working() {
            return;
        }
        let Some(entry) = self.single_selection().cloned() else {
            if self.selection_count() > 1 && !self.refuse_unverified() {
                self.begin_rename_many();
            }
            return;
        };
        if self.refuse_unverified() {
            return;
        }
        self.edit_name(&entry);
    }

    pub(crate) fn selection_verified(&self) -> bool {
        if let Some(window) = &self.listing.shown {
            return window.summary.selected_unverified == 0;
        }
        self.selections().all(Entry::facts_known)
    }

    fn refuse_unverified_entry(&mut self, entry: &Entry) {
        let reason = match &entry.facts {
            files::Facts::Unreadable(reason) => reason.clone(),
            _ => String::new(),
        };
        self.say_trouble_detail(
            ui::owned(
                "What {name} leads to could not be looked at. Refresh, then try again.",
                &[("name", &entry.name)],
            ),
            reason,
        );
    }

    fn refuse_unverified(&mut self) -> bool {
        if self.selection_verified() {
            return false;
        }
        self.say_trouble_key(
            "The details of something chosen could not be read, so it is not changed. Refresh, then try again.",
        );
        true
    }

    fn begin_delete(&mut self) {
        if self.in_trash() {
            self.begin_permanent(false);
            return;
        }
        if self.working() {
            return;
        }
        if !self.listing_selection_pending() && self.refuse_unverified() {
            return;
        }
        if self.gather_listing_paths(
            crate::listing_worker::SelectionPurpose::Trash,
            crate::listing_model::PathFilter::Everything,
        ) {
            return;
        }
        self.prepare_trash_paths(self.selected_paths());
    }

    fn prepare_trash_paths(&mut self, paths: Vec<PathBuf>) {
        let Some(first) = paths.first() else {
            return;
        };
        let count = paths.len();
        let title = if count == 1 {
            ui::owned(
                "Move {name} to Trash?",
                &[("name", &files::display_name(first))],
            )
        } else {
            ui::counted("trash.ask.count", count, &[])
        };
        let dialog = Dialog::new(
            DialogKind::ConfirmDelete { paths },
            title,
            ui::key("These items will be kept in Trash. Restore them there, or use Undo (Ctrl+Z) in this window."),
        )
        .confirming(ui::key("Move to Trash"));
        self.dialog = Some(dialog);
    }

    pub fn summary(&self) -> String {
        if self.searching() {
            return self.search_status_text();
        }
        let mut parts = Vec::from_iter(self.git_summary());
        parts.push(self.folder_summary());
        parts.extend(
            self.single_selection()
                .and_then(|entry| self.git_entry_description(entry))
                .map(str::to_owned),
        );
        parts.join(" · ")
    }

    fn measure_entries<'a>(
        &self,
        entries: impl IntoIterator<Item = &'a Entry>,
    ) -> (u64, bool, bool) {
        let mut bytes = 0u64;
        let mut counted = true;
        let mut remembered = false;
        for entry in entries {
            bytes = bytes.saturating_add(entry.room());
            counted &= (entry.facts_known() && !entry.is_directory())
                || self
                    .folders
                    .get(&entry.path)
                    .is_some_and(|measured| measured.done && measured.complete);
            remembered |= self.remembered_size(entry);
        }
        (bytes, counted, remembered)
    }

    pub(super) fn format_folder_summary(&self, stats: SummaryCounts) -> String {
        let mut summary = if stats.count == stats.total {
            ui::items(stats.count)
        } else {
            ui::render(&ui::counted(
                "summary.filtered",
                stats.total,
                &[("shown", &crate::regional::integer(stats.count))],
            ))
        };
        if stats.bytes > 0 {
            summary.push_str(&format!(
                " · {}{}",
                size_mark(stats.remembered, stats.counted),
                files::format_size(stats.bytes)
            ));
        }
        if let Some(entry) = self.single_selection() {
            summary.push_str(&format!(" · {}", entry.name));
            if let Some(size) = self.entry_size(entry) {
                summary.push_str(&format!(" ({size})"));
            }
        } else if stats.selected > 1 {
            summary.push_str(&format!(
                " · {}",
                ui::render(&ui::counted("summary.selected", stats.selected, &[]))
            ));
            if stats.selected_bytes > 0 {
                summary.push_str(&format!(
                    " ({}{})",
                    size_mark(stats.selected_remembered, stats.selected_counted),
                    files::format_size(stats.selected_bytes)
                ));
            }
        }
        summary
    }

    fn folder_summary(&self) -> String {
        if let Some(summary) = self.listing_summary() {
            return summary;
        }
        let total = self
            .entries
            .iter()
            .filter(|entry| {
                self.searching() || self.in_trash() || self.show_hidden || !entry.hidden()
            })
            .count();
        let (bytes, counted, remembered) = self.measure_entries(self.rows());
        let selected = self.selection_count();
        let (selected_bytes, selected_counted, selected_remembered) = if selected > 1 {
            self.measure_entries(self.selections())
        } else {
            (0, true, false)
        };
        self.format_folder_summary(SummaryCounts {
            count: self.shown.len(),
            total,
            bytes,
            remembered,
            counted,
            selected,
            selected_bytes,
            selected_remembered,
            selected_counted,
        })
    }

    pub fn size_text(&self, entry: &Entry) -> String {
        self.entry_size(entry).unwrap_or_else(|| {
            if entry.is_directory() && self.measuring(&entry.path) {
                crate::text::ELLIPSIS.to_string()
            } else {
                String::new()
            }
        })
    }

    pub fn entry_size(&self, entry: &Entry) -> Option<String> {
        if let Some(said) = unknown_details(entry) {
            return Some(said.to_owned());
        }
        if !entry.is_directory() {
            return Some(files::format_size(entry.size));
        }
        let measured = self.folders.get(&entry.path)?;
        Some(format!(
            "{}{}",
            size_mark(measured.remembered, measured.done && measured.complete),
            files::format_size(measured.bytes)
        ))
    }

    fn remembered_size(&self, entry: &Entry) -> bool {
        entry.is_directory()
            && self
                .folders
                .get(&entry.path)
                .is_some_and(|measured| measured.remembered)
    }
}

pub(super) struct SummaryCounts {
    pub count: usize,
    pub total: usize,
    pub bytes: u64,
    pub remembered: bool,
    pub counted: bool,
    pub selected: usize,
    pub selected_bytes: u64,
    pub selected_remembered: bool,
    pub selected_counted: bool,
}

#[allow(clippy::too_many_arguments)]
fn apply_field_key(
    field: &mut Field,
    text_clip: &mut String,
    window_paste: &mut Option<PasteTarget>,
    paste_target: Option<PasteTarget>,
    key: Key,
    modifiers: TextFieldModifiers,
    text: Option<&str>,
    window_clipboard: bool,
) -> (bool, Option<WindowClipboard>) {
    let secret = field.is_secret();
    let outcome = text_field_key(key, text, modifiers)
        .map_or(FieldOutcome::Ignored, |edit| field.key(edit, modifiers));
    let mut copied = None;
    let mut wants_paste = false;
    match outcome {
        FieldOutcome::Command(TextFieldCommand::Copy) => {
            copied = (!secret).then(|| (field.selected().to_owned(), false));
        }
        FieldOutcome::Command(TextFieldCommand::Cut) => {
            let taken = field.take_selection();
            copied = (!secret).then_some((taken, true));
        }
        FieldOutcome::Command(TextFieldCommand::Paste) => {
            if window_clipboard {
                wants_paste = true;
            } else {
                field.insert(text_clip);
            }
        }
        FieldOutcome::Command(_) | FieldOutcome::Edited => {}
        FieldOutcome::Ignored => {
            return (
                match text {
                    Some(typed) if !modifiers.control && !modifiers.logo => field.insert(typed),
                    _ => false,
                },
                None,
            );
        }
    }
    let asked = if let Some((taken, cut)) = copied {
        if window_clipboard {
            Some(if cut {
                WindowClipboard::Took(taken)
            } else {
                WindowClipboard::Offer(taken)
            })
        } else {
            *text_clip = taken;
            None
        }
    } else if wants_paste {
        *window_paste = paste_target;
        Some(WindowClipboard::Wanted)
    } else {
        None
    };
    (true, asked)
}

pub(super) fn paste_request_and_waiting(
    clip: Clip,
    into: PathBuf,
) -> (Request, crate::regional::OwnedMessage) {
    let count = clip.paths.len();
    let (name_key, count_key) = if clip.cut {
        ("Moving {name}…", "paste.move.count")
    } else {
        ("Copying {name}…", "paste.copy.count")
    };
    let waiting = if let [path] = clip.paths.as_slice() {
        ui::owned(name_key, &[("name", &files::display_name(path))])
    } else {
        ui::counted(count_key, count, &[])
    };
    let Clip { mut paths, cut } = clip;
    let request = if count == 1 {
        let from = paths.pop().expect("one pasted path");
        if cut {
            Request::Move { from, into }
        } else {
            Request::Copy { from, into }
        }
    } else if cut {
        Request::MoveMany { from: paths, into }
    } else {
        Request::CopyMany { from: paths, into }
    };
    (request, waiting)
}

pub(super) fn trash_move_waiting(paths: &[PathBuf]) -> crate::regional::OwnedMessage {
    if let [path] = paths {
        ui::owned(
            "Moving {name} to Trash…",
            &[("name", &files::display_name(path))],
        )
    } else {
        ui::counted("trash.move.count", paths.len(), &[])
    }
}

fn managed_session_path(path: &Path) -> bool {
    path.starts_with(crate::network_locations_protocol::SESSION_FILESYSTEMS_DIRECTORY)
}

pub(crate) fn unknown_details(entry: &Entry) -> Option<&'static str> {
    match entry.facts {
        files::Facts::Known => None,
        files::Facts::Pending => Some(ui::text("Checking…")),
        files::Facts::Unreadable(_) => Some(ui::text("Details unreadable")),
    }
}

impl crate::field_input::Host for App {
    fn text_field(&self) -> Option<crate::field_input::View<'_>> {
        if self.context_menu.is_some() {
            return None;
        }
        if self.network.panel_open() {
            return crate::network::text_field(self);
        }
        let (field, area) = if let Some(dialog) = &self.dialog {
            if dialog.busy() || dialog.key_stop().is_some() {
                return None;
            }
            (
                dialog.field.as_ref()?,
                if self.renaming() {
                    crate::controls::field_text_area(layout::rename_of(self)?)
                } else {
                    (if dialog.auto_lock_focused {
                        layout::dialog_of(self)?.auto_lock
                    } else {
                        layout::dialog_of(self)?.field
                    })
                    .inset_xy(DIALOG_FIELD_TEXT_INSET, 0)
                },
            )
        } else {
            if self.sidebar_split.has_keys() {
                return None;
            }
            match self.focus {
                Focus::Path => (
                    &self.path,
                    layout::toolbar_of(self).path.inset_xy(FIELD_TEXT_INSET, 0),
                ),
                Focus::Filter => (&self.filter, layout::toolbar_of(self).search.text),
                Focus::List => return None,
            }
        };
        Some(crate::field_input::View {
            field,
            text: &self.text,
            area,
            size: crate::theme::text_size(),
        })
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if self.context_menu.is_some() {
            return false;
        }
        if self.network.panel_open() {
            return crate::network::focus_text_field_at(self, x, y);
        }
        self.sidebar_split.give_keys_back();
        let layout = layout::compute(self);
        if self.dialog.is_some() {
            if let Some(area) = layout.rename {
                return area.holds(x, y) && self.dialog_control_enabled(Target::DialogField);
            }
            if let Some(placed) = layout.dialog {
                if placed.auto_lock.holds(x, y)
                    && self.dialog_control_enabled(Target::DialogAutoLock)
                {
                    self.focus_unlock_input(true);
                    return true;
                }
                if placed.field.holds(x, y) && self.dialog_control_enabled(Target::DialogField) {
                    self.focus_unlock_input(false);
                    return true;
                }
            }
            return false;
        }
        if layout.toolbar.path.holds(x, y) {
            let last = layout.toolbar.crumbs.len().saturating_sub(1);
            let on_step = layout.toolbar.crumbs[..last]
                .iter()
                .any(|(rect, _, _)| rect.holds(x, y));
            if on_step {
                return false;
            }
            self.focus = Focus::Path;
            true
        } else if layout.toolbar.search.part_at(x, y) == Some(crate::find_bar::BoxPart::Text) {
            self.focus = Focus::Filter;
            true
        } else {
            false
        }
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        if self.context_menu.is_some() {
            return None;
        }
        if self.network.panel_open() {
            return self.network.text_field_mut();
        }
        if self.dialog.as_ref().is_some_and(Dialog::busy) {
            return None;
        }
        if let Some(dialog) = &mut self.dialog {
            if dialog.key_stop().is_some() {
                return None;
            }
            return dialog.field.as_mut();
        }
        if self.sidebar_split.has_keys() {
            return None;
        }
        match self.focus {
            Focus::Path => Some(&mut self.path),
            Focus::Filter => Some(&mut self.filter),
            Focus::List => None,
        }
    }
    fn text_field_changed(&mut self) {
        if self.dialog.is_none() && !self.network.panel_open() && self.focus == Focus::Path {
            self.note_file_manager_input();
        }
        if self.network.panel_open() {
            self.network.edited();
            crate::network::reveal_field(self);
        } else if self.dialog.is_some() {
            self.rename_edited();
            self.sync_chooser_filter();
            self.sync_bulk_rename();
        } else if self.focus == Focus::Filter {
            self.note_file_manager_input();
            self.on_search_changed(false);
        }
    }
}

fn reconcile_selection<'a>(
    rows: impl IntoIterator<Item = &'a Path>,
    mut paths: HashSet<PathBuf>,
) -> BTreeSet<usize> {
    let mut selected = BTreeSet::new();
    if paths.is_empty() {
        return selected;
    }
    for (row, path) in rows.into_iter().enumerate() {
        if paths.remove(path) {
            selected.insert(row);
            if paths.is_empty() {
                break;
            }
        }
    }
    selected
}

#[cfg(test)]
impl App {
    pub fn work_now(&mut self) {
        self.queue_visible_work();
        let generation = self.generation();
        for job in self.take_size_jobs() {
            if let Some(measured) =
                sizes::measure(&job.path, job.generation, &generation, &mut |_| true)
            {
                self.measured(measured);
            }
        }
        for job in self.take_preview_jobs() {
            self.previewed(job.make_now());
        }
    }
}

pub fn expand_home(typed: &str, home: &Path) -> PathBuf {
    let trimmed = typed.trim();
    if trimmed == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(trimmed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewFailure {
    External(String),
    NotRegular,
    NotText,
}
pub(crate) fn preview_text(path: &Path) -> Result<String, PreviewFailure> {
    match crate::saved::open_regular(path) {
        Ok(Some(file)) => read_preview(file, PREVIEW_BYTES),
        Ok(None) => Err(PreviewFailure::External(
            std::io::Error::from_raw_os_error(rustix::io::Errno::NOENT.raw_os_error()).to_string(),
        )),
        Err(crate::saved::Why::Unopenable(words)) => Err(PreviewFailure::External(words)),
        Err(crate::saved::Why::NotRegular) => Err(PreviewFailure::NotRegular),
        Err(why) => Err(PreviewFailure::External(why.to_string())),
    }
}

fn read_preview(file: impl std::io::Read, limit: usize) -> Result<String, PreviewFailure> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let read = file
        .take(limit as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| PreviewFailure::External(error.to_string()))?;
    if read == 0 {
        return Ok(String::new());
    }
    if bytes.contains(&0) {
        return Err(PreviewFailure::NotText);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn preview_lines(text: &str, lines: usize) -> String {
    let mut kept: Vec<&str> = text.lines().take(lines).collect();
    if text.lines().nth(lines).is_some() {
        kept.push("…");
    }
    kept.join("\n")
}

#[cfg(test)]
mod recovery_flow;

#[cfg(test)]
mod tests {
    #[test]
    fn local_main_listings_are_pending_and_change_bursts_request_one_follow_up() {
        use seeddesk_app_ui::inventory::ContentState;
        let scratch = Directory::new("async-local-main");
        scratch.write("old.txt", "old");
        let mut app = raw_app(&scratch.path, &scratch.path);
        assert_eq!(app.location_state(), ContentState::Pending);
        assert!(app.entries.is_empty());
        let first = app.pending_listing_request.unwrap();
        let requests = app.take_requests();
        assert_eq!(
            requests
                .iter()
                .filter(|r| matches!(
                    r,
                    Request::ListDirectory {
                        owner: super::ListOwner::Main,
                        ..
                    }
                ))
                .count(),
            1
        );
        for _ in 0..100 {
            app.reload();
        }
        assert!(app.take_requests().is_empty());
        app.directory_listed(first, scratch.path.clone(), files::list(&scratch.path));
        assert_eq!(app.row_names(), ["old.txt"]);
        assert!(app.reading_directory());
        let next = app.pending_listing_request.unwrap();
        assert_ne!(first, next);
        assert_eq!(
            app.take_requests()
                .iter()
                .filter(|r| matches!(r, Request::ListDirectory { .. }))
                .count(),
            1
        );
        app.directory_listed(
            next,
            scratch.path.clone(),
            Err("fixture disk unavailable".into()),
        );
        assert_eq!(app.location_state(), ContentState::Failed);
        assert_eq!(app.row_names(), ["old.txt"]);
        assert!(app.notice.text().contains("fixture disk unavailable"));
    }

    #[test]
    fn leaving_and_returning_to_a_local_folder_fences_old_replies_and_keeps_tree_identity() {
        let scratch = Directory::new("async-local-a-b-a");
        let b = scratch.path.join("other");
        fs::create_dir(&b).unwrap();
        let mut app = raw_app(&scratch.path, &scratch.path);
        let old = app.pending_listing_request.unwrap();
        app.take_requests();
        let root = (0, app.home.clone());
        let event = app.folder_tree.toggle(&root);
        app.folder_event(event);
        let (tree, _) = app.take_tree_list_request();
        app.go(&b);
        app.finish_fixture_checks();
        app.go(&scratch.path);
        app.finish_fixture_checks();
        let current = app.pending_listing_request.unwrap();
        assert_ne!(old, current);
        app.directory_listed(old, scratch.path.clone(), Ok(Vec::new()));
        assert!(app.reading_directory());
        app.directory_listed(tree, scratch.path.clone(), files::list(&scratch.path));
        assert!(app.reading_directory());
        app.directory_listed(current, scratch.path.clone(), files::list(&scratch.path));
        assert!(!app.reading_directory());
        assert_eq!(app.row_names(), ["other"]);
    }

    #[test]
    fn a_newer_request_for_the_current_folder_retires_a_held_navigation() {
        let (scratch, mut app) = window("current-folder-retires-navigation");
        app.fixture_checks_inline = false;
        app.say("Keep this notice.");
        let notice = app.notice.text().to_owned();
        let back = app.back.clone();
        let forward = app.forward.clone();
        let b = scratch.path.join("Bilder");
        app.go(&b);
        assert_eq!(app.directory, scratch.path, "the navigation reply is held");
        let index = app
            .requests
            .iter()
            .position(|request| matches!(request, Request::InspectNavigation { .. }))
            .expect("B owns an actual queued navigation check");
        let check = app.requests.remove(index);
        let identity = match &check {
            Request::InspectNavigation { request, path } => {
                assert_eq!(path, &b);
                *request
            }
            _ => unreachable!(),
        };
        let reply = crate::worker::check_answer(check).unwrap();
        assert!(matches!(&reply, crate::worker::Event::NavigationInspected {
            request, path, directory: Ok(true)
        } if *request == identity && path == &b));

        app.go(&scratch.path);
        let listing = app
            .listing_identity()
            .expect("the current folder still reloads");
        assert!(app.requests.iter().any(|request| matches!(request,
            Request::ListDirectory { owner: ListOwner::Main, request, path }
                if *request == listing && path == &scratch.path)));
        assert!(
            !app.worker_event(reply),
            "the old exact successful reply owns nothing"
        );
        assert!(app.pending_navigation.is_none());
        assert_eq!(app.directory, scratch.path);
        assert_eq!(app.listing_identity(), Some(listing));
        assert!(app.reading_directory());
        assert_eq!(app.back, back);
        assert_eq!(app.forward, forward);
        assert_eq!(app.notice.text(), notice);
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path);
        assert!(!app.reading_directory());
        assert_eq!(app.notice.text(), notice);
    }

    #[test]
    fn folder_branches_are_lazy_and_worker_replies_do_not_replace_the_open_directory() {
        let (scratch, mut app) = window("folder-tree");
        let root = (0, app.home.clone());
        let event = app.folder_tree.toggle(&root);
        assert!(app.folder_event(event));
        let (request, path) = app.take_list_request();
        assert_eq!(path, scratch.path);
        app.directory_listed(request, path.clone(), files::list(&path));
        assert_eq!(app.directory, scratch.path);
        let child = (0, scratch.path.join("Bilder"));
        assert!(app.folder_tree.rows().iter().any(|r| r.node.id == child));
        assert!(!app
            .folder_tree
            .rows()
            .iter()
            .any(|r| r.node.label == "notes.txt"));
        app.folder_tree.select(&child);
        app.folder_event(crate::tree::Event::Selected(child.clone()));
        assert_eq!(app.directory, child.1);
        assert_eq!(app.folder_tree.selected(), Some(&child));
    }

    const TEST_SERVICE: &str = "11111111111111111111111111111111";

    use super::{
        expand_home, next_foreground_identity, preview_lines, read_preview, App, ArchiveAction,
        Clip, ContextMenuAction, Dialog, DialogKind, DropAction, Focus, Key, ListOwner, Measured,
        MenuAbout, Outcome, PendingWork, Request, Stamp, View, WindowClipboard,
    };
    use crate::devices;
    use crate::field::Field;
    use crate::field_input::Host;
    use crate::files;
    use crate::files::Column;
    use crate::frames::Damage;
    use crate::geom::Rect;
    use crate::layout::{self, Target};
    use crate::preview::Preview;
    use crate::status_line::Tone;
    use crate::test_helpers::{
        alt, connection, control, control_shift, device_reply, device_snapshot, entry_of,
        fixture_app, made_preview, measured_entry, open_with_program, outcome, plain, raw_app,
        run_worker_requests, sample_app, shift, test_drive, test_volume, Directory,
        TestShellBrowser,
    };
    use crate::text::Text;
    use seeddesk_ui::TextFieldModifiers;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    #[track_caller]
    fn window(name: &str) -> (Directory, App) {
        sample_app(name)
    }

    #[track_caller]
    fn window_with_a_program(name: &str) -> (Directory, App) {
        let scratch = Directory::new(name);
        scratch.write("notes.txt", "hello");
        let program = scratch.path.join("run-me");
        scratch.write("run-me", "#!/bin/sh\nexit 0\n");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("the mode");
        let app = fixture_app(&scratch.path);
        (scratch, app)
    }

    #[track_caller]
    fn open_context_menu(app: &mut App) {
        let list = layout::compute(app).list;
        let x = list.body.right() - 12;
        let y = list.body.bottom() - 12;
        assert!(
            list.rows
                .iter()
                .all(|(row, _)| !row.holds(f64::from(x), f64::from(y))),
            "the menu test point must be on the unused part of the list"
        );
        app.pointer_moved(f64::from(x), f64::from(y));
        assert!(app.secondary_press());
        assert!(app.context_menu.is_some());
    }

    #[track_caller]
    fn crowded_window(name: &str) -> (Directory, App) {
        let scratch = Directory::new(name);
        for index in 0..80 {
            scratch.write(format!("file-{index:02}.txt"), "x");
        }
        let app = fixture_app(&scratch.path);
        (scratch, app)
    }

    #[test]
    fn a_right_click_on_the_status_bar_below_a_cut_row_neither_chooses_it_nor_opens_a_menu() {
        let (_scratch, mut app) = crowded_window("right-click-status-bar");
        let list = layout::compute(&app).list;
        let chosen_before = app.selected_names();
        let (cut, cut_index) = *list
            .rows
            .iter()
            .find(|(row, _)| row.y < list.body.bottom() && row.bottom() > list.body.bottom())
            .expect("the bottom of the list cuts through a row");
        let status_top = app.area().bottom() - crate::theme::status_height();
        assert!(
            status_top < cut.bottom(),
            "the cut row reaches under the status bar"
        );
        app.pointer_moved(f64::from(cut.x + 40), f64::from(status_top + 1));
        app.secondary_press();
        assert!(
            app.context_menu.is_none(),
            "no menu opens over the status bar"
        );
        assert!(!app.is_selected(cut_index), "the cut row is not chosen");
        assert_eq!(app.selected_names(), chosen_before, "the choice stands");

        app.pointer_moved(f64::from(cut.x + 40), f64::from(cut.y + 1));
        assert!(app.secondary_press());
        assert!(app.context_menu.is_some());
        assert!(app.is_selected(cut_index));
    }

    #[test]
    fn a_right_click_inside_the_network_panel_leaves_the_file_behind_it_alone() {
        let (_scratch, mut app) = crowded_window("right-click-network-panel");
        app.activate(Target::NetworkAdd, false);
        assert!(app.network.panel_open());
        let panel = crate::network::panel(&app);
        let list = layout::compute(&app).list;
        let (behind, _) = list
            .rows
            .iter()
            .map(|(row, index)| (row.intersect(list.body).intersect(panel), *index))
            .find(|(area, _)| area.width > 2 && area.height > 2)
            .expect("a file stands behind the panel");
        let chosen_before = app.selected_names();
        app.pointer_moved(f64::from(behind.centre_x()), f64::from(behind.centre_y()));
        app.secondary_press();
        assert!(app.context_menu.is_none());
        assert_eq!(app.selected_names(), chosen_before, "the choice stands");
        assert!(app.network.panel_open(), "the panel stays open");
    }

    #[test]
    fn operation_lifecycle_close_cancels_only_its_owner_and_retains_the_final_receipt() {
        use crate::worker::Event;
        use std::sync::atomic::Ordering;
        let (scratch, mut app) = window("operation-close-receipt");
        app.take_requests();
        app.ask(Request::Copy {
            from: scratch.path.join("notes.txt"),
            into: scratch.path.clone(),
        });
        let first = app.take_file_op();
        let token = first.cancellation();
        let identity = app.pending_file_identity().unwrap();
        assert!(!app.request_file_close());
        assert_eq!(app.file_close_waiting(), Some(identity));
        assert!(token.load(Ordering::Relaxed));
        assert!(app.file_close_receipt().is_none());
        assert!(!app.file_operation_event(identity + 1, Event::Done(Outcome::default())));
        assert!(!app.request_file_close());
        let final_outcome = outcome("Stopped: partial output remains in the destination.", true);
        assert!(app.file_operation_event(identity, Event::Done(final_outcome.clone())));
        assert_eq!(app.file_close_receipt(), Some((identity, &final_outcome)));
        assert!(app.request_file_close());
        assert!(
            !app.exit,
            "completion preserves the receipt until an explicit close"
        );
        app.ask(Request::CreateArchive {
            from: vec![scratch.path.join("notes.txt")],
            destination: scratch.path.join("notes.zip"),
        });
        let second = app.take_file_op();
        assert!(
            app.transfer_active,
            "archive work supports the same exact Stop action"
        );
        assert!(!second.cancellation().load(Ordering::Relaxed));
        token.store(true, Ordering::Relaxed);
        assert!(!second.cancellation().load(Ordering::Relaxed));
        assert!(app.file_close_receipt().is_none());
    }

    #[test]
    fn operation_lifecycle_non_cancellable_close_waits_for_result_and_worker_loss_is_honest() {
        use crate::worker::Event;
        let (scratch, mut app) = window("operation-close-move");
        app.take_requests();
        app.ask(Request::Rename {
            path: scratch.path.join("notes.txt"),
            name: "renamed.txt".into(),
        });
        let identity = app.pending_file_identity().unwrap();
        assert!(!app.request_file_close());
        assert!(!app.transfer_cancel_requested);
        assert!(app.file_operation_event(identity, Event::Done(Outcome::default())));
        assert!(app.file_close_receipt().is_some());
        assert!(app.request_file_close());
        app.ask(Request::Copy {
            from: scratch.path.join("notes.txt"),
            into: scratch.path.clone(),
        });
        let identity = app.pending_file_identity().unwrap();
        assert!(!app.request_file_close());
        app.worker_stopped(crate::worker::WorkerSource::File);
        assert_eq!(app.file_close_waiting(), None);
        let (owner, outcome) = app.file_close_receipt().expect("unknown result receipt");
        assert_eq!(owner, identity);
        assert!(outcome.failed && outcome.display_message().contains("not known"));
        assert!(app.request_file_close());
    }

    #[test]
    fn operation_lifecycle_listing_capacity_is_fenced_to_current_navigation() {
        let (scratch, mut app) = window("listing-capacity");
        app.take_requests();
        app.directory_loading = true;
        let request = app.begin_listing();
        assert!(!app.listing_capacity(request + 1, true));
        assert!(!app.listing_waiting_capacity());
        assert!(app.listing_capacity(request, true));
        assert!(app.listing_waiting_capacity());
        app.directory_listed(request, scratch.path.clone(), Ok(Vec::new()));
        assert!(!app.listing_waiting_capacity());
        assert!(!app.listing_capacity(request, true));
    }

    #[test]
    fn file_work_accepts_only_its_admitted_event_stream_and_success() {
        use crate::worker::Event;
        use seeddesk_app_ui::inventory::WorkState;
        let (scratch, mut app) = window("owned-work-events");
        app.take_requests();
        app.ask(Request::Rename {
            path: scratch.path.join("notes.txt"),
            name: "renamed.txt".into(),
        });
        let first = app.pending_file_identity().unwrap();
        app.busy = Some("Owned work".into());
        app.undo_available = false;
        assert!(app.file_operation_event(first, Event::History(true)));
        assert!(app.undo_available);
        assert!(app.file_operation_event(first, Event::Progress { percent: 42 }));
        assert_eq!(app.busy_progress, Some(42));
        assert!(app.file_operation_event(first, Event::Done(Outcome::default())));
        assert_eq!(
            app.foreground_work_state(),
            Some((first, WorkState::Succeeded))
        );

        app.ask(Request::Rename {
            path: scratch.path.join("renamed.txt"),
            name: "again.txt".into(),
        });
        let second = app.pending_file_identity().unwrap();
        assert_ne!(first, second);
        app.busy = Some("Second work".into());
        let original = (app.busy.clone(), app.busy_progress, app.undo_available);
        for event in [
            Event::History(false),
            Event::Progress { percent: 99 },
            Event::TransferProgress(crate::worker::Transfer {
                phase: crate::worker::TransferPhase::Copying,
                bytes: 999,
                verified: 0,
                bytes_total: Some(1000),
                name: None,
            }),
            Event::ArchivePasswordNeeded {
                archive: scratch.path.join("archive.zip"),
                into: scratch.path.clone(),
                wrong: false,
            },
            Event::Done(Outcome::default()),
        ] {
            assert!(!app.file_operation_event(first, event));
            assert_eq!(
                (app.busy.clone(), app.busy_progress, app.undo_available),
                original
            );
            assert_eq!(app.pending_file_identity(), Some(second));
            assert!(app.dialog.is_none());
        }
        app.finished(Outcome::default());
        assert_eq!(app.pending_file_identity(), Some(second));
        assert_eq!(app.busy.as_deref(), Some("Second work"));
        assert!(app.file_operation_event(second, Event::Done(outcome("A real refusal", true))));
        assert_eq!(
            app.foreground_work_state(),
            Some((second, WorkState::Failed))
        );
        assert!(!app.file_operation_event(second, Event::Done(Outcome::default())));
        assert_eq!(
            app.foreground_work_state(),
            Some((second, WorkState::Failed))
        );
    }

    #[test]
    fn actual_worker_mutation_keeps_its_owner_until_app_accepts_every_event() {
        use crate::worker::{self, Event};
        use seeddesk_app_ui::inventory::WorkState;
        let (scratch, mut app) = window("owned-worker-file");
        app.take_requests();
        app.ask(Request::Rename {
            path: scratch.path.join("notes.txt"),
            name: "renamed.txt".into(),
        });
        let identity = app.pending_file_identity().unwrap();
        let events = run_worker_requests(app.take_requests());
        assert!(scratch.path.join("renamed.txt").is_file());
        assert!(!scratch.path.join("notes.txt").exists());
        assert_eq!(
            app.foreground_work_state(),
            Some((identity, WorkState::Pending)),
            "the filesystem effect alone did not consume a UI result"
        );
        assert!(events
            .iter()
            .any(|event| matches!(event, Event::FileOperation { event, .. }
            if matches!(event.as_ref(), worker::Event::History(true)))));
        assert!(events
            .iter()
            .any(|event| matches!(event, Event::FileOperation { event, .. }
            if matches!(event.as_ref(), worker::Event::Done(_)))));
        for event in events {
            let Event::FileOperation {
                identity: reported,
                event,
            } = event
            else {
                panic!("a mutation emitted an unowned result");
            };
            assert_eq!(reported, identity);
            assert!(app.file_operation_event(reported, *event));
        }
        assert_eq!(
            app.foreground_work_state(),
            Some((identity, WorkState::Succeeded))
        );
        assert!(app.undo_available);
    }

    #[test]
    fn file_work_identity_is_unique_across_app_replacement_and_admission_is_finite() {
        let (scratch, mut first) = window("owned-first-app");
        let (_, mut second) = window("owned-next-app");
        let request = Request::Rename {
            path: scratch.path.join("notes.txt"),
            name: "renamed.txt".into(),
        };
        first.ask(request.clone());
        second.ask(request.clone());
        assert_ne!(
            first.pending_file_identity(),
            second.pending_file_identity()
        );
        let nested = Request::FileOperation(super::FileOperation::new(request));
        for invalid in [Request::CancelMainListing, Request::ClearHistory, nested] {
            assert!(!super::FileOperation::accepts(&invalid));
            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::FileOperation::new(invalid)
            }))
            .is_err());
        }
    }

    #[test]
    fn a_refused_worker_send_retires_only_its_actual_request_as_failed() {
        use seeddesk_app_ui::inventory::WorkState;
        let (scratch, mut app) = window("owned-refused-send");
        app.take_requests();
        app.ask(Request::Rename {
            path: scratch.path.join("notes.txt"),
            name: "renamed.txt".into(),
        });
        let identity = app.pending_file_identity().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        drop(receiver);
        let request = app.take_requests().pop().unwrap();
        let refusal = sender.send(request).unwrap_err();
        assert!(!app.file_operation_send_failed(&Request::CancelMainListing));
        assert_eq!(app.pending_file_identity(), Some(identity));
        assert!(app.file_operation_send_failed(&refusal.0));
        assert_eq!(
            app.foreground_work_state(),
            Some((identity, WorkState::Failed))
        );
        assert!(!app.file_operation_send_failed(&refusal.0));
        assert!(app.take_requests().is_empty());
        assert!(scratch.path.join("notes.txt").is_file());
        assert!(!scratch.path.join("renamed.txt").exists());
    }

    #[test]
    fn dialog_clones_keep_one_lifetime_but_reopened_same_title_gets_another() {
        let first = super::Dialog::new(super::DialogKind::Notice, "Same title", "One");
        let next = super::Dialog::new(super::DialogKind::Notice, "Same title", "One");
        assert_eq!(first.identity, first.clone().identity);
        assert_ne!(first.identity, next.identity);
    }

    #[test]
    fn a_menu_opens_over_the_unused_part_of_the_list() {
        let (_scratch, mut app) = window("directory-menu");
        app.select(0);
        open_context_menu(&mut app);
        assert_eq!(app.selection_count(), 0, "the background is selected");
        let layout = layout::compute(&app);
        let menu = layout.context_menu.expect("a directory menu");
        assert_eq!(
            menu.choices()
                .iter()
                .map(|(_, _, label)| *label)
                .collect::<Vec<_>>(),
            vec!["New Directory", "New File", "Paste", "Open Terminal Here"]
        );
        assert!(menu.placed.panel.x >= layout.window.x);
        assert!(menu.placed.panel.y >= layout.window.y);
        assert!(menu.placed.panel.right() <= layout.window.right());
        assert!(menu.placed.panel.bottom() <= layout.window.bottom());
    }

    #[test]
    fn the_context_menu_reaches_creation_and_seedterm() {
        let (_scratch, mut creating) = window("directory-menu-create");
        open_context_menu(&mut creating);
        creating.press_menu_row(ContextMenuAction::NewFile);
        assert_eq!(
            creating.dialog.as_ref().map(|dialog| &dialog.kind),
            Some(&DialogKind::NewFile)
        );
        assert!(creating.context_menu.is_none());

        let (scratch, mut terminal) = window("directory-menu-terminal");
        open_context_menu(&mut terminal);
        let terminal_index = terminal
            .menu_rows()
            .iter()
            .position(|action| *action == ContextMenuAction::OpenTerminal)
            .expect("the directory menu offers SeedTerm");
        for _ in 0..=terminal_index {
            assert!(terminal.press_key(Key::Down));
        }
        assert!(terminal.press_key(Key::Enter));
        assert_eq!(
            terminal.take_requests(),
            vec![Request::OpenSeedTerm {
                directory: scratch.path.clone(),
            }],
            "the menu asks for SeedTerm by name, whichever terminal the person chose elsewhere"
        );
        assert_eq!(terminal.busy.as_deref(), Some("Opening SeedTerm here…"));
        terminal.terminal_opened(Ok("SeedTerm".to_owned()));
        assert_eq!(terminal.notice.text(), "Opened SeedTerm here.");
        assert_eq!(terminal.notice.tone(), Some(Tone::Success));
    }

    fn three_programs() -> crate::open_with::Programs {
        use crate::open_with::ProgramKind;
        crate::open_with::Programs {
            mime_type: "text/plain".to_owned(),
            programs: vec![
                open_with_program(ProgramKind::Entry, "editor.desktop", "Editor", true, true),
                open_with_program(ProgramKind::App, "notepad", "Notepad", true, false),
                open_with_program(ProgramKind::Entry, "clock.desktop", "Clock", false, false),
            ],
            omitted: 0,
        }
    }

    #[track_caller]
    fn take_open_with_query(app: &mut App) -> (u64, PathBuf) {
        let requests = app.take_requests();
        let [Request::OpenWithProgramsOwned { request, path }] = requests.as_slice() else {
            panic!("one owned Open With query, got {requests:?}");
        };
        (*request, path.clone())
    }

    #[track_caller]
    fn begin_open_with_dialog(app: &mut App) -> (u64, PathBuf) {
        app.open_entry_menu("notes.txt");
        app.press_menu_row(ContextMenuAction::OpenWith);
        let path = match app.dialog.as_ref().map(|dialog| &dialog.kind) {
            Some(DialogKind::OpenWith { path }) => path.clone(),
            other => panic!("Open with… must open its dialog, got {other:?}"),
        };
        let (request, asked) = take_open_with_query(app);
        assert_eq!(asked, path);
        (request, path)
    }

    fn answer_open_with(
        app: &mut App,
        request: u64,
        path: &Path,
        result: Result<crate::open_with::Programs, String>,
    ) -> bool {
        app.worker_event(crate::worker::Event::OpenWithProgramsOwned {
            request,
            path: path.to_path_buf(),
            result,
        })
    }

    #[track_caller]
    fn open_with_dialog(app: &mut App) -> PathBuf {
        let (request, path) = begin_open_with_dialog(app);
        assert!(answer_open_with(app, request, &path, Ok(three_programs())));
        path
    }

    #[test]
    fn a_secondary_press_on_a_row_opens_a_menu_about_that_entry() {
        let (_scratch, mut app) = window("entry-menu");
        let index = app.open_entry_menu("notes.txt");
        assert!(app.is_selected(index), "the pressed row is the choice");
        assert_eq!(app.selection_count(), 1);
        let layout = layout::compute(&app);
        let menu = layout.context_menu.expect("an entry menu");
        assert_eq!(
            menu.choices()
                .iter()
                .map(|(_, _, label)| *label)
                .collect::<Vec<_>>(),
            vec![
                "Open",
                "Open with…",
                "Cut",
                "Copy",
                "Rename",
                "Copy path",
                "Compress",
                "Move to Trash (Delete)",
                "Delete Permanently…",
                "Properties"
            ]
        );
        assert!(menu.placed.panel.right() <= layout.window.right());
        assert!(menu.placed.panel.bottom() <= layout.window.bottom());
        let (rules, choices) = (menu.rules(), menu.choices());
        let rule = rules.first().expect("a rule between the groups");
        assert!(
            rule.y > choices[1].0.bottom() && rule.y < choices[2].0.y,
            "the rule parts opening from changing"
        );
        let last = rules[rules.len() - 2];
        let trash = choices
            .iter()
            .find(|(_, action, _)| *action == ContextMenuAction::Trash)
            .unwrap()
            .0;
        let permanent_delete = choices
            .iter()
            .find(|(_, action, _)| *action == ContextMenuAction::PermanentDelete)
            .unwrap()
            .0;
        assert!(
            last.y > trash.bottom() && last.y < permanent_delete.y,
            "a rule parts moving to Trash from erasing outright"
        );

        let other = app.row_index_of("Bilder");
        app.context_menu = None;
        app.toggle_selection(other);
        assert_eq!(app.selection_count(), 2);
        app.open_entry_menu("notes.txt");
        assert_eq!(app.selection_count(), 2);
    }

    #[test]
    fn the_actions_menu_keeps_the_choice_and_offers_what_can_be_done_to_it() {
        let (_scratch, mut app) = window("actions-menu");
        app.resized(1000, 900);
        app.select(0);
        app.activate(Target::Actions, false);
        assert_eq!(
            app.context_menu.map(|menu| menu.about),
            Some(MenuAbout::Selection)
        );
        assert_eq!(
            app.selection_count(),
            1,
            "Actions keeps the current selection"
        );
        let layout = layout::compute(&app);
        let menu = layout.context_menu.expect("the Actions menu");
        assert_eq!(
            menu.choices()
                .iter()
                .map(|(_, _, label)| *label)
                .collect::<Vec<_>>(),
            vec![
                "Open in New Tab",
                "Open with…",
                "New Directory",
                "New File",
                "Cut",
                "Copy",
                "Paste",
                "Rename",
                "Copy path",
                "Compress",
                "Move to Trash (Delete)",
                "Delete Permanently…",
                "Undo (Ctrl+Z)",
                "Open Terminal Here",
                "Directories first",
                "Properties"
            ]
        );
        assert!(menu.placed.panel.right() <= layout.window.right());
        assert!(menu.placed.panel.bottom() <= layout.window.bottom());
        let choices = menu.choices();
        for rule in menu.rules() {
            assert!(rule.y > choices[0].0.bottom());
            assert!(rule.y < choices[choices.len() - 1].0.y);
        }
        assert!(app.window_command(110).0);
        assert!(app.context_menu.is_none(), "Actions closes the open menu");
        assert!(layout::compute(&app).context_menu.is_none());
        assert_eq!(app.selection_count(), 1, "closing keeps the selection");
        assert!(app.window_command(110).0);
        assert_eq!(
            app.context_menu.map(|menu| menu.about),
            Some(MenuAbout::Selection),
            "Actions opens the menu again"
        );
        assert_eq!(app.selection_count(), 1, "reopening keeps the selection");
    }

    #[test]
    fn the_trash_view_offers_recovery_rather_than_creation() {
        let f = crate::trash::tests::Fixture::new("trash-menus");
        let source = f.root.join("a file");
        seeddesk_atomic_file::write(&source, b"kept").unwrap();
        let item = f.put(&source).unwrap();
        let (_scratch, mut app) = window("trash-menus-window");
        app.go(Path::new(crate::trash::VIEW));
        app.finish_fixture_listing();
        assert!(app.work_requests().contains(&Request::TrashList {
            request: app.pending_listing_request.unwrap(),
        }));
        app.apply_trash_listing(crate::trash::Listing {
            items: vec![item],
            failures: vec![],
            ..crate::trash::Listing::default()
        });
        assert_eq!(app.row_count(), 1);

        let labels = |app: &App| {
            layout::compute(app)
                .context_menu
                .expect("a menu")
                .choices()
                .iter()
                .map(|(_, _, label)| (*label).to_owned())
                .collect::<Vec<_>>()
        };

        app.open_entry_menu("a file");
        assert_eq!(
            labels(&app),
            vec![
                "Restore to Original Location",
                "Restore to Directory…",
                "Delete Permanently…"
            ]
        );
        app.context_menu = None;

        open_context_menu(&mut app);
        assert_eq!(labels(&app), vec!["Empty Trash…", "Undo (Ctrl+Z)"]);
        assert_eq!(
            layout::compute(&app)
                .context_menu
                .expect("a menu")
                .rules()
                .len(),
            1,
            "no rule stands above the first row"
        );
        app.context_menu = None;

        app.activate(Target::Actions, false);
        assert_eq!(
            labels(&app),
            vec![
                "Restore to Original Location",
                "Restore to Directory…",
                "Delete Permanently…",
                "Empty Trash…",
                "Undo (Ctrl+Z)",
                "Directories first"
            ]
        );
        app.context_menu = None;

        app.begin_new_folder();
        assert!(app.dialog.is_none());
        app.begin_new_file();
        assert!(app.dialog.is_none());
    }

    #[test]
    fn the_entry_menu_reaches_open_rename_trash_and_permanent_delete() {
        let (scratch, mut opening) = window("entry-menu-open");
        opening.open_entry_menu("notes.txt");
        opening.press_menu_row(ContextMenuAction::Open);
        assert_eq!(
            opening.take_requests(),
            vec![Request::Open {
                path: scratch.path.join("notes.txt"),
                activation_token: None,
                checks: crate::open_file::Checks::default(),
            }]
        );
        assert!(opening.context_menu.is_none());

        let (scratch, mut renaming) = window("entry-menu-rename");
        renaming.open_entry_menu("notes.txt");
        renaming.press_menu_row(ContextMenuAction::Rename);
        assert_eq!(
            renaming.dialog.as_ref().map(|dialog| &dialog.kind),
            Some(&DialogKind::Rename {
                path: scratch.path.join("notes.txt"),
            })
        );

        let (scratch, mut deleting) = window("entry-menu-delete");
        deleting.open_entry_menu("notes.txt");
        let trash_index = deleting
            .menu_rows()
            .iter()
            .position(|action| *action == ContextMenuAction::Trash)
            .expect("the entry menu offers Trash");
        for _ in 0..=trash_index {
            assert!(deleting.press_key(Key::Down));
        }
        assert!(deleting.press_key(Key::Enter));
        assert_eq!(
            deleting.dialog.as_ref().map(|dialog| &dialog.kind),
            Some(&DialogKind::ConfirmDelete {
                paths: vec![scratch.path.join("notes.txt")],
            })
        );

        let (_scratch, mut erasing) = window("entry-menu-permanent");
        erasing.open_entry_menu("notes.txt");
        erasing.press_menu_row(ContextMenuAction::PermanentDelete);
        erasing.finish_fixture_deletion_preparation();
        assert_eq!(
            erasing.dialog.as_ref().map(|dialog| &dialog.kind),
            Some(&DialogKind::ConfirmPermanent {
                paths: Vec::new(),
                items: Vec::new(),
            })
        );
        assert!(
            erasing.dialog.as_ref().is_some_and(|dialog| dialog.danger),
            "erasing outright is asked for as the destructive thing it is"
        );
    }

    #[test]
    fn copy_path_offers_the_absolute_path_of_a_file_a_folder_or_every_chosen_entry() {
        for name in ["notes.txt", "Bilder"] {
            let (scratch, mut app) = window("entry-menu-copy-path");
            app.open_entry_menu(name);
            app.press_menu_row(ContextMenuAction::CopyPath);
            assert!(app.context_menu.is_none());
            let expected = scratch.path.join(name);
            assert!(expected.is_absolute());
            assert_eq!(
                app.take_copied_paths(),
                Some(WindowClipboard::Offer(
                    expected.to_str().unwrap().to_owned()
                ))
            );
            assert_eq!(app.take_copied_paths(), None);
            assert!(app.take_requests().is_empty(), "copying asks nothing more");
        }

        let (scratch, mut app) = window("entry-menu-copy-paths");
        let folder = app.row_index_of("Bilder");
        let file = app.row_index_of("notes.txt");
        app.select(folder);
        app.toggle_selection(file);
        app.open_entry_menu("notes.txt");
        assert_eq!(app.selection_count(), 2);
        app.press_menu_row(ContextMenuAction::CopyPath);
        let mut chosen = ["Bilder", "notes.txt"];
        chosen.sort_by_key(|name| app.row_index_of(name));
        let lines: Vec<_> = chosen
            .iter()
            .map(|name| scratch.path.join(name).to_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            app.take_copied_paths(),
            Some(WindowClipboard::Offer(lines.join("\n")))
        );
    }

    #[test]
    fn open_with_lists_a_name_beginning_with_the_search_first_and_a_detail_last() {
        let program = |name: &str, detail: &str| crate::open_with::Program {
            detail: detail.to_owned(),
            ..open_with_program(
                crate::open_with::ProgramKind::Entry,
                "program.desktop",
                name,
                true,
                false,
            )
        };
        let mut chooser = super::ProgramChooser::loading();
        chooser.offer(
            crate::open_with::Programs {
                mime_type: "text/plain".to_owned(),
                programs: vec![
                    program("Notepad", "A text editor"),
                    program("Text Editor", "Edits text"),
                    program("Clock", "Tells the time"),
                    program("Éditeur", "Edits"),
                ],
                omitted: 0,
            },
            "",
        );
        assert_eq!(
            chooser.shown,
            vec![0, 1, 2, 3],
            "nothing typed keeps the desktop's order"
        );
        chooser.refilter("EDIT");
        assert_eq!(chooser.shown, vec![3, 1, 0]);
        chooser.refilter("text edit");
        assert_eq!(chooser.shown, vec![1, 0]);
        assert_eq!(chooser.selected, 0);
    }

    #[test]
    fn open_with_asks_the_desktop_and_lists_what_it_answers() {
        let (_scratch, mut app) = window("open-with");
        let path = open_with_dialog(&mut app);
        let chooser = app
            .dialog
            .as_ref()
            .and_then(|dialog| dialog.chooser.as_ref())
            .expect("a program list");
        assert!(!chooser.loading);
        assert_eq!(chooser.mime_type, "text/plain");
        assert_eq!(chooser.shown, vec![0, 1, 2]);
        assert_eq!(chooser.selected, 0);
        assert!(!chooser.always, "the box starts off");
        let layout = layout::compute(&app);
        let dialog = layout.dialog.as_ref().expect("a dialog");
        assert_eq!(dialog.rows.len(), 3);
        assert!(!dialog.list.is_empty());
        assert!(!dialog.checkbox.is_empty());
        assert!(dialog.checkbox.y > dialog.list.bottom());
        assert!(dialog.frame.buttons[0].y > dialog.checkbox.bottom());

        assert!(app.press_char(plain(), "c"));
        assert!(app.press_char(plain(), "l"));
        let chooser = app.dialog.as_ref().unwrap().chooser.as_ref().unwrap();
        assert_eq!(chooser.shown, vec![2]);
        assert_eq!(chooser.selected, 0);
        assert!(app.press_key(Key::Backspace));
        assert!(app.press_key(Key::Backspace));
        let chooser = app.dialog.as_ref().unwrap().chooser.as_ref().unwrap();
        assert_eq!(chooser.shown, vec![0, 1, 2]);

        assert!(app.press_key(Key::Down));
        assert!(app.press_key(Key::Down));
        assert!(app.press_key(Key::Up));
        assert_eq!(
            app.dialog
                .as_ref()
                .unwrap()
                .chooser
                .as_ref()
                .unwrap()
                .selected,
            1
        );

        assert!(app.press_key(Key::Enter));
        assert!(app.dialog.is_none());
        assert_eq!(app.busy.as_deref(), Some("Opening notes.txt with Notepad…"));
        assert_eq!(
            app.take_requests(),
            vec![Request::OpenWith {
                path: path.clone(),
                mime_type: "text/plain".to_owned(),
                program: three_programs().programs[1].clone(),
                always: false,
            }]
        );
        app.opened_with(
            &path,
            Ok(crate::open_with::Opened {
                application: "Notepad".to_owned(),
                took_file: true,
                remembered: None,
            }),
        );
        assert!(app.busy.is_none());
        assert_eq!(app.notice.text(), "Opened notes.txt with Notepad.");
        assert_eq!(app.notice.tone(), Some(Tone::Success));

        app.opened_with(&path, Err("No display is available.".to_owned()));
        assert_eq!(app.notice.text(), "No display is available.");
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));
    }

    #[test]
    fn open_with_shared_text_input_refilters_after_typing_edits_and_paste() {
        use crate::field_input::{Clipboard, Host as _, Input};

        let (_scratch, mut app) = window("open-with-field-input");
        let path = open_with_dialog(&mut app);
        app.window_key(Key::Down, plain(), None);
        app.window_key(Key::Down, plain(), None);
        let mut input = Input::new(Clipboard::in_process());
        input.clipboard.serial(1);
        input.focus(&mut app, true);
        let now = std::time::Instant::now();
        let assert_shown = |app: &App, query: &str, shown: &[usize]| {
            let chooser = app.dialog.as_ref().unwrap().chooser.as_ref().unwrap();
            assert_eq!(app.text_field().unwrap().field.text(), query);
            assert_eq!(chooser.query, query);
            assert_eq!(chooser.shown, shown);
            assert_eq!(chooser.selected, 0);
            assert_eq!(layout::compute(app).dialog.unwrap().rows.len(), shown.len());
        };

        for letter in "NOTEPAD".chars() {
            assert!(input.key(&mut app, letter as u32, Some(&letter.to_string()), plain()));
        }
        assert_shown(&app, "NOTEPAD", &[1]);

        assert!(input.key(&mut app, u32::from(b'a'), None, control()));
        assert!(input.clipboard.copy("no matching program".into()));
        assert!(input.key(&mut app, u32::from(b'v'), None, control()));
        input.poll(&mut app, now);
        assert_shown(&app, "no matching program", &[]);
        assert!(app
            .dialog
            .as_ref()
            .unwrap()
            .chooser
            .as_ref()
            .unwrap()
            .chosen()
            .is_none());
        assert!(input.key(&mut app, u32::from(b'z'), None, control()));
        assert_shown(&app, "NOTEPAD", &[1]);
        assert!(input.key(&mut app, u32::from(b'a'), None, control()));
        assert!(input.key(&mut app, 0xff08, None, plain()));
        assert_shown(&app, "", &[0, 1, 2]);

        assert!(input.clipboard.copy("Clock".into()));
        assert!(input.key(&mut app, u32::from(b'v'), None, control()));
        input.poll(&mut app, now);
        assert_shown(&app, "Clock", &[2]);
        assert!(app.window_key(Key::Enter, plain(), None).0);
        assert!(matches!(
            app.take_requests().as_slice(),
            [Request::OpenWith { path: opened, program, .. }]
                if *opened == path && program.name == "Clock"
        ));
    }

    #[test]
    fn open_with_window_paste_refilters_when_the_reply_arrives() {
        let (_scratch, mut app) = window("open-with-window-paste");
        open_with_dialog(&mut app);
        assert_eq!(
            app.window_key(Key::Character, control(), Some("v")),
            (true, Some(WindowClipboard::Wanted))
        );
        assert!(app.paste_from_window("Notepad"));
        let chooser = app.dialog.as_ref().unwrap().chooser.as_ref().unwrap();
        assert_eq!(chooser.query, "Notepad");
        assert_eq!(chooser.shown, vec![1]);
        assert_eq!(chooser.chosen().unwrap().name, "Notepad");
    }

    #[test]
    fn a_double_click_on_a_row_opens_with_it() {
        let (_scratch, mut app) = window("open-with-double");
        let path = open_with_dialog(&mut app);
        app.activate(Target::DialogRow(2), false);
        assert_eq!(
            app.dialog
                .as_ref()
                .unwrap()
                .chooser
                .as_ref()
                .unwrap()
                .selected,
            2
        );
        assert!(app.dialog.is_some(), "one click only chooses");
        app.activate(Target::DialogRow(2), true);
        assert!(app.dialog.is_none());
        let requests = app.take_requests();
        assert!(matches!(
            requests.as_slice(),
            [Request::OpenWith { program, .. }] if program.name == "Clock"
        ));
        app.opened_with(
            &path,
            Ok(crate::open_with::Opened {
                application: "Clock".to_owned(),
                took_file: false,
                remembered: None,
            }),
        );
        assert!(
            app.notice.text().starts_with("Started Clock."),
            "{}",
            app.notice.text()
        );
        assert!(app.notice.text().contains("cannot be handed a file"));
    }

    #[test]
    fn the_always_box_is_only_for_a_program_that_takes_the_file() {
        let (_scratch, mut app) = window("open-with-always");
        let path = open_with_dialog(&mut app);
        app.activate(Target::DialogCheckbox, false);
        assert!(app.chooser_remembers());
        assert!(app.press_key(Key::Enter));
        let requests = app.take_requests();
        assert!(matches!(
            requests.as_slice(),
            [Request::OpenWith { always: true, program, .. }] if program.name == "Editor"
        ));
        app.opened_with(
            &path,
            Ok(crate::open_with::Opened {
                application: "Editor".to_owned(),
                took_file: true,
                remembered: Some(Ok(())),
            }),
        );
        assert_eq!(
            app.notice.text(),
            "Opened notes.txt with Editor.\nFiles of this kind will open with this application from now on."
        );
        app.opened_with(
            &path,
            Ok(crate::open_with::Opened {
                application: "Editor".to_owned(),
                took_file: true,
                remembered: Some(Err("Your choice could not be saved: no home.".to_owned())),
            }),
        );
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));
        assert!(app.notice.text().contains("could not be saved"));

        let (_scratch, mut app) = window("open-with-always-clock");
        open_with_dialog(&mut app);
        app.activate(Target::DialogRow(2), false);
        app.activate(Target::DialogCheckbox, false);
        assert!(!app.chooser_remembers());
        assert!(
            !app.dialog
                .as_ref()
                .unwrap()
                .chooser
                .as_ref()
                .unwrap()
                .always
        );
        assert!(app.press_key(Key::Enter));
        let requests = app.take_requests();
        assert!(matches!(
            requests.as_slice(),
            [Request::OpenWith { always: false, .. }]
        ));
    }

    #[test]
    fn a_closed_open_with_dialog_ignores_a_late_answer() {
        let (_scratch, mut app) = window("open-with-late");
        let (request, path) = begin_open_with_dialog(&mut app);
        assert!(app.press_key(Key::Enter));
        assert!(app.dialog.is_some());
        assert!(app
            .dialog
            .as_ref()
            .unwrap()
            .complaint
            .as_deref()
            .is_some_and(|complaint| complaint.contains("Still asking")));
        assert!(app.press_key(Key::Escape));
        assert!(app.dialog.is_none());
        assert!(!answer_open_with(
            &mut app,
            request,
            &path,
            Ok(three_programs())
        ));
        assert!(app.dialog.is_none());
        assert!(app.take_requests().is_empty());

        let (request, path) = begin_open_with_dialog(&mut app);
        assert!(answer_open_with(
            &mut app,
            request,
            &path,
            Err("The desktop could not be reached.".to_owned())
        ));
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(
            dialog.complaint.as_deref(),
            Some("The desktop could not be reached.")
        );
        assert!(!dialog.chooser.as_ref().unwrap().loading);
        assert!(!answer_open_with(
            &mut app,
            request,
            &path,
            Ok(three_programs())
        ));
        assert!(app
            .dialog
            .as_ref()
            .unwrap()
            .chooser
            .as_ref()
            .unwrap()
            .shown
            .is_empty());
    }

    #[test]
    fn reopening_the_same_open_with_path_rejects_old_success_and_failure_replies() {
        for old_failure in [false, true] {
            let (_scratch, mut app) = window("open-with-reopened-query");
            let (old_request, path) = begin_open_with_dialog(&mut app);
            let old_dialog = app.dialog.as_ref().unwrap().identity();
            assert!(app.press_key(Key::Escape));
            let (current, reopened) = begin_open_with_dialog(&mut app);
            assert_eq!(reopened, path);
            assert_ne!(current, old_request);
            assert_ne!(app.dialog.as_ref().unwrap().identity(), old_dialog);
            let pending = app.dialog.clone();
            let old_result = if old_failure {
                Err("old failure".into())
            } else {
                Ok(three_programs())
            };
            assert!(!answer_open_with(&mut app, old_request, &path, old_result));
            assert_eq!(
                app.dialog, pending,
                "a held reply cannot fill the reopened dialog"
            );
            assert!(!answer_open_with(
                &mut app,
                current,
                &path.with_extension("other"),
                Err("wrong path".into())
            ));
            assert_eq!(
                app.dialog, pending,
                "a wrong path cannot spend the correct query"
            );

            assert!(answer_open_with(
                &mut app,
                current,
                &path,
                Ok(three_programs())
            ));
            let accepted = app.dialog.clone();
            for request in [old_request, current] {
                assert!(!answer_open_with(
                    &mut app,
                    request,
                    &path,
                    Err("late failure".into())
                ));
                assert_eq!(
                    app.dialog, accepted,
                    "completion consumes its authority once"
                );
            }
        }
    }

    #[test]
    fn a_failed_open_with_question_can_be_asked_again_for_the_same_file() {
        let (_scratch, mut app) = window("open-with-retry");
        let (request, path) = begin_open_with_dialog(&mut app);
        assert!(
            app.dialog.as_ref().unwrap().alternative.is_empty(),
            "no Retry while asking"
        );
        app.type_text("c");
        app.take_requests();

        let now = std::time::Instant::now();
        app.set_control_clock_for_test(now);
        assert!(answer_open_with(
            &mut app,
            request,
            &path,
            Err("The desktop took too long to answer.".to_owned()),
        ));
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.alternative, "Retry");
        assert_eq!(
            dialog.complaint.as_deref(),
            Some("The desktop took too long to answer.")
        );
        let chooser = dialog.chooser.as_ref().unwrap();
        assert!(chooser.failed && !chooser.loading);
        let retry = dialog.alternative_index().unwrap();
        assert!(!app.dialog_control_enabled(Target::DialogButton(retry)));
        app.activate(Target::DialogButton(retry), false);
        assert!(
            app.take_requests().is_empty(),
            "a guarded Retry asks nothing"
        );

        assert!(app.press_key(Key::Enter));
        assert!(app.take_requests().is_empty());
        assert_eq!(
            app.dialog.as_ref().unwrap().complaint.as_deref(),
            Some("The desktop took too long to answer.")
        );

        assert!(app.expire_status_controls(now + seeddesk_ui::appearance::TARGET_SETTLE));
        let retry = app.dialog.as_ref().unwrap().alternative_index().unwrap();
        app.activate(Target::DialogButton(retry), false);
        let (retry_request, retry_path) = take_open_with_query(&mut app);
        assert_ne!(retry_request, request, "Retry acquires new authority");
        assert_eq!(retry_path, path, "Retry asks again about the same file");
        let dialog = app.dialog.as_ref().unwrap();
        assert!(
            dialog.alternative.is_empty(),
            "Retry goes while asking again"
        );
        assert!(dialog.complaint.is_none());
        assert_eq!(
            dialog.field.as_ref().unwrap().text(),
            "c",
            "the filter stays"
        );
        let chooser = dialog.chooser.as_ref().unwrap();
        assert!(chooser.loading && !chooser.failed);
        assert!(chooser.programs.is_empty() && chooser.chosen().is_none());

        app.activate(Target::DialogRow(0), false);
        assert!(app.press_key(Key::Enter));
        assert!(app.take_requests().is_empty());

        let pending = app.dialog.clone();
        for result in [Ok(three_programs()), Err("old failure".into())] {
            assert!(!answer_open_with(&mut app, request, &path, result));
            assert_eq!(
                app.dialog, pending,
                "a duplicate old response cannot end Retry"
            );
        }

        assert!(answer_open_with(
            &mut app,
            retry_request,
            &path,
            Ok(three_programs())
        ));
        let chooser = app.dialog.as_ref().unwrap().chooser.as_ref().unwrap();
        assert!(!chooser.loading && !chooser.failed);
        assert_eq!(chooser.query, "c");
        assert_eq!(
            chooser.chosen().map(|program| program.name.as_str()),
            Some("Clock")
        );
    }

    #[test]
    fn the_wheel_scrolls_the_program_list_while_the_dialog_stands() {
        let (_scratch, mut app) = window("open-with-wheel");
        let (request, path) = begin_open_with_dialog(&mut app);
        let many = crate::open_with::Programs {
            mime_type: "text/plain".to_owned(),
            programs: (0..40)
                .map(|index| {
                    open_with_program(
                        crate::open_with::ProgramKind::Entry,
                        &format!("program-{index}.desktop"),
                        &format!("Program {index:02}"),
                        true,
                        false,
                    )
                })
                .collect(),
            omitted: 0,
        };
        assert!(answer_open_with(&mut app, request, &path, Ok(many)));
        let before = app.scroll.offset();
        app.scroll_by(5);
        assert_eq!(
            app.scroll.offset(),
            before,
            "the file list behind the dialog stays put"
        );
        let chooser = app.dialog.as_ref().unwrap().chooser.as_ref().unwrap();
        assert_eq!(chooser.scroll.offset(), 5);
        let viewport = layout::compute(&app)
            .dialog
            .map(|dialog| dialog.rows.len())
            .unwrap();
        assert!(viewport >= 3);
        app.scroll_by(100);
        let chooser = app.dialog.as_ref().unwrap().chooser.as_ref().unwrap();
        assert_eq!(chooser.scroll.offset(), 40 - viewport);
        for _ in 0..39 {
            app.press_key(Key::Down);
            app.finish_fixture_listing();
        }
        let chooser = app.dialog.as_ref().unwrap().chooser.as_ref().unwrap();
        assert_eq!(chooser.selected, 39);
        assert!(chooser.scroll.offset() + viewport > 39);
    }

    #[test]
    fn a_press_away_from_the_context_menu_only_dismisses_it() {
        let (_scratch, mut app) = window("directory-menu-dismiss");
        open_context_menu(&mut app);
        let new_file = layout::compute(&app).toolbar.rect(Target::NewFile);
        app.pointer_moved(
            f64::from(new_file.x + new_file.width / 2),
            f64::from(new_file.centre_y()),
        );
        assert!(app.press());
        app.release(100);
        app.finish_fixture_listing();
        assert!(app.context_menu.is_none());
        assert!(
            app.dialog.is_none(),
            "the covered toolbar press did not leak through"
        );
    }

    #[test]
    fn file_explorers_own_window_can_do_everything() {
        let (_scratch, mut app) = window("capability-everything");
        let layout = crate::layout::compute(&app);
        assert!(!layout.toolbar.rect(Target::NewFolder).is_empty());
        assert!(!layout.toolbar.rect(Target::NewFile).is_empty());
        assert!(!layout.toolbar.rect(Target::Archive).is_empty());
        app.press_char(control(), "n");
        app.finish_fixture_listing();
        assert!(app.dialog.is_some(), "a new-folder dialog was refused");
    }

    fn serve_disks(app: &mut App, mount: &Path) {
        use crate::removable_devices_protocol::VolumeState;
        app.removable_read(Ok(crate::test_support::device_service_reply(&[
            ("Test Disk (sda1)", VolumeState::Locked, None),
            ("Archiv", VolumeState::UnlockedMounted, Some(mount)),
        ])));
    }

    fn served_volume(index: usize) -> crate::removable_devices_protocol::Attachment {
        crate::removable_devices_protocol::Attachment::new(
            "5eedde5c5eedde5c5eedde5c5eedde5c",
            format!("drives/fixture-{index}/volume"),
            1,
        )
    }

    #[track_caller]
    fn device_work(app: &mut App) -> Vec<Request> {
        use crate::worker::Event;
        let mut requests = Vec::new();
        loop {
            let pending = app.take_requests();
            if pending.is_empty() {
                break;
            }
            for request in pending {
                match request {
                    Request::DeviceOperation(operation) => {
                        requests.push(Request::Device(operation.into_parts().1));
                    }
                    Request::ReleaseDeviceHistory { identity } => {
                        let events =
                            run_worker_requests([Request::ReleaseDeviceHistory { identity }]);
                        assert_eq!(events, [Event::DeviceHistoryReleased { identity }]);
                        assert!(app.device_history_released(identity));
                    }
                    request => requests.push(request),
                }
            }
        }
        requests
    }

    #[track_caller]
    fn answer_device(
        app: &mut App,
        reply: Result<crate::removable_devices_protocol::Reply, String>,
    ) -> bool {
        let Some(super::PendingWork::Device {
            operation,
            awaiting_history: false,
        }) = &app.pending_work
        else {
            panic!("a device answer requires the actually dispatched operation");
        };
        let identity = operation.identity;
        app.device_operation_event(identity, reply)
    }

    #[test]
    fn file_and_device_work_share_one_owner_and_watch_cannot_complete_it() {
        use crate::removable_devices_protocol as wire;
        use crate::worker::Event;
        use seeddesk_app_ui::inventory::WorkState;
        let (scratch, mut app) = window("shared-device-file-owner");
        app.deliver_removable(device_model());
        app.ask(Request::Rename {
            path: scratch.path.join("notes.txt"),
            name: "next".into(),
        });
        let first = app.pending_file_identity().unwrap();
        app.take_requests();
        let request = wire::Request::Unmount {
            volume: device_model().volumes[0].attachment.clone(),
        };
        app.ask(Request::Device(request.clone()));
        assert!(app.take_requests().is_empty());
        assert_eq!(app.pending_file_identity(), Some(first));
        assert!(app.file_operation_event(first, Event::Done(Outcome::default())));
        app.take_requests();
        app.ask(Request::Device(request));
        let second = app.foreground_work_state().unwrap().0;
        assert_ne!(first, second);
        app.busy = Some("Unmounting owned volume".into());
        app.busy_device = Some("Owned volume".into());
        let release = app.take_requests();
        assert_eq!(
            release,
            [Request::ReleaseDeviceHistory { identity: second }]
        );
        app.ask(Request::Rename {
            path: scratch.path.join("notes.txt"),
            name: "blocked".into(),
        });
        assert!(app.take_requests().is_empty());
        app.removable_read(Ok(wire::Reply {
            snapshot: device_model(),
            opened: Some(PathBuf::from("/tmp")),
            message: Some("Old success".into()),
            ..wire::Reply::default()
        }));
        app.finished(Outcome::default());
        assert!(!app.file_operation_event(first, Event::History(false)));
        assert!(
            !app.device_operation_event(second, device_reply(device_model())),
            "history is not released"
        );
        assert_eq!(
            app.foreground_work_state(),
            Some((second, WorkState::Pending))
        );
        assert_eq!(app.directory, scratch.path);
        assert_eq!(app.busy.as_deref(), Some("Unmounting owned volume"));
        assert!(app.device_history_released(second));
        assert!(!app.device_history_released(second));
        assert_eq!(app.take_requests().len(), 1);
        assert!(app.device_operation_event(second, device_reply(device_model())));
        assert_eq!(
            app.foreground_work_state(),
            Some((second, WorkState::Succeeded))
        );
        assert!(app.busy.is_none());
        assert!(!app.device_operation_event(second, Err("late refusal".into())));
        assert_eq!(
            app.foreground_work_state(),
            Some((second, WorkState::Succeeded))
        );
    }

    #[test]
    fn a_device_reply_cannot_restore_a_replaced_service_or_install_another_plan() {
        use crate::removable_devices_protocol as wire;
        use seeddesk_app_ui::inventory::WorkState;
        for replaced in [false, true] {
            let (_scratch, mut app) = window(if replaced {
                "device-old-service"
            } else {
                "device-wrong-plan"
            });
            app.deliver_removable(device_model());
            let drive = device_model().drives[0].attachment.clone();
            app.ask(Request::Device(wire::Request::PlanRemoval {
                drive: drive.clone(),
            }));
            let identity = app.foreground_work_state().unwrap().0;
            app.take_requests();
            if replaced {
                let mut current = device_model();
                current.service = "22222222222222222222222222222222".into();
                for drive in &mut current.drives {
                    drive.attachment.service.clone_from(&current.service);
                }
                for volume in &mut current.volumes {
                    volume.attachment.service.clone_from(&current.service);
                    volume.drive.service.clone_from(&current.service);
                }
                app.deliver_removable(current);
            }
            let plan_drive = if replaced {
                drive
            } else {
                device_model().drives[1].attachment.clone()
            };
            assert!(app.device_operation_event(
                identity,
                Ok(wire::Reply {
                    snapshot: device_model(),
                    plan: Some(wire::RemovalPlan {
                        drive: plan_drive,
                        action: Some(wire::Removal::SafelyRemove),
                        drive_title: "Wrong plan".into(),
                        ..wire::RemovalPlan::default()
                    }),
                    ..wire::Reply::default()
                })
            ));
            assert_eq!(
                app.foreground_work_state(),
                Some((identity, WorkState::Failed))
            );
            assert!(app.dialog.is_none());
            if replaced {
                assert_eq!(
                    app.removable.as_ref().unwrap().service,
                    "22222222222222222222222222222222"
                );
            }
        }
    }

    #[test]
    fn only_watch_adopts_a_service_and_command_snapshots_never_move_it_backward() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-watch-authority");
        let mut first = device_model();
        first.revision = 10;
        app.deliver_removable(first.clone());
        let mut contradictory = first.clone();
        contradictory
            .notes
            .push("different answer with the same revision".into());
        app.device_control_received(device_reply(contradictory.clone()));
        app.deliver_removable(contradictory);
        assert_eq!(app.removable.as_ref(), Some(&first));
        let mut older = first.clone();
        older.revision = 5;
        older.notes.push("outdated".into());
        app.device_control_received(device_reply(older.clone()));
        assert_eq!(app.removable.as_ref(), Some(&first));
        app.deliver_removable(older);
        assert_eq!(app.removable.as_ref(), Some(&first));
        let newer = wire::Snapshot {
            service: "22222222222222222222222222222222".into(),
            revision: 1,
            ..wire::Snapshot::default()
        };
        app.device_control_received(device_reply(newer.clone()));
        assert_eq!(
            app.removable.as_ref(),
            Some(&first),
            "a command cannot adopt a service"
        );
        app.deliver_removable(newer.clone());
        assert_eq!(app.removable.as_ref(), Some(&newer));
        let notice = app.notice.clone();
        app.device_control_received(Ok(wire::Reply {
            snapshot: first,
            message: Some("The prior service completed an action".into()),
            ..wire::Reply::default()
        }));
        assert_eq!(app.notice, notice);
        assert_eq!(app.removable.as_ref(), Some(&newer));
        app.removable_read(Err("temporarily unavailable".into()));
        assert!(app.removable.is_none());
        app.device_control_received(device_reply(device_model()));
        assert!(
            app.removable.is_none(),
            "a failed watch does not erase its epoch fence"
        );
        app.deliver_removable(newer.clone());
        assert_eq!(app.removable.as_ref(), Some(&newer));
    }

    #[test]
    fn older_correlated_success_keeps_newer_model_and_refuses_a_vanished_navigation_target() {
        use crate::removable_devices_protocol as wire;
        use seeddesk_app_ui::inventory::WorkState;
        for vanished in [false, true] {
            let (scratch, mut app) = window(if vanished {
                "device-old-open-gone"
            } else {
                "device-old-open-current"
            });
            let mut at_result = device_model();
            at_result.volumes[0].mount_point = Some(scratch.path.join("Bilder"));
            at_result.volumes[0].state = wire::VolumeState::Mounted;
            at_result.revision = 5;
            app.deliver_removable(at_result.clone());
            app.ask(Request::Device(wire::Request::Open {
                volume: at_result.volumes[0].attachment.clone(),
            }));
            let identity = app.foreground_work_state().unwrap().0;
            app.take_requests();
            let mut latest = at_result.clone();
            latest.revision = 10;
            latest.notes.push("newer observation".into());
            if vanished {
                latest.volumes.remove(0);
            }
            app.deliver_removable(latest.clone());
            assert!(app.device_operation_event(
                identity,
                Ok(wire::Reply {
                    snapshot: at_result,
                    opened: Some(scratch.path.join("Bilder")),
                    ..wire::Reply::default()
                })
            ));
            assert_eq!(app.removable.as_ref(), Some(&latest));
            assert_eq!(
                app.foreground_work_state(),
                Some((
                    identity,
                    if vanished {
                        WorkState::Failed
                    } else {
                        WorkState::Succeeded
                    }
                ))
            );
            assert_eq!(
                app.directory,
                if vanished {
                    scratch.path.clone()
                } else {
                    scratch.path.join("Bilder")
                }
            );
        }
    }

    #[test]
    fn unlock_and_image_completion_admit_only_their_required_mount_evidence() {
        use crate::removable_devices_protocol as wire;
        use seeddesk_app_ui::inventory::WorkState;
        for (image, embedded) in [(false, false), (true, false), (true, true)] {
            let (scratch, mut app) = window("mount-completion-evidence");
            let source = scratch.path.join("fixture.img");
            let opened = scratch.path.join("Bilder");
            let mut initial = device_model();
            initial.revision = 5;
            initial.volumes[0].mount_point = None;
            initial.volumes[0].state = if image {
                wire::VolumeState::Idle
            } else {
                wire::VolumeState::Locked
            };
            if image {
                initial.volumes[0].image_source = Some(source.clone());
                initial.drives[1].image = Some(source.clone());
                initial.drives[1].connection_bus = "image".into();
            }
            app.deliver_removable(initial.clone());
            app.ask(Request::Device(if image {
                wire::Request::MountImage {
                    service: initial.service.clone(),
                    path: source,
                }
            } else {
                wire::Request::Unlock {
                    volume: initial.volumes[0].attachment.clone(),
                    passphrase: "secret".into(),
                    auto_lock_minutes: 0,
                }
            }));
            let identity = app.foreground_work_state().unwrap().0;
            app.take_requests();
            let mut latest = initial.clone();
            latest.revision = 10;
            latest.volumes[0].mount_point = Some(opened.clone());
            latest.volumes[0].state = if image {
                wire::VolumeState::Mounted
            } else {
                wire::VolumeState::UnlockedMounted
            };
            app.deliver_removable(latest.clone());
            let mut old_reply = initial;
            if embedded {
                old_reply.volumes = latest.volumes.clone();
            }
            let reply = wire::Reply {
                opened_image: image.then(|| latest.volumes[0].drive.clone()),
                snapshot: old_reply,
                opened: Some(opened.clone()),
                ..wire::Reply::default()
            };
            assert!(app.device_operation_event(identity, Ok(reply.clone())));
            let accepted = !image || embedded;
            assert_eq!(
                app.foreground_work_state(),
                Some((
                    identity,
                    if accepted {
                        WorkState::Succeeded
                    } else {
                        WorkState::Failed
                    }
                ))
            );
            assert_eq!(
                app.directory,
                if accepted {
                    opened
                } else {
                    scratch.path.clone()
                }
            );
            assert_eq!(
                app.removable.as_ref(),
                Some(&latest),
                "the older embedded answer cannot replace the newer watch"
            );
            let requests = app.take_requests();
            assert!(
                !app.device_operation_event(identity, Ok(reply)),
                "a correlated completion is admitted once"
            );
            assert!(app.take_requests().is_empty());
            assert_eq!(
                requests
                    .iter()
                    .filter(|request| matches!(request, Request::ListDirectory { .. }))
                    .count(),
                usize::from(accepted),
                "only an admitted opened path requests its directory listing"
            );
        }
    }

    #[test]
    fn listing_retirement_settles_only_the_current_file_route() {
        use crate::worker::WorkerSource;
        use seeddesk_app_ui::inventory::ContentState;
        for source in [
            WorkerSource::File,
            WorkerSource::MainListing,
            WorkerSource::Router,
        ] {
            for trash in [false, true] {
                if (source == WorkerSource::MainListing && trash)
                    || (source == WorkerSource::File && !trash)
                {
                    continue;
                }
                let (_scratch, mut app) = window("listing-retired");
                if trash {
                    app.go(Path::new(crate::trash::VIEW));
                    app.finish_fixture_listing();
                } else {
                    app.go(Path::new(
                        "/run/seeddesk-filesystems/fixture/00000000000000000000000000000001",
                    ));
                    app.finish_fixture_listing();
                }
                let request = app.pending_listing_request.unwrap();
                app.showing_remembered = true;
                assert_eq!(app.location_state(), ContentState::Pending);
                assert!(app.worker_stopped(source));
                assert_eq!(app.location_state(), ContentState::Failed);
                assert!(!app.spinning());
                assert!(app.pending_listing_request.is_none());
                app.reload();
                app.finish_fixture_listing();
                assert_eq!(app.location_state(), ContentState::Failed);
                assert!(!app.spinning());
                app.directory_listed(request, app.directory.clone(), Ok(Vec::new()));
                assert_eq!(app.location_state(), ContentState::Failed);
            }
        }
        let (_scratch, mut app) = window("device-retired-listing");
        let remote =
            Path::new("/run/seeddesk-filesystems/fixture/00000000000000000000000000000001");
        app.go(remote);
        app.finish_fixture_listing();
        let old = app.pending_listing_request.unwrap();
        app.worker_stopped(WorkerSource::Device);
        assert_eq!(app.location_state(), ContentState::Pending);
        app.directory_listed(old, remote.to_owned(), Ok(Vec::new()));
        assert_eq!(app.location_state(), ContentState::Ready);
        app.reload();
        app.finish_fixture_listing();
        assert!(!app.worker_send_failed(&Request::ListDirectory {
            owner: crate::app::ListOwner::Main,
            request: old,
            path: remote.to_owned()
        }));
        assert_eq!(app.location_state(), ContentState::Pending);
        let current = app.pending_listing_request.unwrap();
        assert!(!app.worker_send_failed(&Request::ListDirectory {
            owner: crate::app::ListOwner::Main,
            request: current,
            path: PathBuf::from("/unrelated")
        }));
        assert!(app.worker_send_failed(&Request::ListDirectory {
            owner: crate::app::ListOwner::Main,
            request: current,
            path: remote.to_owned()
        }));
        assert_eq!(app.location_state(), ContentState::Failed);
    }

    #[test]
    fn a_retired_worker_queue_cannot_accept_late_success_or_admit_another_mutation() {
        use crate::removable_devices_protocol as wire;
        use seeddesk_app_ui::inventory::WorkState;
        let (scratch, mut app) = window("retired-device-queue");
        app.deliver_removable(device_model());
        app.ask(Request::Device(wire::Request::Mount {
            volume: device_model().volumes[0].attachment.clone(),
        }));
        let identity = app.foreground_work_state().unwrap().0;
        app.take_requests();
        assert!(app.worker_stopped(crate::worker::WorkerSource::File));
        assert!(!app.worker_stopped(crate::worker::WorkerSource::File));
        assert!(!app.device_operation_event(identity, device_reply(device_model())));
        app.ask(Request::Rename {
            path: scratch.path.join("notes.txt"),
            name: "never-admitted".into(),
        });
        assert!(app.take_requests().is_empty());
        assert_eq!(
            app.foreground_work_state(),
            Some((identity, WorkState::Failed))
        );
        assert!(!app.foreground_pending());
        assert!(scratch.path.join("notes.txt").exists());
    }

    #[test]
    fn failed_device_handoffs_retire_only_their_exact_admitted_phase() {
        use crate::removable_devices_protocol as wire;
        use seeddesk_app_ui::inventory::WorkState;
        for released in [false, true] {
            let (_scratch, mut app) = window(if released {
                "device-send-after-release"
            } else {
                "device-send-before-release"
            });
            app.deliver_removable(device_model());
            app.ask(Request::Device(wire::Request::Unmount {
                volume: device_model().volumes[0].attachment.clone(),
            }));
            let identity = app.foreground_work_state().unwrap().0;
            let release = app.take_requests().remove(0);
            let sent = if released {
                assert!(app.device_history_released(identity));
                assert!(
                    !app.worker_send_failed(&release),
                    "the prior phase no longer owns this work"
                );
                app.take_requests().remove(0)
            } else {
                release
            };
            assert!(!app.worker_send_failed(&Request::ReleaseDeviceHistory {
                identity: identity + 1
            }));
            assert_eq!(
                app.foreground_work_state(),
                Some((identity, WorkState::Pending))
            );
            assert!(app.worker_send_failed(&sent));
            assert_eq!(
                app.foreground_work_state(),
                Some((identity, WorkState::Failed))
            );
            assert!(!app.device_history_released(identity));
            assert!(!app.device_operation_event(identity, device_reply(device_model())));
            assert!(!app.foreground_pending());
            assert!(app.take_requests().is_empty());
            let refusal = app.notice.clone();
            assert!(app.worker_stopped(crate::worker::WorkerSource::File));
            assert_eq!(app.notice, refusal);
        }
    }

    pub(super) fn device_model() -> crate::removable_devices_protocol::Snapshot {
        use crate::removable_devices_protocol as wire;
        let stick = test_drive(TEST_SERVICE, "drives/SanDisk_Cruzer", "SanDisk Cruzer");
        let vault = wire::Drive {
            can_power_off: false,
            ..test_drive(TEST_SERVICE, "drives/WD_Elements", "WD Elements")
        };
        let mounted = wire::Volume {
            mount_point: Some(PathBuf::from("/media/seedtest/STICK")),
            ..test_volume(
                TEST_SERVICE,
                "drives/SanDisk_Cruzer/volume-1234",
                &stick.attachment,
                "STICK",
                wire::VolumeState::Mounted,
            )
        };
        let locked = wire::Volume {
            detail: "4.0 TB · locked".into(),
            filesystem: Some("crypto_LUKS".into()),
            ..test_volume(
                TEST_SERVICE,
                "drives/WD_Elements/volume-aaaa",
                &vault.attachment,
                "SECRET",
                wire::VolumeState::Locked,
            )
        };
        device_snapshot(TEST_SERVICE, 4, vec![stick, vault], vec![locked, mounted])
    }

    fn device_row(app: &App, title: &str) -> usize {
        app.volumes
            .iter()
            .position(|volume| volume.title == title)
            .unwrap_or_else(|| panic!("no device row called {title}: {:?}", app.volumes))
    }

    fn point_at_device(app: &mut App, title: &str, secondary: bool) -> layout::VolumeRow {
        let index = device_row(app, title);
        let before = layout::compute(app);
        let extent = layout::sidebar_extent(app);
        let row = before.sidebar.volumes[index];
        let start = usize::try_from(row.area.y - before.sidebar.content.y).unwrap_or(0)
            + app.sidebar_scroll.within(extent);
        app.sidebar_scroll
            .reveal(start, usize::try_from(row.area.height).unwrap(), extent);
        let row = layout::compute(app).sidebar.volumes[index];
        let target = if secondary { row.secondary } else { row.action };
        assert!(!target.is_empty());
        app.pointer_moved(f64::from(target.centre_x()), f64::from(target.centre_y()));
        assert_eq!(
            app.hovered(),
            Some(if secondary {
                Target::VolumeSecondary(index)
            } else {
                Target::VolumeAction(index)
            }),
            "the fixture presses a visible device control"
        );
        row
    }

    #[test]
    fn removing_a_preceding_drive_keeps_a_held_stick_secondary_on_its_attachment() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-preceding-drive");
        let mut model = device_model();
        model.drives.push(wire::Drive {
            attachment: wire::Attachment::new(TEST_SERVICE, "drives/Ahead", 1),
            title: "Ahead".into(),
            ..model.drives[0].clone()
        });
        app.deliver_removable(model.clone());
        assert!(device_row(&app, "Ahead") < device_row(&app, "STICK"));
        let original = model
            .volumes
            .iter()
            .find(|volume| volume.title == "STICK")
            .unwrap()
            .attachment
            .clone();
        let old = app.volumes.clone();
        let row = point_at_device(&mut app, "STICK", true);
        app.press();
        model.revision += 1;
        model.drives.retain(|drive| drive.title != "Ahead");
        app.deliver_removable(model);
        assert_eq!(app.volumes, old);
        assert_eq!(
            layout::compute(&app).sidebar.volumes[device_row(&app, "STICK")].secondary,
            row.secondary
        );
        app.release(100);
        let requests = app.take_requests();
        let [Request::ReleaseDeviceHistory { identity }] = requests.as_slice() else {
            panic!("the unchanged attachment must remain pressable: {requests:?}");
        };
        assert!(app.device_history_released(*identity));
        assert!(app.take_requests().iter().any(|request| matches!(request, Request::DeviceOperation(operation) if matches!(&operation.request, wire::Request::Unmount { volume } if *volume == original))));
    }

    #[test]
    fn a_held_device_row_shows_live_activity_without_granting_its_old_operation() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-held-live-detail");
        let mut model = device_model();
        app.deliver_removable(model.clone());
        point_at_device(&mut app, "STICK", true);
        app.press();
        model.revision += 1;
        let live = model
            .volumes
            .iter_mut()
            .find(|volume| volume.title == "STICK")
            .unwrap();
        live.detail = "Unmounting STICK…".into();
        live.activity = Some(wire::Activity::Unmounting);
        app.deliver_removable(model);
        let shown = &app.volumes[device_row(&app, "STICK")];
        assert!(!app.device_row_available(shown));
        assert_eq!(
            app.live_device_row(shown).unwrap().detail,
            "Unmounting STICK…"
        );
        let inventory = crate::inspect::inventory(&app, 512);
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label == "STICK — Unmounting STICK…"));
        assert!(!inventory
            .nodes
            .iter()
            .any(|node| node.label == "STICK — Unavailable"));
        app.release(100);
        assert!(app.take_requests().is_empty());
    }

    #[test]
    fn a_held_device_secondary_never_acts_on_the_row_that_took_its_place() {
        let (_scratch, mut app) = window("device-held-disappearance");
        let mut model = device_model();
        let secret = model
            .volumes
            .iter_mut()
            .find(|v| v.title == "SECRET")
            .unwrap();
        secret.state = crate::removable_devices_protocol::VolumeState::Mounted;
        secret.filesystem = Some("vfat".into());
        secret.mount_point = Some(PathBuf::from("/media/seedtest/SECRET"));
        app.deliver_removable(model.clone());
        let old = app.volumes.clone();
        let row = point_at_device(&mut app, "STICK", true);
        app.press();
        model.revision += 1;
        model.drives.retain(|d| d.title != "SanDisk Cruzer");
        model.volumes.retain(|v| v.title != "STICK");
        app.deliver_removable(model);
        assert_eq!(app.volumes, old, "all sidebar slots remain in place");
        let held = layout::compute(&app).sidebar.volumes[device_row(&app, "STICK")];
        assert_eq!(held.secondary, row.secondary);
        assert!(!held.available);
        assert_eq!(app.hovered(), None, "a vanished slot cannot be pressed");
        app.release(100);
        assert!(
            app.take_requests().is_empty(),
            "neither device was unmounted"
        );
        app.pointer_left();
        assert!(!app.volumes.iter().any(|v| v.title == "STICK"));
    }

    #[test]
    fn an_invalidated_device_control_stays_inactive_until_hover_ends() {
        let (_scratch, mut app) = window("device-reappears");
        app.deliver_removable(device_model());
        point_at_device(&mut app, "STICK", true);
        app.press();
        let mut changed = device_model();
        changed.revision = 5;
        changed.volumes.retain(|volume| volume.title != "STICK");
        app.deliver_removable(changed);
        let mut restored = device_model();
        restored.revision = 6;
        app.deliver_removable(restored);
        assert!(!layout::compute(&app).sidebar.volumes[device_row(&app, "STICK")].available);
        app.release(100);
        assert!(app.take_requests().is_empty());
        app.pointer_left();
        assert!(layout::compute(&app).sidebar.volumes[device_row(&app, "STICK")].available);
    }

    #[test]
    fn sidebar_hover_keeps_only_the_newest_device_projection_until_leave() {
        let (_scratch, mut app) = window("device-hover-latest");
        app.deliver_removable(device_model());
        let old = app.volumes.clone();
        let sidebar = layout::compute(&app).sidebar.area;
        app.pointer_moved(f64::from(sidebar.x + 4), f64::from(sidebar.y + 4));
        for (revision, title) in [(5, "Earlier"), (6, "Newest")] {
            let mut model = device_model();
            model.revision = revision;
            model.drives[0].title = title.into();
            app.deliver_removable(model);
            assert_eq!(app.volumes, old);
        }
        app.pointer_left();
        assert!(app.volumes.iter().any(|v| v.title == "Newest"));
        assert!(!app.volumes.iter().any(|v| v.title == "Earlier"));
    }

    #[test]
    fn insertion_preserves_an_unchanged_secondarys_attachment_and_leave_cancels_it() {
        let (_scratch, mut app) = window("device-held-insertion");
        app.deliver_removable(device_model());
        let original = app.volumes[device_row(&app, "STICK")]
            .attachment
            .clone()
            .unwrap();
        point_at_device(&mut app, "STICK", true);
        app.press();
        let mut model = device_model();
        model.revision += 1;
        let mut drive = model.drives[0].clone();
        drive.attachment =
            crate::removable_devices_protocol::Attachment::new(TEST_SERVICE, "drives/AAA", 1);
        drive.title = "A first drive".into();
        let mut volume = model.volumes[1].clone();
        volume.attachment =
            crate::removable_devices_protocol::Attachment::new(TEST_SERVICE, "drives/AAA/first", 1);
        volume.drive = drive.attachment.clone();
        volume.title = "FIRST".into();
        model.drives.push(drive);
        model.volumes.push(volume);
        app.deliver_removable(model);
        assert!(
            app.device_row_available(&app.volumes[device_row(&app, "STICK")]),
            "unrelated insertion leaves this attachment's authority intact"
        );
        app.release(100);
        let released = app.take_requests();
        let [Request::ReleaseDeviceHistory { identity }] = released.as_slice() else {
            panic!("the unchanged secondary starts its owned history release: {released:?}");
        };
        assert!(app.device_history_released(*identity));
        let requests = app.take_requests();
        assert!(requests.iter().any(|r| matches!(r, Request::DeviceOperation(operation)
            if matches!(&operation.request, crate::removable_devices_protocol::Request::Unmount { volume } if volume == &original))));

        let (_scratch, mut app) = window("device-held-leave");
        app.deliver_removable(device_model());
        point_at_device(&mut app, "STICK", true);
        app.press();
        app.pointer_left();
        point_at_device(&mut app, "STICK", true);
        app.release(100);
        assert!(app.take_requests().is_empty());
    }

    #[test]
    fn a_mount_press_cannot_become_open_and_a_vanished_mount_navigates_immediately() {
        let (_scratch, mut app) = window("device-held-mount");
        let mut model = device_model();
        let stick = model
            .volumes
            .iter_mut()
            .find(|v| v.title == "STICK")
            .unwrap();
        stick.state = crate::removable_devices_protocol::VolumeState::Idle;
        stick.mount_point = None;
        app.deliver_removable(model);
        point_at_device(&mut app, "STICK", false);
        app.press();
        let mut mounted = device_model();
        mounted.revision = 5;
        app.deliver_removable(mounted.clone());
        let directory = app.directory.clone();
        app.release(100);
        assert_eq!(app.directory, directory);
        assert!(app.take_requests().is_empty());
        app.pointer_left();
        point_at_device(&mut app, "STICK", false);
        app.directory = PathBuf::from("/media/seedtest/STICK/photos");
        mounted.revision = 6;
        mounted.volumes.retain(|v| v.title != "STICK");
        app.deliver_removable(mounted);
        assert_eq!(
            app.directory, app.home,
            "navigation uses the live snapshot even under hover"
        );
        assert!(
            app.volumes.iter().any(|v| v.title == "STICK"),
            "its unavailable slot remains"
        );
    }

    #[test]
    fn a_drives_own_row_says_safely_remove_and_a_volumes_row_only_unmount() {
        let (_scratch, mut app) = window("device-labels");
        app.deliver_removable(device_model());
        let drive = &app.volumes[device_row(&app, "SanDisk Cruzer")];
        assert_eq!(drive.primary_action(), None);
        assert_eq!(drive.secondary_action(), Some("Safely Remove"));
        let volume = &app.volumes[device_row(&app, "STICK")];
        assert_eq!(volume.primary_action(), Some("Open"));
        assert_eq!(
            volume.secondary_action(),
            Some("Unmount"),
            "one filesystem's button unmounts one filesystem"
        );
        assert!(!app
            .volumes
            .iter()
            .any(|volume| volume.title == "WD Elements"));
    }

    fn disk_image_pair(
        image_path: &str,
        drive_title: &str,
        drive_detail: &str,
        size: u64,
        volume_title: &str,
        volume_detail: &str,
        mount_point: PathBuf,
    ) -> (
        crate::removable_devices_protocol::Drive,
        crate::removable_devices_protocol::Volume,
    ) {
        use crate::removable_devices_protocol as wire;
        let drive = wire::Drive {
            detail: drive_detail.into(),
            size,
            can_power_off: false,
            connection_bus: "image".into(),
            image: Some(PathBuf::from(image_path)),
            ..test_drive(TEST_SERVICE, &format!("image/{image_path}"), drive_title)
        };
        let volume = wire::Volume {
            detail: volume_detail.into(),
            mount_point: Some(mount_point),
            filesystem: Some("iso9660".into()),
            size,
            read_only: true,
            image_source: Some(PathBuf::from(image_path)),
            ..test_volume(
                TEST_SERVICE,
                &format!("image/{image_path}/volume-1"),
                &drive.attachment,
                volume_title,
                wire::VolumeState::Mounted,
            )
        };
        (drive, volume)
    }

    #[test]
    fn putting_a_whole_drive_away_shows_its_scope_before_anything_starts() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-removal");
        let mut model = device_model();
        model.drives[0].sibling_id = "reader".into();
        model.drives.push(wire::Drive {
            attachment: wire::Attachment::new(TEST_SERVICE, "drives/Reader_B", 1),
            title: "Reader Slot B".into(),
            ..model.drives[0].clone()
        });
        app.deliver_removable(model.clone());
        let index = device_row(&app, "SanDisk Cruzer");

        app.activate(Target::VolumeSecondary(index), false);
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::PlanRemoval {
                drive: wire::Attachment::new(TEST_SERVICE, "drives/SanDisk_Cruzer", 1),
            })],
            "the scope is worked out before any of it starts"
        );
        assert!(app.dialog.is_none());

        let plan = wire::plan_removal(&model.drives[0], &model.volumes, &model.drives);
        let scope = wire::removal_scope(&model.drives[0], &model.volumes, &model.drives);
        assert!(answer_device(
            &mut app,
            Ok(wire::Reply {
                snapshot: model,
                plan: Some(plan),
                scope: Some(scope.clone()),
                ..wire::Reply::default()
            }),
        ));
        let dialog = app.dialog.as_ref().expect("a confirmation");
        assert_eq!(dialog.confirm, "Safely Remove");
        assert_eq!(
            dialog.message,
            "1 filesystem will be unmounted. This is part of the same device, so 1 other drive is switched off with it. This device will be powered down.\nSanDisk Cruzer\nSTICK\nReader Slot B"
        );
        assert!(
            dialog.message.contains("Reader Slot B"),
            "the other slot is named before the power-off: {}",
            dialog.message
        );
        assert!(
            app.removal_review_complete(),
            "a review that fits needs no scrolling"
        );

        app.confirm_dialog();
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::Remove {
                drive: wire::Attachment::new(TEST_SERVICE, "drives/SanDisk_Cruzer", 1),
                action: wire::Removal::SafelyRemove,
                scope,
            })]
        );
    }

    #[test]
    fn a_drive_being_put_away_is_left_only_once_the_removal_is_confirmed() {
        use crate::removable_devices_protocol as wire;
        let (scratch, mut app) = window("removal-leaves-after-confirming");
        let mounted = scratch.path.join("stick");
        fs::create_dir(&mounted).unwrap();
        app.go(&mounted);
        app.finish_fixture_listing();
        assert_eq!(app.directory, mounted);
        app.take_requests();
        let mut model = device_model();
        model
            .volumes
            .iter_mut()
            .find(|volume| volume.title == "STICK")
            .expect("the stick's filesystem")
            .mount_point = Some(mounted.clone());
        app.deliver_removable(model.clone());
        let plan = wire::plan_removal(&model.drives[0], &model.volumes, &model.drives);
        let scope = wire::removal_scope(&model.drives[0], &model.volumes, &model.drives);
        let ask = |app: &mut App| {
            let index = device_row(app, "SanDisk Cruzer");
            app.activate(Target::VolumeSecondary(index), false);
            assert_eq!(
                device_work(app),
                vec![Request::Device(wire::Request::PlanRemoval {
                    drive: model.drives[0].attachment.clone(),
                })]
            );
            assert_eq!(
                app.directory, mounted,
                "nothing is left before the question"
            );
            assert!(answer_device(
                app,
                Ok(wire::Reply {
                    snapshot: model.clone(),
                    plan: Some(plan.clone()),
                    scope: Some(scope.clone()),
                    ..wire::Reply::default()
                }),
            ));
            assert!(matches!(
                app.dialog.as_ref().map(|dialog| &dialog.kind),
                Some(DialogKind::ConfirmRemoval { .. })
            ));
            assert_eq!(app.directory, mounted);
        };

        ask(&mut app);
        app.cancel_dialog();
        assert!(app.dialog.is_none());
        assert_eq!(
            app.directory, mounted,
            "Cancel keeps the window where it was"
        );

        ask(&mut app);
        app.confirm_dialog();
        assert_eq!(app.directory, app.home, "confirming leaves the drive");
        assert!(device_work(&mut app)
            .iter()
            .any(|request| matches!(request, Request::Device(wire::Request::Remove { .. }))));
    }

    #[test]
    fn a_reviewed_poweroff_leaves_a_sibling_directory_before_releasing_disk_work() {
        use crate::removable_devices_protocol as wire;
        let (scratch, mut app) = window("removal-sibling-directory");
        let mounted = scratch.path.join("other-card");
        fs::create_dir(&mounted).unwrap();
        app.go(&mounted);
        app.take_requests();
        let mut model = device_model();
        model.drives[0].sibling_id = "reader".into();
        let mut sibling = model.drives[0].clone();
        sibling.attachment.hardware.push_str("-sibling");
        sibling.title = "Other card".into();
        let mut volume = model
            .volumes
            .iter()
            .find(|volume| volume.title == "STICK")
            .unwrap()
            .clone();
        volume.attachment.hardware.push_str("-sibling");
        volume.drive = sibling.attachment.clone();
        volume.title = "Other card data".into();
        volume.mount_point = Some(mounted.clone());
        model.drives.push(sibling);
        model.volumes.push(volume);
        app.deliver_removable(model.clone());
        let drive = model.drives[0].attachment.clone();
        let scope = wire::removal_scope(&model.drives[0], &model.volumes, &model.drives);
        app.ask(Request::Device(wire::Request::PlanRemoval {
            drive: drive.clone(),
        }));
        device_work(&mut app);
        assert!(answer_device(
            &mut app,
            Ok(wire::Reply {
                snapshot: model.clone(),
                plan: Some(wire::plan_removal(
                    &model.drives[0],
                    &model.volumes,
                    &model.drives
                )),
                scope: Some(scope.clone()),
                ..wire::Reply::default()
            })
        ));
        assert_eq!(app.directory, mounted);
        app.fixture_checks_inline = false;
        app.confirm_dialog();
        assert_eq!(
            app.directory, app.home,
            "the shared device's other mount must be left too"
        );
        assert!(
            app.pending_navigation.is_none(),
            "departure waits for no directory check"
        );
        let requests = device_work(&mut app);
        let [Request::CancelMainListing, Request::SpaceMeasured { path: space, .. }, Request::ListDirectory {
            owner: ListOwner::Main,
            path: listing,
            ..
        }, Request::Device(removal)] = requests.as_slice()
        else {
            panic!("retire the old listing, ask about Home, then remove: {requests:?}");
        };
        assert_eq!(space, &app.home);
        assert_eq!(listing, &app.home);
        assert_eq!(
            removal,
            &wire::Request::Remove {
                drive,
                action: wire::Removal::SafelyRemove,
                scope,
            }
        );
    }

    #[test]
    fn a_long_removal_review_requires_its_end_and_a_fresh_gesture_for_its_exact_scope() {
        use crate::removable_devices_protocol as wire;
        use crate::shell::{test::TestWindow, Window, BTN_LEFT};
        for keyboard in [false, true] {
            let (_scratch, mut app) = window("long-removal-review");
            let mut model = device_model();
            let volume = model
                .volumes
                .iter()
                .find(|volume| volume.title == "STICK")
                .unwrap()
                .clone();
            model.volumes.retain(|item| item.drive != volume.drive);
            for index in 0..48 {
                model.volumes.push(wire::Volume {
                    attachment: wire::Attachment::new(
                        TEST_SERVICE,
                        format!("review/volume-{index}"),
                        1,
                    ),
                    title: format!(
                        "Review volume {index:02} {} FINAL_RESOURCE_{index:02}",
                        "名前".repeat(20)
                    ),
                    ..volume.clone()
                });
            }
            let drive = model.drives[0].attachment.clone();
            let plan = |model: &wire::Snapshot| {
                wire::plan_removal(&model.drives[0], &model.volumes, &model.drives)
            };
            let scope = |model: &wire::Snapshot| {
                wire::removal_scope(&model.drives[0], &model.volumes, &model.drives)
            };
            let show = |app: &mut App, model: &wire::Snapshot| {
                answer_device(
                    app,
                    Ok(wire::Reply {
                        snapshot: model.clone(),
                        plan: Some(plan(model)),
                        scope: Some(scope(model)),
                        ..wire::Reply::default()
                    }),
                )
            };
            app.deliver_removable(model.clone());
            app.ask(Request::Device(wire::Request::PlanRemoval {
                drive: drive.clone(),
            }));
            device_work(&mut app);
            assert!(show(&mut app, &model));
            let original = app.dialog.as_ref().unwrap();
            let original_id = original.identity();
            assert!(original.message.len() > 2048);
            for title in &plan(&model).unmounting {
                assert!(
                    original.message.contains(title),
                    "the full resource name is retained"
                );
            }
            let mut window = TestWindow::open(
                seeddesk_app_ui::stall::SeedDeskComponent::from_id("long-removal-fixture").unwrap(),
                Window::new("Remove", 720, 400),
                |_, _| TestShellBrowser(app),
            );
            let confirm = |app: &App| app.dialog.as_ref().unwrap().confirm_index().unwrap();
            let area = |app: &App| layout::compute(app).dialog.unwrap().frame.buttons[confirm(app)];
            let enabled = |app: &App| layout::guarded_dialog_answers(app)[confirm(app)].enabled;
            assert!(!enabled(&window.app().0));
            window.press_key(Key::Enter);
            assert!(device_work(&mut window.app_mut().0).is_empty());
            let button = area(&window.app().0);
            window
                .move_to(f64::from(button.centre_x()), f64::from(button.centre_y()))
                .press(BTN_LEFT);
            window.press_key(Key::End);
            assert!(enabled(&window.app().0));
            let end = layout::compute(&window.app().0).dialog.unwrap().frame;
            assert!(end
                .lines
                .iter()
                .any(|(_, line)| line.contains("FINAL_RESOURCE_47")));
            window.release(BTN_LEFT);
            assert!(
                device_work(&mut window.app_mut().0).is_empty(),
                "End cannot complete a press begun while Remove was disabled"
            );

            let button = area(&window.app().0);
            window
                .move_to(f64::from(button.centre_x()), f64::from(button.centre_y()))
                .press(BTN_LEFT)
                .press_key(Key::Home);
            assert!(!enabled(&window.app().0));
            window.press_key(Key::End).release(BTN_LEFT);
            assert!(enabled(&window.app().0));
            assert!(
                device_work(&mut window.app_mut().0).is_empty(),
                "scrolling away and back retires an earlier enabled press"
            );

            let button = area(&window.app().0);
            window
                .move_to(f64::from(button.centre_x()), f64::from(button.centre_y()))
                .press(BTN_LEFT);
            model.revision += 1;
            model
                .volumes
                .last_mut()
                .unwrap()
                .title
                .push_str(" CHANGED_RESOURCE");
            window.app_mut().0.deliver_removable(model.clone());
            assert_eq!(
                window.app().0.dialog.as_ref().unwrap().confirm,
                "Review Changes"
            );
            window.press_key(Key::Enter);
            assert_eq!(
                device_work(&mut window.app_mut().0),
                [Request::Device(wire::Request::PlanRemoval {
                    drive: drive.clone()
                })]
            );
            assert!(show(&mut window.app_mut().0, &model));
            assert_ne!(
                window.app().0.dialog.as_ref().unwrap().identity(),
                original_id
            );
            assert!(
                !enabled(&window.app().0),
                "old review progress never authorizes the replacement"
            );
            window.release(BTN_LEFT);
            assert!(device_work(&mut window.app_mut().0).is_empty());

            window
                .key_down(crate::shell::Keysym::Return)
                .press_key(Key::End)
                .key_up(crate::shell::Keysym::Return);
            assert!(enabled(&window.app().0));
            assert!(device_work(&mut window.app_mut().0).is_empty());
            if keyboard {
                window.press_key(Key::Enter);
            } else {
                let button = area(&window.app().0);
                window.click_in(button);
            }
            assert_eq!(
                device_work(&mut window.app_mut().0),
                [Request::Device(wire::Request::Remove {
                    drive,
                    action: wire::Removal::SafelyRemove,
                    scope: scope(&model),
                })]
            );
        }
    }

    #[test]
    fn a_held_removal_requires_explicit_review_and_a_new_press_after_scope_changes() {
        use crate::removable_devices_protocol as wire;
        use crate::shell::{test::TestWindow, Window, BTN_LEFT};
        for old_state in [wire::VolumeState::Idle, wire::VolumeState::Locked] {
            let (_scratch, mut app) = window("removal-held-confirm");
            let now = std::time::Instant::now();
            app.set_control_clock_for_test(now);
            let mut model = device_model();
            let index = model
                .volumes
                .iter()
                .position(|volume| volume.title == "STICK")
                .unwrap();
            model.volumes[index].state = old_state;
            model.volumes[index].mount_point = None;
            app.deliver_removable(model.clone());
            let drive = model.drives[0].attachment.clone();
            app.ask(Request::Device(wire::Request::PlanRemoval {
                drive: drive.clone(),
            }));
            device_work(&mut app);
            let held = wire::removal_scope(&model.drives[0], &model.volumes, &model.drives);
            answer_device(
                &mut app,
                Ok(wire::Reply {
                    snapshot: model.clone(),
                    scope: Some(held.clone()),
                    plan: Some(wire::plan_removal(
                        &model.drives[0],
                        &model.volumes,
                        &model.drives,
                    )),
                    ..wire::Reply::default()
                }),
            );
            let mut window = TestWindow::open(
                seeddesk_app_ui::stall::SeedDeskComponent::from_id("removal-fixture").unwrap(),
                Window::new("Remove", 720, 600),
                |_, _| TestShellBrowser(app),
            );
            let area = layout::compute(&window.app().0)
                .dialog
                .unwrap()
                .frame
                .buttons[window
                .app()
                .0
                .dialog
                .as_ref()
                .unwrap()
                .confirm_index()
                .unwrap()];
            window
                .move_to(f64::from(area.centre_x()), f64::from(area.centre_y()))
                .press(BTN_LEFT);
            model.revision += 1;
            model.volumes[index].state = if old_state == wire::VolumeState::Locked {
                wire::VolumeState::UnlockedMounted
            } else {
                wire::VolumeState::Mounted
            };
            model.volumes[index].mount_point = Some("/media/new-use".into());
            window.app_mut().0.deliver_removable(model.clone());
            window.release(BTN_LEFT);
            assert!(device_work(&mut window.app_mut().0).is_empty());
            assert_eq!(
                window.app().0.dialog.as_ref().unwrap().confirm,
                "Review Changes"
            );
            let advanced = now + seeddesk_ui::appearance::TARGET_SETTLE;
            window.app_mut().0.set_control_clock_for_test(advanced);
            window.app_mut().0.expire_status_controls(advanced);
            let area = layout::compute(&window.app().0)
                .dialog
                .unwrap()
                .frame
                .buttons[window
                .app()
                .0
                .dialog
                .as_ref()
                .unwrap()
                .confirm_index()
                .unwrap()];
            window.click_in(area);
            assert_eq!(
                device_work(&mut window.app_mut().0),
                [Request::Device(wire::Request::PlanRemoval {
                    drive: drive.clone()
                })]
            );
            let fresh = wire::removal_scope(&model.drives[0], &model.volumes, &model.drives);
            assert_ne!(fresh, held);
            answer_device(
                &mut window.app_mut().0,
                Ok(wire::Reply {
                    snapshot: model.clone(),
                    scope: Some(fresh.clone()),
                    plan: Some(wire::plan_removal(
                        &model.drives[0],
                        &model.volumes,
                        &model.drives,
                    )),
                    ..wire::Reply::default()
                }),
            );
            assert!(
                device_work(&mut window.app_mut().0).is_empty(),
                "a fresh plan cannot remove by itself"
            );
            let area = layout::compute(&window.app().0)
                .dialog
                .unwrap()
                .frame
                .buttons[window
                .app()
                .0
                .dialog
                .as_ref()
                .unwrap()
                .confirm_index()
                .unwrap()];
            window.click_in(area);
            assert_eq!(
                device_work(&mut window.app_mut().0),
                [Request::Device(wire::Request::Remove {
                    drive,
                    action: wire::Removal::SafelyRemove,
                    scope: fresh
                })]
            );
        }
    }

    #[test]
    fn a_removal_that_the_drive_does_not_support_is_said_rather_than_asked_about() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-removal-refusal");
        app.deliver_removable(device_model());
        app.activate(
            Target::VolumeSecondary(device_row(&app, "SanDisk Cruzer")),
            false,
        );
        device_work(&mut app);
        answer_device(
            &mut app,
            Ok(wire::Reply {
                snapshot: device_model(),
                plan: Some(wire::RemovalPlan {
                    drive: wire::Attachment::new(TEST_SERVICE, "drives/SanDisk_Cruzer", 1),
                    action: None,
                    drive_title: "SanDisk Cruzer".into(),
                    refusal: Some(
                        "SanDisk Cruzer cannot be powered down or ejected from here.".into(),
                    ),
                    ..wire::RemovalPlan::default()
                }),
                ..wire::Reply::default()
            }),
        );
        assert!(app.dialog.is_none(), "nothing to confirm");
        assert!(app.notice.text().contains("cannot be powered down"));
    }

    #[test]
    fn auto_lock_unlock_window_routes_both_fields_and_keeps_the_passphrase_hidden() {
        use crate::removable_devices_protocol as wire;
        use crate::shell::{
            test::{TestWindow, CTRL},
            Keysym, Window,
        };
        let (_scratch, mut app) = window("auto-lock-unlock");
        app.deliver_removable(device_model());
        let index = device_row(&app, "SECRET");
        app.activate(Target::VolumeAction(index), false);
        let mut window = TestWindow::open(
            seeddesk_app_ui::stall::SeedDeskComponent::from_id("unlock-fixture").unwrap(),
            Window::new("Unlock", 720, 600),
            |_, _| TestShellBrowser(app),
        );
        let placed = layout::compute(&window.app().0).dialog.unwrap();
        assert!(!placed.auto_lock.is_empty());
        assert!(placed.field.intersect(placed.auto_lock).is_empty());
        window
            .type_text("open sesame")
            .key(Keysym::Tab)
            .chord(CTRL, Keysym::A)
            .type_text("7");
        let inventory = crate::inspect::inventory(&window.app().0, 1024);
        let passphrase = inventory
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some("dialog-field"))
            .unwrap();
        assert!(passphrase.value.is_none());
        let minutes = inventory
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some("dialog-auto-lock"))
            .unwrap();
        assert_eq!(
            minutes.value,
            window
                .app()
                .0
                .dialog
                .as_ref()
                .unwrap()
                .auto_lock_field()
                .unwrap()
                .inventory_value()
        );
        assert!(!format!("{inventory:?}").contains("open sesame"));
        window
            .click_in(placed.field)
            .chord(CTRL, Keysym::A)
            .type_text("new secret");
        window
            .click_in(placed.auto_lock)
            .chord(CTRL, Keysym::A)
            .type_text("-1")
            .key(Keysym::Return);
        assert!(window.app().0.dialog.as_ref().unwrap().complaint.is_some());
        assert!(device_work(&mut window.app_mut().0).is_empty());
        window
            .chord(CTRL, Keysym::A)
            .type_text("3")
            .key(Keysym::Return);
        assert_eq!(
            device_work(&mut window.app_mut().0),
            vec![Request::Device(wire::Request::Unlock {
                volume: wire::Attachment::new(TEST_SERVICE, "drives/WD_Elements/volume-aaaa", 1),
                passphrase: "new secret".into(),
                auto_lock_minutes: 3,
            })]
        );
    }

    #[test]
    fn an_encrypted_arrival_is_unlocked_by_attachment_and_a_cancel_says_so() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-unlock");
        app.deliver_removable(device_model());
        let index = device_row(&app, "SECRET");
        app.activate(Target::VolumeAction(index), false);
        let dialog = app.dialog.as_ref().expect("a passphrase dialog");
        assert!(dialog.field.as_ref().expect("a field").is_secret());
        assert_eq!(
            dialog.kind,
            DialogKind::Passphrase {
                device: String::new(),
                attachment: wire::Attachment::new(
                    TEST_SERVICE,
                    "drives/WD_Elements/volume-aaaa",
                    1
                ),
            }
        );
        app.type_text("open sesame");
        app.confirm_dialog();
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::Unlock {
                volume: wire::Attachment::new(TEST_SERVICE, "drives/WD_Elements/volume-aaaa", 1),
                passphrase: "open sesame".into(),
                auto_lock_minutes: 0,
            })]
        );

        answer_device(
            &mut app,
            Ok(wire::Reply {
                snapshot: device_model(),
                error: Some("That passphrase does not open this volume.".into()),
                ..wire::Reply::default()
            }),
        );
        assert!(app.notice.text().contains("does not open this volume"));

        app.activate(Target::VolumeAction(index), false);
        device_work(&mut app);
        app.cancel_dialog();
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::DeclineUnlock {
                volume: wire::Attachment::new(TEST_SERVICE, "drives/WD_Elements/volume-aaaa", 1),
            })]
        );
    }

    #[test]
    fn without_the_device_service_no_drive_is_listed_and_one_sentence_says_why() {
        use crate::removable_devices_protocol as wire;
        let unavailable = Some(crate::removable::SERVICE_UNAVAILABLE.to_owned());
        let (_scratch, mut app) = window("device-unavailable");
        let shows_only_the_sentence = |app: &mut App| {
            let layout = layout::compute(app);
            assert!(app.volumes.is_empty(), "{:?}", app.volumes);
            assert!(layout.sidebar.volumes.is_empty());
            assert!(
                !layout.sidebar.volumes_empty.is_empty(),
                "the sentence has its row"
            );
            assert!(!app.service_manages_devices());
            assert!(
                app.work_requests().is_empty(),
                "nothing is asked in the service's place"
            );
        };

        assert_eq!(app.device_note(), unavailable);
        shows_only_the_sentence(&mut app);

        assert!(app.deliver_removable(device_model()));
        assert!(app.service_manages_devices());
        assert_eq!(app.device_note(), None);
        assert!(!app.volumes.is_empty());

        let mut stopped = device_model();
        stopped.revision += 1;
        stopped.management = Some(wire::Management::Unavailable {
            reason: "udisks2 is not running".into(),
        });
        assert!(app.deliver_removable(stopped));
        assert_eq!(app.device_note(), unavailable, "the reason is not shown");
        shows_only_the_sentence(&mut app);

        let mut back = device_model();
        back.revision += 2;
        assert!(app.deliver_removable(back));
        assert!(!app.volumes.is_empty());
        assert!(app.removable_read(Err(
            "Removable devices are unavailable. Restart SeedDesk to start the device service."
                .to_owned()
        )));
        assert_eq!(app.device_note(), unavailable);
        shows_only_the_sentence(&mut app);
        assert!(
            !app.removable_read(Err("still unreachable".to_owned())),
            "a retry that changes nothing paints nothing"
        );
    }
    #[test]
    fn mount_disk_image_is_offered_for_an_image_and_only_while_the_service_answers() {
        use crate::removable_devices_protocol as wire;
        let scratch = Directory::new("device-image");
        scratch.write("ubuntu.iso", "0123456789");
        scratch.write("notes.txt", "hello");
        let mut app = fixture_app(&scratch.path);
        device_work(&mut app);
        app.apply_directory_listing(scratch.path.clone(), files::list(&scratch.path));
        let image = app
            .rows()
            .position(|entry| entry.name == "ubuntu.iso")
            .expect("the image is listed");
        let text = app
            .rows()
            .position(|entry| entry.name == "notes.txt")
            .expect("the file is listed");

        app.context_menu = Some(super::ContextMenu {
            about: MenuAbout::Entry(image),
            at: (0, 0),
            selected: None,
        });
        assert!(!app.menu_rows().contains(&ContextMenuAction::MountImage));

        app.deliver_removable(device_model());
        app.context_menu = Some(super::ContextMenu {
            about: MenuAbout::Entry(image),
            at: (0, 0),
            selected: None,
        });
        assert!(app.menu_rows().contains(&ContextMenuAction::MountImage));
        app.activate(Target::ContextMenu(ContextMenuAction::MountImage), false);
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::MountImage {
                service: TEST_SERVICE.to_owned(),
                path: scratch.path.join("ubuntu.iso"),
            })]
        );

        app.context_menu = Some(super::ContextMenu {
            about: MenuAbout::Entry(text),
            at: (0, 0),
            selected: None,
        });
        assert!(
            !app.menu_rows().contains(&ContextMenuAction::MountImage),
            "an ordinary file is not a disk image"
        );
    }

    #[test]
    fn a_mounted_disk_image_is_closed_rather_than_ejected() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-image-row");
        let mut snapshot = device_model();
        let (loop_drive, inside) = disk_image_pair(
            "/home/seedtest/ubuntu.iso",
            "ubuntu.iso",
            "5.0 GB · disk image, read-only",
            5_000_000_000,
            "Ubuntu 24.04",
            "5.0 GB · iso9660",
            PathBuf::from("/media/seedtest/Ubuntu 24.04"),
        );
        snapshot.drives.push(loop_drive);
        snapshot.volumes.push(inside);
        app.deliver_removable(snapshot);
        let index = device_row(&app, "ubuntu.iso");
        assert_eq!(
            crate::removable::secondary_label(&app.volumes[index]),
            Some(crate::removable::CLOSE_IMAGE_LABEL)
        );
        app.activate(Target::VolumeSecondary(index), false);
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::UnmountImage {
                image: wire::Attachment::new(TEST_SERVICE, "image//home/seedtest/ubuntu.iso", 1),
            })]
        );
    }

    #[test]
    fn closing_a_disk_image_from_inside_it_leaves_it_first() {
        closing_a_disk_image_from_inside_it_leaves_it(true);
    }

    #[test]
    fn closing_a_disk_image_whose_filesystem_is_not_listed_still_leaves_it() {
        closing_a_disk_image_from_inside_it_leaves_it(false);
    }

    #[test]
    fn an_unlisted_filesystem_vanishing_under_the_window_sends_it_home() {
        use crate::removable_devices_protocol as wire;
        let (scratch, mut app) = window("device-unlisted-vanishing");
        let inside_path = scratch.path.join("mounted-image");
        fs::create_dir(&inside_path).expect("the mount point");
        let mut snapshot = device_model();
        let drive = snapshot.drives[0].attachment.clone();
        snapshot.volumes.push(wire::Volume {
            detail: String::new(),
            mount_point: Some(inside_path.clone()),
            filesystem: Some("ext4".into()),
            size: 1,
            eligible: false,
            ..test_volume(
                TEST_SERVICE,
                "hidden-volume",
                &drive,
                "HIDDEN",
                wire::VolumeState::Mounted,
            )
        });
        app.deliver_removable(snapshot);
        app.go(&inside_path);
        app.finish_fixture_listing();
        assert_eq!(app.directory, inside_path);

        let mut gone = device_model();
        gone.revision += 1;
        app.deliver_removable(gone);
        assert_eq!(app.directory, scratch.path);
        assert!(
            app.notice.text().contains("HIDDEN"),
            "the window says why it moved: {:?}",
            app.notice.text()
        );
    }

    #[test]
    fn an_aliased_image_open_uses_the_owned_loop_receipt_and_rejects_replacements() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("image-alias-receipt");
        let mut snapshot = device_model();
        let actual = PathBuf::from("/images/actual.iso");
        let selected = PathBuf::from("/shortcut/alias.iso");
        let opened = PathBuf::from("/media/seedtest/image");
        let image = wire::Attachment::new(TEST_SERVICE, "image/owned-loop", 1);
        let volume = wire::Attachment::new(TEST_SERVICE, "image/owned-loop/volume", 1);
        snapshot.drives[0].attachment = image.clone();
        snapshot.drives[0].image = Some(actual.clone());
        snapshot.drives[0].connection_bus = "image".into();
        snapshot.volumes[1].attachment = volume.clone();
        snapshot.volumes[1].drive = image.clone();
        snapshot.volumes[1].mount_point = Some(opened.clone());
        snapshot.volumes[1].image_source = Some(actual);
        snapshot.validate().unwrap();
        app.deliver_removable(snapshot.clone());
        let request = wire::Request::MountImage {
            service: TEST_SERVICE.into(),
            path: selected,
        };
        let reply = wire::Reply {
            snapshot: snapshot.clone(),
            opened: Some(opened.clone()),
            opened_image: Some(image.clone()),
            ..wire::Reply::default()
        };
        assert!(app.current_device_effect(&request, &reply).is_ok());
        let mut missing = reply.clone();
        missing.opened_image = None;
        assert!(app.current_device_effect(&request, &missing).is_err());
        let mut replaced = snapshot.clone();
        replaced.revision += 1;
        replaced.drives[0].attachment.arrival += 1;
        replaced.volumes[1].drive = replaced.drives[0].attachment.clone();
        replaced.volumes[1].attachment.arrival += 1;
        app.deliver_removable(replaced);
        assert!(
            app.current_device_effect(&request, &reply).is_err(),
            "a new loop at the same mount point cannot use the old receipt"
        );
        let (_other_scratch, mut other) = window("image-alias-wrong-volume");
        other.deliver_removable(snapshot);
        assert!(other.current_device_effect(&request, &reply).is_ok());
        let mut wrong_volume = reply.clone();
        wrong_volume.snapshot.volumes[1].attachment.arrival += 1;
        assert!(other
            .current_device_effect(&request, &wrong_volume)
            .is_err());
    }

    fn closing_a_disk_image_from_inside_it_leaves_it(listed: bool) {
        use crate::removable_devices_protocol as wire;
        let (scratch, mut app) = window(if listed {
            "device-image-inside"
        } else {
            "device-image-inside-unlisted"
        });
        let inside_path = scratch.path.join("mounted-image");
        fs::create_dir(&inside_path).expect("the image's mount point");
        let mut snapshot = device_model();
        let (loop_drive, mut inside) = disk_image_pair(
            "/home/seedtest/fixture.iso",
            "fixture.iso",
            "358 kB · disk image, read-only",
            358_000,
            "SEEDISO",
            "358 kB · iso9660",
            inside_path.clone(),
        );
        inside.eligible = listed;
        let opened_image = Some(loop_drive.attachment.clone());
        snapshot.drives.push(loop_drive);
        snapshot.volumes.push(inside);
        snapshot.revision += 1;
        app.deliver_removable(device_model());
        app.ask(Request::Device(wire::Request::MountImage {
            service: TEST_SERVICE.to_owned(),
            path: PathBuf::from("/home/seedtest/fixture.iso"),
        }));
        device_work(&mut app);
        answer_device(
            &mut app,
            Ok(wire::Reply {
                snapshot,
                opened: Some(inside_path.clone()),
                opened_image,
                ..wire::Reply::default()
            }),
        );
        assert_eq!(app.directory, inside_path);
        device_work(&mut app);

        let index = device_row(&app, "fixture.iso");
        app.activate(Target::VolumeSecondary(index), false);
        assert_eq!(
            app.directory, scratch.path,
            "the window left the image before asking for it to be closed"
        );

        device_work(&mut app);
        let mut closed = device_model();
        closed.revision += 2;
        answer_device(
            &mut app,
            Ok(wire::Reply {
                snapshot: closed,
                message: Some("Closed fixture.iso. The image file is unchanged.".into()),
                ..wire::Reply::default()
            }),
        );
        assert_eq!(app.directory, scratch.path);
    }

    #[test]
    fn minimum_width_device_preferences_keep_close_inside_and_clickable() {
        let (_scratch, mut app) = window("device-preferences-close");
        app.resized(480, 320);
        app.deliver_removable(device_model());
        app.activate(Target::DevicePreferences, false);
        let layout = layout::compute(&app);
        let placed = layout.dialog.unwrap().frame;
        assert_eq!(placed.buttons.len(), 3);
        for (index, button) in placed.buttons.iter().enumerate() {
            let (x, y) = (f64::from(button.centre_x()), f64::from(button.centre_y()));
            assert_eq!(button.intersect(placed.panel), *button);
            let payload = crate::inspect::payload(&app, x, y).unwrap();
            assert_eq!(payload.nodes.last().unwrap().role, "button");
            assert_eq!(
                layout::compute(&app).target_at(x, y),
                Some(Target::DialogButton(index))
            );
        }
        app.click_rect(placed.buttons[0], 100);
        assert!(app.dialog.is_none());
        assert!(
            device_work(&mut app).is_empty(),
            "Close changes no device preference"
        );
    }

    #[test]
    fn the_devices_heading_offers_what_happens_on_its_own_and_changes_one_answer_at_a_time() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-preferences");
        app.activate(Target::DevicePreferences, false);
        assert!(
            app.dialog.is_none(),
            "nothing to offer before the service has answered"
        );

        app.deliver_removable(device_model());
        app.activate(Target::DevicePreferences, false);
        let dialog = app.dialog.as_ref().expect("the preferences");
        assert_eq!(dialog.confirm, "Stop Mounting Automatically");
        assert_eq!(dialog.alternative, "Open Windows Automatically");
        assert!(dialog
            .message
            .contains("mounted as soon as they are connected"));
        assert!(dialog.message.contains("No window is opened"));

        app.confirm_dialog();
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::SetPreferences {
                preferences: wire::Preferences {
                    automatic_mount: false,
                    open_window: false,
                },
            })]
        );

        app.activate(Target::DevicePreferences, false);
        app.take_alternative();
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::SetPreferences {
                preferences: wire::Preferences {
                    automatic_mount: true,
                    open_window: true,
                },
            })],
            "the two answers are changed one at a time"
        );
    }

    #[test]
    fn a_completed_mount_sends_the_window_where_the_filesystem_actually_is() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-open");
        app.deliver_removable(device_model());
        app.ask(Request::Device(wire::Request::Mount {
            volume: wire::Attachment::new(TEST_SERVICE, "drives/SanDisk_Cruzer/volume-1234", 1),
        }));
        device_work(&mut app);
        let mut mounted = device_model();
        mounted
            .volumes
            .iter_mut()
            .find(|volume| volume.title == "STICK")
            .unwrap()
            .mount_point = Some(PathBuf::from("/tmp"));
        mounted.revision += 1;
        answer_device(
            &mut app,
            Ok(wire::Reply {
                snapshot: mounted,
                message: Some("Mounted STICK at /tmp.".into()),
                opened: Some(PathBuf::from("/tmp")),
                ..wire::Reply::default()
            }),
        );
        assert_eq!(app.directory, PathBuf::from("/tmp"));
        assert!(app.notice.text().contains("Mounted STICK"));
    }

    #[test]
    fn a_busy_row_keeps_the_room_its_button_had_so_the_list_does_not_reflow() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-busy-layout");
        app.deliver_removable(device_model());
        let index = device_row(&app, "STICK");
        let settled = layout::compute(&app).sidebar.volumes[index];

        let mut snapshot = device_model();
        snapshot.revision += 1;
        snapshot
            .volumes
            .iter_mut()
            .find(|volume| volume.title == "STICK")
            .expect("the stick")
            .activity = Some(wire::Activity::Unmounting);
        app.deliver_removable(snapshot);
        let busy = layout::compute(&app).sidebar.volumes[device_row(&app, "STICK")];
        assert_eq!(
            busy.action, settled.action,
            "the turning mark stands exactly where the button did"
        );
        assert!(!busy.action.is_empty(), "there is somewhere to draw it");
        assert_eq!(busy.title, settled.title);
    }

    #[test]
    fn a_whole_drive_row_promises_no_press_of_its_own() {
        let (_scratch, mut app) = window("device-drive-row");
        app.deliver_removable(device_model());
        let index = device_row(&app, "SanDisk Cruzer");
        let row = layout::compute(&app).sidebar.volumes[index];
        assert!(row.action.is_empty(), "a drive has nothing to open");
        assert!(!row.secondary.is_empty(), "and one thing to do to it");
        let reported = crate::inspect::inventory(&app, 512);
        let drive = reported
            .nodes
            .iter()
            .find(|node| node.label.starts_with("SanDisk Cruzer —"))
            .expect("the drive row is reported");
        assert!(
            !drive.interaction.supports_press,
            "pressing the row itself does nothing, and it says so"
        );
        let removal = reported
            .nodes
            .iter()
            .find(|node| node.label == "Safely Remove SanDisk Cruzer")
            .expect("its removal is reported by the name of the drive it acts on");
        assert!(removal.interaction.supports_press);
    }

    #[test]
    fn a_cable_pulled_while_a_window_was_browsing_says_so_and_goes_home() {
        let (_scratch, mut app) = window("device-unplugged");
        app.deliver_removable(device_model());
        app.directory = PathBuf::from("/media/seedtest/STICK/photos");

        assert!(!app.deliver_removable(device_model()));
        assert_eq!(app.directory, PathBuf::from("/media/seedtest/STICK/photos"));

        let mut gone = device_model();
        gone.revision += 1;
        gone.volumes.retain(|volume| volume.title != "STICK");
        assert!(app.deliver_removable(gone.clone()));
        assert_eq!(app.directory, app.home);
        assert_eq!(
            app.notice.text(),
            format!(
                "The device was disconnected while it was open, so this window returned home.\nSTICK\n{}",
                app.home.display()
            )
        );

        app.notice.clear();
        assert!(!app.deliver_removable(gone));
        assert!(app.notice.text().is_empty());
    }

    #[test]
    fn the_actions_menu_offers_a_chosen_disk_image_and_nothing_else_does() {
        use crate::removable_devices_protocol as wire;
        let scratch = Directory::new("device-image-actions");
        scratch.write("fixture.iso", "0123456789");
        let mut app = fixture_app(&scratch.path);
        device_work(&mut app);
        app.apply_directory_listing(scratch.path.clone(), files::list(&scratch.path));
        app.deliver_removable(device_model());
        let image = app
            .rows()
            .position(|entry| entry.name == "fixture.iso")
            .expect("the image is listed");
        app.select(image);
        app.context_menu = Some(super::ContextMenu {
            about: MenuAbout::Selection,
            at: (0, 0),
            selected: None,
        });
        assert_eq!(
            app.menu_rows().first(),
            Some(&ContextMenuAction::MountImage),
            "the Actions menu leads with it when the one thing chosen is an image"
        );
        app.activate(Target::ContextMenu(ContextMenuAction::MountImage), false);
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::MountImage {
                service: TEST_SERVICE.to_owned(),
                path: scratch.path.join("fixture.iso"),
            })]
        );

        app.clear_selection();
        app.context_menu = Some(super::ContextMenu {
            about: MenuAbout::Selection,
            at: (0, 0),
            selected: None,
        });
        assert!(!app.menu_rows().contains(&ContextMenuAction::MountImage));
    }

    #[test]
    fn putting_a_drive_away_leaves_every_directory_on_it_and_lets_go_of_its_work() {
        let (_scratch, mut app) = window("device-leave");
        let mut snapshot = device_model();
        let second = {
            let first = snapshot
                .volumes
                .iter()
                .find(|volume| volume.title == "STICK")
                .expect("the stick")
                .clone();
            crate::removable_devices_protocol::Volume {
                attachment: crate::removable_devices_protocol::Attachment::new(
                    TEST_SERVICE,
                    "drives/SanDisk_Cruzer/volume-5678",
                    1,
                ),
                title: "SECOND".into(),
                mount_point: Some(PathBuf::from("/media/seedtest/SECOND")),
                ..first
            }
        };
        snapshot.volumes.push(second);
        app.deliver_removable(snapshot);

        app.directory = PathBuf::from("/media/seedtest/SECOND/photos");
        let drive = device_row(&app, "SanDisk Cruzer");
        let row = app.volumes[drive].clone();
        app.leave_before_removal(&row);
        assert_eq!(
            app.directory, app.home,
            "the window left the volume it was about to lose"
        );

        app.directory = app.home.clone();
        app.preview_jobs.push(crate::preview::Job {
            stamp: Stamp {
                path: PathBuf::from("/media/seedtest/STICK/photo.jpg"),
                revision: None,
                size: 0,
            },
            generation: 0,
            look: None,
            whole: false,
        });
        app.leave_before_removal(&row);
        assert_eq!(app.directory, app.home);
        assert!(
            app.take_preview_jobs().is_empty(),
            "this window let go of its own hold on the drive"
        );
    }

    #[test]
    fn a_service_backed_row_never_falls_through_to_the_kernel_list_path() {
        let (_scratch, mut app) = window("device-no-fallthrough");
        app.deliver_removable(device_model());
        let drive = device_row(&app, "SanDisk Cruzer");
        assert!(app.volumes[drive].whole_drive);
        assert!(app.volumes[drive].device.is_empty());

        app.activate(Target::Volume(drive), false);
        app.activate(Target::VolumeAction(drive), false);
        assert!(
            device_work(&mut app).is_empty(),
            "a drive has nothing to open and asks for nothing"
        );
        assert!(app.dialog.is_none());

        let locked = device_row(&app, "SECRET");
        assert_eq!(app.volumes[locked].secondary_action(), None);
        app.activate(Target::VolumeSecondary(locked), false);
        assert!(device_work(&mut app).is_empty());
    }

    #[test]
    fn a_row_the_service_is_working_on_offers_nothing_and_says_what_is_happening() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-busy");
        let mut snapshot = device_model();
        snapshot
            .volumes
            .iter_mut()
            .find(|volume| volume.title == "STICK")
            .expect("the stick")
            .activity = Some(wire::Activity::Unmounting);
        app.deliver_removable(snapshot);
        let index = device_row(&app, "STICK");
        assert_eq!(app.volumes[index].primary_action(), None);
        assert_eq!(app.volumes[index].secondary_action(), None);
        assert_eq!(
            app.volumes[index].busy_line().as_deref(),
            Some("Unmounting STICK…")
        );
        app.activate(Target::VolumeSecondary(index), false);
        assert!(
            app.take_requests().is_empty(),
            "a second press cannot start a second unmount"
        );
    }

    fn saved_location(name: &str, mounted: bool) -> crate::network_locations_protocol::Connection {
        use crate::network_locations_protocol::{Connection, State};
        Connection {
            local_path: PathBuf::from(format!("/run/seeddesk-filesystems/1/{name}")),
            mount_identity: mounted.then_some(1),
            ..connection(
                format!("{name:0>32}"),
                name,
                if mounted {
                    State::Connected
                } else {
                    State::Disconnected
                },
            )
        }
    }

    #[test]
    fn a_sidebar_too_tall_for_the_window_scrolls_instead_of_losing_its_rows() {
        let (_scratch, mut app) = window("sidebar-scroll");
        app.resized(900, 760);
        serve_disks(&mut app, Path::new("/media/seeddesk/Archiv"));
        app.deliver_network_settled(
            (0..6)
                .map(|i| saved_location(&format!("net{i}"), false))
                .collect(),
        );
        assert!(
            layout::compute(&app).sidebar.bar.track.is_empty(),
            "a tall window needs no sidebar scrollbar"
        );
        let chips = |app: &App| {
            let sidebar = layout::compute(app).sidebar;
            let chips = sidebar
                .volumes
                .iter()
                .map(|row| (row.action.x, row.secondary.x));
            (sidebar.content.width, chips.collect::<Vec<_>>())
        };
        let unscrolled = chips(&app);

        app.resized(900, 300);
        let layout = layout::compute(&app);
        assert!(
            !layout.sidebar.bar.track.is_empty(),
            "a short window offered no way to reach the rows below the fold"
        );
        assert_eq!(chips(&app), unscrolled, "no button moves aside for the bar");
        let last = layout.sidebar.volumes.last().expect("a volume row").area;
        assert!(
            last.y >= layout.sidebar.content.bottom(),
            "this test needs a row that really is below the fold"
        );
        let centre = |r: crate::geom::Rect| {
            (
                f64::from(r.x + crate::theme::role_padding() + 2),
                f64::from(r.centre_y()),
            )
        };
        assert_eq!(
            layout.target_at(centre(last).0, centre(last).1),
            None,
            "a row scrolled out of the band was pressable where it is not drawn"
        );

        let sidebar_point = centre(layout.sidebar.content);
        app.pointer_moved(sidebar_point.0, sidebar_point.1);
        let list_scroll = app.scroll.offset();
        for _ in 0..40 {
            app.scroll_by(3);
        }
        assert!(
            app.sidebar_scroll.offset() > 0,
            "the wheel did not move the sidebar"
        );
        assert_eq!(
            app.scroll.offset(),
            list_scroll,
            "the wheel moved the file list too"
        );
        let layout = layout::compute(&app);
        let last = layout.sidebar.volumes.last().expect("a volume row").area;
        assert!(
            last.bottom() <= layout.sidebar.content.bottom() && last.y >= layout.sidebar.content.y,
            "scrolling to the end did not bring the last row into the band"
        );
        assert_eq!(
            layout.target_at(centre(last).0, centre(last).1),
            Some(Target::Volume(layout.sidebar.volumes.len() - 1))
        );
    }

    #[test]
    fn browsing_a_mounted_location_marks_that_location_and_no_disk() {
        let (_scratch, mut app) = window("sidebar-remote-mark");
        app.resized(900, 760);
        serve_disks(&mut app, Path::new("/"));
        app.deliver_network_settled(vec![saved_location("remote", true)]);
        let mounted = PathBuf::from("/run/seeddesk-filesystems/1/remote");
        app.go(&mounted);
        app.finish_fixture_listing();
        assert_eq!(app.directory, mounted);
        assert_eq!(crate::network::location_of(&app, &app.directory), Some(0));
        assert_eq!(
            crate::paint::marked_volume(&app),
            None,
            "a disk of this machine was marked while the window was on a remote filesystem"
        );

        app.go(&app.home.clone());
        app.finish_fixture_listing();
        assert_eq!(crate::network::location_of(&app, &app.directory), None);
    }

    #[test]
    fn a_mounted_location_offers_disconnect_beside_it_in_the_sidebar() {
        let (_scratch, mut app) = window("sidebar-disconnect");
        app.resized(900, 760);
        app.deliver_network_settled(vec![
            saved_location("mounted", true),
            saved_location("saved", false),
        ]);
        let layout = layout::compute(&app);
        let mounted = &layout.sidebar.network[0];
        let saved = &layout.sidebar.network[1];
        assert!(
            !mounted.action.is_empty(),
            "a mounted location offered no way to disconnect it"
        );
        assert!(
            saved.action.is_empty(),
            "a location that is not mounted offered a Disconnect with nothing to take down"
        );
        assert_eq!(
            layout.target_at(
                f64::from(mounted.action.x + mounted.action.width / 2),
                f64::from(mounted.action.centre_y()),
            ),
            Some(Target::NetworkDisconnect(0))
        );

        let payload = crate::inspect::payload(
            &app,
            f64::from(mounted.action.x + mounted.action.width / 2),
            f64::from(mounted.action.centre_y()),
        )
        .expect("the button is reported");
        assert!(
            payload
                .nodes
                .iter()
                .any(|node| node.label == "Disconnect mounted"),
            "the sidebar's Disconnect was not reported by its location: {:?}",
            payload.nodes.iter().map(|n| &n.label).collect::<Vec<_>>()
        );

        app.activate(Target::NetworkDisconnect(0), false);
        assert!(
            matches!(
                app.take_requests().as_slice(),
                [Request::Network(crate::network_locations_protocol::Request::Disconnect { id })]
                    if id == &app.network.connections[0].location.id
            ),
            "pressing Disconnect did not ask the service to take that mount down"
        );
        assert!(
            !app.network.panel_open(),
            "Disconnect opened a panel nobody asked for"
        );

        app.activate(Target::NetworkDisconnect(1), false);
        assert!(app.take_requests().is_empty());
    }

    #[test]
    fn a_window_opens_on_its_directory_with_folders_first_and_dot_files_hidden() {
        let (_scratch, app) = window("listing");
        assert_eq!(app.row_names(), vec!["Bilder", "archive.tar", "notes.txt"]);
        assert_eq!(app.selected, Some(0), "and something is selected to act on");
        assert_eq!(
            app.summary(),
            "3 items · \u{2265} 15 B · Bilder",
            "and what the folder holds is not counted until it has been added up"
        );
    }

    #[test]
    fn hidden_files_are_shown_and_hidden_again_on_request() {
        let (_scratch, mut app) = window("hidden");
        assert!(app.press_char(control(), "h"));
        assert!(app.show_hidden);
        assert_eq!(
            app.row_names(),
            vec!["Bilder", ".hidden", "archive.tar", "notes.txt"]
        );
        app.press_char(control(), "h");
        app.finish_fixture_listing();
        assert!(!app.show_hidden);
        assert_eq!(app.row_names().len(), 3);
    }

    #[test]
    fn the_toolbar_toggle_shows_the_hidden_files_and_hides_them_again() {
        let (_scratch, mut app) = window("hidden-button");
        app.activate(Target::HiddenToggle, false);
        assert!(app.show_hidden);
        assert_eq!(
            app.row_names(),
            vec!["Bilder", ".hidden", "archive.tar", "notes.txt"]
        );
        assert!(
            app.notice.text().contains("start with a dot"),
            "{} says nothing about what a hidden file is",
            app.notice.text()
        );

        app.select(2);
        assert_eq!(app.selection().expect("a file").name, "archive.tar");
        app.activate(Target::HiddenToggle, false);
        assert!(!app.show_hidden);
        assert_eq!(app.row_names().len(), 3);
        assert_eq!(app.selection().expect("a file").name, "archive.tar");
    }

    #[test]
    fn typing_filters_the_list_and_escape_puts_it_back() {
        let (_scratch, mut app) = window("filter");
        app.type_text("no");
        assert_eq!(app.focus, Focus::Filter, "typing goes to the filter");
        assert_eq!(app.filter.text(), "no");
        assert_eq!(app.row_names(), vec!["notes.txt"]);
        assert_eq!(app.summary(), "1 match · Searching…");

        app.press_key(Key::Escape);

        app.finish_fixture_listing();
        assert!(app.filter.is_empty());
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.row_names().len(), 3);
    }

    #[test]
    fn the_filter_ignores_letter_case() {
        let (_scratch, mut app) = window("filter-case");
        app.type_text("BILD");
        assert_eq!(app.row_names(), vec!["Bilder"]);
    }

    #[test]
    fn a_column_heading_orders_by_it_and_turns_round_when_chosen_again() {
        let (_scratch, mut app) = window("sorting");
        app.activate(Target::Heading(Column::Size), false);
        assert_eq!(app.sort.column, Column::Size);
        assert!(!app.sort.ascending, "a size column starts with the biggest");
        assert_eq!(app.row_names(), vec!["Bilder", "archive.tar", "notes.txt"]);
        app.activate(Target::Heading(Column::Size), false);
        assert!(app.sort.ascending);
        assert_eq!(app.row_names(), vec!["Bilder", "notes.txt", "archive.tar"]);
        app.activate(Target::Heading(Column::Name), false);
        assert!(app.sort.ascending, "a name column starts forwards");
    }

    #[test]
    fn the_selection_stays_on_the_same_name_when_the_list_is_read_again() {
        let (_scratch, mut app) = window("selection-kept");
        app.select(2);
        assert_eq!(app.selection().expect("a selection").name, "notes.txt");
        app.reload();
        app.finish_fixture_listing();
        assert_eq!(app.selection().expect("a selection").name, "notes.txt");
        app.activate(Target::Heading(Column::Size), false);
        assert_eq!(
            app.selection().expect("a selection").name,
            "notes.txt",
            "and reordering the list moves the selection with it"
        );
    }

    #[test]
    fn every_selected_path_survives_refresh_and_reordering() {
        let (_scratch, mut app) = window("multiple-selection-kept");
        app.click_row(2, control(), 1_000);
        assert_eq!(app.selected_names(), ["Bilder", "notes.txt"]);

        app.reload();

        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["Bilder", "notes.txt"]);
        app.activate(Target::Heading(Column::Size), false);
        assert_eq!(
            app.selected_names(),
            ["Bilder", "notes.txt"],
            "both choices followed their paths into the new order"
        );
    }

    #[test]
    fn opening_a_folder_enters_it_and_backspace_comes_back_to_it() {
        let (scratch, mut app) = window("navigation");
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path.join("Bilder"));
        assert!(app.can_go_back());

        app.press_key(Key::Backspace);

        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path);
        assert_eq!(
            app.selection().expect("a selection").name,
            "Bilder",
            "coming up selects the folder that was left"
        );
    }

    #[test]
    fn back_and_forward_walk_the_places_that_were_visited() {
        let (scratch, mut app) = window("history");
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert!(!app.can_go_forward());
        app.activate(Target::Back, false);
        assert_eq!(app.directory, scratch.path);
        assert!(app.can_go_forward());
        app.activate(Target::Forward, false);
        assert_eq!(app.directory, scratch.path.join("Bilder"));
    }

    #[test]
    fn alt_and_an_arrow_go_back_and_forward_too() {
        let (scratch, mut app) = window("history-keys");
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        app.press_key_mod(Key::Left, alt());
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path);
        app.press_key_mod(Key::Right, alt());
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path.join("Bilder"));
    }

    #[test]
    fn a_typed_path_is_gone_to_and_a_bad_one_is_refused() {
        let (scratch, mut app) = window("typed-path");
        app.press_char(control(), "l");
        app.finish_fixture_listing();
        assert_eq!(app.focus, Focus::Path);
        app.type_text("/definitely/not/here");
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path, "and the window stayed put");
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));

        app.press_char(control(), "l");

        app.finish_fixture_listing();
        let target = scratch.path.join("Bilder");
        app.type_text(&target.to_string_lossy());
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert_eq!(app.directory, target);
        assert_eq!(app.focus, Focus::List);
    }

    #[test]
    fn literal_cmd_opens_seedterm_in_the_folder_file_explorer_is_showing() {
        let (scratch, mut app) = window("terminal-command");
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        let current = scratch.path.join("Bilder");
        assert_eq!(app.directory, current);
        app.take_requests();

        app.press_char(control(), "l");

        app.finish_fixture_listing();
        app.type_text("cmd");
        app.press_key(Key::Enter);
        app.finish_fixture_listing();

        assert_eq!(
            app.work_requests(),
            vec![Request::OpenSeedTerm {
                directory: current.clone(),
            }],
            "`cmd` names SeedTerm, as the menu does"
        );
        assert_eq!(app.directory, current);
        assert_eq!(app.path.text(), current.to_string_lossy());
        assert_eq!(app.focus, Focus::List);
        assert_eq!(app.busy.as_deref(), Some("Opening SeedTerm here…"));
        app.terminal_opened(Ok("SeedTerm".to_owned()));
        assert_eq!(app.notice.text(), "Opened SeedTerm here.");
        assert_eq!(app.notice.tone(), Some(Tone::Success));
    }

    #[test]
    fn only_the_exact_lowercase_cmd_is_a_terminal_command() {
        for (name, typed) in [
            ("terminal-command-capitals", "CMD"),
            ("terminal-command-leading-space", " cmd"),
            ("terminal-command-trailing-space", "cmd "),
        ] {
            let (scratch, mut app) = window(name);
            app.focus = Focus::Path;
            app.path.set(typed.to_owned());
            app.press_key(Key::Enter);
            app.finish_fixture_listing();
            assert!(
                app.work_requests().is_empty(),
                "{typed:?} only names something in the open folder"
            );
            assert_eq!(app.directory, scratch.path);
            assert!(
                app.notice
                    .text()
                    .contains(&*scratch.path.join(typed.trim()).to_string_lossy()),
                "{}",
                app.notice.text()
            );
        }
    }

    #[test]
    fn a_window_can_carry_path_text_through_the_desktop_clipboard() {
        let (_scratch, mut app) = window("path-clipboard");
        app.press_char(control(), "l");
        app.finish_fixture_listing();
        let selected = app.path.text().to_owned();

        let (handled, request) = app.window_key(Key::Character, control(), Some("c"));
        assert!(handled);
        assert_eq!(request, Some(WindowClipboard::Offer(selected.clone())));
        assert_eq!(app.path.text(), selected, "copying does not edit the path");

        let (handled, request) = app.window_key(Key::Character, control(), Some("v"));
        assert!(handled);
        assert_eq!(request, Some(WindowClipboard::Wanted));
        assert_eq!(
            app.path.text(),
            selected,
            "the field waits for the owning window to read the clipboard"
        );
        assert!(app.paste_from_window("/tmp\n"));
        assert_eq!(app.path.text(), "/tmp", "a path field remains one line");
        assert!(
            !app.paste_from_window("twice"),
            "one clipboard response fulfils exactly one request"
        );

        app.path.select_all();
        let (_, request) = app.window_key(Key::Character, control(), Some("v"));
        assert_eq!(request, Some(WindowClipboard::Wanted));
        app.press_key(Key::Escape);
        app.finish_fixture_listing();
        assert!(
            !app.paste_from_window("too late"),
            "leaving a field retires an answer that arrives afterwards"
        );
    }

    #[test]
    fn a_hidden_field_never_offers_its_text_to_the_window() {
        let (_scratch, mut app) = window("secret-clipboard");
        let mut field = Field::secret();
        field.insert("open sesame");
        field.select_all();
        app.dialog = Some(
            Dialog::new(
                DialogKind::Passphrase {
                    device: String::new(),
                    attachment: served_volume(0),
                },
                "Open a volume",
                "Enter its passphrase.",
            )
            .with_field(field),
        );

        let (handled, request) = app.window_key(Key::Character, control(), Some("c"));
        assert!(handled);
        assert_eq!(request, None);
        assert_eq!(
            app.dialog
                .as_ref()
                .and_then(|dialog| dialog.field.as_ref())
                .map(Field::text),
            Some("open sesame")
        );

        let (_, request) = app.window_key(Key::Character, control(), Some("x"));
        assert_eq!(request, None, "cutting cannot copy a passphrase out");
        assert!(
            app.dialog
                .as_ref()
                .and_then(|dialog| dialog.field.as_ref())
                .is_some_and(|field| field.text() == "open sesame"),
            "cut is disabled inside a password field"
        );
    }

    #[test]
    fn a_path_that_starts_at_a_tilde_means_this_sessions_home() {
        let home = Path::new("/home/seeddesk");
        assert_eq!(expand_home("~", home), home);
        assert_eq!(expand_home("~/Bilder", home), home.join("Bilder"));
        assert_eq!(expand_home("  /tmp  ", home), PathBuf::from("/tmp"));
        assert_eq!(expand_home("~x", home), PathBuf::from("~x"));
    }

    #[test]
    fn a_breadcrumb_goes_to_the_step_it_names() {
        let (scratch, mut app) = window("crumbs");
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        let crumbs = layout::compute(&app).toolbar.crumbs;
        app.activate(Target::Crumb(crumbs.len() - 2), false);
        assert_eq!(app.directory, scratch.path);
    }

    #[test]
    fn a_breadcrumb_of_a_shortened_trail_goes_to_the_step_it_shows() {
        let (scratch, mut app) = window("crumbs-shortened");
        let deep = scratch.path.join("Bilder/eins/zwei/drei/vier/fünf");
        fs::create_dir_all(&deep).expect("a deep folder");
        app.go(&deep);
        app.finish_fixture_listing();
        // Wide enough for a few steps, and too narrow for all of them.
        let whole = crate::files::breadcrumbs(&app.directory).len();
        let toolbar = (640..2000)
            .step_by(20)
            .find_map(|width| {
                app.resized(width, 480);
                let toolbar = layout::compute(&app).toolbar;
                (3..whole)
                    .contains(&toolbar.crumbs.len())
                    .then_some(toolbar)
            })
            .expect("the bar shortens the trail");
        let crumbs = toolbar.crumbs;
        let (last, shown, _) = crumbs.last().cloned().expect("a trail");
        assert_eq!(shown, deep);
        assert_eq!(last.width, app.crumb_width("fünf"));
        assert!(last.right() <= toolbar.path.right());
        let step = crumbs.len() - 2;
        let parent = deep.parent().expect("a parent").to_path_buf();
        assert_eq!(crumbs[step].1, parent);
        app.activate(Target::Crumb(step), false);
        assert_eq!(app.directory, parent);
    }

    #[test]
    fn a_shortened_trail_says_that_steps_are_missing_and_pressing_there_edits_the_path() {
        let (scratch, mut app) = window("crumbs-left-out");
        app.resized(1100, 600);
        let toolbar = layout::compute(&app).toolbar;
        if toolbar.crumbs.len() == crate::files::breadcrumbs(&app.directory).len() {
            assert_eq!(toolbar.crumbs_left_out, None, "a whole trail says nothing");
        }
        let deep = scratch.path.join("Bilder/eins/zwei/drei/vier/fünf");
        fs::create_dir_all(&deep).expect("a deep folder");
        app.resized(640, 480);
        app.go(&deep);
        app.finish_fixture_listing();
        let layout = layout::compute(&app);
        let crumbs = &layout.toolbar.crumbs;
        let gap = layout.toolbar.crumbs_left_out.expect("steps are left out");
        assert_eq!(gap.x, crumbs[0].0.right(), "right after the first step");
        assert_eq!(crumbs[1].0.x, gap.right());
        assert!(crumbs.last().unwrap().0.right() <= layout.toolbar.path.right());

        let (x, y) = (f64::from(gap.centre_x()), f64::from(gap.centre_y()));
        assert_eq!(layout.target_at(x, y), Some(Target::PathField));
        let mut shell = crate::shell::test::TestWindow::open(
            seeddesk_app_ui::stall::SeedDeskComponent::from_id("crumbs-fixture").unwrap(),
            crate::shell::Window::new("Files", 640, 480),
            |_, _| TestShellBrowser(app),
        );
        let inside = |area: &seeddesk_ui::shown_text::Area| {
            (gap.x..gap.right()).contains(&area.x) && (gap.y..gap.bottom()).contains(&area.y)
        };
        assert!(shell
            .shown_lines()
            .iter()
            .any(|(text, area)| text == layout::CRUMBS_LEFT_OUT && inside(area)));
        shell.click(x, y);
        assert_eq!(shell.app().0.focus, Focus::Path);
        assert_eq!(shell.app().0.directory, deep);
        assert_eq!(shell.app().0.path.text(), deep.to_string_lossy());
    }

    /// What is typed is taken from the open folder, so the bar, the trail and
    /// Up go on naming the real place.
    #[test]
    fn a_relative_path_is_taken_from_the_open_folder() {
        let (scratch, mut app) = window("typed-relative");
        fs::create_dir_all(scratch.path.join("Bilder/eins")).unwrap();
        let take = |app: &mut App, typed: &str| {
            app.focus = Focus::Path;
            app.path.set(typed.to_owned());
            app.take_typed_path();
            app.finish_fixture_listing();
        };
        take(&mut app, "Bilder/eins");
        assert_eq!(app.directory, scratch.path.join("Bilder/eins"));
        assert_eq!(app.path.text(), app.directory.to_string_lossy());
        assert_eq!(
            layout::compute(&app).toolbar.crumbs.last().unwrap().1,
            app.directory
        );
        take(&mut app, "..");
        assert_eq!(app.directory, scratch.path.join("Bilder"));
        take(&mut app, "./eins/../../Bilder/./eins/");
        assert_eq!(app.directory, scratch.path.join("Bilder/eins"));
        app.go_up();
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path.join("Bilder"));

        let dotted = format!("{}/Bilder/../Bilder/eins", scratch.path.display());
        take(&mut app, &dotted);
        assert_eq!(app.directory, scratch.path.join("Bilder/eins"));

        // Nothing is there, and the window stays where it was.
        take(&mut app, "../missing");
        assert_eq!(app.directory, scratch.path.join("Bilder/eins"));
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));

        app.focus = Focus::Path;
        app.path.set("../eins".to_owned());
        assert_eq!(app.untaken_path(), None, "that is the folder shown");
        take(&mut app, crate::trash::VIEW);
        assert!(app.in_trash());
        app.path.set("Bilder".to_owned());
        app.take_typed_path();
        app.finish_fixture_listing();
        assert_eq!(app.directory, app.home.join("Bilder"));
    }

    #[test]
    fn restore_to_directory_takes_the_home_folders_short_name() {
        let (scratch, mut app) = window("restore-home");
        for (typed, wanted) in [
            ("~/Bilder", scratch.path.join("Bilder")),
            ("~", scratch.path.clone()),
        ] {
            app.dialog = Some(
                Dialog::new(
                    DialogKind::RestoreTo { items: Vec::new() },
                    "Restore",
                    "Where to?",
                )
                .with_field(Field::new(typed)),
            );
            app.take_requests();
            app.confirm_dialog();
            let Request::Restore { into, .. } = app.take_admitted_file_request() else {
                panic!("a restore was asked for");
            };
            assert_eq!(into, Some(wanted));
            let identity = app.pending_file_identity().unwrap();
            app.file_operation_event(identity, crate::worker::Event::Done(Outcome::default()));
        }
    }

    fn click_through_fields(app: &mut App, input: &mut crate::field_input::Input, x: f64, y: f64) {
        app.pointer_moved(x, y);
        if !input.press(app, x, y, false) {
            app.press();
            app.release(0);
            app.finish_fixture_listing();
        }
        input.release(app);
    }

    #[test]
    fn pressing_a_breadcrumb_goes_there_and_the_rest_of_the_bar_edits_the_path() {
        let (scratch, mut app) = window("crumb-press");
        app.resized(900, 600);
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        let inside = scratch.path.join("Bilder");
        assert_eq!(app.directory, inside);
        let mut input = crate::field_input::Input::new(crate::field_input::Clipboard::default());
        input.focus(&mut app, true);

        let crumbs = layout::compute(&app).toolbar.crumbs;
        let (step, path, _) = crumbs[crumbs.len() - 2].clone();
        click_through_fields(
            &mut app,
            &mut input,
            f64::from(step.x + step.width / 2),
            f64::from(step.centre_y()),
        );
        assert_eq!(app.directory, path, "the step it names was gone to");
        assert_eq!(path, scratch.path);
        assert_ne!(app.focus, Focus::Path, "and the trail stayed a trail");

        app.go(&inside);
        app.finish_fixture_listing();
        let toolbar = layout::compute(&app).toolbar;
        let (current, _, _) = toolbar.crumbs.last().cloned().expect("a trail");
        click_through_fields(
            &mut app,
            &mut input,
            f64::from(current.x + current.width / 2),
            f64::from(current.centre_y()),
        );
        assert_eq!(app.focus, Focus::Path);
        assert_eq!(app.directory, inside);

        app.focus = Focus::List;
        let bar = layout::compute(&app).toolbar.path;
        click_through_fields(
            &mut app,
            &mut input,
            f64::from(bar.right() - 3),
            f64::from(bar.centre_y()),
        );
        assert_eq!(app.focus, Focus::Path);
        assert_eq!(app.directory, inside);
    }

    #[test]
    fn a_place_in_the_sidebar_goes_there() {
        let (scratch, mut app) = window("places");
        assert_eq!(app.places[0].path, scratch.path);
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        app.activate(Target::Place(0), false);
        assert_eq!(app.directory, scratch.path);
    }

    #[test]
    fn a_locked_volume_asks_for_its_passphrase_and_then_asks_the_device_service() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("unlock");
        serve_disks(&mut app, Path::new("/media/seeddesk/Archiv"));
        app.take_requests();

        app.activate(Target::VolumeAction(0), false);
        let dialog = app.dialog.as_ref().expect("a passphrase dialog");
        assert_eq!(
            dialog.kind,
            DialogKind::Passphrase {
                device: String::new(),
                attachment: served_volume(0),
            }
        );
        assert!(
            dialog.field.as_ref().expect("a field").is_secret(),
            "a passphrase is never drawn"
        );

        app.confirm_dialog();
        assert!(app.dialog.is_some());
        assert!(app.take_requests().is_empty());

        app.type_text("open sesame");
        app.confirm_dialog();
        assert!(app.dialog.is_none());
        assert_eq!(app.busy.as_deref(), Some("Unlocking Test Disk (sda1)…"));
        assert_eq!(
            app.busy_device.as_deref(),
            Some("Test Disk (sda1)"),
            "and the row it is happening to knows it is happening"
        );
        assert!(app.spinning());
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(wire::Request::Unlock {
                volume: served_volume(0),
                passphrase: "open sesame".to_owned(),
                auto_lock_minutes: 0,
            })]
        );
    }
    #[test]
    fn an_open_volume_is_opened_and_then_locked_from_the_place_it_was_opened() {
        let (scratch, mut app) = window("open-and-lock");
        let mounted = scratch.path.join("Bilder");
        serve_disks(&mut app, &mounted);
        app.take_requests();

        app.activate(Target::Volume(1), false);
        assert_eq!(
            app.directory, mounted,
            "opening goes to where it is mounted"
        );

        app.activate(Target::VolumeSecondary(1), false);
        assert_eq!(
            app.directory, scratch.path,
            "and locking first leaves the volume being locked"
        );
        let asked: Vec<_> = device_work(&mut app)
            .into_iter()
            .filter(|request| matches!(request, Request::Device(_)))
            .collect();
        assert_eq!(
            asked,
            vec![Request::Device(
                crate::removable_devices_protocol::Request::Lock {
                    volume: served_volume(1),
                }
            )]
        );
    }

    #[test]
    fn the_volume_the_running_system_stands_on_refuses_to_be_locked() {
        let (_scratch, mut app) = window("lock-the-root");
        let mut reply = crate::test_support::device_service_reply(&[(
            "cryptroot",
            crate::removable_devices_protocol::VolumeState::UnlockedMounted,
            Some(Path::new("/")),
        )]);
        reply.snapshot.volumes[0].eligible = false;
        reply.snapshot.volumes[0].carries_the_system = true;
        app.removable_read(Ok(reply));
        app.take_requests();
        assert_eq!(app.volumes.len(), 1, "the disk it booted from is listed");

        app.activate(Target::VolumeSecondary(0), false);
        assert_eq!(
            device_work(&mut app),
            vec![],
            "no button draws here, and asking for one directly asks nothing \
             of the disk manager"
        );
        assert_eq!(app.busy, None, "and nothing is waited for");
        assert_eq!(
            app.directory, app.home,
            "nor is the window sent anywhere on the way to doing nothing"
        );
    }

    #[test]
    fn an_unmounted_volume_is_mounted_by_its_own_attachment() {
        let (_scratch, mut app) = window("mount");
        app.removable_read(Ok(crate::test_support::device_service_reply(&[(
            "STICK",
            crate::removable_devices_protocol::VolumeState::Idle,
            None,
        )])));
        app.take_requests();
        app.activate(Target::VolumeAction(0), false);
        assert_eq!(
            device_work(&mut app),
            vec![Request::Device(
                crate::removable_devices_protocol::Request::Mount {
                    volume: served_volume(0),
                }
            )]
        );
        assert!(app.busy.is_some());
    }

    #[test]
    fn a_created_item_waits_for_the_latest_listing_but_yields_to_navigation_and_selection() {
        for interrupted in [None, Some("selection"), Some("navigation"), Some("hover")] {
            let (scratch, mut app) = window("created-item-listing");
            let old = files::list(&scratch.path).unwrap();
            app.reload();
            let first = app.pending_listing_request.unwrap();
            app.begin_new_file();
            app.type_text("fresh.txt");
            app.confirm_dialog();
            assert!(!scratch.path.join("fresh.txt").exists());
            app.finish_fixture_creations();
            assert!(scratch.path.join("fresh.txt").is_file());
            assert!(
                app.listing_selection.is_some(),
                "the actual creation owns its target"
            );
            app.directory_listed(first, scratch.path.clone(), Ok(old));
            assert!(
                app.reading_directory(),
                "the coalesced refresh is still pending"
            );
            assert_ne!(app.selection().unwrap().name, "fresh.txt");
            match interrupted {
                Some("selection") => app.select(0),
                Some("navigation") => {
                    app.go(&scratch.path.join("Bilder"));
                    app.go(&scratch.path);
                }
                Some("hover") => {
                    let row = layout::table(&app).row(0);
                    app.pointer_moved(f64::from(row.x + 5), f64::from(row.y + 5));
                }
                None => {}
                _ => unreachable!(),
            }
            app.finish_fixture_listing();
            if interrupted == Some("hover") {
                assert_ne!(app.selection().unwrap().name, "fresh.txt");
                assert!(
                    app.listing_selection.is_some(),
                    "the protected rows retain the target"
                );
                app.pointer_left();
            }
            let selected = app.selection().unwrap().name.clone();
            if interrupted.is_none() || interrupted == Some("hover") {
                assert_eq!(selected, "fresh.txt");
            } else {
                assert_eq!(selected, "Bilder", "the later action owns the selection");
            }
            app.directory_listed(first, scratch.path.clone(), Err("late failure".into()));
            assert_eq!(app.selection().unwrap().name, selected);
            assert!(app.listing_selection.is_none());
        }

        for input in ["selection", "navigation", "dismissal", "worker-loss"] {
            let (scratch, mut app) = window("held-created-item");
            app.begin_new_file();
            app.type_text("fresh.txt");
            app.confirm_dialog();
            let identity = app.pending_file_identity().unwrap();
            let (commands, work) = std::sync::mpsc::channel();
            for request in app.take_requests() {
                if matches!(request, Request::FileOperation(_)) {
                    commands.send(request).unwrap();
                }
            }
            drop(commands);
            let (events, answers) = std::sync::mpsc::channel();
            crate::worker::run(&work, &move |event| events.send(event).is_ok());
            assert!(scratch.path.join("fresh.txt").is_file());
            let before = app.selection().unwrap().path.clone();
            assert!(!app.file_operation_event(
                identity + 1,
                crate::worker::Event::Done(Outcome::default())
            ));
            match input {
                "selection" => app.select(0),
                "navigation" => {
                    app.fixture_checks_inline = false;
                    let mut from = scratch.path.clone();
                    for destination in [scratch.path.join("Bilder"), scratch.path.clone()] {
                        app.go(&destination);
                        assert_eq!(app.directory, from, "each navigation reply is held");
                        let index = app
                            .requests
                            .iter()
                            .position(|request| {
                                matches!(request, Request::InspectNavigation { .. })
                            })
                            .expect("each leg owns an actual queued navigation check");
                        let check = app.requests.remove(index);
                        let identity = match &check {
                            Request::InspectNavigation { request, path } => {
                                assert_eq!(path, &destination);
                                *request
                            }
                            _ => unreachable!(),
                        };
                        let reply = crate::worker::check_answer(check).unwrap();
                        assert!(matches!(&reply, crate::worker::Event::NavigationInspected {
                            request, path, directory: Ok(true)
                        } if *request == identity && path == &destination));
                        assert!(app.worker_event(reply));
                        assert_eq!(app.directory, destination, "the matching reply arrives");
                        from = destination;
                    }
                }
                "dismissal" => app.cancel_dialog(),
                "worker-loss" => {
                    app.worker_stopped(crate::worker::WorkerSource::File);
                }
                _ => unreachable!(),
            }
            let mut completed = 0;
            for event in answers.try_iter() {
                let crate::worker::Event::FileOperation {
                    identity: answered,
                    event,
                } = event
                else {
                    panic!("creation carries its operation identity");
                };
                assert_eq!(answered, identity);
                if matches!(*event, crate::worker::Event::Done(_)) {
                    completed += 1;
                }
                assert_eq!(
                    app.file_operation_event(answered, *event),
                    input != "worker-loss"
                );
            }
            assert_eq!(completed, 1, "the actual worker completes exactly once");
            assert!(
                app.listing_selection.is_none(),
                "{input} retired the creation target"
            );
            if input == "worker-loss" {
                assert!(app
                    .dialog
                    .as_ref()
                    .unwrap()
                    .complaint
                    .as_ref()
                    .unwrap()
                    .contains("The result is not known"));
            }
            assert!(
                !app.requests
                    .iter()
                    .any(|request| matches!(request, Request::FileOperation(_))),
                "completion never replays the creation"
            );
            app.finish_fixture_listing();
            assert_eq!(
                app.selection().unwrap().path,
                before,
                "{input} owns the later selection"
            );
        }
    }

    #[test]
    fn unchanged_cursor_keys_retire_a_created_item_target_without_a_new_choice() {
        for (key, modifiers) in [
            (Key::Home, plain()),
            (Key::Up, plain()),
            (Key::Home, shift()),
            (Key::Up, shift()),
        ] {
            for (folder, name) in [(false, "fresh.txt"), (true, "newly-made")] {
                let (scratch, mut app) = window("unchanged-key-created-item");
                let old = files::list(&scratch.path).unwrap();
                app.reload();
                let first = app.pending_listing_request.unwrap();
                let path = scratch.path.join(name);
                if folder {
                    fs::create_dir(&path).unwrap();
                } else {
                    seeddesk_atomic_file::write(&path, "new").unwrap();
                }
                app.reload();
                app.select_named(name);
                app.directory_listed(first, scratch.path.clone(), Ok(old));
                assert!(app.reading_directory());
                assert_eq!(app.selected, Some(0));
                assert!(app.listing_selection.is_some());
                let before = app.selection().unwrap().name.clone();
                let choices = app.choices();
                let chosen = app.chosen_by_the_person;
                app.key(key, modifiers, None);
                assert!(app.listing_selection.is_none());
                assert_eq!(app.choices(), choices);
                assert_eq!(app.chosen_by_the_person, chosen);
                app.finish_fixture_listing();
                assert_eq!(
                    app.selection().unwrap().name,
                    before,
                    "a later key owns the selection when the created item arrives"
                );
            }
        }
    }

    #[test]
    fn a_new_folder_is_asked_about_and_then_made() {
        let (scratch, mut app) = window("new-folder");
        app.press_char(control(), "n");
        app.finish_fixture_listing();
        assert_eq!(
            app.dialog.as_ref().expect("a dialog").kind,
            DialogKind::NewFolder
        );
        app.type_text("Neuer Ordner");
        app.confirm_dialog();
        app.finish_fixture_listing();
        assert!(app.dialog.is_none());
        assert!(scratch.path.join("Neuer Ordner").is_dir());
        assert_eq!(app.selection().expect("a selection").name, "Neuer Ordner");
        assert_eq!(app.notice.tone(), Some(Tone::Success));
    }

    #[test]
    fn a_name_that_cannot_be_used_keeps_the_dialog_open_and_says_why() {
        let (_scratch, mut app) = window("new-folder-refused");
        app.press_char(control(), "n");
        app.finish_fixture_listing();
        app.type_text("a/b");
        app.confirm_dialog();
        let dialog = app.dialog.as_ref().expect("the dialog stayed");
        assert!(dialog
            .complaint
            .as_deref()
            .unwrap_or_default()
            .contains("slash"));
    }

    #[test]
    fn a_new_file_is_offered_by_a_button_and_by_a_key() {
        let (scratch, mut app) = window("new-file");
        app.activate(Target::NewFile, false);
        let dialog = app.dialog.as_ref().expect("a dialog");
        assert_eq!(dialog.kind, DialogKind::NewFile);
        assert_eq!(
            dialog.field.as_ref().expect("a field").text(),
            "New file.txt",
            "a name is suggested, already selected so typing replaces it"
        );
        app.type_text("Notizen.txt");
        app.confirm_dialog();
        app.finish_fixture_listing();
        assert!(scratch.path.join("Notizen.txt").is_file());
        assert_eq!(
            fs::read_to_string(scratch.path.join("Notizen.txt")).expect("read"),
            "",
            "and it is empty"
        );
        assert_eq!(app.selection().expect("a selection").name, "Notizen.txt");

        app.key(
            Key::Character,
            TextFieldModifiers {
                control: true,
                alt: true,
                ..Default::default()
            },
            Some("n"),
        );

        app.finish_fixture_listing();
        assert_eq!(
            app.dialog.as_ref().expect("a dialog").kind,
            DialogKind::NewFile
        );
    }

    #[test]
    fn a_new_folder_is_offered_by_a_button_too() {
        let (scratch, mut app) = window("new-folder-button");
        app.activate(Target::NewFolder, false);
        let dialog = app.dialog.as_ref().expect("a dialog");
        assert_eq!(dialog.kind, DialogKind::NewFolder);
        assert_eq!(
            dialog.field.as_ref().expect("a field").text(),
            "New directory"
        );
        app.type_text("Urlaub");
        app.confirm_dialog();
        app.finish_fixture_listing();
        assert!(scratch.path.join("Urlaub").is_dir());
    }

    #[test]
    fn creation_and_archive_buttons_are_where_a_click_reaches_them() {
        let (_scratch, app) = window("create-buttons");
        let layout = layout::compute(&app);
        for (rect, target) in [
            (layout.toolbar.rect(Target::NewFolder), Target::NewFolder),
            (layout.toolbar.rect(Target::NewFile), Target::NewFile),
            (layout.toolbar.rect(Target::Archive), Target::Archive),
        ] {
            assert!(!rect.is_empty());
            assert_eq!(
                layout.target_at(
                    f64::from(rect.x + rect.width / 2),
                    f64::from(rect.centre_y())
                ),
                Some(target)
            );
            assert!(rect.right() <= layout.toolbar.area.right());
        }
    }

    #[test]
    fn the_archive_button_gives_the_path_back_on_a_narrow_window() {
        let (_scratch, mut app) = window("archive-narrow");
        assert!(!layout::compute(&app)
            .toolbar
            .rect(Target::Archive)
            .is_empty());
        app.resized(
            i32::try_from(crate::theme::MINIMUM_WIDTH).expect("the minimum width"),
            640,
        );
        let layout = layout::compute(&app);
        assert!(layout.toolbar.rect(Target::Archive).is_empty());
        assert!(!layout.toolbar.path.is_empty());
    }

    #[test]
    fn a_selection_can_be_compressed_as_zip_or_seven_zip() {
        let (scratch, mut app) = window("compress-dialog");
        app.select(2);
        assert_eq!(app.archive_action(), Some(ArchiveAction::Compress));
        assert_eq!(app.archive_action_label(), "Compress");

        app.activate(Target::Archive, false);
        let dialog = app.dialog.as_ref().expect("a compression dialog");
        assert_eq!(
            dialog.kind,
            DialogKind::CreateArchive {
                paths: vec![scratch.path.join("notes.txt")]
            }
        );
        assert_eq!(dialog.field.as_ref().expect("a name").text(), "notes.zip");
        app.type_text("Notes.7z");
        app.confirm_dialog();
        assert_eq!(
            app.work_requests(),
            vec![Request::CreateArchive {
                from: vec![scratch.path.join("notes.txt")],
                destination: scratch.path.join("Notes.7z"),
            }]
        );
        assert_eq!(app.busy.as_deref(), Some("Compressing notes.txt…"));
    }

    #[test]
    fn opening_an_archive_offers_a_new_folder_and_then_extracts_there() {
        let (scratch, mut app) = window("extract-dialog");
        app.select(1);
        assert_eq!(app.archive_action(), Some(ArchiveAction::Extract));
        assert_eq!(app.archive_action_label(), "Extract");

        app.open_selection();
        assert!(
            app.work_requests().is_empty(),
            "opening asks before doing work"
        );
        let dialog = app.dialog.as_ref().expect("an extraction dialog");
        assert_eq!(
            dialog.kind,
            DialogKind::ExtractArchive {
                archive: scratch.path.join("archive.tar")
            }
        );
        assert_eq!(
            dialog.field.as_ref().expect("a folder name").text(),
            "archive"
        );
        app.type_text("Unpacked");
        app.confirm_dialog();
        assert_eq!(
            app.work_requests(),
            vec![Request::ExtractArchive {
                archive: scratch.path.join("archive.tar"),
                into: scratch.path.join("Unpacked"),
                password: None,
            }]
        );
        assert_eq!(app.busy.as_deref(), Some("Extracting archive.tar…"));
    }

    #[test]
    fn a_protected_archive_uses_a_secret_field_and_retries_the_same_destination() {
        let (scratch, mut app) = window("archive-password");
        let archive = scratch.path.join("private.zip");
        let into = scratch.path.join("private");
        app.ask_archive_password(archive.clone(), into.clone(), true);
        let dialog = app.dialog.as_ref().expect("a passphrase dialog");
        assert_eq!(
            dialog.kind,
            DialogKind::ArchivePassphrase {
                archive: archive.clone(),
                into: into.clone(),
            }
        );
        assert!(dialog.field.as_ref().expect("a secret field").is_secret());
        assert!(dialog
            .complaint
            .as_deref()
            .unwrap_or_default()
            .contains("did not open"));

        app.type_text("correct horse battery staple");
        app.confirm_dialog();
        assert_eq!(
            app.work_requests(),
            vec![Request::ExtractArchive {
                archive,
                into,
                password: Some("correct horse battery staple".to_owned()),
            }]
        );
    }

    #[test]
    fn space_measurements_keep_their_original_visit_and_failure_authority() {
        let (scratch, mut app) = window("space-visit-authority");
        let Request::SpaceMeasured { request: old, .. } = app.measure_space_request().unwrap()
        else {
            panic!("a stamped request");
        };
        app.go(&scratch.path.join("Bilder"));
        let Request::SpaceMeasured {
            request: middle, ..
        } = app.measure_space_request().unwrap()
        else {
            panic!("a stamped request");
        };
        app.go(&scratch.path);
        let Request::SpaceMeasured {
            request: current, ..
        } = app.measure_space_request().unwrap()
        else {
            panic!("a stamped request");
        };
        let measured = devices::Space {
            path: scratch.path.clone(),
            mount: "/".into(),
            total: 100,
            available: 40,
        };
        assert!(!app.worker_event(crate::worker::Event::SpaceMeasured {
            request: old,
            path: scratch.path.clone(),
            space: Some(measured.clone())
        }));
        assert!(
            app.space.is_none(),
            "returning to A cannot revive A's first measurement"
        );
        assert!(app.worker_event(crate::worker::Event::SpaceMeasured {
            request: current,
            path: scratch.path.clone(),
            space: Some(measured.clone())
        }));
        assert!(!app.worker_event(crate::worker::Event::SpaceMeasured {
            request: middle,
            path: scratch.path.join("Bilder"),
            space: None
        }));
        assert_eq!(app.space, Some(measured));
        let Request::SpaceMeasured { request, path } = app.measure_space_request().unwrap() else {
            panic!("a stamped request");
        };
        assert!(app.worker_event(crate::worker::Event::SpaceMeasured {
            request,
            path,
            space: None
        }));
        assert!(
            app.space.is_none(),
            "a current failure clears only its own measurement"
        );
    }

    #[test]
    fn how_full_the_disk_is_follows_the_folder_the_window_is_in() {
        let (scratch, mut app) = window("space");
        assert!(
            app.take_requests().is_empty(),
            "the opening question was already taken"
        );
        assert_eq!(app.space, None, "nothing is claimed before it is measured");

        let measured = devices::Space {
            path: scratch.path.clone(),
            mount: "/".to_owned(),
            total: 1_000_000_000_000,
            available: 250_000_000_000,
        };
        assert!(app.space_read(Some(measured.clone())));
        assert_eq!(app.space.as_ref().expect("a measurement").mount, "/");
        assert!(
            !app.space_read(Some(measured)),
            "and the same answer is not news"
        );

        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert_eq!(app.space, None);
        assert!(app.take_requests().iter().any(|request| matches!(request,
            Request::SpaceMeasured { path, .. } if path == &scratch.path.join("Bilder")
        )));
        assert!(!app.space_read(Some(devices::Space {
            path: scratch.path.clone(),
            mount: "/".to_owned(),
            total: 10,
            available: 5,
        })));
        assert_eq!(app.space, None, "a stale measurement is not shown");
    }

    fn row_middle(app: &App, index: usize) -> (f64, f64) {
        let (row, _) = layout::compute(app)
            .list
            .rows
            .iter()
            .find(|(_, shown)| *shown == index)
            .copied()
            .unwrap_or_else(|| panic!("row {index} is not on screen"));
        (f64::from(row.x + 40), f64::from(row.centre_y()))
    }

    #[test]
    fn a_drag_over_a_folder_lands_in_it_and_over_anything_else_lands_here() {
        let (scratch, mut app) = window("drop-target");
        assert!(app.drop_target().is_none());

        let (x, y) = row_middle(&app, 0);
        assert!(app.drag_moved(x, y));
        let target = app.drop_target().expect("a landing place").clone();
        assert_eq!(target.into, scratch.path.join("Bilder"));
        assert_eq!(target.name, "Bilder");
        assert_eq!(target.mark, Some(Target::Row(0)));

        let (x, y) = row_middle(&app, 1);
        assert!(app.drag_moved(x, y));
        let target = app.drop_target().expect("a landing place");
        assert_eq!(target.into, scratch.path);
        assert_eq!(target.mark, None, "the list itself is what is drawn");

        let toolbar = layout::compute(&app).toolbar;
        let (here, _, _) = toolbar.crumbs.last().expect("the open folder's step");
        assert!(app.drag_moved(f64::from(here.centre_x()), f64::from(here.centre_y())));
        assert!(app.drop_target().is_none());

        let places = layout::compute(&app).sidebar.places;
        let home = places.first().copied().expect("the home place");
        assert!(app.drag_moved(f64::from(home.x + 4), f64::from(home.centre_y())));
        let target = app.drop_target().expect("a landing place");
        assert_eq!(target.name, "Home");
        assert_eq!(target.mark, Some(Target::Place(0)));

        assert!(app.drag_left());
        assert!(app.drop_target().is_none());
        assert!(!app.drag_left(), "leaving twice is one leaving");
    }

    #[test]
    fn files_dropped_from_another_window_are_moved_into_the_folder_under_them() {
        let (scratch, mut app) = window("drop-move");
        let (x, y) = row_middle(&app, 0);
        app.drag_moved(x, y);
        assert!(app.drop_began(), "the folder under the pointer takes them");
        assert!(
            app.drop_target().is_none(),
            "and the drag is over the moment the button comes up"
        );

        let carried = vec![
            PathBuf::from("/somewhere/else/one.txt"),
            PathBuf::from("/somewhere/else/two.txt"),
        ];
        app.adopt_drop(carried.clone()).unwrap();
        assert_eq!(
            app.work_requests(),
            vec![Request::MoveMany {
                from: carried,
                into: scratch.path.join("Bilder"),
            }]
        );
        assert_eq!(app.busy.as_deref(), Some("Moving 2 items into Bilder…"));
        assert_eq!(
            app.busy_progress,
            Some(0),
            "a meter that is going to fill starts empty rather than absent"
        );
        assert!(!app.spinning(), "and the turning mark stays away");
    }

    #[test]
    fn a_drop_from_somewhere_that_only_offers_a_copy_copies() {
        let (scratch, mut app) = window("drop-copy");
        let (x, y) = row_middle(&app, 1);
        app.drag_moved(x, y);
        assert!(app.drag_action(DropAction::Copy));
        assert_eq!(app.drop_action(), DropAction::Copy);
        assert!(app.drop_began());

        let carried = vec![PathBuf::from("/somewhere/else/one.txt")];
        app.adopt_drop(carried.clone()).unwrap();
        assert_eq!(
            app.work_requests(),
            vec![Request::CopyMany {
                from: carried,
                into: scratch.path.clone(),
            }]
        );
        assert_eq!(
            app.busy,
            Some(format!(
                "Copying one.txt into {}…",
                files::display_name(&scratch.path)
            ))
        );
    }

    #[test]
    fn dropping_things_back_where_they_already_are_moves_nothing() {
        let (scratch, mut app) = window("drop-same-folder");
        let (x, y) = row_middle(&app, 1);
        app.drag_moved(x, y);
        assert!(app.drop_began());
        assert!(app
            .adopt_drop(vec![scratch.path.join("notes.txt")])
            .is_none());
        assert!(app.work_requests().is_empty());
        assert!(app.busy.is_none());
    }

    #[test]
    fn a_drop_nothing_was_standing_under_does_nothing() {
        let (_scratch, mut app) = window("drop-nowhere");
        assert!(!app.drop_began());
        assert!(app
            .adopt_drop(vec![PathBuf::from("/somewhere/else/one.txt")])
            .is_none());
        assert!(app.work_requests().is_empty());
        assert!(app.busy.is_none());
    }

    #[test]
    fn a_drop_that_could_not_be_read_says_so_and_does_nothing() {
        let (_scratch, mut app) = window("drop-unreadable");
        let (x, y) = row_middle(&app, 0);
        app.drag_moved(x, y);
        assert!(app.drop_began());
        app.drop_failed("What was dropped could not be read.");
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));
        assert!(app
            .adopt_drop(vec![PathBuf::from("/somewhere/else/one.txt")])
            .is_none());
        assert!(app.work_requests().is_empty());
        assert!(app.busy.is_none());
    }

    #[test]
    fn work_that_counts_itself_fills_a_meter_and_work_that_cannot_turns_a_mark() {
        let (scratch, mut app) = window("progress");
        app.select(1);
        app.open_selection();
        app.type_text("unpacked");
        app.confirm_dialog();
        assert_eq!(app.busy.as_deref(), Some("Extracting archive.tar…"));
        assert_eq!(app.busy_progress, Some(0));
        assert!(!app.spinning());

        assert!(app.progressed(42));
        assert_eq!(app.busy_progress, Some(42));
        assert!(!app.progressed(42), "the same percentage twice is not news");
        assert!(app.progressed(255), "and nothing is ever past the end");
        assert_eq!(app.busy_progress, Some(100));

        app.apply_finished(Outcome {
            open: Some(scratch.path.join("unpacked")),
            ..outcome("Extracted archive.tar.", false)
        });
        assert_eq!(app.busy_progress, None);
        assert!(
            !app.progressed(50),
            "a percentage that arrives after the work belongs to nothing"
        );
        assert_eq!(app.busy_progress, None);
    }

    #[test]
    fn a_volume_being_worked_on_turns_a_mark_until_it_is_done() {
        let (_scratch, mut app) = window("spinner");
        serve_disks(&mut app, Path::new("/media/seeddesk/Archiv"));
        app.take_requests();
        assert!(!app.spinning());

        app.activate(Target::VolumeAction(0), false);
        app.type_text("open sesame");
        app.confirm_dialog();
        assert!(app.spinning());
        assert_eq!(app.busy_device.as_deref(), Some("Test Disk (sda1)"));
        device_work(&mut app);

        let first = app.spinner_phase();
        app.advance_spinner();
        assert_ne!(app.spinner_phase(), first, "the mark turns");
        for _ in 0..1000 {
            let phase = app.spinner_phase();
            assert!((0.0..1.0).contains(&phase), "a turn is a turn: {phase}");
            app.advance_spinner();
        }

        answer_device(
            &mut app,
            Ok(crate::removable_devices_protocol::Reply {
                snapshot: crate::test_support::device_service_reply(&[]).snapshot,
                ..crate::removable_devices_protocol::Reply::default()
            }),
        );
        app.finish_fixture_listing();
        assert!(
            !app.spinning(),
            "and stops when there is nothing to wait for"
        );
        assert_eq!(app.busy_device, None);
    }

    #[test]
    fn inline_rename_selects_stems_and_cycles_through_extension_and_full_name() {
        let (scratch, mut app) = window("name-parts");
        scratch.write("Ärger.2026.tar.gz", "data");
        scratch.write(".gitignore", "data");
        fs::create_dir(scratch.join("Folder.2")).unwrap();
        app.show_hidden = true;
        app.reload();
        app.finish_fixture_listing();
        for (name, stem, suffix) in [
            ("Ärger.2026.tar.gz", "Ärger.2026", "tar.gz"),
            ("notes.txt", "notes", "txt"),
            (".gitignore", ".gitignore", ".gitignore"),
            ("Folder.2", "Folder.2", "Folder.2"),
        ] {
            app.select(app.row_index_of(name));
            for expected in [stem, suffix, name, stem] {
                app.press_key(Key::F2);
                assert_eq!(app.text_field().unwrap().field.selected(), expected);
            }
            app.press_char(control(), "a");
            assert_eq!(app.text_field().unwrap().field.selected(), name);
            app.press_key(Key::Escape);
            assert!(app.dialog.is_none());
        }
        assert!(app.work_requests().is_empty());
    }

    #[test]
    fn slow_name_click_edits_and_an_outside_click_submits_once() {
        let (scratch, mut app) = window("slow-name-click");
        let list = layout::compute(&app).list;
        let label = list.label(list.table.row(2));
        app.pointer_moved(f64::from(label.centre_x()), f64::from(label.centre_y()));
        for time in [1000, 1700] {
            app.press();
            app.release(time);
        }
        assert_eq!(app.text_field().unwrap().field.selected(), "notes");
        app.type_text("journal");
        app.pointer_moved(f64::from(label.centre_x()), f64::from(list.body.y));
        app.press();
        app.release(2100);
        assert_eq!(
            app.work_requests(),
            vec![Request::Rename {
                path: scratch.join("notes.txt"),
                name: "journal.txt".into(),
            }]
        );
    }

    #[test]
    fn a_second_click_long_after_the_first_still_edits_the_name() {
        let (_scratch, mut app) = window("slow-name-click-later");
        let list = layout::compute(&app).list;
        let label = list.label(list.table.row(2));
        app.pointer_moved(f64::from(label.centre_x()), f64::from(label.centre_y()));
        for time in [1000, 61_000] {
            app.press();
            app.release(time);
        }
        assert!(app.renaming());
    }

    #[test]
    fn f2_brings_a_chosen_name_scrolled_out_of_sight_back_to_edit_it() {
        let scratch = Directory::new("rename-scrolled-away");
        for index in 0..200 {
            scratch.write(format!("file-{index:03}"), "");
        }
        let mut app = fixture_app(&scratch.path);
        app.resized(700, 400);
        app.select(1);
        app.scroll_by(150);
        let path = scratch.path.join("file-001");
        assert!(layout::visible_name(&app, &path).is_none());
        app.press_key(Key::F2);
        assert_eq!(app.rename_path(), Some(path.as_path()));
        assert!(layout::visible_name(&app, &path).is_some());
        assert_eq!(app.text_field().unwrap().field.text(), "file-001");
    }

    #[test]
    fn neither_trash_nor_a_place_read_through_its_owner_is_measured() {
        let (_scratch, mut app) = window("space-unmeasured");
        assert!(app.measure_space_request().is_some());
        app.go(Path::new(crate::trash::VIEW));
        assert!(app.in_trash());
        assert!(app.measure_space_request().is_none());
        assert!(!app.has_request(|request| matches!(
            request,
            Request::Space { .. } | Request::SpaceMeasured { .. }
        )));
    }

    #[test]
    fn renaming_offers_the_current_name_and_queues_the_worker() {
        let (scratch, mut app) = window("rename");
        app.select(2);
        app.press_key(Key::F2);
        app.finish_fixture_listing();
        let field = app.text_field().unwrap().field;
        assert_eq!(field.text(), "notes.txt");
        assert_eq!(field.selected(), "notes");
        app.type_text("Notizen");
        app.confirm_dialog();
        assert!(
            scratch.path.join("notes.txt").exists(),
            "the UI does no filesystem mutation"
        );
        assert_eq!(
            app.work_requests(),
            vec![Request::Rename {
                path: scratch.path.join("notes.txt"),
                name: "Notizen.txt".into()
            }]
        );
    }

    fn finish_name_movement(app: &mut App) {
        let now = app.control_now();
        if let Some((_, guard)) = &mut app.name_controls {
            guard.expire(now + seeddesk_ui::appearance::TARGET_SETTLE);
        }
    }

    #[track_caller]
    fn name_failure(app: &mut App, identity: u64, reason: &str) {
        assert!(
            app.file_operation_event(identity, crate::worker::Event::Done(outcome(reason, true)))
        );
    }

    #[test]
    fn a_rename_without_undo_closes_its_box_and_says_so_briefly() {
        let (_scratch, mut app) = window("rename-brief-note");
        app.select(2);
        app.begin_rename();
        app.type_text("kept");
        app.confirm_dialog();
        let identity = app.pending_file_identity().unwrap();
        let now = std::time::Instant::now();
        app.set_control_clock_for_test(now);
        assert!(app.file_operation_event(
            identity,
            crate::worker::Event::Done(Outcome {
                brief: true,
                ..Outcome::localized(
                    crate::explorer_locale::Presented::with_detail(
                        crate::explorer_locale::owned("undo.unavailable.detail", &[]),
                        "/somewhere/kept.txt\nThe item changed while it was moving.".into(),
                    ),
                    false,
                    None,
                    None,
                )
            })
        ));
        app.finish_fixture_listing();
        assert!(
            app.dialog.is_none(),
            "the rename happened; nothing asks for attention"
        );
        assert_eq!(app.notice.tone(), Some(crate::status_line::Tone::Quiet));
        assert!(app.notice.text().contains("Undo is unavailable"));
        assert_eq!(app.status_wait(now), Some(crate::app::BRIEF_NOTICE));
        assert!(!app.expire_status_controls(now + crate::app::BRIEF_NOTICE / 2));
        let gone = now + crate::app::BRIEF_NOTICE + std::time::Duration::from_millis(1);
        assert!(app.expire_status_controls(gone));
        assert!(app.notice.is_empty());
        assert_eq!(app.status_wait(gone), None);
    }

    #[test]
    fn name_corrections_and_delivered_pastes_reach_the_field_during_its_pointer_guard() {
        let (_scratch, mut app) = window("name-key-inside-guard");
        app.begin_new_file();
        app.type_text("retry.txt");
        app.confirm_dialog();
        let identity = app.pending_file_identity().unwrap();
        let now = std::time::Instant::now();
        app.set_control_clock_for_test(now);
        name_failure(&mut app, identity, "The drive refused this name.");
        app.finish_fixture_listing();
        assert!(!app.dialog_control_enabled(Target::DialogField));
        assert!(!app.spinning());
        assert_eq!(
            app.status_wait(now),
            Some(seeddesk_ui::appearance::TARGET_SETTLE)
        );
        assert!(app.text_field_mut().is_some());
        app.dialog
            .as_mut()
            .unwrap()
            .field
            .as_mut()
            .unwrap()
            .select_all();
        app.type_text("corrected");
        assert_eq!(
            app.window_key(Key::Character, control(), Some("v")).1,
            Some(WindowClipboard::Wanted)
        );
        assert!(app.paste_from_window(".txt"));
        assert_eq!(
            app.dialog.as_ref().unwrap().field.as_ref().unwrap().text(),
            "corrected.txt"
        );
        let answers = layout::guarded_dialog_answers(&app);
        assert!(answers.iter().all(|answer| !answer.enabled));
        assert!(app.expire_status_controls(now + seeddesk_ui::appearance::TARGET_SETTLE));
        assert!(layout::guarded_dialog_answers(&app)
            .iter()
            .all(|answer| answer.enabled));
        assert_eq!(
            app.status_wait(now + seeddesk_ui::appearance::TARGET_SETTLE),
            None
        );
        app.confirm_dialog();
        assert!(app.dialog.as_ref().unwrap().busy());
        let field = layout::compute(&app).dialog.unwrap().field;
        let payload = crate::inspect::payload(
            &app,
            f64::from(field.centre_x()),
            f64::from(field.centre_y()),
        )
        .unwrap();
        assert!(payload
            .nodes
            .iter()
            .any(|node| node.label == "corrected.txt" && !node.interactive));
    }

    #[test]
    fn a_failed_rename_keeps_its_name_selection_and_original_source_for_retry() {
        let (scratch, mut app) = window("rename-retry");
        app.select(2);
        app.begin_rename();
        app.press_char(control(), "a");
        app.type_text("archive.tar");
        let dialog = app.dialog.as_mut().unwrap();
        dialog.field.as_mut().unwrap().place_caret(2, false);
        dialog.field.as_mut().unwrap().place_caret(5, true);
        let owner = dialog.identity;
        let field = dialog.field.clone();
        app.confirm_dialog();
        let first = app.pending_file_identity().unwrap();
        assert!(app.dialog.as_ref().unwrap().busy());
        assert_eq!(app.dialog.as_ref().unwrap().field, field);
        assert!(
            !layout::dialog_answers(app.dialog.as_ref().unwrap())
                [app.dialog.as_ref().unwrap().confirm_index().unwrap()]
            .enabled
        );
        assert!(app.text_field_mut().is_none());
        app.type_text("discarded");
        app.confirm_dialog();
        assert_eq!(
            app.work_requests(),
            vec![Request::Rename {
                path: scratch.path.join("notes.txt"),
                name: "archive.tar".into(),
            }]
        );
        assert!(
            !app.file_operation_event(first + 1, crate::worker::Event::Done(Outcome::default()))
        );
        let reason = files::rename(&scratch.path.join("notes.txt"), "archive.tar").unwrap_err();
        let now = std::time::Instant::now();
        app.set_control_clock_for_test(now);
        name_failure(&mut app, first, &reason);
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.identity, owner);
        assert_eq!(dialog.field, field);
        assert_eq!(dialog.complaint.as_deref(), Some(reason.as_str()));
        assert!(!dialog.busy());
        assert!(scratch.path.join("notes.txt").is_file());
        assert!(scratch.path.join("archive.tar").is_file());
        assert!(app.dialog_control_enabled(Target::DialogField));
        assert!(app.name_controls.is_none());
        app.dialog
            .as_mut()
            .unwrap()
            .field
            .as_mut()
            .unwrap()
            .select_all();
        app.type_text("new.txt");
        app.confirm_dialog();
        let retry = app.pending_file_identity().unwrap();
        assert_ne!(first, retry);
        assert_eq!(
            app.work_requests(),
            vec![Request::Rename {
                path: scratch.path.join("notes.txt"),
                name: "new.txt".into(),
            }]
        );
        files::rename(&scratch.path.join("notes.txt"), "new.txt").unwrap();
        assert!(app.file_operation_event(retry, crate::worker::Event::Done(Outcome::default())));
        assert!(app.dialog.is_none());
        assert!(scratch.path.join("new.txt").is_file());
        app.finish_fixture_listing();
        assert_eq!(
            app.chosen_selection().unwrap().path,
            scratch.join("new.txt")
        );
    }

    #[test]
    fn remote_create_retries_in_the_submitted_directory_and_keeps_its_field() {
        for folder in [false, true] {
            let (_scratch, mut app) = window("create-retry");
            let directory = PathBuf::from("/run/seeddesk-filesystems/original");
            app.directory = directory.clone();
            if folder {
                app.begin_new_folder();
            } else {
                app.begin_new_file();
            }
            app.type_text("proposed");
            let field = app.dialog.as_ref().unwrap().field.clone();
            app.confirm_dialog();
            let first = app.pending_file_identity().unwrap();
            assert_eq!(
                app.work_requests(),
                vec![Request::Create {
                    directory: directory.clone(),
                    name: "proposed".into(),
                    folder,
                }]
            );
            app.directory = PathBuf::from("/run/seeddesk-filesystems/elsewhere");
            name_failure(&mut app, first, "The folder is unavailable.");
            assert_eq!(app.dialog.as_ref().unwrap().field, field);
            let refresh = app.work_requests();
            assert!(
                matches!(refresh.as_slice(), [Request::ListDirectory { path, .. }] if path == &app.directory),
                "failure refreshes the current view without creating anything: {refresh:?}"
            );
            finish_name_movement(&mut app);
            app.confirm_dialog();
            assert_eq!(
                app.work_requests(),
                vec![Request::Create {
                    directory,
                    name: "proposed".into(),
                    folder,
                }]
            );
        }
    }

    #[test]
    fn name_admission_and_send_refusals_keep_the_edit_without_replay() {
        for unavailable in [false, true] {
            let (_scratch, mut app) = window("rename-admission");
            app.select(2);
            app.begin_rename();
            app.type_text("proposed");
            let field = app.dialog.as_ref().unwrap().field.clone();
            if unavailable {
                app.worker_available = false;
            } else {
                app.pending_work = Some(PendingWork::File(next_foreground_identity()));
            }
            app.confirm_dialog();
            assert_eq!(app.dialog.as_ref().unwrap().field, field);
            assert!(app.dialog.as_ref().unwrap().complaint.is_some());
            assert!(app.take_requests().is_empty());
        }
        let (_scratch, mut app) = window("rename-send");
        app.select(2);
        app.begin_rename();
        app.type_text("proposed");
        let field = app.dialog.as_ref().unwrap().field.clone();
        app.confirm_dialog();
        let request = app.take_requests().pop().unwrap();
        assert!(app.file_operation_send_failed(&request));
        assert_eq!(app.dialog.as_ref().unwrap().field, field);
        assert!(!app.dialog.as_ref().unwrap().busy());
        assert!(app
            .dialog
            .as_ref()
            .unwrap()
            .complaint
            .as_ref()
            .unwrap()
            .contains("disk worker"));
        assert!(app.take_requests().is_empty());
    }

    #[test]
    fn a_name_result_never_resurrects_a_dismissed_or_replaced_dialog() {
        for replacement in [false, true] {
            for failed in [false, true] {
                let (_scratch, mut app) = window("rename-dialog-lifetime");
                app.select(2);
                app.begin_rename();
                app.type_text("proposed");
                app.confirm_dialog();
                let first = app.pending_file_identity().unwrap();
                app.take_requests();
                app.press_key(Key::Escape);
                if replacement {
                    app.dialog = Some(Dialog::new(
                        DialogKind::Preview,
                        "Other prompt",
                        "Keep this.",
                    ));
                }
                let newer = app.dialog.clone();
                assert!(app.file_operation_event(
                    first,
                    crate::worker::Event::Done(outcome("Result", failed))
                ));
                if replacement || !failed {
                    assert_eq!(app.dialog, newer);
                } else {
                    assert_eq!(app.dialog.as_ref().unwrap().kind, DialogKind::Notice);
                }
                assert!(!app
                    .take_requests()
                    .iter()
                    .any(|request| matches!(request, Request::FileOperation(_))));
            }
        }
    }

    #[test]
    fn a_lost_name_worker_keeps_the_edit_and_reports_an_uncertain_result() {
        let (_scratch, mut app) = window("rename-lost-worker");
        app.select(2);
        app.begin_rename();
        app.type_text("proposed");
        let field = app.dialog.as_ref().unwrap().field.clone();
        app.confirm_dialog();
        let first = app.pending_file_identity().unwrap();
        app.take_requests();
        assert!(app.worker_stopped(crate::worker::WorkerSource::File));
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.field, field);
        assert!(!dialog.busy());
        assert_eq!(dialog.complaint.as_deref(), Some("The result is not known because the file helper stopped. Check the folder before trying again."));
        assert!(!app.file_operation_event(first, crate::worker::Event::Done(Outcome::default())));
        assert!(app.take_requests().is_empty());
    }

    #[test]
    fn deleting_asks_first_and_explains_recovery() {
        let (scratch, mut app) = window("delete");
        app.select(2);
        app.press_key(Key::Delete);
        app.finish_fixture_listing();
        let dialog = app.dialog.as_ref().expect("a confirmation");
        assert_eq!(
            dialog.kind,
            DialogKind::ConfirmDelete {
                paths: vec![scratch.path.join("notes.txt")]
            }
        );
        assert!(!dialog.danger, "ordinary deletion is recoverable");
        assert!(dialog.message.contains("Undo"));
        assert!(
            scratch.path.join("notes.txt").exists(),
            "and nothing has happened yet"
        );

        app.confirm_dialog();
        assert_eq!(
            app.work_requests(),
            vec![Request::Delete {
                path: scratch.path.join("notes.txt")
            }]
        );
    }

    #[test]
    fn deleting_a_selection_names_and_queues_the_whole_selection() {
        let (scratch, mut app) = window("delete-selection");
        app.press_char(control(), "a");
        app.finish_fixture_listing();
        app.press_key(Key::Delete);
        app.finish_fixture_listing();
        let paths = vec![
            scratch.path.join("Bilder"),
            scratch.path.join("archive.tar"),
            scratch.path.join("notes.txt"),
        ];
        let dialog = app.dialog.as_ref().expect("a confirmation");
        assert_eq!(
            dialog.kind,
            DialogKind::ConfirmDelete {
                paths: paths.clone()
            }
        );
        assert_eq!(dialog.title, "Move 3 items to Trash?");
        assert!(dialog.message.contains("kept in Trash"));

        app.confirm_dialog();
        assert_eq!(app.work_requests(), vec![Request::DeleteMany { paths }]);
    }

    #[test]
    fn acting_on_the_trash_before_its_list_arrives_names_the_wait() {
        let f = crate::trash::tests::Fixture::new("trash-loading");
        let source = f.root.join("a file");
        seeddesk_atomic_file::write(&source, b"kept").unwrap();
        let item = f.put(&source).unwrap();
        let (_scratch, mut app) = window("trash-loading-window");
        app.go(Path::new(crate::trash::VIEW));
        app.finish_fixture_listing();
        assert!(app.work_requests().contains(&Request::TrashList {
            request: app.pending_listing_request.unwrap(),
        }));
        assert_eq!(app.row_count(), 0, "nothing is listed yet");

        for action in [
            ContextMenuAction::Restore,
            ContextMenuAction::RestoreTo,
            ContextMenuAction::PermanentDelete,
            ContextMenuAction::EmptyTrash,
        ] {
            app.notice.clear();
            app.activate(Target::ContextMenu(action), false);
            assert!(
                app.notice.text().contains("Still reading Trash"),
                "{action:?} said {:?}",
                app.notice.text()
            );
            assert!(app.dialog.is_none(), "{action:?} asked a question anyway");
        }

        app.apply_trash_listing(crate::trash::Listing {
            items: vec![item],
            failures: vec![],
            ..crate::trash::Listing::default()
        });
        assert_eq!(app.row_count(), 1);
        assert_eq!(app.selection_count(), 1, "the arrived list has a choice");
        app.activate(Target::ContextMenu(ContextMenuAction::Restore), false);
        assert!(
            app.work_requests()
                .iter()
                .any(|request| matches!(request, Request::Restore { .. })),
            "Restore reaches the worker once the list is here"
        );
    }

    #[test]
    fn selected_trash_is_empty_or_keeps_listing_order_for_noncontiguous_rows() {
        let fixture = crate::trash::tests::Fixture::new("trash-selection-order");
        let mut items = Vec::new();
        for name in ["c", "b", "a"] {
            let path = fixture.root.join(name);
            seeddesk_atomic_file::write(&path, name).unwrap();
            items.push(fixture.put(&path).unwrap());
        }
        let (_scratch, mut app) = window("trash-selection-order-window");
        app.go(Path::new(crate::trash::VIEW));
        app.finish_fixture_listing();
        app.apply_trash_listing(crate::trash::Listing {
            items: items.clone(),
            failures: Vec::new(),
            ..crate::trash::Listing::default()
        });
        app.clear_selection();
        assert!(app.selected_trash().is_empty());
        app.selected_rows = std::collections::BTreeSet::from([0, 2]);
        assert_eq!(app.selected_trash(), [items[0].clone(), items[2].clone()]);
    }

    #[test]
    fn a_partial_trash_refresh_keeps_only_the_unreadable_store_available() {
        let a = crate::trash::tests::Fixture::new("trash-partial-store-a");
        let b = crate::trash::tests::Fixture::new("trash-partial-store-b");
        let first = a.root.join("first");
        let second = b.root.join("second");
        seeddesk_atomic_file::write(&first, "first").unwrap();
        seeddesk_atomic_file::write(&second, "second").unwrap();
        let first = a.put(&first).unwrap();
        let second = b.put(&second).unwrap();
        let (_scratch, mut app) = window("trash-partial-window");
        app.go(Path::new(crate::trash::VIEW));
        app.apply_trash_listing(crate::trash::Listing {
            items: vec![first.clone(), second.clone()],
            ..Default::default()
        });
        app.apply_trash_listing(crate::trash::Listing {
            items: b.list(),
            failures: vec!["store A is offline".into()],
            unreadable: vec![crate::trash::UnreadableLocation::Below(a.root.clone())],
            ..Default::default()
        });
        assert_eq!(app.row_names(), ["first", "second"]);
        for index in 0..app.row_count() {
            assert!(app.file_row_available(index));
        }
        assert!(app.trash_items.contains(&first) && app.trash_items.contains(&second));
        assert_eq!(
            app.notice.text(),
            "Trash listing incomplete.\n1 Trash location could not be read.\nstore A is offline"
        );
        app.apply_trash_listing(crate::trash::Listing {
            items: b.list(),
            ..Default::default()
        });
        assert_eq!(
            app.row_names(),
            ["second"],
            "a readable empty store replaces its retained rows"
        );
    }

    #[test]
    fn an_unreadable_trash_item_opens_for_inspection_but_is_never_restored_or_emptied() {
        let f = crate::trash::tests::Fixture::new("trash-read-only");
        let mut sources = Vec::new();
        for name in ["healthy", "unread"] {
            let path = f.root.join(name);
            seeddesk_atomic_file::write(&path, name).unwrap();
            f.put(&path).unwrap();
            sources.push(path);
        }
        let (_scratch, mut app) = window("trash-read-only-window");
        app.go(Path::new(crate::trash::VIEW));
        app.apply_trash_listing(f.listing_failing("unread"));
        let mut listed = app.row_names();
        listed.sort();
        assert_eq!(
            listed,
            ["healthy", "unread"],
            "the healthy item is not hidden"
        );
        let row = (0..app.row_count())
            .find(|index| app.row(*index).unwrap().name == "unread")
            .unwrap();
        let entry = app.row(row).unwrap().clone();
        assert!(app.file_row_available(row), "the row is current, not stale");
        assert!(app.trash_entry_read_only(&entry));
        assert_eq!(
            app.entry_size(&entry).as_deref(),
            Some(crate::explorer_locale::text("Details unreadable")),
            "an unknown size is never shown as nothing"
        );
        let healthy = app.rows().find(|entry| entry.name == "healthy").unwrap();
        assert!(!app.trash_entry_read_only(healthy));

        app.select(row);
        app.open_selection();
        let message = &app.dialog.as_ref().expect("its details still open").message;
        assert!(
            message.contains(&sources[1].display().to_string()),
            "{message}"
        );
        app.cancel_dialog();

        for action in [
            ContextMenuAction::Restore,
            ContextMenuAction::RestoreTo,
            ContextMenuAction::PermanentDelete,
        ] {
            assert!(
                !app.context_commands()
                    .commands
                    .iter()
                    .find(|c| c.action == action)
                    .unwrap()
                    .enabled,
                "{action:?}"
            );
            assert!(
                !app.command_table()
                    .commands
                    .iter()
                    .find(|c| c.action == action as u32)
                    .unwrap()
                    .enabled,
                "{action:?}"
            );
            app.take_requests();
            app.notice.clear();
            app.activate(Target::ContextMenu(action), false);
            assert!(app.take_requests().is_empty(), "{action:?}");
            assert!(app.dialog.is_none(), "{action:?}");
            assert!(
                app.notice.text().contains("could not be read"),
                "{action:?} said {:?}",
                app.notice.text()
            );
        }
        let healthy = (0..app.row_count())
            .find(|index| app.row(*index).unwrap().name == "healthy")
            .unwrap();
        app.select(healthy);
        assert!(
            app.context_commands()
                .commands
                .iter()
                .find(|c| c.action == ContextMenuAction::Restore)
                .unwrap()
                .enabled,
            "the healthy item beside it is still restorable"
        );

        app.activate(Target::ContextMenu(ContextMenuAction::EmptyTrash), false);
        let dialog = app.dialog.as_ref().expect("Empty Trash asks first");
        let DialogKind::ConfirmPermanent { items, .. } = &dialog.kind else {
            panic!("{:?}", dialog.kind);
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].entry.name, "healthy");
        assert!(items[0].can_modify());
        assert!(
            dialog
                .message
                .contains("1 item whose details could not be read stays in Trash."),
            "{}",
            dialog.message
        );
        app.confirm_dialog();
        let request = app
            .work_requests()
            .into_iter()
            .find(|r| matches!(r, Request::PurgeTrash { .. }))
            .unwrap();
        let Request::PurgeTrash { items } = &request else {
            unreachable!()
        };
        assert_eq!(items.len(), 1);
        assert!(items[0].can_modify());
        let mut history = crate::recovery::History::default();
        assert!(!crate::worker::perform_with_history(request, &mut history, &mut |_| {}).failed);
        let left = f.list();
        assert_eq!(left.len(), 1);
        assert_eq!(
            left[0].entry.name, "unread",
            "the unreadable item stays in Trash"
        );
    }

    #[test]
    fn a_trash_menu_never_substitutes_a_survivor_for_its_vanished_item() {
        for action in [
            ContextMenuAction::Restore,
            ContextMenuAction::RestoreTo,
            ContextMenuAction::PermanentDelete,
        ] {
            let fixture = crate::trash::tests::Fixture::new("trash-menu-identity");
            let mut items = Vec::new();
            for name in ["a", "b"] {
                let path = fixture.root.join(name);
                seeddesk_atomic_file::write(&path, name).unwrap();
                items.push(fixture.put(&path).unwrap());
            }
            let (_scratch, mut app) = window("trash-menu-identity-window");
            app.go(Path::new(crate::trash::VIEW));
            app.apply_trash_listing(crate::trash::Listing {
                items: items.clone(),
                ..Default::default()
            });
            let old = app.entries.clone();
            let (area, _) = layout::compute(&app).list.rows[0];
            app.pointer_moved(f64::from(area.x + 40), f64::from(area.centre_y()));
            app.secondary_press();
            assert_eq!(app.trash_menu_items, Some(vec![items[0].clone()]));
            crate::trash::purge(&items[0]).unwrap();
            app.pointer_left();
            app.apply_trash_listing(crate::trash::Listing {
                items: vec![items[1].clone()],
                ..Default::default()
            });
            assert_eq!(app.entries, old);
            assert!(!app.file_row_available(0));
            assert!(!app.trash_menu_available());
            assert!(
                !app.context_commands()
                    .commands
                    .iter()
                    .find(|c| c.action == action)
                    .unwrap()
                    .enabled
            );
            app.take_requests();
            app.activate(Target::ContextMenu(action), false);
            assert!(app.take_requests().is_empty());
            assert!(app.dialog.is_none());
            assert!(
                app.context_menu.is_some(),
                "the menu is explained, rather than replaced"
            );
            assert!(app.notice.text().contains("chosen Trash items changed"));
            app.context_menu_key(Key::Escape, plain());
            assert_eq!(app.row_names(), ["b"]);
            assert!(app.trash_menu_items.is_none());
        }
    }

    #[test]
    fn trash_actions_menu_captures_the_whole_selection_for_every_item_action() {
        for action in [
            ContextMenuAction::Restore,
            ContextMenuAction::RestoreTo,
            ContextMenuAction::PermanentDelete,
        ] {
            let fixture = crate::trash::tests::Fixture::new("trash-menu-multiple");
            let mut items = Vec::new();
            for name in ["a", "b", "c"] {
                let path = fixture.root.join(name);
                seeddesk_atomic_file::write(&path, name).unwrap();
                items.push(fixture.put(&path).unwrap());
            }
            let (_scratch, mut app) = window("trash-menu-multiple-window");
            app.go(Path::new(crate::trash::VIEW));
            app.apply_trash_listing(crate::trash::Listing {
                items: items.clone(),
                ..Default::default()
            });
            app.selected_rows = std::collections::BTreeSet::from([0, 1]);
            app.activate(Target::Actions, false);
            app.select(2);
            app.take_requests();
            app.activate(Target::ContextMenu(action), false);
            let chosen = items[..2].to_vec();
            match action {
                ContextMenuAction::Restore => {
                    assert!(app.work_requests().contains(&Request::Restore {
                        items: chosen,
                        into: None
                    }))
                }
                ContextMenuAction::RestoreTo => assert_eq!(
                    app.dialog.as_ref().unwrap().kind,
                    DialogKind::RestoreTo { items: chosen }
                ),
                _ => assert!(
                    matches!(&app.dialog.as_ref().unwrap().kind, DialogKind::ConfirmPermanent { items, .. } if items == &chosen)
                ),
            }
        }
    }

    #[test]
    fn trash_hover_and_press_defer_only_the_latest_listing_and_navigation_discards_it() {
        let fixture = crate::trash::tests::Fixture::new("trash-held-latest");
        let mut items = Vec::new();
        for name in ["a", "b", "c"] {
            let path = fixture.root.join(name);
            seeddesk_atomic_file::write(&path, name).unwrap();
            items.push(fixture.put(&path).unwrap());
        }
        let (scratch, mut app) = window("trash-held-latest-window");
        app.go(Path::new(crate::trash::VIEW));
        app.apply_trash_listing(crate::trash::Listing {
            items: items.clone(),
            ..Default::default()
        });
        let (area, _) = layout::compute(&app).list.rows[0];
        app.pointer_moved(f64::from(area.x + 40), f64::from(area.centre_y()));
        app.press();
        for current in [&items[1..], &items[2..]] {
            app.apply_trash_listing(crate::trash::Listing {
                items: current.to_vec(),
                ..Default::default()
            });
            assert_eq!(app.row_names(), ["a", "b", "c"]);
        }
        app.release(100);
        assert_eq!(app.row_names(), ["a", "b", "c"], "hover still protects it");
        app.pointer_left();
        assert_eq!(app.row_names(), ["c"]);
        app.activate(Target::Actions, false);
        app.apply_trash_listing(crate::trash::Listing::default());
        app.go(&scratch.path);
        assert!(app.context_menu.is_none());
        assert!(app.stable_trash.pending().is_none());
        assert!(app.trash_menu_items.is_none());
    }

    #[test]
    fn trash_actions_restore_and_empty_the_real_storage_through_the_worker() {
        let f = crate::trash::tests::Fixture::new("ui-trash");
        let source = f.root.join("a file");
        seeddesk_atomic_file::write(&source, b"kept").unwrap();
        let (_scratch, mut app) = window("ui-trash-window");
        let item = f.put(&source).unwrap();
        app.go(Path::new(crate::trash::VIEW));
        app.finish_fixture_listing();
        assert!(app.work_requests().contains(&Request::TrashList {
            request: app.pending_listing_request.unwrap(),
        }));
        app.apply_trash_listing(crate::trash::Listing {
            items: vec![item],
            failures: vec![],
            ..crate::trash::Listing::default()
        });
        assert_eq!(app.row_count(), 1);
        assert_eq!(app.row(0).unwrap().name, "a file");
        app.open_selection();
        assert!(app
            .dialog
            .as_ref()
            .unwrap()
            .message
            .contains(&source.display().to_string()));
        app.cancel_dialog();
        app.activate(Target::Actions, false);
        let menu = layout::compute(&app).context_menu.unwrap();
        let (rect, _, _) = menu
            .choices()
            .into_iter()
            .find(|(_, a, _)| *a == ContextMenuAction::Restore)
            .unwrap();
        let target = layout::compute(&app)
            .target_at(
                f64::from(rect.x + rect.width / 2),
                f64::from(rect.centre_y()),
            )
            .unwrap();
        app.activate(target, false);
        let requests = app.work_requests();
        assert_eq!(requests.len(), 1);
        let mut history = crate::recovery::History::default();
        let outcome = crate::worker::perform_with_history(
            requests.into_iter().next().unwrap(),
            &mut history,
            &mut |_| {},
        );
        assert!(!outcome.failed, "{}", outcome.message);
        app.apply_finished(outcome);
        assert_eq!(fs::read(&source).unwrap(), b"kept");
        let item = f.put(&source).unwrap();
        app.apply_trash_listing(crate::trash::Listing {
            items: vec![item],
            failures: vec![],
            ..crate::trash::Listing::default()
        });
        app.activate(Target::ContextMenu(ContextMenuAction::EmptyTrash), false);
        assert!(app.dialog.as_ref().unwrap().danger);
        assert!(app
            .dialog
            .as_ref()
            .unwrap()
            .message
            .contains("cannot be undone"));
        app.cancel_dialog();
        assert_eq!(f.list().len(), 1);
        app.activate(Target::ContextMenu(ContextMenuAction::EmptyTrash), false);
        app.confirm_dialog();
        let request = app
            .work_requests()
            .into_iter()
            .find(|r| matches!(r, Request::PurgeTrash { .. }))
            .unwrap();
        assert!(!crate::worker::perform_with_history(request, &mut history, &mut |_| {}).failed);
        assert!(f.list().is_empty());
    }

    #[test]
    fn long_failure_details_scroll_without_hiding_the_close_button() {
        let (_scratch, mut app) = window("long-recovery-detail");
        app.resized(640, 320);
        app.busy = Some("Restoring…".into());
        app.apply_finished(outcome(
            (0..80)
                .map(|n| format!("Detail line {n}\n"))
                .collect::<String>(),
            true,
        ));
        let first = layout::compute(&app).dialog.unwrap().frame;
        assert!(first
            .buttons
            .iter()
            .all(|b| !b.is_empty() && b.bottom() <= app.height));
        app.press_key(Key::PageDown);
        app.finish_fixture_listing();
        let later = layout::compute(&app).dialog.unwrap().frame;
        assert_ne!(first.lines, later.lines);
        app.scroll_by(10000);
        let last = layout::compute(&app).dialog.unwrap().frame;
        assert!(last
            .lines
            .iter()
            .any(|(_, line)| line.contains("Detail line 79")));
        app.scroll_by(-1);
        let back = layout::compute(&app).dialog.unwrap().frame;
        assert_ne!(back.lines, last.lines);
        app.press_key(Key::Escape);
        app.finish_fixture_listing();
        assert!(app.dialog.is_none());
    }

    #[test]
    fn permanent_deletion_is_a_separate_confirmed_choice_and_undo_is_discoverable() {
        let (scratch, mut app) = window("permanent-choice");
        app.select(2);
        let mut shifted = plain();
        shifted.shift = true;
        app.key(Key::Delete, shifted, None);
        app.finish_fixture_listing();
        app.finish_fixture_deletion_preparation();
        assert!(matches!(
            app.dialog.as_ref().unwrap().kind,
            DialogKind::ConfirmPermanent { .. }
        ));
        assert!(app.dialog.as_ref().unwrap().danger);
        app.cancel_dialog();
        assert!(app.work_requests().is_empty());
        assert!(scratch.path.join("notes.txt").exists());
        app.undo_available = true;
        app.press_char(control(), "z");
        app.finish_fixture_listing();
        assert_eq!(app.work_requests(), vec![Request::Undo]);
        app.apply_finished(outcome("The file changed; Undo left it in place.", true));
        assert!(app
            .dialog
            .as_ref()
            .unwrap()
            .message
            .contains("left it in place"));
    }

    #[test]
    fn renaming_a_selection_renames_every_chosen_item_together() {
        let (_scratch, mut app) = window("rename-selection");
        app.press_char(control(), "a");
        app.finish_fixture_listing();
        app.press_key(Key::F2);
        app.finish_fixture_listing();
        let Some(DialogKind::RenameMany { paths }) = app.dialog.as_ref().map(|d| &d.kind) else {
            panic!("several chosen items are renamed together");
        };
        assert_eq!(paths.len(), app.selection_count());
    }

    #[test]
    fn saying_no_to_a_deletion_deletes_nothing() {
        let (scratch, mut app) = window("delete-cancel");
        app.select(2);
        app.press_key(Key::Delete);
        app.finish_fixture_listing();
        app.press_key(Key::Escape);
        app.finish_fixture_listing();
        assert!(app.dialog.is_none());
        assert!(app.work_requests().is_empty());
        assert!(scratch.path.join("notes.txt").exists());
    }

    #[test]
    fn copying_and_pasting_asks_for_the_copy_to_be_made() {
        let (scratch, mut app) = window("copy");
        app.select(2);
        app.press_char(control(), "c");
        app.finish_fixture_listing();
        assert!(app.clip.is_some());
        app.take_requests();
        app.press_char(control(), "v");
        app.finish_fixture_listing();
        assert_eq!(
            app.work_requests(),
            vec![Request::Copy {
                from: scratch.path.join("notes.txt"),
                into: scratch.path.clone(),
            }]
        );
        assert!(app.clip.is_some(), "a copy can be pasted more than once");
    }

    #[test]
    fn copying_and_pasting_a_selection_keeps_every_path() {
        let (scratch, mut app) = window("copy-selection");
        app.press_char(control(), "a");
        app.finish_fixture_listing();
        app.press_char(control(), "c");
        app.finish_fixture_listing();
        assert_eq!(
            app.clip.as_ref().expect("a clipboard").paths,
            [
                scratch.path.join("Bilder"),
                scratch.path.join("archive.tar"),
                scratch.path.join("notes.txt"),
            ]
        );
        app.take_requests();
        app.press_char(control(), "v");
        app.finish_fixture_listing();
        assert_eq!(
            app.work_requests(),
            vec![Request::CopyMany {
                from: vec![
                    scratch.path.join("Bilder"),
                    scratch.path.join("archive.tar"),
                    scratch.path.join("notes.txt"),
                ],
                into: scratch.path.clone(),
            }]
        );
    }

    #[test]
    fn cutting_and_pasting_asks_for_a_move_and_then_holds_nothing() {
        let (scratch, mut app) = window("cut");
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        let inner = app.directory.clone();
        app.activate(Target::Back, false);
        app.select(2);
        app.press_char(control(), "x");
        app.finish_fixture_listing();
        app.go(&inner);
        app.finish_fixture_listing();
        app.take_requests();
        app.press_char(control(), "v");
        app.finish_fixture_listing();
        assert_eq!(
            app.work_requests(),
            vec![Request::Move {
                from: scratch.path.join("notes.txt"),
                into: inner,
            }]
        );
        assert!(app.clip.is_none(), "a cut is spent once it is pasted");
    }

    #[test]
    fn copying_or_cutting_in_a_window_puts_the_files_on_its_clipboard() {
        let (scratch, mut app) = window("window-copy");
        app.press_char(control(), "a");
        app.finish_fixture_listing();
        let everything = vec![
            scratch.path.join("Bilder"),
            scratch.path.join("archive.tar"),
            scratch.path.join("notes.txt"),
        ];

        app.set_window_file_copy_admitted(false);
        assert_eq!(
            app.window_key(Key::Character, control(), Some("x")),
            (true, None)
        );
        assert!(
            app.clip.is_none(),
            "a refused key exports and clones no file list"
        );
        assert_eq!(app.window_command(100), (true, None));
        assert!(
            app.clip.is_none(),
            "a refused command preserves the existing selection"
        );
        app.set_window_file_copy_admitted(true);
        let (handled, request) = app.window_key(Key::Character, control(), Some("c"));
        assert!(handled);
        assert_eq!(
            request,
            Some(WindowClipboard::Files(Clip {
                paths: everything.clone(),
                cut: false,
            }))
        );

        app.select(0);
        let (handled, request) = app.window_key(Key::Character, control(), Some("x"));
        assert!(handled);
        let cut = Clip {
            paths: vec![scratch.path.join("Bilder")],
            cut: true,
        };
        assert_eq!(request, Some(WindowClipboard::Files(cut.clone())));
        assert_eq!(
            app.clip.as_deref(),
            Some(&cut),
            "the window still knows which rows to draw as cut"
        );
        assert!(
            app.window_clipboard_replaced(),
            "cut rows are drawn plainly once something else is copied"
        );
        assert_eq!(app.clip, None);
        assert!(
            app.work_requests().is_empty(),
            "copying itself changes no file"
        );
    }

    #[test]
    fn pasting_in_a_window_copies_the_files_on_its_clipboard_where_ctrl_v_was_pressed() {
        let (scratch, mut app) = window("window-paste");
        let elsewhere = scratch.path.join("Bilder");
        let other_window = vec![
            PathBuf::from("/elsewhere/a file"),
            PathBuf::from("/elsewhere/a directory"),
        ];
        app.go(&elsewhere);
        app.finish_fixture_listing();
        app.take_requests();

        let (handled, request) = app.window_key(Key::Character, control(), Some("v"));
        assert!(handled);
        assert_eq!(request, Some(WindowClipboard::WantedFiles));
        assert!(
            app.work_requests().is_empty(),
            "nothing is pasted until the clipboard has been read"
        );

        app.go(&scratch.path);
        app.finish_fixture_listing();
        app.take_requests();
        let clip = Clip {
            paths: other_window.clone(),
            cut: false,
        };
        let allocation = clip.paths.as_ptr();
        assert!(app.try_paste_files_from_window(clip).is_ok());
        let actual = app.work_requests();
        assert!(
            matches!(actual.as_slice(), [Request::CopyMany { from, .. }] if from.as_ptr() == allocation),
            "the accepted clipboard vector moves into actual file work"
        );
        assert_eq!(
            actual,
            vec![Request::CopyMany {
                from: other_window.clone(),
                into: elsewhere,
            }]
        );
        let clip = Clip {
            paths: other_window,
            cut: false,
        };
        let allocation = clip.paths.as_ptr();
        let returned = app
            .try_paste_files_from_window(clip)
            .expect_err("one clipboard answer fulfils exactly one Ctrl+V");
        assert_eq!(
            returned.paths.as_ptr(),
            allocation,
            "a rejected list returns intact for off-window cleanup"
        );
    }

    #[test]
    fn pasting_files_another_window_cut_moves_them() {
        let (scratch, mut app) = window("window-paste-cut");
        let (_, request) = app.window_key(Key::Character, control(), Some("v"));
        assert_eq!(request, Some(WindowClipboard::WantedFiles));
        app.take_requests();
        assert!(app.paste_files_from_window(Clip {
            paths: vec![PathBuf::from("/elsewhere/report.pdf")],
            cut: true,
        }));
        assert_eq!(
            app.work_requests(),
            vec![Request::Move {
                from: PathBuf::from("/elsewhere/report.pdf"),
                into: scratch.path.clone(),
            }]
        );
    }

    #[test]
    fn a_windows_cut_rows_are_drawn_as_cut_until_its_clipboard_holds_something_else() {
        let (scratch, mut app) = window("window-cut-marks");
        app.select(2);
        let (_, request) = app.window_key(Key::Character, control(), Some("x"));
        let Some(WindowClipboard::Files(cut)) = request else {
            panic!("a cut goes on the window's clipboard: {request:?}");
        };

        let (_, request) = app.window_key(Key::Character, control(), Some("v"));
        assert_eq!(request, Some(WindowClipboard::WantedFiles));
        app.take_requests();
        let theirs = Clip {
            paths: vec![PathBuf::from("/elsewhere/theirs")],
            cut: false,
        };
        assert!(app.paste_files_from_window(theirs));
        assert_eq!(app.clip, None, "this window's cut is no longer pasteable");
        app.apply_finished(outcome("Copied.", false));

        app.clip = Some(Arc::new(cut.clone()));
        let into = scratch.path.join("Bilder");
        app.go(&into);
        app.finish_fixture_listing();
        let (_, request) = app.window_key(Key::Character, control(), Some("v"));
        assert_eq!(request, Some(WindowClipboard::WantedFiles));
        app.take_requests();
        assert!(app.paste_files_from_window(cut));
        assert_eq!(
            app.work_requests(),
            vec![Request::Move {
                from: scratch.path.join("notes.txt"),
                into,
            }]
        );
        assert_eq!(app.clip, None, "a cut is spent once it is pasted");
    }

    #[test]
    fn pasting_in_a_window_whose_clipboard_holds_no_files_says_so() {
        let (_scratch, mut app) = window("window-paste-nothing");
        let (_, request) = app.window_key(Key::Character, control(), Some("v"));
        assert_eq!(request, Some(WindowClipboard::WantedFiles));
        app.take_requests();
        assert!(!app.paste_files_from_window(Clip {
            paths: Vec::new(),
            cut: false,
        }));
        assert!(app.work_requests().is_empty());
        assert_eq!(
            app.notice.text(),
            "There are no files on the clipboard to paste."
        );

        let (_, request) = app.window_key(Key::Character, control(), Some("v"));
        assert_eq!(request, Some(WindowClipboard::WantedFiles));
        app.window_file_paste_failed("The clipboard could not be read.");
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));
        assert!(
            !app.paste_files_from_window(Clip {
                paths: vec![PathBuf::from("/elsewhere/late")],
                cut: false,
            }),
            "a failed read retires its request"
        );
        assert!(app.work_requests().is_empty());
    }

    #[test]
    fn a_window_never_asks_its_clipboard_for_files_to_paste_into_the_trash() {
        let (_scratch, mut app) = window("window-paste-trash");
        app.go(Path::new(crate::trash::VIEW));
        app.finish_fixture_listing();
        let (handled, request) = app.window_key(Key::Character, control(), Some("v"));
        assert!(!handled);
        assert_eq!(request, None);
        let (_, request) = app.window_key(Key::Character, control(), Some("c"));
        assert_eq!(request, None, "Trash items are restored, not copied");
    }

    #[test]
    fn pasting_a_missing_source_reports_the_workers_failure() {
        let (scratch, mut app) = window("paste-gone");
        app.select(2);
        app.press_char(control(), "c");
        app.finish_fixture_listing();
        fs::remove_file(scratch.path.join("notes.txt")).expect("remove it");
        app.take_requests();
        app.press_char(control(), "v");
        app.finish_fixture_listing();
        let request = app.work_requests().pop().expect("queued file work");
        assert!(matches!(
            request,
            Request::Copy { .. } | Request::CopyMany { .. }
        ));
        let (sender, receiver) = std::sync::mpsc::channel();
        sender.send(request).unwrap();
        drop(sender);
        let (events, answers) = std::sync::mpsc::channel();
        crate::worker::run(&receiver, &move |event| events.send(event).is_ok());
        let Some(crate::worker::Event::Done(outcome)) = answers.try_iter().last() else {
            panic!("the copy ends with its outcome");
        };
        assert!(outcome.failed);
        app.apply_finished(outcome);
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));
        assert!(app.dialog.is_some(), "the failure can be read in full");
    }

    #[test]
    fn pasting_a_dangling_symlink_moves_and_undoes_the_link_itself() {
        let (scratch, mut app) = window("paste-dangling-link");
        let link = scratch.path.join("broken-link");
        std::os::unix::fs::symlink("missing", &link).unwrap();
        app.reload();
        app.finish_fixture_listing();
        app.select_named("broken-link");
        app.press_char(control(), "x");
        app.finish_fixture_listing();
        let into = scratch.path.join("Bilder");
        app.go(&into);
        app.finish_fixture_listing();
        app.take_requests();
        app.press_char(control(), "v");
        app.finish_fixture_listing();
        let request = app.work_requests().pop().expect("queued move of the link");
        let mut history = crate::recovery::History::default();
        let outcome = crate::worker::perform_with_history(request, &mut history, &mut |_| {});
        assert!(!outcome.failed, "{}", outcome.message);
        assert_eq!(
            fs::read_link(into.join("broken-link")).unwrap(),
            Path::new("missing")
        );
        assert!(link.symlink_metadata().is_err());
        let outcome = crate::worker::perform_with_history(Request::Undo, &mut history, &mut |_| {});
        assert!(!outcome.failed, "{}", outcome.message);
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("missing"));
        assert!(into.join("broken-link").symlink_metadata().is_err());
    }

    #[test]
    fn finishing_a_piece_of_work_reports_it_and_starts_nothing_else() {
        let (scratch, mut app) = window("finished");
        app.busy = Some("Unlocking…".to_owned());
        app.take_requests();
        app.apply_finished(Outcome {
            open: Some(scratch.path.join("Bilder")),
            ..outcome(
                "Unlocked /dev/sda1 and mounted it at /media/seeddesk/x.",
                false,
            )
        });
        assert_eq!(app.busy, None);
        assert_eq!(app.notice.tone(), Some(Tone::Success));
        assert_eq!(app.directory, scratch.path.join("Bilder"));
        assert!(app.work_requests().is_empty());
    }

    #[test]
    fn a_failed_outcome_asks_the_worker_for_nothing_more() {
        let (_scratch, mut app) = window("failed-loop");
        app.take_requests();
        app.finished(outcome("the disk lister failed", true));
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));
        assert!(app.work_requests().is_empty());
    }

    #[test]
    fn a_failure_is_reported_as_one_and_leaves_the_window_where_it_was() {
        let (scratch, mut app) = window("failed");
        app.busy = Some("Unlocking…".to_owned());
        app.apply_finished(outcome("That passphrase does not open this volume.", true));
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));
        assert_eq!(app.directory, scratch.path);
        assert_eq!(app.busy, None);
    }

    #[test]
    fn the_pointer_finds_the_row_that_is_drawn_under_it() {
        let (_scratch, mut app) = window("pointer");
        let layout = layout::compute(&app);
        let (row, index) = layout.list.rows[1];
        app.pointer_moved(f64::from(row.x + 40), f64::from(row.centre_y()));
        assert_eq!(app.hovered(), Some(Target::Row(index)));
        app.press();
        app.release(0);
        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(index));
        assert_eq!(app.selection().expect("a selection").name, "archive.tar");
    }

    #[test]
    fn a_pointer_moving_between_rows_repaints_only_the_rows_it_left_and_entered() {
        let (_scratch, mut app) = window("pointer-repaint");
        let layout = layout::compute(&app);
        let (first, _) = layout.list.rows[0];
        let (second, _) = layout.list.rows[1];
        let covers = |outer: Rect, inner: Rect| inner.intersect(outer) == inner;
        let at = |row: Rect| (f64::from(row.x + 40), f64::from(row.centre_y()));

        let (x, y) = at(first);
        let Damage::Area(entered) = app.move_pointer(x, y) else {
            panic!("arriving on a row repaints that row alone");
        };
        assert!(covers(entered, first) && !covers(entered, second));
        assert_eq!(
            app.move_pointer(x + 3.0, y),
            Damage::Nothing,
            "moving along the row it is on changes nothing"
        );

        let (x, y) = at(second);
        let Damage::Area(crossed) = app.move_pointer(x, y) else {
            panic!("crossing to the next row repaints part of the window");
        };
        assert!(covers(crossed, first) && covers(crossed, second));
        assert!(
            crossed.height < first.height * 3,
            "and no more than the two rows: {crossed:?}"
        );

        let below = layout.list.rows.last().expect("rows").0.bottom() + 40;
        assert!(below < layout.list.body.bottom(), "room below the rows");
        let Damage::Area(left) = app.move_pointer(f64::from(second.x + 40), f64::from(below))
        else {
            panic!("leaving the rows repaints the row left");
        };
        assert!(covers(left, second) && !covers(left, first));
        assert_eq!(app.hovered(), None);
    }

    #[test]
    fn shift_click_selects_the_range_and_ctrl_click_toggles_one_row() {
        let (_scratch, mut app) = window("pointer-multiple-selection");
        assert_eq!(app.selected_names(), ["Bilder"]);

        app.click_row(2, shift(), 1_000);
        assert_eq!(
            app.selected_names(),
            ["Bilder", "archive.tar", "notes.txt"],
            "Shift chose every row between the original anchor and the click"
        );

        app.click_row(1, control(), 2_000);
        assert_eq!(app.selected_names(), ["Bilder", "notes.txt"]);
        assert_eq!(
            app.selected,
            Some(1),
            "the toggled row remains the keyboard cursor"
        );
        app.click_row(1, control(), 3_000);
        assert_eq!(
            app.selected_names(),
            ["Bilder", "archive.tar", "notes.txt"],
            "Ctrl on the same row adds it back"
        );

        app.click_row(2, plain(), 4_000);
        assert_eq!(
            app.selected_names(),
            ["notes.txt"],
            "an ordinary click starts a new selection"
        );
    }

    #[test]
    fn shift_click_selects_several_directories_as_directories() {
        let scratch = Directory::new("pointer-directory-range");
        for name in ["alpha", "beta", "gamma", "omega"] {
            fs::create_dir(scratch.path.join(name)).expect("a directory");
        }
        let mut app = fixture_app(&scratch.path);

        app.click_row(3, shift(), 1_000);
        assert_eq!(app.selected_names(), ["alpha", "beta", "gamma", "omega"]);
        assert!(
            app.selections().all(|entry| entry.is_directory()),
            "the selected range is the four folders themselves"
        );
    }

    #[test]
    fn ctrl_shift_click_adds_a_range_without_dropping_the_disjoint_selection() {
        let (_scratch, mut app) = window("pointer-additive-range");
        app.click_row(2, control(), 1_000);
        assert_eq!(app.selected_names(), ["Bilder", "notes.txt"]);
        app.click_row(1, control_shift(), 2_000);
        assert_eq!(app.selected_names(), ["Bilder", "archive.tar", "notes.txt"]);
    }

    #[test]
    fn clicking_unused_list_space_clears_the_selection() {
        let (_scratch, mut app) = window("pointer-clear-selection");
        let body = layout::compute(&app).list.body;
        let (x, y) = (body.x + 8, body.bottom() - 4);
        app.pointer_moved(f64::from(x), f64::from(y));
        assert_eq!(app.hovered(), None, "the point is below the three rows");
        app.press();
        app.release(1_000);
        app.finish_fixture_listing();
        assert_eq!(app.selection_count(), 0);
        assert_eq!(app.selected, None);
    }

    #[test]
    fn two_clicks_in_the_same_place_open_what_they_are_on() {
        let (scratch, mut app) = window("double-click");
        let layout = layout::compute(&app);
        let (row, _) = layout.list.rows[0];
        let (x, y) = (f64::from(row.x + 40), f64::from(row.centre_y()));
        app.pointer_moved(x, y);
        app.press();
        app.release(1000);
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path, "one click only selects");
        app.press();
        app.release(1150);
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path.join("Bilder"));
    }

    #[test]
    fn two_clicks_far_apart_in_time_are_two_clicks() {
        let (scratch, mut app) = window("slow-click");
        let layout = layout::compute(&app);
        let (row, _) = layout.list.rows[0];
        let (x, y) = (f64::from(row.x + 40), f64::from(row.centre_y()));
        app.pointer_moved(x, y);
        app.press();
        app.release(1000);
        app.finish_fixture_listing();
        app.press();
        app.release(9000);
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path, "nothing is opened");
        assert!(app.renaming(), "the second one is on a chosen name");
    }

    fn drag_a_row(app: &mut App, index: usize, by: i32) {
        let layout = layout::compute(app);
        let (row, _) = layout.list.rows[index];
        let (x, y) = (f64::from(row.x + 40), f64::from(row.centre_y()));
        app.pointer_moved(x, y);
        app.press();
        app.pointer_moved(x + f64::from(by), y);
    }

    #[test]
    fn a_row_walked_away_from_is_carried_out_of_the_window() {
        let (scratch, mut app) = window("drag-out");
        let (_, index) = layout::compute(&app).list.rows[1];
        drag_a_row(&mut app, 1, crate::theme::role_drag_threshold());
        let drag = app.take_drag().expect("a drag");
        assert_eq!(drag.entry.name, "archive.tar");
        assert_eq!(drag.paths(), [scratch.path.join("archive.tar")]);
        assert_eq!(
            app.selected,
            Some(index),
            "what is being carried is what the window shows as chosen"
        );
        assert_eq!(app.take_drag(), None, "a drag is begun once");
    }

    #[test]
    fn taking_hold_of_a_selected_row_carries_every_selected_path() {
        let (scratch, mut app) = window("drag-selection");
        app.press_char(control(), "a");
        app.finish_fixture_listing();
        drag_a_row(&mut app, 1, crate::theme::role_drag_threshold());
        let drag = app.take_drag().expect("a drag");
        assert_eq!(drag.entry.name, "archive.tar", "the pointer took this row");
        assert_eq!(
            drag.paths(),
            [
                scratch.path.join("Bilder"),
                scratch.path.join("archive.tar"),
                scratch.path.join("notes.txt"),
            ],
            "and the payload carries the whole visible selection"
        );
        assert_eq!(app.selection_count(), 3, "dragging did not collapse it");
    }

    #[test]
    fn the_press_that_became_a_drag_never_becomes_a_click() {
        let (scratch, mut app) = window("drag-not-click");
        drag_a_row(&mut app, 0, crate::theme::role_drag_threshold());
        assert!(app.take_drag().is_some());
        app.release(1000);
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path);
        app.press();
        app.release(1120);
        app.finish_fixture_listing();
        assert_eq!(app.directory, scratch.path);
    }

    #[test]
    fn a_hand_that_shifts_while_clicking_is_still_clicking() {
        let (scratch, mut app) = window("drag-slack");
        drag_a_row(&mut app, 0, crate::theme::role_drag_threshold() - 1);
        assert_eq!(app.take_drag(), None);
        app.release(1000);
        app.finish_fixture_listing();
        app.press();
        app.release(1120);
        app.finish_fixture_listing();
        assert_eq!(
            app.directory,
            scratch.path.join("Bilder"),
            "the two clicks still opened what they were on"
        );
    }

    #[test]
    fn a_drag_nothing_took_up_does_not_wait_for_the_next_press() {
        let (_scratch, mut app) = window("drag-untaken");
        drag_a_row(&mut app, 1, crate::theme::role_drag_threshold());
        app.release(1000);
        app.finish_fixture_listing();
        assert_eq!(app.take_drag(), None);

        drag_a_row(&mut app, 1, crate::theme::role_drag_threshold());
        assert!(app.pointer_left());
        assert_eq!(app.take_drag(), None);

        drag_a_row(&mut app, 1, crate::theme::role_drag_threshold());
        app.press();
        assert_eq!(app.take_drag(), None);
    }

    #[test]
    fn nothing_but_a_row_is_carried_anywhere() {
        let (_scratch, mut app) = window("drag-toolbar");
        let up = layout::compute(&app).toolbar.rect(Target::Up);
        let (x, y) = (f64::from(up.x + up.width / 2), f64::from(up.centre_y()));
        app.pointer_moved(x, y);
        app.press();
        app.pointer_moved(x + f64::from(crate::theme::role_drag_threshold() * 4), y);
        assert_eq!(app.take_drag(), None);
    }

    #[test]
    fn a_press_dragged_off_a_button_is_taken_back() {
        let (_scratch, mut app) = window("drag-off");
        let layout = layout::compute(&app);
        let up = layout.toolbar.rect(Target::Up);
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        let inside = app.directory.clone();
        app.pointer_moved(f64::from(up.x + up.width / 2), f64::from(up.centre_y()));
        app.press();
        let (row, _) = layout::compute(&app)
            .list
            .rows
            .first()
            .copied()
            .unwrap_or_default();
        app.pointer_moved(f64::from(row.x + 10), f64::from(row.centre_y()));
        app.release(0);
        app.finish_fixture_listing();
        assert_eq!(app.directory, inside, "letting go elsewhere did nothing");
    }

    #[test]
    fn a_dialog_takes_every_click_in_the_window() {
        let (_scratch, mut app) = window("modal");
        app.press_char(control(), "n");
        app.finish_fixture_listing();
        let layout = layout::compute(&app);
        let (row, _) = layout.list.rows[0];
        assert_eq!(
            layout.target_at(f64::from(row.x + 40), f64::from(row.centre_y())),
            None,
            "the list underneath is not listening"
        );
        let button = layout.dialog.as_ref().expect("a dialog").frame.buttons[0];
        assert_eq!(
            layout.target_at(
                f64::from(button.x + button.width / 2),
                f64::from(button.centre_y())
            ),
            Some(Target::DialogButton(0))
        );
    }

    #[test]
    fn clicking_a_dialogs_own_buttons_confirms_or_cancels_it() {
        let (scratch, mut app) = window("dialog-buttons");
        app.select(2);
        app.press_key(Key::Delete);
        app.finish_fixture_listing();
        let confirm = app
            .dialog
            .as_ref()
            .expect("a dialog")
            .confirm_index()
            .expect("a confirm");
        app.activate(Target::DialogButton(confirm), false);
        let requests = app.take_requests();
        let [Request::FileOperation(operation)] = requests.as_slice() else {
            panic!("confirmation must admit exactly one owned deletion");
        };
        let (identity, request) = operation.clone().into_parts();
        assert_eq!(
            request,
            Request::Delete {
                path: scratch.path.join("notes.txt")
            }
        );
        assert_eq!(
            app.foreground_work_state(),
            Some((identity, seeddesk_app_ui::inventory::WorkState::Pending))
        );

        let (_cancel_scratch, mut app) = window("dialog-buttons-cancel");
        app.select(1);
        app.press_key(Key::Delete);
        app.finish_fixture_listing();
        assert!(
            app.dialog.is_some(),
            "the independent cancellation has a dialog"
        );
        app.activate(Target::DialogButton(0), false);
        assert!(app.dialog.is_none());
        assert!(app.work_requests().is_empty());
    }

    #[test]
    fn opening_a_file_hands_it_to_whatever_this_machine_opens_it_with() {
        let (scratch, mut app) = window("open");
        app.select(2);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert_eq!(
            app.work_requests(),
            vec![Request::Open {
                path: scratch.path.join("notes.txt"),
                activation_token: None,
                checks: crate::open_file::Checks::default(),
            }]
        );
        assert_eq!(app.busy.as_deref(), Some("Opening notes.txt…"));
        assert!(
            app.dialog.is_none(),
            "and nothing was shown in the meantime"
        );
    }

    #[test]
    fn a_recording_waits_while_a_file_is_handed_to_its_program() {
        let (scratch, mut app) = window("open-recorded");
        app.finish_fixture_listing();
        assert!(!app.recording_waits(), "the folder has been read");
        app.select(2);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert!(app.recording_waits(), "the open is under way");
        app.finished(Outcome::default());
        app.finish_fixture_listing();
        assert!(!app.recording_waits(), "the program was started");

        app.select(2);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert!(app.recording_waits());
        app.could_not_open(&scratch.path.join("notes.txt"), "nothing opens it");
        app.finish_fixture_listing();
        assert!(
            !app.recording_waits(),
            "a file nothing opens holds nothing either"
        );
    }

    fn ask_to_run(app: &mut App, program: &Path) {
        app.select(1);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert_eq!(
            app.work_requests(),
            vec![Request::Open {
                path: program.to_path_buf(),
                activation_token: None,
                checks: crate::open_file::Checks {
                    could_run: true,
                    shows_picture: false,
                },
            }],
            "nothing runs on the mode alone: its type is asked for first"
        );
        assert_eq!(app.busy.as_deref(), Some("Opening run-me…"));
        assert!(
            app.dialog.is_none(),
            "and nothing is asked before the type is known"
        );
        app.worker_event(crate::worker::Event::AskBeforeOpening {
            path: program.to_path_buf(),
            question: crate::open_file::Question::Run {
                usual_program_runs_it: false,
            },
        });
    }

    #[test]
    fn opening_a_file_that_could_be_run_asks_before_running_anything() {
        let (scratch, mut app) = window_with_a_program("run-ask");
        ask_to_run(&mut app, &scratch.path.join("run-me"));
        assert!(
            app.work_requests().is_empty(),
            "asking the question starts nothing on its own"
        );
        assert_eq!(app.busy, None);
        let dialog = app.dialog.as_ref().expect("a question");
        assert_eq!(
            dialog.kind,
            DialogKind::ConfirmRun {
                path: scratch.path.join("run-me")
            }
        );
        assert_eq!(dialog.title, "Run run-me?");
        assert!(
            dialog.message.starts_with("This file is a program.")
                && dialog.message.contains("only run one you trust"),
            "the warning comes first: {}",
            dialog.message
        );
        assert!(
            dialog.message.ends_with("\n\nFile: run-me"),
            "and the name after it, on a line of its own: {}",
            dialog.message
        );
        assert!(
            !dialog.message.contains("  "),
            "and reads as prose rather than as the source it was written in: {}",
            dialog.message
        );
        assert_eq!(dialog.buttons(), vec!["Cancel", "Open", "Run"]);
        assert_eq!(dialog.confirm_index(), Some(2));
        assert_eq!(dialog.alternative_index(), Some(1));
        assert!(dialog.enter_cancels, "Run is chosen deliberately");
        let looks: Vec<_> = layout::dialog_answers(dialog)
            .iter()
            .map(|answer| answer.look)
            .collect();
        assert_eq!(
            looks,
            vec![
                crate::controls::Look::Primary,
                crate::controls::Look::Plain,
                crate::controls::Look::Plain
            ],
            "Cancel is drawn as the answer Enter gives, and Run as no louder than Open"
        );
    }

    #[test]
    fn enter_on_the_question_gives_up_rather_than_running() {
        let (scratch, mut app) = window_with_a_program("run-enter");
        ask_to_run(&mut app, &scratch.path.join("run-me"));
        app.press_key(Key::Enter);
        assert!(app.dialog.is_none());
        assert!(
            app.work_requests().is_empty(),
            "Enter ran nothing and opened nothing"
        );
        assert_eq!(app.busy, None);
    }

    #[test]
    fn agreeing_to_the_question_starts_the_program() {
        let (scratch, mut app) = window_with_a_program("run-confirm");
        ask_to_run(&mut app, &scratch.path.join("run-me"));
        app.activate(Target::DialogButton(2), false);
        assert!(app.dialog.is_none());
        assert_eq!(
            app.work_requests(),
            vec![Request::Run {
                path: scratch.path.join("run-me"),
                activation_token: None,
            }]
        );
        assert_eq!(app.busy.as_deref(), Some("Starting run-me…"));
    }

    #[test]
    fn the_questions_second_answer_opens_the_file_instead_of_running_it() {
        let (scratch, mut app) = window_with_a_program("run-open-instead");
        ask_to_run(&mut app, &scratch.path.join("run-me"));
        app.activate(Target::DialogButton(1), false);
        assert!(app.dialog.is_none());
        assert_eq!(
            app.work_requests(),
            vec![Request::Open {
                path: scratch.path.join("run-me"),
                activation_token: None,
                checks: crate::open_file::Checks::default(),
            }],
            "opened as its type, with nothing more to ask"
        );
        assert_eq!(app.busy.as_deref(), Some("Opening run-me…"));
    }

    #[test]
    fn giving_up_on_the_question_neither_runs_nor_opens_anything() {
        let (scratch, mut app) = window_with_a_program("run-cancel");
        let program = scratch.path.join("run-me");
        ask_to_run(&mut app, &program);
        app.activate(Target::DialogButton(0), false);
        assert!(app.dialog.is_none());
        assert!(app.work_requests().is_empty());
        assert_eq!(app.busy, None);

        ask_to_run(&mut app, &program);
        app.press_key(Key::Escape);
        app.finish_fixture_listing();
        assert!(app.dialog.is_none(), "and Escape is the same answer");
        assert!(app.work_requests().is_empty());
    }

    #[test]
    fn the_question_says_when_opening_a_program_runs_it_as_well() {
        let (scratch, mut app) = window_with_a_program("run-windows-program");
        for (usual_program_runs_it, said, unsaid) in [
            (
                true,
                "Open first asks which application",
                "such as a text editor",
            ),
            (false, "such as a text editor", "Open first asks"),
        ] {
            app.worker_event(crate::worker::Event::AskBeforeOpening {
                path: scratch.path.join("setup.exe"),
                question: crate::open_file::Question::Run {
                    usual_program_runs_it,
                },
            });
            let dialog = app.dialog.take().expect("a question");
            assert!(dialog.message.contains(said), "{}", dialog.message);
            assert!(!dialog.message.contains(unsaid), "{}", dialog.message);
        }
    }

    #[test]
    fn the_question_shows_the_name_as_it_really_is_on_one_line() {
        let (scratch, mut app) = window_with_a_program("run-disguised-name");
        let name = "invoice-\u{202E}fdp.sh\nis safe";
        app.worker_event(crate::worker::Event::AskBeforeOpening {
            path: scratch.path.join(name),
            question: crate::open_file::Question::Run {
                usual_program_runs_it: false,
            },
        });
        let dialog = app.dialog.as_ref().expect("a question");
        assert_eq!(dialog.title, "Run invoice-\\u{202e}fdp.sh\\u{a}is safe?");
        assert!(
            dialog
                .message
                .ends_with("File: invoice-\\u{202e}fdp.sh\\u{a}is safe"),
            "{}",
            dialog.message
        );
        assert!(
            !dialog.title.contains('\u{202E}') && !dialog.message.contains('\u{202E}'),
            "nothing turns the name round"
        );
        assert_eq!(
            dialog.message.lines().count(),
            3,
            "the name breaks no line, so the warning stays above it: {}",
            dialog.message
        );
    }

    #[test]
    fn a_picture_that_opens_as_something_else_is_asked_about_first() {
        let (_scratch, mut app) = window("open-disguised");
        let entry = app.row(2).expect("the file").clone();
        assert_eq!(entry.name, "notes.txt");
        app.queue_visible_work();
        let asked = app.take_preview_jobs();
        let job = asked
            .iter()
            .find(|job| job.stamp.path == entry.path)
            .expect("a preview is asked for");
        assert!(app.previewed(made_preview(
            Stamp::of(&entry),
            job.generation,
            Preview::Picture(Arc::new(
                crate::picture::Picture::new(1, 1, vec![0xff00_00ff]).expect("a picture")
            )),
        )));
        app.select(2);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert_eq!(
            app.work_requests(),
            vec![Request::Open {
                path: entry.path.clone(),
                activation_token: None,
                checks: crate::open_file::Checks {
                    could_run: false,
                    shows_picture: true,
                },
            }],
            "the picture shown is held against the type it opens as"
        );
        app.worker_event(crate::worker::Event::AskBeforeOpening {
            path: entry.path.clone(),
            question: crate::open_file::Question::NotAPicture {
                kind: "application/x-java-archive".to_owned(),
            },
        });
        assert_eq!(app.busy, None);
        let dialog = app.dialog.as_ref().expect("a question");
        assert_eq!(
            dialog.kind,
            DialogKind::ConfirmDisguised {
                path: entry.path.clone()
            }
        );
        assert_eq!(
            dialog.title,
            "Open notes.txt as application/x-java-archive?"
        );
        assert!(
            dialog.message.starts_with("This file shows a picture")
                && dialog.message.ends_with("File: notes.txt"),
            "{}",
            dialog.message
        );
        assert_eq!(dialog.buttons(), vec!["Cancel", "Open"]);
        assert!(dialog.enter_cancels);

        app.press_key(Key::Enter);
        assert!(app.dialog.is_none());
        assert!(app.work_requests().is_empty(), "Enter opened nothing");

        app.worker_event(crate::worker::Event::AskBeforeOpening {
            path: entry.path.clone(),
            question: crate::open_file::Question::NotAPicture {
                kind: "application/x-java-archive".to_owned(),
            },
        });
        app.activate(Target::DialogButton(1), false);
        assert_eq!(
            app.work_requests(),
            vec![Request::Open {
                path: entry.path,
                activation_token: None,
                checks: crate::open_file::Checks::default(),
            }],
            "Open, pressed, opens it as its type"
        );
    }

    #[track_caller]
    fn lit_answer(app: &App) -> Option<usize> {
        let layout = layout::compute(app);
        let buttons = layout.dialog.expect("a dialog").frame.buttons;
        let pixels = crate::test_helpers::render_pixels(app, true);
        let lit: Vec<usize> = (0..buttons.len())
            .filter(|index| {
                let button = buttons[*index];
                crate::test_helpers::pixel_at(&pixels, app, button.centre_x(), button.y)
                    == crate::theme::field_edge_focused()
            })
            .collect();
        assert!(lit.len() <= 1, "one control has the keys: {lit:?}");
        let inventory = crate::inspect::inventory(app, 512);
        for (index, button) in buttons.iter().enumerate() {
            let (x, y) = (button.centre_x(), button.centre_y());
            let node = crate::inspect::payload(app, f64::from(x), f64::from(y))
                .unwrap()
                .nodes
                .pop()
                .unwrap();
            let described = crate::test_helpers::find_node(
                &inventory,
                |found| found.role == "button" && found.label == node.label,
                "the answer",
            );
            assert_eq!(
                described.interaction.focused,
                Some(lit.contains(&index)),
                "{} reads as it is drawn",
                node.label
            );
        }
        lit.first().copied()
    }

    /// Enter out of habit gives up; running is walked to on purpose.
    #[test]
    fn tab_walks_the_run_question_and_enter_or_space_presses_where_it_stands() {
        let (scratch, mut app) = window_with_a_program("run-keys");
        let program = scratch.path.join("run-me");
        ask_to_run(&mut app, &program);
        assert_eq!(
            app.dialog.as_ref().unwrap().buttons(),
            ["Cancel", "Open", "Run"]
        );
        assert_eq!(lit_answer(&app), Some(0), "the keys start on giving up");
        app.press_key(Key::Enter);
        assert!(app.dialog.is_none());
        assert!(
            app.work_requests().is_empty(),
            "a reflex Enter runs nothing"
        );

        ask_to_run(&mut app, &program);
        for expected in [1, 2, 0, 1] {
            app.press_key(Key::Tab);
            assert_eq!(lit_answer(&app), Some(expected));
        }
        for expected in [0, 2] {
            app.press_key_mod(Key::Tab, shift());
            assert_eq!(lit_answer(&app), Some(expected));
        }
        app.press_key(Key::Enter);
        assert!(app.dialog.is_none());
        assert!(
            matches!(app.work_requests().as_slice(), [Request::Run { path, .. }] if *path == program)
        );
        app.finished(Outcome::default());

        ask_to_run(&mut app, &program);
        app.press_key(Key::Space);
        assert!(app.dialog.is_none(), "Space gives up from there too");
        assert!(app.work_requests().is_empty());
        ask_to_run(&mut app, &program);
        app.press_key(Key::Tab);
        app.press_key(Key::Space);
        assert!(
            matches!(app.work_requests().as_slice(), [Request::Open { path, .. }] if *path == program)
        );
    }

    #[test]
    fn a_disguised_file_is_opened_from_the_keys_only_after_tab() {
        let (scratch, mut app) = window("open-disguised-keys");
        let path = scratch.path.join("notes.txt");
        let ask = |app: &mut App| {
            app.worker_event(crate::worker::Event::AskBeforeOpening {
                path: path.clone(),
                question: crate::open_file::Question::NotAPicture {
                    kind: "application/x-java-archive".to_owned(),
                },
            });
            app.take_requests();
        };
        ask(&mut app);
        assert_eq!(lit_answer(&app), Some(0));
        app.press_key(Key::Enter);
        assert!(app.dialog.is_none() && app.work_requests().is_empty());
        ask(&mut app);
        app.press_key(Key::Tab);
        assert_eq!(lit_answer(&app), Some(1));
        app.press_key(Key::Space);
        assert!(matches!(
            app.work_requests().as_slice(),
            [Request::Open { path: opened, .. }] if *opened == path
        ));
    }

    #[test]
    fn device_preferences_are_changed_from_the_keys() {
        use crate::removable_devices_protocol as wire;
        let (_scratch, mut app) = window("device-preferences-keys");
        app.deliver_removable(device_model());
        app.activate(Target::DevicePreferences, false);
        assert_eq!(lit_answer(&app), None, "nothing is walked to yet");
        app.press_key(Key::Tab);
        assert_eq!(lit_answer(&app), Some(0));
        app.press_key(Key::Tab);
        assert_eq!(lit_answer(&app), Some(1));
        device_work(&mut app);
        app.press_key(Key::Enter);
        let asked = device_work(&mut app);
        assert!(
            matches!(
                asked.as_slice(),
                [Request::Device(wire::Request::SetPreferences { .. })]
            ),
            "{asked:?}"
        );
    }

    /// The field, the list, the check box and every answer, through the
    /// window's own field input: a control that has the keys takes them all.
    #[test]
    fn open_with_is_answered_without_a_pointer() {
        let (_scratch, mut app) = window("open-with-keys");
        let path = open_with_dialog(&mut app);
        let mut window = crate::shell::test::TestWindow::open(
            seeddesk_app_ui::stall::SeedDeskComponent::from_id("open-with-fixture").unwrap(),
            crate::shell::Window::new("Open with", 900, 700),
            |_, _| TestShellBrowser(app),
        );
        let words = |window: &crate::shell::test::TestWindow<TestShellBrowser>| {
            let dialog = window.app().0.dialog.as_ref().unwrap();
            (
                dialog.field.as_ref().unwrap().text().to_owned(),
                dialog.chooser.as_ref().unwrap().always,
            )
        };
        window.type_text("Note");
        window.press_key(Key::Tab);
        assert!(window.app().0.text_field().is_none(), "the caret is gone");
        window.press_key(Key::Space).type_text("x");
        assert_eq!(words(&window), ("Note".to_owned(), true));
        window.press_key(Key::Space);
        assert_eq!(words(&window), ("Note".to_owned(), false));
        window.press_key(Key::Space);

        window.press_key(Key::Tab);
        assert_eq!(lit_answer(&window.app().0), Some(0));
        window.press_key(Key::Tab);
        assert_eq!(lit_answer(&window.app().0), Some(1));
        window.press_key(Key::Tab);
        assert_eq!(lit_answer(&window.app().0), None, "back in the field");
        window.type_text("p");
        assert_eq!(words(&window), ("Notep".to_owned(), true));

        // A press in the field takes the keys back from an answer.
        window.press_key(Key::Tab).press_key(Key::Tab);
        let field = layout::compute(&window.app().0).dialog.unwrap().field;
        window.click_in(field);
        window.type_text("a");
        assert_eq!(words(&window).0.len(), 6);
        window.press_key(Key::Backspace);

        window.chord(crate::shell::test::SHIFT, crate::shell::Keysym::Tab);
        assert_eq!(lit_answer(&window.app().0), Some(1));
        window.press_key(Key::Enter);
        let requests = window.app_mut().0.take_requests();
        assert!(
            matches!(
                requests.as_slice(),
                [Request::OpenWith { path: opened, program, always: true, .. }]
                    if *opened == path && program.name == "Notepad"
            ),
            "{requests:?}"
        );
    }

    #[test]
    fn a_failed_program_search_is_asked_again_from_the_keys() {
        let (_scratch, mut app) = window("open-with-retry-keys");
        let (request, path) = begin_open_with_dialog(&mut app);
        app.open_with_programs_owned(request, &path, Err("The desktop did not answer.".into()));
        assert_eq!(app.dialog.as_ref().unwrap().alternative, "Retry");
        app.take_requests();
        app.press_key(Key::Tab);
        app.press_key(Key::Tab);
        assert_eq!(lit_answer(&app), Some(1), "past Cancel, on Retry");
        app.press_key(Key::Enter);
        assert!(matches!(
            app.take_requests().as_slice(),
            [Request::OpenWithProgramsOwned { path: asked, .. }] if *asked == path
        ));
        assert_eq!(
            lit_answer(&app),
            None,
            "the answer that went away hands the keys back to the field"
        );
        assert!(app.text_field().is_some());
    }

    #[track_caller]
    fn text_window(app: App) -> crate::shell::test::TestWindow<TestShellBrowser> {
        let (width, height) = (app.width, app.height);
        crate::shell::test::TestWindow::open(
            seeddesk_app_ui::stall::SeedDeskComponent::from_id("text-fixture").unwrap(),
            crate::shell::Window::new("Files", width, height),
            |_, _| TestShellBrowser(app),
        )
    }

    #[test]
    fn what_the_sidebar_says_is_dragged_over_and_copied_and_its_rows_keep_their_press() {
        let (_scratch, mut app) = window("sidebar-text");
        app.resized(1000, 900);
        let note = app.device_note().expect("no service answers the fixture");
        let sidebar = layout::compute(&app).sidebar;
        let (line, add) = (sidebar.volumes_empty, sidebar.network_add);
        let mut window = text_window(app);
        let y = f64::from(line.centre_y());
        let start = f64::from(line.x + crate::theme::role_padding() + 5);
        assert!(window.selects_text_at(start, y, false));
        window.drag((start, y), (f64::from(line.right() - 1), y), 4);
        window.chord(crate::shell::test::CTRL, crate::shell::Keysym::c);
        assert_eq!(window.copied_text().as_deref(), Some(note.as_str()));
        let row = (
            f64::from(add.x + crate::theme::role_padding() + 5),
            f64::from(add.centre_y()),
        );
        assert!(!window.selects_text_at(row.0, row.1, false));
        assert!(window.selects_text_at(row.0, row.1, true));
    }

    #[test]
    fn a_file_name_shortened_in_the_middle_is_copied_whole() {
        let scratch = Directory::new("copy-long-name");
        let name = format!("{}.tar.gz", "a-very-long-name-".repeat(12));
        scratch.write(&name, "");
        let mut app = fixture_app(&scratch.path);
        app.resized(900, 500);
        let list = layout::compute(&app).list;
        let label = list.label(list.table.row(0));
        let mut window = text_window(app);
        let y = f64::from(label.centre_y());
        assert!(
            !window.shown_lines().iter().any(|(text, _)| *text == name),
            "the name does not fit"
        );
        window.hold(crate::shell::test::ALT);
        window.drag(
            (f64::from(label.x + 1), y),
            (f64::from(label.right() - 1), y),
            4,
        );
        window.hold(crate::shell::test::NONE);
        window.chord(crate::shell::test::CTRL, crate::shell::Keysym::c);
        assert_eq!(window.copied_text().as_deref(), Some(name.as_str()));
    }

    #[test]
    fn the_network_panel_covers_the_words_it_stands_over() {
        let (_scratch, mut app) = window("network-covers");
        app.resized(1000, 800);
        let line = layout::compute(&app).status.line.message;
        let at = (f64::from(line.x + 4), f64::from(line.centre_y()));
        let mut window = text_window(app);
        assert!(window.selects_text_at(at.0, at.1, true));
        window.app_mut().0.activate(Target::NetworkManager, false);
        window.repaint();
        assert!(window.app().0.network.panel_open());
        assert!(!window.selects_text_at(at.0, at.1, true));
    }

    #[test]
    fn a_file_that_cannot_be_run_is_opened_without_being_asked_about() {
        let (scratch, mut app) = window_with_a_program("run-not-a-program");
        app.select(0);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert!(app.dialog.is_none());
        assert_eq!(
            app.work_requests(),
            vec![Request::Open {
                path: scratch.path.join("notes.txt"),
                activation_token: None,
                checks: crate::open_file::Checks::default(),
            }]
        );
    }

    #[test]
    fn a_question_with_only_two_answers_still_draws_the_two_it_has() {
        let dialog = Dialog::new(DialogKind::NewFolder, "New directory", "somewhere");
        assert_eq!(dialog.buttons(), vec!["Cancel", "OK"]);
        assert_eq!(dialog.confirm_index(), Some(1));
        assert_eq!(
            dialog.alternative_index(),
            None,
            "and offers nothing in between"
        );
    }

    #[test]
    fn a_file_nothing_will_open_falls_back_to_showing_what_is_in_it() {
        let (scratch, mut app) = window("open-fallback");
        app.select(2);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        app.could_not_open(
            &scratch.path.join("notes.txt"),
            "this machine has nothing registered to open that kind of file",
        );
        let dialog = app.dialog.as_ref().expect("a preview");
        assert_eq!(dialog.kind, DialogKind::Preview);
        assert_eq!(dialog.title, "notes.txt");
        assert_eq!(dialog.message, "hello");
        assert!(dialog.confirm.is_empty(), "there is nothing to confirm");
        assert!(
            dialog
                .complaint
                .as_deref()
                .unwrap_or_default()
                .contains("nothing registered"),
            "and it says why it is showing this instead"
        );
        assert_eq!(app.busy, None);
        app.press_key(Key::Enter);
        app.finish_fixture_listing();
        assert!(app.dialog.is_none(), "and Enter is what closes it");
    }

    #[test]
    fn a_file_that_is_not_text_says_so_instead_of_drawing_rubbish() {
        let scratch = Directory::new("preview-binary");
        scratch.write("image.bin", [0_u8, 1, 2, 3]);
        let mut app = fixture_app(&scratch.path);
        app.select(0);
        app.could_not_open(&scratch.path.join("image.bin"), "no handler");
        let dialog = app.dialog.as_ref().expect("a notice");
        assert_eq!(dialog.kind, DialogKind::Notice);
        assert!(dialog.message.contains("not text"));
        assert!(dialog.message.contains("4 B"));
    }

    #[test]
    fn a_fifo_preview_is_refused_without_waiting_for_a_writer() {
        let scratch = Directory::new("preview-fifo");
        let fifo = scratch.path.join("pipe");
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .unwrap();
        let mut app = fixture_app(&scratch.path);
        app.could_not_open(&fifo, "no handler");
        let dialog = app.dialog.as_ref().expect("a notice");
        assert_eq!(dialog.kind, DialogKind::Notice);
        assert!(dialog.message.contains("not a regular file"));
    }

    #[test]
    fn a_preview_reads_only_the_first_of_a_long_file() {
        let long = (0..200)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let shown = preview_lines(&long, 3);
        assert_eq!(shown.lines().count(), 4, "three lines and a mark");
        assert!(shown.ends_with('…'));
        assert!(shown.starts_with("line 0"));
        assert_eq!(preview_lines("one\ntwo", 5), "one\ntwo");

        assert_eq!(read_preview(&b"abc"[..], 2).expect("some text"), "ab");
        assert_eq!(read_preview(&b""[..], 8).expect("nothing"), "");
        assert!(read_preview(&b"a\0b"[..], 8).is_err());
    }

    #[test]
    fn the_files_are_shown_three_ways_and_the_same_files_either_way() {
        let (_scratch, mut app) = window("views");
        assert_eq!(app.view, View::List, "a window opens as a list");
        app.select(2);
        let listed = app.row_names();

        assert!(app.press_char(control(), "3"));
        assert_eq!(app.view, View::Grid);
        assert_eq!(
            app.row_names(),
            listed,
            "the same files, arranged differently"
        );
        assert_eq!(app.selected, Some(2), "and the same one chosen");
        assert!(app.notice.text().starts_with("Grid view"));

        app.activate(Target::ViewButton(View::Preview), false);
        assert_eq!(app.view, View::Preview);
        app.activate(Target::ViewButton(View::Preview), false);
        assert_eq!(app.view, View::Preview, "choosing it again changes nothing");

        assert!(app.press_char(control(), "1"));
        assert_eq!(app.view, View::List);
        assert!(
            !app.press_char(control(), "9"),
            "and a digit that names no view is not a shortcut"
        );
    }

    #[test]
    fn a_grid_moves_the_selection_across_the_window_as_well_as_down_it() {
        let scratch = Directory::new("grid-keys");
        for index in 0..40 {
            scratch.write(format!("file{index:02}.txt"), "x");
        }
        let mut app = fixture_app(&scratch.path);
        app.set_view(View::Grid);
        let columns = app.columns();
        assert!(
            columns > 1,
            "a window this wide holds {columns} tiles across"
        );
        app.select(0);

        app.press_key(Key::Right);

        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(1), "right is the next tile");
        app.press_key(Key::Down);
        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(1 + columns), "down is a whole row");
        app.press_key(Key::Up);
        app.finish_fixture_listing();
        app.press_key(Key::Left);
        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(0));
        app.press_key(Key::Left);
        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(0), "and the first tile is the first");

        app.set_view(View::List);
        assert!(!app.press_key(Key::Right));
        assert_eq!(app.selected, Some(0));
    }

    #[test]
    fn shift_and_the_navigation_keys_extend_a_range_from_one_anchor() {
        let (_scratch, mut app) = window("keyboard-range-selection");
        app.press_key_mod(Key::Down, shift());
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["Bilder", "archive.tar"]);
        app.press_key_mod(Key::End, shift());
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["Bilder", "archive.tar", "notes.txt"]);
        app.press_key(Key::Up);
        app.finish_fixture_listing();
        assert_eq!(
            app.selected_names(),
            ["archive.tar"],
            "moving without Shift starts one new selection"
        );
    }

    #[test]
    fn navigation_from_an_empty_selection_starts_at_the_nearest_end() {
        let (_scratch, mut app) = window("keyboard-after-empty-selection");
        app.clear_selection();
        app.press_key(Key::Down);
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["Bilder"]);

        app.clear_selection();
        app.press_key(Key::End);
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["notes.txt"]);

        app.clear_selection();
        app.press_key_mod(Key::Down, shift());
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["Bilder"]);

        app.clear_selection();
        app.press_key(Key::Up);
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["notes.txt"]);
    }

    #[test]
    fn ctrl_a_selects_every_row_and_ctrl_space_toggles_the_cursor() {
        let (_scratch, mut app) = window("keyboard-select-all");
        assert!(app.press_char(control(), "a"));
        assert_eq!(app.selection_count(), app.row_count());
        assert!(app.summary().contains("3 items selected"));

        assert!(app.press_char(control(), " "));
        assert_eq!(app.selected_names(), ["archive.tar", "notes.txt"]);
        assert!(app.press_char(control(), " "));
        assert_eq!(app.selection_count(), app.row_count());
    }

    #[test]
    fn home_on_the_cursor_collapses_multiple_selection_without_a_new_choice() {
        use std::collections::BTreeSet;
        let (_scratch, mut app) = window("unchanged-selection-home");
        app.select(0);
        app.select_all();
        assert_eq!(app.selected, Some(0));
        assert!(app.selected_rows.len() > 1);
        let choices = app.choices();
        let chosen = app.chosen_by_the_person;
        app.press_key(Key::Home);
        assert_eq!(app.selected_rows, BTreeSet::from([0]));
        assert_eq!(app.selection_anchor, Some(0));
        assert_eq!(app.choices(), choices);
        assert_eq!(app.chosen_by_the_person, chosen);

        app.select_all();
        app.selection_anchor = Some(2);
        let choices = app.choices();
        app.press_key_mod(Key::Home, control());
        assert_eq!(app.selected_rows.len(), app.row_count());
        assert_eq!(app.selection_anchor, Some(0));
        assert_eq!(app.choices(), choices);

        app.selected_rows = BTreeSet::from([0, 2]);
        app.selection_anchor = Some(1);
        app.press_key_mod(Key::Home, shift());
        assert_eq!(app.selected_rows, BTreeSet::from([0, 1]));
        assert_eq!(app.selection_anchor, Some(1));
        assert_eq!(app.choices(), choices);

        let pending = app.directory.join("pending-created-file");
        app.listing_selection = Some(pending.clone());
        app.land_on(0);
        assert_eq!(app.listing_selection.as_ref(), Some(&pending));
        assert_eq!(app.choices(), choices);
        app.select(0);
        assert!(app.listing_selection.is_none());
        assert_eq!(app.choices(), choices + 1);
    }

    #[test]
    fn ctrl_arrows_move_the_cursor_without_disturbing_the_selection() {
        let (_scratch, mut app) = window("keyboard-selection-cursor");
        app.press_key_mod(Key::Down, control());
        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(1));
        assert_eq!(app.selected_names(), ["Bilder"]);

        app.press_char(control(), " ");

        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["Bilder", "archive.tar"]);
        app.press_key_mod(Key::Down, control());
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["Bilder", "archive.tar"]);
        app.press_char(control(), " ");
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["Bilder", "archive.tar", "notes.txt"]);
    }

    #[test]
    fn a_grid_scrolls_by_whole_rows_of_tiles() {
        let scratch = Directory::new("grid-scroll");
        for index in 0..203 {
            scratch.write(format!("file{index:03}.txt"), "x");
        }
        let mut app = fixture_app(&scratch.path);
        app.set_view(View::Grid);
        let columns = app.columns();
        let first = |app: &App| layout::compute(app).list.rows[0].1;
        app.scroll_by(1);
        assert_eq!(app.scroll.offset(), 1);
        assert_eq!(first(&app), columns, "one row is one row of tiles");
        app.scroll_by(1000);
        assert!(
            first(&app) + app.page() >= app.row_count(),
            "the last tiles are on screen: {} of {}",
            first(&app) + app.page(),
            app.row_count()
        );
        assert_eq!(first(&app) % columns, 0, "a grid never starts mid-row");
        app.scroll_by(-1000);
        assert_eq!(app.scroll.offset(), 0);

        app.press_key(Key::End);
        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(app.row_count() - 1));
        assert_eq!(first(&app) % columns, 0);
        assert!(layout::compute(&app)
            .list
            .rows
            .iter()
            .any(|(_, index)| *index == app.row_count() - 1));

        let bar = layout::compute(&app).list.table.bar.track;
        assert!(!bar.is_empty(), "200 tiles do not fit");
        app.press_key(Key::Home);
        app.finish_fixture_listing();
        app.pointer_moved(f64::from(bar.x + 4), f64::from(bar.bottom() - 2));
        app.press();
        assert!(first(&app) + app.page() >= app.row_count());
        assert_eq!(first(&app) % columns, 0);
    }

    #[test]
    fn a_folder_says_how_much_it_holds_once_it_has_been_added_up() {
        let scratch = Directory::new("folder-size");
        fs::create_dir(scratch.path.join("Bilder")).expect("a folder");
        seeddesk_atomic_file::write(scratch.path.join("Bilder/one.bin"), vec![0_u8; 3000])
            .expect("a file");
        scratch.write("notes.txt", "hello");
        let mut app = fixture_app(&scratch.path);
        let folder = app.row(0).expect("the folder").clone();
        assert_eq!(
            app.size_text(&folder),
            "",
            "nothing is claimed before it is measured"
        );

        app.queue_visible_work();
        let asked = app.take_size_jobs();
        assert_eq!(asked.len(), 1, "only the folder is measured, not the file");
        assert_eq!(asked[0].path, folder.path);
        assert_eq!(
            app.size_text(&folder),
            "\u{2026}",
            "and it says it is working"
        );
        app.queue_visible_work();
        assert!(
            app.take_size_jobs().is_empty(),
            "one measurement is asked for once"
        );

        assert!(app.measured(measured_entry(
            folder.path.clone(),
            1000,
            1,
            false,
            asked[0].generation,
        )));
        assert_eq!(app.size_text(&folder), "\u{2265} 1.0 kB");
        assert!(app.measured(measured_entry(
            folder.path.clone(),
            3000,
            1,
            true,
            asked[0].generation,
        )));
        assert_eq!(app.size_text(&folder), "3.0 kB");
        assert!(!app.measuring(&folder.path));
        assert_eq!(app.summary(), "2 items · 3.0 kB · Bilder (3.0 kB)");
    }

    #[test]
    fn a_remembered_size_shows_at_once_marked_until_the_walk_replaces_it() {
        let scratch = Directory::new("remembered-size");
        fs::create_dir(scratch.path.join("Bilder")).expect("a folder");
        scratch.write("notes.txt", "hello");
        let mut app = fixture_app(&scratch.path);
        let folder = app.row(0).expect("the folder").clone();
        app.queue_visible_work();
        let asked = app.take_size_jobs();
        let measured = |bytes: u64, done: bool, remembered: bool| Measured {
            path: folder.path.clone(),
            bytes,
            items: 1_000,
            done,
            complete: done,
            remembered,
            generation: asked[0].generation,
        };
        assert!(app.measured(measured(4000, false, true)));
        assert_eq!(app.size_text(&folder), "\u{2248} 4.0 kB");
        assert_eq!(
            app.summary(),
            "2 items \u{b7} \u{2248} 4.0 kB \u{b7} Bilder (\u{2248} 4.0 kB)",
            "a total with a remembered size in it is an estimate, not a floor"
        );
        assert!(
            app.measuring(&folder.path),
            "a remembered size is still walked again"
        );
        assert!(app.measured(measured(3000, true, false)));
        assert_eq!(app.size_text(&folder), "3.0 kB");
        assert_eq!(
            app.summary(),
            "2 items \u{b7} 3.0 kB \u{b7} Bilder (3.0 kB)"
        );
    }

    #[test]
    fn a_measurement_of_a_directory_the_window_has_left_is_dropped() {
        let scratch = Directory::new("stale-measurement");
        fs::create_dir(scratch.path.join("Bilder")).expect("a folder");
        let mut app = fixture_app(&scratch.path);
        app.queue_visible_work();
        let asked = app.take_size_jobs();
        assert_eq!(asked.len(), 1);
        let folder = asked[0].path.clone();
        let stale = asked[0].generation;

        app.go(&scratch.path.join("Bilder"));

        app.finish_fixture_listing();
        assert!(!app.measured(measured_entry(folder, 5000, 1, true, stale)));
    }

    #[test]
    fn a_folder_left_half_measured_is_measured_again_when_it_is_come_back_to() {
        let scratch = Directory::new("half-measured");
        fs::create_dir(scratch.path.join("Bilder")).expect("a folder");
        let mut app = fixture_app(&scratch.path);
        app.queue_visible_work();
        let asked = app.take_size_jobs();
        let folder = asked[0].path.clone();
        assert!(app.measured(measured_entry(
            folder.clone(),
            1000,
            1,
            false,
            asked[0].generation,
        )));

        app.go(&folder);
        app.finish_fixture_listing();
        app.go_back();
        app.queue_visible_work();
        let again = app.take_size_jobs();
        assert_eq!(again.len(), 1, "the folder is added up again");
        assert_eq!(again[0].path, folder);
        assert_ne!(again[0].generation, asked[0].generation);
    }

    #[test]
    fn ordering_by_size_follows_the_measurements_in_as_they_arrive() {
        let scratch = Directory::new("size-order");
        for (name, bytes) in [("aaa-small", 10), ("zzz-large", 9000)] {
            fs::create_dir(scratch.path.join(name)).expect("a folder");
            seeddesk_atomic_file::write(scratch.path.join(name).join("in.bin"), vec![0_u8; bytes])
                .expect("a file");
        }
        let mut app = fixture_app(&scratch.path);
        app.sort_by(Column::Size);
        assert_eq!(
            app.row_names(),
            vec!["aaa-small", "zzz-large"],
            "by name, while neither folder has been added up"
        );

        app.work_now();
        assert_eq!(
            app.row_names(),
            vec!["zzz-large", "aaa-small"],
            "the larger folder is first when the column reads down"
        );
        app.sort_by(Column::Size);
        assert_eq!(app.row_names(), vec!["aaa-small", "zzz-large"]);
    }

    #[test]
    fn every_view_asks_for_what_is_in_the_files_it_can_see() {
        let scratch = Directory::new("preview-asking");
        scratch.write("notes.txt", "hello\nthere");
        fs::create_dir(scratch.path.join("Bilder")).expect("a folder");
        let mut app = fixture_app(&scratch.path);

        app.queue_visible_work();
        let asked = app.take_preview_jobs();
        assert_eq!(asked.len(), 1, "the file, and not the folder");
        assert_eq!(asked[0].stamp.path, scratch.path.join("notes.txt"));
        assert!(!asked[0].whole, "a row's small mark shows no text");
        let mark = asked[0].clone();

        app.set_view(View::Preview);
        app.queue_visible_work();
        let asked = app.take_preview_jobs();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].whole, "a tile shows the first lines");
        app.set_view(View::Grid);
        app.queue_visible_work();
        assert!(
            app.take_preview_jobs().is_empty(),
            "the same file was asked for twice"
        );

        let entry = app.row(1).expect("the file").clone();
        assert!(app.awaiting_preview(&entry));
        assert!(
            !app.previewed(mark.make_now()),
            "what the mark learnt changes no tile"
        );
        assert!(
            app.awaiting_preview(&entry),
            "and the tile is still waited for"
        );
        assert!(app.previewed(made_preview(
            Stamp::of(&entry),
            asked[0].generation,
            Preview::Lines(vec!["hello".to_owned()]),
        )));
        assert_eq!(
            app.preview_of(&entry),
            Some(&Preview::Lines(vec!["hello".to_owned()]))
        );
        app.queue_visible_work();
        assert!(
            app.take_preview_jobs().is_empty(),
            "what has been made is not made again"
        );
    }

    #[test]
    fn the_list_repaints_for_a_picture_and_for_nothing_else() {
        let scratch = Directory::new("preview-list-repaint");
        scratch.write("notes.txt", "hello");
        let mut app = fixture_app(&scratch.path);
        app.queue_visible_work();
        let job = app.take_preview_jobs().pop().unwrap();
        assert!(!app.previewed(job.clone().make_now()));
        let entry = app.row(0).unwrap().clone();
        assert_eq!(app.preview_of(&entry), None, "its words were not read");
        app.queue_visible_work();
        assert!(app.take_preview_jobs().is_empty(), "and it is asked once");

        app.reread();
        app.finish_fixture_listing();
        app.queue_visible_work();
        let job = app.take_preview_jobs().pop().unwrap();
        let picture = crate::picture::Picture::new(1, 1, vec![0xff00_00ff]).unwrap();
        assert!(app.previewed(made_preview(
            job.stamp,
            job.generation,
            Preview::Picture(Arc::new(picture)),
        )));
    }

    #[test]
    fn what_was_scrolled_past_unread_is_asked_for_again_when_it_comes_back() {
        let scratch = Directory::new("preview-scrolled");
        for index in 0..200 {
            scratch.write(format!("notes-{index:03}.txt"), "hello");
        }
        let mut app = fixture_app(&scratch.path);
        app.set_view(View::Preview);
        let frontier = crate::preview::Frontier::new(app.generation());
        app.queue_visible_work();
        let first = app.row(0).unwrap().clone();
        app.admit_visible_previews(&frontier);
        assert!(app.awaiting_preview(&first));
        let shown = app.making.len();

        app.land_on(199);
        app.queue_visible_work();
        app.admit_visible_previews(&frontier);
        assert!(
            !app.awaiting_preview(&first),
            "nothing reads what was scrolled past"
        );
        assert!(
            app.making.len() <= shown + 1,
            "only what is on screen is waited for"
        );

        app.land_on(0);
        app.queue_visible_work();
        assert!(app.awaiting_preview(&first));
        app.admit_visible_previews(&frontier);
        let (job, _) = frontier.take().unwrap();
        assert_eq!(job.stamp.path, first.path, "and it is read first again");
    }

    #[test]
    fn a_stale_preview_cannot_consume_a_new_request_for_the_same_path() {
        let scratch = Directory::new("preview-stale-generation");
        scratch.write("notes.txt", "kept");
        fs::create_dir(scratch.path.join("elsewhere")).unwrap();
        let mut app = fixture_app(&scratch.path);
        app.set_view(View::Preview);
        app.queue_visible_work();
        let old = app.take_preview_jobs().pop().unwrap();
        app.go(&scratch.path.join("elsewhere"));
        app.finish_fixture_listing();
        app.go_back();
        app.queue_visible_work();
        let current = app.take_preview_jobs().pop().unwrap();
        assert_eq!(current.stamp.path, old.stamp.path);
        assert_ne!(current.generation, old.generation);
        let entry = app
            .rows()
            .find(|entry| entry.path == current.stamp.path)
            .unwrap()
            .clone();
        assert!(!app.previewed(made_preview(
            old.stamp,
            old.generation,
            Preview::Lines(vec!["stale".into()]),
        )));
        assert!(app.awaiting_preview(&entry));
        assert_eq!(app.preview_of(&entry), None);
        assert!(app.previews.is_empty());
        assert!(app.previewed(made_preview(
            current.stamp,
            current.generation,
            Preview::Lines(vec!["current".into()]),
        )));
        assert!(!app.awaiting_preview(&entry));
        assert_eq!(
            app.preview_of(&entry),
            Some(&Preview::Lines(vec!["current".into()]))
        );
    }

    #[test]
    fn preview_revision_detects_subsecond_edits_and_inode_replacement() {
        use std::fs::{File, FileTimes};
        use std::time::{Duration, UNIX_EPOCH};
        let scratch = Directory::new("precise-preview-revision");
        let path = scratch.path.join("notes.txt");
        seeddesk_atomic_file::write(&path, "old").unwrap();
        let at =
            |nanos| FileTimes::new().set_modified(UNIX_EPOCH + Duration::new(1_700_000_000, nanos));
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(at(100_000_000))
            .unwrap();
        let mut app = fixture_app(&scratch.path);
        app.set_view(View::Preview);
        app.queue_visible_work();
        let old = app.take_preview_jobs().pop().unwrap();
        assert!(app.previewed(made_preview(
            old.stamp.clone(),
            old.generation,
            Preview::Lines(vec!["old".into()]),
        )));
        let date = app.row(0).unwrap().modified;
        app.reload();
        app.finish_fixture_listing();
        app.queue_visible_work();
        assert!(app.take_preview_jobs().is_empty());
        #[allow(clippy::disallowed_methods)]
        std::fs::write(&path, "new").unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(at(900_000_000))
            .unwrap();
        app.reload();
        app.finish_fixture_listing();
        assert_eq!(app.row(0).unwrap().modified, date);
        assert_eq!(app.preview_of(app.row(0).unwrap()), None);
        app.queue_visible_work();
        let changed = app.take_preview_jobs().pop().unwrap();
        assert_ne!(changed.stamp, old.stamp);
        let replacement = scratch.path.join("replacement");
        seeddesk_atomic_file::write(&replacement, "end").unwrap();
        File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_times(at(900_000_000))
            .unwrap();
        std::fs::rename(replacement, &path).unwrap();
        app.reload();
        app.finish_fixture_listing();
        app.queue_visible_work();
        assert_ne!(app.take_preview_jobs().pop().unwrap().stamp, changed.stamp);
        assert_eq!(app.row(0).unwrap().modified, date);
    }

    #[test]
    fn overlapping_versions_of_one_preview_keep_their_own_stamps_in_either_order() {
        for newest_first in [false, true] {
            let scratch = Directory::new("preview-overlapping-versions");
            let path = scratch.path.join("notes.txt");
            seeddesk_atomic_file::write(&path, "old").unwrap();
            let mut app = fixture_app(&scratch.path);
            app.set_view(View::Preview);
            app.queue_visible_work();
            let old = app.take_preview_jobs().pop().unwrap();
            let old_entry = app.row(0).unwrap().clone();
            seeddesk_atomic_file::write(&path, "new content").unwrap();
            app.reload();
            app.finish_fixture_listing();
            app.queue_visible_work();
            let new = app.take_preview_jobs().pop().unwrap();
            let new_entry = app.row(0).unwrap().clone();
            assert_eq!(old.generation, new.generation);
            assert_ne!(old.stamp, new.stamp);
            assert_eq!(app.making.len(), 2);
            let mut replies = vec![
                made_preview(
                    old.stamp,
                    old.generation,
                    Preview::Lines(vec!["old".into()]),
                ),
                made_preview(
                    new.stamp,
                    new.generation,
                    Preview::Lines(vec!["new content".into()]),
                ),
            ];
            if newest_first {
                replies.reverse();
            }
            for reply in replies {
                let stamp = reply.stamp.clone();
                let expected = reply.preview.clone();
                assert!(app.previewed(reply.clone()));
                assert_eq!(app.previews.get(&stamp), Some(&expected));
                assert!(!app.making.contains_key(&stamp));
                assert!(
                    !app.previewed(reply),
                    "a duplicate reply was already consumed"
                );
            }
            assert!(app.making.is_empty());
            assert_eq!(
                app.preview_of(&old_entry),
                Some(&Preview::Lines(vec!["old".into()]))
            );
            assert_eq!(
                app.preview_of(&new_entry),
                Some(&Preview::Lines(vec!["new content".into()]))
            );
        }
    }

    #[test]
    fn a_file_written_since_its_picture_was_made_is_read_again() {
        let scratch = Directory::new("preview-restamped");
        let path = scratch.path.join("notes.txt");
        seeddesk_atomic_file::write(&path, "before").expect("a file");
        let mut app = fixture_app(&scratch.path);
        app.set_view(View::Preview);
        app.work_now();
        let entry = app.row(0).expect("the file").clone();
        assert_eq!(
            app.preview_of(&entry),
            Some(&Preview::Lines(vec!["before".to_owned()]))
        );

        seeddesk_atomic_file::write(&path, "after it was written again").expect("the file again");
        app.reload();
        app.finish_fixture_listing();
        app.queue_visible_work();
        assert_eq!(
            app.take_preview_jobs().len(),
            1,
            "the file is not the one that was read"
        );
    }

    #[test]
    fn a_preview_nothing_asked_for_is_dropped() {
        let (_scratch, mut app) = window("preview-unasked");
        app.set_view(View::Grid);
        let entry = app.row(1).expect("a file").clone();
        assert!(!app.previewed(made_preview(Stamp::of(&entry), 1, Preview::Nothing)));
        assert_eq!(app.preview_of(&entry), None);
    }

    #[test]
    fn scrolling_through_a_folder_keeps_so_many_previews_and_everything_on_screen() {
        let scratch = Directory::new("preview-cache");
        for index in 0..160 {
            scratch.write(format!("file{index:04}.txt"), "x");
        }
        let mut app = fixture_app(&scratch.path);
        app.previews = crate::preview::cache::Cache::within(1, 40);
        app.set_view(View::Preview);
        let on_screen = |app: &App| {
            layout::table(app)
                .drawn()
                .filter_map(|index| app.row(index))
                .all(|entry| app.preview_of(entry).is_some())
        };
        while app.scroll.offset() * app.columns() + app.page() < app.row_count() {
            app.work_now();
            assert!(on_screen(&app), "what is on screen stays");
            app.scroll_by(1);
        }
        app.work_now();
        assert!(on_screen(&app));
        let kept = app
            .rows()
            .filter(|entry| app.preview_of(entry).is_some())
            .count();
        assert!(kept <= 40, "{kept} were kept");
    }

    #[test]
    fn only_what_is_on_screen_is_asked_about() {
        let scratch = Directory::new("visible-only");
        for index in 0..300 {
            fs::create_dir(scratch.path.join(format!("folder{index:03}"))).expect("a folder");
        }
        let mut app = fixture_app(&scratch.path);
        app.queue_visible_work();
        let asked = app.take_size_jobs();
        let drawn = layout::compute(&app).list.rows.len();
        assert!(drawn <= app.page() + app.columns());
        assert_eq!(asked.len(), drawn, "a screenful, not a directory full");

        app.scroll_by(1000);
        app.queue_visible_work();
        let after = app.take_size_jobs();
        assert!(
            !after.is_empty(),
            "scrolling asks about what was scrolled to"
        );
        assert!(
            after.iter().all(|job| !asked.contains(job)),
            "and about nothing it already asked about"
        );
    }

    #[test]
    fn rereading_a_directory_measures_it_again_and_walking_back_does_not() {
        let scratch = Directory::new("reread");
        fs::create_dir(scratch.path.join("Bilder")).expect("a folder");
        seeddesk_atomic_file::write(scratch.path.join("Bilder/one.bin"), vec![0_u8; 2000])
            .expect("a file");
        let mut app = fixture_app(&scratch.path);
        app.work_now();
        let folder = app.row(0).expect("the folder").clone();
        assert_eq!(app.size_text(&folder), "2.0 kB");

        app.go(&scratch.path.join("Bilder"));
        app.finish_fixture_listing();
        app.go_back();
        app.queue_visible_work();
        assert!(app.take_size_jobs().is_empty());
        assert_eq!(
            app.size_text(&app.row(0).expect("the folder").clone()),
            "2.0 kB"
        );

        seeddesk_atomic_file::write(scratch.path.join("Bilder/two.bin"), vec![0_u8; 1000])
            .expect("another file");
        app.activate(Target::Refresh, false);
        app.work_now();
        assert_eq!(
            app.size_text(&app.row(0).expect("the folder").clone()),
            "3.0 kB"
        );
    }

    #[test]
    fn a_folder_size_update_keeps_the_scroll_position_when_rows_reorder() {
        let scratch = Directory::new("size-refresh-scroll");
        for index in 0..80 {
            fs::create_dir(scratch.path.join(format!("folder{index:03}"))).unwrap();
        }
        let mut app = fixture_app(&scratch.path);
        app.resized(800, 400);
        app.activate(Target::Heading(Column::Size), false);
        app.select(0);
        let selected = app.selection().unwrap().path.clone();
        app.scroll_by(12);
        let offset = app.scroll.offset();
        assert!(offset > 0);
        app.queue_visible_work();
        let job = app.take_size_jobs().pop().unwrap();
        assert!(app.measured(measured_entry(
            job.path.clone(),
            5000,
            1,
            true,
            job.generation,
        )));
        assert_eq!(app.row(0).unwrap().path, job.path);
        assert_eq!(app.selection().unwrap().path, selected);
        assert_eq!(app.scroll.offset(), offset);
    }

    #[test]
    fn local_refresh_keeps_the_scroll_position_in_every_view() {
        for view in View::ALL {
            let scratch =
                Directory::new(&format!("refresh-scroll-{}", super::ui::view_label(view)));
            for index in 0..160 {
                scratch.write(format!("file{index:03}.txt"), b"x");
            }
            let mut app = fixture_app(&scratch.path);
            app.resized(800, 400);
            app.set_view(view);
            app.scroll_by(isize::try_from(layout::table(&app).visible + 12).unwrap());
            let offset = app.scroll.offset();
            assert!(offset > 0);
            assert_eq!(app.selected, Some(0));
            let selected = app.selection().unwrap().path.clone();

            app.reload();
            app.finish_fixture_listing();
            assert_eq!(app.scroll.offset(), offset, "{view:?}: unchanged directory");
            seeddesk_atomic_file::write(&selected, b"updated file contents").unwrap();
            app.reload();
            app.finish_fixture_listing();
            assert_eq!(app.selection().unwrap().size, 21);
            assert_eq!(app.scroll.offset(), offset, "{view:?}: file updated");

            scratch.write("added.txt", b"new");
            app.reload();
            app.finish_fixture_listing();
            assert_eq!(app.selection().unwrap().path, selected);
            assert_eq!(app.selected, Some(1));
            assert_eq!(app.scroll.offset(), offset, "{view:?}: file inserted");
            fs::remove_file(selected).unwrap();
            app.reload();
            app.finish_fixture_listing();
            assert_eq!(app.selected, Some(0));
            assert_eq!(app.scroll.offset(), offset, "{view:?}: selection removed");

            let remaining = offset * app.columns();
            let removed: Vec<_> = app.rows().skip(remaining).map(|e| e.path.clone()).collect();
            for path in removed {
                fs::remove_file(path).unwrap();
            }
            app.reload();
            app.finish_fixture_listing();
            let table = layout::table(&app);
            assert_eq!(table.lines(), offset);
            let last = table.extent().furthest();
            assert!(last > 0 && last < offset, "{view:?}: {last} vs {offset}");
            assert_eq!(app.scroll.offset(), last, "{view:?}: directory shortened");

            app.press_key(Key::Home);
            app.finish_fixture_listing();
            assert_eq!(app.scroll.offset(), 0);
            app.scroll_by(12);
            let child = scratch.path.join("child");
            fs::create_dir(&child).unwrap();
            seeddesk_atomic_file::write(child.join("inside.txt"), b"inside").unwrap();
            app.go(&child);
            app.finish_fixture_listing();
            assert_eq!(app.scroll.offset(), 0, "navigation starts at the top");
            assert_eq!(app.selection().unwrap().name, "inside.txt");
        }
    }

    #[test]
    fn deferred_refresh_keeps_the_scroll_position_when_the_reply_arrives() {
        let (_scratch, mut app) = window("deferred-refresh-scroll");
        let template = app.row(0).unwrap().clone();
        let remote =
            PathBuf::from("/run/seeddesk-filesystems/fixture/0123456789abcdef0123456789abcdef");
        let entries: Vec<_> = (0..160)
            .map(|index| {
                let mut entry = template.clone();
                entry.name = format!("file{index:03}.txt");
                entry.path = remote.join(&entry.name);
                entry
            })
            .collect();
        app.go(&remote);
        app.finish_fixture_listing();
        app.directory_listed(
            app.pending_listing_request.unwrap(),
            remote.clone(),
            Ok(entries.clone()),
        );
        app.resized(800, 400);
        for view in View::ALL {
            app.set_view(view);
            app.select(0);
            app.scroll_by(8);
            app.reload();
            app.finish_fixture_listing();
            let request = app.pending_listing_request.unwrap();
            app.scroll_by(4);
            let offset = app.scroll.offset();
            assert!(offset > 0);
            let mut updated = entries.clone();
            updated[0].size += 10;
            app.directory_listed(request, remote.clone(), Ok(updated));
            assert_eq!(app.scroll.offset(), offset, "{view:?}: worker reply");
            assert_eq!(app.selected, Some(0));
            assert_eq!(app.selection().unwrap().size, entries[0].size + 10);
        }
        app.reload();
        app.finish_fixture_listing();
        app.directory_listed(app.pending_listing_request.unwrap(), remote, Ok(Vec::new()));
        assert_eq!(
            app.scroll.offset(),
            0,
            "an empty directory has no scroll extent"
        );
        assert_eq!(app.selected, None);
    }

    #[test]
    fn trash_refresh_keeps_the_scroll_position_in_every_view() {
        let fixture = crate::trash::tests::Fixture::new("trash-refresh-scroll");
        let source = fixture.root.join("file.txt");
        seeddesk_atomic_file::write(&source, b"kept").unwrap();
        let template = fixture.put(&source).unwrap();
        let items: Vec<_> = (0..160)
            .map(|index| {
                let mut item = template.clone();
                item.entry.name = format!("file{index:03}.txt");
                item.entry.path.set_file_name(&item.entry.name);
                item
            })
            .collect();
        let (_scratch, mut app) = window("trash-refresh-scroll-window");
        app.go(Path::new(crate::trash::VIEW));
        app.finish_fixture_listing();
        app.trash_listed(
            app.pending_listing_request.unwrap(),
            crate::trash::Listing {
                items: items.clone(),
                failures: Vec::new(),
                ..crate::trash::Listing::default()
            },
        );
        app.resized(800, 400);
        for view in View::ALL {
            app.set_view(view);
            app.select(0);
            app.scroll_by(12);
            let offset = app.scroll.offset();
            assert!(offset > 0);
            app.reload();
            app.finish_fixture_listing();
            app.trash_listed(
                app.pending_listing_request.unwrap(),
                crate::trash::Listing {
                    items: items.clone(),
                    failures: Vec::new(),
                    ..crate::trash::Listing::default()
                },
            );
            assert_eq!(app.scroll.offset(), offset, "{view:?}: Trash reply");
            assert_eq!(app.selected, Some(0));
        }
    }

    #[test]
    fn a_list_longer_than_the_window_scrolls_and_never_past_its_ends() {
        let scratch = Directory::new("scrolling");
        for index in 0..200 {
            scratch.write(format!("file{index:03}.txt"), "x");
        }
        let mut app = fixture_app(&scratch.path);
        assert_eq!(app.row_count(), 200);
        let page = app.page();
        assert!(page > 0 && page < 200);

        app.scroll_by(-5);
        assert_eq!(
            app.scroll.offset(),
            0,
            "there is nothing above the first row"
        );
        app.scroll_by(1000);
        assert_eq!(
            app.scroll.offset(),
            200 - page,
            "and nothing below the last screenful"
        );

        app.select(0);
        app.press_key(Key::End);
        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(199));
        assert!(
            app.scroll.offset() + page > 199,
            "the selection is on the screen"
        );
        app.press_key(Key::Home);
        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(0));
        assert_eq!(app.scroll.offset(), 0);
        app.press_key(Key::PageDown);
        app.finish_fixture_listing();
        assert_eq!(app.selected, Some(page));
    }

    #[test]
    fn a_window_made_shorter_keeps_the_list_inside_it() {
        let scratch = Directory::new("resize");
        for index in 0..60 {
            scratch.write(format!("file{index:02}.txt"), "x");
        }
        let mut app = fixture_app(&scratch.path);
        app.scroll_by(1000);
        let scrolled = app.scroll.offset();
        app.resized(600, 1400);
        assert!(
            app.scroll.offset() <= scrolled,
            "a taller window shows more, not less"
        );
        app.resized(600, 320);
        assert!(app.scroll.offset() + app.page() <= app.row_count());
    }

    #[test]
    fn the_scrollbar_is_taken_hold_of_and_the_list_follows_it() {
        let scratch = Directory::new("scrollbar-drag");
        for index in 0..200 {
            scratch.write(format!("file{index:03}.txt"), "x");
        }
        let mut app = fixture_app(&scratch.path);
        let layout = layout::compute(&app);
        let bar = layout.list.table.bar.track;
        assert!(!bar.is_empty(), "200 rows do not fit");

        app.pointer_moved(f64::from(bar.x + 4), f64::from(bar.y + 4));
        assert_eq!(app.hovered(), Some(Target::Scrollbar));
        app.press();
        assert_eq!(
            app.scroll.offset(),
            0,
            "taking hold at the top stays at the top"
        );

        app.pointer_moved(f64::from(bar.x + 4), f64::from(bar.bottom() - 2));
        assert_eq!(
            app.scroll.offset(),
            200 - app.page(),
            "and dragging to the bottom is the end of the list"
        );

        app.pointer_moved(0.0, f64::from(bar.y + bar.height / 2));
        assert!(app.scroll.offset() > 0 && app.scroll.offset() < 200 - app.page());
        app.release(0);
        app.finish_fixture_listing();
        let held = app.scroll.offset();
        app.pointer_moved(0.0, f64::from(bar.bottom() - 2));
        assert_eq!(
            app.scroll.offset(),
            held,
            "and letting go stops it following"
        );
    }

    #[test]
    fn one_disk_operation_at_a_time_is_started() {
        let (scratch, mut app) = window("one-at-a-time");
        let mounted = scratch.path.join("Bilder");
        serve_disks(&mut app, &mounted);
        app.take_requests();
        app.activate(Target::VolumeAction(0), false);
        app.type_text("first");
        app.confirm_dialog();
        assert_eq!(device_work(&mut app).len(), 1);
        assert!(app.busy.is_some());

        app.activate(Target::VolumeSecondary(1), false);
        assert!(device_work(&mut app).is_empty());
        assert!(app.notice.text().contains("One thing at a time"));

        app.activate(Target::VolumeAction(1), false);
        assert_eq!(app.directory, mounted);
        assert!(
            !app.notice.text().contains("One thing at a time"),
            "going somewhere is not an operation that has to wait"
        );
    }

    #[test]
    fn an_empty_directory_has_nothing_selected_and_says_so() {
        let scratch = Directory::new("empty");
        let app = fixture_app(&scratch.path);
        assert_eq!(app.row_count(), 0);
        assert_eq!(app.selected, None);
        assert!(app.selection().is_none());
        assert_eq!(app.summary(), "0 items");
    }

    #[test]
    fn the_first_listing_of_a_window_opened_where_the_worker_reads_arrives_usable() {
        let (scratch, _) = window("remote-first-arrival");
        let remote =
            PathBuf::from("/run/seeddesk-filesystems/fixture/0123456789abcdef0123456789abcdef");
        let mut entries = files::list(&scratch.path).unwrap();
        for entry in &mut entries {
            entry.path = remote.join(entry.path.file_name().unwrap());
        }
        let mut app = App::fixture(
            Text::new().expect("the font"),
            scratch.path.clone(),
            remote.clone(),
        );
        let request =
            app.take_request_matching("initial remote listing", |request| match request {
                Request::ListDirectory { request, path, .. } if path == remote => Some(request),
                _ => None,
            });
        app.directory_listed(request, remote, Ok(entries));
        assert!(app.row_count() > 0, "the listing was taken");
    }

    #[test]
    fn local_reload_during_a_press_keeps_the_original_file_identity() {
        let (scratch, mut app) = window("stable-local-reload");
        let first = app.row(0).unwrap().path.clone();
        let row = layout::table(&app).row(0);
        app.pointer_moved(f64::from(row.x + 5), f64::from(row.y + 5));
        app.press();
        fs::create_dir(scratch.path.join("AAA-new-folder")).unwrap();
        app.reload();
        app.finish_fixture_listing();
        assert_eq!(app.row(0).unwrap().path, first);
        app.release(100);
        app.finish_fixture_listing();
        assert_eq!(app.selection().unwrap().path, first);
        app.pointer_left();
        assert_eq!(app.row(0).unwrap().name, "AAA-new-folder");
        assert_eq!(
            app.selection().unwrap().path,
            first,
            "selection follows identity when rows reorder"
        );
    }

    #[test]
    fn size_observations_cannot_reorder_rows_during_hover_or_a_held_press() {
        let scratch = Directory::new("stable-size-reorder");
        for name in ["aaa-small", "zzz-large"] {
            fs::create_dir(scratch.path.join(name)).unwrap();
        }
        let mut app = fixture_app(&scratch.path);
        app.sort_by(Column::Size);
        let row = layout::table(&app).row(0);
        app.pointer_moved(f64::from(row.x + 5), f64::from(row.y + 5));
        app.press();
        for (name, bytes) in [("zzz-large", 9000), ("aaa-small", 10)] {
            app.measured(measured_entry(
                scratch.path.join(name),
                bytes,
                1,
                true,
                app.generation.load(std::sync::atomic::Ordering::Relaxed),
            ));
        }
        assert_eq!(app.row_names(), ["aaa-small", "zzz-large"]);
        app.release(100);
        app.finish_fixture_listing();
        assert_eq!(app.selection().unwrap().name, "aaa-small");
        app.pointer_left();
        assert_eq!(app.row_names(), ["zzz-large", "aaa-small"]);
        assert_eq!(app.selection().unwrap().name, "aaa-small");
    }

    #[test]
    fn remote_refresh_keeps_rows_usable_and_in_place_until_the_pointer_leaves() {
        let (scratch, mut app) = window("remote-row-arrival");
        let path = app.directory.clone();
        let entries = files::list(&scratch.path).unwrap();
        let row = layout::table(&app).row(0);
        app.pointer_moved(f64::from(row.x + 5), f64::from(row.y + 5));
        let before = app
            .rows()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>();
        let mut fewer = entries;
        fewer.retain(|entry| entry.name != "notes.txt");
        app.apply_directory_listing(path, Ok(fewer));
        assert_eq!(
            app.rows()
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>(),
            before
        );
        app.pointer_left();
        assert_eq!(app.row_count(), before.len() - 1);
    }

    #[test]
    fn what_earlier_visits_are_remembered_from_is_bounded_by_entries() {
        let (scratch, mut app) = window("remembered-bound");
        let listing = |count: usize, at: &Path| {
            (0..count)
                .map(|i| entry_of(at.join(format!("f{i}")), files::Kind::File, 0))
                .collect::<Vec<_>>()
        };
        let remote = |i: usize| {
            PathBuf::from(format!(
                "/run/seeddesk-filesystems/fixture/{:0>32}",
                i.to_string()
            ))
        };
        for i in 0..(super::REMEMBERED_DIRECTORIES + 8) {
            app.go(&remote(i));
            app.finish_fixture_listing();
            app.take_requests();
            app.apply_directory_listing(remote(i), Ok(listing(3, &remote(i))));
        }
        assert!(
            app.remembered.len() <= super::REMEMBERED_DIRECTORIES,
            "more directories were remembered than the bound allows"
        );
        assert_eq!(app.remembered.len(), app.remembered_order.len());
        assert!(app
            .remembered
            .contains_key(&remote(super::REMEMBERED_DIRECTORIES + 7)));
        assert!(!app.remembered.contains_key(&remote(0)));

        let huge = remote(1000);
        app.go(&huge);
        app.finish_fixture_listing();
        app.take_requests();
        app.apply_directory_listing(
            huge.clone(),
            Ok(listing(super::REMEMBERED_ENTRY_LIMIT + 1, &huge)),
        );
        assert!(!app.remembered.contains_key(&huge));

        for i in 0..6 {
            let at = remote(2000 + i);
            app.go(&at);
            app.finish_fixture_listing();
            app.take_requests();
            app.apply_directory_listing(
                at.clone(),
                Ok(listing(super::REMEMBERED_ENTRY_LIMIT, &at)),
            );
        }
        let held: usize = app.remembered.values().map(Vec::len).sum();
        assert!(
            held <= super::REMEMBERED_ENTRIES,
            "the remembered listings hold {held} entries"
        );
        drop(scratch);
    }

    #[test]
    fn a_directory_being_read_says_so_rather_than_calling_itself_empty() {
        let (scratch, mut app) = window("remote-arrival-message");
        let remote =
            PathBuf::from("/run/seeddesk-filesystems/fixture/0123456789abcdef0123456789abcdef");
        let mut entries = files::list(&scratch.path).unwrap();
        for entry in &mut entries {
            entry.path = remote.join(entry.path.file_name().unwrap());
        }
        app.go(&remote);
        app.finish_fixture_listing();
        assert!(app.reading_directory());
        assert_eq!(
            crate::paint::empty_list_message(&app),
            "Reading this directory…",
            "an unanswered remote directory called itself empty"
        );
        app.take_requests();
        app.apply_directory_listing(remote.clone(), Ok(Vec::new()));
        assert!(!app.reading_directory());
        assert_eq!(
            crate::paint::empty_list_message(&app),
            "This directory is empty.",
            "a directory that really is empty must still say so"
        );

        app.apply_directory_listing(remote.clone(), Ok(entries.clone()));
        let shown = app.row_count();
        assert!(shown > 0, "the fixture directory holds something");
        app.go(&scratch.path);
        app.finish_fixture_listing();
        app.take_requests();
        app.go(&remote);
        app.finish_fixture_listing();
        assert_eq!(app.row_count(), shown);
        assert!(app.showing_remembered());
        assert!(
            crate::paint::status_message(&app)
                .text
                .contains("as it was"),
            "a remembered listing did not say it was unconfirmed: {:?}",
            crate::paint::status_message(&app).text
        );
        app.take_requests();
        app.apply_directory_listing(remote, Ok(entries));
        assert!(!app.showing_remembered());
    }

    #[test]
    fn selection_reconciliation_visits_rows_once_and_stops_when_finished() {
        use std::cell::Cell;
        use std::collections::HashSet;
        for count in [1000, 2000] {
            let rows: Vec<_> = (0..count).map(|i| PathBuf::from(format!("/{i}"))).collect();
            let paths: HashSet<_> = rows.iter().step_by(2).cloned().collect();
            let visits = Cell::new(0);
            let result = super::reconcile_selection(
                rows.iter().map(|p| {
                    visits.set(visits.get() + 1);
                    p.as_path()
                }),
                paths,
            );
            assert_eq!(result.len(), count / 2);
            assert_eq!(visits.get(), count - 1);
        }
        let path = PathBuf::from("/duplicate");
        assert_eq!(
            super::reconcile_selection(
                [path.as_path(), path.as_path()],
                HashSet::from([path.clone()])
            ),
            std::collections::BTreeSet::from([0])
        );
        let visits = Cell::new(0);
        let empty = super::reconcile_selection(
            [path.as_path()]
                .into_iter()
                .inspect(|_| visits.set(visits.get() + 1)),
            HashSet::new(),
        );
        assert!(empty.is_empty());
        assert_eq!(visits.get(), 0);
    }

    #[test]
    fn reconciled_selection_preserves_cursor_anchor_sort_and_missing_fallback() {
        let (_scratch, mut app) = window("selection-linear");
        app.selected_rows = std::collections::BTreeSet::from([1, 2]);
        app.selected = Some(0);
        app.selection_anchor = Some(2);
        let keep = app.remember_selection();
        let cursor = keep.cursor.clone();
        let anchor = keep.anchor.clone();
        let paths = keep.paths.clone();
        app.sort.ascending = !app.sort.ascending;
        app.rebuild(keep);
        assert_eq!(
            app.selected_paths()
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            paths
        );
        assert_eq!(
            app.selected.map(|r| app.entries[app.shown[r]].path.clone()),
            cursor
        );
        assert_eq!(
            app.selection_anchor
                .map(|r| app.entries[app.shown[r]].path.clone()),
            anchor
        );
        let keep = app.remember_selection();
        app.filter.set("Bilder");
        app.rebuild(keep);
        assert_eq!(app.selected_names(), ["Bilder"]);
        use std::os::unix::ffi::OsStringExt;
        let raw = _scratch
            .path
            .join(std::ffi::OsString::from_vec(b"raw-\xff.txt".to_vec()));
        seeddesk_atomic_file::write(&raw, "kept").unwrap();
        app.filter.set("");
        app.reload();
        app.finish_fixture_listing();
        for ascending in [true, false] {
            app.select_all();
            let keep = app.remember_selection();
            let expected = keep.paths.clone();
            assert!(expected.contains(&raw));
            app.sort.ascending = ascending;
            app.rebuild(keep);
            assert_eq!(app.selection_count(), app.row_count());
            assert_eq!(
                app.selected_paths()
                    .into_iter()
                    .collect::<std::collections::HashSet<_>>(),
                expected
            );
        }
    }

    #[test]
    fn an_intentionally_empty_selection_stays_empty_through_a_refresh() {
        let (_scratch, mut app) = window("empty-selection-refresh");
        app.clear_selection();
        app.reload();
        app.finish_fixture_listing();
        assert_eq!(app.selection_count(), 0);
        assert_eq!(app.selected, None);
    }

    #[test]
    fn the_first_item_added_to_an_empty_directory_becomes_selected() {
        let scratch = Directory::new("first-item-after-empty");
        let mut app = fixture_app(&scratch.path);
        scratch.write("new.txt", "new");
        app.reload();
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), ["new.txt"]);
    }

    #[test]
    fn a_directory_that_cannot_be_read_keeps_its_rows_and_says_unreadable() {
        let scratch = Directory::new("unreadable");
        scratch.write("retained.txt", "data");
        let mut app = fixture_app(&scratch.path);
        let before = app.row_names();
        let row = layout::table(&app).row(0);
        app.pointer_moved(f64::from(row.x + 5), f64::from(row.y + 5));
        app.press();
        fs::remove_dir_all(&scratch.path).expect("take the directory away");
        app.reload();
        app.finish_fixture_listing();
        assert_eq!(app.row_names(), before);
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));
        assert!(app.notice.text().contains("unreadable"));
        app.release(100);
        app.finish_fixture_listing();
        assert_eq!(app.selection().unwrap().name, "retained.txt");
    }
    #[test]
    fn a_partly_read_directory_keeps_unread_rows_honestly_and_refuses_changing_them() {
        use seeddesk_app_ui::inventory::ContentState;
        let scratch = Directory::new("partly-read");
        for name in ["a.txt", "b.txt", "c.txt"] {
            scratch.write(name, "data");
        }
        let mut app = fixture_app(&scratch.path);
        assert_eq!(app.location_state(), ContentState::Ready);
        app.reload();
        let request = app.listing_identity().expect("a listing was asked for");
        app.take_requests();
        let mut listing = files::list_detailed(&scratch.path, files::LinkPolicy::Follow).unwrap();
        listing.entries.retain(|entry| entry.name != "c.txt");
        for entry in &mut listing.entries {
            if entry.name == "b.txt" {
                entry.facts = files::Facts::Unreadable("Permission denied".into());
                entry.size = 0;
            }
        }
        listing.coverage.skipped = 1;
        listing
            .coverage
            .problems
            .push("an entry could not be read".into());
        app.directory_read(request, scratch.path.clone(), Ok(listing));

        assert_eq!(
            app.row_names(),
            vec!["a.txt", "b.txt", "c.txt"],
            "c.txt is not proven gone"
        );
        assert_eq!(app.location_state(), ContentState::Failed);
        assert_eq!(app.notice.tone(), Some(Tone::Trouble));
        assert!(app.notice.text().contains("Not everything"));
        let row = |app: &App, name: &str| {
            app.rows()
                .find(|entry| entry.name == name)
                .cloned()
                .unwrap()
        };
        assert!(row(&app, "a.txt").facts_known());
        assert_eq!(app.size_text(&row(&app, "b.txt")), "Details unreadable");
        assert!(
            !row(&app, "c.txt").facts_known(),
            "a retained row says it was not read again"
        );
        assert!(
            !app.summary().contains(" 0 B"),
            "nothing unknown is counted as nought"
        );

        let b = app
            .row_names()
            .iter()
            .position(|name| name == "b.txt")
            .unwrap();
        app.select(b);
        app.begin_rename();
        assert!(app.dialog.is_none(), "an unread entry is not renamed");
        assert!(app.notice.text().contains("could not be read"));
        app.begin_delete();
        assert!(app.dialog.is_none(), "nor moved to Trash");

        app.reload();
        app.finish_fixture_listing();
        assert_eq!(app.location_state(), ContentState::Ready);
        assert!(app.rows().all(files::Entry::facts_known));
    }

    #[test]
    fn larger_text_preserves_a_list_scrolled_away_from_its_selection() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        let scratch = Directory::new("appearance-scroll");
        for index in 0..100 {
            scratch.write(format!("file-{index:03}.txt"), b"text");
        }
        let mut app = fixture_app(&scratch.path);
        app.resized(700, 400);
        app.scroll_by(50);
        assert_eq!(app.scroll.offset(), 50);
        assert_eq!(app.selected, Some(0));
        let before = layout::table(&app).visible;
        let mut selected = Snapshot::default();
        selected.preferences.text_size = TextSize::LARGEST;
        appearance::adopt(selected);
        app.appearance_changed();
        assert_eq!(app.scroll.offset(), 50);
        assert_eq!(app.selected, Some(0));
        assert!(layout::table(&app).visible < before);
    }

    #[test]
    fn every_line_has_room_for_its_letters_at_every_text_size() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        let (_scratch, mut app) = window("text-size-room");
        app.resized(1100, 900);
        serve_disks(&mut app, Path::new("/media/seeddesk/Archiv"));
        app.deliver_network_settled(vec![saved_location("photos", false)]);
        app.space = Some(crate::devices::Space {
            path: app.directory.clone(),
            mount: "/".into(),
            total: 1000,
            available: 400,
        });
        let mut drawn = Vec::new();
        for size in TextSize::CHECKED {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.text_size = size;
            appearance::adopt(snapshot);
            app.appearance_changed();
            let line = app.text.line_height(crate::theme::text_size());
            let small = app.text.line_height(crate::theme::small_text_size());
            for view in [View::Preview, View::Grid] {
                app.set_view(view);
                let list = layout::compute(&app).list;
                let cell = list.rows.first().expect("an entry").0;
                let (art, label, detail) = (list.art(cell), list.label(cell), list.detail(cell));
                let said = format!("{view:?} {size:?}: {art:?} {label:?} {detail:?} in {cell:?}");
                assert!(label.height >= line && detail.height >= small, "{said}");
                assert!(detail.bottom() <= cell.bottom(), "{said}");
                assert!(art.intersect(label).is_empty(), "{said}");
                drawn.push((size.percent(), art.height));
            }
            let sidebar = layout::compute(&app).sidebar;
            let volume = sidebar.volumes.last().expect("a drive");
            let network = sidebar.network.last().expect("a location");
            for (what, area, least) in [
                ("drive", volume.title, line),
                ("drive detail", volume.detail, small),
                ("location", network.title, line),
                ("location detail", network.detail, small),
                ("button", volume.action, small),
                ("disk", sidebar.space.mount, small),
                ("disk detail", sidebar.space.detail, small),
            ] {
                assert!(
                    area.height >= least,
                    "{what} {size:?}: {area:?} for {least}"
                );
            }
            crate::test_helpers::render_pixels(&app, true);
        }
        // Pictures grow with the words beside them.
        assert!(
            drawn[4].1 > drawn[2].1 && drawn[5].1 > drawn[3].1,
            "{drawn:?}"
        );
    }

    #[test]
    fn two_selected_pictures_open_as_one_comparison() {
        let scratch = Directory::new("picture-pair");
        scratch.write("a.PNG", b"a");
        scratch.write("b.webp", b"b");
        scratch.write("c.txt", b"c");
        let mut app = fixture_app(&scratch.path);
        app.select(app.row_index_of("a.PNG"));
        assert!(app.picture_pair().is_none());
        app.toggle_selection(app.row_index_of("b.webp"));
        app.open_entry_menu("b.webp");
        app.press_menu_row(ContextMenuAction::ComparePictures);
        assert_eq!(
            app.take_requests(),
            vec![Request::ComparePictures([
                scratch.path.join("a.PNG"),
                scratch.path.join("b.webp")
            ])]
        );
        app.select(app.row_index_of("a.PNG"));
        app.toggle_selection(app.row_index_of("c.txt"));
        assert!(app.picture_pair().is_none());
    }

    #[test]
    fn the_image_menu_uses_appearance_control_without_changing_file_associations() {
        let scratch = Directory::new("appearance-image-menu");
        let path = scratch.path.join("photo.PNG");
        seeddesk_atomic_file::write(&path, b"The importer will validate the actual image bytes.")
            .unwrap();
        scratch.write("notes.txt", b"text");
        let mut app = fixture_app(&scratch.path);
        app.open_entry_menu("notes.txt");
        assert!(!layout::compute(&app)
            .context_menu
            .unwrap()
            .choices()
            .iter()
            .any(|(_, action, _)| *action == ContextMenuAction::SetBackground));
        app.context_menu = None;
        app.open_entry_menu("photo.PNG");
        app.press_menu_row(ContextMenuAction::SetBackground);
        let requests = app.take_requests();
        assert!(
            matches!(&requests[..], [Request::OpenWith { path: requested, program, always: false, .. }]
            if requested == &path && program.program == "settings" && program.takes_file)
        );
    }

    #[test]
    fn dragging_the_divider_widens_the_sidebar_and_the_list_keeps_its_least() {
        let (_scratch, mut app) = window("divider-drag");
        let sizes = crate::theme::sidebar_sizes();
        let before = layout::compute(&app);
        assert_eq!(
            before.sidebar.area.width,
            seeddesk_ui::appearance::metric(210),
            "where the browser places it"
        );
        let grip = before.split.grip;
        let (x, y) = (f64::from(grip.centre_x()), f64::from(grip.centre_y()));
        app.pointer_moved(x, y);
        assert_eq!(app.hovered(), Some(Target::Divider));
        assert_eq!(
            app.hovered_button_state(),
            None,
            "a divider is not a button"
        );
        assert_eq!(app.cursor(), seeddesk_app_ui::CursorShape::ColumnResize);
        assert!(app.press());
        assert!(app.sidebar_split.is_held());
        assert!(app.pointer_moved(x + 60.0, y));
        assert!(app.release(10));
        assert!(!app.sidebar_split.is_held());
        let after = layout::compute(&app);
        assert_eq!(after.sidebar.area.width, before.sidebar.area.width + 60);
        assert_eq!(after.split.divider.x, after.sidebar.area.right());
        assert_eq!(after.list.area.x, after.split.divider.right());
        assert_eq!(after.list.area.right(), before.list.area.right());
        assert_eq!(after.list.area.width, before.list.area.width - 60);
        assert!(
            app.chosen_selection().is_none(),
            "nothing under the grip was clicked"
        );

        let grip = after.split.grip;
        app.pointer_moved(f64::from(grip.centre_x()), y);
        app.press();
        app.pointer_moved(5_000.0, y);
        app.release(2_000);
        app.finish_fixture_listing();
        let widest = layout::compute(&app);
        assert_eq!(
            widest.list.area.width, sizes.other_least,
            "the list keeps its least"
        );

        let grip = widest.split.grip;
        app.pointer_moved(f64::from(grip.centre_x()), y);
        app.press();
        app.pointer_moved(-5_000.0, y);
        app.release(4_000);
        app.finish_fixture_listing();
        assert_eq!(
            layout::compute(&app).sidebar.area.width,
            sizes.least,
            "and the sidebar keeps its own"
        );
    }

    #[test]
    fn f8_then_the_arrows_move_the_divider() {
        use crate::field_input::Host as _;
        let (_scratch, mut app) = window("divider-keys");
        let sizes = crate::theme::sidebar_sizes();
        let width = |app: &App| layout::compute(app).sidebar.area.width;
        let start = width(&app);
        let fine = seeddesk_ui::appearance::metric(8);
        let coarse = seeddesk_ui::appearance::metric(48);
        app.focus = Focus::Path;
        assert!(app.text_field().is_some(), "the path bar has the keys");
        assert!(app.press_key(Key::F8));
        assert!(app.sidebar_split.has_keys());
        assert!(
            app.text_field().is_none(),
            "the divider has the keys now, not the path bar"
        );
        assert!(app.press_key(Key::Right));
        assert_eq!(width(&app), start + fine);
        assert!(app.press_key_mod(Key::Right, control()));
        assert_eq!(width(&app), start + fine + coarse);
        assert!(app.press_key(Key::Left));
        assert_eq!(width(&app), start + coarse);
        assert!(app.press_key(Key::Home));
        assert_eq!(width(&app), sizes.least);
        assert!(app.press_key(Key::Escape));
        assert_eq!(width(&app), start, "Escape puts it back where it was");
        assert!(!app.sidebar_split.has_keys());
        assert_eq!(
            app.focus,
            Focus::Path,
            "and the path bar has the keys again"
        );
        assert!(app.text_field().is_some());

        assert!(app.press_key(Key::F8));
        assert!(app.press_key(Key::End));
        assert!(app.press_key(Key::Enter));
        assert!(!app.sidebar_split.has_keys());
        assert_eq!(
            layout::compute(&app).list.area.width,
            sizes.other_least,
            "Enter leaves it where the keys took it"
        );
        assert_eq!(
            app.focus,
            Focus::Path,
            "and was the divider's, not the path bar's"
        );

        assert!(app.press_key(Key::F8));
        assert!(app.press_key(Key::F8));
        assert!(!app.sidebar_split.has_keys());
    }

    #[test]
    fn a_double_click_puts_the_divider_back_and_a_press_elsewhere_takes_its_keys() {
        let (_scratch, mut app) = window("divider-double");
        let width = |app: &App| layout::compute(app).sidebar.area.width;
        let start = width(&app);
        let grip = layout::compute(&app).split.grip;
        let y = f64::from(grip.centre_y());
        app.pointer_moved(f64::from(grip.centre_x()), y);
        app.press();
        app.pointer_moved(f64::from(grip.centre_x()) + 40.0, y);
        app.release(1_000);
        app.finish_fixture_listing();
        assert_eq!(width(&app), start + 40);
        assert!(
            app.sidebar_split.has_keys(),
            "a press on the divider hands it the keys"
        );

        let (row, _) = layout::compute(&app).list.rows[1];
        app.pointer_moved(f64::from(row.centre_x()), f64::from(row.centre_y()));
        assert!(app.press());
        assert!(
            !app.sidebar_split.has_keys(),
            "a press elsewhere takes them"
        );
        app.release(1_200);
        app.finish_fixture_listing();
        assert_eq!(width(&app), start + 40, "and moves nothing");

        let x = f64::from(layout::compute(&app).split.grip.centre_x());
        for time in [5_000, 5_150] {
            app.pointer_moved(x, y);
            app.press();
            app.release(time);
            app.finish_fixture_listing();
        }
        assert_eq!(width(&app), start, "a double click puts it back");
        assert_eq!(app.sidebar_split.chosen(), None);
        assert!(!app.sidebar_split.has_keys());

        assert!(app.press_key(Key::F8));
        assert!(app.press_key(Key::Right));
        assert!(app.press_key(Key::Enter));
        let moved = width(&app);
        assert_ne!(moved, start);
        let x = f64::from(layout::compute(&app).split.grip.centre_x());
        for time in [9_000, 9_401] {
            app.pointer_moved(x, y);
            app.press();
            app.release(time);
            app.finish_fixture_listing();
        }
        assert_eq!(
            width(&app),
            moved,
            "two clicks too far apart are two clicks"
        );
    }

    #[test]
    fn the_divider_is_out_of_reach_behind_a_question() {
        let (_scratch, mut app) = window("divider-behind-dialog");
        app.select(1);
        app.press_key(Key::Delete);
        app.finish_fixture_listing();
        assert!(app.dialog.is_some(), "a question stands");
        let grip = layout::compute(&app).split.grip;
        app.pointer_moved(f64::from(grip.centre_x()), f64::from(grip.centre_y()));
        assert_ne!(app.hovered(), Some(Target::Divider));
        assert_eq!(app.sidebar_split.cursor(), None);
        app.press_key(Key::F8);
        app.finish_fixture_listing();
        assert!(!app.sidebar_split.has_keys());
    }
    #[test]
    fn dialog_scrollbar_release_over_close_does_not_close_the_dialog() {
        let (_scratch, mut app) = window("dialog-message-bar");
        app.resized(640, 320);
        app.busy = Some("Restoring…".into());
        app.apply_finished(outcome(
            (0..80)
                .map(|n| format!("Detail line {n}\n"))
                .collect::<String>(),
            true,
        ));
        let frame = layout::compute(&app).dialog.unwrap().frame;
        let thumb = frame.message_bar.thumb;
        app.pointer_moved(f64::from(thumb.centre_x()), f64::from(thumb.centre_y()));
        app.press();
        let track = frame.message_bar.track;
        app.pointer_moved(f64::from(track.centre_x()), f64::from(track.bottom() - 1));
        assert!(app.dialog.as_ref().unwrap().message_scroll.offset() > 0);
        let close = layout::compute(&app).dialog.unwrap().frame.buttons[0];
        app.pointer_moved(f64::from(close.centre_x()), f64::from(close.centre_y()));
        app.release(100);
        assert!(app.dialog.is_some());
        app.press_key(Key::End);
        let end = app.dialog.as_ref().unwrap().message_scroll.offset();
        let frame = layout::compute(&app).dialog.unwrap().frame;
        assert_eq!(end, frame.message_extent.furthest());
        app.press_key(Key::Up);
        assert_eq!(
            app.dialog.as_ref().unwrap().message_scroll.offset(),
            end - 3 * frame.message_line_height
        );
    }
}

mod bulk_rename_flow;
mod commands;
pub(crate) use commands::id as command_id;
mod cross_volume_flow;
mod deletion_flow;
#[cfg(test)]
mod deletion_tests;
mod file_manager_bridge;
pub use file_manager_bridge::FileManagerNavigation;
mod file_search;
mod git_flow;
#[cfg(test)]
mod git_flow_tests;
mod inline_rename;
mod listing_ui;
#[cfg(test)]
mod listing_ui_tests;
mod look_flow;
pub use look_flow::Confirm as LookConfirm;
mod menu_flow;
mod remote;
#[cfg(test)]
mod remote_tests;
mod tabs_flow;
mod transfer_flow;
mod worker_events;

#[cfg(test)]
mod localization_tests;
#[cfg(test)]
mod places_tests;
