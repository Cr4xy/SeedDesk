//! Single source of truth for layout, hit-testing, and coordinate conversion (`Layout` +
//! `Placement`) so drawing and pointer never drift; labels clip instead of resizing boxes so layout
//! works headlessly without a font (except `tooltip`, which is font-measured, placed beside the
//! button, and dismissed on move).

use crate::app::export_dialog::{Estimate, Matte, QUALITIES};
use crate::app::{
    colour_name, App, Command, Dialog, Drag, Handle, Target, Tip, PALETTE, RECENT_COLOURS,
};
use crate::art::Icon;
use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::image::{FloodArea, Image};
use crate::inspect::WidgetSource;
use crate::messages;
use crate::pictures::Pictures;
use crate::text::{Align, Text};
use crate::tool::{
    spray_amount_name, tilt_name, tolerance_percent, Dashes, Edge, Selecting, Tool, CALLOUT_SIZES,
    OPACITIES, SIZES, SPRAY_AMOUNTS, STAR_POINTS, TEXT_SIZES, TILTS, TOLERANCES,
};
use seeddesk_app_drawing::{icon, looks, widget_source};
use seeddesk_app_services::regional;
use seeddesk_app_widgets::choice::{self, SegmentedStyle};
use seeddesk_app_widgets::colour_picker;
use seeddesk_app_widgets::colour_picker::swatch::{self, SwatchStyle};
use seeddesk_app_widgets::controls::{self, ButtonEdge, ButtonStyle, CheckBoxStyle, Look};
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::number_field::{self, NumberField, NumberStyle};
use seeddesk_app_widgets::scroll_view::{self, ScrollView};
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Words};
use seeddesk_app_widgets::zoom_pan::{Axes, Fit, Keep, Placed, Setup};
use seeddesk_app_widgets::{theme, tooltip as help};
use seeddesk_ui::appearance::{metric, skin, theme as appearance_theme, Ink};

#[cfg(test)]
const WELL: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .app_paint_view_well
    .argb();
fn chosen_color() -> u32 {
    appearance_theme::with(|t| t.palette.widgets.app_paint_view_chosen_color.argb())
}
const ANTS_DASH: i32 = 4;

fn bar_button(chosen: bool) -> ButtonStyle {
    ButtonStyle {
        edge: ButtonEdge::Flat {
            radius: theme::role_radius(),
        },
        label_inset: GAP / 2,
        ..ButtonStyle::standard(if chosen { Look::Primary } else { Look::Plain })
    }
}

fn palette_height() -> i32 {
    metric(46)
}
/// Two buttons abreast with the same gap on either side of them, the line down the right edge
/// standing in the last one.
fn column_width() -> i32 {
    tool_width() * 2 + GAP * 3
}

/// Icon-only tool buttons replace the old 84px text labels so 4 more fit in a narrow window
/// (`tool_width` = 44 logical px).
const GROUP_GAP: i32 = 10;
/// Between the groups of settings in the column, and between the rows of one group: tight enough
/// that all of them fit beside the picture in the window as it first opens.
const SETTINGS_GAP: i32 = 8;
const ROW_GAP: i32 = 2;
fn tool_width() -> i32 {
    metric(44)
}
/// 30px tool button height lets 8 rows of tools and all active tool settings fit inside Paint's
/// initial window height.
fn tool_height() -> i32 {
    metric(30)
}
fn size_height() -> i32 {
    metric(22)
}
const SWATCH: i32 = 18;
const CURRENT_SWATCH: i32 = 28;
fn zoom_width() -> i32 {
    metric(32)
}
fn zoom_actual_width() -> i32 {
    metric(52)
}

/// How many buttons stand abreast in `column`.
fn abreast(column: Rect) -> usize {
    if GAP * 2 + tool_width() * 2 <= column.right() {
        2
    } else {
        usize::from(GAP + tool_width() <= column.right())
    }
}

/// How many ways of laying a line stand abreast: the three an outline has share one row.
const fn dashes_abreast(tool: Tool, columns: usize) -> usize {
    if columns == 2 && tool.dash_styles().len() == Dashes::ENDLESS.len() {
        Dashes::ENDLESS.len()
    } else {
        columns
    }
}

/// The controls `tool` has that are pressed on and off or on to the next, in the rows they share.
const fn switches_of(tool: Tool) -> &'static [Target] {
    match tool {
        Tool::Rectangle => &[Target::Filled, Target::Corners],
        Tool::Text => &[Target::Bold, Target::Backed],
        Tool::Callout => &[Target::RestartCallouts],
        _ if tool.reads_filled() => &[Target::Filled],
        _ => &[],
    }
}

/// How tall the settings `tool` reads are under the tools, the gaps between their groups and not
/// the one above them included: what [`Layout::scrolled`] stacks there.
fn settings_height(tool: Tool, columns: usize) -> i32 {
    if columns == 0 {
        return 0;
    }
    let group_of = |shown: bool, count: usize, columns: usize| {
        let rows = i32::try_from(count.div_ceil(columns)).unwrap_or(0);
        if shown && rows > 0 {
            rows * (size_height() + ROW_GAP) - ROW_GAP + SETTINGS_GAP
        } else {
            0
        }
    };
    let group = |shown: bool, count: usize| group_of(shown, count, columns);
    let switches = if switches_of(tool).is_empty() {
        0
    } else {
        theme::small_button_height() + SETTINGS_GAP
    };
    let select = tool == Tool::Select;
    let dashes = tool.dash_styles().len();
    (group(tool.reads_size(), SIZES.len())
        + switches
        + group(tool.reads_opacity(), OPACITIES.len())
        + group(select, Selecting::ALL.len())
        + group(tool.reads_tolerance(), TOLERANCES.len())
        + group(tool == Tool::Star, STAR_POINTS.len())
        + group(tool.scatters(), SPRAY_AMOUNTS.len())
        + group(tool.reads_tilt(), TILTS.len())
        + group_of(tool.reads_dashes(), dashes, dashes_abreast(tool, columns))
        + group(tool.reads_text_size(), TEXT_SIZES.len())
        + group(tool.reads_callout_size(), CALLOUT_SIZES.len())
        + group(tool.reads_edge(), tool.edges().len())
        - SETTINGS_GAP)
        .max(0)
}

fn options<T: Copy>(values: &[T], shown: bool, top: i32, column: Rect) -> Vec<(T, Rect)> {
    options_abreast(values, shown, top, column, abreast(column))
}

fn options_abreast<T: Copy>(
    values: &[T],
    shown: bool,
    top: i32,
    column: Rect,
    columns: usize,
) -> Vec<(T, Rect)> {
    let count = values.len();
    if !shown || columns == 0 || count == 0 {
        return Vec::new();
    }
    let down = count.div_ceil(columns) as i32;
    let area = Rect::new(
        GAP,
        top,
        settings_width(column),
        size_height() * down + ROW_GAP * (down - 1),
    );
    values
        .iter()
        .copied()
        .zip(choice::segment_grid(area, count, columns))
        .collect()
}

/// How wide the settings in `column` are: as wide as the tools above them.
fn settings_width(column: Rect) -> i32 {
    let across = abreast(column) as i32;
    (tool_width() * across + GAP * (across - 1)).max(0)
}

fn group_box<T>(placed: &[(T, Rect)]) -> Rect {
    placed
        .iter()
        .fold(Rect::EMPTY, |whole, (_, area)| whole.union(*area))
}

fn max_bottom<T>(placed: &[(T, Rect)]) -> Option<i32> {
    placed.iter().map(|(_, area)| area.bottom()).max()
}

fn find_rect<T: PartialEq>(placed: &[(T, Rect)], target: T) -> Option<Rect> {
    placed
        .iter()
        .find(|(candidate, _)| *candidate == target)
        .map(|(_, area)| *area)
}

fn swatch_grid(count: usize, start: i32, palette: Rect, width: i32) -> Vec<(usize, Rect)> {
    let mut grid = Vec::with_capacity(count);
    let columns = count as i32 / 2;
    let top = palette.y + (palette_height() - (SWATCH * 2 + 1)) / 2;
    for index in 0..count {
        let area = Rect::new(
            start + (index as i32 % columns) * (SWATCH + 1),
            top + (index as i32 / columns) * (SWATCH + 1),
            SWATCH,
            SWATCH,
        );
        // A window too narrow for the whole palette shows the colours that
        // fit rather than a row cut in half.
        if area.right() > width - MARGIN || area.bottom() > palette.bottom() {
            continue;
        }
        grid.push((index, area));
    }
    grid
}

fn option_style() -> SegmentedStyle {
    SegmentedStyle {
        label_inset: GAP / 2,
        ..SegmentedStyle::standard()
    }
}

const GAP: i32 = 4;
const MARGIN: i32 = 8;

const HANDLE: i32 = 12;

/// How much room a picture shown at the fitting zoom leaves around itself.
/// Enough for a handle on every side, so that fitting a picture in the window
/// never puts its own edges out of reach.
const FIT_MARGIN: i32 = MARGIN + HANDLE;

pub const PICTURE_VIEW: Setup = Setup::new(Axes::Together, 0.02, 32.0)
    .actual_at(1.0)
    .keeping(Keep::Inside);

pub const FIT: Fit = Fit::new()
    .with_margin(FIT_MARGIN as f64)
    .no_larger()
    .following();

const TOOL_ICON: i32 = 26;
const ZOOM_ICON: i32 = 14;
const TOGGLE_ICON: i32 = 16;
const OPACITY_SAMPLE: i32 = 12;
const STAR_SAMPLE: i32 = 16;
/// The room a callout size's sample stands in, and what is every sample's and what grows with the
/// size of how wide it is.
const CALLOUT_ROOM: i32 = 16;
const CALLOUT_SAMPLE: (i32, i32) = (4, 12);
/// Between an option's sample and the number beside it.
const SAMPLE_GAP: i32 = 3;
/// The patch of colour before a background's name.
const MATTE_SAMPLE: i32 = 14;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub window: Rect,
    pub toolbar: Rect,
    /// The commands with a button along the top. A window too narrow to hold
    /// them all holds the first of them: what is dropped is still reachable
    /// from the keyboard, and half a button would be worse than none.
    pub commands: Vec<(Command, Rect)>,
    pub column: Rect,
    pub column_view: Rect,
    pub column_extent: scroll_view::Extent,
    pub column_bar: seeddesk_app_widgets::scrollbar::Scrollbar,
    pub tools: Vec<(Tool, Rect)>,
    pub sizes: Vec<(i32, Rect)>,
    pub selecting: Vec<(Selecting, Rect)>,
    pub tolerances: Vec<(u32, Rect)>,
    pub opacities: Vec<(u32, Rect)>,
    pub star_points: Vec<(u32, Rect)>,
    pub spray_amounts: Vec<(u32, Rect)>,
    pub tilts: Vec<(i32, Rect)>,
    pub dashes: Vec<(Dashes, Rect)>,
    pub text_sizes: Vec<(u32, Rect)>,
    pub callout_sizes: Vec<(i32, Rect)>,
    pub edges: Vec<(Edge, Rect)>,
    pub filled: Rect,
    pub corners: Rect,
    pub bold: Rect,
    pub backed: Rect,
    pub restart: Rect,
    pub canvas: Rect,
    pub palette: Rect,
    pub primary: Rect,
    pub secondary: Rect,
    pub swatches: Vec<(usize, Rect)>,
    pub recent: Vec<(usize, Rect)>,
    pub status: Rect,
    pub zoom: Vec<(Command, Rect)>,
}

impl Layout {
    pub const HIT_TEST_SOURCE: WidgetSource = widget_source!(HitTest);
    pub const DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);

    #[cfg(test)]
    pub fn of(width: i32, height: i32, tool: Tool) -> Self {
        Self::scrolled(width, height, tool, ScrollView::new())
    }

    pub fn scrolled(width: i32, height: i32, tool: Tool, scroll: ScrollView) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let window = Rect::new(0, 0, width, height);
        let toolbar = Rect::new(0, 0, width, theme::toolbar_height().min(height));

        let commands = crate::commands::definitions()
            .toolbar_icons(toolbar.inset(4))
            .buttons;

        let style = status_style();
        let status = Rect::new(0, height - style.height, width, style.height.min(height));
        let mut zoom = Vec::with_capacity(Command::ZOOM.len());
        let mut right = width - style.padding;
        for command in Command::ZOOM.iter().rev() {
            let button_width = match command {
                Command::ZoomActual => zoom_actual_width(),
                _ => zoom_width(),
            };
            let area = Rect::new(
                right - button_width,
                status.y + 3,
                button_width,
                status.height - 6,
            );
            if area.x <= MARGIN {
                break;
            }
            zoom.push((*command, area));
            right = area.x - GAP;
        }
        zoom.reverse();

        let palette = Rect::new(
            0,
            status.y - palette_height(),
            width,
            palette_height().min((status.y - toolbar.bottom()).max(0)),
        );
        let primary = Rect::new(
            MARGIN,
            palette.y + (palette_height() - CURRENT_SWATCH) / 2,
            CURRENT_SWATCH,
            CURRENT_SWATCH,
        );
        let secondary = primary.offset(CURRENT_SWATCH + GAP, 0);
        let start = secondary.right() + GROUP_GAP;
        let swatches = swatch_grid(PALETTE.len(), start, palette, width);
        let recent_start = swatches
            .iter()
            .map(|(_, area)| area.right())
            .max()
            .unwrap_or(start)
            + GROUP_GAP;
        let recent = if swatches.len() < PALETTE.len() {
            Vec::new()
        } else {
            swatch_grid(RECENT_COLOURS, recent_start, palette, width)
        };

        let column = Rect::new(
            0,
            toolbar.bottom(),
            column_width().min(width),
            (palette.y - toolbar.bottom()).max(0),
        );
        let mut tools = Vec::with_capacity(Tool::ALL.len());
        for (index, tool) in Tool::ALL.iter().enumerate() {
            let area = Rect::new(
                GAP + (index as i32 % 2) * (tool_width() + GAP),
                column.y + MARGIN + (index as i32 / 2) * (tool_height() + GAP),
                tool_width(),
                tool_height(),
            );
            if area.right() > column.right() {
                continue;
            }
            tools.push((*tool, area));
        }
        // Below the tools, which never move, stand the settings the chosen one reads and no others.
        let below_tools = max_bottom(&tools).unwrap_or(column.y) + SETTINGS_GAP;
        let mut top = below_tools;
        macro_rules! stacked {
            ($values:expr, $shown:expr) => {{
                let placed = options($values, $shown, top, column);
                top = max_bottom(&placed).map_or(top, |bottom| bottom + SETTINGS_GAP);
                placed
            }};
        }
        let sizes = stacked!(&SIZES, tool.reads_size());
        let mut switches = Vec::new();
        if !switches_of(tool).is_empty() && abreast(column) > 0 {
            let wide = column.width - GAP * 2;
            let count = switches_of(tool).len() as i32;
            let each = (wide - GAP * (count - 1)) / count;
            for (index, target) in (0..).zip(switches_of(tool)) {
                let left = GAP + index * (each + GAP);
                let area = Rect::new(left, top, each, theme::small_button_height());
                switches.push((*target, area));
            }
            top += theme::small_button_height() + SETTINGS_GAP;
        }
        let switch = |target| find_rect(&switches, target).unwrap_or(Rect::EMPTY);
        let opacities = stacked!(&OPACITIES, tool.reads_opacity());
        let selecting = stacked!(&Selecting::ALL, tool == Tool::Select);
        let tolerances = stacked!(&TOLERANCES, tool.reads_tolerance());
        let star_points = stacked!(&STAR_POINTS, tool == Tool::Star);
        let spray_amounts = stacked!(&SPRAY_AMOUNTS, tool.scatters());
        let tilts = stacked!(&TILTS, tool.reads_tilt());
        let dashes = options_abreast(
            tool.dash_styles(),
            tool.reads_dashes(),
            top,
            column,
            dashes_abreast(tool, abreast(column)),
        );
        top = max_bottom(&dashes).map_or(top, |bottom| bottom + SETTINGS_GAP);
        let text_sizes = stacked!(&TEXT_SIZES, tool.reads_text_size());
        let callout_sizes = stacked!(&CALLOUT_SIZES, tool.reads_callout_size());
        let edges = stacked!(tool.edges(), tool.reads_edge());
        let content_bottom = top - SETTINGS_GAP;

        // The tool with the most settings decides for every tool whether there is room for a
        // scrollbar, so choosing another never moves the picture.
        let most = Tool::ALL
            .iter()
            .map(|tool| settings_height(*tool, abreast(column)))
            .max()
            .unwrap_or(0);
        let gutter = if below_tools + most + MARGIN - column.y > column.height {
            theme::role_scrollbar_width()
        } else {
            0
        };
        let column_view = column;
        let column = Rect::new(
            column.x,
            column.y,
            (column.width + gutter).min(width),
            column.height,
        );
        let column_extent =
            scroll_view::Extent::pixels(content_bottom + MARGIN - column.y, column.height);
        let column_bar = scroll.bar(
            Rect::new(column_view.right(), column.y, gutter, column.height),
            column_extent,
        );
        let offset = i32::try_from(scroll.offset().min(column_extent.furthest())).unwrap_or(0);
        let canvas = Rect::new(
            column.right(),
            toolbar.bottom(),
            (width - column.right()).max(0),
            (palette.y - toolbar.bottom()).max(0),
        );

        let mut layout = Self {
            window,
            toolbar,
            commands,
            column,
            column_view,
            column_extent,
            column_bar,
            tools,
            sizes,
            selecting,
            tolerances,
            opacities,
            star_points,
            spray_amounts,
            tilts,
            dashes,
            text_sizes,
            callout_sizes,
            edges,
            filled: switch(Target::Filled),
            corners: switch(Target::Corners),
            bold: switch(Target::Bold),
            backed: switch(Target::Backed),
            restart: switch(Target::RestartCallouts),
            canvas,
            palette,
            primary,
            secondary,
            swatches,
            recent,
            status,
            zoom,
        };
        layout.map_column_rects(|area| area.y -= offset);
        layout
    }

    /// Whether the five bands cover the whole window between them, as they do unless it is too low
    /// to hold them above each other.
    fn bands_fill_the_window(&self) -> bool {
        let beside = |one: Rect, other: Rect| {
            one.right() == other.x && (one.y, one.height) == (other.y, other.height)
        };
        let wide = |band: Rect| (band.x, band.width) == (self.window.x, self.window.width);
        self.toolbar.y == self.window.y
            && self.column.x == self.window.x
            && self.canvas.right() == self.window.right()
            && beside(self.column, self.canvas)
            && [self.toolbar, self.palette, self.status]
                .into_iter()
                .all(wide)
            && self.toolbar.bottom() == self.column.y
            && self.column.bottom() == self.palette.y
            && self.palette.bottom() == self.status.y
            && self.status.bottom() == self.window.bottom()
    }

    fn map_column_rects(&mut self, mut apply: impl FnMut(&mut Rect)) {
        macro_rules! each { ($($group:ident),*) => { $(for (_, area) in &mut self.$group { apply(area); })* }; }
        each!(
            tools,
            sizes,
            selecting,
            tolerances,
            opacities,
            star_points,
            spray_amounts,
            tilts,
            dashes,
            text_sizes,
            callout_sizes,
            edges
        );
        for area in [
            &mut self.filled,
            &mut self.corners,
            &mut self.bold,
            &mut self.backed,
            &mut self.restart,
        ] {
            apply(area);
        }
    }

    /// The controls pressed on and off or on to the next, where the tool in hand has them.
    pub fn switches(&self) -> impl Iterator<Item = (Target, Rect)> {
        [
            (Target::Filled, self.filled),
            (Target::Corners, self.corners),
            (Target::Bold, self.bold),
            (Target::Backed, self.backed),
            (Target::RestartCallouts, self.restart),
        ]
        .into_iter()
        .filter(|(_, area)| !area.is_empty())
    }

    pub fn for_interaction(&self) -> Self {
        let mut pressed = self.clone();
        pressed.map_column_rects(|area| *area = area.intersect(self.column_view));
        pressed
    }

    pub fn dialog(&self, dialog: &Dialog, text: &Text) -> DialogLayout {
        DialogLayout::of(self.window, dialog, text)
    }

    pub fn picker(&self, choosing: crate::app::Choosing) -> Option<colour_picker::panel::Placed> {
        let own = match choosing {
            crate::app::Choosing::First => self.primary,
            crate::app::Choosing::Second => self.secondary,
        };
        let under_the_toolbar = Rect::new(
            self.window.x,
            self.toolbar.bottom(),
            self.window.width,
            (self.window.bottom() - self.toolbar.bottom()).max(0),
        );
        colour_picker::panel::place(
            own,
            seeddesk_app_widgets::popover::Side::Above,
            under_the_toolbar,
            &colour_picker::panel::PanelStyle::large(),
        )
    }

    pub fn area_of(&self, target: Target) -> Option<Rect> {
        self.unclipped_area_of(target)
            .map(|area| {
                if target.is_column_control() {
                    area.intersect(self.column_view)
                } else {
                    area
                }
            })
            .filter(|area| !area.is_empty())
    }

    pub fn unclipped_area_of(&self, target: Target) -> Option<Rect> {
        let found = match target {
            Target::Command(command) => {
                find_rect(&self.commands, command).or_else(|| find_rect(&self.zoom, command))
            }
            Target::Tool(tool) => find_rect(&self.tools, tool),
            Target::Size(size) => find_rect(&self.sizes, size),
            Target::Tolerance(tolerance) => find_rect(&self.tolerances, tolerance),
            Target::Opacity(opacity) => find_rect(&self.opacities, opacity),
            Target::StarPoints(points) => find_rect(&self.star_points, points),
            Target::SprayAmount(amount) => find_rect(&self.spray_amounts, amount),
            Target::Selecting(selecting) => find_rect(&self.selecting, selecting),
            Target::Tilt(tilt) => find_rect(&self.tilts, tilt),
            Target::Dashes(dashes) => find_rect(&self.dashes, dashes),
            Target::TextSize(size) => find_rect(&self.text_sizes, size),
            Target::CalloutSize(size) => find_rect(&self.callout_sizes, size),
            Target::Edge(edge) => find_rect(&self.edges, edge),
            Target::Filled => Some(self.filled),
            Target::Corners => Some(self.corners),
            Target::Bold => Some(self.bold),
            Target::Backed => Some(self.backed),
            Target::RestartCallouts => Some(self.restart),
            Target::ColumnScroll => Some(self.column_bar.track),
            Target::Primary => Some(self.primary),
            Target::Secondary => Some(self.secondary),
            Target::Swatch(index) => find_rect(&self.swatches, index),
            Target::Recent(index) => find_rect(&self.recent, index),
            _ => None,
        };
        found.filter(|area| !area.is_empty())
    }
}

pub const PICKER_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);

pub fn size_style() -> NumberStyle {
    NumberStyle::standard()
}

pub fn size_layout(entry: Rect, number: &NumberField, text: &Text) -> number_field::Layout {
    number_field::Layout::new(entry, text, &number.format(), &size_style())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogLayout {
    pub frame: dialog::Placed,
    pub fields: Vec<(usize, Rect, Rect)>,
    pub keep: Rect,
    /// The ready-made numbers: percentages of the size, or qualities of an export.
    pub presets: Vec<(Target, Rect)>,
    /// The word before the two backgrounds an export may have.
    pub matte: Rect,
    pub mattes: Vec<(Matte, Rect)>,
    /// What an export's file comes to.
    pub size: Rect,
}

pub const SCALES: [i32; 3] = [25, 50, 200];

pub fn dialog_answers(dialog: &Dialog) -> [dialog::Button<'static>; 2] {
    [
        dialog::Button::plain(messages::text("Cancel")),
        dialog::Button::primary(dialog.panel.confirm()),
    ]
}

pub fn dialog_spec<'a>(dialog: &'a Dialog, answers: &'a [dialog::Button<'a>]) -> dialog::Spec<'a> {
    let rows = i32::try_from(dialog.fields.len()).unwrap_or(0);
    // Below the fields, the box keeping the proportions and the percentages; or for an export the
    // qualities, the file's size and, where it shows, the background.
    let below = match &dialog.export {
        Some(export) if export.see_through => 3,
        _ => 2,
    };
    let content = dialog::Content::exactly((rows + below) * DialogLayout::ROW);
    // Which answer the keyboard is on, when it is on one.
    let answer = match dialog.focused() {
        Some(Target::Cancel) => Some(0),
        Some(Target::Confirm) => Some(1),
        _ => None,
    };
    dialog::Spec::new(dialog.panel.title(), "", answers)
        .focused(answer)
        .content(content)
        .width(DialogLayout::width())
}

/// `area` shared out among `count` equal buttons with a gap between them.
fn side_by_side(area: Rect, count: usize) -> Vec<Rect> {
    let count = i32::try_from(count).unwrap_or(1).max(1);
    let width = (area.width - (count - 1) * GAP) / count;
    (0..count)
        .map(|index| Rect::new(area.x + index * (width + GAP), area.y, width, area.height))
        .collect()
}

/// The words on one of a panel's ready-made numbers.
pub fn preset_label(target: Target) -> String {
    let percent = match target {
        Target::Scale(percent) => percent,
        Target::Quality(quality) => i32::from(quality),
        _ => return String::new(),
    };
    format!("{}%", regional::integer(percent))
}

impl DialogLayout {
    pub const DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);

    fn width() -> i32 {
        metric(420)
    }
    const ROW: i32 = 34;
    /// Room for the words before each of the panel's controls: as much as the longest of them
    /// takes, and no more than leaves the controls half of it.
    fn label_width(dialog: &Dialog, text: &Text, content: Rect) -> i32 {
        let fields = (0..dialog.fields.len()).map(|index| dialog.panel.field(index));
        let see_through = dialog
            .export
            .as_ref()
            .is_some_and(|export| export.see_through);
        let background = see_through.then(|| messages::text("Background"));
        fields
            .chain(background)
            .map(|label| text.measure(label, theme::text_size()) + GAP)
            .fold(metric(76), i32::max)
            .min(content.width / 2)
    }

    pub fn field_entry(&self, index: usize) -> Option<Rect> {
        self.fields
            .iter()
            .find(|(at, _, _)| *at == index)
            .map(|(_, _, entry)| *entry)
    }

    fn of(area: Rect, dialog: &Dialog, text: &Text) -> Self {
        let answers = dialog_answers(dialog);
        let frame = dialog::layout(
            area,
            text,
            &dialog_spec(dialog, &answers),
            &dialog::DialogStyle::standard(),
        );
        let content = frame.content;
        let label_width = Self::label_width(dialog, text, content);
        let mut fields = Vec::with_capacity(dialog.fields.len());
        for index in 0..dialog.fields.len() {
            let top = content.y + index as i32 * Self::ROW;
            let label = Rect::new(content.x, top, label_width, Self::ROW - GAP);
            let box_left = label.right() + GAP;
            let entry = Rect::new(
                box_left,
                top,
                (content.right() - box_left).max(40),
                Self::ROW - GAP,
            );
            fields.push((index, label, entry));
        }
        let mut top = fields
            .last()
            .map_or(content.y, |(_, _, entry)| entry.bottom())
            + GAP;
        let mut row = || {
            let placed = Rect::new(content.x, top, content.width, Self::ROW - GAP);
            top += Self::ROW;
            placed
        };
        let beside_labels = |row: Rect| {
            let left = row.x + label_width + GAP;
            Rect::new(left, row.y, (row.right() - left).max(40), row.height)
        };
        let mut placed = Self {
            frame,
            fields,
            keep: Rect::EMPTY,
            presets: Vec::new(),
            matte: Rect::EMPTY,
            mattes: Vec::new(),
            size: Rect::EMPTY,
        };
        let Some(export) = &dialog.export else {
            placed.keep = row();
            let scales = row();
            placed.presets = SCALES
                .iter()
                .zip(0..)
                .map(|(percent, index)| {
                    let left = scales.x + index * (70 + GAP);
                    let area = Rect::new(left, scales.y, 70, scales.height);
                    (Target::Scale(*percent), area)
                })
                .collect();
            return placed;
        };
        let qualities = beside_labels(row());
        placed.presets = QUALITIES
            .iter()
            .zip(side_by_side(qualities, QUALITIES.len()))
            .map(|(quality, area)| (Target::Quality(*quality), area))
            .collect();
        if export.see_through {
            let area = row();
            placed.matte = Rect::new(area.x, area.y, label_width, area.height);
            placed.mattes = Matte::ALL
                .into_iter()
                .zip(side_by_side(beside_labels(area), Matte::ALL.len()))
                .collect();
        }
        placed.size = row();
        placed
    }

    pub fn panel(&self) -> Rect {
        self.frame.panel
    }

    #[cfg(test)]
    pub fn confirm(&self) -> Rect {
        self.frame.buttons.get(1).copied().unwrap_or(Rect::EMPTY)
    }

    /// Modal hit-test: clicks outside the panel return `None` rather than falling through to
    /// controls underneath.
    pub fn target_at(&self, x: f64, y: f64) -> Option<Target> {
        for (index, _, entry) in &self.fields {
            if entry.holds(x, y) {
                return Some(Target::Field(*index));
            }
        }
        for (target, area) in &self.presets {
            if area.holds(x, y) {
                return Some(*target);
            }
        }
        for (matte, area) in &self.mattes {
            if area.holds(x, y) {
                return Some(Target::Matte(*matte));
            }
        }
        if !self.keep.is_empty() && self.keep.holds(x, y) {
            return Some(Target::Keep);
        }
        match self.frame.button_at(x, y) {
            Some(0) => Some(Target::Cancel),
            Some(_) => Some(Target::Confirm),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub placed: Placed,
    pub size: (i32, i32),
}

impl Placement {
    pub const DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);
    pub const HIT_TEST_SOURCE: WidgetSource = widget_source!(HitTest);

    pub fn of(placed: Placed, image: &Image) -> Self {
        Self {
            placed,
            size: (image.width(), image.height()),
        }
    }

    pub const fn area(&self) -> Rect {
        self.placed.area
    }

    pub const fn zoom(&self) -> f64 {
        self.placed.scale().0
    }

    pub fn percent(&self) -> i32 {
        self.placed
            .percent()
            .map_or(100, |percent| percent.round() as i32)
    }

    pub fn origin(&self) -> (f64, f64) {
        self.placed.to_window((0.0, 0.0))
    }

    pub fn image_point(&self, x: f64, y: f64) -> (f64, f64) {
        self.placed.to_content((x, y))
    }

    /// The picture pixel one window point stands on. Outside the picture this
    /// still answers, with a position beyond its edge, because a drag that
    /// left the window still has to say where it went.
    pub fn pixel(&self, x: f64, y: f64) -> (i32, i32) {
        let point = self.image_point(x, y);
        (
            point.0.floor().clamp(
                -f64::from(crate::image::MAX_DIMENSION),
                f64::from(crate::image::MAX_DIMENSION),
            ) as i32,
            point.1.floor().clamp(
                -f64::from(crate::image::MAX_DIMENSION),
                f64::from(crate::image::MAX_DIMENSION),
            ) as i32,
        )
    }

    pub fn window_point(&self, x: f64, y: f64) -> (f64, f64) {
        self.placed.to_window((x, y))
    }

    pub fn window_rect(&self, rect: Rect) -> Rect {
        let top_left = self.window_point(f64::from(rect.x), f64::from(rect.y));
        let bottom_right = self.window_point(f64::from(rect.right()), f64::from(rect.bottom()));
        Rect::between(
            (top_left.0.round() as i32, top_left.1.round() as i32),
            (bottom_right.0.round() as i32, bottom_right.1.round() as i32),
        )
    }

    /// The part of the window that shows the picture pixels of `area`, or anything mixed from
    /// them: what has to be painted again once they change.
    pub fn window_damage(&self, area: Rect) -> Rect {
        if area.is_empty() {
            return Rect::EMPTY;
        }
        let (left, top) = self.window_point(f64::from(area.x), f64::from(area.y));
        let (right, bottom) = self.window_point(f64::from(area.right()), f64::from(area.bottom()));
        let whole = |at: f64| at.clamp(-1.0e8, 1.0e8) as i32;
        Rect::between(
            (whole(left.floor()) - 1, whole(top.floor()) - 1),
            (whole(right.ceil()) + 1, whole(bottom.ceil()) + 1),
        )
        .intersect(self.area())
    }

    pub fn picture(&self) -> Rect {
        self.window_rect(Rect::new(0, 0, self.size.0, self.size.1))
    }

    /// Canvas resize handles sit just outside the picture bounds so edge drawing and resizing never
    /// share a click; edges off-screen at high zoom omit handles (use the resize dialog instead).
    pub fn handles(&self) -> Vec<(Handle, Rect)> {
        let picture = self.picture();
        if picture.is_empty() {
            return Vec::new();
        }
        self.handles_around(picture)
    }

    /// Piece resize handles sit just outside the piece bounds so dragging near an edge to move
    /// never conflicts with resizing.
    pub fn piece_handles(&self, piece: Rect) -> Vec<(Handle, Rect)> {
        self.handles_around(self.window_rect(piece))
    }

    fn handles_around(&self, shown: Rect) -> Vec<(Handle, Rect)> {
        // Omit the midpoint edge handle when `far - near < HANDLE` so it cannot overlap the
        // adjacent corner handles.
        let band = |pull: i32, near: i32, far: i32| match pull {
            -1 => Some(near - HANDLE),
            1 => Some(far),
            _ => (far - near >= HANDLE).then(|| near + (far - near) / 2 - HANDLE / 2),
        };
        Handle::ALL
            .into_iter()
            .filter_map(|handle| {
                let (across, down) = handle.pull();
                let area = Rect::new(
                    band(across, shown.x, shown.right())?,
                    band(down, shown.y, shown.bottom())?,
                    HANDLE,
                    HANDLE,
                );
                (area.intersect(self.area()) == area).then_some((handle, area))
            })
            .collect()
    }
}

pub const WINDOW_DRAW_SOURCE: WidgetSource = widget_source!(Draw);
pub const TOOLS_DRAW_SOURCE: WidgetSource = widget_source!(Draw);
pub const PALETTE_DRAW_SOURCE: WidgetSource = widget_source!(Draw);
pub const PICTURE_DRAW_SOURCE: WidgetSource = widget_source!(Draw);
pub const STATUS_DRAW_SOURCE: WidgetSource = widget_source!(Draw);
pub const DIALOG_DRAW_SOURCE: WidgetSource = widget_source!(Draw);
pub const PICKER_DRAW_SOURCE: WidgetSource = widget_source!(Draw);

/// What fills one band of the window.
type PaintBand = fn(&App, &Layout, &Text, &mut Canvas);

pub fn paint(app: &App, text: &Text, canvas: &mut Canvas) {
    // Words are measured as well as drawn, and a measurement taken before the
    // first glyph of a frame is drawn has to be at this screen's scale too.
    text.set_scale(canvas.scale());
    let layout = app.layout();
    if !layout.bands_fill_the_window() {
        canvas.clear(theme::role_background());
    }
    let bands: [(Rect, PaintBand); 5] = [
        (layout.canvas, paint_picture),
        (layout.toolbar, paint_toolbar),
        (layout.column, paint_column),
        (layout.palette, paint_palette),
        (layout.status, paint_status),
    ];
    for (band, paint_band) in bands {
        // A frame that only paints part of the window leaves out every band beside that part.
        // Each is held to its own box, so one left out would have drawn nothing in another.
        let seen = canvas.reach().intersect(canvas.device(band));
        if !seen.is_empty() {
            canvas.clipped(band, |canvas| paint_band(app, &layout, text, canvas));
        }
    }
    if let Some(dialog) = &app.dialog {
        paint_dialog(app, &layout, dialog, text, canvas);
    }
    paint_picker(app, &layout, text, canvas);
    // Last, because it stands in front of everything the window has.
    paint_tip(app, &layout, text, canvas);
}

/// The boxes that cover `room` without `taken`, which lies inside it.
fn around(room: Rect, taken: Rect) -> [Rect; 4] {
    if taken.is_empty() {
        return [room, Rect::EMPTY, Rect::EMPTY, Rect::EMPTY];
    }
    let (above, rest) = room.split_top(taken.y - room.y);
    let (row, below) = rest.split_top(taken.height);
    let (left, rest) = row.split_left(taken.x - row.x);
    let (_, right) = rest.split_left(taken.width);
    [above, below, left, right]
}

fn paint_picture(app: &App, layout: &Layout, text: &Text, canvas: &mut Canvas) {
    let area = layout.canvas;
    let placement = app.placement();
    // The picture paints every pixel it stands on, so the well is filled round it alone.
    let shown = canvas.draw_image(&app.image, placement.origin(), placement.zoom(), area);
    let well = appearance_theme::with(|t| t.palette.widgets.app_paint_view_well.argb());
    let room = canvas.device(area);
    canvas.inked(Ink::Fill, |canvas| {
        for margin in around(room, shown) {
            canvas.fill_device(margin, well);
        }
    });

    if let Some(floating) = &app.floating {
        let corner = placement.window_point(f64::from(floating.x), f64::from(floating.y));
        canvas.overlay_image(&floating.image, corner, placement.zoom(), area);
        let bounds = placement.window_rect(floating.bounds()).intersect(area);
        if !bounds.is_empty() {
            canvas.dashed_outline(bounds, ANTS_DASH, role_ants_light(), Some(chosen_color()));
        }
    }
    paint_pixel_grid(canvas, &placement, area);

    if let Some(selection) = app.selection {
        let bounds = placement.window_rect(selection).intersect(area);
        if !bounds.is_empty() {
            match app.chosen_shape() {
                Some(shape) => tint_shape(canvas, &placement, shape, area),
                None => canvas.fill_blended(bounds, chosen_color(), 0.16),
            }
            canvas.dashed_outline(bounds, ANTS_DASH, role_ants_light(), Some(role_ants_dark()));
        }
    }

    if let Some(piece) = app.piece() {
        for (_, handle) in placement.piece_handles(piece) {
            canvas.fill(handle, role_ants_light());
            canvas.stroke(handle, 1, role_ants_dark());
        }
    }

    if let Some(draft) = &app.polygon {
        let (corner_mark, first_ring) = appearance_theme::with(|t| {
            (
                t.shape.widgets.app_paint_view_corner,
                t.shape.widgets.app_paint_view_first_corner,
            )
        });
        for (index, corner) in draft.corners.iter().enumerate() {
            let (x, y) =
                placement.window_point(f64::from(corner.0) + 0.5, f64::from(corner.1) + 0.5);
            let (x, y) = (x.round() as i32, y.round() as i32);
            if index == 0 && draft.corners.len() >= 3 {
                let ring = Rect::new(
                    x - first_ring / 2,
                    y - first_ring / 2,
                    first_ring,
                    first_ring,
                );
                if ring.intersect(area) == ring {
                    canvas.stroke(ring, 2, chosen_color());
                    canvas.stroke(ring.inset(-1), 1, role_ants_dark());
                }
            }
            let mark = Rect::new(
                x - corner_mark / 2,
                y - corner_mark / 2,
                corner_mark,
                corner_mark,
            );
            if mark.intersect(area) == mark {
                canvas.fill(mark, role_ants_light());
                canvas.stroke(mark, 1, role_ants_dark());
            }
        }
    }

    // While an edge is being pulled, the canvas it would become is drawn as an
    // outline: building a large picture again on every pointer step would be
    // far slower than the pointer moves.
    if let Some(Drag::Resize { area: wanted, .. }) = &app.drag {
        let target = placement.window_rect(*wanted);
        canvas.stroke(target.intersect(area), 1, chosen_color());
    } else {
        for (_, handle) in placement.handles() {
            canvas.fill_rounded(
                handle,
                seeddesk_app_widgets::theme::role_mark_radius(),
                chosen_color(),
            );
            canvas.stroke(handle, 1, role_ants_dark());
        }
    }

    // Live typed text is already composited into `app.image`; only the frame it is dragged about by,
    // the caret and what is selected are drawn here.
    if let Some(marks) = app.lettering_marks(canvas.now()) {
        canvas.clipped(area, |canvas| {
            let (light, dark) = (role_ants_light(), role_ants_dark());
            canvas.dashed_outline(marks.frame, ANTS_DASH, light, Some(dark));
            for selection in marks.selection {
                canvas.fill_blended(selection, chosen_color(), 0.3);
            }
            if let Some(caret) = marks.caret {
                canvas.fill(caret.offset(-1, 0), role_ants_light());
                canvas.fill(caret, role_ants_dark());
                canvas.fill(caret.offset(1, 0), role_ants_light());
            }
        });
    }

    canvas.clipped(area, |canvas| paint_mark(app, canvas));
    if let Some((label, beside)) = drag_badge(app) {
        paint_badge(text, canvas, area, placement.window_rect(beside), &label);
    }
}

/// From this zoom on the picture's pixels are large enough to be outlined one by one.
pub const GRID_ZOOM: f64 = 8.0;
const GRID_STRENGTH: f64 = 0.35;

/// Faint lines one screen pixel wide between the picture's pixels, in the grey half way between
/// the two colours a selection is outlined in, so that they show on light and on dark alike.
fn paint_pixel_grid(canvas: &mut Canvas, placement: &Placement, area: Rect) {
    if placement.zoom() < GRID_ZOOM {
        return;
    }
    let scale = f64::from(canvas.scale());
    let clip = canvas.device(area);
    let colour = between(role_ants_light(), role_ants_dark());
    // Where the edge `pixel` pixels into the picture falls, which is where the picture itself
    // goes from one pixel to the next.
    let across = |pixel: i32| (placement.window_point(f64::from(pixel), 0.0).0 * scale).round();
    let down = |pixel: i32| (placement.window_point(0.0, f64::from(pixel)).1 * scale).round();
    let shown = |line: f64, low: i32, high: i32| {
        (f64::from(low)..f64::from(high))
            .contains(&line)
            .then_some(line as i32)
    };
    let first = placement.pixel(f64::from(area.x), f64::from(area.y));
    let last = placement.pixel(f64::from(area.right()), f64::from(area.bottom()));
    let (width, height) = placement.size;
    let corner = |pixel: (i32, i32)| {
        (
            (across(pixel.0.clamp(0, width)) as i32).clamp(clip.x, clip.right()),
            (down(pixel.1.clamp(0, height)) as i32).clamp(clip.y, clip.bottom()),
        )
    };
    let picture = Rect::between(corner((0, 0)), corner((width, height)));
    for pixel in first.0.max(1)..=last.0.min(width - 1) {
        if let Some(x) = shown(across(pixel), clip.x, clip.right()) {
            let line = Rect::new(x, picture.y, 1, picture.height);
            canvas.fill_device_blended(line, colour, GRID_STRENGTH);
        }
    }
    for pixel in first.1.max(1)..=last.1.min(height - 1) {
        if let Some(y) = shown(down(pixel), clip.y, clip.bottom()) {
            let line = Rect::new(picture.x, y, picture.width, 1);
            canvas.fill_device_blended(line, colour, GRID_STRENGTH);
        }
    }
}

/// The colour half way between two others.
fn between(one: u32, other: u32) -> u32 {
    let channel = |shift: u32| (((one >> shift) & 0xff) + ((other >> shift) & 0xff)) / 2;
    channel(24) << 24 | channel(16) << 16 | channel(8) << 8 | channel(0)
}

/// Across less than this many logical pixels a ring is a smudge, and a crosshair stands instead.
const LEAST_RING: f64 = 6.0;
const CROSSHAIR: i32 = 5;

/// How far round the pointer the tool in hand reaches, in logical pixels on the screen.
fn mark_radius(app: &App) -> f64 {
    app.tool.reach(app.settings) * app.placement().zoom()
}

/// The box [`paint_mark`] draws in, and nothing where it draws nothing.
pub fn mark_bounds(app: &App) -> Rect {
    let Some((x, y)) = app.mark_at() else {
        return Rect::EMPTY;
    };
    let reach = mark_radius(app).max(f64::from(CROSSHAIR)) + 3.0;
    let whole = |at: f64| at.clamp(-1.0e8, 1.0e8) as i32;
    Rect::between(
        (whole((x - reach).floor()), whole((y - reach).floor())),
        (whole((x + reach).ceil()), whole((y + reach).ceil())),
    )
}

/// Outlines what the brush, the eraser or the spray would mark: a light line inside a dark one,
/// one of which shows against any picture.
fn paint_mark(app: &App, canvas: &mut Canvas) {
    let Some(at) = app.mark_at() else {
        return;
    };
    let radius = mark_radius(app);
    if radius * 2.0 >= LEAST_RING {
        paint_ring(canvas, at, radius);
        return;
    }
    let (x, y) = (at.0.floor() as i32, at.1.floor() as i32);
    let arms = [
        Rect::new(x - CROSSHAIR, y, CROSSHAIR * 2 + 1, 1),
        Rect::new(x, y - CROSSHAIR, 1, CROSSHAIR * 2 + 1),
    ];
    for arm in arms {
        canvas.fill(arm.inset(-1), role_ants_dark());
    }
    for arm in arms {
        canvas.fill(arm, role_ants_light());
    }
}

/// How wide each of a ring's two lines is, in logical pixels: enough that wherever the pointer
/// stands between two pixels, one of them is nearly filled.
const RING_LINE: f64 = 1.5;

/// Walks only the two short stretches of each row the ring crosses: a wide brush on a magnified
/// picture has a ring far larger than the window.
fn paint_ring(canvas: &mut Canvas, centre: (f64, f64), radius: f64) {
    let scale = f64::from(canvas.scale());
    let (cx, cy, radius) = (centre.0 * scale, centre.1 * scale, radius * scale);
    let (dark, light) = (role_ants_dark(), role_ants_light());
    let clip = canvas.reach();
    let wide = RING_LINE * scale;
    let (outer, inner) = (radius + wide + 1.0, (radius - wide - 1.0).max(0.0));
    let top = ((cy - outer).floor().max(f64::from(clip.y))) as i32;
    let bottom = ((cy + outer).ceil().min(f64::from(clip.bottom()))) as i32;
    for y in top..bottom {
        let from_middle = f64::from(y) + 0.5 - cy;
        let half = |reach: f64| {
            reach
                .mul_add(reach, -(from_middle * from_middle))
                .max(0.0)
                .sqrt()
        };
        let (far, near) = (half(outer), half(inner));
        let left = (cx - far, cx - near);
        let right = (cx + near, cx + far);
        let mut next = clip.x;
        for (from, to) in [left, right] {
            let from = (from.floor().max(f64::from(next))) as i32;
            let to = (to.ceil().min(f64::from(clip.right()))) as i32;
            for x in from..to {
                let distance = (f64::from(x) + 0.5 - cx).hypot(from_middle);
                // How much of this pixel a line `wide` across outside `edge` covers.
                let line = |edge: f64| {
                    ((distance - edge + 0.5).min(edge + wide + 0.5 - distance)).clamp(0.0, 1.0)
                };
                canvas.blend(x, y, dark, line(radius));
                canvas.blend(x, y, light, line(radius - wide));
            }
            next = next.max(to);
        }
    }
}

/// What is being pulled out measures, and the box of the picture it is said beside.
fn drag_badge(app: &App) -> Option<(String, Rect)> {
    let sized = |area: Rect| {
        (
            format!(
                "{} × {}",
                regional::integer(area.width),
                regional::integer(area.height)
            ),
            area,
        )
    };
    match app.drag.as_ref()? {
        Drag::Resize { area, .. } => Some(sized(*area)),
        Drag::Select { .. } => app.selection.map(sized),
        Drag::Shape { start, end, .. } if start == end => None,
        Drag::Shape { start, end, .. } if app.tool == Tool::Line => {
            let (across, down) = (f64::from(end.0 - start.0), f64::from(end.1 - start.1));
            // Turned the way a protractor is read: nought to the right, ninety straight up.
            let angle = ((-down).atan2(across).to_degrees().round() as i32).rem_euclid(360);
            let length = across.hypot(down).round() as i32;
            let label = format!(
                "{} px, {}°",
                regional::integer(length),
                regional::integer(angle)
            );
            Some((label, Rect::covering(*start, *end)))
        }
        Drag::Shape { start, end, .. } => Some(sized(Rect::covering(*start, *end))),
        _ => None,
    }
}

fn badge_plate(text: &Text, area: Rect, target: Rect, label: &str) -> Rect {
    let width = text.measure(label, theme::text_size()) + MARGIN * 2;
    let height = metric(22);
    Rect::new(
        target.x.min(area.right() - width).max(area.x),
        (target.bottom() + GAP)
            .min(area.bottom() - height - 2)
            .max(area.y),
        width,
        height,
    )
    .intersect(area)
}

/// More than any theme's glow reaches past a plate, and more than its words come out wider on a
/// denser screen.
const BADGE_ROOM: i32 = 48;

/// The box what is being pulled out is measured in, and nothing while nothing is.
pub fn badge_bounds(app: &App) -> Rect {
    let Some((label, beside)) = drag_badge(app) else {
        return Rect::EMPTY;
    };
    let placement = app.placement();
    let area = placement.area();
    let plate = badge_plate(&app.text, area, placement.window_rect(beside), &label);
    if plate.is_empty() {
        return plate;
    }
    plate.inset(-BADGE_ROOM).intersect(area)
}

/// A small plate under `target`, kept inside `area`, saying what is being pulled out measures.
fn paint_badge(text: &Text, canvas: &mut Canvas, area: Rect, target: Rect, label: &str) {
    let plate = badge_plate(text, area, target, label);
    if plate.is_empty() {
        return;
    }
    let look = looks::widget()
        .rest(looks::colour(theme::role_chrome()))
        .corners(looks::rounded(theme::role_radius()));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::tooltip(canvas, theme, looks::area(plate), &look);
    });
    text.draw_in(
        canvas,
        plate,
        Align::Centre,
        label,
        theme::text_size(),
        theme::role_text(),
    );
}

fn draw_mark(canvas: &mut Canvas, mark: impl icon::Picture, area: Rect, size: i32, colour: u32) {
    let side = size.min(area.width.min(area.height));
    if side > 0 {
        icon::draw(canvas, Rect::centred_in(area, side, side), &mark, colour);
    }
}

const fn busy_badge(area: Rect) -> Rect {
    Rect::new(area.right() - 13, area.bottom() - 13, 10, 10)
}

/// The boxes of every turning sign of work under way, as one box round them all.
pub fn busy_signs(app: &App) -> Rect {
    let layout = app.layout();
    let mut signs = status_line(app, &layout, &app.text).mark;
    if !signs.is_empty() {
        // It stands against the far end, however wide the words before it come out.
        signs = signs.inset(-BADGE_ROOM).intersect(layout.status);
    }
    for area in busy_commands(app, &layout) {
        signs = signs.union(busy_badge(area).inset(-1));
    }
    for (tool, area) in &layout.tools {
        if app.region_busy(*tool) {
            signs = signs.union(busy_badge(*area).inset(-1));
        }
    }
    signs
}

fn paint_busy_badge(canvas: &mut Canvas, area: Rect, phase: f64) {
    let indicator = busy_badge(area);
    canvas.fill_rounded(indicator, 5, theme::role_chrome());
    canvas.spinner(indicator, 2, phase, theme::role_text());
}

fn paint_toolbar(app: &App, layout: &Layout, text: &Text, canvas: &mut Canvas) {
    canvas.fill(layout.toolbar, theme::role_chrome());
    canvas.fill(
        Rect::new(0, layout.toolbar.bottom() - 1, layout.window.width, 1),
        theme::role_divider(),
    );
    // The shell paints the command toolbar over this band, and withholds it
    // while a modal stands: only then is it drawn here, behind that modal.
    if app.shell_toolbar().is_none() {
        let table = app.command_table();
        table
            .toolbar_icons(layout.toolbar.inset(4))
            .paint(canvas, text, &table, app.pointer);
        paint_toolbar_badges(app, layout, canvas);
    }
}

/// The signs that an Open or a Save is under way, over the toolbar's buttons.
pub fn paint_toolbar_badges(app: &App, layout: &Layout, canvas: &mut Canvas) {
    for area in busy_commands(app, layout) {
        paint_busy_badge(canvas, area, app.work_phase);
    }
}

/// The toolbar's buttons whose work is under way.
fn busy_commands<'a>(app: &'a App, layout: &'a Layout) -> impl Iterator<Item = Rect> + 'a {
    // Work on the whole picture — a new size or a quarter turn — is said on
    // the status line, which can name it; a button can only spin.
    layout
        .commands
        .iter()
        .filter(|(command, _)| match command {
            Command::Open => app.opening(),
            Command::Save | Command::SaveAs => app.save_waiting(),
            _ => false,
        })
        .map(|(_, area)| *area)
}

fn paint_column(app: &App, layout: &Layout, text: &Text, canvas: &mut Canvas) {
    canvas.fill(layout.column, theme::role_chrome());
    canvas.fill(
        Rect::new(
            layout.column.right() - 1,
            layout.column.y,
            1,
            layout.column.height,
        ),
        theme::role_divider(),
    );
    canvas.clipped(layout.column_view, |canvas| {
        for (tool, area) in &layout.tools {
            let style = bar_button(*tool == app.tool);
            let state = app.state(&Target::Tool(*tool), true);
            controls::marked_button(canvas, *area, &style, state, |canvas, inside, ink| {
                draw_mark(canvas, tool.icon(), inside, TOOL_ICON, ink);
            });
            if app.region_busy(*tool) {
                paint_busy_badge(canvas, *area, app.work_phase);
            }
        }
        let settings = &app.settings;
        option_group(
            app,
            canvas,
            &layout.sizes,
            settings.size,
            Target::Size,
            |canvas, index, inside, ink| {
                let size = layout.sizes[index].0;
                let room = Rect::new(
                    inside.x + GAP,
                    inside.y,
                    (inside.width - GAP * 2 - GAP / 2).max(0),
                    inside.height,
                );
                let label = text.draw_in(
                    canvas,
                    room,
                    Align::Left,
                    &regional::integer(size),
                    theme::text_size(),
                    ink,
                );
                let bar_left = label.right() + GAP;
                let thickness = size.clamp(1, (inside.height - 8).max(1));
                canvas.fill(
                    Rect::new(
                        bar_left,
                        inside.y + (inside.height - thickness) / 2,
                        (inside.right() - GAP / 2 - bar_left).max(0),
                        thickness,
                    ),
                    ink,
                );
            },
        );
        option_group(
            app,
            canvas,
            &layout.opacities,
            settings.opacity,
            Target::Opacity,
            |canvas, index, inside, ink| {
                let opacity = layout.opacities[index].0;
                // The longest number keeps its room, and every sample is as large as it leaves.
                let longest = text.measure(&regional::integer(OPACITIES[0]), theme::text_size());
                let side = (inside.width - longest - SAMPLE_GAP).clamp(0, OPACITY_SAMPLE);
                let sample = Rect::new(inside.x, inside.y + (inside.height - side) / 2, side, side);
                let half = side / 2;
                let (light, dark) = appearance_theme::with(|t| {
                    (
                        t.palette.widgets.colour_picker_swatch_check_light.argb(),
                        t.palette.widgets.colour_picker_swatch_check_dark.argb(),
                    )
                });
                canvas.fill(sample, light);
                canvas.fill(Rect::new(sample.x, sample.y, half, half), dark);
                canvas.fill(
                    Rect::new(sample.x + half, sample.y + half, half, half),
                    dark,
                );
                canvas.fill_blended(
                    sample,
                    settings.colour | 0xff00_0000, // theme-ratchet: content
                    f64::from(opacity) / 100.0,
                );
                canvas.stroke(sample, 1, role_ants_dark());
                beside_sample(
                    text,
                    canvas,
                    inside,
                    sample,
                    &regional::integer(opacity),
                    ink,
                );
            },
        );
        option_group(
            app,
            canvas,
            &layout.star_points,
            settings.star_points,
            Target::StarPoints,
            |canvas, index, inside, ink| {
                let points = layout.star_points[index].0;
                let sample = Rect::new(
                    inside.x + GAP / 2,
                    inside.y + (inside.height - STAR_SAMPLE) / 2,
                    STAR_SAMPLE,
                    STAR_SAMPLE,
                );
                draw_mark(canvas, Icon::Star(points), sample, STAR_SAMPLE, ink);
                beside_sample(
                    text,
                    canvas,
                    inside,
                    sample,
                    &regional::integer(points),
                    ink,
                );
            },
        );
        worded_group(
            app,
            canvas,
            text,
            &layout.selecting,
            settings.selecting,
            Target::Selecting,
            |selecting| selecting.name().to_owned(),
        );
        worded_group(
            app,
            canvas,
            text,
            &layout.spray_amounts,
            settings.spray_amount,
            Target::SprayAmount,
            |amount| spray_amount_name(amount).to_owned(),
        );
        worded_group(
            app,
            canvas,
            text,
            &layout.tilts,
            settings.tilt,
            Target::Tilt,
            tilt_name,
        );
        option_group(
            app,
            canvas,
            &layout.dashes,
            app.tool.dashes(*settings),
            Target::Dashes,
            |canvas, index, inside, ink| dash_sample(canvas, inside, layout.dashes[index].0, ink),
        );
        option_group(
            app,
            canvas,
            &layout.edges,
            app.tool.edge(app.settings),
            Target::Edge,
            |canvas, index, inside, ink| edge_sample(canvas, inside, layout.edges[index].0, ink),
        );
        worded_group(
            app,
            canvas,
            text,
            &layout.text_sizes,
            settings.text_size,
            Target::TextSize,
            regional::integer,
        );
        option_group(
            app,
            canvas,
            &layout.callout_sizes,
            settings.callout_size,
            Target::CalloutSize,
            |canvas, index, inside, ink| {
                let size = layout.callout_sizes[index].0;
                let side = CALLOUT_SAMPLE.0 + size * CALLOUT_SAMPLE.1 / CALLOUT_SIZES[3];
                let room = Rect::new(
                    inside.x + GAP / 2,
                    inside.y + (inside.height - CALLOUT_ROOM) / 2,
                    CALLOUT_ROOM,
                    CALLOUT_ROOM,
                );
                let sample = Rect::centred_in(room, side, side);
                canvas.fill_rounded(sample, side / 2, ink);
                beside_sample(text, canvas, inside, room, &regional::integer(size), ink);
            },
        );
        worded_group(
            app,
            canvas,
            text,
            &layout.tolerances,
            settings.tolerance,
            Target::Tolerance,
            |tolerance| format!("{}%", regional::integer(tolerance_percent(tolerance))),
        );
        for (target, area) in layout.switches() {
            let (icon, on) = match target {
                Target::Filled if settings.filled => (Icon::Filled, true),
                Target::Filled => (Icon::Outline, false),
                Target::Corners => (Icon::Corners(settings.corners), false),
                Target::Bold => (Icon::Bold, settings.bold),
                Target::Backed => (Icon::Backed, settings.backed),
                _ => {
                    paint_restart(app, text, canvas, area);
                    continue;
                }
            };
            let state = app.state(&target, true);
            controls::marked_button(
                canvas,
                area,
                &bar_button(on),
                state,
                |canvas, inside, ink| draw_mark(canvas, icon, inside, TOGGLE_ICON, ink),
            );
        }
    });
    let look = seeddesk_app_widgets::scrollbar::Look::standard();
    layout.column_bar.paint(
        canvas,
        if app.hover == Some(Target::ColumnScroll) || app.column_scroll.held() {
            look.lit()
        } else {
            look
        },
    );
}

/// The button that says which number comes next, beside the sign for starting over.
fn paint_restart(app: &App, text: &Text, canvas: &mut Canvas, area: Rect) {
    let state = app.state(&Target::RestartCallouts, true);
    let next = format!("#{}", regional::integer(app.next_callout));
    controls::marked_button(
        canvas,
        area,
        &bar_button(false),
        state,
        |canvas, inside, ink| {
            let (sign, words) = inside.split_left(inside.height);
            let refresh = icon::Common::Command(icon::CommandIcon::Refresh);
            draw_mark(canvas, refresh, sign, TOGGLE_ICON, ink);
            text.draw_in(canvas, words, Align::Centre, &next, theme::text_size(), ink);
        },
    );
}

/// The number beside an option's sample, in what room its segment leaves it.
fn beside_sample(
    text: &Text,
    canvas: &mut Canvas,
    inside: Rect,
    sample: Rect,
    label: &str,
    ink: u32,
) {
    let left = sample.right() + SAMPLE_GAP;
    let room = Rect::new(
        left,
        inside.y,
        (inside.right() - left).max(0),
        inside.height,
    );
    text.draw_in(canvas, room, Align::Left, label, theme::text_size(), ink);
}

fn option_group<T: Copy + PartialEq>(
    app: &App,
    canvas: &mut Canvas,
    placed: &[(T, Rect)],
    chosen: T,
    target: impl Fn(T) -> Target,
    content: impl FnMut(&mut Canvas, usize, Rect, u32),
) {
    let answers: Vec<Rect> = placed.iter().map(|(_, area)| *area).collect();
    choice::segmented_with(
        canvas,
        group_box(placed),
        &answers,
        placed.iter().position(|(value, _)| *value == chosen),
        |index| app.state(&target(placed[index].0), true),
        &option_style(),
        content,
    );
}

fn worded_group<T: Copy + PartialEq>(
    app: &App,
    canvas: &mut Canvas,
    text: &Text,
    placed: &[(T, Rect)],
    chosen: T,
    target: impl Fn(T) -> Target,
    word: impl Fn(T) -> String,
) {
    let answers: Vec<Rect> = placed.iter().map(|(_, area)| *area).collect();
    let words: Vec<String> = placed.iter().map(|(value, _)| word(*value)).collect();
    let labels: Vec<&str> = words.iter().map(String::as_str).collect();
    choice::segmented_in(
        canvas,
        text,
        group_box(placed),
        &answers,
        &labels,
        placed.iter().position(|(value, _)| *value == chosen),
        |index| app.state(&target(placed[index].0), true),
        &option_style(),
    );
}

/// Coalesce contiguous pixel runs per row into single rect fills rather than filling pixel by
/// pixel.
fn tint_shape(canvas: &mut Canvas, placement: &Placement, shape: &FloodArea, area: Rect) {
    // Only the pixels of it that this frame paints are looked at: magnified, a shape reaches far
    // past the window. A pixel more on every side makes up for the rounding of what each covers.
    let scale = canvas.scale();
    let reach = canvas.reach().intersect(canvas.device(area));
    if reach.is_empty() {
        return;
    }
    let seen = |x: i32, y: i32| {
        let logical = |at: i32| f64::from(at) / f64::from(scale);
        placement.pixel(logical(x), logical(y))
    };
    let seen = Rect::covering(
        seen(reach.x - scale, reach.y - scale),
        seen(reach.right() + scale, reach.bottom() + scale),
    );
    let bounds = shape.bounds().intersect(seen.inset(-1));
    let tint = chosen_color();
    for y in bounds.y..bounds.bottom() {
        let mut x = bounds.x;
        while x < bounds.right() {
            let share = shape.share(x, y);
            if share == 0 {
                x += 1;
                continue;
            }
            let mut end = x + 1;
            while share == 255 && end < bounds.right() && shape.share(end, y) == 255 {
                end += 1;
            }
            let run = placement
                .window_rect(Rect::new(x, y, end - x, 1))
                .intersect(area);
            if !run.is_empty() {
                canvas.fill_covered(run, tint, (0.16 * f64::from(share)).round() as u8);
            }
            x = end;
        }
    }
}

/// How thick a dash sample is, and how thick where that leaves no room for two dashes.
const DASH_SAMPLE: i32 = 3;
const THIN_DASH_SAMPLE: i32 = 2;

/// Draws a dash sample in the same proportions as canvas strokes (3x dash, 2x gap, 1x dot, 3x
/// arrowhead), fading left to right.
fn dash_sample(canvas: &mut Canvas, area: Rect, dashes: Dashes, ink: u32) {
    let left = area.x + GAP + 2;
    let right = area.right() - GAP - 2;
    let thick = if right - left < 8 * DASH_SAMPLE {
        THIN_DASH_SAMPLE
    } else {
        DASH_SAMPLE
    };
    let top = area.y + (area.height - thick) / 2;
    let (on, off) = match dashes {
        Dashes::Solid => (right - left, 0),
        Dashes::Arrow => {
            let head = 3 * thick;
            let middle = top + thick / 2;
            canvas.fill(
                Rect::new(left, top, (right - left - head / 2).max(0), thick),
                ink,
            );
            for back in 0..head.min(right - left) {
                let reach = back / 2;
                canvas.fill(
                    Rect::new(right - 1 - back, middle - reach, 1, reach * 2 + 1),
                    ink,
                );
            }
            return;
        }
        Dashes::Dashed => (3 * thick, 2 * thick),
        Dashes::Dotted => (thick, thick),
        Dashes::Fading => {
            let width = f64::from((right - left).max(1));
            for x in left..right {
                let strength = 1.0 - f64::from(x - left) / width;
                canvas.fill_blended(Rect::new(x, top, 1, thick), ink, strength);
            }
            return;
        }
    };
    let mut x = left;
    while x < right {
        canvas.fill(Rect::new(x, top, on.min(right - x), thick), ink);
        x += on + off;
    }
}

const EDGE_SAMPLE: f64 = 5.5;

const HIGHLIGHT_SAMPLE: f64 = 0.35;

fn edge_sample(canvas: &mut Canvas, area: Rect, edge: Edge, ink: u32) {
    let left = area.x + GAP + 2;
    let width = area.right() - GAP - 2 - left;
    let middle = f64::from(area.y) + f64::from(area.height) / 2.0;
    if edge == Edge::Highlight {
        // A highlighter's stroke is a band of tint rather than of ink, with a
        // line of ink through it standing for the writing it leaves readable.
        let reach = EDGE_SAMPLE.round() as i32;
        let top = middle.round() as i32 - reach;
        canvas.fill_blended(
            Rect::new(left, top, width, reach * 2),
            ink,
            HIGHLIGHT_SAMPLE,
        );
        canvas.fill(
            Rect::new(left + 2, middle.round() as i32 - 1, (width - 4).max(0), 1),
            ink,
        );
        return;
    }
    let reach = EDGE_SAMPLE.ceil() as i32 + 1;
    let first = middle.floor() as i32 - reach;
    for y in first..=first + 2 * reach {
        let from_middle = (f64::from(y) + 0.5 - middle).abs();
        let covered = crate::image::feathered(EDGE_SAMPLE - from_middle, edge.feather(EDGE_SAMPLE));
        if covered > 0.0 {
            canvas.fill_blended(Rect::new(left, y, width, 1), ink, covered);
        }
    }
}

fn paint_palette(app: &App, layout: &Layout, text: &Text, canvas: &mut Canvas) {
    canvas.fill(layout.palette, theme::role_chrome());
    canvas.fill(
        Rect::new(0, layout.palette.y, layout.window.width, 1),
        theme::role_divider(),
    );
    let style = SwatchStyle::standard();
    let look = |target: Target, chosen: bool| swatch::Look::new(chosen, app.state(&target, true));
    swatch::swatch(
        canvas,
        layout.secondary,
        app.secondary,
        look(Target::Secondary, false).opening_picker(),
        &style,
    );
    swatch::swatch(
        canvas,
        layout.primary,
        app.settings.colour,
        look(Target::Primary, true).opening_picker(),
        &style,
    );
    for (index, area) in &layout.swatches {
        let colour = PALETTE[*index];
        let chosen = colour == app.settings.colour;
        swatch::swatch(
            canvas,
            *area,
            colour,
            look(Target::Swatch(*index), chosen),
            &style,
        );
    }
    for (index, area) in &layout.recent {
        match app.recent.get(*index) {
            Some(colour) => swatch::swatch(
                canvas,
                *area,
                *colour,
                look(Target::Recent(*index), *colour == app.settings.colour),
                &style,
            ),
            None => canvas.stroke(*area, 1, style.disabled_edge),
        }
    }
    if let Some((_, last)) = layout.recent.last().or(layout.swatches.last()) {
        let room = Rect::new(
            last.right() + GROUP_GAP,
            layout.palette.y,
            layout.window.width - last.right() - GROUP_GAP - MARGIN,
            layout.palette.height,
        );
        if room.width > 80 {
            let label = messages::text("Click a colour to draw with it, right-click to set the second, or click either colour on the left to mix any other");
            text.draw_in(
                canvas,
                room,
                Align::Centre,
                label,
                theme::text_size(),
                theme::role_text_muted(),
            );
        }
    }
}

fn status_style() -> status_line::Style {
    status_line::Style::standard()
}

pub const STATUS_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);

pub fn status_line(app: &App, layout: &Layout, text: &Text) -> StatusLine {
    lay_out_status(app, layout, text, pointer_readout(app))
}

/// The status line as a screen reader is told of it: without the pixel under the pointer, which is
/// the pointer's and would have every motion of it read out, so that the words after it are said
/// to stand in all the room they have while the pointer is elsewhere.
pub fn described_status_line(app: &App, layout: &Layout, text: &Text) -> StatusLine {
    lay_out_status(app, layout, text, None)
}

fn lay_out_status(
    app: &App,
    layout: &Layout,
    text: &Text,
    under_pointer: Option<String>,
) -> StatusLine {
    let message = app.status.or_else(|| Words::quiet(app.tool.hint()));
    let mut line = Line::new(message);
    // A failed export stays first in the status line until that file is written or dismissed, even
    // if a later export succeeds.
    let failure = shown_export_failure(app);
    if let Some((failure, others)) = failure {
        let name = file_name(&failure.path);
        line = line.lead(Words::trouble(if others == 0 {
            messages::format("Export failed: {name}", &[("name", &name)])
        } else {
            messages::format(
                "Export failed: {name} and {count} more",
                &[("name", &name), ("count", &regional::integer(others))],
            )
        }));
        let reason = failure.reason.to_string();
        line = line.detail(Words::trouble(reason.lines().next().unwrap_or_default()));
    }
    line = line.lead(Words::plain(format!(
        "{} × {}",
        app.image.width(),
        app.image.height()
    )));
    if let Some(under) = under_pointer {
        line = line.lead(Words::quiet(under));
    }
    let busy = if let Some(path) = app.jpeg_export.writing() {
        Some(messages::format(
            "Exporting {name}…",
            &[("name", &file_name(path))],
        ))
    } else if app.resizing_picture() {
        Some(messages::text("Changing the picture…").to_owned())
    } else {
        None
    };
    if let Some(busy) = busy {
        line = line
            .lead(Words::quiet(busy))
            .work(Some(status_line::Work::Uncounted(app.work_phase)));
    }
    let first = export_buttons(app, layout)
        .first()
        .map(|(_, area)| area.x)
        .or_else(|| layout.zoom.first().map(|(_, area)| area.x));
    let kept = match (first, layout.zoom.last()) {
        (Some(first), Some((_, last))) => last.right() - first,
        _ => 0,
    };
    status_line::lay_out(text, layout.status, line.keep(kept), &status_style())
}

pub const EXPORT_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);

/// The failed export the status line speaks of — the newest of those neither
/// written since nor dismissed — and how many others are still waiting.
pub fn shown_export_failure(app: &App) -> Option<(&crate::exports::Failure, usize)> {
    let newest = app
        .jpeg_export
        .failures()
        .max_by_key(|failure| failure.id)?;
    Some((newest, app.jpeg_export.failures().count() - 1))
}

/// Places Retry and Dismiss for the active failed export before the zoom buttons without moving
/// them (empty if none).
pub fn export_buttons(app: &App, layout: &Layout) -> Vec<(Target, Rect)> {
    let (Some((failure, _)), Some((_, zoom))) = (shown_export_failure(app), layout.zoom.first())
    else {
        return Vec::new();
    };
    let mut buttons = Vec::with_capacity(2);
    let mut right = zoom.x - GROUP_GAP;
    for target in [
        Target::DismissExport(failure.id),
        Target::RetryExport(failure.id),
    ] {
        let area = Rect::new(right - zoom_width(), zoom.y, zoom_width(), zoom.height);
        if area.x <= MARGIN {
            break;
        }
        buttons.push((target, area));
        right = area.x - GAP;
    }
    buttons.reverse();
    buttons
}

pub fn file_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn paint_status(app: &App, layout: &Layout, text: &Text, canvas: &mut Canvas) {
    status_line(app, layout, text).paint(canvas, text);
    let style = bar_button(false);
    for (command, area) in &layout.zoom {
        let state = app.state(&Target::Command(*command), app.enabled(*command));
        if let Some(icon) = command.icon() {
            controls::marked_button(canvas, *area, &style, state, |canvas, inside, ink| {
                draw_mark(canvas, icon, inside, ZOOM_ICON, ink);
            });
        } else {
            let reading = format!("{}%", regional::integer(app.placement().percent()));
            controls::button(canvas, text, *area, &reading, &style, state);
        }
    }
    for (target, area) in export_buttons(app, layout) {
        let state = app.state(&target, app.export_button_enabled(target));
        let mark = match target {
            Target::RetryExport(_) => icon::Common::Command(icon::CommandIcon::Refresh),
            _ => icon::Common::Close,
        };
        controls::marked_button(canvas, area, &style, state, |canvas, inside, ink| {
            draw_mark(canvas, mark, inside, ZOOM_ICON, ink);
        });
    }
}

pub fn tooltip(text: &Text, tip: &Tip, window: Rect) -> help::Tooltip {
    help::lay_out(
        text,
        &help::Tip::headed(tip.name.as_str(), tip.detail),
        tip.anchor,
        window,
        help::Style::standard(),
    )
}

pub fn number_adjustment_tip(app: &App, layout: &Layout, text: &Text) -> Option<help::Tooltip> {
    let dialog = app.dialog.as_ref()?;
    let note = dialog.fields.get(dialog.focus)?.adjustment_note()?;
    let anchor = layout.dialog(dialog, text).field_entry(dialog.focus)?;
    Some(help::lay_out(
        text,
        &help::Tip::words(note),
        anchor,
        layout.window,
        help::Style::standard(),
    ))
}

fn paint_tip(app: &App, layout: &Layout, text: &Text, canvas: &mut Canvas) {
    if let Some(tip) = number_adjustment_tip(app, layout, text) {
        tip.paint(canvas, text);
        return;
    }
    if let Some(tip) = app.tip() {
        tooltip(text, &tip, layout.window).paint(canvas, text);
    }
}

/// The picture pixel under the pointer, and its colour.
pub fn read_out(app: &App) -> Option<((i32, i32), u32)> {
    let (x, y) = app.pointer?;
    if !app.layout().canvas.holds(x, y) {
        return None;
    }
    let pixel = app.placement().pixel(x, y);
    app.image
        .bounds()
        .holds_pixel(pixel.0, pixel.1)
        .then(|| (pixel, app.image.pixel(pixel.0, pixel.1)))
}

pub fn pointer_readout(app: &App) -> Option<String> {
    let ((x, y), colour) = read_out(app)?;
    Some(format!("x {x}, y {y}  {}", colour_name(colour)))
}

fn paint_picker(app: &App, layout: &Layout, text: &Text, canvas: &mut Canvas) {
    let Some((picking, places)) = app
        .picking()
        .and_then(|picking| Some((picking, layout.picker(picking.choosing)?)))
    else {
        return;
    };
    colour_picker::panel::paint(
        canvas,
        text,
        &places,
        picking.picker,
        &picking.digits,
        &colour_picker::panel::PanelStyle::large(),
    );
    let own = match picking.choosing {
        crate::app::Choosing::First => layout.primary,
        crate::app::Choosing::Second => layout.secondary,
    };
    canvas.stroke(own.inset(-2), 2, chosen_color());
}

fn paint_dialog(app: &App, layout: &Layout, dialog: &Dialog, text: &Text, canvas: &mut Canvas) {
    let places = layout.dialog(dialog, text);
    let answers = dialog_answers(dialog);
    let focused = dialog.focused();
    dialog::paint(
        canvas,
        text,
        &places.frame,
        &dialog_spec(dialog, &answers),
        &dialog::DialogStyle::standard(),
        |index| {
            app.state(
                if index == 0 {
                    &Target::Cancel
                } else {
                    &Target::Confirm
                },
                true,
            )
        },
    );
    for (index, label_area, entry) in &places.fields {
        let name = dialog.panel.field(*index);
        text.draw(
            canvas,
            label_area.x,
            text.centred_baseline(*label_area, theme::text_size()),
            name,
            theme::text_size(),
            theme::role_text_muted(),
        );
        if let Some(number) = dialog.fields.get(*index) {
            let places = size_layout(*entry, number, text);
            let hovered = app.pointer.and_then(|(x, y)| places.hit(x, y));
            let held = app.buttons.armed() == Some(&Target::Field(*index));
            number_field::paint(
                canvas,
                text,
                &places,
                number,
                number_field::Look {
                    enabled: true,
                    focused: dialog.focus == *index,
                    hovered,
                    pressed: hovered.filter(|_| held),
                },
                &size_style(),
            );
        }
    }
    if !places.keep.is_empty() {
        controls::styled_check_box(
            canvas,
            text,
            places.keep,
            messages::text("Keep the proportions"),
            dialog.keep,
            app.state(&Target::Keep, true),
            &CheckBoxStyle::standard().focused(focused == Some(Target::Keep)),
        );
    }
    for (target, area) in &places.presets {
        // A quality in use is lit; a percentage is of the size the picture has, and only fills in.
        let style = match target {
            Target::Quality(quality) => ButtonStyle::choice(dialog.quality() == Some(*quality)),
            _ => ButtonStyle::standard(Look::Plain),
        };
        controls::button(
            canvas,
            text,
            *area,
            &preset_label(*target),
            &style.focused(focused == Some(*target)),
            app.state(target, true),
        );
    }
    let Some(export) = &dialog.export else {
        return;
    };
    let mut words = |area: Rect, words: &str, ink: u32| {
        text.draw(
            canvas,
            area.x,
            text.centred_baseline(area, theme::text_size()),
            &text.ellipsize(words, theme::text_size(), area.width),
            theme::text_size(),
            ink,
        );
    };
    if !places.matte.is_empty() {
        words(
            places.matte,
            messages::text("Background"),
            theme::role_text_muted(),
        );
    }
    let known = matches!(export.estimate, Estimate::Known(_));
    words(
        places.size,
        &export.size_words(),
        if known {
            theme::role_text()
        } else {
            theme::role_text_muted()
        },
    );
    for (matte, area) in &places.mattes {
        let target = Target::Matte(*matte);
        let style = ButtonStyle::choice(export.matte == *matte).focused(focused == Some(target));
        controls::marked_button(
            canvas,
            *area,
            &style,
            app.state(&target, true),
            |canvas, inside, ink| {
                paint_matte(
                    canvas,
                    text,
                    inside,
                    export.colour(*matte),
                    matte.label(),
                    ink,
                )
            },
        );
    }
}

/// A background's name behind a patch of it.
fn paint_matte(canvas: &mut Canvas, text: &Text, area: Rect, colour: u32, name: &str, ink: u32) {
    let size = theme::text_size();
    let room = (area.width - MATTE_SAMPLE - GAP).max(0);
    let name = text.ellipsize(name, size, room);
    let wide = MATTE_SAMPLE + GAP + text.measure(&name, size);
    let left = area.x + (area.width - wide).max(0) / 2;
    let patch = Rect::new(
        left,
        area.y + (area.height - MATTE_SAMPLE) / 2,
        MATTE_SAMPLE,
        MATTE_SAMPLE,
    );
    swatch::swatch(
        canvas,
        patch,
        colour,
        swatch::Look::IDLE,
        &SwatchStyle::standard(),
    );
    text.draw(
        canvas,
        patch.right() + GAP,
        text.centred_baseline(area, size),
        &name,
        size,
        ink,
    );
}

fn role_ants_light() -> u32 {
    appearance_theme::with(|t| t.palette.widgets.app_paint_view_ants_light.argb())
}
fn role_ants_dark() -> u32 {
    appearance_theme::with(|t| t.palette.widgets.app_paint_view_ants_dark.argb())
}
#[cfg(test)]
mod tests {
    include!("style_gallery.rs");
    use super::*;
    use crate::app::Command;
    use crate::image::WHITE;
    use crate::test_support::{named, plain_floating, started_app as app, AppearanceGuard};
    use seeddesk_app_widgets::keys::Key;

    fn painted(app: &App, scale: i32) -> (Vec<u8>, (i32, i32)) {
        let text = Text::new().expect("a font");
        let size = (app.width, app.height);
        let mut bytes = vec![0u8; (size.0 * size.1 * scale * scale * 4) as usize];
        let mut canvas = Canvas::new(&mut bytes, size.0 * scale, size.1 * scale, scale);
        paint(app, &text, &mut canvas);
        seeddesk_app_media::frame_png::keep(&bytes, size.0 * scale, size.1 * scale, scale);
        (bytes, size)
    }

    fn pixel(bytes: &[u8], size: (i32, i32), scale: i32, x: i32, y: i32) -> u32 {
        let stride = size.0 * scale;
        let offset = (((y * scale) * stride + x * scale) * 4) as usize;
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("four bytes"))
    }

    #[test]
    fn the_window_is_made_of_bands_that_meet_without_overlapping() {
        let layout = Layout::of(1100, 760, Tool::Brush);
        assert_eq!(layout.toolbar.y, 0);
        assert_eq!(layout.column.y, layout.toolbar.bottom());
        assert_eq!(layout.canvas.y, layout.toolbar.bottom());
        assert_eq!(layout.canvas.x, layout.column.right());
        assert_eq!(layout.canvas.bottom(), layout.palette.y);
        assert_eq!(layout.palette.bottom(), layout.status.y);
        assert_eq!(layout.status.bottom(), 760);
        assert_eq!(layout.status.height, theme::status_height());
        assert!(layout.canvas.width > 900 && layout.canvas.height > 500);
    }

    #[test]
    fn every_control_has_a_box_of_its_own_that_no_other_control_stands_in() {
        for (width, height) in [
            (1100, 760),
            (560, 420),
            (900, 600),
            (1920, 1080),
            (3000, 2000),
        ] {
            for tool in Tool::ALL {
                let layout = Layout::of(width, height, tool).for_interaction();
                let mut boxes: Vec<Rect> = Vec::new();
                boxes.extend(layout.commands.iter().map(|(_, area)| *area));
                boxes.extend(layout.zoom.iter().map(|(_, area)| *area));
                boxes.extend(layout.tools.iter().map(|(_, area)| *area));
                boxes.extend(layout.sizes.iter().map(|(_, area)| *area));
                boxes.extend(layout.selecting.iter().map(|(_, area)| *area));
                boxes.extend(layout.tolerances.iter().map(|(_, area)| *area));
                boxes.extend(layout.opacities.iter().map(|(_, area)| *area));
                boxes.extend(layout.star_points.iter().map(|(_, area)| *area));
                boxes.extend(layout.spray_amounts.iter().map(|(_, area)| *area));
                boxes.extend(layout.tilts.iter().map(|(_, area)| *area));
                boxes.extend(layout.dashes.iter().map(|(_, area)| *area));
                boxes.extend(layout.text_sizes.iter().map(|(_, area)| *area));
                boxes.extend(layout.callout_sizes.iter().map(|(_, area)| *area));
                boxes.extend(layout.edges.iter().map(|(_, area)| *area));
                boxes.extend(layout.swatches.iter().map(|(_, area)| *area));
                boxes.extend(layout.recent.iter().map(|(_, area)| *area));
                boxes.push(layout.primary);
                boxes.push(layout.secondary);
                boxes.extend(layout.switches().map(|(_, area)| area));
                boxes.retain(|area| !area.is_empty());
                for (index, one) in boxes.iter().enumerate() {
                    assert!(!one.is_empty(), "a control of {width}x{height} has no box");
                    assert_eq!(
                        one.intersect(layout.window),
                        *one,
                        "a control of {width}x{height} stands outside the window"
                    );
                    for other in &boxes[index + 1..] {
                        assert!(
                            one.intersect(*other).is_empty(),
                            "at {width}x{height}, {one:?} and {other:?} stand on each other"
                        );
                    }
                }
                assert!(layout.canvas.width > 0 && layout.canvas.height > 0);
            }
        }
        // All bar commands and every tool's settings must fit at default height (760) down to the
        // target screen height (736).
        for height in [760, 736] {
            for tool in Tool::ALL {
                let layout = Layout::of(1100, height, tool);
                assert_eq!(layout.commands.len(), Command::BAR.len());
                assert_eq!(layout.zoom.len(), Command::ZOOM.len());
                assert_eq!(layout.tools.len(), Tool::ALL.len());
                assert!(!layout.column_extent.scrolls(), "{tool:?} at {height}");
                let when = |read: bool, count: usize| if read { count } else { 0 };
                assert_eq!(
                    layout.sizes.len(),
                    when(tool.reads_size(), SIZES.len()),
                    "{tool:?}"
                );
                assert_eq!(
                    layout.opacities.len(),
                    when(tool.reads_opacity(), OPACITIES.len()),
                    "{tool:?}"
                );
                assert_eq!(layout.swatches.len(), PALETTE.len());
                assert_eq!(layout.recent.len(), RECENT_COLOURS);
                assert_eq!(layout.filled.is_empty(), !tool.reads_filled(), "{tool:?}");
                let selecting = if tool == Tool::Select {
                    Selecting::ALL.len()
                } else {
                    0
                };
                assert_eq!(layout.selecting.len(), selecting, "{tool:?}");
                let tolerances = if tool.reads_tolerance() {
                    TOLERANCES.len()
                } else {
                    0
                };
                assert_eq!(layout.tolerances.len(), tolerances, "{tool:?}");
                let points = if tool == Tool::Star {
                    STAR_POINTS.len()
                } else {
                    0
                };
                assert_eq!(layout.star_points.len(), points, "{tool:?}");
                let amounts = if tool.scatters() {
                    SPRAY_AMOUNTS.len()
                } else {
                    0
                };
                assert_eq!(layout.spray_amounts.len(), amounts, "{tool:?}");
                let tilts = if tool.reads_tilt() { TILTS.len() } else { 0 };
                assert_eq!(layout.tilts.len(), tilts, "{tool:?}");
                assert_eq!(layout.dashes.len(), tool.dash_styles().len(), "{tool:?}");
                assert_eq!(
                    layout.switches().count(),
                    switches_of(tool).len(),
                    "{tool:?}"
                );
                let callouts = when(tool == Tool::Callout, CALLOUT_SIZES.len());
                assert_eq!(layout.callout_sizes.len(), callouts, "{tool:?}");
                let text_sizes = if tool.reads_text_size() {
                    TEXT_SIZES.len()
                } else {
                    0
                };
                assert_eq!(layout.text_sizes.len(), text_sizes, "{tool:?}");
                assert_eq!(layout.edges.len(), tool.edges().len(), "{tool:?}");
            }
        }
    }

    #[test]
    fn the_room_kept_for_a_scrollbar_is_measured_as_the_settings_are_stacked() {
        for width in [1_100, 70] {
            for tool in Tool::ALL {
                let layout = Layout::of(width, 2_000, tool);
                let top = max_bottom(&layout.tools).unwrap() + SETTINGS_GAP;
                let switches: Vec<_> = layout.switches().collect();
                let mut bottom = max_bottom(&switches).unwrap_or_default();
                for found in [
                    max_bottom(&layout.sizes),
                    max_bottom(&layout.opacities),
                    max_bottom(&layout.selecting),
                    max_bottom(&layout.tolerances),
                    max_bottom(&layout.star_points),
                    max_bottom(&layout.spray_amounts),
                    max_bottom(&layout.tilts),
                    max_bottom(&layout.dashes),
                    max_bottom(&layout.text_sizes),
                    max_bottom(&layout.callout_sizes),
                    max_bottom(&layout.edges),
                ] {
                    bottom = bottom.max(found.unwrap_or_default());
                }
                let stacked = (bottom - top).max(0);
                let columns = abreast(layout.column_view);
                assert_eq!(settings_height(tool, columns), stacked, "{tool:?} {width}");
            }
        }
    }

    #[test]
    fn a_narrow_window_drops_what_does_not_fit_rather_than_drawing_half_of_it() {
        // Icon buttons (~1/3 the width of word labels) keep all bar commands fitting in windows far
        // narrower than the one Paint opens.
        assert_eq!(
            Layout::of(600, 420, Tool::Brush).commands.len(),
            Command::BAR.len()
        );
        // A little narrower, only file commands at the end go into the shell's More menu.
        let kept: Vec<Command> = Layout::of(560, 420, Tool::Brush)
            .commands
            .iter()
            .map(|(command, _)| *command)
            .collect();
        assert_eq!(kept, Command::BAR[..12]);
        assert!(kept.contains(&Command::Pixelate));
        const NARROW: i32 = 320;
        let layout = Layout::of(NARROW, 420, Tool::Brush);
        assert!(layout.commands.len() < Command::BAR.len());
        // When narrow, prioritize paste and edit commands over trailing file commands.
        let kept: Vec<Command> = layout
            .commands
            .iter()
            .map(|(command, _)| *command)
            .collect();
        for wanted in [Command::Paste, Command::Copy, Command::Undo, Command::Crop] {
            assert!(kept.contains(&wanted), "{wanted:?} was dropped first");
        }
        for (_, area) in &layout.commands {
            assert!(area.right() <= NARROW - MARGIN);
        }
        for (_, area) in &layout.swatches {
            assert!(area.right() <= NARROW - MARGIN);
        }
        let short = Layout::of(1_100, 520, Tool::Fill);
        assert_eq!(short.tolerances.len(), TOLERANCES.len());
        assert!(short.column_extent.scrolls());
        assert_eq!(
            Layout::of(1_100, 520, Tool::Spray).spray_amounts.len(),
            SPRAY_AMOUNTS.len()
        );
        assert_eq!(
            Layout::of(1_100, 520, Tool::Line).dashes.len(),
            Dashes::ALL.len()
        );
        assert_eq!(
            Layout::of(1_100, 520, Tool::Text).text_sizes.len(),
            TEXT_SIZES.len()
        );
        assert_eq!(
            Layout::of(1_100, 520, Tool::Brush).edges.len(),
            Edge::ALL.len()
        );
        assert_eq!(short.opacities.len(), OPACITIES.len());
        assert_eq!(short.tools.len(), Tool::ALL.len());
        assert!(layout.canvas.width > 0 && layout.canvas.height > 0);
        let tiny = Layout::of(1, 1, Tool::Star);
        assert!(tiny.canvas.width >= 0 && tiny.canvas.height >= 0);
    }

    #[test]
    fn a_picture_smaller_than_the_window_is_shown_at_its_own_size_in_the_middle() {
        let app = app();
        let area = app.layout().canvas;
        let placement = app.placement();
        assert_eq!(placement.zoom(), 1.0);
        let picture = placement.picture();
        assert_eq!(picture.width, app.image.width());
        assert!(((picture.x - area.x) - (area.right() - picture.right())).abs() <= 1);
    }

    #[test]
    fn a_point_of_the_window_and_a_pixel_of_the_picture_answer_each_other() {
        let mut app = app();
        app.run(Command::ZoomActual);
        for zoom in [0.5, 1.0, 4.0] {
            app.show_at(zoom);
            let placement = app.placement();
            assert_eq!(placement.zoom(), zoom);
            for pixel in [(0, 0), (17, 43), (799, 599)] {
                let point =
                    placement.window_point(f64::from(pixel.0) + 0.5, f64::from(pixel.1) + 0.5);
                assert_eq!(
                    placement.pixel(point.0, point.1),
                    pixel,
                    "at {zoom} the middle of {pixel:?} is not that pixel"
                );
            }
        }
    }

    #[test]
    fn the_handles_stand_outside_the_picture_and_only_where_they_are_visible() {
        let mut app = app();
        app.run(Command::ZoomActual);
        let placement = app.placement();
        let picture = placement.picture();
        let handles = placement.handles();
        assert_eq!(
            handles
                .iter()
                .map(|(handle, _)| *handle)
                .collect::<Vec<_>>(),
            Handle::ALL.to_vec(),
            "every edge and every corner has one, so a row or a column can be \
             added or taken away anywhere"
        );
        for (index, (_, area)) in handles.iter().enumerate() {
            assert!(
                area.intersect(picture).is_empty(),
                "a handle stands on the picture itself"
            );
            assert_eq!(area.intersect(placement.area()), *area);
            for (_, other) in &handles[index + 1..] {
                assert!(
                    area.intersect(*other).is_empty(),
                    "two handles claim {area:?} and {other:?}, so one of them cannot be pressed"
                );
            }
        }

        // When edges are shorter than a handle (8x8), keep only the 4 corner handles and drop edge
        // handles that would overlap them.
        app.image = Image::new(8, 8, WHITE).expect("a tiny picture");
        app.run(Command::ZoomActual);
        let handles = app.placement().handles();
        assert_eq!(
            handles
                .iter()
                .map(|(handle, _)| *handle)
                .collect::<Vec<_>>(),
            vec![
                Handle::TopLeft,
                Handle::TopRight,
                Handle::BottomLeft,
                Handle::BottomRight,
            ]
        );
        for (index, (_, area)) in handles.iter().enumerate() {
            for (_, other) in &handles[index + 1..] {
                assert!(area.intersect(*other).is_empty(), "{area:?} over {other:?}");
            }
        }

        // A picture larger than the window is fitted with room to spare for
        // every one of them, so fitting never puts an edge out of reach.
        app.image = Image::new(4000, 3000, WHITE).expect("a large picture");
        app.run(Command::ZoomFit);
        assert!(app.view.follows() && app.placement().zoom() < 1.0);
        assert_eq!(app.placement().handles().len(), Handle::ALL.len());

        // Zoomed in far enough that the picture's own edges have left the
        // window, there is nowhere to put them; the panel resizes it instead.
        app.show_at(4.0);
        assert!(app.placement().handles().is_empty());
    }

    #[test]
    fn the_window_draws_its_bands_where_the_layout_put_them() {
        let app = app();
        let scale = 1;
        let (bytes, size) = painted(&app, scale);
        let layout = app.layout();
        assert_eq!(
            pixel(&bytes, size, scale, 4, 4),
            theme::role_chrome(),
            "the toolbar"
        );
        assert_eq!(
            pixel(&bytes, size, scale, 4, layout.column.y + 4),
            theme::role_chrome(),
            "the column beside the picture"
        );
        assert_eq!(
            pixel(
                &bytes,
                size,
                scale,
                layout.canvas.x + 2,
                layout.canvas.y + 2
            ),
            WELL,
            "the room the picture is shown in"
        );
        let middle = app.placement().window_point(400.0, 300.0);
        assert_eq!(
            pixel(&bytes, size, scale, middle.0 as i32, middle.1 as i32),
            WHITE
        );
    }

    #[test]
    fn the_chosen_tool_and_colour_are_marked_on_the_window_itself() {
        let mut app = app();
        app.choose_tool(Tool::Ellipse);
        app.settings.colour = PALETTE[16];
        let scale = 1;
        let (bytes, size) = painted(&app, scale);
        let layout = app.layout();
        let (_, chosen) = layout
            .tools
            .iter()
            .find(|(tool, _)| *tool == Tool::Ellipse)
            .expect("the ellipse has a button");
        assert_eq!(
            pixel(
                &bytes,
                size,
                scale,
                chosen.x + chosen.width / 2,
                chosen.y + 2
            ),
            theme::button_primary(),
            "the chosen tool is not marked"
        );
        let (_, other) = layout
            .tools
            .iter()
            .find(|(tool, _)| *tool == Tool::Brush)
            .expect("the brush has a button");
        assert_ne!(
            pixel(&bytes, size, scale, other.x + other.width / 2, other.y + 2),
            theme::button_primary()
        );
        assert_eq!(
            pixel(
                &bytes,
                size,
                scale,
                layout.primary.x + 4,
                layout.primary.y + 4
            ),
            PALETTE[16]
        );
    }

    #[test]
    fn the_option_in_use_is_lit_inside_its_group() {
        let mut app = app();
        app.choose_tool(Tool::Line);
        app.settings.size = SIZES[2];
        app.settings.dashes = Dashes::Dotted;
        let scale = 1;
        let (bytes, size) = painted(&app, scale);
        let layout = app.layout();
        let style = option_style();
        let idle = seeddesk_ui::ButtonState::Idle;
        let face = |area: Rect| pixel(&bytes, size, scale, area.x + 3, area.centre_y());
        let inked = |area: Rect, colour: u32| {
            (area.y..area.bottom())
                .any(|y| (area.x..area.right()).any(|x| pixel(&bytes, size, scale, x, y) == colour))
        };
        let (_, chosen) = layout.sizes[2];
        let (_, beside) = layout.sizes[3];
        assert_eq!(face(chosen), style.chosen.face(idle), "the size in use");
        assert_eq!(face(beside), style.plain.face(idle));
        assert_eq!(
            pixel(&bytes, size, scale, beside.x, beside.centre_y()),
            style.divider,
            "the two answers of a line meet in one box"
        );
        assert!(inked(chosen, style.chosen_label), "its number and bar");
        assert_eq!(
            chosen.bottom(),
            layout.sizes[4].1.y,
            "and the lines meet too"
        );
        let dotted = layout
            .dashes
            .iter()
            .find(|(dashes, _)| *dashes == Dashes::Dotted)
            .map(|(_, area)| *area)
            .expect("the line tool offers dotted lines");
        assert_eq!(face(dotted), style.chosen.face(idle));
        let solid = layout
            .dashes
            .iter()
            .find(|(dashes, _)| *dashes == Dashes::Solid)
            .map(|(_, area)| *area)
            .expect("and whole ones");
        assert_eq!(face(solid), style.plain.face(idle));
        assert!(inked(solid, style.label), "its line in the plain ink");
    }

    #[test]
    fn a_selection_is_drawn_over_the_picture_it_selects() {
        let mut app = app();
        app.selection = Some(Rect::new(100, 100, 200, 100));
        let scale = 1;
        let (bytes, size) = painted(&app, scale);
        let placement = app.placement();
        let inside = placement.window_point(200.0, 150.0);
        let tinted = pixel(&bytes, size, scale, inside.0 as i32, inside.1 as i32);
        assert_ne!(tinted, WHITE, "the selection is not shown at all");
        let outside = placement.window_point(400.0, 400.0);
        assert_eq!(
            pixel(&bytes, size, scale, outside.0 as i32, outside.1 as i32),
            WHITE,
            "and it is shown outside itself"
        );
    }

    #[test]
    fn a_pasted_picture_is_shown_over_the_one_below_it() {
        // Guards against drawing the transparency checkerboard between a transparent pasted image
        // and the underlying canvas.
        let mut app = app();
        app.image
            .fill(
                Rect::new(0, 0, 800, 600),
                PALETTE[16],
                crate::image::Paint::Replace,
            )
            .unwrap();
        let mut pasted = Image::new(40, 40, crate::image::TRANSPARENT).expect("a picture");
        pasted
            .fill(
                Rect::new(0, 0, 40, 10),
                0xff00_00ff,
                crate::image::Paint::Replace,
            )
            .unwrap();
        app.floating = Some(plain_floating(pasted, 100, 100));
        let scale = 1;
        let (bytes, size) = painted(&app, scale);
        let placement = app.placement();
        let solid = placement.window_point(120.0, 105.0);
        assert_eq!(
            pixel(&bytes, size, scale, solid.0 as i32, solid.1 as i32),
            0xff00_00ff,
            "the pasted picture itself is not shown"
        );
        let clear = placement.window_point(120.0, 130.0);
        assert_eq!(
            pixel(&bytes, size, scale, clear.0 as i32, clear.1 as i32),
            PALETTE[16],
            "and through its clear part, the picture below it"
        );
    }

    #[test]
    fn a_panel_covers_the_picture_and_says_what_it_is_for() {
        let _explorer = seeddesk_app_services::file_question::stand_in::answering(|_| None);
        let mut app = app();
        app.run(Command::Resize);
        let dialog = app.dialog.as_ref().expect("a panel");
        let places = app.layout().dialog(dialog, &app.text);
        assert!(!places.fields.is_empty() && !places.presets.is_empty());
        assert_eq!(places.fields.len(), 2);
        assert!(!places.keep.is_empty());
        for (index, _, entry) in &places.fields {
            assert_eq!(
                places.target_at(f64::from(entry.x) + 2.0, f64::from(entry.y) + 2.0),
                Some(Target::Field(*index))
            );
            assert_eq!(entry.intersect(places.panel()), *entry);
        }
        assert_eq!(
            places.target_at(
                f64::from(places.confirm().x) + 2.0,
                f64::from(places.confirm().y) + 2.0
            ),
            Some(Target::Confirm)
        );
        assert_eq!(places.target_at(0.0, 0.0), None, "beside it is nothing");

        let scale = 1;
        let (bytes, size) = painted(&app, scale);
        assert_eq!(
            pixel(
                &bytes,
                size,
                scale,
                places.panel().x + 20,
                places.panel().y + 4
            ),
            theme::role_dialog(),
            "the panel is not drawn"
        );
        app.key(&named(Key::Escape));
        app.run(Command::Save);
        assert!(app.dialog.is_none());
        assert!(app.choosing(), "File Explorer asks instead");
    }

    #[test]
    fn resize_controls_fit_the_minimum_window_at_every_supported_text_size() {
        use seeddesk_ui::appearance;
        let appearance = AppearanceGuard::new();
        for size in appearance::TextSize::CHECKED {
            appearance.adopt_with(|s| s.preferences.text_size = size);
            let mut app = app();
            app.resized(560, 420, 1);
            app.run(Command::Resize);
            let places = app.layout().dialog(app.dialog.as_ref().unwrap(), &app.text);
            let mut targets: Vec<_> = places
                .fields
                .iter()
                .map(|(index, _, rect)| (*rect, Target::Field(*index)))
                .collect();
            targets.push((places.keep, Target::Keep));
            targets.extend(places.presets.iter().map(|(preset, rect)| (*rect, *preset)));
            for (rect, _) in &targets {
                assert_eq!(rect.intersect(places.frame.content), *rect);
            }
            targets.extend(
                places
                    .frame
                    .buttons
                    .iter()
                    .enumerate()
                    .map(|(index, rect)| {
                        (
                            *rect,
                            if index == 0 {
                                Target::Cancel
                            } else {
                                Target::Confirm
                            },
                        )
                    }),
            );
            for (index, (rect, target)) in targets.iter().enumerate() {
                assert_eq!(rect.intersect(places.panel()), *rect);
                assert_eq!(rect.intersect(app.layout().window), *rect);
                for (other, _) in &targets[index + 1..] {
                    assert!(
                        rect.intersect(*other).is_empty(),
                        "{target:?} overlaps another target at {size:?}"
                    );
                }
                for (x, y) in [
                    (rect.x, rect.y),
                    (rect.right() - 1, rect.bottom() - 1),
                    (rect.centre_x(), rect.centre_y()),
                ] {
                    assert_eq!(places.target_at(f64::from(x), f64::from(y)), Some(*target));
                }
            }
            assert_eq!(places.target_at(0.0, 0.0), None);
        }
    }

    #[test]
    fn the_status_line_says_the_size_and_what_is_under_the_pointer() {
        let mut app = app();
        assert_eq!(pointer_readout(&app), None, "with no pointer, nothing");
        let point = app.placement().window_point(10.5, 20.5);
        app.pointer_moved(point.0, point.1);
        let readout = pointer_readout(&app).expect("the pointer is on the picture");
        assert!(readout.contains("x 10, y 20"), "{readout}");
        assert!(readout.contains("#ffffff"), "{readout}");
        app.pointer_moved(
            f64::from(app.layout().canvas.x) + 1.0,
            f64::from(app.layout().canvas.y) + 1.0,
        );
        assert_eq!(pointer_readout(&app), None);
    }

    #[test]
    fn the_status_line_leads_with_the_size_and_keeps_its_far_end_for_the_zoom() {
        let mut app = app();
        let text = Text::new().expect("a font");
        let point = app.placement().window_point(10.5, 20.5);
        app.pointer_moved(point.0, point.1);
        let layout = app.layout();
        let line = status_line(&app, &layout, &text);
        let size = format!("{} × {}", app.image.width(), app.image.height());
        assert_eq!(line.line().lead[0], Words::plain(size));
        assert_eq!(
            line.line().lead[1],
            Words::quiet(pointer_readout(&app).expect("a pixel under the pointer"))
        );
        assert_eq!(line.line().message, Words::quiet(app.tool.hint()));
        let first = layout.zoom.first().expect("a zoom button").1;
        let last = layout.zoom.last().expect("a zoom button").1;
        assert_eq!(line.kept.x, first.x);
        assert_eq!(line.kept.right(), last.right());
        assert!(layout
            .zoom
            .iter()
            .all(|(_, area)| line.kept.intersect(*area) == *area));
        assert!(line.message.right() <= line.kept.x);

        app.report("Saved");
        let said = status_line(&app, &app.layout(), &text);
        assert_eq!(said.line().message, Words::plain("Saved"));
        app.report_trouble("That picture could not be opened.");
        let refused = status_line(&app, &app.layout(), &text);
        assert!(refused.line().message.is_trouble());
        app.report("");
        let resting = status_line(&app, &app.layout(), &text);
        assert_eq!(resting.line().message, Words::quiet(app.tool.hint()));
    }

    #[test]
    fn a_status_message_with_no_room_worth_writing_in_is_left_out() {
        let text = Text::new().expect("a font");
        let style = status_style();
        let mut app = app();
        app.report("Showing at 100%");
        assert!(!status_line(&app, &app.layout(), &text).message.is_empty());
        // However narrow the window, the message is written in room worth
        // writing in, short of the zoom buttons, or not at all.
        let mut left_out = false;
        for width in (200..=600).step_by(4) {
            app.resized(width, 400, 1);
            let line = status_line(&app, &app.layout(), &text);
            if line.message.is_empty() {
                left_out = true;
            } else {
                assert!(line.message.width >= style.least, "at {width}");
                assert!(
                    line.message.right() + style.gap <= line.kept.x,
                    "at {width}"
                );
            }
        }
        assert!(left_out, "a narrow enough window leaves it out");
    }

    fn marked_buttons(layout: &Layout) -> Vec<(Rect, i32)> {
        let mut buttons: Vec<(Rect, i32)> = layout
            .zoom
            .iter()
            .filter(|(command, _)| command.icon().is_some())
            .map(|(_, area)| (*area, ZOOM_ICON))
            .collect();
        buttons.extend(layout.tools.iter().map(|(_, area)| (*area, TOOL_ICON)));
        buttons.push((layout.filled, TOGGLE_ICON));
        buttons
    }

    #[test]
    fn a_button_wears_a_mark_of_its_own_that_its_edges_never_cut() {
        let mut app = app();
        app.choose_tool(Tool::Rectangle);
        let scale = 1;
        let (bytes, size) = painted(&app, scale);
        let layout = app.layout();
        for (button, icon) in marked_buttons(&layout) {
            let face = pixel(
                &bytes,
                size,
                scale,
                button.x + 4,
                button.y + button.height / 2,
            );
            // Inset by 4px to exclude the button's own rounded corners when checking drawn mark
            // pixels.
            let inside = button.inset(4);
            let mut marked: Vec<(i32, i32)> = Vec::new();
            for y in inside.y..inside.bottom() {
                for x in inside.x..inside.right() {
                    if pixel(&bytes, size, scale, x, y) != face {
                        marked.push((x, y));
                    }
                }
            }
            assert!(!marked.is_empty(), "{button:?} draws nothing at all");
            let room = Rect::new(
                button.x + (button.width - icon) / 2,
                button.y + (button.height - icon) / 2,
                icon,
                icon,
            );
            for (x, y) in marked {
                assert!(
                    room.holds_pixel(x, y),
                    "{button:?} drew at {x},{y}, outside the {icon}-pixel mark it holds"
                );
            }
        }
    }

    #[test]
    fn a_mark_is_drawn_in_the_middle_of_its_button_and_only_inside_it() {
        const BACKGROUND: u32 = 0xff00_0000; // theme-ratchet: content
        const INK: u32 = 0xffff_ffff;
        for scale in [1, 2] {
            let mut bytes = vec![0_u8; (60 * 40 * scale * scale * 4) as usize];
            let mut canvas = Canvas::new(&mut bytes, 60 * scale, 40 * scale, scale);
            canvas.clear(BACKGROUND);
            let button = Rect::new(10, 6, 40, 28);
            draw_mark(&mut canvas, Icon::Cut, button, 20, INK);
            let marked = |area: Rect| {
                ((area.y * scale)..(area.bottom() * scale))
                    .flat_map(|y| ((area.x * scale)..(area.right() * scale)).map(move |x| (x, y)))
                    .filter(|(x, y)| canvas.pixel(*x, *y) != BACKGROUND)
                    .count()
            };
            let inside = marked(button);
            assert!(inside > 20, "nothing was drawn at scale {scale}");
            assert_eq!(
                marked(Rect::new(0, 0, 60, 40)),
                inside,
                "the mark left its button at scale {scale}"
            );
            assert_eq!(
                marked(Rect::centred_in(button, 20, 20)),
                inside,
                "the mark is not in the middle of its button at scale {scale}"
            );
        }
    }

    #[test]
    fn a_button_too_small_for_the_mark_asked_for_gets_one_that_fits() {
        const BACKGROUND: u32 = 0xff00_0000; // theme-ratchet: content
        let mut bytes = vec![0_u8; 40 * 40 * 4];
        let mut canvas = Canvas::new(&mut bytes, 40, 40, 1);
        canvas.clear(BACKGROUND);
        draw_mark(
            &mut canvas,
            Icon::Crop,
            Rect::new(0, 0, 12, 10),
            24,
            0xffff_ffff,
        );
        // White over black puts pixel coverage into every channel (& 0xff), verifying the 10px icon
        // centers with 1px padding in the 12px box.
        let fitted = icon::coverage(&Icon::Crop, 10);
        for y in 0..40 {
            for x in 0..40 {
                let drawn = canvas.pixel(x, y) & 0xff;
                let expected = if (1..11).contains(&x) && y < 10 {
                    u32::from(fitted[(y * 10 + x - 1) as usize])
                } else {
                    0
                };
                assert_eq!(drawn, expected, "at {x},{y}");
            }
        }
        canvas.clear(BACKGROUND);
        draw_mark(&mut canvas, Icon::Crop, Rect::default(), 24, 0xffff_ffff);
        draw_mark(
            &mut canvas,
            Icon::Crop,
            Rect::new(4, 4, 20, 20),
            0,
            0xffff_ffff,
        );
        assert!((0..40).all(|y| (0..40).all(|x| canvas.pixel(x, y) == BACKGROUND)));
    }

    #[test]
    fn a_button_says_what_it_is_once_the_pointer_has_rested_on_it() {
        let mut app = app();
        let (_, brush) = *app
            .layout()
            .tools
            .iter()
            .find(|(tool, _)| *tool == Tool::Brush)
            .expect("the brush has a button");
        app.pointer_moved(f64::from(brush.x) + 2.0, f64::from(brush.y) + 2.0);
        app.tick(0);
        assert_eq!(app.tip(), None, "a pointer passing over says nothing");
        app.tick(1_000);
        let tip = app.tip().expect("a pointer that stopped is answered");
        assert_eq!(tip.anchor, brush);
        assert!(tip.name.contains("Brush"), "{}", tip.name);
        assert_eq!(tip.detail, Tool::Brush.hint());

        let scale = 1;
        let (bytes, size) = painted(&app, scale);
        let text = Text::new().expect("a font");
        let area = tooltip(&text, &tip, app.layout().window).area;
        assert_eq!(area.intersect(app.layout().window), area);
        assert!(area.intersect(brush).is_empty(), "it covers its own button");
        assert_eq!(
            pixel(&bytes, size, scale, area.x + area.width / 2, area.y + 1),
            theme::role_dialog(),
            "the panel is not drawn"
        );
        let inked = (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let drawn = pixel(&bytes, size, scale, *x, *y);
                drawn != theme::role_dialog() && drawn != theme::role_dialog_edge()
            })
            .count();
        assert!(inked > 100, "the panel says nothing: {inked} pixels of ink");
    }

    #[test]
    fn the_panel_stays_in_the_window_whichever_button_it_is_about() {
        let text = Text::new().expect("a font");
        for (width, height) in [(1100, 760), (560, 420), (320, 200), (160, 120), (60, 40)] {
            let mut app = App::start().expect("a window");
            app.resized(width, height, 1);
            let layout = app.layout();
            let window = layout.window;
            let mut anchors: Vec<Rect> = layout.commands.iter().map(|(_, a)| *a).collect();
            anchors.extend(layout.zoom.iter().map(|(_, a)| *a));
            anchors.extend(layout.tools.iter().map(|(_, a)| *a));
            anchors.extend(layout.sizes.iter().map(|(_, a)| *a));
            for anchor in anchors {
                let tip = Tip {
                    name: "Fit in the window".to_owned(),
                    detail: "Fit the whole picture in the window (Ctrl+9)",
                    anchor,
                };
                let area = tooltip(&text, &tip, window).area;
                assert!(!area.is_empty());
                assert_eq!(
                    area.intersect(window),
                    area,
                    "at {width}x{height} the panel for {anchor:?} left the window"
                );
            }
        }
    }

    #[test]
    fn the_window_is_drawn_the_same_way_on_a_denser_screen() {
        // Layout uses logical pixels, so solid areas match per logical pixel across DPI scales
        // while shape interiors gain detail.
        let mut app = app();
        app.selection = Some(Rect::new(50, 50, 100, 100));
        app.settings.colour = PALETTE[16];
        let layout = app.layout();
        let places = layout.dialog(
            &app.dialog.clone().unwrap_or_else(|| {
                app.run(Command::Resize);
                app.dialog.clone().expect("a panel")
            }),
            &app.text,
        );
        let sampled = [
            (4, 4),
            (layout.column.x + 2, layout.column.y + 2),
            (layout.canvas.x + 2, layout.canvas.y + 2),
            (layout.palette.x + 2, layout.palette.y + 4),
            (layout.status.x + 2, layout.status.y + 4),
            (places.panel().x + 20, places.panel().y + 4),
            (places.confirm().x + 4, places.confirm().y + 4),
        ];
        let (one, one_size) = painted(&app, 1);
        let (two, two_size) = painted(&app, 2);
        for (x, y) in sampled {
            assert_eq!(
                pixel(&one, one_size, 1, x, y),
                pixel(&two, two_size, 2, x, y),
                "the window is drawn differently at {x},{y} on a denser screen"
            );
        }
        assert_ne!(
            pixel(&one, one_size, 1, 4, 4),
            theme::role_chrome(),
            "the modal wash covers the toolbar as well as the canvas"
        );
    }
}
