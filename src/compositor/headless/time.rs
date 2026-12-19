//! What the harness's mocked clock does to each kind of reading
//! (`crate::clock`): wall time is fixed and moves only when the test advances
//! it, a watchdog neither fires because mocked time moved nor because real
//! time passed while a real peer was slow, one opted into mocked time fires
//! exactly when the test crosses its deadline, and measurement is frozen
//! until a test asks for real time.

use super::*;

fn start() -> HeadlessSession {
    HeadlessSession::start_default()
}

fn hang_guard() -> impl seeddesk_wait::Bound {
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    move || seeddesk_test_seal::hang_guard::remaining(guard)
}

/// The wall-clock reading the generation holds for its bar clock, as the
/// broker last adopted its state: `(year, month, day, hour, minute, second)`.
fn bar_clock(session: &mut HeadlessSession) -> Option<(i64, u64, u64, u64, u64, u64)> {
    let generation = session.generation_state();
    let clock = &generation["clock"];
    if clock.is_null() {
        return None;
    }
    let field = |name: &str| {
        clock[name]
            .as_u64()
            .unwrap_or_else(|| panic!("the bar clock has no {name}: {clock}"))
    };
    Some((
        clock["year"].as_i64().expect("the bar clock names a year"),
        field("month"),
        field("day"),
        field("hour"),
        field("minute"),
        field("second"),
    ))
}

/// Wall time under the harness starts at noon UTC regardless of host clock or timezone; session
/// turns (`settle`) alone do not advance the bar clock.
#[test]
fn the_bar_clock_starts_at_the_harness_noon_and_moves_only_when_the_test_advances() {
    seeddesk_test_seal::seal_test!();
    // A zone fourteen hours from UTC: the machine's local time would put the
    // harness's noon on the next day.
    std::env::set_var("TZ", "Pacific/Kiritimati");
    let mut session = start();
    session.run_the_bar_clock();
    assert_eq!(
        bar_clock(&mut session),
        None,
        "the bar clock's first tick lands on the next wall second"
    );

    session.settle();
    assert_eq!(bar_clock(&mut session), None);

    session.advance(Duration::from_millis(999));
    assert_eq!(
        bar_clock(&mut session),
        None,
        "no wall second has begun yet"
    );
    session.advance(Duration::from_millis(1));
    assert_eq!(bar_clock(&mut session), Some((2026, 1, 1, 12, 0, 1)));

    session.settle();
    assert_eq!(
        bar_clock(&mut session),
        Some((2026, 1, 1, 12, 0, 1)),
        "the session moved the bar clock without the test advancing time"
    );

    session.advance(Duration::from_secs(59));
    assert_eq!(bar_clock(&mut session), Some((2026, 1, 1, 12, 1, 0)));
    // A day and a half later, in one step: one tick, showing the second the
    // step ended in, as a late live tick shows the second it fired in.
    session.advance(Duration::from_secs(36 * 3600));
    assert_eq!(bar_clock(&mut session), Some((2026, 1, 3, 0, 1, 0)));
    assert_eq!(
        crate::clock::wall_since_epoch(),
        crate::clock::HARNESS_WALL_START + Duration::from_secs(1 + 59 + 36 * 3600)
    );
}

/// Measurement is frozen under the harness — every span the broker records
/// is zero long, and no CPU time is read — until the test opts the session
/// into real time, and then it is the machine's again.
#[test]
fn measurement_is_frozen_until_the_test_opts_into_real_time() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let started = crate::clock::measurement();
    session.tap(keys::F1);
    session.advance(Duration::from_millis(20));
    assert_eq!(crate::clock::measured_since(started), Duration::ZERO);
    assert_eq!(
        crate::clock::measurement_cpu(crate::clock::CpuClock::Thread),
        Some(Duration::ZERO)
    );
    assert_eq!(
        crate::clock::measurement_wall(),
        std::time::UNIX_EPOCH + crate::clock::HARNESS_WALL_START
    );

    let _ = crate::performance::recorder().take();
    session.tap(keys::F1);
    session.advance(Duration::from_millis(20));
    let frozen = crate::performance::recorder().take().report();
    assert!(
        frozen.phases.contains_key("generation_transfer"),
        "the broker exchanged nothing with the generation: {:?}",
        frozen.phases.keys()
    );
    for (phase, report) in &frozen.phases {
        assert_eq!(
            (report.total_ms, report.max_ms),
            (0.0, 0.0),
            "the broker's {phase} measured real time under the harness"
        );
    }

    session.clock().measure_real_time();
    let started = crate::clock::measurement();
    session.tap(keys::F1);
    session.advance(Duration::from_millis(20));
    assert!(
        crate::clock::measured_since(started) > Duration::ZERO,
        "an exchange with another process measured no real time"
    );
    assert!(
        crate::clock::measurement_cpu(crate::clock::CpuClock::Thread)
            .is_some_and(|spent| spent > Duration::ZERO)
    );
    let real = crate::performance::recorder().take().report();
    let transfer = real
        .phases
        .get("generation_transfer")
        .expect("the broker exchanged requests with the generation");
    assert!(
        transfer.total_ms > 0.0,
        "an exchange with another process took no real time: {transfer:?}"
    );
}

fn pump_until(
    session: &mut HeadlessSession,
    probe: &mut super::probe::Probe,
    what: &str,
    done: impl Fn(&super::probe::Probe) -> bool,
) {
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    while !done(probe) {
        session.roundtrip(probe);
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the headless session hung waiting for {what}\n{}",
            crate::clock::harness::watchdog_report()
        );
    }
}

/// A program that has the keyboard and has just copied something, with its
/// answers to the desktop's request for the copy withheld: the desktop asked
/// for the bytes and is waiting for them.
fn a_copy_the_desktop_is_waiting_for(session: &mut HeadlessSession) -> super::probe::Probe {
    let mut snip = session.connect_as(super::probe::ProbeIdentity::new("screen-snip", 1));
    snip.create_window(session, "Snip", (500, 400), None);
    session.raise("Snip");
    let snip_rectangle = session.client_rectangle(session.window_id("Snip"));
    session.click(super::probe::middle(snip_rectangle));
    session.roundtrip(&mut snip);
    let press = snip.last_press().expect("the press reached the snip");
    snip.withhold_copies();
    snip.set_selection(session, press, "text/plain;charset=utf-8", b"a slow copy");
    pump_until(
        session,
        &mut snip,
        "the desktop to ask for the copy",
        |snip| snip.withheld_copies() == 1,
    );
    assert_eq!(
        clipboard_captures_in_flight(),
        1,
        "the desktop is not reading the copy"
    );
    snip
}

/// With `broker.clipboard_capture` watchdog off, advancing the clock 1 hour past deadline does not
/// abort a slow copy read: the read re-checks its watchdog across moves (a kernel wait timeout only
/// ends one wait early) and still receives the bytes.
#[test]
fn a_program_slow_to_write_its_copy_is_waited_for_however_far_time_moves() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut snip = a_copy_the_desktop_is_waiting_for(&mut session);

    session.advance(Duration::from_secs(3600));
    assert!(
        session
            .clock()
            .still_waiting(CLIPBOARD_CAPTURE, &hang_guard()),
        "the desktop stopped reading the copy once the clock moved"
    );
    session.roundtrip(&mut snip);
    assert_eq!(
        clipboard_captures_in_flight(),
        1,
        "the desktop gave up on a program that was still going to answer"
    );
    assert!(!snip.state.data.source_cancelled);
    assert!(
        crate::clock::harness::watchdog_report().contains("broker.clipboard_capture"),
        "a hang report would not name the watchdog still waiting: {}",
        crate::clock::harness::watchdog_report()
    );

    snip.answer_withheld_copies();
    session.wait_for_clipboard_backup(&mut snip, "the desktop to retain the slow copy");
    assert!(!snip.state.data.source_cancelled);
}

/// With mocked time enabled, the clipboard read watchdog fires at the exact deadline: the read
/// re-checks the moved clock before deadline while still waiting, then aborts immediately past it.
#[test]
fn a_watchdog_on_mocked_time_gives_up_on_a_silent_program_exactly_at_its_deadline() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.clock().opt_in_watchdog(CLIPBOARD_CAPTURE);
    let mut snip = a_copy_the_desktop_is_waiting_for(&mut session);

    session.advance(CLIPBOARD_READ_TIMEOUT - Duration::from_micros(1));
    assert!(
        session
            .clock()
            .still_waiting(CLIPBOARD_CAPTURE, &hang_guard()),
        "the desktop gave up before the test moved the clock to the deadline"
    );
    session.roundtrip(&mut snip);
    assert_eq!(
        clipboard_captures_in_flight(),
        1,
        "the desktop gave up before the test moved the clock to the deadline"
    );

    session.advance(Duration::from_micros(1));
    session.wait_for("the desktop to give up on the silent program", |_| {
        clipboard_captures_in_flight() == 0
    });
    session.roundtrip(&mut snip);
    assert!(
        !snip.state.data.source_cancelled,
        "the desktop took over a copy it never read"
    );
}

/// With `broker.generation_response` watchdog off, a stopped generation process remains valid
/// across an hour of clock advance; the broker is observed waiting before and after the move until
/// the generation resumes.
#[test]
fn a_stopped_generation_is_waited_for_however_far_time_moves() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let generation = session.generation_process_id();
    let clock = session.clock();
    // SAFETY: the generation is this session's child, in the test's own PID
    // namespace.
    assert_eq!(unsafe { libc::kill(generation, libc::SIGSTOP) }, 0);
    let helper = std::thread::spawn(move || {
        let waiting = clock.still_waiting(
            crate::compositor::generation_worker::GENERATION_RESPONSE,
            &hang_guard(),
        );
        clock.advance(Duration::from_secs(3600));
        let still = clock.still_waiting(
            crate::compositor::generation_worker::GENERATION_RESPONSE,
            &hang_guard(),
        );
        let report = crate::clock::harness::watchdog_report();
        // SAFETY: as above.
        assert_eq!(unsafe { libc::kill(generation, libc::SIGCONT) }, 0);
        (waiting, still, report)
    });
    session.tap(keys::LEFT_META);
    let (waiting, still, report) = helper.join().expect("the helper thread");
    assert!(
        waiting,
        "the broker never waited for the stopped generation's answer"
    );
    assert!(
        still,
        "the broker stopped waiting for the generation once the clock moved"
    );
    assert!(
        report.contains("broker.generation_response") && report.contains("still waiting"),
        "a hang report would not name the watchdog the broker was waiting on: {report}"
    );
    assert!(
        session.runtime.wayland.desktop_error.is_none(),
        "the broker gave up on a generation that was going to answer"
    );
    session.tap(keys::LEFT_META);
    assert!(session.runtime.wayland.desktop_error.is_none());
}

const LOCALE_QUESTION: &[u8] = br#"{"service":"locale","version":1,"change":null}"#;

fn answers_the_locale_question(answer: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(answer)
        .is_ok_and(|answer| answer["result"] == "preferences")
}

/// A program connected to the service relay and waiting to be read: the
/// relay has taken its deadline on the request and is waiting for it.
fn a_program_the_relay_is_waiting_on(
    session: &mut HeadlessSession,
) -> crate::desktop_service::WithheldCall {
    let call = crate::desktop_service::WithheldCall::connect(session.desktop_service_socket())
        .expect("connect to the desktop's service relay");
    session.wait_for("the relay to wait for the program's request", |_| {
        crate::desktop_service::observed::waiting_for_requests() == 1
    });
    call
}

/// With `desktop_service.request` watchdog off, moving the clock 1 hour does not abort a slow
/// service-relay request: the relay re-checks the moved clock, keeps waiting, and answers once the
/// request arrives.
#[test]
fn a_program_slow_to_send_its_service_request_is_waited_for_however_far_time_moves() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let call = a_program_the_relay_is_waiting_on(&mut session);

    session.advance(Duration::from_secs(3600));
    assert!(
        session
            .clock()
            .still_waiting(crate::desktop_service::SERVICE_REQUEST, &hang_guard()),
        "the relay stopped waiting for the request once the clock moved"
    );
    session.settle();
    assert_eq!(
        crate::desktop_service::observed::waiting_for_requests(),
        1,
        "the relay gave up on a program that was still going to ask"
    );
    assert!(
        !call.closed(),
        "the relay closed the call of a program that was still going to ask"
    );
    assert!(
        crate::clock::harness::watchdog_report().contains("desktop_service.request"),
        "a hang report would not name the watchdog still waiting: {}",
        crate::clock::harness::watchdog_report()
    );

    call.send(LOCALE_QUESTION)
        .expect("send the request the program withheld");
    session.wait_for("the desktop to answer the slow program", |_| {
        call.readable().unwrap_or(true)
    });
    let answer = call.receive().expect("the desktop's answer");
    assert!(
        answers_the_locale_question(&answer),
        "the desktop did not answer the slow program's question: {}",
        String::from_utf8_lossy(&answer)
    );
}

/// With mocked time enabled, `desktop_service.request` fires at the exact deadline: the relay
/// re-checks the moved clock before deadline while still waiting, then gives up immediately after.
#[test]
fn a_service_request_watchdog_on_mocked_time_gives_up_on_a_silent_program_exactly_at_its_deadline()
{
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session
        .clock()
        .opt_in_watchdog(crate::desktop_service::SERVICE_REQUEST);
    let call = a_program_the_relay_is_waiting_on(&mut session);

    session
        .advance(crate::desktop_service::SERVICE_REQUEST_READ_TIMEOUT - Duration::from_micros(1));
    assert!(
        session
            .clock()
            .still_waiting(crate::desktop_service::SERVICE_REQUEST, &hang_guard()),
        "the relay gave up before the test moved the clock to the deadline"
    );
    session.settle();
    assert_eq!(
        crate::desktop_service::observed::waiting_for_requests(),
        1,
        "the relay gave up before the test moved the clock to the deadline"
    );
    assert!(!call.closed());

    session.advance(Duration::from_micros(1));
    session.wait_for("the relay to give up on the silent program", |_| {
        crate::desktop_service::observed::waiting_for_requests() == 0 && call.closed()
    });
    assert_eq!(
        crate::desktop_service::observed::requests_read(),
        0,
        "the relay read a request nobody sent"
    );
    assert!(session.runtime.desktop_service_requests.is_empty());
}

/// With `desktop_service.call` watchdog off, moving the clock 1 hour does not abort a pending
/// service call while the desktop holds the request; the client waits after re-checking the clock
/// and receives the answer.
#[test]
fn a_service_call_the_desktop_is_slow_to_answer_is_waited_for_however_far_time_moves() {
    const CALL_TIMEOUT: Duration = Duration::from_secs(2);
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let path = session.desktop_service_socket().to_path_buf();
    let call = std::thread::spawn(move || {
        crate::desktop_service::call(&path, LOCALE_QUESTION, None, None, CALL_TIMEOUT)
    });
    // The relay reads the request on a thread of its own; the desktop answers
    // it only once the session turns, which it does not until the program
    // was seen waiting past the moved clock.
    assert!(
        crate::desktop_service::observed::await_requests_read(1, &hang_guard()),
        "the relay never read the program's request"
    );

    session.clock().advance(Duration::from_secs(3600));
    assert!(
        session
            .clock()
            .still_waiting(crate::desktop_service::SERVICE_CALL, &hang_guard()),
        "the program stopped waiting once the clock moved"
    );
    assert!(
        !call.is_finished(),
        "the program gave up on a desktop that was going to answer"
    );
    assert!(
        crate::clock::harness::watchdog_report().contains("desktop_service.call"),
        "a hang report would not name the watchdog still waiting: {}",
        crate::clock::harness::watchdog_report()
    );

    session.wait_for("the desktop to answer the program", |_| call.is_finished());
    let answer = call
        .join()
        .expect("the program's thread")
        .expect("the desktop's answer");
    assert!(
        answers_the_locale_question(&answer),
        "the program was not answered its question: {}",
        String::from_utf8_lossy(&answer)
    );
}

/// A launch held for a silent X server starts without it (and tears the server down) at the exact
/// behaviour-time readiness deadline—never 1 us early, regardless of turns—checked in the loop turn
/// on behaviour time, not a real-time timer.
#[test]
fn a_launch_held_for_a_silent_x_server_starts_without_it_exactly_at_its_readiness_deadline() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let directory = tempfile::tempdir_in("/tmp").expect("a directory for the launch");
    let (display_number, _server) = session
        .runtime
        .hold_a_launch_on_a_silent_x_server(directory.path())
        .expect("hold a launch on a silent X server");
    session.settle();
    assert!(session.runtime.x_server_holds_a_launch(display_number));

    session.advance(X_DISPLAY_READINESS_TIMEOUT - Duration::from_micros(1));
    session.settle();
    assert!(
        session.runtime.x_server_holds_a_launch(display_number),
        "the launch stopped waiting for its X server before the test moved the clock to the deadline"
    );

    session.advance(Duration::from_micros(1));
    assert!(
        !session.runtime.x_server_holds_a_launch(display_number),
        "the launch still waits for its X server after its readiness deadline"
    );
    assert!(
        session
            .runtime
            .wayland
            .xwayland
            .iter()
            .all(|instance| instance.display_number != display_number),
        "the X server the launch gave up on is still standing"
    );
}

/// A launch waiting on a reused X display number waits for the new server, not the stopped prior
/// one: retiring the old server leaves the launch held until its own readiness deadline.
#[test]
fn a_launch_held_on_a_reused_x_display_outlives_the_stopped_server_before_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let directory = tempfile::tempdir_in("/tmp").expect("a directory for the launches");
    let (display_number, _stopped) = session
        .runtime
        .hold_a_launch_on_a_silent_x_server(directory.path())
        .expect("hold a launch on a silent X server");
    session
        .runtime
        .stop_silent_x_server_keeping_its_entry(display_number);
    assert!(!session.runtime.x_server_holds_a_launch(display_number));
    let (_, _server) = session
        .runtime
        .hold_a_launch_on_a_silent_x_server_at(directory.path(), display_number)
        .expect("hold a launch on the display number's new X server");
    session.settle();

    session
        .runtime
        .retire_stopped_silent_x_server(display_number);
    session.settle();
    assert!(
        session.runtime.x_server_holds_a_launch(display_number),
        "the launch went with the stopped server it never waited for"
    );

    session.advance(X_DISPLAY_READINESS_TIMEOUT);
    assert!(
        !session.runtime.x_server_holds_a_launch(display_number),
        "the launch still waits for its X server after its readiness deadline"
    );
    assert!(
        session
            .runtime
            .wayland
            .xwayland
            .iter()
            .all(|instance| instance.display_number != display_number),
        "the X server the launch gave up on is still standing"
    );
}

/// A generation doorbell ring before a pending animation deadline wakes the generation without
/// advancing `desktop_wake_clock`, moving the deadline, or stepping the transition; once the
/// deadline passes (alone, same-turn, or coalesced behind a busy generation), the timed wake fires
/// with elapsed time and consumes the timer.
#[test]
fn a_doorbell_ring_does_not_advance_a_pending_wake_clock() {
    use seeddesk_ui::appearance::{Preferences, Snapshot};

    seeddesk_test_seal::seal_test!();
    let snapshot = Snapshot {
        preferences: Preferences {
            theme: seeddesk_ui::appearance::theme::ThemeName::new("sci-fi").expect("a theme name"),
            ..Preferences::default()
        },
        ..Snapshot::default()
    };
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::with_modes("Virtual-1", &[(960, 720, 30)])])
            .store(no_idle_timers_store())
            .home_file(
                ".config/seeddesk/appearance/preferences.json",
                serde_json::to_vec(&snapshot).expect("appearance preferences"),
            ),
    );
    session.enable_software_rendering();
    session.wait_for("the desktop to adopt sci-fi", |session| {
        session
            .ui_inventory()
            .sources
            .iter()
            .flat_map(|source| &source.nodes)
            .any(|node| match &node.value {
                Some(crate::widget_inspection::WidgetValue::Resource {
                    namespace,
                    identity,
                    complete: true,
                    ..
                }) if namespace == "appearance.adopted" => {
                    serde_json::from_str::<Snapshot>(identity)
                        .is_ok_and(|adopted| adopted.preferences.theme.as_str() == "sci-fi")
                }
                _ => false,
            })
    });
    wait_for_quiet_wakes(&mut session);

    // Opening the Start menu in sci-fi starts a 120 ms menu_open transition
    // whose 30 Hz frame step (`div_ceil`) arms `desktop_wake` for 33_334 us.
    session.tap(keys::LEFT_META);
    let wake_clock_at_start = session
        .runtime
        .desktop_wake_clock
        .expect("opening the Start menu in sci-fi armed no wake clock");
    let deadline_at_start = session
        .runtime
        .desktop_wake
        .as_ref()
        .expect("opening the Start menu in sci-fi armed no wake timer")
        .deadline;
    assert_eq!(
        deadline_at_start.duration_since(wake_clock_at_start),
        Duration::from_micros(33_334),
        "a 30 Hz display arms its animation wake 33_334 us ahead"
    );

    // Advance one exact 30 Hz footage frame (33_333_333 ns): 667 ns short of
    // the armed deadline, so the timer has not come due yet.
    session.advance(Duration::from_nanos(33_333_333));
    assert_eq!(
        session.runtime.desktop_wake_clock,
        Some(wake_clock_at_start),
        "advancing 667 ns short of the deadline already moved the wake clock"
    );
    assert_eq!(
        session
            .runtime
            .desktop_wake
            .as_ref()
            .map(|wake| wake.deadline),
        Some(deadline_at_start),
    );
    let before_doorbell = session.render_output("Virtual-1");

    let doorbell = session
        .runtime
        .wayland
        .desktop
        .doorbell()
        .expect("the desktop generation exposes a doorbell");
    let _ = crate::performance::recorder().take();
    doorbell.wake().expect("ring the desktop doorbell");
    session.settle();
    let wake_count = crate::performance::recorder()
        .take()
        .report()
        .phases
        .get("desktop_wake")
        .map_or(0, |phase| phase.count);
    assert!(
        wake_count >= 1,
        "ringing the doorbell did not wake the desktop generation"
    );
    assert_eq!(
        session.runtime.desktop_wake_clock,
        Some(wake_clock_at_start),
        "a doorbell ring before the deadline prematurely advanced desktop_wake_clock"
    );
    assert_eq!(
        session
            .runtime
            .desktop_wake
            .as_ref()
            .map(|wake| wake.deadline),
        Some(deadline_at_start),
        "a doorbell ring before the deadline disturbed the pending wake timer"
    );
    assert_eq!(
        session.render_output("Virtual-1").pixels,
        before_doorbell.pixels,
        "a doorbell ring before the deadline stepped the in-progress transition early"
    );

    session.advance(Duration::from_micros(1));
    let after_first_deadline = crate::clock::behaviour();
    assert_eq!(
        session.runtime.desktop_wake_clock,
        Some(after_first_deadline),
        "crossing the deadline did not advance desktop_wake_clock"
    );
    assert_ne!(
        session.render_output("Virtual-1").pixels,
        before_doorbell.pixels,
        "crossing the deadline did not advance the menu_open transition"
    );

    // Same-turn doorbell + due timer: both arrive together, so the due timer
    // must still advance the wake clock and be consumed (not left overdue).
    let second_deadline = session
        .runtime
        .desktop_wake
        .as_ref()
        .expect("menu_open still has frames remaining after one 30 Hz step")
        .deadline;
    let step_to_second = second_deadline.duration_since(crate::clock::behaviour());
    session.clock().advance(step_to_second);
    doorbell.wake().expect("ring the desktop doorbell");
    session.settle();
    let after_second_deadline = crate::clock::behaviour();
    assert_eq!(
        session.runtime.desktop_wake_clock,
        Some(after_second_deadline),
        "a doorbell ring on the same turn as a due timer suppressed the timed wake"
    );
    assert!(
        session
            .runtime
            .desktop_wake
            .as_ref()
            .is_none_or(|wake| wake.deadline > after_second_deadline),
        "a doorbell ring on the same turn left an overdue wake timer armed"
    );

    // Coalescing upgrade while the generation is busy: a queued doorbell ring
    // followed by a due timer must upgrade to a timed wake so elapsed time is
    // delivered once the generation resumes.
    let third_deadline = session
        .runtime
        .desktop_wake
        .as_ref()
        .expect("menu_open still has a third wake timer armed")
        .deadline;
    let step_to_third = third_deadline.duration_since(crate::clock::behaviour());
    let stopped = session.stop_generation();
    session.key_unanswered(keys::Q, true);
    if !session.runtime.desktop_work.wake_queued() {
        doorbell.wake().expect("ring the desktop doorbell");
        session.turn_until(
            "the doorbell ring to queue behind the in-flight request",
            |session| session.runtime.desktop_work.wake_queued(),
        );
    }
    session.clock().advance(step_to_third);
    session.turn_until(
        "the due wake timer to coalesce into the queued doorbell",
        |session| session.runtime.desktop_wake.is_none(),
    );
    drop(stopped);
    session.await_unread_answer();
    session.settle();
    let after_third_deadline = crate::clock::behaviour();
    assert_eq!(
        session.runtime.desktop_wake_clock,
        Some(after_third_deadline),
        "a due timer coalesced into a waiting doorbell lost its clock advance"
    );
    session.key(keys::Q, false);
}

/// Store configuration with automatic idle blanking, display off, and lock
/// disabled so tests that wait for startup wakes to finish keep an unlocked,
/// powered-on session with `desktop_wake == None` when idle.
fn no_idle_timers_store() -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema": 2,
        "displays": [],
        "generation": {
            "hidden_bars": [],
            "pinned": [],
            "full_window_buttons": false,
            "lock_after_seconds": 0,
            "power": {
                "blank_battery_seconds": 0,
                "off_battery_seconds": 0,
                "blank_ac_seconds": 0,
                "off_ac_seconds": 0,
            },
        },
    }))
    .expect("a store document")
}

/// Advance the session's mocked clock until startup work (such as the
/// asynchronous autostart scan) has finished and no wake timer remains armed.
fn wait_for_quiet_wakes(session: &mut HeadlessSession) {
    session.wait_for("startup wakes to come to rest", |session| {
        let state = session.generation_state();
        let autostart = &state["autostart"];
        let startup_done = state["power"]["controls_clock_started"] == true
            && autostart["scanned"] == true
            && autostart["scans"]
                .as_array()
                .is_some_and(|scans| scans.iter().all(|scan| scan["state"] != "pending"));
        if !startup_done || session.runtime.desktop_wake.is_some() {
            session.advance(Duration::from_millis(200));
            return false;
        }
        true
    });
}

fn start_menu_search_text(session: &mut HeadlessSession) -> String {
    let inventory = session.inventory();
    let (_, node) = inventory.one("the Start menu's search field", |node| {
        node.role == "text_field" && node.label == "Search programs"
    });
    match &node.value {
        Some(crate::widget_inspection::WidgetValue::Text {
            text,
            complete: true,
            ..
        }) => text.clone(),
        other => panic!("the search field published no complete text: {other:?}"),
    }
}

/// A doorbell ring arriving while a key is held down in a shell field must not
/// run the generation's timed wake path (which would clamp away the hold time
/// accumulated before the ring and delay or starve key repeat).
#[test]
fn a_doorbell_ring_does_not_delay_a_held_keys_repeat() {
    seeddesk_test_seal::seal_test!();
    let mut session =
        HeadlessSession::start_with(HeadlessStart::default_display().store(no_idle_timers_store()));
    let (delay_millis, rate_hz) = session.runtime.wayland.keyboard_repeat;
    assert!(rate_hz > 0, "the desktop announces no key repeat");
    let delay = Duration::from_millis(u64::try_from(delay_millis).expect("positive repeat delay"));
    let doorbell = session
        .runtime
        .wayland
        .desktop
        .doorbell()
        .expect("the desktop generation exposes a doorbell");

    session.tap(keys::LEFT_META);
    wait_for_quiet_wakes(&mut session);
    assert_eq!(start_menu_search_text(&mut session), "");
    session.key(keys::X, true);
    assert_eq!(start_menu_search_text(&mut session), "x");
    let wake_clock_at_press = session
        .runtime
        .desktop_wake_clock
        .expect("holding a key armed no repeat wake clock");

    let pre_ring = delay - Duration::from_millis(10);
    session.advance(pre_ring);
    let _ = crate::performance::recorder().take();
    doorbell.wake().expect("ring the desktop doorbell");
    session.settle();
    let wake_count = crate::performance::recorder()
        .take()
        .report()
        .phases
        .get("desktop_wake")
        .map_or(0, |phase| phase.count);
    assert!(
        wake_count >= 1,
        "ringing the doorbell did not wake the desktop generation"
    );
    assert_eq!(
        session.runtime.desktop_wake_clock,
        Some(wake_clock_at_press),
        "a doorbell ring while a key is held moved desktop_wake_clock"
    );
    assert_eq!(
        start_menu_search_text(&mut session),
        "x",
        "the held key repeated before its delay expired"
    );

    session.advance(Duration::from_millis(10));
    assert_eq!(
        start_menu_search_text(&mut session),
        "xx",
        "a doorbell ring erased accumulated hold time and delayed key repeat"
    );
    session.key(keys::X, false);
}

/// If a doorbell ring coalesces with a due timed wake while the generation is busy and reordered
/// keys cancel the wake run (`wake_after_micros: None`), the queue must fall back to delivering the
/// doorbell so background work is never silently dropped.
#[test]
fn a_doorbell_merged_with_a_cancelled_wake_still_wakes_the_generation() {
    seeddesk_test_seal::seal_test!();
    let mut session =
        HeadlessSession::start_with(HeadlessStart::default_display().store(no_idle_timers_store()));
    let (delay_millis, _) = session.runtime.wayland.keyboard_repeat;
    let delay = Duration::from_millis(u64::try_from(delay_millis).expect("positive repeat delay"));
    let doorbell = session
        .runtime
        .wayland
        .desktop
        .doorbell()
        .expect("the desktop generation exposes a doorbell");

    session.tap(keys::LEFT_META);
    wait_for_quiet_wakes(&mut session);
    session.key(keys::X, true);
    assert!(
        session.runtime.desktop_wake.is_some(),
        "holding a key armed no repeat timer"
    );

    // Stops generation with a key in flight, queues a doorbell, lets the repeat timer coalesce,
    // then releases both keys so `next_to_send` runs releases first and clears `desktop_wake_clock`
    // before sending the coalesced item.
    let stopped = session.stop_generation();
    session.key_unanswered(keys::Q, true);
    if !session.runtime.desktop_work.wake_queued() {
        doorbell.wake().expect("ring the desktop doorbell");
        session.turn_until(
            "the doorbell ring to queue behind the in-flight key",
            |session| session.runtime.desktop_work.wake_queued(),
        );
    }
    session.clock().advance(delay);
    session.turn_until(
        "the due repeat timer to coalesce with the waiting doorbell",
        |session| session.runtime.desktop_wake.is_none(),
    );
    session.key_unanswered(keys::X, false);
    session.key_unanswered(keys::Q, false);

    let _ = crate::performance::recorder().take();
    drop(stopped);
    session.await_unread_answer();
    session.settle();

    let report = crate::performance::recorder().take().report();
    let key_count = report
        .phases
        .get("generation_key")
        .map_or(0, |phase| phase.count);
    let event_count = report
        .phases
        .get("generation_event")
        .map_or(0, |phase| phase.count);
    assert_eq!(
        session.runtime.desktop_wake_clock, None,
        "releasing both keys did not end the wake run"
    );
    assert_eq!(
        key_count, 3,
        "expected Q press, X release, and Q release to execute as key decisions"
    );
    assert!(
        event_count >= 1,
        "cancelling desktop_wake_clock silently dropped the coalesced doorbell wake"
    );
}
