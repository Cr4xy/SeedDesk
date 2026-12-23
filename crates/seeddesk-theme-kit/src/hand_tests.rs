//! The window in the hand, and the windows it swings.

use std::vec;
use std::vec::Vec;

use seeddesk_theme_sdk::mock::MockHost;
use seeddesk_theme_sdk::{AnonymizedWindowRect, WorldEvent};

use super::*;
use crate::motion::SpringTuning;

const LEFT: u32 = 0x110;

fn window(id: u64, x: f32, y: f32) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect: [x, y, 400.0, 300.0],
        focused: false,
    }
}

fn press(pos: [f32; 2]) -> WorldEvent {
    WorldEvent::PointerButton {
        button: LEFT,
        pressed: true,
        pos,
        timestamp_ms: 0.0,
    }
}

fn release() -> WorldEvent {
    WorldEvent::PointerButton {
        button: LEFT,
        pressed: false,
        pos: [0.0; 2],
        timestamp_ms: 0.0,
    }
}

fn moved(window: AnonymizedWindowRect) -> WorldEvent {
    WorldEvent::WindowMoved {
        window_id: window.id,
        rect: window.rect,
        velocity: [0.0; 2],
        timestamp_ms: 0.0,
    }
}

/// One step of `hand` that finds `windows` after `events`.
fn followed(
    host: &mut MockHost,
    hand: &mut Hand,
    windows: Vec<AnonymizedWindowRect>,
    events: &[WorldEvent],
) -> Option<Carried> {
    host.windows = Some(windows);
    let mut carried = None;
    host.step(events, || carried = hand.follow());
    carried
}

#[test]
fn the_hand_carries_the_window_its_button_went_down_on() {
    let mut host = MockHost::new();
    let mut hand = Hand::new();
    let at = |x| vec![window(1, x, 100.0)];
    assert_eq!(followed(&mut host, &mut hand, at(100.0), &[]), None);
    // Pressed on its title bar, it is not carried until it moves.
    let pressed = [200.0, 115.0];
    assert_eq!(
        followed(&mut host, &mut hand, at(100.0), &[press(pressed)]),
        None
    );
    let first = followed(&mut host, &mut hand, at(130.0), &[moved(at(130.0)[0])]).unwrap();
    assert_eq!((first.window, first.taken, first.let_go), (1, true, false));
    assert_eq!((first.from[0], first.to[0]), (100.0, 130.0));
    assert_eq!(first.grip, [0.25, 0.05]);
    let next = followed(&mut host, &mut hand, at(150.0), &[]).unwrap();
    assert!(!next.taken && next.from[0] == 130.0 && next.to[0] == 150.0);
    // Held still, it is still in the hand.
    let still = followed(&mut host, &mut hand, at(150.0), &[]).unwrap();
    assert_eq!(still.from, still.to);
    let dropped = followed(&mut host, &mut hand, at(150.0), &[release()]).unwrap();
    assert!(dropped.let_go);
    assert_eq!(followed(&mut host, &mut hand, at(150.0), &[]), None);
}

#[test]
fn a_window_moved_with_no_button_held_or_held_elsewhere_is_carried_by_no_hand() {
    let mut host = MockHost::new();
    let mut hand = Hand::new();
    let at = |x| vec![window(1, x, 100.0)];
    followed(&mut host, &mut hand, at(100.0), &[]);
    // Moved from the keyboard.
    for x in [110.0, 120.0, 130.0] {
        assert_eq!(
            followed(&mut host, &mut hand, at(x), &[moved(at(x)[0])]),
            None
        );
    }
    // A press on the bare desk takes up nothing, whatever moves meanwhile.
    followed(&mut host, &mut hand, at(130.0), &[press([1200.0, 900.0])]);
    for x in [140.0, 150.0] {
        assert_eq!(followed(&mut host, &mut hand, at(x), &[]), None);
    }
}

#[test]
fn only_the_topmost_window_under_the_press_can_be_taken_up() {
    let mut host = MockHost::new();
    let mut hand = Hand::new();
    // Window 2 lies over window 1 where they overlap.
    let desk = |one: f32, two: f32| vec![window(1, one, 100.0), window(2, two, 150.0)];
    followed(&mut host, &mut hand, desk(100.0, 300.0), &[]);
    followed(
        &mut host,
        &mut hand,
        desk(100.0, 300.0),
        &[press([350.0, 200.0])],
    );
    // The one beneath moves by other means: nothing is carried.
    assert_eq!(
        followed(&mut host, &mut hand, desk(120.0, 300.0), &[]),
        None
    );
    let carried = followed(&mut host, &mut hand, desk(120.0, 330.0), &[]).unwrap();
    assert_eq!(carried.window, 2);
}

/// Events lost while a window is held may have carried its release: it is let go of, and
/// nothing is carried again until a press is heard.
#[test]
fn lost_events_let_go_of_the_window_in_the_hand() {
    let mut host = MockHost::new();
    let mut hand = Hand::new();
    let at = |x| vec![window(1, x, 100.0)];
    followed(&mut host, &mut hand, at(100.0), &[]);
    followed(&mut host, &mut hand, at(100.0), &[press([300.0, 110.0])]);
    assert!(followed(&mut host, &mut hand, at(120.0), &[]).is_some());
    let lost = WorldEvent::OverflowResync { dropped_count: 3 };
    let dropped = followed(&mut host, &mut hand, at(140.0), &[lost]).unwrap();
    assert!(dropped.let_go);
    for x in [160.0, 180.0] {
        assert_eq!(followed(&mut host, &mut hand, at(x), &[]), None);
    }
    // Taken up again by a press heard afterwards.
    followed(&mut host, &mut hand, at(180.0), &[press([400.0, 110.0])]);
    assert!(followed(&mut host, &mut hand, at(200.0), &[]).is_some());
}

#[test]
fn a_window_resized_or_closed_in_the_hand_is_let_go_of() {
    let mut host = MockHost::new();
    let mut hand = Hand::new();
    followed(&mut host, &mut hand, vec![window(1, 100.0, 100.0)], &[]);
    followed(
        &mut host,
        &mut hand,
        vec![window(1, 100.0, 100.0)],
        &[press([300.0, 110.0])],
    );
    assert!(followed(&mut host, &mut hand, vec![window(1, 120.0, 100.0)], &[]).is_some());
    let mut larger = window(1, 120.0, 100.0);
    larger.rect[2] = 500.0;
    assert_eq!(followed(&mut host, &mut hand, vec![larger], &[]), None);
    assert_eq!(followed(&mut host, &mut hand, Vec::new(), &[]), None);
}

const TUNING: WobbleTuning = WobbleTuning {
    spring: SpringTuning {
        frequency_hz: 3.0,
        damping_ratio: 0.3,
    },
    reach: 24.0,
};

/// One step of `swings`, `dt_ms` after the last, that finds `windows` after
/// `events`. Answers whether any still swings.
fn swung(
    host: &mut MockHost,
    swings: &mut Swings<4>,
    windows: Vec<AnonymizedWindowRect>,
    events: &[WorldEvent],
) -> bool {
    host.windows = Some(windows);
    host.dt_ms = 16.0;
    let mut swinging = false;
    host.step(events, || swinging = swings.step(TUNING, 0.3));
    swinging
}

#[test]
fn only_a_window_dragged_by_the_hand_swings_and_it_comes_to_rest() {
    let mut host = MockHost::new();
    let mut swings = Swings::<4>::new();
    let at = |x| vec![window(1, x, 100.0)];
    assert!(!swung(&mut host, &mut swings, at(100.0), &[]));
    // Moved from the keyboard, it swings not at all.
    for x in [140.0, 180.0, 220.0] {
        assert!(!swung(&mut host, &mut swings, at(x), &[moved(at(x)[0])]));
        assert!(swings.wobble(1).is_none());
    }
    swung(&mut host, &mut swings, at(220.0), &[press([300.0, 110.0])]);
    assert!(swung(&mut host, &mut swings, at(260.0), &[]));
    assert!(swings.wobble(1).is_some());
    assert!(swung(&mut host, &mut swings, at(260.0), &[release()]));
    let mut steps = 0;
    while swung(&mut host, &mut swings, at(260.0), &[]) {
        steps += 1;
        assert!(steps < 1000, "it comes to rest");
    }
    assert!(swings.wobble(1).is_none());
}

#[test]
fn a_swinging_window_moved_by_other_means_or_a_long_gap_stands_flat() {
    let mut host = MockHost::new();
    let mut swings = Swings::<4>::new();
    let at = |x| vec![window(1, x, 100.0)];
    swung(&mut host, &mut swings, at(100.0), &[]);
    swung(&mut host, &mut swings, at(100.0), &[press([300.0, 110.0])]);
    swung(&mut host, &mut swings, at(160.0), &[]);
    swung(&mut host, &mut swings, at(160.0), &[release()]);
    assert!(swings.wobble(1).is_some());
    assert!(
        !swung(&mut host, &mut swings, at(200.0), &[]),
        "moved from the keyboard"
    );

    swung(&mut host, &mut swings, at(200.0), &[press([400.0, 110.0])]);
    assert!(swung(&mut host, &mut swings, at(260.0), &[]));
    host.windows = Some(at(260.0));
    host.dt_ms = 5_000.0;
    let mut swinging = true;
    host.step(&[], || swinging = swings.step(TUNING, 0.3));
    assert!(!swinging, "any swing is over after a long gap");
    assert!(swings.wobble(1).is_none());
}
