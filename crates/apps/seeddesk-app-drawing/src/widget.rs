//! Wire-compatible mirror of SeedDesk's `widget_inspection` schema; paths must be checkout-relative
//! (compositor rejects raw `file!()` paths).

use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};

use crate::geom::Rect;
pub use seeddesk_app_ui::inventory::{TextSelection as WidgetTextSelection, Value as WidgetValue};

/// SeedDesk scene units in one surface-local logical pixel.
pub const SCENE_UNITS_PER_PIXEL: i32 = 1024;

/// The most nodes one answer may report, from `MAX_WIDGET_NODES`.
pub const MAX_NODES: usize = 24;
/// The longest label one node may carry, from `MAX_WIDGET_LABEL_CHARS`.
pub const MAX_LABEL_CHARS: usize = 96;
/// The most source locations one node may carry, from
/// `MAX_WIDGET_SOURCES_PER_NODE`.
pub const MAX_SOURCES_PER_NODE: usize = 4;
/// The most nodes one opt-in inventory answer may report, matching the
/// compositor's provider contract.
pub const MAX_INVENTORY_NODES: usize = 128;
/// Capped below 4 KiB to leave room for Wayland message header, length, and alignment.
pub const MAX_PAYLOAD_PART_BYTES: usize = 3 * 1024;

/// Repository revisions stamped into this executable (own and SeedDesk's for shared crates);
/// delegated to `seeddesk-app-ui` so apps never spell the slot layout.
pub use seeddesk_app_ui::build_identity::{
    build_id, identity_in_slot, plausible_build_id, resolve_build_id, shared_build_id,
    stamped_build_id, stamped_shared_build_id, BUILD_ID_ENVIRONMENT, BUILD_ID_SLOT_BYTES,
    BUILD_ID_SLOT_MARKER_BYTES, MAX_BUILD_ID_BYTES, SHARED_BUILD_ID_ENVIRONMENT,
    UNIDENTIFIED_BUILD_ID,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetSourcePurpose {
    Definition,
    Draw,
    HitTest,
    Action,
}

/// Sentinel marker for const widget sources in app code, resolved to [`build_id`] on query or
/// serialization because runtime build identity is not const.
pub const THIS_BUILD: &str = "this-build";

/// Sentinel marker for const widget sources in SeedDesk's shared crates, resolved to
/// [`shared_build_id`] (SeedDesk's commit, which differs from [`build_id`] for asset-repository
/// apps).
pub const SHARED_BUILD: &str = "shared-build";

#[must_use]
pub const fn build_of(path: &str) -> &'static str {
    if crate::source_location::in_shared_crate(path) {
        SHARED_BUILD
    } else {
        THIS_BUILD
    }
}

/// Compiler-derived source location; shared controls report paths inside their own crate directory
/// so consumers can distinguish them from app-owned code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WidgetSource {
    /// [`THIS_BUILD`] or [`SHARED_BUILD`], resolved when asked, or an
    /// identity written out.
    pub build_id: &'static str,
    /// Checkout-relative path from [`this_file!`](crate::this_file): `apps/<id>/src/...`,
    /// `app-repositories/<name>/<id>/src/...`, or `crates/apps/<crate>/src/...` for shared
    /// controls.
    pub file: &'static str,
    pub line: u32,
    pub column: u32,
    pub purpose: WidgetSourcePurpose,
}

impl WidgetSource {
    #[must_use]
    pub fn build_id(&self) -> &'static str {
        self.resolved(build_id(), shared_build_id())
    }

    #[must_use]
    pub fn resolved(&self, own: &'static str, shared: &'static str) -> &'static str {
        match self.build_id {
            THIS_BUILD => own,
            SHARED_BUILD => shared,
            written => written,
        }
    }
}

impl WidgetSource {
    #[must_use]
    pub fn path(&self) -> String {
        self.file.to_owned()
    }
}

/// Written by hand because the build is resolved when it is serialized: a
/// constant source names [`THIS_BUILD`] or [`SHARED_BUILD`] rather than an
/// identity.
impl Serialize for WidgetSource {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut source = serializer.serialize_struct("WidgetSource", 5)?;
        source.serialize_field("build_id", self.build_id())?;
        source.serialize_field("file", self.file)?;
        source.serialize_field("line", &self.line)?;
        source.serialize_field("column", &self.column)?;
        source.serialize_field("purpose", &self.purpose)?;
        source.end()
    }
}

/// Expands to a `const` `WidgetSource` at the call site (required because most reported locations
/// are `const` items); `crate::source_location` and `build_of` infer the path and build without
/// caller-supplied directories.
#[macro_export]
macro_rules! widget_source {
    ($purpose:ident) => {
        $crate::widget::WidgetSource {
            build_id: $crate::widget::build_of($crate::this_file!()),
            file: $crate::this_file!(),
            line: line!(),
            column: column!(),
            purpose: $crate::widget::WidgetSourcePurpose::$purpose,
        }
    };
}

/// One rectangle on SeedDesk's subpixel scene grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SceneRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl SceneRect {
    pub fn from_logical(rectangle: Rect) -> Self {
        Self {
            x: rectangle.x.saturating_mul(SCENE_UNITS_PER_PIXEL),
            y: rectangle.y.saturating_mul(SCENE_UNITS_PER_PIXEL),
            width: rectangle.width.saturating_mul(SCENE_UNITS_PER_PIXEL),
            height: rectangle.height.saturating_mul(SCENE_UNITS_PER_PIXEL),
        }
    }

    /// Converts a buffer-pixel rectangle at `scale` to scene units (`1024` per logical pixel);
    /// multiplies before dividing so integer math avoids rounding loss at real output scales.
    pub fn from_device(rectangle: Rect, scale: i32) -> Self {
        let scale = scale.max(1);
        let convert = |value: i32| value.saturating_mul(SCENE_UNITS_PER_PIXEL) / scale;
        Self {
            x: convert(rectangle.x),
            y: convert(rectangle.y),
            width: convert(rectangle.width),
            height: convert(rectangle.height),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct WidgetSpan {
    pub rectangle: SceneRect,
    pub coverage: u8,
}

/// The visible surface-local region belonging to one hierarchy level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WidgetRegion {
    pub spans: Vec<WidgetSpan>,
}

impl WidgetRegion {
    pub fn logical(rectangle: Rect) -> Self {
        Self {
            spans: vec![WidgetSpan {
                rectangle: SceneRect::from_logical(rectangle),
                coverage: u8::MAX,
            }],
        }
    }

    pub fn device(rectangle: Rect, scale: i32) -> Self {
        Self {
            spans: vec![WidgetSpan {
                rectangle: SceneRect::from_device(rectangle, scale),
                coverage: u8::MAX,
            }],
        }
    }

    /// Builds a region from multiple logical rectangles (e.g. curves or disjoint socket/row parts
    /// without claiming empty canvas between them), dropping empty boxes.
    pub fn logical_spans(rectangles: impl IntoIterator<Item = Rect>) -> Self {
        Self {
            spans: rectangles
                .into_iter()
                .filter(|rectangle| !rectangle.is_empty())
                .map(|rectangle| WidgetSpan {
                    rectangle: SceneRect::from_logical(rectangle),
                    coverage: u8::MAX,
                })
                .collect(),
        }
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        let x = x * f64::from(SCENE_UNITS_PER_PIXEL);
        let y = y * f64::from(SCENE_UNITS_PER_PIXEL);
        self.spans.iter().any(|span| {
            let rectangle = span.rectangle;
            span.coverage > 0
                && x >= f64::from(rectangle.x)
                && y >= f64::from(rectangle.y)
                && x < f64::from(rectangle.x) + f64::from(rectangle.width)
                && y < f64::from(rectangle.y) + f64::from(rectangle.height)
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WidgetNode {
    pub label: String,
    pub role: &'static str,
    pub interactive: bool,
    pub sources: Vec<WidgetSource>,
    pub region: WidgetRegion,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WidgetInspectionPayload {
    pub build_id: &'static str,
    pub nodes: Vec<WidgetNode>,
}

/// Interaction facts an inventory provider can state exactly. Optional facts
/// are absent when they do not apply; they are never guessed by the broker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WidgetInteractionState {
    pub interactive: bool,
    pub enabled: bool,
    pub supports_press: bool,
    pub focused: Option<bool>,
    pub checked: Option<bool>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
}

impl From<WidgetInteractionState> for seeddesk_app_ui::inventory::Interaction {
    fn from(facts: WidgetInteractionState) -> Self {
        Self {
            interactive: facts.interactive,
            enabled: facts.enabled,
            supports_press: facts.supports_press,
            focused: facts.focused,
            checked: facts.checked,
            selected: facts.selected,
            expanded: facts.expanded,
        }
    }
}

impl From<seeddesk_app_ui::inventory::Interaction> for WidgetInteractionState {
    fn from(interaction: seeddesk_app_ui::inventory::Interaction) -> Self {
        Self {
            interactive: interaction.interactive,
            enabled: interaction.enabled,
            supports_press: interaction.supports_press,
            focused: interaction.focused,
            checked: interaction.checked,
            selected: interaction.selected,
            expanded: interaction.expanded,
        }
    }
}

/// Parents must precede children so truncated prefixes remain valid.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WidgetInventoryNode {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<WidgetValue>,
    pub parent: Option<usize>,
    pub label: String,
    pub role: &'static str,
    pub interaction: WidgetInteractionState,
    pub sources: Vec<WidgetSource>,
    pub region: WidgetRegion,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WidgetInventoryPayload {
    pub build_id: &'static str,
    pub nodes_total: Option<usize>,
    pub nodes_complete: bool,
    pub nodes: Vec<WidgetInventoryNode>,
}

/// Split bounded provider JSON without cutting a UTF-8 character. Every part
/// is nonempty; the final part travels on the terminating protocol request.
#[must_use]
pub fn payload_parts(payload: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = payload;
    while rest.len() > MAX_PAYLOAD_PART_BYTES {
        let cut = (1..=MAX_PAYLOAD_PART_BYTES)
            .rev()
            .find(|at| rest.is_char_boundary(*at))
            .expect("a UTF-8 character fits in one provider payload part");
        let (part, remainder) = rest.split_at(cut);
        parts.push(part);
        rest = remainder;
    }
    parts.push(rest);
    parts
}

/// Collect one hierarchy, outermost first, and keep it inside the bounds the
/// compositor validates against.
#[derive(Debug, Default)]
pub struct Hierarchy {
    nodes: Vec<WidgetNode>,
    /// How many of the pixels the boxes are pushed in make one logical
    /// pixel: one for a window laid out in logical pixels.
    scale: i32,
}

impl Hierarchy {
    pub const fn new() -> Self {
        Self::device(1)
    }

    /// Creates a hierarchy whose [`Hierarchy::push_rect`] rectangles are in buffer pixels at
    /// `scale` per logical pixel, converting them to the logical scene grid.
    pub const fn device(scale: i32) -> Self {
        Self {
            nodes: Vec::new(),
            scale,
        }
    }

    pub fn push(
        &mut self,
        label: impl Into<String>,
        role: &'static str,
        interactive: bool,
        region: WidgetRegion,
        sources: &[WidgetSource],
    ) {
        if !seeddesk_app_ui::inventory::is_semantic() && self.nodes.len() >= MAX_NODES {
            return;
        }
        self.nodes.push(WidgetNode {
            label: label_of(&label.into()),
            role,
            interactive,
            sources: sources
                .iter()
                .take(if seeddesk_app_ui::inventory::is_semantic() {
                    usize::MAX
                } else {
                    MAX_SOURCES_PER_NODE
                })
                .copied()
                .collect(),
            region,
        });
    }

    pub fn push_rect(
        &mut self,
        label: impl Into<String>,
        role: &'static str,
        interactive: bool,
        region: Rect,
        sources: &[WidgetSource],
    ) {
        let region = WidgetRegion::device(region, self.scale);
        self.push(label, role, interactive, region, sources);
    }

    /// Returns `None` if empty or if any reported ancestor fails to contain `(x, y)`; checked last
    /// because the compositor rejects non-nested hierarchies.
    pub fn finish(self, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
        if self.nodes.is_empty() {
            return None;
        }
        if !self.nodes.iter().all(|node| node.region.contains(x, y)) {
            return None;
        }
        Some(WidgetInspectionPayload {
            build_id: build_id(),
            nodes: self.nodes,
        })
    }
}

/// Sanitizes control chars and whitespace runs because the compositor rejects control characters.
#[must_use]
pub fn label_of(text: &str) -> String {
    if seeddesk_app_ui::inventory::is_semantic() {
        return one_line(text);
    }
    let mut label = one_line(text);
    if label.chars().count() > MAX_LABEL_CHARS {
        label = label
            .chars()
            .take(MAX_LABEL_CHARS - 1)
            .chain(std::iter::once(crate::text::ELLIPSIS))
            .collect();
    }
    if label.is_empty() {
        label.push(' ');
    }
    label
}

fn one_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    let mut space = false;
    for character in text.chars() {
        if character.is_control() || character.is_whitespace() {
            space = !line.is_empty();
            continue;
        }
        if space {
            line.push(' ');
            space = false;
        }
        line.push(character);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::{
        build_id, build_of, one_line, payload_parts, shared_build_id, Hierarchy, SceneRect,
        WidgetInteractionState, WidgetRegion, WidgetSource, WidgetSourcePurpose, MAX_LABEL_CHARS,
        MAX_NODES, MAX_PAYLOAD_PART_BYTES, SCENE_UNITS_PER_PIXEL, SHARED_BUILD, THIS_BUILD,
    };
    use crate::geom::Rect;
    use crate::source_location::CRATE_DIRECTORY;

    #[test]
    fn a_shared_controls_interaction_says_the_same_in_these_words() {
        let shared = seeddesk_app_ui::inventory::Interaction {
            interactive: true,
            enabled: true,
            supports_press: false,
            focused: Some(true),
            checked: None,
            selected: Some(false),
            expanded: None,
        };
        assert_eq!(
            WidgetInteractionState::from(shared),
            WidgetInteractionState {
                interactive: true,
                enabled: true,
                supports_press: false,
                focused: Some(true),
                checked: None,
                selected: Some(false),
                expanded: None,
            }
        );
    }

    #[test]
    fn a_region_is_the_logical_box_on_the_scene_grid() {
        let region = WidgetRegion::logical(Rect::new(3, 5, 10, 4));
        assert_eq!(region.spans.len(), 1);
        assert_eq!(region.spans[0].rectangle.x, 3 * SCENE_UNITS_PER_PIXEL);
        assert_eq!(region.spans[0].rectangle.width, 10 * SCENE_UNITS_PER_PIXEL);
        assert_eq!(region.spans[0].coverage, 255);
        assert!(region.contains(3.0, 5.0));
        assert!(region.contains(12.9, 8.9));
        assert!(!region.contains(13.0, 6.0));
    }

    #[test]
    fn a_device_box_is_the_logical_region_it_covers_at_any_scale() {
        let one = SceneRect::from_device(Rect::new(3, 5, 10, 4), 1);
        assert_eq!(one, SceneRect::from_logical(Rect::new(3, 5, 10, 4)));
        assert_eq!(SceneRect::from_device(Rect::new(6, 10, 20, 8), 2), one);
        // A box of an odd number of buffer pixels is a fraction of a logical
        // one, which the scene grid holds without rounding it away.
        let odd = SceneRect::from_device(Rect::new(3, 1, 3, 1), 2);
        assert_eq!(odd.x, 3 * SCENE_UNITS_PER_PIXEL / 2);
        assert_eq!(odd.width, 3 * SCENE_UNITS_PER_PIXEL / 2);
        let region = WidgetRegion::device(Rect::new(40, 0, 80, 60), 2);
        assert!(region.contains(20.0, 0.0), "20 logical is 40 buffer pixels");
        assert!(!region.contains(19.9, 0.0));
        assert!(region.contains(59.9, 29.9));
        assert!(!region.contains(60.0, 10.0));
    }

    #[test]
    fn a_hierarchy_in_buffer_pixels_answers_the_logical_point() {
        let source = widget_source!(HitTest);
        let mut hierarchy = Hierarchy::device(2);
        hierarchy.push_rect(
            "window",
            "window",
            false,
            Rect::new(0, 0, 200, 200),
            &[source],
        );
        hierarchy.push_rect("tab", "tab", true, Rect::new(40, 0, 80, 60), &[source]);
        let payload = hierarchy.finish(25.0, 10.0).expect("an answer");
        assert_eq!(
            payload.nodes[1].region,
            WidgetRegion::logical(Rect::new(20, 0, 40, 30))
        );
        let mut missed = Hierarchy::device(2);
        missed.push_rect("tab", "tab", true, Rect::new(40, 0, 80, 60), &[source]);
        assert!(
            missed.finish(15.0, 10.0).is_none(),
            "15 logical is 30 buffer"
        );
    }

    #[test]
    fn a_label_is_one_line_and_never_empty() {
        assert_eq!(one_line("  two   words \n here "), "two words here");
        assert_eq!(one_line("\u{1b}[0m"), "[0m");
        let source = widget_source!(Definition);
        let mut hierarchy = Hierarchy::new();
        hierarchy.push_rect("\t\n ", "text", false, Rect::new(0, 0, 4, 4), &[source]);
        hierarchy.push_rect(
            "notes\r\nfor\tMonday",
            "text",
            false,
            Rect::new(0, 0, 4, 4),
            &[source],
        );
        let payload = hierarchy.finish(1.0, 1.0).expect("an answer");
        assert_eq!(payload.nodes[0].label, " ", "an empty label is one space");
        assert_eq!(payload.nodes[1].label, "notes for Monday");
        assert!(payload
            .nodes
            .iter()
            .all(|node| !node.label.chars().any(char::is_control)));
    }

    #[test]
    fn a_region_of_several_boxes_holds_each_and_nothing_between_them() {
        let region = WidgetRegion::logical_spans([
            Rect::new(0, 0, 4, 4),
            Rect::EMPTY,
            Rect::new(20, 0, 4, 4),
        ]);
        assert_eq!(region.spans.len(), 2, "an empty box is dropped");
        assert!(region.spans.iter().all(|span| span.coverage == 255));
        assert_eq!(region.spans[1].rectangle.x, 20 * SCENE_UNITS_PER_PIXEL);
        assert!(region.contains(1.0, 1.0) && region.contains(21.0, 3.0));
        assert!(
            !region.contains(10.0, 2.0),
            "the gap between is no part of it"
        );
        assert!(WidgetRegion::logical_spans([]).spans.is_empty());
    }

    #[test]
    fn a_hierarchy_answers_only_when_every_level_holds_the_point() {
        let source = widget_source!(Draw);
        let mut hierarchy = Hierarchy::new();
        hierarchy.push_rect(
            "window",
            "window",
            false,
            Rect::new(0, 0, 100, 100),
            &[source],
        );
        hierarchy.push_rect(
            "row",
            "list-item",
            true,
            Rect::new(0, 20, 100, 20),
            &[source],
        );
        assert!(hierarchy.finish(50.0, 25.0).is_some());

        let mut escaping = Hierarchy::new();
        escaping.push_rect(
            "window",
            "window",
            false,
            Rect::new(0, 0, 100, 100),
            &[source],
        );
        escaping.push_rect(
            "row",
            "list-item",
            true,
            Rect::new(0, 20, 100, 20),
            &[source],
        );
        assert!(
            escaping.finish(50.0, 90.0).is_none(),
            "a level that does not hold the point is no answer at all"
        );
        assert!(Hierarchy::new().finish(0.0, 0.0).is_none());
    }

    #[test]
    fn the_macro_stamps_this_files_own_repository_relative_location() {
        let source = widget_source!(HitTest);
        assert_eq!(
            source.path(),
            "crates/apps/seeddesk-app-drawing/src/widget.rs"
        );
        assert_eq!(source.file, crate::this_file!());
        assert_eq!(source.build_id, SHARED_BUILD);
        assert_eq!(source.build_id(), shared_build_id());
        assert!(source.line > 0 && source.column > 0);
        assert_eq!(source.purpose, WidgetSourcePurpose::HitTest);
    }

    /// Asset-repository apps combine two repositories, so each source line must name the revision
    /// of the repository holding its file.
    #[test]
    fn a_shared_location_names_seeddesks_build_and_an_app_location_the_apps_own() {
        const OWN: &str = "1111111111111111111111111111111111111111";
        const SEEDDESK: &str = "2222222222222222222222222222222222222222-dirty";

        let shared = widget_source!(Draw);
        assert_eq!(shared.build_id, SHARED_BUILD);
        assert_eq!(shared.resolved(OWN, SEEDDESK), SEEDDESK);
        assert_eq!(shared.build_id(), shared_build_id());

        const IN_APP: &str = build_of("app-repositories/garden/fixture-app/src/paint.rs");
        assert_eq!(IN_APP, THIS_BUILD);
        for file in [
            "apps/calculator/src/paint.rs",
            "app-repositories/garden/fixture-app/src/paint.rs",
        ] {
            let own = WidgetSource {
                build_id: build_of(file),
                file,
                line: 3,
                column: 5,
                purpose: WidgetSourcePurpose::Definition,
            };
            assert_eq!(own.build_id, THIS_BUILD, "{file}");
            assert_eq!(own.resolved(OWN, SEEDDESK), OWN, "{file}");
            assert_eq!(own.build_id(), build_id(), "{file}");
        }

        let written = WidgetSource {
            build_id: "3333333333333333333333333333333333333333",
            ..shared
        };
        assert_eq!(
            written.resolved(OWN, SEEDDESK),
            "3333333333333333333333333333333333333333"
        );
    }

    #[test]
    fn the_encoded_answer_resolves_each_locations_build() {
        let shared = widget_source!(Draw);
        let own = WidgetSource {
            build_id: build_of("apps/calculator/src/paint.rs"),
            file: "apps/calculator/src/paint.rs",
            line: 3,
            column: 5,
            purpose: WidgetSourcePurpose::Definition,
        };
        let mut hierarchy = Hierarchy::new();
        hierarchy.push_rect(
            "Save",
            "button",
            true,
            Rect::new(0, 0, 4, 4),
            &[own, shared],
        );
        let payload = hierarchy.finish(1.0, 1.0).expect("an answer");
        let encoded = serde_json::to_value(&payload).expect("serialize");
        assert_eq!(encoded["build_id"], build_id());
        assert_eq!(encoded["nodes"][0]["sources"][0]["build_id"], build_id());
        assert_eq!(
            encoded["nodes"][0]["sources"][1]["build_id"],
            shared_build_id()
        );
        let text = encoded.to_string();
        assert!(!text.contains(THIS_BUILD) && !text.contains(SHARED_BUILD));
    }

    #[test]
    fn a_hierarchy_stays_inside_the_bounds_the_compositor_validates() {
        let source = widget_source!(Definition);
        let mut hierarchy = Hierarchy::new();
        let window = Rect::new(0, 0, 10, 10);
        for _ in 0..MAX_NODES + 8 {
            hierarchy.push_rect("level", "group", false, window, &[source; 6]);
        }
        let payload = hierarchy.finish(1.0, 1.0).expect("an answer");
        assert_eq!(payload.nodes.len(), MAX_NODES);
        assert!(payload.nodes.iter().all(|node| node.sources.len() <= 4));

        let mut long = Hierarchy::new();
        long.push_rect("ä".repeat(400), "text", false, window, &[source]);
        let payload = long.finish(1.0, 1.0).expect("an answer");
        assert_eq!(payload.nodes[0].label.chars().count(), MAX_LABEL_CHARS);
        assert!(payload.nodes[0].label.ends_with('\u{2026}'));
    }

    #[test]
    fn an_empty_label_is_never_reported() {
        let source = widget_source!(Definition);
        let mut hierarchy = Hierarchy::new();
        hierarchy.push_rect("", "text", false, Rect::new(0, 0, 4, 4), &[source]);
        let payload = hierarchy.finish(1.0, 1.0).expect("an answer");
        assert!(!payload.nodes[0].label.is_empty());
    }

    #[test]
    fn the_encoded_answer_uses_the_field_names_the_schema_states() {
        let source = widget_source!(Action);
        let mut hierarchy = Hierarchy::new();
        hierarchy.push_rect("Unlock", "button", true, Rect::new(2, 4, 8, 6), &[source]);
        let payload = hierarchy.finish(3.0, 5.0).expect("an answer");
        let encoded = serde_json::to_value(&payload).expect("serialize");
        assert_eq!(encoded["build_id"], build_id());
        assert_eq!(encoded["nodes"][0]["label"], "Unlock");
        assert_eq!(encoded["nodes"][0]["role"], "button");
        assert_eq!(encoded["nodes"][0]["interactive"], true);
        assert_eq!(encoded["nodes"][0]["sources"][0]["purpose"], "action");
        assert_eq!(
            encoded["nodes"][0]["region"]["spans"][0]["rectangle"]["x"],
            2 * SCENE_UNITS_PER_PIXEL
        );
        assert_eq!(encoded["nodes"][0]["region"]["spans"][0]["coverage"], 255);
    }

    /// Guards against `file!()` emitting absolute build-machine paths for path dependencies, which
    /// leak host directories and are rejected by the compositor.
    #[test]
    fn a_shared_control_reports_a_repository_relative_path() {
        let source = widget_source!(Definition);
        let path = source.path();
        assert!(
            path.starts_with(&format!("{CRATE_DIRECTORY}/")),
            "a shared control must report its source inside this crate: {path}"
        );
        assert!(
            path.ends_with("src/widget.rs"),
            "the location inside the crate is kept: {path}"
        );
        assert!(
            valid_source_path(&path),
            "the compositor would refuse this path: {path}"
        );
    }

    #[test]
    fn a_location_is_reported_as_stamped() {
        let source = WidgetSource {
            build_id: build_id(),
            file: "app-repositories/garden/notepad/src/view.rs",
            line: 12,
            column: 3,
            purpose: WidgetSourcePurpose::Draw,
        };
        assert_eq!(source.path(), "app-repositories/garden/notepad/src/view.rs");
        assert!(valid_source_path(&source.path()));
    }

    #[test]
    fn the_encoded_source_carries_the_whole_path() {
        let source = widget_source!(Draw);
        let mut hierarchy = Hierarchy::new();
        hierarchy.push_rect("Row", "row", true, Rect::new(0, 0, 4, 4), &[source]);
        let payload = hierarchy.finish(1.0, 1.0).expect("an answer");
        let encoded = serde_json::to_value(&payload).expect("serialize");
        let file = encoded["nodes"][0]["sources"][0]["file"]
            .as_str()
            .expect("a path");
        assert_eq!(file, "crates/apps/seeddesk-app-drawing/src/widget.rs");
        assert!(encoded["nodes"][0]["sources"][0]["package"].is_null());
    }

    #[test]
    fn an_inspection_answer_that_fits_crosses_as_one_message() {
        let short = "{\"nodes\":[]}";
        assert_eq!(payload_parts(short), vec![short]);
        assert_eq!(payload_parts(""), vec![""]);
        assert_eq!(payload_parts(&"x".repeat(MAX_PAYLOAD_PART_BYTES)).len(), 1);
    }

    #[test]
    fn a_long_inspection_answer_crosses_as_bounded_messages() {
        let long = "x".repeat(MAX_PAYLOAD_PART_BYTES * 3 + 17);
        let parts = payload_parts(&long);
        assert_eq!(parts.len(), 4);
        assert!(
            parts
                .iter()
                .all(|part| part.len() <= MAX_PAYLOAD_PART_BYTES),
            "one oversized request would lose the app's connection"
        );
        assert_eq!(parts.concat(), long);
    }

    #[test]
    fn an_inspection_part_never_cuts_through_a_character() {
        let long = "\u{20ac}".repeat(MAX_PAYLOAD_PART_BYTES);
        let parts = payload_parts(&long);
        assert!(parts.len() > 1);
        for part in &parts {
            assert!(part.len() <= MAX_PAYLOAD_PART_BYTES);
            assert_eq!(part.len() % 3, 0, "a part ended inside a character");
        }
        assert_eq!(parts.concat(), long);
    }

    /// The same rule `src/widget_inspection.rs` applies before it will believe
    /// a payload: repository-relative, and nothing but ordinary components.
    fn valid_source_path(value: &str) -> bool {
        !value.is_empty()
            && value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'.')
            })
            && std::path::Path::new(value)
                .components()
                .all(|component| matches!(component, std::path::Component::Normal(_)))
    }
}
