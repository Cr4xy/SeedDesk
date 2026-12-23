use crate::app::App;
use crate::disks::Disk;
use crate::geom::Rect;
use crate::record::Record;
use crate::stalls;
use crate::storage::{Health, Kind, SolidStateDrive};
use crate::system::{Monitor, Process, ProcessReading, State};
use crate::text::Text;
use crate::worker::Reader;
use crate::{TaskManager, TITLE};
use seeddesk_app_window::shell::calloop::channel;
use seeddesk_app_window::shell::{test::TestWindow, Desk, Window, WindowId};
use seeddesk_ui::appearance::{self, Snapshot};

#[track_caller]
pub fn text() -> Text {
    Text::new().expect("the compiled-in font parses")
}

#[track_caller]
pub fn empty_app() -> App {
    App::empty(text())
}

#[track_caller]
pub fn unmeasured_app() -> App {
    App::new(
        text(),
        Monitor::new(),
        Record::unmeasured(),
        stalls::Record::unmeasured(),
    )
}

pub fn unmeasured_reader() -> Reader {
    Reader::with_sources(
        Monitor::new(),
        Record::unmeasured(),
        stalls::Record::unmeasured(),
    )
}

/// Default [`TaskManager`] wrapper for a [`TestWindow`] without a real worker or
/// background stall-clear thread.
pub fn task_manager(window: WindowId, app: App) -> TaskManager {
    let (stall_answers, _) = channel::channel();
    TaskManager {
        app,
        window,
        window_process_pick: None,
        stall_answers,
        clear_stalls: |_| {},
        worker: None,
        preferences: None,
        painted_clock: crate::app::VisibleClockState::default(),
        recorders_clock: false,
        next_look: None,
        titles_awaited: false,
        submitted: Vec::new(),
        changes: Vec::new(),
    }
}

#[track_caller]
pub fn open_window(width: i32, height: i32, app: App) -> TestWindow<TaskManager> {
    open_window_with(width, height, |_, id| task_manager(id, app))
}

#[track_caller]
pub fn open_window_with(
    width: i32,
    height: i32,
    build: impl FnOnce(&mut Desk<TaskManager>, WindowId) -> TaskManager,
) -> TestWindow<TaskManager> {
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        Window::new(TITLE, width, height),
        build,
    )
}

/// One synthetic sleeping process reading with deterministic start ticks and
/// launch timestamp derived from `pid`.
pub fn process(pid: i32, name: &str, load: f64, memory: u64, threads: u32) -> ProcessReading {
    ProcessReading {
        process: Process {
            pid,
            parent: 1,
            name: name.to_owned(),
            command: format!("/usr/bin/{name} --serve"),
            kernel_thread: false,
            state: State::Sleeping,
            cpu_ticks: 0,
            nice: 0,
            start_ticks: u64::try_from(pid).unwrap_or(0) * 100,
            started_at: Some(1_700_000_000 + i64::from(pid)),
            threads,
            memory,
            user: "seeddesk".to_owned(),
        },
        load: Some(load),
        ..ProcessReading::default()
    }
}

#[track_caller]
pub fn app_with_processes(processes: &[(i32, &str, f64, u64, u32)]) -> App {
    let mut app = unmeasured_app();
    app.reading.processes = processes
        .iter()
        .map(|(pid, name, load, memory, threads)| process(*pid, name, *load, *memory, *threads))
        .collect();
    app.question = None;
    app.status.clear();
    app.sort = crate::app::BUSIEST_FIRST;
    app.rebuild();
    app
}

pub fn nvme_drive(index: usize, model: impl Into<String>, size: u64) -> SolidStateDrive {
    SolidStateDrive {
        device: Some(format!("nvme{index}n1")),
        model: model.into(),
        size,
        kind: Kind::Nvme,
        lifetime_writes: None,
        endurance_used_percent: None,
        power_on_seconds: None,
        available_spare_percent: None,
        media_errors: None,
        temperature_celsius: None,
        health: Health::Unknown,
    }
}

pub fn nvme_drive_smart(
    index: usize,
    model: impl Into<String>,
    size: u64,
    lifetime_writes: u64,
    endurance_used_percent: u16,
    power_on_seconds: u64,
    available_spare_percent: u8,
) -> SolidStateDrive {
    SolidStateDrive {
        lifetime_writes: Some(lifetime_writes),
        endurance_used_percent: Some(endurance_used_percent),
        power_on_seconds: Some(power_on_seconds),
        available_spare_percent: Some(available_spare_percent),
        media_errors: Some(0),
        temperature_celsius: Some(42),
        health: Health::NoWarning,
        ..nvme_drive(index, model, size)
    }
}

pub fn disk(
    name: &str,
    model: impl Into<String>,
    size: u64,
    rotational: bool,
    busy: f64,
    rates: Option<(u64, u64)>,
) -> Disk {
    Disk {
        name: name.to_owned(),
        model: Some(model.into()),
        size,
        rotational: Some(rotational),
        busy: Some(busy),
        read_per_second: rates.map(|(read, _)| read),
        written_per_second: rates.map(|(_, written)| written),
    }
}

pub fn centre(area: Rect) -> (f64, f64) {
    (f64::from(area.centre_x()), f64::from(area.centre_y()))
}

pub fn click(app: &mut App, x: f64, y: f64) {
    app.pointer_moved(x, y);
    app.press();
    app.release();
}

pub fn click_rect(app: &mut App, area: Rect) {
    let (x, y) = centre(area);
    click(app, x, y);
}

pub fn right_click(app: &mut App, x: f64, y: f64) -> bool {
    app.pointer_moved(x, y);
    app.secondary_press()
}

#[track_caller]
pub fn assert_inside(area: Rect, bounds: Rect, context: &str) {
    assert!(
        area.x >= bounds.x
            && area.y >= bounds.y
            && area.right() <= bounds.right()
            && area.bottom() <= bounds.bottom(),
        "{context}: {area:?} left {bounds:?}"
    );
}

/// Temporarily overrides the thread-local appearance [`Snapshot`] and restores
/// the previous one on drop.
pub struct AppearanceGuard(Snapshot);

impl AppearanceGuard {
    pub fn with(edit: impl FnOnce(&mut Snapshot)) -> Self {
        let old = appearance::current();
        let mut next = old.clone();
        edit(&mut next);
        appearance::adopt(next);
        Self(old)
    }
}

impl Drop for AppearanceGuard {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}
