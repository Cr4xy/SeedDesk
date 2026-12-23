//! All keyring I/O goes through Command/Update channels (`App::apply`) so the UI stays responsive
//! while a keyring hangs.
//! Secrets are fetched only on Show (so saving never overwrites an unrevealed secret) and never
//! leave the secret box (diagnostics and Point-at report only character count).

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Instant;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::whole_pixel;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::localtime::{self, TimeZone};
use seeddesk_app_ui::CursorShape;
use seeddesk_app_widgets::field::{Field, Outcome as FieldOutcome};
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::keys;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_app_widgets::split_pane::{self, Kept, Memory, Orientation, SplitPane};
use seeddesk_app_widgets::status_line::{Status, Words};
use seeddesk_app_window::shell::{self as window_shell, calloop::channel};
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldCommand, TextFieldModifiers};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

pub use seeddesk_app_widgets::keys::{text_field_key, Key};

use crate::page::{Page, PageId};
use crate::pages::keyrings::dialog::{self, Dialog};
use crate::pages::keyrings::keyring::{
    self, AttributeChange, AttributeEdit, Command, LabelEdit, RetryGate, SaveFailure, SaveRequest,
    Update,
};
use crate::pages::keyrings::layout;
use crate::pages::keyrings::model::{Contents, Item, Keyring};
use crate::pages::keyrings::theme;
use crate::pages::keyrings::widget::WidgetSource;
use crate::pages::Environment;
use crate::service_locale::{self as loc, DeferredText};

fn d(key: &'static str) -> DeferredText {
    loc::deferred(key, &[])
}

/// Toolbar actions; intentionally omits unlock, create, and re-password because login opens the
/// login keyring and this page never takes a keyring password.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    DeleteKeyring,
    Lock,
    MakeDefault,
    NewItem,
    DeleteItem,
}

pub const ACTION_DEFINITION: WidgetSource = widget_source!(Definition);

impl Action {
    /// The keyring's own three, in the order their buttons are drawn.
    pub const KEYRING: [Self; 3] = [Self::DeleteKeyring, Self::Lock, Self::MakeDefault];
    pub const ITEM: [Self; 2] = [Self::NewItem, Self::DeleteItem];

    /// Every one of them, in the order Tab walks them.
    pub const ALL: [Self; 5] = [
        Self::DeleteKeyring,
        Self::Lock,
        Self::MakeDefault,
        Self::NewItem,
        Self::DeleteItem,
    ];

    /// What is written on the button, which is short because three of them
    /// share one narrow column.
    #[must_use]
    pub fn label(self) -> &'static str {
        loc::text(match self {
            Self::DeleteKeyring | Self::DeleteItem => "Delete",
            Self::Lock => "Lock",
            Self::MakeDefault => "Default",
            Self::NewItem => "New item",
        })
    }

    /// What it really does, said in full. This is what **Point at...** reports
    /// and what the bottom line says, because "Delete" on its own does not say
    /// what is about to go.
    #[must_use]
    pub fn description(self) -> &'static str {
        loc::text(match self {
            Self::DeleteKeyring => "Delete this keyring",
            Self::Lock => "Lock this keyring",
            Self::MakeDefault => "Use this keyring by default",
            Self::NewItem => "New item in this keyring",
            Self::DeleteItem => "Delete this item",
        })
    }

    /// Whether pressing it destroys something, which is what makes its button
    /// the one colour on the window that says so.
    #[must_use]
    pub const fn destroys(self) -> bool {
        matches!(self, Self::DeleteKeyring | Self::DeleteItem)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Keyring(usize),
    Item(usize),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RowIdentity {
    Keyring(String),
    Item { keyring: String, item: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Action(Action),
    Row(Row),
    Label,
    AttributeKey(usize),
    AttributeValue(usize),
    RemoveAttribute(usize),
    AddAttribute,
    Secret,
    Reveal,
    Save,
    RetrySave,
    DialogConfirm,
    DialogCancel,
}

/// Keyboard focus stops. The left list is a single Tab stop (walked internally with arrow keys) so
/// large keyrings do not require hundreds of Tab presses to reach the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    List,
    Action(Action),
    Label,
    AttributeKey(usize),
    AttributeValue(usize),
    AddAttribute,
    Secret,
    Reveal,
    Save,
    RetrySave,
    DialogConfirm,
    DialogCancel,
}

pub const PRESS_HIT_TEST: WidgetSource = widget_source!(HitTest);
pub const TYPING_ACTION: WidgetSource = widget_source!(Action);
pub const SELECT_ACTION: WidgetSource = widget_source!(Action);
pub const ACTION_ACTION: WidgetSource = widget_source!(Action);
pub const ATTRIBUTE_ACTION: WidgetSource = widget_source!(Action);
pub const ATTRIBUTE_SCROLL_ACTION: WidgetSource = widget_source!(Action);
pub const REVEAL_ACTION: WidgetSource = widget_source!(Action);
pub const SAVE_ACTION: WidgetSource = widget_source!(Action);
pub const DIALOG_ACTION: WidgetSource = widget_source!(Action);
pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

pub const RESTING_LINE: &str =
    "Pick a keyring on the left to see what is in it. Tab moves between the boxes; the arrows walk \
     the list.";
pub const NOTHING_PICKED_LINE: &str = "Pick an item on the left to see and change what is in it.";
pub const LOCKED_KEYRING_LINE: &str =
    "This keyring is locked. It opens when you log in; to open it now, log out and in again.";
pub const EMPTY_KEYRING_LINE: &str = "This keyring holds nothing yet.";
pub const SECRET_HIDDEN_HINT: &str = "Hidden — press Show";
pub const ATTRIBUTES_HEADING: &str = "Found by";
pub const ADD_ATTRIBUTE_LABEL: &str = "Add";
pub const REMOVE_MARK: &str = "\u{00d7}";
pub const REVEAL_LABEL: &str = "Show";
pub const HIDE_LABEL: &str = "Hide";
pub const SAVE_LABEL: &str = "Save";
pub const NAME_LABEL: &str = "Name";
pub const CREATED_LABEL: &str = "Added";
pub const MODIFIED_LABEL: &str = "Changed";
pub const SECRET_LABEL: &str = "Secret";
pub const NO_TIME: &str = "not stated";
pub const KEYRINGS_HEADING: &str = "Keyrings";

pub const WHEEL_ROWS: usize = 3;

/// The text each box held when a save was submitted: the box, and the
/// revision of its content, so moving a caret afterwards is not an edit.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FormVersion {
    label: (u64, u64),
    attributes: Vec<((u64, u64), (u64, u64))>,
    secret: (u64, u64),
}

/// One box's text as of now, independently of its caret and selection.
fn text_version(field: &Field) -> (u64, u64) {
    (field.focus_identity(), field.content_revision())
}

/// Tracks whether a field was edited since loading via content_revision, so caret moves, selection,
/// and copying never trigger write-back of partially displayed stored values.
/// Cloning a Field resets its revisions, so copied forms must carry baselines across with
/// `Baseline::copied` to keep edited state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Baseline {
    Unedited(u64),
    Edited,
}

impl Baseline {
    fn of(field: &Field) -> Self {
        Self::Unedited(field.content_revision())
    }

    fn edited(self, field: &Field) -> bool {
        self != Self::of(field)
    }

    fn copied(self, from: &Field, to: &Field) -> Self {
        if self.edited(from) {
            Self::Edited
        } else {
            Self::of(to)
        }
    }
}

#[derive(Clone, Debug)]
struct RawAttribute {
    key: String,
    value: String,
    key_baseline: Baseline,
    value_baseline: Baseline,
}

impl RawAttribute {
    fn filled(key: &str, value: &str, key_field: &Field, value_field: &Field) -> Self {
        Self {
            key: key.to_owned(),
            value: value.to_owned(),
            key_baseline: Baseline::of(key_field),
            value_baseline: Baseline::of(value_field),
        }
    }
}

fn copied_rows(
    attributes: &[(Field, Field)],
    raw: &[Option<RawAttribute>],
) -> (Vec<(Field, Field)>, Vec<Option<RawAttribute>>) {
    let copies: Vec<(Field, Field)> = attributes
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let raw = raw
        .iter()
        .zip(attributes.iter().zip(&copies))
        .map(|(raw, ((key, value), (key_copy, value_copy)))| {
            raw.as_ref().map(|raw| RawAttribute {
                key: raw.key.clone(),
                value: raw.value.clone(),
                key_baseline: raw.key_baseline.copied(key, key_copy),
                value_baseline: raw.value_baseline.copied(value, value_copy),
            })
        })
        .collect();
    (copies, raw)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    Sending,
    /// Not written, and held by the worker to try again. Nothing of it is on
    /// its way, so the window can still take it back.
    Waiting,
    /// Perhaps written: the keyring stopped answering partway. The worker
    /// reports again once it can tell.
    Unsettled,
}

#[derive(Clone, Debug)]
struct PendingSave {
    id: u64,
    item: Item,
    version: FormVersion,
    /// Every row as this save leaves it stored, by its two boxes.
    stored_rows: Vec<((u64, u64), RawAttribute)>,
    removed: Vec<(String, String)>,
    secret_written: bool,
    form_identity: Arc<()>,
    recovery: ItemForm,
    progress: Progress,
}

/// One item's live or retained form — owning its fields, edit baselines,
/// scroll offset, and secret visibility both while shown and while tucked
/// away as a draft or pending-save recovery copy.
pub struct ItemForm {
    collection: Option<String>,
    /// The item whose fields this form owns, independently of refreshed rows.
    item: Option<Item>,
    pub label: Field,
    label_baseline: Baseline,
    pub attributes: Vec<(Field, Field)>,
    /// The original attribute bytes and whether each box was edited since,
    /// preserving untouched metadata exactly until this form is filled again
    /// or cleared.
    raw_attributes: Vec<Option<RawAttribute>>,
    /// Stored attributes taken off this form, as they were stored, which is
    /// what a save asks the keyring to remove.
    removed: Vec<(String, String)>,
    pub secret: Field,
    /// Whether the secret in that box was ever read off the keyring. Until it
    /// was, saving leaves the stored secret alone.
    pub secret_known: bool,
    /// Whether somebody changed the secret after it was read. Showing it alone
    /// must never write back text the field may have shortened.
    secret_edited: bool,
    pub revealed: bool,
    identity: Arc<()>,
    /// Whether anything in the form has been typed into since it was filled
    /// in. A list read again refills an untouched form and leaves a touched
    /// one alone, so nothing anybody typed is lost to a refresh.
    pub edited: bool,
    error: Option<DeferredText>,
    pub scroll: ScrollView,
}

impl Clone for ItemForm {
    /// A copy whose boxes start their revisions again, with every baseline
    /// carried across.
    fn clone(&self) -> Self {
        let label = self.label.clone();
        let (attributes, raw_attributes) = copied_rows(&self.attributes, &self.raw_attributes);
        Self {
            collection: self.collection.clone(),
            item: self.item.clone(),
            label_baseline: self.label_baseline.copied(&self.label, &label),
            label,
            attributes,
            raw_attributes,
            removed: self.removed.clone(),
            secret: self.secret.clone(),
            secret_known: self.secret_known,
            secret_edited: self.secret_edited,
            revealed: self.revealed,
            identity: self.identity.clone(),
            edited: self.edited,
            error: self.error.clone(),
            scroll: self.scroll,
        }
    }
}

impl std::fmt::Debug for ItemForm {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ItemForm { … }")
    }
}

impl ItemForm {
    fn empty() -> Self {
        Self {
            collection: None,
            item: None,
            label: Field::default(),
            label_baseline: Baseline::Unedited(0),
            attributes: Vec::new(),
            raw_attributes: Vec::new(),
            removed: Vec::new(),
            secret: Field::secret(),
            secret_known: false,
            secret_edited: false,
            revealed: false,
            identity: Arc::new(()),
            edited: false,
            error: None,
            scroll: ScrollView::new(),
        }
    }

    fn for_item(collection: Option<String>, item: &Item, scroll: ScrollView) -> Self {
        let mut label = Field::default();
        label.set(item.label.clone());
        let label_baseline = Baseline::of(&label);
        let attributes: Vec<_> = item
            .attributes
            .iter()
            .map(|(key, value)| (Field::new(key.clone()), Field::new(value.clone())))
            .collect();
        let raw_attributes = item
            .attributes
            .iter()
            .zip(&attributes)
            .map(|((key, value), (key_field, value_field))| {
                Some(RawAttribute::filled(key, value, key_field, value_field))
            })
            .collect();
        Self {
            collection,
            item: Some(item.clone()),
            label,
            label_baseline,
            attributes,
            raw_attributes,
            removed: Vec::new(),
            secret: Field::secret(),
            secret_known: false,
            secret_edited: false,
            revealed: false,
            identity: Arc::new(()),
            edited: false,
            error: None,
            scroll,
        }
    }

    fn clone_with_collection(&self, collection: Option<String>) -> Self {
        let mut copy = self.clone();
        copy.collection = collection;
        copy
    }

    fn item_path(&self) -> Option<&str> {
        self.item.as_ref().map(|item| item.path.as_str())
    }

    fn show_secret(&mut self, revealed: bool) {
        self.revealed = revealed;
        self.secret.set_secret(!revealed);
    }

    fn field(&self, target: Target) -> Option<&Field> {
        match target {
            Target::Label => Some(&self.label),
            Target::AttributeKey(at) => self.attributes.get(at).map(|(key, _)| key),
            Target::AttributeValue(at) => self.attributes.get(at).map(|(_, value)| value),
            Target::Secret => Some(&self.secret),
            _ => None,
        }
    }

    fn field_mut(&mut self, target: Target) -> Option<&mut Field> {
        match target {
            Target::Label => Some(&mut self.label),
            Target::AttributeKey(at) => self.attributes.get_mut(at).map(|(key, _)| key),
            Target::AttributeValue(at) => self.attributes.get_mut(at).map(|(_, value)| value),
            Target::Secret => Some(&mut self.secret),
            _ => None,
        }
    }

    fn version(&self) -> FormVersion {
        FormVersion {
            label: text_version(&self.label),
            attributes: self
                .attributes
                .iter()
                .map(|(key, value)| (text_version(key), text_version(value)))
                .collect(),
            secret: text_version(&self.secret),
        }
    }

    /// Take a successful save in: what it wrote is the new stored value, and
    /// whatever was edited after it was submitted stays edited.
    fn acknowledge(&mut self, pending: &PendingSave) {
        self.edited = pending.version != self.version();
        self.item = Some(pending.item.clone());
        if text_version(&self.label) == pending.version.label {
            self.label_baseline = Baseline::of(&self.label);
        }
        self.removed.retain(|pair| !pending.removed.contains(pair));
        let raw = std::mem::take(&mut self.raw_attributes);
        self.raw_attributes = self
            .attributes
            .iter()
            .zip(raw)
            .map(|((key, value), raw)| {
                let boxes = (key.focus_identity(), value.focus_identity());
                pending
                    .stored_rows
                    .iter()
                    .find(|(stored, _)| *stored == boxes)
                    .map(|(_, stored)| stored.clone())
                    .or(raw)
            })
            .collect();
        if pending.secret_written && text_version(&self.secret) == pending.version.secret {
            self.secret_edited = false;
        }
        self.error = None;
    }

    /// Builds a save delta (or returns a refusal text key), counting only text edits and never
    /// caret moves so partially shown stored values remain intact.
    /// Sends per-attribute diffs instead of the full set so the worker merges concurrent external
    /// changes to untouched attributes rather than reverting them.
    fn prepare_save(
        &self,
        id: u64,
        collection: Option<String>,
    ) -> Result<(PendingSave, SaveRequest), &'static str> {
        let item = self.item.as_ref().expect("a form with an item");
        let label = self.label_baseline.edited(&self.label).then(|| LabelEdit {
            before: item.label.clone(),
            after: self.label.text().to_owned(),
        });
        let mut attributes: Vec<AttributeEdit> = self
            .removed
            .iter()
            .map(|(key, value)| AttributeEdit {
                change: AttributeChange::Remove { key: key.clone() },
                before: Some(value.clone()),
            })
            .collect();
        let mut stored = Vec::new();
        let mut added = Vec::new();
        for (at, (key, value)) in self.attributes.iter().enumerate() {
            let raw = self.raw_attributes.get(at).and_then(Option::as_ref);
            let key_edited = raw.is_none_or(|raw| raw.key_baseline.edited(key));
            let value_edited = raw.is_none_or(|raw| raw.value_baseline.edited(value));
            let stored_key = match raw {
                Some(raw) if !key_edited => raw.key.as_str(),
                _ => key.text(),
            };
            let stored_value = match raw {
                Some(raw) if !value_edited => raw.value.as_str(),
                _ => value.text(),
            };
            if key_edited && stored_key.trim().is_empty() {
                return Err(
                    "An attribute with no name of its own cannot be saved. Name it, or take the row off.",
                );
            }
            match raw {
                Some(raw) if raw.key == stored_key => {
                    if raw.value != stored_value {
                        attributes.push(AttributeEdit {
                            change: AttributeChange::Set {
                                key: raw.key.clone(),
                                value: stored_value.to_owned(),
                            },
                            before: Some(raw.value.clone()),
                        });
                    }
                }
                _ => {
                    // A renamed row gives up its stored name and adds the new
                    // one, which must not take another attribute's place.
                    if let Some(raw) = raw {
                        attributes.push(AttributeEdit {
                            change: AttributeChange::Remove {
                                key: raw.key.clone(),
                            },
                            before: Some(raw.value.clone()),
                        });
                    }
                    attributes.push(AttributeEdit {
                        change: AttributeChange::Add {
                            key: stored_key.to_owned(),
                            value: stored_value.to_owned(),
                        },
                        before: None,
                    });
                    added.push(stored_key);
                }
            }
            stored.push((stored_key.to_owned(), stored_value.to_owned()));
        }
        if added
            .iter()
            .any(|key| stored.iter().filter(|(held, _)| held == key).count() > 1)
        {
            return Err(
                "An attribute with that name is already stored. Choose a different name; no attribute has been removed.",
            );
        }
        let mut saved_item = item.clone();
        if let Some(label) = &label {
            saved_item.label.clone_from(&label.after);
        }
        let stored_rows = stored
            .iter()
            .zip(&self.attributes)
            .map(|((key, value), (key_field, value_field))| {
                (
                    (key_field.focus_identity(), value_field.focus_identity()),
                    RawAttribute::filled(key, value, key_field, value_field),
                )
            })
            .collect();
        saved_item.attributes = stored;
        let secret_written = self.secret_known && self.secret_edited;
        let pending = PendingSave {
            id,
            item: saved_item,
            version: self.version(),
            stored_rows,
            removed: self.removed.clone(),
            secret_written,
            form_identity: self.identity.clone(),
            recovery: self.clone_with_collection(collection),
            progress: Progress::Sending,
        };
        let request = SaveRequest {
            id,
            item: item.path.clone(),
            label,
            attributes,
            secret: secret_written.then(|| self.secret.text().to_owned().into()),
        };
        Ok((pending, request))
    }
}

struct Creation {
    id: u64,
    collection: String,
    selection: u64,
    version: FormVersion,
}

pub struct App {
    pub text: Text,
    /// The clock this machine keeps, which is what an item's times are said
    /// in. Read once: a window open across a change of offset is not something
    /// worth re-reading a zone file every frame for.
    pub zone: TimeZone,
    pub width: i32,
    pub height: i32,
    pub contents: Contents,
    stable: seeddesk_ui::stable_list::StableList<Contents, Option<RowIdentity>>,
    unavailable: BTreeSet<RowIdentity>,
    column_held: bool,
    pending_from_input: bool,
    pub no_service: bool,
    /// Which keyring and which item are being looked at, by the path the
    /// keyring keeps them under. Paths rather than places in the list, because
    /// a list read again is a list whose places may have moved.
    pub selected_keyring: Option<String>,
    pub selected_item: Option<String>,
    pub list_scroll: ScrollView,
    pub column_split: SplitPane,
    pub form: ItemForm,
    /// Holds a refill of an unedited form while the pointer is over its
    /// attributes or pressing there, so a row never changes under it. The
    /// refill owed is made from the item as listed once both end.
    detail: seeddesk_ui::stable_list::StableList<()>,
    /// The form and the key box of the row whose Remove went down, so the
    /// release removes that row or nothing.
    pressed_attribute: Option<(Arc<()>, u64)>,
    pending_save: Vec<PendingSave>,
    /// Shared with the worker: a save it holds to try again is taken back
    /// here, or tried there, never both.
    retries: RetryGate,
    failed_saves: Vec<(PendingSave, DeferredText)>,
    latest_saves: HashMap<String, u64>,
    next_save: u64,
    read_error: Option<DeferredText>,
    /// The one outstanding secret read, invalidated when the form resets.
    pending_reveal: Option<(u64, String)>,
    next_reveal: u64,
    /// Per-item forms, including undo and sensitive fields, moved here quietly
    /// while another item is selected.
    drafts: BTreeMap<(String, String), ItemForm>,
    selection_epoch: u64,
    creation: Option<Creation>,
    next_creation: u64,
    pub dialog: Option<Dialog>,
    pub focus: Focus,
    pub pointer: Option<(f64, f64)>,
    pub hovered: Option<Target>,
    pub pressing: ButtonInteraction<Target>,
    pressed_row: Option<RowIdentity>,
    /// The last thing the window said along the bottom — a report, or a
    /// refusal — until something replaces it or Escape takes it away.
    pub message: Status,
    pub commands: Vec<Command>,
}

impl App {
    pub fn appearance_changed(&mut self) {
        self.message.refresh_language().expect("validated status");
        if let Some(reason) = &mut self.read_error {
            reason.refresh();
        }
        if let Some(reason) = &mut self.form.error {
            reason.refresh();
        }
        for (_, reason) in &mut self.failed_saves {
            reason.refresh();
        }
        for form in self.drafts.values_mut() {
            if let Some(reason) = &mut form.error {
                reason.refresh();
            }
        }
        self.pointer_left();
        self.resized(self.width, self.height);
    }

    #[must_use]
    pub fn new(text: Text, zone: TimeZone) -> Self {
        Self {
            text,
            zone,
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            contents: Contents::default(),
            stable: Default::default(),
            unavailable: BTreeSet::new(),
            column_held: false,
            pending_from_input: false,
            no_service: false,
            selected_keyring: None,
            selected_item: None,
            list_scroll: ScrollView::new(),
            column_split: SplitPane::new(
                "keyrings",
                Orientation::SideBySide,
                Kept::First,
                theme::sidebar_sizes,
            ),
            form: ItemForm::empty(),
            detail: Default::default(),
            pressed_attribute: None,
            pending_save: Vec::new(),
            retries: RetryGate::default(),
            failed_saves: Vec::new(),
            latest_saves: HashMap::new(),
            next_save: 0,
            read_error: None,
            pending_reveal: None,
            next_reveal: 0,
            drafts: BTreeMap::new(),
            selection_epoch: 0,
            creation: None,
            next_creation: 0,
            dialog: None,
            focus: Focus::List,
            pointer: None,
            hovered: None,
            pressing: ButtonInteraction::new(),
            pressed_row: None,
            message: Status::new(),
            commands: Vec::new(),
        }
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.form
            .scroll
            .clamp(layout::compute(self).detail.attributes_extent);
        self.show_focused_attribute();
    }

    /// Returns visible list rows in draw order; only the open keyring's items are expanded so
    /// machines with many keyrings stay navigable.
    #[must_use]
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (at, keyring) in self.contents.keyrings.iter().enumerate() {
            rows.push(Row::Keyring(at));
            if self.keyring_index() == Some(at) && !keyring.locked {
                rows.extend((0..keyring.items.len()).map(Row::Item));
            }
        }
        rows
    }

    fn row_identity(&self, row: Row) -> Option<RowIdentity> {
        match row {
            Row::Keyring(at) => self
                .contents
                .keyring(at)
                .map(|keyring| RowIdentity::Keyring(keyring.path.clone())),
            Row::Item(at) => {
                let keyring = self.keyring()?;
                Some(RowIdentity::Item {
                    keyring: keyring.path.clone(),
                    item: keyring.items.get(at)?.path.clone(),
                })
            }
        }
    }

    #[must_use]
    pub fn row_height(row: Row) -> i32 {
        match row {
            Row::Keyring(_) => theme::keyring_row_height(),
            Row::Item(_) => theme::item_row_height(),
        }
    }

    #[must_use]
    pub fn keyring_index(&self) -> Option<usize> {
        let path = self.selected_keyring.as_deref()?;
        self.contents.position(path)
    }

    #[must_use]
    pub fn keyring(&self) -> Option<&Keyring> {
        self.contents.keyring(self.keyring_index()?)
    }

    #[must_use]
    pub fn item_index(&self) -> Option<usize> {
        let path = self.selected_item.as_deref()?;
        self.keyring()?
            .items
            .iter()
            .position(|item| item.path == path)
    }

    #[must_use]
    pub fn item(&self) -> Option<&Item> {
        let path = self.selected_item.as_deref()?;
        self.keyring()
            .and_then(|keyring| keyring.items.iter().find(|item| item.path == path))
            .or_else(|| {
                self.form.item.as_ref().filter(|item| {
                    item.path == path && (self.form.edited || self.current_save_pending())
                })
            })
    }

    #[must_use]
    pub fn selected_row(&self) -> Option<Row> {
        match (self.keyring_index(), self.item_index()) {
            (Some(_), Some(item)) => Some(Row::Item(item)),
            (Some(keyring), None) => Some(Row::Keyring(keyring)),
            _ => None,
        }
    }

    #[must_use]
    pub fn selected_is_locked(&self) -> bool {
        self.keyring().is_some_and(|keyring| keyring.locked)
    }

    /// Returns whether `target` can be pressed; disables everything behind an open dialog so the
    /// underlying list selection cannot change beneath a pending confirmation.
    #[must_use]
    pub fn enabled(&self, target: Target) -> bool {
        if self.dialog.is_some() {
            return matches!(target, Target::DialogConfirm | Target::DialogCancel);
        }
        match target {
            Target::DialogConfirm | Target::DialogCancel => false,
            Target::Row(row) => self
                .row_identity(row)
                .is_some_and(|identity| !self.unavailable.contains(&identity)),
            Target::RetrySave => !self.failed_saves.is_empty(),
            Target::Action(action) => self.action_enabled(action),
            Target::RemoveAttribute(at) => self.item().is_some() && !self.attribute_gone(at),
            Target::Label
            | Target::AttributeKey(_)
            | Target::AttributeValue(_)
            | Target::Secret
            | Target::Save => self.item().is_some(),
            Target::Reveal => self.item().is_some() && self.pending_reveal.is_none(),
            Target::AddAttribute => self.item().is_some(),
        }
    }

    #[must_use]
    pub fn action_enabled(&self, action: Action) -> bool {
        let Some(keyring) = self.keyring() else {
            return false;
        };
        match action {
            Action::DeleteKeyring => true,
            Action::Lock => !keyring.locked,
            Action::MakeDefault => !self.contents.is_default(&keyring.path),
            Action::NewItem => !keyring.locked,
            Action::DeleteItem => self.item().is_some(),
        }
    }

    #[must_use]
    pub fn status_line(&self) -> Words {
        if let Some((pending, reason)) = self.failed_saves.last() {
            return Words::trouble(loc::composed(
                "{item} {reason} Press Retry.",
                &[
                    (
                        "item",
                        loc::deferred_with_raw_fallback(
                            "Saving '{label}' failed:",
                            "label",
                            pending.recovery.item.as_ref().map_or("", Item::shown_label),
                            "Saving the item failed:",
                        ),
                    ),
                    (
                        "reason",
                        reason.clone().with_context("The keyring operation failed."),
                    ),
                ],
            ));
        }
        if let Some(reason) = &self.form.error {
            return Words::trouble(loc::composed(
                "Unsaved changes. {reason} Press Retry.",
                &[(
                    "reason",
                    reason.clone().with_context("The keyring operation failed."),
                )],
            ));
        }
        if let Some(reason) = &self.read_error {
            return Words::trouble(loc::composed(
                "Unreadable: {reason} The last read is still shown.",
                &[(
                    "reason",
                    reason
                        .clone()
                        .with_context("The keyring could not be read."),
                )],
            ));
        }
        if self.form.edited {
            let mut words = self
                .message
                .or_else(|| Words::plain(loc::text("Press Save to keep them in the keyring.")));
            let source = if let Some((message, detail)) = self.message.owned_source() {
                DeferredText::from(message.clone()).with_raw_detail(detail)
            } else if self.message.is_empty() {
                d("Press Save to keep them in the keyring.")
            } else {
                loc::with_detail("Keyring status:", words.text.clone())
            };
            words.text = loc::composed("Unsaved changes. {value}", &[("value", source)]).into();
            return words;
        }
        if self.no_service {
            return Words::trouble(loc::render(
                &crate::pages::keyrings::secrets::Failure::NoService.owned_message(),
            ));
        }
        self.message
            .or_else(|| Words::quiet(loc::text(RESTING_LINE)))
    }

    #[must_use]
    pub fn detail_note(&self) -> Option<&'static str> {
        if self.item().is_some() {
            return None;
        }
        Some(loc::text(if self.selected_is_locked() {
            LOCKED_KEYRING_LINE
        } else {
            NOTHING_PICKED_LINE
        }))
    }

    /// How the secret is described where it must not be said: how much of it
    /// there is, and nothing about what it is.
    #[must_use]
    pub fn described_secret(&self) -> String {
        if !self.form.secret_known {
            return loc::text(SECRET_HIDDEN_HINT).to_owned();
        }
        described_length(self.form.secret.text())
    }

    /// One time, in this machine's own clock.
    #[must_use]
    pub fn moment(&self, unix: i64) -> String {
        if unix <= 0 {
            return loc::text(NO_TIME).to_owned();
        }
        localtime::format(unix, &self.zone)
    }

    /// Say what was done, at full strength.
    pub fn say(&mut self, text: impl Into<DeferredText>) {
        loc::say(
            &mut self.message,
            text,
            seeddesk_app_widgets::status_line::Tone::Plain,
        );
    }

    /// Say what was refused, which is the one thing drawn in a colour.
    pub fn refuse(&mut self, text: impl Into<DeferredText>) {
        loc::say(
            &mut self.message,
            text,
            seeddesk_app_widgets::status_line::Tone::Trouble,
        );
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            Update::Contents(contents, user_action) => self.offer_contents(*contents, user_action),
            Update::Secret { id, item, result } => {
                // Only the outstanding read for the item still selected may
                // fill the box. A terminal reply is consumed exactly once.
                if !self
                    .pending_reveal
                    .as_ref()
                    .is_some_and(|(pending_id, pending_item)| {
                        *pending_id == id && *pending_item == item
                    })
                    || self.selected_item.as_deref() != Some(item.as_str())
                {
                    return;
                }
                self.pending_reveal = None;
                match result {
                    Ok(secret) if secret.chars().any(char::is_control) => {
                        // Field::set removes control characters. Never offer a
                        // normalized password as though it were the stored one:
                        // even a one-character edit would overwrite its separators.
                        self.refuse("This secret contains characters this one-line box cannot preserve. Change it in the application that stored it.");
                    }
                    Ok(secret) => {
                        self.form.secret.set(secret.into_text());
                        self.form.secret_known = true;
                        self.form.secret_edited = false;
                        self.form.show_secret(true);
                    }
                    Err(crate::pages::keyrings::secrets::Failure::NoService) => {
                        self.apply(Update::NoService)
                    }
                    Err(failure) => self.refuse(DeferredText::from(failure.owned_message())),
                }
            }
            Update::Superseded { id, item } => {
                self.pending_save
                    .retain(|pending| pending.id != id || pending.item.path != item);
                self.failed_saves
                    .retain(|(pending, _)| pending.id != id || pending.item.path != item);
            }
            Update::Saved { id, item, result } => {
                if let Some(at) = self
                    .pending_save
                    .iter()
                    .position(|p| p.id == id && p.item.path == item)
                {
                    let mut pending = self.pending_save.remove(at);
                    let latest = self.latest_saves.get(&item) == Some(&id);
                    let shown = latest
                        && self.selected_item.as_deref() == Some(item.as_str())
                        && self.form.item_path() == Some(item.as_str())
                        && Arc::ptr_eq(&pending.form_identity, &self.form.identity);
                    self.failed_saves
                        .retain(|(p, _)| p.id != id || p.item.path != item);
                    let draft_key = (
                        pending.recovery.collection.clone().unwrap_or_default(),
                        item.clone(),
                    );
                    match result {
                        Ok(()) => {
                            if shown {
                                self.form.acknowledge(&pending);
                                self.pending_reveal = None;
                                self.say(d(if self.form.edited {
                                    "Earlier changes saved; this form still has edits to save."
                                } else {
                                    "Saved."
                                }));
                            } else if latest {
                                if let Some(form) = self.drafts.get_mut(&draft_key).filter(|form| {
                                    Arc::ptr_eq(&form.identity, &pending.form_identity)
                                }) {
                                    form.acknowledge(&pending);
                                    if !form.edited {
                                        self.drafts.remove(&draft_key);
                                    }
                                }
                            }
                            // The worker follows a successful write with Contents.
                            // Its list refresh does not need a second Read request.
                        }
                        Err(failure) => {
                            if latest {
                                let reason = failure.reason();
                                if shown {
                                    self.form.edited = true;
                                    self.form.error = Some(reason.clone());
                                    pending.recovery = self
                                        .form
                                        .clone_with_collection(self.selected_keyring.clone());
                                }
                                if let Some(form) = self.drafts.get_mut(&draft_key).filter(|form| {
                                    Arc::ptr_eq(&form.identity, &pending.form_identity)
                                }) {
                                    form.edited = true;
                                    form.error = Some(reason.clone());
                                    pending.recovery = form.clone();
                                }
                                self.failed_saves.retain(|(p, _)| p.item.path != item);
                                self.failed_saves.push((pending.clone(), reason));
                            }
                            match failure {
                                // Nothing is in flight: if a newer save replaced this one or it was
                                // discarded, revoke and drop it instead of re-queuing.
                                SaveFailure::Waiting(_) if !latest && self.retries.revoke(id) => {}
                                SaveFailure::Waiting(_) => {
                                    pending.progress = Progress::Waiting;
                                    self.pending_save.push(pending);
                                }
                                SaveFailure::Unsettled(_) => {
                                    pending.progress = Progress::Unsettled;
                                    self.pending_save.push(pending);
                                }
                                SaveFailure::Failed(_)
                                | SaveFailure::Overtaken
                                | SaveFailure::Unconfirmed
                                | SaveFailure::Occupied => {}
                            }
                        }
                    }
                }
            }
            Update::ReadFailed(failure) => {
                self.stable.discard_pending();
                self.pending_from_input = false;
                self.read_error = Some(DeferredText::from(failure.owned_message()));
            }
            Update::Done(said) => self.say(said),
            Update::Failed(said) => self.refuse(said),
            Update::NoService => {
                self.stable.discard_pending();
                self.pending_from_input = false;
                let rows: Vec<_> = self
                    .rows()
                    .into_iter()
                    .filter_map(|row| self.row_identity(row))
                    .collect();
                self.unavailable.extend(rows);
                self.no_service = true;
                self.read_error = Some(
                    crate::pages::keyrings::secrets::Failure::NoService
                        .owned_message()
                        .into(),
                );
            }
            Update::Made { id, result } => {
                let current = self
                    .creation
                    .as_ref()
                    .is_some_and(|request| request.id == id);
                let select = self.creation.as_ref().is_some_and(|request| {
                    request.id == id
                        && request.collection == self.selected_keyring.clone().unwrap_or_default()
                        && request.selection == self.selection_epoch
                        && request.version == self.form.version()
                });
                if current {
                    self.creation = None;
                }
                match result {
                    Ok(item) => {
                        if select {
                            self.retain_form();
                            self.clear_form();
                            self.selected_item = Some(item);
                        }
                        self.say(d("The new item is in the keyring."));
                        self.read_from(true);
                    }
                    Err(failure) => self.refuse(DeferredText::from(failure.owned_message())),
                }
            }
        }
        self.refresh_hover();
    }

    fn offer_contents(&mut self, contents: Contents, user_action: bool) {
        for row in self.rows() {
            let Some(identity) = self.row_identity(row) else {
                continue;
            };
            let available = match &identity {
                RowIdentity::Keyring(path) => contents
                    .keyrings
                    .iter()
                    .any(|keyring| &keyring.path == path),
                RowIdentity::Item { keyring, item } => contents
                    .keyrings
                    .iter()
                    .find(|one| &one.path == keyring)
                    .is_some_and(|one| {
                        !one.locked
                            && (!one.items_read || one.items.iter().any(|one| &one.path == item))
                    }),
            };
            if !available {
                self.unavailable.insert(identity);
            }
        }
        self.pending_from_input = user_action;
        if user_action && !self.column_held {
            self.stable.discard_pending();
            self.pending_from_input = false;
            self.took_contents(contents);
        } else if let Some(contents) = self.stable.offer(contents) {
            self.pending_from_input = false;
            self.took_contents(contents);
        }
    }

    fn settle_column(&mut self) -> bool {
        let mut changed = false;
        if self.pending_from_input && !self.column_held {
            if let Some(contents) = self.stable.pending_mut().map(std::mem::take) {
                self.stable.discard_pending();
                self.pending_from_input = false;
                self.took_contents(contents);
                changed = true;
            }
        }
        let side = layout::compute(self).sidebar;
        let over = self.dialog.is_none()
            && self
                .pointer
                .is_some_and(|(x, y)| side.rows_area.holds(x, y) || side.bar.track.holds(x, y));
        if let Some(contents) = self.stable.pointer(over) {
            self.pending_from_input = false;
            self.took_contents(contents);
            changed = true;
        }
        self.settle_detail() || changed
    }

    /// Make the refill the attribute rows owe, once nobody points at or
    /// presses them.
    fn settle_detail(&mut self) -> bool {
        let detail = layout::compute(self).detail;
        let over = self.dialog.is_none()
            && self.pointer.is_some_and(|(x, y)| {
                detail.attributes_area.holds(x, y) || detail.attributes_bar.track.holds(x, y)
            });
        if self.detail.pointer(over).is_none() {
            return false;
        }
        let Some(item) = self.item().cloned() else {
            return false;
        };
        if self.form.edited
            || self.current_save_pending()
            || self.form.item_path() != Some(item.path.as_str())
        {
            return false;
        }
        self.fill_form(&item);
        self.settle_focus();
        true
    }

    /// Whether one row's stored attribute is gone from the item as listed
    /// while the form waits to be refilled: its Remove has nothing left to
    /// remove, and the rows around it do not move into its place.
    fn attribute_gone(&self, at: usize) -> bool {
        self.detail.pending().is_some()
            && self
                .form
                .raw_attributes
                .get(at)
                .and_then(Option::as_ref)
                .zip(self.item())
                .is_some_and(|(raw, item)| !item.attributes.iter().any(|(key, _)| *key == raw.key))
    }

    fn took_contents(&mut self, contents: Contents) {
        self.unavailable.clear();
        self.no_service = false;
        self.read_error = None;
        let was_item = self.selected_item.clone();
        self.contents = contents;
        // Drop selection if its keyring disappeared instead of showing stale data, then fall back
        // to the first keyring (which also populates a newly opened window).
        let mut adopted = false;
        if self.keyring_index().is_none() && !self.form.edited && !self.current_save_pending() {
            self.selected_keyring = self
                .contents
                .keyrings
                .first()
                .map(|keyring| keyring.path.clone());
            self.selected_item = None;
            adopted = self.selected_keyring.is_some();
        }
        if self.selected_item.is_some() && self.item_index().is_none() && self.form.edited {
            self.read_error = Some(d(
                "The edited item is no longer on the current list. Your unsaved form is kept here.",
            ));
        }
        match self.item().cloned() {
            // The same item, shown while somebody points at or presses one of
            // its rows, is refilled once they stop; the row they act on stays
            // the row they meant.
            Some(item)
                if !self.form.edited
                    && !self.current_save_pending()
                    && self.form.item_path() == Some(item.path.as_str()) =>
            {
                if self.detail.offer(()).is_some() {
                    self.fill_form(&item);
                }
            }
            Some(item) if !self.form.edited && !self.current_save_pending() => {
                self.fill_form(&item)
            }
            Some(_) => {}
            None if self
                .keyring()
                .is_some_and(|keyring| !keyring.locked && !keyring.items_read) => {}
            None if self.form.edited || self.current_save_pending() => {
                self.read_error = Some(d(
                    "The edited item is no longer on the current list. Your unsaved form is kept here.",
                ));
            }
            None => {
                self.selected_item = None;
                if was_item.is_some() {
                    self.clear_form();
                }
            }
        }
        self.settle_focus();
        self.list_scroll.clamp(self.list_extent());
        // The adopted keyring wasn't the one read, so its items aren't in this reply; trigger one
        // read_from(false). Cannot loop because next reply finds it already selected.
        if adopted && self.keyring().is_some_and(|keyring| !keyring.locked) {
            self.read_from(false);
        }
    }

    fn fill_form(&mut self, item: &Item) {
        self.retain_form();
        self.detail.discard_pending();
        self.pending_reveal = None;
        let scroll = self.form.scroll;
        self.form = ItemForm::for_item(self.selected_keyring.clone(), item, scroll);
    }

    fn clear_form(&mut self) {
        self.retain_form();
        self.detail.discard_pending();
        self.pending_reveal = None;
        self.form = ItemForm::empty();
    }

    pub fn read(&mut self) {
        self.read_from(true);
    }
    pub(super) fn read_from(&mut self, user_action: bool) {
        self.commands.push(Command::Read {
            user_action,
            selected: self.selected_keyring.clone(),
        });
    }

    /// Choose one keyring, and read what is in it.
    pub fn select_keyring(&mut self, at: usize) {
        let Some(keyring) = self.contents.keyring(at) else {
            return;
        };
        let path = keyring.path.clone();
        if self.selected_keyring.as_deref() == Some(path.as_str()) {
            return;
        }
        self.stable.reset();
        self.pending_from_input = false;
        self.unavailable.clear();
        self.column_held = false;
        self.selection_epoch = self.selection_epoch.wrapping_add(1);
        self.retain_form();
        self.selected_keyring = Some(path);
        self.select_item(None);
        self.read_from(true);
        self.settle_focus();
    }

    pub fn select_item(&mut self, at: Option<usize>) {
        self.selection_epoch = self.selection_epoch.wrapping_add(1);
        self.pressed_attribute = None;
        let chosen = at.and_then(|at| self.keyring()?.items.get(at).cloned());
        if chosen.as_ref().is_some_and(|item| {
            self.form.item_path() == Some(item.path.as_str())
                && self.selected_item.as_deref() == Some(item.path.as_str())
        }) {
            return;
        }
        self.retain_form();
        match chosen {
            Some(item) => {
                self.form.scroll = ScrollView::new();
                self.selected_item = Some(item.path.clone());
                let key = (
                    self.selected_keyring.clone().unwrap_or_default(),
                    item.path.clone(),
                );
                if let Some(form) = self.drafts.remove(&key) {
                    self.restore_form(form, true);
                } else {
                    self.fill_form(&item);
                }
            }
            None => {
                self.selected_item = None;
                self.clear_form();
            }
        }
        self.settle_focus();
    }

    pub fn select_row(&mut self, row: Row) {
        if !self.enabled(Target::Row(row)) {
            return;
        }
        match row {
            Row::Keyring(at) => {
                if self.keyring_index() == Some(at) {
                    // Pressing the open keyring again puts the form back on
                    // the keyring rather than on whichever item was last
                    // looked at.
                    self.select_item(None);
                } else {
                    self.select_keyring(at);
                }
            }
            Row::Item(at) => self.select_item(Some(at)),
        }
        self.show_selected();
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        self.pointer = Some((x, y));
        let settled = self.settle_column();
        let layout = layout::compute(self);
        if self.list_scroll.held() {
            let side = &layout.sidebar;
            return self.list_scroll.drag(side.bar, x, y, side.extent);
        }
        if self.form.scroll.held() {
            let detail = &layout.detail;
            return self
                .form
                .scroll
                .drag(detail.attributes_bar, x, y, detail.attributes_extent);
        }
        let hovered = layout.target(x, y);
        let changed = settled || hovered != self.hovered;
        self.hovered = hovered;
        changed
    }

    pub fn pointer_left(&mut self) -> bool {
        self.pointer = None;
        if self.column_held {
            self.hovered = None;
            self.settle_column();
            return true;
        }
        self.pressed_row = None;
        self.pressed_attribute = None;
        self.detail.release();
        self.settle_column();
        let changed = self.hovered.is_some() | self.pressing.cancel();
        self.hovered = None;
        changed
    }

    /// Ordinary button under the pointer for the shared frontend cursor. Text fields return None so
    /// they keep the arrow/caret cursor instead of a button cursor.
    #[must_use]
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        let target = self.hovered?;
        if matches!(
            target,
            Target::Label | Target::AttributeKey(_) | Target::AttributeValue(_)
        ) {
            return None;
        }
        // The secret's box is a button while there is nothing in it: pressing
        // it is what fetches the secret.
        if target == Target::Secret && self.form.secret_known {
            return None;
        }
        Some(
            self.pressing
                .state(&target, Some(&target), self.enabled(target)),
        )
    }

    pub fn press(&mut self) -> bool {
        self.pressed_row = None;
        self.pressed_attribute = None;
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let layout = layout::compute(self);
        let side = &layout.sidebar;
        if layout.dialog.is_none() && (side.rows_area.holds(x, y) || side.bar.track.holds(x, y)) {
            self.column_held = true;
            self.stable.press(layout.target(x, y).and_then(|target| {
                if let Target::Row(row) = target {
                    self.row_identity(row)
                } else {
                    None
                }
            }));
        }
        if layout.dialog.is_none() && self.list_scroll.press(side.bar, x, y, side.extent) {
            self.hovered = None;
            return true;
        }
        let detail = &layout.detail;
        if layout.dialog.is_none()
            && (detail.attributes_area.holds(x, y) || detail.attributes_bar.track.holds(x, y))
        {
            self.detail.press(());
            if let Some(Target::RemoveAttribute(at)) = layout.target(x, y) {
                self.pressed_attribute = self
                    .form
                    .attributes
                    .get(at)
                    .map(|(key, _)| (self.form.identity.clone(), key.focus_identity()));
            }
        }
        if layout.dialog.is_none()
            && self
                .form
                .scroll
                .press(detail.attributes_bar, x, y, detail.attributes_extent)
        {
            self.hovered = None;
            return true;
        }
        let target = layout.target(x, y);
        if let Some(Target::Row(row)) = target {
            self.pressed_row = self.row_identity(row);
        }
        let mut changed = self.pressing.press(target);
        if let Some(target) = target {
            if self.enabled(target) {
                if let Some(area) = layout.field_text_area(target) {
                    self.focus_field(target);
                    let index = theme::field().index_at(
                        &self.text,
                        self.field(target).expect("a box with a text area"),
                        area,
                        whole_pixel(x),
                    );
                    if let Some(field) = self.field_mut(target) {
                        field.place_caret(index, false);
                    }
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn release(&mut self) -> bool {
        let changed = self.release_control();
        self.column_held = false;
        self.stable.release();
        self.detail.release();
        let settled = self.settle_column();
        self.refresh_hover();
        changed || settled
    }

    fn release_control(&mut self) -> bool {
        let pressed_row = self.pressed_row.take();
        let pressed_attribute = self.pressed_attribute.take();
        if self.list_scroll.release() | self.form.scroll.release() {
            self.refresh_hover();
            return true;
        }
        let held = self.pressing.armed().is_some();
        let Some(target) = self.pressing.release(self.hovered.as_ref()) else {
            return held;
        };
        if !self.enabled(target) {
            return true;
        }
        if let Target::Row(row) = target {
            if pressed_row.is_none() || pressed_row != self.row_identity(row) {
                return true;
            }
        }
        // Remove takes off the row it went down on, or nothing at all.
        if let Target::RemoveAttribute(at) = target {
            let same = pressed_attribute.is_some_and(|(form, key)| {
                Arc::ptr_eq(&form, &self.form.identity)
                    && self
                        .form
                        .attributes
                        .get(at)
                        .is_some_and(|(held, _)| held.focus_identity() == key)
            });
            if !same {
                return true;
            }
        }
        self.activate(target);
        self.refresh_hover();
        true
    }

    pub fn activate(&mut self, target: Target) {
        if !self.enabled(target) {
            return;
        }
        match target {
            Target::Row(row) => {
                self.focus = Focus::List;
                self.select_row(row);
            }
            Target::Action(action) => {
                self.focus = Focus::Action(action);
                self.act(action);
            }
            Target::Label => self.focus = Focus::Label,
            Target::AttributeKey(at) => self.focus = Focus::AttributeKey(at),
            Target::AttributeValue(at) => self.focus = Focus::AttributeValue(at),
            Target::RemoveAttribute(at) => self.remove_attribute(at),
            Target::AddAttribute => {
                self.focus = Focus::AddAttribute;
                self.add_attribute();
            }
            Target::Secret => {
                self.focus = Focus::Secret;
                if !self.form.secret_known {
                    self.reveal();
                }
            }
            Target::Reveal => {
                self.focus = Focus::Reveal;
                self.reveal();
            }
            Target::RetrySave => self.retry_save(),
            Target::Save => {
                self.focus = Focus::Save;
                self.save();
            }
            Target::DialogConfirm => {
                self.focus = Focus::DialogConfirm;
                self.confirm_dialog();
            }
            Target::DialogCancel => self.close_dialog(),
        }
        self.show_focused_attribute();
    }

    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        let (press, symbol) = seeddesk_app_widgets::commands::press(key, typed, modifiers);
        if let Some(entry) = self.command_table().matching(&press, symbol) {
            return self.run_table_command(entry.action);
        }
        match key {
            Key::Tab => return self.move_focus(modifiers.shift),
            Key::Escape => {
                if self.dialog.is_some() {
                    self.close_dialog();
                    return true;
                }
                return self.message.clear();
            }
            _ => {}
        }
        let pressed_space = typed == Some(" ");
        match self.focus {
            Focus::List if self.dialog.is_none() => self.list_key(key),
            Focus::List => false,
            Focus::Label | Focus::AttributeKey(_) | Focus::AttributeValue(_) | Focus::Secret => {
                self.field_key(key, modifiers, typed)
            }
            Focus::Action(_)
            | Focus::AddAttribute
            | Focus::Reveal
            | Focus::Save
            | Focus::RetrySave
            | Focus::DialogConfirm
            | Focus::DialogCancel => {
                if !pressed_space {
                    return false;
                }
                let Some(target) = self.focused_target() else {
                    return false;
                };
                if !self.enabled(target) {
                    return false;
                }
                self.activate(target);
                self.refresh_hover();
                true
            }
        }
    }

    fn list_key(&mut self, key: Key) -> bool {
        let rows = self.rows();
        if rows.is_empty() {
            return false;
        }
        let last = rows.len() - 1;
        let at = self
            .selected_row()
            .and_then(|row| rows.iter().position(|one| *one == row));
        let moved = match key {
            Key::Up => match at {
                None => last,
                Some(at) => at.saturating_sub(1),
            },
            Key::Down => match at {
                None => 0,
                Some(at) => (at + 1).min(last),
            },
            Key::Home => 0,
            Key::End => last,
            _ => return false,
        };
        self.select_row(rows[moved]);
        true
    }

    fn field_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        let Some(target) = self.focused_target() else {
            return false;
        };
        if !self.enabled(target) {
            return false;
        }
        // The secret's box holds nothing until somebody asked to see it, and a
        // box that is not showing what it holds is not a box to type into.
        if target == Target::Secret && !self.form.secret_known {
            return false;
        }
        if let Some(field_key) = text_field_key(key, typed, modifiers) {
            let Some(field) = self.field_mut(target) else {
                return false;
            };
            return match field.key(field_key, modifiers) {
                FieldOutcome::Ignored => false,
                FieldOutcome::Edited => {
                    self.touched(target);
                    true
                }
                FieldOutcome::Command(command) => self.field_command(target, command),
            };
        }
        if key == Key::Character && !modifiers.control && !modifiers.logo {
            if let Some(typed) = typed {
                let Some(field) = self.field_mut(target) else {
                    return false;
                };
                if field.insert(typed) {
                    self.touched(target);
                    return true;
                }
            }
        }
        false
    }

    fn field_command(&mut self, target: Target, command: TextFieldCommand) -> bool {
        // The secret's box counts whether or not it is showing bullets at this
        // moment: a secret that could be copied while it happened to be
        // revealed would be a secret this window handed over.
        let secret = target == Target::Secret || self.field(target).is_some_and(Field::is_secret);
        match command {
            TextFieldCommand::Copy | TextFieldCommand::Cut if secret => {
                self.refuse_copy();
                true
            }
            // Everything else the clipboard could do is the window's, and this
            // window offers none of it: a secret and an ordinary box share the
            // same keys, and the safe answer is the same one for both.
            TextFieldCommand::Copy | TextFieldCommand::Cut | TextFieldCommand::Paste => false,
            TextFieldCommand::Undo | TextFieldCommand::Redo => false,
            TextFieldCommand::Edit(edit) => {
                let Some(field) = self.field_mut(target) else {
                    return false;
                };
                if field.edit(edit) {
                    self.touched(target);
                    return true;
                }
                false
            }
        }
    }

    fn refuse_copy(&mut self) {
        self.refuse(d("A password cannot be copied out of its box."));
    }

    fn touched(&mut self, target: Target) {
        if target == Target::Secret {
            self.form.secret_edited = true;
        }
        if matches!(
            target,
            Target::Label | Target::AttributeKey(_) | Target::AttributeValue(_) | Target::Secret
        ) {
            self.form.edited = true;
        }
        self.show_focused_attribute();
    }

    #[must_use]
    pub fn field(&self, target: Target) -> Option<&Field> {
        self.form.field(target)
    }

    fn field_mut(&mut self, target: Target) -> Option<&mut Field> {
        self.form.field_mut(target)
    }

    fn focus_field(&mut self, target: Target) {
        self.focus = match target {
            Target::Label => Focus::Label,
            Target::AttributeKey(at) => Focus::AttributeKey(at),
            Target::AttributeValue(at) => Focus::AttributeValue(at),
            Target::Secret => Focus::Secret,
            _ => return,
        };
        self.show_focused_attribute();
    }

    #[must_use]
    pub fn focused_target(&self) -> Option<Target> {
        Some(match self.focus {
            Focus::List => Target::Row(self.selected_row()?),
            Focus::Action(action) => Target::Action(action),
            Focus::Label => Target::Label,
            Focus::AttributeKey(at) => Target::AttributeKey(at),
            Focus::AttributeValue(at) => Target::AttributeValue(at),
            Focus::AddAttribute => Target::AddAttribute,
            Focus::Secret => Target::Secret,
            Focus::Reveal => Target::Reveal,
            Focus::Save => Target::Save,
            Focus::RetrySave => Target::RetrySave,
            Focus::DialogConfirm => Target::DialogConfirm,
            Focus::DialogCancel => Target::DialogCancel,
        })
    }

    /// Returns Tab focus order; traps focus inside an open dialog so Tab cannot escape to the
    /// underlying window.
    #[must_use]
    pub fn focus_order(&self) -> Vec<Focus> {
        if self.dialog.is_some() {
            return vec![Focus::DialogConfirm, Focus::DialogCancel];
        }
        let mut order = vec![Focus::List];
        order.extend(
            Action::ALL
                .into_iter()
                .filter(|action| self.action_enabled(*action))
                .map(Focus::Action),
        );
        if self.item().is_some() {
            order.push(Focus::Label);
            for at in 0..self.form.attributes.len() {
                order.push(Focus::AttributeKey(at));
                order.push(Focus::AttributeValue(at));
            }
            order.push(Focus::AddAttribute);
            order.push(Focus::Secret);
            order.push(Focus::Reveal);
            order.push(Focus::Save);
        }
        if !self.failed_saves.is_empty() {
            order.push(Focus::RetrySave);
        }
        order
    }

    fn move_focus(&mut self, backwards: bool) -> bool {
        let order = self.focus_order();
        if order.is_empty() {
            return false;
        }
        let Some(at) = order.iter().position(|place| *place == self.focus) else {
            self.focus = order[0];
            return true;
        };
        let next = if backwards {
            (at + order.len() - 1) % order.len()
        } else {
            (at + 1) % order.len()
        };
        self.focus = order[next];
        self.show_focused_attribute();
        true
    }

    fn settle_focus(&mut self) {
        let order = self.focus_order();
        if !order.contains(&self.focus) {
            self.focus = order.first().copied().unwrap_or(Focus::List);
        }
        self.form
            .scroll
            .clamp(layout::compute(self).detail.attributes_extent);
        self.show_focused_attribute();
    }

    pub fn act(&mut self, action: Action) {
        let keyring = self.keyring().cloned();
        match action {
            Action::DeleteKeyring => {
                if let Some(keyring) = keyring {
                    self.open_dialog(dialog::Kind::DeleteKeyring {
                        collection: keyring.path.clone(),
                        label: keyring.shown_label().to_owned(),
                    });
                }
            }
            Action::Lock => {
                if let Some(keyring) = keyring {
                    self.commands.push(Command::Lock {
                        collection: keyring.path,
                    });
                }
            }
            Action::MakeDefault => {
                if let Some(keyring) = keyring {
                    self.commands.push(Command::MakeDefault {
                        collection: keyring.path,
                    });
                }
            }
            Action::NewItem => {
                if let Some(keyring) = keyring {
                    self.next_creation = self.next_creation.wrapping_add(1);
                    let id = self.next_creation;
                    self.creation = Some(Creation {
                        id,
                        collection: keyring.path.clone(),
                        selection: self.selection_epoch,
                        version: self.form.version(),
                    });
                    self.commands.push(Command::NewItem {
                        id,
                        collection: keyring.path,
                        label: loc::text(NEW_ITEM_LABEL).to_owned(),
                        attributes: Vec::new(),
                        secret: Default::default(),
                    });
                }
            }
            Action::DeleteItem => {
                if let Some(item) = self.item().cloned() {
                    self.open_dialog(dialog::Kind::DeleteItem {
                        item: item.path.clone(),
                        label: item.shown_label().to_owned(),
                    });
                }
            }
        }
    }

    pub fn add_attribute(&mut self) {
        self.form
            .attributes
            .push((Field::default(), Field::default()));
        self.form.raw_attributes.push(None);
        self.form.edited = true;
        self.focus = Focus::AttributeKey(self.form.attributes.len() - 1);
        self.show_focused_attribute();
    }

    pub fn remove_attribute(&mut self, at: usize) {
        if at >= self.form.attributes.len() {
            return;
        }
        self.form.attributes.remove(at);
        if let Some(raw) = self.form.raw_attributes.remove(at) {
            self.form.removed.push((raw.key, raw.value));
        }
        self.form.edited = true;
        self.settle_focus_after_attributes(at);
    }

    fn settle_focus_after_attributes(&mut self, removed: usize) {
        self.focus = match self.focus {
            Focus::AttributeKey(at) | Focus::AttributeValue(at) if at >= removed => {
                if self.form.attributes.is_empty() {
                    Focus::AddAttribute
                } else {
                    Focus::AttributeKey(at.min(self.form.attributes.len() - 1))
                }
            }
            other => other,
        };
        self.settle_focus();
    }

    /// Fetch the secret, or put one that is already here back out of sight.
    pub fn reveal(&mut self) {
        if self.pending_reveal.is_some() {
            return;
        }
        let Some(item) = self.item().cloned() else {
            return;
        };
        if self.form.secret_known {
            let revealed = self.form.revealed;
            self.form.show_secret(!revealed);
            return;
        }
        self.next_reveal = self.next_reveal.wrapping_add(1);
        let id = self.next_reveal;
        self.pending_reveal = Some((id, item.path.clone()));
        self.commands.push(Command::Reveal {
            id,
            item: item.path,
        });
    }

    /// Write the changed name, attributes, and — when it was read and edited —
    /// the secret back.
    pub fn save(&mut self) {
        let Some(path) = self.form.item_path() else {
            return;
        };
        if self.selected_item.as_deref() != Some(path) {
            self.refuse(d(
                "This form no longer belongs to the selected item. Reopen the item before saving.",
            ));
            return;
        }
        self.form.edited = true;
        self.form.error = None;
        self.pending_reveal = None;
        let prepared = self
            .form
            .prepare_save(self.next_save, self.selected_keyring.clone());
        self.submit_prepared_save(prepared);
    }

    fn submit_prepared_save(&mut self, prepared: Result<(PendingSave, SaveRequest), &'static str>) {
        match prepared {
            Ok((pending, request)) => {
                self.next_save = self.next_save.wrapping_add(1);
                self.latest_saves.insert(request.item.clone(), pending.id);
                self.failed_saves
                    .retain(|(p, _)| p.item.path != request.item);
                self.pending_save.push(pending);
                self.commands.push(Command::Save(request));
            }
            Err(reason) => self.refuse(d(reason)),
        }
    }

    fn current_save_pending(&self) -> bool {
        self.pending_save
            .iter()
            .any(|p| Arc::ptr_eq(&p.form_identity, &self.form.identity))
    }

    fn retain_form(&mut self) {
        if !self.form.edited && !self.current_save_pending() {
            return;
        }
        self.keep_pending_form();
        if self.form.item.is_some() {
            let mut form = std::mem::replace(&mut self.form, ItemForm::empty());
            form.collection = self.selected_keyring.clone();
            let key = (
                form.collection.clone().unwrap_or_default(),
                form.item.as_ref().expect("form item").path.clone(),
            );
            self.drafts.insert(key, form);
        }
        self.form.edited = false;
        self.pending_reveal = None;
    }

    fn restore_form(&mut self, mut form: ItemForm, navigation: bool) {
        self.pending_reveal = None;
        if navigation {
            form.show_secret(false);
        }
        self.form = form;
    }

    pub fn has_unsaved(&self) -> bool {
        self.form.edited
            || !self.drafts.is_empty()
            || !self.pending_save.is_empty()
            || !self.failed_saves.is_empty()
    }
    /// Whether a save is in flight or may already have reached an unresponsive keyring. Excludes
    /// Progress::Waiting retries so closing prompts instead of hanging on a dead keyring.
    pub fn saving(&self) -> bool {
        self.pending_save
            .iter()
            .any(|pending| pending.progress != Progress::Waiting)
    }

    #[must_use]
    pub fn retry_gate(&self) -> RetryGate {
        self.retries.clone()
    }

    /// A save that could not even be handed to the worker is a plain
    /// failure: nothing will try it again.
    pub fn save_channel_failed(&mut self, id: u64, item: String) {
        self.apply(Update::Saved {
            id,
            item,
            result: Err(SaveFailure::Failed(
                crate::pages::keyrings::secrets::Failure::Unreachable,
            )),
        });
    }

    fn has_in_flight_save(&self, form: &ItemForm) -> bool {
        let version = form.version();
        self.pending_save.iter().any(|pending| {
            Arc::ptr_eq(&pending.form_identity, &form.identity)
                && pending.version == version
                && pending.progress != Progress::Waiting
        })
    }

    pub fn save_all(&mut self) {
        let forms = std::mem::take(&mut self.drafts);
        for form in forms.values() {
            // A save only waiting to be tried again is replaced by a new one,
            // which the worker writes in its place.
            if form.edited && !self.has_in_flight_save(form) {
                let prepared = form.prepare_save(self.next_save, form.collection.clone());
                self.submit_prepared_save(prepared);
            }
        }
        self.drafts = forms;
        if self.form.edited && !self.has_in_flight_save(&self.form) {
            self.save();
        }
    }
    /// Discards unsaved edits and revokes waiting retries; saves already claimed by the worker or
    /// possibly taken by the keyring stay tracked until answered.
    pub fn discard_all(&mut self) {
        let retries = self.retries.clone();
        self.pending_save
            .retain_mut(|pending| match pending.progress {
                Progress::Waiting if retries.revoke(pending.id) => false,
                Progress::Waiting => {
                    pending.progress = Progress::Sending;
                    true
                }
                Progress::Sending | Progress::Unsettled => true,
            });
        self.drafts.clear();
        self.failed_saves.clear();
        self.latest_saves.clear();
        // Nothing is kept, so the form is emptied rather than moved aside.
        self.form.edited = false;
        self.form.identity = Arc::new(());
        self.clear_form();
        self.selected_item = None;
    }

    fn keep_pending_form(&mut self) {
        if self.form.item.is_none() {
            return;
        }
        let copy = self
            .form
            .clone_with_collection(self.selected_keyring.clone());
        let identity = &self.form.identity;
        for pending in self
            .pending_save
            .iter_mut()
            .chain(self.failed_saves.iter_mut().map(|(pending, _)| pending))
        {
            if Arc::ptr_eq(&pending.form_identity, identity) {
                pending.recovery = copy.clone_with_collection(pending.recovery.collection.clone());
            }
        }
    }

    /// Reopen a failed item's retained edits. Saving remains a separate,
    /// deliberate action, and keeps any edits made after the original request.
    pub fn retry_save(&mut self) {
        self.retain_form();
        let Some((pending, reason)) = self.failed_saves.pop() else {
            return;
        };
        let key = (
            pending.recovery.collection.clone().unwrap_or_default(),
            pending.item.path.clone(),
        );
        let form = self.drafts.remove(&key).unwrap_or(pending.recovery);
        self.selected_keyring = form.collection.clone();
        self.selected_item = form.item_path().map(str::to_owned);
        self.selection_epoch = self.selection_epoch.wrapping_add(1);
        self.restore_form(form, true);
        self.form.edited = true;
        self.form.error = Some(reason);
        self.focus = Focus::Save;
        self.show_selected();
        self.settle_focus();
    }

    pub fn save_label(&self) -> &'static str {
        loc::text(if self.form.error.is_some() {
            "Retry"
        } else {
            SAVE_LABEL
        })
    }

    /// A displayed field may have omitted control characters or shortened
    /// stored text. Editing it deliberately replaces that entire stored value.
    pub fn metadata_note(&self, target: Target) -> Option<&'static str> {
        let altered = match target {
            Target::Label => self.form.item.as_ref().is_some_and(|item| {
                item.label != self.form.label.text()
                    && !self.form.label_baseline.edited(&self.form.label)
            }),
            Target::AttributeKey(at) | Target::AttributeValue(at) => self
                .form
                .raw_attributes
                .get(at)
                .and_then(Option::as_ref)
                .zip(self.form.attributes.get(at))
                .is_some_and(|(raw, (key, value))| {
                    let (stored, baseline, field) = if matches!(target, Target::AttributeKey(_)) {
                        (&raw.key, raw.key_baseline, key)
                    } else {
                        (&raw.value, raw.value_baseline, value)
                    };
                    stored != field.text() && !baseline.edited(field)
                }),
            _ => false,
        };
        altered.then_some(loc::text("Shown partly; editing replaces the stored value"))
    }

    pub fn open_dialog(&mut self, kind: dialog::Kind) {
        self.dialog = Some(Dialog::new(kind));
        self.focus = Focus::DialogConfirm;
        self.refresh_hover();
    }

    pub fn close_dialog(&mut self) {
        self.dialog = None;
        self.settle_focus();
        self.refresh_hover();
    }

    pub fn confirm_dialog(&mut self) {
        if !self.enabled(Target::DialogConfirm) {
            return;
        }
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        let command = match &dialog.kind {
            dialog::Kind::DeleteKeyring { collection, .. } => Command::DeleteKeyring {
                collection: collection.clone(),
            },
            dialog::Kind::DeleteItem { item, .. } => Command::DeleteItem { item: item.clone() },
        };
        self.commands.push(command);
        self.close_dialog();
    }

    pub fn scroll(&mut self, wheel: Wheel) -> bool {
        let Some((x, y)) = self.pointer else {
            return false;
        };
        if self.dialog.is_some() {
            return false;
        }
        let layout = layout::compute(self);
        let changed = if layout.sidebar.rows_area.holds(x, y) {
            self.list_scroll.wheel(
                wheel,
                WHEEL_ROWS * usize::try_from(theme::item_row_height()).unwrap_or(0),
                1.0,
                layout.sidebar.extent,
            )
        } else if layout.detail.attributes_area.holds(x, y)
            || layout.detail.attributes_bar.track.holds(x, y)
        {
            self.form.scroll.wheel(
                wheel,
                WHEEL_ROWS * usize::try_from(layout::attribute_row_height()).unwrap_or(0),
                1.0,
                layout.detail.attributes_extent,
            )
        } else {
            false
        };
        if changed {
            self.refresh_hover();
        }
        changed
    }

    fn show_focused_attribute(&mut self) {
        let at = match self.focus {
            Focus::AttributeKey(at) | Focus::AttributeValue(at) => at,
            _ => return,
        };
        if at >= self.form.attributes.len() || self.dialog.is_some() {
            return;
        }
        let extent = layout::compute(self).detail.attributes_extent;
        let stride = usize::try_from(layout::attribute_row_height()).unwrap_or(0);
        if self.form.scroll.reveal(
            at * stride,
            usize::try_from(theme::field_height()).unwrap_or(0),
            extent,
        ) {
            self.refresh_hover();
        }
    }

    /// How tall the column's lines are and how much of them it shows, in
    /// pixels.
    fn list_extent(&self) -> Extent {
        layout::compute(self).sidebar.extent
    }

    fn show_selected(&mut self) {
        let Some(selected) = self.selected_row() else {
            return;
        };
        let rows = self.rows();
        let Some(at) = rows.iter().position(|row| *row == selected) else {
            return;
        };
        let top: i32 = rows.iter().take(at).map(|row| Self::row_height(*row)).sum();
        let pixels = |length: i32| usize::try_from(length).unwrap_or(0);
        let extent = self.list_extent();
        self.list_scroll
            .reveal(pixels(top), pixels(Self::row_height(selected)), extent);
    }

    pub fn refresh_hover(&mut self) {
        let Some((x, y)) = self.pointer else {
            self.hovered = None;
            return;
        };
        self.hovered = layout::compute(self).target(x, y);
    }
}

const NEW_ITEM_LABEL: &str = "New item";

/// Describes a secret solely by character length without exposing content; shared by the form field
/// and accessibility "Point at..." output.
#[must_use]
pub fn described_length(secret: &str) -> String {
    match secret.chars().count() {
        0 => loc::text("empty").to_owned(),
        1 => crate::service_locale::plural("secret.character.count", 1, &[("count", "1")]),
        many => crate::service_locale::plural(
            "secret.character.count",
            many as u64,
            &[("count", &seeddesk_app_services::regional::integer(many))],
        ),
    }
}

impl seeddesk_app_widgets::field_input::Host for App {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        let target = self.focused_target()?;
        if !self.enabled(target) || (target == Target::Secret && !self.form.secret_known) {
            return None;
        }
        let area = layout::compute(self).field_text_area(target)?;
        Some(theme::field().view(&self.text, self.field(target)?, area))
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        let target = self.focused_target()?;
        if !self.enabled(target) || (target == Target::Secret && !self.form.secret_known) {
            return None;
        }
        self.field_mut(target)
    }
    fn text_field_changed(&mut self) {
        if let Some(target) = self.focused_target() {
            self.touched(target);
        }
    }
    fn refused_sensitive_copy(&mut self) {
        self.refuse_copy();
    }
    fn text_field_paste_failed(
        &mut self,
        failure: seeddesk_app_widgets::field_input::PasteFailure,
    ) {
        use seeddesk_app_widgets::field_input::PasteFailure;
        self.refuse(d(match failure {
            PasteFailure::Unsuitable => "The clipboard does not contain plain text.",
            PasteFailure::Unreadable => {
                "The clipboard did not finish sending text. Copy the text and try again."
            }
            PasteFailure::TooLong => "That clipboard text is too long for this field.",
        }));
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        let Some(target) = layout::compute(self).target(x, y) else {
            return false;
        };
        if self.enabled(target)
            && self.field(target).is_some()
            && (target != Target::Secret || self.form.secret_known)
        {
            self.focus_field(target);
            true
        } else {
            false
        }
    }
}

impl App {
    fn command_targets(&self) -> Vec<(Target, String)> {
        let mut targets: Vec<_> = Action::ALL
            .into_iter()
            .map(|a| (Target::Action(a), a.description().into()))
            .chain(
                [
                    (Target::Reveal, "Reveal secret"),
                    (Target::Save, "Save item"),
                    (Target::RetrySave, "Reopen failed save"),
                    (Target::AddAttribute, "Add attribute"),
                    (Target::DialogConfirm, "Confirm keyring change"),
                    (Target::DialogCancel, "Cancel keyring change"),
                ]
                .into_iter()
                .map(|(t, key)| (t, loc::text(key).into())),
            )
            .collect();
        targets.extend(
            self.form
                .attributes
                .iter()
                .enumerate()
                .map(|(i, (key, _))| {
                    (
                        Target::RemoveAttribute(i),
                        loc::deferred_with_raw_fallback(
                            "Remove attribute {value}",
                            "value",
                            key.text(),
                            "Remove attribute:",
                        )
                        .into(),
                    )
                }),
        );
        targets.extend(self.rows().into_iter().filter_map(|row| {
            let label = match row {
                Row::Keyring(i) => self.contents.keyrings.get(i)?.shown_label(),
                Row::Item(i) => self.keyring()?.items.get(i)?.shown_label(),
            };
            Some((
                Target::Row(row),
                loc::deferred_with_raw_fallback("Open {label}", "label", label, "Open:").into(),
            ))
        }));
        targets
    }
    fn enter_target(&self) -> Option<Target> {
        if self.dialog.is_some() {
            return Some(if self.focus == Focus::DialogCancel {
                Target::DialogCancel
            } else {
                Target::DialogConfirm
            });
        }
        if matches!(
            self.focus,
            Focus::Label | Focus::AttributeKey(_) | Focus::AttributeValue(_) | Focus::Secret
        ) && self.item().is_some()
        {
            return Some(Target::Save);
        }
        self.focused_target()
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::commands::{Command, Shortcut, Table};
        let mut table = Table::new(self.command_targets().into_iter().enumerate().map(
            |(i, (target, name))| {
                let mut entry =
                    Command::new(i as u32, name, Common::Grip).enabled(self.enabled(target));
                if Some(target) == self.enter_target() {
                    entry = entry.shortcut(Shortcut::named(Key::Enter).any_modifiers());
                }
                if Some(target) == self.focused_target()
                    && matches!(
                        target,
                        Target::Action(_)
                            | Target::AddAttribute
                            | Target::Reveal
                            | Target::Save
                            | Target::RetrySave
                            | Target::DialogConfirm
                            | Target::DialogCancel
                    )
                {
                    entry = entry.shortcut(Shortcut::named(Key::Space).any_modifiers());
                }
                if target == Target::DialogCancel && self.dialog.is_some() {
                    entry = entry.shortcut(Shortcut::named(Key::Escape).any_modifiers());
                }
                entry
            },
        ));
        let mut dismiss = Command::new(10_000, loc::text("Dismiss message"), Common::Close)
            .enabled(self.dialog.is_none() && !self.message.is_empty());
        if self.dialog.is_none() {
            dismiss = dismiss.shortcut(Shortcut::named(Key::Escape).any_modifiers());
        }
        table.commands.push(dismiss);
        table
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        if action == 10_000 {
            self.message.clear();
            return true;
        }
        let Some((target, _)) = self.command_targets().get(action as usize).cloned() else {
            return false;
        };
        self.activate(target);
        self.refresh_hover();
        true
    }
}

pub struct KeyringsPage {
    app: App,
    keyring: Option<keyring::Commands>,
}

impl KeyringsPage {
    pub fn new(text: Text, environment: &Environment) -> Self {
        let (answers, incoming) = channel::channel::<Update>();
        let inserted = environment.loop_handle.insert_source(
            incoming,
            |event, (), window: &mut window_shell::Shell<crate::Settings>| {
                if let channel::Event::Msg(update) = event {
                    crate::Settings::with_page::<KeyringsPage>(window, PageId::Keyrings, |page| {
                        page.app.apply(update);
                        true
                    });
                }
            },
        );
        let mut app = App::new(text, TimeZone::local());
        // The keyring is reached from threads of its own, and this returns
        // before either has said anything. A page with no keyring behind it
        // opens all the same and says why once the answer arrives.
        let keyring = match inserted {
            Ok(_) => Some(keyring::start(answers, app.retry_gate())),
            Err(error) => {
                eprintln!("settings: the keyring cannot answer the window: {error}");
                app.refuse(
                    "The keyring cannot be reached from this window. Close it and open it again.",
                );
                None
            }
        };
        app.read_from(false);
        let mut page = Self { app, keyring };
        page.settle_commands();
        page
    }

    fn settle_commands(&mut self) {
        for command in std::mem::take(&mut self.app.commands) {
            let had_channel = self.keyring.is_some();
            let failed = match &self.keyring {
                Some(keyring) => keyring.send(command).err().map(|error| error.0),
                None => Some(command),
            };
            let Some(command) = failed else {
                continue;
            };
            self.keyring = None;
            let failure = super::secrets::Failure::Unreachable;
            let update = match command {
                Command::NewItem { id, .. } => Update::Made {
                    id,
                    result: Err(failure),
                },
                Command::Reveal { id, item } => Update::Secret {
                    id,
                    item,
                    result: Err(failure),
                },
                Command::Save(request) => {
                    self.app.save_channel_failed(request.id, request.item);
                    continue;
                }
                _ => {
                    if had_channel {
                        self.app.refuse(
                            "The keyring stopped answering. Close this window and open it again.",
                        );
                    }
                    continue;
                }
            };
            self.app.apply(update);
        }
    }
}

impl Page for KeyringsPage {
    fn focus_geometry(&self) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        let target = self.app.focused_target()?;
        let shown = layout::compute(&self.app).shown(target);
        Some(crate::page::focus_at(format!("{target:?}"), shown))
    }
    fn preclose(&self) -> crate::page::Preclose<'_> {
        if self.app.saving() {
            crate::page::Preclose::Saving(loc::text("the keyring settings"))
        } else if self.app.has_unsaved() {
            crate::page::Preclose::Unsaved(loc::text("the keyring settings"))
        } else {
            crate::page::Preclose::Clean
        }
    }
    fn save_before_close(&mut self) {
        self.app.save_all();
        self.settle_commands();
    }
    fn discard_before_close(&mut self) {
        self.app.discard_all();
    }
    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        self.app.command_table()
    }
    fn command(&mut self, _: &mut Input, action: u32) -> bool {
        let changed = self.app.run_table_command(action);
        self.settle_commands();
        changed
    }
    fn resized(&mut self, width: i32, height: i32) {
        self.app.resized(width, height);
    }
    fn set_scale(&mut self, scale: i32) {
        self.app.text.set_scale(scale);
    }
    fn appearance_changed(&mut self) {
        self.app.appearance_changed();
    }
    fn poll(&mut self, input: Option<&mut Input>, now: Instant) -> bool {
        let changed = input.is_some_and(|input| input.poll(&mut self.app, now));
        self.settle_commands();
        changed
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        super::paint::frame(canvas, &self.app);
    }
    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        // While the divider beside the column has the keys, the ones it moves
        // by are its own; any other gives them back and is read as ever.
        let mut gave_back = false;
        if self.app.column_split.has_keys() {
            if self.app.dialog.is_some() {
                gave_back = self.app.column_split.give_keys_back();
            } else {
                let layout = layout::compute(&self.app);
                let key =
                    keys::Key::from_keysym(event.keysym.raw()).unwrap_or(keys::Key::Character);
                if split_pane::key_in_window(
                    &mut [(&mut self.app.column_split, &layout.split)],
                    key,
                    modifiers.ctrl,
                ) {
                    return true;
                }
                gave_back = true;
            }
        }
        let modifiers = keys::modifiers(modifiers);
        if input.key(
            &mut self.app,
            event.keysym.raw(),
            event.utf8.as_deref(),
            modifiers,
        ) {
            return true;
        }
        let Some((key, typed)) =
            keys::pressed(event.keysym.raw(), event.utf8.as_deref(), modifiers)
        else {
            return gave_back;
        };
        let changed = self.app.key(key, modifiers, typed.as_deref());
        self.settle_commands();
        changed || gave_back
    }
    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool {
        input.focus(&mut self.app, focused);
        if focused {
            // Coming back to the page is when somebody expects it to show
            // what another program has put into a keyring meanwhile.
            self.app.read();
            self.settle_commands();
        } else {
            self.app.column_split.give_keys_back();
        }
        true
    }
    fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        modifiers: Modifiers,
    ) -> bool {
        // The divider beside the column reads the pointer first, so a box
        // under its grip never takes a press meant for it; never while a
        // dialog stands in front of it.
        let divider_changed = if self.app.dialog.is_none() {
            let layout = layout::compute(&self.app);
            let pointed = self
                .app
                .column_split
                .pointer_at(&layout.split, (x, y), kind);
            if pointed.taken {
                let mut changed = pointed.redraw;
                if matches!(kind, PointerEventKind::Press { .. }) {
                    // Nothing either side is under the pointer while it
                    // holds the divider.
                    changed |= self.app.pointer_left();
                }
                return changed;
            }
            pointed.redraw
        } else {
            self.app.column_split.leave()
        };
        let text_handled = match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                input.motion(&mut self.app, x)
            }
            PointerEventKind::Press { button, serial, .. } if *button == BTN_LEFT => {
                input.clipboard.serial(*serial);
                input.press(&mut self.app, x, y, modifiers.shift)
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                input.release(&mut self.app)
            }
            _ => false,
        };
        if text_handled {
            return true;
        }
        let changed = match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y) | self.app.press()
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                let changed = self.app.pointer_moved(x, y) | self.app.release();
                self.settle_commands();
                changed
            }
            PointerEventKind::Axis { vertical, .. } => self.app.scroll(Wheel::of(vertical)),
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        };
        changed || divider_changed
    }
    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.app.hovered_button_state()
    }
    fn cursor(&mut self) -> CursorShape {
        self.app
            .column_split
            .cursor()
            .filter(|_| self.app.dialog.is_none())
            .unwrap_or_else(|| CursorShape::for_button(self.app.hovered_button_state()))
    }
    fn dividers(&mut self) -> Vec<&mut SplitPane> {
        if self.app.dialog.is_none() {
            vec![&mut self.app.column_split]
        } else {
            Vec::new()
        }
    }
    fn remember_dividers(&mut self, memory: &Memory) {
        self.app.column_split = self.app.column_split.clone().remembered_in(memory);
    }
    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::payload(&self.app, x, y)?).ok()
    }
    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::inventory(&self.app, max_nodes)).ok()
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn navigation_moves_unsent_fields_and_their_undo_and_reopens_secrets_hidden() {
        let mut app = filled_item(0);
        type_into(&mut app, Target::Label, " draft");
        type_into(&mut app, Target::AttributeValue(0), " draft");
        app.form.secret_known = true;
        app.form.show_secret(true);
        type_into(&mut app, Target::Secret, "new secret");
        app.remove_attribute(1);
        let version = app.form.version();
        let identity = app.form.identity.clone();
        app.select_item(Some(0));
        assert_eq!(app.form.version(), version);
        assert!(std::sync::Arc::ptr_eq(&identity, &app.form.identity));
        assert!(app.form.revealed);
        app.select_item(Some(1));
        assert!(app.has_unsaved());
        assert_eq!(app.drafts.len(), 1);
        app.select_item(Some(0));
        assert_eq!(app.form.version(), version);
        assert!(std::sync::Arc::ptr_eq(&identity, &app.form.identity));
        assert_eq!(app.form.secret.text(), "new secret");
        assert!(app.form.secret_edited && !app.form.revealed && app.form.secret.is_secret());
        assert_eq!(app.form.attributes.len(), 1);
        assert!(app.form.label.undo());
        assert_eq!(app.form.label.text(), "Mail draf");
        while app.form.label.undo() {}
        assert_eq!(app.form.label.text(), "Mail");
        app.select_row(Row::Keyring(0));
        assert!(app.has_unsaved());
        app.select_item(Some(0));
        assert_eq!(app.form.secret.text(), "new secret");
        app.save();
        assert!(
            matches!(app.commands.last(), Some(Command::Save(SaveRequest { item, secret: Some(secret), .. })) if item == MAIL && secret == "new secret")
        );
        let pending = app.pending_save.last().expect("the admitted save").clone();
        app.discard_all();
        assert!(
            app.saving() && app.has_unsaved(),
            "discard cannot abandon a save already admitted"
        );
        app.apply(Update::Saved {
            id: pending.id,
            item: pending.item.path,
            result: Ok(()),
        });
        assert!(!app.has_unsaved());
    }

    #[test]
    fn creation_replies_are_fenced_by_request_navigation_and_form_version() {
        use crate::pages::keyrings::secrets::Failure;
        for steering in 0..5 {
            let mut app = filled();
            app.select_item(Some(0));
            app.act(Action::NewItem);
            let id = app.creation.as_ref().unwrap().id;
            match steering {
                0 => {
                    type_into(&mut app, Target::Label, " newer");
                }
                1 => {
                    app.select_item(Some(1));
                    type_into(&mut app, Target::Label, " newer");
                }
                2 => {
                    app.select_item(Some(1));
                    app.select_item(Some(0));
                }
                3 => {
                    app.act(Action::NewItem);
                }
                _ => {}
            }
            let before = app.form.version();
            let selected = app.selected_item.clone();
            app.commands.clear();
            app.apply(Update::Made {
                id,
                result: if steering == 4 {
                    Err(Failure::Refused)
                } else {
                    Ok("/c/login/new".into())
                },
            });
            assert_eq!(app.form.version(), before);
            assert_eq!(app.selected_item, selected);
            if steering == 3 {
                assert!(app.creation.is_some());
            } else {
                assert!(app.creation.is_none());
            }
            if steering != 4 {
                assert_eq!(
                    app.commands,
                    [Command::Read {
                        user_action: true,
                        selected: Some(LOGIN.into())
                    }]
                );
            }
        }
        let mut app = filled_item(0);
        app.act(Action::NewItem);
        let id = app.creation.as_ref().unwrap().id;
        app.apply(Update::Made {
            id,
            result: Ok("/c/login/new".into()),
        });
        assert_eq!(app.selected_item.as_deref(), Some("/c/login/new"));
        assert!(app.creation.is_none());
    }

    #[test]
    fn closing_saves_hidden_drafts_once_and_latest_acknowledgements_own_them() {
        use crate::pages::keyrings::secrets::Failure;
        let mut app = filled_item(0);
        type_into(&mut app, Target::Label, " A");
        app.select_item(Some(1));
        type_into(&mut app, Target::Label, " B");
        let selection = app.selected_item.clone();
        let version = app.form.version();
        app.save_all();
        assert_eq!(app.selected_item, selection);
        assert_eq!(app.form.version(), version);
        assert!(app.saving());
        let saves = app.pending_save.clone();
        assert_eq!(saves.len(), 2);
        app.save_all();
        assert_eq!(
            app.pending_save.len(),
            2,
            "no duplicate unchanged sent saves"
        );
        for pending in saves {
            app.apply(Update::Saved {
                id: pending.id,
                item: pending.item.path,
                result: Ok(()),
            });
        }
        assert!(!app.saving() && !app.has_unsaved());
        app.select_item(Some(0));
        type_into(&mut app, Target::Label, " older");
        app.save();
        let pending = app.pending_save.last().unwrap().clone();
        app.select_item(Some(1));
        app.select_item(Some(0));
        type_into(&mut app, Target::Label, " newer");
        app.apply(Update::Saved {
            id: pending.id,
            item: pending.item.path.clone(),
            result: Ok(()),
        });
        assert!(app.form.edited && app.form.label.text().ends_with("older newer"));
        app.select_item(Some(1));
        let mut gone = contents();
        gone.keyrings[0].locked = true;
        gone.keyrings[0].items.clear();
        app.apply(Update::Contents(Box::new(gone), false));
        app.apply(Update::ReadFailed(Failure::Unreachable));
        app.apply(Update::NoService);
        assert_eq!(
            app.drafts.len(),
            1,
            "missing/locked/unreadable leaves the draft owned"
        );
        app.save_all();
        let pending = app.pending_save.last().unwrap().clone();
        app.apply(Update::Saved {
            id: pending.id,
            item: pending.item.path,
            result: Err(SaveFailure::Failed(Failure::Refused)),
        });
        assert!(!app.saving() && app.has_unsaved());
        app.discard_all();
        assert!(!app.has_unsaved());
    }

    #[test]
    fn saving_a_changed_field_preserves_every_untouched_raw_metadata_value() {
        let mut app = filled();
        let mut item = app.contents.keyrings[0].items[0].clone();
        item.label = "Mail\nraw".into();
        item.attributes = vec![
            ("multiline\nkey".into(), "raw\nvalue".into()),
            ("note".into(), "x".repeat(70_000)),
        ];
        app.contents.keyrings[0].items[0] = item.clone();
        app.select_item(Some(0));
        assert!(app.metadata_note(Target::Label).is_some());
        assert!(app.metadata_note(Target::AttributeKey(0)).is_some());
        // Fields keep their whole content, so a long single-line value
        // is shown completely and carries no "shown partly" note.
        assert!(app.metadata_note(Target::AttributeValue(1)).is_none());
        // Looking at a value — pressing
        // into it, walking and selecting with the keys, selecting all — is
        // not editing it.
        for target in [Target::Label, Target::AttributeKey(0)] {
            let area = crate::pages::keyrings::layout::compute(&app)
                .field_text_area(target)
                .expect("a visible box");
            let (x, y) = rect_centre(area);
            app.pointer_moved(x, y);
            assert!(app.press());
            app.release();
            for key in [Key::Home, Key::Right, Key::End] {
                app.key(key, PLAIN, None);
            }
            app.key(Key::Left, SHIFT, None);
            app.field_mut(target).expect("a box").select_all();
            app.field_mut(target).expect("a box").place_caret(1, true);
            assert!(
                app.metadata_note(target).is_some(),
                "{target:?} still says so"
            );
        }
        type_into(&mut app, Target::AttributeValue(0), "!");
        app.save();
        let Some(Command::Save(SaveRequest {
            label, attributes, ..
        })) = app.commands.last()
        else {
            panic!("partial metadata save");
        };
        assert_eq!(*label, None, "the untouched raw label is not written");
        assert_eq!(
            *attributes,
            [AttributeEdit {
                change: AttributeChange::Set {
                    key: item.attributes[0].0.clone(),
                    value: "rawvalue!".to_owned(),
                },
                before: Some(item.attributes[0].1.clone()),
            }],
            "only the edited value goes, under its stored name; the shortened \
             untouched value is not sent at all"
        );
        assert_eq!(app.pending_save[0].item.attributes[1], item.attributes[1]);
    }

    /// A form copied aside for recovery keeps knowing which boxes were
    /// edited, although a copied box starts its revisions again.
    #[test]
    fn a_recovered_form_still_knows_which_raw_values_were_edited() {
        let mut app = filled();
        let mut item = app.contents.keyrings[0].items[0].clone();
        item.label = "Mail\nraw".into();
        item.attributes = vec![("multiline\nkey".into(), "raw\nvalue".into())];
        app.contents.keyrings[0].items[0] = item.clone();
        app.select_item(Some(0));
        app.field_mut(Target::Label).unwrap().select_all();
        type_into(&mut app, Target::AttributeValue(0), "!");
        let saved = save_and_pop(&mut app);
        app.select_item(Some(1));
        finish_save(
            &mut app,
            saved.id,
            saved.item,
            Err(SaveFailure::Failed(Failure::Refused)),
        );
        app.drafts.clear();
        app.retry_save();
        assert!(app.metadata_note(Target::Label).is_some());
        assert!(app.metadata_note(Target::AttributeKey(0)).is_some());
        let retried = save_and_pop(&mut app);
        assert_eq!(retried.label, None);
        assert_eq!(
            retried.attributes,
            [AttributeEdit {
                change: AttributeChange::Set {
                    key: "multiline\nkey".into(),
                    value: "rawvalue!".into(),
                },
                before: Some("raw\nvalue".into()),
            }]
        );
    }

    #[test]
    fn a_successful_save_updates_only_its_field_baselines_without_overwriting_later_edits() {
        let mut app = filled_item(0);
        type_into(&mut app, Target::Label, " saved");
        let saved = save_and_pop(&mut app);
        type_into(&mut app, Target::AttributeValue(0), " later");
        finish_save(&mut app, saved.id, saved.item, Ok(()));
        assert!(app.status_line().text.starts_with("Unsaved changes."));
        let later = save_and_pop(&mut app);
        assert_eq!(
            later.label, None,
            "the already saved label is now untouched"
        );
        assert!(!later.attributes.is_empty());
    }

    #[test]
    fn a_late_save_never_retargets_the_next_items_fields_or_secret() {
        let mut app = filled_item(0);
        type_into(&mut app, Target::Label, " saved");
        let saved = save_and_pop(&mut app);
        app.select_item(Some(1));
        type_into(&mut app, Target::Label, " changed");
        app.form.secret_known = true;
        app.form.secret_edited = true;
        app.form.secret.set("B's secret");
        finish_save(&mut app, saved.id, saved.item, Ok(()));
        app.apply(Update::Contents(Box::new(contents()), false));
        assert_eq!(app.form.item.as_ref().unwrap().path, "/c/login/2");
        assert_eq!(app.form.label.text(), "Router changed");
        let saved_b = save_and_pop(&mut app);
        assert_eq!(saved_b.item, "/c/login/2");
        assert_eq!(
            saved_b.label.map(|label| label.after).as_deref(),
            Some("Router changed")
        );
        assert_eq!(saved_b.secret.as_deref(), Some("B's secret"));
        // Leaving and reopening A also starts a different form lifetime.
        app.select_item(Some(0));
        let saved_a = save_and_pop(&mut app);
        app.select_item(Some(1));
        app.select_item(Some(0));
        let before = app.form.version();
        finish_save(&mut app, saved_a.id, saved_a.item, Ok(()));
        assert_eq!(app.form.version(), before);
        assert!(!app.form.edited);
    }

    #[test]
    fn a_superseded_save_releases_only_its_pending_record_without_marking_edits_saved() {
        let mut app = filled_item(0);
        type_into(&mut app, Target::Label, " first");
        app.save();
        let first = app.pending_save[0].id;
        type_into(&mut app, Target::Label, " later");
        app.save();
        app.select_item(Some(1));
        type_into(&mut app, Target::Label, " B");
        app.save();
        let version = app.form.version();
        app.apply(Update::Superseded {
            id: first,
            item: MAIL.into(),
        });
        assert_eq!(app.pending_save.len(), 2);
        assert_eq!(app.form.version(), version);
        assert!(app.form.edited);
        assert!(app
            .pending_save
            .iter()
            .any(|pending| pending.item.path == "/c/login/2"));
    }

    #[test]
    fn an_offscreen_save_failure_names_the_item_and_retry_restores_all_its_edits() {
        for failure in [
            SaveFailure::Failed(Failure::Refused),
            SaveFailure::Waiting(Failure::NoService),
            SaveFailure::Unsettled(Failure::Unreachable),
            SaveFailure::Overtaken,
            SaveFailure::Unconfirmed,
        ] {
            let mut app = filled_item(0);
            type_into(&mut app, Target::Label, " edit");
            type_into(&mut app, Target::AttributeValue(0), " changed");
            app.form.secret_known = true;
            app.form.secret_edited = true;
            app.form.secret.set("A's unsaved secret");
            let saved = save_and_pop(&mut app);
            type_into(&mut app, Target::Label, " later");
            app.select_item(Some(1));
            let before = app.form.version();
            finish_save(&mut app, saved.id, saved.item.clone(), Err(failure));
            assert_eq!(app.form.version(), before);
            assert!(!app.form.edited, "B is still untouched");
            assert!(app.status_line().text.contains("Saving 'Mail' failed:"));
            assert!(app.enabled(Target::RetrySave));
            app.activate(Target::RetrySave);
            assert_eq!(app.selected_item.as_deref(), Some(saved.item.as_str()));
            assert_eq!(app.form.label.text(), "Mail edit later");
            assert_eq!(app.form.secret.text(), "A's unsaved secret");
            app.commands.clear();
            app.save();
            assert!(
                matches!(app.commands.as_slice(), [Command::Save(SaveRequest { item: target, secret: Some(secret), .. })]
                if target == &saved.item && secret == "A's unsaved secret")
            );
        }
    }

    #[test]
    fn a_mismatched_form_cannot_enqueue_a_save_and_an_older_save_cannot_reset_a_newer_one() {
        let mut app = filled_item(0);
        app.selected_item = Some("/c/login/2".into());
        app.save();
        assert!(app.commands.is_empty());
        app.select_item(Some(0));
        type_into(&mut app, Target::Label, " first");
        let saved = save_and_pop(&mut app);
        type_into(&mut app, Target::Label, " second");
        app.save();
        finish_save(&mut app, saved.id, saved.item, Ok(()));
        assert!(app.form.edited);
        assert_eq!(app.form.item.as_ref().unwrap().label, "Mail");
    }

    #[test]
    fn newly_duplicate_attribute_keys_are_refused_without_dropping_another_row() {
        let mut app = filled_item(0);
        app.add_attribute();
        type_into(&mut app, Target::AttributeKey(2), "service");
        type_into(&mut app, Target::AttributeValue(2), "other");
        app.save();
        assert!(app.commands.is_empty());
        assert_eq!(app.form.attributes.len(), 3);
        assert!(app.message.text().contains("already stored"));
    }

    #[test]
    fn failed_save_and_unreadable_refresh_keep_the_unsaved_form_with_retry() {
        let mut app = filled_item(0);
        type_into(&mut app, Target::Label, " edit");
        let saved = save_and_pop(&mut app);
        assert!(app.form.edited, "sending is not saving");
        finish_save(
            &mut app,
            saved.id,
            saved.item,
            Err(SaveFailure::Failed(Failure::Refused)),
        );
        app.apply(Update::Contents(Box::new(contents()), false));
        assert_eq!(app.form.label.text(), "Mail edit");
        assert!(app.form.edited);
        assert_eq!(app.save_label(), "Retry");
        assert!(app
            .status_line()
            .text
            .contains("The keyring refused the request."));
        app.apply(Update::ReadFailed(Failure::Unreachable));
        app.apply(Update::NoService);
        assert_eq!(app.form.label.text(), "Mail edit");
        assert!(app.item().is_some(), "the unsaved form stays visible");
        let retried = save_and_pop(&mut app);
        type_into(&mut app, Target::Label, " later");
        finish_save(&mut app, retried.id, retried.item, Ok(()));
        app.apply(Update::Contents(Box::new(contents()), false));
        assert_eq!(app.form.label.text(), "Mail edit later");
        assert!(
            app.form.edited,
            "an older acknowledgement cannot save a newer edit"
        );
    }

    #[test]
    fn pending_reveals_are_unique_and_terminal_replies_cannot_overwrite_edits_or_hide() {
        let mut app = filled_item(0);
        app.reveal();
        let id = app.pending_reveal.as_ref().unwrap().0;
        assert!(!app.enabled(Target::Reveal));
        app.activate(Target::Reveal);
        app.reveal();
        assert_eq!(app.commands.len(), 1);
        app.commands.clear();
        let reply = Update::Secret {
            id,
            item: MAIL.to_owned(),
            result: Ok("pw".into()),
        };
        app.apply(reply.clone());
        assert!(app.pending_reveal.is_none() && app.form.revealed);
        assert!(app.enabled(Target::Reveal));
        type_into(&mut app, Target::Secret, "!");
        app.reveal();
        assert!(!app.form.revealed);
        app.apply(reply);
        assert_eq!(app.form.secret.text(), "pw!");
        assert!(app.form.secret_edited);
        assert!(!app.form.revealed);
    }

    #[test]
    fn stale_reveal_ids_and_items_are_ignored_after_selection_reset_or_dispatch_failure() {
        let mut app = filled_item(0);
        app.reveal();
        let old = app.pending_reveal.as_ref().unwrap().0;
        app.select_row(Row::Item(1));
        assert!(app.pending_reveal.is_none());
        app.select_row(Row::Item(0));
        app.reveal();
        let current = app.pending_reveal.as_ref().unwrap().0;
        assert_ne!(old, current);
        for (id, item) in [(old, MAIL.to_owned()), (current, "another-item".to_owned())] {
            app.apply(Update::Secret {
                id,
                item,
                result: Ok("stale".into()),
            });
            assert!(!app.form.secret_known);
            assert_eq!(app.pending_reveal.as_ref().unwrap().0, current);
        }
        app.apply(Update::Secret {
            id: current,
            item: MAIL.to_owned(),
            result: Err(crate::pages::keyrings::secrets::Failure::Locked),
        });
        assert!(app.pending_reveal.is_none());
        assert!(app.enabled(Target::Reveal));
        assert!(app.message.is_trouble());
        app.reveal();
        let id = app.pending_reveal.as_ref().unwrap().0;
        app.apply(Update::Secret {
            id,
            item: MAIL.to_owned(),
            result: Err(crate::pages::keyrings::secrets::Failure::Unreachable),
        });
        assert!(app.enabled(Target::Reveal));
        app.apply(Update::Secret {
            id,
            item: MAIL.to_owned(),
            result: Ok("stale".into()),
        });
        assert!(!app.form.secret_known);
        app.reveal();
        let id = app.pending_reveal.as_ref().unwrap().0;
        app.fill_form(&app.item().unwrap().clone());
        assert!(app.pending_reveal.is_none());
        app.apply(Update::Secret {
            id,
            item: MAIL.to_owned(),
            result: Ok("stale".into()),
        });
        assert!(!app.form.secret_known);
    }

    use super::{
        described_length, Action, Focus, Key, Row, Target, ATTRIBUTES_HEADING, LOCKED_KEYRING_LINE,
        NOTHING_PICKED_LINE, SECRET_HIDDEN_HINT,
    };
    use crate::pages::keyrings::dialog::Kind;
    use crate::pages::keyrings::fake_service::{Behaviour, FakeKeyring};
    use crate::pages::keyrings::fixture::{
        app, contents, filled, filled_item, paint_frame, type_into,
    };
    use crate::pages::keyrings::keyring::{
        AttributeChange, AttributeEdit, Command, LabelEdit, SaveFailure, SaveRequest, Update,
        Worker, CALL_TIMEOUT,
    };
    use crate::pages::keyrings::model::{Contents, Item};
    use crate::pages::keyrings::secrets::{Failure, NO_SERVICE_LINE};
    use seeddesk_app_widgets::status_line::{Tone, Words};
    use seeddesk_settings_ui::test_support::{rect_centre, CTRL, PLAIN, SHIFT};
    use seeddesk_ui::ButtonState;

    const LOGIN: &str = "/c/login";
    const BACKUPS: &str = "/c/backups";
    const MAIL: &str = "/c/login/1";
    const SERVICE_LOGIN: &str = "/org/freedesktop/secrets/collection/login";
    const SERVICE_MAIL: &str = "/org/freedesktop/secrets/collection/login/1";

    #[track_caller]
    fn save_and_pop(app: &mut super::App) -> SaveRequest {
        app.save();
        match app.commands.pop() {
            Some(Command::Save(request)) => request,
            other => panic!("expected Command::Save, got {other:?}"),
        }
    }

    fn finish_save(
        app: &mut super::App,
        id: u64,
        item: impl Into<String>,
        result: Result<(), SaveFailure>,
    ) {
        app.apply(Update::Saved {
            id,
            item: item.into(),
            result,
        });
    }

    #[track_caller]
    fn reveal_secret(app: &mut super::App, item: &str, secret: &str) {
        app.reveal();
        let id = app.pending_reveal.as_ref().expect("pending reveal").0;
        app.commands.clear();
        app.apply(Update::Secret {
            id,
            item: item.to_owned(),
            result: Ok(secret.into()),
        });
    }

    #[track_caller]
    fn sidebar_row_area(app: &super::App, target: Row) -> seeddesk_app_drawing::geom::Rect {
        crate::pages::keyrings::layout::compute(app)
            .sidebar
            .rows
            .into_iter()
            .find(|row| row.row == target)
            .unwrap_or_else(|| panic!("{target:?} is visible"))
            .area
    }

    /// Put more attributes on the existing fake service's item than the form
    /// has room to show, then open that item through the real worker.
    fn form_with_many_attributes() -> (FakeKeyring, Worker, super::App, Vec<(String, String)>) {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut worker =
            Worker::open(keyring.connect(), CALL_TIMEOUT).expect("open the fake keyring");
        let attributes: Vec<_> = (0..67)
            .map(|at| (format!("attribute-{at:02}"), format!("value {at}")))
            .collect();
        crate::pages::keyrings::secrets::set_item_attributes(
            &mut keyring.connect(),
            SERVICE_MAIL,
            &attributes,
        )
        .expect("store the attributes");
        let updates = worker.run(Command::Read {
            user_action: false,
            selected: Some(SERVICE_LOGIN.to_owned()),
        });
        let mut app = app();
        app.selected_keyring = Some(SERVICE_LOGIN.to_owned());
        for update in updates {
            app.apply(update);
        }
        app.select_row(Row::Item(0));
        assert_eq!(
            app.item().expect("the selected item").attributes,
            attributes
        );
        assert_eq!(app.form.attributes.len(), attributes.len());
        assert!(app.commands.is_empty());
        (keyring, worker, app, attributes)
    }

    fn save_form_through_service(app: &mut super::App, worker: &mut Worker) {
        let commands = std::mem::take(&mut app.commands);
        assert_eq!(commands.len(), 1, "the form requested one save");
        let command = commands.into_iter().next().expect("the save");
        assert!(matches!(command, Command::Save(SaveRequest { .. })));
        let updates = worker.run(command);
        assert!(updates
            .iter()
            .any(|update| matches!(update, Update::Saved { result: Ok(()), .. })));
        for update in updates {
            app.apply(update);
        }
    }

    fn stored_mail(worker: &mut Worker) -> Item {
        worker
            .run(Command::Read {
                user_action: false,
                selected: Some(SERVICE_LOGIN.to_owned()),
            })
            .into_iter()
            .find_map(|update| match update {
                Update::Contents(contents, _) => contents
                    .keyrings
                    .into_iter()
                    .flat_map(|keyring| keyring.items)
                    .find(|item| item.path == SERVICE_MAIL),
                _ => None,
            })
            .expect("read the stored item")
    }

    /// Verifies sidebar scrollbar track clicks jump the thumb and held drags follow the pointer
    /// even outside the window until release.
    #[test]
    fn the_columns_scrollbar_can_be_taken_hold_of() {
        let mut app = crate::pages::keyrings::fixture::many_items(400);
        let side = crate::pages::keyrings::layout::compute(&app).sidebar;
        assert!(side.bar.is_shown());
        let x = f64::from(side.bar.track.x + side.bar.track.width / 2);
        let bottom = f64::from(side.bar.track.bottom() - 1);
        app.pointer_moved(x, bottom);
        assert!(app.press());
        assert_eq!(app.list_scroll.offset(), side.extent.furthest());
        assert!(app.pointer_moved(x, -500.0));
        assert_eq!(
            app.list_scroll.offset(),
            0,
            "the thumb followed the pointer"
        );
        assert!(app.release());
        app.pointer_moved(x, bottom);
        assert_eq!(app.list_scroll.offset(), 0, "and was let go");
    }

    #[test]
    fn a_refresh_cannot_retarget_a_held_item_press() {
        let mut app = crate::pages::keyrings::fixture::many_items(3);
        let row = sidebar_row_area(&app, Row::Item(1));
        let (x, y) = rect_centre(row);
        app.pointer_moved(x, y);
        assert!(app.press());
        let mut contents = app.contents.clone();
        contents.keyrings[0].items.remove(0);
        app.apply(Update::Contents(Box::new(contents), false));
        assert_eq!(app.hovered, Some(Target::Row(Row::Item(1))));
        assert!(app.release());
        assert_eq!(app.selected_item.as_deref(), Some("/c/login/1"));
        app.press();
        app.release();
        assert_eq!(app.selected_item.as_deref(), Some("/c/login/1"));
        assert_eq!(app.contents.keyrings[0].items.len(), 3);
        app.pointer_left();
        assert_eq!(app.contents.keyrings[0].items.len(), 2);
        assert_eq!(app.selected_item.as_deref(), Some("/c/login/1"));
        app.pointer_moved(x, y);
        app.press();
        let mut newer = app.contents.clone();
        newer.keyrings[0].items[0].label = "latest".into();
        app.apply(Update::Contents(Box::new(newer.clone()), false));
        app.pointer_moved(0.0, 0.0);
        assert_ne!(app.contents, newer, "held row protects after departure");
        app.release();
        assert_eq!(app.contents, newer);
    }

    #[test]
    fn background_rows_keep_only_the_latest_and_latch_unavailable_slots() {
        use crate::pages::keyrings::{inspect, secrets::Failure};
        let mut app = filled_item(0);
        type_into(&mut app, Target::Label, " draft");
        let (x, y) = rect_centre(sidebar_row_area(&app, Row::Item(0)));
        app.pointer_moved(x, y);
        let shown = app.contents.clone();
        let mut missing = shown.clone();
        missing.keyrings[0].items.remove(0);
        app.apply(Update::Contents(Box::new(missing), false));
        assert_eq!(app.contents, shown);
        assert!(!app.enabled(Target::Row(Row::Item(0))));
        let answer = inspect::payload(&app, x, y).unwrap();
        assert!(answer
            .nodes
            .iter()
            .any(|node| node.label.contains("Unavailable") && !node.interactive));
        app.apply(Update::Contents(Box::new(shown.clone()), false));
        assert!(
            !app.enabled(Target::Row(Row::Item(0))),
            "reappearance is latched"
        );
        app.activate(Target::Row(Row::Item(1)));
        app.pointer_left();
        assert!(app.enabled(Target::Row(Row::Item(0))));
        app.select_item(Some(0));
        assert_eq!(app.form.label.text(), "Mail draft");
        app.pointer_moved(x, y);
        let mut locked = shown.clone();
        locked.keyrings[0].locked = true;
        locked.keyrings[0].items.clear();
        app.apply(Update::Contents(Box::new(locked), false));
        assert!(!app.enabled(Target::Row(Row::Item(0))));
        app.apply(Update::ReadFailed(Failure::Unreachable));
        app.pointer_left();
        assert!(
            !app.contents.keyrings[0].locked,
            "failed read discarded pending successful contents"
        );
        app.pointer_moved(x, y);
        app.apply(Update::Contents(Box::new(shown), false));
        app.apply(Update::NoService);
        app.pointer_left();
        assert!(app.rows().iter().all(|row| !app.enabled(Target::Row(*row))));
        assert_eq!(app.form.label.text(), "Mail draft");
    }

    #[test]
    fn a_column_press_and_scrollbar_drag_hold_background_and_action_results_outside() {
        use crate::pages::keyrings::layout;
        let mut app = crate::pages::keyrings::fixture::many_items(400);
        let side = layout::compute(&app).sidebar;
        let x = f64::from(side.bar.track.x + 1);
        let y = f64::from(side.bar.thumb.y + 1);
        app.pointer_moved(x, y);
        app.press();
        app.pointer_left();
        let mut changed = app.contents.clone();
        changed.keyrings[0].items[0].label = "latest".into();
        app.apply(Update::Contents(Box::new(changed.clone()), true));
        assert_ne!(app.contents, changed);
        app.pointer_moved(x, -500.0);
        assert!(app.column_held);
        app.release();
        assert_eq!(app.contents, changed);
        let row = layout::compute(&app).sidebar.rows[0].area;
        let (x, y) = rect_centre(row);
        app.pointer_moved(x, y);
        let mut direct = changed;
        direct.keyrings[0].label = "explicit".into();
        app.apply(Update::Contents(Box::new(direct.clone()), true));
        assert_eq!(
            app.contents, direct,
            "explicit result ignores resting hover"
        );
        let mut old = direct.clone();
        old.keyrings[0].label = "old context".into();
        app.apply(Update::Contents(Box::new(old), false));
        app.select_keyring(1);
        app.pointer_left();
        assert_eq!(
            app.contents.keyrings[0].label, "explicit",
            "selection drops old context"
        );
        assert!(matches!(
            app.commands.last(),
            Some(Command::Read {
                user_action: true,
                ..
            })
        ));
    }

    #[test]
    fn a_held_explicit_result_is_adopted_on_release_while_the_column_is_hovered() {
        let mut app = filled_item(0);
        let (x, y) = rect_centre(sidebar_row_area(&app, Row::Item(0)));
        app.pointer_moved(x, y);
        app.press();
        let mut direct = app.contents.clone();
        direct.keyrings[0].label = "explicit result".into();
        app.apply(Update::Contents(Box::new(direct.clone()), true));
        assert_ne!(app.contents, direct);
        app.release();
        assert_eq!(app.contents, direct);
        assert!(app.pointer.is_some(), "release kept the resting hover");
    }

    #[test]
    fn a_refresh_cannot_retarget_a_held_keyring_press() {
        let mut app = filled();
        let (x, y) = rect_centre(sidebar_row_area(&app, Row::Keyring(1)));
        app.pointer_moved(x, y);
        app.press();
        let mut contents = app.contents.clone();
        contents.keyrings[1].path = "/c/replacement".into();
        app.apply(Update::Contents(Box::new(contents), false));
        assert_eq!(app.hovered, Some(Target::Row(Row::Keyring(1))));
        app.release();
        assert_eq!(app.selected_keyring.as_deref(), Some(LOGIN));
    }

    #[test]
    fn the_column_opens_the_keyring_that_is_being_looked_at() {
        let mut app = filled();
        assert_eq!(
            app.rows(),
            [Row::Keyring(0), Row::Item(0), Row::Item(1), Row::Keyring(1)]
        );

        app.select_row(Row::Keyring(1));
        assert_eq!(app.rows(), [Row::Keyring(0), Row::Keyring(1)]);
        assert_eq!(app.selected_keyring.as_deref(), Some(BACKUPS));
        assert!(app.selected_is_locked());
    }

    #[test]
    fn choosing_an_item_fills_the_form_in_without_its_secret() {
        let mut app = filled();
        app.select_row(Row::Item(0));
        assert_eq!(app.form.label.text(), "Mail");
        assert_eq!(
            app.form
                .attributes
                .iter()
                .map(|(key, value)| (key.text(), value.text()))
                .collect::<Vec<_>>(),
            [("service", "mail.example.com"), ("username", "seeddesk"),]
        );
        assert!(app.form.secret.text().is_empty());
        assert!(!app.form.secret_known);
        assert!(!app.form.revealed);
        assert_eq!(app.described_secret(), SECRET_HIDDEN_HINT);
        assert!(app.commands.is_empty(), "choosing costs no keyring call");
    }

    #[test]
    fn the_secret_is_asked_for_once_and_then_shown_and_hidden() {
        let mut app = filled_item(0);
        app.activate(Target::Reveal);
        assert_eq!(
            app.commands,
            [Command::Reveal {
                id: 1,
                item: MAIL.to_owned()
            }]
        );
        app.commands.clear();

        app.apply(Update::Secret {
            id: 1,
            item: MAIL.to_owned(),
            result: Ok("correct horse".into()),
        });
        assert!(app.form.secret_known);
        assert!(app.form.revealed);
        assert_eq!(app.form.secret.display(), "correct horse");
        assert_eq!(app.described_secret(), "13 characters, hidden");

        app.activate(Target::Reveal);
        assert!(!app.form.revealed);
        assert!(app.commands.is_empty(), "it was not asked for twice");
        assert_eq!(app.form.secret.display().chars().count(), 13);
        assert!(app
            .form
            .secret
            .display()
            .chars()
            .all(|mark| mark == '\u{2022}'));
    }

    #[test]
    fn a_secret_for_another_item_is_not_put_in_the_box() {
        let mut app = filled_item(0);
        app.activate(Target::Reveal);
        app.select_row(Row::Item(1));
        app.apply(Update::Secret {
            id: 1,
            item: MAIL.to_owned(),
            result: Ok("correct horse".into()),
        });
        assert!(!app.form.secret_known);
        assert!(app.form.secret.text().is_empty());
    }

    #[test]
    fn saving_writes_the_secret_only_when_it_was_read_and_edited() {
        let mut app = filled_item(0);
        type_into(&mut app, Target::Label, " account");
        app.save();
        assert_eq!(
            app.commands,
            [Command::Save(SaveRequest {
                id: 0,
                item: MAIL.to_owned(),
                label: Some(LabelEdit {
                    before: "Mail".to_owned(),
                    after: "Mail account".to_owned(),
                }),
                attributes: Vec::new(),
                secret: None,
            })]
        );
        app.commands.clear();

        app.reveal();
        app.commands.clear();
        app.apply(Update::Secret {
            id: 1,
            item: MAIL.to_owned(),
            result: Ok("correct horse".into()),
        });
        type_into(&mut app, Target::Secret, "!");
        app.save();
        let Some(Command::Save(SaveRequest { secret, .. })) = app.commands.first() else {
            panic!("a save was asked for");
        };
        assert_eq!(secret.as_deref(), Some("correct horse!"));
    }

    #[test]
    fn copying_or_cutting_a_secret_through_the_windows_input_says_why_nothing_happened() {
        use seeddesk_app_widgets::field_input::{Clipboard, Host as _, Input, PasteFailure};
        use smithay_client_toolkit::seat::keyboard::Keysym;
        let mut app = filled_item(0);
        reveal_secret(&mut app, MAIL, "correct horse");
        app.focus = Focus::Secret;
        let mut input = Input::new(Clipboard::default());
        input.focus(&mut app, true);
        for key in [Keysym::c, Keysym::x] {
            app.message = Default::default();
            input.key(&mut app, Keysym::a.raw(), None, CTRL);
            assert!(input.key(&mut app, key.raw(), None, CTRL));
            assert_eq!(
                app.message.text(),
                "A password cannot be copied out of its box."
            );
            assert!(app.message.is_trouble());
            assert_eq!(app.form.secret.text(), "correct horse");
        }
        for failure in [
            PasteFailure::Unsuitable,
            PasteFailure::Unreadable,
            PasteFailure::TooLong,
        ] {
            app.message = Default::default();
            app.text_field_paste_failed(failure);
            assert!(app.message.is_trouble(), "{failure:?}");
        }
    }

    #[test]
    fn revealing_a_secret_does_not_rewrite_it_when_saving_other_fields() {
        let (_keyring, mut worker, mut app, attributes) = form_with_many_attributes();
        let updates = worker.run(Command::Save(SaveRequest {
            id: 0,
            item: SERVICE_MAIL.to_owned(),
            label: None,
            attributes: Vec::new(),
            secret: Some("pw\n".into()),
        }));
        assert!(updates
            .iter()
            .any(|update| matches!(update, Update::Saved { result: Ok(()), .. })));
        for update in updates {
            app.apply(update);
        }

        for change_label in [true, false] {
            app.reveal();
            for command in std::mem::take(&mut app.commands) {
                for update in worker.run(command) {
                    app.apply(update);
                }
            }
            assert!(
                !app.form.secret_known,
                "unrepresentable secrets stay uneditable"
            );
            assert!(app.form.secret.text().is_empty());
            assert!(app.status_line().text.contains("cannot preserve"));
            assert!(!app.status_line().text.contains("refresh-token=synthetic"));
            type_into(&mut app, Target::Secret, "!");
            assert!(!app.form.secret_edited);
            if change_label {
                type_into(&mut app, Target::Label, " account");
            }
            app.save();
            assert!(matches!(
                app.commands.as_slice(),
                [Command::Save(SaveRequest { secret: None, .. })]
            ));
            save_form_through_service(&mut app, &mut worker);
            assert_eq!(
                worker.run(Command::Reveal {
                    id: 1,
                    item: SERVICE_MAIL.to_owned()
                }),
                [Update::Secret {
                    id: 1,
                    item: SERVICE_MAIL.to_owned(),
                    result: Ok("pw\n".into()),
                }],
                "saving after Show kept the stored secret byte-for-byte"
            );
            assert_eq!(app.item().expect("Mail").label, "Mail account");
            assert_eq!(app.item().expect("Mail").attributes, attributes);
        }
    }

    #[test]
    fn a_secret_the_field_would_change_is_refused_before_partial_editing() {
        for separator in ['\n', '\r', '\t', '\0', '\u{0085}'] {
            let mut app = filled();
            app.select_item(Some(0));
            app.commands.clear();
            app.reveal();
            let id = app.pending_reveal.as_ref().unwrap().0;
            app.apply(Update::Secret {
                id,
                item: MAIL.to_owned(),
                result: Ok(format!("password{separator}refresh-token=synthetic").into()),
            });
            assert!(!app.form.secret_known);
            assert!(!app.form.revealed);
            assert!(app.form.secret.is_sensitive());
            assert!(app.form.secret.text().is_empty());
            assert!(app.status_line().text.contains("cannot preserve"));
            type_into(&mut app, Target::Secret, "!");
            assert!(!app.form.secret_edited);
            type_into(&mut app, Target::Label, " changed");
            app.commands.clear();
            app.save();
            assert!(matches!(
                app.commands.as_slice(),
                [Command::Save(SaveRequest { secret: None, .. })]
            ));
        }
    }

    #[test]
    fn secret_edit_tracking_is_reset_with_the_secret_and_the_form() {
        let mut app = filled_item(0);
        app.reveal();
        app.commands.clear();
        app.apply(Update::Secret {
            id: 1,
            item: MAIL.to_owned(),
            result: Ok("pw".into()),
        });
        type_into(&mut app, Target::Secret, "!");
        assert!(app.form.secret_edited);
        app.select_row(Row::Item(0));
        app.reveal();
        app.commands.clear();
        app.apply(Update::Secret {
            id: 2,
            item: MAIL.to_owned(),
            result: Ok("fresh".into()),
        });
        assert!(
            app.form.secret_edited,
            "same-item selection and stale reveal preserve the edit"
        );
        assert_eq!(app.form.secret.text(), "pw!");
        type_into(&mut app, Target::Secret, "!");
        app.select_item(None);
        assert!(!app.form.secret_edited);
    }

    fn minimum_attribute_form() -> (FakeKeyring, Worker, super::App, Vec<(String, String)>) {
        let (keyring, worker, mut app, attributes) = form_with_many_attributes();
        app.resized(
            i32::try_from(crate::pages::keyrings::theme::MINIMUM_WIDTH).unwrap(),
            i32::try_from(crate::pages::keyrings::theme::MINIMUM_HEIGHT).unwrap(),
        );
        (keyring, worker, app, attributes)
    }

    #[test]
    fn attribute_viewport_keeps_secret_and_save_reachable_at_minimum_size() {
        use crate::pages::keyrings::{layout, theme};
        let (_keyring, _worker, mut app, _attributes) = minimum_attribute_form();
        let placed = layout::compute(&app);
        for (target, area) in [
            (Target::Secret, placed.detail.secret.area),
            (Target::Reveal, placed.detail.reveal),
            (Target::Save, placed.detail.save),
        ] {
            assert!(!area.is_empty(), "{target:?} has room");
            assert_eq!(area.intersect(placed.window), area);
            assert!(area.intersect(placed.detail.attributes_area).is_empty());
            let (x, y) = rect_centre(area);
            assert_eq!(placed.target(x, y), Some(target));
        }
        let (x, y) = rect_centre(placed.detail.secret.area);
        app.pointer_moved(x, y);
        assert!(app.press());
        assert!(app.release());
        assert_eq!(app.focus, Focus::Secret);
        assert_eq!(
            app.commands,
            [Command::Reveal {
                id: 1,
                item: SERVICE_MAIL.to_owned()
            }]
        );
        app.commands.clear();

        app.focus = Focus::Label;
        let mut saw_secret = false;
        let mut saw_last = false;
        for _ in 0..app.focus_order().len() {
            assert!(app.key(Key::Tab, PLAIN, None));
            let placed = layout::compute(&app);
            match app.focus {
                Focus::AttributeKey(at) | Focus::AttributeValue(at) => {
                    let row = placed
                        .detail
                        .attributes
                        .iter()
                        .find(|row| row.at == at)
                        .expect("focused row is visible");
                    assert_eq!(
                        row.key.area.intersect(placed.detail.attributes_area),
                        row.key.area
                    );
                    assert_eq!(row.key.area.height, theme::field_height());
                    saw_last |= at == 66;
                }
                Focus::Secret => saw_secret = true,
                Focus::Save => break,
                _ => {}
            }
        }
        assert!(saw_last && saw_secret);
        assert_eq!(app.focus, Focus::Save);
        assert!(app.key(Key::Enter, PLAIN, None));
        assert!(
            matches!(app.commands.as_slice(), [Command::Save(SaveRequest { attributes: saved, .. })] if saved.is_empty())
        );
        app.commands.clear();
        let (x, y) = rect_centre(layout::compute(&app).detail.save);
        app.pointer_moved(x, y);
        assert!(app.press());
        assert!(app.release());
        assert!(
            matches!(app.commands.as_slice(), [Command::Save(SaveRequest { attributes: saved, .. })] if saved.is_empty())
        );
    }

    #[test]
    fn attribute_viewport_scrolls_and_reports_only_the_visible_parts() {
        use crate::pages::keyrings::{inspect, layout, theme};
        use seeddesk_app_widgets::scroll_view::Wheel;
        let (_keyring, _worker, mut app, _) = minimum_attribute_form();
        let before = layout::compute(&app);
        let (x, y) = rect_centre(before.detail.attributes_area);
        app.pointer_moved(x, y);
        assert!(app.scroll(Wheel::pixels(f64::from(theme::field_height() / 2))));
        let partial = layout::compute(&app);
        let row = partial
            .detail
            .attributes
            .iter()
            .find(|row| row.at == 0)
            .expect("part of first row");
        let shown = row.key.area.intersect(partial.detail.attributes_area);
        assert!(shown.height > 0 && shown.height < row.key.area.height);
        let (x, y) = rect_centre(shown);
        let answer = inspect::payload(&app, x, y).expect("visible part is inspected");
        let node = answer.nodes.last().unwrap();
        assert_eq!(
            node.region,
            seeddesk_app_drawing::widget::WidgetRegion::logical(shown)
        );
        assert_eq!(partial.target(x, y), Some(Target::AttributeKey(0)));
        assert_ne!(
            partial.target(x, f64::from(partial.detail.attributes_area.y - 1)),
            Some(Target::AttributeKey(0))
        );
        let inventory = inspect::inventory(&app, 256);
        seeddesk_app_ui::assert_inventory_sources!(inventory, |x, y| inspect::payload(&app, x, y));

        assert!(app.scroll(Wheel::notches(i32::MAX)));
        let last = layout::compute(&app);
        assert_eq!(
            app.form.scroll.offset(),
            last.detail.attributes_extent.furthest()
        );
        assert_eq!(app.list_scroll.offset(), 0);
        assert_eq!(last.detail.secret.area, before.detail.secret.area);
        assert_eq!(last.detail.save, before.detail.save);
        let row = last
            .detail
            .attributes
            .iter()
            .find(|row| row.at == 66)
            .expect("last editable row");
        for (target, area) in [
            (Target::AttributeKey(row.at), row.key.area),
            (Target::AttributeValue(row.at), row.value.area),
            (Target::RemoveAttribute(row.at), row.remove),
        ] {
            assert_eq!(area.intersect(last.detail.attributes_area), area);
            let (x, y) = rect_centre(area);
            assert_eq!(last.target(x, y), Some(target));
        }
        let inventory = inspect::inventory(&app, 256);
        seeddesk_app_ui::assert_inventory_sources!(inventory, |x, y| inspect::payload(&app, x, y));
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label == "Attribute name: attribute-66"));
        assert!(!inventory
            .nodes
            .iter()
            .any(|node| node.label == "Attribute name: attribute-00"));
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.role == "password-field"));
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label == inspect::SAVE_DESCRIPTION));
        assert!(inventory.nodes.iter().any(|node| node.role == "scrollbar"));
    }

    #[test]
    fn attribute_viewport_thumb_moves_rows_without_painting_over_the_footer() {
        use crate::pages::keyrings::layout;
        let (_keyring, _worker, mut app, _) = minimum_attribute_form();
        let before = layout::compute(&app);
        let pixels = paint_frame(&app, 1).bytes;
        let (x, y) = rect_centre(before.detail.attributes_bar.thumb);
        app.pointer_moved(x, y);
        assert!(app.press());
        assert!(app.pointer_moved(x, 10_000.0));
        assert!(app.release());
        let after = layout::compute(&app);
        assert_eq!(
            app.form.scroll.offset(),
            after.detail.attributes_extent.furthest()
        );
        let scrolled = paint_frame(&app, 1).bytes;
        assert_ne!(pixels, scrolled, "different rows are painted");
        for y in before.detail.created.label.y..before.detail.card.bottom() {
            let start = usize::try_from(y * app.width * 4).unwrap();
            let end = start + usize::try_from(app.width * 4).unwrap();
            assert_eq!(
                pixels[start..end],
                scrolled[start..end],
                "footer stays fixed"
            );
        }
    }

    #[test]
    fn a_label_only_save_keeps_attributes_beyond_the_visible_rows() {
        let (_keyring, mut worker, mut app, attributes) = form_with_many_attributes();
        type_into(&mut app, Target::Label, " account");
        for update in worker.run(Command::Read {
            user_action: false,
            selected: Some(SERVICE_LOGIN.to_owned()),
        }) {
            app.apply(update);
        }
        assert_eq!(
            app.form.label.text(),
            "Mail account",
            "refresh kept the edit"
        );
        assert!(app.key(Key::Enter, PLAIN, None));
        save_form_through_service(&mut app, &mut worker);
        let stored = stored_mail(&mut worker);
        assert_eq!(stored.label, "Mail account");
        assert_eq!(stored.attributes, attributes);

        // Selecting a smaller item must discard the previous form's extras.
        app.select_row(Row::Item(1));
        app.save();
        save_form_through_service(&mut app, &mut worker);
        assert_eq!(app.item().expect("Router").attributes.len(), 1);
        assert_eq!(stored_mail(&mut worker).attributes, attributes);
    }

    #[test]
    fn deleting_a_visible_attribute_keeps_every_other_pair() {
        let (_keyring, mut worker, mut app, mut attributes) = form_with_many_attributes();
        app.remove_attribute(0);
        attributes.remove(0);
        app.save();
        save_form_through_service(&mut app, &mut worker);
        assert_eq!(stored_mail(&mut worker).attributes, attributes);
    }

    #[test]
    fn renaming_a_visible_attribute_keeps_every_other_pair() {
        let (_keyring, mut worker, mut app, mut attributes) = form_with_many_attributes();
        app.form.attributes[0].0.set(String::new());
        type_into(&mut app, Target::AttributeKey(0), "renamed");
        attributes[0].0 = "renamed".to_owned();
        assert!(app.key(Key::Enter, PLAIN, None));
        save_form_through_service(&mut app, &mut worker);
        // The keyring keeps attributes as a dictionary, whose order is its own.
        let mut stored = stored_mail(&mut worker).attributes;
        stored.sort();
        attributes.sort();
        assert_eq!(stored, attributes);
    }

    #[test]
    fn former_tail_attributes_are_editable_removable_and_can_be_extended() {
        let (_keyring, mut worker, mut app, mut attributes) = form_with_many_attributes();
        app.focus = Focus::AttributeValue(66);
        app.show_focused_attribute();
        assert!(crate::pages::keyrings::layout::compute(&app)
            .detail
            .attributes
            .iter()
            .any(|row| row.at == 66));
        type_into(&mut app, Target::AttributeValue(66), "!");
        attributes[66].1.push('!');
        app.remove_attribute(65);
        attributes.remove(65);
        assert!(app.enabled(Target::AddAttribute));
        app.add_attribute();
        let at = app.form.attributes.len() - 1;
        type_into(&mut app, Target::AttributeKey(at), "added-above-64");
        type_into(&mut app, Target::AttributeValue(at), "preserved");
        attributes.push(("added-above-64".into(), "preserved".into()));
        app.save();
        let pending = app.pending_save.last().unwrap().clone();
        app.commands.clear();
        app.apply(Update::Saved {
            id: pending.id,
            item: pending.item.path.clone(),
            result: Err(SaveFailure::Failed(
                crate::pages::keyrings::secrets::Failure::Refused,
            )),
        });
        assert_eq!(app.form.attributes.len(), attributes.len());
        assert_eq!(app.form.attributes[65].1.text(), "value 66!");
        app.save();
        save_form_through_service(&mut app, &mut worker);
        assert_eq!(stored_mail(&mut worker).attributes, attributes);
    }

    #[test]
    fn a_new_or_renamed_attribute_cannot_overwrite_a_tail_key() {
        for new_row in [false, true] {
            let (_keyring, mut worker, mut app, attributes) = form_with_many_attributes();
            let at = if new_row {
                app.remove_attribute(0);
                app.add_attribute();
                app.form.attributes.len() - 1
            } else {
                app.form.attributes[0].0.set(String::new());
                0
            };
            type_into(&mut app, Target::AttributeKey(at), &attributes[64].0);
            type_into(&mut app, Target::AttributeValue(at), "overwrite");
            assert!(app.key(Key::Enter, PLAIN, None));
            assert!(app.commands.is_empty(), "a collision must send no changes");
            assert!(app.form.edited, "the refused edit stays in the form");
            assert!(app.message.is_trouble());
            assert!(app.message.text().contains("already stored"));
            assert!(app.message.text().contains("Choose a different name"));
            let stored = stored_mail(&mut worker);
            assert_eq!(stored.label, "Mail");
            assert_eq!(stored.attributes, attributes);
        }
    }

    #[test]
    fn an_attribute_with_no_name_is_refused_rather_than_dropped() {
        let mut app = filled_item(0);
        app.add_attribute();
        assert_eq!(app.form.attributes.len(), 3);
        assert_eq!(app.focus, Focus::AttributeKey(2));

        app.save();
        assert!(app.commands.is_empty());
        assert!(app.message.is_trouble());
        assert!(app.message.text().contains("no name"), "{:?}", app.message);

        app.remove_attribute(2);
        assert_eq!(app.form.attributes.len(), 2);
        app.save();
        assert_eq!(app.commands.len(), 1);

        app.commands.clear();
        app.add_attribute();
        type_into(&mut app, Target::AttributeKey(2), "note");
        type_into(&mut app, Target::AttributeValue(2), "personal");
        app.save();
        let Some(Command::Save(SaveRequest { attributes, .. })) = app.commands.first() else {
            panic!("a save was asked for");
        };
        assert_eq!(
            *attributes,
            [AttributeEdit {
                change: AttributeChange::Add {
                    key: "note".to_owned(),
                    value: "personal".to_owned(),
                },
                before: None,
            }],
            "only the new row is sent"
        );
    }

    /// A list read again refills an untouched form and leaves a touched one
    /// alone, so a keyring changed by another program never eats what somebody
    /// is in the middle of typing.
    #[test]
    fn a_refresh_never_eats_what_is_being_typed() {
        let mut app = filled_item(0);

        let mut changed = contents();
        changed.keyrings[0].items[0].label = "Electronic mail".to_owned();
        app.apply(Update::Contents(Box::new(changed.clone()), false));
        assert_eq!(app.form.label.text(), "Electronic mail");

        type_into(&mut app, Target::Label, "!");
        assert!(app.form.edited);
        let mut again = changed;
        again.keyrings[0].items[0].label = "Something else".to_owned();
        app.apply(Update::Contents(Box::new(again), false));
        assert_eq!(app.form.label.text(), "Electronic mail!");
    }

    #[test]
    fn an_opening_window_picks_the_first_keyring_and_asks_for_its_items() {
        let mut app = app();
        app.read_from(false);
        assert_eq!(
            app.commands,
            [Command::Read {
                user_action: false,
                selected: None
            }]
        );
        app.commands.clear();

        // The answer to that read names no keyring, so it carries no items.
        let mut unread = contents();
        for keyring in &mut unread.keyrings {
            keyring.items.clear();
            keyring.items_read = false;
        }
        app.apply(Update::Contents(Box::new(unread), false));
        assert_eq!(app.selected_keyring.as_deref(), Some(LOGIN));
        assert_eq!(
            app.commands,
            [Command::Read {
                user_action: false,
                selected: Some(LOGIN.to_owned())
            }],
            "the window did not ask for what is in the keyring it picked"
        );

        app.commands.clear();
        app.apply(Update::Contents(Box::new(contents()), false));
        assert!(app.commands.is_empty(), "{:?}", app.commands);
        assert_eq!(app.rows().len(), 4);
    }

    #[test]
    fn a_locked_first_keyring_is_picked_without_asking_for_anything() {
        let mut app = app();
        let mut shut = contents();
        shut.keyrings.remove(0);
        app.apply(Update::Contents(Box::new(shut), false));
        assert_eq!(app.selected_keyring.as_deref(), Some(BACKUPS));
        assert!(app.commands.is_empty(), "{:?}", app.commands);
    }

    #[test]
    fn an_item_that_has_gone_empties_the_form() {
        let mut app = filled_item(0);
        let mut without = contents();
        without.keyrings[0].items.remove(0);
        app.apply(Update::Contents(Box::new(without), false));
        assert_eq!(app.selected_item, None);
        assert!(app.form.label.text().is_empty());
        assert!(app.form.attributes.is_empty());
        assert_eq!(app.detail_note(), Some(NOTHING_PICKED_LINE));
    }

    /// A locked keyring says so where the form would be, and says that logging
    /// in is what opens it: nothing on this page asks for its password.
    #[test]
    fn a_locked_keyring_says_so_and_offers_the_right_actions() {
        let mut app = filled();
        app.select_row(Row::Keyring(1));
        assert_eq!(app.detail_note(), Some(LOCKED_KEYRING_LINE));
        assert!(LOCKED_KEYRING_LINE.contains("It opens when you log in"));
        assert!(!app.action_enabled(Action::Lock));
        assert!(!app.action_enabled(Action::NewItem));
        assert!(!app.action_enabled(Action::DeleteItem));
        assert!(app.action_enabled(Action::DeleteKeyring));
        assert!(app.action_enabled(Action::MakeDefault));

        app.select_row(Row::Keyring(0));
        assert!(app.action_enabled(Action::Lock));
        assert!(app.action_enabled(Action::NewItem));
    }

    #[test]
    fn the_default_keyring_is_not_offered_as_one_to_make_the_default() {
        let mut app = filled();
        app.select_row(Row::Keyring(0));
        assert!(app.contents.is_default(LOGIN));
        assert!(!app.action_enabled(Action::MakeDefault));
        app.select_row(Row::Keyring(1));
        assert!(app.action_enabled(Action::MakeDefault));
    }

    #[test]
    fn an_unavailable_keyring_keeps_the_last_read_visible_as_unreadable() {
        let mut app = filled_item(0);
        app.apply(Update::NoService);
        assert!(app.no_service);
        assert!(app.status_line().text.contains(NO_SERVICE_LINE));
        assert!(!app.rows().is_empty());
        assert_eq!(app.form.label.text(), "Mail");
    }

    /// Verifies status line styling (info vs refusal), Escape restoring the resting hint, and
    /// NoService taking precedence over any message.
    #[test]
    fn the_bottom_line_says_the_last_thing_until_escape_takes_it_away() {
        let mut app = filled();
        assert_eq!(app.status_line(), Words::quiet(super::RESTING_LINE));
        assert!(!app.key(Key::Escape, PLAIN, None), "nothing to take away");

        app.apply(Update::Done("The item was saved.".into()));
        assert_eq!(app.status_line(), Words::plain("The item was saved."));
        assert!(app.key(Key::Escape, PLAIN, None));
        assert_eq!(app.status_line(), Words::quiet(super::RESTING_LINE));

        app.apply(Update::Failed("The keyring refused.".into()));
        assert_eq!(app.status_line(), Words::trouble("The keyring refused."));
        app.apply(Update::NoService);
        assert!(app.status_line().text.contains(NO_SERVICE_LINE));
        assert!(app.key(Key::Escape, PLAIN, None));
        assert!(app.message.is_empty());
        assert!(app.status_line().text.contains(NO_SERVICE_LINE));
    }

    /// No action asks for a keyring password: the only small window any of
    /// them opens makes sure before deleting, and it has no box to type into.
    /// Locking is sent at once.
    #[test]
    fn no_action_asks_for_a_keyring_password() {
        let mut app = filled_item(0);
        for action in Action::ALL {
            app.act(action);
            if app.dialog.is_some() {
                assert!(action.destroys(), "{action:?} asked something");
                assert_eq!(
                    app.focus_order(),
                    [Focus::DialogConfirm, Focus::DialogCancel]
                );
                app.close_dialog();
            }
        }

        app.select_row(Row::Keyring(0));
        app.commands.clear();
        app.act(Action::Lock);
        assert_eq!(
            app.commands,
            [Command::Lock {
                collection: LOGIN.to_owned()
            }]
        );
    }

    #[test]
    fn deleting_is_asked_about_first_and_cancelling_sends_nothing() {
        let mut app = filled_item(0);
        app.act(Action::DeleteItem);
        assert!(matches!(
            app.dialog.as_ref().map(|dialog| &dialog.kind),
            Some(Kind::DeleteItem { .. })
        ));
        app.close_dialog();
        assert!(app.commands.is_empty());

        app.act(Action::DeleteItem);
        app.confirm_dialog();
        assert_eq!(
            app.commands,
            [Command::DeleteItem {
                item: MAIL.to_owned()
            }]
        );

        app.commands.clear();
        app.act(Action::DeleteKeyring);
        app.confirm_dialog();
        assert_eq!(
            app.commands,
            [Command::DeleteKeyring {
                collection: LOGIN.to_owned()
            }]
        );
    }

    /// Nothing behind an open dialog can be pressed, and Tab stays inside it.
    #[test]
    fn nothing_behind_a_dialog_can_be_pressed() {
        let mut app = filled_item(0);
        app.open_dialog(Kind::DeleteItem {
            item: MAIL.to_owned(),
            label: "Mail".to_owned(),
        });
        assert!(!app.enabled(Target::Save));
        assert!(!app.enabled(Target::Row(Row::Keyring(0))));
        assert!(!app.enabled(Target::Action(Action::NewItem)));
        assert!(app.enabled(Target::DialogConfirm));
        assert!(app.enabled(Target::DialogCancel));
        assert_eq!(
            app.focus_order(),
            [Focus::DialogConfirm, Focus::DialogCancel]
        );
        assert!(app.key(Key::Escape, PLAIN, None));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn the_arrows_walk_the_column_and_stop_at_both_ends() {
        let mut app = filled();
        app.focus = Focus::List;
        app.select_row(Row::Keyring(0));
        assert!(app.key(Key::Down, PLAIN, None));
        assert_eq!(app.selected_row(), Some(Row::Item(0)));
        app.key(Key::Down, PLAIN, None);
        assert_eq!(app.selected_row(), Some(Row::Item(1)));
        app.key(Key::Down, PLAIN, None);
        assert_eq!(app.selected_row(), Some(Row::Keyring(1)));
        app.key(Key::Down, PLAIN, None);
        assert_eq!(app.selected_row(), Some(Row::Keyring(1)), "it stops");
        app.key(Key::Home, PLAIN, None);
        assert_eq!(app.selected_row(), Some(Row::Keyring(0)));
        app.key(Key::Up, PLAIN, None);
        assert_eq!(app.selected_row(), Some(Row::Keyring(0)), "and at the top");
    }

    /// Tab walks the window and comes back round, and the form only joins it
    /// once there is an item to fill it in with.
    #[test]
    fn tab_walks_the_window_and_comes_back_round() {
        let mut app = filled();
        app.select_row(Row::Keyring(0));
        let without = app.focus_order();
        assert_eq!(without[0], Focus::List);
        assert!(!without.contains(&Focus::Save));

        app.select_row(Row::Item(0));
        let order = app.focus_order();
        assert!(order.contains(&Focus::Label));
        assert!(order.contains(&Focus::AttributeKey(0)));
        assert!(order.contains(&Focus::AttributeValue(1)));
        assert!(order.contains(&Focus::Secret));
        assert!(order.contains(&Focus::Save));

        app.focus = order[0];
        for expected in order.iter().skip(1).chain(order.first()) {
            app.key(Key::Tab, PLAIN, None);
            assert_eq!(&app.focus, expected);
        }
    }

    #[test]
    fn a_password_cannot_be_copied_out_of_its_box() {
        let mut app = filled_item(0);
        reveal_secret(&mut app, MAIL, "hunter2");
        app.focus = Focus::Secret;
        app.key(Key::Character, CTRL, Some("a"));
        app.key(Key::Character, CTRL, Some("c"));
        let field = app.field_mut(Target::Secret).unwrap();
        field.set_secret(false);
        assert!(field.copy_selection().is_none());
        assert!(field.inventory_value().is_none());
        let mut input = seeddesk_app_widgets::field_input::Input::new(
            seeddesk_app_widgets::field_input::Clipboard::default(),
        );
        input.focus(&mut app, true);
        assert!(input.key(&mut app, 0x63, None, CTRL));
        assert!(input.key(&mut app, 0x78, None, CTRL));
        assert_eq!(app.form.secret.text(), "hunter2");
    }

    #[test]
    fn the_secret_box_is_not_typed_into_before_it_is_read() {
        let mut app = filled_item(0);
        app.focus = Focus::Secret;
        assert!(!app.key(Key::Character, PLAIN, Some("x")));
        assert!(app.form.secret.text().is_empty());

        reveal_secret(&mut app, MAIL, "correct horse");
        assert!(app.key(Key::Character, PLAIN, Some("!")));
        assert_eq!(app.form.secret.text(), "correct horse!");
    }

    /// A box is a caret rather than a button under the pointer; a button is a
    /// button; and the empty secret box is a button, because pressing it is
    /// what fetches the secret.
    #[test]
    fn what_the_pointer_becomes_says_what_a_press_would_do() {
        let mut app = filled_item(0);
        app.hovered = Some(Target::Label);
        assert_eq!(app.hovered_button_state(), None);
        app.hovered = Some(Target::Save);
        assert_eq!(app.hovered_button_state(), Some(ButtonState::Hovered));
        app.hovered = Some(Target::Secret);
        assert_eq!(app.hovered_button_state(), Some(ButtonState::Hovered));
        reveal_secret(&mut app, MAIL, "x");
        app.hovered = Some(Target::Secret);
        assert_eq!(app.hovered_button_state(), None);
    }

    #[test]
    fn a_refresh_names_the_keyring_that_is_open() {
        let mut app = filled();
        app.select_row(Row::Keyring(1));
        app.commands.clear();
        app.read();
        assert_eq!(
            app.commands,
            [Command::Read {
                user_action: true,
                selected: Some(BACKUPS.to_owned())
            }]
        );
    }

    #[test]
    fn an_empty_window_still_says_what_it_is_for() {
        let app = app();
        let line = app.status_line();
        assert!(line.text.contains("Pick a keyring"));
        assert_eq!(line.tone, Tone::Quiet);
        assert_eq!(app.detail_note(), Some(NOTHING_PICKED_LINE));
        assert!(app.rows().is_empty());
        assert_eq!(app.contents, Contents::default());
        assert_eq!(ATTRIBUTES_HEADING, "Found by");
    }

    #[test]
    fn a_secret_is_only_ever_described_by_how_long_it_is() {
        assert_eq!(described_length(""), "empty");
        assert_eq!(described_length("a"), "1 character, hidden");
        assert_eq!(described_length("abc"), "3 characters, hidden");
        // Characters, not bytes: a person counts what they typed.
        assert_eq!(described_length("äöü"), "3 characters, hidden");
        crate::service_locale::in_language(seeddesk_locale::Language::German, || {
            assert_eq!(described_length(""), "leer");
        });
    }

    #[test]
    fn the_close_question_names_the_keyrings_in_the_language_shown() {
        use crate::page::{Page as _, Preclose};
        let mut app = crate::pages::keyrings::fixture::filled();
        app.select_item(Some(0));
        crate::pages::keyrings::fixture::type_into(&mut app, Target::Label, "typed");
        let page = super::KeyringsPage { app, keyring: None };
        assert_eq!(page.preclose(), Preclose::Unsaved("the keyring settings"));
        crate::service_locale::in_language(seeddesk_locale::Language::German, || {
            assert_eq!(
                page.preclose(),
                Preclose::Unsaved("den Schlüsselbundeinstellungen")
            );
        });
    }

    /// A time is said in this machine's own clock, and one the keyring never
    /// stated is said to be unstated rather than shown as 1970.
    #[test]
    fn a_time_the_keyring_never_stated_is_not_drawn_as_1970() {
        let app = app();
        assert_eq!(app.moment(0), super::NO_TIME);
        assert_eq!(app.moment(-5), super::NO_TIME);
        assert_eq!(app.moment(1_700_000_000).len(), "2023-11-14 22:13".len());
    }
    #[test]
    fn german_keyring_question_relabels_its_title_and_answer() {
        use seeddesk_locale::Language;
        let raw = "Delete {label} ä Keyring";
        let mut app = crate::service_locale::in_language(Language::English, filled);
        app.open_dialog(Kind::DeleteKeyring {
            collection: "/c/login".into(),
            label: raw.into(),
        });
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            let open = app.dialog.as_ref().unwrap();
            assert_eq!(open.title(), format!("{raw} löschen"));
            assert_eq!(open.confirm_label(), "Löschen");
            let layout = crate::pages::keyrings::layout::compute(&app);
            assert!(layout.dialog.is_some());
            assert!(app.commands.is_empty());
            paint_frame(&app, 1);
        });
    }
    #[test]
    fn german_dialog_keeps_unbounded_provider_labels() {
        use seeddesk_locale::Language;
        let raw = "Save {label} 🦀 ä\n".repeat(320);
        assert!(raw.len() > 4096);
        let cases = [
            (
                Kind::DeleteKeyring {
                    collection: "/c/login".into(),
                    label: raw.clone(),
                },
                "Delete keyring:",
                "Schlüsselbund löschen:",
            ),
            (
                Kind::DeleteItem {
                    item: "/c/login/1".into(),
                    label: raw.clone(),
                },
                "Delete item:",
                "Eintrag löschen:",
            ),
        ];
        for (kind, english_heading, german_heading) in cases {
            let mut app = crate::service_locale::in_language(Language::English, filled);
            app.open_dialog(kind);
            let open = app.dialog.as_ref().unwrap();
            assert_eq!(open.title(), format!("{english_heading} {raw}"));
            crate::service_locale::in_language(Language::German, || {
                app.appearance_changed();
                let open = app.dialog.as_ref().unwrap();
                assert_eq!(
                    open.title().as_bytes(),
                    format!("{german_heading} {raw}").as_bytes()
                );
                match &open.kind {
                    Kind::DeleteKeyring { label, .. } | Kind::DeleteItem { label, .. } => {
                        assert_eq!(label.as_bytes(), raw.as_bytes())
                    }
                }
                let placed = crate::pages::keyrings::layout::compute(&app)
                    .dialog
                    .unwrap();
                assert!(placed.card.width > 0 && placed.card.height > 0);
                assert!(app.commands.is_empty());
                paint_frame(&app, 1);
            });
            crate::service_locale::in_language(Language::English, || {
                app.appearance_changed();
                assert_eq!(
                    app.dialog.as_ref().unwrap().title(),
                    format!("{english_heading} {raw}")
                );
            });
        }
    }

    #[test]
    fn german_long_keyring_controls_keep_provider_values_and_command_ids() {
        use seeddesk_locale::Language;
        let raw = "  Name {label} ä 🦀\n".repeat(320);
        let shown = "  Name {label} ä 🦀".repeat(320);
        let mut app = crate::service_locale::in_language(Language::English, || {
            let mut app = filled();
            app.contents.keyrings[0].label = raw.clone();
            app.contents.keyrings[0].items[0].label = raw.clone();
            app.contents.keyrings[0].items[0].attributes = vec![(raw.clone(), raw.clone())];
            app.select_item(Some(0));
            app.commands.clear();
            app
        });
        let english = crate::service_locale::in_language(Language::English, || app.command_table());
        assert!(english
            .commands
            .iter()
            .any(|c| c.name == format!("Open: {raw}")));
        assert!(english
            .commands
            .iter()
            .any(|c| c.name == format!("Remove attribute: {shown}")));
        app.unavailable.insert(super::RowIdentity::Item {
            keyring: LOGIN.into(),
            item: MAIL.into(),
        });
        let before = app.form.version();
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            let german = app.command_table();
            assert_eq!(
                english
                    .commands
                    .iter()
                    .map(|c| c.action)
                    .collect::<Vec<_>>(),
                german.commands.iter().map(|c| c.action).collect::<Vec<_>>()
            );
            assert!(german
                .commands
                .iter()
                .any(|c| c.name == format!("Öffnen: {raw}")));
            assert!(german
                .commands
                .iter()
                .any(|c| c.name == format!("Attribut entfernen: {shown}")));
            assert_eq!(app.form.version(), before);
            // Single-line fields keep their existing projection; the backing
            // provider facts retain the original control characters too.
            assert_eq!(app.form.label.text().as_bytes(), shown.as_bytes());
            assert_eq!(app.form.attributes[0].0.text().as_bytes(), shown.as_bytes());
            assert_eq!(app.form.attributes[0].1.text().as_bytes(), shown.as_bytes());
            assert_eq!(
                app.form.raw_attributes[0].as_ref().unwrap().key.as_bytes(),
                raw.as_bytes()
            );
            assert_eq!(
                app.form.raw_attributes[0]
                    .as_ref()
                    .unwrap()
                    .value
                    .as_bytes(),
                raw.as_bytes()
            );
            assert_eq!(app.contents.keyrings[0].label.as_bytes(), raw.as_bytes());
            assert_eq!(
                app.contents.keyrings[0].items[0].label.as_bytes(),
                raw.as_bytes()
            );
            let placed = crate::pages::keyrings::layout::compute(&app);
            for (area, heading) in [
                (placed.detail.name.area, "Name:"),
                (placed.detail.attributes[0].key.area, "Attributname:"),
                (placed.detail.attributes[0].value.area, "Attributwert:"),
            ] {
                let inspected = crate::pages::keyrings::inspect::payload(
                    &app,
                    f64::from(area.centre_x()),
                    f64::from(area.centre_y()),
                )
                .unwrap();
                assert!(inspected
                    .nodes
                    .iter()
                    .any(|node| node.label.starts_with(heading)));
            }
            assert!(app.commands.is_empty());
            paint_frame(&app, 1);
        });
    }

    #[test]
    fn german_keyring_status_rebuilds_owned_context_around_unbounded_details() {
        use crate::service_locale::with_detail;
        use seeddesk_locale::Language;
        let raw = "  Save {reason} Gerät ä 🦀\n".repeat(700);
        let provider_label = "Item {label} 🦀\n".repeat(320);
        let mut app = crate::service_locale::in_language(Language::English, filled);
        app.select_item(Some(0));
        app.form.secret.set("credential ä 🦀 {value}");
        app.form.secret_known = true;
        app.form.secret_edited = true;
        app.form.error = Some(crate::service_locale::in_language(
            Language::English,
            || with_detail("The keyring operation failed.", raw.clone()),
        ));
        app.commands.clear();
        let before = app.form.version();
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            assert_eq!(app.status_line().text, format!(
                "Ungespeicherte Änderungen. Der Vorgang im Schlüsselbund ist fehlgeschlagen. Klicken Sie auf „Erneut versuchen“. {raw}"
            ));
            assert_eq!(app.form.secret.text(), "credential ä 🦀 {value}");
            assert_eq!(app.form.version(), before);
            assert!(app.commands.is_empty());
        });
        app.form.error = None;
        app.read_error = Some(crate::service_locale::in_language(
            Language::English,
            || with_detail("The keyring could not be read.", raw.clone()),
        ));
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            assert_eq!(app.status_line().text, format!(
                "Nicht lesbar: Der Schlüsselbund konnte nicht gelesen werden. Die zuletzt gelesenen Daten werden weiterhin angezeigt. {raw}"
            ));
        });
        app.read_error = None;
        crate::service_locale::in_language(Language::English, || {
            app.refuse(with_detail("The keyring operation failed.", raw.clone()));
        });
        app.form.edited = true;
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            assert_eq!(
                app.status_line().text,
                format!(
                "Ungespeicherte Änderungen. Der Vorgang im Schlüsselbund ist fehlgeschlagen. {raw}"
            )
            );
        });
        app.save();
        let Some(Command::Save(SaveRequest { id, item, .. })) = app.commands.pop() else {
            panic!("save item")
        };
        app.select_item(Some(1));
        app.apply(Update::Saved {
            id,
            item,
            result: Err(SaveFailure::Failed(
                crate::pages::keyrings::secrets::Failure::Refused,
            )),
        });
        app.failed_saves[0].0.recovery.item.as_mut().unwrap().label = provider_label.clone();
        app.failed_saves[0].1 = crate::service_locale::in_language(Language::English, || {
            with_detail("The keyring operation failed.", raw.clone())
        });
        app.commands.clear();
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            assert_eq!(app.status_line().text, format!(
                "Der Eintrag konnte nicht gespeichert werden: Der Vorgang im Schlüsselbund ist fehlgeschlagen. Klicken Sie auf „Erneut versuchen“. {provider_label} {raw}"
            ));
            assert_eq!(
                app.failed_saves[0].0.recovery.secret.text(),
                "credential ä 🦀 {value}"
            );
            assert_eq!(
                app.failed_saves[0]
                    .0
                    .recovery
                    .item
                    .as_ref()
                    .unwrap()
                    .label
                    .as_bytes(),
                provider_label.as_bytes()
            );
            assert!(app.commands.is_empty());
        });
        crate::service_locale::in_language(Language::English, || {
            app.appearance_changed();
            assert_eq!(app.status_line().text, format!(
                "Saving the item failed: The keyring operation failed. Press Retry. {provider_label} {raw}"
            ));
        });
    }

    /// One window per Settings process, each with its own worker on the same
    /// keyring, looking at its first item.
    fn window(keyring: &FakeKeyring) -> (Worker, super::App) {
        let mut worker = Worker::open(keyring.connect(), CALL_TIMEOUT).expect("open the keyring");
        let mut app = app();
        app.selected_keyring = Some(SERVICE_LOGIN.to_owned());
        for update in worker.run(Command::Read {
            user_action: false,
            selected: Some(SERVICE_LOGIN.to_owned()),
        }) {
            app.apply(update);
        }
        app.select_row(Row::Item(0));
        app.commands.clear();
        (worker, app)
    }

    /// Two windows editing different
    /// attributes of one item both keep their change, whichever saves last.
    #[test]
    fn two_windows_saving_different_attributes_keep_both_changes() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let (mut first, mut a) = window(&keyring);
        let (mut second, mut b) = window(&keyring);
        type_into(&mut b, Target::AttributeValue(0), " (b)");
        type_into(&mut a, Target::AttributeValue(1), "-a");
        a.save();
        save_form_through_service(&mut a, &mut first);
        for update in second.run(Command::Read {
            user_action: false,
            selected: Some(SERVICE_LOGIN.to_owned()),
        }) {
            b.apply(update);
        }
        assert_eq!(b.form.attributes[1].1.text(), "seeddesk");
        b.remove_attribute(1);
        b.add_attribute();
        type_into(&mut b, Target::AttributeKey(1), "port");
        type_into(&mut b, Target::AttributeValue(1), "993");
        b.save();
        let Some(Command::Save(SaveRequest { attributes, .. })) = b.commands.last() else {
            panic!("B saves");
        };
        assert!(
            attributes
                .iter()
                .all(|edit| edit.change.key() != "username" || edit.before.is_some()),
            "B names the username only to take it off, as found"
        );
        save_form_through_service(&mut b, &mut second);
        assert_eq!(
            stored_mail(&mut first).attributes,
            [
                ("service".to_owned(), "mail.example.com (b)".to_owned()),
                ("port".to_owned(), "993".to_owned()),
            ],
            "B's deliberate removal wins for the name it named"
        );

        // In the other order nothing of A's is reverted either.
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let (mut first, mut a) = window(&keyring);
        let (mut second, mut b) = window(&keyring);
        type_into(&mut a, Target::AttributeValue(1), "-a");
        type_into(&mut b, Target::AttributeValue(0), " (b)");
        b.save();
        save_form_through_service(&mut b, &mut second);
        a.save();
        save_form_through_service(&mut a, &mut first);
        assert_eq!(
            stored_mail(&mut second).attributes,
            [
                ("service".to_owned(), "mail.example.com (b)".to_owned()),
                ("username".to_owned(), "seeddesk-a".to_owned()),
            ]
        );
    }

    #[test]
    fn a_save_names_only_the_rows_it_changed_with_what_it_found() {
        let mut app = filled_item(0);
        app.form.attributes[1].0.set("user");
        app.remove_attribute(0);
        let saved = save_and_pop(&mut app);
        assert_eq!(
            saved.attributes,
            [
                AttributeEdit {
                    change: AttributeChange::Remove {
                        key: "service".into()
                    },
                    before: Some("mail.example.com".into()),
                },
                AttributeEdit {
                    change: AttributeChange::Remove {
                        key: "username".into()
                    },
                    before: Some("seeddesk".into()),
                },
                AttributeEdit {
                    change: AttributeChange::Add {
                        key: "user".into(),
                        value: "seeddesk".into(),
                    },
                    before: None,
                },
            ]
        );
    }

    #[test]
    fn a_save_waiting_to_be_tried_again_can_be_kept_or_let_go_when_closing() {
        let waiting = || {
            let mut app = filled_item(0);
            type_into(&mut app, Target::Label, " edit");
            let saved = save_and_pop(&mut app);
            assert!(app.saving(), "with the worker");
            // What the worker does before it says so.
            app.retries.wait(saved.id);
            finish_save(
                &mut app,
                saved.id,
                saved.item,
                Err(SaveFailure::Waiting(Failure::NoService)),
            );
            (app, saved.id)
        };

        let (mut app, id) = waiting();
        assert!(!app.saving(), "nothing of it is on its way");
        assert!(app.has_unsaved());
        assert!(app.status_line().text.contains("Saving 'Mail' failed:"));
        app.discard_all();
        assert!(!app.has_unsaved() && !app.saving());
        assert!(!app.retries.claim(id), "the worker never writes it");

        // The worker took it first: closing waits for its answer.
        let (mut app, id) = waiting();
        assert!(app.retries.claim(id));
        app.discard_all();
        assert!(app.saving());
        finish_save(&mut app, id, MAIL, Ok(()));
        assert!(!app.has_unsaved() && !app.saving());

        // Saving instead sends it again, which replaces the waiting one.
        let (mut app, id) = waiting();
        app.save_all();
        assert!(app.saving());
        let Some(Command::Save(SaveRequest {
            id: newer, label, ..
        })) = app.commands.pop()
        else {
            panic!("saved again");
        };
        assert_ne!(newer, id);
        assert_eq!(label.map(|label| label.after).as_deref(), Some("Mail edit"));
        app.apply(Update::Superseded {
            id,
            item: MAIL.into(),
        });
        finish_save(&mut app, newer, MAIL, Ok(()));
        assert!(!app.has_unsaved() && !app.saving());

        // A waiting answer for a save already replaced is taken back at once.
        let (mut app, id) = waiting();
        type_into(&mut app, Target::Label, " more");
        app.save();
        let older = id;
        app.retries.wait(older);
        finish_save(
            &mut app,
            older,
            MAIL,
            Err(SaveFailure::Waiting(Failure::NoService)),
        );
        assert!(!app.retries.claim(older));
        assert!(app.pending_save.iter().all(|pending| pending.id != older));

        // One the keyring may already have taken still counts as saving.
        let mut app = filled_item(0);
        type_into(&mut app, Target::Label, " edit");
        let saved = save_and_pop(&mut app);
        finish_save(
            &mut app,
            saved.id,
            saved.item,
            Err(SaveFailure::Unsettled(Failure::Unreachable)),
        );
        assert!(app.saving());
        app.discard_all();
        assert!(app.saving(), "its answer is still owed");
    }

    fn three_attributes(attributes: &[(&str, &str)]) -> Contents {
        let mut contents = contents();
        contents.keyrings[0].items[0].attributes = attributes
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        contents
    }

    fn holding_remove_on_b() -> (super::App, (f64, f64)) {
        let mut app = app();
        app.selected_keyring = Some(LOGIN.to_owned());
        app.apply(Update::Contents(
            Box::new(three_attributes(&[("a", "1"), ("b", "2"), ("c", "3")])),
            false,
        ));
        app.select_item(Some(0));
        app.commands.clear();
        let row = crate::pages::keyrings::layout::compute(&app)
            .detail
            .attributes
            .into_iter()
            .find(|row| row.at == 1)
            .expect("b's row is visible");
        let (x, y) = rect_centre(row.remove);
        app.pointer_moved(x, y);
        assert_eq!(app.hovered, Some(Target::RemoveAttribute(1)));
        assert!(app.press());
        (app, (x, y))
    }

    fn keys(app: &super::App) -> Vec<String> {
        app.form
            .attributes
            .iter()
            .map(|(key, _)| key.text().to_owned())
            .collect()
    }

    #[test]
    fn a_refresh_cannot_change_which_attribute_a_held_remove_takes_off() {
        let (mut app, (x, y)) = holding_remove_on_b();
        app.apply(Update::Contents(
            Box::new(three_attributes(&[("b", "2"), ("c", "3")])),
            false,
        ));
        assert_eq!(keys(&app), ["a", "b", "c"], "the rows hold still");
        assert!(app.enabled(Target::RemoveAttribute(1)));
        app.pointer_moved(x, y);
        assert!(app.release());
        assert_eq!(keys(&app), ["a", "c"], "b went, not c");
        let saved = save_and_pop(&mut app);
        assert_eq!(
            saved.attributes,
            [AttributeEdit {
                change: AttributeChange::Remove { key: "b".into() },
                before: Some("2".into()),
            }]
        );
    }

    #[test]
    fn a_held_remove_whose_attribute_went_elsewhere_takes_nothing_off() {
        let (mut app, (x, y)) = holding_remove_on_b();
        app.apply(Update::Contents(
            Box::new(three_attributes(&[("a", "1"), ("c", "3")])),
            false,
        ));
        assert_eq!(keys(&app), ["a", "b", "c"]);
        assert!(
            !app.enabled(Target::RemoveAttribute(1)),
            "nothing left to remove"
        );
        assert!(app.enabled(Target::RemoveAttribute(2)));
        app.pointer_moved(x, y);
        app.release();
        assert!(!app.form.edited);
        assert_eq!(keys(&app), ["a", "b", "c"], "still held under the pointer");
        app.pointer_left();
        assert_eq!(keys(&app), ["a", "c"], "refilled once the pointer left");
        assert!(app.commands.is_empty());
    }

    #[test]
    fn pointing_at_the_attributes_holds_their_refill_until_the_pointer_moves_off() {
        let mut app = app();
        app.selected_keyring = Some(LOGIN.to_owned());
        app.apply(Update::Contents(
            Box::new(three_attributes(&[("a", "1"), ("b", "2")])),
            false,
        ));
        app.select_item(Some(0));
        let placed = crate::pages::keyrings::layout::compute(&app);
        let (x, y) = rect_centre(placed.detail.attributes[0].value.area);
        app.pointer_moved(x, y);
        app.apply(Update::Contents(
            Box::new(three_attributes(&[("a", "changed"), ("b", "2")])),
            false,
        ));
        assert_eq!(app.form.attributes[0].1.text(), "1");
        let (x, y) = rect_centre(placed.detail.name.area);
        app.pointer_moved(x, y);
        assert_eq!(app.form.attributes[0].1.text(), "changed");
        // A locked keyring takes the form away at once, held or not.
        let (x, y) = rect_centre(placed.detail.attributes[0].value.area);
        app.pointer_moved(x, y);
        let mut locked = three_attributes(&[("a", "changed"), ("b", "2")]);
        locked.keyrings[0].locked = true;
        locked.keyrings[0].items.clear();
        app.apply(Update::Contents(Box::new(locked), false));
        assert!(app.item().is_none());
        assert!(app.form.attributes.is_empty());
    }
}

#[cfg(test)]
mod submission_tests {
    use super::{Action, Focus, KeyringsPage, Target};
    use crate::page::{Page, Preclose};
    use crate::pages::keyrings::fixture;
    use crate::pages::keyrings::keyring::{Command, SaveFailure, Update};
    use crate::pages::keyrings::secrets::Failure;

    #[test]
    fn held_activation_cannot_confirm_a_new_delete_question_through_settings_commands() {
        use seeddesk_app_widgets::field_input::{Clipboard, Input};
        use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};

        for action in [Action::DeleteItem, Action::DeleteKeyring] {
            for (symbol, typed) in [(Keysym::Return, None), (Keysym::space, Some(" "))] {
                for cancel in [false, true] {
                    let mut app = fixture::filled();
                    app.select_item(Some(0));
                    app.commands.clear();
                    app.focus = Focus::Action(action);
                    assert!(app.enabled(Target::Action(action)));
                    let (send, receive) = std::sync::mpsc::channel();
                    let mut shell =
                        crate::shell::Shell::new(seeddesk_app_drawing::text::Text::new().unwrap());
                    shell.selected = crate::page::PageId::Keyrings;
                    shell.install_page(
                        crate::page::PageId::Keyrings,
                        Box::new(KeyringsPage {
                            app,
                            keyring: Some(send.into()),
                        }),
                    );
                    let mut input = Input::new(Clipboard::default());
                    shell.focus_on(crate::shell::Focus::Page, &mut input);
                    let event = KeyEvent {
                        time: 0,
                        raw_code: 28,
                        keysym: symbol,
                        utf8: typed.map(str::to_owned),
                    };
                    let mut open =
                        |_| -> Box<dyn crate::page::Page> { panic!("no page navigation") };
                    assert!(shell.key(&mut input, &event, Modifiers::default(), false, &mut open));
                    assert!(shell
                        .page_mut::<KeyringsPage>(crate::page::PageId::Keyrings)
                        .unwrap()
                        .app
                        .dialog
                        .is_some());
                    for _ in 0..3 {
                        assert!(shell.key(
                            &mut input,
                            &event,
                            Modifiers::default(),
                            true,
                            &mut open
                        ));
                        assert!(receive.try_recv().is_err(), "a repeat authorized deletion");
                    }
                    if cancel {
                        shell
                            .page_mut::<KeyringsPage>(crate::page::PageId::Keyrings)
                            .unwrap()
                            .app
                            .focus = Focus::DialogCancel;
                    }
                    assert!(shell.key(&mut input, &event, Modifiers::default(), false, &mut open));
                    if cancel {
                        assert!(receive.try_recv().is_err());
                    } else {
                        assert_eq!(
                            receive.try_recv().unwrap(),
                            match action {
                                Action::DeleteItem => Command::DeleteItem {
                                    item: "/c/login/1".into()
                                },
                                Action::DeleteKeyring => Command::DeleteKeyring {
                                    collection: "/c/login".into()
                                },
                                _ => unreachable!(),
                            }
                        );
                    }
                    assert!(shell
                        .page_mut::<KeyringsPage>(crate::page::PageId::Keyrings)
                        .unwrap()
                        .app
                        .dialog
                        .is_none());
                }
            }
        }
    }

    #[test]
    fn a_save_waiting_for_the_keyring_lets_closing_ask_rather_than_wait() {
        let mut app = fixture::filled();
        app.select_item(Some(0));
        fixture::type_into(&mut app, Target::Label, " edit");
        let (send, receive) = std::sync::mpsc::channel();
        let mut page = KeyringsPage {
            app,
            keyring: Some(send.into()),
        };
        assert!(matches!(page.preclose(), Preclose::Unsaved(_)));
        page.save_before_close();
        let Ok(Command::Save(request)) = receive.try_recv() else {
            panic!("the save was sent");
        };
        assert!(matches!(page.preclose(), Preclose::Saving(_)));
        page.app.retry_gate().wait(request.id);
        page.app.apply(Update::Saved {
            id: request.id,
            item: request.item,
            result: Err(SaveFailure::Waiting(Failure::NoService)),
        });
        assert!(matches!(page.preclose(), Preclose::Unsaved(_)));
        page.discard_before_close();
        assert_eq!(page.preclose(), Preclose::Clean);
        assert!(
            !page.app.retry_gate().claim(request.id),
            "the save let go of is never tried again"
        );
    }

    #[test]
    fn a_missing_channel_preserves_the_construction_refusal() {
        let mut app = fixture::app();
        let refusal = "The keyring cannot be reached from this window. Close it and open it again.";
        app.refuse(refusal);
        app.read_from(false);
        let mut page = KeyringsPage { app, keyring: None };
        page.settle_commands();
        assert_eq!(page.app.status_line().text, refusal);
    }

    #[test]
    fn a_dead_channel_says_once_to_reopen_the_window() {
        let mut app = fixture::filled();
        app.read();
        app.read();
        let (send, receive) = std::sync::mpsc::channel();
        drop(receive);
        let mut page = KeyringsPage {
            app,
            keyring: Some(send.into()),
        };
        page.settle_commands();
        assert!(page.keyring.is_none());
        assert_eq!(
            page.app.status_line().text,
            "The keyring stopped answering. Close this window and open it again."
        );
        page.app.refuse("Keep this later refusal.");
        page.app.read();
        page.settle_commands();
        assert_eq!(page.app.status_line().text, "Keep this later refusal.");
    }

    #[test]
    fn the_magnifier_follows_the_row_the_card_and_the_dialog_with_the_keys() {
        use crate::pages::keyrings::layout;
        let rectangle = |page: &KeyringsPage| {
            let geometry = page.focus_geometry().expect("the page has a focus");
            assert!(geometry.valid(), "{geometry:?}");
            let area = geometry.rectangle.expect("the focus is shown");
            (
                geometry.target,
                seeddesk_app_drawing::geom::Rect::new(area.x, area.y, area.width, area.height),
            )
        };
        let mut app = fixture::filled();
        app.select_item(Some(0));
        let mut page = KeyringsPage { app, keyring: None };
        page.app.focus = Focus::Label;
        let placed = layout::compute(&page.app);
        assert_eq!(
            rectangle(&page),
            ("Label".to_owned(), placed.detail.name.area)
        );
        page.app.focus = Focus::List;
        let (target, area) = rectangle(&page);
        assert!(target.starts_with("Row("), "{target}");
        assert_eq!(
            area.intersect(placed.sidebar.rows_area),
            area,
            "{area:?} is a row of the list"
        );
        page.app.focus = Focus::Action(Action::DeleteItem);
        page.app.activate(Target::Action(Action::DeleteItem));
        assert_eq!(page.app.focus, Focus::DialogConfirm);
        let dialog = layout::compute(&page.app)
            .dialog
            .expect("the question stands");
        assert_eq!(
            rectangle(&page),
            ("DialogConfirm".to_owned(), dialog.confirm)
        );
    }
}
