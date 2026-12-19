//! Shared tab-strip layout, painting, hit-testing, wheel/key navigation, and Point-at inspection;
//! windows retain selection, pointer, and scroll state.
//! Chosen tab always stays wholly visible when scrolled, new-tab button stays after the last tab,
//! and `TabStyle::scaled` handles buffer-pixel windows.

use seeddesk_app_ui::inventory::PointNode;
use seeddesk_app_ui::ButtonPalette;
use seeddesk_ui::{ButtonState, TextFieldModifiers};

use seeddesk_ui::appearance::skin::{self, Corners};

use crate::canvas::Canvas;
use crate::controls::{self, Bevel, ButtonEdge, ButtonStyle, Look};
use crate::geom::Rect;
use crate::icon::{self, Common};
use crate::keys::Key;
use crate::looks;
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{Hierarchy, WidgetNode, WidgetRegion, WidgetSource};
use crate::widget_source;

pub const LAYOUT: WidgetSource = widget_source!(Definition);
pub const DRAW: WidgetSource = widget_source!(Draw);
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

#[must_use]
pub fn chosen_face() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.tabs_chosen_face.argb())
}

#[must_use]
pub fn accent() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.tabs_accent.argb())
}

pub const BEVELLED_TAB: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .tabs_bevelled_tab
    .argb();

pub const DOCUMENT_GROUND: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .tabs_document_ground
    .argb();

pub const SEPARATOR: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .tabs_separator
    .argb();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tab<'a> {
    pub label: &'a str,
    /// What **Point at...** calls it, where that says more than its label —
    /// a document's whole path rather than its file name.
    pub name: Option<&'a str>,
    /// A dot before the label in this colour: something in the tab is waiting
    /// to be looked at — unsaved work, or a bell that rang behind another tab.
    pub mark: Option<u32>,
    pub chosen: bool,
    pub state: ButtonState,
    pub close: ButtonState,
    pub focused: bool,
}

impl<'a> Tab<'a> {
    #[must_use]
    pub const fn new(label: &'a str) -> Self {
        Self {
            label,
            name: None,
            mark: None,
            chosen: false,
            state: ButtonState::Idle,
            close: ButtonState::Idle,
            focused: false,
        }
    }

    #[must_use]
    pub const fn chosen(mut self, chosen: bool) -> Self {
        self.chosen = chosen;
        self
    }

    #[must_use]
    pub const fn named(mut self, name: &'a str) -> Self {
        self.name = Some(name);
        self
    }

    #[must_use]
    pub const fn marked(mut self, mark: Option<u32>) -> Self {
        self.mark = mark;
        self
    }

    #[must_use]
    pub const fn state(mut self, state: ButtonState) -> Self {
        self.state = state;
        self
    }

    #[must_use]
    pub const fn close_state(mut self, state: ButtonState) -> Self {
        self.close = state;
        self
    }

    #[must_use]
    pub const fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// What **Point at...** calls this tab.
    #[must_use]
    pub fn spoken(&self) -> &'a str {
        self.name.unwrap_or(self.label)
    }
}

/// How wide each tab is while the strip has room for them all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabWidth {
    Fixed(i32),
    Label { maximum: i32 },
    Share { maximum: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabShape {
    Square,
    /// Rounded along its top and standing on the strip's bottom edge, the way
    /// a folder's tab does.
    Rounded {
        radius: i32,
    },
    /// Standing out of the strip on a bevel, lit along its top and left. The
    /// chosen one is open along its bottom into the page below it.
    Bevelled {
        thickness: i32,
        light: u32,
        shadow: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accent {
    pub edge: Edge,
    pub thickness: i32,
    pub colour: u32,
}

/// Tab-strip styling and layout metrics; windows customize a preset (`standard`, `bevelled`,
/// `document`) here rather than drawing custom strips.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabStyle {
    pub ground: u32,
    /// The line along the strip's bottom that every tab but the chosen one
    /// stands on.
    pub seam: Option<u32>,
    /// A tab that is not chosen: at rest, held down, and switched off. One
    /// under the pointer is the resting face with the desktop's hover tint.
    pub faces: ButtonPalette,
    /// The chosen tab's face, which is the colour of the page below it in a
    /// strip whose tabs stand on it.
    pub chosen: u32,
    pub shape: TabShape,
    pub accent: Accent,
    /// A short line at the right of every tab that is not chosen.
    pub separator: Option<u32>,
    pub label: u32,
    pub label_chosen: u32,
    pub label_disabled: u32,
    pub label_size: f32,
    pub align: Align,
    pub padding: i32,
    pub focus: u32,
    /// The side of the dot a tab waiting to be looked at wears.
    pub dot: i32,
    /// The side of a tab's close mark, in a strip whose tabs close.
    pub close: Option<i32>,
    /// How round the face a close mark or the new-tab button wears under the
    /// pointer is.
    pub radius: i32,
    pub width: TabWidth,
    /// The narrowest a tab ever is: below this the strip scrolls instead.
    pub minimum: i32,
    pub inset: i32,
    pub top: i32,
    /// How many of the pixels this style is measured in make one logical
    /// pixel: one, unless [`TabStyle::scaled`] says otherwise.
    pub scale: i32,
}

impl TabStyle {
    /// Default repository-window page strip: flat tabs on window chrome with a bottom seam and an
    /// accented chosen tab.
    #[must_use]
    pub fn standard() -> Self {
        Self {
            ground: theme::role_chrome(),
            seam: Some(theme::role_divider()),
            faces: ButtonPalette::new(
                theme::role_chrome(),
                theme::button_pressed(),
                theme::role_chrome(),
            ),
            chosen: chosen_face(),
            shape: TabShape::Square,
            accent: Accent {
                edge: Edge::Bottom,
                thickness: seeddesk_ui::appearance::metric(2),
                colour: accent(),
            },
            separator: None,
            label: theme::role_text_muted(),
            label_chosen: theme::role_text_strong(),
            label_disabled: theme::role_text_disabled(),
            label_size: theme::text_size(),
            align: Align::Centre,
            padding: seeddesk_ui::appearance::metric(12),
            focus: theme::field_edge_focused(),
            dot: 6,
            close: None,
            radius: theme::role_radius(),
            width: TabWidth::Label { maximum: i32::MAX },
            minimum: seeddesk_ui::appearance::metric(64),
            inset: 0,
            top: 0,
            scale: 1,
        }
    }

    /// Bevelled strip using `theme::bevel`: chosen tab uses the page colour, opens along its bottom
    /// edge into the page, and is accented on top.
    #[must_use]
    pub fn bevelled() -> Self {
        let bevel = theme::bevel();
        Self {
            faces: ButtonPalette::new(
                role_bevelled_tab(),
                theme::button_pushed(),
                theme::role_button_disabled(),
            ),
            chosen: seeddesk_ui::appearance::color(
                theme::role_background(),
                seeddesk_ui::appearance::Role::Selection,
            ),
            shape: TabShape::Bevelled {
                thickness: bevel.thickness,
                light: bevel.light,
                shadow: bevel.shadow,
            },
            accent: Accent {
                edge: Edge::Top,
                thickness: 2,
                colour: theme::field_edge_focused(),
            },
            padding: theme::role_padding() * 2,
            minimum: 90,
            inset: theme::role_padding(),
            top: 2,
            ..Self::standard()
        }
    }

    /// Closable document tabs rounded on top with a top accent on the chosen tab; close marks show
    /// only on the chosen or hovered tab.
    #[must_use]
    pub fn document() -> Self {
        Self {
            chosen: theme::role_chrome(),
            shape: TabShape::Rounded {
                radius: seeddesk_ui::appearance::theme::with(|t| t.shape.widgets.tabs_radius),
            },
            accent: Accent {
                edge: Edge::Top,
                thickness: 2,
                colour: theme::field_edge_focused(),
            },
            separator: Some(role_separator()),
            label_chosen: theme::role_text(),
            align: Align::Left,
            padding: 10,
            close: Some(16),
            width: TabWidth::Label { maximum: 240 },
            minimum: 96,
            ..Self::standard().on(role_document_ground())
        }
    }

    /// The same strip standing on `ground`: a tab that is not chosen lies
    /// flat on it until the pointer comes to it.
    #[must_use]
    pub fn on(mut self, ground: u32) -> Self {
        self.ground = ground;
        self.faces = ButtonPalette::new(ground, self.faces.face(ButtonState::Pressed), ground);
        self
    }

    /// The same style for a window that lays itself out in buffer pixels,
    /// `scale` of them to the logical pixel: every measurement multiplied out,
    /// so the strip is the same size on the screen as everybody else's.
    #[must_use]
    pub fn scaled(self, scale: i32) -> Self {
        let scale = scale.max(1);
        let times = |value: i32| value.saturating_mul(scale);
        Self {
            shape: match self.shape {
                TabShape::Square => TabShape::Square,
                TabShape::Rounded { radius } => TabShape::Rounded {
                    radius: times(radius),
                },
                TabShape::Bevelled {
                    thickness,
                    light,
                    shadow,
                } => TabShape::Bevelled {
                    thickness: times(thickness),
                    light,
                    shadow,
                },
            },
            accent: Accent {
                thickness: times(self.accent.thickness),
                ..self.accent
            },
            label_size: self.label_size * scale as f32,
            padding: times(self.padding),
            dot: times(self.dot),
            close: self.close.map(times),
            radius: times(self.radius),
            width: match self.width {
                TabWidth::Fixed(width) => TabWidth::Fixed(times(width)),
                TabWidth::Label { maximum } => TabWidth::Label {
                    maximum: times(maximum),
                },
                TabWidth::Share { maximum } => TabWidth::Share {
                    maximum: times(maximum),
                },
            },
            minimum: times(self.minimum),
            inset: times(self.inset),
            top: times(self.top),
            scale: self.scale.saturating_mul(scale),
            ..self
        }
    }

    #[must_use]
    pub fn ink(&self, tab: &Tab<'_>) -> u32 {
        if tab.state == ButtonState::Disabled {
            self.label_disabled
        } else if tab.chosen {
            self.label_chosen
        } else {
            self.label
        }
    }

    /// The face a close mark or the new-tab button wears while the pointer is
    /// on it: the shared flat button face, for a control standing inside the
    /// edge of another one.
    fn mark_button(&self) -> ButtonStyle {
        ButtonStyle {
            edge: ButtonEdge::Flat {
                radius: self.radius,
            },
            ..ButtonStyle::standard(Look::Plain)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    pub new_tab: bool,
    /// Room at the strip's right end kept for the window's own controls, which
    /// the tabs never run under.
    pub trailing: i32,
    /// How far along the strip has been scrolled, as the window last kept it.
    /// The strip keeps it within what it can scroll, and moves it however far
    /// it has to for the chosen tab to stand wholly on it.
    pub scroll: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub index: usize,
    /// The whole tab, which can stand partly outside the strip while the
    /// strip is scrolled.
    pub area: Rect,
    /// The part of it that is on the strip, which is what the pointer can
    /// reach and what **Point at...** names.
    pub visible: Rect,
    pub label: Rect,
    pub dot: Option<Rect>,
    pub close: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Tab(usize),
    Close(usize),
    NewTab,
    Empty,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabStrip {
    /// The whole strip, which its ground and seam cover.
    pub area: Rect,
    /// The part of it the tabs are seen through.
    pub view: Rect,
    pub slots: Vec<Slot>,
    pub new_tab: Option<Rect>,
    pub empty: Option<Rect>,
    /// How far along the tabs are scrolled, and the furthest they can be.
    pub offset: i32,
    pub travel: i32,
    pub chosen: Option<usize>,
    pub scale: i32,
}

#[must_use]
pub fn lay_out(
    text: &Text,
    area: Rect,
    tabs: &[Tab<'_>],
    style: &TabStyle,
    placement: Placement,
) -> TabStrip {
    let scale = style.scale.max(1);
    // Everything is worked out in whole logical pixels and multiplied out
    // last, so a strip at twice the scale is the same strip twice the size.
    let logical = |value: i32| value.div_euclid(scale);
    let top = area.y + style.top.min(area.height);
    let height = (area.bottom() - top).max(0);
    let start = area.x + style.inset.min(area.width);
    let end = (area.right() - placement.trailing.max(0)).max(start);
    let new_side = if placement.new_tab {
        height.min(end - start)
    } else {
        0
    };
    let room = (end - start - new_side).max(0);

    let count = tabs.len();
    let widths = widths(text, tabs, style, logical(room));
    let content: i32 = widths.iter().sum::<i32>() * scale;
    let travel = (content - room).max(0);
    let chosen = tabs.iter().position(|tab| tab.chosen);

    let mut offset = placement.scroll.clamp(0, travel);
    if let Some(index) = chosen {
        let left = widths[..index].iter().sum::<i32>() * scale;
        let right = left + widths[index] * scale;
        if right > offset + room {
            offset = right - room;
        }
        if left < offset {
            offset = left;
        }
    }
    offset = offset.clamp(0, travel);

    let view = Rect::new(start, top, room, height);
    let mut slots = Vec::with_capacity(count);
    let mut x = start - offset;
    for (index, (tab, width)) in tabs.iter().zip(&widths).enumerate() {
        let width = width * scale;
        let area = Rect::new(x, top, width, height);
        slots.push(slot(index, area, view, tab, style));
        x += width;
    }

    let after = (start + content - offset).min(start + room);
    let new_tab = placement
        .new_tab
        .then(|| Rect::new(after, top, new_side, height));
    let used = new_tab.map_or(after, Rect::right);
    let empty = (used < end).then(|| Rect::new(used, top, end - used, height));
    TabStrip {
        area,
        view,
        slots,
        new_tab,
        empty,
        offset,
        travel,
        chosen,
        scale,
    }
}

/// How wide every tab is, in whole logical pixels, for a strip with `room`
/// logical pixels for them.
fn widths(text: &Text, tabs: &[Tab<'_>], style: &TabStyle, room: i32) -> Vec<i32> {
    let scale = style.scale.max(1);
    let logical = |value: i32| value.div_euclid(scale);
    let minimum = logical(style.minimum).max(1);
    let count = i32::try_from(tabs.len()).unwrap_or(i32::MAX).max(1);
    // An even share of the room, to the pixel: what is left over a whole
    // division is spread over the tabs, so a strip shared out ends where it
    // should.
    let shared = |index: usize| {
        let index = i32::try_from(index).unwrap_or(i32::MAX);
        room.saturating_mul(index + 1) / count - room.saturating_mul(index) / count
    };
    let natural: Vec<i32> = match style.width {
        TabWidth::Fixed(width) => vec![logical(width); tabs.len()],
        TabWidth::Label { maximum } => tabs
            .iter()
            .map(|tab| label_width(text, tab, style).min(logical(maximum)))
            .collect(),
        TabWidth::Share { maximum } => (0..tabs.len())
            .map(|index| shared(index).min(logical(maximum)))
            .collect(),
    };
    let natural: Vec<i32> = natural
        .into_iter()
        .map(|width| width.max(minimum))
        .collect();
    if natural.iter().sum::<i32>() <= room {
        return natural;
    }
    // The tabs shrink together until they reach the width a name stops being
    // readable at; past that the strip scrolls instead.
    (0..tabs.len())
        .map(|index| shared(index).max(minimum))
        .collect()
}

fn label_width(text: &Text, tab: &Tab<'_>, style: &TabStyle) -> i32 {
    let scale = style.scale.max(1);
    let logical = |value: i32| value.div_euclid(scale);
    let mut width =
        text.measure(tab.label, style.label_size / scale as f32) + 2 * logical(style.padding);
    if tab.mark.is_some() {
        width += logical(style.dot + gap(style));
    }
    if let Some(side) = style.close {
        width += logical(side + gap(style));
    }
    width
}

/// The room between a dot or a close mark and the label beside it.
fn gap(style: &TabStyle) -> i32 {
    (style.padding / 2).max(style.scale)
}

fn slot(index: usize, area: Rect, view: Rect, tab: &Tab<'_>, style: &TabStyle) -> Slot {
    let gap = gap(style);
    let close = style.close.map(|side| {
        Rect::new(
            area.right() - gap - side,
            area.centre_y() - side / 2,
            side,
            side,
        )
    });
    let mut left = area.x + style.padding;
    let dot = tab.mark.map(|_| {
        let dot = Rect::new(left, area.centre_y() - style.dot / 2, style.dot, style.dot);
        left = dot.right() + gap;
        dot
    });
    let right = close.map_or(area.right() - style.padding, |close| close.x - gap);
    Slot {
        index,
        area,
        visible: area.intersect(view),
        label: Rect::new(left, area.y, (right - left).max(0), area.height),
        dot,
        close,
    }
}

impl TabStrip {
    /// Hit-tests a strip point; scrolled-off tabs and close marks only match within their visible
    /// portion on the strip.
    #[must_use]
    pub fn part_at(&self, x: f64, y: f64) -> Option<Part> {
        if self.new_tab.is_some_and(|area| area.holds(x, y)) {
            return Some(Part::NewTab);
        }
        if self.view.holds(x, y) {
            for slot in &self.slots {
                if slot.close.is_some_and(|close| close.holds(x, y)) {
                    return Some(Part::Close(slot.index));
                }
                if slot.area.holds(x, y) {
                    return Some(Part::Tab(slot.index));
                }
            }
        }
        if self.empty.is_some_and(|area| area.holds(x, y)) {
            return Some(Part::Empty);
        }
        None
    }

    #[must_use]
    pub fn holds(&self, x: f64, y: f64) -> bool {
        self.area.holds(x, y)
    }

    #[must_use]
    pub fn slot(&self, index: usize) -> Option<&Slot> {
        self.slots.iter().find(|slot| slot.index == index)
    }

    /// Returns the new `Placement::scroll` after a wheel step (half strip height); `lay_out` still
    /// keeps the chosen tab wholly visible.
    #[must_use]
    pub fn wheeled(&self, forward: bool) -> i32 {
        let step = (self.view.height / 2).max(self.scale);
        let step = step - step % self.scale.max(1);
        let moved = if forward {
            self.offset + step
        } else {
            self.offset - step
        };
        moved.clamp(0, self.travel)
    }

    /// Where a tab let go of at a point of the window would land among these:
    /// before the tab whose left half the point is over, and after the last
    /// one anywhere else on the strip. Answers nothing for a point off it.
    #[must_use]
    pub fn landing(&self, x: f64, y: f64) -> Option<usize> {
        crate::reorder::landing(
            crate::reorder::Axis::Horizontal,
            self.area,
            &self.slots.iter().map(|slot| slot.area).collect::<Vec<_>>(),
            x,
            y,
        )
    }

    /// The shared reorder gesture, excluding close and new-tab buttons.
    pub fn reorder_press(&self, state: &mut crate::reorder::Reorder, x: f64, y: f64) -> bool {
        if let Some(Part::Tab(index)) = self.part_at(x, y) {
            state.press(index, self.slots.len(), x, y)
        } else {
            state.cancel();
            false
        }
    }
    pub fn reorder_motion(&self, state: &mut crate::reorder::Reorder, x: f64, y: f64) -> bool {
        state.motion(
            crate::reorder::Axis::Horizontal,
            self.area,
            &self.slots.iter().map(|s| s.area).collect::<Vec<_>>(),
            x,
            y,
        )
    }
    pub fn paint_reorder(&self, canvas: &mut Canvas, state: &crate::reorder::Reorder) {
        if let Some(marker) = state.before().and_then(|before| {
            crate::reorder::marker_with_thickness(
                crate::reorder::Axis::Horizontal,
                self.view,
                &self.slots.iter().map(|s| s.area).collect::<Vec<_>>(),
                before,
                seeddesk_ui::appearance::metric(2) * self.scale,
            )
        }) {
            canvas.fill(marker, accent());
        }
    }

    /// Every box an inventory of the window has to ask about to find every
    /// part of the strip: each tab and close mark as far as it is on the
    /// strip, the new-tab button and the stretch nothing stands on.
    #[must_use]
    pub fn probes(&self) -> Vec<Rect> {
        let mut boxes = vec![self.area];
        for slot in &self.slots {
            if !slot.visible.is_empty() {
                boxes.push(slot.visible);
            }
            if let Some(close) = slot.close {
                let close = close.intersect(self.view);
                if !close.is_empty() {
                    boxes.push(close);
                }
            }
        }
        boxes.extend(self.new_tab);
        boxes.extend(self.empty);
        boxes
    }

    /// For an inventory node an app's inventory found, whether it is the
    /// chosen tab — or nothing when it is no tab of this strip.
    #[must_use]
    pub fn selected(&self, node: &PointNode) -> Option<bool> {
        if node.role != "tab" {
            return None;
        }
        let slot = self.slots.iter().find(|slot| {
            let area = slot.visible;
            node.is_device_rect(area.x, area.y, area.width, area.height, self.scale)
        })?;
        Some(self.chosen == Some(slot.index))
    }

    /// [`TabStrip::selected`] for a node of a window that gathers its
    /// inventory out of its own **Point at...** answers.
    #[must_use]
    pub fn selected_node(&self, node: &WidgetNode) -> Option<bool> {
        if node.role != "tab" {
            return None;
        }
        let slot = self
            .slots
            .iter()
            .find(|slot| node.region == WidgetRegion::device(slot.visible, self.scale))?;
        Some(self.chosen == Some(slot.index))
    }

    /// Describes the strip at a point for Point-at (outermost first) and returns whether the point
    /// hit the strip so callers skip fallback controls.
    pub fn inspect(
        &self,
        nodes: &mut Hierarchy,
        tabs: &[Tab<'_>],
        words: &Described<'_>,
        x: f64,
        y: f64,
    ) -> bool {
        if !self.area.holds(x, y) {
            return false;
        }
        let region = |area: Rect| WidgetRegion::device(area, self.scale);
        nodes.push(
            words.list,
            "tab-list",
            false,
            region(self.area),
            &[words.placed, LAYOUT, DRAW],
        );
        let tab = |index: usize| tabs.get(index);
        match self.part_at(x, y) {
            Some(Part::Tab(index)) => {
                if let (Some(slot), Some(tab)) = (self.slot(index), tab(index)) {
                    self.push_tab(nodes, slot, tab, words);
                }
            }
            Some(Part::Close(index)) => {
                if let (Some(slot), Some(tab)) = (self.slot(index), tab(index)) {
                    self.push_tab(nodes, slot, tab, words);
                    if let Some(close) = slot.close {
                        let mut sources = vec![DRAW, HIT_TEST];
                        sources.extend(words.close);
                        nodes.push(
                            format!("Close {}", tab.label),
                            "button",
                            true,
                            region(close.intersect(self.view)),
                            &sources,
                        );
                    }
                }
            }
            Some(Part::NewTab) => {
                if let Some(area) = self.new_tab {
                    let mut sources = vec![DRAW, HIT_TEST];
                    sources.extend(words.open);
                    nodes.push(words.new_tab, "button", true, region(area), &sources);
                }
            }
            Some(Part::Empty) => {
                if let (Some(area), Some(label)) = (self.empty, words.empty) {
                    let mut sources = vec![DRAW, HIT_TEST];
                    sources.extend(words.open);
                    nodes.push(label, "button", true, region(area), &sources);
                }
            }
            None => {}
        }
        true
    }

    fn push_tab(&self, nodes: &mut Hierarchy, slot: &Slot, tab: &Tab<'_>, words: &Described<'_>) {
        let mut sources = vec![DRAW, HIT_TEST, words.select];
        sources.extend(words.close);
        nodes.push(
            tab.spoken(),
            "tab",
            tab.state != ButtonState::Disabled,
            WidgetRegion::device(slot.visible, self.scale),
            &sources,
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Described<'a> {
    pub list: &'a str,
    pub new_tab: &'a str,
    /// What the stretch nothing stands on does, in a window where pressing it
    /// does something.
    pub empty: Option<&'a str>,
    pub placed: WidgetSource,
    pub select: WidgetSource,
    pub close: Option<WidgetSource>,
    pub open: Option<WidgetSource>,
}

pub fn paint(
    canvas: &mut Canvas,
    text: &Text,
    strip: &TabStrip,
    tabs: &[Tab<'_>],
    style: &TabStyle,
    new_tab: ButtonState,
) {
    let _control = crate::shown_text::control();
    canvas.fill(strip.area, style.ground);
    let line = style.scale.max(1);
    // Every tab but the chosen one stands on the seam, and the chosen one
    // breaks through it into the page below.
    let unchosen = strip
        .slots
        .iter()
        .filter(|slot| tabs.get(slot.index).is_some_and(|tab| !tab.chosen));
    canvas.clipped(strip.view, |canvas| {
        for slot in unchosen {
            if let Some(tab) = tabs.get(slot.index) {
                paint_tab(canvas, text, slot, tab, style);
            }
        }
    });
    if let Some(seam) = style.seam {
        canvas.fill(
            Rect::new(
                strip.area.x,
                strip.area.bottom() - line,
                strip.area.width,
                line,
            ),
            seam,
        );
    }
    canvas.clipped(strip.view, |canvas| {
        for slot in &strip.slots {
            if let Some(tab) = tabs.get(slot.index).filter(|tab| tab.chosen) {
                paint_tab(canvas, text, slot, tab, style);
            }
        }
    });
    if let Some(area) = strip.new_tab {
        let button = area.inset((area.height / 8).max(line));
        mark_button(canvas, button, new_tab, style, Common::Plus);
    }
}

/// One tab, drawn where its slot says, as the strip draws it: also how a
/// window draws the picture of a tab it is carrying somewhere else.
pub fn paint_tab(canvas: &mut Canvas, text: &Text, slot: &Slot, tab: &Tab<'_>, style: &TabStyle) {
    let _control = canvas.control_area(slot.area);
    let area = slot.area;
    if area.is_empty() {
        return;
    }
    let line = style.scale.max(1);
    let face = if tab.chosen {
        style.chosen
    } else {
        style.faces.face(tab.state)
    };
    // The face the tab shows is the style's own choice; the skin is told
    // whether it is the chosen one, which a bevelled tab stands open below.
    let look = looks::widget().rest(looks::colour(face));
    let look = match style.shape {
        TabShape::Square => look,
        TabShape::Rounded { radius } if radius > 0 => {
            look.corners(looks::rounded(radius).only([true, true, false, false]))
        }
        TabShape::Rounded { .. } => look.corners(Corners::SQUARE),
        TabShape::Bevelled {
            thickness,
            light,
            shadow,
        } => looks::bevelled(
            look,
            Bevel {
                thickness,
                light,
                shadow,
            },
        ),
    };
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::tab(
            canvas,
            theme,
            looks::area(area),
            &look,
            looks::state(tab.state).selected(tab.chosen),
        );
    });
    if !tab.chosen {
        if let Some(separator) = style.separator {
            let inset = area.height / 4;
            canvas.fill(
                Rect::new(
                    area.right() - line,
                    area.y + inset,
                    line,
                    (area.height - 2 * inset).max(0),
                ),
                separator,
            );
        }
    }
    if tab.chosen {
        let thickness = style.accent.thickness.min(area.height);
        let y = match style.accent.edge {
            Edge::Top => area.y,
            Edge::Bottom => area.bottom() - thickness,
        };
        canvas.fill(
            Rect::new(area.x, y, area.width, thickness),
            style.accent.colour,
        );
    }
    if tab.focused {
        // A ring rather than a face: what is underneath it is the tab's own
        // ground, and a face would paint over it.
        canvas.stroke(area.inset(3 * line), line, style.focus);
    }
    if let (Some(dot), Some(colour)) = (slot.dot, tab.mark) {
        canvas.fill_rounded(dot, dot.width / 2, colour);
    }
    text.draw_in(
        canvas,
        slot.label,
        style.align,
        tab.label,
        style.label_size,
        style.ink(tab),
    );
    if let Some(close) = slot.close {
        let pointed =
            |state: ButtonState| matches!(state, ButtonState::Hovered | ButtonState::Pressed);
        if tab.chosen || pointed(tab.state) || pointed(tab.close) {
            mark_button(canvas, close, tab.close, style, Common::Close);
        }
    }
}

/// A close mark or the new-tab button: the shared quiet button, which wears
/// its face only while the pointer is on it — a strip of tabs each wearing a
/// button would read as a row of buttons.
fn mark_button(
    canvas: &mut Canvas,
    area: Rect,
    state: ButtonState,
    style: &TabStyle,
    mark: Common,
) {
    controls::quiet_button(
        canvas,
        area,
        &style.mark_button(),
        state,
        |canvas, inside, ink| {
            let mark_area = inside.inset(inside.width.min(inside.height) / 5);
            icon::draw(canvas, mark_area, &mark, ink);
        },
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Next,
    Previous,
}

/// What a key means to a strip of tabs, if anything: Ctrl+Tab and
/// Ctrl+Page Down choose the next tab, Ctrl+Shift+Tab and Ctrl+Page Up the one
/// before, as in every program with tabs.
#[must_use]
pub fn step_key(key: Key, modifiers: TextFieldModifiers) -> Option<Step> {
    if !modifiers.control || modifiers.alt || modifiers.logo {
        return None;
    }
    match key {
        Key::Tab if modifiers.shift => Some(Step::Previous),
        Key::Tab | Key::PageDown => Some(Step::Next),
        Key::PageUp => Some(Step::Previous),
        _ => None,
    }
}

/// The tab one `step` along from `chosen` among `count`, going round from the
/// last to the first and back.
#[must_use]
pub fn stepped(chosen: usize, count: usize, step: Step) -> usize {
    if count == 0 {
        return 0;
    }
    let chosen = chosen.min(count - 1);
    match step {
        Step::Next => (chosen + 1) % count,
        Step::Previous => (chosen + count - 1) % count,
    }
}

/// The current theme's bevelled tab; `BEVELLED_TAB` keeps Original available.
pub fn role_bevelled_tab() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.tabs_bevelled_tab.argb())
}
/// The current theme's document ground; `DOCUMENT_GROUND` keeps Original available.
pub fn role_document_ground() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.tabs_document_ground.argb())
}
/// The current theme's separator; `SEPARATOR` keeps Original available.
pub fn role_separator() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.tabs_separator.argb())
}
#[cfg(test)]
mod tests {
    use super::{
        lay_out, paint, step_key, stepped, Described, Part, Placement, Step, Tab, TabStrip,
        TabStyle, TabWidth, DRAW, HIT_TEST, LAYOUT,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::keys::Key;
    use crate::text::Text;
    use crate::theme;
    use crate::widget::{Hierarchy, WidgetSource};
    use crate::widget_source;
    use seeddesk_ui::{hover_tint_argb, ButtonState, TextFieldModifiers};

    const STRIP: Rect = Rect::new(0, 0, 400, 32);
    const PLACED: WidgetSource = widget_source!(Definition);
    const ACTION: WidgetSource = widget_source!(Action);

    fn text() -> Text {
        Text::new().expect("the font")
    }

    fn tabs<'a>(labels: &[&'a str], chosen: usize) -> Vec<Tab<'a>> {
        labels
            .iter()
            .enumerate()
            .map(|(index, label)| Tab::new(label).chosen(index == chosen))
            .collect()
    }

    fn fixed(width: i32) -> TabStyle {
        TabStyle {
            width: TabWidth::Fixed(width),
            minimum: 40,
            ..TabStyle::standard()
        }
    }

    fn painted(
        strip: &TabStrip,
        tabs: &[Tab<'_>],
        style: &TabStyle,
    ) -> crate::test_harness::TestFrame {
        crate::test_harness::TestFrame::paint_text(
            strip.area.right(),
            strip.area.bottom(),
            None,
            |canvas, text| paint(canvas, text, strip, tabs, style, ButtonState::Idle),
        )
        .keep()
    }

    #[test]
    fn reorder_excludes_close_and_new_buttons_and_paints_the_drop_boundary() {
        let text = text();
        let style = TabStyle::document();
        let tabs = tabs(&["One", "Two"], 0);
        let strip = lay_out(
            &text,
            STRIP,
            &tabs,
            &style,
            Placement {
                new_tab: true,
                ..Default::default()
            },
        );
        let mut reorder = crate::reorder::Reorder::default();
        let (x, y) = strip.slots[0].close.unwrap().middle();
        assert!(!strip.reorder_press(&mut reorder, x, y));
        let (x, y) = strip.new_tab.unwrap().middle();
        assert!(!strip.reorder_press(&mut reorder, x, y));
        let row = strip.slots[0].area;
        assert!(strip.reorder_press(
            &mut reorder,
            f64::from(row.x + 4),
            f64::from(row.centre_y())
        ));
        let (x, y) = strip.slots[1].area.middle();
        strip.reorder_motion(&mut reorder, x, y);
        let mut pixels = painted(&strip, &tabs, &style);
        strip.paint_reorder(
            &mut Canvas::new(&mut pixels.bytes, STRIP.width, STRIP.height, 1),
            &reorder,
        );
        let pixels = pixels.keep();
        let marker = reorder
            .marker(
                crate::reorder::Axis::Horizontal,
                strip.view,
                &strip.slots.iter().map(|s| s.area).collect::<Vec<_>>(),
            )
            .unwrap();
        assert_eq!(pixels.pixel(marker.x, marker.centre_y()), super::accent());
        assert_eq!(
            reorder.release(2),
            Some(crate::reorder::Move { from: 0, to: 1 })
        );
    }

    #[test]
    fn tabs_that_fit_stand_side_by_side_from_the_start_of_the_strip() {
        let text = text();
        let style = TabStyle {
            inset: 8,
            ..fixed(100)
        };
        let tabs = tabs(&["One", "Two", "Three"], 0);
        let strip = lay_out(&text, STRIP, &tabs, &style, Placement::default());
        let lefts: Vec<i32> = strip.slots.iter().map(|slot| slot.area.x).collect();
        assert_eq!(lefts, [8, 108, 208]);
        assert!(strip.slots.iter().all(|slot| slot.area.height == 32));
        assert_eq!(strip.travel, 0);
        assert_eq!(strip.empty, Some(Rect::new(308, 0, 92, 32)));
        assert_eq!(strip.new_tab, None);
    }

    #[test]
    fn a_strip_shared_out_with_no_maximum_is_filled_from_end_to_end() {
        let text = text();
        let style = TabStyle {
            width: TabWidth::Share { maximum: i32::MAX },
            minimum: 1,
            ..TabStyle::standard()
        };
        let tabs = tabs(&["A", "B", "C"], 1);
        let strip = lay_out(
            &text,
            Rect::new(0, 0, 401, 30),
            &tabs,
            &style,
            Placement::default(),
        );
        let widths: Vec<i32> = strip.slots.iter().map(|slot| slot.area.width).collect();
        assert_eq!(widths.iter().sum::<i32>(), 401);
        assert!(widths.iter().all(|width| (133..=134).contains(width)));
        assert_eq!(strip.slots[2].area.right(), 401);
        assert_eq!(strip.empty, None);
    }

    #[test]
    fn tabs_sized_to_their_labels_grow_with_them() {
        let text = text();
        let style = TabStyle {
            minimum: 1,
            ..TabStyle::standard()
        };
        let tabs = tabs(&["Up", "A much longer page name"], 0);
        let strip = lay_out(&text, STRIP, &tabs, &style, Placement::default());
        assert!(strip.slots[1].area.width > strip.slots[0].area.width);
        let measured = text.measure("Up", style.label_size);
        assert_eq!(strip.slots[0].area.width, measured + 2 * style.padding);
    }

    #[test]
    fn tabs_that_do_not_fit_shrink_together_and_then_scroll_keeping_the_chosen_one_on_the_strip() {
        let text = text();
        let style = fixed(100);
        let six = tabs(&["1", "2", "3", "4", "5", "6"], 5);
        let strip = lay_out(&text, STRIP, &six, &style, Placement::default());
        assert_eq!(strip.travel, 0);
        assert_eq!(strip.slots[5].area.right(), 400);
        assert!(strip.slots.iter().all(|slot| slot.area.width >= 66));

        let labels: Vec<String> = (0..20).map(|index| index.to_string()).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let many = tabs(&labels, 19);
        let strip = lay_out(&text, STRIP, &many, &style, Placement::default());
        assert!(strip.slots.iter().all(|slot| slot.area.width == 40));
        assert_eq!(strip.travel, 20 * 40 - 400);
        assert_eq!(strip.offset, strip.travel);
        assert_eq!(strip.slots[19].area.right(), 400);
        assert_eq!(strip.slots[19].visible, strip.slots[19].area);

        let first = tabs(&labels, 0);
        let strip = lay_out(
            &text,
            STRIP,
            &first,
            &style,
            Placement {
                scroll: 10_000,
                ..Placement::default()
            },
        );
        assert_eq!(strip.offset, 0);
        assert_eq!(strip.slots[0].area.x, 0);

        let middle = tabs(&labels, 10);
        let strip = lay_out(
            &text,
            STRIP,
            &middle,
            &style,
            Placement {
                scroll: 230,
                ..Placement::default()
            },
        );
        assert_eq!(strip.offset, 230);
        let cut = strip
            .slots
            .iter()
            .find(|slot| slot.area.x < 0 && slot.area.right() > 0);
        let cut = cut.expect("a tab the strip's start cuts through");
        assert_eq!(cut.visible.x, 0);
        assert_eq!(strip.part_at(-1.0, 10.0), None);
        assert_eq!(strip.part_at(1.0, 10.0), Some(Part::Tab(cut.index)));
    }

    #[test]
    fn the_wheel_scrolls_half_a_strip_at_a_time_within_what_the_strip_can_scroll() {
        let text = text();
        let style = fixed(100);
        let labels: Vec<String> = (0..20).map(|index| index.to_string()).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let many = tabs(&labels, 9);
        let placement = Placement {
            scroll: 200,
            ..Placement::default()
        };
        let strip = lay_out(&text, STRIP, &many, &style, placement);
        assert_eq!(strip.offset, 200);
        assert_eq!(strip.wheeled(true), 216);
        assert_eq!(strip.wheeled(false), 184);
        let start = lay_out(
            &text,
            STRIP,
            &tabs(&labels, 0),
            &style,
            Placement::default(),
        );
        assert_eq!(start.wheeled(false), 0, "nothing before the first tab");
    }

    #[test]
    fn the_new_tab_button_follows_the_last_tab_and_is_never_pushed_off_the_strip() {
        let text = text();
        let style = fixed(100);
        let placement = Placement {
            new_tab: true,
            ..Placement::default()
        };
        let two = tabs(&["1", "2"], 0);
        let strip = lay_out(&text, STRIP, &two, &style, placement);
        assert_eq!(strip.new_tab, Some(Rect::new(200, 0, 32, 32)));
        assert_eq!(strip.empty, Some(Rect::new(232, 0, 168, 32)));
        assert_eq!(strip.part_at(210.0, 10.0), Some(Part::NewTab));
        assert_eq!(strip.part_at(300.0, 10.0), Some(Part::Empty));

        let labels: Vec<String> = (0..20).map(|index| index.to_string()).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let strip = lay_out(&text, STRIP, &tabs(&labels, 19), &style, placement);
        assert_eq!(strip.new_tab, Some(Rect::new(368, 0, 32, 32)));
        assert_eq!(strip.empty, None);
        assert_eq!(strip.slots[19].area.right(), 368);
    }

    #[test]
    fn the_window_s_own_controls_keep_their_room_at_the_end_of_the_strip() {
        let text = text();
        let strip = lay_out(
            &text,
            STRIP,
            &tabs(&["1", "2", "3", "4", "5"], 4),
            &fixed(100),
            Placement {
                trailing: 120,
                ..Placement::default()
            },
        );
        assert!(strip.slots.iter().all(|slot| slot.visible.right() <= 280));
        assert_eq!(strip.view.right(), 280);
        assert_eq!(strip.part_at(300.0, 10.0), None);
    }

    #[test]
    fn a_closable_tab_answers_its_close_mark_apart_from_itself() {
        let text = text();
        let style = TabStyle::document();
        let tabs = tabs(&["notes.txt", "todo.md"], 1);
        let strip = lay_out(&text, STRIP, &tabs, &style, Placement::default());
        let slot = strip.slots[0];
        let close = slot.close.expect("a close mark");
        assert!(close.right() < slot.area.right());
        assert!(slot.label.right() < close.x);
        let (x, y) = close.middle();
        assert_eq!(strip.part_at(x, y), Some(Part::Close(0)));
        let (x, y) = slot.label.middle();
        assert_eq!(strip.part_at(x, y), Some(Part::Tab(0)));

        let standard = lay_out(
            &text,
            STRIP,
            &tabs,
            &TabStyle::standard(),
            Placement::default(),
        );
        assert!(standard.slots.iter().all(|slot| slot.close.is_none()));
    }

    #[test]
    fn a_tab_waiting_to_be_looked_at_wears_its_dot_before_its_label() {
        let text = text();
        let style = TabStyle::document();
        let tabs = [Tab::new("a"), Tab::new("b").marked(Some(0xffff_0000))];
        let strip = lay_out(&text, STRIP, &tabs, &style, Placement::default());
        assert_eq!(strip.slots[0].dot, None);
        let dot = strip.slots[1].dot.expect("a dot");
        assert!(dot.right() < strip.slots[1].label.x);
        let bytes = painted(&strip, &tabs, &style);
        let (x, y) = (dot.centre_x(), dot.centre_y());
        assert_eq!(bytes.pixel(x, y), 0xffff_0000);
    }

    #[test]
    fn a_strip_at_twice_the_scale_is_the_same_strip_twice_the_size() {
        let text = text();
        let tabs = tabs(&["notes.txt", "a longer name.md", "x"], 1);
        let placement = Placement {
            new_tab: true,
            ..Placement::default()
        };
        let one = lay_out(&text, STRIP, &tabs, &TabStyle::document(), placement);
        let doubled = Rect::new(0, 0, STRIP.width * 2, STRIP.height * 2);
        let two = lay_out(
            &text,
            doubled,
            &tabs,
            &TabStyle::document().scaled(2),
            placement,
        );
        let twice = |rect: Rect| Rect::new(rect.x * 2, rect.y * 2, rect.width * 2, rect.height * 2);
        for (one, two) in one.slots.iter().zip(&two.slots) {
            assert_eq!(twice(one.area), two.area);
            assert_eq!(one.close.map(twice), two.close);
        }
        assert_eq!(one.new_tab.map(twice), two.new_tab);
    }

    #[test]
    fn the_chosen_tab_wears_the_accent_and_the_others_lie_on_the_ground() {
        let text = text();
        let style = fixed(100);
        let tabs = tabs(&["One", "Two"], 1);
        let strip = lay_out(&text, STRIP, &tabs, &style, Placement::default());
        let bytes = painted(&strip, &tabs, &style);
        let chosen = strip.slots[1].area;
        let other = strip.slots[0].area;
        assert_eq!(
            bytes.pixel(chosen.x + 2, chosen.bottom() - 1),
            super::accent()
        );
        assert_eq!(bytes.pixel(chosen.x + 2, chosen.y + 2), style.chosen);
        assert_eq!(bytes.pixel(other.x + 2, other.y + 2), style.ground);
        assert_eq!(
            bytes.pixel(other.x + 2, other.bottom() - 1),
            theme::role_divider(),
            "the others stand on the seam"
        );
    }

    #[test]
    fn a_tab_under_the_pointer_takes_the_desktop_s_hover_tint() {
        let text = text();
        let style = fixed(100);
        let tabs = [
            Tab::new("One").state(ButtonState::Hovered),
            Tab::new("Two").chosen(true),
        ];
        let strip = lay_out(&text, STRIP, &tabs, &style, Placement::default());
        let bytes = painted(&strip, &tabs, &style);
        assert_eq!(bytes.pixel(2, 2), hover_tint_argb(style.ground));
    }

    #[test]
    fn the_chosen_bevelled_tab_is_open_into_the_page_below() {
        let text = text();
        let style = TabStyle::bevelled();
        let tabs = tabs(&["Processes", "Performance"], 0);
        let strip = lay_out(&text, STRIP, &tabs, &style, Placement::default());
        let bytes = painted(&strip, &tabs, &style);
        let chosen = strip.slots[0].area;
        let other = strip.slots[1].area;
        assert_eq!(chosen.y, 2, "the tabs stand below the strip's top");
        assert_eq!(
            bytes.pixel(chosen.centre_x(), chosen.bottom() - 1),
            style.chosen
        );
        assert_eq!(
            bytes.pixel(chosen.centre_x(), chosen.y),
            theme::field_edge_focused()
        );
        assert_eq!(
            bytes.pixel(other.right() - 1, other.centre_y()),
            theme::role_bevel_shadow(),
            "a tab not chosen stands out on its bevel"
        );
        assert_eq!(
            bytes.pixel(other.centre_x(), other.bottom() - 1),
            theme::role_divider(),
            "and on the seam"
        );
    }

    #[test]
    fn a_close_mark_shows_on_the_chosen_tab_and_the_one_under_the_pointer_only() {
        let text = text();
        let style = TabStyle::document();
        let rest = tabs(&["a.txt", "b.txt", "c.txt"], 0);
        let strip = lay_out(&text, STRIP, &rest, &style, Placement::default());
        // How much of a tab's close mark is drawn: whatever there is not in
        // the face of the tab it stands on.
        let ink_in = |tabs: &[Tab<'_>], index: usize| {
            let bytes = painted(&strip, tabs, &style);
            let close = strip.slots[index].close.expect("a close mark");
            let face = bytes.pixel(close.x, close.y);
            bytes.inked(close, face)
        };
        assert!(ink_in(&rest, 0) > 0, "the chosen tab's");
        assert_eq!(ink_in(&rest, 1), 0, "a tab at rest has none");
        let mut hovered = rest.clone();
        hovered[2] = hovered[2].state(ButtonState::Hovered);
        assert!(ink_in(&hovered, 2) > 0, "the tab under the pointer's");
    }

    #[test]
    fn ctrl_tab_and_ctrl_page_keys_step_round_the_tabs() {
        let control = TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        };
        let control_shift = TextFieldModifiers {
            shift: true,
            ..control
        };
        assert_eq!(step_key(Key::Tab, control), Some(Step::Next));
        assert_eq!(step_key(Key::Tab, control_shift), Some(Step::Previous));
        assert_eq!(step_key(Key::PageDown, control), Some(Step::Next));
        assert_eq!(step_key(Key::PageUp, control), Some(Step::Previous));
        assert_eq!(step_key(Key::Tab, TextFieldModifiers::default()), None);
        assert_eq!(step_key(Key::PageDown, TextFieldModifiers::default()), None);
        let alt = TextFieldModifiers {
            alt: true,
            ..control
        };
        assert_eq!(step_key(Key::Tab, alt), None);
        assert_eq!(stepped(2, 3, Step::Next), 0);
        assert_eq!(stepped(0, 3, Step::Previous), 2);
        assert_eq!(stepped(1, 3, Step::Next), 2);
        assert_eq!(stepped(0, 0, Step::Next), 0);
    }

    #[test]
    fn a_tab_let_go_of_lands_before_the_tab_whose_left_half_it_is_over() {
        let text = text();
        let strip = lay_out(
            &text,
            STRIP,
            &tabs(&["1", "2", "3"], 0),
            &fixed(100),
            Placement::default(),
        );
        assert_eq!(strip.landing(10.0, 10.0), Some(0));
        assert_eq!(strip.landing(120.0, 10.0), Some(1));
        assert_eq!(strip.landing(160.0, 10.0), Some(2));
        assert_eq!(strip.landing(380.0, 10.0), Some(3));
        assert_eq!(strip.landing(10.0, 60.0), None);
    }

    #[test]
    fn point_at_names_the_strip_then_the_tab_then_its_close_mark() {
        let text = text();
        let style = TabStyle::document();
        let tabs = [
            Tab::new("notes.txt").named("/home/me/notes.txt"),
            Tab::new("todo.md").chosen(true),
        ];
        let strip = lay_out(
            &text,
            STRIP,
            &tabs,
            &style,
            Placement {
                new_tab: true,
                ..Placement::default()
            },
        );
        let words = Described {
            list: "2 open documents",
            new_tab: "New document",
            empty: Some("Empty tab strip"),
            placed: PLACED,
            select: ACTION,
            close: Some(ACTION),
            open: Some(ACTION),
        };
        let answer = |x: f64, y: f64| {
            let mut nodes = Hierarchy::new();
            assert!(strip.inspect(&mut nodes, &tabs, &words, x, y));
            nodes.finish(x, y).expect("an answer")
        };

        let (x, y) = strip.slots[0].label.middle();
        let payload = answer(x, y);
        let roles: Vec<&str> = payload.nodes.iter().map(|node| node.role).collect();
        assert_eq!(roles, ["tab-list", "tab"]);
        assert_eq!(payload.nodes[0].label, "2 open documents");
        assert_eq!(payload.nodes[1].label, "/home/me/notes.txt");
        assert!(payload.nodes[1].sources.contains(&HIT_TEST));
        assert!(payload.nodes[0].sources.contains(&LAYOUT));
        assert!(payload.nodes[0].sources.contains(&DRAW));

        let (x, y) = strip.slots[0].close.expect("a close mark").middle();
        let payload = answer(x, y);
        let roles: Vec<&str> = payload.nodes.iter().map(|node| node.role).collect();
        assert_eq!(roles, ["tab-list", "tab", "button"]);
        assert_eq!(payload.nodes[2].label, "Close notes.txt");

        let (x, y) = strip.new_tab.expect("the button").middle();
        assert_eq!(answer(x, y).nodes[1].label, "New document");
        let (x, y) = strip.empty.expect("an empty stretch").middle();
        assert_eq!(answer(x, y).nodes[1].label, "Empty tab strip");

        let mut nodes = Hierarchy::new();
        assert!(!strip.inspect(&mut nodes, &tabs, &words, 10.0, 100.0));
    }

    #[test]
    fn a_strip_in_buffer_pixels_answers_point_at_in_logical_ones() {
        let text = text();
        let tabs = tabs(&["one", "two"], 0);
        let strip = lay_out(
            &text,
            Rect::new(0, 0, 800, 64),
            &tabs,
            &TabStyle::document().scaled(2),
            Placement::default(),
        );
        let words = Described {
            list: "Tabs",
            new_tab: "New tab",
            empty: None,
            placed: PLACED,
            select: ACTION,
            close: None,
            open: None,
        };
        let (x, y) = strip.slots[1].label.middle();
        let mut nodes = Hierarchy::new();
        assert!(strip.inspect(&mut nodes, &tabs, &words, x, y));
        let payload = nodes.finish(x / 2.0, y / 2.0).expect("an answer");
        assert_eq!(payload.nodes[1].label, "two");
        assert_eq!(strip.probes().len(), 1 + 2 + 2 + 1);
    }
}
