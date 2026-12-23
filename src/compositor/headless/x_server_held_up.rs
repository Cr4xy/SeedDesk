//! An application's X server that holds up the desktop, on a headless
//! session: the server's real process is stopped, as a server wedged in its
//! driver or stopped from outside is, and the desktop's displays change, so
//! the broker's window manager reads the server's primary output back and
//! waits for an answer that never comes, on the thread that runs the whole
//! desktop. A server stopped while its window manager is still starting
//! holds that start up the same way.
//!
//! While that thread waits it cannot turn the session, so a thread of the
//! test's own moves the clock once the watcher is timing the wait, as real
//! time would pass. Everything else is the session's: the real X servers,
//! the broker's window manager, the display change and the retirement of the
//! server.

use super::launches::StandIn;
use super::x_probe::*;
use super::*;
use crate::compositor::application_x_server_waits::{
    XServerWait, XServerWaitsObserver, X_SERVER_ANSWER, X_SERVER_ANSWER_LIMIT, X_SERVER_PASS_LIMIT,
};

fn start() -> HeadlessSession {
    let session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .x_servers()
            .application(StandIn::seedterm())
            .capture_logs(),
    );
    session.clock().opt_in_watchdog(X_SERVER_ANSWER);
    session
}

fn watched(session: &HeadlessSession, display: u32) -> (Arc<XServerWait>, XServerWaitsObserver) {
    let instance = session
        .runtime
        .wayland
        .xwayland
        .iter()
        .find(|instance| instance.display_number == display)
        .expect("the launch's X server is running");
    let server = Arc::clone(
        instance
            .answer
            .as_ref()
            .expect("the window manager reports its waits"),
    );
    let observer = session
        .runtime
        .x_server_waits
        .as_ref()
        .expect("the first window manager started the watcher")
        .observer();
    (server, observer)
}

/// A server whose process is stopped, and killed should the test end while
/// it still holds it, so no test leaves a stopped server behind it, and a
/// test whose thread is waiting on it is let go.
struct Stopped(Option<Arc<XServerWait>>);

impl Stopped {
    fn new(server: &Arc<XServerWait>) -> Self {
        server
            .signal_process(libc::SIGSTOP)
            .expect("stop the X server");
        Self(Some(Arc::clone(server)))
    }

    /// Waits until the server's process has ended while this still holds
    /// it, so that the desktop, not this, ended it, and lets it go. A process
    /// that never ends is killed as the test fails.
    fn ended_by_the_desktop(mut self) {
        self.0
            .as_ref()
            .expect("the stopped server is held")
            .wait_for_process_end();
        self.0 = None;
    }

    fn resume(mut self) {
        if let Some(server) = self.0.take() {
            server
                .signal_process(libc::SIGCONT)
                .expect("let the X server run again");
        }
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        if let Some(server) = self.0.take() {
            let _ = server.signal_process(libc::SIGKILL);
        }
    }
}

/// Changes the desktop's displays, on the test's thread, which runs the
/// session: every X server is asked its primary output back.
fn change_displays(session: &mut HeadlessSession) {
    let _guard =
        seeddesk_test_seal::hang_guard::StallGuard::start("the display change", HANG_GUARD);
    session
        .runtime
        .rebuild_output_layout()
        .expect("change the displays");
}

/// Send waits end immediately on the socket buffer, so retry on the reply wait if a wait finishes
/// while advancing the clock.
fn hold(
    server: &XServerWait,
    observer: &XServerWaitsObserver,
    clock: &crate::clock::harness::HarnessClock,
    held: Duration,
) -> Instant {
    loop {
        observer.until(
            "the window manager waiting on the stopped server",
            |observed| server.wait_began().is_some() && observed.deadline.is_some(),
        );
        let Some(began) = server.wait_began() else {
            continue;
        };
        clock.advance((began + held).saturating_duration_since(X_SERVER_ANSWER.now()));
        assert!(still_waiting(clock), "the watcher stopped watching");
        assert!(
            !server.ended(),
            "the stopped server was ended before the window manager had waited five seconds"
        );
        if server.wait_began() == Some(began) {
            return began;
        }
    }
}

/// Moves the clock until the watcher ends the stopped server, which it does
/// once one wait of the window manager on it has lasted five seconds, not a
/// moment before.
fn hold_until_ended(
    server: &XServerWait,
    observer: &XServerWaitsObserver,
    clock: &crate::clock::harness::HarnessClock,
) {
    loop {
        let began = hold(
            server,
            observer,
            clock,
            X_SERVER_ANSWER_LIMIT - Duration::from_millis(1),
        );
        let looked = observer.until("the watcher", |_| true).reviews;
        clock.advance(Duration::from_millis(1));
        observer.until("the watcher to look at the five-second wait", |observed| {
            observed.reviews > looked || server.wait_began() != Some(began)
        });
        if server.ended() {
            return;
        }
    }
}

/// Whether the watcher looked at the moved clock, twice, and kept waiting.
fn still_waiting(clock: &crate::clock::harness::HarnessClock) -> bool {
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    clock.still_waiting(X_SERVER_ANSWER, &|| {
        seeddesk_test_seal::hang_guard::remaining(guard)
    })
}

fn has_window(session: &HeadlessSession, title: &str) -> bool {
    session
        .runtime
        .wayland
        .windows
        .iter()
        .any(|window| window.shell.title() == title)
}

fn running_server(session: &HeadlessSession, display: u32) -> bool {
    session
        .runtime
        .wayland
        .xwayland
        .iter()
        .any(|instance| instance.display_number == display)
}

/// Asserts that the person was told that windows were closed with the expected
/// notification `body`.
fn assert_told_closed(session: &mut HeadlessSession, name: &str, body: &str) {
    session.settle();
    let notices = session.generation_state()["notifications"]["items"].clone();
    assert!(
        notices.as_array().unwrap().iter().any(|record| {
            record["notification"]["summary"] == "Some windows were closed"
                && record["notification"]["body"] == body
        }),
        "the person was not told why {name}'s windows closed: {notices}"
    );
}

/// Asserts that the person was told that `name`'s windows were closed for
/// holding up the desktop.
fn assert_told_held_up(session: &mut HeadlessSession, name: &str) {
    let body = format!(
        "Windows of “{name}” stopped responding and were holding up the whole desktop, so SeedDesk closed them. Any other windows of the same program keep running."
    );
    assert_told_closed(session, name, &body);
}

/// Asserts that the person was told that `name`'s windows were closed for
/// flooding the desktop with more events than it could keep up with.
fn assert_told_flooded(session: &mut HeadlessSession, name: &str) {
    let body = format!(
        "Windows of “{name}” were sending the desktop more than it could keep up with, so SeedDesk closed them to keep the desktop running. Any other windows of the same program keep running."
    );
    assert_told_closed(session, name, &body);
}

/// The displays the broker could not tell an X server its primary output on.
fn unpublished(session: &HeadlessSession) -> Vec<u64> {
    session
        .logged("xwayland_primary_output_unpublished")
        .iter()
        .filter_map(|line| line["display_number"].as_u64())
        .collect()
}

/// Guards that killing happens strictly at 5s (not earlier) and isolates only the stalled X server
/// while Wayland windows, other X servers, and the desktop keep running.
#[test]
fn an_x_server_that_stops_answering_for_five_seconds_is_ended_and_nothing_else_is() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut stopped_terminal, stopped_display) =
        session.open_terminal_titled("Stopped terminal");
    let (_, mut other_terminal, other_display) = session.open_terminal_titled("Other terminal");
    let mut program = session.x_connect(stopped_display);
    program.create_window(
        &mut session,
        "Stopped X window",
        (480, 320),
        InputModel::Passive,
    );
    let mut other_program = session.x_connect(other_display);
    other_program.create_window(
        &mut session,
        "Other X window",
        (480, 320),
        InputModel::Passive,
    );
    session.settle();
    let (server, observer) = watched(&session, stopped_display);
    let clock = session.clock();

    let stopped = Stopped::new(&server);
    let mover = std::thread::spawn({
        let server = Arc::clone(&server);
        move || {
            // Should anything here fail, the stopped server is killed as this
            // drops, which lets the session's thread go. Otherwise it is
            // handed back still held, so the test sees the desktop end it.
            let stopped = stopped;
            hold_until_ended(&server, &observer, clock);
            stopped
        }
    });
    change_displays(&mut session);
    let stopped = mover
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    session.wait_for("the stopped X server to be retired", |session| {
        !running_server(session, stopped_display)
    });

    assert!(server.ended());
    stopped.ended_by_the_desktop();
    assert!(
        !has_window(&session, "Stopped X window"),
        "the ended server's window is still on the desktop"
    );
    assert_eq!(session.logged("x_server_held_up_desktop").len(), 1);
    assert_eq!(unpublished(&session), [u64::from(stopped_display)]);
    assert!(running_server(&session, other_display));
    other_program.create_window(
        &mut session,
        "Other X window again",
        (320, 200),
        InputModel::Passive,
    );
    assert!(has_window(&session, "Other X window"));
    session.roundtrip(&mut stopped_terminal);
    session.roundtrip(&mut other_terminal);
    assert!(has_window(&session, "Stopped terminal"));
    assert!(has_window(&session, "Other terminal"));
    assert!(session.broker_running());

    assert_told_held_up(&mut session, "Stopped X window");
}

/// Guards the startup-stall edge case after Xwayland signals ready: retires and kills the server at
/// 5s even though the WM never finished starting to report a closed connection.
#[test]
fn an_x_server_that_stops_answering_while_its_window_manager_starts_is_ended() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let clock = session.clock();
    let (starting, started) = std::sync::mpsc::channel();
    session
        .harness()
        .on_next_x_window_manager(move |server, observer| {
            let stopped = Stopped::new(server);
            let mover = std::thread::spawn({
                let server = Arc::clone(server);
                move || {
                    // As in the display change: killed should this fail,
                    // handed back still held otherwise.
                    let stopped = stopped;
                    hold_until_ended(&server, &observer, clock);
                    stopped
                }
            });
            starting
                .send((Arc::clone(server), mover))
                .expect("the test waits for the window manager to start");
        });
    let (launch, mut terminal) = session.launch_terminal_titled("Terminal");
    let display = launch.x_display.expect("the launch was given an X server");
    session.wait_for(
        "the X server's window manager to start or fail",
        |session| {
            !session.logged("xwayland_window_manager_failed").is_empty()
                || session
                    .runtime
                    .wayland
                    .xwayland
                    .iter()
                    .any(|instance| instance.display_number == display && instance.xwm.is_some())
        },
    );
    let (server, mover) = started
        .try_recv()
        .expect("the X server's window manager started");
    let stopped = mover
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));

    assert!(server.ended());
    stopped.ended_by_the_desktop();
    assert!(
        !running_server(&session, display),
        "the ended X server was not retired"
    );
    assert_eq!(session.logged("x_server_held_up_desktop").len(), 1);
    session.roundtrip(&mut terminal);
    assert!(has_window(&session, "Terminal"));
    assert!(session.broker_running());
    // It had no window under the manager to be named by.
    assert_told_held_up(&mut session, "seedterm");
}

/// A server that answers again well inside the limit is left alone: the
/// display change completes for it too, and it goes on answering after the
/// clock has passed the limit counted from the start of the wait.
#[test]
fn an_x_server_that_answers_again_in_time_is_left_alone() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, _terminal, display) = session.open_terminal_titled("Terminal");
    let mut program = session.x_connect(display);
    program.create_window(&mut session, "X window", (480, 320), InputModel::Passive);
    session.settle();
    let (server, observer) = watched(&session, display);
    let clock = session.clock();

    let stopped = Stopped::new(&server);
    let mover = std::thread::spawn({
        let server = Arc::clone(&server);
        let observer = observer.clone();
        move || {
            let began = hold(&server, &observer, clock, Duration::from_secs(4));
            stopped.resume();
            began
        }
    });
    change_displays(&mut session);
    let began = mover
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));

    // Past the limit counted from the start of that wait, and past whatever
    // the watcher was timing: it looks, and finds nothing waiting that long.
    let observed = observer.until("the watcher", |_| true);
    if let Some(deadline) = observed.deadline {
        let until = deadline.max(began + X_SERVER_ANSWER_LIMIT);
        session.advance(until.saturating_duration_since(X_SERVER_ANSWER.now()));
        observer.until("the watcher to look again", |looked| {
            looked.reviews > observed.reviews
        });
    }
    assert!(!server.ended(), "a server that answered in time was ended");
    assert!(running_server(&session, display));
    assert!(session.logged("x_server_held_up_desktop").is_empty());
    let slow = session.logged("x_server_slow_answer");
    assert!(
        slow.iter()
            .any(|line| line["display_number"] == u64::from(display)
                && line["waited_ms"].as_u64().unwrap() >= 4_000),
        "the journal does not name the wait the desktop stood still for: {slow:?}"
    );
    assert!(unpublished(&session).is_empty());
    program.create_window(
        &mut session,
        "Another X window",
        (320, 200),
        InputModel::Passive,
    );
    assert!(has_window(&session, "X window"));
}

/// Starting a program tells its own X server the primary display and waits for nobody else's: one
/// slow server of another program would otherwise stall the whole desktop at every start. The
/// other server is stopped and the clock stands still, so a launch that waited on it would never
/// finish.
#[test]
fn a_program_start_does_not_wait_for_another_programs_x_server() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, mut slow_terminal, slow_display) = session.open_terminal_titled("Slow terminal");
    session.settle();
    let (slow, _) = watched(&session, slow_display);

    let stopped = Stopped::new(&slow);
    let display = {
        let _guard =
            seeddesk_test_seal::hang_guard::StallGuard::start("the program start", HANG_GUARD);
        session.open_terminal_titled("Started terminal").2
    };
    assert!(has_window(&session, "Started terminal"));
    assert!(
        slow.wait_began().is_none(),
        "the desktop waits for the stopped server"
    );
    assert!(!slow.ended());
    stopped.resume();

    let primary = "Virtual-1".to_owned();
    let published = session
        .runtime
        .wayland
        .xwayland
        .iter()
        .find(|instance| instance.display_number == display)
        .and_then(|instance| instance.xwm.as_ref())
        .expect("the started program's X server is managed")
        .get_randr_primary_output()
        .expect("read the primary output back");
    assert_eq!(published, Some(primary));
    session.roundtrip(&mut slow_terminal);
    assert!(session.logged("x_server_held_up_desktop").is_empty());
}

/// Five stopped X servers in one display-change pass share one cumulative wait
/// budget strictly below the 15-second watchdog pulse, while a responsive X
/// server in the pass still completes promptly and stays alive.
#[test]
fn many_stopped_x_servers_share_one_pass_budget_below_the_watchdog_pulse() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_, _t0, stopped_display_0) = session.open_terminal_titled("Stopped 0");
    let (_, mut responsive_terminal, responsive_display) =
        session.open_terminal_titled("Responsive");
    let (_, _t1, stopped_display_1) = session.open_terminal_titled("Stopped 1");
    let (_, _t2, stopped_display_2) = session.open_terminal_titled("Stopped 2");
    let (_, _t3, stopped_display_3) = session.open_terminal_titled("Stopped 3");
    let (_, _t4, stopped_display_4) = session.open_terminal_titled("Stopped 4");
    let mut responsive_program = session.x_connect(responsive_display);
    responsive_program.create_window(
        &mut session,
        "Responsive X window",
        (400, 280),
        InputModel::Passive,
    );
    session.settle();

    let stopped_displays = [
        stopped_display_0,
        stopped_display_1,
        stopped_display_2,
        stopped_display_3,
        stopped_display_4,
    ];
    let (first_server, observer) = watched(&session, stopped_displays[0]);
    let mut servers = vec![first_server];
    for &display in &stopped_displays[1..] {
        servers.push(watched(&session, display).0);
    }
    let clock = session.clock();
    let stopped_guards: Vec<Stopped> = servers.iter().map(Stopped::new).collect();
    let passes_before = observer
        .until("initial pass count", |_| true)
        .passes_finished;

    let mover = std::thread::spawn({
        let observer = observer.clone();
        let watched_servers = servers.clone();
        move || {
            let stopped_guards = stopped_guards;
            let stopped_waiting = || {
                watched_servers
                    .iter()
                    .any(|s| s.wait_began().is_some() && !s.ended())
            };
            loop {
                let observed =
                    observer.until("next stopped server deadline or pass end", |observed| {
                        observed.passes_finished > passes_before
                            || (observed.deadline.is_some() && stopped_waiting())
                    });
                if observed.passes_finished > passes_before {
                    break;
                }
                let Some(deadline) = observed.deadline else {
                    continue;
                };
                if !stopped_waiting() {
                    continue;
                }
                let delta = deadline.saturating_duration_since(X_SERVER_ANSWER.now());
                if !delta.is_zero() {
                    clock.advance(delta);
                }
                observer.until("watcher review after advance", |next| {
                    next.reviews > observed.reviews
                        || next.deadline != observed.deadline
                        || next.passes_finished > passes_before
                });
            }
            stopped_guards
        }
    });
    change_displays(&mut session);
    let stopped_guards = mover
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));

    let finished = observer.until("pass summary", |observed| {
        observed.passes_finished > passes_before
    });
    assert!(
        finished.last_pass_spent <= X_SERVER_PASS_LIMIT,
        "cumulative pass wait {:?} exceeded limit {:?}",
        finished.last_pass_spent,
        X_SERVER_PASS_LIMIT
    );
    assert!(finished.last_pass_spent < Duration::from_secs(15));

    let mut ended_count = 0usize;
    let mut skipped_count = 0usize;
    for ((&display, server), guard) in stopped_displays.iter().zip(&servers).zip(stopped_guards) {
        if server.ended() {
            ended_count += 1;
            session.wait_for("ended X server retirement", |session| {
                !running_server(session, display)
            });
            guard.ended_by_the_desktop();
        } else {
            skipped_count += 1;
            guard.resume();
        }
    }
    assert!(ended_count >= 2, "expected hung servers to be ended");
    assert!(
        skipped_count >= 2,
        "expected remaining hung servers to be skipped once cumulative budget exhausted"
    );

    let missed = unpublished(&session);
    for &display in &stopped_displays {
        assert!(
            missed.contains(&u64::from(display)),
            "stopped display {display} was not recorded as unpublished: {missed:?}"
        );
    }
    assert!(
        !missed.contains(&u64::from(responsive_display)),
        "the responsive X server did not receive the display change: {missed:?}"
    );
    assert!(running_server(&session, responsive_display));
    responsive_program.create_window(
        &mut session,
        "Responsive X window again",
        (320, 200),
        InputModel::Passive,
    );
    assert!(has_window(&session, "Responsive X window"));
    session.roundtrip(&mut responsive_terminal);
    assert!(session.broker_running());
}

/// An X server that sends its window manager more non-repeating events than
/// its held-event limit while the loop is not draining them is ended with a
/// notice, while another application's X server and both terminals keep
/// running.
#[test]
fn an_x_server_that_floods_its_window_manager_is_ended_and_nothing_else_is() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session
        .harness()
        .on_next_x_window_manager(|server, _| server.limit_held_events(256));
    let (_, mut flooding_terminal, flooding_display) =
        session.open_terminal_titled("Flooding terminal");
    let (_, mut other_terminal, other_display) = session.open_terminal_titled("Other terminal");
    let mut flooding_program = session.x_connect(flooding_display);
    let flooding_window = flooding_program.create_window(
        &mut session,
        "Flooding X window",
        (480, 320),
        InputModel::Passive,
    );
    let mut other_program = session.x_connect(other_display);
    other_program.create_window(
        &mut session,
        "Other X window",
        (480, 320),
        InputModel::Passive,
    );
    let atom = flooding_program.intern_message_atom(&mut session);
    session.settle();
    let (server, observer) = watched(&session, flooding_display);

    // Without turning the session, flood 1,000 client messages past the 256 limit.
    flooding_program.flood_client_messages_without_turning(flooding_window, atom, 1_000);
    observer.until(
        "the flooding X server to exceed its held-event limit",
        |observed| observed.overflows == 1,
    );
    session.wait_for("the flooding X server to be retired", |session| {
        !running_server(session, flooding_display)
    });

    assert!(server.ended());
    server.wait_for_process_end();
    assert!(
        !has_window(&session, "Flooding X window"),
        "the flooded server's window is still on the desktop"
    );
    assert_eq!(session.logged("x_server_flooded_window_manager").len(), 1);
    assert!(session.logged("x_server_held_up_desktop").is_empty());
    assert_told_flooded(&mut session, "Flooding X window");

    assert!(running_server(&session, other_display));
    other_program.create_window(
        &mut session,
        "Other X window again",
        (320, 200),
        InputModel::Passive,
    );
    assert!(has_window(&session, "Other X window"));
    session.roundtrip(&mut flooding_terminal);
    session.roundtrip(&mut other_terminal);
    assert!(has_window(&session, "Flooding terminal"));
    assert!(has_window(&session, "Other terminal"));
    assert!(session.broker_running());
}

/// An X program rewriting its title in a tight loop never trips the held-event
/// limit because repeated trailing property notifications coalesce; the newest
/// title reaches the desktop and the server keeps running.
#[test]
fn an_x_program_rewriting_its_title_in_a_loop_is_not_ended() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session
        .harness()
        .on_next_x_window_manager(|server, _| server.limit_held_events(256));
    let (_, mut terminal, display) = session.open_terminal_titled("Title terminal");
    let mut program = session.x_connect(display);
    let window = program.create_window(
        &mut session,
        "Initial title",
        (480, 320),
        InputModel::Passive,
    );
    session.settle();
    let (server, _) = watched(&session, display);

    // Without turning the session, write 1,000 different titles to both
    // WM_NAME and _NET_WM_NAME (2,000 notifications, far above 256).
    program.flood_titles_without_turning(window, 1_000);
    session.wait_for("the final title to reach the desktop", |session| {
        has_window(session, "Flood title 999")
    });

    assert!(running_server(&session, display));
    assert!(!server.ended());
    assert!(session.logged("x_server_flooded_window_manager").is_empty());
    session.roundtrip(&mut terminal);
    assert!(session.broker_running());
}
