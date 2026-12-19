//! Every tier draws the same pixels: the straight-alpha output convention,
//! translucent scenes composited once, and the output colour transform.
//!
//! The Test Worker Pool's test environment provides software Vulkan and an
//! EGL OpenGL ES 3 driver (`test_environment` in
//! `config/host-requirements.json`), so a GPU tier that cannot start fails
//! these tests instead of skipping them.

use std::sync::Arc;

use seeddesk_scene::{
    ColorRgba, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode, SceneTree, SurfaceId,
};

use crate::color::{ColorSpaceMode, OutputColorTransform, TransferLut};
use crate::engine::{SceneRenderer, SceneRendererConfig};
use crate::test_support::{
    assert_pixel_close as assert_close, create_wgpu_texture, external_surface_node,
    material_pass_node, max_lsb_diff as max_diff, px, render_scene_to_gpu_target, renderer_on,
    scene_of, single_node_scene, solid_box as solid, upload_wgpu_texture, TIERS,
};
use crate::RenderTier;

#[track_caller]
fn group(scene: u64, children: Vec<SceneNode>) -> SceneTree {
    scene_of(scene, 1000, children)
}

/// A translucent scene of half-transparent red over a transparent clear.
fn translucent_overlay() -> SceneTree {
    group(
        1,
        vec![solid(
            1,
            RectF::new(0.0, 0.0, 4.0, 4.0),
            [1.0, 0.0, 0.0, 0.5],
        )],
    )
}

/// The desktop showing external surface 9 at `(0, 0)` over its background.
fn desktop_showing_surface() -> SceneTree {
    single_node_scene(
        2,
        external_surface_node(
            1,
            SurfaceId(9),
            RectF::new(0.0, 0.0, 4.0, 4.0),
            RectF::new(0.0, 0.0, 0.0, 0.0),
            1.0,
        )
        .kind,
    )
}

/// Half-transparent red straight alpha, `[255, 0, 0, 128]`, over white.
const RED_HALF_OVER_WHITE: [u8; 4] = [255, 127, 127, 255];

/// A translucent scene drawn on a transparent clear comes back in straight
/// alpha on every tier, and the desktop composites it once: half-transparent
/// red over white is pink, never the darker pink a second multiplication by
/// alpha made on the GPU tiers.
#[test]
fn a_translucent_scene_composites_once_on_every_tier() {
    let ctx = FrameEvalContext::default();
    for tier in TIERS {
        let mut renderer = renderer_on(tier, SceneRendererConfig::default());
        renderer.set_render_target_key(9);
        renderer.set_background(ColorRgba::TRANSPARENT);
        let overlay = renderer
            .render_scene_shared(&translucent_overlay(), &ctx, [4, 4])
            .unwrap();
        assert_close(
            px(&overlay.pixels, 4, 1, 1),
            [255, 0, 0, 128],
            1,
            &format!("{tier:?} translucent scene output"),
        );
        renderer
            .register_external_surface_shared(
                SurfaceId(9),
                4,
                4,
                Arc::clone(&overlay.pixels),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();

        renderer.set_render_target_key(1);
        renderer.set_background(ColorRgba::WHITE);
        let desktop = renderer
            .render_scene(&desktop_showing_surface(), &ctx, [8, 8])
            .unwrap();
        assert_close(
            px(&desktop.pixels, 8, 1, 1),
            RED_HALF_OVER_WHITE,
            1,
            &format!("{tier:?} desktop over the translucent scene"),
        );
        assert_eq!(
            px(&desktop.pixels, 8, 6, 6),
            [255; 4],
            "{tier:?} background"
        );
    }
}

/// A translucent scene drawn straight into a GPU texture holds straight alpha
/// too, so sampling it into the desktop composites it once.
#[test]
fn a_translucent_scene_drawn_into_a_gpu_texture_composites_once() {
    let ctx = FrameEvalContext::default();
    let mut renderer = renderer_on(RenderTier::Vulkan, SceneRendererConfig::default());
    let device = Arc::clone(renderer.shared_vulkan_device().expect("Tier 2 device"));
    let queue = Arc::clone(renderer.shared_vulkan_queue().expect("Tier 2 queue"));
    let (texture, view) = create_wgpu_texture(
        &device,
        4,
        4,
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        "offscreen scene",
    );

    renderer.set_render_target_key(9);
    renderer.set_background(ColorRgba::TRANSPARENT);
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    render_scene_to_gpu_target(
        &mut renderer,
        &translucent_overlay(),
        &ctx,
        [4, 4],
        &view,
        wgpu::TextureFormat::Rgba8Unorm,
        &mut encoder,
    )
    .unwrap();
    queue.submit([encoder.finish()]);
    renderer.register_external_gpu_texture(
        SurfaceId(9),
        texture,
        view,
        4,
        4,
        false,
        crate::SurfaceAlpha::Straight,
    );

    renderer.set_render_target_key(1);
    renderer.set_background(ColorRgba::WHITE);
    let desktop = renderer
        .render_scene(&desktop_showing_surface(), &ctx, [8, 8])
        .unwrap();
    assert_close(
        px(&desktop.pixels, 8, 1, 1),
        RED_HALF_OVER_WHITE,
        1,
        "desktop over the offscreen scene texture",
    );
}

/// Opaque and blended solid colours away from anti-aliased edges, so every
/// tier blends the same inputs.
fn colour_chart() -> SceneTree {
    let mut boxes = Vec::new();
    let colours = [
        [0.9, 0.2, 0.1, 1.0],
        [0.1, 0.7, 0.3, 1.0],
        [0.2, 0.3, 0.95, 1.0],
        [0.5, 0.5, 0.5, 1.0],
        [0.02, 0.03, 0.04, 1.0],
        [0.98, 0.97, 0.6, 1.0],
    ];
    for (i, colour) in colours.into_iter().enumerate() {
        let x = (i % 3) as f32 * 8.0;
        let y = (i / 3) as f32 * 8.0;
        boxes.push(solid(i as u64 + 1, RectF::new(x, y, 8.0, 8.0), colour));
    }
    boxes.push(solid(
        20,
        RectF::new(4.0, 4.0, 16.0, 8.0),
        [0.3, 0.1, 0.8, 0.5],
    ));
    group(3, boxes)
}

/// A display's colour transform: a primaries matrix, and encode LUTs of
/// different lengths and shapes for each channel.
fn display_transform() -> OutputColorTransform {
    let green: Vec<u16> = (0..17u32)
        .map(|i| ((f64::from(i) / 16.0).powf(0.6) * 65535.0).round() as u16)
        .collect();
    OutputColorTransform {
        matrix: [[0.8, 0.15, 0.05], [0.05, 0.9, 0.05], [0.0, 0.2, 0.8]],
        encode_luts: Some([
            TransferLut::compile(|x| x.powf(1.0 / 2.2)),
            TransferLut::new(green).unwrap(),
            TransferLut::identity(),
        ]),
        opacity: 1.0,
    }
}

#[test]
fn the_output_colour_transform_and_its_luts_apply_on_every_tier() {
    let ctx = FrameEvalContext::default();
    let tree = colour_chart();
    let viewport = [24, 16];
    for mode in [ColorSpaceMode::EncodedSrgb, ColorSpaceMode::LinearFp16] {
        let draw = |tier: RenderTier, transform: OutputColorTransform| {
            let mut renderer = renderer_on(
                tier,
                SceneRendererConfig {
                    background: ColorRgba::BLACK,
                    color_mode: mode,
                    output_transform: transform,
                    ..SceneRendererConfig::default()
                },
            );
            renderer.render_scene(&tree, &ctx, viewport).unwrap().pixels
        };
        let reference = draw(RenderTier::Cpu, display_transform());
        let untransformed = draw(RenderTier::Cpu, OutputColorTransform::default());
        assert!(
            max_diff(&reference, &untransformed) > 20,
            "{mode:?}: the transform visibly changes the reference"
        );
        // Tier 1 blends in encoded sRGB only and reports no linear support.
        let tiers: &[RenderTier] = match mode {
            ColorSpaceMode::EncodedSrgb => &[RenderTier::Gles3, RenderTier::Vulkan],
            ColorSpaceMode::LinearFp16 => &[RenderTier::Vulkan],
        };
        for &tier in tiers {
            let drawn = draw(tier, display_transform());
            let diff = max_diff(&drawn, &reference);
            assert!(
                diff <= 2,
                "{tier:?} {mode:?} differs from Tier 0 by {diff} under the output transform"
            );
        }
    }
}

#[test]
fn output_opacity_scales_alpha_on_every_tier() {
    let ctx = FrameEvalContext::default();
    let tree = colour_chart();
    let transform = OutputColorTransform {
        opacity: 0.5,
        ..OutputColorTransform::default()
    };
    let mut reference = None;
    for tier in TIERS {
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                output_transform: transform.clone(),
                ..SceneRendererConfig::default()
            },
        );
        let pixels = renderer.render_scene(&tree, &ctx, [24, 16]).unwrap().pixels;
        assert_close(
            px(&pixels, 24, 1, 1),
            [230, 51, 26, 128],
            1,
            &format!("{tier:?}"),
        );
        let reference = reference.get_or_insert_with(|| pixels.clone());
        let diff = max_diff(&pixels, reference);
        assert!(diff <= 1, "{tier:?} differs from Tier 0 by {diff}");
    }
}

/// Wayland translucent wl_shm buffers hold premultiplied colour (half-transparent red is [128, 0,
/// 0, 128]); registration convention decides interpretation, and a straight-alpha colour
/// description switches a registered surface to straight.
#[test]
fn a_premultiplied_client_buffer_composites_once_on_every_tier() {
    let ctx = FrameEvalContext::default();
    let buffer = [128u8, 0, 0, 128].repeat(16);
    for tier in TIERS {
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                background: ColorRgba::WHITE,
                ..SceneRendererConfig::default()
            },
        );
        renderer
            .register_external_surface(
                SurfaceId(9),
                4,
                4,
                buffer.clone(),
                crate::SurfaceAlpha::Premultiplied,
            )
            .unwrap();
        let frame = renderer
            .render_scene(&desktop_showing_surface(), &ctx, [8, 8])
            .unwrap();
        assert_close(
            px(&frame.pixels, 8, 1, 1),
            [255, 127, 127, 255],
            1,
            &format!("{tier:?} premultiplied buffer over white"),
        );

        renderer.set_external_surface_alpha(SurfaceId(9), crate::SurfaceAlpha::Straight);
        assert_eq!(
            renderer.external_surface_alpha(SurfaceId(9)),
            Some(crate::SurfaceAlpha::Straight)
        );
        let frame = renderer
            .render_scene(&desktop_showing_surface(), &ctx, [8, 8])
            .unwrap();
        assert!(
            !frame.reused_idle_frame,
            "{tier:?}: the new reading redraws"
        );
        assert_close(
            px(&frame.pixels, 8, 1, 1),
            [191, 127, 127, 255],
            1,
            &format!("{tier:?} the same bytes read straight"),
        );
    }
}

/// The same premultiplied buffer imported as a GPU texture, as a client's
/// DMA-BUF is on Tier 2, composites as the CPU copy does.
#[test]
fn a_premultiplied_client_gpu_texture_composites_once() {
    let ctx = FrameEvalContext::default();
    let mut renderer = renderer_on(
        RenderTier::Vulkan,
        SceneRendererConfig {
            background: ColorRgba::WHITE,
            ..SceneRendererConfig::default()
        },
    );
    let device = Arc::clone(renderer.shared_vulkan_device().expect("Tier 2 device"));
    let queue = Arc::clone(renderer.shared_vulkan_queue().expect("Tier 2 queue"));
    let (texture, view) = upload_wgpu_texture(
        &device,
        &queue,
        [4, 4],
        wgpu::TextureFormat::Rgba8Unorm,
        4,
        &[128u8, 0, 0, 128].repeat(16),
        "client buffer",
    );
    renderer.register_external_gpu_texture(
        SurfaceId(9),
        texture,
        view,
        4,
        4,
        false,
        crate::SurfaceAlpha::Premultiplied,
    );
    let frame = renderer
        .render_scene(&desktop_showing_surface(), &ctx, [8, 8])
        .unwrap();
    assert_close(
        px(&frame.pixels, 8, 1, 1),
        [255, 127, 127, 255],
        1,
        "premultiplied GPU texture over white",
    );
}

/// A custom material pass that shows its first input's red, green and alpha
/// as an opaque colour, so what it read is what the frame holds.
const INPUT_PROBE_WGSL: &str = r"
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let texel = load_input0(v.uv * mp.input0_size.xy);
    return vec4<f32>(texel.r, texel.g, texel.a, 1.0);
}
";

fn input_probe(renderer: &mut SceneRenderer, id: seeddesk_scene::ShaderId) {
    renderer
        .register_material_shader(
            id,
            &format!(
                "{}{INPUT_PROBE_WGSL}",
                crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
            ),
            crate::wgsl::ShaderPolicy::theme_material(),
        )
        .unwrap();
    let hook: crate::pass3d::MaterialCpuHook =
        Arc::new(|f: &crate::pass3d::MaterialFragment<'_>| {
            let size = f.uniforms.input0_size;
            let texel = f.load(0, [f.uv[0] * size[0], f.uv[1] * size[1]]);
            [texel[0], texel[1], texel[3], 1.0]
        });
    renderer
        .set_material_shader_cpu_hook(id, Some(hook))
        .unwrap();
}

fn probe_pass(
    id: u64,
    shader: seeddesk_scene::ShaderId,
    input: seeddesk_scene::MaterialInput,
) -> SceneNode {
    material_pass_node(id, RectF::new(0.0, 0.0, 4.0, 4.0), shader, vec![input], 1)
}

/// Half-transparent red, `[255, 0, 0, 128]` straight, as a probe shows it:
/// its red, green and alpha, opaque.
const HALF_RED_PROBED: [u8; 4] = [255, 0, 128, 255];

/// Custom material passes must read every input as straight encoded sRGB on all tiers and in FP16
/// mode, even though GPU working targets hold translucent backdrops premultiplied (and linear in
/// FP16) and client buffers may be premultiplied.
#[test]
fn a_material_pass_reads_translucent_inputs_straight_and_encoded_on_every_tier() {
    let ctx = FrameEvalContext::default();
    let shader = seeddesk_scene::ShaderId(0x5eed_1a01);
    let backdrop_scene = group(
        3,
        vec![
            solid(1, RectF::new(0.0, 0.0, 4.0, 4.0), [1.0, 0.0, 0.0, 0.5]),
            probe_pass(2, shader, seeddesk_scene::MaterialInput::Backdrop),
        ],
    );
    let surface_scene = group(
        4,
        vec![probe_pass(
            1,
            shader,
            seeddesk_scene::MaterialInput::Surface(SurfaceId(9)),
        )],
    );
    for color_mode in [ColorSpaceMode::EncodedSrgb, ColorSpaceMode::LinearFp16] {
        for tier in TIERS {
            let mut renderer = renderer_on(
                tier,
                SceneRendererConfig {
                    color_mode,
                    background: ColorRgba::TRANSPARENT,
                    pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                    ..SceneRendererConfig::default()
                },
            );
            input_probe(&mut renderer, shader);
            renderer
                .register_external_surface(
                    SurfaceId(9),
                    4,
                    4,
                    [128u8, 0, 0, 128].repeat(16),
                    crate::SurfaceAlpha::Premultiplied,
                )
                .unwrap();
            let what = format!("{tier:?} in {color_mode:?}");
            let frame = renderer
                .render_scene(&backdrop_scene, &ctx, [4, 4])
                .unwrap();
            assert_close(
                px(&frame.pixels, 4, 1, 1),
                HALF_RED_PROBED,
                2,
                &format!("{what}: a translucent backdrop"),
            );
            let frame = renderer.render_scene(&surface_scene, &ctx, [4, 4]).unwrap();
            assert_close(
                px(&frame.pixels, 4, 1, 1),
                HALF_RED_PROBED,
                2,
                &format!("{what}: a premultiplied surface"),
            );
        }
    }
}

/// Surfaces registered as SurfaceAlpha::Opaque with a zero fourth byte must draw opaque on every
/// tier and colour mode across main compositing, built-in window effects, window deform, and custom
/// material passes.
#[test]
fn an_opaque_surface_with_zero_alpha_draws_opaque_on_every_tier() {
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let ctx = FrameEvalContext::default();
    let shader = seeddesk_scene::ShaderId(0x5eed_1a02);
    let surface_id = SurfaceId(9);
    let zero_alpha_red = [200u8, 40, 20, 0].repeat(16);
    let want_opaque = [200u8, 40, 20, 255];
    let want_probed = [200u8, 40, 255, 255];

    let wipe_scene = group(
        10,
        vec![material_pass_node(
            1,
            RectF::new(0.0, 0.0, 4.0, 4.0),
            crate::effects::BuiltinEffect::Wipe.shader_id(),
            vec![seeddesk_scene::MaterialInput::Surface(surface_id)],
            0,
        )],
    );
    let deform_scene = group(
        11,
        vec![SceneNode::new(
            NodeId(1),
            crate::effects::deform::deform_mesh(
                &Lattice::flat(),
                RectF::new(0.0, 0.0, 4.0, 4.0),
                surface_id,
            ),
        )],
    );
    let custom_scene = group(
        12,
        vec![probe_pass(
            1,
            shader,
            seeddesk_scene::MaterialInput::Surface(surface_id),
        )],
    );

    for color_mode in [ColorSpaceMode::EncodedSrgb, ColorSpaceMode::LinearFp16] {
        for tier in TIERS {
            let mut renderer = renderer_on(
                tier,
                SceneRendererConfig {
                    color_mode,
                    background: ColorRgba::WHITE,
                    pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                    ..SceneRendererConfig::default()
                },
            );
            input_probe(&mut renderer, shader);
            renderer
                .register_external_surface(
                    surface_id,
                    4,
                    4,
                    zero_alpha_red.clone(),
                    crate::SurfaceAlpha::Opaque,
                )
                .unwrap();
            let what = format!("{tier:?} in {color_mode:?}");

            let composite = renderer
                .render_scene(&desktop_showing_surface(), &ctx, [8, 8])
                .unwrap();
            assert_close(
                px(&composite.pixels, 8, 1, 1),
                want_opaque,
                2,
                &format!("{what}: opaque composite"),
            );

            let wipe = renderer.render_scene(&wipe_scene, &ctx, [4, 4]).unwrap();
            assert_close(
                px(&wipe.pixels, 4, 1, 1),
                want_opaque,
                2,
                &format!("{what}: opaque window effect"),
            );

            let deform = renderer.render_scene(&deform_scene, &ctx, [4, 4]).unwrap();
            assert_close(
                px(&deform.pixels, 4, 1, 1),
                want_opaque,
                2,
                &format!("{what}: opaque window deform"),
            );

            let custom = renderer.render_scene(&custom_scene, &ctx, [4, 4]).unwrap();
            assert_close(
                px(&custom.pixels, 4, 1, 1),
                want_probed,
                2,
                &format!("{what}: opaque custom material pass"),
            );
        }
    }
}

fn translucent_group(id: u64, opacity: f32, animated: bool, children: Vec<NodeId>) -> SceneNode {
    let mut node = SceneNode::new(
        NodeId(id),
        NodeKind::Group {
            transform: seeddesk_scene::Transform3D::IDENTITY,
            clip: None,
            opacity: if animated { 1.0 } else { opacity },
            tile_cache: seeddesk_scene::TileCacheHint::Auto,
            children,
        },
    );
    if animated {
        let hold = |offset| seeddesk_scene::Keyframe {
            offset,
            value: seeddesk_scene::AnimationValue::Scalar(opacity),
            curve: seeddesk_scene::AnimationCurve::Linear,
        };
        seeddesk_scene::bind_animation(
            &mut node,
            seeddesk_scene::AnimationBinding {
                property: seeddesk_scene::AnimatableProperty::Opacity,
                track: seeddesk_scene::AnimationTrack::Keyframes {
                    start_time_ns: 0,
                    duration_ns: 2_000_000_000,
                    loop_mode: seeddesk_scene::LoopMode::Once,
                    keyframes: vec![hold(0.0), hold(1.0)],
                    reduce_motion_snap: false,
                },
            },
        );
    }
    node
}

const OPAQUE_RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const OPAQUE_BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

fn half_transparent_overlap(animated: bool) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(3));
    tree.upsert_node(solid(1, RectF::new(0.0, 0.0, 6.0, 6.0), OPAQUE_RED))
        .unwrap();
    tree.upsert_node(solid(2, RectF::new(3.0, 3.0, 6.0, 6.0), OPAQUE_BLUE))
        .unwrap();
    tree.upsert_node(translucent_group(
        10,
        0.5,
        animated,
        vec![NodeId(1), NodeId(2)],
    ))
    .unwrap();
    tree.set_root(Some(NodeId(10))).unwrap();
    tree
}

fn nested_half_transparent_overlap(animated: bool) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(4));
    tree.upsert_node(solid(1, RectF::new(0.0, 0.0, 6.0, 6.0), OPAQUE_RED))
        .unwrap();
    tree.upsert_node(solid(2, RectF::new(3.0, 3.0, 6.0, 6.0), OPAQUE_BLUE))
        .unwrap();
    tree.upsert_node(solid(3, RectF::new(6.0, 6.0, 4.0, 4.0), OPAQUE_RED))
        .unwrap();
    tree.upsert_node(translucent_group(
        11,
        0.5,
        animated,
        vec![NodeId(2), NodeId(3)],
    ))
    .unwrap();
    tree.upsert_node(translucent_group(
        10,
        0.5,
        animated,
        vec![NodeId(1), NodeId(11)],
    ))
    .unwrap();
    tree.set_root(Some(NodeId(10))).unwrap();
    tree
}

/// A translucent group draws overlapping children as one layer faded once on every tier, with
/// animated 0.5 opacity matching static 0.5 so covered red never bleeds through blue.
#[test]
fn a_translucent_group_fades_its_overlapping_children_as_one_layer_on_every_tier() {
    // Halfway through the animation, which holds the opacity at 0.5.
    let ctx = FrameEvalContext {
        present_time_ns: 1_000_000_000,
        ..FrameEvalContext::default()
    };
    let viewport = [12, 12];
    for mode in [ColorSpaceMode::EncodedSrgb, ColorSpaceMode::LinearFp16] {
        // Tier 1 blends in encoded sRGB only and reports no linear support.
        let tiers: &[RenderTier] = match mode {
            ColorSpaceMode::EncodedSrgb => &TIERS,
            ColorSpaceMode::LinearFp16 => &[RenderTier::Cpu, RenderTier::Vulkan],
        };
        let mut reference: Option<Vec<u8>> = None;
        for &tier in tiers {
            let mut renderer = renderer_on(
                tier,
                SceneRendererConfig {
                    background: ColorRgba::WHITE,
                    color_mode: mode,
                    ..SceneRendererConfig::default()
                },
            );
            let what = format!("{tier:?} in {mode:?}");
            let still = renderer
                .render_scene(&half_transparent_overlap(false), &ctx, viewport)
                .unwrap();
            let fading = renderer
                .render_scene(&half_transparent_overlap(true), &ctx, viewport)
                .unwrap();
            assert!(fading.has_active_animations, "{what}: the fade animates");
            // Half opacity over white: blue alone where the boxes overlap,
            // red alone where only red is.
            let (overlap, red_alone) = match mode {
                ColorSpaceMode::EncodedSrgb => ([128, 128, 255, 255], [255, 128, 128, 255]),
                ColorSpaceMode::LinearFp16 => ([188, 188, 255, 255], [255, 188, 188, 255]),
            };
            for (frame, state) in [(&still, "at rest"), (&fading, "fading")] {
                assert_close(
                    px(&frame.pixels, 12, 4, 4),
                    overlap,
                    1,
                    &format!("{what} {state}: the overlap shows only blue"),
                );
                assert_close(
                    px(&frame.pixels, 12, 1, 1),
                    red_alone,
                    1,
                    &format!("{what} {state}: red alone"),
                );
            }
            assert_eq!(
                still.pixels, fading.pixels,
                "{what}: the animated fade draws the group at rest"
            );

            // A translucent group inside another: each fades its own layer
            // once. Blue at half opacity over red, at half opacity over
            // white.
            let nested_still = renderer
                .render_scene(&nested_half_transparent_overlap(false), &ctx, viewport)
                .unwrap();
            let nested_fading = renderer
                .render_scene(&nested_half_transparent_overlap(true), &ctx, viewport)
                .unwrap();
            if mode == ColorSpaceMode::EncodedSrgb {
                assert_close(
                    px(&nested_still.pixels, 12, 4, 4),
                    [191, 128, 191, 255],
                    2,
                    &format!("{what}: nested groups fade once each"),
                );
            }
            assert_eq!(
                nested_still.pixels, nested_fading.pixels,
                "{what}: nested animated fades draw the groups at rest"
            );

            let frames = [still.pixels, nested_still.pixels].concat();
            let reference = reference.get_or_insert_with(|| frames.clone());
            let diff = max_diff(&frames, reference);
            assert!(diff <= 2, "{what} differs from Tier 0 by {diff}");
        }
    }
}

/// A group containing a client surface is drawn straight with its opacity folded into leaves rather
/// than as one layer, so nested isolated groups inside it carry both opacities.
fn overlap_under_a_group_drawn_straight(nested: bool) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(5));
    tree.upsert_node(solid(1, RectF::new(0.0, 0.0, 6.0, 6.0), OPAQUE_RED))
        .unwrap();
    tree.upsert_node(solid(2, RectF::new(3.0, 3.0, 6.0, 6.0), OPAQUE_BLUE))
        .unwrap();
    tree.upsert_node(solid(3, RectF::new(6.0, 6.0, 3.0, 3.0), OPAQUE_RED))
        .unwrap();
    tree.upsert_node(external_surface_node(
        4,
        SurfaceId(9),
        RectF::new(10.0, 10.0, 4.0, 4.0),
        RectF::new(0.0, 0.0, 0.0, 0.0),
        1.0,
    ))
    .unwrap();
    let isolated = if nested {
        tree.upsert_node(translucent_group(
            21,
            0.5,
            false,
            vec![NodeId(2), NodeId(3)],
        ))
        .unwrap();
        translucent_group(20, 0.5, false, vec![NodeId(1), NodeId(21)])
    } else {
        translucent_group(20, 0.5, false, vec![NodeId(1), NodeId(2)])
    };
    tree.upsert_node(isolated).unwrap();
    tree.upsert_node(translucent_group(
        10,
        0.5,
        false,
        vec![NodeId(20), NodeId(4)],
    ))
    .unwrap();
    tree.set_root(Some(NodeId(10))).unwrap();
    tree
}

/// An isolated group inside a straight-drawn translucent group fades once by both opacities without
/// leaving the outer opacity inside the layer (which would bleed red through blue), across all
/// tiers and colour modes.
#[test]
fn a_layer_inside_a_translucent_group_drawn_straight_fades_once_on_every_tier() {
    let ctx = FrameEvalContext::default();
    let viewport = [16, 16];
    for mode in [ColorSpaceMode::EncodedSrgb, ColorSpaceMode::LinearFp16] {
        let tiers: &[RenderTier] = match mode {
            ColorSpaceMode::EncodedSrgb => &TIERS,
            ColorSpaceMode::LinearFp16 => &[RenderTier::Cpu, RenderTier::Vulkan],
        };
        // Blue at a quarter over white; red at a quarter over white; blue at
        // half over red, at a quarter over white.
        let (overlap, red_alone, nested_overlap) = match mode {
            ColorSpaceMode::EncodedSrgb => (
                [191, 191, 255, 255],
                [255, 191, 191, 255],
                [223, 191, 223, 255],
            ),
            ColorSpaceMode::LinearFp16 => (
                [225, 225, 255, 255],
                [255, 225, 225, 255],
                [240, 225, 240, 255],
            ),
        };
        let mut reference: Option<Vec<u8>> = None;
        for &tier in tiers {
            let mut renderer = renderer_on(
                tier,
                SceneRendererConfig {
                    background: ColorRgba::WHITE,
                    color_mode: mode,
                    ..SceneRendererConfig::default()
                },
            );
            renderer
                .register_external_surface(
                    SurfaceId(9),
                    4,
                    4,
                    [0u8, 255, 0, 255].repeat(16),
                    crate::SurfaceAlpha::Straight,
                )
                .unwrap();
            let what = format!("{tier:?} in {mode:?}");
            let single = renderer
                .render_scene(&overlap_under_a_group_drawn_straight(false), &ctx, viewport)
                .unwrap();
            assert_close(
                px(&single.pixels, 16, 4, 4),
                overlap,
                1,
                &format!("{what}: the overlap shows only blue"),
            );
            assert_close(
                px(&single.pixels, 16, 1, 1),
                red_alone,
                1,
                &format!("{what}: red alone"),
            );
            let nested = renderer
                .render_scene(&overlap_under_a_group_drawn_straight(true), &ctx, viewport)
                .unwrap();
            assert_close(
                px(&nested.pixels, 16, 4, 4),
                nested_overlap,
                2,
                &format!("{what}: nested groups fade once each"),
            );
            let frames = [single.pixels, nested.pixels].concat();
            let reference = reference.get_or_insert_with(|| frames.clone());
            let diff = max_diff(&frames, reference);
            assert!(diff <= 2, "{what} differs from Tier 0 by {diff}");
        }
    }
}

/// Translucent group containing a picture-tile-cached opaque group; setting with_surface adds
/// client surface 9, forcing the outer group to draw straight instead of as one layer.
fn cached_pair_in_a_translucent_group(with_surface: bool) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(6));
    tree.upsert_node(solid(1, RectF::new(0.0, 0.0, 6.0, 6.0), OPAQUE_RED))
        .unwrap();
    tree.upsert_node(solid(2, RectF::new(3.0, 3.0, 6.0, 6.0), OPAQUE_BLUE))
        .unwrap();
    tree.upsert_node(solid(
        3,
        RectF::new(10.0, 0.0, 4.0, 4.0),
        [0.0, 1.0, 0.0, 1.0],
    ))
    .unwrap();
    tree.upsert_node(SceneNode::new(
        NodeId(20),
        NodeKind::Group {
            transform: seeddesk_scene::Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: seeddesk_scene::TileCacheHint::Cache,
            children: vec![NodeId(1), NodeId(2)],
        },
    ))
    .unwrap();
    let mut children = vec![NodeId(20), NodeId(3)];
    if with_surface {
        tree.upsert_node(external_surface_node(
            4,
            SurfaceId(9),
            RectF::new(10.0, 10.0, 4.0, 4.0),
            RectF::new(0.0, 0.0, 0.0, 0.0),
            1.0,
        ))
        .unwrap();
        children.push(NodeId(4));
    }
    tree.upsert_node(translucent_group(10, 0.5, false, children))
        .unwrap();
    tree.set_root(Some(NodeId(10))).unwrap();
    tree
}

/// Guards against stale picture-tile reuse when a translucent group toggles between isolated layer
/// and straight drawing with unchanged leaves: Tier 0 must damage the whole group so neither mode
/// serves tiles cached in the other.
#[test]
fn a_group_switching_between_layer_and_straight_redraws_correctly_on_every_tier() {
    let ctx = FrameEvalContext::default();
    let viewport = [16, 16];
    let fresh = |tier: RenderTier| {
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                background: ColorRgba::WHITE,
                ..SceneRendererConfig::default()
            },
        );
        renderer
            .register_external_surface(
                SurfaceId(9),
                4,
                4,
                [0u8, 255, 0, 255].repeat(16),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
        renderer
    };
    let mut reference: Option<Vec<u8>> = None;
    for tier in TIERS {
        let mut renderer = fresh(tier);
        let mut frames = Vec::new();
        for with_surface in [false, true, false, true] {
            let tree = cached_pair_in_a_translucent_group(with_surface);
            let what = format!("{tier:?} with the surface {with_surface}");
            let drawn = renderer.render_scene(&tree, &ctx, viewport).unwrap();
            let first = fresh(tier).render_scene(&tree, &ctx, viewport).unwrap();
            assert_eq!(
                drawn.pixels, first.pixels,
                "{what}: the frame draws what a first frame draws"
            );
            // As one layer, only blue shows where the boxes overlap; drawn
            // straight, each box fades on its own and red shows through.
            let overlap = if with_surface {
                [128, 64, 191, 255]
            } else {
                [128, 128, 255, 255]
            };
            assert_close(
                px(&drawn.pixels, 16, 4, 4),
                overlap,
                1,
                &format!("{what}: the overlap"),
            );
            assert_close(
                px(&drawn.pixels, 16, 1, 1),
                [255, 128, 128, 255],
                1,
                &format!("{what}: red alone"),
            );
            frames.extend(drawn.pixels);
        }
        let reference = reference.get_or_insert_with(|| frames.clone());
        let diff = max_diff(&frames, reference);
        assert!(diff <= 2, "{tier:?} differs from Tier 0 by {diff}");
    }
}

fn rgba8(rgba: [u8; 4]) -> ColorRgba {
    ColorRgba([
        f32::from(rgba[0]) / 255.0,
        f32::from(rgba[1]) / 255.0,
        f32::from(rgba[2]) / 255.0,
        f32::from(rgba[3]) / 255.0,
    ])
}

fn wave_field_tree(viewport: [u32; 2], walls: Vec<RectF>) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(7));
    tree.upsert_node(SceneNode::new(
        NodeId(1),
        NodeKind::WaveField {
            bounds: RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32),
            base: rgba8([22, 46, 54, 255]),
            crest: rgba8([210, 232, 236, 255]),
            swell: rgba8([58, 108, 118, 255]),
            trough: rgba8([10, 24, 30, 255]),
            speed: 47.0,
            damping: 1.35,
            displacement: 0.6,
            walls,
        },
    ))
    .unwrap();
    tree.set_root(Some(NodeId(1))).unwrap();
    tree
}

/// A [`NodeKind::WaveField`] produces the same still water, displaced and
/// propagating ripples, settled idle reuse, and accessibility stripping on
/// Tier 0 (CPU), Tier 1 (GLES 3), and Tier 2 (Vulkan).
#[test]
fn wave_field_matches_across_tiers_and_settles_to_idle() {
    let viewport = [160, 90];
    let wall_a = vec![RectF::new(40.0, 25.0, 32.0, 24.0)];
    let wall_b = vec![RectF::new(56.0, 25.0, 32.0, 24.0)];
    let tree_a = wave_field_tree(viewport, wall_a);
    let tree_b = wave_field_tree(viewport, wall_b);

    let mut ref_still: Option<Vec<u8>> = None;
    let mut ref_displaced: Option<Vec<u8>> = None;
    let mut ref_propagated: Option<Vec<u8>> = None;

    for tier in TIERS {
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                background: rgba8([20, 30, 40, 255]),
                pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                ..SceneRendererConfig::default()
            },
        );

        let ctx0 = FrameEvalContext {
            present_time_ns: 1_000_000_000,
            ..FrameEvalContext::default()
        };
        let f0 = renderer.render_scene(&tree_a, &ctx0, viewport).unwrap();
        assert!(!f0.has_active_animations, "{tier:?}: initial basin is calm");

        // Unchanged walls reuse the cached idle frame.
        let ctx1 = FrameEvalContext {
            present_time_ns: 1_016_000_000,
            ..FrameEvalContext::default()
        };
        let f1 = renderer.render_scene(&tree_a, &ctx1, viewport).unwrap();
        assert!(
            f1.reused_idle_frame,
            "{tier:?}: calm basin reuses idle frame"
        );
        assert!(!f1.has_active_animations);

        // Moving a window wall displaces the water and activates animation.
        let ctx2 = FrameEvalContext {
            present_time_ns: 1_032_000_000,
            ..FrameEvalContext::default()
        };
        let f2 = renderer.render_scene(&tree_b, &ctx2, viewport).unwrap();
        assert!(!f2.reused_idle_frame);
        assert!(
            f2.has_active_animations,
            "{tier:?}: moving wall wakes waves"
        );
        assert_ne!(f2.pixels, f0.pixels, "{tier:?}: wave impulse alters water");

        // Holding walls still lets the wave travel across the basin.
        let ctx3 = FrameEvalContext {
            present_time_ns: 1_082_000_000,
            ..FrameEvalContext::default()
        };
        let f3 = renderer.render_scene(&tree_b, &ctx3, viewport).unwrap();
        assert!(!f3.reused_idle_frame);
        assert!(f3.has_active_animations, "{tier:?}: wave keeps propagating");
        assert_ne!(f3.pixels, f2.pixels, "{tier:?}: wave advances over time");

        // After decay (> 6 / damping seconds), the basin settles flat and stops animating.
        let ctx4 = FrameEvalContext {
            present_time_ns: 12_000_000_000,
            ..FrameEvalContext::default()
        };
        let f4 = renderer.render_scene(&tree_b, &ctx4, viewport).unwrap();
        assert!(
            !f4.has_active_animations,
            "{tier:?}: settled basin stops animating"
        );
        assert!(
            max_diff(&f4.pixels, &f0.pixels) <= 2,
            "{tier:?}: settled water returns to calm appearance"
        );

        let ctx5 = FrameEvalContext {
            present_time_ns: 12_016_000_000,
            ..FrameEvalContext::default()
        };
        let f5 = renderer.render_scene(&tree_b, &ctx5, viewport).unwrap();
        assert!(
            f5.reused_idle_frame,
            "{tier:?}: settled basin reuses idle frame"
        );

        // Accessibility overrides strip the wave field back to the solid background.
        renderer.set_accessibility(crate::quality::AccessibilityOverrides {
            reduce_motion: true,
            ..Default::default()
        });
        let f6 = renderer.render_scene(&tree_b, &ctx5, viewport).unwrap();
        assert!(!f6.has_active_animations);
        assert_eq!(px(&f6.pixels, viewport[0], 10, 10), [20, 30, 40, 255]);

        let still_ref = ref_still.get_or_insert_with(|| f0.pixels.clone());
        let d0 = max_diff(&f0.pixels, still_ref);
        assert!(d0 <= 2, "{tier:?}: still water differs from Tier 0 by {d0}");

        let disp_ref = ref_displaced.get_or_insert_with(|| f2.pixels.clone());
        let d2 = max_diff(&f2.pixels, disp_ref);
        assert!(
            d2 <= 3,
            "{tier:?}: displaced wave differs from Tier 0 by {d2}"
        );

        let prop_ref = ref_propagated.get_or_insert_with(|| f3.pixels.clone());
        let d3 = max_diff(&f3.pixels, prop_ref);
        assert!(
            d3 <= 3,
            "{tier:?}: propagated wave differs from Tier 0 by {d3}"
        );
    }
}

/// [`NodeKind::ContourChart`] and [`NodeKind::MagneticField`] match across
/// Tier 0 (CPU), Tier 1 (GLES 3), and Tier 2 (Vulkan), reuse idle frames
/// without waking, and respect High contrast and Reduce motion overrides.
#[test]
fn contour_chart_and_magnetic_field_match_across_tiers() {
    use seeddesk_scene::{ContourBand, MagneticDipole};
    let viewport = [320, 180];
    let bounds = RectF::new(0.0, 0.0, 320.0, 180.0);

    let mut chart_tree = SceneTree::new(SceneId(8));
    chart_tree
        .upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::ContourChart {
                bounds,
                reach: 30.0,
                roughness: 84.0,
                deep: rgba8([6, 35, 62, 255]),
                ink: rgba8([158, 218, 218, 255]),
                coast: rgba8([23, 47, 54, 255]),
                bands: vec![
                    ContourBand {
                        level: -38.0,
                        fill: rgba8([17, 80, 113, 255]),
                    },
                    ContourBand {
                        level: -12.0,
                        fill: rgba8([87, 169, 166, 255]),
                    },
                    ContourBand {
                        level: 0.0,
                        fill: rgba8([255, 222, 153, 255]),
                    },
                    ContourBand {
                        level: 10.0,
                        fill: rgba8([218, 183, 122, 255]),
                    },
                    ContourBand {
                        level: 47.0,
                        fill: rgba8([109, 153, 119, 255]),
                    },
                ],
                walls: vec![
                    RectF::new(40.0, 50.0, 70.0, 50.0),
                    RectF::new(190.0, 60.0, 70.0, 50.0),
                ],
            },
        ))
        .unwrap();
    chart_tree.set_root(Some(NodeId(1))).unwrap();

    let mut mag_tree = SceneTree::new(SceneId(9));
    mag_tree
        .upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::MagneticField {
                bounds,
                pitch: 14.0,
                core: 22.0,
                strength: 117.0,
                step: 12.0,
                glass: rgba8([10, 25, 32, 255]),
                iron: rgba8([123, 209, 220, 255]),
                filament: rgba8([255, 241, 191, 255]),
                dipoles: vec![
                    MagneticDipole {
                        north: [120.0, 90.0],
                        south: [30.0, 90.0],
                    },
                    MagneticDipole {
                        north: [290.0, 90.0],
                        south: [200.0, 90.0],
                    },
                ],
            },
        ))
        .unwrap();
    mag_tree.set_root(Some(NodeId(1))).unwrap();

    let mut ref_chart: Option<Vec<u8>> = None;
    let mut ref_mag: Option<Vec<u8>> = None;
    let mut failures = Vec::new();

    for tier in TIERS {
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                background: rgba8([20, 30, 40, 255]),
                pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                ..SceneRendererConfig::default()
            },
        );
        let ctx = FrameEvalContext::default();

        let c0 = renderer.render_scene(&chart_tree, &ctx, viewport).unwrap();
        assert!(
            !c0.has_active_animations,
            "{tier:?}: contour chart is still"
        );
        let c1 = renderer.render_scene(&chart_tree, &ctx, viewport).unwrap();
        assert!(
            c1.reused_idle_frame,
            "{tier:?}: contour chart reuses idle frame"
        );
        let chart_ref = ref_chart.get_or_insert_with(|| c0.pixels.clone());
        let dc = max_diff(&c0.pixels, chart_ref);
        assert!(
            dc <= 2,
            "{tier:?}: contour chart differs from Tier 0 by {dc}"
        );

        let m0 = renderer.render_scene(&mag_tree, &ctx, viewport).unwrap();
        assert!(
            !m0.has_active_animations,
            "{tier:?}: magnetic field is still"
        );
        let m1 = renderer.render_scene(&mag_tree, &ctx, viewport).unwrap();
        assert!(
            m1.reused_idle_frame,
            "{tier:?}: magnetic field reuses idle frame"
        );
        let mag_ref = ref_mag.get_or_insert_with(|| m0.pixels.clone());
        let dm = max_diff(&m0.pixels, mag_ref);
        if dm > 3 {
            let mut worst_list = Vec::new();
            let mut over = 0usize;
            for y in 0..viewport[1] {
                for x in 0..viewport[0] {
                    let a = px(&m0.pixels, viewport[0], x, y);
                    let b = px(mag_ref, viewport[0], x, y);
                    let d = a
                        .into_iter()
                        .zip(b)
                        .map(|(u, v)| u.abs_diff(v))
                        .max()
                        .unwrap_or(0);
                    if d > 3 {
                        over += 1;
                        if worst_list.len() < 8 {
                            worst_list.push((x, y, d, a, b));
                        }
                    }
                }
            }
            failures.push(format!(
                "{tier:?}: magnetic field differs from Tier 0 by {dm} ({over} px above 3, samples={worst_list:?})"
            ));
        }

        renderer.set_accessibility(crate::quality::AccessibilityOverrides {
            high_contrast: true,
            ..Default::default()
        });
        let stripped = renderer.render_scene(&chart_tree, &ctx, viewport).unwrap();
        assert_eq!(px(&stripped.pixels, viewport[0], 10, 10), [20, 30, 40, 255]);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn optics_tree(viewport: [u32; 2], walls: Vec<RectF>) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(8));
    tree.upsert_node(SceneNode::new(
        NodeId(1),
        NodeKind::Optics {
            bounds: RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32),
            centre: [280, 360],
            height: 320,
            apex: 60,
            rise: 25,
            red_index: 1470,
            dispersion: 160,
            bounces: 2,
            warm: rgba8([255, 240, 207, 255]),
            walls,
        },
    ))
    .unwrap();
    tree.set_root(Some(NodeId(1))).unwrap();
    tree
}

fn optics_similarity(a: &[u8], b: &[u8]) -> (f64, f64) {
    assert_eq!(a.len(), b.len());
    let pixels = a.len() / 4;
    let mut sum_diff = 0u64;
    let mut close_pixels = 0usize;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let mut pmax = 0u8;
        for c in 0..4 {
            let d = pa[c].abs_diff(pb[c]);
            sum_diff += u64::from(d);
            pmax = pmax.max(d);
        }
        if pmax <= 3 {
            close_pixels += 1;
        }
    }
    let mean_channel_diff = sum_diff as f64 / a.len().max(1) as f64;
    let close_ratio = close_pixels as f64 / pixels.max(1) as f64;
    (mean_channel_diff, close_ratio)
}

/// A [`NodeKind::Optics`] node renders matching beams, reflections, closed
/// shutter, idle frame reuse, and accessibility stripping across Tier 0 (CPU),
/// Tier 1 (GLES 3), and Tier 2 (Vulkan, both SDR sRGB and Linear FP16).
#[test]
fn optics_matches_across_tiers_and_reuses_idle_frames() {
    let viewport = [320, 180];
    let bg = rgba8([10, 12, 20, 255]);
    let wall_a = vec![
        RectF::new(235.0, 16.0, 50.0, 82.0),
        RectF::new(120.0, 108.0, 80.0, 50.0),
    ];
    let wall_b = vec![
        RectF::new(205.0, 16.0, 50.0, 82.0),
        RectF::new(120.0, 108.0, 80.0, 50.0),
    ];
    let wall_closed = vec![RectF::new(0.0, 0.0, 24.0, 180.0)];
    let tree_a = optics_tree(viewport, wall_a);
    let tree_b = optics_tree(viewport, wall_b);
    let tree_closed = optics_tree(viewport, wall_closed);

    for color_mode in [ColorSpaceMode::EncodedSrgb, ColorSpaceMode::LinearFp16] {
        let tiers: &[RenderTier] = match color_mode {
            ColorSpaceMode::EncodedSrgb => {
                &[RenderTier::Cpu, RenderTier::Gles3, RenderTier::Vulkan]
            }
            ColorSpaceMode::LinearFp16 => &[RenderTier::Cpu, RenderTier::Vulkan],
        };
        let mut ref_a: Option<Vec<u8>> = None;
        let mut ref_b: Option<Vec<u8>> = None;

        for &tier in tiers {
            let label = format!("{tier:?}/{color_mode:?}");
            let mut renderer = renderer_on(
                tier,
                SceneRendererConfig {
                    background: bg,
                    color_mode,
                    pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                    ..SceneRendererConfig::default()
                },
            );
            let ctx0 = FrameEvalContext {
                present_time_ns: 1_000_000_000,
                ..FrameEvalContext::default()
            };
            let f0 = renderer.render_scene(&tree_a, &ctx0, viewport).unwrap();
            assert!(!f0.has_active_animations, "{label}: optics is stateless");

            // Unchanged walls reuse the cached idle frame.
            let ctx1 = FrameEvalContext {
                present_time_ns: 1_016_000_000,
                ..FrameEvalContext::default()
            };
            let f1 = renderer.render_scene(&tree_a, &ctx1, viewport).unwrap();
            assert!(
                f1.reused_idle_frame,
                "{label}: stationary optics reuses idle frame"
            );

            // Moving a window wall changes the reflected fan immediately.
            let ctx2 = FrameEvalContext {
                present_time_ns: 1_032_000_000,
                ..FrameEvalContext::default()
            };
            let f2 = renderer.render_scene(&tree_b, &ctx2, viewport).unwrap();
            assert!(!f2.reused_idle_frame);
            assert_ne!(f2.pixels, f0.pixels, "{label}: moving mirror updates beams");

            // Covering the source closes the shutter cleanly back to background.
            let ctx3 = FrameEvalContext {
                present_time_ns: 1_048_000_000,
                ..FrameEvalContext::default()
            };
            let f_closed = renderer
                .render_scene(&tree_closed, &ctx3, viewport)
                .unwrap();
            assert_eq!(
                px(&f_closed.pixels, viewport[0], 160, 90),
                [10, 12, 20, 255]
            );
            assert!(
                f_closed
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|&p| p == [10, 12, 20, 255]),
                "{label}: closed shutter draws no stray pixels"
            );

            // Accessibility override strips optics back to solid background.
            renderer.set_accessibility(crate::quality::AccessibilityOverrides {
                high_contrast: true,
                ..Default::default()
            });
            let f_hc = renderer.render_scene(&tree_b, &ctx3, viewport).unwrap();
            assert!(
                f_hc.pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|&p| p == [10, 12, 20, 255]),
                "{label}: high contrast strips optics"
            );

            let a_ref = ref_a.get_or_insert_with(|| f0.pixels.clone());
            let (mean_a, close_a) = optics_similarity(&f0.pixels, a_ref);
            assert!(
                mean_a <= 1.0 && close_a >= 0.985,
                "{label}: pose A diverged from Tier 0 (mean={mean_a:.3}, close={close_a:.4})"
            );

            let b_ref = ref_b.get_or_insert_with(|| f2.pixels.clone());
            let (mean_b, close_b) = optics_similarity(&f2.pixels, b_ref);
            assert!(
                mean_b <= 1.0 && close_b >= 0.985,
                "{label}: pose B diverged from Tier 0 (mean={mean_b:.3}, close={close_b:.4})"
            );
        }
    }
}
