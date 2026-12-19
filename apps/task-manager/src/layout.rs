//! Where everything in the window is.
//!
//! This is the only module that decides a position, and it decides them all
//! from the window's size and the app's own state. The painter draws what it is
//! given, the hit test asks the same functions, and **Point at...** reports the
//! boxes they answered — so a control cannot be drawn in one place and clicked
//! in another.
//!
//! Nothing here rounds a share of the window into a fraction of a pixel. The
//! table's rows, the meter's segments, and the graphs' columns are whole pixels
//! because that is the grid the text is drawn on and the pointer is read at.

use crate::app::{
    AddPart, App, Arrangement, Column, HistorySelection, MenuItem, ProcessMetric, StallColumn,
    StorageColumn,
};
use crate::geom::Rect;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_ui::combobox::{self, Bounds, ListStyle};
use seeddesk_app_widgets::chart::axis::Span;
use seeddesk_app_widgets::chart::readout::{self, Readout, ReadoutBox, Side};
use seeddesk_app_widgets::chart::{Axis, Chart, Ticks};
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::menu::{self, Anchor, MenuStyle, Row};
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::table::{self, Headings, Rows, Table, TableStyle};
use seeddesk_app_widgets::tabs::{self, Placement, TabStrip, TabStyle};

pub const COLUMNS: usize = 9;
pub const STORAGE_COLUMNS: usize = 6;
pub const STALL_COLUMNS: usize = 7;

pub fn process_columns() -> [table::Column<'static>; COLUMNS] {
    Column::ALL.map(Column::spec)
}

pub fn storage_columns() -> [table::Column<'static>; STORAGE_COLUMNS] {
    StorageColumn::ALL.map(StorageColumn::spec)
}

pub fn stall_columns() -> [table::Column<'static>; STALL_COLUMNS] {
    StallColumn::ALL.map(StallColumn::spec)
}

fn chooser_field_width(
    text: &crate::text::Text,
    label: &str,
    min: i32,
    max: i32,
    room: i32,
) -> i32 {
    (text.measure(label, theme::text_size())
        + theme::CELL_PADDING * 2
        + CHOOSER_ARROW_WIDTH
        + theme::bevel_depth() * 2)
        .clamp(min, max)
        .min(room)
}

fn chooser_list_layout(
    chooser: &combobox::Combobox,
    field: Rect,
    bounds: Rect,
    count: usize,
    max_rows: usize,
    width: i32,
) -> combobox::List {
    let style = ListStyle {
        row_height: theme::row_height(),
        inset: theme::bevel_depth(),
        max_rows,
        width,
        gap: DISK_LIST_GAP,
    };
    chooser.list(Bounds::from(field), count, &style, Bounds::from(bounds))
}

fn bottom_right_button(buttons: Rect) -> Rect {
    Rect::new(
        buttons.right() - theme::button_width(),
        buttons.y + (buttons.height - theme::button_height()) / 2,
        theme::button_width(),
        theme::button_height(),
    )
}

pub fn process_style() -> TableStyle {
    TableStyle {
        row_height: theme::row_height(),
        header_height: theme::header_height(),
        ..TableStyle::bevelled()
    }
}

pub fn report_style() -> TableStyle {
    TableStyle {
        frame: None,
        empty_ink: theme::role_text_muted(),
        ..process_style().text(theme::small_text_size())
    }
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub window: Rect,
    pub tabs: TabStrip,
    pub body: Rect,
    pub status: Rect,
    pub machine_chooser: Rect,
    pub marker: Rect,
}

impl Frame {
    #[cfg(test)]
    #[must_use]
    pub fn pages(&self) -> [(crate::app::Tab, Rect); 3] {
        crate::app::Tab::ALL.map(|tab| {
            let area = self
                .tabs
                .slot(tab.index())
                .map_or(Rect::EMPTY, |slot| slot.visible);
            (tab, area)
        })
    }
}

pub const FRAME_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn frame(app: &App) -> Frame {
    let window = Rect::new(0, 0, app.width, app.height);
    let (tabs, rest) = window.split_top(theme::tab_height());
    let (body, status) = rest.split_bottom(theme::status_height());
    let row = tabs;
    let tabs = tabs::lay_out(
        &app.text,
        row,
        &app.tab_strip(),
        &TabStyle::bevelled(),
        Placement::default(),
    );
    // The machine picker takes the strip's far end, clear of the last tab;
    // the marker stands before it only where there is room for both.
    let after_tabs = (0..crate::app::Tab::ALL.len())
        .filter_map(|index| tabs.slot(index))
        .map(|slot| slot.visible.right())
        .max()
        .unwrap_or(row.x);
    let gap = theme::role_gap();
    let room = (row.right() - gap - (after_tabs + gap)).max(0);
    let chooser_width = chooser_field_width(
        &app.text,
        &app.machine_chooser_text(),
        MACHINE_CHOOSER_MINIMUM_WIDTH,
        MACHINE_CHOOSER_MAXIMUM_WIDTH,
        room,
    );
    let height = theme::field_height().min(row.height - 4).max(0);
    let machine_chooser = Rect::new(
        row.right() - gap - chooser_width,
        row.y + (row.height - height) / 2,
        chooser_width,
        height,
    );
    let marker = app
        .remote_marker()
        .map(|marker| {
            app.text.measure(marker.label(), theme::text_size()) + theme::CELL_PADDING * 2
        })
        .filter(|width| *width <= room - chooser_width - gap)
        .map_or(Rect::EMPTY, |width| {
            Rect::new(
                machine_chooser.x - gap - width,
                machine_chooser.y,
                width,
                height,
            )
        });
    Frame {
        window,
        tabs,
        body,
        status,
        machine_chooser,
        marker,
    }
}

/// The machine picker: wide enough for "This computer" and an ordinary
/// alias, and never so wide that it crowds the tabs.
const MACHINE_CHOOSER_MINIMUM_WIDTH: i32 = 140;
const MACHINE_CHOOSER_MAXIMUM_WIDTH: i32 = 260;
const MACHINE_LIST_ROWS: usize = 12;

pub const MACHINE_LIST_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn machine_list(app: &App) -> combobox::List {
    let frame = frame(app);
    let options = app.machine_options();
    let widest = options
        .iter()
        .map(|option| {
            app.text
                .measure(&App::machine_option_label(option), theme::text_size())
        })
        .max()
        .unwrap_or(0);
    let width = (widest + theme::CELL_PADDING * 3 + theme::bevel_depth() * 2)
        .max(frame.machine_chooser.width);
    chooser_list_layout(
        &app.machine_chooser,
        frame.machine_chooser,
        frame.window,
        options.len(),
        MACHINE_LIST_ROWS,
        width,
    )
}

pub fn machine_list_rows(app: &App) -> usize {
    machine_list(app).rows
}

#[derive(Clone, Debug)]
pub struct AddMachineDialog {
    pub placed: seeddesk_app_widgets::dialog::Placed,
    pub field: Rect,
    pub field_text: Rect,
    pub suggestions: Vec<Rect>,
}

impl AddMachineDialog {
    #[must_use]
    pub fn part_at(&self, x: f64, y: f64) -> Option<AddPart> {
        if let Some(index) = self.placed.button_at(x, y) {
            return Some(if index == 0 {
                AddPart::Add
            } else {
                AddPart::Cancel
            });
        }
        if let Some(index) = self.suggestions.iter().position(|area| area.holds(x, y)) {
            return Some(AddPart::Suggestion(index));
        }
        self.field.holds(x, y).then_some(AddPart::Field)
    }
}

pub const ADD_MACHINE_DEFINITION: WidgetSource = widget_source!(Definition);

/// The shared specification for **Add machine...**, used by layout, painting
/// and inspection.
pub fn add_machine_spec<'a>(
    adding: &'a crate::app::AddMachine,
    buttons: &'a [seeddesk_app_widgets::dialog::Button<'static>; 2],
    content_height: i32,
) -> seeddesk_app_widgets::dialog::Spec<'a> {
    use seeddesk_app_widgets::dialog;
    dialog::Spec::new(
        crate::locale::text("Add machine"),
        add_machine_message(),
        buttons,
    )
    .complaint(adding.complaint.as_deref())
    .content(dialog::Content::exactly(content_height))
    .focused(Some(0))
}

pub fn add_machine(app: &App) -> Option<AddMachineDialog> {
    use seeddesk_app_widgets::dialog;
    let adding = app.adding.as_ref()?;
    let buttons = add_machine_buttons();
    let rows = adding.suggestions.len();
    let suggestion_height = theme::row_height();
    let content = theme::field_height()
        + 8
        + if rows == 0 {
            0
        } else {
            theme::row_height() + suggestion_height * i32::try_from(rows).unwrap_or(0)
        };
    let spec = add_machine_spec(adding, &buttons, content);
    let style = dialog::DialogStyle::bevelled();
    let placed = dialog::layout(
        Rect::new(0, 0, app.width, app.height),
        &app.text,
        &spec,
        &style,
    );
    let area = placed.content;
    let field = Rect::new(
        area.x,
        area.y,
        area.width,
        theme::field_height().min(area.height),
    );
    let inset = theme::bevel_depth() + theme::CELL_PADDING;
    let field_text = Rect::new(
        field.x + inset,
        field.y,
        (field.width - inset * 2).max(0),
        field.height,
    );
    let first = field.bottom() + 8 + theme::row_height();
    let suggestions = (0..rows)
        .map(|index| {
            Rect::new(
                area.x,
                first + suggestion_height * i32::try_from(index).unwrap_or(0),
                area.width,
                suggestion_height,
            )
        })
        .filter(|row| row.bottom() <= area.bottom())
        .collect();
    Some(AddMachineDialog {
        placed,
        field,
        field_text,
        suggestions,
    })
}

pub fn add_machine_buttons() -> [seeddesk_app_widgets::dialog::Button<'static>; 2] {
    use seeddesk_app_widgets::controls::Look;
    use seeddesk_app_widgets::dialog::Button;
    [
        Button::new(crate::locale::text("Add"), Look::Primary),
        Button::new(crate::locale::text("Cancel"), Look::Plain),
    ]
}

pub fn add_machine_message() -> &'static str {
    crate::locale::text("Type the SSH name of the machine to watch, as you would after ssh in a terminal. Task Manager reads it while this window shows it and installs nothing there; a history service you installed there is kept up to date while it runs.")
}

#[derive(Clone, Debug)]
pub struct Processes {
    pub toolbar: Rect,
    pub summary: Rect,
    /// Segmented control rects for list/tree/applications; `arrangements` is ordered to match
    /// [`Arrangement::ALL`].
    pub arrangement: Rect,
    pub arrangements: Vec<Rect>,
    pub filter: Rect,
    pub filter_text: Rect,
    pub table: Table,
    pub detail: Rect,
    pub find_window: Rect,
    pub end_task: Rect,
}

pub const PROCESSES_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn arrangement_style() -> choice::SegmentedStyle {
    choice::SegmentedStyle::standard()
}

/// How much further in each level of a branch stands, which is also the
/// room its arrow takes.
pub const OUTLINE_INDENT: i32 = 16;

pub fn name_parts(app: &App, cell: Rect, index: usize) -> (Rect, Rect) {
    let depth = app.shapes.get(index).map_or(0, |shape| shape.depth);
    let inner = cell.inset_xy(process_style().padding, 0);
    seeddesk_app_widgets::outline::indent(inner, depth, OUTLINE_INDENT)
}

/// Rect of row `index`'s disclosure arrow when visible; single source of truth for painting and
/// hit-testing.
pub fn disclosure(app: &App, table: &Table, index: usize) -> Option<Rect> {
    let column = app
        .column_order
        .iter()
        .position(|each| *each == Column::Name)?;
    if !table.drawn().contains(&index) {
        return None;
    }
    let cell = table.cell(column, table.row(index));
    let (arrow, _) = name_parts(app, cell, index);
    let shown = arrow.intersect(table.strip(column)).intersect(table.body);
    (!shown.is_empty()).then_some(shown)
}

pub fn processes(app: &App) -> Processes {
    let body = frame(app).body;
    let content = body.inset_xy(theme::role_padding(), 0);
    let (toolbar, rest) = content.split_top(theme::toolbar_height());
    let (rest, buttons) = rest.split_bottom(theme::button_row_height());
    let (table, detail) = rest.split_bottom(theme::detail_height());

    let field_width = theme::field_width().min((toolbar.width - 60).max(60));
    let filter = Rect::new(
        toolbar.right() - field_width,
        toolbar.y + (toolbar.height - theme::field_height()) / 2,
        field_width,
        theme::field_height(),
    );
    let labels = Arrangement::ALL.map(Arrangement::label);
    let arrangement_width = choice::segmented_width(&app.text, &labels, &arrangement_style())
        .min((filter.x - theme::role_gap() - toolbar.x).max(0));
    let arrangement = Rect::new(
        filter.x - theme::role_gap() - arrangement_width,
        filter.y,
        arrangement_width,
        filter.height,
    );
    let summary = Rect::new(
        toolbar.x,
        toolbar.y,
        (arrangement.x - theme::role_gap() - toolbar.x).max(0),
        toolbar.height,
    );

    let style = process_style();
    let table = table::lay_out(
        &app.text,
        table,
        &app.process_columns(),
        Rows::new(app.view.len()),
        app.scroll,
        &style,
        Headings::Columns,
    )
    .resizable(&style);

    let end_task = bottom_right_button(buttons);
    let find_window = Rect::new(
        end_task.x - theme::role_gap() - theme::button_width(),
        end_task.y,
        theme::button_width(),
        theme::button_height(),
    );

    Processes {
        toolbar,
        summary,
        arrangement,
        arrangements: choice::segments(arrangement, Arrangement::ALL.len()),
        filter,
        filter_text: filter
            .inset(theme::bevel_depth())
            .inset_xy(theme::CELL_PADDING, 0),
        table,
        find_window,
        end_task,
        detail,
    }
}

#[derive(Clone, Debug)]
pub struct Meter {
    pub title: Rect,
    pub bar: Rect,
    /// The one big percentage beside it. The processor panel keeps only the
    /// top line of it, and stands a meter for each processor underneath.
    pub readout: Rect,
    pub graph_title: Rect,
    pub graph: Rect,
    pub plot: Rect,
}

impl Meter {
    #[must_use]
    pub const fn band(&self) -> Rect {
        Rect::new(
            self.title.x,
            self.title.y,
            self.graph.right() - self.title.x,
            self.graph.bottom() - self.title.y,
        )
    }
}

#[derive(Clone, Debug)]
pub struct Figures {
    pub frame: Rect,
    pub title: Rect,
    pub body: Rect,
}

impl Figures {
    pub fn line(&self, index: usize) -> Rect {
        let height = theme::row_height().min(self.body.height.max(1));
        let y = self.body.y + i32::try_from(index).unwrap_or(0) * height;
        Rect::new(self.body.x, y, self.body.width, height)
    }
}

#[derive(Clone, Debug)]
pub struct Performance {
    pub cpu: Meter,
    pub memory: Meter,
    pub disk: Meter,
    pub disk_chooser: Rect,
    /// Time everything waited on disks. Its title runs the whole width of the
    /// card, and its graph has no caption line of its own.
    pub waiting: Meter,
    pub gpu: Meter,
    pub vram: Meter,
    pub network: Meter,
    pub cores_title: Rect,
    pub cores: Rect,
    pub core_cells: Vec<Rect>,
    pub figures: [Figures; 3],
    pub storage: StorageTable,
    /// Visible clip rect; all fields above are in scrolled page coordinates and only what
    /// intersects this viewport is drawn or hit-tested.
    pub viewport: Rect,
    /// The page's own scrollbar, in a gutter beside the viewport that is kept
    /// whether or not the page is longer than the window.
    pub bar: Scrollbar,
    pub extent: Extent,
}

impl Performance {
    #[must_use]
    pub const fn shows(&self, area: Rect) -> bool {
        !self.viewport.intersect(area).is_empty()
    }

    #[must_use]
    pub fn sees(&self, x: f64, y: f64) -> bool {
        self.viewport.holds(x, y)
    }

    #[must_use]
    pub const fn meter(&self, metric: ProcessMetric) -> &Meter {
        match metric {
            ProcessMetric::Cpu => &self.cpu,
            ProcessMetric::Memory => &self.memory,
            ProcessMetric::Gpu => &self.gpu,
            ProcessMetric::Vram => &self.vram,
            ProcessMetric::Network => &self.network,
            ProcessMetric::Disk => &self.disk,
            ProcessMetric::DiskWait => &self.waiting,
        }
    }

    #[must_use]
    pub const fn all_meters(&self) -> [&Meter; 7] {
        [
            &self.cpu,
            &self.memory,
            &self.disk,
            &self.waiting,
            &self.gpu,
            &self.vram,
            &self.network,
        ]
    }
}

#[derive(Clone, Debug)]
pub struct StorageTable {
    pub frame: Rect,
    pub title: Rect,
    pub note: Rect,
    pub freshness: Rect,
    pub table: Table,
}

/// How tall one figure box is: its heading and four lines under it.
fn figures_height() -> i32 {
    20 + theme::row_height() * 4 + theme::bevel_depth() * 2 + theme::role_gap()
}
/// Heading, explanatory line, column headings, a scrollable drive body and
/// two permanently reserved status rows, with the figure boxes’ breathing room.
fn storage_height() -> i32 {
    142 + theme::row_height() * 2
}
/// Preferred CPU+memory reserve above details; combined with lower minima and detail boxes, forces
/// page scrolling rather than clipping readings.
const UPPER_PREFERRED_HEIGHT: i32 = 236;
/// The resource cards need a graph tall enough to show a curve but must not
/// crowd CPU and memory out of a normal-height window.
const RESOURCE_MINIMUM_HEIGHT: i32 = 90;
const RESOURCE_MAXIMUM_HEIGHT: i32 = 126;
/// A short window's cards: a curve and a reading, and no more.
const RESOURCE_SHORT_HEIGHT: i32 = 70;
/// Below this content height the processor and memory panels stand side by
/// side rather than one above the other, so each keeps the height of a
/// readable graph in a window that has width to spare and height to none.
const SIDE_BY_SIDE_BELOW: i32 = 400;
/// The narrowest one share of the resource cards may be before the five of
/// them stop sharing one row. The disk card takes two shares, so a single row
/// needs about a sixteen-hundred-pixel window.
const CARD_SHARE_MINIMUM: i32 = 260;
/// The disk combobox's field: never narrower than "Most busy (Disk 2)" needs,
/// and never so wide that its caption has nowhere to go.
const CHOOSER_MINIMUM_WIDTH: i32 = 132;
const CHOOSER_MAXIMUM_WIDTH: i32 = 320;
/// Room in the field beside its text for the arrow that says it opens.
pub(crate) const CHOOSER_ARROW_WIDTH: i32 = 18;
/// The open disk list: rows before it scrolls, the right-hand room each row
/// keeps for that disk's busy figure, and the space between it and its field.
const DISK_LIST_ROWS: usize = 10;
pub(crate) const DISK_LIST_FIGURE_WIDTH: i32 = 48;
const DISK_LIST_GAP: i32 = 2;
fn readout_height(app: &App) -> i32 {
    app.text.line_height(theme::readout_text_size())
}

const MINIMUM_PLOT_HEIGHT: i32 = 30;

fn core_title_height(app: &App) -> i32 {
    app.text.line_height(theme::small_text_size())
}

/// One full title, the actual readout text, and a legible plot including its
/// frame. Network's two smaller readouts share the same column.
fn meter_minimum_height(app: &App) -> i32 {
    let sample = Rect::new(0, 0, theme::row_height() * 2, theme::row_height() * 2);
    let graph = MINIMUM_PLOT_HEIGHT + sample.height - graph_plot(sample).height;
    theme::role_gap()
        + theme::row_height()
        + graph
            .max(readout_height(app))
            .max(core_title_height(app) * 2)
}

/// The processor meters can stand in their reading's column or in a band.
/// Both alternatives preserve the panels' title, reading and graph minima.
fn upper_minimum_heights(app: &App, width: i32, side_by_side: bool) -> (i32, i32) {
    let panels = if side_by_side { 1 } else { 2 };
    let meter = meter_minimum_height(app);
    let cores = app.reading.machine.core_load.len();
    if cores == 0 {
        return (meter * panels, meter * panels);
    }
    let cpu_width = if side_by_side {
        (width - theme::role_gap()) / 2
    } else {
        width
    };
    let column = self::meter(Rect::new(0, 0, cpu_width, meter)).readout.width;
    let rows = |width: i32| {
        let across = ((width + theme::role_gap()) / (CORE_CELL_NUMBERED_WIDTH + theme::role_gap()))
            .max(1) as usize;
        i32::try_from(cores.div_ceil(across)).unwrap_or(i32::MAX)
    };
    let core_rows = |width| rows(width).saturating_mul(CORE_CELL_LEAST_HEIGHT + CORE_CELL_SPACING);
    let cpu = theme::role_gap()
        + theme::row_height()
        + readout_height(app)
        + theme::role_gap()
        + core_title_height(app)
        + core_rows(column);
    let in_column = cpu.max(meter).saturating_mul(panels);
    let in_band = meter * panels + theme::role_gap() + core_title_height(app) + core_rows(width);
    (in_column, in_band)
}
const CORE_CELL_WIDTH: i32 = 46;
const CORE_CELL_HEIGHT: i32 = 18;
/// Painter gives 2-digit core numbers 1/3 of inner width (14px min) and omits them below this
/// width.
const CORE_CELL_NUMBERED_WIDTH: i32 = 44;
/// The shortest a cell may be squeezed to and still be a meter rather than a
/// hairline: less than the number written in it is not a reading.
const CORE_CELL_LEAST_HEIGHT: i32 = 14;
const CORE_CELL_SPACING: i32 = 2;

pub const PERFORMANCE_DEFINITION: WidgetSource = widget_source!(Definition);

fn content_height(app: &App, width: i32, side_by_side: bool) -> i32 {
    let card_rows = if cards_in_one_row(width) { 1 } else { 2 };
    let preferred_measurements = card_rows * RESOURCE_MINIMUM_HEIGHT + UPPER_PREFERRED_HEIGHT;
    let (column_minimum, band_minimum) = upper_minimum_heights(app, width, side_by_side);
    let measurements_minimum =
        card_rows * meter_minimum_height(app) + column_minimum.min(band_minimum);
    storage_height()
        + preferred_measurements.max(theme::role_gap() + figures_height() + measurements_minimum)
}

pub fn performance(app: &App) -> Performance {
    let body = frame(app).body;
    let gutter = report_style().scrollbar_width.clamp(0, body.width.max(0));
    let viewport = Rect::new(body.x, body.y, body.width - gutter, body.height);
    let track = Rect::new(viewport.right(), body.y, gutter, body.height);
    // The gutter stands in the page's right-hand padding, so the page gives
    // up only what the scrollbar is wider than that padding: the narrowest
    // cards keep room for a readable graph.
    let padding = theme::role_padding();
    let visible = Rect::new(
        body.x + padding,
        body.y + padding,
        (body.width - padding - padding.max(gutter)).max(0),
        (body.height - padding * 2).max(0),
    );
    // Whether the processor and memory panels stand side by side follows the
    // height in sight, so a short window keeps the compact arrangement.
    let side_by_side = visible.height < SIDE_BY_SIDE_BELOW;
    let height = content_height(app, visible.width, side_by_side).max(visible.height);
    let extent = Extent::pixels(height + (viewport.height - visible.height), viewport.height);
    let offset = i32::try_from(app.performance_scroll.within(extent)).unwrap_or(0);
    let content = Rect::new(visible.x, visible.y - offset, visible.width, height);
    let mut page = performance_in(app, content, side_by_side);
    page.viewport = viewport;
    page.bar = app.performance_scroll.bar(track, extent);
    page.extent = extent;
    page
}

fn performance_in(app: &App, content: Rect, side_by_side: bool) -> Performance {
    let cores = app.reading.machine.core_load.len();
    let one_row = cards_in_one_row(content.width);
    let card_rows = if one_row { 1 } else { 2 };

    // The page is tall enough for every detail box, so each keeps its height
    // and the live measurements take the rest.
    let (column_minimum, band_minimum) = upper_minimum_heights(app, content.width, side_by_side);
    let card_minimum = meter_minimum_height(app);
    let storage_height = storage_height();
    let figures_height = figures_height();
    let detail_gap = theme::role_gap();
    let details_height = figures_height + detail_gap + storage_height;
    let (measurements, details_band) = content.split_bottom(details_height);
    let figures_band = Rect::new(
        details_band.x,
        details_band.y,
        details_band.width,
        figures_height,
    );
    let storage_y = (figures_band.bottom() + detail_gap).min(details_band.bottom());
    let storage_band = Rect::new(
        details_band.x,
        storage_y,
        details_band.width,
        details_band.bottom() - storage_y,
    );

    let least = if side_by_side {
        RESOURCE_SHORT_HEIGHT
    } else {
        RESOURCE_MINIMUM_HEIGHT
    };
    // Keep the core column when it fits alongside the real card minima.
    // The 90-pixel card preference must not displace the fixed details.
    let upper_minimum = if measurements.height - card_rows * card_minimum >= column_minimum {
        column_minimum
    } else {
        band_minimum
    };
    let card_height = (measurements.height / (card_rows + 3))
        .clamp(least.min(measurements.height), RESOURCE_MAXIMUM_HEIGHT)
        .min(measurements.height / (card_rows + 1))
        .min((measurements.height - upper_minimum) / card_rows)
        .max(0);
    let (upper, resources_band) = measurements.split_bottom(card_height * card_rows);

    // Place per-core meters under the CPU readout when all fit; otherwise use a full-width band so
    // short windows or high core counts stay legible.
    let column = cores_column(halves(upper, side_by_side).0, readout_height(app));
    let (title, area) = column.split_top(core_title_height(app).min(column.height));
    let in_column = cores_fit(area, cores);
    let (upper, cores_title, cores_area) = if in_column {
        (upper, title, area)
    } else if cores == 0 {
        (upper, Rect::EMPTY, Rect::EMPTY)
    } else {
        let wanted = cores_band_height(upper.width, cores, core_title_height(app));
        // Side by side, the two panels are one row and need less of the
        // height, so the meters can have what a legible row of them needs.
        let room = upper.height - meter_minimum_height(app) * if side_by_side { 1 } else { 2 };
        let (upper, band) = upper.split_bottom(wanted.min(room.max(0)));
        let (title, area) = band
            .inset_xy(0, theme::role_gap() / 2)
            .split_top(core_title_height(app).min(band.height));
        (upper, title, area)
    };

    let (cpu_band, memory_band) = halves(upper, side_by_side);
    let mut cpu = meter(cpu_band.inset_xy(0, theme::role_gap() / 2));
    if in_column {
        // The reading keeps its own line and gives the rest of the column up.
        cpu.readout = readout_line(cpu.readout, readout_height(app)).0;
    }
    let core_cells = core_cells(cores_area, cores);

    let band = figures_band.inset_xy(0, theme::role_gap() / 2);
    let each = (band.width - theme::role_gap() * 2) / 3;
    let boxes = std::array::from_fn(|index| {
        let frame = Rect::new(
            band.x + i32::try_from(index).unwrap_or(0) * (each + theme::role_gap()),
            band.y,
            each.max(0),
            band.height,
        );
        let (title, body) = frame
            .inset(theme::bevel_depth())
            .inset_xy(theme::CELL_PADDING, 2)
            .split_top(20.min(frame.height));
        Figures { frame, title, body }
    });

    let [disk_band, waiting_band, gpu_band, vram_band, network_band] =
        resource_cards(resources_band, one_row, card_height)
            .map(|card| card.inset_xy(0, theme::role_gap() / 2));
    // The disk card's graph starts where the processor graph above it does,
    // so the page's three wide graphs share one left edge.
    let mut disk = meter_with_column(disk_band, cpu.title.width.min(disk_band.width / 2).max(0));
    let caption_line = disk.graph_title;
    let chooser_width = chooser_field_width(
        &app.text,
        &app.disk_chooser_text(),
        CHOOSER_MINIMUM_WIDTH,
        CHOOSER_MAXIMUM_WIDTH,
        caption_line.width.max(0),
    );
    // Two pixels short of the line, so the field stands clear of the graph.
    let chooser_height = theme::field_height().min(caption_line.height - 2).max(0);
    let disk_chooser = Rect::new(
        caption_line.x,
        caption_line.y,
        chooser_width,
        chooser_height,
    );
    disk.graph_title = Rect::new(
        disk_chooser.right() + theme::role_gap(),
        caption_line.y,
        (caption_line.right() - disk_chooser.right() - theme::role_gap()).max(0),
        caption_line.height,
    );
    let mut waiting = meter(waiting_band);
    waiting.title = Rect::new(
        waiting.title.x,
        waiting.title.y,
        waiting_band.width,
        waiting.title.height,
    );
    waiting.graph_title = Rect::EMPTY;

    let storage_frame = storage_band.inset_xy(0, theme::role_gap() / 2);
    let inside = storage_frame.inset(theme::bevel_depth());
    let (storage_title, below) = inside.split_top(20.min(inside.height));
    let (storage_note, below) = below.split_top(18.min(below.height));
    let (table, freshness) = below.split_bottom((theme::row_height() * 2).min(below.height));
    let rows_total = app
        .reading
        .machine
        .solid_state_drives
        .as_ref()
        .map_or(0, Vec::len);
    let storage = StorageTable {
        frame: storage_frame,
        title: storage_title.inset_xy(theme::CELL_PADDING, 0),
        note: storage_note.inset_xy(theme::CELL_PADDING, 0),
        freshness: freshness.inset_xy(theme::CELL_PADDING, 0),
        table: table::lay_out(
            &app.text,
            table,
            &storage_columns(),
            Rows::new(rows_total),
            app.storage_scroll,
            &report_style(),
            Headings::Columns,
        ),
    };

    Performance {
        cpu,
        memory: meter(memory_band.inset_xy(0, theme::role_gap() / 2)),
        disk,
        disk_chooser,
        waiting,
        gpu: meter(gpu_band),
        vram: meter(vram_band),
        network: meter(network_band),
        cores_title,
        cores: core_band(cores_area, &core_cells),
        core_cells,
        figures: boxes,
        storage,
        viewport: content,
        bar: Scrollbar::vertical(Rect::EMPTY, 0, 0, 0),
        extent: Extent::default(),
    }
}

/// Whether the five resource cards share one row: when one share of the
/// page's width, the disk card taking two, is still a readable card.
fn cards_in_one_row(width: i32) -> bool {
    (width - theme::role_gap() * 5) / 6 >= CARD_SHARE_MINIMUM
}

fn halves(area: Rect, side_by_side: bool) -> (Rect, Rect) {
    if !side_by_side {
        return area.split_top(area.height / 2);
    }
    let left = ((area.width - theme::role_gap()) / 2).max(0);
    let right_x = area.x + left + theme::role_gap();
    (
        Rect::new(area.x, area.y, left, area.height),
        Rect::new(
            right_x,
            area.y,
            (area.right() - right_x).max(0),
            area.height,
        ),
    )
}

/// Returns `[disk, waiting, gpu, vram, network]`: 1 row gives disk 2/6 width and others 1/6; 2 rows
/// align a 3-column grid (disk over GPU+VRAM, waiting over network).
fn resource_cards(band: Rect, one_row: bool, height: i32) -> [Rect; 5] {
    let gap = theme::role_gap();
    if one_row {
        let unit = ((band.width - gap * 5) / 6).max(0);
        let mut x = band.x;
        return std::array::from_fn(|index| {
            let width = match index {
                0 => unit * 2 + gap,
                4 => (band.right() - x).max(0),
                _ => unit,
            };
            let card = Rect::new(x, band.y, width, height);
            x += width + gap;
            card
        });
    }
    let column = ((band.width - gap * 2) / 3).max(0);
    let second = band.x + column + gap;
    let third = band.x + (column + gap) * 2;
    let last = (band.right() - third).max(0);
    let lower = band.y + height;
    [
        Rect::new(band.x, band.y, column * 2 + gap, height),
        Rect::new(third, band.y, last, height),
        Rect::new(band.x, lower, column, height),
        Rect::new(second, lower, column, height),
        Rect::new(third, lower, last, height),
    ]
}

pub const DISK_LIST_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn disk_list(app: &App) -> combobox::List {
    let page = performance(app);
    let count = app.disk_option_count();
    let widest = (0..count)
        .map(|option| {
            app.text
                .measure(&app.disk_option_label(option), theme::text_size())
        })
        .max()
        .unwrap_or(0);
    let width =
        widest + theme::CELL_PADDING * 3 + DISK_LIST_FIGURE_WIDTH + theme::bevel_depth() * 2;
    chooser_list_layout(
        &app.disk_chooser,
        page.disk_chooser,
        page.viewport,
        count,
        DISK_LIST_ROWS,
        width,
    )
}

pub fn disk_list_rows(app: &App) -> usize {
    disk_list(app).rows
}

#[derive(Clone, Debug)]
pub struct Stalls {
    pub frame: Rect,
    pub title: Rect,
    pub note: Rect,
    pub table: Table,
    pub clear: Rect,
}

pub const STALLS_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn stalls(app: &App) -> Stalls {
    let content = frame(app).body.inset_xy(theme::role_padding(), 0);
    let (_, content) = content.split_top(theme::role_padding());
    let (frame, buttons) = content.split_bottom(theme::button_row_height());
    let inside = frame.inset(theme::bevel_depth());
    let (title, below) = inside.split_top(28.min(inside.height));
    let (note, table) = below.split_top(36.min(below.height));
    let clear = bottom_right_button(buttons);
    Stalls {
        frame,
        title: title.inset_xy(theme::CELL_PADDING, 0),
        note: note.inset_xy(theme::CELL_PADDING, 0),
        table: table::lay_out(
            &app.text,
            table,
            &stall_columns(),
            Rows::new(app.stall_findings.len()),
            app.stall_scroll,
            &report_style(),
            Headings::Columns,
        ),
        clear,
    }
}

pub const fn page_graph(page: &Performance, metric: ProcessMetric) -> Rect {
    page.meter(metric).graph
}

pub const fn page_plot(page: &Performance, metric: ProcessMetric) -> Rect {
    page.meter(metric).plot
}

pub const GRAPH_DEFINITION: WidgetSource = widget_source!(Definition);

/// Maps 1 reading per plot column ending at newest (`readings`). Vertical [`theme::GRAPH_CELL`]
/// grid lines track reading indices so flat metrics still show time moving; horizontal lines stay
/// pixel-fixed.
pub fn history_chart(graph: Rect, readings: usize, top: f64) -> Chart {
    let columns = f64::from(graph_plot(graph).width);
    let newest = readings as f64;
    let cell = theme::GRAPH_CELL;
    Chart::lay_out(
        graph,
        Axis::plain(
            Span::new(newest - columns, newest),
            crate::locale::text("Readings"),
        )
        .ticked(Ticks::Every(f64::from(cell))),
        Axis::plain(Span::new(0.0, top), crate::locale::text("Values")).ticked(Ticks::Pixels(cell)),
        false,
        0,
        &theme::graph_style(),
    )
}

fn graph_plot(graph: Rect) -> Rect {
    let plain = || Axis::plain(Span::new(0.0, 1.0), "");
    Chart::lay_out(graph, plain(), plain(), false, 0, &theme::graph_style()).plot
}

/// Where the reading `back` steps before the newest of `readings` stands
/// along the bottom of its history's chart: the middle of its own column.
pub fn reading_at(readings: usize, back: usize) -> f64 {
    readings as f64 - back as f64 - 0.5
}

pub fn history_column(app: &App, selection: HistorySelection) -> Rect {
    let page = performance(app);
    let plot = page_plot(&page, selection.metric);
    let Ok(back) = i32::try_from(selection.back) else {
        return Rect::EMPTY;
    };
    if back >= plot.width {
        return Rect::EMPTY;
    }
    Rect::new(plot.right() - 1 - back, plot.y, 1, plot.height)
}

/// Floats the legend on the wider side of the selected column without covering it, clamped inside
/// the page; memory grows upward from graph bottom, CPU downward from top.
pub fn process_legend(app: &App, selection: HistorySelection, legend: &Readout) -> ReadoutBox {
    let page = performance(app);
    let plot = page_plot(&page, selection.metric);
    let top = match selection.metric {
        ProcessMetric::Cpu | ProcessMetric::Gpu | ProcessMetric::Disk | ProcessMetric::DiskWait => {
            Some(plot.y + theme::role_gap())
        }
        ProcessMetric::Memory | ProcessMetric::Vram | ProcessMetric::Network => None,
    };
    readout::lay_out(
        &app.text,
        legend,
        readout::Anchor::Beside {
            guide: history_column(app, selection),
            side: Side::Roomier,
            top,
            bottom: plot.bottom() - theme::role_gap(),
            within: page.viewport.inset(theme::role_padding()),
        },
        theme::process_legend_style(),
    )
}

fn readout_line(readout: Rect, height: i32) -> (Rect, Rect) {
    readout.split_top(height.min(readout.height))
}

/// Computes the spare space under the CPU readout by speculatively laying out `meter`; whether the
/// per-core meters fit there determines the layout.
fn cores_column(cpu_band: Rect, reading_height: i32) -> Rect {
    let cpu = meter(cpu_band.inset_xy(0, theme::role_gap() / 2));
    readout_line(cpu.readout, reading_height)
        .1
        .inset_xy(0, theme::role_gap() / 2)
}

fn cores_fit(area: Rect, cores: usize) -> bool {
    if cores == 0 || area.is_empty() {
        return false;
    }
    let (_, across, down) = core_grid(area, cores);
    across - theme::role_gap() >= CORE_CELL_NUMBERED_WIDTH
        && down - CORE_CELL_SPACING >= CORE_CELL_LEAST_HEIGHT
}

fn cores_band_height(width: i32, cores: usize, title: i32) -> i32 {
    if cores == 0 {
        return 0;
    }
    let columns =
        ((width + theme::role_gap()) / (CORE_CELL_WIDTH + theme::role_gap())).max(1) as usize;
    let rows = i32::try_from(cores.div_ceil(columns)).unwrap_or(1);
    title + rows * (CORE_CELL_HEIGHT + CORE_CELL_SPACING) + theme::role_gap()
}

/// Returns `(columns, col_step, row_step)`. Adds columns (down to numbered min width) before
/// shrinking row height, using area-share steps so cells stay inside `area`.
fn core_grid(area: Rect, cores: usize) -> (usize, i32, i32) {
    let cores = cores.max(1);
    let columns_of = |width: i32| {
        ((area.width + theme::role_gap()) / (width + theme::role_gap())).max(1) as usize
    };
    let roomiest = columns_of(CORE_CELL_WIDTH);
    let tightest = columns_of(CORE_CELL_NUMBERED_WIDTH).max(roomiest);
    let rows_at_full_height =
        (area.height / (CORE_CELL_HEIGHT + CORE_CELL_SPACING)).max(1) as usize;
    let columns = cores
        .div_ceil(rows_at_full_height)
        .clamp(roomiest, tightest)
        .clamp(1, cores);
    let rows = cores.div_ceil(columns);
    // Room over and above a full-sized grid is left where it is: a meter for
    // one processor of eight is not four times the size of one of thirty-two.
    (
        columns,
        ((area.width + theme::role_gap()) / i32::try_from(columns).unwrap_or(1).max(1))
            .min(CORE_CELL_WIDTH + theme::role_gap()),
        (area.height / i32::try_from(rows).unwrap_or(1).max(1))
            .min(CORE_CELL_HEIGHT + CORE_CELL_SPACING),
    )
}

fn core_cells(area: Rect, cores: usize) -> Vec<Rect> {
    if cores == 0 || area.is_empty() {
        return Vec::new();
    }
    let (columns, across, down) = core_grid(area, cores);
    (0..cores)
        .map(|index| {
            let column = i32::try_from(index % columns).unwrap_or(0);
            let row = i32::try_from(index / columns).unwrap_or(0);
            Rect::new(
                area.x + column * across,
                area.y + row * down,
                (across - theme::role_gap()).max(1),
                (down - CORE_CELL_SPACING).max(1),
            )
        })
        .collect()
}

fn core_band(area: Rect, cells: &[Rect]) -> Rect {
    let right = cells.iter().copied().map(Rect::right).max();
    let bottom = cells.iter().copied().map(Rect::bottom).max();
    match (right, bottom) {
        (Some(right), Some(bottom)) => Rect::new(area.x, area.y, right - area.x, bottom - area.y),
        _ => Rect::EMPTY,
    }
}

fn meter(band: Rect) -> Meter {
    meter_with_column(band, (band.width / 4).clamp(120, 240))
}

fn meter_with_column(band: Rect, column: i32) -> Meter {
    let (left, right) = band.split_left(column);
    let (title, below) = left.split_top(theme::row_height().min(left.height));
    let (bar, readout) = below.split_left(34.min(below.width));
    let (graph_title, graph) = right
        .inset_xy(theme::role_gap(), 0)
        .split_top(theme::row_height().min(right.height));
    Meter {
        title,
        bar,
        readout: readout.inset_xy(theme::role_gap(), 0),
        graph_title,
        graph,
        plot: graph_plot(graph),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessMenu {
    pub rows: Vec<Row<MenuItem>>,
    pub placed: menu::Placed,
    pub cores: Option<CoresList>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoresList {
    pub rows: Vec<Row<MenuItem>>,
    pub placed: menu::Placed,
}

fn choices(rows: &[Row<MenuItem>], placed: &menu::Placed) -> Vec<(MenuItem, Rect)> {
    rows.iter()
        .zip(&placed.rows)
        .filter_map(|(row, area)| {
            (!area.is_empty())
                .then(|| row.item().map(|item| (item.action, *area)))
                .flatten()
        })
        .collect()
}

/// The row of `rows` that is the `nth` choice, which is how the keys and the
/// pointer count the choices of a menu.
pub fn nth_choice(rows: &[Row<MenuItem>], nth: Option<usize>) -> Option<usize> {
    let nth = nth?;
    rows.iter()
        .enumerate()
        .filter(|(_, row)| row.item().is_some())
        .nth(nth)
        .map(|(index, _)| index)
}

impl CoresList {
    pub fn items(&self) -> Vec<(MenuItem, Rect)> {
        choices(&self.rows, &self.placed)
    }

    #[cfg(test)]
    pub fn note(&self) -> Option<Rect> {
        self.rows
            .iter()
            .zip(&self.placed.rows)
            .find(|(row, _)| matches!(row, Row::Note(_)))
            .map(|(_, area)| *area)
    }
}

impl ProcessMenu {
    #[cfg(test)]
    pub fn frame(&self) -> Rect {
        self.placed.panel
    }

    pub fn items(&self) -> Vec<(MenuItem, Rect)> {
        choices(&self.rows, &self.placed)
    }

    #[cfg(test)]
    pub fn separators(&self) -> Vec<Rect> {
        let style = menu_style();
        self.rows
            .iter()
            .zip(&self.placed.rows)
            .filter(|(row, _)| matches!(row, Row::Separator))
            .map(|(_, area)| menu::rule(*area, &style))
            .collect()
    }

    /// The choice at one surface-local point. A separator, or the menu's own
    /// edge, is part of the menu without being a choice.
    pub fn item_at(&self, x: f64, y: f64) -> Option<MenuItem> {
        self.cores
            .iter()
            .flat_map(CoresList::items)
            .chain(self.items())
            .find(|(_, area)| area.holds(x, y))
            .map(|(item, _)| item)
    }

    pub fn holds(&self, x: f64, y: f64) -> bool {
        self.placed.holds(x, y)
            || self
                .cores
                .as_ref()
                .is_some_and(|list| list.placed.holds(x, y))
    }
}

const MENU_SEPARATOR_HEIGHT: i32 = 9;
const MENU_MIN_WIDTH: i32 = 180;
const CORES_LIST_MIN_WIDTH: i32 = 110;
/// The room at the right of **Dedicated cores** for the arrow that says it
/// opens a list.
pub const MENU_ARROW_ROOM: i32 = 16;

pub fn menu_style() -> MenuStyle {
    MenuStyle {
        width: menu::Width::Measured {
            least: MENU_MIN_WIDTH,
            most: i32::MAX / 4,
        },
        row_height: theme::row_height(),
        separator_height: MENU_SEPARATOR_HEIGHT,
        inset: theme::CELL_PADDING * 2,
        rule_inset: theme::CELL_PADDING,
        arrow_room: MENU_ARROW_ROOM,
        lit: theme::row_selected(),
        ink: theme::role_text(),
        ink_lit: theme::text_selected(),
        ink_disabled: theme::role_text_disabled(),
        ink_detail: theme::role_text_muted(),
        rule: theme::role_divider(),
        mark: theme::tab_accent(),
        ..MenuStyle::bevelled(theme::role_process_legend())
    }
}

pub const PROCESS_MENU_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn process_menu(app: &App) -> Option<ProcessMenu> {
    let open = app.menu.as_ref()?;
    let window = Rect::new(0, 0, app.width, app.height);
    let style = menu_style();
    let table = app.menu_command_table();
    let rows = menu::grouped(
        table
            .menu(MenuItem::ALL)
            .into_iter()
            .filter_map(|row| match row {
                Row::Item(item) => {
                    let grouped = item.action.starts_group();
                    let opens = item.action == MenuItem::DedicatedCores;
                    Some((item.opens(opens), grouped))
                }
                _ => None,
            }),
    );
    let placed = menu::layout(
        &rows,
        Anchor::Point(open.anchor.0, open.anchor.1),
        window,
        &app.text,
        &style,
    );
    let cores = if open.cores_open {
        rows.iter()
            .zip(&placed.rows)
            .find(|(row, _)| {
                row.item()
                    .is_some_and(|item| item.action == MenuItem::DedicatedCores)
            })
            .map(|(_, row)| cores_list(app, open, placed.panel, *row))
    } else {
        None
    };
    Some(ProcessMenu {
        rows,
        placed,
        cores,
    })
}

fn cores_list(app: &App, open: &crate::app::ProcessMenu, beside: Rect, row: Rect) -> CoresList {
    let window = Rect::new(0, 0, app.width, app.height);
    let style = MenuStyle {
        width: menu::Width::Measured {
            least: CORES_LIST_MIN_WIDTH,
            most: i32::MAX / 4,
        },
        ..menu_style()
    };
    let mut rows = app.menu_command_table().menu(open.core_choices());
    if let Some(note) = open.cores_note() {
        rows.push(Row::Note(note.into_owned()));
    }
    let placed = open.core_scroll.layout(
        &rows,
        Anchor::Beside { menu: beside, row },
        window,
        &app.text,
        &style,
    );
    CoresList { rows, placed }
}

#[cfg(test)]
mod tests {
    use super::{
        core_cells, frame, history_chart, history_column, performance, process_columns,
        process_legend, reading_at, stalls, storage_columns, COLUMNS, CORE_CELL_NUMBERED_WIDTH,
        STALL_COLUMNS, STORAGE_COLUMNS,
    };
    use crate::app::{App, HistorySelection, ProcessMetric, StallColumn, Tab};
    use crate::geom::Rect;
    use crate::storage::SolidStateDrive;
    use crate::test_support::{assert_inside, disk, nvme_drive, unmeasured_app};
    use crate::theme;
    use seeddesk_app_widgets::chart::readout::{Readout, Row};
    use seeddesk_app_widgets::table;

    fn app() -> App {
        let mut app = unmeasured_app();
        // Everything laid out on the Performance page is the measurement's, so
        // a window a test lays out is a window with one behind it.
        app.measured();
        app
    }

    fn whole(app: &App, page: &super::Performance) -> Rect {
        let offset = i32::try_from(app.performance_scroll.within(page.extent)).unwrap_or(0);
        Rect::new(
            page.viewport.x,
            page.viewport.y - offset,
            page.viewport.width,
            i32::try_from(page.extent.content).unwrap_or(i32::MAX),
        )
    }

    fn drives(count: usize) -> Vec<SolidStateDrive> {
        (0..count)
            .map(|index| nvme_drive(index, format!("SSD {index}"), 1_000_000_000_000))
            .collect()
    }

    #[test]
    fn the_columns_fill_the_table_exactly_and_stay_in_order() {
        for total in [560, 800, 1000, 1920, 3840] {
            let spans = table::spans(&process_columns(), total);
            let sum: i32 = spans.iter().map(|(_, width)| width).sum();
            assert_eq!(sum, total, "a table {total} wide was covered by {sum}");
            for pair in spans.windows(2) {
                assert_eq!(pair[1].0, pair[0].0 + pair[0].1, "a gap or an overlap");
            }
            assert!(spans[0].1 >= 120, "the name column stayed readable");
        }
    }

    #[test]
    fn frame_stall_columns_keep_the_diagnosis_readable_at_the_normal_window_size() {
        let page = stalls(&app());
        let spans = &page.table.spans;
        assert_eq!(spans.len(), STALL_COLUMNS);
        assert_eq!(
            spans.iter().map(|(_, width)| width).sum::<i32>(),
            page.table.body.width
        );
        for pair in spans.windows(2) {
            assert_eq!(pair[0].0 + pair[0].1, pair[1].0);
        }
        assert!(spans[0].1 >= 130, "the component name became unreadable");
        let diagnosis = StallColumn::ALL
            .iter()
            .position(|column| *column == StallColumn::Diagnosis)
            .expect("the diagnosis column");
        assert!(
            spans[diagnosis].1 >= 280,
            "the diagnosis retained only {} pixels",
            spans[diagnosis].1
        );
    }

    #[test]
    fn the_frame_stalls_page_keeps_its_clear_button_under_the_table() {
        let mut app = app();
        for (width, height) in [
            (theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT),
            (
                i32::try_from(theme::MINIMUM_WIDTH).expect("a width"),
                i32::try_from(theme::MINIMUM_HEIGHT).expect("a height"),
            ),
        ] {
            app.resized(width, height);
            let page = stalls(&app);
            assert_eq!(
                page.frame.y,
                theme::tab_height() + theme::role_padding(),
                "the table stands off the tabs as the other pages do"
            );
            assert_eq!(page.frame.x, theme::role_padding());
            assert_eq!(
                page.clear.right(),
                width - theme::role_padding(),
                "the button stands where End task stands"
            );
            assert_eq!(page.clear.width, theme::button_width());
            assert_eq!(page.clear.height, theme::button_height());
            assert!(page.clear.y >= page.frame.bottom(), "under the table");
            assert!(
                page.clear.bottom() <= height - theme::status_height(),
                "and above the status bar"
            );
            assert!(
                page.table.visible >= 4,
                "a {width}x{height} window shows {} rows",
                page.table.visible
            );
        }
    }

    #[test]
    fn a_table_too_narrow_for_its_columns_squeezes_them_rather_than_the_names() {
        let wide = table::spans(&process_columns(), 1000);
        let narrow = table::spans(&process_columns(), 360);
        assert!(
            narrow[0].1 >= 100,
            "the names kept {} pixels of a 360-pixel table",
            narrow[0].1
        );
        for index in 1..COLUMNS {
            assert!(
                narrow[index].1 <= wide[index].1,
                "column {index} did not give anything up"
            );
            assert!(narrow[index].1 > 0);
        }
        let sum: i32 = narrow.iter().map(|(_, width)| width).sum();
        assert_eq!(sum, 360);
    }

    #[test]
    fn the_storage_columns_and_rows_fill_their_table() {
        for width in [520, 984, 1920] {
            let spans = table::spans(&storage_columns(), width);
            assert_eq!(spans.iter().map(|(_, width)| width).sum::<i32>(), width);
            assert_eq!(spans.len(), STORAGE_COLUMNS);
            for pair in spans.windows(2) {
                assert_eq!(pair[0].0 + pair[0].1, pair[1].0);
            }
        }

        let mut app = app();
        app.reading.machine.solid_state_drives = Some(drives(5));
        let page = performance(&app);
        assert!(page.storage.table.visible >= 3);
        assert!(page.storage.table.visible < 5);
        assert!(page.storage.table.bar.is_shown());
        assert_eq!(page.storage.table.row(0).y, page.storage.table.body.y);
        assert!(page.storage.frame.bottom() <= frame(&app).body.bottom());
        assert!(page.figures[0].frame.bottom() < page.storage.frame.y);
    }

    #[test]
    fn the_default_window_keeps_details_and_every_meter_text_and_plot_minimum() {
        let mut app = app();
        app.resized(1000, 760);
        app.reading.machine.solid_state_drives = Some(drives(5));
        for cores in [0, 8, 24, 64] {
            app.reading.machine.core_load = vec![Some(0.5); cores];
            let page = performance(&app);
            let available = frame(&app).body.inset(theme::role_padding()).height;
            let (column, band) = super::upper_minimum_heights(&app, 984, false);
            let needed = column.min(band)
                + super::meter_minimum_height(&app) * 2
                + super::storage_height()
                + super::figures_height()
                + theme::role_gap();
            assert!(
                page.figures.iter().all(|figures| !figures.frame.is_empty()),
                "{cores} cores: {needed} minimum pixels need {available}; shortfall {}",
                needed.saturating_sub(available)
            );
            assert!(page.storage.table.visible >= 3);
            assert_eq!(page.storage.freshness.height, theme::row_height() * 2);
            for (name, meter) in [
                ("CPU", &page.cpu),
                ("memory", &page.memory),
                ("disk", &page.disk),
                ("waiting", &page.waiting),
                ("GPU", &page.gpu),
                ("VRAM", &page.vram),
                ("network", &page.network),
            ] {
                assert!(
                    meter.title.height >= theme::row_height(),
                    "{name} title: {:?}",
                    meter.title
                );
                assert!(
                    meter.plot.height >= super::MINIMUM_PLOT_HEIGHT,
                    "{name} plot: {:?}",
                    meter.plot
                );
                let reading = if name == "network" {
                    app.text.line_height(theme::small_text_size()) * 2
                } else {
                    super::readout_height(&app)
                };
                assert!(
                    meter.readout.height >= reading,
                    "{name} readout: {:?}, needs {reading}",
                    meter.readout
                );
            }
            if cores == 8 {
                eprintln!("default storage layout: content={available}, measured minimum={needed}, row={}, reading={}, figures={}, storage={}, CPU plot={}, card plot={}",
                    theme::row_height(), super::readout_height(&app), super::figures_height(), super::storage_height(), page.cpu.plot.height, page.gpu.plot.height);
            }
        }
    }

    #[test]
    fn the_frame_gives_every_part_of_the_window_to_exactly_one_region() {
        let app = app();
        let frame = frame(&app);
        assert_eq!(frame.window, Rect::new(0, 0, app.width, app.height));
        assert_eq!(frame.tabs.area.y, 0);
        assert_eq!(frame.body.y, frame.tabs.area.bottom());
        assert_eq!(frame.status.y, frame.body.bottom());
        assert_eq!(frame.status.bottom(), app.height);
        let pages = frame.pages();
        for (tab, area) in pages {
            assert!(
                !area.is_empty(),
                "{} has nowhere to be pressed",
                tab.title()
            );
            assert!(area.bottom() <= frame.tabs.area.bottom());
        }
        assert!(
            pages
                .windows(2)
                .all(|pair| pair[0].1.right() <= pair[1].1.x),
            "the tabs overlap"
        );
        assert_eq!(pages[1].0, Tab::Performance);
        assert_eq!(pages[2].0, Tab::Stalls);
    }

    #[test]
    fn the_process_page_stacks_its_parts_inside_the_window() {
        let app = app();
        let page = super::processes(&app);
        assert!(page.toolbar.y >= theme::tab_height());
        assert_eq!(page.table.area.y, page.toolbar.bottom());
        assert_eq!(page.detail.y, page.table.area.bottom());
        assert!(page.end_task.y >= page.detail.bottom());
        assert!(page.end_task.bottom() <= app.height - theme::status_height());
        assert_eq!(page.end_task.right(), app.width - theme::role_padding());
        assert_eq!(
            page.find_window.right() + theme::role_gap(),
            page.end_task.x
        );
        assert_eq!(page.find_window.y, page.end_task.y);
        assert_eq!(
            page.table.header.y,
            page.table.area.y + theme::bevel_depth()
        );
        assert_eq!(page.table.body.y, page.table.header.bottom());
        assert!(page.table.body.bottom() <= page.table.area.bottom());
        assert!(page.filter.right() <= app.width - theme::role_padding());
        assert!(page.summary.right() <= page.filter.x);
        assert!(page.table.visible > 3);
        assert_eq!(
            page.table.dividers.len(),
            COLUMNS - 1,
            "its columns are resized"
        );
    }

    #[test]
    fn a_row_is_where_its_place_in_the_list_puts_it() {
        let app = app();
        let page = super::processes(&app);
        let first = page.table.row(0);
        assert_eq!(first.y, page.table.body.y);
        assert_eq!(first.height, theme::row_height());
        assert_eq!(first.width, page.table.body.width);
        assert_eq!(
            page.table.row(3).y,
            page.table.body.y + 3 * theme::row_height()
        );
        assert!(
            page.table.drawn().end <= app.view.len(),
            "only rows that exist are drawn"
        );
    }

    #[test]
    fn the_performance_page_keeps_its_panels_inside_the_window() {
        let mut app = app();
        app.reading.machine.core_load = vec![Some(0.5); 8];
        let page = performance(&app);
        let body = whole(&app, &page);
        for area in [
            page.cpu.bar,
            page.cpu.graph,
            page.memory.bar,
            page.memory.graph,
            page.gpu.bar,
            page.gpu.graph,
            page.vram.bar,
            page.vram.graph,
            page.network.bar,
            page.network.graph,
            page.cores,
            page.figures[0].frame,
            page.figures[2].frame,
        ] {
            assert!(!area.is_empty(), "{area:?} has nothing to draw in");
            assert_inside(area, body, "performance panel");
        }
        assert!(page.cpu.graph.y < page.memory.graph.y);
        assert!(page.memory.graph.bottom() <= page.gpu.title.y);
        assert_eq!(page.gpu.title.y, page.vram.title.y);
        assert_eq!(page.vram.title.y, page.network.title.y);
        assert!(page.gpu.graph.right() <= page.vram.title.x);
        assert!(page.vram.graph.right() <= page.network.title.x);
        assert_eq!(page.core_cells.len(), 8);

        assert!(page.cpu.readout.bottom() <= page.cores_title.y);
        assert!(page.cores_title.bottom() <= page.cores.y);
        assert!(page.cores.right() <= page.cpu.graph.x);
        assert!(page.cores.bottom() <= page.memory.title.y);
        assert!(
            page.cpu.readout.height < page.memory.readout.height,
            "the processor reading gave its column up and the memory one did not"
        );
        assert!(page.figures[0].frame.right() <= page.figures[1].frame.x);
        assert!(page.figures[2].frame.right() <= body.right());
        assert!(page.figures[0].line(0).y < page.figures[0].line(1).y);
    }

    /// The disks of a machine like the one this page was designed on.
    fn with_disks(app: &mut App) {
        app.reading.machine.core_load = vec![Some(0.5); 24];
        app.reading.machine.solid_state_drives = Some(drives(3));
        app.reading.machine.disks = ["nvme0n1", "nvme1n1", "nvme2n1", "sda"]
            .iter()
            .map(|name| disk(name, format!("Model of {name}"), 1, false, 0.5, None))
            .collect();
        let sample = crate::record::Sample {
            disks: app
                .reading
                .machine
                .disks
                .iter()
                .map(crate::disks::DiskSample::from)
                .collect(),
            ..crate::record::Sample::default()
        };
        app.recorded_history(vec![sample]);
        assert_eq!(app.disk_chooser_text(), "Most busy (Disk 1)");
    }

    const SIZES: [(i32, i32); 12] = [
        (560, 380),
        (640, 480),
        (720, 560),
        (800, 420),
        (560, 900),
        (1000, 680),
        (1000, 760),
        (1280, 800),
        (1600, 600),
        (1720, 980),
        (2560, 1440),
        (3840, 700),
    ];

    #[test]
    fn every_part_of_the_performance_page_stands_apart_inside_it_at_every_size() {
        let mut app = app();
        with_disks(&mut app);
        for (width, height) in SIZES {
            app.resized(width, height);
            let page = performance(&app);
            let body = whole(&app, &page);
            let mut parts = vec![
                ("CPU cores", page.cores),
                ("CPU cores title", page.cores_title),
                ("disk chooser", page.disk_chooser),
                ("storage table", page.storage.frame),
            ];
            for (name, meter) in [
                ("CPU", &page.cpu),
                ("memory", &page.memory),
                ("disk", &page.disk),
                ("waiting", &page.waiting),
                ("GPU", &page.gpu),
                ("VRAM", &page.vram),
                ("network", &page.network),
            ] {
                parts.extend([
                    (name, meter.title),
                    (name, meter.bar),
                    (name, meter.readout),
                    (name, meter.graph_title),
                    (name, meter.graph),
                ]);
                assert!(
                    meter.plot.width >= 40 && meter.plot.height >= 30,
                    "the {name} graph has no room for a curve in {width}x{height}: {:?}",
                    meter.plot
                );
            }
            for figures in &page.figures {
                parts.push(("figures", figures.frame));
            }
            let parts = parts
                .into_iter()
                .filter(|(_, area)| !area.is_empty())
                .collect::<Vec<_>>();
            for (name, area) in &parts {
                assert_inside(*area, body, &format!("the {name} box in {width}x{height}"));
            }
            for (index, (name, area)) in parts.iter().enumerate() {
                for (other, other_area) in &parts[index + 1..] {
                    assert!(
                        area.intersect(*other_area).is_empty(),
                        "the {name} box {area:?} overlaps the {other} box {other_area:?} in \
                         {width}x{height}"
                    );
                }
            }
            let wanted = app
                .text
                .measure(&app.disk_chooser_text(), theme::text_size());
            assert!(
                page.disk_chooser.width >= wanted + super::CHOOSER_ARROW_WIDTH,
                "the disk chooser is too narrow for its text in {width}x{height}"
            );
            assert!(
                page.core_cells.iter().all(|cell| cell.height >= 14),
                "the processor meters were squeezed illegible in {width}x{height}"
            );
            let body = page.viewport;
            let list = super::disk_list(&app);
            let frame = Rect::from(list.frame);
            assert_inside(frame, body, &format!("the disk list in {width}x{height}"));
            for (_, row) in list.shown() {
                let row = Rect::from(row);
                assert_eq!(row.intersect(frame), row);
            }
        }
    }

    #[test]
    fn the_resource_cards_share_one_row_only_where_each_has_room() {
        let mut app = app();
        with_disks(&mut app);
        app.resized(1720, 980);
        let wide = performance(&app);
        for card in [&wide.waiting, &wide.gpu, &wide.vram, &wide.network] {
            assert_eq!(card.title.y, wide.disk.title.y, "one row of five cards");
        }
        assert!(
            wide.disk.graph.width > wide.gpu.graph.width,
            "the disk card has the room its combobox and caption need"
        );

        for (width, height) in [(1000, 760), (720, 560), (560, 380)] {
            app.resized(width, height);
            let page = performance(&app);
            assert_eq!(page.waiting.title.y, page.disk.title.y);
            assert!(page.disk.graph.bottom() <= page.gpu.title.y, "two rows");
            assert_eq!(page.gpu.title.y, page.network.title.y);
            assert_eq!(page.waiting.graph.right(), page.network.graph.right());
            assert_eq!(page.waiting.bar.x, page.network.bar.x);
            assert_eq!(page.disk.graph.x, page.cpu.graph.x);
        }
    }

    #[test]
    fn every_detail_stays_on_the_page_and_a_short_window_scrolls_to_it() {
        let mut app = app();
        with_disks(&mut app);
        app.resized(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let page = performance(&app);
        assert!(!page.extent.scrolls(), "the window opens showing all of it");
        assert!(page.bar.thumb.is_empty());
        for (width, height) in [(1000, 680), (720, 560), (800, 420), (560, 380)] {
            app.resized(width, height);
            let page = performance(&app);
            assert!(
                page.extent.scrolls(),
                "{width}x{height} has more page than window"
            );
            assert!(page.figures.iter().all(|figures| !figures.frame.is_empty()));
            assert!(!page.storage.frame.is_empty() && page.storage.table.visible >= 1);
            assert_eq!(page.storage.freshness.height, theme::row_height() * 2);
            let body = frame(&app).body;
            assert_eq!(page.bar.track.x, page.viewport.right());
            assert_eq!(page.bar.track.right(), body.right());
            assert_eq!(
                (page.viewport.y, page.viewport.bottom()),
                (body.y, body.bottom())
            );
            assert!(!page.bar.thumb.is_empty());
            app.performance_scroll
                .set(page.extent.furthest(), page.extent);
            let end = performance(&app);
            assert!(end.viewport.intersect(end.storage.frame) == end.storage.frame);
            assert!(end.storage.frame.bottom() <= end.viewport.bottom());
            app.performance_scroll.reset();
        }

        app.resized(800, 420);
        let short = performance(&app);
        assert_eq!(short.cpu.title.y, short.memory.title.y);
        assert!(short.cpu.graph.right() < short.memory.title.x);
        app.resized(1000, 760);
        let tall = performance(&app);
        assert!(tall.cpu.graph.bottom() <= tall.memory.title.y);
    }

    #[test]
    fn a_great_many_processors_and_drives_still_fit_the_whole_page() {
        let mut app = app();
        with_disks(&mut app);
        app.reading.machine.core_load = vec![Some(0.5); 256];
        app.reading.machine.solid_state_drives = Some(drives(40));
        for (width, height) in [(560, 380), (720, 560), (1000, 760)] {
            app.resized(width, height);
            let page = performance(&app);
            let page_area = whole(&app, &page);
            assert_eq!(page.core_cells.len(), 256);
            for area in page
                .core_cells
                .iter()
                .chain([&page.cores, &page.storage.frame])
                .chain(page.figures.iter().map(|figures| &figures.frame))
            {
                assert!(!area.is_empty());
                assert_eq!(area.intersect(page_area), *area, "{width}x{height}");
            }
            assert!(page.core_cells.iter().all(|cell| cell.height >= 14));
            assert!(page.storage.table.visible >= 1);
        }
    }

    #[test]
    fn every_resource_graph_process_legend_fits_the_page_at_every_supported_size() {
        let mut app = app();
        for (width, height) in [(1000, 680), (560, 380)] {
            app.resized(width, height);
            let bounds = frame(&app).body.inset(theme::role_padding());
            for metric in [
                ProcessMetric::Cpu,
                ProcessMetric::Memory,
                ProcessMetric::Gpu,
                ProcessMetric::Vram,
                ProcessMetric::Network,
                ProcessMetric::Disk,
                ProcessMetric::DiskWait,
            ] {
                let plot = super::page_plot(&performance(&app), metric);
                for back in [0, plot.width / 2, plot.width - 1] {
                    let selection = HistorySelection {
                        metric,
                        back: usize::try_from(back).unwrap_or(0),
                    };
                    let selected = history_column(&app, selection);
                    // The most a legend says: its heading, the total, ten
                    // processes and the line counting the rest.
                    let readout = Readout {
                        heading: Some("CPU usage \u{2014} 7 seconds ago".to_owned()),
                        lead: Some("Total: 35%".to_owned()),
                        rows: (0..10)
                            .map(|pid| Row::new(format!("firefox ({pid})"), "30%"))
                            .chain([Row::note("And 383 more")])
                            .collect(),
                    };
                    let legend = process_legend(&app, selection, &readout);
                    let area = legend.area;
                    assert!(
                        !area.is_empty(),
                        "empty {metric:?} legend in {width}x{height}"
                    );
                    assert_inside(
                        area,
                        bounds,
                        &format!("the {metric:?} legend in {width}x{height}"),
                    );
                    assert!(
                        area.right() <= selected.x || area.x >= selected.right(),
                        "the {metric:?} legend {area:?} covered {selected:?}"
                    );
                    let (last, _) = legend.rows().last().expect("every line has a row");
                    assert!(
                        last.bottom() <= area.bottom(),
                        "the {metric:?} legend {area:?} cut off its last line {last:?} in {width}x{height}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_history_selection_is_the_exact_column_counted_from_the_right() {
        let app = app();
        let page = performance(&app);
        let newest = history_column(
            &app,
            HistorySelection {
                metric: ProcessMetric::Cpu,
                back: 0,
            },
        );
        let older = history_column(
            &app,
            HistorySelection {
                metric: ProcessMetric::Memory,
                back: 10,
            },
        );
        assert_eq!(newest.x, page.cpu.plot.right() - 1);
        assert_eq!(newest.height, page.cpu.plot.height);
        assert_eq!(older.x, page.memory.plot.right() - 11);
        assert_eq!(older.height, page.memory.plot.height);
    }

    #[test]
    fn a_history_chart_stands_each_reading_in_its_own_column_newest_at_the_right() {
        let app = app();
        let page = performance(&app);
        for readings in [0, 1, 40, 5000] {
            let chart = history_chart(page.cpu.graph, readings, 1.0);
            assert_eq!(
                chart.plot, page.cpu.plot,
                "the plot is the card's, the frame less its bevel"
            );
            for back in [0, 1, 10, 200] {
                let Some(index) = readings.checked_sub(back + 1) else {
                    continue;
                };
                let column = history_column(
                    &app,
                    HistorySelection {
                        metric: ProcessMetric::Cpu,
                        back,
                    },
                );
                let left = chart.x.place(index as f64).round() as i32;
                let right = chart.x.place(index as f64 + 1.0).round() as i32;
                if column.is_empty() {
                    assert!(right <= chart.plot.x, "reading {index} is off the plot");
                    continue;
                }
                assert_eq!(
                    (left, right),
                    (column.x, column.right()),
                    "reading {back} back of {readings} is drawn in the column it is read from"
                );
                assert_eq!(
                    chart.x.place(reading_at(readings, back)).floor() as i32,
                    column.x,
                    "and its guide stands in that column"
                );
            }
        }
    }

    #[test]
    fn every_processor_gets_a_meter_of_its_own_and_they_all_fit() {
        assert!(core_cells(Rect::new(0, 0, 700, 60), 0).is_empty());
        assert!(core_cells(Rect::EMPTY, 8).is_empty());
        // A wide band, the tall narrow column the meters stand in, that column
        // in the smallest window there is, and an area with no room at all.
        for area in [
            Rect::new(0, 0, 700, 60),
            Rect::new(48, 130, 194, 148),
            Rect::new(3, 5, 90, 22),
            Rect::new(3, 5, 20, 3),
        ] {
            for cores in [1_usize, 4, 8, 16, 32, 128] {
                let cells = core_cells(area, cores);
                assert_eq!(cells.len(), cores);
                for cell in &cells {
                    assert!(!cell.is_empty(), "empty meter for {cores} processors");
                    assert_inside(
                        *cell,
                        area,
                        &format!("a meter for one of {cores} processors"),
                    );
                }
                // Two meters share a pixel only where there is not one apiece
                // to be had; an area with the room for them keeps them apart.
                if area.height >= i32::try_from(cores).unwrap_or(i32::MAX) {
                    for pair in cells.windows(2) {
                        assert!(
                            pair[1].x >= pair[0].right() || pair[1].y >= pair[0].bottom(),
                            "two of {cores} processors were drawn on top of each other in \
                             {area:?}: {pair:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_processor_meters_take_the_grid_that_fits_the_room_they_have() {
        // A column with room for four full-width cells side by side uses it,
        // rather than three wide ones and half the rows squeezed away.
        let column = Rect::new(0, 0, 194, 148);
        let cells = core_cells(column, 32);
        assert_eq!(cells.len(), 32);
        let columns = cells.iter().filter(|cell| cell.y == cells[0].y).count();
        assert_eq!(columns, 4);
        assert!(
            cells[0].height >= 14,
            "eight rows of {} pixels is not a meter",
            cells[0].height
        );
        assert!(
            cells[0].width >= CORE_CELL_NUMBERED_WIDTH,
            "a cell {} wide has no room for a processor's number",
            cells[0].width
        );

        let band = Rect::new(0, 0, 700, 22);
        let wide = core_cells(band, 8);
        assert!(wide.iter().all(|cell| cell.y == wide[0].y));
    }

    #[test]
    fn the_question_stands_in_the_middle_with_three_buttons_in_a_row() {
        let app = app();
        let mut shared = App::end_question_view(11, "firefox");
        let dialog = shared
            .lay_out(Rect::new(0, 0, app.width, app.height), &app.text)
            .clone();
        let panel = dialog.panel;
        assert_eq!(panel.centre_y(), app.height / 2);
        for button in [dialog.buttons[0], dialog.buttons[1], dialog.buttons[2]] {
            assert!(
                button.x >= panel.x && button.right() <= panel.right(),
                "{button:?} left the dialog"
            );
            assert!(button.bottom() <= panel.bottom());
        }
        assert!(dialog.buttons[0].right() <= dialog.buttons[1].x);
        assert!(dialog.buttons[1].right() <= dialog.buttons[2].x);
        assert_eq!(
            dialog.buttons[2].right(),
            panel.right() - theme::bevel_depth() - theme::role_padding() * 2
        );
        assert!(dialog.title.bottom() <= dialog.message.y);
    }

    #[test]
    fn a_window_squeezed_to_its_smallest_still_lays_itself_out() {
        let mut app = app();
        app.resized(
            i32::try_from(theme::MINIMUM_WIDTH).unwrap_or(560),
            i32::try_from(theme::MINIMUM_HEIGHT).unwrap_or(380),
        );
        let page = super::processes(&app);
        assert!(page.table.visible >= 1, "there is still a list to read");
        assert!(page.end_task.width > 0 && page.end_task.x >= 0);
        assert!(page.filter.width > 0);
        let smallest = performance(&app);
        assert!(smallest.cpu.graph.width > 0);
        assert!(smallest.gpu.graph.width > 0);
        assert!(smallest.vram.graph.width > 0);
        assert!(smallest.network.graph.width > 0);
        assert!(
            smallest
                .figures
                .iter()
                .all(|figures| !figures.frame.is_empty()),
            "the detail boxes stay on the page at minimum size"
        );
        assert!(!smallest.storage.frame.is_empty());
        assert!(smallest.extent.scrolls());
        assert!(smallest.figures[2].frame.right() <= smallest.viewport.right());

        // And a window the compositor made absurd does not produce a box that
        // wraps round into a negative one.
        app.resized(1, 1);
        let page = super::processes(&app);
        assert_eq!(page.table.visible, 0);
        assert!(page.table.body.width >= 0 && page.table.body.height >= 0);
        let absurd = performance(&app);
        assert!(absurd.cpu.bar.width >= 0);
        assert!(
            App::end_question_view(11, "firefox")
                .lay_out(Rect::new(0, 0, app.width, app.height), &app.text)
                .panel
                .width
                > 0
        );
    }
}
