//! Flat pre-order node vector where containers store their exclusive end index and node 0 is the
//! root.
//! Every node caches the rect from the last `Tree::place` so painting, hit testing, and inspection
//! share one layout.

use std::borrow::Cow;

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::Align;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_widgets::controls::{ButtonStyle, Look};
use seeddesk_app_widgets::date_picker;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView};
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::split_pane::Split;
use seeddesk_app_widgets::theme;

pub type Words = Cow<'static, str>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Length {
    #[default]
    Hug,
    Fixed(i32),
    /// A share of what is left once every other child of its row or column
    /// has its room, in proportion to the weight.
    Fill(u16),
}

/// Room kept inside a [`Tree::padding`], on the sides a line starts and ends
/// on in the current layout direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Insets {
    pub start: i32,
    pub top: i32,
    pub end: i32,
    pub bottom: i32,
}

impl Insets {
    #[must_use]
    pub const fn all(room: i32) -> Self {
        Self::xy(room, room)
    }

    #[must_use]
    pub const fn xy(across: i32, down: i32) -> Self {
        Self {
            start: across,
            top: down,
            end: across,
            bottom: down,
        }
    }
}

/// Where a row's or column's children stand along it when none of them fills
/// it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Main {
    #[default]
    Start,
    Centre,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cross {
    Start,
    Centre,
    End,
    Stretch,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Scroll<K> {
    pub key: Option<K>,
    pub view: ScrollView,
    pub label: Words,
    pub viewport: Rect,
    pub extent: Extent,
    pub bar: Scrollbar,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind<K> {
    Row {
        gap: i32,
        main: Main,
        cross: Cross,
    },
    Column {
        gap: i32,
        main: Main,
        cross: Cross,
    },
    Stack,
    Padding(Insets),
    Wrap {
        gap: i32,
        line_gap: i32,
    },
    Scroll(Box<Scroll<K>>),
    Split {
        key: K,
        split: Option<Split>,
    },
    Spacer,
    Label {
        words: Words,
        size: f32,
        colour: u32,
        align: Align,
        role: &'static str,
    },
    Paragraph {
        words: Words,
        size: f32,
        colour: u32,
        lines: Vec<String>,
    },
    Button {
        key: K,
        label: Words,
        style: ButtonStyle,
    },
    Check {
        key: K,
        label: Words,
    },
    Switch {
        key: K,
        label: Words,
    },
    Field {
        key: K,
        hint: Words,
        picker: Option<(K, date_picker::Kind)>,
    },
    Custom {
        key: Option<K>,
        label: Words,
        role: &'static str,
        interactive: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Node<K> {
    pub kind: Kind<K>,
    pub width: Length,
    pub height: Length,
    pub min: (i32, i32),
    pub max: (i32, i32),
    /// One past the last node inside this one.
    pub end: usize,
    /// What a container is called and what it is, for Point at...; a
    /// container without one is only geometry and is not reported.
    pub meaning: Option<(Words, &'static str)>,
    /// The app's own sites for this node: where it is defined, and where what
    /// a press on it does is done.
    pub sources: &'static [WidgetSource],
    /// The app's stable identity for the inventory, independent of the words
    /// shown.
    pub id: Option<Words>,
    pub background: Option<u32>,
    pub rule_above: Option<u32>,
    pub rect: Rect,
    /// The part of it every scroll and container around it shows.
    pub visible: Rect,
}

impl<K> Node<K> {
    const fn new(kind: Kind<K>, end: usize) -> Self {
        Self {
            kind,
            width: Length::Hug,
            height: Length::Hug,
            min: (0, 0),
            max: (i32::MAX, i32::MAX),
            end,
            meaning: None,
            sources: &[],
            id: None,
            background: None,
            rule_above: None,
            rect: Rect::EMPTY,
            visible: Rect::EMPTY,
        }
    }

    pub fn key(&self) -> Option<&K> {
        match &self.kind {
            Kind::Button { key, .. }
            | Kind::Check { key, .. }
            | Kind::Switch { key, .. }
            | Kind::Field { key, .. }
            | Kind::Split { key, .. } => Some(key),
            Kind::Custom { key, .. } => key.as_ref(),
            Kind::Scroll(scroll) => scroll.key.as_ref(),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tree<K> {
    pub(crate) nodes: Vec<Node<K>>,
    /// Each node's natural size at the width it was last asked about, for
    /// the length of one layout pass.
    pub(crate) sizes: Sizes,
}

impl<K> Default for Tree<K> {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-pass natural-size cache avoiding exponential re-measurement; excluded from Tree Clone and
/// PartialEq.
#[derive(Default)]
pub(crate) struct Sizes(std::cell::RefCell<std::collections::HashMap<(usize, i32), (i32, i32)>>);

impl Sizes {
    pub fn reset(&self) {
        self.0.borrow_mut().clear();
    }

    pub fn get(&self, index: usize, width: i32) -> Option<(i32, i32)> {
        self.0.borrow().get(&(index, width)).copied()
    }

    pub fn put(&self, index: usize, width: i32, size: (i32, i32)) {
        self.0.borrow_mut().insert((index, width), size);
    }

    #[cfg(test)]
    pub fn measured(&self) -> usize {
        self.0.borrow().len()
    }
}

impl Clone for Sizes {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for Sizes {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for Sizes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Sizes")
    }
}

impl<K> Tree<K> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            sizes: Sizes::default(),
        }
    }

    pub fn clear(&mut self) {
        self.nodes.clear();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn container(&mut self, kind: Kind<K>, children: impl FnOnce(&mut Self)) -> Handle<'_, K> {
        let index = self.nodes.len();
        self.nodes.push(Node::new(kind, index + 1));
        children(self);
        self.nodes[index].end = self.nodes.len();
        Handle { tree: self, index }
    }

    fn leaf(&mut self, kind: Kind<K>) -> Handle<'_, K> {
        let index = self.nodes.len();
        self.nodes.push(Node::new(kind, index + 1));
        Handle { tree: self, index }
    }

    /// Children side by side along a line, `gap` apart, in the current layout
    /// direction. Children that do not fit are given what is left, the last
    /// first, so nothing reaches outside the row.
    pub fn row(&mut self, gap: i32, children: impl FnOnce(&mut Self)) -> Handle<'_, K> {
        self.container(
            Kind::Row {
                gap,
                main: Main::Start,
                cross: Cross::Centre,
            },
            children,
        )
    }

    /// Children one above the other, `gap` apart, each as wide as the column.
    pub fn column(&mut self, gap: i32, children: impl FnOnce(&mut Self)) -> Handle<'_, K> {
        self.container(
            Kind::Column {
                gap,
                main: Main::Start,
                cross: Cross::Stretch,
            },
            children,
        )
    }

    /// Children over one another in the same room, the later ones on top.
    pub fn stack(&mut self, children: impl FnOnce(&mut Self)) -> Handle<'_, K> {
        self.container(Kind::Stack, children)
    }

    pub fn padding(&mut self, insets: Insets, children: impl FnOnce(&mut Self)) -> Handle<'_, K> {
        self.container(Kind::Padding(insets), children)
    }

    /// Children along a line that carries on below when the next one does not
    /// fit: buttons, chips and toolbars that wrap rather than overflow
    /// ("Content that does not fit" in `DESIGN_PHILOSOPHY.md`).
    pub fn wrap(
        &mut self,
        gap: i32,
        line_gap: i32,
        children: impl FnOnce(&mut Self),
    ) -> Handle<'_, K> {
        self.container(Kind::Wrap { gap, line_gap }, children)
    }

    /// Vertical viewport with a pre-reserved scrollbar gutter so content does not shift on
    /// overflow.
    /// Set `Handle::scrollbar` for Point-at reporting and `Handle::key` to handle scrollbar
    /// presses.
    pub fn scroll(&mut self, view: ScrollView, children: impl FnOnce(&mut Self)) -> Handle<'_, K> {
        self.container(
            Kind::Scroll(Box::new(Scroll {
                key: None,
                view,
                label: Cow::Borrowed(""),
                viewport: Rect::EMPTY,
                extent: Extent::default(),
                bar: Scrollbar::NONE,
            })),
            children,
        )
    }

    /// Two panes around a shared `SplitPane` divider laid out by `Host::split`; `key` reports grip
    /// presses.
    pub fn split(
        &mut self,
        key: K,
        first: impl FnOnce(&mut Self),
        second: impl FnOnce(&mut Self),
    ) -> Handle<'_, K> {
        self.container(Kind::Split { key, split: None }, |tree| {
            first(tree);
            second(tree);
        })
    }

    pub fn spacer(&mut self) -> Handle<'_, K> {
        self.leaf(Kind::Spacer)
    }

    /// One line of words, shortened with an ellipsis when it is given less
    /// room than it needs; its whole text still copies.
    pub fn label(&mut self, words: impl Into<Words>) -> Handle<'_, K> {
        self.leaf(Kind::Label {
            words: words.into(),
            size: theme::text_size(),
            colour: theme::role_text(),
            align: Align::Start,
            role: "text",
        })
    }

    /// Words wrapped onto as many lines as the room's width needs; the rows
    /// copy as the paragraph ran.
    pub fn paragraph(&mut self, words: impl Into<Words>) -> Handle<'_, K> {
        self.leaf(Kind::Paragraph {
            words: words.into(),
            size: theme::text_size(),
            colour: theme::role_text(),
            lines: Vec::new(),
        })
    }

    /// Shared button (plain style unless `Handle::style` is set); `Host::state` provides its state.
    pub fn button(&mut self, key: K, label: impl Into<Words>) -> Handle<'_, K> {
        self.leaf(Kind::Button {
            key,
            label: label.into(),
            style: ButtonStyle::standard(Look::Plain),
        })
    }

    /// The shared check box; [`Host::checked`] says whether it is ticked.
    ///
    /// [`Host::checked`]: crate::Host::checked
    pub fn check(&mut self, key: K, label: impl Into<Words>) -> Handle<'_, K> {
        self.leaf(Kind::Check {
            key,
            label: label.into(),
        })
    }

    /// The shared switch; [`Host::checked`] says whether it is on.
    ///
    /// [`Host::checked`]: crate::Host::checked
    pub fn switch(&mut self, key: K, label: impl Into<Words>) -> Handle<'_, K> {
        self.leaf(Kind::Switch {
            key,
            label: label.into(),
        })
    }

    /// Shared field box around `Host::field`; text stands in `Tree::field_content`, which the input
    /// host also uses to measure its line.
    pub fn field(&mut self, key: K) -> Handle<'_, K> {
        self.leaf(Kind::Field {
            key,
            hint: Cow::Borrowed(""),
            picker: None,
        })
    }

    /// Custom escape-hatch node drawn by `Host::paint_custom` and described by
    /// `Host::inspect_custom`.
    /// Needs a `key` for `Tree::hit` presses and `Handle::named` for Point-at reporting.
    pub fn custom(&mut self, key: Option<K>) -> Handle<'_, K> {
        self.leaf(Kind::Custom {
            key,
            label: Cow::Borrowed(""),
            role: "group",
            interactive: false,
        })
    }
}

/// The node just written, for saying more about it. Every setter applies to
/// the kinds of node it names and leaves the others as they were.
pub struct Handle<'t, K> {
    tree: &'t mut Tree<K>,
    index: usize,
}

impl<K> Handle<'_, K> {
    fn node(&mut self) -> &mut Node<K> {
        &mut self.tree.nodes[self.index]
    }

    pub fn width(mut self, width: Length) -> Self {
        self.node().width = width;
        self
    }

    pub fn height(mut self, height: Length) -> Self {
        self.node().height = height;
        self
    }

    pub fn fixed_width(self, width: i32) -> Self {
        self.width(Length::Fixed(width))
    }

    pub fn fixed_height(self, height: i32) -> Self {
        self.height(Length::Fixed(height))
    }

    pub fn fill_width(self) -> Self {
        self.width(Length::Fill(1))
    }

    pub fn fill_height(self) -> Self {
        self.height(Length::Fill(1))
    }

    /// Never narrower than this, room permitting.
    pub fn min_width(mut self, width: i32) -> Self {
        self.node().min.0 = width;
        self
    }

    pub fn max_width(mut self, width: i32) -> Self {
        self.node().max.0 = width;
        self
    }

    /// Never shorter than this, room permitting.
    pub fn min_height(mut self, height: i32) -> Self {
        self.node().min.1 = height;
        self
    }

    pub fn max_height(mut self, height: i32) -> Self {
        self.node().max.1 = height;
        self
    }

    /// What a container or a custom place is called and what role it plays,
    /// for Point at... and the inventory: `("Countdown settings", "group")`.
    pub fn named(mut self, label: impl Into<Words>, role: &'static str) -> Self {
        let label = label.into();
        match &mut self.node().kind {
            Kind::Custom {
                label: own,
                role: own_role,
                ..
            } => {
                *own = label;
                *own_role = role;
            }
            _ => self.node().meaning = Some((label, role)),
        }
        self
    }

    /// The app's sites for this node, reported by Point at... beside the
    /// shared painter and hit test: where the app defines it and where it
    /// acts on a press. Keep it to two; a report carries four sites.
    pub fn sources(mut self, sources: &'static [WidgetSource]) -> Self {
        self.node().sources = sources;
        self
    }

    /// A stable identity for the inventory, the screen reader and app-call
    /// presses, independent of the words shown and of where it stands.
    pub fn id(mut self, id: impl Into<Words>) -> Self {
        self.node().id = Some(id.into());
        self
    }

    pub fn background(mut self, colour: u32) -> Self {
        self.node().background = Some(colour);
        self
    }

    /// A one-pixel line in `colour` along its top edge.
    pub fn rule_above(mut self, colour: u32) -> Self {
        self.node().rule_above = Some(colour);
        self
    }

    pub fn main(mut self, align: Main) -> Self {
        if let Kind::Row { main, .. } | Kind::Column { main, .. } = &mut self.node().kind {
            *main = align;
        }
        self
    }

    pub fn cross(mut self, align: Cross) -> Self {
        if let Kind::Row { cross, .. } | Kind::Column { cross, .. } = &mut self.node().kind {
            *cross = align;
        }
        self
    }

    pub fn size(mut self, pixels: f32) -> Self {
        if let Kind::Label { size, .. } | Kind::Paragraph { size, .. } = &mut self.node().kind {
            *size = pixels;
        }
        self
    }

    /// A label's or paragraph's colour, from a theme role.
    pub fn colour(mut self, ink: u32) -> Self {
        if let Kind::Label { colour, .. } | Kind::Paragraph { colour, .. } = &mut self.node().kind {
            *colour = ink;
        }
        self
    }

    pub fn align(mut self, to: Align) -> Self {
        if let Kind::Label { align, .. } = &mut self.node().kind {
            *align = to;
        }
        self
    }

    /// What a label is to Point at...: `"text"` unless it is a `"heading"`
    /// or something else.
    pub fn role(mut self, what: &'static str) -> Self {
        if let Kind::Label { role, .. } = &mut self.node().kind {
            *role = what;
        }
        self
    }

    pub fn style(mut self, look: ButtonStyle) -> Self {
        if let Kind::Button { style, .. } = &mut self.node().kind {
            *style = look;
        }
        self
    }

    pub fn hint(mut self, words: impl Into<Words>) -> Self {
        if let Kind::Field { hint, .. } = &mut self.node().kind {
            *hint = words.into();
        }
        self
    }

    pub fn picker(mut self, key: K, kind: date_picker::Kind) -> Self {
        if let Kind::Field { picker, .. } = &mut self.node().kind {
            *picker = Some((key, kind));
        }
        self
    }

    /// The identity a press on a scroll's scrollbar reports, or on a custom
    /// place.
    pub fn key(mut self, identity: K) -> Self {
        match &mut self.node().kind {
            Kind::Scroll(scroll) => scroll.key = Some(identity),
            Kind::Custom { key, .. } => *key = Some(identity),
            _ => {}
        }
        self
    }

    pub fn scrollbar(mut self, label: impl Into<Words>) -> Self {
        if let Kind::Scroll(scroll) = &mut self.node().kind {
            scroll.label = label.into();
        }
        self
    }

    /// Whether a custom place takes presses, as Point at... reports it.
    pub fn interactive(mut self, takes_presses: bool) -> Self {
        if let Kind::Custom { interactive, .. } = &mut self.node().kind {
            *interactive = takes_presses;
        }
        self
    }
}
