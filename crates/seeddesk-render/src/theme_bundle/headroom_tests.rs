//! Deterministic tests for shipped Theme Bundles 2.0 and 144/240 Hz frame headroom. Outcomes never
//! depend on wall-clock timing: the quality ladder uses modelled durations derived from each
//! refresh budget so host load never causes flakes.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use seeddesk_appearance::appearance::theme::{named, ORIGINAL_NAME};
use seeddesk_scene::{
    BoxFill, ColorRgba, CornerSpec, FrameEvalContext, LightSource, MaterialInput, MaterialRef,
    NodeId, NodeKind, RectF, SceneBudget, SceneDelta, SceneDeltaBatch, SceneId, SceneNode,
    SceneTree, TileCacheHint, Transform3D,
};

use super::*;
use crate::engine::{FramePassTimings, SceneRenderer, SceneRendererConfig};
use crate::quality::{AccessibilityOverrides, QualityLevel};
use crate::sandbox::measured_quality_cost;
use crate::vector::{
    extrude_vector_to_mesh3d, flatten_vector_commands, parse_svg_path_data, triangulate_polygon_2d,
    validate_svg_document, AssetDecodeBudgets, ExtrudeOptions,
};
use crate::wgsl::{
    validate_and_compile_with_policy, ShaderCompileWorker, ShaderCompileWorkerConfig, ShaderPolicy,
    ShaderStageKind,
};
use crate::{RenderTier, RenderedFrame};

const UPGRADED: [&str; 5] = ["paper", "sci-fi", "conversation-pit", "kintsugi", "vitrail"];

struct Declared {
    theme: &'static str,
    id: &'static str,
    role: BundleMaterialRole,
    ping_pong_id: Option<u64>,
    quality_cost: u16,
    kept_under_reduce_motion: bool,
    /// The WGSL validator's static cost score for it, as THEMING.md states
    /// it: within `quality_cost` once weighed for the sandbox's fill budget.
    cost_score: u32,
}

const DECLARED: [Declared; 8] = [
    Declared {
        theme: "paper",
        id: "paper-rag-fiber",
        role: BundleMaterialRole::SurfaceMaterial,
        ping_pong_id: None,
        quality_cost: 2,
        kept_under_reduce_motion: true,
        cost_score: 145,
    },
    Declared {
        theme: "sci-fi",
        id: "scifi-holo-grid",
        role: BundleMaterialRole::SurfaceMaterial,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: false,
        cost_score: 196,
    },
    Declared {
        theme: "sci-fi",
        id: "scifi-phosphor-trail",
        role: BundleMaterialRole::PingPongSim,
        ping_pong_id: Some(1),
        quality_cost: 4,
        kept_under_reduce_motion: false,
        cost_score: 96,
    },
    Declared {
        theme: "conversation-pit",
        id: "pit-warm-weave",
        role: BundleMaterialRole::SurfaceMaterial,
        ping_pong_id: None,
        quality_cost: 2,
        kept_under_reduce_motion: true,
        cost_score: 131,
    },
    Declared {
        theme: "kintsugi",
        id: "kintsugi-lacquer-gold",
        role: BundleMaterialRole::SurfaceMaterial,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: true,
        cost_score: 185,
    },
    Declared {
        theme: "kintsugi",
        id: "kintsugi-gold-ripple",
        role: BundleMaterialRole::PingPongSim,
        ping_pong_id: Some(2),
        quality_cost: 4,
        kept_under_reduce_motion: false,
        cost_score: 106,
    },
    Declared {
        theme: "vitrail",
        id: "vitrail-leaded-prism",
        role: BundleMaterialRole::SurfaceMaterial,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: true,
        cost_score: 200,
    },
    Declared {
        theme: "vitrail",
        id: "vitrail-caustic-trail",
        role: BundleMaterialRole::PingPongSim,
        ping_pong_id: Some(3),
        quality_cost: 4,
        kept_under_reduce_motion: false,
        cost_score: 106,
    },
];

const VIEWPORT: [u32; 2] = [256, 128];
/// The panel the theme's materials cover; the emblem stands to its right.
const PANEL: RectF = RectF::new(8.0, 8.0, 112.0, 112.0);

const ROOT: NodeId = NodeId(1);
const DESK: NodeId = NodeId(2);
const PANEL_BOX: NodeId = NodeId(3);
const EMBLEM: NodeId = NodeId(4);
const EMBLEM_MESH: NodeId = NodeId(5);
const CURSOR: NodeId = NodeId(6);
const CURSOR_DOT: NodeId = NodeId(7);
const FIRST_MATERIAL: u64 = 10;

const fn refresh_budget_us(hz: u64) -> u64 {
    (1_000_000 + hz / 2) / hz
}

fn worker() -> ShaderCompileWorker {
    ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 2,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap()
}

fn config(budget_us: u64) -> SceneRendererConfig {
    SceneRendererConfig {
        allow_software_vulkan: true,
        target_frame_budget_us: Some(budget_us),
        initial_quality: QualityLevel::High,
        // These tests compare whole frames: pipelines build on first use.
        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
        ..SceneRendererConfig::default()
    }
}

fn cpu(budget_us: u64) -> SceneRenderer {
    SceneRenderer::with_tier(RenderTier::Cpu, config(budget_us)).unwrap()
}

fn rgba(colour: seeddesk_appearance::appearance::theme::Color) -> ColorRgba {
    ColorRgba(colour.to_rgba().map(|channel| f32::from(channel) / 255.0))
}

fn sdf_box(bounds: RectF, radius: f32, colour: ColorRgba) -> NodeKind {
    NodeKind::SdfBox {
        bounds,
        corners: [CornerSpec::Radius(radius); 4],
        fill: BoxFill::Solid(colour),
        border_width: 0.0,
        border_color: ColorRgba::TRANSPARENT,
        shadow: None,
    }
}

fn group(transform: Transform3D, children: Vec<NodeId>) -> NodeKind {
    NodeKind::Group {
        transform,
        clip: None,
        opacity: 1.0,
        tile_cache: TileCacheHint::Dynamic,
        children,
    }
}

fn svg_path_data(svg: &[u8]) -> &str {
    let text = std::str::from_utf8(svg).unwrap();
    let start = text.find(" d=\"").expect("the SVG has a path") + 4;
    let end = start + text[start..].find('"').unwrap();
    &text[start..end]
}

/// Builds a desktop scene with desk, panel, cursor, extruded SVG emblem lit by directional and
/// pointer-bound lights, and (if `with_materials`) all bundled materials with self-feedback
/// simulation.
fn theme_scene(theme_name: &str, with_materials: bool) -> SceneTree {
    let theme = named(theme_name).unwrap();
    let shell = &theme.palette.shell;
    let mut tree = SceneTree::new(SceneId(0x5eed_7000));
    let mut children = vec![DESK, PANEL_BOX];
    let put = |tree: &mut SceneTree, id: NodeId, kind: NodeKind| {
        tree.upsert_node(SceneNode::new(id, kind)).unwrap();
    };
    put(
        &mut tree,
        DESK,
        sdf_box(RectF::new(0.0, 0.0, 256.0, 128.0), 0.0, rgba(shell.bar)),
    );
    put(
        &mut tree,
        PANEL_BOX,
        sdf_box(PANEL, 6.0, rgba(shell.button_hover)),
    );

    if let Some(emblem) = shipped_bundles::shipped_assets(theme_name).next() {
        let commands =
            parse_svg_path_data(svg_path_data(emblem.bytes), &AssetDecodeBudgets::default())
                .unwrap();
        let mesh = extrude_vector_to_mesh3d(
            &commands,
            ExtrudeOptions::default(),
            &AssetDecodeBudgets::default(),
        )
        .unwrap();
        put(
            &mut tree,
            EMBLEM_MESH,
            NodeKind::Mesh3D {
                bounds: RectF::new(0.0, 0.0, 100.0, 100.0),
                vertices: mesh.vertices,
                indices: mesh.indices,
                material: MaterialRef {
                    base_color: rgba(shell.text),
                    roughness: 0.4,
                    metallic: 0.1,
                    ..MaterialRef::default()
                },
                lights: vec![
                    LightSource::Directional {
                        direction: [0.0, 0.0, -1.0],
                        color: ColorRgba::WHITE,
                        intensity: 0.8,
                    },
                    LightSource::PointerBound {
                        z_height: 60.0,
                        color: ColorRgba::WHITE,
                        intensity: 0.6,
                        radius: 160.0,
                    },
                ],
            },
        );
        put(
            &mut tree,
            EMBLEM,
            group(
                Transform3D::translation(146.0, 14.0, 0.0),
                vec![EMBLEM_MESH],
            ),
        );
        children.push(EMBLEM);
    }

    if with_materials {
        let bundle = theme.bundle.as_ref().expect("an upgraded theme bundles");
        for (index, material) in bundle.materials.iter().enumerate() {
            let shipped = shipped_bundles::shipped_materials(theme_name)
                .find(|shipped| shipped.id == material.id)
                .unwrap();
            let inputs = match material.ping_pong_id {
                Some(buffers) => vec![MaterialInput::PingPong(buffers)],
                None => vec![MaterialInput::Backdrop],
            };
            let id = NodeId(FIRST_MATERIAL + index as u64);
            put(
                &mut tree,
                id,
                NodeKind::MaterialPass {
                    bounds: PANEL,
                    shader_id: derive_bundle_shader_id(theme_name, &material.id),
                    uniforms: shipped.uniforms,
                    inputs,
                    ping_pong_id: material.ping_pong_id,
                    quality_cost: material.quality_cost,
                },
            );
            children.push(id);
        }
    }

    put(
        &mut tree,
        CURSOR_DOT,
        sdf_box(RectF::new(0.0, 0.0, 6.0, 6.0), 3.0, rgba(shell.text)),
    );
    put(
        &mut tree,
        CURSOR,
        group(Transform3D::translation(60.0, 60.0, 0.0), vec![CURSOR_DOT]),
    );
    children.push(CURSOR);
    put(&mut tree, ROOT, group(Transform3D::IDENTITY, children));
    tree.set_root(Some(ROOT)).unwrap();
    tree
}

/// True when `name`'s materials animate on their own (Sci-Fi's grid/phosphor, Kintsugi's
/// gold-ripple simulation, Vitrail); Paper's fibre and Conversation Pit's weave read neither clock
/// nor pointer so their scenes go idle.
fn moves_by_itself(name: &str) -> bool {
    matches!(name, "sci-fi" | "kintsugi" | "vitrail")
}

fn ping_pong_id(name: &str) -> Option<u64> {
    match name {
        "sci-fi" => Some(1),
        "kintsugi" => Some(2),
        "vitrail" => Some(3),
        _ => None,
    }
}

fn frame_context(hz: u64, index: u64) -> FrameEvalContext {
    FrameEvalContext {
        present_time_ns: index * (1_000_000_000 / hz),
        pointer_pos: [60.0 + 4.0 * (index % 8) as f32, 60.0],
        ..FrameEvalContext::default()
    }
}

fn panel_pixels(frame: &RenderedFrame) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in PANEL.y as u32..(PANEL.y + PANEL.height) as u32 {
        let start = ((y * frame.width + PANEL.x as u32) * 4) as usize;
        pixels.extend_from_slice(&frame.pixels[start..start + PANEL.width as usize * 4]);
    }
    pixels
}

fn register_active(switcher: &AtomicThemeSwitcher, renderer: &mut SceneRenderer) {
    for material in &switcher.active_bundle().unwrap().materials {
        renderer
            .register_verified_material_shader(material.shader_id, &material.verified)
            .unwrap();
    }
}

fn go_live(prepared: PreparedThemeBundle, renderer: &mut SceneRenderer) -> AtomicThemeSwitcher {
    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(prepared);
    switcher.commit_on_vblank(renderer, 1).unwrap().unwrap();
    switcher
}

fn send_cursor_batch(tree: &mut SceneTree, ctx: &FrameEvalContext, sequence: u64) -> usize {
    let [x, y] = ctx.pointer_pos;
    let batch = SceneDeltaBatch {
        scene_id: SceneId(0x5eed_7000),
        sequence,
        deltas: vec![
            SceneDelta::SetTransform {
                node: CURSOR,
                transform: Transform3D::translation(x, y, 0.0),
            },
            SceneDelta::SetOpacity {
                node: CURSOR,
                opacity: 0.75 + 0.25 * (sequence % 2) as f32,
            },
            SceneDelta::Commit { sequence },
        ],
    };
    let budget = SceneBudget::default();
    let bytes = batch.encode_batch(&budget).unwrap();
    assert!(
        bytes.len() <= 512,
        "a pointer and animation batch takes {} bytes",
        bytes.len()
    );
    let decoded = SceneDeltaBatch::decode_batch(&bytes, &budget).unwrap();
    assert_eq!(decoded, batch);
    for delta in decoded.deltas {
        tree.apply_delta(delta).unwrap();
    }
    bytes.len()
}

/// Idle reused frames measure nothing; drawn frames omit absent passes (windows, blur, window
/// effects, backgrounds, particles, capture) and report theme materials under screen effects.
fn assert_structured_timings(frame: &RenderedFrame) {
    let FramePassTimings {
        shell_us: _,
        windows_us,
        backdrop_blur_us,
        screen_effect_us: _,
        window_effect_us,
        living_background_us,
        particles_us,
        color_transform_us: _,
        capture_us,
        total_us: _,
    } = frame.timings;
    if frame.reused_idle_frame {
        assert_eq!(frame.timings, FramePassTimings::default());
    }
    assert_eq!(
        [
            windows_us,
            backdrop_blur_us,
            window_effect_us,
            living_background_us,
            particles_us,
            capture_us,
        ],
        [0; 6],
        "{:?}",
        frame.timings
    );
}

struct BusyHost {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl BusyHost {
    fn start(threads: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let threads = (0..threads)
            .map(|seed| {
                let stop = Arc::clone(&stop);
                std::thread::Builder::new()
                    .name(format!("busy-host-{seed}"))
                    .spawn(move || {
                        let mut state = seed ^ 0x9e37_79b9_7f4a_7c15;
                        while !stop.load(Ordering::Relaxed) {
                            for _ in 0..4096 {
                                state = state.rotate_left(5) ^ state.wrapping_mul(0x5851_f42d);
                            }
                            std::hint::black_box(state);
                        }
                    })
                    .unwrap()
            })
            .collect();
        Self { stop, threads }
    }

    fn stop(mut self) -> usize {
        self.stop.store(true, Ordering::Relaxed);
        let joined = self.threads.len();
        for thread in self.threads.drain(..) {
            thread.join().expect("a busy-host thread panicked");
        }
        joined
    }
}

impl Drop for BusyHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn assert_shipped_bundle(name: &str, prepared: &PreparedThemeBundle) {
    assert_eq!(prepared.theme.name, name);
    assert_eq!(prepared.trust, WasmTrustContext::BuiltInTheme);
    let expects_wasm = name == "vitrail";
    assert_eq!(
        prepared.module.is_some(),
        expects_wasm,
        "{name} module presence"
    );
    for (report, high_contrast) in [
        (&prepared.readability_normal, false),
        (&prepared.readability_high_contrast, true),
    ] {
        assert!(report.reads(), "{name}: {:?}", report.shortfalls);
        assert_eq!(report.high_contrast, high_contrast);
        assert!(report.pairs_measured > 0 && report.swatches_rendered > 0);
    }
    let bundle = prepared.theme.bundle.as_ref().unwrap();
    assert_eq!(bundle.bundle_schema, BUNDLE_SCHEMA);
    assert_eq!(bundle.wasm.is_some(), expects_wasm, "{name} bundle.wasm");

    let declared: Vec<_> = DECLARED.iter().filter(|d| d.theme == name).collect();
    assert_eq!(bundle.materials.len(), declared.len(), "{name}");
    assert_eq!(prepared.materials.len(), declared.len(), "{name}");
    assert_eq!(
        shipped_bundles::shipped_materials(name).count(),
        declared.len()
    );
    for ((spec, prepared), declared) in bundle
        .materials
        .iter()
        .zip(&prepared.materials)
        .zip(declared)
    {
        let shipped = shipped_bundles::shipped_materials(name)
            .find(|shipped| shipped.id == spec.id)
            .unwrap();
        let wgsl = shipped.wgsl();
        let id = declared.id;
        let (role, ping_pong) = (declared.role, declared.ping_pong_id);
        assert_eq!(
            (spec.id.as_str(), spec.role, spec.ping_pong_id),
            (id, role, ping_pong)
        );
        assert_eq!(
            (spec.quality_cost, spec.kept_under_reduce_motion),
            (declared.quality_cost, declared.kept_under_reduce_motion)
        );
        assert_eq!(spec.wgsl_path, shipped.path);
        assert_eq!(spec.wgsl_path, format!("materials/{id}.wgsl"));
        assert_eq!(
            spec.sha256,
            bundle_file_sha256(wgsl.as_bytes()),
            "themes/{name}.json names another SHA-256 for {:?} than its file hashes to",
            spec.id
        );
        assert!(wgsl.starts_with(crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL));
        assert!(wgsl.len() as u64 <= MAX_MATERIAL_WGSL_BYTES);

        assert_eq!(prepared.id, spec.id);
        assert_eq!(prepared.shader_id, derive_bundle_shader_id(name, id));
        assert_eq!((prepared.role, prepared.ping_pong_id), (role, ping_pong));
        assert_eq!(prepared.wgsl_source, wgsl);
        let compiled = prepared.compiled();
        assert_eq!(compiled.spirv[0], 0x0723_0203, "SPIR-V for {id}");
        assert_eq!(compiled.glsl_es.len(), 2, "GLSL ES 3.00 stages for {id}");
        for (entry, stage) in [
            ("vs_main", ShaderStageKind::Vertex),
            ("fs_main", ShaderStageKind::Fragment),
        ] {
            assert!(compiled
                .entry_points
                .iter()
                .any(|ep| ep.name == entry && ep.stage == stage));
        }
        let again = validate_and_compile_with_policy(&wgsl, &ShaderPolicy::theme_material())
            .unwrap_or_else(|error| panic!("{id}: {error:#}"));
        assert_eq!(again.cache_key, compiled.cache_key);
        assert!(compiled.cost.cost_score <= ShaderPolicy::theme_material().max_cost_score);
        assert_eq!(compiled.cost.cost_score, declared.cost_score, "{id}");
        assert!(
            measured_quality_cost(&compiled.cost) <= declared.quality_cost,
            "{id} measures dearer than it declares"
        );
    }

    let assets: Vec<_> = shipped_bundles::shipped_assets(name).collect();
    assert_eq!(bundle.assets.len(), assets.len());
    assert_eq!(prepared.assets.len(), assets.len());
    assert!(!assets.is_empty(), "{name} brings an emblem");
    let mut total = 0;
    for ((spec, prepared), shipped) in bundle.assets.iter().zip(&prepared.assets).zip(assets) {
        assert_eq!(spec.id, shipped.id);
        assert_eq!(spec.kind, BundleAssetKind::Svg);
        assert_eq!(spec.path, shipped.path);
        assert_eq!(spec.path, format!("assets/{}.svg", spec.id));
        assert_eq!(
            spec.sha256,
            bundle_file_sha256(shipped.bytes),
            "themes/{name}.json names another SHA-256 for {:?} than its file hashes to",
            spec.id
        );
        assert_eq!(spec.max_bytes, shipped.bytes.len() as u64);
        assert_eq!(
            prepared.resource_id,
            derive_bundle_resource_id(name, &spec.id)
        );
        assert_eq!(prepared.bytes_len, shipped.bytes.len() as u64);
        total += prepared.bytes_len;

        // Bounded even as a repository the person added would be held.
        for budgets in [
            AssetDecodeBudgets::default(),
            AssetDecodeBudgets::strict_untrusted(),
        ] {
            let summary = validate_svg_document(shipped.bytes, &budgets).unwrap();
            assert_eq!((summary.element_count, summary.path_count), (2, 1));
        }
        let budgets = AssetDecodeBudgets::default();
        let commands = parse_svg_path_data(svg_path_data(shipped.bytes), &budgets).unwrap();
        let contours = flatten_vector_commands(&commands, 0.25, &budgets).unwrap();
        let flat = triangulate_polygon_2d(&contours).unwrap();
        assert!(
            flat.area() > 500.0 && flat.area() < 10_000.0,
            "{}",
            flat.area()
        );
        let mesh =
            extrude_vector_to_mesh3d(&commands, ExtrudeOptions::default(), &budgets).unwrap();
        assert!(!mesh.indices.is_empty() && mesh.indices.len().is_multiple_of(3));
        assert!(mesh
            .indices
            .iter()
            .all(|&index| (index as usize) < mesh.vertices.len()));
        assert!(mesh.bounds_min[0] >= 0.0 && mesh.bounds_max[0] <= 100.0);
        assert!(mesh.bounds_min[1] >= 0.0 && mesh.bounds_max[1] <= 100.0);
    }
    assert_eq!(prepared.total_asset_bytes, total);
}

fn assert_materials_draw(name: &str, renderer: &mut SceneRenderer, plain: &mut SceneRenderer) {
    let lit = theme_scene(name, true);
    let bare = theme_scene(name, false);
    let mut frame = None;
    for index in 0..3 {
        let drawn = renderer
            .render_scene(&lit, &frame_context(144, index), VIEWPORT)
            .unwrap();
        // Pointer moves every frame under the pointer-bound light, so no frame is idle-reused; only
        // self-animating themes request further frames.
        assert!(!drawn.reused_idle_frame, "{name}");
        assert_eq!(drawn.has_active_animations, moves_by_itself(name), "{name}");
        assert_structured_timings(&drawn);
        frame = Some(drawn);
    }
    let frame = frame.unwrap();
    let reference = plain
        .render_scene(&bare, &frame_context(144, 2), VIEWPORT)
        .unwrap();
    assert_ne!(
        panel_pixels(&frame),
        panel_pixels(&reference),
        "{name}'s materials draw over the panel on {:?}",
        frame.tier
    );
    if let Some(pp) = ping_pong_id(name) {
        assert_eq!(
            renderer.ping_pong_iterations(pp),
            Some(3),
            "{:?}",
            frame.tier
        );

        // Isolate the trail from the grid or lacquer. Its history must
        // stay transparent outside the pointer's path, even after several
        // frames. The broker draws the same base without the simulation.
        let mut trail = lit;
        trail
            .upsert_node(SceneNode::new(
                NodeId(FIRST_MATERIAL),
                group(Transform3D::IDENTITY, Vec::new()),
            ))
            .unwrap();
        let ctx = frame_context(144, 3);
        let trailed = renderer.render_scene(&trail, &ctx, VIEWPORT).unwrap();
        let bare = plain.render_scene(&bare, &ctx, VIEWPORT).unwrap();
        let row = PANEL.width as usize * 4;
        let changed = panel_pixels(&trailed)
            .chunks_exact(row)
            .zip(panel_pixels(&bare).chunks_exact(row))
            .enumerate()
            .filter(|(y, (a, b))| !(24..88).contains(y) && a != b)
            .count();
        assert_eq!(
            changed, 0,
            "{name} tints untouched rows on {:?}",
            frame.tier
        );
        assert_eq!(renderer.ping_pong_iterations(pp), Some(4));
    }
}

#[test]
fn every_upgraded_shipped_theme_prepares_compiles_reads_and_switches_atomically() {
    let original = named(ORIGINAL_NAME).unwrap();
    assert!(original.bundle.is_none());
    assert_eq!(original, Theme::original());
    assert!(shipped_bundle_source(ORIGINAL_NAME).is_none());
    assert!(shipped_bundle_source("no-such-theme").is_none());
    assert!(SHIPPED_MATERIALS
        .iter()
        .all(|material| UPGRADED.contains(&material.theme)));
    assert!(SHIPPED_ASSETS
        .iter()
        .all(|asset| UPGRADED.contains(&asset.theme)));

    let worker = worker();
    let mut probe = cpu(refresh_budget_us(144));
    assert!(prepare_shipped_bundle("no-such-theme", &worker, &mut probe).is_err());
    let mut prepared = Vec::new();
    for name in [
        ORIGINAL_NAME,
        "paper",
        "sci-fi",
        "conversation-pit",
        "kintsugi",
        "vitrail",
        ORIGINAL_NAME,
    ] {
        let bundle = prepare_shipped_bundle(name, &worker, &mut probe)
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
        if name == ORIGINAL_NAME {
            assert!(bundle.theme.bundle.is_none());
            assert!(bundle.materials.is_empty() && bundle.assets.is_empty());
            assert!(bundle.readability_normal.reads());
            assert!(bundle.readability_high_contrast.reads());
        } else {
            assert_shipped_bundle(name, &bundle);
        }
        prepared.push(bundle);
    }
    // Preparing measured on the probe and left it drawing what it drew.
    assert!(probe.material_shaders().is_empty());
    assert_eq!(probe.accessibility(), AccessibilityOverrides::default());
    let compiled = worker.telemetry();
    assert!(compiled.compilations > 0);

    let budget = refresh_budget_us(144);
    let mut renderer = cpu(budget);
    let mut plain = cpu(budget);
    let mut vulkan = SceneRenderer::with_tier(RenderTier::Vulkan, config(budget))
        .expect("a Vulkan adapter (hardware or lavapipe) must be available");
    let mut vulkan_plain = SceneRenderer::with_tier(RenderTier::Vulkan, config(budget)).unwrap();
    let mut gles = SceneRenderer::with_tier(RenderTier::Gles3, config(budget)).expect(
        "the test environment provides OpenGL ES 3 through EGL (config/host-requirements.json)",
    );
    let mut gles_plain = SceneRenderer::with_tier(RenderTier::Gles3, config(budget)).unwrap();
    let mut switcher = AtomicThemeSwitcher::new();
    for (vblank, bundle) in (1..).zip(prepared) {
        let name = bundle.theme.name.clone();
        let ids: BTreeSet<_> = bundle.materials.iter().map(|m| m.shader_id).collect();
        switcher.stage(bundle);
        let receipt = switcher
            .commit_on_vblank(&mut renderer, vblank)
            .unwrap()
            .unwrap();
        assert_eq!(
            worker.telemetry(),
            compiled,
            "{name} compiled on its vblank"
        );
        assert_eq!(
            (
                receipt.theme_name.as_str(),
                receipt.generation,
                receipt.vblank_seq
            ),
            (name.as_str(), vblank, vblank)
        );
        assert_eq!(receipt.materials_installed, ids.len());
        assert_eq!(receipt.has_sandbox, name == "vitrail");
        assert_eq!(switcher.active_theme_name(), Some(name.as_str()));
        assert_eq!(renderer.material_shaders().len(), ids.len());
        for material in &switcher.active_bundle().unwrap().materials {
            let registered = renderer.material_shaders().get(material.shader_id).unwrap();
            assert!(
                std::ptr::eq(Arc::as_ptr(&registered.compiled), material.compiled()),
                "{name}'s {:?} went live as the shader prepared for it",
                material.id
            );
        }

        if name == ORIGINAL_NAME {
            let scene = theme_scene(&name, false);
            let ctx = frame_context(144, 0);
            let first = renderer.render_scene(&scene, &ctx, VIEWPORT).unwrap();
            let again = renderer.render_scene(&scene, &ctx, VIEWPORT).unwrap();
            assert!(!first.has_active_animations);
            assert!(again.reused_idle_frame && again.damage.is_empty());
            assert_eq!(again.pixels, first.pixels);
            assert_structured_timings(&again);
            continue;
        }
        assert_materials_draw(&name, &mut renderer, &mut plain);
        // The same checked shaders draw on the GPU tiers, compiling no WGSL.
        for (gpu, gpu_plain) in [
            (&mut vulkan, &mut vulkan_plain),
            (&mut gles, &mut gles_plain),
        ] {
            for declared in &DECLARED {
                gpu.unregister_material_shader(derive_bundle_shader_id(
                    declared.theme,
                    declared.id,
                ));
            }
            register_active(&switcher, gpu);
            assert_materials_draw(&name, gpu, gpu_plain);
        }
        assert_eq!(worker.telemetry(), compiled);
    }
    assert_eq!(switcher.active_generation(), 7);
    assert!(renderer.material_shaders().is_empty());
    assert!(renderer.resource_textures().is_empty());
}

#[test]
fn upgraded_shipped_themes_respect_unbreakable_accessibility_overrides() {
    let worker = worker();
    let budget = refresh_budget_us(144);
    let normal = AccessibilityOverrides::default();
    let high_contrast = AccessibilityOverrides {
        high_contrast: true,
        ..normal
    };
    let effects_off = AccessibilityOverrides {
        screen_effects_off: true,
        ..normal
    };
    let reduce_motion = AccessibilityOverrides {
        reduce_motion: true,
        ..normal
    };

    // No quality level lets a material or simulation through High contrast
    // or with screen effects off.
    for level in [
        QualityLevel::Ultra,
        QualityLevel::High,
        QualityLevel::Medium,
        QualityLevel::Low,
        QualityLevel::Minimal,
    ] {
        for overrides in [high_contrast, effects_off] {
            let effective = overrides.effective_budget(level.budget());
            assert!(!effective.allow_material_passes && !effective.allow_ping_pong);
        }
    }

    for name in UPGRADED {
        let mut probe = cpu(budget);
        let prepared = prepare_shipped_bundle(name, &worker, &mut probe).unwrap();
        let kept_under_reduce_motion = prepared
            .materials
            .iter()
            .all(|material| material.kept_under_reduce_motion);
        let mut live = cpu(budget);
        let switcher = go_live(prepared, &mut live);
        let lit = theme_scene(name, true);
        let bare = theme_scene(name, false);
        let ctx = frame_context(144, 0);

        for overrides in [high_contrast, effects_off] {
            let mut renderer = cpu(budget);
            register_active(&switcher, &mut renderer);
            renderer.set_accessibility(overrides);
            renderer.quality_ladder_mut().set_level(QualityLevel::Ultra);
            let mut plain = cpu(budget);
            plain.set_accessibility(overrides);
            plain.quality_ladder_mut().set_level(QualityLevel::Ultra);
            let frame = renderer.render_scene(&lit, &ctx, VIEWPORT).unwrap();
            let reference = plain.render_scene(&bare, &ctx, VIEWPORT).unwrap();
            assert_eq!(frame.pixels, reference.pixels, "{name} under {overrides:?}");
            assert!(!frame.has_active_animations, "{name} under {overrides:?}");
            assert_eq!(renderer.ping_pong_target_count(), 0);
            let again = renderer.render_scene(&lit, &ctx, VIEWPORT).unwrap();
            assert!(again.reused_idle_frame && again.damage.is_empty());
        }

        // Reduce motion holds every material and simulation where it stands:
        // the scene stops changing and needs no frames at all.
        let mut renderer = cpu(budget);
        register_active(&switcher, &mut renderer);
        for index in 0..2 {
            renderer
                .render_scene(&lit, &frame_context(144, index), VIEWPORT)
                .unwrap();
        }
        let pp = ping_pong_id(name);
        let advanced = pp.and_then(|id| renderer.ping_pong_iterations(id));
        renderer.set_accessibility(reduce_motion);
        let still = renderer
            .render_scene(&lit, &frame_context(144, 2), VIEWPORT)
            .unwrap();
        let later = renderer
            .render_scene(&lit, &frame_context(144, 2), VIEWPORT)
            .unwrap();
        assert!(!still.has_active_animations, "{name}");
        assert!(later.reused_idle_frame && later.damage.is_empty(), "{name}");
        assert_eq!(later.pixels, still.pixels);
        assert_eq!(
            pp.and_then(|id| renderer.ping_pong_iterations(id)),
            advanced,
            "{name}"
        );
        if pp.is_some() {
            assert_eq!(advanced, Some(2));
        }
        if kept_under_reduce_motion {
            // A material its theme keeps under Reduce motion still draws,
            // held still.
            let mut plain = cpu(budget);
            plain.set_accessibility(reduce_motion);
            let reference = plain
                .render_scene(&bare, &frame_context(144, 2), VIEWPORT)
                .unwrap();
            assert_ne!(panel_pixels(&still), panel_pixels(&reference), "{name}");
        }

        renderer.set_accessibility(normal);
        let moving = renderer
            .render_scene(&lit, &frame_context(144, 3), VIEWPORT)
            .unwrap();
        assert_eq!(
            moving.has_active_animations,
            moves_by_itself(name),
            "{name}"
        );
    }
}

fn draw_frame(
    renderer: &mut SceneRenderer,
    tree: &mut SceneTree,
    hz: u64,
    index: &mut u64,
) -> (RenderedFrame, FrameEvalContext) {
    *index += 1;
    let ctx = frame_context(hz, *index);
    send_cursor_batch(tree, &ctx, *index);
    let frame = renderer.render_scene(tree, &ctx, VIEWPORT).unwrap();
    assert_structured_timings(&frame);
    (frame, ctx)
}

#[test]
fn busy_host_144hz_and_240hz_refresh_headroom_and_quality_ladder_verification() {
    assert_eq!(refresh_budget_us(144), 6_944);
    assert_eq!(refresh_budget_us(240), 4_167);
    let busy = BusyHost::start(2);
    let worker = worker();

    for hz in [144, 240] {
        let mut renderer = cpu(refresh_budget_us(hz));
        let scene = theme_scene(ORIGINAL_NAME, false);
        let ctx = frame_context(hz, 0);
        let first = renderer.render_scene(&scene, &ctx, VIEWPORT).unwrap();
        assert!(!first.reused_idle_frame && !first.has_active_animations);
        for _ in 0..3 {
            let idle = renderer.render_scene(&scene, &ctx, VIEWPORT).unwrap();
            assert!(idle.reused_idle_frame && idle.damage.is_empty());
            assert_eq!(idle.pixels, first.pixels);
            assert_structured_timings(&idle);
        }
    }

    for hz in [144, 240] {
        let budget = refresh_budget_us(hz);
        let comfortable = budget * 2 / 5;
        let steady = budget * 4 / 5;
        let pressed = budget * 21 / 20 + 1;
        for name in UPGRADED {
            let mut probe = cpu(budget);
            let prepared = prepare_shipped_bundle(name, &worker, &mut probe).unwrap();
            let mut renderer = cpu(budget);
            assert_eq!(
                renderer.quality_ladder().target_frame_budget_us(),
                Some(budget)
            );
            let switcher = go_live(prepared, &mut renderer);
            let mut tree = theme_scene(name, true);
            let bare = theme_scene(name, false);
            let mut index = 0;

            // Within its headroom it keeps full quality, through a lone spike.
            for frame in 0..60 {
                let duration = if frame % 2 == 0 { budget } else { steady };
                assert_eq!(
                    renderer.record_frame_duration_us(duration),
                    QualityLevel::High
                );
            }
            assert_eq!(
                renderer.record_frame_duration_us(pressed),
                QualityLevel::High
            );
            assert_eq!(
                renderer.record_frame_duration_us(steady),
                QualityLevel::High
            );
            let (frame, _) = draw_frame(&mut renderer, &mut tree, hz, &mut index);
            assert_eq!(frame.quality_level, QualityLevel::High);
            assert!(!frame.reused_idle_frame);
            assert_eq!(frame.has_active_animations, moves_by_itself(name), "{name}");
            let pp = ping_pong_id(name);
            let simulated = pp.and_then(|id| renderer.ping_pong_iterations(id));

            for _ in 0..2 {
                assert_eq!(
                    renderer.record_frame_duration_us(pressed),
                    QualityLevel::High
                );
            }
            assert_eq!(
                renderer.record_frame_duration_us(pressed),
                QualityLevel::Medium
            );
            let (frame, _) = draw_frame(&mut renderer, &mut tree, hz, &mut index);
            assert_eq!(frame.quality_level, QualityLevel::Medium);
            assert_eq!(
                frame.has_active_animations,
                moves_by_itself(name),
                "{name}: Medium keeps the materials"
            );
            if let Some(id) = pp {
                // Medium keeps the simulation, restarted in buffers of half
                // the resolution.
                assert_eq!(simulated, Some(1));
                assert_eq!(renderer.ping_pong_iterations(id), Some(1));
            }
            for _ in 0..2 {
                renderer.record_frame_duration_us(pressed);
            }
            assert_eq!(
                renderer.record_frame_duration_us(pressed),
                QualityLevel::Low
            );

            // At Low the materials and simulation stand down: the scene draws
            // as without them, and a still frame is reused.
            let (frame, ctx) = draw_frame(&mut renderer, &mut tree, hz, &mut index);
            assert_eq!(frame.quality_level, QualityLevel::Low);
            assert!(!frame.has_active_animations);
            let mut plain = cpu(budget);
            plain.quality_ladder_mut().set_level(QualityLevel::Low);
            let mut bare = bare.clone();
            send_cursor_batch(&mut bare, &ctx, index);
            let reference = plain.render_scene(&bare, &ctx, VIEWPORT).unwrap();
            assert_eq!(frame.pixels, reference.pixels, "{name} at Low");
            let parked = pp.and_then(|id| renderer.ping_pong_iterations(id));
            let idle = renderer.render_scene(&tree, &ctx, VIEWPORT).unwrap();
            assert!(idle.reused_idle_frame && idle.damage.is_empty(), "{name}");
            assert_eq!(idle.pixels, frame.pixels);
            assert_eq!(pp.and_then(|id| renderer.ping_pong_iterations(id)), parked);

            // Once the load drops it waits out its cooldown, then climbs back
            // one level per sustained stretch of headroom, to full quality.
            for _ in 0..49 {
                assert_eq!(
                    renderer.record_frame_duration_us(comfortable),
                    QualityLevel::Low
                );
            }
            assert_eq!(
                renderer.record_frame_duration_us(comfortable),
                QualityLevel::Medium
            );
            for _ in 0..29 {
                assert_eq!(
                    renderer.record_frame_duration_us(comfortable),
                    QualityLevel::Medium
                );
            }
            assert_eq!(
                renderer.record_frame_duration_us(comfortable),
                QualityLevel::High
            );
            let (frame, _) = draw_frame(&mut renderer, &mut tree, hz, &mut index);
            assert_eq!(frame.quality_level, QualityLevel::High);
            assert_eq!(frame.has_active_animations, moves_by_itself(name), "{name}");
            if let Some(id) = pp {
                // Back at full resolution it starts again, and runs on.
                assert_eq!(renderer.ping_pong_iterations(id), Some(1));
                draw_frame(&mut renderer, &mut tree, hz, &mut index);
                assert_eq!(renderer.ping_pong_iterations(id), Some(2));
            }

            renderer.set_accessibility(AccessibilityOverrides {
                high_contrast: true,
                ..AccessibilityOverrides::default()
            });
            let effective = renderer
                .quality_ladder()
                .effective_budget(renderer.accessibility());
            assert!(!effective.allow_material_passes && !effective.allow_ping_pong);
            let (frame, _) = draw_frame(&mut renderer, &mut tree, hz, &mut index);
            assert!(!frame.has_active_animations, "{name} under High contrast");
            assert_eq!(switcher.active_theme_name(), Some(name));
        }
    }
    assert!(named(ORIGINAL_NAME).unwrap().bundle.is_none());
    assert_eq!(busy.stop(), 2);
}

#[test]
fn vitrail_built_in_wasm_emits_3d_crystals_and_respects_all_overrides() {
    use crate::sandbox::{
        DecorationLayer, HostProtectedZones, ProtectedZoneKind, SandboxFrameInput,
        SandboxPlanePolicy,
    };

    let worker = worker();
    let mut probe = cpu(refresh_budget_us(144));
    let prepared = prepare_shipped_bundle("vitrail", &worker, &mut probe).unwrap();
    let factory = prepared
        .module
        .as_ref()
        .expect("vitrail ships a built-in 3D cathedral WASM module");
    let mut sandbox = factory.instantiate().unwrap();
    let rosette_id = derive_bundle_resource_id("vitrail", "vitrail-rosette");

    let frame = |time_ms: f64,
                 pointer_pos: [f32; 2],
                 a11y: AccessibilityOverrides,
                 plane: SandboxPlanePolicy| {
        SandboxFrameInput {
            time_ms,
            dt_ms: 16.67,
            frame_seq: 1,
            pointer_pos,
            pointer_vel: [0.0, 0.0],
            viewport_size: [1920.0, 1080.0],
            scale_factor: 1.0,
            accessibility: a11y,
            plane_policy: plane,
        }
    };
    let normal = AccessibilityOverrides::default();
    let empty_zones = HostProtectedZones::default();

    let tick_a = sandbox.tick(
        &frame(1_000.0, [320.0, 240.0], normal, SandboxPlanePolicy::Normal),
        &empty_zones,
    );
    assert_eq!(
        tick_a.decorations.len(),
        21,
        "3 seals + 4 3D astrolabes + 11 3D crystals + 3 3D crown rosettes"
    );
    let images = tick_a
        .decorations
        .iter()
        .filter(|d| {
            d.layer == DecorationLayer::AmbientForeground
                && matches!(
                    d.node.kind,
                    NodeKind::Image { resource_id, .. } if resource_id == rosette_id
                )
        })
        .count();
    let astrolabes = tick_a
        .decorations
        .iter()
        .filter(|d| {
            d.layer == DecorationLayer::AmbientForeground
                && matches!(
                    &d.node.kind,
                    NodeKind::Mesh3D { vertices, lights, material, .. }
                        if vertices.len() >= 60 && lights.len() == 2 && material.metallic > 0.8
                )
        })
        .count();
    let crystals = tick_a
        .decorations
        .iter()
        .filter(|d| {
            d.layer == DecorationLayer::AmbientForeground
                && matches!(
                    &d.node.kind,
                    NodeKind::Mesh3D { vertices, lights, material, .. }
                        if vertices.len() >= 9 && lights.len() == 2 && material.metallic < 0.5
                )
        })
        .count();
    let rosettes = tick_a
        .decorations
        .iter()
        .filter(|d| {
            d.layer == DecorationLayer::AmbientForeground
                && matches!(
                    &d.node.kind,
                    NodeKind::Mesh3D { vertices, lights, material, .. }
                        if vertices.len() >= 150
                            && lights.len() == 2
                            && material.metallic > 0.55
                            && material.metallic < 0.75
                )
        })
        .count();
    assert_eq!(images, 3, "three backlit rose-window SVG seals");
    assert_eq!(astrolabes, 4, "four 3D metallic-gold armillary astrolabes");
    assert_eq!(crystals, 11, "eleven 3D lit cathedral crystals");
    assert_eq!(rosettes, 3, "three sculpted 3D 12-petal crown rosettes");

    let tick_b = sandbox.tick(
        &frame(
            2_500.0,
            [1_600.0, 820.0],
            normal,
            SandboxPlanePolicy::Normal,
        ),
        &empty_zones,
    );
    assert_eq!(tick_b.decorations.len(), 21);
    assert_ne!(
        tick_a.decorations[3].node.kind,
        tick_b.decorations[3].node.kind
    );
    assert_ne!(
        tick_a.decorations[7].node.kind,
        tick_b.decorations[7].node.kind
    );
    assert_ne!(
        tick_a.decorations[18].node.kind,
        tick_b.decorations[18].node.kind
    );

    let mut switcher = AtomicThemeSwitcher::new();
    switcher.stage(prepared);
    switcher.commit_on_vblank(&mut probe, 1).unwrap();
    let mut tree = SceneTree::new(SceneId(99));
    let mut children = Vec::with_capacity(tick_a.decorations.len());
    for dec in &tick_a.decorations {
        tree.upsert_node(dec.node.clone()).unwrap();
        children.push(dec.node.id);
    }
    let root_id = NodeId(1);
    tree.upsert_node(SceneNode::new(
        root_id,
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Auto,
            children,
        },
    ))
    .unwrap();
    tree.set_root(Some(root_id)).unwrap();
    let rendered = probe
        .render_scene(&tree, &frame_context(60, 0), [1920, 1080])
        .unwrap();
    let lit_pixels = rendered
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 16 || px[1] > 16 || px[2] > 16)
        .count();
    assert!(
        lit_pixels > 4_000,
        "vitrail's 3D crystals and rose seals should light substantial corner pixels (got {lit_pixels})"
    );

    // Covering only the top-right corner strips only that corner's cluster.
    let mut covered = HostProtectedZones::default();
    covered.push(
        ProtectedZoneKind::ClientWindow,
        RectF::new(1_720.0, 0.0, 200.0, 220.0),
    );
    let partial = sandbox.tick(
        &frame(1_000.0, [960.0, 540.0], normal, SandboxPlanePolicy::Normal),
        &covered,
    );
    assert!(
        partial.decorations.len() < 21 && partial.decorations.len() >= 13,
        "only the covered top-right corner should be stripped: kept {}",
        partial.decorations.len()
    );

    // Every unbreakable accessibility override and ExclusiveLock clears all 11.
    for (a11y, plane) in [
        (
            AccessibilityOverrides {
                reduce_motion: true,
                ..normal
            },
            SandboxPlanePolicy::Normal,
        ),
        (
            AccessibilityOverrides {
                high_contrast: true,
                ..normal
            },
            SandboxPlanePolicy::Normal,
        ),
        (
            AccessibilityOverrides {
                screen_effects_off: true,
                ..normal
            },
            SandboxPlanePolicy::Normal,
        ),
        (normal, SandboxPlanePolicy::ExclusiveLock),
    ] {
        let suppressed = sandbox.tick(&frame(1_000.0, [960.0, 540.0], a11y, plane), &empty_zones);
        assert!(
            suppressed.decorations.is_empty(),
            "expected zero decorations under {a11y:?} / {plane:?}"
        );
    }
}
