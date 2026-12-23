//! Bobbin's world module: the braid it reads out of the windows' moves, what it draws of it, and
//! that it is an ordinary theme's module in every respect.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{named, AssetDecodeBudgets, WasmDecorationLayer};
use seeddesk_scene::{
    FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree, TileCacheHint,
    Transform3D, VectorPathCommand,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    AnonymizedWindowRect, DecorationLayer, HostProtectedZones, OutputSnapshot, SandboxPlanePolicy,
    WorldEvent, WorldPolicy, WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState,
    MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
};
use crate::vector::{vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

/// A display the loom is drawn on at its design size.
const DISPLAY: [f32; 4] = [0.0, 0.0, 1280.0, 720.0];
const RIBBON: f32 = 25.0;
const PITCH: f32 = 110.0;
const LANE: f32 = 35.0;
/// The most crossings a loom shows.
const LENGTH: usize = 8;
/// A step at 144 Hz.
const FRAME_MS: f64 = 1_000.0 / 144.0;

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
    let prepared = prepare_shipped_bundle("bobbin", &worker(), &mut cpu()).unwrap();
    assert!(prepared.module.is_none());
    prepared.world_module.expect("Bobbin's module is a world")
}

/// The same files as an external asset repository's theme, approved by its digest.
fn external() -> WorldVmFactory {
    let compiled = shipped_theme_wasm("bobbin").unwrap();
    let mut theme = named("bobbin").unwrap();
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
    let source = shipped_bundle_source("bobbin").unwrap();
    let prepared =
        ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu()).unwrap();
    assert_eq!(prepared.trust, trust);
    prepared.world_module.expect("Bobbin's module is a world")
}

/// A running world, fed as the broker feeds it, on a clock of the test's own.
struct Desk {
    runner: WorldVmRunner,
    now: f64,
    windows: Vec<AnonymizedWindowRect>,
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

/// A window 200 by 120 whose centre is at `x`, `y`.
fn window(id: u64, x: f32, y: f32) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect: [x - 100.0, y - 60.0, 200.0, 120.0],
        focused: id == 1,
    }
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
        for (output_id, bounds) in (1..).zip(displays) {
            assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id,
                bounds: *bounds,
                scale: 1.0,
            }));
        }
        runner.set_window_rects(windows);
        let mut desk = Self {
            runner,
            now: 1_000.0,
            windows: windows.to_vec(),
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

    /// Tells of every window in `moved` at one moment, as the broker does.
    fn move_together(&mut self, moved: &[AnonymizedWindowRect]) {
        for moved in moved {
            *self.windows.iter_mut().find(|w| w.id == moved.id).unwrap() = *moved;
            assert!(self.runner.push_event(WorldEvent::WindowMoved {
                window_id: moved.id,
                rect: moved.rect,
                velocity: [0.0; 2],
                timestamp_ms: self.now,
            }));
        }
        self.runner.set_window_rects(&self.windows);
        self.tick(FRAME_MS);
    }

    /// Moves the window `id` to have its centre at `x`, `y`, in one step.
    fn drag(&mut self, id: u64, x: f32, y: f32) {
        self.move_together(&[window(id, x, y)]);
    }

    /// Runs every frame the world asks for, and answers how long it took.
    fn settle(&mut self, frame_ms: f64) -> f64 {
        let began = self.now;
        while self.wake() != WorldWakeState::Idle {
            assert_eq!(self.wake(), WorldWakeState::Immediate);
            self.tick(frame_ms);
            assert!(self.now - began < 5_000.0, "the loom never comes to rest");
        }
        self.now - began
    }

    fn picture_on(&self, output_id: u32, display: [f32; 4], scale: f32) -> Arc<OutputSnapshot> {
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
        let picture = self.runner.latest_snapshot(output_id).unwrap();
        assert_eq!(picture.stats.stripped_over_budget, 0);
        assert_eq!(picture.stats.stripped_disallowed_layer, 0);
        picture
    }

    fn picture(&self) -> Arc<OutputSnapshot> {
        self.picture_on(1, DISPLAY, 1.0)
    }

    /// Has the windows in `lane` and the next one trade places, the left one passing above, on a
    /// display as high as `height` whose lanes `order` lists.
    fn cross(&mut self, order: &mut [u64; 4], lane: usize, height: f32) {
        let size = height / 720.0;
        let slot = |lane: usize| (200.0 + 280.0 * lane as f32) * size;
        let (mover, other) = (order[lane], order[lane + 1]);
        self.drag(mover, slot(lane), 60.0 * size);
        self.drag(mover, slot(lane + 1) + 60.0 * size, 60.0 * size);
        self.drag(other, slot(lane), 300.0 * size);
        self.drag(mover, slot(lane + 1), 300.0 * size);
        order.swap(lane, lane + 1);
    }
}

/// Everything a picture draws, in its order.
fn drawn(picture: &OutputSnapshot) -> Vec<(DecorationLayer, NodeKind)> {
    let nodes = picture.decorations.iter();
    nodes
        .map(|drawn| (drawn.layer, drawn.node.kind.clone()))
        .collect()
}

/// What a picture shows of the braid, read from the ribbons' dark edges, which are as wide as the
/// ribbons and coloured by their dyes.
#[derive(Clone, Debug, PartialEq)]
struct Woven {
    /// The dyes from the uppermost lane to the lowest, at either end of the loom.
    left: Vec<[u32; 4]>,
    right: Vec<[u32; 4]>,
    /// Where each crossing begins, and the dye laid on top.
    over: Vec<(f32, [u32; 4])>,
}

/// A stretch of a ribbon: where it begins and ends, and its dye.
type Stretch = ([f32; 2], [f32; 2], [u32; 4]);

fn woven(picture: &OutputSnapshot, unit: f32) -> Woven {
    let mut stretches: Vec<Stretch> = Vec::new();
    let mut over = Vec::new();
    for path in picture.vector_paths() {
        let Some(stroke) = path.stroke else { continue };
        if (stroke.width - RIBBON * unit).abs() > 0.01 {
            continue;
        }
        let dye = stroke.color.0.map(f32::to_bits);
        let point = |command: &VectorPathCommand| match *command {
            VectorPathCommand::MoveTo { x, y }
            | VectorPathCommand::LineTo { x, y }
            | VectorPathCommand::CubicTo { x, y, .. } => [x, y],
            other => panic!("a ribbon has no {other:?}"),
        };
        let from = point(path.commands.first().unwrap());
        let to = point(path.commands.last().unwrap());
        // What is laid over another ribbon is one crossing long, all else longer.
        if to[0] - from[0] > 1.5 * PITCH * unit {
            stretches.push((from, to, dye));
        } else {
            over.push((from[0], dye));
        }
    }
    let edge = |x: f32, end: fn(&Stretch) -> [f32; 2]| {
        let mut lanes: Vec<_> = stretches
            .iter()
            .filter(|stretch| (end(stretch)[0] - x).abs() < 1.0)
            .map(|stretch| (end(stretch)[1], stretch.2))
            .collect();
        lanes.sort_by(|a, b| a.0.total_cmp(&b.0));
        lanes.into_iter().map(|(_, dye)| dye).collect::<Vec<_>>()
    };
    let ends = |end: fn(&Stretch) -> [f32; 2]| stretches.iter().map(move |s| end(s)[0]);
    let first = ends(|stretch| stretch.0).fold(f32::MAX, f32::min);
    let last = ends(|stretch| stretch.1).fold(f32::MIN, f32::max);
    Woven {
        left: edge(first, |stretch| stretch.0),
        right: edge(last, |stretch| stretch.1),
        over,
    }
}

/// The braid at rest, its dyes numbered as the windows were first threaded.
#[derive(Debug, PartialEq)]
struct Braid {
    start: Vec<usize>,
    end: Vec<usize>,
    /// The dye on top at every crossing, from the left.
    over: Vec<usize>,
}

/// A desk whose braid is read from what the module draws.
struct Weaver {
    desk: Desk,
    dyes: Vec<[u32; 4]>,
}

impl Weaver {
    fn new(windows: &[AnonymizedWindowRect]) -> Self {
        let mut desk = Desk::new(built_in(), &[DISPLAY], windows);
        desk.tick(5_000.0);
        let dyes = woven(&desk.picture(), 1.0).left;
        assert_eq!(dyes.len(), windows.len());
        Self { desk, dyes }
    }

    fn braid(&mut self) -> Braid {
        // Long enough for any cloth to come to rest in one step.
        self.desk.tick(5_000.0);
        assert_eq!(self.desk.wake(), WorldWakeState::Idle);
        let shown = woven(&self.desk.picture(), 1.0);
        let number = |dye: &[u32; 4]| self.dyes.iter().position(|known| known == dye).unwrap();
        Braid {
            start: shown.left.iter().map(number).collect(),
            end: shown.right.iter().map(number).collect(),
            over: shown.over.iter().map(|(_, dye)| number(dye)).collect(),
        }
    }

    /// Has every window stand elsewhere at once, with nothing told in between.
    fn rearrange(&mut self, windows: &[AnonymizedWindowRect]) {
        self.desk.windows = windows.to_vec();
        self.desk.runner.set_window_rects(windows);
        self.desk.tick(FRAME_MS);
    }
}

fn braid(start: &[usize], end: &[usize], over: &[usize]) -> Braid {
    Braid {
        start: start.to_vec(),
        end: end.to_vec(),
        over: over.to_vec(),
    }
}

#[test]
fn unequal_heights_at_contact_and_clearance_keep_the_same_sign_at_any_cadence() {
    let pair = || Weaver::new(&[window(1, 290.0, 170.0), window(2, 300.0, 200.0)]);
    let straight = braid(&[0, 1], &[0, 1], &[]);
    let crossed = |over| braid(&[0, 1], &[1, 0], &[over]);
    for samples in [
        &[308.0][..],
        &[300.0, 304.0, 308.0],
        &[301.0, 305.0, 307.0, 308.0],
    ] {
        let mut weaver = pair();
        // Ten pixels above the other's centre at the crossing, six below at the commitment.
        for &x in samples {
            weaver.desk.drag(1, x, 2.0 * x - 410.0);
            let expected = if x >= 308.0 {
                crossed(0)
            } else {
                braid(&[0, 1], &[0, 1], &[])
            };
            assert_eq!(weaver.braid(), expected, "{samples:?} at {x}");
        }
        weaver.desk.drag(1, 280.0, 140.0);
        assert_eq!(weaver.braid(), straight);
    }

    // Turning back within the band around the other's centre weaves nothing.
    let mut weaver = pair();
    weaver.desk.drag(1, 290.0, 150.0);
    for x in [303.0, 305.0, 297.0, 303.0, 298.0, 293.0] {
        weaver.desk.drag(1, x, 150.0);
        assert_eq!(weaver.braid(), straight, "{x}");
    }
    weaver.desk.drag(1, 295.0, 240.0);
    weaver.desk.drag(1, 311.0, 240.0);
    assert_eq!(weaver.braid(), crossed(1));
    // Straight through the other's centre there is no upper one, and the loom starts anew.
    weaver.desk.drag(1, 289.0, 160.0);
    assert_eq!(weaver.braid(), straight);

    // Four pixels of clearance are ambiguous; half a pixel more is enough.
    for (height, expected) in [(120.0, straight), (121.0, crossed(1))] {
        let mut windows = [window(1, 292.0, 204.0), window(2, 300.0, 200.0)];
        windows[0].rect[3] = height;
        let mut weaver = Weaver::new(&windows);
        windows[0].rect[0] += 16.0;
        weaver.rearrange(&windows);
        assert_eq!(weaver.braid(), expected, "{height}");
    }
}

#[test]
fn sweeping_several_neighbours_orders_noncommuting_generators() {
    for stride in [400, 25, 8] {
        // Told in any order, the windows are threaded from the left.
        let mut weaver = Weaver::new(&[
            window(4, 400.0, 280.0),
            window(1, 100.0, 100.0),
            window(2, 200.0, 220.0),
            window(3, 300.0, 255.0),
        ]);
        for by in (0..=400).step_by(stride) {
            weaver.desk.drag(1, 100.0 + by as f32, 100.0 + by as f32);
        }
        // Above the second, below the third and the fourth.
        let swept = braid(&[0, 1, 2, 3], &[1, 2, 3, 0], &[0, 2, 3]);
        assert_eq!(weaver.braid(), swept, "{stride}");
        weaver.desk.drag(1, 100.0, 100.0);
        let straight = braid(&[0, 1, 2, 3], &[0, 1, 2, 3], &[]);
        assert_eq!(weaver.braid(), straight, "{stride}");
    }
}

#[test]
fn winding_the_ninth_stitch_keeps_the_dyes_and_the_last_inverse() {
    let mut weaver = Weaver::new(&[window(1, 300.0, 200.0), window(2, 400.0, 250.0)]);
    for turn in 0..9 {
        let (from, to, y) = if turn % 2 == 0 {
            (300.0, 500.0, 200.0)
        } else {
            (500.0, 300.0, 300.0)
        };
        weaver.desk.drag(1, from, y);
        weaver.desk.drag(1, to, y);
        // The two take turns on top; only the ninth crossing winds the first out.
        let first = usize::from(turn == 8);
        let over: Vec<_> = (first..=turn).map(|crossing| crossing % 2).collect();
        let ends = [[0, 1], [1, 0]];
        let expected = braid(&ends[first], &ends[(turn + 1) % 2], &over);
        assert_eq!(weaver.braid(), expected, "{turn}");
    }
    weaver.desk.drag(1, 300.0, 200.0);
    let unwound = braid(&[1, 0], &[0, 1], &[1, 0, 1, 0, 1, 0, 1]);
    assert_eq!(weaver.braid(), unwound);
}

#[test]
fn windows_moved_together_weave_what_their_paths_cross() {
    let rows = [
        window(1, 300.0, 200.0),
        window(2, 500.0, 400.0),
        window(3, 700.0, 300.0),
    ];
    let straight = || braid(&[0, 1, 2], &[0, 1, 2], &[]);
    // Two trade places while the third stands between them.
    let mut weaver = Weaver::new(&rows);
    weaver.rearrange(&[window(1, 720.0, 200.0), rows[1], window(3, 290.0, 300.0)]);
    let traded = weaver.braid();
    assert_eq!((traded.end, traded.over.len()), (vec![2, 1, 0], 3));
    // All shifted alike cross nothing.
    let mut weaver = Weaver::new(&rows);
    weaver.desk.drag(1, 600.0, 200.0);
    let crossed = weaver.braid();
    let shifted = weaver.desk.windows.iter().map(|window| {
        let [x, y, width, height] = window.rect;
        AnonymizedWindowRect {
            rect: [x + 40.0, y - 9.0, width, height],
            ..*window
        }
    });
    let shifted: Vec<_> = shifted.collect();
    weaver.rearrange(&shifted);
    assert_eq!(weaver.braid(), crossed);
    // Two that trade level places cross as well, the left one above.
    let mut weaver = Weaver::new(&rows);
    let level = [window(1, 500.0, 300.0), window(2, 600.0, 300.0), rows[2]];
    weaver.rearrange(&level);
    assert_eq!(weaver.braid(), straight());
    weaver.rearrange(&[window(1, 600.0, 300.0), window(2, 500.0, 300.0), rows[2]]);
    assert_eq!(weaver.braid(), braid(&[0, 1, 2], &[1, 0, 2], &[0]));
    // Another window in the place of one starts the loom anew.
    weaver.rearrange(&[window(9, 600.0, 300.0), window(2, 500.0, 300.0), rows[2]]);
    assert_eq!(weaver.braid(), straight());
    // One window, five, or two in one place have no lanes and no loom.
    let five = [1, 2, 3, 4, 5].map(|id| window(id, 200.0 * id as f32, 200.0));
    for windows in [&rows[..1], &five, &[rows[0], window(2, 307.0, 390.0)]] {
        weaver.rearrange(windows);
        weaver.desk.tick(5_000.0);
        assert!(weaver.desk.picture().decorations.is_empty(), "{windows:?}");
        weaver.rearrange(&rows);
        assert_eq!(weaver.braid(), straight());
    }
}

/// The broker tells of every window that moved with one frame in an event of its own, all of them
/// at the same time. In whichever order they come, they moved together.
#[test]
fn windows_told_of_at_one_moment_moved_together() {
    let pair = [window(1, 300.0, 200.0), window(2, 600.0, 400.0)];
    let level = [window(1, 300.0, 200.0), window(2, 600.0, 200.0)];
    let at = |id: u64, of: &AnonymizedWindowRect| AnonymizedWindowRect { id, ..*of };
    for (from, to, over) in [
        // Trading places exactly: the upper one passes above, then the left one.
        (pair, [at(1, &pair[1]), at(2, &pair[0])], 0),
        (level, [at(1, &level[1]), at(2, &level[0])], 0),
        // The second rises past the first, which would have passed above where it stood before.
        (pair, [window(1, 700.0, 360.0), window(2, 300.0, 50.0)], 1),
    ] {
        for backwards in [false, true] {
            let mut weaver = Weaver::new(&from);
            let mut moved = to;
            if backwards {
                moved.reverse();
            }
            weaver.desk.move_together(&moved);
            let crossed = braid(&[0, 1], &[1, 0], &[over]);
            assert_eq!(weaver.braid(), crossed, "{moved:?}");
        }
    }

    // A row of windows pushed along by more than what lies between them crosses nothing and
    // keeps what it has woven; one turned around crosses every pair once.
    let row = [300.0, 500.0, 700.0].map(|x| window(x as u64 / 200, x, x * 0.5));
    for (along, by) in [(250.0, 30.0), (-220.0, -40.0)] {
        let mut weaver = Weaver::new(&row);
        weaver.desk.drag(1, 600.0, 80.0);
        let before = weaver.braid();
        assert_eq!(before, braid(&[0, 1, 2], &[1, 0, 2], &[0]));
        let mut pushed = weaver.desk.windows.clone();
        for window in &mut pushed {
            window.rect[0] += along;
            window.rect[1] += by;
        }
        weaver.desk.move_together(&pushed);
        assert_eq!(weaver.braid(), before, "{along}");
        pushed.reverse();
        for window in &mut pushed {
            window.rect[0] -= along;
        }
        weaver.desk.move_together(&pushed);
        assert_eq!(weaver.braid(), before, "{along}, backwards");
    }
    let mut weaver = Weaver::new(&row);
    weaver
        .desk
        .move_together(&[at(1, &row[2]), row[1], at(3, &row[0])]);
    let turned = weaver.braid();
    assert_eq!((turned.end, turned.over.len()), (vec![2, 1, 0], 3));

    // Told of at two moments, one moved after the other.
    let mut weaver = Weaver::new(&pair);
    weaver.desk.windows = vec![window(1, 700.0, 360.0), window(2, 300.0, 50.0)];
    for (moved, at_ms) in weaver.desk.windows.iter().zip([1.0, 2.0]) {
        weaver.desk.runner.push_event(WorldEvent::WindowMoved {
            window_id: moved.id,
            rect: moved.rect,
            velocity: [0.0; 2],
            timestamp_ms: weaver.desk.now + at_ms,
        });
    }
    weaver.desk.runner.set_window_rects(&weaver.desk.windows);
    weaver.desk.tick(FRAME_MS);
    assert_eq!(weaver.braid(), braid(&[0, 1], &[1, 0], &[0]));
}

/// Eight crossings that send every ribbon up and down the whole loom.
const FULLEST: [usize; LENGTH] = [1, 0, 2, 1, 1, 0, 2, 1];

fn four_windows(height: f32) -> [AnonymizedWindowRect; 4] {
    let size = height / 720.0;
    [1, 2, 3, 4].map(|id| window(id, (280.0 * id as f32 - 80.0) * size, 300.0 * size))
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
fn the_fullest_loom_is_drawn_whole_at_rest_and_on_its_way() {
    for display in [DISPLAY, [0.0, 0.0, 640.0, 360.0]] {
        let height = display[3];
        let mut desk = Desk::new(built_in(), &[display], &four_windows(height));
        let mut order = [1, 2, 3, 4];
        for lane in FULLEST {
            desk.cross(&mut order, lane, height);
        }
        desk.settle(FRAME_MS);
        let whole = |desk: &Desk| {
            let picture = desk.picture_on(1, display, 1.0);
            let shown = woven(&picture, height / 720.0);
            assert_eq!((shown.left.len(), shown.right.len()), (4, 4));
            assert_eq!(shown.over.len(), LENGTH);
            // Six rows of diamonds, a rivet at either end of both posts and four tassels.
            let paths = picture.vector_paths();
            let filled = paths.iter().filter(|path| path.fill.is_some()).count();
            assert_eq!(filled, 6 + 4 + 4);
            assert_eq!(picture.stats.stripped_offscreen, 0);
            covered(&picture)
        };
        let mut most = whole(&desk);
        // Every way to go on: a ninth crossing winds the first out, taking it back leaves a gap,
        // and a window gone or come threads the loom anew.
        for lane in [0, 2, 1, 1, 0] {
            desk.cross(&mut order, lane, height);
            for _ in 0..12 {
                desk.tick(2.0 * FRAME_MS);
                most = most.max(covered(&desk.picture_on(1, display, 1.0)));
            }
        }
        desk.settle(FRAME_MS);
        most = most.max(whole(&desk));
        let last = desk.windows.pop().unwrap();
        for windows in [desk.windows.clone(), [&desk.windows[..], &[last]].concat()] {
            desk.runner.set_window_rects(&windows);
            for _ in 0..24 {
                desk.tick(2.0 * FRAME_MS);
                most = most.max(covered(&desk.picture_on(1, display, 1.0)));
            }
            desk.settle(FRAME_MS);
        }
        println!("bobbin covers {display:?} at most {most} times");
        assert!(most < 4.5, "{most} of six at {display:?}");
    }
}

/// A path too large for its tile is drawn smaller and stretched, which blurs it.
#[test]
fn no_path_outgrows_its_tile_on_a_dense_display() {
    let displays = [[0.0, 0.0, 1_920.0, 1_080.0], [0.0, 0.0, 2_560.0, 1_440.0]];
    for display in displays {
        let mut desk = Desk::new(built_in(), &[display], &four_windows(display[3]));
        let mut order = [1, 2, 3, 4];
        for lane in FULLEST {
            desk.cross(&mut order, lane, display[3]);
        }
        desk.settle(FRAME_MS);
        // At rest, and while the cloth glides along by a place either way.
        for glides in [false, true] {
            if glides {
                desk.cross(&mut order, 0, display[3]);
            }
            for (output_id, scale) in [(1, 1.5), (2, 2.0), (3, 3.0)] {
                let picture = desk.picture_on(output_id, display, scale);
                let paths = picture.vector_paths();
                assert!(paths.len() > 100);
                for path in paths {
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
            }
        }
    }
}

#[test]
fn the_busiest_desk_leaves_fuel_to_spare_even_at_the_first_picture() {
    let displays = [[0.0, 0.0], [1_280.0, 0.0], [0.0, 720.0], [1_280.0, 720.0]]
        .map(|[x, y]| [x, y, 1_280.0, 720.0]);
    // Four windows on every display, and as many more as a world is told of on none.
    let mut windows: Vec<_> = (0..4)
        .flat_map(|display: usize| {
            let [x, y, ..] = displays[display];
            four_windows(720.0).map(|window| AnonymizedWindowRect {
                id: window.id + 4 * display as u64,
                rect: [window.rect[0] + x, window.rect[1] + y, 200.0, 120.0],
                ..window
            })
        })
        .collect();
    windows.extend((17..=64).map(|id| window(id, 9_000.0, 10.0 * id as f32)));
    let mut desk = Desk::new(built_in(), &displays, &windows);
    let mut steps = vec![desk.runner.step_fuel_used()];
    let mut order = [1, 2, 3, 4];
    for lane in FULLEST {
        desk.cross(&mut order, lane, 720.0);
        steps.push(desk.runner.step_fuel_used());
    }
    // Every window of every display at once, each row turned around.
    let mut turned = desk.windows.clone();
    for row in turned[..16].chunks_mut(4) {
        for window in row {
            window.rect[0] = 2.0 * (640.0 + 1_280.0 * (window.rect[0] / 1_280.0).floor())
                - window.rect[0]
                - 200.0;
        }
    }
    desk.move_together(&turned);
    steps.push(desk.runner.step_fuel_used());
    // The interpreter translates a function when it is first called, on the module's own fuel, so
    // the first picture costs the most.
    let first = desk.picture_on(1, displays[0], 1.0).fuel_used;
    desk.settle(FRAME_MS);
    let mut later = 0;
    for (output_id, display) in (1..).zip(displays) {
        later = later.max(desk.picture_on(output_id, display, 1.0).fuel_used);
    }
    let step = steps.into_iter().max().unwrap();
    println!(
        "bobbin's fuel at most: {step} a step, {first} the first picture, {later} a later one"
    );
    let wasm = named("bobbin").unwrap().bundle.unwrap().wasm.unwrap();
    assert!(
        step.max(first).max(later) <= wasm.max_fuel_per_frame * 3 / 5,
        "{step}, {first}, {later}"
    );
}

#[test]
fn built_in_and_external_modules_run_alike_within_tight_limits() {
    let compiled = shipped_theme_wasm("bobbin").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    assert!(interface
        .imports
        .iter()
        .all(|(module, _)| module == HOST_MODULE));
    assert!(
        interface.memory_pages <= 4,
        "{} pages",
        interface.memory_pages
    );
    assert!(compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes);
    assert!(compiled.bytes.len() < 64 * 1024, "{}", compiled.bytes.len());
    let theme = named("bobbin").unwrap();
    let bundle = theme.bundle.unwrap();
    assert!(bundle.assets.is_empty() && bundle.materials.is_empty());
    let wasm = bundle.wasm.unwrap();
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert!(wasm.max_memory_bytes <= 1_048_576);

    let windows = [
        window(1, 200.0, 100.0),
        window(2, 480.0, 300.0),
        window(3, 760.0, 200.0),
        window(4, 1_040.0, 340.0),
    ];
    let mut desks = [built_in(), external()].map(|world| Desk::new(world, &[DISPLAY], &windows));
    let mut most_step = 0;
    let mut most_render = 0;
    // The first window goes round and round above and below the others: every lane crossed, more
    // crossings than the loom holds, and pictures of all the ways between.
    for turn in 0..4 {
        for (frame, (x, y)) in [
            (620.0, 40.0),
            (1_180.0, 40.0),
            (620.0, 480.0),
            (60.0, 480.0),
        ]
        .into_iter()
        .enumerate()
        {
            let pictures = desks.each_mut().map(|desk| {
                desk.drag(1, x, y);
                most_step = most_step.max(desk.runner.step_fuel_used());
                let mut seen = vec![desk.picture()];
                for _ in 0..6 {
                    desk.tick(4.0 * FRAME_MS);
                    most_step = most_step.max(desk.runner.step_fuel_used());
                    seen.push(desk.picture());
                }
                desk.settle(FRAME_MS);
                seen.push(desk.picture());
                seen
            });
            let [ours, theirs] = &pictures;
            for (ours, theirs) in ours.iter().zip(theirs) {
                assert_eq!(drawn(ours), drawn(theirs), "turn {turn}, {frame}");
                assert_eq!(ours.fuel_used, theirs.fuel_used);
                assert!(!ours.decorations.is_empty());
                assert!(ours
                    .decorations
                    .iter()
                    .all(|drawn| drawn.layer == DecorationLayer::Background));
                most_render = most_render.max(ours.fuel_used);
                let paths = ours.vector_paths();
                assert!(paths.len() <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME * 19 / 20);
                let commands: usize = paths.iter().map(|path| path.commands.len()).sum();
                assert!(commands <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME / 2);
            }
        }
    }
    let shown = woven(&desks[0].picture(), 1.0);
    assert_eq!(shown.over.len(), LENGTH, "the loom is full");
    println!(
        "bobbin.wasm: {} bytes, {} pages; fuel at most {most_step} a step, {most_render} a picture",
        compiled.bytes.len(),
        interface.memory_pages
    );
    // Little above what the fullest loom takes, the first step's translation included, and far
    // within what the bundle declares.
    assert_eq!(wasm.max_fuel_per_frame, 750_000);
    assert!(most_step <= 40_000, "{most_step}");
    assert!(most_render <= 300_000, "{most_render}");
}

#[test]
fn a_window_dragged_past_another_crosses_their_ribbons() {
    let windows = [
        window(1, 300.0, 200.0),
        window(2, 600.0, 300.0),
        window(3, 900.0, 250.0),
    ];
    let mut desk = Desk::new(built_in(), &[DISPLAY], &windows);
    desk.settle(FRAME_MS);
    let straight = woven(&desk.picture(), 1.0);
    let [a, b, c] = straight.left[..] else {
        panic!("three ribbons: {straight:?}");
    };
    assert_eq!(straight.right, [a, b, c]);
    assert!(straight.over.is_empty());

    // Past the second, above it.
    desk.drag(1, 700.0, 100.0);
    desk.settle(FRAME_MS);
    let over = woven(&desk.picture(), 1.0);
    assert_eq!((&over.left, &over.right), (&vec![a, b, c], &vec![b, a, c]));
    let [(place, on_top)] = over.over[..] else {
        panic!("one crossing: {over:?}");
    };
    assert_eq!(on_top, a);
    // In the middle of the loom, which is centred on the display.
    assert_eq!(place, 640.0 - PITCH);

    // Back the same way undoes it, and back below the other does not.
    desk.drag(1, 300.0, 100.0);
    desk.settle(FRAME_MS);
    assert_eq!(woven(&desk.picture(), 1.0), straight);
    desk.drag(1, 700.0, 100.0);
    desk.drag(1, 700.0, 500.0);
    desk.drag(1, 300.0, 500.0);
    desk.settle(FRAME_MS);
    let twisted = woven(&desk.picture(), 1.0);
    assert_eq!(twisted.right, [a, b, c]);
    let on_top: Vec<_> = twisted.over.iter().map(|over| over.1).collect();
    assert_eq!(on_top, [a, b], "each lies over the other once");

    // Two windows trading places at once cross as their straight ways do.
    desk.windows[1] = window(2, 900.0, 300.0);
    desk.windows[2] = window(3, 600.0, 150.0);
    desk.runner.set_window_rects(&desk.windows);
    desk.settle(FRAME_MS);
    let traded = woven(&desk.picture(), 1.0);
    assert_eq!(traded.right, [a, c, b]);
    assert_eq!(traded.over.last().unwrap().1, c);

    // Another window is another braid, and a single one has none.
    desk.windows.push(window(4, 1_150.0, 400.0));
    desk.runner.set_window_rects(&desk.windows);
    desk.settle(FRAME_MS);
    let four = woven(&desk.picture(), 1.0);
    assert_eq!(four.left[..3], [a, b, c]);
    assert_eq!((four.left.len(), &four.right), (4, &four.left));
    assert!(four.over.is_empty());
    desk.windows.truncate(1);
    desk.runner.set_window_rects(&desk.windows);
    desk.settle(FRAME_MS);
    assert!(desk.picture().decorations.is_empty());
}

/// The picture's ribbons and where every bobbin's thread is wound, as numbers.
fn places(picture: &OutputSnapshot) -> Vec<f32> {
    picture
        .decorations
        .iter()
        .flat_map(|drawn| {
            let bounds = drawn.node.kind.local_bounds().unwrap();
            [bounds.x, bounds.y]
        })
        .collect()
}

#[test]
fn the_cloth_eases_to_rest_and_then_sleeps() {
    let windows = [window(1, 300.0, 200.0), window(2, 700.0, 300.0)];
    let mut rests = Vec::new();
    for hz in [60.0, 144.0, 240.0] {
        let mut desk = Desk::new(built_in(), &[DISPLAY], &windows);
        // It rises from below the display rather than appear at once.
        assert!(desk.picture().decorations.is_empty());
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        desk.settle(1_000.0 / hz);
        let before = desk.picture();

        desk.drag(1, 900.0, 100.0);
        let mut last = 0.0f32;
        let ribbon_ends_at = |picture: &OutputSnapshot| {
            let paths = picture.vector_paths();
            let ribbons = paths.iter().filter(|path| {
                path.stroke
                    .is_some_and(|stroke| (stroke.width - RIBBON).abs() < 0.01)
            });
            let ends = ribbons.filter_map(|path| match path.commands.last() {
                Some(VectorPathCommand::LineTo { x, y }) if *x > 1_000.0 => Some(*y),
                _ => None,
            });
            ends.collect::<Vec<_>>()
        };
        let [from, _] = ribbon_ends_at(&before)[..] else {
            panic!("two ribbons");
        };
        while desk.wake() != WorldWakeState::Idle {
            // The first ribbon goes down its lane without a jump or a turn.
            let now = ribbon_ends_at(&desk.picture())[0] - from;
            assert!(
                now >= last - 0.01 && now - last < LANE / 4.0,
                "{last} to {now}"
            );
            last = now;
            desk.tick(1_000.0 / hz);
        }
        let rest = desk.picture();
        assert!((ribbon_ends_at(&rest)[0] - from - LANE).abs() < 0.01);
        assert_ne!(places(&before), places(&rest));

        // Asleep, no time that passes runs anything.
        let calls = desk.runner.call_counts();
        desk.tick(60_000.0);
        assert_eq!(desk.runner.call_counts(), calls);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        // Nor does the same news again.
        assert!(!desk.runner.set_window_rects(&desk.windows));
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        rests.push(drawn(&rest));
    }
    assert!(rests.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn every_display_weaves_its_own_windows_at_its_own_scale() {
    let side = [1_280.0, -40.0, 1_600.0, 900.0];
    let windows = [
        window(1, 300.0, 200.0),
        window(2, 700.0, 300.0),
        window(3, 1_280.0 + 400.0, 200.0),
        window(4, 1_280.0 + 800.0, 300.0),
        window(5, 1_280.0 + 1_200.0, 250.0),
    ];
    let mut desk = Desk::new(built_in(), &[DISPLAY, side], &windows);
    desk.settle(FRAME_MS);
    let first = woven(&desk.picture(), 1.0);
    let second = woven(&desk.picture_on(2, side, 1.0), 1.25);
    assert_eq!((first.left.len(), second.left.len()), (2, 3));

    desk.drag(3, 1_280.0 + 1_000.0, 100.0);
    desk.settle(FRAME_MS);
    assert_eq!(woven(&desk.picture(), 1.0), first);
    let crossed = desk.picture_on(2, side, 1.0);
    assert_eq!(woven(&crossed, 1.25).over.len(), 1);
    for drawn in &crossed.decorations {
        let bounds = drawn.node.kind.local_bounds().unwrap();
        assert!(bounds.x > -20.0 && bounds.right() < 1_620.0, "{bounds:?}");
    }

    // At 200% the same picture stands on the same logical pixels, but for what is rounded to
    // whole device pixels.
    let fine = desk.picture_on(3, side, 2.0);
    assert_eq!(woven(&fine, 1.25).over.len(), 1);
    assert_eq!(fine.decorations.len(), crossed.decorations.len());
    for (one, two) in crossed.decorations.iter().zip(&fine.decorations) {
        let (one, two) = (&one.node.kind, &two.node.kind);
        assert_eq!(std::mem::discriminant(one), std::mem::discriminant(two));
        let [one, two] = [one, two].map(|kind| kind.local_bounds().unwrap());
        for (one, two) in [
            (one.x, two.x),
            (one.y, two.y),
            (one.width, two.width),
            (one.height, two.height),
        ] {
            assert!((one - two).abs() <= 2.0, "{one} and {two}");
        }
    }

    // A display the host moved takes its loom along; one it never named has none.
    let moved = [1_280.0, 0.0, 1_600.0, 900.0];
    desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: moved,
        scale: 1.0,
    });
    desk.tick(FRAME_MS);
    desk.settle(FRAME_MS);
    assert_eq!(woven(&desk.picture_on(2, moved, 1.0), 1.25).left.len(), 3);
    assert!(desk.picture_on(2, side, 1.0).decorations.is_empty());
}

#[test]
fn it_shows_and_wakes_for_nothing_where_the_person_wants_none() {
    let windows = [window(1, 300.0, 200.0), window(2, 700.0, 300.0)];
    let mut desk = Desk::new(built_in(), &[DISPLAY], &windows);
    desk.settle(FRAME_MS);
    let straight = desk.picture();
    assert!(!straight.decorations.is_empty());

    let normal = policy(NORMAL, SandboxPlanePolicy::Normal);
    let still = AccessibilityOverrides {
        reduce_motion: true,
        ..NORMAL
    };
    let plain = AccessibilityOverrides {
        high_contrast: true,
        ..NORMAL
    };
    let bare = AccessibilityOverrides {
        screen_effects_off: true,
        ..NORMAL
    };
    let shown = |desk: &Desk| {
        desk.runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport: RectF::new(0.0, 0.0, 1_280.0, 720.0),
                scale_factor: 1.0,
                protected: HostProtectedZones::default(),
            },
        );
        desk.runner.wait_idle();
        let picture = desk.runner.latest_snapshot(1);
        picture.map_or(0, |picture| picture.decorations.len())
    };
    for silent in [
        policy(still, SandboxPlanePolicy::Normal),
        policy(plain, SandboxPlanePolicy::Normal),
        policy(bare, SandboxPlanePolicy::Normal),
        policy(NORMAL, SandboxPlanePolicy::ExclusiveLock),
    ] {
        // At rest, the same picture is back at once.
        desk.runner.set_policy(silent);
        assert_eq!(shown(&desk), 0, "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        let calls = desk.runner.call_counts().steps;
        desk.tick(1_000.0);
        assert_eq!(desk.runner.call_counts().steps, calls, "{silent:?}");
        desk.runner.set_policy(normal);
        desk.settle(FRAME_MS);
        assert_eq!(drawn(&desk.picture()), drawn(&straight), "{silent:?}");

        // Halfway through a crossing it stops, and then goes on by itself.
        desk.drag(1, 900.0, 100.0);
        desk.tick(10.0 * FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Immediate);
        let halfway = desk.picture();
        desk.runner.set_policy(silent);
        assert_eq!(shown(&desk), 0, "{silent:?}");
        // With screen effects off the host leaves it to the world to sleep, at its next step.
        let calls = desk.runner.call_counts().steps;
        desk.tick(FRAME_MS);
        let last_step = u64::from(silent.accessibility.screen_effects_off);
        assert_eq!(desk.runner.call_counts().steps, calls + last_step);
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        desk.runner.set_policy(normal);
        assert_eq!(desk.wake(), WorldWakeState::Immediate, "{silent:?}");
        if last_step == 0 {
            assert_eq!(drawn(&desk.picture()), drawn(&halfway), "{silent:?}");
        }
        assert!(desk.settle(FRAME_MS) > 0.0);
        assert_eq!(woven(&desk.picture(), 1.0).over.len(), 1, "{silent:?}");

        // A window moved meanwhile is told, and woven once the picture is back.
        desk.runner.set_policy(silent);
        desk.drag(1, 300.0, 100.0);
        assert_eq!(shown(&desk), 0, "{silent:?}");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        desk.runner.set_policy(normal);
        assert_eq!(desk.wake(), WorldWakeState::Immediate, "{silent:?}");
        desk.settle(FRAME_MS);
        assert!(woven(&desk.picture(), 1.0).over.is_empty(), "{silent:?}");
        desk.drag(1, 300.0, 200.0);
        desk.settle(FRAME_MS);
        assert_eq!(drawn(&desk.picture()), drawn(&straight), "{silent:?}");
    }

    // Windows the host hides leave no loom behind.
    desk.runner.set_policy(WorldPolicy {
        allow_window_geometry: false,
        ..normal
    });
    desk.settle(FRAME_MS);
    assert!(desk.picture().decorations.is_empty());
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
fn the_ribbon_that_passed_above_lies_on_top_on_every_tier() {
    let windows = [window(1, 300.0, 200.0), window(2, 700.0, 300.0)];
    for (height, teal_on_top) in [(100.0, false), (500.0, true)] {
        let mut desk = Desk::new(built_in(), &[DISPLAY], &windows);
        desk.drag(1, 300.0, height);
        desk.drag(1, 900.0, height);
        desk.settle(FRAME_MS);
        let picture = desk.picture();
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
            let config = SceneRendererConfig {
                allow_software_vulkan: true,
                pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                ..SceneRendererConfig::default()
            };
            let mut renderer = SceneRenderer::with_tier(tier, config).unwrap();
            let frame = renderer
                .render_scene(&tree, &FrameEvalContext::default(), [1_280, 720])
                .unwrap();
            // The loom's middle line, where the two ribbons cross.
            let middle = 720 - 63 - (2 * 35 + 38) / 2;
            let [red, green, _] = colour(&frame.pixels, 640 - 55, middle);
            assert_eq!(green > red, teal_on_top, "{tier:?}: {red} {green}");
            // Rose runs from the upper lane at the left to the lower one at the right.
            for (x, y, rose) in [
                (250, middle - 17, true),
                (250, middle + 17, false),
                (1_030, middle - 17, false),
                (1_030, middle + 17, true),
            ] {
                let [red, green, _] = colour(&frame.pixels, x, y);
                assert_eq!(red > green, rose, "{tier:?} at {x}, {y}: {red} {green}");
            }
        }
    }
}

#[test]
fn fractional_scale_150_percent_renders_loom_without_blanking() {
    let announced = [0.0, 0.0, 1_707.0, 960.0];
    let rendered = [0.0, 0.0, 2_560.0 / 1.5, 960.0];
    let windows = [window(1, 300.0, 200.0), window(2, 700.0, 300.0)];
    let mut desk = Desk::new(built_in(), &[announced], &windows);
    desk.drag(1, 900.0, 100.0);
    desk.settle(FRAME_MS);

    let picture = desk.picture_on(1, rendered, 1.5);
    assert!(
        !picture.decorations.is_empty(),
        "150% fractional-scale viewport must match announced integer display bounds"
    );
    let shown = woven(&picture, 960.0 / 720.0);
    assert_eq!(shown.left.len(), 2);
    assert_eq!(shown.over.len(), 1);

    let far = desk.picture_on(1, [0.0, 0.0, 1_700.0, 960.0], 1.5);
    assert!(far.decorations.is_empty());
}
