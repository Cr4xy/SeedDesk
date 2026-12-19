//! Programs and keyboards that ask the desktop generation for more than it
//! can answer, end to end on a headless session.
//!
//! The generation is stopped with `SIGSTOP`, so nothing it is asked is
//! answered and everything queued for it stays queued: what a flood would
//! leave behind a slower generation is held here for as long as the test
//! looks at it. The broker's queue has a hard limit past which it gives the
//! generation up, which would take the bar, menus, shortcuts and idle lock
//! with it. No program and no keyboard may reach that limit by asking:
//! what a program's requests cause is charged to its connection, which is
//! disconnected once it holds more than its budget, and the payload-free
//! notices a program can cause wait at most once each. A service call
//! abandoned before the generation was sent it leaves nothing waiting.

use super::probe::*;
use super::*;
use generation_stream::{
    MAX_QUEUED_CLIENT_EVENTS_PER_PROGRAM, MAX_QUEUED_DESKTOP_WORK, MAX_QUEUED_KEYS,
    MAX_QUEUED_WINDOW_STATE_REQUESTS_PER_PROGRAM,
};

fn queued_window_state(session: &HeadlessSession) -> Vec<(u64, WindowStateRequest)> {
    session
        .runtime
        .desktop_work
        .queued_window_state_requests()
        .into_iter()
        .map(|request| (request.window, request.request))
        .collect()
}

/// Toggling window states across more dispatch passes than the total budget coalesces to one
/// pending request per window and axis (latest wins); the client stays connected, the desktop
/// survives, and the last requested state lands.
#[test]
fn repeated_window_state_requests_wait_once_per_window_and_axis() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut program = session.connect_as(ProbeIdentity::new("restless", 1));
    let window = program.create_window(&mut session, "Restless", (400, 300), None);
    let id = session.window_id("Restless");

    let stopped = session.stop_generation();
    for _ in 0..MAX_QUEUED_WINDOW_STATE_REQUESTS_PER_PROGRAM {
        let toplevel = &program.state.windows[window].toplevel;
        toplevel.unset_maximized();
        toplevel.set_fullscreen(None);
        toplevel.set_maximized();
        toplevel.unset_fullscreen();
        session.roundtrip_without_the_generation(&mut program);
    }
    assert_eq!(
        queued_window_state(&session),
        [
            (id, WindowStateRequest::Maximize),
            (id, WindowStateRequest::Unfullscreen)
        ],
        "repeated requests about one window were not merged per axis"
    );
    assert!(session.generation_failure().is_none());

    drop(stopped);
    session.roundtrip(&mut program);
    let told = program.configure(window);
    assert!(
        told.maximized && !told.fullscreen,
        "the window did not end in the state its program asked for last: {told:?}"
    );
    assert!(session.generation_failure().is_none());
}

/// While the generation is stalled, exceeding the window-state budget disconnects the flooder and
/// drops its queued requests while the desktop survives and an ordinary client is still answered.
#[test]
fn a_program_flooding_window_state_requests_is_disconnected_and_the_desktop_survives() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let mut bystander = session.connect_as(ProbeIdentity::new("bystander", 1));
    let ordinary = bystander.create_window(&mut session, "Ordinary", (400, 300), None);
    let mut flooding = session.connect_as(ProbeIdentity::new("flooding", 1));
    // Three axes per window: one more window than the budget holds, and one
    // more again for the request the stopped generation is handed first.
    let windows: Vec<usize> = (0..MAX_QUEUED_WINDOW_STATE_REQUESTS_PER_PROGRAM / 3 + 2)
        .map(|index| {
            flooding.create_window(&mut session, &format!("Flood {index}"), (120, 90), None)
        })
        .collect();

    let stopped = session.stop_generation();
    for &window in &windows {
        let toplevel = &flooding.state.windows[window].toplevel;
        toplevel.set_maximized();
        toplevel.set_fullscreen(None);
        toplevel.set_minimized();
    }
    let refusal = session.protocol_refusal(&mut flooding);
    assert_eq!(
        (refusal.object_interface.as_str(), refusal.code),
        ("wl_display", 2),
        "the flooding program was not told it was out of room: {refusal:?}"
    );
    assert_eq!(
        queued_window_state(&session),
        [],
        "the disconnected program's requests were left waiting"
    );
    assert!(session.generation_failure().is_none());
    assert_eq!(session.logged("window_state_flood_disconnected").len(), 1);
    drop(flooding);

    drop(stopped);
    session.roundtrip(&mut bystander);
    session.wait_for("the flooding program's windows to go", |session| {
        session
            .runtime
            .wayland
            .windows
            .iter()
            .all(|record| !record.shell.title().starts_with("Flood "))
    });
    bystander.maximize(&mut session, ordinary);
    assert!(
        bystander.configure(ordinary).maximized,
        "an ordinary program was not answered after another was disconnected"
    );
    assert!(session.generation_failure().is_none());
}

/// Opening and closing windows without end while stalled disconnects once arrivals fill the budget
/// and drops them; uncharged departures leave only broker reconciliation state so leftover work
/// stays bounded by charged arrivals, while an ordinary client still runs.
#[test]
fn a_program_opening_windows_without_end_is_disconnected_and_the_desktop_survives() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let mut bystander = session.connect_as(ProbeIdentity::new("bystander", 1));
    let ordinary = bystander.create_window(&mut session, "Ordinary", (400, 300), None);
    let mut flooding = session.connect_as(ProbeIdentity::new("flooding", 1));

    let stopped = session.stop_generation();
    const BATCH: usize = 16;
    let mut refusal = None;
    for _ in 0..MAX_QUEUED_DESKTOP_WORK / BATCH {
        for _ in 0..BATCH {
            flooding.open_and_close_toplevel();
        }
        let served = session.serve_without_the_generation(&mut flooding);
        assert!(
            session.runtime.desktop_work.queued_client_events()
                <= MAX_QUEUED_CLIENT_EVENTS_PER_PROGRAM,
            "a program's events outgrew its budget: {} waiting",
            session.runtime.desktop_work.queued_client_events()
        );
        if let Err(error) = served {
            refusal = Some(error);
            break;
        }
    }
    let refusal = refusal.expect("a program opening windows without end stayed connected");
    assert_eq!(
        (refusal.object_interface.as_str(), refusal.code),
        ("wl_display", 2),
        "the flooding program was not told it was out of room: {refusal:?}"
    );
    assert_eq!(
        session.runtime.desktop_work.queued_client_events(),
        0,
        "the disconnected program's events were left waiting"
    );
    assert!(
        session.runtime.desktop_work.queued() < BATCH,
        "the windows' departures left {} pieces of work waiting",
        session.runtime.desktop_work.queued()
    );
    assert!(session.generation_failure().is_none());
    assert_eq!(session.logged("desktop_event_flood_disconnected").len(), 1);
    drop(flooding);

    drop(stopped);
    session.roundtrip(&mut bystander);
    bystander.maximize(&mut session, ordinary);
    assert!(
        bystander.configure(ordinary).maximized,
        "an ordinary program was not answered after another was disconnected"
    );
    assert!(session.generation_failure().is_none());
}

/// Keys past their budget drop each press together with its release so nothing sticks; queued
/// strokes still deliver press-then-release and later typing works normally.
#[test]
fn keys_past_their_budget_are_dropped_whole_and_the_desktop_survives() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let mut editor = session.connect_as(ProbeIdentity::new("editor", 1));
    editor.create_window(&mut session, "Editor", (600, 400), None);
    let id = session.window_id("Editor");
    session.click_window(id);
    session.roundtrip(&mut editor);
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
    let typed = editor.keys().len();

    let stopped = session.stop_generation();
    let strokes = MAX_QUEUED_KEYS / 2 + 16;
    for _ in 0..strokes {
        session.key_unanswered(keys::A, true);
        session.key_unanswered(keys::A, false);
    }
    assert!(
        session.runtime.desktop_work.queued_keys() <= MAX_QUEUED_KEYS + 1,
        "keys outgrew their budget: {} waiting",
        session.runtime.desktop_work.queued_keys()
    );
    assert!(
        session.runtime.desktop_work.refused_keys.is_empty(),
        "a dropped press left its key held"
    );
    assert!(session.generation_failure().is_none());
    assert_eq!(session.logged("keys_dropped_desktop_backlog").len(), 1);

    drop(stopped);
    session.roundtrip(&mut editor);
    let received = editor.keys()[typed..].to_vec();
    assert!(
        received.len() < 2 * strokes && received.len() >= MAX_QUEUED_KEYS,
        "the program received {} key transitions of {} sent",
        received.len(),
        2 * strokes
    );
    assert!(
        received
            .chunks(2)
            .all(|stroke| stroke == [(keys::A, true), (keys::A, false)]),
        "a stroke reached the program without its press or its release"
    );
    assert!(session.generation_failure().is_none());

    let typed = editor.keys().len();
    session.tap(keys::Q);
    session.roundtrip(&mut editor);
    assert_eq!(editor.keys()[typed..], [(keys::Q, true), (keys::Q, false)]);
}

/// Repeated shortcut-capture toggles collapse into one pending notice because the generation reads
/// current desktop state on wakeup; the program stays connected and the desktop survives.
#[test]
fn shortcut_captures_taken_and_released_without_end_leave_one_notice_waiting() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut bystander = session.connect_as(ProbeIdentity::new("bystander", 1));
    let ordinary = bystander.create_window(&mut session, "Ordinary", (400, 300), None);
    let mut program = session.connect_as(ProbeIdentity::new("capturing", 1));
    let window = program.create_window(&mut session, "Capturing", (400, 300), None);

    let stopped = session.stop_generation();
    // Two notices per cycle: taking the shortcuts and giving them up.
    const BATCH: usize = 16;
    for _ in 0..MAX_QUEUED_DESKTOP_WORK / 2 / BATCH + 1 {
        for _ in 0..BATCH {
            let (inhibitor, _) = keyboard_capture::request(&program, window);
            inhibitor.destroy();
        }
        session
            .serve_without_the_generation(&mut program)
            .expect("the program was disconnected");
        let waiting = session
            .runtime
            .desktop_work
            .queued_events_of("state_changed");
        assert!(waiting <= 1, "{waiting} identical notices were waiting");
        assert!(session.generation_failure().is_none());
    }
    assert_eq!(
        session
            .runtime
            .desktop_work
            .queued_events_of("state_changed"),
        1,
        "the program caused no notice"
    );

    drop(stopped);
    bystander.maximize(&mut session, ordinary);
    assert!(bystander.configure(ordinary).maximized);
    assert!(session.generation_failure().is_none());
}

/// A program holding the desktop awake leaves nothing waiting for the commits
/// that change nothing about it, and one notice, however often, for those
/// that hide and show again the surface holding it.
#[test]
fn commits_of_a_window_holding_the_desktop_awake_leave_one_notice_waiting() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut program = session.connect_as(ProbeIdentity::new("player", 1));
    let window = program.create_window(&mut session, "Player", (400, 300), None);
    let root = program.window_surface(window);
    let picture = program.create_surface();
    let picture_role = program.subsurface(&picture, &root);
    picture_role.set_desync();
    let frame = vec![255; 20 * 20 * 4];
    program.paint_whole_surface(&picture, (20, 20), &frame);
    root.commit();
    session.roundtrip(&mut program);
    program.inhibit_surface(&mut session, &picture);
    assert_eq!(
        session.runtime.wayland.idle_inhibitors().len(),
        1,
        "the program's surface does not hold the desktop awake"
    );
    let waiting = |session: &HeadlessSession| {
        session
            .runtime
            .desktop_work
            .queued_events_of("idle_inhibitors_changed")
    };

    let stopped = session.stop_generation();
    // The stopped generation is handed this, so any notice after it waits.
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::OperationalNotice {
            summary: "Asked".into(),
            body: "First".into(),
        });
    for _ in 0..64 {
        root.commit();
        picture.commit();
        session
            .serve_without_the_generation(&mut program)
            .expect("the program was disconnected");
        assert_eq!(
            waiting(&session),
            0,
            "a commit that changed nothing was announced"
        );
    }
    for commit in 0..64 {
        if commit % 2 == 0 {
            picture.attach(None, 0, 0);
            picture.commit();
        } else {
            program.paint_whole_surface(&picture, (20, 20), &frame);
        }
        session
            .serve_without_the_generation(&mut program)
            .expect("the program was disconnected");
        assert_eq!(
            waiting(&session),
            1,
            "the notices about commit {commit} did not wait as one"
        );
        assert!(session.generation_failure().is_none());
    }

    drop(stopped);
    let mut bystander = session.connect_as(ProbeIdentity::new("bystander", 2));
    let ordinary = bystander.create_window(&mut session, "Ordinary", (400, 300), None);
    bystander.maximize(&mut session, ordinary);
    assert!(bystander.configure(ordinary).maximized);
    assert!(session.generation_failure().is_none());
}

/// Exactly the payload-free notices wait once each. A failure's reason is a
/// part of what it says, so each reason waits; a notice whose text the
/// generation shows is never merged, even with an identical one.
#[test]
fn only_identical_payload_free_notices_wait_once() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::ClipboardHistoryFailureKind;
    let mut session = HeadlessSession::start_default();

    let stopped = session.stop_generation();
    // The first piece of work is handed to the stopped generation; what
    // follows waits behind it.
    let asked = DesktopEvent::OperationalNotice {
        summary: "Asked".into(),
        body: "First".into(),
    };
    session.runtime.dispatch_desktop_event(asked);
    for _ in 0..3 {
        for event in [
            DesktopEvent::StateChanged,
            DesktopEvent::IdleInhibitorsChanged,
            DesktopEvent::PointerCursorChanged,
            DesktopEvent::TargetGeometryChanged,
            DesktopEvent::ClipboardHistoryChanged,
            DesktopEvent::ClipboardHistoryFailed {
                reason: ClipboardHistoryFailureKind::SaveFailed,
            },
            DesktopEvent::ClipboardHistoryFailed {
                reason: ClipboardHistoryFailureKind::ForgetFailed,
            },
        ] {
            session.runtime.dispatch_desktop_event(event);
        }
    }
    let notice = DesktopEvent::OperationalNotice {
        summary: "Twice".into(),
        body: "The same text".into(),
    };
    for _ in 0..2 {
        session.runtime.dispatch_desktop_event(notice.clone());
    }

    let waiting = session.runtime.desktop_work.queued_events();
    let count = |wanted: &DesktopEvent| waiting.iter().filter(|event| *event == wanted).count();
    for event in [
        DesktopEvent::StateChanged,
        DesktopEvent::IdleInhibitorsChanged,
        DesktopEvent::PointerCursorChanged,
        DesktopEvent::TargetGeometryChanged,
        DesktopEvent::ClipboardHistoryChanged,
        DesktopEvent::ClipboardHistoryFailed {
            reason: ClipboardHistoryFailureKind::SaveFailed,
        },
        DesktopEvent::ClipboardHistoryFailed {
            reason: ClipboardHistoryFailureKind::ForgetFailed,
        },
    ] {
        assert_eq!(count(&event), 1, "{event:?} did not wait exactly once");
    }
    assert_eq!(count(&notice), 2, "a notice with text was merged");

    drop(stopped);
    assert!(session.generation_failure().is_none());
}

/// Bursting past one loop turn's accept bound pauses listener watching until resumed; the test
/// removes the broker's resume timer first so only the direct resume call can re-watch it.
#[test]
fn a_listener_paused_at_its_bound_is_watched_again_when_resumed() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let bound = crate::compositor::wayland_client::MAX_ACCEPTS_PER_TURN;
    let connected = |session: &HeadlessSession| session.logged("wayland_client_connected").len();
    let before = connected(&session);
    // Each connect returns once its connection waits on the listener.
    let _clients = (0..=bound)
        .map(|_| UnixStream::connect(session.socket()).expect("connect to the account socket"))
        .collect::<Vec<_>>();

    session.turn_until("the listener to take its bound", |session| {
        session.runtime.paused_listeners() > 0
    });
    assert_eq!(connected(&session), before + bound);
    assert_eq!(session.runtime.paused_listeners(), 1);
    assert!(
        session.runtime.withdraw_listener_resume_timer(),
        "a listener paused with no timer to watch it again"
    );

    session.runtime.resume_paused_listeners();
    assert_eq!(session.runtime.paused_listeners(), 0);
    session.turn_until("the last connection to be taken", |session| {
        connected(session) == before + bound + 1
    });
}

/// A question any program may ask the desktop through its service relay,
/// which the desktop answers at once with the person's locale preferences.
const LOCALE_QUESTION: &[u8] = br#"{"service":"locale","version":1,"change":null}"#;

fn queued_service_events(session: &HeadlessSession) -> Vec<DesktopEvent> {
    session
        .runtime
        .desktop_work
        .queued_events()
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                DesktopEvent::DesktopServiceRequest { .. }
                    | DesktopEvent::DesktopServiceRequestClosed { .. }
            )
        })
        .collect()
}

/// Service calls abandoned while behind a stalled item are withdrawn (neither call nor end stays
/// queued), leaving at most one end if the stalled generation held the first call; later calls
/// still succeed.
#[test]
fn service_calls_abandoned_without_end_leave_nothing_waiting() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let stopped = session.stop_generation();
    let path = session.desktop_service_socket().to_path_buf();
    let batches = MAX_QUEUED_DESKTOP_WORK / 2 / MAX_DESKTOP_SERVICE_REQUESTS + 1;
    for _ in 0..batches {
        let first = session.runtime.next_desktop_service_request;
        let calls = (0..MAX_DESKTOP_SERVICE_REQUESTS)
            .map(|_| {
                let call = crate::desktop_service::WithheldCall::connect(&path)
                    .expect("connect to the service relay");
                call.send(LOCALE_QUESTION).expect("send the call");
                call
            })
            .collect::<Vec<_>>();
        drop(calls);
        let taken = first + MAX_DESKTOP_SERVICE_REQUESTS as u64;
        session.turn_until(
            "the broker to take and end every call of the batch",
            |session| {
                session.runtime.next_desktop_service_request == taken
                    && session.runtime.desktop_service_requests.is_empty()
            },
        );
        let desktop_work = &session.runtime.desktop_work;
        assert_eq!(desktop_work.queued_events_of("desktop_service_request"), 0);
        assert!(desktop_work.queued_events_of("desktop_service_request_closed") <= 1);
        assert!(session.generation_failure().is_none());
    }

    drop(stopped);
    let call = std::thread::spawn(move || {
        crate::desktop_service::call(&path, LOCALE_QUESTION, None, None, Duration::from_secs(60))
    });
    session.wait_for("the new call to be answered", |_| call.is_finished());
    let answer = call
        .join()
        .expect("the calling thread ended")
        .expect("the call was answered");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&answer).unwrap()["result"],
        "preferences"
    );
    assert!(session.generation_failure().is_none());
}

/// An in-flight service subscription held by a stopped generation still reports its end when the
/// caller leaves, whereas a still-queued call behind it is silently withdrawn.
#[test]
fn a_service_call_the_generation_was_sent_still_hears_its_end() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display().application(launches::StandIn::seedterm()),
    );
    let terminal = super::private_bus::launch_terminal(&mut session);
    let a = session.runtime.next_desktop_service_request;
    let subscription = session.call_desktop_service_as(
        &terminal,
        br#"{"service":"app_activation","version":1,"operation":"subscribe"}"#,
    );
    let ready = session.answer(&subscription);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&ready).unwrap()["event"],
        "ready"
    );
    assert_eq!(session.runtime.active_desktop_service_subscriptions(), 1);

    let stopped = session.stop_generation();
    // The stopped generation holds one piece of work it never answers: this
    // notice, or something of its own that came first. Everything after it
    // waits unsent.
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::OperationalNotice {
            summary: "Asked".into(),
            body: "First".into(),
        });
    let b = session.runtime.next_desktop_service_request;
    let waiting = crate::desktop_service::WithheldCall::connect(session.desktop_service_socket())
        .expect("connect to the service relay");
    waiting.send(LOCALE_QUESTION).expect("send the call");
    session.turn_until("the broker to take the call", |session| {
        session.runtime.next_desktop_service_request == b + 1
    });
    assert_eq!(
        session
            .runtime
            .desktop_work
            .queued_events_of("desktop_service_request"),
        1,
        "the call did not wait unsent"
    );

    drop(subscription);
    drop(waiting);
    session.turn_until("the broker to end both calls", |session| {
        session.runtime.desktop_service_requests.is_empty()
    });
    assert_eq!(
        queued_service_events(&session),
        [DesktopEvent::DesktopServiceRequestClosed { request: a }]
    );

    drop(stopped);
    session.wait_for("the generation to answer everything", |session| {
        session.runtime.desktop_work_idle()
    });
    assert!(session.generation_failure().is_none());
}
