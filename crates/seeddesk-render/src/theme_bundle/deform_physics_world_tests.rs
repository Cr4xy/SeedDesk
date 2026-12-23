//! Sailcloth's and Concertina's world modules: how they bend the window the person carries, when
//! they leave it flat, that both sleep whenever nothing swings, and that each is an ordinary
//! theme's module in every respect.

use seeddesk_appearance::appearance::theme::{named, AssetDecodeBudgets};
use seeddesk_scene::RectF;
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::lattice::MAX_WINDOW_LATTICE_FUEL;
use crate::sandbox::{
    AnonymizedWindowRect, EvaluatedWindowLattice, HostProtectedZones, SandboxPlanePolicy,
    WindowLatticeMode, WindowLatticeOutcome, WindowLatticeRequest, WorldEvent, WorldPolicy,
    WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState,
};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

const THEMES: [&str; 2] = ["sailcloth", "concertina"];
const DISPLAY: [f32; 4] = [0.0, 0.0, 1920.0, 1080.0];
/// A step at 144 Hz.
const FRAME_MS: f64 = 1_000.0 / 144.0;
/// How long the host goes on bending a window that was let go of.
const HOST_BENDS_ON_MS: f64 = 2_500.0;
/// The primary button, as the broker numbers it.
const BUTTON: u32 = 0x110;
const GRID: [u32; 2] = [9, 9];

/// The window that is carried in most tests.
const CARRIED: u64 = 7;
const WALL: u64 = 8;

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig::default()).unwrap()
}

fn cpu() -> SceneRenderer {
    let config = SceneRendererConfig {
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    };
    SceneRenderer::with_tier(RenderTier::Cpu, config).unwrap()
}

fn built_in(name: &str) -> WorldVmFactory {
    let prepared = prepare_shipped_bundle(name, &worker(), &mut cpu()).unwrap();
    assert!(prepared.module.is_none(), "{name}");
    prepared.world_module.expect("the module is a world")
}

/// The same files as an external asset repository's theme, approved by its digest.
fn external(name: &str) -> WorldVmFactory {
    let compiled = shipped_theme_wasm(name).unwrap();
    let mut theme = named(name).unwrap();
    let wasm = theme
        .bundle
        .as_mut()
        .and_then(|bundle| bundle.wasm.as_mut())
        .unwrap();
    wasm.sha256 = compiled.sha256.to_owned();
    wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted: true,
    };
    let source = shipped_bundle_source(name).unwrap();
    let prepared =
        ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu()).unwrap();
    assert_eq!(prepared.trust, trust);
    prepared.world_module.expect("the module is a world")
}

const NORMAL: WorldPolicy = WorldPolicy {
    accessibility: AccessibilityOverrides {
        high_contrast: false,
        reduce_motion: false,
        screen_effects_off: false,
    },
    plane_policy: SandboxPlanePolicy::Normal,
    pointer_withheld: false,
    allow_window_geometry: true,
    host_card_shown: false,
    audio_enabled: false,
    activation: crate::sandbox::WorldActivationPolicy {
        pause_when_screen_effects_off: false,
        pause_when_reduce_motion: false,
        pause_when_high_contrast: true,
    },
    allow_window_deform: true,
    allow_link_controls: false,
};

/// Everything under which no window may bend, and whether the world runs meanwhile.
fn lockdowns() -> [(&'static str, WorldPolicy); 6] {
    let with = |change: fn(&mut WorldPolicy)| {
        let mut policy = NORMAL;
        change(&mut policy);
        policy
    };
    [
        (
            "Reduce motion",
            with(|policy| policy.accessibility.reduce_motion = true),
        ),
        (
            "High contrast",
            with(|policy| policy.accessibility.high_contrast = true),
        ),
        (
            "screen effects off",
            with(|policy| policy.accessibility.screen_effects_off = true),
        ),
        (
            "an exclusive plane",
            with(|policy| policy.plane_policy = SandboxPlanePolicy::ExclusiveLock),
        ),
        (
            "a withheld pointer",
            with(|policy| policy.pointer_withheld = true),
        ),
        ("a host card", with(|policy| policy.host_card_shown = true)),
    ]
}

fn window(id: u64, rect: [f32; 4]) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect,
        focused: id == CARRIED,
    }
}

/// A running world, fed as the broker feeds it, on a clock of the test's own.
struct Desk {
    runner: WorldVmRunner,
    now: f64,
    windows: Vec<AnonymizedWindowRect>,
    pointer: [f32; 2],
}

impl Desk {
    fn new(factory: WorldVmFactory, windows: &[AnonymizedWindowRect]) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(NORMAL);
        runner.install(Some(factory));
        runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: 1,
            bounds: DISPLAY,
            scale: 1.0,
        });
        runner.set_window_rects(windows);
        let mut desk = Self {
            runner,
            now: 1_000.0,
            windows: windows.to_vec(),
            pointer: [0.0; 2],
        };
        desk.tick(0.0);
        desk
    }

    /// Steps the world `ms` later.
    fn tick(&mut self, ms: f64) {
        self.now += ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    fn rect(&self, id: u64) -> [f32; 4] {
        self.windows.iter().find(|w| w.id == id).unwrap().rect
    }

    /// Presses the button on window `id`, at `grip` of its width and 12 pixels below its top.
    fn press(&mut self, id: u64, grip: f32) {
        let [x, y, width, _] = self.rect(id);
        self.pointer = [x + grip * width, y + 12.0];
        self.button(true);
        self.tick(FRAME_MS);
    }

    fn button(&mut self, pressed: bool) {
        self.runner.push_event(WorldEvent::PointerButton {
            button: BUTTON,
            pressed,
            pos: self.pointer,
            timestamp_ms: self.now,
        });
    }

    fn release(&mut self) {
        self.button(false);
        self.tick(FRAME_MS);
    }

    /// Tells that every window in `moved` stands elsewhere, all at one moment.
    fn tell(&mut self, moved: &[(u64, [f32; 4])]) {
        for &(id, rect) in moved {
            self.windows.iter_mut().find(|w| w.id == id).unwrap().rect = rect;
            self.runner.push_event(WorldEvent::WindowMoved {
                window_id: id,
                rect,
                velocity: [0.0; 2],
                timestamp_ms: self.now,
            });
        }
        self.runner.set_window_rects(&self.windows);
    }

    /// Moves the pointer and window `id` with it, without a step.
    fn carry(&mut self, id: u64, [dx, dy]: [f32; 2]) {
        self.pointer = [self.pointer[0] + dx, self.pointer[1] + dy];
        self.runner.push_event(WorldEvent::PointerMoved {
            pos: self.pointer,
            vel: [0.0; 2],
            timestamp_ms: self.now,
        });
        let [x, y, width, height] = self.rect(id);
        self.tell(&[(id, [x + dx, y + dy, width, height])]);
    }

    /// Moves the pointer and the carried window with it, in one step.
    fn drag(&mut self, by: [f32; 2]) {
        self.carry(CARRIED, by);
        self.tick(FRAME_MS);
    }

    fn request(&self, id: u64) -> WindowLatticeRequest {
        let [_, _, width, height] = self.rect(id);
        WindowLatticeRequest {
            window_id_hash: u32::try_from(id).unwrap(),
            mode: WindowLatticeMode::Drag,
            progress: 0.5,
            width,
            height,
            cols: GRID[0],
            rows: GRID[1],
            toward: None,
        }
    }

    fn ask(&self, request: WindowLatticeRequest) -> Option<EvaluatedWindowLattice> {
        let outcome = self.runner.eval_window_lattice(request);
        assert_eq!(self.runner.quarantine_reason(), None);
        assert!(outcome.fuel_used() <= MAX_WINDOW_LATTICE_FUEL / 2);
        match outcome {
            WindowLatticeOutcome::Evaluated(lattice) => {
                assert!(!lattice.smooth, "creases and masses lie on the grid");
                assert!(lattice
                    .offsets
                    .iter()
                    .flatten()
                    .chain(&lattice.shade)
                    .all(|value| value.is_finite()));
                Some(lattice)
            }
            WindowLatticeOutcome::Declined { .. } => None,
            WindowLatticeOutcome::Busy => panic!("the world is not running"),
        }
    }

    fn bent(&self) -> Option<EvaluatedWindowLattice> {
        self.ask(self.request(CARRIED))
    }

    /// Runs every frame the world asks for, and answers how long it took.
    fn settle(&mut self, frame_ms: f64) -> f64 {
        let began = self.now;
        while self.wake() != WorldWakeState::Idle {
            assert_eq!(self.wake(), WorldWakeState::Immediate);
            self.tick(frame_ms);
            assert!(self.now - began < 10_000.0, "it never comes to rest");
        }
        self.now - began
    }

    /// Asserts that nothing swings and that time alone runs no module code.
    fn assert_asleep(&mut self, why: &str) {
        assert_eq!(self.wake(), WorldWakeState::Idle, "{why}");
        assert_eq!(self.bent(), None, "{why}");
        let steps = self.runner.call_counts().steps;
        for _ in 0..5 {
            self.tick(FRAME_MS);
        }
        assert_eq!(self.runner.call_counts().steps, steps, "{why}");
    }
}

fn offset(lattice: &EvaluatedWindowLattice, col: usize, row: usize) -> [f32; 2] {
    lattice.offsets[row * lattice.cols as usize + col]
}

fn farthest(lattice: &EvaluatedWindowLattice) -> f32 {
    let lengths = lattice.offsets.iter().map(|[x, y]| x.hypot(*y));
    lengths.fold(0.0, f32::max)
}

/// A desk with a sheet of sailcloth and another window beside it.
fn sail(factory: WorldVmFactory) -> Desk {
    let windows = [
        window(WALL, [1_200.0, 500.0, 500.0, 400.0]),
        window(CARRIED, [200.0, 200.0, 800.0, 600.0]),
    ];
    Desk::new(factory, &windows)
}

#[test]
fn a_dragged_sail_trails_behind_the_hand_and_swings_to_rest() {
    let mut rests = Vec::new();
    for hz in [60.0, 144.0, 240.0] {
        let frame = 1_000.0 / hz;
        let mut desk = sail(built_in("sailcloth"));
        desk.assert_asleep("before any drag");
        desk.press(CARRIED, 0.55);
        desk.assert_asleep("pressed, not moved");
        let mut last = None;
        // 1,400 pixels a second at every refresh rate.
        for _ in 0..(hz as usize / 6) {
            desk.carry(CARRIED, [1_400.0 / hz as f32, 0.0]);
            desk.tick(frame);
            assert_eq!(desk.wake(), WorldWakeState::Immediate);
            last = desk.bent();
        }
        let sheet = last.expect("the sail bends from the first move on");
        // The hand holds its cell still, title bar and all.
        for (col, row) in [(4, 0), (5, 0), (4, 1), (5, 1)] {
            assert_eq!(offset(&sheet, col, row), [0.0; 2]);
        }
        // The far hem hangs behind, the farther down the more.
        let (near, far) = (offset(&sheet, 4, 3)[0], offset(&sheet, 4, 8)[0]);
        assert!(far < near && near < -1.0 && far < -8.0, "{near}, {far}");
        assert!(farthest(&sheet) <= 112.0);
        // Folds show, as light and as shadow.
        let deepest = |sign: f32| sheet.shade.iter().map(|s| s * sign).fold(0.0, f32::max);
        assert!(deepest(1.0) > 0.01 && deepest(-1.0) > 0.01);
        assert!(sheet.shade.iter().all(|shade| shade.abs() <= 0.2));

        // Let go of, the host asks on at no intensity: it swings on, then lies exactly flat.
        desk.release();
        let resting = WindowLatticeRequest {
            progress: 0.0,
            ..desk.request(CARRIED)
        };
        let after = desk.ask(resting).expect("it swings on");
        assert!(farthest(&after) > 1.0);
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        let rest = desk.settle(frame);
        assert!(
            (100.0..HOST_BENDS_ON_MS).contains(&rest),
            "{rest} ms at {hz}"
        );
        desk.assert_asleep("at rest");
        rests.push(rest);
    }
    // Alike at every refresh rate, to within a few frames of the slowest.
    let longest = rests.iter().copied().fold(f64::MIN, f64::max);
    let shortest = rests.iter().copied().fold(f64::MAX, f64::min);
    assert!(longest - shortest < 150.0, "{rests:?}");
}

#[test]
fn a_sail_held_still_sleeps_in_the_hand_and_wakes_with_it() {
    let mut desk = sail(built_in("sailcloth"));
    desk.press(CARRIED, 0.3);
    for _ in 0..3 {
        desk.drag([20.0, 8.0]);
        assert!(desk.bent().is_some());
        desk.settle(FRAME_MS);
        desk.assert_asleep("held still");
        // However long it was held, the next move finds it hanging still.
        desk.now += 60_000.0;
    }
    // Taken up again while it still swings, all below the hand goes on from where it hangs, much
    // as in one that was left to swing.
    let [grabbed, left] = [true, false].map(|again| {
        let mut desk = sail(built_in("sailcloth"));
        desk.press(CARRIED, 0.3);
        for _ in 0..12 {
            desk.drag([12.0, 0.0]);
        }
        desk.release();
        if again {
            desk.press(CARRIED, 0.3);
            desk.drag([0.0, 1.0]);
        } else {
            desk.tick(FRAME_MS);
            desk.tick(FRAME_MS);
        }
        desk.bent().unwrap()
    });
    assert!(farthest(&left) > 20.0);
    assert_eq!(offset(&grabbed, 2, 0), [0.0; 2], "held anew");
    for (one, other) in grabbed.offsets.iter().zip(&left.offsets).skip(4 * 9) {
        let apart = (one[0] - other[0]).hypot(one[1] - other[1]);
        assert!(apart < farthest(&left) / 4.0, "{one:?}, {other:?}");
    }

    // Time that stands still, or a stall, brings nothing wild.
    for _ in 0..8 {
        desk.carry(CARRIED, [30.0, -20.0]);
        desk.tick(0.0);
        assert!(farthest(&desk.bent().unwrap()) <= 112.0);
    }
    desk.carry(CARRIED, [5.0, 0.0]);
    desk.tick(-40.0);
    assert!(farthest(&desk.bent().unwrap()) <= 112.0);
    desk.now += 40.0;
    desk.tick(10_000.0);
    desk.assert_asleep("after a long gap");
}

#[test]
fn only_the_window_in_the_hand_bends_and_only_while_dragged() {
    let mut desk = sail(built_in("sailcloth"));
    // Moved by other means than the hand.
    desk.tell(&[(CARRIED, [240.0, 230.0, 800.0, 600.0])]);
    desk.tick(FRAME_MS);
    desk.assert_asleep("moved without a hand");
    // Pressed beside every window.
    desk.pointer = [10.0, 10.0];
    desk.button(true);
    desk.tick(FRAME_MS);
    desk.drag([25.0, 0.0]);
    desk.assert_asleep("pressed on the desk");
    desk.release();

    // Two windows that move at one moment, told of in either order.
    for held_first in [true, false] {
        desk.press(CARRIED, 0.5);
        for _ in 0..6 {
            let mut both = [CARRIED, WALL].map(|id| {
                let [x, y, width, height] = desk.rect(id);
                (id, [x + 10.0, y, width, height])
            });
            if !held_first {
                both.reverse();
            }
            desk.pointer[0] += 10.0;
            desk.tell(&both);
            desk.tick(FRAME_MS);
        }
        assert!(desk.bent().is_some());
        assert_eq!(desk.ask(desk.request(WALL)), None);
        for mode in WindowLatticeMode::ALL {
            let request = WindowLatticeRequest {
                mode,
                ..desk.request(CARRIED)
            };
            assert_eq!(
                desk.ask(request).is_some(),
                mode == WindowLatticeMode::Drag,
                "{mode:?}"
            );
        }
        desk.release();
        desk.settle(FRAME_MS);
    }

    // A window that changes its size settles at its new place at once, and one that came out of
    // its maximised size under the pointer is carried on from there.
    desk.press(CARRIED, 0.9);
    desk.drag([14.0, 0.0]);
    assert!(desk.bent().is_some());
    let [x, y] = desk.pointer;
    desk.tell(&[(CARRIED, [x - 150.0, y - 12.0, 300.0, 200.0])]);
    desk.tick(FRAME_MS);
    desk.assert_asleep("resized");
    desk.drag([14.0, 0.0]);
    let sheet = desk.bent().expect("carried on in its new size");
    assert_eq!(offset(&sheet, 4, 0), [0.0; 2], "held in its middle now");
    desk.release();
    // Snapped elsewhere after it was let go of.
    desk.tell(&[(CARRIED, [0.0, 0.0, 300.0, 200.0])]);
    desk.tick(FRAME_MS);
    desk.assert_asleep("snapped");

    // Closed in the hand.
    desk.press(CARRIED, 0.5);
    desk.drag([14.0, 0.0]);
    let request = desk.request(CARRIED);
    desk.windows.retain(|window| window.id != CARRIED);
    desk.runner.push_event(WorldEvent::WindowClosed {
        window_id: CARRIED,
        timestamp_ms: desk.now,
    });
    desk.runner.set_window_rects(&desk.windows);
    desk.tick(FRAME_MS);
    assert_eq!(desk.ask(request), None);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
}

/// A window in front of the others that is not the focused one.
const FRONT: u64 = 9;

#[test]
fn a_window_behind_the_pressed_one_or_come_under_the_hand_later_stays_flat() {
    for name in THEMES {
        let factory = built_in(name);
        let front = [250.0, 260.0, 300.0, 300.0];
        let covered = || {
            let mut windows = bellows(factory.clone(), true, 10.0).windows;
            windows.push(window(FRONT, front));
            Desk::new(factory.clone(), &windows)
        };
        // The hand holds still or marks text in the front window while the one behind it moves by
        // itself, against the wall as well.
        let mut desk = covered();
        desk.press(FRONT, 0.5);
        for _ in 0..3 {
            desk.drag([20.0, 0.0]);
            desk.assert_asleep(&format!("{name} behind a still window"));
        }
        desk.release();

        // The front window is resized by its edge meanwhile, and its size then stays.
        let mut desk = covered();
        desk.press(FRONT, 0.99);
        for step in 1..=3 {
            let wider = step.min(2) as f32 * 15.0;
            let [x, y, width, height] = front;
            desk.tell(&[(FRONT, [x, y, width + wider, height])]);
            desk.drag([15.0, 0.0]);
            desk.assert_asleep(&format!("{name} behind a resized window"));
        }
        desk.release();

        // Pressed on the bare desk, before a window came to lie there and moved on.
        let mut desk = bellows(factory.clone(), true, 200.0);
        let [x, y, ..] = desk.rect(CARRIED);
        desk.pointer = [x - 30.0, y + 50.0];
        desk.button(true);
        desk.tick(FRAME_MS);
        let away = desk.pointer;
        desk.drag([-60.0, 0.0]);
        desk.pointer = away;
        for _ in 0..3 {
            desk.drag([100.0, 0.0]);
            desk.assert_asleep(&format!("{name} after a press on the desk"));
        }
        desk.release();
        // The next press takes it up as ever.
        desk.tell(&[(CARRIED, [90.0, 250.0, 800.0, 600.0])]);
        desk.tick(FRAME_MS);
        desk.press(CARRIED, 0.15);
        desk.drag([40.0, 0.0]);
        assert!(desk.bent().is_some(), "{name}");
    }
}

#[test]
fn the_topmost_window_is_taken_up_and_a_lost_release_does_not_keep_the_last_one() {
    let mut windows = sail(built_in("sailcloth")).windows;
    windows.push(window(FRONT, [250.0, 260.0, 300.0, 300.0]));
    let mut desk = Desk::new(built_in("sailcloth"), &windows);
    // The focused window behind it moves at the same moment.
    desk.press(FRONT, 0.5);
    for _ in 0..4 {
        let both = [CARRIED, FRONT].map(|id| {
            let [x, y, width, height] = desk.rect(id);
            (id, [x + 10.0, y, width, height])
        });
        desk.pointer[0] += 10.0;
        desk.tell(&both);
        desk.tick(FRAME_MS);
    }
    assert!(desk.ask(desk.request(FRONT)).is_some());
    assert_eq!(desk.bent(), None);

    // The release was lost: the same button goes down again on another window.
    desk.press(WALL, 0.5);
    for _ in 0..4 {
        desk.carry(WALL, [10.0, 0.0]);
        desk.tick(FRAME_MS);
    }
    assert!(desk.ask(desk.request(WALL)).is_some());
    assert_eq!(desk.ask(desk.request(FRONT)), None);
    desk.release();
    desk.settle(FRAME_MS);
    desk.assert_asleep("at rest");

    // Pressed before the world saw any window: the first ones it sees tell what lay there.
    for id in [FRONT, CARRIED] {
        desk.runner.install(Some(built_in("sailcloth")));
        desk.press(id, 0.99);
        desk.carry(id, [10.0, 0.0]);
        desk.tick(FRAME_MS);
        for other in [FRONT, CARRIED] {
            let bends = desk.ask(desk.request(other)).is_some();
            assert_eq!(bends, other == id, "{other} with {id} in the hand");
        }
    }
}

/// The bellows, 800 pixels wide, `gap` pixels to the left of a wall or to the right of one.
fn bellows(factory: WorldVmFactory, wall_on_right: bool, gap: f32) -> Desk {
    let wall = [900.0, 300.0, 200.0, 500.0];
    let x = if wall_on_right {
        wall[0] - gap - 800.0
    } else {
        wall[0] + wall[2] + gap
    };
    let windows = [
        window(WALL, wall),
        window(CARRIED, [x, 250.0, 800.0, 600.0]),
    ];
    Desk::new(factory, &windows)
}

#[test]
fn a_window_pressed_against_a_neighbour_folds_from_the_edge_that_touches() {
    for (wall_on_right, toward) in [(true, 1.0), (false, -1.0)] {
        let why = if wall_on_right { "right" } else { "left" };
        let mut desk = bellows(built_in("concertina"), wall_on_right, 10.0);
        // Far from the wall, so that the folds close as far as they ever do.
        let far = if wall_on_right { 0.15 } else { 0.85 };
        desk.press(CARRIED, far);
        desk.assert_asleep(why);
        desk.drag([toward * 5.0, 0.0]);
        desk.assert_asleep(why);
        // Columns counted from the edge that touches.
        let col = |from_edge: usize| {
            if wall_on_right {
                8 - from_edge
            } else {
                from_edge
            }
        };
        let mut depth = -5.0;
        let mut pressed = Vec::new();
        for _ in 0..7 {
            desk.drag([toward * 20.0, 0.0]);
            depth += 20.0;
            assert_eq!(desk.wake(), WorldWakeState::Idle, "{why}");
            let folds = desk.bent().unwrap_or_else(|| panic!("{why} at {depth}"));
            // The edge stays at the wall, all along it.
            for row in [0, 4, 8] {
                let [x, y] = offset(&folds, col(0), row);
                assert!((x + toward * depth).abs() < 0.01, "{why} at {depth}: {x}");
                assert_eq!(y, 0.0);
            }
            // Each crease no farther than the one before, and the farther half is not reached.
            let along: Vec<_> = (0..9)
                .map(|place| -toward * offset(&folds, col(place), 4)[0])
                .collect();
            assert!(along.windows(2).all(|pair| pair[0] >= pair[1]), "{along:?}");
            assert_eq!(along[4..], [0.0; 5], "{why} at {depth}");
            assert_eq!(folds.shade[4 * 9 + col(4)], 0.0);
            // The first ridge lifts at the top and at the bottom, and is lighter than the folds.
            let (top, bottom) = (offset(&folds, col(1), 0)[1], offset(&folds, col(1), 8)[1]);
            assert!(top < 0.0 && bottom == -top, "{top}, {bottom}");
            assert!(folds.shade[col(1)] < 0.0 && folds.shade[col(0)] > 0.0);
            pressed.push(folds);
        }
        // Held still, it costs nothing and stays as it is.
        let steps = desk.runner.call_counts().steps;
        desk.tick(FRAME_MS);
        assert_eq!(desk.runner.call_counts().steps, steps);
        assert_eq!(desk.bent().unwrap().offsets, pressed[6].offsets);
        // Drawn back, it opens the way it closed.
        for folds in pressed.iter().rev().skip(1) {
            desk.drag([-toward * 20.0, 0.0]);
            assert_eq!(desk.bent().unwrap().offsets, folds.offsets, "{why}");
        }
        desk.drag([-toward * 20.0, 0.0]);
        desk.assert_asleep(why);

        // Let go of, it stands flat at once, and pressed again where it stands it stays so.
        desk.drag([toward * 60.0, 0.0]);
        assert!(desk.bent().is_some());
        desk.release();
        desk.assert_asleep(why);
        desk.press(CARRIED, far);
        desk.drag([toward * 5.0, 0.0]);
        desk.assert_asleep(why);
    }
}

#[test]
fn bellows_slip_free_past_their_travel_and_must_come_upon_the_wall_anew() {
    let mut desk = bellows(built_in("concertina"), true, 10.0);
    desk.press(CARRIED, 0.15);
    desk.drag([160.0, 0.0]);
    let full = farthest(&desk.bent().unwrap());
    desk.drag([48.0, 0.0]);
    let slipping = farthest(&desk.bent().unwrap());
    assert!(slipping < full && slipping > 1.0, "{full}, {slipping}");
    desk.drag([60.0, 0.0]);
    desk.assert_asleep("slipped free");
    desk.drag([-100.0, 0.0]);
    desk.assert_asleep("drawn back inside");
    desk.drag([-170.0, 0.0]);
    desk.drag([50.0, 0.0]);
    assert!(desk.bent().is_some(), "upon the wall again");

    // Held too near the edge that touches, there is nothing to fold.
    let mut desk = bellows(built_in("concertina"), true, 10.0);
    desk.press(CARRIED, 0.9);
    desk.drag([50.0, 0.0]);
    desk.assert_asleep("held at the edge");
}

#[test]
fn bellows_fold_only_against_a_still_wall_met_from_outside() {
    let concertina = built_in("concertina");
    // Overlapping from the start.
    let mut desk = bellows(concertina.clone(), true, -40.0);
    desk.press(CARRIED, 0.5);
    for by in [[10.0, 0.0], [-20.0, 0.0], [0.0, 30.0], [15.0, 15.0]] {
        desk.drag(by);
        desk.assert_asleep("overlapping");
    }

    // Lowered onto the wall from above, and past its corner on a slant: the edge was above the
    // wall when it passed the wall's side.
    for (start, by) in [
        ([150.0, -400.0], vec![[0.0, 160.0]]),
        ([50.0, -400.0], vec![[100.0, 160.0]]),
    ] {
        let mut desk = bellows(concertina.clone(), true, 0.0);
        let rect = [start[0], start[1], 800.0, 600.0];
        desk.tell(&[(CARRIED, rect)]);
        desk.tick(FRAME_MS);
        desk.press(CARRIED, 0.5);
        for by in by {
            desk.drag(by);
        }
        let [_, y, _, height] = desk.rect(CARRIED);
        assert!(y + height > 300.0, "it lies beside the wall now");
        desk.assert_asleep("never came upon the wall");
    }

    // In one leap the wall is met all the same.
    let mut desk = bellows(concertina.clone(), true, 200.0);
    desk.press(CARRIED, 0.5);
    desk.drag([240.0, 0.0]);
    assert!((offset(&desk.bent().unwrap(), 8, 4)[0] + 40.0).abs() < 0.01);
    // Slid along the wall until only a little of its edge touches, the folds open.
    let folded = farthest(&desk.bent().unwrap());
    desk.drag([0.0, 530.0]);
    let opened = farthest(&desk.bent().unwrap());
    assert!(opened < folded && opened > 0.0, "{opened}, {folded}");
    desk.drag([0.0, 40.0]);
    desk.assert_asleep("slid off the wall");

    // A wall that moves, on its own or at the same moment, is none.
    let mut desk = bellows(concertina.clone(), true, 10.0);
    desk.press(CARRIED, 0.5);
    desk.drag([40.0, 0.0]);
    assert!(desk.bent().is_some());
    desk.tell(&[(WALL, [890.0, 300.0, 200.0, 500.0])]);
    desk.tick(FRAME_MS);
    desk.assert_asleep("the wall moved");
    let mut desk = bellows(concertina.clone(), true, 10.0);
    desk.press(CARRIED, 0.5);
    let [x, y, width, height] = desk.rect(CARRIED);
    desk.pointer[0] += 40.0;
    desk.tell(&[
        (WALL, [895.0, 300.0, 200.0, 500.0]),
        (CARRIED, [x + 40.0, y, width, height]),
    ]);
    desk.tick(FRAME_MS);
    desk.assert_asleep("both moved at once");

    // Of two walls passed in one step, the first holds.
    let mut windows = bellows(concertina.clone(), true, 10.0).windows;
    windows.insert(0, window(9, [930.0, 300.0, 200.0, 500.0]));
    windows.push(window(10, [915.0, 300.0, 200.0, 500.0]));
    let mut desk = Desk::new(concertina, &windows);
    desk.press(CARRIED, 0.5);
    desk.drag([90.0, 0.0]);
    assert!((offset(&desk.bent().unwrap(), 8, 4)[0] + 80.0).abs() < 0.01);
}

#[test]
fn nothing_bends_under_a_lockdown_and_the_next_drag_bends_as_ever() {
    for name in THEMES {
        let factory = built_in(name);
        for (why, lockdown) in lockdowns() {
            let why = format!("{name} under {why}");
            let mut desk = bellows(factory.clone(), true, 10.0);
            desk.press(CARRIED, 0.5);
            desk.drag([40.0, 0.0]);
            let bent = desk.bent().unwrap_or_else(|| panic!("{why}"));

            desk.runner.set_policy(lockdown);
            assert_eq!(desk.bent(), None, "{why}");
            // The hand goes on, whatever of it the world may hear.
            for _ in 0..4 {
                desk.drag([5.0, 3.0]);
                assert_eq!(desk.bent(), None, "{why}");
            }
            desk.settle(FRAME_MS);
            desk.assert_asleep(&why);
            desk.button(false);
            desk.tick(FRAME_MS);

            desk.runner.set_policy(NORMAL);
            desk.tick(FRAME_MS);
            desk.settle(FRAME_MS);
            desk.assert_asleep(&format!("{why}, lifted"));
            let [_, y, width, height] = desk.rect(CARRIED);
            desk.tell(&[(CARRIED, [90.0, y, width, height])]);
            desk.tick(FRAME_MS);
            desk.assert_asleep(&format!("{why}, put back"));
            desk.press(CARRIED, 0.5);
            desk.drag([40.0, 0.0]);
            let again = desk.bent().unwrap_or_else(|| panic!("{why}, lifted"));
            for (one, other) in bent.offsets.iter().zip(&again.offsets) {
                assert!((one[0] - other[0]).abs() < 0.5, "{why}: {one:?}, {other:?}");
            }
        }
    }
}

#[test]
fn built_in_and_external_modules_bend_alike_within_tight_limits() {
    for (name, most_fuel) in [("sailcloth", 500_000), ("concertina", 250_000)] {
        let compiled = shipped_theme_wasm(name).unwrap();
        let interface = read_interface(compiled.bytes).unwrap();
        assert!(interface
            .imports
            .iter()
            .all(|(module, _)| module == HOST_MODULE));
        let wasm = named(name).unwrap().bundle.unwrap().wasm.unwrap();
        // It draws nothing and bends windows as they are dragged.
        assert!(wasm.allowed_layers.is_empty() && wasm.deforms_windows && wasm.uses_pointer);
        assert_eq!(wasm.max_fuel_per_frame, most_fuel);
        assert_eq!(wasm.max_memory_bytes, 262_144);
        assert!(interface.memory_pages <= 4, "{}", interface.memory_pages);
        assert!(compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes);
        assert!(compiled.bytes.len() < 32 * 1024, "{}", compiled.bytes.len());
        println!(
            "{name}.wasm: {} bytes, {} pages",
            compiled.bytes.len(),
            interface.memory_pages
        );

        let mut desks = [built_in(name), external(name)].map(|world| bellows(world, true, 10.0));
        let mut bends = 0;
        for desk in &mut desks {
            desk.press(CARRIED, 0.15);
        }
        for frame in 0..60 {
            let answers = desks.each_mut().map(|desk| {
                match frame {
                    0..30 => desk.drag([8.0, 1.0]),
                    30 => desk.release(),
                    _ => desk.tick(FRAME_MS),
                }
                (desk.bent(), desk.wake(), desk.runner.step_fuel_used())
            });
            assert_eq!(answers[0], answers[1], "{name} at {frame}");
            bends += usize::from(answers[0].0.is_some());
        }
        assert!(bends >= 25, "{name}: {bends}");
    }
}

#[test]
fn the_busiest_desk_leaves_fuel_to_spare() {
    let displays = [
        [0.0, 0.0, 5_120.0, 1_440.0],
        [5_120.0, 0.0, 1_920.0, 1_080.0],
        [0.0, 1_440.0, 2_560.0, 1_440.0],
        [2_560.0, 1_440.0, 1_920.0, 1_080.0],
    ];
    for name in THEMES {
        // Every window as large as its display, the carried one beneath a pile of them.
        let mut windows: Vec<_> = (0..64)
            .map(|id| AnonymizedWindowRect {
                id: 100 + id,
                rect: displays[id as usize % 4],
                focused: false,
            })
            .collect();
        windows[63] = window(CARRIED, [-5_130.0, 0.0, 5_120.0, 1_440.0]);
        let mut desk = Desk::new(built_in(name), &windows);
        // More displays than any theme draws on: it still sleeps.
        for output_id in 1..=12 {
            desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id,
                bounds: displays[output_id as usize % 4],
                scale: 2.0,
            });
        }
        desk.tick(FRAME_MS);
        desk.assert_asleep(name);
        let mut most_step = desk.runner.step_fuel_used();
        let mut most_bend = 0;
        let mut most_picture = 0;
        // Pressed, with the order of all windows turned round so that none is where it was looked
        // for first, and as many events as a step can hear.
        desk.press(CARRIED, 0.5);
        for frame in 0..12 {
            desk.windows.reverse();
            for other in desk.windows.clone() {
                desk.runner.push_event(WorldEvent::WindowMoved {
                    window_id: other.id,
                    rect: other.rect,
                    velocity: [0.0; 2],
                    timestamp_ms: desk.now,
                });
            }
            for control_id in 0..190 {
                desk.runner.push_event(WorldEvent::ControlStateChanged {
                    control_id,
                    value: 1.0,
                });
            }
            desk.carry(CARRIED, [15.0, 1.0]);
            // As long as a step of the cloth ever takes in at once.
            desk.tick(30.0);
            most_step = most_step.max(desk.runner.step_fuel_used());
            for [cols, rows] in [GRID, [8, 10], [17, 17]] {
                let request = WindowLatticeRequest {
                    cols,
                    rows,
                    ..desk.request(CARRIED)
                };
                let bent = desk.runner.eval_window_lattice(request);
                assert_eq!(desk.runner.quarantine_reason(), None);
                // A sail has no more masses than the host asks for points.
                let refused = name == "sailcloth" && cols * rows > 81;
                assert_eq!(bent.is_declined(), refused, "{name} at {frame}: {bent:?}");
                most_bend = most_bend.max(bent.fuel_used());
            }
            for (output_id, [x, y, width, height]) in (1..).zip(displays) {
                desk.runner.request_output_render(
                    output_id,
                    WorldRenderRequest {
                        viewport: RectF::new(x, y, width, height),
                        scale_factor: 2.0,
                        protected: HostProtectedZones::default(),
                    },
                );
                desk.runner.wait_idle();
                let picture = desk.runner.latest_snapshot(output_id).unwrap();
                assert!(picture.decorations.is_empty(), "{name}");
                assert_eq!(picture.stats.stripped_over_budget, 0);
                most_picture = most_picture.max(picture.fuel_used);
            }
        }
        println!(
            "{name}'s fuel at most: {most_step} a step, {most_bend} a bend, {most_picture} a picture"
        );
        let wasm = named(name).unwrap().bundle.unwrap().wasm.unwrap();
        let spare = wasm.max_fuel_per_frame * 3 / 4;
        assert!(most_step <= spare && most_picture <= spare, "{most_step}");
        assert!(most_bend <= MAX_WINDOW_LATTICE_FUEL * 3 / 4, "{most_bend}");
    }
}
