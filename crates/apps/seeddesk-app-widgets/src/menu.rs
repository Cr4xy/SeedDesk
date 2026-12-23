//! A menu: a short list of things that can be done, opened at the pointer,
//! under the control that offers it, or beside the row of another menu.
//!
//! The file browser's context menu, a process's menu in Task Manager, a node
//! graph's menus and the menu behind a list's **More** button are all this one
//! control. A window says what is on its menu with [`Row`]s, each choice
//! carrying the window's own action, and the menu answers where it stands
//! ([`layout`]), what the pointer or the arrow keys are on ([`Placed::item_at`],
//! [`step`]), how it is drawn ([`paint`]) and what **Point at...** says about
//! it ([`inspect`]).
//!
//! A window whose menus look meaningfully different — square and standing
//! out of the window on a bevel, or a sheet that arrives with a shadow under
//! it — states that look in a [`MenuStyle`] rather than drawing a menu of its
//! own.

use seeddesk_ui::hover_tint_argb;

use seeddesk_ui::appearance::skin::{self, State};
use seeddesk_ui::appearance::Ink as Presented;

use crate::canvas::{mix, Canvas};
use crate::controls::Bevel;
use crate::geom::Rect;
use crate::icon::{self, AnyPicture, Common};
use crate::looks;
use crate::text::{Align, Ink, Text};
use crate::theme;
use crate::widget::{Hierarchy, WidgetSource};
use crate::widget_source;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item<A> {
    pub action: A,
    pub label: String,
    pub detail: Option<String>,
    /// Whether it can be chosen. A choice that cannot is still shown, greyed,
    /// because a row that vanishes teaches nobody why.
    pub enabled: bool,
    pub danger: bool,
    /// A small square of this colour before the label, for a choice that is
    /// about one kind of thing a window tells apart by colour.
    pub accent: Option<u32>,
    pub icon: Option<AnyPicture>,
    /// Whether it is what stands now, which a mark down its left edge says.
    pub current: bool,
    /// Whether it opens a list of its own beside the menu, which an arrow at
    /// its right says.
    pub opens: bool,
}

impl<A> Item<A> {
    pub fn new(action: A, label: impl Into<String>) -> Self {
        Self {
            action,
            label: label.into(),
            detail: None,
            enabled: true,
            danger: false,
            accent: None,
            icon: None,
            current: false,
            opens: false,
        }
    }

    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    #[must_use]
    pub const fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    #[must_use]
    pub const fn accent(mut self, accent: Option<u32>) -> Self {
        self.accent = accent;
        self
    }

    #[must_use]
    pub fn icon(mut self, icon: impl Into<AnyPicture>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    #[must_use]
    pub const fn current(mut self, current: bool) -> Self {
        self.current = current;
        self
    }

    #[must_use]
    pub const fn opens(mut self, opens: bool) -> Self {
        self.opens = opens;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row<A> {
    Item(Item<A>),
    Separator,
    Heading(String),
    /// A line of words in place of choices, saying why there are none to
    /// make yet.
    Note(String),
}

impl<A> Row<A> {
    pub const fn item(&self) -> Option<&Item<A>> {
        match self {
            Self::Item(item) => Some(item),
            Self::Separator | Self::Heading(_) | Self::Note(_) => None,
        }
    }

    pub const fn choosable(&self) -> bool {
        matches!(self, Self::Item(item) if item.enabled)
    }
}

impl<A: Copy> Row<A> {
    pub fn action(&self) -> Option<A> {
        match self {
            Self::Item(item) if item.enabled => Some(item.action),
            _ => None,
        }
    }
}

/// Builds menu rows from (item, begins_group) pairs, inserting Row::Separator before groups after
/// the first so a menu never starts with a separator.
pub fn grouped<A>(items: impl IntoIterator<Item = (Item<A>, bool)>) -> Vec<Row<A>> {
    let mut rows = Vec::new();
    for (item, begins_group) in items {
        if begins_group && !rows.is_empty() {
            rows.push(Row::Separator);
        }
        rows.push(Row::Item(item));
    }
    rows
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// At the pointer: its top left corner just past the point, or on the
    /// other side of it where the window ends first, as menus do everywhere.
    Point(i32, i32),
    /// Hanging under the control that opened it, the two right edges in
    /// line.
    Under(Rect),
    /// Beside `row` of the menu standing in `menu`: to its right, or to its
    /// left where the window ends first, its first row level with that row.
    Beside { menu: Rect, row: Rect },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Measured { least: i32, most: i32 },
    Fixed(i32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Panel {
    Outlined {
        radius: i32,
        face: u32,
        edge: u32,
    },
    /// A square sheet standing out of the window on a bevel, with a soft
    /// shadow under its right and bottom edges.
    Bevelled {
        face: u32,
        bevel: Bevel,
    },
    /// Whatever the window draws itself before the rows: a sheet that arrives
    /// with a shadow under it, say.
    Own,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuStyle {
    pub panel: Panel,
    /// The colour the rows stand on, which a greyed accent fades towards.
    pub face: u32,
    pub width: Width,
    pub padding: i32,
    /// How far from the pointer a menu opened there stands.
    pub offset: i32,
    pub row_height: i32,
    pub detail_row_height: i32,
    pub heading_height: i32,
    pub separator_height: i32,
    /// How far the words stand in from a row's left edge.
    pub inset: i32,
    pub rule_inset: i32,
    /// The room an accent square takes before the label.
    pub chip: i32,
    pub arrow_room: i32,
    pub text_size: f32,
    pub detail_size: f32,
    pub heading_size: f32,
    pub lit: u32,
    pub pressed: u32,
    pub lit_radius: i32,
    /// How far a lit row's face stands in from the row, across and down.
    pub lit_inset: (i32, i32),
    pub ink: u32,
    pub ink_lit: u32,
    pub ink_disabled: u32,
    pub ink_danger: u32,
    pub ink_detail: u32,
    pub ink_heading: u32,
    pub rule: u32,
    /// The mark down the left edge of the choice that stands now.
    pub mark: u32,
}

impl MenuStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            panel: Panel::Outlined {
                radius: theme::role_radius(),
                face: theme::role_dialog(),
                edge: theme::role_dialog_edge(),
            },
            face: theme::role_dialog(),
            width: Width::Measured {
                least: seeddesk_ui::appearance::metric(190),
                most: seeddesk_ui::appearance::metric(320),
            },
            padding: 4,
            offset: 2,
            row_height: seeddesk_ui::appearance::metric(30),
            detail_row_height: seeddesk_ui::appearance::metric(40),
            heading_height: seeddesk_ui::appearance::metric(22),
            separator_height: seeddesk_ui::appearance::metric(9),
            inset: theme::role_padding(),
            rule_inset: theme::role_padding() - 4,
            chip: 18,
            arrow_room: 16,
            text_size: theme::text_size(),
            detail_size: theme::small_text_size(),
            heading_size: theme::small_text_size(),
            lit: theme::row_selected(),
            pressed: theme::button_pressed(),
            lit_radius: theme::role_radius(),
            lit_inset: (0, 0),
            ink: theme::role_text(),
            ink_lit: theme::role_text(),
            ink_disabled: theme::role_text_disabled(),
            ink_danger: theme::role_text_error(),
            ink_detail: theme::role_text_muted(),
            ink_heading: theme::role_text_muted(),
            rule: theme::role_divider(),
            mark: theme::progress(),
        }
    }

    #[must_use]
    pub fn bevelled(face: u32) -> Self {
        let bevel = theme::bevel();
        Self {
            panel: Panel::Bevelled { face, bevel },
            face,
            padding: bevel.thickness,
            offset: 0,
            lit_radius: seeddesk_ui::appearance::theme::with(|t| t.shape.widgets.menu_lit_radius),
            rule_inset: theme::role_padding(),
            ..Self::standard()
        }
    }

    #[must_use]
    pub fn height_of<A>(&self, row: &Row<A>) -> i32 {
        match row {
            Row::Item(item) if item.detail.is_some() => self.detail_row_height,
            Row::Item(_) | Row::Note(_) => self.row_height,
            Row::Separator => self.separator_height,
            Row::Heading(_) => self.heading_height,
        }
    }

    #[must_use]
    pub const fn tinted(mut self) -> Self {
        self.lit = hover_tint_argb(self.face);
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    pub panel: Rect,
    /// One box for every row, in the rows' order.
    pub rows: Vec<Rect>,
    pub bar: crate::scrollbar::Scrollbar,
}

impl Placed {
    pub fn holds(&self, x: f64, y: f64) -> bool {
        self.panel.holds(x, y)
    }

    pub fn row_at(&self, x: f64, y: f64) -> Option<usize> {
        self.panel
            .holds(x, y)
            .then(|| {
                self.rows
                    .iter()
                    .position(|row| row.holds(x, y) && row.intersect(self.panel) == *row)
            })
            .flatten()
    }

    /// The choice at one point, greyed or not: a rule, a heading or the
    /// menu's own edge is part of the menu without being a choice.
    pub fn item_at<A>(&self, rows: &[Row<A>], x: f64, y: f64) -> Option<usize> {
        self.row_at(x, y)
            .filter(|index| rows.get(*index).is_some_and(|row| row.item().is_some()))
    }

    pub fn action_at<A: Copy>(&self, rows: &[Row<A>], x: f64, y: f64) -> Option<A> {
        self.row_at(x, y)
            .and_then(|index| rows.get(index))
            .and_then(Row::action)
    }

    /// Every box **Point at...** can be asked about, the menu first.
    pub fn areas(&self) -> impl Iterator<Item = Rect> + '_ {
        std::iter::once(self.panel)
            .chain(
                self.rows
                    .iter()
                    .copied()
                    .filter(|row| !row.is_empty() && row.intersect(self.panel) == *row),
            )
            .chain((!self.bar.thumb.is_empty()).then_some(self.bar.track))
    }
}

/// A menu's scrolling state. Row boxes keep their original indices: rows
/// outside the viewport have empty boxes, so actions are never renumbered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Viewport {
    scroll: crate::scroll_view::ScrollView,
}

impl Viewport {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            scroll: crate::scroll_view::ScrollView::new(),
        }
    }

    fn extent<A>(rows: &[Row<A>], window: Rect, style: &MenuStyle) -> crate::scroll_view::Extent {
        let height = rows.iter().fold(0i32, |height, row| {
            height.saturating_add(style.height_of(row).max(0))
        });
        crate::scroll_view::Extent::pixels(
            height,
            window
                .height
                .saturating_sub(style.padding.saturating_mul(2))
                .max(0),
        )
    }

    pub fn reset(&mut self) {
        self.scroll.reset();
        self.scroll.release();
    }

    pub fn reveal<A>(&mut self, rows: &[Row<A>], index: usize, window: Rect, style: &MenuStyle) {
        let start = rows.iter().take(index).fold(0usize, |sum, row| {
            sum.saturating_add(style.height_of(row).max(0) as usize)
        });
        if let Some(row) = rows.get(index) {
            self.scroll.reveal(
                start,
                style.height_of(row).max(0) as usize,
                Self::extent(rows, window, style),
            );
        }
    }

    pub fn wheel<A>(
        &mut self,
        rows: &[Row<A>],
        window: Rect,
        style: &MenuStyle,
        wheel: crate::scroll_view::Wheel,
    ) -> bool {
        self.scroll.wheel(
            wheel,
            3 * style.row_height.max(1) as usize,
            1.0,
            Self::extent(rows, window, style),
        )
    }

    pub fn press<A>(
        &mut self,
        placed: &Placed,
        rows: &[Row<A>],
        window: Rect,
        style: &MenuStyle,
        x: f64,
        y: f64,
    ) -> bool {
        self.scroll
            .press(placed.bar, x, y, Self::extent(rows, window, style))
    }

    pub fn drag<A>(
        &mut self,
        placed: &Placed,
        rows: &[Row<A>],
        window: Rect,
        style: &MenuStyle,
        x: f64,
        y: f64,
    ) -> bool {
        self.scroll
            .drag(placed.bar, x, y, Self::extent(rows, window, style))
    }

    pub fn release(&mut self) -> bool {
        self.scroll.release()
    }

    #[must_use]
    pub fn held(&self) -> bool {
        self.scroll.held()
    }

    pub fn layout<A>(
        &self,
        rows: &[Row<A>],
        anchor: Anchor,
        window: Rect,
        text: &Text,
        style: &MenuStyle,
    ) -> Placed {
        let extent = Self::extent(rows, window, style);
        let total = extent
            .content
            .saturating_add(style.padding.max(0) as usize * 2);
        let height = i32::try_from(total)
            .unwrap_or(i32::MAX)
            .min(window.height.max(0));
        // The scrollbar stands beside the rows, so their words keep the room
        // they have in a menu that does not scroll.
        let gutter = if extent.scrolls() {
            seeddesk_ui::appearance::metric(12)
        } else {
            0
        };
        let panel = place_panel(
            anchor,
            width(rows, text, style)
                .saturating_add(gutter)
                .min(window.width)
                .max(0),
            height,
            window,
            style.offset,
            style.padding,
        );
        let inner = panel.inset(style.padding);
        let (area, track) = if gutter > 0 {
            inner.split_right(gutter)
        } else {
            (inner, Rect::EMPTY)
        };
        let offset = self.scroll.within(extent);
        let mut prefix = 0usize;
        let mut rest = area;
        let mut boxes = Vec::with_capacity(rows.len());
        let mut full = false;
        for row in rows {
            let height = style.height_of(row).max(0);
            let at = prefix;
            prefix = prefix.saturating_add(height as usize);
            if at < offset {
                boxes.push(Rect::EMPTY);
                continue;
            }
            if full || height > rest.height {
                full = true;
                boxes.push(Rect::EMPTY);
                continue;
            }
            let (row, below) = rest.split_top(height);
            boxes.push(row);
            rest = below;
        }
        Placed {
            panel,
            rows: boxes,
            bar: self.scroll.bar(track, extent),
        }
    }
}

pub fn layout<A>(
    rows: &[Row<A>],
    anchor: Anchor,
    window: Rect,
    text: &Text,
    style: &MenuStyle,
) -> Placed {
    place(rows, width(rows, text, style), anchor, window, style)
}

pub fn width<A>(rows: &[Row<A>], text: &Text, style: &MenuStyle) -> i32 {
    let (least, most) = match style.width {
        Width::Fixed(width) => return width,
        Width::Measured { least, most } => (least, most),
    };
    let chip = if rows.iter().any(|row| {
        row.item()
            .is_some_and(|item| item.accent.is_some() || item.icon.is_some())
    }) {
        style.chip
    } else {
        0
    };
    let arrow = if rows
        .iter()
        .any(|row| row.item().is_some_and(|item| item.opens))
    {
        style.arrow_room
    } else {
        0
    };
    let words = rows
        .iter()
        .map(|row| match row {
            Row::Item(item) => text.measure(&item.label, style.text_size).max(
                item.detail
                    .as_deref()
                    .map_or(0, |detail| text.measure(detail, style.detail_size)),
            ),
            Row::Heading(heading) => text.measure(heading, style.heading_size),
            Row::Note(note) => text.measure(note, style.text_size),
            Row::Separator => 0,
        })
        .max()
        .unwrap_or(0);
    (words + style.inset * 2 + chip + arrow + style.padding * 2).clamp(least, most)
}

/// Positions a width-wide menu at anchor clamped inside window, attaching a Viewport scrollbar if
/// taller than window.
pub fn place<A>(
    rows: &[Row<A>],
    width: i32,
    anchor: Anchor,
    window: Rect,
    style: &MenuStyle,
) -> Placed {
    let width = width.min(window.width).max(0);
    let height = rows
        .iter()
        .fold(style.padding.saturating_mul(2), |height, row| {
            height.saturating_add(style.height_of(row).max(0))
        })
        .min(window.height.max(0));
    let panel = place_panel(anchor, width, height, window, style.offset, style.padding);
    let mut rest = panel.inset(style.padding);
    let mut boxes = Vec::with_capacity(rows.len());
    for row in rows {
        let height = style.height_of(row).max(0);
        let (row, below) = rest.split_top(height);
        boxes.push(if row.height == height {
            row
        } else {
            Rect::EMPTY
        });
        rest = below;
    }
    Placed {
        panel,
        rows: boxes,
        bar: crate::scrollbar::Scrollbar::NONE,
    }
}

fn place_panel(
    anchor: Anchor,
    width: i32,
    height: i32,
    window: Rect,
    offset: i32,
    padding: i32,
) -> Rect {
    let corner = |point: i32, extent: i32, low: i32, high: i32| {
        let after = point + offset;
        let chosen = if after + extent <= high {
            after
        } else {
            point - offset - extent
        };
        chosen.clamp(low, (high - extent).max(low))
    };
    let fit = |x: i32, y: i32| {
        Rect::new(
            x.clamp(window.x, (window.right() - width).max(window.x)),
            y.clamp(window.y, (window.bottom() - height).max(window.y)),
            width,
            height,
        )
    };
    match anchor {
        Anchor::Point(x, y) => Rect::new(
            corner(x, width, window.x, window.right()),
            corner(y, height, window.y, window.bottom()),
            width,
            height,
        ),
        Anchor::Under(control) => fit(control.right() - width, control.bottom() + 4),
        Anchor::Beside { menu, row } => {
            let x = if menu.right() + width <= window.right() {
                menu.right()
            } else {
                menu.x - width
            };
            fit(x, row.y - padding)
        }
    }
}

/// Steps keyboard focus from from to the next choosable row (wrapping at ends, or first/last when
/// from is None).
pub fn step<A>(rows: &[Row<A>], from: Option<usize>, downward: bool) -> Option<usize> {
    let count = rows.len();
    if count == 0 {
        return None;
    }
    let start = match (from, downward) {
        (Some(row), _) => row.min(count - 1),
        (None, true) => count - 1,
        (None, false) => 0,
    };
    (1..=count)
        .map(|distance| {
            if downward {
                (start + distance) % count
            } else {
                (start + count - distance % count) % count
            }
        })
        .find(|index| rows[*index].choosable())
}

#[must_use]
pub fn rule(area: Rect, style: &MenuStyle) -> Rect {
    Rect::new(
        area.x + style.rule_inset,
        area.centre_y(),
        (area.width - style.rule_inset * 2).max(0),
        1,
    )
}

pub const MENU_DRAW: WidgetSource = widget_source!(Draw);

pub const MENU_DEFINITION: WidgetSource = widget_source!(Definition);

/// One menu: its panel, then every row, with `lit` — the row the pointer or
/// the keys stand on — lit and `pressed` — the row held down — pressed. The
/// whole of it is laid down `strength` of the way over what is under it, for
/// a menu that arrives rather than appears.
#[allow(clippy::too_many_arguments)]
pub fn paint<A>(
    canvas: &mut Canvas,
    text: &Text,
    placed: &Placed,
    rows: &[Row<A>],
    lit: Option<usize>,
    pressed: Option<usize>,
    style: &MenuStyle,
    strength: f64,
) {
    let _control = crate::shown_text::control();
    if placed.panel.is_empty() || strength <= 0.0 {
        return;
    }
    canvas.cover(placed.panel);
    let panel = match style.panel {
        Panel::Outlined { radius, face, edge } => Some(
            looks::widget()
                .rest(looks::colour(face))
                .edge(1, looks::colour(edge))
                .corners(looks::rounded(radius)),
        ),
        Panel::Bevelled { face, bevel } => Some(looks::bevelled(
            looks::widget().rest(looks::colour(face)),
            bevel,
        )),
        Panel::Own => None,
    };
    if let Some(look) = panel {
        looks::paint(canvas, strength, |canvas, theme| {
            if skin::menu_panel_casts_shadow(theme, &look) {
                drop_shadow(canvas, placed.panel, strength);
            }
            skin::menu_panel(canvas, theme, looks::area(placed.panel), &look);
        });
    }
    placed
        .bar
        .paint_faded(canvas, crate::scrollbar::Look::standard(), strength);
    canvas.clipped(placed.panel, |canvas| {
        for (index, (row, area)) in rows.iter().zip(&placed.rows).enumerate() {
            if area.is_empty() || area.intersect(placed.panel) != *area {
                continue;
            }
            // Each choice is a control of its own, which a right click on it
            // offers to copy the words of.
            let _row = row.item().map(|_| canvas.control_area(*area));
            match row {
                Row::Heading(heading) => {
                    text.draw_in_ink(
                        canvas,
                        area.inset_xy(style.inset, 0),
                        Align::Left,
                        heading,
                        style.heading_size,
                        Ink::faded(style.ink_heading, strength),
                    );
                }
                Row::Note(note) => {
                    text.draw_in_ink(
                        canvas,
                        area.inset_xy(style.inset, 0),
                        Align::Left,
                        note,
                        style.text_size,
                        Ink::faded(style.ink_detail, strength),
                    );
                }
                Row::Separator => {
                    let look = looks::widget().rest(looks::colour(style.rule));
                    // A menu's rule has always been laid down as an area.
                    canvas.inked(Presented::Fill, |canvas| {
                        looks::paint(canvas, strength, |canvas, theme| {
                            skin::menu_separator(
                                canvas,
                                theme,
                                looks::area(rule(*area, style)),
                                &look,
                            );
                        });
                    });
                }
                Row::Item(item) => {
                    let lit = item.enabled && lit == Some(index);
                    let pressed = item.enabled && pressed == Some(index);
                    paint_item(canvas, text, *area, item, lit, pressed, style, strength);
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_item<A>(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    item: &Item<A>,
    lit: bool,
    pressed: bool,
    style: &MenuStyle,
    strength: f64,
) {
    let row = looks::widget()
        .hover(looks::colour(style.lit))
        .pressed(looks::colour(style.pressed))
        .mark(looks::colour(style.mark))
        .corners(looks::rounded(style.lit_radius));
    looks::paint(canvas, strength, |canvas, theme| {
        skin::menu_item(
            canvas,
            theme,
            looks::area(area.inset_xy(style.lit_inset.0, style.lit_inset.1)),
            &row,
            State::REST.hovered(lit).pressed(pressed),
        );
        if item.current {
            // The marker has always been laid down as an area.
            canvas.inked(Presented::Fill, |canvas| {
                skin::menu_marker(
                    canvas,
                    theme,
                    looks::area(Rect::new(area.x, area.y + 3, 2, (area.height - 6).max(0))),
                    &row,
                );
            });
        }
    });
    let ink = if !item.enabled {
        style.ink_disabled
    } else if lit || pressed {
        style.ink_lit
    } else if item.danger {
        style.ink_danger
    } else {
        style.ink
    };
    let inner = area.inset_xy(style.inset, 0);
    let (inner, arrow) = if item.opens {
        inner.split_right(style.arrow_room.min(inner.width))
    } else {
        (inner, Rect::EMPTY)
    };
    let (chip, words) = inner.split_left(if item.accent.is_some() || item.icon.is_some() {
        style.chip
    } else {
        0
    });
    if let Some(picture) = item.icon {
        let side = (style.chip - 4).max(0).min(area.height - 4);
        icon::draw_faded(
            canvas,
            Rect::new(chip.x, chip.centre_y() - side / 2, side, side),
            &picture,
            ink,
            strength,
        );
    }
    if let Some(accent) = item.accent {
        let side = (style.chip - 8).clamp(0, 10);
        let square = Rect::new(chip.x, chip.centre_y() - side / 2, side, side);
        let colour = if item.enabled {
            accent
        } else {
            mix(style.face, accent, 0.35)
        };
        canvas.fill_rounded_faded(square, theme::role_mark_radius(), colour, strength);
    }
    match item.detail.as_deref() {
        Some(detail) => {
            let (name, under) = words.split_top(words.height * 3 / 5);
            text.draw_in_ink(
                canvas,
                name,
                Align::Left,
                &item.label,
                style.text_size,
                Ink::faded(ink, strength),
            );
            text.draw_in_ink(
                canvas,
                under,
                Align::Left,
                detail,
                style.detail_size,
                Ink::faded(style.ink_detail, strength),
            );
        }
        None => {
            text.draw_in_ink(
                canvas,
                words,
                Align::Left,
                &item.label,
                style.text_size,
                Ink::faded(ink, strength),
            );
        }
    }
    if !arrow.is_empty() {
        opens_arrow(canvas, arrow, ink, strength);
    }
}

fn opens_arrow(canvas: &mut Canvas, area: Rect, colour: u32, strength: f64) {
    let side = (area.width * 9 / 16).min(area.height);
    let mark = Rect::new(area.right() - side, area.centre_y() - side / 2, side, side);
    icon::draw_faded(canvas, mark, &Common::TriangleRight, colour, strength);
}

pub fn drop_shadow(canvas: &mut Canvas, frame: Rect, strength: f64) {
    for [offset, opacity] in
        seeddesk_ui::appearance::theme::with(|t| t.elevation.widgets.menu_shadow_layers)
    {
        let alpha = f64::from(opacity) / 1000.0;
        canvas.fill_blended(
            Rect::new(frame.right(), frame.y + offset, offset, frame.height),
            theme::role_scrim(),
            alpha * strength,
        );
        canvas.fill_blended(
            Rect::new(frame.x + offset, frame.bottom(), frame.width, offset),
            theme::role_scrim(),
            alpha * strength,
        );
    }
}

/// What **Point at...** says about a menu named `name` at one point: the
/// menu, and the row under the point. `sources` names where the window
/// built and drew the menu; `item_sources` adds, for a choice, where pressing
/// it is decided and carried out.
#[allow(clippy::too_many_arguments)]
pub fn inspect<A>(
    hierarchy: &mut Hierarchy,
    placed: &Placed,
    rows: &[Row<A>],
    name: impl Into<String>,
    x: f64,
    y: f64,
    sources: &[WidgetSource],
    item_sources: impl Fn(&Item<A>) -> Vec<WidgetSource>,
) {
    if !placed.holds(x, y) {
        return;
    }
    hierarchy.push_rect(name, "menu", false, placed.panel, sources);
    if placed.bar.is_shown() && placed.bar.track.holds(x, y) {
        hierarchy.push_rect(
            "Menu scrollbar",
            "scrollbar",
            true,
            placed.bar.track,
            sources,
        );
        return;
    }
    let Some(index) = placed.row_at(x, y) else {
        return;
    };
    let area = placed.rows[index];
    match &rows[index] {
        Row::Item(item) => hierarchy.push_rect(
            item.label.clone(),
            "menu-item",
            item.enabled,
            area,
            &item_sources(item),
        ),
        Row::Separator => hierarchy.push_rect(
            "A rule between menu groups",
            "separator",
            false,
            area,
            sources,
        ),
        Row::Heading(heading) => {
            hierarchy.push_rect(heading.clone(), "heading", false, area, sources);
        }
        Row::Note(note) => {
            hierarchy.push_rect(note.clone(), "text", false, area, sources);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        grouped, inspect, layout, paint, step, Anchor, Item, MenuStyle, Placed, Row, Width,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::text::Text;
    use crate::theme;
    use crate::widget::Hierarchy;

    const WINDOW: Rect = Rect::new(0, 0, 800, 600);

    fn text() -> Text {
        Text::new().expect("the compiled-in font parses")
    }

    fn rows() -> Vec<Row<u8>> {
        grouped([
            (Item::new(1, "Open"), false),
            (Item::new(2, "Rename"), false),
            (Item::new(3, "Delete").danger(true), true),
        ])
    }

    #[test]
    fn a_viewport_budgets_mixed_heights_and_keeps_original_actions() {
        let text = text();
        let window = Rect::new(10, 20, 300, 180);
        let style = MenuStyle::standard();
        let mut rows = vec![Row::Heading("Choices".into()), Row::Separator];
        rows.extend(
            (0..30).map(|index| {
                Row::Item(Item::new(index, format!("Choice {index}")).detail("Details"))
            }),
        );
        let anchor = Anchor::Point(290, 190);
        let mut viewport = super::Viewport::new();
        let first = viewport.layout(&rows, anchor, window, &text, &style);
        assert_eq!(first.panel.intersect(window), first.panel);
        assert!(!first.bar.thumb.is_empty());
        assert!(first.rows.last().unwrap().is_empty());
        assert_eq!(
            first.rows[2].width,
            super::width(&rows, &text, &style) - style.padding * 2,
            "the scrollbar takes no room from the words"
        );
        viewport.reveal(&rows, rows.len() - 1, window, &style);
        let last = viewport.layout(&rows, anchor, window, &text, &style);
        let row = *last.rows.last().unwrap();
        assert!(!row.is_empty());
        assert_eq!(
            last.action_at(&rows, f64::from(row.x + 1), f64::from(row.y + 1)),
            Some(29)
        );
        for area in last.areas() {
            assert_eq!(area.intersect(window), area);
        }
        assert!(viewport.wheel(
            &rows,
            window,
            &style,
            crate::scroll_view::Wheel::notches(-1)
        ));
        let plain = super::place(&rows, 250, anchor, window, &style);
        assert_eq!(plain.panel.intersect(window), plain.panel);
        assert_eq!(plain.row_at(100.0, f64::from(window.bottom() + 2)), None);
    }

    #[test]
    fn a_rule_stands_between_groups_and_never_first() {
        let rows = grouped([
            (Item::new(1, "First"), true),
            (Item::new(2, "Second"), true),
        ]);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].item().is_some());
        assert_eq!(rows[1], Row::Separator);
    }

    #[test]
    fn a_menu_opens_past_the_pointer_and_turns_back_where_the_window_ends() {
        let style = MenuStyle::standard();
        let placed = layout(&rows(), Anchor::Point(100, 100), WINDOW, &text(), &style);
        assert_eq!((placed.panel.x, placed.panel.y), (102, 102));
        let corner = layout(&rows(), Anchor::Point(799, 599), WINDOW, &text(), &style);
        assert_eq!(corner.panel.right(), 797);
        assert_eq!(corner.panel.bottom(), 597);
        assert!(WINDOW.intersect(corner.panel) == corner.panel);
    }

    #[test]
    fn a_menu_hangs_under_its_control_and_a_list_opens_beside_its_row() {
        let style = MenuStyle::standard();
        let control = Rect::new(600, 20, 80, 30);
        let under = layout(&rows(), Anchor::Under(control), WINDOW, &text(), &style);
        assert_eq!(under.panel.right(), control.right());
        assert_eq!(under.panel.y, control.bottom() + 4);

        let menu = Rect::new(100, 100, 200, 120);
        let row = Rect::new(104, 140, 192, 30);
        let beside = layout(
            &rows(),
            Anchor::Beside { menu, row },
            WINDOW,
            &text(),
            &style,
        );
        assert_eq!(beside.panel.x, menu.right());
        assert_eq!(beside.rows[0].y, row.y, "its first row is level with it");
        let late = Rect::new(700, 100, 90, 120);
        let left = layout(
            &rows(),
            Anchor::Beside {
                menu: late,
                row: Rect::new(704, 140, 82, 30),
            },
            WINDOW,
            &text(),
            &style,
        );
        assert_eq!(left.panel.right(), late.x, "where the window ends first");
    }

    #[test]
    fn rows_stack_down_the_panel_and_a_rule_is_shorter_than_a_choice() {
        let style = MenuStyle::standard();
        let rows = rows();
        let placed = layout(&rows, Anchor::Point(10, 10), WINDOW, &text(), &style);
        assert_eq!(placed.rows.len(), rows.len());
        assert_eq!(placed.rows[0].y, placed.panel.y + style.padding);
        for pair in placed.rows.windows(2) {
            assert_eq!(pair[0].bottom(), pair[1].y);
        }
        assert_eq!(placed.rows[2].height, style.separator_height);
        assert_eq!(
            placed.panel.bottom(),
            placed.rows.last().expect("a row").bottom() + style.padding
        );
    }

    #[test]
    fn a_measured_menu_is_as_wide_as_its_words_within_its_bounds() {
        let style = MenuStyle {
            width: Width::Measured {
                least: 50,
                most: 400,
            },
            ..MenuStyle::standard()
        };
        let text = text();
        let short = layout(
            &[Row::Item(Item::new(0, "A"))],
            Anchor::Point(0, 0),
            WINDOW,
            &text,
            &style,
        );
        let long = layout(
            &[Row::Item(Item::new(0, "A much longer choice than that"))],
            Anchor::Point(0, 0),
            WINDOW,
            &text,
            &style,
        );
        assert_eq!(short.panel.width, 50);
        assert!(long.panel.width > short.panel.width);
        let opens = layout(
            &[Row::Item(
                Item::new(0, "A much longer choice than that").opens(true),
            )],
            Anchor::Point(0, 0),
            WINDOW,
            &text,
            &style,
        );
        assert_eq!(opens.panel.width, long.panel.width + style.arrow_room);
    }

    #[test]
    fn the_keys_walk_the_choices_round_and_skip_what_cannot_be_chosen() {
        let mut rows = rows();
        rows.insert(0, Row::Heading("About this".to_owned()));
        // Heading, Open, Rename, rule, Delete.
        assert_eq!(step(&rows, None, true), Some(1));
        assert_eq!(step(&rows, None, false), Some(4));
        assert_eq!(step(&rows, Some(2), true), Some(4), "over the rule");
        assert_eq!(step(&rows, Some(4), true), Some(1), "round past the last");
        assert_eq!(step(&rows, Some(1), false), Some(4), "round past the first");
        if let Row::Item(item) = &mut rows[2] {
            item.enabled = false;
        }
        assert_eq!(step(&rows, Some(1), true), Some(4), "over a greyed one");
        assert_eq!(step::<u8>(&[], None, true), None);
        assert_eq!(step(&[Row::<u8>::Separator], None, true), None);
    }

    #[test]
    fn only_a_choice_that_can_be_chosen_answers_a_press() {
        let style = MenuStyle::standard();
        let mut rows = rows();
        if let Row::Item(item) = &mut rows[1] {
            item.enabled = false;
        }
        let placed = layout(&rows, Anchor::Point(10, 10), WINDOW, &text(), &style);
        let at = |index: usize| {
            let row = placed.rows[index];
            (f64::from(row.centre_x()), f64::from(row.centre_y()))
        };
        assert_eq!(placed.action_at(&rows, at(0).0, at(0).1), Some(1));
        assert_eq!(placed.action_at(&rows, at(1).0, at(1).1), None, "greyed");
        assert_eq!(placed.item_at(&rows, at(1).0, at(1).1), Some(1));
        assert_eq!(placed.action_at(&rows, at(2).0, at(2).1), None, "a rule");
        assert_eq!(placed.item_at(&rows, at(2).0, at(2).1), None);
        assert!(placed.holds(at(2).0, at(2).1));
        assert_eq!(placed.action_at(&rows, 700.0, 500.0), None);
    }

    #[test]
    fn the_lit_row_is_lit_and_a_greyed_row_never_is() {
        let style = MenuStyle::standard();
        let mut rows = rows();
        if let Row::Item(item) = &mut rows[1] {
            item.enabled = false;
        }
        let text = text();
        let placed = layout(&rows, Anchor::Point(10, 10), WINDOW, &text, &style);
        let mut bytes = vec![0; 800 * 600 * 4];
        let mut canvas = Canvas::new(&mut bytes, 800, 600, 1);
        paint(
            &mut canvas,
            &text,
            &placed,
            &rows,
            Some(0),
            None,
            &style,
            1.0,
        );
        let probe = |canvas: &Canvas, row: Rect| canvas.pixel(row.right() - 3, row.centre_y());
        assert_eq!(probe(&canvas, placed.rows[0]), theme::row_selected());
        assert_eq!(probe(&canvas, placed.rows[3]), theme::role_dialog());
        paint(
            &mut canvas,
            &text,
            &placed,
            &rows,
            Some(1),
            None,
            &style,
            1.0,
        );
        assert_eq!(
            probe(&canvas, placed.rows[1]),
            theme::role_dialog(),
            "greyed"
        );
        paint(
            &mut canvas,
            &text,
            &placed,
            &rows,
            None,
            Some(3),
            &style,
            1.0,
        );
        assert_eq!(probe(&canvas, placed.rows[3]), theme::button_pressed());
        crate::frame_png::keep(&bytes, 800, 600, 1);
    }

    #[test]
    fn point_at_names_the_menu_and_the_row_under_the_point() {
        let style = MenuStyle::standard();
        let rows = rows();
        let placed = layout(&rows, Anchor::Point(10, 10), WINDOW, &text(), &style);
        let answer = |x: f64, y: f64| {
            let mut hierarchy = Hierarchy::new();
            inspect(
                &mut hierarchy,
                &placed,
                &rows,
                "Things to do",
                x,
                y,
                &[super::MENU_DRAW],
                |_| vec![super::MENU_DRAW],
            );
            hierarchy
                .finish(x, y)
                .map(|payload| {
                    payload
                        .nodes
                        .iter()
                        .map(|node| (node.label.clone(), node.role))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let row = |index: usize| {
            let area = placed.rows[index];
            (f64::from(area.centre_x()), f64::from(area.centre_y()))
        };
        let (x, y) = row(3);
        assert_eq!(
            answer(x, y),
            vec![
                ("Things to do".to_owned(), "menu"),
                ("Delete".to_owned(), "menu-item")
            ]
        );
        let (x, y) = row(2);
        assert_eq!(answer(x, y)[1].1, "separator");
        assert!(answer(700.0, 500.0).is_empty(), "off the menu, nothing");
    }

    #[test]
    fn a_note_is_a_row_of_words_nobody_can_choose() {
        let rows = vec![Row::<u8>::Note("Asking SeedDesk...".to_owned())];
        assert!(!rows[0].choosable());
        assert_eq!(step(&rows, None, true), None);
        let style = MenuStyle::standard();
        let text = text();
        let placed = layout(&rows, Anchor::Point(10, 10), WINDOW, &text, &style);
        assert_eq!(placed.rows[0].height, style.row_height);
        assert!(
            super::width(&rows, &text, &style)
                >= text.measure("Asking SeedDesk...", style.text_size)
        );
        let fixed = MenuStyle {
            width: Width::Fixed(77),
            ..style
        };
        assert_eq!(super::width(&rows, &text, &fixed), 77);
        let (x, y) = (
            f64::from(placed.rows[0].centre_x()),
            f64::from(placed.rows[0].centre_y()),
        );
        assert_eq!(placed.item_at(&rows, x, y), None);
    }

    #[test]
    fn an_empty_placed_menu_is_on_nothing() {
        let placed = Placed::default();
        assert!(!placed.holds(0.0, 0.0));
        assert_eq!(placed.areas().count(), 1);
    }
}
