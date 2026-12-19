//! End-to-end tests of the 2.5D/3D mesh pass, PBR-lite lighting, custom
//! material passes and ping-pong simulation on every tier.
//!
//! Tier 2 runs on the machine's Vulkan adapter or Mesa's software lavapipe;
//! Tier 1 on headless EGL's OpenGL ES 3.0. The test environment provides
//! both (`config/host-requirements.json`), so neither is skipped.

use std::sync::Arc;

use seeddesk_scene::{
    ColorRgba, FillRule, FrameEvalContext, LightSource, MaterialInput, MaterialRef, NodeId,
    NodeKind, RectF, ResourceId, SceneId, SceneNode, SceneTree, ShaderId, StrokeCap, StrokeJoin,
    TileCacheHint, Transform3D, VectorFill, VectorStroke, Vertex3D,
};

use super::*;
use crate::effects::BuiltinEffect;
use crate::quality::{AccessibilityOverrides, QualityLevel};
use crate::test_support::{
    cpu, frame_px as px, gles, group_node as group_of, held_background_renderer, max_lsb_diff,
    on_first_use_config as config, render_to_gpu_target as render_gpu_target,
    single_leaf_scene as scene, solid_box, vulkan,
};
use crate::vector::{extrude_vector_to_mesh3d, AssetDecodeBudgets, ExtrudeOptions};
use crate::wgsl::ShaderPolicy;
use crate::{RenderTier, RenderedFrame, SceneRenderer};

const W: u32 = 64;
const H: u32 = 64;
const BACKGROUND: [u8; 4] = [0, 0, 0, 255];

fn brightness(p: [u8; 4]) -> u32 {
    u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])
}

fn extruded_square() -> (Vec<Vertex3D>, Vec<u32>) {
    let commands = seeddesk_scene::parse_svg_path("M0 0 H40 V40 H0 Z").unwrap();
    let mesh = extrude_vector_to_mesh3d(
        &commands,
        ExtrudeOptions::default(),
        &AssetDecodeBudgets::default(),
    )
    .unwrap();
    (mesh.vertices, mesh.indices)
}

fn front_light(intensity: f32) -> LightSource {
    LightSource::Directional {
        direction: [0.0, 0.0, -1.0],
        color: ColorRgba::WHITE,
        intensity,
    }
}

fn mesh_node(material: MaterialRef, lights: Vec<LightSource>) -> NodeKind {
    let (vertices, indices) = extruded_square();
    NodeKind::Mesh3D {
        bounds: RectF::new(0.0, 0.0, 40.0, 40.0),
        vertices,
        indices,
        material,
        lights,
    }
}

fn clay() -> MaterialRef {
    MaterialRef {
        base_color: ColorRgba([0.8, 0.55, 0.35, 1.0]),
        roughness: 0.45,
        metallic: 0.0,
        ..MaterialRef::default()
    }
}

fn flat_normal_map(normal: [f32; 3]) -> Vec<u8> {
    let texel = normal.map(|c| ((c * 0.5 + 0.5) * 255.0).round() as u8);
    (0..16)
        .flat_map(|_| [texel[0], texel[1], texel[2], 255])
        .collect()
}

/// Pixels inside one face in `reference`: their 3 × 3 neighbourhood is
/// covered and shades smoothly. That leaves out the silhouette and the edges
/// between faces, where a boundary pixel may go to either side by a
/// rasterizer's tie-breaking rule.
fn interior(reference: &RenderedFrame) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for y in 1..reference.height - 1 {
        for x in 1..reference.width - 1 {
            let centre = px(reference, x, y);
            let inside = (0..3).all(|dy| {
                (0..3).all(|dx| {
                    let n = px(reference, x + dx - 1, y + dy - 1);
                    n != BACKGROUND && (0..3).all(|c| n[c].abs_diff(centre[c]) <= 24)
                })
            });
            if inside {
                out.push((x, y));
            }
        }
    }
    out
}

fn max_diff_at(a: &[u8], b: &[u8], width: u32, pixels: &[(u32, u32)]) -> (u8, (u32, u32)) {
    let mut worst = (0u8, (0, 0));
    for &(x, y) in pixels {
        let at = ((y * width + x) * 4) as usize;
        for c in 0..4 {
            let d = a[at + c].abs_diff(b[at + c]);
            if d > worst.0 {
                worst = (d, (x, y));
            }
        }
    }
    worst
}

#[track_caller]
fn render_to_gpu_target(renderer: &mut SceneRenderer, tree: &SceneTree) -> Vec<u8> {
    render_gpu_target(renderer, tree, [W, H], wgpu::TextureFormat::Rgba8Unorm).1
}

#[test]
fn the_pbr_lite_mesh_shader_validates_into_spirv_and_glsl_es_300() {
    let compiled = compile_mesh_shader().expect("mesh shader validates");
    assert!(!compiled.spirv.is_empty());
    assert_eq!(compiled.spirv[0], 0x0723_0203, "SPIR-V magic number");
    let stages: Vec<u32> = compiled
        .glsl_es
        .iter()
        .map(|ep| ep.gl_shader_kind)
        .collect();
    assert!(stages.contains(&glow::VERTEX_SHADER));
    assert!(stages.contains(&glow::FRAGMENT_SHADER));
    for ep in &compiled.glsl_es {
        assert!(ep.source.starts_with("#version 300 es"), "{}", ep.source);
    }
    // Two textures at bindings 0 and 1, which the GLES tier binds to units 0 and 1.
    let fragment = compiled
        .glsl_es
        .iter()
        .find(|ep| ep.gl_shader_kind == glow::FRAGMENT_SHADER)
        .unwrap();
    assert!(fragment.source.contains("_group_1_binding_0_fs"));
    assert!(fragment.source.contains("_group_1_binding_1_fs"));
}

#[test]
fn a_two_d_aligned_mesh_lands_exactly_on_its_pixels() {
    let quad = NodeKind::Mesh3D {
        bounds: RectF::new(0.0, 0.0, 16.0, 8.0),
        vertices: [[0.0, 0.0], [16.0, 0.0], [0.0, 8.0], [16.0, 8.0]]
            .map(|[x, y]| Vertex3D {
                pos: [x, y, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
            })
            .to_vec(),
        indices: vec![0, 1, 2, 2, 1, 3],
        material: MaterialRef::solid(ColorRgba([1.0, 0.0, 0.0, 1.0])),
        lights: vec![],
    };
    let tree = scene(10, Transform3D::translation(8.0, 8.0, 0.0), quad);
    let mut renderers = vec![
        SceneRenderer::with_tier(RenderTier::Cpu, config(QualityLevel::Minimal)).unwrap(),
        SceneRenderer::with_tier(RenderTier::Vulkan, config(QualityLevel::Minimal)).unwrap(),
    ];
    renderers.push(
        SceneRenderer::with_tier(RenderTier::Gles3, config(QualityLevel::Minimal)).expect(
            "the test environment provides OpenGL ES 3 through EGL (config/host-requirements.json)",
        ),
    );
    for renderer in &mut renderers {
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [32, 32])
            .unwrap();
        for y in 0..32 {
            for x in 0..32 {
                let inside = (8..24).contains(&x) && (8..16).contains(&y);
                let expected = if inside { [255, 0, 0, 255] } else { BACKGROUND };
                assert_eq!(px(&frame, x, y), expected, "{:?} at ({x}, {y})", frame.tier);
            }
        }
    }
}

#[test]
fn front_faces_respond_to_a_directional_light_and_a_normal_map() {
    let place = Transform3D::translation(12.0, 12.0, 0.0);
    let ctx = FrameEvalContext::default();
    for mut renderer in [cpu(), vulkan()] {
        let lit = renderer
            .render_scene(
                &scene(20, place, mesh_node(clay(), vec![front_light(1.0)])),
                &ctx,
                [W, H],
            )
            .unwrap();
        let behind = LightSource::Directional {
            direction: [0.0, 0.0, 1.0],
            color: ColorRgba::WHITE,
            intensity: 1.0,
        };
        let back_lit = renderer
            .render_scene(
                &scene(21, place, mesh_node(clay(), vec![behind])),
                &ctx,
                [W, H],
            )
            .unwrap();
        let centre_lit = brightness(px(&lit, 32, 32));
        let centre_dark = brightness(px(&back_lit, 32, 32));
        assert!(
            centre_lit > centre_dark + 150,
            "{:?}: a light in front ({centre_lit}) must outshine one behind ({centre_dark})",
            lit.tier
        );
        assert!(
            centre_dark > 0,
            "the hemisphere ambient keeps an unlit face visible"
        );

        // A normal map tilting every normal 45° to the right turns the front
        // face away from the light: darker than the flat map.
        renderer
            .register_resource_texture(ResourceId(7), 4, 4, flat_normal_map([0.0, 0.0, 1.0]))
            .unwrap();
        renderer
            .register_resource_texture(
                ResourceId(8),
                4,
                4,
                flat_normal_map([
                    std::f32::consts::FRAC_1_SQRT_2,
                    0.0,
                    std::f32::consts::FRAC_1_SQRT_2,
                ]),
            )
            .unwrap();
        let mapped = |id| MaterialRef {
            normal_texture: Some(ResourceId(id)),
            ..clay()
        };
        let flat = renderer
            .render_scene(
                &scene(22, place, mesh_node(mapped(7), vec![front_light(1.0)])),
                &ctx,
                [W, H],
            )
            .unwrap();
        let tilted = renderer
            .render_scene(
                &scene(23, place, mesh_node(mapped(8), vec![front_light(1.0)])),
                &ctx,
                [W, H],
            )
            .unwrap();
        let flat_b = brightness(px(&flat, 32, 32));
        let tilted_b = brightness(px(&tilted, 32, 32));
        assert!(
            flat_b > tilted_b + 30,
            "{:?}: a tilted normal map ({tilted_b}) must shade darker than a flat one ({flat_b})",
            flat.tier
        );
    }
}

#[test]
fn moving_the_pointer_moves_a_pointer_bound_highlight_deterministically() {
    let light = LightSource::PointerBound {
        z_height: 24.0,
        color: ColorRgba::WHITE,
        intensity: 1.5,
        radius: 48.0,
    };
    let shiny = MaterialRef {
        roughness: 0.25,
        ..clay()
    };
    let tree = scene(
        30,
        Transform3D::translation(12.0, 12.0, 0.0),
        mesh_node(shiny, vec![light]),
    );
    let at = |x: f32, y: f32| FrameEvalContext {
        pointer_pos: [x, y],
        ..FrameEvalContext::default()
    };
    for mut renderer in [cpu(), vulkan()] {
        let left = renderer
            .render_scene(&tree, &at(18.0, 32.0), [W, H])
            .unwrap();
        let right = renderer
            .render_scene(&tree, &at(46.0, 32.0), [W, H])
            .unwrap();
        assert!(
            !right.reused_idle_frame,
            "a pointer move redraws a pointer-lit mesh"
        );
        let (l_at_left, l_at_right) =
            (brightness(px(&left, 18, 32)), brightness(px(&left, 46, 32)));
        let (r_at_left, r_at_right) = (
            brightness(px(&right, 18, 32)),
            brightness(px(&right, 46, 32)),
        );
        assert!(
            l_at_left > l_at_right + 60 && r_at_right > r_at_left + 60,
            "{:?}: the highlight follows the pointer ({l_at_left}/{l_at_right} then {r_at_left}/{r_at_right})",
            left.tier
        );
        let again = renderer
            .render_scene(&tree, &at(18.0, 32.0), [W, H])
            .unwrap();
        assert!(!again.reused_idle_frame);
        assert_eq!(again.pixels, left.pixels, "{:?}", left.tier);
    }
}

#[test]
fn a_closer_triangle_occludes_a_farther_one_drawn_after_it() {
    let quad = |x0: f32, z: f32, u: f32| {
        [[0.0, 0.0], [24.0, 0.0], [0.0, 24.0], [24.0, 24.0]].map(|[x, y]| Vertex3D {
            pos: [x0 + x, 8.0 + y, z],
            normal: [0.0, 0.0, 1.0],
            uv: [u, 0.5],
        })
    };
    let mut vertices = quad(8.0, 10.0, 0.25).to_vec();
    vertices.extend(quad(20.0, -10.0, 0.75));
    let indices = vec![0, 1, 2, 2, 1, 3, 4, 5, 6, 6, 5, 7];
    let mesh = NodeKind::Mesh3D {
        bounds: RectF::new(0.0, 0.0, 64.0, 64.0),
        vertices,
        indices,
        material: MaterialRef {
            albedo_texture: Some(ResourceId(3)),
            ..MaterialRef::solid(ColorRgba::WHITE)
        },
        lights: vec![front_light(1.0)],
    };
    let tree = scene(40, Transform3D::IDENTITY, mesh);
    for mut renderer in [cpu(), vulkan()] {
        renderer
            .register_resource_texture(ResourceId(3), 2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
            .unwrap();
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [48, 40])
            .unwrap();
        let overlap = px(&frame, 26, 20);
        let far_only = px(&frame, 40, 20);
        // Both quads face the same white light, so its highlight lifts every
        // channel alike; which texel shows decides which channel leads.
        assert!(
            overlap[0] > overlap[2] + 100,
            "{:?}: the near red quad wins the overlap: {overlap:?}",
            frame.tier
        );
        assert!(
            far_only[2] > far_only[0] + 100,
            "{:?}: the far blue quad shows where nothing is in front: {far_only:?}",
            frame.tier
        );
    }
}

fn parity_scene() -> SceneTree {
    let mut perspective = [0.0f32; 16];
    perspective[0] = 1.0;
    perspective[5] = 1.0;
    perspective[10] = 1.0;
    perspective[11] = -1.0 / 160.0;
    perspective[15] = 1.0;
    let place = Transform3D::translation(32.0, 32.0, 0.0)
        .then(Transform3D::from_cols_array(perspective))
        .then(Transform3D::rotation_y(0.55))
        .then(Transform3D::rotation_x(-0.35))
        .then(Transform3D::translation(-20.0, -20.0, 0.0));
    let material = MaterialRef {
        normal_texture: Some(ResourceId(11)),
        albedo_texture: Some(ResourceId(12)),
        roughness: 0.35,
        metallic: 0.2,
        ..clay()
    };
    let lights = vec![
        front_light(0.6),
        LightSource::Point {
            position: [8.0, 4.0, 40.0],
            color: ColorRgba([1.0, 0.85, 0.7, 1.0]),
            intensity: 0.9,
            radius: 0.0,
        },
        LightSource::PointerBound {
            z_height: 30.0,
            color: ColorRgba([0.6, 0.8, 1.0, 1.0]),
            intensity: 0.8,
            radius: 80.0,
        },
    ];
    scene(50, place, mesh_node(material, lights))
}

fn seed_parity_textures(renderer: &mut SceneRenderer) {
    let mut normals = Vec::new();
    let mut albedo = Vec::new();
    for y in 0..8u8 {
        for x in 0..8u8 {
            let nx = (f32::from(x) - 3.5) / 12.0;
            let ny = (f32::from(y) - 3.5) / 12.0;
            let nz = (1.0 - nx * nx - ny * ny).sqrt();
            normals.extend([nx, ny, nz].map(|c| ((c * 0.5 + 0.5) * 255.0).round() as u8));
            normals.push(255);
            albedo.extend([200 + x * 6, 180 + y * 8, 160, 255]);
        }
    }
    renderer
        .register_resource_texture(ResourceId(11), 8, 8, normals)
        .unwrap();
    renderer
        .register_resource_texture(ResourceId(12), 8, 8, albedo)
        .unwrap();
}

#[test]
fn vulkan_and_gles_match_the_cpu_mesh_rasterizer_within_four_lsb() {
    let tree = parity_scene();
    let ctx = FrameEvalContext {
        pointer_pos: [40.0, 24.0],
        ..FrameEvalContext::default()
    };
    let mut reference = cpu();
    seed_parity_textures(&mut reference);
    let expected = reference.render_scene(&tree, &ctx, [W, H]).unwrap();
    let inside = interior(&expected);
    assert!(
        inside.len() > 600,
        "the tilted block covers a good part of the viewport ({} interior pixels)",
        inside.len()
    );

    let mut vk = vulkan();
    seed_parity_textures(&mut vk);
    let frame = vk.render_scene(&tree, &ctx, [W, H]).unwrap();
    let (diff, at) = max_diff_at(&frame.pixels, &expected.pixels, W, &inside);
    assert!(
        diff <= 4,
        "Vulkan render_scene differs by {diff} LSB from the CPU at {at:?}"
    );

    let mut gl = gles();
    seed_parity_textures(&mut gl);
    let frame = gl.render_scene(&tree, &ctx, [W, H]).unwrap();
    let (diff, at) = max_diff_at(&frame.pixels, &expected.pixels, W, &inside);
    assert!(
        diff <= 4,
        "GLES3 differs by {diff} LSB from the CPU at {at:?}"
    );

    // The zero-copy path draws the same mesh into the caller's own target
    // (with the default context, so the pointer-bound light sits at the origin).
    let mut reference = cpu();
    seed_parity_textures(&mut reference);
    let expected = reference
        .render_scene(&tree, &FrameEvalContext::default(), [W, H])
        .unwrap();
    let inside = interior(&expected);
    let mut vk_target = vulkan();
    seed_parity_textures(&mut vk_target);
    let pixels = render_to_gpu_target(&mut vk_target, &tree);
    let (diff, at) = max_diff_at(&pixels, &expected.pixels, W, &inside);
    assert!(
        diff <= 4,
        "Vulkan render_scene_to_gpu_target differs by {diff} LSB from the CPU at {at:?}"
    );
}

fn accumulator_wgsl() -> String {
    format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let prev = load_input0(v.position.xy);
    return clamp(prev + mp.params[0], vec4<f32>(0.0), vec4<f32>(1.0));
}}
"
    )
}

const ACCUMULATOR: ShaderId = ShaderId(0x5eed_0001);

fn accumulator_scene() -> SceneTree {
    let mut uniforms = [0.0f32; 16];
    uniforms[..4].copy_from_slice(&[0.1, 0.05, 0.0, 1.0]);
    scene(
        60,
        Transform3D::IDENTITY,
        NodeKind::MaterialPass {
            bounds: RectF::new(8.0, 8.0, 32.0, 32.0),
            shader_id: ACCUMULATOR,
            uniforms,
            inputs: vec![MaterialInput::PingPong(1)],
            ping_pong_id: Some(1),
            quality_cost: 1,
        },
    )
}

fn with_accumulator(mut renderer: SceneRenderer) -> SceneRenderer {
    renderer
        .register_material_shader(
            ACCUMULATOR,
            &accumulator_wgsl(),
            ShaderPolicy::theme_material(),
        )
        .expect("the accumulator validates under the theme material policy");
    renderer
}

#[test]
fn a_custom_ping_pong_pass_accumulates_frame_over_frame_on_every_tier() {
    let tree = accumulator_scene();
    let ctx = FrameEvalContext::default();
    let mut renderers = vec![
        with_accumulator(cpu()),
        with_accumulator(vulkan()),
        with_accumulator(gles()),
    ];
    let mut per_tier = Vec::new();
    for renderer in &mut renderers {
        let frames: Vec<RenderedFrame> = (0..3)
            .map(|_| renderer.render_scene(&tree, &ctx, [W, H]).unwrap())
            .collect();
        let red: Vec<u8> = frames.iter().map(|f| px(f, 20, 20)[0]).collect();
        assert!(
            red[2] > red[1] && red[1] > red[0] && red[0] > 0,
            "{:?}: frame 3 exceeds frames 2 and 1: {red:?}",
            frames[0].tier
        );
        assert!(frames
            .iter()
            .all(|f| !f.reused_idle_frame && f.has_active_animations));
        assert_eq!(px(&frames[2], 50, 50), BACKGROUND);
        assert_eq!(renderer.ping_pong_iterations(1), Some(3));
        per_tier.push(red);
    }
    for red in &per_tier[1..] {
        for (a, b) in red.iter().zip(&per_tier[0]) {
            assert!(a.abs_diff(*b) <= 1, "{red:?} vs {:?}", per_tier[0]);
        }
    }
}

/// Verifies ping-pong accumulator state survives a mid-frame backdrop blur scratch-target
/// allocation failure and continues on the next frame instead of resetting.
#[test]
fn a_tier1_frame_failing_part_way_keeps_its_ping_pong_simulations() {
    let mut tree = accumulator_scene();
    tree.upsert_node(SceneNode::new(
        NodeId(3),
        NodeKind::BackdropBlur {
            bounds: RectF::new(40.0, 40.0, 16.0, 16.0),
            corners: [seeddesk_scene::CornerSpec::Square; 4],
            blur_radius: 2.0,
            tint: ColorRgba([1.0, 1.0, 1.0, 0.2]),
        },
    ))
    .unwrap();
    tree.upsert_node(SceneNode::new(
        NodeId(1),
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children: vec![NodeId(2), NodeId(3)],
        },
    ))
    .unwrap();
    let ctx = FrameEvalContext::default();
    let mut renderer = with_accumulator(gles());
    renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
    assert_eq!(renderer.ping_pong_iterations(1), Some(1));

    renderer
        .gles3_backend()
        .expect("Tier 1 is active")
        .fail_target_requests_after(Some(0));
    assert!(
        renderer.render_scene(&tree, &ctx, [W, H]).is_err(),
        "the blur's scratch target fails the frame after the pass ran"
    );
    renderer
        .gles3_backend()
        .expect("Tier 1 is active")
        .fail_target_requests_after(None);
    assert_eq!(
        renderer.ping_pong_iterations(1),
        Some(2),
        "the failed frame keeps the simulation it advanced"
    );
    assert_eq!(renderer.ping_pong_target_count(), 1);

    renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
    assert_eq!(
        renderer.ping_pong_iterations(1),
        Some(3),
        "the next frame carries the simulation on"
    );
}

/// Inner of two nested translucent groups fails to allocate its layer; verifies the next frame
/// allocates nothing (no leaked layer or dangling target binding).
#[test]
fn a_tier1_frame_failing_inside_a_group_layer_gives_the_layer_back() {
    let mut tree = SceneTree::new(SceneId(70));
    tree.upsert_node(solid_box(
        1,
        RectF::new(4.0, 4.0, 20.0, 20.0),
        [1.0, 0.0, 0.0, 1.0],
    ))
    .unwrap();
    tree.upsert_node(solid_box(
        2,
        RectF::new(12.0, 12.0, 20.0, 20.0),
        [0.0, 0.0, 1.0, 1.0],
    ))
    .unwrap();
    tree.upsert_node(solid_box(
        3,
        RectF::new(20.0, 20.0, 20.0, 20.0),
        [0.0, 1.0, 0.0, 1.0],
    ))
    .unwrap();
    tree.upsert_node(group_of(11, 0.5, vec![NodeId(2), NodeId(3)]))
        .unwrap();
    tree.upsert_node(group_of(10, 0.5, vec![NodeId(1), NodeId(11)]))
        .unwrap();
    tree.set_root(Some(NodeId(10))).unwrap();
    let ctx = FrameEvalContext::default();
    let mut renderer = gles();
    let first = renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
    let warm = renderer.texture_allocations();

    renderer.invalidate_frame();
    renderer
        .gles3_backend()
        .expect("Tier 1 is active")
        .fail_target_requests_after(Some(1));
    assert!(
        renderer.render_scene(&tree, &ctx, [W, H]).is_err(),
        "the inner layer fails the frame with the outer one open"
    );
    renderer
        .gles3_backend()
        .expect("Tier 1 is active")
        .fail_target_requests_after(None);

    renderer.invalidate_frame();
    let next = renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
    assert!(!next.reused_idle_frame);
    assert_eq!(next.pixels, first.pixels, "the next frame draws as before");
    assert_eq!(
        renderer.texture_allocations(),
        warm,
        "the open layer went back to the pool and the frame's target stayed"
    );
}

#[test]
fn a_tier1_custom_pass_failing_for_its_target_gives_its_converted_inputs_back() {
    let passthrough = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return load_input0(v.position.xy);
}}
"
    );
    let id = ShaderId(0x5eed_0004);
    let tree = scene(
        81,
        Transform3D::IDENTITY,
        NodeKind::MaterialPass {
            bounds: RectF::new(4.0, 4.0, 16.0, 16.0),
            shader_id: id,
            uniforms: [0.0; 16],
            inputs: vec![MaterialInput::Backdrop],
            ping_pong_id: None,
            quality_cost: 1,
        },
    );
    let ctx = FrameEvalContext::default();
    let mut renderer = gles();
    renderer
        .register_material_shader(id, &passthrough, ShaderPolicy::theme_material())
        .unwrap();
    renderer.render_scene(&tree, &ctx, [32, 32]).unwrap();
    let warm = renderer.texture_allocations();

    // The backdrop's conversion gets its target; the pass's own does not.
    renderer.invalidate_frame();
    renderer
        .gles3_backend()
        .expect("Tier 1 is active")
        .fail_target_requests_after(Some(1));
    assert!(renderer.render_scene(&tree, &ctx, [32, 32]).is_err());
    renderer
        .gles3_backend()
        .expect("Tier 1 is active")
        .fail_target_requests_after(None);

    renderer.invalidate_frame();
    renderer.render_scene(&tree, &ctx, [32, 32]).unwrap();
    assert_eq!(
        renderer.texture_allocations(),
        warm,
        "the converted backdrop went back to the pool"
    );
}

#[test]
fn a_mesh_in_a_translucent_group_layer_is_depth_tested_on_every_tier() {
    let quad = |x0: f32, z: f32, u: f32| {
        [[0.0, 0.0], [24.0, 0.0], [0.0, 24.0], [24.0, 24.0]].map(|[x, y]| Vertex3D {
            pos: [x0 + x, 8.0 + y, z],
            normal: [0.0, 0.0, 1.0],
            uv: [u, 0.5],
        })
    };
    let mut vertices = quad(8.0, 10.0, 0.25).to_vec();
    vertices.extend(quad(20.0, -10.0, 0.75));
    let mut tree = SceneTree::new(SceneId(41));
    tree.upsert_node(SceneNode::new(
        NodeId(2),
        NodeKind::Mesh3D {
            bounds: RectF::new(0.0, 0.0, 64.0, 64.0),
            vertices,
            indices: vec![0, 1, 2, 2, 1, 3, 4, 5, 6, 6, 5, 7],
            material: MaterialRef {
                albedo_texture: Some(ResourceId(3)),
                ..MaterialRef::solid(ColorRgba::WHITE)
            },
            lights: vec![front_light(1.0)],
        },
    ))
    .unwrap();
    tree.upsert_node(solid_box(
        3,
        RectF::new(2.0, 36.0, 8.0, 2.0),
        [0.0, 1.0, 0.0, 1.0],
    ))
    .unwrap();
    tree.upsert_node(group_of(1, 0.5, vec![NodeId(2), NodeId(3)]))
        .unwrap();
    tree.set_root(Some(NodeId(1))).unwrap();
    let ctx = FrameEvalContext::default();
    let mut reference: Option<RenderedFrame> = None;
    for mut renderer in [cpu(), gles(), vulkan()] {
        renderer
            .register_resource_texture(ResourceId(3), 2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
            .unwrap();
        let frame = renderer.render_scene(&tree, &ctx, [48, 40]).unwrap();
        let overlap = px(&frame, 26, 20);
        let far_only = px(&frame, 40, 20);
        assert!(
            overlap[0] > overlap[2] + 50,
            "{:?}: the near red quad wins the overlap: {overlap:?}",
            frame.tier
        );
        assert!(
            far_only[2] > far_only[0] + 50,
            "{:?}: the far blue quad shows where nothing is in front: {far_only:?}",
            frame.tier
        );
        let reference = reference.get_or_insert_with(|| frame.clone());
        for (x, y) in [(26, 20), (40, 20), (4, 37)] {
            let (a, b) = (px(&frame, x, y), px(reference, x, y));
            assert!(
                a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 4),
                "{:?} at ({x}, {y}): {a:?} vs Tier 0 {b:?}",
                frame.tier
            );
        }
    }
}

#[test]
fn tier1_ping_pong_targets_released_without_a_current_context_are_deleted_later() {
    let tree = accumulator_scene();
    let ctx = FrameEvalContext::default();
    let mut renderer = with_accumulator(gles());
    renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
    assert_eq!(renderer.ping_pong_target_count(), 1);

    let tier1 = |renderer: &SceneRenderer| {
        renderer
            .gles3_backend()
            .expect("Tier 1 is active")
            .unreleased_target_count()
    };
    renderer
        .gles3_backend()
        .expect("Tier 1 is active")
        .fail_make_current(true);
    renderer.reset_ping_pong(1);
    assert_eq!(renderer.ping_pong_target_count(), 0);
    assert_eq!(tier1(&renderer), 2, "both targets of the pair are kept");

    renderer
        .gles3_backend()
        .expect("Tier 1 is active")
        .fail_make_current(false);
    renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
    assert_eq!(tier1(&renderer), 0, "the next frame deletes them");
    assert_eq!(renderer.ping_pong_iterations(1), Some(1));
}

#[test]
fn each_output_keeps_its_own_ping_pong_simulation_of_a_shared_id() {
    // Simulates a mixed-size multi-monitor desktop sharing one simulation id: each output advances
    // its own buffers per frame without reallocating or reading the other's.
    let tree = accumulator_scene();
    let ctx = FrameEvalContext::default();
    let outputs = [(1u64, [64u32, 48u32]), (2u64, [96u32, 64u32])];
    let mut renderers = vec![
        with_accumulator(cpu()),
        with_accumulator(vulkan()),
        with_accumulator(gles()),
    ];
    for renderer in &mut renderers {
        let mut alone = with_accumulator(
            SceneRenderer::with_tier(renderer.active_tier(), config(QualityLevel::High)).unwrap(),
        );
        let expected: Vec<u8> = (0..3)
            .map(|_| px(&alone.render_scene(&tree, &ctx, [64, 48]).unwrap(), 20, 20)[0])
            .collect();
        let mut red = [Vec::new(), Vec::new()];
        for round in 1..=3u64 {
            for (slot, (key, viewport)) in outputs.iter().enumerate() {
                renderer.set_render_target_key(*key);
                let frame = renderer.render_scene(&tree, &ctx, *viewport).unwrap();
                assert!(!frame.reused_idle_frame && frame.has_active_animations);
                red[slot].push(px(&frame, 20, 20)[0]);
                assert_eq!(
                    renderer.ping_pong_iterations(1),
                    Some(round),
                    "{:?}: output {key} advanced once per frame it drew, kept across the other's",
                    frame.tier
                );
            }
        }
        assert_eq!(
            renderer.ping_pong_target_count(),
            2,
            "{:?}",
            renderer.active_tier()
        );
        for values in &red {
            assert_eq!(
                values,
                &expected,
                "{:?}: each output accumulates as if it were alone",
                renderer.active_tier()
            );
        }

        renderer.forget_render_target(2);
        assert_eq!(
            renderer.ping_pong_target_count(),
            1,
            "{:?}",
            renderer.active_tier()
        );
        renderer.set_render_target_key(1);
        assert_eq!(renderer.ping_pong_iterations(1), Some(3));
        renderer.set_render_target_key(2);
        assert_eq!(renderer.ping_pong_iterations(1), None);
    }
}

fn pointer_mark_wgsl() -> String {
    format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let away = abs(v.position.xy - mp.pointer.xy);
    let near = max(away.x, away.y) < 6.0 * mp.target_size.z;
    return select(vec4<f32>(0.0, 0.0, 1.0, 1.0), vec4<f32>(1.0, 0.0, 0.0, 1.0), near);
}}
"
    )
}

const POINTER_MARK: ShaderId = ShaderId(0x5eed_0103);

fn with_pointer_mark(tier: RenderTier, quality: QualityLevel) -> SceneRenderer {
    let mut renderer = SceneRenderer::with_tier(tier, config(quality)).unwrap();
    let verified = verify_material(&pointer_mark_wgsl());
    let hook: MaterialCpuHook = Arc::new(|fragment: &MaterialFragment<'_>| {
        let u = fragment.uniforms;
        let away = [0, 1].map(|i| (fragment.position[i] - u.pointer[i]).abs());
        if away[0].max(away[1]) < 6.0 * u.target_size[2] {
            [1.0, 0.0, 0.0, 1.0]
        } else {
            [0.0, 0.0, 1.0, 1.0]
        }
    });
    renderer
        .register_verified_material_shader(POINTER_MARK, &verified)
        .unwrap();
    renderer
        .set_material_shader_cpu_hook(POINTER_MARK, Some(hook))
        .unwrap();
    renderer
}

#[derive(Clone, Copy, Debug)]
struct Display {
    logical: RectF,
    scale: f32,
}

fn draw_pointer_mark(
    renderer: &mut SceneRenderer,
    ping_pong: bool,
    bounds: RectF,
    display: Display,
    pointer: [f32; 2],
) -> (RenderedFrame, [f32; 2]) {
    let Display { logical, scale } = display;
    let viewport = [
        (logical.width * scale).round() as u32,
        (logical.height * scale).round() as u32,
    ];
    let place = Transform3D::scale(scale, scale, 1.0)
        .then(Transform3D::translation(-logical.x, -logical.y, 0.0));
    let tree = scene(
        61,
        place,
        NodeKind::MaterialPass {
            bounds,
            shader_id: POINTER_MARK,
            uniforms: [0.0; 16],
            inputs: if ping_pong {
                vec![MaterialInput::PingPong(1)]
            } else {
                vec![MaterialInput::Backdrop]
            },
            ping_pong_id: ping_pong.then_some(1),
            quality_cost: 1,
        },
    );
    let at = [
        (pointer[0] - logical.x) * scale,
        (pointer[1] - logical.y) * scale,
    ];
    let ctx = FrameEvalContext {
        pointer_pos: at,
        ..FrameEvalContext::default()
    };
    (renderer.render_scene(&tree, &ctx, viewport).unwrap(), at)
}

fn assert_marked_at(frame: &RenderedFrame, at: [f32; 2], what: &str) {
    let (mut total, mut cx, mut cy) = (0.0f64, 0.0f64, 0.0f64);
    for y in 0..frame.height {
        for x in 0..frame.width {
            let red = f64::from(px(frame, x, y)[0]) / 255.0;
            total += red;
            cx += red * (f64::from(x) + 0.5);
            cy += red * (f64::from(y) + 0.5);
        }
    }
    assert!(total > 0.0, "{what}: no mark on the display");
    let centre = [cx / total, cy / total];
    for axis in 0..2 {
        assert!(
            (centre[axis] - f64::from(at[axis])).abs() <= 1.0,
            "{what}: the mark is at {centre:?}, the pointer at {at:?}"
        );
    }
    assert!(
        (total - 144.0).abs() <= 24.0,
        "{what}: the mark covers {total} pixels of a 12 x 12 mark"
    );
}

fn a_custom_pass_over_several_displays_shows_its_mark_at_the_pointer(tier: RenderTier) {
    let display = |x, y, width, height, scale| Display {
        logical: RectF::new(x, y, width, height),
        scale,
    };
    let displays = [
        display(0.0, 0.0, 124.0, 52.0, 1.75),
        display(0.0, 52.0, 120.0, 68.0, 2.0),
        display(120.0, 52.0, 120.0, 68.0, 1.0),
    ];
    let desktop = displays
        .iter()
        .fold(displays[0].logical, |all, d| all.union(d.logical));
    // A window's material straddling the second and third displays.
    let straddling = RectF::new(60.0, 60.0, 120.0, 50.0);
    // Simulations run at full size at High and half size at Medium.
    for quality in [QualityLevel::High, QualityLevel::Medium] {
        for ping_pong in [true, false] {
            let case = |what: &str| format!("{tier:?} {quality:?} ping-pong {ping_pong} {what}");
            let mut renderer = with_pointer_mark(tier, quality);
            for (key, shown) in displays.iter().enumerate() {
                renderer.set_render_target_key(key as u64 + 1);
                for part in [[0.25, 0.25], [0.5, 0.5], [0.75, 0.75]] {
                    let pointer = [
                        shown.logical.x + shown.logical.width * part[0],
                        shown.logical.y + shown.logical.height * part[1],
                    ];
                    let (frame, at) =
                        draw_pointer_mark(&mut renderer, ping_pong, desktop, *shown, pointer);
                    assert_marked_at(&frame, at, &case(&format!("{shown:?}")));
                }
            }
            for (key, pointer) in [(2, [100.0, 86.0]), (3, [140.0, 86.0])] {
                renderer.set_render_target_key(key as u64);
                let shown = displays[key - 1];
                let (frame, at) =
                    draw_pointer_mark(&mut renderer, ping_pong, straddling, shown, pointer);
                assert_marked_at(&frame, at, &case(&format!("straddling on {shown:?}")));
            }

            renderer.set_render_target_key(9);
            let single = display(0.0, 0.0, 120.0, 68.0, 2.0);
            let (frame, at) = draw_pointer_mark(
                &mut renderer,
                ping_pong,
                single.logical,
                single,
                [60.0, 34.0],
            );
            assert_marked_at(&frame, at, &case("a single display"));
            assert!(
                (0..frame.height).all(|y| (0..frame.width).all(|x| px(&frame, x, y) != BACKGROUND)),
                "{}",
                case("a single display is covered whole")
            );

            renderer.set_render_target_key(2);
            let (frame, _) = draw_pointer_mark(
                &mut renderer,
                ping_pong,
                RectF::new(130.0, 60.0, 80.0, 40.0),
                displays[1],
                [140.0, 80.0],
            );
            assert!(
                (0..frame.height).all(|y| (0..frame.width).all(|x| px(&frame, x, y) == BACKGROUND)),
                "{}",
                case("bounds on the next display")
            );
        }
    }
}

#[test]
fn a_custom_pass_over_several_displays_shows_its_mark_at_the_pointer_on_the_cpu_tier() {
    a_custom_pass_over_several_displays_shows_its_mark_at_the_pointer(RenderTier::Cpu);
}

#[test]
fn a_custom_pass_over_several_displays_shows_its_mark_at_the_pointer_on_gles() {
    a_custom_pass_over_several_displays_shows_its_mark_at_the_pointer(RenderTier::Gles3);
}

#[test]
fn a_custom_pass_over_several_displays_shows_its_mark_at_the_pointer_on_vulkan() {
    a_custom_pass_over_several_displays_shows_its_mark_at_the_pointer(RenderTier::Vulkan);
}

/// Pointer-blind shaders must receive origin (0, 0) regardless of pointer position; unmarked on the
/// same renderer, the shader sees the real pointer again.
#[test]
fn a_pointer_blind_material_is_never_told_where_the_pointer_is() {
    let display = Display {
        logical: RectF::new(0.0, 0.0, 120.0, 68.0),
        scale: 1.0,
    };
    let mut renderer = with_pointer_mark(RenderTier::Cpu, QualityLevel::High);
    let blind = std::collections::BTreeSet::from([POINTER_MARK]);
    renderer.set_material_input_limits(&std::collections::BTreeSet::new(), &blind);
    for pointer in [[30.0, 20.0], [90.0, 50.0]] {
        let (frame, _) = draw_pointer_mark(&mut renderer, false, display.logical, display, pointer);
        assert_eq!(
            px(&frame, 0, 0)[0],
            255,
            "the mark stands at the corner with the pointer at {pointer:?}"
        );
        let [x, y] = pointer.map(|v| v as u32);
        assert_eq!(
            px(&frame, x, y)[0],
            0,
            "no mark at the pointer at {pointer:?}"
        );
    }
    renderer.set_material_input_limits(
        &std::collections::BTreeSet::new(),
        &std::collections::BTreeSet::new(),
    );
    let (frame, at) =
        draw_pointer_mark(&mut renderer, false, display.logical, display, [60.0, 34.0]);
    assert_marked_at(&frame, at, "unmarked again");
}

fn evaluated_pass(inputs: Vec<MaterialInput>) -> (EvaluatedScene, EvaluatedNode) {
    let tree = scene(
        62,
        Transform3D::IDENTITY,
        NodeKind::MaterialPass {
            bounds: RectF::new(0.0, 0.0, 32.0, 32.0),
            shader_id: POINTER_MARK,
            uniforms: [0.0; 16],
            inputs,
            ping_pong_id: None,
            quality_cost: 1,
        },
    );
    let evaluated = tree.evaluate(&FrameEvalContext::default());
    let node = evaluated
        .nodes
        .iter()
        .find(|n| matches!(n.kind, NodeKind::MaterialPass { .. }))
        .expect("the scene holds the pass")
        .clone();
    (evaluated, node)
}

#[test]
fn a_screen_blind_material_is_planned_with_no_input() {
    let mut registry = CustomShaderRegistry::new();
    registry
        .register_verified(POINTER_MARK, &verify_material(&pointer_mark_wgsl()))
        .unwrap();
    let budget = QualityLevel::High.budget();
    let (_, node) = evaluated_pass(vec![MaterialInput::Backdrop]);
    let plan = plan_custom_pass(&node, &registry, budget, [64, 64]).expect("the pass runs");
    assert_eq!(plan.inputs, vec![MaterialInput::Backdrop]);

    let none = std::collections::BTreeSet::new();
    let marked = std::collections::BTreeSet::from([POINTER_MARK]);
    assert!(registry.set_input_limits(&marked, &none));
    let generation = registry.get(POINTER_MARK).unwrap().generation;
    let plan = plan_custom_pass(&node, &registry, budget, [64, 64]).expect("the pass runs");
    assert!(plan.inputs.is_empty(), "{:?}", plan.inputs);
    assert_eq!(
        registry.get(POINTER_MARK).unwrap().generation,
        generation,
        "a mark never rebuilds the shader's pipelines"
    );
    assert!(
        !registry.set_input_limits(&marked, &none),
        "nothing changed"
    );
}

#[test]
fn a_pointer_blind_material_does_not_follow_the_pointer() {
    let mut registry = CustomShaderRegistry::new();
    registry
        .register_verified(POINTER_MARK, &verify_material(&pointer_mark_wgsl()))
        .unwrap();
    assert!(registry.get(POINTER_MARK).unwrap().uses_pointer);
    let budget = QualityLevel::High.budget();
    let (evaluated, _) = evaluated_pass(Vec::new());
    assert!(scene_follows_pointer(&evaluated, &registry, budget));
    registry.set_input_limits(
        &std::collections::BTreeSet::new(),
        &std::collections::BTreeSet::from([POINTER_MARK]),
    );
    assert!(!scene_follows_pointer(&evaluated, &registry, budget));
}

#[test]
fn the_shown_part_of_a_pass_is_cut_where_its_source_is() {
    let mut registry = CustomShaderRegistry::new();
    registry
        .register_verified(POINTER_MARK, &verify_material(&pointer_mark_wgsl()))
        .unwrap();
    let shown = |world_rect: RectF, viewport: [u32; 2], target_size: [u32; 2]| {
        CustomPassPlan {
            shader: registry.get(POINTER_MARK).unwrap(),
            world_rect,
            viewport,
            ping_pong: None,
            target_size,
            scale: [0, 1].map(|i| target_size[i] as f32 / viewport[i] as f32),
            params: [0.0; 16],
            inputs: Vec::new(),
        }
        .shown()
    };
    let part = |dest, source| Some(ShownPass { dest, source });
    // The three displays of a desktop of 3840 x 1903 logical pixels, the
    // first at 175%, the second at 200%, the third at 100%.
    assert_eq!(
        shown(
            RectF::new(0.0, 0.0, 6720.0, 3330.25),
            [3440, 1440],
            [3440, 1440]
        ),
        part(RectF::new(0.0, 0.0, 3440.0, 1440.0), [0, 0, 3440, 1440])
    );
    assert_eq!(
        shown(
            RectF::new(0.0, -1646.0, 7680.0, 3806.0),
            [3840, 2160],
            [1920, 1080]
        ),
        part(RectF::new(0.0, 0.0, 3840.0, 2160.0), [0, 0, 1920, 1080])
    );
    assert_eq!(
        shown(
            RectF::new(-1920.0, -823.0, 3840.0, 1903.0),
            [1920, 1080],
            [1920, 1080]
        ),
        part(RectF::new(0.0, 0.0, 1920.0, 1080.0), [0, 0, 1920, 1080])
    );
    let whole = RectF::new(0.0, 0.0, 1920.0, 1080.0);
    assert_eq!(
        shown(whole, [1920, 1080], [1920, 1080]),
        part(whole, [0, 0, 1920, 1080])
    );
    let inside = RectF::new(8.25, 8.5, 32.5, 32.25);
    assert_eq!(
        shown(inside, [1920, 1080], [960, 540]),
        part(inside, [4, 4, 17, 17])
    );
    assert_eq!(
        shown(
            RectF::new(1920.0, 0.0, 100.0, 100.0),
            [1920, 1080],
            [1920, 1080]
        ),
        None
    );
    assert_eq!(
        shown(
            RectF::new(-100.0, 0.0, 100.0, 100.0),
            [1920, 1080],
            [1920, 1080]
        ),
        None
    );
}

#[test]
fn reduce_motion_freezes_a_ping_pong_simulation_where_it_stands() {
    let tree = accumulator_scene();
    let ctx = FrameEvalContext::default();
    for mut renderer in [with_accumulator(cpu()), with_accumulator(vulkan())] {
        renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
        renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
        renderer.set_accessibility(AccessibilityOverrides {
            reduce_motion: true,
            ..AccessibilityOverrides::default()
        });
        let frozen = renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
        let next = renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
        assert_eq!(
            frozen.pixels, next.pixels,
            "{:?}: frame N+1 == frame N",
            frozen.tier
        );
        assert_eq!(
            renderer.ping_pong_iterations(1),
            Some(2),
            "{:?}",
            frozen.tier
        );
        assert!(
            px(&frozen, 20, 20)[0] > 0,
            "the frozen state is shown, not dropped"
        );
        assert!(!next.has_active_animations);

        // A simulation first seen under Reduce motion draws one still frame.
        renderer.reset_ping_pong(1);
        let first = renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
        let second = renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
        assert_eq!(first.pixels, second.pixels);
        assert_eq!(renderer.ping_pong_iterations(1), Some(1));
    }
}

#[test]
fn minimal_quality_and_screen_effects_off_skip_custom_passes_cleanly() {
    let tree = accumulator_scene();
    let ctx = FrameEvalContext::default();
    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut minimal = with_accumulator(
            SceneRenderer::with_tier(tier, config(QualityLevel::Minimal)).unwrap(),
        );
        let frame = minimal.render_scene(&tree, &ctx, [W, H]).unwrap();
        assert_eq!(px(&frame, 20, 20), BACKGROUND, "{tier:?}");
        assert_eq!(minimal.ping_pong_target_count(), 0);
        assert!(!frame.has_active_animations);

        let mut off =
            with_accumulator(SceneRenderer::with_tier(tier, config(QualityLevel::Ultra)).unwrap());
        off.set_accessibility(AccessibilityOverrides {
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        });
        let frame = off.render_scene(&tree, &ctx, [W, H]).unwrap();
        assert_eq!(px(&frame, 20, 20), BACKGROUND, "{tier:?}");
        assert_eq!(off.ping_pong_target_count(), 0);

        let mut contrast =
            with_accumulator(SceneRenderer::with_tier(tier, config(QualityLevel::Ultra)).unwrap());
        contrast.set_accessibility(AccessibilityOverrides {
            high_contrast: true,
            ..AccessibilityOverrides::default()
        });
        let frame = contrast.render_scene(&tree, &ctx, [W, H]).unwrap();
        assert_eq!(px(&frame, 20, 20), BACKGROUND, "{tier:?}");
    }
}

#[test]
fn unsafe_or_mismatched_material_shaders_are_refused_before_any_pipeline() {
    let mut renderer = vulkan();
    let unbounded = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    var x = 0.0;
    loop {{
        x = x + 1.0;
        if x > mp.params[0].x {{
            break;
        }}
    }}
    return vec4<f32>(x);
}}
"
    );
    let id = ShaderId(0x5eed_0002);
    let error = renderer
        .register_material_shader(id, &unbounded, ShaderPolicy::theme_material())
        .unwrap_err();
    assert!(format!("{error:#}").contains("safety policy"), "{error:#}");
    assert!(!renderer.material_shaders().contains(id));

    let no_fragment =
        "@vertex fn vs_main() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }";
    assert!(renderer
        .register_material_shader(id, no_fragment, ShaderPolicy::theme_material())
        .is_err());
    let extra_binding = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@group(1) @binding(2) var extra: texture_2d<f32>;
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return textureLoad(extra, vec2<i32>(0), 0);
}}
"
    );
    assert!(renderer
        .register_material_shader(id, &extra_binding, ShaderPolicy::theme_material())
        .is_err());
    let oversized = accumulator_wgsl().replace(
        "    input1_size: vec4<f32>,\n}",
        "    input1_size: vec4<f32>,\n    beyond: array<vec4<f32>, 8>,\n}",
    );
    assert_ne!(oversized, accumulator_wgsl());
    assert!(renderer
        .register_material_shader(id, &oversized, ShaderPolicy::theme_material())
        .is_err());
    assert!(renderer
        .register_material_shader(
            BuiltinEffect::Scanlines.shader_id(),
            &accumulator_wgsl(),
            ShaderPolicy::theme_material(),
        )
        .is_err());
    assert!(renderer.material_shaders().is_empty());

    let mut uniforms = [0.0f32; 16];
    uniforms[0] = 1.0;
    let tree = scene(
        70,
        Transform3D::IDENTITY,
        NodeKind::MaterialPass {
            bounds: RectF::new(0.0, 0.0, 32.0, 32.0),
            shader_id: id,
            uniforms,
            inputs: vec![],
            ping_pong_id: None,
            quality_cost: 1,
        },
    );
    let frame = renderer
        .render_scene(&tree, &FrameEvalContext::default(), [W, H])
        .unwrap();
    assert_eq!(px(&frame, 8, 8), BACKGROUND);
}

#[test]
fn a_custom_pass_reads_a_resource_input_and_unregisters() {
    let passthrough = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return load_input0(v.uv * mp.input0_size.xy);
}}
"
    );
    let id = ShaderId(0x5eed_0003);
    let tree = scene(
        80,
        Transform3D::IDENTITY,
        NodeKind::MaterialPass {
            bounds: RectF::new(4.0, 4.0, 16.0, 16.0),
            shader_id: id,
            uniforms: [0.0; 16],
            inputs: vec![MaterialInput::Resource(ResourceId(5))],
            ping_pong_id: None,
            quality_cost: 1,
        },
    );
    let echo: MaterialCpuHook = Arc::new(|f: &MaterialFragment<'_>| {
        let size = f.uniforms.input0_size;
        f.load(0, [f.uv[0] * size[0], f.uv[1] * size[1]])
    });
    for mut renderer in [cpu(), vulkan()] {
        renderer
            .register_material_shader(id, &passthrough, ShaderPolicy::theme_material())
            .unwrap();
        renderer
            .set_material_shader_cpu_hook(id, Some(echo.clone()))
            .unwrap();
        renderer
            .register_resource_texture(ResourceId(5), 1, 1, vec![0, 200, 100, 255])
            .unwrap();
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [32, 32])
            .unwrap();
        assert_eq!(px(&frame, 10, 10), [0, 200, 100, 255], "{:?}", frame.tier);
        assert_eq!(px(&frame, 24, 24), BACKGROUND);

        renderer.unregister_material_shader(id);
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [32, 32])
            .unwrap();
        assert_eq!(px(&frame, 10, 10), BACKGROUND, "{:?}", frame.tier);
    }
}

#[test]
fn a_full_vector_path_renders_identically_on_the_cpu_and_vulkan() {
    let commands =
        seeddesk_scene::parse_svg_path("M8 8 H56 V56 H8 Z M24 24 H40 V40 H24 Z").unwrap();
    let path = NodeKind::VectorPath {
        bounds: RectF::new(0.0, 0.0, 64.0, 64.0),
        commands,
        fill: Some(VectorFill::LinearGradient {
            start: [8.0, 0.0],
            end: [56.0, 0.0],
            from: ColorRgba([1.0, 0.0, 0.0, 1.0]),
            to: ColorRgba([0.0, 0.0, 1.0, 1.0]),
        }),
        stroke: Some(VectorStroke {
            color: ColorRgba::WHITE,
            width: 3.0,
            cap: StrokeCap::Round,
            join: StrokeJoin::Round,
            miter_limit: 4.0,
        }),
        fill_rule: FillRule::EvenOdd,
    };
    let tree = scene(90, Transform3D::IDENTITY, path);
    let ctx = FrameEvalContext::default();
    let reference = cpu().render_scene(&tree, &ctx, [W, H]).unwrap();
    let frame = vulkan().render_scene(&tree, &ctx, [W, H]).unwrap();
    for f in [&reference, &frame] {
        assert_eq!(px(f, 32, 32), BACKGROUND, "{:?}: the even-odd hole", f.tier);
        let left = px(f, 16, 32);
        let right = px(f, 48, 32);
        assert!(left[0] > left[2] + 100, "{:?}: red end {left:?}", f.tier);
        assert!(
            right[2] > right[0] + 100,
            "{:?}: blue end {right:?}",
            f.tier
        );
        assert_eq!(
            px(f, 8, 32),
            [255, 255, 255, 255],
            "{:?}: the stroke",
            f.tier
        );
        // The round join reaches past the corner diagonally but not as far as
        // a miter would.
        assert_ne!(px(f, 7, 7), BACKGROUND, "{:?}", f.tier);
        assert_eq!(px(f, 5, 5), BACKGROUND, "{:?}", f.tier);
    }
    let diff = max_lsb_diff(&reference.pixels, &frame.pixels);
    assert!(
        diff <= 1,
        "Vulkan vector path differs by {diff} LSB from the CPU"
    );
    let mut gl = gles();
    let frame = gl.render_scene(&tree, &ctx, [W, H]).unwrap();
    let diff = max_lsb_diff(&reference.pixels, &frame.pixels);
    assert!(
        diff <= 1,
        "GLES3 vector path differs by {diff} LSB from the CPU"
    );
}

#[test]
fn the_quality_ladder_steps_mesh_and_simulation_controls_down() {
    let levels = [
        QualityLevel::Ultra,
        QualityLevel::High,
        QualityLevel::Medium,
        QualityLevel::Low,
        QualityLevel::Minimal,
    ];
    let budgets: Vec<_> = levels.iter().map(|l| l.budget()).collect();
    for pair in budgets.windows(2) {
        assert!(pair[1].max_lights <= pair[0].max_lights);
        assert!(pair[1].ping_pong_scale <= pair[0].ping_pong_scale);
        assert!(!pair[1].allow_ping_pong || pair[0].allow_ping_pong);
    }
    assert_eq!(budgets[0].max_lights, MAX_SCENE_LIGHTS);
    assert_eq!(budgets[0].ping_pong_scale, 1.0);
    assert_eq!(budgets[2].ping_pong_scale, 0.5);
    assert!(!budgets[4].allow_ping_pong && !budgets[4].allow_mesh_lighting);
    let overrides = AccessibilityOverrides {
        high_contrast: true,
        ..AccessibilityOverrides::default()
    };
    assert!(!overrides.effective_budget(budgets[0]).allow_ping_pong);
}

#[test]
fn the_ping_pong_pool_is_bounded_and_evicts_the_least_recently_used() {
    let mut pool: PingPongPool<u32> = PingPongPool::new();
    for id in 0..MAX_PING_PONG_TARGETS as u64 {
        assert!(pool.insert(id, [4, 4], [0, 1]).is_empty());
    }
    assert!(pool.get_mut(0, [4, 4]).is_some());
    let released = pool.insert(99, [4, 4], [2, 3]);
    assert_eq!(released, vec![[0, 1]]);
    assert_eq!(pool.len(), MAX_PING_PONG_TARGETS);
    assert!(pool.contains(0) && !pool.contains(1) && pool.contains(99));
    assert!(pool.get_mut(0, [8, 8]).is_none());

    let entry = pool.get_mut(99, [4, 4]).unwrap();
    assert_eq!((*entry.read_prev(), *entry.write_next()), (2, 3));
    entry.swap();
    assert_eq!((*entry.read_prev(), *entry.write_next()), (3, 2));
    assert_eq!(entry.iterations, 1);

    assert_eq!(ping_pong_size([100, 50], 0.5), [50, 25]);
    let [w, h] = ping_pong_size([8192, 8192], 1.0);
    assert!(u64::from(w) * u64::from(h) <= MAX_PING_PONG_PIXELS);
}

#[test]
fn resource_textures_are_bounded_and_checked() {
    let mut renderer = cpu();
    assert!(renderer
        .register_resource_texture(ResourceId(1), 2, 2, vec![0; 15])
        .is_err());
    assert!(renderer
        .register_resource_texture(ResourceId(1), 0, 2, vec![])
        .is_err());
    assert!(renderer
        .register_resource_texture(ResourceId(1), 4096, 4096, vec![0; 4096 * 4096 * 4])
        .is_err());
    renderer
        .register_resource_texture(ResourceId(1), 2, 2, vec![0; 16])
        .unwrap();
    assert_eq!(renderer.resource_textures().len(), 1);
    renderer.unregister_resource_texture(ResourceId(1));
    assert!(renderer.resource_textures().is_empty());
}

fn verify_material(wgsl: &str) -> pingpong::VerifiedMaterialShader {
    let compiled =
        crate::wgsl::validate_and_compile_with_policy(wgsl, &ShaderPolicy::theme_material())
            .expect("the material validates under the theme material policy");
    pingpong::VerifiedMaterialShader::verify(compiled).expect("the material interface holds")
}

#[test]
fn verification_records_whether_a_material_reads_the_clock_or_the_pointer() {
    use crate::theme_bundle::shipped_bundles::SHIPPED_MATERIALS;
    let expected = [
        ("paper-rag-fiber", false, false),
        ("pit-warm-weave", false, false),
        ("scifi-holo-grid", true, true),
        ("scifi-phosphor-trail", false, true),
    ];
    for (id, time, pointer) in expected {
        let material = SHIPPED_MATERIALS
            .iter()
            .find(|m| m.id == id)
            .unwrap_or_else(|| panic!("SeedDesk ships {id}"));
        let verified = verify_material(&material.wgsl());
        assert_eq!(
            (verified.uses_time(), verified.uses_pointer()),
            (time, pointer),
            "{id}: (uses_time, uses_pointer)"
        );
        let mut registry = CustomShaderRegistry::new();
        registry
            .register_verified(ShaderId(0x5eed_0100), &verified)
            .unwrap();
        let registered = registry.get(ShaderId(0x5eed_0100)).unwrap();
        assert_eq!(
            (registered.uses_time, registered.uses_pointer),
            (time, pointer)
        );
        assert_eq!(registered.verified(), verified);
    }

    // The accumulator reads neither; a whole-block copy reads both; comments
    // naming the fields read nothing; renamed members are found by offset.
    let accumulator = verify_material(&accumulator_wgsl());
    assert!(!accumulator.uses_time() && !accumulator.uses_pointer());
    let whole = verify_material(&format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let all = mp;
    return all.params[0];
}}
"
    ));
    assert!(whole.uses_time() && whole.uses_pointer());
    let commented = verify_material(&format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
// mp.time and mp.pointer are not read here.
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return mp.params[0];
}}
"
    ));
    assert!(!commented.uses_time() && !commented.uses_pointer());
    let renamed = verify_material(
        "struct Block {
    head: array<vec4<f32>, 6>,
    clock: vec4<f32>,
    rest: array<vec4<f32>, 3>,
}
@group(0) @binding(0) var<uniform> block: Block;
@group(1) @binding(0) var input0: texture_2d<f32>;
@group(1) @binding(1) var input1: texture_2d<f32>;
@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(index), 0.0, 0.0, 1.0);
}
@fragment
fn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(fract(block.clock.x));
}
",
    );
    assert!(renamed.uses_time() && !renamed.uses_pointer());
}

fn shipped_material_scene(
    id: &str,
    shader_id: ShaderId,
) -> (SceneTree, pingpong::VerifiedMaterialShader) {
    use crate::theme_bundle::shipped_bundles::SHIPPED_MATERIALS;
    let material = SHIPPED_MATERIALS.iter().find(|m| m.id == id).unwrap();
    let tree = scene(
        90,
        Transform3D::IDENTITY,
        NodeKind::MaterialPass {
            bounds: RectF::new(0.0, 0.0, W as f32, H as f32),
            shader_id,
            uniforms: material.uniforms,
            inputs: vec![MaterialInput::Backdrop],
            ping_pong_id: None,
            quality_cost: 1,
        },
    );
    (tree, verify_material(&material.wgsl()))
}

#[test]
fn a_static_material_goes_idle_and_ignores_the_pointer_while_a_clocked_one_stays_live() {
    let shader_id = ShaderId(0x5eed_0101);
    for mut renderer in [cpu(), vulkan()] {
        let (paper, verified) = shipped_material_scene("paper-rag-fiber", shader_id);
        renderer
            .register_verified_material_shader(shader_id, &verified)
            .unwrap();
        let mut ctx = FrameEvalContext::default();
        let first = renderer.render_scene(&paper, &ctx, [W, H]).unwrap();
        assert!(!first.reused_idle_frame && !first.has_active_animations);
        ctx.present_time_ns += 6_060_606;
        let second = renderer.render_scene(&paper, &ctx, [W, H]).unwrap();
        assert!(
            second.reused_idle_frame && !second.has_active_animations,
            "{:?}: a material reading neither clock nor pointer goes idle",
            second.tier
        );
        ctx.pointer_pos = [30.0, 20.0];
        ctx.present_time_ns += 6_060_606;
        let moved = renderer.render_scene(&paper, &ctx, [W, H]).unwrap();
        assert!(
            moved.reused_idle_frame,
            "{:?}: moving the pointer does not redraw it",
            moved.tier
        );

        let (grid, verified) = shipped_material_scene("scifi-holo-grid", shader_id);
        renderer
            .register_verified_material_shader(shader_id, &verified)
            .unwrap();
        renderer.render_scene(&grid, &ctx, [W, H]).unwrap();
        ctx.present_time_ns += 6_060_606;
        let live = renderer.render_scene(&grid, &ctx, [W, H]).unwrap();
        assert!(
            !live.reused_idle_frame && live.has_active_animations,
            "{:?}: a material reading the clock is drawn every frame",
            live.tier
        );
    }
}

/// Holds the build thread to verify registration queues eagerly, then checks the first frame
/// renders the material whole.
#[test]
fn a_registered_material_builds_ahead_of_its_first_frame_on_every_gpu_tier() {
    let shader_id = ShaderId(0x5eed_0102);
    for tier in [RenderTier::Vulkan, RenderTier::Gles3] {
        let (mut background, release) = held_background_renderer(tier, config(QualityLevel::High));
        let mut complete = SceneRenderer::with_tier(tier, config(QualityLevel::High)).unwrap();
        let (paper, verified) = shipped_material_scene("paper-rag-fiber", shader_id);
        let ctx = FrameEvalContext::default();
        complete
            .register_verified_material_shader(shader_id, &verified)
            .unwrap();
        let expected = complete.render_scene(&paper, &ctx, [W, H]).unwrap();

        background
            .register_verified_material_shader(shader_id, &verified)
            .unwrap();
        assert!(background.pipelines_pending(), "{tier:?}");
        release.send(()).unwrap();
        background.wait_for_pipelines();
        let first = background.render_scene(&paper, &ctx, [W, H]).unwrap();
        assert!(
            !first.has_active_animations,
            "{tier:?}: the first frame misses no pipeline"
        );
        assert_eq!(first.pixels, expected.pixels, "{tier:?}");
    }
}

/// A material that reads its input sixteen times and the clock: a
/// [`crate::wgsl::ShaderQualityClass::High`] shader.
fn sixteen_tap_wgsl() -> String {
    let taps: String = (0..16)
        .map(|i| format!("    sum = sum + load_input0(v.position.xy + vec2<f32>({i}.0, 0.0));\n"))
        .collect();
    format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    var sum = vec4<f32>(0.0);
{taps}    let pulse = 0.5 + 0.5 * sin(mp.time.x);
    return clamp(sum / 16.0 + mp.params[0] * pulse, vec4<f32>(0.0), vec4<f32>(1.0));
}}
"
    )
}

#[test]
fn the_quality_level_steps_an_expensive_material_down_by_its_shader_class() {
    let shader_id = ShaderId(0x5eed_0201);
    let verified = verify_material(&sixteen_tap_wgsl());
    assert_eq!(
        verified.compiled().cost.quality_tier,
        crate::wgsl::ShaderQualityClass::High,
        "{:?}",
        verified.compiled().cost
    );
    let mut uniforms = [0.0f32; 16];
    uniforms[..4].copy_from_slice(&[0.0, 0.8, 0.0, 1.0]);
    let tree = scene(
        61,
        Transform3D::IDENTITY,
        NodeKind::MaterialPass {
            bounds: RectF::new(8.0, 8.0, 32.0, 32.0),
            shader_id,
            uniforms,
            inputs: Vec::new(),
            ping_pong_id: None,
            quality_cost: 3,
        },
    );
    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        for (level, runs) in [
            (QualityLevel::Ultra, true),
            (QualityLevel::High, true),
            (QualityLevel::Medium, false),
            (QualityLevel::Low, false),
        ] {
            let mut renderer = SceneRenderer::with_tier(tier, config(level)).unwrap();
            renderer
                .register_verified_material_shader(shader_id, &verified)
                .unwrap();
            let mut ctx = FrameEvalContext {
                present_time_ns: 1_000_000_000,
                ..FrameEvalContext::default()
            };
            let first = renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
            assert_eq!(
                px(&first, 20, 20) != BACKGROUND,
                runs,
                "{tier:?} at {level:?}: the pass draws only where its class is allowed"
            );
            assert_eq!(first.has_active_animations, runs, "{tier:?} at {level:?}");
            ctx.present_time_ns += 6_944_444;
            let second = renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
            assert_eq!(
                second.reused_idle_frame, !runs,
                "{tier:?} at {level:?}: a stepped-down material keeps no frames coming"
            );
        }
    }
}
