//! Drafting Room's compiled world: what it dimensions, where, on which display, and at what cost.
//!
//! Every test reads the finished picture as a person would: the numbers, the rules and extension
//! lines they belong to, and the marks. The module runs as it does in the renderer, on the
//! manifest's own budgets.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{bundle::WASM_PAGE_BYTES, named, AssetDecodeBudgets};
use seeddesk_scene::{
    BoxFill, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree,
    TileCacheHint, Transform3D, VectorPathCommand,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::AccessibilityOverrides;
use crate::sandbox::text_decor::{measure_background_text, shape_background_text};
use crate::sandbox::{
    AnonymizedWindowRect, DecorationLayer, HostProtectedZones, OutputSnapshot, SandboxPlanePolicy,
    WorldEvent, WorldPolicy, WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState,
};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

const NAME: &str = "drafting-room";
const FULL_HD: RectF = RectF {
    x: 0.0,
    y: 0.0,
    width: 1920.0,
    height: 1080.0,
};
/// The sheet of [`FULL_HD`]: 16 px clear all round, and of the 34 px bar below.
const SHEET: RectF = RectF {
    x: 16.0,
    y: 16.0,
    width: 1888.0,
    height: 1014.0,
};
const DIGIT_PX: f32 = 21.0;
const CHALK: [u8; 3] = [0xff, 0xf8, 0xe2];
const BRASS: [u8; 3] = [0xff, 0xcf, 0x68];

/// The most fuel one step may burn, and one picture of any layout: both far below what the
/// manifest grants, for running out would end the world for good.
const MOST_STEP_FUEL: u64 = 1_000;
const MOST_RENDER_FUEL: u64 = 450_000;
/// What a world's very first picture may burn besides: the interpreter charges for translating each
/// function when it is first called.
const MOST_COLD_FUEL: u64 = 100_000;

fn cpu() -> SceneRenderer {
    renderer(RenderTier::Cpu)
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

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig::default()).unwrap()
}

fn built_in() -> WorldVmFactory {
    let prepared = prepare_shipped_bundle(NAME, &worker(), &mut cpu()).unwrap();
    assert_eq!(prepared.trust, WasmTrustContext::BuiltInTheme);
    assert!(prepared.module.is_none() && prepared.materials.is_empty());
    prepared.world_module.expect("the bundle ships a world")
}

/// The same files as a theme of a repository the person added: under another name, its module
/// named by the digest they approved, on the budgets of a source nobody vouched for.
fn from_a_repository() -> WorldVmFactory {
    let compiled = shipped_theme_wasm(NAME).unwrap();
    let mut theme = named(NAME).unwrap();
    theme.name = "somebody-elses-plan".to_owned();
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
    let prepared =
        ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu()).unwrap();
    assert_eq!(prepared.trust, trust);
    prepared.world_module.expect("the bundle ships a world")
}

fn allowed() -> WorldPolicy {
    WorldPolicy {
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

fn under(accessibility: AccessibilityOverrides) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        ..allowed()
    }
}

struct World {
    runner: WorldVmRunner,
    now_ms: f64,
}

impl World {
    fn new(factory: WorldVmFactory) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(allowed());
        runner.install(Some(factory));
        Self {
            runner,
            now_ms: 1_000.0,
        }
    }

    /// Puts these windows on the desktop and lets the world take notice.
    fn show(&mut self, windows: &[[f32; 4]]) {
        let rects: Vec<_> = (1..)
            .zip(windows)
            .map(|(id, &rect)| AnonymizedWindowRect {
                id,
                rect,
                focused: id == 1,
            })
            .collect();
        self.runner.set_window_rects(&rects);
        self.advance();
    }

    fn advance(&mut self) {
        self.now_ms += 7.0;
        self.runner.advance(self.now_ms);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now_ms)
    }

    fn snapshot(&self, viewport: RectF, scale_factor: f32) -> Option<Arc<OutputSnapshot>> {
        self.runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport,
                scale_factor,
                protected: HostProtectedZones::default(),
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        self.runner.latest_snapshot(1)
    }

    fn drawing(&self, viewport: RectF, scale_factor: f32) -> Drawing {
        Drawing::of(&self.snapshot(viewport, scale_factor).unwrap())
    }

    fn full_hd(&mut self, windows: &[[f32; 4]]) -> Drawing {
        self.show(windows);
        self.drawing(FULL_HD, 1.0)
    }

    fn draws_nothing(&self) -> bool {
        self.snapshot(FULL_HD, 1.0)
            .is_none_or(|snapshot| snapshot.decorations.is_empty())
    }
}

/// One number, and where it stands.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reading {
    pixels: u32,
    label: RectF,
}

/// A picture, sorted into what it is made of.
#[derive(Clone, Debug, Default, PartialEq)]
struct Drawing {
    /// Translucent lines: the sheet's own ruling.
    ruling: Vec<RectF>,
    /// Opaque lines: rules and extension lines, with their colour.
    lines: Vec<(RectF, [u8; 3])>,
    readings: Vec<Reading>,
    units: Vec<RectF>,
    /// Filled paths, two for each dimension, with their colour.
    arrowheads: Vec<(RectF, [u8; 3])>,
    /// Stroked paths, two pairs of strokes for each dimension that matches another.
    slashes: Vec<RectF>,
    /// What the paths really cover, without the air their boxes add: arrowheads, then slashes.
    marks: [Vec<RectF>; 2],
}

impl Drawing {
    fn of(snapshot: &OutputSnapshot) -> Self {
        assert_eq!(snapshot.stats.kept, snapshot.decorations.len());
        assert_eq!(snapshot.stats.stripped_offscreen, 0);
        assert_eq!(snapshot.stats.stripped_over_budget, 0);
        assert_eq!(snapshot.stats.stripped_forbidden_kind, 0);
        let glyph_ids = |text: &str| -> Vec<u32> {
            let shaped = shape_background_text(text, DIGIT_PX).unwrap();
            shaped.glyphs.iter().map(|glyph| glyph.glyph_id).collect()
        };
        let (digits, unit) = (glyph_ids("0123456789"), glyph_ids("px"));
        let mut drawing = Self::default();
        for decoration in &snapshot.decorations {
            assert_eq!(decoration.layer, DecorationLayer::Background);
            match &decoration.node.kind {
                NodeKind::SdfBox {
                    bounds,
                    fill: BoxFill::Solid(colour),
                    ..
                } => match colour.0[3] {
                    1.0 => drawing.lines.push((*bounds, bytes(colour.0))),
                    _ => drawing.ruling.push(*bounds),
                },
                NodeKind::GlyphRun { bounds, glyphs, .. } => {
                    let run: Vec<u32> = glyphs.iter().map(|glyph| glyph.glyph_id).collect();
                    if run == unit {
                        drawing.units.push(*bounds);
                        continue;
                    }
                    let pixels = run.iter().fold(0, |number, id| {
                        let digit = digits.iter().position(|digit| digit == id);
                        number * 10 + digit.expect("a reading is digits alone") as u32
                    });
                    drawing.readings.push(Reading {
                        pixels,
                        label: *bounds,
                    });
                }
                NodeKind::VectorPath {
                    bounds,
                    fill,
                    stroke,
                    commands,
                    ..
                } => {
                    assert_eq!(commands.len(), 4);
                    // Each is drawn into a picture of its own size: never one across a whole gap.
                    let side = bounds.width.max(bounds.height);
                    assert!(side <= 20.0, "a mark {side} px long");
                    assert!(side * snapshot.request.scale_factor <= 80.0);
                    let width = stroke.map_or(0.0, |stroke| stroke.width);
                    drawing.marks[usize::from(stroke.is_some())].push(painted(commands, width));
                    match (fill, stroke) {
                        (Some(fill), None) => {
                            let seeddesk_scene::VectorFill::Solid(colour) = fill else {
                                panic!("an arrowhead of another fill: {fill:?}");
                            };
                            drawing.arrowheads.push((*bounds, bytes(colour.0)));
                        }
                        (None, Some(_)) => drawing.slashes.push(*bounds),
                        other => panic!("a path painted {other:?}"),
                    }
                }
                other => panic!("Drafting Room draws no {other:?}"),
            }
        }
        // A dimension is whole: two rules, two extension lines, two arrowheads and a reading,
        // and one that matches another has a pair of slashes on either arm.
        let count = drawing.readings.len();
        assert_eq!(drawing.units.len(), count);
        assert_eq!(drawing.arrowheads.len(), count * 2);
        assert_eq!(drawing.lines.len(), count * 4);
        drawing
    }

    fn pixels(&self) -> Vec<u32> {
        self.readings.iter().map(|reading| reading.pixels).collect()
    }

    fn matching(&self) -> usize {
        let brass = self.arrowheads.iter().filter(|head| head.1 == BRASS);
        assert_eq!(brass.count(), self.slashes.len());
        self.slashes.len() / 2
    }

    /// Everything that belongs to a dimension.
    fn ink(&self) -> impl Iterator<Item = RectF> + '_ {
        let lines = self.lines.iter().chain(&self.arrowheads).map(|(r, _)| *r);
        let labels = self.readings.iter().map(|reading| reading.label);
        lines
            .chain(labels)
            .chain(self.units.iter().copied())
            .chain(self.slashes.iter().copied())
    }

    /// No dimension touches a window, leaves the sheet, or covers another's lettering.
    fn assert_clear_of(&self, windows: &[[f32; 4]], sheet: RectF, what: &str) {
        for ink in self.ink() {
            for &[x, y, width, height] in windows {
                let window = RectF::new(x, y, width, height);
                assert!(!overlap(ink, window), "{what}: {ink:?} meets {window:?}");
            }
            assert!(within(ink, sheet), "{what}: {ink:?} leaves the sheet");
        }
        for (index, one) in self.readings.iter().enumerate() {
            for other in &self.readings[..index] {
                assert!(!overlap(one.label, other.label), "{what}: readings meet");
            }
            for (line, _) in &self.lines {
                assert!(
                    !overlap(one.label, *line),
                    "{what}: a line crosses a reading"
                );
            }
            let heads = self.arrowheads.iter().map(|head| &head.0);
            for mark in heads.chain(&self.slashes) {
                for text in [one.label, self.units[index]] {
                    assert!(!overlap(text, *mark), "{what}: {mark:?} covers {text:?}");
                }
            }
        }
        let [heads, slashes] = &self.marks;
        for slash in slashes {
            for head in heads {
                assert!(!overlap(*head, *slash), "{what}: {slash:?} meets {head:?}");
            }
        }
        for line in &self.ruling {
            assert!(within(*line, sheet), "{what}: {line:?} leaves the sheet");
        }
    }
}

/// The box of the points of a path and of its strokes, which end square to their direction.
fn painted(commands: &[VectorPathCommand], width: f32) -> RectF {
    let points: Vec<[f32; 2]> = commands
        .iter()
        .filter_map(|command| match *command {
            VectorPathCommand::MoveTo { x, y } | VectorPathCommand::LineTo { x, y } => Some([x, y]),
            _ => None,
        })
        .collect();
    let [dx, dy] = [points[1][0] - points[0][0], points[1][1] - points[0][1]];
    let half = width / 2.0 / dx.hypot(dy);
    let reach = [dy.abs() * half, dx.abs() * half];
    let edge = |axis: usize, sign: f32| {
        let ends = points.iter().map(|point| point[axis] * sign + reach[axis]);
        ends.fold(f32::MIN, f32::max) * sign
    };
    let [x, y] = [edge(0, -1.0), edge(1, -1.0)];
    RectF::new(x, y, edge(0, 1.0) - x, edge(1, 1.0) - y)
}

/// The sheet of a display, on its device pixels.
fn sheet_of(output: RectF, scale: f32) -> RectF {
    let near = |logical: f32| (logical * scale + 0.5).floor() / scale;
    let (width, height) = (near(output.width), near(output.height));
    let margin = near(16.0);
    RectF::new(
        margin,
        margin,
        width - margin * 2.0,
        height - margin - near(50.0),
    )
}

fn bytes([r, g, b, _]: [f32; 4]) -> [u8; 3] {
    [r, g, b].map(|channel| (channel * 255.0).round() as u8)
}

/// By more than rounding.
fn overlap(a: RectF, b: RectF) -> bool {
    a.intersect(b)
        .is_some_and(|shared| shared.width > 0.01 && shared.height > 0.01)
}

fn within(inner: RectF, outer: RectF) -> bool {
    inner.x >= outer.x - 0.01
        && inner.y >= outer.y - 0.01
        && inner.x + inner.width <= outer.x + outer.width + 0.01
        && inner.y + inner.height <= outer.y + outer.height + 0.01
}

fn sorted(mut values: Vec<u32>) -> Vec<u32> {
    values.sort_unstable();
    values
}

#[test]
fn a_repository_s_copy_draws_exactly_what_the_built_in_theme_does() {
    let compiled = shipped_theme_wasm(NAME).expect("the module is compiled from wasm-src");
    let interface = read_interface(compiled.bytes).unwrap();
    assert!(interface
        .imports
        .iter()
        .all(|(host, _)| host == HOST_MODULE));
    let strict = AssetDecodeBudgets::STRICT_UNTRUSTED;
    assert!((compiled.bytes.len() as u64) < strict.max_wasm_bytes / 32);

    let wasm = named(NAME).unwrap().bundle.unwrap().wasm.unwrap();
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert!(wasm.max_memory_bytes <= 1 << 20);
    // No page is granted that the module does not start with.
    let pages = interface.memory_pages as u64;
    assert_eq!(
        u64::from(wasm.max_memory_bytes),
        pages * u64::from(WASM_PAGE_BYTES)
    );

    let (own, other) = (built_in(), from_a_repository());
    let limits = |factory: &WorldVmFactory| {
        let config = factory.config();
        (config.max_fuel_per_frame, config.max_memory_bytes)
    };
    assert_eq!(limits(&own), limits(&other));
    assert_eq!(limits(&own).0, wasm.max_fuel_per_frame);

    let (mut own, mut other) = (World::new(own), World::new(other));
    for windows in [
        &[][..],
        &[[500.0, 300.0, 600.0, 400.0]],
        &[
            [40.0, 100.0, 290.0, 430.0],
            [530.0, 200.0, 280.0, 400.0],
            [1010.0, 180.0, 210.0, 420.0],
        ],
    ] {
        own.show(windows);
        other.show(windows);
        for scale in [1.0, 1.25, 2.0] {
            let ours = own.snapshot(FULL_HD, scale).unwrap();
            let theirs = other.snapshot(FULL_HD, scale).unwrap();
            assert!(!ours.decorations.is_empty());
            let nodes = |snapshot: &OutputSnapshot| -> Vec<_> {
                let drawn = snapshot.decorations.iter();
                drawn
                    .map(|d| (d.layer, d.parent_id, d.node.clone()))
                    .collect()
            };
            assert_eq!(nodes(&ours), nodes(&theirs));
            assert_eq!(ours.fuel_used, theirs.fuel_used);
        }
    }
}

#[test]
fn a_single_window_is_dimensioned_against_the_sheet_s_border() {
    let mut world = World::new(built_in());
    let empty = world.full_hd(&[]);
    assert!(empty.readings.is_empty() && empty.lines.is_empty());
    assert!(
        empty.ruling.len() > 60,
        "the sheet is ruled without windows"
    );
    for edge in [
        RectF::new(16.0, 16.0, 1888.0, 1.0),
        RectF::new(16.0, 1029.0, 1888.0, 1.0),
        RectF::new(16.0, 17.0, 1.0, 1012.0),
        RectF::new(1903.0, 17.0, 1.0, 1012.0),
    ] {
        assert!(empty.ruling.contains(&edge), "the border lacks {edge:?}");
    }

    let window = [500.0, 300.0, 600.0, 400.0];
    let drawing = world.full_hd(&[window]);
    assert_eq!(drawing.ruling, empty.ruling);
    assert_eq!(sorted(drawing.pixels()), [284, 330, 484, 804]);
    assert_eq!(drawing.matching(), 0);
    assert!(drawing.arrowheads.iter().all(|head| head.1 == CHALK));
    drawing.assert_clear_of(&[window], SHEET, "one window");
    // Each reading stands in the middle of what it measures, on the window's own axis.
    let place = |pixels: u32| {
        let read = drawing.readings.iter();
        read.clone().position(|r| r.pixels == pixels).unwrap()
    };
    for (pixels, [x, y]) in [
        (484, [258.0, 500.0]),
        (804, [1502.0, 500.0]),
        (284, [800.0, 158.0]),
        (330, [800.0, 865.0]),
    ] {
        let (reading, unit) = (
            drawing.readings[place(pixels)],
            drawing.units[place(pixels)],
        );
        let label = reading.label;
        let middle = (label.x + unit.x + unit.width) / 2.0;
        assert!((middle - x).abs() <= 1.0, "{reading:?} is not at {x}");
        assert!((label.y + label.height / 2.0 - y).abs() <= 1.0);
    }
    // The left margin's rule runs from the border to the window but for its reading, and an
    // extension line stands at either end.
    let across: Vec<RectF> = drawing.lines[place(484) * 4..][..4]
        .iter()
        .map(|line| line.0)
        .collect();
    assert_eq!(across[0].x, 19.0);
    assert_eq!(across[1], RectF::new(19.0, 487.0, 1.0, 26.0));
    assert_eq!(across[2].x + across[2].width, 497.0);
    assert_eq!(across[3], RectF::new(496.0, 487.0, 1.0, 26.0));
    let label = drawing.readings[place(484)].label;
    assert!(across[0].x + across[0].width < label.x);
    assert!(across[2].x > drawing.units[place(484)].x + drawing.units[place(484)].width);

    // A window in the middle has equal margins, and the drawing says so; one pixel off it has not.
    let drawing = world.full_hd(&[[660.0, 300.0, 600.0, 400.0]]);
    assert_eq!(sorted(drawing.pixels()), [284, 330, 644, 644]);
    assert_eq!(drawing.matching(), 2);
    let drawing = world.full_hd(&[[661.0, 300.0, 600.0, 400.0]]);
    assert_eq!(sorted(drawing.pixels()), [284, 330, 643, 645]);
    assert_eq!(drawing.matching(), 0);

    // One that fills the screen leaves nothing to measure, nor does one with no room beside it.
    for full in [[0.0, 0.0, 1920.0, 1046.0], [60.0, 60.0, 1800.0, 930.0]] {
        assert!(world.full_hd(&[full]).readings.is_empty());
    }
}

#[test]
fn gaps_between_windows_come_first_and_share_one_line() {
    let mut world = World::new(built_in());
    let mut windows = [
        [40.0, 100.0, 290.0, 430.0],
        [530.0, 200.0, 280.0, 400.0],
        [1010.0, 180.0, 210.0, 420.0],
        [1420.0, 80.0, 350.0, 380.0],
    ];
    let drawing = world.full_hd(&windows);
    // Three equal gaps, then as many margins as there is room for: five in all. The right one
    // carries on the gaps' own line; on the left there is no room for one.
    assert_eq!(drawing.pixels()[..4], [200, 200, 200, 134]);
    assert_eq!(drawing.readings.len(), 5);
    assert_eq!(drawing.matching(), 3);
    let middle = |reading: &Reading| reading.label.y + reading.label.height / 2.0;
    for reading in &drawing.readings[..4] {
        assert!((middle(reading) - 330.0).abs() <= 0.5, "{reading:?}");
    }
    drawing.assert_clear_of(&windows, SHEET, "a row of four");

    // The order windows are told in is not the theme's concern.
    windows.reverse();
    assert_eq!(world.full_hd(&windows), drawing);
    windows.reverse();

    // One pixel is enough for a gap to stop matching.
    windows[3][0] += 1.0;
    let drawing = world.full_hd(&windows);
    assert_eq!(drawing.pixels()[..4], [200, 200, 201, 133]);
    assert_eq!(drawing.matching(), 2);

    // Stacked windows are measured downwards, their readings still upright.
    let stack = [
        [200.0, 100.0, 300.0, 140.0],
        [200.0, 301.0, 300.0, 140.0],
        [200.0, 502.0, 300.0, 140.0],
    ];
    let drawing = world.full_hd(&stack);
    assert_eq!(drawing.pixels()[..2], [61, 61]);
    assert_eq!(drawing.matching(), 2);
    for (reading, y) in drawing.readings.iter().zip([270.5, 471.5]) {
        assert!((middle(reading) - y).abs() <= 1.0);
        assert!(reading.label.width > reading.label.height);
    }
    drawing.assert_clear_of(&stack, SHEET, "a stack of three");

    // A window standing in a gap leaves only the strip beside it, and one covering it none.
    let mut blocked = [
        [200.0, 150.0, 300.0, 600.0],
        [900.0, 150.0, 300.0, 600.0],
        [590.0, 310.0, 235.0, 320.0],
    ];
    let drawing = world.full_hd(&blocked);
    assert_eq!(drawing.pixels()[0], 400);
    assert!(drawing.readings[0].label.y + drawing.readings[0].label.height < 310.0);
    drawing.assert_clear_of(&blocked, SHEET, "a gap half taken");
    blocked[2] = [590.0, 100.0, 235.0, 690.0];
    let drawing = world.full_hd(&blocked);
    assert!(!drawing.pixels().contains(&400));
    drawing.assert_clear_of(&blocked, SHEET, "a gap wholly taken");
}

#[test]
fn windows_that_open_move_and_close_redraw_the_sheet_and_nothing_else_does() {
    let mut world = World::new(built_in());
    assert_eq!(world.wake(), WorldWakeState::Immediate, "the first step");
    let empty = world.full_hd(&[]);
    let steps = |world: &World| world.runner.call_counts().steps;

    // As the compositor tells it: the event, and where every window now stands.
    let first = [220.0, 185.0, 340.0, 470.0];
    let mut second = [781.0, 185.0, 320.0, 460.0];
    world.runner.push_event(WorldEvent::WindowOpened {
        window_id: 2,
        rect: second,
        timestamp_ms: world.now_ms,
    });
    let opened = world.full_hd(&[first, second]);
    assert_eq!(opened.pixels()[0], 221);
    assert_eq!(world.wake(), WorldWakeState::Idle);

    for distance in [1.0, 37.0, 160.0] {
        second[0] = 781.0 + distance;
        world.runner.push_event(WorldEvent::WindowMoved {
            window_id: 2,
            rect: second,
            velocity: [distance; 2],
            timestamp_ms: world.now_ms,
        });
        let moved = world.full_hd(&[first, second]);
        assert_eq!(moved.pixels()[0], 221 + distance as u32);
        assert_eq!(world.wake(), WorldWakeState::Idle);
    }

    world.runner.push_event(WorldEvent::WindowClosed {
        window_id: 2,
        timestamp_ms: world.now_ms,
    });
    let closed = world.full_hd(&[first]);
    assert_eq!(sorted(closed.pixels()), [169, 204, 375, 1344]);
    assert_eq!(world.full_hd(&[]), empty);
    assert_eq!(world.wake(), WorldWakeState::Idle);

    // At rest, time alone runs nothing and draws nothing anew.
    let calls = world.runner.call_counts();
    for _ in 0..50 {
        world.advance();
        world.drawing(FULL_HD, 1.0);
    }
    assert_eq!(world.runner.call_counts(), calls);

    // A display that changes, or events that were lost, step the world once.
    for event in [
        WorldEvent::DisplayLayoutChanged {
            output_id: 1,
            bounds: [0.0, 0.0, 1920.0, 1080.0],
            scale: 1.0,
        },
        WorldEvent::OverflowResync { dropped_count: 3 },
    ] {
        let before = steps(&world);
        assert!(world.runner.push_event(event));
        assert_eq!(world.wake(), WorldWakeState::Immediate);
        world.advance();
        world.advance();
        assert_eq!(steps(&world), before + 1);
        assert_eq!(world.wake(), WorldWakeState::Idle);
        assert_eq!(world.drawing(FULL_HD, 1.0), empty);
    }
}

#[test]
fn every_display_measures_what_it_shows_in_its_own_coordinates() {
    let mut world = World::new(built_in());
    let here = [[220.0, 185.0, 340.0, 470.0], [781.0, 185.0, 320.0, 460.0]];
    let there = [[300.0, 200.0, 500.0, 600.0], [1100.0, 260.0, 700.0, 500.0]];
    let small = RectF::new(0.0, 0.0, 1920.0, 1080.0);
    let large = RectF::new(0.0, 0.0, 2560.0, 1440.0);
    let alone = [world.full_hd(&here), {
        world.show(&there);
        world.drawing(large, 1.0)
    }];
    assert_eq!(alone[0].pixels()[0], 221);
    assert_eq!(alone[1].pixels()[0], 300);

    // The same windows side by side, the second display right of, left of and above the first.
    for origin in [[1920.0, 0.0], [-2560.0, -180.0], [160.0, -1440.0]] {
        let moved =
            there.map(|[x, y, width, height]| [x + origin[0], y + origin[1], width, height]);
        world.show(&[here, moved].concat());
        assert_eq!(world.drawing(small, 1.0), alone[0], "beside {origin:?}");
        let second = RectF::new(origin[0], origin[1], large.width, large.height);
        assert_eq!(world.drawing(second, 1.0), alone[1], "at {origin:?}");
    }

    // A window across two displays is measured on each by the edge that lies there.
    world.show(&[[1700.0, 300.0, 600.0, 400.0]]);
    let left = world.drawing(small, 1.0).pixels();
    let right = world
        .drawing(RectF::new(1920.0, 0.0, 1920.0, 1080.0), 1.0)
        .pixels();
    assert!(left.contains(&1684) && !left.contains(&1524), "{left:?}");
    assert!(right.contains(&1524) && !right.contains(&1684), "{right:?}");
}

#[test]
fn readings_count_device_pixels_and_lines_stay_on_them() {
    let mut world = World::new(built_in());
    let windows = [
        [120.0, 150.0, 280.0, 420.0],
        [602.0, 150.0, 300.0, 420.0],
        [1105.0, 150.0, 300.0, 420.0],
    ];
    world.show(&windows);
    let plain = world.drawing(FULL_HD, 1.0);
    let fine = world.drawing(FULL_HD, 2.0);
    assert_eq!(plain.pixels()[..2], [202, 203]);
    assert_eq!(plain.matching(), 0);
    let doubled: Vec<u32> = plain.pixels().iter().map(|pixels| pixels * 2).collect();
    assert_eq!(fine.pixels(), doubled);
    // The same picture, only finer: every reading where it was, as large as it was.
    for (one, two) in plain.readings.iter().zip(&fine.readings) {
        let middle = |label: RectF| label.y + label.height / 2.0;
        assert!((middle(one.label) - middle(two.label)).abs() <= 1.0);
        assert_eq!(one.label.height, two.label.height);
    }

    // At 125% both gaps are 253 device pixels though one is a logical pixel wider, and match.
    let scaled = world.drawing(FULL_HD, 1.25);
    assert_eq!(scaled.pixels()[..2], [253, 253]);
    assert_eq!(scaled.matching(), 2);

    for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
        let drawing = world.drawing(FULL_HD, scale);
        drawing.assert_clear_of(&windows, SHEET_AT_ANY_SCALE, &format!("at {scale}"));
        let lines = drawing.lines.iter().map(|line| &line.0);
        let mut finest = f32::MAX;
        for r in lines.chain(&drawing.ruling) {
            for edge in [r.x, r.y, r.x + r.width, r.y + r.height] {
                let device = edge * scale;
                let off = (device - device.round()).abs();
                assert!(off < 0.01, "{r:?} lies between pixels at {scale}");
            }
            finest = finest.min(r.width.min(r.height) * scale);
        }
        assert!(
            (finest - 1.0).abs() < 0.01,
            "minor lines are one device pixel"
        );
    }
}

/// [`SHEET`], but for the rounding of its edges to device pixels.
const SHEET_AT_ANY_SCALE: RectF = RectF {
    x: 15.5,
    y: 15.5,
    width: 1889.0,
    height: 1015.0,
};

#[test]
fn marks_stay_small_and_apart_on_tight_arms_and_wide_displays() {
    let mut world = World::new(built_in());
    // The narrowest gaps that are still dimensioned downwards, alike at every one of these scales.
    let stack = [
        [200.0, 100.0, 300.0, 140.0],
        [200.0, 301.0, 300.0, 139.0],
        [200.0, 501.0, 300.0, 140.0],
    ];
    world.show(&stack);
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
        let drawing = world.drawing(FULL_HD, scale);
        assert_eq!(drawing.pixels()[0], (61.0 * scale + 0.5) as u32, "{scale}");
        assert_eq!(drawing.matching(), 2, "at {scale}");
        for slash in &drawing.marks[1] {
            let gap = [240.0, 440.0].map(|top| RectF::new(200.0, top, 300.0, 61.5));
            assert!(gap.iter().any(|gap| within(*slash, *gap)), "{slash:?}");
        }
        drawing.assert_clear_of(&stack, sheet_of(FULL_HD, scale), &format!("at {scale}"));
    }

    // However long the distance, its marks are as small as ever; `Drawing::of` measures each.
    for (output, scale) in [
        (FULL_HD, 2.0),
        (RectF::new(0.0, 0.0, 2560.0, 1440.0), 1.5),
        (RectF::new(0.0, 0.0, 15_360.0, 8_640.0), 1.0),
        (RectF::new(0.0, 0.0, 15_360.0, 8_640.0), 2.0),
    ] {
        let (middle, height) = (output.width / 2.0, output.height);
        let windows = [
            [middle - 60.0, height * 0.3, 120.0, height * 0.3],
            [middle - 60.0, height * 0.7, 120.0, height * 0.1],
        ];
        world.show(&windows);
        let drawing = world.drawing(output, scale);
        assert!(drawing.matching() >= 2, "{output:?} at {scale}");
        let widest = drawing.pixels().into_iter().max().unwrap();
        assert!(widest as f32 > output.width * scale * 0.45);
        drawing.assert_clear_of(&windows, sheet_of(output, scale), &format!("{output:?}"));
    }
}

#[test]
fn nothing_is_drawn_under_an_override_and_the_sheet_returns_when_it_clears() {
    let mut world = World::new(built_in());
    let normal = AccessibilityOverrides::default();
    let before = [[500.0, 300.0, 600.0, 400.0]];
    let after = [[700.0, 300.0, 600.0, 400.0]];
    let overrides = [
        under(AccessibilityOverrides {
            reduce_motion: true,
            ..normal
        }),
        under(AccessibilityOverrides {
            high_contrast: true,
            ..normal
        }),
        under(AccessibilityOverrides {
            screen_effects_off: true,
            ..normal
        }),
        WorldPolicy {
            plane_policy: SandboxPlanePolicy::ExclusiveLock,
            ..allowed()
        },
    ];
    for policy in overrides {
        let what = format!("{:?} {:?}", policy.accessibility, policy.plane_policy);
        let shown = world.full_hd(&before);
        assert_eq!(sorted(shown.pixels()), [284, 330, 484, 804]);

        world.runner.set_policy(policy);
        assert!(world.draws_nothing(), "{what}");
        assert_eq!(world.wake(), WorldWakeState::Idle, "{what}");
        let steps = world.runner.call_counts().steps;
        for _ in 0..20 {
            world.advance();
            assert!(world.draws_nothing(), "{what}");
        }
        assert_eq!(world.runner.call_counts().steps, steps, "{what}");

        // Nothing tells the world that the setting changed back but the setting itself.
        world.runner.set_policy(allowed());
        world.advance();
        assert_eq!(world.drawing(FULL_HD, 1.0), shown, "{what}");
        assert_eq!(world.wake(), WorldWakeState::Idle, "{what}");

        // Nor is a window that moved meanwhile drawn where it was.
        world.runner.set_policy(policy);
        world.show(&after);
        assert!(world.draws_nothing(), "{what}");
        assert_eq!(world.wake(), WorldWakeState::Idle, "{what}");
        world.runner.set_policy(allowed());
        world.advance();
        let moved = world.drawing(FULL_HD, 1.0);
        assert_eq!(sorted(moved.pixels()), [284, 330, 604, 684], "{what}");
        assert_eq!(world.wake(), WorldWakeState::Idle, "{what}");
    }

    // A theme that may not see windows still rules its sheet.
    let sheet = world.full_hd(&[]);
    world.show(&before);
    world.runner.set_policy(WorldPolicy {
        allow_window_geometry: false,
        ..allowed()
    });
    world.advance();
    assert_eq!(world.drawing(FULL_HD, 1.0), sheet);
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

/// The layout a search for the most fuel ended at, changing one that looked random window by window.
const DEAREST: [[f32; 4]; 24] = [
    [1057.0, 488.0, 236.0, 293.0],
    [1104.0, 642.0, 406.0, 74.0],
    [489.0, 246.0, 124.0, 695.0],
    [1554.0, 395.0, 35.0, 952.0],
    [1033.0, 394.0, 120.0, 374.0],
    [1804.0, 357.0, 322.0, 498.0],
    [1820.0, 457.0, 1089.0, 373.0],
    [174.0, 793.0, 1435.0, 177.0],
    [595.0, 512.0, 81.0, 83.0],
    [1590.0, 384.0, 134.0, 187.0],
    [163.0, 141.0, 405.0, 81.0],
    [1707.0, 564.0, 9.0, 376.0],
    [540.0, 369.0, 148.0, 591.0],
    [1767.0, 417.0, 15.0, 555.0],
    [1355.0, 344.0, 179.0, 879.0],
    [353.0, 351.0, 225.0, 409.0],
    [851.0, 317.0, 132.0, 453.0],
    [788.0, 483.0, 798.0, 101.0],
    [851.0, 407.0, 181.0, 501.0],
    [789.0, 94.0, 1063.0, 889.0],
    [1630.0, 389.0, 47.0, 318.0],
    [1439.0, 857.0, 1059.0, 133.0],
    [1862.0, 542.0, 1479.0, 260.0],
    [1327.0, 334.0, 73.0, 283.0],
];

#[test]
fn no_layout_outgrows_the_budget_or_draws_over_a_window() {
    let mut world = World::new(built_in());
    let granted = named(NAME)
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    assert!((MOST_RENDER_FUEL + MOST_COLD_FUEL) * 4 <= granted * 3);

    let mut layouts: Vec<(String, Vec<[f32; 4]>)> = Vec::new();
    let grid = |columns: usize, rows: usize, size: [f32; 2]| -> Vec<[f32; 4]> {
        (0..columns * rows)
            .map(|n| {
                let step = [1880.0 / columns as f32, 1000.0 / rows as f32];
                let [x, y] = [
                    (n % columns) as f32 * step[0],
                    (n / columns) as f32 * step[1],
                ];
                [20.0 + x, 20.0 + y, size[0], size[1]]
            })
            .collect()
    };
    layouts.push(("six by four".to_owned(), grid(6, 4, [125.0, 119.0])));
    layouts.push(("four by six".to_owned(), grid(4, 6, [250.0, 60.0])));
    layouts.push(("two dozen bars".to_owned(), grid(24, 1, [8.0, 980.0])));
    layouts.push(("two dozen strips".to_owned(), grid(1, 24, [1860.0, 6.0])));
    // Every pair faces every other over a different interval, on either axis.
    let stairs = |lean: f32| -> Vec<[f32; 4]> {
        (0..24)
            .map(|n| {
                let n = n as f32;
                [30.0 + n * 76.0, 30.0 + n * lean, 12.0, 960.0 - n * lean]
            })
            .collect()
    };
    layouts.push(("steep stairs".to_owned(), stairs(38.0)));
    layouts.push(("flat stairs".to_owned(), stairs(4.0)));
    // Slivers that cut one wide bay into many.
    let mut comb = vec![[30.0, 30.0, 100.0, 980.0], [1780.0, 30.0, 100.0, 980.0]];
    comb.extend((0..22).map(|n| [900.0, 40.0 + n as f32 * 44.0, 10.0, 1.0]));
    layouts.push(("a comb".to_owned(), comb));
    layouts.push(("the dearest known".to_owned(), DEAREST.to_vec()));
    let mut random = Numbers(7);
    for round in 0..240 {
        let count = 1 + random.below(24) as usize;
        let largest = [60, 300, 900][round % 3];
        let windows = (0..count)
            .map(|_| {
                [
                    random.below(2000) - 100.0,
                    random.below(1100) - 60.0,
                    1.0 + random.below(largest),
                    1.0 + random.below(largest),
                ]
            })
            .collect();
        layouts.push((format!("random {round}"), windows));
    }

    let mut dearest = (0, String::new());
    let mut measured = 0;
    for (name, windows) in &layouts {
        world.show(windows);
        assert!(world.runner.step_fuel_used() <= MOST_STEP_FUEL);
        for scale in [1.0, 1.5] {
            let snapshot = world.snapshot(FULL_HD, scale).unwrap();
            if snapshot.fuel_used > dearest.0 {
                dearest = (snapshot.fuel_used, format!("{name} at {scale}"));
            }
            let drawing = Drawing::of(&snapshot);
            assert!(drawing.readings.len() <= 5);
            measured += drawing.readings.len();
            drawing.assert_clear_of(windows, SHEET_AT_ANY_SCALE, name);
        }
    }
    println!(
        "{NAME}.wasm: step {} fuel; dearest picture {dearest:?}; {measured} readings",
        world.runner.step_fuel_used()
    );
    assert!(measured > 200, "the layouts are measured, not given up on");
    assert!(dearest.0 <= MOST_RENDER_FUEL, "{dearest:?}");

    // An ordinary desktop costs far less than the worst.
    let ordinary = world.full_hd(&[[220.0, 185.0, 340.0, 470.0], [781.0, 185.0, 320.0, 460.0]]);
    assert_eq!(ordinary.readings.len(), 5);
    let fuel = world.runner.latest_snapshot(1).unwrap().fuel_used;
    println!("{NAME}.wasm: {fuel} fuel for two windows");
    assert!(fuel <= 80_000, "{fuel}");

    // More windows than the sheet has room for leave it ruled, and nothing else.
    let crowd = grid(13, 2, [40.0, 300.0]);
    let drawing = world.full_hd(&crowd);
    assert!(drawing.readings.is_empty() && !drawing.ruling.is_empty());

    // As many windows as the host ever tells of, in a world's very first picture.
    let elsewhere = (0..40).map(|n| [3_000.0 + n as f32 * 9.0, 40.0, 500.0, 700.0]);
    let beside: Vec<_> = elsewhere.chain(DEAREST).collect();
    let all_here = grid(8, 8, [90.0, 60.0]);
    for (windows, measured) in [(beside, true), (all_here, false)] {
        assert_eq!(windows.len(), 64);
        for scale in [1.0, 1.5] {
            let mut world = World::new(built_in());
            world.show(&windows);
            assert!(world.runner.step_fuel_used() <= MOST_STEP_FUEL);
            let first = world.snapshot(FULL_HD, scale).unwrap();
            println!("{NAME}.wasm: {} fuel for 64 windows, cold", first.fuel_used);
            // The same picture again, once everything has been called.
            world.show(&[]);
            world.show(&windows);
            let warm = world.snapshot(FULL_HD, scale).unwrap().fuel_used;
            println!("{NAME}.wasm: {warm} fuel for them once warm");
            assert!(warm <= MOST_RENDER_FUEL, "{warm}");
            assert!(
                first.fuel_used <= warm + MOST_COLD_FUEL,
                "{}",
                first.fuel_used
            );
            let drawing = Drawing::of(&first);
            assert_eq!(!drawing.readings.is_empty(), measured);
            drawing.assert_clear_of(&windows, sheet_of(FULL_HD, scale), "64 windows");
        }
    }

    // A window without an area is nowhere: it neither ends a distance nor cuts one.
    let window = [500.0, 300.0, 600.0, 400.0];
    let alone = world.full_hd(&[window]);
    for flat in [[200.0, 100.0, 0.0, 800.0], [100.0, 500.0, 300.0, 0.0]] {
        assert_eq!(world.full_hd(&[flat, window]), alone);
    }

    // Displays of any shape, however far off or odd their windows.
    let huge = f32::MAX / 4.0;
    world.show(&[
        [-huge, -huge, huge, huge],
        [huge, 5.0, huge, 9.0],
        [30.0, 30.0, 0.0, 0.0],
        [100.5, 60.25, 200.75, 90.125],
    ]);
    for (width, height, scale) in [
        (1.0, 1.0, 1.0),
        (32.0, 66.0, 1.0),
        (33.0, 67.0, 1.0),
        (34.0, 300.0, 1.0),
        (300.0, 68.0, 1.0),
        (32.5, 66.5, 3.0),
        (33.0, 400.0, 3.0),
        (40.0, 90.0, 3.0),
        (15_360.0, 8_640.0, 1.0),
        (3_840.0, 2_160.0, 4.0),
        (720.0, 1_280.0, 2.75),
    ] {
        let output = RectF::new(0.0, 0.0, width, height);
        let snapshot = world.snapshot(output, scale).unwrap();
        assert!(snapshot.fuel_used <= MOST_RENDER_FUEL);
        for line in Drawing::of(&snapshot).ruling {
            assert!(
                within(line, sheet_of(output, scale)),
                "{output:?}: {line:?}"
            );
        }
    }
}

/// The marks reach the screen on every tier, and the reading's ink is where its box says.
#[test]
fn a_dimension_is_visible_on_every_tier() {
    let mut world = World::new(built_in());
    world.show(&[[260.0, 90.0, 120.0, 130.0]]);
    let output = RectF::new(0.0, 0.0, 640.0, 360.0);
    let snapshot = world.snapshot(output, 1.0).unwrap();
    let drawing = Drawing::of(&snapshot);
    assert_eq!(drawing.pixels()[..2], [244, 244]);
    let measured = measure_background_text("244", DIGIT_PX).unwrap();
    assert_eq!(drawing.readings[0].label.width, measured.width);

    let root = NodeId(1);
    let mut tree = SceneTree::new(SceneId(1));
    let mut children = Vec::new();
    for decoration in &snapshot.decorations {
        children.push(decoration.node.id);
        tree.upsert_node(decoration.node.clone()).unwrap();
    }
    let group = NodeKind::Group {
        transform: Transform3D::IDENTITY,
        clip: None,
        opacity: 1.0,
        tile_cache: TileCacheHint::Auto,
        children,
    };
    tree.upsert_node(SceneNode::new(root, group)).unwrap();
    tree.set_root(Some(root)).unwrap();
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let frame = renderer(tier)
            .render_scene(&tree, &FrameEvalContext::default(), [640, 360])
            .unwrap();
        // How many pixels in `area` are as bright as the ink rather than the ruling.
        let bright = |area: RectF| {
            let inside = |start: f32, length: f32| start as usize..(start + length).ceil() as usize;
            inside(area.y, area.height)
                .flat_map(|y| inside(area.x, area.width).map(move |x| (y * 640 + x) * 4))
                .filter(|&at| frame.pixels[at + 1] > 160)
                .count()
        };
        for ink in drawing.ink() {
            assert!(bright(ink) > 8, "{tier:?} does not show {ink:?}");
        }
        assert_eq!(bright(RectF::new(262.0, 92.0, 116.0, 126.0)), 0);
    }
}
