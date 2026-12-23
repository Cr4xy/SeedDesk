//! Built-in effect shaders, cross-tier parity over shipped `WindowEffect` WGSL materials, and
//! their builders.

use super::*;

#[test]
fn every_built_in_effect_validates_and_compiles_to_spirv_and_glsl_es_300() {
    for effect in BuiltinEffect::ALL {
        let compiled =
            compile(effect, None).unwrap_or_else(|error| panic!("{}: {error:#}", effect.name()));
        assert_eq!(compiled.spirv[0], 0x0723_0203, "{}", effect.name());
        let stages: Vec<_> = compiled
            .glsl_es
            .iter()
            .map(|entry| (entry.name.as_str(), entry.gl_shader_kind))
            .collect();
        assert_eq!(
            stages,
            [
                (effect.vertex_entry(), glow::VERTEX_SHADER),
                (effect.fragment_entry(), glow::FRAGMENT_SHADER)
            ],
            "{}",
            effect.name()
        );
        for entry in &compiled.glsl_es {
            assert!(
                entry.source.starts_with("#version 300 es"),
                "{}",
                effect.name()
            );
        }
    }
}

use std::collections::BTreeMap;

use seeddesk_appearance::appearance::theme::{named, BundleMaterialRole};
use seeddesk_appearance::appearance::window_deform::Lattice;
use seeddesk_scene::{
    ColorRgba, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree, ShaderId,
    SurfaceId, TileCacheHint, Transform3D,
};

use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::pass3d::shaders::MATERIAL_PASS_PRELUDE_WGSL;
use crate::quality::AccessibilityOverrides;
use crate::test_support::{
    external_surface_node, held_background_renderer, renderer_on, scene_of, TIERS,
};
use crate::theme_bundle::{
    derive_bundle_shader_id, shipped_bundle_source, BundleAssetSource, MAX_MATERIAL_WGSL_BYTES,
};
use crate::wgsl::{ShaderPolicy, ShaderQualityClass};
use crate::RenderTier;

fn pattern(width: u32, height: u32, translucent: bool) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            rgba.extend_from_slice(&[
                ((x * 37 + y * 11) % 256) as u8,
                ((x * 7 + y * 53 + 40) % 256) as u8,
                ((x * x + y * 3 + 90) % 256) as u8,
                if translucent {
                    (128 + (x * 13 + y * 29) % 128) as u8
                } else {
                    255
                },
            ]);
        }
    }
    rgba
}

const PATTERN: SurfaceId = SurfaceId(41);
const WINDOW: SurfaceId = SurfaceId(42);

#[track_caller]
fn scene(nodes: Vec<NodeKind>) -> SceneTree {
    let children = nodes
        .into_iter()
        .enumerate()
        .map(|(index, kind)| SceneNode::new(NodeId(10 + index as u64), kind))
        .collect();
    scene_of(0x0E1F_0001, 1, children)
}

fn backdrop(width: u32, height: u32) -> NodeKind {
    let rect = RectF::new(0.0, 0.0, width as f32, height as f32);
    external_surface_node(1, PATTERN, rect, rect, 1.0).kind
}

#[track_caller]
fn renderer(tier: RenderTier, overrides: AccessibilityOverrides) -> SceneRenderer {
    renderer_on(
        tier,
        SceneRendererConfig {
            accessibility: overrides,
            // These tests compare whole frames: pipelines build on first use.
            pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
            ..SceneRendererConfig::default()
        },
    )
}

#[track_caller]
fn cpu(overrides: AccessibilityOverrides) -> SceneRenderer {
    renderer(RenderTier::Cpu, overrides)
}

fn draw(
    renderer: &mut SceneRenderer,
    nodes: Vec<NodeKind>,
    viewport: [u32; 2],
    seconds: f64,
    progress: f32,
) -> Vec<u8> {
    draw_at_ns(renderer, nodes, viewport, (seconds * 1e9) as u64, progress)
}

/// What a frame `seconds` in with the window [`WINDOW`] standing at `frame`, `progress` through
/// its transition, is evaluated with.
fn window_context(frame: RectF, seconds: f64, progress: f32) -> FrameEvalContext {
    let mut ctx = FrameEvalContext {
        present_time_ns: (seconds * 1e9) as u64,
        ..FrameEvalContext::default()
    };
    ctx.transition_progress.insert(WINDOW.0, progress);
    ctx.transition_frames.insert(WINDOW.0, frame);
    ctx
}

/// [`draw`] for a window at `frame` drawn through an effect of its own.
fn draw_window(
    renderer: &mut SceneRenderer,
    node: &NodeKind,
    frame: RectF,
    viewport: [u32; 2],
    seconds: f64,
    progress: f32,
) -> Vec<u8> {
    // Registers the window's surface; the frame it draws is not looked at.
    let _ = draw(renderer, Vec::new(), viewport, seconds, progress);
    renderer.invalidate_frame();
    renderer
        .render_scene(
            &scene(vec![node.clone()]),
            &window_context(frame, seconds, progress),
            viewport,
        )
        .unwrap()
        .pixels
}

fn draw_at_ns(
    renderer: &mut SceneRenderer,
    nodes: Vec<NodeKind>,
    viewport: [u32; 2],
    present_time_ns: u64,
    progress: f32,
) -> Vec<u8> {
    let [width, height] = viewport;
    renderer
        .register_external_surface(
            PATTERN,
            width,
            height,
            pattern(width, height, false),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
    renderer
        .register_external_surface(
            WINDOW,
            40,
            30,
            pattern(40, 30, true),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
    let mut ctx = FrameEvalContext {
        present_time_ns,
        ..FrameEvalContext::default()
    };
    ctx.transition_progress.insert(WINDOW.0, progress);
    renderer.invalidate_frame();
    renderer
        .render_scene(&scene(nodes), &ctx, viewport)
        .unwrap()
        .pixels
}

fn largest_difference(a: &[u8], b: &[u8], width: u32) -> (u8, usize, usize) {
    assert_eq!(a.len(), b.len());
    let mut worst = (0, 0, 0);
    for (index, (x, y)) in a.iter().zip(b).enumerate() {
        let difference = x.abs_diff(*y);
        if difference > worst.0 {
            let pixel = index / 4;
            worst = (difference, pixel % width as usize, pixel / width as usize);
        }
    }
    worst
}

/// Shipped themes' still ScreenPost WGSL overlays.
const SHIPPED_SCREEN_POSTS: [(&str, &str); 3] = [
    ("kintsugi", "kintsugi-vignette"),
    ("sci-fi", "scifi-scanlines"),
    ("vitrail", "vitrail-cathedral"),
];

/// Shipped themes' LivingBackground WGSL shaders.
const SHIPPED_LIVING_BACKGROUNDS: [(&str, &str); 7] = [
    ("afterglow", "afterglow-lagoon"),
    ("concertina", "concertina-lagoon"),
    ("conversation-pit", "pit-lava"),
    ("kintsugi", "kintsugi-veins"),
    ("paper", "paper-desk-light"),
    ("sci-fi", "scifi-starfield"),
    ("vitrail", "vitrail-stained-glass"),
];

fn register_shipped_material(
    renderer: &mut SceneRenderer,
    theme_name: &str,
    material_id: &str,
) -> (
    ShaderId,
    seeddesk_appearance::appearance::theme::BundleMaterial,
    crate::wgsl::CompiledShader,
) {
    let theme = named(theme_name).unwrap();
    let bundle = theme.bundle.as_ref().unwrap();
    let material = bundle
        .materials
        .iter()
        .find(|m| m.id == material_id)
        .unwrap()
        .clone();
    let source = shipped_bundle_source(theme_name).unwrap();
    let bytes = source
        .read_asset(&material.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
        .unwrap();
    let wgsl = String::from_utf8(bytes).unwrap();
    let shader_id = derive_bundle_shader_id(theme_name, material_id);
    let compiled = renderer
        .register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
        .unwrap_or_else(|error| panic!("{theme_name}/{material_id}: {error:#}"));
    let is_living_bg = material.role == BundleMaterialRole::LivingBackground;
    let is_screen_post = material.role == BundleMaterialRole::ScreenPost;
    let clock_allowed = material.uses_clock
        || (is_living_bg && material.uses_rain)
        || material.role == BundleMaterialRole::PingPongSim;
    renderer.set_material_living_background_role(
        shader_id,
        is_living_bg,
        is_living_bg && !material.uses_clock && material.uses_rain,
    );
    renderer.set_material_screen_post_role(shader_id, is_screen_post);
    renderer.set_material_clock_allowed(shader_id, clock_allowed);
    (shader_id, material, compiled)
}

#[test]
fn every_shipped_screen_post_wgsl_matches_on_all_tiers_within_two_levels() {
    let viewport = [48, 32];
    let seconds = 0.7;
    let mut cpu_renderer = cpu(AccessibilityOverrides::default());
    let mut vulkan = renderer(RenderTier::Vulkan, AccessibilityOverrides::default());
    let mut gles = renderer(RenderTier::Gles3, AccessibilityOverrides::default());

    for (theme_name, material_id) in SHIPPED_SCREEN_POSTS {
        let (shader_id, material, compiled) =
            register_shipped_material(&mut cpu_renderer, theme_name, material_id);
        assert!(
            compiled.cost.quality_tier <= ShaderQualityClass::High,
            "{material_id} exceeds High quality tier: {:?}",
            compiled.cost
        );
        assert!(
            !cpu_renderer
                .material_shaders()
                .get(shader_id)
                .unwrap()
                .uses_time,
            "{material_id} must stay idle (no mp.time read)"
        );
        assert!(!material.reads_screen, "{material_id} is a pure overlay");
        register_shipped_material(&mut vulkan, theme_name, material_id);
        register_shipped_material(&mut gles, theme_name, material_id);

        let pass = NodeKind::MaterialPass {
            bounds: RectF::new(0.0, 0.0, 48.0, 32.0),
            shader_id,
            uniforms: material.uniforms,
            inputs: Vec::new(),
            ping_pong_id: None,
            quality_cost: material.quality_cost,
        };
        let nodes = vec![backdrop(48, 32), pass];
        let drawn_cpu = draw(&mut cpu_renderer, nodes.clone(), viewport, seconds, 1.0);
        let drawn_vk = draw(&mut vulkan, nodes.clone(), viewport, seconds, 1.0);
        let drawn_gl = draw(&mut gles, nodes, viewport, seconds, 1.0);

        let (vk_diff, vx, vy) = largest_difference(&drawn_vk, &drawn_cpu, 48);
        assert!(
            vk_diff <= 2,
            "{material_id} Vulkan vs CPU differs by {vk_diff} at {vx},{vy}"
        );
        let (gl_diff, gx, gy) = largest_difference(&drawn_gl, &drawn_cpu, 48);
        assert!(
            gl_diff <= 2,
            "{material_id} GLES3 vs CPU differs by {gl_diff} at {gx},{gy}"
        );
    }
}

#[test]
fn a_moving_screen_layer_runs_as_smoothly_after_days_of_uptime_as_after_boot() {
    // Simulates 144 Hz frames of rolling scanlines after 6 days of uptime: verifies frames match
    // the same hour-long shader-clock reading rather than jumping in 62.5 ms steps from raw uptime
    // f32 precision loss.
    let viewport = [48, 32];
    let rolling_wgsl = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let row = floor(v.uv.y * size.y) + mp.time.x * mp.params[0].z;
    let phase = fract(row / max(mp.params[0].y, 1.0));
    let dip = clamp(mp.params[0].x * (0.5 + 0.5 * cos(6.2831853 * phase)), 0.0, 1.0);
    return vec4<f32>(0.0, 0.0, 0.0, dip);
}}
"
    );
    let shader_id = ShaderId(0x5EB5_0000_0000_1234);
    let mut uniforms = [0.0; 16];
    uniforms[0] = 0.5;
    uniforms[1] = 4.0;
    uniforms[2] = 6.0;
    let nodes = || {
        vec![
            backdrop(48, 32),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 48.0, 32.0),
                shader_id,
                uniforms,
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: 2,
            },
        ]
    };
    let mut renderer = cpu(AccessibilityOverrides::default());
    renderer
        .register_material_shader(shader_id, &rolling_wgsl, ShaderPolicy::theme_material())
        .unwrap();
    let six_days_ns = 6 * 86_400 * 1_000_000_000u64;
    let interval_ns = 1_000_000_000_000 / 144_000;
    let mut frames_differ = false;
    let mut previous: Option<Vec<u8>> = None;
    for frame in 0..12u64 {
        let since_boot = 700_000_000 + frame * interval_ns;
        let early = draw_at_ns(&mut renderer, nodes(), viewport, since_boot, 1.0);
        let late = draw_at_ns(
            &mut renderer,
            nodes(),
            viewport,
            six_days_ns + since_boot,
            1.0,
        );
        assert_eq!(late, early, "frame {frame} after six days");
        if let Some(previous) = &previous {
            frames_differ |= *previous != early;
        }
        previous = Some(early);
    }
    assert!(frames_differ, "the layer rolls from frame to frame");
}

#[test]
fn every_shipped_living_background_wgsl_matches_on_all_tiers_within_two_levels() {
    let viewport = [96, 54];
    let seconds = 31.0;
    let mut cpu_renderer = cpu(AccessibilityOverrides::default());
    let mut vulkan = renderer(RenderTier::Vulkan, AccessibilityOverrides::default());
    let mut gles = renderer(RenderTier::Gles3, AccessibilityOverrides::default());

    for (theme_name, material_id) in SHIPPED_LIVING_BACKGROUNDS {
        let (shader_id, material, compiled) =
            register_shipped_material(&mut cpu_renderer, theme_name, material_id);
        assert!(
            compiled.cost.quality_tier <= ShaderQualityClass::High,
            "{material_id} exceeds High quality tier: {:?}",
            compiled.cost
        );
        if theme_name == "concertina" {
            assert!(
                !cpu_renderer
                    .material_shaders()
                    .get(shader_id)
                    .unwrap()
                    .uses_time,
                "concertina-lagoon must not read mp.time"
            );
        }
        register_shipped_material(&mut vulkan, theme_name, material_id);
        register_shipped_material(&mut gles, theme_name, material_id);

        let base = named(theme_name).unwrap().palette.shell.desktop_background;
        let base_rgb = base.rgb_channels().map(|c| f32::from(c) / 255.0);
        let base_rgba = ColorRgba([base_rgb[0], base_rgb[1], base_rgb[2], 1.0]);

        for (day, rain) in [(0.4, false), (0.55, true), (0.95, true)] {
            for r in [&mut cpu_renderer, &mut vulkan, &mut gles] {
                r.set_background(base_rgba);
                r.set_material_environment(day, rain, false);
            }
            let node = NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 96.0, 54.0),
                shader_id,
                uniforms: material.uniforms,
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: material.quality_cost,
            };

            let drawn_cpu = draw(
                &mut cpu_renderer,
                vec![node.clone()],
                viewport,
                seconds,
                1.0,
            );
            let drawn_vk = draw(&mut vulkan, vec![node.clone()], viewport, seconds, 1.0);
            let drawn_gl = draw(&mut gles, vec![node], viewport, seconds, 1.0);
            let (vk_diff, vx, vy) = largest_difference(&drawn_vk, &drawn_cpu, 96);
            assert!(
                vk_diff <= 2,
                "{material_id} Vulkan vs CPU at day {day}, rain {rain} differs by {vk_diff} at {vx},{vy}"
            );
            let (gl_diff, gx, gy) = largest_difference(&drawn_gl, &drawn_cpu, 96);
            assert!(
                gl_diff <= 2,
                "{material_id} GLES3 vs CPU at day {day}, rain {rain} differs by {gl_diff} at {gx},{gy}"
            );
        }
    }
}

#[test]
fn living_backgrounds_stay_rendered_at_low_and_minimal_quality_but_strip_under_a11y() {
    use crate::QualityLevel;

    let viewport = [48, 32];
    let bounds = RectF::new(0.0, 0.0, 48.0, 32.0);
    // 1. Shipped High-tier living background (`kintsugi-veins`) stays drawn across every
    //    quality level (High, Medium, Low, Minimal).
    let mut r = cpu(AccessibilityOverrides::default());
    let (veins_id, veins, _) = register_shipped_material(&mut r, "kintsugi", "kintsugi-veins");
    let base = named("kintsugi").unwrap().palette.shell.desktop_background;
    let base_rgb = base.rgb_channels().map(|c| f32::from(c) / 255.0);
    r.set_background(ColorRgba([base_rgb[0], base_rgb[1], base_rgb[2], 1.0]));
    r.set_material_environment(0.5, false, false);
    let node = NodeKind::MaterialPass {
        bounds,
        shader_id: veins_id,
        uniforms: veins.uniforms,
        inputs: Vec::new(),
        ping_pong_id: None,
        quality_cost: veins.quality_cost,
    };
    let plain = draw(&mut r, Vec::new(), viewport, 4.0, 1.0);
    let at_high = draw(&mut r, vec![node.clone()], viewport, 4.0, 1.0);
    assert_ne!(at_high, plain, "living background renders over base colour");
    for level in [
        QualityLevel::Medium,
        QualityLevel::Low,
        QualityLevel::Minimal,
    ] {
        r.set_quality_level(level);
        let at_level = draw(&mut r, vec![node.clone()], viewport, 4.0, 1.0);
        assert_eq!(
            at_level, at_high,
            "living background must stay rendered identically at {level:?}"
        );
    }
    // Accessibility overrides still strip LivingBackground unconditionally.
    for overrides in [
        AccessibilityOverrides {
            high_contrast: true,
            ..AccessibilityOverrides::default()
        },
        AccessibilityOverrides {
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        },
    ] {
        r.set_quality_level(QualityLevel::High);
        r.set_accessibility(overrides);
        assert_eq!(draw(&mut r, vec![node.clone()], viewport, 4.0, 1.0), plain);
    }

    // 2. Arbitrary external LivingBackground shader gets identical Low/Minimal treatment (Rule 3).
    let ext_wgsl = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return vec4<f32>(mp.base_color.r * 0.5 + 0.5 * v.uv.x, mp.env.x, mp.params[3].w, 1.0);
}}
"
    );
    let ext_id = ShaderId(0x5EB5_0000_0000_7777);
    let mut ext = cpu(AccessibilityOverrides::default());
    ext.register_material_shader(ext_id, &ext_wgsl, ShaderPolicy::theme_material())
        .unwrap();
    ext.set_material_living_background_role(ext_id, true, false);
    ext.set_background(ColorRgba([0.2, 0.3, 0.4, 1.0]));
    ext.set_material_environment(0.75, false, false);
    let mut params = [0.0; 16];
    params[15] = 0.6;
    let ext_node = NodeKind::MaterialPass {
        bounds,
        shader_id: ext_id,
        uniforms: params,
        inputs: Vec::new(),
        ping_pong_id: None,
        quality_cost: 1,
    };
    let ext_plain = draw(&mut ext, Vec::new(), viewport, 0.0, 1.0);
    let ext_high = draw(&mut ext, vec![ext_node.clone()], viewport, 0.0, 1.0);
    assert_ne!(ext_high, ext_plain);
    for level in [QualityLevel::Low, QualityLevel::Minimal] {
        ext.set_quality_level(level);
        assert_eq!(
            draw(&mut ext, vec![ext_node.clone()], viewport, 0.0, 1.0),
            ext_high,
            "external living background must stay rendered at {level:?}"
        );
    }
}

#[test]
fn screen_post_freezes_clock_when_uses_clock_false_or_on_battery() {
    use crate::pass3d::MATERIAL_ENV_NODE_ID;

    let wgsl = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(_v: MaterialVertex) -> @location(0) vec4<f32> {{
    let pulse = fract(mp.time.x * 0.25);
    return vec4<f32>(pulse, 0.2, 0.4, 1.0);
}}
"
    );
    let viewport = [16, 16];
    let shader_id = ShaderId(0x5EB5_0000_0000_8888);
    let pass = NodeKind::MaterialPass {
        bounds: RectF::new(0.0, 0.0, 16.0, 16.0),
        shader_id,
        uniforms: [0.0; 16],
        inputs: Vec::new(),
        ping_pong_id: None,
        quality_cost: 1,
    };
    let make_tree = |screen_post_still: Option<bool>| {
        let mut tree = SceneTree::new(SceneId(990));
        let mut children = vec![NodeId(2)];
        tree.upsert_node(SceneNode::new(NodeId(2), pass.clone()))
            .unwrap();
        if let Some(still) = screen_post_still {
            let mut env = SceneNode::new(
                MATERIAL_ENV_NODE_ID,
                NodeKind::Group {
                    transform: Transform3D::translation(0.5, 0.0, if still { 1.0 } else { 0.0 }),
                    clip: None,
                    opacity: 1.0,
                    tile_cache: TileCacheHint::Auto,
                    children: Vec::new(),
                },
            );
            env.visible = false;
            tree.upsert_node(env).unwrap();
            children.push(MATERIAL_ENV_NODE_ID);
        }
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Auto,
                children,
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        tree
    };

    // 1. `uses_clock: false` (`clock_allowed = false`) freezes `mp.time.x = 0.0` and stays idle.
    let mut r = cpu(AccessibilityOverrides::default());
    r.register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
        .unwrap();
    r.set_material_screen_post_role(shader_id, true);
    r.set_material_clock_allowed(shader_id, false);
    let tree = make_tree(None);
    let t0 = FrameEvalContext {
        present_time_ns: 0,
        ..FrameEvalContext::default()
    };
    let t2 = FrameEvalContext {
        present_time_ns: 2_000_000_000,
        ..FrameEvalContext::default()
    };
    let f0 = r.render_scene(&tree, &t0, viewport).unwrap();
    assert!(!f0.has_active_animations);
    assert_eq!(f0.pixels[0], 0, "mp.time.x must freeze at 0.0");
    let f2 = r.render_scene(&tree, &t2, viewport).unwrap();
    assert!(f2.reused_idle_frame && !f2.has_active_animations);
    assert_eq!(f2.pixels, f0.pixels);

    // 2. `uses_clock: true` animates on AC, then freezes `mp.time.x = 0.0` & goes idle on battery.
    r.set_material_clock_allowed(shader_id, true);
    let ac_tree = make_tree(Some(false));
    let ac = r.render_scene(&ac_tree, &t2, viewport).unwrap();
    assert!(ac.has_active_animations);
    assert!(
        ac.pixels[0] > 100,
        "AC advances mp.time.x (got {})",
        ac.pixels[0]
    );

    let battery_tree = make_tree(Some(true));
    let bat0 = r.render_scene(&battery_tree, &t2, viewport).unwrap();
    assert!(!bat0.has_active_animations);
    assert_eq!(bat0.pixels[0], 0, "battery freezes mp.time.x at 0.0");
    let bat_next = r.render_scene(&battery_tree, &t2, viewport).unwrap();
    assert!(bat_next.reused_idle_frame && !bat_next.has_active_animations);
}

/// A shipped or fixture `WindowEffect` WGSL material with its resolved uniforms and margin.
struct WindowMaterialFixture {
    label: String,
    shader_id: ShaderId,
    wgsl: String,
    uniforms: [f32; 16],
    margin: [f32; 4],
}

fn shipped_wgsl(theme: &str, material: &str) -> String {
    let path = named(theme)
        .unwrap()
        .bundle
        .unwrap()
        .materials
        .into_iter()
        .find(|entry| entry.id == material)
        .unwrap()
        .wgsl_path;
    let bytes = shipped_bundle_source(theme)
        .unwrap()
        .read_asset(&path, MAX_MATERIAL_WGSL_BYTES)
        .unwrap();
    String::from_utf8(bytes).unwrap()
}

fn shipped_window_material(theme_name: &str, transition: &str) -> WindowMaterialFixture {
    let theme = named(theme_name).unwrap();
    let (_, material) = theme
        .motion
        .effect_materials()
        .find(|(slot, _)| *slot == transition)
        .unwrap_or_else(|| panic!("{theme_name} {transition} has no effect_material"));
    let id = material.id.as_str();
    let declared = theme
        .bundle
        .as_ref()
        .unwrap()
        .materials
        .iter()
        .find(|entry| entry.id == id)
        .unwrap();
    let uniforms = material.uniforms_from(declared.uniforms, [0.3, 0.7]);
    WindowMaterialFixture {
        label: format!("{theme_name} {transition} ({id})"),
        shader_id: derive_bundle_shader_id(theme_name, id),
        wgsl: shipped_wgsl(theme_name, id),
        uniforms,
        margin: material.margin,
    }
}

fn glitch_window_material() -> WindowMaterialFixture {
    let mut uniforms = [0.0_f32; 16];
    uniforms[0] = 32.0; // width
    uniforms[1] = 16.0; // height
    uniforms[2] = 0.25; // tint.r
    uniforms[3] = 0.85; // tint.g
    uniforms[4] = 0.65; // tint.b
    uniforms[5] = 0.7; // jitter
    WindowMaterialFixture {
        label: "fixture glitch".to_owned(),
        shader_id: ShaderId(0x5eed_91c7),
        wgsl: include_str!("glitch.wgsl").to_owned(),
        uniforms,
        margin: [0.0; 4],
    }
}

fn register_window_shader(renderer: &mut SceneRenderer, shader_id: ShaderId, wgsl: &str) {
    renderer
        .register_material_shader(shader_id, wgsl, ShaderPolicy::window_effect_material())
        .unwrap_or_else(|error| panic!("{error:#}"));
    renderer.set_material_window_effect_role(shader_id, true);
}

/// Registers `fixture`'s shader and returns the pass drawing the window at `frame` through it.
fn window_pass(
    renderer: &mut SceneRenderer,
    fixture: &WindowMaterialFixture,
    frame: RectF,
) -> NodeKind {
    register_window_shader(renderer, fixture.shader_id, &fixture.wgsl);
    super::window_effect_node(
        fixture.shader_id,
        frame,
        fixture.margin,
        WINDOW,
        fixture.uniforms,
        false,
        1,
    )
}

/// How many pixels of `a` and `b` lie more than two levels apart.
fn pixels_apart(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(a, b)| a.iter().zip(b.iter()).any(|(p, q)| p.abs_diff(*q) > 2))
        .count()
}

/// Every shipped theme's `WindowEffect` material plus `glitch.wgsl`.
fn all_window_materials() -> Vec<WindowMaterialFixture> {
    let mut found = vec![glitch_window_material()];
    for shipped in seeddesk_appearance::appearance::theme::SHIPPED {
        let theme = named(shipped.name).unwrap();
        for (transition, _) in theme.motion.effect_materials() {
            found.push(shipped_window_material(shipped.name, transition));
        }
    }
    found
}

/// Every shipped `WindowEffect` WGSL material (plus `glitch.wgsl`) renders consistently across
/// CPU (Tier 0), GLES3 (Tier 1), and Vulkan (Tier 2) across transition progress, including clocks,
/// resampling, and margin halos.
#[test]
fn every_window_material_matches_across_all_tiers() {
    let seconds = 0.8;
    let mut cpu_r = renderer(RenderTier::Cpu, AccessibilityOverrides::default());
    let mut gpu_renderers = [
        renderer(RenderTier::Gles3, AccessibilityOverrides::default()),
        renderer(RenderTier::Vulkan, AccessibilityOverrides::default()),
    ];
    for fixture in all_window_materials() {
        let frame = RectF::new(22.0, fixture.margin[1] + 4.0, 40.0, 30.0);
        let viewport = [84, (fixture.margin[1] + 40.0) as u32];
        let node = window_pass(&mut cpu_r, &fixture, frame);
        for progress in [0.0_f32, 0.08, 0.3, 0.62, 0.94, 1.0] {
            let expected = draw_window(&mut cpu_r, &node, frame, viewport, seconds, progress);
            for gpu in &mut gpu_renderers {
                register_window_shader(gpu, fixture.shader_id, &fixture.wgsl);
                let drawn = draw_window(gpu, &node, frame, viewport, seconds, progress);
                let apart = pixels_apart(&drawn, &expected);
                let (worst, x, y) = largest_difference(&drawn, &expected, viewport[0]);
                assert!(
                    apart <= 6,
                    "{} at {progress} on {:?} vs CPU: {apart} pixels apart, by {worst} at {x},{y}",
                    fixture.label,
                    gpu.active_tier()
                );
            }
        }
    }
}

#[test]
fn a_flat_bend_draws_the_window_exactly_and_a_uniform_one_moves_it_whole() {
    let viewport = [80, 60];
    let frame = RectF::new(10.0, 12.0, 40.0, 30.0);
    let plain = NodeKind::ExternalSurface {
        bounds: frame,
        surface_id: WINDOW,
        buffer_id: 1,
        source_rect: RectF::new(0.0, 0.0, 40.0, 30.0),
        opacity: 1.0,
        color_description_id: None,
    };
    let mut renderer = cpu(AccessibilityOverrides::default());
    let expected = draw(&mut renderer, vec![plain.clone()], viewport, 0.0, 1.0);
    let flat = deform::deform_mesh(&Lattice::flat(), frame, WINDOW);
    let drawn = draw(&mut renderer, vec![flat], viewport, 0.0, 1.0);
    let (difference, x, y) = largest_difference(&drawn, &expected, 80);
    assert!(
        difference <= 1,
        "flat bend differs by {difference} at {x},{y}"
    );

    let moved = Lattice {
        columns: 3,
        rows: 3,
        smooth: true,
        offsets: vec![[6.0, 4.0]; 9],
        shade: vec![0.0; 9],
    };
    let drawn = draw(
        &mut renderer,
        vec![deform::deform_mesh(&moved, frame, WINDOW)],
        viewport,
        0.0,
        1.0,
    );
    let shifted = NodeKind::ExternalSurface {
        bounds: frame.translate(6.0, 4.0),
        surface_id: WINDOW,
        buffer_id: 1,
        source_rect: RectF::new(0.0, 0.0, 40.0, 30.0),
        opacity: 1.0,
        color_description_id: None,
    };
    let expected = draw(&mut renderer, vec![shifted], viewport, 0.0, 1.0);
    let (difference, x, y) = largest_difference(&drawn, &expected, 80);
    assert!(
        difference <= 1,
        "moved bend differs by {difference} at {x},{y}"
    );

    let darkened = Lattice {
        shade: vec![1.0; 9],
        offsets: vec![[0.0, 0.0]; 9],
        ..moved
    };
    let drawn = draw(
        &mut renderer,
        vec![deform::deform_mesh(&darkened, frame, WINDOW)],
        viewport,
        0.0,
        1.0,
    );
    let inside = ((20 * 80 + 20) * 4) as usize;
    assert_eq!(
        &drawn[inside..inside + 3],
        &[0, 0, 0],
        "a fully shaded bend is black"
    );

    let mut still = cpu(AccessibilityOverrides {
        reduce_motion: true,
        ..AccessibilityOverrides::default()
    });
    let drawn = draw(
        &mut still,
        vec![deform::deform_mesh(&moved, frame, WINDOW)],
        viewport,
        0.0,
        1.0,
    );
    let expected = draw(&mut still, vec![plain], viewport, 0.0, 1.0);
    let (difference, x, y) = largest_difference(&drawn, &expected, 80);
    assert!(
        difference <= 1,
        "reduce motion bend differs by {difference} at {x},{y}"
    );
}

#[test]
fn a_particle_draws_its_colour_at_its_middle_and_nothing_past_its_reach() {
    let sprite = particles::ParticleSprite {
        centre: [20.0, 16.0],
        axis: [1.0, 0.0],
        extent: [5.0, 5.0],
        flip: 1.0,
        colour: [1.0, 0.5, 0.0, 1.0],
        glow: 0.0,
        sprite: 0,
        variant: 0.0,
        custom_sprite: None,
        tumble_shade: false,
    };
    let mut renderer = cpu(AccessibilityOverrides::default());
    let drawn = draw(
        &mut renderer,
        vec![particles::particle_node(&sprite)],
        [40, 32],
        0.0,
        1.0,
    );
    let at = |x: usize, y: usize| &drawn[(y * 40 + x) * 4..(y * 40 + x) * 4 + 3];
    assert_eq!(at(20, 16), &[255, 128, 0]);
    assert_eq!(at(1, 1), &[0, 0, 0]);
    assert_eq!(at(20, 30), &[0, 0, 0]);
    for number in 0..12 {
        let shown = particles::shade_pixel(
            &particles::ParticleSprite {
                sprite: number,
                glow: 0.5,
                ..sprite
            }
            .uniforms([0.0, 0.0]),
            [20.0, 16.0],
            [20.3, 16.2],
        );
        assert!(
            shown[3] > 0.0,
            "sprite {number} draws nothing at its middle"
        );
    }
}

#[test]
fn shader_ids_name_every_effect_once_and_carry_their_still_clock() {
    let mut seen = std::collections::BTreeSet::new();
    for effect in BuiltinEffect::ALL {
        assert!(
            seen.insert(effect.shader_id().0),
            "{} collides",
            effect.name()
        );
        assert_eq!(
            BuiltinEffect::from_shader_id(effect.shader_id()),
            Some((effect, false))
        );
        assert_eq!(
            BuiltinEffect::from_shader_id(effect.still_shader_id()),
            Some((effect, true))
        );
        assert_eq!(BuiltinEffect::named(effect.name()), Some(effect));
    }
    assert_eq!(
        BuiltinEffect::from_shader_id(seeddesk_scene::ShaderId(7)),
        None
    );
}

fn overrides(
    high_contrast: bool,
    reduce_motion: bool,
    screen_effects_off: bool,
) -> AccessibilityOverrides {
    AccessibilityOverrides {
        high_contrast,
        reduce_motion,
        screen_effects_off,
    }
}

#[test]
fn accessibility_overrides_turn_effects_off_hold_them_still_and_keep_windows_plain() {
    let viewport = [48, 32];
    let display = RectF::new(0.0, 0.0, 48.0, 32.0);
    let mut base_renderer = cpu(AccessibilityOverrides::default());
    let (vignette_id, mut vignette_mat, _) =
        register_shipped_material(&mut base_renderer, "kintsugi", "kintsugi-vignette");
    vignette_mat.uniforms[0] = 0.6;
    vignette_mat.uniforms[1] = 0.0;
    vignette_mat.uniforms[2] = 0.05;
    let vignette_pass = NodeKind::MaterialPass {
        bounds: display,
        shader_id: vignette_id,
        uniforms: vignette_mat.uniforms,
        inputs: Vec::new(),
        ping_pong_id: None,
        quality_cost: vignette_mat.quality_cost,
    };
    let with = vec![backdrop(48, 32), vignette_pass];
    let bare = draw(
        &mut base_renderer,
        vec![backdrop(48, 32)],
        viewport,
        0.0,
        1.0,
    );
    let effected = draw(&mut base_renderer, with.clone(), viewport, 0.0, 1.0);
    assert_ne!(bare, effected, "the vignette darkens the screen");
    for off in [overrides(false, false, true), overrides(true, false, false)] {
        let mut r = cpu(off);
        register_shipped_material(&mut r, "kintsugi", "kintsugi-vignette");
        assert_eq!(
            draw(&mut r, with.clone(), viewport, 0.0, 1.0),
            bare,
            "{off:?} leaves the screen exactly as composed"
        );
    }

    // Reduce motion freezes a moving LivingBackground at t = 0.
    let mut moving_r = cpu(AccessibilityOverrides::default());
    let (lava_id, lava_mat, _) =
        register_shipped_material(&mut moving_r, "conversation-pit", "pit-lava");
    let lava_node = NodeKind::MaterialPass {
        bounds: display,
        shader_id: lava_id,
        uniforms: lava_mat.uniforms,
        inputs: Vec::new(),
        ping_pong_id: None,
        quality_cost: lava_mat.quality_cost,
    };
    let still = overrides(false, true, false);
    let mut still_r = cpu(still);
    register_shipped_material(&mut still_r, "conversation-pit", "pit-lava");
    let held = draw(&mut still_r, vec![lava_node.clone()], viewport, 18.0, 1.0);
    let at_zero = draw(&mut moving_r, vec![lava_node.clone()], viewport, 0.0, 1.0);
    assert_eq!(
        held, at_zero,
        "Reduce motion holds LivingBackground at t = 0"
    );

    // A window drawn through an effect is drawn plain under every override,
    // never hidden.
    let frame = RectF::new(4.0, 1.0, 40.0, 30.0);
    let effect = glitch_window_material();
    let plain = NodeKind::ExternalSurface {
        bounds: frame,
        surface_id: WINDOW,
        buffer_id: 1,
        source_rect: RectF::new(0.0, 0.0, 40.0, 30.0),
        opacity: 1.0,
        color_description_id: None,
    };
    let expected = draw(
        &mut cpu(AccessibilityOverrides::default()),
        vec![plain],
        viewport,
        0.0,
        1.0,
    );
    for setting in [
        overrides(true, false, false),
        overrides(false, true, false),
        overrides(false, false, true),
    ] {
        let mut suppressed = cpu(setting);
        let node = window_pass(&mut suppressed, &effect, frame);
        let drawn = draw_window(&mut suppressed, &node, frame, viewport, 0.4, 0.2);
        let (difference, x, y) = largest_difference(&drawn, &expected, 48);
        assert!(
            difference <= 1,
            "{setting:?} window differs by {difference} at {x},{y}"
        );
    }

    let particle = particles::particle_node(&particles::ParticleSprite {
        centre: [20.0, 16.0],
        axis: [1.0, 0.0],
        extent: [6.0, 6.0],
        flip: 1.0,
        colour: [1.0, 1.0, 1.0, 1.0],
        glow: 0.4,
        sprite: 5,
        variant: 0.0,
        custom_sprite: None,
        tumble_shade: false,
    });
    let empty = draw(
        &mut cpu(AccessibilityOverrides::default()),
        Vec::new(),
        viewport,
        0.0,
        1.0,
    );
    for setting in [overrides(true, false, false), overrides(false, false, true)] {
        let mut r = cpu(setting);
        register_shipped_material(&mut r, "conversation-pit", "pit-lava");
        assert_eq!(
            draw(
                &mut r,
                vec![lava_node.clone(), particle.clone()],
                viewport,
                0.0,
                1.0
            ),
            empty
        );
    }
    assert_eq!(
        draw(&mut cpu(still), vec![particle], viewport, 0.0, 1.0),
        empty
    );
}

#[test]
fn original_draws_no_effect_and_a_layer_that_changes_nothing_is_exact() {
    let original = seeddesk_appearance::appearance::theme::Theme::original();
    assert!(original.bundle.is_none());
    let mut renderer = cpu(AccessibilityOverrides::default());
    let (vignette_id, mut nothing, _) =
        register_shipped_material(&mut renderer, "kintsugi", "kintsugi-vignette");
    nothing.uniforms[0] = 0.0;
    let display = RectF::new(0.0, 0.0, 48.0, 32.0);
    let nodes = vec![
        backdrop(48, 32),
        NodeKind::MaterialPass {
            bounds: display,
            shader_id: vignette_id,
            uniforms: nothing.uniforms,
            inputs: Vec::new(),
            ping_pong_id: None,
            quality_cost: nothing.quality_cost,
        },
    ];
    let bare = draw(&mut renderer, vec![backdrop(48, 32)], [48, 32], 0.0, 1.0);
    assert_eq!(draw(&mut renderer, nodes, [48, 32], 0.0, 1.0), bare);
}

fn gpu_scenes() -> Vec<(String, Vec<NodeKind>, [u32; 2], f32)> {
    let mut scenes = Vec::new();
    scenes.push((
        "particle".to_owned(),
        vec![particles::particle_node(&particles::ParticleSprite {
            centre: [20.0, 16.0],
            axis: [0.8, 0.6],
            extent: [8.0, 4.0],
            flip: 0.7,
            colour: [0.9, 0.6, 0.2, 0.9],
            glow: 0.5,
            sprite: 4,
            variant: 0.3,
            custom_sprite: None,
            tumble_shade: false,
        })],
        [48, 32],
        1.0,
    ));
    let lattice = Lattice {
        columns: 3,
        rows: 2,
        smooth: false,
        offsets: vec![
            [0.0, 0.0],
            [3.0, -2.0],
            [0.0, 0.0],
            [2.0, 3.0],
            [0.0, 4.0],
            [-2.0, 1.0],
        ],
        shade: vec![0.0, 0.4, 0.0, -0.3, 0.2, 0.0],
    };
    scenes.push((
        "bend".to_owned(),
        vec![deform::deform_mesh(
            &lattice,
            RectF::new(4.0, 1.0, 40.0, 30.0),
            WINDOW,
        )],
        [48, 32],
        1.0,
    ));
    scenes
}

#[test]
fn every_built_in_effect_on_every_gpu_tier_matches_the_cpu_within_two_levels() {
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        let mut gpu = renderer(tier, AccessibilityOverrides::default());
        let mut reference = cpu(AccessibilityOverrides::default());
        for (name, nodes, viewport, progress) in gpu_scenes() {
            // Bends rasterize their triangles' edges with the GPU's own
            // fixed-point rule; a pixel on an edge may fall either side.
            let tolerance = if name == "bend" { 255 } else { 2 };
            let drawn = draw(&mut gpu, nodes.clone(), viewport, 0.7, progress);
            let expected = draw(&mut reference, nodes, viewport, 0.7, progress);
            let (difference, x, y) = largest_difference(&drawn, &expected, viewport[0]);
            assert!(
                difference <= tolerance,
                "{name} on {tier:?} differs by {difference} at {x},{y}"
            );
            if name == "bend" {
                let differing = drawn
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(expected.as_chunks::<4>().0)
                    .filter(|(a, b)| a.iter().zip(b.iter()).any(|(p, q)| p.abs_diff(*q) > 2))
                    .count();
                assert!(
                    differing <= 48,
                    "the bend on {tier:?} differs at {differing} pixels"
                );
            }
        }
        eprintln!("measured the effects' GPU parity on {tier:?}");
    }
}

#[test]
fn custom_particle_sprites_match_across_cpu_gles3_and_vulkan_within_two_lsb() {
    use seeddesk_appearance::appearance::theme::particles::{
        CustomSprite, SpriteShape, SpriteTone,
    };
    use seeddesk_scene::ResourceId;

    let diamond = CustomSprite {
        tumble_shade: true,
        shapes: vec![
            SpriteShape::Polygon {
                points: vec![[0.0, -0.96], [0.76, 0.0], [0.0, 0.96], [-0.76, 0.0]],
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            },
            SpriteShape::Polygon {
                points: vec![[0.0, -0.92], [0.0, 0.0], [-0.72, 0.0]],
                tone: SpriteTone::Highlight,
                opacity: 0.45,
                cut: false,
            },
            SpriteShape::Polygon {
                points: vec![[0.0, 0.0], [0.72, 0.0], [0.0, 0.92]],
                tone: SpriteTone::Shade,
                opacity: 0.9,
                cut: false,
            },
            SpriteShape::Circle {
                center: [-0.14, -0.22],
                radius: 0.18,
                tone: SpriteTone::Highlight,
                opacity: 0.72,
                cut: false,
            },
            SpriteShape::Stroke {
                points: vec![[0.0, -0.92], [0.72, 0.0], [0.0, 0.92], [-0.72, 0.0]],
                width: 0.10,
                closed: true,
                tone: SpriteTone::Rim,
                opacity: 0.85,
                cut: false,
            },
        ],
    }
    .rasterize()
    .unwrap();

    let medallion = CustomSprite {
        tumble_shade: false,
        shapes: vec![
            SpriteShape::Circle {
                center: [0.0, 0.0],
                radius: 0.88,
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            },
            SpriteShape::Circle {
                center: [0.0, 0.0],
                radius: 0.34,
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: true,
            },
        ],
    }
    .rasterize()
    .unwrap();

    let svg_chevron = CustomSprite {
        tumble_shade: true,
        shapes: vec![
            SpriteShape::Path {
                d: "M 0 -0.9 L 0.85 0.1 h -0.35 v 0.75 H -0.5 V 0.1 l -0.35 0 Z".into(),
                stroke_width: None,
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            },
            SpriteShape::Path {
                d: "m -0.45 0.0 l 0.45 -0.45 l 0.45 0.45".into(),
                stroke_width: Some(0.12),
                tone: SpriteTone::Highlight,
                opacity: 0.8,
                cut: false,
            },
        ],
    }
    .rasterize()
    .unwrap();

    let (diamond_id, medallion_id, chevron_id) =
        (ResourceId(901), ResourceId(902), ResourceId(903));

    let register_all = |r: &mut SceneRenderer| {
        r.register_resource_texture(
            diamond_id,
            diamond.width,
            diamond.height,
            diamond.rgba.clone(),
        )
        .unwrap();
        r.register_resource_texture(
            medallion_id,
            medallion.width,
            medallion.height,
            medallion.rgba.clone(),
        )
        .unwrap();
        r.register_resource_texture(
            chevron_id,
            svg_chevron.width,
            svg_chevron.height,
            svg_chevron.rgba.clone(),
        )
        .unwrap();
    };

    let viewport = [128, 64];
    let nodes = vec![
        // Front-face faceted diamond with rotation + gold tint
        particles::particle_node(&particles::ParticleSprite {
            centre: [24.0, 32.0],
            axis: [0.8, 0.6],
            extent: [14.0, 12.0],
            flip: 0.85,
            colour: [0.95, 0.68, 0.22, 0.92],
            glow: 0.45,
            sprite: 0,
            variant: 0.0,
            custom_sprite: Some(diamond_id),
            tumble_shade: true,
        }),
        // Back-face tumbled diamond with crimson tint + stretch
        particles::particle_node(&particles::ParticleSprite {
            centre: [64.0, 32.0],
            axis: [-0.6, 0.8],
            extent: [16.0, 9.0],
            flip: -0.65,
            colour: [0.88, 0.26, 0.38, 0.8],
            glow: 0.6,
            sprite: 0,
            variant: 0.0,
            custom_sprite: Some(diamond_id),
            tumble_shade: true,
        }),
        // Cutout medallion (no tumble shade) with cobalt tint
        particles::particle_node(&particles::ParticleSprite {
            centre: [96.0, 22.0],
            axis: [1.0, 0.0],
            extent: [11.0, 11.0],
            flip: -0.9,
            colour: [0.28, 0.58, 0.96, 1.0],
            glow: 0.0,
            sprite: 0,
            variant: 0.0,
            custom_sprite: Some(medallion_id),
            tumble_shade: false,
        }),
        // Rotated SVG chevron with emerald tint + halo
        particles::particle_node(&particles::ParticleSprite {
            centre: [104.0, 48.0],
            axis: [0.5, -0.866_025_4],
            extent: [10.0, 8.0],
            flip: 0.75,
            colour: [0.25, 0.84, 0.68, 0.85],
            glow: 0.5,
            sprite: 0,
            variant: 0.0,
            custom_sprite: Some(chevron_id),
            tumble_shade: true,
        }),
    ];

    let mut reference = cpu(AccessibilityOverrides::default());
    register_all(&mut reference);
    let expected = draw(&mut reference, nodes.clone(), viewport, 0.0, 1.0);
    let empty = draw(
        &mut cpu(AccessibilityOverrides::default()),
        Vec::new(),
        viewport,
        0.0,
        1.0,
    );
    assert!(
        expected
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 120 || px[1] > 120 || px[2] > 120),
        "custom sprites must render visible coloured pixels"
    );

    // Center of cutout medallion leaves the opaque black background untouched; outer ring is cobalt.
    let at = |buf: &[u8], x: usize, y: usize| -> [u8; 4] {
        let idx = (y * viewport[0] as usize + x) * 4;
        [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
    };
    assert_eq!(
        at(&expected, 96, 22),
        at(&empty, 96, 22),
        "cutout center is clear"
    );
    assert!(at(&expected, 96, 15)[2] > 180, "medallion ring is cobalt");

    // Back-face tumble_shade is strictly darker than front-face at identical positive/negative flip.
    let front_node = particles::particle_node(&particles::ParticleSprite {
        centre: [24.0, 24.0],
        axis: [1.0, 0.0],
        extent: [12.0, 12.0],
        flip: 0.8,
        colour: [0.9, 0.6, 0.2, 1.0],
        glow: 0.0,
        sprite: 0,
        variant: 0.0,
        custom_sprite: Some(diamond_id),
        tumble_shade: true,
    });
    let back_node = particles::particle_node(&particles::ParticleSprite {
        centre: [24.0, 24.0],
        axis: [1.0, 0.0],
        extent: [12.0, 12.0],
        flip: -0.8,
        colour: [0.9, 0.6, 0.2, 1.0],
        glow: 0.0,
        sprite: 0,
        variant: 0.0,
        custom_sprite: Some(diamond_id),
        tumble_shade: true,
    });
    let front_img = draw(&mut reference, vec![front_node], [48, 48], 0.0, 1.0);
    let back_img = draw(&mut reference, vec![back_node], [48, 48], 0.0, 1.0);
    let front_sum: u64 = front_img.iter().map(|&b| u64::from(b)).sum();
    let back_sum: u64 = back_img.iter().map(|&b| u64::from(b)).sum();
    assert!(
        back_sum < front_sum,
        "back-face tumble_shade must darken sprite ({back_sum} < {front_sum})"
    );

    // Tier 1 (GLES3) and Tier 2 (Vulkan) match Tier 0 (CPU) within <= 2 LSB.
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        let mut gpu = renderer(tier, AccessibilityOverrides::default());
        register_all(&mut gpu);
        let drawn = draw(&mut gpu, nodes.clone(), viewport, 0.0, 1.0);
        let (difference, x, y) = largest_difference(&drawn, &expected, viewport[0]);
        assert!(
            difference <= 2,
            "custom particle sprites on {tier:?} differ from CPU by {difference} at ({x},{y})"
        );
    }

    // Accessibility overrides suppress custom particle sprites completely.
    for setting in [
        overrides(true, false, false),
        overrides(false, true, false),
        overrides(false, false, true),
    ] {
        let mut suppressed = cpu(setting);
        register_all(&mut suppressed);
        assert_eq!(
            draw(&mut suppressed, nodes.clone(), viewport, 0.0, 1.0),
            empty,
            "{setting:?} must suppress custom particle sprites"
        );
    }
}

/// Verifies the render thread never blocks on pipeline compilation: holds the build thread before
/// it starts while frames keep completing without the effect, then draws the effect once released
/// and idles on unchanged frames.
#[test]
fn a_frame_draws_without_an_effect_still_building_and_with_it_once_ready() {
    let viewport = [48, 32];
    let particle = particles::particle_node(&particles::ParticleSprite {
        centre: [24.0, 16.0],
        axis: [1.0, 0.0],
        extent: [14.0, 10.0],
        flip: 1.0,
        colour: [1.0, 0.5, 0.0, 1.0],
        glow: 0.4,
        sprite: 0,
        variant: 0.0,
        custom_sprite: None,
        tumble_shade: false,
    });
    let with_effect = scene(vec![backdrop(48, 32), particle]);
    let bare = scene(vec![backdrop(48, 32)]);
    let ctx = FrameEvalContext::default();
    let picture = pattern(48, 32, false);
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        let (mut background, release) =
            held_background_renderer(tier, SceneRendererConfig::default());
        let mut complete = renderer(tier, AccessibilityOverrides::default());
        for r in [&mut background, &mut complete] {
            r.register_external_surface(
                PATTERN,
                48,
                32,
                picture.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        }
        let without = complete.render_scene(&bare, &ctx, viewport).unwrap().pixels;
        let expected = complete
            .render_scene(&with_effect, &ctx, viewport)
            .unwrap()
            .pixels;
        assert!(
            largest_difference(&expected, &without, 48).0 > 8,
            "{tier:?}: the particle visibly paints over the frame"
        );

        for _ in 0..2 {
            let frame = background
                .render_scene(&with_effect, &ctx, viewport)
                .unwrap();
            assert!(
                !frame.reused_idle_frame,
                "{tier:?}: drawn again, not reused"
            );
            assert!(
                frame.has_active_animations,
                "{tier:?}: a frame missing a pipeline keeps frames coming"
            );
            assert_eq!(frame.pixels, without, "{tier:?}: drawn without the effect");
        }
        assert!(background.pipelines_pending(), "{tier:?}");

        release.send(()).unwrap();
        background.wait_for_pipelines();
        assert!(!background.pipelines_pending(), "{tier:?}");
        let ready = background
            .render_scene(&with_effect, &ctx, viewport)
            .unwrap();
        assert!(
            !ready.reused_idle_frame && !ready.has_active_animations,
            "{tier:?}"
        );
        assert_eq!(ready.pixels, expected, "{tier:?}: drawn with the effect");
        assert!(
            background
                .render_scene(&with_effect, &ctx, viewport)
                .unwrap()
                .reused_idle_frame,
            "{tier:?}: an unchanged frame goes idle"
        );
    }
}

/// A window effect reads a premultiplied window surface, as a Wayland
/// client's buffer is, straight: it draws the window exactly as it draws the
/// straight surface those premultiplied bytes encode, on every tier.
#[test]
fn a_window_effect_reads_a_premultiplied_surface_straight_on_every_tier() {
    let effect = shipped_window_material("vitrail", "window_close");
    let top = effect.margin[1];
    let frame = RectF::new(22.0, top + 4.0, 40.0, 30.0);
    let viewport = [84, (top + 40.0) as u32];
    let premultiplied: Vec<u8> = pattern(40, 30, true)
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| {
            let a = u32::from(px[3]);
            let scale = |c: u8| ((u32::from(c) * a + 127) / 255) as u8;
            [scale(px[0]), scale(px[1]), scale(px[2]), px[3]]
        })
        .collect();
    for tier in TIERS {
        let mut renderer = renderer(tier, AccessibilityOverrides::default());
        let node = window_pass(&mut renderer, &effect, frame);
        let straight = draw_window(&mut renderer, &node, frame, viewport, 0.7, 0.62);
        renderer
            .register_external_surface(
                WINDOW,
                40,
                30,
                premultiplied.clone(),
                crate::SurfaceAlpha::Premultiplied,
            )
            .unwrap();
        let ctx = window_context(frame, 0.7, 0.62);
        let drawn = renderer
            .render_scene(&scene(vec![node.clone()]), &ctx, viewport)
            .unwrap()
            .pixels;
        let (diff, x, y) = largest_difference(&drawn, &straight, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?}: the premultiplied surface differs by {diff} at ({x}, {y})"
        );
    }
}

/// The frame `renderer` draws of `nodes` at 0.7 s with window progress
/// 0.62, the surfaces registered by [`draw`] already, and without asking
/// for a redraw: what a display's next refresh draws.
fn next_frame(
    renderer: &mut SceneRenderer,
    nodes: Vec<NodeKind>,
    viewport: [u32; 2],
) -> crate::RenderedFrame {
    let mut ctx = FrameEvalContext {
        present_time_ns: 700_000_000,
        ..FrameEvalContext::default()
    };
    ctx.transition_progress.insert(WINDOW.0, 0.62);
    renderer
        .render_scene(&scene(nodes), &ctx, viewport)
        .unwrap()
}

/// Holds the build thread so missing-pipeline frames are guaranteed: verifies both GPU tiers draw
/// the window plain (never hidden) without animating while building, fire the waker once built, and
/// then draw the effect.
#[test]
fn a_window_whose_bend_is_still_building_draws_plain_and_is_woken_for_once_ready() {
    let viewport = [64, 48];
    let frame = RectF::new(12.0, 10.0, 40.0, 30.0);
    let plain = NodeKind::ExternalSurface {
        bounds: frame,
        surface_id: WINDOW,
        buffer_id: 1,
        source_rect: RectF::new(0.0, 0.0, 40.0, 30.0),
        opacity: 1.0,
        color_description_id: None,
    };
    let bent = Lattice {
        columns: 3,
        rows: 3,
        smooth: true,
        offsets: vec![[6.0, 4.0]; 9],
        shade: vec![0.0; 9],
    };
    let passes = [("bend", deform::deform_mesh(&bent, frame, WINDOW))];
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        for (what, pass) in &passes {
            let what = format!("{tier:?} {what}");
            let mut complete = renderer(tier, AccessibilityOverrides::default());
            let nothing = draw(&mut complete, vec![], viewport, 0.7, 0.62);
            let shown_plain = draw(&mut complete, vec![plain.clone()], viewport, 0.7, 0.62);
            let expected = draw(&mut complete, vec![pass.clone()], viewport, 0.7, 0.62);
            assert!(
                largest_difference(&shown_plain, &nothing, viewport[0]).0 > 8,
                "{what}: the plain window shows"
            );
            assert!(
                largest_difference(&expected, &shown_plain, viewport[0]).0 > 8,
                "{what}: the effect changes the window"
            );

            let (mut background, release) =
                held_background_renderer(tier, SceneRendererConfig::default());
            let (woken_tx, woken) = std::sync::mpsc::channel::<()>();
            let woken_tx = std::sync::Mutex::new(woken_tx);
            background.set_pipeline_waker(Some(std::sync::Arc::new(move || {
                let _ = woken_tx.lock().unwrap().send(());
            })));
            assert!(background.wakes_for_pipelines(), "{what}");
            // Registers both surfaces; the frame it draws is not looked at.
            let _ = draw(&mut background, vec![], viewport, 0.7, 0.62);

            for _ in 0..2 {
                let building = next_frame(&mut background, vec![pass.clone()], viewport);
                let (difference, x, y) =
                    largest_difference(&building.pixels, &shown_plain, viewport[0]);
                assert!(
                    difference <= 2,
                    "{what}: drawn as the plain window while building, off by {difference} at ({x}, {y})"
                );
                assert!(
                    building.waits_for_pipelines && !building.has_active_animations,
                    "{what}: woken for, not animating"
                );
                assert!(!building.reused_idle_frame, "{what}");
            }
            assert!(woken.try_recv().is_err(), "{what}: nothing built yet");

            release.send(()).unwrap();
            woken.recv().unwrap();
            let ready = next_frame(&mut background, vec![pass.clone()], viewport);
            assert!(
                !ready.reused_idle_frame && !ready.waits_for_pipelines,
                "{what}: drawn again once woken"
            );
            let (difference, x, y) = largest_difference(&ready.pixels, &expected, viewport[0]);
            assert!(
                difference <= 2,
                "{what}: drawn with the effect, off by {difference} at ({x}, {y})"
            );
            drop(background);
            assert!(
                woken.try_recv().is_err(),
                "{what}: one wake for the pipeline the frames left out"
            );
        }
    }
}

#[test]
fn generic_deform_lattice_validates_bounds_and_falls_back_to_plain_surface() {
    let frame = RectF::new(10.0, 12.0, 40.0, 30.0);
    let valid = deform::GenericDeformLattice {
        cols: 2,
        rows: 1,
        points: vec![
            [10.0, 12.0],
            [30.0, 16.0],
            [50.0, 12.0],
            [10.0, 42.0],
            [30.0, 46.0],
            [50.0, 42.0],
        ],
        shade: vec![0.0, 0.5, 0.0, 0.0, -0.4, 0.0],
    };
    valid.validate(frame).unwrap();
    let mesh = valid.to_mesh_node(frame, WINDOW).unwrap();
    assert!(matches!(mesh, NodeKind::Mesh3D { .. }));
    assert_eq!(
        plain_window_stand_in(&mesh, &BTreeMap::new()),
        Some(NodeKind::ExternalSurface {
            bounds: frame,
            surface_id: WINDOW,
            buffer_id: 0,
            source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
            opacity: 1.0,
            color_description_id: None,
        })
    );

    let invalid_cases = [
        // Zero cells
        deform::GenericDeformLattice {
            cols: 0,
            ..valid.clone()
        },
        // Exceeds BEND_MOST_CELLS
        deform::GenericDeformLattice {
            rows: deform::BEND_MOST_CELLS + 1,
            ..valid.clone()
        },
        // Wrong point count
        deform::GenericDeformLattice {
            points: valid.points[..5].to_vec(),
            ..valid.clone()
        },
        // Wrong shade count
        deform::GenericDeformLattice {
            shade: vec![0.0; 3],
            ..valid.clone()
        },
        // Non-finite vertex coordinate
        deform::GenericDeformLattice {
            points: {
                let mut pts = valid.points.clone();
                pts[1] = [f32::NAN, 16.0];
                pts
            },
            ..valid.clone()
        },
        // Vertex out of bounded extent
        deform::GenericDeformLattice {
            points: {
                let mut pts = valid.points.clone();
                pts[2] = [frame.right() + deform::MAX_DEFORM_EXTENT + 10.0, 12.0];
                pts
            },
            ..valid.clone()
        },
        // Shade out of -1.0..=1.0
        deform::GenericDeformLattice {
            shade: vec![0.0, 1.25, 0.0, 0.0, 0.0, 0.0],
            ..valid.clone()
        },
    ];
    for (idx, bad) in invalid_cases.into_iter().enumerate() {
        assert!(bad.validate(frame).is_err(), "case {idx} must be refused");
        assert!(
            bad.to_mesh_node(frame, WINDOW).is_err(),
            "case {idx} mesh build must fail"
        );
        let fallback = bad.to_mesh_or_plain(frame, WINDOW);
        assert!(
            matches!(
                fallback,
                NodeKind::ExternalSurface {
                    bounds,
                    surface_id,
                    ..
                } if bounds == frame && surface_id == WINDOW
            ),
            "case {idx} must fall back to plain ExternalSurface"
        );
    }
}

/// Builds a multi-pleat accordion-style `GenericDeformLattice` directly (4 pleated columns x 2
/// rows): compresses width with alternating vertical zigzag shifts and alternating dark/bright
/// crease shading.
fn pleated_lattice(frame: RectF) -> deform::GenericDeformLattice {
    let cols = 4u32;
    let rows = 2u32;
    let mut points = Vec::with_capacity(((cols + 1) * (rows + 1)) as usize);
    let mut shade = Vec::with_capacity(((cols + 1) * (rows + 1)) as usize);
    for row in 0..=rows {
        let v = row as f32 / rows as f32;
        for col in 0..=cols {
            let u = col as f32 / cols as f32;
            let base_x = frame.x + frame.width * u;
            let base_y = frame.y + frame.height * v;
            // Shift pleats right and zigzag alternating ridges vertically so displaced geometry
            // and alternating bright/dark crease shading are unambiguous.
            let x = base_x + 12.0;
            let y = base_y + if col % 2 == 1 { -5.0 } else { 5.0 };
            let s = match col % 2 {
                1 => 0.65,  // dark valley crease
                _ => -0.45, // bright ridge crease
            };
            points.push([x, y]);
            shade.push(s);
        }
    }
    deform::GenericDeformLattice {
        cols,
        rows,
        points,
        shade,
    }
}

#[test]
fn generic_pleat_lattice_warps_and_shades_live_surface_across_all_tiers_and_falls_back_when_suppressed(
) {
    let viewport = [80, 60];
    let frame = RectF::new(10.0, 14.0, 40.0, 30.0);
    let lattice = pleated_lattice(frame);
    let mesh_node = lattice.to_mesh_node(frame, WINDOW).unwrap();
    let plain_node = plain_window_stand_in(&mesh_node, &BTreeMap::new())
        .expect("deform provides plain stand-in");

    // Uniform mid-grey opaque window surface so pleat displacement and crease shading are exact.
    let solid_mid = [120u8, 120, 120, 255].repeat(40 * 30);
    let render_with = |r: &mut SceneRenderer, nodes: Vec<NodeKind>| {
        r.register_external_surface(
            WINDOW,
            40,
            30,
            solid_mid.clone(),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
        r.invalidate_frame();
        r.render_scene(&scene(nodes), &FrameEvalContext::default(), viewport)
            .unwrap()
            .pixels
    };

    let mut cpu_ref = cpu(AccessibilityOverrides::default());
    let cpu_deformed = render_with(&mut cpu_ref, vec![mesh_node.clone()]);
    let cpu_plain = render_with(&mut cpu_ref, vec![plain_node.clone()]);

    let px_at = |buf: &[u8], x: usize, y: usize| -> [u8; 4] {
        let i = (y * viewport[0] as usize + x) * 4;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };

    for tier in TIERS {
        let mut r = renderer(tier, AccessibilityOverrides::default());
        let drawn = render_with(&mut r, vec![mesh_node.clone()]);
        let expected_plain = render_with(&mut r, vec![plain_node.clone()]);

        // Original left edge (x=14, y=28) moved right by +12px -> background black now shows there.
        assert_eq!(
            px_at(&drawn, 14, 28)[0..3],
            [0, 0, 0],
            "{tier:?}: unbent left region vacated by pleat shift"
        );
        // Displaced ridge at col=2 (x = 10 + 20 + 12 = 42, y = 29 + 5 = 34) is brightened (shade -0.45).
        let ridge = px_at(&drawn, 42, 34);
        assert!(
            ridge[0] > 155,
            "{tier:?}: bright ridge crease should lighten 120 -> {ridge:?}"
        );
        // Displaced valley at col=1 (x = 10 + 10 + 12 = 32, y = 29 - 5 = 24) is darkened (shade +0.65).
        let valley = px_at(&drawn, 32, 24);
        assert!(
            valley[0] > 0 && valley[0] < 75,
            "{tier:?}: dark valley crease should darken 120 -> {valley:?}"
        );
        // Displaced right overhang (x=56, y=34) extends past original frame.right()=50.
        assert!(
            px_at(&drawn, 56, 34)[0] > 100,
            "{tier:?}: displaced right pleat extends past original bounds"
        );

        // Cross-tier parity against Tier 0 CPU (allowing only triangle-edge rasterization pixels).
        let differing = drawn
            .as_chunks::<4>()
            .0
            .iter()
            .zip(cpu_deformed.as_chunks::<4>().0)
            .filter(|(a, b)| a.iter().zip(b.iter()).any(|(p, q)| p.abs_diff(*q) > 2))
            .count();
        assert!(
            differing <= 120,
            "{tier:?}: pleated deform differs from CPU at {differing} pixels"
        );

        // Every accessibility override suppresses the bend and restores the plain unbent window.
        for setting in [
            overrides(false, true, false),
            overrides(false, false, true),
            overrides(true, false, false),
        ] {
            let mut suppressed = renderer(tier, setting);
            let restored = render_with(&mut suppressed, vec![mesh_node.clone()]);
            let (diff, x, y) = largest_difference(&restored, &expected_plain, viewport[0]);
            assert!(
                diff <= 2,
                "{tier:?} {setting:?}: suppressed deform must restore plain window (diff {diff} at {x},{y})"
            );
            let (diff_cpu, x, y) = largest_difference(&restored, &cpu_plain, viewport[0]);
            assert!(
                diff_cpu <= 2,
                "{tier:?} {setting:?}: suppressed deform matches CPU plain (diff {diff_cpu} at {x},{y})"
            );
        }
    }
}

/// Custom theme `WindowEffect` WGSL shader: swaps R/B inside the window's own rectangle
/// (`mp.window_rect`) and paints a halo across the outer margin without clipping, in the colour
/// its author wrote into the last four uniforms.
fn custom_window_effect_halo_wgsl() -> String {
    format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            let inner = mp.window_rect;\n\
            let span = max(inner.zw - inner.xy, vec2<f32>(1e-5));\n\
            let win_uv = (v.uv - inner.xy) / span;\n\
            if win_uv.x >= 0.0 && win_uv.y >= 0.0 && win_uv.x <= 1.0 && win_uv.y <= 1.0 {{\n\
                let src = load_input0(win_uv * mp.input0_size.xy);\n\
                return vec4<f32>(src.b, src.g, src.r, src.a);\n\
            }}\n\
            return mp.params[3];\n\
        }}\n",
        crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
    )
}

#[test]
fn custom_window_effect_wgsl_transforms_surface_draws_margin_halo_and_falls_back_across_all_tiers()
{
    let viewport = [80, 64];
    let frame = RectF::new(20.0, 16.0, 40.0, 30.0);
    let margin = [6.0, 6.0, 6.0, 6.0];
    let shader_id = ShaderId(0x5eed_c001);
    let wgsl = custom_window_effect_halo_wgsl();
    let mut uniforms = [0.0; 16];
    uniforms[12..].copy_from_slice(&[1.0, 0.75, 0.1, 0.8]);
    let pass = super::window_effect_node(shader_id, frame, margin, WINDOW, uniforms, false, 1);
    let ctx = FrameEvalContext {
        transition_frames: BTreeMap::from([(WINDOW.0, frame)]),
        ..FrameEvalContext::default()
    };
    let plain = plain_window_stand_in(&pass, &ctx.transition_frames)
        .expect("custom window effect provides plain stand-in");
    match &plain {
        NodeKind::ExternalSurface {
            bounds, surface_id, ..
        } => {
            assert_eq!(*surface_id, WINDOW);
            assert!((bounds.x - frame.x).abs() < 1e-4, "{bounds:?} vs {frame:?}");
            assert!((bounds.y - frame.y).abs() < 1e-4, "{bounds:?} vs {frame:?}");
            assert!(
                (bounds.width - frame.width).abs() < 1e-4,
                "{bounds:?} vs {frame:?}"
            );
            assert!(
                (bounds.height - frame.height).abs() < 1e-4,
                "{bounds:?} vs {frame:?}"
            );
        }
        other => panic!("expected ExternalSurface stand-in, got {other:?}"),
    }

    // Distinct red-dominant client surface (220, 60, 30, 255) -> swapped to (30, 60, 220, 255).
    let client_rgba = [220u8, 60, 30, 255].repeat(40 * 30);
    let render_frame = |r: &mut SceneRenderer, nodes: Vec<NodeKind>| {
        r.register_external_surface(
            WINDOW,
            40,
            30,
            client_rgba.clone(),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
        r.invalidate_frame();
        r.render_scene(&scene(nodes), &ctx, viewport).unwrap()
    };
    let px_at = |buf: &[u8], x: usize, y: usize| -> [u8; 4] {
        let i = (y * viewport[0] as usize + x) * 4;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };

    let mut cpu_r = cpu(AccessibilityOverrides::default());
    cpu_r
        .register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
        .unwrap();
    let cpu_effect = render_frame(&mut cpu_r, vec![pass.clone()]).pixels;
    let cpu_plain = render_frame(&mut cpu_r, vec![plain.clone()]).pixels;

    for tier in TIERS {
        let mut r = renderer(tier, AccessibilityOverrides::default());
        r.register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
            .unwrap();
        let frame_out = render_frame(&mut r, vec![pass.clone()]);
        let drawn = &frame_out.pixels;

        // Interior pixel (x=40, y=30) was R/B swapped from (220, 60, 30) to (30, 60, 220).
        let center = px_at(drawn, 40, 30);
        assert!(
            center[0] <= 34 && center[1].abs_diff(60) <= 4 && center[2] >= 216,
            "{tier:?}: interior pixel not channel-swapped: {center:?}"
        );
        // Margin halo outside window edge (x=17, y=30 -> 3px left of frame.x=20) shows amber glow
        // over black background (~[204, 153, 20, 255]).
        let halo = px_at(drawn, 17, 30);
        assert!(
            halo[0] > 180 && halo[1] > 130 && halo[2] < 40,
            "{tier:?}: margin halo missing outside window edge: {halo:?}"
        );
        // Far outside margin (x=2, y=2) stays black background.
        assert_eq!(px_at(drawn, 2, 2)[0..3], [0, 0, 0]);

        // Cross-tier parity with Tier 0 CPU (running via cpu_eval with no cpu_hook!).
        let (diff, x, y) = largest_difference(drawn, &cpu_effect, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?}: custom WindowEffect differs from CPU by {diff} at ({x},{y})"
        );

        // Unregistering the custom shader must fall back to plain un-margined window (never vanish).
        r.unregister_material_shader(shader_id);
        let unregistered = render_frame(&mut r, vec![pass.clone()]).pixels;
        let (diff, x, y) = largest_difference(&unregistered, &cpu_plain, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?}: unregistered custom WindowEffect must draw plain window (diff {diff} at {x},{y})"
        );
        assert_eq!(
            px_at(&unregistered, 17, 30)[0..3],
            [0, 0, 0],
            "{tier:?}: margin cleared on plain fallback"
        );

        // Every accessibility override and Low quality budget must fall back to plain window.
        r.register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
            .unwrap();
        for setting in [
            overrides(false, false, true),
            overrides(true, false, false),
            overrides(false, true, false),
        ] {
            r.set_accessibility(setting);
            let suppressed = render_frame(&mut r, vec![pass.clone()]).pixels;
            let (diff, x, y) = largest_difference(&suppressed, &cpu_plain, viewport[0]);
            assert!(
                diff <= 2,
                "{tier:?} {setting:?}: suppressed custom WindowEffect must draw plain window (diff {diff} at {x},{y})"
            );
        }
        r.set_accessibility(AccessibilityOverrides::default());
        r.set_quality_level(crate::QualityLevel::Low);
        let low_q = render_frame(&mut r, vec![pass.clone()]).pixels;
        let (diff, x, y) = largest_difference(&low_q, &cpu_plain, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?} QualityLevel::Low: custom WindowEffect must draw plain window (diff {diff} at {x},{y})"
        );
    }

    // Background pipeline build on Vulkan & GLES3: draws plain window while compiling, wakes once
    // ready, then draws transformed pixels + halo.
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        let (mut background, release) =
            held_background_renderer(tier, SceneRendererConfig::default());
        let (woken_tx, woken) = std::sync::mpsc::channel::<()>();
        let woken_tx = std::sync::Mutex::new(woken_tx);
        background.set_pipeline_waker(Some(std::sync::Arc::new(move || {
            let _ = woken_tx.lock().unwrap().send(());
        })));
        background
            .register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
            .unwrap();
        background
            .register_external_surface(
                WINDOW,
                40,
                30,
                client_rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();

        let building = background
            .render_scene(&scene(vec![pass.clone()]), &ctx, viewport)
            .unwrap();
        assert!(building.waits_for_pipelines && !building.has_active_animations);
        let (diff, x, y) = largest_difference(&building.pixels, &cpu_plain, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?}: building custom WindowEffect must draw plain window (diff {diff} at {x},{y})"
        );

        release.send(()).unwrap();
        woken.recv().unwrap();
        let ready = background
            .render_scene(&scene(vec![pass.clone()]), &ctx, viewport)
            .unwrap();
        assert!(!ready.waits_for_pipelines);
        let (diff, x, y) = largest_difference(&ready.pixels, &cpu_effect, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?}: ready custom WindowEffect must match CPU (diff {diff} at {x},{y})"
        );
    }
}

/// A window 48 x 32 logical pixels large drawn through `pass`, inside groups scaled by each of
/// `scales` from the outermost in, the innermost standing at `origin`.
fn scaled_window_scene(pass: NodeKind, scales: &[f32], origin: [f32; 2]) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(42));
    let leaf = NodeId(scales.len() as u64 + 1);
    tree.upsert_node(SceneNode::new(leaf, pass)).unwrap();
    for (depth, scale) in scales.iter().enumerate().rev() {
        let placed = if depth + 1 == scales.len() {
            Transform3D::translation(origin[0], origin[1], 0.0)
        } else {
            Transform3D::IDENTITY
        };
        tree.upsert_node(SceneNode::new(
            NodeId(depth as u64 + 1),
            NodeKind::Group {
                transform: placed.then(Transform3D::scale(*scale, *scale, 1.0)),
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: vec![NodeId(depth as u64 + 2)],
            },
        ))
        .unwrap();
    }
    tree.set_root(Some(NodeId(1))).unwrap();
    tree
}

/// On a display at 200%, and while the window is itself scaled on its way, every tier draws an
/// effect by the window's own logical size: its bands, grains and front keep their measures and
/// its margin scales with the window, as the compositor's own renderer draws it. Drawing it at
/// the size shown instead would change the pattern.
#[test]
fn a_window_material_is_measured_in_logical_pixels_at_every_scale_on_every_tier() {
    let size = [48.0_f32, 32.0];
    let frame = RectF::new(0.0, 0.0, size[0], size[1]);
    let viewport = [200, 220];
    let surface = [70_u8, 130, 210, 255].repeat(48 * 32);
    let prepared = |tier| {
        let mut renderer = renderer(tier, AccessibilityOverrides::default());
        renderer
            .register_external_surface(
                WINDOW,
                48,
                32,
                surface.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        renderer
    };
    for scales in [vec![2.0], vec![2.0, 0.7]] {
        for (effect, is_burn) in [
            (shipped_window_material("paper", "window_open"), false),
            (shipped_window_material("sci-fi", "window_open"), false),
            (shipped_window_material("paper", "window_close"), true),
        ] {
            let label = format!("{} at {scales:?}", effect.label);
            let top = effect.margin[1];
            let origin = [24.0, (top + 8.0).min(70.0)];
            let ctx = window_context(frame, 12.0, 0.55);
            let mut cpu = prepared(RenderTier::Cpu);
            let pass = window_pass(&mut cpu, &effect, frame);
            let tree = scaled_window_scene(pass.clone(), &scales, origin);
            let expected = cpu.render_scene(&tree, &ctx, viewport).unwrap().pixels;
            assert!(
                expected
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|px| px[0] > 0 || px[1] > 0 || px[2] > 0),
                "{label}: scaled window effect draws visible pixels"
            );

            for tier in [RenderTier::Gles3, RenderTier::Vulkan] {
                let mut gpu = prepared(tier);
                window_pass(&mut gpu, &effect, frame);
                let got = gpu.render_scene(&tree, &ctx, viewport).unwrap();
                assert!(!got.waits_for_pipelines, "{label} on {tier:?}");
                let apart = pixels_apart(&got.pixels, &expected);
                assert!(apart <= 16, "{label} on {tier:?}: {apart} pixels apart");
                if is_burn {
                    let mut later = ctx.clone();
                    later.transition_time_seconds.insert(WINDOW.0, 3.25);
                    let next = gpu.render_scene(&tree, &later, viewport).unwrap();
                    assert!(!next.reused_idle_frame, "{label} on {tier:?}");
                    assert_ne!(
                        next.pixels, got.pixels,
                        "{label} on {tier:?}: its own clock moves the flames"
                    );
                }
            }
        }
    }
}

/// The fire costs more than any other role's shader may, and still burns at every quality level
/// that draws materials at all; below those the window is drawn plain.
#[test]
fn a_costly_window_material_runs_at_every_level_that_draws_materials() {
    let effect = shipped_window_material("paper", "window_close");
    let top = effect.margin[1];
    let frame = RectF::new(22.0, top + 4.0, 40.0, 30.0);
    let viewport = [84, (top + 40.0) as u32];
    let mut renderer = cpu(AccessibilityOverrides::default());
    let node = window_pass(&mut renderer, &effect, frame);
    assert!(
        crate::wgsl::validate_and_compile_with_policy(
            &effect.wgsl,
            &ShaderPolicy::theme_material()
        )
        .is_err(),
        "any other role refuses a shader this costly"
    );
    let tier = renderer
        .material_shaders()
        .get(effect.shader_id)
        .unwrap()
        .compiled
        .cost
        .quality_tier;
    assert_eq!(tier, ShaderQualityClass::Excessive);
    let burning = draw_window(&mut renderer, &node, frame, viewport, 0.7, 0.62);
    let mut plain = plain_window_stand_in(&node, &BTreeMap::from([(WINDOW.0, frame)])).unwrap();
    if let NodeKind::ExternalSurface { source_rect, .. } = &mut plain {
        *source_rect = RectF::new(0.0, 0.0, 40.0, 30.0);
    }
    let shown_plain = draw(&mut renderer, vec![plain], viewport, 0.7, 0.62);
    assert!(largest_difference(&burning, &shown_plain, viewport[0]).0 > 60);
    for level in [
        crate::QualityLevel::Ultra,
        crate::QualityLevel::High,
        crate::QualityLevel::Medium,
        crate::QualityLevel::Low,
        crate::QualityLevel::Minimal,
    ] {
        renderer.set_quality_level(level);
        let drawn = draw_window(&mut renderer, &node, frame, viewport, 0.7, 0.62);
        let expected = if level.budget().allow_material_passes {
            &burning
        } else {
            &shown_plain
        };
        assert_eq!(&drawn, expected, "{level:?}");
    }
}

/// A window effect the CPU tier cannot finish within the work one pass may take shows the window
/// as it is, whole and in its place, never the part it had drawn.
#[test]
fn a_window_material_out_of_work_on_the_cpu_draws_the_plain_window() {
    use crate::wgsl::cpu_eval::PASS_WORK_ALLOWANCE;
    let effect = shipped_window_material("paper", "window_close");
    let top = effect.margin[1];
    let frame = RectF::new(22.0, top + 4.0, 40.0, 30.0);
    let viewport = [84, (top + 40.0) as u32];
    let mut renderer = cpu(AccessibilityOverrides::default());
    let node = window_pass(&mut renderer, &effect, frame);
    let plain = plain_window_stand_in(&node, &BTreeMap::from([(WINDOW.0, frame)])).unwrap();
    let shown_plain = draw(&mut renderer, vec![plain], viewport, 0.7, 0.62);
    let whole = draw_window(&mut renderer, &node, frame, viewport, 0.7, 0.62);
    assert_ne!(whole, shown_plain, "with work to spare the fire burns");

    // It gives out among the flames: some of the pass is drawn by then, most of it is not.
    let all = PASS_WORK_ALLOWANCE.replace(200_000);
    let short = draw_window(&mut renderer, &node, frame, viewport, 0.7, 0.62);
    PASS_WORK_ALLOWANCE.set(all);
    assert_eq!(short, shown_plain);
    let again = draw_window(&mut renderer, &node, frame, viewport, 0.7, 0.62);
    assert_eq!(again, whole, "the next frame with enough work burns again");
}

/// A window effect's clock is its transition's, and stands at 0 unless its material declares
/// `uses_clock`, as any other material's does.
#[test]
fn a_window_material_reads_its_clock_only_when_it_declares_one() {
    let wgsl = format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            return vec4<f32>(min(mp.time.x * 0.25, 1.0), 0.0, 0.0, 1.0);\n\
        }}\n",
        crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
    );
    let shader_id = ShaderId(0x5eb5_0000_0000_7104);
    let frame = RectF::new(4.0, 4.0, 40.0, 30.0);
    let viewport = [48, 38];
    let node = super::window_effect_node(shader_id, frame, [0.0; 4], WINDOW, [0.0; 16], false, 1);
    let red_at_window = |declared: bool| {
        let mut renderer = cpu(AccessibilityOverrides::default());
        register_window_shader(&mut renderer, shader_id, &wgsl);
        renderer.set_material_clock_allowed(shader_id, declared);
        let pixels = draw_window(&mut renderer, &node, frame, viewport, 2.0, 0.5);
        pixels[((20 * viewport[0] + 20) * 4) as usize]
    };
    assert_eq!(
        red_at_window(false),
        0,
        "a clock it did not declare stands at 0"
    );
    assert!(
        red_at_window(true) > 100,
        "a declared clock runs with the transition"
    );
}

/// When a margined morph `MaterialPass` (or combined `Deform`+`WindowEffect`) degrades to a plain
/// `ExternalSurface` or `Deform`-only stand-in (unready pipeline, quality shedding, accessibility
/// suppression, unregistered shader, or CPU work-cap fallback), its clip tightens to
/// `frame * reach` in world space so pixels past `reach` inside the expanded margin clip never
/// leak and visible pixels are never squashed. Meanwhile `window_effect_only_stand_in` keeps its
/// shader and expanded margin halo intact.
#[test]
fn margined_morph_stand_in_tightens_clip_without_squashing() {
    use crate::wgsl::cpu_eval::PASS_WORK_ALLOWANCE;
    use seeddesk_scene::{ClipShape, CornerSpec};

    let shader_id = ShaderId(0x5eb5_0000_0000_7199);
    let wgsl = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let inner_min = mp.window_rect.xy;
    let inner_max = mp.window_rect.zw;
    let inner_size = max(inner_max - inner_min, vec2<f32>(1e-5));
    let point = (v.uv - inner_min) / inner_size;
    let reach = clamp(mp.window_size.zw, vec2<f32>(0.0), vec2<f32>(1.0));
    if all(point >= vec2<f32>(0.0)) && all(point <= vec2<f32>(1.0)) {{
        if any(point > reach) {{
            return vec4<f32>(0.0, 0.0, 0.0, 0.0);
        }}
        let c = load_input0(point * mp.input0_size.xy);
        return vec4<f32>(c.rgb, 1.0);
    }}
    return vec4<f32>(0.0, 0.85, 0.0, 1.0);
}}
"
    );

    let frame = RectF::new(20.0, 20.0, 40.0, 30.0);
    let margin = [12.0, 12.0, 16.0, 12.0];
    let reach = [0.5_f32, 0.6_f32]; // visible window rect: [20..40, 20..38]
    let strict_morph_clip = RectF::new(20.0, 20.0, 20.0, 18.0);
    let expanded_morph_clip = RectF::new(
        strict_morph_clip.x - margin[0],
        strict_morph_clip.y - margin[1],
        strict_morph_clip.width + margin[0] + margin[2],
        strict_morph_clip.height + margin[1] + margin[3],
    );
    let viewport = [80, 72];

    // Spatially distinct gradient across the 40x30 client surface so any squashing shifts RGB.
    let mut client_rgba = Vec::with_capacity(40 * 30 * 4);
    for y in 0..30u32 {
        for x in 0..40u32 {
            client_rgba.extend_from_slice(&[(x * 6 + 10) as u8, (y * 8 + 10) as u8, 200, 255]);
        }
    }

    let clipped_scene = |leaf: SceneNode, transform: Transform3D, clip: ClipShape| -> SceneTree {
        let mut tree = SceneTree::new(SceneId(0x0E1F_00F3));
        tree.upsert_node(leaf).unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(2),
            NodeKind::Group {
                transform,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: vec![NodeId(10)],
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: Some(clip),
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: vec![NodeId(2)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        tree
    };

    let pass = super::window_effect_node(shader_id, frame, margin, WINDOW, [0.0; 16], false, 1);
    let pass_tree = clipped_scene(
        SceneNode::new(NodeId(10), pass.clone()),
        Transform3D::IDENTITY,
        ClipShape::Rect(expanded_morph_clip),
    );
    let plain_ground_truth_tree = clipped_scene(
        SceneNode::new(
            NodeId(10),
            NodeKind::ExternalSurface {
                bounds: frame,
                surface_id: WINDOW,
                buffer_id: 0,
                source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                opacity: 1.0,
                color_description_id: None,
            },
        ),
        Transform3D::IDENTITY,
        ClipShape::Rect(strict_morph_clip),
    );
    let ctx = FrameEvalContext {
        transition_frames: BTreeMap::from([(WINDOW.0, frame)]),
        transition_morph_reach: BTreeMap::from([(WINDOW.0, reach)]),
        ..FrameEvalContext::default()
    };

    let px_at = |buf: &[u8], x: usize, y: usize| -> [u8; 4] {
        let i = (y * viewport[0] as usize + x) * 4;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };

    let mut truth_r = cpu(AccessibilityOverrides::default());
    truth_r
        .register_external_surface(
            WINDOW,
            40,
            30,
            client_rgba.clone(),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
    let expected_plain = truth_r
        .render_scene(&plain_ground_truth_tree, &ctx, viewport)
        .unwrap()
        .pixels;
    // Sanity-check ground truth: unsquashed interior pixel at (30, 28) maps to texel (10, 8),
    // while pixels past `reach` inside expanded_morph_clip stay black background.
    assert_eq!(px_at(&expected_plain, 30, 28), [70, 74, 200, 255]);
    assert_eq!(px_at(&expected_plain, 46, 28)[0..3], [0, 0, 0]);
    assert_eq!(px_at(&expected_plain, 28, 42)[0..3], [0, 0, 0]);

    // 1. Quality shedding, accessibility suppression, unregistered shader, and zero-reach clip
    //    across ALL 3 tiers (CPU, GLES3, Vulkan).
    for tier in TIERS {
        let mut r = renderer(tier, AccessibilityOverrides::default());
        r.register_external_surface(
            WINDOW,
            40,
            30,
            client_rgba.clone(),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();

        // Unregistered shader fallback.
        let unreg = r.render_scene(&pass_tree, &ctx, viewport).unwrap().pixels;
        let (diff, x, y) = largest_difference(&unreg, &expected_plain, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?}: unregistered margined morph must clip to reach without squashing (diff {diff} at {x},{y})"
        );
        assert_eq!(px_at(&unreg, 46, 28)[0..3], [0, 0, 0]);
        assert_eq!(px_at(&unreg, 28, 42)[0..3], [0, 0, 0]);

        r.register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
            .unwrap();
        r.set_material_window_effect_role(shader_id, true);

        // Quality-budget shedding (`QualityLevel::Low` drops material passes).
        r.set_quality_level(crate::QualityLevel::Low);
        let low_q = r.render_scene(&pass_tree, &ctx, viewport).unwrap().pixels;
        let (diff, x, y) = largest_difference(&low_q, &expected_plain, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?}: QualityLevel::Low margined morph fallback leaked margin or squashed (diff {diff} at {x},{y})"
        );
        r.set_quality_level(crate::QualityLevel::Ultra);

        // Accessibility suppression (`screen_effects_off`, `high_contrast`, `reduce_motion`).
        for setting in [
            overrides(false, false, true),
            overrides(true, false, false),
            overrides(false, true, false),
        ] {
            r.set_accessibility(setting);
            let supp = r.render_scene(&pass_tree, &ctx, viewport).unwrap().pixels;
            let (diff, x, y) = largest_difference(&supp, &expected_plain, viewport[0]);
            assert!(
                diff <= 2,
                "{tier:?} {setting:?}: suppressed margined morph fallback failed (diff {diff} at {x},{y})"
            );
        }
        r.set_accessibility(AccessibilityOverrides::default());

        // Zero-reach axis (`reach = [1.0, 0.0]`, e.g. morph clip above SSD client bounds) draws 0
        // client pixels on fallback even inside the expanded margin clip.
        r.set_quality_level(crate::QualityLevel::Low);
        let mut zero_ctx = ctx.clone();
        zero_ctx.transition_morph_reach.insert(WINDOW.0, [1.0, 0.0]);
        let zero_pixels = r
            .render_scene(&pass_tree, &zero_ctx, viewport)
            .unwrap()
            .pixels;
        assert!(
            zero_pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0),
            "{tier:?}: zero reach_y on fallback must draw zero window pixels"
        );
    }

    // 2. Unready shader (`PipelineReadiness::Building`) on Vulkan & GLES3 clips cleanly while
    //    building, then renders its green margin halo + masked window once compiled.
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        let (mut bg, release) = held_background_renderer(tier, SceneRendererConfig::default());
        let (woken_tx, woken) = std::sync::mpsc::channel::<()>();
        let woken_tx = std::sync::Mutex::new(woken_tx);
        bg.set_pipeline_waker(Some(std::sync::Arc::new(move || {
            let _ = woken_tx.lock().unwrap().send(());
        })));
        bg.register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
            .unwrap();
        bg.set_material_window_effect_role(shader_id, true);
        bg.register_external_surface(
            WINDOW,
            40,
            30,
            client_rgba.clone(),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();

        let building = bg.render_scene(&pass_tree, &ctx, viewport).unwrap();
        assert!(building.waits_for_pipelines);
        let (diff, x, y) = largest_difference(&building.pixels, &expected_plain, viewport[0]);
        assert!(
            diff <= 2,
            "{tier:?}: Building stand-in must clip strictly to reach without squashing (diff {diff} at {x},{y})"
        );
        assert_eq!(px_at(&building.pixels, 46, 28)[0..3], [0, 0, 0]);
        assert_eq!(px_at(&building.pixels, 28, 42)[0..3], [0, 0, 0]);

        release.send(()).unwrap();
        woken.recv().unwrap();
        let ready = bg.render_scene(&pass_tree, &ctx, viewport).unwrap();
        assert!(!ready.waits_for_pipelines);
        // Margin halo outside window edge at (12, 28) is now painted bright green by the shader.
        let halo = px_at(&ready.pixels, 12, 28);
        assert!(
            halo[1] > 180 && halo[0] < 20 && halo[2] < 20,
            "{tier:?}: ready morph shader must draw margin halo, got {halo:?}"
        );
        // Past reach inside window frame remains masked by the shader.
        assert_eq!(px_at(&ready.pixels, 46, 28)[0..3], [0, 0, 0]);
    }

    // 3. CPU inline work-cap fallback (`tier0_cpu.rs::draw_plain_window_cpu`) clips strictly to
    //    morph_reach when an active shader exceeds `PASS_WORK_ALLOWANCE`.
    {
        let mut r = cpu(AccessibilityOverrides::default());
        r.register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
            .unwrap();
        r.set_material_window_effect_role(shader_id, true);
        r.register_external_surface(
            WINDOW,
            40,
            30,
            client_rgba.clone(),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
        let prev = PASS_WORK_ALLOWANCE.replace(100);
        let capped = r.render_scene(&pass_tree, &ctx, viewport).unwrap().pixels;
        PASS_WORK_ALLOWANCE.set(prev);
        let (diff, x, y) = largest_difference(&capped, &expected_plain, viewport[0]);
        assert!(
            diff <= 2,
            "CPU PASS_WORK_ALLOWANCE fallback must clip strictly to morph_reach (diff {diff} at {x},{y})"
        );
    }

    // 4. Scaled window (`scale_group`) inside a `ClipShape::RoundedRect` parent clip maps
    //    `frame * reach` through `world_transform` into world space without squashing.
    {
        let local_frame = RectF::new(0.0, 0.0, 40.0, 30.0);
        let scaled_pass =
            super::window_effect_node(shader_id, local_frame, margin, WINDOW, [0.0; 16], false, 1);
        let xform =
            Transform3D::translation(10.0, 10.0, 0.0).then(Transform3D::scale(0.5, 0.5, 1.0));
        // World window is [10..30, 10..25]; reach [0.5, 0.6] crops to [10..20, 10..19].
        let scaled_expanded_clip = RectF::new(4.0, 4.0, 24.0, 21.0);
        let scaled_tree = clipped_scene(
            SceneNode::new(NodeId(10), scaled_pass),
            xform,
            ClipShape::RoundedRect {
                rect: scaled_expanded_clip,
                corners: [CornerSpec::Radius(4.0); 4],
            },
        );
        let scaled_ctx = FrameEvalContext {
            transition_frames: BTreeMap::from([(WINDOW.0, local_frame)]),
            transition_morph_reach: BTreeMap::from([(WINDOW.0, reach)]),
            ..FrameEvalContext::default()
        };
        let scaled_truth_tree = clipped_scene(
            SceneNode::new(
                NodeId(10),
                NodeKind::ExternalSurface {
                    bounds: local_frame,
                    surface_id: WINDOW,
                    buffer_id: 0,
                    source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    opacity: 1.0,
                    color_description_id: None,
                },
            ),
            xform,
            ClipShape::Rect(RectF::new(10.0, 10.0, 10.0, 9.0)),
        );
        let scaled_truth = truth_r
            .render_scene(&scaled_truth_tree, &scaled_ctx, viewport)
            .unwrap()
            .pixels;
        for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
            let mut r = renderer(tier, AccessibilityOverrides::default());
            r.register_external_surface(
                WINDOW,
                40,
                30,
                client_rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
            let got = r
                .render_scene(&scaled_tree, &scaled_ctx, viewport)
                .unwrap()
                .pixels;
            let (diff, x, y) = largest_difference(&got, &scaled_truth, viewport[0]);
            assert!(
                diff <= 2,
                "{tier:?}: scaled stand-in must transform morph clip into world space (diff {diff} at {x},{y})"
            );
            assert_eq!(px_at(&got, 23, 14)[0..3], [0, 0, 0]);
        }
    }

    // 5. Combined `Deform`+`WindowEffect` fallbacks:
    //    - both suppressed -> plain ExternalSurface clipped to reach;
    //    - `Deform` suppressed + `WindowEffect` kept -> `window_effect_only_stand_in` keeps halo;
    //    - `Deform` active + `WindowEffect` shed -> `deform_only_stand_in` tightens clip to reach.
    {
        let flat_control = deform::ControlLattice {
            columns: 2,
            rows: 2,
            smooth: false,
            offsets: &[[0.0, 0.0]; 4],
            shade: &[],
        };
        let (mesh_kind, effect_pass) = deform::build_deformed_effect_mesh(
            flat_control,
            frame,
            frame,
            [1.0, 1.0],
            [frame.x, frame.y],
            [0.0, 0.0],
            WINDOW,
            deform::WindowEffectSpec {
                shader_id,
                uniforms: [0.0; 16],
                margin,
                unscaled_size: None,
                reads_backdrop: false,
                quality_cost: 1,
            },
        )
        .unwrap();
        let combined_tree = clipped_scene(
            SceneNode::new(NodeId(10), mesh_kind).with_surface_effect(effect_pass),
            Transform3D::IDENTITY,
            ClipShape::Rect(expanded_morph_clip),
        );
        for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
            let mut r = renderer(tier, AccessibilityOverrides::default());
            r.register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
                .unwrap();
            r.set_material_window_effect_role(shader_id, true);
            r.set_material_kept_under_reduce_motion(shader_id, true);
            r.register_external_surface(
                WINDOW,
                40,
                30,
                client_rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();

            // Both inactive -> plain ExternalSurface strictly clipped to reach.
            r.set_accessibility(overrides(false, false, true));
            let both_off = r
                .render_scene(&combined_tree, &ctx, viewport)
                .unwrap()
                .pixels;
            let (diff, x, y) = largest_difference(&both_off, &expected_plain, viewport[0]);
            assert!(
                diff <= 2,
                "{tier:?}: combined plain stand-in must clip strictly to reach (diff {diff} at {x},{y})"
            );

            // `Deform` suppressed (`reduce_motion`), `WindowEffect` kept ->
            // `window_effect_only_stand_in` keeps shader + margin halo alive.
            r.set_accessibility(overrides(false, true, false));
            let effect_only = r
                .render_scene(&combined_tree, &ctx, viewport)
                .unwrap()
                .pixels;
            let halo = px_at(&effect_only, 12, 28);
            assert!(
                halo[1] > 180 && halo[0] < 20,
                "{tier:?}: window_effect_only_stand_in must preserve margin halo, got {halo:?}"
            );
            assert_eq!(px_at(&effect_only, 46, 28)[0..3], [0, 0, 0]);

            // `Deform` active, `WindowEffect` shed (`QualityLevel::Low`) ->
            // `deform_only_stand_in` tightens clip so margin pixels past reach never leak.
            r.set_accessibility(AccessibilityOverrides::default());
            r.set_quality_level(crate::QualityLevel::Low);
            let deform_only = r
                .render_scene(&combined_tree, &ctx, viewport)
                .unwrap()
                .pixels;
            assert_eq!(
                px_at(&deform_only, 46, 28)[0..3],
                [0, 0, 0],
                "{tier:?}: deform_only_stand_in must not leak pixels past morph_reach"
            );
            assert_eq!(
                px_at(&deform_only, 28, 42)[0..3],
                [0, 0, 0],
                "{tier:?}: deform_only_stand_in must not leak rows past morph_reach"
            );
            let inside = px_at(&deform_only, 30, 28);
            assert!(
                inside[0].abs_diff(70) <= 4
                    && inside[1].abs_diff(74) <= 4
                    && inside[2].abs_diff(200) <= 4,
                "{tier:?}: deform_only_stand_in interior must remain unsquashed, got {inside:?}"
            );
        }
    }
}
