//! Deterministic World-VM parity, granular physics, hopper interaction, HiDPI
//! tile-cap, fill-budget, cold-first-render fuel, accessibility, and 3-tier
//! rendering tests for the self-contained Hourglass (`themes/hourglass/`) Theme
//! Bundle 2.0 package.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{
    bundle::{MAX_WASM_FUEL_PER_FRAME, WASM_PAGE_BYTES},
    named, AssetDecodeBudgets,
};
use seeddesk_scene::{
    FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree, StrokeJoin,
    TileCacheHint, Transform3D, VectorFill,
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

const DISPLAY: [f32; 4] = [0.0, 0.0, 1280.0, 720.0];
const PRIMARY_BUTTON: u32 = 0x110;
const SECONDARY_BUTTON: u32 = 0x111;
const FRAME_MS: f64 = 16.0;

const NORMAL: AccessibilityOverrides = AccessibilityOverrides {
    high_contrast: false,
    reduce_motion: false,
    screen_effects_off: false,
};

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

fn built_in_factory() -> WorldVmFactory {
    let prepared = prepare_shipped_bundle("hourglass", &worker(), &mut cpu_renderer())
        .expect("prepare_shipped_bundle(hourglass) succeeds");
    assert_eq!(prepared.trust, WasmTrustContext::BuiltInTheme);
    assert!(prepared.module.is_none());
    assert!(prepared.materials.is_empty());
    assert!(prepared.readability_normal.reads());
    assert!(prepared.readability_high_contrast.reads());
    prepared
        .world_module
        .expect("hourglass prepares as WorldVmFactory")
}

fn external_factory() -> WorldVmFactory {
    let compiled = shipped_theme_wasm("hourglass").expect("hourglass ships compiled wasm");
    let mut theme = named("hourglass").expect("hourglass theme parses");
    theme.name = "custom-sand-cabinet".to_owned();
    let wasm = theme
        .bundle
        .as_mut()
        .and_then(|b| b.wasm.as_mut())
        .expect("hourglass declares bundle.wasm");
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
    let source = shipped_bundle_source("hourglass").expect("hourglass bundle source");
    let prepared =
        ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu_renderer())
            .expect("hourglass loads identically under ExternalRepository STRICT_UNTRUSTED");
    assert_eq!(prepared.trust, trust);
    prepared
        .world_module
        .expect("external hourglass world module")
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
        "{context}: every decoration must stay strictly on Background"
    );
}

fn decoration_signature(snap: &OutputSnapshot) -> Vec<(DecorationLayer, Option<NodeId>, NodeKind)> {
    snap.decorations
        .iter()
        .map(|d| (d.layer, d.parent_id, d.node.kind.clone()))
        .collect()
}

fn render_snapshot_pixels(
    snap: &OutputSnapshot,
    tier: RenderTier,
    size: [u32; 2],
    transform: Transform3D,
) -> Vec<u8> {
    let mut tree = SceneTree::new(SceneId(0x484f_5552));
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

/// Computes the exact sandbox cost-weighted fill area as a multiple of viewport area.
fn fill_outputs_used(snap: &OutputSnapshot) -> f64 {
    let vp = snap.request.viewport;
    let output = RectF::new(0.0, 0.0, vp.width, vp.height);
    let area = f64::from(vp.width) * f64::from(vp.height);
    let sum: f64 = snap
        .decorations
        .iter()
        .filter_map(|d| {
            let b = d.node.kind.local_bounds()?.intersect(output)?;
            Some(f64::from(b.width) * f64::from(b.height))
        })
        .sum();
    sum / area.max(1.0)
}

/// Matches any of Hourglass's three opaque mineral fill colours (Gold, Coral, Pearl).
fn is_sand_mineral_fill(fill: Option<VectorFill>) -> Option<u8> {
    let Some(VectorFill::Solid(c)) = fill else {
        return None;
    };
    if c.0[3] < 0.95 {
        return None;
    }
    let rgb = [
        (c.0[0] * 255.0 + 0.5) as u8,
        (c.0[1] * 255.0 + 0.5) as u8,
        (c.0[2] * 255.0 + 0.5) as u8,
    ];
    match rgb {
        [0xe7, 0x9a, 0x39] => Some(1),
        [0xec, 0x60, 0x50] => Some(2),
        [0xff, 0xed, 0xbb] => Some(3),
        _ => None,
    }
}

/// Bounding boxes of all opaque stratified sand mineral polygons below the hopper (`y >= 72`).
fn settled_sand_bounds(snap: &OutputSnapshot) -> Vec<(u8, RectF)> {
    snap.vector_paths()
        .into_iter()
        .filter_map(|vp| {
            let mineral = is_sand_mineral_fill(vp.fill)?;
            if vp.bounds.y >= 70.0 {
                Some((mineral, vp.bounds))
            } else {
                None
            }
        })
        .collect()
}

struct Desk {
    runner: WorldVmRunner,
    now_ms: f64,
    windows: Vec<AnonymizedWindowRect>,
    last_step_fuel: u64,
    peak_step_fuel: u64,
    ticks: usize,
}

impl Desk {
    fn new(
        factory: WorldVmFactory,
        displays: &[[f32; 4]],
        windows: &[AnonymizedWindowRect],
    ) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(world_policy(NORMAL, SandboxPlanePolicy::Normal, false));
        runner.install(Some(factory));
        for (idx, &bounds) in displays.iter().enumerate() {
            assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id: (idx + 1) as u32,
                bounds,
                scale: 1.0,
            }));
        }
        runner.set_window_rects(windows);
        let mut desk = Self {
            runner,
            now_ms: 1_000.0,
            windows: windows.to_vec(),
            last_step_fuel: 0,
            peak_step_fuel: 0,
            ticks: 0,
        };
        desk.tick(0.0);
        desk
    }

    fn tick(&mut self, dt_ms: f64) {
        self.now_ms += dt_ms;
        self.ticks += 1;
        self.runner.advance(self.now_ms);
        self.runner.wait_idle();
        assert_eq!(
            self.runner.quarantine_reason(),
            None,
            "quarantined at tick #{} (dt={dt_ms}, now={:.1}, prev_step_fuel={}, peak_step_fuel={})",
            self.ticks,
            self.now_ms,
            self.last_step_fuel,
            self.peak_step_fuel,
        );
        self.last_step_fuel = self.runner.step_fuel_used();
        self.peak_step_fuel = self.peak_step_fuel.max(self.last_step_fuel);
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now_ms)
    }

    fn settle(&mut self, step_ms: f64) -> f64 {
        let start = self.now_ms;
        let mut guard = 0usize;
        while self.wake() != WorldWakeState::Idle {
            self.tick(step_ms);
            guard += 1;
            assert!(
                guard < 2_500,
                "hourglass never settled to Idle after {:.0} ms",
                self.now_ms - start
            );
        }
        self.now_ms - start
    }

    fn click(&mut self, button: u32, pos: [f32; 2]) {
        assert!(self.runner.push_event(WorldEvent::PointerButton {
            button,
            pressed: true,
            pos,
            timestamp_ms: self.now_ms,
        }));
        self.tick(FRAME_MS);
        let _ = self.runner.push_event(WorldEvent::PointerButton {
            button,
            pressed: false,
            pos,
            timestamp_ms: self.now_ms,
        });
        self.tick(FRAME_MS);
    }

    fn render(&self, output_id: u32, display: [f32; 4], scale: f32) -> Arc<OutputSnapshot> {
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
            .expect("hourglass snapshot")
    }
}

#[test]
fn hourglass_built_in_and_external_repository_prepare_and_emit_identical_decorations() {
    let compiled = shipped_theme_wasm("hourglass")
        .expect("hourglass ships a compiled Rust WASM module via seeddesk-theme-wasm");
    let interface = read_interface(compiled.bytes).expect("valid compiled hourglass WASM module");
    assert!(
        interface
            .imports
            .iter()
            .all(|(module, _)| module == HOST_MODULE),
        "only {HOST_MODULE} imports allowed: {:?}",
        interface.imports
    );
    assert!(
        interface.exports.iter().any(|e| e == "world_step")
            && interface.exports.iter().any(|e| e == "world_render_output"),
        "expected world_step and world_render_output exports, got {:?}",
        interface.exports
    );

    let theme = named("hourglass").expect("hourglass theme parses");
    let bundle = theme.bundle.as_ref().expect("hourglass declares bundle");
    assert!(
        bundle.materials.is_empty(),
        "pure-WASM hourglass bundle declares no WGSL materials"
    );
    let wasm = bundle
        .wasm
        .as_ref()
        .expect("hourglass declares bundle.wasm");
    assert!(
        wasm.sha256.is_empty(),
        "built-in compiled hourglass.wasm omits sha256 in theme.json"
    );
    assert_eq!(wasm.allowed_layers, vec![WasmDecorationLayer::Background]);
    assert!(
        wasm.max_memory_bytes <= 1_048_576,
        "max_memory_bytes ({}) must be <= 1 MiB",
        wasm.max_memory_bytes
    );
    assert!(
        interface.memory_pages * WASM_PAGE_BYTES as usize <= wasm.max_memory_bytes as usize,
        "hourglass linear memory ({} pages = {} bytes) must fit declared max_memory_bytes ({})",
        interface.memory_pages,
        interface.memory_pages * WASM_PAGE_BYTES as usize,
        wasm.max_memory_bytes
    );
    assert!(
        compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes,
        "hourglass.wasm ({} bytes) must fit STRICT_UNTRUSTED",
        compiled.bytes.len()
    );

    let ledge = AnonymizedWindowRect {
        id: 1,
        rect: [420.0, 380.0, 440.0, 140.0],
        focused: true,
    };
    let mut bi = Desk::new(built_in_factory(), &[DISPLAY], &[ledge]);
    let mut ext = Desk::new(external_factory(), &[DISPLAY], &[ledge]);

    let check_parity = |bi: &Desk, ext: &Desk, label: &str| {
        let bi_snap = bi.render(1, DISPLAY, 1.0);
        let ext_snap = ext.render(1, DISPLAY, 1.0);
        assert_clean_stats(&bi_snap, label);
        assert_eq!(
            decoration_signature(&bi_snap),
            decoration_signature(&ext_snap),
            "{label}: BuiltIn and ExternalRepository must emit identical decorations"
        );
        assert_eq!(bi_snap.stats, ext_snap.stats, "{label}: identical stats");
        assert_eq!(bi.wake(), ext.wake(), "{label}: identical wake_state");
        assert_eq!(
            bi_snap.fuel_used, ext_snap.fuel_used,
            "{label}: identical render fuel"
        );
    };

    check_parity(&bi, &ext, "cold-start");
    for _ in 0..40 {
        bi.tick(25.0);
        ext.tick(25.0);
    }
    check_parity(&bi, &ext, "mid-pour-on-ledge");

    bi.settle(50.0);
    ext.settle(50.0);
    check_parity(&bi, &ext, "settled-on-ledge");

    // Remove the ledge and verify cascade parity.
    bi.windows.clear();
    ext.windows.clear();
    bi.runner.set_window_rects(&[]);
    ext.runner.set_window_rects(&[]);
    for _ in 0..10 {
        bi.tick(25.0);
        ext.tick(25.0);
    }
    check_parity(&bi, &ext, "cascade-mid");

    bi.settle(50.0);
    ext.settle(50.0);
    check_parity(&bi, &ext, "settled-on-floor");

    // Click hopper to refill and verify parity.
    bi.click(PRIMARY_BUTTON, [640.0, 36.0]);
    ext.click(PRIMARY_BUTTON, [640.0, 36.0]);
    check_parity(&bi, &ext, "after-hopper-click");

    // Verify Hourglass renders warm golden/coral/parchment sand & brass pixels across all 3 tiers.
    let small = [0.0, 0.0, 640.0, 360.0];
    let mut tier_desk = Desk::new(built_in_factory(), &[small], &[]);
    tier_desk.settle(50.0);
    let tier_snap = tier_desk.render(1, small, 1.0);
    assert_clean_stats(&tier_snap, "tier-render-640x360");
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let pixels = render_snapshot_pixels(&tier_snap, tier, [640, 360], Transform3D::IDENTITY);
        let warm_sand_and_brass = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 170 && px[0] > px[2].saturating_add(40))
            .count();
        let dark_obsidian = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 50 && px[1] < 55 && px[2] < 70)
            .count();
        assert!(
            warm_sand_and_brass > 10_000,
            "hourglass should paint rich golden/coral/parchment sand & brass on {tier:?} (got {warm_sand_and_brass})"
        );
        assert!(
            dark_obsidian > 80_000,
            "hourglass should paint deep obsidian cabinet glass on {tier:?} (got {dark_obsidian})"
        );
    }
}

#[test]
fn hourglass_sand_piles_on_window_ledge_cascades_on_move_and_close_and_settles_to_idle() {
    // A wide shelf centered beneath the hopper catches the entire 570-grain cone
    // (including smoother Pearl mineral drifts) above y=380.
    let ledge = AnonymizedWindowRect {
        id: 10,
        rect: [180.0, 380.0, 920.0, 140.0],
        focused: true,
    };
    let mut desk = Desk::new(built_in_factory(), &[DISPLAY], &[ledge]);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);

    // Let sand pour and settle completely on the wide top ledge of the window.
    let settle_ms = desk.settle(50.0);
    assert!(
        settle_ms > 1_000.0,
        "full hourglass pour takes meaningful time ({settle_ms:.0} ms)"
    );
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // Zero idle wakeups once settled.
    let steps_at_rest = desk.runner.call_counts().steps;
    desk.tick(60_000.0);
    assert_eq!(
        desk.runner.call_counts().steps,
        steps_at_rest,
        "settled hourglass must burn zero idle steps"
    );
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    let on_ledge = desk.render(1, DISPLAY, 1.0);
    assert_clean_stats(&on_ledge, "settled-on-ledge");
    let sand_on_ledge = settled_sand_bounds(&on_ledge);
    assert!(
        !sand_on_ledge.is_empty(),
        "settled sand must emit stratified mineral polygons on the window ledge"
    );
    // Verify all 3 mineral strata (gold=1, coral=2, pearl=3) are present.
    for m in [1u8, 2, 3] {
        assert!(
            sand_on_ledge.iter().any(|(mineral, _)| *mineral == m),
            "expected mineral stratum {m} in settled hourglass pile"
        );
    }
    // Every settled dune rests above or on the window ledge (y <= 386), not on the floor.
    let max_sand_bottom = sand_on_ledge
        .iter()
        .map(|(_, r)| r.bottom())
        .fold(0.0f32, f32::max);
    assert!(
        max_sand_bottom <= 395.0,
        "wide window ledge at y=380 should catch sand above floor (max bottom={max_sand_bottom:.1})"
    );

    // Move the window far to the left -> sand immediately wakes and cascades to the floor!
    let moved_away = AnonymizedWindowRect {
        id: 10,
        rect: [20.0, 380.0, 220.0, 140.0],
        focused: true,
    };
    desk.windows = vec![moved_away];
    assert!(desk.runner.push_event(WorldEvent::WindowMoved {
        window_id: 10,
        rect: moved_away.rect,
        velocity: [-800.0, 0.0],
        timestamp_ms: desk.now_ms,
    }));
    desk.runner.set_window_rects(&desk.windows);
    desk.tick(FRAME_MS);
    assert_eq!(
        desk.wake(),
        WorldWakeState::Immediate,
        "removing supporting ledge must wake hourglass for cascade"
    );

    let mid_cascade = desk.render(1, DISPLAY, 1.0);
    assert_clean_stats(&mid_cascade, "mid-cascade");
    assert_ne!(
        decoration_signature(&on_ledge),
        decoration_signature(&mid_cascade),
        "cascading sand must animate immediately when support moves away"
    );

    desk.settle(50.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let on_floor = desk.render(1, DISPLAY, 1.0);
    assert_clean_stats(&on_floor, "settled-on-floor");
    let sand_on_floor = settled_sand_bounds(&on_floor);
    assert!(!sand_on_floor.is_empty());
    let floor_max_y = sand_on_floor
        .iter()
        .map(|(_, r)| r.bottom())
        .fold(0.0f32, f32::max);
    assert!(
        floor_max_y >= 705.0,
        "after window moves away, sand must cascade to desktop floor y=720 (got {floor_max_y:.1})"
    );

    // Simultaneous WindowMoved grouping: two windows moving at the exact same
    // timestamp_ms produce identical results regardless of event delivery order.
    let w_a = AnonymizedWindowRect {
        id: 21,
        rect: [460.0, 560.0, 160.0, 120.0],
        focused: true,
    };
    let w_b = AnonymizedWindowRect {
        id: 22,
        rect: [660.0, 560.0, 160.0, 120.0],
        focused: false,
    };
    let w_a_to = AnonymizedWindowRect {
        rect: [520.0, 500.0, 160.0, 120.0],
        ..w_a
    };
    let w_b_to = AnonymizedWindowRect {
        rect: [720.0, 500.0, 160.0, 120.0],
        ..w_b
    };

    let run_simultaneous = |reverse: bool| -> OutputSnapshot {
        let mut d = Desk::new(built_in_factory(), &[DISPLAY], &[w_a, w_b]);
        d.settle(50.0);
        let ts = d.now_ms;
        let pair = if reverse {
            [w_b_to, w_a_to]
        } else {
            [w_a_to, w_b_to]
        };
        for mv in pair {
            assert!(d.runner.push_event(WorldEvent::WindowMoved {
                window_id: mv.id,
                rect: mv.rect,
                velocity: [120.0, -120.0],
                timestamp_ms: ts,
            }));
        }
        d.windows = vec![w_a_to, w_b_to];
        d.runner.set_window_rects(&d.windows);
        d.tick(FRAME_MS);
        d.settle(50.0);
        (*d.render(1, DISPLAY, 1.0)).clone()
    };
    let forward = run_simultaneous(false);
    let backward = run_simultaneous(true);
    assert_clean_stats(&forward, "simultaneous-forward");
    assert_eq!(
        decoration_signature(&forward),
        decoration_signature(&backward),
        "simultaneous WindowMoved events sharing one timestamp_ms must be order-independent"
    );

    // Closing a window covering the settled floor pile cascades/reveals cleanly to Idle.
    let mut close_desk = Desk::new(built_in_factory(), &[DISPLAY], &[ledge]);
    close_desk.settle(50.0);
    assert!(close_desk.runner.push_event(WorldEvent::WindowClosed {
        window_id: ledge.id,
        timestamp_ms: close_desk.now_ms,
    }));
    close_desk.windows.clear();
    close_desk.runner.set_window_rects(&[]);
    close_desk.tick(FRAME_MS);
    assert_eq!(close_desk.wake(), WorldWakeState::Immediate);
    close_desk.settle(50.0);
    assert_eq!(close_desk.wake(), WorldWakeState::Idle);
    let after_close = close_desk.render(1, DISPLAY, 1.0);
    assert_clean_stats(&after_close, "after-window-close");
    let bottom_after_close = settled_sand_bounds(&after_close)
        .iter()
        .map(|(_, r)| r.bottom())
        .fold(0.0f32, f32::max);
    assert!(bottom_after_close >= 705.0);

    let declared_fuel = named("hourglass")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    let peak_waterfall_fuel = desk.peak_step_fuel.max(close_desk.peak_step_fuel);
    println!(
        "hourglass full-ledge waterfall peak step fuel={peak_waterfall_fuel} / {declared_fuel}"
    );
    assert!(
        peak_waterfall_fuel * 100 <= declared_fuel * 75,
        "full-ledge waterfall peak step fuel ({peak_waterfall_fuel}) must stay <= 75% of {declared_fuel}"
    );
}

#[test]
fn hourglass_hopper_click_refills_and_bursts_only_target_display_on_bare_desktop() {
    let left_display = [-1280.0, 0.0, 1280.0, 720.0];
    let right_display = [0.0, 0.0, 1280.0, 720.0];
    let mut desk = Desk::new(built_in_factory(), &[left_display, right_display], &[]);
    desk.settle(50.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    let left_settled = desk.render(1, left_display, 1.0);
    let right_settled = desk.render(2, right_display, 1.0);
    assert_clean_stats(&left_settled, "left-settled");
    assert_clean_stats(&right_settled, "right-settled");

    let right_hopper_center = [640.0, 36.0];

    // 1. Secondary click on hopper does NOT refill or wake.
    desk.click(SECONDARY_BUTTON, right_hopper_center);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert_eq!(
        decoration_signature(&desk.render(2, right_display, 1.0)),
        decoration_signature(&right_settled)
    );

    // 2. Primary click outside hopper does NOT refill or wake.
    desk.click(PRIMARY_BUTTON, [200.0, 300.0]);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert_eq!(
        decoration_signature(&desk.render(2, right_display, 1.0)),
        decoration_signature(&right_settled)
    );

    // 3. Primary click while a window covers the hopper does NOT refill.
    let cover = AnonymizedWindowRect {
        id: 77,
        rect: [520.0, 0.0, 240.0, 120.0],
        focused: true,
    };
    desk.windows = vec![cover];
    desk.runner.set_window_rects(&desk.windows);
    desk.settle(50.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let covered_snap = desk.render(2, right_display, 1.0);
    desk.click(PRIMARY_BUTTON, right_hopper_center);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert_eq!(
        decoration_signature(&desk.render(2, right_display, 1.0)),
        decoration_signature(&covered_snap)
    );
    desk.windows.clear();
    desk.runner.set_window_rects(&[]);
    desk.settle(50.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // 4. Primary click when pointer is withheld does NOT refill.
    desk.runner
        .set_policy(world_policy(NORMAL, SandboxPlanePolicy::Normal, true));
    let _ = desk.runner.push_event(WorldEvent::PointerButton {
        button: PRIMARY_BUTTON,
        pressed: true,
        pos: right_hopper_center,
        timestamp_ms: desk.now_ms,
    });
    desk.tick(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    desk.runner
        .set_policy(world_policy(NORMAL, SandboxPlanePolicy::Normal, false));

    // 5. Primary click directly on right display's bare hopper refills ONLY right display!
    desk.click(PRIMARY_BUTTON, right_hopper_center);
    assert_eq!(
        desk.wake(),
        WorldWakeState::Immediate,
        "clicking settled hopper must wake hourglass to pour fresh sand"
    );
    let left_after = desk.render(1, left_display, 1.0);
    let right_after = desk.render(2, right_display, 1.0);
    assert_clean_stats(&left_after, "left-untouched");
    assert_clean_stats(&right_after, "right-refilled");
    assert_eq!(
        decoration_signature(&left_settled),
        decoration_signature(&left_after),
        "clicking display 2 hopper must leave display 1 completely untouched"
    );
    assert_ne!(
        decoration_signature(&right_settled),
        decoration_signature(&right_after),
        "clicking display 2 hopper must refill reservoir and pour fresh grains"
    );

    // 6. Mid-pour click releases an extra burst of falling grains compared to an
    //    identical unclicked hourglass at the same elapsed time.
    let mut base_pour = Desk::new(built_in_factory(), &[right_display], &[]);
    let mut burst_pour = Desk::new(built_in_factory(), &[right_display], &[]);
    for _ in 0..10 {
        base_pour.tick(25.0);
        burst_pour.tick(25.0);
    }
    burst_pour.click(PRIMARY_BUTTON, right_hopper_center);
    base_pour.tick(FRAME_MS);
    base_pour.tick(FRAME_MS);
    for _ in 0..4 {
        base_pour.tick(25.0);
        burst_pour.tick(25.0);
    }
    let base_snap = base_pour.render(1, right_display, 1.0);
    let burst_snap = burst_pour.render(1, right_display, 1.0);
    assert_clean_stats(&burst_snap, "mid-pour-burst");
    assert_ne!(
        decoration_signature(&base_snap),
        decoration_signature(&burst_snap),
        "mid-pour hopper click must visibly release an extra burst of sand"
    );
    assert!(
        burst_snap.decorations.len() > base_snap.decorations.len(),
        "extra burst should emit more active falling grains ({} vs {})",
        burst_snap.decorations.len(),
        base_snap.decorations.len()
    );

    // Both refilled and burst hourglasses settle cleanly back to Idle.
    desk.settle(50.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    burst_pour.settle(50.0);
    assert_eq!(burst_pour.wake(), WorldWakeState::Idle);
}

#[test]
fn hourglass_hidpi_tiles_fit_2048px_up_to_3x_and_fill_budget_clean_at_640x360() {
    // 1. HiDPI tile cap <= MAX_VECTOR_TILE_DIMENSION (2048) with zero downsampling
    //    at 1.0x, 1.5x, 2.0x, and 3.0x on both 1920x1080 and 2560x1440.
    for display in [[0.0, 0.0, 1920.0, 1080.0], [0.0, 0.0, 2560.0, 1440.0]] {
        let windows = [
            AnonymizedWindowRect {
                id: 1,
                rect: [display[2] * 0.25, display[3] * 0.35, 360.0, 200.0],
                focused: true,
            },
            AnonymizedWindowRect {
                id: 2,
                rect: [display[2] * 0.55, display[3] * 0.55, 380.0, 220.0],
                focused: false,
            },
        ];
        let mut desk = Desk::new(built_in_factory(), &[display], &windows);

        for stage in ["mid-pour", "settled"] {
            if stage == "mid-pour" {
                for _ in 0..50 {
                    desk.tick(25.0);
                }
            } else {
                desk.settle(50.0);
            }
            for scale in [1.0f32, 1.5, 2.0, 3.0] {
                let snap = desk.render(1, display, scale);
                assert_clean_stats(&snap, &format!("{display:?}-{stage}-{scale}x"));
                let paths = snap.vector_paths();
                assert!(!paths.is_empty());
                for vp in paths {
                    if let Some(stroke) = vp.stroke {
                        assert_eq!(
                            stroke.join,
                            StrokeJoin::Bevel,
                            "hourglass strokes must use Bevel join to keep stroke_reach tight"
                        );
                    }
                    let req = VectorRasterRequest {
                        commands: vp.commands,
                        fill: vp.fill,
                        stroke: vp.stroke,
                        fill_rule: vp.fill_rule,
                        scale,
                    };
                    let tile = vector_tile_layout(&req).expect("valid vector path layout");
                    let max_side = tile.width.max(tile.height);
                    assert!(
                        max_side <= MAX_VECTOR_TILE_DIMENSION,
                        "{display:?} {stage} at {scale}x: tile {max_side}px exceeds {MAX_VECTOR_TILE_DIMENSION}px (bounds={:?})",
                        vp.bounds
                    );
                    assert_eq!(
                        tile.scale, scale,
                        "{display:?} {stage} at {scale}x: vector tile downsampled (got scale={}, tile={}x{})",
                        tile.scale, tile.width, tile.height
                    );
                }
            }
        }
    }

    // 2. 1x vs 2x logical coordinate parity and 4x physical pixel scaling.
    let small = [0.0, 0.0, 640.0, 360.0];
    let mut scale_desk = Desk::new(built_in_factory(), &[small], &[]);
    scale_desk.settle(50.0);
    let snap_1x = scale_desk.render(1, small, 1.0);
    let snap_2x = scale_desk.render(1, small, 2.0);
    assert_clean_stats(&snap_1x, "640x360-1x");
    assert_clean_stats(&snap_2x, "640x360-2x");
    assert_eq!(snap_1x.decorations.len(), snap_2x.decorations.len());
    for (a, b) in snap_1x.decorations.iter().zip(&snap_2x.decorations) {
        match (&a.node.kind, &b.node.kind) {
            (NodeKind::SdfBox { bounds: ba, .. }, NodeKind::SdfBox { bounds: bb, .. }) => {
                assert_eq!(ba, bb);
            }
            (
                NodeKind::VectorPath {
                    commands: ca,
                    fill: fa,
                    stroke: sa,
                    ..
                },
                NodeKind::VectorPath {
                    commands: cb,
                    fill: fb,
                    stroke: sb,
                    ..
                },
            ) => {
                assert_eq!(ca, cb);
                assert_eq!(fa, fb);
                assert_eq!(sa, sb);
            }
            other => panic!("unexpected hourglass decoration pair: {other:?}"),
        }
    }

    let px_1x =
        render_snapshot_pixels(&snap_1x, RenderTier::Cpu, [640, 360], Transform3D::IDENTITY);
    let px_2x = render_snapshot_pixels(
        &snap_2x,
        RenderTier::Cpu,
        [1280, 720],
        Transform3D::scale(2.0, 2.0, 1.0),
    );
    let count_warm = |px: &[u8]| {
        px.as_chunks::<4>()
            .0
            .iter()
            .filter(|c| c[0] > 165 && c[0] > c[2].saturating_add(35))
            .count()
    };
    let ratio = count_warm(&px_2x) as f32 / count_warm(&px_1x).max(1) as f32;
    assert!(
        (3.6..=4.4).contains(&ratio),
        "2x HiDPI should render ~4x sand/brass pixels (ratio={ratio:.2})"
    );

    // 3. Worst-case 640x360 fill budget check across cold start, burst pour,
    //    multi-window ledges, cascade, and settled dune: stripped_over_budget == 0!
    let ledges = [
        AnonymizedWindowRect {
            id: 1,
            rect: [140.0, 140.0, 180.0, 60.0],
            focused: true,
        },
        AnonymizedWindowRect {
            id: 2,
            rect: [330.0, 180.0, 190.0, 60.0],
            focused: false,
        },
        AnonymizedWindowRect {
            id: 3,
            rect: [220.0, 250.0, 200.0, 50.0],
            focused: false,
        },
    ];
    let mut small_desk = Desk::new(built_in_factory(), &[small], &ledges);
    let mut peak_fill = 0.0f64;
    for step in 0..40 {
        if step == 10 {
            small_desk.click(PRIMARY_BUTTON, [320.0, 24.0]);
        }
        small_desk.tick(35.0);
        let snap = small_desk.render(1, small, 1.0);
        assert_clean_stats(&snap, "640x360-fill-stress");
        peak_fill = peak_fill.max(fill_outputs_used(&snap));
    }
    small_desk.windows.clear();
    small_desk.runner.set_window_rects(&[]);
    for _ in 0..20 {
        small_desk.tick(25.0);
        let snap = small_desk.render(1, small, 1.0);
        assert_clean_stats(&snap, "640x360-cascade-stress");
        peak_fill = peak_fill.max(fill_outputs_used(&snap));
    }
    small_desk.settle(50.0);
    let settled_small = small_desk.render(1, small, 1.0);
    assert_clean_stats(&settled_small, "640x360-settled");
    peak_fill = peak_fill.max(fill_outputs_used(&settled_small));
    println!(
        "hourglass 640x360 worst-case fill: {peak_fill:.2}x / {SANDBOX_FRAME_FILL_OUTPUTS}.00x outputs"
    );
    assert!(
        peak_fill < (SANDBOX_FRAME_FILL_OUTPUTS as f64) - 1.5,
        "640x360 fill ({peak_fill:.2}x) should leave comfortable margin under {SANDBOX_FRAME_FILL_OUTPUTS}x"
    );
}

#[test]
fn hourglass_cold_first_render_and_step_fuel_under_64_windows_and_4_displays() {
    let compiled = shipped_theme_wasm("hourglass").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    let wasm = named("hourglass").unwrap().bundle.unwrap().wasm.unwrap();
    let declared_fuel = wasm.max_fuel_per_frame;
    assert!(
        declared_fuel <= MAX_WASM_FUEL_PER_FRAME,
        "declared fuel ({declared_fuel}) must never exceed {MAX_WASM_FUEL_PER_FRAME}"
    );

    let four_displays = [
        [-2560.0, 0.0, 2560.0, 1440.0],
        [0.0, 0.0, 2560.0, 1440.0],
        [2560.0, 0.0, 1920.0, 1080.0],
        [0.0, 1440.0, 1920.0, 1080.0],
    ];
    let make_64_windows = |dx: f32, dy: f32| -> Vec<AnonymizedWindowRect> {
        (0..64)
            .map(|k| {
                let d = four_displays[k / 16];
                let local = k % 16;
                let col = (local % 4) as f32;
                let row = (local / 4) as f32;
                AnonymizedWindowRect {
                    id: 100 + k as u64,
                    rect: [
                        d[0] + 120.0 + col * (d[2] * 0.22) + dx,
                        d[1] + 130.0 + row * (d[3] * 0.20) + dy,
                        220.0,
                        120.0,
                    ],
                    focused: k == 0,
                }
            })
            .collect()
    };

    // 1. Fresh module's VERY FIRST world_render_output under 64 windows + 4 displays,
    //    capturing wasmi lazy-translation overhead on both step and render!
    let initial_windows = make_64_windows(0.0, 0.0);
    let mut desk = Desk::new(built_in_factory(), &four_displays, &initial_windows);
    let cold_first_step_fuel = desk.runner.step_fuel_used();

    // Advance enough ticks so all 4 displays are pouring active sand before the
    // very first render call ever executes (maximizing cold first-render work).
    let mut peak_step_fuel = cold_first_step_fuel;
    for _ in 0..80 {
        desk.tick(25.0);
        peak_step_fuel = peak_step_fuel.max(desk.runner.step_fuel_used());
    }

    // Trigger the FRESH module's VERY FIRST world_render_output now (while active
    // sand + 64 windows + 4 displays are live).
    let first_snap = desk.render(1, four_displays[0], 1.0);
    assert_clean_stats(&first_snap, "cold-first-render-64win-4disp");
    let cold_first_render_fuel = first_snap.fuel_used;

    // 2. Simultaneously shift all 64 windows across all 4 displays and step catch-up
    //    after a 100ms frame hitch to measure worst-case displacement + step fuel.
    let shifted = make_64_windows(90.0, -50.0);
    let ts = desk.now_ms;
    for w in &shifted {
        assert!(desk.runner.push_event(WorldEvent::WindowMoved {
            window_id: w.id,
            rect: w.rect,
            velocity: [450.0, -250.0],
            timestamp_ms: ts,
        }));
    }
    desk.windows = shifted;
    desk.runner.set_window_rects(&desk.windows);
    desk.tick(100.0);
    peak_step_fuel = peak_step_fuel.max(desk.runner.step_fuel_used());

    // Measure render fuel across all 4 displays, plus settled render fuel.
    let mut peak_steady_render_fuel = 0u64;
    let mut peak_nodes = first_snap.decorations.len();
    let mut peak_paths = first_snap.vector_paths().len();
    let mut peak_cmds: usize = first_snap
        .vector_paths()
        .iter()
        .map(|p| p.commands.len())
        .sum();

    for (idx, &disp) in four_displays.iter().enumerate() {
        let snap = desk.render((idx + 1) as u32, disp, 1.0);
        assert_clean_stats(&snap, "4disp-mid-render");
        let paths = snap.vector_paths();
        let cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
        peak_steady_render_fuel = peak_steady_render_fuel.max(snap.fuel_used);
        peak_nodes = peak_nodes.max(snap.decorations.len());
        peak_paths = peak_paths.max(paths.len());
        peak_cmds = peak_cmds.max(cmds);
    }

    // Settle all 4 displays and also measure a fresh module's cold first render
    // on a fully settled 64-window scene.
    desk.settle(50.0);
    peak_step_fuel = peak_step_fuel.max(desk.runner.step_fuel_used());
    for (idx, &disp) in four_displays.iter().enumerate() {
        let snap = desk.render((idx + 1) as u32, disp, 1.0);
        assert_clean_stats(&snap, "4disp-settled-render");
        let paths = snap.vector_paths();
        let cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
        peak_steady_render_fuel = peak_steady_render_fuel.max(snap.fuel_used);
        peak_nodes = peak_nodes.max(snap.decorations.len());
        peak_paths = peak_paths.max(paths.len());
        peak_cmds = peak_cmds.max(cmds);
    }

    // Fresh module cold first render when settled with 64 windows + 4 displays:
    let mut settled_fresh = Desk::new(built_in_factory(), &four_displays, &initial_windows);
    settled_fresh.settle(50.0);
    let cold_settled_first_render_fuel = settled_fresh.render(1, four_displays[0], 1.0).fuel_used;
    let max_cold_first_render = cold_first_render_fuel.max(cold_settled_first_render_fuel);

    println!(
        "hourglass.wasm: {} bytes, {} pages ({} bytes / declared {}); \
         cold first step={cold_first_step_fuel}, peak step={peak_step_fuel}, \
         cold first render (active={cold_first_render_fuel}, settled={cold_settled_first_render_fuel}), \
         peak steady render={peak_steady_render_fuel} (declared fuel={declared_fuel}); \
         peak nodes={peak_nodes}/{MAX_SANDBOX_NODES}, paths={peak_paths}/{MAX_SANDBOX_VECTOR_PATHS_PER_FRAME}, cmds={peak_cmds}/{MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME}",
        compiled.bytes.len(),
        interface.memory_pages,
        interface.memory_pages * WASM_PAGE_BYTES as usize,
        wasm.max_memory_bytes
    );

    assert!(peak_nodes < MAX_SANDBOX_NODES);
    assert!(peak_paths < MAX_SANDBOX_VECTOR_PATHS_PER_FRAME);
    assert!(peak_cmds < MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME);
    assert!(
        max_cold_first_render * 100 <= declared_fuel * 75,
        "cold first render fuel ({max_cold_first_render}) must stay <= 75% of max_fuel_per_frame ({declared_fuel})"
    );
    assert!(
        peak_step_fuel * 100 <= declared_fuel * 75,
        "peak 4-display + 64-window step fuel ({peak_step_fuel}) must stay <= 75% of max_fuel_per_frame ({declared_fuel})"
    );
    assert!(
        compiled.bytes.len() < 140_000,
        "zero-initialized BSS should keep WORLD out of .data (got {} bytes)",
        compiled.bytes.len()
    );
}

#[test]
fn hourglass_dt_safety_and_accessibility_exclusive_lock_silence_and_resume() {
    let ledge = AnonymizedWindowRect {
        id: 1,
        rect: [180.0, 380.0, 920.0, 140.0],
        focused: true,
    };
    let mut desk = Desk::new(built_in_factory(), &[DISPLAY], &[ledge]);

    // 1. dt <= 0.0 and huge dt jumps must never trap, produce NaN/Inf, or snap
    //    the entire pour in a single step.
    desk.tick(0.0);
    desk.tick(0.0);
    let before_jump = desk.render(1, DISPLAY, 1.0);
    assert_clean_stats(&before_jump, "before-huge-dt");
    desk.tick(120_000.0);
    assert_eq!(
        desk.wake(),
        WorldWakeState::Immediate,
        "huge dt must be clamped so hourglass never snaps straight to settled in one step"
    );
    let after_jump = desk.render(1, DISPLAY, 1.0);
    assert_clean_stats(&after_jump, "after-huge-dt");

    // Settle completely on the ledge.
    desk.settle(50.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let settled = desk.render(1, DISPLAY, 1.0);
    assert_clean_stats(&settled, "settled-baseline");

    let normal = world_policy(NORMAL, SandboxPlanePolicy::Normal, false);
    let reduce_motion = world_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            ..NORMAL
        },
        SandboxPlanePolicy::Normal,
        false,
    );
    let high_contrast = world_policy(
        AccessibilityOverrides {
            high_contrast: true,
            ..NORMAL
        },
        SandboxPlanePolicy::Normal,
        false,
    );
    let screen_effects_off = world_policy(
        AccessibilityOverrides {
            screen_effects_off: true,
            ..NORMAL
        },
        SandboxPlanePolicy::Normal,
        false,
    );
    let exclusive_lock = world_policy(NORMAL, SandboxPlanePolicy::ExclusiveLock, false);

    let shown_count = |desk: &Desk| -> usize {
        desk.runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport: RectF::new(0.0, 0.0, 1280.0, 720.0),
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

    for (label, silent) in [
        ("reduce_motion", reduce_motion),
        ("high_contrast", high_contrast),
        ("screen_effects_off", screen_effects_off),
        ("exclusive_lock", exclusive_lock),
    ] {
        // Snapshot the current settled state before entering suppression.
        assert_eq!(
            desk.wake(),
            WorldWakeState::Idle,
            "{label}: settled precondition"
        );
        let before_silence = desk.render(1, DISPLAY, 1.0);
        assert_clean_stats(&before_silence, &format!("{label}-before-silence"));

        // A. Silence while settled: 0 decorations, Idle, 0 steps burned while waiting,
        //    identical picture restored immediately when cleared.
        desk.runner.set_policy(silent);
        assert_eq!(shown_count(&desk), 0, "{label}: settled must emit 0 nodes");
        assert_eq!(
            desk.wake(),
            WorldWakeState::Idle,
            "{label}: settled must be Idle"
        );
        let calls = desk.runner.call_counts().steps;
        desk.tick(5_000.0);
        assert_eq!(
            desk.runner.call_counts().steps,
            calls,
            "{label}: zero idle steps while suppressed"
        );
        desk.runner.set_policy(normal);
        desk.settle(50.0);
        assert_eq!(
            decoration_signature(&desk.render(1, DISPLAY, 1.0)),
            decoration_signature(&before_silence),
            "{label}: settled picture restored cleanly"
        );

        // B. Silence mid-pour: click hopper to start fresh pour, suppress midway,
        //    verify 0 decorations & Idle, then clear and verify immediate resume!
        desk.click(PRIMARY_BUTTON, [640.0, 36.0]);
        for _ in 0..10 {
            desk.tick(25.0);
        }
        assert_eq!(
            desk.wake(),
            WorldWakeState::Immediate,
            "{label}: active pour"
        );
        desk.runner.set_policy(silent);
        assert_eq!(shown_count(&desk), 0, "{label}: mid-pour suppressed");
        let calls_before = desk.runner.call_counts().steps;
        desk.tick(FRAME_MS);
        let allowed_sleep_step = u64::from(silent.accessibility.screen_effects_off);
        assert_eq!(
            desk.runner.call_counts().steps,
            calls_before + allowed_sleep_step,
            "{label}: at most one sleep step for screen_effects_off"
        );
        assert_eq!(
            desk.wake(),
            WorldWakeState::Idle,
            "{label}: must be Idle while suppressed"
        );
        // Advancing time while suppressed burns zero additional steps.
        let calls_suppressed = desk.runner.call_counts().steps;
        desk.tick(10_000.0);
        assert_eq!(
            desk.runner.call_counts().steps,
            calls_suppressed,
            "{label}: zero wakeups during 10s suppressed wait"
        );

        // Clearing suppression resumes automatically without needing another event!
        desk.runner.set_policy(normal);
        assert_eq!(
            desk.wake(),
            WorldWakeState::Immediate,
            "{label}: clearing suppression must immediately resume active pour (never set_idle for reduce_motion!)"
        );
        let resumed_ms = desk.settle(50.0);
        assert!(
            resumed_ms > 500.0,
            "{label}: resumed pour should finish smoothly rather than snap across paused time ({resumed_ms:.0} ms)"
        );
        assert_eq!(desk.wake(), WorldWakeState::Idle);

        // C. Window removed while suppressed: stays silent & Idle while suppressed,
        //    then cascades smoothly onto the floor once suppression clears.
        desk.runner.set_policy(silent);
        desk.windows.clear();
        desk.runner.set_window_rects(&[]);
        desk.tick(FRAME_MS);
        assert_eq!(
            shown_count(&desk),
            0,
            "{label}: silent after window removal"
        );
        assert_eq!(
            desk.wake(),
            WorldWakeState::Idle,
            "{label}: Idle after window removal"
        );
        desk.runner.set_policy(normal);
        assert_eq!(
            desk.wake(),
            WorldWakeState::Immediate,
            "{label}: clearing suppression must wake cascade for removed window"
        );
        desk.settle(50.0);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        let cascaded = desk.render(1, DISPLAY, 1.0);
        assert_clean_stats(&cascaded, &format!("{label}-cascaded-on-resume"));
        let cascaded_bottom = settled_sand_bounds(&cascaded)
            .iter()
            .map(|(_, r)| r.bottom())
            .fold(0.0f32, f32::max);
        assert!(
            cascaded_bottom >= 705.0,
            "{label}: removed ledge must cascade sand to desktop floor (got {cascaded_bottom:.1})"
        );
        // Restore ledge and re-settle for the next suppression mode.
        desk.windows = vec![ledge];
        desk.runner.set_window_rects(&desk.windows);
        desk.settle(50.0);
    }

    // D. Hiding window geometry (`allow_window_geometry = false`) removes window
    //    ledges cleanly so sand cascades to the desktop floor with no leaked geometry.
    desk.click(PRIMARY_BUTTON, [640.0, 36.0]);
    desk.settle(50.0);
    desk.runner.set_policy(WorldPolicy {
        allow_window_geometry: false,
        ..normal
    });
    desk.tick(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    desk.settle(50.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let no_windows = desk.render(1, DISPLAY, 1.0);
    assert_clean_stats(&no_windows, "allow-window-geometry-false");
    let bottom = settled_sand_bounds(&no_windows)
        .iter()
        .map(|(_, r)| r.bottom())
        .fold(0.0f32, f32::max);
    assert!(
        bottom >= 705.0,
        "hiding window geometry must drop sand cleanly onto desktop floor (bottom={bottom:.1})"
    );
}

#[test]
fn hourglass_64_maximized_windows_and_drag_stay_well_under_fuel_budget() {
    let declared_fuel = named("hourglass")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;

    // 1. Exact reviewer scenario: 1080p with 4 maximized windows + dragging a 5th window.
    let d1080 = [0.0, 0.0, 1920.0, 1080.0];
    let mut five: Vec<AnonymizedWindowRect> = (0..4)
        .map(|i| AnonymizedWindowRect {
            id: 10 + i as u64,
            rect: d1080,
            focused: false,
        })
        .collect();
    five.push(AnonymizedWindowRect {
        id: 14,
        rect: [200.0, 200.0, 700.0, 500.0],
        focused: true,
    });
    let mut d_five = Desk::new(built_in_factory(), &[d1080], &five);
    for step in 0..15 {
        five[4].rect[0] = 200.0 + step as f32 * 45.0;
        five[4].rect[1] = 200.0 + step as f32 * 18.0;
        assert!(d_five.runner.push_event(WorldEvent::WindowMoved {
            window_id: 14,
            rect: five[4].rect,
            velocity: [450.0, 180.0],
            timestamp_ms: d_five.now_ms,
        }));
        d_five.windows = five.clone();
        d_five.runner.set_window_rects(&d_five.windows);
        d_five.tick(FRAME_MS);
    }

    // 2. 16x 1400x900 overlapping windows on 1440p + dragging.
    let d1440 = [0.0, 0.0, 2560.0, 1440.0];
    let mut sixteen: Vec<AnonymizedWindowRect> = (0..16)
        .map(|i| AnonymizedWindowRect {
            id: 100 + i as u64,
            rect: [
                40.0 + (i % 4) as f32 * 180.0,
                40.0 + (i / 4) as f32 * 110.0,
                1400.0,
                900.0,
            ],
            focused: i == 15,
        })
        .collect();
    let mut d_sixteen = Desk::new(built_in_factory(), &[d1440], &sixteen);
    for step in 0..12 {
        sixteen[15].rect[0] = 300.0 + step as f32 * 60.0;
        assert!(d_sixteen.runner.push_event(WorldEvent::WindowMoved {
            window_id: 115,
            rect: sixteen[15].rect,
            velocity: [600.0, 0.0],
            timestamp_ms: d_sixteen.now_ms,
        }));
        d_sixteen.windows = sixteen.clone();
        d_sixteen.runner.set_window_rects(&d_sixteen.windows);
        d_sixteen.tick(FRAME_MS);
    }

    // 3. Full 64 maximized windows on 1440p: cold open, pour, drag, close all, reopen all!
    let mut sixty_four: Vec<AnonymizedWindowRect> = (0..64)
        .map(|i| AnonymizedWindowRect {
            id: 1000 + i as u64,
            rect: d1440,
            focused: i == 63,
        })
        .collect();
    let mut d64 = Desk::new(built_in_factory(), &[d1440], &sixty_four);
    let cold_64_max_fuel = d64.last_step_fuel;

    // Drag the top window out of maximized across 20 steps while 63 maximized windows remain.
    for step in 0..20 {
        sixty_four[63].rect = [
            120.0 + step as f32 * 55.0,
            100.0 + step as f32 * 25.0,
            1100.0,
            720.0,
        ];
        assert!(d64.runner.push_event(WorldEvent::WindowMoved {
            window_id: 1063,
            rect: sixty_four[63].rect,
            velocity: [550.0, 250.0],
            timestamp_ms: d64.now_ms,
        }));
        d64.windows = sixty_four.clone();
        d64.runner.set_window_rects(&d64.windows);
        d64.tick(FRAME_MS);
    }
    let drag_64_max_fuel = d64.peak_step_fuel;

    // Remove all 64 maximized windows at once so sand pours freely, then drop all 64 back on top!
    d64.windows.clear();
    d64.runner.set_window_rects(&[]);
    for _ in 0..25 {
        d64.tick(25.0);
    }
    d64.windows = sixty_four.clone();
    d64.runner.set_window_rects(&d64.windows);
    d64.tick(FRAME_MS);

    let worst_step_fuel = d_five
        .peak_step_fuel
        .max(d_sixteen.peak_step_fuel)
        .max(d64.peak_step_fuel);
    println!(
        "hourglass maximized-window stress: 64-max cold={cold_64_max_fuel}, 64-max drag={drag_64_max_fuel}, \
         5-max+drag={}, 16x1400x900={}, overall peak={worst_step_fuel} / {declared_fuel}",
        d_five.peak_step_fuel, d_sixteen.peak_step_fuel
    );
    assert!(
        worst_step_fuel * 100 <= declared_fuel * 75,
        "maximized-window stress peak step fuel ({worst_step_fuel}) must stay <= 75% of {declared_fuel}"
    );
}

#[test]
fn hourglass_two_window_drag_and_close_never_drops_paths_or_grains() {
    let count_sand_pixels = |snap: &OutputSnapshot, size: [u32; 2]| -> usize {
        let px = render_snapshot_pixels(snap, RenderTier::Cpu, size, Transform3D::IDENTITY);
        let w = size[0] as usize;
        // Count warm sand pixels strictly below the top hopper (y >= 74).
        px.as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(idx, c)| {
                let y = idx / w;
                y >= 74 && c[0] > 180 && c[0] > c[2].saturating_add(30)
            })
            .count()
    };

    for (label, display, raster_size, w1_init, w2_init) in [
        (
            "1080p",
            [0.0, 0.0, 1920.0, 1080.0],
            [960, 540],
            [540.0, 420.0, 420.0, 220.0],
            [980.0, 560.0, 440.0, 240.0],
        ),
        (
            "640x360",
            [0.0, 0.0, 640.0, 360.0],
            [640, 360],
            [160.0, 140.0, 180.0, 80.0],
            [330.0, 190.0, 180.0, 80.0],
        ),
    ] {
        // Baseline undisturbed floor pour on the exact same display.
        let mut baseline = Desk::new(built_in_factory(), &[display], &[]);
        baseline.settle(50.0);
        let base_snap = baseline.render(1, display, 1.0);
        assert_clean_stats(&base_snap, &format!("{label}-baseline"));
        let scale_x = raster_size[0] as f32 / display[2];
        let scale_y = raster_size[1] as f32 / display[3];
        let raster_xform = Transform3D::scale(scale_x, scale_y, 1.0);
        let count_scaled_sand = |snap: &OutputSnapshot| -> usize {
            let px = render_snapshot_pixels(snap, RenderTier::Cpu, raster_size, raster_xform);
            let w = raster_size[0] as usize;
            let hopper_cut = (74.0 * scale_y) as usize;
            px.as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter(|(idx, c)| {
                    let y = idx / w;
                    y >= hopper_cut && c[0] > 180 && c[0] > c[2].saturating_add(30)
                })
                .count()
        };
        let base_sand_px = count_scaled_sand(&base_snap);
        assert!(
            base_sand_px > 4_000,
            "{label}: baseline must render substantial sand (got {base_sand_px})"
        );

        // Two windows catching sand ledges, then dragged through the pile and closed.
        let mut w1 = AnonymizedWindowRect {
            id: 1,
            rect: w1_init,
            focused: true,
        };
        let mut w2 = AnonymizedWindowRect {
            id: 2,
            rect: w2_init,
            focused: false,
        };
        let mut desk = Desk::new(built_in_factory(), &[display], &[w1, w2]);
        desk.settle(50.0);

        let mut peak_paths = 0usize;
        let mut peak_cmds = 0usize;
        let mut peak_nodes = 0usize;

        // Drag both windows diagonally through the settled sand to churn and mix
        // strata (triggering multi-run columns and stepped ribbons).
        let dx = display[2] * 0.02;
        let dy = display[3] * 0.015;
        for step in 0..16 {
            let dir = if step % 2 == 0 { 1.0 } else { -0.5 };
            w1.rect[0] = (w1.rect[0] + dx * dir).clamp(20.0, display[2] - w1.rect[2] - 20.0);
            w1.rect[1] = (w1.rect[1] + dy).clamp(90.0, display[3] - w1.rect[3] - 20.0);
            w2.rect[0] = (w2.rect[0] - dx * dir).clamp(20.0, display[2] - w2.rect[2] - 20.0);
            w2.rect[1] = (w2.rect[1] - dy * 0.6).clamp(90.0, display[3] - w2.rect[3] - 20.0);
            let ts = desk.now_ms;
            for w in [w1, w2] {
                assert!(desk.runner.push_event(WorldEvent::WindowMoved {
                    window_id: w.id,
                    rect: w.rect,
                    velocity: [dx * 20.0, dy * 20.0],
                    timestamp_ms: ts,
                }));
            }
            desk.windows = vec![w1, w2];
            desk.runner.set_window_rects(&desk.windows);
            desk.tick(25.0);
            let snap = desk.render(1, display, 1.0);
            assert_clean_stats(&snap, &format!("{label}-drag-{step}"));
            let paths = snap.vector_paths();
            let cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
            peak_paths = peak_paths.max(paths.len());
            peak_cmds = peak_cmds.max(cmds);
            peak_nodes = peak_nodes.max(snap.decorations.len());
            assert!(
                paths.len() < 250 && cmds < 3980 && snap.decorations.len() < 980,
                "{label}-drag-{step}: must stay cleanly inside render budgets (nodes={}, paths={}, cmds={cmds})",
                snap.decorations.len(),
                paths.len()
            );
            assert!(
                !settled_sand_bounds(&snap).is_empty() || snap.decorations.len() > 30,
                "{label}-drag-{step}: sand must never vanish mid-drag"
            );
        }

        // Close both windows simultaneously and inspect every collapse frame until Idle.
        let ts = desk.now_ms;
        for id in [w1.id, w2.id] {
            assert!(desk.runner.push_event(WorldEvent::WindowClosed {
                window_id: id,
                timestamp_ms: ts,
            }));
        }
        desk.windows.clear();
        desk.runner.set_window_rects(&[]);

        let mut collapse_frames = 0usize;
        while desk.wake() != WorldWakeState::Idle {
            desk.tick(25.0);
            collapse_frames += 1;
            let snap = desk.render(1, display, 1.0);
            assert_clean_stats(&snap, &format!("{label}-collapse-{collapse_frames}"));
            let paths = snap.vector_paths();
            let cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
            peak_paths = peak_paths.max(paths.len());
            peak_cmds = peak_cmds.max(cmds);
            peak_nodes = peak_nodes.max(snap.decorations.len());
            assert!(
                paths.len() < 250 && cmds < 3980 && snap.decorations.len() < 980,
                "{label}-collapse-{collapse_frames}: render budget overflow would drop sand (nodes={}, paths={}, cmds={cmds})",
                snap.decorations.len(),
                paths.len()
            );
            assert!(
                collapse_frames < 500,
                "{label}: collapse must settle cleanly"
            );
        }

        let after_snap = desk.render(1, display, 1.0);
        assert_clean_stats(&after_snap, &format!("{label}-after-collapse"));
        let sand_polys = settled_sand_bounds(&after_snap);
        for m in [1u8, 2, 3] {
            assert!(
                sand_polys.iter().any(|(mineral, _)| *mineral == m),
                "{label}: mineral stratum {m} vanished after 2-window drag + close"
            );
        }

        let after_sand_px = count_scaled_sand(&after_snap);
        let ratio = after_sand_px as f32 / base_sand_px.max(1) as f32;
        println!(
            "hourglass 2-window drag+close ({label}): collapse_frames={collapse_frames}, \
             sand_px={after_sand_px}/{base_sand_px} ({:.1}%), peak nodes={peak_nodes}, paths={peak_paths}, cmds={peak_cmds}",
            ratio * 100.0
        );
        assert!(
            ratio >= 0.85,
            "{label}: settled sand pixels dropped after drag+close ({after_sand_px} vs baseline {base_sand_px}, {:.1}%) — vanished path/grains!",
            ratio * 100.0
        );
        if label == "640x360" {
            assert!(count_sand_pixels(&after_snap, [640, 360]) > 10_000);
        }
    }
}

#[test]
fn hourglass_nine_displays_settle_cleanly_to_idle_without_eviction_thrash() {
    let displays: Vec<[f32; 4]> = (0..9)
        .map(|i| [(i as f32) * 1280.0, 0.0, 1280.0, 720.0])
        .collect();
    let mut desk = Desk::new(built_in_factory(), &displays, &[]);

    // Render ALL 9 displays periodically while pouring to confirm output 9 never
    // evicts slots 1..=8 or prevents settling to Idle.
    let mut frames = 0usize;
    while desk.wake() != WorldWakeState::Idle {
        desk.tick(50.0);
        frames += 1;
        if frames.is_multiple_of(25) {
            for (idx, &d) in displays.iter().enumerate() {
                let snap = desk.render((idx + 1) as u32, d, 1.0);
                assert_clean_stats(&snap, &format!("9disp-frame-{frames}-out-{}", idx + 1));
            }
        }
        assert!(
            frames < 2_500,
            "9 displays must settle cleanly to Idle without eviction thrashing"
        );
    }
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // Outputs 1..=8 each hold a complete settled sand cabinet; output 9 stays empty.
    for (idx, &d) in displays.iter().enumerate() {
        let snap = desk.render((idx + 1) as u32, d, 1.0);
        assert_clean_stats(&snap, &format!("9disp-settled-out-{}", idx + 1));
        if idx < 8 {
            assert!(
                !settled_sand_bounds(&snap).is_empty(),
                "output {} must retain its settled sand cabinet",
                idx + 1
            );
        } else {
            assert!(
                snap.decorations.is_empty(),
                "output 9 beyond MAX_CABINETS=8 must remain without a cabinet instead of thrashing"
            );
        }
    }

    // Re-rendering all 9 displays for 30 frames after settling must keep Idle and
    // burn ZERO additional world_step calls!
    let steps_at_rest = desk.runner.call_counts().steps;
    for _ in 0..30 {
        for (idx, &d) in displays.iter().enumerate() {
            let _ = desk.render((idx + 1) as u32, d, 1.0);
        }
        desk.tick(50.0);
        assert_eq!(desk.wake(), WorldWakeState::Idle);
    }
    assert_eq!(
        desk.runner.call_counts().steps,
        steps_at_rest,
        "rendering 9 displays at rest must burn zero idle steps"
    );
}

#[test]
fn hourglass_balanced_dune_scale_and_no_hopper_clog_across_aspect_ratios() {
    // 1. Check balanced dune height, viewport coverage, and 3x HiDPI tile cap on
    //    2560x1440, 1080x1920 portrait, and 5120x1440 ultrawide.
    for (label, display, raster_size, max_dune_h_px, max_area_pct) in [
        (
            "2560x1440",
            [0.0, 0.0, 2560.0, 1440.0],
            [640, 360],
            360.0_f32,
            12.0_f32,
        ),
        (
            "1080x1920-portrait",
            [0.0, 0.0, 1080.0, 1920.0],
            [360, 640],
            360.0,
            14.0,
        ),
        (
            "5120x1440-ultrawide",
            [0.0, 0.0, 5120.0, 1440.0],
            [1280, 360],
            360.0,
            10.0,
        ),
    ] {
        let mut desk = Desk::new(built_in_factory(), &[display], &[]);
        desk.settle(50.0);
        assert_eq!(desk.wake(), WorldWakeState::Idle);

        let snap = desk.render(1, display, 3.0);
        assert_clean_stats(&snap, &format!("{label}-settled-3x"));
        for vp in snap.vector_paths() {
            let req = VectorRasterRequest {
                commands: vp.commands,
                fill: vp.fill,
                stroke: vp.stroke,
                fill_rule: vp.fill_rule,
                scale: 3.0,
            };
            let tile = vector_tile_layout(&req).expect("valid tile");
            assert!(
                tile.width.max(tile.height) <= MAX_VECTOR_TILE_DIMENSION,
                "{label} at 3x: tile {}x{} exceeds {MAX_VECTOR_TILE_DIMENSION}",
                tile.width,
                tile.height
            );
            assert_eq!(tile.scale, 3.0, "{label} at 3x must not downsample");
        }

        let sand = settled_sand_bounds(&snap);
        for m in [1u8, 2, 3] {
            assert!(
                sand.iter().any(|(mineral, _)| *mineral == m),
                "{label}: expected all 3 mineral strata"
            );
        }
        let min_y = sand.iter().map(|(_, r)| r.y).fold(f32::INFINITY, f32::min);
        let max_y = sand.iter().map(|(_, r)| r.bottom()).fold(0.0_f32, f32::max);
        let dune_h = max_y - min_y;

        let sx = raster_size[0] as f32 / display[2];
        let sy = raster_size[1] as f32 / display[3];
        let px = render_snapshot_pixels(
            &snap,
            RenderTier::Cpu,
            raster_size,
            Transform3D::scale(sx, sy, 1.0),
        );
        let w = raster_size[0] as usize;
        let hopper_cut = (74.0 * sy) as usize;
        let sand_px = px
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(idx, c)| {
                let y = idx / w;
                y >= hopper_cut && c[0] > 180 && c[0] > c[2].saturating_add(30)
            })
            .count();
        let area_pct = sand_px as f32 * 100.0 / (raster_size[0] * raster_size[1]) as f32;
        println!("{label}: dune_h={dune_h:.1}px (cap {max_dune_h_px}), sand_area={area_pct:.1}% (cap {max_area_pct}%)");
        assert!(
            dune_h <= max_dune_h_px,
            "{label}: dune height {dune_h:.1}px exceeds balanced cap {max_dune_h_px}px"
        );
        assert!(
            area_pct <= max_area_pct,
            "{label}: sand coverage {area_pct:.1}% exceeds balanced cap {max_area_pct}%"
        );
    }

    // 2. 5120x1440 ultrawide with a centered ledge: hopper must drain completely
    //    without clogging prematurely!
    let ultrawide = [0.0, 0.0, 5120.0, 1440.0];
    let ledge = AnonymizedWindowRect {
        id: 1,
        rect: [1200.0, 480.0, 2720.0, 200.0],
        focused: true,
    };
    let mut uw = Desk::new(built_in_factory(), &[ultrawide], &[ledge]);
    uw.settle(50.0);
    assert_eq!(uw.wake(), WorldWakeState::Idle);
    let uw_snap = uw.render(1, ultrawide, 1.0);
    assert_clean_stats(&uw_snap, "5120x1440-ledge");

    // When the hopper drains completely (`hopper_fill() == 0.0`), emit_hopper omits
    // the translucent reservoir mineral fills (alpha ~0.68..0.72) inside y < 65.
    let clogged_reservoir_paths = uw_snap
        .vector_paths()
        .into_iter()
        .filter(|vp| {
            let Some(VectorFill::Solid(c)) = vp.fill else {
                return false;
            };
            vp.bounds.y < 65.0 && vp.bounds.bottom() <= 66.0 && (0.60..=0.78).contains(&c.0[3])
        })
        .count();
    assert_eq!(
        clogged_reservoir_paths, 0,
        "5120x1440 ledge must NOT clog the hopper prematurely (found {clogged_reservoir_paths} leftover reservoir strata)"
    );
    let uw_sand = settled_sand_bounds(&uw_snap);
    for m in [1u8, 2, 3] {
        assert!(
            uw_sand.iter().any(|(mineral, _)| *mineral == m),
            "5120x1440 ledge must receive all 3 mineral strata"
        );
    }
}

#[test]
fn hourglass_wide_ledge_collapse_renders_all_falling_grains_with_low_fuel() {
    let declared_fuel = named("hourglass")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;

    for (label, display, ledge_rect) in [
        (
            "720p-920x140",
            [0.0, 0.0, 1280.0, 720.0],
            [180.0, 380.0, 920.0, 140.0],
        ),
        (
            "720p-900x400",
            [0.0, 0.0, 1280.0, 720.0],
            [190.0, 300.0, 900.0, 400.0],
        ),
        (
            "1080p-1000x600",
            [0.0, 0.0, 1920.0, 1080.0],
            [460.0, 380.0, 1000.0, 600.0],
        ),
    ] {
        let ledge = AnonymizedWindowRect {
            id: 1,
            rect: ledge_rect,
            focused: true,
        };
        let mut desk = Desk::new(built_in_factory(), &[display], &[ledge]);
        desk.settle(50.0);
        assert_eq!(desk.wake(), WorldWakeState::Idle);

        let before = desk.render(1, display, 1.0);
        assert_clean_stats(&before, &format!("{label}-before-close"));
        let settled_bounds = settled_sand_bounds(&before);
        let settled_max_x = settled_bounds
            .iter()
            .map(|(_, r)| r.right())
            .fold(0.0_f32, f32::max);
        let settled_min_x = settled_bounds
            .iter()
            .map(|(_, r)| r.x)
            .fold(f32::INFINITY, f32::min);
        assert!(
            settled_max_x - settled_min_x > 250.0,
            "{label}: expected wide settled cone before collapse ({settled_min_x:.1}..{settled_max_x:.1})"
        );

        // Close the wide ledge so the entire sand cone collapses at once.
        assert!(desk.runner.push_event(WorldEvent::WindowClosed {
            window_id: 1,
            timestamp_ms: desk.now_ms,
        }));
        desk.windows.clear();
        desk.runner.set_window_rects(&[]);

        let mut peak_render_fuel = 0u64;
        let mut peak_nodes = 0usize;
        let mut peak_paths = 0usize;
        let mut peak_cmds = 0usize;
        let mut frames = 0usize;

        while desk.wake() != WorldWakeState::Idle {
            desk.tick(25.0);
            frames += 1;
            let snap = desk.render(1, display, 1.0);
            assert_clean_stats(&snap, &format!("{label}-collapse-{frames}"));
            let paths = snap.vector_paths();
            let cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
            peak_render_fuel = peak_render_fuel.max(snap.fuel_used);
            peak_nodes = peak_nodes.max(snap.decorations.len());
            peak_paths = peak_paths.max(paths.len());
            peak_cmds = peak_cmds.max(cmds);

            assert!(
                snap.fuel_used * 100 <= declared_fuel * 75,
                "{label} collapse frame #{frames}: render fuel ({}) exceeded 75% of {declared_fuel}",
                snap.fuel_used
            );
            assert!(
                snap.decorations.len() < 900 && paths.len() < 240 && cmds < 3800,
                "{label} collapse frame #{frames}: render caps hit (nodes={}, paths={}, cmds={cmds})",
                snap.decorations.len(),
                paths.len()
            );

            // During the active waterfall (first 12 frames after closing the ledge),
            // verify the rightmost edge of the falling sand curtain is never clipped
            // by a falling-node cap, and verify 3x HiDPI tile compliance.
            if frames == 4 || frames == 8 {
                let sand_right = snap
                    .decorations
                    .iter()
                    .filter_map(|d| {
                        let b = d.node.kind.local_bounds()?;
                        // Sand/falling nodes live below hopper (y >= 74) and inside rulers.
                        (b.y >= 74.0 && b.x >= 30.0 && b.right() <= display[2] - 30.0)
                            .then_some(b.right())
                    })
                    .fold(0.0_f32, f32::max);
                assert!(
                    sand_right >= settled_max_x - 24.0,
                    "{label} frame #{frames}: rightmost falling sand clipped (got right={sand_right:.1} vs settled_max_x={settled_max_x:.1})"
                );

                let snap_3x = desk.render(1, display, 3.0);
                assert_clean_stats(&snap_3x, &format!("{label}-collapse-{frames}-3x"));
                for vp in snap_3x.vector_paths() {
                    let req = VectorRasterRequest {
                        commands: vp.commands,
                        fill: vp.fill,
                        stroke: vp.stroke,
                        fill_rule: vp.fill_rule,
                        scale: 3.0,
                    };
                    let tile = vector_tile_layout(&req).expect("valid 3x collapse tile");
                    assert!(
                        tile.width.max(tile.height) <= MAX_VECTOR_TILE_DIMENSION,
                        "{label} collapse 3x tile {}x{} exceeds {MAX_VECTOR_TILE_DIMENSION}",
                        tile.width,
                        tile.height
                    );
                    assert_eq!(tile.scale, 3.0);
                }
            }
            assert!(frames < 500, "{label}: wide-ledge collapse must settle");
        }

        println!(
            "hourglass wide-ledge collapse ({label}): frames={frames}, peak_render_fuel={peak_render_fuel}/{declared_fuel}, \
             peak_step_fuel={}, peak nodes={peak_nodes}, paths={peak_paths}, cmds={peak_cmds}",
            desk.peak_step_fuel
        );
        assert!(
            desk.peak_step_fuel * 100 <= declared_fuel * 75,
            "{label}: peak step fuel ({}) exceeded 75% of {declared_fuel}",
            desk.peak_step_fuel
        );
    }
}

#[test]
fn hourglass_eight_displays_eight_windows_distinct_timestamps_and_crtc_replug() {
    let declared_fuel = named("hourglass")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;

    // 1. 8 displays x 8 windows catching sand on every display.
    let displays: Vec<[f32; 4]> = (0..8)
        .map(|i| [(i as f32) * 1280.0, 0.0, 1280.0, 720.0])
        .collect();
    let mut windows: Vec<AnonymizedWindowRect> = (0..8)
        .map(|i| AnonymizedWindowRect {
            id: 500 + i as u64,
            rect: [(i as f32) * 1280.0 + 360.0, 420.0, 560.0, 160.0],
            focused: i == 0,
        })
        .collect();

    let mut desk = Desk::new(built_in_factory(), &displays, &windows);
    let cold_8disp_step = desk.last_step_fuel;
    // Pour active sand across all 8 displays so windows interact with real sand!
    for _ in 0..80 {
        desk.tick(25.0);
    }

    // (a) Same-timestamp move across all 8 displays into the sand piles.
    let ts_same = desk.now_ms;
    for (i, w) in windows.iter_mut().enumerate() {
        w.rect[0] = (i as f32) * 1280.0 + 420.0;
        w.rect[1] = 360.0;
        assert!(desk.runner.push_event(WorldEvent::WindowMoved {
            window_id: w.id,
            rect: w.rect,
            velocity: [300.0, -300.0],
            timestamp_ms: ts_same,
        }));
    }
    desk.windows = windows.clone();
    desk.runner.set_window_rects(&desk.windows);
    desk.tick(FRAME_MS);
    let same_ts_fuel = desk.last_step_fuel;

    // (b) 8 DISTINCT timestamps across all 8 displays in a single world_step!
    let ts_base = desk.now_ms;
    for (i, w) in windows.iter_mut().enumerate() {
        w.rect[0] = (i as f32) * 1280.0 + 320.0;
        w.rect[1] = 440.0;
        assert!(desk.runner.push_event(WorldEvent::WindowMoved {
            window_id: w.id,
            rect: w.rect,
            velocity: [-400.0, 400.0],
            timestamp_ms: ts_base + (i as f64) + 1.0,
        }));
    }
    desk.windows = windows.clone();
    desk.runner.set_window_rects(&desk.windows);
    desk.tick(FRAME_MS);
    let distinct_ts_fuel = desk.last_step_fuel;

    // (c) 8 displays x 8 windows each (64 windows total) moving with distinct timestamps!
    let mut sixty_four: Vec<AnonymizedWindowRect> = (0..64)
        .map(|k| {
            let d = displays[k / 8];
            let local = k % 8;
            AnonymizedWindowRect {
                id: 700 + k as u64,
                rect: [
                    d[0] + 100.0 + (local % 4) as f32 * 260.0,
                    180.0 + (local / 4) as f32 * 240.0,
                    220.0,
                    140.0,
                ],
                focused: k == 0,
            }
        })
        .collect();
    desk.windows = sixty_four.clone();
    desk.runner.set_window_rects(&desk.windows);
    desk.tick(FRAME_MS);
    let ts_64 = desk.now_ms;
    for (k, w) in sixty_four.iter_mut().enumerate() {
        w.rect[0] += 40.0;
        w.rect[1] -= 30.0;
        assert!(desk.runner.push_event(WorldEvent::WindowMoved {
            window_id: w.id,
            rect: w.rect,
            velocity: [200.0, -150.0],
            timestamp_ms: ts_64 + (k as f64) * 0.5,
        }));
    }
    desk.windows = sixty_four;
    desk.runner.set_window_rects(&desk.windows);
    desk.tick(FRAME_MS);
    let distinct_64_fuel = desk.last_step_fuel;

    println!(
        "hourglass 8-display multi-window stress: cold={cold_8disp_step}, same_ts_8w={same_ts_fuel}, \
         distinct_ts_8w={distinct_ts_fuel}, distinct_ts_64w={distinct_64_fuel}, peak={} / {declared_fuel}",
        desk.peak_step_fuel
    );
    assert!(
        desk.peak_step_fuel * 100 <= declared_fuel * 75,
        "8-display distinct-timestamp peak step fuel ({}) must stay <= 75% of {declared_fuel}",
        desk.peak_step_fuel
    );

    // 2. CRTC replug: output 1 replugs as output_id 99 with identical bounds [0, 0, 1280, 720].
    //    Cabinet is reused cleanly, sand is preserved, and hopper clicks target output 99
    //    (never stolen by stale output 1) without leaking a cabinet slot!
    let mut replug_desk = Desk::new(built_in_factory(), &[DISPLAY], &[]);
    replug_desk.settle(50.0);
    assert_eq!(replug_desk.wake(), WorldWakeState::Idle);
    let before_replug = replug_desk.render(1, DISPLAY, 1.0);
    assert_clean_stats(&before_replug, "before-crtc-replug");

    // Replug connector under a new output_id with identical viewport bounds.
    assert!(replug_desk
        .runner
        .push_event(WorldEvent::DisplayLayoutChanged {
            output_id: 99,
            bounds: DISPLAY,
            scale: 1.0,
        }));
    replug_desk.tick(FRAME_MS);
    let after_replug = replug_desk.render(99, DISPLAY, 1.0);
    assert_clean_stats(&after_replug, "after-crtc-replug");
    assert_eq!(
        decoration_signature(&before_replug),
        decoration_signature(&after_replug),
        "CRTC replug with identical bounds should seamlessly preserve the settled sand cabinet"
    );

    // Clicking the hopper must wake and refill the replugged output 99 (not stale output 1).
    replug_desk.click(PRIMARY_BUTTON, [640.0, 36.0]);
    assert_eq!(
        replug_desk.wake(),
        WorldWakeState::Immediate,
        "hopper click after CRTC replug must wake replugged output 99"
    );
    let refilled = replug_desk.render(99, DISPLAY, 1.0);
    assert_clean_stats(&refilled, "after-replug-hopper-click");
    assert_ne!(
        decoration_signature(&after_replug),
        decoration_signature(&refilled),
        "hopper click must refill output 99 instead of being stolen by stale output 1"
    );

    // Confirm no cabinet slot was leaked by plugging 7 more distinct displays (outputs 2..=8):
    // all 8 displays (99 plus 2..=8) must obtain active cabinets!
    for extra in 2u32..=8 {
        let bounds = [(extra as f32 - 1.0) * 1280.0, 0.0, 1280.0, 720.0];
        assert!(replug_desk
            .runner
            .push_event(WorldEvent::DisplayLayoutChanged {
                output_id: extra,
                bounds,
                scale: 1.0,
            }));
    }
    replug_desk.tick(FRAME_MS);
    let eighth = replug_desk.render(8, [7.0 * 1280.0, 0.0, 1280.0, 720.0], 1.0);
    assert_clean_stats(&eighth, "eighth-display-after-replug");
    assert!(
        !eighth.decorations.is_empty(),
        "CRTC replug must not leak a cabinet slot (8th display must still receive a cabinet)"
    );
}

#[test]
fn hourglass_settled_pile_random_teleports_8x8_and_4x16_and_1disp_bfs_displacement() {
    let declared_fuel = named("hourglass")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;

    let count_warm_sand_720p = |snap: &OutputSnapshot| -> usize {
        let px = render_snapshot_pixels(
            snap,
            RenderTier::Cpu,
            [640, 360],
            Transform3D::scale(0.5, 0.5, 1.0),
        );
        px.as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(idx, c)| {
                let y = idx / 640;
                y >= 37 && c[0] > 180 && c[0] > c[2].saturating_add(30)
            })
            .count()
    };

    // 1. 1-display BFS displacement fidelity: opening a 200x120 window directly
    //    over a settled 720p pile must displace sand cleanly around/above it
    //    (keeping STEP_BFS_BUDGET=900 for 1-2 displays instead of hiding ~254 grains).
    let mut single = Desk::new(built_in_factory(), &[DISPLAY], &[]);
    single.settle(50.0);
    let baseline_720 = single.render(1, DISPLAY, 1.0);
    let base_px = count_warm_sand_720p(&baseline_720);
    assert!(base_px > 10_000, "720p settled baseline ({base_px} px)");

    let opener = AnonymizedWindowRect {
        id: 1,
        rect: [540.0, 580.0, 200.0, 120.0],
        focused: true,
    };
    assert!(single.runner.push_event(WorldEvent::WindowOpened {
        window_id: opener.id,
        rect: opener.rect,
        timestamp_ms: single.now_ms,
    }));
    single.windows = vec![opener];
    single.runner.set_window_rects(&single.windows);
    single.tick(FRAME_MS);
    single.settle(50.0);
    let displaced_720 = single.render(1, DISPLAY, 1.0);
    assert_clean_stats(&displaced_720, "720p-200x120-over-pile");
    let displaced_px = count_warm_sand_720p(&displaced_720);
    let displaced_ratio = displaced_px as f32 / base_px.max(1) as f32;
    println!(
        "hourglass 720p 200x120-over-settled-pile displacement: {displaced_px}/{base_px} ({:.1}%), peak_step_fuel={}/{declared_fuel}",
        displaced_ratio * 100.0,
        single.peak_step_fuel
    );
    assert!(
        displaced_ratio >= 0.85,
        "200x120 window over settled 720p pile must displace sand visibly (got {:.1}% of baseline)",
        displaced_ratio * 100.0
    );
    assert!(
        single.peak_step_fuel * 100 <= declared_fuel * 75,
        "1-display BFS displacement peak step fuel ({}) must stay <= 75% of {declared_fuel}",
        single.peak_step_fuel
    );

    // Deterministic xorshift32 PRNG for reproducible random window teleports/drags.
    let mut rng = 0x5eed_cafe_u32;
    let mut next_f32 = |lo: f32, hi: f32| -> f32 {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        let t = (rng & 0xffff) as f32 / 65535.0;
        lo + (hi - lo) * t
    };

    // 2. Full settled piles across 8 displays -> random window teleports & drags
    //    with 8x1 windows and 8x8 (64) windows, then clear & re-settle to verify
    //    zero quarantine, <= 75% fuel headroom, and full grain conservation!
    let eight_displays: Vec<[f32; 4]> = (0..8)
        .map(|i| [(i as f32) * 1280.0, 0.0, 1280.0, 720.0])
        .collect();
    let mut d8 = Desk::new(built_in_factory(), &eight_displays, &[]);
    d8.settle(50.0);
    assert_eq!(d8.wake(), WorldWakeState::Idle);
    let d8_before_px = count_warm_sand_720p(&d8.render(1, eight_displays[0], 1.0));

    // (a) 8 displays x 1 window random teleports directly across the 8 settled cones.
    let mut w8: Vec<AnonymizedWindowRect> = (0..8)
        .map(|i| AnonymizedWindowRect {
            id: 200 + i as u64,
            rect: [(i as f32) * 1280.0 + 440.0, 520.0, 400.0, 180.0],
            focused: i == 0,
        })
        .collect();
    d8.windows = w8.clone();
    d8.runner.set_window_rects(&d8.windows);
    d8.tick(FRAME_MS);

    for round in 0usize..16 {
        let ts = d8.now_ms;
        for (i, w) in w8.iter_mut().enumerate() {
            let ox = (i as f32) * 1280.0;
            w.rect[0] = ox + next_f32(220.0, 680.0);
            w.rect[1] = next_f32(420.0, 560.0);
            assert!(d8.runner.push_event(WorldEvent::WindowMoved {
                window_id: w.id,
                rect: w.rect,
                velocity: [next_f32(-900.0, 900.0), next_f32(-900.0, 900.0)],
                timestamp_ms: if round.is_multiple_of(2) {
                    ts
                } else {
                    ts + (i as f64) + 1.0
                },
            }));
        }
        d8.windows = w8.clone();
        d8.runner.set_window_rects(&d8.windows);
        d8.tick(FRAME_MS);
    }
    let peak_8x1 = d8.peak_step_fuel;

    // (b) 8 displays x 8 windows (64 windows total) random teleports directly over
    //     full settled piles (maximizing blocked push_line scans against walls/edges).
    let mut w64: Vec<AnonymizedWindowRect> = (0..64)
        .map(|k| {
            let d = eight_displays[k / 8];
            AnonymizedWindowRect {
                id: 300 + k as u64,
                rect: [
                    d[0] + next_f32(240.0, 760.0),
                    next_f32(420.0, 580.0),
                    240.0,
                    140.0,
                ],
                focused: k == 0,
            }
        })
        .collect();
    d8.windows = w64.clone();
    d8.runner.set_window_rects(&d8.windows);
    d8.tick(FRAME_MS);

    for round in 0usize..16 {
        let ts = d8.now_ms;
        for (k, w) in w64.iter_mut().enumerate() {
            let d = eight_displays[k / 8];
            w.rect[0] = d[0] + next_f32(180.0, 820.0);
            w.rect[1] = next_f32(380.0, 580.0);
            assert!(d8.runner.push_event(WorldEvent::WindowMoved {
                window_id: w.id,
                rect: w.rect,
                velocity: [next_f32(-900.0, 900.0), next_f32(-900.0, 900.0)],
                timestamp_ms: if round.is_multiple_of(2) {
                    ts
                } else {
                    ts + (k as f64) * 0.5
                },
            }));
        }
        d8.windows = w64.clone();
        d8.runner.set_window_rects(&d8.windows);
        d8.tick(FRAME_MS);
    }
    let peak_8x8 = d8.peak_step_fuel;

    // Remove all 64 windows and let all 8 displays re-settle to verify 100% conservation.
    d8.windows.clear();
    d8.runner.set_window_rects(&[]);
    d8.settle(50.0);
    assert_eq!(d8.wake(), WorldWakeState::Idle);
    let d8_after_px = count_warm_sand_720p(&d8.render(1, eight_displays[0], 1.0));
    let conserve_ratio = d8_after_px as f32 / d8_before_px.max(1) as f32;
    assert!(
        conserve_ratio >= 0.90,
        "8-display random teleport storm must conserve sand grains ({d8_after_px}/{d8_before_px} = {:.1}%)",
        conserve_ratio * 100.0
    );

    // 3. Full settled piles across 4 displays (1080p) x 16 windows random teleports.
    let four_1080: Vec<[f32; 4]> = (0..4)
        .map(|i| [(i as f32) * 1920.0, 0.0, 1920.0, 1080.0])
        .collect();
    let mut d4 = Desk::new(built_in_factory(), &four_1080, &[]);
    d4.settle(50.0);
    assert_eq!(d4.wake(), WorldWakeState::Idle);

    let mut w4x16: Vec<AnonymizedWindowRect> = (0..64)
        .map(|k| {
            let d = four_1080[k / 16];
            AnonymizedWindowRect {
                id: 900 + k as u64,
                rect: [
                    d[0] + next_f32(460.0, 1180.0),
                    next_f32(720.0, 920.0),
                    280.0,
                    160.0,
                ],
                focused: k == 0,
            }
        })
        .collect();
    d4.windows = w4x16.clone();
    d4.runner.set_window_rects(&d4.windows);
    d4.tick(FRAME_MS);

    for round in 0usize..16 {
        let ts = d4.now_ms;
        for (k, w) in w4x16.iter_mut().enumerate() {
            let d = four_1080[k / 16];
            w.rect[0] = d[0] + next_f32(400.0, 1240.0);
            w.rect[1] = next_f32(660.0, 920.0);
            assert!(d4.runner.push_event(WorldEvent::WindowMoved {
                window_id: w.id,
                rect: w.rect,
                velocity: [next_f32(-900.0, 900.0), next_f32(-900.0, 900.0)],
                timestamp_ms: if round.is_multiple_of(2) {
                    ts
                } else {
                    ts + (k as f64) * 0.5
                },
            }));
        }
        d4.windows = w4x16.clone();
        d4.runner.set_window_rects(&d4.windows);
        d4.tick(FRAME_MS);
    }
    let peak_4x16 = d4.peak_step_fuel;

    println!(
        "hourglass settled-pile random teleports: 8x1={peak_8x1}, 8x8={peak_8x8} (conserved {:.1}%), 4x16={peak_4x16} / {declared_fuel}",
        conserve_ratio * 100.0
    );
    let overall_peak = peak_8x1.max(peak_8x8).max(peak_4x16);
    assert!(
        overall_peak * 100 <= declared_fuel * 75,
        "settled-pile random teleport peak step fuel ({overall_peak}) must stay <= 75% of {declared_fuel}"
    );
}

#[test]
fn hourglass_multiseed_varied_size_settled_pile_teleport_drag_storms() {
    let declared_fuel = named("hourglass")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    assert!(
        declared_fuel <= MAX_WASM_FUEL_PER_FRAME,
        "declared fuel ({declared_fuel}) must never exceed {MAX_WASM_FUEL_PER_FRAME}"
    );

    let count_warm_sand_720p = |snap: &OutputSnapshot| -> usize {
        let px = render_snapshot_pixels(
            snap,
            RenderTier::Cpu,
            [640, 360],
            Transform3D::scale(0.5, 0.5, 1.0),
        );
        px.as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(idx, c)| {
                let y = idx / 640;
                y >= 37 && c[0] > 180 && c[0] > c[2].saturating_add(30)
            })
            .count()
    };

    for (label, n_displays, wins_per_disp, seeds) in [
        (
            "1x4",
            1usize,
            4usize,
            [0x1111_2222_u32, 0xaaaa_5555, 0xdead_beef],
        ),
        ("2x4", 2, 4, [0x2222_3333, 0xbbbb_6666, 0xcafe_babe]),
        ("2x8", 2, 8, [0x3333_4444, 0xcccc_7777, 0xface_feed]),
        ("8x8", 8, 8, [0x4444_5555, 0xdddd_8888, 0x9999_1337]),
    ] {
        let displays: Vec<[f32; 4]> = (0..n_displays)
            .map(|i| [(i as f32) * 1280.0, 0.0, 1280.0, 720.0])
            .collect();
        let total_wins = n_displays * wins_per_disp;
        let mut worst_peak = 0u64;

        for (seed_idx, &seed_init) in seeds.iter().enumerate() {
            let mut rng = seed_init;
            let mut next_u32 = || -> u32 {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                rng
            };
            let mut next_f32 = |lo: f32, hi: f32| -> f32 {
                let t = (next_u32() & 0xffff) as f32 / 65535.0;
                lo + (hi - lo) * t
            };

            let mut desk = Desk::new(built_in_factory(), &displays, &[]);
            desk.settle(50.0);
            assert_eq!(desk.wake(), WorldWakeState::Idle);
            let before_px = if seed_idx == 0 {
                count_warm_sand_720p(&desk.render(1, displays[0], 1.0))
            } else {
                0
            };

            let mut wins: Vec<AnonymizedWindowRect> = (0..total_wins)
                .map(|k| {
                    let ox = (k / wins_per_disp) as f32 * 1280.0;
                    let w = next_f32(120.0, 880.0);
                    let h = next_f32(80.0, 480.0);
                    AnonymizedWindowRect {
                        id: 1_000 + k as u64,
                        rect: [
                            ox + next_f32(40.0, (1240.0 - w).max(40.0)),
                            next_f32(90.0, (700.0 - h).max(90.0)),
                            w,
                            h,
                        ],
                        focused: k == 0,
                    }
                })
                .collect();
            desk.windows = wins.clone();
            desk.runner.set_window_rects(&desk.windows);
            desk.tick(FRAME_MS);

            // Mix multi-step distinct-timestamp drag bursts, rapid resizes, and
            // teleports directly across the full settled 720p piles!
            for round in 0usize..24 {
                let ts = desk.now_ms;
                let sub_moves = if round.is_multiple_of(3) { 3usize } else { 1 };
                for sub in 0usize..sub_moves {
                    for (k, win) in wins.iter_mut().enumerate() {
                        let ox = (k / wins_per_disp) as f32 * 1280.0;
                        if round.is_multiple_of(2) {
                            // Teleport + varied resize directly over the settled cone.
                            let w = next_f32(140.0, 920.0);
                            let h = next_f32(90.0, 500.0);
                            win.rect = [
                                ox + next_f32(60.0, (1220.0 - w).max(60.0)),
                                next_f32(100.0, (700.0 - h).max(100.0)),
                                w,
                                h,
                            ];
                        } else {
                            // Fast drag step.
                            let dx = next_f32(-180.0, 180.0);
                            let dy = next_f32(-140.0, 140.0);
                            win.rect[0] = (win.rect[0] + dx)
                                .clamp(ox + 20.0, (ox + 1260.0 - win.rect[2]).max(ox + 20.0));
                            win.rect[1] =
                                (win.rect[1] + dy).clamp(80.0, (710.0 - win.rect[3]).max(80.0));
                        }
                        let event_ts = if sub_moves > 1 {
                            ts + (sub as f64) * 3.0 + (k as f64) * 0.25
                        } else {
                            ts + (k as f64)
                        };
                        let _ = desk.runner.push_event(WorldEvent::WindowMoved {
                            window_id: win.id,
                            rect: win.rect,
                            velocity: [next_f32(-900.0, 900.0), next_f32(-900.0, 900.0)],
                            timestamp_ms: event_ts,
                        });
                    }
                }
                desk.windows = wins.clone();
                desk.runner.set_window_rects(&desk.windows);
                desk.tick(FRAME_MS);
            }

            worst_peak = worst_peak.max(desk.peak_step_fuel);

            if seed_idx == 0 {
                desk.windows.clear();
                desk.runner.set_window_rects(&[]);
                desk.settle(50.0);
                assert_eq!(desk.wake(), WorldWakeState::Idle);
                let after_px = count_warm_sand_720p(&desk.render(1, displays[0], 1.0));
                let ratio = after_px as f32 / before_px.max(1) as f32;
                assert!(
                    ratio >= 0.90,
                    "{label}: multi-seed varied-size storm must conserve sand ({after_px}/{before_px} = {:.1}%)",
                    ratio * 100.0
                );
            }
        }

        println!(
            "hourglass multiseed varied-size storm ({label}): peak_step_fuel={worst_peak} / {declared_fuel} ({:.1}%)",
            worst_peak as f64 * 100.0 / declared_fuel as f64
        );
        assert!(
            worst_peak * 100 <= declared_fuel * 75,
            "{label} multi-seed varied-size storm peak ({worst_peak}) must stay <= 75% of {declared_fuel}"
        );
    }
}

#[test]
fn hourglass_fractional_scale_150_percent_keeps_settled_sand_without_resetting() {
    let announced = [0.0, 0.0, 1_707.0, 960.0];
    let rendered = [0.0, 0.0, 2_560.0 / 1.5, 960.0];
    let mut desk = Desk::new(built_in_factory(), &[announced], &[]);
    desk.settle(50.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    let snap = desk.render(1, rendered, 1.5);
    assert_clean_stats(&snap, "fractional-150-settled");
    assert!(!snap.decorations.is_empty());

    // If render had reset the cabinet on the fractional viewport, stepping would
    // immediately wake the sand pour again instead of remaining Idle.
    desk.tick(FRAME_MS);
    assert_eq!(
        desk.wake(),
        WorldWakeState::Idle,
        "150% fractional-scale render must not reset the settled sand cabinet"
    );
    let again = desk.render(1, rendered, 1.5);
    assert_clean_stats(&again, "fractional-150-again");
    assert_eq!(snap.decorations.len(), again.decorations.len());
}
