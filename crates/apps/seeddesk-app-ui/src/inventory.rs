//! Bounded semantic forests built from an app's explicit control layout; never pixel-samples or
//! interprets viewport content.
//! Joins hierarchies onto the existing wire schema while preserving older app-owned point types'
//! compiler-stamped source locations.

use std::cell::Cell;
use std::collections::BTreeMap;

thread_local! { static SEMANTIC: Cell<bool> = const { Cell::new(false) }; }

/// Runs `collect` in synchronous thread-local accessibility mode, bypassing diagnostic prefix,
/// payload, and probe budgets without changing global state or the wire schema.
/// Nested diagnostic requests on other threads keep their ordinary bounds.
pub fn semantic<T>(collect: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SEMANTIC.set(self.0);
        }
    }
    let _restore = Restore(SEMANTIC.replace(true));
    collect()
}
pub fn is_semantic() -> bool {
    SEMANTIC.get()
}

use serde::{Deserialize, Serialize};

const MAX_NODES: usize = 128;
const MAX_BYTES: usize = 256 * 1024;
const MAX_SPANS: usize = 4096;
const MAX_PROBES: usize = 4096;
pub const MAX_CONTROL_ID_BYTES: usize = seeddesk_ui::inventory_identity::MAX_BYTES;
pub const MAX_VALUE_BYTES: usize = seeddesk_ui::inventory_text::MAX_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextSelection {
    pub anchor: usize,
    pub cursor: usize,
}

/// The accepted content of one provider-owned location, independent of its editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentState {
    Pending,
    Ready,
    Failed,
}

pub use seeddesk_app_storage::owned_work::{WorkSnapshot, WorkState};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModalState {
    pub identity: String,
    pub title: String,
}

/// Optional provider facts. Secret content must never be published.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Value {
    Resource {
        namespace: String,
        identity: String,
        incarnation: String,
        complete: bool,
    },
    Scope {
        complete: bool,
        #[serde(deserialize_with = "Option::deserialize")]
        modal: Option<ModalState>,
        #[serde(deserialize_with = "Option::deserialize")]
        work: Option<WorkSnapshot>,
    },
    Location {
        address: String,
        complete: bool,
        state: ContentState,
    },
    Text {
        text: String,
        complete: bool,
        selection: Option<TextSelection>,
    },
}

impl Value {
    /// Exact public model identity for a row, or explicit unknown. This is
    /// observation data, never permission to modify or retire that resource.
    pub fn resource(namespace: &str, identity: &str, incarnation: &str) -> Self {
        let complete = !namespace.is_empty()
            && namespace.len() <= 64
            && namespace.as_bytes()[0].is_ascii_lowercase()
            && namespace.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-".contains(&byte)
            })
            && !identity.is_empty()
            && !identity.chars().any(char::is_control)
            && !incarnation.is_empty()
            && incarnation.len() <= 128
            && !incarnation.chars().any(char::is_control)
            && namespace.len() + identity.len() + incarnation.len() <= MAX_VALUE_BYTES;
        Self::Resource {
            namespace: if complete {
                namespace.to_owned()
            } else {
                String::new()
            },
            identity: if complete {
                identity.to_owned()
            } else {
                String::new()
            },
            incarnation: if complete {
                incarnation.to_owned()
            } else {
                String::new()
            },
            complete,
        }
    }

    /// A bounded owner snapshot, including explicit absence. A hidden or
    /// unrepresentable modal never becomes an invented empty snapshot.
    pub fn scope(modal: Option<ModalState>, work: Option<WorkSnapshot>) -> Self {
        let complete = modal.as_ref().is_none_or(|modal| {
            !modal.identity.is_empty()
                && modal.identity.len() <= MAX_CONTROL_ID_BYTES
                && !modal.identity.chars().any(char::is_control)
                && !modal.title.is_empty()
                && modal.title.chars().count() <= 96
        });
        Self::Scope {
            complete,
            modal: complete.then_some(modal).flatten(),
            work: complete.then_some(work).flatten(),
        }
    }

    /// A full non-secret address, or an explicit incomplete observation.
    pub fn location(address: &str, state: ContentState) -> Self {
        Self::Location {
            address: if address.len() <= MAX_VALUE_BYTES {
                address.to_owned()
            } else {
                String::new()
            },
            complete: !address.is_empty() && address.len() <= MAX_VALUE_BYTES,
            state,
        }
    }

    pub fn text(text: &str, selection: Option<TextSelection>) -> Self {
        if text.len() > MAX_VALUE_BYTES {
            return Self::Text {
                text: String::new(),
                complete: false,
                selection: None,
            };
        }
        Self::Text {
            text: text.to_owned(),
            complete: true,
            selection,
        }
    }
}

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

impl Interaction {
    pub fn enabled(&mut self, enabled: bool) {
        self.enabled = self.interactive && enabled;
        self.supports_press = self.enabled;
    }
}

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

impl Region {
    pub fn is_rect(&self, x: i32, y: i32, width: i32, height: i32) -> bool {
        self.is_device_rect(x, y, width, height, 1)
    }

    pub fn is_device_rect(&self, x: i32, y: i32, width: i32, height: i32, scale: i32) -> bool {
        let convert = |value: i32| value.saturating_mul(1024) / scale.max(1);
        self.spans.len() == 1
            && self.spans[0].rectangle
                == Rectangle {
                    x: convert(x),
                    y: convert(y),
                    width: convert(width),
                    height: convert(height),
                }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub build_id: String,
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub purpose: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PointNode {
    pub label: String,
    pub role: String,
    pub interactive: bool,
    pub sources: Vec<Source>,
    pub region: Region,
}

impl PointNode {
    /// Defaults preserve the point provider's input fact, including disabled
    /// buttons. State that only the app knows is supplied by its caller.
    pub fn interaction(&self) -> Interaction {
        Interaction {
            interactive: self.interactive
                || matches!(
                    self.role.as_str(),
                    "button"
                        | "checkbox"
                        | "tab"
                        | "text-field"
                        | "text_field"
                        | "password-field"
                        | "combobox"
                        | "menu-item"
                        | "slider"
                        | "switch"
                        | "swatch"
                        | "scrollbar"
                ),
            enabled: self.interactive,
            supports_press: self.interactive,
            ..Interaction::default()
        }
    }

    pub fn is_rect(&self, x: i32, y: i32, width: i32, height: i32) -> bool {
        self.region.is_rect(x, y, width, height)
    }

    pub fn is_device_rect(&self, x: i32, y: i32, width: i32, height: i32, scale: i32) -> bool {
        self.region.is_device_rect(x, y, width, height, scale)
    }
}

#[derive(Deserialize)]
struct PointAnswer {
    nodes: Vec<PointNode>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Node {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    pub parent: Option<usize>,
    pub label: String,
    pub role: String,
    pub interaction: Interaction,
    pub sources: Vec<Source>,
    pub region: Region,
}

impl Node {
    pub fn is_rect(&self, x: i32, y: i32, width: i32, height: i32) -> bool {
        self.region.is_rect(x, y, width, height)
    }

    pub fn is_device_rect(&self, x: i32, y: i32, width: i32, height: i32, scale: i32) -> bool {
        self.region.is_device_rect(x, y, width, height, scale)
    }
}

#[derive(Debug, Serialize)]
pub struct Inventory {
    #[serde(skip)]
    available: bool,
    pub build_id: String,
    pub nodes_total: Option<usize>,
    pub nodes_complete: bool,
    pub nodes: Vec<Node>,
}

impl Inventory {
    /// False means no layout probe answered at all. Providers use the wire's
    /// unavailable reply for that case, keeping it distinct from truncation.
    pub fn is_available(&self) -> bool {
        self.available
    }

    /// Attach an actual plain-text editor observation to a collected field.
    /// IDs are unique within this provider; secret editors omit their value.
    pub fn observe_text(
        &mut self,
        index: usize,
        control_id: &str,
        text: &str,
        selection: Option<TextSelection>,
        secret: bool,
    ) -> bool {
        if control_id.is_empty()
            || control_id.len() > MAX_CONTROL_ID_BYTES
            || control_id.chars().any(char::is_control)
            || self.nodes.iter().enumerate().any(|(other, node)| {
                other != index && node.control_id.as_deref() == Some(control_id)
            })
            || selection.is_some_and(|selection| {
                !text.is_char_boundary(selection.anchor) || !text.is_char_boundary(selection.cursor)
            })
        {
            return false;
        }
        let Some(node) = self.nodes.get_mut(index) else {
            return false;
        };
        if !matches!(node.role.as_str(), "text-field" | "text_field") {
            return false;
        }
        node.control_id = Some(control_id.to_owned());
        node.value = (!secret).then(|| Value::text(text, selection));
        self.bound();
        true
    }

    /// Reapply the original payload bound after adding provider-owned facts.
    pub fn bound(&mut self) {
        if is_semantic() {
            self.nodes_complete = self.nodes_total == Some(self.nodes.len());
            return;
        }
        loop {
            self.nodes_complete = self.nodes_total == Some(self.nodes.len());
            if serde_json::to_vec(self)
                .expect("semantic inventory serialization")
                .len()
                <= MAX_BYTES
            {
                return;
            }
            if self.nodes.pop().is_none() {
                self.available = false;
                self.nodes_complete = false;
                self.nodes_total = None;
                return;
            }
        }
    }
}

/// Builds a forest from layout-derived representative points; a missing answer or exhausted work
/// budget makes the total unknown.
/// `leaf_roles` marks semantic boundaries (e.g. terminal viewports) whose inner character/pixel
/// details remain point-only.
pub fn collect<P: Serialize>(
    build_id: &str,
    max_nodes: u32,
    points: impl IntoIterator<Item = (f64, f64)>,
    mut inspect: impl FnMut(f64, f64) -> Option<P>,
    leaf_roles: &[&str],
    mut interaction: impl FnMut(&PointNode) -> Interaction,
) -> Inventory {
    let mut nodes = Vec::new();
    let mut identities = BTreeMap::new();
    let mut complete = true;
    let mut answered = false;
    let mut identity_bytes = 0usize;
    'probes: for (probe, (x, y)) in points.into_iter().enumerate() {
        if !is_semantic() && probe == MAX_PROBES {
            complete = false;
            break;
        }
        let answer = inspect(x, y).and_then(|answer| {
            serde_json::to_value(answer)
                .ok()
                .and_then(|value| serde_json::from_value::<PointAnswer>(value).ok())
        });
        let Some(answer) = answer else {
            complete = false;
            continue;
        };
        answered = true;
        let mut parent = None;
        for node in answer.nodes {
            let state = interaction(&node);
            let identity =
                serde_json::to_string(&(parent, &node.role, &node.sources, &node.region, state))
                    .expect("semantic node serialization");
            identity_bytes = identity_bytes.saturating_add(identity.len());
            if !is_semantic() && identity_bytes > MAX_BYTES * 8 {
                complete = false;
                break 'probes;
            }
            let index = *identities.entry(identity).or_insert_with(|| {
                let index = nodes.len();
                nodes.push(Node {
                    control_id: None,
                    value: None,
                    parent,
                    label: node.label.clone(),
                    role: node.role.clone(),
                    interaction: state,
                    sources: node.sources.clone(),
                    region: node.region.clone(),
                });
                index
            });
            parent = Some(index);
            if leaf_roles.contains(&node.role.as_str()) {
                break;
            }
        }
    }
    let total = (complete && answered).then_some(nodes.len());
    if !is_semantic() {
        nodes.truncate((max_nodes as usize).min(MAX_NODES));
    }
    let mut spans = 0;
    let keep = nodes
        .iter()
        .take_while(|node| {
            spans += node.region.spans.len();
            is_semantic() || spans <= MAX_SPANS
        })
        .count();
    nodes.truncate(keep);
    // click_ui uses the first span's center. Re-read that exact point so a
    // coordinate-dependent viewport label is stable and a control whose
    // center is covered by another control does not promise a usable press.
    for node in &mut nodes {
        if !node.interaction.supports_press {
            continue;
        }
        let Some(span) = node.region.spans.first() else {
            node.interaction.supports_press = false;
            continue;
        };
        let rect = &span.rectangle;
        let x = (f64::from(rect.x) + f64::from(rect.width) / 2.0) / 1024.0;
        let y = (f64::from(rect.y) + f64::from(rect.height) / 2.0) / 1024.0;
        let confirmed = inspect(x, y)
            .and_then(|answer| serde_json::to_value(answer).ok())
            .and_then(|value| serde_json::from_value::<PointAnswer>(value).ok())
            .and_then(|answer| {
                answer.nodes.into_iter().find(|candidate| {
                    candidate.interactive
                        && candidate.role == node.role
                        && candidate.sources == node.sources
                        && candidate.region == node.region
                })
            });
        if let Some(confirmed) = confirmed {
            node.label = confirmed.label;
        } else {
            node.interaction.supports_press = false;
        }
    }
    let mut answer = Inventory {
        available: answered,
        build_id: build_id.into(),
        nodes_total: total,
        nodes_complete: false,
        nodes,
    };
    answer.bound();
    answer
}

/// Whether a probe list already holds its overflow marker. Candidates after
/// this point cannot affect collection, so providers may stop computing them.
pub fn probes_full(points: &[(f64, f64)]) -> bool {
    !is_semantic() && points.len() > MAX_PROBES
}

/// Add the center of a nonempty visible layout box, clipped to its window.
/// Explicit rectangles, rather than arbitrary sampling, keep tiny controls
/// discoverable and enumeration independent of the window's pixel count.
pub fn probe(
    points: &mut Vec<(f64, f64)>,
    area: (i32, i32, i32, i32),
    window: (i32, i32, i32, i32),
) {
    // Retain one overflow marker: collect must report an unknown total rather
    // than silently accepting a prefix as the complete set of probes.
    if probes_full(points) {
        return;
    }
    let (x, y, w, h) = area;
    let (wx, wy, ww, wh) = window;
    let left = x.max(wx);
    let top = y.max(wy);
    let right = x.saturating_add(w).min(wx.saturating_add(ww));
    let bottom = y.saturating_add(h).min(wy.saturating_add(wh));
    if left < right && top < bottom {
        points.push((
            (f64::from(left) + f64::from(right)) / 2.0,
            (f64::from(top) + f64::from(bottom)) / 2.0,
        ));
    }
}

/// The most one message of a response carries, below the Wayland limit.
pub const MAX_PART_BYTES: usize = 3 * 1024;

/// Split at UTF-8 boundaries below the Wayland message limit. The final part
/// terminates the response; no partial answer is ever reported as complete.
pub fn send_parts(payload: &str, mut send: impl FnMut(&str, bool)) {
    let mut rest = payload;
    while rest.len() > MAX_PART_BYTES {
        let mut end = MAX_PART_BYTES;
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (part, tail) = rest.split_at(end);
        send(part, false);
        rest = tail;
    }
    send(rest, true);
}

/// What [`reply_inventory!`] can answer with: an [`Inventory`], which is
/// unavailable when no layout probe answered at all, or an optional answer
/// already encoded some other way, which is unavailable when there is none.
pub trait InventoryAnswer: Serialize {
    fn is_available(&self) -> bool;
}

impl InventoryAnswer for Inventory {
    fn is_available(&self) -> bool {
        self.available
    }
}

impl<T: Serialize> InventoryAnswer for Option<T> {
    fn is_available(&self) -> bool {
        self.is_some()
    }
}

/// Compose a shared control's inventory with its window's provider. Parent
/// references remain valid when duplicate geometry is replaced or the result
/// is truncated. Missing coverage stays unknown rather than becoming complete.
pub fn merge(
    base: impl InventoryAnswer,
    extra: Inventory,
    max_nodes: u32,
) -> Option<serde_json::Value> {
    let mut answer = if base.is_available() {
        serde_json::to_value(base).ok()?
    } else {
        serde_json::json!({"build_id":extra.build_id,"nodes":[],"nodes_total":null,"nodes_complete":false})
    };
    let extra = serde_json::to_value(extra).ok()?;
    let complete = answer["nodes_complete"].as_bool() == Some(true)
        && extra["nodes_complete"].as_bool() == Some(true);
    let nodes = answer["nodes"].as_array_mut()?;
    let mut remap = Vec::new();
    for node in extra["nodes"].as_array()? {
        let mut node = node.clone();
        let index = if let Some(i) = nodes
            .iter()
            .position(|old| old["region"] == node["region"] && old["role"] == node["role"])
        {
            node["parent"] = nodes[i]["parent"].clone();
            nodes[i] = node;
            i
        } else {
            node["parent"] = node["parent"]
                .as_u64()
                .and_then(|parent| remap.get(parent as usize).copied())
                .map_or(serde_json::Value::Null, |parent| serde_json::json!(parent));
            let i = nodes.len();
            nodes.push(node);
            i
        };
        remap.push(index);
    }
    let total = complete.then_some(nodes.len());
    if !is_semantic() {
        nodes.truncate((max_nodes as usize).min(MAX_NODES));
    }
    let mut spans = 0;
    let keep = nodes
        .iter()
        .take_while(|node| {
            spans += node["region"]["spans"].as_array().map_or(0, Vec::len);
            is_semantic() || spans <= MAX_SPANS
        })
        .count();
    nodes.truncate(keep);
    answer["nodes_total"] = serde_json::to_value(total).ok()?;
    loop {
        answer["nodes_complete"] =
            serde_json::json!(total == answer["nodes"].as_array().map(Vec::len));
        if is_semantic() || serde_json::to_vec(&answer).ok()?.len() <= MAX_BYTES {
            break;
        }
        answer["nodes"].as_array_mut()?.pop()?;
    }
    Some(answer)
}

/// Answers an inventory query in parts; implemented as a macro to keep app-owned generated protocol
/// types at the call site.
/// Unencodable answers emit the wire's unavailable reply and log to stderr.
#[macro_export]
macro_rules! reply_inventory {
    ($proxy:expr, $query:expr, $inventory:expr) => {{
        #[allow(unused_imports)]
        use $crate::inventory::InventoryAnswer as _;
        let inventory = $inventory;
        if !inventory.is_available() {
            $proxy.inventory_unavailable($query);
        } else {
            match serde_json::to_string(&inventory) {
                Ok(payload) => $crate::inventory::send_parts(&payload, |part, last| {
                    if last {
                        $proxy.inventory_result($query, part.to_owned());
                    } else {
                        $proxy.inventory_result_chunk($query, part.to_owned());
                    }
                }),
                Err(error) => {
                    eprintln!(
                        "{}: cannot encode the UI inventory: {error}",
                        env!("CARGO_PKG_NAME")
                    );
                    $proxy.inventory_unavailable($query);
                }
            }
        }
    }};
}

/// Answers a **Point at...** query; missing, unencodable, or oversized answers (for v1
/// single-message inspectors) all send the wire's unavailable reply so partial data is never
/// treated as complete.
/// Unencodable answers also log to stderr.
#[macro_export]
macro_rules! reply_inspection {
    ($proxy:expr, $query:expr, $payload:expr) => {{
        let proxy = $proxy;
        let query = $query;
        match $payload.map(|payload| serde_json::to_string(&payload)) {
            Some(Ok(payload))
                if proxy.version() >= 2 || payload.len() <= $crate::inventory::MAX_PART_BYTES =>
            {
                $crate::inventory::send_parts(&payload, |part, last| {
                    if last {
                        proxy.result(query, part.to_owned());
                    } else {
                        proxy.result_chunk(query, part.to_owned());
                    }
                });
            }
            Some(Err(error)) => {
                eprintln!(
                    "{}: cannot encode Point at... response: {error}",
                    env!("CARGO_PKG_NAME")
                );
                proxy.unavailable(query);
            }
            _ => proxy.unavailable(query),
        }
    }};
}

/// Use with an app's own rectangle type; no common geometry dependency is
/// needed by the older standalone applications.
#[macro_export]
macro_rules! inventory_probe {
    ($points:expr, $window:expr, $($area:expr),+ $(,)?) => { $( {
        let area = $area;
        let window = $window;
        $crate::inventory::probe($points, (area.x, area.y, area.width, area.height), (window.x, window.y, window.width, window.height));
    } )+ };
}

#[macro_export]
macro_rules! inventory_is_rect {
    ($node:expr, $area:expr) => {{
        let area = $area;
        $node.is_rect(area.x, area.y, area.width, area.height)
    }};
}

/// App test oracle: a promised press must be reconfirmable at exactly the
/// position click_ui uses, including the original compiler-derived sources.
#[macro_export]
macro_rules! assert_inventory_sources {
    ($inventory:expr, $inspect:expr) => {{
        let inventory = &$inventory;
        assert!(!inventory.nodes.is_empty(), "no semantic evidence");
        assert!(inventory.nodes.len() <= 128);
        assert_eq!(
            inventory.nodes_complete,
            inventory.nodes_total == Some(inventory.nodes.len())
        );
        for (index, node) in inventory.nodes.iter().enumerate() {
            assert!(node.parent.is_none_or(|parent| parent < index));
            assert!(!node.sources.is_empty(), "{} has no source", node.label);
            for source in &node.sources {
                // Shared-crate locations name the SeedDesk commit the app built against; app files
                // name the inventory's own build ID (one commit in-tree, two for asset-repository
                // apps).
                let build = if $crate::build_identity::in_shared_crate(&source.file) {
                    $crate::build_identity::shared_build_id()
                } else {
                    inventory.build_id.as_str()
                };
                assert_eq!(source.build_id, build, "{}", source.file);
                assert!(source.line > 0 && source.column > 0);
                // The compositor's rule, whichever checkout directory the
                // app's own files lie in: relative, ordinary components only.
                assert!(
                    source.file.bytes().all(|byte| byte.is_ascii_alphanumeric()
                        || matches!(byte, b'/' | b'_' | b'-' | b'.')),
                    "{}",
                    source.file
                );
                assert!(
                    !source
                        .file
                        .split('/')
                        .any(|part| matches!(part, "" | "." | "..")),
                    "{}",
                    source.file
                );
            }
            if !node.interaction.supports_press {
                continue;
            }
            assert!(node.interaction.enabled && node.interaction.interactive);
            let r = &node.region.spans[0].rectangle;
            let x = (f64::from(r.x) + f64::from(r.width) / 2.0) / 1024.0;
            let y = (f64::from(r.y) + f64::from(r.height) / 2.0) / 1024.0;
            let point = ($inspect)(x, y).expect("press point is inspectable");
            let point = serde_json::to_value(point).expect("point JSON");
            assert!(
                point["nodes"].as_array().unwrap().iter().any(|candidate| {
                    candidate["interactive"] == true
                        && candidate["label"] == node.label
                        && candidate["role"] == node.role
                        && candidate["sources"] == serde_json::to_value(&node.sources).unwrap()
                        && candidate["region"] == serde_json::to_value(&node.region).unwrap()
                }),
                "{} cannot be reconfirmed at its click point",
                node.label
            );
        }
    }};
}

#[cfg(test)]
mod tests {
    #[test]
    fn overflow_marker_is_retained_before_the_probe_list_is_full() {
        let mut points = Vec::new();
        for _ in 0..=super::MAX_PROBES {
            assert!(!super::probes_full(&points));
            super::probe(&mut points, (0, 0, 1, 1), (0, 0, 1, 1));
        }
        assert!(super::probes_full(&points));
        super::probe(&mut points, (0, 0, 1, 1), (0, 0, 1, 1));
        assert_eq!(points.len(), super::MAX_PROBES + 1);
    }

    use super::*;
    use serde_json::{json, Value};

    fn node(label: &str, x: i32, role: &str) -> Value {
        json!({"label":label,"role":role,"interactive":role == "button",
            "sources":[{"build_id":"revision","file":"apps/example/src/view.rs","line":12,"column":3,"purpose":"draw"}],
            "region":{"spans":[{"rectangle":{"x":x*1024,"y":0,"width":1024,"height":1024},"coverage":255}]}})
    }

    fn answer(x: f64, _: f64) -> Option<Value> {
        let mut root = node("Window", 0, "window");
        root["region"]["spans"][0]["rectangle"]["width"] = json!(1000 * 1024);
        Some(
            json!({"build_id":"revision","nodes":[root,node(&format!("Button {}",x as i32),x as i32,"button")]}),
        )
    }

    #[test]
    fn merged_shared_controls_replace_duplicate_geometry_and_remap_new_parents() {
        let base = collect(
            "revision",
            128,
            [(3.5, 0.5)],
            answer,
            &[],
            PointNode::interaction,
        );
        let extra = collect(
            "revision",
            128,
            [(3.5, 0.5), (4.5, 0.5)],
            |x, _| {
                let root = node("Toolbar", 20, "toolbar");
                Some(
                    json!({"nodes":[root,node(&format!("Command {}",x as i32),x as i32,"button")]}),
                )
            },
            &[],
            PointNode::interaction,
        );
        let merged = merge(base, extra, 128).unwrap();
        let nodes = merged["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 4);
        assert_eq!(nodes[1]["label"], "Command 3");
        assert_eq!(nodes[1]["parent"], 0);
        assert_eq!(nodes[2]["label"], "Toolbar");
        assert_eq!(nodes[3]["parent"], 2);
        assert_eq!(merged["nodes_total"], 4);
        assert_eq!(merged["nodes_complete"], true);
        let extra = collect(
            "revision",
            128,
            [(4.5, 0.5)],
            answer,
            &[],
            PointNode::interaction,
        );
        let short = merge(Some(merged), extra, 3).unwrap();
        assert_eq!(short["nodes"].as_array().unwrap().len(), 3);
        assert_eq!(short["nodes_total"], 4);
        assert_eq!(short["nodes_complete"], false);
        for (i, n) in short["nodes"].as_array().unwrap().iter().enumerate() {
            assert!(n["parent"].as_u64().is_none_or(|p| (p as usize) < i));
        }
    }

    #[test]
    fn collected_nodes_keep_the_point_providers_exact_geometry_matches() {
        let point: PointNode = serde_json::from_value(node("Button", 3, "button")).unwrap();
        let mut inventory = collect(
            "revision",
            128,
            [(3.5, 0.5)],
            |_, _| Some(json!({"nodes": [point]})),
            &[],
            PointNode::interaction,
        );
        let collected = &mut inventory.nodes[0];
        assert!(point.is_rect(3, 0, 1, 1));
        assert!(collected.is_rect(3, 0, 1, 1));
        assert!(point.is_device_rect(6, 0, 2, 2, 2));
        assert!(collected.is_device_rect(6, 0, 2, 2, 2));
        assert!(!point.is_rect(3, 0, 2, 1));
        assert!(!collected.is_rect(3, 0, 2, 1));
        // An exact first span is insufficient evidence for a rectangular control.
        collected
            .region
            .spans
            .push(collected.region.spans[0].clone());
        assert!(!collected.is_rect(3, 0, 1, 1));
        collected.region.spans.clear();
        assert!(!collected.is_rect(3, 0, 1, 1));
    }

    #[test]
    fn exact_total_and_parent_prefix_survive_node_limits() {
        for limit in [0, 1, 3, 128, 1000] {
            let inventory = collect(
                "revision",
                limit,
                (0..200).map(|x| (f64::from(x) + 0.5, 0.5)),
                answer,
                &[],
                PointNode::interaction,
            );
            assert_eq!(inventory.nodes_total, Some(201));
            assert!(!inventory.nodes_complete);
            assert_eq!(inventory.nodes.len(), (limit as usize).min(128));
            for (index, node) in inventory.nodes.iter().enumerate().skip(1) {
                assert_eq!(node.parent, Some(0), "node {index}");
            }
        }
    }

    #[test]
    fn unavailable_probes_and_the_work_bound_never_prove_absence() {
        let missing = collect::<Value>(
            "revision",
            128,
            [(0.5, 0.5)],
            |_, _| None,
            &[],
            PointNode::interaction,
        );
        assert_eq!(missing.nodes_total, None);
        assert!(!missing.nodes_complete);
        assert!(!missing.is_available());
        let bounded = collect(
            "revision",
            128,
            std::iter::repeat((0.5, 0.5)),
            answer,
            &[],
            PointNode::interaction,
        );
        assert_eq!(bounded.nodes_total, None);
        assert!(!bounded.nodes_complete);
        assert!(bounded.is_available());
        let empty = collect::<Value>(
            "revision",
            128,
            [],
            |_, _| None,
            &[],
            PointNode::interaction,
        );
        assert!(!empty.nodes_complete);
    }

    #[test]
    fn opaque_details_stay_out_of_inventory_and_source_locations_stay_exact() {
        let inventory = collect(
            "revision",
            128,
            [(0.5, 0.5)],
            |_, _| {
                Some(
                    json!({"nodes":[node("Terminal",0,"terminal"),node("SECRET TERMINAL CONTENT",0,"cell")]}),
                )
            },
            &["terminal"],
            PointNode::interaction,
        );
        assert!(inventory.nodes_complete);
        assert_eq!(inventory.nodes.len(), 1);
        assert_eq!(inventory.nodes[0].sources[0].line, 12);
        assert!(!serde_json::to_string(&inventory)
            .unwrap()
            .contains("SECRET"));
    }

    #[test]
    fn geometry_and_byte_bounds_truncate_without_dropping_parent_order() {
        let mut huge = node("Curve", 0, "curve");
        let span = huge["region"]["spans"][0].clone();
        huge["region"]["spans"] = json!(vec![span; MAX_SPANS + 1]);
        let inventory = collect(
            "revision",
            128,
            [(0.5, 0.5)],
            |_, _| Some(json!({"nodes":[node("Window",0,"window"),huge]})),
            &[],
            PointNode::interaction,
        );
        assert_eq!(inventory.nodes_total, Some(2));
        assert_eq!(inventory.nodes.len(), 1);
        assert!(!inventory.nodes_complete);
        assert!(serde_json::to_vec(&inventory).unwrap().len() <= MAX_BYTES);
    }

    #[test]
    fn the_encoded_byte_limit_truncates_an_otherwise_complete_small_forest() {
        let inventory = collect(
            "revision",
            128,
            (0..40).map(|x| (f64::from(x) + 0.5, 0.5)),
            |x, y| {
                let mut answer = answer(x, y)?;
                // A source location can be much larger than its label.
                answer["nodes"][1]["sources"][0]["file"] =
                    json!(format!("apps/example/{}/view.rs", "a".repeat(8192)));
                Some(answer)
            },
            &[],
            PointNode::interaction,
        );
        assert_eq!(inventory.nodes_total, Some(41));
        assert!(!inventory.nodes_complete);
        assert!(inventory.nodes.len() > 1 && inventory.nodes.len() < 41);
        assert!(serde_json::to_vec(&inventory).unwrap().len() <= MAX_BYTES);
        assert!(inventory
            .nodes
            .iter()
            .skip(1)
            .all(|node| node.parent == Some(0)));
    }

    #[test]
    fn a_covered_click_center_does_not_promise_a_press() {
        let inventory = collect(
            "revision",
            128,
            [(0.1, 0.5)],
            |x, _| {
                Some(
                    json!({"nodes":[node(if x < 0.2 {"Back"} else {"Occluding dialog"},0,if x < 0.2 {"button"} else {"dialog"})]}),
                )
            },
            &[],
            PointNode::interaction,
        );
        assert!(inventory.nodes[0].interaction.enabled);
        assert!(!inventory.nodes[0].interaction.supports_press);
    }

    #[test]
    fn producer_text_facts_refuse_bad_identity_secret_values_and_invalid_byte_offsets() {
        let mut inventory = collect(
            "revision",
            128,
            [(0.5, 0.5), (1.5, 0.5)],
            |x, _| Some(json!({"nodes": [node("Field", x as i32, "text-field")]})),
            &[],
            PointNode::interaction,
        );
        assert_eq!(inventory.nodes.len(), 2);
        let selection = Some(TextSelection {
            anchor: 5,
            cursor: 2,
        });
        assert!(inventory.observe_text(0, "first", "é文", selection, false));
        let wire = serde_json::to_value(&inventory).unwrap();
        assert_eq!(wire["nodes"][0]["value"]["text"], "é文");
        assert_eq!(wire["nodes"][0]["value"]["selection"]["cursor"], 2);
        assert!(!inventory.observe_text(1, "first", "other", None, false));
        assert!(!inventory.observe_text(1, "bad\n", "other", None, false));
        assert!(!inventory.observe_text(
            1,
            "second",
            "é",
            Some(TextSelection {
                anchor: 0,
                cursor: 1
            }),
            false,
        ));
        assert!(inventory.observe_text(0, "first", "secret", None, true));
        let wire = serde_json::to_string(&inventory).unwrap();
        assert!(!wire.contains("secret"));
        assert!(inventory.nodes[0].value.is_none());
        inventory.nodes[1].role = "password-field".to_owned();
        assert!(!inventory.observe_text(1, "second", "secret", None, false));
    }

    #[test]
    fn attaching_text_rebounds_the_actual_serialized_inventory() {
        let mut inventory = collect(
            "revision",
            128,
            (0..100).map(|x| (f64::from(x) + 0.5, 0.5)),
            |x, _| Some(json!({"nodes": [node("Field", x as i32, "text_field")]})),
            &[],
            PointNode::interaction,
        );
        assert!(inventory.nodes_complete);
        let count = inventory.nodes.len();
        for index in 0..count {
            inventory.observe_text(
                index,
                &format!("field-{index}"),
                &"x".repeat(4096),
                None,
                false,
            );
        }
        assert!(inventory.nodes.len() < count);
        assert_eq!(inventory.nodes_total, Some(count));
        assert!(!inventory.nodes_complete);
        assert!(serde_json::to_vec(&inventory).unwrap().len() <= MAX_BYTES);
        let oversized = super::Value::text(&"é".repeat(2049), None);
        assert_eq!(
            serde_json::to_value(oversized).unwrap(),
            json!({"kind": "text", "text": "", "complete": false, "selection": null})
        );
    }

    #[test]
    fn resource_values_preserve_full_identity_or_publish_explicit_unknown() {
        let value = super::Value::resource("device.attachment", "/hardware/é", "service-one:7");
        let wire = serde_json::to_value(&value).unwrap();
        assert_eq!(
            wire,
            json!({
                "kind": "resource", "namespace": "device.attachment", "identity": "/hardware/é",
                "incarnation": "service-one:7", "complete": true,
            })
        );
        assert_eq!(
            serde_json::from_value::<super::Value>(wire.clone()).unwrap(),
            value
        );
        for field in ["namespace", "identity", "incarnation", "complete"] {
            let mut missing = wire.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<super::Value>(missing).is_err());
        }
        for (namespace, identity, incarnation) in [
            ("Device", "hardware".to_owned(), "service:7".to_owned()),
            ("device", String::new(), "service:7".to_owned()),
            ("device", "é".repeat(2048), "service:7".to_owned()),
            ("device", "hardware".to_owned(), String::new()),
            ("device", "hardware".to_owned(), "x".repeat(129)),
            ("device", "hardware".to_owned(), "a\u{85}b".to_owned()),
        ] {
            let unknown = super::Value::resource(namespace, &identity, &incarnation);
            assert_eq!(
                serde_json::to_value(unknown).unwrap(),
                json!({
                    "kind": "resource", "namespace": "", "identity": "",
                    "incarnation": "", "complete": false,
                })
            );
        }
    }

    #[test]
    fn chunks_round_trip_unicode_with_one_final_part() {
        let payload = "é🦋".repeat(5000);
        let mut joined = String::new();
        let mut endings = 0;
        send_parts(&payload, |part, last| {
            assert!(part.len() <= 3 * 1024);
            assert_eq!(endings, 0);
            joined.push_str(part);
            endings += usize::from(last);
        });
        assert_eq!(endings, 1);
        assert_eq!(joined, payload);
    }

    struct Inspector {
        version: u32,
        heard: std::cell::RefCell<Vec<(u32, String, bool)>>,
    }
    impl Inspector {
        fn new(version: u32) -> Self {
            Self {
                version,
                heard: std::cell::RefCell::new(Vec::new()),
            }
        }
        fn version(&self) -> u32 {
            self.version
        }
        fn result(&self, query: u32, part: String) {
            self.heard.borrow_mut().push((query, part, true));
        }
        fn result_chunk(&self, query: u32, part: String) {
            self.heard.borrow_mut().push((query, part, false));
        }
        fn unavailable(&self, query: u32) {
            self.heard.borrow_mut().push((query, String::new(), true));
        }
        fn inventory_result(&self, query: u32, part: String) {
            self.result(query, part);
        }
        fn inventory_result_chunk(&self, query: u32, part: String) {
            self.result_chunk(query, part);
        }
        fn inventory_unavailable(&self, query: u32) {
            self.unavailable(query);
        }
    }

    #[test]
    fn an_inventory_already_encoded_some_other_way_is_answered_alike() {
        // A window whose pages each describe themselves as JSON of their own
        // answers with an optional value rather than an `Inventory`.
        let large = json!({"nodes": ["é".repeat(4000)]});
        let inspector = Inspector::new(2);
        crate::reply_inventory!(&inspector, 3, Some(&large));
        let heard = inspector.heard.borrow();
        assert!(heard.len() > 1, "a large inventory travels in parts");
        assert!(heard[..heard.len() - 1].iter().all(|(_, _, last)| !last));
        assert!(heard[heard.len() - 1].2, "and the last part ends it");
        assert_eq!(
            heard
                .iter()
                .map(|(_, part, _)| part.as_str())
                .collect::<String>(),
            large.to_string()
        );

        let none = Inspector::new(2);
        crate::reply_inventory!(&none, 4, None::<Value>);
        assert_eq!(*none.heard.borrow(), [(4, String::new(), true)]);
    }

    #[test]
    fn a_point_answer_is_sent_whole_or_said_to_be_unavailable() {
        let small = json!({"label": "Refresh"});
        let inspector = Inspector::new(1);
        crate::reply_inspection!(&inspector, 7, Some(&small));
        assert_eq!(
            *inspector.heard.borrow(),
            [(7, small.to_string(), true)],
            "an answer that fits one message reaches any edition"
        );

        let large = json!({"label": "é".repeat(4000)});
        let first = Inspector::new(1);
        crate::reply_inspection!(&first, 8, Some(&large));
        assert_eq!(
            *first.heard.borrow(),
            [(8, String::new(), true)],
            "the first edition takes one message, so it is told there is none"
        );
        let second = Inspector::new(2);
        crate::reply_inspection!(&second, 9, Some(&large));
        let heard = second.heard.borrow();
        assert!(heard.len() > 1);
        assert!(heard[..heard.len() - 1].iter().all(|(_, _, last)| !last));
        assert_eq!(
            heard
                .iter()
                .map(|(_, part, _)| part.as_str())
                .collect::<String>(),
            large.to_string()
        );

        let none = Inspector::new(2);
        crate::reply_inspection!(&none, 10, None::<Value>);
        assert_eq!(*none.heard.borrow(), [(10, String::new(), true)]);
    }

    /// An inventory of an app built from two commits, as an app of an app
    /// repository is: its own window, and a shared control whose location
    /// names `shared` as its build, or the app's own when `shared` is `None`.
    fn two_builds(shared: Option<&str>) -> Inventory {
        let own = format!("{}-repository", crate::build_identity::shared_build_id());
        let source = |build_id: &str, file: &str| Source {
            build_id: build_id.into(),
            file: file.into(),
            line: 3,
            column: 5,
            purpose: "draw".into(),
        };
        let node = |label: &str, parent: Option<usize>, source: Source| Node {
            control_id: None,
            value: None,
            parent,
            label: label.into(),
            role: "group".into(),
            interaction: Interaction::default(),
            sources: vec![source],
            region: Region { spans: Vec::new() },
        };
        let window = source(&own, "app-repositories/garden/example/src/view.rs");
        let field = source(
            shared.unwrap_or(own.as_str()),
            "crates/apps/seeddesk-app-example/src/field.rs",
        );
        Inventory {
            available: true,
            nodes_total: Some(2),
            nodes_complete: true,
            nodes: vec![
                node("Window", None, window),
                node("Address", Some(0), field),
            ],
            build_id: own,
        }
    }

    /// Exercises two-commit asset-repository apps (where app and shared controls carry distinct
    /// commits), catching oracle failures hidden by single-commit in-tree apps.
    #[test]
    fn a_shared_control_of_an_app_built_from_two_commits_names_seeddesks_build() {
        crate::assert_inventory_sources!(
            two_builds(Some(crate::build_identity::shared_build_id())),
            |_, _| None::<Value>
        );
    }

    #[test]
    #[should_panic(expected = "crates/apps/seeddesk-app-example/src/field.rs")]
    fn a_shared_control_naming_the_apps_own_build_is_refused() {
        crate::assert_inventory_sources!(two_builds(None), |_, _| None::<Value>);
    }
}
