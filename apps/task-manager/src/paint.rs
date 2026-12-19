//! Drawing the window.
//!
//! Everything here takes a box from [`crate::layout`] and puts pixels in it.
//! Nothing here decides where anything goes, and nothing here changes the app —
//! which is what lets a test paint a whole frame into an ordinary buffer and
//! read the result back, exactly as the compositor would.
//!
//! The window is built out of one shape: a square panel with a two-tone bevel
//! round it, light on the top and left for something that stands out and light
//! on the bottom and right for something sunk in. That is the whole of Windows'
//! own task manager chrome, and it is why there is not a rounded corner
//! anywhere in this app.

use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::localtime::{self, TimeZone};
use seeddesk_app_services::regional;
use seeddesk_app_ui::stall::{FrameChange, FrameSite, FrameStage, FrameTrigger, FrameView};
use seeddesk_app_widgets::chart::readout::{Readout, Row};
use seeddesk_app_widgets::chart::series::{self, Series};
use seeddesk_app_widgets::chart::Chart;
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::controls::{self, ButtonStyle};
use seeddesk_app_widgets::menu;
use seeddesk_app_widgets::outline::{self, Branch};
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView};
use seeddesk_app_widgets::scrollbar::Look;
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style, Words};
use seeddesk_app_widgets::table::{self, CellAt, Part, RowLook};
use seeddesk_app_widgets::tabs::{self, TabStyle};
use seeddesk_ui::appearance::skin;
use seeddesk_ui::ButtonState;

use crate::app::{
    AddPart, App, Arrangement, Column, Control, DiskChoice, History, HistorySelection,
    NetworkHistory, ProcessBreakdown, ProcessMetric, Shape, StallColumn, StorageColumn, Tab,
};
use crate::canvas::Canvas;
use crate::disks::Disk;
use crate::format;
use crate::geom::Rect;
use crate::layout::{self, Figures, Meter, StorageTable};
use crate::locale;
use crate::record::{HistoricalProcess, Sample};
use crate::stalls::{
    Finding as StallFinding, MeasuredApplication, Row as StallRow, UNREGISTERED_APPLICATION,
};
use crate::storage::{EnduranceEstimate, Health, SolidStateDrive};
use crate::system::{ProcessReading, TICKS_PER_SECOND};
use crate::text::{Align, Text};
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

pub const DASH: &str = "\u{2014}";

/// Single source of truth for the Performance page's three figure boxes,
/// shared by painting and **Point at...** inspection.
pub const FIGURE_BOXES: [(&str, [&str; 4]); 3] = [
    ("Totals", ["Processes", "Threads", "Runnable", "Processors"]),
    (
        "Physical memory (MiB)",
        ["Total", "In use", "Cached", "Available"],
    ),
    (
        "System",
        ["Up time", "Processor time", "Load average", "Swap in use"],
    ),
];

fn or_dash<T>(value: Option<T>, format: impl FnOnce(T) -> String) -> String {
    value.map_or_else(|| DASH.to_owned(), format)
}

fn opt_percent(value: Option<f64>) -> String {
    or_dash(value, format::percent)
}

fn opt_rate(value: Option<u64>) -> String {
    or_dash(value, format::rate)
}

fn opt_timestamp_ms(at_ms: Option<u64>, time_zone: &TimeZone) -> String {
    or_dash(at_ms, |at| {
        localtime::format(i64::try_from(at / 1_000).unwrap_or(i64::MAX), time_zone)
    })
}

fn occurrences_cell(missed: u64, total: u64, percent: f64) -> String {
    format!(
        "{} / {} ({}%)",
        format::thousands(missed),
        format::thousands(total),
        regional::decimal(percent, 1)
    )
}

fn ratio_cell(pair: Option<(u64, u64)>) -> String {
    or_dash(pair, |(first, second)| {
        format!("{} / {}", frame_time(first), frame_time(second))
    })
}

struct Draw<'a, 'b> {
    canvas: &'a mut Canvas<'b>,
    text: &'a Text,
}

impl<'a, 'b> Draw<'a, 'b> {
    fn new(canvas: &'a mut Canvas<'b>, text: &'a Text) -> Self {
        Self { canvas, text }
    }

    fn text(&mut self, area: Rect, align: Align, words: &str, size: f32, colour: u32) -> Rect {
        self.text
            .draw_in(self.canvas, area, align, words, size, colour)
    }

    fn left(&mut self, area: Rect, words: &str, size: f32, colour: u32) -> Rect {
        self.text(area, Align::Left, words, size, colour)
    }

    fn heading(&mut self, area: Rect, words: &str) -> Rect {
        self.left(area, words, theme::heading_text_size(), theme::role_text())
    }

    fn note(&mut self, area: Rect, words: &str) -> Rect {
        self.left(
            area,
            words,
            theme::small_text_size(),
            theme::role_text_muted(),
        )
    }

    fn readout(&mut self, area: Rect, words: &str, colour: u32) {
        self.text.display().draw_in(
            self.canvas,
            area,
            Align::Left,
            words,
            theme::readout_text_size(),
            colour,
        );
    }

    fn button(&mut self, area: Rect, label: &str, look: controls::Look, state: ButtonState) {
        controls::button(
            self.canvas,
            self.text,
            area,
            label,
            &ButtonStyle::bevelled(look),
            state,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_report_table(
    canvas: &mut Canvas,
    app: &App,
    frame: Rect,
    title_rect: Rect,
    title: &str,
    note_rect: Rect,
    note: &str,
    table_layout: &table::Table,
    columns: &[table::Column<'static>],
    held: bool,
    empty: Option<&str>,
    paint_cell: impl FnMut(&mut Canvas, &CellAt),
) {
    sunken(canvas, frame, theme::role_chrome(), skin::State::REST);
    let mut draw = Draw::new(canvas, &app.text);
    draw.heading(title_rect, title);
    draw.note(note_rect, note);
    let style = layout::report_style();
    table::paint(
        canvas,
        &app.text,
        table_layout,
        columns,
        &style,
        None,
        scrollbar_pointer(app, table_layout, held),
        |_| RowLook::default(),
        paint_cell,
    );
    if let Some(words) = empty {
        table::paint_empty(canvas, &app.text, table_layout, &style, words);
    }
}

/// Shared by painting and **Point at...** inspection so the reported cell text matches what is
/// painted.
pub fn cell_text(time_zone: &TimeZone, column: Column, row: &ProcessReading) -> String {
    match column {
        Column::Name => row.process.name.clone(),
        Column::Pid => row.process.pid.to_string(),
        Column::User => row.process.user.clone(),
        Column::Status => locale::text(row.process.state.label()).to_owned(),
        Column::Nice => row.process.nice.to_string(),
        // A process whose load is not known yet says so rather than claiming to
        // be idle: the first reading of a window has nothing to subtract.
        Column::Cpu => or_dash(row.load, format::fine_percent),
        Column::Memory => format::bytes(row.process.memory),
        Column::Threads => format::thousands(u64::from(row.process.threads)),
        Column::Launched => or_dash(row.process.started_at, |at| {
            localtime::format(at, time_zone)
        }),
    }
}

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &App) {
    canvas.clear(theme::role_background());
    let frame = layout::frame(app);
    tab_strip(canvas, app, &frame);
    machine_chooser(canvas, app, &frame);
    match app.tab {
        Tab::Processes => processes(canvas, app),
        Tab::Performance => performance(canvas, app),
        Tab::Stalls => frame_stalls(canvas, app),
    }
    status_bar(canvas, app, frame.status);
    process_menu(canvas, app);
    machine_list(canvas, app);
    if app.question.is_some() {
        question(canvas, app);
    }
    add_machine(canvas, app);
}

pub const MACHINE_CHOOSER_DRAW: WidgetSource = widget_source!(Draw);

fn machine_chooser(canvas: &mut Canvas, app: &App, frame: &layout::Frame) {
    chooser_field(
        canvas,
        app,
        frame.machine_chooser,
        &app.machine_chooser_text(),
        app.machine_chooser.is_open(),
        app.hovered() == Some(Control::MachineChooser),
    );
    let Some(marker) = app.remote_marker().filter(|_| !frame.marker.is_empty()) else {
        return;
    };
    let mut draw = Draw::new(canvas, &app.text);
    if marker.pressable() {
        let look = if marker.trouble() {
            controls::Look::Danger
        } else {
            controls::Look::Plain
        };
        draw.button(
            frame.marker,
            marker.label(),
            look,
            app.button_state(Control::Marker),
        );
    } else {
        draw.text(
            frame.marker,
            Align::Right,
            marker.label(),
            theme::text_size(),
            theme::role_text_muted(),
        );
    }
}

/// Where the open list of machines is drawn, over everything but a question.
pub const MACHINE_LIST_DRAW: WidgetSource = widget_source!(Draw);

fn machine_list(canvas: &mut Canvas, app: &App) {
    if !app.machine_chooser.is_open() {
        return;
    }
    let options = app.machine_options();
    chooser_list(
        canvas,
        app,
        &layout::machine_list(app),
        app.selected_machine_option(),
        app.machine_chooser.highlighted(),
        |option| {
            options
                .get(option)
                .map(App::machine_option_label)
                .unwrap_or_default()
        },
        |_| None,
        0,
    );
}

/// Where **Add machine...** is drawn, over everything.
pub const ADD_MACHINE_DRAW: WidgetSource = widget_source!(Draw);

fn add_machine(canvas: &mut Canvas, app: &App) {
    use seeddesk_app_widgets::dialog;
    let (Some(adding), Some(placed)) = (&app.adding, layout::add_machine(app)) else {
        return;
    };
    let buttons = layout::add_machine_buttons();
    let spec = layout::add_machine_spec(adding, &buttons, placed.placed.content.height);
    let hovered = app.hovered();
    dialog::paint(
        canvas,
        &app.text,
        &placed.placed,
        &spec,
        &dialog::DialogStyle::bevelled(),
        |index| {
            app.button_state(Control::Adding(if index == 0 {
                AddPart::Add
            } else {
                AddPart::Cancel
            }))
        },
    );
    controls::styled_field_box(
        canvas,
        &app.text,
        placed.field,
        placed.field_text,
        adding.field.field(),
        adding.field.focused(),
        locale::text("builder or user@host"),
        &theme::field_style(),
    );
    if placed.suggestions.is_empty() {
        return;
    }
    let caption = Rect::new(
        placed.field.x,
        placed.field.bottom() + 8,
        placed.field.width,
        theme::row_height(),
    );
    Draw::new(canvas, &app.text).note(caption, locale::text("Known to this computer:"));
    for (index, (row, name)) in placed
        .suggestions
        .iter()
        .zip(&adding.suggestions)
        .enumerate()
    {
        let _control = canvas.control_area(*row);
        if hovered == Some(Control::Adding(AddPart::Suggestion(index))) {
            canvas.fill(*row, theme::role_row_hovered());
        }
        Draw::new(canvas, &app.text).left(
            row.inset_xy(theme::CELL_PADDING, 0),
            name,
            theme::text_size(),
            theme::role_text(),
        );
    }
}

/// Where the open menu is drawn, over everything but a question.
pub const PROCESS_MENU_DRAW: WidgetSource = widget_source!(Draw);

fn process_menu(canvas: &mut Canvas, app: &App) {
    let (Some(open), Some(placed)) = (&app.menu, layout::process_menu(app)) else {
        return;
    };
    let style = layout::menu_style();
    menu::paint(
        canvas,
        &app.text,
        &placed.placed,
        &placed.rows,
        layout::nth_choice(&placed.rows, open.highlighted),
        None,
        &style,
        1.0,
    );
    let Some(list) = &placed.cores else {
        return;
    };
    menu::paint(
        canvas,
        &app.text,
        &list.placed,
        &list.rows,
        layout::nth_choice(&list.rows, open.cores_highlighted),
        None,
        &style,
        1.0,
    );
}

pub const STALLS_DRAW: WidgetSource = widget_source!(Draw);

pub fn stall_row_text(time_zone: &TimeZone, column: StallColumn, row: &StallRow) -> String {
    match row {
        StallRow::Reported(finding) => stall_cell_text(time_zone, column, finding),
        StallRow::Measured(measured) => measured_cell_text(time_zone, column, measured),
    }
}

pub fn stall_row_severe(row: &StallRow) -> bool {
    match row {
        StallRow::Reported(finding) => finding
            .worst
            .as_ref()
            .is_some_and(|worst| worst.elapsed_ns >= worst.budget_ns.saturating_mul(2)),
        StallRow::Measured(measured) => measured
            .worst_work_ns
            .zip(measured.worst_period_ns)
            .is_some_and(|(work, period)| work >= period.saturating_mul(2)),
    }
}

/// The name a person knows an application SeedDesk measured by. Its registry
/// names are lowercase identifiers; the two that stand for many programs at
/// once say so instead of naming a program nobody started.
fn measured_application_title(application: &str) -> String {
    match application {
        UNREGISTERED_APPLICATION => return crate::locale::text("Other programs").to_owned(),
        "desktop-entry" => return crate::locale::text("Installed applications").to_owned(),
        "desktop-autostart" => return crate::locale::text("Autostarted applications").to_owned(),
        _ => {}
    }
    if let Some(title) = crate::titles::title(application) {
        return title;
    }
    application
        .split(['-', '_', '.'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut letters = word.chars();
            letters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(letters).collect()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn measured_cell_text(
    time_zone: &TimeZone,
    column: StallColumn,
    row: &MeasuredApplication,
) -> String {
    match column {
        StallColumn::Component => measured_application_title(&row.application),
        StallColumn::LastStall => opt_timestamp_ms(row.last_stall_at_ms, time_zone),
        StallColumn::Occurrences => {
            occurrences_cell(row.late_frames, row.measured_frames, row.late_percent())
        }
        StallColumn::P99 => or_dash(
            (row.measured_frames > 0).then_some(row.work_p99_ns),
            frame_time,
        ),
        StallColumn::WorstFrame => ratio_cell(row.worst_work_ns.zip(row.worst_period_ns)),
        StallColumn::Diagnosis => {
            let mut parts = vec![locale::text("its own work").to_owned()];
            if let Some(pacing) = row.mean_pacing() {
                parts.push(locale::msg1(
                    "a frame every {pacing} refreshes",
                    "pacing",
                    &pacing.to_string(),
                ));
            }
            if row.inputs_slow > 0 {
                parts.push(locale::message(
                    "{count} slow answers, up to {time}",
                    &[
                        ("count", &format::thousands(row.inputs_slow)),
                        ("time", &frame_time(row.slowest_answer_ns)),
                    ],
                ));
            }
            parts.join(" · ")
        }
        StallColumn::FrameSite => locale::text("measured by SeedDesk").to_owned(),
    }
}

pub fn stall_cell_text(time_zone: &TimeZone, column: StallColumn, row: &StallFinding) -> String {
    match column {
        StallColumn::Component => measured_application_title(row.component.id()),
        StallColumn::LastStall => opt_timestamp_ms(row.last_stall_at_ms, time_zone),
        StallColumn::Occurrences => occurrences_cell(
            row.total_occurrences,
            row.timing.frames,
            row.missed_percent(),
        ),
        StallColumn::P99 => frame_time(row.p99_ns()),
        StallColumn::WorstFrame => {
            ratio_cell(row.worst.as_ref().map(|w| (w.elapsed_ns, w.budget_ns)))
        }
        StallColumn::Diagnosis => {
            let cpu_text = |percent: Option<f64>| {
                percent.map_or_else(
                    || locale::text("CPU unavailable").to_owned(),
                    |cpu| format!("CPU {}%", regional::decimal(cpu, 0)),
                )
            };
            let stage_text = |stage: Option<FrameStage>| {
                stage.map_or(locale::text("unattributed"), FrameStage::title)
            };
            row.worst.as_ref().map_or_else(
                || {
                    let stage = stage_text(row.aggregate_dominant_stage());
                    let cpu = cpu_text(row.aggregate_cpu_percent());
                    locale::message(
                        "aggregate {stage} · {cpu} · context unavailable",
                        &[("stage", stage), ("cpu", &cpu)],
                    )
                },
                |worst| {
                    let stage = stage_text(worst.dominant_stage());
                    let cpu = cpu_text(
                        worst
                            .cpu_ns
                            .map(|cpu| cpu as f64 * 100.0 / worst.elapsed_ns as f64),
                    );
                    format!(
                        "{stage} · {cpu} · {}/{}/{}",
                        short_view(worst.view),
                        short_trigger(worst.trigger),
                        short_change(worst.change),
                    )
                },
            )
        }
        StallColumn::FrameSite => row.worst.as_ref().map_or_else(
            || row.site.title().to_owned(),
            |worst| {
                format!(
                    "{} · PID {} #{}",
                    short_site(row.site),
                    worst.process_id,
                    worst.frame_number
                )
            },
        ),
    }
}

fn short_site(site: FrameSite) -> &'static str {
    match site {
        FrameSite::WindowFrame => "window",
        FrameSite::PopupFrame => "popup",
        FrameSite::ShellUpdate => "shell",
        FrameSite::TrayFrame => "tray",
    }
}

fn short_view(view: FrameView) -> &'static str {
    match view {
        FrameView::Primary => "primary",
        FrameView::FileReview => "file review",
        FrameView::VirtualMachine => "VM",
        FrameView::DesktopShell => "desktop",
        FrameView::StatusIcon => "status icon",
    }
}

fn short_trigger(trigger: FrameTrigger) -> &'static str {
    match trigger {
        FrameTrigger::Update => "update",
        FrameTrigger::Coalesced => "mixed",
        FrameTrigger::Animation => "animation",
        FrameTrigger::Restore => "restore",
        FrameTrigger::Keyboard => "keyboard",
        FrameTrigger::Pointer => "pointer",
        FrameTrigger::Clock => "clock",
        FrameTrigger::Window => "window",
        FrameTrigger::Application => "app",
        FrameTrigger::Service => "service",
        FrameTrigger::Capture => "capture",
        FrameTrigger::Session => "session",
        FrameTrigger::Inspection => "inspect",
    }
}

fn short_change(change: FrameChange) -> &'static str {
    match change {
        FrameChange::First => "first",
        FrameChange::Resized => "resized",
        FrameChange::ScaleChanged => "scale",
        FrameChange::RefreshChanged => "refresh",
        FrameChange::ResizedAndScaleChanged => "resized+scale",
        FrameChange::ResizedAndRefreshChanged => "resized+refresh",
        FrameChange::ScaleAndRefreshChanged => "scale+refresh",
        FrameChange::ResizedScaleAndRefreshChanged => "resized+scale+refresh",
        FrameChange::Steady => "steady",
    }
}

fn frame_time(nanoseconds: u64) -> String {
    if nanoseconds < 1_000_000 {
        format!("{} µs", regional::decimal(nanoseconds as f64 / 1_000.0, 1))
    } else {
        format!(
            "{} ms",
            regional::decimal(nanoseconds as f64 / 1_000_000.0, 1)
        )
    }
}

fn frame_stalls(canvas: &mut Canvas, app: &App) {
    let page = layout::stalls(app);
    let note = if app.remote_machine().is_some() {
        locale::text("These are this computer's frame stalls. Another machine's SeedDesk, if it has one, keeps its own.")
    } else {
        locale::text("Missed / frames and P99 cover every measured frame · diagnosis explains the worst retained miss")
    };
    let style = layout::report_style();
    paint_report_table(
        canvas,
        app,
        page.frame,
        page.title,
        locale::text("SeedDesk component frame stalls"),
        page.note,
        note,
        &page.table,
        &layout::stall_columns(),
        app.stall_scroll.held(),
        app.stall_findings
            .is_empty()
            .then(|| locale::text("Nothing has missed a measured refresh deadline.")),
        |canvas, cell| {
            let (Some(finding), Some(column)) = (
                app.stall_findings.get(cell.row),
                StallColumn::ALL.get(cell.column),
            ) else {
                return;
            };
            let ink = if *column == StallColumn::WorstFrame && stall_row_severe(finding) {
                theme::role_text_error()
            } else if *column == StallColumn::Component {
                theme::role_text_strong()
            } else {
                theme::role_text()
            };
            cell.write(
                canvas,
                &app.text,
                &style,
                &stall_row_text(&app.time_zone, *column, finding),
                ink,
            );
        },
    );
    Draw::new(canvas, &app.text).button(
        page.clear,
        locale::text("Clear stalls"),
        controls::Look::Plain,
        app.button_state(Control::ClearStalls),
    );
}

fn tab_strip(canvas: &mut Canvas, app: &App, frame: &layout::Frame) {
    let mut strip = app.tab_strip();
    for (tab, page) in strip.iter_mut().zip(Tab::ALL) {
        *tab = tab.state(app.button_state(Control::Page(page)));
    }
    tabs::paint(
        canvas,
        &app.text,
        &frame.tabs,
        &strip,
        &TabStyle::bevelled(),
        ButtonState::Idle,
    );
}

fn status_bar(canvas: &mut Canvas, app: &App, area: Rect) {
    status(app, area).paint(canvas, &app.text);
}

pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn status(app: &App, area: Rect) -> StatusLine {
    let line = if let Some(said) = app.status.words() {
        Line::new(said.clone())
    } else if let Some(connecting) = app.remote_connecting() {
        Line::new(Words::plain(connecting))
    } else if let Some(measurement) = app.measurement_notice() {
        // Persistent measurement notice replaces the three status figures because without a
        // collector all three would just show dashes without explaining why.
        Line::new(Words::trouble(measurement))
    } else {
        Line::panes(vec![
            Words::quiet(locale::msg1(
                "Processes: {count}",
                "count",
                &format::thousands(app.reading.processes.len() as u64),
            )),
            Words::quiet(locale::msg1(
                "CPU usage: {cpu}",
                "cpu",
                &opt_percent(app.reading.machine.cpu_load),
            )),
            Words::quiet(locale::msg1(
                "Physical memory: {memory}",
                "memory",
                &opt_percent(app.memory_fraction()),
            )),
        ])
    };
    status_line::lay_out(&app.text, area, line, &Style::bevelled())
}

pub const PROCESSES_DRAW: WidgetSource = widget_source!(Draw);

fn processes(canvas: &mut Canvas, app: &App) {
    let page = layout::processes(app);

    let total = format::thousands(app.reading.processes.len() as u64);
    let summary = if app.filter.is_empty() {
        locale::plural(
            "{count} processes",
            app.reading.processes.len() as u64,
            &[("count", &total)],
        )
    } else {
        locale::message(
            "{shown} of {total} processes",
            &[
                ("shown", &format::thousands(app.view.len() as u64)),
                ("total", &total),
            ],
        )
    };
    Draw::new(canvas, &app.text).left(
        page.summary,
        &summary,
        theme::text_size(),
        theme::role_text_muted(),
    );
    let labels = Arrangement::ALL.map(Arrangement::label);
    choice::segmented_in(
        canvas,
        &app.text,
        page.arrangement,
        &page.arrangements,
        &labels,
        Some(app.arrangement.index()),
        |index| app.button_state(Control::Arrangement(Arrangement::ALL[index])),
        &layout::arrangement_style(),
    );
    filter_field(canvas, app, &page);

    process_table(canvas, app, &page);

    let detail = match app.selected_row() {
        Some(row) => row.process.command.as_str(),
        None if app.view.is_empty() && !app.filter.is_empty() => {
            locale::text("Nothing in the list matches that.")
        }
        None => locale::text("Choose a process to see how it was started."),
    };
    let mut draw = Draw::new(canvas, &app.text);
    draw.note(page.detail.inset_xy(2, 0), detail);
    draw.button(
        page.find_window,
        locale::text("Find window…"),
        controls::Look::Plain,
        app.button_state(Control::FindWindow),
    );
    draw.button(
        page.end_task,
        locale::text("End task"),
        controls::Look::Danger,
        app.button_state(Control::EndTask),
    );
}

pub const FILTER_DRAW: WidgetSource = widget_source!(Draw);

fn filter_field(canvas: &mut Canvas, app: &App, page: &layout::Processes) {
    controls::styled_field_box(
        canvas,
        &app.text,
        page.filter,
        page.filter_text,
        app.filter.field(),
        app.filter.focused(),
        crate::locale::text("Filter"),
        &theme::field_style(),
    );
}

pub const ROWS_DRAW: WidgetSource = widget_source!(Draw);

fn process_table(canvas: &mut Canvas, app: &App, page: &layout::Processes) {
    let style = layout::process_style();
    let hovered = app.hovered();
    table::paint(
        canvas,
        &app.text,
        &page.table,
        &app.process_columns(),
        &style,
        app.sort.sorted(&app.column_order),
        process_pointer(app),
        |index| {
            let pid = app.view.get(index).map(|row| row.process.pid);
            RowLook {
                selected: pid.is_some() && app.selected == pid,
                hovered: pid.is_some_and(|pid| {
                    hovered == Some(Control::Row(pid)) || hovered == Some(Control::Disclosure(pid))
                }),
                ..RowLook::default()
            }
        },
        |canvas, cell| process_cell(canvas, app, &style, cell),
    );
    app.column_reorder.paint(
        canvas,
        seeddesk_app_widgets::reorder::Axis::Horizontal,
        page.table.header,
        &app.column_rows(),
    );
}

fn process_cell(canvas: &mut Canvas, app: &App, style: &table::TableStyle, cell: &CellAt) {
    let _control = seeddesk_app_drawing::shown_text::control();
    let (Some(row), Some(column)) = (app.view.get(cell.row), app.column_order.get(cell.column))
    else {
        return;
    };
    let shape = app.shapes.get(cell.row).copied().unwrap_or(Shape::FLAT);
    // A row shown only because a match stands under it is there to say
    // where the match is, and reads as quieter than the match.
    let ink = if shape.context {
        theme::role_text_muted()
    } else {
        cell_colour(*column, row)
    };
    if *column == Column::Name {
        name_cell(canvas, app, style, cell, row, shape, ink);
        return;
    }
    cell.write(
        canvas,
        &app.text,
        style,
        &cell_text(&app.time_zone, *column, row),
        ink,
    );
}

const NOTE_GAP: i32 = 6;

/// What follows a process's name in its row: how many processes its closed
/// branch hides, whose figures the row adds up.
pub fn hidden_note(shape: Shape) -> Option<String> {
    match shape.branch {
        Branch::Closed { hidden } => Some(format!("+{}", format::thousands(hidden as u64))),
        Branch::Leaf | Branch::Open => None,
    }
}

fn name_cell(
    canvas: &mut Canvas,
    app: &App,
    style: &table::TableStyle,
    cell: &CellAt,
    row: &ProcessReading,
    shape: Shape,
    ink: u32,
) {
    let (arrow, rest) = layout::name_parts(app, cell.area, cell.row);
    let muted = style.ink_on(cell.look, theme::role_text_muted());
    if shape.branch.has_children() {
        outline::paint_disclosure(canvas, arrow, shape.branch == Branch::Open, muted);
    }
    let size = style.text_size;
    let notes: Vec<(String, u32)> = hidden_note(shape)
        .map(|note| (note, muted))
        .into_iter()
        .chain(row.dedicated_cores.then(|| {
            (
                crate::locale::text("dedicated cores").to_owned(),
                style.ink_on(cell.look, theme::tab_accent()),
            )
        }))
        .collect();
    let notes_width: i32 = notes
        .iter()
        .map(|(note, _)| app.text.measure(note, size) + NOTE_GAP)
        .sum();
    // The name gives way to its notes only down to half the cell: a name
    // says which process this is, which no note does.
    let name_room = (rest.width - notes_width).max(rest.width / 2).max(0);
    let name_width = app.text.measure(&row.process.name, size).min(name_room);
    app.text.draw_in(
        canvas,
        Rect::new(rest.x, rest.y, name_room, rest.height),
        Align::Left,
        &row.process.name,
        size,
        style.ink_on(cell.look, ink),
    );
    let mut x = rest.x + name_width;
    for (note, colour) in notes {
        x += NOTE_GAP;
        let area = Rect::new(x, rest.y, (rest.right() - x).max(0), rest.height);
        if area.is_empty() {
            break;
        }
        app.text
            .draw_in(canvas, area, Align::Left, &note, size, colour);
        x += app.text.measure(&note, size);
    }
}

pub fn process_pointer(app: &App) -> table::Pointer {
    let part = |control: Option<Control>| match control? {
        Control::Heading(column) => app
            .column_order
            .iter()
            .position(|each| *each == column)
            .map(Part::Heading),
        Control::ColumnDivider(index) => Some(Part::Divider(index)),
        Control::ScrollThumb => Some(Part::Thumb),
        Control::ScrollTrack => Some(Part::Track),
        Control::Row(pid) | Control::Disclosure(pid) => app
            .view
            .iter()
            .position(|row| row.process.pid == pid)
            .map(Part::Row),
        _ => None,
    };
    let hovered = app.hovered();
    let held = app
        .buttons
        .armed()
        .copied()
        .filter(|armed| Some(*armed) == hovered);
    table::Pointer {
        hovered: part(hovered),
        pressed: if app.scroll.held() {
            Some(Part::Thumb)
        } else {
            part(held)
        },
        resizing: app.widths.resizing(),
    }
}

fn scrollbar_pointer(app: &App, table: &table::Table, held: bool) -> table::Pointer {
    let on_thumb = app
        .pointer
        .is_some_and(|(x, y)| table.bar.thumb.holds(f64::from(x), f64::from(y)));
    table::Pointer {
        hovered: on_thumb.then_some(Part::Thumb),
        pressed: held.then_some(Part::Thumb),
        ..table::Pointer::default()
    }
}

/// Only the CPU column uses heat colouring, to support glancing down the column rather than
/// comparing figures.
fn cell_colour(column: Column, row: &ProcessReading) -> u32 {
    match column {
        Column::Name => theme::role_text_strong(),
        Column::User | Column::Status | Column::Launched => theme::role_text_muted(),
        Column::Cpu => match row.load {
            // A quarter of the machine is a lot for one process, so the scale
            // is read against that rather than against every core at once.
            Some(load) => theme::heat(load * 4.0),
            None => theme::role_text_muted(),
        },
        Column::Pid | Column::Nice | Column::Memory | Column::Threads => theme::role_text(),
    }
}

pub const PERFORMANCE_DRAW: WidgetSource = widget_source!(Draw);

fn performance(canvas: &mut Canvas, app: &App) {
    let page = layout::performance(app);
    canvas.clipped(page.viewport, |canvas| performance_page(canvas, app, &page));
    page_scrollbar(canvas, app, &page);
}

fn panel_area(panel: &layout::Meter) -> Rect {
    panel
        .title
        .union(panel.bar)
        .union(panel.readout)
        .union(panel.graph)
}

fn page_scrollbar(canvas: &mut Canvas, app: &App, page: &layout::Performance) {
    let style = layout::report_style();
    let on_thumb = app
        .pointer
        .is_some_and(|(x, y)| page.bar.thumb.holds(f64::from(x), f64::from(y)));
    let look = app.performance_scroll.look(style.scrollbar, on_thumb);
    match style.raised {
        Some(bevel) => page.bar.paint_raised(canvas, look, bevel),
        None => page.bar.paint(canvas, look),
    }
}

fn performance_page(canvas: &mut Canvas, app: &App, page: &layout::Performance) {
    let graphics = &app.reading.machine.graphics;
    let gpu_caption = graphics
        .name
        .as_deref()
        .unwrap_or(if graphics.adapters > 1 {
            locale::text("Preferred adapter history")
        } else {
            locale::text("GPU usage history")
        });
    let gpu_history_title =
        graphics_history_title(graphics.adapters, graphics.load.is_some(), gpu_caption);
    let vram_history_title = if graphics.memory.total > 0 {
        let usage = locale::message(
            "Usage history · {used} of {total}",
            &[
                ("used", &format::bytes(graphics.memory.used)),
                ("total", &format::bytes(graphics.memory.total)),
            ],
        );
        graphics_history_title(graphics.adapters, true, &usage)
    } else {
        graphics_history_title(graphics.adapters, false, locale::text("VRAM usage history"))
    };
    let standard = [
        (
            &page.cpu,
            locale::text("CPU usage"),
            locale::text("CPU usage history"),
            app.reading.machine.cpu_load,
            &app.cpu_history,
        ),
        (
            &page.memory,
            locale::text("Physical memory"),
            locale::text("Physical memory usage history"),
            app.memory_fraction(),
            &app.memory_history,
        ),
        (
            &page.gpu,
            locale::text("GPU"),
            gpu_history_title.as_str(),
            graphics.load,
            &app.gpu_history,
        ),
        (
            &page.vram,
            locale::text("VRAM"),
            vram_history_title.as_str(),
            app.vram_fraction(),
            &app.vram_history,
        ),
    ];
    for (panel, title, graph_title, fraction, history) in standard {
        if page.shows(panel_area(panel)) {
            meter_panel(canvas, app, panel, title, graph_title, fraction, history);
        }
    }
    if page.shows(panel_area(&page.network)) {
        network_panel(canvas, app, &page.network);
    }
    if page.shows(panel_area(&page.disk)) {
        disk_panel(canvas, app, page);
    }
    if page.shows(panel_area(&page.waiting)) {
        waiting_panel(canvas, app, &page.waiting);
    }

    // These usually stand inside the processor panel, under its reading, so
    // they are labelled the way that panel's history is: a quiet line naming
    // what is under it rather than a second heading of its own.
    Draw::new(canvas, &app.text).note(
        page.cores_title,
        &locale::msg1(
            "Each processor ({count})",
            "count",
            &page.core_cells.len().to_string(),
        ),
    );
    for (index, cell) in page.core_cells.iter().enumerate() {
        if !page.shows(*cell) {
            continue;
        }
        let load = app
            .reading
            .machine
            .core_load
            .get(index)
            .copied()
            .flatten()
            .unwrap_or(0.0);
        core_meter(
            canvas,
            &app.text,
            *cell,
            app.reading.machine.core_id(index),
            load,
        );
    }

    let memory = app.reading.machine.memory;
    // Unmeasured machine metrics render as dashes rather than zeros so an unmeasured machine does
    // not look like zero uptime, load, or memory.
    let measured = |figure: String| {
        if app.measuring() {
            figure
        } else {
            DASH.to_owned()
        }
    };
    let values = [
        [
            format::thousands(app.reading.processes.len() as u64),
            format::thousands(app.reading.threads),
            measured(format::thousands(app.reading.machine.running)),
            measured(format::thousands(app.reading.machine.processors() as u64)),
        ],
        [
            measured(format::mebibytes(memory.total)),
            measured(format::mebibytes(memory.used())),
            measured(format::mebibytes(memory.cached)),
            measured(format::mebibytes(memory.available)),
        ],
        [
            measured(format::duration(app.reading.machine.uptime)),
            // Aggregate working time across all processors since boot, rather than wall-clock
            // uptime.
            measured(format::duration(
                app.reading.machine.busy_ticks / TICKS_PER_SECOND.max(1),
            )),
            measured(format!(
                "{}  {}  {}",
                regional::decimal(app.reading.machine.load_average[0], 2),
                regional::decimal(app.reading.machine.load_average[1], 2),
                regional::decimal(app.reading.machine.load_average[2], 2)
            )),
            measured(format::bytes(memory.swap_used())),
        ],
    ];
    for ((figures, (title, labels)), values) in page.figures.iter().zip(FIGURE_BOXES).zip(values) {
        if page.shows(figures.frame) {
            let lines = std::array::from_fn(|i| (locale::text(labels[i]), values[i].as_str()));
            figure_box(canvas, &app.text, figures, locale::text(title), &lines);
        }
    }
    if page.shows(page.storage.frame) {
        storage_table(canvas, app, &page.storage);
        if app.storage_focused {
            canvas.stroke(page.storage.frame, 2, theme::field_edge_focused());
        }
    }

    // The selected bar is marked before its explanation floats over the page,
    // so the pixel under inspection remains unambiguous even in a dense graph.
    if let Some(selection) = app.hovered_history_selection() {
        let readings = app.history_readings(selection.metric);
        let chart =
            layout::history_chart(layout::page_graph(page, selection.metric), readings, 1.0);
        chart.paint_guide(
            canvas,
            layout::reading_at(readings, selection.back),
            chart.style().guide,
        );
        process_legend(canvas, app, selection);
    }
    disk_list(canvas, app);
}

/// What the disk card's caption says about the disk it is drawing, beside the
/// combobox that chose it: whatever the combobox does not already say. "Most
/// busy" names the disk only by number, so the caption gives its model.
pub fn disk_caption(app: &App) -> String {
    let Some(disk) = app.shown_disk() else {
        return match &app.disk_choice {
            DiskChoice::Disk(_) => crate::locale::text("This disk is not connected").to_owned(),
            DiskChoice::MostBusy if app.measuring() => {
                crate::locale::text("No disks were found").to_owned()
            }
            DiskChoice::MostBusy => String::new(),
        };
    };
    let mut parts = Vec::new();
    if app.disk_choice == DiskChoice::MostBusy {
        parts.push(disk.description().to_owned());
    }
    parts.push(disk.name.clone());
    if disk.size > 0 {
        parts.push(match disk.kind() {
            Some(kind) => format!("{} {kind}", format::bytes(disk.size)),
            None => format::bytes(disk.size),
        });
    }
    parts.join(" \u{b7} ")
}

pub fn disk_rates(disk: Option<&Disk>) -> (String, String) {
    (
        locale::msg1(
            "Read {rate}",
            "rate",
            &opt_rate(disk.and_then(|disk| disk.read_per_second)),
        ),
        locale::msg1(
            "Write {rate}",
            "rate",
            &opt_rate(disk.and_then(|disk| disk.written_per_second)),
        ),
    )
}

pub fn disk_reading(disk: Option<&Disk>) -> String {
    opt_percent(disk.and_then(|disk| disk.busy))
}

pub const DISK_TITLE: &str = "Disk busy time";

pub const DISK_PANEL_DRAW: WidgetSource = widget_source!(Draw);

fn disk_panel(canvas: &mut Canvas, app: &App, page: &layout::Performance) {
    let panel = &page.disk;
    let disk = app.shown_disk();
    let busy = disk.and_then(|disk| disk.busy);
    Draw::new(canvas, &app.text).heading(panel.title, locale::text(DISK_TITLE));
    segmented_meter(canvas, panel.bar, busy.unwrap_or(0.0));
    let (reading, lines) = disk_readout(panel.readout);
    let mut draw = Draw::new(canvas, &app.text);
    draw.readout(
        reading,
        &disk_reading(disk),
        theme::heat(busy.unwrap_or(0.0)),
    );
    let (read, write) = disk_rates(disk);
    match lines.as_slice() {
        [both] => {
            draw.note(*both, &format!("{read} \u{b7} {write}"));
        }
        [first, second] => {
            draw.note(*first, &read);
            draw.note(*second, &write);
        }
        _ => {}
    }
    disk_chooser(canvas, app, page.disk_chooser);
    Draw::new(canvas, &app.text).note(panel.graph_title, &disk_caption(app));
    history_graph(canvas, &app.text, panel.graph, &app.disk_history);
}

/// Lays out the disk readout and 2/1/0 rate lines to fit height, centering them as one group so
/// rates stay anchored under the figure they explain.
pub fn disk_readout(readout: Rect) -> (Rect, Vec<Rect>) {
    const LINE: i32 = 15;
    const READING: i32 = 34;
    let lines = if readout.height >= READING + LINE * 2 {
        2
    } else if readout.height >= READING + LINE {
        1
    } else {
        return (readout, Vec::new());
    };
    let group = READING + LINE * lines;
    let top = readout.y + (readout.height - group) / 2;
    let reading = Rect::new(readout.x, top, readout.width, READING);
    let rows = (0..lines)
        .map(|index| {
            Rect::new(
                readout.x,
                reading.bottom() + index * LINE,
                readout.width,
                LINE,
            )
        })
        .collect();
    (reading, rows)
}

fn sunken(canvas: &mut Canvas, area: Rect, face: u32, state: skin::State) {
    let well = looks::bevelled(looks::widget().rest(looks::colour(face)), theme::bevel());
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::field(canvas, theme, looks::area(area), &well, state);
    });
}

pub const DISK_CHOOSER_DRAW: WidgetSource = widget_source!(Draw);

fn disk_chooser(canvas: &mut Canvas, app: &App, area: Rect) {
    chooser_field(
        canvas,
        app,
        area,
        &app.disk_chooser_text(),
        app.disk_chooser.is_open(),
        app.hovered() == Some(Control::DiskChooser),
    );
}

fn chooser_field(
    canvas: &mut Canvas,
    app: &App,
    area: Rect,
    words: &str,
    open: bool,
    hovered: bool,
) {
    if area.is_empty() {
        return;
    }
    let _control = seeddesk_app_drawing::shown_text::control();
    sunken(
        canvas,
        area,
        if hovered || open {
            theme::role_row_hovered()
        } else {
            theme::role_field()
        },
        skin::State::REST.hovered(hovered).pressed(open),
    );
    if open {
        canvas.stroke(area, 1, theme::field_edge_focused());
    }
    let inside = area.inset(theme::bevel_depth());
    let (label, arrow) = inside.split_right(layout::CHOOSER_ARROW_WIDTH);
    app.text.draw_in(
        canvas,
        label.inset_xy(theme::CELL_PADDING, 0),
        Align::Left,
        words,
        theme::text_size(),
        theme::role_text(),
    );
    // The same small triangle a sorted column wears, pointing the way the
    // list opens.
    table::sort_mark(canvas, arrow, false, theme::role_text_muted());
}

pub fn disk_option_figure(app: &App, option: usize) -> Option<String> {
    let disk = match option.checked_sub(1) {
        Some(index) => app.reading.machine.disks.get(index)?,
        None => app.busiest_disk()?,
    };
    Some(disk_reading(Some(disk)))
}

pub const DISK_LIST_DRAW: WidgetSource = widget_source!(Draw);

fn disk_list(canvas: &mut Canvas, app: &App) {
    if !app.disk_chooser.is_open() {
        return;
    }
    chooser_list(
        canvas,
        app,
        &layout::disk_list(app),
        app.selected_disk_option(),
        app.disk_chooser.highlighted(),
        |option| app.disk_option_label(option),
        |option| disk_option_figure(app, option),
        layout::DISK_LIST_FIGURE_WIDTH,
    );
}

/// One open combobox list of this window: each option's words, and a figure
/// at its right where `figure` gives one.
#[allow(clippy::too_many_arguments)]
fn chooser_list(
    canvas: &mut Canvas,
    app: &App,
    list: &seeddesk_app_ui::combobox::List,
    selected: usize,
    highlighted: usize,
    label: impl Fn(usize) -> String,
    figure: impl Fn(usize) -> Option<String>,
    figure_width: i32,
) {
    let _control = seeddesk_app_drawing::shown_text::control();
    let frame = Rect::from(list.frame);
    menu::drop_shadow(canvas, frame, 1.0);
    let panel = looks::bevelled(
        looks::widget().rest(looks::colour(theme::role_process_legend())),
        theme::bevel(),
    );
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::menu_panel(canvas, theme, looks::area(frame), &panel);
    });
    canvas.clipped(frame.inset(theme::bevel_depth()), |canvas| {
        for (option, row) in list.shown() {
            let row = Rect::from(row);
            let lit = option == highlighted;
            let item = looks::widget().hover(looks::colour(theme::row_selected()));
            looks::paint(canvas, 1.0, |canvas, theme| {
                skin::menu_item(
                    canvas,
                    theme,
                    looks::area(row),
                    &item,
                    skin::State::REST.hovered(lit).selected(option == selected),
                );
            });
            if option == selected {
                canvas.fill(
                    Rect::new(row.x, row.y + 3, 2, (row.height - 6).max(0)),
                    theme::tab_accent(),
                );
            }
            let inner = row.inset_xy(theme::CELL_PADDING, 0);
            let (words, figure_area) = inner.split_right(figure_width);
            app.text.draw_in(
                canvas,
                words,
                Align::Left,
                &label(option),
                theme::text_size(),
                if lit {
                    theme::text_selected()
                } else {
                    theme::role_text()
                },
            );
            if let Some(busy) = figure(option) {
                app.text.draw_in(
                    canvas,
                    figure_area,
                    Align::Right,
                    &busy,
                    theme::small_text_size(),
                    if lit {
                        theme::text_selected()
                    } else {
                        theme::role_text_muted()
                    },
                );
            }
        }
        if list.scrolls() {
            let track = Rect::new(
                frame.right() - theme::bevel_depth() - 3,
                frame.y,
                3,
                frame.height,
            )
            .inset_xy(0, theme::bevel_depth());
            // A thin floating thumb in the lit colour, since a list this
            // small is held by its rows rather than by its scrollbar.
            ScrollView::at(list.first)
                .bar(track, Extent::new(list.count(), list.rows))
                .paint(
                    canvas,
                    Look {
                        track: None,
                        radius: seeddesk_ui::appearance::theme::with(|t| {
                            t.shape.widgets.task_manager_panel_radius
                        }),
                        ..Look::standard()
                    }
                    .lit(),
                );
        }
    });
}

/// The card's title, in the words a person reads it in, and shorter forms for
/// a card too narrow for them. What the kernel calls it — `full avg10` I/O
/// pressure — is said where the figure is explained, not on the card.
pub const WAITING_TITLES: [&str; 3] = [
    "Time everything waited on disks",
    "Waiting on disks",
    "Disk waits",
];
/// Said after the title where there is room, since the figure is a recent
/// average rather than a moment.
pub const WAITING_WINDOW: &str = "last 10 seconds";
pub const WAITING_UNAVAILABLE: &str = "Not reported by this system";

pub fn waiting_title(text: &Text, width: i32) -> &'static str {
    WAITING_TITLES
        .iter()
        .copied()
        .map(crate::locale::text)
        .find(|title| text.measure(title, theme::heading_text_size()) <= width)
        .unwrap_or(crate::locale::text(
            WAITING_TITLES[WAITING_TITLES.len() - 1],
        ))
}

/// What the waiting card's reading says. Never a zero for a kernel that did
/// not say: that would read as a machine that waited on nothing.
pub fn waiting_reading(pressure: Option<f64>) -> String {
    opt_percent(pressure)
}

pub const WAITING_PANEL_DRAW: WidgetSource = widget_source!(Draw);

fn waiting_panel(canvas: &mut Canvas, app: &App, panel: &Meter) {
    let pressure = app.reading.machine.io_pressure;
    let title = waiting_title(&app.text, panel.title.width);
    let drawn = Draw::new(canvas, &app.text).heading(panel.title, title);
    let window = locale::msg1("· {window}", "window", locale::text(WAITING_WINDOW));
    let rest = Rect::new(
        drawn.right() + theme::role_gap(),
        panel.title.y,
        panel.title.right() - drawn.right() - theme::role_gap(),
        panel.title.height,
    );
    if app.text.measure(&window, theme::small_text_size()) <= rest.width {
        Draw::new(canvas, &app.text).note(rest, &window);
    }
    segmented_meter(canvas, panel.bar, pressure.unwrap_or(0.0));
    Draw::new(canvas, &app.text).readout(
        panel.readout,
        &waiting_reading(pressure),
        theme::pressure_heat(pressure.unwrap_or(0.0)),
    );
    let chart = history_graph(canvas, &app.text, panel.graph, &app.pressure_history);
    if pressure.is_none() && app.measuring() {
        chart.paint_empty(canvas, &app.text, locale::text(WAITING_UNAVAILABLE));
    }
}

/// Shared by painting and semantic inspection so reported cell text matches what is painted. Uses
/// the disk activity list's Disk N numbering, falling back to model alone if unlisted to avoid
/// misnumbering.
pub fn storage_cell_text(
    column: StorageColumn,
    number: Option<usize>,
    drive: &SolidStateDrive,
) -> String {
    match column {
        StorageColumn::Drive => {
            let mut parts = Vec::with_capacity(3);
            if let Some(number) = number {
                parts.push(locale::msg1("Disk {number}", "number", &number.to_string()));
            }
            parts.push(drive.model.clone());
            parts.push(if drive.size > 0 {
                format!("{} {}", format::bytes(drive.size), drive.kind.label())
            } else {
                drive.kind.label().to_owned()
            });
            parts.join(" \u{b7} ")
        }
        StorageColumn::LifetimeWrites => or_dash(drive.lifetime_writes, format::bytes),
        StorageColumn::RatedLifeLeft => or_dash(drive.endurance_used_percent, |used| {
            if used >= 100 {
                locale::text("Rated limit reached").to_owned()
            } else {
                format!("{}%", 100 - used)
            }
        }),
        StorageColumn::WritesPerPoweredDay => {
            or_dash(drive.writes_per_powered_day(), format::bytes)
        }
        StorageColumn::AtLifetimeRate => match drive.endurance_estimate() {
            EnduranceEstimate::NotReported => DASH.to_owned(),
            EnduranceEstimate::NotEnoughWear => locale::text("Not enough wear").to_owned(),
            EnduranceEstimate::RatedEnduranceReached => {
                locale::text("Rated limit reached").to_owned()
            }
            EnduranceEstimate::Remaining(seconds) => powered_span(seconds),
        },
        StorageColumn::Status => match (drive.health, drive.media_errors) {
            (_, Some(errors)) if errors > 0 => {
                locale::msg1("{count} media errors", "count", &format::thousands(errors))
            }
            (Health::Warning, _) => locale::text("Drive warning").to_owned(),
            (Health::NoWarning, _) => locale::text("No warning reported").to_owned(),
            (Health::Unknown, _) => locale::text("Not reported").to_owned(),
        },
    }
}

fn powered_span(seconds: u64) -> String {
    const DAY: u64 = 86_400;
    const YEAR: u64 = 365 * DAY;
    let (key, count) = if seconds < 2 * DAY {
        (
            "~{count} powered hours",
            regional::integer(seconds.div_ceil(3600).max(1)),
        )
    } else if seconds < 2 * YEAR {
        (
            "~{count} powered days",
            regional::integer(seconds.div_ceil(DAY)),
        )
    } else {
        (
            "~{count} powered years",
            regional::decimal(seconds as f64 / YEAR as f64, 1),
        )
    };
    locale::msg1(key, "count", &count)
}

pub const STORAGE_DRAW: WidgetSource = widget_source!(Draw);

fn storage_table(canvas: &mut Canvas, app: &App, table: &StorageTable) {
    if table.frame.is_empty() {
        return;
    }
    let style = layout::report_style();
    let drives = app.reading.machine.solid_state_drives.as_deref();
    let empty = match drives {
        None => Some(locale::text(
            "Storage lifetime data is not available from this machine.",
        )),
        Some([]) => Some(locale::text(
            "No built-in solid-state drives were reported.",
        )),
        Some(_) => None,
    };
    paint_report_table(
        canvas,
        app,
        table.frame,
        table.title,
        locale::text("Storage lifetime"),
        table.note,
        locale::text("Drive-reported host writes · rated life is not a failure date · time uses powered-on hours"),
        &table.table,
        &layout::storage_columns(),
        app.storage_scroll.held(),
        empty,
        |canvas, cell| {
            let (Some(drive), Some(column)) = (
                drives.and_then(|drives| drives.get(cell.row)),
                StorageColumn::ALL.get(cell.column),
            ) else {
                return;
            };
            let ink = storage_cell_ink(*column, drive, app.reading.machine.storage_freshness);
            cell.write(
                canvas,
                &app.text,
                &style,
                &storage_cell_text(*column, drive_number(app, drive), drive),
                ink,
            );
        },
    );
    let mut draw = Draw::new(canvas, &app.text);
    for (area, words) in storage_freshness(app, table.freshness) {
        draw.note(area, &words);
    }
}

pub fn storage_cell_ink(
    column: StorageColumn,
    drive: &SolidStateDrive,
    freshness: crate::storage::StorageFreshness,
) -> u32 {
    let warning = match column {
        StorageColumn::Status => {
            drive.health == Health::Warning || drive.media_errors.is_some_and(|errors| errors > 0)
        }
        StorageColumn::RatedLifeLeft | StorageColumn::AtLifetimeRate => {
            drive.endurance_used_percent.is_some_and(|used| used >= 100)
        }
        _ => false,
    };
    if warning {
        theme::role_text_error()
    } else if freshness.retained() {
        theme::role_text_muted()
    } else if column == StorageColumn::Drive {
        theme::role_text_strong()
    } else {
        theme::role_text()
    }
}

/// Painting and inspection use the same wrapped status and rectangles.
pub fn storage_freshness(app: &App, area: Rect) -> Vec<(Rect, String)> {
    let words = storage_freshness_text(
        app.reading.machine.storage_freshness,
        &app.time_zone,
        app.wall_seconds(),
    );
    seeddesk_app_drawing::text::wrap(&app.text, &words, area.width, theme::small_text_size())
        .into_iter()
        .enumerate()
        .map(|(line, words)| {
            (
                Rect::new(
                    area.x,
                    area.y + line as i32 * theme::row_height(),
                    area.width,
                    theme::row_height(),
                )
                .intersect(area),
                words,
            )
        })
        .collect()
}

fn storage_freshness_text(
    value: crate::storage::StorageFreshness,
    zone: &seeddesk_app_services::localtime::TimeZone,
    now: u64,
) -> String {
    use crate::storage::FreshnessState;
    use seeddesk_app_services::localtime;
    let time = |taken: u64| {
        let taken = i64::try_from(taken).unwrap_or(i64::MAX);
        let now = i64::try_from(now).unwrap_or(i64::MAX);
        if localtime::format_day_fixed(taken, zone) == localtime::format_day_fixed(now, zone) {
            localtime::clock(taken, zone)
        } else {
            localtime::format(taken, zone)
        }
    };
    let prefix = value.last_success.map_or_else(
        || locale::text("Storage lifetime data is not available from this machine.").to_owned(),
        |taken| locale::msg1("Last read at {time}.", "time", &time(taken)),
    );
    match (value.state, value.failed_since, value.stopped_at) {
        (FreshnessState::WorkerStopped, _, Some(stopped)) => locale::message(
            "{prefix} Storage checking stopped at {time}.",
            &[("prefix", &prefix), ("time", &time(stopped))],
        ),
        (FreshnessState::NotYetRead | FreshnessState::CollectionFailed, Some(failed), _) => {
            locale::message(
                "{prefix} The disk service has not answered since {time}.",
                &[("prefix", &prefix), ("time", &time(failed))],
            )
        }
        _ => prefix,
    }
}

pub fn drive_number(app: &App, drive: &SolidStateDrive) -> Option<usize> {
    app.reading.machine.disk_number(drive.device.as_deref()?)
}

/// A graph caption that distinguishes an idle counter from one the graphics
/// driver does not expose at all.
pub fn graphics_history_title(adapters: u32, available: bool, ordinary: &str) -> String {
    if adapters == 0 {
        crate::locale::text("No graphics adapter").to_owned()
    } else if !available {
        crate::locale::text("Not reported by selected graphics driver").to_owned()
    } else {
        ordinary.to_owned()
    }
}

pub fn process_legend_name(row: &HistoricalProcess) -> String {
    format!("{} ({})", row.name, row.pid)
}

pub fn process_legend_value(metric: ProcessMetric, row: &HistoricalProcess) -> String {
    match metric {
        ProcessMetric::Cpu => or_dash(row.cpu, format::fine_percent),
        ProcessMetric::Memory => format::bytes(row.memory),
        ProcessMetric::Gpu => opt_percent(row.gpu),
        ProcessMetric::Vram => or_dash(row.vram, format::bytes),
        ProcessMetric::Network => opt_rate(
            row.received
                .zip(row.sent)
                .map(|(received, sent)| received.saturating_add(sent)),
        ),
        // Across every disk: a process's storage use is not counted per disk.
        ProcessMetric::Disk => opt_rate(
            row.disk_read
                .zip(row.disk_written)
                .map(|(read, written)| read.saturating_add(written)),
        ),
        ProcessMetric::DiskWait => or_dash(row.disk_waited, |waited| {
            format!("{} s", regional::decimal(waited, 2))
        }),
    }
}

pub fn process_legend_unassigned_value(network: crate::system::ProcessNetwork) -> String {
    format::rate(network.total_per_second())
}

pub fn process_legend_title(metric: ProcessMetric, taken: u64, now: u64) -> String {
    format!("{} — {}", metric.title(), format::ago(taken, now))
}

/// Returns the graph sample's own machine-wide (or selected `disk`) total, not a sum of the bounded
/// retained process rows.
pub fn process_legend_total(metric: ProcessMetric, sample: &Sample, disk: Option<&str>) -> String {
    match metric {
        ProcessMetric::Cpu | ProcessMetric::Memory | ProcessMetric::Gpu | ProcessMetric::Vram => {
            let value = match metric {
                ProcessMetric::Cpu => opt_percent(sample.cpu),
                ProcessMetric::Memory => format::percent(sample.memory),
                ProcessMetric::Gpu => opt_percent(sample.gpu),
                ProcessMetric::Vram => opt_percent(sample.vram),
                _ => unreachable!(),
            };
            locale::msg1("Total: {value}", "value", &value)
        }
        ProcessMetric::Network => locale::message(
            "Total: receive {received} · send {sent}",
            &[
                ("received", &opt_rate(sample.received)),
                ("sent", &opt_rate(sample.sent)),
            ],
        ),
        ProcessMetric::Disk => {
            let reading = disk.and_then(|name| sample.disks.iter().find(|disk| disk.name == name));
            locale::message(
                "Busy {busy} · read {read} · write {write}",
                &[
                    ("busy", &opt_percent(reading.and_then(|disk| disk.busy))),
                    ("read", &opt_rate(reading.and_then(|disk| disk.read))),
                    ("write", &opt_rate(reading.and_then(|disk| disk.written))),
                ],
            )
        }
        ProcessMetric::DiskWait => locale::msg1(
            "Everything waited on disks {percent} of the time",
            "percent",
            &opt_percent(sample.pressure),
        ),
    }
}

/// The line standing in for every process below the first ten.
pub fn process_legend_remainder(remaining: usize) -> String {
    locale::msg1(
        "And {count} more",
        "count",
        &format::thousands(u64::try_from(remaining).unwrap_or(u64::MAX)),
    )
}

pub fn process_legend_empty(metric: ProcessMetric, recorded: bool) -> &'static str {
    locale::text(match (recorded, metric) {
        (true, ProcessMetric::Gpu) => "No per-process GPU activity was measured",
        (true, ProcessMetric::Vram) => "No processes held graphics memory",
        (true, ProcessMetric::Network) => "No network activity",
        (true, ProcessMetric::Cpu | ProcessMetric::Memory) => "No processes were running",
        (true, ProcessMetric::Disk) => "No process read from or wrote to a disk",
        (true, ProcessMetric::DiskWait) => "No process waited for a disk",
        (false, ProcessMetric::Gpu) => "GPU process use is not reported by this driver",
        (false, ProcessMetric::Vram) => {
            "Graphics-memory process use is not reported by this driver"
        }
        (false, ProcessMetric::Network) => "Network activity was not recorded",
        (false, ProcessMetric::Cpu | ProcessMetric::Memory) => "No process details for this sample",
        (false, ProcessMetric::Disk) => "Disk activity was not recorded per process",
        (false, ProcessMetric::DiskWait) => "Waiting was not recorded per process",
    })
}

/// Colours process load on the 1/4-machine heat scale and renders unmeasured values muted.
fn process_legend_value_colour(metric: ProcessMetric, row: &HistoricalProcess) -> Option<u32> {
    let load = match metric {
        ProcessMetric::Cpu => row.cpu,
        ProcessMetric::Gpu => row.gpu,
        ProcessMetric::Memory
        | ProcessMetric::Vram
        | ProcessMetric::Network
        | ProcessMetric::Disk
        | ProcessMetric::DiskWait => return None,
    };
    Some(load.map_or(theme::role_text_muted(), |load| theme::heat(load * 4.0)))
}

pub const PROCESS_LEGEND_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn process_legend_readout(
    app: &App,
    selection: HistorySelection,
    breakdown: &ProcessBreakdown<'_>,
) -> Readout {
    let metric = selection.metric;
    let mut rows = Vec::with_capacity(breakdown.lines());
    if !breakdown.recorded || (breakdown.rows.is_empty() && breakdown.unassigned_network.is_none())
    {
        rows.push(Row::note(process_legend_empty(metric, breakdown.recorded)));
    } else {
        for row in &breakdown.rows {
            let line = Row::new(process_legend_name(row), process_legend_value(metric, row));
            rows.push(match process_legend_value_colour(metric, row) {
                Some(colour) => line.coloured(colour),
                None => line,
            });
        }
        if breakdown.remaining > 0 {
            rows.push(Row::note(process_legend_remainder(breakdown.remaining)));
        }
        if let Some(unassigned) = breakdown.unassigned_network {
            rows.push(Row::new(
                crate::locale::text("Unassigned traffic"),
                process_legend_unassigned_value(unassigned),
            ));
        }
    }
    Readout {
        heading: Some(process_legend_title(
            metric,
            breakdown.sample.taken,
            app.wall_seconds(),
        )),
        lead: Some(process_legend_total(
            metric,
            breakdown.sample,
            app.shown_disk().map(|disk| disk.name.as_str()),
        )),
        rows,
    }
}

fn process_legend(canvas: &mut Canvas, app: &App, selection: HistorySelection) {
    let Some(breakdown) = app.process_breakdown(selection) else {
        return;
    };
    let readout = process_legend_readout(app, selection, &breakdown);
    layout::process_legend(app, selection, &readout).paint(canvas, &app.text);
}

pub const METER_PANEL_DRAW: WidgetSource = widget_source!(Draw);

fn meter_panel(
    canvas: &mut Canvas,
    app: &App,
    panel: &Meter,
    title: &str,
    graph_title: &str,
    fraction: Option<f64>,
    history: &History,
) {
    Draw::new(canvas, &app.text).heading(panel.title, title);
    segmented_meter(canvas, panel.bar, fraction.unwrap_or(0.0));
    let mut draw = Draw::new(canvas, &app.text);
    draw.readout(
        panel.readout,
        &opt_percent(fraction),
        theme::heat(fraction.unwrap_or(0.0)),
    );
    draw.note(panel.graph_title, graph_title);
    history_graph(canvas, &app.text, panel.graph, history);
}

/// The top of the shared network scale. Powers of two keep it steady while a
/// rate moves around and make the binary byte units in its caption exact.
pub fn network_scale(history: &NetworkHistory, received: Option<u64>, sent: Option<u64>) -> u64 {
    history
        .peak()
        .max(received.unwrap_or(0))
        .max(sent.unwrap_or(0))
        .max(1024)
        .checked_next_power_of_two()
        .unwrap_or(u64::MAX)
}

/// Network has two honest readings rather than one invented percentage: both
/// rates share one autoscaling graph and the meter shows the busier direction
/// against that same stated scale.
pub const NETWORK_PANEL_DRAW: WidgetSource = widget_source!(Draw);

fn network_panel(canvas: &mut Canvas, app: &App, panel: &Meter) {
    let network = app.reading.machine.network;
    let scale = network_scale(
        &app.network_history,
        network.received_per_second,
        network.sent_per_second,
    );
    Draw::new(canvas, &app.text).heading(panel.title, locale::text("Network"));
    let activity = match (network.received_per_second, network.sent_per_second) {
        (Some(received), Some(sent)) => Some(received.max(sent)),
        (Some(rate), None) | (None, Some(rate)) => Some(rate),
        (None, None) => None,
    }
    .map(|rate| rate as f64 / scale as f64);
    segmented_meter(canvas, panel.bar, activity.unwrap_or(0.0));
    let (receive_area, send_area) = panel.readout.split_top(panel.readout.height / 2);
    let receive_text = format!("↓ {}", opt_rate(network.received_per_second));
    let send_text = format!("↑ {}", opt_rate(network.sent_per_second));
    let graph_title = if network.interfaces == 0 {
        locale::text("No network adapters").to_owned()
    } else {
        locale::msg1(
            "Traffic history · scale {scale}",
            "scale",
            &format::rate(scale),
        )
    };
    let mut draw = Draw::new(canvas, &app.text);
    draw.left(
        receive_area,
        &receive_text,
        theme::small_text_size(),
        theme::NETWORK_RECEIVE,
    );
    draw.left(
        send_area,
        &send_text,
        theme::small_text_size(),
        theme::NETWORK_SEND,
    );
    draw.note(panel.graph_title, &graph_title);
    network_graph(canvas, &app.text, panel.graph, &app.network_history, scale);
}

pub const METER_DRAW: WidgetSource = widget_source!(Draw);

fn segmented_meter(canvas: &mut Canvas, area: Rect, fraction: f64) {
    theme::bevel().sunken(canvas, area, theme::role_meter_off());
    let inside = area.inset(theme::bevel_depth() + 1);
    if inside.is_empty() {
        return;
    }
    const SEGMENT: i32 = 3;
    const SPACING: i32 = 2;
    let step = SEGMENT + SPACING;
    let segments = ((inside.height + SPACING) / step).max(1);
    let fraction = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let lit = (fraction * f64::from(segments)).round() as i32;
    canvas.clipped(inside, |canvas| {
        for index in 0..lit.clamp(0, segments) {
            canvas.fill(
                Rect::new(
                    inside.x,
                    inside.bottom() - (index + 1) * step + SPACING,
                    inside.width,
                    SEGMENT,
                ),
                theme::role_meter_on(),
            );
        }
    });
}

pub const CORE_METER_DRAW: WidgetSource = widget_source!(Draw);

fn core_meter(canvas: &mut Canvas, text: &Text, area: Rect, index: usize, load: f64) {
    theme::bevel().sunken(canvas, area, theme::role_meter_off());
    let inside = area.inset(theme::bevel_depth());
    if inside.is_empty() {
        return;
    }
    let (label, bar) = inside.split_left((inside.width / 3).clamp(0, 18));
    let load = if load.is_finite() {
        load.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = (f64::from(bar.width) * load).round() as i32;
    canvas.fill(
        Rect::new(bar.x, bar.y, filled.clamp(0, bar.width), bar.height),
        theme::role_meter_on(),
    );
    if label.width >= 12 {
        text.draw_in(
            canvas,
            label,
            Align::Centre,
            &index.to_string(),
            theme::small_text_size(),
            theme::role_text_muted(),
        );
    }
}

/// Returns up to `columns` points from `history`, oldest first, with x indexed from 0 at the oldest
/// retained sample.
pub fn history_points(history: &History, columns: i32) -> Vec<(f64, f64)> {
    let readings = history.samples();
    let shown = readings.min(usize::try_from(columns).unwrap_or(0));
    (0..shown)
        .rev()
        .filter_map(|back| {
            let value = history.sample(back)?;
            Some(((readings - 1 - back) as f64, value))
        })
        .collect()
}

/// History series styling: filled columns with a lit top edge that remains visible above the floor
/// whenever the reading is > 0.
pub const HISTORY_SERIES_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn history_series<'a>(name: &'a str, points: &'a [(f64, f64)]) -> Series<'a> {
    Series::new(
        name,
        theme::GRAPH_FILL,
        series::Look::Bars {
            width: 1.0,
            cap: Some((theme::GRAPH_LINE, 1)),
            least: 1,
            mirrored: false,
        },
        points,
    )
}

fn history_graph(canvas: &mut Canvas, text: &Text, graph: Rect, history: &History) -> Chart {
    let chart = layout::history_chart(graph, history.samples(), 1.0);
    chart.paint(canvas, text, None);
    let points = history_points(history, chart.plot.width);
    chart.paint_series(canvas, &history_series("", &points));
    chart
}

/// Returns [rx, tx] points up to `columns` wide (oldest first, aligned like `history_points`),
/// leaving gaps for unmeasured seconds.
pub fn network_points(history: &NetworkHistory, columns: i32) -> [Vec<(f64, f64)>; 2] {
    let readings = history.samples();
    let shown = readings.min(usize::try_from(columns).unwrap_or(0));
    let mut traces = [Vec::with_capacity(shown), Vec::with_capacity(shown)];
    for back in (0..shown).rev() {
        let Some((received, sent)) = history.sample(back) else {
            continue;
        };
        let at = (readings - 1 - back) as f64;
        for (trace, rate) in traces.iter_mut().zip([received, sent]) {
            trace.push((at, rate.map_or(f64::NAN, |rate| rate as f64)));
        }
    }
    traces
}

pub const NETWORK_SERIES_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn network_series<'a>(
    names: [&'a str; 2],
    points: &'a [Vec<(f64, f64)>; 2],
) -> [Series<'a>; 2] {
    let look = series::Look::Steps {
        width: 1.0,
        least: 1,
    };
    [
        Series::new(names[0], theme::NETWORK_RECEIVE, look, &points[0]),
        Series::new(names[1], theme::NETWORK_SEND, look, &points[1]),
    ]
}

fn network_graph(
    canvas: &mut Canvas,
    text: &Text,
    graph: Rect,
    history: &NetworkHistory,
    scale: u64,
) {
    let chart = layout::history_chart(graph, history.samples(), scale as f64);
    chart.paint(canvas, text, None);
    let points = network_points(history, chart.plot.width);
    for trace in network_series(["", ""], &points) {
        chart.paint_series(canvas, &trace);
    }
}

pub const FIGURES_DRAW: WidgetSource = widget_source!(Draw);

fn figure_box(
    canvas: &mut Canvas,
    text: &Text,
    figures: &Figures,
    title: &str,
    lines: &[(&str, &str); 4],
) {
    sunken(
        canvas,
        figures.frame,
        theme::role_chrome(),
        skin::State::REST,
    );
    Draw::new(canvas, text).heading(figures.title, title);
    canvas.clipped(figures.body, |canvas| {
        let mut draw = Draw::new(canvas, text);
        for (index, (label, value)) in lines.iter().enumerate() {
            let line = figures.line(index);
            let (name, figure) = line.split_left(line.width / 2);
            draw.note(name, label);
            draw.text(
                figure,
                Align::Right,
                value,
                theme::small_text_size(),
                theme::role_text(),
            );
        }
    });
}

fn question(canvas: &mut Canvas, app: &App) {
    if let Some(question) = app.laid_out_question() {
        question.paint(canvas, &app.text);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn storage_status_has_the_decided_text_with_dates_only_for_earlier_days() {
        use crate::storage::{FreshnessState as State, StorageFreshness};
        let zone = seeddesk_app_services::localtime::TimeZone::utc();
        let taken = 1_700_000_000;
        for (now, read, failed, stopped) in [
            (taken + 3600, "22:13", "22:14", "22:15"),
            (
                taken + 90_000,
                "2023-11-14 22:13",
                "2023-11-14 22:14",
                "2023-11-14 22:15",
            ),
        ] {
            for (state, last_success, failed_since, stopped_at, expected) in [
                (State::Available, Some(taken), None, None,
                    format!("Last read at {read}.")),
                (State::CollectionFailed, Some(taken), Some(taken + 60), None,
                    format!("Last read at {read}. The disk service has not answered since {failed}.")),
                (State::WorkerStopped, Some(taken), Some(taken + 60), Some(taken + 120),
                    format!("Last read at {read}. Storage checking stopped at {stopped}.")),
                (State::NotYetRead, None, Some(taken + 60), None,
                    format!("Storage lifetime data is not available from this machine. The disk service has not answered since {failed}.")),
            ] {
                let actual = seeddesk_app_services::regional::with_preferences(&Default::default(), || super::storage_freshness_text(StorageFreshness {
                    state, last_success, failed_since, stopped_at,
                }, &zone, now));
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn retained_storage_values_are_muted_but_drive_warnings_keep_their_warning_colour() {
        use crate::storage::{FreshnessState, StorageFreshness};
        let mut drive = SolidStateDrive {
            device: Some("nvme0n1".into()),
            model: "Fixture SSD".into(),
            size: 1000,
            kind: Kind::Nvme,
            lifetime_writes: Some(700),
            endurance_used_percent: Some(20),
            power_on_seconds: Some(3600),
            available_spare_percent: None,
            media_errors: Some(0),
            health: Health::NoWarning,
        };
        let freshness = StorageFreshness {
            stopped_at: None,
            last_success: Some(100),
            failed_since: Some(200),
            state: FreshnessState::CollectionFailed,
        };
        for column in StorageColumn::ALL {
            assert_eq!(
                super::storage_cell_ink(column, &drive, freshness),
                theme::role_text_muted()
            );
        }
        drive.health = Health::Warning;
        assert_eq!(
            super::storage_cell_ink(StorageColumn::Status, &drive, freshness),
            theme::role_text_error()
        );
        drive.endurance_used_percent = Some(100);
        assert_eq!(
            super::storage_cell_ink(StorageColumn::RatedLifeLeft, &drive, freshness),
            theme::role_text_error()
        );
    }

    include!("style_gallery.rs");
    use super::{
        cell_text, disk_caption, disk_rates, disk_readout, drive_number, frame,
        graphics_history_title, history_graph, network_graph, network_scale, process_legend_empty,
        process_legend_name, process_legend_readout, process_legend_remainder,
        process_legend_title, process_legend_total, process_legend_value, segmented_meter,
        stall_cell_text, storage_cell_text, waiting_reading, waiting_title, WAITING_TITLES,
    };
    use crate::app::{
        App, Column, Control, History, HistorySelection, NetworkHistory, ProcessMetric,
        StallColumn, StorageColumn, Tab,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::history::ProcessHistory;
    use crate::layout;
    use crate::record::{HistoricalProcess, Sample};
    use crate::stalls::{BuildSummary, Finding as StallFinding};
    use crate::storage::{Health, Kind, SolidStateDrive};
    use crate::system::{Process, ProcessReading, State};
    use crate::test_support::{disk, nvme_drive_smart, text, unmeasured_app};
    use crate::theme;
    use seeddesk_app_services::localtime::TimeZone;
    use seeddesk_app_ui::stall::{
        FrameChange, FrameDistribution, FrameOccurrence, FrameSite, FrameStage, FrameStageSummary,
        FrameStageTiming, FrameTrigger, FrameView, LATENCY_BUCKETS,
    };
    use seeddesk_app_widgets::controls::{ButtonStyle, Look as ButtonLook};
    use seeddesk_app_widgets::table;
    use seeddesk_ui::ButtonState;

    struct Window {
        bytes: Vec<u8>,
        width: i32,
        height: i32,
    }

    /// What a test painted last is the picture of it, kept when
    /// `SEEDDESK_APP_FRAME_DIR` asks for pictures. A test already failing is
    /// left to report its own failure.
    impl Drop for Window {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                seeddesk_app_media::frame_png::keep(&self.bytes, self.width, self.height, 1);
            }
        }
    }

    impl Window {
        fn new(width: i32, height: i32) -> Self {
            Self {
                bytes: vec![0; usize::try_from(width * height * 4).expect("a test window")],
                width,
                height,
            }
        }

        #[track_caller]
        fn render(app: &App) -> Self {
            let mut window = Self::new(app.width, app.height);
            frame(&mut window.canvas(), app);
            window
        }

        fn canvas(&mut self) -> Canvas<'_> {
            Canvas::new(&mut self.bytes, self.width, self.height, 1)
        }

        fn pixel(&self, x: i32, y: i32) -> u32 {
            let index = (usize::try_from(y).unwrap_or(0)
                * usize::try_from(self.width).unwrap_or(1)
                + usize::try_from(x).unwrap_or(0))
                * 4;
            u32::from_le_bytes(self.bytes[index..index + 4].try_into().expect("four bytes"))
        }

        fn ink(&self, area: Rect) -> usize {
            (area.y..area.bottom())
                .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
                .filter(|(x, y)| self.pixel(*x, *y) != theme::role_background())
                .count()
        }

        fn count(&self, area: Rect, colour: u32) -> usize {
            (area.y..area.bottom())
                .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
                .filter(|(x, y)| self.pixel(*x, *y) == colour)
                .count()
        }
    }

    fn app() -> App {
        let mut app = unmeasured_app();
        app.reading.processes = [
            ("firefox", 11, 0.30, 900_u64 << 20, 40),
            ("seeddesk-desktop", 2, 0.10, 300 << 20, 12),
            ("bash", 7, 0.0, 4 << 20, 1),
        ]
        .iter()
        .map(|(name, pid, load, memory, threads)| ProcessReading {
            process: Process {
                pid: *pid,
                name: (*name).to_owned(),
                command: format!("/usr/bin/{name} --serve"),
                state: State::Sleeping,
                threads: *threads,
                memory: *memory,
                user: "seeddesk".to_owned(),
                ..Process::default()
            },
            load: Some(*load),
            ..ProcessReading::default()
        })
        .collect();
        // Mark the test app as having an active measurement so metrics do not render as unmeasured
        // dashes.
        app.measured();
        app.rebuild();
        let processes = app
            .reading
            .processes
            .iter()
            .map(|row| HistoricalProcess {
                pid: row.process.pid,
                name: row.process.name.clone(),
                cpu: row.load,
                memory: row.process.memory,
                ..HistoricalProcess::default()
            })
            .collect();
        app.recorded_history(vec![Sample {
            taken: crate::record::now_seconds().saturating_sub(7),
            cpu: Some(0.4),
            memory: 0.5,
            processes: Some(ProcessHistory {
                total: 3,
                processes,
                ..ProcessHistory::default()
            }),
            ..Sample::default()
        }]);
        app
    }

    fn drive(used: u16) -> SolidStateDrive {
        nvme_drive_smart(
            0,
            "Acme Rapid 9000",
            2_000_000_000_000,
            200 * 1024 * 1024 * 1024,
            used,
            4 * 86_400,
            98,
        )
    }

    #[test]
    fn a_scrolled_performance_page_draws_only_in_its_viewport() {
        let mut app = app();
        app.tab = crate::app::Tab::Performance;
        app.reading.machine.core_load = vec![Some(0.5); 24];
        app.reading.machine.solid_state_drives = Some((0..4).map(|_| drive(10)).collect());
        app.resized(720, 560);
        let top = Window::render(&app);
        let page = layout::performance(&app);
        assert!(page.extent.scrolls());
        app.performance_scroll
            .set(page.extent.furthest() / 2, page.extent);
        let scrolled = Window::render(&app);
        let chrome = layout::frame(&app);
        let above = Rect::new(0, 0, app.width, chrome.body.y);
        for area in [above, chrome.status] {
            for y in area.y..area.bottom() {
                for x in area.x..area.right() {
                    assert_eq!(top.pixel(x, y), scrolled.pixel(x, y), "({x}, {y})");
                }
            }
        }
        let viewport = page.viewport;
        assert!(
            (viewport.y..viewport.bottom()).any(
                |y| top.pixel(viewport.centre_x(), y) != scrolled.pixel(viewport.centre_x(), y)
            ),
            "the page moved"
        );
    }

    #[test]
    fn sparse_processors_paint_exactly_two_meters_with_their_kernel_numbers() {
        let mut app = app();
        app.tab = crate::app::Tab::Performance;
        app.reading.machine.core_ids = vec![0, 3];
        app.reading.machine.core_load = vec![Some(1.0), Some(0.0)];
        let page = layout::performance(&app);
        assert_eq!(page.core_cells.len(), 2);
        let actual = Window::render(&app);
        let mut expected = Window::new(app.width, app.height);
        super::core_meter(
            &mut expected.canvas(),
            &app.text,
            page.core_cells[1],
            3,
            0.0,
        );
        let cell = page.core_cells[1];
        for y in cell.y..cell.bottom() {
            for x in cell.x..cell.right() {
                assert_eq!(actual.pixel(x, y), expected.pixel(x, y));
            }
        }
    }

    #[test]
    fn a_stall_row_pairs_the_worst_frame_with_its_own_refresh_target() {
        let worst = FrameOccurrence {
            occurred_at_ms: 1_000,
            frame_number: 1,
            process_id: 41,
            trigger: FrameTrigger::Update,
            view: FrameView::Primary,
            change: FrameChange::First,
            elapsed_ns: 40_000_000,
            cpu_ns: Some(36_000_000),
            budget_ns: 6_944_444,
            refresh_millihertz: 144_000,
            logical_width: 800,
            logical_height: 600,
            scale_percent: 100,
            stages: vec![FrameStageTiming {
                stage: FrameStage::Raster,
                elapsed_ns: 34_000_000,
            }],
        };
        let latest = FrameOccurrence {
            occurred_at_ms: 2_000,
            frame_number: 2,
            trigger: FrameTrigger::Pointer,
            change: FrameChange::Steady,
            elapsed_ns: 20_000_000,
            cpu_ns: Some(18_000_000),
            budget_ns: 16_666_666,
            refresh_millihertz: 60_000,
            stages: vec![FrameStageTiming {
                stage: FrameStage::Raster,
                elapsed_ns: 17_000_000,
            }],
            ..worst.clone()
        };
        let timing = FrameDistribution {
            frames: 2,
            total_elapsed_ns: 60_000_000,
            min_elapsed_ns: 20_000_000,
            max_elapsed_ns: 40_000_000,
            cpu_ns: 54_000_000,
            cpu_elapsed_ns: 60_000_000,
            cpu_frames: 2,
            latency_buckets: {
                let mut buckets = vec![0; LATENCY_BUCKETS];
                buckets[LATENCY_BUCKETS - 1] = 2;
                buckets
            },
            stages: vec![FrameStageSummary {
                stage: FrameStage::Raster,
                frames: 2,
                total_ns: 51_000_000,
                max_ns: 34_000_000,
            }],
        };
        let finding = StallFinding {
            component: crate::stalls::calculator(),
            site: FrameSite::WindowFrame,
            first_frame_at_ms: worst.occurred_at_ms,
            last_frame_at_ms: latest.occurred_at_ms,
            first_stall_at_ms: Some(worst.occurred_at_ms),
            last_stall_at_ms: Some(latest.occurred_at_ms),
            total_occurrences: 2,
            reports: 2,
            timing: timing.clone(),
            contextual_occurrences: 2,
            recent: vec![worst.clone(), latest.clone()],
            occurrences_without_context: 0,
            worst: Some(worst),
            latest: Some(latest),
            builds: vec![BuildSummary {
                build_id: "0123456789abcdef0123456789abcdef01234567".to_owned(),
                occurrences: 2,
                first_at_ms: 1_000,
                last_at_ms: 2_000,
                timing,
            }],
            runs: Vec::new(),
            minutes: Vec::new(),
        };
        let time_zone = TimeZone::utc();
        assert_eq!(
            stall_cell_text(&time_zone, StallColumn::Component, &finding),
            "Calculator"
        );
        assert_eq!(
            stall_cell_text(&time_zone, StallColumn::Occurrences, &finding),
            "2 / 2 (100.0%)"
        );
        assert_eq!(
            stall_cell_text(&time_zone, StallColumn::P99, &finding),
            "40.0 ms"
        );
        assert_eq!(
            stall_cell_text(&time_zone, StallColumn::WorstFrame, &finding),
            "40.0 ms / 6.9 ms"
        );
        assert_eq!(
            stall_cell_text(&time_zone, StallColumn::Diagnosis, &finding),
            "raster · CPU 90% · primary/update/first"
        );
        assert_eq!(
            stall_cell_text(&time_zone, StallColumn::FrameSite, &finding),
            "window · PID 41 #1"
        );

        let mut aggregate_only = finding;
        aggregate_only.worst = None;
        aggregate_only.last_stall_at_ms = None;
        assert_eq!(
            stall_cell_text(&time_zone, StallColumn::Diagnosis, &aggregate_only),
            "aggregate raster · CPU 90% · context unavailable"
        );
        assert_eq!(
            stall_cell_text(&time_zone, StallColumn::LastStall, &aggregate_only),
            "—"
        );
    }

    #[test]
    fn a_row_seeddesk_measured_reads_in_the_same_columns_as_a_reported_one() {
        use crate::stalls::{MeasuredApplication, Row as StallRow};
        let time_zone = TimeZone::utc();
        let measured = MeasuredApplication::late_without_reporting();
        let row = StallRow::from(measured.clone());
        let cell = |column| super::stall_row_text(&time_zone, column, &row);
        assert_eq!(cell(StallColumn::Component), "Appearance Control");
        assert_eq!(cell(StallColumn::Occurrences), "2,400 / 2,980 (80.5%)");
        assert_eq!(cell(StallColumn::P99), "16.3 ms");
        assert_eq!(cell(StallColumn::WorstFrame), "41.0 ms / 6.9 ms");
        assert_eq!(
            cell(StallColumn::Diagnosis),
            "its own work · a frame every 2.1 refreshes · 2 slow answers, up to 142.0 ms"
        );
        assert_eq!(cell(StallColumn::FrameSite), "measured by SeedDesk");
        assert!(super::stall_row_severe(&row));

        // A registry name that is also a reporting component keeps the title
        // its own row uses, and the rows that stand for many programs say so.
        let titled = |application: &str| {
            super::stall_row_text(
                &time_zone,
                StallColumn::Component,
                &StallRow::from(MeasuredApplication {
                    application: application.to_owned(),
                    ..measured.clone()
                }),
            )
        };
        assert_eq!(
            titled("seedterm"),
            "Seedterm",
            "an identifier's own words until the catalog answers"
        );
        crate::titles::hold(&[("seedterm", "SeedTerm")]);
        assert_eq!(
            titled("seedterm"),
            "SeedTerm",
            "the catalog's title once the desktop said it"
        );
        assert_eq!(titled("unregistered"), "Other programs");
        assert_eq!(titled("desktop-entry"), "Installed applications");

        let answers_only = StallRow::from(MeasuredApplication {
            late_frames: 0,
            measured_frames: 0,
            worst_work_ns: None,
            worst_period_ns: None,
            pacing_intervals: 0,
            pacing_periods: 0,
            ..measured
        });
        let cell = |column| super::stall_row_text(&time_zone, column, &answers_only);
        assert_eq!(cell(StallColumn::P99), "—");
        assert_eq!(cell(StallColumn::WorstFrame), "—");
        assert_eq!(
            cell(StallColumn::Diagnosis),
            "its own work · 2 slow answers, up to 142.0 ms"
        );
        assert!(!super::stall_row_severe(&answers_only));
    }
    #[test]
    fn storage_cells_state_bytes_powered_time_and_rated_endurance() {
        let current = drive(20);
        assert_eq!(
            storage_cell_text(StorageColumn::Drive, Some(1), &current),
            "Disk 1 · Acme Rapid 9000 · 1.8 TiB NVMe"
        );
        assert_eq!(
            storage_cell_text(StorageColumn::LifetimeWrites, Some(1), &current),
            "200 GiB"
        );
        assert_eq!(
            storage_cell_text(StorageColumn::RatedLifeLeft, Some(1), &current),
            "80%"
        );
        assert_eq!(
            storage_cell_text(StorageColumn::WritesPerPoweredDay, Some(1), &current),
            "50 GiB"
        );
        assert_eq!(
            storage_cell_text(StorageColumn::AtLifetimeRate, Some(1), &current),
            "~16 powered days"
        );
        assert_eq!(
            storage_cell_text(StorageColumn::Status, Some(1), &current),
            "No warning reported"
        );

        let unknown_size = SolidStateDrive {
            size: 0,
            ..current.clone()
        };
        assert_eq!(
            storage_cell_text(StorageColumn::Drive, Some(1), &unknown_size),
            "Disk 1 · Acme Rapid 9000 · NVMe",
            "an unknown capacity is omitted rather than presented as a zero-byte drive"
        );

        let reported_error = SolidStateDrive {
            health: Health::Unknown,
            media_errors: Some(2),
            ..current.clone()
        };
        assert_eq!(
            storage_cell_text(StorageColumn::Status, Some(1), &reported_error),
            "2 media errors",
            "an error count remains a warning when the general health flag is unavailable"
        );

        let passed = drive(140);
        assert_eq!(
            storage_cell_text(StorageColumn::RatedLifeLeft, Some(1), &passed),
            "Rated limit reached"
        );
        assert_eq!(
            storage_cell_text(StorageColumn::AtLifetimeRate, Some(1), &passed),
            "Rated limit reached",
            "rated endurance is not worded as a failure"
        );
    }

    #[test]
    fn a_cell_says_what_the_process_is_doing_and_nothing_it_does_not_know() {
        let row = ProcessReading {
            process: Process {
                pid: 4242,
                name: "firefox".to_owned(),
                state: State::Running,
                nice: -5,
                started_at: Some(1_755_338_400),
                threads: 1204,
                memory: 900 << 20,
                user: "seeddesk".to_owned(),
                ..Process::default()
            },
            load: Some(0.074),
            ..ProcessReading::default()
        };
        let zone = TimeZone::utc();
        assert_eq!(cell_text(&zone, Column::Name, &row), "firefox");
        assert_eq!(
            cell_text(&zone, Column::Pid, &row),
            "4242",
            "a PID is never grouped"
        );
        assert_eq!(cell_text(&zone, Column::User, &row), "seeddesk");
        assert_eq!(cell_text(&zone, Column::Status, &row), "Running");
        assert_eq!(cell_text(&zone, Column::Nice, &row), "-5");
        assert_eq!(cell_text(&zone, Column::Cpu, &row), "7.4%");
        assert_eq!(cell_text(&zone, Column::Memory, &row), "900 MiB");
        assert_eq!(cell_text(&zone, Column::Threads, &row), "1,204");
        assert_eq!(cell_text(&zone, Column::Launched, &row), "2025-08-16 10:00");

        let unknown = ProcessReading { load: None, ..row };
        assert_eq!(
            cell_text(&zone, Column::Cpu, &unknown),
            "\u{2014}",
            "a load that is not known yet is not a load of nothing"
        );
        let unknown = ProcessReading {
            process: Process {
                started_at: None,
                ..unknown.process
            },
            ..unknown
        };
        assert_eq!(
            cell_text(&zone, Column::Launched, &unknown),
            "\u{2014}",
            "a launch time that cannot be established is not the epoch"
        );
    }

    #[test]
    fn the_frame_stalls_page_draws_its_table_and_its_clear_button() {
        let mut app = app();
        app.tab = Tab::Stalls;
        let page = layout::stalls(&app);
        let empty = Window::render(&app);
        assert!(
            empty.ink(page.table.header) > 0,
            "the column headings are drawn"
        );
        assert!(empty.ink(page.clear) > 0, "and the Clear stalls button");
        assert!(
            empty.count(
                page.clear,
                ButtonStyle::bevelled(ButtonLook::Plain)
                    .palette
                    .face(ButtonState::Disabled)
            ) > 100,
            "which has nothing to clear"
        );

        app.stall_findings = vec![StallFinding::missed_once().into()];
        let listed = Window::render(&app);
        assert!(listed.ink(page.table.row(0)) > 0, "the finding is a row");
        assert!(
            listed.count(
                page.clear,
                ButtonStyle::bevelled(ButtonLook::Plain)
                    .palette
                    .face(ButtonState::Idle)
            ) > 100,
            "and the button can be pressed"
        );
    }

    #[test]
    fn the_processes_page_draws_its_chrome_its_list_and_its_button() {
        let mut app = app();
        let window = Window::render(&app);

        let layout = layout::frame(&app);
        let page = layout::processes(&app);
        assert!(window.ink(layout.tabs.area) > 0, "the tabs are drawn");
        assert!(window.ink(layout.status) > 0, "and so is the status bar");
        assert!(window.ink(page.table.header) > 0, "and the column headings");
        assert!(window.ink(page.table.row(0)) > 0, "and the first row");
        assert!(
            window.ink(page.find_window) > 0,
            "and the Find window button"
        );
        assert!(window.ink(page.end_task) > 0, "and the End task button");
        assert_eq!(
            window.pixel(0, 0),
            theme::role_chrome(),
            "the tab strip reaches the corner"
        );

        app.selected = Some(app.view[1].process.pid);
        let selected = Window::render(&app);
        assert!(
            selected.count(page.table.row(1), theme::row_selected()) > 100,
            "the selected row is filled"
        );
        assert_eq!(
            selected.count(page.table.row(0), theme::row_selected()),
            0,
            "and the row above it is not"
        );
    }

    #[test]
    fn a_pressed_column_heading_looks_pressed() {
        let mut app = app();
        let cell = layout::processes(&app).table.headings[0];
        app.pointer_moved(f64::from(cell.x + 4), f64::from(cell.centre_y()));
        assert_eq!(app.hovered(), Some(Control::Heading(Column::Name)));
        app.press();

        let window = Window::render(&app);
        assert!(
            window.count(cell, table::bevelled_heading_pressed()) > 50,
            "the heading under the pointer is drawn held down"
        );
    }

    #[test]
    fn the_performance_page_draws_all_five_resources_and_its_figures() {
        let mut app = app();
        app.tab = Tab::Performance;
        app.reading.machine.solid_state_drives = Some(vec![drive(20)]);
        app.reading.machine.cpu_load = Some(0.4);
        app.reading.machine.core_load = vec![Some(0.6); 8];
        app.reading.machine.memory.total = 32 << 30;
        app.reading.machine.memory.available = 16 << 30;
        app.reading.machine.graphics.adapters = 1;
        app.reading.machine.graphics.load = Some(0.7);
        app.reading.machine.graphics.memory.total = 8 << 30;
        app.reading.machine.graphics.memory.used = 2 << 30;
        app.reading.machine.network.interfaces = 1;
        app.reading.machine.network.received_per_second = Some(4 << 20);
        app.reading.machine.network.sent_per_second = Some(1 << 20);
        for value in [0.1, 0.4, 0.9, 0.5] {
            app.cpu_history.push(value);
            app.memory_history.push(value);
            app.gpu_history.push(value);
            app.vram_history.push(value / 2.0);
        }
        app.network_history.push(1 << 20, 3 << 19);
        app.network_history.push(4 << 20, 1 << 20);
        let window = Window::render(&app);

        let page = layout::performance(&app);
        assert!(
            window.count(page.cpu.bar, theme::role_meter_on()) > 0
                || app.reading.machine.cpu_load.unwrap_or(0.0) == 0.0,
            "the meter is lit as far as the machine is busy"
        );
        assert!(
            window.count(page.cpu.plot, theme::GRAPH_LINE) >= 4,
            "the graph draws a point for each reading"
        );
        assert!(
            window.count(page.cpu.plot, theme::role_graph_grid()) > 0,
            "and a grid"
        );
        assert!(
            window.ink(page.cpu.readout) > 0,
            "the reading is written out"
        );
        assert!(
            window.count(page.cores, theme::role_meter_on()) > 0
                && window.ink(page.cores_title) > 0,
            "every processor's own meter is drawn, under a label saying so"
        );
        assert_eq!(
            window.count(
                Rect::new(0, 0, app.width, app.height),
                theme::role_meter_on()
            ),
            window.count(page.cpu.bar, theme::role_meter_on())
                + window.count(page.memory.bar, theme::role_meter_on())
                + window.count(page.gpu.bar, theme::role_meter_on())
                + window.count(page.vram.bar, theme::role_meter_on())
                + window.count(page.network.bar, theme::role_meter_on())
                + window.count(page.cores, theme::role_meter_on()),
            "and nothing is lit outside the five bars and the processor panel's own grid"
        );
        assert!(window.count(page.gpu.plot, theme::GRAPH_LINE) >= 4);
        assert!(window.count(page.vram.plot, theme::GRAPH_LINE) >= 4);
        assert!(window.count(page.network.plot, theme::NETWORK_RECEIVE) > 0);
        assert!(window.count(page.network.plot, theme::NETWORK_SEND) > 0);
        assert!(window.ink(page.figures[0].frame) > 0);
        assert!(window.ink(page.figures[2].frame) > 0);
        assert!(window.ink(page.storage.table.row(0)) > 0);
        let heading = table::role_bevelled_heading();
        assert!(window.count(page.storage.table.header, heading) > 0);
        assert_eq!(
            window.count(Rect::new(0, 0, app.width, app.height), heading),
            window.count(page.storage.table.header, heading),
            "the only headings are the storage table's, not ones from the other page"
        );
    }

    #[test]
    fn network_history_shares_a_stable_scale_without_merging_its_directions() {
        let mut history = NetworkHistory::new();
        history.push(800, 100);
        assert_eq!(network_scale(&history, None, None), 1024);
        history.push(1025, 4096);
        assert_eq!(network_scale(&history, None, None), 4096);

        let text = text();
        let graph = Rect::new(0, 0, 22, 42);
        let plot = layout::history_chart(graph, history.samples(), 4096.0).plot;
        assert_eq!(plot, graph.inset(theme::bevel_depth()));
        let mut window = Window::new(graph.width, graph.height);
        network_graph(&mut window.canvas(), &text, graph, &history, 4096);
        assert!(window.count(plot, theme::NETWORK_RECEIVE) > 0);
        assert!(window.count(plot, theme::NETWORK_SEND) > 0);

        let mut falling = NetworkHistory::new();
        falling.push(4096, 0);
        falling.push(1024, 0);
        let mut window = Window::new(graph.width, graph.height);
        network_graph(&mut window.canvas(), &text, graph, &falling, 4096);
        let older_column = Rect::new(plot.right() - 2, plot.y, 1, plot.height);
        assert!(
            window.count(older_column, theme::NETWORK_RECEIVE) > 20,
            "a falling trace connects its high older sample to its low newer sample"
        );
        assert_eq!(
            window.count(older_column, theme::NETWORK_SEND),
            0,
            "and a direction that stayed at nought is not drawn along the floor"
        );
    }

    #[test]
    fn graphics_captions_distinguish_absent_unsupported_and_selected_counters() {
        assert_eq!(
            graphics_history_title(0, false, "Usage history"),
            "No graphics adapter"
        );
        assert_eq!(
            graphics_history_title(2, false, "Usage history"),
            "Not reported by selected graphics driver"
        );
        assert_eq!(
            graphics_history_title(2, true, "Preferred adapter history"),
            "Preferred adapter history"
        );
    }

    #[test]
    fn hovering_a_graph_draws_that_historical_samples_process_legend() {
        let mut app = app();
        app.tab = Tab::Performance;
        let page = layout::performance(&app);
        app.pointer_moved(
            f64::from(page.cpu.plot.right() - 1),
            f64::from(page.cpu.plot.centre_y()),
        );
        let selection = HistorySelection {
            metric: ProcessMetric::Cpu,
            back: 0,
        };
        let breakdown = app
            .process_breakdown(selection)
            .expect("the hovered sample");
        let readout = process_legend_readout(&app, selection, &breakdown);
        assert_eq!(
            readout.rows.len() + 1,
            breakdown.lines(),
            "the total and a line for each process"
        );
        let legend = layout::process_legend(&app, selection, &readout);
        let window = Window::render(&app);

        assert!(
            window.count(legend.area, theme::role_process_legend()) > 100,
            "the floating panel has a visible face"
        );
        let (first, row) = legend.rows().next().expect("a row for each process");
        assert!(
            window.count(
                Rect::new(
                    legend.area.x,
                    legend.area.y,
                    legend.area.width,
                    first.y - legend.area.y
                ),
                theme::role_text_strong()
            ) > 0,
            "and names what it explains and the machine-wide total above the processes"
        );
        assert_eq!(row.name, "firefox (11)", "the busiest process comes first");
        // Small glyphs may never reach 100% pixel coverage, so antialiasing blends channels toward
        // the row face; check pixels close to `role_heat_high()` rather than exact equality.
        let face = window.pixel(first.x, first.y);
        let hot = theme::role_heat_high();
        let channel = |colour: u32, shift: u32| f64::from((colour >> (shift * 8)) & 0xff);
        let widest = (0..3)
            .max_by(|a, b| {
                (channel(hot, *a) - channel(face, *a))
                    .abs()
                    .total_cmp(&(channel(hot, *b) - channel(face, *b)).abs())
            })
            .expect("three channels");
        let written_hot = |colour: u32| {
            let span = channel(hot, widest) - channel(face, widest);
            let share = (channel(colour, widest) - channel(face, widest)) / span;
            share >= 0.9
                && (0..3).all(|shift| {
                    let mixed =
                        channel(face, shift) + (channel(hot, shift) - channel(face, shift)) * share;
                    (channel(colour, shift) - mixed).abs() <= 2.0
                })
        };
        assert!(
            (first.y..first.bottom())
                .flat_map(|y| (first.x..first.right()).map(move |x| (x, y)))
                .any(|(x, y)| written_hot(window.pixel(x, y))),
            "and its share of the machine is written hot"
        );
        let (second, _) = legend.rows().nth(1).expect("a second process");
        assert!(
            window.count(second, theme::role_process_legend_alternate()) > 20,
            "every other process is on the quiet alternating row"
        );
        assert_eq!(
            window.count(
                layout::history_column(&app, selection),
                theme::graph_selected()
            ),
            usize::try_from(page.cpu.plot.height).unwrap_or(0),
            "the exact one-second column is marked"
        );
    }

    #[test]
    fn process_legend_lines_identify_the_process_and_write_the_right_unit() {
        let row = HistoricalProcess {
            pid: 11,
            name: "firefox".to_owned(),
            cpu: Some(0.3),
            memory: 900 << 20,
            gpu: Some(0.2),
            vram: Some(300 << 20),
            received: Some(3 << 20),
            sent: Some(1 << 20),
            disk_read: Some(1 << 20),
            disk_written: Some(5 << 20),
            disk_waited: Some(0.25),
        };
        assert_eq!(process_legend_name(&row), "firefox (11)");
        assert_eq!(process_legend_value(ProcessMetric::Disk, &row), "6.0 MiB/s");
        assert_eq!(
            process_legend_value(ProcessMetric::DiskWait, &row),
            "0.25 s"
        );
        let unrecorded = HistoricalProcess {
            disk_read: None,
            disk_written: None,
            disk_waited: None,
            ..row.clone()
        };
        assert_eq!(
            process_legend_value(ProcessMetric::Disk, &unrecorded),
            "\u{2014}"
        );
        assert_eq!(
            process_legend_value(ProcessMetric::DiskWait, &unrecorded),
            "\u{2014}"
        );
        assert_eq!(
            process_legend_empty(ProcessMetric::DiskWait, true),
            "No process waited for a disk"
        );
        assert_eq!(
            process_legend_empty(ProcessMetric::DiskWait, false),
            "Waiting was not recorded per process"
        );
        assert_eq!(process_legend_value(ProcessMetric::Cpu, &row), "30%");
        assert_eq!(process_legend_value(ProcessMetric::Memory, &row), "900 MiB");
        assert_eq!(process_legend_value(ProcessMetric::Gpu, &row), "20%");
        assert_eq!(process_legend_value(ProcessMetric::Vram, &row), "300 MiB");
        assert_eq!(
            process_legend_value(ProcessMetric::Network, &row),
            "4.0 MiB/s"
        );
        assert_eq!(
            process_legend_empty(ProcessMetric::Network, false),
            "Network activity was not recorded"
        );
        assert_eq!(
            process_legend_empty(ProcessMetric::Gpu, false),
            "GPU process use is not reported by this driver"
        );
        assert_eq!(
            process_legend_empty(ProcessMetric::Gpu, true),
            "No per-process GPU activity was measured"
        );
        assert_eq!(
            process_legend_title(ProcessMetric::Cpu, 90, 100),
            "CPU usage — 10 seconds ago"
        );
        let sample = Sample {
            cpu: Some(0.35),
            memory: 0.5,
            gpu: Some(0.2),
            vram: Some(0.125),
            received: Some(4 << 20),
            sent: Some(1 << 20),
            ..Sample::default()
        };
        assert_eq!(
            process_legend_total(ProcessMetric::Cpu, &sample, None),
            "Total: 35%"
        );
        assert_eq!(
            process_legend_total(ProcessMetric::Memory, &sample, None),
            "Total: 50%"
        );
        assert_eq!(
            process_legend_total(ProcessMetric::Gpu, &sample, None),
            "Total: 20%"
        );
        assert_eq!(
            process_legend_total(ProcessMetric::Vram, &sample, None),
            "Total: 13%"
        );
        assert_eq!(
            process_legend_total(ProcessMetric::Network, &sample, None),
            "Total: receive 4.0 MiB/s · send 1.0 MiB/s"
        );
        assert_eq!(process_legend_remainder(383), "And 383 more");

        let integer_gpu_sample = HistoricalProcess {
            gpu: Some(0.01),
            ..HistoricalProcess::default()
        };
        assert_eq!(
            process_legend_value(ProcessMetric::Gpu, &integer_gpu_sample),
            "1%",
            "the driver supplies no fractional-percent precision"
        );
        let rounded_to_zero = HistoricalProcess {
            gpu: Some(0.0),
            vram: Some(64 << 20),
            ..HistoricalProcess::default()
        };
        assert_eq!(
            process_legend_value(ProcessMetric::Gpu, &rounded_to_zero),
            "0%"
        );
    }

    #[test]
    fn the_process_legend_reads_the_total_each_process_and_what_it_leaves_out() {
        let app = app();
        let sample = Sample {
            taken: 90,
            received: Some(4 << 20),
            sent: Some(1 << 20),
            ..Sample::default()
        };
        let firefox = HistoricalProcess {
            pid: 11,
            name: "firefox".to_owned(),
            received: Some(3 << 20),
            sent: Some(1 << 20),
            ..HistoricalProcess::default()
        };
        let network = HistorySelection {
            metric: ProcessMetric::Network,
            back: 0,
        };
        let breakdown = crate::app::ProcessBreakdown {
            sample: &sample,
            rows: vec![&firefox],
            remaining: 3,
            unassigned_network: Some(crate::system::ProcessNetwork {
                received_per_second: 512 << 10,
                sent_per_second: 0,
            }),
            recorded: true,
        };
        let readout = process_legend_readout(&app, network, &breakdown);
        assert!(readout
            .heading
            .as_deref()
            .is_some_and(|heading| heading.starts_with("Network traffic \u{2014} ")));
        assert_eq!(
            readout.lead.as_deref(),
            Some("Total: receive 4.0 MiB/s \u{b7} send 1.0 MiB/s")
        );
        let lines: Vec<(&str, &str, bool)> = readout
            .rows
            .iter()
            .map(|row| (row.name.as_str(), row.value.as_str(), row.note))
            .collect();
        assert_eq!(
            lines,
            [
                ("firefox (11)", "4.0 MiB/s", false),
                ("And 3 more", "", true),
                ("Unassigned traffic", "512 KiB/s", false),
            ]
        );
        assert_eq!(
            readout.rows[0].value_colour, None,
            "a rate is written in the readout's own colour"
        );

        let cpu = HistorySelection {
            metric: ProcessMetric::Cpu,
            back: 0,
        };
        let busy = HistoricalProcess {
            cpu: Some(0.3),
            ..firefox.clone()
        };
        let unmeasured = HistoricalProcess {
            cpu: None,
            ..firefox.clone()
        };
        let breakdown = crate::app::ProcessBreakdown {
            sample: &sample,
            rows: vec![&busy, &unmeasured],
            remaining: 0,
            unassigned_network: None,
            recorded: true,
        };
        let readout = process_legend_readout(&app, cpu, &breakdown);
        assert_eq!(
            readout
                .rows
                .iter()
                .map(|row| row.value_colour)
                .collect::<Vec<_>>(),
            [
                Some(theme::role_heat_high()),
                Some(theme::role_text_muted())
            ],
            "a load is written in its heat, and one nobody measured quietly"
        );

        let unrecorded = crate::app::ProcessBreakdown {
            sample: &sample,
            rows: Vec::new(),
            remaining: 0,
            unassigned_network: None,
            recorded: false,
        };
        let readout = process_legend_readout(&app, cpu, &unrecorded);
        assert_eq!(readout.rows.len(), 1);
        assert!(readout.rows[0].note);
        assert_eq!(readout.rows[0].name, "No process details for this sample");
    }

    /// A Performance page with a typical desktop's disks, the second busy.
    fn disk_app() -> App {
        let mut app = app();
        app.tab = Tab::Performance;
        app.reading.machine.disks = [
            (
                "nvme0n1",
                "Acme SSD Rapid 9000 2TB",
                2_000_398_934_016,
                false,
                0.03,
            ),
            (
                "nvme1n1",
                "Example NVMe SSD 2TB",
                2_000_398_934_016,
                false,
                0.97,
            ),
            (
                "nvme2n1",
                "Acme SSD Rapid 9000 2TB",
                2_000_398_934_016,
                false,
                0.0,
            ),
            ("sda", "Acme Disk 4000HD", 4_000_787_030_016, true, 0.11),
        ]
        .iter()
        .map(|(name, model, size, rotational, busy)| {
            disk(
                name,
                *model,
                *size,
                *rotational,
                *busy,
                Some((3 << 20, 1 << 20)),
            )
        })
        .collect();
        let sample = Sample {
            disks: app
                .reading
                .machine
                .disks
                .iter()
                .map(crate::disks::DiskSample::from)
                .collect(),
            memory: 0.5,
            ..Sample::default()
        };
        app.recorded_history(vec![sample; 10]);
        app
    }

    #[test]
    fn the_disk_card_says_what_its_combobox_does_not() {
        let mut app = disk_app();
        assert_eq!(
            disk_caption(&app),
            "Example NVMe SSD 2TB \u{b7} nvme1n1 \u{b7} 1.8 TiB NVMe SSD",
            "Most busy names the disk by number, so the caption gives its model"
        );
        app.choose_disk_option(4);
        assert_eq!(disk_caption(&app), "sda \u{b7} 3.6 TiB hard disk");
        assert_eq!(
            disk_rates(app.shown_disk()),
            ("Read 3.0 MiB/s".to_owned(), "Write 1.0 MiB/s".to_owned())
        );
        assert_eq!(
            disk_rates(None),
            ("Read \u{2014}".to_owned(), "Write \u{2014}".to_owned())
        );
        app.reading.machine.disks.pop();
        assert_eq!(disk_caption(&app), "This disk is not connected");
        app.choose_disk_option(0);
        app.reading.machine.disks.clear();
        app.recorded_history(Vec::new());
        assert_eq!(disk_caption(&app), "No disks were found");
    }

    #[test]
    fn the_disk_reading_keeps_its_rates_under_it_as_room_allows() {
        let (reading, lines) = disk_readout(Rect::new(10, 20, 100, 90));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].y, reading.bottom());
        assert_eq!(lines[1].y, lines[0].bottom());
        assert_eq!(
            reading.y - 20,
            110 - lines[1].bottom(),
            "the reading and its rates are centred together"
        );
        assert_eq!(disk_readout(Rect::new(0, 0, 100, 52)).1.len(), 1);
        let short = Rect::new(0, 0, 100, 40);
        assert_eq!(disk_readout(short), (short, Vec::new()));
    }

    #[test]
    fn time_waiting_on_disks_is_a_dash_and_never_a_zero_where_the_kernel_keeps_none() {
        assert_eq!(waiting_reading(None), "\u{2014}");
        assert_eq!(waiting_reading(Some(0.0)), "0%");
        assert_eq!(waiting_reading(Some(0.3347)), "33%");

        // Where the kernel keeps none the graph says so; where it keeps a
        // figure of nothing, the graph is simply empty.
        let mut app = disk_app();
        let plot = layout::performance(&app).waiting.plot;
        let written = |app: &App| {
            let window = Window::render(app);
            (plot.y..plot.bottom())
                .flat_map(|y| (plot.x..plot.right()).map(move |x| (x, y)))
                .filter(|(x, y)| {
                    let pixel = window.pixel(*x, *y);
                    pixel != theme::role_graph_background() && pixel != theme::role_graph_grid()
                })
                .count()
        };
        app.reading.machine.io_pressure = None;
        assert!(written(&app) > 0, "an unavailable figure is said to be one");
        app.reading.machine.io_pressure = Some(0.0);
        assert_eq!(written(&app), 0);
    }

    #[test]
    fn the_waiting_title_shortens_to_the_card_it_stands_in() {
        let text = text();
        assert_eq!(waiting_title(&text, 1000), WAITING_TITLES[0]);
        let middle = text.measure(WAITING_TITLES[1], theme::heading_text_size());
        assert_eq!(waiting_title(&text, middle), WAITING_TITLES[1]);
        assert_eq!(waiting_title(&text, 1), WAITING_TITLES[2]);
    }

    #[test]
    fn an_ssd_is_numbered_as_the_disk_it_is() {
        let app = disk_app();
        let mut ssd = drive(10);
        ssd.device = Some("nvme2n1".to_owned());
        assert_eq!(drive_number(&app, &ssd), Some(3));
        assert_eq!(
            storage_cell_text(StorageColumn::Drive, drive_number(&app, &ssd), &ssd),
            "Disk 3 \u{b7} Acme Rapid 9000 \u{b7} 1.8 TiB NVMe"
        );
        // A drive the disk list does not know gets no number that could be
        // another disk's.
        for device in [Some("nvme9n1".to_owned()), None] {
            ssd.device = device;
            assert_eq!(drive_number(&app, &ssd), None);
            assert_eq!(
                storage_cell_text(StorageColumn::Drive, None, &ssd),
                "Acme Rapid 9000 \u{b7} 1.8 TiB NVMe"
            );
        }
    }

    #[test]
    fn an_open_menu_is_painted_over_the_list_with_its_lit_choice_and_the_current_priority() {
        let mut app = app();
        for (width, height) in [(1000, 760), (560, 380)] {
            app.resized(width, height);
            let row = layout::processes(&app).table.row(0);
            // So near the right edge the menu has to open leftwards.
            let anchor = (row.right() - 2, row.centre_y());
            app.pointer_moved(f64::from(anchor.0), f64::from(anchor.1));
            assert!(app.secondary_press());
            let menu = layout::process_menu(&app).expect("a menu");
            assert_eq!(menu.frame().right(), anchor.0, "in {width}x{height}");
            assert!(menu.frame().x >= 0 && menu.frame().bottom() <= height);
            let (_, high) = menu.items()[1];
            let (_, normal) = menu.items()[2];
            app.pointer_moved(f64::from(high.x + 10), f64::from(high.y + 5));
            let window = Window::render(&app);
            let area = usize::try_from(high.width * high.height).unwrap_or(0);
            assert!(
                window.count(high, theme::row_selected()) * 2 > area,
                "the lit choice is not painted in {width}x{height}"
            );
            // Every listed process has the ordinary niceness of zero.
            let mark = Rect::new(normal.x, normal.y + 3, 2, normal.height - 6);
            assert_eq!(
                window.count(mark, theme::tab_accent()),
                usize::try_from(mark.width * mark.height).unwrap_or(0),
                "normal priority is marked as the one the process has"
            );
            let separator = menu.separators()[0];
            assert!(window.count(separator, theme::role_divider()) > 0);
            app.press();
            app.release();
            assert!(app.menu.is_none());
        }
    }

    #[test]
    fn the_open_disk_list_is_painted_over_the_page_at_every_size() {
        let mut app = disk_app();
        for (width, height) in [(1000, 760), (560, 380), (1720, 980)] {
            app.resized(width, height);
            let chooser = layout::performance(&app).disk_chooser;
            app.pointer_moved(f64::from(chooser.x + 4), f64::from(chooser.y + 4));
            app.press();
            app.release();
            let list = layout::disk_list(&app);
            let row = Rect::from(list.option(2).expect("the busy disk's row"));
            app.pointer_moved(f64::from(row.x + 10), f64::from(row.y + 5));
            let window = Window::render(&app);
            let area = usize::try_from(row.width * row.height).unwrap_or(0);
            assert!(
                window.count(row, theme::row_selected()) * 2 > area,
                "the highlighted option is not painted in {width}x{height}"
            );
            let field = window.count(chooser, theme::field_edge_focused());
            assert!(field > 0, "the open field wears its focus edge");
            app.press();
            app.release();
            assert!(!app.disk_chooser.is_open());
        }
    }

    #[test]
    fn every_processor_meter_is_drawn_with_its_own_number() {
        let mut app = app();
        app.tab = Tab::Performance;
        app.reading.machine.core_load = vec![Some(0.5); 32];
        // Tests responsive core-meter layout (inside processor column vs full-width band) across 4
        // viewport sizes, and verifies oversized numbers are suppressed.
        for (width, height) in [(1000, 680), (900, 620), (700, 460), (560, 380)] {
            app.resized(width, height);
            let page = layout::performance(&app);
            let window = Window::render(&app);
            assert_eq!(page.core_cells.len(), 32);
            for (index, cell) in page.core_cells.iter().enumerate() {
                let inside = cell.inset(theme::bevel_depth());
                let label = Rect::new(
                    inside.x,
                    inside.y,
                    (inside.width / 3).clamp(0, 18),
                    inside.height,
                );
                let plain = window.count(label, theme::role_meter_off());
                let all = usize::try_from(label.width * label.height).unwrap_or(0);
                assert!(
                    all > plain,
                    "processor {index} has no number on it in a {width}x{height} window"
                );
            }
        }
    }

    #[test]
    fn a_history_graph_puts_its_newest_reading_at_the_right_hand_edge() {
        let mut history = History::new();
        history.push(1.0);
        history.push(0.0);
        let mut window = Window::new(60, 40);
        let graph = Rect::new(4, 4, 52, 32);
        let text = text();
        let plot = history_graph(&mut window.canvas(), &text, graph, &history).plot;
        assert_eq!(
            plot,
            Rect::new(5, 5, 50, 30),
            "the plot is the frame less its bevel"
        );
        assert_eq!(
            window.count(
                Rect::new(plot.right() - 1, plot.y, 1, plot.height),
                theme::GRAPH_LINE
            ),
            0,
            "the newest reading was nothing, so its column is empty"
        );
        let full = Rect::new(plot.right() - 2, plot.y, 1, plot.height);
        assert_eq!(
            window.count(full, theme::GRAPH_LINE),
            1,
            "and the one before it was full, so its curve is at the top"
        );
        assert_eq!(
            window.pixel(plot.right() - 2, plot.y),
            theme::GRAPH_LINE,
            "which is the very top of the plot"
        );
        assert_eq!(
            window.count(
                Rect::new(plot.x, plot.y, 10, plot.height),
                theme::GRAPH_FILL
            ),
            0
        );
        // This buffer was never painted by anything else, so a pixel that is
        // still nothing at all is a pixel the graph did not reach.
        assert_eq!(
            window.count(Rect::new(0, 0, 60, 4), 0),
            60 * 4,
            "the graph drew above the frame it was given"
        );
    }

    #[test]
    fn the_grid_walks_left_with_the_readings_and_its_rows_stand_still() {
        let text = text();
        let graph = Rect::new(0, 0, 62, 50);
        let grid_columns = |readings: usize| {
            let mut history = History::new();
            for _ in 0..readings {
                history.push(0.0);
            }
            let mut window = Window::new(graph.width, graph.height);
            let plot = history_graph(&mut window.canvas(), &text, graph, &history).plot;
            // A row the horizontal lines never cross: the one just above the
            // floor.
            let row = plot.bottom() - 2;
            let columns: Vec<i32> = (plot.x..plot.right())
                .filter(|x| window.pixel(*x, row) == theme::role_graph_grid())
                .collect();
            let rows: Vec<i32> = (plot.y..plot.bottom())
                .filter(|y| {
                    (plot.x..plot.right()).all(|x| window.pixel(x, *y) == theme::role_graph_grid())
                })
                .collect();
            (plot, columns, rows)
        };
        let (plot, before, rows) = grid_columns(15);
        let (_, after, rows_after) = grid_columns(16);
        assert_eq!(
            before.len(),
            usize::try_from(plot.width / theme::GRAPH_CELL).unwrap_or(0),
            "a line every twelve readings: {before:?}"
        );
        for pair in before.windows(2) {
            assert_eq!(pair[1] - pair[0], theme::GRAPH_CELL);
        }
        assert_eq!(
            after,
            before.iter().map(|x| x - 1).collect::<Vec<_>>(),
            "one reading on, every line stands a column further left"
        );
        assert_eq!(rows, rows_after, "the rows do not move");
        assert_eq!(
            rows.len(),
            usize::try_from(plot.height / theme::GRAPH_CELL).unwrap_or(0),
            "a row every twelve pixels: {rows:?}"
        );
        assert!(
            rows.iter()
                .all(|y| (plot.bottom() - y) % theme::GRAPH_CELL == 0),
            "each a whole number of cells up from the floor: {rows:?}"
        );
    }

    #[test]
    fn a_graph_column_never_vanishes_while_the_machine_is_doing_something() {
        let mut history = History::new();
        history.push(0.0001);
        let mut window = Window::new(20, 60);
        let text = text();
        let plot = history_graph(
            &mut window.canvas(),
            &text,
            Rect::new(0, 0, 20, 52),
            &history,
        )
        .plot;
        assert_eq!(
            window.pixel(plot.right() - 1, plot.bottom() - 1),
            theme::GRAPH_LINE,
            "a hundredth of a percent is still not idle"
        );
    }

    #[test]
    fn a_meter_lights_from_the_bottom_and_reads_both_ends() {
        let area = Rect::new(2, 2, 30, 60);
        let lit = |fraction: f64| {
            let mut window = Window::new(40, 70);
            segmented_meter(&mut window.canvas(), area, fraction);
            window.count(area, theme::role_meter_on())
        };
        assert_eq!(lit(0.0), 0);
        let full = lit(1.0);
        let half = lit(0.5);
        assert!(full > 0 && half > 0 && half < full, "{half} of {full}");
        assert_eq!(lit(2.0), full, "and nothing reads past full");
        assert_eq!(lit(f64::NAN), 0);

        let mut window = Window::new(40, 70);
        segmented_meter(&mut window.canvas(), area, 0.25);
        let (top, bottom) = area.split_top(area.height / 2);
        assert_eq!(window.count(top, theme::role_meter_on()), 0);
        assert!(window.count(bottom, theme::role_meter_on()) > 0);
    }

    #[test]
    fn the_question_dims_the_window_behind_it_and_offers_three_answers() {
        let mut app = app();
        app.selected = Some(11);
        app.ask_to_end();
        let window = Window::render(&app);

        let dialog = app
            .laid_out_question()
            .expect("question")
            .placed()
            .unwrap()
            .clone();
        assert!(window.ink(dialog.panel) > 0);
        assert!(window.ink(dialog.buttons[0]) > 0, "End task");
        assert!(window.ink(dialog.buttons[1]) > 0, "Force end");
        assert!(window.ink(dialog.buttons[2]) > 0, "Cancel");
        assert_eq!(
            window.count(dialog.panel, theme::role_background()),
            0,
            "the dialog covers what is behind it"
        );
        // The window behind it is dimmed rather than left alone. This corner of
        // the tab strip is bare chrome in every other frame.
        assert_eq!(
            window.count(
                Rect::new(0, 0, theme::role_padding(), 2),
                theme::role_chrome()
            ),
            0,
            "the wash reaches the chrome behind the dialog"
        );
    }

    #[test]
    fn an_empty_filter_shows_what_the_box_is_for_and_a_typed_one_shows_a_caret() {
        let mut app = app();
        let page = layout::processes(&app);
        let window = Window::render(&app);
        assert!(window.ink(page.filter_text) > 0, "the word Filter is there");

        app.filter.set_focused(true);
        app.filter.insert("fire");
        let typed = Window::render(&app);
        assert!(
            typed.count(page.filter, theme::field_edge_focused()) > 0,
            "a field with the keys is outlined"
        );
        assert!(
            typed.count(page.filter_text, theme::field_style().caret) > 0,
            "and shows where the next letter goes"
        );
    }

    #[test]
    fn a_window_squeezed_to_nothing_still_paints_without_reaching_outside_it() {
        for (width, height) in [(1, 1), (240, 160), (560, 380), (3840, 2160)] {
            let mut app = app();
            app.resized(width, height);
            app.selected = Some(11);
            let mut window = Window::new(width, height);
            for tab in Tab::ALL {
                app.tab = tab;
                frame(&mut window.canvas(), &app);
            }
            app.ask_to_end();
            frame(&mut window.canvas(), &app);
        }
    }
}
