use std::sync::Arc;

use super::*;
use crate::app::{Arrangement, DiskChoice, TimeWindow};
use crate::paint;
use crate::preferences::{Change, Preferences};
use crate::record::{HistoricalProcess, HistoryChange, Sample};
use crate::system::{Machine, Process, ProcessTable};
use crate::test_support::{
    app_with_processes, centre, click, click_rect, empty_app, open_window, process, right_click,
};
use seeddesk_app_window::shell::{Keysym, BTN_LEFT, BTN_RIGHT};

const NOW: u64 = 1_700_000_000;

fn app() -> App {
    app_with_processes(&[
        (2, "systemd", 0.1, 300 << 20, 12),
        (7, "bash", 0.0, 4 << 20, 1),
        (11, "firefox", 0.3, 900 << 20, 40),
    ])
}

fn pids(app: &App) -> Vec<i32> {
    app.view.iter().map(|row| row.process.pid).collect()
}

fn heading(app: &App, column: Column) -> Rect {
    let place = app.columns.iter().position(|each| *each == column);
    layout::processes(app).table.headings[place.expect("a column that is shown")]
}

fn open_on(app: &mut App, column: Column) {
    let (x, y) = centre(heading(app, column));
    assert!(right_click(app, x, y));
    assert!(app.column_menu.is_some());
}

/// Press one choice of the open menu where it stands.
fn choose(app: &mut App, choice: ColumnChoice) {
    let menu = layout::column_menu(app).expect("the menu is open");
    let row = menu
        .rows
        .iter()
        .position(|row| row.action() == Some(choice))
        .expect("the menu offers it");
    click_rect(app, menu.placed.rows[row]);
}

fn toggle(app: &mut App, column: Column) {
    open_on(app, Column::Name);
    choose(app, ColumnChoice::Toggle(column));
}

fn measure(reading: &mut ProcessReading, disk: (u64, u64), network: Option<(u64, u64)>) {
    reading.disk = Some(ProcessDisk {
        read_per_second: disk.0,
        written_per_second: disk.1,
        waited: None,
    });
    reading.network = network.map(|(received_per_second, sent_per_second)| ProcessNetwork {
        received_per_second,
        sent_per_second,
    });
}

#[test]
fn a_window_nobody_changed_shows_the_usual_columns_with_room_for_the_names() {
    let app = app();
    assert_eq!(app.columns, Column::DEFAULT);
    assert_eq!(app.width, 1000);
    let table = layout::processes(&app).table;
    let style = layout::process_style();
    assert!(table.spans[0].1 >= 300, "{:?}", table.spans);
    for (column, (_, width)) in app.columns.iter().zip(&table.spans) {
        let words = app.text.measure(column.title(), style.heading_size)
            + style.padding * 2
            + style.sort_mark_width;
        assert!(*width >= words, "{column:?} cuts its own heading");
    }
    for column in Column::ALL {
        assert_eq!(column.optional(), column != Column::Name);
        assert!(!column.title().is_empty());
    }
}

#[test]
fn every_live_figure_is_written_sorted_and_left_open_where_it_is_not_known() {
    let mut app = app();
    let rows = &mut app.reading.processes;
    measure(&mut rows[0], (0, 0), Some((1 << 20, 2 << 20)));
    measure(&mut rows[2], (3 << 20, 1 << 20), None);
    rows[0].gpu = Some(0.0);
    rows[2].gpu = Some(0.42);
    rows[0].vram = Some(0);
    rows[2].vram = Some(512 << 20);
    rows[0].process.cpu_ticks = 9_000;
    rows[2].process.cpu_ticks = 366_150;
    for column in [Column::Gpu, Column::Vram, Column::CpuTime] {
        app.choose_columns(ColumnChoice::Toggle(column));
    }
    let said = |app: &App, column: Column| {
        [11, 2, 7].map(|pid| {
            let row = app.view.iter().position(|row| row.process.pid == pid);
            paint::row_text(app, column, row.expect("listed"))
        })
    };
    for (column, words, order) in [
        (Column::Disk, ["4.0 MiB/s", "0 B/s", "—"], [11, 2, 7]),
        (Column::Network, ["—", "3.0 MiB/s", "—"], [2, 7, 11]),
        (Column::Gpu, ["42%", "0%", "—"], [11, 2, 7]),
        (Column::Vram, ["512 MiB", "0 B", "—"], [11, 2, 7]),
        (
            Column::CpuTime,
            ["1:01:01", "0:01:30", "0:00:00"],
            [11, 2, 7],
        ),
    ] {
        app.sort_by(column);
        assert!(!app.sort.ascending, "{column:?} shows its largest first");
        assert_eq!(pids(&app), order, "{column:?}");
        assert_eq!(said(&app, column), words.map(str::to_owned), "{column:?}");
        // The heading is pressed like any other.
        let (x, y) = centre(heading(&app, column));
        click(&mut app, x, y);
        assert!(app.sort.ascending, "{column:?}");
    }
}

#[test]
fn an_app_and_a_closed_branch_add_up_every_live_figure() {
    let mut app = app();
    for (index, row) in app.reading.processes.iter_mut().enumerate() {
        row.network_cgroup = Some(5);
        row.process.parent = if index == 0 { 0 } else { 2 };
        row.process.cpu_ticks = 100 * 60 * (index as u64 + 1);
        row.vram = Some(100 << 20);
        row.gpu = Some(0.1);
        let network = (index == 1).then_some((5 << 20, 1 << 20));
        measure(row, (1 << 20, 2 << 20), network);
    }
    for column in [Column::Gpu, Column::Vram, Column::CpuTime] {
        app.choose_columns(ColumnChoice::Toggle(column));
    }
    let totals = |app: &App| {
        [
            Column::Disk,
            Column::Network,
            Column::Gpu,
            Column::Vram,
            Column::CpuTime,
        ]
        .map(|column| paint::row_text(app, column, 0))
    };
    let whole = ["9.0 MiB/s", "6.0 MiB/s", "30%", "300 MiB", "0:06:00"].map(str::to_owned);
    app.arrange(Arrangement::Apps);
    assert_eq!(app.view.len(), 1);
    assert_eq!(totals(&app), whole);
    app.arrange(Arrangement::Tree);
    assert_eq!(app.view.len(), 1, "one branch, closed");
    assert_eq!(totals(&app), whole);
}

fn used(pid: i32, gpu: f64, vram: u64) -> HistoricalProcess {
    HistoricalProcess {
        pid,
        name: format!("p{pid}").into(),
        gpu: Some(gpu),
        vram: Some(vram),
        ..HistoricalProcess::default()
    }
}

/// One answer of the reader, whose newest recorded reading is `sample`.
fn answered(app: &mut App, sample: Sample, measured: bool) {
    app.refresh();
    let request = app.take_sample().expect("the reader is free");
    app.sample_finished(crate::worker::Snapshot {
        history: HistoryChange {
            base: request.history_base,
            revision: request.history_base + 1,
            reset: true,
            appended: vec![Arc::new(sample)],
            evicted: Vec::new(),
        },
        request,
        machine: measured.then(Machine::default),
        taken: measured.then_some(NOW),
        table_available: true,
        busiest: None,
        table: ProcessTable {
            rows: [2, 7, 11]
                .map(|pid| process(pid, "p", 0.1, 1 << 20, 1))
                .to_vec(),
            ..ProcessTable::default()
        },
        stalls: None,
        fault: None,
        remote: None,
        machines: Default::default(),
        installer: None,
        preferences: None,
    });
}

#[test]
fn graphics_use_comes_from_the_recorders_newest_reading_by_process() {
    let sample = |taken: u64, gpu_total, vram_total, processes| Sample {
        taken,
        processes: Some(crate::history::ProcessHistory {
            total: 3,
            gpu_total,
            vram_total,
            processes,
            ..Default::default()
        }),
        ..Sample::default()
    };
    let shown = |app: &App| {
        app.reading
            .processes
            .iter()
            .map(|row| (row.gpu, row.vram))
            .collect::<Vec<_>>()
    };
    let mut app = empty_app();
    let both = || vec![used(11, 0.5, 900), used(2, 0.0, 30), used(99, 0.0, 0)];
    answered(&mut app, sample(NOW, Some(2), Some(2), both()), true);
    assert_eq!(
        shown(&app),
        [
            (Some(0.0), Some(30)),
            (Some(0.0), Some(0)),
            (Some(0.5), Some(900)),
        ],
        "the reading names everyone who used the adapter, so the rest used nothing"
    );

    answered(&mut app, sample(NOW, Some(12), Some(2), both()), true);
    assert_eq!(
        shown(&app)[1],
        (None, Some(0)),
        "it counted more than it names, and this may be one of them"
    );

    let mut plain = used(11, 0.5, 900);
    plain.vram = None;
    answered(&mut app, sample(NOW, Some(1), None, vec![plain]), true);
    assert_eq!(
        shown(&app),
        [(Some(0.0), None), (Some(0.0), None), (Some(0.5), None)],
        "an adapter that tells one figure and not the other"
    );

    let unknown = [(None, None); 3];
    answered(&mut app, sample(NOW - 60, Some(2), Some(2), both()), true);
    assert_eq!(
        shown(&app),
        unknown,
        "a minute-old reading is not the present"
    );
    answered(&mut app, sample(NOW, Some(2), Some(2), both()), false);
    assert_eq!(shown(&app), unknown, "nothing is measuring");
    answered(
        &mut app,
        Sample {
            taken: NOW,
            ..Sample::default()
        },
        true,
    );
    assert_eq!(shown(&app), unknown, "a reading without its processes");
}

#[test]
fn a_right_click_on_a_heading_offers_every_column_and_ticks_those_shown() {
    let mut app = app();
    open_on(&mut app, Column::Memory);
    let menu = layout::column_menu(&app).expect("the menu");
    let offered = menu
        .rows
        .iter()
        .filter_map(Row::item)
        .map(|item| (item.label.as_str(), item.current))
        .collect::<Vec<_>>();
    assert_eq!(
        offered,
        [
            ("PID", true),
            ("User", true),
            ("Status", true),
            ("CPU", true),
            ("Memory", true),
            ("Disk", true),
            ("Network", true),
            ("GPU", false),
            ("VRAM", false),
            ("Nice", false),
            ("Threads", false),
            ("Launch time", false),
            ("CPU time", false),
            ("Reset columns", false),
        ],
        "the name is not among them: it stays"
    );
    assert!(matches!(menu.rows[menu.rows.len() - 2], Row::Separator));

    choose(&mut app, ColumnChoice::Toggle(Column::Gpu));
    assert!(app.column_menu.is_none(), "a choice puts the menu away");
    let mut with_gpu = Column::DEFAULT.to_vec();
    with_gpu.push(Column::Gpu);
    assert_eq!(app.columns, with_gpu);
    toggle(&mut app, Column::User);
    with_gpu.retain(|column| *column != Column::User);
    assert_eq!(app.columns, with_gpu);
    toggle(&mut app, Column::User);
    assert_eq!(app.columns[2], Column::User, "it comes back after the PID");

    // The painter, the divider and the heading all follow what is shown.
    let table = layout::processes(&app).table;
    assert_eq!(table.headings.len(), app.columns.len());
    assert_eq!(table.dividers.len(), app.columns.len() - 1);
    app.toggle_column(Column::Name);
    assert!(app.columns.contains(&Column::Name));
}

#[test]
fn hiding_the_sorted_column_sorts_by_the_busiest_and_then_by_name() {
    let mut app = app();
    app.sort_by(Column::Memory);
    toggle(&mut app, Column::User);
    assert_eq!(app.sort, Sort::new(Column::Memory, false), "still shown");
    toggle(&mut app, Column::Memory);
    assert_eq!(app.sort, BUSIEST_FIRST);
    assert_eq!(pids(&app), [11, 2, 7]);
    toggle(&mut app, Column::Cpu);
    assert_eq!(app.sort, Sort::new(Column::Name, true));
    assert_eq!(pids(&app), [7, 11, 2], "bash, firefox, systemd");

    for column in app.columns.clone() {
        if column.optional() {
            toggle(&mut app, column);
        }
    }
    assert_eq!(app.columns, [Column::Name]);
    let table = layout::processes(&app).table;
    assert_eq!(table.spans[0].1, table.body.width);
    open_on(&mut app, Column::Name);
    choose(&mut app, ColumnChoice::Reset);
    assert_eq!(app.columns, Column::DEFAULT);
}

#[test]
fn widths_and_order_outlast_other_columns_and_go_only_with_a_reset() {
    let mut app = app();
    let divider = layout::processes(&app).table.dividers[1];
    let (x, y) = centre(divider);
    app.pointer_moved(x, y);
    app.press();
    app.pointer_moved(x + 25.0, y);
    app.release();
    let resized = |app: &App, column: Column| {
        let shown = app.shown_columns();
        let found = shown.iter().find(|each| each.column == column);
        found.expect("shown").width
    };
    assert_eq!(resized(&app, Column::Pid), Some(91));
    assert_eq!(resized(&app, Column::User), Some(79));
    assert_eq!(resized(&app, Column::Cpu), None);

    let last = app.columns.len();
    app.reorder_columns(Move::before(1, last, last).expect("a move"));
    toggle(&mut app, Column::Threads);
    toggle(&mut app, Column::Disk);
    assert_eq!(app.columns[0..2], [Column::Name, Column::User]);
    assert_eq!(resized(&app, Column::Pid), Some(91));
    assert_eq!(resized(&app, Column::User), Some(79));

    open_on(&mut app, Column::User);
    choose(&mut app, ColumnChoice::Reset);
    assert_eq!(app.shown_columns(), default_columns());
}

#[test]
fn the_column_menu_is_walked_with_the_keys_and_put_away_by_a_press_elsewhere() {
    let mut app = app();
    open_on(&mut app, Column::Cpu);
    let press = |app: &mut App, key: Key| app.key(key, Default::default(), None);
    assert!(press(&mut app, Key::Down));
    assert!(press(&mut app, Key::Down));
    assert!(press(&mut app, Key::Enter));
    assert!(!app.columns.contains(&Column::User), "PID, then User");
    assert!(app.column_menu.is_none());
    open_on(&mut app, Column::Cpu);
    press(&mut app, Key::End);
    press(&mut app, Key::Enter);
    assert_eq!(
        app.columns,
        Column::DEFAULT,
        "the last choice puts them back"
    );

    open_on(&mut app, Column::Cpu);
    assert!(press(&mut app, Key::Escape));
    assert!(app.column_menu.is_none());

    open_on(&mut app, Column::Cpu);
    let (x, y) = centre(layout::processes(&app).table.row(0));
    click(&mut app, x, y);
    assert!(app.column_menu.is_none());
    assert_eq!(app.selected, None, "the press only put the menu away");

    // A row's menu takes the place of this one, and the other way round.
    open_on(&mut app, Column::Cpu);
    let row = layout::processes(&app).table.row(2);
    assert!(right_click(
        &mut app,
        f64::from(row.x + 4),
        f64::from(row.y + 4)
    ));
    assert!(app.column_menu.is_none() && app.menu.is_some());
    open_on(&mut app, Column::Name);
    assert!(app.menu.is_none());
}

#[test]
fn a_short_window_scrolls_the_column_menu_to_its_last_choice() {
    let mut app = app();
    app.resized(720, 300);
    open_on(&mut app, Column::Cpu);
    let menu = layout::column_menu(&app).expect("the menu");
    assert!(menu.placed.bar.is_shown());
    assert!(menu.placed.rows.last().expect("rows").is_empty());
    app.key(Key::End, Default::default(), None);
    let menu = layout::column_menu(&app).expect("the menu");
    let reset = *menu.placed.rows.last().expect("rows");
    assert!(!reset.is_empty());
    let (x, y) = centre(reset);
    assert_eq!(
        app.control_at(x, y),
        Some(Control::ColumnChoice(ColumnChoice::Reset))
    );
}

#[test]
fn every_choice_is_a_command_of_its_own_for_the_keys() {
    let mut app = app();
    let commands = app.column_commands().commands;
    assert_eq!(commands.len(), ColumnChoice::all().count());
    for (command, choice) in commands.iter().zip(ColumnChoice::all()) {
        assert!(command.enabled);
        let ColumnChoice::Toggle(column) = choice else {
            assert_eq!(command.name, "Reset columns");
            continue;
        };
        assert_eq!(command.name, format!("Column: {}", column.title()));
        assert_eq!(command.checked, app.columns.contains(&column));
        let before = app.columns.clone();
        assert!(app.run_table_command(command.action));
        assert_ne!(app.columns.contains(&column), before.contains(&column));
    }
    let reset = commands.last().expect("the last command").action;
    assert!(app.run_table_command(reset));
    assert_eq!(app.columns, Column::DEFAULT);

    app.tab = Tab::Performance;
    assert!(!app.run_table_command(reset), "the list is not in sight");
}

/// Everything the test window handed over to be kept since the last call.
fn changes(
    window: &mut seeddesk_app_window::shell::test::TestWindow<crate::TaskManager>,
) -> Vec<Change> {
    std::mem::take(&mut window.app_mut().changes)
}

#[test]
fn only_what_the_person_changes_is_handed_over_to_be_kept() {
    let mut window = open_window(1000, 660, app());
    // The second-by-second timer, the filter and the frozen view change
    // nothing that is kept.
    for _ in 0..3 {
        window.with(|manager, desk| manager.refresh_timer(desk));
    }
    window.key(Keysym::space);
    assert!(window.app().app.is_frozen());
    window.key(Keysym::space).key(Keysym::b);
    assert_eq!(window.app().app.filter.text(), "b");
    assert!(changes(&mut window).is_empty());
    window.key(Keysym::Escape);

    let cpu = heading(&window.app().app, Column::Cpu);
    window.click_in(cpu);
    let kept = changes(&mut window);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].before, Preferences::default());
    assert!(kept[0].after.sort.ascending);

    // A divider is handed over once, when it is let go.
    let divider = layout::processes(&window.app().app).table.dividers[2];
    let (x, y) = centre(divider);
    window.move_to(x, y);
    window.press(BTN_LEFT);
    window.move_to(x + 10.0, y);
    window.with(|manager, desk| manager.refresh_timer(desk));
    window.move_to(x + 20.0, y);
    assert!(changes(&mut window).is_empty());
    window.release(BTN_LEFT);
    let kept = changes(&mut window);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].after.columns[2].width, Some(124));

    let (x, y) = centre(heading(&window.app().app, Column::Pid));
    window.move_to(x, y);
    window.press(BTN_RIGHT);
    window.release(BTN_RIGHT);
    assert!(window.app().app.column_menu.is_some());
    window.key(Keysym::Down).key(Keysym::Return);
    let kept = changes(&mut window);
    assert_eq!(kept.len(), 1);
    let columns = &kept[0].after.columns;
    assert!(columns.iter().all(|shown| shown.column != Column::Pid));
}

#[test]
fn a_window_opens_the_way_the_last_one_was_left() {
    let kept = Preferences {
        arrangement: Arrangement::Apps,
        sort: Sort::new(Column::Disk, false).into(),
        columns: vec![
            Shown {
                column: Column::Disk,
                width: Some(120),
            },
            Shown {
                column: Column::Name,
                width: None,
            },
        ],
        disk: DiskChoice::Disk("sda".to_owned()),
        time_window: TimeWindow::OneHour,
    };
    let app = &mut empty_app();
    assert!(app.take_sample().expect("the first reading").preferences);
    // The person was faster than the disk in one thing.
    app.show_time_window(TimeWindow::ThreeHours);
    app.preferences_loaded(kept.clone());
    assert_eq!(app.arrangement, Arrangement::Apps);
    assert_eq!(app.sort, Sort::new(Column::Disk, false));
    assert_eq!(app.columns, [Column::Disk, Column::Name]);
    assert_eq!(app.shown_columns(), kept.columns);
    assert_eq!(app.disk_choice, kept.disk);
    assert_eq!(app.time_window, TimeWindow::ThreeHours);
    assert!(app.filter.is_empty() && !app.is_frozen());
    let change = app.take_preference_change().expect("their own choice");
    assert_eq!(change.before, kept);
    assert_eq!(change.after.time_window, TimeWindow::ThreeHours);
    assert_eq!(app.take_preference_change(), None);

    // Another machine's disks are not this computer's.
    app.show_machine(Some("builder".to_owned()));
    assert_eq!(app.disk_choice, DiskChoice::MostBusy);
    assert_eq!(app.take_preference_change(), None);
    app.show_machine(None);
    assert_eq!(app.disk_choice, kept.disk);

    app.invalidate_sample();
    app.sample_active = None;
    let next = app.take_sample().expect("a later reading");
    assert!(!next.preferences, "it is read once");
}

#[test]
fn a_kernel_thread_is_grouped_by_what_it_is_and_not_by_its_name() {
    let mut app = app();
    app.reading.processes = [
        (2, "[kthreadd]", true),
        (3, "[kworker/0:1]", true),
        (4, "cc1", false),
        (5, "[imposter]", false),
    ]
    .map(|(pid, name, kernel_thread)| ProcessReading {
        process: Process {
            pid,
            name: name.to_owned(),
            command: name.to_owned(),
            kernel_thread,
            start_ticks: 1,
            ..Process::default()
        },
        ..ProcessReading::default()
    })
    .to_vec();
    app.sort = Sort::new(Column::Pid, true);
    app.arrange(Arrangement::Apps);
    assert_eq!(pids(&app), [2, 4, 5]);
    let kernel = app.shapes[0].app.expect("the kernel's threads together");
    assert_eq!(kernel.processes, 2);
}
