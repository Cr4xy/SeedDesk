//! End-to-end daemon tests for per-surface deformation lattices, theme window
//! effects, strict active-bundle role validation, and protected-zone bounds
//! rendered directly on live client surfaces via `SetFrameSurfaces`.

use seeddesk_core::renderer_protocol::{
    CompositedSurfaceLayer, FrameStatus, RendererMessage, ScenePlaneKind, SurfaceDeform,
    SurfaceDeformLattice, SurfaceWindowEffect, SurfaceWindowEffectShader, ThemeBundleTrustMode,
    SHM_ABGR8888_FOURCC,
};
use seeddesk_render::effects::BuiltinEffect;
use seeddesk_render::pass3d::MATERIAL_PASS_PRELUDE_WGSL;
use seeddesk_render::theme_bundle::{
    bundle_file_sha256, prepare_shipped_bundle, BundleFonts, BundleMaterial, BundleMaterialRole,
    InMemoryAssetSource, PreparedThemeBundle, Theme, ThemeBundleLoader, ThemeBundleSpec,
    WasmTrustContext, BUNDLE_SCHEMA,
};
use seeddesk_render::wgsl::{ShaderCompileWorker, ShaderCompileWorkerConfig};
use seeddesk_render::{RenderTier, SceneRenderer, SceneRendererConfig};
use seeddesk_scene::{
    NodeId, NodeKind, RectF, SceneDelta, SceneId, SceneNode, AUTHENTICATION_CONTROL_ROLE,
};

use super::test_support::*;
use super::*;

fn desktop_scene(
    seq: u64,
    size: [f32; 2],
    bg_rgba: [f32; 4],
    auth_anchor: bool,
) -> seeddesk_scene::SceneDeltaBatch {
    let mut deltas = vec![
        SceneDelta::Reset {
            scene_id: SceneId(1),
        },
        SceneDelta::UpsertNode(solid_box(100, [0.0, 0.0, size[0], size[1]], bg_rgba)),
        SceneDelta::UpsertNode(group_node(3, vec![100])),
    ];
    let mut root_children = vec![3];
    if auth_anchor {
        deltas.push(SceneDelta::UpsertNode(SceneNode::new(
            NodeId(200),
            NodeKind::ControlAnchorNode {
                control_id: "dialog:authentication:0".to_owned(),
                role: AUTHENTICATION_CONTROL_ROLE.to_owned(),
                name: "Password prompt".to_owned(),
                bounds: RectF::new(0.0, 0.0, size[0], size[1]),
                source: None,
            },
        )));
        deltas.push(SceneDelta::UpsertNode(group_node(5, vec![200])));
        root_children.push(5);
    }
    deltas.push(SceneDelta::UpsertNode(group_node(
        DESKTOP_ROOT_ID.0,
        root_children,
    )));
    deltas.push(SceneDelta::SetRoot(Some(DESKTOP_ROOT_ID)));
    scene_batch(1, seq, deltas)
}

fn pleated_deform(frame: [f32; 4]) -> (SurfaceDeformLattice, SurfaceDeform) {
    // 5x2 piecewise-linear pleated lattice: columns 0, 2, 4 rise (-10 px, highlight -0.55)
    // and columns 1, 3 dip (+12 px, crease shadow +0.55) across top and bottom rows.
    let row_offsets = [
        [0.0, -10.0],
        [0.0, 12.0],
        [0.0, -10.0],
        [0.0, 12.0],
        [0.0, -10.0],
    ];
    let row_shade = [-0.55, 0.55, -0.55, 0.55, -0.55];
    let lattice = SurfaceDeformLattice {
        lattice: [5, 2],
        frame,
        smooth: false,
        offsets: row_offsets.repeat(2),
        shade: row_shade.repeat(2),
    };
    let deform = SurfaceDeform {
        lattice_index: 0,
        unbent_bounds: frame,
        scale: [1.0, 1.0],
        pivot: [frame[0], frame[1]],
        translation: [0.0, 0.0],
    };
    (lattice, deform)
}

fn custom_window_effect_wgsl() -> String {
    format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let inner_min = mp.window_rect.xy;
    let inner_max = mp.window_rect.zw;
    if inner_max.x <= inner_min.x || inner_max.y <= inner_min.y {{
        // Outside a WindowEffect invocation (`window_rect` is zero for every other pass),
        // stay neutral: Original's dark desktop ground when `params[0].x > 0.5`, else transparent.
        return vec4<f32>(0.1216, 0.1216, 0.1216, select(0.0, 1.0, mp.params[0].x > 0.5));
    }}
    let in_inner = v.uv.x >= inner_min.x && v.uv.x <= inner_max.x
        && v.uv.y >= inner_min.y && v.uv.y <= inner_max.y;
    if !in_inner {{
        return vec4<f32>(0.95, 0.75, 0.10, 1.0);
    }}
    let span = max(inner_max - inner_min, vec2<f32>(0.0001, 0.0001));
    let local_uv = clamp((v.uv - inner_min) / span, vec2<f32>(0.0), vec2<f32>(1.0));
    let surf_px = local_uv * mp.input0_size.xy;
    let src = load_input0(surf_px);
    let bg = load_input1(v.position.xy);
    let swapped = vec3<f32>(src.b, min(src.g + bg.g * 0.45, 1.0), src.r);
    return vec4<f32>(swapped, src.a);
}}
"
    )
}

pub(super) fn prepare_bundle_with_role(
    name: &str,
    trust: WasmTrustContext,
    role: BundleMaterialRole,
) -> PreparedThemeBundle {
    let wgsl = custom_window_effect_wgsl();
    let mut source = InMemoryAssetSource::new();
    source.insert("window_fx.wgsl", wgsl.as_bytes().to_vec());
    let mut theme = Theme::original();
    theme.name = name.to_owned();
    theme.label = name.to_owned();
    let mut uniforms = [0.0; 16];
    if role == BundleMaterialRole::LivingBackground {
        uniforms[0] = 1.0;
    }
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: Vec::new(),
        materials: vec![BundleMaterial {
            id: "window-halo".to_owned(),
            role,
            wgsl_path: "window_fx.wgsl".to_owned(),
            sha256: bundle_file_sha256(wgsl.as_bytes()),
            ping_pong_id: (role == BundleMaterialRole::PingPongSim).then_some(1),
            ping_pong_format: None,
            ping_pong_scale: None,
            read_ping_pong_id: None,
            quality_cost: 1,
            kept_under_reduce_motion: false,
            uniforms,
            uses_clock: false,
            uses_pointer: false,
            uses_rain: false,
            reads_screen: matches!(
                role,
                BundleMaterialRole::ScreenPost | BundleMaterialRole::WindowEffect
            ),
        }],
        wasm: None,
        accent: None,
        background_image: None,
        fonts: BundleFonts::default(),
    });
    let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 1,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap();
    let mut probe =
        SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
    ThemeBundleLoader::prepare(theme, trust, &source, &worker, &mut probe).unwrap()
}

fn register_client_rect(
    harness: &mut RendererTestHarness,
    buffer_id: u64,
    surface_id: u64,
    size: [u32; 2],
    rgba: [u8; 4],
) {
    let memfd = solid_shm_memfd(size, rgba);
    let reply = harness.register_shm_buffer(
        buffer_id,
        surface_id,
        shm_backing(SHM_ABGR8888_FOURCC, size, size[0] * 4),
        &memfd,
    );
    assert!(
        matches!(reply, RendererMessage::ClientBufferStatus { ok: true, .. }),
        "{reply:?}"
    );
}

#[test]
fn deformed_pleated_client_surface_renders_and_falls_back_under_suppression() {
    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut harness = RendererTestHarness::new(tier, &[(1, 96, 80)]);
        let client_rgba = [120u8, 128, 140, 255];
        let bg_rgba = [0.05f32, 0.08, 0.35, 1.0];
        let win_bounds = [16.0, 16.0, 64.0, 48.0];
        register_client_rect(&mut harness, 10, 500, [64, 48], client_rgba);

        let base_scene = desktop_scene(1, [96.0, 80.0], bg_rgba, false);
        let (lattice, deform) = pleated_deform(win_bounds);
        let mut bent =
            surface_placement(500, 10, win_bounds, CompositedSurfaceLayer::Window, false);
        bent.deform = Some(deform);
        harness.surfaces_with_lattices(
            1,
            ScenePlaneKind::Normal,
            false,
            vec![bent.clone()],
            vec![lattice.clone()],
        );

        let status = harness.frame(1, ScenePlaneKind::Normal, Some(&base_scene));
        assert_eq!(status, FrameStatus::Rendered, "{tier:?}");

        // Column 2 (x = 48) is a raised ridge (-10 px) with -0.55 highlight:
        // pixel (48, 11) above the unbent top edge y=16 must show bright client color.
        let ridge_above = harness.pixel(1, 48, 11);
        assert!(
            ridge_above[0] > 140 && ridge_above[1] > 140,
            "{tier:?}: expected raised bright ridge pixel above unbent top edge, got {ridge_above:?}"
        );
        // Column 1 (x = 32) is a dipped valley (+12 px) with +0.55 crease shadow:
        // pixel (32, 18) inside the unbent top edge must expose the dark-blue backdrop.
        let valley_exposed_bg = harness.pixel(1, 32, 18);
        assert!(
            valley_exposed_bg[0] < 35 && valley_exposed_bg[2] > 60,
            "{tier:?}: expected background exposed above dipped valley, got {valley_exposed_bg:?}"
        );
        // Inside the overlapping body (y = 40), the bright ridge at x=48 must be noticeably
        // lighter than the shaded valley at x=32.
        let bright_pleat = harness.pixel(1, 48, 40);
        let dark_pleat = harness.pixel(1, 32, 40);
        assert!(
            i32::from(bright_pleat[0]) > i32::from(dark_pleat[0]) + 40,
            "{tier:?}: expected crease shading contrast: ridge={bright_pleat:?} valley={dark_pleat:?}"
        );

        // Accessibility suppression (`screen_effects_off`, `reduce_motion`, `high_contrast`)
        // must restore the exact unbent client surface without ever hiding the window.
        for (step, a11y) in [
            [false, false, true],
            [false, true, false],
            [true, false, false],
        ]
        .into_iter()
        .enumerate()
        {
            let reply = harness.submit(
                FrameRequest::new(1)
                    .at(2_000_000_000 + (step as u64) * 16_000_000)
                    .a11y(a11y),
            );
            assert!(
                matches!(
                    reply,
                    RendererMessage::FrameReady {
                        status: FrameStatus::Rendered,
                        ..
                    }
                ),
                "{tier:?} a11y={a11y:?}: {reply:?}"
            );
            assert!(
                harness.pixel(1, 48, 11)[0] < 35,
                "{tier:?} a11y={a11y:?}: area above unbent top edge must be backdrop, got {:?}",
                harness.pixel(1, 48, 11)
            );
            let unbent_px = harness.pixel(1, 32, 18);
            assert!(
                (i32::from(unbent_px[0]) - i32::from(client_rgba[0])).abs() <= 2
                    && (i32::from(unbent_px[1]) - i32::from(client_rgba[1])).abs() <= 2
                    && (i32::from(unbent_px[2]) - i32::from(client_rgba[2])).abs() <= 2,
                "{tier:?} a11y={a11y:?}: unbent client window must show cleanly at (32,18), got {unbent_px:?}"
            );
        }

        // Authentication surface suppression must also restore plain unbent client pixels.
        let auth_scene = desktop_scene(2, [96.0, 80.0], bg_rgba, true);
        let auth_slice = harness.write_batch(&auth_scene);
        let reply = harness.submit(FrameRequest::new(1).at(3_000_000_000).slice(auth_slice));
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let auth_px = harness.pixel(1, 32, 18);
        assert!(
            (i32::from(auth_px[0]) - i32::from(client_rgba[0])).abs() <= 2
                && harness.pixel(1, 48, 11)[0] < 35,
            "{tier:?}: auth surface must draw unbent window, got interior={auth_px:?}, above={:?}",
            harness.pixel(1, 48, 11)
        );

        // `shows_host_card` on the placement must force plain unbent rendering even without auth.
        let clear_scene = desktop_scene(3, [96.0, 80.0], bg_rgba, false);
        let mut host_card = bent;
        host_card.shows_host_card = true;
        harness.surfaces_with_lattices(
            1,
            ScenePlaneKind::Normal,
            false,
            vec![host_card],
            vec![lattice],
        );
        assert_eq!(
            harness.frame(1, ScenePlaneKind::Normal, Some(&clear_scene)),
            FrameStatus::Rendered
        );
        let hc_px = harness.pixel(1, 32, 18);
        assert!(
            (i32::from(hc_px[0]) - i32::from(client_rgba[0])).abs() <= 2
                && harness.pixel(1, 48, 11)[0] < 35,
            "{tier:?}: shows_host_card must draw plain unbent window, got {hc_px:?}"
        );
    }
}

#[test]
fn custom_window_effect_wgsl_renders_with_margin_halo_and_falls_back_safely() {
    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut harness = RendererTestHarness::new(tier, &[(1, 80, 64)]);
        let client_rgba = [40u8, 100, 220, 255];
        let bg_rgba = [0.0f32, 1.0, 0.0, 1.0];
        let win_bounds = [16.0, 16.0, 48.0, 32.0];
        register_client_rect(&mut harness, 20, 600, [48, 32], client_rgba);

        let bundle = prepare_bundle_with_role(
            "halo-theme",
            WasmTrustContext::BuiltInTheme,
            BundleMaterialRole::WindowEffect,
        );
        let shader_id = bundle.materials[0].shader_id;
        harness.server.stage_prepared_theme_bundle(bundle);

        let scene = desktop_scene(1, [80.0, 64.0], bg_rgba, false);
        let mut effected =
            surface_placement(600, 20, win_bounds, CompositedSurfaceLayer::Window, false);
        effected.effect = Some(SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Custom(shader_id.0),
            uniforms: [0.0; 16],
            progress: 1.0,
            time_ms: Some(250),
            margin: [8.0, 8.0, 8.0, 8.0],
            unscaled_size: None,
            morph_reach: None,
            reads_backdrop: true,
            quality_cost: 1,
            frame: None,
        });
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![effected.clone()]);

        let status = harness.frame(1, ScenePlaneKind::Normal, Some(&scene));
        assert_eq!(status, FrameStatus::Rendered, "{tier:?}");

        // Interior swaps R/B (40 <-> 220) and adds green backdrop contribution (read_screen granted).
        let interior = harness.pixel(1, 40, 32);
        assert!(
            interior[0] > 190 && interior[1] > 170 && interior[2] < 70,
            "{tier:?}: expected R/B-swapped interior + backdrop green bleed, got {interior:?}"
        );
        // Margin halo outside the left window edge (x=12 is inside [8..16], y=32).
        let halo = harness.pixel(1, 12, 32);
        assert!(
            halo[0] > 200 && halo[1] > 160 && halo[2] < 50,
            "{tier:?}: expected golden margin halo outside window edge, got {halo:?}"
        );

        // External untrusted bundle (`read_screen = false`): slot 0 client surface STILL renders
        // R/B-swapped, while slot 1 backdrop is blinded (no green bleed).
        let blind_bundle = prepare_bundle_with_role(
            "blind-halo",
            WasmTrustContext::for_repository_theme(false, None, false),
            BundleMaterialRole::WindowEffect,
        );
        let blind_shader_id = blind_bundle.materials[0].shader_id;
        harness.server.stage_prepared_theme_bundle(blind_bundle);
        let mut blind_effected = effected.clone();
        blind_effected.effect.as_mut().unwrap().shader =
            SurfaceWindowEffectShader::Custom(blind_shader_id.0);
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![blind_effected]);
        let reply = harness.submit(FrameRequest::new(1).at(2_000_000_000));
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let blind_interior = harness.pixel(1, 40, 32);
        assert!(
            blind_interior[0] > 190 && blind_interior[1] <= 115 && blind_interior[2] < 70,
            "{tier:?}: expected slot 0 surface rendered but slot 1 backdrop blinded, got {blind_interior:?}"
        );

        // Under `screen_effects_off: true`, fallback renders exact plain client surface inside
        // the window and clean green backdrop in the margin.
        let reply = harness.submit(
            FrameRequest::new(1)
                .at(3_000_000_000)
                .a11y([false, false, true]),
        );
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let plain_interior = harness.pixel(1, 40, 32);
        let plain_margin = harness.pixel(1, 12, 32);
        assert!(
            (i32::from(plain_interior[0]) - i32::from(client_rgba[0])).abs() <= 2
                && (i32::from(plain_interior[1]) - i32::from(client_rgba[1])).abs() <= 2
                && (i32::from(plain_interior[2]) - i32::from(client_rgba[2])).abs() <= 2,
            "{tier:?}: screen_effects_off must show plain client surface, got {plain_interior:?}"
        );
        assert!(
            plain_margin[0] < 10 && plain_margin[1] > 245 && plain_margin[2] < 10,
            "{tier:?}: screen_effects_off must clear margin halo, got {plain_margin:?}"
        );

        // Clearing the theme unregisters the custom ShaderId; the daemon must fall back cleanly
        // to the plain client surface rather than dropping the window.
        harness.stage_theme("original", None, ThemeBundleTrustMode::Clear);
        let reply = harness.submit(FrameRequest::new(1).at(4_000_000_000));
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let unregistered_interior = harness.pixel(1, 40, 32);
        let unregistered_margin = harness.pixel(1, 12, 32);
        assert!(
            (i32::from(unregistered_interior[0]) - i32::from(client_rgba[0])).abs() <= 2
                && (i32::from(unregistered_interior[2]) - i32::from(client_rgba[2])).abs() <= 2,
            "{tier:?}: unregistered custom shader must fall back to plain window, got {unregistered_interior:?}"
        );
        assert!(
            unregistered_margin[1] > 245 && unregistered_margin[0] < 10,
            "{tier:?}: unregistered shader must not paint margin halo, got {unregistered_margin:?}"
        );
    }
}

/// Security regression (M2): `SurfaceWindowEffectShader::Custom(id)` must ONLY resolve active-bundle
/// shaders declared with `BundleMaterialRole::WindowEffect`. Built-in effect IDs (`Particles`,
/// `Deform`), the library effects an earlier broker asks for by name, and all other bundle roles (`ScreenPost`,
/// `LivingBackground`, `SurfaceMaterial`, `PingPongSim`) must fall back cleanly to the plain
/// un-margined client surface without hiding the window or leaking the backdrop.
#[test]
fn custom_window_effect_rejects_builtin_ids_and_non_window_effect_bundle_roles() {
    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut harness = RendererTestHarness::new(tier, &[(1, 80, 64)]);
        let client_rgba = [40u8, 100, 220, 255];
        let bg_rgba = [0.0f32, 1.0, 0.0, 1.0];
        let win_bounds = [16.0, 16.0, 48.0, 32.0];
        register_client_rect(&mut harness, 21, 601, [48, 32], client_rgba);
        let scene = desktop_scene(1, [80.0, 64.0], bg_rgba, false);
        assert_eq!(
            harness.frame(1, ScenePlaneKind::Normal, Some(&scene)),
            FrameStatus::Rendered
        );

        let mut step = 1u64;
        let assert_plain_for = |harness: &mut RendererTestHarness,
                                step: &mut u64,
                                shader_id: u64,
                                label: &str| {
            let mut placement =
                surface_placement(601, 21, win_bounds, CompositedSurfaceLayer::Window, false);
            placement.effect = Some(SurfaceWindowEffect {
                shader: SurfaceWindowEffectShader::Custom(shader_id),
                uniforms: [0.0; 16],
                progress: 1.0,
                time_ms: None,
                margin: [8.0, 8.0, 8.0, 8.0],
                unscaled_size: None,
                morph_reach: None,
                reads_backdrop: true,
                quality_cost: 1,
                frame: None,
            });
            harness.surfaces(1, ScenePlaneKind::Normal, false, vec![placement]);
            *step += 1;
            let reply = harness.submit(FrameRequest::new(1).at(*step * 1_000_000_000));
            assert!(
                matches!(
                    reply,
                    RendererMessage::FrameReady {
                        status: FrameStatus::Rendered | FrameStatus::ReusedIdle,
                        ..
                    }
                ),
                "{tier:?} {label}: {reply:?}"
            );
            let interior = harness.pixel(1, 40, 32);
            let margin = harness.pixel(1, 12, 32);
            assert!(
                (i32::from(interior[0]) - i32::from(client_rgba[0])).abs() <= 2
                    && (i32::from(interior[1]) - i32::from(client_rgba[1])).abs() <= 2
                    && (i32::from(interior[2]) - i32::from(client_rgba[2])).abs() <= 2,
                "{tier:?} {label}: window must render plain client pixels (never vanish or run wrong shader), got {interior:?}"
            );
            assert!(
                margin[0] < 10 && margin[1] > 245 && margin[2] < 10,
                "{tier:?} {label}: rejected custom shader must not paint margin halo, got {margin:?}"
            );
        };

        // 1. Built-in effect IDs must never be accepted via Custom(id).
        for builtin in [BuiltinEffect::Particles, BuiltinEffect::Deform] {
            assert_plain_for(
                &mut harness,
                &mut step,
                builtin.shader_id().0,
                builtin.name(),
            );
        }

        let mut library =
            surface_placement(601, 21, win_bounds, CompositedSurfaceLayer::Window, false);
        library.effect = Some(SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Builtin("wipe".to_owned()),
            uniforms: [0.0; 16],
            progress: 0.1,
            time_ms: None,
            margin: [8.0; 4],
            unscaled_size: None,
            morph_reach: None,
            reads_backdrop: false,
            quality_cost: 0,
            frame: None,
        });
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![library]);
        step += 1;
        harness.submit(FrameRequest::new(1).at(step * 1_000_000_000));
        assert_eq!(harness.pixel(1, 40, 44), client_rgba, "{tier:?}");

        // 2. Every non-WindowEffect bundle role must be refused even when active in the bundle.
        for (idx, role) in [
            BundleMaterialRole::ScreenPost,
            BundleMaterialRole::LivingBackground,
            BundleMaterialRole::SurfaceMaterial,
            BundleMaterialRole::PingPongSim,
        ]
        .into_iter()
        .enumerate()
        {
            let bundle = prepare_bundle_with_role(
                &format!("wrong-role-{idx}"),
                WasmTrustContext::BuiltInTheme,
                role,
            );
            let shader_id = bundle.materials[0].shader_id.0;
            harness.server.stage_prepared_theme_bundle(bundle);
            assert_plain_for(&mut harness, &mut step, shader_id, &format!("{role:?}"));
        }
    }
}

/// A shipped theme's bundle, live on `harness`, with the uniforms and id of its `material`.
fn stage_shipped(
    harness: &mut RendererTestHarness,
    theme: &str,
    material: &str,
) -> (u64, [f32; 16]) {
    let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 1,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap();
    let mut probe =
        SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
    let bundle = prepare_shipped_bundle(theme, &worker, &mut probe).unwrap();
    let uniforms = bundle
        .theme
        .bundle
        .as_ref()
        .unwrap()
        .materials
        .iter()
        .find(|declared| declared.id == material)
        .unwrap()
        .uniforms;
    let shader = bundle
        .materials
        .iter()
        .find(|prepared| prepared.id == material)
        .unwrap()
        .shader_id
        .0;
    harness.server.stage_prepared_theme_bundle(bundle);
    (shader, uniforms)
}

#[test]
fn a_shipped_window_effect_advances_progress_and_time_without_stale_idle_reuse() {
    let mut harness = RendererTestHarness::new(RenderTier::Cpu, &[(1, 64, 64)]);
    let client_rgba = [210u8, 60, 40, 255];
    let bg_rgba = [0.0f32, 0.0, 0.0, 1.0];
    let win_bounds = [8.0, 8.0, 48.0, 48.0];
    register_client_rect(&mut harness, 30, 700, [48, 48], client_rgba);

    let scene = desktop_scene(1, [64.0, 64.0], bg_rgba, false);
    let (shader, uniforms) = stage_shipped(&mut harness, "cyanotype", "cyanotype-develop");

    let mut placement =
        surface_placement(700, 30, win_bounds, CompositedSurfaceLayer::Window, false);
    placement.effect = Some(SurfaceWindowEffect {
        shader: SurfaceWindowEffectShader::Custom(shader),
        uniforms,
        progress: 0.2,
        time_ms: Some(100),
        margin: [0.0; 4],
        unscaled_size: None,
        morph_reach: None,
        reads_backdrop: false,
        quality_cost: 0,
        frame: None,
    });
    harness.surfaces(1, ScenePlaneKind::Normal, false, vec![placement.clone()]);
    assert_eq!(
        harness.frame(1, ScenePlaneKind::Normal, Some(&scene)),
        FrameStatus::Rendered
    );
    // At progress=0.2, bottom row y=48 is still hidden (black background).
    assert!(
        harness.pixel(1, 32, 48)[0] < 20,
        "bottom of wipe at progress=0.2 should still be hidden, got {:?}",
        harness.pixel(1, 32, 48)
    );

    // Advance progress to 0.9: idle frame must not be reused and bottom row becomes visible.
    placement.effect.as_mut().unwrap().progress = 0.9;
    placement.effect.as_mut().unwrap().time_ms = Some(450);
    harness.surfaces(1, ScenePlaneKind::Normal, false, vec![placement]);
    let reply = harness.submit(FrameRequest::new(1).at(2_000_000_000));
    match reply {
        RendererMessage::FrameReady {
            status,
            reused_idle_frame,
            ..
        } => {
            assert_eq!(status, FrameStatus::Rendered);
            assert!(
                !reused_idle_frame,
                "advancing window effect progress must not reuse stale idle frame"
            );
        }
        other => panic!("expected FrameReady, got {other:?}"),
    }
    let revealed = harness.pixel(1, 32, 48);
    assert!(
        revealed[0] > 160 && revealed[1] < 90,
        "bottom of wipe at progress=0.9 should show client pixels, got {revealed:?}"
    );
}

#[test]
fn protected_zones_cover_bent_popups_smooth_overshoot_and_effect_margins() {
    // 1. A bent popup whose unbent_bounds extend outside the parent window's lattice.frame.
    let lattice = SurfaceDeformLattice {
        lattice: [3, 2],
        frame: [100.0, 100.0, 200.0, 100.0],
        smooth: true,
        offsets: vec![
            [0.0, 0.0],
            [0.0, -30.0],
            [40.0, 0.0],
            [0.0, 0.0],
            [0.0, 25.0],
            [40.0, 0.0],
        ],
        shade: Vec::new(),
    };
    let mut popup = surface_placement(
        901,
        1,
        [280.0, 120.0, 80.0, 60.0],
        CompositedSurfaceLayer::Popup,
        true,
    );
    popup.deform = Some(SurfaceDeform {
        lattice_index: 0,
        unbent_bounds: [280.0, 120.0, 80.0, 60.0],
        scale: [1.0, 1.0],
        pivot: [100.0, 100.0],
        translation: [0.0, 0.0],
    });
    // 2. A window with a custom WindowEffect margin halo.
    let mut halo_win = surface_placement(
        902,
        2,
        [40.0, 40.0, 100.0, 80.0],
        CompositedSurfaceLayer::Window,
        false,
    );
    halo_win.effect = Some(SurfaceWindowEffect {
        shader: SurfaceWindowEffectShader::Custom(0x5eed_c001),
        uniforms: [0.0; 16],
        progress: 1.0,
        time_ms: None,
        margin: [12.0, 16.0, 14.0, 10.0],
        unscaled_size: None,
        morph_reach: None,
        reads_backdrop: false,
        quality_cost: 1,
        frame: None,
    });
    let fs = FrameSurfaces {
        shell_above_clients: false,
        surfaces: vec![popup, halo_win],
        deform_lattices: vec![lattice],
        revision: 1,
    };
    let zones = finish_protected_zones(
        HostProtectedZones::default(),
        Some(&fs),
        None,
        true,
        &|_| None,
    );
    assert_eq!(zones.zones.len(), 2);
    // Popup starts at x=280..360 and right-edge offset is +40 -> displaced right >= 400.
    let popup_zone = zones.zones[0].bounds;
    assert!(
        popup_zone.right() >= 400.0,
        "bent popup protected zone must cover displaced extent past lattice.frame: {popup_zone:?}"
    );
    // Halo window bounds [40, 40, 100, 80] expanded by [12, 16, 14, 10] -> [28, 24, 126, 106].
    let halo_zone = zones.zones[1].bounds;
    assert!(
        halo_zone.x <= 28.0
            && halo_zone.y <= 24.0
            && halo_zone.right() >= 154.0
            && halo_zone.bottom() >= 130.0,
        "window effect protected zone must include pass margin: {halo_zone:?}"
    );
}

/// End-to-end daemon parity test (M3): when `SetFrameSurfaces` carries a scaled window placement
/// (`bounds = 0.7x`) with `SurfaceWindowEffect::unscaled_size`, the daemon evaluates `window_size()`
/// at the unscaled logical dimensions (preventing pattern crawl vs the broker) on both CPU and
/// Vulkan, and falls back under `screen_effects_off` to plain client pixels at the exact scaled
/// destination bounds.
#[test]
fn scaled_window_effect_keeps_unscaled_pattern_and_falls_back_to_scaled_bounds() {
    let client_rgba = [180u8, 60, 40, 255];
    let bg_rgba = [0.0f32, 0.0, 0.0, 1.0];
    let scaled_bounds = [20.0f32, 16.0, 42.0, 28.0];
    let unscaled_size = [60.0f32, 40.0];

    let mut cpu_scaled_pixels: Option<Vec<[u8; 4]>> = None;

    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut harness = RendererTestHarness::new(tier, &[(1, 96, 72)]);
        register_client_rect(&mut harness, 40, 800, [60, 40], client_rgba);
        let (shader, hologram_uniforms) = stage_shipped(&mut harness, "sci-fi", "scifi-hologram");
        let scene = desktop_scene(1, [96.0, 72.0], bg_rgba, false);

        // 1. Scaled placement WITH unscaled_size: window_size() stays [60, 40].
        let mut scaled = surface_placement(
            800,
            40,
            scaled_bounds,
            CompositedSurfaceLayer::Window,
            false,
        );
        scaled.effect = Some(SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Custom(shader),
            uniforms: hologram_uniforms,
            progress: 0.65,
            time_ms: Some(200),
            margin: [0.0; 4],
            unscaled_size: Some(unscaled_size),
            morph_reach: None,
            reads_backdrop: false,
            quality_cost: 0,
            frame: None,
        });
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![scaled.clone()]);
        assert_eq!(
            harness.frame(1, ScenePlaneKind::Normal, Some(&scene)),
            FrameStatus::Rendered,
            "{tier:?}"
        );
        let with_unscaled = harness.pixels_on(1);

        // Compare Vulkan against CPU reference (exact unscaled pattern across tiers).
        if let Some(ref cpu_ref) = cpu_scaled_pixels {
            let max_diff = with_unscaled
                .iter()
                .zip(cpu_ref.iter())
                .flat_map(|(a, b)| (0..4).map(move |c| a[c].abs_diff(b[c])))
                .max()
                .unwrap_or(0);
            assert!(
                max_diff <= 2,
                "{tier:?}: scaled WindowEffect diverged from CPU reference by {max_diff}"
            );
        } else {
            cpu_scaled_pixels = Some(with_unscaled.clone());
        }

        // 2. Contrast against omitting unscaled_size (pre-scaled window_size = [42, 28]):
        // scanline band spacing visibly shifts across the window interior.
        let mut prescaled = scaled.clone();
        prescaled.effect.as_mut().unwrap().unscaled_size = None;
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![prescaled]);
        let reply = harness.submit(FrameRequest::new(1).at(2_000_000_000));
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let without_unscaled = harness.pixels_on(1);
        let diff_px = with_unscaled
            .iter()
            .zip(without_unscaled.iter())
            .filter(|(a, b)| (0..4).any(|c| a[c].abs_diff(b[c]) > 8))
            .count();
        assert!(
            diff_px >= 60,
            "{tier:?}: unscaled_size must change rendered band phase vs pre-scaled bounds (diff_px={diff_px})"
        );

        // 3. Under screen_effects_off: true, plain-window stand-in must draw at the exact
        // SCALED destination bounds [20, 16, 42, 28] (interior [20..62, 16..44]), never leaking
        // out to unscaled [20..80, 16..56].
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![scaled]);
        let reply = harness.submit(
            FrameRequest::new(1)
                .at(3_000_000_000)
                .a11y([false, false, true]),
        );
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let inside = harness.pixel(1, 40, 30);
        assert!(
            (i32::from(inside[0]) - i32::from(client_rgba[0])).abs() <= 2
                && (i32::from(inside[1]) - i32::from(client_rgba[1])).abs() <= 2
                && (i32::from(inside[2]) - i32::from(client_rgba[2])).abs() <= 2,
            "{tier:?}: scaled fallback interior must show plain client color, got {inside:?}"
        );
        let past_scaled_right = harness.pixel(1, 66, 30);
        let past_scaled_bottom = harness.pixel(1, 40, 48);
        assert!(
            past_scaled_right[0] < 10 && past_scaled_bottom[0] < 10,
            "{tier:?}: scaled fallback must stop at scaled bounds [20..62, 16..44], got right={past_scaled_right:?} bottom={past_scaled_bottom:?}"
        );
    }

    // Protected zone expansion must also scale effect margins by bounds / unscaled_size.
    let mut scaled_halo = surface_placement(
        801,
        41,
        [20.0, 20.0, 50.0, 40.0],
        CompositedSurfaceLayer::Window,
        false,
    );
    scaled_halo.effect = Some(SurfaceWindowEffect {
        shader: SurfaceWindowEffectShader::Custom(0x5eed_c001),
        uniforms: [0.0; 16],
        progress: 1.0,
        time_ms: None,
        margin: [20.0, 20.0, 20.0, 20.0],
        unscaled_size: Some([100.0, 80.0]), // 0.5x -> scaled margin = 10 px
        morph_reach: None,
        reads_backdrop: false,
        quality_cost: 1,
        frame: None,
    });
    let fs = FrameSurfaces {
        shell_above_clients: false,
        surfaces: vec![scaled_halo],
        deform_lattices: Vec::new(),
        revision: 1,
    };
    let zones = finish_protected_zones(
        HostProtectedZones::default(),
        Some(&fs),
        None,
        true,
        &|_| None,
    );
    let zone = zones.zones[0].bounds;
    assert!(
        (zone.x - 10.0).abs() <= 1e-3
            && (zone.y - 10.0).abs() <= 1e-3
            && (zone.right() - 80.0).abs() <= 1e-3
            && (zone.bottom() - 70.0).abs() <= 1e-3,
        "0.5x scaled window protected zone must expand by 0.5x margin (10px): {zone:?}"
    );
}

/// A window effect reads what stands behind its window only when its manifest says so, which is
/// what the `read_screen` permission is asked by; its own window needs no say.
#[test]
fn a_window_effect_reading_behind_its_window_must_declare_it() {
    let prepare = |fragment: &str, reads_screen: bool| {
        let wgsl = format!(
            "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return {fragment};
}}
"
        );
        let mut source = InMemoryAssetSource::new();
        source.insert("fx.wgsl", wgsl.as_bytes().to_vec());
        let mut theme = Theme::original();
        theme.name = "glassy".to_owned();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: vec![BundleMaterial {
                id: "glass".to_owned(),
                role: BundleMaterialRole::WindowEffect,
                wgsl_path: "fx.wgsl".to_owned(),
                sha256: bundle_file_sha256(wgsl.as_bytes()),
                ping_pong_id: None,
                ping_pong_format: None,
                ping_pong_scale: None,
                read_ping_pong_id: None,
                quality_cost: 1,
                kept_under_reduce_motion: false,
                uniforms: [0.0; 16],
                uses_clock: false,
                uses_pointer: false,
                uses_rain: false,
                reads_screen,
            }],
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        });
        let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
            worker_threads: 1,
            ..ShaderCompileWorkerConfig::default()
        })
        .unwrap();
        let mut probe =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        let trust = WasmTrustContext::for_repository_theme(false, None, false);
        ThemeBundleLoader::prepare(theme, trust, &source, &worker, &mut probe)
            .map(|_| ())
            .map_err(|error| format!("{error:#}"))
    };
    let own = "load_input0(v.uv * mp.input0_size.xy)";
    let behind = "load_input0(v.uv * mp.input0_size.xy) + load_input1(v.position.xy)";
    assert_eq!(prepare(own, false), Ok(()));
    assert_eq!(prepare(behind, true), Ok(()));
    let refusal = prepare(behind, false).unwrap_err();
    assert!(
        refusal.contains("samples input1 without declaring `reads_screen: true`"),
        "{refusal}"
    );
}

fn prepare_bundle_with_window_effect_flags(
    name: &str,
    trust: WasmTrustContext,
    kept_under_reduce_motion: bool,
) -> PreparedThemeBundle {
    let wgsl = custom_window_effect_wgsl();
    let mut source = InMemoryAssetSource::new();
    source.insert("window_fx.wgsl", wgsl.as_bytes().to_vec());
    let mut theme = Theme::original();
    theme.name = name.to_owned();
    theme.label = name.to_owned();
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: Vec::new(),
        materials: vec![BundleMaterial {
            id: "window-halo".to_owned(),
            role: BundleMaterialRole::WindowEffect,
            wgsl_path: "window_fx.wgsl".to_owned(),
            sha256: bundle_file_sha256(wgsl.as_bytes()),
            ping_pong_id: None,
            ping_pong_format: None,
            ping_pong_scale: None,
            read_ping_pong_id: None,
            quality_cost: 1,
            kept_under_reduce_motion,
            uniforms: [0.0; 16],
            uses_clock: false,
            uses_pointer: false,
            uses_rain: false,
            reads_screen: true,
        }],
        wasm: None,
        accent: None,
        background_image: None,
        fonts: BundleFonts::default(),
    });
    let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
        worker_threads: 1,
        ..ShaderCompileWorkerConfig::default()
    })
    .unwrap();
    let mut probe =
        SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
    ThemeBundleLoader::prepare(theme, trust, &source, &worker, &mut probe).unwrap()
}

#[test]
fn combined_explicit_deform_and_window_effect_renders_and_degrades_cleanly() {
    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut harness = RendererTestHarness::new(tier, &[(1, 96, 80)]);
        // Red-dominant client surface -> WindowEffect swaps R/B to blue-dominant and adds green
        // backdrop bleed; golden margin halo wraps outside edges.
        let client_rgba = [210u8, 60, 30, 255];
        let bg_rgba = [0.05f32, 0.70, 0.20, 1.0];
        let win_bounds = [16.0, 20.0, 64.0, 40.0];
        register_client_rect(&mut harness, 50, 950, [64, 40], client_rgba);

        let bundle = prepare_bundle_with_window_effect_flags(
            "combined-kept",
            WasmTrustContext::BuiltInTheme,
            true,
        );
        let shader_id = bundle.materials[0].shader_id;
        harness.server.stage_prepared_theme_bundle(bundle);

        let scene = desktop_scene(1, [96.0, 80.0], bg_rgba, false);
        let (lattice, deform) = pleated_deform(win_bounds);
        let mut combined =
            surface_placement(950, 50, win_bounds, CompositedSurfaceLayer::Window, false);
        combined.deform = Some(deform);
        combined.effect = Some(SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Custom(shader_id.0),
            uniforms: [0.0; 16],
            progress: 1.0,
            time_ms: Some(120),
            margin: [6.0, 6.0, 6.0, 6.0],
            unscaled_size: None,
            morph_reach: None,
            reads_backdrop: true,
            quality_cost: 1,
            frame: None,
        });
        harness.surfaces_with_lattices(
            1,
            ScenePlaneKind::Normal,
            false,
            vec![combined.clone()],
            vec![lattice.clone()],
        );

        assert_eq!(
            harness.frame(1, ScenePlaneKind::Normal, Some(&scene)),
            FrameStatus::Rendered,
            "{tier:?}"
        );

        // 1. Both deform + WindowEffect active:
        // Column 2 ridge (x=48) lifts by -10px with -0.55 highlight:
        // - Window top moves from y=20 to y=10 -> y=14 shows highlighted R/B-swapped blue!
        // - Margin top moves from y=14..20 to y=4..10 -> y=7 shows golden halo!
        let ridge_interior = harness.pixel(1, 48, 14);
        let ridge_halo = harness.pixel(1, 48, 7);
        assert!(
            ridge_interior[2] > 200 && ridge_interior[1] > 180,
            "{tier:?}: bent ridge must show highlighted R/B-swapped + backdrop-tinted pixels, got {ridge_interior:?}"
        );
        assert!(
            ridge_halo[0] > 210 && ridge_halo[1] > 170 && ridge_halo[2] < 175,
            "{tier:?}: golden margin halo must move up with bent ridge, got {ridge_halo:?}"
        );
        // Column 1 valley (x=32) dips by +12px: y=22 (above dipped margin top 26) exposes green bg,
        // while interior body y=44 shows darkened R/B-swapped blue!
        let valley_bg = harness.pixel(1, 32, 22);
        let valley_dark = harness.pixel(1, 32, 44);
        assert!(
            valley_bg[0] < 30 && valley_bg[1] > 150 && valley_bg[2] < 70,
            "{tier:?}: dipped valley must expose green backdrop above dipped margin, got {valley_bg:?}"
        );
        assert!(
            valley_dark[2] > 60 && valley_dark[2] < 130 && valley_dark[0] < 50,
            "{tier:?}: shaded valley interior must be darkened R/B-swapped blue, got {valley_dark:?}"
        );

        // 2. Reduce motion with kept_under_reduce_motion = true: Deform degrades to unbent while
        // WindowEffect stays active (unbent halo at y=17, unbent R/B-swapped interior at y=22,
        // and y=7 above unbent margin [14..20] returns to backdrop!).
        let reply = harness.submit(
            FrameRequest::new(1)
                .at(2_000_000_000)
                .a11y([false, true, false]),
        );
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let rm_above = harness.pixel(1, 48, 7);
        let rm_halo = harness.pixel(1, 48, 17);
        let rm_interior = harness.pixel(1, 32, 24);
        assert!(
            rm_above[0] < 30 && rm_above[1] > 150,
            "{tier:?}: reduce_motion must flatten bent ridge back to backdrop at y=7, got {rm_above:?}"
        );
        assert!(
            rm_halo[0] > 200 && rm_halo[1] > 160 && rm_halo[2] < 60,
            "{tier:?}: kept_under_reduce_motion=true must keep unbent WindowEffect halo at y=17, got {rm_halo:?}"
        );
        assert!(
            rm_interior[2] > 190 && rm_interior[0] < 60,
            "{tier:?}: kept_under_reduce_motion=true must keep unbent R/B-swapped interior, got {rm_interior:?}"
        );

        // 3. Clearing the theme unregisters the custom shader: degrades cleanly to Deform alone
        // (bent raw red client pixels at ridge y=14, NO golden halo at y=7)!
        harness.stage_theme("original", None, ThemeBundleTrustMode::Clear);
        let reply = harness.submit(FrameRequest::new(1).at(3_000_000_000));
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let deform_only_ridge = harness.pixel(1, 48, 14);
        let deform_only_above = harness.pixel(1, 48, 7);
        assert!(
            deform_only_ridge[0] > 210 && deform_only_ridge[2] < 180,
            "{tier:?}: unregistered WindowEffect must degrade to bent raw red Deform alone, got {deform_only_ridge:?}"
        );
        assert!(
            deform_only_above[0] < 30 && deform_only_above[1] > 150,
            "{tier:?}: unregistered WindowEffect must strip margin halo at y=7, got {deform_only_above:?}"
        );

        // 4a. Re-stage theme, then send an invalid lattice (empty offsets) + valid WindowEffect:
        // degrades cleanly to standalone unbent WindowEffect (never drops effect or hides window)!
        let bundle2 = prepare_bundle_with_window_effect_flags(
            "combined-fallback",
            WasmTrustContext::BuiltInTheme,
            false,
        );
        let shader_id2 = bundle2.materials[0].shader_id;
        harness.server.stage_prepared_theme_bundle(bundle2);
        let mut bad_lattice_surface = combined.clone();
        bad_lattice_surface.effect.as_mut().unwrap().shader =
            SurfaceWindowEffectShader::Custom(shader_id2.0);
        let mut invalid_lattice = lattice.clone();
        invalid_lattice.offsets.clear();
        harness.surfaces_with_lattices(
            1,
            ScenePlaneKind::Normal,
            false,
            vec![bad_lattice_surface.clone()],
            vec![invalid_lattice],
        );
        let reply = harness.submit(FrameRequest::new(1).at(4_000_000_000));
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let eff_only_above = harness.pixel(1, 48, 7);
        let eff_only_halo = harness.pixel(1, 48, 17);
        let eff_only_body = harness.pixel(1, 48, 36);
        assert!(
            eff_only_above[0] < 30 && eff_only_above[1] > 150,
            "{tier:?}: invalid lattice must flatten bent halo back to backdrop at y=7, got {eff_only_above:?}"
        );
        assert!(
            eff_only_halo[0] > 200 && eff_only_halo[1] > 160 && eff_only_halo[2] < 60,
            "{tier:?}: invalid lattice must degrade cleanly to standalone WindowEffect halo, got {eff_only_halo:?}"
        );
        assert!(
            eff_only_body[2] > 190 && eff_only_body[0] < 60,
            "{tier:?}: invalid lattice must keep standalone WindowEffect interior, got {eff_only_body:?}"
        );

        // 4b. Valid lattice with degenerate zero-size unbent_bounds also degrades cleanly to
        // standalone unbent WindowEffect (shifted +4 px right to verify a fresh render).
        let mut zero_bounds_surface = bad_lattice_surface;
        zero_bounds_surface.bounds[0] += 4.0;
        zero_bounds_surface.deform.as_mut().unwrap().unbent_bounds = [20.0, 20.0, 0.0, 0.0];
        harness.surfaces_with_lattices(
            1,
            ScenePlaneKind::Normal,
            false,
            vec![zero_bounds_surface],
            vec![lattice.clone()],
        );
        let reply = harness.submit(FrameRequest::new(1).at(4_500_000_000));
        assert!(
            matches!(
                reply,
                RendererMessage::FrameReady {
                    status: FrameStatus::Rendered,
                    ..
                }
            ),
            "{tier:?}: {reply:?}"
        );
        let zb_vacated = harness.pixel(1, 11, 36);
        let zb_halo = harness.pixel(1, 17, 36);
        let zb_body = harness.pixel(1, 48, 36);
        assert!(
            zb_vacated[0] < 30 && zb_vacated[1] > 150,
            "{tier:?}: shifted standalone WindowEffect must vacate old left margin, got {zb_vacated:?}"
        );
        assert!(
            zb_halo[0] > 200 && zb_halo[1] > 160 && zb_halo[2] < 60,
            "{tier:?}: zero-size unbent_bounds must degrade cleanly to standalone WindowEffect halo, got {zb_halo:?}"
        );
        assert!(
            zb_body[2] > 190 && zb_body[0] < 60,
            "{tier:?}: zero-size unbent_bounds must keep standalone WindowEffect interior, got {zb_body:?}"
        );

        // 5. shows_host_card = true ALWAYS renders plain unbent un-effected client surface!
        let mut host_card = combined;
        host_card.effect.as_mut().unwrap().shader = SurfaceWindowEffectShader::Custom(shader_id2.0);
        host_card.shows_host_card = true;
        harness.surfaces_with_lattices(
            1,
            ScenePlaneKind::Normal,
            false,
            vec![host_card],
            vec![lattice],
        );
        let reply = harness.submit(FrameRequest::new(1).at(5_000_000_000));
        assert!(matches!(
            reply,
            RendererMessage::FrameReady {
                status: FrameStatus::Rendered,
                ..
            }
        ));
        let hc_body = harness.pixel(1, 48, 36);
        let hc_margin = harness.pixel(1, 48, 17);
        assert!(
            hc_body[0].abs_diff(client_rgba[0]) <= 2
                && hc_body[1].abs_diff(client_rgba[1]) <= 2
                && hc_body[2].abs_diff(client_rgba[2]) <= 2,
            "{tier:?}: shows_host_card must render plain client pixels, got {hc_body:?}"
        );
        assert!(
            hc_margin[0] < 30 && hc_margin[1] > 150,
            "{tier:?}: shows_host_card must suppress both deform and effect halo, got {hc_margin:?}"
        );
    }
}

#[test]
fn morph_reach_reaches_window_effect_shader_and_invalidates_idle_frame() {
    let wgsl = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let src = load_input0(v.uv * mp.input0_size.xy);
    return vec4<f32>(clamp(mp.window_size.z, 0.0, 1.0), clamp(mp.window_size.w, 0.0, 1.0), src.b, 1.0);
}}
"
    );
    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut harness = RendererTestHarness::new(tier, &[(1, 64, 64)]);
        let client_rgba = [0u8, 0, 180, 255];
        let win_bounds = [8.0, 8.0, 48.0, 48.0];
        register_client_rect(&mut harness, 61, 961, [48, 48], client_rgba);

        let mut source = InMemoryAssetSource::new();
        source.insert("morph_reach.wgsl", wgsl.as_bytes().to_vec());
        let mut theme = Theme::original();
        theme.name = "morph-reach-test".to_owned();
        theme.label = "morph-reach-test".to_owned();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: vec![BundleMaterial {
                id: "morph-reach".to_owned(),
                role: BundleMaterialRole::WindowEffect,
                wgsl_path: "morph_reach.wgsl".to_owned(),
                sha256: bundle_file_sha256(wgsl.as_bytes()),
                ping_pong_id: None,
                ping_pong_format: None,
                ping_pong_scale: None,
                read_ping_pong_id: None,
                quality_cost: 1,
                kept_under_reduce_motion: false,
                uniforms: [0.0; 16],
                uses_clock: false,
                uses_pointer: false,
                uses_rain: false,
                reads_screen: false,
            }],
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        });
        let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
            worker_threads: 1,
            ..ShaderCompileWorkerConfig::default()
        })
        .unwrap();
        let mut probe =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        let bundle = ThemeBundleLoader::prepare(
            theme,
            WasmTrustContext::BuiltInTheme,
            &source,
            &worker,
            &mut probe,
        )
        .unwrap();
        let shader_id = bundle.materials[0].shader_id.0;
        harness.server.stage_prepared_theme_bundle(bundle);

        let scene = desktop_scene(1, [64.0, 64.0], [0.0, 0.0, 0.0, 1.0], false);
        let mut placement =
            surface_placement(961, 61, win_bounds, CompositedSurfaceLayer::Window, false);
        placement.effect = Some(SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Custom(shader_id),
            uniforms: [0.0; 16],
            progress: 0.5,
            time_ms: Some(100),
            margin: [0.0; 4],
            unscaled_size: None,
            morph_reach: Some([0.4, 0.8]),
            reads_backdrop: false,
            quality_cost: 1,
            frame: None,
        });
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![placement.clone()]);
        assert_eq!(
            harness.frame(1, ScenePlaneKind::Normal, Some(&scene)),
            FrameStatus::Rendered,
            "{tier:?}"
        );
        let p1 = harness.pixel(1, 32, 32);
        assert!(
            p1[0].abs_diff(102) <= 2 && p1[1].abs_diff(204) <= 2 && p1[2].abs_diff(180) <= 2,
            "{tier:?}: expected morph_reach (0.4, 0.8) -> R~102, G~204, B~180, got {p1:?}"
        );

        // Updating morph_reach alone must invalidate idle reuse and update mp.window_size.zw.
        placement.effect.as_mut().unwrap().morph_reach = Some([0.8, 0.2]);
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![placement]);
        let reply = harness.submit(FrameRequest::new(1).at(2_000_000_000));
        match reply {
            RendererMessage::FrameReady {
                status,
                reused_idle_frame,
                ..
            } => {
                assert_eq!(status, FrameStatus::Rendered, "{tier:?}");
                assert!(
                    !reused_idle_frame,
                    "{tier:?}: changing morph_reach alone must not reuse idle frame"
                );
            }
            other => panic!("{tier:?}: expected FrameReady, got {other:?}"),
        }
        let p2 = harness.pixel(1, 32, 32);
        assert!(
            p2[0].abs_diff(204) <= 2 && p2[1].abs_diff(51) <= 2 && p2[2].abs_diff(180) <= 2,
            "{tier:?}: expected updated morph_reach (0.8, 0.2) -> R~204, G~51, B~180, got {p2:?}"
        );
    }
}

#[test]
fn margined_morph_fallback_clips_to_morph_reach_without_squashing() {
    let mut client_pixels = Vec::with_capacity(40 * 32 * 4);
    for y in 0..32u32 {
        for x in 0..40u32 {
            client_pixels.extend_from_slice(&[(x * 6 + 10) as u8, (y * 7 + 10) as u8, 210, 255]);
        }
    }

    for tier in [RenderTier::Cpu, RenderTier::Vulkan] {
        let mut harness = RendererTestHarness::new(tier, &[(1, 80, 64)]);
        let memfd = shm_memfd(&client_pixels);
        let reply = harness.register_shm_buffer(
            62,
            962,
            shm_backing(SHM_ABGR8888_FOURCC, [40, 32], 40 * 4),
            &memfd,
        );
        assert!(
            matches!(reply, RendererMessage::ClientBufferStatus { ok: true, .. }),
            "{reply:?}"
        );

        let scene = desktop_scene(1, [80.0, 64.0], [0.0, 0.0, 0.0, 1.0], false);
        let mut placement = surface_placement(
            962,
            62,
            [16.0, 16.0, 40.0, 32.0],
            CompositedSurfaceLayer::Window,
            false,
        );
        // Active morph reach [0.5, 0.5] -> visible rect is [16..36, 16..32], while the margined
        // `placement.clip` extends 12px past the morph front on every side ([4..48, 4..44]).
        placement.clip = Some([4.0, 4.0, 44.0, 40.0]);
        placement.effect = Some(SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Custom(0x5eb5_0000_0000_00fe),
            uniforms: [0.0; 16],
            progress: 0.5,
            time_ms: Some(100),
            margin: [12.0; 4],
            unscaled_size: None,
            morph_reach: Some([0.5, 0.5]),
            reads_backdrop: false,
            quality_cost: 1,
            frame: None,
        });

        // 1. Unregistered shader degrades directly in `insert_surface`: expanded `placement.clip`
        //    must still be tightened to `bounds * morph_reach` without squashing.
        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![placement.clone()]);
        assert_eq!(
            harness.frame(1, ScenePlaneKind::Normal, Some(&scene)),
            FrameStatus::Rendered,
            "{tier:?} (unregistered)"
        );
        let unreg_inside = harness.pixel(1, 26, 24);
        assert!(
            unreg_inside[0].abs_diff(70) <= 2
                && unreg_inside[1].abs_diff(66) <= 2
                && unreg_inside[2].abs_diff(210) <= 2,
            "{tier:?}: unregistered fallback interior must be unsquashed texel (10, 8), got {unreg_inside:?}"
        );
        assert_eq!(
            harness.pixel(1, 42, 24)[0..3],
            [0, 0, 0],
            "{tier:?}: unregistered fallback leaked past morph_reach.x"
        );
        assert_eq!(
            harness.pixel(1, 26, 38)[0..3],
            [0, 0, 0],
            "{tier:?}: unregistered fallback leaked past morph_reach.y"
        );

        // 2. Register a valid WindowEffect shader so the server builds a MaterialPass leaf, then
        //    suppress screen effects to exercise `seeddesk-render`'s stand-in clip tightening
        //    end-to-end through the daemon.
        let wgsl = format!(
            "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    let src = load_input0(v.uv * mp.input0_size.xy);
    return vec4<f32>(src.rgb, 1.0);
}}
"
        );
        let mut source = InMemoryAssetSource::new();
        source.insert("fallback_morph.wgsl", wgsl.as_bytes().to_vec());
        let mut theme = Theme::original();
        theme.name = "fallback-morph-test".to_owned();
        theme.label = "fallback-morph-test".to_owned();
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: vec![BundleMaterial {
                id: "fallback-morph".to_owned(),
                role: BundleMaterialRole::WindowEffect,
                wgsl_path: "fallback_morph.wgsl".to_owned(),
                sha256: bundle_file_sha256(wgsl.as_bytes()),
                ping_pong_id: None,
                ping_pong_format: None,
                ping_pong_scale: None,
                read_ping_pong_id: None,
                quality_cost: 1,
                kept_under_reduce_motion: false,
                uniforms: [0.0; 16],
                uses_clock: false,
                uses_pointer: false,
                uses_rain: false,
                reads_screen: false,
            }],
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        });
        let worker = ShaderCompileWorker::new(ShaderCompileWorkerConfig {
            worker_threads: 1,
            ..ShaderCompileWorkerConfig::default()
        })
        .unwrap();
        let mut probe =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        let bundle = ThemeBundleLoader::prepare(
            theme,
            WasmTrustContext::BuiltInTheme,
            &source,
            &worker,
            &mut probe,
        )
        .unwrap();
        let shader_id = bundle.materials[0].shader_id.0;
        harness.server.stage_prepared_theme_bundle(bundle);
        placement.effect.as_mut().unwrap().shader = SurfaceWindowEffectShader::Custom(shader_id);

        harness.surfaces(1, ScenePlaneKind::Normal, false, vec![placement]);
        let reply = harness.submit(
            FrameRequest::new(1)
                .at(2_000_000_000)
                .a11y([false, false, true]),
        );
        assert!(
            matches!(
                reply,
                RendererMessage::FrameReady {
                    status: FrameStatus::Rendered,
                    ..
                }
            ),
            "{tier:?}: {reply:?}"
        );

        // Inside visible morph rect [16..36, 16..32]: (26, 24) samples unsquashed texel (10, 8).
        let inside = harness.pixel(1, 26, 24);
        assert!(
            inside[0].abs_diff(70) <= 2
                && inside[1].abs_diff(66) <= 2
                && inside[2].abs_diff(210) <= 2,
            "{tier:?}: interior pixel must be unsquashed texel (10, 8), got {inside:?}"
        );
        // Past morph reach inside the expanded margin clip [4..48, 4..44]: must be pure backdrop!
        let past_x = harness.pixel(1, 42, 24);
        let past_y = harness.pixel(1, 26, 38);
        assert_eq!(
            past_x[0..3],
            [0, 0, 0],
            "{tier:?}: pixels past morph_reach.x leaked into expanded clip: {past_x:?}"
        );
        assert_eq!(
            past_y[0..3],
            [0, 0, 0],
            "{tier:?}: pixels past morph_reach.y leaked into expanded clip: {past_y:?}"
        );
    }
}
