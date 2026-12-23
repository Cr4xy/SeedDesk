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
fn a_screen_blind_material_is_planned_with_no_screen_input() {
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

    // A simulation or picture read before the screen stays in its slot; nothing after the first
    // input reading the screen does, so nothing moves into an earlier slot.
    for (inputs, kept) in [
        (
            vec![MaterialInput::PingPong(1), MaterialInput::Backdrop],
            vec![MaterialInput::PingPong(1)],
        ),
        (
            vec![
                MaterialInput::PingPong(1),
                MaterialInput::Resource(ResourceId(9)),
            ],
            vec![
                MaterialInput::PingPong(1),
                MaterialInput::Resource(ResourceId(9)),
            ],
        ),
        (
            vec![
                MaterialInput::Resource(ResourceId(9)),
                MaterialInput::Surface(seeddesk_scene::SurfaceId(3)),
                MaterialInput::PingPong(1),
            ],
            vec![MaterialInput::Resource(ResourceId(9))],
        ),
        (
            vec![MaterialInput::Backdrop, MaterialInput::PingPong(1)],
            Vec::new(),
        ),
    ] {
        let (_, node) = evaluated_pass(inputs.clone());
        let plan = plan_custom_pass(&node, &registry, budget, [64, 64]).expect("the pass runs");
        assert_eq!(plan.inputs, kept, "{inputs:?}");
    }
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
            format: PingPongFormat::Rgba8,
            target_size,
            scale: [0, 1].map(|i| target_size[i] as f32 / viewport[i] as f32),
            params: [0.0; 16],
            inputs: Vec::new(),
            bounds: world_rect,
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
    // Drawn at the viewport's own scale, it goes back on the very pixels it was drawn on.
    assert_eq!(
        shown(inside, [1920, 1080], [1920, 1080]),
        part(RectF::new(8.0, 8.0, 33.0, 33.0), [8, 8, 33, 33])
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
        "    window_size: vec4<f32>,\n}",
        "    window_size: vec4<f32>,\n    beyond: array<vec4<f32>, 8>,\n}",
    );
    assert_ne!(oversized, accumulator_wgsl());
    assert!(renderer
        .register_material_shader(id, &oversized, ShaderPolicy::theme_material())
        .is_err());
    assert!(renderer
        .register_material_shader(
            BuiltinEffect::Particles.shader_id(),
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
        assert!(pool
            .insert(id, [4, 4], PingPongFormat::Rgba8, [0, 1])
            .is_empty());
    }
    assert!(pool.get_mut(0, [4, 4], PingPongFormat::Rgba8).is_some());
    let released = pool.insert(99, [4, 4], PingPongFormat::Rgba8, [2, 3]);
    assert_eq!(released, vec![[0, 1]]);
    assert_eq!(pool.len(), MAX_PING_PONG_TARGETS);
    assert!(pool.contains(0) && !pool.contains(1) && pool.contains(99));
    assert!(pool.get_mut(0, [8, 8], PingPongFormat::Rgba8).is_none());

    assert!(
        pool.get_mut(99, [4, 4], PingPongFormat::Rgba32f).is_none(),
        "targets of another format are no use"
    );
    let entry = pool.get_mut(99, [4, 4], PingPongFormat::Rgba8).unwrap();
    assert_eq!((*entry.read_prev(), *entry.write_next()), (2, 3));
    entry.swap();
    assert_eq!((*entry.read_prev(), *entry.write_next()), (3, 2));
    assert_eq!(entry.iterations, 1);

    for format in [
        PingPongFormat::Rgba8,
        PingPongFormat::Rgba16f,
        PingPongFormat::Rgba32f,
    ] {
        assert_eq!(ping_pong_size([100, 50], 0.5, format), [50, 25]);
        let [w, h] = ping_pong_size([8192, 8192], 1.0, format);
        let bytes = u64::from(w) * u64::from(h) * format.bytes_per_pixel() as u64;
        assert!(bytes <= MAX_PING_PONG_BYTES, "{format:?}: {bytes}");
        assert!(
            bytes > MAX_PING_PONG_BYTES / 2,
            "{format:?} uses its budget: {bytes}"
        );
    }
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

    // Dedicated particle-sprite slots (16) stay non-starvable even when all 256 general
    // resource texture slots are occupied, and general vs particle IDs cannot collide.
    for slot in 1..=pingpong::MAX_RESOURCE_TEXTURES as u64 {
        renderer
            .register_resource_texture(ResourceId(slot), 2, 2, vec![255; 16])
            .unwrap();
    }
    assert!(renderer
        .register_resource_texture(
            ResourceId(pingpong::MAX_RESOURCE_TEXTURES as u64 + 1),
            2,
            2,
            vec![255; 16]
        )
        .is_err());
    for slot in 1..=pingpong::MAX_PARTICLE_SPRITE_RESOURCE_TEXTURES as u64 {
        renderer
            .register_particle_sprite_texture(
                ResourceId(0x5EBC_0000_0000_0000 | slot),
                4,
                4,
                vec![0; 64],
            )
            .unwrap();
    }
    assert!(renderer
        .register_particle_sprite_texture(
            ResourceId(
                0x5EBC_0000_0000_0000
                    | (pingpong::MAX_PARTICLE_SPRITE_RESOURCE_TEXTURES as u64 + 1)
            ),
            4,
            4,
            vec![0; 64]
        )
        .is_err());
    assert!(renderer
        .register_particle_sprite_texture(ResourceId(1), 4, 4, vec![0; 64])
        .is_err());
    assert!(renderer
        .register_resource_texture(ResourceId(0x5EBC_0000_0000_0001), 4, 4, vec![0; 64])
        .is_err());
    renderer.unregister_resource_texture(ResourceId(0x5EBC_0000_0000_0001));
    renderer
        .register_particle_sprite_texture(ResourceId(0x5EBC_0000_0000_0099), 4, 4, vec![0; 64])
        .unwrap();
}

fn verify_material(wgsl: &str) -> pingpong::VerifiedMaterialShader {
    let compiled =
        crate::wgsl::validate_and_compile_with_policy(wgsl, &ShaderPolicy::theme_material())
            .expect("the material validates under the theme material policy");
    pingpong::VerifiedMaterialShader::verify(compiled).expect("the material interface holds")
}

fn shipped_material_spec(id: &str) -> (String, [f32; 16]) {
    use crate::theme_bundle::{shipped_bundle_source, BundleAssetSource, MAX_MATERIAL_WGSL_BYTES};
    use seeddesk_appearance::appearance::theme::{Theme, SHIPPED};
    for shipped in SHIPPED {
        let theme = Theme::parse(shipped.file).expect("shipped theme parses");
        let Some(bundle) = theme.bundle else {
            continue;
        };
        if let Some(material) = bundle.materials.iter().find(|m| m.id == id) {
            let source = shipped_bundle_source(shipped.name).expect("bundled theme carries files");
            let bytes = source
                .read_asset(&material.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
                .expect("material WGSL file exists");
            return (
                String::from_utf8(bytes).expect("material WGSL is UTF-8"),
                material.uniforms,
            );
        }
    }
    panic!("SeedDesk ships {id}");
}

#[test]
fn verification_records_whether_a_material_reads_the_clock_or_the_pointer() {
    let expected = [
        ("paper-rag-fiber", false, false),
        ("pit-warm-weave", false, false),
        ("scifi-holo-grid", true, true),
        ("scifi-phosphor-trail", false, true),
    ];
    for (id, time, pointer) in expected {
        let (wgsl, _) = shipped_material_spec(id);
        let verified = verify_material(&wgsl);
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
    head: array<vec4<f32>, 4>,
    size: vec4<f32>,
    area: vec4<f32>,
    clock: vec4<f32>,
    rest: array<vec4<f32>, 3>,
}
@group(0) @binding(0) var<uniform> block: Block;
@group(1) @binding(0) var input0: texture_2d<f32>;
@group(1) @binding(1) var input1: texture_2d<f32>;
@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32(index == 1u || index > 3u), f32(index == 2u || index == 3u || index == 5u));
    let at = (block.area.xy + (block.area.zw - block.area.xy) * corner) / block.size.xy;
    return vec4<f32>(at.x * 2.0 - 1.0, 1.0 - at.y * 2.0, 0.0, 1.0);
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
    let (wgsl, uniforms) = shipped_material_spec(id);
    let tree = scene(
        90,
        Transform3D::IDENTITY,
        NodeKind::MaterialPass {
            bounds: RectF::new(0.0, 0.0, W as f32, H as f32),
            shader_id,
            uniforms,
            inputs: vec![MaterialInput::Backdrop],
            ping_pong_id: None,
            quality_cost: 1,
        },
    );
    (tree, verify_material(&wgsl))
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

/// Every material SeedDesk ships, and whether it keeps a simulation.
const SHIPPED_MATERIALS: [(&str, bool); 8] = [
    ("paper-rag-fiber", false),
    ("pit-warm-weave", false),
    ("kintsugi-lacquer-gold", false),
    ("kintsugi-gold-ripple", true),
    ("scifi-holo-grid", false),
    ("scifi-phosphor-trail", true),
    ("vitrail-leaded-prism", false),
    ("vitrail-caustic-trail", true),
];

/// A picture of soft colours, opaque but for a clear strip down its left.
fn soft_picture() -> Vec<u8> {
    (0..H)
        .flat_map(|y| (0..W).map(move |x| [x * 2 + 40, y * 2 + 30, (x + y) + 20, 255]))
        .enumerate()
        .flat_map(|(at, texel)| if at as u32 % W < 6 { [0; 4] } else { texel })
        .map(|channel| channel as u8)
        .collect()
}

/// `id`'s own CPU program over a soft picture, changed by `change`, with the uniforms used.
fn shade_shipped(
    id: &str,
    change: impl Fn(&mut MaterialPassUniforms),
) -> (Vec<[f32; 4]>, MaterialPassUniforms) {
    let (wgsl, params) = shipped_material_spec(id);
    let mut registry = CustomShaderRegistry::new();
    let shader_id = ShaderId(0x5eed_0110);
    registry
        .register_verified(shader_id, &verify_material(&wgsl))
        .unwrap();
    let registered = registry.get(shader_id).unwrap();
    assert!(registered.cpu_hook.is_none());
    let shader = registered.cpu_shader().expect("it runs on the CPU");
    let size = [W as f32, H as f32];
    let mut uniforms = MaterialPassUniforms {
        target_size: [size[0], size[1], 1.0, 1.0],
        rect: [0.0, 0.0, size[0], size[1]],
        time: [1.25, 3.0, 0.0, 0.0],
        pointer: [20.0, 24.0, 20.0, 24.0],
        input0_size: [size[0], size[1], 1.0, 3.0],
        ..MaterialPassUniforms::default()
    };
    uniforms.set_params(params);
    change(&mut uniforms);
    let picture = soft_picture();
    let format = PingPongFormat::Rgba32f;
    let mut target = vec![0u8; (W * H) as usize * format.bytes_per_pixel()];
    cpu::run_material_pass_cpu(
        &mut target,
        format,
        [W, H],
        &uniforms,
        [Some(InputImage::rgba8(W, H, &picture)), None],
        cpu::MaterialKernel::Shader(shader),
    );
    let shaded = target
        .chunks_exact(format.bytes_per_pixel())
        .map(|texel| format.decode(texel))
        .collect();
    (shaded, uniforms)
}

#[test]
fn every_shipped_material_draws_itself_on_the_cpu() {
    for (id, _) in SHIPPED_MATERIALS {
        let (shaded, _) = shade_shipped(id, |_| {});
        assert!(
            shaded.iter().flatten().all(|c| (0.0..=1.0).contains(c)),
            "{id} draws colours"
        );
        let colours: std::collections::BTreeSet<[u32; 4]> =
            shaded.iter().map(|c| c.map(f32::to_bits)).collect();
        assert!(colours.len() > 64, "{id} draws {} colours", colours.len());

        let (wgsl, _) = shipped_material_spec(id);
        let verified = verify_material(&wgsl);
        let (later, _) = shade_shipped(id, |u| u.time[0] += 2.0);
        assert_eq!(later != shaded, verified.uses_time(), "{id} and the clock");
        let (elsewhere, _) = shade_shipped(id, |u| u.pointer = [50.0, 40.0, 50.0, 40.0]);
        assert_eq!(
            elsewhere != shaded,
            verified.uses_pointer(),
            "{id} and the pointer"
        );
        let (tinted, _) = shade_shipped(id, |u| {
            for param in u.params.iter_mut().flatten() {
                *param = *param * 0.5 + 0.1;
            }
        });
        assert_ne!(tinted, shaded, "{id} and its parameters");
    }
}

fn smoothstep(low: f32, high: f32, x: f32) -> f32 {
    let t = ((x - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Holds `id`'s CPU program against `reference`, given the uniforms, the pixel's centre, its
/// `uv` and the picture below it.
fn assert_shipped_agrees(
    id: &str,
    reference: impl Fn(&MaterialPassUniforms, [f32; 2], [f32; 2], [f32; 4]) -> [f32; 4],
) {
    let picture = soft_picture();
    let (shaded, uniforms) = shade_shipped(id, |_| {});
    for (at, got) in shaded.into_iter().enumerate() {
        let (x, y) = (at as u32 % W, at as u32 / W);
        let p = [x as f32 + 0.5, y as f32 + 0.5];
        let below = std::array::from_fn(|c| f32::from(picture[at * 4 + c]) / 255.0);
        let want = reference(&uniforms, p, [p[0] / W as f32, p[1] / H as f32], below);
        for c in 0..4 {
            assert!(
                (got[c] - want[c]).abs() <= 2e-6,
                "{id} at ({x}, {y}): {got:?}, not {want:?}"
            );
        }
    }
}

/// How bright the rim of the pass and the pointer's surroundings are.
fn rim_and_near(u: &MaterialPassUniforms, p: [f32; 2], uv: [f32; 2]) -> (f32, f32) {
    let size = [u.rect[2] - u.rect[0], u.rect[3] - u.rect[1]];
    let edge = (uv[0].min(1.0 - uv[0]) * size[0]).min(uv[1].min(1.0 - uv[1]) * size[1]);
    let away = (p[0] - u.pointer[0]).hypot(p[1] - u.pointer[1]);
    (
        1.0 - smoothstep(0.0, u.params[1][2].max(1.0), edge),
        1.0 - smoothstep(0.0, u.params[2][0].max(1.0), away),
    )
}

#[test]
fn shipped_materials_agree_with_the_same_arithmetic_in_rust() {
    assert_shipped_agrees("scifi-holo-grid", |u, p, uv, below| {
        let pitch = u.params[1][0].max(2.0);
        let cell = p.map(|v| (v / pitch).fract());
        let rule = (1.0 - smoothstep(0.0, 0.1, cell[0])).max(1.0 - smoothstep(0.0, 0.1, cell[1]));
        let sweep = 0.75 + 0.25 * (p[1] * 0.15 - u.time[0] * u.params[2][1]).sin();
        let (rim, near) = rim_and_near(u, p, uv);
        let glow = rule * u.params[1][1] * sweep + rim * u.params[1][3] * (0.35 + 0.65 * near);
        let cyan = [0.3, 0.9, 1.0];
        std::array::from_fn(|c| match c {
            3 => below[3].max(glow).clamp(0.0, 1.0),
            _ => (below[c] + u.params[0][c] + cyan[c] * glow).clamp(0.0, 1.0),
        })
    });
    assert_shipped_agrees("vitrail-leaded-prism", |u, p, uv, below| {
        let base = if below[3] > 0.0 { below } else { u.params[3] };
        let pitch = u.params[1][0].max(4.0);
        let q = [(p[0] + p[1]) / pitch, (p[0] - p[1]) / pitch].map(|v| v - v.floor());
        let edge = q[0].min(1.0 - q[0]).min(q[1].min(1.0 - q[1]));
        let quarry = (1.0 - smoothstep(0.0, 0.09, edge)) * u.params[1][1];
        let (rim, near) = rim_and_near(u, p, uv);
        let violet = [0.76, 0.55, 1.0];
        let glint = rim * u.params[1][3] * (0.32 + 0.68 * near) + quarry * (0.40 + 0.60 * near);
        std::array::from_fn(|c| match c {
            3 => base[3],
            _ => {
                let prism = u.params[2][c + 1] * (1.0 - uv[0]) + violet[c] * uv[0];
                (base[c] + u.params[0][c] + prism * glint).clamp(0.0, 1.0)
            }
        })
    });
    assert_shipped_agrees("vitrail-caustic-trail", |u, p, _, below| {
        let decay = u.params[1][0].clamp(0.0, 0.99);
        let away = (p[0] - u.pointer[0]).hypot(p[1] - u.pointer[1]);
        let beam = 1.0 - smoothstep(0.0, u.params[1][1].max(1.0), away);
        let cooling = [0.95, 0.90, 1.0, 1.0];
        std::array::from_fn(|c| {
            let faded = below[c] * (decay * cooling[c]) + u.params[0][c];
            faded
                .max(u.params[2][c] * (beam * u.params[1][2]))
                .clamp(0.0, 1.0)
        })
    });
}

#[test]
fn shipped_materials_look_the_same_on_every_tier() {
    let shader_id = ShaderId(0x5eed_0111);
    let ctx = FrameEvalContext {
        present_time_ns: 1_250_000_000,
        pointer_pos: [20.0, 24.0],
        ..FrameEvalContext::default()
    };
    for (id, simulates) in SHIPPED_MATERIALS {
        let (wgsl, uniforms) = shipped_material_spec(id);
        let verified = verify_material(&wgsl);
        let tree = scene(
            93,
            Transform3D::IDENTITY,
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, W as f32, H as f32),
                shader_id,
                uniforms,
                inputs: vec![if simulates {
                    MaterialInput::PingPong(1)
                } else {
                    MaterialInput::Resource(ResourceId(6))
                }],
                ping_pong_id: simulates.then_some(1),
                quality_cost: 1,
            },
        );
        let [on_cpu, on_vulkan, on_gles] = [cpu(), vulkan(), gles()].map(|mut renderer| {
            renderer
                .register_verified_material_shader(shader_id, &verified)
                .unwrap();
            renderer
                .register_resource_texture(ResourceId(6), W, H, soft_picture())
                .unwrap();
            for _ in 0..2 {
                renderer.render_scene(&tree, &ctx, [W, H]).unwrap();
            }
            renderer.render_scene(&tree, &ctx, [W, H]).unwrap()
        });
        for frame in [on_vulkan, on_gles] {
            let diff = max_lsb_diff(&on_cpu.pixels, &frame.pixels);
            assert!(diff <= 2, "{id}: {:?} is {diff} off the CPU", frame.tier);
        }
    }
}

#[test]
fn custom_window_effect_respects_screen_blind_and_pointer_blind_while_preserving_surface_slot0() {
    use seeddesk_scene::{BoxFill, CornerSpec, SurfaceId};

    let shader_id = ShaderId(0x5eed_c002);
    // R = window surface red (slot 0), G = backdrop green (slot 1), B = 1.0 when pointer.x > 8.0.
    let wgsl = format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            let win = load_input0(v.uv * mp.input0_size.xy);\n\
            let back = load_input1(v.position.xy);\n\
            let ptr = select(0.0, 1.0, mp.pointer.x > 8.0);\n\
            return vec4<f32>(win.r, back.g, ptr, 1.0);\n\
        }}\n",
        MATERIAL_PASS_PRELUDE_WGSL
    );
    let surface_id = SurfaceId(91);
    let window_rect = RectF::new(0.0, 0.0, 32.0, 32.0);
    let pass_node = crate::effects::window_effect_node(
        shader_id,
        window_rect,
        [0.0; 4],
        surface_id,
        [0.0; 16],
        true, // slot 0 = Surface(91), slot 1 = Backdrop
        1,
    );
    let tree = crate::test_support::scene_of(
        94,
        1,
        vec![
            SceneNode::new(
                NodeId(2),
                NodeKind::SdfBox {
                    bounds: window_rect,
                    corners: [CornerSpec::Square; 4],
                    fill: BoxFill::Solid(ColorRgba([0.0, 1.0, 0.0, 1.0])),
                    border_width: 0.0,
                    border_color: ColorRgba::TRANSPARENT,
                    shadow: None,
                },
            ),
            SceneNode::new(NodeId(3), pass_node),
        ],
    );
    let ctx = FrameEvalContext {
        pointer_pos: [20.0, 16.0],
        ..FrameEvalContext::default()
    };
    let window_rgba = [200u8, 0, 0, 255].repeat(32 * 32);

    // Check planning directly (M2 + N4):
    // 1. A non-WindowEffect shader (e.g. ScreenPost) under screen_blind gets NO inputs even if a
    //    pass lists MaterialInput::Surface in slot 0.
    // 2. A WindowEffect shader under screen_blind keeps slot 0 (its own wrapped Surface), blocks
    //    slot 1 Backdrop AND slot 1 another Surface, and allows slot 1 Resource / PingPong.
    let mut registry = CustomShaderRegistry::new();
    registry
        .register_verified(shader_id, &verify_material(&wgsl))
        .unwrap();
    let evaluated = tree.evaluate(&ctx);
    let pass_eval = evaluated
        .nodes
        .iter()
        .find(|n| matches!(n.kind, NodeKind::MaterialPass { .. }))
        .unwrap();
    let open_plan =
        plan_custom_pass(pass_eval, &registry, QualityLevel::High.budget(), [32, 32]).unwrap();
    assert_eq!(
        open_plan.inputs,
        vec![MaterialInput::Surface(surface_id), MaterialInput::Backdrop]
    );
    let marked = std::collections::BTreeSet::from([shader_id]);
    let empty = std::collections::BTreeSet::new();
    registry.set_input_limits(&marked, &empty);
    let screen_post_blind =
        plan_custom_pass(pass_eval, &registry, QualityLevel::High.budget(), [32, 32]).unwrap();
    assert!(
        screen_post_blind.inputs.is_empty(),
        "blinded ScreenPost must never retain slot 0 Surface, got {:?}",
        screen_post_blind.inputs
    );

    assert!(registry.set_window_effect_role(shader_id, true));
    let blind_plan =
        plan_custom_pass(pass_eval, &registry, QualityLevel::High.budget(), [32, 32]).unwrap();
    assert_eq!(blind_plan.inputs, vec![MaterialInput::Surface(surface_id)]);

    // Slot 1 explicit allow-list under screen_blind: another window's Surface is blocked, while
    // Resource texture is allowed.
    let other_surface_node = SceneNode::new(
        NodeId(4),
        NodeKind::MaterialPass {
            bounds: window_rect,
            shader_id,
            uniforms: [0.0; 16],
            inputs: vec![
                MaterialInput::Surface(surface_id),
                MaterialInput::Surface(SurfaceId(999)),
            ],
            ping_pong_id: None,
            quality_cost: 1,
        },
    );
    let other_tree = crate::test_support::scene_of(95, 1, vec![other_surface_node]);
    let other_eval = other_tree.evaluate(&ctx);
    let other_pass = other_eval
        .nodes
        .iter()
        .find(|n| matches!(n.kind, NodeKind::MaterialPass { .. }))
        .unwrap();
    let other_blind =
        plan_custom_pass(other_pass, &registry, QualityLevel::High.budget(), [32, 32]).unwrap();
    assert_eq!(
        other_blind.inputs,
        vec![MaterialInput::Surface(surface_id)],
        "blinded WindowEffect must strip another client Surface from slot 1"
    );

    let resource_slot1_node = SceneNode::new(
        NodeId(5),
        NodeKind::MaterialPass {
            bounds: window_rect,
            shader_id,
            uniforms: [0.0; 16],
            inputs: vec![
                MaterialInput::Surface(surface_id),
                MaterialInput::Resource(ResourceId(42)),
            ],
            ping_pong_id: None,
            quality_cost: 1,
        },
    );
    let resource_tree = crate::test_support::scene_of(96, 1, vec![resource_slot1_node]);
    let resource_eval = resource_tree.evaluate(&ctx);
    let resource_pass = resource_eval
        .nodes
        .iter()
        .find(|n| matches!(n.kind, NodeKind::MaterialPass { .. }))
        .unwrap();
    let resource_blind = plan_custom_pass(
        resource_pass,
        &registry,
        QualityLevel::High.budget(),
        [32, 32],
    )
    .unwrap();
    assert_eq!(
        resource_blind.inputs,
        vec![
            MaterialInput::Surface(surface_id),
            MaterialInput::Resource(ResourceId(42)),
        ],
        "blinded WindowEffect may still read its bundle Resource texture in slot 1"
    );

    // End-to-end across CPU (cpu_eval) and Vulkan.
    for mut renderer in [cpu(), vulkan()] {
        let tier = renderer.active_tier();
        renderer
            .register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
            .unwrap();
        renderer.set_material_window_effect_role(shader_id, true);
        renderer
            .register_external_surface(
                surface_id,
                32,
                32,
                window_rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();

        // Both screen and pointer allowed: sees window R (~200), backdrop G (255), pointer B (255).
        let open = renderer.render_scene(&tree, &ctx, [32, 32]).unwrap();
        let p = px(&open, 16, 16);
        assert!(
            p[0].abs_diff(200) <= 2 && p[1] >= 253 && p[2] >= 253,
            "{tier:?} open: {p:?}"
        );

        // screen_blind: still sees window R (~200) in slot 0 and pointer B (255), but backdrop G is 0.
        renderer.set_material_input_limits(&marked, &empty);
        let screen_blind = renderer.render_scene(&tree, &ctx, [32, 32]).unwrap();
        let p = px(&screen_blind, 16, 16);
        assert!(
            p[0].abs_diff(200) <= 2 && p[1] == 0 && p[2] >= 253,
            "{tier:?} screen_blind: {p:?}"
        );

        // screen_blind + pointer_blind: still sees window R (~200), backdrop G == 0, pointer B == 0.
        renderer.set_material_input_limits(&marked, &marked);
        let both_blind = renderer.render_scene(&tree, &ctx, [32, 32]).unwrap();
        let p = px(&both_blind, 16, 16);
        assert!(
            p[0].abs_diff(200) <= 2 && p[1] == 0 && p[2] == 0,
            "{tier:?} screen_blind+pointer_blind: {p:?}"
        );

        // Revoking the WindowEffect role turns screen_blind into full stripping (even slot 0).
        renderer.set_material_window_effect_role(shader_id, false);
        let non_window_blind = renderer.render_scene(&tree, &ctx, [32, 32]).unwrap();
        let p = px(&non_window_blind, 16, 16);
        assert_eq!(
            p[0], 0,
            "{tier:?}: non-WindowEffect blinded shader must read transparent slot 0, got {p:?}"
        );
    }
}

#[test]
fn custom_window_effect_reads_progress_in_time_y_and_effect_seconds_in_time_x() {
    let shader_id = ShaderId(0x5eed_c009);
    let surface_id = seeddesk_scene::SurfaceId(509);
    let wgsl = format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            let src = load_input0(v.uv * mp.input0_size.xy);\n\
            let t = clamp(mp.time.x / 2.0, 0.0, 1.0);\n\
            let prog = clamp(mp.time.y, 0.0, 1.0);\n\
            return vec4<f32>(prog, t, src.b, 1.0);\n\
        }}\n",
        MATERIAL_PASS_PRELUDE_WGSL
    );
    let rect = RectF::new(0.0, 0.0, 16.0, 16.0);
    let pass = crate::effects::window_effect_node(
        shader_id, rect, [0.0; 4], surface_id, [0.0; 16], false, 1,
    );
    let tree = crate::test_support::scene_of(97, 1, vec![SceneNode::new(NodeId(2), pass)]);
    let rgba = [0u8, 0, 180, 255].repeat(16 * 16);
    let mut ctx = FrameEvalContext {
        present_time_ns: 9_000_000_000,
        ..FrameEvalContext::default()
    };
    ctx.transition_progress.insert(surface_id.0, 0.4);
    ctx.transition_time_seconds.insert(surface_id.0, 1.0);

    for mut renderer in [cpu(), vulkan()] {
        let tier = renderer.active_tier();
        renderer
            .register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
            .unwrap();
        renderer.set_material_window_effect_role(shader_id, true);
        renderer
            .register_external_surface(
                surface_id,
                16,
                16,
                rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();

        let first = renderer.render_scene(&tree, &ctx, [16, 16]).unwrap();
        let p = px(&first, 8, 8);
        assert!(
            p[0].abs_diff(102) <= 2 && p[1].abs_diff(128) <= 2 && p[2].abs_diff(180) <= 2,
            "{tier:?}: expected R~102 (progress 0.4), G~128 (time 1.0s/2.0), B~180, got {p:?}"
        );

        // Advancing transition_time_seconds alone must invalidate the idle frame.
        let mut ctx2 = ctx.clone();
        ctx2.transition_time_seconds.insert(surface_id.0, 1.8);
        let second = renderer.render_scene(&tree, &ctx2, [16, 16]).unwrap();
        assert!(
            !second.reused_idle_frame,
            "{tier:?}: time change must redraw"
        );
        let p2 = px(&second, 8, 8);
        assert!(
            p2[1].abs_diff(230) <= 2,
            "{tier:?}: expected G~230 (time 1.8s/2.0), got {p2:?}"
        );
    }
}

#[test]
fn custom_window_effect_reads_morph_reach_in_window_size_zw_and_invalidates_idle() {
    let shader_id = ShaderId(0x5eed_c00a);
    let surface_id = seeddesk_scene::SurfaceId(510);
    let wgsl = format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            let src = load_input0(v.uv * mp.input0_size.xy);\n\
            return vec4<f32>(clamp(mp.window_size.z, 0.0, 1.0), clamp(mp.window_size.w, 0.0, 1.0), src.b, 1.0);\n\
        }}\n",
        MATERIAL_PASS_PRELUDE_WGSL
    );
    let rect = RectF::new(0.0, 0.0, 16.0, 16.0);
    let pass = crate::effects::window_effect_node(
        shader_id, rect, [0.0; 4], surface_id, [0.0; 16], false, 1,
    );
    let tree = crate::test_support::scene_of(98, 1, vec![SceneNode::new(NodeId(2), pass)]);
    let rgba = [0u8, 0, 180, 255].repeat(16 * 16);

    for mut renderer in [cpu(), vulkan()] {
        let tier = renderer.active_tier();
        renderer
            .register_material_shader(shader_id, &wgsl, ShaderPolicy::theme_material())
            .unwrap();
        renderer.set_material_window_effect_role(shader_id, true);
        renderer
            .register_external_surface(
                surface_id,
                16,
                16,
                rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();

        // 1. Outside morphs (transition_morph_reach omitted), mp.window_size.zw defaults to (1, 1).
        let ctx_default = FrameEvalContext {
            present_time_ns: 1_000_000_000,
            ..FrameEvalContext::default()
        };
        let default_frame = renderer
            .render_scene(&tree, &ctx_default, [16, 16])
            .unwrap();
        let p0 = px(&default_frame, 8, 8);
        assert!(
            p0[0] >= 253 && p0[1] >= 253 && p0[2].abs_diff(180) <= 2,
            "{tier:?}: expected default morph_reach (1, 1) -> R~255, G~255, B~180, got {p0:?}"
        );

        // 2. Setting transition_morph_reach exposes (rx, ry) in mp.window_size.zw and redraws.
        let mut ctx_morph = ctx_default.clone();
        ctx_morph
            .transition_morph_reach
            .insert(surface_id.0, [0.4, 0.8]);
        let morph_frame = renderer.render_scene(&tree, &ctx_morph, [16, 16]).unwrap();
        assert!(
            !morph_frame.reused_idle_frame,
            "{tier:?}: morph_reach change must invalidate idle frame"
        );
        let p1 = px(&morph_frame, 8, 8);
        assert!(
            p1[0].abs_diff(102) <= 2 && p1[1].abs_diff(204) <= 2 && p1[2].abs_diff(180) <= 2,
            "{tier:?}: expected morph_reach (0.4, 0.8) -> R~102, G~204, B~180, got {p1:?}"
        );

        // 3. Advancing transition_morph_reach alone invalidates idle frame reuse.
        let mut ctx_next = ctx_morph.clone();
        ctx_next
            .transition_morph_reach
            .insert(surface_id.0, [0.75, 0.25]);
        let next_frame = renderer.render_scene(&tree, &ctx_next, [16, 16]).unwrap();
        assert!(
            !next_frame.reused_idle_frame,
            "{tier:?}: advancing morph_reach alone must redraw"
        );
        let p2 = px(&next_frame, 8, 8);
        assert!(
            p2[0].abs_diff(191) <= 2 && p2[1].abs_diff(64) <= 2,
            "{tier:?}: expected morph_reach (0.75, 0.25) -> R~191, G~64, got {p2:?}"
        );
    }

    // 4. CombinedDeformEffectPlan::uniforms also propagates morph_reach into window_size.zw.
    let mut registry = CustomShaderRegistry::new();
    registry
        .register(shader_id, &wgsl, &ShaderPolicy::theme_material())
        .unwrap();
    registry.set_window_effect_role(shader_id, true);
    let resources = ResourceTextureStore::new();
    let effect_pass = seeddesk_scene::SurfaceEffectPass {
        shader_id,
        uniforms: [0.0; 16],
        margin: [0.0; 4],
        window_bounds: rect,
        unscaled_size: [16.0, 16.0],
        reads_backdrop: false,
        quality_cost: 1,
    };
    let mut deform_node = SceneNode::new(
        NodeId(3),
        NodeKind::Mesh3D {
            bounds: rect,
            vertices: Vec::new(),
            indices: Vec::new(),
            material: seeddesk_scene::MaterialRef {
                shader_id: Some(crate::effects::BuiltinEffect::Deform.shader_id()),
                albedo_texture: Some(seeddesk_scene::ResourceId(surface_id.0)),
                ..seeddesk_scene::MaterialRef::default()
            },
            lights: Vec::new(),
        },
    );
    deform_node.surface_effect = Some(Box::new(effect_pass));
    let combined_tree = crate::test_support::scene_of(99, 1, vec![deform_node]);
    let evaluated = combined_tree.evaluate(&FrameEvalContext::default());
    let plan = plan_combined_deform_effect(
        &evaluated.nodes[0],
        &registry,
        QualityBudget::for_level(QualityLevel::Ultra),
        AccessibilityOverrides::default(),
    )
    .expect("combined plan");
    let frame_desc = Pass3dFrame {
        registry: &registry,
        resources: &resources,
        pointer: [0.0; 2],
        overrides: AccessibilityOverrides::default(),
        base_color: ColorRgba([0.0; 4]),
    };
    let default_inputs = crate::effects::FrameInputs::of(0, None, false);
    assert_eq!(
        plan.uniforms(&default_inputs, &frame_desc, [None, None])
            .window_size,
        [16.0, 16.0, 1.0, 1.0]
    );
    let mut ctx = FrameEvalContext::default();
    ctx.transition_morph_reach.insert(surface_id.0, [0.35, 0.9]);
    let morph_inputs = crate::effects::FrameInputs::of(0, Some(&ctx), false);
    assert_eq!(
        plan.uniforms(&morph_inputs, &frame_desc, [None, None])
            .window_size,
        [16.0, 16.0, 0.35, 0.9]
    );
}
