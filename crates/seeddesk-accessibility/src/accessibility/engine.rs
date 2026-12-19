use super::{TextChange, TextQuery, TextQueryKind, TextState, TextUpdate};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize};

use super::wire::{Message, Value, MESSAGE_TYPE_METHOD_CALL};

pub const ROOT: &str = "/org/a11y/atspi/accessible/root";
pub(super) const NULL: &str = "/org/a11y/atspi/null";
pub const CACHE: &str = "/org/a11y/atspi/cache";
pub(super) const REGISTRY: &str = "org.a11y.atspi.Registry";
pub const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub const STATE_ACTIVE: u32 = 1;
pub const STATE_CHECKED: u32 = 4;
pub const STATE_DEFUNCT: u32 = 6;
pub const STATE_EDITABLE: u32 = 7;
pub const STATE_ENABLED: u32 = 8;
pub const STATE_EXPANDABLE: u32 = 9;
pub const STATE_EXPANDED: u32 = 10;
pub const STATE_FOCUSABLE: u32 = 11;
pub const STATE_FOCUSED: u32 = 12;
pub const STATE_SELECTABLE: u32 = 22;
pub const STATE_SELECTED: u32 = 23;
pub const STATE_SENSITIVE: u32 = 24;
pub const STATE_SHOWING: u32 = 25;
pub const STATE_VISIBLE: u32 = 30;
pub const STATE_CHECKABLE: u32 = 41;
const APPLICATION: &str = "org.a11y.atspi.Application";
const COMPONENT: &str = "org.a11y.atspi.Component";
const ACTION: &str = "org.a11y.atspi.Action";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const VALUE: &str = "org.a11y.atspi.Value";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const UNKNOWN: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const INVALID: &str = "org.freedesktop.DBus.Error.InvalidArgs";
pub(super) const MAX_WINDOWS: usize = 64;
/// Max controls in a legacy diagnostic snapshot (longer inventories return incomplete rather than
/// guessing). Apps cap at 128 (`seeddesk_app_ui`), while shell/Mutator truncate parents-first;
/// complete semantic snapshots have no limit.
pub const MAX_NODES: usize = 512;

/// Deserialized control-inventory schema shared with Point-at diagnostics; kept as wire data so the
/// engine never depends on app, shell, or Mutator types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interaction {
    pub interactive: bool,
    pub enabled: bool,
    pub supports_press: bool,
    pub focused: Option<bool>,
    pub checked: Option<bool>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
}

/// A rectangle in 1/1024 logical pixels, as the inventory schema measures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rectangle {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub rectangle: Rectangle,
    pub coverage: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub spans: Vec<Span>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub build_id: String,
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub purpose: String,
}

/// A selection as UTF-8 byte offsets into its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSelection {
    pub anchor: usize,
    pub cursor: usize,
}

/// The one provider fact the engine reads: public text, which it exports only
/// when the provider says it is complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text {
    pub text: String,
    pub complete: bool,
    pub selection: Option<TextSelection>,
}

/// Every other kind of provider fact is read past, never refused: a value the
/// engine does not export must not make the whole window undescribed.
fn text_fact<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Text>, D::Error> {
    #[derive(Deserialize)]
    struct Fact {
        kind: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        complete: bool,
        #[serde(default)]
        selection: Option<TextSelection>,
    }
    Ok(
        Option::<Fact>::deserialize(deserializer)?.and_then(|fact| match fact {
            Fact {
                kind,
                text: Some(text),
                complete,
                selection,
            } if kind == "text" => Some(Text {
                text,
                complete,
                selection,
            }),
            _ => None,
        }),
    )
}

/// An operation on one current provider-owned control. Offsets are Unicode
/// character offsets on AT-SPI, translated to UTF-8 only at the field boundary.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Press,
    Focus,
    ShowContextMenu,
    Caret(i32),
    Selection(i32, i32),
    Replace(String),
    Insert(i32, String),
    Delete(i32, i32),
    Value(f64),
}

/// A public one-dimensional value, supplied by the same model that paints it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub current: f64,
    pub minimum: f64,
    pub maximum: f64,
    pub increment: f64,
    pub writable: bool,
}
impl Range {
    fn valid(self) -> bool {
        [self.current, self.minimum, self.maximum, self.increment]
            .into_iter()
            .all(f64::is_finite)
            && self.minimum <= self.current
            && self.current <= self.maximum
            && self.minimum <= self.maximum
            && self.increment >= 0.0
    }
    fn accepts(self, value: f64) -> bool {
        self.writable && value.is_finite() && value >= self.minimum && value <= self.maximum
    }
}

/// The exact control an assistive technology addressed. It cannot acquire a
/// different control when a dialog, row or layout replaced the original.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub window: u32,
    pub control_id: Option<String>,
    pub role: String,
    pub label: String,
    pub region: Region,
    pub sources: Vec<Source>,
}

impl Target {
    pub fn point(&self) -> Option<(f64, f64)> {
        let rectangle = &self
            .region
            .spans
            .iter()
            .find(|span| span.coverage > 0)?
            .rectangle;
        (rectangle.width > 0 && rectangle.height > 0).then_some((
            (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0) / 1024.0,
            (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0) / 1024.0,
        ))
    }

    pub fn confirms(&self, answer: &impl Serialize) -> bool {
        serde_json::to_value(answer)
            .ok()
            .and_then(|answer| serde_json::from_value::<Point>(answer).ok())
            .is_some_and(|answer| {
                answer.nodes.iter().any(|node| {
                    node.label == self.label
                        && node.role == self.role
                        && node.region == self.region
                        && node.sources == self.sources
                })
            })
    }
}

#[derive(Deserialize)]
struct Point {
    nodes: Vec<PointControl>,
}
#[derive(Deserialize)]
struct PointControl {
    label: String,
    role: String,
    region: Region,
    sources: Vec<Source>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Control {
    parent: Option<usize>,
    label: String,
    role: String,
    interaction: Interaction,
    region: Region,
    sources: Vec<Source>,
    #[serde(default)]
    control_id: Option<String>,
    #[serde(default, deserialize_with = "text_fact")]
    value: Option<Text>,
    #[serde(skip)]
    secret: bool,
    #[serde(skip)]
    editable: bool,
    #[serde(skip)]
    read_only: bool,
    #[serde(skip)]
    range: Option<Range>,
    #[serde(skip)]
    owner: Option<TextState>,
    #[serde(skip)]
    context_menu: bool,
    #[serde(skip)]
    arrival: Option<u64>,
}

#[derive(Deserialize)]
struct Inventory {
    nodes_complete: bool,
    nodes: Vec<Control>,
}

/// One window's current observation, made on its UI thread.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowSnapshot {
    pub(super) id: u32,
    title: String,
    focused: bool,
    size: (i32, i32),
    complete: bool,
    nodes: Arc<Vec<Control>>,
    pub(super) owner_texts: BTreeMap<String, TextState>,
    pub(super) text_updates: Vec<TextUpdate>,
    pub(super) resync: BTreeSet<String>,
    pub controls_revision: Option<u64>,
    semantic: bool,
}

impl WindowSnapshot {
    pub fn matches_window(&self, id: u32, title: &str, focused: bool, size: (i32, i32)) -> bool {
        self.id == id && self.title == title && self.focused == focused && self.size == size
    }

    /// Describe one window from its control inventory, in the schema the
    /// Point at... diagnostics carry. `None` is a provider that could not
    /// answer at all, which describes no control and says so.
    pub fn new(
        id: u32,
        title: &str,
        focused: bool,
        size: (i32, i32),
        answer: Option<&impl Serialize>,
    ) -> Self {
        Self::from_inventory(id, title, focused, size, answer, false)
    }

    /// The complete semantic graph is independent of diagnostic inventory
    /// budgets. Only use this with a semantic producer, never a clipped prefix.
    pub fn semantic(
        id: u32,
        title: &str,
        focused: bool,
        size: (i32, i32),
        answer: Option<&impl Serialize>,
    ) -> Self {
        Self::from_inventory(id, title, focused, size, answer, true)
    }

    fn from_inventory(
        id: u32,
        title: &str,
        focused: bool,
        size: (i32, i32),
        answer: Option<&impl Serialize>,
        semantic: bool,
    ) -> Self {
        let inventory = answer
            .and_then(|answer| serde_json::to_vec(answer).ok())
            .filter(|bytes| semantic || bytes.len() <= 256 * 1024)
            .and_then(|bytes| serde_json::from_slice::<Inventory>(&bytes).ok());
        let mut result = Self {
            id,
            title: title.into(),
            focused,
            size,
            complete: false,
            nodes: Arc::new(Vec::new()),
            owner_texts: BTreeMap::new(),
            text_updates: Vec::new(),
            resync: BTreeSet::new(),
            controls_revision: None,
            semantic,
        };
        if let Some(inventory) = inventory {
            if (semantic || inventory.nodes.len() <= MAX_NODES)
                && inventory.nodes.iter().enumerate().all(|(index, node)| {
                    node.parent.is_none_or(|parent| parent < index)
                        && (semantic || node.region.spans.len() <= 4096)
                })
            {
                result.complete = inventory.nodes_complete;
                result.nodes = Arc::new(inventory.nodes);
                for node in Arc::make_mut(&mut result.nodes) {
                    // A password's content is never an accessibility fact.
                    if is_password_role(&node.role) {
                        node.value = None;
                    }
                    node.interaction.focused = node
                        .interaction
                        .focused
                        .map(|focused| focused && result.focused);
                }
            }
        }
        result
    }

    /// Attach the active text field at `at` (content-box center, window pixels); never infer from
    /// nearby wording. `text` is `None` for secrets and `sensitive` forbids all editing.
    pub fn attach_text_field(&mut self, at: (f64, f64), text: Option<Text>, sensitive: bool) {
        let (x, y) = at;
        if let Some(node) = Arc::make_mut(&mut self.nodes)
            .iter_mut()
            .rev()
            .find(|node| is_text_entry_role(&node.role) && contains(&node.region, x, y))
        {
            node.value = if is_password_role(&node.role) {
                None
            } else {
                text
            };
            node.interaction.focused = Some(self.focused);
            node.secret = sensitive;
            node.editable = !node.secret;
        }
    }

    /// Augment the described control whose visible region holds `at` with
    /// its numeric value, without changing the diagnostic schema. Numeric
    /// values are never guessed from localized label text.
    pub fn attach_range(&mut self, at: (f64, f64), value: Range) {
        if !value.valid() {
            return;
        }
        let (x, y) = at;
        if let Some(node) = Arc::make_mut(&mut self.nodes)
            .iter_mut()
            .rev()
            .find(|node| {
                contains(&node.region, x, y)
                    && matches!(
                        node.role.as_str(),
                        "slider" | "scrollbar" | "progress-bar" | "number-field"
                    )
            })
        {
            node.range = Some(value);
        }
    }

    /// Attach current metadata to a stable, non-secret control. No text is
    /// copied. The owner query hook must be available for this exact identity.
    pub fn owner_text(&mut self, control_id: &str, state: TextState) -> bool {
        let exists = self
            .nodes
            .iter()
            .filter(|node| {
                node.control_id.as_deref() == Some(control_id)
                    && !is_password_role(&node.role)
                    && !node.secret
            })
            .count()
            == 1;
        if !exists || !state.valid() {
            return false;
        }
        self.owner_texts.insert(control_id.to_owned(), state);
        true
    }

    pub fn text_update(&mut self, update: TextUpdate) {
        if self
            .owner_texts
            .get(&update.control_id)
            .is_some_and(|state| update.revision <= state.revision)
        {
            self.text_updates.push(update);
        }
    }

    /// Bind the current shared field by its actual visible content box and
    /// private incarnation, without copying its text into the control graph.
    pub fn attach_owner_field(&mut self, at: (f64, f64), id: &str, state: TextState) -> bool {
        if !state.valid() {
            return false;
        }
        let Some(index) = self.nodes.iter().rposition(|node| {
            matches!(
                node.role.as_str(),
                "field" | "text-field" | "text_field" | "textbox"
            ) && !node.secret
                && contains(&node.region, at.0, at.1)
        }) else {
            return false;
        };
        let old = &self.nodes[index];
        if old.control_id.as_deref() != Some(id)
            || old.value.is_some()
            || old.interaction.focused != Some(self.focused)
        {
            let node = &mut Arc::make_mut(&mut self.nodes)[index];
            node.control_id = Some(id.to_owned());
            node.value = None;
            node.interaction.focused = Some(self.focused);
        }
        self.owner_texts.insert(id.to_owned(), state);
        true
    }

    pub(super) fn without_updates(&self) -> Self {
        Self {
            id: self.id,
            title: self.title.clone(),
            focused: self.focused,
            size: self.size,
            complete: self.complete,
            nodes: self.nodes.clone(),
            owner_texts: self.owner_texts.clone(),
            text_updates: Vec::new(),
            resync: BTreeSet::new(),
            controls_revision: self.controls_revision,
            semantic: self.semantic,
        }
    }

    /// Reuse the control graph for an owner-only update. The producer supplies
    /// every currently queryable owner again, so missing/secret content retires.
    pub fn clear_owner_text(&mut self) {
        self.owner_texts.clear();
        self.text_updates.clear();
        self.resync.clear();
    }

    pub fn confirms_text(&self, target: &Target, revision: u64) -> bool {
        self.id == target.window
            && target.control_id.as_ref().is_some_and(|id| {
                self.owner_texts
                    .get(id)
                    .is_some_and(|state| state.revision == revision)
                    && self.nodes.iter().any(|node| {
                        node.control_id.as_ref() == Some(id)
                            && node.role == target.role
                            && !node.secret
                            && !is_password_role(&node.role)
                            && node.sources == target.sources
                    })
            })
    }

    pub fn attach_context_menu(&mut self, at: (f64, f64)) {
        if let Some(node) = Arc::make_mut(&mut self.nodes)
            .iter_mut()
            .rev()
            .find(|node| contains(&node.region, at.0, at.1))
        {
            node.context_menu = true;
        }
    }

    /// Mark the described control whose visible region holds `at` as read-only
    /// so AT-SPI does not advertise `editable` on a selectable copy-only field.
    pub fn mark_read_only(&mut self, at: (f64, f64)) {
        if let Some(node) = Arc::make_mut(&mut self.nodes)
            .iter_mut()
            .rev()
            .find(|node| contains(&node.region, at.0, at.1))
        {
            node.read_only = true;
            node.editable = false;
        }
    }

    /// Process-wide monotonic arrival identity: baseline only sets the watermark; later arrivals
    /// emit Showing once after registration (including arrival-created popups), and historical IDs
    /// never replay.
    pub fn arrival(&mut self, control_id: &str, identity: u64) {
        if let Some(node) = Arc::make_mut(&mut self.nodes)
            .iter_mut()
            .find(|node| node.control_id.as_deref() == Some(control_id))
        {
            node.arrival = Some(identity);
        }
    }

    fn same_controls(&self, other: &Self) -> bool {
        self.matches_window(other.id, &other.title, other.focused, other.size)
            && self.complete == other.complete
            && Arc::ptr_eq(&self.nodes, &other.nodes)
    }

    pub fn confirms(&self, target: &Target, action: &Action) -> bool {
        self.id == target.window
            && self.nodes.iter().any(|node| {
                node.control_id == target.control_id
                    && node.role == target.role
                    && node.label == target.label
                    && node.region == target.region
                    && node.sources == target.sources
                    && node.interaction.enabled
                    && match action {
                        Action::Press => node.interaction.supports_press,
                        Action::ShowContextMenu => node.context_menu,
                        Action::Focus => is_text_entry_role(&node.role),
                        Action::Caret(_) | Action::Selection(_, _) => {
                            node.interaction.focused == Some(true)
                                && (node.editable && text(node).is_some()
                                    || node
                                        .control_id
                                        .as_ref()
                                        .is_some_and(|id| self.owner_texts.contains_key(id)))
                        }
                        Action::Replace(_) | Action::Insert(_, _) | Action::Delete(_, _) => {
                            node.interaction.focused == Some(true)
                                && (node.editable && text(node).is_some()
                                    || node
                                        .control_id
                                        .as_ref()
                                        .and_then(|id| self.owner_texts.get(id))
                                        .is_some_and(|state| state.editable))
                        }
                        Action::Value(value) => {
                            node.range.is_some_and(|range| range.accepts(*value))
                        }
                    }
            })
    }
}

fn text(node: &Control) -> Option<(&str, Option<TextSelection>)> {
    match &node.value {
        Some(Text {
            text,
            complete: true,
            selection,
        }) if !is_password_role(&node.role) && !node.secret => Some((text, *selection)),
        _ => None,
    }
}

fn is_password_role(role: &str) -> bool {
    matches!(role, "password-field" | "password")
}

fn is_text_entry_role(role: &str) -> bool {
    matches!(
        role,
        "text-field" | "text_field" | "field" | "textbox" | "password-field" | "password"
    )
}

fn control_editable(control: &Control) -> bool {
    if !control.interaction.enabled || control.read_only {
        return false;
    }
    if let Some(owner) = control.owner {
        return owner.editable;
    }
    control.editable || control.secret || is_text_entry_role(&control.role)
}

#[derive(Clone)]
struct Node {
    path: String,
    parent: String,
    children: Vec<String>,
    role: (u32, &'static str),
    label: String,
    states: [u32; 2],
    control: Option<Control>,
    window: Option<u32>,
    complete: bool,
    size: (i32, i32),
}

impl Node {
    fn interfaces(&self) -> Vec<String> {
        let mut interfaces = vec![ACCESSIBLE.into()];
        if self.path == ROOT {
            interfaces.push(APPLICATION.into());
        } else {
            interfaces.push(COMPONENT.into());
            if self
                .control
                .as_ref()
                .is_some_and(|node| node.interaction.interactive || node.context_menu)
            {
                interfaces.push(ACTION.into());
            }
            if self
                .control
                .as_ref()
                .is_some_and(|c| text(c).is_some() || c.owner.is_some())
            {
                interfaces.push(TEXT.into());
            }
            if self.control.as_ref().is_some_and(|node| {
                (node.editable && text(node).is_some())
                    || node.owner.is_some_and(|owner| owner.editable)
            }) {
                interfaces.push(EDITABLE.into());
            }
            if self
                .control
                .as_ref()
                .is_some_and(|node| node.range.is_some())
            {
                interfaces.push(VALUE.into());
            }
        }
        interfaces
    }
    fn target(&self) -> Option<Target> {
        let control = self.control.as_ref()?;
        Some(Target {
            window: self.window?,
            control_id: control.control_id.clone(),
            role: control.role.clone(),
            label: control.label.clone(),
            region: control.region.clone(),
            sources: control.sources.clone(),
        })
    }
}

/// Object paths are never recycled, even when a control disappears and returns.
pub struct Bridge {
    name: String,
    application: String,
    nodes: BTreeMap<String, Node>,
    identities: BTreeMap<String, String>,
    next_id: u64,
    parent: Value,
    application_id: i32,
    windows: Vec<WindowSnapshot>,
    initialized: bool,
    last_arrival: u64,
}

/// What the engine makes of one call: an answer to send, or an operation the
/// owner of the described controls must confirm and carry out itself.
pub enum Reply {
    Message(Message),
    Action(Target, Action),
    TextAction(Target, u64, Action),
    Query(Target, TextQuery),
}

impl Bridge {
    pub fn new(name: &str, application: &str) -> Self {
        let mut bridge = Self {
            name: name.into(),
            application: application.into(),
            nodes: BTreeMap::new(),
            identities: BTreeMap::new(),
            next_id: 1,
            parent: reference("", NULL),
            application_id: 0,
            windows: Vec::new(),
            initialized: false,
            last_arrival: 0,
        };
        bridge.update(&[]);
        bridge.initialized = false;
        bridge
    }

    pub fn embedded(&mut self, parent: Value) {
        self.parent = parent;
    }

    pub fn update(&mut self, windows: &[WindowSnapshot]) -> Vec<Message> {
        let mut resync = windows
            .iter()
            .map(|window| (window.id, window.resync.clone()))
            .collect::<BTreeMap<_, _>>();
        for node in self.nodes.values() {
            let Some(control) = &node.control else {
                continue;
            };
            let (Some(window_id), Some(id)) = (node.window, control.control_id.as_deref()) else {
                continue;
            };
            let Some(window) = windows.iter().find(|window| window.id == window_id) else {
                continue;
            };
            let current = window.owner_texts.get(id).copied();
            let valid = match (control.owner, current) {
                (Some(before), Some(after)) => {
                    before.editable == after.editable
                        && valid_updates(id, before, after, &window.text_updates)
                }
                (None, None) => true,
                _ => false,
            };
            if !valid {
                resync.entry(window_id).or_default().insert(id.to_owned());
            }
        }
        if self.nodes.contains_key(ROOT)
            && self.windows.len() == windows.len()
            && self
                .windows
                .iter()
                .zip(windows)
                .all(|(a, b)| a.same_controls(b))
            && resync.values().all(BTreeSet::is_empty)
        {
            let mut events = Vec::new();
            for node in self.nodes.values_mut() {
                let Some(control) = &mut node.control else {
                    continue;
                };
                let Some(window) = windows.iter().find(|window| Some(window.id) == node.window)
                else {
                    continue;
                };
                let before = control.owner;
                control.owner = control
                    .control_id
                    .as_ref()
                    .and_then(|id| window.owner_texts.get(id))
                    .copied();
                owner_events(
                    &node.path,
                    control.control_id.as_deref(),
                    before,
                    control.owner,
                    &window.text_updates,
                    &mut events,
                );
                if control_editable(control) {
                    set_bit(&mut node.states, STATE_EDITABLE);
                } else {
                    clear_bit(&mut node.states, STATE_EDITABLE);
                }
            }
            self.initialized = true;
            return events;
        }
        let limit = if windows.iter().all(|window| window.semantic) {
            usize::MAX
        } else {
            MAX_WINDOWS
        };
        let old = std::mem::take(&mut self.nodes);
        let mut live = BTreeSet::new();
        self.nodes.insert(
            ROOT.into(),
            Node {
                path: ROOT.into(),
                parent: NULL.into(),
                children: Vec::new(),
                role: (75, "application"),
                label: self.application.clone(),
                states: [0, 0],
                control: None,
                window: None,
                complete: windows.len() <= limit,
                size: (0, 0),
            },
        );
        for window in windows.iter().take(limit) {
            let frame = format!("/org/a11y/atspi/accessible/window_{}", window.id);
            self.nodes
                .get_mut(ROOT)
                .unwrap()
                .children
                .push(frame.clone());
            self.nodes.insert(
                frame.clone(),
                Node {
                    path: frame.clone(),
                    parent: ROOT.into(),
                    children: Vec::new(),
                    role: (23, "frame"),
                    label: window.title.clone(),
                    states: states(
                        Interaction {
                            focused: Some(window.focused),
                            ..Interaction::default()
                        },
                        true,
                    ),
                    control: None,
                    window: Some(window.id),
                    complete: window.complete,
                    size: window.size,
                },
            );
            let mut parents = Vec::new();
            for control in window.nodes.iter() {
                let mut owned_control = control.clone();
                owned_control.owner = control
                    .control_id
                    .as_ref()
                    .and_then(|id| window.owner_texts.get(id))
                    .copied();
                if owned_control.owner.is_some() {
                    owned_control.value = None;
                }
                let control = &owned_control;
                let parent = control
                    .parent
                    .and_then(|parent| parents.get(parent))
                    .cloned()
                    .unwrap_or_else(|| frame.clone());
                if control.parent.is_none() && control.role == "window" {
                    parents.push(frame.clone());
                    continue;
                }
                let identity = serde_json::to_string(&(
                    window.id,
                    &parent,
                    &control.control_id,
                    &control.role,
                    &control.sources,
                    control.control_id.is_none().then_some(&control.region),
                    // Labels help distinguish recycled rows in providers with no stable id.
                    (control.control_id.is_none()
                        && !is_text_entry_role(&control.role)
                        && !matches!(control.role.as_str(), "slider" | "progress-bar"))
                    .then_some(&control.label),
                ))
                .unwrap();
                if control
                    .control_id
                    .as_ref()
                    .is_some_and(|id| resync.get(&window.id).is_some_and(|ids| ids.contains(id)))
                {
                    self.identities.remove(&identity);
                }
                live.insert(identity.clone());
                let path = self
                    .identities
                    .entry(identity)
                    .or_insert_with(|| {
                        let path = format!("/org/a11y/atspi/accessible/node_{}", self.next_id);
                        self.next_id += 1;
                        path
                    })
                    .clone();
                parents.push(path.clone());
                // A malformed duplicate never gives two controls one object.
                if self.nodes.contains_key(&path) {
                    continue;
                }
                if let Some(parent_node) = self.nodes.get_mut(&parent) {
                    parent_node.children.push(path.clone());
                }
                self.nodes.insert(
                    path.clone(),
                    Node {
                        path,
                        parent,
                        children: Vec::new(),
                        role: if control.secret {
                            (40, "password text")
                        } else {
                            role(&control.role)
                        },
                        label: control.label.clone(),
                        states: {
                            let mut states = states(control.interaction, false);
                            if control_editable(control) {
                                set_bit(&mut states, STATE_EDITABLE);
                            }
                            if !control.region.spans.iter().any(|span| {
                                span.coverage > 0
                                    && span.rectangle.width > 0
                                    && span.rectangle.height > 0
                            }) {
                                clear_bit(&mut states, STATE_SHOWING);
                                clear_bit(&mut states, STATE_VISIBLE);
                            }
                            states
                        },
                        control: Some(control.clone()),
                        window: Some(window.id),
                        complete: window.complete,
                        size: (0, 0),
                    },
                );
            }
        }
        self.identities
            .retain(|identity, _| live.contains(identity));
        let mut events = self.events(&old);
        for window in windows {
            for node in self
                .nodes
                .values()
                .filter(|node| node.window == Some(window.id))
            {
                if let Some(control) = &node.control {
                    owner_events(
                        &node.path,
                        control.control_id.as_deref(),
                        old.get(&node.path)
                            .and_then(|node| node.control.as_ref())
                            .and_then(|c| c.owner),
                        control.owner,
                        &window.text_updates,
                        &mut events,
                    );
                }
            }
        }
        self.initialized = true;
        self.last_arrival = self
            .nodes
            .values()
            .filter_map(|node| node.control.as_ref().and_then(|c| c.arrival))
            .fold(self.last_arrival, u64::max);
        self.windows = windows
            .iter()
            .map(WindowSnapshot::without_updates)
            .collect();
        events
    }

    fn events(&self, old: &BTreeMap<String, Node>) -> Vec<Message> {
        let mut events = Vec::new();
        for (path, node) in old {
            if !self.nodes.contains_key(path) {
                events.push(signal(
                    CACHE,
                    "org.a11y.atspi.Cache",
                    "RemoveAccessible",
                    vec![reference(&self.name, path)],
                ));
                if let Some(parent) = old.get(&node.parent) {
                    let index = parent
                        .children
                        .iter()
                        .position(|child| child == path)
                        .unwrap_or(0) as i32;
                    events.push(object_event(
                        &node.parent,
                        "ChildrenChanged",
                        "remove",
                        index,
                        0,
                        reference(&self.name, path),
                    ));
                }
                events.push(object_event(
                    path,
                    "StateChanged",
                    "defunct",
                    1,
                    0,
                    Value::I32(0),
                ));
            }
        }
        for (path, node) in &self.nodes {
            if let Some(previous) = old.get(path) {
                if previous.interfaces() != node.interfaces() {
                    events.push(signal(
                        CACHE,
                        "org.a11y.atspi.Cache",
                        "AddAccessible",
                        vec![self.cache_item(node)],
                    ));
                }
                if previous.role != node.role {
                    events.push(object_event(
                        path,
                        "PropertyChange",
                        "accessible-role",
                        0,
                        0,
                        Value::U32(node.role.0),
                    ));
                }
                if extents(previous) != extents(node) {
                    events.push(object_event(
                        path,
                        "BoundsChanged",
                        "",
                        0,
                        0,
                        Value::Struct(extents(node).into_iter().map(Value::I32).collect()),
                    ));
                }
                if previous.label != node.label {
                    events.push(object_event(
                        path,
                        "PropertyChange",
                        "accessible-name",
                        0,
                        0,
                        Value::Str(node.label.clone()),
                    ));
                }
                for (number, name) in STATE_NAMES {
                    let before = bit(previous.states, *number);
                    let after = bit(node.states, *number);
                    if before != after {
                        events.push(object_event(
                            path,
                            "StateChanged",
                            name,
                            i32::from(after),
                            0,
                            Value::I32(0),
                        ));
                    }
                }
                let before = previous.control.as_ref().and_then(text);
                let after = node.control.as_ref().and_then(text);
                if before.map(|(text, _)| text) != after.map(|(text, _)| text) {
                    if let Some((text, _)) = before {
                        events.push(object_event(
                            path,
                            "TextChanged",
                            "delete",
                            0,
                            text.chars().count() as i32,
                            Value::Str(text.into()),
                        ));
                    }
                    if let Some((text, _)) = after {
                        events.push(object_event(
                            path,
                            "TextChanged",
                            "insert",
                            0,
                            text.chars().count() as i32,
                            Value::Str(text.into()),
                        ));
                    }
                }
                if before.and_then(|(_, selection)| selection)
                    != after.and_then(|(_, selection)| selection)
                {
                    if let Some((text, Some(selection))) = after {
                        events.push(object_event(
                            path,
                            "TextCaretMoved",
                            "",
                            char_offset(text, selection.cursor),
                            0,
                            Value::I32(0),
                        ));
                        events.push(object_event(
                            path,
                            "TextSelectionChanged",
                            "",
                            0,
                            0,
                            Value::I32(0),
                        ));
                    }
                }
                let before = previous.control.as_ref().and_then(|c| c.range);
                let after = node.control.as_ref().and_then(|c| c.range);
                if before != after {
                    if let Some(range) = after {
                        events.push(object_event(
                            path,
                            "PropertyChange",
                            "accessible-value",
                            0,
                            0,
                            Value::Double(range.current),
                        ));
                    }
                }
            } else {
                events.push(signal(
                    CACHE,
                    "org.a11y.atspi.Cache",
                    "AddAccessible",
                    vec![self.cache_item(node)],
                ));
                if let Some(parent) = self.nodes.get(&node.parent) {
                    let index = parent
                        .children
                        .iter()
                        .position(|child| child == path)
                        .unwrap_or(0) as i32;
                    events.push(object_event(
                        &node.parent,
                        "ChildrenChanged",
                        "add",
                        index,
                        0,
                        reference(&self.name, path),
                    ));
                }
                if bit(node.states, STATE_FOCUSED) {
                    events.push(object_event(
                        path,
                        "StateChanged",
                        "focused",
                        1,
                        0,
                        Value::I32(0),
                    ));
                }
            }
            if let Some(arrival) = node.control.as_ref().and_then(|c| c.arrival) {
                if self.initialized
                    && arrival > self.last_arrival
                    && bit(node.states, STATE_SHOWING)
                {
                    events.push(object_event(
                        path,
                        "StateChanged",
                        "showing",
                        1,
                        0,
                        Value::I32(0),
                    ));
                }
            }
            if node.role.0 == 23 {
                let before = old
                    .get(path)
                    .is_some_and(|node| bit(node.states, STATE_FOCUSED));
                let after = bit(node.states, STATE_FOCUSED);
                if before != after {
                    events.push(signal(
                        path,
                        "org.a11y.atspi.Event.Window",
                        if after { "Activate" } else { "Deactivate" },
                        event_body("", 0, 0, Value::Str(node.label.clone())),
                    ));
                }
            }
        }
        events
    }

    fn cache_item(&self, node: &Node) -> Value {
        let index = self
            .nodes
            .get(&node.parent)
            .and_then(|parent| parent.children.iter().position(|child| child == &node.path))
            .map_or(-1, |index| index as i32);
        Value::Struct(vec![
            reference(&self.name, &node.path),
            reference(&self.name, ROOT),
            self.parent_of(node),
            Value::I32(index),
            Value::I32(node.children.len() as i32),
            strings(node.interfaces()),
            Value::Str(node.label.clone()),
            Value::U32(node.role.0),
            Value::Str(description(node)),
            state_value(node.states),
        ])
    }

    fn parent_of(&self, node: &Node) -> Value {
        if node.path == ROOT {
            self.parent.clone()
        } else {
            reference(&self.name, &node.parent)
        }
    }

    pub fn handle(&mut self, call: &Message) -> Reply {
        let result = self.answer(call);
        match result {
            Ok(Answer::Values(values)) => {
                let mut reply = Message::reply_to(call);
                reply.body = values;
                Reply::Message(reply)
            }
            Ok(Answer::Action(target, action)) => Reply::Action(target, action),
            Ok(Answer::TextAction(target, revision, action)) => {
                Reply::TextAction(target, revision, action)
            }
            Ok(Answer::Query(target, query)) => Reply::Query(target, query),
            Err((name, reason)) => Reply::Message(Message::error_to(call, name, reason)),
        }
    }

    fn answer(&mut self, call: &Message) -> Result<Answer, (&'static str, &'static str)> {
        if call.kind != MESSAGE_TYPE_METHOD_CALL {
            return Err((UNKNOWN, "expected a method call"));
        }
        let path = call.path.as_deref().unwrap_or("");
        let (interface, member) = call.addressed();
        if interface == "org.freedesktop.DBus.Peer" && member == "Ping" && call.body.is_empty() {
            return values(vec![]);
        }
        if path == CACHE
            && interface == "org.freedesktop.DBus.Introspectable"
            && member == "Introspect"
            && call.body.is_empty()
        {
            return values(vec![Value::Str(super::introspection::xml(&[], true))]);
        }
        if path == CACHE
            && interface == "org.a11y.atspi.Cache"
            && member == "GetItems"
            && call.body.is_empty()
        {
            return values(vec![array(
                "((so)(so)(so)iiassusau)",
                self.nodes
                    .values()
                    .map(|node| self.cache_item(node))
                    .collect(),
            )]);
        }
        let node = self.nodes.get(path).ok_or((
            "org.freedesktop.DBus.Error.UnknownObject",
            "this accessible object is no longer present",
        ))?;
        if interface == "org.freedesktop.DBus.Introspectable"
            && member == "Introspect"
            && call.body.is_empty()
        {
            return values(vec![Value::Str(super::introspection::xml(
                &node.interfaces(),
                false,
            ))]);
        }
        if interface == PROPERTIES {
            match (member, call.body.as_slice()) {
                ("Get", [Value::Str(interface), Value::Str(property)]) => {
                    return values(vec![Value::Variant(Box::new(
                        self.property(node, interface, property)?,
                    ))])
                }
                ("GetAll", [Value::Str(interface)]) => {
                    let properties = match interface.as_str() {
                        ACCESSIBLE => vec![
                            "Name",
                            "Description",
                            "Parent",
                            "ChildCount",
                            "Locale",
                            "AccessibleId",
                            "HelpText",
                        ],
                        APPLICATION if path == ROOT => vec![
                            "ToolkitName",
                            "Version",
                            "ToolkitVersion",
                            "AtspiVersion",
                            "Id",
                        ],
                        ACTION if node.interfaces().iter().any(|i| i == ACTION) => vec!["NActions"],
                        TEXT if node.interfaces().iter().any(|i| i == TEXT) => {
                            vec!["CharacterCount", "CaretOffset"]
                        }
                        VALUE if node.interfaces().iter().any(|i| i == VALUE) => vec![
                            "MinimumValue",
                            "MaximumValue",
                            "CurrentValue",
                            "MinimumIncrement",
                            "Text",
                        ],
                        _ => return Err((UNKNOWN, "interface is not supported")),
                    };
                    return values(vec![Value::options(
                        properties
                            .into_iter()
                            .map(|property| {
                                Ok((property.into(), self.property(node, interface, property)?))
                            })
                            .collect::<Result<Vec<_>, (&'static str, &'static str)>>()?,
                    )]);
                }
                ("Set", [Value::Str(interface), Value::Str(property), Value::Variant(value)])
                    if interface == APPLICATION && property == "Id" && path == ROOT =>
                {
                    let Value::I32(id) = **value else {
                        return Err((INVALID, "Id requires an integer"));
                    };
                    self.application_id = id;
                    return values(vec![]);
                }
                ("Set", [Value::Str(interface), Value::Str(property), Value::Variant(value)])
                    if interface == VALUE && property == "CurrentValue" =>
                {
                    if let Value::Double(value) = **value {
                        if node
                            .control
                            .as_ref()
                            .and_then(|c| c.range)
                            .is_some_and(|range| range.accepts(value))
                        {
                            return operation(node, Action::Value(value));
                        }
                    }
                    return Err((INVALID, "value is outside this control's writable range"));
                }
                _ => return Err((INVALID, "property call is not supported")),
            }
        }
        if interface == ACCESSIBLE {
            match (member, call.body.as_slice()) {
                ("GetChildAtIndex", [Value::I32(index)]) => {
                    let child = usize::try_from(*index)
                        .ok()
                        .and_then(|index| node.children.get(index))
                        .ok_or((INVALID, "child index is out of range"))?;
                    return values(vec![reference(&self.name, child)]);
                }
                ("GetChildren", []) => {
                    return values(vec![array(
                        "(so)",
                        node.children
                            .iter()
                            .map(|path| reference(&self.name, path))
                            .collect(),
                    )])
                }
                ("GetIndexInParent", []) => {
                    return values(vec![Value::I32(
                        self.nodes
                            .get(&node.parent)
                            .and_then(|parent| {
                                parent.children.iter().position(|child| child == path)
                            })
                            .map_or(-1, |index| index as i32),
                    )])
                }
                ("GetRole", []) => return values(vec![Value::U32(node.role.0)]),
                ("GetRoleName" | "GetLocalizedRoleName", []) => {
                    return values(vec![Value::Str(node.role.1.into())])
                }
                ("GetState", []) => return values(vec![state_value(node.states)]),
                ("GetInterfaces", []) => return values(vec![strings(node.interfaces())]),
                ("GetApplication", []) => return values(vec![reference(&self.name, ROOT)]),
                ("GetRelationSet", []) => return values(vec![array("(ua(so))", vec![])]),
                ("GetAttributes", []) => {
                    let mut attributes =
                        vec![("seeddesk:complete".into(), node.complete.to_string())];
                    if let Some(level) = node
                        .control
                        .as_ref()
                        .and_then(|control| heading_level(&control.role))
                    {
                        attributes.push(("level".into(), level.to_string()));
                    }
                    return values(vec![Value::pairs(attributes)]);
                }
                _ => {}
            }
        }
        if interface == APPLICATION && path == ROOT {
            match (member, call.body.as_slice()) {
                ("GetLocale", [Value::U32(_)]) | ("GetApplicationBusAddress", []) => {
                    return values(vec![Value::Str(String::new())])
                }
                _ => {}
            }
        }
        if interface == COMPONENT && path != ROOT {
            match (member, call.body.as_slice()) {
                ("GetExtents", [Value::U32(1)]) => {
                    let r = extents(node);
                    return values(vec![Value::Struct(r.into_iter().map(Value::I32).collect())]);
                }
                ("GetPosition", [Value::U32(1)]) => {
                    let r = extents(node);
                    return values(vec![Value::I32(r[0]), Value::I32(r[1])]);
                }
                ("GetSize", []) => {
                    let r = extents(node);
                    return values(vec![Value::I32(r[2]), Value::I32(r[3])]);
                }
                ("GetLayer", []) => {
                    return values(vec![Value::U32(if node.role.0 == 23 { 7 } else { 3 })])
                }
                ("GetMDIZOrder", []) => return values(vec![Value::I16(0)]),
                ("GetAlpha", []) => return values(vec![Value::Double(1.0)]),
                ("GrabFocus", []) => return operation(node, Action::Focus),
                ("Contains", [Value::I32(x), Value::I32(y), Value::U32(1)]) => {
                    return values(vec![Value::Bool(node.control.as_ref().is_some_and(
                        |control| contains(&control.region, f64::from(*x), f64::from(*y)),
                    ))])
                }
                // Wayland never tells an app its global screen position.
                ("GetExtents" | "GetPosition" | "Contains" | "GetAccessibleAtPoint", _) => {
                    return Err((
                        UNKNOWN,
                        "only window-relative coordinates are available on this Wayland surface",
                    ))
                }
                ("SetExtents" | "SetPosition" | "SetSize" | "ScrollTo" | "ScrollToPoint", _) => {
                    return values(vec![Value::Bool(false)])
                }
                _ => {}
            }
        }
        if interface == ACTION && node.interfaces().iter().any(|i| i == ACTION) {
            let mut actions = Vec::new();
            if let Some(control) = &node.control {
                if control.interaction.enabled {
                    if control.interaction.supports_press {
                        actions.push(("click", "Press this control", Action::Press));
                    }
                    if control.context_menu {
                        actions.push((
                            "menu",
                            "Open this control's context menu",
                            Action::ShowContextMenu,
                        ));
                    }
                }
            }
            match (member, call.body.as_slice()) {
                ("GetActions", []) => {
                    return values(vec![array(
                        "(sss)",
                        actions
                            .iter()
                            .map(|(name, description, _)| {
                                Value::Struct(vec![
                                    Value::Str((*name).into()),
                                    Value::Str((*description).into()),
                                    Value::Str(String::new()),
                                ])
                            })
                            .collect(),
                    )])
                }
                ("DoAction", [Value::I32(index)]) => {
                    return match usize::try_from(*index)
                        .ok()
                        .and_then(|index| actions.get(index))
                    {
                        Some((_, _, action)) => operation(node, action.clone()),
                        None => values(vec![Value::Bool(false)]),
                    };
                }
                (
                    "GetName" | "GetLocalizedName" | "GetDescription" | "GetKeyBinding",
                    [Value::I32(index)],
                ) => {
                    if let Some((name, description, _)) = usize::try_from(*index)
                        .ok()
                        .and_then(|index| actions.get(index))
                    {
                        return values(vec![Value::Str(
                            match member {
                                "GetName" | "GetLocalizedName" => *name,
                                "GetDescription" => *description,
                                _ => "",
                            }
                            .into(),
                        )]);
                    }
                }
                _ => {}
            }
        }
        if let Some(state) = node.control.as_ref().and_then(|c| c.owner) {
            if interface == TEXT {
                return owner_answer(node, state, member, &call.body);
            }
            if interface == EDITABLE && state.editable {
                return owner_edit(node, state, member, &call.body);
            }
        }
        if interface == EDITABLE
            && node
                .control
                .as_ref()
                .is_some_and(|c| c.editable && text(c).is_some())
        {
            let count = node
                .control
                .as_ref()
                .and_then(text)
                .unwrap()
                .0
                .chars()
                .count() as i32;
            match (member, call.body.as_slice()) {
                ("SetTextContents", [Value::Str(text)]) => {
                    return operation(node, Action::Replace(text.clone()))
                }
                ("InsertText", [Value::I32(at), Value::Str(text), Value::I32(length)])
                    if *at >= 0 && *at <= count && *length >= 0 =>
                {
                    let end = *length as usize;
                    if !text.is_char_boundary(end) {
                        return Err((INVALID, "insert byte length splits a UTF-8 character"));
                    }
                    return operation(node, Action::Insert(*at, text[..end].into()));
                }
                ("DeleteText", [Value::I32(start), Value::I32(end)])
                    if *start >= 0 && *end >= *start && *end <= count =>
                {
                    return operation(node, Action::Delete(*start, *end))
                }
                // Clipboard methods need a compositor-authorized input serial.
                ("CutText" | "PasteText", _) => return values(vec![Value::Bool(false)]),
                _ => {}
            }
        }
        if interface == TEXT {
            if let Some((content, selection)) = node.control.as_ref().and_then(text) {
                let chars = content.chars().collect::<Vec<_>>();
                let count = chars.len() as i32;
                match (member, call.body.as_slice()) {
                    ("GetText", [Value::I32(start), Value::I32(end)])
                        if *start >= 0
                            && *start <= count
                            && (*end == -1 || (*end >= *start && *end <= count)) =>
                    {
                        return values(vec![Value::Str(
                            chars[*start as usize..if *end == -1 {
                                chars.len()
                            } else {
                                *end as usize
                            }]
                                .iter()
                                .collect(),
                        )])
                    }
                    ("GetCharacterAtOffset", [Value::I32(offset)])
                        if *offset >= 0 && *offset < count =>
                    {
                        return values(vec![Value::I32(chars[*offset as usize] as i32)])
                    }
                    (
                        "GetStringAtOffset" | "GetTextAtOffset",
                        [Value::I32(offset), Value::U32(granularity)],
                    ) if *offset >= 0 && *offset <= count => {
                        let query = TextQuery {
                            revision: 0,
                            kind: TextQueryKind::StringAtOffset {
                                offset: *offset,
                                granularity: *granularity,
                                legacy: member == "GetTextAtOffset",
                            },
                        };
                        let Ok(super::TextAnswer::Span { text, start, end }) =
                            query.answer(0, content)
                        else {
                            return Err((INVALID, "invalid text boundary query"));
                        };
                        return values(vec![Value::Str(text), Value::I32(start), Value::I32(end)]);
                    }
                    ("GetNSelections", []) => {
                        return values(vec![Value::I32(i32::from(
                            selection.is_some_and(|s| s.anchor != s.cursor),
                        ))])
                    }
                    ("GetSelection", [Value::I32(0)])
                        if selection.is_some_and(|s| s.anchor != s.cursor) =>
                    {
                        let s = selection.unwrap();
                        let a = char_offset(content, s.anchor);
                        let b = char_offset(content, s.cursor);
                        return values(vec![Value::I32(a.min(b)), Value::I32(a.max(b))]);
                    }
                    ("SetCaretOffset", [Value::I32(offset)])
                        if *offset >= 0 && *offset <= count =>
                    {
                        return operation(node, Action::Caret(*offset))
                    }
                    ("AddSelection", [Value::I32(start), Value::I32(end)])
                    | ("SetSelection", [Value::I32(0), Value::I32(start), Value::I32(end)])
                        if *start >= 0 && *end >= *start && *end <= count =>
                    {
                        return operation(node, Action::Selection(*start, *end))
                    }
                    ("RemoveSelection", [Value::I32(0)]) => {
                        return operation(
                            node,
                            Action::Caret(selection.map_or(0, |s| char_offset(content, s.cursor))),
                        )
                    }
                    ("GetDefaultAttributes" | "GetDefaultAttributeSet", []) => {
                        return values(vec![Value::pairs([])])
                    }
                    ("GetAttributes", [Value::I32(_)])
                    | ("GetAttributeRun", [Value::I32(_), Value::Bool(_)]) => {
                        return values(vec![Value::pairs([]), Value::I32(0), Value::I32(count)])
                    }
                    ("GetAttributeValue", [Value::I32(_), Value::Str(_)]) => {
                        return values(vec![Value::Str(String::new())])
                    }
                    _ => {}
                }
            }
        }
        Err((
            UNKNOWN,
            "method or arguments are not supported by this accessible object",
        ))
    }

    fn property(
        &self,
        node: &Node,
        interface: &str,
        property: &str,
    ) -> Result<Value, (&'static str, &'static str)> {
        if property == "version" && node.interfaces().iter().any(|i| i == interface) {
            return Ok(Value::U32(1));
        }
        if interface == ACCESSIBLE {
            return Ok(match property {
                "Name" => Value::Str(node.label.clone()),
                "Description" => Value::Str(description(node)),
                "Parent" => self.parent_of(node),
                "ChildCount" => Value::I32(node.children.len() as i32),
                "Locale" | "HelpText" => Value::Str(String::new()),
                "AccessibleId" => Value::Str(
                    node.control
                        .as_ref()
                        .and_then(|control| control.control_id.clone())
                        .unwrap_or_else(|| node.path.clone()),
                ),
                "version" => Value::U32(1),
                _ => {
                    return Err((
                        "org.freedesktop.DBus.Error.UnknownProperty",
                        "unknown accessible property",
                    ))
                }
            });
        }
        if interface == APPLICATION && node.path == ROOT {
            return Ok(match property {
                "ToolkitName" => Value::Str("SeedDesk".into()),
                "Version" => Value::Str(String::new()),
                "ToolkitVersion" => Value::Str(env!("CARGO_PKG_VERSION").into()),
                "AtspiVersion" => Value::Str("2.1".into()),
                "Id" => Value::I32(self.application_id),
                _ => {
                    return Err((
                        "org.freedesktop.DBus.Error.UnknownProperty",
                        "unknown application property",
                    ))
                }
            });
        }
        if interface == ACTION
            && node.interfaces().iter().any(|i| i == ACTION)
            && property == "NActions"
        {
            return Ok(Value::I32(node.control.as_ref().map_or(0, |c| {
                if c.interaction.enabled {
                    i32::from(c.interaction.supports_press) + i32::from(c.context_menu)
                } else {
                    0
                }
            })));
        }
        if interface == TEXT {
            if let Some(state) = node.control.as_ref().and_then(|c| c.owner) {
                return match property {
                    "CharacterCount" => Ok(Value::I32(state.characters)),
                    "CaretOffset" => Ok(Value::I32(state.caret.unwrap_or(-1))),
                    _ => Err((
                        "org.freedesktop.DBus.Error.UnknownProperty",
                        "unknown text property",
                    )),
                };
            }
            if let Some((content, selection)) = node.control.as_ref().and_then(text) {
                match property {
                    "CharacterCount" => return Ok(Value::I32(content.chars().count() as i32)),
                    "CaretOffset" => {
                        return Ok(Value::I32(
                            selection.map_or(-1, |s| char_offset(content, s.cursor)),
                        ))
                    }
                    _ => {}
                }
            }
        }
        if interface == VALUE {
            if let Some(range) = node.control.as_ref().and_then(|c| c.range) {
                return Ok(match property {
                    "CurrentValue" => Value::Double(range.current),
                    "MinimumValue" => Value::Double(range.minimum),
                    "MaximumValue" => Value::Double(range.maximum),
                    "MinimumIncrement" => Value::Double(range.increment),
                    "Text" => Value::Str(node.label.clone()),
                    _ => {
                        return Err((
                            "org.freedesktop.DBus.Error.UnknownProperty",
                            "unknown value property",
                        ))
                    }
                });
            }
        }
        Err((
            "org.freedesktop.DBus.Error.UnknownProperty",
            "property or interface is not supported",
        ))
    }
}

enum Answer {
    Values(Vec<Value>),
    Action(Target, Action),
    TextAction(Target, u64, Action),
    Query(Target, TextQuery),
}
fn values(values: Vec<Value>) -> Result<Answer, (&'static str, &'static str)> {
    Ok(Answer::Values(values))
}
fn operation(node: &Node, action: Action) -> Result<Answer, (&'static str, &'static str)> {
    if let Some(target) = node.target() {
        let enabled = node.control.as_ref().is_some_and(|c| c.interaction.enabled);
        let supported = node.control.as_ref().is_some_and(|c| match &action {
            Action::Press => c.interaction.supports_press,
            Action::ShowContextMenu => c.context_menu,
            Action::Caret(_) | Action::Selection(_, _) if c.owner.is_some() => {
                c.interaction.focused == Some(true)
            }
            Action::Focus => is_text_entry_role(&c.role),
            Action::Value(value) => c.range.is_some_and(|range| range.accepts(*value)),
            _ => {
                c.interaction.focused == Some(true)
                    && ((c.editable && text(c).is_some())
                        || c.owner.is_some_and(|state| state.editable))
            }
        });
        if enabled && supported {
            if let Some(state) = node.control.as_ref().and_then(|control| control.owner) {
                if matches!(
                    action,
                    Action::Caret(_)
                        | Action::Selection(_, _)
                        | Action::Replace(_)
                        | Action::Insert(_, _)
                        | Action::Delete(_, _)
                ) {
                    return Ok(Answer::TextAction(target, state.revision, action));
                }
            }
            return Ok(Answer::Action(target, action));
        }
    }
    values(vec![Value::Bool(false)])
}
fn description(node: &Node) -> String {
    if node.complete {
        String::new()
    } else {
        "Only the controls described by this view are available.".into()
    }
}
fn strings(items: Vec<String>) -> Value {
    array("s", items.into_iter().map(Value::Str).collect())
}
fn array(element: &str, items: Vec<Value>) -> Value {
    Value::Array {
        element: element.into(),
        items,
    }
}
pub fn reference(name: &str, path: &str) -> Value {
    Value::Struct(vec![
        Value::Str(name.into()),
        Value::ObjectPath(path.into()),
    ])
}
fn state_value(states: [u32; 2]) -> Value {
    array("u", states.into_iter().map(Value::U32).collect())
}
fn bit(states: [u32; 2], index: u32) -> bool {
    states[index as usize / 32] & (1 << (index % 32)) != 0
}
fn set_bit(states: &mut [u32; 2], index: u32) {
    states[index as usize / 32] |= 1 << (index % 32);
}
fn clear_bit(states: &mut [u32; 2], index: u32) {
    states[index as usize / 32] &= !(1 << (index % 32));
}
const STATE_NAMES: &[(u32, &str)] = &[
    (STATE_ACTIVE, "active"),
    (STATE_EDITABLE, "editable"),
    (STATE_EXPANDABLE, "expandable"),
    (STATE_FOCUSABLE, "focusable"),
    (STATE_SELECTABLE, "selectable"),
    (STATE_CHECKABLE, "checkable"),
    (STATE_CHECKED, "checked"),
    (STATE_ENABLED, "enabled"),
    (STATE_EXPANDED, "expanded"),
    (STATE_FOCUSED, "focused"),
    (STATE_SENSITIVE, "sensitive"),
    (STATE_SELECTED, "selected"),
    (STATE_SHOWING, "showing"),
    (STATE_VISIBLE, "visible"),
];
fn states(state: Interaction, frame: bool) -> [u32; 2] {
    let mut value = [0, 0];
    for (index, present) in [
        (STATE_VISIBLE, true),
        (STATE_SHOWING, true),
        (STATE_ENABLED, frame || state.enabled),
        (STATE_SENSITIVE, frame || state.enabled),
        (
            STATE_FOCUSABLE,
            state.interactive && state.focused.is_some(),
        ),
        (STATE_FOCUSED, state.focused == Some(true)),
        (STATE_ACTIVE, frame && state.focused == Some(true)),
        (STATE_CHECKED, state.checked == Some(true)),
        (STATE_SELECTED, state.selected == Some(true)),
        (STATE_EXPANDED, state.expanded == Some(true)),
        (STATE_EXPANDABLE, state.expanded.is_some()),
        (STATE_SELECTABLE, state.selected.is_some()),
        (STATE_CHECKABLE, state.checked.is_some()),
    ] {
        if present {
            set_bit(&mut value, index);
        }
    }
    value
}
fn extents(node: &Node) -> [i32; 4] {
    if let Some(control) = &node.control {
        let mut boxes = control.region.spans.iter().map(|span| &span.rectangle);
        if let Some(first) = boxes.next() {
            let (mut x, mut y, mut right, mut bottom) = (
                first.x,
                first.y,
                first.x.saturating_add(first.width),
                first.y.saturating_add(first.height),
            );
            for r in boxes {
                x = x.min(r.x);
                y = y.min(r.y);
                right = right.max(r.x.saturating_add(r.width));
                bottom = bottom.max(r.y.saturating_add(r.height));
            }
            return [
                x / 1024,
                y / 1024,
                right.saturating_sub(x) / 1024,
                bottom.saturating_sub(y) / 1024,
            ];
        }
    }
    [0, 0, node.size.0, node.size.1]
}
fn contains(region: &Region, x: f64, y: f64) -> bool {
    region.spans.iter().any(|span| {
        let r = &span.rectangle;
        span.coverage > 0
            && x * 1024.0 >= f64::from(r.x)
            && y * 1024.0 >= f64::from(r.y)
            && x * 1024.0 < f64::from(r.x) + f64::from(r.width)
            && y * 1024.0 < f64::from(r.y) + f64::from(r.height)
    })
}
fn char_offset(text: &str, byte: usize) -> i32 {
    text.char_indices().take_while(|(at, _)| *at < byte).count() as i32
}
fn signal(path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
    Message::signal(path, interface, member, body)
}
fn event_body(detail: &str, first: i32, second: i32, value: Value) -> Vec<Value> {
    vec![
        Value::Str(detail.into()),
        Value::I32(first),
        Value::I32(second),
        Value::Variant(Box::new(value)),
        Value::empty_options(),
    ]
}
fn object_event(
    path: &str,
    member: &str,
    detail: &str,
    first: i32,
    second: i32,
    value: Value,
) -> Message {
    signal(
        path,
        "org.a11y.atspi.Event.Object",
        member,
        event_body(detail, first, second, value),
    )
}
/// The level a `heading-1` … `heading-6` role names: a heading's place in
/// its window's outline, the window or page title being the first. A plain
/// `heading` names none.
fn heading_level(role: &str) -> Option<u8> {
    let level: u8 = role.strip_prefix("heading-")?.parse().ok()?;
    (1..=6).contains(&level).then_some(level)
}

fn role(role: &str) -> (u32, &'static str) {
    match role {
        "window" => (23, "frame"),
        "dialog" => (16, "dialog"),
        "button" | "window_control" | "breadcrumb" | "swatch" => (43, "push button"),
        "checkbox" | "check-box" => (7, "check box"),
        "switch" => (62, "toggle button"),
        "radio-button" | "radio_button" | "radio" => (44, "radio button"),
        "radio_group" => (99, "grouping"),
        "tab" => (37, "page tab"),
        "tabs" | "tab-list" => (38, "page tab list"),
        "text-field" | "text_field" | "field" | "textbox" => (79, "entry"),
        "password-field" | "password" => (40, "password text"),
        "combobox" => (11, "combo box"),
        "menu" => (33, "menu"),
        "menu-bar" | "menubar" => (34, "menu bar"),
        "menu-item" | "menuitem" | "menu item" => (35, "menu item"),
        "slider" => (51, "slider"),
        "scrollbar" => (48, "scroll bar"),
        "scroll-view" => (49, "scroll pane"),
        "toolbar" | "tool-bar" => (63, "tool bar"),
        "label" | "note" => (29, "label"),
        "text" | "text-box" | "text-area" => (61, "text"),
        "heading" | "group-heading" | "title" => (83, "heading"),
        role if heading_level(role).is_some() => (83, "heading"),
        "header" => (71, "header"),
        "section" => (85, "section"),
        "form" => (87, "form"),
        "document" => (82, "document frame"),
        "article" => (109, "article"),
        "banner" => (102, "info bar"),
        "warning" => (2, "alert"),
        "list" => (31, "list"),
        "row" | "list-item" | "list item" | "file" | "folder" => (32, "list item"),
        "table" => (55, "table"),
        "cell" => (56, "table cell"),
        "column-header" => (57, "table column header"),
        "tree" => (65, "tree"),
        "tree-item" => (32, "list item"),
        "status-line" | "status-bar" | "status" => (54, "status bar"),
        "progress" | "progress-bar" => (42, "progress bar"),
        "meter" | "meter-bar" | "signal-meter" => (103, "level bar"),
        "picture" | "image" => (27, "image"),
        "terminal" => (60, "terminal"),
        "chart" | "plot" => (80, "chart"),
        "canvas" => (6, "canvas"),
        "split-pane" => (53, "split pane"),
        "separator" => (50, "separator"),
        "tooltip" => (64, "tool tip"),
        "number-field" => (52, "spin button"),
        "date-picker" => (5, "calendar"),
        "link" => (88, "link"),
        "panel" | "viewport" | "page" | "group" | "editor" | "popover" | "sidebar" | "content"
        | "navigation" | "search" | "table-header" => (39, "panel"),
        // The desktop shell's own names for the same kinds of control.
        "menu_item" => (35, "menu item"),
        "list_item" => (32, "list item"),
        "checkbox_row" => (7, "check box"),
        "window_button" | "pinned_program_button" => (43, "push button"),
        "desktop_item" => (13, "desktop icon"),
        "notification" => (101, "notification"),
        "overlay" | "bar" | "label_group" | "background" | "output" | "launch_frame" => {
            (39, "panel")
        }
        "grid" => (55, "table"),
        "stepper" => (52, "spin button"),
        _ => (67, "unknown"),
    }
}

fn valid_updates(id: &str, before: TextState, after: TextState, updates: &[TextUpdate]) -> bool {
    if after.revision < before.revision {
        return false;
    }
    let (mut revision, mut count) = (before.revision, before.characters);
    for update in updates.iter().filter(|update| update.control_id == id) {
        if update.revision <= revision {
            continue;
        }
        if update.before_revision != revision || update.revision > after.revision {
            return false;
        }
        for change in &update.changes {
            let (offset, text, insert) = match change {
                TextChange::Insert { offset, text } => (*offset, text, true),
                TextChange::Delete { offset, text } => (*offset, text, false),
            };
            let Ok(length) = i32::try_from(text.chars().count()) else {
                return false;
            };
            if text.contains('\0')
                || offset < 0
                || offset > count
                || !insert && length > count - offset
            {
                return false;
            }
            let Some(next) = (if insert {
                count.checked_add(length)
            } else {
                count.checked_sub(length)
            }) else {
                return false;
            };
            count = next;
        }
        revision = update.revision;
    }
    revision == after.revision && count == after.characters
}

fn owner_events(
    path: &str,
    id: Option<&str>,
    before: Option<TextState>,
    after: Option<TextState>,
    updates: &[TextUpdate],
    events: &mut Vec<Message>,
) {
    let (Some(id), Some(before), Some(after)) = (id, before, after) else {
        return;
    };
    let mut revision = before.revision;
    let mut count = before.characters;
    let mut edits = Vec::new();
    for update in updates.iter().filter(|update| update.control_id == id) {
        if update.revision <= revision {
            continue;
        }
        if update.before_revision != revision || update.revision > after.revision {
            break;
        }
        let mut valid = true;
        for change in &update.changes {
            let (offset, text, insert) = match change {
                TextChange::Insert { offset, text } => (*offset, text, true),
                TextChange::Delete { offset, text } => (*offset, text, false),
            };
            let Ok(length) = i32::try_from(text.chars().count()) else {
                valid = false;
                break;
            };
            if offset < 0 || offset > count || !insert && length > count - offset {
                valid = false;
                break;
            }
            let Some(next) = (if insert {
                count.checked_add(length)
            } else {
                count.checked_sub(length)
            }) else {
                valid = false;
                break;
            };
            count = next;
            edits.push(object_event(
                path,
                "TextChanged",
                if insert { "insert" } else { "delete" },
                offset,
                length,
                Value::Str(text.clone()),
            ));
        }
        if !valid {
            break;
        }
        revision = update.revision;
    }
    if revision == after.revision && count == after.characters {
        events.extend(edits);
    } else if before.revision != after.revision {
        // Producer failed to supply a continuous delta; signal VisibleDataChanged rather than
        // inventing text edits.
        events.push(object_event(
            path,
            "VisibleDataChanged",
            "",
            0,
            0,
            Value::I32(0),
        ));
    }
    if before.caret != after.caret {
        events.push(object_event(
            path,
            "TextCaretMoved",
            "",
            after.caret.unwrap_or(-1),
            0,
            Value::I32(0),
        ));
    }
    if before.selection != after.selection {
        events.push(object_event(
            path,
            "TextSelectionChanged",
            "",
            0,
            0,
            Value::I32(0),
        ));
    }
}

fn owner_answer(
    node: &Node,
    state: TextState,
    member: &str,
    body: &[Value],
) -> Result<Answer, (&'static str, &'static str)> {
    let count = state.characters;
    let offset = |v: i32| (0..=count).contains(&v);
    let range = |a: i32, b: i32| offset(a) && b >= a && b <= count;
    let kind = match (member, body) {
        ("GetText", [Value::I32(start), Value::I32(end)])
            if range(*start, if *end == -1 { count } else { *end }) =>
        {
            TextQueryKind::Range {
                start: *start,
                end: if *end == -1 { count } else { *end },
            }
        }
        ("GetCharacterAtOffset", [Value::I32(at)]) if *at >= 0 && *at < count => {
            TextQueryKind::Character { offset: *at }
        }
        ("GetStringAtOffset" | "GetTextAtOffset", [Value::I32(at), Value::U32(granularity)])
            if offset(*at) && *granularity <= if member == "GetTextAtOffset" { 6 } else { 4 } =>
        {
            TextQueryKind::StringAtOffset {
                offset: *at,
                granularity: *granularity,
                legacy: member == "GetTextAtOffset",
            }
        }
        ("GetCharacterExtents", [Value::I32(at), Value::U32(1)]) if offset(*at) => {
            TextQueryKind::CharacterExtents { offset: *at }
        }
        ("GetRangeExtents", [Value::I32(start), Value::I32(end), Value::U32(1)])
            if range(*start, *end) =>
        {
            TextQueryKind::RangeExtents {
                start: *start,
                end: *end,
            }
        }
        ("GetOffsetAtPoint", [Value::I32(x), Value::I32(y), Value::U32(1)]) => {
            TextQueryKind::OffsetAtPoint { x: *x, y: *y }
        }
        ("GetCharacterExtents" | "GetRangeExtents" | "GetOffsetAtPoint", _) => {
            return Err((
                INVALID,
                "only valid window-relative text geometry queries are supported",
            ))
        }
        ("GetNSelections", []) => {
            return values(vec![Value::I32(i32::from(
                state.selection.is_some_and(|s| s.anchor != s.cursor),
            ))])
        }
        ("GetSelection", [Value::I32(0)])
            if state.selection.is_some_and(|s| s.anchor != s.cursor) =>
        {
            let s = state.selection.unwrap();
            return values(vec![
                Value::I32(s.anchor.min(s.cursor)),
                Value::I32(s.anchor.max(s.cursor)),
            ]);
        }
        ("SetCaretOffset", [Value::I32(at)]) if offset(*at) => {
            return operation(node, Action::Caret(*at))
        }
        ("AddSelection", [Value::I32(a), Value::I32(b)])
        | ("SetSelection", [Value::I32(0), Value::I32(a), Value::I32(b)])
            if range(*a, *b) =>
        {
            return operation(node, Action::Selection(*a, *b))
        }
        ("RemoveSelection", [Value::I32(0)]) if state.selection.is_some() => {
            return operation(node, Action::Caret(state.caret.unwrap_or(0)))
        }
        ("GetDefaultAttributes" | "GetDefaultAttributeSet", []) => {
            return values(vec![Value::pairs([])])
        }
        ("GetAttributes", [Value::I32(at)])
        | ("GetAttributeRun", [Value::I32(at), Value::Bool(_)])
            if offset(*at) =>
        {
            return values(vec![Value::pairs([]), Value::I32(0), Value::I32(count)])
        }
        ("GetAttributeValue", [Value::I32(at), Value::Str(_)]) if offset(*at) => {
            return values(vec![Value::Str(String::new())])
        }
        _ => return Err((INVALID, "invalid or unsupported text query")),
    };
    Ok(Answer::Query(
        node.target()
            .ok_or((UNKNOWN, "text has no current owner"))?,
        TextQuery {
            revision: state.revision,
            kind,
        },
    ))
}

fn owner_edit(
    node: &Node,
    state: TextState,
    member: &str,
    body: &[Value],
) -> Result<Answer, (&'static str, &'static str)> {
    match (member, body) {
        ("SetTextContents", [Value::Str(text)]) => operation(node, Action::Replace(text.clone())),
        ("InsertText", [Value::I32(at), Value::Str(text), Value::I32(length)])
            if (0..=state.characters).contains(at) && *length >= 0 =>
        {
            let end = *length as usize;
            if !text.is_char_boundary(end) {
                return Err((
                    INVALID,
                    "insert byte length is outside text or splits a UTF-8 character",
                ));
            }
            operation(node, Action::Insert(*at, text[..end].into()))
        }
        ("DeleteText", [Value::I32(start), Value::I32(end)])
            if *start >= 0 && *end >= *start && *end <= state.characters =>
        {
            operation(node, Action::Delete(*start, *end))
        }
        ("CutText" | "PasteText", _) => values(vec![Value::Bool(false)]),
        _ => Err((INVALID, "invalid editable text query")),
    }
}
