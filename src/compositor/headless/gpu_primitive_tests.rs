//! Synthetic declarations exercise real preparation and GLES without changing Original surfaces.
use super::placed_backdrop_tests::{canvas, capture, logical};
use super::*;
use crate::desktop_protocol::{
    BoxCorner, BoxFill, GpuScene, ScenePrimitive, SceneRect, WindowVisualTransform,
};
use crate::generation_primitives;
use generation_primitives::{builders, reference};
const OUTPUT: &str = "Virtual-1";
fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(780.0, 580.0));
    session
}
fn migrate_desktop(session: &mut HeadlessSession, edit: impl FnOnce(&mut DesktopState)) {
    let before = session.runtime.wayland.desktop_snapshot();
    let mut after = before.clone();
    edit(&mut after);
    let after = session
        .runtime
        .prepare_gpu_migration(&before, after)
        .unwrap();
    session.runtime.apply_desktop_state(&after);
}
fn open_solid_window(
    session: &mut HeadlessSession,
    title: &str,
    size: (i32, i32),
    rgba: [u8; 4],
) -> (super::probe::Probe, usize, u64, Rect) {
    let (mut client, window) = session.open_window(title, size);
    let id = session.window_id(title);
    let content = session.client_rectangle(id);
    client.draw_solid(session, window, rgba);
    (client, window, id, content)
}
fn adopt_window(session: &mut HeadlessSession, visual: WindowVisualTransform) -> Result<()> {
    session.adopt_gpu_scene(GpuScene {
        windows: vec![visual],
        ..GpuScene::default()
    })
}
#[track_caller]
fn compare(actual: &[u8], expected: &[u8], tolerance: u8) {
    assert_eq!(actual.len(), expected.len());
    let mismatch = actual
        .iter()
        .zip(expected)
        .enumerate()
        .find(|(_, (a, b))| a.abs_diff(**b) > tolerance);
    assert!(
        mismatch.is_none(),
        "GPU/reference pixel mismatch: {mismatch:?}"
    );
}
#[test]
fn gpu_primitives_empty_scene_preserves_original_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.render_output(OUTPUT);
    session.adopt_gpu_scene(GpuScene::default()).unwrap();
    assert_eq!(session.render_output(OUTPUT).pixels, before.pixels);
}
#[test]
fn gpu_primitives_boxes_match_cpu_reference() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.render_output(OUTPUT);
    let mut value = builders::shaped_box(logical(100, 100, 120, 80), [120, 80, 220, 255]);
    value.shape.corners = [
        BoxCorner::Radius(12 * 1024),
        BoxCorner::Cut(10 * 1024),
        BoxCorner::Scoop(10 * 1024),
        BoxCorner::Square,
    ];
    value.border_width = 2 * 1024;
    value.border_rgba = [20, 200, 120, 255];
    value.shadow = Some(crate::desktop_protocol::BoxShadow {
        rgba: [0, 80, 180, 160],
        blur_radius: 8 * 1024,
        offset: [3 * 1024, 4 * 1024],
    });
    for fill in [
        BoxFill::Solid {
            rgba: [120, 80, 220, 220],
        },
        BoxFill::Linear {
            start: [0, 0],
            end: [1024, 1024],
            colors: [[180, 20, 70, 255], [30, 100, 210, 200]],
        },
        BoxFill::Radial {
            center: [512, 512],
            radius: 600,
            colors: [[220, 180, 20, 255], [20, 60, 140, 200]],
        },
    ] {
        value.fill = fill;
        let mut expected = before.pixels.clone();
        reference::draw_shaped_box_linear(&mut canvas(&mut expected), &value).unwrap();
        session
            .adopt_gpu_scene(GpuScene {
                scene: vec![ScenePrimitive::Box(value.clone())],
                ..GpuScene::default()
            })
            .unwrap();
        compare(&session.render_output(OUTPUT).pixels, &expected, 2);
    }
}
#[test]
fn gpu_primitives_shader_failure_keeps_previous_effect_and_captures_omit_effect() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.render_output(OUTPUT);
    let source="vec4 seeddesk_effect(vec2 uv, vec4 composed) { return vec4(vec3(1.0)-composed.rgb,composed.a); }";
    let scene = GpuScene {
        effect: Some(builders::full_screen_effect(source, [0; 16])),
        ..GpuScene::default()
    };
    session.adopt_gpu_scene(scene.clone()).unwrap();
    let shown = session.render_output(OUTPUT);
    let index = (300 * 800 + 400) * 4;
    for channel in 0..3 {
        assert_eq!(
            shown.pixels[index + channel],
            255 - before.pixels[index + channel]
        );
    }
    for public in [false, true] {
        let pixels = capture(&mut session, public);
        assert_eq!(&pixels[index..index + 4], &before.pixels[index..index + 4]);
    }
    let mut rejected = scene;
    rejected.effect.as_mut().unwrap().source = "invalid shader".into();
    let old = session.runtime.wayland.desktop_appearance.clone();
    assert!(session.adopt_gpu_scene(rejected).is_err());
    assert_eq!(session.runtime.wayland.desktop_appearance, old);
    assert_eq!(session.render_output(OUTPUT).pixels, shown.pixels);
    migrate_desktop(&mut session, |after| {
        after.appearance.scene_plane = ScenePlane::Exclusive;
    });
    assert_eq!(
        &session.render_output(OUTPUT).pixels[index..index + 4],
        &before.pixels[index..index + 4]
    );
    session
        .runtime
        .execute_broker_keyboard_action(Some(KeyboardAction::DisableEffect));
    assert!(session.runtime.effects_disabled);
}
#[test]
fn gpu_primitives_window_transform_moves_client_pixels_and_withholds_input() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (client, window, id, content) =
        open_solid_window(&mut session, "Animated", (160, 120), [200, 40, 80, 255]);
    let (width, height) = client.buffer_size(window);
    let before = session.render_output(OUTPUT);
    let point = point((content.x + 40) as f64, (content.y + 40) as f64);
    assert!(session.runtime.wayland.pointer_focus_at(point).is_some());
    let mut visual = builders::window_transform(id);
    visual.translation = [200 * 1024, 0];
    adopt_window(&mut session, visual).unwrap();
    let shown = session.render_output(OUTPUT);
    assert_ne!(shown.pixels, before.pixels);
    assert_eq!(
        shown.pixel((content.x + 240) as u32, (content.y + 40) as u32),
        [200, 40, 80, 255]
    );
    assert!(session.runtime.wayland.pointer_focus_at(point).is_none());
    assert!(session.runtime.wayland.keyboard.current_focus().is_none());
    // A non-unit scale changes the displayed edge; opacity is applied to the
    // client tree before the same transform. Compare its interior and exposed
    // background with the public CPU reference, away from antialiased edges.
    let mut scaled = builders::window_transform(id);
    scaled.scale = [500, 500];
    scaled.pivot = [content.x * 1024, content.y * 1024];
    scaled.translation = [200 * 1024, 0];
    scaled.opacity = 0;
    adopt_window(&mut session, scaled.clone()).unwrap();
    let under = session.render_output(OUTPUT);
    scaled.opacity = 600;
    let mut expected = under.pixels.clone();
    reference::draw_window_transform_linear(
        &mut canvas(&mut expected),
        &[200, 40, 80, 255].repeat((width * height) as usize),
        [width as u32, height as u32],
        SceneRect::from_logical(content),
        &scaled,
    )
    .unwrap();
    adopt_window(&mut session, scaled).unwrap();
    let shown = session.render_output(OUTPUT);
    for (x, y) in [
        (content.x + 220, content.y + 20),
        (content.x + 300, content.y + 20),
    ] {
        let i = (y as usize * 800 + x as usize) * 4;
        compare(&shown.pixels[i..i + 4], &expected[i..i + 4], 2);
    }
    session.adopt_gpu_scene(GpuScene::default()).unwrap();
    assert!(session.runtime.wayland.pointer_focus_at(point).is_some());
}
/// Verifies window-effect shaders receive each pixel's frame position and progress, uncovering the
/// window top-down and leaving it whole at completion.
#[test]
fn gpu_primitives_window_effect_draws_a_window_through_its_program() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let red = [200, 40, 80, 255];
    let (_client, _window, id, content) =
        open_solid_window(&mut session, "Effected", (160, 120), red);
    let at = |dx: i32, dy: i32| ((content.x + dx) as u32, (content.y + dy) as u32);
    let before = session.render_output(OUTPUT);
    let (x, y) = at(80, 100);
    assert_eq!(before.pixel(x, y), red);
    let source = "vec4 seeddesk_window_effect(vec2 point, vec4 colour) {\n\
        if (point.y > window_progress) { return vec4(0.0); }\n\
        if (point.x < 0.25 && window_parameters[0].x > 0.5) { return vec4(0.0, colour.a, 0.0, colour.a); }\n\
        return colour;\n}";
    let scene = |progress: u16| {
        let mut visual = builders::window_transform(id);
        visual.effect = Some(crate::desktop_protocol::WindowEffect {
            program: 0,
            parameters: [1024, 0, 0, 0, 0, 0, 0, 0],
            more_parameters: [0; crate::desktop_protocol::WINDOW_EFFECT_MORE_PARAMETER_COUNT],
            progress,
            frame: [
                content.x * 1024,
                content.y * 1024,
                content.width * 1024,
                content.height * 1024,
            ],
            time_ms: 0,
            overlay: None,
        });
        GpuScene {
            windows: vec![visual],
            window_effects: vec![source.into()],
            ..GpuScene::default()
        }
    };
    session.adopt_gpu_scene(scene(500)).unwrap();
    let half = session.render_output(OUTPUT);
    let (x, y) = at(80, 20);
    assert_eq!(half.pixel(x, y), red, "the top half is uncovered");
    let (x, y) = at(10, 20);
    assert_eq!(
        half.pixel(x, y),
        [0, 255, 0, 255],
        "the program sees where in the frame it is drawing"
    );
    let (x, y) = at(80, 100);
    assert_ne!(half.pixel(x, y), red, "the bottom half is not yet drawn");
    session.adopt_gpu_scene(scene(1000)).unwrap();
    let whole = session.render_output(OUTPUT);
    let (x, y) = at(80, 100);
    assert_eq!(whole.pixel(x, y), red);
    session.adopt_gpu_scene(GpuScene::default()).unwrap();
    let after = session.render_output(OUTPUT);
    let (x, y) = at(10, 20);
    assert_eq!(after.pixel(x, y), red);
}
#[test]
fn gpu_primitives_magnification_precedes_effect_and_public_captures_omit_both() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_client, _window, id, content) =
        open_solid_window(&mut session, "Magnified", (80, 60), [200, 40, 80, 255]);
    session.move_pointer(point(400.0, 300.0));
    let mut visual = builders::window_transform(id);
    visual.opacity = 800;
    visual.scale = [500, 500];
    visual.pivot = [content.x * 1024, content.y * 1024];
    visual.translation = [(500 - content.x) * 1024, (350 - content.y) * 1024];
    let shaped = builders::shaped_box(logical(300, 200, 100, 80), [120, 80, 220, 255]);
    let blur = builders::backdrop_blur(
        crate::desktop_protocol::BoxShape {
            rectangle: logical(400, 250, 60, 40),
            corners: [BoxCorner::Square; 4],
        },
        8 * 1024,
        [80, 20, 150, 80],
    );
    let primitives = vec![ScenePrimitive::Box(shaped), ScenePrimitive::Backdrop(blur)];
    let mut scene = GpuScene {
        scene: primitives.clone(),
        capture: primitives,
        windows: vec![visual],
        ..GpuScene::default()
    };
    session.adopt_gpu_scene(scene.clone()).unwrap();
    let native = session.render_output(OUTPUT);
    scene.effect = Some(builders::full_screen_effect(
        "vec4 seeddesk_effect(vec2 uv,vec4 c){return vec4(vec3(1.0)-c.rgb,c.a);}",
        [0; 16],
    ));
    session.adopt_gpu_scene(scene).unwrap();
    migrate_desktop(&mut session, |after| {
        after.appearance.zoom_percent = Some(200);
    });
    let shown = session.render_output(OUTPUT);
    for (display, source) in [
        ((280, 180), (340, 240)),
        ((450, 230), (425, 265)),
        ((650, 430), (525, 365)),
    ] {
        let expected = native.pixel(source.0, source.1);
        let expected = [
            255 - expected[0],
            255 - expected[1],
            255 - expected[2],
            expected[3],
        ];
        compare(&shown.pixel(display.0, display.1), &expected, 2);
    }
    // Screenshots, recordings and share streams compose this same public
    // framebuffer before magnification and the output-only shader stage.
    for public in [false, true] {
        let captured = capture(&mut session, public);
        for (x, y) in [(340, 240), (425, 265), (525, 365)] {
            let i = (y * 800 + x) * 4;
            compare(&captured[i..i + 4], &native.pixels[i..i + 4], 2);
        }
    }
}

#[test]
fn unmagnified_art_stands_in_front_of_a_magnified_display_at_its_own_size() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{
        raster_image_identity, RasterImage, RasterSceneElement, ScenePlane, SolidSceneElement,
        UnmagnifiedArt, MAX_UNMAGNIFIED_SOLIDS,
    };

    let green = [20_u8, 210, 40, 255];
    let blue = [30_u8, 70, 225, 255];
    let solid =
        |x: i32, y: i32, w: i32, h: i32, rgba: [u8; 4], pointer_opaque: bool| SolidSceneElement {
            rectangle: logical(x, y, w, h),
            rgba,
            pointer_opaque,
        };
    let mut image_pixels = Vec::with_capacity(8 * 8 * 4);
    for y in 0..8_u32 {
        for x in 0..8_u32 {
            let r = (20 + (x * 97 + y * 53) % 210) as u8;
            let g = (20 + (x * 41 + y * 131) % 210) as u8;
            let b = (20 + (x * 163 + y * 29) % 210) as u8;
            image_pixels.extend_from_slice(&[r, g, b, 255]);
        }
    }
    let image = std::sync::Arc::new(RasterImage {
        id: raster_image_identity(8, 8, &image_pixels),
        width: 8,
        height: 8,
        pixels: std::sync::Arc::from(image_pixels.as_slice()),
    });
    let art_with = |color: [u8; 4], origin_x: i32| UnmagnifiedArt {
        elements: vec![solid(origin_x + 700, 500, 90, 90, color, false)],
        rasters: vec![RasterSceneElement {
            solid_elements_before: 0,
            rectangle: logical(origin_x + 720, 520, 8, 8),
            image: std::sync::Arc::clone(&image),
            pointer_opaque: false,
        }],
    };
    let declare = |session: &mut HeadlessSession, zoom: Option<u32>, art: UnmagnifiedArt| {
        migrate_desktop(session, |after| {
            after.appearance.zoom_percent = zoom;
            after.appearance.unmagnified = art;
        });
    };

    let mut session = start();
    session.move_pointer(point(100.0, 100.0));
    declare(&mut session, Some(400), art_with(green, 0));
    let shown = session.render_output(OUTPUT);
    compare(&shown.pixel(705, 505), &green, 2);
    compare(&shown.pixel(785, 585), &green, 2);
    for y in 0..8_u32 {
        for x in 0..8_u32 {
            let i = ((y * 8 + x) * 4) as usize;
            compare(&shown.pixel(720 + x, 520 + y), &image_pixels[i..i + 4], 2);
        }
    }
    for (x, y) in [(698, 545), (792, 545), (745, 498), (745, 592)] {
        let px = shown.pixel(x, y);
        assert!(
            px.iter()
                .zip(green)
                .any(|(actual, expected)| actual.abs_diff(expected) > 10),
            "pixel ({x}, {y}) outside R unexpectedly matched green: {px:?}"
        );
    }

    // Only `unmagnified` changes between two frames (green to blue).
    declare(&mut session, Some(400), art_with(blue, 0));
    let recolored = session.render_output(OUTPUT);
    compare(&recolored.pixel(705, 505), &blue, 2);
    compare(&recolored.pixel(785, 585), &blue, 2);

    // Pointer at R's middle stays behind R.
    session.move_pointer(point(745.0, 545.0));
    declare(&mut session, Some(400), art_with(green, 0));
    let under_arrow = session.render_output(OUTPUT);
    for dy in 0..16_u32 {
        for dx in 0..16_u32 {
            compare(&under_arrow.pixel(740 + dx, 540 + dy), &green, 2);
        }
    }

    // A client's oversized cursor surface cannot cover R.
    let (mut probe, window) = session.open_window("CursorOver", (760, 560));
    let pointer = probe.seat().get_pointer(&probe.handle(), ());
    session.roundtrip(&mut probe);
    let region = session.client_rectangle(session.window_id("CursorOver"));
    let inside = point(f64::from(region.x + 120), f64::from(region.y + 120));
    session.move_pointer(inside);
    session.roundtrip(&mut probe);
    let cursor_surface = probe.create_surface();
    pointer.set_cursor(
        probe.enter_serial(window).unwrap(),
        Some(&cursor_surface),
        0,
        0,
    );
    let cursor_red = [240_u8, 20, 20, 255];
    probe.paint_whole_surface(
        &cursor_surface,
        (820, 620),
        &cursor_red.repeat(820 * 620), // theme-ratchet: content - oversized client cursor fixture.
    );
    session.roundtrip(&mut probe);
    assert!(
        session
            .runtime
            .wayland
            .visible_client_cursor_surface_snapshot()
            .is_some(),
        "the program's oversized cursor surface must be active"
    );
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_appearance
            .cursor_presentation,
        crate::desktop_protocol::CursorPresentation::ClientSurface
    );
    declare(&mut session, Some(400), art_with(green, 0));
    let over_client_cursor = session.render_output(OUTPUT);
    compare(&over_client_cursor.pixel(600, 400), &cursor_red, 2);
    compare(&over_client_cursor.pixel(705, 505), &green, 2);
    compare(&over_client_cursor.pixel(785, 585), &green, 2);

    // Screen effect inverting all colours is active without signs and never reaches R.
    declare(&mut session, Some(400), UnmagnifiedArt::default());
    let before_effect = session.render_output(OUTPUT);
    let sample_before = before_effect.pixel(600, 400);
    let invert = GpuScene {
        effect: Some(builders::full_screen_effect(
            "vec4 seeddesk_effect(vec2 uv,vec4 c){return vec4(vec3(1.0)-c.rgb,c.a);}",
            [0; 16],
        )),
        ..GpuScene::default()
    };
    session.adopt_gpu_scene(invert).unwrap();
    declare(&mut session, Some(400), UnmagnifiedArt::default());
    let effect_without_signs = session.render_output(OUTPUT);
    let expected_inverted = [
        255 - sample_before[0],
        255 - sample_before[1],
        255 - sample_before[2],
        sample_before[3],
    ];
    compare(&effect_without_signs.pixel(600, 400), &expected_inverted, 2);
    declare(&mut session, Some(400), art_with(green, 0));
    let with_effect = session.render_output(OUTPUT);
    compare(&with_effect.pixel(705, 505), &green, 2);
    session.adopt_gpu_scene(GpuScene::default()).unwrap();

    for plane in [ScenePlane::Modal, ScenePlane::Exclusive] {
        migrate_desktop(&mut session, |after| {
            after.appearance.zoom_percent = Some(400);
            after.appearance.scene_plane = plane;
            after.appearance.lock_screen = false;
            after.appearance.unmagnified = art_with(green, 0);
        });
        let on_plane = session.render_output(OUTPUT);
        compare(&on_plane.pixel(705, 505), &green, 2);
    }
    migrate_desktop(&mut session, |after| {
        after.appearance.scene_plane = ScenePlane::Chrome;
        after.appearance.lock_screen = false;
        after.appearance.zoom_percent = Some(400);
        after.appearance.unmagnified = art_with(green, 0);
    });

    // Captures (both public and private) omit unmagnified art.
    for public in [false, true] {
        let captured = capture(&mut session, public);
        for y in 500..590_usize {
            for x in 700..790_usize {
                let i = (y * 800 + x) * 4;
                assert!(
                    captured[i..i + 4]
                        .iter()
                        .zip(green)
                        .any(|(actual, expected)| actual.abs_diff(expected) > 10),
                    "capture(public={public}) leaked unmagnified green at ({x}, {y})"
                );
            }
        }
    }

    // Magnification off: none of R's green appears.
    declare(&mut session, None, art_with(green, 0));
    let unzoomed = session.render_output(OUTPUT);
    for y in 500..590_u32 {
        for x in 700..790_u32 {
            let px = unzoomed.pixel(x, y);
            assert!(
                px.iter()
                    .zip(green)
                    .any(|(actual, expected)| actual.abs_diff(expected) > 10),
                "unmagnified frame drew R at ({x}, {y}): {px:?}"
            );
        }
    }

    // Validation refuses pointer-opaque solids/rasters, scaled rasters, and > 1,024 solids.
    let before = session.runtime.wayland.desktop_snapshot();
    for bad in [
        UnmagnifiedArt {
            elements: vec![solid(700, 500, 90, 90, green, true)],
            rasters: Vec::new(),
        },
        UnmagnifiedArt {
            elements: Vec::new(),
            rasters: vec![RasterSceneElement {
                solid_elements_before: 0,
                rectangle: logical(720, 520, 8, 8),
                image: std::sync::Arc::clone(&image),
                pointer_opaque: true,
            }],
        },
        UnmagnifiedArt {
            elements: Vec::new(),
            rasters: vec![RasterSceneElement {
                solid_elements_before: 0,
                rectangle: logical(720, 520, 16, 16),
                image: std::sync::Arc::clone(&image),
                pointer_opaque: false,
            }],
        },
        UnmagnifiedArt {
            elements: vec![solid(700, 500, 2, 2, green, false); MAX_UNMAGNIFIED_SOLIDS + 1],
            rasters: Vec::new(),
        },
    ] {
        let mut after = before.clone();
        after.appearance.unmagnified = bad;
        assert!(
            session
                .runtime
                .prepare_gpu_migration(&before, after)
                .is_err(),
            "prepare_gpu_migration must refuse invalid unmagnified art"
        );
    }

    // Two displays with pointer on the first: none drawn on the second, and changing
    // `unmagnified` alone makes only the first display owe a frame.
    let mut dual = HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 800, 600),
        VirtualDisplay::new("Virtual-2", 800, 600),
    ]);
    dual.enable_software_rendering();
    dual.move_pointer(point(100.0, 100.0));
    let dual_art = |color: [u8; 4]| {
        let mut first = art_with(color, 0);
        let second = art_with(color, 800);
        first.elements.extend(second.elements);
        for mut r in second.rasters {
            r.solid_elements_before = 1;
            first.rasters.push(r);
        }
        first
    };
    declare(&mut dual, Some(400), dual_art(green));
    let left_frame = dual.render_output("Virtual-1");
    let right_frame = dual.render_output("Virtual-2");
    compare(&left_frame.pixel(705, 505), &green, 2);
    for y in 500..590_u32 {
        for x in 700..790_u32 {
            let px = right_frame.pixel(x, y);
            assert!(
                px.iter()
                    .zip(green)
                    .any(|(actual, expected)| actual.abs_diff(expected) > 10),
                "unmagnified second display drew R at ({x}, {y}): {px:?}"
            );
        }
    }
    for surface in dual.runtime.virtual_outputs.values_mut() {
        surface.flip.rendered(true);
        surface.flip.flip_completed();
    }
    declare(&mut dual, Some(400), dual_art(blue));
    let owes = |session: &HeadlessSession, name: &str| {
        session
            .runtime
            .virtual_outputs
            .values()
            .find(|surface| surface.output.name() == name)
            .expect("display exists")
            .flip
            .may_render()
    };
    assert!(
        owes(&dual, "Virtual-1"),
        "the magnified display must owe a frame when unmagnified art changes"
    );
    assert!(
        !owes(&dual, "Virtual-2"),
        "the unmagnified display must not owe a frame when unmagnified art changes"
    );
}

#[test]
fn gpu_primitives_watchdog_drops_only_after_three_consecutive_overruns() {
    let source =
        builders::full_screen_effect("vec4 seeddesk_effect(vec2 uv,vec4 c){return c;}", [0; 16]);
    let mut watchdog = EffectWatchdog::default();
    assert!(watchdog.enabled(Some(&source)));
    let budget = Duration::from_millis(16);
    assert!(!watchdog.frame(budget * 2, budget));
    assert!(!watchdog.frame(budget * 2, budget));
    assert!(!watchdog.frame(budget, budget));
    assert!(!watchdog.frame(budget * 2, budget));
    assert!(!watchdog.frame(budget * 2, budget));
    assert!(watchdog.frame(budget * 2, budget));
    assert!(!watchdog.enabled(Some(&source)));
    let mut changed = source;
    changed.source.push('\n');
    assert!(watchdog.enabled(Some(&changed)));
    assert!(!watchdog.scanout_frame(budget * 2, budget));
    assert!(!watchdog.scanout_frame(budget * 2, budget));
    assert!(!watchdog.scanout_frame(budget, budget));
    assert!(!watchdog.scanout_frame(budget * 2, budget));
    assert!(!watchdog.scanout_frame(budget * 2, budget));
    assert!(watchdog.scanout_frame(budget * 2, budget));
    assert!(!watchdog.enabled(Some(&changed)));
    assert!(!watchdog.enabled(None));
    assert!(watchdog.enabled(Some(&changed)));
}

#[test]
fn gpu_primitives_backdrop_blurs_real_client_pixels_like_reference() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, window) = session.open_window("Backdrop", (320, 240));
    let id = session.window_id("Backdrop");
    let content = session.client_rectangle(id);
    let (width, height) = client.buffer_size(window);
    let mut pixels = vec![0; width as usize * height as usize * 4];
    for y in 0..height {
        for x in 0..width {
            let i = (y as usize * width as usize + x as usize) * 4;
            pixels[i..i + 4].copy_from_slice(if x % 16 < 8 {
                &[210, 35, 90, 255]
            } else {
                &[25, 150, 200, 255]
            });
        }
    }
    client.draw_rgba(&mut session, window, &pixels);
    let before = session.render_output(OUTPUT);
    let blur = builders::backdrop_blur(
        crate::desktop_protocol::BoxShape {
            rectangle: logical(content.x + 40, content.y + 40, 100, 100),
            corners: [BoxCorner::Radius(10 * 1024); 4],
        },
        8 * 1024,
        [80, 20, 150, 80],
    );
    let mut expected = before.pixels.clone();
    reference::draw_backdrop_blur_linear(&mut canvas(&mut expected), &blur).unwrap();
    session
        .adopt_gpu_scene(GpuScene {
            scene: vec![ScenePrimitive::Backdrop(blur)],
            ..GpuScene::default()
        })
        .unwrap();
    compare(&session.render_output(OUTPUT).pixels, &expected, 3);
}

#[test]
fn gpu_primitives_bad_shader_refuses_real_candidate_reload() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let pid = session.generation_process_id();
    let before = session.render_output(OUTPUT);
    let candidate = session.stage_generation(super::generations::Bundle {
        desktop: "bad-gpu-shader",
        applications: "original",
    });
    let path = session
        .directory()
        .join("config/seeddesk/gpu-scene-fixture.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let scene = GpuScene {
        effect: Some(builders::full_screen_effect("invalid shader", [0; 16])),
        ..GpuScene::default()
    };
    seeddesk_atomic_file::write(
        &path,
        serde_json::to_vec(&serde_json::json!({"scene":scene})).unwrap(),
    )
    .unwrap();
    let answer = session.activate_bundle(&candidate);
    fs::remove_file(path).unwrap();
    assert_eq!(answer["status"], "rejected", "{answer}");
    assert_eq!(session.generation_process_id(), pid);
    assert_eq!(session.render_output(OUTPUT).pixels, before.pixels);
}
