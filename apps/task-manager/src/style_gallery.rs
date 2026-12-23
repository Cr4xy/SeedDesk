// The real main-window painter over fixed fixtures of every page, at every gallery profile.
#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        keep_gallery_window(&format!("main-{profile}"), &app());
    });
}

fn keep_gallery_window(label: &str, app: &App) -> Window {
    let mut window = Window::new(app.width, app.height);
    frame(&mut window.canvas(), app);
    seeddesk_app_widgets::style_gallery::keep(label, &window.bytes, window.width, window.height);
    window
}

/// The moment the gallery's pages are drawn at, so their times never change.
const GALLERY_SECONDS: u64 = 1_700_000_000;

/// A busy desktop's last six minutes, with every graph and figure measured.
fn gallery_performance() -> App {
    const READINGS: u64 = 360;
    let mut app = app();
    app.tab = Tab::Performance;
    app.time_zone = TimeZone::utc();
    app.hold_wall_seconds(GALLERY_SECONDS);
    app.reading.threads = 1_284;
    let machine = &mut app.reading.machine;
    machine.uptime = 3 * 86_400 + 5 * 3_600;
    machine.load_average = [4.2, 3.1, 2.4];
    machine.running = 3;
    machine.cpu_load = Some(0.62);
    machine.core_load = (0..16)
        .map(|core| Some(f64::from(core * 7 % 16) / 15.0))
        .collect();
    machine.memory.total = 32 << 30;
    machine.memory.available = 13 << 30;
    machine.memory.free = 4 << 30;
    machine.memory.cached = 8 << 30;
    machine.memory.swap_total = 8 << 30;
    machine.memory.swap_free = 7 << 30;
    machine.graphics.adapters = 1;
    machine.graphics.name = Some("Acme Graphics 700".to_owned());
    machine.graphics.load = Some(0.91);
    machine.graphics.memory.total = 12 << 30;
    machine.graphics.memory.used = 5 << 30;
    machine.graphics.process_load = true;
    machine.graphics.process_memory = true;
    machine.network.interfaces = 1;
    machine.network.received_per_second = Some(11 << 20);
    machine.network.sent_per_second = Some(5 << 20);
    machine.io_pressure = Some(0.12);
    machine.disks = vec![
        disk(
            "nvme0n1",
            "Acme Rapid 9000",
            2_000_398_934_016,
            false,
            0.46,
            Some((220 << 20, 64 << 20)),
        ),
        disk(
            "sda",
            "Acme Disk 4000HD",
            4_000_787_030_016,
            true,
            0.08,
            Some((3 << 20, 0)),
        ),
    ];
    // One drive well within its life, one nearly worn out.
    machine.solid_state_drives = Some(vec![
        drive(12),
        nvme_drive_smart(
            1,
            "Example Endure 500",
            500_107_862_016,
            290_000_000_000_000,
            94,
            1_400 * 86_400,
            11,
        ),
    ]);
    machine.storage_freshness = crate::storage::StorageFreshness {
        last_success: Some(GALLERY_SECONDS - 60),
        state: crate::storage::FreshnessState::Available,
        ..crate::storage::StorageFreshness::default()
    };
    let disks = machine.disks.clone();
    let wave = |at: u64, period: f64, low: f64, high: f64| {
        let turn = (at as f64 / period * std::f64::consts::TAU).sin();
        low + (high - low) * (turn + 1.0) / 2.0
    };
    let samples = (0..READINGS)
        .map(|at| {
            let cpu = wave(at, 47.0, 0.15, 0.8) * wave(at, 11.0, 0.8, 1.0);
            let received = (wave(at, 61.0, 1.0, 14.0) * f64::from(1 << 20)) as u64;
            let sent = (wave(at, 37.0, 0.5, 9.0) * f64::from(1 << 20)) as u64;
            let processes = app
                .reading
                .processes
                .iter()
                .map(|row| HistoricalProcess {
                    pid: row.process.pid,
                    name: row.process.name.as_str().into(),
                    cpu: row.load,
                    memory: row.process.memory,
                    disk_read: Some(row.process.memory / 64),
                    disk_written: Some(row.process.memory / 256),
                    ..HistoricalProcess::default()
                })
                .collect();
            Sample {
                taken: GALLERY_SECONDS - (READINGS - 1 - at),
                cpu: Some(cpu),
                memory: wave(at, 300.0, 0.45, 0.6),
                gpu: Some(wave(at, 83.0, 0.1, 0.95)),
                vram: Some(wave(at, 240.0, 0.3, 0.45)),
                received: Some(received),
                sent: Some(sent),
                pressure: Some(wave(at, 29.0, 0.0, 0.3)),
                disks: disks
                    .iter()
                    .map(|disk| crate::disks::DiskSample {
                        busy: disk.busy.map(|busy| busy * wave(at, 23.0, 0.1, 1.0)),
                        ..crate::disks::DiskSample::from(disk)
                    })
                    .collect(),
                processes: Some(ProcessHistory {
                    total: 3,
                    disk_total: Some(3),
                    processes,
                    ..ProcessHistory::default()
                }),
            }
        })
        .collect();
    app.recorded_history(samples);
    // Tall enough for the whole page, whatever the text size.
    app.resized(app.width, 1000);
    let hidden = layout::performance(&app).extent.furthest();
    let hidden = i32::try_from(hidden).expect("a short page");
    app.resized(app.width, app.height + hidden);
    app
}

#[test]
fn style_gallery_performance() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let mut app = gallery_performance();
        let page = layout::performance(&app);
        assert!(!page.extent.scrolls(), "the picture shows the whole page");
        let window = keep_gallery_window(&format!("performance-{profile}"), &app);
        assert!(window.ink(page.storage.table.row(1)) > 0);
        // Counted without naming the curves' colours: the gallery also compiles this fixture
        // against earlier revisions to compare their pictures.
        if !seeddesk_ui::appearance::high_contrast() {
            for plot in [
                page.cpu.plot,
                page.memory.plot,
                page.gpu.plot,
                page.vram.plot,
                page.disk.plot,
                page.waiting.plot,
                page.network.plot,
            ] {
                let empty = window.count(plot, theme::role_graph_background())
                    + window.count(plot, theme::role_graph_grid());
                let all = usize::try_from(plot.width * plot.height).expect("a plot");
                assert!(all - empty >= 100, "a curve is drawn in {plot:?}");
            }
        }

        app.pointer_moved(
            f64::from(page.cpu.plot.right() - 30),
            f64::from(page.cpu.plot.centre_y()),
        );
        assert!(app.hovered_history_selection().is_some());
        keep_gallery_window(&format!("performance-legend-{profile}"), &app);
    });
}

#[test]
fn style_gallery_frame_stalls() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let mut app = app();
        app.tab = Tab::Stalls;
        app.time_zone = TimeZone::utc();
        app.hold_wall_seconds(GALLERY_SECONDS);
        let now = GALLERY_SECONDS * 1_000;
        // Reported rows: a frame far past its deadline and one barely past it.
        let mut mild = StallFinding::missed_by(57, now - 900_000);
        mild.component = crate::stalls::stopwatch();
        if let Some(worst) = &mut mild.worst {
            worst.elapsed_ns = 18_000_000;
            worst.cpu_ns = Some(9_000_000);
        }
        let measured = crate::stalls::MeasuredApplication {
            last_stall_at_ms: Some(now - 30_000),
            ..crate::stalls::MeasuredApplication::late_without_reporting()
        };
        app.stall_findings = vec![
            measured.into(),
            StallFinding::missed_by(41, now - 120_000).into(),
            mild.into(),
        ];
        assert!(app.stall_findings.iter().any(super::stall_row_severe));
        assert!(!app.stall_findings.iter().all(super::stall_row_severe));
        let page = layout::stalls(&app);
        let window = keep_gallery_window(&format!("stalls-{profile}"), &app);
        assert!(window.ink(page.table.row(2)) > 0);
    });
}

/// The process list with every live figure in it, and the menu of its
/// headings open over it.
#[test]
fn style_gallery_process_columns() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let mut app = app();
        for (at, row) in (0_u64..).zip(&mut app.reading.processes) {
            row.disk = Some(crate::system::ProcessDisk {
                read_per_second: at * (3 << 20),
                written_per_second: at * (700 << 10),
                waited: None,
            });
            row.network = (at != 1).then_some(crate::system::ProcessNetwork {
                received_per_second: at * (2 << 20),
                sent_per_second: at * (40 << 10),
            });
        }
        app.rebuild();
        let window = keep_gallery_window(&format!("columns-{profile}"), &app);
        assert!(window.ink(layout::processes(&app).table.row(2)) > 0);

        let (x, y) = crate::test_support::centre(layout::processes(&app).table.headings[4]);
        crate::test_support::right_click(&mut app, x, y);
        keep_gallery_window(&format!("columns-menu-{profile}"), &app);
    });
}
