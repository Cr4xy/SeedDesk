//! Orangery's world module: how its tree grows into the daylight the windows leave, what it draws
//! of it within the host's limits, and that it is an ordinary theme's module in every respect.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{named, AssetDecodeBudgets, WasmDecorationLayer};
use seeddesk_scene::{
    FillRule, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree,
    TileCacheHint, Transform3D, VectorFill, VectorPathCommand,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    AnonymizedWindowRect, DecorationLayer, HostProtectedZones, OutputSnapshot, SandboxPlanePolicy,
    WorldEvent, WorldPolicy, WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState,
    MAX_SANDBOX_NODES, MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
};
use crate::vector::{vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

/// The display the house is drawn for: one pixel to a unit.
const DISPLAY: [f32; 4] = [0.0, 0.0, 1_280.0, 720.0];
/// A step at 60 Hz.
const FRAME_MS: f64 = 1_000.0 / 60.0;
/// How long a joint takes to grow, and how many the trained arms have.
const JOINT_MS: f64 = 1_160.0;
const TRAINED: usize = 6;
/// All the joints a tree carries, but for its trunk.
const FULL: usize = 39;
/// The colour of a leaf's shaded side.
const LEAF: [u8; 3] = [13, 82, 73];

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

fn built_in() -> WorldVmFactory {
    let prepared = prepare_shipped_bundle("orangery", &worker(), &mut cpu()).unwrap();
    assert!(prepared.module.is_none());
    prepared.world_module.expect("Orangery's module is a world")
}

/// The same files as an external asset repository's theme, approved by its digest.
fn external() -> WorldVmFactory {
    let compiled = shipped_theme_wasm("orangery").unwrap();
    let mut theme = named("orangery").unwrap();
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
    let source = shipped_bundle_source("orangery").unwrap();
    let prepared =
        ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu()).unwrap();
    assert_eq!(prepared.trust, trust);
    prepared.world_module.expect("Orangery's module is a world")
}

fn declared_fuel() -> u64 {
    let bundle = named("orangery").unwrap().bundle.unwrap();
    bundle.wasm.unwrap().max_fuel_per_frame
}

const NORMAL: AccessibilityOverrides = AccessibilityOverrides {
    high_contrast: false,
    reduce_motion: false,
    screen_effects_off: false,
};

fn policy(accessibility: AccessibilityOverrides, plane_policy: SandboxPlanePolicy) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        plane_policy,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

fn window(id: u64, [left, top, right, bottom]: [f32; 4]) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect: [left, top, right - left, bottom - top],
        focused: id == 1,
    }
}

/// Two windows that leave the daylight only the gap between them.
fn gap(left: f32, right: f32) -> Vec<AnonymizedWindowRect> {
    vec![
        window(1, [0.0, 20.0, left, 390.0]),
        window(2, [right, 20.0, 1_280.0, 390.0]),
    ]
}

/// A running world, fed as the broker feeds it, on a clock of the test's own.
struct Desk {
    runner: WorldVmRunner,
    now: f64,
    /// The most fuel any step has burned.
    most_step: u64,
}

impl Desk {
    fn new(
        factory: WorldVmFactory,
        displays: &[[f32; 4]],
        windows: &[AnonymizedWindowRect],
    ) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(policy(NORMAL, SandboxPlanePolicy::Normal));
        runner.install(Some(factory));
        runner.set_window_rects(windows);
        let mut desk = Self {
            runner,
            now: 1_000.0,
            most_step: 0,
        };
        for (output_id, bounds) in (1..).zip(displays) {
            desk.place(output_id, *bounds);
        }
        desk.tick(0.0);
        desk
    }

    fn place(&self, output_id: u32, bounds: [f32; 4]) {
        assert!(self.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id,
            bounds,
            scale: 1.0,
        }));
    }

    /// Steps the world `ms` later.
    fn tick(&mut self, ms: f64) {
        self.now += ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        self.most_step = self.most_step.max(self.runner.step_fuel_used());
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    /// Has the windows stand elsewhere from the next frame on.
    fn rearrange(&mut self, windows: &[AnonymizedWindowRect]) {
        self.runner.set_window_rects(windows);
        self.tick(FRAME_MS);
    }

    /// Runs every frame the world asks for, and answers how long it took.
    fn settle(&mut self, frame_ms: f64) -> f64 {
        let began = self.now;
        while self.wake() != WorldWakeState::Idle {
            assert_eq!(self.wake(), WorldWakeState::Immediate);
            self.tick(frame_ms);
            assert!(self.now - began < 120_000.0, "the tree never comes to rest");
        }
        self.now - began
    }

    fn request(&self, output_id: u32, display: [f32; 4], scale: f32) {
        let [x, y, width, height] = display;
        self.runner.request_output_render(
            output_id,
            WorldRenderRequest {
                viewport: RectF::new(x, y, width, height),
                scale_factor: scale,
                protected: HostProtectedZones::default(),
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn picture_on(&self, output_id: u32, display: [f32; 4], scale: f32) -> Arc<OutputSnapshot> {
        self.request(output_id, display, scale);
        let picture = self.runner.latest_snapshot(output_id).unwrap();
        let stats = picture.stats;
        assert_eq!(stats.stripped_over_budget, 0, "{display:?} at {scale}");
        assert_eq!(stats.stripped_forbidden_kind, 0);
        assert_eq!(stats.stripped_disallowed_layer, 0);
        assert_eq!(stats.stripped_offscreen, 0, "{display:?} at {scale}");
        picture
    }

    fn picture(&self) -> Arc<OutputSnapshot> {
        self.picture_on(1, DISPLAY, 1.0)
    }
}

/// Everything a picture draws, in its order.
fn drawn(picture: &OutputSnapshot) -> Vec<(DecorationLayer, NodeKind)> {
    let nodes = picture.decorations.iter();
    nodes
        .map(|drawn| (drawn.layer, drawn.node.kind.clone()))
        .collect()
}

/// Where the joints of a picture's tree carry their leaves, as whole pixels.
fn foliage(picture: &OutputSnapshot) -> Vec<[i32; 4]> {
    let paths = picture.vector_paths();
    paths
        .iter()
        .filter(|path| match path.fill {
            Some(VectorFill::Solid(color)) => {
                let [r, g, b, _] = color.0;
                [r, g, b].map(|channel| (channel * 255.0).round() as u8) == LEAF
            }
            _ => false,
        })
        .map(|path| {
            let RectF {
                x,
                y,
                width,
                height,
            } = path.bounds;
            [x, y, x + width, y + height].map(|side| side.round() as i32)
        })
        .collect()
}

/// The leaves of `now` that were not there `before`.
fn fresh(before: &[[i32; 4]], now: &[[i32; 4]]) -> Vec<[i32; 4]> {
    now.iter()
        .filter(|leaf| !before.contains(leaf))
        .copied()
        .collect()
}

#[test]
fn shoots_follow_the_daylight_between_the_windows() {
    // Under a closed roof nothing grows, however long it stands.
    let mut desk = Desk::new(built_in(), &[DISPLAY], &gap(640.0, 640.0));
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    desk.tick(80_000.0);
    let trained = foliage(&desk.picture());
    assert_eq!(trained.len(), TRAINED);

    // A gap on the left wakes the buds there, which do not grow for the time they waited.
    desk.tick(800_000.0);
    desk.rearrange(&gap(390.0, 560.0));
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    assert_eq!(foliage(&desk.picture()), trained);
    desk.tick(JOINT_MS / 8.0);
    assert_eq!(foliage(&desk.picture()), trained);
    let took = desk.settle(FRAME_MS);
    assert!(took > 5.0 * JOINT_MS, "{took}");
    let left = foliage(&desk.picture());
    let grown = fresh(&trained, &left);
    assert!(grown.len() >= 5, "{grown:?}");
    assert!(left.starts_with(&trained));
    // Leaves reach at most their own length past the shoots, which keep to the gap.
    for [from, top, to, _] in &grown {
        assert!(*to < 640 + 60 && *from > 390 - 110, "{from} {to}");
        assert!(*top > 0);
    }
    let highest = |leaves: &[[i32; 4]]| leaves.iter().map(|leaf| leaf[1]).min().unwrap();
    assert!(highest(&left) < 300, "it climbs into the gap: {left:?}");

    // The gap moves: what has grown stays, and buds on the other side take over.
    desk.rearrange(&gap(730.0, 900.0));
    let mut right = foliage(&desk.picture());
    while desk.wake() != WorldWakeState::Idle {
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        for _ in 0..10 {
            desk.tick(FRAME_MS);
        }
        let now = foliage(&desk.picture());
        // Joints without leaves yet are wood as well.
        assert!(now.starts_with(&left) || now.len() + 3 >= FULL);
        right = now;
    }
    let grown = fresh(&left, &right);
    assert!(grown.iter().all(|leaf| leaf[0] > 640), "{grown:?}");
    assert!(highest(&grown) < 300, "{grown:?}");

    // All windows closed, it fills what is left open until it carries all it can.
    desk.rearrange(&[]);
    desk.settle(FRAME_MS);
    let whole = foliage(&desk.picture());
    assert!(fresh(&whole, &right).is_empty());
    assert_eq!(whole.len(), FULL);
}

#[test]
fn shaded_shoots_wither_when_their_wood_is_wanted_in_the_light() {
    let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
    desk.settle(FRAME_MS);
    let open = foliage(&desk.picture());
    assert_eq!(open.len(), FULL);

    // A window over the left of the crown: its shoots make room for others on the right.
    let over = [window(1, [0.0, 0.0, 600.0, 470.0])];
    desk.rearrange(&over);
    let mut fewest = FULL;
    let mut before = desk.picture();
    while desk.wake() != WorldWakeState::Idle {
        for _ in 0..6 {
            desk.tick(FRAME_MS);
        }
        let now = desk.picture();
        let leaves = foliage(&now).len();
        // One by one, and never by dropping a grown leaf at once.
        assert!(leaves + 2 >= foliage(&before).len());
        fewest = fewest.min(leaves);
        before = now;
    }
    assert!(fewest < FULL);
    let moved = foliage(&before);
    let shaded = |leaves: &[[i32; 4]]| {
        let within = |leaf: &&[i32; 4]| leaf[2] < 600 && leaf[3] < 470;
        leaves.iter().filter(within).count()
    };
    assert!(shaded(&moved) < shaded(&open), "{moved:?}");
    assert!(!fresh(&open, &moved).is_empty());
    assert_eq!(
        fresh(&open, &moved)
            .iter()
            .filter(|leaf| leaf[2] < 540)
            .count(),
        0
    );

    // The window closes, and moves across, and comes back: it always comes to rest, with all its
    // wood standing where there is light for it.
    for windows in [
        vec![],
        vec![window(1, [660.0, 0.0, 1_280.0, 470.0])],
        over.to_vec(),
        gap(560.0, 730.0),
        vec![],
    ] {
        desk.rearrange(&windows);
        desk.settle(FRAME_MS);
        let leaves = foliage(&desk.picture()).len();
        assert!((TRAINED..=FULL).contains(&leaves));
    }
    assert_eq!(foliage(&desk.picture()).len(), FULL);
}

#[test]
fn it_grows_alike_at_every_refresh_rate_and_then_sleeps() {
    let mut rests = Vec::new();
    for hz in [30.0, 60.0, 144.0, 240.0] {
        let mut desk = Desk::new(built_in(), &[DISPLAY], &gap(390.0, 560.0));
        desk.settle(1_000.0 / hz);
        desk.runner.set_window_rects(&gap(600.0, 900.0));
        desk.tick(1_000.0 / hz);
        let took = desk.settle(1_000.0 / hz);
        let rest = desk.picture();

        // Asleep, no time that passes runs anything, nor does the same news again.
        let calls = desk.runner.call_counts();
        desk.tick(60_000.0);
        assert!(!desk.runner.set_window_rects(&gap(600.0, 900.0)));
        desk.tick(60_000.0);
        assert_eq!(desk.runner.call_counts(), calls);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        // A window that moves where it takes no light from anything does not wake the tree.
        let mut windows = gap(600.0, 900.0);
        windows[0].rect[3] += 3.0;
        desk.rearrange(&windows);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        rests.push((took, drawn(&rest)));
    }
    for pair in rests.windows(2) {
        assert!((pair[0].0 - pair[1].0).abs() < 200.0);
        assert!(pair[0].1 == pair[1].1, "the same tree at every rate");
    }
}

#[test]
fn windows_told_of_at_one_moment_cast_one_shade() {
    let (from, to) = (gap(390.0, 560.0), gap(730.0, 900.0));
    let tell = |backwards: bool| {
        let mut desk = Desk::new(built_in(), &[DISPLAY], &from);
        desk.settle(FRAME_MS);
        // The broker tells of each window on its own, at the same time.
        let mut told = to.clone();
        if backwards {
            told.reverse();
        }
        for moved in &told {
            assert!(desk.runner.push_event(WorldEvent::WindowMoved {
                window_id: moved.id,
                rect: moved.rect,
                velocity: [0.0; 2],
                timestamp_ms: desk.now,
            }));
        }
        let steps = desk.runner.call_counts().steps;
        desk.rearrange(&to);
        assert_eq!(desk.runner.call_counts().steps, steps + 1);
        let shade = desk.picture();
        desk.settle(FRAME_MS);
        (drawn(&shade), drawn(&desk.picture()))
    };
    let ordered = tell(false);
    assert!(ordered == tell(true));
    // As if the windows had always stood there when the shade is cast.
    let mut desk = Desk::new(built_in(), &[DISPLAY], &from);
    desk.settle(FRAME_MS);
    desk.rearrange(&to);
    assert!(drawn(&desk.picture()) == ordered.0);
}

/// Sixty-four windows that all but cover `display`, no two alike.
fn maximised(display: [f32; 4], first: u64, count: u64) -> Vec<AnonymizedWindowRect> {
    let [x, y, width, height] = display;
    (0..count)
        .map(|index| {
            let inset = index as f32 * 0.5;
            window(
                first + index,
                [
                    x + inset,
                    y + inset,
                    x + width - inset,
                    y + height - inset * 2.0,
                ],
            )
        })
        .collect()
}

/// The most fuel a step and a picture take on four displays of this size, whatever the windows do.
fn busiest([width, height]: [f32; 2]) -> (u64, u64) {
    let displays = [[0.0, 0.0], [width, 0.0], [0.0, height], [width, height]]
        .map(|[x, y]| [x, y, width, height]);
    // Trees grown whole first, all at once, which is when their buds compete most.
    let mut desk = Desk::new(built_in(), &displays, &[]);
    let mut most_picture = 0;
    let mut look = |desk: &Desk| {
        for (output_id, display) in (1..).zip(displays) {
            let picture = desk.picture_on(output_id, display, 1.0);
            most_picture = most_picture.max(picture.fuel_used);
        }
    };
    look(&desk);
    desk.settle(97.0);
    look(&desk);
    // Sixty-four windows over all four displays: every sky is cast anew with every frame.
    let mut windows = maximised([0.0, 0.0, width * 2.0, height * 2.0], 1, 64);
    for frame in 0..24 {
        for window in &mut windows {
            window.rect[0] += 11.0;
            window.rect[2] -= if frame % 2 == 0 { 40.0 } else { 0.0 };
        }
        desk.rearrange(&windows);
    }
    look(&desk);
    // Gaps that wander while shoots grow and wither for want of light.
    for frame in 0..40 {
        let windows: Vec<_> = displays
            .iter()
            .enumerate()
            .flat_map(|(index, [x, y, width, height])| {
                (0..16).map(move |strip| {
                    let left = x + width / 16.0 * strip as f32 + 7.0 * frame as f32;
                    let top = y + height * 0.03 * ((strip * 5 + frame) % 11) as f32;
                    let right = left + width / 26.0;
                    window(
                        (index * 16 + strip) as u64 + 1,
                        [left, top, right, top + height * 0.4],
                    )
                })
            })
            .collect();
        desk.rearrange(&windows);
        desk.tick(150.0);
        if frame % 8 == 0 {
            look(&desk);
        }
    }
    (desk.most_step, most_picture)
}

#[test]
fn the_busiest_desk_leaves_fuel_to_spare() {
    assert!(declared_fuel() <= 1_200_000);
    let allowed = declared_fuel() * 3 / 4;
    std::thread::scope(|scope| {
        for size in [
            [1_280.0, 720.0],
            [1_920.0, 1_080.0],
            [5_120.0, 1_440.0],
            [1_080.0, 1_920.0],
        ] {
            scope.spawn(move || {
                let (step, picture) = busiest(size);
                println!("orangery on {size:?}: at most {step} fuel a step, {picture} a picture");
                assert!(step <= allowed, "{step} a step on {size:?}");
                assert!(picture <= allowed, "{picture} a picture on {size:?}");
            });
        }
    });
}

#[test]
fn eight_displays_and_a_burst_of_events_leave_fuel_to_spare() {
    let displays: Vec<_> = (0..8)
        .map(|index| [(index % 4) as f32 * 1_920.0, (index / 4) as f32 * 1_080.0])
        .map(|[x, y]| [x, y, 1_920.0, 1_080.0])
        .collect();
    let mut desk = Desk::new(built_in(), &displays, &[]);
    for frame in 0..60 {
        // Every window moves, and with it the shade on every display, while all trees grow.
        let mut windows = maximised([0.0, 0.0, 7_680.0, 2_160.0], 1, 64);
        for (index, window) in windows.iter_mut().enumerate().skip(frame % 5) {
            window.rect[0] += (frame * 13 + index) as f32;
            window.rect[1] += (frame % 7) as f32 * 90.0;
        }
        for burst in 0..256 {
            // Too many to keep: the queue thins them out, and never the displays among them.
            let window = &windows[burst % 64];
            desk.runner.push_event(WorldEvent::PointerButton {
                button: 1,
                pressed: burst % 2 == 0,
                pos: [burst as f32, 0.0],
                timestamp_ms: desk.now,
            });
            desk.runner.push_event(WorldEvent::WindowMoved {
                window_id: window.id,
                rect: window.rect,
                velocity: [0.0; 2],
                timestamp_ms: desk.now,
            });
        }
        for (output_id, display) in (1..).zip(&displays) {
            desk.place(output_id, *display);
        }
        desk.rearrange(&windows);
        if frame % 3 == 0 {
            desk.rearrange(&[]);
            desk.tick(200.0);
        }
    }
    println!(
        "orangery on eight displays: at most {} fuel a step",
        desk.most_step
    );
    assert!(
        desk.most_step <= declared_fuel() * 3 / 4,
        "{}",
        desk.most_step
    );
    desk.rearrange(&[]);
    desk.settle(100.0);
    for (output_id, display) in (1..).zip(&displays) {
        let picture = desk.picture_on(output_id, *display, 1.0);
        assert_eq!(foliage(&picture).len(), FULL);
        assert!(picture.fuel_used <= declared_fuel() * 3 / 4);
    }
}

#[test]
fn displays_that_part_or_join_keep_what_each_of_them_shows() {
    let beside = [1_280.0, 0.0, 1_920.0, 1_080.0];
    let shows = |desk: &Desk, output_id: u32, display: [f32; 4]| {
        foliage(&desk.picture_on(output_id, display, 1.0)).len()
    };
    for parted in [
        beside,
        [0.0, 0.0, 320.0, 200.0],
        [1_280.0, 0.0, 320.0, 200.0],
    ] {
        // The second mirrors the first, and then goes its own way: the host tells of it alone.
        let mut desk = Desk::new(built_in(), &[DISPLAY, DISPLAY], &[]);
        desk.settle(100.0);
        assert_eq!(
            (shows(&desk, 1, DISPLAY), shows(&desk, 2, DISPLAY)),
            (FULL, FULL)
        );
        desk.place(2, parted);
        desk.tick(FRAME_MS);
        assert_eq!(shows(&desk, 1, DISPLAY), FULL, "{parted:?}");
        let own = shows(&desk, 2, parted);
        assert_eq!(own, if parted == beside { TRAINED } else { 0 });
        desk.settle(100.0);

        // And back again, which leaves the first one's tree to both.
        desk.place(2, DISPLAY);
        desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        assert_eq!(
            (shows(&desk, 1, DISPLAY), shows(&desk, 2, DISPLAY)),
            (FULL, FULL)
        );
        assert_eq!(shows(&desk, 2, parted), 0, "no tree is left behind");
        // The first of them may leave as well.
        desk.place(1, beside);
        desk.tick(FRAME_MS);
        assert_eq!(
            (shows(&desk, 1, beside), shows(&desk, 2, DISPLAY)),
            (TRAINED, FULL)
        );
    }

    // Two that trade places take their trees along.
    let mut desk = Desk::new(
        built_in(),
        &[DISPLAY, beside],
        &[window(1, beside_top(beside))],
    );
    desk.settle(100.0);
    assert_eq!(
        (shows(&desk, 1, DISPLAY), shows(&desk, 2, beside)),
        (FULL, TRAINED)
    );
    desk.place(1, beside);
    desk.place(2, DISPLAY);
    desk.tick(FRAME_MS);
    assert_eq!(
        (shows(&desk, 1, beside), shows(&desk, 2, DISPLAY)),
        (FULL, TRAINED)
    );
}

/// A window over the upper half of `display`, `[left, top, right, bottom]`.
fn beside_top([x, y, width, height]: [f32; 4]) -> [f32; 4] {
    [x, y, x + width, y + height * 0.6]
}

#[test]
fn a_display_plugged_in_anew_goes_on_with_its_tree_and_leaves_none_behind() {
    let larger = [0.0, 0.0, 1_920.0, 1_080.0];
    let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
    desk.settle(100.0);
    // Again and again under another number and in another mode, more often than there is room for.
    for round in 0..40 {
        let (now, before) = if round % 2 == 0 {
            (larger, DISPLAY)
        } else {
            (DISPLAY, larger)
        };
        desk.place(10 + round, now);
        desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Idle, "round {round}");
        let picture = desk.picture_on(10 + round, now, 1.0);
        assert_eq!(foliage(&picture).len(), FULL, "round {round}");
        let gone = desk.picture_on(1, before, 1.0);
        assert!(gone.decorations.is_empty(), "round {round}");
    }
    // Every other cabinet is still free.
    for index in 1..8 {
        desk.place(100 + index, [index as f32 * 2_000.0, 0.0, 1_280.0, 720.0]);
    }
    desk.tick(FRAME_MS);
    for index in 1..8 {
        let display = [index as f32 * 2_000.0, 0.0, 1_280.0, 720.0];
        let picture = desk.picture_on(100 + index, display, 1.0);
        assert!(!picture.decorations.is_empty(), "{index}");
    }

    // One only passed over for a moment, of which the host has nothing new to tell, is back.
    let mut desk = Desk::new(built_in(), &[DISPLAY, [1_280.0, 0.0, 1_280.0, 720.0]], &[]);
    desk.settle(100.0);
    desk.place(1, larger);
    desk.tick(FRAME_MS);
    desk.place(1, DISPLAY);
    desk.tick(FRAME_MS);
    let second = desk.picture_on(2, [1_280.0, 0.0, 1_280.0, 720.0], 1.0);
    assert!(!second.decorations.is_empty());
}

#[test]
fn a_display_that_never_changes_outlasts_any_number_of_others() {
    let modes = [
        [1_280.0, 0.0, 1_920.0, 1_080.0],
        [1_280.0, 0.0, 1_280.0, 720.0],
    ];
    for changing in [true, false] {
        // The host tells of the first once, and of the second under a new number each time.
        let mut desk = Desk::new(built_in(), &[DISPLAY, modes[0]], &[]);
        desk.settle(100.0);
        for round in 1..=80 {
            let mode = modes[if changing { round % 2 } else { 0 }];
            let output_id = 10 + round as u32;
            desk.place(output_id, mode);
            desk.tick(FRAME_MS);
            assert_eq!(desk.wake(), WorldWakeState::Idle, "round {round}");
            for (output_id, display) in [(1, DISPLAY), (output_id, mode)] {
                let picture = desk.picture_on(output_id, display, 1.0);
                assert_eq!(foliage(&picture).len(), FULL, "{output_id}, round {round}");
            }
        }
    }
}

#[test]
fn a_display_is_back_once_what_lay_over_it_is_replaced_itself() {
    let over = [640.0, 0.0, 1_920.0, 1_080.0];
    let beside = [1_280.0, 0.0, 1_920.0, 1_080.0];
    let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
    desk.settle(100.0);
    desk.place(3, over);
    desk.tick(FRAME_MS);
    assert!(desk.picture().decorations.is_empty());
    // The next one lies over the third, which is gone, and beside the first.
    desk.place(4, beside);
    desk.tick(FRAME_MS);
    assert_eq!(foliage(&desk.picture()).len(), TRAINED);
    assert_eq!(foliage(&desk.picture_on(4, beside, 1.0)).len(), FULL);
    assert!(desk.picture_on(3, over, 1.0).decorations.is_empty());
}

#[test]
fn a_fractional_scale_draws_on_a_display_told_of_in_whole_pixels() {
    // 2560 by 1440 at 150%, and 3840 by 2160 at 175%, right of each other.
    let (first, second) = ([0.0, 0.0, 1_707.0, 960.0], [1_707.0, 0.0, 2_194.0, 1_234.0]);
    let mut desk = Desk::new(built_in(), &[first, second], &[]);
    desk.settle(100.0);
    let exact = [
        (1, [0.0, 0.0, 2_560.0 / 1.5, 960.0], 1.5),
        (2, [1_707.0, 0.0, 3_840.0 / 1.75, 2_160.0 / 1.75], 1.75),
    ];
    for (output_id, display, scale) in exact {
        let picture = desk.picture_on(output_id, display, scale);
        assert_eq!(foliage(&picture).len(), FULL, "{display:?}");
    }
    let elsewhere = desk.picture_on(1, [0.0, 0.0, 1_700.0, 960.0], 1.5);
    assert!(elsewhere.decorations.is_empty());
}

#[test]
fn windows_without_an_area_or_far_out_of_reach_change_nothing() {
    let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
    desk.settle(100.0);
    let open = drawn(&desk.picture());
    let at = |id: u64, rect: [f32; 4]| AnonymizedWindowRect {
        id,
        rect,
        focused: false,
    };
    desk.rearrange(&[
        at(1, [500.0, 100.0, 0.0, 300.0]),
        at(2, [500.0, 100.0, 300.0, 0.0]),
        at(3, [700.0, 100.0, 0.0, 0.0]),
        at(4, [1.0e30, 0.0, 1.0e30, 1.0e30]),
        at(5, [-1.0e30, -1.0e30, 1.0e29, 1.0e29]),
    ]);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert!(drawn(&desk.picture()) == open);
    // One reaching far beyond the display on all sides closes the roof and nothing else.
    desk.rearrange(&[at(1, [-1.0e20, -1.0e20, 1.0e30, 1.0e30])]);
    desk.settle(FRAME_MS);
    assert_eq!(foliage(&desk.picture()).len(), FULL);

    // Two whose edges share a column cast one shade in either order.
    let pair = [
        at(1, [303.0, 50.0, 400.0, 200.0]),
        at(2, [307.0, 50.0, 391.0, 240.0]),
    ];
    let shade = |windows: &[AnonymizedWindowRect]| {
        drawn(&Desk::new(built_in(), &[DISPLAY], windows).picture())
    };
    assert!(shade(&pair) == shade(&[pair[1], pair[0]]));
}

#[test]
fn a_ninth_display_stays_empty_and_takes_nothing_from_the_others() {
    let displays: Vec<_> = (0..11)
        .map(|index| [index as f32 * 1_280.0, 0.0, 1_280.0, 720.0])
        .collect();
    let mut desk = Desk::new(built_in(), &displays, &[]);
    desk.settle(100.0);
    let look = |desk: &Desk| -> Vec<_> {
        (1..)
            .zip(&displays)
            .map(|(output_id, display)| drawn(&desk.picture_on(output_id, *display, 1.0)))
            .collect()
    };
    let rest = look(&desk);
    assert!(rest[..8].iter().all(|picture| !picture.is_empty()));
    assert!(rest[8..].iter().all(Vec::is_empty));
    // Told again of every display, in any order, nothing moves in and nothing starts over.
    for (output_id, display) in (1..=11).rev().zip(displays.iter().rev()) {
        desk.place(output_id, *display);
    }
    desk.tick(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert!(look(&desk) == rest);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // A display in the place of one that is gone takes over its cabinet, and one too small for a
    // tree gives its up.
    desk.place(20, [1_280.0, 0.0, 1_920.0, 1_080.0]);
    desk.place(5, [4.0 * 1_280.0, 0.0, 320.0, 200.0]);
    desk.place(9, displays[8]);
    desk.tick(FRAME_MS);
    desk.settle(100.0);
    let taken = desk.picture_on(20, [1_280.0, 0.0, 1_920.0, 1_080.0], 1.0);
    assert!(!taken.decorations.is_empty());
    assert!(!desk.picture_on(9, displays[8], 1.0).decorations.is_empty());
    let small = desk.picture_on(5, [4.0 * 1_280.0, 0.0, 320.0, 200.0], 1.0);
    assert!(small.decorations.is_empty());
}

#[test]
fn every_display_grows_its_own_tree_under_its_own_windows() {
    let side = [1_280.0, -40.0, 1_920.0, 1_080.0];
    let windows = [window(1, [0.0, 0.0, 1_280.0, 400.0])];
    let mut desk = Desk::new(built_in(), &[DISPLAY, side], &windows);
    desk.settle(FRAME_MS);
    assert_eq!(foliage(&desk.picture()).len(), TRAINED);
    let free = desk.picture_on(2, side, 1.0);
    assert_eq!(foliage(&free).len(), FULL);
    // A display that moves or changes its mode keeps its tree.
    let moved = [1_280.0, 0.0, 1_280.0, 720.0];
    desk.place(2, moved);
    desk.tick(FRAME_MS);
    assert_eq!(foliage(&desk.picture_on(2, moved, 1.0)).len(), FULL);
    // One showing the same picture as another shares its tree.
    desk.place(3, moved);
    desk.tick(FRAME_MS);
    let twin = desk.picture_on(3, moved, 1.0);
    assert!(drawn(&twin) == drawn(&desk.picture_on(2, moved, 1.0)));
}

/// The displays and scales a picture has to hold up on.
const SHAPES: [[f32; 2]; 10] = [
    [640.0, 360.0],
    [1_280.0, 720.0],
    [1_920.0, 1_080.0],
    [2_560.0, 1_440.0],
    [3_840.0, 2_160.0],
    [5_120.0, 1_440.0],
    [5_120.0, 2_880.0],
    [7_680.0, 2_160.0],
    [1_080.0, 1_920.0],
    [800.0, 2_560.0],
];

/// Windows given in the drawing's units, on a display of `shape`.
fn placed(shape: [f32; 2], windows: &[AnonymizedWindowRect]) -> Vec<AnonymizedWindowRect> {
    let unit = (shape[0] / DISPLAY[2]).min(shape[1] / DISPLAY[3]);
    let left = (shape[0] - DISPLAY[2] * unit) * 0.5;
    let top = (shape[1] - DISPLAY[3] * unit) * 0.5;
    windows
        .iter()
        .map(|window| {
            let [x, y, width, height] = window.rect.map(|side| side * unit);
            AnonymizedWindowRect {
                rect: [x + left, y + top, width, height],
                ..*window
            }
        })
        .collect()
}

/// The orange segments' paths of a picture, one to an orange.
fn oranges(picture: &OutputSnapshot) -> usize {
    let paths = picture.vector_paths();
    let fills = paths.iter().filter_map(|path| match path.fill {
        Some(VectorFill::Solid(color)) if path.stroke.is_none() => Some(color.0),
        _ => None,
    });
    // Nothing else a path fills without a line is so much redder than blue.
    fills.filter(|[r, _, b, _]| r - b > 0.5).count()
}

/// Every picture of a tree on its way and at rest, in the sun and in the shade.
fn pictures_of(shape: [f32; 2], scales: &[f32], mut see: impl FnMut(&OutputSnapshot, f32)) {
    let display = [0.0, 0.0, shape[0], shape[1]];
    let mut desk = Desk::new(built_in(), &[display], &[]);
    let look = |desk: &Desk, see: &mut dyn FnMut(&OutputSnapshot, f32)| {
        for (output_id, &scale) in (1..).zip(scales) {
            see(&desk.picture_on(output_id, display, scale), scale);
        }
    };
    look(&desk, &mut see);
    for _ in 0..7 {
        for _ in 0..5 {
            desk.tick(190.0);
        }
        look(&desk, &mut see);
    }
    desk.settle(100.0);
    look(&desk, &mut see);
    // A tree that began in a narrow gap bears the most blossoms, which take the most to draw.
    let mut narrow = Desk::new(built_in(), &[display], &placed(shape, &gap(420.0, 540.0)));
    narrow.settle(100.0);
    narrow.rearrange(&[]);
    narrow.settle(100.0);
    look(&narrow, &mut see);
    let flowers = narrow.picture_on(1, display, scales[0]);
    assert_eq!(foliage(&flowers).len(), FULL);
    assert!(oranges(&flowers) <= 10, "{}", oranges(&flowers));
    let [width, height] = shape;
    // The whole house in the shade, and then in stripes, with shoots withering.
    desk.rearrange(&[window(1, [0.0, 0.0, width, height * 0.05])]);
    look(&desk, &mut see);
    let stripes: Vec<_> = (0..20)
        .map(|stripe| {
            let left = width * 0.05 * stripe as f32;
            let top = height * 0.02 * (stripe % 3) as f32;
            window(stripe + 1, [left, top, left + width * 0.03, height * 0.3])
        })
        .collect();
    desk.rearrange(&stripes);
    for _ in 0..4 {
        look(&desk, &mut see);
        desk.tick(230.0);
    }
}

/// How many times over a picture's boxes cover its display, as the sandbox counts it.
fn covered(picture: &OutputSnapshot) -> f32 {
    let view = picture.request.viewport;
    let display = RectF::new(0.0, 0.0, view.width, view.height);
    let boxes = picture.decorations.iter().filter_map(|drawn| {
        let bounds = drawn.node.kind.local_bounds()?.intersect(display)?;
        Some(bounds.width * bounds.height)
    });
    boxes.sum::<f32>() / (view.width * view.height)
}

#[test]
fn every_picture_is_whole_and_sharp_on_every_display() {
    std::thread::scope(|scope| {
        for shape in SHAPES {
            scope.spawn(move || whole_and_sharp_on(shape));
        }
    });
}

fn whole_and_sharp_on(shape: [f32; 2]) {
    let (mut most_covered, mut widest) = (0.0f32, 0);
    let (mut nodes, mut paths, mut commands, mut fuel) = (0, 0, 0, 0);
    pictures_of(shape, &[1.0, 2.0, 3.0], |picture, scale| {
        assert!(!picture.decorations.is_empty());
        most_covered = most_covered.max(covered(picture));
        nodes = nodes.max(picture.decorations.len());
        fuel = fuel.max(picture.fuel_used);
        let drawn = picture.vector_paths();
        paths = paths.max(drawn.len());
        commands = commands.max(drawn.iter().map(|path| path.commands.len()).sum());
        for path in drawn {
            let request = VectorRasterRequest {
                commands: path.commands,
                fill: path.fill,
                stroke: path.stroke,
                fill_rule: path.fill_rule,
                scale,
            };
            // A path too large for its tile is drawn smaller and stretched, which blurs it.
            let tile = vector_tile_layout(&request).unwrap();
            let side = tile.width.max(tile.height);
            assert!(side < MAX_VECTOR_TILE_DIMENSION, "{side}");
            assert_eq!(
                tile.scale, scale,
                "{side} at {scale} on {shape:?}: {path:?}"
            );
            widest = widest.max(side);
        }
    });
    println!(
        "orangery on {shape:?}: covered {most_covered} times, {nodes} nodes, {paths} paths of \
             {commands} commands, tiles up to {widest}, {fuel} fuel"
    );
    assert!(most_covered < 5.7, "{most_covered} of six on {shape:?}");
    assert!(fuel <= declared_fuel() * 3 / 4, "{fuel} on {shape:?}");
    // The host draws none past its limit, and says so of none.
    assert!(nodes <= MAX_SANDBOX_NODES * 9 / 10, "{nodes} on {shape:?}");
    assert!(paths <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME - 8, "{paths}");
    assert!(
        commands <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME * 19 / 20,
        "{commands}"
    );
}

/// Twice the area a closed outline goes around, above 0 when it goes clockwise on screen.
fn turning(outline: &[[f32; 2]]) -> f32 {
    let next = outline.iter().cycle().skip(1);
    let sum = outline.iter().zip(next);
    sum.map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum()
}

/// The outlines of a path that are closed, their curves as short lines.
fn closed_outlines(commands: &[VectorPathCommand]) -> Vec<Vec<[f32; 2]>> {
    let mut outlines = Vec::new();
    let mut outline: Vec<[f32; 2]> = Vec::new();
    for command in commands {
        let from = outline.last().copied().unwrap_or_default();
        let mut curve = |through: &dyn Fn(f32) -> [f32; 2]| {
            outline.extend((1..=16).map(|step| through(step as f32 / 16.0)));
        };
        match *command {
            VectorPathCommand::MoveTo { x, y } => outline = vec![[x, y]],
            VectorPathCommand::LineTo { x, y } => outline.push([x, y]),
            VectorPathCommand::QuadTo { x1, y1, x, y } => curve(&|t| {
                let s = 1.0 - t;
                [(0, x1, x), (1, y1, y)]
                    .map(|(axis, a, b)| s * s * from[axis] + 2.0 * s * t * a + t * t * b)
            }),
            VectorPathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => curve(&|t| {
                let s = 1.0 - t;
                [(0, x1, x2, x), (1, y1, y2, y)].map(|(axis, a, b, c)| {
                    s * s * s * from[axis]
                        + 3.0 * s * s * t * a
                        + 3.0 * s * t * t * b
                        + t * t * t * c
                })
            }),
            VectorPathCommand::Close => outlines.push(std::mem::take(&mut outline)),
        }
    }
    outlines
}

#[test]
fn overlapping_outlines_cut_no_holes_into_each_other() {
    let mut filled = 0;
    pictures_of([1_280.0, 720.0], &[1.0], |picture, _| {
        for path in picture.vector_paths() {
            if path.fill.is_none() {
                continue;
            }
            assert_eq!(path.fill_rule, FillRule::NonZero);
            let turns: Vec<_> = closed_outlines(path.commands)
                .iter()
                .map(|outline| turning(outline))
                .filter(|area| area.abs() > 0.05)
                .collect();
            assert!(
                turns.iter().all(|area| *area > 0.0) || turns.iter().all(|area| *area < 0.0),
                "{turns:?}: {:?}",
                path.commands
            );
            filled += 1;
        }
    });
    assert!(filled > 1_000);
}

#[test]
fn built_in_and_external_modules_run_alike_within_tight_limits() {
    let compiled = shipped_theme_wasm("orangery").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    assert!(interface
        .imports
        .iter()
        .all(|(module, _)| module == HOST_MODULE));
    let strict = AssetDecodeBudgets::STRICT_UNTRUSTED;
    assert!(compiled.bytes.len() as u64 <= strict.max_wasm_bytes);
    assert!(compiled.bytes.len() < 64 * 1024, "{}", compiled.bytes.len());
    let theme = named("orangery").unwrap();
    let bundle = theme.bundle.unwrap();
    assert!(bundle.assets.is_empty() && bundle.materials.is_empty());
    let wasm = bundle.wasm.unwrap();
    assert_eq!(wasm.origin, WasmOriginPolicy::BuiltIn);
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert!(wasm.max_memory_bytes <= 524_288);
    assert!(interface.memory_pages as u64 * 65_536 <= wasm.max_memory_bytes as u64);
    println!(
        "orangery.wasm: {} bytes, {} pages",
        compiled.bytes.len(),
        interface.memory_pages
    );

    let mut desks =
        [built_in(), external()].map(|world| Desk::new(world, &[DISPLAY], &gap(390.0, 560.0)));
    for windows in [
        gap(390.0, 560.0),
        vec![],
        vec![window(1, [0.0, 0.0, 700.0, 500.0])],
        gap(730.0, 900.0),
    ] {
        for frame in 0..14 {
            let [ours, theirs] = desks.each_mut().map(|desk| {
                desk.runner.set_window_rects(&windows);
                desk.tick(240.0);
                (desk.picture(), desk.runner.step_fuel_used(), desk.wake())
            });
            assert!(drawn(&ours.0) == drawn(&theirs.0), "frame {frame}");
            assert_eq!(ours.0.fuel_used, theirs.0.fuel_used);
            assert_eq!((ours.1, ours.2), (theirs.1, theirs.2));
            assert!(!ours.0.decorations.is_empty());
            let mut layers = ours.0.decorations.iter().map(|drawn| drawn.layer);
            assert!(layers.all(|layer| layer == DecorationLayer::Background));
        }
    }
}

#[test]
fn it_shows_and_wakes_for_nothing_where_the_person_wants_none() {
    let normal = policy(NORMAL, SandboxPlanePolicy::Normal);
    let with = |change: fn(&mut AccessibilityOverrides)| {
        let mut accessibility = NORMAL;
        change(&mut accessibility);
        policy(accessibility, SandboxPlanePolicy::Normal)
    };
    let shown = |desk: &Desk| {
        desk.request(1, DISPLAY, 1.0);
        let picture = desk.runner.latest_snapshot(1);
        picture.map_or(0, |picture| picture.decorations.len())
    };
    for silent in [
        with(|a| a.reduce_motion = true),
        with(|a| a.high_contrast = true),
        with(|a| a.screen_effects_off = true),
        policy(NORMAL, SandboxPlanePolicy::ExclusiveLock),
    ] {
        // At rest, the same picture is back at once.
        let mut desk = Desk::new(built_in(), &[DISPLAY], &gap(390.0, 560.0));
        desk.settle(FRAME_MS);
        let rest = desk.picture();
        desk.runner.set_policy(silent);
        assert_eq!(shown(&desk), 0, "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        let steps = desk.runner.call_counts().steps;
        desk.tick(10_000.0);
        assert_eq!(desk.runner.call_counts().steps, steps, "{silent:?}");
        desk.runner.set_policy(normal);
        desk.settle(FRAME_MS);
        assert!(drawn(&desk.picture()) == drawn(&rest), "{silent:?}");

        // Half grown it stops, and goes on by itself from where it was.
        desk.rearrange(&gap(730.0, 900.0));
        for _ in 0..90 {
            desk.tick(FRAME_MS);
        }
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        let halfway = foliage(&desk.picture());
        assert!(halfway.len() > foliage(&rest).len());
        desk.runner.set_policy(silent);
        assert_eq!(shown(&desk), 0, "{silent:?}");
        desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        let steps = desk.runner.call_counts().steps;
        desk.tick(600_000.0);
        assert_eq!(desk.runner.call_counts().steps, steps, "{silent:?}");
        desk.runner.set_policy(normal);
        assert_eq!(desk.wake(), WorldWakeState::Immediate, "{silent:?}");
        assert_eq!(foliage(&desk.picture()), halfway, "{silent:?}");
        // Ten minutes have passed, of which it grows no more than a moment.
        desk.tick(FRAME_MS);
        assert!(foliage(&desk.picture()).len() <= halfway.len() + 1);
        assert!(desk.settle(FRAME_MS) > 3.0 * JOINT_MS, "{silent:?}");
        let grown = foliage(&desk.picture());
        assert!(grown.len() > halfway.len(), "{silent:?}");

        // Windows that moved meanwhile are seen once the picture is back.
        desk.runner.set_policy(silent);
        desk.rearrange(&[window(1, [620.0, 0.0, 1_280.0, 480.0])]);
        assert_eq!(shown(&desk), 0, "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        desk.runner.set_policy(normal);
        assert_eq!(desk.wake(), WorldWakeState::Immediate, "{silent:?}");
        desk.tick(FRAME_MS);
        desk.settle(FRAME_MS);
        let moved = foliage(&desk.picture());
        assert!(!fresh(&grown, &moved).is_empty(), "{silent:?}");
    }
}

#[test]
fn a_display_that_arrives_while_effects_are_off_has_its_tree_afterwards() {
    let mut desk = Desk::new(built_in(), &[], &[]);
    desk.runner.set_policy(policy(
        AccessibilityOverrides {
            screen_effects_off: true,
            ..NORMAL
        },
        SandboxPlanePolicy::Normal,
    ));
    desk.place(1, DISPLAY);
    desk.tick(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    desk.runner
        .set_policy(policy(NORMAL, SandboxPlanePolicy::Normal));
    desk.tick(FRAME_MS);
    desk.settle(FRAME_MS);
    assert_eq!(foliage(&desk.picture()).len(), FULL);
}

/// The mean colour of the pixels around `x`, `y`.
fn colour(pixels: &[u8], x: usize, y: usize) -> [f32; 3] {
    let mut sum = [0.0; 3];
    for (dx, dy) in (0..5).flat_map(|dx| (0..5).map(move |dy| (dx, dy))) {
        let at = ((y + dy - 2) * 1_280 + x + dx - 2) * 4;
        for (sum, channel) in sum.iter_mut().zip(&pixels[at..at + 3]) {
            *sum += f32::from(*channel) / 25.0;
        }
    }
    sum
}

#[test]
fn sun_shade_and_tree_look_alike_on_every_tier() {
    let mut desk = Desk::new(
        built_in(),
        &[DISPLAY],
        &[window(1, [700.0, 0.0, 1_280.0, 200.0])],
    );
    desk.settle(FRAME_MS);
    let picture = desk.picture();
    let mut tree = SceneTree::new(SceneId(7));
    let root = NodeId(1);
    let group = NodeKind::Group {
        transform: Transform3D::IDENTITY,
        clip: None,
        opacity: 1.0,
        tile_cache: TileCacheHint::Auto,
        children: picture.decorations.iter().map(|d| d.node.id).collect(),
    };
    for drawn in &picture.decorations {
        tree.upsert_node(drawn.node.clone()).unwrap();
    }
    tree.upsert_node(SceneNode::new(root, group)).unwrap();
    tree.set_root(Some(root)).unwrap();
    let mut frames = Vec::new();
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let config = SceneRendererConfig {
            allow_software_vulkan: true,
            pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
            ..SceneRendererConfig::default()
        };
        let mut renderer = SceneRenderer::with_tier(tier, config).unwrap();
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [1_280, 720])
            .unwrap();
        // The same pane left and right of the middle, in the sun and in the shade.
        let light = |x: usize| colour(&frame.pixels, x, 250).iter().sum::<f32>();
        assert!(light(560) > light(720) + 60.0, "{tier:?}");
        // The tub's soil, and the trunk's bark above it.
        let [red, green, _] = colour(&frame.pixels, 600, 583);
        assert!(red > green && red < 110.0, "{tier:?}: {red} {green}");
        frames.push((tier, frame.pixels));
    }
    let (_, reference) = &frames[0];
    for (tier, pixels) in &frames[1..] {
        let apart: u64 = reference
            .iter()
            .zip(pixels)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        let mean = apart as f64 / reference.len() as f64;
        assert!(mean < 2.0, "{tier:?} differs by {mean} a channel");
    }
}
