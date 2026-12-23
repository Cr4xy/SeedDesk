//! Shared table widget for all columned lists so appearance, input, and "Point at..." behave
//! identically across windows.
//! Windows keep `Sort`, `ScrollView`, `Widths`, selection, and row semantics; this module handles
//! layout, painting, hit-testing, and inspection.

use std::ops::Range;

use seeddesk_ui::ButtonState;

use seeddesk_ui::appearance::skin::{self, State};

use crate::canvas::Canvas;
use crate::controls::Bevel;
use crate::geom::{whole_pixel, Rect};
use crate::icon::{self, Common};
use crate::keys::Key;
use crate::looks;
use crate::scroll_view::{Extent, ScrollView};
use crate::scrollbar::{Look, Scrollbar};
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{Hierarchy, WidgetSource};
use crate::widget_source;

#[must_use]
pub fn moved_index(
    key: Key,
    cursor: Option<usize>,
    count: usize,
    across: usize,
    page: usize,
) -> Option<usize> {
    let last = count.checked_sub(1)?;
    let across = across.max(1);
    let by = |back: bool, step: usize| {
        Some(match cursor {
            Some(at) if back => at.saturating_sub(step),
            Some(at) => at.saturating_add(step).min(last),
            None if back => last,
            None => 0,
        })
    };
    match key {
        Key::Up => by(true, across),
        Key::Down => by(false, across),
        Key::Left if across > 1 => by(true, 1),
        Key::Right if across > 1 => by(false, 1),
        Key::PageUp => by(true, page),
        Key::PageDown => by(false, page),
        Key::Home => Some(0),
        Key::End => Some(last),
        _ => None,
    }
}

pub const LAYOUT: WidgetSource = widget_source!(Definition);
pub const DRAW: WidgetSource = widget_source!(Draw);
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

pub const BEVELLED_GROUND: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .table_bevelled_ground
    .argb();
pub const BEVELLED_ALTERNATE: u32 =
    seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
        .table_bevelled_alternate
        .argb();
pub const BEVELLED_HOVERED: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .table_bevelled_hovered
    .argb();
pub const BEVELLED_HEADING: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .table_bevelled_heading
    .argb();
pub const BEVELLED_HEADING_HOVERED: u32 =
    seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
        .table_bevelled_heading_hovered
        .argb();
/// The mark on the heading that orders the bevelled table, and the line
/// between two headings while it is being moved.
pub const BEVELLED_SORT: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .table_bevelled_sort
    .argb();

#[must_use]
pub fn bevelled_heading_pressed() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| {
        t.palette.widgets.table_bevelled_heading_pressed.argb()
    })
}

#[must_use]
pub fn bevelled_selected() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.table_bevelled_selected.argb())
}

#[must_use]
pub fn bevelled_selected_ink() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.table_bevelled_selected_ink.argb())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    /// Preferred `width` when space permits, squeezing down to `minimum` (never narrower) when the
    /// table is narrower than declared widths.
    Fixed { width: i32, minimum: i32 },
    /// Shares remaining width evenly with other `Fill` columns; `Fixed` columns squeeze to their
    /// minimums before `Fill` drops below `minimum`.
    Fill { minimum: i32 },
    /// Shares remaining width evenly within [`minimum`, `maximum`], leaving space beyond `maximum`
    /// empty; sideways-scrolling tables never squeeze below `minimum` and scroll instead.
    Share { minimum: i32, maximum: i32 },
}

impl Width {
    #[must_use]
    pub const fn minimum(self) -> i32 {
        match self {
            Self::Fixed { width, minimum } => {
                if minimum < width {
                    minimum
                } else {
                    width
                }
            }
            Self::Fill { minimum } | Self::Share { minimum, .. } => minimum,
        }
    }

    #[must_use]
    pub const fn fills(self) -> bool {
        matches!(self, Self::Fill { .. })
    }

    #[must_use]
    pub const fn flexible(self) -> bool {
        matches!(self, Self::Fill { .. } | Self::Share { .. })
    }
}

/// What the two directions a column is ordered in are called, for
/// **Point at...**: the first is the smallest first, the second the largest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Orders {
    pub ascending: &'static str,
    pub descending: &'static str,
}

impl Orders {
    pub const SIZE: Self = Self {
        ascending: "smallest first",
        descending: "largest first",
    };
    pub const NAME: Self = Self {
        ascending: "A to Z",
        descending: "Z to A",
    };
    pub const TIME: Self = Self {
        ascending: "oldest first",
        descending: "newest first",
    };

    #[must_use]
    pub const fn said(self, ascending: bool) -> &'static str {
        if ascending {
            self.ascending
        } else {
            self.descending
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Column<'a> {
    pub heading: &'a str,
    pub width: Width,
    pub align: Align,
    pub sorts: bool,
    pub orders: Orders,
    /// A second, quieter line under its heading — a column set aside says
    /// so here — which also gives the heading the style's noted face.
    pub note: Option<&'a str>,
}

impl<'a> Column<'a> {
    #[must_use]
    pub const fn fill(heading: &'a str, minimum: i32) -> Self {
        Self {
            heading,
            width: Width::Fill { minimum },
            align: Align::Left,
            sorts: true,
            orders: Orders::NAME,
            note: None,
        }
    }

    #[must_use]
    pub const fn fixed(heading: &'a str, width: i32, minimum: i32) -> Self {
        Self {
            heading,
            width: Width::Fixed { width, minimum },
            align: Align::Right,
            sorts: true,
            orders: Orders::SIZE,
            note: None,
        }
    }

    #[must_use]
    pub const fn share(heading: &'a str, minimum: i32, maximum: i32) -> Self {
        Self {
            heading,
            width: Width::Share { minimum, maximum },
            align: Align::Right,
            sorts: true,
            orders: Orders::SIZE,
            note: None,
        }
    }

    #[must_use]
    pub const fn noted(mut self, note: &'a str) -> Self {
        self.note = Some(note);
        self
    }

    #[must_use]
    pub const fn aligned(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    #[must_use]
    pub const fn ordered(mut self, orders: Orders) -> Self {
        self.orders = orders;
        self
    }

    #[must_use]
    pub const fn unsorted(mut self) -> Self {
        self.sorts = false;
        self
    }

    #[must_use]
    pub const fn wide(mut self, width: i32) -> Self {
        if let Width::Fixed { minimum, .. } | Width::Share { minimum, .. } = self.width {
            self.width = Width::Fixed { width, minimum };
        }
        self
    }
}

pub use seeddesk_app_ui::sort::{Sort, Sorted};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Headings {
    #[default]
    Columns,
    /// Side by side at the left, each as wide as its words: a table whose rows
    /// are not drawn in columns is still ordered by them.
    Words,
}

/// How a table wider than its window scrolls sideways: the first `frozen`
/// columns stand still at its left, and the rest pass under `scroll`,
/// counted in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sideways {
    pub frozen: usize,
    pub scroll: ScrollView,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub count: usize,
    /// The narrowest a tile is, for a table that holds several things in a
    /// row. The tiles share the whole width out between them, so no empty
    /// lane runs down the table's right-hand edge.
    pub tile: Option<i32>,
}

impl Rows {
    #[must_use]
    pub const fn new(count: usize) -> Self {
        Self { count, tile: None }
    }

    #[must_use]
    pub const fn tiles(count: usize, width: i32) -> Self {
        Self {
            count,
            tile: Some(width),
        }
    }

    fn across(self, width: i32) -> usize {
        match self.tile {
            Some(tile) => usize::try_from((width / tile.max(1)).max(1)).unwrap_or(1),
            None => 1,
        }
    }
}

/// Visual style for tables (`standard` or `bevelled`). Windows override colors or metrics here
/// rather than drawing a custom table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TableStyle {
    pub frame: Option<Bevel>,
    pub ground: u32,
    pub alternate: Option<u32>,
    pub hovered: u32,
    pub selected: u32,
    pub selected_ink: Option<u32>,
    pub focus: Option<u32>,
    /// A row something carried over the window would land in if let go: its
    /// face, and the line round it and how thick that is.
    pub landing: u32,
    pub landing_edge: (u32, i32),
    pub header: u32,
    pub header_rule: u32,
    pub heading_hovered: Option<u32>,
    pub heading_pressed: Option<u32>,
    pub separator: Option<u32>,
    pub separator_active: u32,
    pub heading_ink: u32,
    pub heading_sorted: u32,
    pub heading_hovered_ink: u32,
    pub heading_size: f32,
    pub noted_face: Option<u32>,
    pub noted_ink: u32,
    pub sort_mark: u32,
    pub sort_mark_width: i32,
    pub ink: u32,
    pub empty_ink: u32,
    pub text_size: f32,
    pub padding: i32,
    pub header_height: i32,
    pub row_height: i32,
    pub scrollbar_width: i32,
    pub scrollbar: Look,
    pub thumb_inset: i32,
    pub raised: Option<Bevel>,
    /// How much of each side of the line between two headings takes hold of
    /// it, in a table whose columns a person may resize.
    pub divider_grab: i32,
}

impl TableStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            frame: None,
            ground: theme::role_background(),
            alternate: Some(theme::role_row_alternate()),
            hovered: theme::role_row_hovered(),
            selected: theme::row_selected(),
            selected_ink: None,
            focus: Some(theme::row_focused()),
            landing: theme::drop_target(),
            landing_edge: (theme::drop_edge(), theme::drop_edge_width()),
            header: theme::role_chrome(),
            header_rule: theme::role_divider(),
            heading_hovered: None,
            heading_pressed: None,
            separator: None,
            separator_active: theme::row_focused(),
            heading_ink: theme::role_text_muted(),
            heading_sorted: theme::role_text(),
            heading_hovered_ink: theme::role_text(),
            heading_size: theme::small_text_size(),
            noted_face: None,
            noted_ink: theme::role_text_muted(),
            sort_mark: theme::role_text(),
            sort_mark_width: 12,
            ink: theme::role_text(),
            empty_ink: theme::role_text_muted(),
            text_size: theme::text_size(),
            padding: theme::role_padding(),
            header_height: theme::header_height(),
            row_height: theme::row_height(),
            scrollbar_width: theme::role_scrollbar_width(),
            scrollbar: Look::standard(),
            thumb_inset: 2,
            raised: None,
            divider_grab: 7,
        }
    }

    #[must_use]
    pub fn bevelled() -> Self {
        let bevel = theme::bevel();
        Self {
            frame: Some(bevel),
            ground: role_bevelled_ground(),
            alternate: Some(role_bevelled_alternate()),
            hovered: role_bevelled_hovered(),
            selected: bevelled_selected(),
            selected_ink: Some(bevelled_selected_ink()),
            focus: None,
            header: role_bevelled_heading(),
            header_rule: theme::role_bevel_shadow(),
            heading_hovered: Some(role_bevelled_heading_hovered()),
            heading_pressed: Some(bevelled_heading_pressed()),
            separator: Some(theme::role_bevel_shadow()),
            separator_active: role_bevelled_sort(),
            heading_sorted: theme::role_text_strong(),
            heading_hovered_ink: theme::role_text_muted(),
            heading_size: theme::text_size(),
            sort_mark: role_bevelled_sort(),
            sort_mark_width: seeddesk_ui::appearance::metric(14),
            padding: 6,
            row_height: seeddesk_ui::appearance::metric(22),
            scrollbar_width: 12,
            thumb_inset: 0,
            raised: Some(bevel),
            ..Self::standard()
        }
    }

    #[must_use]
    pub const fn text(mut self, size: f32) -> Self {
        self.text_size = size;
        self.heading_size = size;
        self
    }

    #[must_use]
    pub fn face(&self, row: usize, look: RowLook) -> Option<u32> {
        // Where a drop would land is drawn over everything else: while a drag
        // stands over the window, that is the one thing being looked for.
        if look.landing {
            Some(self.landing)
        } else if look.selected {
            Some(self.selected)
        } else if look.hovered {
            Some(self.hovered)
        } else if row % 2 == 1 {
            self.alternate
        } else {
            None
        }
    }

    /// Row outline color and thickness; drop targets use a thicker border because their fill alone
    /// is too close to the selection color.
    #[must_use]
    pub fn edge(&self, look: RowLook) -> Option<(u32, i32)> {
        if look.landing {
            Some(self.landing_edge)
        } else if look.focused {
            self.focus.map(|colour| (colour, 1))
        } else {
            None
        }
    }

    #[must_use]
    pub fn ink_on(&self, look: RowLook, ink: u32) -> u32 {
        match self.selected_ink {
            Some(selected) if look.selected => selected,
            _ => ink,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowLook {
    pub selected: bool,
    pub focused: bool,
    pub hovered: bool,
    /// Whether something carried over the window would land here.
    pub landing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Heading(usize),
    /// The line after one column, which a person drags to share the width of
    /// that column and the next out differently.
    Divider(usize),
    Thumb,
    Track,
    AcrossThumb,
    AcrossTrack,
    /// One thing the table holds, by its place in the whole ordered list.
    Row(usize),
    /// The part of the table below its last row.
    Empty,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pointer {
    pub hovered: Option<Part>,
    pub pressed: Option<Part>,
    pub resizing: Option<usize>,
}

impl Pointer {
    #[must_use]
    pub fn heading(self, column: usize) -> ButtonState {
        if self.pressed == Some(Part::Heading(column)) {
            ButtonState::Pressed
        } else if self.hovered == Some(Part::Heading(column)) {
            ButtonState::Hovered
        } else {
            ButtonState::Idle
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub area: Rect,
    /// The strip of headings, as wide as the table, over the scrollbar too.
    pub header: Rect,
    pub headings: Vec<Rect>,
    /// The line after each column a person may drag, in a table whose
    /// columns are resized; empty where there is none.
    pub dividers: Vec<Rect>,
    /// Where the rows stand, which leaves the scrollbar out.
    pub body: Rect,
    /// Each column's left edge, relative to the body, and its width.
    pub spans: Vec<(i32, i32)>,
    pub bar: Scrollbar,
    /// How many columns stand still at the left of a table that scrolls
    /// sideways, the part of the body they stand in, and the part the other
    /// columns pass through — the whole body in a table that does not.
    pub frozen: usize,
    pub still: Rect,
    pub moving: Rect,
    /// The sideways scrollbar, which is not there when every column fits,
    /// how wide the moving columns are together, and how far they are
    /// scrolled.
    pub across_bar: Scrollbar,
    pub content_width: i32,
    pub offset: i32,
    pub count: usize,
    pub across: usize,
    pub row_height: i32,
    pub tile_width: i32,
    pub first: usize,
    /// How many whole rows the window has room for.
    pub visible: usize,
}

#[must_use]
pub fn lay_out(
    text: &Text,
    area: Rect,
    columns: &[Column<'_>],
    rows: Rows,
    scroll: ScrollView,
    style: &TableStyle,
    headings: Headings,
) -> Table {
    laid_out(text, area, columns, rows, scroll, None, style, headings)
}

#[must_use]
pub fn lay_out_sideways(
    text: &Text,
    area: Rect,
    columns: &[Column<'_>],
    rows: Rows,
    scroll: ScrollView,
    sideways: Sideways,
    style: &TableStyle,
) -> Table {
    laid_out(
        text,
        area,
        columns,
        rows,
        scroll,
        Some(sideways),
        style,
        Headings::Columns,
    )
}

#[allow(clippy::too_many_arguments)]
fn laid_out(
    text: &Text,
    area: Rect,
    columns: &[Column<'_>],
    rows: Rows,
    scroll: ScrollView,
    sideways: Option<Sideways>,
    style: &TableStyle,
    headings: Headings,
) -> Table {
    let inner = style
        .frame
        .map_or(area, |frame| area.inset(frame.thickness));
    let (header, below) = inner.split_top(style.header_height);
    let row_height = style.row_height.max(1);
    let rows_in = |height: i32| usize::try_from(height / row_height).unwrap_or(0);
    let lines = |across: usize| rows.count.div_ceil(across.max(1));
    // The bar's room is kept whether or not the rows scroll, so that columns and tiles stay where
    // they are while rows come and go.
    let (rows_area, track) = below.split_right(style.scrollbar_width);
    let wide = sideways.map_or_else(Wide::default, |sideways| {
        Wide::of(columns, sideways.frozen, rows_area.width)
    });
    let (body, foot) = if wide.scrolls() {
        rows_area.split_bottom(style.scrollbar_width)
    } else {
        (rows_area, Rect::EMPTY)
    };
    let visible = rows_in(body.height);
    let across = rows.across(body.width);
    let tile_width = match rows.tile {
        Some(_) => body.width / i32::try_from(across).unwrap_or(1).max(1),
        None => body.width,
    };
    let extent = Extent::new(lines(across), visible);
    let first = scroll.within(extent);
    let bar = if extent.scrolls() {
        scroll.bar(track, extent).inset(style.thumb_inset)
    } else {
        Scrollbar::NONE
    };

    let (spans, frozen, still, moving, across_bar, content_width, offset) = match sideways {
        Some(sideways) => {
            let (still, moving) = body.split_left(wide.frozen_width.min(body.width));
            let reach = Extent::pixels(wide.content, moving.width);
            let offset = i32::try_from(sideways.scroll.within(reach)).unwrap_or(0);
            let across_bar = if wide.scrolls() {
                let track = Rect::new(moving.x, foot.y, moving.width, foot.height);
                sideways
                    .scroll
                    .bar_across(track, reach)
                    .inset(style.thumb_inset)
            } else {
                Scrollbar::NONE
            };
            let spans = wide
                .spans
                .iter()
                .enumerate()
                .map(|(index, (left, width))| {
                    if index < wide.frozen {
                        (*left, *width)
                    } else {
                        (wide.frozen_width + left - offset, *width)
                    }
                })
                .collect();
            (
                spans,
                wide.frozen,
                still,
                moving,
                across_bar,
                wide.content,
                offset,
            )
        }
        None => (
            spans(columns, body.width),
            0,
            Rect::new(body.x, body.y, 0, body.height),
            body,
            Scrollbar::NONE,
            body.width,
            0,
        ),
    };
    let column_header = Rect::new(header.x, header.y, body.width, header.height);
    let placed = match headings {
        Headings::Columns => spans
            .iter()
            .map(|(left, width)| Rect::new(column_header.x + left, header.y, *width, header.height))
            .collect(),
        Headings::Words => {
            let mut rest = column_header;
            columns
                .iter()
                .map(|column| {
                    let width = text.measure(column.heading, style.heading_size)
                        + style.padding * 2
                        + style.sort_mark_width;
                    let (cell, after) = rest.split_left(width);
                    rest = after;
                    cell
                })
                .collect()
        }
    };
    Table {
        area,
        header,
        headings: placed,
        dividers: Vec::new(),
        body,
        spans,
        bar,
        frozen,
        still,
        moving,
        across_bar,
        content_width,
        offset,
        count: rows.count,
        across,
        row_height,
        tile_width,
        first,
        visible,
    }
}

/// How the columns of a table that scrolls sideways stand before they are
/// scrolled: each at its own width, the frozen ones at the left, the rest
/// after them, however far past the window that takes them.
#[derive(Clone, Debug, Default)]
struct Wide {
    spans: Vec<(i32, i32)>,
    frozen: usize,
    frozen_width: i32,
    viewport: i32,
    content: i32,
}

impl Wide {
    fn of(columns: &[Column<'_>], frozen: usize, width: i32) -> Self {
        let frozen = frozen.min(columns.len());
        let natural = |column: &Column<'_>| match column.width {
            Width::Fixed { width, .. } => width.max(0),
            Width::Fill { minimum } | Width::Share { minimum, .. } => minimum.max(0),
        };
        let frozen_width: i32 = columns[..frozen].iter().map(natural).sum();
        let viewport = (width - frozen_width).max(0);
        let moving = &columns[frozen..];
        let fixed: i32 = moving
            .iter()
            .filter(|column| !column.width.flexible())
            .map(natural)
            .sum();
        let sharing = moving
            .iter()
            .filter(|column| column.width.flexible())
            .count();
        let even = (viewport - fixed).max(0) / i32::try_from(sharing).unwrap_or(1).max(1);
        let mut widths: Vec<i32> = moving
            .iter()
            .map(|column| match column.width {
                Width::Fixed { width, .. } => width.max(0),
                Width::Share { minimum, maximum } => even.min(maximum).max(minimum).max(0),
                Width::Fill { .. } => 0,
            })
            .collect();
        let filling = moving.iter().filter(|column| column.width.fills()).count();
        if filling > 0 {
            let used: i32 = widths.iter().sum();
            let share = (viewport - used).max(0) / i32::try_from(filling).unwrap_or(1);
            for (width, column) in widths.iter_mut().zip(moving) {
                if let Width::Fill { minimum } = column.width {
                    *width = share.max(minimum).max(0);
                }
            }
        }
        let mut spans = Vec::with_capacity(columns.len());
        let mut x = 0;
        for column in &columns[..frozen] {
            spans.push((x, natural(column)));
            x += natural(column);
        }
        let mut x = 0;
        for width in widths {
            spans.push((x, width));
            x += width;
        }
        Self {
            spans,
            frozen,
            frozen_width,
            viewport,
            content: x,
        }
    }

    fn scrolls(&self) -> bool {
        self.content > self.viewport
    }
}

/// Returns `(left_relative_to_first, width)` per column across `total`: Fixed holds width while
/// Fill keeps its minimum, then Fixed shrinks proportionally to `(width - minimum)` before Fill
/// drops below minimum.
/// Fill columns absorb any leftover integer-division rounding pixels.
#[must_use]
pub fn spans(columns: &[Column<'_>], total: i32) -> Vec<(i32, i32)> {
    let fixed: i32 = columns
        .iter()
        .filter_map(|column| match column.width {
            Width::Fixed { width, .. } => Some(width.max(0)),
            Width::Fill { .. } | Width::Share { .. } => None,
        })
        .sum();
    let minimum_fixed: i32 = columns
        .iter()
        .filter(|column| !column.width.flexible())
        .map(|column| column.width.minimum().max(0))
        .sum();
    let filling = columns.iter().filter(|column| column.width.fills()).count();
    let sharing = columns
        .iter()
        .filter(|column| column.width.flexible())
        .count();
    let fill_minimum: i32 = columns
        .iter()
        .filter(|column| column.width.flexible())
        .map(|column| column.width.minimum().max(0))
        .sum();
    let fixed_target = (total - fill_minimum).max(minimum_fixed).min(fixed);
    let reducible = fixed - minimum_fixed;
    let retained = fixed_target - minimum_fixed;

    let mut widths: Vec<i32> = columns
        .iter()
        .map(|column| match column.width {
            Width::Fixed { width, .. } => {
                let width = width.max(0);
                let minimum = column.width.minimum().max(0);
                if fixed_target >= fixed || reducible <= 0 {
                    width
                } else {
                    minimum + (width - minimum) * retained / reducible
                }
            }
            Width::Fill { .. } | Width::Share { .. } => 0,
        })
        .collect();
    // The columns that share the width out take their even part of it, as
    // far as their bounds allow; the ones that fill take whatever is left.
    if sharing > filling {
        let used: i32 = widths.iter().sum();
        let even = (total - used).max(0) / i32::try_from(sharing).unwrap_or(1);
        for (width, column) in widths.iter_mut().zip(columns) {
            if let Width::Share { maximum, .. } = column.width {
                *width = even.min(maximum).max(0);
            }
        }
    }
    if filling > 0 {
        let used: i32 = widths.iter().sum();
        let left = (total - used).max(0);
        let share = left / i32::try_from(filling).unwrap_or(1);
        let mut extra = left - share * i32::try_from(filling).unwrap_or(1);
        for (width, column) in widths.iter_mut().zip(columns) {
            if column.width.fills() {
                *width = share + i32::from(extra > 0);
                extra -= 1;
            }
        }
    }
    let mut x = 0;
    widths
        .into_iter()
        .map(|width| {
            let span = (x, width);
            x += width;
            span
        })
        .collect()
}

impl Table {
    /// The same table with the line after every column but the last made
    /// something a person can drag.
    #[must_use]
    pub fn resizable(mut self, style: &TableStyle) -> Self {
        let grab = style.divider_grab.max(1);
        let header = Rect::new(
            self.header.x,
            self.header.y,
            self.body.width,
            self.header.height,
        );
        self.dividers = self
            .spans
            .iter()
            .take(self.spans.len().saturating_sub(1))
            .enumerate()
            .map(|(index, (left, width))| {
                Rect::new(
                    header.x + left + width - grab / 2,
                    header.y,
                    grab,
                    header.height,
                )
                .intersect(header)
                .intersect(self.heading_strip(index))
            })
            .collect();
        self
    }

    /// The part of the body one column's cells can be seen in: the still
    /// part for a frozen column, the moving part for the others.
    #[must_use]
    pub fn strip(&self, column: usize) -> Rect {
        if column < self.frozen {
            self.still
        } else {
            self.moving
        }
    }

    #[must_use]
    pub fn heading_strip(&self, column: usize) -> Rect {
        let strip = self.strip(column);
        Rect::new(strip.x, self.header.y, strip.width, self.header.height)
    }

    #[must_use]
    pub fn shown_heading(&self, column: usize) -> Rect {
        self.headings.get(column).map_or(Rect::EMPTY, |area| {
            area.intersect(self.heading_strip(column))
        })
    }

    #[must_use]
    pub fn shown_cell(&self, column: usize, row: Rect) -> Rect {
        self.cell(column, row).intersect(self.strip(column))
    }

    #[must_use]
    pub fn across_extent(&self) -> Extent {
        Extent::pixels(self.content_width, self.moving.width)
    }

    #[must_use]
    pub fn extent(&self) -> Extent {
        Extent::new(self.lines(), self.visible)
    }

    #[must_use]
    pub fn lines(&self) -> usize {
        self.count.div_ceil(self.across.max(1))
    }

    #[must_use]
    pub fn page(&self) -> usize {
        self.visible.max(1) * self.across.max(1)
    }

    /// Where one row stands, by its place among the rows. A row scrolled out
    /// of sight answers a box outside the body, which the body's clip keeps
    /// off the screen.
    #[must_use]
    pub fn line(&self, line: usize) -> Rect {
        let offset =
            i64::try_from(line).unwrap_or(i64::MAX) - i64::try_from(self.first).unwrap_or(i64::MAX);
        let y = i64::from(self.body.y) + offset * i64::from(self.row_height);
        Rect::new(
            self.body.x,
            i32::try_from(y).unwrap_or(i32::MAX),
            self.body.width,
            self.row_height,
        )
    }

    #[must_use]
    pub fn row(&self, index: usize) -> Rect {
        let across = self.across.max(1);
        let line = self.line(index / across);
        if across == 1 {
            return line;
        }
        let column = i32::try_from(index % across).unwrap_or(0);
        Rect::new(
            line.x + column * self.tile_width,
            line.y,
            self.tile_width,
            line.height,
        )
    }

    #[must_use]
    pub fn cell(&self, column: usize, row: Rect) -> Rect {
        let (left, width) = self.spans.get(column).copied().unwrap_or((0, 0));
        Rect::new(row.x + left, row.y, width, row.height)
    }

    #[must_use]
    pub fn column(&self, column: usize) -> Rect {
        self.cell(column, self.body)
    }

    /// The things worth drawing, as places in the whole ordered list: every
    /// row in sight, and the one the bottom of the table cuts through.
    #[must_use]
    pub fn drawn(&self) -> Range<usize> {
        let across = self.across.max(1);
        let start = self.first.saturating_mul(across).min(self.count);
        let end = self
            .first
            .saturating_add(self.visible + 1)
            .saturating_mul(across)
            .min(self.count);
        start..end
    }

    #[must_use]
    pub fn row_at(&self, x: f64, y: f64) -> Option<usize> {
        if !self.body.holds(x, y) {
            return None;
        }
        let down = usize::try_from((whole_pixel(y) - self.body.y) / self.row_height.max(1)).ok()?;
        let across = if self.across > 1 {
            usize::try_from((whole_pixel(x) - self.body.x) / self.tile_width.max(1))
                .ok()?
                .min(self.across - 1)
        } else {
            0
        };
        let index = (self.first + down)
            .checked_mul(self.across.max(1))?
            .checked_add(across)?;
        (index < self.count).then_some(index)
    }

    #[must_use]
    pub fn column_at(&self, x: f64) -> Option<usize> {
        let pixel = whole_pixel(x);
        (0..self.spans.len()).find(|column| {
            let shown = self.shown_cell(*column, self.body);
            pixel >= shown.x && pixel < shown.right()
        })
    }

    /// What one point of the table is. A heading answers only when it orders
    /// the table, so a window's hover follows only what can be pressed.
    #[must_use]
    pub fn part_at(&self, columns: &[Column<'_>], x: f64, y: f64) -> Option<Part> {
        if self.header.holds(x, y) {
            if let Some(divider) = self.dividers.iter().position(|area| area.holds(x, y)) {
                return Some(Part::Divider(divider));
            }
            return (0..self.headings.len())
                .zip(columns)
                .position(|(index, column)| column.sorts && self.shown_heading(index).holds(x, y))
                .map(Part::Heading);
        }
        if self.bar.thumb.holds(x, y) {
            return Some(Part::Thumb);
        }
        if self.bar.track.holds(x, y) {
            return Some(Part::Track);
        }
        if self.across_bar.thumb.holds(x, y) {
            return Some(Part::AcrossThumb);
        }
        if self.across_bar.track.holds(x, y) {
            return Some(Part::AcrossTrack);
        }
        if self.body.holds(x, y) {
            return Some(self.row_at(x, y).map_or(Part::Empty, Part::Row));
        }
        None
    }

    /// Moves cursor for list keys (Up/Down by row, Left/Right by tile only when tiled,
    /// PageUp/PageDown by page, Home/End).
    /// With no cursor, downward keys start at first and upward keys at last; returns `None` on
    /// empty tables or unhandled keys.
    #[must_use]
    pub fn moved(&self, key: Key, cursor: Option<usize>) -> Option<usize> {
        moved_index(key, cursor, self.count, self.across, self.page())
    }

    #[must_use]
    pub fn line_of(&self, index: usize) -> usize {
        index / self.across.max(1)
    }

    #[must_use]
    pub fn probes(&self) -> Vec<Rect> {
        let mut probes = vec![
            self.area,
            self.header,
            self.body,
            self.bar.track,
            self.bar.thumb,
            self.across_bar.track,
            self.across_bar.thumb,
        ];
        probes.extend((0..self.headings.len()).map(|column| self.shown_heading(column)));
        probes.extend(self.dividers.iter().copied());
        probes.extend(
            self.drawn()
                .map(|index| self.row(index).intersect(self.body)),
        );
        probes.retain(|area| !area.is_empty());
        probes
    }

    /// Populates the "Point at..." hierarchy at `(x, y)` (table -> header/heading/divider,
    /// scrollbar/thumb, or rows).
    /// Returns the hit `Part` so the caller can append row and cell details after the table's own
    /// levels.
    pub fn inspect(
        &self,
        nodes: &mut Hierarchy,
        columns: &[Column<'_>],
        sort: Option<Sorted>,
        words: &Described<'_>,
        x: f64,
        y: f64,
    ) -> Option<Part> {
        if !self.area.holds(x, y) {
            return None;
        }
        let mut placed = vec![LAYOUT, DRAW];
        placed.extend(words.placed);
        nodes.push_rect(words.table, words.role, false, self.area, &placed);
        if self.header.holds(x, y) {
            nodes.push_rect(
                words.headings,
                "table-header",
                false,
                self.header,
                &[LAYOUT, DRAW],
            );
            if let Some(divider) = self.dividers.iter().position(|area| area.holds(x, y)) {
                let name = |index: usize| columns.get(index).map_or("", |column| column.heading);
                nodes.push_rect(
                    format!("Resize {} and {} columns", name(divider), name(divider + 1)),
                    "separator",
                    true,
                    self.dividers[divider],
                    &with(&[DRAW, HIT_TEST], words.resize),
                );
                return Some(Part::Divider(divider));
            }
            let (index, column) = columns
                .iter()
                .enumerate()
                .find(|(index, _)| self.shown_heading(*index).holds(x, y))?;
            let area = self.shown_heading(index);
            let named = match column.note {
                Some(note) => format!("{}, {note}", column.heading),
                None => column.heading.to_owned(),
            };
            let label = match sort.filter(|sorted| sorted.column == index) {
                Some(sorted) => format!("{named} ({})", column.orders.said(sorted.ascending)),
                None => named,
            };
            let sources = if column.sorts {
                with(&[DRAW, HIT_TEST], words.sort)
            } else {
                vec![DRAW]
            };
            nodes.push_rect(label, "column-header", column.sorts, area, &sources);
            return column.sorts.then_some(Part::Heading(index));
        }
        if self.bar.track.holds(x, y) {
            let scroll = with(&[crate::scrollbar::DRAW, HIT_TEST], words.scroll);
            nodes.push_rect(words.scrollbar, "scrollbar", true, self.bar.track, &scroll);
            if self.bar.thumb.holds(x, y) {
                nodes.push_rect(
                    format!(
                        "Row {} of {}",
                        crate::regional::integer(self.first + 1),
                        crate::regional::integer(self.lines())
                    ),
                    "scrollbar-thumb",
                    true,
                    self.bar.thumb,
                    &scroll,
                );
                return Some(Part::Thumb);
            }
            return Some(Part::Track);
        }
        if self.across_bar.track.holds(x, y) {
            let scroll = with(&[crate::scrollbar::DRAW, HIT_TEST], words.scroll);
            let track = self.across_bar.track;
            nodes.push_rect(words.across, "scrollbar", true, track, &scroll);
            if self.across_bar.thumb.holds(x, y) {
                let first = self
                    .column_at(f64::from(self.moving.x))
                    .unwrap_or(self.frozen);
                let named = columns.get(first).map_or("", |column| column.heading);
                nodes.push_rect(
                    format!("Scrolled to {named}"),
                    "scrollbar-thumb",
                    true,
                    self.across_bar.thumb,
                    &scroll,
                );
                return Some(Part::AcrossThumb);
            }
            return Some(Part::AcrossTrack);
        }
        if !self.body.holds(x, y) {
            return None;
        }
        nodes.push_rect(words.rows, "list", false, self.body, &[LAYOUT, DRAW]);
        Some(self.row_at(x, y).map_or(Part::Empty, Part::Row))
    }

    pub fn inspect_cell(
        &self,
        nodes: &mut Hierarchy,
        columns: &[Column<'_>],
        row: Rect,
        x: f64,
        said: impl FnOnce(usize) -> String,
        sources: &[WidgetSource],
    ) -> Option<usize> {
        let index = self.column_at(x)?;
        let column = columns.get(index)?;
        nodes.push_rect(
            format!("{}: {}", column.heading, said(index)),
            "cell",
            false,
            self.shown_cell(index, row),
            sources,
        );
        Some(index)
    }
}

fn with(first: &[WidgetSource], more: Option<WidgetSource>) -> Vec<WidgetSource> {
    let mut sources = first.to_vec();
    sources.extend(more);
    sources
}

/// What a table and its parts are called and what pressing them does, for
/// **Point at...**.
#[derive(Clone, Copy, Debug)]
pub struct Described<'a> {
    /// The whole table, and what kind of thing it is: a table, or a list
    /// whose rows are not drawn in columns.
    pub table: &'a str,
    pub role: &'static str,
    pub headings: &'a str,
    pub rows: &'a str,
    pub scrollbar: &'a str,
    pub across: &'a str,
    /// Where the window decides what the table holds and how it is placed.
    pub placed: &'a [WidgetSource],
    pub sort: Option<WidgetSource>,
    pub resize: Option<WidgetSource>,
    pub scroll: Option<WidgetSource>,
}

impl<'a> Described<'a> {
    #[must_use]
    pub const fn new(table: &'a str, rows: &'a str) -> Self {
        Self {
            table,
            role: "table",
            headings: "Column headings",
            rows,
            scrollbar: "Scrollbar",
            across: "Sideways scrollbar",
            placed: &[],
            sort: None,
            resize: None,
            scroll: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellAt {
    pub row: usize,
    pub column: usize,
    pub area: Rect,
    pub align: Align,
    pub look: RowLook,
}

impl CellAt {
    #[must_use]
    pub const fn inner(&self, style: &TableStyle) -> Rect {
        self.area.inset_xy(style.padding, 0)
    }

    pub fn write(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        style: &TableStyle,
        words: &str,
        ink: u32,
    ) {
        text.draw_in(
            canvas,
            self.inner(style),
            self.align,
            words,
            style.text_size,
            style.ink_on(self.look, ink),
        );
    }
}

/// Draw the whole of a table: its frame or ground, its headings, its rows
/// with what `cell` writes in them, and its scrollbar.
#[allow(clippy::too_many_arguments)]
pub fn paint(
    canvas: &mut Canvas,
    text: &Text,
    table: &Table,
    columns: &[Column<'_>],
    style: &TableStyle,
    sort: Option<Sorted>,
    pointer: Pointer,
    look: impl Fn(usize) -> RowLook,
    cell: impl FnMut(&mut Canvas, &CellAt),
) {
    paint_ground(canvas, table, style);
    paint_header(canvas, text, table, columns, style, sort, pointer);
    paint_rows(canvas, table, columns, style, look, cell);
    paint_bar(canvas, table, style, pointer);
}

pub fn paint_ground(canvas: &mut Canvas, table: &Table, style: &TableStyle) {
    let ground = looks::widget().rest(looks::colour(style.ground));
    let look = match style.frame {
        Some(frame) => looks::bevelled(ground, frame),
        None => ground,
    };
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::field(canvas, theme, looks::area(table.area), &look, State::REST);
    });
}

pub fn paint_header(
    canvas: &mut Canvas,
    text: &Text,
    table: &Table,
    columns: &[Column<'_>],
    style: &TableStyle,
    sort: Option<Sorted>,
    pointer: Pointer,
) {
    let header = table.header;
    canvas.fill(header, style.header);
    canvas.fill(
        Rect::new(header.x, header.bottom() - 1, header.width, 1),
        style.header_rule,
    );
    for (index, (area, column)) in table.headings.iter().zip(columns).enumerate() {
        let strip = table.heading_strip(index);
        let state = if column.sorts {
            pointer.heading(index)
        } else {
            ButtonState::Idle
        };
        let sorted = sort
            .filter(|sorted| sorted.column == index)
            .map(|sorted| sorted.ascending);
        let divider = table.dividers.get(index).is_some_and(|_| {
            pointer.hovered == Some(Part::Divider(index)) || pointer.resizing == Some(index)
        });
        let _control = column.sorts.then(crate::shown_text::control);
        canvas.clipped(strip, |canvas| {
            paint_heading(canvas, text, *area, column, style, sorted, state, divider);
        });
    }
}

/// Draw one heading in `area`: its ground for the state it is in, the line at
/// its right, its words, and when it orders the table, the mark that says
/// which way round — pointing up for smallest first.
#[allow(clippy::too_many_arguments)]
pub fn paint_heading(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    column: &Column<'_>,
    style: &TableStyle,
    sorted: Option<bool>,
    state: ButtonState,
    divider_active: bool,
) {
    match state {
        ButtonState::Pressed => {
            if let Some(face) = style.heading_pressed {
                canvas.fill(area, face);
            }
        }
        ButtonState::Hovered => {
            if let Some(face) = style.heading_hovered {
                canvas.fill(area, face);
            }
        }
        ButtonState::Idle | ButtonState::Disabled => {
            if let (Some(_), Some(face)) = (column.note, style.noted_face) {
                canvas.fill(area, face);
            }
        }
    }
    // The line between two headings, which the rows below do not repeat.
    // Lit and wider while the pointer has found it or is moving it, so the
    // narrow place a person drags is seen.
    if let Some(separator) = style.separator {
        canvas.fill(
            Rect::new(
                area.right() - 1,
                area.y + 4,
                if divider_active { 2 } else { 1 },
                (area.height - 8).max(0),
            ),
            if divider_active {
                style.separator_active
            } else {
                separator
            },
        );
    }
    let mut inner = area.inset_xy(style.padding, 0);
    if let Some(note) = column.note {
        let (words, under) = inner.split_bottom(inner.height / 2);
        text.draw_in(
            canvas,
            under,
            column.align,
            note,
            style.heading_size,
            style.noted_ink,
        );
        inner = words;
    }
    let (label, mark) = match sorted {
        Some(_) => inner.split_right(style.sort_mark_width),
        None => (inner, Rect::EMPTY),
    };
    if let Some(ascending) = sorted {
        sort_mark(canvas, mark, ascending, style.sort_mark);
    }
    let ink = if column.note.is_some() {
        style.noted_ink
    } else if sorted.is_some() {
        style.heading_sorted
    } else if state == ButtonState::Hovered {
        style.heading_hovered_ink
    } else {
        style.heading_ink
    };
    text.draw_in(
        canvas,
        label,
        column.align,
        column.heading,
        style.heading_size,
        ink,
    );
}

pub fn sort_mark(canvas: &mut Canvas, area: Rect, ascending: bool, colour: u32) {
    const SIDE: i32 = 9;
    let picture = if ascending {
        Common::TriangleUp
    } else {
        Common::TriangleDown
    };
    icon::draw(canvas, Rect::centred_in(area, SIDE, SIDE), &picture, colour);
}

/// Draw the rows in sight on their faces, each cell handed to `cell` to fill.
/// Nothing is drawn outside the body, and a row of which nothing would show —
/// past the body's edge, or beside what a partial frame repaints — is passed
/// over without asking `cell`, which therefore only draws.
pub fn paint_rows(
    canvas: &mut Canvas,
    table: &Table,
    columns: &[Column<'_>],
    style: &TableStyle,
    look: impl Fn(usize) -> RowLook,
    mut cell: impl FnMut(&mut Canvas, &CellAt),
) {
    canvas.clipped(table.body, |canvas| {
        for index in table.drawn() {
            let row = table.row(index);
            if !canvas.reaches(row) {
                continue;
            }
            let looks = look(index);
            paint_row(canvas, row, index, looks, style);
            for (column, spec) in columns.iter().enumerate() {
                canvas.clipped(table.strip(column), |canvas| {
                    cell(
                        canvas,
                        &CellAt {
                            row: index,
                            column,
                            area: table.cell(column, row),
                            align: spec.align,
                            look: looks,
                        },
                    );
                });
            }
        }
    });
}

/// Draw one row's face and the line round it, for a row `index` from the
/// top of the whole list.
pub fn paint_row(canvas: &mut Canvas, area: Rect, index: usize, look: RowLook, style: &TableStyle) {
    let face = style.face(index, look).unwrap_or(style.ground);
    let card = looks::widget().rest(looks::colour(face));
    let card = match style.edge(look) {
        Some((colour, thickness)) => card.edge(thickness, looks::colour(colour)),
        None => card,
    };
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::card(canvas, theme, looks::area(area), &card, State::REST);
    });
}

pub fn paint_empty(
    canvas: &mut Canvas,
    text: &Text,
    table: &Table,
    style: &TableStyle,
    words: &str,
) {
    let area = Rect::new(
        table.body.x,
        table.body.y,
        table.body.width,
        style.row_height.min(table.body.height),
    );
    text.draw_in(
        canvas,
        area.inset_xy(style.padding, 0),
        Align::Left,
        words,
        style.text_size,
        style.empty_ink,
    );
}

pub fn paint_bar(canvas: &mut Canvas, table: &Table, style: &TableStyle, pointer: Pointer) {
    for (bar, thumb) in [
        (table.bar, Part::Thumb),
        (table.across_bar, Part::AcrossThumb),
    ] {
        let lit = pointer.hovered == Some(thumb) || pointer.pressed == Some(thumb);
        let look = if lit {
            style.scrollbar.lit()
        } else {
            style.scrollbar
        };
        match style.raised {
            Some(bevel) => bar.paint_raised(canvas, look, bevel),
            None => bar.paint(canvas, look),
        }
    }
}

/// The widths a person gave a table's columns by dragging the lines between
/// their headings, and the drag under way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Widths {
    /// One width per column, or nothing for a column at its declared width.
    chosen: Vec<Option<i32>>,
    drag: Option<Drag>,
}

/// A divider being dragged: where the pointer took hold of it, and the two
/// columns' widths at that moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Drag {
    divider: usize,
    origin: i32,
    left: i32,
    right: i32,
}

impl Widths {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            chosen: Vec::new(),
            drag: None,
        }
    }

    #[must_use]
    pub fn applied<'a>(&self, columns: &[Column<'a>]) -> Vec<Column<'a>> {
        columns
            .iter()
            .enumerate()
            .map(
                |(index, column)| match self.chosen.get(index).copied().flatten() {
                    Some(width) => column.wide(width),
                    None => *column,
                },
            )
            .collect()
    }

    /// Widths chosen earlier, one per column, for a window that keeps them
    /// from one run to the next.
    #[must_use]
    pub const fn chosen(chosen: Vec<Option<i32>>) -> Self {
        Self { chosen, drag: None }
    }

    /// The width chosen for one column, or nothing while it stands at its
    /// declared one.
    #[must_use]
    pub fn width(&self, column: usize) -> Option<i32> {
        self.chosen.get(column).copied().flatten()
    }

    /// Starts resizing `divider` at `x`, returning whether it exists.
    /// Snapshots every non-Fill column a narrow table has squeezed at its laid-out width, so the
    /// table does not squeeze it again and make the divider drift from the pointer.
    pub fn press(&mut self, table: &Table, columns: &[Column<'_>], divider: usize, x: i32) -> bool {
        let (Some(left), Some(right)) = (table.spans.get(divider), table.spans.get(divider + 1))
        else {
            return false;
        };
        self.chosen = columns
            .iter()
            .zip(&table.spans)
            .enumerate()
            .map(|(index, (column, (_, width)))| match column.width {
                Width::Fill { .. } => None,
                Width::Fixed {
                    width: declared, ..
                } if declared == *width => self.width(index),
                Width::Fixed { .. } | Width::Share { .. } => Some(*width),
            })
            .collect();
        self.drag = Some(Drag {
            divider,
            origin: x,
            left: left.1,
            right: right.1,
        });
        true
    }

    /// Updates widths for pointer position `x`, clamping both adjacent columns to their minimums
    /// and returning whether any width changed.
    /// `Fill` columns keep taking remaining space, so dragging a `Fill` column's edge only adjusts
    /// the opposite column.
    pub fn drag(&mut self, columns: &[Column<'_>], x: i32) -> bool {
        let Some(drag) = self.drag else {
            return false;
        };
        let (Some(left), Some(right)) = (columns.get(drag.divider), columns.get(drag.divider + 1))
        else {
            return false;
        };
        let least = left.width.minimum().saturating_sub(drag.left);
        let most = drag.right.saturating_sub(right.width.minimum());
        if least > most {
            return false;
        }
        let delta = x.saturating_sub(drag.origin).clamp(least, most);
        if self.chosen.len() < columns.len() {
            self.chosen.resize(columns.len(), None);
        }
        let before = self.chosen.clone();
        if !left.width.fills() {
            self.chosen[drag.divider] = Some(drag.left.saturating_add(delta));
        }
        if !right.width.fills() {
            self.chosen[drag.divider + 1] = Some(drag.right.saturating_sub(delta));
        }
        self.chosen != before
    }

    pub fn release(&mut self) -> bool {
        self.drag.take().is_some()
    }

    #[must_use]
    pub fn resizing(&self) -> Option<usize> {
        self.drag.map(|drag| drag.divider)
    }
}

/// The current theme's bevelled ground; `BEVELLED_GROUND` keeps Original available.
pub fn role_bevelled_ground() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.table_bevelled_ground.argb())
}
/// The current theme's bevelled alternate; `BEVELLED_ALTERNATE` keeps Original available.
pub fn role_bevelled_alternate() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.table_bevelled_alternate.argb())
}
/// The current theme's bevelled hovered; `BEVELLED_HOVERED` keeps Original available.
pub fn role_bevelled_hovered() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.table_bevelled_hovered.argb())
}
/// The current theme's bevelled heading; `BEVELLED_HEADING` keeps Original available.
pub fn role_bevelled_heading() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.table_bevelled_heading.argb())
}
/// The current theme's bevelled heading hovered; `BEVELLED_HEADING_HOVERED` keeps Original available.
pub fn role_bevelled_heading_hovered() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| {
        t.palette.widgets.table_bevelled_heading_hovered.argb()
    })
}
/// The current theme's bevelled sort; `BEVELLED_SORT` keeps Original available.
pub fn role_bevelled_sort() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.table_bevelled_sort.argb())
}
#[cfg(test)]
mod tests {
    use super::{
        lay_out, lay_out_sideways, paint, spans, Column, Described, Headings, Orders, Part,
        Pointer, RowLook, Rows, Sideways, Sort, Sorted, Table, TableStyle, Widths, LAYOUT,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::keys::Key as K;
    use crate::scroll_view::ScrollView;
    use crate::scrollbar::Scrollbar;
    use crate::text::{Align, Text};
    use crate::widget::Hierarchy;

    const COLUMNS: [Column<'static>; 3] = [
        Column::fill("Name", 120),
        Column::fixed("Size", 80, 32),
        Column::fixed("Modified", 140, 32).ordered(Orders::TIME),
    ];

    fn table_style() -> TableStyle {
        TableStyle {
            header_height: 24,
            row_height: 24,
            ..TableStyle::standard()
        }
    }
    fn table(text: &Text, rows: usize, scroll: usize) -> Table {
        lay_out(
            text,
            Rect::new(10, 20, 400, 24 * 11),
            &COLUMNS,
            Rows::new(rows),
            ScrollView::at(scroll),
            &table_style(),
            Headings::Columns,
        )
    }

    #[test]
    fn table_spans_scrolling_hit_testing_sorting_and_key_navigation() {
        let text = Text::new().expect("font");

        assert_eq!(spans(&COLUMNS, 400), vec![(0, 180), (180, 80), (260, 140)]);
        assert_eq!(
            spans(
                &[
                    Column::fill("A", 10),
                    Column::fixed("B", 50, 20),
                    Column::fill("C", 10)
                ],
                151
            ),
            vec![(0, 51), (51, 50), (101, 50)]
        );
        let narrow = spans(&COLUMNS, 250);
        assert_eq!(narrow.iter().map(|(_, w)| w).sum::<i32>(), 250);
        assert!(narrow[0].1 >= 120 && narrow[1].1 < 80 && narrow[2].1 < 140);
        let tiny = spans(&COLUMNS, 50);
        assert_eq!((tiny[0].1, tiny[1].1, tiny[2].1), (0, 32, 32));
        let shared = [
            Column::fixed("Recorded", 100, 100),
            Column::share("A", 50, 120),
            Column::share("B", 50, 120),
        ];
        assert_eq!(spans(&shared, 300), vec![(0, 100), (100, 100), (200, 100)]);
        let wide = spans(&shared, 1000);
        assert_eq!((wide[1].1, wide[2].1), (120, 120));
        assert_eq!(
            spans(&[Column::share("A", 10, 40), Column::fill("B", 10)], 200),
            vec![(0, 40), (40, 160)]
        );

        let short = table(&text, 5, 0);
        assert!(!short.bar.is_shown() && short.bar.track.is_empty() && short.visible == 10);
        let long = table(&text, 50, 0);
        // No column moves when there come to be more rows than fit.
        assert_eq!((short.body, &short.headings), (long.body, &long.headings));
        assert!(
            long.bar.is_shown() && long.body.width == 400 - TableStyle::standard().scrollbar_width
        );
        assert_eq!(
            (long.header.width, long.headings[2].right()),
            (400, long.body.right())
        );

        let sc = table(&text, 50, 7);
        assert_eq!(
            (sc.first, sc.row(7).y, sc.row(8).y, sc.drawn()),
            (7, sc.body.y, sc.body.y + 24, 7..18)
        );
        let past = table(&text, 50, 400);
        assert_eq!((past.first, past.drawn()), (40, 40..50));

        let hit = table(&text, 50, 3);
        let h1 = Rect::new(hit.headings[1].x, hit.headings[1].y, 10, 10).middle();
        let (rx, ry) = hit.row(5).middle();
        let (tx, ty) = hit.bar.thumb.middle();
        assert_eq!(
            (
                hit.part_at(&COLUMNS, h1.0, h1.1),
                hit.part_at(&COLUMNS, rx, ry),
                hit.part_at(&COLUMNS, tx, ty)
            ),
            (
                Some(Part::Heading(1)),
                Some(Part::Row(5)),
                Some(Part::Thumb)
            )
        );
        let short2 = table(&text, 2, 0);
        let (ex, ey) = short2.row(6).middle();
        assert_eq!(
            (
                short2.part_at(&COLUMNS, ex, ey),
                short2.part_at(&COLUMNS, 0.0, 0.0)
            ),
            (Some(Part::Empty), None)
        );
        let unsorted = [COLUMNS[0].unsorted(), COLUMNS[1], COLUMNS[2]];
        let (ux, uy) = short2.headings[0].middle();
        assert_eq!(short2.part_at(&unsorted, ux, uy), None);

        let sort = Sort::new("name", true);
        assert_eq!(
            (sort.toggled("name", true), sort.toggled("size", false)),
            (Sort::new("name", false), Sort::new("size", false))
        );
        assert_eq!(
            Sort::new("size", false).order(1.cmp(&2)),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            sort.sorted(&["size", "name"]),
            Some(Sorted {
                column: 1,
                ascending: true
            })
        );
        assert_eq!(sort.sorted(&["size"]), None);

        for (key, cur, exp) in [
            (K::Down, None, Some(0)),
            (K::Up, None, Some(49)),
            (K::Down, Some(3), Some(4)),
            (K::Up, Some(0), Some(0)),
            (K::PageDown, Some(3), Some(13)),
            (K::PageDown, Some(45), Some(49)),
            (K::End, Some(3), Some(49)),
            (K::Home, Some(30), Some(0)),
            (K::Left, Some(3), None),
            (K::Enter, Some(3), None),
        ] {
            assert_eq!(long.moved(key, cur), exp, "{key:?} {cur:?}");
        }
        assert_eq!(table(&text, 0, 0).moved(K::Down, None), None);

        let tile_st = TableStyle {
            header_height: 24,
            row_height: 100,
            ..TableStyle::standard()
        };
        let tiles = lay_out(
            &text,
            Rect::new(0, 0, 400, 24 + 100 * 3),
            &COLUMNS,
            Rows::tiles(20, 100),
            ScrollView::new(),
            &tile_st,
            Headings::Words,
        );
        assert_eq!(
            (tiles.across, tiles.bar.is_shown(), tiles.lines()),
            (3, true, 7)
        );
        assert_eq!(
            (
                tiles.moved(K::Down, Some(1)),
                tiles.moved(K::Right, Some(1)),
                tiles.moved(K::PageDown, Some(1))
            ),
            (Some(4), Some(2), Some(10))
        );
        assert_eq!(
            (tiles.row(4).x, tiles.row(4).y),
            (tiles.body.x + tiles.tile_width, tiles.body.y + 100)
        );
        let (tx, ty) = tiles.row(5).middle();
        assert_eq!((tiles.row_at(tx, ty), tiles.line_of(5)), (Some(5), 1));
        assert!(tiles.headings[0].width < 100 && tiles.headings[1].x == tiles.headings[0].right());
    }

    #[test]
    fn table_divider_resize_and_sideways_frozen_scroll() {
        let text = Text::new().expect("font");
        let cols = [
            Column::fill("Name", 120),
            Column::fixed("PID", 66, 32),
            Column::fixed("User", 104, 32),
        ];
        let style = TableStyle::bevelled();
        let laid = |w: &Widths, width: i32| {
            lay_out(
                &text,
                Rect::new(0, 0, width, 300),
                &w.applied(&cols),
                Rows::new(3),
                ScrollView::new(),
                &style,
                Headings::Columns,
            )
        };
        let mut w = Widths::new();
        let t = laid(&w, 500).resizable(&style);
        assert_eq!(t.dividers.len(), 2);
        let (dx, dy) = t.dividers[1].middle();
        assert_eq!(t.part_at(&cols, dx, dy), Some(Part::Divider(1)));
        assert!(w.press(&t, &cols, 1, 300) && w.resizing() == Some(1) && w.drag(&cols, 320));
        let moved = laid(&w, 500);
        assert_eq!((moved.spans[1].1, moved.spans[2].1), (86, 84));
        assert!(
            w.drag(&cols, 9000)
                && laid(&w, 500).spans[2].1 == 32
                && w.release()
                && !w.drag(&cols, 0)
        );

        let t = laid(&Widths::new(), 500).resizable(&style);
        let mut w = Widths::new();
        assert!(w.press(&t, &cols, 0, 100) && w.drag(&cols, 90));
        let moved = laid(&w, 500);
        assert_eq!(
            (moved.spans[1].1, moved.spans[0].1),
            (76, t.spans[0].1 - 10)
        );
        assert!(!w.drag(&cols, -9000) || laid(&w, 500).spans[0].1 >= 120);

        let narrow = laid(&Widths::new(), 240);
        assert!(narrow.spans[1].1 < 66);
        let mut w = Widths::new();
        assert!(w.press(&narrow, &cols, 1, 100) && w.drag(&cols, 105));
        let moved = laid(&w, 240);
        assert_eq!(
            (moved.spans[1].1, moved.spans[2].1, moved.spans[0]),
            (
                narrow.spans[1].1 + 5,
                narrow.spans[2].1 - 5,
                narrow.spans[0]
            )
        );

        // Only a column the table squeezed, or one beside the divider, gets a
        // width of its own; what was chosen earlier stays chosen.
        let mut kept = Widths::chosen(vec![None, Some(90), None]);
        let t = laid(&kept, 500);
        assert_eq!((t.spans[1].1, t.spans[2].1), (90, 104));
        assert!(kept.press(&t, &kept.applied(&cols), 0, 100));
        assert_eq!((kept.width(1), kept.width(2)), (Some(90), None));
        assert!(kept.drag(&cols, 95) && kept.release());
        assert_eq!((kept.width(1), kept.width(2)), (Some(95), None));

        let sheet = |count: usize, across: usize| {
            let mut specs = vec![Column::fixed("Recorded", 100, 100).aligned(Align::Left)];
            specs.extend((0..count).map(|_| Column::share("Weight", 80, 200)));
            let side = Sideways {
                frozen: 1,
                scroll: ScrollView::at(across),
            };
            lay_out_sideways(
                &text,
                Rect::new(0, 0, 400, 24 + 24 * 10),
                &specs,
                Rows::new(30),
                ScrollView::at(0),
                side,
                &table_style(),
            )
        };
        let narrow = sheet(2, 0);
        assert_eq!(
            (narrow.across_bar, narrow.still.width, narrow.spans[1]),
            (Scrollbar::NONE, 100, (100, 145))
        );
        let wide = sheet(8, 0);
        assert!(wide.across_bar.is_shown() && wide.bar.is_shown());
        assert_eq!(
            (wide.content_width, wide.across_bar.track.x, wide.visible),
            (8 * 80, wide.moving.x, 9)
        );
        let sc = sheet(8, 100);
        assert_eq!((sc.offset, sc.spans[0], sc.spans[1].0), (100, (0, 100), 0));
        assert!(sc.shown_heading(1).is_empty());
        let (hx, hy) = sc.shown_heading(3).middle();
        assert_eq!((sc.part_at(&[], hx, hy), sc.column_at(hx)), (None, Some(3)));
        let (ax, ay) = sc.across_bar.thumb.middle();
        assert_eq!(sc.part_at(&[], ax, ay), Some(Part::AcrossThumb));
        let past = sheet(8, 9999);
        assert_eq!(past.offset, past.content_width - past.moving.width);
    }

    #[test]
    fn a_partial_frame_asks_only_for_the_rows_it_repaints() {
        let text = Text::new().expect("font");
        let (style, long) = (table_style(), table(&text, 50, 0));
        let mut bytes = vec![0_u8; 420 * 300 * 4];
        let mut canvas = Canvas::new(&mut bytes, 420, 300, 1);
        let mut rows = std::collections::BTreeSet::new();
        canvas.clipped(long.row(3).union(long.row(4)), |canvas| {
            super::paint_rows(
                canvas,
                &long,
                &COLUMNS,
                &style,
                |_| RowLook::default(),
                |_, cell| {
                    rows.insert(cell.row);
                },
            );
        });
        assert!(rows.into_iter().eq([3, 4]));
    }

    #[test]
    fn table_painting_bevelled_style_and_inspection() {
        let text = Text::new().expect("font");
        let style = table_style();
        let long = table(&text, 50, 0);
        let mut bytes = vec![0_u8; 420 * 300 * 4];
        let mut canvas = Canvas::new(&mut bytes, 420, 300, 1);
        let mut written = Vec::new();
        paint(
            &mut canvas,
            &text,
            &long,
            &COLUMNS,
            &style,
            Some(Sorted {
                column: 0,
                ascending: true,
            }),
            Pointer::default(),
            |i| RowLook {
                selected: i == 2,
                ..RowLook::default()
            },
            |_, cell| written.push((cell.row, cell.column)),
        );
        let in_sight: Vec<usize> = long
            .drawn()
            .filter(|row| !long.row(*row).intersect(long.body).is_empty())
            .collect();
        assert!(in_sight.len() + 1 >= long.drawn().len());
        let cells = |rows: &[usize]| -> Vec<(usize, usize)> {
            rows.iter()
                .flat_map(|row| (0..COLUMNS.len()).map(move |column| (*row, column)))
                .collect()
        };
        assert_eq!(written, cells(&in_sight), "every cell in sight, once");
        let px = |a: Rect| canvas.pixel(a.x + 1, a.y + 1);
        assert_eq!(
            (
                px(long.header),
                px(long.row(2)),
                px(long.row(1)),
                px(long.row(0))
            ),
            (
                style.header,
                style.selected,
                style.alternate.unwrap(),
                style.ground
            )
        );
        assert_eq!(
            canvas.pixel(long.bar.thumb.centre_x(), long.bar.thumb.y + 2),
            style.scrollbar.thumb
        );

        let bev = TableStyle::bevelled();
        let sel = RowLook {
            selected: true,
            ..RowLook::default()
        };
        assert!(bev.frame.is_some());
        assert_eq!(
            (
                bev.ink_on(sel, 0xff00_ff00),
                TableStyle::standard().ink_on(sel, 0xff00_ff00)
            ),
            (super::bevelled_selected_ink(), 0xff00_ff00)
        );
        let laid = lay_out(
            &text,
            Rect::new(0, 0, 300, 200),
            &COLUMNS,
            Rows::new(3),
            ScrollView::new(),
            &bev,
            Headings::Columns,
        );
        assert_eq!(laid.header.x, bev.frame.unwrap().thickness);
        assert_eq!(
            bev.face(
                0,
                RowLook {
                    landing: true,
                    selected: true,
                    ..RowLook::default()
                }
            ),
            Some(bev.landing)
        );
        let foc = RowLook {
            focused: true,
            ..RowLook::default()
        };
        assert_eq!(
            (
                TableStyle::standard().edge(foc).map(|(_, t)| t),
                bev.edge(foc)
            ),
            (Some(1), None)
        );
        assert_eq!(Column::fill("Name", 1).align, Align::Left);

        let words = Described::new("File list", "50 files");
        let sorted = Some(Sorted {
            column: 2,
            ascending: false,
        });
        let ask = |x: f64, y: f64| {
            let mut nodes = Hierarchy::new();
            let part = long.inspect(&mut nodes, &COLUMNS, sorted, &words, x, y);
            (part, nodes.finish(x, y).unwrap().nodes)
        };
        let (x, y) = long.headings[2].middle();
        let (part, nodes) = ask(x, y);
        assert_eq!(part, Some(Part::Heading(2)));
        assert_eq!(
            (nodes[0].label.as_str(), nodes[0].role, nodes[1].role),
            ("File list", "table", "table-header")
        );
        assert_eq!(
            (nodes[2].label.as_str(), nodes[2].interactive),
            ("Modified (newest first)", true)
        );
        assert!(nodes[0].sources.contains(&LAYOUT));
        let (x, y) = long.headings[0].middle();
        assert_eq!(ask(x, y).1[2].label, "Name");
        let (x, y) = long.bar.thumb.middle();
        let (part, nodes) = ask(x, y);
        assert_eq!(
            (part, nodes[2].label.as_str()),
            (Some(Part::Thumb), "Row 1 of 50")
        );
        let (x, y) = long.row(4).middle();
        let (part, nodes) = ask(x, y);
        assert_eq!(
            (part, nodes[1].label.as_str()),
            (Some(Part::Row(4)), "50 files")
        );
        let (cx, cy) = long.cell(0, long.row(4)).middle();
        let mut nodes = Hierarchy::new();
        assert_eq!(
            long.inspect_cell(
                &mut nodes,
                &COLUMNS,
                long.row(4),
                cx,
                |_| "Ärger".into(),
                &[]
            ),
            Some(0)
        );
        assert_eq!(nodes.finish(cx, cy).unwrap().nodes[0].label, "Name: Ärger");

        let noted = [Column::fill("Weight", 50).noted("retired")];
        let nl = lay_out(
            &text,
            Rect::new(0, 0, 300, 200),
            &noted,
            Rows::new(3),
            ScrollView::new(),
            &TableStyle::standard(),
            Headings::Columns,
        );
        let (nx, ny) = nl.headings[0].middle();
        let mut nodes = Hierarchy::new();
        nl.inspect(
            &mut nodes,
            &noted,
            None,
            &Described::new("Sheet", "3 rows"),
            nx,
            ny,
        );
        assert_eq!(
            nodes.finish(nx, ny).unwrap().nodes[2].label,
            "Weight, retired"
        );
    }
}
