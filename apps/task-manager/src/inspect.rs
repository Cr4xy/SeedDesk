//! Answering one **Point at...** query.
//!
//! Every answer is built from [`crate::layout`] — the same functions the painter
//! and the pointer read — so the hierarchy reported for a point is the thing
//! that was really drawn there and the box highlighted round it is really where
//! it is. A level that does not hold the queried point is never reported;
//! [`Hierarchy::finish`] checks that last, and answers nothing at all rather
//! than something untrue about where a control is.
//!
//! No location is stamped in this file. Every one of them is a `const` written
//! beside the code that really defines the thing, draws it, tests a point
//! against it, or acts on it, so somebody following a report to change how a
//! button looks arrives at the painter that draws it rather than back at this
//! description of it.
//!
//! One thing here is not a rectangle. A history graph's ink is the columns under
//! its own curve, and a single box over the frame would claim a screenful of
//! near-black as part of the curve, so the curve is reported as the boxes the
//! shared chart really drew its readings through.

use crate::app::{
    App, Arrangement, ColumnChoice, MenuItem, ProcessMetric, StallColumn, StorageColumn, TimeWindow,
};
use crate::format;
use crate::geom::Rect;
use crate::layout::{self, Page};
use crate::locale;
use crate::paint::{self, DASH};
use crate::theme;
use seeddesk_app_drawing::widget::{Hierarchy, SceneRect, WidgetInspectionPayload, WidgetSource};
use seeddesk_app_services::regional;
use seeddesk_app_ui::combobox;
use seeddesk_app_widgets::chart::readout::ReadoutBox;
use seeddesk_app_widgets::chart::{self, series};
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::menu;
use seeddesk_app_widgets::outline::Branch;
use seeddesk_app_widgets::table::{self, Part};
use seeddesk_app_widgets::tabs::Described;

const BUTTON_DRAW: WidgetSource = seeddesk_app_widgets::controls::BUTTON_DRAW;
const BUTTON_SOURCES: [WidgetSource; 3] = [BUTTON_DRAW, App::HIT_TEST, App::PRESS_ACTION];
const MACHINE_CHOOSER_SOURCES: [WidgetSource; 4] = [
    layout::FRAME_DEFINITION,
    paint::MACHINE_CHOOSER_DRAW,
    App::HIT_TEST,
    App::PRESS_ACTION,
];

/// Caps curve inspection spans at 256 for the schema limit; the shared chart merges adjacent
/// columns on wide screens while still covering every filled pixel.
const MAX_CURVE_SPANS: usize = 256;

/// Everything that stands in the window, laid out once: one answer reads it at
/// one place, and an inventory at every place it probes.
struct Scene {
    laid: layout::Laid,
    menu: Option<layout::ProcessMenu>,
    columns: Option<layout::ColumnMenu>,
    adding: Option<layout::AddMachineDialog>,
    machines: Option<combobox::List>,
    disks: Option<combobox::List>,
    /// The breakdown over the graphs, pinned or under the pointer.
    legend: Option<ReadoutBox>,
}

impl Scene {
    fn new(app: &App) -> Self {
        let laid = layout::laid(app);
        // A question stands in front of everything else there is.
        let unasked = app.question.is_none();
        let adding = unasked.then(|| layout::add_machine(app)).flatten();
        let machines = (unasked && adding.is_none() && app.machine_chooser.is_open())
            .then(|| layout::machine_list(app));
        let on_graphs = laid.performance().filter(|_| unasked);
        Self {
            menu: unasked.then(|| layout::process_menu(app)).flatten(),
            columns: unasked.then(|| layout::column_menu(app)).flatten(),
            disks: on_graphs
                .filter(|_| app.disk_chooser.is_open())
                .map(|_| layout::disk_list(app)),
            legend: on_graphs.and_then(|page| {
                let selection = app.shown_history_selection_on(page)?;
                layout::process_legend_on(app, page, selection)
            }),
            laid,
            adding,
            machines,
        }
    }
}

/// How much is said about a history graph.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Charts {
    /// Its axes, its curve and the reading nearest the place asked about.
    Whole,
    /// That it is there: the curve is left unread.
    Outline,
}

pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    payload_on(app, &Scene::new(app), Charts::Whole, x, y)
}

fn payload_on(
    app: &App,
    scene: &Scene,
    charts: Charts,
    x: f64,
    y: f64,
) -> Option<WidgetInspectionPayload> {
    let window = Rect::new(0, 0, app.width, app.height);
    if !x.is_finite() || !y.is_finite() || !window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        crate::locale::text("Task Manager window"),
        "window",
        false,
        window,
        &[layout::FRAME_DEFINITION, paint::WINDOW_DRAW],
    );

    if app.question.is_some() {
        question(app, &mut nodes, x, y);
        return nodes.finish(x, y);
    }
    if let Some(dialog) = &scene.adding {
        add_machine(app, dialog, &mut nodes, x, y);
        return nodes.finish(x, y);
    }
    if machine_list(app, scene.machines.as_ref(), &mut nodes, x, y) {
        return nodes.finish(x, y);
    }
    if let Some(menu) = scene.menu.as_ref().filter(|menu| menu.holds(x, y)) {
        process_menu(app, menu, &mut nodes, x, y);
        return nodes.finish(x, y);
    }

    if let Some(menu) = scene
        .columns
        .as_ref()
        .filter(|menu| menu.placed.holds(x, y))
    {
        menu::inspect(
            &mut nodes,
            &menu.placed,
            &menu.rows,
            locale::text("Columns of the process list"),
            x,
            y,
            &[layout::COLUMN_MENU_DEFINITION, paint::COLUMN_MENU_DRAW],
            |_| vec![paint::COLUMN_MENU_DRAW, App::HIT_TEST, App::PRESS_ACTION],
        );
        return nodes.finish(x, y);
    }

    let frame = &scene.laid.frame;
    if frame.machine_chooser.holds(x, y) {
        nodes.push_rect(
            machine_chooser_label(app),
            "combobox",
            true,
            frame.machine_chooser,
            &MACHINE_CHOOSER_SOURCES,
        );
    } else if frame.marker.holds(x, y) {
        if let Some(marker) = app.remote_marker() {
            let (role, interactive, sources): (&str, bool, &[WidgetSource]) = if marker.pressable()
            {
                ("button", true, &MACHINE_CHOOSER_SOURCES)
            } else {
                ("text", false, &MACHINE_CHOOSER_SOURCES[..2])
            };
            nodes.push_rect(marker.label(), role, interactive, frame.marker, sources);
        }
    } else if frame.freeze.holds(x, y) {
        nodes.push_rect(
            layout::freeze_label(app.is_frozen()),
            "button",
            true,
            frame.freeze,
            &[
                layout::FRAME_DEFINITION,
                paint::FREEZE_DRAW,
                App::HIT_TEST,
                App::PRESS_ACTION,
            ],
        );
    } else if frame.tabs.holds(x, y) {
        tabs(app, frame, &mut nodes, x, y);
    } else if frame.status.holds(x, y) {
        paint::status(app, frame.status).inspect(
            &mut nodes,
            x,
            y,
            &[layout::FRAME_DEFINITION, paint::STATUS_DEFINITION],
        );
    } else if frame.body.holds(x, y) {
        match &scene.laid.page {
            Page::Processes(page) => processes(app, page, &mut nodes, x, y),
            Page::Performance(page) => {
                if !performance(app, scene, page, charts, &mut nodes, x, y) {
                    // The page scrolls under the tabs and the status bar:
                    // only the part of each box in sight is said to be there.
                    let mut answer = nodes.finish(x, y)?;
                    within(&mut answer, frame.body);
                    return Some(answer);
                }
            }
            Page::Stalls(page) => stalls(app, page, &mut nodes, x, y),
        }
    }
    nodes.finish(x, y)
}

/// Cut every region but the window's own down to `area`.
fn within(answer: &mut WidgetInspectionPayload, area: Rect) {
    let area = SceneRect::from_device(area, 1);
    for node in answer.nodes.iter_mut().skip(1) {
        node.region.spans.retain_mut(|span| {
            let piece = &mut span.rectangle;
            let left = piece.x.max(area.x);
            let top = piece.y.max(area.y);
            let right = (piece.x + piece.width).min(area.x + area.width);
            let bottom = (piece.y + piece.height).min(area.y + area.height);
            *piece = SceneRect {
                x: left,
                y: top,
                width: (right - left).max(0),
                height: (bottom - top).max(0),
            };
            piece.width > 0 && piece.height > 0
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn inspect_report_table(
    nodes: &mut Hierarchy,
    (x, y): (f64, f64),
    frame: Rect,
    group_label: String,
    (title_rect, title_label): (Rect, &str),
    (note_rect, note_label): (Rect, &str),
    table_layout: &table::Table,
    columns: &[table::Column<'static>],
    words: &table::Described<'_>,
    empty_label: Option<&str>,
    def_source: WidgetSource,
    draw_source: WidgetSource,
    selectable: bool,
    extra: impl FnOnce(&mut Hierarchy) -> bool,
    row_cell: impl Fn(usize, usize) -> Option<String>,
) {
    nodes.push_rect(
        group_label,
        "group",
        false,
        frame,
        &[def_source, draw_source],
    );
    if title_rect.holds(x, y) {
        nodes.push_rect(title_label, "text", false, title_rect, &[draw_source]);
        return;
    }
    if note_rect.holds(x, y) {
        nodes.push_rect(note_label, "note", false, note_rect, &[draw_source]);
        return;
    }
    if extra(nodes) {
        return;
    }
    let Some(Part::Row(index)) = table_layout.inspect(nodes, columns, None, words, x, y) else {
        if let Some(empty) = empty_label.filter(|_| table_layout.body.holds(x, y)) {
            nodes.push_rect(empty, "text", false, table_layout.body, &[draw_source]);
        }
        return;
    };
    let Some(first) = row_cell(index, 0) else {
        return;
    };
    let row = table_layout.row(index);
    let row_sources = [draw_source, App::HIT_TEST, App::PRESS_ACTION];
    nodes.push_rect(
        first,
        "list-item",
        selectable,
        row,
        &row_sources[..if selectable { 3 } else { 1 }],
    );
    table_layout.inspect_cell(
        nodes,
        columns,
        row,
        x,
        |column| row_cell(index, column).unwrap_or_default(),
        &[draw_source],
    );
}

fn inspect_chooser_list(
    list: Option<&combobox::List>,
    nodes: &mut Hierarchy,
    (x, y): (f64, f64),
    menu_label: &str,
    sources: (WidgetSource, WidgetSource),
    option_label: impl FnOnce(usize) -> Option<String>,
) -> bool {
    let Some(list) = list else {
        return false;
    };
    let (def_source, draw_source) = sources;
    let frame = Rect::from(list.frame);
    if !frame.holds(x, y) {
        return false;
    }
    nodes.push_rect(menu_label, "menu", false, frame, &[def_source, draw_source]);
    if let Some((label, row)) = list
        .option_at(x, y)
        .and_then(|option| Some((option_label(option)?, list.option(option)?)))
    {
        nodes.push_rect(
            label,
            "menuitem",
            true,
            Rect::from(row),
            &[draw_source, App::HIT_TEST, App::PRESS_ACTION],
        );
    }
    true
}

fn stalls(app: &App, table: &layout::Stalls, nodes: &mut Hierarchy, x: f64, y: f64) {
    for (area, label) in [
        (table.copy, "Copy diagnosis"),
        (table.jump, "Jump to process"),
        (table.clear, "Clear stalls"),
    ] {
        if area.holds(x, y) {
            nodes.push_rect(locale::text(label), "button", true, area, &BUTTON_SOURCES);
            return;
        }
    }
    let count = regional::integer(app.stall_findings.len());
    let rows = locale::msg1("{count} frame-stall findings", "count", &count);
    let words = table::Described {
        headings: locale::text("Frame stall columns"),
        scrollbar: locale::text("Frame stall scrollbar"),
        scroll: Some(App::SCROLL_ACTION),
        ..table::Described::new(locale::text("Frame stall findings"), &rows)
    };
    inspect_report_table(
        nodes,
        (x, y),
        table.frame,
        locale::msg1("Frame stalls ({count} findings)", "count", &count),
        (table.title, locale::text("SeedDesk component frame stalls")),
        (table.note, paint::stalls_note(app)),
        &table.table,
        &layout::stall_columns(),
        &words,
        app.stall_findings
            .is_empty()
            .then(|| locale::text("Nothing has missed a measured refresh deadline.")),
        layout::STALLS_DEFINITION,
        paint::STALLS_DRAW,
        true,
        |_| false,
        |index, column| {
            let finding = app.stall_findings.get(index)?;
            let column = *StallColumn::ALL.get(column)?;
            Some(paint::stall_row_text(&app.time_zone, column, finding))
        },
    );
}

fn tabs(app: &App, frame: &layout::Frame, nodes: &mut Hierarchy, x: f64, y: f64) {
    let words = Described {
        list: crate::locale::text("Tabs"),
        new_tab: "",
        empty: None,
        placed: layout::FRAME_DEFINITION,
        select: App::PRESS_ACTION,
        close: None,
        open: None,
    };
    frame.tabs.inspect(nodes, &app.tab_strip(), &words, x, y);
}

fn processes(app: &App, page: &layout::Processes, nodes: &mut Hierarchy, x: f64, y: f64) {
    if page.toolbar.holds(x, y) {
        nodes.push_rect(
            crate::locale::text("Toolbar"),
            "toolbar",
            false,
            page.toolbar,
            &[layout::PROCESSES_DEFINITION, paint::PROCESSES_DRAW],
        );
        if let Some((arrangement, area)) = Arrangement::ALL
            .iter()
            .zip(&page.arrangements)
            .find(|(_, area)| area.holds(x, y))
        {
            nodes.push_rect(
                arrangement.label(),
                choice::ROLE,
                true,
                *area,
                &[
                    layout::PROCESSES_DEFINITION,
                    choice::DRAW,
                    App::HIT_TEST,
                    App::PRESS_ACTION,
                ],
            );
        } else if page.filter.holds(x, y) {
            let label = if app.filter.is_empty() {
                locale::text("Filter").to_owned()
            } else {
                locale::bounded(
                    app.filter.text(),
                    "Filter: {query}",
                    "query",
                    "Process filter:",
                )
            };
            nodes.push_rect(
                label,
                "text-field",
                true,
                page.filter,
                &[paint::FILTER_DRAW, App::HIT_TEST, App::TYPING_ACTION],
            );
        } else if page.summary.holds(x, y) {
            nodes.push_rect(
                paint::summary(app),
                "text",
                false,
                page.summary,
                &[paint::PROCESSES_DRAW],
            );
        }
        return;
    }

    if page.table.area.holds(x, y) {
        process_table(app, page, nodes, x, y);
        return;
    }

    if page.detail.holds(x, y) {
        nodes.push_rect(
            paint::detail(app),
            "text",
            false,
            page.detail,
            &[paint::PROCESSES_DRAW],
        );
    } else if page.find_window.holds(x, y) {
        nodes.push_rect(
            locale::text("Find window…"),
            "button",
            true,
            page.find_window,
            &BUTTON_SOURCES,
        );
    } else if page.end_task.holds(x, y) {
        nodes.push_rect(
            locale::text("End task"),
            "button",
            true,
            page.end_task,
            &BUTTON_SOURCES,
        );
    }
}

fn process_table(app: &App, page: &layout::Processes, nodes: &mut Hierarchy, x: f64, y: f64) {
    let rows = crate::locale::message(
        "{count} rows",
        &[("count", &regional::integer(app.view.len()))],
    );
    let words = table::Described {
        placed: &[layout::PROCESSES_DEFINITION, paint::PROCESSES_DRAW],
        sort: Some(App::PRESS_ACTION),
        resize: Some(App::PRESS_ACTION),
        scroll: Some(App::SCROLL_ACTION),
        ..table::Described::new(crate::locale::text("Process list"), &rows)
    };
    let columns = app.process_columns();
    let sorted = app.sort.sorted(&app.columns);
    let Some(Part::Row(index)) = page.table.inspect(nodes, &columns, sorted, &words, x, y) else {
        if let Some(words) = paint::nothing_matches(app).filter(|_| page.table.body.holds(x, y)) {
            nodes.push_rect(words, "text", false, page.table.body, &[paint::ROWS_DRAW]);
        }
        return;
    };
    let Some(row) = app.view.get(index) else {
        return;
    };
    let area = page.table.row(index);
    let shape = app.shapes.get(index).copied();
    // An app's own row is not the process heading it, and does not give that
    // one's number.
    let mut label = if let Some(about) = shape.and_then(|shape| shape.app) {
        let count = about.processes as u64;
        locale::bounded_with(
            &row.process.name,
            || {
                locale::plural(
                    "{name}, an app of {count} processes, whose figures it adds up",
                    count,
                    &[
                        ("name", &row.process.name),
                        ("count", &format::thousands(count)),
                    ],
                )
            },
            || {
                locale::plural(
                    "{count} processes",
                    count,
                    &[("count", &format::thousands(count))],
                )
            },
        )
    } else {
        format!("{} ({})", row.process.name, row.process.pid)
    };
    if let Some(note) = shape
        .filter(|shape| shape.app.is_none())
        .and_then(paint::count_note)
    {
        label = crate::locale::message(
            "{row}, {hidden} more under it, whose figures it adds up",
            &[("row", &label), ("hidden", &note)],
        );
    }
    if let Some(cores) = paint::cores_note(row) {
        label = if row.dedicated_core_count.is_some() {
            format!("{label}, {cores}")
        } else {
            crate::locale::message("{row}, on dedicated cores", &[("row", &label)])
        };
    }
    nodes.push_rect(
        label,
        "list-item",
        true,
        area,
        &[paint::ROWS_DRAW, App::HIT_TEST, App::PRESS_ACTION],
    );
    if let (Some(shape), Some(arrow)) = (
        shape.filter(|shape| shape.branch.has_children()),
        layout::disclosure(app, &page.table, index),
    ) {
        if arrow.holds(x, y) {
            nodes.push_rect(
                if shape.branch == Branch::Open {
                    crate::locale::text("Hide the processes under it")
                } else {
                    crate::locale::text("Show the processes under it")
                },
                "button",
                true,
                arrow,
                &[paint::ROWS_DRAW, App::HIT_TEST, App::PRESS_ACTION],
            );
            return;
        }
    }
    page.table.inspect_cell(
        nodes,
        &columns,
        area,
        x,
        |column| {
            app.columns
                .get(column)
                .map(|column| paint::row_text(app, *column, index))
                .unwrap_or_default()
        },
        &[paint::ROWS_DRAW],
    );
}

/// Answers whether what answered floats over the page, which is not cut to
/// the page's viewport.
fn performance(
    app: &App,
    scene: &Scene,
    page: &layout::Performance,
    charts: Charts,
    nodes: &mut Hierarchy,
    x: f64,
    y: f64,
) -> bool {
    if inspect_chooser_list(
        scene.disks.as_ref(),
        nodes,
        (x, y),
        locale::text("Disks to draw"),
        (layout::DISK_LIST_DEFINITION, paint::DISK_LIST_DRAW),
        |option| Some(disk_option_description(app, option)),
    ) {
        return true;
    }
    // The breakdown is painted above the page and, until it is pinned, depends on the real pointer;
    // test it before graphs so covered pixels are not misattributed.
    if let Some(legend) = &scene.legend {
        if legend.inspect(nodes, x, y, paint::PROCESS_LEGEND_DEFINITION) {
            return true;
        }
    }

    performance_page(app, page, charts, nodes, x, y);
    false
}

fn performance_page(
    app: &App,
    page: &layout::Performance,
    charts: Charts,
    nodes: &mut Hierarchy,
    x: f64,
    y: f64,
) {
    if page.toolbar.holds(x, y) {
        nodes.push_rect(
            locale::text("Toolbar"),
            "toolbar",
            false,
            page.toolbar,
            &[layout::PERFORMANCE_DEFINITION, paint::TIME_WINDOW_DRAW],
        );
        if let Some((window, area)) = TimeWindow::ALL
            .iter()
            .zip(&page.time_windows)
            .find(|(_, area)| area.holds(x, y))
        {
            nodes.push_rect(
                window.label(),
                choice::ROLE,
                true,
                *area,
                &[
                    layout::PERFORMANCE_DEFINITION,
                    choice::DRAW,
                    App::HIT_TEST,
                    App::PRESS_ACTION,
                ],
            );
        } else if page.time_window_label.holds(x, y) {
            nodes.push_rect(
                locale::text(layout::TIME_WINDOW_LABEL),
                "text",
                false,
                page.time_window_label,
                &[paint::TIME_WINDOW_DRAW],
            );
        }
        return;
    }
    if page.bar.is_shown() && page.bar.track.holds(x, y) {
        nodes.push_rect(
            locale::text("Performance page scrollbar"),
            "scrollbar",
            true,
            page.bar.track,
            &[
                seeddesk_app_widgets::scrollbar::DRAW,
                layout::PERFORMANCE_DEFINITION,
                App::HIT_TEST,
                App::SCROLL_ACTION,
            ],
        );
        return;
    }
    if !page.sees(x, y) {
        return;
    }
    let panels = [
        (
            locale::text("Processor"),
            &page.cpu,
            app.reading.machine.cpu_load,
            ProcessMetric::Cpu,
        ),
        (
            locale::text("Physical memory"),
            &page.memory,
            app.memory_fraction(),
            ProcessMetric::Memory,
        ),
        (
            locale::text("GPU"),
            &page.gpu,
            app.reading.machine.graphics.load,
            ProcessMetric::Gpu,
        ),
        (
            locale::text("VRAM"),
            &page.vram,
            app.vram_fraction(),
            ProcessMetric::Vram,
        ),
    ];
    for (title, panel, fraction, metric) in panels {
        let band = panel.band();
        if !band.holds(x, y) {
            continue;
        }
        nodes.push_rect(
            title,
            "group",
            false,
            band,
            &[layout::PERFORMANCE_DEFINITION, paint::METER_PANEL_DRAW],
        );
        let reading = fraction.map_or_else(|| DASH.to_owned(), format::percent);
        if panel.bar.holds(x, y) {
            nodes.push_rect(
                locale::message(
                    "{title} meter: {reading}",
                    &[("title", title), ("reading", &reading)],
                ),
                "meter",
                false,
                panel.bar,
                &[paint::METER_DRAW],
            );
        } else if panel.readout.holds(x, y) {
            nodes.push_rect(
                reading,
                "text",
                false,
                panel.readout,
                &[paint::METER_PANEL_DRAW],
            );
        } else if in_cores(page, x, y) {
            // Per-core meters sit inside the CPU panel column when space allows (never in memory),
            // so report them under that panel.
            cores(app, page, nodes, x, y);
        } else if panel.graph.holds(x, y) {
            history_graph(
                app,
                charts,
                nodes,
                (x, y),
                panel.graph,
                &locale::msg1("{title} history", "title", title),
                metric,
                &reading,
                &[layout::GRAPH_DEFINITION, App::HISTORY_HIT_TEST],
            );
        } else if panel.title.holds(x, y) {
            nodes.push_rect(
                title,
                "text",
                false,
                panel.title,
                &[paint::METER_PANEL_DRAW],
            );
        }
        return;
    }

    if disk(app, page, charts, nodes, x, y)
        || waiting(app, &page.waiting, charts, nodes, x, y)
        || network(app, &page.network, charts, nodes, x, y)
    {
        return;
    }

    // When the column lacks room, per-core meters sit in a separate band below both panels rather
    // than inside either.
    if in_cores(page, x, y) {
        cores(app, page, nodes, x, y);
        return;
    }

    if page.storage.frame.holds(x, y) {
        storage(app, &page.storage, nodes, x, y);
        return;
    }

    for ((figures, (title, labels)), values) in page
        .figures
        .iter()
        .zip(paint::FIGURE_BOXES)
        .zip(paint::figure_values(app))
    {
        if !figures.frame.holds(x, y) {
            continue;
        }
        nodes.push_rect(
            locale::text(title),
            "group",
            false,
            figures.frame,
            &[layout::PERFORMANCE_DEFINITION, paint::FIGURES_DRAW],
        );
        if figures.body.holds(x, y) {
            for (index, (label, value)) in labels.iter().zip(&values).enumerate() {
                let line = figures.line(index);
                if line.holds(x, y) {
                    nodes.push_rect(
                        format!("{}: {value}", locale::text(label)),
                        "text",
                        false,
                        line,
                        &[paint::FIGURES_DRAW],
                    );
                }
            }
        }
    }
}

fn network(
    app: &App,
    panel: &layout::Meter,
    charts: Charts,
    nodes: &mut Hierarchy,
    x: f64,
    y: f64,
) -> bool {
    let band = panel.band();
    if !band.holds(x, y) {
        return false;
    }
    let network = app.reading.machine.network;
    nodes.push_rect(
        locale::text("Network"),
        "group",
        false,
        band,
        &[layout::PERFORMANCE_DEFINITION, paint::NETWORK_PANEL_DRAW],
    );
    let received = network
        .received_per_second
        .map_or_else(|| DASH.to_owned(), format::rate);
    let sent = network
        .sent_per_second
        .map_or_else(|| DASH.to_owned(), format::rate);
    let scale = paint::network_scale(app);
    let scale_text = format::rate(scale);
    if panel.bar.holds(x, y) {
        nodes.push_rect(
            locale::message(
                "Network activity meter: receive {received}, send {sent}, scale {scale}",
                &[
                    ("received", &received),
                    ("sent", &sent),
                    ("scale", &scale_text),
                ],
            ),
            "meter",
            false,
            panel.bar,
            &[paint::METER_DRAW, paint::NETWORK_PANEL_DRAW],
        );
    } else if panel.readout.holds(x, y) {
        let (receive_area, send_area) = panel.readout.split_top(panel.readout.height / 2);
        let (label, area) = if receive_area.holds(x, y) {
            (
                locale::msg1("Receive: {received}", "received", &received),
                receive_area,
            )
        } else {
            (locale::msg1("Send: {sent}", "sent", &sent), send_area)
        };
        nodes.push_rect(label, "text", false, area, &[paint::NETWORK_PANEL_DRAW]);
    } else if panel.graph.holds(x, y) {
        let chart = layout::history_chart(app, panel.graph, scale as f64);
        chart.inspect(
            nodes,
            x,
            y,
            &locale::message(
                "Network traffic history: receive {received}, send {sent}, scale {scale}",
                &[
                    ("received", &received),
                    ("sent", &sent),
                    ("scale", &scale_text),
                ],
            ),
            false,
            &[
                layout::GRAPH_DEFINITION,
                App::HISTORY_HIT_TEST,
                paint::NETWORK_PANEL_DRAW,
            ],
        );
        if charts == Charts::Outline {
            return true;
        }
        let readings = format::thousands(app.history_readings(ProcessMetric::Network) as u64);
        let names = [
            locale::message(
                "Received: {readings} readings, newest {received}",
                &[("readings", &readings), ("received", &received)],
            ),
            locale::message(
                "Sent: {readings} readings, newest {sent}",
                &[("readings", &readings), ("sent", &sent)],
            ),
        ];
        let points = app.network_points(chart.plot.width);
        series::inspect_with(
            &chart,
            nodes,
            (x, y),
            &paint::network_series(&chart, [&names[0], &names[1]], &points),
            MAX_CURVE_SPANS,
            &[paint::NETWORK_SERIES_DEFINITION],
            &|_, rate| Some(format::rate(rate.max(0.0).round() as u64)),
        );
    } else if panel.graph_title.holds(x, y) {
        nodes.push_rect(
            paint::network_caption(app, scale, panel.graph_title.width),
            "text",
            false,
            panel.graph_title,
            &[paint::NETWORK_PANEL_DRAW],
        );
    } else if panel.title.holds(x, y) {
        nodes.push_rect(
            locale::text("Network"),
            "text",
            false,
            panel.title,
            &[paint::NETWORK_PANEL_DRAW],
        );
    }
    true
}

fn disk_option_description(app: &App, option: usize) -> String {
    let label = app.disk_option_label(option);
    match paint::disk_option_figure(app, option) {
        Some(busy) => locale::bounded_with(
            &label,
            || locale::message("{name}, busy {busy}", &[("name", &label), ("busy", &busy)]),
            || locale::msg1("Busy {busy}.", "busy", &busy),
        ),
        None => label,
    }
}

pub fn disk_chooser_label(app: &App) -> String {
    locale::bounded(
        &app.disk_chooser_text(),
        "Disk shown: {name}",
        "name",
        "Selected disk:",
    )
}

fn disk(
    app: &App,
    page: &layout::Performance,
    charts: Charts,
    nodes: &mut Hierarchy,
    x: f64,
    y: f64,
) -> bool {
    let panel = &page.disk;
    let band = panel.band();
    if !band.holds(x, y) {
        return false;
    }
    nodes.push_rect(
        locale::text(paint::DISK_TITLE),
        "group",
        false,
        band,
        &[layout::PERFORMANCE_DEFINITION, paint::DISK_PANEL_DRAW],
    );
    let shown = app.shown_disk();
    let reading = paint::disk_reading(shown);
    if page.disk_chooser.holds(x, y) {
        nodes.push_rect(
            disk_chooser_label(app),
            "combobox",
            true,
            page.disk_chooser,
            &[
                layout::PERFORMANCE_DEFINITION,
                paint::DISK_CHOOSER_DRAW,
                App::HIT_TEST,
                App::PRESS_ACTION,
            ],
        );
    } else if panel.bar.holds(x, y) {
        nodes.push_rect(
            locale::msg1("Disk busy time meter: {reading}", "reading", &reading),
            "meter",
            false,
            panel.bar,
            &[paint::METER_DRAW, paint::DISK_PANEL_DRAW],
        );
    } else if panel.readout.holds(x, y) {
        let (figure, lines) = paint::disk_readout(app, panel.readout);
        let (read, write) = paint::disk_rates(shown);
        let (label, area) = match lines.as_slice() {
            [both] if both.holds(x, y) => (format!("{read} \u{b7} {write}"), *both),
            [first, _] if first.holds(x, y) => (read, *first),
            [_, second] if second.holds(x, y) => (write, *second),
            _ => (reading, figure),
        };
        nodes.push_rect(label, "text", false, area, &[paint::DISK_PANEL_DRAW]);
    } else if panel.graph.holds(x, y) {
        let name = shown.map_or_else(String::new, |disk| {
            app.reading.machine.disk_number(&disk.name).map_or_else(
                || disk.name.clone(),
                |number| locale::msg1("Disk {number}", "number", &number.to_string()),
            )
        });
        history_graph(
            app,
            charts,
            nodes,
            (x, y),
            panel.graph,
            &locale::bounded(
                &name,
                "Busy time history of {name}",
                "name",
                "Disk busy-time history.",
            ),
            ProcessMetric::Disk,
            &reading,
            &[
                layout::GRAPH_DEFINITION,
                App::HISTORY_HIT_TEST,
                paint::DISK_PANEL_DRAW,
            ],
        );
    } else if panel.graph_title.holds(x, y) {
        nodes.push_rect(
            paint::disk_caption(app),
            "text",
            false,
            panel.graph_title,
            &[paint::DISK_PANEL_DRAW],
        );
    } else if panel.title.holds(x, y) {
        nodes.push_rect(
            locale::text(paint::DISK_TITLE),
            "text",
            false,
            panel.title,
            &[paint::DISK_PANEL_DRAW],
        );
    }
    true
}

fn waiting(
    app: &App,
    panel: &layout::Meter,
    charts: Charts,
    nodes: &mut Hierarchy,
    x: f64,
    y: f64,
) -> bool {
    let band = panel.band();
    if !band.holds(x, y) {
        return false;
    }
    let pressure = app.reading.machine.io_pressure;
    let title = locale::text(paint::WAITING_TITLES[0]);
    nodes.push_rect(
        title,
        "group",
        false,
        band,
        &[layout::PERFORMANCE_DEFINITION, paint::WAITING_PANEL_DRAW],
    );
    let explained = waiting_explained(pressure);
    let reading = paint::waiting_reading(pressure);
    if panel.bar.holds(x, y) {
        nodes.push_rect(
            locale::message(
                "{title} meter: {value}",
                &[("title", title), ("value", &reading)],
            ),
            "meter",
            false,
            panel.bar,
            &[paint::METER_DRAW, paint::WAITING_PANEL_DRAW],
        );
    } else if panel.readout.holds(x, y) {
        nodes.push_rect(
            explained,
            "text",
            false,
            panel.readout,
            &[paint::WAITING_PANEL_DRAW],
        );
    } else if panel.graph.holds(x, y) {
        history_graph(
            app,
            charts,
            nodes,
            (x, y),
            panel.graph,
            locale::text("History of time everything waited on disks"),
            ProcessMetric::DiskWait,
            &reading,
            &[
                layout::GRAPH_DEFINITION,
                App::HISTORY_HIT_TEST,
                paint::WAITING_PANEL_DRAW,
            ],
        );
    } else if panel.title.holds(x, y) {
        nodes.push_rect(
            explained,
            "text",
            false,
            panel.title,
            &[paint::WAITING_PANEL_DRAW],
        );
    }
    true
}

pub fn waiting_explained(pressure: Option<f64>) -> String {
    match pressure {
        Some(share) => locale::message(
            "Everything waited on disks {percent} of the last 10 seconds (kernel I/O pressure, full avg10)",
            &[("percent", &format::percent(share))],
        ),
        None => locale::text(
            "Time everything waited on disks is not reported by this system (no kernel I/O pressure)",
        )
        .to_owned(),
    }
}

fn storage(app: &App, table: &layout::StorageTable, nodes: &mut Hierarchy, x: f64, y: f64) {
    let drives = app.reading.machine.solid_state_drives.as_deref();
    let rows = regional::integer(drives.map_or(0, <[crate::storage::SolidStateDrive]>::len));
    let rows_said = locale::msg1("{rows} built-in solid-state drives", "rows", &rows);
    let words = table::Described {
        headings: locale::text("Storage lifetime columns"),
        scrollbar: locale::text("Storage lifetime scrollbar"),
        scroll: Some(App::SCROLL_ACTION),
        ..table::Described::new(locale::text("Storage lifetime drives"), &rows_said)
    };
    let empty = match drives {
        None => Some(locale::text(
            "Storage lifetime data is not available from this machine.",
        )),
        Some([]) => Some(locale::text(
            "No built-in solid-state drives were reported.",
        )),
        Some(_) => None,
    };
    inspect_report_table(
        nodes,
        (x, y),
        table.frame,
        locale::msg1("Storage lifetime ({rows} built-in SSDs)", "rows", &rows),
        (table.title, locale::text("Storage lifetime")),
        (table.note, paint::storage_note()),
        &table.table,
        &table.columns,
        &words,
        empty,
        layout::PERFORMANCE_DEFINITION,
        paint::STORAGE_DRAW,
        false,
        |nodes| {
            if !table.freshness.holds(x, y) {
                return false;
            }
            for (area, words) in paint::storage_freshness(app, table.freshness) {
                for (piece, words) in status_pieces(app, area, &words) {
                    if piece.holds(x, y) {
                        nodes.push_rect(words, "note", false, piece, &[paint::STORAGE_DRAW]);
                    }
                }
            }
            true
        },
        |index, column| {
            let drive = drives?.get(index)?;
            let column = *StorageColumn::ALL.get(column)?;
            Some(paint::storage_cell_text(
                column,
                paint::drive_number(app, drive),
                drive,
            ))
        },
    );
}

/// Splits a status line at word boundaries into MAX_LABEL_CHARS-sized pieces with proportional
/// rects so long lines remain inspectable across window widths.
fn status_pieces(app: &App, area: Rect, line: &str) -> Vec<(Rect, String)> {
    const MOST: usize = seeddesk_app_drawing::widget::MAX_LABEL_CHARS;
    if line.chars().count() <= MOST {
        return vec![(area, line.to_owned())];
    }
    let mut pieces: Vec<String> = Vec::new();
    for word in line.split(' ') {
        let characters: Vec<char> = word.chars().collect();
        for part in characters.chunks(MOST) {
            let part: String = part.iter().collect();
            match pieces.last_mut() {
                Some(piece) if piece.chars().count() + 1 + part.chars().count() <= MOST => {
                    piece.push(' ');
                    piece.push_str(&part);
                }
                _ => pieces.push(part),
            }
        }
    }
    let size = theme::small_text_size();
    let mut painted = String::new();
    let starts: Vec<i32> = pieces
        .iter()
        .enumerate()
        .map(|(index, piece)| {
            if index > 0 {
                painted.push(' ');
            }
            let start = if index == 0 {
                area.x
            } else {
                area.x + app.text.measure(&painted, size)
            };
            painted.push_str(piece);
            start
        })
        .collect();
    pieces
        .into_iter()
        .enumerate()
        .map(|(index, piece)| {
            let left = starts[index].min(area.right());
            let right = starts
                .get(index + 1)
                .map_or(area.right(), |next| (*next).min(area.right()));
            (
                Rect::new(left, area.y, (right - left).max(0), area.height),
                piece,
            )
        })
        .collect()
}

fn in_cores(page: &layout::Performance, x: f64, y: f64) -> bool {
    page.cores.holds(x, y) || page.cores_title.holds(x, y)
}

fn cores(app: &App, page: &layout::Performance, nodes: &mut Hierarchy, x: f64, y: f64) {
    let band = Rect::new(
        page.cores_title.x,
        page.cores_title.y,
        page.cores_title.width,
        page.cores.bottom() - page.cores_title.y,
    );
    nodes.push_rect(
        locale::msg1(
            "Each processor ({count})",
            "count",
            &regional::integer(page.core_cells.len()),
        ),
        "group",
        false,
        band,
        &[layout::PERFORMANCE_DEFINITION, paint::PERFORMANCE_DRAW],
    );
    // A window too small for one cell per processor stacks them, so the one
    // reported is the one on top: the last the painter drew.
    let found = page
        .core_cells
        .iter()
        .enumerate()
        .rev()
        .find(|(_, cell)| cell.holds(x, y));
    if let Some((index, cell)) = found {
        let load = app
            .reading
            .machine
            .core_load
            .get(index)
            .copied()
            .flatten()
            .map_or_else(|| DASH.to_owned(), format::percent);
        nodes.push_rect(
            locale::message(
                "Processor {number}: {load}",
                &[
                    ("number", &app.reading.machine.core_id(index).to_string()),
                    ("load", &load),
                ],
            ),
            "meter",
            false,
            *cell,
            &[paint::CORE_METER_DRAW],
        );
    }
}

pub fn machine_chooser_label(app: &App) -> String {
    locale::msg1("Machine shown: {name}", "name", &app.machine_chooser_text())
}

fn machine_list(
    app: &App,
    list: Option<&combobox::List>,
    nodes: &mut Hierarchy,
    x: f64,
    y: f64,
) -> bool {
    inspect_chooser_list(
        list,
        nodes,
        (x, y),
        locale::text("Machines to show"),
        (layout::MACHINE_LIST_DEFINITION, paint::MACHINE_LIST_DRAW),
        |option| {
            app.machine_options()
                .get(option)
                .map(App::machine_option_label)
        },
    )
}

fn add_machine(
    app: &App,
    dialog: &layout::AddMachineDialog,
    nodes: &mut Hierarchy,
    x: f64,
    y: f64,
) {
    use seeddesk_app_widgets::dialog as shared;
    let Some(adding) = &app.adding else {
        return;
    };
    let buttons = layout::add_machine_buttons();
    let spec = layout::add_machine_spec(adding, &buttons, dialog.placed.content.height);
    shared::inspect(
        nodes,
        &dialog.placed,
        &spec,
        x,
        y,
        &[layout::ADD_MACHINE_DEFINITION, paint::ADD_MACHINE_DRAW],
        &[paint::ADD_MACHINE_DRAW, App::HIT_TEST, App::PRESS_ACTION],
    );
    if dialog.field.holds(x, y) {
        nodes.push_rect(
            locale::text("Machine's SSH name"),
            "text-field",
            true,
            dialog.field,
            &[layout::ADD_MACHINE_DEFINITION, paint::ADD_MACHINE_DRAW],
        );
    }
    for (row, name) in dialog.suggestions.iter().zip(&adding.suggestions) {
        if row.holds(x, y) {
            nodes.push_rect(
                name,
                "button",
                true,
                *row,
                &[paint::ADD_MACHINE_DRAW, App::HIT_TEST, App::PRESS_ACTION],
            );
        }
    }
}

fn question(app: &App, nodes: &mut Hierarchy, x: f64, y: f64) {
    if let Some(question) = app.laid_out_question() {
        question.inspect(nodes, x, y);
    }
}

fn process_menu(app: &App, menu: &layout::ProcessMenu, nodes: &mut Hierarchy, x: f64, y: f64) {
    let name = app.menu.as_ref().map_or("", |open| open.name.as_str());
    let sources = [layout::PROCESS_MENU_DEFINITION, paint::PROCESS_MENU_DRAW];
    let item_sources =
        |_: &menu::Item<MenuItem>| vec![paint::PROCESS_MENU_DRAW, App::HIT_TEST, App::PRESS_ACTION];
    let (placed, rows, label) = match &menu.cores {
        Some(list) if list.placed.holds(x, y) => (
            &list.placed,
            &list.rows,
            locale::bounded(
                name,
                "Dedicated cores for {name}",
                "name",
                "Dedicated cores for this process.",
            ),
        ),
        _ => (
            &menu.placed,
            &menu.rows,
            locale::bounded(name, "Menu for {name}", "name", "Menu for this process."),
        ),
    };
    menu::inspect(nodes, placed, rows, label, x, y, &sources, item_sources);
}

#[allow(clippy::too_many_arguments)]
fn history_graph(
    app: &App,
    charts: Charts,
    nodes: &mut Hierarchy,
    (x, y): (f64, f64),
    graph: Rect,
    label: &str,
    metric: ProcessMetric,
    reading: &str,
    sources: &[WidgetSource],
) {
    let chart = layout::history_chart(app, graph, 1.0);
    if chart.inspect(nodes, x, y, label, false, sources).is_none() || charts == Charts::Outline {
        return;
    }
    let name = locale::message(
        "{count} readings, newest {reading}",
        &[
            (
                "count",
                &format::thousands(app.history_readings(metric) as u64),
            ),
            ("reading", reading),
        ],
    );
    let points = app.graph_points(metric, chart.plot.width);
    series::inspect_with(
        &chart,
        nodes,
        (x, y),
        &[paint::history_series(&chart, &name, &points)],
        MAX_CURVE_SPANS,
        &[paint::HISTORY_SERIES_DEFINITION],
        &|_, share| Some(format::fine_percent(share)),
    );
}

fn cell_probes(table: &table::Table) -> Vec<Rect> {
    let mut probes = table.probes();
    for index in table.drawn() {
        let row = table.row(index).intersect(table.body);
        probes.extend((0..table.spans.len()).map(|column| table.cell(column, row)));
    }
    probes
}

/// Every line of a breakdown: its rows, and the heading and the total over them.
fn legend_lines(legend: &ReadoutBox) -> Vec<Rect> {
    let mut lines: Vec<Rect> = legend.rows().map(|(line, _)| line).collect();
    if let Some(first) = lines.first().copied() {
        lines.extend([1, 2].map(|up| {
            Rect::new(
                first.x,
                first.y - up * first.height,
                first.width,
                first.height,
            )
        }));
    }
    lines
}

fn probe_all(points: &mut Vec<(f64, f64)>, bounds: Rect, areas: impl IntoIterator<Item = Rect>) {
    for area in areas {
        seeddesk_app_ui::inventory_probe!(points, bounds, area);
    }
}

pub fn inventory(app: &App, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    let scene = Scene::new(app);
    inventory_of(app, &scene, max_nodes, |x, y| {
        payload_on(app, &scene, Charts::Outline, x, y)
    })
}

/// The inventory of `scene`, of which `answer` says what stands at one place.
fn inventory_of(
    app: &App,
    scene: &Scene,
    max_nodes: u32,
    mut answer: impl FnMut(f64, f64) -> Option<WidgetInspectionPayload>,
) -> seeddesk_app_ui::inventory::Inventory {
    use seeddesk_app_ui::{inventory_is_rect as is_rect, inventory_probe as probe};
    let Scene {
        laid,
        menu,
        columns,
        adding,
        machines,
        disks,
        ..
    } = scene;
    let layout = &laid.frame;
    let window = layout.window;
    let mut points = Vec::new();

    if app.question.is_some() {
        let question = app.laid_out_question().expect("question");
        probe_all(
            &mut points,
            window,
            question.placed().expect("placed").areas(),
        );
    } else if let Some(dialog) = adding {
        probe_all(&mut points, window, dialog.placed.areas());
        probe!(&mut points, window, dialog.field);
        probe_all(&mut points, window, dialog.suggestions.iter().copied());
    } else {
        // While a menu stands, a press anywhere else only puts it away, so its
        // choices are the window's only controls.
        if let Some(menu) = menu {
            probe_all(&mut points, window, menu.placed.areas());
            probe_all(
                &mut points,
                window,
                menu.cores.iter().flat_map(|list| list.placed.areas()),
            );
        } else if let Some(menu) = columns {
            probe_all(&mut points, window, menu.placed.areas());
        } else {
            probe!(&mut points, window, window);
            probe_all(
                &mut points,
                window,
                paint::status(app, layout.status).areas(),
            );
            probe_all(&mut points, window, layout.tabs.probes());
            probe!(&mut points, window, layout.machine_chooser);
            probe!(&mut points, window, layout.freeze);
            if !layout.marker.is_empty() {
                probe!(&mut points, window, layout.marker);
            }
            match &laid.page {
                Page::Processes(page) => {
                    probe!(
                        &mut points,
                        window,
                        page.toolbar,
                        page.summary,
                        page.arrangement,
                        page.filter,
                        page.filter_text,
                        page.detail,
                        page.find_window,
                        page.end_task
                    );
                    probe_all(&mut points, window, page.arrangements.iter().copied());
                    probe_all(&mut points, window, cell_probes(&page.table));
                    probe_all(
                        &mut points,
                        window,
                        page.table.drawn().filter_map(|index| {
                            app.shapes
                                .get(index)
                                .is_some_and(|shape| shape.branch.has_children())
                                .then(|| layout::disclosure(app, &page.table, index))
                                .flatten()
                        }),
                    );
                }
                Page::Performance(page) => {
                    if let Some(list) = disks {
                        probe_all(
                            &mut points,
                            window,
                            list.shown().map(|(_, r)| Rect::from(r)),
                        );
                    }
                    probe!(&mut points, window, page.toolbar, page.time_window_label);
                    probe_all(&mut points, window, page.time_windows.iter().copied());
                    if page.bar.is_shown() {
                        probe!(&mut points, window, page.bar.track);
                    }
                    // Only a pinned breakdown stays while the pointer goes to it.
                    if let Some(legend) = app.pinned_history().and(scene.legend.as_ref()) {
                        probe_all(&mut points, page.viewport, legend_lines(legend));
                    }
                    probe!(&mut points, page.viewport, page.disk_chooser);
                    for meter in page.all_meters() {
                        probe!(
                            &mut points,
                            page.viewport,
                            meter.title,
                            meter.bar,
                            meter.readout,
                            meter.graph_title,
                            meter.graph,
                            meter.plot
                        );
                    }
                    probe!(&mut points, page.viewport, page.cores_title, page.cores);
                    probe_all(&mut points, page.viewport, page.core_cells.iter().copied());
                    for figure in &page.figures {
                        probe!(
                            &mut points,
                            page.viewport,
                            figure.frame,
                            figure.title,
                            figure.body
                        );
                        let lines = (figure.body.height / theme::row_height()).max(0) as usize;
                        probe_all(
                            &mut points,
                            page.viewport,
                            (0..lines).map(|i| figure.line(i)),
                        );
                    }
                    let table = &page.storage;
                    probe!(
                        &mut points,
                        page.viewport,
                        table.frame,
                        table.title,
                        table.note
                    );
                    for (area, words) in paint::storage_freshness(app, table.freshness) {
                        probe_all(
                            &mut points,
                            page.viewport,
                            status_pieces(app, area, &words).into_iter().map(|(p, _)| p),
                        );
                    }
                    probe_all(&mut points, page.viewport, cell_probes(&table.table));
                }
                Page::Stalls(table) => {
                    probe!(
                        &mut points,
                        window,
                        table.frame,
                        table.title,
                        table.note,
                        table.copy,
                        table.jump,
                        table.clear
                    );
                    probe_all(&mut points, window, cell_probes(&table.table));
                }
            }
        }
        if let Some(list) = machines {
            probe_all(
                &mut points,
                window,
                list.shown().map(|(_, row)| Rect::from(row)),
            );
        }
    }

    let chooser = laid
        .performance()
        .filter(|_| app.question.is_none())
        .map(|page| page.disk_chooser.intersect(page.viewport));
    let mut inventory = seeddesk_app_ui::inventory::collect(
        seeddesk_app_drawing::widget::build_id(),
        max_nodes,
        points,
        |x, y| {
            let mut answer = answer(x, y)?;
            // Launch arguments can contain credentials. Whole-window
            // discovery identifies this region without exporting arguments.
            if let Some(page) = laid.processes() {
                let region = seeddesk_app_drawing::widget::WidgetRegion::logical(page.detail);
                for node in &mut answer.nodes {
                    if node.role == "text" && node.region == region {
                        node.label = locale::text("Process launch details").into();
                    }
                }
            }
            Some(answer)
        },
        // A history chart is reported as one thing: the plot and the columns
        // inside it change every second and are no control of their own.
        &[chart::ROLE],
        |node| {
            let mut state = node.interaction();
            if let Some(selected) = layout.tabs.selected(node) {
                state.selected = Some(selected);
            }
            match node.role.as_str() {
                role if role == choice::ROLE => {
                    if let Some(page) = laid.performance() {
                        if let Some((window, _)) = TimeWindow::ALL
                            .iter()
                            .zip(&page.time_windows)
                            .find(|(_, area)| is_rect!(node, **area))
                        {
                            state =
                                seeddesk_app_ui::inventory::Interaction::from(choice::interaction(
                                    *window == app.time_window,
                                    node.interactive,
                                    None,
                                ));
                        }
                    }
                    if let Some(page) = laid.processes() {
                        if let Some((arrangement, _)) = Arrangement::ALL
                            .iter()
                            .zip(&page.arrangements)
                            .find(|(_, area)| is_rect!(node, **area))
                        {
                            state =
                                seeddesk_app_ui::inventory::Interaction::from(choice::interaction(
                                    *arrangement == app.arrangement,
                                    node.interactive,
                                    None,
                                ));
                        }
                    }
                }
                "button" => {
                    if let Some(page) = laid.processes() {
                        for index in page.table.drawn() {
                            if layout::disclosure(app, &page.table, index)
                                .is_some_and(|area| is_rect!(node, area))
                            {
                                state.expanded = app
                                    .shapes
                                    .get(index)
                                    .filter(|shape| shape.branch.has_children())
                                    .map(|shape| shape.branch == Branch::Open);
                            }
                        }
                    }
                }
                "text-field" => {
                    state.focused = Some(match &app.adding {
                        Some(adding) => adding.field.focused(),
                        None => app.filter.focused(),
                    });
                }
                "combobox" => {
                    if is_rect!(node, layout.machine_chooser) {
                        state.expanded = Some(app.machine_chooser.is_open());
                    } else if chooser.is_some_and(|area| is_rect!(node, area)) {
                        state.expanded = Some(app.disk_chooser.is_open());
                    }
                }
                "menu-item" => {
                    for (item, area) in menu.iter().flat_map(layout::ProcessMenu::items) {
                        if let MenuItem::Priority(priority) = item {
                            if is_rect!(node, area) {
                                state.selected = Some(app.menu_priority() == Some(priority));
                            }
                        }
                    }
                    if let Some(menu) = columns {
                        for (row, area) in menu.rows.iter().zip(&menu.placed.rows) {
                            if let Some(ColumnChoice::Toggle(column)) = row.action() {
                                if is_rect!(node, *area) {
                                    state.checked = Some(app.columns.contains(&column));
                                }
                            }
                        }
                    }
                }
                "menuitem" => {
                    for (list, selected) in [
                        (machines.as_ref(), app.selected_machine_option()),
                        (disks.as_ref(), app.selected_disk_option()),
                    ] {
                        if let Some(list) = list {
                            for (option, row) in list.shown() {
                                if is_rect!(node, Rect::from(row)) {
                                    state.selected = Some(option == selected);
                                }
                            }
                        }
                    }
                }
                "list-item" => {
                    if let Some(layout::Stalls { table, .. }) = laid.stalls() {
                        if let Some(index) = table
                            .drawn()
                            .find(|index| is_rect!(node, table.row(*index)))
                        {
                            state.selected = Some(app.selected_stall_index() == Some(index));
                        }
                    }
                    if let Some(page) = laid.processes() {
                        for index in page.table.drawn() {
                            if is_rect!(node, page.table.row(index)) {
                                state.selected =
                                    app.row_id(index).map(|row| app.selected == Some(row));
                            }
                        }
                    }
                }
                _ => {}
            }
            if state.interactive {
                let r = &node.region.spans[0].rectangle;
                if let Some(control) = app.control_on(
                    laid,
                    (f64::from(r.x) + f64::from(r.width) / 2.0) / 1024.0,
                    (f64::from(r.y) + f64::from(r.height) / 2.0) / 1024.0,
                ) {
                    state.enabled(app.enabled(control));
                }
            }
            state
        },
    );
    // Comboboxes report their selection in their label, never as Value::Text: SeedDesk takes text
    // values only from fields and stable labels and rejects the whole window inventory otherwise.
    if chooser.is_some() {
        inventory.bound();
    }
    inventory
}

/// Test guard for SeedDesk's Value::Text contract; any violation makes SeedDesk reject the whole
/// window inventory, breaking Point at... and script recordings.
#[cfg(test)]
pub fn within_the_text_contract(inventory: &seeddesk_app_ui::inventory::Inventory) {
    for node in &inventory.nodes {
        if let Some(seeddesk_app_ui::inventory::Value::Text {
            text,
            complete,
            selection,
        }) = &node.value
        {
            seeddesk_ui::inventory_text::validate(
                &node.role,
                node.control_id.is_some(),
                text,
                *complete,
                selection.map(|selection| (selection.anchor, selection.cursor)),
            )
            .unwrap_or_else(|error| panic!("{} {:?}: {error}", node.role, node.label));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{payload, MAX_CURVE_SPANS};
    use crate::app::{
        App, Arrangement, Column, MenuItem, ProcessMetric as PM, RowId, StorageColumn, Tab,
    };
    use crate::geom::Rect;
    use crate::history::ProcessHistory;
    use crate::layout;
    use crate::record::{HistoricalProcess, Sample};
    use crate::storage::{FreshnessState as FState, SolidStateDrive, StorageFreshness};
    use crate::system::{Process, ProcessReading, State};
    use crate::test_support::{
        centre, click_rect, disk, nvme_drive_smart, right_click, unmeasured_app,
    };
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::package_file as pf;
    use seeddesk_app_drawing::widget::{
        WidgetInspectionPayload as Payload, WidgetNode, WidgetSourcePurpose as P,
    };
    use seeddesk_app_services::localtime::TimeZone;
    use seeddesk_app_ui::inventory::Inventory;
    use seeddesk_app_widgets::chart::readout::ReadoutBox;
    use seeddesk_app_widgets::choice;

    const WSRC: &str = "crates/apps/seeddesk-app-widgets/src/";

    fn app() -> App {
        let mut app = unmeasured_app();
        app.reading.processes = [("firefox", 11_i32, 0.30), ("bash", 7, 0.05)]
            .map(|(name, pid, load)| ProcessReading {
                process: Process {
                    pid,
                    name: name.into(),
                    command: format!("/usr/bin/{name} --serve"),
                    state: State::Sleeping,
                    started_at: Some(1_755_338_400),
                    threads: 4,
                    memory: 64 << 20,
                    user: "seeddesk".into(),
                    ..Process::default()
                },
                load: Some(load),
                ..ProcessReading::default()
            })
            .into();
        app.time_zone = TimeZone::utc();
        app.measured();
        app.rebuild();
        let processes = app
            .reading
            .processes
            .iter()
            .map(|r| {
                let is_ff = r.process.pid == 11;
                HistoricalProcess {
                    pid: r.process.pid,
                    name: r.process.name.as_str().into(),
                    cpu: r.load,
                    memory: r.process.memory,
                    gpu: r.load,
                    vram: Some(r.process.memory / 2),
                    received: Some(if is_ff { 3 << 20 } else { 512 << 10 }),
                    sent: Some(if is_ff { 1 << 20 } else { 0 }),
                    disk_read: None,
                    disk_written: None,
                    disk_waited: None,
                }
            })
            .collect();
        let ph = ProcessHistory {
            total: 2,
            gpu_total: Some(2),
            vram_total: Some(2),
            network_total: Some(2),
            network_unassigned_received: Some(512 << 10),
            network_unassigned_sent: Some(0),
            disk_total: None,
            disk_wait_total: None,
            processes,
        };
        app.recorded_history(vec![Sample {
            taken: crate::record::now_seconds().saturating_sub(7),
            cpu: Some(0.35),
            memory: 0.5,
            gpu: Some(0.35),
            vram: Some(0.25),
            received: Some(4 << 20),
            sent: Some(1 << 20),
            pressure: None,
            disks: Vec::new(),
            processes: Some(ph),
        }]);
        app
    }
    fn drives(n: usize) -> Vec<SolidStateDrive> {
        let mk = |i: usize| {
            let wr = (u64::try_from(i).unwrap_or(0) + 1) * (100 << 30);
            let nm = format!("Example SSD {i}");
            nvme_drive_smart(i, nm, 2_000_000_000_000, wr, 20, 4 * 86_400, 98)
        };
        (0..n).map(mk).collect()
    }
    fn disks() -> App {
        let mut app = app();
        app.tab = Tab::Performance;
        let rw = Some((3 << 20, 1 << 20));
        let mk =
            |(n, b): (&str, f64)| disk(n, format!("Model {n}"), 2_000_000_000_000, false, b, rw);
        let ds = [
            ("nvme0n1", 0.03),
            ("nvme1n1", 0.97),
            ("nvme2n1", 0.0),
            ("sda", 0.11),
        ];
        app.reading.machine.disks = ds.into_iter().map(mk).collect();
        app.reading.machine.io_pressure = Some(0.33);
        let ds: Vec<_> = app
            .reading
            .machine
            .disks
            .iter()
            .map(crate::disks::DiskSample::from)
            .collect();
        let smp = Sample {
            pressure: Some(0.33),
            disks: ds,
            ..Sample::default()
        };
        app.recorded_history(
            (1_000..1_030)
                .map(|taken| Sample {
                    taken,
                    ..smp.clone()
                })
                .collect(),
        );
        app
    }
    fn extra(a: &Payload) {
        assert_app_sources(a, pf!("src/"), true);
        let spans: usize = a.nodes.iter().map(|n| n.region.spans.len()).sum();
        let pos = a
            .nodes
            .iter()
            .flat_map(|n| &n.region.spans)
            .all(|s| s.rectangle.width > 0 && s.rectangle.height > 0);
        assert!(spans <= 4096 && pos);
    }
    fn run(app: &App, p: &[Probe<'_>]) -> Vec<Payload> {
        let out = check_probes(1, p, |x, y| payload(app, x, y));
        out.iter().for_each(extra);
        out
    }
    fn one(app: &App, r: Rect, sp: &str, w: &str, inter: bool) -> Payload {
        run(app, &[(centre(r), sp, w, inter)]).pop().unwrap()
    }
    fn last(p: &Payload) -> &WidgetNode {
        p.nodes.last().unwrap()
    }
    fn inv(app: &App, lim: u32) -> Inventory {
        let i = super::inventory(app, lim);
        assert_inventory(&i, |x, y| payload(app, x, y));
        i
    }
    fn srcs(n: &WidgetNode) -> Vec<(P, String)> {
        n.sources.iter().map(|s| (s.purpose, s.path())).collect()
    }
    fn pt(x: i32, y: i32) -> (f64, f64) {
        (f64::from(x), f64::from(y))
    }
    fn wsrc(f: &str) -> String {
        format!("{WSRC}{f}")
    }
    fn chk_legend(app: &mut App, m: PM, plot: Rect, w: [&str; 3]) -> (Payload, ReadoutBox) {
        app.pointer_moved(f64::from(plot.right() - 1), f64::from(plot.centre_y()));
        let sel = app.hovered_history_selection().unwrap();
        assert_eq!(sel.metric, m);
        let bx = layout::process_legend(app, sel).unwrap();
        let (f, _) = bx.rows().next().unwrap();
        let tot_r = Rect::new(f.x, f.y - f.height, f.width, f.height);
        let a = run(
            app,
            &[
                (centre(tot_r), "", w[0], false),
                (centre(f), "", w[1], false),
            ],
        );
        assert!(a[0].nodes[1].label.starts_with(w[2]));
        (a.into_iter().next().unwrap(), bx)
    }

    #[test]
    fn processes_tabs_controls_menu_tree_question_and_stalls_probes() {
        let mut app = app();
        app.selected = Some(RowId::Process(11));
        app.run_table_command(41);
        assert!(app.columns.contains(&Column::Launched));
        let (pg, fr) = (layout::processes(&app), layout::frame(&app));
        let shown = app.columns.clone();
        let col = |c: Column| shown.iter().position(|x| *x == c).unwrap();
        let mem = pg.table.cell(col(Column::Memory), pg.table.row(0));
        let lch = pg.table.cell(col(Column::Launched), pg.table.row(0));
        let div0 = centre(pg.table.dividers[0]);
        let ps = [
            (centre(mem), "", "Memory: 64 MiB", false),
            (centre(lch), "", "Launch time: 2025-08-16 10:00", false),
            (div0, "!", "Resize Name and PID columns", true),
            (centre(pg.find_window), "", "Find window…", true),
            (centre(pg.end_task), "", "End task", true),
            (centre(pg.filter), "", "Filter", true),
            (centre(pg.detail), "", "/usr/bin/firefox --serve", false),
            (centre(fr.pages()[1].1), "", "Performance", true),
            (centre(fr.status), "", "CPU usage:*", false),
        ];
        let a = run(&app, &ps);
        assert_eq!(
            labels(&a[0])[..3],
            ["Task Manager window", "Process list", "2 rows"]
        );
        assert_eq!(labels(&a[0])[3..5], ["firefox (11)", "Memory: 64 MiB"]);
        assert!(a[0].nodes[3].role == "list-item" && a[0].nodes[3].interactive);
        assert!(a[0].nodes[3].sources.iter().any(|s| s.purpose == P::Action));
        assert_eq!(last(&a[2]).role, "separator");
        let app_rs = pf!("src/app.rs").to_owned();
        let wb = [
            (P::Draw, wsrc("controls.rs")),
            (P::HitTest, app_rs.clone()),
            (P::Action, app_rs),
        ];
        assert_eq!(srcs(last(&a[4])), wb);
        assert!(a[7].nodes[1].label == "Tabs" && a[8].nodes[1].label == "Status bar");

        let i = inv(&app, 128);
        for r in ["button", "tab", "text-field"] {
            let _ = find(&i, r, "");
        }
        assert!(!serde_json::to_string(&i).unwrap().contains("--serve"));
        let _ = find(&i, "", "Process launch details");

        for (c, want) in [
            (Column::Name, "Name (A to Z)"),
            (Column::Name, "Name (Z to A)"),
            (Column::Launched, "Launch time (newest first)"),
        ] {
            app.sort_by(c);
            let h = layout::processes(&app).table.headings[col(c)];
            one(&app, h, "", want, true);
        }

        let mut pm = self::app();
        let (rx, ry) = centre(layout::processes(&pm).table.row(0));
        assert!(right_click(&mut pm, rx, ry));
        for (item, area) in layout::process_menu(&pm).unwrap().items() {
            let inter = !matches!(item, MenuItem::Resume | MenuItem::EndBranch);
            let m = one(&pm, area, "", &item.label(), inter);
            assert!(m.nodes[1].label == "Menu for firefox" && m.nodes[1].role == "menu");
            assert_eq!(last(&m).role, "menu-item");
        }
        let mi = inv(&pm, 128);
        let ch = |lbl| find(&mi, "menu-item", lbl).interaction;
        assert!(ch("Normal priority").selected == Some(true));
        assert!(ch("High priority").selected == Some(false));
        assert!(ch("End task…").supports_press && ch("Pause").supports_press);
        assert!(!ch("Resume").supports_press && !ch("Resume").enabled);
        assert!(!ch("End with everything it started…").enabled);

        let mut cm = self::app();
        let heading = layout::processes(&cm).table.headings[2];
        let (hx, hy) = centre(heading);
        assert!(right_click(&mut cm, hx, hy));
        let menu = layout::column_menu(&cm).unwrap();
        for (row, area) in menu.rows.iter().zip(&menu.placed.rows) {
            if let Some(item) = row.item() {
                let m = one(&cm, *area, "", &item.label, true);
                assert_eq!(m.nodes[1].label, "Columns of the process list");
                assert!(m.nodes[1].role == "menu" && last(&m).role == "menu-item");
            }
        }
        let ci = inv(&cm, 128);
        let ch = |lbl| find(&ci, "menu-item", lbl).interaction;
        assert_eq!(ch("Network").checked, Some(true));
        assert_eq!(ch("GPU").checked, Some(false));
        assert_eq!(ch("Reset columns").checked, None);
        assert!(ch("GPU").enabled && ch("GPU").supports_press);

        let mut t = self::app();
        t.reading.processes[1].process.parent = 11;
        t.rebuild();
        let tr_r = layout::processes(&t).arrangements[Arrangement::Tree.index()];
        assert_eq!(last(&one(&t, tr_r, "", "Tree", true)).role, choice::ROLE);
        t.arrange(Arrangement::Tree);
        let tbl = layout::processes(&t).table;
        let arr = layout::disclosure(&t, &tbl, 0).unwrap();
        let da = one(&t, arr, "", "Hide the processes under it", true);
        assert_eq!(last(&da).role, "button");
        let ti = inv(&t, 128);
        assert!(find(&ti, choice::ROLE, "Tree").interaction.checked == Some(true));
        assert!(find(&ti, choice::ROLE, "List").interaction.checked == Some(false));
        let exp = find(&ti, "button", "Hide the processes under it")
            .interaction
            .expanded;
        assert_eq!(exp, Some(true));
        t.run_table_command(8);
        let d = layout::disclosure(&t, &tbl, 0).unwrap();
        click_rect(&mut t, d);
        let row0 = layout::processes(&t).table.row(0);
        const SUM: &str = "firefox (11), +1 more under it, whose figures it adds up";
        let r0 = one(&t, row0, "", "", false);
        assert!(r0.nodes.iter().any(|n| n.label == SUM));
        t.reading.processes[0].dedicated_cores = true;
        t.rebuild();
        let ded = format!("{SUM}, on dedicated cores");
        let r0 = one(&t, row0, "", "", false);
        assert!(r0.nodes.iter().any(|n| n.label == ded));

        t.reading.processes[0].dedicated_core_count = Some(4);
        t.rebuild();
        let r0 = one(&t, row0, "", "", false);
        let ded = format!("{SUM}, 4 dedicated cores");
        assert!(r0.nodes.iter().any(|n| n.label == ded));

        let mut g = self::app();
        for reading in &mut g.reading.processes {
            reading.network_cgroup = Some(1);
        }
        g.arrange(Arrangement::Apps);
        let head = g.view[0].process.name.clone();
        let table = layout::processes(&g).table;
        let arrow = layout::disclosure(&g, &table, 0).unwrap();
        click_rect(&mut g, arrow);
        let whole = format!("{head}, an app of 2 processes, whose figures it adds up");
        let r0 = one(
            &g,
            table.cell(col(Column::Pid), table.row(0)),
            "",
            "",
            false,
        );
        assert!(
            r0.nodes.iter().any(|n| n.label == whole),
            "{:?}",
            labels(&r0)
        );
        let gi = inv(&g, 128);
        let rows: Vec<_> = gi.nodes.iter().filter(|n| n.role == "list-item").collect();
        assert_eq!(rows.len(), 3);
        let chosen: Vec<_> = rows
            .iter()
            .filter(|n| n.interaction.selected == Some(true))
            .map(|n| n.label.as_str())
            .collect();
        assert_eq!(
            chosen,
            [whole.as_str()],
            "the app's row alone, not its head's"
        );

        let mut f = self::app();
        f.filter.insert("firefox");
        f.rebuild();
        let page = layout::processes(&f);
        one(&f, page.summary, "", "1 of 2 processes", false);
        f.filter.insert(" nowhere");
        f.rebuild();
        let first = page.table.row(0);
        one(&f, first, "", "Nothing in the list matches that.", false);

        let mut st = self::app();
        st.tab = Tab::Stalls;
        let clr = one(&st, layout::stalls(&st).clear, "", "Clear stalls", true);
        let cb = last(&clr);
        let purp: Vec<_> = cb.sources.iter().map(|s| s.purpose).collect();
        assert!(cb.role == "button" && purp == [P::Draw, P::HitTest, P::Action]);

        let mut q = self::app();
        q.selected = None;
        q.ask_to_end();
        let st_r = layout::frame(&q).status;
        assert_eq!(
            one(&q, st_r, "", "*Choose a process*", false).nodes[2].role,
            "text"
        );
        q.selected = Some(RowId::Process(11));
        q.ask_to_end();
        let dlg = q.laid_out_question().unwrap().placed().unwrap().clone();
        let fe = one(&q, dlg.buttons[1], "", "Force end", true);
        assert_eq!(fe.nodes[1].label, "End firefox?");
        let (bx, by) = centre(layout::processes(&q).table.row(0));
        let bg = payload(&q, bx, by).unwrap();
        assert!(bg.nodes.iter().all(|n| n.label != "firefox (11)"));

        let mut quiet = self::app();
        for _ in 0..crate::app::MISSING_READINGS {
            quiet.refresh_now();
        }
        let st_r = layout::frame(&quiet).status;
        let nm = one(
            &quiet,
            st_r,
            "",
            "Nothing is measuring this machine*",
            false,
        );
        assert_eq!(nm.nodes[2].role, "text");
    }

    #[test]
    fn every_figure_is_read_out_with_its_value() {
        let mut app = app();
        app.tab = Tab::Performance;
        app.resized(1500, 1000);
        app.measured();
        app.reading.threads = 1_234;
        app.reading.machine.memory.total = 2_048 << 20;
        let page = layout::performance(&app);
        let values = super::paint::figure_values(&app);
        for (index, (_, labels)) in super::paint::FIGURE_BOXES.iter().enumerate() {
            for (line, label) in labels.iter().enumerate() {
                // A label is one line of single-spaced words.
                let value = values[index][line].split_whitespace().collect::<Vec<_>>();
                let said = format!("{label}: {}", value.join(" "));
                one(&app, page.figures[index].line(line), "", &said, false);
            }
        }
        let inventory = inv(&app, 512);
        for said in ["Threads: 1,234", "Total: 2,048"] {
            assert!(inventory.nodes.iter().any(|node| node.label == said));
        }
    }

    #[test]
    fn what_stands_under_a_list_is_described_as_it_is_painted() {
        let mut app = app();
        let detail = layout::processes(&app).detail;
        app.selected = None;
        one(
            &app,
            detail,
            "",
            "Choose a process to see how it was started.",
            false,
        );
        app.reading.processes[0].process.command.clear();
        app.rebuild();
        let pid = app.reading.processes[0].process.pid;
        let name = app.reading.processes[0].process.name.clone();
        app.selected = Some(RowId::Process(pid));
        one(&app, detail, "", &name, false);
        assert_eq!(super::paint::detail(&app), name);
        app.filter.field_mut().set("no such process");
        app.rebuild();
        one(
            &app,
            layout::processes(&app).summary,
            "",
            &super::paint::summary(&app),
            false,
        );

        app.tab = Tab::Stalls;
        let note = |app: &App| {
            let (x, y) = centre(layout::stalls(app).note);
            last(&payload(app, x, y).expect("the note")).label.clone()
        };
        assert!(note(&app).starts_with("Missed / frames and P99"));
        app.machine = Some("nas".to_owned());
        assert!(note(&app).starts_with("These are this computer's"));
    }

    #[test]
    fn a_frame_stall_row_is_selectable_and_says_whether_it_is() {
        let mut app = app();
        app.tab = Tab::Stalls;
        app.stall_findings = vec![
            crate::stalls::Finding::missed_once().into(),
            crate::stalls::MeasuredApplication::late_without_reporting().into(),
        ];
        let row = layout::stalls(&app).table.row(1);
        click_rect(&mut app, row);
        let inventory = inv(&app, 256);
        let rows: Vec<_> = inventory
            .nodes
            .iter()
            .filter(|node| node.role == "list-item")
            .map(|node| (node.interaction.supports_press, node.interaction.selected))
            .collect();
        assert_eq!(rows, [(true, Some(false)), (true, Some(true))]);
    }

    #[test]
    fn performance_graphs_traces_legends_and_meters_probes() {
        let mut app = app();
        app.tab = Tab::Performance;
        let seconds = |count: u64, sample: Sample| {
            (0..count)
                .map(|at| Sample {
                    taken: 1_000 + at,
                    ..sample.clone()
                })
                .collect::<Vec<_>>()
        };
        let half = Sample {
            cpu: Some(0.5),
            ..Sample::default()
        };
        app.recorded_history(seconds(40, half));
        let plot = layout::performance(&app).cpu.plot;
        const SER: &str = "window/group/chart/plot/series";
        const PLT: &str = "window/group/chart/plot";
        let on_c = pt(plot.right() - 2, plot.bottom() - plot.height / 4);
        let g = run(
            &app,
            &[
                (on_c, SER, "*40 readings*", false),
                (pt(plot.right() - 2, plot.y + 1), PLT, "", false),
            ],
        );
        let curve = last(&g[0]);
        assert!(g[0].nodes[2].label == "Processor history" && curve.region.spans.len() > 1);
        assert!(curve.region.spans.len() <= MAX_CURVE_SPANS + 1);
        let cw = [
            (P::Definition, pf!("src/layout.rs").into()),
            (P::HitTest, pf!("src/app.rs").into()),
            (P::Draw, wsrc("chart.rs")),
        ];
        let sw = [
            (P::Definition, pf!("src/paint.rs").into()),
            (P::Draw, wsrc("chart/series.rs")),
        ];
        assert!(srcs(&g[0].nodes[2]) == cw && srcs(curve) == sw);
        let pi = inv(&app, 256);
        let _ = find(&pi, "chart", "Processor history");
        assert!(pi
            .nodes
            .iter()
            .all(|n| n.role != "plot" && n.role != "series"));

        app.reading.machine.network.interfaces = 1;
        app.reading.machine.network.received_per_second = Some(4 << 20);
        app.reading.machine.network.sent_per_second = Some(0);
        let traffic = Sample {
            received: Some(2 << 20),
            sent: Some(0),
            ..Sample::default()
        };
        app.recorded_history(seconds(30, traffic));
        let np = layout::performance(&app).network.plot;
        let (mid, nx) = (np.bottom() - np.height / 2, np.right() - 5);
        let has_s = |y| {
            payload(&app, f64::from(nx), f64::from(y))
                .is_some_and(|p| roles(&p).contains(&"series"))
        };
        let ty = (np.y..np.bottom())
            .filter(|y| (y - mid).abs() <= 1)
            .find(|&y| has_s(y))
            .unwrap();
        let nt = run(
            &app,
            &[
                (pt(nx, ty), "", "", false),
                (pt(nx, np.y + 2), PLT, "", false),
            ],
        );
        assert_eq!(
            roles(&nt[0])[..5],
            ["window", "group", "chart", "plot", "series"]
        );
        assert!(nt[0].nodes[2].label.starts_with("Network traffic history"));
        assert!(nt[0].nodes[4].label.starts_with("Received: 30 readings"));

        let mut hov = self::app();
        hov.tab = Tab::Performance;
        let pg = layout::performance(&hov);
        let cw = ["Total: 35%", "firefox (11): 30%", "CPU usage — "];
        let (ca, _) = chk_legend(&mut hov, PM::Cpu, pg.cpu.plot, cw);
        let lw = [
            (P::Definition, pf!("src/paint.rs").into()),
            (P::Draw, wsrc("chart/readout.rs")),
        ];
        assert!(ca.nodes[1].role == "tooltip" && last(&ca).role == "text");
        assert_eq!(srcs(&ca.nodes[1]), lw);
        let gw = ["Total: 35%", "firefox (11): 30%", "GPU usage — "];
        let _ = chk_legend(&mut hov, PM::Gpu, pg.gpu.plot, gw);
        let nw = [
            "Total: receive 4.0 MiB/s · send 1.0 MiB/s",
            "firefox (11): 4.0 MiB/s",
            "",
        ];
        let (_, nl) = chk_legend(&mut hov, PM::Network, pg.network.plot, nw);
        let r2 = nl.rows().nth(2).unwrap().0;
        one(&hov, r2, "", "Unassigned traffic: 512 KiB/s", false);

        let mut mt = self::app();
        mt.tab = Tab::Performance;
        let m = &mut mt.reading.machine;
        m.core_load = vec![Some(0.25); 4];
        (m.memory.total, m.memory.available) = (32 << 30, 16 << 30);
        (m.graphics.adapters, m.graphics.load) = (1, Some(0.75));
        (m.graphics.memory.total, m.graphics.memory.used) = (8 << 30, 2 << 30);
        m.network.interfaces = 1;
        (m.network.received_per_second, m.network.sent_per_second) = (Some(4 << 20), Some(1 << 20));
        let pg = layout::performance(&mt);
        let (rx_a, _) = pg.network.readout.split_top(pg.network.readout.height / 2);
        let mps = [
            (
                centre(pg.memory.bar),
                "",
                "Physical memory meter: 50%",
                false,
            ),
            (centre(pg.gpu.bar), "", "GPU meter: 75%", false),
            (centre(pg.vram.readout), "", "25%", false),
            (centre(rx_a), "", "Receive: 4.0 MiB/s", false),
            (centre(pg.core_cells[2]), "", "Processor 2: 25%", false),
            (centre(pg.cores_title), "", "Each processor (4)", false),
            (centre(pg.cpu.readout), "", "", false),
            (centre(pg.figures[2].line(0)), "", "Up time: *", false),
        ];
        let ma = run(&mt, &mps);
        let n1 = [0, 1, 2, 3, 4, 7].map(|i| ma[i].nodes[1].label.as_str());
        assert_eq!(
            n1,
            [
                "Physical memory",
                "GPU",
                "VRAM",
                "Network",
                "Processor",
                "System"
            ]
        );
        assert!(ma[4].nodes[2].label == "Each processor (4)" && ma[4].nodes[2].role == "group");
        assert_eq!(last(&ma[6]).role, "text");

        mt.reading.machine.core_ids = vec![0, 3];
        mt.reading.machine.core_load = vec![Some(1.0), Some(0.0)];
        let sp = layout::performance(&mt);
        assert_eq!(sp.core_cells.len(), 2);
        let c1 = one(&mt, sp.core_cells[1], "", "", false);
        assert!(c1.nodes.iter().any(|n| n.label.starts_with("Processor 3:")));
    }

    #[test]
    fn disk_cards_combobox_open_list_and_inventory() {
        let mut app = disks();
        let pg = layout::performance(&app);
        const CAP: &str = "Model nvme1n1 \u{b7} nvme1n1 \u{b7} 1.8 TiB NVMe SSD";
        const BUSY: &str = "Disk shown: Most busy (Disk 2)";
        let dps = [
            (centre(pg.disk_chooser), "", BUSY, true),
            (centre(pg.disk.graph_title), "", CAP, false),
            (centre(pg.waiting.readout), "", "*33%*", false),
        ];
        let d = run(&app, &dps);
        let (n0, n2) = (&d[0].nodes, &d[2].nodes);
        assert!(last(&d[0]).role == "combobox" && n0[n0.len() - 2].label == "Disk busy time");
        assert!(last(&d[2]).label.contains("full avg10"));
        assert_eq!(n2[n2.len() - 2].label, "Time everything waited on disks");

        let i0 = inv(&app, 256);
        super::within_the_text_contract(&i0);
        let mach = find(&i0, "combobox", "Machine shown*");
        let ch = find(&i0, "combobox", "Disk shown*");
        assert!(mach.label == "Machine shown: This computer" && mach.value.is_none());
        assert!(mach.interaction.expanded == Some(false) && ch.label == BUSY);
        assert!(ch.value.is_none() && ch.interaction.expanded == Some(false));
        assert!(ch.interaction.supports_press);

        click_rect(&mut app, pg.disk_chooser);
        assert!(app.disk_chooser.is_open());
        let opt = Rect::from(layout::disk_list(&app).option(4).unwrap());
        let oa = one(&app, opt, "", "Disk 4 \u{b7} Model sda, busy 11%", true);
        let n = oa.nodes.len();
        assert!(oa.nodes[n - 1].role == "menuitem" && oa.nodes[n - 2].role == "menu");

        let i1 = inv(&app, 256);
        let opts: Vec<_> = i1.nodes.iter().filter(|n| n.role == "menuitem").collect();
        let sel: Vec<_> = opts
            .iter()
            .filter(|n| n.interaction.selected == Some(true))
            .collect();
        assert!(
            opts.len() == 5 && sel.len() == 1 && sel[0].label == "Most busy (Disk 2), busy 97%"
        );
        let exp = |n: &seeddesk_app_ui::inventory::Node| {
            n.role == "combobox" && n.interaction.expanded == Some(true)
        };
        assert!(i1.nodes.iter().any(exp));
        assert_grid((app.width, app.height), (11, 7), 0, false, |x, y| {
            payload(&app, x, y)
        });
    }

    #[test]
    fn storage_table_and_freshness_geometry() {
        let mut app = app();
        app.tab = Tab::Performance;
        app.reading.machine.solid_state_drives = Some(drives(6));
        let pg = layout::performance(&app);
        let tbl = &pg.storage.table;
        let wcell = tbl.cell(StorageColumn::LifetimeWrites as usize, tbl.row(0));
        let sps = [
            (
                centre(pg.storage.note),
                "",
                super::paint::storage_note(),
                false,
            ),
            (centre(wcell), "", "Lifetime writes: 100 GiB", false),
            (centre(tbl.bar.thumb), "", "", true),
        ];
        let s = run(&app, &sps);
        assert!(s[0].nodes[1].role == "group" && s[1].nodes[2].role == "table");
        assert_eq!(s[1].nodes[1].label, "Storage lifetime (6 built-in SSDs)");
        assert!(s[1].nodes[3]
            .label
            .contains("6 built-in solid-state drives"));
        assert_eq!(last(&s[2]).role, "scrollbar-thumb");

        let mut app = self::app();
        app.tab = Tab::Performance;
        let mk = |stopped_at, last_success, failed_since, state| StorageFreshness {
            stopped_at,
            last_success,
            failed_since,
            state,
        };
        let today = crate::record::now_seconds();
        let states = [
            StorageFreshness::default(),
            mk(None, None, Some(200), FState::NotYetRead),
            mk(None, None, Some(today), FState::NotYetRead),
            mk(None, Some(100), None, FState::Available),
            mk(None, Some(100), Some(200), FState::CollectionFailed),
            mk(Some(300), Some(100), Some(200), FState::WorkerStopped),
        ];
        let mut split = 0;
        for width in [560, 1000, 1920] {
            app.resized(width, 1000);
            let before = layout::performance(&app).storage;
            for freshness in states {
                app.reading.machine.storage_freshness = freshness;
                app.reading.machine.solid_state_drives = freshness.last_success.map(|_| Vec::new());
                let table = layout::performance(&app).storage;
                assert_eq!(table.freshness, before.freshness);
                assert_eq!(table.table.body, before.table.body);
                let lines = crate::paint::storage_freshness(&app, table.freshness);
                assert!(!lines.is_empty());
                let obs = super::inventory(&app, 512);
                for (area, words) in &lines {
                    assert!(!area.is_empty());
                    let pcs = super::status_pieces(&app, *area, words);
                    split += usize::from(pcs.len() > 1);
                    let ps: Vec<_> = pcs.iter().map(|(_, p)| p.as_str()).collect();
                    assert_eq!(&ps.join(" "), words);
                    for (pc, lbl) in &pcs {
                        assert!(!pc.is_empty() && area.intersect(*pc) == *pc);
                        assert_eq!(&seeddesk_app_drawing::widget::label_of(lbl), lbl);
                        one(&app, *pc, "", lbl, false);
                        assert!(obs.nodes.iter().any(|n| &n.label == lbl));
                    }
                }
            }
        }
        assert!(split > 0);
    }

    /// The inventory says what asking at every one of its places says, each
    /// laid out anew and with its graphs read in full.
    #[track_caller]
    fn as_point_by_point(app: &App, what: &str) {
        for most in [4, 4096] {
            let one_by_one = super::inventory_of(app, &super::Scene::new(app), most, |x, y| {
                super::payload(app, x, y)
            });
            let at_once = super::inventory(app, most);
            assert!(!at_once.nodes.is_empty(), "{what}");
            assert_eq!(
                serde_json::to_value(&at_once).unwrap(),
                serde_json::to_value(&one_by_one).unwrap(),
                "{what}"
            );
        }
    }

    #[test]
    fn an_inventory_says_what_asking_at_each_place_would() {
        let mut list = app();
        as_point_by_point(&list, "the process list");
        list.arrange(Arrangement::Tree);
        as_point_by_point(&list, "its tree");
        let (x, y) = centre(layout::processes(&list).table.row(0));
        right_click(&mut list, x, y);
        assert!(list.menu.is_some());
        as_point_by_point(&list, "its menu");
        let mut stalls = app();
        stalls.tab = Tab::Stalls;
        as_point_by_point(&stalls, "the frame stalls");

        let mut graphs = disks();
        as_point_by_point(&graphs, "the graphs");
        for metric in [PM::Disk, PM::DiskWait] {
            let plot = layout::performance(&graphs).meter(metric).plot;
            graphs.pointer_moved(f64::from(plot.right() - 1), f64::from(plot.centre_y()));
            assert!(graphs.hovered_history_selection().is_some());
            as_point_by_point(&graphs, "a hovered graph");
        }
        let mut processes = app();
        processes.tab = Tab::Performance;
        let plot = layout::performance(&processes).cpu.plot;
        processes.pointer_moved(f64::from(plot.right() - 1), f64::from(plot.centre_y()));
        assert!(processes.hovered_history_selection().is_some());
        as_point_by_point(&processes, "the processes behind a graph");
        let plot = layout::performance(&graphs).disk.plot;
        crate::test_support::click(
            &mut graphs,
            f64::from(plot.right() - 1),
            f64::from(plot.centre_y()),
        );
        assert!(graphs.pinned_history().is_some());
        as_point_by_point(&graphs, "a pinned breakdown");
        let chooser = layout::performance(&graphs).disk_chooser;
        click_rect(&mut graphs, chooser);
        assert!(graphs.disk_chooser.is_open());
        as_point_by_point(&graphs, "the open list of disks");
    }

    #[test]
    fn out_of_bounds_and_all_tabs_grid_sweep() {
        let base = app();
        assert_oob(base.width, base.height, |x, y| payload(&base, x, y));
        for tab in Tab::ALL {
            for asking in [false, true] {
                let mut app = app();
                (app.tab, app.selected) = (tab, Some(RowId::Process(11)));
                if asking {
                    app.ask_to_end();
                }
                assert_grid((app.width, app.height), (9, 7), 0, false, |x, y| {
                    let ans = payload(&app, x, y)?;
                    extra(&ans);
                    Some(ans)
                });
            }
        }
    }
}
