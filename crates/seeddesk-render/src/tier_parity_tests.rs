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
/// tier and colour mode across main compositing, window deform, and custom material passes such as
/// window effects.
#[test]
fn an_opaque_surface_with_zero_alpha_draws_opaque_on_every_tier() {
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let ctx = FrameEvalContext::default();
    let shader = seeddesk_scene::ShaderId(0x5eed_1a02);
    let surface_id = SurfaceId(9);
    let zero_alpha_red = [200u8, 40, 20, 0].repeat(16);
    let want_opaque = [200u8, 40, 20, 255];
    let want_probed = [200u8, 40, 255, 255];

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

fn push_vector_cmd(out: &mut Vec<u8>, verb: u32, args: [f32; 6]) {
    out.extend_from_slice(&verb.to_le_bytes());
    for value in args {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

/// Sanitized `OutputSnapshot.vector_paths` (`EmittedVectorPath` covering even-odd holes,
/// fill+stroke, cubic/quad curves, caps/joins/miter limit, translucent opacity, and anti-spoof
/// protected-zone filtering) must render identically (`<= 2 LSB`) across Tier 0 CPU, Tier 1
/// GLES3, and Tier 2 Vulkan at both 100% and 200% scale.
#[test]
fn emitted_vector_paths_render_identically_across_tiers_at_100_and_200_percent() {
    use crate::sandbox::{
        DecorationLayer, EventModes, HostProtectedZones, ProtectedZoneKind, ThemeSandboxConfig,
        ThemeSandboxFactory, WorldPolicy, WorldRenderRequest, WorldVmFactory, WorldVmRunner,
        HOST_MODULE_NAME, MAX_DATA_TEXTURE_SLOTS, SANDBOX_VECTOR_COMMAND_BYTES,
        VECTOR_PATH_CAP_SHIFT, VECTOR_PATH_EVEN_ODD, VECTOR_PATH_FILL, VECTOR_PATH_JOIN_SHIFT,
        VECTOR_PATH_STROKE,
    };
    use crate::test_support::wasm::{op_call, op_drop, op_f32_const, op_i32_const, ValType};

    let _ = MAX_DATA_TEXTURE_SLOTS;
    // Path 1 (at 0x0000): Nested even-odd squares (outer 6..58, inner hole 18..46) with fill +
    // round-cap/bevel-join stroke and 0.8 opacity on Background.
    let mut path_even_odd = Vec::new();
    push_vector_cmd(&mut path_even_odd, 0, [6.0, 6.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_even_odd, 1, [58.0, 6.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_even_odd, 1, [58.0, 58.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_even_odd, 1, [6.0, 58.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_even_odd, 4, [0.0; 6]);
    push_vector_cmd(&mut path_even_odd, 0, [18.0, 18.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_even_odd, 1, [46.0, 18.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_even_odd, 1, [46.0, 46.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_even_odd, 1, [18.0, 46.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_even_odd, 4, [0.0; 6]);
    let count_even_odd = (path_even_odd.len() / SANDBOX_VECTOR_COMMAND_BYTES) as i32;

    // Path 2 (at 0x0400): Open quadratic + cubic curve ribbon stroked with square caps and miter
    // join on Background.
    let mut path_curve = Vec::new();
    push_vector_cmd(&mut path_curve, 0, [66.0, 12.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_curve, 2, [96.0, 2.0, 114.0, 26.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_curve, 3, [120.0, 48.0, 72.0, 54.0, 68.0, 40.0]);
    let count_curve = (path_curve.len() / SANDBOX_VECTOR_COMMAND_BYTES) as i32;

    // Path 3 (at 0x0800): Foreground spoof attempt overlapping protected host text zone
    // (must be stripped by sanitize_decorations).
    let mut path_spoof = Vec::new();
    push_vector_cmd(&mut path_spoof, 0, [18.0, 18.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_spoof, 1, [46.0, 18.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_spoof, 1, [46.0, 46.0, 0.0, 0.0, 0.0, 0.0]);
    push_vector_cmd(&mut path_spoof, 4, [0.0; 6]);
    let count_spoof = (path_spoof.len() / SANDBOX_VECTOR_COMMAND_BYTES) as i32;

    let mut wasm = crate::test_support::wasm::WasmBuilder::default();
    let emit_vector = wasm.import_func(
        HOST_MODULE_NAME,
        "emit_vector_path",
        &[
            ValType::I32,
            ValType::I32,
            ValType::I32,
            ValType::I32,
            ValType::I32,
            ValType::I32,
            ValType::F32,
            ValType::F32,
            ValType::F32,
        ],
        &[ValType::I32],
    );
    wasm.add_exported_memory(1, Some(1));
    wasm.add_data_segment(0x0000, path_even_odd);
    wasm.add_data_segment(0x0400, path_curve);
    wasm.add_data_segment(0x0800, path_spoof);
    wasm.add_func(&[], &[], &[], Vec::new(), Some("world_step"));

    let mut render = Vec::new();
    let emit = |body: &mut Vec<u8>,
                layer: DecorationLayer,
                ptr: i32,
                count: i32,
                flags: u32,
                fill: u32,
                stroke: u32,
                width: f32,
                miter: f32,
                opacity: f32| {
        for v in [
            layer as i32,
            ptr,
            count,
            flags as i32,
            fill as i32,
            stroke as i32,
        ] {
            op_i32_const(v, body);
        }
        for v in [width, miter, opacity] {
            op_f32_const(v, body);
        }
        op_call(emit_vector, body);
        op_drop(body);
    };
    emit(
        &mut render,
        DecorationLayer::Background,
        0x0000,
        count_even_odd,
        VECTOR_PATH_FILL
            | VECTOR_PATH_STROKE
            | VECTOR_PATH_EVEN_ODD
            | (1 << VECTOR_PATH_CAP_SHIFT)
            | (2 << VECTOR_PATH_JOIN_SHIFT),
        0xE633_22FF,
        0x11CC_66FF,
        3.0,
        4.0,
        0.8,
    );
    emit(
        &mut render,
        DecorationLayer::Background,
        0x0400,
        count_curve,
        VECTOR_PATH_STROKE | (2 << VECTOR_PATH_CAP_SHIFT),
        0,
        0x2277_EEFF,
        4.0,
        6.0,
        1.0,
    );
    emit(
        &mut render,
        DecorationLayer::AmbientForeground,
        0x0800,
        count_spoof,
        VECTOR_PATH_FILL,
        0xFFFF_00FF,
        0,
        0.0,
        4.0,
        1.0,
    );
    wasm.add_func(
        &[ValType::I32],
        &[],
        &[],
        render,
        Some("world_render_output"),
    );
    let wasm_bytes = wasm.finish();

    let sandbox = ThemeSandboxFactory::new(&wasm_bytes, ThemeSandboxConfig::default()).unwrap();
    let factory = WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .expect("world module detected");
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(WorldPolicy {
        pointer_withheld: false,
        ..WorldPolicy::default()
    });
    runner.install(Some(factory));
    runner.advance(16.0);

    let mut protected = HostProtectedZones::default();
    protected.push(
        ProtectedZoneKind::HostText,
        RectF::new(16.0, 16.0, 32.0, 32.0),
    );
    let logical_size = [128u32, 64u32];

    for scale_percent in [100u16, 200u16] {
        let scale = f32::from(scale_percent) / 100.0;
        let viewport = [
            (logical_size[0] as f32 * scale) as u32,
            (logical_size[1] as f32 * scale) as u32,
        ];
        runner.request_output_render(
            1,
            WorldRenderRequest {
                viewport: RectF::new(0.0, 0.0, logical_size[0] as f32, logical_size[1] as f32),
                scale_factor: scale,
                protected: protected.clone(),
            },
        );
        runner.wait_idle();
        let snapshot = runner.latest_snapshot(1).expect("snapshot ready");
        let emitted = snapshot.vector_paths();
        assert_eq!(
            emitted.len(),
            2,
            "scale {scale_percent}%: foreground spoof path must be stripped, keeping 2 background paths"
        );
        assert_eq!(snapshot.stats.stripped_spoof_overlap, 1);

        let mut tree = SceneTree::new(SceneId(900 + u64::from(scale_percent)));
        let mut child_ids = Vec::new();
        for path in &emitted {
            let node = path.to_scene_node();
            child_ids.push(node.id);
            tree.upsert_node(node).unwrap();
        }
        let root_id = NodeId(1);
        tree.upsert_node(SceneNode::new(
            root_id,
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::scale(scale, scale, 1.0),
                clip: None,
                opacity: 1.0,
                tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                children: child_ids,
            },
        ))
        .unwrap();
        tree.set_root(Some(root_id)).unwrap();

        let bg = ColorRgba([0.1, 0.12, 0.16, 1.0]);
        let bg_u8 = bg.to_rgba8();
        let ctx = FrameEvalContext::default();
        let mut reference: Option<Vec<u8>> = None;
        for tier in TIERS {
            let mut renderer = renderer_on(
                tier,
                SceneRendererConfig {
                    background: bg,
                    scale_percent,
                    ..SceneRendererConfig::default()
                },
            );
            let frame = renderer.render_scene(&tree, &ctx, viewport).unwrap();

            // Even-odd hole center at logical (32, 32) must stay clean background (also proves
            // the overlapping yellow foreground spoof path was not drawn).
            let hole_px = px(
                &frame.pixels,
                viewport[0],
                (32.0 * scale) as u32,
                (32.0 * scale) as u32,
            );
            assert_close(
                hole_px,
                bg_u8,
                1,
                &format!("{tier:?} {scale_percent}% even-odd hole"),
            );

            // Filled outer ring at logical (12, 32) must show strong red fill over background.
            let ring_px = px(
                &frame.pixels,
                viewport[0],
                (12.0 * scale) as u32,
                (32.0 * scale) as u32,
            );
            assert!(
                ring_px[0] > 160 && ring_px[0] > ring_px[2] + 80,
                "{tier:?} {scale_percent}% outer ring fill: got {ring_px:?}"
            );

            // Stroked blue curve on the right half must have non-background blue pixels.
            let pixels = &frame.pixels;
            let blue_pixels = (0..viewport[1])
                .flat_map(|y| {
                    let x_start = (64.0 * scale) as u32;
                    (x_start..viewport[0]).map(move |x| px(pixels, viewport[0], x, y))
                })
                .filter(|p| p[2] > 170 && p[2] > p[0] + 100)
                .count();
            assert!(
                blue_pixels >= 20,
                "{tier:?} {scale_percent}% stroked curve pixels: {blue_pixels}"
            );

            let reference = reference.get_or_insert_with(|| frame.pixels.clone());
            let diff = max_diff(&frame.pixels, reference);
            assert!(
                diff <= 2,
                "{tier:?} {scale_percent}% EmittedVectorPath differs from Tier 0 by {diff} LSB"
            );
        }
    }
}

/// World-module dynamic `RGBA32F` data textures written via `write_data_texture` and uploaded
/// through `SceneRenderer::sync_world_data_textures` must sample identically (`<= 2 LSB`) across
/// Tier 0 CPU, Tier 1 GLES3, and Tier 2 Vulkan, remain non-starvable when all 256 general and 16
/// particle-sprite texture slots are occupied, update when `revision` advances, and clear cleanly.
#[test]
fn world_dynamic_data_textures_sample_identically_across_tiers_and_stay_non_starvable() {
    use crate::pass3d::pingpong::{MAX_PARTICLE_SPRITE_RESOURCE_TEXTURES, MAX_RESOURCE_TEXTURES};
    use crate::sandbox::{
        world_data_texture_resource_id, EventModes, HostProtectedZones, ThemeSandboxConfig,
        ThemeSandboxFactory, WorldPolicy, WorldRenderRequest, WorldVmFactory, WorldVmRunner,
        HOST_MODULE_NAME, MAX_DATA_TEXTURE_SLOTS,
    };
    use crate::test_support::wasm::{op_call, op_drop, op_i32_const, ValType};

    // Slot 0 holds 2x1 RGBA32F: texel 0 = [0.8, 0.25, 0.1, 1.0], texel 1 = [NaN, 0.6, 0.9, 1.0].
    // Slot 1 holds 1x1 RGBA32F: [0.2, 0.4, 0.5, 1.0] (initially), updated on step 2 to [0.9, 0.1, 0.2, 1.0].
    let mut slot0_bytes = Vec::new();
    for v in [0.8f32, 0.25, 0.1, 1.0, f32::NAN, 0.6, 0.9, 1.0] {
        slot0_bytes.extend_from_slice(&v.to_le_bytes());
    }
    let mut slot1_v1 = Vec::new();
    for v in [0.2f32, 0.4, 0.5, 1.0] {
        slot1_v1.extend_from_slice(&v.to_le_bytes());
    }
    let mut slot1_v2 = Vec::new();
    for v in [0.9f32, 0.1, 0.2, 1.0] {
        slot1_v2.extend_from_slice(&v.to_le_bytes());
    }

    let mut wasm = crate::test_support::wasm::WasmBuilder::default();
    let write_tex = wasm.import_func(
        HOST_MODULE_NAME,
        "write_data_texture",
        &[
            ValType::I32,
            ValType::I32,
            ValType::I32,
            ValType::I32,
            ValType::I32,
        ],
        &[ValType::I32],
    );
    let frame_seq = wasm.import_func(HOST_MODULE_NAME, "host_frame_seq", &[], &[ValType::I64]);
    wasm.add_exported_memory(1, Some(1));
    wasm.add_data_segment(0x0100, slot0_bytes);
    wasm.add_data_segment(0x0200, slot1_v1);
    wasm.add_data_segment(0x0240, slot1_v2);

    // world_step: always write slot 0; write slot 1 from 0x0200 on step 1 and 0x0240 on step >= 2.
    let mut step = Vec::new();
    for v in [0, 2, 1, 0x0100, 32] {
        op_i32_const(v, &mut step);
    }
    op_call(write_tex, &mut step);
    op_drop(&mut step);
    // ptr = if host_frame_seq() > 1 { 0x0240 } else { 0x0200 }
    op_i32_const(1, &mut step);
    op_i32_const(1, &mut step);
    op_i32_const(1, &mut step);
    op_i32_const(0x0240, &mut step);
    op_i32_const(0x0200, &mut step);
    op_call(frame_seq, &mut step);
    step.extend([0x42, 0x01, 0x55, 0x1B]); // i64.const 1; i64.gt_s; select
    op_i32_const(16, &mut step);
    op_call(write_tex, &mut step);
    op_drop(&mut step);
    wasm.add_func(&[], &[], &[], step, Some("world_step"));
    wasm.add_func(
        &[ValType::I32],
        &[],
        &[],
        Vec::new(),
        Some("world_render_output"),
    );

    let sandbox = ThemeSandboxFactory::new(&wasm.finish(), ThemeSandboxConfig::default()).unwrap();
    let factory = WorldVmFactory::new(&sandbox, EventModes::default())
        .unwrap()
        .expect("world module");
    let runner = WorldVmRunner::spawn().unwrap();
    runner.set_policy(WorldPolicy {
        pointer_withheld: false,
        // The second step is set off by a control changing, which needs linking controls.
        allow_link_controls: true,
        ..WorldPolicy::default()
    });
    runner.install(Some(factory));

    let req = WorldRenderRequest {
        viewport: RectF::new(0.0, 0.0, 32.0, 16.0),
        scale_factor: 1.0,
        protected: HostProtectedZones::default(),
    };
    runner.advance(16.0);
    runner.request_output_render(1, req.clone());
    runner.wait_idle();
    let snap1 = runner.latest_snapshot(1).unwrap();
    assert_eq!(
        snap1.data_textures[0]
            .as_ref()
            .expect("slot 0")
            .sanitized_values,
        1
    );

    // Trigger step 2 via an event so slot 1 updates its revision and values.
    runner.push_event(crate::sandbox::WorldEvent::ControlStateChanged {
        control_id: 1,
        value: 1.0,
    });
    runner.advance(32.0);
    runner.request_output_render(1, req);
    runner.wait_idle();
    let snap2 = runner.latest_snapshot(1).unwrap();

    let shader_id = seeddesk_scene::ShaderId(0x5eed_1d01);
    let wgsl = format!(
        "{}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let a = load_input0(vec2<f32>(select(0.0, 1.0, v.uv.x >= 0.5), 0.0));
    let b = load_input1(vec2<f32>(0.0, 0.0));
    if v.uv.y < 0.5 {{
        return vec4<f32>(clamp(a.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }}
    return vec4<f32>(clamp(b.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}}
",
        crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
    );
    let slot0_id = world_data_texture_resource_id(0).unwrap();
    let slot1_id = world_data_texture_resource_id(1).unwrap();
    let tree = group(
        950,
        vec![material_pass_node(
            1,
            RectF::new(0.0, 0.0, 32.0, 16.0),
            shader_id,
            vec![
                seeddesk_scene::MaterialInput::Resource(slot0_id),
                seeddesk_scene::MaterialInput::Resource(slot1_id),
            ],
            1,
        )],
    );

    let ctx = FrameEvalContext::default();
    let mut ref_v1: Option<Vec<u8>> = None;
    let mut ref_v2: Option<Vec<u8>> = None;
    for tier in TIERS {
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                ..SceneRendererConfig::default()
            },
        );
        renderer
            .register_material_shader(
                shader_id,
                &wgsl,
                crate::wgsl::ShaderPolicy::theme_material(),
            )
            .unwrap();

        // Fill every general slot (256) and every particle sprite slot (16) to prove the 4 world
        // data texture slots are strictly disjoint and non-starvable.
        for idx in 0..MAX_RESOURCE_TEXTURES as u64 {
            renderer
                .register_resource_texture(
                    seeddesk_scene::ResourceId(10_000 + idx),
                    1,
                    1,
                    vec![0, 0, 0, 255],
                )
                .unwrap();
        }
        for idx in 0..MAX_PARTICLE_SPRITE_RESOURCE_TEXTURES as u64 {
            renderer
                .register_particle_sprite_texture(
                    seeddesk_scene::ResourceId(20_000 + idx),
                    1,
                    1,
                    vec![0, 0, 0, 255],
                )
                .unwrap();
        }

        let mut uploaded = [None; MAX_DATA_TEXTURE_SLOTS];
        assert!(renderer
            .sync_world_data_textures(&snap1.data_textures, &mut uploaded)
            .unwrap());
        // Repeating with identical revisions is a no-op.
        assert!(!renderer
            .sync_world_data_textures(&snap1.data_textures, &mut uploaded)
            .unwrap());

        let f1 = renderer.render_scene(&tree, &ctx, [32, 16]).unwrap();
        // Top-left reads slot 0 texel 0 [0.8, 0.25, 0.1]; top-right reads texel 1 [0.0 (NaN), 0.6, 0.9].
        assert_close(
            px(&f1.pixels, 32, 8, 4),
            [204, 64, 26, 255],
            2,
            &format!("{tier:?} slot 0 texel 0"),
        );
        assert_close(
            px(&f1.pixels, 32, 24, 4),
            [0, 153, 230, 255],
            2,
            &format!("{tier:?} slot 0 texel 1 (NaN sanitized to 0)"),
        );
        // Bottom row reads slot 1 v1 [0.2, 0.4, 0.5].
        assert_close(
            px(&f1.pixels, 32, 8, 12),
            [51, 102, 128, 255],
            2,
            &format!("{tier:?} slot 1 v1"),
        );

        // Updating to snap2 advances revision and re-uploads slot 1.
        assert!(renderer
            .sync_world_data_textures(&snap2.data_textures, &mut uploaded)
            .unwrap());
        let f2 = renderer.render_scene(&tree, &ctx, [32, 16]).unwrap();
        assert_close(
            px(&f2.pixels, 32, 8, 12),
            [230, 26, 51, 255],
            2,
            &format!("{tier:?} slot 1 v2"),
        );

        let r1 = ref_v1.get_or_insert_with(|| f1.pixels.clone());
        assert!(
            max_diff(&f1.pixels, r1) <= 2,
            "{tier:?} v1 differs from Tier 0 by {}",
            max_diff(&f1.pixels, r1)
        );
        let r2 = ref_v2.get_or_insert_with(|| f2.pixels.clone());
        assert!(
            max_diff(&f2.pixels, r2) <= 2,
            "{tier:?} v2 differs from Tier 0 by {}",
            max_diff(&f2.pixels, r2)
        );

        // Clearing unregisters all world data textures so subsequent passes read zero/unbound.
        assert!(renderer.clear_world_data_textures(&mut uploaded));
        assert!(renderer.resource_textures().get(slot0_id).is_none());
        assert!(renderer.resource_textures().get(slot1_id).is_none());
        let f_cleared = renderer.render_scene(&tree, &ctx, [32, 16]).unwrap();
        assert_close(
            px(&f_cleared.pixels, 32, 8, 4),
            [0, 0, 0, 255],
            1,
            &format!("{tier:?} cleared world data texture"),
        );
    }
}

/// Custom `WindowEffect` WGSL shader used for combined `Deform + WindowEffect` parity tests:
/// swaps R/B inside `mp.window_rect` with a subtle `window_size`-keyed diagonal gradient and
/// optional backdrop green contribution (`input1`), and paints an amber halo across any margin.
fn combined_window_effect_wgsl() -> String {
    format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            let inner_min = mp.window_rect.xy;\n\
            let inner_max = mp.window_rect.zw;\n\
            let in_inner = v.uv.x >= inner_min.x && v.uv.x <= inner_max.x\n\
                && v.uv.y >= inner_min.y && v.uv.y <= inner_max.y;\n\
            if !in_inner {{\n\
                return vec4<f32>(0.92, 0.72, 0.12, 0.85);\n\
            }}\n\
            let span = max(inner_max - inner_min, vec2<f32>(0.0001));\n\
            let local_uv = clamp((v.uv - inner_min) / span, vec2<f32>(0.0), vec2<f32>(1.0));\n\
            let src = load_input0(local_uv * mp.input0_size.xy);\n\
            let bg = load_input1(v.position.xy);\n\
            let stripe = 0.08 * sin(local_uv.x * max(mp.window_size.x, 1.0) * 0.25);\n\
            let rgb = clamp(vec3<f32>(src.b + stripe, min(src.g + bg.g * 0.4, 1.0), src.r), vec3<f32>(0.0), vec3<f32>(1.0));\n\
            return vec4<f32>(rgb, src.a);\n\
        }}\n",
        crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
    )
}

fn combined_effect_scene(
    scene_id: u64,
    leaf: SceneNode,
    scale: f32,
    opacity: f32,
    clip: Option<seeddesk_scene::ClipShape>,
    backdrop_boxes: Vec<SceneNode>,
) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(scene_id));
    let mut root_children = Vec::new();
    for bg in backdrop_boxes {
        let id = bg.id;
        tree.upsert_node(bg).unwrap();
        root_children.push(id);
    }
    let leaf_id = leaf.id;
    tree.upsert_node(leaf).unwrap();
    let wrapped_id = NodeId(900);
    tree.upsert_node(SceneNode::new(
        wrapped_id,
        NodeKind::Group {
            transform: seeddesk_scene::Transform3D::IDENTITY,
            clip,
            opacity,
            tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
            children: vec![leaf_id],
        },
    ))
    .unwrap();
    root_children.push(wrapped_id);
    let cam_id = NodeId(901);
    tree.upsert_node(SceneNode::new(
        cam_id,
        NodeKind::Group {
            transform: seeddesk_scene::Transform3D::scale(scale, scale, 1.0),
            clip: None,
            opacity: 1.0,
            tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
            children: root_children,
        },
    ))
    .unwrap();
    tree.set_root(Some(cam_id)).unwrap();
    tree
}

fn standalone_effect_scene(
    scene_id: u64,
    frame: RectF,
    surface: SurfaceId,
    spec: crate::effects::deform::WindowEffectSpec,
    scale: f32,
    backdrop_boxes: Vec<SceneNode>,
) -> (SceneTree, RectF) {
    let (local_frame, scale_xform) = match spec.unscaled_size {
        Some([uw, uh]) if ((uw - frame.width).abs() > 1e-3 || (uh - frame.height).abs() > 1e-3) => {
            (
                RectF::new(0.0, 0.0, uw, uh),
                seeddesk_scene::Transform3D::translation(frame.x, frame.y, 0.0).then(
                    seeddesk_scene::Transform3D::scale(frame.width / uw, frame.height / uh, 1.0),
                ),
            )
        }
        _ => (frame, seeddesk_scene::Transform3D::IDENTITY),
    };
    let pass_node = SceneNode::new(
        NodeId(10),
        crate::effects::window_effect_node(
            spec.shader_id,
            local_frame,
            spec.margin,
            surface,
            spec.uniforms,
            spec.reads_backdrop,
            spec.quality_cost,
        ),
    );
    let mut tree = SceneTree::new(SceneId(scene_id));
    let mut root_children = Vec::new();
    for bg in backdrop_boxes {
        let id = bg.id;
        tree.upsert_node(bg).unwrap();
        root_children.push(id);
    }
    tree.upsert_node(pass_node).unwrap();
    tree.upsert_node(SceneNode::new(
        NodeId(900),
        NodeKind::Group {
            transform: scale_xform,
            clip: None,
            opacity: 1.0,
            tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
            children: vec![NodeId(10)],
        },
    ))
    .unwrap();
    root_children.push(NodeId(900));
    tree.upsert_node(SceneNode::new(
        NodeId(901),
        NodeKind::Group {
            transform: seeddesk_scene::Transform3D::scale(scale, scale, 1.0),
            clip: None,
            opacity: 1.0,
            tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
            children: root_children,
        },
    ))
    .unwrap();
    tree.set_root(Some(NodeId(901))).unwrap();
    (tree, local_frame)
}

/// Combined flat lattice + `WindowEffect` (with non-zero margins, `reads_backdrop`, optional
/// `unscaled_size`, and `screen_blind`) matches standalone `WindowEffect` within `<= 2 LSB`
/// across Tier 0 CPU, Tier 1 GLES3, and Tier 2 Vulkan at 100%, 125%, 150%, and 200% HiDPI scales
/// (and in both EncodedSrgb and LinearFp16 modes).
#[test]
fn combined_flat_lattice_and_window_effect_matches_standalone_across_all_tiers_and_hidpi_scales() {
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let shader_id = seeddesk_scene::ShaderId(0x5eed_e10b);
    let surface_id = SurfaceId(71);
    let wgsl = combined_window_effect_wgsl();
    let client_rgba = [210u8, 80, 40, 255].repeat(40 * 32);
    let frame = RectF::new(16.0, 12.0, 40.0, 32.0);
    let margin = [6.0, 4.0, 6.0, 4.0];

    for (case_idx, &(scale, unscaled_size, reads_backdrop, screen_blind)) in [
        (1.0_f32, None, true, false),
        (1.25_f32, None, true, false),
        (1.5_f32, None, true, false),
        (2.0_f32, Some([80.0_f32, 64.0]), false, false),
        (1.0_f32, None, true, true),
    ]
    .iter()
    .enumerate()
    {
        let viewport = [
            ((80.0 * scale).ceil() as u32).max(16),
            ((64.0 * scale).ceil() as u32).max(16),
        ];
        let bg = || {
            vec![solid(
                2,
                RectF::new(-2.0, -2.0, 84.0, 68.0),
                [0.0, 0.8, 0.1, 1.0],
            )]
        };
        let effect_spec = crate::effects::deform::WindowEffectSpec {
            shader_id,
            uniforms: [0.0; 16],
            margin,
            unscaled_size,
            reads_backdrop,
            quality_cost: 1,
        };
        let (mesh, effect_pass) = crate::effects::deform::deform_mesh_with_effect(
            &Lattice::flat(),
            frame,
            surface_id,
            effect_spec,
        )
        .unwrap();
        let combined_tree = combined_effect_scene(
            200 + case_idx as u64,
            SceneNode::new(NodeId(10), mesh).with_surface_effect(effect_pass),
            scale,
            1.0,
            None,
            bg(),
        );
        let (standalone_tree, local_frame) = standalone_effect_scene(
            300 + case_idx as u64,
            frame,
            surface_id,
            effect_spec,
            scale,
            bg(),
        );
        let mut ctx = FrameEvalContext::default();
        ctx.transition_frames.insert(surface_id.0, local_frame);

        let modes: &[ColorSpaceMode] = if case_idx == 0 {
            &[ColorSpaceMode::EncodedSrgb, ColorSpaceMode::LinearFp16]
        } else {
            &[ColorSpaceMode::EncodedSrgb]
        };
        for &mode in modes {
            let tiers: &[RenderTier] = match mode {
                ColorSpaceMode::EncodedSrgb => &TIERS,
                ColorSpaceMode::LinearFp16 => &[RenderTier::Cpu, RenderTier::Vulkan],
            };
            let mut cpu_combined_ref: Option<Vec<u8>> = None;
            for &tier in tiers {
                let mut renderer = renderer_on(
                    tier,
                    SceneRendererConfig {
                        color_mode: mode,
                        background: ColorRgba::BLACK,
                        pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                        ..SceneRendererConfig::default()
                    },
                );
                renderer
                    .register_material_shader(
                        shader_id,
                        &wgsl,
                        crate::wgsl::ShaderPolicy::theme_material(),
                    )
                    .unwrap();
                renderer.set_material_window_effect_role(shader_id, true);
                if screen_blind {
                    renderer.set_material_input_limits(
                        &std::collections::BTreeSet::from([shader_id]),
                        &std::collections::BTreeSet::new(),
                    );
                }
                renderer
                    .register_external_surface(
                        surface_id,
                        40,
                        32,
                        client_rgba.clone(),
                        crate::SurfaceAlpha::Straight,
                    )
                    .unwrap();

                let standalone = renderer
                    .render_scene(&standalone_tree, &ctx, viewport)
                    .unwrap();
                let combined = renderer
                    .render_scene(&combined_tree, &ctx, viewport)
                    .unwrap();
                let label = format!(
                    "{tier:?} {mode:?} scale={scale} unscaled={unscaled_size:?} blind={screen_blind}"
                );
                let vs_standalone = max_diff(&combined.pixels, &standalone.pixels);
                assert!(
                    vs_standalone <= 2,
                    "{label}: flat combined differed from standalone WindowEffect by {vs_standalone} LSB"
                );
                let reference = cpu_combined_ref.get_or_insert_with(|| combined.pixels.clone());
                let (vs_cpu, dx, dy, got_px, ref_px) = {
                    let mut best = (0u8, 0u32, 0u32, [0u8; 4], [0u8; 4]);
                    for y in 0..viewport[1] {
                        for x in 0..viewport[0] {
                            let a = px(&combined.pixels, viewport[0], x, y);
                            let b = px(reference, viewport[0], x, y);
                            let d = a
                                .iter()
                                .zip(b.iter())
                                .map(|(p, q)| p.abs_diff(*q))
                                .max()
                                .unwrap_or(0);
                            if d > best.0 {
                                best = (d, x, y, a, b);
                            }
                        }
                    }
                    best
                };
                assert!(
                    vs_cpu <= 2,
                    "{label}: combined differed from Tier 0 CPU by {vs_cpu} LSB at ({dx},{dy}) got={got_px:?} cpu={ref_px:?} standalone_gpu={:?}",
                    px(&standalone.pixels, viewport[0], dx, dy)
                );

                // Under screen_blind, slot 0 surface stays R/B-swapped while slot 1 green backdrop
                // is blinded (green stays near surface green 80, not boosted by +0.4*204=+81).
                let cx = ((frame.x + frame.width * 0.5) * scale) as u32;
                let cy = ((frame.y + frame.height * 0.5) * scale) as u32;
                let center = px(&combined.pixels, viewport[0], cx, cy);
                assert!(
                    center[2] > 190 && center[0] < 80,
                    "{label}: expected R/B-swapped interior, got {center:?}"
                );
                if screen_blind {
                    assert!(
                        center[1] <= 90,
                        "{label}: screen_blind must block backdrop green bleed, got {center:?}"
                    );
                } else if reads_backdrop && mode == ColorSpaceMode::EncodedSrgb {
                    assert!(
                        center[1] >= 145,
                        "{label}: reads_backdrop must include backdrop green bleed, got {center:?}"
                    );
                }
            }
        }
    }
}

/// Combined curved/bent lattice + `WindowEffect` warps effected pixels and margin halo, shades
/// creases, applies `opacity` once and respects `clip`, matches across Tier 0/1/2 within
/// `<= 2 LSB`, and reuses scratch targets without unbounded allocations across frames.
#[test]
fn combined_bent_lattice_and_window_effect_warps_effected_pixels_opacity_and_clip_across_all_tiers()
{
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let shader_id = seeddesk_scene::ShaderId(0x5eed_e10c);
    let surface_id = SurfaceId(72);
    let wgsl = combined_window_effect_wgsl();
    let client_rgba = [200u8, 70, 30, 255].repeat(40 * 32);
    let viewport = [96, 80];
    let frame = RectF::new(20.0, 20.0, 40.0, 32.0);
    let margin = [6.0, 6.0, 6.0, 6.0];

    // 1. Axis-aligned shifted + crease-shaded lattice: every single pixel across the whole frame
    // must match Tier 0 CPU within `<= 2 LSB` on Tier 1 and Tier 2, with both opacity < 1.0 and
    // clip applied once.
    let shifted_shaded = Lattice {
        columns: 3,
        rows: 2,
        smooth: false,
        offsets: vec![
            [10.0, -8.0],
            [10.0, -8.0],
            [10.0, -8.0],
            [10.0, -8.0],
            [10.0, -8.0],
            [10.0, -8.0],
        ],
        shade: vec![-0.4, 0.5, -0.4, -0.4, 0.5, -0.4],
    };
    let (shifted_mesh, shifted_effect) = crate::effects::deform::deform_mesh_with_effect(
        &shifted_shaded,
        frame,
        surface_id,
        crate::effects::deform::WindowEffectSpec {
            shader_id,
            uniforms: [0.0; 16],
            margin,
            unscaled_size: None,
            reads_backdrop: false,
            quality_cost: 1,
        },
    )
    .unwrap();
    let clip_rect = RectF::new(26.0, 8.0, 42.0, 40.0);
    let opacity = 0.5_f32;
    let shifted_tree = combined_effect_scene(
        401,
        SceneNode::new(NodeId(10), shifted_mesh).with_surface_effect(shifted_effect),
        1.0,
        opacity,
        Some(seeddesk_scene::ClipShape::Rect(clip_rect)),
        vec![solid(
            2,
            RectF::new(0.0, 0.0, 96.0, 80.0),
            [0.0, 0.0, 0.0, 1.0],
        )],
    );

    // 2. Curved pleated lattice (non-axis-aligned ridge & valley bends + shade) with margin halo.
    let row_offsets = [
        [0.0, -8.0],
        [0.0, 10.0],
        [0.0, -8.0],
        [0.0, 10.0],
        [0.0, -8.0],
    ];
    let row_shade = [-0.45, 0.55, -0.45, 0.55, -0.45];
    let pleated = Lattice {
        columns: 5,
        rows: 2,
        smooth: false,
        offsets: row_offsets.repeat(2),
        shade: row_shade.repeat(2),
    };
    let (pleated_mesh, pleated_effect) = crate::effects::deform::deform_mesh_with_effect(
        &pleated,
        frame,
        surface_id,
        crate::effects::deform::WindowEffectSpec {
            shader_id,
            uniforms: [0.0; 16],
            margin,
            unscaled_size: None,
            reads_backdrop: true,
            quality_cost: 1,
        },
    )
    .unwrap();
    let pleated_tree = combined_effect_scene(
        402,
        SceneNode::new(NodeId(10), pleated_mesh).with_surface_effect(pleated_effect),
        1.0,
        1.0,
        None,
        vec![solid(
            2,
            RectF::new(0.0, 0.0, 96.0, 80.0),
            [0.0, 0.5, 0.2, 1.0],
        )],
    );

    let ctx = FrameEvalContext::default();
    let mut cpu_shifted_ref: Option<Vec<u8>> = None;
    let mut cpu_pleated_ref: Option<Vec<u8>> = None;

    for tier in TIERS {
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                ..SceneRendererConfig::default()
            },
        );
        renderer
            .register_material_shader(
                shader_id,
                &wgsl,
                crate::wgsl::ShaderPolicy::theme_material(),
            )
            .unwrap();
        renderer.set_material_window_effect_role(shader_id, true);
        renderer
            .register_external_surface(
                surface_id,
                40,
                32,
                client_rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();

        // Check shifted + shaded + opacity=0.5 + clip.
        let shifted = renderer
            .render_scene(&shifted_tree, &ctx, viewport)
            .unwrap();
        let ref_shifted = cpu_shifted_ref.get_or_insert_with(|| shifted.pixels.clone());
        let diff = max_diff(&shifted.pixels, ref_shifted);
        assert!(
            diff <= 2,
            "{tier:?}: shifted/opacity/clip combined differs from CPU by {diff} LSB"
        );
        // Outside clip (x=72, y=24 is inside shifted window [30..70, 12..44] or margin [24..76],
        // right of clip right=68): must stay pure black background!
        assert_eq!(
            px(&shifted.pixels, viewport[0], 72, 24)[0..3],
            [0, 0, 0],
            "{tier:?}: pixel outside clip must remain background"
        );
        // Inside clip at shaded center column (x=50, y=28 -> shade +0.5 darkens R/B-swapped blue
        // 200 -> 100, then opacity 0.5 over black -> ~50, NOT 25 from double-applied opacity!).
        let center_dark = px(&shifted.pixels, viewport[0], 50, 28);
        assert!(
            (44..=58).contains(&center_dark[2]),
            "{tier:?}: expected single-applied opacity=0.5 on shaded blue (~50), got {center_dark:?}"
        );
        // Inside clip at left highlight edge (x=32, y=28 -> shade ~ -0.32 brightens R/B-swapped
        // blue 200 toward 255 -> ~217, then opacity 0.5 -> ~109).
        let left_bright = px(&shifted.pixels, viewport[0], 32, 28);
        assert!(
            left_bright[2] > center_dark[2] + 45,
            "{tier:?}: highlight edge must be brighter than shaded center: bright={left_bright:?} dark={center_dark:?}"
        );

        // Check curved pleated + halo + reads_backdrop.
        let drawn = renderer
            .render_scene(&pleated_tree, &ctx, viewport)
            .unwrap();
        // Column 2 ridge (x=40) lifts by -8 px:
        // - Window top edge moves from y=20 to y=12 -> y=16 shows bright R/B-swapped interior!
        // - Top margin halo moves from [14..20] to [6..12] -> y=9 shows amber halo!
        let ridge_interior = px(&drawn.pixels, viewport[0], 40, 16);
        let ridge_halo = px(&drawn.pixels, viewport[0], 40, 9);
        assert!(
            ridge_interior[2] > 180 && ridge_interior[0] > 100,
            "{tier:?}: bent ridge must show highlighted R/B-swapped window pixels, got {ridge_interior:?}"
        );
        assert!(
            ridge_halo[0] > 180 && ridge_halo[1] > 150 && ridge_halo[2] < 140,
            "{tier:?}: margin halo must move upward with bent ridge, got {ridge_halo:?}"
        );
        // Column 1 valley (x=30) dips by +10 px:
        // - Top margin moves from [14..20] to [24..30] -> y=18 exposes dark green-teal backdrop!
        // - Interior body at y=36 shows darkened R/B-swapped blue!
        let valley_bg = px(&drawn.pixels, viewport[0], 30, 18);
        let valley_dark = px(&drawn.pixels, viewport[0], 30, 36);
        assert!(
            valley_bg[0] < 15 && valley_bg[1] > 115 && valley_bg[2] < 65,
            "{tier:?}: dipped valley must expose backdrop above bent margin, got {valley_bg:?}"
        );
        assert!(
            valley_dark[2] > 50 && valley_dark[2] < ridge_interior[2].saturating_sub(60),
            "{tier:?}: valley interior must show darkened R/B-swapped crease vs ridge: valley={valley_dark:?} ridge={ridge_interior:?}"
        );

        // Cross-tier parity against Tier 0 CPU (allowing only outer diagonal rasterization edge).
        let ref_pleated = cpu_pleated_ref.get_or_insert_with(|| drawn.pixels.clone());
        let differing = drawn
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(ref_pleated.as_chunks::<4>().0)
            .filter(|(a, b)| a.iter().zip(b.iter()).any(|(p, q)| p.abs_diff(*q) > 2))
            .count();
        assert!(
            differing <= 160,
            "{tier:?}: pleated combined deform+effect differed from CPU at {differing} pixels"
        );

        // Verify scratch textures are reused across repeated frames (bounded memory, zero leak).
        let allocs_before = renderer.texture_allocations();
        for _ in 0..4 {
            renderer.invalidate_frame();
            let _ = renderer
                .render_scene(&pleated_tree, &ctx, viewport)
                .unwrap();
        }
        assert_eq!(
            allocs_before,
            renderer.texture_allocations(),
            "{tier:?}: repeated combined deform+effect frames must reuse pooled scratch textures"
        );
    }
}

/// Accessibility, quality-budget, unregistered-shader, CPU work-cap, and background-compilation
/// fallbacks for combined `Deform + WindowEffect` preserve the strongest valid rendering across
/// Tier 0/1/2 and never hide a live client window.
#[test]
fn combined_deform_and_window_effect_fallbacks_preserve_live_window_across_all_tiers() {
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let shader_id = seeddesk_scene::ShaderId(0x5eed_e10d);
    let surface_id = SurfaceId(73);
    let wgsl = combined_window_effect_wgsl();
    let client_rgba = [210u8, 80, 40, 255].repeat(40 * 32);
    let viewport = [88, 72];
    let frame = RectF::new(20.0, 20.0, 40.0, 32.0);
    let margin = [6.0, 6.0, 6.0, 6.0];
    let shifted = Lattice {
        columns: 2,
        rows: 2,
        smooth: false,
        offsets: vec![[8.0, -6.0]; 4],
        shade: vec![0.0; 4],
    };

    let effect_spec = crate::effects::deform::WindowEffectSpec {
        shader_id,
        uniforms: [0.0; 16],
        margin,
        unscaled_size: None,
        reads_backdrop: false,
        quality_cost: 1,
    };
    let (combined_mesh, combined_effect) =
        crate::effects::deform::deform_mesh_with_effect(&shifted, frame, surface_id, effect_spec)
            .unwrap();
    let combined_tree = combined_effect_scene(
        501,
        SceneNode::new(NodeId(10), combined_mesh).with_surface_effect(combined_effect),
        1.0,
        1.0,
        None,
        Vec::new(),
    );
    let deform_only_tree = combined_effect_scene(
        502,
        SceneNode::new(
            NodeId(10),
            crate::effects::deform::deform_mesh(&shifted, frame, surface_id),
        ),
        1.0,
        1.0,
        None,
        Vec::new(),
    );
    let (effect_only_tree, local_frame) =
        standalone_effect_scene(503, frame, surface_id, effect_spec, 1.0, Vec::new());
    let plain_tree = combined_effect_scene(
        504,
        external_surface_node(10, surface_id, frame, RectF::new(0.0, 0.0, 0.0, 0.0), 1.0),
        1.0,
        1.0,
        None,
        Vec::new(),
    );
    let mut ctx = FrameEvalContext::default();
    ctx.transition_frames.insert(surface_id.0, local_frame);

    for tier in TIERS {
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                ..SceneRendererConfig::default()
            },
        );
        renderer
            .register_material_shader(
                shader_id,
                &wgsl,
                crate::wgsl::ShaderPolicy::theme_material(),
            )
            .unwrap();
        renderer.set_material_window_effect_role(shader_id, true);
        renderer
            .register_external_surface(
                surface_id,
                40,
                32,
                client_rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();

        let expected_deform = renderer
            .render_scene(&deform_only_tree, &ctx, viewport)
            .unwrap()
            .pixels;
        let expected_effect = renderer
            .render_scene(&effect_only_tree, &ctx, viewport)
            .unwrap()
            .pixels;
        let expected_plain = renderer
            .render_scene(&plain_tree, &ctx, viewport)
            .unwrap()
            .pixels;

        // 1. reduce_motion + kept_under_reduce_motion = true -> Deform suppressed, keeps standalone
        // unbent WindowEffect alone!
        renderer.set_material_kept_under_reduce_motion(shader_id, true);
        renderer.set_accessibility(crate::AccessibilityOverrides {
            reduce_motion: true,
            ..Default::default()
        });
        let kept = renderer
            .render_scene(&combined_tree, &ctx, viewport)
            .unwrap()
            .pixels;
        assert!(
            max_diff(&kept, &expected_effect) <= 2,
            "{tier:?}: reduce_motion with kept_under_reduce_motion=true must keep standalone WindowEffect (diff={})",
            max_diff(&kept, &expected_effect)
        );

        // 2. reduce_motion + kept_under_reduce_motion = false -> plain unbent un-margined surface!
        renderer.set_material_kept_under_reduce_motion(shader_id, false);
        let dropped = renderer
            .render_scene(&combined_tree, &ctx, viewport)
            .unwrap()
            .pixels;
        assert!(
            max_diff(&dropped, &expected_plain) <= 2,
            "{tier:?}: reduce_motion with kept_under_reduce_motion=false must draw plain window (diff={})",
            max_diff(&dropped, &expected_plain)
        );

        // 3. high_contrast and screen_effects_off ALWAYS force plain unbent un-margined surface
        // even when kept_under_reduce_motion = true.
        renderer.set_material_kept_under_reduce_motion(shader_id, true);
        for overrides in [
            crate::AccessibilityOverrides {
                high_contrast: true,
                ..Default::default()
            },
            crate::AccessibilityOverrides {
                screen_effects_off: true,
                ..Default::default()
            },
        ] {
            renderer.set_accessibility(overrides);
            let forced_plain = renderer
                .render_scene(&combined_tree, &ctx, viewport)
                .unwrap()
                .pixels;
            assert!(
                max_diff(&forced_plain, &expected_plain) <= 2,
                "{tier:?} {overrides:?}: must draw plain unbent window (diff={})",
                max_diff(&forced_plain, &expected_plain)
            );
        }

        // 4. QualityLevel::Low (allow_material_passes = false) -> degrades cleanly to Deform alone
        // with margin stripped and inner UVs remapped to 0..1!
        renderer.set_accessibility(crate::AccessibilityOverrides::default());
        renderer.set_quality_level(crate::QualityLevel::Low);
        let low_q = renderer
            .render_scene(&combined_tree, &ctx, viewport)
            .unwrap()
            .pixels;
        assert!(
            max_diff(&low_q, &expected_deform) <= 2,
            "{tier:?}: QualityLevel::Low must degrade combined to exact Deform alone (diff={})",
            max_diff(&low_q, &expected_deform)
        );

        // 5. Missing/unregistered shader -> degrades cleanly to Deform alone (never stretches raw
        // surface into margin, never hides window)!
        renderer.set_quality_level(crate::QualityLevel::High);
        renderer.unregister_material_shader(shader_id);
        let missing = renderer
            .render_scene(&combined_tree, &ctx, viewport)
            .unwrap()
            .pixels;
        assert!(
            max_diff(&missing, &expected_deform) <= 2,
            "{tier:?}: unregistered shader must degrade combined to exact Deform alone (diff={})",
            max_diff(&missing, &expected_deform)
        );
    }

    // 6. Tier 0 CPU work-cap exhaustion degrades combined cleanly to Deform alone (no partial holes).
    let mut cpu_r = renderer_on(
        RenderTier::Cpu,
        SceneRendererConfig {
            background: ColorRgba::BLACK,
            ..SceneRendererConfig::default()
        },
    );
    cpu_r
        .register_material_shader(
            shader_id,
            &wgsl,
            crate::wgsl::ShaderPolicy::theme_material(),
        )
        .unwrap();
    cpu_r.set_material_window_effect_role(shader_id, true);
    cpu_r
        .register_external_surface(
            surface_id,
            40,
            32,
            client_rgba,
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
    let expected_deform = cpu_r
        .render_scene(&deform_only_tree, &ctx, viewport)
        .unwrap()
        .pixels;
    let saved = crate::wgsl::cpu_eval::PASS_WORK_ALLOWANCE.replace(100);
    let capped = cpu_r
        .render_scene(&combined_tree, &ctx, viewport)
        .unwrap()
        .pixels;
    crate::wgsl::cpu_eval::PASS_WORK_ALLOWANCE.set(saved);
    assert!(
        max_diff(&capped, &expected_deform) <= 2,
        "Tier 0 CPU work-cap exhaustion must degrade combined to Deform alone (diff={})",
        max_diff(&capped, &expected_deform)
    );
}

/// Verifies Tier 0 incremental redraws match full redraws bit-for-bit when:
/// 1) a combined `reads_backdrop` bend shifts off its flat `pass_bounds` while an opaque overlay
///    window sits above the flat `pass_bounds` (no stale overlay bleed into `input1`),
/// 2) the combined node sits inside a `TileCacheHint::Cache` group with sibling leaves (excluded
///    from tile caching so it reads the live backdrop rather than an empty tile), and
/// 3) `kept_under_reduce_motion = true` draws unbent at `pass_bounds` and then removes the node
///    (no ghosting left behind at `pass_bounds`).
#[test]
fn combined_tier0_incremental_redraw_matches_full_redraw_with_overlay_and_reduce_motion() {
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let shader_id = seeddesk_scene::ShaderId(0x5eed_e10e);
    let surface_id = SurfaceId(74);
    let wgsl = combined_window_effect_wgsl();
    let client_rgba = [200u8, 60, 30, 255].repeat(32 * 24);
    let viewport = [112, 64];
    let frame = RectF::new(12.0, 16.0, 32.0, 24.0);
    let margin = [4.0, 4.0, 4.0, 4.0];

    let build_scene = |scene_id: u64,
                       shift_x: f32,
                       include_combined: bool,
                       cache_hint: seeddesk_scene::TileCacheHint| {
        let mut tree = SceneTree::new(SceneId(scene_id));
        // Layer 0: bright green backdrop across the whole viewport.
        tree.upsert_node(solid(
            1,
            RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32),
            [0.0, 0.85, 0.1, 1.0],
        ))
        .unwrap();
        // Sibling badge so a TileCacheHint::Cache / Auto group has >= 2 leaves.
        tree.upsert_node(solid(
            2,
            RectF::new(2.0, 2.0, 6.0, 6.0),
            [0.2, 0.2, 0.8, 1.0],
        ))
        .unwrap();
        let mut group_children = vec![NodeId(2)];
        if include_combined {
            let shifted = Lattice {
                columns: 2,
                rows: 2,
                smooth: false,
                offsets: vec![[shift_x, 0.0]; 4],
                shade: vec![0.0; 4],
            };
            let (mesh, effect) = crate::effects::deform::deform_mesh_with_effect(
                &shifted,
                frame,
                surface_id,
                crate::effects::deform::WindowEffectSpec {
                    shader_id,
                    uniforms: [0.0; 16],
                    margin,
                    unscaled_size: None,
                    reads_backdrop: true,
                    quality_cost: 1,
                },
            )
            .unwrap();
            tree.upsert_node(SceneNode::new(NodeId(10), mesh).with_surface_effect(effect))
                .unwrap();
            group_children.push(NodeId(10));
        }
        tree.upsert_node(SceneNode::new(
            NodeId(50),
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: cache_hint,
                children: group_children,
            },
        ))
        .unwrap();
        // Layer 2 (ABOVE the combined node): opaque pure-red overlay sitting over the flat
        // pass_bounds [8..48, 12..44], completely disjoint from the bent mesh [56..96, 12..44].
        tree.upsert_node(solid(
            60,
            RectF::new(14.0, 18.0, 28.0, 20.0),
            [1.0, 0.0, 0.0, 1.0],
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(100),
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                children: vec![NodeId(1), NodeId(50), NodeId(60)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(100))).unwrap();
        tree
    };

    let make_cpu = || {
        let mut r = renderer_on(
            RenderTier::Cpu,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                ..SceneRendererConfig::default()
            },
        );
        r.register_material_shader(
            shader_id,
            &wgsl,
            crate::wgsl::ShaderPolicy::theme_material(),
        )
        .unwrap();
        r.set_material_window_effect_role(shader_id, true);
        r.set_material_kept_under_reduce_motion(shader_id, true);
        r.register_external_surface(
            surface_id,
            32,
            24,
            client_rgba.clone(),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
        r
    };

    let ctx = FrameEvalContext::default();
    let mut incremental = make_cpu();

    // Frame 1: shift +48 px inside a TileCacheHint::Cache group; red overlay paints over flat
    // pass_bounds [14..42, 18..38].
    let tree_f1 = build_scene(601, 48.0, true, seeddesk_scene::TileCacheHint::Cache);
    let f1 = incremental.render_scene(&tree_f1, &ctx, viewport).unwrap();
    // Bent interior at (76, 28) must include the green backdrop boost (G >= 140), proving the
    // Cache group did NOT tile-cache the combined node over an empty tile.
    let bent_px = px(&f1.pixels, viewport[0], 76, 28);
    assert!(
        bent_px[1] >= 140 && bent_px[2] > 185,
        "Cache-group combined node must read live green backdrop (not empty tile), got {bent_px:?}"
    );

    // Frame 2: nudge shift to +50 px (overlay 60 does NOT move!). Incremental redraw must damage
    // flat pass_bounds and restore green under [14..42] before snapshot_surface_region reads it,
    // matching a fresh full redraw bit-for-bit with zero stale red-overlay bleed!
    let tree_f2 = build_scene(601, 50.0, true, seeddesk_scene::TileCacheHint::Cache);
    let inc_f2 = incremental.render_scene(&tree_f2, &ctx, viewport).unwrap();
    assert!(
        !inc_f2.damage.is_empty()
            && inc_f2
                .damage
                .iter()
                .all(|r| r.width < viewport[0] as f32 || r.height < viewport[1] as f32),
        "Frame 2 must take the incremental damage path rather than a full redraw: {:?}",
        inc_f2.damage
    );
    let mut fresh = make_cpu();
    let full_f2 = fresh.render_scene(&tree_f2, &ctx, viewport).unwrap();
    assert_eq!(
        inc_f2.pixels, full_f2.pixels,
        "Tier 0 incremental redraw must match full redraw bit-for-bit without stale overlay bleed"
    );
    let bent_f2 = px(&inc_f2.pixels, viewport[0], 78, 28);
    assert!(
        bent_f2[1] >= 140,
        "bent interior on incremental redraw must still see green backdrop (not stale red overlay with G=0), got {bent_f2:?}"
    );

    // Frame 3: enable reduce_motion (kept_under_reduce_motion = true draws unbent at pass_bounds
    // [8..48, 12..44], outside the shifted mesh AABB), then Frame 4 removes the combined node.
    // Note: removing the sole surface node also updates surface_fingerprint; incremental movement
    // with an identical surface_fingerprint is verified separately below.
    let rm = crate::AccessibilityOverrides {
        reduce_motion: true,
        ..Default::default()
    };
    incremental.set_accessibility(rm);
    let inc_rm = incremental.render_scene(&tree_f2, &ctx, viewport).unwrap();
    // Unbent amber halo at (10, 28) is visible under reduce_motion.
    let halo_rm = px(&inc_rm.pixels, viewport[0], 10, 28);
    assert!(
        halo_rm[0] > 180 && halo_rm[1] > 150,
        "kept_under_reduce_motion must draw unbent halo at pass_bounds, got {halo_rm:?}"
    );

    let tree_removed = build_scene(601, 50.0, false, seeddesk_scene::TileCacheHint::Cache);
    let inc_removed = incremental
        .render_scene(&tree_removed, &ctx, viewport)
        .unwrap();
    let mut fresh_rm = make_cpu();
    fresh_rm.set_accessibility(rm);
    let full_removed = fresh_rm
        .render_scene(&tree_removed, &ctx, viewport)
        .unwrap();
    assert_eq!(
        inc_removed.pixels, full_removed.pixels,
        "removing kept_under_reduce_motion combined node must clear pass_bounds with zero ghosting"
    );
}

/// Verifies Tier 0 incremental redraws under `reduce_motion` when moving a
/// `kept_under_reduce_motion` combined node across frames while keeping the same `surface_id`:
/// `surface_fingerprint` stays identical, so Tier 0 genuinely takes the incremental damage path
/// and must clear the old unbent `pass_bounds` (disjoint from both old and new bent meshes) with
/// zero ghosting and bit-for-bit parity with a fresh full redraw.
#[test]
fn combined_tier0_reduce_motion_incremental_move_matches_full_redraw() {
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let shader_id = seeddesk_scene::ShaderId(0x5eed_e111);
    let surface_id = SurfaceId(77);
    let wgsl = combined_window_effect_wgsl();
    let client_rgba = [200u8, 60, 30, 255].repeat(32 * 24);
    let viewport = [144, 64];
    let margin = [4.0, 4.0, 4.0, 4.0];

    let build_scene = |frame: RectF, shift_x: f32| {
        let mut tree = SceneTree::new(SceneId(602));
        tree.upsert_node(solid(
            1,
            RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32),
            [0.0, 0.85, 0.1, 1.0],
        ))
        .unwrap();
        let shifted = Lattice {
            columns: 2,
            rows: 2,
            smooth: false,
            offsets: vec![[shift_x, 0.0]; 4],
            shade: vec![0.0; 4],
        };
        let (mesh, effect) = crate::effects::deform::deform_mesh_with_effect(
            &shifted,
            frame,
            surface_id,
            crate::effects::deform::WindowEffectSpec {
                shader_id,
                uniforms: [0.0; 16],
                margin,
                unscaled_size: None,
                reads_backdrop: true,
                quality_cost: 1,
            },
        )
        .unwrap();
        tree.upsert_node(SceneNode::new(NodeId(10), mesh).with_surface_effect(effect))
            .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(100),
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                children: vec![NodeId(1), NodeId(10)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(100))).unwrap();
        tree
    };

    let rm = crate::AccessibilityOverrides {
        reduce_motion: true,
        ..Default::default()
    };
    let make_cpu = || {
        let mut r = renderer_on(
            RenderTier::Cpu,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                ..SceneRendererConfig::default()
            },
        );
        r.register_material_shader(
            shader_id,
            &wgsl,
            crate::wgsl::ShaderPolicy::theme_material(),
        )
        .unwrap();
        r.set_material_window_effect_role(shader_id, true);
        r.set_material_kept_under_reduce_motion(shader_id, true);
        r.register_external_surface(
            surface_id,
            32,
            24,
            client_rgba.clone(),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
        r.set_accessibility(rm);
        r
    };

    let ctx = FrameEvalContext::default();
    let mut incremental = make_cpu();

    // Frame 1: pass_bounds [8..48, 12..44], shifted mesh [58..98, 12..44]. Under reduce_motion,
    // kept_under_reduce_motion draws unbent at pass_bounds (amber halo at (10, 28)).
    let tree_f1 = build_scene(RectF::new(12.0, 16.0, 32.0, 24.0), 50.0);
    let f1 = incremental.render_scene(&tree_f1, &ctx, viewport).unwrap();
    let old_halo = px(&f1.pixels, viewport[0], 10, 28);
    assert!(
        old_halo[0] > 180 && old_halo[1] > 150,
        "Frame 1 must draw unbent amber halo at old pass_bounds, got {old_halo:?}"
    );

    // Frame 2: keep the exact same surface_id (surface_fingerprint unchanged) and move the
    // combined node to frame (56, 16, 32, 24) -> new pass_bounds [52..92, 12..44], shifted mesh
    // [76..116, 12..44]. Old pass_bounds [8..48, 12..44] is disjoint from old mesh, new
    // pass_bounds, and new mesh, so only proper visual_bounds tracking clears it incrementally.
    let tree_f2 = build_scene(RectF::new(56.0, 16.0, 32.0, 24.0), 24.0);
    let inc_f2 = incremental.render_scene(&tree_f2, &ctx, viewport).unwrap();
    assert!(
        !inc_f2.damage.is_empty()
            && inc_f2
                .damage
                .iter()
                .all(|r| r.width < viewport[0] as f32 && r.height < viewport[1] as f32),
        "Frame 2 must stay strictly partial (genuine incremental damage, not full redraw): {:?}",
        inc_f2.damage
    );
    assert!(
        inc_f2.damage.iter().any(|r| r.contains(10.0, 28.0)),
        "incremental damage must include old unbent pass_bounds: {:?}",
        inc_f2.damage
    );

    let mut fresh = make_cpu();
    let full_f2 = fresh.render_scene(&tree_f2, &ctx, viewport).unwrap();
    assert_eq!(
        inc_f2.pixels, full_f2.pixels,
        "moving kept_under_reduce_motion combined node incrementally must match full redraw bit-for-bit"
    );
    let cleared_old = px(&inc_f2.pixels, viewport[0], 10, 28);
    assert!(
        cleared_old[0] < 10 && cleared_old[1] > 200 && cleared_old[2] < 40,
        "old pass_bounds must be restored to green backdrop with zero ghost, got {cleared_old:?}"
    );
    let moved_halo = px(&inc_f2.pixels, viewport[0], 54, 28);
    assert!(
        moved_halo[0] > 180 && moved_halo[1] > 150,
        "new pass_bounds must show moved amber halo, got {moved_halo:?}"
    );

    // Frame 3: move back along both axes (same surface_id) to confirm repeated incremental moves.
    let tree_f3 = build_scene(RectF::new(16.0, 24.0, 32.0, 24.0), 40.0);
    let inc_f3 = incremental.render_scene(&tree_f3, &ctx, viewport).unwrap();
    assert!(
        !inc_f3.damage.is_empty()
            && inc_f3
                .damage
                .iter()
                .all(|r| r.width < viewport[0] as f32 && r.height < viewport[1] as f32),
        "Frame 3 must also take the incremental damage path: {:?}",
        inc_f3.damage
    );
    let mut fresh_f3 = make_cpu();
    let full_f3 = fresh_f3.render_scene(&tree_f3, &ctx, viewport).unwrap();
    assert_eq!(
        inc_f3.pixels, full_f3.pixels,
        "repeated incremental reduce_motion move must match full redraw bit-for-bit"
    );
}

/// Verifies Tier 0 incremental redraws produce zero stale pixels when two disjoint raw damage
/// rects coalesce into a box that newly overlaps a backdrop reader (`BackdropBlur`,
/// `MaterialPass` reading `Backdrop`, and combined `SurfaceEffectPass` with `reads_backdrop`).
#[test]
fn tier0_coalesced_damage_backdrop_readers_have_no_stale_pixels() {
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let viewport = [140, 80];
    let ctx = FrameEvalContext::default();

    // 1. BackdropBlur: visual bounds (50,0)-(120,8) from bounds (54,0)-(116,4) + blur_radius 4.
    // Raw damage rects (0,0)-(20,14) and (10,10)-(60,60) neither intersect (50,0)-(120,8), yet
    // coalesce into (0,0)-(60,60), overlapping (50,0)-(60,8). An opaque red overlay sits above
    // the right half (60,0)-(120,8); without fixpoint re-expansion, the blur at x=58..60 bleeds
    // stale red from Frame 1.
    let build_blur_scene = |box_tint: [f32; 4]| {
        let mut tree = SceneTree::new(SceneId(610));
        tree.upsert_node(solid(
            1,
            RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32),
            [0.0, 0.85, 0.1, 1.0],
        ))
        .unwrap();
        tree.upsert_node(solid(2, RectF::new(0.0, 0.0, 20.0, 14.0), box_tint))
            .unwrap();
        tree.upsert_node(solid(3, RectF::new(10.0, 10.0, 50.0, 50.0), box_tint))
            .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(4),
            NodeKind::BackdropBlur {
                bounds: RectF::new(54.0, 0.0, 62.0, 4.0),
                corners: [seeddesk_scene::CornerSpec::Square; 4],
                blur_radius: 4.0,
                tint: ColorRgba([0.0, 0.0, 0.0, 0.0]),
            },
        ))
        .unwrap();
        tree.upsert_node(solid(
            5,
            RectF::new(60.0, 0.0, 60.0, 8.0),
            [1.0, 0.0, 0.0, 1.0],
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(100),
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                children: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(100))).unwrap();
        tree
    };
    let make_plain_cpu = || {
        renderer_on(
            RenderTier::Cpu,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                ..SceneRendererConfig::default()
            },
        )
    };
    let mut inc_blur = make_plain_cpu();
    let blur_f1 = build_blur_scene([0.1, 0.2, 0.8, 1.0]);
    let blur_f2 = build_blur_scene([0.2, 0.3, 0.9, 1.0]);
    inc_blur.render_scene(&blur_f1, &ctx, viewport).unwrap();
    let inc_blur_f2 = inc_blur.render_scene(&blur_f2, &ctx, viewport).unwrap();
    assert_eq!(
        inc_blur_f2.damage,
        vec![RectF::new(0.0, 0.0, 120.0, 60.0)],
        "BackdropBlur coalesced fixpoint damage must expand to (0,0)-(120,60) (partial viewport)"
    );
    let mut fresh_blur = make_plain_cpu();
    let full_blur_f2 = fresh_blur.render_scene(&blur_f2, &ctx, viewport).unwrap();
    assert_eq!(
        inc_blur_f2.pixels, full_blur_f2.pixels,
        "Tier 0 BackdropBlur incremental redraw must match full redraw bit-for-bit without stale red bleed"
    );
    assert_eq!(
        px(&inc_blur_f2.pixels, viewport[0], 59, 2)[0],
        0,
        "BackdropBlur edge pixel (59,2) must have zero stale red bleed from overlay at x>=60"
    );

    // 2. MaterialPass(MaterialInput::Backdrop) at exact counterexample (50,0)-(120,4):
    // Raw damage rects (0,0)-(20,10) and (10,5)-(60,60) coalesce into (0,0)-(60,60).
    // Shader samples viewport backdrop at (100, 2) under an opaque red overlay covering
    // (60,0)-(120,4); stale pixels would turn (55,2) red instead of green.
    let mat_shader_id = seeddesk_scene::ShaderId(0x5eed_e112);
    let mat_wgsl = format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            let sample = load_input0(vec2<f32>(100.5, 2.5));\n\
            return vec4<f32>(sample.rgb, 1.0);\n\
        }}\n",
        crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
    );
    let build_mat_scene = |box_tint: [f32; 4]| {
        let mut tree = SceneTree::new(SceneId(611));
        tree.upsert_node(solid(
            1,
            RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32),
            [0.0, 0.85, 0.1, 1.0],
        ))
        .unwrap();
        tree.upsert_node(solid(2, RectF::new(0.0, 0.0, 20.0, 10.0), box_tint))
            .unwrap();
        tree.upsert_node(solid(3, RectF::new(10.0, 5.0, 50.0, 55.0), box_tint))
            .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(4),
            NodeKind::MaterialPass {
                bounds: RectF::new(50.0, 0.0, 70.0, 4.0),
                shader_id: mat_shader_id,
                uniforms: [0.0; 16],
                inputs: vec![seeddesk_scene::MaterialInput::Backdrop],
                ping_pong_id: None,
                quality_cost: 1,
            },
        ))
        .unwrap();
        tree.upsert_node(solid(
            5,
            RectF::new(60.0, 0.0, 60.0, 4.0),
            [1.0, 0.0, 0.0, 1.0],
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(100),
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                children: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(100))).unwrap();
        tree
    };
    let make_mat_cpu = || {
        let mut r = make_plain_cpu();
        r.register_material_shader(
            mat_shader_id,
            &mat_wgsl,
            crate::wgsl::ShaderPolicy::theme_material(),
        )
        .unwrap();
        r
    };
    let mut inc_mat = make_mat_cpu();
    let mat_f1 = build_mat_scene([0.1, 0.2, 0.8, 1.0]);
    let mat_f2 = build_mat_scene([0.2, 0.3, 0.9, 1.0]);
    inc_mat.render_scene(&mat_f1, &ctx, viewport).unwrap();
    let inc_mat_f2 = inc_mat.render_scene(&mat_f2, &ctx, viewport).unwrap();
    assert_eq!(
        inc_mat_f2.damage,
        vec![RectF::new(0.0, 0.0, 120.0, 60.0)],
        "MaterialPass coalesced fixpoint damage must expand to (0,0)-(120,60) (partial viewport)"
    );
    let mut fresh_mat = make_mat_cpu();
    let full_mat_f2 = fresh_mat.render_scene(&mat_f2, &ctx, viewport).unwrap();
    assert_eq!(
        inc_mat_f2.pixels, full_mat_f2.pixels,
        "Tier 0 MaterialPass(reads_backdrop) incremental redraw must match full redraw bit-for-bit"
    );
    let mat_px = px(&inc_mat_f2.pixels, viewport[0], 55, 2);
    assert!(
        mat_px[0] == 0 && mat_px[1] > 200,
        "MaterialPass pixel (55,2) must read live green backdrop, not stale red overlay: {mat_px:?}"
    );

    // 3. Combined SurfaceEffectPass(reads_backdrop) whose padded mesh visual_bounds is exact
    // (50,0)-(120,4) (deform_mesh_with_effect pads bounds by 1 px around window_bounds
    // (51,0)-(119,3), leaving a 1 px gap above (10,5)-(60,60)). Shader reads input1 at local
    // pass coordinate (49, 1) == viewport (100, 1), under the opaque red overlay (60,0)-(120,4).
    let combined_shader_id = seeddesk_scene::ShaderId(0x5eed_e113);
    let surface_id = SurfaceId(78);
    let client_rgba = [20u8, 40, 200, 255].repeat(68 * 3);
    let combined_wgsl = format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            let src = load_input0(v.uv * mp.input0_size.xy);\n\
            let bg = load_input1(vec2<f32>(49.5, 1.5));\n\
            return vec4<f32>(bg.r, bg.g, src.b, 1.0);\n\
        }}\n",
        crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
    );
    let build_combined_scene = |box_tint: [f32; 4]| {
        let mut tree = SceneTree::new(SceneId(612));
        tree.upsert_node(solid(
            1,
            RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32),
            [0.0, 0.85, 0.1, 1.0],
        ))
        .unwrap();
        tree.upsert_node(solid(2, RectF::new(0.0, 0.0, 20.0, 10.0), box_tint))
            .unwrap();
        tree.upsert_node(solid(3, RectF::new(10.0, 5.0, 50.0, 55.0), box_tint))
            .unwrap();
        let (mesh, effect) = crate::effects::deform::deform_mesh_with_effect(
            &Lattice::flat(),
            RectF::new(51.0, 0.0, 68.0, 3.0),
            surface_id,
            crate::effects::deform::WindowEffectSpec {
                shader_id: combined_shader_id,
                uniforms: [0.0; 16],
                margin: [0.0; 4],
                unscaled_size: None,
                reads_backdrop: true,
                quality_cost: 1,
            },
        )
        .unwrap();
        tree.upsert_node(SceneNode::new(NodeId(4), mesh).with_surface_effect(effect))
            .unwrap();
        tree.upsert_node(solid(
            5,
            RectF::new(60.0, 0.0, 60.0, 4.0),
            [1.0, 0.0, 0.0, 1.0],
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(100),
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                children: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(100))).unwrap();
        tree
    };
    let make_combined_cpu = || {
        let mut r = make_plain_cpu();
        r.register_material_shader(
            combined_shader_id,
            &combined_wgsl,
            crate::wgsl::ShaderPolicy::theme_material(),
        )
        .unwrap();
        r.set_material_window_effect_role(combined_shader_id, true);
        r.register_external_surface(
            surface_id,
            68,
            3,
            client_rgba.clone(),
            crate::SurfaceAlpha::Straight,
        )
        .unwrap();
        r
    };
    let mut inc_comb = make_combined_cpu();
    let comb_f1 = build_combined_scene([0.1, 0.2, 0.8, 1.0]);
    let comb_f2 = build_combined_scene([0.2, 0.3, 0.9, 1.0]);
    inc_comb.render_scene(&comb_f1, &ctx, viewport).unwrap();
    let inc_comb_f2 = inc_comb.render_scene(&comb_f2, &ctx, viewport).unwrap();
    assert_eq!(
        inc_comb_f2.damage,
        vec![RectF::new(0.0, 0.0, 120.0, 60.0)],
        "Combined SurfaceEffectPass coalesced fixpoint damage must expand to (0,0)-(120,60) (partial viewport)"
    );
    let mut fresh_comb = make_combined_cpu();
    let full_comb_f2 = fresh_comb.render_scene(&comb_f2, &ctx, viewport).unwrap();
    assert_eq!(
        inc_comb_f2.pixels, full_comb_f2.pixels,
        "Tier 0 combined SurfaceEffectPass(reads_backdrop) incremental redraw must match full redraw bit-for-bit"
    );
    let comb_px = px(&inc_comb_f2.pixels, viewport[0], 55, 1);
    assert!(
        comb_px[0] == 0 && comb_px[1] > 200 && comb_px[2] > 180,
        "Combined SurfaceEffectPass pixel (55,1) must read live green backdrop + surface blue, got {comb_px:?}"
    );
}

/// Verifies Tier 0 incremental redraws match full redraws bit-for-bit when outward device-pixel
/// rounding or pixel-rect coalescing causes damage rects that were disjoint in floating-point
/// space to merge over or share a boundary pixel with a backdrop reader — at 100% scale with
/// fractional coordinates AND at 125% / 150% HiDPI scales.
#[test]
fn tier0_fractional_and_hidpi_coalesced_damage_backdrop_readers_match_full_redraw() {
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let ctx = FrameEvalContext::default();
    let make_cpu = |scale_percent: u16| {
        renderer_on(
            RenderTier::Cpu,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                scale_percent,
                ..SceneRendererConfig::default()
            },
        )
    };

    // 1. 100% scale fractional counterexample:
    // Raw damage rects (0,0)-(20,10.375) and (10,10.625)-(60,60) stay separate in DamageTracker
    // (10.375 < 10.625) and neither overlaps the reader at (50,0)-(120,4). Tier 0 rounds them
    // outward to [0,0,20,11] and [10,10,60,60] which coalesce into [0,0,60,60] and newly overlap
    // the reader. Test all three backdrop reader kinds (BackdropBlur, MaterialPass, SurfaceEffectPass).
    {
        let viewport = [140, 80];
        let viewport_rect = RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);
        let box_a = RectF::new(0.0, 0.0, 20.0, 10.375);
        let box_b = RectF::new(10.0, 10.625, 50.0, 49.375);

        // 1a. BackdropBlur: bounds (54,0)-(116,4) + blur_radius 4 -> visual_bounds (50,0)-(120,8),
        // disjoint from both box_a (x <= 20) and box_b (y >= 10.625 > 8).
        let build_blur = |box_tint: [f32; 4]| {
            let mut tree = SceneTree::new(SceneId(620));
            tree.upsert_node(solid(1, viewport_rect, [0.0, 0.85, 0.1, 1.0]))
                .unwrap();
            tree.upsert_node(solid(2, box_a, box_tint)).unwrap();
            tree.upsert_node(solid(3, box_b, box_tint)).unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(4),
                NodeKind::BackdropBlur {
                    bounds: RectF::new(54.0, 0.0, 62.0, 4.0),
                    corners: [seeddesk_scene::CornerSpec::Square; 4],
                    blur_radius: 4.0,
                    tint: ColorRgba([0.0, 0.0, 0.0, 0.0]),
                },
            ))
            .unwrap();
            tree.upsert_node(solid(
                5,
                RectF::new(60.0, 0.0, 60.0, 8.0),
                [1.0, 0.0, 0.0, 1.0],
            ))
            .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(100),
                NodeKind::Group {
                    transform: seeddesk_scene::Transform3D::IDENTITY,
                    clip: None,
                    opacity: 1.0,
                    tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                    children: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)],
                },
            ))
            .unwrap();
            tree.set_root(Some(NodeId(100))).unwrap();
            tree
        };
        let f1 = build_blur([0.1, 0.2, 0.8, 1.0]);
        let f2 = build_blur([0.2, 0.3, 0.9, 1.0]);
        let float_dmg = seeddesk_scene::DamageTracker::default().compute_damage(
            Some(&f1.evaluate(&ctx)),
            &f2.evaluate(&ctx),
            viewport_rect,
        );
        assert_eq!(
            float_dmg.len(),
            2,
            "float DamageTracker must keep fractional rects separate so Tier 0 pixel fixpoint is exercised: {float_dmg:?}"
        );
        let mut inc = make_cpu(100);
        inc.render_scene(&f1, &ctx, viewport).unwrap();
        let inc_f2 = inc.render_scene(&f2, &ctx, viewport).unwrap();
        assert_eq!(inc_f2.damage, vec![RectF::new(0.0, 0.0, 120.0, 60.0)]);
        let mut fresh = make_cpu(100);
        let full_f2 = fresh.render_scene(&f2, &ctx, viewport).unwrap();
        assert_eq!(
            inc_f2.pixels, full_f2.pixels,
            "100% fractional coalescing BackdropBlur incremental redraw must match full redraw bit-for-bit"
        );
        assert_eq!(px(&inc_f2.pixels, viewport[0], 59, 2)[0], 0);

        // 1b. MaterialPass(MaterialInput::Backdrop) at (50,0)-(120,4).
        let mat_shader = seeddesk_scene::ShaderId(0x5eed_e120);
        let mat_wgsl = format!(
            "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
                let sample = load_input0(vec2<f32>(100.5, 2.5));\n\
                return vec4<f32>(sample.rgb, 1.0);\n\
            }}\n",
            crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
        );
        let build_mat = |box_tint: [f32; 4]| {
            let mut tree = SceneTree::new(SceneId(621));
            tree.upsert_node(solid(1, viewport_rect, [0.0, 0.85, 0.1, 1.0]))
                .unwrap();
            tree.upsert_node(solid(2, box_a, box_tint)).unwrap();
            tree.upsert_node(solid(3, box_b, box_tint)).unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(4),
                NodeKind::MaterialPass {
                    bounds: RectF::new(50.0, 0.0, 70.0, 4.0),
                    shader_id: mat_shader,
                    uniforms: [0.0; 16],
                    inputs: vec![seeddesk_scene::MaterialInput::Backdrop],
                    ping_pong_id: None,
                    quality_cost: 1,
                },
            ))
            .unwrap();
            tree.upsert_node(solid(
                5,
                RectF::new(60.0, 0.0, 60.0, 4.0),
                [1.0, 0.0, 0.0, 1.0],
            ))
            .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(100),
                NodeKind::Group {
                    transform: seeddesk_scene::Transform3D::IDENTITY,
                    clip: None,
                    opacity: 1.0,
                    tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                    children: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)],
                },
            ))
            .unwrap();
            tree.set_root(Some(NodeId(100))).unwrap();
            tree
        };
        let make_mat = || {
            let mut r = make_cpu(100);
            r.register_material_shader(
                mat_shader,
                &mat_wgsl,
                crate::wgsl::ShaderPolicy::theme_material(),
            )
            .unwrap();
            r
        };
        let mf1 = build_mat([0.1, 0.2, 0.8, 1.0]);
        let mf2 = build_mat([0.2, 0.3, 0.9, 1.0]);
        let mut inc_m = make_mat();
        inc_m.render_scene(&mf1, &ctx, viewport).unwrap();
        let inc_mf2 = inc_m.render_scene(&mf2, &ctx, viewport).unwrap();
        assert_eq!(inc_mf2.damage, vec![RectF::new(0.0, 0.0, 120.0, 60.0)]);
        let mut fresh_m = make_mat();
        let full_mf2 = fresh_m.render_scene(&mf2, &ctx, viewport).unwrap();
        assert_eq!(
            inc_mf2.pixels, full_mf2.pixels,
            "100% fractional coalescing MaterialPass(Backdrop) incremental redraw must match full redraw bit-for-bit"
        );
        assert_eq!(px(&inc_mf2.pixels, viewport[0], 55, 2)[0], 0);

        // 1c. Combined SurfaceEffectPass(reads_backdrop) with padded visual_bounds (50,0)-(120,4).
        let comb_shader = seeddesk_scene::ShaderId(0x5eed_e121);
        let surface_id = SurfaceId(79);
        let client_rgba = [20u8, 40, 200, 255].repeat(68 * 3);
        let comb_wgsl = format!(
            "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
                let src = load_input0(v.uv * mp.input0_size.xy);\n\
                let bg = load_input1(vec2<f32>(49.5, 1.5));\n\
                return vec4<f32>(bg.r, bg.g, src.b, 1.0);\n\
            }}\n",
            crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
        );
        let build_comb = |box_tint: [f32; 4]| {
            let mut tree = SceneTree::new(SceneId(622));
            tree.upsert_node(solid(1, viewport_rect, [0.0, 0.85, 0.1, 1.0]))
                .unwrap();
            tree.upsert_node(solid(2, box_a, box_tint)).unwrap();
            tree.upsert_node(solid(3, box_b, box_tint)).unwrap();
            let (mesh, effect) = crate::effects::deform::deform_mesh_with_effect(
                &Lattice::flat(),
                RectF::new(51.0, 0.0, 68.0, 3.0),
                surface_id,
                crate::effects::deform::WindowEffectSpec {
                    shader_id: comb_shader,
                    uniforms: [0.0; 16],
                    margin: [0.0; 4],
                    unscaled_size: None,
                    reads_backdrop: true,
                    quality_cost: 1,
                },
            )
            .unwrap();
            tree.upsert_node(SceneNode::new(NodeId(4), mesh).with_surface_effect(effect))
                .unwrap();
            tree.upsert_node(solid(
                5,
                RectF::new(60.0, 0.0, 60.0, 4.0),
                [1.0, 0.0, 0.0, 1.0],
            ))
            .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(100),
                NodeKind::Group {
                    transform: seeddesk_scene::Transform3D::IDENTITY,
                    clip: None,
                    opacity: 1.0,
                    tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                    children: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)],
                },
            ))
            .unwrap();
            tree.set_root(Some(NodeId(100))).unwrap();
            tree
        };
        let make_comb = || {
            let mut r = make_cpu(100);
            r.register_material_shader(
                comb_shader,
                &comb_wgsl,
                crate::wgsl::ShaderPolicy::theme_material(),
            )
            .unwrap();
            r.set_material_window_effect_role(comb_shader, true);
            r.register_external_surface(
                surface_id,
                68,
                3,
                client_rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();
            r
        };
        let cf1 = build_comb([0.1, 0.2, 0.8, 1.0]);
        let cf2 = build_comb([0.2, 0.3, 0.9, 1.0]);
        let mut inc_c = make_comb();
        inc_c.render_scene(&cf1, &ctx, viewport).unwrap();
        let inc_cf2 = inc_c.render_scene(&cf2, &ctx, viewport).unwrap();
        assert_eq!(inc_cf2.damage, vec![RectF::new(0.0, 0.0, 120.0, 60.0)]);
        let mut fresh_c = make_comb();
        let full_cf2 = fresh_c.render_scene(&cf2, &ctx, viewport).unwrap();
        assert_eq!(
            inc_cf2.pixels, full_cf2.pixels,
            "100% fractional coalescing combined SurfaceEffectPass incremental redraw must match full redraw bit-for-bit"
        );
        assert_eq!(px(&inc_cf2.pixels, viewport[0], 55, 1)[0], 0);
    }

    // 2. 125% HiDPI scale: pure-integer-logical boundary touching at fractional device x=51.25.
    // Logical Box A (0,0)-(41,7) -> world (0,0)-(51.25,8.75) -> device [0,0,52,9].
    // Logical MaterialPass(Backdrop) (41,0)-(96,4) -> world (51.25,0)-(120,5) -> device [51,0,120,5].
    // Disjoint in float (51.25 == 51.25), yet both touch device pixel column 51.
    {
        let viewport = [160, 80];
        let viewport_rect = RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);
        let shader_id = seeddesk_scene::ShaderId(0x5eed_e122);
        let wgsl = format!(
            "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
                let sample = load_input0(vec2<f32>(100.5, 2.5));\n\
                return vec4<f32>(sample.rgb, 1.0);\n\
            }}\n",
            crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
        );
        let build_125 = |box_tint: [f32; 4]| {
            let mut tree = SceneTree::new(SceneId(623));
            tree.upsert_node(solid(
                1,
                RectF::new(0.0, 0.0, 128.0, 64.0),
                [0.0, 0.85, 0.1, 1.0],
            ))
            .unwrap();
            tree.upsert_node(solid(2, RectF::new(0.0, 0.0, 41.0, 7.0), box_tint))
                .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(4),
                NodeKind::MaterialPass {
                    bounds: RectF::new(41.0, 0.0, 55.0, 4.0),
                    shader_id,
                    uniforms: [0.0; 16],
                    inputs: vec![seeddesk_scene::MaterialInput::Backdrop],
                    ping_pong_id: None,
                    quality_cost: 1,
                },
            ))
            .unwrap();
            tree.upsert_node(solid(
                5,
                RectF::new(48.0, 0.0, 48.0, 4.0),
                [1.0, 0.0, 0.0, 1.0],
            ))
            .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(100),
                NodeKind::Group {
                    transform: seeddesk_scene::Transform3D::scale(1.25, 1.25, 1.0),
                    clip: None,
                    opacity: 1.0,
                    tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                    children: vec![NodeId(1), NodeId(2), NodeId(4), NodeId(5)],
                },
            ))
            .unwrap();
            tree.set_root(Some(NodeId(100))).unwrap();
            tree
        };
        let make_125 = || {
            let mut r = make_cpu(125);
            r.register_material_shader(
                shader_id,
                &wgsl,
                crate::wgsl::ShaderPolicy::theme_material(),
            )
            .unwrap();
            r
        };
        let f1 = build_125([0.1, 0.2, 0.8, 1.0]);
        let f2 = build_125([0.2, 0.3, 0.9, 1.0]);
        let float_dmg = seeddesk_scene::DamageTracker::default().compute_damage(
            Some(&f1.evaluate(&ctx)),
            &f2.evaluate(&ctx),
            viewport_rect,
        );
        assert_eq!(
            float_dmg,
            vec![RectF::new(0.0, 0.0, 51.25, 8.75)],
            "float DamageTracker sees edge-sharing at 51.25 without expanding into reader"
        );
        let mut inc = make_125();
        inc.render_scene(&f1, &ctx, viewport).unwrap();
        let inc_f2 = inc.render_scene(&f2, &ctx, viewport).unwrap();
        assert_eq!(inc_f2.damage, vec![RectF::new(0.0, 0.0, 120.0, 9.0)]);
        let mut fresh = make_125();
        let full_f2 = fresh.render_scene(&f2, &ctx, viewport).unwrap();
        assert_eq!(
            inc_f2.pixels, full_f2.pixels,
            "125% HiDPI integer-logical boundary touching MaterialPass must match full redraw bit-for-bit"
        );
        assert_eq!(px(&inc_f2.pixels, viewport[0], 51, 2)[0], 0);
    }

    // 3. 150% HiDPI scale: fractional-row coalescing over BackdropBlur.
    // Logical (0,0)-(13.5,8.1) -> world (0,0)-(20.25,12.15) -> device [0,0,21,13].
    // Logical (8.2,8.2)-(39.5,39.5) -> world (12.3,12.3)-(59.25,59.25) -> device [12,12,60,60].
    // Both share device row 12 -> coalesce to [0,0,60,60], overlapping BackdropBlur
    // logical (35,0)-(76,4) + blur_radius 4 -> world visual (46.5,0)-(120,12).
    {
        let viewport = [180, 90];
        let viewport_rect = RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);
        let build_150 = |box_tint: [f32; 4]| {
            let mut tree = SceneTree::new(SceneId(624));
            tree.upsert_node(solid(
                1,
                RectF::new(0.0, 0.0, 120.0, 60.0),
                [0.0, 0.85, 0.1, 1.0],
            ))
            .unwrap();
            tree.upsert_node(solid(2, RectF::new(0.0, 0.0, 13.5, 8.1), box_tint))
                .unwrap();
            tree.upsert_node(solid(3, RectF::new(8.2, 8.2, 31.3, 31.3), box_tint))
                .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(4),
                NodeKind::BackdropBlur {
                    bounds: RectF::new(35.0, 0.0, 41.0, 4.0),
                    corners: [seeddesk_scene::CornerSpec::Square; 4],
                    blur_radius: 4.0,
                    tint: ColorRgba([0.0, 0.0, 0.0, 0.0]),
                },
            ))
            .unwrap();
            tree.upsert_node(solid(
                5,
                RectF::new(40.0, 0.0, 40.0, 8.0),
                [1.0, 0.0, 0.0, 1.0],
            ))
            .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(100),
                NodeKind::Group {
                    transform: seeddesk_scene::Transform3D::scale(1.5, 1.5, 1.0),
                    clip: None,
                    opacity: 1.0,
                    tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                    children: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)],
                },
            ))
            .unwrap();
            tree.set_root(Some(NodeId(100))).unwrap();
            tree
        };
        let f1 = build_150([0.1, 0.2, 0.8, 1.0]);
        let f2 = build_150([0.2, 0.3, 0.9, 1.0]);
        let float_dmg = seeddesk_scene::DamageTracker::default().compute_damage(
            Some(&f1.evaluate(&ctx)),
            &f2.evaluate(&ctx),
            viewport_rect,
        );
        assert_eq!(
            float_dmg.len(),
            2,
            "150% HiDPI float DamageTracker must keep boxes separate: {float_dmg:?}"
        );
        let mut inc = make_cpu(150);
        inc.render_scene(&f1, &ctx, viewport).unwrap();
        let inc_f2 = inc.render_scene(&f2, &ctx, viewport).unwrap();
        assert_eq!(inc_f2.damage, vec![RectF::new(0.0, 0.0, 120.0, 60.0)]);
        let mut fresh = make_cpu(150);
        let full_f2 = fresh.render_scene(&f2, &ctx, viewport).unwrap();
        assert_eq!(
            inc_f2.pixels, full_f2.pixels,
            "150% HiDPI coalescing BackdropBlur incremental redraw must match full redraw bit-for-bit"
        );
        // Pixel (58, 2) is outside the red overlay's 1.5x AA fringe (which ends at 59.25) yet
        // well inside the blur's 4 px sample radius from x>=60.
        assert_eq!(px(&inc_f2.pixels, viewport[0], 58, 2)[0], 0);
    }
}

/// Verifies Tier 0 `frame.damage` still expands for device-pixel backdrop readers when rendering
/// alternates between render target keys (`!cpu_holds_target`), so partial uploaders and
/// compositor damage trackers receive the affected clipped-blur and coalesced-reader regions.
#[test]
fn tier0_alternating_targets_expand_reported_damage_for_clipped_blur_and_coalesced_readers() {
    let ctx = FrameEvalContext::default();
    let viewport = [140, 80];
    let viewport_rect = RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);

    // Target 1 scene: clipped BackdropBlur (radius 8, clipped to y >= 20) + changing box at
    // y = 10..18 (outside clipped visual_bounds y >= 20, inside the 8 px blur sample halo y >= 12).
    let build_clipped_blur = |box_tint: [f32; 4]| {
        let mut tree = SceneTree::new(SceneId(630));
        tree.upsert_node(solid(1, viewport_rect, [0.0, 0.85, 0.1, 1.0]))
            .unwrap();
        tree.upsert_node(solid(2, RectF::new(50.0, 10.0, 30.0, 8.0), box_tint))
            .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::BackdropBlur {
                bounds: RectF::new(40.0, 0.0, 80.0, 60.0),
                corners: [seeddesk_scene::CornerSpec::Square; 4],
                blur_radius: 8.0,
                tint: ColorRgba([0.0, 0.0, 0.0, 0.0]),
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(4),
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::IDENTITY,
                clip: Some(seeddesk_scene::ClipShape::Rect(RectF::new(
                    0.0, 20.0, 140.0, 60.0,
                ))),
                opacity: 1.0,
                tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                children: vec![NodeId(3)],
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(100),
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                children: vec![NodeId(1), NodeId(2), NodeId(4)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(100))).unwrap();
        tree
    };

    // Target 2 scene: fractional-pixel coalescing counterexample over MaterialPass(Backdrop).
    let mat_shader = seeddesk_scene::ShaderId(0x5eed_e125);
    let mat_wgsl = format!(
        "{}\n@fragment\nfn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{\n\
            let sample = load_input0(vec2<f32>(100.5, 2.5));\n\
            return vec4<f32>(sample.rgb, 1.0);\n\
        }}\n",
        crate::pass3d::MATERIAL_PASS_PRELUDE_WGSL
    );
    let build_coalesced_mat = |box_tint: [f32; 4]| {
        let mut tree = SceneTree::new(SceneId(631));
        tree.upsert_node(solid(1, viewport_rect, [0.0, 0.85, 0.1, 1.0]))
            .unwrap();
        tree.upsert_node(solid(2, RectF::new(0.0, 0.0, 20.0, 10.375), box_tint))
            .unwrap();
        tree.upsert_node(solid(3, RectF::new(10.0, 10.625, 50.0, 49.375), box_tint))
            .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(4),
            NodeKind::MaterialPass {
                bounds: RectF::new(50.0, 0.0, 70.0, 4.0),
                shader_id: mat_shader,
                uniforms: [0.0; 16],
                inputs: vec![seeddesk_scene::MaterialInput::Backdrop],
                ping_pong_id: None,
                quality_cost: 1,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(100),
            NodeKind::Group {
                transform: seeddesk_scene::Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                children: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(100))).unwrap();
        tree
    };

    let mut renderer = renderer_on(
        RenderTier::Cpu,
        SceneRendererConfig {
            background: ColorRgba::BLACK,
            ..SceneRendererConfig::default()
        },
    );
    renderer
        .register_material_shader(
            mat_shader,
            &mat_wgsl,
            crate::wgsl::ShaderPolicy::theme_material(),
        )
        .unwrap();

    let t1_f1 = build_clipped_blur([0.1, 0.2, 0.8, 1.0]);
    let t1_f2 = build_clipped_blur([0.9, 0.1, 0.1, 1.0]);
    let t2_f1 = build_coalesced_mat([0.1, 0.2, 0.8, 1.0]);
    let t2_f2 = build_coalesced_mat([0.2, 0.3, 0.9, 1.0]);

    // Prime target 1, then switch to target 2 so target 1 loses cpu_state_owner.
    renderer.set_render_target_key(1);
    renderer.render_scene(&t1_f1, &ctx, viewport).unwrap();
    renderer.set_render_target_key(2);
    renderer.render_scene(&t2_f1, &ctx, viewport).unwrap();

    // Return to target 1 (!cpu_holds_target): reported damage must still expand over the clipped
    // blur at y >= 20, while remaining strictly smaller than the full viewport.
    renderer.set_render_target_key(1);
    let f1_next = renderer.render_scene(&t1_f2, &ctx, viewport).unwrap();
    assert!(
        f1_next.damage.iter().any(|r| r.contains(60.0, 24.0))
            && f1_next.damage.iter().any(|r| r.contains(115.0, 55.0)),
        "alternating-target Tier 0 reported damage must cover clipped blur rows: {:?}",
        f1_next.damage
    );
    assert!(
        f1_next
            .damage
            .iter()
            .all(|r| r.width < viewport[0] as f32 || r.height < viewport[1] as f32),
        "alternating-target Tier 0 reported damage should stay bounded to affected blur region: {:?}",
        f1_next.damage
    );

    // Return to target 2 (!cpu_holds_target): reported damage must expand to cover the
    // fractional-coalesced MaterialPass(Backdrop) at (50,0)-(120,4).
    renderer.set_render_target_key(2);
    let f2_next = renderer.render_scene(&t2_f2, &ctx, viewport).unwrap();
    assert_eq!(
        f2_next.damage,
        vec![RectF::new(0.0, 0.0, 120.0, 60.0)],
        "alternating-target Tier 0 reported damage must expand over coalesced backdrop reader"
    );
}

/// Verifies Tier 0 incremental redraws match full redraws bit-for-bit at Medium (`ds = 2`) and
/// Low (`ds = 4`) quality levels when a small-radius or zero-radius `BackdropBlur` samples pixels
/// reached through downsampling, 1D blur taps, and bilinear upsampling.
#[test]
fn tier0_medium_and_low_quality_downsampled_blur_incremental_matches_full_redraw() {
    let ctx = FrameEvalContext::default();
    let viewport = [160, 80];
    let viewport_rect = RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);

    // Exercise Medium (ds = 2) and Low (ds = 4) with both radius 0.0 (pure downsample + bilinear
    // upsample reach) and small radius 1.0 (adds 1D bilinear blur tap reach up to ~4 px at ds=2
    // and ~8-9 px at ds=4). Place a changing box just outside the unpadded blur rect yet inside
    // its downsampled sample reach, plus an opaque red overlay on the right side of the blur.
    let cases = [
        (
            crate::QualityLevel::Medium,
            2u32,
            0.0f32,
            RectF::new(40.0, 20.0, 7.0, 20.0), // ends at x=47, 1 px left of blur x=48
        ),
        (
            crate::QualityLevel::Medium,
            2u32,
            1.0f32,
            RectF::new(40.0, 20.0, 5.0, 20.0), // ends at x=45, 3 px left of blur x=48
        ),
        (
            crate::QualityLevel::Low,
            4u32,
            0.0f32,
            RectF::new(40.0, 20.0, 5.0, 20.0), // ends at x=45, 3 px left of blur x=48
        ),
        (
            crate::QualityLevel::Low,
            4u32,
            1.0f32,
            RectF::new(36.0, 20.0, 5.0, 20.0), // ends at x=41, 7 px left of blur x=48
        ),
    ];

    for (idx, (quality, expected_ds, blur_radius, mutating_box)) in cases.into_iter().enumerate() {
        assert_eq!(quality.budget().blur_downsample, expected_ds);
        assert!(quality.budget().allow_backdrop_blur);

        let build = |box_tint: [f32; 4]| {
            let mut tree = SceneTree::new(SceneId(640 + idx as u64));
            tree.upsert_node(solid(1, viewport_rect, [0.0, 0.85, 0.1, 1.0]))
                .unwrap();
            tree.upsert_node(solid(2, mutating_box, box_tint)).unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(3),
                NodeKind::BackdropBlur {
                    bounds: RectF::new(48.0, 20.0, 60.0, 20.0),
                    corners: [seeddesk_scene::CornerSpec::Square; 4],
                    blur_radius,
                    tint: ColorRgba([0.0, 0.0, 0.0, 0.0]),
                },
            ))
            .unwrap();
            tree.upsert_node(solid(
                4,
                RectF::new(96.0, 20.0, 24.0, 20.0),
                [1.0, 0.0, 0.0, 1.0],
            ))
            .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(100),
                NodeKind::Group {
                    transform: seeddesk_scene::Transform3D::IDENTITY,
                    clip: None,
                    opacity: 1.0,
                    tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
                    children: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)],
                },
            ))
            .unwrap();
            tree.set_root(Some(NodeId(100))).unwrap();
            tree
        };

        let make = || {
            let mut r = renderer_on(
                RenderTier::Cpu,
                SceneRendererConfig {
                    background: ColorRgba::BLACK,
                    ..SceneRendererConfig::default()
                },
            );
            r.set_quality_level(quality);
            r
        };

        let f1 = build([0.1, 0.2, 0.9, 1.0]);
        let f2 = build([0.95, 0.85, 0.1, 1.0]);
        let mut inc = make();
        inc.render_scene(&f1, &ctx, viewport).unwrap();
        let inc_f2 = inc.render_scene(&f2, &ctx, viewport).unwrap();
        assert!(
            !inc_f2.damage.is_empty()
                && inc_f2
                    .damage
                    .iter()
                    .all(|r| r.width < viewport[0] as f32 || r.height < viewport[1] as f32),
            "{quality:?} (r={blur_radius}): must remain partial incremental damage: {:?}",
            inc_f2.damage
        );
        assert!(
            inc_f2.damage.iter().any(|r| r.contains(50.0, 30.0)),
            "{quality:?} (r={blur_radius}): damage must expand over downsampled blur: {:?}",
            inc_f2.damage
        );
        let mut fresh = make();
        let full_f2 = fresh.render_scene(&f2, &ctx, viewport).unwrap();
        assert_eq!(
            inc_f2.pixels, full_f2.pixels,
            "{quality:?} (ds={expected_ds}, r={blur_radius}): Tier 0 incremental redraw must match full redraw bit-for-bit"
        );
    }
}

/// Verifies `CombinedDeformEffectPlan` enforces both `MAX_COMBINED_EFFECT_SIDE` (4096 px) and
/// `MAX_COMBINED_EFFECT_PIXELS` (4,194,304 px / 16 MiB) caps and computes exact per-axis
/// `backdrop_inv_scale()` without vertical drift on non-square/tall windows.
#[test]
fn combined_deform_effect_plan_caps_dimensions_and_per_axis_backdrop_scale() {
    use seeddesk_appearance::appearance::window_deform::Lattice;

    let shader_id = seeddesk_scene::ShaderId(0x5eed_e10f);
    let surface_id = SurfaceId(75);
    let mut registry = crate::pass3d::CustomShaderRegistry::new();
    registry
        .register(
            shader_id,
            &combined_window_effect_wgsl(),
            &crate::wgsl::ShaderPolicy::theme_material(),
        )
        .unwrap();
    registry.set_window_effect_role(shader_id, true);
    let budget = crate::QualityLevel::High.budget();
    let overrides = crate::AccessibilityOverrides::default();

    let eval_plan = |frame: RectF| {
        let (mesh, effect) = crate::effects::deform::deform_mesh_with_effect(
            &Lattice::flat(),
            frame,
            surface_id,
            crate::effects::deform::WindowEffectSpec {
                shader_id,
                uniforms: [0.0; 16],
                margin: [0.0; 4],
                unscaled_size: None,
                reads_backdrop: true,
                quality_cost: 1,
            },
        )
        .unwrap();
        let mut tree = SceneTree::new(SceneId(701));
        tree.upsert_node(SceneNode::new(NodeId(1), mesh).with_surface_effect(effect))
            .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        let evaluated = tree.evaluate(&FrameEvalContext::default());
        let node = evaluated.nodes[0].clone();
        (node, frame)
    };

    // 1. Tall non-square window (500 x 5000): side cap clamps height to 4096 and floors width to
    // 409, giving distinct per-axis scales (409/500 vs 4096/5000).
    let (tall_node, tall_frame) = eval_plan(RectF::new(10.0, 20.0, 500.0, 5000.0));
    let tall = crate::pass3d::plan_combined_deform_effect(&tall_node, &registry, budget, overrides)
        .expect("tall combined plan");
    assert_eq!(tall.target_size, [409, 4096]);
    assert!(tall.target_size[0] <= crate::pass3d::MAX_COMBINED_EFFECT_SIDE);
    assert!(tall.target_size[1] <= crate::pass3d::MAX_COMBINED_EFFECT_SIDE);
    assert!(
        u64::from(tall.target_size[0]) * u64::from(tall.target_size[1])
            <= crate::pass3d::MAX_COMBINED_EFFECT_PIXELS
    );
    let inv = tall.backdrop_inv_scale();
    assert!(
        (inv[0] - inv[1]).abs() > 1e-3,
        "tall capped target must have distinct per-axis inverse scales: {inv:?}"
    );
    // Bottom texel center maps onto the bottom viewport row of the pass (< 1 px error), whereas
    // reusing X's inverse scale on Y would drift past the bottom by ~7 px!
    let bottom_y = (tall.target_size[1] as f32 - 0.5) * inv[1] + tall.target_origin[1];
    let expected_bottom_y = tall_frame.bottom() - 0.5 * inv[1];
    assert!(
        (bottom_y - expected_bottom_y).abs() < 0.05,
        "per-axis inv_scale[1] must align bottom texel ({bottom_y} vs {expected_bottom_y})"
    );
    let drifted_y = (tall.target_size[1] as f32 - 0.5) * inv[0] + tall.target_origin[1];
    assert!(
        (drifted_y - expected_bottom_y).abs() > 5.0,
        "isotropic inv_scale[0] would drift on Y ({drifted_y} vs {expected_bottom_y})"
    );

    // 2. Large square window (3000 x 3000): area cap clamps total pixels <= 4,194,304 (16 MiB).
    let (sq_node, _) = eval_plan(RectF::new(0.0, 0.0, 3000.0, 3000.0));
    let sq = crate::pass3d::plan_combined_deform_effect(&sq_node, &registry, budget, overrides)
        .expect("large square combined plan");
    assert_eq!(sq.target_size, [2048, 2048]);
    assert!(
        u64::from(sq.target_size[0]) * u64::from(sq.target_size[1])
            <= crate::pass3d::MAX_COMBINED_EFFECT_PIXELS
    );
    let sq_inv = sq.backdrop_inv_scale();
    assert!((sq_inv[0] - 3000.0 / 2048.0).abs() < 1e-4);
    assert!((sq_inv[1] - 3000.0 / 2048.0).abs() < 1e-4);
}

/// Verifies combined `WindowEffect` + `build_deformed_effect_mesh` with non-identity deform
/// `scale`, `pivot`, `translation`, AND distinct `unscaled_size` + curved bend matches across
/// Tier 0 CPU, Tier 1 GLES3, and Tier 2 Vulkan, and degrades cleanly to `Deform` alone.
#[test]
fn combined_non_identity_scale_pivot_translation_and_unscaled_size_with_bend_across_all_tiers() {
    let shader_id = seeddesk_scene::ShaderId(0x5eed_e110);
    let surface_id = SurfaceId(76);
    let wgsl = combined_window_effect_wgsl();
    let client_rgba = [210u8, 70, 35, 255].repeat(40 * 32);
    let viewport = [128, 96];

    // Control lattice spans unbent_surface [20..60, 20..52] with a ridge at col 1 and valley at
    // col 2, then scales (1.25, 0.75) about pivot (40, 36) and translates (+8, -4):
    // flat_window = [40 + (20-40)*1.25 + 8, 36 + (20-36)*0.75 - 4, 40*1.25, 32*0.75]
    //             = [23.0, 20.0, 50.0, 24.0].
    let unbent = RectF::new(20.0, 20.0, 40.0, 32.0);
    let scale = [1.25_f32, 0.75_f32];
    let pivot = [40.0_f32, 36.0_f32];
    let translation = [8.0_f32, -4.0_f32];
    let offsets = [
        [0.0, 0.0],
        [0.0, -12.0],
        [0.0, 12.0],
        [0.0, 0.0],
        [0.0, 0.0],
        [0.0, -12.0],
        [0.0, 12.0],
        [0.0, 0.0],
    ];
    let shade = [0.0, -0.45, 0.55, 0.0, 0.0, -0.45, 0.55, 0.0];
    let control = crate::effects::deform::ControlLattice {
        columns: 4,
        rows: 2,
        smooth: false,
        offsets: &offsets,
        shade: &shade,
    };
    let spec = crate::effects::deform::WindowEffectSpec {
        shader_id,
        uniforms: [0.0; 16],
        margin: [8.0, 8.0, 8.0, 8.0],
        unscaled_size: Some([80.0, 64.0]),
        reads_backdrop: true,
        quality_cost: 1,
    };
    let (mesh, effect_pass) = crate::effects::deform::build_deformed_effect_mesh(
        control,
        unbent,
        unbent,
        scale,
        pivot,
        translation,
        surface_id,
        spec,
    )
    .unwrap();
    assert!((effect_pass.window_bounds.x - 23.0).abs() < 1e-4);
    assert!((effect_pass.window_bounds.y - 20.0).abs() < 1e-4);
    assert!((effect_pass.window_bounds.width - 50.0).abs() < 1e-4);
    assert!((effect_pass.window_bounds.height - 24.0).abs() < 1e-4);
    assert_eq!(effect_pass.unscaled_size, [80.0, 64.0]);

    let (expected_deform_lattice, flat_frame) =
        crate::effects::deform::GenericDeformLattice::from_control_lattice(
            control,
            unbent,
            unbent,
            scale,
            pivot,
            translation,
        )
        .unwrap();
    let deform_only_mesh = expected_deform_lattice
        .to_mesh_node(flat_frame, surface_id)
        .unwrap();

    let bg = || {
        vec![solid(
            2,
            RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32),
            [0.0, 0.65, 0.15, 1.0],
        )]
    };
    let combined_tree = combined_effect_scene(
        710,
        SceneNode::new(NodeId(10), mesh).with_surface_effect(effect_pass),
        1.0,
        1.0,
        None,
        bg(),
    );
    let deform_only_tree = combined_effect_scene(
        711,
        SceneNode::new(NodeId(10), deform_only_mesh),
        1.0,
        1.0,
        None,
        bg(),
    );
    let ctx = FrameEvalContext::default();
    let mut cpu_combined_ref: Option<Vec<u8>> = None;

    for tier in TIERS {
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                pipeline_preparation: crate::PipelinePreparation::OnFirstUse,
                ..SceneRendererConfig::default()
            },
        );
        renderer
            .register_material_shader(
                shader_id,
                &wgsl,
                crate::wgsl::ShaderPolicy::theme_material(),
            )
            .unwrap();
        renderer.set_material_window_effect_role(shader_id, true);
        renderer
            .register_external_surface(
                surface_id,
                40,
                32,
                client_rgba.clone(),
                crate::SurfaceAlpha::Straight,
            )
            .unwrap();

        let drawn = renderer
            .render_scene(&combined_tree, &ctx, viewport)
            .unwrap();
        // Ridge at col 1 (x = 23 + 50/3 ≈ 40) lifts by -12 * 0.75 = -9 px:
        // - Window top moves from y=20 to y=11 -> y=16 shows highlighted R/B-swapped blue!
        // - Scaled top margin is 8 * (24/64) = 3 px -> moves to [8..11], so y=9 shows amber halo!
        let ridge_interior = px(&drawn.pixels, viewport[0], 40, 16);
        let ridge_halo = px(&drawn.pixels, viewport[0], 40, 9);
        assert!(
            ridge_interior[2] > 210 && ridge_interior[1] > 140,
            "{tier:?}: scaled/pivoted/translated bent ridge must show highlighted R/B-swapped interior + green backdrop, got {ridge_interior:?}"
        );
        assert!(
            ridge_halo[0] > 180 && ridge_halo[1] > 150 && ridge_halo[2] < 160,
            "{tier:?}: scaled margin halo must follow pivoted/translated bent ridge, got {ridge_halo:?}"
        );
        // Valley at col 2 (x = 23 + 100/3 ≈ 56) dips by +12 * 0.75 = +9 px:
        // - Top margin moves from [17..20] to [26..29] -> y=22 exposes green backdrop!
        // - Interior body at y=36 shows darkened R/B-swapped blue!
        let valley_bg = px(&drawn.pixels, viewport[0], 56, 22);
        let valley_dark = px(&drawn.pixels, viewport[0], 56, 36);
        assert!(
            valley_bg[0] < 20 && valley_bg[1] > 150 && valley_bg[2] < 55,
            "{tier:?}: dipped valley must expose green backdrop above dipped margin, got {valley_bg:?}"
        );
        assert!(
            valley_dark[2] > 60 && valley_dark[2] < ridge_interior[2].saturating_sub(80),
            "{tier:?}: valley interior must be darkened relative to ridge: valley={valley_dark:?} ridge={ridge_interior:?}"
        );

        let reference = cpu_combined_ref.get_or_insert_with(|| drawn.pixels.clone());
        let differing = drawn
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(reference.as_chunks::<4>().0)
            .filter(|(a, b)| a.iter().zip(b.iter()).any(|(p, q)| p.abs_diff(*q) > 2))
            .count();
        assert!(
            differing <= 160,
            "{tier:?}: non-identity scale/pivot/translation + unscaled_size combined differed from CPU at {differing} pixels"
        );

        // Unregistering the custom shader degrades cleanly to the exact post-scale/pivot/translation
        // Deform-only mesh (stripping margin triangles and remapping UVs to 0..1).
        let expected_deform = renderer
            .render_scene(&deform_only_tree, &ctx, viewport)
            .unwrap()
            .pixels;
        renderer.unregister_material_shader(shader_id);
        let degraded = renderer
            .render_scene(&combined_tree, &ctx, viewport)
            .unwrap()
            .pixels;
        assert!(
            max_diff(&degraded, &expected_deform) <= 2,
            "{tier:?}: unregistered shader on scaled/pivoted/translated combined mesh must match Deform-only within <= 2 LSB (diff={})",
            max_diff(&degraded, &expected_deform)
        );
    }
}

/// A disc a scaling group draws, as a world module's drawing is drawn on a
/// display scaled to 400 %: a 10 by 10 box whose corners are 5 round, at
/// `(1, 1)` in the group, which covers `(4, 4)` to `(44, 44)` on the output.
fn scaled_disc(shadow: bool) -> SceneTree {
    let mut tree = SceneTree::new(SceneId(31));
    tree.upsert_node(SceneNode::new(
        NodeId(2),
        NodeKind::SdfBox {
            bounds: RectF::new(1.0, 1.0, 10.0, 10.0),
            corners: [seeddesk_scene::CornerSpec::Radius(5.0); 4],
            fill: seeddesk_scene::BoxFill::Solid(ColorRgba(OPAQUE_RED)),
            border_width: 1.0,
            border_color: ColorRgba(OPAQUE_BLUE),
            shadow: shadow.then_some(seeddesk_scene::BoxShadow {
                color: ColorRgba(OPAQUE_BLUE),
                offset: [0.0, 0.0],
                blur_radius: 0.0,
                spread: 1.0,
            }),
        },
    ))
    .unwrap();
    tree.upsert_node(SceneNode::new(
        NodeId(1),
        NodeKind::Group {
            transform: seeddesk_scene::Transform3D::scale(4.0, 4.0, 1.0),
            clip: None,
            opacity: 1.0,
            tile_cache: seeddesk_scene::TileCacheHint::Dynamic,
            children: vec![NodeId(2)],
        },
    ))
    .unwrap();
    tree.set_root(Some(NodeId(1))).unwrap();
    tree
}

/// Corners, border and shadow scale with the group that scales their box, on
/// every tier: a disc stays a disc on a scaled display instead of becoming a
/// square with slightly rounded corners.
#[test]
fn a_scaled_rounded_box_keeps_its_shape_on_every_tier() {
    let ctx = FrameEvalContext::default();
    for tier in TIERS {
        let mut renderer = renderer_on(tier, SceneRendererConfig::default());
        renderer.set_render_target_key(31);
        renderer.set_background(ColorRgba::WHITE);
        let disc = renderer
            .render_scene(&scaled_disc(false), &ctx, [48, 48])
            .unwrap();
        // Inside the box's corner but outside the disc, which an unscaled
        // 5 pixel corner would still have covered.
        assert_eq!(
            px(&disc.pixels, 48, 7, 7),
            [255; 4],
            "{tier:?} outside the disc"
        );
        assert_close(
            px(&disc.pixels, 48, 24, 24),
            [255, 0, 0, 255],
            1,
            &format!("{tier:?} middle of the disc"),
        );
        // The border is 4 pixels wide on the output, so 1.5 pixels in from
        // the edge is still border.
        assert_close(
            px(&disc.pixels, 48, 24, 5),
            [0, 0, 255, 255],
            1,
            &format!("{tier:?} the disc's border"),
        );
        assert_close(
            px(&disc.pixels, 48, 24, 12),
            [255, 0, 0, 255],
            1,
            &format!("{tier:?} inside the disc's border"),
        );

        renderer.set_render_target_key(32);
        let glowing = renderer
            .render_scene(&scaled_disc(true), &ctx, [48, 48])
            .unwrap();
        // The glow spreads 1 unit, 4 pixels on the output, around the disc.
        assert_close(
            px(&glowing.pixels, 48, 24, 2),
            [0, 0, 255, 255],
            1,
            &format!("{tier:?} the disc's glow"),
        );
    }
}

/// A filled square path of `color` covering `[x, y, x + 40, y + 40]`.
fn square_path(id: u64, [x, y]: [f32; 2], color: [f32; 4]) -> SceneNode {
    use seeddesk_scene::{FillRule, VectorFill, VectorPathCommand};
    SceneNode::new(
        NodeId(id),
        NodeKind::VectorPath {
            bounds: RectF::new(x, y, 40.0, 40.0),
            commands: vec![
                VectorPathCommand::MoveTo { x, y },
                VectorPathCommand::LineTo { x: x + 40.0, y },
                VectorPathCommand::LineTo {
                    x: x + 40.0,
                    y: y + 40.0,
                },
                VectorPathCommand::LineTo { x, y: y + 40.0 },
                VectorPathCommand::Close,
            ],
            fill: Some(VectorFill::Solid(ColorRgba(color))),
            stroke: None,
            fill_rule: FillRule::NonZero,
        },
    )
}

/// One frame whose paths need more atlas pages than the atlas keeps draws
/// every path with its own pixels on every tier: a page the frame already
/// placed a path on is never given to a later one, as an animated theme's
/// world, whose paths are new in every frame, would otherwise show other
/// paths' pixels in their places.
#[test]
fn a_frame_needing_more_atlas_than_it_keeps_draws_every_path_as_itself() {
    let colours = [
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0],
    ];
    let corners = [[4.0, 4.0], [52.0, 4.0], [4.0, 52.0], [52.0, 52.0]];
    let paths = |shift: f32| -> SceneTree {
        group(
            33,
            colours
                .iter()
                .zip(corners)
                .enumerate()
                .map(|(index, (colour, [x, y]))| {
                    square_path(index as u64 + 1, [x + shift, y + shift], *colour)
                })
                .collect(),
        )
    };
    let ctx = FrameEvalContext::default();
    for tier in TIERS {
        // Each path's tile takes a page of its own, and the atlas keeps two.
        let mut renderer = renderer_on(
            tier,
            SceneRendererConfig {
                atlas_page_size: 64,
                atlas_max_bytes: 2 * 64 * 64 * 4,
                ..SceneRendererConfig::default()
            },
        );
        renderer.set_render_target_key(33);
        renderer.set_background(ColorRgba::WHITE);
        // Moving them makes every frame's tiles new, as a world's are.
        for (frame, shift) in [0.0, 0.25, 0.5].into_iter().enumerate() {
            let drawn = renderer
                .render_scene(&paths(shift), &ctx, [100, 100])
                .unwrap();
            for (colour, [x, y]) in colours.iter().zip(corners) {
                let expected = colour.map(|channel| (channel * 255.0) as u8);
                assert_eq!(
                    px(&drawn.pixels, 100, x as u32 + 20, y as u32 + 20),
                    expected,
                    "{tier:?} frame {frame}: the path at ({x}, {y})"
                );
            }
        }
    }
}

/// A path wider than one tile is drawn at its full scale on every tier: a
/// bar one pixel wide at its far end stays one sharp pixel, as it would not
/// were the whole path drawn as one tile at a smaller scale and stretched.
#[test]
fn a_path_wider_than_a_tile_keeps_its_pixels_on_every_tier() {
    use seeddesk_scene::{FillRule, VectorFill, VectorPathCommand};
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
        [
            VectorPathCommand::MoveTo { x: x0, y: y0 },
            VectorPathCommand::LineTo { x: x1, y: y0 },
            VectorPathCommand::LineTo { x: x1, y: y1 },
            VectorPathCommand::LineTo { x: x0, y: y1 },
            VectorPathCommand::Close,
        ]
    };
    let mut commands = rect(0.0, 0.0, 2600.0, 4.0).to_vec();
    commands.extend(rect(2500.0, 4.0, 2501.0, 8.0));
    let tree = group(
        34,
        vec![SceneNode::new(
            NodeId(1),
            NodeKind::VectorPath {
                bounds: RectF::new(0.0, 0.0, 2600.0, 8.0),
                commands,
                fill: Some(VectorFill::Solid(ColorRgba(OPAQUE_BLUE))),
                stroke: None,
                fill_rule: FillRule::NonZero,
            },
        )],
    );
    let ctx = FrameEvalContext::default();
    for tier in TIERS {
        let mut renderer = renderer_on(tier, SceneRendererConfig::default());
        renderer.set_render_target_key(34);
        renderer.set_background(ColorRgba::WHITE);
        let drawn = renderer.render_scene(&tree, &ctx, [2604, 8]).unwrap();
        assert_eq!(
            px(&drawn.pixels, 2604, 2500, 6),
            [0, 0, 255, 255],
            "{tier:?} the one pixel bar"
        );
        assert_eq!(
            px(&drawn.pixels, 2604, 2501, 6),
            [255; 4],
            "{tier:?} beside the bar"
        );
        assert_eq!(
            px(&drawn.pixels, 2604, 2499, 6),
            [255; 4],
            "{tier:?} before the bar"
        );
        assert_eq!(
            px(&drawn.pixels, 2604, 10, 2),
            [0, 0, 255, 255],
            "{tier:?} the long band"
        );
    }
}
