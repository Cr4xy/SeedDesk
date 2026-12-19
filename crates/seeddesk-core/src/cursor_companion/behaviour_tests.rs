use super::*;

/// The arrow's shoulder, where the creature sits, from the hotspot.
const SEAT: [f64; 2] = [12.0, 10.0];
/// The right and bottom of the arrow hanging asleep, from the hotspot.
const BEDSIDE: [f64; 2] = [7.0, 24.0];

fn around(pointer: [f64; 2]) -> Surroundings<'static> {
    Surroundings {
        pointer: Point {
            x: pointer[0],
            y: pointer[1],
        },
        seat: Some(SEAT),
        size: 1.0,
        display: Some(Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }),
        pointer_sleep: 0.0,
        bedside: Some(BEDSIDE),
        dizzy: false,
        sparks: &[],
    }
}

fn at(start: Instant, seconds: f64) -> Instant {
    start + Duration::from_secs_f64(seconds)
}

fn play(
    motion: &mut CompanionMotion,
    start: Instant,
    (from, to): (f64, f64),
    rate: f64,
    path: impl Fn(f64) -> [f64; 2],
) {
    let frames = ((to - from) * rate).round() as u32;
    for frame in 1..=frames {
        let t = from + f64::from(frame) / rate;
        motion.advance(&around(path(t)), at(start, t));
    }
}

fn appear(pointer: [f64; 2]) -> (CompanionMotion, Instant) {
    let start = crate::clock::behaviour();
    let mut motion = CompanionMotion::default();
    motion.advance(&around(pointer), start);
    (motion, start)
}

#[test]
fn a_pointer_carried_away_is_chased_and_arrived_beside() {
    let (mut motion, start) = appear([400.0, 400.0]);
    assert_eq!(motion.at, [383.0, 434.0]);
    play(&mut motion, start, (0.0, 0.5), 144.0, |t| {
        [400.0 + 400.0 * t, 400.0]
    });
    assert_eq!(motion.mode, Mode::Chase);
    assert!(!motion.facing_left);
    assert!(motion.moving());
    play(&mut motion, start, (0.5, 3.0), 144.0, |_| [600.0, 400.0]);
    assert!(matches!(motion.mode, Mode::Curious | Mode::Idle));
    assert!((motion.at[0] - 583.0).abs() < 6.0 && (motion.at[1] - 434.0).abs() < 6.0);
    assert!(!motion.moving());
}

#[test]
fn the_same_path_plays_the_same_way_at_any_frame_rate() {
    let path = |t: f64| [300.0 + 250.0 * t.min(1.2), 300.0 + 60.0 * t.min(1.2)];
    let mut ends = Vec::new();
    for rate in [60.0, 144.0, 240.0] {
        let (mut motion, start) = appear(path(0.0));
        play(&mut motion, start, (0.0, 2.0), rate, path);
        ends.push((motion.at, motion.mode));
    }
    for (end, mode) in &ends[1..] {
        assert_eq!(*mode, ends[0].1);
        assert!((end[0] - ends[0].0[0]).abs() < 0.05 && (end[1] - ends[0].0[1]).abs() < 0.05);
    }
}

#[test]
fn a_resting_pointer_is_hopped_onto_and_sat_on() {
    let (mut motion, start) = appear([500.0, 300.0]);
    play(&mut motion, start, (0.0, 6.0), 60.0, |_| [500.0, 300.0]);
    assert_eq!(motion.mode, Mode::Sit);
    assert_eq!(motion.at, [512.0, 310.0]);
    assert!(motion.take_landing());
    assert!(!motion.take_landing());
    let seen = motion.appearance().unwrap();
    assert!(seen.side);
    assert_eq!(seen.at, [512.0, 310.0]);
}

#[test]
fn a_pointer_without_a_seat_is_never_sat_on() {
    let start = crate::clock::behaviour();
    let mut motion = CompanionMotion::default();
    let still = Surroundings {
        seat: None,
        ..around([500.0, 300.0])
    };
    for frame in 0..600 {
        motion.advance(&still, at(start, f64::from(frame) / 60.0));
    }
    assert!(!motion.sitting());
}

fn seated() -> (CompanionMotion, Instant) {
    let (mut motion, start) = appear([500.0, 300.0]);
    play(&mut motion, start, (0.0, 6.0), 60.0, |_| [500.0, 300.0]);
    assert!(motion.sitting());
    (motion, start)
}

/// A pointer carried slowly is ridden for as long as it stays slow, leaning
/// with the motion, and one jerk of the hand does not unseat the creature.
#[test]
fn a_slowly_carried_pointer_is_ridden_for_as_long_as_it_stays_slow() {
    let (mut motion, start) = seated();
    // Four seconds at a careful pace, with one frame jerked ahead.
    let path = |t: f64| {
        let jerk = if t >= 7.0 { 5.0 } else { 0.0 };
        [500.0 + 150.0 * (t - 6.0) + jerk, 300.0 + 30.0 * (t - 6.0)]
    };
    play(&mut motion, start, (6.0, 10.0), 60.0, path);
    assert!(motion.sitting(), "{:?}", motion.mode);
    let lean = motion.appearance().unwrap().look.turn;
    assert_ne!(lean, Look::sit().turn, "riding leans with the motion");
    assert_eq!(motion.at, [512.0 + 605.0, 310.0 + 120.0]);
}

/// A pointer moved a little faster is stepped down from in a clean hop, and
/// chased, never tumbled from.
#[test]
fn a_pointer_moved_a_little_faster_is_stepped_down_from() {
    let (mut motion, start) = seated();
    play(&mut motion, start, (6.0, 6.08), 120.0, |t| {
        [500.0 + 350.0 * (t - 6.0), 300.0]
    });
    assert!(motion.sitting(), "a moment of it is ridden");
    play(&mut motion, start, (6.08, 7.0), 120.0, |t| {
        [500.0 + 350.0 * (t - 6.0), 300.0]
    });
    assert!(
        matches!(motion.mode, Mode::HopOff | Mode::HopLand | Mode::Chase),
        "{:?}",
        motion.mode
    );
    play(&mut motion, start, (7.0, 7.4), 120.0, |_| [850.0, 300.0]);
    assert!(!matches!(motion.mode, Mode::Fall | Mode::Crash));
}

#[test]
fn a_flicked_pointer_throws_the_creature_off() {
    let (mut motion, start) = seated();
    play(&mut motion, start, (6.0, 6.25), 144.0, |t| {
        [500.0 + 1400.0 * (t - 6.0), 300.0 - 400.0 * (t - 6.0)]
    });
    assert_eq!(motion.mode, Mode::Fall);
    assert_eq!(motion.flung, 1.0);
    play(&mut motion, start, (6.25, 7.0), 144.0, |_| [850.0, 200.0]);
    assert_eq!(motion.mode, Mode::Crash);
    let seen = motion.appearance().unwrap();
    assert!(seen
        .decorations
        .iter()
        .any(|decoration| matches!(decoration, Decoration::Star(_))));
    play(&mut motion, start, (7.0, 9.6), 144.0, |_| [850.0, 200.0]);
    assert!(!matches!(motion.mode, Mode::Fall | Mode::Crash));
}

#[test]
fn a_long_rest_puts_it_to_sleep_and_a_motion_wakes_it() {
    let start = crate::clock::behaviour();
    let mut motion = CompanionMotion::default();
    let still = Surroundings {
        seat: None,
        ..around([500.0, 300.0])
    };
    let mut t = 0.0;
    while t < DOZE_AFTER + 3.0 {
        motion.advance(&still, at(start, t));
        t += 0.1;
    }
    assert_eq!(motion.mode, Mode::Asleep);
    let seen = motion.appearance().unwrap();
    assert!(seen
        .decorations
        .iter()
        .any(|decoration| matches!(decoration, Decoration::Sleep(..))));
    assert!(!motion.moving());
    let clock = motion.clock.unwrap();
    let next = motion.next_calm_step().unwrap();
    assert!(next > clock && next <= clock + Duration::from_secs_f64(1.0 / CALM_STEPS_PER_SECOND));
    let woken = Surroundings {
        seat: None,
        ..around([520.0, 300.0])
    };
    motion.advance(&woken, at(start, t + 0.05));
    assert_eq!(motion.mode, Mode::Startle);
}

fn nodding(asleep_from: f64, t: f64) -> f64 {
    ((t - asleep_from) / 4.0).clamp(0.0, 1.0)
}

fn doze_off(
    motion: &mut CompanionMotion,
    start: Instant,
    pointer: [f64; 2],
    asleep_from: f64,
    (from, to): (f64, f64),
    modes: &mut Vec<Mode>,
) {
    let frames = ((to - from) * 60.0).round() as u32;
    for frame in 1..=frames {
        let t = from + f64::from(frame) / 60.0;
        let around = Surroundings {
            pointer_sleep: nodding(asleep_from, t),
            ..around(pointer)
        };
        motion.advance(&around, at(start, t));
        if modes.last() != Some(&motion.mode) {
            modes.push(motion.mode);
        }
    }
}

#[test]
fn on_a_pointer_falling_asleep_it_slides_down_is_glad_and_sleeps_beside_it() {
    let (mut motion, start) = seated();
    let pointer = [500.0, 300.0];
    let mut modes = vec![motion.mode];
    doze_off(&mut motion, start, pointer, 6.5, (6.0, 12.0), &mut modes);
    assert_eq!(
        modes,
        [
            Mode::Sit,
            Mode::Slide,
            Mode::Glad,
            Mode::LieDown,
            Mode::Snooze
        ]
    );
    assert!(motion.in_bed() && !motion.moving());
    let bed = [500.0 + BEDSIDE[0] + 23.0, 300.0 + BEDSIDE[1]];
    assert!(
        (motion.at[0] - bed[0]).abs() < 1.0 && (motion.at[1] - bed[1]).abs() < 1.0,
        "lies at {:?}, not beside the pointer at {bed:?}",
        motion.at
    );
    let seen = motion.appearance().unwrap();
    assert_eq!(seen.look.turn, Look::lie().turn, "it lies on its side");
    assert!(seen
        .decorations
        .iter()
        .any(|decoration| matches!(decoration, Decoration::Sleep(..))));
    doze_off(&mut motion, start, pointer, 6.5, (12.0, 300.0), &mut modes);
    assert_eq!(motion.mode, Mode::Snooze);
    motion.advance(&around([504.0, 300.0]), at(start, 300.05));
    assert_eq!(motion.mode, Mode::Startle);
    play(&mut motion, start, (300.05, 300.6), 60.0, |t| {
        [504.0 + 200.0 * (t - 300.05), 300.0]
    });
    assert_eq!(motion.mode, Mode::Chase);
}

#[test]
fn standing_beside_a_pointer_falling_asleep_it_walks_over_and_lies_down() {
    let (mut motion, start) = appear([500.0, 300.0]);
    let mut modes = vec![motion.mode];
    let still = Surroundings {
        seat: None,
        ..around([500.0, 300.0])
    };
    motion.advance(&still, at(start, 1.0));
    let frames = 6 * 60;
    for frame in 1..=frames {
        let t = 1.0 + f64::from(frame) / 60.0;
        let around = Surroundings {
            pointer_sleep: nodding(1.0, t),
            ..still
        };
        motion.advance(&around, at(start, t));
        if modes.last() != Some(&motion.mode) {
            modes.push(motion.mode);
        }
    }
    assert_eq!(
        modes,
        [Mode::Idle, Mode::Chase, Mode::LieDown, Mode::Snooze],
        "it went from the pointer's left to its bed"
    );
    assert!((motion.at[0] - (500.0 + BEDSIDE[0] + 23.0)).abs() < 1.0);
    motion.advance(&around([510.0, 300.0]), at(start, 7.1));
    assert_eq!(motion.mode, Mode::Startle);
}

#[test]
fn it_falls_asleep_with_a_pointer_it_cannot_lie_beside() {
    let (mut motion, start) = appear([500.0, 300.0]);
    let sleeping = Surroundings {
        seat: None,
        pointer_sleep: 1.0,
        bedside: None,
        ..around([500.0, 300.0])
    };
    for frame in 1..=240 {
        motion.advance(&sleeping, at(start, f64::from(frame) / 60.0));
    }
    assert_eq!(motion.mode, Mode::Asleep);
}

#[test]
fn it_staggers_with_a_dizzy_pointer_and_pounces_on_sparks() {
    let (mut motion, start) = appear([500.0, 300.0]);
    let dizzy = Surroundings {
        dizzy: true,
        ..around([500.0, 300.0])
    };
    motion.advance(&dizzy, at(start, 0.1));
    assert_eq!(motion.mode, Mode::Dizzy);
    let seen = motion.appearance().unwrap();
    assert!(seen
        .decorations
        .iter()
        .any(|decoration| matches!(decoration, Decoration::Star(_))));
    play(&mut motion, start, (0.1, 2.0), 60.0, |_| [500.0, 300.0]);
    let sparks = [[470.0, 400.0]];
    let sparkling = Surroundings {
        sparks: &sparks,
        ..around([500.0, 300.0])
    };
    motion.advance(&sparkling, at(start, 2.05));
    assert_eq!(motion.mode, Mode::Pounce);
}
