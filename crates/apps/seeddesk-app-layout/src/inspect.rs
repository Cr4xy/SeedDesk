//! AT-SPI/Point-at inspection, bounded inventory, and focus geometry from the placed tree.
//! Uses the same rects as paint and hit-test so screen-reader geometry matches drawn UI and
//! app-call center presses.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget::{Hierarchy, WidgetSource};
use seeddesk_app_ui::inventory::{self, Interaction, Inventory, PointNode};
use seeddesk_app_widgets::date_picker;
use seeddesk_app_widgets::switch;
use seeddesk_ui::accessibility::geometry::FocusGeometry;
use seeddesk_ui::composition::CursorRectangle;
use seeddesk_ui::ButtonState;

use crate::hit::HIT_TEST;
use crate::host::Host;
use crate::paint::{
    BUTTON_DRAW, CHECK_DRAW, FIELD_DRAW, LABEL_DRAW, PANEL_DRAW, PARAGRAPH_DRAW, SCROLLBAR_DRAW,
    SWITCH_DRAW,
};
use crate::tree::{Kind, Node, Tree};

struct Report {
    label: String,
    role: &'static str,
    interactive: bool,
    drawn: WidgetSource,
}

impl<K: Copy + Eq> Tree<K> {
    /// Appends tree nodes under (x, y) outermost-first below the app's window node.
    /// Reports every control and text line, but only containers named via Handle::named.
    pub fn inspect(&self, nodes: &mut Hierarchy, x: f64, y: f64, host: &impl Host<K>) {
        if !self.nodes.is_empty() {
            self.inspect_node(0, nodes, x, y, host);
        }
    }

    fn inspect_node(
        &self,
        index: usize,
        nodes: &mut Hierarchy,
        x: f64,
        y: f64,
        host: &impl Host<K>,
    ) {
        let node = &self.nodes[index];
        if !node.visible.holds(x, y) {
            return;
        }
        if let Some(report) = report(node, host) {
            push(nodes, node, node.visible, &report);
        }
        match &node.kind {
            Kind::Scroll(scroll) => {
                if scroll.bar.is_shown() && scroll.bar.track.holds(x, y) {
                    let report = Report {
                        label: scroll.label.to_string(),
                        role: "scrollbar",
                        interactive: true,
                        drawn: SCROLLBAR_DRAW,
                    };
                    push(nodes, node, scroll.bar.track, &report);
                    return;
                }
            }
            Kind::Split {
                key,
                split: Some(split),
            } if split.grip.holds(x, y) => {
                host.inspect_split(nodes, key, split, x, y);
                return;
            }
            Kind::Field {
                picker: Some((picker, kind)),
                ..
            } => {
                date_picker::inspect_button(
                    nodes,
                    date_picker::button(node.rect),
                    *kind,
                    &host.picker_words(picker),
                    x,
                    y,
                );
            }
            Kind::Custom { key, .. } => {
                host.inspect_custom(nodes, key.as_ref(), node.rect, x, y);
            }
            _ => {}
        }
        for child in self.children(index) {
            self.inspect_node(child, nodes, x, y, host);
        }
    }

    /// Add an inventory probe at every node Point at... reports, cut to
    /// `window`, and the probes the host adds for its custom places.
    pub fn probes(&self, points: &mut Vec<(f64, f64)>, window: Rect, host: &impl Host<K>) {
        let mut probe = |area: Rect| {
            inventory::probe(
                points,
                (area.x, area.y, area.width, area.height),
                (window.x, window.y, window.width, window.height),
            );
        };
        let mut custom = Vec::new();
        for node in &self.nodes {
            if node.visible.is_empty() {
                continue;
            }
            if report(node, host).is_some() {
                probe(node.visible);
            }
            match &node.kind {
                Kind::Scroll(scroll) if scroll.bar.is_shown() => probe(scroll.bar.track),
                Kind::Field {
                    picker: Some(_), ..
                } => probe(date_picker::button(node.rect).intersect(node.visible)),
                Kind::Split {
                    split: Some(split), ..
                } => probe(split.grip.intersect(node.visible)),
                Kind::Custom { key, .. } => custom.push((*key, node.rect)),
                _ => {}
            }
        }
        for (key, area) in custom {
            host.probe_custom(points, key.as_ref(), area);
        }
    }

    /// The interaction facts of an inventory node the tree reported: focus
    /// for its controls, ticks for its check boxes and switches. Nothing for
    /// a node that is not the tree's, which the app answers itself.
    #[must_use]
    pub fn interaction(&self, point: &PointNode, host: &impl Host<K>) -> Option<Interaction> {
        let node = self.reported(&point.role, |area| {
            seeddesk_app_ui::inventory_is_rect!(point, area)
        })?;
        let mut interaction = point.interaction();
        match &node.kind {
            Kind::Check { key, .. } | Kind::Switch { key, .. } => {
                interaction.focused = Some(host.focused(key));
                interaction.checked = Some(host.checked(key));
            }
            Kind::Button { key, .. } | Kind::Field { key, .. } => {
                interaction.focused = Some(host.focused(key));
            }
            _ => {}
        }
        Some(interaction)
    }

    /// Populates reported inventory nodes with Handle::id stable IDs and field values for
    /// AT-SPI/app-call.
    /// Must be called after seeddesk_app_ui::inventory::collect.
    pub fn identify(&self, inventory: &mut Inventory, host: &impl Host<K>) {
        for found in &mut inventory.nodes {
            let Some(node) = self.reported(&found.role, |area| {
                seeddesk_app_ui::inventory_is_rect!(found, area)
            }) else {
                continue;
            };
            if let Some(id) = &node.id {
                found.control_id = Some(id.to_string());
            }
            match &node.kind {
                Kind::Field { key, .. } => {
                    found.value = host.field(key).and_then(|field| field.inventory_value());
                }
                Kind::Check { key, .. } | Kind::Switch { key, .. } => {
                    found.interaction.checked = Some(host.checked(key));
                }
                _ => {}
            }
        }
        inventory.bound();
    }

    /// Where the control with the keys is, for magnifiers to follow, under
    /// the app's stable `identity` for it; off screen when it is scrolled
    /// out of sight, nothing when the tree does not hold it.
    #[must_use]
    pub fn focus_geometry(&self, key: &K, identity: impl Into<String>) -> Option<FocusGeometry> {
        let area = self.visible(key)?;
        Some(if area.is_empty() {
            FocusGeometry::offscreen(identity)
        } else {
            FocusGeometry::visible(
                identity,
                CursorRectangle {
                    x: area.x,
                    y: area.y,
                    width: area.width,
                    height: area.height,
                },
            )
        })
    }

    fn reported(&self, role: &str, at: impl Fn(Rect) -> bool) -> Option<&Node<K>> {
        self.nodes.iter().find(|node| {
            !node.visible.is_empty()
                && report_role(node).is_some_and(|own| own == role)
                && at(node.visible)
        })
    }
}

fn report_role<K>(node: &Node<K>) -> Option<&'static str> {
    match &node.kind {
        Kind::Label { role, .. } => Some(role),
        Kind::Paragraph { .. } => Some("text"),
        Kind::Button { .. } => Some("button"),
        Kind::Check { .. } => Some("checkbox"),
        Kind::Switch { .. } => Some(switch::ROLE),
        Kind::Field { .. } => Some("text-field"),
        Kind::Custom { label, role, .. } => (!label.is_empty()).then_some(*role),
        _ => node.meaning.as_ref().map(|(_, role)| *role),
    }
}

fn report<K>(node: &Node<K>, host: &impl Host<K>) -> Option<Report> {
    let usable = |key: &K| host.state(key) != ButtonState::Disabled;
    let (label, interactive, drawn) = match &node.kind {
        Kind::Label { words, .. } => (words.to_string(), false, LABEL_DRAW),
        Kind::Paragraph { words, .. } => (words.to_string(), false, PARAGRAPH_DRAW),
        Kind::Button { key, label, .. } => (label.to_string(), usable(key), BUTTON_DRAW),
        Kind::Check { key, label } => (label.to_string(), usable(key), CHECK_DRAW),
        Kind::Switch { key, label } => (label.to_string(), usable(key), SWITCH_DRAW),
        Kind::Field { key, .. } => (
            host.field(key)
                .filter(|field| !field.accessibility_secret())
                .map(|field| field.text().to_owned())
                .unwrap_or_default(),
            true,
            FIELD_DRAW,
        ),
        Kind::Custom {
            label, interactive, ..
        } if !label.is_empty() => (label.to_string(), *interactive, PANEL_DRAW),
        Kind::Custom { .. } => return None,
        _ => {
            let (label, _) = node.meaning.as_ref()?;
            (label.to_string(), false, PANEL_DRAW)
        }
    };
    Some(Report {
        label,
        role: report_role(node)?,
        interactive,
        drawn,
    })
}

fn push<K>(nodes: &mut Hierarchy, node: &Node<K>, area: Rect, report: &Report) {
    let mut sources: Vec<WidgetSource> = node.sources.to_vec();
    // A custom place is drawn by the app, whose sites name where.
    if !matches!(node.kind, Kind::Custom { .. }) || node.sources.is_empty() {
        sources.push(report.drawn);
    }
    if report.interactive {
        sources.push(HIT_TEST);
    }
    nodes.push_rect(
        report.label.as_str(),
        report.role,
        report.interactive,
        area,
        &sources,
    );
}
