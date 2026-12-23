//! Deterministic World-VM tests for the self-contained Lantern Theatre
//! (`themes/lantern-theatre/`) Theme Bundle 2.0 package:
//! - BuiltIn vs ExternalRepository (`STRICT_UNTRUSTED`) byte-for-byte parity.
//! - Articulated heron tracking pointer movement, turning cleanly, and settling
//!   to `WorldWakeState::Idle` with zero idle wakeups.
//! - Smooth pointer-withhold & restore gliding (never snapping to `[0, 0]`) and
//!   `dt <= 0` / huge `dt` safety.
//! - Fresh-module cold-first-render fuel under 64 windows + 4 displays.
//! - HiDPI vector tile cap (`<= 2048` device px, zero downsampling up to 3x on
//!   1920x1080 and 2560x1440) and fill budget (`<= 6` outputs at 640x360 with
//!   `stripped_over_budget == 0` and no miter strokes).
//! - Tier 0 CPU / Tier 1 GLES3 / Tier 2 Vulkan rendering + 2x HiDPI fidelity.
//! - Accessibility override (`reduce_motion`, `high_contrast`, `screen_effects_off`,
//!   `ExclusiveLock`) silence & automatic resume.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{bundle::WASM_PAGE_BYTES, named, AssetDecodeBudgets};
use seeddesk_scene::{
    CornerSpec, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree,
    StrokeJoin, TileCacheHint, Transform3D, VectorFill,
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

const THEME_NAME: &str = "lantern-theatre";
const FULL_HD: [f32; 4] = [0.0, 0.0, 1920.0, 1080.0];
const DESIGN: [f32; 4] = [0.0, 0.0, 1280.0, 720.0];
const FRAME_MS: f64 = 1_000.0 / 144.0;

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
    let prepared = prepare_shipped_bundle(THEME_NAME, &worker(), &mut cpu_renderer())
        .expect("lantern-theatre built-in bundle prepares cleanly");
    assert_eq!(prepared.trust, WasmTrustContext::BuiltInTheme);
    assert!(prepared.module.is_none());
    assert!(prepared.materials.is_empty());
    assert!(prepared.assets.is_empty());
    assert!(prepared.readability_normal.reads());
    assert!(prepared.readability_high_contrast.reads());
    prepared
        .world_module
        .expect("lantern-theatre prepares as WorldVmFactory")
}

fn external_factory(sighted: bool) -> WorldVmFactory {
    let compiled = shipped_theme_wasm(THEME_NAME).unwrap();
    let mut theme = named(THEME_NAME).unwrap();
    let wasm = theme.bundle.as_mut().and_then(|b| b.wasm.as_mut()).unwrap();
    wasm.sha256 = compiled.sha256.to_owned();
    wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let source = shipped_bundle_source(THEME_NAME).expect("lantern-theatre bundle source");
    let trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted,
    };
    let prepared =
        ThemeBundleLoader::prepare(theme, trust, &source, &worker(), &mut cpu_renderer()).expect(
            "lantern-theatre must prepare identically under ExternalRepository STRICT_UNTRUSTED",
        );
    assert_eq!(prepared.trust, trust);
    prepared
        .world_module
        .expect("external lantern-theatre world module")
}

fn world_policy(
    a11y: AccessibilityOverrides,
    plane: SandboxPlanePolicy,
    pointer_withheld: bool,
) -> WorldPolicy {
    WorldPolicy {
        accessibility: a11y,
        plane_policy: plane,
        pointer_withheld,
        allow_window_geometry: true,
        ..WorldPolicy::default()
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
        "{context}: forbidden kind drops"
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
        "{context}: lantern-theatre must draw strictly on Background"
    );
}

/// Computes the exact clipped fill area ratio (sum of on-screen node AABB areas / output area),
/// matching `sanitize_decorations`'s `SANDBOX_FRAME_FILL_OUTPUTS` accounting.
fn fill_ratio(snap: &OutputSnapshot) -> f32 {
    let vp = snap.request.viewport;
    let output = RectF::new(0.0, 0.0, vp.width, vp.height);
    let total_area: f32 = snap
        .decorations
        .iter()
        .filter_map(|dec| {
            let bounds = dec.node.kind.local_bounds()?.intersect(output)?;
            Some(bounds.width * bounds.height)
        })
        .sum();
    total_area / (vp.width * vp.height)
}

/// Extracts the heron's lower vermilion beak (`TRIM` = `#f88234`) centre from `snap`:
/// it is the last `VectorPath` emitted in `draw_heron` (filled in `#f88234`, 4 commands),
/// providing an exact geometric probe of where the heron is standing and aiming.
fn beak_center(snap: &OutputSnapshot) -> [f32; 2] {
    let paths = snap.vector_paths();
    let beak = paths
        .iter()
        .rev()
        .find(|vp| {
            vp.commands.len() == 4
                && matches!(
                    vp.fill,
                    Some(VectorFill::Solid(c))
                        if (c.0[0] * 255.0 - 248.0).abs() < 2.0
                            && (c.0[1] * 255.0 - 130.0).abs() < 2.0
                            && (c.0[2] * 255.0 - 52.0).abs() < 2.0
                )
        })
        .expect("expected heron lower beak vector path in snapshot");
    let b = beak.bounds;
    [b.x + b.width * 0.5, b.y + b.height * 0.5]
}

/// Extracts the heron's luminous eye centre (the last 4 `SdfBox` nodes in `draw_heron` are
/// socket/iris/pupil/glint; the sun-gold iris sits at `len - 3`).
fn eye_center(snap: &OutputSnapshot) -> [f32; 2] {
    let eye = snap
        .decorations
        .iter()
        .rev()
        .nth(2)
        .expect("expected heron eye SdfBox");
    let bounds = eye
        .node
        .kind
        .local_bounds()
        .expect("eye SdfBox has local bounds");
    [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ]
}

fn dist2(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

struct StageHarness {
    runner: WorldVmRunner,
    now: f64,
}

impl StageHarness {
    fn new(factory: WorldVmFactory, displays: &[[f32; 4]], pointer_withheld: bool) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(world_policy(
            AccessibilityOverrides::default(),
            SandboxPlanePolicy::Normal,
            pointer_withheld,
        ));
        runner.install(Some(factory));
        for (idx, &bounds) in displays.iter().enumerate() {
            assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id: (idx + 1) as u32,
                bounds,
                scale: 1.0,
            }));
        }
        let mut harness = Self {
            runner,
            now: 1_000.0,
        };
        harness.tick(0.0);
        harness
    }

    fn tick(&mut self, dt_ms: f64) {
        self.now += dt_ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn move_pointer(&mut self, pos: [f32; 2], dt_ms: f64) {
        self.now += dt_ms;
        assert!(self.runner.push_event(WorldEvent::PointerMoved {
            pos,
            vel: [0.0, 0.0],
            timestamp_ms: self.now,
        }));
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    fn settle(&mut self, step_ms: f64) -> f64 {
        let start = self.now;
        while self.wake() != WorldWakeState::Idle {
            assert_eq!(self.wake(), WorldWakeState::Immediate);
            self.tick(step_ms);
            assert!(
                self.now - start < 15_000.0,
                "lantern-theatre rig never settled to Idle (start={start}, now={}, calls={:?})",
                self.now,
                self.runner.call_counts()
            );
        }
        self.now - start
    }

    fn render_on(&self, output_id: u32, bounds: [f32; 4], scale: f32) -> Arc<OutputSnapshot> {
        self.runner.request_output_render(
            output_id,
            WorldRenderRequest {
                viewport: RectF::new(bounds[0], bounds[1], bounds[2], bounds[3]),
                scale_factor: scale,
                protected: HostProtectedZones::default(),
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        let snap = self
            .runner
            .latest_snapshot(output_id)
            .expect("expected lantern-theatre snapshot");
        assert_clean_stats(&snap, "render_on");
        snap
    }
}

fn render_decorations_pixels(
    decorations: &[crate::sandbox::EmittedDecoration],
    tier: RenderTier,
    size: [u32; 2],
    transform: Transform3D,
) -> Vec<u8> {
    let mut tree = SceneTree::new(SceneId(0x4c41_4e54));
    let mut children = Vec::with_capacity(decorations.len());
    for dec in decorations {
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

fn render_snapshot_pixels(
    snap: &OutputSnapshot,
    tier: RenderTier,
    size: [u32; 2],
    transform: Transform3D,
) -> Vec<u8> {
    render_decorations_pixels(&snap.decorations, tier, size, transform)
}

fn pixel_rgba(pixels: &[u8], width: u32, pos: [f32; 2]) -> [u8; 4] {
    let x = pos[0].round().max(0.0) as u32;
    let y = pos[1].round().max(0.0) as u32;
    let idx = ((y * width + x) * 4) as usize;
    [
        pixels[idx],
        pixels[idx + 1],
        pixels[idx + 2],
        pixels[idx + 3],
    ]
}

fn rgb_l1_diff(a: [u8; 4], b: [u8; 4]) -> u32 {
    a[0].abs_diff(b[0]) as u32 + a[1].abs_diff(b[1]) as u32 + a[2].abs_diff(b[2]) as u32
}

#[test]
fn lantern_theatre_built_in_and_external_repository_parity_and_tight_limits() {
    let compiled = shipped_theme_wasm(THEME_NAME)
        .expect("lantern-theatre ships a compiled Rust WASM module via seeddesk-theme-wasm");
    let interface = read_interface(compiled.bytes).expect("valid compiled WASM module");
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
    assert!(
        compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes,
        "lantern-theatre.wasm ({} bytes) must fit STRICT_UNTRUSTED",
        compiled.bytes.len()
    );
    assert!(
        compiled.bytes.len() < 64 * 1024,
        "lantern-theatre.wasm ({} bytes) should stay compact",
        compiled.bytes.len()
    );

    let theme = named(THEME_NAME).expect("lantern-theatre parses");
    let bundle = theme.bundle.as_ref().expect("lantern-theatre has bundle");
    assert_eq!(bundle.bundle_schema, BUNDLE_SCHEMA);
    assert!(bundle.assets.is_empty() && bundle.materials.is_empty());
    let wasm = bundle
        .wasm
        .as_ref()
        .expect("lantern-theatre has bundle.wasm");
    assert!(wasm.sha256.is_empty(), "built-in wasm omits sha256");
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert!(
        wasm.max_memory_bytes <= 1_048_576,
        "max_memory_bytes {} exceeds 1 MiB",
        wasm.max_memory_bytes
    );
    assert!(
        wasm.max_fuel_per_frame <= 2_000_000,
        "max_fuel_per_frame {} exceeds 2M cap",
        wasm.max_fuel_per_frame
    );
    assert!(
        interface.memory_pages <= 4,
        "expected <= 4 linear memory pages, got {}",
        interface.memory_pages
    );
    assert_eq!(
        u64::from(wasm.max_memory_bytes),
        interface.memory_pages as u64 * u64::from(WASM_PAGE_BYTES),
        "max_memory_bytes must be tight to compiled linear memory pages ({} pages)",
        interface.memory_pages
    );

    let bi_factory = built_in_factory();
    let ext_factory = external_factory(true);
    assert_eq!(
        bi_factory.config().max_fuel_per_frame,
        ext_factory.config().max_fuel_per_frame
    );
    assert_eq!(
        bi_factory.config().max_memory_bytes,
        ext_factory.config().max_memory_bytes
    );

    let mut bi = StageHarness::new(bi_factory, &[FULL_HD], false);
    let mut ext = StageHarness::new(ext_factory, &[FULL_HD], false);

    // Compare across neutral start, right walk, mid-stride, reversal left, and settled rest.
    let check_parity = |bi: &StageHarness, ext: &StageHarness, label: &str| {
        let s_bi = bi.render_on(1, FULL_HD, 1.0);
        let s_ext = ext.render_on(1, FULL_HD, 1.0);
        assert!(!s_bi.decorations.is_empty(), "{label}");
        assert_eq!(
            decoration_signature(&s_bi),
            decoration_signature(&s_ext),
            "{label}: BuiltIn and ExternalRepository must emit identical decorations"
        );
        assert_eq!(s_bi.stats, s_ext.stats, "{label}: identical stats");
        assert_eq!(s_bi.fuel_used, s_ext.fuel_used, "{label}: identical fuel");
        assert_eq!(bi.wake(), ext.wake(), "{label}: identical wake_state");
    };

    check_parity(&bi, &ext, "neutral-start");

    bi.move_pointer([1_680.0, 280.0], FRAME_MS);
    ext.move_pointer([1_680.0, 280.0], FRAME_MS);
    for step in 0..8 {
        bi.tick(4.0 * FRAME_MS);
        ext.tick(4.0 * FRAME_MS);
        check_parity(&bi, &ext, &format!("walk-right-{step}"));
    }

    bi.move_pointer([240.0, 260.0], FRAME_MS);
    ext.move_pointer([240.0, 260.0], FRAME_MS);
    for step in 0..8 {
        bi.tick(4.0 * FRAME_MS);
        ext.tick(4.0 * FRAME_MS);
        check_parity(&bi, &ext, &format!("turn-left-{step}"));
    }

    bi.settle(FRAME_MS);
    ext.settle(FRAME_MS);
    check_parity(&bi, &ext, "settled-left");

    println!(
        "lantern-theatre.wasm: {} bytes, {} pages ({} bytes declared)",
        compiled.bytes.len(),
        interface.memory_pages,
        wasm.max_memory_bytes
    );
}

#[test]
fn lantern_theatre_follows_pointer_turns_and_settles_to_idle_with_zero_wakeups() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&wakes);
    let mut desk = StageHarness::new(built_in_factory(), &[FULL_HD], false);
    desk.runner.set_waker(Some(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    })));

    // 1. Cold start without pointer input starts already settled at serene neutral pose (Idle).
    let neutral = desk.render_on(1, FULL_HD, 1.0);
    let neutral_beak = beak_center(&neutral);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let idle_calls = desk.runner.call_counts();
    let idle_wakes = wakes.load(Ordering::SeqCst);
    for _ in 0..500 {
        desk.tick(1_000.0);
    }
    assert_eq!(
        desk.runner.call_counts(),
        idle_calls,
        "neutral resting stage must burn zero idle steps"
    );
    assert_eq!(wakes.load(Ordering::SeqCst), idle_wakes);

    // 2. Move pointer far right -> wakes immediately, walks & aims rightward, settles to Idle.
    desk.move_pointer([1_720.0, 280.0], 16.0);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    desk.tick(240.0);
    let mid_right = desk.render_on(1, FULL_HD, 1.0);
    let mid_right_beak = beak_center(&mid_right);
    assert!(
        mid_right_beak[0] > neutral_beak[0] + 15.0,
        "heron should advance/reach right toward pointer: neutral={neutral_beak:?}, mid={mid_right_beak:?}"
    );
    desk.settle(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let settled_right = desk.render_on(1, FULL_HD, 1.0);
    let right_beak = beak_center(&settled_right);
    assert!(
        right_beak[0] > mid_right_beak[0] + 50.0,
        "heron should walk further right before settling: mid={mid_right_beak:?}, settled={right_beak:?}"
    );

    // Zero idle wakeups once settled at right target.
    let settled_calls = desk.runner.call_counts();
    let settled_wakes = wakes.load(Ordering::SeqCst);
    for _ in 0..500 {
        desk.tick(1_000.0);
    }
    assert_eq!(desk.runner.call_counts(), settled_calls);
    assert_eq!(wakes.load(Ordering::SeqCst), settled_wakes);

    // 3. Reverse pointer far left -> turns cleanly and walks left, then settles to Idle.
    desk.move_pointer([180.0, 260.0], 16.0);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    // Sample intermediate turn frames (including facing crossing 0.0) to ensure crisp valid geometry.
    for _ in 0..25 {
        desk.tick(20.0);
        let snap = desk.render_on(1, FULL_HD, 1.0);
        for vp in snap.vector_paths() {
            let req = VectorRasterRequest {
                commands: vp.commands,
                fill: vp.fill,
                stroke: vp.stroke,
                fill_rule: vp.fill_rule,
                scale: 1.0,
            };
            vector_tile_layout(&req).expect("mid-turn vector path must never be degenerate");
        }
    }
    desk.settle(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let settled_left = desk.render_on(1, FULL_HD, 1.0);
    let left_beak = beak_center(&settled_left);
    let left_eye = eye_center(&settled_left);
    assert!(
        left_beak[0] < neutral_beak[0] - 200.0,
        "heron should walk far left: left={left_beak:?}, neutral={neutral_beak:?}"
    );
    assert!(
        left_beak[0] < left_eye[0],
        "heron beak should point left of its eye when facing left: beak={left_beak:?}, eye={left_eye:?}"
    );

    // 4. Refresh-rate independence (60 Hz vs 144 Hz vs 240 Hz reach the same pose in 2.5 s).
    let sample_at_hz = |hz: usize| -> [f32; 2] {
        let mut h = StageHarness::new(built_in_factory(), &[DESIGN], false);
        let dt = 1_000.0 / hz as f64;
        h.move_pointer([1_120.0, 220.0], dt);
        for _ in 0..(hz * 5 / 2) {
            h.tick(dt);
        }
        beak_center(&h.render_on(1, DESIGN, 1.0))
    };
    let at_60 = sample_at_hz(60);
    let at_144 = sample_at_hz(144);
    let at_240 = sample_at_hz(240);
    assert!(
        dist2(at_60, at_144) < 3.0 && dist2(at_144, at_240) < 3.0,
        "refresh-rate independent motion: 60Hz={at_60:?}, 144Hz={at_144:?}, 240Hz={at_240:?}"
    );
}

#[test]
fn lantern_theatre_pointer_withhold_restore_and_dt_zero_glide_smoothly() {
    let normal = AccessibilityOverrides::default();
    let mut neutral_ref = StageHarness::new(built_in_factory(), &[FULL_HD], true);
    neutral_ref.settle(FRAME_MS);
    let neutral_snap = neutral_ref.render_on(1, FULL_HD, 1.0);
    let neutral_beak = beak_center(&neutral_snap);

    let mut desk = StageHarness::new(built_in_factory(), &[FULL_HD], false);
    // Walk to far right with live pointer.
    desk.move_pointer([1_760.0, 320.0], 16.0);
    for _ in 0..45 {
        desk.tick(16.0);
    }
    let live_before_withhold = desk.render_on(1, FULL_HD, 1.0);
    let live_beak = beak_center(&live_before_withhold);
    assert!(live_beak[0] > neutral_beak[0] + 80.0);

    // 1. Withhold pointer (e.g. OSK / approval card / private field) -> must glide, not snap to [0, 0].
    desk.runner
        .set_policy(world_policy(normal, SandboxPlanePolicy::Normal, true));
    desk.tick(16.0);
    let withheld_16ms = desk.render_on(1, FULL_HD, 1.0);
    let withheld_beak_16ms = beak_center(&withheld_16ms);
    let jump_16ms = dist2(live_beak, withheld_beak_16ms);
    assert!(
        jump_16ms < 16.0,
        "withholding pointer snapped heron beak by {jump_16ms:.2} px in 16 ms"
    );

    // Continue gliding while withheld: must never veer toward [0, 0] top-left corner,
    // and must settle cleanly to the exact neutral resting pose + Idle.
    for _ in 0..40 {
        desk.tick(25.0);
        let b = beak_center(&desk.render_on(1, FULL_HD, 1.0));
        assert!(
            b[0] > 400.0 && b[1] > 100.0,
            "withheld heron must glide toward neutral, never toward [0, 0]: {b:?}"
        );
    }
    desk.settle(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let settled_withheld = desk.render_on(1, FULL_HD, 1.0);
    let settled_beak = beak_center(&settled_withheld);
    assert!(
        dist2(settled_beak, neutral_beak) < 1.5,
        "withheld heron should return to neutral pose: got {settled_beak:?}, neutral={neutral_beak:?}"
    );

    // 2. Restore pointer at far-left on dt == 0.0 -> zero snap on dt == 0, still wakes next frame!
    desk.runner
        .set_policy(world_policy(normal, SandboxPlanePolicy::Normal, false));
    desk.move_pointer([140.0, 200.0], 0.0);
    assert_eq!(
        desk.wake(),
        WorldWakeState::Immediate,
        "pointer move at dt == 0 must schedule next wake rather than staying idle"
    );
    let restored_dt0 = desk.render_on(1, FULL_HD, 1.0);
    let restored_beak_dt0 = beak_center(&restored_dt0);
    assert!(
        dist2(settled_beak, restored_beak_dt0) < 0.01,
        "dt == 0 pointer restore must never snap: before={settled_beak:?}, dt0={restored_beak_dt0:?}"
    );

    // 16 ms later: glides smoothly from neutral toward restored left pointer.
    desk.tick(16.0);
    let restored_16ms = desk.render_on(1, FULL_HD, 1.0);
    let restored_beak_16ms = beak_center(&restored_16ms);
    let restore_jump = dist2(restored_beak_dt0, restored_beak_16ms);
    assert!(
        restore_jump < 16.0,
        "restoring pointer snapped heron by {restore_jump:.2} px in 16 ms"
    );

    // Repeated same-timestamp events (dt == 0) never snap or quarantine.
    desk.move_pointer([120.0, 180.0], 0.0);
    let same_ts = desk.render_on(1, FULL_HD, 1.0);
    assert!(dist2(restored_beak_16ms, beak_center(&same_ts)) < 0.01);

    // 3. Huge dt jump during active motion settles cleanly with zero NaN/Inf.
    desk.tick(3_600_000.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let after_huge_dt = desk.render_on(1, FULL_HD, 1.0);
    let huge_beak = beak_center(&after_huge_dt);
    assert!(huge_beak[0].is_finite() && huge_beak[1].is_finite());
    assert!(huge_beak[0] < neutral_beak[0] - 150.0);

    // 4. Waking after a 1-hour idle must start smoothly at that instant without teleporting.
    desk.move_pointer([1_760.0, 300.0], 3_600_000.0);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    let after_idle_wake = desk.render_on(1, FULL_HD, 1.0);
    assert!(
        dist2(huge_beak, beak_center(&after_idle_wake)) < 0.01,
        "waking after long idle must not teleport the heron"
    );
}

#[test]
fn lantern_theatre_cold_first_render_fuel_with_64_windows_and_4_displays() {
    let displays = [
        [-1_920.0, 0.0, 1_920.0, 1_080.0],
        [0.0, 0.0, 1_920.0, 1_080.0],
        [1_920.0, 0.0, 1_920.0, 1_080.0],
        [0.0, 1_080.0, 1_920.0, 1_080.0],
    ];
    let windows: Vec<AnonymizedWindowRect> = (0..64)
        .map(|k| {
            let d = displays[k % 4];
            let local = k / 4;
            AnonymizedWindowRect {
                id: 100 + k as u64,
                rect: [
                    d[0] + 60.0 + (local % 4) as f32 * 420.0,
                    d[1] + 60.0 + (local / 4) as f32 * 220.0,
                    320.0,
                    180.0,
                ],
                focused: k == 0,
            }
        })
        .collect();

    // Fresh runner & fresh factory: measures true cold-first-render `wasmi` lazy translation fuel!
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(world_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        false,
    ));
    runner.install(Some(built_in_factory()));
    for (idx, &bounds) in displays.iter().enumerate() {
        assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: (idx + 1) as u32,
            bounds,
            scale: 1.0,
        }));
    }
    runner.set_window_rects(&windows);
    // Emit 64 simultaneous WindowMoved events sharing one timestamp + a pointer move on display 2.
    for win in &windows {
        assert!(runner.push_event(WorldEvent::WindowMoved {
            window_id: win.id,
            rect: [
                win.rect[0] + 12.0,
                win.rect[1] + 8.0,
                win.rect[2],
                win.rect[3]
            ],
            velocity: [12.0, 8.0],
            timestamp_ms: 1_000.0,
        }));
    }
    assert!(runner.push_event(WorldEvent::PointerMoved {
        pos: [1_640.0, 260.0],
        vel: [20.0, -5.0],
        timestamp_ms: 1_000.0,
    }));

    runner.advance(1_000.0);
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    let cold_step_fuel = runner.step_fuel_used();

    // VERY FIRST `world_render_output` on this fresh module instance!
    runner.request_output_render(
        2,
        WorldRenderRequest {
            viewport: RectF::new(
                displays[1][0],
                displays[1][1],
                displays[1][2],
                displays[1][3],
            ),
            scale_factor: 1.0,
            protected: HostProtectedZones::default(),
        },
    );
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    let cold_first_snap = runner.latest_snapshot(2).expect("cold first render");
    assert_clean_stats(&cold_first_snap, "cold-first-render");
    let cold_first_render_fuel = cold_first_snap.fuel_used;

    // Advance and render all 4 displays to verify warm render fuel & multi-output isolation.
    for step in 1..=60 {
        runner.advance(1_000.0 + step as f64 * 16.0);
    }
    runner.wait_idle();
    let warm_step_fuel = runner.step_fuel_used();

    let mut warm_max_render_fuel = 0u64;
    let mut beaks = [[0.0f32; 2]; 4];
    for (idx, &d) in displays.iter().enumerate() {
        let oid = (idx + 1) as u32;
        runner.request_output_render(
            oid,
            WorldRenderRequest {
                viewport: RectF::new(d[0], d[1], d[2], d[3]),
                scale_factor: 1.0,
                protected: HostProtectedZones::default(),
            },
        );
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None);
        let snap = runner.latest_snapshot(oid).expect("display snapshot");
        assert_clean_stats(&snap, &format!("display-{oid}"));
        warm_max_render_fuel = warm_max_render_fuel.max(snap.fuel_used);
        beaks[idx] = beak_center(&snap);
    }

    // Displays 1, 3, and 4 (pointer not on them) stay identically at neutral; display 2 moved right!
    assert!(
        dist2(beaks[0], beaks[2]) < 0.01 && dist2(beaks[0], beaks[3]) < 0.01,
        "idle outputs must share identical neutral pose: {beaks:?}"
    );
    assert!(
        beaks[1][0] > beaks[0][0] + 80.0,
        "active display 2 should track pointer while others stay neutral: {beaks:?}"
    );

    let declared_fuel = named(THEME_NAME)
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    println!(
        "lantern-theatre 64win+4disp fuel: cold_step={cold_step_fuel}, warm_step={warm_step_fuel}, cold_first_render={cold_first_render_fuel}, warm_render={warm_max_render_fuel} (declared={declared_fuel})"
    );
    for (render, fuel) in [
        ("cold first", cold_first_render_fuel),
        ("warm", warm_max_render_fuel),
    ] {
        assert!(
            fuel <= declared_fuel * 3 / 4,
            "{render} render fuel {fuel} exceeds 75% of declared max_fuel_per_frame ({declared_fuel})"
        );
    }
    assert!(
        cold_step_fuel <= declared_fuel * 3 / 4,
        "cold step fuel {cold_step_fuel} exceeds 75% of declared max_fuel_per_frame ({declared_fuel})"
    );
}

#[test]
fn lantern_theatre_hidpi_vector_tiles_and_fill_budget_worst_case() {
    let mut desk = StageHarness::new(built_in_factory(), &[FULL_HD], false);
    desk.move_pointer([1_650.0, 240.0], 16.0);
    for _ in 0..15 {
        desk.tick(20.0);
    }

    // 1. HiDPI tile dimension cap (<= 2048 device px, zero downsampling) on 1920x1080 & 2560x1440 up to 3x.
    let hidpi_displays = [[0.0, 0.0, 1_920.0, 1_080.0], [0.0, 0.0, 2_560.0, 1_440.0]];
    let mut max_tile_side = 0u32;
    for (d_idx, &display) in hidpi_displays.iter().enumerate() {
        for (s_idx, scale) in [1.0_f32, 1.5, 2.0, 3.0].into_iter().enumerate() {
            let oid = (10 + d_idx * 4 + s_idx) as u32;
            let snap = desk.render_on(oid, display, scale);
            let paths = snap.vector_paths();
            assert!(paths.len() > 40, "expected rich paper stage vector paths");
            assert!(paths.len() < MAX_SANDBOX_VECTOR_PATHS_PER_FRAME);
            let cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
            assert!(cmds < MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME);
            for vp in paths {
                if let Some(stroke) = vp.stroke {
                    assert_ne!(
                        stroke.join,
                        StrokeJoin::Miter,
                        "wide strokes must prefer Bevel/Round over Miter"
                    );
                }
                let req = VectorRasterRequest {
                    commands: vp.commands,
                    fill: vp.fill,
                    stroke: vp.stroke,
                    fill_rule: vp.fill_rule,
                    scale,
                };
                let tile = vector_tile_layout(&req).expect("vector path tile layout must succeed");
                let side = tile.width.max(tile.height);
                max_tile_side = max_tile_side.max(side);
                assert!(
                    side <= MAX_VECTOR_TILE_DIMENSION,
                    "tile side {side} exceeded {MAX_VECTOR_TILE_DIMENSION} at {display:?} {scale}x"
                );
                assert_eq!(
                    tile.scale, scale,
                    "path downsampled at {display:?} {scale}x (tile {side}px, got scale {})",
                    tile.scale
                );
            }
        }
    }

    // 2. Fill budget worst-case across 640x360, 1280x720, 1920x1080, 2560x1440, and portrait 480x800.
    let mut peak_fill = 0.0f32;
    let mut peak_nodes = 0usize;
    let mut peak_paths = 0usize;
    let mut peak_cmds = 0usize;
    let layouts = [
        [0.0, 0.0, 640.0, 360.0],
        [0.0, 0.0, 1_280.0, 720.0],
        [0.0, 0.0, 1_920.0, 1_080.0],
        [0.0, 0.0, 2_560.0, 1_440.0],
        [0.0, 0.0, 480.0, 800.0],
    ];
    for (idx, &display) in layouts.iter().enumerate() {
        let mut h = StageHarness::new(built_in_factory(), &[display], false);
        for (phase, ptr) in [
            ("neutral", None),
            ("right", Some([display[2] * 0.9, display[3] * 0.35])),
            ("left", Some([display[2] * 0.1, display[3] * 0.35])),
        ] {
            if let Some(pos) = ptr {
                h.move_pointer(pos, 16.0);
                for _ in 0..8 {
                    h.tick(30.0);
                }
            }
            let snap = h.render_on(1, display, 1.0);
            assert_clean_stats(&snap, &format!("layout-{idx}-{phase}"));
            let ratio = fill_ratio(&snap);
            let paths = snap.vector_paths();
            let cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
            peak_fill = peak_fill.max(ratio);
            peak_nodes = peak_nodes.max(snap.decorations.len());
            peak_paths = peak_paths.max(paths.len());
            peak_cmds = peak_cmds.max(cmds);
            assert!(
                ratio <= 4.0,
                "fill ratio {ratio:.2} exceeded 4.0 (cap {}) on {display:?} ({phase})",
                SANDBOX_FRAME_FILL_OUTPUTS
            );
            assert!(snap.decorations.len() < MAX_SANDBOX_NODES);
            assert!(paths.len() < MAX_SANDBOX_VECTOR_PATHS_PER_FRAME);
            assert!(cmds < MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME);
        }
    }
    println!(
        "lantern-theatre budgets: max_tile_side={max_tile_side}px (<=2048), peak_fill={peak_fill:.2}x (<=6.0), peak_nodes={peak_nodes}, peak_paths={peak_paths}, peak_cmds={peak_cmds}"
    );
}

#[test]
fn lantern_theatre_renders_across_cpu_gles3_and_vulkan_tiers_and_2x_hidpi() {
    let mut desk = StageHarness::new(built_in_factory(), &[[0.0, 0.0, 640.0, 360.0]], false);
    desk.move_pointer([480.0, 120.0], 16.0);
    desk.settle(FRAME_MS);

    let snap_1x = desk.render_on(1, [0.0, 0.0, 640.0, 360.0], 1.0);
    let snap_2x = desk.render_on(2, [0.0, 0.0, 640.0, 360.0], 2.0);
    assert_clean_stats(&snap_1x, "tier-1x");
    assert_clean_stats(&snap_2x, "tier-2x");

    let count_palette = |pixels: &[u8]| -> (usize, usize, usize) {
        let mut warm_amber_sun = 0usize;
        let mut parchment_heron = 0usize;
        let mut dark_ink = 0usize;
        for px in pixels.as_chunks::<4>().0 {
            let [r, g, b, _] = *px;
            if r > 220 && g > 130 && b < 185 {
                warm_amber_sun += 1;
            }
            if r > 235 && g > 225 && b > 195 {
                parchment_heron += 1;
            }
            if r < 60 && g < 45 && b < 70 {
                dark_ink += 1;
            }
        }
        (warm_amber_sun, parchment_heron, dark_ink)
    };

    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let px_1x = render_snapshot_pixels(&snap_1x, tier, [640, 360], Transform3D::IDENTITY);
        let (amber_1x, paper_1x, ink_1x) = count_palette(&px_1x);
        assert!(
            amber_1x > 15_000 && paper_1x > 600 && ink_1x > 15_000,
            "{tier:?} 1x: expected sunset amber ({amber_1x}), parchment heron ({paper_1x}), and dark ink stage ({ink_1x})"
        );

        let px_2x = render_snapshot_pixels(
            &snap_2x,
            tier,
            [1_280, 720],
            Transform3D::scale(2.0, 2.0, 1.0),
        );
        let (amber_2x, paper_2x, ink_2x) = count_palette(&px_2x);
        let paper_ratio = paper_2x as f32 / paper_1x.max(1) as f32;
        assert!(
            (3.4..=4.6).contains(&paper_ratio),
            "{tier:?}: 2x HiDPI heron parchment area should scale ~4x (1x={paper_1x}, 2x={paper_2x}, ratio={paper_ratio:.2}; amber={amber_2x}, ink={ink_2x})"
        );
    }
}

#[test]
fn lantern_theatre_accessibility_overrides_silence_and_resume_cleanly() {
    let normal_a11y = AccessibilityOverrides::default();
    let normal_policy = world_policy(normal_a11y, SandboxPlanePolicy::Normal, false);
    let mut desk = StageHarness::new(built_in_factory(), &[FULL_HD], false);
    let baseline_neutral = desk.render_on(1, FULL_HD, 1.0);
    assert!(!baseline_neutral.decorations.is_empty());

    // 1. Every override (reduce_motion, high_contrast, screen_effects_off, ExclusiveLock)
    //    produces zero decorations, holds Idle, burns zero idle steps, and resumes cleanly.
    for (label, a11y, plane) in [
        (
            "reduce_motion",
            AccessibilityOverrides {
                reduce_motion: true,
                ..normal_a11y
            },
            SandboxPlanePolicy::Normal,
        ),
        (
            "high_contrast",
            AccessibilityOverrides {
                high_contrast: true,
                ..normal_a11y
            },
            SandboxPlanePolicy::Normal,
        ),
        (
            "screen_effects_off",
            AccessibilityOverrides {
                screen_effects_off: true,
                ..normal_a11y
            },
            SandboxPlanePolicy::Normal,
        ),
        (
            "ExclusiveLock",
            normal_a11y,
            SandboxPlanePolicy::ExclusiveLock,
        ),
    ] {
        desk.runner.set_policy(world_policy(a11y, plane, false));
        desk.tick(50.0);
        desk.runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport: RectF::new(0.0, 0.0, 1_920.0, 1_080.0),
                scale_factor: 1.0,
                protected: HostProtectedZones::default(),
            },
        );
        desk.runner.wait_idle();
        assert_eq!(desk.runner.quarantine_reason(), None, "{label}");
        let count = desk
            .runner
            .latest_snapshot(1)
            .map_or(0, |s| s.decorations.len());
        assert_eq!(count, 0, "expected zero decorations under {label}");
        assert_eq!(
            desk.wake(),
            WorldWakeState::Idle,
            "expected Idle wake_state under {label}"
        );

        let steps_while_off = desk.runner.call_counts().steps;
        for _ in 0..40 {
            desk.tick(16.0);
        }
        assert_eq!(
            desk.runner.call_counts().steps,
            steps_while_off,
            "{label} must burn zero idle steps"
        );

        // Clear override -> stage returns cleanly.
        desk.runner.set_policy(normal_policy);
        desk.tick(50.0);
        let resumed = desk.render_on(1, FULL_HD, 1.0);
        assert_eq!(
            decoration_signature(&baseline_neutral),
            decoration_signature(&resumed),
            "stage must return cleanly after {label}"
        );
    }

    // 2. Active walk interrupted by reduce_motion: NEVER calls set_idle() solely for reduce_motion,
    //    stays silent while active, does NOT teleport across the paused gap, and resumes on clear!
    desk.move_pointer([1_740.0, 260.0], 16.0);
    for _ in 0..6 {
        desk.tick(16.0);
    }
    let before_pause_beak = beak_center(&desk.render_on(1, FULL_HD, 1.0));
    assert_eq!(desk.wake(), WorldWakeState::Immediate);

    desk.runner.set_policy(world_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            ..normal_a11y
        },
        SandboxPlanePolicy::Normal,
        false,
    ));
    // Even if a pointer event arrives during reduce_motion, wake_state stays Idle and 0 decorations emit.
    desk.move_pointer([1_760.0, 250.0], 16.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    desk.runner.request_output_render(
        1,
        WorldRenderRequest {
            viewport: RectF::new(0.0, 0.0, 1_920.0, 1_080.0),
            scale_factor: 1.0,
            protected: HostProtectedZones::default(),
        },
    );
    desk.runner.wait_idle();
    assert_eq!(
        desk.runner
            .latest_snapshot(1)
            .map_or(0, |s| s.decorations.len()),
        0
    );

    // Clear reduce_motion after a 4-second pause: MUST immediately wake without any new event
    // and resume smoothly from where it paused (no 4-second teleport!).
    desk.now += 4_000.0;
    desk.runner.set_policy(normal_policy);
    assert_eq!(
        desk.wake(),
        WorldWakeState::Immediate,
        "clearing reduce_motion must immediately resume pending heron walk without an extra event"
    );
    desk.tick(0.0);
    let immediately_resumed_beak = beak_center(&desk.render_on(1, FULL_HD, 1.0));
    assert!(
        dist2(before_pause_beak, immediately_resumed_beak) < 1.0,
        "resuming after reduce_motion pause must not teleport across the 4s gap: before={before_pause_beak:?}, after={immediately_resumed_beak:?}"
    );
    desk.settle(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let final_beak = beak_center(&desk.render_on(1, FULL_HD, 1.0));
    assert!(
        final_beak[0] > before_pause_beak[0] + 100.0,
        "heron should complete its walk after reduce_motion clears: before={before_pause_beak:?}, final={final_beak:?}"
    );

    // 3. Active walk interrupted by screen_effects_off: sleeps while off, auto-resumes on clear!
    desk.move_pointer([160.0, 260.0], 16.0);
    for _ in 0..4 {
        desk.tick(16.0);
    }
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    desk.runner.set_policy(world_policy(
        AccessibilityOverrides {
            screen_effects_off: true,
            ..normal_a11y
        },
        SandboxPlanePolicy::Normal,
        false,
    ));
    desk.tick(16.0);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let off_steps = desk.runner.call_counts().steps;
    for _ in 0..20 {
        desk.tick(16.0);
    }
    assert_eq!(desk.runner.call_counts().steps, off_steps);

    // Clear screen_effects_off -> host triggers wake_for_effects_resume and walk completes!
    desk.runner.set_policy(normal_policy);
    assert_eq!(desk.wake(), WorldWakeState::Immediate);
    desk.settle(FRAME_MS);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let after_effects_resume = beak_center(&desk.render_on(1, FULL_HD, 1.0));
    assert!(
        after_effects_resume[0] < final_beak[0] - 250.0,
        "heron should finish walking left after screen_effects_off clears"
    );
}

#[test]
fn lantern_theatre_heron_joints_breast_and_crown_have_no_winding_holes() {
    let size = [1_280u32, 720u32];
    let mut desk = StageHarness::new(built_in_factory(), &[DESIGN], false);

    for (label, ptr, facing_sign) in [
        ("facing-right", [1_140.0_f32, 285.0], 1.0_f32),
        ("facing-left", [140.0_f32, 285.0], -1.0_f32),
    ] {
        desk.move_pointer(ptr, 16.0);
        desk.settle(FRAME_MS);
        let snap = desk.render_on(1, DESIGN, 1.0);

        // `draw_hanging_lanterns` ends with its final square-corner tassel cord `emit_rect` +
        // tassel bead `SdfBox`; `draw_heron` emits zero square-corner boxes, so `last_rect + 2`
        // isolates the heron cleanly.
        let last_rect = snap
            .decorations
            .iter()
            .rposition(|d| {
                matches!(
                    d.node.kind,
                    NodeKind::SdfBox { corners, .. } if matches!(corners[0], CornerSpec::Square)
                )
            })
            .expect("hanging lanterns emit square-corner cords before draw_heron");
        let heron_start = last_rect + 2;
        let stage_bg = &snap.decorations[..heron_start];
        let heron_decs = &snap.decorations[heron_start..];

        let heron_px =
            render_decorations_pixels(heron_decs, RenderTier::Cpu, size, Transform3D::IDENTITY);
        let full_px = render_snapshot_pixels(&snap, RenderTier::Cpu, size, Transform3D::IDENTITY);
        let bg_px =
            render_decorations_pixels(stage_bg, RenderTier::Cpu, size, Transform3D::IDENTITY);

        // Locate exact brass-pin / waterline / eye landmarks emitted by `draw_heron`.
        let sdf_boxes: Vec<([f32; 2], f32)> = heron_decs
            .iter()
            .filter_map(|d| match d.node.kind {
                NodeKind::SdfBox { bounds, .. } => Some((
                    [
                        bounds.x + bounds.width * 0.5,
                        bounds.y + bounds.height * 0.5,
                    ],
                    bounds.width * 0.5,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            sdf_boxes.len(),
            21,
            "{label}: expected 21 heron SdfBoxes (10 ripples + 2 knees + 2 elbow + 3 shoulder + 4 eye)"
        );

        let (back_glint, _) = sdf_boxes[0];
        let (front_glint, _) = sdf_boxes[5];
        let (back_knee, back_knee_r) = sdf_boxes[10];
        let (front_knee, front_knee_r) = sdf_boxes[11];
        let (elbow, elbow_r) = sdf_boxes[12];
        let (shoulder, shoulder_r) = sdf_boxes[14];
        assert!((back_knee_r - 1.8).abs() < 0.25 && (front_knee_r - 1.8).abs() < 0.25);
        assert!((elbow_r - 4.0).abs() < 0.25);
        assert!((shoulder_r - 7.0).abs() < 0.25);

        // Head parchment ellipse is the 4th-from-last VectorPath in `draw_heron` (38x26 at s=1).
        let heron_paths: Vec<RectF> = heron_decs
            .iter()
            .filter_map(|d| match &d.node.kind {
                NodeKind::VectorPath { bounds, .. } => Some(*bounds),
                _ => None,
            })
            .collect();
        let head_bounds = heron_paths[heron_paths.len() - 4];
        assert!(
            (36.0..=40.0).contains(&head_bounds.width)
                && (24.0..=28.0).contains(&head_bounds.height),
            "{label}: unexpected head parchment ellipse bounds {head_bounds:?}"
        );
        let head = [
            head_bounds.x + head_bounds.width * 0.5,
            head_bounds.y + head_bounds.height * 0.5,
        ];

        // 1. Elbow: sample 8 compass points at r=6.2px (outside r=4 brass pin, inside r=9 elbow
        //    parchment disc, crossing both upper and lower bowed neck fold overlaps).
        for k in 0..8 {
            let angle = std::f32::consts::TAU * k as f32 / 8.0;
            let pt = [elbow[0] + 6.2 * angle.cos(), elbow[1] + 6.2 * angle.sin()];
            let h = pixel_rgba(&heron_px, size[0], pt);
            let f = pixel_rgba(&full_px, size[0], pt);
            let b = pixel_rgba(&bg_px, size[0], pt);
            assert_eq!(
                h[3], 255,
                "{label}: winding hole at elbow sample {k} ({pt:?}): heron={h:?}, full={f:?}, bg={b:?}"
            );
            assert!(
                f[0] > 175 && f[1] > 130 && f[2] > 120 && rgb_l1_diff(f, b) > 30,
                "{label}: elbow sample {k} ({pt:?}) leaked background: full={f:?}, bg={b:?}"
            );
        }

        // 2. Back & front knees: sample 8 compass points at r=3.2px (outside r=1.8 brass pin,
        //    inside r=4.7 knee ellipse, crossing both thigh and shin fold overlaps).
        for (knee_name, knee) in [("back-knee", back_knee), ("front-knee", front_knee)] {
            for k in 0..8 {
                let angle = std::f32::consts::TAU * k as f32 / 8.0;
                let pt = [knee[0] + 3.2 * angle.cos(), knee[1] + 3.2 * angle.sin()];
                let h = pixel_rgba(&heron_px, size[0], pt);
                let f = pixel_rgba(&full_px, size[0], pt);
                assert_eq!(
                    h[3], 255,
                    "{label}: winding hole at {knee_name} sample {k} ({pt:?}): heron={h:?}, full={f:?}"
                );
            }
        }

        // 3. Both ankles (just above each waterline glint where shin, foot, and toe overlap).
        for (ankle_name, glint) in [("back-ankle", back_glint), ("front-ankle", front_glint)] {
            let pt = [glint[0], glint[1] - 4.0];
            let h = pixel_rgba(&heron_px, size[0], pt);
            assert_eq!(
                h[3], 255,
                "{label}: winding hole at {ankle_name} ({pt:?}): heron={h:?}"
            );
        }

        // 4. Breast: body_paper + breast_plume overlap (relative to shoulder = body(15, -21)).
        for (idx, offset) in [
            [31.0 * facing_sign, 21.0],
            [31.0 * facing_sign, 31.0],
            [33.0 * facing_sign, 13.0],
        ]
        .into_iter()
        .enumerate()
        {
            let pt = [shoulder[0] + offset[0], shoulder[1] + offset[1]];
            let h = pixel_rgba(&heron_px, size[0], pt);
            let f = pixel_rgba(&full_px, size[0], pt);
            let b = pixel_rgba(&bg_px, size[0], pt);
            assert_eq!(
                h[3], 255,
                "{label}: winding hole at breast sample {idx} ({pt:?}): heron={h:?}, full={f:?}, bg={b:?}"
            );
            assert!(
                f[0] > 235 && f[1] > 225 && f[2] > 195 && rgb_l1_diff(f, b) > 30,
                "{label}: breast sample {idx} ({pt:?}) is not solid parchment PAPER: full={f:?}, bg={b:?}"
            );
        }

        // 5. Crown & head outline: head ellipse + crown_paper + crest1 + beak_ink overlaps.
        for (name, pt, expect_paper) in [
            ("crown-top", [head[0], head[1] - 10.5], true),
            (
                "crown-aft",
                [head[0] - 4.0 * facing_sign, head[1] - 10.5],
                true,
            ),
            ("head-aft", [head[0] - 10.0 * facing_sign, head[1]], true),
            ("head-fore", [head[0] + 11.0 * facing_sign, head[1]], false),
            (
                "torso-core",
                [shoulder[0] - 15.0 * facing_sign, shoulder[1] + 7.0],
                false,
            ),
        ] {
            let h = pixel_rgba(&heron_px, size[0], pt);
            let f = pixel_rgba(&full_px, size[0], pt);
            let b = pixel_rgba(&bg_px, size[0], pt);
            assert_eq!(
                h[3], 255,
                "{label}: winding hole at {name} ({pt:?}): heron={h:?}, full={f:?}, bg={b:?}"
            );
            if expect_paper {
                assert!(
                    f[0] > 235 && f[1] > 225 && f[2] > 195 && rgb_l1_diff(f, b) > 30,
                    "{label}: {name} ({pt:?}) is not solid parchment PAPER: full={f:?}, bg={b:?}"
                );
            }
        }
    }
}

#[test]
fn lantern_theatre_ultrawide_5120x1440_cold_first_render_fuel_and_budgets() {
    let ultrawide = [0.0_f32, 0.0, 5_120.0, 1_440.0];
    let windows: Vec<AnonymizedWindowRect> = (0..64)
        .map(|k| AnonymizedWindowRect {
            id: 200 + k as u64,
            rect: [
                40.0 + (k % 16) as f32 * 310.0,
                40.0 + (k / 16) as f32 * 340.0,
                280.0,
                220.0,
            ],
            focused: k == 0,
        })
        .collect();

    // Fresh runner & fresh factory: true cold-first-render fuel on 5120x1440 (12 hill/shore chunks).
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(world_policy(
        AccessibilityOverrides::default(),
        SandboxPlanePolicy::Normal,
        false,
    ));
    runner.install(Some(built_in_factory()));
    assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: ultrawide,
        scale: 1.0,
    }));
    runner.set_window_rects(&windows);
    for win in &windows {
        assert!(runner.push_event(WorldEvent::WindowMoved {
            window_id: win.id,
            rect: [
                win.rect[0] + 6.0,
                win.rect[1] + 4.0,
                win.rect[2],
                win.rect[3],
            ],
            velocity: [6.0, 4.0],
            timestamp_ms: 1_000.0,
        }));
    }
    assert!(runner.push_event(WorldEvent::PointerMoved {
        pos: [3_900.0, 420.0],
        vel: [18.0, -4.0],
        timestamp_ms: 1_000.0,
    }));

    runner.advance(1_000.0);
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    let cold_step_fuel = runner.step_fuel_used();

    runner.request_output_render(
        1,
        WorldRenderRequest {
            viewport: RectF::new(ultrawide[0], ultrawide[1], ultrawide[2], ultrawide[3]),
            scale_factor: 1.0,
            protected: HostProtectedZones::default(),
        },
    );
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    let cold_snap = runner.latest_snapshot(1).expect("ultrawide cold render");
    assert_clean_stats(&cold_snap, "ultrawide-cold-first-render");
    let cold_first_render_fuel = cold_snap.fuel_used;

    // Warm render across 1x, 2x, and 3x HiDPI on 5120x1440.
    for step in 1..=30 {
        runner.advance(1_000.0 + step as f64 * 16.0);
    }
    runner.wait_idle();

    let mut warm_render_fuel = 0u64;
    let mut max_tile_side = 0u32;
    let mut max_fill = 0.0f32;
    let mut max_paths = 0usize;
    let mut max_cmds = 0usize;
    let mut max_nodes = 0usize;

    for (idx, scale) in [1.0_f32, 2.0, 3.0].into_iter().enumerate() {
        let oid = (idx + 1) as u32;
        runner.request_output_render(
            oid,
            WorldRenderRequest {
                viewport: RectF::new(ultrawide[0], ultrawide[1], ultrawide[2], ultrawide[3]),
                scale_factor: scale,
                protected: HostProtectedZones::default(),
            },
        );
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None);
        let snap = runner.latest_snapshot(oid).expect("ultrawide warm render");
        assert_clean_stats(&snap, &format!("ultrawide-{scale}x"));
        warm_render_fuel = warm_render_fuel.max(snap.fuel_used);
        max_fill = max_fill.max(fill_ratio(&snap));
        let paths = snap.vector_paths();
        let cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
        max_paths = max_paths.max(paths.len());
        max_cmds = max_cmds.max(cmds);
        max_nodes = max_nodes.max(snap.decorations.len());
        for vp in paths {
            let req = VectorRasterRequest {
                commands: vp.commands,
                fill: vp.fill,
                stroke: vp.stroke,
                fill_rule: vp.fill_rule,
                scale,
            };
            let tile = vector_tile_layout(&req).expect("ultrawide tile layout must succeed");
            let side = tile.width.max(tile.height);
            max_tile_side = max_tile_side.max(side);
            assert!(
                side <= MAX_VECTOR_TILE_DIMENSION,
                "ultrawide {scale}x tile side {side} exceeded {MAX_VECTOR_TILE_DIMENSION}"
            );
            assert_eq!(
                tile.scale, scale,
                "ultrawide {scale}x path downsampled (got scale {})",
                tile.scale
            );
        }
    }

    let declared_fuel = named(THEME_NAME)
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    println!(
        "lantern-theatre 5120x1440 ultrawide: cold_step={cold_step_fuel}, cold_first_render={cold_first_render_fuel}, warm_render={warm_render_fuel} (declared={declared_fuel}), max_tile={max_tile_side}px, fill={max_fill:.2}x, nodes={max_nodes}, paths={max_paths}, cmds={max_cmds}"
    );
    assert!(
        declared_fuel <= 1_200_000,
        "declared max_fuel_per_frame ({declared_fuel}) exceeds 1.2M target"
    );
    assert!(
        cold_first_render_fuel <= declared_fuel * 3 / 4,
        "ultrawide cold first render fuel {cold_first_render_fuel} exceeds 75% of declared max_fuel_per_frame ({declared_fuel})"
    );
    assert!(
        max_fill <= 4.0,
        "ultrawide fill ratio {max_fill:.2}x exceeded 4.0x target"
    );
    assert!(max_paths < MAX_SANDBOX_VECTOR_PATHS_PER_FRAME);
    assert!(max_cmds < MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME);
    assert!(max_nodes < MAX_SANDBOX_NODES);
}

#[test]
fn lantern_theatre_fractional_scale_150_percent_keeps_stage_without_resetting() {
    let announced = [0.0, 0.0, 1_707.0, 960.0];
    let rendered = [0.0, 0.0, 2_560.0 / 1.5, 960.0];
    let mut desk = StageHarness::new(built_in_factory(), &[announced], false);
    let neutral = beak_center(&desk.render_on(1, rendered, 1.5));

    desk.move_pointer([1_500.0, 300.0], 16.0);
    desk.settle(FRAME_MS);
    let moved = desk.render_on(1, rendered, 1.5);
    assert_clean_stats(&moved, "fractional-150-moved");
    assert!(!moved.decorations.is_empty());
    let moved_beak = beak_center(&moved);
    assert!(
        moved_beak[0] > neutral[0] + 60.0,
        "heron must track pointer on 150% fractional-scale display (neutral={neutral:?}, moved={moved_beak:?})"
    );

    desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: announced,
        scale: 1.5,
    });
    desk.tick(FRAME_MS);
    let after_reannounce = desk.render_on(1, rendered, 1.5);
    assert_clean_stats(&after_reannounce, "fractional-150-reannounced");
    assert!(
        dist2(beak_center(&after_reannounce), moved_beak) < 0.01,
        "re-announcing integer bounds after fractional render must not reset or drift the stage"
    );
}
