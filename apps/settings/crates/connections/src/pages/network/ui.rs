//! Shared layout, painting, focus, file-chooser, and inspection helpers for the
//! Network page and its modal sheets.

use std::collections::BTreeMap;

use seeddesk_app_documents::document;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::{Align, Text};
use seeddesk_app_services::file_chooser::Purpose;
use seeddesk_app_services::file_question::Asked;
use seeddesk_app_storage::homes as places;
use seeddesk_app_widgets::controls::{self, Look};
use seeddesk_app_widgets::field::Field;
use seeddesk_ui::ButtonState;

use super::geom::Rect;
use super::theme;
use super::widget::{
    build_id, Hierarchy, WidgetInspectionPayload, WidgetInteractionState, WidgetInventoryNode,
    WidgetInventoryPayload, WidgetNode, WidgetSource, WidgetValue, MAX_INVENTORY_NODES,
};

#[must_use]
pub(super) fn button_width(text: &Text, label: &str) -> i32 {
    text.measure(label, theme::text_size()) + theme::margin() * 2
}

#[must_use]
pub(super) fn ask_open_file(heading: impl Into<String>, verb: impl Into<String>) -> Asked {
    document::file_question(Purpose::Open, &places::home(), Vec::new(), "")
        .called(heading, verb)
        .ask()
}

#[must_use]
pub(super) fn cycle_index(
    count: usize,
    current: Option<usize>,
    back: bool,
    enabled: impl Fn(usize) -> bool,
) -> Option<usize> {
    (1..=count)
        .map(|step| match (current, back) {
            (Some(at), false) => (at + step) % count,
            (Some(at), true) => (at + count - step % count) % count,
            (None, false) => (step - 1) % count,
            (None, true) => (count - step % count) % count,
        })
        .find(|&index| enabled(index))
}

pub(super) struct Draw<'a, 'b>(pub &'a mut Canvas<'b>, pub &'a Text);

impl Draw<'_, '_> {
    pub(super) fn text(&mut self, area: Rect, s: &str, size: f32, colour: u32) {
        self.aligned(area, Align::Left, s, size, colour);
    }

    pub(super) fn aligned(&mut self, area: Rect, align: Align, s: &str, size: f32, colour: u32) {
        self.1.draw_in(self.0, area, align, s, size, colour);
    }

    pub(super) fn plain(&mut self, area: Rect, label: &str, state: ButtonState) {
        self.button(area, label, Look::Plain, false, state);
    }

    pub(super) fn button(
        &mut self,
        area: Rect,
        label: &str,
        look: Look,
        focused: bool,
        state: ButtonState,
    ) {
        let style = crate::theme::button(look, theme::text_size()).focused(focused);
        controls::button(self.0, self.1, area, label, &style, state);
    }

    pub(super) fn field(&mut self, area: Rect, field: &Field, focused: bool, enabled: bool) {
        let content = area.inset_xy(7, 0);
        controls::styled_field_box(
            self.0,
            self.1,
            area,
            content,
            field,
            focused,
            "",
            &theme::field(),
        );
        if !enabled {
            self.0
                .fill_blended(area, seeddesk_app_widgets::theme::role_dialog(), 0.6);
        }
    }

    pub(super) fn lines(
        &mut self,
        area: Rect,
        line_h: i32,
        lines: &[String],
        size: f32,
        colour: u32,
    ) {
        for (i, line) in lines.iter().enumerate() {
            let row = Rect::new(area.x, area.y + i as i32 * line_h, area.width, line_h);
            self.text(row, line, size, colour);
        }
    }
}

pub(super) struct Hit<'a> {
    pub nodes: &'a mut Hierarchy,
    pub x: f64,
    pub y: f64,
}

impl<'a> Hit<'a> {
    pub(super) fn new(nodes: &'a mut Hierarchy, x: f64, y: f64) -> Self {
        Self { nodes, x, y }
    }

    pub(super) fn holds(&self, area: Rect) -> bool {
        area.holds(self.x, self.y)
    }

    pub(super) fn push(
        &mut self,
        label: impl Into<String>,
        role: &'static str,
        interactive: bool,
        area: Rect,
        sources: &[WidgetSource],
    ) {
        self.nodes
            .push_rect(label, role, interactive, area, sources);
    }

    pub(super) fn node(
        &mut self,
        area: Rect,
        label: impl Into<String>,
        role: &'static str,
        interactive: bool,
        sources: &[WidgetSource],
    ) -> bool {
        if !self.holds(area) {
            return false;
        }
        self.push(label, role, interactive, area, sources);
        true
    }

    pub(super) fn text(
        &mut self,
        area: Rect,
        label: impl Into<String>,
        sources: &[WidgetSource],
    ) -> bool {
        self.node(area, label, "text", false, sources)
    }

    pub(super) fn button(
        &mut self,
        area: Rect,
        label: impl Into<String>,
        enabled: bool,
        sources: &[WidgetSource],
    ) -> bool {
        self.node(area, label, "button", enabled, sources)
    }
}

pub(super) fn collect_inventory<T>(
    probes: impl IntoIterator<Item = (f64, f64, T)>,
    max_nodes: u32,
    inspect_point: impl Fn(f64, f64) -> Option<WidgetInspectionPayload>,
    mut enrich: impl FnMut(
        usize,
        usize,
        &WidgetNode,
        (f64, f64),
        &T,
    ) -> (Option<String>, Option<WidgetValue>, WidgetInteractionState),
) -> WidgetInventoryPayload {
    let mut nodes: Vec<WidgetInventoryNode> = Vec::new();
    let mut identities = BTreeMap::<String, usize>::new();
    for (x, y, tag) in probes {
        let Some(answer) = inspect_point(x, y) else {
            continue;
        };
        let last = answer.nodes.len().saturating_sub(1);
        let mut parent = None;
        for (depth, node) in answer.nodes.into_iter().enumerate() {
            let (control_id, value, interaction) = enrich(depth, last, &node, (x, y), &tag);
            let identity = serde_json::to_string(&(parent, &node, &control_id, interaction))
                .expect("The network page's semantic nodes are serializable");
            let index = if let Some(&index) = identities.get(&identity) {
                index
            } else {
                let index = nodes.len();
                nodes.push(WidgetInventoryNode {
                    control_id,
                    value,
                    parent,
                    label: node.label,
                    role: node.role,
                    interaction,
                    sources: node.sources,
                    region: node.region,
                });
                identities.insert(identity, index);
                index
            };
            parent = Some(index);
        }
    }
    let nodes_total = nodes.len();
    let limit = usize::try_from(max_nodes)
        .unwrap_or(usize::MAX)
        .min(MAX_INVENTORY_NODES);
    nodes.truncate(limit);
    WidgetInventoryPayload {
        build_id: build_id(),
        nodes_total: Some(nodes_total),
        nodes_complete: nodes_total == nodes.len(),
        nodes,
    }
}
