//! Deterministic tests for shipped Theme Bundles 2.0 and 144/240 Hz frame headroom. Outcomes never
//! depend on wall-clock timing: the quality ladder uses modelled durations derived from each
//! refresh budget so host load never causes flakes.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use seeddesk_appearance::appearance::theme::{named, ORIGINAL_NAME, SHIPPED};
use seeddesk_scene::{
    BoxFill, ColorRgba, CornerSpec, FrameEvalContext, LightSource, MaterialInput, MaterialRef,
    NodeId, NodeKind, RectF, SceneBudget, SceneDelta, SceneDeltaBatch, SceneId, SceneNode,
    SceneTree, TileCacheHint, Transform3D,
};

use super::*;
use crate::engine::{FramePassTimings, SceneRenderer, SceneRendererConfig};
use crate::quality::{AccessibilityOverrides, QualityLevel};
use crate::sandbox::measured_quality_cost;
use crate::theme_bundle::preparation::MaterialBudget;
use crate::vector::{
    extrude_vector_to_mesh3d, flatten_vector_commands, parse_svg_path_data, triangulate_polygon_2d,
    validate_svg_document, AssetDecodeBudgets, ExtrudeOptions,
};
use crate::wgsl::{
    validate_and_compile_with_policy, ShaderCompileWorker, ShaderCompileWorkerConfig, ShaderPolicy,
    ShaderStageKind,
};
use crate::{RenderTier, RenderedFrame};

/// All bundled shipped themes (`SHIPPED[1..]`), verifying every shipped theme except `"original"`
/// carries a Theme Bundle 2.0 package.
fn bundled_shipped_names() -> Vec<&'static str> {
    assert_eq!(SHIPPED[0].name, ORIGINAL_NAME);
    assert!(
        SHIPPED.len() > 1,
        "SeedDesk ships bundled themes alongside Original"
    );
    let mut names = Vec::with_capacity(SHIPPED.len() - 1);
    for shipped in &SHIPPED[1..] {
        let theme =
            Theme::parse(shipped.file).unwrap_or_else(|error| panic!("{}: {error}", shipped.name));
        let bundle = theme.bundle.as_ref().unwrap_or_else(|| {
            panic!(
                "{}: every shipped theme except original must carry a Theme Bundle 2.0 bundle",
                shipped.name
            )
        });
        assert_eq!(bundle.bundle_schema, BUNDLE_SCHEMA, "{}", shipped.name);
        assert!(
            shipped_bundle_source(shipped.name).is_some(),
            "{}: bundled shipped theme must have a shipped_bundle_source",
            shipped.name
        );
        names.push(shipped.name);
    }
    names
}

/// Bundled shipped themes that declare at least one desktop (non-`WindowEffect`) WGSL material,
/// discovered dynamically from `SHIPPED[1..]`.
fn desktop_material_shipped_names() -> Vec<&'static str> {
    bundled_shipped_names()
        .into_iter()
        .filter(|name| {
            named(name).unwrap().bundle.as_ref().is_some_and(|bundle| {
                bundle
                    .materials
                    .iter()
                    .any(|material| material.role != BundleMaterialRole::WindowEffect)
            })
        })
        .collect()
}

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

const DECLARED: [Declared; 40] = [
    Declared {
        theme: "afterglow",
        id: "afterglow-lagoon",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 5,
        kept_under_reduce_motion: true,
        cost_score: 622,
    },
    Declared {
        theme: "concertina",
        id: "concertina-lagoon",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 5,
        kept_under_reduce_motion: true,
        cost_score: 622,
    },
    Declared {
        theme: "paper",
        id: "paper-desk-light",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: true,
        cost_score: 333,
    },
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
        id: "scifi-starfield",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 8,
        kept_under_reduce_motion: true,
        cost_score: 907,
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
        theme: "sci-fi",
        id: "scifi-scanlines",
        role: BundleMaterialRole::ScreenPost,
        ping_pong_id: None,
        quality_cost: 1,
        kept_under_reduce_motion: true,
        cost_score: 47,
    },
    Declared {
        theme: "conversation-pit",
        id: "pit-lava",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 4,
        kept_under_reduce_motion: true,
        cost_score: 454,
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
        id: "kintsugi-veins",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 12,
        kept_under_reduce_motion: true,
        cost_score: 1456,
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
        theme: "kintsugi",
        id: "kintsugi-vignette",
        role: BundleMaterialRole::ScreenPost,
        ping_pong_id: None,
        quality_cost: 1,
        kept_under_reduce_motion: true,
        cost_score: 55,
    },
    Declared {
        theme: "vitrail",
        id: "vitrail-stained-glass",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 7,
        kept_under_reduce_motion: true,
        cost_score: 831,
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
    Declared {
        theme: "vitrail",
        id: "vitrail-cathedral",
        role: BundleMaterialRole::ScreenPost,
        ping_pong_id: None,
        quality_cost: 2,
        kept_under_reduce_motion: true,
        cost_score: 194,
    },
    Declared {
        theme: "afterglow",
        id: "afterglow-horizon",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: false,
        cost_score: 285,
    },
    Declared {
        theme: "afterglow",
        id: "afterglow-blinds",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 4,
        kept_under_reduce_motion: false,
        cost_score: 402,
    },
    Declared {
        theme: "cyanotype",
        id: "cyanotype-develop",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: false,
        cost_score: 285,
    },
    Declared {
        theme: "cyanotype",
        id: "cyanotype-print",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 7,
        kept_under_reduce_motion: false,
        cost_score: 778,
    },
    Declared {
        theme: "marquetry",
        id: "marquetry-cabinet",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 7,
        kept_under_reduce_motion: true,
        cost_score: 853,
    },
    Declared {
        theme: "kintsugi",
        id: "kintsugi-gold-dust",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 6,
        kept_under_reduce_motion: false,
        cost_score: 647,
    },
    Declared {
        theme: "kintsugi",
        id: "kintsugi-brackets",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: false,
        cost_score: 372,
    },
    Declared {
        theme: "conversation-pit",
        id: "pit-cushion",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 6,
        kept_under_reduce_motion: false,
        cost_score: 765,
    },
    Declared {
        theme: "paper",
        id: "paper-unroll",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: false,
        cost_score: 382,
    },
    Declared {
        theme: "paper",
        id: "paper-burn",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 64,
        kept_under_reduce_motion: false,
        cost_score: 8068,
    },
    Declared {
        theme: "paper",
        id: "paper-creases",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: false,
        cost_score: 345,
    },
    Declared {
        theme: "sci-fi",
        id: "scifi-hologram",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 4,
        kept_under_reduce_motion: false,
        cost_score: 457,
    },
    Declared {
        theme: "sci-fi",
        id: "scifi-crt-close",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 3,
        kept_under_reduce_motion: false,
        cost_score: 347,
    },
    Declared {
        theme: "sci-fi",
        id: "scifi-slices",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 4,
        kept_under_reduce_motion: false,
        cost_score: 402,
    },
    Declared {
        theme: "sci-fi",
        id: "scifi-materialise",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 4,
        kept_under_reduce_motion: false,
        cost_score: 491,
    },
    Declared {
        theme: "vitrail",
        id: "vitrail-shatter",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 20,
        kept_under_reduce_motion: false,
        cost_score: 2443,
    },
    Declared {
        theme: "vitrail",
        id: "vitrail-cathedral-clasps",
        role: BundleMaterialRole::WindowEffect,
        ping_pong_id: None,
        quality_cost: 5,
        kept_under_reduce_motion: false,
        cost_score: 607,
    },
    Declared {
        theme: "archipelago",
        id: "archipelago",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 15,
        kept_under_reduce_motion: true,
        cost_score: 1884,
    },
    Declared {
        theme: "lodestone",
        id: "lodestone-filings",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 14,
        kept_under_reduce_motion: true,
        cost_score: 1716,
    },
    Declared {
        theme: "spectrum",
        id: "spectrum-beams",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 22,
        kept_under_reduce_motion: true,
        cost_score: 2759,
    },
    Declared {
        theme: "tidepool",
        id: "tidepool-step",
        role: BundleMaterialRole::PingPongSim,
        ping_pong_id: Some(1),
        quality_cost: 13,
        kept_under_reduce_motion: true,
        cost_score: 1645,
    },
    Declared {
        theme: "tidepool",
        id: "tidepool-display",
        role: BundleMaterialRole::LivingBackground,
        ping_pong_id: None,
        quality_cost: 13,
        kept_under_reduce_motion: true,
        cost_score: 1548,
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

    if let Some(emblem) = theme.bundle.as_ref().and_then(|bundle| {
        bundle
            .assets
            .iter()
            .find(|asset| asset.kind == BundleAssetKind::Svg)
    }) {
        let source = shipped_bundle_source(theme_name).expect("a bundled theme ships files");
        let bytes = source.read_asset(&emblem.path, emblem.max_bytes).unwrap();
        let commands =
            parse_svg_path_data(svg_path_data(&bytes), &AssetDecodeBudgets::default()).unwrap();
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
            let inputs = match material.role {
                // Drawn on a window while it opens, closes or changes size, never on the desktop.
                BundleMaterialRole::WindowEffect => continue,
                // A background showing a simulation reads it, as the sandbox wires it.
                BundleMaterialRole::LivingBackground => material
                    .read_ping_pong_id
                    .map_or_else(Vec::new, |buffers| vec![MaterialInput::PingPong(buffers)]),
                BundleMaterialRole::ScreenPost if !material.reads_screen => Vec::new(),
                BundleMaterialRole::PingPongSim => material
                    .ping_pong_id
                    .map_or_else(Vec::new, |buffers| vec![MaterialInput::PingPong(buffers)]),
                _ => vec![MaterialInput::Backdrop],
            };
            let id = NodeId(FIRST_MATERIAL + index as u64);
            put(
                &mut tree,
                id,
                NodeKind::MaterialPass {
                    bounds: PANEL,
                    shader_id: derive_bundle_shader_id(theme_name, &material.id),
                    uniforms: material.uniforms,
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

/// True when `name`'s desktop materials animate on their own (clocked living/surface/screen
/// materials or ping-pong simulations), derived dynamically from its bundle manifest.
fn moves_by_itself(name: &str) -> bool {
    named(name).unwrap().bundle.as_ref().is_some_and(|bundle| {
        bundle.materials.iter().any(|material| {
            material.role != BundleMaterialRole::WindowEffect
                && (material.role == BundleMaterialRole::PingPongSim || material.uses_clock)
        })
    })
}

/// False for a theme whose materials draw only what its module hands them: Spectrum's beams need
/// the fans its module traces into a data texture, and Cyanotype's print the light its module
/// gathers, so without the module they leave the panel be.
fn draws_without_its_module(name: &str) -> bool {
    name != "spectrum" && name != "cyanotype"
}

fn ping_pong_id(name: &str) -> Option<u64> {
    named(name).unwrap().bundle.as_ref().and_then(|bundle| {
        bundle.materials.iter().find_map(|material| {
            (material.role == BundleMaterialRole::PingPongSim)
                .then_some(material.ping_pong_id)
                .flatten()
        })
    })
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
        let is_bg = material.role == BundleMaterialRole::LivingBackground;
        let is_screen = material.role == BundleMaterialRole::ScreenPost;
        let clock_allowed = material.uses_clock
            || (is_bg && material.uses_rain)
            || material.role == BundleMaterialRole::PingPongSim;
        renderer.set_material_living_background_role(
            material.shader_id,
            is_bg,
            is_bg && !material.uses_clock && material.uses_rain,
        );
        renderer.set_material_screen_post_role(material.shader_id, is_screen);
        renderer.set_material_clock_allowed(material.shader_id, clock_allowed);
        // Simulations hold their state as the switcher sets them up (Tidepool's water in floats).
        if let Some(id) = material
            .ping_pong_id
            .filter(|_| material.role == BundleMaterialRole::PingPongSim)
        {
            renderer.set_ping_pong_format(id, material.ping_pong_format);
            renderer.set_ping_pong_scale(id, material.ping_pong_scale);
        }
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
        living_background_us: _,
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
            particles_us,
            capture_us,
        ],
        [0; 5],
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
    let expects_wasm = prepared
        .theme
        .bundle
        .as_ref()
        .is_some_and(|bundle| bundle.wasm.is_some());
    assert_eq!(
        prepared.world_module.is_some(),
        expects_wasm,
        "{name} world module presence"
    );
    assert!(
        prepared.module.is_none(),
        "{name} should not carry a legacy tick module"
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

    let source = shipped_bundle_source(name).expect("bundled theme ships sidecar files");
    let declared: Vec<_> = DECLARED.iter().filter(|d| d.theme == name).collect();
    assert_eq!(bundle.materials.len(), declared.len(), "{name}");
    assert_eq!(prepared.materials.len(), declared.len(), "{name}");
    for ((spec, prepared), declared) in bundle
        .materials
        .iter()
        .zip(&prepared.materials)
        .zip(declared)
    {
        let wgsl_bytes = source
            .read_asset(&spec.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
            .unwrap_or_else(|error| panic!("{name}/{}: {error:#}", spec.wgsl_path));
        let wgsl = String::from_utf8(wgsl_bytes).expect("WGSL file is UTF-8");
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
        assert_eq!(spec.wgsl_path, format!("materials/{id}.wgsl"));
        assert_eq!(
            spec.sha256,
            bundle_file_sha256(wgsl.as_bytes()),
            "themes/{name}/theme.json names another SHA-256 for {:?} than its file hashes to",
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
        let policy = MaterialBudget::of(role).policy();
        let again = validate_and_compile_with_policy(&wgsl, &policy)
            .unwrap_or_else(|error| panic!("{id}: {error:#}"));
        assert_eq!(again.cache_key, compiled.cache_key);
        assert!(compiled.cost.cost_score <= policy.max_cost_score);
        // The fire alone needs its role's own budget; every other shipped shader keeps to the
        // one all roles share.
        assert_eq!(
            compiled.cost.estimated_alu_ops <= ShaderPolicy::theme_material().max_alu_ops,
            id != "paper-burn",
            "{id}: {:?}",
            compiled.cost
        );
        assert_eq!(compiled.cost.cost_score, declared.cost_score, "{id}");
        assert!(
            measured_quality_cost(&compiled.cost) <= declared.quality_cost,
            "{id} measures dearer than it declares (measured {} > declared {})",
            measured_quality_cost(&compiled.cost),
            declared.quality_cost
        );
    }

    assert_eq!(bundle.assets.len(), prepared.assets.len());
    let expects_emblem = bundle
        .accent
        .as_ref()
        .is_some_and(|accent| accent.emblem_asset.is_some());
    let has_svg_asset = bundle
        .assets
        .iter()
        .any(|asset| asset.kind == BundleAssetKind::Svg);
    assert_eq!(has_svg_asset, expects_emblem, "{name} emblem presence");
    let mut total = 0;
    for (spec, prepared) in bundle.assets.iter().zip(&prepared.assets) {
        let bytes = source
            .read_asset(&spec.path, spec.max_bytes)
            .unwrap_or_else(|error| panic!("{name}/{}: {error:#}", spec.path));
        assert_eq!(
            spec.sha256,
            bundle_file_sha256(&bytes),
            "themes/{name}/theme.json names another SHA-256 for {:?} than its file hashes to",
            spec.id
        );
        assert!(
            bytes.len() as u64 <= spec.max_bytes,
            "{name}/{}: {} bytes exceeds limit {}",
            spec.path,
            bytes.len(),
            spec.max_bytes
        );
        assert_eq!(
            prepared.resource_id,
            derive_bundle_resource_id(name, &spec.id)
        );
        assert_eq!(prepared.bytes_len, bytes.len() as u64);
        total += prepared.bytes_len;

        match spec.kind {
            BundleAssetKind::Svg => {
                assert_eq!(spec.path, format!("assets/{}.svg", spec.id));
                assert_eq!(spec.max_bytes, bytes.len() as u64);
                // Bounded even as a repository the person added would be held.
                for budgets in [
                    AssetDecodeBudgets::default(),
                    AssetDecodeBudgets::strict_untrusted(),
                ] {
                    let summary = validate_svg_document(&bytes, &budgets).unwrap();
                    assert_eq!((summary.element_count, summary.path_count), (2, 1));
                }
                let budgets = AssetDecodeBudgets::default();
                let commands = parse_svg_path_data(svg_path_data(&bytes), &budgets).unwrap();
                let contours = flatten_vector_commands(&commands, 0.25, &budgets).unwrap();
                let flat = triangulate_polygon_2d(&contours).unwrap();
                assert!(
                    flat.area() > 500.0 && flat.area() < 10_000.0,
                    "{}",
                    flat.area()
                );
                let mesh = extrude_vector_to_mesh3d(&commands, ExtrudeOptions::default(), &budgets)
                    .unwrap();
                assert!(!mesh.indices.is_empty() && mesh.indices.len().is_multiple_of(3));
                assert!(mesh
                    .indices
                    .iter()
                    .all(|&index| (index as usize) < mesh.vertices.len()));
                assert!(mesh.bounds_min[0] >= 0.0 && mesh.bounds_max[0] <= 100.0);
                assert!(mesh.bounds_min[1] >= 0.0 && mesh.bounds_max[1] <= 100.0);
            }
            BundleAssetKind::Texture => {
                assert!(prepared.decoded_rgba.is_none());
                if bundle
                    .background_image
                    .as_ref()
                    .is_some_and(|bg| bg.asset == spec.id)
                {
                    crate::vector::budgets::validate_background_image_png(
                        &bytes,
                        &AssetDecodeBudgets::strict_untrusted(),
                    )
                    .unwrap_or_else(|error| panic!("{name}/{}: {error:#}", spec.path));
                }
            }
            BundleAssetKind::Text => {
                let text = std::str::from_utf8(&bytes).expect("text asset is UTF-8");
                assert!(!text.is_empty(), "{name}/{}", spec.path);
                assert!(
                    bytes.len() as u64 <= AssetDecodeBudgets::strict_untrusted().max_text_bytes,
                    "{name}/{}: text asset must fit STRICT_UNTRUSTED",
                    spec.path
                );
                assert_eq!(prepared.text.as_deref(), Some(text));
            }
            _ => {}
        }
    }
    assert_eq!(prepared.total_asset_bytes, total);
}

fn assert_materials_draw(name: &str, renderer: &mut SceneRenderer, plain: &mut SceneRenderer) {
    let lit = theme_scene(name, true);
    let bare = theme_scene(name, false);
    let mut frame = None;
    let has_emblem = named(name).unwrap().bundle.is_some_and(|bundle| {
        bundle
            .assets
            .iter()
            .any(|asset| asset.kind == BundleAssetKind::Svg)
    });
    for index in 0..3 {
        let drawn = renderer
            .render_scene(&lit, &frame_context(144, index), VIEWPORT)
            .unwrap();
        // Pointer moves every frame under the pointer-bound light (or moving material), so frames
        // redraw; still themes without a pointer-lit emblem reuse their idle frame after frame 0.
        if index == 0 || has_emblem || moves_by_itself(name) {
            assert!(!drawn.reused_idle_frame, "{name}");
        } else {
            assert!(drawn.reused_idle_frame, "{name} stays idle");
        }
        assert_eq!(drawn.has_active_animations, moves_by_itself(name), "{name}");
        assert_structured_timings(&drawn);
        frame = Some(drawn);
    }
    let frame = frame.unwrap();
    let reference = plain
        .render_scene(&bare, &frame_context(144, 2), VIEWPORT)
        .unwrap();
    assert_eq!(
        panel_pixels(&frame) != panel_pixels(&reference),
        draws_without_its_module(name),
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

        // Isolate the trail from the living background, surface material, and screen post. Its
        // history must stay transparent outside the pointer's path, even after several frames.
        let mut trail = lit;
        let bundle = named(name).unwrap().bundle.unwrap();
        for (index, material) in bundle.materials.iter().enumerate() {
            if material.role != BundleMaterialRole::PingPongSim {
                trail
                    .upsert_node(SceneNode::new(
                        NodeId(FIRST_MATERIAL + index as u64),
                        group(Transform3D::IDENTITY, Vec::new()),
                    ))
                    .unwrap();
            }
        }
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

    let bundled_names = bundled_shipped_names();
    assert_eq!(bundled_names.len(), SHIPPED.len() - 1);
    let shipped_set: BTreeSet<&str> = bundled_names.iter().copied().collect();
    for declared in &DECLARED {
        assert!(
            shipped_set.contains(declared.theme),
            "DECLARED references unknown theme {:?}",
            declared.theme
        );
    }

    let worker = worker();
    let mut probe = cpu(refresh_budget_us(144));
    assert!(prepare_shipped_bundle("no-such-theme", &worker, &mut probe).is_err());

    let mut prepared = Vec::with_capacity(bundled_names.len() + 2);
    let mut total_declared_materials = 0usize;
    for name in std::iter::once(ORIGINAL_NAME)
        .chain(bundled_names.iter().copied())
        .chain(std::iter::once(ORIGINAL_NAME))
    {
        let bundle = prepare_shipped_bundle(name, &worker, &mut probe)
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
        if name == ORIGINAL_NAME {
            assert!(bundle.theme.bundle.is_none());
            assert!(bundle.materials.is_empty() && bundle.assets.is_empty());
            assert!(bundle.readability_normal.reads());
            assert!(bundle.readability_high_contrast.reads());
        } else {
            assert_shipped_bundle(name, &bundle);
            total_declared_materials += bundle.materials.len();
        }
        prepared.push(bundle);
    }
    assert_eq!(
        total_declared_materials,
        DECLARED.len(),
        "every material across all {} bundled shipped themes must be locked in DECLARED",
        bundled_names.len()
    );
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
    let expected_generations = prepared.len() as u64;
    for (vblank, bundle) in (1..).zip(prepared) {
        let name = bundle.theme.name.clone();
        let ids: BTreeSet<_> = bundle.materials.iter().map(|m| m.shader_id).collect();
        let has_desktop_materials = bundle
            .materials
            .iter()
            .any(|m| m.role != BundleMaterialRole::WindowEffect);
        let brings_module = bundle.world_module.is_some();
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
        assert_eq!(receipt.has_sandbox, brings_module);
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

        if name == ORIGINAL_NAME || !has_desktop_materials {
            let scene = theme_scene(&name, false);
            let ctx = frame_context(144, 0);
            let first = renderer.render_scene(&scene, &ctx, VIEWPORT).unwrap();
            let again = renderer.render_scene(&scene, &ctx, VIEWPORT).unwrap();
            assert!(!first.has_active_animations, "{name}");
            assert!(again.reused_idle_frame && again.damage.is_empty(), "{name}");
            assert_eq!(again.pixels, first.pixels, "{name}");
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
    assert_eq!(switcher.active_generation(), expected_generations);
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

    for name in desktop_material_shipped_names() {
        let mut probe = cpu(budget);
        let prepared = prepare_shipped_bundle(name, &worker, &mut probe).unwrap();
        let kept_under_reduce_motion = prepared
            .materials
            .iter()
            .filter(|material| material.role != BundleMaterialRole::WindowEffect)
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
            assert_eq!(
                panel_pixels(&still) != panel_pixels(&reference),
                draws_without_its_module(name),
                "{name}"
            );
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
        for name in desktop_material_shipped_names() {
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
            let medium_budget = QualityLevel::Medium.budget();
            let moves_at_medium = switcher.active_bundle().unwrap().materials.iter().any(|m| {
                m.role != BundleMaterialRole::WindowEffect
                    && (m.role == BundleMaterialRole::LivingBackground
                        || medium_budget.allows_shader_class(m.compiled().cost.quality_tier))
                    && (m.role == BundleMaterialRole::PingPongSim
                        || (m.verified.uses_time() && m.uses_clock))
            });
            assert_eq!(
                frame.has_active_animations, moves_at_medium,
                "{name}: Medium keeps living backgrounds and Medium-class materials"
            );
            // A simulation whose shader is above Medium's class waits where it stands.
            let simulates_at_medium = switcher
                .active_bundle()
                .unwrap()
                .materials
                .iter()
                .filter(|m| m.role == BundleMaterialRole::PingPongSim)
                .all(|m| medium_budget.allows_shader_class(m.compiled().cost.quality_tier));
            if let Some(id) = pp {
                // Medium keeps the simulation, restarted in buffers of half
                // the resolution; one it holds still has not stepped since.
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

            // At Low, surface/screen materials and ping-pong simulations stand down, while
            // LivingBackground stays rendered so wallpapers never vanish under load.
            let (frame, ctx) = draw_frame(&mut renderer, &mut tree, hz, &mut index);
            assert_eq!(frame.quality_level, QualityLevel::Low);
            let living_bg_present = switcher
                .active_bundle()
                .unwrap()
                .materials
                .iter()
                .any(|m| m.role == BundleMaterialRole::LivingBackground);
            let living_bg_moves = switcher.active_bundle().unwrap().materials.iter().any(|m| {
                m.role == BundleMaterialRole::LivingBackground
                    && m.verified.uses_time()
                    && m.uses_clock
            });
            assert_eq!(
                frame.has_active_animations, living_bg_moves,
                "{name} at Low"
            );
            let mut plain = cpu(budget);
            plain.quality_ladder_mut().set_level(QualityLevel::Low);
            let mut bare = bare.clone();
            send_cursor_batch(&mut bare, &ctx, index);
            let reference = plain.render_scene(&bare, &ctx, VIEWPORT).unwrap();
            if living_bg_present && draws_without_its_module(name) {
                assert_ne!(
                    frame.pixels, reference.pixels,
                    "{name} must keep its living background rendered at Low"
                );
            } else {
                assert_eq!(frame.pixels, reference.pixels, "{name} at Low");
            }
            let parked = pp.and_then(|id| renderer.ping_pong_iterations(id));
            let idle = renderer.render_scene(&tree, &ctx, VIEWPORT).unwrap();
            if !living_bg_moves {
                assert!(idle.reused_idle_frame && idle.damage.is_empty(), "{name}");
                assert_eq!(idle.pixels, frame.pixels);
            }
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
                // Back at full resolution it starts again, and runs on; one that waited at
                // Medium still has its buffers and runs on from there.
                let first = if simulates_at_medium { 1 } else { 2 };
                assert_eq!(renderer.ping_pong_iterations(id), Some(first), "{name}");
                draw_frame(&mut renderer, &mut tree, hz, &mut index);
                assert_eq!(renderer.ping_pong_iterations(id), Some(first + 1), "{name}");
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
    use seeddesk_appearance::appearance::theme::{
        EMBLEM_INSET_SHARE, EMBLEM_LEAST_INSET, EMBLEM_PLINTH_SHARE, EMBLEM_SHARE, EMBLEM_SIDES,
    };
    use seeddesk_theme_wasm::{read_interface, shipped_theme_wasm, HOST_MODULE};

    use crate::sandbox::{
        DecorationLayer, HostProtectedZones, ProtectedZoneKind, SandboxPlanePolicy, WorldEvent,
        WorldPolicy, WorldRenderRequest, WorldVmRunner, WorldWakeState,
    };

    let compiled = shipped_theme_wasm("vitrail")
        .expect("vitrail ships a compiled Rust WASM module via seeddesk-theme-wasm");
    let interface = read_interface(compiled.bytes).expect("valid compiled WASM module");
    assert!(
        interface
            .imports
            .iter()
            .all(|(module, _)| module == HOST_MODULE),
        "only seeddesk_theme_v1 imports are allowed: {:?}",
        interface.imports
    );
    assert!(
        interface.exports.iter().any(|e| e == "world_step")
            && interface.exports.iter().any(|e| e == "world_render_output"),
        "expected world exports, got {:?}",
        interface.exports
    );
    assert!(
        interface.memory_pages <= 4,
        "vitrail linear memory should stay tight (got {} pages)",
        interface.memory_pages
    );
    assert!(
        compiled.bytes.len() as u64
            <= seeddesk_appearance::appearance::theme::AssetDecodeBudgets::STRICT_UNTRUSTED
                .max_wasm_bytes,
        "vitrail.wasm ({} bytes) must fit STRICT_UNTRUSTED",
        compiled.bytes.len()
    );

    let worker = worker();
    let budget = refresh_budget_us(144);
    let mut probe = cpu(budget);
    let prepared = prepare_shipped_bundle("vitrail", &worker, &mut probe).unwrap();
    assert!(prepared.module.is_none());
    let factory = prepared
        .world_module
        .clone()
        .expect("vitrail ships a compiled world WASM module");
    let rosette_id = derive_bundle_resource_id("vitrail", "vitrail-rosette");

    let runner = WorldVmRunner::spawn().unwrap();
    let normal = AccessibilityOverrides::default();
    let policy_for = |a11y: AccessibilityOverrides, plane: SandboxPlanePolicy| WorldPolicy {
        accessibility: a11y,
        plane_policy: plane,
        pointer_withheld: false,
        ..WorldPolicy::default()
    };
    runner.set_policy(policy_for(normal, SandboxPlanePolicy::Normal));
    runner.install(Some(factory));

    let empty_zones = HostProtectedZones::default();
    let render_at = |now_ms: f64,
                     pointer: [f32; 2],
                     size: [f32; 2],
                     scale: f32,
                     protected: &HostProtectedZones| {
        runner.push_event(WorldEvent::PointerMoved {
            pos: pointer,
            vel: [0.0, 0.0],
            timestamp_ms: now_ms,
        });
        runner.advance(now_ms);
        runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport: RectF::new(0.0, 0.0, size[0], size[1]),
                scale_factor: scale,
                protected: protected.clone(),
            },
        );
        runner.wait_idle();
        assert_eq!(runner.quarantine_reason(), None);
        runner.latest_snapshot(1)
    };

    let snap_a = render_at(1_000.0, [320.0, 240.0], [1920.0, 1080.0], 1.0, &empty_zones)
        .expect("first vitrail snapshot");
    let first_step_fuel = runner.step_fuel_used();
    let first_render_fuel = snap_a.fuel_used;
    assert_eq!(
        runner.wake_state(1_000.0),
        WorldWakeState::Immediate,
        "active vitrail world paces smoothly with the display refresh"
    );
    assert_eq!(
        snap_a.decorations.len(),
        21,
        "3 seals + 4 3D astrolabes + 11 3D crystals + 3 3D crown rosettes"
    );
    assert!(
        snap_a.decorations.iter().all(|d| d.parent_id.is_none()),
        "each ornament must be an independent top-level node for per-corner anti-spoofing"
    );
    let images = snap_a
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
    let astrolabes = snap_a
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
    let crystals = snap_a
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
    let rosettes = snap_a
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
    assert_eq!(rosettes, 3, "three sculpted 3D crown rosettes");

    let snap_b = render_at(
        2_500.0,
        [1_600.0, 820.0],
        [1920.0, 1080.0],
        1.0,
        &empty_zones,
    )
    .expect("second vitrail snapshot");
    let steady_step_fuel = runner.step_fuel_used();
    let steady_render_fuel = snap_b.fuel_used;
    let declared_fuel = named("vitrail")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .unwrap()
        .max_fuel_per_frame;
    println!(
        "vitrail.wasm: {} bytes, {} pages; world_step fuel: first={first_step_fuel}, steady={steady_step_fuel}; world_render_output fuel: first={first_render_fuel}, steady={steady_render_fuel}",
        compiled.bytes.len(),
        interface.memory_pages,
    );
    assert!(
        first_step_fuel > 0 && first_step_fuel <= declared_fuel && first_step_fuel <= 550_000,
        "vitrail first world_step fuel {first_step_fuel} out of bounds (declared budget {declared_fuel})"
    );
    assert!(
        steady_step_fuel > 0 && steady_step_fuel <= 5_000,
        "vitrail steady world_step fuel {steady_step_fuel} out of bounds"
    );
    assert!(
        first_render_fuel > 0
            && first_render_fuel <= declared_fuel
            && first_render_fuel <= 350_000,
        "vitrail first world_render_output fuel {first_render_fuel} out of bounds (declared budget {declared_fuel})"
    );
    assert!(
        steady_render_fuel > 0
            && steady_render_fuel <= declared_fuel
            && steady_render_fuel <= 300_000,
        "vitrail steady world_render_output fuel {steady_render_fuel} out of bounds (declared budget {declared_fuel})"
    );
    assert_eq!(snap_b.decorations.len(), 21);
    assert_ne!(
        snap_a.decorations[3].node.kind,
        snap_b.decorations[3].node.kind
    );
    assert_ne!(
        snap_a.decorations[7].node.kind,
        snap_b.decorations[7].node.kind
    );
    assert_ne!(
        snap_a.decorations[18].node.kind,
        snap_b.decorations[18].node.kind
    );

    // Emblem clearance across display sizes and HiDPI scales (in logical output space).
    let emblem_logical = |[width, height]: [f32; 2]| -> RectF {
        let side = (width.min(height) * EMBLEM_SHARE).clamp(EMBLEM_SIDES[0], EMBLEM_SIDES[1]);
        let inset = (side * EMBLEM_INSET_SHARE).max(EMBLEM_LEAST_INSET);
        let pad = side * EMBLEM_PLINTH_SHARE;
        RectF::new(
            width - (inset + side + pad),
            height - (inset + side + pad),
            side + pad * 2.0,
            side + pad * 2.0,
        )
    };
    for ([phys_w, phys_h], scale) in [
        ([1280.0, 800.0], 1.0f32),
        ([1920.0, 1080.0], 1.0),
        ([2560.0, 1440.0], 1.0),
        ([2880.0, 1620.0], 1.5),
        ([3840.0, 2160.0], 2.0),
        ([1080.0, 1920.0], 1.25),
    ] {
        let logical = [phys_w / scale, phys_h / scale];
        let snap = render_at(
            3_000.0,
            [logical[0] * 0.5, logical[1] * 0.5],
            logical,
            scale,
            &empty_zones,
        )
        .expect("scaled vitrail snapshot");
        let emblem = emblem_logical(logical);
        let bounds: Vec<RectF> = snap
            .decorations
            .iter()
            .filter_map(|d| match &d.node.kind {
                NodeKind::Mesh3D { bounds, .. } | NodeKind::Image { bounds, .. } => Some(*bounds),
                _ => None,
            })
            .collect();
        assert_eq!(bounds.len(), 21, "{logical:?} at {scale}");
        for rect in &bounds {
            assert!(
                rect.intersect(emblem).is_none(),
                "{logical:?} at {scale}: {rect:?} covers the emblem {emblem:?}"
            );
        }
        let nearest = bounds
            .iter()
            .filter(|rect| rect.x + rect.width > emblem.x)
            .map(|rect| emblem.y - rect.bottom())
            .filter(|gap| *gap >= 0.0)
            .fold(f32::INFINITY, f32::min);
        assert!(nearest < 24.0, "{logical:?} at {scale}: {nearest}");
    }

    // Render vitrail's emitted 3D ornaments and SVG seals across Tier 0, Tier 1, and Tier 2.
    let tier_snap = render_at(3_500.0, [200.0, 120.0], [640.0, 360.0], 1.0, &empty_zones)
        .expect("tier render snapshot");
    assert_eq!(tier_snap.decorations.len(), 21);
    let mut tree = SceneTree::new(SceneId(99));
    let mut children = Vec::with_capacity(tier_snap.decorations.len());
    for dec in &tier_snap.decorations {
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
    let rosette_rgba = prepared
        .assets
        .iter()
        .find(|a| a.resource_id == rosette_id)
        .and_then(|a| a.decoded_rgba.clone())
        .expect("vitrail-rosette SVG rasterized during prepare");
    for tier in [RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan] {
        let mut tier_renderer = SceneRenderer::with_tier(tier, config(budget))
            .unwrap_or_else(|err| panic!("tier {tier:?} must be available: {err:#}"));
        tier_renderer
            .register_raster_image(
                rosette_id,
                rosette_rgba.0,
                rosette_rgba.1,
                &rosette_rgba.2,
                false,
            )
            .unwrap();
        tier_renderer
            .register_resource_texture(
                rosette_id,
                rosette_rgba.0,
                rosette_rgba.1,
                rosette_rgba.2.clone(),
            )
            .unwrap();
        let rendered = tier_renderer
            .render_scene(&tree, &frame_context(60, 0), [640, 360])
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
            "vitrail's 3D ornaments should light substantial corner pixels on {tier:?} (got {lit_pixels})"
        );
    }

    // Covering only the top-right corner strips only that corner's cluster.
    let mut covered = HostProtectedZones::default();
    covered.push(
        ProtectedZoneKind::ClientWindow,
        RectF::new(1_720.0, 0.0, 200.0, 220.0),
    );
    let partial = render_at(4_000.0, [960.0, 540.0], [1920.0, 1080.0], 1.0, &covered)
        .expect("partial snapshot");
    assert!(
        partial.decorations.len() < 21 && partial.decorations.len() >= 13,
        "only the covered top-right corner should be stripped: kept {}",
        partial.decorations.len()
    );

    // Every unbreakable accessibility override and ExclusiveLock silences all ornaments and
    // burns no idle wakeups.
    let mut clock_ms = 5_000.0;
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
        clock_ms += 100.0;
        runner.set_policy(policy_for(a11y, plane));
        let suppressed = render_at(
            clock_ms,
            [960.0, 540.0],
            [1920.0, 1080.0],
            1.0,
            &empty_zones,
        );
        let count = suppressed.as_ref().map_or(0, |s| s.decorations.len());
        assert_eq!(
            count, 0,
            "expected zero decorations under {a11y:?} / {plane:?}"
        );
        assert_eq!(
            runner.wake_state(clock_ms),
            WorldWakeState::Idle,
            "expected idle wake state under {a11y:?} / {plane:?}"
        );
    }

    // Vitrail's exact compiled `.wasm` also loads and runs identically as an approved
    // ExternalRepository theme under STRICT_UNTRUSTED budgets.
    let mut external_theme = named("vitrail").unwrap();
    let wasm = external_theme
        .bundle
        .as_mut()
        .unwrap()
        .wasm
        .as_mut()
        .unwrap();
    wasm.sha256 = compiled.sha256.to_owned();
    wasm.origin = WasmOriginPolicy::HermeticSourceBuild {
        source_manifest: "wasm-src/lib.rs".to_owned(),
        toolchain_pin: "rust-pinned".to_owned(),
        source_sha256: "0".repeat(64),
    };
    let source = shipped_bundle_source("vitrail").unwrap();
    let external_trust = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(compiled.sha256),
        sighted: true,
    };
    let mut ext_probe = cpu(budget);
    let ext_prepared = ThemeBundleLoader::prepare(
        external_theme,
        external_trust,
        &source,
        &worker,
        &mut ext_probe,
    )
    .expect("compiled vitrail.wasm must load under ExternalRepository STRICT_UNTRUSTED");
    assert_eq!(ext_prepared.trust, external_trust);
    let ext_factory = ext_prepared
        .world_module
        .expect("external vitrail world module");
    let ext_runner = WorldVmRunner::spawn().unwrap();
    ext_runner.set_policy(policy_for(normal, SandboxPlanePolicy::Normal));
    ext_runner.install(Some(ext_factory));
    ext_runner.push_event(WorldEvent::PointerMoved {
        pos: [320.0, 240.0],
        vel: [0.0, 0.0],
        timestamp_ms: 1_000.0,
    });
    ext_runner.advance(1_000.0);
    ext_runner.request_output_render(
        1,
        WorldRenderRequest {
            viewport: RectF::new(0.0, 0.0, 1920.0, 1080.0),
            scale_factor: 1.0,
            protected: empty_zones,
        },
    );
    ext_runner.wait_idle();
    assert_eq!(ext_runner.quarantine_reason(), None);
    let ext_snap = ext_runner
        .latest_snapshot(1)
        .expect("external vitrail snapshot");
    assert_eq!(ext_snap.decorations.len(), 21);
}

fn vitrail_world_factory() -> crate::sandbox::WorldVmFactory {
    use crate::sandbox::{
        DecorationLayer, EventModes, ThemeSandboxConfig, ThemeSandboxFactory, WorldVmFactory,
    };
    let compiled = seeddesk_theme_wasm::shipped_theme_wasm("vitrail")
        .expect("vitrail ships compiled Rust WASM");
    let wasm = named("vitrail")
        .unwrap()
        .bundle
        .unwrap()
        .wasm
        .expect("vitrail declares a WASM module");
    let config = ThemeSandboxConfig {
        max_fuel_per_frame: wasm.max_fuel_per_frame,
        max_memory_bytes: wasm.max_memory_bytes as usize,
        allowed_layers: vec![DecorationLayer::AmbientForeground],
        allowed_resource_ids: vec![derive_bundle_resource_id("vitrail", "vitrail-rosette")],
        ..ThemeSandboxConfig::default()
    };
    let sandbox = ThemeSandboxFactory::new(compiled.bytes, config).unwrap();
    WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .expect("vitrail exports world_step and world_render_output")
}

/// Vitrail's logical ornaments map to 2x physical geometry, 2x 3D depth/lights,
/// and ~4x rendered pixel coverage on a 200% HiDPI display.
#[test]
fn vitrail_ornaments_grow_with_display_scale() {
    use crate::sandbox::{
        HostProtectedZones, SandboxPlanePolicy, WorldEvent, WorldPolicy, WorldRenderRequest,
        WorldVmRunner,
    };

    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(WorldPolicy {
        plane_policy: SandboxPlanePolicy::Normal,
        pointer_withheld: false,
        ..WorldPolicy::default()
    });
    runner.install(Some(vitrail_world_factory()));
    runner.push_event(WorldEvent::PointerMoved {
        pos: [720.0, 450.0],
        vel: [0.0, 0.0],
        timestamp_ms: 1_000.0,
    });
    runner.advance(1_000.0);
    runner.request_output_render(
        1,
        WorldRenderRequest {
            viewport: RectF::new(0.0, 0.0, 1440.0, 900.0),
            scale_factor: 1.0,
            protected: HostProtectedZones::default(),
        },
    );
    runner.request_output_render(
        2,
        WorldRenderRequest {
            viewport: RectF::new(0.0, 0.0, 1440.0, 900.0),
            scale_factor: 2.0,
            protected: HostProtectedZones::default(),
        },
    );
    runner.wait_idle();
    assert_eq!(runner.quarantine_reason(), None);

    let plain = runner.latest_snapshot(1).expect("1x vitrail snapshot");
    let fine = runner.latest_snapshot(2).expect("2x vitrail snapshot");
    assert_eq!(plain.decorations.len(), 21);
    assert_eq!(fine.decorations.len(), 21);

    let mut checked_meshes = 0usize;
    let mut checked_point_lights = 0usize;
    for (p, f) in plain.decorations.iter().zip(&fine.decorations) {
        let rect_of = |kind: &NodeKind| match kind {
            NodeKind::Mesh3D { bounds, .. } | NodeKind::Image { bounds, .. } => *bounds,
            other => panic!("unexpected vitrail node kind: {other:?}"),
        };
        let pr = rect_of(&p.node.kind);
        let fr = rect_of(&f.node.kind);
        // Renderer applies `Transform3D::scale(scale, scale, 1.0)` when compositing world
        // decorations onto a HiDPI display, so identical logical boxes double physically.
        for (plain_px, fine_px) in [
            (pr.x, fr.x * 2.0),
            (pr.y, fr.y * 2.0),
            (pr.width, fr.width * 2.0),
            (pr.height, fr.height * 2.0),
        ] {
            assert!(
                (plain_px * 2.0 - fine_px).abs() < 0.1,
                "physical ornament box failed to double: {plain_px} -> {fine_px}"
            );
        }
        if let (
            NodeKind::Mesh3D {
                vertices: pv,
                indices: pi,
                lights: pl,
                ..
            },
            NodeKind::Mesh3D {
                vertices: fv,
                indices: fi,
                lights: fl,
                ..
            },
        ) = (&p.node.kind, &f.node.kind)
        {
            checked_meshes += 1;
            assert_eq!(pv.len(), fv.len());
            assert_eq!(pi.len(), fi.len());
            for (v1, v2) in pv.iter().zip(fv) {
                assert!((v1.pos[0] - v2.pos[0]).abs() < 0.01);
                assert!((v1.pos[1] - v2.pos[1]).abs() < 0.01);
                assert!(
                    (v1.pos[2] * 2.0 - v2.pos[2]).abs() < 0.05,
                    "3D vertex depth must scale with display scale: {} -> {}",
                    v1.pos[2],
                    v2.pos[2]
                );
            }
            for (l1, l2) in pl.iter().zip(fl) {
                if let (
                    LightSource::Point {
                        position: p1,
                        radius: r1,
                        ..
                    },
                    LightSource::Point {
                        position: p2,
                        radius: r2,
                        ..
                    },
                ) = (l1, l2)
                {
                    checked_point_lights += 1;
                    for axis in 0..3 {
                        assert!(
                            (p1[axis] * 2.0 - p2[axis]).abs() < 0.05,
                            "point light axis {axis} must scale 2x: {} -> {}",
                            p1[axis],
                            p2[axis]
                        );
                    }
                    assert!(
                        (r1 * 2.0 - r2).abs() < 0.05,
                        "point light radius must scale 2x: {r1} -> {r2}"
                    );
                }
            }
        }
    }
    assert_eq!(
        checked_meshes, 18,
        "4 astrolabes + 11 crystals + 3 rosettes"
    );
    assert_eq!(checked_point_lights, 18);

    // Render logical [640, 360] at 1x ([640, 360]) vs 2x ([1280, 720] with Transform3D::scale(2, 2, 1))
    // and verify the physical rendered ornament extent doubles in both dimensions.
    runner.request_output_render(
        3,
        WorldRenderRequest {
            viewport: RectF::new(0.0, 0.0, 640.0, 360.0),
            scale_factor: 1.0,
            protected: HostProtectedZones::default(),
        },
    );
    runner.request_output_render(
        4,
        WorldRenderRequest {
            viewport: RectF::new(0.0, 0.0, 640.0, 360.0),
            scale_factor: 2.0,
            protected: HostProtectedZones::default(),
        },
    );
    runner.wait_idle();
    let rosette_id = derive_bundle_resource_id("vitrail", "vitrail-rosette");
    let white_seal = vec![255u8; 8 * 8 * 4];
    let render_lit = |snap: &crate::sandbox::OutputSnapshot,
                      size: [u32; 2],
                      transform: Transform3D|
     -> (usize, [u32; 4]) {
        let mut tree = SceneTree::new(SceneId(101));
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
        let mut renderer = cpu(refresh_budget_us(144));
        renderer
            .register_raster_image(rosette_id, 8, 8, &white_seal, false)
            .unwrap();
        renderer
            .register_resource_texture(rosette_id, 8, 8, white_seal.clone())
            .unwrap();
        let rendered = renderer
            .render_scene(&tree, &frame_context(60, 0), size)
            .unwrap();
        let mut lit = 0usize;
        let mut min_x = size[0];
        let mut min_y = size[1];
        let mut max_x = 0u32;
        let mut max_y = 0u32;
        for y in 0..size[1] {
            for x in 0..size[0] {
                let idx = ((y * size[0] + x) * 4) as usize;
                let px = &rendered.pixels[idx..idx + 4];
                if px[0] > 16 || px[1] > 16 || px[2] > 16 {
                    lit += 1;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
        (lit, [min_x, min_y, max_x - min_x + 1, max_y - min_y + 1])
    };
    let (lit_1x, bbox_1x) = render_lit(
        &runner.latest_snapshot(3).unwrap(),
        [640, 360],
        Transform3D::IDENTITY,
    );
    let (lit_2x, bbox_2x) = render_lit(
        &runner.latest_snapshot(4).unwrap(),
        [1280, 720],
        Transform3D::scale(2.0, 2.0, 1.0),
    );
    let area_ratio = lit_2x as f32 / lit_1x.max(1) as f32;
    let width_ratio = bbox_2x[2] as f32 / bbox_1x[2].max(1) as f32;
    let height_ratio = bbox_2x[3] as f32 / bbox_1x[3].max(1) as f32;
    assert!(
        (3.4..=4.6).contains(&area_ratio),
        "2x HiDPI should render ~4x lit ornament pixels (1x={lit_1x}, 2x={lit_2x}, ratio={area_ratio:.2})"
    );
    assert!(
        (1.9..=2.1).contains(&width_ratio) && (1.9..=2.1).contains(&height_ratio),
        "2x HiDPI ornament span should double: 1x={bbox_1x:?}, 2x={bbox_2x:?}"
    );
}

/// Withholding/restoring the pointer glides smoothly without snapping to [-1, -1],
/// and clearing Reduce Motion or `screen_effects_off` resumes animation with no
/// unrelated input event required.
#[test]
fn vitrail_pointer_withhold_glides_and_overrides_resume() {
    use crate::sandbox::{
        HostProtectedZones, SandboxPlanePolicy, WorldEvent, WorldPolicy, WorldRenderRequest,
        WorldVmRunner, WorldWakeState,
    };

    let normal = AccessibilityOverrides::default();
    let policy_for = |a11y: AccessibilityOverrides, pointer_withheld: bool| WorldPolicy {
        accessibility: a11y,
        plane_policy: SandboxPlanePolicy::Normal,
        pointer_withheld,
        ..WorldPolicy::default()
    };
    let render_req = WorldRenderRequest {
        viewport: RectF::new(0.0, 0.0, 1920.0, 1080.0),
        scale_factor: 1.0,
        protected: HostProtectedZones::default(),
    };
    let centers = |snap: &crate::sandbox::OutputSnapshot| -> Vec<[f32; 2]> {
        snap.decorations
            .iter()
            .map(|d| match &d.node.kind {
                NodeKind::Mesh3D { bounds, .. } | NodeKind::Image { bounds, .. } => [
                    bounds.x + bounds.width * 0.5,
                    bounds.y + bounds.height * 0.5,
                ],
                other => panic!("unexpected node kind: {other:?}"),
            })
            .collect()
    };
    let max_shift = |a: &[[f32; 2]], b: &[[f32; 2]]| -> f32 {
        a.iter()
            .zip(b)
            .map(|(p, q)| (p[0] - q[0]).abs().max((p[1] - q[1]).abs()))
            .fold(0.0f32, f32::max)
    };

    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(policy_for(normal, false));
    runner.install(Some(vitrail_world_factory()));

    // 1. Live pointer near lower-right -> withhold -> 16 ms later must glide, not snap.
    runner.push_event(WorldEvent::PointerMoved {
        pos: [1_760.0, 960.0],
        vel: [0.0, 0.0],
        timestamp_ms: 1_000.0,
    });
    runner.advance(1_000.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    let live_centers = centers(&runner.latest_snapshot(1).unwrap());
    assert_eq!(live_centers.len(), 21);

    runner.set_policy(policy_for(normal, true));
    runner.advance(1_016.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    let withheld_16ms = centers(&runner.latest_snapshot(1).unwrap());
    let withhold_jump = max_shift(&live_centers, &withheld_16ms);
    assert!(
        withhold_jump < 2.5,
        "withholding pointer snapped ornaments by {withhold_jump:.2} px in 16 ms"
    );

    // Settling while withheld approaches neutral center [960, 540], not top-left [0, 0].
    runner.advance(2_500.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    let settled_centers = centers(&runner.latest_snapshot(1).unwrap());

    let neutral_ref = WorldVmRunner::spawn().unwrap();
    neutral_ref.set_policy(policy_for(normal, false));
    neutral_ref.install(Some(vitrail_world_factory()));
    neutral_ref.push_event(WorldEvent::PointerMoved {
        pos: [960.0, 540.0],
        vel: [0.0, 0.0],
        timestamp_ms: 2_500.0,
    });
    neutral_ref.advance(2_500.0);
    neutral_ref.request_output_render(1, render_req.clone());
    neutral_ref.wait_idle();
    let neutral_centers = centers(&neutral_ref.latest_snapshot(1).unwrap());
    let settled_vs_neutral = max_shift(&settled_centers, &neutral_centers);
    assert!(
        settled_vs_neutral < 0.25,
        "withheld ornaments should settle to neutral center, differed by {settled_vs_neutral:.2} px"
    );

    // Restoring pointer at opposite corner also glides smoothly over 16 ms instead of snapping.
    runner.set_policy(policy_for(normal, false));
    runner.push_event(WorldEvent::PointerMoved {
        pos: [160.0, 120.0],
        vel: [0.0, 0.0],
        timestamp_ms: 2_516.0,
    });
    runner.advance(2_516.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    let restored_16ms = centers(&runner.latest_snapshot(1).unwrap());
    let restore_jump = max_shift(&settled_centers, &restored_16ms);
    assert!(
        restore_jump < 2.5,
        "restoring pointer snapped ornaments by {restore_jump:.2} px in 16 ms"
    );

    // A pointer event stepped at an unchanged timestamp (dt == 0, e.g. mixed-refresh displays)
    // must keep gliding instead of snapping pointer_weight to 1.0.
    runner.push_event(WorldEvent::PointerMoved {
        pos: [120.0, 100.0],
        vel: [0.0, 0.0],
        timestamp_ms: 2_516.0,
    });
    runner.advance(2_516.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    let same_ts_centers = centers(&runner.latest_snapshot(1).unwrap());
    let same_ts_jump = max_shift(&restored_16ms, &same_ts_centers);
    assert!(
        same_ts_jump < 0.01,
        "dt == 0 pointer step snapped ornaments by {same_ts_jump:.2} px"
    );

    // 2. Resume after Reduce Motion (even when an event stepped the world during Reduce Motion),
    //    without pushing any new event on clear.
    runner.set_policy(policy_for(
        AccessibilityOverrides {
            reduce_motion: true,
            ..normal
        },
        false,
    ));
    runner.push_event(WorldEvent::PointerMoved {
        pos: [400.0, 300.0],
        vel: [0.0, 0.0],
        timestamp_ms: 3_000.0,
    });
    runner.advance(3_000.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    assert_eq!(runner.latest_snapshot(1).unwrap().decorations.len(), 0);
    assert_eq!(runner.wake_state(3_000.0), WorldWakeState::Idle);

    runner.set_policy(policy_for(normal, false));
    assert_eq!(
        runner.wake_state(3_016.0),
        WorldWakeState::Immediate,
        "clearing reduce_motion must restore Immediate wake without waiting for an event"
    );
    runner.advance(3_016.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    let rm_resumed_a = runner.latest_snapshot(1).unwrap();
    assert_eq!(rm_resumed_a.decorations.len(), 21);
    runner.advance(3_216.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    let rm_resumed_b = runner.latest_snapshot(1).unwrap();
    assert_eq!(rm_resumed_b.decorations.len(), 21);
    assert_ne!(
        rm_resumed_a.decorations[3].node.kind, rm_resumed_b.decorations[3].node.kind,
        "ornaments must actively animate after reduce_motion clears"
    );

    // 3. Resume after screen_effects_off: idles cleanly while off and resumes on clear
    //    without any unrelated event.
    runner.set_policy(policy_for(
        AccessibilityOverrides {
            screen_effects_off: true,
            ..normal
        },
        false,
    ));
    runner.advance(3_300.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    assert_eq!(runner.latest_snapshot(1).unwrap().decorations.len(), 0);
    assert_eq!(runner.wake_state(3_300.0), WorldWakeState::Idle);
    let steps_while_off = runner.call_counts().steps;
    runner.advance(3_400.0);
    runner.wait_idle();
    assert_eq!(
        runner.call_counts().steps,
        steps_while_off,
        "screen_effects_off must burn zero idle steps"
    );

    runner.set_policy(policy_for(normal, false));
    assert_eq!(
        runner.wake_state(3_416.0),
        WorldWakeState::Immediate,
        "clearing screen_effects_off must wake the world without waiting for an event"
    );
    runner.advance(3_416.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    assert_eq!(runner.wake_state(3_416.0), WorldWakeState::Immediate);
    let eff_resumed_a = runner.latest_snapshot(1).unwrap();
    assert_eq!(eff_resumed_a.decorations.len(), 21);
    runner.advance(3_616.0);
    runner.request_output_render(1, render_req.clone());
    runner.wait_idle();
    let eff_resumed_b = runner.latest_snapshot(1).unwrap();
    assert_eq!(eff_resumed_b.decorations.len(), 21);
    assert_ne!(
        eff_resumed_a.decorations[3].node.kind, eff_resumed_b.decorations[3].node.kind,
        "ornaments must actively animate after screen_effects_off clears"
    );

    // 4. Clearing screen_effects_off while reduce_motion stays on keeps wake_state Idle
    //    even after Vitrail idled itself under screen_effects_off, until reduce_motion also clears.
    runner.set_policy(policy_for(
        AccessibilityOverrides {
            screen_effects_off: true,
            ..normal
        },
        false,
    ));
    runner.advance(3_700.0);
    runner.wait_idle();
    assert_eq!(runner.wake_state(3_700.0), WorldWakeState::Idle);
    runner.set_policy(policy_for(
        AccessibilityOverrides {
            reduce_motion: true,
            screen_effects_off: true,
            ..normal
        },
        false,
    ));
    runner.set_policy(policy_for(
        AccessibilityOverrides {
            reduce_motion: true,
            ..normal
        },
        false,
    ));
    assert_eq!(
        runner.wake_state(3_716.0),
        WorldWakeState::Idle,
        "reduce_motion must still hold wake_state Idle when only screen_effects_off clears"
    );
    runner.set_policy(policy_for(normal, false));
    assert_eq!(runner.wake_state(3_732.0), WorldWakeState::Immediate);
    runner.advance(3_732.0);
    runner.request_output_render(1, render_req);
    runner.wait_idle();
    assert_eq!(runner.latest_snapshot(1).unwrap().decorations.len(), 21);
    assert_eq!(runner.wake_state(3_732.0), WorldWakeState::Immediate);
}

/// Cyanotype's first material is its window effect, beside the module that draws its background
/// and the print it hands its own material. Such a bundle prepares and goes live like any other.
#[test]
fn a_bundle_of_a_module_and_a_window_effect_prepares_and_goes_live() {
    let worker = worker();
    let budget = refresh_budget_us(144);
    let mut probe = cpu(budget);
    let prepared = prepare_shipped_bundle("cyanotype", &worker, &mut probe).unwrap();
    assert_shipped_bundle("cyanotype", &prepared);
    let shader_id = prepared.materials[0].shader_id;
    let mut renderer = cpu(budget);
    go_live(prepared, &mut renderer);
    let registered = renderer.material_shaders().get(shader_id).unwrap();
    assert!(registered.is_window_effect && !registered.clock_allowed);
}

#[derive(Debug, PartialEq)]
struct DataTextureSnapshot {
    width: u32,
    height: u32,
    texels: Vec<[f32; 4]>,
    revision: u64,
    sanitized_values: u32,
}

struct WorldStepSnapshot {
    decorations: Vec<crate::sandbox::EmittedDecoration>,
    wake_state: crate::sandbox::WorldWakeState,
    voices: Vec<crate::sandbox::EmittedSynthVoice>,
    data_textures: Vec<Option<DataTextureSnapshot>>,
    lattices: Vec<crate::sandbox::WindowLatticeOutcome>,
}

/// Runs a deterministic 1-step + 1-output-render + window-lattice pass on `factory` using only
/// permissions derived from `theme.required_built_in_permissions()`.
fn step_world_once(theme: &Theme, factory: crate::sandbox::WorldVmFactory) -> WorldStepSnapshot {
    use crate::sandbox::{
        AnonymizedWindowRect, ChromeSlot, ChromeSlotKind, HostProtectedZones, SandboxPlanePolicy,
        WindowLatticeMode, WindowLatticeRequest, WorldEvent, WorldPolicy, WorldRenderRequest,
        WorldVmRunner, MAX_DATA_TEXTURE_SLOTS,
    };

    let required = theme.required_built_in_permissions();
    let policy = WorldPolicy {
        accessibility: AccessibilityOverrides::default(),
        plane_policy: SandboxPlanePolicy::Normal,
        pointer_withheld: !required.bundle.read_pointer,
        allow_window_geometry: true,
        allow_window_deform: required.bundle.deform_windows,
        allow_link_controls: required.bundle.link_controls,
        audio_enabled: true,
        ..WorldPolicy::default()
    };

    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(policy);
    runner.install(Some(factory));
    runner.set_window_rects(&[
        AnonymizedWindowRect {
            id: 101,
            rect: [160.0, 120.0, 480.0, 320.0],
            focused: true,
        },
        AnonymizedWindowRect {
            id: 102,
            rect: [720.0, 180.0, 420.0, 280.0],
            focused: false,
        },
    ]);
    runner.push_event(WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: [0.0, 0.0, 1_920.0, 1_080.0],
        scale: 1.0,
    });
    runner.push_event(WorldEvent::WindowOpened {
        window_id: 101,
        rect: [160.0, 120.0, 480.0, 320.0],
        timestamp_ms: 1_000.0,
    });
    runner.push_event(WorldEvent::WindowOpened {
        window_id: 102,
        rect: [720.0, 180.0, 420.0, 280.0],
        timestamp_ms: 1_000.0,
    });
    runner.push_event(WorldEvent::WindowMoved {
        window_id: 101,
        rect: [200.0, 140.0, 480.0, 320.0],
        velocity: [180.0, 40.0],
        timestamp_ms: 1_000.0,
    });
    runner.push_event(WorldEvent::PointerMoved {
        pos: [520.0, 340.0],
        vel: [60.0, -20.0],
        timestamp_ms: 1_000.0,
    });
    runner.push_event(WorldEvent::ControlStateChanged {
        control_id: 101,
        value: 1.0,
    });
    runner.advance(1_000.0);

    let mut protected = HostProtectedZones::default();
    if let Some(wasm) = theme.bundle.as_ref().and_then(|b| b.wasm.as_ref()) {
        for slot_kind in &wasm.chrome_slots {
            match slot_kind {
                BundleChromeSlotKind::PanelBarSpare => {
                    let bounds = RectF::new(320.0, 1_041.0, 1_584.0, 38.0);
                    protected.chrome_slots.push(ChromeSlot {
                        slot_id: 0x2_0000_0001,
                        kind: ChromeSlotKind::PanelBarSpare,
                        edge_flags: 0,
                        bounds,
                        anchor: [120.0, 1_041.0, 200.0, 3.0],
                        visible_clips: vec![bounds],
                        linked_controls: vec![101, 102],
                        active_control_index: Some(0),
                        anonymized_target_id: 0,
                    });
                }
                BundleChromeSlotKind::WindowTitleSpare => {
                    let bounds = RectF::new(380.0, 144.0, 144.0, 36.0);
                    protected.chrome_slots.push(ChromeSlot {
                        slot_id: (2 << 48) | 101,
                        kind: ChromeSlotKind::WindowTitleSpare,
                        edge_flags: 0,
                        bounds,
                        anchor: [200.0, 140.0, 0.0, 0.0],
                        visible_clips: vec![bounds],
                        linked_controls: Vec::new(),
                        active_control_index: None,
                        anonymized_target_id: 101,
                    });
                }
            }
        }
    }

    runner.request_output_render(
        1,
        WorldRenderRequest {
            viewport: RectF::new(0.0, 0.0, 1_920.0, 1_080.0),
            scale_factor: 1.0,
            protected,
        },
    );
    runner.wait_idle();
    assert_eq!(
        runner.quarantine_reason(),
        None,
        "{}: world quarantined during 1-step render",
        theme.name
    );

    let decorations = runner
        .latest_snapshot(1)
        .map_or_else(Vec::new, |snap| snap.decorations.clone());
    let wake_state = runner.wake_state(1_000.0);
    let voices = runner.drain_audio_commands();
    let data_textures = (0..MAX_DATA_TEXTURE_SLOTS as u32)
        .map(|slot| {
            runner.data_texture(slot).map(|dt| DataTextureSnapshot {
                width: dt.width,
                height: dt.height,
                texels: dt.texels.clone(),
                revision: dt.revision,
                sanitized_values: dt.sanitized_values,
            })
        })
        .collect();

    let mut lattices = Vec::new();
    if required.bundle.deform_windows {
        for (mode, toward) in [
            (WindowLatticeMode::Open, None),
            (WindowLatticeMode::Close, None),
            (WindowLatticeMode::Minimise, Some([0.0, 260.0])),
            (WindowLatticeMode::Drag, None),
        ] {
            let outcome = runner.eval_window_lattice(WindowLatticeRequest {
                window_id_hash: 101,
                mode,
                progress: 0.45,
                width: 480.0,
                height: 320.0,
                cols: 9,
                rows: 9,
                toward,
            });
            assert_eq!(
                runner.quarantine_reason(),
                None,
                "{}: world quarantined during eval_window_lattice({mode:?})",
                theme.name
            );
            lattices.push(outcome);
        }
    }

    WorldStepSnapshot {
        decorations,
        wake_state,
        voices,
        data_textures,
        lattices,
    }
}

fn assert_readability_equivalent(
    label: &str,
    a: &crate::ThemeReadabilityReport,
    b: &crate::ThemeReadabilityReport,
) {
    assert_eq!(a.high_contrast, b.high_contrast, "{label}");
    assert_eq!(a.pairs_measured, b.pairs_measured, "{label}");
    assert_eq!(a.swatches_rendered, b.swatches_rendered, "{label}");
    assert_eq!(a.shortfalls, b.shortfalls, "{label}");
    assert!(a.reads(), "{label}: {:?}", a.shortfalls);
}

fn assert_prepared_materials_equivalent(
    label: &str,
    a_list: &[PreparedBundleMaterial],
    b_list: &[PreparedBundleMaterial],
    expected_b_theme_name: &str,
) {
    assert_eq!(a_list.len(), b_list.len(), "{label}: material count");
    for (a, b) in a_list.iter().zip(b_list) {
        assert_eq!(a.id, b.id, "{label}");
        assert_eq!(
            b.shader_id,
            derive_bundle_shader_id(expected_b_theme_name, &b.id),
            "{label}/{}: shader_id derivation",
            b.id
        );
        assert_eq!(a.role, b.role, "{label}/{}", a.id);
        assert_eq!(a.ping_pong_id, b.ping_pong_id, "{label}/{}", a.id);
        assert_eq!(a.ping_pong_format, b.ping_pong_format, "{label}/{}", a.id);
        assert_eq!(
            a.ping_pong_scale.to_bits(),
            b.ping_pong_scale.to_bits(),
            "{label}/{}",
            a.id
        );
        assert_eq!(a.read_ping_pong_id, b.read_ping_pong_id, "{label}/{}", a.id);
        assert_eq!(a.uniforms, b.uniforms, "{label}/{}", a.id);
        assert_eq!(a.quality_cost, b.quality_cost, "{label}/{}", a.id);
        assert_eq!(
            a.kept_under_reduce_motion, b.kept_under_reduce_motion,
            "{label}/{}",
            a.id
        );
        assert_eq!(a.uses_clock, b.uses_clock, "{label}/{}", a.id);
        assert_eq!(a.uses_rain, b.uses_rain, "{label}/{}", a.id);
        assert_eq!(a.reads_screen, b.reads_screen, "{label}/{}", a.id);
        assert_eq!(a.wgsl_source, b.wgsl_source, "{label}/{}", a.id);
        assert_eq!(
            a.compiled().cache_key,
            b.compiled().cache_key,
            "{label}/{}",
            a.id
        );
        assert_eq!(a.compiled().cost, b.compiled().cost, "{label}/{}", a.id);
        assert_eq!(a.compiled().spirv, b.compiled().spirv, "{label}/{}", a.id);
        assert_eq!(
            a.compiled().glsl_es,
            b.compiled().glsl_es,
            "{label}/{}",
            a.id
        );
    }
}

fn assert_prepared_assets_equivalent(
    label: &str,
    a_list: &[PreparedBundleAsset],
    b_list: &[PreparedBundleAsset],
    expected_b_theme_name: &str,
) {
    assert_eq!(a_list.len(), b_list.len(), "{label}: asset count");
    for (a, b) in a_list.iter().zip(b_list) {
        assert_eq!(a.id, b.id, "{label}");
        assert_eq!(
            b.resource_id,
            derive_bundle_resource_id(expected_b_theme_name, &b.id),
            "{label}/{}: resource_id derivation",
            b.id
        );
        assert_eq!(a.kind, b.kind, "{label}/{}", a.id);
        assert_eq!(a.bytes_len, b.bytes_len, "{label}/{}", a.id);
        assert_eq!(a.decoded_rgba, b.decoded_rgba, "{label}/{}", a.id);
        assert_eq!(a.text, b.text, "{label}/{}", a.id);
    }
}

fn assert_decorations_equal(
    label: &str,
    a: &[crate::sandbox::EmittedDecoration],
    b: &[crate::sandbox::EmittedDecoration],
) {
    assert_eq!(a.len(), b.len(), "{label}: decoration count");
    for (idx, (left, right)) in a.iter().zip(b).enumerate() {
        assert_eq!(
            (left.layer, left.parent_id, left.chrome_slot, &left.node),
            (right.layer, right.parent_id, right.chrome_slot, &right.node),
            "{label}: decoration {idx}"
        );
    }
}

/// Normalizes per-theme derived `ShaderId`s and `ResourceId`s on emitted decorations so a renamed
/// theme's decorations can be compared directly against its original name.
fn normalize_decoration_for_rename(
    dec: &crate::sandbox::EmittedDecoration,
    from_name: &str,
    to_name: &str,
    material_ids: &[String],
    asset_ids: &[String],
) -> crate::sandbox::EmittedDecoration {
    let mut normalized = dec.clone();
    match &mut normalized.node.kind {
        NodeKind::MaterialPass { shader_id, .. } => {
            for mat_id in material_ids {
                if *shader_id == derive_bundle_shader_id(from_name, mat_id) {
                    *shader_id = derive_bundle_shader_id(to_name, mat_id);
                    break;
                }
            }
        }
        NodeKind::Image { resource_id, .. } => {
            for asset_id in asset_ids {
                if *resource_id == derive_bundle_resource_id(from_name, asset_id) {
                    *resource_id = derive_bundle_resource_id(to_name, asset_id);
                    break;
                }
            }
        }
        _ => {}
    }
    normalized
}

/// 27-Theme Random-Name Invariance Proof: renaming Original and every one of the 26 bundled
/// shipped themes to a deterministic unknown slug (`cobalt-invariance-00`..`26`) produces
/// identical `ThemeBundleLoader::prepare` results, identical compiled shader costs/uniforms,
/// identical derived permissions, identical normal + high-contrast readability, and identical
/// 1-step `WorldVm` outputs.
#[test]
fn all_27_shipped_themes_are_invariant_under_random_names() {
    let worker = worker();
    let mut probe = cpu(refresh_budget_us(144));
    assert_eq!(SHIPPED[0].name, ORIGINAL_NAME);
    let bundled_names = bundled_shipped_names();
    assert_eq!(SHIPPED.len(), bundled_names.len() + 1);

    // 1. Original renamed to `cobalt-invariance-00`.
    let orig_slug = "cobalt-invariance-00";
    assert!(named(orig_slug).is_none());
    let orig_prep = prepare_shipped_bundle(ORIGINAL_NAME, &worker, &mut probe).unwrap();
    let mut orig_renamed = named(ORIGINAL_NAME).unwrap();
    orig_renamed.name = orig_slug.to_owned();
    let orig_renamed_prep = ThemeBundleLoader::prepare(
        orig_renamed,
        WasmTrustContext::BuiltInTheme,
        &InMemoryAssetSource::new(),
        &worker,
        &mut probe,
    )
    .unwrap();
    assert!(orig_renamed_prep.materials.is_empty() && orig_renamed_prep.assets.is_empty());
    assert!(orig_renamed_prep.world_module.is_none() && orig_renamed_prep.module.is_none());
    assert_eq!(
        orig_renamed_prep.theme.required_built_in_permissions(),
        orig_prep.theme.required_built_in_permissions()
    );
    assert_readability_equivalent(
        "original normal",
        &orig_prep.readability_normal,
        &orig_renamed_prep.readability_normal,
    );
    assert_readability_equivalent(
        "original high_contrast",
        &orig_prep.readability_high_contrast,
        &orig_renamed_prep.readability_high_contrast,
    );

    // 2. All 26 bundled shipped themes renamed to `cobalt-invariance-01`..`26`.
    let expected_wasm_themes = bundled_names
        .iter()
        .filter(|&&name| {
            named(name)
                .and_then(|theme| theme.bundle)
                .is_some_and(|bundle| bundle.wasm.is_some())
        })
        .count();
    assert!(
        expected_wasm_themes > 0,
        "expected shipped bundled themes carrying WASM modules"
    );
    let mut stepped_worlds = 0usize;
    let mut verified_image_decorations = 0usize;
    for (index, &orig_name) in bundled_names.iter().enumerate() {
        let slug = format!("cobalt-invariance-{:02}", index + 1);
        assert!(named(&slug).is_none(), "{slug} must not exist in SHIPPED");

        let orig_prep = prepare_shipped_bundle(orig_name, &worker, &mut probe)
            .unwrap_or_else(|error| panic!("{orig_name}: {error:#}"));
        let mut renamed_theme = named(orig_name).unwrap();
        renamed_theme.name = slug.clone();
        let source = shipped_bundle_source(orig_name).expect("bundled theme ships files");
        let renamed_prep = ThemeBundleLoader::prepare(
            renamed_theme,
            WasmTrustContext::BuiltInTheme,
            &source,
            &worker,
            &mut probe,
        )
        .unwrap_or_else(|error| panic!("{orig_name} -> {slug}: {error:#}"));

        assert_eq!(renamed_prep.theme.name, slug);
        assert_eq!(renamed_prep.trust, orig_prep.trust);
        assert_eq!(
            renamed_prep.theme.required_built_in_permissions(),
            orig_prep.theme.required_built_in_permissions(),
            "{orig_name} -> {slug}: derived permissions must be name-invariant"
        );
        assert_eq!(
            renamed_prep.total_asset_bytes, orig_prep.total_asset_bytes,
            "{orig_name} -> {slug}"
        );
        assert_prepared_assets_equivalent(
            &format!("{orig_name} -> {slug}"),
            &orig_prep.assets,
            &renamed_prep.assets,
            &slug,
        );
        assert_prepared_materials_equivalent(
            &format!("{orig_name} -> {slug}"),
            &orig_prep.materials,
            &renamed_prep.materials,
            &slug,
        );
        assert_readability_equivalent(
            &format!("{orig_name} -> {slug} normal"),
            &orig_prep.readability_normal,
            &renamed_prep.readability_normal,
        );
        assert_readability_equivalent(
            &format!("{orig_name} -> {slug} high_contrast"),
            &orig_prep.readability_high_contrast,
            &renamed_prep.readability_high_contrast,
        );
        assert!(orig_prep.module.is_none() && renamed_prep.module.is_none());
        assert_eq!(
            orig_prep.world_module.is_some(),
            renamed_prep.world_module.is_some(),
            "{orig_name} -> {slug}"
        );

        if let (Some(orig_world), Some(renamed_world)) =
            (orig_prep.world_module, renamed_prep.world_module)
        {
            stepped_worlds += 1;
            let mat_ids: Vec<String> = orig_prep.materials.iter().map(|m| m.id.clone()).collect();
            let asset_ids: Vec<String> = orig_prep.assets.iter().map(|a| a.id.clone()).collect();
            let orig_step = step_world_once(&orig_prep.theme, orig_world);
            let renamed_step = step_world_once(&renamed_prep.theme, renamed_world);

            assert_eq!(
                orig_step.wake_state, renamed_step.wake_state,
                "{orig_name} -> {slug}: wake_state"
            );
            assert_eq!(
                orig_step.voices, renamed_step.voices,
                "{orig_name} -> {slug}: synth voices"
            );
            assert_eq!(
                orig_step.data_textures, renamed_step.data_textures,
                "{orig_name} -> {slug}: data_textures"
            );
            assert_eq!(
                orig_step.lattices, renamed_step.lattices,
                "{orig_name} -> {slug}: eval_window_lattice"
            );

            verified_image_decorations += orig_step
                .decorations
                .iter()
                .filter(|d| matches!(d.node.kind, NodeKind::Image { .. }))
                .count();
            let renamed_norm: Vec<_> = renamed_step
                .decorations
                .iter()
                .map(|d| normalize_decoration_for_rename(d, &slug, orig_name, &mat_ids, &asset_ids))
                .collect();
            assert_decorations_equal(
                &format!("{orig_name} -> {slug}"),
                &orig_step.decorations,
                &renamed_norm,
            );
        }
    }
    assert_eq!(
        stepped_worlds, expected_wasm_themes,
        "expected every WASM-carrying bundled theme to be stepped"
    );
    assert!(
        verified_image_decorations >= 3,
        "expected host_asset_id image decorations (e.g. Vitrail rosette seals) to match strictly across renames (got {verified_image_decorations})"
    );
}

/// Rule 3 External-Permission & Budget Parity Proof: prepares and steps ALL 26 bundled shipped
/// themes under BOTH `WasmTrustContext::BuiltInTheme` AND `WasmTrustContext::ExternalRepository`
/// (`STRICT_UNTRUSTED` budgets + `WasmOriginPolicy::PrecompiledWithApproval` digest + the theme's
/// own derived permissions granted), proving zero budget or technical capability exemptions and
/// bit-for-bit identical derived permissions, compiled shaders, readability, and 1-step `WorldVm`
/// outputs.
#[test]
fn all_26_bundled_shipped_themes_have_external_repository_parity() {
    use seeddesk_appearance::appearance::theme::AssetDecodeBudgets;
    use seeddesk_theme_wasm::shipped_theme_wasm;

    let worker = worker();
    let mut probe = cpu(refresh_budget_us(144));
    let bundled_names = bundled_shipped_names();
    assert_eq!(bundled_names.len(), SHIPPED.len() - 1);
    let expected_wasm_themes = bundled_names
        .iter()
        .filter(|&&name| {
            named(name)
                .and_then(|theme| theme.bundle)
                .is_some_and(|bundle| bundle.wasm.is_some())
        })
        .count();
    assert!(
        expected_wasm_themes > 0,
        "expected shipped bundled themes carrying WASM modules"
    );

    let mut stepped_worlds = 0usize;
    for &name in &bundled_names {
        let builtin_theme = named(name).unwrap();
        let builtin_source = shipped_bundle_source(name).expect("bundled theme ships files");
        let builtin_prep = ThemeBundleLoader::prepare(
            builtin_theme.clone(),
            WasmTrustContext::BuiltInTheme,
            &builtin_source,
            &worker,
            &mut probe,
        )
        .unwrap_or_else(|error| panic!("{name} built-in prepare failed: {error:#}"));

        let mut ext_theme = builtin_theme.clone();
        let ext_trust = if let Some(wasm) = ext_theme
            .bundle
            .as_mut()
            .and_then(|bundle| bundle.wasm.as_mut())
        {
            let compiled = shipped_theme_wasm(name).unwrap_or_else(|| {
                panic!("{name}: expected compiled WASM from seeddesk-theme-wasm")
            });
            assert!(
                compiled.bytes.len() as u64 <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes,
                "{name}.wasm ({} bytes) must fit STRICT_UNTRUSTED without any budget exemption",
                compiled.bytes.len()
            );
            wasm.sha256 = compiled.sha256.to_owned();
            wasm.origin = WasmOriginPolicy::PrecompiledWithApproval {
                artifact_sha256: compiled.sha256.to_owned(),
                source_url: format!("https://example.invalid/themes/{name}.git"),
            };
            // Verify unapproved external trust is strictly refused before granting exact digest.
            let unapproved = WasmTrustContext::ExternalRepository {
                approved_module: None,
                sighted: true,
            };
            assert!(
                wasm.origin
                    .check_allowed(unapproved, compiled.sha256)
                    .is_err(),
                "{name}: unapproved external PrecompiledWithApproval must be refused"
            );
            WasmTrustContext::ExternalRepository {
                approved_module: ModuleDigest::parse(compiled.sha256),
                sighted: true,
            }
        } else {
            WasmTrustContext::ExternalRepository {
                approved_module: None,
                sighted: true,
            }
        };

        assert_eq!(
            budgets_for_trust(ext_trust),
            AssetDecodeBudgets::STRICT_UNTRUSTED,
            "{name}: external trust must enforce STRICT_UNTRUSTED"
        );
        assert_eq!(
            ext_theme.required_built_in_permissions(),
            builtin_theme.required_built_in_permissions(),
            "{name}: derived permissions must match between built-in and external"
        );

        let ext_prep = ThemeBundleLoader::prepare(
            ext_theme,
            ext_trust,
            &builtin_source,
            &worker,
            &mut probe,
        )
        .unwrap_or_else(|error| {
            panic!("{name} external STRICT_UNTRUSTED + PrecompiledWithApproval prepare failed: {error:#}")
        });

        assert_eq!(builtin_prep.trust, WasmTrustContext::BuiltInTheme);
        assert_eq!(ext_prep.trust, ext_trust);
        assert_eq!(
            builtin_prep.total_asset_bytes, ext_prep.total_asset_bytes,
            "{name}: total_asset_bytes"
        );
        assert!(
            ext_prep.total_asset_bytes
                <= AssetDecodeBudgets::STRICT_UNTRUSTED.max_bundle_total_bytes,
            "{name}: total asset bytes must fit STRICT_UNTRUSTED"
        );
        assert_prepared_assets_equivalent(
            &format!("{name} built-in vs external"),
            &builtin_prep.assets,
            &ext_prep.assets,
            name,
        );
        assert_prepared_materials_equivalent(
            &format!("{name} built-in vs external"),
            &builtin_prep.materials,
            &ext_prep.materials,
            name,
        );
        assert_readability_equivalent(
            &format!("{name} built-in vs external normal"),
            &builtin_prep.readability_normal,
            &ext_prep.readability_normal,
        );
        assert_readability_equivalent(
            &format!("{name} built-in vs external high_contrast"),
            &builtin_prep.readability_high_contrast,
            &ext_prep.readability_high_contrast,
        );
        assert_eq!(
            builtin_prep.allowed_module_layers(),
            ext_prep.allowed_module_layers(),
            "{name}: allowed_module_layers"
        );
        assert!(builtin_prep.module.is_none() && ext_prep.module.is_none());
        assert_eq!(
            builtin_prep.world_module.is_some(),
            ext_prep.world_module.is_some(),
            "{name}: world_module presence"
        );

        if let (Some(builtin_world), Some(ext_world)) =
            (builtin_prep.world_module, ext_prep.world_module)
        {
            stepped_worlds += 1;
            assert_eq!(
                builtin_world.bends_windows(),
                ext_world.bends_windows(),
                "{name}: bends_windows"
            );
            let builtin_step = step_world_once(&builtin_prep.theme, builtin_world);
            let ext_step = step_world_once(&ext_prep.theme, ext_world);
            assert_decorations_equal(
                &format!("{name} built-in vs external"),
                &builtin_step.decorations,
                &ext_step.decorations,
            );
            assert_eq!(
                builtin_step.wake_state, ext_step.wake_state,
                "{name}: wake_state"
            );
            assert_eq!(builtin_step.voices, ext_step.voices, "{name}: synth voices");
            assert_eq!(
                builtin_step.data_textures, ext_step.data_textures,
                "{name}: data_textures"
            );
            assert_eq!(
                builtin_step.lattices, ext_step.lattices,
                "{name}: eval_window_lattice"
            );
        }
    }
    assert_eq!(
        stepped_worlds, expected_wasm_themes,
        "expected every WASM-carrying bundled theme to be parity-checked"
    );
}

struct TempDropinDir(std::path::PathBuf);

impl TempDropinDir {
    fn new(label: &str) -> Self {
        use std::sync::atomic::AtomicU64;
        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "seeddesk-render-{label}-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, rel: &str, bytes: &[u8]) {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt private test temp directory written before any reader opens it
        std::fs::write(&path, bytes).unwrap();
    }
}

impl Drop for TempDropinDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Proves a themes directory containing ONLY `original.json` (zero other themes) is discovered,
/// validated, prepared via `ThemeBundleLoader`, switched atomically, and rendered cleanly.
#[test]
fn original_only_themes_dir_discovers_prepares_and_renders_cleanly() {
    use seeddesk_appearance::appearance::theme::shipped_discovery::scan_themes_dir;

    let temp = TempDropinDir::new("original-only");
    let themes_dir = temp.0.join("themes");
    temp.write("themes/original.json", SHIPPED[0].file.as_bytes());

    let discovered = scan_themes_dir(&themes_dir).expect("Original-only dir scans cleanly");
    assert_eq!(discovered.themes.len(), 1);
    assert_eq!(discovered.themes[0].name, ORIGINAL_NAME);
    assert!(discovered.bundle_files.is_empty());

    let theme = Theme::parse(&discovered.themes[0].text).expect("Original parses");
    assert_eq!(theme.validate(), Ok(()));
    assert!(theme.bundle.is_none());

    let worker = worker();
    let budget = refresh_budget_us(144);
    let mut probe = cpu(budget);
    let prepared = ThemeBundleLoader::prepare(
        theme,
        WasmTrustContext::BuiltInTheme,
        &InMemoryAssetSource::new(),
        &worker,
        &mut probe,
    )
    .expect("Original prepares cleanly");
    assert!(prepared.materials.is_empty() && prepared.assets.is_empty());
    assert!(prepared.world_module.is_none() && prepared.module.is_none());
    assert!(prepared.readability_normal.reads() && prepared.readability_high_contrast.reads());

    let mut renderer = cpu(budget);
    let switcher = go_live(prepared, &mut renderer);
    assert_eq!(switcher.active_theme_name(), Some(ORIGINAL_NAME));
    let scene = theme_scene(ORIGINAL_NAME, false);
    let frame = renderer
        .render_scene(&scene, &frame_context(144, 0), VIEWPORT)
        .unwrap();
    assert!(!frame.pixels.is_empty());
    assert!(!frame.has_active_animations);
    assert_structured_timings(&frame);
}

/// Rule 2 Unknown-Dir Drop-In Proof: drops a brand-new synthetic theme directory
/// `cobalt-dropin/{theme.json, materials/bg.wgsl, wasm-src/lib.rs}` (a name appearing nowhere in
/// Rust source) beside `original.json` in a temp dir and proves BOTH `seeddesk-appearance`'s
/// build-script scanner AND `seeddesk-theme-wasm`'s compiler discover it, compile its WASM,
/// validate its manifest & WGSL shader, prepare its bundle via `ThemeBundleLoader`, run its
/// `WorldVm`, and render a distinct frame with zero Rust edits or manual registration.
#[test]
fn rule2_unknown_dir_dropin_discovers_compiles_prepares_and_renders() {
    use seeddesk_appearance::appearance::theme::shipped_discovery::scan_themes_dir;
    use seeddesk_theme_wasm::{read_interface, ThemeWasmCompiler, HOST_MODULE};

    seeddesk_test_seal::seal_test!(rust_toolchain);
    let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
        "rule2 cobalt-dropin end-to-end",
        std::time::Duration::from_secs(120),
    );

    const DROPIN_NAME: &str = "cobalt-dropin";
    assert!(
        named(DROPIN_NAME).is_none(),
        "{DROPIN_NAME} must not be registered anywhere in SHIPPED"
    );
    assert!(
        shipped_bundle_source(DROPIN_NAME).is_none(),
        "{DROPIN_NAME} must have no pre-registered bundle source"
    );

    let temp = TempDropinDir::new("cobalt-dropin");
    let themes_dir = temp.0.join("themes");
    temp.write("themes/original.json", SHIPPED[0].file.as_bytes());

    let bg_wgsl = format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n    let _uv = v.uv;\n    return clamp(mp.params[0], vec4<f32>(0.0), vec4<f32>(1.0));\n}}\n",
        crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
    );
    let bg_sha = bundle_file_sha256(bg_wgsl.as_bytes());

    let mut manifest: serde_json::Value =
        serde_json::from_str(SHIPPED[0].file).expect("Original JSON");
    manifest["name"] = DROPIN_NAME.into();
    manifest["label"] = "Cobalt Drop-In".into();
    manifest["bundle"] = serde_json::json!({
        "bundle_schema": BUNDLE_SCHEMA,
        "assets": [],
        "materials": [{
            "id": "cobalt-bg",
            "role": "living_background",
            "wgsl_path": "materials/bg.wgsl",
            "sha256": bg_sha,
            "quality_cost": 2,
            "kept_under_reduce_motion": true,
            "uniforms": [0.06, 0.11, 0.19, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        }],
        "wasm": {
            "path": "wasm/cobalt-dropin.wasm",
            "sha256": "",
            "max_fuel_per_frame": 500_000,
            "max_memory_bytes": 4 * seeddesk_appearance::appearance::theme::bundle::WASM_PAGE_BYTES,
            "origin": { "kind": "built_in" },
            "allowed_layers": ["background"],
        }
    });

    let wasm_src = r#"#![no_std]
use seeddesk_theme_sdk::{
    emit_material_pass, emit_sdf_box, material_id, DecorationLayer, Rect,
};

fn step() {}

fn render(_output_id: u32) {
    if let Some(shader) = material_id(0) {
        let _ = emit_material_pass(
            DecorationLayer::Background,
            shader,
            Rect::new(0.0, 0.0, 256.0, 128.0),
            [0.06, 0.11, 0.19, 1.0],
            None,
        );
    }
    let _ = emit_sdf_box(
        DecorationLayer::Background,
        Rect::new(24.0, 24.0, 80.0, 48.0),
        6.0,
        [0.14, 0.42, 0.88, 1.0],
    );
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
seeddesk_theme_sdk::trap_on_panic!();
"#;

    temp.write(
        &format!("themes/{DROPIN_NAME}/theme.json"),
        manifest.to_string().as_bytes(),
    );
    temp.write(
        &format!("themes/{DROPIN_NAME}/materials/bg.wgsl"),
        bg_wgsl.as_bytes(),
    );
    temp.write(
        &format!("themes/{DROPIN_NAME}/wasm-src/lib.rs"),
        wasm_src.as_bytes(),
    );

    // 1. `seeddesk-appearance`'s shared build-script scanner discovers Original + cobalt-dropin
    //    and auto-collects `materials/bg.wgsl` while skipping `wasm-src/`.
    let discovered = scan_themes_dir(&themes_dir).expect("drop-in dir scans cleanly");
    let discovered_names: Vec<&str> = discovered.themes.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(discovered_names, [ORIGINAL_NAME, DROPIN_NAME]);
    let sidecars = discovered
        .bundle_files
        .get(DROPIN_NAME)
        .expect("cobalt-dropin sidecar files discovered");
    assert_eq!(
        sidecars.keys().map(String::as_str).collect::<Vec<_>>(),
        ["materials/bg.wgsl"]
    );

    // 2. `seeddesk-theme-wasm` compiles `cobalt-dropin/wasm-src/lib.rs` against SDK + kit.
    let crates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let rustc = seeddesk_test_seal::rust_toolchain()
        .directory
        .join("bin/rustc");
    let out_wasm = temp.0.join("built/cobalt-dropin.wasm");
    let compiled_wasm = ThemeWasmCompiler::new(rustc)
        .compile(
            &themes_dir.join(format!("{DROPIN_NAME}/wasm-src/lib.rs")),
            &crates_dir.join("seeddesk-theme-sdk"),
            &crates_dir.join("seeddesk-theme-kit"),
            &out_wasm,
        )
        .unwrap_or_else(|error| panic!("drop-in WASM compile failed: {error}"));
    assert!(
        compiled_wasm.warnings.is_empty(),
        "{:?}",
        compiled_wasm.warnings
    );
    let iface = read_interface(&compiled_wasm.bytes).expect("valid WASM binary");
    assert!(iface.imports.iter().all(|(m, _)| m == HOST_MODULE));
    assert!(iface.exports.iter().any(|e| e == "world_step"));
    assert!(iface.exports.iter().any(|e| e == "world_render_output"));

    // 3. Parse + validate discovered manifest and assemble in-memory bundle source.
    let theme = Theme::parse(&discovered.themes[1].text).expect("drop-in manifest parses");
    assert_eq!(theme.name, DROPIN_NAME);
    assert_eq!(theme.validate(), Ok(()));
    let wasm_path = theme
        .bundle
        .as_ref()
        .and_then(|b| b.wasm.as_ref())
        .expect("bundle.wasm present")
        .path
        .clone();
    let mut source = InMemoryAssetSource::new();
    for (rel_path, bytes) in sidecars {
        source.insert(rel_path.clone(), bytes.clone());
    }
    source.insert(wasm_path, compiled_wasm.bytes);

    // 4. Prepare via `ThemeBundleLoader` (validates WGSL, readability normal + high contrast,
    //    and eagerly compiles the World-VM WASM module).
    let worker = worker();
    let budget = refresh_budget_us(144);
    let mut probe = cpu(budget);
    let prepared = ThemeBundleLoader::prepare(
        theme.clone(),
        WasmTrustContext::BuiltInTheme,
        &source,
        &worker,
        &mut probe,
    )
    .expect("cobalt-dropin bundle prepares cleanly");
    assert_eq!(prepared.materials.len(), 1);
    assert_eq!(
        prepared.materials[0].shader_id,
        derive_bundle_shader_id(DROPIN_NAME, "cobalt-bg")
    );
    assert!(prepared.readability_normal.reads() && prepared.readability_high_contrast.reads());
    let world_factory = prepared
        .world_module
        .clone()
        .expect("cobalt-dropin WorldVmFactory prepared");

    // 5. Step the drop-in WorldVm and verify it emits its MaterialPass + cobalt SdfBox.
    let step = step_world_once(&theme, world_factory);
    assert_eq!(step.decorations.len(), 2);
    assert!(matches!(
        step.decorations[0].node.kind,
        NodeKind::MaterialPass { shader_id, .. }
            if shader_id == derive_bundle_shader_id(DROPIN_NAME, "cobalt-bg")
    ));
    assert!(matches!(
        step.decorations[1].node.kind,
        NodeKind::SdfBox { .. }
    ));

    // 6. Commit atomically to `SceneRenderer` and render a frame carrying the drop-in nodes.
    let mut renderer = cpu(budget);
    let switcher = go_live(prepared, &mut renderer);
    assert_eq!(switcher.active_theme_name(), Some(DROPIN_NAME));

    let mut tree = SceneTree::new(SceneId(0x5eed_c0b4));
    let mut children = Vec::with_capacity(step.decorations.len());
    for dec in &step.decorations {
        tree.upsert_node(dec.node.clone()).unwrap();
        children.push(dec.node.id);
    }
    tree.upsert_node(SceneNode::new(ROOT, group(Transform3D::IDENTITY, children)))
        .unwrap();
    tree.set_root(Some(ROOT)).unwrap();

    let ctx = frame_context(144, 0);
    let rendered = renderer.render_scene(&tree, &ctx, VIEWPORT).unwrap();
    let plain_rendered = cpu(budget)
        .render_scene(&theme_scene(ORIGINAL_NAME, false), &ctx, VIEWPORT)
        .unwrap();
    assert_ne!(
        rendered.pixels, plain_rendered.pixels,
        "cobalt-dropin bundle must render distinct pixels"
    );
    // Outside the SdfBox, the drop-in WGSL living_background material paints dark cobalt.
    let bg_idx = ((100 * VIEWPORT[0] + 200) * 4) as usize;
    let bg_px = &rendered.pixels[bg_idx..bg_idx + 4];
    assert!(
        u16::from(bg_px[2]) > u16::from(bg_px[0]) * 2,
        "expected cobalt living_background material pixel at (200, 100), got {bg_px:?}"
    );
    // Inside the emitted cobalt SdfBox (24..104, 24..72), blue channel dominates red.
    let idx = ((40 * VIEWPORT[0] + 50) * 4) as usize;
    let px = &rendered.pixels[idx..idx + 4];
    assert!(
        px[2] > 180 && u16::from(px[2]) > u16::from(px[0]) * 3,
        "expected bright cobalt pixel inside drop-in SdfBox, got {px:?}"
    );
}
