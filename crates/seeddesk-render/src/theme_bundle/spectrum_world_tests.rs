//! Spectrum's Theme Bundle 2.0 world module and `spectrum-beams` LivingBackground
//! material: Cauchy optical-bench dispersion, window-edge mirror reflections,
//! multi-display cabinet isolation, HiDPI vector tile budgets, tier rendering
//! parity (CPU, GLES3, Vulkan), and accessibility compliance.

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{
    named, AssetDecodeBudgets, BundleMaterialRole, WasmDecorationLayer, WasmOriginPolicy,
    WasmTrustContext,
};
use seeddesk_scene::{
    ColorRgba, FillRule, FrameEvalContext, MaterialInput, NodeId, NodeKind, RectF, SceneId,
    SceneNode, SceneTree, StrokeJoin, TileCacheHint, Transform3D,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL;
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    measured_quality_cost, world_data_texture_resource_id, AnonymizedWindowRect, DecorationLayer,
    HostProtectedZones, OutputSnapshot, SandboxPlanePolicy, WorldEvent, WorldPolicy,
    WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState, MAX_DATA_TEXTURE_SLOTS,
    MAX_SANDBOX_NODES, MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
};
use crate::vector::{
    quantize_vector_scale, vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION,
};
use crate::wgsl::{
    validate_and_compile_with_policy, ShaderCompileWorker, ShaderCompileWorkerConfig, ShaderPolicy,
    ShaderStageKind,
};
use crate::RenderTier;

const DISPLAY_HD: [f32; 4] = [0.0, 0.0, 1_280.0, 720.0];
const DISPLAY_FHD: [f32; 4] = [0.0, 0.0, 1_920.0, 1_080.0];
const FRAME_MS: f64 = 1_000.0 / 144.0;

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
        background: ColorRgba::BLACK,
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    };
    SceneRenderer::with_tier(tier, config).unwrap()
}

fn prepared_built_in() -> PreparedThemeBundle {
    prepare_shipped_bundle("spectrum", &worker(), &mut renderer(RenderTier::Cpu)).unwrap()
}

fn built_in_factory() -> WorldVmFactory {
    let prepared = prepared_built_in();
    assert!(prepared.module.is_none());
    prepared
        .world_module
        .expect("Spectrum's module is a World-VM")
}

/// Same bundle prepared as an untrusted external repository theme (`STRICT_UNTRUSTED`).
fn prepared_from_repository(custom_name: Option<&str>) -> PreparedThemeBundle {
    let compiled = shipped_theme_wasm("spectrum").unwrap();
    let mut theme = named("spectrum").unwrap();
    if let Some(new_name) = custom_name {
        theme.name = new_name.to_owned();
    }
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
    let source = shipped_bundle_source("spectrum").unwrap();
    let probe = &mut renderer(RenderTier::Cpu);
    let prepared = ThemeBundleLoader::prepare(theme, trust, &source, &worker(), probe).unwrap();
    assert_eq!(prepared.trust, trust);
    prepared
}

fn world_policy(
    accessibility: AccessibilityOverrides,
    plane_policy: SandboxPlanePolicy,
    allow_window_geometry: bool,
) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        plane_policy,
        allow_window_geometry,
        ..WorldPolicy::default()
    }
}

fn win(id: u64, rect: [f32; 4]) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect,
        focused: id == 1,
    }
}

fn declared_fuel() -> u64 {
    named("spectrum")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame
}

fn fuel_ceiling() -> u64 {
    (declared_fuel() * 3 / 4).min(2_000_000)
}

fn assert_clean_stats(snap: &OutputSnapshot, label: &str) {
    let stats = &snap.stats;
    assert_eq!(stats.stripped_over_budget, 0, "{label}: over budget");
    assert_eq!(
        stats.stripped_disallowed_layer, 0,
        "{label}: disallowed layer"
    );
    assert_eq!(stats.stripped_forbidden_kind, 0, "{label}: forbidden kind");
    assert_eq!(stats.stripped_offscreen, 0, "{label}: offscreen");
    assert_eq!(stats.stripped_spoof_overlap, 0, "{label}: spoof overlap");
    assert!(
        snap.decorations.len() <= MAX_SANDBOX_NODES,
        "{label}: {} nodes",
        snap.decorations.len()
    );
    assert!(
        snap.fuel_used <= fuel_ceiling(),
        "{label}: render fuel {} exceeds 75% ceiling {}",
        snap.fuel_used,
        fuel_ceiling()
    );
}

struct BenchDesk {
    runner: WorldVmRunner,
    now: f64,
    windows: Vec<AnonymizedWindowRect>,
}

impl BenchDesk {
    fn new(
        factory: WorldVmFactory,
        displays: &[[f32; 4]],
        windows: &[AnonymizedWindowRect],
    ) -> Self {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(world_policy(NORMAL, SandboxPlanePolicy::Normal, true));
        runner.install(Some(factory));
        let mut desk = Self {
            runner,
            now: 1_000.0,
            windows: Vec::new(),
        };
        for (idx, &bounds) in displays.iter().enumerate() {
            assert!(desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id: (idx + 1) as u32,
                bounds,
                scale: 1.0,
            }));
        }
        desk.show(windows, 0.0);
        desk
    }

    fn tick(&mut self, ms: f64) {
        self.now += ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        assert!(
            self.runner.step_fuel_used() <= fuel_ceiling(),
            "step fuel {} exceeds 75% ceiling {}",
            self.runner.step_fuel_used(),
            fuel_ceiling()
        );
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    fn show(&mut self, windows: &[AnonymizedWindowRect], ms: f64) {
        for moved in windows {
            let before = self.windows.iter().find(|before| before.id == moved.id);
            if before.is_some_and(|before| before.rect != moved.rect) {
                assert!(self.runner.push_event(WorldEvent::WindowMoved {
                    window_id: moved.id,
                    rect: moved.rect,
                    velocity: [0.0; 2],
                    timestamp_ms: self.now + ms,
                }));
            }
        }
        self.windows = windows.to_vec();
        self.runner.set_window_rects(windows);
        self.tick(ms);
    }

    fn settle(&mut self) -> usize {
        let mut steps = 0usize;
        while self.wake() != WorldWakeState::Idle {
            match self.wake() {
                WorldWakeState::Idle => break,
                WorldWakeState::Immediate => self.tick(FRAME_MS),
                WorldWakeState::AfterMs(ms) => self.tick(f64::from(ms)),
            }
            steps += 1;
            assert!(
                steps <= 32,
                "optical bench failed to settle within 32 steps"
            );
        }
        steps
    }

    fn render_on(&self, output_id: u32, display: [f32; 4], scale: f32) -> Arc<OutputSnapshot> {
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
        self.runner.latest_snapshot(output_id).unwrap()
    }

    fn render_optional(&self, output_id: u32, display: [f32; 4], scale: f32) -> usize {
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
        self.runner
            .latest_snapshot(output_id)
            .map_or(0, |snap| snap.decorations.len())
    }
}

/// Renders one `OutputSnapshot` through `SceneRenderer` on `tier`, registering
/// the bundle's `spectrum-beams` material and binding `data_textures[0]` onto
/// the `MaterialPass` node exactly as `seeddesk-renderer` does in production.
fn render_snapshot_on_tier(
    prepared: &PreparedThemeBundle,
    snap: &OutputSnapshot,
    tier: RenderTier,
    size: [u32; 2],
) -> Vec<u8> {
    let mut r = renderer(tier);
    for mat in &prepared.materials {
        r.register_verified_material_shader(mat.shader_id, &mat.verified)
            .unwrap();
        r.set_material_living_background_role(mat.shader_id, true, false);
        r.set_material_clock_allowed(mat.shader_id, false);
    }

    let mut uploaded = [None; MAX_DATA_TEXTURE_SLOTS];
    r.sync_world_data_textures(&snap.data_textures, &mut uploaded)
        .unwrap();

    let slot0_id = world_data_texture_resource_id(0).unwrap();
    let has_slot0 = snap.data_textures[0].is_some();

    let mut tree = SceneTree::new(SceneId(42));
    let root = NodeId(1);
    let mut children = Vec::with_capacity(snap.decorations.len());
    for drawn in &snap.decorations {
        let mut node = drawn.node.clone();
        if has_slot0 {
            if let NodeKind::MaterialPass { inputs, .. } = &mut node.kind {
                if inputs.is_empty() {
                    inputs.push(MaterialInput::Resource(slot0_id));
                }
            }
        }
        children.push(node.id);
        tree.upsert_node(node).unwrap();
    }
    tree.upsert_node(SceneNode::new(
        root,
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Auto,
            children,
        },
    ))
    .unwrap();
    tree.set_root(Some(root)).unwrap();

    r.render_scene(&tree, &FrameEvalContext::default(), size)
        .unwrap()
        .pixels
}

fn pixel_rgb(pixels: &[u8], width: usize, x: usize, y: usize) -> [u8; 3] {
    let at = (y * width + x) * 4;
    [pixels[at], pixels[at + 1], pixels[at + 2]]
}

#[test]
fn spectrum_material_validates_under_theme_policy_and_matches_manifest() {
    let theme = named("spectrum").unwrap();
    let bundle = theme.bundle.as_ref().expect("spectrum ships a bundle");
    assert_eq!(bundle.bundle_schema, BUNDLE_SCHEMA);
    assert_eq!(bundle.materials.len(), 1);

    let spec = &bundle.materials[0];
    assert_eq!(spec.id, "spectrum-beams");
    assert_eq!(spec.role, BundleMaterialRole::LivingBackground);
    assert_eq!(spec.wgsl_path, "materials/spectrum-beams.wgsl");
    assert!(spec.kept_under_reduce_motion);
    assert!(!spec.uses_clock);
    assert!(!spec.uses_pointer);
    assert!(!spec.uses_rain);
    assert!(!spec.reads_screen);

    let source = shipped_bundle_source("spectrum").unwrap();
    let wgsl_bytes = source
        .read_asset(&spec.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
        .unwrap();
    assert_eq!(spec.sha256, bundle_file_sha256(&wgsl_bytes));
    let wgsl = String::from_utf8(wgsl_bytes).unwrap();
    assert!(
        wgsl.starts_with(MATERIAL_PASS_PRELUDE_WGSL),
        "spectrum-beams.wgsl must begin with MATERIAL_PASS_PRELUDE_WGSL"
    );

    let policy = ShaderPolicy::theme_material();
    let compiled = validate_and_compile_with_policy(&wgsl, &policy)
        .unwrap_or_else(|err| panic!("spectrum-beams.wgsl failed ShaderPolicy: {err:#}"));
    assert_eq!(compiled.spirv[0], 0x0723_0203);
    assert_eq!(compiled.glsl_es.len(), 2);
    for (name, stage) in [
        ("vs_main", ShaderStageKind::Vertex),
        ("fs_main", ShaderStageKind::Fragment),
    ] {
        assert!(compiled
            .entry_points
            .iter()
            .any(|ep| ep.name == name && ep.stage == stage));
    }

    assert!(compiled.cost.estimated_texture_samples <= policy.max_texture_samples);
    assert!(compiled.cost.estimated_alu_ops <= policy.max_alu_ops);
    assert!(compiled.cost.statement_count <= policy.max_statements);
    assert!(compiled.cost.cost_score <= policy.max_cost_score);
    assert!(compiled.cost.max_loop_depth <= policy.max_loop_depth);
    assert!(compiled.cost.max_loop_trip_count <= policy.max_loop_iterations);
    let measured = measured_quality_cost(&compiled.cost);
    assert!(
        spec.quality_cost >= measured,
        "declared quality_cost {} < measured {} (cost_score={}, alu={}, samples={}, stmts={})",
        spec.quality_cost,
        measured,
        compiled.cost.cost_score,
        compiled.cost.estimated_alu_ops,
        compiled.cost.estimated_texture_samples,
        compiled.cost.statement_count,
    );
}

#[test]
fn spectrum_builtin_external_repository_and_random_name_invariance() {
    let compiled = shipped_theme_wasm("spectrum").unwrap();
    let interface = read_interface(compiled.bytes).unwrap();
    assert!(
        interface
            .imports
            .iter()
            .all(|(module, _)| module == HOST_MODULE),
        "spectrum WASM may only import {HOST_MODULE}"
    );
    assert!(compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes);

    let theme = named("spectrum").unwrap();
    let wasm = theme.bundle.unwrap().wasm.unwrap();
    assert!(wasm.sha256.is_empty());
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    // At least 1 spare 64 KiB WASM page above the compiled module's initial memory pages.
    assert!(
        (interface.memory_pages + 1) * 65_536 <= wasm.max_memory_bytes as usize,
        "initial pages {} need >= 1 spare page under max_memory_bytes {}",
        interface.memory_pages,
        wasm.max_memory_bytes
    );

    let ours = prepared_built_in();
    let repo = prepared_from_repository(None);
    let renamed = prepared_from_repository(Some("prism-bench-probe-9f3a"));

    assert_eq!(ours.materials[0].shader_id, repo.materials[0].shader_id);
    assert_ne!(
        ours.materials[0].shader_id, renamed.materials[0].shader_id,
        "different theme names must derive distinct shader IDs"
    );

    let sample_windows = [
        win(1, [960.0, 60.0, 200.0, 340.0]),
        win(2, [480.0, 440.0, 320.0, 180.0]),
    ];

    let mut d_ours = BenchDesk::new(ours.world_module.unwrap(), &[DISPLAY_HD], &sample_windows);
    let mut d_repo = BenchDesk::new(repo.world_module.unwrap(), &[DISPLAY_HD], &sample_windows);
    let mut d_renamed = BenchDesk::new(
        renamed.world_module.unwrap(),
        &[DISPLAY_HD],
        &sample_windows,
    );

    for desk in [&mut d_ours, &mut d_repo, &mut d_renamed] {
        desk.settle();
        assert_eq!(desk.wake(), WorldWakeState::Idle);
    }

    let s_ours = d_ours.render_on(1, DISPLAY_HD, 1.0);
    let s_repo = d_repo.render_on(1, DISPLAY_HD, 1.0);
    let s_renamed = d_renamed.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&s_ours, "built-in");
    assert_clean_stats(&s_repo, "external-repo");
    assert_clean_stats(&s_renamed, "random-name");

    // Built-in and ExternalRepository (same name) must be bit-identical.
    let kinds = |s: &OutputSnapshot| -> Vec<(DecorationLayer, NodeKind)> {
        s.decorations
            .iter()
            .map(|d| (d.layer, d.node.kind.clone()))
            .collect()
    };
    assert_eq!(kinds(&s_ours), kinds(&s_repo));
    assert_eq!(s_ours.stats, s_repo.stats);
    assert_eq!(s_ours.fuel_used, s_repo.fuel_used);
    assert_eq!(
        s_ours.data_textures[0].as_ref().unwrap().texels,
        s_repo.data_textures[0].as_ref().unwrap().texels
    );

    // Random-name copy must discover its own material_id(0), emit the exact same
    // data texture (10x3 RGBA32F = 30 texels), and emit matching pass uniforms.
    let t_ours = s_ours.data_textures[0].as_ref().unwrap();
    let t_renamed = s_renamed.data_textures[0].as_ref().unwrap();
    assert_eq!((t_ours.width, t_ours.height), (10, 3));
    assert_eq!(t_ours.texels, t_renamed.texels);

    let pass_of = |s: &OutputSnapshot| {
        s.decorations
            .iter()
            .find_map(|d| match d.node.kind {
                NodeKind::MaterialPass {
                    shader_id,
                    uniforms,
                    ..
                } => Some((shader_id, uniforms)),
                _ => None,
            })
            .expect("spectrum emits its LivingBackground MaterialPass")
    };
    let (sid_ours, u_ours) = pass_of(&s_ours);
    let (sid_renamed, u_renamed) = pass_of(&s_renamed);
    assert_eq!(sid_ours, ours.materials[0].shader_id);
    assert_eq!(sid_renamed, renamed.materials[0].shader_id);
    assert_eq!(u_ours, u_renamed);
}

#[test]
fn spectrum_renders_rainbow_dispersion_and_window_reflection_across_all_tiers() {
    let prepared = prepared_built_in();
    let factory = prepared
        .world_module
        .clone()
        .expect("Spectrum's module is a World-VM");

    // 1. Open optical bench (no windows).
    let mut open_desk = BenchDesk::new(factory.clone(), &[DISPLAY_HD], &[]);
    open_desk.settle();
    let open_snap = open_desk.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&open_snap, "open-bench");

    // 2. Window placed to intercept the upper red..cyan spectral rays (y=345..420 at x=940)
    //    and reflect them back across the bench with a glowing mirror rim, while letting
    //    lower blue/violet rays pass underneath.
    let mirror = win(1, [940.0, 200.0, 200.0, 220.0]);
    let mut mirror_desk = BenchDesk::new(factory.clone(), &[DISPLAY_HD], &[mirror]);
    mirror_desk.settle();
    let mirror_snap = mirror_desk.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&mirror_snap, "mirror-bench");

    // 3. Closed shutter covering the incoming white light source on the left border.
    let shutter = win(2, [0.0, 0.0, 40.0, 720.0]);
    let mut closed_desk = BenchDesk::new(factory.clone(), &[DISPLAY_HD], &[shutter]);
    closed_desk.settle();
    let closed_snap = closed_desk.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&closed_snap, "closed-shutter");

    // 4. Pre-prism mirror intercepting the incoming white beam before the prism.
    let pre_prism = win(3, [180.0, 180.0, 80.0, 260.0]);
    let mut pre_desk = BenchDesk::new(factory, &[DISPLAY_HD], &[pre_prism]);
    pre_desk.settle();
    let pre_snap = pre_desk.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&pre_snap, "pre-prism-mirror");

    let w = 1_280usize;
    let h = 720usize;
    let mut cpu_open_ref: Option<Vec<u8>> = None;
    let mut cpu_mirror_ref: Option<Vec<u8>> = None;

    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let open_px = render_snapshot_on_tier(&prepared, &open_snap, tier, [1_280, 720]);
        let mirror_px = render_snapshot_on_tier(&prepared, &mirror_snap, tier, [1_280, 720]);
        let closed_px = render_snapshot_on_tier(&prepared, &closed_snap, tier, [1_280, 720]);
        let pre_px = render_snapshot_on_tier(&prepared, &pre_snap, tier, [1_280, 720]);

        // Dark optical bench corner remains dark (#040913).
        let corner = pixel_rgb(&open_px, w, 1_240, 20);
        assert!(
            corner[0] < 24 && corner[1] < 32 && corner[2] < 48,
            "{tier:?}: dark optical bench corner should stay dark, got {corner:?}"
        );

        // Scan vertical column at x = 850 (between prism exit and mirror window)
        // for distinct red, green/cyan, and blue/violet Cauchy-dispersed bands.
        let mut red_hits = 0usize;
        let mut green_hits = 0usize;
        let mut violet_hits = 0usize;
        for y in 120..700 {
            let [r, g, b] = pixel_rgb(&open_px, w, 850, y);
            if r > 170 && r > b.saturating_add(70) && g < 160 {
                red_hits += 1;
            }
            if g > 160 && g > r.saturating_add(40) {
                green_hits += 1;
            }
            if b > 170 && b > g.saturating_add(40) {
                violet_hits += 1;
            }
        }
        assert!(
            red_hits >= 10 && green_hits >= 10 && violet_hits >= 10,
            "{tier:?}: expected distinct dispersed rainbow bands at x=850 (red={red_hits}, green={green_hits}, violet={violet_hits})"
        );

        // Incoming warm white beam hits the left prism face (~x=180, y~312).
        let mut white_beam_hits = 0usize;
        for y in 260..420 {
            let [r, g, b] = pixel_rgb(&open_px, w, 180, y);
            if r > 180 && g > 165 && b > 140 {
                white_beam_hits += 1;
            }
        }
        assert!(
            white_beam_hits >= 2,
            "{tier:?}: expected incoming collimated white beam on left side of prism"
        );

        // Window-edge mirror reflection must measurably change pixels:
        // (a) shadow behind the mirror (x = 1200, y in 395..500) darkens, while
        // (b) lower blue/violet rays (x = 1200, y in 530..605) still pass underneath.
        let mut shadow_darkened = 0usize;
        for y in 395..500 {
            let [or, og, ob] = pixel_rgb(&open_px, w, 1_200, y);
            let [mr, mg, mb] = pixel_rgb(&mirror_px, w, 1_200, y);
            let open_sum = u32::from(or) + u32::from(og) + u32::from(ob);
            let mir_sum = u32::from(mr) + u32::from(mg) + u32::from(mb);
            if open_sum > mir_sum + 120 {
                shadow_darkened += 1;
            }
        }
        assert!(
            shadow_darkened >= 40,
            "{tier:?}: mirror window must cast a shadow behind it (darkened={shadow_darkened})"
        );

        let mut passed_violet = 0usize;
        for y in 530..605 {
            let [r, g, b] = pixel_rgb(&mirror_px, w, 1_200, y);
            if b > 170 && b > g.saturating_add(40) && b > r {
                passed_violet += 1;
            }
        }
        assert!(
            passed_violet >= 15,
            "{tier:?}: unobstructed violet band must still pass below mirror (hits={passed_violet})"
        );

        // Reflected beam illuminates pixels back toward the left/lower bench
        // and mirror rim glows along x = 940.
        let mut reflected_or_rim_lit = 0usize;
        for y in 330..700 {
            for x in (400..944).step_by(4) {
                let [or, og, ob] = pixel_rgb(&open_px, w, x, y);
                let [mr, mg, mb] = pixel_rgb(&mirror_px, w, x, y);
                let open_sum = u32::from(or) + u32::from(og) + u32::from(ob);
                let mir_sum = u32::from(mr) + u32::from(mg) + u32::from(mb);
                if mir_sum > open_sum + 60 {
                    reflected_or_rim_lit += 1;
                }
            }
        }
        assert!(
            reflected_or_rim_lit >= 50,
            "{tier:?}: window-edge mirror reflection and rim highlight must brighten pixels (lit={reflected_or_rim_lit})"
        );

        // Closed shutter extinguishes all beams on the right side of the bench.
        let mut closed_bright = 0usize;
        for y in 120..700 {
            let [r, g, b] = pixel_rgb(&closed_px, w, 850, y);
            if u32::from(r) + u32::from(g) + u32::from(b) > 120 {
                closed_bright += 1;
            }
        }
        assert_eq!(
            closed_bright, 0,
            "{tier:?}: closed shutter must extinguish dispersed beams"
        );

        // Pre-prism window blocks dispersion right of the prism while reflecting white light left.
        let mut pre_right_bright = 0usize;
        for y in 120..700 {
            let [r, g, b] = pixel_rgb(&pre_px, w, 850, y);
            if u32::from(r) + u32::from(g) + u32::from(b) > 120 {
                pre_right_bright += 1;
            }
        }
        assert_eq!(
            pre_right_bright, 0,
            "{tier:?}: pre-prism mirror must prevent prism dispersion"
        );
        let mut pre_left_white = 0usize;
        for y in 200..420 {
            let [r, g, b] = pixel_rgb(&pre_px, w, 120, y);
            if r > 160 && g > 145 && b > 120 {
                pre_left_white += 1;
            }
        }
        assert!(
            pre_left_white >= 2,
            "{tier:?}: pre-prism mirror must still render incoming/reflected white beam"
        );

        // Cross-tier visual parity against Tier 0 CPU.
        let check_parity = |ref_slot: &mut Option<Vec<u8>>, cur: &[u8], tag: &str| {
            if let Some(cpu) = ref_slot.as_ref() {
                let mut sum_diff: u64 = 0;
                for (a, b) in cpu.as_chunks::<4>().0.iter().zip(cur.as_chunks::<4>().0) {
                    for c in 0..3 {
                        sum_diff += u64::from(a[c].abs_diff(b[c]));
                    }
                }
                let mean_diff = sum_diff as f64 / ((w * h * 3) as f64);
                assert!(
                    mean_diff <= 2.5,
                    "{tier:?} {tag} diverged from Tier 0 CPU (mean_diff={mean_diff:.3})"
                );
            } else {
                *ref_slot = Some(cur.to_vec());
            }
        };
        check_parity(&mut cpu_open_ref, &open_px, "open-bench");
        check_parity(&mut cpu_mirror_ref, &mirror_px, "mirror-bench");
    }
}

#[test]
fn spectrum_hidpi_resolution_matrix_vector_tiles_and_stationary_cache() {
    let factory = built_in_factory();
    let resolutions: &[[f32; 2]] = &[
        [640.0, 360.0],
        [800.0, 600.0],
        [1_920.0, 1_080.0],
        [2_560.0, 1_440.0],
        [5_120.0, 1_440.0],
        [7_680.0, 2_160.0],
    ];
    let scales = [1.0_f32, 2.0, 3.0];

    let mut max_tile_side = 0u32;
    for &[rw, rh] in resolutions {
        let display = [0.0, 0.0, rw, rh];
        let obstacle = win(1, [rw * 0.65, rh * 0.12, rw * 0.16, rh * 0.42]);
        let mut desk = BenchDesk::new(factory.clone(), &[display], &[obstacle]);
        desk.settle();
        assert_eq!(desk.wake(), WorldWakeState::Idle);

        for scale in scales {
            let label = format!("{rw:.0}x{rh:.0}@{scale}x");
            let snap = desk.render_on(1, display, scale);
            assert_clean_stats(&snap, &label);

            let paths = snap.vector_paths();
            assert!(
                paths.len() >= 30 && paths.len() <= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
                "{label}: unexpected vector path count {}",
                paths.len()
            );
            let total_cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
            assert!(
                total_cmds <= MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME,
                "{label}: total vector commands {total_cmds}"
            );

            let expected_scale = quantize_vector_scale(scale);
            for path in paths {
                if path.fill.is_some() {
                    assert_eq!(
                        path.fill_rule,
                        FillRule::NonZero,
                        "{label}: fills must use CW NonZero"
                    );
                }
                if let Some(stroke) = path.stroke {
                    assert_eq!(
                        stroke.join,
                        StrokeJoin::Bevel,
                        "{label}: strokes must use LineJoin::Bevel"
                    );
                }
                let req = VectorRasterRequest {
                    commands: path.commands,
                    fill: path.fill,
                    stroke: path.stroke,
                    fill_rule: path.fill_rule,
                    scale,
                };
                let layout = vector_tile_layout(&req).unwrap();
                let side = layout.width.max(layout.height);
                max_tile_side = max_tile_side.max(side);
                assert!(
                    side <= MAX_VECTOR_TILE_DIMENSION,
                    "{label}: tile side {side}px exceeds {MAX_VECTOR_TILE_DIMENSION}px"
                );
                assert_eq!(
                    layout.scale, expected_scale,
                    "{label}: tile downscaled ({} != {})",
                    layout.scale, expected_scale
                );
            }
        }

        // Verify stationary cache: re-stepping and re-rendering with unchanged walls
        // must not bump data_texture revision and must remain strictly Idle.
        let rev_before = desk.render_on(1, display, 1.0).data_textures[0]
            .as_ref()
            .unwrap()
            .revision;
        let steps_before = desk.runner.call_counts().steps;
        desk.tick(5_000.0);
        assert_eq!(desk.runner.call_counts().steps, steps_before);
        let snap_after = desk.render_on(1, display, 1.0);
        assert_clean_stats(&snap_after, "stationary");
        assert_eq!(
            snap_after.data_textures[0].as_ref().unwrap().revision,
            rev_before,
            "stationary render must not rewrite data_texture slot 0"
        );
    }

    assert!(max_tile_side > 0 && max_tile_side <= MAX_VECTOR_TILE_DIMENSION);
}

#[test]
fn spectrum_multi_display_64_windows_256_event_flood_fractional_and_replug() {
    let factory = built_in_factory();

    // 1. 8 displays x 8 windows (= 64 windows, including subnormal / <1px slivers).
    let eight_displays: Vec<[f32; 4]> = (0..8)
        .map(|i| [(i as f32) * 1_920.0, 0.0, 1_920.0, 1_080.0])
        .collect();
    let mut windows_64 = Vec::with_capacity(64);
    for (d_idx, &d) in eight_displays.iter().enumerate() {
        for k in 0..8 {
            let (rw, rh) = if k == 7 {
                // Subnormal / sliver window < 1 px must be cleanly rejected.
                (0.4, 240.0)
            } else {
                (160.0, 200.0)
            };
            windows_64.push(win(
                (d_idx * 8 + k + 1) as u64,
                [
                    d[0] + 750.0 + (k as f32) * 130.0,
                    80.0 + ((k + d_idx) % 3) as f32 * 220.0,
                    rw,
                    rh,
                ],
            ));
        }
    }

    let mut desk8 = BenchDesk::new(factory.clone(), &eight_displays, &windows_64);
    desk8.settle();
    assert_eq!(desk8.wake(), WorldWakeState::Idle);

    // Render all 8 displays: every display gets valid bench + MaterialPass, and
    // slot 0 carries the stacked 10x24 RGBA32F atlas with constant revision.
    let first_rev = desk8.render_on(1, eight_displays[0], 1.0).data_textures[0]
        .as_ref()
        .unwrap()
        .revision;
    for (idx, &bounds) in eight_displays.iter().enumerate() {
        let snap = desk8.render_on((idx + 1) as u32, bounds, 1.0);
        assert_clean_stats(&snap, "8-displays");
        assert!(!snap.decorations.is_empty());
        let tex = snap.data_textures[0].as_ref().unwrap();
        assert_eq!((tex.width, tex.height), (10, 24));
        assert_eq!(
            tex.revision, first_rev,
            "multi-display stationary renders must not thrash data_texture revision"
        );
    }

    // 2. 9..=11 displays: must stay cleanly empty WITHOUT evicting displays 1..=8.
    for extra_id in 9u32..=11 {
        let bounds = [(extra_id as f32) * 1_920.0, 0.0, 1_920.0, 1_080.0];
        assert!(desk8.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: extra_id,
            bounds,
            scale: 1.0,
        }));
    }
    desk8.tick(FRAME_MS);
    desk8.settle();
    for extra_id in 9u32..=11 {
        let bounds = [(extra_id as f32) * 1_920.0, 0.0, 1_920.0, 1_080.0];
        assert_eq!(
            desk8.render_optional(extra_id, bounds, 1.0),
            0,
            "display {extra_id} beyond MAX_CABINETS=8 must stay empty"
        );
    }
    for (idx, &bounds) in eight_displays.iter().enumerate() {
        let snap = desk8.render_on((idx + 1) as u32, bounds, 1.0);
        assert_clean_stats(&snap, "non-evicted");
        assert!(
            !snap.decorations.is_empty(),
            "display {} must never be evicted by displays 9..=11",
            idx + 1
        );
    }

    // 3. 256-event WindowMoved flood in one step.
    for ev in 0..256u32 {
        let wid = u64::from(ev % 64) + 1;
        let d_idx = (ev % 8) as usize;
        let d = eight_displays[d_idx];
        let _ = desk8.runner.push_event(WorldEvent::WindowMoved {
            window_id: wid,
            rect: [
                d[0] + 720.0 + ((ev * 13) % 800) as f32,
                90.0 + ((ev * 29) % 500) as f32,
                180.0,
                220.0,
            ],
            velocity: [120.0, -40.0],
            timestamp_ms: desk8.now + f64::from(ev / 16),
        });
    }
    desk8.tick(FRAME_MS);
    desk8.settle();
    assert_eq!(desk8.wake(), WorldWakeState::Idle);
    let rest_steps = desk8.runner.call_counts().steps;
    desk8.tick(30_000.0);
    assert_eq!(
        desk8.runner.call_counts().steps,
        rest_steps,
        "zero idle wakeups after 256-event flood settles"
    );

    // 4. 150% fractional scale (+/-2.0 logical px tolerance: 1706.67 vs 1707).
    let frac_exact = [0.0, 0.0, 2_560.0 / 1.5, 1_440.0 / 1.5];
    let frac_rounded = [0.0, 0.0, 1_707.0, 960.0];
    let mut frac = BenchDesk::new(factory.clone(), &[frac_exact], &[]);
    frac.settle();
    let rev_frac = frac.render_on(1, frac_rounded, 1.5).data_textures[0]
        .as_ref()
        .unwrap()
        .revision;
    let snap_frac2 = frac.render_on(1, frac_exact, 1.5);
    assert_clean_stats(&snap_frac2, "fractional-150");
    assert_eq!(
        snap_frac2.data_textures[0].as_ref().unwrap().revision,
        rev_frac,
        "150% fractional rounding (1706.67 vs 1707) must reuse cabinet without reset"
    );

    // 5. Mirror -> unmirror & CRTC replug (12 replugs must not exhaust 8 cabinet slots).
    let mut replug = BenchDesk::new(factory, &[DISPLAY_FHD], &[]);
    replug.settle();
    // Mirror: output 2 shares identical bounds with output 1.
    assert!(replug.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: DISPLAY_FHD,
        scale: 1.0,
    }));
    replug.tick(FRAME_MS);
    assert!(!replug.render_on(1, DISPLAY_FHD, 1.0).decorations.is_empty());
    assert!(!replug.render_on(2, DISPLAY_FHD, 1.0).decorations.is_empty());
    // Unmirror: output 2 moves to right-hand display.
    let right_fhd = [1_920.0, 0.0, 1_920.0, 1_080.0];
    assert!(replug.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: right_fhd,
        scale: 1.0,
    }));
    replug.tick(FRAME_MS);
    replug.settle();
    assert!(!replug.render_on(1, DISPLAY_FHD, 1.0).decorations.is_empty());
    assert!(!replug.render_on(2, right_fhd, 1.0).decorations.is_empty());

    // 12 CRTC replugs on primary display bounds must reuse slot without leaking slots.
    for new_id in 101u32..=112 {
        assert!(replug.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: new_id,
            bounds: DISPLAY_FHD,
            scale: 1.0,
        }));
        replug.tick(FRAME_MS);
    }
    replug.settle();
    assert!(!replug
        .render_on(112, DISPLAY_FHD, 1.0)
        .decorations
        .is_empty());
    for k in 2u32..=7 {
        let b = [(k as f32) * 1_920.0, 0.0, 1_920.0, 1_080.0];
        assert!(replug.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: 200 + k,
            bounds: b,
            scale: 1.0,
        }));
    }
    replug.tick(FRAME_MS);
    replug.settle();
    for k in 2u32..=7 {
        let b = [(k as f32) * 1_920.0, 0.0, 1_920.0, 1_080.0];
        let snap = replug.render_on(200 + k, b, 1.0);
        assert_clean_stats(&snap, "post-replug-extra");
        assert!(
            !snap.decorations.is_empty(),
            "extra display {} must fit after 12 CRTC replugs",
            200 + k
        );
    }
    assert_eq!(replug.wake(), WorldWakeState::Idle);
}

#[test]
fn spectrum_accessibility_reduce_motion_keeps_beams_and_silences_cleanly() {
    let prepared = prepared_built_in();
    let factory = prepared
        .world_module
        .clone()
        .expect("Spectrum's module is a World-VM");
    let mirror = [win(1, [940.0, 50.0, 220.0, 340.0])];
    let mut desk = BenchDesk::new(factory, &[DISPLAY_HD], &mirror);
    desk.settle();
    let baseline = desk.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&baseline, "baseline");

    // 1. reduce_motion MUST keep the passive optical bench and spectrum-beams visible
    //    with 0 wakes and 0 stripped decorations!
    desk.runner.set_policy(world_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            ..NORMAL
        },
        SandboxPlanePolicy::Normal,
        true,
    ));
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let rm_steps = desk.runner.call_counts().steps;
    desk.tick(10_000.0);
    assert_eq!(desk.runner.call_counts().steps, rm_steps);
    let rm_snap = desk.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&rm_snap, "reduce-motion");
    assert_eq!(rm_snap.stats.suppressed_by_accessibility, 0);
    assert!(
        rm_snap
            .decorations
            .iter()
            .any(|d| matches!(d.node.kind, NodeKind::MaterialPass { .. })),
        "spectrum-beams (kept_under_reduce_motion) must survive reduce_motion"
    );
    let rm_px = render_snapshot_on_tier(&prepared, &rm_snap, RenderTier::Cpu, [1_280, 720]);
    let mut rm_spectrum_lit = 0usize;
    for y in 120..700 {
        let [r, g, b] = pixel_rgb(&rm_px, 1_280, 850, y);
        if u32::from(r) + u32::from(g) + u32::from(b) > 220 {
            rm_spectrum_lit += 1;
        }
    }
    assert!(
        rm_spectrum_lit >= 30,
        "optical bench beams must stay visibly lit under reduce_motion (lit={rm_spectrum_lit})"
    );

    // 2. high_contrast, screen_effects_off, and ExclusiveLock must silence completely
    //    with 0 wakes and resume cleanly (picking up window changes made while silent).
    for silent in [
        world_policy(
            AccessibilityOverrides {
                high_contrast: true,
                ..NORMAL
            },
            SandboxPlanePolicy::Normal,
            true,
        ),
        world_policy(
            AccessibilityOverrides {
                screen_effects_off: true,
                ..NORMAL
            },
            SandboxPlanePolicy::Normal,
            true,
        ),
        world_policy(NORMAL, SandboxPlanePolicy::ExclusiveLock, true),
    ] {
        desk.runner.set_policy(silent);
        desk.tick(FRAME_MS);
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{silent:?}");
        assert_eq!(desk.render_optional(1, DISPLAY_HD, 1.0), 0, "{silent:?}");
        let s_before = desk.runner.call_counts().steps;
        desk.tick(15_000.0);
        assert_eq!(desk.runner.call_counts().steps, s_before, "{silent:?}");

        // Move window while silenced, then restore normal policy.
        let moved = [win(1, [820.0, 260.0, 220.0, 320.0])];
        desk.show(&moved, FRAME_MS);
        assert_eq!(desk.render_optional(1, DISPLAY_HD, 1.0), 0, "{silent:?}");

        desk.runner
            .set_policy(world_policy(NORMAL, SandboxPlanePolicy::Normal, true));
        desk.tick(FRAME_MS);
        desk.settle();
        assert_eq!(desk.wake(), WorldWakeState::Idle);
        let resumed = desk.render_on(1, DISPLAY_HD, 1.0);
        assert_clean_stats(&resumed, "resumed");
        assert!(!resumed.decorations.is_empty());
        assert_ne!(
            resumed.data_textures[0].as_ref().unwrap().texels,
            baseline.data_textures[0].as_ref().unwrap().texels,
            "resuming after {silent:?} must reflect window move that occurred while silent"
        );

        // Reset back to baseline windows for next iteration.
        desk.show(&mirror, FRAME_MS);
        desk.settle();
    }

    // 3. With allow_window_geometry = false, optical bench renders unobstructed
    //    without leaking any window reflection.
    desk.runner
        .set_policy(world_policy(NORMAL, SandboxPlanePolicy::Normal, false));
    desk.tick(FRAME_MS);
    desk.settle();
    let private_snap = desk.render_on(1, DISPLAY_HD, 1.0);
    assert_clean_stats(&private_snap, "no-window-geom");
    assert_ne!(
        private_snap.data_textures[0].as_ref().unwrap().texels,
        baseline.data_textures[0].as_ref().unwrap().texels
    );
}

#[test]
fn spectrum_hotplug_different_bounds_mirror_unmirror_and_fractional_scale() {
    let factory = built_in_factory();

    // (a1) 36 overlapping different-bounds hot-plugs beside a stable primary display:
    //      primary must stay intact in its own cabinet while every hot-plugged secondary
    //      reclaims the replaced secondary slot cleanly.
    let mut overlap_desk = BenchDesk::new(factory.clone(), &[DISPLAY_FHD], &[]);
    overlap_desk.settle();
    let primary_before = overlap_desk.render_on(1, DISPLAY_FHD, 1.0);
    assert_clean_stats(&primary_before, "hotplug-overlap-primary-init");

    for k in 0u32..36 {
        let sec_id = 100 + k;
        let sec_bounds = [
            1_920.0,
            0.0,
            1_280.0 + ((k % 8) as f32) * 80.0,
            720.0 + ((k % 5) as f32) * 64.0,
        ];
        assert!(overlap_desk
            .runner
            .push_event(WorldEvent::DisplayLayoutChanged {
                output_id: sec_id,
                bounds: sec_bounds,
                scale: 1.0,
            }));
        overlap_desk.tick(FRAME_MS);
        overlap_desk.settle();

        let sec_snap = overlap_desk.render_on(sec_id, sec_bounds, 1.0);
        assert_clean_stats(&sec_snap, "hotplug-overlap-secondary");
        assert!(
            !sec_snap.decorations.is_empty(),
            "overlapping hot-plug #{k} (id={sec_id}) must render cleanly"
        );
        let prim_snap = overlap_desk.render_on(1, DISPLAY_FHD, 1.0);
        assert_clean_stats(&prim_snap, "hotplug-overlap-primary");
        assert!(
            !prim_snap.decorations.is_empty(),
            "primary display must stay intact during overlapping hot-plug #{k}"
        );
    }

    // (a2) Non-overlapping >8 displays (first 8 live cabinets stay pinned without
    //      eviction, while displays 9+ render cleanly empty with zero panics or
    //      corruption of cabinets 1..=8), plus F1 regression:
    //      9 displays announced, D1 renders >12 times while D2 stays completely idle,
    //      and D9 changes resolution across multiple steps -> D2 must keep its
    //      cabinet and never go blank!
    let nine_displays: Vec<[f32; 4]> = (0..9)
        .map(|i| [(i as f32) * 1_920.0, 0.0, 1_920.0, 1_080.0])
        .collect();
    let mut idle_desk = BenchDesk::new(factory.clone(), &nine_displays, &[]);
    idle_desk.settle();

    // Only D1 renders (>12 times); D2 stays completely idle while D9 changes
    // resolution across 10 separate layout steps.
    for step_idx in 0u32..14 {
        let d1_snap = idle_desk.render_on(1, nine_displays[0], 1.0);
        assert_clean_stats(&d1_snap, "f1-d1-busy");
        assert!(!d1_snap.decorations.is_empty());

        if step_idx < 10 {
            let d9_resized = [
                8.0 * 1_920.0,
                0.0,
                1_280.0 + (step_idx as f32) * 64.0,
                720.0 + (step_idx as f32) * 36.0,
            ];
            assert!(idle_desk
                .runner
                .push_event(WorldEvent::DisplayLayoutChanged {
                    output_id: 9,
                    bounds: d9_resized,
                    scale: 1.0,
                }));
            idle_desk.tick(FRAME_MS);
            idle_desk.settle();
            assert_eq!(
                idle_desk.render_optional(9, d9_resized, 1.0),
                0,
                "9th display must stay empty instead of evicting idle live displays"
            );
        }
    }

    // D2 (which stayed completely idle across all 14 D1 renders and 10 D9 resizes)
    // and all other cabinets 1..=8 must still hold their cabinets and render cleanly!
    for (idx, &bounds) in nine_displays[..8].iter().enumerate() {
        let snap = idle_desk.render_on((idx + 1) as u32, bounds, 1.0);
        assert_clean_stats(&snap, "f1-pinned-first-8");
        assert!(
            !snap.decorations.is_empty(),
            "idle live display {} must retain its cabinet and never go blank",
            idx + 1
        );
    }

    // Adding 28 more non-overlapping displays past the 32-entry display map cap
    // must never evict any of the first 8 sole-holder cabinets or panic/corrupt state.
    for extra in 10u32..38 {
        let extra_bounds = [(extra as f32) * 1_920.0, 0.0, 1_600.0, 900.0];
        assert!(idle_desk
            .runner
            .push_event(WorldEvent::DisplayLayoutChanged {
                output_id: extra,
                bounds: extra_bounds,
                scale: 1.0,
            }));
        idle_desk.tick(FRAME_MS);
        assert_eq!(idle_desk.render_optional(extra, extra_bounds, 1.0), 0);
    }
    idle_desk.settle();
    for (idx, &bounds) in nine_displays[..8].iter().enumerate() {
        let snap = idle_desk.render_on((idx + 1) as u32, bounds, 1.0);
        assert_clean_stats(&snap, "non-overlapping-38-pinned");
        assert!(
            !snap.decorations.is_empty(),
            "first 8 live cabinet {} must remain pinned past 32+ non-overlapping displays",
            idx + 1
        );
    }
    assert_eq!(idle_desk.wake(), WorldWakeState::Idle);

    // (b) Mirror -> unmirror transition:
    //     While mirrored, alternating renders of output 1 and output 2 must share one
    //     cabinet (10x3 atlas) with zero data_texture revision thrashing or output_id
    //     ping-pong. When output 2 unmirrors, output 1 keeps slot 0 intact and output 2
    //     acquires slot 1 (10x6 atlas).
    let mut mir = BenchDesk::new(factory.clone(), &[DISPLAY_FHD], &[]);
    mir.settle();
    assert!(mir.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: DISPLAY_FHD,
        scale: 1.0,
    }));
    mir.tick(FRAME_MS);
    mir.settle();

    let s1 = mir.render_on(1, DISPLAY_FHD, 1.0);
    let rev_mir = s1.data_textures[0].as_ref().unwrap().revision;
    assert_eq!(
        (
            s1.data_textures[0].as_ref().unwrap().width,
            s1.data_textures[0].as_ref().unwrap().height
        ),
        (10, 3),
        "mirrored outputs must share one 10x3 cabinet"
    );
    for _ in 0..4 {
        let s2 = mir.render_on(2, DISPLAY_FHD, 1.0);
        let s1_again = mir.render_on(1, DISPLAY_FHD, 1.0);
        assert_clean_stats(&s2, "mirrored-out2");
        assert_clean_stats(&s1_again, "mirrored-out1");
        assert_eq!(
            s2.data_textures[0].as_ref().unwrap().revision,
            rev_mir,
            "mirrored output 2 must not thrash data_texture revision"
        );
        assert_eq!(
            s1_again.data_textures[0].as_ref().unwrap().revision,
            rev_mir,
            "mirrored output 1 must not ping-pong cabinet ownership"
        );
    }

    let right_fhd = [1_920.0, 0.0, 1_920.0, 1_080.0];
    assert!(mir.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: right_fhd,
        scale: 1.0,
    }));
    mir.tick(FRAME_MS);
    mir.settle();
    let u1 = mir.render_on(1, DISPLAY_FHD, 1.0);
    let u2 = mir.render_on(2, right_fhd, 1.0);
    assert_clean_stats(&u1, "unmirrored-out1");
    assert_clean_stats(&u2, "unmirrored-out2");
    assert_eq!(
        (
            u2.data_textures[0].as_ref().unwrap().width,
            u2.data_textures[0].as_ref().unwrap().height
        ),
        (10, 6),
        "unmirrored outputs must hold two independent cabinets (10x6)"
    );

    // (c) 150% fractional-scale viewport tolerance (+/-2.0 logical px: 1706.67 vs 1707):
    //     both direct renders and CRTC replugs within <= 2.0 px reuse the same cabinet
    //     without resetting or rewriting data_texture slot 0.
    let frac_exact = [0.0, 0.0, 2_560.0 / 1.5, 1_440.0 / 1.5];
    let frac_rounded = [0.0, 0.0, 1_707.0, 960.0];
    let mut frac = BenchDesk::new(factory, &[frac_exact], &[]);
    frac.settle();
    let f1 = frac.render_on(1, frac_rounded, 1.5);
    assert_clean_stats(&f1, "frac-150-rounded");
    let rev_frac = f1.data_textures[0].as_ref().unwrap().revision;
    let f2 = frac.render_on(1, frac_exact, 1.5);
    assert_clean_stats(&f2, "frac-150-exact");
    assert_eq!(f2.data_textures[0].as_ref().unwrap().revision, rev_frac);
    assert!(frac.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 77,
        bounds: frac_rounded,
        scale: 1.5,
    }));
    frac.tick(FRAME_MS);
    let f3 = frac.render_on(77, frac_exact, 1.5);
    assert_clean_stats(&f3, "frac-150-replug");
    assert_eq!(
        (
            f3.data_textures[0].as_ref().unwrap().width,
            f3.data_textures[0].as_ref().unwrap().height
        ),
        (10, 3)
    );
    assert_eq!(f3.data_textures[0].as_ref().unwrap().revision, rev_frac);
}

#[test]
fn spectrum_dirty_max_walls_24_immediate_render_stays_within_fuel_normal_and_reduce_motion() {
    let factory = built_in_factory();

    // 24 dense staggered mirror windows intersecting the entire dispersed prism fan
    // on 1920x1080 (adversarial MAX_WALLS=24 mirror-box layout).
    let mut walls_24 = Vec::with_capacity(24);
    for idx in 0..24usize {
        let col = idx % 6;
        let row = idx / 6;
        let x = 760.0 + (col as f32) * 165.0 + (row as f32) * 24.0;
        let y = 320.0 + (row as f32) * 140.0 + ((col % 2) as f32) * 35.0;
        walls_24.push(win((idx + 1) as u64, [x, y, 72.0, 96.0]));
    }

    // 1. Normal mode: render immediately on a dirty 24-wall cabinet BEFORE settle().
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(world_policy(NORMAL, SandboxPlanePolicy::Normal, true));
    runner.install(Some(factory.clone()));
    runner.set_window_rects(&walls_24);
    // Deliberately skip `settle()` and `advance()` so `render()` must collect all 24
    // walls, trace from cold state, upload data_texture, and emit the full bench+pass.
    runner.request_output_render(
        1,
        WorldRenderRequest {
            viewport: RectF::new(0.0, 0.0, 1_920.0, 1_080.0),
            scale_factor: 1.0,
            protected: HostProtectedZones::default(),
        },
    );
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);
    let cold_normal = runner.latest_snapshot(1).unwrap();
    assert_clean_stats(&cold_normal, "dirty-24-walls-cold-normal");
    assert!(!cold_normal.decorations.is_empty());
    assert!(cold_normal.data_textures[0].is_some());

    // 2. Under reduce_motion (where the host ignores `wake(0)`), announcing 2 displays
    //    with 24 walls each and rendering dirty display 2 immediately before settle()
    //    must stay well within fuel budget with zero quarantine and 0 wakeups.
    let rm_policy = world_policy(
        AccessibilityOverrides {
            reduce_motion: true,
            ..NORMAL
        },
        SandboxPlanePolicy::Normal,
        true,
    );
    let runner_rm = WorldVmRunner::spawn().unwrap();
    runner_rm.set_policy(rm_policy);
    runner_rm.install(Some(factory));
    // Announce 2 displays and push 24 walls on display 2; step once (tracing display 1
    // first so display 2 remains dirty), then immediately render dirty display 2 under
    // reduce_motion without calling settle().
    assert!(runner_rm.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: DISPLAY_FHD,
        scale: 1.0,
    }));
    let disp2 = [1_920.0, 0.0, 1_920.0, 1_080.0];
    assert!(runner_rm.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: disp2,
        scale: 1.0,
    }));
    let mut walls_both = walls_24.clone();
    for (idx, w) in walls_24.iter().enumerate() {
        walls_both.push(win(
            (idx + 25) as u64,
            [w.rect[0] + 1_920.0, w.rect[1], w.rect[2], w.rect[3]],
        ));
    }
    runner_rm.set_window_rects(&walls_both);
    runner_rm.advance(1_000.0);
    runner_rm.wait_idle();
    assert_eq!(runner_rm.quarantine_reason(), None);

    runner_rm.request_output_render(
        2,
        WorldRenderRequest {
            viewport: RectF::new(disp2[0], disp2[1], disp2[2], disp2[3]),
            scale_factor: 2.0,
            protected: HostProtectedZones::default(),
        },
    );
    runner_rm.wait_idle();
    assert_eq!(runner_rm.quarantine_reason(), None);
    let cold_rm = runner_rm.latest_snapshot(2).unwrap();
    assert_clean_stats(&cold_rm, "dirty-24-walls-cold-reduce-motion");
    assert_eq!(cold_rm.stats.suppressed_by_accessibility, 0);
    assert!(cold_rm
        .decorations
        .iter()
        .any(|d| matches!(d.node.kind, NodeKind::MaterialPass { .. })));

    // 3. A bench with fewer windows is traced more finely, from more rays and with more
    //    evaluations, but no trace costs more than the one against all 24. For every count of
    //    windows on two displays, the step that traces the first and the cold picture of the
    //    second, at twice the scale, stay within the ceiling.
    for count in [1, 4, 8, 10, 11, 16, 20, 24] {
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(world_policy(NORMAL, SandboxPlanePolicy::Normal, true));
        runner.install(Some(built_in_factory()));
        for (output_id, bounds) in [(1, DISPLAY_FHD), (2, disp2)] {
            assert!(runner.push_event(WorldEvent::DisplayLayoutChanged {
                output_id,
                bounds,
                scale: 2.0,
            }));
        }
        let mut walls = walls_24[..count].to_vec();
        for (idx, w) in walls_24[..count].iter().enumerate() {
            walls.push(win(
                (idx + 25) as u64,
                [w.rect[0] + 1_920.0, w.rect[1], w.rect[2], w.rect[3]],
            ));
        }
        runner.set_window_rects(&walls);
        runner.advance(1_000.0);
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None, "{count} walls");
        let step = runner.step_fuel_used();
        assert!(
            step <= fuel_ceiling(),
            "{count} walls: step fuel {step} exceeds 75% ceiling {}",
            fuel_ceiling()
        );
        runner.request_output_render(
            2,
            WorldRenderRequest {
                viewport: RectF::new(disp2[0], disp2[1], disp2[2], disp2[3]),
                scale_factor: 2.0,
                protected: HostProtectedZones::default(),
            },
        );
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None, "{count} walls");
        let cold = runner.latest_snapshot(2).unwrap();
        assert_clean_stats(&cold, &format!("dirty-{count}-walls-second-display-2x"));
    }
}

#[test]
fn spectrum_wgsl_returns_transparent_when_data_texture_absent_or_row_out_of_range() {
    let prepared = prepared_built_in();
    let mat = &prepared.materials[0];
    let slot0_id = world_data_texture_resource_id(0).unwrap();

    // Build a 10x3 data texture populated ONLY for slot 0 (rows 0..2) with a full-screen
    // bright fan covering the entire 128x72 output.
    let mut open_desk = BenchDesk::new(prepared.world_module.clone().unwrap(), &[DISPLAY_HD], &[]);
    open_desk.settle();
    let open_snap = open_desk.render_on(1, DISPLAY_HD, 1.0);
    let slot0_only_tex = open_snap.data_textures.clone();
    assert_eq!(
        (
            slot0_only_tex[0].as_ref().unwrap().width,
            slot0_only_tex[0].as_ref().unwrap().height
        ),
        (10, 3)
    );

    let make_tree = |packed: f32, inputs: Vec<MaterialInput>| {
        let mut uniforms = mat.uniforms;
        uniforms[0] = 128.0;
        uniforms[1] = 72.0;
        uniforms[2] = 1.0;
        uniforms[3] = packed;
        let pass_id = NodeId(10);
        let root_id = NodeId(1);
        let mut tree = SceneTree::new(SceneId(99));
        tree.upsert_node(SceneNode::new(
            pass_id,
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 128.0, 72.0),
                shader_id: mat.shader_id,
                uniforms,
                inputs,
                ping_pong_id: None,
                quality_cost: mat.quality_cost,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            root_id,
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children: vec![pass_id],
            },
        ))
        .unwrap();
        tree.set_root(Some(root_id)).unwrap();
        tree
    };

    // Case 1: upload absent (no input0 bound) while asking for slot 0 (2 fans).
    let absent_tree = make_tree(2.0, Vec::new());
    // Case 2: 10x3 texture bound, but shader asks for slot 1 (row_base = 3, packed = 32 + 2 = 34),
    //         which exceeds texture height 3 and must NOT clamp onto slot 0's rows.
    let oob_row_tree = make_tree(34.0, vec![MaterialInput::Resource(slot0_id)]);

    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let mut r = renderer(tier);
        r.register_verified_material_shader(mat.shader_id, &mat.verified)
            .unwrap();
        r.set_material_living_background_role(mat.shader_id, true, false);
        r.set_material_clock_allowed(mat.shader_id, false);

        let absent_px = r
            .render_scene(&absent_tree, &FrameEvalContext::default(), [128, 72])
            .unwrap()
            .pixels;
        assert!(
            absent_px
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0),
            "{tier:?}: absent input0 must render completely transparent"
        );

        let mut uploaded = [None; MAX_DATA_TEXTURE_SLOTS];
        r.sync_world_data_textures(&slot0_only_tex, &mut uploaded)
            .unwrap();
        let oob_px = r
            .render_scene(&oob_row_tree, &FrameEvalContext::default(), [128, 72])
            .unwrap()
            .pixels;
        assert!(
            oob_px
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0),
            "{tier:?}: out-of-range row_base must render completely transparent rather than clamping onto slot 0"
        );
    }
}

/// The light inside the glass is traced and handed to the material like the light outside it:
/// the open bench's dispersed fan runs from where the white beam enters the prism to its far
/// face, so the prism shows its colours spreading rather than only the white line the material
/// draws on its own.
#[test]
fn spectrum_hands_the_material_the_fans_inside_the_prism() {
    let prepared = prepared_built_in();
    let factory = prepared.world_module.clone().unwrap();
    let mut desk = BenchDesk::new(factory, &[DISPLAY_HD], &[]);
    desk.settle();
    let snap = desk.render_on(1, DISPLAY_HD, 1.0);
    let texture = snap.data_textures[0].as_ref().unwrap();
    let width = texture.width as usize;
    // The prism at 1280 x 720: an upright triangle 0.32 of the height tall, centred at 0.28 and
    // 0.36 of the display.
    let height = 720.0 * 0.32;
    let half = height * 3.0_f32.sqrt().recip();
    let [cx, cy] = [1_280.0 * 0.28, 720.0 * 0.36];
    let prism = [
        [cx - half, cy + height * 0.5],
        [cx, cy - height * 0.5],
        [cx + half, cy + height * 0.5],
    ];
    let inside = |[x, y]: [f32; 2]| {
        (0..3).all(|i| {
            let [ax, ay] = prism[i];
            let [bx, by] = prism[(i + 1) % 3];
            (bx - ax) * (y - ay) - (by - ay) * (x - ax) >= -0.5
        })
    };
    let in_glass = (0..width).filter(|&i| {
        let [p0x, p0y, p1x, p1y] = texture.texels[i];
        let [q0x, q0y, q1x, q1y] = texture.texels[width + i];
        let [lam_lo, lam_hi, energy, flags] = texture.texels[2 * width + i];
        // The module hands over `(300 nm / wavelength)^2`: 0.18 at red's 700 nm, 0.56 at
        // violet's 400 nm.
        let spectral = flags < 1.5 && energy > 0.0 && (lam_lo - lam_hi).abs() > 0.1;
        let middle = [
            (p0x + p1x + q0x + q1x) * 0.25,
            (p0y + p1y + q0y + q1y) * 0.25,
        ];
        spectral && inside(middle)
    });
    assert!(
        in_glass.count() >= 1,
        "no dispersed fan inside the prism: {:?}",
        texture.texels
    );
}
