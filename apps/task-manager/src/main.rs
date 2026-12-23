//! Task Manager: what this machine is running, and how to stop one of them.
//!
//! Everything the window knows and does lives in modules that need no
//! compositor: [`system`] reads `/proc`, [`app`] holds the state and the
//! behaviour, [`layout`] decides where things are, [`paint`] draws them,
//! [`inspect`] describes them for **Point at...**, and [`ending`] is the one
//! thing here that acts on the machine rather than reading it. The window
//! itself is the shared shell's ([`seeddesk_app_window::shell`]); this file
//! says only what this app's events do, and keeps the second-by-second timer
//! and the one request this window makes of the compositor itself, **Find
//! window...**.
//!
//! This executable has one mode that is not a window. A processor load is a
//! change between two readings, so a task manager that starts measuring when
//! it opens can say nothing about the minutes before it was opened — which are
//! exactly the minutes somebody opens one to ask about. [`record`] is the
//! measurement itself: a process of its own which reads the machine once a
//! second and outlives every window. SeedDesk starts it as the session starts
//! — this app's manifest declares a background half — and a window that finds
//! none measuring starts one itself. The window is that measurement's frontend
//! and takes none of its own.

#![forbid(unsafe_code)]

mod app;
mod busctl;
mod ending;
mod footage;
mod format;
mod inspect;
mod install;
mod layout;
mod locale;
#[cfg(test)]
mod locale_tests;
mod machines;
mod paint;
#[cfg(test)]
mod performance;
mod preferences;
mod priority;
mod record;
mod remote;
mod stalls;
mod startup_state;
#[cfg(test)]
pub(crate) mod test_support;
mod theme;
mod titles;
mod udisks;
mod worker;

// What the window measures is its own crate, shared with the headless recorder.
use task_manager_metrics::{disks, files, history, storage, system};

use seeddesk_app_drawing::{canvas, geom, text};

use std::time::Duration;

use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_app_ui::widget_inspector_protocol::seeddesk_window_process_pick_v1::{
    self, SeeddeskWindowProcessPickV1 as WindowProcessPick,
};
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_app_window::shell::calloop::channel;
use seeddesk_app_window::shell::calloop::timer::{TimeoutAction, Timer};
use seeddesk_app_window::shell::{
    self, Application, CursorShape, Desk, Frame, FrameTrigger, Key, PointerEvent, PointerEventKind,
    Shell, Unoffered, WindowId, BTN_LEFT, BTN_RIGHT,
};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};

use crate::app::App;

/// The window label, which matches the catalog title.
const TITLE: &str = "Task Manager";
/// Refresh at `record::INTERVAL` (1s): polling faster only redraws the same published reading, and
/// 1s matches normal processor-load reading cadence.
const REFRESH: Duration = record::INTERVAL;

fn main() {
    // Ensure the out-of-window measurement process is running; SeedDesk normally starts it at
    // session start from the manifest, and the window starts it if missing.
    let _ = shell::Arguments::new("task-manager")
        .background(record::record)
        .start();
    shell::finish("task-manager", run());
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let window = shell::Window::new(
        crate::locale::text(TITLE),
        theme::INITIAL_WIDTH,
        theme::INITIAL_HEIGHT,
    )
    .minimum(theme::MINIMUM_WIDTH, theme::MINIMUM_HEIGHT);
    shell::run(
        seeddesk_app_ui::this_application!(),
        window,
        |desk, window| {
            let text = text::Text::new()?;
            desk.handle()
                .insert_source(
                    Timer::from_duration(REFRESH),
                    move |_, _, shell: &mut Shell<TaskManager>| {
                        // On the footage recorder's clock the window looks
                        // again from `poll` instead (`TaskManager::look`).
                        if footage::recording() {
                            return TimeoutAction::Drop;
                        }
                        shell.app.refresh_timer(&mut shell.desk);
                        TimeoutAction::ToDuration(REFRESH)
                    },
                )
                .map_err(|error| format!("cannot watch this machine: {error}"))?;

            // Clear the frame-stall record off-thread via the background half so the UI stays
            // responsive; results return over this channel into the event loop.
            let (stall_answers, stall_answered) =
                channel::channel::<Result<stalls::Clearing, String>>();
            desk.handle()
                .insert_source(
                    stall_answered,
                    move |event, (), shell: &mut Shell<TaskManager>| {
                        if let channel::Event::Msg(outcome) = event {
                            shell.app.app.stall_clear_finished(outcome);
                            shell.desk.redraw(window);
                        }
                    },
                )
                .map_err(|error| format!("cannot wait for the background measurement: {error}"))?;

            let (answers, answered) = channel::channel();
            desk.handle()
                .insert_source(
                    answered,
                    move |event, (), shell: &mut Shell<TaskManager>| {
                        shell.app.worker_event(event, &shell.desk);
                        shell.desk.redraw(window);
                    },
                )
                .map_err(|error| format!("cannot wait for Task Manager's worker: {error}"))?;
            // Each app's title, once, for the rows of the **Apps** list. The channel closes when
            // the asking is over, answered or not.
            let (titles, titles_learned) = channel::channel();
            desk.handle()
                .insert_source(
                    titles_learned,
                    move |event, (), shell: &mut Shell<TaskManager>| {
                        shell.app.titles_event(event);
                        shell.desk.redraw(window);
                    },
                )
                .map_err(|error| format!("cannot wait for the names of apps: {error}"))?;
            titles::ask_in_background(move |answer| {
                // A window closed meanwhile has nobody to tell.
                let _ = titles.send(answer);
            });
            let mut app = App::empty(text);
            app.own_pid = i32::try_from(std::process::id()).unwrap_or_default();
            let worker = attach_worker(&mut app, worker::Client::start(&answers));
            let mut manager = TaskManager {
                app,
                window,
                window_process_pick: None,
                stall_answers,
                clear_stalls: clear_stalls_in_background,
                worker,
                preferences: preferences::Keeper::of_session(),
                painted_clock: app::VisibleClockState::default(),
                recorders_clock: footage::recording(),
                next_look: None,
                titles_awaited: true,
                #[cfg(test)]
                submitted: Vec::new(),
                #[cfg(test)]
                changes: Vec::new(),
            };
            manager.dispatch_requests(desk);
            Ok(manager)
        },
    )
}

struct TaskManager {
    app: App,
    window: WindowId,
    window_process_pick: Option<WindowProcessPick>,
    stall_answers: channel::Sender<Result<stalls::Clearing, String>>,
    /// The clearing worker launcher; tests can answer on the same channel.
    clear_stalls: fn(channel::Sender<Result<stalls::Clearing, String>>),
    worker: Option<worker::Client>,
    /// Keeps how the window is left for the next one, where this session has
    /// a place for it.
    preferences: Option<preferences::Keeper>,
    painted_clock: app::VisibleClockState,
    recorders_clock: bool,
    next_look: Option<std::time::Instant>,
    titles_awaited: bool,
    #[cfg(test)]
    submitted: Vec<worker::Job>,
    /// The changes a test window has no keeper for.
    #[cfg(test)]
    changes: Vec<preferences::Change>,
}

fn clear_stalls_in_background(answers: channel::Sender<Result<stalls::Clearing, String>>) {
    std::thread::spawn(move || {
        // A window closed while the answer was on its way has nobody to tell.
        let _ = answers.send(stalls::request_clear());
    });
}

/// Tell the window about each lane that could not start; the other still runs.
fn attach_worker(app: &mut App, started: worker::Client) -> Option<worker::Client> {
    for lane in [worker::Lane::Sample, worker::Lane::Control] {
        if !started.running(lane) {
            lane_stopped(app, lane);
        }
    }
    Some(started)
}

fn lane_stopped(app: &mut App, lane: worker::Lane) {
    let message = worker::stopped_message(lane);
    match lane {
        worker::Lane::Sample => app.sampling_stopped_owned(message),
        worker::Lane::Control => app.control_stopped_owned(message),
    }
}

impl TaskManager {
    /// Handle a refresh tick: request a reading, expire timed notices, and redraw only if visible
    /// state changed (or wall-clock text changed with no sample in flight).
    fn refresh_timer(&mut self, desk: &mut Desk<Self>) -> bool {
        let sample_was_active = self.app.sample_in_flight();
        let notice_expired = self.app.refresh();
        let dispatch_visible = self.dispatch_requests(desk);
        let reading_on_the_way = !sample_was_active
            && self.app.sample_in_flight()
            && self
                .worker
                .as_ref()
                .is_some_and(|worker| worker.running(worker::Lane::Sample));
        let time_text_changed =
            !reading_on_the_way && self.app.visible_clock_state() != self.painted_clock;
        let redraw = notice_expired || dispatch_visible || time_text_changed;
        if redraw {
            desk.note(self.window, FrameTrigger::Clock);
            desk.redraw(self.window);
        }
        redraw
    }

    /// Poll once per second on the footage recorder's clock; a wall-clock timer would jitter across
    /// frame boundaries between takes.
    fn look(&mut self, desk: &mut Desk<Self>, now: std::time::Instant) {
        if !self.recorders_clock {
            return;
        }
        let due = *self.next_look.get_or_insert(now + REFRESH);
        if now < due {
            return;
        }
        let mut next = due + REFRESH;
        while next <= now {
            next += REFRESH;
        }
        self.next_look = Some(next);
        self.refresh_timer(desk);
    }

    fn titles_event(&mut self, event: channel::Event<titles::Titles>) {
        match event {
            channel::Event::Msg(titles) => self.app.titles_learned(titles),
            channel::Event::Closed => self.titles_awaited = false,
        }
    }

    /// Carry out what a key, a press or a command asked for: a copy goes to the clipboard here,
    /// while the input that asked for it is the one the compositor last saw.
    fn act(&mut self, desk: &mut Desk<Self>) -> bool {
        if let Some(text) = self.app.take_copy_request() {
            desk.clipboard().copy(text);
        }
        self.dispatch_requests(desk)
    }

    fn worker_event(&mut self, event: channel::Event<worker::Answer>, desk: &Desk<Self>) {
        match event {
            channel::Event::Msg(worker::Answer::Stopped(lane)) => {
                // A window that already gave up on the lane, or closed, has
                // nothing more to learn from its thread ending.
                if let Some(worker) = self.worker.as_mut().filter(|worker| worker.running(lane)) {
                    worker.stop(lane);
                    lane_stopped(&mut self.app, lane);
                }
            }
            channel::Event::Msg(answer) => {
                if matches!(answer, worker::Answer::Sample(_)) {
                    desk.note(self.window, FrameTrigger::Clock);
                }
                if let Some(worker) = &mut self.worker {
                    worker.finished(answer.lane());
                }
                self.apply_answer(answer);
                self.dispatch_requests(desk);
            }
            channel::Event::Closed => {
                self.worker = None;
                lane_stopped(&mut self.app, worker::Lane::Sample);
                lane_stopped(&mut self.app, worker::Lane::Control);
            }
        }
    }
    fn dispatch_requests(&mut self, desk: &Desk<Self>) -> bool {
        let mut changed = false;
        if self.app.take_window_process_pick_request() {
            changed |= self.start_window_process_pick(desk);
        }
        if self.app.take_stall_clear_request() {
            self.start_stall_clear();
            changed = true;
        }
        if let Some(change) = self.app.take_preference_change() {
            if let Some(keeper) = &self.preferences {
                keeper.keep(change);
            } else {
                #[cfg(test)]
                self.changes.push(change);
            }
        }
        changed | self.submit_work()
    }

    /// Start a compositor pick; stays usable against an un-restarted broker or non-SeedDesk desktop
    /// by reporting what is needed instead of sending an unsupported request. Returns whether the
    /// window changed.
    fn start_window_process_pick(&mut self, desk: &Desk<Self>) -> bool {
        if self.window_process_pick.is_some() {
            return false;
        }
        // A manager is only ever offered over a compositor's connection, so
        // its queue is there whenever the manager is.
        match (desk.inspector_from(FIND_WINDOW_EDITION), desk.queue()) {
            (Ok(manager), Some(queue)) => {
                self.window_process_pick = Some(manager.pick_window_process(queue, FindWindow));
            }
            (Err(unoffered), _) => {
                self.app
                    .cancel_window_process_pick_owned(crate::locale::owned_text(unavailable(
                        unoffered,
                    )))
            }
            (Ok(_), None) => self
                .app
                .cancel_window_process_pick_owned(crate::locale::owned_text(unavailable(
                    Unoffered::NotSeedDesk,
                ))),
        }
        true
    }

    fn start_stall_clear(&self) {
        (self.clear_stalls)(self.stall_answers.clone());
    }

    fn submit_work(&mut self) -> bool {
        let mut jobs = Vec::new();
        let mut visible_change = false;
        while let Some((operation, change)) = self.app.take_suspension_request() {
            jobs.push(worker::Job::Suspend { operation, change });
            visible_change = true;
        }
        if let Some((operation, change)) = self.app.take_end_request() {
            jobs.push(worker::Job::End { operation, change });
            visible_change = true;
        }
        if let Some((operation, change)) = self.app.take_branch_end_request() {
            jobs.push(worker::Job::EndBranch { operation, change });
            visible_change = true;
        }
        if let Some((menu, pid, ticks)) = self.app.take_cores_request() {
            jobs.push(worker::Job::Cores { menu, pid, ticks });
            visible_change = true;
        }
        if let Some((operation, change)) = self.app.take_scheduling_request() {
            jobs.push(worker::Job::Change { operation, change });
            visible_change = true;
        }
        if let Some(request) = self.app.take_sample() {
            jobs.push(worker::Job::Sample(request));
        }
        if let Some(worker) = &mut self.worker {
            for job in jobs {
                worker.offer(job);
            }
            for lane in worker.dispatch() {
                lane_stopped(&mut self.app, lane);
                visible_change = true;
            }
        } else {
            #[cfg(test)]
            {
                self.submitted.extend(jobs);
            }
        }
        visible_change
    }

    fn apply_answer(&mut self, answer: worker::Answer) {
        match answer {
            worker::Answer::Sample(snapshot) => self.app.sample_finished(*snapshot),
            worker::Answer::Cores {
                menu,
                pid,
                ticks,
                outcome,
            } => self.app.cores_finished(menu, pid, ticks, outcome),
            worker::Answer::Change {
                operation,
                change,
                outcome,
            } => self.app.scheduling_finished(operation, &change, outcome),
            worker::Answer::Suspend {
                operation,
                change,
                outcome,
            } => {
                self.app.suspension_finished(operation, change, outcome);
            }
            worker::Answer::End {
                operation,
                change,
                outcome,
            } => self.app.end_finished(operation, &change, outcome),
            worker::Answer::EndBranch {
                operation,
                change,
                outcome,
            } => self.app.branch_end_finished(operation, change, outcome),
            worker::Answer::Stopped(lane) => lane_stopped(&mut self.app, lane),
        }
    }
}

impl Application for TaskManager {
    fn poll(&mut self, desk: &mut Desk<Self>, now: std::time::Instant) {
        self.look(desk, now);
        if self.app.settle_cores()
            | self.dispatch_requests(desk)
            | self.app.present_suspension_result()
        {
            desk.redraw(self.window);
        }
        // A reading or a choice sent to a lane is taken in at the instant it
        // was asked for in every recording, however long the lane took, and so
        // are the names of the apps.
        seeddesk_app_window::footage::hold_while(
            self.titles_awaited || self.worker.as_ref().is_some_and(worker::Client::busy),
        );
    }

    fn wait(&self, now: std::time::Instant) -> Option<Duration> {
        self.next_look.map(|at| at.saturating_duration_since(now))
    }

    fn closing(&mut self, _: &mut Desk<Self>) {
        self.worker = None;
    }

    fn about(&self) -> Option<seeddesk_app_window::about::Info> {
        Some(seeddesk_app_window::app_about!("icon.png"))
    }

    fn keeps_startup_state(&self) -> bool {
        true
    }

    fn startup_state(&self, window: WindowId) -> Option<serde_json::Value> {
        (window == self.window)
            .then(|| startup_state::of(&self.app))
            .flatten()
    }

    fn restore_startup_state(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        state: serde_json::Value,
    ) {
        if window != self.window {
            return;
        }
        let changed = startup_state::restore(&mut self.app, &state);
        if self.dispatch_requests(desk) || changed {
            desk.redraw(window);
        }
    }

    type Fields<'a> = &'a mut App;

    fn fields(&mut self, _: WindowId) -> &mut App {
        &mut self.app
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        // Every frame is a whole one: the window is a measurement drawn again
        // once a second, and nearly all of it changes with each reading.
        paint::frame(&mut frame.canvas(), &self.app);
        self.painted_clock = self.app.visible_clock_state();
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.app.resized(width, height);
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.app.text.set_scale(scale);
    }

    /// A held arrow key acts again, which is what makes a list of four
    /// hundred processes walkable at the speed the machine says rather than
    /// one row per press.
    fn commands(&self, _: WindowId) -> seeddesk_app_widgets::commands::Table<u32> {
        self.app.command_table()
    }
    fn command(&mut self, desk: &mut Desk<Self>, _: WindowId, action: u32) -> bool {
        self.app.run_table_command(action) | self.act(desk)
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        for window in desk.windows().collect::<Vec<_>>() {
            desk.set_title(window, crate::locale::text(TITLE));
        }
        if layout_changed {
            self.app.language_changed();
        }
    }

    fn key(&mut self, desk: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        let Some((pressed, typed)) = key.pressed() else {
            return false;
        };
        // A space bar held down freezes the view once, rather than turning it
        // off and on again. A held space in the filter is the filter's.
        if key.repeat && typed.as_deref() == Some(" ") {
            return false;
        }
        self.app.key(pressed, key.modifiers, typed.as_deref()) | self.act(desk)
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        let (x, y) = event.position;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y) | self.app.press()
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y) | self.app.release() | self.act(desk)
            }
            PointerEventKind::Press { button, .. } if *button == BTN_RIGHT => {
                self.app.pointer_moved(x, y)
                    | self.app.secondary_press()
                    | self.dispatch_requests(desk)
            }
            PointerEventKind::Axis { vertical, .. } => self.app.scroll_wheel(Wheel::of(vertical)),
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        if self.app.wants_column_resize_cursor() {
            CursorShape::ColumnResize
        } else {
            CursorShape::for_button(self.app.hovered_button_state())
        }
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        inspect::payload(&self.app, x, y)
    }

    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        inspect::inventory(&self.app, max_nodes)
    }
}

/// The edition of **Point at...**'s manager that brought **Find window...**.
const FIND_WINDOW_EDITION: u32 = 3;

const fn unavailable(unoffered: Unoffered) -> &'static str {
    match unoffered {
        Unoffered::NotSeedDesk => "Find window works only on the SeedDesk desktop.",
        Unoffered::OlderSeedDesk => "Restart SeedDesk to use Find window.",
    }
}

struct FindWindow;

impl Dispatch2<WindowProcessPick, Shell<TaskManager>> for FindWindow {
    fn event(
        &self,
        shell: &mut Shell<TaskManager>,
        proxy: &WindowProcessPick,
        event: seeddesk_window_process_pick_v1::Event,
        _: &Connection,
        _: &QueueHandle<Shell<TaskManager>>,
    ) {
        let manager = &mut shell.app;
        if manager.window_process_pick.as_ref() != Some(proxy) {
            return;
        }
        proxy.destroy();
        manager.window_process_pick = None;
        match event {
            seeddesk_window_process_pick_v1::Event::Picked {
                pid,
                start_ticks_hi,
                start_ticks_lo,
            } => {
                let start_ticks = window_process_start_ticks(start_ticks_hi, start_ticks_lo);
                if manager.app.select_window_process(pid, start_ticks) {
                    eprintln!(
                        "task_manager_window_process_selected pid={pid} start_ticks={start_ticks}"
                    );
                }
            }
            seeddesk_window_process_pick_v1::Event::Cancelled { reason } => {
                manager.app.cancel_window_process_pick(&reason);
            }
            // An event of a later protocol edition than this app answers.
            _ => {}
        }
        shell.desk.redraw(manager.window);
    }
}

const fn window_process_start_ticks(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

#[cfg(test)]
mod tests {
    #[test]
    fn suspension_endpoints_dispatch_to_the_worker_and_route_the_exact_reply() {
        use super::*;
        use crate::test_support::{empty_app, open_window};
        let mut window = open_window(900, 650, empty_app());
        let target = app::SuspensionTarget {
            pid: 4242,
            start_ticks: 123,
            name: "chosen".into(),
            state: system::State::Sleeping,
        };
        assert!(window
            .app_mut()
            .app
            .request_suspension(target.clone(), ending::Suspension::Pause));
        window.advance(std::time::Duration::ZERO);
        let position = window
            .app()
            .submitted
            .iter()
            .position(|job| matches!(job, worker::Job::Suspend { .. }))
            .unwrap();
        let worker::Job::Suspend { operation, change } =
            window.app_mut().submitted.remove(position)
        else {
            unreachable!()
        };
        assert_eq!(change.target, target);
        window.app_mut().apply_answer(worker::Answer::Suspend {
            operation,
            change,
            outcome: Ok(()),
        });
        assert_eq!(
            window.app().app.resume_targets.get(&target.identity()),
            Some(&target)
        );
        assert!(!window.app().app.suspension_pending(&target));
    }

    #[test]
    fn a_failed_reader_start_or_closed_answer_channel_keeps_the_window_usable() {
        use super::*;
        use crate::test_support::{empty_app, open_window_with, task_manager};
        for failed_start in [true, false] {
            let (answers, answered) = channel::channel();
            let mut window =
                open_window_with(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, |desk, id| {
                    desk.handle()
                        .insert_source(answered, move |event, _, shell: &mut Shell<TaskManager>| {
                            shell.app.worker_event(event, &shell.desk);
                            shell.desk.redraw(id);
                        })
                        .unwrap();
                    let mut app = empty_app();
                    let worker = failed_start
                        .then(|| attach_worker(&mut app, worker::Client::stepped(None, None)))
                        .flatten();
                    TaskManager {
                        worker,
                        ..task_manager(id, app)
                    }
                });
            if !failed_start {
                drop(answers);
                window.dispatch();
            }
            assert_eq!(
                window.app().app.measurement_notice().as_deref(),
                Some(worker::STOPPED)
            );
            assert!(window.app().worker.as_ref().is_none_or(|worker| {
                !worker.running(worker::Lane::Sample) && !worker.running(worker::Lane::Control)
            }));
            assert!(window.app().app.reading.processes.is_empty());
            assert_eq!(window.app().app.reading.machine.memory.total, 0);
            let slot = crate::layout::frame(&window.app().app).pages()[1].1;
            window.click(f64::from(slot.centre_x()), f64::from(slot.centre_y()));
            assert_eq!(window.app().app.tab, crate::app::Tab::Performance);
            window
                .resize(1200, 900)
                .swipe(0.5, false)
                .key(shell::Keysym::Tab);
            assert_eq!(window.frame().width, 1200);
            assert_eq!(
                window.app().app.measurement_notice().as_deref(),
                Some(worker::STOPPED)
            );
            assert!(window.app().app.reading.processes.is_empty());
            assert_eq!(window.app().app.reading.machine.memory.total, 0);
            assert!(window.app_mut().app.take_sample().is_none());
        }
    }

    #[test]
    fn a_stalled_reader_lane_leaves_a_listed_process_changeable_and_close_waits_for_neither() {
        use super::*;
        use crate::test_support::{empty_app, open_window_with, task_manager};
        use std::sync::mpsc;
        let (sample_sender, samples) = mpsc::sync_channel(1);
        let (control_sender, controls) = mpsc::sync_channel(1);
        let mut window = open_window_with(720, 480, |_, id| TaskManager {
            worker: Some(worker::Client::stepped(
                Some(sample_sender),
                Some(control_sender),
            )),
            ..task_manager(id, empty_app())
        });
        window.with(|manager, desk| {
            manager.app.reading.processes = vec![system::ProcessReading {
                process: system::Process {
                    pid: 17,
                    start_ticks: 30,
                    name: "fixture".into(),
                    ..Default::default()
                },
                ..Default::default()
            }];
            manager.app.rebuild();
            manager.app.refresh();
            manager.dispatch_requests(desk);
            let _stalled = samples.try_recv().unwrap();
            manager.app.selected = Some(app::RowId::Process(17));
            assert!(Application::command(manager, desk, manager.window, 6));
            let Ok(worker::Control::Cores { menu, pid, ticks }) = controls.try_recv() else {
                panic!("the menu's question reaches the scheduling lane");
            };
            manager.worker_event(
                channel::Event::Msg(worker::Answer::Cores {
                    menu,
                    pid,
                    ticks,
                    outcome: Ok(priority::Cores { held: 0, most: 2 }),
                }),
                desk,
            );
            assert!(matches!(
                manager.app.menu.as_ref().unwrap().cores,
                app::CoresOffer::Offered(_)
            ));
            // The reader's stall is not a reason to refuse the choice.
            manager
                .app
                .sampling_stopped_owned(worker::stopped_message(worker::Lane::Sample));
            assert!(manager
                .app
                .enabled(app::Control::MenuItem(app::MenuItem::Priority(
                    priority::Priority::High
                ))));
            for key in [app::Key::Home, app::Key::Down, app::Key::Enter] {
                assert!(manager.app.key(key, Default::default(), None));
            }
            assert!(manager.app.menu.is_none());
            manager.dispatch_requests(desk);
            let Ok(worker::Control::Change { operation, change }) = controls.try_recv() else {
                panic!("the choice reaches the scheduling lane while the read is out");
            };
            assert_eq!(
                change.scheduling,
                app::Scheduling::Priority(priority::Priority::High)
            );
            manager.worker_event(
                channel::Event::Msg(worker::Answer::Change {
                    operation,
                    change,
                    outcome: Ok(()),
                }),
                desk,
            );
            assert_eq!(
                manager.app.reading.processes[0].process.nice,
                priority::Priority::High.nice()
            );
            assert!(samples.try_recv().is_err(), "the stalled read is still out");
            // Closing drops both lanes without waiting for either thread.
            Application::closing(manager, desk);
            assert!(manager.worker.is_none());
        });
        assert!(matches!(
            samples.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(matches!(
            controls.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn an_unanswered_core_request_leaves_the_window_usable_and_close_drops_interest() {
        use super::*;
        use crate::test_support::{empty_app, open_window};
        let mut window = open_window(720, 480, empty_app());
        window.with(|manager, desk| {
            manager.app.reading.processes = vec![system::ProcessReading {
                process: system::Process {
                    pid: 17,
                    start_ticks: 30,
                    name: "fixture".into(),
                    ..Default::default()
                },
                ..Default::default()
            }];
            manager.app.rebuild();
            manager.app.selected = Some(app::RowId::Process(17));
            assert!(Application::command(manager, desk, manager.window, 6));
            assert!(manager
                .submitted
                .iter()
                .any(|job| matches!(job, worker::Job::Cores { .. })));
            assert!(manager
                .app
                .key(crate::app::Key::Escape, Default::default(), None));
            assert!(manager.app.menu.is_none());
            manager.app.filter.insert("fixture");
            manager.app.rebuild();
            assert_eq!(manager.app.view.len(), 1);
            manager.app.refresh();
            manager.submit_work();
            assert_eq!(
                manager
                    .submitted
                    .iter()
                    .filter(|job| matches!(job, worker::Job::Sample(_)))
                    .count(),
                1
            );
            Application::closing(manager, desk);
        });
        let _ = window.frame();
    }

    #[test]
    fn ending_one_process_is_the_scheduling_lanes_work_and_its_answer_is_shown() {
        use super::*;
        use crate::test_support::{app_with_processes, open_window_with, task_manager};
        use std::sync::mpsc;
        let (control_sender, controls) = mpsc::sync_channel(1);
        let mut window = open_window_with(900, 650, |_, id| TaskManager {
            worker: Some(worker::Client::stepped(None, Some(control_sender))),
            ..task_manager(id, app_with_processes(&[(17, "fixture", 0.1, 1 << 20, 1)]))
        });
        let row = layout::processes(&window.app().app).table.row(0);
        window
            .click_in(row)
            .press_key(app::Key::Delete)
            .press_key(app::Key::Enter);
        let Ok(worker::Control::End { operation, change }) = controls.try_recv() else {
            panic!("the answer reaches the scheduling lane");
        };
        assert_eq!((change.pid, change.start_ticks), (17, 1700));
        assert_eq!(change.ending, ending::Ending::Asked);
        assert_eq!(window.app().app.status.text(), "Ending fixture…");
        window.with(|manager, desk| {
            manager.worker_event(
                channel::Event::Msg(worker::Answer::End {
                    operation,
                    change,
                    outcome: Ok(()),
                }),
                desk,
            );
        });
        assert_eq!(
            window.app().app.status.text(),
            "fixture was asked to close."
        );
    }

    #[test]
    fn ctrl_c_and_the_menu_put_a_rows_words_on_the_clipboard() {
        use super::*;
        use crate::test_support::{app_with_processes, open_window};
        for machine in [None, Some("builder".to_owned())] {
            let mut app = app_with_processes(&[(17, "fixture", 0.1, 1 << 20, 1)]);
            app.machine = machine;
            let mut window = open_window(900, 650, app);
            let row = layout::processes(&window.app().app).table.row(0);
            window.click_in(row);
            window.chord(shell::test::CTRL, shell::Keysym::c);
            assert_eq!(
                window.copied_text().as_deref(),
                Some("/usr/bin/fixture --serve")
            );
            window.press_key(app::Key::Menu);
            let (_, area) = layout::process_menu(&window.app().app)
                .expect("a menu here and on another machine")
                .items()
                .into_iter()
                .find(|(item, _)| *item == app::MenuItem::CopyPid)
                .expect("Copy PID");
            window.click_in(area);
            assert_eq!(window.copied_text().as_deref(), Some("17"));
        }
    }

    #[test]
    fn a_frame_stall_s_whole_diagnosis_is_copied_by_its_button_and_by_ctrl_c() {
        use super::*;
        use crate::test_support::{open_window, unmeasured_app};
        let mut app = unmeasured_app();
        app.tab = app::Tab::Stalls;
        app.stall_findings = vec![stalls::Finding::missed_by(41, 1_700_000_000_000).into()];
        app.time_zone = seeddesk_app_services::localtime::TimeZone::utc();
        let expected = "Component: Calculator\nLast stall: 2023-11-14 22:13\n\
            Missed / frames: 1 / 10 (10.0%)\nP99 frame: 2.6 ms\n\
            Worst / target: 40.0 ms / 16.7 ms\n\
            Worst-frame diagnosis: unattributed · CPU 90% · primary/update/first\n\
            Site / process: window · PID 41 #7";
        for button in [false, true] {
            let mut window = open_window(900, 650, crate::test_support::empty_app());
            window.with(|manager, _| {
                manager.app.tab = app::Tab::Stalls;
                manager.app.stall_findings = app.stall_findings.clone();
                manager.app.time_zone = app.time_zone.clone();
            });
            let page = layout::stalls(&window.app().app);
            window.click_in(page.table.row(0));
            if button {
                window.click_in(page.copy);
            } else {
                window.chord(shell::test::CTRL, shell::Keysym::c);
            }
            assert_eq!(window.copied_text().as_deref(), Some(expected));
        }
    }

    #[test]
    fn the_names_of_apps_are_drawn_the_moment_they_arrive() {
        use super::*;
        use crate::test_support::{app_with_processes, open_window_with, task_manager};
        let (titles, learned) = channel::channel();
        let mut window = open_window_with(900, 650, |desk, id| {
            desk.handle()
                .insert_source(learned, move |event, (), shell: &mut Shell<TaskManager>| {
                    shell.app.titles_event(event);
                    shell.desk.redraw(id);
                })
                .unwrap();
            let mut app = app_with_processes(&[(17, "app-calculator", 0.1, 1 << 20, 1)]);
            app.arrange(app::Arrangement::Apps);
            TaskManager {
                titles_awaited: true,
                ..task_manager(id, app)
            }
        });
        let painted = window.painted();
        titles
            .send(titles::titles(&[("calculator", "Calculator")]))
            .unwrap();
        window.dispatch();
        assert!(window.painted() > painted, "without waiting for any input");
        assert_eq!(window.app().app.view[0].process.name, "Calculator");
        assert!(window
            .shown_lines()
            .iter()
            .any(|(line, _)| line == "Calculator"));
        assert!(window.app().titles_awaited);
        drop(titles);
        window.dispatch();
        assert!(
            !window.app().titles_awaited,
            "a recording waits no longer once the asking is over"
        );
    }

    #[test]
    fn command_actions_dispatch_all_pending_external_requests() {
        use super::*;
        use crate::test_support::{open_window_with, task_manager, unmeasured_app};
        let (answers, answered) = channel::channel();
        let mut window = open_window_with(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, |_, id| {
            TaskManager {
                stall_answers: answers,
                clear_stalls: |answers| {
                    answers
                        .send(Err("fixture dispatched clear".to_owned()))
                        .unwrap();
                },
                ..task_manager(id, unmeasured_app())
            }
        });
        window.with(|app, desk| {
            assert!(Application::command(app, desk, app.window, 3));
            assert!(!app.app.take_window_process_pick_request());
            assert!(
                !app.app.finding_window,
                "the desk's refusal must reach the model"
            );
            assert!(app
                .app
                .status
                .text()
                .contains("only on the SeedDesk desktop"));
            app.app.stall_findings = vec![stalls::Finding::missed_once().into()];
            // The clear action changes the model; dispatch must still drain a
            // pending pick as well, without short-circuiting either request.
            assert!(app.app.run_table_command(3));
            assert!(Application::command(app, desk, app.window, 5));
            assert!(!app.app.take_window_process_pick_request());
            assert!(!app.app.take_stall_clear_request());
            assert!(!app.app.finding_window);
        });
        assert_eq!(
            answered.try_recv().unwrap(),
            Err("fixture dispatched clear".to_owned())
        );
        assert!(
            answered.try_recv().is_err(),
            "one action dispatches one clearing worker"
        );
    }

    #[test]
    fn a_machine_typed_into_add_machine_is_shown_with_its_marker() {
        use super::*;
        use crate::test_support::{open_window, unmeasured_app, unmeasured_reader};
        let mut window = open_window(
            theme::INITIAL_WIDTH,
            theme::INITIAL_HEIGHT,
            unmeasured_app(),
        );
        let chooser = window.with(|app, _| layout::frame(&app.app).machine_chooser);
        window.click_in(chooser);
        assert!(window.with(|app, _| app.app.machine_chooser.is_open()));
        let add = window.with(|app, _| {
            geom::Rect::from(
                layout::machine_list(&app.app)
                    .option(1)
                    .expect("Add machine…"),
            )
        });
        window.click_in(add);
        assert!(window.with(|app, _| app.app.adding.is_some()));
        window.with(|app, desk| {
            if let Some(adding) = &mut app.app.adding {
                adding.suggestions = vec!["gpu-box".to_owned(), "nas".to_owned()];
            }
            desk.redraw(app.window);
        });
        let asking = window.repaint();
        let panel =
            window.with(|app, _| layout::add_machine(&app.app).expect("asked").placed.panel);
        assert!(asking.colours(panel).len() > 2, "the question is drawn");

        window
            .type_text("builder")
            .press_key(app::Key::Enter)
            .turn();
        let (shown, kept, marker) = window.with(|app, _| {
            (
                app.app.remote_machine().map(str::to_owned),
                app.app.machines.clone(),
                layout::frame(&app.app).marker,
            )
        });
        assert_eq!(shown.as_deref(), Some("builder"));
        assert_eq!(kept, ["builder"]);
        let watching = window.repaint();
        assert!(!marker.is_empty());
        assert!(watching.colours(marker).len() > 1, "Live only is written");

        fn builder(alias: &str) -> remote::Feed {
            remote::Feed::measured(alias, &remote::tests::two_moments())
        }
        window.with(|app, desk| {
            app.app
                .read_with(unmeasured_reader().with_stand_ins(worker::Outside {
                    connect: builder,
                    ..worker::Outside::stand_ins()
                }));
            app.app.refresh_now();
            app.app.tab = app::Tab::Performance;
            desk.redraw(app.window);
        });
        window.repaint();
        window.with(|app, _| {
            assert_eq!(app.app.reading.machine.cpu_load, Some(0.25));
            assert_eq!(app.app.measurement_notice(), None);
            assert_eq!(app.app.remote_connecting(), None);
        });

        let marker = window.with(|app, desk| {
            if let Some(view) = &mut app.app.remote {
                view.service = Some(remote::Service {
                    installed: None,
                    running: None,
                });
            }
            desk.redraw(app.window);
            layout::frame(&app.app).marker
        });
        let offering = window.repaint();
        assert!(!marker.is_empty());
        assert!(
            offering.colours(marker).len() > 2,
            "Keep history is drawn as a button"
        );
        assert_eq!(
            window.with(|app, _| app.app.remote_marker()),
            Some(app::Marker::KeepHistory)
        );
    }

    #[test]
    fn continuous_axis_packets_move_only_the_selected_destination() {
        use super::*;
        use crate::test_support::{open_window, unmeasured_app};
        let mut window = open_window(720, 480, unmeasured_app());
        window.with(|app, desk| {
            app.app.view = (0..100)
                .map(|_| system::ProcessReading::default())
                .collect();
            app.app.tab = crate::app::Tab::Processes;
            let event = PointerEvent {
                position: (400.0, 300.0),
                kind: PointerEventKind::Axis {
                    time: 0,
                    horizontal: Default::default(),
                    vertical: smithay_client_toolkit::seat::pointer::AxisScroll {
                        absolute: 15.0,
                        ..Default::default()
                    },
                    source: None,
                },
            };
            for _ in 0..100 {
                Application::pointer(app, desk, app.window, &event);
            }
            assert_eq!(app.app.scroll.offset(), 1500 / theme::row_height() as usize);
            assert_eq!(app.app.storage_scroll.offset(), 0);
            assert_eq!(app.app.stall_scroll.offset(), 0);
        });
    }

    fn recorded(opened_at: u64, quarters: u32) -> (Vec<Vec<u8>>, u32) {
        use super::*;
        use crate::test_support::{empty_app, open_window_with, task_manager};
        let mut window = open_window_with(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, |_, id| {
            TaskManager {
                recorders_clock: true,
                ..task_manager(id, empty_app())
            }
        });
        let opened = window.now();
        let mut stage = footage::Stage::default();
        let mut frames = Vec::new();
        let mut readings = 0;
        for quarter in 0..=quarters {
            if quarter > 0 {
                window.advance(Duration::from_millis(250));
            }
            let requests: Vec<worker::SampleRequest> =
                std::mem::take(&mut window.app_mut().submitted)
                    .into_iter()
                    .filter_map(|job| match job {
                        worker::Job::Sample(request) => Some(request),
                        _ => None,
                    })
                    .collect();
            for request in requests {
                let second = opened_at + window.now().duration_since(opened).as_secs();
                let snapshot = stage.sample_at(request, second);
                window.with(|manager, desk| {
                    manager.apply_answer(worker::Answer::Sample(Box::new(snapshot)));
                    desk.redraw(manager.window);
                });
                readings += 1;
            }
            if quarter == 1 {
                window.with(|manager, desk| {
                    manager.app.arrange(app::Arrangement::Tree);
                    desk.redraw(manager.window);
                });
            }
            window.turn();
            frames.push(window.frame().pixels);
        }
        (frames, readings)
    }

    #[test]
    fn a_recording_shows_the_same_frames_in_every_take() {
        let opened_at = crate::record::now_seconds();
        let (first, readings) = recorded(opened_at, 16);
        assert_eq!(
            readings, 5,
            "one reading as the window opened, then one a second of the recorder's clock"
        );
        let (second, _) = recorded(opened_at, 16);
        assert_eq!(first.len(), second.len());
        for (quarter, (first, second)) in first.iter().zip(&second).enumerate() {
            assert!(
                first == second,
                "the takes part at quarter second {quarter}"
            );
        }
        assert!(
            first[4] != first[8],
            "the session's figures move from second to second"
        );
    }

    #[test]
    fn on_the_recorders_clock_the_window_looks_again_once_a_second() {
        use super::*;
        use crate::test_support::{empty_app, open_window_with, task_manager};
        let mut window = open_window_with(900, 650, |_, id| TaskManager {
            recorders_clock: true,
            ..task_manager(id, empty_app())
        });
        let mut stage = footage::Stage::default();
        let opened_at = crate::record::now_seconds();
        let mut answer =
            |window: &mut seeddesk_app_window::shell::test::TestWindow<TaskManager>| {
                let jobs = std::mem::take(&mut window.app_mut().submitted);
                let mut count = 0;
                for job in jobs {
                    if let worker::Job::Sample(request) = job {
                        let snapshot = stage.sample_at(request, opened_at);
                        window
                            .app_mut()
                            .apply_answer(worker::Answer::Sample(Box::new(snapshot)));
                        count += 1;
                    }
                }
                count
            };
        assert_eq!(answer(&mut window), 1, "the window reads as it opens");
        window.advance(Duration::from_millis(999));
        assert_eq!(answer(&mut window), 0, "and not before a second has passed");
        window.advance(Duration::from_millis(1));
        assert_eq!(answer(&mut window), 1, "then again");
        window.advance(Duration::from_millis(3000));
        assert_eq!(answer(&mut window), 1, "one reading at a time");
        let mut machine = open_window_with(900, 650, |_, id| task_manager(id, empty_app()));
        machine.advance(Duration::from_secs(3));
        assert!(machine.app().next_look.is_none());
    }

    use super::{unavailable, window_process_start_ticks, Unoffered};

    #[test]
    fn find_window_says_a_restart_only_where_one_would_help() {
        assert_eq!(
            unavailable(Unoffered::OlderSeedDesk),
            "Restart SeedDesk to use Find window."
        );
        let elsewhere = unavailable(Unoffered::NotSeedDesk);
        assert!(
            !elsewhere.contains("Restart"),
            "a desktop that is not SeedDesk is told to restart SeedDesk: {elsewhere}"
        );
    }

    #[test]
    fn window_process_start_time_crosses_the_protocol_without_truncation() {
        assert_eq!(
            window_process_start_ticks(0x1234_5678, 0x9abc_def0),
            0x1234_5678_9abc_def0
        );
    }

    fn sample_snapshot(
        request: super::worker::SampleRequest,
        taken: u64,
    ) -> super::worker::Snapshot {
        use super::*;
        let machine = system::Machine {
            cpu_load: Some(0.25),
            memory: system::Memory {
                total: 16 * 1024 * 1024 * 1024,
                available: 10 * 1024 * 1024 * 1024,
                ..system::Memory::default()
            },
            ..system::Machine::default()
        };
        worker::Snapshot {
            history: record::HistoryChange {
                base: request.history_base,
                revision: request.history_base,
                reset: false,
                appended: Vec::new(),
                evicted: Vec::new(),
            },
            request,
            machine: Some(machine),
            taken: Some(taken),
            table_available: true,
            busiest: None,
            table: system::ProcessTable {
                rows: vec![crate::test_support::process(
                    17,
                    "fixture",
                    0.15,
                    128 * 1024 * 1024,
                    2,
                )],
                threads: 2,
                ..system::ProcessTable::default()
            },
            stalls: None,
            fault: None,
            remote: None,
            machines: worker::MachinesAnswer::default(),
            installer: None,
            preferences: None,
        }
    }

    #[test]
    fn refresh_timer_redraws_once_per_reading_not_twice() {
        use super::*;
        use crate::test_support::{open_window_with, task_manager, unmeasured_app};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let (sample_sender, samples) = mpsc::sync_channel(1);
        let t0 = Instant::now();
        let wall0 = 1_700_000_010_u64;
        let mut window = open_window_with(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, |_, id| {
            let mut app = unmeasured_app();
            app.hold_clock(t0);
            app.hold_wall_seconds(wall0);
            app.measured();
            TaskManager {
                worker: Some(worker::Client::stepped(Some(sample_sender), None)),
                ..task_manager(id, app)
            }
        });
        window.screen_reader();
        if let Ok(initial) = samples.try_recv() {
            let answer = worker::Answer::Sample(Box::new(sample_snapshot(initial, wall0)));
            window.with(|manager, desk| {
                manager.worker_event(channel::Event::Msg(answer), desk);
                desk.redraw(manager.window);
            });
        }

        let painted_start = window.painted();
        let described_start = window.described();
        for step in 1..=3_u64 {
            window
                .app_mut()
                .app
                .hold_clock(t0 + Duration::from_secs(step));
            window.app_mut().app.hold_wall_seconds(wall0 + step);
            let painted_before = window.painted();
            let described_before = window.described();

            let timer_redrew = window.with(|manager, desk| manager.refresh_timer(desk));
            assert!(
                !timer_redrew,
                "healthy refresh tick with no visible change must not redraw before the sample arrives"
            );
            assert_eq!(window.painted(), painted_before);
            assert_eq!(window.described(), described_before);

            let request = samples
                .try_recv()
                .expect("refresh timer still dispatches a sample request");
            let answer = worker::Answer::Sample(Box::new(sample_snapshot(request, wall0 + step)));
            window.with(|manager, desk| {
                manager.worker_event(channel::Event::Msg(answer), desk);
                desk.redraw(manager.window);
            });
            assert_eq!(window.painted(), painted_before + 1);
            assert_eq!(window.described(), described_before + 1);
        }
        assert_eq!(window.painted(), painted_start + 3);
        assert_eq!(window.described(), described_start + 3);
    }

    #[test]
    fn refresh_timer_redraws_for_expired_notices_stalled_time_text_and_stopped_worker() {
        use super::*;
        use crate::test_support::{open_window_with, task_manager, unmeasured_app};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let (sample_sender, samples) = mpsc::sync_channel(1);
        let t0 = Instant::now();
        let wall0 = 1_700_000_010_u64;
        let mut window = open_window_with(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, |_, id| {
            let mut app = unmeasured_app();
            app.hold_clock(t0);
            app.hold_wall_seconds(wall0);
            app.measured();
            TaskManager {
                worker: Some(worker::Client::stepped(Some(sample_sender), None)),
                ..task_manager(id, app)
            }
        });
        window.screen_reader();
        if let Ok(initial) = samples.try_recv() {
            let answer = worker::Answer::Sample(Box::new(sample_snapshot(initial, wall0)));
            window.with(|manager, desk| {
                manager.worker_event(channel::Event::Msg(answer), desk);
                desk.redraw(manager.window);
            });
        }

        window.with(|manager, desk| {
            manager
                .app
                .cancel_window_process_pick("temporary notice for timer test");
            desk.redraw(manager.window);
        });
        assert!(!window.app().app.status.is_empty());
        window.app_mut().app.hold_clock(t0 + Duration::from_secs(7));
        let painted = window.painted();
        assert!(!window.with(|manager, desk| manager.refresh_timer(desk)));
        assert_eq!(window.painted(), painted);
        assert!(!window.app().app.status.is_empty());
        let request = samples.try_recv().unwrap();
        window.with(|manager, desk| {
            manager.worker_event(
                channel::Event::Msg(worker::Answer::Sample(Box::new(sample_snapshot(
                    request, wall0,
                )))),
                desk,
            );
            desk.redraw(manager.window);
        });

        window.app_mut().app.hold_clock(t0 + Duration::from_secs(9));
        let painted = window.painted();
        assert!(window.with(|manager, desk| manager.refresh_timer(desk)));
        assert_eq!(window.painted(), painted + 1);
        assert!(window.app().app.status.is_empty());

        // Stalled sample request: crossing >5s past measurement_taken redraws once for the
        // stale-reading notice, and further stalled ticks do not keep redrawing.
        let _stalled = samples.try_recv().unwrap();
        window.app_mut().app.hold_wall_seconds(wall0 + 4);
        let painted = window.painted();
        assert!(!window.with(|manager, desk| manager.refresh_timer(desk)));
        assert_eq!(window.painted(), painted);

        window.app_mut().app.hold_wall_seconds(wall0 + 6);
        assert!(window.with(|manager, desk| manager.refresh_timer(desk)));
        assert_eq!(window.painted(), painted + 1);
        assert!(window
            .app()
            .app
            .measurement_notice()
            .is_some_and(|text| text.contains("Waiting for a new reading")));

        window.app_mut().app.hold_wall_seconds(wall0 + 7);
        assert!(!window.with(|manager, desk| manager.refresh_timer(desk)));
        assert_eq!(window.painted(), painted + 1);

        window.with(|manager, desk| {
            manager.app.tab = app::Tab::Performance;
            manager.app.recorded_history(vec![record::Sample {
                taken: wall0,
                cpu: Some(0.4),
                memory: 0.5,
                ..record::Sample::default()
            }]);
            let plot = layout::performance(&manager.app).cpu.plot;
            manager
                .app
                .pointer_moved(f64::from(plot.right() - 1), f64::from(plot.centre_y()));
            assert!(manager.app.hovered_history_selection().is_some());
            desk.redraw(manager.window);
        });
        let painted = window.painted();
        assert!(!window.with(|manager, desk| manager.refresh_timer(desk)));
        assert_eq!(window.painted(), painted);

        window.app_mut().app.hold_wall_seconds(wall0 + 8);
        assert!(window.with(|manager, desk| manager.refresh_timer(desk)));
        assert_eq!(window.painted(), painted + 1);

        let (dead_sender, dead_receiver) = mpsc::sync_channel(1);
        drop(dead_receiver);
        let mut stopped = open_window_with(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, |_, id| {
            let mut app = unmeasured_app();
            app.hold_clock(t0);
            app.hold_wall_seconds(wall0);
            app.measured();
            TaskManager {
                worker: Some(worker::Client::stepped(Some(dead_sender), None)),
                ..task_manager(id, app)
            }
        });
        let painted = stopped.painted();
        assert!(stopped.with(|manager, desk| manager.refresh_timer(desk)));
        assert_eq!(stopped.painted(), painted + 1);
        assert_eq!(
            stopped.app().app.measurement_notice().as_deref(),
            Some(worker::STOPPED)
        );
    }
}

#[cfg(test)]
seeddesk_app_window::app_about_test!("icon.png");
