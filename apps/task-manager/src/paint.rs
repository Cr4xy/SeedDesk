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

use seeddesk_app_drawing::icon::{self, CommandIcon};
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
    AddPart, App, Arrangement, Column, Control, DiskChoice, HistorySelection, ProcessBreakdown,
    ProcessMetric, Scheduling, Shape, StallColumn, StorageColumn, Tab, TimeWindow,
};
use crate::canvas::Canvas;
use crate::disks::Disk;
use crate::format;
use crate::geom::Rect;
use crate::layout::{self, Figures, Meter, Page, StorageTable};
use crate::locale;
use crate::record::{HistoricalProcess, Sample};
use crate::stalls::{
    Finding as StallFinding, MeasuredApplication, Row as StallRow, UNREGISTERED_APPLICATION,
};
use crate::storage::{EnduranceEstimate, Health, SolidStateDrive};
use crate::system::{ProcessDisk, ProcessNetwork, ProcessReading, State, TICKS_PER_SECOND};
use crate::text::{Align, Text};
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_ui::appearance::Ink;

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

    fn wrapped_note(&mut self, app: &App, area: Rect, words: &str) {
        for (line, words) in layout::note_lines(app, area, words) {
            self.note(line, &words);
        }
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
    look: impl Fn(usize) -> RowLook,
    paint_cell: impl FnMut(&mut Canvas, &CellAt),
) {
    sunken(canvas, frame, theme::role_chrome(), skin::State::REST);
    let mut draw = Draw::new(canvas, &app.text);
    draw.heading(title_rect, title);
    draw.wrapped_note(app, note_rect, note);
    let style = layout::report_style();
    table::paint(
        canvas,
        &app.text,
        table_layout,
        columns,
        &style,
        None,
        scrollbar_pointer(app, table_layout, held),
        look,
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
        Column::Disk => opt_rate(row.disk.map(ProcessDisk::total_per_second)),
        Column::Network => opt_rate(row.network.map(ProcessNetwork::total_per_second)),
        Column::Gpu => opt_percent(row.gpu),
        Column::Vram => or_dash(row.vram, format::bytes),
        Column::Threads => format::thousands(u64::from(row.process.threads)),
        Column::CpuTime => format::duration(row.process.cpu_ticks / TICKS_PER_SECOND.max(1)),
        Column::Launched => or_dash(row.process.started_at, |at| {
            localtime::format(at, time_zone)
        }),
    }
}

/// What the row at `index` of the process list says under `column`. An app's
/// own row has no process number, and leaves out what its processes differ in:
/// those stand in the rows under it.
pub fn row_text(app: &App, column: Column, index: usize) -> String {
    let Some(row) = app.view.get(index) else {
        return String::new();
    };
    let left_out = app
        .shapes
        .get(index)
        .and_then(|shape| shape.app)
        .is_some_and(|about| match column {
            Column::Pid => true,
            Column::User => !about.one_user,
            Column::Status => !about.one_state,
            Column::Nice => !about.one_nice,
            _ => false,
        });
    if left_out {
        String::new()
    } else {
        cell_text(&app.time_zone, column, row)
    }
}

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &App) {
    canvas.clear(theme::role_background());
    // Every part asks what the pointer is on, and the answer is the same for
    // all of one frame.
    let laid = layout::laid(app);
    let hovered = app.hovered_on(&laid);
    let frame = &laid.frame;
    tab_strip(canvas, app, frame, hovered);
    machine_chooser(canvas, app, frame, hovered);
    freeze_button(canvas, app, frame, hovered);
    match &laid.page {
        Page::Processes(page) => processes(canvas, app, page, hovered),
        Page::Performance(page) => performance(canvas, app, page, hovered),
        Page::Stalls(page) => frame_stalls(canvas, app, page, hovered),
    }
    status_bar(canvas, app, frame.status);
    process_menu(canvas, app);
    column_menu(canvas, app);
    machine_list(canvas, app);
    if app.question.is_some() {
        question(canvas, app);
    }
    add_machine(canvas, app, hovered);
}

pub const FREEZE_DRAW: WidgetSource = widget_source!(Draw);

/// The button that holds the view still. While it does, the button wears the
/// accent and says what the next press does.
fn freeze_button(canvas: &mut Canvas, app: &App, frame: &layout::Frame, hovered: Option<Control>) {
    let frozen = app.is_frozen();
    let look = if frozen {
        controls::Look::Primary
    } else {
        controls::Look::Plain
    };
    controls::marked_button(
        canvas,
        frame.freeze,
        &ButtonStyle::bevelled(look),
        app.button_state_under(Control::Freeze, hovered),
        |canvas, inside, ink| {
            let (slot, words) = if frame.freeze_labelled {
                inside.split_left(inside.height)
            } else {
                (inside, Rect::EMPTY)
            };
            let side = (slot.height * 2 / 3).min(slot.width);
            let picture = if frozen {
                CommandIcon::Play
            } else {
                CommandIcon::Pause
            };
            icon::draw(
                canvas,
                Rect::new(
                    slot.x + (slot.width - side) / 2,
                    slot.y + (slot.height - side) / 2,
                    side,
                    side,
                ),
                &picture,
                ink,
            );
            if !words.is_empty() {
                app.text.draw_in(
                    canvas,
                    words,
                    Align::Left,
                    layout::freeze_label(frozen),
                    theme::text_size(),
                    ink,
                );
            }
        },
    );
}

pub const MACHINE_CHOOSER_DRAW: WidgetSource = widget_source!(Draw);

fn machine_chooser(
    canvas: &mut Canvas,
    app: &App,
    frame: &layout::Frame,
    hovered: Option<Control>,
) {
    chooser_field(
        canvas,
        app,
        frame.machine_chooser,
        &app.machine_chooser_text(),
        app.machine_chooser.is_open(),
        hovered == Some(Control::MachineChooser),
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
            app.button_state_under(Control::Marker(marker), hovered),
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

/// Where **Add machine…** is drawn, over everything.
pub const ADD_MACHINE_DRAW: WidgetSource = widget_source!(Draw);

fn add_machine(canvas: &mut Canvas, app: &App, hovered: Option<Control>) {
    use seeddesk_app_widgets::dialog;
    let (Some(adding), Some(placed)) = (&app.adding, layout::add_machine(app)) else {
        return;
    };
    let buttons = layout::add_machine_buttons();
    let spec = layout::add_machine_spec(adding, &buttons, placed.placed.content.height);
    dialog::paint(
        canvas,
        &app.text,
        &placed.placed,
        &spec,
        &dialog::DialogStyle::bevelled(),
        |index| {
            let part = if index == 0 {
                AddPart::Add
            } else {
                AddPart::Cancel
            };
            app.button_state_under(Control::Adding(part), hovered)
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

pub const COLUMN_MENU_DRAW: WidgetSource = widget_source!(Draw);

fn column_menu(canvas: &mut Canvas, app: &App) {
    let (Some(open), Some(menu)) = (&app.column_menu, layout::column_menu(app)) else {
        return;
    };
    menu::paint(
        canvas,
        &app.text,
        &menu.placed,
        &menu.rows,
        layout::nth_choice(&menu.rows, open.highlighted),
        None,
        &layout::menu_style(),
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
                    &regional::decimal(pacing, 1),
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
                    |cpu| locale::msg1("CPU {percent}%", "percent", &regional::decimal(cpu, 0)),
                )
            };
            let stage_text = |stage: Option<FrameStage>| {
                locale::text(stage.map_or("unattributed", FrameStage::title))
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
            || locale::text(row.site.title()).to_owned(),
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
    locale::text(match site {
        FrameSite::WindowFrame => "window",
        FrameSite::PopupFrame => "popup",
        FrameSite::ShellUpdate => "shell",
        FrameSite::TrayFrame => "tray",
    })
}

fn short_view(view: FrameView) -> &'static str {
    locale::text(match view {
        FrameView::Primary => "primary",
        FrameView::FileReview => "file review",
        FrameView::VirtualMachine => "VM",
        FrameView::DesktopShell => "desktop",
        FrameView::StatusIcon => "status icon",
    })
}

fn short_trigger(trigger: FrameTrigger) -> &'static str {
    locale::text(match trigger {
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
    })
}

fn short_change(change: FrameChange) -> String {
    let parts: &[&str] = match change {
        FrameChange::First => &["first"],
        FrameChange::Resized => &["resized"],
        FrameChange::ScaleChanged => &["scale"],
        FrameChange::RefreshChanged => &["refresh"],
        FrameChange::ResizedAndScaleChanged => &["resized", "scale"],
        FrameChange::ResizedAndRefreshChanged => &["resized", "refresh"],
        FrameChange::ScaleAndRefreshChanged => &["scale", "refresh"],
        FrameChange::ResizedScaleAndRefreshChanged => &["resized", "scale", "refresh"],
        FrameChange::Steady => &["steady"],
    };
    parts
        .iter()
        .map(|part| locale::text(part))
        .collect::<Vec<_>>()
        .join("+")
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

/// What stands under the Frame stalls heading.
pub fn stalls_note(app: &App) -> &'static str {
    if app.remote_machine().is_some() {
        locale::text("These are this computer's frame stalls. Another machine's SeedDesk, if it has one, keeps its own.")
    } else {
        locale::text("Missed / frames and P99 cover every measured frame · diagnosis explains the worst retained miss")
    }
}

/// Everything one row of the Frame stalls table says, each cell under its
/// heading's name, whole however narrow its column is.
pub fn stall_diagnosis(app: &App, row: &StallRow) -> String {
    StallColumn::ALL
        .map(|column| {
            format!(
                "{}: {}",
                column.title(),
                stall_row_text(&app.time_zone, column, row)
            )
        })
        .join("\n")
}

fn frame_stalls(canvas: &mut Canvas, app: &App, page: &layout::Stalls, hovered: Option<Control>) {
    let selected = app.selected_stall_index();
    let style = layout::report_style();
    paint_report_table(
        canvas,
        app,
        page.frame,
        page.title,
        locale::text("SeedDesk component frame stalls"),
        page.note,
        stalls_note(app),
        &page.table,
        &layout::stall_columns(),
        app.stall_scroll.held(),
        app.stall_findings
            .is_empty()
            .then(|| locale::text("Nothing has missed a measured refresh deadline.")),
        |index| RowLook {
            selected: selected == Some(index),
            hovered: hovered == Some(Control::StallRow(index)),
            ..RowLook::default()
        },
        |canvas, cell| {
            let _control = seeddesk_app_drawing::shown_text::control();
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
    let mut draw = Draw::new(canvas, &app.text);
    for (area, label, control) in [
        (page.copy, "Copy diagnosis", Control::CopyDiagnosis),
        (page.jump, "Jump to process", Control::JumpToProcess),
        (page.clear, "Clear stalls", Control::ClearStalls),
    ] {
        draw.button(
            area,
            locale::text(label),
            controls::Look::Plain,
            app.button_state_under(control, hovered),
        );
    }
}

fn tab_strip(canvas: &mut Canvas, app: &App, frame: &layout::Frame, hovered: Option<Control>) {
    let mut strip = app.tab_strip();
    for (tab, page) in strip.iter_mut().zip(Tab::ALL) {
        *tab = tab.state(app.button_state_under(Control::Page(page), hovered));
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
            app.frozen_at().map_or_else(
                || {
                    Words::quiet(locale::msg1(
                        "Processes: {count}",
                        "count",
                        &format::thousands(app.reading.processes.len() as u64),
                    ))
                },
                |at| {
                    Words::plain(locale::msg1(
                        "Frozen at {time}",
                        "time",
                        &format::clock(at, &app.time_zone),
                    ))
                },
            ),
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

/// How many processes there are, and how many of them the filter matches: not
/// the rows it keeps only to say where a match stands.
pub fn summary(app: &App) -> String {
    let count = app.reading.processes.len() as u64;
    let total = format::thousands(count);
    if app.filter.is_empty() {
        locale::plural("{count} processes", count, &[("count", &total)])
    } else {
        locale::message(
            "{shown} of {total} processes",
            &[
                ("shown", &format::thousands(app.matches() as u64)),
                ("total", &total),
            ],
        )
    }
}

/// What the list says in place of its rows when the filter matches none.
pub fn nothing_matches(app: &App) -> Option<&'static str> {
    (app.view.is_empty() && !app.filter.is_empty())
        .then(|| locale::text("Nothing in the list matches that."))
}

/// How the selected process was started, or its name where that is not known:
/// what **Copy command** copies.
pub fn detail(app: &App) -> &str {
    match app.selected_row() {
        Some(row) if row.process.command.is_empty() => &row.process.name,
        Some(row) => &row.process.command,
        None => locale::text("Choose a process to see how it was started."),
    }
}

fn processes(canvas: &mut Canvas, app: &App, page: &layout::Processes, hovered: Option<Control>) {
    Draw::new(canvas, &app.text).left(
        page.summary,
        &summary(app),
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
        |index| app.button_state_under(Control::Arrangement(Arrangement::ALL[index]), hovered),
        &layout::arrangement_style(),
    );
    filter_field(canvas, app, page);

    process_table(canvas, app, page, hovered);

    let mut draw = Draw::new(canvas, &app.text);
    draw.note(page.detail.inset_xy(2, 0), detail(app));
    draw.button(
        page.find_window,
        locale::text("Find window…"),
        controls::Look::Plain,
        app.button_state_under(Control::FindWindow, hovered),
    );
    draw.button(
        page.end_task,
        locale::text("End task"),
        controls::Look::Danger,
        app.button_state_under(Control::EndTask, hovered),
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

fn process_table(
    canvas: &mut Canvas,
    app: &App,
    page: &layout::Processes,
    hovered: Option<Control>,
) {
    let style = layout::process_style();
    table::paint(
        canvas,
        &app.text,
        &page.table,
        &app.process_columns(),
        &style,
        app.sort.sorted(&app.columns),
        process_pointer(app, hovered),
        |index| {
            let row = app.row_id(index);
            RowLook {
                selected: row.is_some() && app.selected == row,
                hovered: row.is_some_and(|row| {
                    hovered == Some(Control::Row(row)) || hovered == Some(Control::Disclosure(row))
                }),
                ..RowLook::default()
            }
        },
        |canvas, cell| process_cell(canvas, app, &style, cell),
    );
    if let Some(words) = nothing_matches(app) {
        table::paint_empty(canvas, &app.text, &page.table, &style, words);
    }
    app.column_reorder.paint(
        canvas,
        seeddesk_app_widgets::reorder::Axis::Horizontal,
        page.table.header,
        &app.column_rows(&page.table),
    );
}

fn process_cell(canvas: &mut Canvas, app: &App, style: &table::TableStyle, cell: &CellAt) {
    let _control = seeddesk_app_drawing::shown_text::control();
    let (Some(row), Some(column)) = (app.view.get(cell.row), app.columns.get(cell.column)) else {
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
        &row_text(app, *column, cell.row),
        ink,
    );
}

const NOTE_GAP: i32 = 6;

/// What follows the name in a row whose figures add up more than one process:
/// how many an app has, or how many a closed branch hides.
pub fn count_note(shape: Shape) -> Option<String> {
    if let Some(app) = shape.app {
        let count = app.processes as u64;
        return Some(locale::plural(
            "{count} processes",
            count,
            &[("count", &format::thousands(count))],
        ));
    }
    match shape.branch {
        Branch::Closed { hidden } => Some(format!("+{}", format::thousands(hidden as u64))),
        Branch::Leaf | Branch::Open => None,
    }
}

/// The dedicated cores a process runs on, and how many, where the machine
/// says.
pub fn cores_note(row: &ProcessReading) -> Option<String> {
    row.dedicated_cores.then(|| {
        row.dedicated_core_count
            .and_then(|count| u8::try_from(count).ok())
            .map_or_else(
                || locale::text("dedicated cores").to_owned(),
                |count| locale::render(&Scheduling::DedicatedCores(count).message()),
            )
    })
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
    let accent = style.ink_on(cell.look, theme::tab_accent());
    let notes: Vec<(String, u32)> = count_note(shape)
        .map(|note| (note, muted))
        .into_iter()
        .chain(cores_note(row).map(|note| (note, accent)))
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

fn process_pointer(app: &App, hovered: Option<Control>) -> table::Pointer {
    let part = |control: Option<Control>| match control? {
        Control::Heading(column) => app
            .columns
            .iter()
            .position(|each| *each == column)
            .map(Part::Heading),
        Control::ColumnDivider(index) => Some(Part::Divider(index)),
        Control::ScrollThumb => Some(Part::Thumb),
        Control::ScrollTrack => Some(Part::Track),
        Control::Row(row) | Control::Disclosure(row) => app.index_of(row).map(Part::Row),
        _ => None,
    };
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
/// comparing figures. A state that needs somebody stands out: a stopped process does nothing until
/// it is resumed, and a zombie waits for a parent that does not clear it away.
fn cell_colour(column: Column, row: &ProcessReading) -> u32 {
    match column {
        Column::Name => theme::role_text_strong(),
        Column::Status => match row.process.state {
            State::Stopped => theme::heat(0.5),
            State::Zombie => theme::role_text_error(),
            _ => theme::role_text_muted(),
        },
        Column::User | Column::Launched => theme::role_text_muted(),
        Column::Cpu => match row.load {
            // A quarter of the machine is a lot for one process, so the scale
            // is read against that rather than against every core at once.
            Some(load) => theme::heat(load * 4.0),
            None => theme::role_text_muted(),
        },
        // A figure nobody measured, or one of nothing at all, stands back
        // behind those that say something.
        Column::Disk => measured_ink(row.disk.map(ProcessDisk::total_per_second)),
        Column::Network => measured_ink(row.network.map(ProcessNetwork::total_per_second)),
        Column::Vram => measured_ink(row.vram),
        Column::Gpu => measured_ink(row.gpu.map(|load| u64::from(load > 0.0))),
        Column::Pid | Column::Nice | Column::Memory | Column::Threads | Column::CpuTime => {
            theme::role_text()
        }
    }
}

fn measured_ink(figure: Option<u64>) -> u32 {
    if figure.is_some_and(|figure| figure > 0) {
        theme::role_text()
    } else {
        theme::role_text_muted()
    }
}

pub const PERFORMANCE_DRAW: WidgetSource = widget_source!(Draw);

fn performance(
    canvas: &mut Canvas,
    app: &App,
    page: &layout::Performance,
    hovered: Option<Control>,
) {
    time_window_choice(canvas, app, page, hovered);
    canvas.clipped(page.viewport, |canvas| {
        performance_page(canvas, app, page, hovered);
    });
    page_scrollbar(canvas, app, page);
}

pub const TIME_WINDOW_DRAW: WidgetSource = widget_source!(Draw);

fn time_window_choice(
    canvas: &mut Canvas,
    app: &App,
    page: &layout::Performance,
    hovered: Option<Control>,
) {
    if !page.time_window_label.is_empty() {
        Draw::new(canvas, &app.text).left(
            page.time_window_label,
            locale::text(layout::TIME_WINDOW_LABEL),
            theme::text_size(),
            theme::role_text_muted(),
        );
    }
    choice::segmented_in(
        canvas,
        &app.text,
        page.time_window,
        &page.time_windows,
        &TimeWindow::ALL.map(TimeWindow::label),
        Some(app.time_window.index()),
        |index| app.button_state_under(Control::TimeWindow(TimeWindow::ALL[index]), hovered),
        &layout::arrangement_style(),
    );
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

/// What stands beside each label of [`FIGURE_BOXES`].
pub fn figure_values(app: &App) -> [[String; 4]; 3] {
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
    [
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
            measured(swap_reading(memory)),
        ],
    ]
}

/// How much swap is in use, of how much there is where there is any.
fn swap_reading(memory: crate::system::Memory) -> String {
    let used = format::bytes(memory.swap_used());
    if memory.swap_total > 0 {
        format!("{used} / {}", format::bytes(memory.swap_total))
    } else {
        used
    }
}

fn performance_page(
    canvas: &mut Canvas,
    app: &App,
    page: &layout::Performance,
    hovered: Option<Control>,
) {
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
            ProcessMetric::Cpu,
        ),
        (
            &page.memory,
            locale::text("Physical memory"),
            locale::text("Physical memory usage history"),
            app.memory_fraction(),
            ProcessMetric::Memory,
        ),
        (
            &page.gpu,
            locale::text("GPU"),
            gpu_history_title.as_str(),
            graphics.load,
            ProcessMetric::Gpu,
        ),
        (
            &page.vram,
            locale::text("VRAM"),
            vram_history_title.as_str(),
            app.vram_fraction(),
            ProcessMetric::Vram,
        ),
    ];
    for (panel, title, graph_title, fraction, metric) in standard {
        if page.shows(panel_area(panel)) {
            meter_panel(canvas, app, panel, title, graph_title, fraction, metric);
        }
    }
    if page.shows(panel_area(&page.network)) {
        network_panel(canvas, app, &page.network);
    }
    if page.shows(panel_area(&page.disk)) {
        disk_panel(canvas, app, page, hovered);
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
            &regional::integer(page.core_cells.len()),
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

    let values = figure_values(app);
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
    if let Some(selection) = app.shown_history_selection_on(page) {
        canvas.fill(
            layout::history_column_on(app, page, selection),
            theme::graph_selected(),
        );
        if let Some(legend) = layout::process_legend_on(app, page, selection) {
            legend.paint(canvas, &app.text);
        }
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
            Some(kind) => format!("{} {}", format::bytes(disk.size), locale::text(kind)),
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

fn disk_panel(
    canvas: &mut Canvas,
    app: &App,
    page: &layout::Performance,
    hovered: Option<Control>,
) {
    let panel = &page.disk;
    let disk = app.shown_disk();
    let busy = disk.and_then(|disk| disk.busy);
    Draw::new(canvas, &app.text).heading(panel.title, locale::text(DISK_TITLE));
    segmented_meter(canvas, panel.bar, busy.unwrap_or(0.0));
    let (reading, lines) = disk_readout(app, panel.readout);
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
    disk_chooser(canvas, app, page.disk_chooser, hovered);
    Draw::new(canvas, &app.text).note(panel.graph_title, &disk_caption(app));
    history_graph(canvas, app, panel.graph, ProcessMetric::Disk);
}

/// Lays out the disk readout and 2/1/0 rate lines to fit height, centering them as one group so
/// rates stay anchored under the figure they explain.
pub fn disk_readout(app: &App, readout: Rect) -> (Rect, Vec<Rect>) {
    let line = app.text.line_height(theme::small_text_size());
    let figure = layout::readout_height(app);
    let lines = if readout.height >= figure + line * 2 {
        2
    } else if readout.height >= figure + line {
        1
    } else {
        return (readout, Vec::new());
    };
    let group = figure + line * lines;
    let top = readout.y + (readout.height - group) / 2;
    let reading = Rect::new(readout.x, top, readout.width, figure);
    let rows = (0..lines)
        .map(|index| {
            Rect::new(
                readout.x,
                reading.bottom() + index * line,
                readout.width,
                line,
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

fn disk_chooser(canvas: &mut Canvas, app: &App, area: Rect, hovered: Option<Control>) {
    chooser_field(
        canvas,
        app,
        area,
        &app.disk_chooser_text(),
        app.disk_chooser.is_open(),
        hovered == Some(Control::DiskChooser),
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
    canvas.cover(frame);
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
    let chart = history_graph(canvas, app, panel.graph, ProcessMetric::DiskWait);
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
        StorageColumn::SpareLeft => {
            or_dash(drive.available_spare_percent, |spare| format!("{spare}%"))
        }
        StorageColumn::Temperature => or_dash(drive.temperature_celsius, |celsius| {
            format!("{} °C", regional::integer(celsius))
        }),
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

/// What stands under the Storage lifetime heading.
pub fn storage_note() -> &'static str {
    locale::text("Drive-reported host writes · rated life is not a failure date · time uses powered-on hours")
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
        storage_note(),
        &table.table,
        &table.columns,
        app.storage_scroll.held(),
        empty,
        |_| RowLook::default(),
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

pub fn process_legend_title(
    metric: ProcessMetric,
    taken: u64,
    now: u64,
    zone: &TimeZone,
) -> String {
    format!(
        "{} — {} · {}",
        metric.title(),
        format::ago(taken, now),
        format::clock(taken, zone)
    )
}

/// The heading of a breakdown that stays until it is put away. It says no age,
/// which would change every second under a selection of its text.
pub fn pinned_legend_title(metric: ProcessMetric, taken: u64, zone: &TimeZone) -> String {
    locale::message(
        "{graph} — pinned at {time}",
        &[
            ("graph", metric.title()),
            ("time", &format::clock(taken, zone)),
        ],
    )
}

/// What a breakdown says of a column that stands for several readings.
pub fn process_legend_peak((first, last): (u64, u64), zone: &TimeZone) -> String {
    locale::message(
        "Highest reading from {from} to {to}",
        &[
            ("from", &format::clock(first, zone)),
            ("to", &format::clock(last, zone)),
        ],
    )
}

/// Returns the graph sample's own machine-wide (or selected `disk`) total, not a sum of the bounded
/// retained process rows. Where the memory the share is of has a known size, its bytes are said
/// too, to compare with the processes' own.
pub fn process_legend_total(
    metric: ProcessMetric,
    sample: &Sample,
    disk: Option<&str>,
    capacity: Option<u64>,
) -> String {
    let share = match metric {
        ProcessMetric::Memory => Some(sample.memory),
        ProcessMetric::Vram => sample.vram,
        _ => None,
    };
    if let Some((share, capacity)) = share.zip(capacity) {
        let used = (share.clamp(0.0, 1.0) * capacity as f64).round() as u64;
        return locale::message(
            "Total: {used} of {total} ({percent})",
            &[
                ("used", &format::bytes(used)),
                ("total", &format::bytes(capacity)),
                ("percent", &format::percent(share)),
            ],
        );
    }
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
    let mut rows = Vec::new();
    if let Some(among) = selection.among {
        rows.push(Row::note(process_legend_peak(among, &app.time_zone)));
    }
    if !breakdown.recorded || (breakdown.rows.is_empty() && breakdown.unassigned_network.is_none())
    {
        rows.push(Row::note(process_legend_empty(metric, breakdown.recorded)));
    } else {
        // The figures above are one disk's, and no process is measured by disk.
        if metric == ProcessMetric::Disk {
            rows.push(Row::note(locale::text("Processes, across all disks:")));
        }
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
    let taken = breakdown.sample.taken;
    let machine = &app.reading.machine;
    let capacity = match metric {
        ProcessMetric::Memory => machine.memory.total,
        ProcessMetric::Vram => machine.graphics.memory.total,
        _ => 0,
    };
    Readout {
        heading: Some(if app.pinned_history().is_some() {
            pinned_legend_title(metric, taken, &app.time_zone)
        } else {
            process_legend_title(metric, taken, app.wall_seconds(), &app.time_zone)
        }),
        lead: Some(process_legend_total(
            metric,
            breakdown.sample,
            app.shown_disk().map(|disk| disk.name.as_str()),
            (capacity > 0).then_some(capacity),
        )),
        rows,
    }
}

pub const METER_PANEL_DRAW: WidgetSource = widget_source!(Draw);

fn meter_panel(
    canvas: &mut Canvas,
    app: &App,
    panel: &Meter,
    title: &str,
    graph_title: &str,
    fraction: Option<f64>,
    metric: ProcessMetric,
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
    history_graph(canvas, app, panel.graph, metric);
}

/// The top of the shared network scale: above everything the graph shows now,
/// and nothing it showed earlier. Powers of two keep it steady while a rate
/// moves around and make the binary byte units in its caption exact.
pub fn network_scale(app: &App) -> u64 {
    let network = &app.reading.machine.network;
    app.network_peak()
        .max(network.received_per_second.unwrap_or(0))
        .max(network.sent_per_second.unwrap_or(0))
        .max(1024)
        .checked_next_power_of_two()
        .unwrap_or(u64::MAX)
}

/// What stands over the network graph: its scale, with as many words round it
/// as `width` has room for.
pub fn network_caption(app: &App, scale: u64, width: i32) -> String {
    if app.reading.machine.network.interfaces == 0 {
        return locale::text("No network adapters").to_owned();
    }
    let rate = format::rate(scale);
    ["Traffic history · scale {scale}", "Scale {scale}"]
        .into_iter()
        .map(|words| locale::msg1(words, "scale", &rate))
        .find(|words| app.text.measure(words, theme::small_text_size()) <= width)
        .unwrap_or(rate)
}

/// Network has two honest readings rather than one invented percentage: both
/// rates share one autoscaling graph and the meter shows the busier direction
/// against that same stated scale.
pub const NETWORK_PANEL_DRAW: WidgetSource = widget_source!(Draw);

fn network_panel(canvas: &mut Canvas, app: &App, panel: &Meter) {
    let network = app.reading.machine.network;
    let scale = network_scale(app);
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
    let graph_title = network_caption(app, scale, panel.graph_title.width);
    let mut draw = Draw::new(canvas, &app.text);
    draw.left(
        receive_area,
        &receive_text,
        theme::small_text_size(),
        theme::role_network_receive(),
    );
    draw.left(
        send_area,
        &send_text,
        theme::small_text_size(),
        theme::role_network_send(),
    );
    draw.note(panel.graph_title, &graph_title);
    network_graph(canvas, app, panel.graph, scale);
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
            lit_meter(
                canvas,
                Rect::new(
                    inside.x,
                    inside.bottom() - (index + 1) * step + SPACING,
                    inside.width,
                    SEGMENT,
                ),
            );
        }
    });
}

/// The lit part of a meter. It is the reading itself, so high contrast draws it
/// as strongly as a line, where a surface of its size would fade into the face.
fn lit_meter(canvas: &mut Canvas, area: Rect) {
    canvas.inked(Ink::Edge, |canvas| {
        canvas.fill(area, theme::role_meter_on());
    });
}

pub const CORE_METER_DRAW: WidgetSource = widget_source!(Draw);

fn core_meter(canvas: &mut Canvas, text: &Text, area: Rect, index: usize, load: f64) {
    theme::bevel().sunken(canvas, area, theme::role_meter_off());
    let inside = area.inset(theme::bevel_depth());
    if inside.is_empty() {
        return;
    }
    // Room for two digits at any text size, while the meter keeps half the cell.
    let number = (inside.width / 3)
        .clamp(0, 18)
        .max(text.measure("00", theme::small_text_size()))
        .min(inside.width / 2);
    let (label, bar) = inside.split_left(number);
    let load = if load.is_finite() {
        load.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = (f64::from(bar.width) * load).round() as i32;
    lit_meter(
        canvas,
        Rect::new(bar.x, bar.y, filled.clamp(0, bar.width), bar.height),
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

/// History series styling: filled columns with a lit top edge that remains visible above the floor
/// whenever the reading is > 0.
pub const HISTORY_SERIES_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn history_series<'a>(chart: &Chart, name: &'a str, points: &'a [(f64, f64)]) -> Series<'a> {
    Series::new(
        name,
        theme::role_graph_fill(),
        series::Look::Bars {
            width: one_pixel(chart),
            cap: Some((theme::role_graph_line(), 1)),
            least: 1,
            mirrored: false,
        },
        points,
    )
}

/// How much of the time along the bottom of `chart` one pixel stands for.
fn one_pixel(chart: &Chart) -> f64 {
    chart.x.span.length() / f64::from(chart.plot.width.max(1))
}

fn history_graph(canvas: &mut Canvas, app: &App, graph: Rect, metric: ProcessMetric) -> Chart {
    let chart = layout::history_chart(app, graph, 1.0);
    chart.paint(canvas, &app.text, None);
    let points = app.graph_points(metric, chart.plot.width);
    chart.paint_series(canvas, &history_series(&chart, "", &points));
    // The lit edge runs up and down the sides of the curve as well: a spike
    // one pixel wide would otherwise be as quiet as a line of the grid.
    let edge = series::Look::Steps {
        width: one_pixel(&chart),
        thickness: 1,
        least: 1,
    };
    chart.paint_series(
        canvas,
        &Series::new("", theme::role_graph_line(), edge, &points),
    );
    chart
}

pub const NETWORK_SERIES_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn network_series<'a>(
    chart: &Chart,
    names: [&'a str; 2],
    points: &'a [Vec<(f64, f64)>; 2],
) -> [Series<'a>; 2] {
    let look = |thickness| series::Look::Steps {
        width: one_pixel(chart),
        thickness,
        least: 1,
    };
    // High contrast leaves the two colours little of their hue, so there the
    // received line, which is drawn first, is also the thicker one.
    let received = if seeddesk_ui::appearance::high_contrast() {
        2
    } else {
        1
    };
    [
        Series::new(
            names[0],
            theme::role_network_receive(),
            look(received),
            &points[0],
        ),
        Series::new(names[1], theme::role_network_send(), look(1), &points[1]),
    ]
}

fn network_graph(canvas: &mut Canvas, app: &App, graph: Rect, scale: u64) {
    let chart = layout::history_chart(app, graph, scale as f64);
    chart.paint(canvas, &app.text, None);
    let points = app.network_points(chart.plot.width);
    for trace in network_series(&chart, ["", ""], &points) {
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
            temperature_celsius: None,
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
        graphics_history_title, history_graph, network_caption, network_graph, network_scale,
        pinned_legend_title, process_legend_empty, process_legend_name, process_legend_peak,
        process_legend_readout, process_legend_remainder, process_legend_title,
        process_legend_total, process_legend_value, segmented_meter, stall_cell_text,
        storage_cell_text, waiting_reading, waiting_title, WAITING_TITLES,
    };
    use crate::app::{
        App, Arrangement, Column, Control, HistorySelection, ProcessMetric, RowId, StallColumn,
        StorageColumn, Tab, TimeWindow,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::history::ProcessHistory;
    use crate::layout;
    use crate::record::{HistoricalProcess, Sample};
    use crate::stalls::{BuildSummary, Finding as StallFinding};
    use crate::storage::{Health, Kind, SolidStateDrive};
    use crate::system::{Process, ProcessReading, State};
    use crate::test_support::{disk, nvme_drive_smart, text, unmeasured_app, AppearanceGuard};
    use crate::theme;
    use seeddesk_app_services::localtime::TimeZone;
    use seeddesk_app_services::regional::{self, Language, Preferences, Region};
    use seeddesk_app_ui::stall::{
        FrameChange, FrameDistribution, FrameOccurrence, FrameSite, FrameStage, FrameStageSummary,
        FrameStageTiming, FrameTrigger, FrameView, LATENCY_BUCKETS,
    };
    use seeddesk_app_widgets::controls::{ButtonStyle, Look as ButtonLook};
    use seeddesk_app_widgets::table;
    use seeddesk_ui::appearance::TextSize;
    use seeddesk_ui::ButtonState;

    fn german() -> Preferences {
        Preferences {
            language: Language::German,
            language_selected: true,
            region: Some(Region::Germany),
            ..Preferences::default()
        }
    }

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
                name: row.process.name.as_str().into(),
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
    fn a_fractional_pacing_is_rounded_and_written_as_the_region_writes_it() {
        use crate::stalls::{MeasuredApplication, Row as StallRow};
        let row = StallRow::from(MeasuredApplication {
            pacing_intervals: 3,
            pacing_periods: 10,
            inputs_slow: 0,
            ..MeasuredApplication::late_without_reporting()
        });
        let diagnosis = || super::stall_row_text(&TimeZone::utc(), StallColumn::Diagnosis, &row);
        assert_eq!(diagnosis(), "its own work · a frame every 3.3 refreshes");
        regional::with_preferences(&german(), || {
            assert_eq!(
                diagnosis(),
                "Eigene Arbeit · Ein Frame alle 3,3 Bildwiederholungen"
            );
        });
    }

    #[test]
    fn a_diagnosis_is_written_in_the_language_shown() {
        use FrameChange as Change;
        use FrameTrigger as Trigger;
        let views = [
            FrameView::Primary,
            FrameView::FileReview,
            FrameView::VirtualMachine,
            FrameView::DesktopShell,
            FrameView::StatusIcon,
        ];
        let triggers = [
            Trigger::Update,
            Trigger::Coalesced,
            Trigger::Animation,
            Trigger::Restore,
            Trigger::Keyboard,
            Trigger::Pointer,
            Trigger::Clock,
            Trigger::Window,
            Trigger::Application,
            Trigger::Service,
            Trigger::Capture,
            Trigger::Session,
            Trigger::Inspection,
        ];
        let changes = [
            Change::First,
            Change::Resized,
            Change::ScaleChanged,
            Change::RefreshChanged,
            Change::ResizedAndScaleChanged,
            Change::ResizedAndRefreshChanged,
            Change::ScaleAndRefreshChanged,
            Change::ResizedScaleAndRefreshChanged,
            Change::Steady,
        ];
        assert_eq!(
            super::short_change(Change::ResizedScaleAndRefreshChanged),
            "resized+scale+refresh"
        );
        let written = |finding: &StallFinding| {
            [StallColumn::Diagnosis, StallColumn::FrameSite]
                .map(|column| stall_cell_text(&TimeZone::utc(), column, finding))
        };
        for language in Language::ALL {
            let preferences = Preferences {
                language,
                language_selected: true,
                ..Preferences::default()
            };
            // Every token is in every catalog: a missing one panics here.
            regional::with_preferences(&preferences, || {
                for site in FrameSite::ALL {
                    assert!(!super::short_site(site).is_empty());
                    assert!(!crate::locale::text(site.title()).is_empty());
                }
                for stage in FrameStage::ALL {
                    assert!(!crate::locale::text(stage.title()).is_empty());
                }
                for view in views {
                    assert!(!super::short_view(view).is_empty());
                }
                for trigger in triggers {
                    assert!(!super::short_trigger(trigger).is_empty());
                }
                for change in changes {
                    assert!(!super::short_change(change).is_empty());
                }
            });
        }
        let finding = StallFinding::missed_by(41, 2_000);
        regional::with_preferences(&german(), || {
            assert_eq!(
                written(&finding),
                [
                    "Nicht zugeordnet · CPU 90% · Hauptansicht/Aktualisierung/erster",
                    "Fenster · PID 41 #7"
                ]
            );
        });
        assert_eq!(
            written(&finding),
            [
                "unattributed · CPU 90% · primary/update/first",
                "window · PID 41 #7"
            ]
        );
    }

    #[test]
    fn every_action_button_holds_its_whole_label_in_every_language() {
        for size in [TextSize::STANDARD, TextSize::LARGEST] {
            let _guard =
                AppearanceGuard::with(|appearance| appearance.preferences.text_size = size);
            for language in Language::ALL {
                let preferences = Preferences {
                    language,
                    language_selected: true,
                    ..Preferences::default()
                };
                regional::with_preferences(&preferences, || {
                    let mut app = app();
                    app.resized(1000, 760);
                    let style = ButtonStyle::bevelled(ButtonLook::Plain);
                    let whole = |app: &App| {
                        let processes = layout::processes(app);
                        let stalls = layout::stalls(app);
                        for (area, label) in [
                            (processes.find_window, "Find window…"),
                            (processes.end_task, "End task"),
                            (stalls.copy, "Copy diagnosis"),
                            (stalls.jump, "Jump to process"),
                            (stalls.clear, "Clear stalls"),
                        ] {
                            let label = crate::locale::text(label);
                            let room = area.width - (style.label_inset + theme::bevel_depth()) * 2;
                            assert_eq!(
                                app.text.ellipsize(label, style.label_size, room),
                                label,
                                "{language:?} {size:?} {}",
                                app.width
                            );
                        }
                    };
                    whole(&app);
                    assert!(layout::stalls(&app).clear.width >= theme::button_width());
                    // The narrowest window shares what there is.
                    app.resized(
                        i32::try_from(theme::MINIMUM_WIDTH).unwrap(),
                        i32::try_from(theme::MINIMUM_HEIGHT).unwrap(),
                    );
                    if size == TextSize::STANDARD {
                        whole(&app);
                    }
                    let stalls = layout::stalls(&app);
                    assert!(stalls.copy.x >= theme::role_padding(), "{language:?}");
                    assert!(stalls.copy.right() <= stalls.jump.x);
                    assert!(stalls.jump.right() <= stalls.clear.x);
                    assert!(stalls.clear.right() <= app.width - theme::role_padding());
                });
            }
        }
    }

    #[test]
    fn notes_wrap_inside_their_bands_in_german_and_larger_text() {
        let _guard = AppearanceGuard::with(|appearance| {
            appearance.preferences.text_size = TextSize::LARGEST;
        });
        regional::with_preferences(&german(), || {
            for (width, height) in [(1000, 760), (560, 380)] {
                let mut app = app();
                app.resized(width, height);
                app.tab = Tab::Stalls;
                let page = layout::stalls(&app);
                let storage = layout::performance(&app).storage;
                for (area, words) in [
                    (page.note, super::stalls_note(&app)),
                    (storage.note, super::storage_note()),
                ] {
                    let lines = layout::note_lines(&app, area, words);
                    for (line, words) in &lines {
                        assert!(line.y >= area.y && line.bottom() <= area.bottom());
                        assert!(
                            app.text.measure(words, theme::small_text_size()) <= area.width,
                            "{words}"
                        );
                    }
                    let joined = lines
                        .iter()
                        .map(|(_, words)| words.trim())
                        .collect::<Vec<_>>()
                        .join(" ");
                    assert_eq!(joined, words, "nothing is left out");
                }
                assert!(page.note.bottom() <= page.table.area.y);
                assert!(storage.note.bottom() <= storage.table.area.y);
                app.stall_findings = vec![StallFinding::missed_by(41, 2_000).into()];
                assert!(app.key(crate::app::Key::Home, Default::default(), None));
                assert!(Window::render(&app).ink(page.note) > 0);
                app.tab = Tab::Performance;
                let page = layout::performance(&app);
                app.performance_scroll
                    .set(page.extent.furthest(), page.extent);
                let note = layout::performance(&app).storage.note;
                assert!(Window::render(&app).ink(note) > 0);
            }
        });
    }

    #[test]
    fn the_hover_legend_grows_with_the_text_and_holds_its_heading() {
        let standard = theme::process_legend_style();
        let larger = AppearanceGuard::with(|appearance| {
            appearance.preferences.text_size = TextSize::LARGEST;
        });
        let large = theme::process_legend_style();
        assert!(large.width > standard.width);
        assert!(large.value_width > standard.value_width);
        drop(larger);
        let mut app = app();
        app.tab = Tab::Performance;
        app.resized(1000, 760);
        regional::with_preferences(&german(), || {
            let size = theme::process_legend_style().size;
            for metric in ProcessMetric::ALL {
                let heading = process_legend_title(metric, 0, 3_599, &TimeZone::utc());
                assert!(heading.contains("vor 59 Minuten"), "{heading}");
                let readout = seeddesk_app_widgets::chart::readout::Readout {
                    heading: Some(heading.clone()),
                    lead: None,
                    rows: vec![seeddesk_app_widgets::chart::readout::Row::note("")],
                };
                let placed = layout::place_legend(
                    &app,
                    &layout::performance(&app),
                    HistorySelection::at(metric, 0),
                    &readout,
                );
                let (line, _) = placed.rows().next().expect("one line");
                assert!(app.text.measure(&heading, size) <= line.width, "{heading}");
            }
        });
    }

    #[test]
    fn text_behind_an_open_list_cannot_be_reached() {
        let mut app = disk_app();
        app.machines = (0..6).map(|index| format!("machine-{index}")).collect();
        app.resized(1000, 760);
        let covered = |app: &App| {
            let mut window = Window::new(app.width, app.height);
            let ((), shown) = seeddesk_app_drawing::shown_text::recording(
                Vec::new(),
                (1, (app.width, app.height)),
                || frame(&mut window.canvas(), app),
            );
            let heading = layout::performance(app).cpu.graph_title;
            (heading, shown)
        };
        let over = |shown: &seeddesk_ui::shown_text::ShownText, x: i32, y: i32| {
            seeddesk_ui::shown_text::TextSelection::over_text(shown, x as f32, y as f32, false)
        };
        // The list of machines hangs over the Performance page's headings.
        let field = layout::frame(&app).machine_chooser;
        crate::test_support::click_rect(&mut app, field);
        let list = Rect::from(layout::machine_list(&app).frame);
        let (_, open) = covered(&app);
        app.machine_chooser.close();
        let (_, closed) = covered(&app);
        let mut behind = 0;
        for y in list.y..list.bottom() {
            for x in list.x..list.right() {
                if over(&closed, x, y) {
                    behind += 1;
                    assert!(!over(&open, x, y), "{x},{y} reaches the page");
                }
            }
        }
        assert!(behind > 0, "the list stands over some of the page's text");
    }

    #[test]
    fn swap_is_said_with_how_much_there_is_of_it() {
        let mut app = app();
        let swap = |app: &App| super::figure_values(app)[2][3].clone();
        let memory = &mut app.reading.machine.memory;
        (memory.swap_total, memory.swap_free) = (8 << 30, (8 << 30) - (1228 << 20));
        assert_eq!(swap(&app), "1.2 GiB / 8.0 GiB");
        let memory = &mut app.reading.machine.memory;
        (memory.swap_total, memory.swap_free) = (0, 0);
        assert_eq!(swap(&app), "0 B", "a machine without any");
    }

    #[test]
    fn a_drives_warmth_and_spare_blocks_are_said_where_it_reports_them() {
        let warm = drive(20);
        let silent = SolidStateDrive {
            available_spare_percent: None,
            temperature_celsius: None,
            ..drive(20)
        };
        for (column, said) in [
            (StorageColumn::SpareLeft, "98%"),
            (StorageColumn::Temperature, "42 °C"),
        ] {
            assert_eq!(storage_cell_text(column, Some(1), &warm), said);
            assert_eq!(storage_cell_text(column, Some(1), &silent), "—");
        }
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

        app.selected = app.row_id(1);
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
        app.recorded_history(
            (1_000..)
                .zip([0.1, 0.4, 0.9, 0.5])
                .map(|(taken, value)| Sample {
                    taken,
                    cpu: Some(value),
                    memory: value,
                    gpu: Some(value),
                    vram: Some(value / 2.0),
                    received: Some(1 << 20),
                    sent: Some(3 << 19),
                    ..Sample::default()
                })
                .collect(),
        );
        let window = Window::render(&app);

        let page = layout::performance(&app);
        assert!(
            window.count(page.cpu.bar, theme::role_meter_on()) > 0
                || app.reading.machine.cpu_load.unwrap_or(0.0) == 0.0,
            "the meter is lit as far as the machine is busy"
        );
        assert!(
            window.count(page.cpu.plot, theme::role_graph_line()) >= 4,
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
        // A narrower card has fewer pixels for the same four seconds.
        assert!(window.count(page.gpu.plot, theme::role_graph_line()) >= 2);
        assert!(window.count(page.vram.plot, theme::role_graph_line()) >= 2);
        assert!(window.count(page.network.plot, theme::role_network_receive()) > 0);
        assert!(window.count(page.network.plot, theme::role_network_send()) > 0);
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

    /// Readings of the network alone, one second apart.
    fn traffic(app: &mut App, rates: &[(u64, u64)]) {
        app.recorded_history(
            (1_000..)
                .zip(rates)
                .map(|(taken, (received, sent))| Sample {
                    taken,
                    received: Some(*received),
                    sent: Some(*sent),
                    ..Sample::default()
                })
                .collect(),
        );
    }

    #[test]
    fn network_history_shares_a_stable_scale_without_merging_its_directions() {
        let mut app = app();
        traffic(&mut app, &[(800, 100)]);
        assert_eq!(network_scale(&app), 1024);
        traffic(&mut app, &[(800, 100), (1025, 4096)]);
        assert_eq!(network_scale(&app), 4096);

        // One pixel for each second of the shortest window.
        let graph = Rect::new(0, 0, 302, 60);
        let mut window = Window::new(graph.width, graph.height);
        network_graph(&mut window.canvas(), &app, graph, 4096);
        let plot = layout::history_chart(&app, graph, 4096.0).plot;
        assert_eq!(plot.width, 300);
        assert!(window.count(plot, theme::role_network_receive()) > 0);
        assert!(window.count(plot, theme::role_network_send()) > 0);

        traffic(&mut app, &[(4096, 0), (1024, 0)]);
        let mut window = Window::new(graph.width, graph.height);
        network_graph(&mut window.canvas(), &app, graph, 4096);
        let older_column = Rect::new(plot.right() - 2, plot.y, 1, plot.height);
        assert!(
            window.count(older_column, theme::role_network_receive()) > plot.height as usize / 2,
            "a falling trace connects its high older sample to its low newer sample"
        );
        assert_eq!(
            window.count(older_column, theme::role_network_send()),
            0,
            "and a direction that stayed at nought is not drawn along the floor"
        );
    }

    #[test]
    fn the_network_scale_follows_what_is_in_sight_and_its_caption_fits() {
        let mut app = app();
        app.tab = Tab::Performance;
        app.reading.machine.network.interfaces = 1;
        let end = 1_700_000_000;
        app.recorded_history(
            (0..8_000)
                .rev()
                .map(|back| Sample {
                    taken: end - back,
                    received: Some(if back == 7_200 { 900 << 20 } else { 10 << 20 }),
                    sent: Some(1 << 20),
                    ..Sample::default()
                })
                .collect(),
        );
        for (window, scale) in [
            (TimeWindow::FiveMinutes, 16 << 20),
            (TimeWindow::OneHour, 16 << 20),
            (TimeWindow::ThreeHours, 1 << 30),
        ] {
            app.show_time_window(window);
            assert_eq!(network_scale(&app), scale, "{window:?}");
        }
        for text_size in [TextSize::STANDARD, TextSize::LARGEST] {
            let _guard =
                AppearanceGuard::with(|appearance| appearance.preferences.text_size = text_size);
            app.text = text();
            app.resized(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
            for scale in [16 << 20, 1 << 30] {
                let room = layout::performance(&app).network.graph_title.width;
                let caption = network_caption(&app, scale, room);
                assert!(caption.contains(&crate::format::rate(scale)), "{caption}");
                assert!(
                    app.text.measure(&caption, theme::small_text_size()) <= room,
                    "{caption} is cut off in {room} at {text_size:?}"
                );
            }
        }
        assert_eq!(
            network_caption(&app, 16 << 20, 10_000),
            "Traffic history · scale 16 MiB/s"
        );
    }

    /// Three hours of the gallery's busy desktop, with one second of load and
    /// one burst of traffic far back in them.
    fn three_hours(app: &mut App) -> u64 {
        let spike = GALLERY_SECONDS - 4_000;
        let last: Vec<Sample> = app
            .shown_samples()
            .iter()
            .map(|sample| Sample::clone(sample))
            .collect();
        let length = last.len() as u64;
        app.recorded_history(
            (0..10_240)
                .rev()
                .map(|back| {
                    let taken = GALLERY_SECONDS - back;
                    let like = &last[(taken % length) as usize];
                    let mut sample = Sample {
                        taken,
                        cpu: like.cpu.map(|load| load / 3.0),
                        ..like.clone()
                    };
                    if taken == spike {
                        sample.cpu = Some(0.95);
                        sample.received = Some(60 << 20);
                    }
                    sample
                })
                .collect(),
        );
        app.show_time_window(TimeWindow::ThreeHours);
        spike
    }

    #[test]
    fn the_graphs_their_clock_and_a_held_view_read_in_every_look() {
        use seeddesk_ui::appearance::{contrast_ratio, presented_argb, theme::ThemeName, Ink};
        let channels = |colour: u32| {
            let [_, red, green, blue] = colour.to_be_bytes();
            [red, green, blue]
        };
        for (look, name, high_contrast, text_size) in [
            ("dark", "original", false, TextSize::STANDARD),
            ("dark-large", "original", false, TextSize::LARGEST),
            ("dark-contrast", "original", true, TextSize::STANDARD),
            ("light", "paper", false, TextSize::STANDARD),
            ("light-large", "paper", false, TextSize::LARGEST),
            ("light-contrast", "paper", true, TextSize::STANDARD),
        ] {
            let _guard = AppearanceGuard::with(|appearance| {
                appearance.preferences.theme = ThemeName::new(name).expect("a shipped theme");
                appearance.preferences.high_contrast = high_contrast;
                appearance.preferences.text_size = text_size;
            });
            let mut app = gallery_performance();
            let spike = three_hours(&mut app);
            app.resized(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
            let page = layout::performance(&app);
            let column =
                layout::history_column(&app, HistorySelection::at(ProcessMetric::Cpu, spike));
            let window = keep_gallery_window(&format!("watch-3h-{look}"), &app);
            let shown = presented_argb(theme::role_graph_line(), Ink::Edge);
            let lit = window.count(
                Rect::new(column.x - 1, page.cpu.plot.y, 3, page.cpu.plot.height),
                shown,
            );
            assert!(
                lit > usize::try_from(page.cpu.plot.height).unwrap() / 2,
                "{look}: one second's spike is lit from the curve to its top: {lit}"
            );
            let chart = layout::history_chart(&app, page.cpu.graph, 1.0);
            let style = chart.style();
            assert!(
                contrast_ratio(channels(style.label), channels(style.face)) >= 4.5,
                "{look}: the clock is read on the graph's own ground"
            );

            app.pointer_moved(
                f64::from(column.centre_x()),
                f64::from(page.cpu.plot.centre_y()),
            );
            assert_eq!(app.hovered_history_selection().unwrap().taken, spike);
            keep_gallery_window(&format!("watch-hover-{look}"), &app);

            app.show_time_window(TimeWindow::FiveMinutes);
            app.freeze_view();
            app.pointer_moved(
                f64::from(page.disk.plot.x + 60),
                f64::from(page.disk.plot.centre_y()),
            );
            assert!(app.press());
            let window = keep_gallery_window(&format!("watch-frozen-pinned-{look}"), &app);
            let button = layout::frame(&app).freeze;
            assert!(window.count(button, theme::role_text_error()) == 0);
            let legend = layout::process_legend(&app, app.pinned_history().unwrap()).unwrap();
            let (last, _) = legend.rows().last().unwrap();
            assert!(last.bottom() <= legend.area.bottom());
            assert!(page.viewport.intersect(legend.area) == legend.area);
        }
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
        let selection = app.hovered_history_selection().expect("a sample there");
        assert_eq!(selection.metric, ProcessMetric::Cpu);
        let breakdown = app
            .process_breakdown(selection)
            .expect("the hovered sample");
        let readout = process_legend_readout(&app, selection, &breakdown);
        assert_eq!(
            readout.rows.len(),
            breakdown.rows.len(),
            "a line for each process"
        );
        let legend = layout::process_legend(&app, selection).expect("its breakdown");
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
        let column = layout::history_column(&app, selection);
        assert!(column.right() == page.cpu.plot.right() && column.width > 0);
        assert_eq!(
            window.count(column, theme::graph_selected()),
            usize::try_from(column.width * page.cpu.plot.height).unwrap_or(0),
            "the exact one-second column is marked"
        );
    }

    #[test]
    fn process_legend_lines_identify_the_process_and_write_the_right_unit() {
        let row = HistoricalProcess {
            pid: 11,
            name: "firefox".into(),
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
            process_legend_title(ProcessMetric::Cpu, 90, 100, &TimeZone::utc()),
            "CPU usage — 10 seconds ago · 00:01:30"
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
            process_legend_total(ProcessMetric::Cpu, &sample, None, None),
            "Total: 35%"
        );
        assert_eq!(
            process_legend_total(ProcessMetric::Memory, &sample, None, None),
            "Total: 50%"
        );
        assert_eq!(
            process_legend_total(ProcessMetric::Gpu, &sample, None, None),
            "Total: 20%"
        );
        assert_eq!(
            process_legend_total(ProcessMetric::Vram, &sample, None, None),
            "Total: 13%"
        );
        assert_eq!(
            process_legend_total(ProcessMetric::Network, &sample, None, None),
            "Total: receive 4.0 MiB/s · send 1.0 MiB/s"
        );
        let of = |metric, capacity| process_legend_total(metric, &sample, None, Some(capacity));
        assert_eq!(
            of(ProcessMetric::Memory, 32 << 30),
            "Total: 16 GiB of 32 GiB (50%)"
        );
        assert_eq!(
            of(ProcessMetric::Vram, 8 << 30),
            "Total: 1.0 GiB of 8.0 GiB (13%)"
        );
        assert_eq!(of(ProcessMetric::Cpu, 8 << 30), "Total: 35%");
        assert_eq!(
            process_legend_peak((90, 97), &TimeZone::utc()),
            "Highest reading from 00:01:30 to 00:01:37"
        );
        assert_eq!(
            pinned_legend_title(ProcessMetric::Cpu, 90, &TimeZone::utc()),
            "CPU usage — pinned at 00:01:30"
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
            name: "firefox".into(),
            received: Some(3 << 20),
            sent: Some(1 << 20),
            ..HistoricalProcess::default()
        };
        let network = HistorySelection::at(ProcessMetric::Network, 90);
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

        let cpu = HistorySelection::at(ProcessMetric::Cpu, 90);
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

        let writer = HistoricalProcess {
            disk_read: Some(0),
            disk_written: Some(5 << 20),
            ..firefox.clone()
        };
        let breakdown = crate::app::ProcessBreakdown {
            sample: &sample,
            rows: vec![&writer],
            remaining: 0,
            unassigned_network: None,
            recorded: true,
        };
        let disk = HistorySelection {
            among: Some((88, 90)),
            ..HistorySelection::at(ProcessMetric::Disk, 90)
        };
        let readout = process_legend_readout(&app, disk, &breakdown);
        assert!(readout.rows[0].name.starts_with("Highest reading from "));
        assert_eq!(
            readout.rows[1],
            super::Row::note("Processes, across all disks:"),
            "the total above is one disk's and the rows below are not"
        );
        assert_eq!(readout.rows[2].value, "5.0 MiB/s");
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
        regional::with_preferences(&german(), || {
            assert!(disk_caption(&app).ends_with(" Festplatte"));
        });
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
        for size in [TextSize::STANDARD, TextSize::LARGEST] {
            let _guard =
                AppearanceGuard::with(|appearance| appearance.preferences.text_size = size);
            let app = app();
            let figure = layout::readout_height(&app);
            let line = app.text.line_height(theme::small_text_size());
            let tall = Rect::new(10, 20, 100, figure + line * 2 + 10);
            let (reading, lines) = disk_readout(&app, tall);
            assert_eq!(lines.len(), 2);
            assert_eq!(reading.height, figure, "{size:?}");
            assert_eq!(lines[0].y, reading.bottom());
            assert_eq!(lines[1].y, lines[0].bottom());
            assert!(lines.iter().all(|each| each.height == line));
            assert_eq!(
                reading.y - tall.y,
                tall.bottom() - lines[1].bottom(),
                "the reading and its rates are centred together"
            );
            let room = |height| disk_readout(&app, Rect::new(0, 0, 100, height)).1.len();
            assert_eq!(room(figure + line * 2), 2);
            assert_eq!(room(figure + line * 2 - 1), 1);
            let short = Rect::new(0, 0, 100, figure + line - 1);
            assert_eq!(disk_readout(&app, short), (short, Vec::new()));
        }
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
    fn an_apps_row_says_what_is_the_apps_and_leaves_the_rest_to_its_processes() {
        let mut app = app();
        for (reading, group) in app.reading.processes.iter_mut().zip([1, 2, 1]) {
            reading.process.parent = 0;
            reading.process.start_ticks = u64::try_from(reading.process.pid).unwrap();
            reading.process.user = "seeddesk".into();
            reading.network_cgroup = Some(group);
        }
        app.reading.processes[0].process.nice = 10;
        app.reading.processes[0].process.state = State::Stopped;
        app.arrange(Arrangement::Apps);
        assert_eq!(app.row_id(0), Some(RowId::App(7)));
        assert_eq!(
            super::count_note(app.shapes[0]).as_deref(),
            Some("2 processes")
        );
        let says = |app: &App, column| super::row_text(app, column, 0);
        assert_eq!(says(&app, Column::Name), "bash");
        assert_eq!(says(&app, Column::Pid), "", "no one process's number");
        assert_eq!(says(&app, Column::User), "seeddesk", "the same for both");
        assert_eq!(says(&app, Column::Nice), "", "its processes differ in it");
        assert_eq!(says(&app, Column::Status), "");
        assert_eq!(says(&app, Column::Threads), "41");
        assert_eq!(super::row_text(&app, Column::Pid, 1), "2");
        Window::render(&app);
    }

    #[test]
    fn the_answer_enter_gives_is_marked_and_it_is_cancel_where_the_desktop_would_go() {
        let mut app = app();
        for (pid, focused) in [(11, 0), (2, 2)] {
            app.selected = Some(RowId::Process(pid));
            app.ask_to_end();
            let window = Window::render(&app);
            let question = app.laid_out_question().unwrap();
            for (index, button) in question.placed().unwrap().buttons.iter().enumerate() {
                assert_eq!(
                    window.count(*button, theme::field_edge_focused()) > 0,
                    index == focused,
                    "process {pid}, answer {index}"
                );
            }
        }
    }

    #[test]
    fn a_stopped_process_and_a_zombie_stand_out_in_the_status_column() {
        let mut app = app();
        let status = Column::ALL
            .iter()
            .position(|column| *column == Column::Status)
            .unwrap();
        let mut inks = Vec::new();
        for (state, ink) in [
            (State::Sleeping, theme::role_text_muted()),
            (State::Stopped, theme::heat(0.5)),
            (State::Zombie, theme::role_text_error()),
        ] {
            app.reading.processes[0].process.state = state;
            app.rebuild();
            assert_eq!(super::cell_colour(Column::Status, &app.view[0]), ink);
            let table = layout::processes(&app).table;
            let cell = table.cell(status, table.row(0));
            assert!(Window::render(&app).count(cell, ink) > 0, "{state:?}");
            inks.push(ink);
        }
        inks.dedup();
        assert_eq!(inks.len(), 3);
    }

    #[test]
    fn a_filter_that_matches_nothing_says_so_in_the_list() {
        let mut app = app();
        app.filter.insert("nothing like it");
        app.rebuild();
        let table = layout::processes(&app).table;
        let first = Rect::new(
            table.body.x,
            table.body.y,
            table.body.width,
            theme::row_height(),
        );
        let style = layout::process_style();
        let said = Window::render(&app);
        assert!(said.count(first, style.empty_ink) > 0);
        assert_eq!(
            super::nothing_matches(&app),
            Some("Nothing in the list matches that.")
        );
    }

    #[test]
    fn a_dedicated_group_says_how_many_cores_where_that_is_known() {
        let mut reading = ProcessReading::default();
        assert_eq!(super::cores_note(&reading), None);
        reading.dedicated_cores = true;
        assert_eq!(
            super::cores_note(&reading).as_deref(),
            Some("dedicated cores")
        );
        reading.dedicated_core_count = Some(4);
        assert_eq!(
            super::cores_note(&reading).as_deref(),
            Some("4 dedicated cores")
        );
        reading.dedicated_core_count = Some(1);
        assert_eq!(
            super::cores_note(&reading).as_deref(),
            Some("a dedicated core")
        );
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

    /// Processor readings one second apart, the newest taken at `end`.
    fn loads(app: &mut App, end: u64, loads: &[f64]) {
        let first = end + 1 - loads.len() as u64;
        app.recorded_history(
            (first..)
                .zip(loads)
                .map(|(taken, load)| Sample {
                    taken,
                    cpu: Some(*load),
                    ..Sample::default()
                })
                .collect(),
        );
    }

    #[test]
    fn a_history_graph_puts_its_newest_reading_at_the_right_hand_edge() {
        let mut app = app();
        loads(&mut app, 1_700_000_000, &[1.0, 0.0]);
        let mut window = Window::new(310, 70);
        let graph = Rect::new(4, 4, 302, 62);
        let chart = history_graph(&mut window.canvas(), &app, graph, ProcessMetric::Cpu);
        let plot = chart.plot;
        assert_eq!((plot.x, plot.y, plot.width), (5, 5, 300));
        assert_eq!(
            (plot.bottom(), chart.footer.bottom()),
            (chart.footer.y, graph.bottom() - 1),
            "the clock stands under the plot and inside the frame"
        );
        assert_eq!(
            window.count(
                Rect::new(plot.right() - 1, plot.y, 1, plot.height),
                theme::role_graph_line()
            ),
            0,
            "the newest reading was nothing, so its column is empty"
        );
        let full = Rect::new(plot.right() - 2, plot.y, 1, plot.height);
        assert_eq!(
            window.count(full, theme::role_graph_line()),
            usize::try_from(plot.height).unwrap_or(0),
            "and the one before it was full, so its edge falls from the top to the floor"
        );
        assert_eq!(
            window.pixel(plot.right() - 2, plot.y),
            theme::role_graph_line(),
            "which is the very top of the plot"
        );
        assert_eq!(
            window.count(
                Rect::new(plot.x, plot.y, 10, plot.height),
                theme::role_graph_fill()
            ),
            0
        );
        // This buffer was never painted by anything else, so a pixel that is
        // still nothing at all is a pixel the graph did not reach.
        assert_eq!(
            window.count(Rect::new(0, 0, 310, 4), 0),
            310 * 4,
            "the graph drew above the frame it was given"
        );
    }

    #[test]
    fn the_grid_walks_left_with_the_readings_and_its_rows_stand_still() {
        let mut app = app();
        app.time_zone = TimeZone::utc();
        let graph = Rect::new(0, 0, 302, 66);
        let mut grid = |end: u64| {
            loads(&mut app, end, &[0.0]);
            let mut window = Window::new(graph.width, graph.height);
            let chart = history_graph(&mut window.canvas(), &app, graph, ProcessMetric::Cpu);
            let plot = chart.plot;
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
            (chart, columns, rows)
        };
        // 22:13:20, a pixel for each second.
        let (chart, before, rows) = grid(1_700_000_000);
        let (_, after, rows_after) = grid(1_700_000_001);
        let plot = chart.plot;
        assert_eq!(before.len(), 10, "a line every half minute: {before:?}");
        assert!(before.windows(2).all(|pair| pair[1] - pair[0] == 30));
        assert_eq!(before.last(), Some(&(plot.right() - 20)), "at 22:13:00");
        let written: Vec<&str> = chart
            .x_ticks
            .iter()
            .map(|tick| tick.label.as_str())
            .filter(|label| !label.is_empty())
            .collect();
        assert_eq!(written.last(), Some(&"22:13"));
        assert!(written.len() >= 2, "{written:?}");
        assert_eq!(
            after,
            before.iter().map(|x| x - 1).collect::<Vec<_>>(),
            "a second on, every line stands a column further left"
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
    fn high_contrast_keeps_meters_bright_and_network_directions_apart() {
        use seeddesk_ui::appearance::{contrast_ratio, presented_argb, theme::ThemeName, Ink};
        let channels = |colour: u32| {
            let [_, red, green, blue] = colour.to_be_bytes();
            [red, green, blue]
        };
        for name in ["original", "paper"] {
            let _guard = AppearanceGuard::with(|appearance| {
                appearance.preferences.theme = ThemeName::new(name).expect("a shipped theme");
                appearance.preferences.high_contrast = true;
            });
            let area = Rect::new(0, 0, 30, 60);
            let mut window = Window::new(area.width, area.height);
            segmented_meter(&mut window.canvas(), area, 0.5);
            let lit = window.pixel(area.centre_x(), area.bottom() - 3);
            let unlit = window.pixel(area.centre_x(), area.y + 5);
            assert!(
                contrast_ratio(channels(lit), channels(unlit)) >= 3.0,
                "{name}: {lit:08x} on {unlit:08x}"
            );

            let mut app = app();
            traffic(&mut app, &[(3072, 1024); 20]);
            let mut window = Window::new(302, 62);
            let graph = Rect::new(0, 0, 302, 62);
            network_graph(&mut window.canvas(), &app, graph, 4096);
            let plot = layout::history_chart(&app, graph, 4096.0).plot;
            let rows = |colour: u32| {
                let shown = presented_argb(colour, Ink::Edge);
                window.count(Rect::new(290, plot.y, 1, plot.height), shown)
            };
            assert_eq!(rows(theme::role_network_receive()), 2, "{name}");
            assert_eq!(rows(theme::role_network_send()), 1, "{name}");
        }
    }

    #[test]
    fn a_graph_column_never_vanishes_while_the_machine_is_doing_something() {
        let mut app = app();
        loads(&mut app, 1_000, &[0.0001]);
        let mut window = Window::new(40, 60);
        let graph = Rect::new(0, 0, 40, 60);
        let plot = history_graph(&mut window.canvas(), &app, graph, ProcessMetric::Cpu).plot;
        assert_eq!(
            window.pixel(plot.right() - 1, plot.bottom() - 1),
            theme::role_graph_line(),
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
        app.selected = Some(RowId::Process(11));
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
            app.selected = Some(RowId::Process(11));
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
