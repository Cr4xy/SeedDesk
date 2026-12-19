//! Task Manager's Find window, end to end on a headless session: the
//! window-process pick a program asks the desktop for, the desktop-wide
//! picker the generation puts up, and the broker naming the process behind
//! the window the person picks by its connection's kernel credentials.
//!
//! This is what the desktop VM layer's `cleanup` case proved with a real Task
//! Manager and a real terminal. Here Task Manager is a probe connected as a
//! launch of it, asking over the widget inspector protocol as the app does,
//! and the window picked is a program whose connection another process made
//! ([`HeadlessSession::connect_from_another_process`]), so the process the
//! broker names is a live one that is not the test's. What Task Manager does
//! with the answer — finding the row and selecting it — is its own tests';
//! the generation's picker policy is its own unit tests'
//! (`a_window_process_pick_tracks_the_topmost_window_and_returns_its_canonical_id`),
//! and an X11 window's claimed process being believed only inside its launch
//! is `authenticated_x11_window_pid`'s.

use super::launches::{HeadlessLaunch, StandIn};
use super::probe::*;
use super::*;

const TASK_MANAGER: &str = "task-manager";

fn start_ticks(pid: u32) -> u64 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).expect("the process is running");
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(19))
        .and_then(|ticks| ticks.parse().ok())
        .expect("a start time in the process's stat")
}

fn heard_a_button(probe: &Probe) -> bool {
    probe
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::Button { .. }))
}

/// Ctrl+Shift+Escape opens Task Manager's Find Window picker; clicking a window returns its process
/// and start time without delivering the click to either app, and Escape cancels a second pick.
#[test]
fn task_managers_find_window_names_the_process_behind_the_window_picked() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)]).application(
            StandIn::repository(TASK_MANAGER, "Task Manager", (560, 640)),
        ),
    );
    let mut program = session.connect_from_another_process();
    program.create_window(&mut session, "Terminal", (560, 400), None);
    let terminal = session.window_id("Terminal");
    let pid = program
        .process_id()
        .expect("the program's connection is another process's");
    assert_ne!(pid, std::process::id());

    // As the guest did: the program's window on the left half, and Task
    // Manager opened under the pointer on the right, so both stand in view.
    session.chord(&[keys::LEFT_META], keys::LEFT);
    let display = session.layout()[0];
    session.move_pointer(crate::model::Point {
        x: f64::from(display.x + display.width * 3 / 4),
        y: f64::from(display.y + display.height / 2),
    });
    let before = session.launches().len();
    session.chord(&[keys::LEFT_CTRL, keys::LEFT_SHIFT], keys::ESCAPE);
    let launch = match &session.launches()[before..] {
        [HeadlessLaunch::Started(launch)] if launch.application_id == TASK_MANAGER => {
            launch.clone()
        }
        other => panic!("Ctrl+Shift+Escape did not open Task Manager: {other:?}"),
    };
    let mut task = session.connect_launch(&launch);
    task.create_window(&mut session, "Task Manager", (560, 640), None);
    let task_window = session.window_id("Task Manager");
    let target = middle(session.client_rectangle(terminal));
    assert!(
        !session.client_rectangle(task_window).contains(target),
        "Task Manager stands over the middle of the window the test picks"
    );

    let pick = task.pick_window_process(&mut session);
    assert_eq!(
        task.state.window_process_picks[pick], None,
        "the pick was answered before anything was picked"
    );
    // The desktop's picker is told it is finding a process, so its hint says
    // that and not Take Over's.
    assert_eq!(
        session.standing_picker_purpose(),
        "window_process",
        "Find window's picker was not asked for as one"
    );
    program.forget_events(&mut session);
    task.forget_events(&mut session);
    session.click(target);
    session.roundtrip(&mut task);
    session.roundtrip(&mut program);
    assert_eq!(
        task.state.window_process_picks[pick],
        Some(Ok((pid, start_ticks(pid)))),
        "Find window did not name the process behind the window picked"
    );
    assert!(
        !heard_a_button(&program) && !heard_a_button(&task),
        "the press that picked the window reached a program"
    );

    let second = task.pick_window_process(&mut session);
    session.tap(keys::ESCAPE);
    session.roundtrip(&mut task);
    assert!(
        matches!(&task.state.window_process_picks[second], Some(Err(_))),
        "Escape did not end the pick with nothing named: {:?}",
        task.state.window_process_picks[second]
    );
    session.click(target);
    session.roundtrip(&mut program);
    assert!(
        heard_a_button(&program),
        "a press after the pick ended did not reach the window again"
    );
}
