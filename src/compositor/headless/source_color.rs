//! Actual native import/retention/damage on real synchronized wl_surfaces.
use super::probe::Probe;
use super::*;
use crate::compositor::wayland_color_management::{
    committed_surface_color, set_pending_surface_color, ColorManagementState,
};
use ::wayland_client::Proxy;
use seeddesk_core::color::{SdrImageDescription, SdrPrimaries, SdrTransfer};
use smithay::reexports::wayland_protocols::wp::{
    alpha_modifier::v1::client::{
        wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1,
        wp_alpha_modifier_v1::WpAlphaModifierV1,
    },
    single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};
::wayland_client::delegate_noop!(super::probe::ProbeState: ignore WpSinglePixelBufferManagerV1);
::wayland_client::delegate_noop!(super::probe::ProbeState: ignore WpViewporter);
::wayland_client::delegate_noop!(super::probe::ProbeState: ignore WpViewport);
::wayland_client::delegate_noop!(super::probe::ProbeState: ignore WpAlphaModifierV1);
::wayland_client::delegate_noop!(super::probe::ProbeState: ignore WpAlphaModifierSurfaceV1);
// Exercise Smithay's solid-color import without extending production protocol
// publication, which belongs to the compositor startup integration.
smithay::delegate_single_pixel_buffer!(WaylandState);
smithay::delegate_alpha_modifier!(WaylandState);
const OUTPUT: &str = "Virtual-1";
const TITLE: &str = "Source color fixture";
const PIXEL: [u8; 4] = [24, 80, 170, 255]; // theme-ratchet: content - source test pixels.
fn start() -> (HeadlessSession, Probe, usize) {
    let mut session =
        HeadlessSession::start_with(HeadlessStart::single(OUTPUT, 800, 600).capture_logs());
    session.enable_software_rendering();
    session.move_pointer(point(790., 590.));
    let (mut probe, window) = session.open_window(TITLE, (320, 240));
    probe.draw_solid(&mut session, window, PIXEL);
    (session, probe, window)
}
fn server(session: &HeadlessSession) -> WlSurface {
    session
        .runtime
        .wayland
        .capture_window_snapshot(session.window_id(TITLE))
        .unwrap()
        .surface
}
fn gamma() -> Arc<crate::compositor::wayland_color_management::ImageDescriptionRecord> {
    ColorManagementState::new()
        .unwrap()
        .prepare_description(SdrImageDescription::named(
            SdrPrimaries::Srgb,
            SdrTransfer::Gamma22,
        ))
        .unwrap()
}
fn expected() -> [u8; 4] {
    let mut result = PIXEL;
    for c in 0..3 {
        let linear = (f64::from(PIXEL[c]) / 255.).powf(2.2);
        let encoded = if linear <= 0.0031308 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1. / 2.4) - 0.055
        };
        result[c] = (encoded * 255.).round() as u8;
    }
    result
}
fn close(actual: [u8; 4], expected: [u8; 4]) {
    assert!(
        (0..4).all(|c| actual[c].abs_diff(expected[c]) <= 1),
        "actual {actual:?}, expected {expected:?}; FP16+UNORM16+RGBA8 quantization bound one byte"
    );
}
#[test]
fn same_buffer_nominal_commit_repaints_retained_content_without_new_buffer_arrival() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    let id = session.window_id(TITLE);
    let content = session.client_rectangle(id);
    let before = session.window_buffer_commit(id).unwrap();
    close(
        session
            .render_output(OUTPUT)
            .pixel((content.x + 20) as u32, (content.y + 20) as u32),
        PIXEL,
    );
    let root = server(&session);
    let old = committed_surface_color(&root).revision;
    set_pending_surface_color(&root, Some(gamma()));
    assert_eq!(committed_surface_color(&root).revision, old);
    probe.window_surface(window).commit();
    session.roundtrip(&mut probe);
    assert_eq!(
        session.window_buffer_commit(id).unwrap(),
        before,
        "nominal-only commit must not invent buffer content"
    );
    assert_eq!(committed_surface_color(&root).revision, old + 1);
    let after = session.render_output(OUTPUT);
    close(
        after.pixel((content.x + 20) as u32, (content.y + 20) as u32),
        expected(),
    );
    let (width, _, capture) = session
        .runtime
        .test_desktop_capture_pixels(content, true)
        .unwrap();
    let at = ((20 * width + 20) * 4) as usize;
    close(capture[at..at + 4].try_into().unwrap(), expected());
    set_pending_surface_color(&root, None);
    probe.window_surface(window).commit();
    session.roundtrip(&mut probe);
    close(
        session
            .render_output(OUTPUT)
            .pixel((content.x + 20) as u32, (content.y + 20) as u32),
        PIXEL,
    );
}
#[test]
fn synchronized_nominal_state_becomes_visible_only_with_its_parent_commit() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    let root = probe.window_surface(window);
    let child = probe.create_surface();
    let _role = probe.subsurface(&child, &root);
    probe.paint_whole_surface(&child, (40, 40), &PIXEL.repeat(1600));
    root.commit();
    session.roundtrip(&mut probe);
    let server_root = server(&session);
    let server_child = compositor::get_children(&server_root)
        .into_iter()
        .find(|s| s.id().protocol_id() == child.id().protocol_id())
        .unwrap();
    let id = session.window_id(TITLE);
    let content = session.client_rectangle(id);
    let pixel = |frame: &super::software_rendering::SoftwareFrame| {
        frame.pixel((content.x + 10) as u32, (content.y + 10) as u32)
    };
    close(pixel(&session.render_output(OUTPUT)), PIXEL);
    let revision = committed_surface_color(&server_child).revision;
    set_pending_surface_color(&server_child, Some(gamma()));
    child.commit();
    session.roundtrip(&mut probe);
    assert_eq!(committed_surface_color(&server_child).revision, revision);
    close(pixel(&session.render_output(OUTPUT)), PIXEL);
    root.commit();
    session.roundtrip(&mut probe);
    assert_eq!(
        committed_surface_color(&server_child).revision,
        revision + 1
    );
    close(pixel(&session.render_output(OUTPUT)), expected());
}

#[test]
fn single_pixel_p3_intrinsic_alpha_uses_cached_linear_solid_and_nominal_revision() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    let _single_pixel = smithay::wayland::single_pixel_buffer::SinglePixelBufferState::new::<
        WaylandState,
    >(&session.runtime.wayland.display_handle);
    let _alpha_modifier = smithay::wayland::alpha_modifier::AlphaModifierState::new::<WaylandState>(
        &session.runtime.wayland.display_handle,
    );
    session.roundtrip(&mut probe);
    let root = probe.window_surface(window);
    let child = probe.create_surface();
    let _role = probe.subsurface(&child, &root);
    let alpha_manager: WpAlphaModifierV1 = probe.bind_global("wp_alpha_modifier_v1", 1);
    let alpha_surface = alpha_manager.get_surface(&child, &probe.handle(), ());
    let opacity = u32::MAX / 4;
    alpha_surface.set_multiplier(opacity);
    let manager: WpSinglePixelBufferManagerV1 =
        probe.bind_global("wp_single_pixel_buffer_manager_v1", 1);
    let viewporter: WpViewporter = probe.bind_global("wp_viewporter", 1);
    let viewport = viewporter.get_viewport(&child, &probe.handle(), ());
    viewport.set_destination(40, 40);
    let initial = manager.create_u32_rgba_buffer(0, 0, 0, 0, &probe.handle(), ());
    child.attach(Some(&initial), 0, 0);
    child.commit();
    root.commit();
    session.roundtrip(&mut probe);
    let server_child = compositor::get_children(&server(&session))
        .into_iter()
        .find(|s| s.id().protocol_id() == child.id().protocol_id())
        .unwrap();
    let record = ColorManagementState::new()
        .unwrap()
        .prepare_description(SdrImageDescription::named(
            SdrPrimaries::DisplayP3,
            SdrTransfer::CompoundPower24,
        ))
        .unwrap();
    let region = session.client_rectangle(session.window_id(TITLE));
    let decode = |e: f64| {
        if e <= 0.04045 {
            e / 12.92
        } else {
            ((e + 0.055) / 1.055).powf(2.4)
        }
    };
    let encode = |v: f64| {
        if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        }
    };
    for alpha_byte in [0, 1, 128] {
        let alpha = u32::MAX / 255 * alpha_byte;
        let red = alpha / 2;
        let buffer = manager.create_u32_rgba_buffer(red, 0, 0, alpha, &probe.handle(), ());
        set_pending_surface_color(&server_child, Some(record.clone()));
        child.attach(Some(&buffer), 0, 0);
        child.damage_buffer(0, 0, 1, 1);
        child.commit();
        root.commit();
        session.roundtrip(&mut probe);
        for (description, matrix_column) in [
            (Some(record.clone()), [1.224745, -0.042058, -0.019642]),
            (None, [1., 0., 0.]),
        ] {
            set_pending_surface_color(&server_child, description);
            child.commit();
            root.commit();
            session.roundtrip(&mut probe);
            let a =
                f64::from(alpha) / f64::from(u32::MAX) * f64::from(opacity) / f64::from(u32::MAX);
            let source = if alpha == 0 {
                0.
            } else {
                decode(f64::from(red) / f64::from(alpha))
            };
            let mut expected = [0, 0, 0, 255]; // theme-ratchet: content - pixel oracle.
            for c in 0..3 {
                let linear =
                    matrix_column[c] * source * a + decode(f64::from(PIXEL[c]) / 255.) * (1. - a);
                expected[c] = (encode(linear) * 255.).round() as u8;
            }
            // A second assembly exercises the retained decoded-solid cache.
            for _ in 0..2 {
                close(
                    session
                        .render_output(OUTPUT)
                        .pixel((region.x + 10) as u32, (region.y + 10) as u32),
                    expected,
                );
            }
        }
    }
}
#[test]
fn canonical_capture_ignores_physical_adjustment_and_legacy_effect_after_source_decode() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    let root = server(&session);
    set_pending_surface_color(&root, Some(gamma()));
    probe.window_surface(window).commit();
    session.roundtrip(&mut probe);
    let before = session.runtime.wayland.desktop_snapshot();
    let mut after = before.clone();
    after.appearance.output_colors = vec![crate::desktop_protocol::OutputColorDeclaration {
        target: session.displays()[0].physical_target().unwrap(),
        encoding: SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24),
        linear_adjustment: seeddesk_core::color::ColorMatrix::from_linear([
            [0.5, 0., 0.],
            [0., 0.5, 0.],
            [0., 0., 0.5],
        ])
        .unwrap(),
        calibration: None,
        profile: None,
    }];
    after.appearance.gpu_scene.effect =
        Some(crate::generation_primitives::builders::full_screen_effect(
            "vec4 seeddesk_effect(vec2 uv, vec4 color) { return vec4(color.bgr*0.5,color.a); }",
            [0; crate::desktop_protocol::EFFECT_PARAMETER_COUNT],
        ));
    let after = session
        .runtime
        .prepare_gpu_migration(&before, after)
        .unwrap();
    session.runtime.apply_desktop_state(&after);
    let id = session.window_id(TITLE);
    let content = session.client_rectangle(id);
    let physical = session.render_output(OUTPUT);
    assert_ne!(
        physical.pixel((content.x + 20) as u32, (content.y + 20) as u32),
        expected()
    );
    let (width, _, capture) = session
        .runtime
        .test_desktop_capture_pixels(content, true)
        .unwrap();
    let at = ((20 * width + 20) * 4) as usize;
    close(capture[at..at + 4].try_into().unwrap(), expected());
    let (width, _, capture) = session.runtime.window_capture_pixels(id, content).unwrap();
    let at = ((20 * width + 20) * 4) as usize;
    close(capture[at..at + 4].try_into().unwrap(), expected());
}

#[test]
fn capture_admission_failure_preserves_live_scene_and_recovers_after_release() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _probe, _) = start();
    let region = session.client_rectangle(session.window_id(TITLE));
    let accepted = session.render_output(OUTPUT);
    let budget = rendering::managed::process_budget();
    let limit = budget.limit_additional(1);
    let reservation = budget.charge(1).unwrap();
    assert!(session
        .runtime
        .test_desktop_capture_pixels(region, true)
        .is_err());
    // The native scene remains accepted; capture has no output-adoption side effect.
    assert_eq!(
        session.completed_render(OUTPUT).unwrap().sequence,
        accepted.identity.sequence
    );
    drop(reservation);
    drop(limit);
    let frame = session.render_output(OUTPUT);
    close(
        frame.pixel((region.x + 20) as u32, (region.y + 20) as u32),
        PIXEL,
    );
    let (width, _, pixels) = session
        .runtime
        .test_desktop_capture_pixels(region, true)
        .unwrap();
    let at = ((20 * width + 20) * 4) as usize;
    close(pixels[at..at + 4].try_into().unwrap(), PIXEL);
}

#[test]
fn accepted_source_revision_never_reuses_old_pixels_on_capacity_denial() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    session.render_output(OUTPUT);
    let root = server(&session);
    let budget = rendering::managed::process_budget();
    let limit = budget.limit_additional(1);
    let reservation = budget.charge(1).unwrap();
    set_pending_surface_color(&root, Some(gamma()));
    probe.window_surface(window).commit();
    session.roundtrip(&mut probe);
    assert!(session.try_submit_render(OUTPUT, None).is_err());
    drop(reservation);
    drop(limit);
    let region = session.client_rectangle(session.window_id(TITLE));
    close(
        session
            .render_output(OUTPUT)
            .pixel((region.x + 20) as u32, (region.y + 20) as u32),
        expected(),
    );
}

#[test]
fn closing_surface_releases_cached_decoded_payload_on_next_composition() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    let (width, height) = probe.buffer_size(window);
    session.render_output(OUTPUT);
    let before = rendering::managed::retained_payload();
    probe.close_window(&mut session, window);
    session.render_output(OUTPUT);
    let after = rendering::managed::retained_payload();
    assert!(
        after + (width * height * 8) as usize <= before,
        "closing a surface must release its decoded cache: {before} -> {after}"
    );
}

#[test]
fn removing_subsurface_picture_releases_cached_decoded_payload_on_next_composition() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    let root = probe.window_surface(window);
    let child = probe.create_surface();
    let role = probe.subsurface(&child, &root);
    role.set_desync();
    let (width, height) = (120, 100);
    probe.paint_whole_surface(
        &child,
        (width, height),
        &PIXEL.repeat((width * height) as usize),
    );
    session.roundtrip(&mut probe);
    session.render_output(OUTPUT);
    let before = rendering::managed::retained_payload();

    child.attach(None, 0, 0);
    child.commit();
    session.roundtrip(&mut probe);
    let server_child = compositor::get_children(&server(&session))
        .into_iter()
        .find(|surface| surface.id().protocol_id() == child.id().protocol_id())
        .expect("subsurface stays alive after removing its picture");
    assert!(server_child.is_alive());

    session.render_output(OUTPUT);
    let after = rendering::managed::retained_payload();
    assert!(
        after + (width * height * 8) as usize <= before,
        "removing a subsurface's picture must release its decoded cache while the surface stays alive: {before} -> {after}"
    );
    drop(role);
}

/// A solid brighter than its alpha, reaching a display drawn in linear light
/// past the checks that refuse it, is drawn capped to its alpha: the frame is
/// rendered and the desktop goes on.
#[test]
fn an_over_bright_solid_is_drawn_capped_where_shell_colours_are_managed() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _probe, _window) = start();
    let before = session.runtime.wayland.desktop_snapshot();
    let mut after = before.clone();
    let solid = |rgba| crate::desktop_protocol::SolidSceneElement {
        rectangle: crate::desktop_protocol::SceneRect::from_logical(Rect {
            x: 600,
            y: 400,
            width: 100,
            height: 100,
        }),
        rgba,
        pointer_opaque: false,
    };
    after.scene = vec![
        solid([255, 200, 40, 128]), // theme-ratchet: content - over-bright test colour.
        solid([0, 0, 0, 255]),      // theme-ratchet: content - black beneath it.
    ];
    after.scene_rasters.clear();
    after.scene_id = crate::desktop_protocol::composition_identity(&after.scene, &[]);
    after.appearance.gpu_scene = Default::default();
    assert!(
        session
            .runtime
            .prepare_gpu_migration(&before, after.clone())
            .is_err(),
        "an answer carrying it is refused"
    );
    session.runtime.apply_desktop_state(&after);
    let alpha = 128.0_f64 / 255.0;
    let decode = |encoded: f64| {
        if encoded <= 0.04045 {
            encoded / 12.92
        } else {
            ((encoded + 0.055) / 1.055).powf(2.4)
        }
    };
    let mut expected = [0, 0, 0, 255]; // theme-ratchet: content - pixel oracle.
    for (channel, capped) in [128.0, 128.0, 40.0].into_iter().enumerate() {
        let linear = decode(capped / 128.0) * alpha;
        let encoded = if linear <= 0.003_130_8 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        expected[channel] = (encoded * 255.0).round() as u8;
    }
    close(session.render_output(OUTPUT).pixel(650, 450), expected);
}

#[test]
fn signed_p3_client_through_blur_and_linear_tint_matches_independent_reference() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    probe.draw_solid(
        &mut session,
        window,
        [255, 0, 0, 255], // theme-ratchet: content - P3 source.
    );
    let root = server(&session);
    let record = ColorManagementState::new()
        .unwrap()
        .prepare_description(SdrImageDescription::named(
            SdrPrimaries::DisplayP3,
            SdrTransfer::CompoundPower24,
        ))
        .unwrap();
    set_pending_surface_color(&root, Some(record));
    probe.window_surface(window).commit();
    session.roundtrip(&mut probe);
    let region = session.client_rectangle(session.window_id(TITLE));
    let before = session.runtime.wayland.desktop_snapshot();
    let mut after = before.clone();
    let blur = crate::generation_primitives::builders::backdrop_blur(
        crate::desktop_protocol::BoxShape {
            rectangle: crate::desktop_protocol::SceneRect::from_logical(Rect {
                x: region.x + 40,
                y: region.y + 40,
                width: 100,
                height: 100,
            }),
            corners: [crate::desktop_protocol::BoxCorner::Radius(0); 4],
        },
        4 * 1024,
        [128, 128, 128, 128], // theme-ratchet: content - translucent test tint.
    );
    after.appearance.gpu_scene.scene = vec![crate::desktop_protocol::ScenePrimitive::Backdrop(
        blur.clone(),
    )];
    let after = session
        .runtime
        .prepare_gpu_migration(&before, after)
        .unwrap();
    session.runtime.apply_desktop_state(&after);
    // Independent P3->sRGB/D65 matrix column, then linear source-over of the
    // declared sRGB tint. The result is in gamut; no destination clipping masks
    // a lost negative/above-one blur sample. FP16+UNORM16+RGBA8 bound one byte.
    let tint = ((128.0_f64 / 255.0 + 0.055) / 1.055).powf(2.4);
    let a = 128.0 / 255.0;
    let p3 = [1.224745_f64, -0.042058, -0.019642];
    let mut expected = [0, 0, 0, 255]; // theme-ratchet: content - pixel oracle.
    for c in 0..3 {
        let value = tint * a + p3[c] * (1.0 - a);
        expected[c] = ((1.055 * value.powf(1.0 / 2.4) - 0.055) * 255.0).round() as u8;
    }
    for retained in [false, true] {
        if retained {
            let before = session.runtime.wayland.desktop_snapshot();
            let mut after = before.clone();
            after.appearance.gpu_scene.scene.clear();
            after.appearance.gpu_scene.scene_backdrops =
                vec![crate::desktop_protocol::SceneBackdrop {
                    solid_elements_before: 0,
                    value: blur.clone(),
                    clip: Vec::new(),
                }];
            let after = session
                .runtime
                .prepare_gpu_migration(&before, after)
                .unwrap();
            session.runtime.apply_desktop_state(&after);
        }
        for _ in 0..2 {
            close(
                session
                    .render_output(OUTPUT)
                    .pixel((region.x + 80) as u32, (region.y + 80) as u32),
                expected,
            );
        }
    }
}

#[test]
fn source_revision_retires_pending_domain_proof_before_capable_redraw() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    let pending = session.submit_render(OUTPUT);
    let root = server(&session);
    set_pending_surface_color(&root, Some(gamma()));
    probe.window_surface(window).commit();
    session.roundtrip(&mut probe);
    // The parent dispatch hook calls this after observing the actual commit;
    // repeat it explicitly here so this leaf tests the native API independently
    // of global publication, which remains the parent's integration task.
    let revision = session.runtime.wayland.state_revision;
    let target = session.displays()[0].physical_target();
    session.runtime.invalidate_source_color_content();
    assert_eq!(session.runtime.wayland.state_revision, revision + 1);
    assert_eq!(session.displays()[0].physical_target(), target);
    assert!(session.try_complete_render(pending).is_err());
    let region = session.client_rectangle(session.window_id(TITLE));
    close(
        session
            .render_output(OUTPUT)
            .pixel((region.x + 20) as u32, (region.y + 20) as u32),
        expected(),
    );
}

#[test]
fn client_cursor_nominal_color_uses_intrinsic_alpha_and_hidden_capture_omits_it() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    let pointer = probe.seat().get_pointer(&probe.handle(), ());
    session.roundtrip(&mut probe);
    let region = session.client_rectangle(session.window_id(TITLE));
    session.move_pointer(crate::model::Point {
        x: f64::from(region.x + 40),
        y: f64::from(region.y + 40),
    });
    session.roundtrip(&mut probe);
    let surface = probe.create_surface();
    pointer.set_cursor(probe.enter_serial(window).unwrap(), Some(&surface), 0, 0);
    let cursor_pixels = [64, 0, 0, 128].repeat(400); // theme-ratchet: content - client cursor source.
    probe.paint_whole_surface(&surface, (20, 20), &cursor_pixels);
    session.roundtrip(&mut probe);
    let cursor = session
        .runtime
        .wayland
        .visible_client_cursor_surface_snapshot()
        .expect("the real client cursor is selected");
    let record = ColorManagementState::new()
        .unwrap()
        .prepare_description(SdrImageDescription::named(
            SdrPrimaries::DisplayP3,
            SdrTransfer::CompoundPower24,
        ))
        .unwrap();
    set_pending_surface_color(&cursor.surface, Some(record));
    surface.commit();
    session.roundtrip(&mut probe);
    let decode = |e: f64| {
        if e <= 0.04045 {
            e / 12.92
        } else {
            ((e + 0.055) / 1.055).powf(2.4)
        }
    };
    let a = 128. / 255.;
    let red = decode(0.5) * a;
    let mut expected = [0, 0, 0, 255]; // theme-ratchet: content - pixel oracle.
    for (c, column) in [1.224745, -0.042058, -0.019642].into_iter().enumerate() {
        let v = column * red + decode(f64::from(PIXEL[c]) / 255.) * (1. - a);
        let encoded = if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        };
        expected[c] = (encoded * 255.).round() as u8;
    }
    close(
        session
            .render_output(OUTPUT)
            .pixel((region.x + 45) as u32, (region.y + 45) as u32),
        expected,
    );
    let (width, _, pixels) = session
        .runtime
        .test_desktop_capture_pixels(region, true)
        .unwrap();
    let offset = ((45 * width + 45) * 4) as usize;
    close(pixels[offset..offset + 4].try_into().unwrap(), PIXEL);
}

#[test]
fn real_worker_idle_off_on_restores_color_without_nested_generation_exchange() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::single(OUTPUT, 800, 600)
            .power_services()
            .capture_logs(),
    );
    session.enable_software_rendering();
    let capabilities = session.displays()[0]
        .physical
        .as_ref()
        .unwrap()
        .capabilities
        .clone();
    session.set_physical_display_facts(
        0,
        crate::desktop_protocol::DisplayMonitorIdentity::Edid {
            fingerprint: format!("{:064x}", 1),
            manufacturer: "TST".into(),
            product_code: 1,
            serial_number: Some(1),
        },
        capabilities,
    );
    session.runtime.update_desktop_environment();
    if session.runtime.wayland.desktop_persistent_state.is_null() {
        session.runtime.wayland.desktop_persistent_state = serde_json::json!({"hidden_bars": []});
    }
    let preferences = &mut session.runtime.wayland.desktop_persistent_state;
    preferences["display_color"] = serde_json::json!({"mode": "manual", "kelvin": 4000});
    preferences["power"] = serde_json::json!({"blank_battery_seconds": 10, "off_battery_seconds": 20, "blank_ac_seconds": 10, "off_ac_seconds": 20});
    preferences["lock_after_seconds"] = serde_json::json!(0);
    session.runtime.desktop_store.contents.generation = preferences.clone();
    session.runtime.reconcile_active_desktop_state().unwrap();
    session.await_desktop_answers();
    let worker = session.generation_process_id();
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_appearance
            .output_colors
            .len(),
        1
    );
    let declaration = session.runtime.wayland.desktop_appearance.output_colors[0].clone();
    let identity = declaration.pipeline_identity();
    session.tap(keys::LEFT_SHIFT);
    session.advance_through_wakes(Duration::from_secs(10));
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        crate::desktop_protocol::DisplayPower::Blank
    );
    let pending = session.submit_render(OUTPUT);
    session.advance_through_wakes(Duration::from_secs(10));
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        crate::desktop_protocol::DisplayPower::Off
    );
    assert!(session.try_complete_render(pending).is_err());
    session.key(keys::A, true);
    session.await_desktop_answers();
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        crate::desktop_protocol::DisplayPower::On,
        "wake failed: {}",
        session.captured_logs()
    );
    assert_eq!(session.generation_process_id(), worker);
    assert_eq!(session.generation_failure(), None);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.output_colors[0].pipeline_identity(),
        identity
    );
    let frame = session.render_output(OUTPUT);
    assert_eq!(frame.buffer_age, 0);
    let e = 13.0_f64 / 255.0; // real worker's opaque lock curtain declaration
    let linear = ((e + 0.055) / 1.055).powf(2.4);
    let adjusted = declaration.apply_linear_rgb([linear; 3]).unwrap();
    close(
        frame.pixel(5, 5),
        [
            (adjusted[0] * 255.).round() as u8,
            (adjusted[1] * 255.).round() as u8,
            (adjusted[2] * 255.).round() as u8,
            255,
        ],
    );
    let observation = session.displays()[0].output_color.clone().unwrap();
    assert_eq!(observation.presented, Some(identity));
    assert_eq!(observation.unavailable, None);
    session.key(keys::A, false);
}

/// The real Print request crosses the worker/broker admission boundary. The
/// next key release and service event must see the accepted opaque state.
#[test]
fn rejected_print_rolls_back_policy_before_service_events_and_later_capture() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, window) = start();
    let generation = session.generation_process_id();
    let id = session.window_id(TITLE);
    let region = session.client_rectangle(id);
    let accepted = session.render_output(OUTPUT);
    let budget = rendering::managed::process_budget();
    let limit = budget.limit_additional(1);
    let reservation = budget.charge(1).unwrap();
    session.tap(99);
    assert!(
        session.runtime.wayland.desktop_error.is_none(),
        "{:?}",
        session.runtime.wayland.desktop_error
    );
    assert!(session.runtime.held_desktop.is_none());
    assert!(session
        .runtime
        .wayland
        .desktop_appearance
        .held_desktop_frame
        .is_none());
    assert!(
        !session.logged("held_desktop_frame_failed").is_empty(),
        "Print must reach real capture admission: {:?}",
        session.logged("desktop_resource_admission_refused")
    );
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::OperationalNotice {
            summary: "Fixture service event".to_owned(),
            body: "The service is responding.".to_owned(),
        });
    session.settle();
    session.roundtrip(&mut probe);
    assert_eq!(session.generation_process_id(), generation);
    assert!(session.runtime.wayland.desktop_error.is_none());
    assert_eq!(session.window_id(TITLE), id);
    assert!(session.broker_running());
    assert_eq!(
        session.completed_render(OUTPUT).unwrap().sequence,
        accepted.identity.sequence
    );
    drop(reservation);
    drop(limit);
    probe.draw_solid(&mut session, window, PIXEL);
    close(
        session
            .render_output(OUTPUT)
            .pixel((region.x + 20) as u32, (region.y + 20) as u32),
        PIXEL,
    );
    session.tap(99);
    assert!(
        session.runtime.held_desktop.is_some(),
        "a later Print must succeed"
    );
    assert!(session
        .runtime
        .wayland
        .desktop_appearance
        .held_desktop_frame
        .is_some());
    session.tap(1);
    assert!(session.runtime.held_desktop.is_none());
    assert_eq!(session.generation_process_id(), generation);
    assert!(session.runtime.wayland.desktop_error.is_none());
}

#[test]
fn rejected_event_resource_admission_preserves_policy_and_serves_later_events() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, _) = start();
    let generation = session.generation_process_id();
    session.render_output(OUTPUT);
    let accepted = session.generation_state()["notifications"].clone();
    let budget = rendering::managed::process_budget();
    let limit = budget.limit_additional(1);
    let reservation = budget.charge(1).unwrap();
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::OperationalNotice {
            summary: "Rejected event fixture".to_owned(),
            body: "This proposal must not be retained.".to_owned(),
        });
    session.settle();
    assert!(session.runtime.wayland.desktop_error.is_none());
    assert!(
        !session
            .logged("desktop_resource_admission_refused")
            .is_empty(),
        "the event must reach resource admission"
    );
    assert_eq!(session.generation_state()["notifications"], accepted);
    drop(reservation);
    drop(limit);
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::OperationalNotice {
            summary: "Accepted event fixture".to_owned(),
            body: "Capacity is available again.".to_owned(),
        });
    session.settle();
    assert_ne!(session.generation_state()["notifications"], accepted);
    session.roundtrip(&mut probe);
    assert_eq!(session.generation_process_id(), generation);
    assert!(session.runtime.wayland.desktop_error.is_none());
}
