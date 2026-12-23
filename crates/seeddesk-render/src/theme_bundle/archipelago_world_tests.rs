//! Archipelago's self-contained Theme Bundle 2.0 world module + `LivingBackground` WGSL shader:
//! analytical bathymetry, northwest hillshade relief, engraved 3-part coastline, contour lines,
//! and vector nautical instruments (compass rose, graticule crosses, and top scale comb).

use std::sync::Arc;

use seeddesk_appearance::appearance::theme::{
    bundle::WASM_PAGE_BYTES, named, AssetDecodeBudgets, BundleMaterialRole, WasmDecorationLayer,
};
use seeddesk_scene::{
    FillRule, FrameEvalContext, MaterialInput, NodeId, NodeKind, RectF, SceneId, SceneNode,
    SceneTree, StrokeJoin, TileCacheHint, Transform3D, VectorPathCommand,
};
use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

use super::*;
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::pass3d::pingpong::VerifiedMaterialShader;
use crate::pass3d::shaders::MATERIAL_PASS_PRELUDE_WGSL;
use crate::quality::AccessibilityOverrides;
use crate::sandbox::{
    measured_quality_cost, world_data_texture_resource_id, AnonymizedWindowRect, DecorationLayer,
    HostProtectedZones, OutputSnapshot, SandboxPlanePolicy, WorldEvent, WorldPolicy,
    WorldRenderRequest, WorldVmFactory, WorldVmRunner, WorldWakeState, MAX_DATA_TEXTURE_SLOTS,
    MAX_SANDBOX_NODES, MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
};
use crate::vector::{vector_tile_layout, VectorRasterRequest, MAX_VECTOR_TILE_DIMENSION};
use crate::wgsl::{
    validate_and_compile_with_policy, ShaderCompileWorker, ShaderCompileWorkerConfig, ShaderPolicy,
};
use crate::RenderTier;

const NAME: &str = "archipelago";
const FULL_HD: RectF = RectF::new(0.0, 0.0, 1920.0, 1080.0);
const HD_RENDER: RectF = RectF::new(0.0, 0.0, 640.0, 360.0);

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

fn prepared_built_in() -> PreparedThemeBundle {
    let prepared = prepare_shipped_bundle(NAME, &worker(), &mut renderer(RenderTier::Cpu)).unwrap();
    assert_eq!(prepared.trust, WasmTrustContext::BuiltInTheme);
    assert!(prepared.module.is_none());
    assert!(prepared.world_module.is_some());
    assert_eq!(prepared.materials.len(), 1);
    prepared
}

/// Loads the exact same WGSL + compiled WASM as an external asset repository theme under
/// `STRICT_UNTRUSTED` budgets and an arbitrary renamed theme name.
fn prepared_external(renamed: &str) -> PreparedThemeBundle {
    let compiled = shipped_theme_wasm(NAME).unwrap();
    let mut theme = named(NAME).unwrap();
    theme.name = renamed.to_owned();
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
    assert!(prepared.module.is_none());
    assert!(prepared.world_module.is_some());
    prepared
}

fn policy(accessibility: AccessibilityOverrides, plane_policy: SandboxPlanePolicy) -> WorldPolicy {
    WorldPolicy {
        accessibility,
        plane_policy,
        allow_window_geometry: true,
        ..WorldPolicy::default()
    }
}

fn window(id: u64, rect: [f32; 4]) -> AnonymizedWindowRect {
    AnonymizedWindowRect {
        id,
        rect,
        focused: id == 1,
    }
}

struct ChartDesk {
    runner: WorldVmRunner,
    now: f64,
    max_fuel: u64,
}

impl ChartDesk {
    fn new(factory: WorldVmFactory) -> Self {
        let max_fuel = factory.config().max_fuel_per_frame;
        let runner = WorldVmRunner::spawn().unwrap();
        runner.set_policy(policy(NORMAL, SandboxPlanePolicy::Normal));
        runner.install(Some(factory));
        let mut desk = Self {
            runner,
            now: 1_000.0,
            max_fuel,
        };
        desk.tick(0.0);
        desk
    }

    fn tick(&mut self, dt_ms: f64) {
        self.now += dt_ms;
        self.runner.advance(self.now);
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
    }

    fn show(&mut self, windows: &[AnonymizedWindowRect]) {
        self.runner.set_window_rects(windows);
        self.tick(16.0);
    }

    fn wake(&self) -> WorldWakeState {
        self.runner.wake_state(self.now)
    }

    fn render(&self, output_id: u32, viewport: RectF, scale_factor: f32) -> Arc<OutputSnapshot> {
        self.runner.request_output_render(
            output_id,
            WorldRenderRequest {
                viewport,
                scale_factor,
                protected: HostProtectedZones::default(),
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        self.runner
            .latest_snapshot(output_id)
            .expect("snapshot produced")
    }

    fn try_render(
        &self,
        output_id: u32,
        viewport: RectF,
        scale_factor: f32,
    ) -> Option<Arc<OutputSnapshot>> {
        self.runner.request_output_render(
            output_id,
            WorldRenderRequest {
                viewport,
                scale_factor,
                protected: HostProtectedZones::default(),
            },
        );
        self.runner.wait_idle();
        assert_eq!(self.runner.quarantine_reason(), None);
        self.runner.latest_snapshot(output_id)
    }
}

fn assert_clean_stats(snap: &OutputSnapshot, label: &str) {
    let s = &snap.stats;
    assert_eq!(s.stripped_over_budget, 0, "{label}: over budget");
    assert_eq!(s.stripped_disallowed_layer, 0, "{label}: disallowed layer");
    assert_eq!(s.stripped_forbidden_kind, 0, "{label}: forbidden kind");
    assert_eq!(s.stripped_offscreen, 0, "{label}: offscreen");
    assert_eq!(s.stripped_spoof_overlap, 0, "{label}: spoof overlap");
    assert!(
        snap.decorations.len() < MAX_SANDBOX_NODES,
        "{label}: {} nodes",
        snap.decorations.len()
    );
}

/// Renders an `OutputSnapshot` on `tier` using the prepared bundle's shader and the runner's
/// global `DataTextureSlots` (mirroring `server.rs::bind_world_data_textures_on_decorations`).
fn render_snapshot_on_tier(
    tier: RenderTier,
    bundle: PreparedThemeBundle,
    snap: &OutputSnapshot,
    data_slots: &crate::sandbox::DataTextureSlots,
    overrides: AccessibilityOverrides,
) -> Vec<u8> {
    let mut r = renderer(tier);
    r.set_accessibility(overrides);
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(bundle);
    switcher.commit_on_vblank(&mut r, 1).unwrap();

    let mut revisions = [None; MAX_DATA_TEXTURE_SLOTS];
    r.sync_world_data_textures(data_slots, &mut revisions)
        .unwrap();

    let slot0_id = world_data_texture_resource_id(0).unwrap();
    let has_slot0 = data_slots[0].is_some();

    let scale = snap.request.scale_factor;
    let width = (snap.request.viewport.width * scale).round().max(1.0) as u32;
    let height = (snap.request.viewport.height * scale).round().max(1.0) as u32;
    let scale_xform = if (scale - 1.0).abs() > 1e-4 {
        Transform3D::scale(scale, scale, 1.0)
    } else {
        Transform3D::IDENTITY
    };

    let mut tree = SceneTree::new(SceneId(0xA4C4_1001));
    let root = NodeId(1);
    let mut children = Vec::with_capacity(snap.decorations.len());
    for dec in &snap.decorations {
        let mut node = dec.node.clone();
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
            transform: scale_xform,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Auto,
            children,
        },
    ))
    .unwrap();
    tree.set_root(Some(root)).unwrap();

    let ctx = FrameEvalContext {
        reduce_motion: overrides.reduce_motion,
        ..FrameEvalContext::default()
    };
    r.render_scene(&tree, &ctx, [width, height]).unwrap().pixels
}

fn pixel_rgb(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 3] {
    let at = ((y * width + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2]]
}

fn mean_rgb_patch(pixels: &[u8], width: u32, cx: u32, cy: u32, radius: u32) -> [f32; 3] {
    let mut sum = [0.0f32; 3];
    let mut count = 0.0f32;
    for y in cy.saturating_sub(radius)..=(cy + radius) {
        for x in cx.saturating_sub(radius)..=(cx + radius) {
            let [r, g, b] = pixel_rgb(pixels, width, x, y);
            sum[0] += f32::from(r);
            sum[1] += f32::from(g);
            sum[2] += f32::from(b);
            count += 1.0;
        }
    }
    [sum[0] / count, sum[1] / count, sum[2] / count]
}

fn signed_area_polygon(commands: &[VectorPathCommand]) -> Vec<f32> {
    let mut areas = Vec::new();
    let mut pts: Vec<[f32; 2]> = Vec::new();
    for cmd in commands {
        match *cmd {
            VectorPathCommand::MoveTo { x, y } => {
                if pts.len() >= 3 {
                    areas.push(polygon_signed_area(&pts));
                }
                pts.clear();
                pts.push([x, y]);
            }
            VectorPathCommand::LineTo { x, y } => pts.push([x, y]),
            VectorPathCommand::QuadTo { x1, y1, x, y } => {
                pts.push([x1, y1]);
                pts.push([x, y]);
            }
            VectorPathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                pts.push([x1, y1]);
                pts.push([x2, y2]);
                pts.push([x, y]);
            }
            VectorPathCommand::Close => {
                if pts.len() >= 3 {
                    areas.push(polygon_signed_area(&pts));
                }
                pts.clear();
            }
        }
    }
    if pts.len() >= 3 {
        areas.push(polygon_signed_area(&pts));
    }
    areas
}

fn polygon_signed_area(pts: &[[f32; 2]]) -> f32 {
    let mut sum = 0.0f32;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum
}

#[test]
fn wgsl_policy_sha256_quality_cost_and_manifest_invariants() {
    let theme = named(NAME).expect("archipelago parses");
    let bundle = theme.bundle.as_ref().expect("archipelago carries bundle");
    assert_eq!(bundle.bundle_schema, BUNDLE_SCHEMA);
    assert_eq!(bundle.materials.len(), 1);

    let mat = &bundle.materials[0];
    assert_eq!(mat.id, "archipelago");
    assert_eq!(mat.role, BundleMaterialRole::LivingBackground);
    assert_eq!(mat.wgsl_path, "materials/archipelago.wgsl");
    assert!(mat.kept_under_reduce_motion);
    assert!(!mat.uses_clock);
    assert!(!mat.uses_pointer);
    assert!(!mat.uses_rain);
    assert!(!mat.reads_screen);
    assert_eq!(mat.uniforms[4], 0.84);
    assert_eq!(mat.uniforms[5..], [0.0; 11]);

    let source = shipped_bundle_source(NAME).expect("archipelago bundle source");
    let wgsl_bytes = source
        .read_asset(&mat.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
        .unwrap();
    assert_eq!(bundle_file_sha256(&wgsl_bytes), mat.sha256);

    let wgsl = String::from_utf8(wgsl_bytes).unwrap();
    assert!(
        wgsl.starts_with(MATERIAL_PASS_PRELUDE_WGSL),
        "archipelago.wgsl must begin with MATERIAL_PASS_PRELUDE_WGSL"
    );

    let policy = ShaderPolicy::theme_material();
    let compiled = validate_and_compile_with_policy(&wgsl, &policy)
        .expect("archipelago.wgsl must validate under ShaderPolicy::theme_material()");
    let verified = VerifiedMaterialShader::verify(compiled.clone())
        .expect("archipelago.wgsl must verify for CPU/GLES3/Vulkan");
    assert!(!verified.uses_time());
    assert!(!verified.uses_pointer());
    assert!(verified.reads_input0());
    assert!(!verified.reads_input1());

    let cost = compiled.cost;
    let measured = measured_quality_cost(&cost);
    eprintln!(
        "archipelago.wgsl cost: alu={}, samples={}, stmts={}, loop_depth={}, score={}, measured_quality_cost={}, declared={}",
        cost.estimated_alu_ops,
        cost.estimated_texture_samples,
        cost.statement_count,
        cost.max_loop_depth,
        cost.cost_score,
        measured,
        mat.quality_cost
    );
    assert!(cost.estimated_alu_ops <= policy.max_alu_ops);
    assert!(cost.estimated_texture_samples <= policy.max_texture_samples);
    assert!(cost.statement_count <= policy.max_statements);
    assert!(cost.max_loop_depth <= 1, "merged loop stays at depth 1");
    assert!(cost.cost_score <= policy.max_cost_score);
    assert!(
        mat.quality_cost >= measured,
        "declared quality_cost ({}) must be >= measured_quality_cost ({measured})",
        mat.quality_cost
    );

    // WASM manifest + interface invariants.
    let compiled_wasm = shipped_theme_wasm(NAME).expect("compiled archipelago wasm");
    let iface = read_interface(compiled_wasm.bytes).expect("valid wasm module");
    assert!(iface.imports.iter().all(|(m, _)| m == HOST_MODULE));
    assert!(
        (compiled_wasm.bytes.len() as u64) < AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes,
        "wasm bytes={} must fit STRICT_UNTRUSTED",
        compiled_wasm.bytes.len()
    );
    let wasm = bundle.wasm.as_ref().expect("wasm declared");
    assert_eq!(wasm.path, "wasm/archipelago.wasm");
    assert_eq!(wasm.origin, WasmOriginPolicy::BuiltIn);
    assert_eq!(wasm.allowed_layers, [WasmDecorationLayer::Background]);
    assert!(!wasm.uses_pointer);
    assert!(!wasm.deforms_windows);
    let initial_bytes = (iface.memory_pages as u32) * WASM_PAGE_BYTES;
    eprintln!(
        "archipelago.wasm: {} bytes, {} initial pages ({initial_bytes} B), max_memory_bytes={}",
        compiled_wasm.bytes.len(),
        iface.memory_pages,
        wasm.max_memory_bytes
    );
    assert!(
        wasm.max_memory_bytes >= initial_bytes + WASM_PAGE_BYTES,
        "max_memory_bytes ({}) must keep at least 1 spare WASM page above initial ({initial_bytes})",
        wasm.max_memory_bytes
    );
}

#[test]
fn built_in_external_repository_and_random_name_parity() {
    let own_bundle = prepared_built_in();
    let ext_bundle = prepared_external("uncharted-shoals-7f3a");
    assert_ne!(
        own_bundle.materials[0].shader_id, ext_bundle.materials[0].shader_id,
        "renamed theme gets a distinct shader id"
    );

    let own_factory = own_bundle.world_module.clone().unwrap();
    let ext_factory = ext_bundle.world_module.clone().unwrap();
    assert_eq!(
        own_factory.config().max_fuel_per_frame,
        ext_factory.config().max_fuel_per_frame
    );
    assert_eq!(
        own_factory.config().max_memory_bytes,
        ext_factory.config().max_memory_bytes
    );

    let mut own = ChartDesk::new(own_factory);
    let mut ext = ChartDesk::new(ext_factory);

    let windows = [
        window(1, [120.0, 90.0, 170.0, 110.0]),
        window(2, [370.0, 140.0, 150.0, 100.0]),
    ];
    own.show(&windows);
    ext.show(&windows);
    assert_eq!(own.wake(), WorldWakeState::Idle);
    assert_eq!(ext.wake(), WorldWakeState::Idle);

    let snap_own = own.render(1, HD_RENDER, 1.0);
    let snap_ext = ext.render(1, HD_RENDER, 1.0);
    assert_clean_stats(&snap_own, "built-in");
    assert_clean_stats(&snap_ext, "external-renamed");
    assert_eq!(snap_own.fuel_used, snap_ext.fuel_used);
    assert_eq!(snap_own.decorations.len(), snap_ext.decorations.len());

    // MaterialPass binds each bundle's own derived shader_id via material_id(0), with identical
    // bounds, uniforms, and vector overlays.
    for (a, b) in snap_own.decorations.iter().zip(&snap_ext.decorations) {
        assert_eq!(a.layer, b.layer);
        match (&a.node.kind, &b.node.kind) {
            (
                NodeKind::MaterialPass {
                    bounds: ba,
                    shader_id: sa,
                    uniforms: ua,
                    ..
                },
                NodeKind::MaterialPass {
                    bounds: bb,
                    shader_id: sb,
                    uniforms: ub,
                    ..
                },
            ) => {
                assert_eq!(*sa, own_bundle.materials[0].shader_id);
                assert_eq!(*sb, ext_bundle.materials[0].shader_id);
                assert_eq!(ba, bb);
                assert_eq!(ua, ub);
            }
            (ka, kb) => assert_eq!(ka, kb),
        }
    }

    // Data textures and rendered pixels match bit-for-bit across BuiltIn and ExternalRepository.
    let tex_own = own.runner.data_textures();
    let tex_ext = ext.runner.data_textures();
    assert_eq!(
        tex_own[0].as_ref().unwrap().texels,
        tex_ext[0].as_ref().unwrap().texels
    );

    let px_own = render_snapshot_on_tier(RenderTier::Cpu, own_bundle, &snap_own, &tex_own, NORMAL);
    let px_ext = render_snapshot_on_tier(RenderTier::Cpu, ext_bundle, &snap_ext, &tex_ext, NORMAL);
    assert_eq!(
        px_own, px_ext,
        "renamed external theme must render identically"
    );
}

#[test]
fn cpu_gles3_and_vulkan_render_islands_coastlines_and_instruments_in_parity() {
    let mut desk = ChartDesk::new(prepared_built_in().world_module.unwrap());

    // Empty sea snapshot.
    desk.show(&[]);
    let empty_snap = desk.render(1, HD_RENDER, 1.0);
    let empty_tex = desk.runner.data_textures();
    assert_clean_stats(&empty_snap, "empty-sea");
    let empty_slot0 = empty_tex[0].as_ref().expect("slot 0 initialized");
    assert_eq!((empty_slot0.width, empty_slot0.height), (16, 1));
    let rev_after_empty = empty_slot0.revision;

    // Re-rendering stationary empty sea must NOT rewrite data texture slot 0.
    let _ = desk.render(1, HD_RENDER, 1.0);
    assert_eq!(
        desk.runner.data_texture(0).unwrap().revision,
        rev_after_empty
    );

    // Windows open: raise two islands and verify z-order invariance on data texture revision.
    let win_a = window(1, [110.0, 110.0, 150.0, 110.0]);
    let win_b = window(2, [340.0, 140.0, 140.0, 100.0]);
    desk.show(&[win_a, win_b]);
    let island_snap = desk.render(1, HD_RENDER, 1.0);
    let island_tex = desk.runner.data_textures();
    assert_clean_stats(&island_snap, "two-islands");
    let rev_with_windows = island_tex[0].as_ref().unwrap().revision;
    assert!(rev_with_windows > rev_after_empty);

    // Reversing window order must produce the exact same sorted wall row and skip upload.
    desk.show(&[win_b, win_a]);
    let _ = desk.render(1, HD_RENDER, 1.0);
    assert_eq!(
        desk.runner.data_texture(0).unwrap().revision,
        rev_with_windows,
        "window z-order permutation must not rewrite slot 0"
    );

    let mut tier_frames: Vec<(RenderTier, Vec<u8>)> = Vec::new();
    let w = HD_RENDER.width as u32;
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let empty_px =
            render_snapshot_on_tier(tier, prepared_built_in(), &empty_snap, &empty_tex, NORMAL);
        let island_px =
            render_snapshot_on_tier(tier, prepared_built_in(), &island_snap, &island_tex, NORMAL);

        // 1. Empty sea around island A center (185, 165) is deep dark blue.
        let sea_a = mean_rgb_patch(&empty_px, w, 185, 165, 6);
        assert!(
            sea_a[2] > sea_a[0] + 20.0 && sea_a[0] < 45.0,
            "{tier:?}: expected deep blue sea at (185, 165), got {sea_a:?}"
        );

        // 2. With windows open, island A raises warm green/sand highlands well above sea level.
        let land_a = mean_rgb_patch(&island_px, w, 185, 165, 6);
        let land_delta = (land_a[0] - sea_a[0]).abs()
            + (land_a[1] - sea_a[1]).abs()
            + (land_a[2] - sea_a[2]).abs();
        assert!(
            land_delta > 60.0 && land_a[1] > sea_a[1] + 25.0,
            "{tier:?}: window must visibly raise an island (sea={sea_a:?}, land={land_a:?})"
        );

        // 3. Warm golden sand beach (#ffde99 -> high R & G) appears along the island's slope.
        let mut sand_pixels = 0usize;
        for y in 40..320 {
            for x in 20..520 {
                let [r, g, b] = pixel_rgb(&island_px, w, x, y);
                if r > 170 && g > 145 && r > b + 30 {
                    sand_pixels += 1;
                }
            }
        }
        assert!(
            sand_pixels > 200,
            "{tier:?}: expected visible golden sand beach/coastline, found {sand_pixels} px"
        );

        // 4. Compass rose is visibly drawn in the top-right corner even on empty sea
        //    (side = 72, margin = 15 -> center ~(589, 51)).
        let mut rose_bright = 0usize;
        for y in 15..90 {
            for x in 550..628 {
                let [r, g, b] = pixel_rgb(&empty_px, w, x, y);
                if r > 160 && g > 140 && r > b + 20 {
                    rose_bright += 1;
                }
            }
        }
        assert!(
            rose_bright > 120,
            "{tier:?}: expected visible brass/ivory compass rose in top-right, found {rose_bright} px"
        );

        // 5. Top scale bar / graticule marks are present in the top margin & sea.
        let mut scale_marks = 0usize;
        for y in 4..14 {
            for x in 20..620 {
                let [r, g, _] = pixel_rgb(&empty_px, w, x, y);
                if r > 70 && g > 70 {
                    scale_marks += 1;
                }
            }
        }
        assert!(
            scale_marks > 50,
            "{tier:?}: expected visible top scale bar, found {scale_marks} px"
        );

        tier_frames.push((tier, island_px));
    }

    // Cross-tier parity: CPU vs GLES3 vs Vulkan rendered images agree closely.
    let cpu_px = &tier_frames[0].1;
    for (tier, px) in &tier_frames[1..] {
        assert_eq!(cpu_px.len(), px.len());
        let mut total_diff = 0u64;
        let mut channels = 0u64;
        for (a, b) in cpu_px.as_chunks::<4>().0.iter().zip(px.as_chunks::<4>().0) {
            for c in 0..3 {
                total_diff += u64::from(a[c].abs_diff(b[c]));
                channels += 1;
            }
        }
        let mean_diff = total_diff as f64 / channels as f64;
        assert!(
            mean_diff < 2.5,
            "CPU vs {tier:?} mean RGB diff too large: {mean_diff:.3}"
        );
    }
}

#[test]
fn hidpi_resolutions_stay_within_tile_budget_winding_and_eager_fuel() {
    let mut desk = ChartDesk::new(prepared_built_in().world_module.unwrap());
    let mut worst_fuel = 0u64;
    let mut worst_tile = 0u32;

    for (width, height) in [
        (640.0, 360.0),
        (800.0, 600.0),
        (1080.0, 1920.0),
        (1920.0, 1080.0),
        (2560.0, 1440.0),
        (5120.0, 1440.0),
        (7680.0, 2160.0),
    ] {
        // Place 16 windows across this viewport to exercise worst-case wall + overlay cost.
        let windows: Vec<_> = (0..16)
            .map(|i| {
                let col = (i % 4) as f32;
                let row = (i / 4) as f32;
                window(
                    (i + 1) as u64,
                    [
                        width * (0.06 + 0.22 * col),
                        height * (0.10 + 0.20 * row),
                        width * 0.14,
                        height * 0.14,
                    ],
                )
            })
            .collect();
        desk.show(&windows);

        for scale in [1.0f32, 2.0, 3.0] {
            let label = format!("{width}x{height}@{scale}x");
            let snap = desk.render(1, RectF::new(0.0, 0.0, width, height), scale);
            assert_clean_stats(&snap, &label);
            worst_fuel = worst_fuel.max(snap.fuel_used);
            assert!(
                snap.fuel_used * 4 <= desk.max_fuel * 3,
                "{label}: render fuel {} exceeds 75% of declared {}",
                snap.fuel_used,
                desk.max_fuel
            );

            // Exactly 1 fullscreen LivingBackground MaterialPass + bounded VectorPaths.
            let mat_passes = snap
                .decorations
                .iter()
                .filter(|d| matches!(d.node.kind, NodeKind::MaterialPass { .. }))
                .count();
            assert_eq!(mat_passes, 1, "{label}: expected 1 MaterialPass");

            let paths = snap.vector_paths();
            assert!(!paths.is_empty(), "{label}: expected instrument vectors");
            assert!(
                paths.len() < MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
                "{label}: too many paths ({})",
                paths.len()
            );
            let total_cmds: usize = paths.iter().map(|p| p.commands.len()).sum();
            assert!(
                total_cmds < MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME,
                "{label}: too many commands ({total_cmds})"
            );

            for path in paths {
                assert_eq!(path.layer, DecorationLayer::Background, "{label}");
                if let Some(stroke) = path.stroke {
                    assert_eq!(
                        stroke.join,
                        StrokeJoin::Bevel,
                        "{label}: all strokes must use LineJoin::Bevel"
                    );
                }
                if path.fill.is_some() {
                    assert_eq!(
                        path.fill_rule,
                        FillRule::NonZero,
                        "{label}: filled paths must use NonZero winding"
                    );
                    for area in signed_area_polygon(path.commands) {
                        assert!(
                            area > 0.0,
                            "{label}: filled sub-path must be CW (positive screen area), got {area}"
                        );
                    }
                }
                let req = VectorRasterRequest {
                    commands: path.commands,
                    fill: path.fill,
                    stroke: path.stroke,
                    fill_rule: path.fill_rule,
                    scale,
                };
                let tile = vector_tile_layout(&req).expect("valid vector tile");
                let side = tile.width.max(tile.height);
                worst_tile = worst_tile.max(side);
                assert!(
                    side <= MAX_VECTOR_TILE_DIMENSION,
                    "{label}: tile {}x{} exceeds {MAX_VECTOR_TILE_DIMENSION}",
                    tile.width,
                    tile.height
                );
                assert_eq!(
                    tile.scale, scale,
                    "{label}: tile must not downsample (got {}x{} at {})",
                    tile.width, tile.height, tile.scale
                );
            }
        }
    }
    eprintln!(
        "archipelago HiDPI peak: render_fuel={worst_fuel}/{}, max_tile_side={worst_tile}/{MAX_VECTOR_TILE_DIMENSION}",
        desk.max_fuel
    );

    // Portrait 16:9 (1080x1920): graticule must emit all 9 rows (not truncate at 8).
    desk.show(&[]);
    let portrait = desk.render(1, RectF::new(0.0, 0.0, 1080.0, 1920.0), 1.0);
    assert_clean_stats(&portrait, "portrait-1080x1920");
    let mut graticule_rows: Vec<i32> = portrait
        .vector_paths()
        .into_iter()
        .filter(|p| p.fill.is_none() && p.commands.len() == 8)
        .map(|p| (p.bounds.y + p.bounds.height * 0.5).round() as i32)
        .collect();
    graticule_rows.sort_unstable();
    graticule_rows.dedup();
    assert_eq!(
        graticule_rows.len(),
        9,
        "portrait 1080x1920 must draw all 9 graticule rows, got {graticule_rows:?}"
    );
    assert!(
        *graticule_rows.last().unwrap() > 1700,
        "bottom portrait graticule row missing: {graticule_rows:?}"
    );

    // Compass rose minimum size stays clamped at legacy 60 logical px on compact viewports.
    let compact = desk.render(1, RectF::new(0.0, 0.0, 300.0, 180.0), 1.0);
    assert_clean_stats(&compact, "compact-300x180");
    let max_rose_side = compact
        .vector_paths()
        .into_iter()
        .filter(|p| p.fill.is_some())
        .map(|p| p.bounds.width.max(p.bounds.height))
        .fold(0.0f32, f32::max);
    // Cardinal tips reach 67/72 of half-side -> diameter ~= 60 * 67/72 = 55.83 px (> 52, vs ~44.7 at 48).
    assert!(
        max_rose_side > 52.0,
        "compass rose must keep legacy min side 60 (got max filled span {max_rose_side:.2})"
    );
}

#[test]
fn multi_display_64_windows_256_event_flood_fractional_scale_and_9_to_11_displays() {
    let mut desk = ChartDesk::new(prepared_built_in().world_module.unwrap());

    // 1. 256-event flood including display announcements, window churn, and overflow resync.
    for i in 0..8u32 {
        assert!(desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: i + 1,
            bounds: [i as f32 * 1920.0, 0.0, 1920.0, 1080.0],
            scale: 1.0,
        }));
    }
    for i in 0..247u64 {
        let _ = desk.runner.push_event(WorldEvent::WindowMoved {
            window_id: (i % 64) + 1,
            rect: [
                (i % 8) as f32 * 1920.0 + 100.0 + (i % 5) as f32 * 40.0,
                120.0,
                280.0,
                200.0,
            ],
            velocity: [12.0, -4.0],
            timestamp_ms: desk.now + i as f64,
        });
    }
    let _ = desk
        .runner
        .push_event(WorldEvent::OverflowResync { dropped_count: 17 });

    // 64 windows: 20 on display 1 (testing 16-wall cap) + 2 slivers (< 1 px) on display 2
    // (must be dropped) + 6 ordinary windows on each of displays 2..=8.
    let mut all_windows = Vec::with_capacity(64);
    for i in 0..20u64 {
        all_windows.push(window(
            i + 1,
            [
                80.0 + (i % 5) as f32 * 300.0,
                100.0 + (i / 5) as f32 * 220.0,
                200.0,
                140.0,
            ],
        ));
    }
    // Two subnormal/sliver windows (< 1.0 logical px) on display 2 must be dropped.
    all_windows.push(window(21, [1920.0 + 300.0, 200.0, 0.4, 200.0]));
    all_windows.push(window(22, [1920.0 + 400.0, 200.0, 200.0, 0.25]));
    let mut next_id = 23u64;
    for disp in 1..8u32 {
        for k in 0..6u32 {
            if all_windows.len() == 64 {
                break;
            }
            all_windows.push(window(
                next_id,
                [
                    disp as f32 * 1920.0 + 140.0 + (k % 3) as f32 * 460.0,
                    160.0 + (k / 3) as f32 * 380.0,
                    240.0,
                    160.0,
                ],
            ));
            next_id += 1;
        }
    }
    assert_eq!(all_windows.len(), 64);
    desk.show(&all_windows);
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    assert!(
        desk.runner.step_fuel_used() * 4 <= desk.max_fuel * 3,
        "256-event step fuel {} exceeded 75% of {}",
        desk.runner.step_fuel_used(),
        desk.max_fuel
    );

    // Render all 8 displays: each gets its own row (0..8) in data texture slot 0.
    for disp in 0..8u32 {
        let vp = RectF::new(disp as f32 * 1920.0, 0.0, 1920.0, 1080.0);
        let snap = desk.render(disp + 1, vp, 1.0);
        assert_clean_stats(&snap, &format!("display-{}", disp + 1));
        assert!(snap.fuel_used * 4 <= desk.max_fuel * 3);
        let mat_uniforms = snap
            .decorations
            .iter()
            .find_map(|d| match &d.node.kind {
                NodeKind::MaterialPass { uniforms, .. } => Some(*uniforms),
                _ => None,
            })
            .expect("display emits MaterialPass");
        let packed = mat_uniforms[3];
        let row = (packed / 32.0).floor() as u32;
        let wall_count = (packed - (row as f32) * 32.0).round() as usize;
        assert_eq!(row, disp, "display {} must use row {disp}", disp + 1);
        if disp == 0 {
            assert_eq!(wall_count, 16, "display 1 caps at 16 walls");
        } else if disp == 1 {
            // Slivers were ignored; only the 6 ordinary windows remain.
            assert_eq!(wall_count, 6, "display 2 drops <1px slivers");
        } else {
            assert!(wall_count > 0 && wall_count <= 6);
        }
    }
    let tex8 = desk.runner.data_texture(0).expect("slot 0 populated");
    assert_eq!((tex8.width, tex8.height), (16, 8));
    let rev_stable = tex8.revision;

    // Displays 9..=11 on the stationary frame stay empty without thrashing slot 0.
    for extra in 9..=11u32 {
        let vp = RectF::new((extra - 1) as f32 * 1920.0, 0.0, 1920.0, 1080.0);
        let snap = desk.render(extra, vp, 1.0);
        assert!(
            snap.decorations.is_empty(),
            "display {extra} past cap 8 must stay empty without eviction"
        );
    }
    assert_eq!(
        desk.runner.data_texture(0).unwrap().revision,
        rev_stable,
        "overflow displays 9..11 must not thrash slot 0"
    );

    // Across multiple steps with rotated/reversed draw order, displays 9..=11 must NEVER evict
    // or thrash any of the 8 active slotted displays (primary stays pinned in row 0).
    let row_of_snap = |snap: &OutputSnapshot| -> Option<u32> {
        snap.decorations.iter().find_map(|d| match &d.node.kind {
            NodeKind::MaterialPass { uniforms, .. } => Some((uniforms[3] / 32.0).floor() as u32),
            _ => None,
        })
    };
    for round in 0..4u32 {
        let mut order: Vec<u32> = (0..8u32).collect();
        if !round.is_multiple_of(2) {
            order.reverse();
        } else {
            order.rotate_left((round as usize * 3) % 8);
        }
        // Step via a harmless window micro-nudge on display 8 so `step_epoch` advances each round.
        all_windows[63].rect[0] += if round.is_multiple_of(2) { 1.0 } else { -1.0 };
        desk.show(&all_windows);

        for extra in 9..=11u32 {
            let vp = RectF::new((extra - 1) as f32 * 1920.0, 0.0, 1920.0, 1080.0);
            let snap = desk.render(extra, vp, 1.0);
            assert!(
                snap.decorations.is_empty(),
                "round {round} pre-render: display {extra} past cap 8 must stay empty without eviction"
            );
        }
        for disp in order {
            let vp = RectF::new(disp as f32 * 1920.0, 0.0, 1920.0, 1080.0);
            let snap = desk.render(disp + 1, vp, 1.0);
            assert_clean_stats(&snap, &format!("round-{round}-display-{}", disp + 1));
            assert_eq!(
                row_of_snap(&snap),
                Some(disp),
                "round {round}: display {} must remain pinned in row {disp} without eviction",
                disp + 1
            );
        }
        for extra in 9..=11u32 {
            let vp = RectF::new((extra - 1) as f32 * 1920.0, 0.0, 1920.0, 1080.0);
            let snap = desk.render(extra, vp, 1.0);
            assert!(
                snap.decorations.is_empty(),
                "round {round} post-render: display {extra} past cap 8 must stay empty without eviction"
            );
        }
    }
    // Display 1 is still intact in row 0 after multi-step rotated/reversed rounds.
    let disp1_again = desk.render(1, FULL_HD, 1.0);
    assert_eq!(row_of_snap(&disp1_again), Some(0));
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // Stationary idle check: advancing 60 seconds causes ZERO additional world_step calls.
    let steps_before = desk.runner.call_counts().steps;
    desk.tick(60_000.0);
    assert_eq!(desk.runner.call_counts().steps, steps_before);
    assert_eq!(desk.wake(), WorldWakeState::Idle);

    // 2. Multi-display visual isolation: 2 displays, window ONLY on display 1 -> rendering both
    //    against the single global data_textures() shows island on display 1 and empty sea on
    //    display 2!
    let mut iso = ChartDesk::new(prepared_built_in().world_module.unwrap());
    let d1 = RectF::new(0.0, 0.0, 640.0, 360.0);
    let d2 = RectF::new(640.0, 0.0, 640.0, 360.0);
    iso.show(&[window(1, [160.0, 100.0, 220.0, 140.0])]);
    let s1 = iso.render(1, d1, 1.0);
    let s2 = iso.render(2, d2, 1.0);
    let shared_slots = iso.runner.data_textures();
    assert_eq!(
        (
            shared_slots[0].as_ref().unwrap().width,
            shared_slots[0].as_ref().unwrap().height
        ),
        (16, 2)
    );
    let px1 = render_snapshot_on_tier(
        RenderTier::Cpu,
        prepared_built_in(),
        &s1,
        &shared_slots,
        NORMAL,
    );
    let px2 = render_snapshot_on_tier(
        RenderTier::Cpu,
        prepared_built_in(),
        &s2,
        &shared_slots,
        NORMAL,
    );
    let center1 = mean_rgb_patch(&px1, 640, 270, 170, 6);
    let center2 = mean_rgb_patch(&px2, 640, 270, 170, 6);
    assert!(
        center1[1] > center2[1] + 30.0 && center2[2] > center2[0] + 20.0,
        "display 1 must show island while display 2 stays empty sea (d1={center1:?}, d2={center2:?})"
    );

    // 3. 150% fractional-scale tolerance (+/-2.0 logical px: 2560 @ 150% -> 1706.67 vs 1707).
    let mut frac = ChartDesk::new(prepared_built_in().world_module.unwrap());
    assert!(frac.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: [0.0, 0.0, 1707.0, 960.0],
        scale: 1.5,
    }));
    frac.show(&[window(1, [300.0, 220.0, 340.0, 220.0])]);
    let frac_vp = RectF::new(0.0, 0.0, 2560.0 / 1.5, 1440.0 / 1.5);
    let snap_frac = frac.render(1, frac_vp, 1.5);
    assert_clean_stats(&snap_frac, "fractional-150");
    assert_eq!(
        (
            frac.runner.data_texture(0).unwrap().width,
            frac.runner.data_texture(0).unwrap().height
        ),
        (16, 1),
        "150% fractional viewport must reuse slot 0 rather than allocating a second slot"
    );
    let rev_frac = frac.runner.data_texture(0).unwrap().revision;
    // Re-announcing integer bounds after fractional render keeps the same slot & idle state.
    assert!(frac.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: [0.0, 0.0, 1707.0, 960.0],
        scale: 1.5,
    }));
    frac.tick(16.0);
    let snap_again = frac.render(1, frac_vp, 1.5);
    assert_clean_stats(&snap_again, "fractional-150-reannounced");
    assert_eq!(frac.runner.data_texture(0).unwrap().revision, rev_frac);
    assert_eq!(frac.wake(), WorldWakeState::Idle);

    // CRTC replug under a brand-new output_id with fractional 1706.67x960 vs prior integer
    // 1707x960: after 2 steps without output_id 1, output_id 42 matches slot 0 via <= 2.0 px
    // bounds tolerance and reuses row 0 without growing the data texture to 16x2.
    frac.show(&[window(1, [302.0, 220.0, 340.0, 220.0])]);
    frac.show(&[window(1, [300.0, 220.0, 340.0, 220.0])]);
    let snap_replug = frac.render(42, frac_vp, 1.5);
    assert_clean_stats(&snap_replug, "fractional-150-crtc-replug");
    assert_eq!(
        row_of_snap(&snap_replug),
        Some(0),
        "CRTC replug output_id 42 (1706.67 vs 1707) must reuse slot 0 via +/-2 px bounds match"
    );
    assert_eq!(
        (
            frac.runner.data_texture(0).unwrap().width,
            frac.runner.data_texture(0).unwrap().height
        ),
        (16, 1),
        "CRTC replug must keep 16x1 data texture rather than allocating a second slot"
    );
    assert_eq!(frac.wake(), WorldWakeState::Idle);
}

#[test]
fn accessibility_reduce_motion_keeps_chart_while_high_contrast_effects_off_and_lock_silence() {
    let mut desk = ChartDesk::new(prepared_built_in().world_module.unwrap());
    let windows = [window(1, [140.0, 110.0, 180.0, 120.0])];
    desk.show(&windows);
    let baseline = desk.render(1, HD_RENDER, 1.0);
    let baseline_tex = desk.runner.data_textures();
    assert_clean_stats(&baseline, "baseline");
    assert!(!baseline.decorations.is_empty());

    // 1. Reduce motion: chart stays fully visible (MaterialPass kept_under_reduce_motion + vector
    //    instruments) with ZERO wakeups.
    let reduced = AccessibilityOverrides {
        reduce_motion: true,
        ..NORMAL
    };
    desk.runner
        .set_policy(policy(reduced, SandboxPlanePolicy::Normal));
    desk.tick(16.0);
    let snap_reduced = desk.render(1, HD_RENDER, 1.0);
    assert_clean_stats(&snap_reduced, "reduce-motion");
    assert_eq!(snap_reduced.stats.suppressed_by_accessibility, 0);
    assert_eq!(snap_reduced.decorations.len(), baseline.decorations.len());
    assert!(snap_reduced
        .decorations
        .iter()
        .any(|d| matches!(d.node.kind, NodeKind::MaterialPass { .. })));
    assert_eq!(desk.wake(), WorldWakeState::Idle);
    let steps_before = desk.runner.call_counts().steps;
    desk.tick(30_000.0);
    assert_eq!(desk.runner.call_counts().steps, steps_before);

    // Rendered pixels under reduce_motion still show the island identically.
    let px_normal = render_snapshot_on_tier(
        RenderTier::Cpu,
        prepared_built_in(),
        &baseline,
        &baseline_tex,
        NORMAL,
    );
    let px_reduced = render_snapshot_on_tier(
        RenderTier::Cpu,
        prepared_built_in(),
        &snap_reduced,
        &desk.runner.data_textures(),
        reduced,
    );
    assert_eq!(
        px_normal, px_reduced,
        "reduce_motion must keep Archipelago's still chart identical"
    );

    // 2. High contrast, screen_effects_off, and ExclusiveLock all silence cleanly and resume.
    let normal_policy = policy(NORMAL, SandboxPlanePolicy::Normal);
    for (label, silent_policy) in [
        (
            "high-contrast",
            policy(
                AccessibilityOverrides {
                    high_contrast: true,
                    ..NORMAL
                },
                SandboxPlanePolicy::Normal,
            ),
        ),
        (
            "screen-effects-off",
            policy(
                AccessibilityOverrides {
                    screen_effects_off: true,
                    ..NORMAL
                },
                SandboxPlanePolicy::Normal,
            ),
        ),
        (
            "exclusive-lock",
            policy(NORMAL, SandboxPlanePolicy::ExclusiveLock),
        ),
    ] {
        desk.runner.set_policy(silent_policy);
        desk.tick(16.0);
        let silenced = desk.try_render(1, HD_RENDER, 1.0);
        let shown_count = silenced.map_or(0, |s| s.decorations.len());
        assert_eq!(shown_count, 0, "{label} must silence all decorations");
        assert_eq!(desk.wake(), WorldWakeState::Idle, "{label}");

        // Restore normal policy and verify full resumption.
        desk.runner.set_policy(normal_policy);
        desk.tick(16.0);
        let resumed = desk.render(1, HD_RENDER, 1.0);
        assert_clean_stats(&resumed, &format!("{label}-resumed"));
        assert_eq!(resumed.decorations.len(), baseline.decorations.len());
        assert_eq!(desk.wake(), WorldWakeState::Idle);
    }

    // 3. Disallowing window geometry leaves empty deep sea + instruments with 0 walls.
    desk.runner.set_policy(WorldPolicy {
        allow_window_geometry: false,
        ..WorldPolicy::default()
    });
    desk.tick(16.0);
    let no_geom = desk.render(1, HD_RENDER, 1.0);
    assert_clean_stats(&no_geom, "no-window-geometry");
    let wall_packed = no_geom
        .decorations
        .iter()
        .find_map(|d| match &d.node.kind {
            NodeKind::MaterialPass { uniforms, .. } => Some(uniforms[3]),
            _ => None,
        })
        .expect("empty sea MaterialPass still drawn");
    assert_eq!(wall_packed, 0.0, "no windows exposed -> wall_count == 0");

    // 4. Direct SceneRenderer LivingBackground material handling under accessibility modes:
    //    reduce_motion keeps the still chart material; high_contrast and screen_effects_off
    //    suppress the material pass and fall back cleanly to the plain desktop background.
    let sentinel_bg = seeddesk_scene::ColorRgba([0.9, 0.1, 0.8, 1.0]);
    let render_direct_material = |overrides: AccessibilityOverrides| -> Vec<u8> {
        let mut r = renderer(RenderTier::Cpu);
        r.set_background(sentinel_bg);
        r.set_accessibility(overrides);
        let bundle = prepared_built_in();
        let shader_id = bundle.materials[0].shader_id;
        let uniforms = bundle.materials[0].uniforms;
        let mut switcher = AtomicThemeSwitcher::new();
        switcher.stage(bundle);
        switcher.commit_on_vblank(&mut r, 1).unwrap();

        let mut tree = SceneTree::new(SceneId(0xA4C4_2002));
        tree.upsert_node(SceneNode::new(
            NodeId(2),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 64.0, 36.0),
                shader_id,
                uniforms,
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: 15,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children: vec![NodeId(2)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        let ctx = FrameEvalContext {
            reduce_motion: overrides.reduce_motion,
            ..FrameEvalContext::default()
        };
        r.render_scene(&tree, &ctx, [64, 36]).unwrap().pixels
    };

    let direct_normal = render_direct_material(NORMAL);
    let direct_reduced = render_direct_material(AccessibilityOverrides {
        reduce_motion: true,
        ..NORMAL
    });
    let direct_hc = render_direct_material(AccessibilityOverrides {
        high_contrast: true,
        ..NORMAL
    });
    let direct_off = render_direct_material(AccessibilityOverrides {
        screen_effects_off: true,
        ..NORMAL
    });
    assert_eq!(
        direct_normal, direct_reduced,
        "LivingBackground material must stay identical under reduce_motion"
    );
    let normal_px = pixel_rgb(&direct_normal, 64, 32, 18);
    assert!(
        normal_px[2] > normal_px[0] + 20,
        "normal material must render deep blue sea, got {normal_px:?}"
    );
    for (label, suppressed_px) in [
        ("high_contrast", &direct_hc),
        ("screen_effects_off", &direct_off),
    ] {
        let px = pixel_rgb(suppressed_px, 64, 32, 18);
        assert!(
            px[0] > 200 && px[2] > 180 && px[1] < 50,
            "{label} must suppress the LivingBackground material back to sentinel clear, got {px:?}"
        );
    }
}

#[test]
fn hot_plug_lru_mirror_to_unmirror_and_out_of_range_row_empty_sea() {
    // (a) 36 hot-plugs of secondary displays beside a stable primary display: primary stays in
    //     slot 0 without ever being evicted or blanked, and every secondary display renders.
    let mut desk = ChartDesk::new(prepared_built_in().world_module.unwrap());
    let primary_vp = FULL_HD;
    let primary_win = window(1, [240.0, 260.0, 320.0, 220.0]);
    assert!(desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: [0.0, 0.0, 1920.0, 1080.0],
        scale: 1.0,
    }));
    desk.show(&[primary_win]);
    let initial_primary = desk.render(1, primary_vp, 1.0);
    assert_clean_stats(&initial_primary, "hotplug-primary-init");

    for plug in 0..36u32 {
        let sec_id = 10 + plug;
        let sec_x = 1920.0 + (plug % 4) as f32 * 64.0;
        let sec_vp = RectF::new(sec_x, 0.0, 1280.0, 720.0);
        let sec_win = window(100 + u64::from(plug), [sec_x + 200.0, 180.0, 260.0, 180.0]);
        assert!(desk.runner.push_event(WorldEvent::DisplayLayoutChanged {
            output_id: sec_id,
            bounds: [sec_x, 0.0, 1280.0, 720.0],
            scale: 1.0,
        }));
        desk.show(&[primary_win, sec_win]);

        let p_snap = desk.render(1, primary_vp, 1.0);
        let s_snap = desk.render(sec_id, sec_vp, 1.0);
        assert_clean_stats(&p_snap, &format!("hotplug-primary-{plug}"));
        assert_clean_stats(&s_snap, &format!("hotplug-secondary-{plug}"));

        let extract_row_and_walls = |snap: &OutputSnapshot| -> (u32, usize) {
            let u = snap
                .decorations
                .iter()
                .find_map(|d| match &d.node.kind {
                    NodeKind::MaterialPass { uniforms, .. } => Some(*uniforms),
                    _ => None,
                })
                .expect("MaterialPass emitted");
            let row = (u[3] / 32.0).floor() as u32;
            let walls = (u[3] - row as f32 * 32.0).round() as usize;
            (row, walls)
        };
        let (p_row, p_walls) = extract_row_and_walls(&p_snap);
        let (s_row, s_walls) = extract_row_and_walls(&s_snap);
        assert_eq!(
            (p_row, p_walls),
            (0, 1),
            "plug {plug}: primary must stay pinned in row 0 with its island"
        );
        assert!(
            (1..8).contains(&s_row) && s_walls == 1,
            "plug {plug}: secondary display {sec_id} must recycle a stale slot (row={s_row}, walls={s_walls})"
        );
        assert_eq!(desk.wake(), WorldWakeState::Idle);
    }

    // (b) Mirror -> unmirror transition: both displays start mirrored on identical [0, 0, 640, 360]
    //     and keep distinct slots; after unmirroring Display 2 to [640, 0, 640, 360], each display
    //     renders strictly its own islands against the shared global data texture.
    let mut mirror = ChartDesk::new(prepared_built_in().world_module.unwrap());
    let shared_vp = RectF::new(0.0, 0.0, 640.0, 360.0);
    assert!(mirror.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: [0.0, 0.0, 640.0, 360.0],
        scale: 1.0,
    }));
    assert!(mirror.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: [0.0, 0.0, 640.0, 360.0],
        scale: 1.0,
    }));
    let win_left = window(1, [80.0, 100.0, 180.0, 130.0]);
    mirror.show(&[win_left]);
    let m1 = mirror.render(1, shared_vp, 1.0);
    let m2 = mirror.render(2, shared_vp, 1.0);
    assert_clean_stats(&m1, "mirrored-1");
    assert_clean_stats(&m2, "mirrored-2");
    let row_of = |snap: &OutputSnapshot| -> u32 {
        let u = snap
            .decorations
            .iter()
            .find_map(|d| match &d.node.kind {
                NodeKind::MaterialPass { uniforms, .. } => Some(*uniforms),
                _ => None,
            })
            .expect("MaterialPass");
        (u[3] / 32.0).floor() as u32
    };
    assert_ne!(
        row_of(&m1),
        row_of(&m2),
        "mirrored displays must occupy distinct slots instead of stealing each other's output_id"
    );

    // Unmirror Display 2 to the right of Display 1 with a window in a different corner.
    let right_vp = RectF::new(640.0, 0.0, 640.0, 360.0);
    let win_right = window(2, [640.0 + 360.0, 120.0, 180.0, 130.0]);
    assert!(mirror.runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 2,
        bounds: [640.0, 0.0, 640.0, 360.0],
        scale: 1.0,
    }));
    mirror.show(&[win_left, win_right]);
    let u1 = mirror.render(1, shared_vp, 1.0);
    let u2 = mirror.render(2, right_vp, 1.0);
    assert_clean_stats(&u1, "unmirrored-1");
    assert_clean_stats(&u2, "unmirrored-2");
    let unmirrored_slots = mirror.runner.data_textures();
    let px_u1 = render_snapshot_on_tier(
        RenderTier::Cpu,
        prepared_built_in(),
        &u1,
        &unmirrored_slots,
        NORMAL,
    );
    let px_u2 = render_snapshot_on_tier(
        RenderTier::Cpu,
        prepared_built_in(),
        &u2,
        &unmirrored_slots,
        NORMAL,
    );
    let left_on_d1 = mean_rgb_patch(&px_u1, 640, 170, 165, 6);
    let left_on_d2 = mean_rgb_patch(&px_u2, 640, 170, 165, 6);
    let right_on_d1 = mean_rgb_patch(&px_u1, 640, 450, 185, 6);
    let right_on_d2 = mean_rgb_patch(&px_u2, 640, 450, 185, 6);
    assert!(
        left_on_d1[1] > left_on_d2[1] + 25.0 && left_on_d2[2] > left_on_d2[0] + 20.0,
        "after unmirror, left island must show only on Display 1 (d1={left_on_d1:?}, d2={left_on_d2:?})"
    );
    assert!(
        right_on_d2[1] > right_on_d1[1] + 25.0 && right_on_d1[2] > right_on_d1[0] + 20.0,
        "after unmirror, right island must show only on Display 2 (d1={right_on_d1:?}, d2={right_on_d2:?})"
    );

    // (c) Out-of-range row / shorter failed upload: Display 2 requests row 1 with wall_count=1,
    //     but slot 0 only carries a 16x1 texture holding Display 1's island at (170, 165).
    //     Shader must treat row >= tex_height as wall_count = 0 (clean empty sea) across all tiers.
    let full_slot0 = unmirrored_slots[0].as_ref().unwrap();
    assert_eq!((full_slot0.width, full_slot0.height), (16, 2));
    let mut short_slots = crate::sandbox::DataTextureSlots::default();
    short_slots[0] = Some(Arc::new(crate::sandbox::DynamicTextureData {
        slot: 0,
        width: 16,
        height: 1,
        texels: full_slot0.texels[..16].to_vec(),
        revision: full_slot0.revision + 1,
        sanitized_values: 0,
    }));

    // Build an empty-sea reference snapshot for Display 2.
    mirror.show(&[]);
    let empty_d2 = mirror.render(2, right_vp, 1.0);
    let empty_slots = mirror.runner.data_textures();
    let cpu_empty_ref = render_snapshot_on_tier(
        RenderTier::Cpu,
        prepared_built_in(),
        &empty_d2,
        &empty_slots,
        NORMAL,
    );

    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let out_of_range_px =
            render_snapshot_on_tier(tier, prepared_built_in(), &u2, &short_slots, NORMAL);
        if tier == RenderTier::Cpu {
            assert_eq!(
                out_of_range_px, cpu_empty_ref,
                "out-of-range row on CPU must match empty sea byte-for-byte"
            );
        }
        // Neither Display 1's (170, 165) island nor Display 2's (450, 185) island may appear.
        let at_d1_island = mean_rgb_patch(&out_of_range_px, 640, 170, 165, 6);
        let at_d2_island = mean_rgb_patch(&out_of_range_px, 640, 450, 185, 6);
        assert!(
            at_d1_island[2] > at_d1_island[0] + 20.0 && at_d1_island[0] < 45.0,
            "{tier:?}: out-of-range row must not leak Display 1's island (got {at_d1_island:?})"
        );
        assert!(
            at_d2_island[2] > at_d2_island[0] + 20.0 && at_d2_island[0] < 45.0,
            "{tier:?}: out-of-range row must render clean deep sea (got {at_d2_island:?})"
        );
    }
}
