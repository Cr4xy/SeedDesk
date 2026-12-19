//! Retained and direct GLES witnesses for ordered shell boxes and damage.
use super::*;
use crate::desktop_protocol::{composition_identity, BoxCorner, BoxShadow, SceneBox};
use crate::generation_primitives::{builders, reference};
const OUTPUT: &str = "Virtual-1";
fn logical(x: i32, y: i32, width: i32, height: i32) -> SceneRect {
    SceneRect::from_logical(Rect {
        x,
        y,
        width,
        height,
    })
}
fn plate(x: i32, y: i32) -> ShapedBox {
    let mut value = builders::shaped_box(logical(x, y, 110, 90), [140, 30, 180, 230]);
    value.shape.corners = [BoxCorner::Radius(16 * 1024); 4];
    value.border_width = 2 * 1024;
    value.border_rgba = [30, 160, 200, 255];
    value.shadow = Some(BoxShadow {
        rgba: [0, 0, 0, 150],
        blur_radius: 8 * 1024,
        offset: [4 * 1024, 3 * 1024],
    });
    value
}
fn install(session: &mut HeadlessSession, boxes: Vec<SceneBox>) -> Result<()> {
    let before = session.runtime.wayland.desktop_snapshot();
    let mut after = before.clone();
    after.appearance.background_rgba = [40, 40, 40, 255];
    after.appearance.foreground.clear();
    after.background.clear();
    after.background_rasters.clear();
    after.background_id = composition_identity(&[], &[]);
    after.scene = vec![
        SolidSceneElement {
            rectangle: logical(120, 80, 20, 20),
            rgba: [240, 240, 240, 255],
            pointer_opaque: false,
        },
        SolidSceneElement {
            rectangle: logical(30, 30, 200, 160),
            rgba: [20, 30, 220, 255],
            pointer_opaque: false,
        },
    ];
    let pixels = Arc::<[u8]>::from([0, 90, 0, 128].repeat(16 * 16));
    after.scene_rasters = vec![RasterSceneElement {
        solid_elements_before: 1,
        rectangle: logical(100, 70, 16, 16),
        pointer_opaque: false,
        image: Arc::new(RasterImage {
            id: crate::desktop_protocol::raster_image_identity(16, 16, &pixels),
            width: 16,
            height: 16,
            pixels,
        }),
    }];
    after.scene_id = composition_identity(&after.scene, &after.scene_rasters);
    after.capture_scene = after.scene.clone();
    after.capture_scene_rasters = after.scene_rasters.clone();
    after.capture_scene_id = after.scene_id;
    after.appearance.gpu_scene.scene_boxes = boxes.clone();
    after.appearance.gpu_scene.capture_boxes = boxes;
    let after = session.runtime.prepare_gpu_migration(&before, after)?;
    session.runtime.apply_desktop_state(&after);
    Ok(())
}
fn expected(boxes: &[SceneBox]) -> Vec<u8> {
    let mut pixels = [40, 40, 40, 255].repeat(800 * 600);
    for y in 30..190 {
        for x in 30..230 {
            pixels[(y * 800 + x) * 4..][..4].copy_from_slice(&[20, 30, 220, 255]);
        }
    }
    let mut linear = reference::LinearCanvas::from_srgb(&reference::RgbaCanvas {
        pixels: &mut pixels,
        size: [800, 600],
        viewport: logical(0, 0, 800, 600),
        scale_percent: 100,
    })
    .unwrap();
    for b in boxes.iter().rev() {
        linear.draw_shaped_box(&b.value).unwrap();
    }
    let decode = |x: f64| {
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    // The declared raster is electrical premultiplied sRGB. Decode straight
    // intrinsic RGB before linear source-over; retain floats through all art.
    let a = 128. / 255.;
    let source = [0., decode(90. / 128.) * a, 0., a];
    for y in 70..86 {
        for x in 100..116 {
            let p = &mut linear.pixels[y * 800 + x];
            for (to, from) in p.iter_mut().zip(source) {
                *to = from + *to * (1. - a);
            }
        }
    }
    for y in 80..100 {
        for x in 120..140 {
            linear.pixels[y * 800 + x] = [
                decode(240. / 255.),
                decode(240. / 255.),
                decode(240. / 255.),
                1.,
            ];
        }
    }
    linear.write_srgb(&mut pixels).unwrap();
    pixels
}
fn matches(frame: &software_rendering::SoftwareFrame, boxes: &[SceneBox]) {
    let wanted = expected(boxes);
    for y in 0..240 {
        for x in 0..360 {
            let at = (y * 800 + x) * 4;
            assert!(
                frame.pixels[at..at + 4]
                    .iter()
                    .zip(&wanted[at..at + 4])
                    .all(|(a, b)| a.abs_diff(*b) <= 2),
                "ordered pixel at {x},{y}: {:?} versus {:?}",
                &frame.pixels[at..at + 4],
                &wanted[at..at + 4]
            );
        }
    }
}
#[test]
fn shell_boxes_preserve_order_damage_capture_and_direct_gles_fallback() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new(OUTPUT, 800, 600)]);
    session.enable_software_rendering();
    session.move_pointer(crate::model::Point { x: 799.0, y: 599.0 });
    let mut behind = plate(95, 65);
    behind.fill = crate::desktop_protocol::BoxFill::Solid {
        rgba: [180, 100, 20, 210],
    };
    let boxes = vec![
        SceneBox {
            solid_elements_before: 1,
            value: plate(70, 50),
            clip: Vec::new(),
        },
        SceneBox {
            solid_elements_before: 1,
            value: behind,
            clip: Vec::new(),
        },
    ];
    install(&mut session, boxes.clone()).unwrap();
    // An ordinary unchanged answer carries no art. Rebuild it exactly as
    // the broker does before exercising retained, direct and capture pixels.
    let before = session.runtime.wayland.desktop_snapshot();
    let previous = crate::desktop_protocol::ComposedOutputs::of(&before);
    let mut answer = before.for_generation();
    crate::desktop_protocol::DesktopChanges::default()
        .write_answer_into(&mut answer, &previous)
        .unwrap();
    assert!(answer.scene.is_empty() && answer.capture_scene.is_empty());
    let answer = session
        .runtime
        .prepare_gpu_migration(&before, answer)
        .unwrap();
    assert_eq!(answer.scene, before.scene);
    assert_eq!(answer.capture_scene, before.capture_scene);
    assert_eq!(answer.scene_rasters, before.scene_rasters);
    assert_eq!(answer.capture_scene_rasters, before.capture_scene_rasters);
    session.runtime.apply_desktop_state(&answer);
    for _ in 0..3 {
        matches(&session.render_output(OUTPUT), &boxes);
    }
    let mut moved = boxes.clone();
    moved[0].value.shape.rectangle = logical(210, 120, 110, 90);
    install(&mut session, moved.clone()).unwrap();
    let partial = session.render_output(OUTPUT);
    matches(&partial, &moved);
    assert_eq!(partial.buffer_age, 3);
    let token = session.submit_render_with_age(OUTPUT, Some(0));
    assert_eq!(
        partial.pixels,
        session.complete_render(token).pixels,
        "partial damage restores the old shadow and paints the new one"
    );
    for public in [false, true] {
        let (_, _, pixels) = session
            .runtime
            .test_desktop_capture_pixels(
                Rect {
                    x: 0,
                    y: 0,
                    width: 800,
                    height: 600,
                },
                public,
            )
            .unwrap();
        for y in 0..240 {
            for x in 0..360 {
                let at = (y * 800 + x) * 4;
                assert_eq!(
                    &pixels[at..at + 4],
                    &partial.pixels[at..at + 4],
                    "capture public={public} at {x},{y}"
                );
            }
        }
    }
    // A visible-only box must not enter the public capture composition.
    let before = session.runtime.wayland.desktop_snapshot();
    let mut public = before.clone();
    public.appearance.gpu_scene.capture_boxes.clear();
    let public = session
        .runtime
        .prepare_gpu_migration(&before, public)
        .unwrap();
    session.runtime.apply_desktop_state(&public);
    let (_, _, public_pixels) = session
        .runtime
        .test_desktop_capture_pixels(
            Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            true,
        )
        .unwrap();
    let wanted = expected(&[]);
    for y in 0..240 {
        for x in 0..360 {
            let at = (y * 800 + x) * 4;
            assert!(
                public_pixels[at..at + 4]
                    .iter()
                    .zip(&wanted[at..at + 4])
                    .all(|(a, b)| a.abs_diff(*b) <= 2),
                "public capture excludes visible-only boxes"
            );
        }
    }
    session
        .runtime
        .software_rendering
        .as_mut()
        .unwrap()
        .force_direct_shell = true;
    let token = session.submit_render_with_age(OUTPUT, Some(0));
    assert_eq!(
        session.complete_render(token).pixels,
        partial.pixels,
        "direct GLES paints the same composition without the retained texture"
    );
    session
        .runtime
        .software_rendering
        .as_mut()
        .unwrap()
        .force_direct_shell = false;
    let mut invalid = moved.clone();
    invalid[0].solid_elements_before = 3;
    assert!(install(&mut session, invalid).is_err());
    let mut invalid = moved.clone();
    invalid[0].solid_elements_before = 2;
    assert!(
        install(&mut session, invalid).is_err(),
        "insertion indices must be sorted"
    );
    assert!(
        install(
            &mut session,
            vec![moved[0].clone(); crate::desktop_protocol::MAX_SHAPED_BOXES + 1]
        )
        .is_err(),
        "placed boxes share the declaration's primitive limit"
    );
    matches(&session.render_output(OUTPUT), &moved);
    install(&mut session, Vec::new()).unwrap();
    matches(&session.render_output(OUTPUT), &[]);
}
