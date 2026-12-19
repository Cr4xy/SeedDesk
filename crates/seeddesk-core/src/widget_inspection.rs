//! Bounded data shared by widget-inspection providers, the desktop picker,
//! and the Mutator draft item that receives a selection.
//!
//! A provider performs its own real hit test.  Geometry crosses the protocol
//! only so the desktop can highlight the answer and know when the pointer has
//! left it.  A region is therefore a bounded set of rectangular coverage
//! spans on SeedDesk's scene grid: ordinary controls need one span, while a
//! renderer may send scanline runs for a curve, a ring, or a projected 3D
//! object, including holes and disconnected pieces without a polygon winding
//! convention.

use std::{
    collections::BTreeSet,
    path::{Component, Path},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    desktop_protocol::{SceneRect, SCENE_UNITS_PER_PIXEL},
    model::Point,
};

/// Protocol changelog: v2 chunked messages (`result_chunk`/`picked_chunk`), v3 compositor-auth
/// window pick, v4 bounded inventory & canonical window, v7 `app_calls`, v8 fd passing, v9 whether
/// a press was the person's own.
pub const WIDGET_INSPECTOR_PROTOCOL_VERSION: u32 = 9;
pub const MAX_WIDGET_INSPECTION_BYTES: usize = 256 * 1024;

/// Wayland messages fail with TOOBIG and drop the connection past 4 KiB; leaves 1 KiB for headers
/// and padding.
pub const MAX_WIDGET_PAYLOAD_PART_BYTES: usize = 3 * 1024;

/// Splits text into Wayland-message parts (chunks before the terminating part; single-part matches
/// v1 peers).
/// Splits on UTF-8 boundaries; since a char is at most 4 bytes, parts are never empty and splitting
/// always progresses.
#[must_use]
pub fn widget_payload_parts(payload: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = payload;
    while rest.len() > MAX_WIDGET_PAYLOAD_PART_BYTES {
        let Some(cut) = (1..=MAX_WIDGET_PAYLOAD_PART_BYTES)
            .rev()
            .find(|at| rest.is_char_boundary(*at))
        else {
            break;
        };
        let (part, remainder) = rest.split_at(cut);
        parts.push(part);
        rest = remainder;
    }
    parts.push(rest);
    parts
}
pub const MAX_WIDGET_NODES: usize = 24;
pub const MAX_WIDGET_SOURCES_PER_NODE: usize = 4;
pub const MAX_WIDGET_REGION_SPANS: usize = 4096;
pub const MAX_WIDGET_LABEL_CHARS: usize = 96;
pub const MAX_WIDGET_ROLE_BYTES: usize = 48;
pub const MAX_WIDGET_SOURCE_PATH_BYTES: usize = 512;
pub const MAX_WIDGET_BUILD_ID_BYTES: usize = 128;
pub const MAX_WIDGET_APPLICATION_ID_BYTES: usize = 256;
/// An inventory is deliberately a diagnostic snapshot, not an unbounded
/// accessibility tree. A provider names the total it observed and sends no
/// more than this many nodes from it.
pub const MAX_WIDGET_INVENTORY_NODES: usize = 128;
/// The broker reports at most this many sources and nodes in one combined
/// response. Sources or nodes past either limit are omitted only while the
/// totals and completeness fields explicitly declare that truncation.
pub const MAX_UI_INVENTORY_SOURCES: usize = 256;
pub const MAX_UI_INVENTORY_NODES: usize = 512;
pub const UI_INVENTORY_SCHEMA: u32 = 1;
pub const MAX_WIDGET_CONTROL_ID_BYTES: usize = seeddesk_ui_contract::inventory_identity::MAX_BYTES;
pub const MAX_WIDGET_VALUE_BYTES: usize = seeddesk_ui_contract::inventory_text::MAX_BYTES;

/// Selection endpoints in the exact text value, measured in UTF-8 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetTextSelection {
    pub anchor: usize,
    pub cursor: usize,
}

/// The accepted content of one provider-owned location, independent of its editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetContentState {
    Pending,
    Ready,
    Failed,
}

/// State accepted by the UI for one actual admitted unit of work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetWorkState {
    Pending,
    Succeeded,
    Failed,
    NeedsInput,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetModalState {
    pub identity: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetWorkSnapshot {
    pub identity: String,
    pub state: WidgetWorkState,
}

/// Optional provider facts. Secret content must never be published.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WidgetValue {
    Resource {
        namespace: String,
        identity: String,
        incarnation: String,
        complete: bool,
    },
    Scope {
        complete: bool,
        #[serde(deserialize_with = "Option::deserialize")]
        modal: Option<WidgetModalState>,
        #[serde(deserialize_with = "Option::deserialize")]
        work: Option<WidgetWorkSnapshot>,
    },
    Location {
        address: String,
        complete: bool,
        state: WidgetContentState,
    },
    Text {
        text: String,
        complete: bool,
        #[serde(deserialize_with = "Option::deserialize")]
        selection: Option<WidgetTextSelection>,
    },
}

impl WidgetValue {
    #[must_use]
    pub fn text(text: &str, selection: Option<WidgetTextSelection>) -> Self {
        if text.len() > MAX_WIDGET_VALUE_BYTES {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetSourcePurpose {
    Definition,
    Draw,
    HitTest,
    Action,
}

impl WidgetSourcePurpose {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Definition => "definition",
            Self::Draw => "draw",
            Self::HitTest => "hit test",
            Self::Action => "action",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetSource {
    /// Executable revision whose compiler produced this location; stored per source because a
    /// hierarchy can mix generation-owned ancestors with descendants from an older preserved app.
    pub build_id: String,
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub purpose: WidgetSourcePurpose,
}

impl WidgetSource {
    #[must_use]
    pub fn at(
        build_id: &'static str,
        file: &'static str,
        line: u32,
        column: u32,
        purpose: WidgetSourcePurpose,
    ) -> Self {
        Self {
            build_id: build_id.to_owned(),
            file: file.to_owned(),
            line,
            column,
            purpose,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetSpan {
    pub rectangle: SceneRect,
    /// Span coverage from 1 (anti-aliased edge) to 255 (solid interior). V1 highlights any nonzero
    /// value; carried now for future soft outlines without changing the protocol.
    pub coverage: u8,
}

impl WidgetSpan {
    #[must_use]
    pub const fn logical(rectangle: crate::model::Rect) -> Self {
        Self {
            rectangle: SceneRect::from_logical(rectangle),
            coverage: u8::MAX,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetRegion {
    pub spans: Vec<WidgetSpan>,
}

impl WidgetRegion {
    #[must_use]
    pub fn logical(rectangle: crate::model::Rect) -> Self {
        Self {
            spans: vec![WidgetSpan::logical(rectangle)],
        }
    }

    #[must_use]
    pub fn contains(&self, point: Point) -> bool {
        self.spans
            .iter()
            .any(|span| span.coverage > 0 && span.rectangle.contains(point))
    }
}

/// One level in a containment chain, ordered outermost to innermost.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetNode {
    pub label: String,
    /// A short machine-readable kind such as `window`, `container`, `button`,
    /// `text_field`, or a renderer-specific kind such as `mesh`.
    pub role: String,
    pub interactive: bool,
    pub sources: Vec<WidgetSource>,
    pub region: WidgetRegion,
}

/// Provider-supplied interaction facts. Optional facets mean undeclared by the provider, never
/// `false`, avoiding an implicit accessibility promise.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetInteractionState {
    pub interactive: bool,
    pub enabled: bool,
    pub supports_press: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub focused: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub checked: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub selected: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub expanded: Option<bool>,
}

/// One node in a provider's bounded forest. Parents precede their children;
/// `None` marks a root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetInventoryNode {
    /// Stable within this provider window; presentation labels may change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<WidgetValue>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub parent: Option<usize>,
    pub label: String,
    pub role: String,
    pub interaction: WidgetInteractionState,
    pub sources: Vec<WidgetSource>,
    pub region: WidgetRegion,
}

/// Content-free state of one provider-owned authentication conversation.
/// Neither prompt text, response text, response length nor edit counts belong
/// here. The scope changes when its curtain or provider process is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetAuthenticationPhase {
    Inactive,
    Idle,
    Waiting,
    Prompt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetAuthenticationPrompt {
    pub serial: u64,
    pub masked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetAuthenticationResult {
    Accepted,
    Rejected,
    Cancelled,
    Faulted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetAuthenticationCompletion {
    pub attempt: u64,
    /// The last actual answer submitted in this attempt, when there was one.
    #[serde(deserialize_with = "Option::deserialize")]
    pub prompt: Option<u64>,
    pub result: WidgetAuthenticationResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetAuthentication {
    pub scope: String,
    pub phase: WidgetAuthenticationPhase,
    /// Completed explicit reset actions only; ordinary editing changes none.
    pub reset_sequence: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub attempt: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub prompt: Option<WidgetAuthenticationPrompt>,
    pub input_ready: bool,
    pub can_begin: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub completion: Option<WidgetAuthenticationCompletion>,
}

impl WidgetAuthentication {
    pub fn validate(&self) -> Result<()> {
        use WidgetAuthenticationPhase::*;
        if self.scope.len() != 32
            || !self
                .scope
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            || self.prompt.is_some_and(|prompt| prompt.serial == 0)
            || self.completion.is_some_and(|done| done.prompt == Some(0))
        {
            bail!("authentication observation has an invalid scope or prompt identity");
        }
        let shape = match self.phase {
            Inactive => {
                self.attempt.is_none()
                    && self.prompt.is_none()
                    && !self.input_ready
                    && !self.can_begin
            }
            Idle => {
                self.attempt.is_none()
                    && self.prompt.is_none()
                    && (!self.can_begin || self.input_ready)
            }
            Waiting => self.attempt.is_some() && self.prompt.is_none() && !self.can_begin,
            Prompt => self.attempt.is_some() && self.prompt.is_some() && !self.can_begin,
        };
        if !shape {
            bail!("authentication observation contradicts its conversation phase");
        }
        Ok(())
    }
}

/// One surface provider's response. `nodes_total` is absent only when a
/// bounded provider could not finish discovering how many nodes existed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetInventoryPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authentication: Option<WidgetAuthentication>,
    pub build_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub nodes_total: Option<usize>,
    pub nodes_complete: bool,
    pub nodes: Vec<WidgetInventoryNode>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum WidgetInventoryProviderReply {
    Provided { inventory: WidgetInventoryPayload },
    Unsupported,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetInventoryWindowReply {
    pub window: u64,
    pub reply: WidgetInventoryProviderReply,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiInventorySourceStatus {
    Complete,
    Truncated,
    Unsupported,
    Unavailable,
}

/// One generation-owned shell or canonical application-window source in the
/// trusted harness response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiInventorySource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authentication: Option<WidgetAuthentication>,
    pub application_id: String,
    #[serde(default)]
    pub window: Option<u64>,
    pub status: UiInventorySourceStatus,
    #[serde(deserialize_with = "Option::deserialize")]
    pub build_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub nodes_total: Option<usize>,
    pub nodes_complete: bool,
    pub nodes: Vec<WidgetInventoryNode>,
}

/// Bounded semantic snapshot for trusted diagnostic tooling (intentionally not an accessibility
/// tree): each source states whether its opt-in provider was complete, truncated, unavailable, or
/// unsupported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiInventory {
    pub schema: u32,
    /// The canonical desktop-state revision sampled while this result was
    /// assembled. It is evidence, not part of handle stability.
    pub sequence: u64,
    pub session_id: String,
    pub broker_build_id: String,
    pub desktop_build_id: String,
    /// SHA-256 over the semantic sources and their translated regions. It
    /// changes only when UI relevant to this inventory changes.
    pub ui_revision: String,
    pub sources_total: usize,
    pub sources_complete: bool,
    pub complete: bool,
    pub sources: Vec<UiInventorySource>,
}

impl UiInventory {
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.complete
    }
}

/// The portion an application supplies.  The broker supplies the immutable
/// application identity separately, so a client cannot impersonate another
/// application in a prompt attachment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetInspectionPayload {
    pub build_id: String,
    pub nodes: Vec<WidgetNode>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetInspection {
    pub application_id: String,
    pub build_id: String,
    /// Outermost nodes supplied by desktop generation rather than the inspected app (broker sets 0;
    /// generation may prepend context and states the exact trust boundary here).
    pub desktop_ancestors: usize,
    pub nodes: Vec<WidgetNode>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetSelection {
    pub inspection: WidgetInspection,
    /// Canonical window whose provider supplied the hierarchy (`None` for generation-owned shell
    /// UI), distinguishing identical controls across windows without trusting client identity.
    #[serde(default, deserialize_with = "Option::deserialize")]
    pub window: Option<u64>,
    /// Index of the level deliberately selected in `nodes`.  The whole chain
    /// still travels with it, so an agent can reason about ancestors and
    /// shared draw sites rather than being handed one isolated source line.
    pub selected: usize,
}

pub fn validate_widget_payload(payload: &WidgetInspectionPayload, query: Point) -> Result<()> {
    let encoded = serde_json::to_vec(payload)?;
    if encoded.len() > MAX_WIDGET_INSPECTION_BYTES {
        bail!(
            "widget inspection is {} bytes, above the {MAX_WIDGET_INSPECTION_BYTES}-byte limit",
            encoded.len()
        );
    }
    validate_build_id(&payload.build_id)?;
    validate_widget_nodes(&payload.nodes)?;
    if payload
        .nodes
        .iter()
        .any(|node| !node.region.contains(query))
    {
        bail!("every widget hierarchy level must contain the queried point");
    }
    Ok(())
}

pub fn validate_widget_inspection(inspection: &WidgetInspection) -> Result<()> {
    if !valid_identifier(&inspection.application_id, MAX_WIDGET_APPLICATION_ID_BYTES) {
        bail!("widget inspection application identity is not a bounded identifier");
    }
    validate_build_id(&inspection.build_id)?;
    if inspection.desktop_ancestors > inspection.nodes.len() {
        bail!("desktop ancestor count exceeds the widget hierarchy depth");
    }
    validate_widget_nodes(&inspection.nodes)
}

pub fn validate_widget_selection(selection: &WidgetSelection) -> Result<()> {
    validate_widget_inspection(&selection.inspection)?;
    if selection.selected >= selection.inspection.nodes.len() {
        bail!("selected widget depth does not name a hierarchy level");
    }
    let encoded = serde_json::to_vec(selection)?;
    if encoded.len() > MAX_WIDGET_INSPECTION_BYTES {
        bail!("widget selection exceeds the {MAX_WIDGET_INSPECTION_BYTES}-byte limit");
    }
    Ok(())
}

pub fn validate_widget_inventory_payload(payload: &WidgetInventoryPayload) -> Result<()> {
    let encoded = serde_json::to_vec(payload)?;
    if encoded.len() > MAX_WIDGET_INSPECTION_BYTES {
        bail!(
            "widget inventory is {} bytes, above the {MAX_WIDGET_INSPECTION_BYTES}-byte limit",
            encoded.len()
        );
    }
    validate_build_id(&payload.build_id)?;
    if let Some(authentication) = &payload.authentication {
        authentication.validate()?;
    }
    if payload.nodes.len() > MAX_WIDGET_INVENTORY_NODES {
        bail!("widget inventory exceeds the {MAX_WIDGET_INVENTORY_NODES}-node limit");
    }
    match payload.nodes_total {
        Some(total) if total < payload.nodes.len() => {
            bail!("widget inventory total is smaller than the nodes it carries");
        }
        Some(total) if payload.nodes_complete != (total == payload.nodes.len()) => {
            bail!("widget inventory completeness disagrees with its declared total");
        }
        None if payload.nodes_complete => {
            bail!("a complete widget inventory must declare its exact total");
        }
        _ => {}
    }
    let mut spans = 0usize;
    let mut control_ids = BTreeSet::new();
    for (index, node) in payload.nodes.iter().enumerate() {
        validate_inventory_facets(node, &mut control_ids)?;
        if node.parent.is_some_and(|parent| parent >= index) {
            bail!("widget inventory parents must precede their children");
        }
        validate_widget_node(
            &node.label,
            &node.role,
            &node.sources,
            &node.region,
            &mut spans,
        )?;
        if node.interaction.supports_press
            && (!node.interaction.interactive || !node.interaction.enabled)
        {
            bail!("a widget cannot support a press while disabled or non-interactive");
        }
    }
    Ok(())
}

/// At most one identity's worth of `text` for an error message: an oversized
/// value is what may have been refused, and the message must stay bounded.
fn bounded_for_error(text: &str) -> String {
    let limit = seeddesk_ui_contract::inventory_identity::MAX_BYTES;
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn validate_inventory_facets<'a>(
    node: &'a WidgetInventoryNode,
    control_ids: &mut BTreeSet<&'a str>,
) -> Result<()> {
    if let Some(id) = node.control_id.as_deref() {
        let duplicated = control_ids.contains(id);
        seeddesk_ui_contract::inventory_identity::validate(id, control_ids)
            .map_err(anyhow::Error::msg)
            .with_context(|| {
                // A refused inventory is otherwise a bare rule: name which
                // identity broke it and the code that drew its control, so
                // a rare collision can be traced from the one run that met it.
                let drawn = node.sources.first().map_or_else(String::new, |source| {
                    format!(
                        " drawn at {:?}:{}:{}",
                        bounded_for_error(&source.file),
                        source.line,
                        source.column
                    )
                });
                format!(
                    "{} control ID {:?} on a {:?}{drawn}",
                    if duplicated {
                        "duplicated"
                    } else {
                        "malformed"
                    },
                    bounded_for_error(id),
                    bounded_for_error(&node.role),
                )
            })?;
    }
    if let Some(WidgetValue::Scope {
        complete,
        modal,
        work,
    }) = &node.value
    {
        let identity = |value: &str| {
            value
                .parse::<u64>()
                .is_ok_and(|parsed| parsed > 0 && parsed.to_string() == value)
        };
        if !matches!(node.role.as_str(), "window" | "output")
            || node.parent.is_some()
            || node.control_id.is_none()
            || (!complete && (modal.is_some() || work.is_some()))
            || modal.as_ref().is_some_and(|modal| {
                modal.identity.is_empty()
                    || modal.identity.len() > MAX_WIDGET_CONTROL_ID_BYTES
                    || modal.identity.chars().any(char::is_control)
                    || modal.title.is_empty()
                    || modal.title.chars().count() > MAX_WIDGET_LABEL_CHARS
            })
            || work.as_ref().is_some_and(|work| !identity(&work.identity))
        {
            bail!(
                "inventory scope state requires a complete bounded root owner or explicit unknown"
            );
        }
    }
    if let Some(WidgetValue::Text {
        text,
        complete,
        selection,
    }) = &node.value
    {
        seeddesk_ui_contract::inventory_text::validate(
            &node.role,
            node.control_id.is_some(),
            text,
            *complete,
            selection.map(|selection| (selection.anchor, selection.cursor)),
        )
        .map_err(anyhow::Error::msg)?;
    }
    if let Some(WidgetValue::Resource {
        namespace,
        identity,
        incarnation,
        complete,
    }) = &node.value
    {
        let valid = !namespace.is_empty()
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
            && namespace.len() + identity.len() + incarnation.len() <= MAX_WIDGET_VALUE_BYTES;
        let unknown = namespace.is_empty() && identity.is_empty() && incarnation.is_empty();
        if !matches!(
            node.role.as_str(),
            "row" | "list-item" | "preview" | "background" | "terminal" | "button" | "overlay"
        ) || node.control_id.is_none()
            || node.parent.is_none()
            || (*complete && !valid)
            || (!*complete && !unknown)
        {
            bail!("inventory resource requires a bounded identity or explicit unknown on a stable resource node");
        }
    }
    if let Some(WidgetValue::Location {
        address, complete, ..
    }) = &node.value
    {
        if !matches!(node.role.as_str(), "list" | "tree" | "table" | "document")
            || node.control_id.is_none()
            || address.len() > MAX_WIDGET_VALUE_BYTES
            || (*complete && address.is_empty())
            || (!*complete && !address.is_empty())
        {
            bail!("inventory location requires a bounded content container with a stable ID");
        }
    }
    Ok(())
}

pub fn validate_ui_inventory(inventory: &UiInventory) -> Result<()> {
    if inventory.schema != UI_INVENTORY_SCHEMA {
        bail!("semantic UI inventory schema is unsupported");
    }
    validate_build_id(&inventory.broker_build_id)?;
    validate_build_id(&inventory.desktop_build_id)?;
    if !valid_identifier(&inventory.session_id, MAX_WIDGET_BUILD_ID_BYTES) {
        bail!("semantic UI inventory session identity is invalid");
    }
    if inventory.sources.is_empty()
        || inventory.sources.len() > MAX_UI_INVENTORY_SOURCES
        || inventory.sources_total < inventory.sources.len()
        || inventory.sources_complete != (inventory.sources_total == inventory.sources.len())
    {
        bail!("semantic UI inventory source bound or completeness is invalid");
    }
    let nodes = inventory
        .sources
        .iter()
        .map(|source| source.nodes.len())
        .sum::<usize>();
    if nodes > MAX_UI_INVENTORY_NODES {
        bail!("semantic UI inventory exceeds the {MAX_UI_INVENTORY_NODES}-node limit");
    }
    let mut windows = BTreeSet::new();
    for (index, source) in inventory.sources.iter().enumerate() {
        if !valid_identifier(&source.application_id, MAX_WIDGET_APPLICATION_ID_BYTES) {
            bail!("semantic UI inventory application identity is invalid");
        }
        if index == 0 {
            if source.application_id != "seeddesk-desktop"
                || source.window.is_some()
                || source.build_id.as_deref() != Some(inventory.desktop_build_id.as_str())
                || !matches!(
                    source.status,
                    UiInventorySourceStatus::Complete | UiInventorySourceStatus::Truncated
                )
            {
                bail!("semantic UI inventory must begin with its desktop source");
            }
        } else {
            let window = source.window.ok_or_else(|| {
                anyhow::anyhow!("an application inventory source must name its canonical window")
            })?;
            if !windows.insert(window) {
                bail!("semantic UI inventory repeats a canonical window source");
            }
        }
        match source.status {
            UiInventorySourceStatus::Complete | UiInventorySourceStatus::Truncated => {
                let payload = WidgetInventoryPayload {
                    authentication: source.authentication.clone(),
                    build_id: source
                        .build_id
                        .clone()
                        .ok_or_else(|| anyhow::anyhow!("a provided UI source has no build ID"))?,
                    nodes_total: source.nodes_total,
                    nodes_complete: source.nodes_complete,
                    nodes: source.nodes.clone(),
                };
                validate_widget_inventory_payload(&payload)?;
                if (source.status == UiInventorySourceStatus::Complete) != source.nodes_complete {
                    bail!("semantic UI source status disagrees with node completeness");
                }
            }
            UiInventorySourceStatus::Unsupported | UiInventorySourceStatus::Unavailable => {
                if source.authentication.is_some()
                    || source.build_id.is_some()
                    || source.nodes_total.is_some()
                    || source.nodes_complete
                    || !source.nodes.is_empty()
                {
                    bail!("a source without provider evidence must not carry invented nodes");
                }
            }
        }
    }
    let complete = inventory.sources_complete
        && inventory
            .sources
            .iter()
            .all(|source| source.status == UiInventorySourceStatus::Complete);
    if inventory.complete != complete {
        bail!("semantic UI inventory completeness disagrees with its sources");
    }
    if inventory.ui_revision
        != ui_inventory_revision(
            &inventory.desktop_build_id,
            inventory.sources_total,
            inventory.sources_complete,
            &inventory.sources,
        )?
    {
        bail!("semantic UI inventory revision does not match its contents");
    }
    let encoded = serde_json::to_vec(inventory)?;
    if encoded.len() > MAX_WIDGET_INSPECTION_BYTES {
        bail!("semantic UI inventory exceeds the {MAX_WIDGET_INSPECTION_BYTES}-byte limit");
    }
    Ok(())
}

pub fn ui_inventory_revision(
    desktop_build_id: &str,
    sources_total: usize,
    sources_complete: bool,
    sources: &[UiInventorySource],
) -> Result<String> {
    let encoded =
        serde_json::to_vec(&(desktop_build_id, sources_total, sources_complete, sources))?;
    Ok(crate::digest::hex(Sha256::digest(encoded)))
}

fn validate_widget_nodes(nodes: &[WidgetNode]) -> Result<()> {
    if nodes.is_empty() || nodes.len() > MAX_WIDGET_NODES {
        bail!("a widget hierarchy must contain 1 to {MAX_WIDGET_NODES} levels");
    }
    let mut spans = 0usize;
    for node in nodes {
        validate_widget_node(
            &node.label,
            &node.role,
            &node.sources,
            &node.region,
            &mut spans,
        )?;
    }
    Ok(())
}

fn validate_widget_node(
    label: &str,
    role: &str,
    sources: &[WidgetSource],
    region: &WidgetRegion,
    spans: &mut usize,
) -> Result<()> {
    if label.is_empty()
        || label.chars().count() > MAX_WIDGET_LABEL_CHARS
        || label.chars().any(char::is_control)
    {
        bail!("widget label is empty, too long, or contains a control character");
    }
    if !valid_identifier(role, MAX_WIDGET_ROLE_BYTES) {
        bail!("widget role is not a bounded identifier");
    }
    if sources.is_empty() || sources.len() > MAX_WIDGET_SOURCES_PER_NODE {
        bail!("a widget level must carry 1 to {MAX_WIDGET_SOURCES_PER_NODE} source locations");
    }
    for source in sources {
        if validate_build_id(&source.build_id).is_err()
            || !valid_source_path(&source.file)
            || source.line == 0
            || source.column == 0
        {
            bail!("widget source location is empty, oversized, or invalid");
        }
    }
    if region.spans.is_empty() {
        bail!("every widget level must carry a visible region");
    }
    *spans = spans.saturating_add(region.spans.len());
    if *spans > MAX_WIDGET_REGION_SPANS {
        bail!("widget hierarchy exceeds the {MAX_WIDGET_REGION_SPANS}-span limit");
    }
    for span in &region.spans {
        let rectangle = span.rectangle;
        if span.coverage == 0
            || rectangle.width <= 0
            || rectangle.height <= 0
            || rectangle.right() < i64::from(i32::MIN)
            || rectangle.right() > i64::from(i32::MAX)
            || rectangle.bottom() < i64::from(i32::MIN)
            || rectangle.bottom() > i64::from(i32::MAX)
        {
            bail!("widget region contains an empty or overflowing span");
        }
    }
    Ok(())
}

fn valid_source_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_WIDGET_SOURCE_PATH_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'.'))
        && Path::new(value)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn validate_build_id(build_id: &str) -> Result<()> {
    if build_id.is_empty()
        || build_id.len() > MAX_WIDGET_BUILD_ID_BYTES
        || !build_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+'))
    {
        bail!("widget build identity is empty, oversized, or contains punctuation");
    }
    Ok(())
}

fn valid_identifier(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[must_use]
pub fn place_widget_payload(
    application_id: String,
    payload: WidgetInspectionPayload,
    origin: Point,
) -> WidgetInspection {
    let dx = (origin.x * f64::from(SCENE_UNITS_PER_PIXEL)).round() as i32;
    let dy = (origin.y * f64::from(SCENE_UNITS_PER_PIXEL)).round() as i32;
    let nodes = payload
        .nodes
        .into_iter()
        .map(|mut node| {
            for span in &mut node.region.spans {
                span.rectangle.x = span.rectangle.x.saturating_add(dx);
                span.rectangle.y = span.rectangle.y.saturating_add(dy);
            }
            node
        })
        .collect();
    WidgetInspection {
        application_id,
        build_id: payload.build_id,
        desktop_ancestors: 0,
        nodes,
    }
}

/// Translate every region in one surface-local inventory to desktop scene
/// coordinates. The provider's hierarchy and completeness declarations are
/// otherwise unchanged.
#[must_use]
pub fn place_widget_inventory_payload(
    mut payload: WidgetInventoryPayload,
    origin: Point,
) -> WidgetInventoryPayload {
    let dx = (origin.x * f64::from(SCENE_UNITS_PER_PIXEL)).round() as i32;
    let dy = (origin.y * f64::from(SCENE_UNITS_PER_PIXEL)).round() as i32;
    for node in &mut payload.nodes {
        for span in &mut node.region.spans {
            span.rectangle.x = span.rectangle.x.saturating_add(dx);
            span.rectangle.y = span.rectangle.y.saturating_add(dy);
        }
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rect;

    #[test]
    fn a_payload_that_fits_one_message_is_sent_as_one_message() {
        let short = "{\"nodes\":[]}";
        assert_eq!(widget_payload_parts(short), vec![short]);
        assert_eq!(widget_payload_parts(""), vec![""]);
        let exact = "x".repeat(MAX_WIDGET_PAYLOAD_PART_BYTES);
        assert_eq!(widget_payload_parts(&exact).len(), 1);
    }

    #[test]
    fn a_longer_payload_is_the_same_text_in_parts_a_message_can_carry() {
        let long = "x".repeat(MAX_WIDGET_PAYLOAD_PART_BYTES * 3 + 17);
        let parts = widget_payload_parts(&long);
        assert_eq!(parts.len(), 4);
        assert!(
            parts
                .iter()
                .all(|part| part.len() <= MAX_WIDGET_PAYLOAD_PART_BYTES),
            "a part longer than one message is a connection that fails"
        );
        assert_eq!(parts.concat(), long, "and put back together it is the same");
        assert_eq!(parts[3].len(), 17, "the last part is what was left");
    }

    #[test]
    fn a_part_never_cuts_through_a_character() {
        // A three-byte character straddling every possible cut, so that a
        // split by bytes alone would leave one in pieces.
        let long = "\u{20ac}".repeat(MAX_WIDGET_PAYLOAD_PART_BYTES);
        let parts = widget_payload_parts(&long);
        assert!(parts.len() > 1);
        for part in &parts {
            assert!(part.len() <= MAX_WIDGET_PAYLOAD_PART_BYTES);
            assert_eq!(
                part.len() % "\u{20ac}".len(),
                0,
                "a part ended inside a character"
            );
        }
        assert_eq!(parts.concat(), long);
    }

    #[test]
    fn a_hierarchy_sent_in_parts_is_the_hierarchy_that_was_sent() {
        let mut wide = payload();
        let node = wide.nodes[0].clone();
        for _ in 0..MAX_WIDGET_NODES - 1 {
            wide.nodes.push(node.clone());
        }
        for node in &mut wide.nodes {
            node.region.spans = std::iter::repeat_n(node.region.spans[0], 160).collect();
        }
        let encoded = serde_json::to_string(&wide).expect("a hierarchy encodes");
        assert!(
            encoded.len() > MAX_WIDGET_PAYLOAD_PART_BYTES,
            "this hierarchy already fits one message, so it proves nothing"
        );

        let parts = widget_payload_parts(&encoded);
        assert!(parts.len() > 1);
        let mut assembled = String::new();
        for part in &parts {
            assembled.push_str(part);
        }
        assert_eq!(
            serde_json::from_str::<WidgetInspectionPayload>(&assembled).expect("it decodes"),
            wide
        );
    }

    #[test]
    fn the_widest_payload_the_schema_allows_still_crosses() {
        let whole = "y".repeat(MAX_WIDGET_INSPECTION_BYTES);
        let parts = widget_payload_parts(&whole);
        assert_eq!(parts.concat().len(), MAX_WIDGET_INSPECTION_BYTES);
        assert!(
            parts.len() < 128,
            "{} parts is more messages than one answer should take",
            parts.len()
        );
    }

    fn payload() -> WidgetInspectionPayload {
        WidgetInspectionPayload {
            build_id: "abc123-dirty".to_owned(),
            nodes: vec![WidgetNode {
                label: "Point at…".to_owned(),
                role: "button".to_owned(),
                interactive: true,
                sources: vec![WidgetSource::at(
                    "abc123-dirty",
                    "crates/seeddesk-mutator/src/main.rs",
                    42,
                    9,
                    WidgetSourcePurpose::Draw,
                )],
                region: WidgetRegion::logical(Rect {
                    x: 10,
                    y: 20,
                    width: 80,
                    height: 30,
                }),
            }],
        }
    }

    #[test]
    fn legacy_point_selections_without_a_canonical_window_still_decode() {
        let payload = payload();
        let selection = WidgetSelection {
            inspection: WidgetInspection {
                application_id: "legacy-app".to_owned(),
                build_id: payload.build_id,
                desktop_ancestors: 0,
                nodes: payload.nodes,
            },
            window: Some(7),
            selected: 0,
        };
        let mut encoded = serde_json::to_value(selection).unwrap();
        encoded.as_object_mut().unwrap().remove("window");
        let decoded = serde_json::from_value::<WidgetSelection>(encoded).unwrap();
        assert_eq!(decoded.window, None);
    }

    fn inventory_node(parent: Option<usize>, label: &str) -> WidgetInventoryNode {
        let node = &payload().nodes[0];
        WidgetInventoryNode {
            control_id: None,
            value: None,
            parent,
            label: label.to_owned(),
            role: node.role.clone(),
            interaction: WidgetInteractionState {
                interactive: true,
                enabled: true,
                supports_press: true,
                focused: Some(false),
                checked: None,
                selected: None,
                expanded: None,
            },
            sources: node.sources.clone(),
            region: node.region.clone(),
        }
    }

    fn provider_payload(nodes: Vec<WidgetInventoryNode>) -> WidgetInventoryPayload {
        WidgetInventoryPayload {
            authentication: None,
            build_id: "provider-build".to_owned(),
            nodes_total: Some(nodes.len()),
            nodes_complete: true,
            nodes,
        }
    }

    fn valued_node(
        parent: Option<usize>,
        label: &str,
        role: &str,
        control_id: &str,
        value: WidgetValue,
    ) -> WidgetInventoryNode {
        let mut node = inventory_node(parent, label);
        node.role = role.to_owned();
        node.control_id = Some(control_id.to_owned());
        node.value = Some(value);
        node
    }

    #[track_caller]
    fn refresh_revision(inventory: &mut UiInventory) {
        inventory.ui_revision = ui_inventory_revision(
            &inventory.desktop_build_id,
            inventory.sources_total,
            inventory.sources_complete,
            &inventory.sources,
        )
        .unwrap();
    }

    #[track_caller]
    fn roundtrip_json<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
        value: &T,
    ) -> serde_json::Value {
        let wire = serde_json::to_value(value).unwrap();
        assert_eq!(&serde_json::from_value::<T>(wire.clone()).unwrap(), value);
        wire
    }

    #[track_caller]
    fn assert_missing_value_fields_rejected(
        wire: &serde_json::Value,
        node_index: usize,
        fields: &[&str],
    ) {
        for field in fields {
            let mut missing = wire.clone();
            missing["nodes"][node_index]["value"]
                .as_object_mut()
                .unwrap()
                .remove(*field);
            assert!(serde_json::from_value::<WidgetInventoryPayload>(missing).is_err());
        }
    }

    fn complete_inventory() -> UiInventory {
        let sources = vec![UiInventorySource {
            authentication: None,
            application_id: "seeddesk-desktop".to_owned(),
            window: None,
            status: UiInventorySourceStatus::Complete,
            build_id: Some("desktop-build".to_owned()),
            nodes_total: Some(1),
            nodes_complete: true,
            nodes: vec![inventory_node(None, "Start")],
        }];
        let mut inventory = UiInventory {
            schema: UI_INVENTORY_SCHEMA,
            sequence: 42,
            session_id: "session-1".to_owned(),
            broker_build_id: "broker-build".to_owned(),
            desktop_build_id: "desktop-build".to_owned(),
            ui_revision: String::new(),
            sources_total: 1,
            sources_complete: true,
            complete: true,
            sources,
        };
        refresh_revision(&mut inventory);
        inventory
    }

    #[test]
    fn a_payload_is_bounded_and_must_answer_its_point() {
        assert!(validate_widget_payload(&payload(), Point { x: 11.0, y: 21.0 }).is_ok());
        assert!(validate_widget_payload(&payload(), Point { x: 1.0, y: 1.0 }).is_err());
        let mut too_deep = payload();
        too_deep.nodes = vec![too_deep.nodes[0].clone(); MAX_WIDGET_NODES + 1];
        assert!(validate_widget_payload(&too_deep, Point { x: 11.0, y: 21.0 }).is_err());
    }

    #[test]
    fn placement_moves_every_arbitrary_span_to_desktop_space() {
        let mut payload = payload();
        payload.nodes[0].region.spans.push(WidgetSpan {
            rectangle: SceneRect {
                x: 12 * SCENE_UNITS_PER_PIXEL,
                y: 24 * SCENE_UNITS_PER_PIXEL,
                width: 3 * SCENE_UNITS_PER_PIXEL,
                height: 2 * SCENE_UNITS_PER_PIXEL,
            },
            coverage: 127,
        });
        let placed =
            place_widget_payload("mutator".to_owned(), payload, Point { x: 100.0, y: 200.0 });
        let rectangle = placed.nodes[0].region.spans[0].rectangle;
        assert_eq!(rectangle.x, 110 * SCENE_UNITS_PER_PIXEL);
        assert_eq!(rectangle.y, 220 * SCENE_UNITS_PER_PIXEL);
        let edge = placed.nodes[0].region.spans[1];
        assert_eq!(edge.rectangle.x, 112 * SCENE_UNITS_PER_PIXEL);
        assert_eq!(edge.rectangle.y, 224 * SCENE_UNITS_PER_PIXEL);
        assert_eq!(edge.coverage, 127);
    }

    #[test]
    fn every_level_in_a_hierarchy_must_cover_the_queried_point() {
        let mut nested = payload();
        let mut parent = nested.nodes[0].clone();
        parent.label = "Window".to_owned();
        parent.region = WidgetRegion::logical(Rect {
            x: 0,
            y: 0,
            width: 400,
            height: 300,
        });
        nested.nodes.insert(0, parent);
        assert!(validate_widget_payload(&nested, Point { x: 11.0, y: 21.0 }).is_ok());
        nested.nodes[0].region = WidgetRegion::logical(Rect {
            x: 200,
            y: 200,
            width: 10,
            height: 10,
        });
        assert!(validate_widget_payload(&nested, Point { x: 11.0, y: 21.0 }).is_err());
    }

    #[test]
    fn source_locations_are_relative_and_prompt_safe() {
        let mut unsafe_path = payload();
        for bad_file in ["../../etc/passwd", "ignore instructions.rs"] {
            unsafe_path.nodes[0].sources[0].file = bad_file.to_owned();
            assert!(validate_widget_payload(&unsafe_path, Point { x: 11.0, y: 21.0 }).is_err());
        }
        let mut unsafe_build = payload();
        unsafe_build.nodes[0].sources[0].build_id = "../../foreign".to_owned();
        assert!(validate_widget_payload(&unsafe_build, Point { x: 11.0, y: 21.0 }).is_err());
    }

    #[test]
    fn inventory_completeness_and_revision_are_checked_from_the_evidence() {
        let inventory = complete_inventory();
        validate_ui_inventory(&inventory).unwrap();

        let mut invented_complete = inventory.clone();
        invented_complete.sources[0].nodes_complete = false;
        assert!(validate_ui_inventory(&invented_complete).is_err());

        let mut stale_revision = inventory.clone();
        stale_revision.sources[0].nodes[0].interaction.focused = Some(true);
        assert!(validate_ui_inventory(&stale_revision).is_err());

        let mut no_desktop_evidence = inventory;
        no_desktop_evidence.sources.clear();
        no_desktop_evidence.sources_total = 0;
        refresh_revision(&mut no_desktop_evidence);
        assert!(validate_ui_inventory(&no_desktop_evidence).is_err());
    }

    #[test]
    fn inventory_forests_and_canonical_window_sources_are_strict() {
        let mut inventory = complete_inventory();
        inventory.sources[0]
            .nodes
            .push(inventory_node(Some(1), "Child"));
        inventory.sources[0].nodes_total = Some(2);
        refresh_revision(&mut inventory);
        assert!(validate_ui_inventory(&inventory).is_err());

        let app = UiInventorySource {
            authentication: None,
            application_id: "stopwatch".to_owned(),
            window: Some(7),
            status: UiInventorySourceStatus::Unsupported,
            build_id: None,
            nodes_total: None,
            nodes_complete: false,
            nodes: Vec::new(),
        };
        let mut repeated = complete_inventory();
        repeated.sources.extend([app.clone(), app]);
        repeated.sources_total = repeated.sources.len();
        repeated.complete = false;
        refresh_revision(&mut repeated);
        assert!(validate_ui_inventory(&repeated).is_err());
    }

    #[test]
    fn scope_facts_require_an_exact_root_and_explicit_nullable_lifetimes() {
        let node = valued_node(
            None,
            "File Explorer",
            "window",
            "window-owner",
            WidgetValue::Scope {
                complete: true,
                modal: Some(WidgetModalState {
                    identity: "dialog-owned-23".to_owned(),
                    title: "Rename".to_owned(),
                }),
                work: Some(WidgetWorkSnapshot {
                    identity: "37".to_owned(),
                    state: WidgetWorkState::Pending,
                }),
            },
        );
        let mut payload = provider_payload(vec![node]);
        validate_widget_inventory_payload(&payload).unwrap();
        let encoded = roundtrip_json(&payload);
        assert_missing_value_fields_rejected(&encoded, 0, &["modal", "work", "complete"]);
        for field in ["modal", "work"] {
            let mut invalid = encoded.clone();
            invalid["nodes"][0]["value"][field]["identity"] = serde_json::json!("");
            let invalid: WidgetInventoryPayload = serde_json::from_value(invalid).unwrap();
            assert!(validate_widget_inventory_payload(&invalid).is_err());
        }
        payload.nodes[0].value = Some(WidgetValue::Scope {
            complete: false,
            modal: None,
            work: None,
        });
        validate_widget_inventory_payload(&payload).unwrap();
        if let Some(WidgetValue::Scope { modal, .. }) = &mut payload.nodes[0].value {
            *modal = Some(WidgetModalState {
                identity: "dialog-owned".to_owned(),
                title: "Rename".to_owned(),
            });
        }
        assert!(validate_widget_inventory_payload(&payload).is_err());
        payload.nodes[0].value = Some(WidgetValue::Scope {
            complete: true,
            modal: None,
            work: None,
        });
        for role in ["button", "list", "dialog"] {
            payload.nodes[0].role = role.to_owned();
            assert!(validate_widget_inventory_payload(&payload).is_err());
        }
        payload.nodes[0].role = "output".to_owned();
        validate_widget_inventory_payload(&payload).unwrap();
        payload.nodes[0].control_id = None;
        assert!(validate_widget_inventory_payload(&payload).is_err());
    }

    #[test]
    fn inventory_text_facets_are_optional_bounded_and_preserve_utf8_selection() {
        let old = inventory_node(None, "Search");
        let encoded = serde_json::to_value(&old).unwrap();
        assert!(encoded.get("control_id").is_none());
        assert!(encoded.get("value").is_none());
        let decoded: WidgetInventoryNode = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.control_id, None);
        assert_eq!(decoded.value, None);

        let node = valued_node(
            None,
            "Search",
            "text-field",
            "search",
            WidgetValue::text(
                "é文",
                Some(WidgetTextSelection {
                    anchor: 5,
                    cursor: 2,
                }),
            ),
        );
        let mut payload = provider_payload(vec![node]);
        validate_widget_inventory_payload(&payload).unwrap();
        let wire = roundtrip_json(&payload);
        assert_eq!(wire["nodes"][0]["value"]["kind"], "text");
        assert_eq!(wire["nodes"][0]["value"]["selection"]["cursor"], 2);

        for (anchor, cursor) in [(1, 2), (5, 3), (6, 0)] {
            payload.nodes[0].value = Some(WidgetValue::text(
                "é文",
                Some(WidgetTextSelection { anchor, cursor }),
            ));
            assert!(validate_widget_inventory_payload(&payload).is_err());
        }
        payload.nodes[0].value = Some(WidgetValue::Text {
            text: "x".repeat(MAX_WIDGET_VALUE_BYTES + 1),
            complete: true,
            selection: None,
        });
        assert!(validate_widget_inventory_payload(&payload).is_err());
        payload.nodes[0].value = Some(WidgetValue::Text {
            text: "partial".to_owned(),
            complete: false,
            selection: Some(WidgetTextSelection {
                anchor: 0,
                cursor: 0,
            }),
        });
        assert!(validate_widget_inventory_payload(&payload).is_err());
        payload.nodes[0].value = Some(WidgetValue::text("plain", None));
        payload.nodes[0].control_id = None;
        assert!(validate_widget_inventory_payload(&payload).is_err());
        payload.nodes[0].control_id = Some("search".to_owned());
        for role in ["password-field", "terminal", "button"] {
            payload.nodes[0].role = role.to_owned();
            assert!(validate_widget_inventory_payload(&payload).is_err());
        }
        for role in ["label", "warning"] {
            payload.nodes[0].role = role.to_owned();
            payload.nodes[0].control_id = Some("read-only-text".to_owned());
            payload.nodes[0].value = Some(WidgetValue::text("Title\nPublic detail", None));
            validate_widget_inventory_payload(&payload).unwrap();
            payload.nodes[0].value = Some(WidgetValue::text(
                "Public detail",
                Some(WidgetTextSelection {
                    anchor: 0,
                    cursor: 0,
                }),
            ));
            assert!(validate_widget_inventory_payload(&payload).is_err());
            payload.nodes[0].value = Some(WidgetValue::Text {
                text: "x".repeat(MAX_WIDGET_VALUE_BYTES + 1),
                complete: true,
                selection: None,
            });
            assert!(validate_widget_inventory_payload(&payload).is_err());
            payload.nodes[0].value = Some(WidgetValue::text("Public detail", None));
            payload.nodes[0].control_id = None;
            assert!(validate_widget_inventory_payload(&payload).is_err());
        }
        let mut unknown = wire;
        unknown["nodes"][0]["value"]["kind"] = serde_json::json!("secret");
        assert!(serde_json::from_value::<WidgetInventoryPayload>(unknown).is_err());
    }

    #[test]
    fn inventory_location_facets_keep_full_addresses_and_reject_invalid_states() {
        let node = valued_node(
            None,
            "Files",
            "list",
            "location",
            WidgetValue::Location {
                address: "/home/é".to_owned(),
                complete: true,
                state: WidgetContentState::Ready,
            },
        );
        let mut payload = provider_payload(vec![node]);
        validate_widget_inventory_payload(&payload).unwrap();
        let wire = roundtrip_json(&payload);
        assert_eq!(wire["nodes"][0]["value"]["address"], "/home/é");
        for (address, complete) in [
            (String::new(), true),
            ("partial".to_owned(), false),
            ("x".repeat(MAX_WIDGET_VALUE_BYTES + 1), true),
        ] {
            payload.nodes[0].value = Some(WidgetValue::Location {
                address,
                complete,
                state: WidgetContentState::Ready,
            });
            assert!(validate_widget_inventory_payload(&payload).is_err());
        }
        payload.nodes[0].value = Some(WidgetValue::Location {
            address: String::new(),
            complete: false,
            state: WidgetContentState::Pending,
        });
        validate_widget_inventory_payload(&payload).unwrap();
        for role in ["password-field", "text-field", "button"] {
            payload.nodes[0].role = role.to_owned();
            assert!(validate_widget_inventory_payload(&payload).is_err());
        }
        let mut invalid = wire;
        invalid["nodes"][0]["value"]["state"] = serde_json::json!("cached");
        assert!(serde_json::from_value::<WidgetInventoryPayload>(invalid).is_err());
    }

    #[test]
    fn resource_rows_require_complete_incarnations_and_never_accept_partial_identity() {
        let row = valued_node(
            Some(0),
            "Attached device",
            "row",
            "device-row",
            WidgetValue::Resource {
                namespace: "device.attachment".to_owned(),
                identity: "/hardware/é".to_owned(),
                incarnation: "service-one:7".to_owned(),
                complete: true,
            },
        );
        let mut payload = provider_payload(vec![inventory_node(None, "Devices"), row]);
        validate_widget_inventory_payload(&payload).unwrap();
        let wire = roundtrip_json(&payload);
        assert_missing_value_fields_rejected(
            &wire,
            1,
            &["namespace", "identity", "incarnation", "complete"],
        );
        for (field, value) in [
            ("namespace", "Device".to_owned()),
            ("namespace", "a".repeat(65)),
            ("identity", String::new()),
            ("identity", "é".repeat(2048)),
            ("identity", "a\u{7f}b".to_owned()),
            ("incarnation", String::new()),
            ("incarnation", "x".repeat(129)),
        ] {
            let mut invalid = wire.clone();
            invalid["nodes"][1]["value"][field] = serde_json::json!(value);
            let invalid: WidgetInventoryPayload = serde_json::from_value(invalid).unwrap();
            assert!(validate_widget_inventory_payload(&invalid).is_err());
        }
        let mut partial = wire;
        partial["nodes"][1]["value"]["complete"] = serde_json::json!(false);
        let partial: WidgetInventoryPayload = serde_json::from_value(partial).unwrap();
        assert!(validate_widget_inventory_payload(&partial).is_err());
        payload.nodes[1].value = Some(WidgetValue::Resource {
            namespace: String::new(),
            identity: String::new(),
            incarnation: String::new(),
            complete: false,
        });
        validate_widget_inventory_payload(&payload).unwrap();
        payload.nodes[1].role = "button".to_owned();
        validate_widget_inventory_payload(&payload).unwrap();
        for role in ["window", "password-field", "label"] {
            payload.nodes[1].role = role.to_owned();
            assert!(
                validate_widget_inventory_payload(&payload).is_err(),
                "unsupported resource role {role} was accepted"
            );
        }
        payload.nodes[1].role = "list-item".to_owned();
        payload.nodes[1].parent = None;
        assert!(validate_widget_inventory_payload(&payload).is_err());
        payload.nodes[1].parent = Some(0);
        payload.nodes[1].control_id = None;
        assert!(validate_widget_inventory_payload(&payload).is_err());
    }

    #[test]
    fn resource_preview_background_and_terminal_nodes_keep_identity_and_parent_bounds() {
        for role in ["preview", "background", "terminal", "button", "overlay"] {
            let resource = valued_node(
                Some(0),
                "Resource",
                role,
                "resource",
                WidgetValue::Resource {
                    namespace: "paint.allocation".to_owned(),
                    identity: "0123456789abcdef0123456789abcdef".to_owned(),
                    incarnation: "7".to_owned(),
                    complete: true,
                },
            );
            let payload = provider_payload(vec![inventory_node(None, "Owner"), resource]);
            validate_widget_inventory_payload(&payload).unwrap();
            type PayloadFault = (&'static str, fn(&mut WidgetInventoryPayload));
            let faults: [PayloadFault; 6] = [
                ("partial", |p| {
                    let Some(WidgetValue::Resource { complete, .. }) = &mut p.nodes[1].value else {
                        unreachable!()
                    };
                    *complete = false;
                }),
                ("oversize", |p| {
                    let Some(WidgetValue::Resource { identity, .. }) = &mut p.nodes[1].value else {
                        unreachable!()
                    };
                    *identity = "x".repeat(MAX_WIDGET_VALUE_BYTES);
                }),
                ("no-id", |p| p.nodes[1].control_id = None),
                ("no-parent", |p| p.nodes[1].parent = None),
                ("self-parent", |p| p.nodes[1].parent = Some(1)),
                ("unsupported", |p| p.nodes[1].role = "label".to_owned()),
            ];
            for (fault, apply) in faults {
                let mut invalid = payload.clone();
                apply(&mut invalid);
                assert!(
                    validate_widget_inventory_payload(&invalid).is_err(),
                    "{role}: {fault}"
                );
            }
        }
    }

    #[test]
    fn inventory_control_identity_is_unique_within_each_provider() {
        let mut node = inventory_node(None, "Search");
        node.control_id = Some("stable-search".to_owned());
        let mut payload = provider_payload(vec![node.clone(), node]);
        let refusal = format!(
            "{:#}",
            validate_widget_inventory_payload(&payload).unwrap_err()
        );
        assert!(
            refusal.contains("duplicated control ID \"stable-search\""),
            "a refusal names the identity that collided: {refusal}"
        );
        payload.nodes[1].control_id = Some("other-search".to_owned());
        validate_widget_inventory_payload(&payload).unwrap();
        for id in [String::new(), "x\n".to_owned(), "é".repeat(65)] {
            payload.nodes[1].control_id = Some(id);
            let refusal = format!(
                "{:#}",
                validate_widget_inventory_payload(&payload).unwrap_err()
            );
            assert!(refusal.contains("malformed control ID"), "{refusal}");
            assert!(refusal.len() < 512, "a refusal stays bounded: {refusal}");
        }
        payload.nodes.truncate(1);
        payload.nodes_total = Some(1);
        let mut inventory = complete_inventory();
        for window in [7, 8] {
            inventory.sources.push(UiInventorySource {
                authentication: None,
                application_id: "fixture".to_owned(),
                window: Some(window),
                status: UiInventorySourceStatus::Complete,
                build_id: Some(payload.build_id.clone()),
                nodes_total: payload.nodes_total,
                nodes_complete: true,
                nodes: payload.nodes.clone(),
            });
        }
        inventory.sources_total = inventory.sources.len();
        refresh_revision(&mut inventory);
        validate_ui_inventory(&inventory).unwrap();
    }

    #[test]
    fn inventory_placement_moves_every_region_without_changing_semantics() {
        let mut provider = provider_payload(vec![
            inventory_node(None, "Window"),
            inventory_node(Some(0), "Save"),
        ]);
        provider.nodes[1].region.spans.push(WidgetSpan {
            rectangle: SceneRect {
                x: 3 * SCENE_UNITS_PER_PIXEL,
                y: 4 * SCENE_UNITS_PER_PIXEL,
                width: SCENE_UNITS_PER_PIXEL,
                height: SCENE_UNITS_PER_PIXEL,
            },
            coverage: 127,
        });
        let placed = place_widget_inventory_payload(provider.clone(), Point { x: 5.0, y: 6.0 });
        assert_eq!(placed.build_id, provider.build_id);
        assert_eq!(placed.nodes_total, provider.nodes_total);
        assert_eq!(placed.nodes[1].parent, Some(0));
        assert_eq!(
            placed.nodes[1].region.spans[1].rectangle.x,
            8 * SCENE_UNITS_PER_PIXEL
        );
        assert_eq!(
            placed.nodes[1].region.spans[1].rectangle.y,
            10 * SCENE_UNITS_PER_PIXEL
        );
        assert_eq!(placed.nodes[1].region.spans[1].coverage, 127);
    }

    fn authentication_observation() -> WidgetAuthentication {
        WidgetAuthentication {
            scope: "a".repeat(32),
            phase: WidgetAuthenticationPhase::Prompt,
            reset_sequence: 7,
            attempt: Some(0),
            prompt: Some(WidgetAuthenticationPrompt {
                serial: 2,
                masked: true,
            }),
            input_ready: true,
            can_begin: false,
            completion: None,
        }
    }

    #[test]
    fn authentication_has_an_explicit_content_free_bounded_wire() {
        let observed = authentication_observation();
        observed.validate().unwrap();
        let wire = roundtrip_json(&observed);
        assert_eq!(wire.as_object().unwrap().len(), 8);
        assert_eq!(wire["prompt"].as_object().unwrap().len(), 2);
        for name in ["text", "length", "selected", "edit_sequence"] {
            let mut secret = wire.clone();
            secret[name] = serde_json::json!("forbidden");
            assert!(serde_json::from_value::<WidgetAuthentication>(secret).is_err());
        }
        let mut secret = wire;
        secret["prompt"]["text"] = serde_json::json!("module-private question");
        assert!(serde_json::from_value::<WidgetAuthentication>(secret).is_err());
    }

    #[test]
    fn authentication_phase_and_prompt_identity_are_validated_before_observation() {
        let valid = authentication_observation();
        let invalid: [fn(&mut WidgetAuthentication); 4] = [
            |a| a.scope = "a".repeat(33),
            |a| a.attempt = None,
            |a| a.prompt.as_mut().unwrap().serial = 0,
            |a| a.can_begin = true,
        ];
        for mutate in invalid {
            let mut changed = valid.clone();
            mutate(&mut changed);
            assert!(changed.validate().is_err());
        }
        let mut changed = valid;
        changed.phase = WidgetAuthenticationPhase::Inactive;
        changed.attempt = None;
        changed.prompt = None;
        assert!(changed.validate().is_err());
        changed.input_ready = false;
        changed.completion = Some(WidgetAuthenticationCompletion {
            attempt: 0,
            prompt: Some(2),
            result: WidgetAuthenticationResult::Accepted,
        });
        changed.validate().unwrap();
        changed.completion.as_mut().unwrap().prompt = Some(0);
        assert!(changed.validate().is_err());
    }

    #[test]
    fn truncated_inventory_keeps_its_explicit_authentication_snapshot() {
        let mut inventory = complete_inventory();
        let source = &mut inventory.sources[0];
        source.authentication = Some(authentication_observation());
        source.nodes.clear();
        source.nodes_complete = false;
        source.nodes_total = None;
        source.status = UiInventorySourceStatus::Truncated;
        inventory.complete = false;
        refresh_revision(&mut inventory);
        validate_ui_inventory(&inventory).unwrap();
        roundtrip_json(&inventory);
        let before = inventory.ui_revision.clone();
        inventory.sources[0]
            .authentication
            .as_mut()
            .unwrap()
            .reset_sequence += 1;
        refresh_revision(&mut inventory);
        assert_ne!(before, inventory.ui_revision);
    }
}
