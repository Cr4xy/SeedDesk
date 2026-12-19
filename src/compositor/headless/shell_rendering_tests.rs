//! Full/shell-input's portable pixels through the production GLES path.
//! These controls do not replace device scanout, physical input, autonomous
//! clocks, or the VM's historical partial retained-texture seam regression.

use super::software_rendering::SoftwareFrame;
use super::*;

const OUTPUTS: [&str; 2] = ["Virtual-1", "Virtual-2"];
const OUTLINE: [u8; 4] = [116, 178, 102, 255];
// The toolbar and the Menu sprout use green too. All tested selections and
// their old positions lie above this line, clear of either control.
const SELECTION_BOTTOM: u32 = 480;

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new(OUTPUTS[0], 1280, 800),
        VirtualDisplay::new(OUTPUTS[1], 1024, 768),
    ]);
    session.enable_software_rendering();
    session
}

#[track_caller]
fn render(session: &mut HeadlessSession, output: &str) -> SoftwareFrame {
    let clock = session.clock.elapsed();
    let token = session.submit_render(output);
    let frame = session.complete_render(token);
    assert_eq!(session.clock.elapsed(), clock);
    assert_eq!(frame.identity.output, output);
    assert!(!frame.identity.generation_motion_pending);
    assert_eq!(session.completed_render(output), Some(&frame.identity));
    frame
}

fn changed_pixels(before: &SoftwareFrame, after: &SoftwareFrame) -> usize {
    assert_eq!(before.identity.rectangle, after.identity.rectangle);
    before
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(after.pixels.as_chunks::<4>().0)
        .filter(|(before, after)| before != after)
        .count()
}

/// Read the shape from actual pixels, independently of the generation's
/// declared scene and the region it eventually asks the broker to copy.
fn outline_box(frames: &[SoftwareFrame]) -> Option<Rect> {
    let mut bounds: Option<(i32, i32, i32, i32)> = None;
    for frame in frames {
        assert_eq!(frame.identity.scale_percent, 100);
        assert_eq!(frame.identity.orientation, DisplayOrientation::Landscape);
        for y in 0..SELECTION_BOTTOM {
            for x in 0..frame.identity.width {
                if frame.pixel(x, y) != OUTLINE {
                    continue;
                }
                let x = frame.identity.rectangle.x + x as i32;
                let y = frame.identity.rectangle.y + y as i32;
                bounds = Some(match bounds {
                    None => (x, y, x, y),
                    Some((left, top, right, bottom)) => {
                        (left.min(x), top.min(y), right.max(x), bottom.max(y))
                    }
                });
            }
        }
    }
    bounds.map(|(x, y, right, bottom)| Rect {
        x,
        y,
        width: right - x + 1,
        height: bottom - y + 1,
    })
}

fn outline_matches(frames: &[SoftwareFrame], selection: Rect) -> bool {
    if outline_box(frames) != Some(selection) {
        return false;
    }
    frames.iter().all(|frame| {
        (0..SELECTION_BOTTOM).all(|y| {
            (0..frame.identity.width).all(|x| {
                let desktop_x = frame.identity.rectangle.x + x as i32;
                let desktop_y = frame.identity.rectangle.y + y as i32;
                let inside = desktop_x >= selection.x
                    && desktop_x < selection.right()
                    && desktop_y >= selection.y
                    && desktop_y < selection.bottom();
                let edge = inside
                    && (desktop_x < selection.x + 2
                        || desktop_x >= selection.right() - 2
                        || desktop_y < selection.y + 2
                        || desktop_y >= selection.bottom() - 2);
                (frame.pixel(x, y) == OUTLINE) == edge
            })
        })
    })
}

fn frame_outline_box(frame: &SoftwareFrame) -> Option<Rect> {
    outline_box(std::slice::from_ref(frame))
}

fn frame_outline_matches(frame: &SoftwareFrame, selection: Rect) -> bool {
    outline_matches(std::slice::from_ref(frame), selection)
}

#[track_caller]
fn assert_no_held_desktop(session: &HeadlessSession) {
    assert!(session.runtime.held_desktop.is_none());
    assert!(session.runtime.retired_held_desktop.is_none());
}

fn paint_pattern(
    session: &mut HeadlessSession,
    client: &mut super::probe::Probe,
    window: usize,
    output: usize,
) {
    let (width, height) = client.buffer_size(window);
    let pixels = (0..height)
        .flat_map(|y| (0..width).flat_map(move |x| pattern(output, x, y)))
        .collect::<Vec<_>>();
    client.draw_rgba(session, window, &pixels);
}

#[test]
fn held_cursor_damage_restores_both_outputs_and_rejects_a_falsified_target_age() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let anchor = point(96.0, 96.0);
    session.move_pointer(anchor);
    session.tap(99);
    let clock = session.clock.elapsed();
    // Fill all three actual target buffers before measuring retained damage.
    let mut baseline = Vec::new();
    for _ in 0..3 {
        baseline = OUTPUTS.map(|output| render(&mut session, output)).into();
        assert!(baseline.iter().all(|frame| frame.buffer_age == 0));
    }
    let mut previous = baseline[0].clone();
    for position in [
        point(1100.0, 96.0),
        point(1100.0, 400.0),
        point(96.0, 400.0),
    ] {
        session.move_pointer(position);
        let frame = render(&mut session, OUTPUTS[0]);
        assert_eq!(frame.buffer_age, 3);
        let changed = changed_pixels(&previous, &frame);
        assert!(
            changed > 0 && changed < 4096,
            "cursor damage changed {changed} pixels"
        );
        assert_eq!(render(&mut session, OUTPUTS[1]).pixels, baseline[1].pixels);
        previous = frame;
    }
    session.move_pointer(anchor);
    // The target still contains the first tour corner. Lying about its age
    // omits that corner's erasure even though the latest cursor move is drawn.
    let token = session.submit_render_with_age(OUTPUTS[0], Some(1));
    let broken = session.complete_render(token);
    assert_eq!(broken.buffer_age, 3);
    assert_ne!(
        broken.pixels, baseline[0].pixels,
        "the damage-history fault was invisible"
    );
    let restored = render(&mut session, OUTPUTS[0]);
    assert_eq!(restored.pixels, baseline[0].pixels);
    assert_eq!(render(&mut session, OUTPUTS[1]).pixels, baseline[1].pixels);
    assert_eq!(session.clock.elapsed(), clock);
    session.tap(keys::ESCAPE);
    assert_no_held_desktop(&session);
}

#[test]
fn five_retained_drag_outlines_keep_every_edge_and_delayed_completion_keeps_its_old_shape() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.move_pointer(point(96.3, 96.3));
    session.tap(99);
    for _ in 0..3 {
        render(&mut session, OUTPUTS[0]);
    }
    session.button(true);
    let clock = session.clock.elapsed();
    let steps = [
        (point(311.6, 211.6), 216, 116),
        (point(463.4, 293.2), 367, 197),
        (point(577.6, 349.6), 482, 254),
        (point(401.4, 255.6), 305, 160),
        (point(711.6, 411.6), 616, 316),
    ];
    let mut previous = None;
    for (position, width, height) in steps {
        let selection = Rect {
            x: 96,
            y: 96,
            width,
            height,
        };
        session.move_pointer(position);
        let last = session.completed_render(OUTPUTS[0]).cloned();
        let token = session.submit_render(OUTPUTS[0]);
        session.settle();
        assert_eq!(session.completed_render(OUTPUTS[0]), last.as_ref());
        let frame = session.complete_render(token);
        assert_eq!(frame.buffer_age, 3);
        assert_eq!(frame.identity.rendered_pointer, position);
        assert!(
            frame_outline_matches(&frame, selection),
            "missing or stale outline at {selection:?}"
        );
        if let Some(previous) = previous {
            assert!(
                !frame_outline_matches(&previous, selection),
                "an earlier completed shape must not satisfy this drag step"
            );
        }
        previous = Some(frame);
    }
    let old_selection = frame_outline_box(previous.as_ref().unwrap()).unwrap();
    let token = session.submit_render(OUTPUTS[0]);
    let final_point = point(503.4, 339.6);
    session.move_pointer(final_point);
    let final_selection = Rect {
        x: 96,
        y: 96,
        width: 407,
        height: 244,
    };
    let delayed = session.complete_render(token);
    assert!(frame_outline_matches(&delayed, old_selection));
    assert!(!frame_outline_matches(&delayed, final_selection));
    assert_ne!(delayed.identity.rendered_pointer, final_point);
    let final_frame = render(&mut session, OUTPUTS[0]);
    assert!(frame_outline_matches(&final_frame, final_selection));
    // Remove one column of the actual top-edge scene before GLES draws it.
    // The bounds-only oracle still accepts this visibly broken rectangle.
    // This qualifies the pixel oracle, not the historical partial-texture bug.
    let original_scene = session.runtime.wayland.desktop_scene.clone();
    let original_rasters = session.runtime.wayland.desktop_scene_rasters.clone();
    let top = crate::desktop_protocol::SceneRect::from_logical(Rect {
        height: 2,
        ..final_selection
    });
    let index = original_scene
        .iter()
        .position(|element| element.rgba == OUTLINE && element.rectangle == top)
        .expect("the generation declared this outline's complete top edge");
    let mut left = original_scene[index].clone();
    left.rectangle = crate::desktop_protocol::SceneRect::from_logical(Rect {
        width: 20,
        height: 2,
        ..final_selection
    });
    let mut right = original_scene[index].clone();
    right.rectangle = crate::desktop_protocol::SceneRect::from_logical(Rect {
        x: final_selection.x + 21,
        width: final_selection.width - 21,
        height: 2,
        ..final_selection
    });
    drop(
        session
            .runtime
            .wayland
            .desktop_scene
            .splice(index..=index, [left, right]),
    );
    for raster in &mut session.runtime.wayland.desktop_scene_rasters {
        if raster.solid_elements_before as usize > index {
            raster.solid_elements_before += 1;
        }
    }
    session.runtime.wayland.desktop_scene_revision += 1;
    let broken = render(&mut session, OUTPUTS[0]);
    assert_eq!(frame_outline_box(&broken), Some(final_selection));
    assert!(!frame_outline_matches(&broken, final_selection));
    session.runtime.wayland.desktop_scene = original_scene;
    session.runtime.wayland.desktop_scene_rasters = original_rasters;
    session.runtime.wayland.desktop_scene_revision += 1;
    let repaired = render(&mut session, OUTPUTS[0]);
    assert!(frame_outline_matches(&repaired, final_selection));
    assert_eq!(session.clock.elapsed(), clock);
    session.tap(keys::ESCAPE);
    session.button(false);
    assert_no_held_desktop(&session);
}

fn pattern(output: usize, x: i32, y: i32) -> [u8; 4] {
    [
        (30 + (x + output as i32 * 71) % 200) as u8,
        (40 + (y + output as i32 * 43) % 160) as u8,
        if (x / 7 + y / 9 + output as i32) % 2 == 0 {
            37
        } else {
            183
        },
        255,
    ]
}

fn expected_crop(layout: &[Rect], selection: Rect) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in selection.y..selection.bottom() {
        for x in selection.x..selection.right() {
            let (output, rectangle) = layout
                .iter()
                .enumerate()
                .find(|(_, rectangle)| rectangle.contains(point(f64::from(x), f64::from(y))))
                .expect("the crop is entirely on the two painted outputs");
            pixels.extend_from_slice(&pattern(output, x - rectangle.x, y - rectangle.y));
        }
    }
    png::encode_rgba(selection.width as u32, selection.height as u32, &pixels).unwrap()
}

#[test]
fn copied_single_and_spanning_crops_match_the_rendered_outline_and_original_client_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let layout = session.layout();
    let mut client = session.connect();
    let mut windows = Vec::new();
    for (index, output) in layout.iter().copied().enumerate() {
        session.move_pointer(point(f64::from(output.x + 40), 40.0));
        let title = format!("Capture pattern {index}");
        let window = client.create_window(&mut session, &title, (320, 240), None);
        client.set_fullscreen(&mut session, window);
        client.draw(&mut session, window);
        assert_eq!(session.client_rectangle(session.window_id(&title)), output);
        paint_pattern(&mut session, &mut client, window, index);
        let commit = session
            .window_buffer_commit(session.window_id(&title))
            .unwrap();
        let painted = render(&mut session, OUTPUTS[index]);
        assert!(painted.surfaces.contains(&commit));
        assert_eq!(painted.pixel(300, 200), pattern(index, 300, 200));
        windows.push(window);
    }
    let mut previous_copy = None;
    for (origin, end, selection) in [
        (
            point(100.2, 100.4),
            point(473.6, 321.4),
            Rect {
                x: 100,
                y: 100,
                width: 374,
                height: 221,
            },
        ),
        (
            point(101.2, 100.4),
            point(474.6, 321.4),
            Rect {
                x: 101,
                y: 100,
                width: 374,
                height: 221,
            },
        ),
        (
            point(1200.4, 96.2),
            point(1371.6, 309.6),
            Rect {
                x: 1200,
                y: 96,
                width: 172,
                height: 214,
            },
        ),
    ] {
        session.move_pointer(origin);
        session.tap(99);
        let held_frame = session.runtime.held_desktop.as_ref().unwrap().frame;
        // A newer real client buffer must not change the Print-time crop.
        for (index, &window) in windows.iter().enumerate() {
            let canonical = session.window_id(&format!("Capture pattern {index}"));
            let original = session.window_buffer_commit(canonical).unwrap();
            client.draw_solid(&mut session, window, [211, 29, 61, 255]);
            assert_ne!(session.window_buffer_commit(canonical), Some(original));
        }
        session.button(true);
        session.move_pointer(end);
        let clock = session.clock.elapsed();
        let frames = OUTPUTS.map(|output| render(&mut session, output));
        assert!(outline_matches(&frames, selection));
        assert_eq!(
            frames[0].identity.scene_revision,
            frames[1].identity.scene_revision
        );
        let drawn = outline_box(&frames).unwrap();
        let expected = expected_crop(&layout, drawn);
        let shifted = expected_crop(
            &layout,
            Rect {
                x: drawn.x + 1,
                ..drawn
            },
        );
        assert_ne!(
            expected, shifted,
            "equal dimensions cannot identify the captured pixels"
        );
        assert_ne!(
            expected,
            png::encode_rgba(
                drawn.width as u32,
                drawn.height as u32,
                &[211, 29, 61, 255].repeat((drawn.width * drawn.height) as usize)
            )
            .unwrap()
        );
        session.button(false);
        let saved = session.save_taken_picture();
        assert_no_held_desktop(&session);
        // Fullscreen clients have no bar button. Address this retained window
        // through its visible content before asking its Wayland peer to paste.
        let recipient = session.click_window_titled("Capture pattern 0");
        assert_eq!(session.runtime.wayland.focused_window, Some(recipient));
        session.roundtrip(&mut client);
        let copied = client.paste_as(&mut session, "image/png", |_| {});
        assert_eq!(
            copied, expected,
            "the drawn region of held frame {held_frame} must reach clipboard EOF unchanged"
        );
        assert_eq!(saved, copied, "the saved picture is the copied one");
        assert_ne!(copied, shifted);
        if let Some(previous) = previous_copy {
            assert_ne!(
                copied, previous,
                "the previous selection is not completion of this capture"
            );
        }
        previous_copy = Some(copied);
        assert_eq!(session.clock.elapsed(), clock);
        for (index, &window) in windows.iter().enumerate() {
            paint_pattern(&mut session, &mut client, window, index);
        }
    }
    for window in windows {
        client.close_window(&mut session, window);
    }
    session.roundtrip(&mut client);
    assert!(session.runtime.wayland.window_snapshots().is_empty());
}
