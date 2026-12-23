//! Murmuration's world module: where its flock settles and how it gets there, read from what the
//! module draws, what that costs, and that it is an ordinary theme's module in every respect.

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

const NAME: &str = "murmuration";
const DISPLAY: [f32; 4] = [0.0, 0.0, 1920.0, 1080.0];
const BIRDS: usize = 224;
const FEATHERS: [u8; 3] = [0x13, 0x0e, 0x29];
const RED: [u8; 3] = [0xb1, 0x28, 0x27];
/// The commands of one bird's outline.
const OUTLINE: usize = 7;
const FRAME_MS: f64 = 1_000.0 / 144.0;
/// How long a flight takes, and how long the flock keeps to one turn.
const FLIGHT_MS: f64 = 2_920.0;
const TURN_MS: f64 = 112.0;

const NORMAL: AccessibilityOverrides = AccessibilityOverrides {
    high_contrast: false,
    reduce_motion: false,
    screen_effects_off: false,
};

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig::default()).unwrap()
}

fn renderer(tier: RenderTier) -> SceneRenderer {
    let config = SceneRendererConfig {
        allow_software_vulkan: true,
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    };
    SceneRenderer::with_tier(tier, config)
        .unwrap_or_else(|error| panic!("{tier:?} must be available: {error:#}"))
}

fn built_in() -> WorldVmFactory {
    let prepared = prepare_shipped_bundle(NAME, &worker(), &mut renderer(RenderTier::Cpu)).unwrap();
    assert_eq!(prepared.trust, WasmTrustContext::BuiltInTheme);
    assert!(prepared.module.is_none() && prepared.materials.is_empty());
    prepared.world_module.expect("the bundle ships a world")
}

/// The same files as a theme of a repository the person added, under another name.
fn from_a_repository() -> WorldVmFactory {
    let compiled = shipped_theme_wasm(NAME).unwrap();
    let mut theme = named(NAME).unwrap();
    theme.name = "somebody-elses-starlings".to_owned();
    let wasm = theme.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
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
    let source = shipped_bundle_source(NAME).unwrap();
    let prepared = ThemeBundleLoader::prepare(
        theme,
        trust,
        &source,
        &worker(),
        &mut renderer(RenderTier::Cpu),
    )
    .unwrap();
    assert_eq!(prepared.trust, trust);
    prepared.world_module.expect("the bundle ships a world")
}

fn policy(accessibility: AccessibilityOverrides, plane_policy: SandboxPlanePolicy) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        plane_policy,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

fn windows(rects: &[[f32; 4]]) -> Vec<AnonymizedWindowRect> {
    (1..)
        .zip(rects)
        .map(|(id, &rect)| AnonymizedWindowRect {
            id,
            rect,
            focused: id == 1,
        })
        .collect()
}

/// A running world, fed as the broker feeds it, on a clock of the test's own.
struct Desk {
    runner: WorldVmRunner,
    now: f64,
    most_step: u64,
}

impl Desk {
    fn new(factory: WorldVmFactory, displays: &[[f32; 4]], rects: &[[f32; 4]]) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(policy(NORMAL, SandboxPlanePolicy::Normal));
        runner.install(Some(factory));
        let mut desk = Self {
            runner,
            now: 1_000.0,
            most_step: 0,
        };
        for (output_id, bounds) in (1..).zip(displays) {
            desk.arrange(output_id, *bounds);
        }
        desk.runner.set_window_rects(&windows(rects));
        desk.tick(0.0);
        desk
    }

    fn arrange(&self, output_id: u32, bounds: [f32; 4]) {
        assert!(self.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id,
            bounds,
            scale: 1.0,
        }));
    }

    fn tick(&mut self, ms: f64) {
        self.now += ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        self.most_step = self.most_step.max(self.runner.step_fuel_used());
    }

    /// Lets time pass in steps no longer than the world makes up for at once.
    fn pass(&mut self, ms: f64) {
        let steps = (ms / 100.0).ceil();
        for _ in 0..steps as usize {
            self.tick(ms / steps);
        }
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    /// Puts the windows elsewhere at once, and lets a frame pass.
    fn show(&mut self, rects: &[[f32; 4]]) {
        self.runner.set_window_rects(&windows(rects));
        self.tick(FRAME_MS);
    }

    /// Runs every frame the world asks for, and answers how long it took.
    fn settle(&mut self, frame_ms: f64) -> f64 {
        let began = self.now;
        loop {
            match self.wake() {
                WorldWakeState::Idle => return self.now - began,
                WorldWakeState::Immediate => self.tick(frame_ms),
                WorldWakeState::AfterMs(ms) => {
                    assert!(ms > 0);
                    self.tick(f64::from(ms));
                }
            }
            assert!(self.now - began < 10_000.0, "the flock never comes to rest");
        }
    }

    fn request(&self, output_id: u32, [x, y, width, height]: [f32; 4], scale: f32) {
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
        let stats = &picture.stats;
        assert_eq!(stats.stripped_over_budget, 0, "{display:?} at {scale}");
        assert_eq!(stats.stripped_offscreen, 0, "{display:?} at {scale}");
        assert_eq!(stats.stripped_disallowed_layer, 0);
        assert_eq!(stats.stripped_forbidden_kind, 0);
        assert_eq!(stats.kept, picture.decorations.len());
        assert!(picture
            .decorations
            .iter()
            .all(|drawn| drawn.layer == DecorationLayer::Background));
        picture
    }

    fn picture(&self) -> Arc<OutputSnapshot> {
        self.picture_on(1, DISPLAY, 1.0)
    }

    fn flock(&self) -> Vec<[f32; 2]> {
        flock(&self.picture())
    }

    fn draws_nothing(&self) -> bool {
        self.request(1, DISPLAY, 1.0);
        self.runner
            .latest_snapshot(1)
            .is_none_or(|picture| picture.decorations.is_empty())
    }
}

fn bytes([r, g, b, _]: [f32; 4]) -> [u8; 3] {
    [r, g, b].map(|channel| (channel * 255.0).round() as u8)
}

/// Where every bird of a picture is, the red one first and the others from left to right.
fn flock(picture: &OutputSnapshot) -> Vec<[f32; 2]> {
    let mut red = Vec::new();
    let mut dark = Vec::new();
    for path in picture.vector_paths() {
        let Some(VectorFill::Solid(fill)) = path.fill else {
            continue;
        };
        let birds = match bytes(fill.0) {
            FEATHERS => &mut dark,
            RED => &mut red,
            _ => continue,
        };
        let (outlines, rest) = path.commands.as_chunks::<OUTLINE>();
        assert!(rest.is_empty());
        for outline in outlines {
            // From one wingtip to the other, and the beak in the middle.
            let (
                VectorPathCommand::MoveTo { x: left, .. },
                VectorPathCommand::LineTo { x, y: beak },
                VectorPathCommand::QuadTo { x: right, .. },
            ) = (outline[0], outline[2], outline[4])
            else {
                panic!("not a bird: {outline:?}");
            };
            birds.push([x, beak + 0.22 * (right - left) * 0.5]);
        }
    }
    assert_eq!(red.len(), 1);
    dark.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    red.extend(dark);
    red
}

fn drawn(picture: &OutputSnapshot) -> Vec<NodeKind> {
    let nodes = picture.decorations.iter();
    nodes.map(|drawn| drawn.node.kind.clone()).collect()
}

/// Whether `bird` is over a window grown by `by`.
fn over([x, y]: [f32; 2], [left, top, width, height]: [f32; 4], by: f32) -> bool {
    x > left - by && x < left + width + by && y > top - by && y < top + height + by
}

/// The same places, whichever bird is where.
fn alike(a: &[[f32; 2]], b: &[[f32; 2]], within: f32) -> bool {
    let near = |one: &[f32; 2], other: &[f32; 2]| {
        (one[0] - other[0]).abs() <= within && (one[1] - other[1]).abs() <= within
    };
    a.len() == b.len()
        && a.iter().all(|one| b.iter().any(|other| near(one, other)))
        && b.iter().all(|one| a.iter().any(|other| near(one, other)))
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
fn a_repository_s_copy_flies_exactly_as_the_built_in_theme_does() {
    let compiled = shipped_theme_wasm(NAME).expect("the module is compiled from wasm-src");
    let interface = read_interface(compiled.bytes).unwrap();
    assert!(interface
        .imports
        .iter()
        .all(|(host, _)| host == HOST_MODULE));
    assert!((compiled.bytes.len() as u64) < AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes);
    println!(
        "{NAME}.wasm: {} bytes, {} pages",
        compiled.bytes.len(),
        interface.memory_pages
    );
    // Its birds' memory starts out empty, and is not shipped.
    assert!(compiled.bytes.len() < 64 * 1024);

    let bundle = named(NAME).unwrap().bundle.unwrap();
    assert!(bundle.assets.is_empty() && bundle.materials.is_empty());
    let wasm = bundle.wasm.unwrap();
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert!(wasm.max_memory_bytes <= 524_288);
    assert!(interface.memory_pages as u64 * 65_536 <= u64::from(wasm.max_memory_bytes));

    let (own, other) = (built_in(), from_a_repository());
    let limits = |factory: &WorldVmFactory| {
        let config = factory.config();
        (config.max_fuel_per_frame, config.max_memory_bytes)
    };
    assert_eq!(limits(&own), limits(&other));
    assert_eq!(limits(&own).0, wasm.max_fuel_per_frame);

    let mut desks = [own, other].map(|world| Desk::new(world, &[DISPLAY], &[]));
    let layouts: [&[[f32; 4]]; 3] = [
        &[[770.0, 150.0, 380.0, 710.0]],
        &[[200.0, 90.0, 500.0, 600.0], [1_200.0, 200.0, 420.0, 500.0]],
        &[],
    ];
    for rects in layouts {
        for desk in &mut desks {
            desk.show(rects);
        }
        for _ in 0..6 {
            let [ours, theirs] = desks.each_mut().map(|desk| {
                desk.tick(97.0);
                (desk.picture(), desk.runner.step_fuel_used())
            });
            assert_eq!(drawn(&ours.0), drawn(&theirs.0));
            assert_eq!((ours.0.fuel_used, ours.1), (theirs.0.fuel_used, theirs.1));
            assert_eq!(flock(&ours.0).len(), BIRDS);
        }
    }
}

#[test]
fn the_flock_splits_around_a_window_rebalances_and_reunites() {
    let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
    // It hangs in the sky at once, and nothing moves.
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let whole = desk.flock();
    assert_eq!(whole.len(), BIRDS);
    assert!(whole.iter().all(|[_, y]| *y > 0.0 && *y < 800.0));

    let left_of = |flock: &[[f32; 2]], window: [f32; 4]| {
        let left = flock.iter().filter(|bird| bird[0] < window[0]);
        left.count()
    };
    let middle = [790.0, 90.0, 340.0, 800.0];
    desk.show(&[middle]);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    let took = desk.settle(FRAME_MS);
    assert!(
        (FLIGHT_MS..FLIGHT_MS + 2.0 * FRAME_MS).contains(&took),
        "{took}"
    );
    let halves = desk.flock();
    assert!(halves.iter().all(|&bird| !over(bird, middle, 20.0)));
    let left = left_of(&halves, middle);
    assert!(left.abs_diff(BIRDS / 2) <= BIRDS / 10, "{left}");

    // The larger part goes where there is more sky.
    let aside = [480.0, 90.0, 340.0, 800.0];
    desk.show(&[aside]);
    desk.settle(FRAME_MS);
    let uneven = desk.flock();
    assert!(uneven.iter().all(|&bird| !over(bird, aside, 20.0)));
    let left = left_of(&uneven, aside);
    assert!(left > 0 && left < BIRDS * 2 / 5, "{left}");

    // Without the window all are where they were.
    desk.show(&[]);
    desk.settle(FRAME_MS);
    assert!(alike(&desk.flock(), &whole, 0.01));

    // A window that fills the display leaves them where it hides them, asleep.
    desk.show(&[DISPLAY]);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert!(alike(&desk.flock(), &whole, 0.01));
}

#[test]
fn birds_fly_around_a_window_and_pass_behind_it_only_when_it_shuts_the_way() {
    let rest_left = [780.0, 0.0, 1_140.0, 1_046.0];
    for (window, shut) in [
        ([840.0, 240.0, 240.0, 560.0], false),
        ([840.0, 0.0, 240.0, 1_080.0], true),
    ] {
        // Everybody on the left, then the right half opens behind a window between.
        let mut desk = Desk::new(built_in(), &[DISPLAY], &[rest_left]);
        assert!(desk.flock().iter().all(|bird| bird[0] < 780.0));
        desk.show(&[window]);
        let mut hidden = false;
        let mut crossed = 0;
        while desk.wake() != WorldWakeState::Idle {
            let flock = desk.flock();
            hidden |= flock.iter().any(|&bird| over(bird, window, -6.0));
            crossed = flock.iter().filter(|bird| bird[0] > 1_080.0).count();
            desk.tick(4.0 * FRAME_MS);
        }
        assert!(crossed > BIRDS / 4, "{crossed}");
        assert_eq!(hidden, shut, "{window:?}");
    }
}

/// The broker tells of every window that moved with one frame in an event of its own, all of them
/// at the same time. The flock makes room for all of them in one turn.
#[test]
fn windows_told_of_at_one_moment_turn_the_flock_once() {
    let from = [[200.0, 100.0, 400.0, 500.0], [1_300.0, 100.0, 400.0, 500.0]];
    let to = [[700.0, 100.0, 300.0, 700.0], [1_000.0, 100.0, 300.0, 700.0]];
    let mut pictures = Vec::new();
    for backwards in [false, true] {
        let mut desk = Desk::new(built_in(), &[DISPLAY], &from);
        let mut moved = windows(&to);
        if backwards {
            moved.reverse();
        }
        for window in &moved {
            assert!(desk.runner.push_event(WorldEvent::WindowMoved {
                window_id: window.id,
                rect: window.rect,
                velocity: [0.0; 2],
                timestamp_ms: desk.now,
            }));
        }
        desk.runner.set_window_rects(&moved);
        desk.tick(FRAME_MS);
        let took = desk.settle(FRAME_MS);
        assert!(took < FLIGHT_MS + 2.0 * FRAME_MS, "one turn, not {took}");
        let flock = desk.flock();
        let clear = |bird: &[f32; 2]| to.iter().all(|&window| !over(*bird, window, 20.0));
        assert!(flock.iter().all(clear));
        pictures.push(drawn(&desk.picture()));
        // Told of again in another order, they have not moved.
        let mut again = moved.clone();
        again.reverse();
        desk.runner.set_window_rects(&again);
        desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
    }
    assert_eq!(pictures[0], pictures[1]);
}

#[test]
fn a_drag_turns_the_flock_in_mid_air_without_a_jump() {
    let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
    let mut before = desk.flock();
    let mut farthest = 0.0f32;
    // Dragged right for a second, by a little every frame, and then let go.
    for frame in 0..500u32 {
        let along = 4.0 * frame.min(144) as f32;
        desk.show(&[[300.0 + along, 120.0, 420.0, 640.0]]);
        let now = desk.flock();
        // However it turned, the red bird goes on from where it was.
        let step = (now[0][0] - before[0][0]).hypot(now[0][1] - before[0][1]);
        farthest = farthest.max(step);
        before = now;
    }
    println!("{NAME}: the red bird flies at most {farthest} px a frame");
    assert!(farthest > 1.0 && farthest < 20.0, "{farthest}");
    let last = desk.settle(FRAME_MS) + (500.0 - 144.0) * FRAME_MS;
    assert!(last <= FLIGHT_MS + TURN_MS + 3.0 * FRAME_MS, "{last}");

    // A nudge moves nobody.
    let rest = desk.flock();
    desk.show(&[[300.0 + 576.0 + 8.0, 116.0, 420.0, 640.0]]);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert_eq!(desk.flock(), rest);
}

#[test]
fn a_flight_ends_alike_at_every_rate_and_then_the_world_sleeps() {
    let window = [[1_100.0, 80.0, 500.0, 700.0]];
    let mut rests = Vec::new();
    for hz in [24.0, 60.0, 165.0, 240.0] {
        let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
        desk.show(&window);
        desk.settle(1_000.0 / hz);
        rests.push(drawn(&desk.picture()));
        let calls = desk.runner.call_counts();
        for _ in 0..40 {
            desk.tick(5_000.0);
            desk.picture();
        }
        assert_eq!(desk.runner.call_counts(), calls);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
    }
    assert!(rests.windows(2).all(|pair| pair[0] == pair[1]));
}

/// Slivers of windows hide nothing and stand in nobody's way, however many there are.
#[test]
fn windows_too_small_to_see_neither_move_the_flock_nor_stop_the_world() {
    let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
    let whole = desk.flock();
    for size in [f32::from_bits(1), 1e-38, 1e-25, 1e-3, 0.5] {
        for count in [1, 63, 64] {
            desk.show(&vec![[0.0, 0.0, size, size]; count]);
            assert_eq!(desk.wake(), WorldWakeState::Idle, "{count} of {size}");
            assert_eq!(desk.flock(), whole);
        }
    }
    // Nor do they hide one that can be seen.
    let window = [790.0, 90.0, 340.0, 800.0];
    let mut rects = vec![[0.0, 0.0, 1e-25, 1e-25]; 63];
    rects.push(window);
    desk.show(&rects);
    desk.settle(FRAME_MS);
    assert!(desk.flock().iter().all(|&bird| !over(bird, window, 20.0)));
}

/// The host tells of the focused window first, so its order changes with the focus.
#[test]
fn the_flock_follows_each_window_whichever_has_the_focus() {
    let rects = [
        [100.0, 100.0, 400.0, 300.0],
        [101.0, 500.0, 400.0, 300.0],
        [1_300.0, 100.0, 400.0, 500.0],
    ];
    let mut desk = Desk::new(built_in(), &[DISPLAY], &rects);
    let rest = desk.flock();
    let mut told = windows(&rects);
    for _ in 0..3 {
        told.rotate_left(1);
        desk.runner.set_window_rects(&told);
        desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        assert_eq!(desk.flock(), rest);
    }
    // A nudge that puts the first window right of the second moves nobody.
    let mut nudged = rects;
    nudged[0][0] += 3.0;
    desk.show(&nudged);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    // One window that joins another leaves its own place free, and the other way round.
    let beside = [105.0, 105.0, 400.0, 300.0];
    let (apart, joined) = ([rects[0], rects[2]], [rects[0], beside]);
    for (from, to) in [(apart, joined), (joined, apart)] {
        let mut desk = Desk::new(built_in(), &[DISPLAY], &from);
        desk.show(&to);
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        desk.settle(FRAME_MS);
        let clear = |bird: &[f32; 2]| to.iter().all(|&window| !over(*bird, window, 20.0));
        assert!(desk.flock().iter().all(clear));
    }
}

/// Everything at once: eight displays, plugged in anew again and again, windows on all of them
/// that change their order and places, and as many events as a step is ever told of.
#[test]
fn the_worst_storm_of_events_leaves_fuel_to_spare() {
    let at = |index: usize| {
        let (column, row) = ((index % 4) as f32, (index / 4) as f32);
        [column * 1_920.0, row * 1_080.0, 1_920.0, 1_080.0]
    };
    // Each reaches over every display, and none hides another.
    let spanning: Vec<[f32; 4]> = (0..64)
        .map(|n| {
            let n = n as f32;
            [n * 9.0, 60.0 + n * 7.0, 7_000.0 + n * 9.0, 1_300.0]
        })
        .collect();
    // Low ones across all displays, which leave the flocks room above and below.
    let bars: Vec<[f32; 4]> = (0..64)
        .map(|n| {
            let row = (n / 32) as f32 * 1_080.0;
            [
                n as f32 % 32.0 * 3.0,
                row + 300.0 + (n % 32) as f32,
                7_500.0,
                60.0,
            ]
        })
        .collect();
    // Eight on each display, with ways between.
    let spread: Vec<[f32; 4]> = (0..64)
        .map(|n| {
            let [x, y, ..] = at(n % 8);
            let (column, row) = ((n / 8 % 4) as f32, (n / 32) as f32);
            [
                x + 60.0 + column * 460.0,
                y + 80.0 + row * 420.0,
                260.0,
                220.0,
            ]
        })
        .collect();
    let wasm = named(NAME).unwrap().bundle.unwrap().wasm.unwrap();
    let displays: Vec<[f32; 4]> = (0..8).map(at).collect();
    let mut desk = Desk::new(built_in(), &displays, &spread);
    desk.runner.set_policy(WorldPolicy {
        pointer_withheld: false,
        ..policy(NORMAL, SandboxPlanePolicy::Normal)
    });
    let mut turned = false;
    for round in 0..36usize {
        let mut told = windows([&spanning, &spread, &bars][round % 3]);
        for window in &mut told {
            window.rect[0] += 40.0 * (round % 4) as f32;
        }
        for step in 0..10 {
            // The focus goes round, and the windows never stop.
            told.rotate_left(17);
            if step % 2 == 1 {
                told.reverse();
            }
            for window in &mut told {
                window.rect[1] += 4.0;
            }
            desk.runner.set_window_rects(&told);
            for window in &told {
                desk.runner.push_event(WorldEvent::WindowMoved {
                    window_id: window.id,
                    rect: window.rect,
                    velocity: [1.0; 2],
                    timestamp_ms: desk.now,
                });
            }
            // Each click is told on its own, where moves of one window become one: with the
            // displays, all the events there is room for.
            for click in 0..184u32 {
                assert!(desk.runner.push_event(WorldEvent::PointerButton {
                    button: 1 + click / 2 % 3,
                    pressed: click % 2 == 0,
                    pos: [5.0; 2],
                    timestamp_ms: desk.now,
                }));
            }
            // Every other round all displays are plugged in anew, while flocks are turning.
            if round % 2 == 0 && step == 3 + round % 5 {
                for index in 0..8 {
                    let [x, y, width, height] = at(index ^ ((round / 2) & 1));
                    let height = height - (round % 5) as f32 * 9.0;
                    desk.arrange(index as u32 + 1, [x, y, width, height]);
                }
            }
            desk.tick(29.0);
            turned |= desk.runner.step_fuel_used() > 300_000;
        }
    }
    println!("{NAME}: {} fuel at most in a storm", desk.most_step);
    assert!(turned, "flocks turned meanwhile");
    assert!(desk.most_step <= wasm.max_fuel_per_frame * 3 / 4);
    desk.settle(FRAME_MS);
}

/// A sequence that looks random and is the same every time.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: u64) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % limit) as f32
    }
}

const ULTRAWIDE: [f32; 4] = [0.0, 0.0, 5_120.0, 1_440.0];

#[test]
fn no_desk_uses_more_than_three_quarters_of_its_fuel() {
    let wasm = named(NAME).unwrap().bundle.unwrap().wasm.unwrap();
    assert!(wasm.max_fuel_per_frame <= 1_200_000);
    let most = wasm.max_fuel_per_frame * 3 / 4;

    let four = [
        DISPLAY,
        [1_920.0, 0.0, 1_920.0, 1_080.0],
        [0.0, 1_080.0, 1_920.0, 1_080.0],
        [1_920.0, 1_080.0, 1_920.0, 1_080.0],
    ];
    let mut random = Numbers(11);
    let mut scattered = |wide: f32, high: f32, largest: u64| -> Vec<[f32; 4]> {
        (0..64)
            .map(|_| {
                let place = [random.below(wide as u64), random.below(high as u64)];
                let size = [random.below(largest), random.below(largest)];
                [place[0], place[1], 20.0 + size[0], 20.0 + size[1]]
            })
            .collect()
    };
    let maximized: Vec<[f32; 4]> = (0..64)
        .map(|n| {
            let [x, y, width, height] = four[n % 4];
            [x, y, width, height - 34.0]
        })
        .collect();
    let all_on_one = vec![[0.0, 0.0, 1_920.0, 1_046.0]; 64];
    // Every one of them stands free, with ways between.
    let grid = |display: [f32; 4]| -> Vec<[f32; 4]> {
        let step = [display[2] / 8.0, display[3] / 8.0];
        (0..64)
            .map(|n| {
                let [x, y] = [(n % 8) as f32 * step[0], (n / 8) as f32 * step[1]];
                [x + 20.0, y + 20.0, step[0] * 0.3, step[1] * 0.3]
            })
            .collect()
    };
    let columns: Vec<[f32; 4]> = (0..64)
        .map(|n| {
            [
                n as f32 * 28.0 + 20.0,
                40.0 + (n % 3) as f32 * 90.0,
                3.0,
                500.0,
            ]
        })
        .collect();
    let mut layouts = vec![
        Vec::new(),
        maximized,
        all_on_one,
        grid([0.0, 0.0, 3_840.0, 2_160.0]),
        grid(DISPLAY),
        columns,
        grid(ULTRAWIDE),
    ];
    for largest in [90, 300, 700] {
        layouts.push(scattered(3_840.0, 2_160.0, largest));
        layouts.push(scattered(1_920.0, 1_080.0, largest));
        layouts.push(scattered(5_120.0, 1_440.0, largest));
    }

    for displays in [&four[..], &[ULTRAWIDE], &[[0.0, 0.0, 7_680.0, 2_160.0]]] {
        let mut desk = Desk::new(built_in(), displays, &[]);
        let first = desk.most_step;
        let mut picture = (0, 0);
        let mut dearest = (0, 0);
        // Every layout follows every other in mid-flight, and once in the order given.
        for turn in 0..layouts.len() * 2 {
            let rects = &layouts[(turn * (1 + turn / layouts.len())) % layouts.len()];
            desk.runner.set_window_rects(&windows(rects));
            for _ in 0..5 {
                desk.tick(65.0);
                dearest = dearest.max((desk.runner.step_fuel_used(), turn));
                for (output_id, display) in (1..).zip(displays) {
                    let scale = if turn % 2 == 0 { 1.0 } else { 3.0 };
                    let drawn = desk.picture_on(output_id, *display, scale);
                    picture = picture.max((drawn.fuel_used, turn));
                }
            }
        }
        let step = dearest.0.max(first);
        println!(
            "{NAME}.wasm on {} displays: {first} fuel the first step, {dearest:?} the dearest, \
             {picture:?} the dearest picture, of {}",
            displays.len(),
            wasm.max_fuel_per_frame
        );
        assert!(step.max(picture.0) <= most, "{step}, {picture:?}");
    }

    // As many windows as the host tells of, each filling one of four displays, from the start.
    let mut desk = Desk::new(built_in(), &four, &layouts[1]);
    // A display drawn before its flock's step shows it all the same.
    assert_eq!(flock(&desk.picture_on(4, four[3], 1.0)).len(), BIRDS);
    desk.settle(FRAME_MS);
    desk.show(&[]);
    desk.settle(FRAME_MS);
    assert!(desk.most_step <= most);
}

#[test]
fn a_ninth_display_shows_the_estuary_and_takes_no_flock_from_another() {
    let at = |index: usize| {
        let (column, row) = ((index % 4) as f32, (index / 4) as f32);
        [column * 1_280.0, row * 720.0, 1_280.0, 720.0]
    };
    let displays: Vec<[f32; 4]> = (0..11).map(at).collect();
    let mut desk = Desk::new(built_in(), &displays, &[]);
    // One new flock appears in each step.
    assert!(desk.settle(FRAME_MS) < 9.0 * FRAME_MS);
    let birds = |desk: &Desk, index: usize| {
        let picture = desk.picture_on(index as u32 + 1, displays[index], 1.0);
        assert!(picture.decorations.len() > 200, "display {index}");
        let paths = picture.vector_paths();
        paths
            .iter()
            .filter(|path| matches!(path.fill, Some(VectorFill::Solid(c)) if bytes(c.0) == RED))
            .count()
    };
    let expected = |index: usize| usize::from(index < 8);
    // Drawn over and over, and told of again, all of them stay as they are and asleep.
    for _ in 0..3 {
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        for index in 0..displays.len() {
            assert_eq!(birds(&desk, index), expected(index), "display {index}");
        }
        for (index, bounds) in displays.iter().enumerate() {
            desk.arrange(index as u32 + 1, *bounds);
        }
        desk.tick(FRAME_MS);
    }
    // A window on every display turns every flock, and all of them come to rest.
    let rects: Vec<[f32; 4]> = displays
        .iter()
        .map(|[x, y, ..]| [x + 400.0, y + 60.0, 300.0, 500.0])
        .collect();
    desk.show(&rects);
    let took = desk.settle(FRAME_MS);
    // One flock after another, in two steps each.
    assert!(took < FLIGHT_MS + 18.0 * FRAME_MS, "{took}");
    for index in 0..displays.len() {
        assert_eq!(birds(&desk, index), expected(index), "display {index}");
    }

    // A display that takes another's place takes its sky.
    desk.arrange(20, [0.0, 0.0, 1_280.0, 700.0]);
    desk.tick(FRAME_MS);
    let picture = desk.picture_on(20, [0.0, 0.0, 1_280.0, 700.0], 1.0);
    assert_eq!(flock(&picture).len(), BIRDS);
}

/// The host tells of displays in whole logical pixels and draws them in parts of those, and may
/// draw one before it tells of any.
#[test]
fn a_display_has_its_flock_at_fractional_scales_and_before_it_is_told_of() {
    // 2560 by 1440 device pixels at 150 %.
    let (told, asked) = ([0.0, 0.0, 1_707.0, 960.0], [0.0, 0.0, 2_560.0 / 1.5, 960.0]);
    let beside = [1_707.0, 0.0, 1_920.0, 1_080.0];
    let window = [700.0, 60.0, 300.0, 700.0];
    let mut desk = Desk::new(built_in(), &[told, beside], &[]);
    desk.settle(FRAME_MS);
    let steps = desk.runner.call_counts().steps;
    for _ in 0..2 {
        assert_eq!(flock(&desk.picture_on(1, asked, 1.5)).len(), BIRDS);
        assert_eq!(flock(&desk.picture_on(2, beside, 1.0)).len(), BIRDS);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        desk.tick(FRAME_MS);
    }
    assert_eq!(desk.runner.call_counts().steps, steps);

    let mut untold = Desk::new(built_in(), &[], &[]);
    let [early, told_of] = [&untold, &desk].map(|desk| flock(&desk.picture_on(1, asked, 1.5)));
    assert!(alike(&early, &told_of, 1.0));
    for desk in [&mut desk, &mut untold] {
        desk.show(&[window]);
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        desk.settle(FRAME_MS);
        let flock = flock(&desk.picture_on(1, asked, 1.5));
        assert!(flock.iter().all(|&bird| !over(bird, window, 20.0)));
    }
    // Being told of it now changes nothing.
    let before = drawn(&untold.picture_on(1, asked, 1.5));
    untold.arrange(1, told);
    untold.tick(FRAME_MS);
    assert_eq!(untold.wake(), WorldWakeState::Idle);
    assert_eq!(drawn(&untold.picture_on(1, asked, 1.5)), before);
}

/// New places are chosen in one step and flown to from the next, in memory all flocks share.
#[test]
fn a_display_that_comes_or_goes_while_a_flock_turns_leaves_it_its_places() {
    let window = [790.0, 90.0, 340.0, 800.0];
    let mut alone = Desk::new(built_in(), &[DISPLAY], &[]);
    alone.show(&[window]);
    alone.settle(FRAME_MS);
    let expected = alone.flock();
    let beside = [1_920.0, 0.0, 1_280.0, 720.0];
    // The other display comes with the move, a step after it, or takes the first one's place.
    for steps in [0, 1] {
        let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
        if steps == 0 {
            desk.arrange(2, beside);
        }
        desk.show(&[window]);
        if steps == 1 {
            desk.arrange(2, beside);
        }
        desk.settle(FRAME_MS);
        assert!(alike(&desk.flock(), &expected, 0.01), "{steps}");
        assert_eq!(flock(&desk.picture_on(2, beside, 1.0)).len(), BIRDS);
    }
    let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
    let whole = flock(&Desk::new(built_in(), &[beside], &[]).picture_on(1, beside, 1.0));
    desk.show(&[window]);
    desk.arrange(1, beside);
    desk.tick(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert_eq!(flock(&desk.picture_on(1, beside, 1.0)), whole);
}

/// Every display and density the module has to look sharp on.
const DENSE: [([f32; 4], f32); 17] = [
    (DISPLAY, 1.0),
    (DISPLAY, 1.25),
    (DISPLAY, 1.5),
    (DISPLAY, 2.0),
    (DISPLAY, 3.0),
    ([0.0, 0.0, 2_560.0, 1_440.0], 1.0),
    ([0.0, 0.0, 2_560.0, 1_440.0], 2.0),
    ([0.0, 0.0, 2_560.0, 1_440.0], 3.0),
    (ULTRAWIDE, 1.0),
    (ULTRAWIDE, 2.0),
    (ULTRAWIDE, 3.0),
    ([0.0, 0.0, 1_080.0, 1_920.0], 2.0),
    ([0.0, 0.0, 7_680.0, 2_160.0], 1.0),
    ([0.0, 0.0, 7_680.0, 2_160.0], 2.0),
    ([0.0, 0.0, 7_680.0, 2_160.0], 3.0),
    ([0.0, 0.0, 7_680.0, 4_320.0], 3.0),
    ([0.0, 0.0, 1_024.0, 768.0], 3.0),
];

/// A path too large for its tile is drawn smaller and stretched, which blurs it.
#[test]
fn no_path_outgrows_its_tile_and_no_picture_its_budgets() {
    for (display, scale) in DENSE {
        let mut desk = Desk::new(built_in(), &[display], &[]);
        let [_, _, width, height] = display;
        let window = [width * 0.4, height * 0.1, width * 0.2, height * 0.6];
        let mut most = [0; 3];
        for frame in 0..14 {
            if frame == 1 {
                desk.show(&[window]);
            }
            let picture = desk.picture_on(1, display, scale);
            let paths = picture.vector_paths();
            for path in &paths {
                let request = VectorRasterRequest {
                    commands: path.commands,
                    fill: path.fill,
                    stroke: path.stroke,
                    fill_rule: path.fill_rule,
                    scale,
                };
                let tile = vector_tile_layout(&request).unwrap();
                let side = tile.width.max(tile.height);
                assert!(side <= MAX_VECTOR_TILE_DIMENSION, "{side}");
                assert_eq!(tile.scale, scale, "{side} pixels at {scale}: {path:?}");
            }
            let commands: usize = paths.iter().map(|path| path.commands.len()).sum();
            let counts = [picture.decorations.len(), paths.len(), commands];
            most = std::array::from_fn(|index| most[index].max(counts[index]));
            assert_eq!(flock(&picture).len(), BIRDS);
            desk.pass(250.0);
        }
        println!("{NAME} at {display:?} x{scale}: {most:?} nodes, paths and commands");
        // Nothing the host would refuse without a word.
        assert!(most[0] < MAX_SANDBOX_NODES * 9 / 10);
        assert!(most[1] < MAX_SANDBOX_VECTOR_PATHS_PER_FRAME * 19 / 20);
        assert!(most[2] < MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME * 19 / 20);
    }
}

#[test]
fn the_smallest_display_shows_everything_in_every_moment_of_a_flight() {
    for display in [
        [0.0, 0.0, 640.0, 360.0],
        [0.0, 0.0, 640.0, 480.0],
        [0.0, 0.0, 800.0, 600.0],
        [0.0, 0.0, 1_024.0, 768.0],
        [0.0, 0.0, 1_280.0, 1_024.0],
        [0.0, 0.0, 1_280.0, 720.0],
        DISPLAY,
        ULTRAWIDE,
        [0.0, 0.0, 1_080.0, 1_920.0],
    ] {
        let [_, _, width, height] = display;
        let part = |x: f32, y: f32, w: f32, h: f32| [x * width, y * height, w * width, h * height];
        let mut desk = Desk::new(built_in(), &[display], &[]);
        let mut most = covered(&desk.picture_on(1, display, 1.0));
        for rects in [
            vec![part(0.4, 0.1, 0.2, 0.7)],
            vec![part(0.0, 0.0, 0.5, 0.9)],
            vec![part(0.5, 0.0, 0.5, 0.9), part(0.1, 0.4, 0.2, 0.3)],
            vec![],
        ] {
            desk.show(&rects);
            while desk.wake() != WorldWakeState::Idle {
                // Checks that the host left nothing out.
                let picture = desk.picture_on(1, display, 1.0);
                assert_eq!(flock(&picture).len(), BIRDS);
                most = most.max(covered(&picture));
                desk.pass(120.0);
            }
        }
        println!("{NAME} covers {display:?} at most {most} times");
        assert!(most < 5.5, "{most} of six at {display:?}");
    }
}

/// The straight pieces of each outline of a path.
fn outlines(commands: &[VectorPathCommand]) -> Vec<Vec<[f32; 2]>> {
    let mut outlines: Vec<Vec<[f32; 2]>> = Vec::new();
    for command in commands {
        match *command {
            VectorPathCommand::MoveTo { x, y } => outlines.push(vec![[x, y]]),
            VectorPathCommand::LineTo { x, y } => outlines.last_mut().unwrap().push([x, y]),
            VectorPathCommand::QuadTo { x1, y1, x, y } => {
                let outline = outlines.last_mut().unwrap();
                let from = *outline.last().unwrap();
                for step in 1..=6 {
                    let t = step as f32 / 6.0;
                    let at = |a: f32, b: f32, c: f32| {
                        a * (1.0 - t) * (1.0 - t) + b * 2.0 * t * (1.0 - t) + c * t * t
                    };
                    outline.push([at(from[0], x1, x), at(from[1], y1, y)]);
                }
            }
            other => panic!("the estuary has no {other:?}"),
        }
    }
    outlines
}

/// How often `outline` winds around a place.
fn winding(outline: &[[f32; 2]], [x, y]: [f32; 2]) -> i32 {
    let ends = outline.iter().zip(outline.iter().cycle().skip(1));
    ends.map(|(a, b)| {
        let side = (b[0] - a[0]) * (y - a[1]) - (x - a[0]) * (b[1] - a[1]);
        i32::from(a[1] <= y && b[1] > y && side > 0.0)
            - i32::from(b[1] <= y && a[1] > y && side < 0.0)
    })
    .sum()
}

#[test]
fn birds_and_reeds_that_overlap_leave_no_holes() {
    // On a small display the flock is packed tightest.
    let display = [0.0, 0.0, 640.0, 360.0];
    let mut desk = Desk::new(built_in(), &[display], &[]);
    desk.show(&[[250.0, 0.0, 200.0, 300.0]]);
    let mut shared = 0;
    for _ in 0..12 {
        desk.pass(240.0);
        let picture = desk.picture_on(1, display, 1.0);
        for path in picture.vector_paths() {
            if path.fill.is_none() {
                continue;
            }
            assert_eq!(path.fill_rule, FillRule::NonZero);
            let outlines = outlines(path.commands);
            for (index, one) in outlines.iter().enumerate() {
                for &[x, y] in one {
                    // Close to every corner, where outlines meet others.
                    for place in [[x + 0.3, y + 0.2], [x - 0.3, y - 0.2]] {
                        let around: Vec<i32> =
                            outlines.iter().map(|other| winding(other, place)).collect();
                        let covered = around.iter().filter(|turns| **turns != 0).count();
                        assert_eq!(covered > 0, around.iter().sum::<i32>() != 0, "{index}");
                        shared += usize::from(covered > 1);
                    }
                }
            }
        }
    }
    assert!(shared > 50, "birds do overlap: {shared}");
}

#[test]
fn it_shows_and_wakes_for_nothing_where_the_person_wants_none() {
    let left = [[300.0, 100.0, 400.0, 700.0]];
    let right = [[1_200.0, 100.0, 400.0, 700.0]];
    let mut desk = Desk::new(built_in(), &[DISPLAY], &left);
    let rest = desk.picture();
    let normal = policy(NORMAL, SandboxPlanePolicy::Normal);
    let under = |accessibility| policy(accessibility, SandboxPlanePolicy::Normal);
    for silent in [
        under(AccessibilityOverrides {
            reduce_motion: true,
            ..NORMAL
        }),
        under(AccessibilityOverrides {
            high_contrast: true,
            ..NORMAL
        }),
        under(AccessibilityOverrides {
            screen_effects_off: true,
            ..NORMAL
        }),
        policy(NORMAL, SandboxPlanePolicy::ExclusiveLock),
    ] {
        // At rest, the same picture is back at once.
        desk.runner.set_policy(silent);
        assert!(desk.draws_nothing(), "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        let steps = desk.runner.call_counts().steps;
        desk.tick(1_000.0);
        assert_eq!(desk.runner.call_counts().steps, steps, "{silent:?}");
        desk.runner.set_policy(normal);
        desk.settle(FRAME_MS);
        assert_eq!(drawn(&desk.picture()), drawn(&rest), "{silent:?}");

        // In mid-flight it stops, and later flies on from there, however long that takes.
        desk.show(&right);
        desk.pass(400.0);
        let halfway = desk.flock();
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        desk.runner.set_policy(silent);
        assert!(desk.draws_nothing(), "{silent:?}");
        for _ in 0..3 {
            desk.tick(60_000.0);
            assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        }
        desk.runner.set_policy(normal);
        assert_eq!(desk.wake(), WorldWakeState::Immediate, "{silent:?}");
        desk.tick(FRAME_MS);
        let now = desk.flock();
        let moved = (now[0][0] - halfway[0][0]).hypot(now[0][1] - halfway[0][1]);
        assert!(moved < 140.0, "{moved} px: {silent:?}");
        assert!(desk.settle(FRAME_MS) > 2_000.0, "{silent:?}");
        let there = drawn(&desk.picture());
        assert_ne!(there, drawn(&rest));

        // A window that moved meanwhile turns the flock once the picture is back.
        desk.runner.set_policy(silent);
        desk.show(&left);
        assert!(desk.draws_nothing(), "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        desk.runner.set_policy(normal);
        assert_eq!(desk.wake(), WorldWakeState::Immediate, "{silent:?}");
        desk.tick(FRAME_MS);
        assert!(desk.settle(FRAME_MS) > 2_000.0, "{silent:?}");
        // The same places in the sky, though not each bird in its old one.
        assert!(alike(&desk.flock()[1..], &flock(&rest)[1..], 400.0));
        assert!(desk.flock().iter().all(|&bird| !over(bird, left[0], 20.0)));

        // From here the next setting starts out alike.
        desk = Desk::new(built_in(), &[DISPLAY], &left);
        assert_eq!(drawn(&desk.picture()), drawn(&rest));
    }

    // A theme that may not see windows still shows its whole flock.
    let mut desk = Desk::new(built_in(), &[DISPLAY], &[]);
    let whole = desk.flock();
    desk.runner.set_policy(WorldPolicy {
        allow_window_geometry: false,
        ..normal
    });
    desk.show(&left);
    desk.settle(FRAME_MS);
    assert_eq!(desk.flock(), whole);
}

/// The mean colour of the pixels around `x`, `y`.
fn colour(pixels: &[u8], x: usize, y: usize) -> [f32; 3] {
    let mut sum = [0.0; 3];
    for (dx, dy) in (0..3).flat_map(|dx| (0..3).map(move |dy| (dx, dy))) {
        let at = ((y + dy - 1) * 1_280 + x + dx - 1) * 4;
        for (sum, channel) in sum.iter_mut().zip(&pixels[at..at + 3]) {
            *sum += f32::from(*channel) / 9.0;
        }
    }
    sum
}

#[test]
fn the_flock_flies_before_the_evening_sky_on_every_tier() {
    let display = [0.0, 0.0, 1_280.0, 720.0];
    let window = [420.0, 40.0, 420.0, 560.0];
    let mut desk = Desk::new(built_in(), &[display], &[]);
    desk.show(&[window]);
    desk.settle(FRAME_MS);
    let picture = desk.picture_on(1, display, 1.0);
    let birds = flock(&picture);
    let mut tree = SceneTree::new(SceneId(7));
    let root = NodeId(1);
    let children = picture.decorations.iter().map(|drawn| drawn.node.id);
    let group = NodeKind::Group {
        transform: Transform3D::IDENTITY,
        clip: None,
        opacity: 1.0,
        tile_cache: TileCacheHint::Auto,
        children: children.collect(),
    };
    for drawn in &picture.decorations {
        tree.upsert_node(drawn.node.clone()).unwrap();
    }
    tree.upsert_node(SceneNode::new(root, group)).unwrap();
    tree.set_root(Some(root)).unwrap();
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let frame = renderer(tier)
            .render_scene(&tree, &FrameEvalContext::default(), [1_280, 720])
            .unwrap();
        let at = |x: f32, y: f32| colour(&frame.pixels, x as usize, y as usize);
        // Dusk above, the bright sun low on the right, and the dark bank below.
        let [red, _, blue] = at(20.0, 4.0);
        assert!(red < 140.0 && blue > red, "{tier:?}: the top of the sky");
        let sun = at(1_280.0 * 0.71, 720.0 * 0.677);
        assert!(
            sun.iter().all(|channel| *channel > 165.0),
            "{tier:?}: {sun:?}"
        );
        let bank = at(640.0, 716.0);
        assert!(
            bank.iter().all(|channel| *channel < 80.0),
            "{tier:?}: {bank:?}"
        );
        // Every bird is where it says, dark or red.
        for (index, &[x, y]) in birds.iter().enumerate() {
            let [red, green, _] = at(x, y);
            if index == 0 {
                assert!(red > green + 60.0, "{tier:?}: the red bird at {x}, {y}");
            } else if (x - birds[0][0]).hypot(y - birds[0][1]) > 40.0 {
                assert!(
                    red < 90.0 && green < 90.0,
                    "{tier:?}: a bird at {x}, {y}: {red}"
                );
            }
        }
    }
}
