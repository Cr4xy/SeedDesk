//! Deterministic World-VM parity, track routing, HiDPI tile, fill-budget,
//! multi-display, 3-tier rendering, accessibility, and fuel-headroom tests for
//! the self-contained Night Freight (`themes/night-freight/`) Theme Bundle 2.0.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{named, AssetDecodeBudgets, WasmDecorationLayer};
use seeddesk_scene::{
    FillRule, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree, StrokeJoin,
    TileCacheHint, Transform3D, VectorFill, VectorPathCommand,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::quality::{AccessibilityOverrides, QualityLevel};
use crate::sandbox::{
    AnonymizedWindowRect, DecorationLayer, HostProtectedZones, OutputSnapshot, SandboxPlanePolicy,
    WorldEvent, WorldPolicy, WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState,
    MAX_SANDBOX_NODES, MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
    SANDBOX_FRAME_FILL_OUTPUTS,
};
use crate::vector::{vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION};
use crate::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use crate::RenderTier;

const DISPLAY_HD: [f32; 4] = [0.0, 0.0, 1280.0, 720.0];
const DISPLAY_1600: [f32; 4] = [0.0, 0.0, 1600.0, 900.0];
const FRAME_MS_144HZ: f64 = 1_000.0 / 144.0;

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 1,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap()
}

fn renderer_config() -> SceneRendererConfig {
    SceneRendererConfig {
        allow_software_vulkan: true,
        target_frame_budget_us: Some(6_944),
        initial_quality: QualityLevel::High,
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    }
}

fn cpu_renderer() -> SceneRenderer {
    SceneRenderer::with_tier(RenderTier::Cpu, renderer_config()).unwrap()
}

fn built_in_factory() -> WorldVmFactory {
    let prepared = prepare_shipped_bundle("night-freight", &worker(), &mut cpu_renderer())
        .expect("prepare_shipped_bundle(night-freight) succeeds");
    assert_eq!(prepared.trust, WasmTrustContext::BuiltInTheme);
    assert!(prepared.readability_normal.reads());
    assert!(prepared.readability_high_contrast.reads());
    assert!(prepared.module.is_none());
    prepared
        .world_module
        .expect("night-freight ships a World-VM module")
}

fn external_factory() -> WorldVmFactory {
    let compiled = shipped_theme_wasm("night-freight").expect("night-freight compiled wasm");
    let mut theme = named("night-freight").expect("night-freight theme parses");
    let wasm = theme
        .bundle
        .as_mut()
        .and_then(|b| b.wasm.as_mut())
        .expect("night-freight bundle.wasm");
    wasm.sha256 = compiled.sha256.to_owned();
    wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted: false,
    };
    let source = shipped_bundle_source("night-freight").expect("night-freight bundle source");
    let prepared =
        ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu_renderer())
            .expect("night-freight.wasm must load identically under STRICT_UNTRUSTED");
    assert_eq!(prepared.trust, trust);
    prepared
        .world_module
        .expect("external night-freight world module")
}

fn world_policy(
    accessibility: AccessibilityOverrides,
    plane_policy: SandboxPlanePolicy,
    pointer_withheld: bool,
) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        plane_policy,
        pointer_withheld,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

fn rect_win(id: u64, x: f32, y: f32, w: f32, h: f32) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect: [x, y, w, h],
        focused: id == 1,
    }
}

struct Station {
    runner: WorldVmRunner,
    now: f64,
    windows: Vec<AnonymizedWindowRect>,
}

impl Station {
    fn new(
        factory: WorldVmFactory,
        displays: &[[f32; 4]],
        windows: &[AnonymizedWindowRect],
    ) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(world_policy(
            AccessibilityOverrides::default(),
            SandboxPlanePolicy::Normal,
            true,
        ));
        runner.install(Some(factory));
        for (idx, &bounds) in displays.iter().enumerate() {
            assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id: (idx + 1) as u32,
                bounds,
                scale: 1.0,
            }));
        }
        runner.set_window_rects(windows);
        let mut station = Self {
            runner,
            now: 1_000.0,
            windows: windows.to_vec(),
        };
        station.tick(0.0);
        station
    }

    fn tick(&mut self, dt_ms: f64) {
        self.now += dt_ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    /// Advances `total_ms` in increments of at most `step_ms` (<= 100 ms so
    /// per-step `MAX_STEP_DT_MS` clamping never clips normal test advances).
    fn advance_by(&mut self, total_ms: f64, step_ms: f64) {
        let mut rem: f64 = total_ms;
        while rem > 1e-6 {
            let dt = rem.min(step_ms);
            self.tick(dt);
            rem -= dt;
        }
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    fn set_windows(&mut self, windows: &[AnonymizedWindowRect]) {
        self.windows = windows.to_vec();
        self.runner.set_window_rects(&self.windows);
    }

    fn render_on(&self, output_id: u32, display: [f32; 4], scale: f32) -> Arc<OutputSnapshot> {
        let [x, y, w, h] = display;
        self.runner.request_output_render(
            output_id,
            WorldRenderRequest {
                viewport: RectF::new(x, y, w, h),
                scale_factor: scale,
                protected: HostProtectedZones::default(),
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        self.runner
            .latest_snapshot(output_id)
            .expect("night-freight snapshot")
    }

    /// Advances until the world settles cleanly to `WorldWakeState::Idle`,
    /// asserting finite termination.
    fn settle(&mut self, step_ms: f64, max_ms: f64) -> f64 {
        let start = self.now;
        while self.wake() != WorldWakeState::Idle {
            self.tick(step_ms);
            assert!(
                self.now - start <= max_ms,
                "night-freight journey did not settle within {max_ms} ms (elapsed {:.1} ms)",
                self.now - start
            );
        }
        self.now - start
    }
}

fn decoration_signature(snap: &OutputSnapshot) -> Vec<(DecorationLayer, Option<NodeId>, NodeKind)> {
    snap.decorations
        .iter()
        .map(|d| (d.layer, d.parent_id, d.node.kind.clone()))
        .collect()
}

fn assert_clean_stats(snap: &OutputSnapshot, context: &str) {
    assert_eq!(
        snap.stats.stripped_over_budget, 0,
        "{context}: over-budget drops"
    );
    assert_eq!(
        snap.stats.stripped_forbidden_kind, 0,
        "{context}: forbidden node drops"
    );
    assert_eq!(
        snap.stats.stripped_disallowed_layer, 0,
        "{context}: disallowed layer drops"
    );
    assert_eq!(
        snap.stats.stripped_offscreen, 0,
        "{context}: offscreen drops"
    );
    assert_eq!(
        snap.stats.stripped_spoof_overlap, 0,
        "{context}: spoof overlap drops"
    );
    assert!(
        snap.decorations
            .iter()
            .all(|d| d.layer == DecorationLayer::Background),
        "{context}: every decoration stays strictly on Background"
    );
}

fn fill_ratio(snap: &OutputSnapshot) -> f64 {
    let vp = snap.request.viewport;
    let output = RectF::new(0.0, 0.0, vp.width, vp.height);
    let area: f64 = snap
        .decorations
        .iter()
        .filter_map(|d| {
            let b = d.node.kind.local_bounds()?.intersect(output)?;
            Some(f64::from(b.width) * f64::from(b.height))
        })
        .sum();
    area / (f64::from(vp.width) * f64::from(vp.height))
}

/// Extracts all track ballast centerline points emitted in `snap`.
fn ballast_points(snap: &OutputSnapshot) -> Vec<[f32; 2]> {
    let mut pts = Vec::new();
    for vp in snap.vector_paths() {
        let Some(stroke) = vp.stroke else { continue };
        if (stroke.width - 23.0).abs() > 0.25 {
            continue;
        }
        for cmd in vp.commands {
            match *cmd {
                VectorPathCommand::MoveTo { x, y } | VectorPathCommand::LineTo { x, y } => {
                    pts.push([x, y]);
                }
                _ => {}
            }
        }
    }
    pts
}

/// Returns the locomotive headlight/connecting-rod tip x-coordinate as a robust
/// indicator of train travel along the track.
fn locomotive_rod_x(snap: &OutputSnapshot) -> Option<f32> {
    // The locomotive connecting rod is the final emitted Round-cap bevel stroke of width 1.8.
    snap.vector_paths()
        .into_iter()
        .rev()
        .find(|vp| {
            vp.stroke
                .is_some_and(|s| (s.width - 1.8).abs() < 0.05 && vp.commands.len() == 2)
        })
        .and_then(|vp| match vp.commands.last() {
            Some(VectorPathCommand::LineTo { x, .. }) => Some(*x),
            _ => None,
        })
}

/// Verifies every closed polygon subpath in a `NonZero`-filled `VectorPath` has
/// positive signed screen area (clockwise in `+y`-down coordinates) so overlapping
/// sub-contours never cancel out into winding holes.
fn assert_cw_nonzero_winding(snap: &OutputSnapshot, context: &str) {
    for (idx, vp) in snap.vector_paths().into_iter().enumerate() {
        if vp.fill.is_none() || vp.fill_rule != FillRule::NonZero {
            continue;
        }
        let mut contour: Vec<[f32; 2]> = Vec::new();
        let mut has_curve = false;
        for cmd in vp.commands {
            match *cmd {
                VectorPathCommand::MoveTo { x, y } => {
                    contour.clear();
                    has_curve = false;
                    contour.push([x, y]);
                }
                VectorPathCommand::LineTo { x, y } => contour.push([x, y]),
                VectorPathCommand::QuadTo { x, y, .. }
                | VectorPathCommand::CubicTo { x, y, .. } => {
                    has_curve = true;
                    contour.push([x, y]);
                }
                VectorPathCommand::Close => {
                    if !has_curve && contour.len() >= 3 {
                        let mut area2 = 0.0f64;
                        let mut prev = *contour.last().unwrap();
                        for &cur in &contour {
                            area2 += f64::from(prev[0]) * f64::from(cur[1])
                                - f64::from(cur[0]) * f64::from(prev[1]);
                            prev = cur;
                        }
                        assert!(
                            area2 > 0.0,
                            "{context}: filled NonZero path #{idx} has non-CW contour (area2={area2:.3})"
                        );
                    }
                    contour.clear();
                }
            }
        }
    }
}

fn render_snapshot_pixels(
    snap: &OutputSnapshot,
    tier: RenderTier,
    size: [u32; 2],
    transform: Transform3D,
) -> Vec<u8> {
    let mut tree = SceneTree::new(SceneId(0x4e46_5254));
    let mut children = Vec::with_capacity(snap.decorations.len());
    for dec in &snap.decorations {
        tree.upsert_node(dec.node.clone()).unwrap();
        children.push(dec.node.id);
    }
    let root_id = NodeId(1);
    tree.upsert_node(SceneNode::new(
        root_id,
        NodeKind::Group {
            transform,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Auto,
            children,
        },
    ))
    .unwrap();
    tree.set_root(Some(root_id)).unwrap();
    let mut renderer = SceneRenderer::with_tier(tier, renderer_config())
        .unwrap_or_else(|err| panic!("tier {tier:?} must be available: {err:#}"));
    renderer
        .render_scene(&tree, &FrameEvalContext::default(), size)
        .unwrap()
        .pixels
}

#[test]
fn night_freight_built_in_and_external_repository_parity_and_compact_limits() {
    let compiled = shipped_theme_wasm("night-freight")
        .expect("night-freight ships a compiled Rust WASM module via seeddesk-theme-wasm");
    let interface = read_interface(compiled.bytes).expect("valid night-freight WASM interface");
    assert!(
        interface
            .imports
            .iter()
            .all(|(module, _)| module == HOST_MODULE),
        "only {HOST_MODULE} imports are permitted: {:?}",
        interface.imports
    );
    assert!(
        interface.exports.iter().any(|e| e == "world_step")
            && interface.exports.iter().any(|e| e == "world_render_output"),
        "expected world_step and world_render_output exports, got {:?}",
        interface.exports
    );

    let theme = named("night-freight").expect("night-freight theme parses");
    let bundle = theme
        .bundle
        .as_ref()
        .expect("night-freight declares bundle");
    assert_eq!(bundle.bundle_schema, BUNDLE_SCHEMA);
    assert!(bundle.materials.is_empty(), "pure-WASM bundle has no WGSL");
    assert!(bundle.assets.is_empty());
    let wasm = bundle.wasm.as_ref().expect("night-freight bundle.wasm");
    assert_eq!(wasm.origin, WasmOriginPolicy::BuiltIn);
    assert!(
        wasm.sha256.is_empty(),
        "built-in compiled night-freight.wasm omits sha256"
    );
    assert_eq!(wasm.allowed_layers, vec![WasmDecorationLayer::Background]);
    assert!(
        wasm.max_memory_bytes <= 524_288,
        "max_memory_bytes ({}) must be <= 524_288",
        wasm.max_memory_bytes
    );
    assert!(
        wasm.max_fuel_per_frame <= 1_200_000,
        "max_fuel_per_frame ({}) must be <= 1_200_000",
        wasm.max_fuel_per_frame
    );
    assert!(
        interface.memory_pages * 65_536 <= wasm.max_memory_bytes as usize,
        "linear memory ({} pages) exceeds declared max_memory_bytes ({})",
        interface.memory_pages,
        wasm.max_memory_bytes
    );
    assert!(
        compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes,
        "night-freight.wasm ({} bytes) must fit STRICT_UNTRUSTED",
        compiled.bytes.len()
    );
    assert!(
        compiled.bytes.len() < 64 * 1024,
        "night-freight.wasm ({} bytes) should stay compact (< 64 KiB via .bss)",
        compiled.bytes.len()
    );

    let wall = rect_win(1, 680.0, 0.0, 330.0, 602.0);
    let mut bi = Station::new(built_in_factory(), &[DISPLAY_1600], &[wall]);
    let mut ext = Station::new(external_factory(), &[DISPLAY_1600], &[wall]);

    for (label, dt_ms) in [
        ("initial", 0.0),
        ("braking", 250.0),
        ("switched-detour", 250.0),
        ("mid-detour", 8_000.0),
        ("arrived-terminus", 60_000.0),
    ] {
        if dt_ms > 0.0 {
            bi.advance_by(dt_ms, 100.0);
            ext.advance_by(dt_ms, 100.0);
        }
        let bi_snap = bi.render_on(1, DISPLAY_1600, 1.0);
        let ext_snap = ext.render_on(1, DISPLAY_1600, 1.0);
        assert_clean_stats(&bi_snap, label);
        assert_cw_nonzero_winding(&bi_snap, label);
        assert_eq!(
            decoration_signature(&bi_snap),
            decoration_signature(&ext_snap),
            "{label}: BuiltIn and ExternalRepository must emit identical decorations"
        );
        assert_eq!(bi_snap.stats, ext_snap.stats, "{label}: identical stats");
        assert_eq!(bi.wake(), ext.wake(), "{label}: identical wake state");
        assert_eq!(
            bi_snap.fuel_used, ext_snap.fuel_used,
            "{label}: identical render fuel"
        );
    }

    assert_eq!(bi.wake(), WorldWakeState::Idle);
    println!(
        "night-freight.wasm: {} bytes, {} pages; BuiltIn == ExternalRepository verified",
        compiled.bytes.len(),
        interface.memory_pages
    );
}

#[test]
fn night_freight_routes_around_windows_settles_to_idle_and_relaunches_on_change() {
    // 1. Unobstructed finite journey from left edge to terminus settles cleanly to Idle.
    let mut desk = Station::new(built_in_factory(), &[DISPLAY_1600], &[]);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    let start_snap = desk.render_on(1, DISPLAY_1600, 1.0);
    assert_clean_stats(&start_snap, "straight-start");
    let start_x = locomotive_rod_x(&start_snap).expect("locomotive drawn at start");

    desk.advance_by(5_000.0, 100.0);
    let mid_snap = desk.render_on(1, DISPLAY_1600, 1.0);
    let mid_x = locomotive_rod_x(&mid_snap).expect("locomotive drawn mid-trip");
    assert!(
        mid_x > start_x + 150.0,
        "train must travel east along valley track ({start_x:.1} -> {mid_x:.1})"
    );

    let elapsed = desk.settle(100.0, 90_000.0);
    assert!(elapsed > 25_000.0, "finite journey took {elapsed:.1} ms");
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let arrived_snap = desk.render_on(1, DISPLAY_1600, 1.0);
    let arrived_x = locomotive_rod_x(&arrived_snap).expect("locomotive at terminus");
    assert!(
        (arrived_x - 1_486.0).abs() < 30.0,
        "locomotive should arrive at terminus near x=1486, got {arrived_x:.1}"
    );

    // Zero idle wakeups once arrived at terminus.
    let idle_steps = desk.runner.call_counts().steps;
    desk.tick(60_000.0);
    assert_eq!(
        desk.runner.call_counts().steps,
        idle_steps,
        "settled night-freight must burn zero idle steps"
    );
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // 2. Opening a blocking window after arrival launches a new journey that
    //    brakes, detours below the window, arrives at terminus, and settles to Idle.
    let wall = rect_win(10, 680.0, 0.0, 330.0, 602.0);
    desk.set_windows(&[wall]);
    desk.tick(FRAME_MS_144HZ);
    assert_eq!(
        desk.wake(),
        WorldWakeState::Immediate,
        "opening a window after arrival launches a fresh journey"
    );
    let relaunched_x = locomotive_rod_x(&desk.render_on(1, DISPLAY_1600, 1.0)).unwrap();
    assert!(
        relaunched_x < 400.0,
        "relaunched journey starts from the left approach, got x={relaunched_x:.1}"
    );

    // After 470 ms braking delay, track switches cleanly around the window (y > 635).
    desk.advance_by(500.0, 100.0);
    let detour_snap = desk.render_on(1, DISPLAY_1600, 1.0);
    assert_clean_stats(&detour_snap, "detour-switched");
    let pts = ballast_points(&detour_snap);
    assert!(
        pts.iter()
            .any(|&[x, y]| (680.0..=1_010.0).contains(&x) && y > 635.0),
        "detoured railway must route around wall below y=635"
    );
    // No ballast vertex may cut through the open window rectangle.
    for &[x, y] in &pts {
        let inside = x > wall.rect[0] + 2.0
            && x < wall.rect[0] + wall.rect[2] - 2.0
            && y > wall.rect[1] + 2.0
            && y < wall.rect[1] + wall.rect[3] - 2.0;
        assert!(
            !inside,
            "detoured track point ({x:.1}, {y:.1}) must clear window {:?}",
            wall.rect
        );
    }

    desk.settle(100.0, 120_000.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let idle_after_detour = desk.runner.call_counts().steps;
    desk.tick(30_000.0);
    assert_eq!(desk.runner.call_counts().steps, idle_after_detour);

    // 3. Full-height barrier halts an in-transit train cleanly at Idle, and
    //    clearing the barrier resumes from where it waited without a time jump.
    let barrier = rect_win(11, 900.0, 0.0, 120.0, 900.0);
    let mut blocked = Station::new(built_in_factory(), &[DISPLAY_1600], &[barrier]);
    blocked.settle(100.0, 30_000.0);
    assert_eq!(blocked.wake(), WorldWakeState::Idle);
    let halted_x = locomotive_rod_x(&blocked.render_on(1, DISPLAY_1600, 1.0)).unwrap();
    assert!(
        halted_x < 880.0,
        "train must halt before full-height barrier at x=900, got {halted_x:.1}"
    );
    let halted_steps = blocked.runner.call_counts().steps;
    blocked.tick(120_000.0);
    assert_eq!(blocked.runner.call_counts().steps, halted_steps);

    blocked.set_windows(&[]);
    blocked.tick(FRAME_MS_144HZ);
    assert_eq!(blocked.wake(), WorldWakeState::Immediate);
    let resumed_x = locomotive_rod_x(&blocked.render_on(1, DISPLAY_1600, 1.0)).unwrap();
    assert!(
        (resumed_x - halted_x).abs() < 4.0,
        "resuming after long halt must not jump ahead ({halted_x:.1} -> {resumed_x:.1})"
    );
    blocked.settle(100.0, 90_000.0);
    assert_eq!(blocked.wake(), WorldWakeState::Idle);

    // 4. Sparse frames (85 ms, crossing the 470 ms switch deadline mid-frame)
    //    vs regular 10 ms frames switch at the same place.
    let mut sparse = Station::new(built_in_factory(), &[DISPLAY_1600], &[wall]);
    let mut regular = Station::new(built_in_factory(), &[DISPLAY_1600], &[wall]);
    for _ in 0..8 {
        sparse.tick(85.0);
    }
    for _ in 0..68 {
        regular.tick(10.0);
    }
    let sx = locomotive_rod_x(&sparse.render_on(1, DISPLAY_1600, 1.0)).unwrap();
    let rx = locomotive_rod_x(&regular.render_on(1, DISPLAY_1600, 1.0)).unwrap();
    assert!(
        (sx - rx).abs() < 0.5,
        "sparse ({sx:.3}) and regular ({rx:.3}) frames must switch at the same place"
    );
}

#[test]
fn night_freight_simultaneous_window_moved_dt_zero_and_pointer_withhold_safety() {
    let win_a = rect_win(1, 610.0, 0.0, 140.0, 540.0);
    let win_b = rect_win(2, 1_020.0, 460.0, 140.0, 440.0);

    // Moving two windows at the same timestamp_ms in [A, B] vs [B, A] order
    // produces bit-for-bit identical routing and visuals.
    let mut snaps = Vec::new();
    for reverse in [false, true] {
        let mut desk = Station::new(built_in_factory(), &[DISPLAY_1600], &[]);
        let mut batch = [win_a, win_b];
        if reverse {
            batch.reverse();
        }
        let ts = desk.now + FRAME_MS_144HZ;
        for w in batch {
            assert!(desk.runner.push_event(WorldEvent::WindowMoved {
                window_id: w.id,
                rect: w.rect,
                velocity: [0.0, 0.0],
                timestamp_ms: ts,
            }));
        }
        desk.set_windows(&[win_a, win_b]);
        desk.tick(FRAME_MS_144HZ);
        desk.advance_by(500.0, 100.0);
        desk.advance_by(4_000.0, 100.0);
        let snap = desk.render_on(1, DISPLAY_1600, 1.0);
        assert_clean_stats(&snap, "simultaneous-move");
        snaps.push(snap);
    }
    assert_eq!(
        decoration_signature(&snaps[0]),
        decoration_signature(&snaps[1]),
        "simultaneous WindowMoved order must not alter night-freight routing"
    );

    // dt == 0 safety & pointer-withhold parity (delivering pointer events vs withholding).
    let mut withheld = Station::new(built_in_factory(), &[DISPLAY_HD], &[win_a]);
    let mut exposed = Station::new(built_in_factory(), &[DISPLAY_HD], &[win_a]);
    exposed.runner.set_policy(world_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        false,
    ));
    let before = withheld.render_on(1, DISPLAY_HD, 1.0);
    // Same-timestamp step (`dt == 0`) must not move the train or quarantine.
    withheld.tick(0.0);
    let after_zero_dt = withheld.render_on(1, DISPLAY_HD, 1.0);
    assert_eq!(
        decoration_signature(&before),
        decoration_signature(&after_zero_dt),
        "dt == 0 must not advance motion"
    );

    // Pointer activity never changes Night Freight output.
    assert!(exposed.runner.push_event(WorldEvent::PointerMoved {
        pos: [512.0, 320.0],
        vel: [120.0, -40.0],
        timestamp_ms: exposed.now + 8.0,
    }));
    withheld.advance_by(500.0, 100.0);
    exposed.advance_by(500.0, 100.0);
    assert_eq!(
        decoration_signature(&withheld.render_on(1, DISPLAY_HD, 1.0)),
        decoration_signature(&exposed.render_on(1, DISPLAY_HD, 1.0)),
        "pointer-withheld and pointer-exposed must emit identical decorations"
    );
}

#[test]
fn night_freight_hidpi_tiles_within_2048px_up_to_3x_and_640x360_fill_budget_clean() {
    // 1. Verify 640x360 stays well below SANDBOX_FRAME_FILL_OUTPUTS (6) with zero drops.
    let small = [0.0, 0.0, 640.0, 360.0];
    let small_wall = rect_win(1, 310.0, 0.0, 120.0, 210.0);
    let mut desk_small = Station::new(built_in_factory(), &[small], &[small_wall]);
    for (label, dt_ms) in [
        ("640-start", 0.0),
        ("640-detour", 520.0),
        ("640-mid", 2_500.0),
    ] {
        if dt_ms > 0.0 {
            desk_small.advance_by(dt_ms, 100.0);
        }
        let snap = desk_small.render_on(1, small, 1.0);
        assert_clean_stats(&snap, label);
        assert_cw_nonzero_winding(&snap, label);
        let ratio = fill_ratio(&snap);
        println!("night-freight {label}: fill ratio = {ratio:.2} / {SANDBOX_FRAME_FILL_OUTPUTS}");
        assert!(
            ratio < SANDBOX_FRAME_FILL_OUTPUTS as f64 - 0.5,
            "{label}: fill ratio {ratio:.2} too close to {SANDBOX_FRAME_FILL_OUTPUTS}"
        );
    }

    // 2. Verify every VectorPath tile stays <= 2048 device px without downscaling
    //    at 1x, 1.5x, 2x, and 3x HiDPI across 1920x1080, 2560x1440, and 5120x1440 ultrawide.
    for (name, display, wall) in [
        (
            "1920x1080",
            [0.0, 0.0, 1_920.0, 1_080.0],
            rect_win(1, 780.0, 0.0, 380.0, 680.0),
        ),
        (
            "2560x1440",
            [0.0, 0.0, 2_560.0, 1_440.0],
            rect_win(2, 1_050.0, 0.0, 480.0, 920.0),
        ),
        (
            "5120x1440",
            [0.0, 0.0, 5_120.0, 1_440.0],
            rect_win(3, 1_900.0, 0.0, 720.0, 920.0),
        ),
    ] {
        let mut desk = Station::new(built_in_factory(), &[display], &[wall]);
        desk.advance_by(520.0, 100.0);
        for scale in [1.0f32, 1.5, 2.0, 3.0] {
            let snap = desk.render_on(1, display, scale);
            assert_clean_stats(&snap, name);
            assert_cw_nonzero_winding(&snap, name);
            let paths = snap.vector_paths();
            let total_cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
            assert!(!paths.is_empty());
            assert!(
                paths.len() <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
                "{name} @{scale}x: {} vector paths",
                paths.len()
            );
            assert!(
                total_cmds <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME,
                "{name} @{scale}x: {total_cmds} vector commands"
            );
            assert!(
                snap.decorations.len() <= MAX_SANDBOX_NODES,
                "{name} @{scale}x: {} total nodes",
                snap.decorations.len()
            );

            for (idx, vp) in paths.iter().enumerate() {
                if let Some(stroke) = vp.stroke {
                    assert_eq!(
                        stroke.join,
                        StrokeJoin::Bevel,
                        "{name} @{scale}x path #{idx}: every stroke must use LineJoin::Bevel"
                    );
                }
                let req = VectorRasterRequest {
                    commands: vp.commands,
                    fill: vp.fill,
                    stroke: vp.stroke,
                    fill_rule: vp.fill_rule,
                    scale,
                };
                let tile = vector_tile_layout(&req)
                    .unwrap_or_else(|e| panic!("{name} @{scale}x path #{idx}: layout failed: {e}"));
                let side = tile.width.max(tile.height);
                assert!(
                    side <= MAX_VECTOR_TILE_DIMENSION,
                    "{name} @{scale}x path #{idx}: tile side {side} > {MAX_VECTOR_TILE_DIMENSION}"
                );
                assert_eq!(
                    tile.scale, scale,
                    "{name} @{scale}x path #{idx}: tile downscaled ({} -> {}) for {}x{} px",
                    scale, tile.scale, tile.width, tile.height
                );
            }
        }
    }
}

#[test]
fn night_freight_worst_case_64_maximized_windows_4_displays_and_ultrawide_fuel_headroom() {
    let declared_fuel = named("night-freight")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    let fuel_ceiling = (declared_fuel * 3 / 4).min(2_000_000);

    // 1. 4 displays + 64 MAXIMIZED windows (16 stacked maximized windows per display).
    let four_displays = [
        [0.0, 0.0, 1_920.0, 1_080.0],
        [1_920.0, 0.0, 1_920.0, 1_080.0],
        [0.0, 1_080.0, 2_560.0, 1_440.0],
        [2_560.0, 1_080.0, 2_560.0, 1_440.0],
    ];
    let maximized_64: Vec<AnonymizedWindowRect> = (0..64)
        .map(|k| {
            let d = four_displays[k % 4];
            AnonymizedWindowRect {
                id: 100 + k as u64,
                rect: d,
                focused: k == 0,
            }
        })
        .collect();

    let mut desk = Station::new(built_in_factory(), &four_displays, &maximized_64);
    let mut max_step_fuel = desk.runner.step_fuel_used();
    let mut max_render_fuel = 0u64;

    for (idx, &d) in four_displays.iter().enumerate() {
        let snap = desk.render_on((idx + 1) as u32, d, 1.0);
        assert_clean_stats(&snap, "4disp-64max-initial");
        max_render_fuel = max_render_fuel.max(snap.fuel_used);
    }

    // Move all 64 maximized windows slightly (still maximized/overlapping), then
    // switch to 64 scattered non-maximized windows across all 4 displays triggering
    // simultaneous detour replans on all 4 displays!
    let scattered_64: Vec<AnonymizedWindowRect> = (0..64)
        .map(|k| {
            let d = four_displays[k / 16];
            let local = k % 16;
            let col = (local % 4) as f32;
            let row = (local / 4) as f32;
            AnonymizedWindowRect {
                id: 100 + k as u64,
                rect: [
                    d[0] + 420.0 + col * 340.0,
                    d[1] + 60.0 + row * 190.0,
                    220.0,
                    140.0,
                ],
                focused: k == 0,
            }
        })
        .collect();

    for (label, rects, total_ms) in [
        ("64max-settled", &maximized_64[..], 500.0),
        ("64scattered-open", &scattered_64[..], 16.0),
        ("64scattered-replan", &scattered_64[..], 600.0),
        ("64scattered-cruise", &scattered_64[..], 500.0),
    ] {
        desk.set_windows(rects);
        let mut rem: f64 = total_ms;
        while rem > 1e-6 {
            let step = rem.min(100.0);
            desk.tick(step);
            max_step_fuel = max_step_fuel.max(desk.runner.step_fuel_used());
            rem -= step;
        }
        for (idx, &d) in four_displays.iter().enumerate() {
            let snap = desk.render_on((idx + 1) as u32, d, 1.0);
            assert_clean_stats(&snap, label);
            max_render_fuel = max_render_fuel.max(snap.fuel_used);
        }
    }

    // 2. 5120x1440 ultrawide with multi-window detour.
    let ultrawide = [0.0, 0.0, 5_120.0, 1_440.0];
    let uw_walls = [
        rect_win(1, 1_100.0, 0.0, 460.0, 900.0),
        rect_win(2, 2_700.0, 620.0, 520.0, 820.0),
    ];
    let mut uw = Station::new(built_in_factory(), &[ultrawide], &uw_walls);
    max_step_fuel = max_step_fuel.max(uw.runner.step_fuel_used());
    for _ in 0..6 {
        uw.tick(90.0);
        max_step_fuel = max_step_fuel.max(uw.runner.step_fuel_used());
    }
    let uw_snap = uw.render_on(1, ultrawide, 2.0);
    assert_clean_stats(&uw_snap, "ultrawide-5120x1440");
    max_render_fuel = max_render_fuel.max(uw_snap.fuel_used);

    println!(
        "night-freight fuel: max step={max_step_fuel}, max render={max_render_fuel} (75% ceiling={fuel_ceiling}, declared={declared_fuel})"
    );
    assert!(
        max_step_fuel > 0 && max_step_fuel <= fuel_ceiling,
        "step fuel {max_step_fuel} exceeds 75% budget ceiling {fuel_ceiling}"
    );
    assert!(
        max_render_fuel > 0 && max_render_fuel <= fuel_ceiling,
        "render fuel {max_render_fuel} exceeds 75% budget ceiling {fuel_ceiling}"
    );
}

#[test]
fn night_freight_nine_displays_never_thrash_and_settle_cleanly_to_idle() {
    let displays: Vec<[f32; 4]> = (0..10)
        .map(|i| [(i as f32) * 800.0, 0.0, 800.0, 450.0])
        .collect();
    let mut desk = Station::new(built_in_factory(), &displays, &[]);

    // Displays 1..=8 are active; displays 9..=10 stay empty with zero eviction thrash.
    for (idx, &d) in displays.iter().enumerate() {
        let snap = desk.render_on((idx + 1) as u32, d, 1.0);
        assert_clean_stats(&snap, "9plus-displays");
        if idx < 8 {
            assert!(
                !snap.decorations.is_empty(),
                "display {} within MAX_CABINETS must draw",
                idx + 1
            );
        } else {
            assert!(
                snap.decorations.is_empty(),
                "display {} past MAX_CABINETS must stay cleanly empty without eviction",
                idx + 1
            );
        }
    }

    // Re-rendering display 1 after rendering displays 9 & 10 proves display 1 was NOT evicted.
    let d1_before = desk.render_on(1, displays[0], 1.0);
    assert!(!d1_before.decorations.is_empty());

    // All 8 active displays settle finitely to Idle even while rendering all 10 displays.
    desk.settle(100.0, 60_000.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    for (idx, &d) in displays.iter().enumerate() {
        let snap = desk.render_on((idx + 1) as u32, d, 1.0);
        assert_eq!(snap.decorations.is_empty(), idx >= 8);
    }
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let steps_at_rest = desk.runner.call_counts().steps;
    desk.tick(30_000.0);
    assert_eq!(
        desk.runner.call_counts().steps,
        steps_at_rest,
        "9+ displays must burn zero idle steps once settled"
    );

    // Multi-display isolation: a window on display 2 leaves display 1 untouched.
    let d1_rest = decoration_signature(&desk.render_on(1, displays[0], 1.0));
    let win_on_d2 = rect_win(42, 800.0 + 360.0, 0.0, 140.0, 280.0);
    desk.set_windows(&[win_on_d2]);
    desk.tick(FRAME_MS_144HZ);
    desk.advance_by(500.0, 100.0);
    let d1_after = decoration_signature(&desk.render_on(1, displays[0], 1.0));
    assert_eq!(
        d1_rest, d1_after,
        "window on display 2 must not disturb display 1"
    );
}

#[test]
fn night_freight_renders_nocturnal_valley_station_rails_and_train_across_all_three_tiers() {
    let wall = rect_win(1, 520.0, 0.0, 220.0, 430.0);
    let mut desk = Station::new(built_in_factory(), &[DISPLAY_HD], &[wall]);
    desk.advance_by(520.0, 100.0);
    desk.advance_by(2_000.0, 100.0);
    let snap = desk.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&snap, "3-tier");

    let mut rendered_tiers = Vec::new();
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let pixels = render_snapshot_pixels(&snap, tier, [1_280, 720], Transform3D::IDENTITY);
        assert_eq!(pixels.len(), 1_280 * 720 * 4);

        let mut moon_gold = 0usize;
        let mut sunset_warm = 0usize;
        let mut valley_teal = 0usize;
        let mut station_lit = 0usize;
        let mut train_red = 0usize;

        for y in 0..720usize {
            for x in 0..1_280usize {
                let at = (y * 1_280 + x) * 4;
                let [r, g, b, a] = [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]];
                if a < 200 {
                    continue;
                }
                // Moon region around (0.32 * 1280 = 410, 0.148 * 720 = 107).
                if (360..460).contains(&x)
                    && (60..155).contains(&y)
                    && r > 220
                    && g > 195
                    && b > 120
                {
                    moon_gold += 1;
                }
                // Sunset horizon glow across upper valley mountains.
                if (160..320).contains(&y) && r > 120 && r > b.saturating_add(15) {
                    sunset_warm += 1;
                }
                // Calm pine-teal valley floor.
                if (330..500).contains(&y) && b > r.saturating_add(25) && g > r.saturating_add(15) {
                    valley_teal += 1;
                }
                // Terminus station clock & windows near (1280 - 114 = 1166, 720 * 0.56 = 403).
                if (1_040..1_270).contains(&x)
                    && (270..410).contains(&y)
                    && r > 220
                    && g > 195
                    && b > 120
                {
                    station_lit += 1;
                }
                // Freight train terracotta/vermilion rolling stock.
                if (100..900).contains(&x)
                    && (360..600).contains(&y)
                    && r > 200
                    && g < 150
                    && b < 110
                {
                    train_red += 1;
                }
            }
        }

        assert!(
            moon_gold > 1_500,
            "{tier:?}: moon disc should paint golden pixels (got {moon_gold})"
        );
        assert!(
            sunset_warm > 5_000,
            "{tier:?}: dusk sunset horizon should paint warm pixels (got {sunset_warm})"
        );
        assert!(
            valley_teal > 20_000,
            "{tier:?}: nocturnal valley slope should paint deep pine-teal pixels (got {valley_teal})"
        );
        assert!(
            station_lit > 400,
            "{tier:?}: terminus station should paint lit golden windows/clock (got {station_lit})"
        );
        assert!(
            train_red > 500,
            "{tier:?}: illuminated freight train should paint terracotta cars/cab (got {train_red})"
        );
        rendered_tiers.push((tier, pixels));
    }

    // Cross-tier visual agreement: CPU, GLES3, and Vulkan match within minor raster rounding.
    let (_, cpu_px) = &rendered_tiers[0];
    for (tier, px) in &rendered_tiers[1..] {
        let mut mean_diff = 0u64;
        for (a, b) in cpu_px.iter().zip(px.iter()) {
            mean_diff += u64::from(a.abs_diff(*b));
        }
        let avg = mean_diff as f64 / cpu_px.len() as f64;
        assert!(
            avg < 2.5,
            "CPU vs {tier:?} channel drift too high: mean diff {avg:.2}"
        );
    }
}

#[test]
fn night_freight_accessibility_overrides_and_exclusive_lock_silence_and_resume() {
    let normal = AccessibilityOverrides::default();
    let mut desk = Station::new(built_in_factory(), &[DISPLAY_HD], &[]);
    desk.advance_by(1_500.0, 100.0);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    let baseline = desk.render_on(1, DISPLAY_HD, 1.0);
    assert!(!baseline.decorations.is_empty());

    let render_count = |desk: &Station| -> usize {
        desk.runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport: RectF::new(0.0, 0.0, DISPLAY_HD[2], DISPLAY_HD[3]),
                scale_factor: 1.0,
                protected: HostProtectedZones::default(),
            },
        );
        desk.runner.wait_idle();
        assert_eq!(desk.runner.quarantine_reason(), None);
        desk.runner
            .latest_snapshot(1)
            .map_or(0, |s| s.decorations.len())
    };

    // 1. Mid-journey suppression under every override & ExclusiveLock silences
    //    output and wakeups, then resumes cleanly without a time jump or teleport
    //    across both 5 s and 300 s pauses!
    for (label, a11y, plane, pause_ms) in [
        (
            "reduce_motion-5s",
            AccessibilityOverrides {
                reduce_motion: true,
                ..normal
            },
            SandboxPlanePolicy::Normal,
            5_000.0,
        ),
        (
            "high_contrast-300s",
            AccessibilityOverrides {
                high_contrast: true,
                ..normal
            },
            SandboxPlanePolicy::Normal,
            300_000.0,
        ),
        (
            "screen_effects_off-300s",
            AccessibilityOverrides {
                screen_effects_off: true,
                ..normal
            },
            SandboxPlanePolicy::Normal,
            300_000.0,
        ),
        (
            "exclusive_lock-300s",
            normal,
            SandboxPlanePolicy::ExclusiveLock,
            300_000.0,
        ),
    ] {
        let before = desk.render_on(1, DISPLAY_HD, 1.0);
        let x_before = locomotive_rod_x(&before).unwrap();

        desk.runner.set_policy(world_policy(a11y, plane, true));
        assert_eq!(render_count(&desk), 0, "{label}: emits 0 decorations");
        // screen_effects_off executes at most one final step to yield set_idle().
        let steps_pre = desk.runner.call_counts().steps;
        desk.tick(FRAME_MS_144HZ);
        let expected_extra = u64::from(a11y.screen_effects_off);
        assert_eq!(
            desk.runner.call_counts().steps,
            steps_pre + expected_extra,
            "{label}: step count on entering suppression"
        );
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{label}: holds Idle");

        let idle_steps = desk.runner.call_counts().steps;
        desk.tick(pause_ms);
        assert_eq!(
            desk.runner.call_counts().steps,
            idle_steps,
            "{label}: zero idle steps while suppressed"
        );

        // Clear override without any unrelated event -> wakes immediately with
        // the train still frozen at its pre-suppression position, and the first
        // resumed step clamps dt_ms <= 100 ms so it never jumps or teleports.
        desk.runner
            .set_policy(world_policy(normal, SandboxPlanePolicy::Normal, true));
        assert_eq!(
            desk.wake(),
            WorldWakeState::Immediate,
            "{label}: clearing override wakes pending journey immediately"
        );
        let restored = desk.render_on(1, DISPLAY_HD, 1.0);
        assert_clean_stats(&restored, label);
        assert_eq!(
            decoration_signature(&restored),
            decoration_signature(&before),
            "{label}: restored state stays frozen until the next step"
        );
        desk.tick(FRAME_MS_144HZ);
        let after_first_step = desk.render_on(1, DISPLAY_HD, 1.0);
        assert_clean_stats(&after_first_step, label);
        let x_after_first = locomotive_rod_x(&after_first_step).unwrap();
        assert!(
            (x_after_first - x_before).abs() <= 6.0,
            "{label}: first step after resume must not jump across {pause_ms:.0} ms gap ({x_before:.1} -> {x_after_first:.1})"
        );
        assert_eq!(
            desk.wake(),
            WorldWakeState::Immediate,
            "{label}: train stays mid-journey (did not teleport to terminus)"
        );
        desk.advance_by(1_000.0, 100.0);
        let x_later = locomotive_rod_x(&desk.render_on(1, DISPLAY_HD, 1.0)).unwrap();
        assert!(
            x_later > x_after_first + 20.0,
            "{label}: train continues moving after resume ({x_after_first:.1} -> {x_later:.1})"
        );
    }

    // 2. Arrive at terminus, then verify opening a window while Reduce Motion is ON
    //    never calls set_idle() solely for reduce_motion: host keeps Idle during
    //    Reduce Motion, and clearing Reduce Motion immediately launches the journey
    //    without jumping across the suppressed clock gap.
    desk.settle(100.0, 90_000.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    desk.runner.set_policy(world_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            ..normal
        },
        SandboxPlanePolicy::Normal,
        true,
    ));
    desk.set_windows(&[rect_win(55, 520.0, 0.0, 220.0, 420.0)]);
    desk.tick(FRAME_MS_144HZ);
    assert_eq!(render_count(&desk), 0);
    assert_eq!(
        desk.wake(),
        WorldWakeState::Idle,
        "reduce_motion holds wake_state Idle even with a pending relaunch"
    );
    // Advance clock 5s while suppressed: clamped dt_ms prevents jumping on resume.
    desk.tick(5_000.0);

    desk.runner
        .set_policy(world_policy(normal, SandboxPlanePolicy::Normal, true));
    assert_eq!(
        desk.wake(),
        WorldWakeState::Immediate,
        "clearing reduce_motion wakes pending window-triggered journey immediately"
    );
    desk.tick(FRAME_MS_144HZ);
    let snap = desk.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&snap, "rm-relaunch");
    assert!(!snap.decorations.is_empty());
    let relaunched_x = locomotive_rod_x(&snap).unwrap();
    assert!(
        relaunched_x < 350.0,
        "reduce_motion resume step must not jump over 5s suppressed gap (got x={relaunched_x:.1})"
    );

    // 3. Clearing screen_effects_off while reduce_motion stays ON keeps Idle
    //    until reduce_motion also clears.
    desk.runner.set_policy(world_policy(
        AccessibilityOverrides {
            screen_effects_off: true,
            ..normal
        },
        SandboxPlanePolicy::Normal,
        true,
    ));
    desk.tick(FRAME_MS_144HZ);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    desk.runner.set_policy(world_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            screen_effects_off: true,
            ..normal
        },
        SandboxPlanePolicy::Normal,
        true,
    ));
    desk.runner.set_policy(world_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            ..normal
        },
        SandboxPlanePolicy::Normal,
        true,
    ));
    assert_eq!(
        desk.wake(),
        WorldWakeState::Idle,
        "reduce_motion stays Idle when only screen_effects_off clears"
    );
    desk.runner
        .set_policy(world_policy(normal, SandboxPlanePolicy::Normal, true));
    assert_eq!(
        desk.wake(),
        WorldWakeState::Immediate,
        "clearing both overrides resumes the journey"
    );
    desk.settle(100.0, 90_000.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
}

#[test]
fn night_freight_eight_displays_staggered_replan_and_64_move_flood_stay_within_fuel_budget() {
    let declared_fuel = named("night-freight")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    let fuel_ceiling = (declared_fuel * 3 / 4).min(2_000_000);

    // (a) 8 displays × 8 static staggered 20px-wide windows each:
    //     Replan timer expires simultaneously on all 8 displays at 470 ms;
    //     world must execute at most 1 cabinet's A* per step with zero quarantines
    //     and <= 75% fuel headroom, and all 8 displays must cleanly detour!
    let eight_displays: Vec<[f32; 4]> = (0..8)
        .map(|i| [(i as f32) * 1_600.0, 0.0, 1_600.0, 900.0])
        .collect();
    let mut staggered_64 = Vec::with_capacity(64);
    for (d_idx, &d) in eight_displays.iter().enumerate() {
        for k in 0..8 {
            let x = d[0] + 440.0 + (k as f32) * 115.0;
            // 8 staggered 20px-wide windows intersecting the straight track (y=504)
            // with unobstructed visibility-graph corners above and below.
            let y = 340.0 + ((k + d_idx) % 3) as f32 * 65.0;
            staggered_64.push(rect_win((d_idx * 8 + k + 1) as u64, x, y, 20.0, 220.0));
        }
    }

    let mut desk8 = Station::new(built_in_factory(), &eight_displays, &staggered_64);
    let mut max_step_fuel = desk8.runner.step_fuel_used();

    // Cross the 470 ms braking delay, then step enough frames for all 8 deferred
    // cabinets to finish their 1-per-step A* replans cleanly.
    for _ in 0..5 {
        desk8.tick(100.0);
        max_step_fuel = max_step_fuel.max(desk8.runner.step_fuel_used());
    }
    for _ in 0..12 {
        desk8.tick(16.0);
        max_step_fuel = max_step_fuel.max(desk8.runner.step_fuel_used());
    }
    assert!(
        max_step_fuel <= fuel_ceiling,
        "8-display × 8 staggered-window replan step fuel {max_step_fuel} exceeds 75% ceiling {fuel_ceiling}"
    );

    // Every single one of the 8 displays must have switched onto a valid detour
    // clearing all 8 of its staggered windows.
    for (d_idx, &d) in eight_displays.iter().enumerate() {
        let snap = desk8.render_on((d_idx + 1) as u32, d, 1.0);
        assert_clean_stats(&snap, "8disp-staggered");
        let pts = ballast_points(&snap);
        assert!(
            pts.iter().any(|&[_, y]| (y - 504.0).abs() > 25.0),
            "display {} failed to switch onto a staggered detour",
            d_idx + 1
        );
        for k in 0..8 {
            let w = staggered_64[d_idx * 8 + k];
            let lx0 = w.rect[0] - d[0];
            let lx1 = lx0 + w.rect[2];
            let ly0 = w.rect[1] - d[1];
            let ly1 = ly0 + w.rect[3];
            for &[x, y] in &pts {
                assert!(
                    !(x > lx0 + 2.0 && x < lx1 - 2.0 && y > ly0 + 2.0 && y < ly1 - 2.0),
                    "display {} ballast ({x:.1}, {y:.1}) cut through window [{lx0:.0}..{lx1:.0}, {ly0:.0}..{ly1:.0}]",
                    d_idx + 1
                );
            }
        }
    }

    // Also stress exhaustive A* failure across 8 displays × 8 interlocking
    // 20px-wide pillars (worst-case visibility-graph exploration).
    let mut interlocking_64 = Vec::with_capacity(64);
    for (d_idx, &d) in eight_displays.iter().enumerate() {
        for k in 0..8 {
            let x = d[0] + 440.0 + (k as f32) * 115.0;
            let (y, h) = if (k + d_idx) % 2 == 0 {
                (0.0, 560.0)
            } else {
                (445.0, 455.0)
            };
            interlocking_64.push(rect_win((d_idx * 8 + k + 1) as u64, x, y, 20.0, h));
        }
    }
    let mut desk8_blocked = Station::new(built_in_factory(), &eight_displays, &interlocking_64);
    max_step_fuel = max_step_fuel.max(desk8_blocked.runner.step_fuel_used());
    for _ in 0..5 {
        desk8_blocked.tick(100.0);
        max_step_fuel = max_step_fuel.max(desk8_blocked.runner.step_fuel_used());
    }
    for _ in 0..12 {
        desk8_blocked.tick(16.0);
        max_step_fuel = max_step_fuel.max(desk8_blocked.runner.step_fuel_used());
    }
    assert!(
        max_step_fuel <= fuel_ceiling,
        "8-display × 8 interlocking-pillar replan step fuel {max_step_fuel} exceeds 75% ceiling {fuel_ceiling}"
    );

    // (b) 64 distinct-timestamp WindowMoved flood in a single step on both
    //     1 display and 4 displays: must coalesce cleanly without quarantining
    //     and stay <= 75% fuel headroom!
    let mut flood_max_fuel = 0u64;
    for (label, displays) in [
        ("1disp-64flood", vec![DISPLAY_1600]),
        (
            "4disp-64flood",
            vec![
                [0.0, 0.0, 1_920.0, 1_080.0],
                [1_920.0, 0.0, 1_920.0, 1_080.0],
                [0.0, 1_080.0, 2_560.0, 1_440.0],
                [2_560.0, 1_080.0, 2_560.0, 1_440.0],
            ],
        ),
    ] {
        let initial: Vec<AnonymizedWindowRect> = (0..64)
            .map(|k| {
                let d = displays[k % displays.len()];
                rect_win(
                    (k + 1) as u64,
                    d[0] + 450.0 + ((k % 8) as f32) * 90.0,
                    d[1] + 60.0 + (((k / 8) % 4) as f32) * 140.0,
                    40.0,
                    120.0,
                )
            })
            .collect();
        let mut desk = Station::new(built_in_factory(), &displays, &initial);
        // Flood #1: 64 WindowMoved events with 64 distinct timestamps in one step.
        let mut updated = initial.clone();
        let base_ts = desk.now + 1.0;
        for (k, win) in updated.iter_mut().enumerate() {
            win.rect[0] += 18.0;
            win.rect[1] += 10.0;
            assert!(desk.runner.push_event(WorldEvent::WindowMoved {
                window_id: win.id,
                rect: win.rect,
                velocity: [120.0, 40.0],
                timestamp_ms: base_ts + (k as f64) * 0.25,
            }));
        }
        desk.set_windows(&updated);
        desk.tick(FRAME_MS_144HZ);
        let f1 = desk.runner.step_fuel_used();
        flood_max_fuel = flood_max_fuel.max(f1);
        assert!(
            f1 <= fuel_ceiling,
            "{label} flood #1 fuel {f1} exceeds 75% ceiling {fuel_ceiling}"
        );

        // Advance right up to the 470 ms replan deadline and hit a second 64-move flood!
        desk.advance_by(460.0, 92.0);
        let base_ts2 = desk.now + 1.0;
        for (k, win) in updated.iter_mut().enumerate() {
            win.rect[0] -= 12.0;
            assert!(desk.runner.push_event(WorldEvent::WindowMoved {
                window_id: win.id,
                rect: win.rect,
                velocity: [-80.0, 0.0],
                timestamp_ms: base_ts2 + (k as f64) * 0.25,
            }));
        }
        desk.set_windows(&updated);
        desk.tick(20.0);
        let f2 = desk.runner.step_fuel_used();
        flood_max_fuel = flood_max_fuel.max(f2);
        assert!(
            f2 <= fuel_ceiling,
            "{label} flood #2 (at replan) fuel {f2} exceeds 75% ceiling {fuel_ceiling}"
        );
    }

    println!(
        "night-freight stress step fuel: 8x8-replan={max_step_fuel}, 64-move-flood={flood_max_fuel} (75% ceiling={fuel_ceiling})"
    );
}

#[test]
fn night_freight_7680x2160_emits_all_five_vehicles_and_headlight_under_path_budget() {
    let declared_fuel = named("night-freight")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    let fuel_ceiling = (declared_fuel * 3 / 4).min(2_000_000);

    let dual_4k = [0.0, 0.0, 7_680.0, 2_160.0];
    let detour_wall = rect_win(1, 3_200.0, 0.0, 620.0, 1_360.0);

    for (label, walls) in [
        ("7680x2160-straight", Vec::new()),
        ("7680x2160-detour", vec![detour_wall]),
    ] {
        let mut desk = Station::new(built_in_factory(), &[dual_4k], &walls);
        desk.advance_by(550.0, 100.0);
        desk.advance_by(2_000.0, 100.0);

        for scale in [1.0f32, 3.0] {
            let snap = desk.render_on(1, dual_4k, scale);
            assert_clean_stats(&snap, label);
            assert_cw_nonzero_winding(&snap, label);
            assert!(
                snap.fuel_used <= fuel_ceiling,
                "{label} @{scale}x render fuel {} exceeds 75% ceiling {fuel_ceiling}",
                snap.fuel_used
            );

            let paths = snap.vector_paths();
            let total_cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
            println!(
                "night-freight {label} @{scale}x: {} paths (cap {MAX_SANDBOX_VECTOR_PATHS_PER_FRAME}), {total_cmds} cmds, {} nodes, fuel={}",
                paths.len(),
                snap.decorations.len(),
                snap.fuel_used
            );
            assert!(
                paths.len() <= 220,
                "{label} @{scale}x must stay well under 220/256 paths, got {}",
                paths.len()
            );
            assert!(total_cmds <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME);
            assert!(snap.decorations.len() <= MAX_SANDBOX_NODES);

            // Verify every single vector tile fits strictly <= 2048 dev px even at 3x!
            for (idx, vp) in paths.iter().enumerate() {
                if let Some(stroke) = vp.stroke {
                    assert_eq!(stroke.join, StrokeJoin::Bevel);
                }
                let req = VectorRasterRequest {
                    commands: vp.commands,
                    fill: vp.fill,
                    stroke: vp.stroke,
                    fill_rule: vp.fill_rule,
                    scale,
                };
                let tile = vector_tile_layout(&req)
                    .unwrap_or_else(|e| panic!("{label} @{scale}x path #{idx}: {e}"));
                let side = tile.width.max(tile.height);
                assert!(
                    side <= MAX_VECTOR_TILE_DIMENSION,
                    "{label} @{scale}x path #{idx}: tile side {side} > {MAX_VECTOR_TILE_DIMENSION}"
                );
                assert_eq!(tile.scale, scale);
            }

            // Explicitly verify ALL 5 vehicles + couplings + headlight are emitted!
            let has_couplings = paths.iter().any(|vp| {
                vp.stroke.is_some_and(|s| (s.width - 4.8).abs() < 0.05)
                    && vp
                        .commands
                        .iter()
                        .filter(|c| matches!(c, VectorPathCommand::MoveTo { .. }))
                        .count()
                        == 4
            });
            let has_coach_windows = paths.iter().any(|vp| {
                matches!(vp.fill, Some(VectorFill::Solid(c)) if c.to_rgba8() == [0xff, 0xe4, 0xa1, 0xff])
                    && vp
                        .commands
                        .iter()
                        .filter(|c| matches!(c, VectorPathCommand::Close))
                        .count()
                        == 6
            });
            let has_timber_stanchions = paths.iter().any(|vp| {
                matches!(vp.fill, Some(VectorFill::Solid(c)) if c.to_rgba8() == [0x0e, 0x18, 0x2e, 0xff])
                    && vp
                        .commands
                        .iter()
                        .filter(|c| matches!(c, VectorPathCommand::Close))
                        .count()
                        == 4
            });
            let has_tank_body = paths.iter().any(|vp| {
                matches!(vp.fill, Some(VectorFill::Solid(c)) if c.to_rgba8() == [0x75, 0xd2, 0xbc, 0xff])
                    && vp
                        .commands
                        .iter()
                        .any(|c| matches!(c, VectorPathCommand::CubicTo { .. }))
            });
            let has_tank_straps = paths.iter().any(|vp| {
                vp.stroke
                    .is_some_and(|s| (s.width - 2.4).abs() < 0.05 && vp.commands.len() == 4)
            });
            let has_van_xbrace = paths.iter().any(|vp| {
                vp.stroke
                    .is_some_and(|s| (s.width - 1.1).abs() < 0.05 && vp.commands.len() == 4)
            });
            let has_headlight_cone = paths.iter().any(|vp| {
                matches!(vp.fill, Some(VectorFill::Solid(c)) if c.to_rgba8() == [0xff, 0xe4, 0xa1, 44])
                    && vp.commands.len() == 4
            });
            let has_loco_rod = locomotive_rod_x(&snap).is_some();

            assert!(
                has_couplings,
                "{label} @{scale}x: missing batched couplings"
            );
            assert!(has_coach_windows, "{label} @{scale}x: missing Coach car");
            assert!(
                has_timber_stanchions,
                "{label} @{scale}x: missing Timber car"
            );
            assert!(
                has_tank_body && has_tank_straps,
                "{label} @{scale}x: missing Tank car"
            );
            assert!(has_van_xbrace, "{label} @{scale}x: missing Van car");
            assert!(
                has_headlight_cone,
                "{label} @{scale}x: missing Locomotive headlight cone"
            );
            assert!(
                has_loco_rod,
                "{label} @{scale}x: missing Locomotive connecting rod"
            );
        }
    }
}

#[test]
fn night_freight_visual_polish_sky_seams_and_ultrawide_mountain_skirts() {
    // 1. Sky / slope / foreground rects are integer-snapped and overlap by >= 1 px
    //    so zero dark hairlines appear between adjacent horizontal stripes.
    let mut desk_hd = Station::new(built_in_factory(), &[DISPLAY_HD], &[]);
    desk_hd.advance_by(500.0, 100.0);
    let snap_hd = desk_hd.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&snap_hd, "visual-hd");

    let sky_rects: Vec<RectF> = snap_hd
        .decorations
        .iter()
        .filter_map(|d| match &d.node.kind {
            NodeKind::SdfBox {
                bounds, corners, ..
            } if (bounds.width - DISPLAY_HD[2]).abs() < 0.5
                && corners.iter().all(|c| c.to_signed_f32() == 0.0)
                && bounds.y < DISPLAY_HD[3] * 0.43 =>
            {
                Some(*bounds)
            }
            _ => None,
        })
        .take(18)
        .collect();
    assert_eq!(sky_rects.len(), 18, "expected 18 full-width sky band rects");
    for pair in sky_rects.windows(2) {
        assert_eq!(pair[0].y.fract(), 0.0, "sky band y must be integer-snapped");
        assert!(
            pair[0].y + pair[0].height >= pair[1].y + 0.99,
            "adjacent sky bands must overlap by >= 1 px ({:?} vs {:?})",
            pair[0],
            pair[1]
        );
    }

    // Verify on real CPU pixels that clean sky column x=120 has zero dark hairline dips.
    let px_hd = render_snapshot_pixels(
        &snap_hd,
        RenderTier::Cpu,
        [1_280, 720],
        Transform3D::IDENTITY,
    );
    let luma = |px: &[u8], w: usize, x: usize, y: usize| -> i32 {
        let at = (y * w + x) * 4;
        (i32::from(px[at]) * 30 + i32::from(px[at + 1]) * 59 + i32::from(px[at + 2]) * 11) / 100
    };
    for y in 12..145usize {
        let prev = luma(&px_hd, 1_280, 120, y - 1);
        let cur = luma(&px_hd, 1_280, 120, y);
        let next = luma(&px_hd, 1_280, 120, y + 1);
        let dip = prev.min(next) - cur;
        assert!(
            dip <= 4,
            "sky hairline dip of {dip} luma at (120, {y}) (prev={prev}, cur={cur}, next={next})"
        );
    }

    // 2. Ultrawide 5120x1440: far/mid/forested mountain skirts extend cleanly behind
    //    the valley slope (`sky_end = floor(1440 * 0.44) = 633`) with zero bright
    //    orange sky strip peeking beneath the mountains.
    let uw = [0.0, 0.0, 5_120.0, 1_440.0];
    let mut desk_uw = Station::new(built_in_factory(), &[uw], &[]);
    desk_uw.advance_by(500.0, 100.0);
    let snap_uw = desk_uw.render_on(1, uw, 1.0);
    assert_clean_stats(&snap_uw, "visual-5120x1440");

    let px_uw = render_snapshot_pixels(
        &snap_uw,
        RenderTier::Cpu,
        [2_560, 720],
        Transform3D::scale(0.5, 0.5, 1.0),
    );
    let mut orange_leaks = 0usize;
    for y in 306..322usize {
        for x in 0..2_560usize {
            let at = (y * 2_560 + x) * 4;
            let [r, _g, b, a] = [px_uw[at], px_uw[at + 1], px_uw[at + 2], px_uw[at + 3]];
            if a > 200 && r > 180 && r > b.saturating_add(55) {
                orange_leaks += 1;
            }
        }
    }
    assert_eq!(
        orange_leaks, 0,
        "5120x1440 ultrawide must have zero orange sky pixels peeking below mountain skirts (found {orange_leaks})"
    );
}

#[test]
fn night_freight_crtc_replug_reuses_matching_bounds_without_exhausting_slots() {
    let mut desk = Station::new(built_in_factory(), &[DISPLAY_HD], &[]);
    desk.advance_by(1_200.0, 100.0);
    let x_before = locomotive_rod_x(&desk.render_on(1, DISPLAY_HD, 1.0))
        .expect("locomotive visible before CRTC replug");

    // Replug output 12 times (> MAX_CABINETS = 8) with fresh output_ids at identical bounds.
    for new_id in 101u32..=112 {
        assert!(desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: new_id,
            bounds: DISPLAY_HD,
            scale: 1.0,
        }));
        desk.tick(FRAME_MS_144HZ);
    }

    let after_replug = desk.render_on(112, DISPLAY_HD, 1.0);
    assert_clean_stats(&after_replug, "crtc-replug");
    let x_after = locomotive_rod_x(&after_replug).expect("locomotive visible after CRTC replug");
    assert!(
        x_after >= x_before,
        "CRTC replug at matching bounds must adopt ongoing journey smoothly ({x_before:.1} -> {x_after:.1})"
    );

    // Adding 7 other distinct displays must all fit in the remaining 7 slots of MAX_CABINETS=8.
    let mut extras = Vec::new();
    for k in 1u32..=7 {
        let bounds = [(k as f32) * 1_280.0, 0.0, 1_280.0, 720.0];
        extras.push((200 + k, bounds));
        assert!(desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: 200 + k,
            bounds,
            scale: 1.0,
        }));
    }
    desk.tick(FRAME_MS_144HZ);

    assert!(
        !desk.render_on(112, DISPLAY_HD, 1.0).decorations.is_empty(),
        "replugged primary output must keep rendering"
    );
    for &(id, bounds) in &extras {
        let snap = desk.render_on(id, bounds, 1.0);
        assert_clean_stats(&snap, "crtc-replug-extra");
        assert!(
            !snap.decorations.is_empty(),
            "distinct display {id} must not be crowded out by earlier CRTC replugs"
        );
    }

    // All 8 displays settle cleanly to Idle with zero stale replugged cabinets waking the world.
    desk.settle(100.0, 90_000.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let rest_steps = desk.runner.call_counts().steps;
    desk.tick(30_000.0);
    assert_eq!(
        desk.runner.call_counts().steps,
        rest_steps,
        "zero stale cabinets may wake the world after CRTC replug settles"
    );

    // Fractional scale (+/-2 logical px tolerance, e.g. 2560 @ 150% -> 1706.67 vs 1707):
    // render_output with rounded bounds must match the cabinet without resetting the trip.
    let frac_layout = [0.0, 0.0, 2_560.0 / 1.5, 1_440.0 / 1.5];
    let frac_rounded = [0.0, 0.0, 1_707.0, 960.0];
    let mut frac = Station::new(built_in_factory(), &[frac_layout], &[]);
    frac.advance_by(1_200.0, 100.0);
    let snap_a = frac.render_on(1, frac_rounded, 1.5);
    assert_clean_stats(&snap_a, "fractional-scale-a");
    let x_a = locomotive_rod_x(&snap_a).expect("locomotive visible at 150%");
    frac.advance_by(600.0, 100.0);
    let snap_b = frac.render_on(1, frac_rounded, 1.5);
    assert_clean_stats(&snap_b, "fractional-scale-b");
    let x_b = locomotive_rod_x(&snap_b).expect("locomotive visible after advance at 150%");
    assert!(
        x_b > x_a + 15.0,
        "150% fractional-scale rounding must not reset cabinet ({x_a:.1} -> {x_b:.1})"
    );
    assert!(frac.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 50,
        bounds: frac_rounded,
        scale: 1.5,
    }));
    frac.tick(FRAME_MS_144HZ);
    let x_replug = locomotive_rod_x(&frac.render_on(50, frac_rounded, 1.5)).unwrap();
    assert!(
        x_replug >= x_b,
        "fractional-scale replug must reuse cabinet within +/-2 px ({x_b:.1} -> {x_replug:.1})"
    );
}

#[test]
fn night_freight_curved_detour_continuous_sleepers_and_24_wall_maze_astar_fuel() {
    // 1. Curved detour at 1920x1080 around tall window (1170, 119, 503, 954):
    //    corner chunk arc length exceeds 64 sleepers; sleeper path builder must
    //    flush cleanly with zero bare-rail gaps at 1x and 3x HiDPI.
    let fhd = [0.0, 0.0, 1_920.0, 1_080.0];
    let tall_win = rect_win(1, 1_170.0, 119.0, 503.0, 954.0);
    let mut desk = Station::new(built_in_factory(), &[fhd], &[tall_win]);
    desk.advance_by(550.0, 100.0);

    for scale in [1.0f32, 3.0] {
        let snap = desk.render_on(1, fhd, scale);
        assert_clean_stats(&snap, "1920x1080-curved-sleepers");
        assert_cw_nonzero_winding(&snap, "1920x1080-curved-sleepers");

        let ballast = ballast_points(&snap);
        assert!(
            ballast.iter().any(|&[x, y]| x > 1_170.0 && y < 119.0),
            "1920x1080 detour must route cleanly above window (1170, 119, 503, 954)"
        );

        // Extract every emitted wooden sleeper midpoint (`stroke.width == 3.4`).
        let mut sleepers: Vec<[f32; 2]> = Vec::new();
        for vp in snap.vector_paths() {
            if !vp.stroke.is_some_and(|s| (s.width - 3.4).abs() < 0.05) {
                continue;
            }
            let mut prev_move: Option<[f32; 2]> = None;
            for cmd in vp.commands {
                match *cmd {
                    VectorPathCommand::MoveTo { x, y } => prev_move = Some([x, y]),
                    VectorPathCommand::LineTo { x, y } => {
                        if let Some([mx, my]) = prev_move.take() {
                            sleepers.push([(mx + x) * 0.5, (my + y) * 0.5]);
                        }
                    }
                    _ => {}
                }
            }
        }
        assert!(
            sleepers.len() >= 150,
            "expected continuous sleepers along curved 1920x1080 detour, got only {}",
            sleepers.len()
        );
        let mut max_gap = 0.0f32;
        for pair in sleepers.windows(2) {
            let dx = pair[1][0] - pair[0][0];
            let dy = pair[1][1] - pair[0][1];
            let gap = (dx * dx + dy * dy).sqrt();
            if gap > max_gap {
                max_gap = gap;
            }
        }
        assert!(
            max_gap <= 24.0,
            "curved detour @{scale}x has bare-rail sleeper gap of {max_gap:.1} px (expected <= 24 px)"
        );
        let first = sleepers.first().unwrap();
        let last = sleepers.last().unwrap();
        assert!(
            first[0] < 24.0 && last[0] > 1_820.0,
            "sleepers must cover full track from left edge to overrun (first={first:?}, last={last:?})"
        );
    }

    // 2. 24-wall maze A* replan test: 24 distinct non-enclosed walls surviving
    //    collect_walls(), advancing past the 470 ms debounce so A* runs on all
    //    24 walls (up to 98 visibility-graph vertices) with 0 quarantines and
    //    step fuel well below the 1.2M per-frame cap.
    let declared_fuel = named("night-freight")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    let mut maze_24 = Vec::with_capacity(24);
    let row_y = [260.0f32, 540.0, 780.0];
    for col in 0..8usize {
        for (row, &base_y) in row_y.iter().enumerate() {
            let id = (col * 3 + row + 1) as u64;
            let x = 500.0 + (col as f32) * 148.0 + (row as f32) * 18.0;
            let y = base_y + ((col % 2) as f32) * 35.0;
            maze_24.push(rect_win(id, x, y, 28.0, 95.0));
        }
    }
    assert_eq!(maze_24.len(), 24);

    let mut maze_desk = Station::new(built_in_factory(), &[fhd], &maze_24);
    let mut maze_max_step_fuel = maze_desk.runner.step_fuel_used();
    for _ in 0..7 {
        maze_desk.tick(90.0);
        maze_max_step_fuel = maze_max_step_fuel.max(maze_desk.runner.step_fuel_used());
    }
    let maze_snap = maze_desk.render_on(1, fhd, 1.0);
    assert_clean_stats(&maze_snap, "24-wall-maze");
    let maze_pts = ballast_points(&maze_snap);
    assert!(
        maze_pts.iter().any(|&[_, y]| (y - 604.8).abs() > 25.0),
        "24-wall maze must execute A* and switch onto a valid detour"
    );
    println!(
        "night-freight 24-wall maze A* max step fuel: {maze_max_step_fuel} (declared cap={declared_fuel})"
    );
    assert!(
        maze_max_step_fuel <= declared_fuel * 3 / 4,
        "24-wall maze A* step fuel {maze_max_step_fuel} exceeds 75% ceiling {}",
        declared_fuel * 3 / 4
    );
}

#[test]
fn night_freight_fuzz_24_walls_and_64_small_windows_never_quarantine_and_stay_under_75_pct_fuel() {
    let factory = built_in_factory();
    let declared_fuel = named("night-freight")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    let fuel_ceiling = (declared_fuel * 3 / 4).min(2_000_000);

    // Deterministic xorshift64 PRNG for reproducible fuzz layouts.
    let mut rng = 0x5eed_de5c_9e37_79b9u64;
    let mut next_u64 = || -> u64 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut rand_range = |lo: f32, hi: f32| -> f32 {
        let u = (next_u64() >> 40) as f32 / ((1u32 << 24) as f32);
        lo + u * (hi - lo)
    };

    // 1. 120 random layouts of 24 surviving 60-300 px walls on 5120x1440 (1 display),
    //    always placing blocker(s) across the track centerline past `lead` so A*
    //    actually executes after the 470 ms debounce on every layout.
    let uw = [0.0, 0.0, 5_120.0, 1_440.0];
    let mut max_uw_24_fuel = 0u64;
    let mut uw_detoured_count = 0usize;
    for layout in 0..120usize {
        let mut rects = Vec::with_capacity(24);
        // First 4 walls guaranteed along the straight track corridor (y ~ 806.4)
        // past `lead` (~380) and before terminus approach (~4930) to force A*.
        for k in 0..4usize {
            let w = rand_range(60.0, 300.0);
            let h = rand_range(60.0, 300.0);
            let x = 520.0 + (k as f32) * 1_050.0 + rand_range(0.0, 620.0);
            let y = (806.4 - h * 0.5 + rand_range(-40.0, 40.0)).clamp(60.0, 1_440.0 - h - 60.0);
            rects.push(rect_win((k + 1) as u64, x, y, w, h));
        }
        // Remaining 20 random 60-300 px non-enclosing walls scattered across 5120x1440.
        for k in 4..24usize {
            let w = rand_range(60.0, 300.0);
            let h = rand_range(60.0, 300.0);
            let x = rand_range(460.0, 4_850.0 - w);
            let y = rand_range(40.0, 1_400.0 - h);
            rects.push(rect_win((k + 1) as u64, x, y, w, h));
        }
        let mut desk = Station::new(factory.clone(), &[uw], &rects);
        max_uw_24_fuel = max_uw_24_fuel.max(desk.runner.step_fuel_used());
        for _ in 0..6 {
            desk.tick(95.0);
            let step_fuel = desk.runner.step_fuel_used();
            max_uw_24_fuel = max_uw_24_fuel.max(step_fuel);
            assert!(
                step_fuel <= fuel_ceiling,
                "5120x1440 24-wall fuzz layout #{layout} step fuel {step_fuel} exceeds 75% ceiling {fuel_ceiling}"
            );
        }
        if layout < 20 {
            let snap = desk.render_on(1, uw, 1.0);
            assert_clean_stats(&snap, "fuzz-5120x1440-24walls");
            if ballast_points(&snap)
                .iter()
                .any(|&[_, y]| (y - 806.4).abs() > 20.0)
            {
                uw_detoured_count += 1;
            }
        }
    }
    assert!(
        uw_detoured_count >= 12,
        "bounded A* should still route cleanly on most 5120x1440 24-wall layouts (routed {uw_detoured_count}/20)"
    );

    // 2. 40 random layouts of 64 small (60-220 px) windows at 7680x2160 (1 display).
    let dual_4k = [0.0, 0.0, 7_680.0, 2_160.0];
    let mut max_8k_64_fuel = 0u64;
    for layout in 0..40usize {
        let mut rects = Vec::with_capacity(64);
        for k in 0..64usize {
            let w = rand_range(60.0, 220.0);
            let h = rand_range(60.0, 220.0);
            let x = rand_range(460.0, 7_420.0 - w);
            let y = if k < 6 {
                (1_209.6 - h * 0.5 + rand_range(-50.0, 50.0)).clamp(60.0, 2_100.0 - h)
            } else {
                rand_range(40.0, 2_120.0 - h)
            };
            rects.push(rect_win((k + 1) as u64, x, y, w, h));
        }
        let mut desk = Station::new(factory.clone(), &[dual_4k], &rects);
        max_8k_64_fuel = max_8k_64_fuel.max(desk.runner.step_fuel_used());
        for _ in 0..6 {
            desk.tick(95.0);
            let step_fuel = desk.runner.step_fuel_used();
            max_8k_64_fuel = max_8k_64_fuel.max(step_fuel);
            assert!(
                step_fuel <= fuel_ceiling,
                "7680x2160 64-window fuzz layout #{layout} step fuel {step_fuel} exceeds 75% ceiling {fuel_ceiling}"
            );
        }
    }

    // 3. 40 random layouts of 64 small windows on 5120x1440 + 7 displays (8 displays total),
    //    stepping through all 8 deferred 1-per-step A* replans.
    let mut eight_displays = vec![uw];
    for idx in 1..8usize {
        eight_displays.push([(idx as f32) * 1_920.0, 1_440.0, 1_920.0, 1_080.0]);
    }
    let mut max_8disp_64_fuel = 0u64;
    for layout in 0..40usize {
        let mut rects = Vec::with_capacity(64);
        for k in 0..64usize {
            // Put 24 windows on the 5120x1440 primary and distribute 40 across the 7 displays.
            let d = if k < 24 {
                eight_displays[0]
            } else {
                eight_displays[1 + (k - 24) % 7]
            };
            let w = rand_range(60.0, 220.0);
            let h = rand_range(60.0, 220.0);
            let x = d[0] + rand_range(440.0, (d[2] - 200.0 - w).max(460.0));
            let track_y = d[1] + d[3] * 0.56;
            let y = if k < 4 || (24..31).contains(&k) {
                (track_y - h * 0.5 + rand_range(-30.0, 30.0))
                    .clamp(d[1] + 50.0, d[1] + d[3] - h - 50.0)
            } else {
                d[1] + rand_range(40.0, (d[3] - 40.0 - h).max(60.0))
            };
            rects.push(rect_win((k + 1) as u64, x, y, w, h));
        }
        let mut desk = Station::new(factory.clone(), &eight_displays, &rects);
        max_8disp_64_fuel = max_8disp_64_fuel.max(desk.runner.step_fuel_used());
        for _ in 0..5 {
            desk.tick(100.0);
            let step_fuel = desk.runner.step_fuel_used();
            max_8disp_64_fuel = max_8disp_64_fuel.max(step_fuel);
            assert!(
                step_fuel <= fuel_ceiling,
                "5120x1440+7disp 64-window fuzz layout #{layout} step fuel {step_fuel} exceeds 75% ceiling {fuel_ceiling}"
            );
        }
        for _ in 0..10 {
            desk.tick(16.0);
            let step_fuel = desk.runner.step_fuel_used();
            max_8disp_64_fuel = max_8disp_64_fuel.max(step_fuel);
            assert!(
                step_fuel <= fuel_ceiling,
                "5120x1440+7disp 64-window fuzz layout #{layout} deferred replan fuel {step_fuel} exceeds 75% ceiling {fuel_ceiling}"
            );
        }
    }

    println!(
        "night-freight fuzz fuel (200 layouts): 5120x1440-24w={max_uw_24_fuel}, 7680x2160-64w={max_8k_64_fuel}, 5120+7disp-64w={max_8disp_64_fuel} (75% ceiling={fuel_ceiling}; routed={uw_detoured_count}/20)"
    );
}
