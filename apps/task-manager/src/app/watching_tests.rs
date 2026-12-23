//! Reading the machine at leisure: the time the graphs show, a breakdown that
//! stays, and a view that stands still while readings go on.

use std::sync::Arc;

use seeddesk_app_window::shell::test::{TestWindow, CTRL};
use seeddesk_app_window::shell::{Application, Key, KeyEvent, Keysym};

use super::{
    Arrangement, Column, Control, HistorySelection, ProcessMetric, RowId, Tab, TimeWindow,
};
use crate::geom::Rect;
use crate::history::ProcessHistory;
use crate::layout;
use crate::record::{HistoricalProcess, HistoryChange, Sample};
use crate::system::{Machine, Memory, ProcessReading, ProcessTable};
use crate::test_support::{
    app_with_processes, centre, click_rect, disk, open_window, process, right_click,
    unmeasured_app, AppearanceGuard,
};
use crate::theme;
use crate::worker::{MachinesAnswer, Snapshot};
use crate::{app::App, TaskManager};

const END: u64 = 1_700_000_000;

/// One second of a quiet machine, with the two processes it ran.
fn second(taken: u64) -> Sample {
    let ran = |pid: i32, name: &str, cpu: f64| HistoricalProcess {
        pid,
        name: name.into(),
        cpu: Some(cpu),
        memory: 512 << 20,
        ..HistoricalProcess::default()
    };
    Sample {
        taken,
        cpu: Some(0.1),
        memory: 0.5,
        processes: Some(ProcessHistory {
            total: 2,
            processes: vec![ran(11, "firefox", 0.06), ran(7, "bash", 0.01)],
            ..ProcessHistory::default()
        }),
        ..Sample::default()
    }
}

fn machine(load: f64) -> Machine {
    Machine {
        cpu_load: Some(load),
        memory: Memory {
            total: 32 << 30,
            available: 16 << 30,
            ..Memory::default()
        },
        ..Machine::default()
    }
}

/// A window on `tab` with the last `recorded` seconds of history behind it.
fn watching(tab: Tab, recorded: u64) -> App {
    let mut app = app_with_processes(&[
        (11, "firefox", 0.30, 900 << 20, 40),
        (2, "seeddesk-desktop", 0.10, 300 << 20, 12),
        (7, "bash", 0.00, 4 << 20, 1),
    ]);
    app.time_zone = seeddesk_app_services::localtime::TimeZone::utc();
    app.hold_wall_seconds(END);
    app.hold_clock(std::time::Instant::now());
    app.tab = tab;
    app.reading.machine = machine(0.1);
    app.measured();
    app.recorded_history((END + 1 - recorded..=END).map(second).collect());
    app
}

/// What the reader answers a second later: `rows` running, and `taken`
/// recorded.
fn arrives(app: &mut App, taken: u64, load: f64, rows: Vec<ProcessReading>) {
    app.hold_wall_seconds(taken);
    app.refresh();
    let request = app.take_sample().expect("the reader is free");
    app.sample_finished(Snapshot {
        history: HistoryChange {
            base: request.history_base,
            revision: request.history_base + 1,
            reset: false,
            appended: vec![Arc::new(Sample {
                cpu: Some(load),
                ..second(taken)
            })],
            evicted: Vec::new(),
        },
        request,
        machine: Some(machine(load)),
        taken: Some(taken),
        table_available: true,
        busiest: None,
        table: ProcessTable {
            rows,
            threads: 99,
            ..ProcessTable::default()
        },
        stalls: None,
        fault: None,
        remote: None,
        machines: MachinesAnswer::default(),
        installer: None,
        preferences: None,
    });
}

/// The same, shown by a window.
fn passes(window: &mut TestWindow<TaskManager>, taken: u64) {
    window.with(|manager, desk| {
        let rows = manager.app.reading.processes.clone();
        arrives(&mut manager.app, taken, 0.2, rows);
        desk.redraw(manager.window);
    });
}

fn pids(app: &App) -> Vec<i32> {
    app.view.iter().map(|row| row.process.pid).collect()
}

fn column(app: &App, metric: ProcessMetric, taken: u64) -> Rect {
    layout::history_column(app, HistorySelection::at(metric, taken))
}

fn legend(app: &App) -> Rect {
    let selection = app.shown_history_selection().expect("a breakdown");
    layout::process_legend(app, selection)
        .expect("its readings")
        .area
}

#[test]
fn a_spike_of_one_second_is_seen_and_explained_with_three_hours_in_sight() {
    let mut app = watching(Tab::Performance, 10_240);
    let spike = END - 4_000;
    let mut samples: Vec<Sample> = app
        .history_samples
        .iter()
        .map(|sample| Sample::clone(sample))
        .collect();
    let at = samples
        .iter()
        .position(|sample| sample.taken == spike)
        .unwrap();
    samples[at].cpu = Some(0.95);
    samples[at].processes = Some(ProcessHistory {
        total: 1,
        processes: vec![HistoricalProcess {
            pid: 4_242,
            name: "compiler".into(),
            cpu: Some(0.9),
            ..HistoricalProcess::default()
        }],
        ..ProcessHistory::default()
    });
    app.recorded_history(samples);
    app.show_time_window(TimeWindow::ThreeHours);

    let plot = layout::performance(&app).cpu.plot;
    let drawn = app.graph_points(ProcessMetric::Cpu, plot.width);
    assert_eq!(drawn.iter().filter(|(_, load)| *load == 0.95).count(), 1);

    let (x, y) = centre(column(&app, ProcessMetric::Cpu, spike));
    app.pointer_moved(x, y);
    let selection = app.hovered_history_selection().expect("the spike");
    assert_eq!(selection.taken, spike);
    let (first, last) = selection.among.expect("a column of many seconds");
    assert!(first < spike || spike < last);
    let breakdown = app.process_breakdown(selection).unwrap();
    assert_eq!(&*breakdown.rows[0].name, "compiler");
    let readout = crate::paint::process_legend_readout(&app, selection, &breakdown);
    assert_eq!(readout.lead.as_deref(), Some("Total: 95%"));
    let clock = |taken| crate::format::clock(taken, &app.time_zone);
    assert_eq!(
        readout.heading,
        Some(format!("CPU usage — 1 hour ago · {}", clock(spike)))
    );
    assert_eq!(
        readout.rows[0].name,
        format!("Highest reading from {} to {}", clock(first), clock(last))
    );

    // At five minutes each column is one reading and says nothing of others.
    app.show_time_window(TimeWindow::FiveMinutes);
    let (x, y) = centre(column(&app, ProcessMetric::Cpu, END - 10));
    app.pointer_moved(x, y);
    assert_eq!(
        app.hovered_history_selection(),
        Some(HistorySelection::at(ProcessMetric::Cpu, END - 10))
    );
}

#[test]
fn the_time_window_is_chosen_by_a_press_and_by_a_command() {
    let mut app = watching(Tab::Performance, 60);
    for (index, window) in TimeWindow::ALL.into_iter().enumerate().rev() {
        let area = layout::performance(&app).time_windows[index];
        let (x, y) = centre(area);
        assert_eq!(app.control_at(x, y), Some(Control::TimeWindow(window)));
        click_rect(&mut app, area);
        assert_eq!(app.time_window, window);
        let table = app.command_table();
        let checked: Vec<&str> = TimeWindow::ALL
            .iter()
            .map(|each| each.command())
            .filter(|name| {
                table
                    .commands
                    .iter()
                    .any(|entry| entry.name == *name && entry.checked)
            })
            .collect();
        assert_eq!(checked, [window.command()]);
    }
    let action = |app: &App, name: &str| {
        let table = app.command_table();
        let entry = table.commands.iter().find(|entry| entry.name == name);
        entry.map(|entry| (entry.action, entry.enabled)).unwrap()
    };
    let (hour, enabled) = action(&app, "Show the last hour");
    assert!(enabled && app.run_table_command(hour));
    assert_eq!(app.time_window, TimeWindow::OneHour);
    app.tab = Tab::Processes;
    assert!(!action(&app, "Show the last hour").1);
}

#[test]
fn a_pinned_breakdown_stays_put_and_its_text_is_selected_and_copied() {
    let mut window = open_window(
        theme::INITIAL_WIDTH,
        theme::INITIAL_HEIGHT,
        watching(Tab::Performance, 200),
    );
    let taken = END - 40;
    let (x, y) = centre(column(&window.app().app, ProcessMetric::Cpu, taken));
    window.click(x, y);
    let pinned = HistorySelection::at(ProcessMetric::Cpu, taken);
    assert_eq!(window.app().app.pinned_history(), Some(pinned));
    let area = legend(&window.app().app);

    let said = |window: &TestWindow<TaskManager>| {
        let app = &window.app().app;
        let breakdown = app.process_breakdown(pinned).unwrap();
        crate::paint::process_legend_readout(app, pinned, &breakdown)
    };
    let before = said(&window);
    assert_eq!(
        before.heading.as_deref(),
        Some("CPU usage — pinned at 22:12:40")
    );
    for later in 1..=5 {
        passes(&mut window, END + later);
        assert_eq!(window.app().app.pinned_history(), Some(pinned));
        assert_eq!(legend(&window.app().app), area, "the box does not move");
        assert_eq!(said(&window), before, "nor does a word of it change");
    }
    let moved = column(&window.app().app, ProcessMetric::Cpu, taken);
    assert!(moved.x < x as i32, "its column has moved on with the clock");

    // The pointer goes to the box over other columns, which ask for nothing.
    window.move_to(f64::from(area.centre_x()), f64::from(area.centre_y()));
    assert_eq!(window.app().app.shown_history_selection(), Some(pinned));
    let app = &window.app().app;
    let (row, _) = layout::process_legend(app, pinned)
        .unwrap()
        .rows()
        .next()
        .map(|(row, words)| (row, words.name.clone()))
        .unwrap();
    let y = f64::from(row.centre_y());
    assert!(window.selects_text_at(f64::from(row.x + 4), y, false));
    window.drag(
        (f64::from(row.x + 1), y),
        (f64::from(row.right() - 1), y),
        4,
    );
    assert_eq!(window.app().app.pinned_history(), Some(pinned));
    // The selection is still there after another reading.
    passes(&mut window, END + 6);
    window.chord(CTRL, Keysym::c);
    let copied = window.copied_text().expect("the selected row");
    assert!(copied.starts_with("firefox (11)"), "{copied:?}");
    assert!(copied.contains("6.0%"), "{copied:?}");

    window.key(Keysym::Escape);
    assert_eq!(window.app().app.pinned_history(), None);
}

#[test]
fn a_pin_moves_to_another_column_and_goes_with_what_it_stood_on() {
    let pin = |app: &mut App, metric, taken| {
        let area = column(app, metric, taken);
        let (x, y) = centre(area);
        app.pointer_moved(x, y);
        app.press();
        app.release();
        assert_eq!(
            app.pinned_history(),
            Some(HistorySelection::at(metric, taken))
        );
    };
    let mut app = watching(Tab::Performance, 200);
    // Where the box of the first does not cover the second.
    pin(&mut app, ProcessMetric::Cpu, END - 5);
    pin(&mut app, ProcessMetric::Cpu, END - 190);
    pin(&mut app, ProcessMetric::Memory, END - 100);

    // Nothing but the breakdown's own box keeps it.
    let heading = layout::performance(&app).figures[1].title;
    let (x, y) = centre(heading);
    app.pointer_moved(x, y);
    assert!(app.press(), "the box has to be erased");
    app.release();
    assert_eq!(app.pinned_history(), None);

    pin(&mut app, ProcessMetric::Cpu, END - 100);
    let empty = layout::performance(&app).cpu.plot;
    app.pointer_moved(f64::from(empty.x + 2), f64::from(empty.centre_y()));
    app.press();
    app.release();
    assert_eq!(
        app.pinned_history(),
        None,
        "time nobody recorded pins nothing"
    );

    pin(&mut app, ProcessMetric::Cpu, END - 100);
    app.run_table_command(10);
    assert_ne!(app.tab, Tab::Performance);
    app.run_table_command(11);
    assert_eq!(app.tab, Tab::Performance);
    assert_eq!(app.pinned_history(), None);

    pin(&mut app, ProcessMetric::Cpu, END - 100);
    app.show_machine(Some("builder".to_owned()));
    assert_eq!(app.pinned_history(), None);
}

#[test]
fn a_pin_outlives_the_time_in_sight_and_not_the_reading_itself() {
    let mut app = watching(Tab::Performance, 2_000);
    app.show_time_window(TimeWindow::ThirtyMinutes);
    let (x, y) = centre(column(&app, ProcessMetric::Cpu, END - 1_500));
    app.pointer_moved(x, y);
    app.press();
    app.release();
    let pinned = app.pinned_history().expect("a pin");
    app.show_time_window(TimeWindow::FiveMinutes);
    assert_eq!(app.pinned_history(), Some(pinned));
    let plot = layout::performance(&app).cpu.plot;
    assert!(column(&app, ProcessMetric::Cpu, pinned.taken).is_empty());
    assert!(
        legend(&app).x < plot.centre_x(),
        "it stands at the edge it went past"
    );
    app.apply_history(HistoryChange {
        base: 0,
        revision: 1,
        reset: true,
        appended: vec![Arc::new(second(END))],
        evicted: Vec::new(),
    });
    assert_eq!(app.pinned_history(), None);
}

#[test]
fn a_pinned_box_covers_the_controls_under_it() {
    let mut app = watching(Tab::Performance, 200);
    app.reading.machine.disks = vec![disk("sda", "Acme", 1 << 40, true, 0.5, None)];
    let chooser = layout::performance(&app).disk_chooser;
    let (x, y) = centre(column(&app, ProcessMetric::Memory, END - 2));
    app.pointer_moved(x, y);
    app.press();
    app.release();
    let area = legend(&app);
    let controls: Vec<(f64, f64)> = (chooser.y..chooser.bottom())
        .flat_map(|y| (chooser.x..chooser.right()).map(move |x| (f64::from(x), f64::from(y))))
        .collect();
    for (x, y) in controls {
        let covered = area.holds(x, y);
        assert_eq!(app.control_at(x, y).is_none(), covered, "{x},{y}");
    }
    app.pointer_moved(f64::from(area.centre_x()), f64::from(area.centre_y()));
    assert!(!app.press(), "a press on the box is left to its text");
    assert!(app.pinned_history().is_some());
}

#[test]
fn a_dialog_in_front_of_a_pinned_box_is_pressed() {
    let mut app = watching(Tab::Performance, 300);
    // A breakdown of ten programs, which is as tall as one gets.
    let long = |sample: &Arc<Sample>| Sample {
        processes: Some(ProcessHistory {
            total: 10,
            processes: (1..=10)
                .map(|pid| HistoricalProcess {
                    pid,
                    cpu: Some(0.01),
                    ..HistoricalProcess::default()
                })
                .collect(),
            ..ProcessHistory::default()
        }),
        ..Sample::clone(sample)
    };
    let samples = app.history_samples.iter().map(long).collect();
    app.recorded_history(samples);
    app.resized(560, 380);
    app.open_add_machine();
    let placed = layout::add_machine(&app).expect("the dialog").placed;
    let (x, y) = placed
        .areas()
        .map(centre)
        .find(|(x, y)| app.control_at(*x, *y) == Some(Control::Adding(super::AddPart::Cancel)))
        .expect("its Cancel button");
    app.cancel_add_machine();
    // A pin whose box stands where that button is going to be.
    let mut covering = false;
    'search: while !covering {
        for back in (0..300).step_by(10) {
            for metric in [ProcessMetric::Cpu, ProcessMetric::Memory] {
                let selection = HistorySelection::at(metric, END - back);
                let plot = layout::performance(&app).meter(metric).plot;
                let along = column(&app, metric, selection.taken).x - plot.x;
                app.pinned = Some(super::Pinned { selection, along });
                covering = legend(&app).holds(x, y);
                if covering {
                    break 'search;
                }
            }
        }
        let extent = layout::performance(&app).extent;
        if !app.performance_scroll.scroll_by(10, extent) {
            break;
        }
    }
    assert!(
        covering,
        "no breakdown stands under {x},{y}: {:?}",
        legend(&app)
    );
    app.open_add_machine();
    app.pointer_moved(x, y);
    app.press();
    app.release();
    assert!(app.adding.is_none(), "Cancel was pressed");
}

#[test]
fn a_breakdown_in_the_shortest_window_counts_what_it_cannot_name() {
    let _guard = AppearanceGuard::with(|appearance| {
        appearance.preferences.text_size = seeddesk_ui::appearance::TextSize::LARGEST;
    });
    let mut app = watching(Tab::Performance, 10);
    let processes: Vec<HistoricalProcess> = (0..30)
        .map(|pid| HistoricalProcess {
            pid,
            name: "worker".into(),
            cpu: Some(0.01),
            ..HistoricalProcess::default()
        })
        .collect();
    let busy = Sample {
        processes: Some(ProcessHistory {
            total: 30,
            processes,
            ..ProcessHistory::default()
        }),
        ..second(END)
    };
    app.recorded_history(vec![busy]);
    let selection = HistorySelection {
        among: Some((END - 5, END)),
        ..HistorySelection::at(ProcessMetric::Cpu, END)
    };
    let mut named = Vec::new();
    for (width, height) in [(560, 380), (1000, 1000)] {
        app.resized(width, height);
        let legend = layout::process_legend(&app, selection).unwrap();
        let rows: Vec<_> = legend.rows().collect();
        let (last, words) = rows.last().unwrap();
        assert!(last.bottom() <= legend.area.bottom(), "{width}x{height}");
        let listed = rows.len() - 2;
        assert_eq!(words.name, format!("And {} more", 30 - listed));
        named.push(listed);
    }
    assert!(named[0] >= 3 && named[0] < named[1], "{named:?}");
    assert_eq!(named[1], super::PROCESS_LEGEND_LIMIT);
}

#[test]
fn a_held_space_bar_freezes_the_view_once() {
    let app = watching(Tab::Processes, 10);
    let mut window = open_window(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, app);
    let event = KeyEvent {
        time: 0,
        raw_code: 0,
        keysym: Keysym::space,
        utf8: Some(" ".to_owned()),
    };
    for repeat in [false, true, true] {
        window.with(|manager, desk| {
            let window = manager.window;
            let key = Key {
                event: &event,
                command: None,
                modifiers: Default::default(),
                seat: Default::default(),
                repeat,
            };
            manager.key(desk, window, &key);
        });
        assert!(window.app().app.is_frozen());
    }
}

#[test]
fn a_frozen_view_holds_still_and_catches_up_without_a_gap() {
    let mut window = open_window(
        theme::INITIAL_WIDTH,
        theme::INITIAL_HEIGHT,
        watching(Tab::Processes, 200),
    );
    window.key(Keysym::space);
    let app = &window.app().app;
    assert!(app.is_frozen());
    assert!(app.filter.is_empty(), "the space bar typed nothing");
    let rows = pids(app);
    let values = crate::paint::figure_values(app);
    let status = layout::frame(app).status;
    let line = crate::paint::status(app, status);
    let said = &line.line().panes[0];
    assert_eq!(said.text, "Frozen at 22:13:20");
    assert!(!said.is_trouble(), "standing still is not a failure");

    let born = |load: f64| vec![process(900, "newcomer", load, 1 << 20, 1)];
    for later in 1..=90 {
        arrives(&mut window.app_mut().app, END + later, 0.9, born(0.8));
    }
    let app = &mut window.app_mut().app;
    assert_eq!(pids(app), rows);
    assert_eq!(app.reading.machine, machine(0.1));
    assert_eq!(crate::paint::figure_values(app), values);
    assert_eq!(app.timeline().end, END);
    assert!(app.measuring());
    assert_eq!(app.measurement_notice(), None);
    assert_eq!(
        app.history_samples.len(),
        290,
        "everything is still recorded"
    );

    // What is on the screen can be worked with.
    app.sort_by(Column::Pid);
    assert_eq!(pids(app), [2, 7, 11]);
    app.arrange(Arrangement::Tree);
    app.arrange(Arrangement::List);
    app.filter.insert("fire");
    app.rebuild();
    assert_eq!(pids(app), [11]);
    app.filter.clear();
    app.rebuild();
    app.selected = Some(RowId::Process(11));
    app.copy_selected();
    assert_eq!(
        app.take_copy_request().as_deref(),
        Some("/usr/bin/firefox --serve")
    );
    let area = layout::processes(app).table.row(0);
    let (x, y) = centre(area);
    assert!(right_click(app, x, y));
    assert_eq!(app.menu.as_ref().map(|menu| menu.pid), Some(2));
    app.menu = None;
    app.selected = Some(RowId::Process(11));
    app.ask_to_end();
    app.key(super::Key::Enter, Default::default(), None);
    let (_, end) = app.take_end_request().expect("the lane is asked");
    assert_eq!(
        (end.pid, end.start_ticks),
        (11, 1_100),
        "the lane checks this against the process running now"
    );
    app.show_tab(Tab::Performance);
    app.show_time_window(TimeWindow::OneHour);
    assert_eq!(app.timeline().end, END);
    app.show_time_window(TimeWindow::FiveMinutes);

    window.key(Keysym::space);
    let app = &window.app().app;
    assert!(!app.is_frozen());
    assert_eq!(pids(app), [900]);
    assert_eq!(app.reading.threads, 99);
    assert_eq!(app.reading.machine, machine(0.9));
    assert_eq!(app.timeline().end, END + 90);
    let drawn = app.graph_points(ProcessMetric::Cpu, 300);
    let blank = drawn.iter().filter(|(_, load)| load.is_nan()).count();
    assert_eq!(blank, 10, "290 seconds are drawn, with none missing");
    assert!(drawn[10..].iter().all(|(_, load)| load.is_finite()));
}

#[test]
fn a_frozen_graph_keeps_what_the_recorder_lets_go() {
    let mut app = watching(Tab::Performance, 300);
    app.freeze_view();
    let before = app.graph_points(ProcessMetric::Cpu, 300);
    let gone: Vec<Arc<Sample>> = app.history_samples.iter().cloned().collect();
    app.apply_history(HistoryChange {
        base: 0,
        revision: 1,
        reset: false,
        evicted: gone,
        appended: vec![Arc::new(second(END + 1))],
    });
    assert_eq!(app.history_samples.len(), 1);
    assert_eq!(app.graph_points(ProcessMetric::Cpu, 300), before);
    // A breakdown can be pinned there, and goes when its reading does.
    let (x, y) = centre(column(&app, ProcessMetric::Cpu, END - 100));
    app.pointer_moved(x, y);
    app.press();
    app.release();
    assert!(app.pinned_history().is_some());
    app.resume_updates();
    assert_eq!(app.pinned_history(), None);
    assert_eq!(app.timeline().end, END + 1);
}

#[test]
fn the_freeze_button_and_command_agree_with_the_space_bar() {
    let mut app = watching(Tab::Stalls, 10);
    let button = layout::frame(&app).freeze;
    click_rect(&mut app, button);
    assert!(app.is_frozen());
    let names = |app: &App| {
        let table = app.command_table();
        let held = table.get(18).expect("the command").clone();
        let refresh = table.get(1).expect("Refresh").enabled;
        (held.name.clone(), held.enabled, refresh)
    };
    assert_eq!(names(&app), ("Resume updates".to_owned(), true, false));
    assert!(app.run_table_command(18));
    assert!(!app.is_frozen());
    assert_eq!(names(&app), ("Freeze view".to_owned(), true, true));

    // Wherever the space bar writes or chooses, it does only that.
    app.show_tab(Tab::Processes);
    app.filter.set_focused(true);
    app.key(super::Key::Character, Default::default(), Some(" "));
    assert_eq!(app.filter.text(), " ");
    assert!(!app.is_frozen());
    app.filter.clear();
    app.filter.set_focused(false);
    app.selected = Some(RowId::Process(11));
    app.ask_to_end();
    app.key(super::Key::Character, Default::default(), Some(" "));
    assert!(!app.is_frozen());
    app.question = None;
    app.open_menu_on_selection();
    app.key(super::Key::Character, Default::default(), Some(" "));
    assert!(!app.is_frozen());
}

#[test]
fn another_machine_or_a_newer_window_ends_the_freeze() {
    let mut app = watching(Tab::Processes, 10);
    app.freeze_view();
    app.show_machine(Some("builder".to_owned()));
    assert!(!app.is_frozen());

    let mut app = watching(Tab::Processes, 10);
    app.freeze_view();
    let newcomer = process(900, "newcomer", 0.5, 1 << 20, 1);
    let start_ticks = newcomer.process.start_ticks;
    app.select_window_process(900, start_ticks);
    assert!(app.is_frozen(), "nothing has said yet whether it runs");
    arrives(&mut app, END + 1, 0.5, vec![newcomer]);
    assert!(!app.is_frozen(), "the picked process is shown");
    assert_eq!(app.selected, Some(RowId::Process(900)));

    let mut app = watching(Tab::Processes, 10);
    app.freeze_view();
    app.select_window_process(11, 1_100);
    assert!(app.is_frozen(), "one already listed needs nothing newer");
    assert_eq!(app.selected, Some(RowId::Process(11)));
}

#[test]
fn the_new_controls_are_described_to_a_screen_reader() {
    let mut app = watching(Tab::Performance, 200);
    app.show_time_window(TimeWindow::OneHour);
    let (x, y) = centre(column(&app, ProcessMetric::Cpu, END - 100));
    app.pointer_moved(x, y);
    app.press();
    app.release();
    let described = |app: &App| crate::inspect::inventory(app, 256);
    let inventory = described(&app);
    crate::inspect::within_the_text_contract(&inventory);
    let node = |inventory: &seeddesk_app_ui::inventory::Inventory, label: &str| {
        inventory
            .nodes
            .iter()
            .find(|node| node.label.starts_with(label))
            .unwrap_or_else(|| panic!("{label} is not described"))
            .clone()
    };
    for window in TimeWindow::ALL {
        let segment = node(&inventory, window.label());
        assert!(segment.interaction.interactive && segment.interaction.supports_press);
        assert_eq!(
            segment.interaction.checked,
            Some(window == TimeWindow::OneHour)
        );
    }
    let button = node(&inventory, "Freeze");
    assert!(button.role == "button" && button.interaction.supports_press);
    node(&inventory, "CPU usage — pinned at ");
    node(&inventory, "Total: 10%");
    node(&inventory, "firefox (11): ");
    app.freeze_view();
    node(&described(&app), "Resume");

    let graph = layout::performance(&app).cpu.graph;
    let clock =
        crate::inspect::payload(&app, f64::from(graph.x + 4), f64::from(graph.bottom() - 4))
            .expect("the graph's clock");
    assert_eq!(
        clock.nodes.last().map(|node| node.label.as_str()),
        Some("Time")
    );
}

/// The recorder says nothing more, and was heard last at `taken`.
fn stays_quiet(app: &mut App, taken: Option<u64>) {
    app.refresh();
    let request = app.take_sample().expect("the reader is free");
    app.sample_finished(Snapshot {
        history: HistoryChange {
            base: request.history_base,
            revision: request.history_base + 1,
            reset: false,
            appended: Vec::new(),
            evicted: Vec::new(),
        },
        request,
        machine: None,
        taken,
        table_available: true,
        busiest: None,
        table: ProcessTable::default(),
        stalls: None,
        fault: Some("cannot start the measurement".to_owned()),
        remote: None,
        machines: MachinesAnswer::default(),
        installer: None,
        preferences: None,
    });
}

#[test]
fn a_recorder_gone_quiet_leaves_its_last_figures_under_a_notice() {
    let mut app = unmeasured_app();
    arrives(&mut app, 1_000, 0.2, Vec::new());
    arrives(&mut app, 1_001, 0.4, Vec::new());
    let (machine, busiest) = (app.reading.machine.clone(), app.busiest_disk);
    let figures = crate::paint::figure_values(&app);
    // The window's clock says nothing: it is the recorder that is quiet.
    for reading in 1..=super::MISSING_READINGS + 1 {
        stays_quiet(&mut app, Some(1_001));
        assert_eq!(app.reading.machine, machine);
        assert_eq!(app.busiest_disk, busiest);
        assert!(app.measuring());
        assert_eq!(crate::paint::figure_values(&app)[1..], figures[1..]);
        assert_eq!(app.shown_samples().len(), 2);
        let notice = app.measurement_notice().expect("it says so");
        assert!(notice.starts_with("Waiting for a new reading."), "{notice}");
        assert_eq!(
            notice.contains("cannot start the measurement"),
            reading >= super::MISSING_READINGS
        );
    }
    arrives(&mut app, 1_020, 0.6, Vec::new());
    assert_eq!(app.reading.machine.cpu_load, Some(0.6));
    assert_eq!(app.measurement_notice(), None);
    assert_eq!(app.shown_samples().len(), 3);
}

#[test]
fn a_view_held_still_resumes_with_the_last_reading_of_a_quiet_recorder() {
    let mut app = unmeasured_app();
    arrives(&mut app, 1_000, 0.2, Vec::new());
    app.freeze_view();
    arrives(&mut app, 1_001, 0.4, Vec::new());
    stays_quiet(&mut app, Some(1_001));
    assert_eq!(app.reading.machine.cpu_load, Some(0.2));
    app.resume_updates();
    assert_eq!(app.reading.machine.cpu_load, Some(0.4));
}

#[test]
fn a_machine_nothing_ever_measured_has_no_figures() {
    let mut app = unmeasured_app();
    for _ in 0..super::MISSING_READINGS {
        stays_quiet(&mut app, None);
    }
    assert!(!app.measuring());
    // Nor has one whose last reading never reached this window.
    stays_quiet(&mut app, Some(1_001));
    assert!(!app.measuring());
    assert!(app
        .measurement_notice()
        .is_some_and(|notice| notice.starts_with("Nothing is measuring this machine.")));
}

#[test]
fn a_history_started_again_lets_go_of_the_old_one() {
    let mut app = unmeasured_app();
    arrives(&mut app, 1_000, 0.2, Vec::new());
    let old = Arc::downgrade(app.shown_samples().back().expect("a sample"));
    app.apply_history(HistoryChange {
        base: 0,
        revision: 1,
        reset: true,
        appended: vec![Arc::new(second(2_000))],
        evicted: Vec::new(),
    });
    assert_eq!(app.shown_samples().len(), 1);
    assert_eq!(app.shown_samples()[0].taken, 2_000);
    seeddesk_app_storage::owned_work::finish_retirements_for_test();
    assert!(old.upgrade().is_none());
}

/// How often the window, and its process list, were laid out by `work`.
fn layouts(work: impl FnOnce()) -> (u32, u32) {
    let (frames, processes) = layout::LAID.get();
    work();
    let after = layout::LAID.get();
    (after.0 - frames, after.1 - processes)
}

#[test]
fn a_frame_and_a_description_lay_the_window_out_once() {
    let rows = [(7, "busy", 0.4, 64 << 20, 3), (8, "calm", 0.1, 32 << 20, 1)];
    for tab in Tab::ALL {
        let mut app = app_with_processes(&rows);
        arrives(
            &mut app,
            1_000,
            0.3,
            rows.map(|(pid, name, load, memory, threads)| {
                process(pid, name, load, memory, threads)
            })
            .to_vec(),
        );
        app.tab = tab;
        let (x, y) = match tab {
            Tab::Processes => centre(layout::processes(&app).table.row(0)),
            Tab::Performance => centre(column(&app, ProcessMetric::Cpu, 1_000)),
            Tab::Stalls => centre(layout::stalls(&app).clear),
        };
        app.pointer_moved(x, y);
        let list = u32::from(tab == Tab::Processes);
        assert_eq!(
            layouts(|| {
                crate::inspect::inventory(&app, 1024);
            }),
            (1, list),
            "described: {tab:?}"
        );
        let (width, height) = (app.width, app.height);
        let mut window = open_window(width, height, app);
        window.with(|manager, _| manager.app.pointer_moved(x, y));
        let painted = layouts(|| {
            let mut pixels = vec![0; (width * height * 4) as usize];
            let mut canvas = crate::canvas::Canvas::new(&mut pixels, width, height, 1);
            crate::paint::frame(&mut canvas, &window.app().app);
        });
        assert_eq!(painted, (1, list), "painted: {tab:?}");
        let moved = layouts(|| {
            window.with(|manager, _| manager.app.pointer_moved(x + 1.0, y));
        });
        assert_eq!(moved.1 > 0, tab == Tab::Processes, "moved: {tab:?}");
    }
}
