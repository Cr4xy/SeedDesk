//! Hit testing and focus order read the last placement's rects clipped by all enclosing scrolls, so
//! partially scrolled controls only take presses where visible.

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::date_picker;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;

use crate::tree::{Kind, Node, Tree};

pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

impl<K: Copy + Eq> Tree<K> {
    /// The identity of what takes a press at a point: the innermost, latest
    /// drawn control, picker button, scrollbar, divider or keyed custom
    /// place there, or nothing.
    #[must_use]
    pub fn hit(&self, x: f64, y: f64) -> Option<K> {
        let mut found = None;
        // A divider's grip reaches over the edges of both panes, so it takes
        // the press before anything in them.
        let mut grip = None;
        for node in &self.nodes {
            if !node.visible.holds(x, y) {
                continue;
            }
            if let Some(key) = hit_in(node, x, y) {
                if matches!(node.kind, Kind::Split { .. }) {
                    grip = Some(key);
                } else {
                    found = Some(key);
                }
            }
        }
        grip.or(found)
    }

    /// Where a node stands, by its identity: a picker's button, a scroll's
    /// scrollbar track, a divider's grip, or the node's whole rectangle.
    #[must_use]
    pub fn rect(&self, key: &K) -> Option<Rect> {
        self.nodes.iter().find_map(|node| match &node.kind {
            Kind::Field {
                picker: Some((picker, _)),
                ..
            } if picker == key => Some(date_picker::button(node.rect)),
            Kind::Scroll(scroll) if scroll.key.as_ref() == Some(key) => Some(scroll.bar.track),
            Kind::Split {
                key: own,
                split: Some(split),
            } if own == key => Some(split.grip),
            _ => (node.key() == Some(key)).then_some(node.rect),
        })
    }

    #[must_use]
    pub fn visible(&self, key: &K) -> Option<Rect> {
        self.nodes
            .iter()
            .find(|node| node.key() == Some(key))
            .map(|node| node.visible)
    }

    /// Where a field's words stand, for the app's field input host to
    /// measure its line in: the same box the painter draws them in.
    #[must_use]
    pub fn field_content(&self, key: &K) -> Option<Rect> {
        self.nodes.iter().find_map(|node| match &node.kind {
            Kind::Field {
                key: own, picker, ..
            } if own == key => Some(crate::paint::field_content(node.rect, picker.is_some())),
            _ => None,
        })
    }

    #[must_use]
    pub fn scrollbar(&self, key: &K) -> Option<(Scrollbar, Extent)> {
        self.nodes.iter().find_map(|node| match &node.kind {
            Kind::Scroll(scroll) if scroll.key.as_ref() == Some(key) => {
                Some((scroll.bar, scroll.extent))
            }
            _ => None,
        })
    }

    /// The room a scroll's content is shown in, without its scrollbar.
    #[must_use]
    pub fn viewport(&self, key: &K) -> Option<Rect> {
        self.nodes.iter().find_map(|node| match &node.kind {
            Kind::Scroll(scroll) if scroll.key.as_ref() == Some(key) => {
                Some(scroll.viewport.intersect(node.visible))
            }
            _ => None,
        })
    }

    /// Where the node given this stable identity ([`crate::Handle::id`])
    /// stands: a label or a container, which no press identifies.
    #[must_use]
    pub fn rect_by_id(&self, id: &str) -> Option<Rect> {
        self.nodes
            .iter()
            .find(|node| node.id.as_deref() == Some(id))
            .map(|node| node.rect)
    }

    /// The innermost keyed scroll whose viewport or scrollbar holds a point:
    /// where a wheel turned there goes.
    #[must_use]
    pub fn scroll_at(&self, x: f64, y: f64) -> Option<K> {
        let mut found = None;
        for node in &self.nodes {
            if let Kind::Scroll(scroll) = &node.kind {
                if node.visible.holds(x, y) && scroll.key.is_some() {
                    found = scroll.key;
                }
            }
        }
        found
    }

    #[must_use]
    pub fn over(&self, key: &K, x: f64, y: f64) -> bool {
        self.nodes
            .iter()
            .any(|node| node.key() == Some(key) && node.visible.holds(x, y))
    }

    /// Every pressable thing and the part of it that is shown: what a
    /// [`seeddesk_ui::moved_controls::MovedControls`] observes ([`crate::Controls::observe`]).
    #[must_use]
    pub fn targets(&self) -> Vec<(K, Rect)> {
        let mut targets = Vec::new();
        for node in &self.nodes {
            match &node.kind {
                Kind::Field {
                    key,
                    picker: Some((picker, _)),
                    ..
                } => {
                    targets.push((*key, node.visible));
                    targets.push((
                        *picker,
                        date_picker::button(node.rect).intersect(node.visible),
                    ));
                }
                Kind::Scroll(scroll) => {
                    if let Some(key) = scroll.key {
                        targets.push((key, scroll.bar.track.intersect(node.visible)));
                    }
                }
                Kind::Split {
                    key,
                    split: Some(split),
                } => targets.push((*key, split.grip.intersect(node.visible))),
                Kind::Custom {
                    key: Some(key),
                    interactive: true,
                    ..
                }
                | Kind::Button { key, .. }
                | Kind::Check { key, .. }
                | Kind::Switch { key, .. }
                | Kind::Field { key, .. } => targets.push((*key, node.visible)),
                _ => {}
            }
        }
        targets.retain(|(_, area)| !area.is_empty());
        targets
    }

    /// The controls Tab steps through, in the order the tree holds them:
    /// fields, buttons, check boxes and switches the window shows any of.
    #[must_use]
    pub fn focus_order(&self) -> Vec<K> {
        self.nodes
            .iter()
            .filter(|node| !node.rect.is_empty())
            .filter_map(|node| match &node.kind {
                Kind::Button { key, .. }
                | Kind::Check { key, .. }
                | Kind::Switch { key, .. }
                | Kind::Field { key, .. } => Some(*key),
                _ => None,
            })
            .collect()
    }

    /// The control Tab (`forward`) or Shift+Tab moves the keys to from
    /// `from`, skipping those `usable` refuses and going round at the ends;
    /// from nothing, the first or the last.
    #[must_use]
    pub fn next_focus(
        &self,
        from: Option<&K>,
        forward: bool,
        usable: impl Fn(&K) -> bool,
    ) -> Option<K> {
        let mut order = self.focus_order();
        order.retain(|key| usable(key));
        if !forward {
            order.reverse();
        }
        let start = from
            .and_then(|from| order.iter().position(|key| key == from))
            .map_or(0, |at| at + 1);
        (!order.is_empty()).then(|| order[start % order.len()])
    }
}

fn hit_in<K: Copy>(node: &Node<K>, x: f64, y: f64) -> Option<K> {
    match &node.kind {
        Kind::Button { key, .. }
        | Kind::Check { key, .. }
        | Kind::Switch { key, .. }
        | Kind::Custom { key: Some(key), .. } => Some(*key),
        Kind::Field { key, picker, .. } => Some(match picker {
            Some((picker, _)) if date_picker::button(node.rect).holds(x, y) => *picker,
            _ => *key,
        }),
        Kind::Scroll(scroll) => scroll
            .key
            .filter(|_| scroll.bar.is_shown() && scroll.bar.track.holds(x, y)),
        Kind::Split {
            key,
            split: Some(split),
        } => split.grip.holds(x, y).then_some(*key),
        _ => None,
    }
}
