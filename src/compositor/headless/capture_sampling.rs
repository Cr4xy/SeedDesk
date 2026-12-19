//! Exact retained public pixels through production software GLES. The helper
//! gets only the selected crop; physical scanout remains outside this proof.

use super::*;
use crate::desktop_protocol::NativeCaptureRegion;
use crate::socket_end::EndOnDrop;
use std::io::{Seek, SeekFrom};

const OUTPUT: &str = "Virtual-1";
const MIRROR: &str = "Virtual-2";

fn start(displays: &[VirtualDisplay]) -> HeadlessSession {
    let mut session = HeadlessSession::start_with(HeadlessStart::new(displays).capture_logs());
    session.enable_software_rendering();
    session
}

fn solid(rectangle: Rect, rgba: [u8; 4]) -> SolidSceneElement {
    SolidSceneElement {
        rectangle: SceneRect::from_logical(rectangle),
        rgba,
        pointer_opaque: false,
    }
}

fn plain_public(session: &mut HeadlessSession) {
    let state = &mut session.runtime.wayland;
    state.desktop_background.clear();
    state.desktop_background_rasters.clear();
    state.desktop_background_revision += 1;
    state.desktop_appearance.background_rgba = [96, 96, 96, 255]; // theme-ratchet: content
    state.desktop_appearance.foreground.clear();
    state.desktop_foreground_revision += 1;
    state.desktop_appearance.decorative_overlay = Default::default();
    state.desktop_overlay_revision += 1;
    state.desktop_appearance.cursor.clear();
    state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
    state.desktop_appearance.gpu_scene = GpuScene::default();
    state.desktop_appearance.scene_plane = ScenePlane::Chrome;
    state.desktop_scene.clear();
    state.desktop_scene_rasters.clear();
    state.desktop_scene_revision += 1;
    state.desktop_capture_scene_plane = ScenePlane::Chrome;
    state.desktop_capture_scene.clear();
    state.desktop_capture_scene_rasters.clear();
    state.desktop_capture_scene_revision += 1;
}

/// Protocol tests keep the real generation's scene and held-state metadata
/// coherent. The probe provides independently known public pixels through an
/// actual client buffer rather than clearing the canonical scene under it.
fn retain_live_source(session: &mut HeadlessSession) -> super::probe::Probe {
    let (mut client, window) = session.open_window("Retained writer source", (640, 480));
    client.set_fullscreen(session, window);
    let rgba = [96, 96, 96, 255]; // theme-ratchet: content
    client.draw_solid(session, window, rgba);
    assert_eq!(
        session.render_output(OUTPUT).pixel(480, 360),
        rgba,
        "the selected crop has positively rendered known client pixels"
    );
    session.tap(99); // The actual generation owns the retained snipping frame.
    client
}

fn hold(session: &mut HeadlessSession, frame: u64) {
    let declared = HeldDesktopFrame {
        frame,
        presented: false,
    };
    session
        .runtime
        .prepare_held_desktop_transition(Some(declared))
        .unwrap();
    session
        .runtime
        .wayland
        .desktop_appearance
        .held_desktop_frame = Some(declared);
}

fn release(session: &mut HeadlessSession) {
    session
        .runtime
        .prepare_held_desktop_transition(None)
        .unwrap();
    session
        .runtime
        .wayland
        .desktop_appearance
        .held_desktop_frame = None;
}

fn one(x: u32, y: u32) -> NativeCaptureRegion {
    NativeCaptureRegion {
        x,
        y,
        width: 1,
        height: 1,
    }
}

fn sample(session: &HeadlessSession, frame: u64, x: u32, y: u32) -> [u8; 4] {
    session
        .runtime
        .capture_held_native_pixels(frame, OUTPUT, one(x, y))
        .unwrap()
        .pixels
        .try_into()
        .unwrap()
}

#[test]
fn refused_restoration_takes_retired_pixels_back_without_recapture() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[VirtualDisplay::new(OUTPUT, 640, 480)]);
    plain_public(&mut session);
    hold(&mut session, 91);
    let before = sample(&session, 91, 20, 20);
    assert_ne!(before, [0, 0, 0, 255]); // theme-ratchet: content
    let rasters = session
        .runtime
        .held_desktop
        .as_ref()
        .unwrap()
        .rasters
        .clone();
    session
        .runtime
        .prepare_held_desktop_transition(None)
        .unwrap();
    assert!(session.runtime.held_desktop.is_none());
    session.runtime.wayland.desktop_appearance.background_rgba = [0, 0, 0, 255]; // theme-ratchet: content
    session.runtime.rollback_restored_held_desktop_transition();
    session.runtime.finish_held_desktop_response();
    assert!(session.runtime.retired_held_desktop.is_none());
    assert_eq!(
        session.runtime.held_desktop.as_ref().unwrap().rasters,
        rasters
    );
    assert_eq!(sample(&session, 91, 20, 20), before);
}

#[test]
fn held_native_pixels_preserve_known_client_color_and_alpha_without_cursor_or_protected_overlay() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[VirtualDisplay::new(OUTPUT, 640, 480)]);
    let mut client = session.connect();
    let window = client.create_window(&mut session, "Native sample", (320, 240), None);
    let (width, height) = client.buffer_size(window);
    let known = [23, 71, 127, 255]; // theme-ratchet: content

    // wl_shm ARGB8888 is electrical-premultiplied sRGB: unpremultiply, decode to linear light,
    // blend, then export encoded sRGB. Keep this analytic reference independent of the renderer's
    // color-transform code.
    let alpha = [64, 0, 32, 128]; // theme-ratchet: content
    let decode = |encoded: f64| {
        if encoded <= 0.04045 {
            encoded / 12.92
        } else {
            ((encoded + 0.055) / 1.055).powf(2.4)
        }
    };
    let encode = |linear: f64| {
        if linear <= 0.0031308 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        }
    };
    let coverage = f64::from(alpha[3]) / 255.0;
    let expected_alpha = [alpha[0], alpha[1], alpha[2]].map(|channel| {
        let source = decode(f64::from(channel) / f64::from(alpha[3]));
        let background = decode(96.0 / 255.0);
        (encode(source * coverage + background * (1.0 - coverage)) * 255.0).round() as u8
    });
    let mut pixels = Vec::new();
    for _y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(if x < width / 2 { &known } else { &alpha });
        }
    }
    client.draw_rgba(&mut session, window, &pixels);
    let content = session.client_rectangle(session.window_id("Native sample"));
    plain_public(&mut session);
    let opaque = (
        (content.x + width / 4) as u32,
        (content.y + height / 2) as u32,
    );
    let translucent = ((content.x + 3 * width / 4) as u32, opaque.1);
    let live = session.render_output(OUTPUT);
    assert_eq!(live.pixel(opaque.0, opaque.1), known);
    let blended = live.pixel(translucent.0, translucent.1);
    for (actual, expected) in
        blended
            .into_iter()
            .zip([expected_alpha[0], expected_alpha[1], expected_alpha[2], 255])
    {
        assert!(
            actual.abs_diff(expected) <= 1,
            "alpha composition: {blended:?}"
        );
    }
    session.move_pointer(crate::model::Point {
        x: opaque.0.into(),
        y: opaque.1.into(),
    });
    plain_public(&mut session);
    let viewport = session.layout()[0];
    let state = &mut session.runtime.wayland;
    state.desktop_appearance.scene_plane = ScenePlane::Exclusive;
    state.desktop_scene = vec![solid(viewport, [255, 0, 255, 255])]; // theme-ratchet: content
    state.desktop_scene_revision += 1;
    state.desktop_appearance.cursor = vec![CursorSpan {
        dx: 0,
        dy: 0,
        width: 8 * SCENE_UNITS_PER_PIXEL,
        height: 8 * SCENE_UNITS_PER_PIXEL,
        rgba: [0, 255, 0, 255], // theme-ratchet: content
    }];
    let protected = session.render_output(OUTPUT);
    assert_eq!(
        protected.pixel(translucent.0, translucent.1),
        [255, 0, 255, 255] // theme-ratchet: content
    );
    assert_eq!(
        protected.pixel(opaque.0 + 2, opaque.1 + 2),
        [0, 255, 0, 255] // theme-ratchet: content
    );
    hold(&mut session, 7);
    assert_eq!(sample(&session, 7, opaque.0 + 2, opaque.1 + 2), known);
    assert_eq!(sample(&session, 7, translucent.0, translucent.1), blended);
    // New public scene pixels do not change an immutable source.
    session.runtime.wayland.desktop_capture_scene = vec![solid(viewport, [0, 0, 255, 255])]; // theme-ratchet: content
    session.runtime.wayland.desktop_capture_scene_revision += 1;
    assert_eq!(sample(&session, 7, opaque.0, opaque.1), known);
}

// Independent mapping from upright source coordinates to scanout pixels.
fn native(orientation: DisplayOrientation, width: u32, height: u32, x: u32, y: u32) -> (u32, u32) {
    match orientation {
        DisplayOrientation::Landscape => (x, y),
        DisplayOrientation::Portrait => (width - 1 - y, x),
        DisplayOrientation::Inverted => (width - 1 - x, height - 1 - y),
        DisplayOrientation::PortraitLeft => (y, height - 1 - x),
    }
}

#[test]
fn fractional_rotated_and_mirrored_sources_copy_exact_native_rows_and_edge_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[
        VirtualDisplay::new(OUTPUT, 1283, 961),
        VirtualDisplay::new(MIRROR, 1000, 700),
    ]);
    let colors = [
        [183, 31, 49, 255],  // theme-ratchet: content
        [23, 179, 61, 255],  // theme-ratchet: content
        [41, 79, 211, 255],  // theme-ratchet: content
        [211, 174, 42, 255], // theme-ratchet: content
    ];
    let mut frame = 10;
    for orientation in [
        DisplayOrientation::Landscape,
        DisplayOrientation::Portrait,
        DisplayOrientation::Inverted,
        DisplayOrientation::PortraitLeft,
    ] {
        for scale in [100, 125, 150] {
            let mut config = session.display_configurations();
            config[0].scale_percent = scale;
            config[0].orientation = orientation;
            config[1].mirror_of = Some(OUTPUT.into());
            config[1].primary = false;
            config[1].x = config[0].x;
            config[1].y = config[0].y;
            session
                .runtime
                .apply_display_configuration(&config)
                .unwrap();
            plain_public(&mut session);
            let r = session.layout()[0];
            let half = (r.width / 2, r.height / 2);
            let quadrants = [
                Rect {
                    width: half.0,
                    height: half.1,
                    ..r
                },
                Rect {
                    x: r.x + half.0,
                    width: r.width - half.0,
                    height: half.1,
                    ..r
                },
                Rect {
                    y: r.y + half.1,
                    width: half.0,
                    height: r.height - half.1,
                    ..r
                },
                Rect {
                    x: r.x + half.0,
                    y: r.y + half.1,
                    width: r.width - half.0,
                    height: r.height - half.1,
                },
            ];
            session.runtime.wayland.desktop_scene = quadrants
                .into_iter()
                .zip(colors)
                .map(|(r, c)| solid(r, c))
                .collect();
            session.runtime.wayland.desktop_capture_scene =
                session.runtime.wayland.desktop_scene.clone();
            let rendered = session.render_output(OUTPUT);
            hold(&mut session, frame);
            let held = session.runtime.held_desktop.as_ref().unwrap();
            assert_eq!(
                held.rasters.len(),
                1,
                "a mirror is not another source raster"
            );
            let image = held.rasters[0].image.clone();
            let expected_size = match orientation {
                DisplayOrientation::Portrait | DisplayOrientation::PortraitLeft => (961, 1283),
                _ => (1283, 961),
            };
            assert_eq!(
                (image.width, image.height),
                expected_size,
                "native edges survive fractional logical rounding"
            );
            for (index, (x, y)) in [
                (image.width / 4, image.height / 4),
                (3 * image.width / 4, image.height / 4),
                (image.width / 4, 3 * image.height / 4),
                (3 * image.width / 4, 3 * image.height / 4),
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(sample(&session, frame, x, y), colors[index]);
            }
            for region in [
                NativeCaptureRegion {
                    x: image.width / 2 - 9,
                    y: image.height / 2 - 7,
                    width: 19,
                    height: 17,
                },
                NativeCaptureRegion {
                    x: image.width - 5,
                    y: image.height - 3,
                    width: 5,
                    height: 3,
                },
            ] {
                let crop = session
                    .runtime
                    .capture_held_native_pixels(frame, OUTPUT, region)
                    .unwrap();
                for y in 0..region.height {
                    for x in 0..region.width {
                        let at = ((y * region.width + x) * 4) as usize;
                        let (sx, sy) = native(orientation, 1283, 961, region.x + x, region.y + y);
                        assert_eq!(
                            &crop.pixels[at..at + 4],
                            rendered.pixel(sx, sy),
                            "{orientation:?} at {scale}%, native crop ({x},{y})"
                        );
                    }
                }
            }
            assert!(session
                .runtime
                .capture_held_native_pixels(frame, MIRROR, one(1, 1))
                .is_err());
            release(&mut session);
            // Retirement permits the response's crop exactly once without re-acquisition.
            assert!(session
                .runtime
                .capture_held_native_pixels(frame, OUTPUT, one(1, 1))
                .is_ok());
            session.runtime.finish_held_desktop_response();
            assert!(session
                .runtime
                .capture_held_native_pixels(frame, OUTPUT, one(1, 1))
                .is_err());
            frame += 1;
        }
    }
}

#[test]
fn held_native_crops_reject_stale_output_lifetimes_even_after_geometry_returns() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[VirtualDisplay::new(OUTPUT, 640, 480)]);
    let _source = retain_live_source(&mut session);
    let frame = session.runtime.held_desktop.as_ref().unwrap().frame;
    assert!(session
        .runtime
        .capture_held_native_pixels(frame, OUTPUT, one(1, 1))
        .is_ok());
    let original = session.display_configurations();
    let mut changed = original.clone();
    changed[0].orientation = DisplayOrientation::Inverted;
    session
        .runtime
        .apply_display_configuration(&changed)
        .unwrap();
    assert!(session
        .runtime
        .capture_held_native_pixels(frame, OUTPUT, one(1, 1))
        .is_err());
    session
        .runtime
        .apply_display_configuration(&original)
        .unwrap();
    assert!(session
        .runtime
        .capture_held_native_pixels(frame, OUTPUT, one(1, 1))
        .is_err());
    session.tap(1); // Close through the generation before acquiring the next frame.
    session.tap(99); // VT protection crosses the real generation's held-state validator.
    let frame = session.runtime.held_desktop.as_ref().unwrap().frame;
    session.switch_away(2);
    assert!(session
        .runtime
        .capture_held_native_pixels(frame, OUTPUT, one(1, 1))
        .is_err());
    session.switch_back();
    assert!(session
        .runtime
        .capture_held_native_pixels(frame, OUTPUT, one(1, 1))
        .is_err());
}

#[test]
fn held_native_crops_bound_pixels_and_keep_public_lock_admission() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[VirtualDisplay::new(OUTPUT, 640, 480)]);
    plain_public(&mut session);
    hold(&mut session, 41);
    for invalid in [
        NativeCaptureRegion {
            width: 0,
            ..one(1, 1)
        },
        NativeCaptureRegion {
            width: 257,
            ..one(1, 1)
        },
        one(u32::MAX, 1),
        one(640, 1),
        one(1, 480),
    ] {
        assert!(session
            .runtime
            .capture_held_native_pixels(41, OUTPUT, invalid)
            .is_err());
    }
    assert!(session
        .runtime
        .capture_held_native_pixels(42, OUTPUT, one(1, 1))
        .is_err());
    assert!(session
        .runtime
        .capture_held_native_pixels(41, "missing", one(1, 1))
        .is_err());
    let maximum = NativeCaptureRegion {
        x: 0,
        y: 0,
        width: 256,
        height: 256,
    };
    assert_eq!(
        session
            .runtime
            .capture_held_native_pixels(41, OUTPUT, maximum)
            .unwrap()
            .pixels
            .len(),
        256 * 256 * 4
    );
    session.runtime.wayland.desktop_capture_scene_plane = ScenePlane::Exclusive;
    assert!(session
        .runtime
        .capture_held_native_pixels(41, OUTPUT, one(1, 1))
        .is_err());
    release(&mut session);
    session.runtime.finish_held_desktop_response();
    assert!(
        session
            .runtime
            .prepare_held_desktop_transition(Some(HeldDesktopFrame {
                frame: 42,
                presented: false
            }))
            .is_err(),
        "public lock curtain cannot be acquired"
    );
}

// This fixture stands exactly at the broker-authenticated pending-call boundary,
// as the existing descriptor-capture fixtures do. Policy bytes are not authority.
fn pending(session: &mut HeadlessSession, request: u64, descriptor: File) -> OwnedFd {
    let mut ends = [0; 2];
    // SAFETY: each resulting descriptor is immediately owned below.
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
                ends.as_mut_ptr(),
            )
        },
        0
    );
    let (peer, connection) =
        unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    session
        .runtime
        .desktop_service_requests
        .push(PendingDesktopServiceRequest {
            ending_watch: None,
            request,
            lifetime: DesktopServiceLifetime::Pending,
            subscription_needs_restore: false,
            application_id: "capture-fixture".into(),
            application_instance: DesktopApplicationInstance::Launch { serial: request },
            active_desktop: false,
            transport_retired: false,
            helper_process: DesktopApplicationInstance::Process {
                pid: std::process::id(),
                start_ticks: process_start_ticks(std::process::id()).unwrap(),
            },
            confined_caller: false,
            subject: None,
            connection: EndOnDrop::new(connection),
            descriptor: Some(EndOnDrop::new(descriptor.into())),
        });
    peer
}

fn dispatch(session: &mut HeadlessSession, capture: u64, request: u64) {
    session.runtime.handle_desktop_action_with_resources(
        DesktopAction::CaptureHeldImage {
            capture,
            frame: session.runtime.held_desktop.as_ref().unwrap().frame,
            output: OUTPUT.into(),
            region: one(480, 360),
            request,
            format: ClipboardImageFormat::Png,
        },
        &mut PreparedPreferenceWrite::untagged(),
        &mut PreparedExecutableResponse::empty(),
    );
}

fn finished(session: &mut HeadlessSession, capture: u64) -> serde_json::Value {
    session.wait_for("native image completion", |s| {
        s.logged("image_capture_finished")
            .iter()
            .any(|v| v["capture"] == capture)
    });
    session
        .logged("image_capture_finished")
        .into_iter()
        .find(|v| v["capture"] == capture)
        .unwrap()
}

#[test]
fn held_native_service_writer_discloses_only_the_crop_and_rejects_nonprivate_files() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[VirtualDisplay::new(OUTPUT, 640, 480)]);
    let _source = retain_live_source(&mut session);
    let file = tempfile::tempfile().unwrap();
    // Anonymous files have nlink=0 and cannot stand for the helper's O_EXCL file.
    let _bad_peer = pending(&mut session, 100, file);
    dispatch(&mut session, 60, 100);
    assert_eq!(finished(&mut session, 60)["outcome"], "failed");
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    let _peer = pending(&mut session, 101, file.reopen().unwrap());
    dispatch(&mut session, 61, 101);
    let done = finished(&mut session, 61);
    assert_eq!(done["outcome"], "completed");
    assert_eq!(
        (done["width"].as_u64(), done["height"].as_u64()),
        (Some(1), Some(1))
    );
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, png::encode_rgba(1, 1, &[96, 96, 96, 255]).unwrap()); // theme-ratchet: content

    // Existing still destination conditions also apply to a held crop.
    for case in 0..4 {
        let mut bad = tempfile::NamedTempFile::new().unwrap();
        bad.as_file()
            .set_permissions(fs::Permissions::from_mode(if case == 0 {
                0o644
            } else {
                0o600
            }))
            .unwrap();
        if case == 1 {
            bad.write_all(b"occupied").unwrap();
        }
        let mut descriptor = bad.reopen().unwrap();
        if case == 2 {
            descriptor.seek(SeekFrom::Start(1)).unwrap();
        }
        if case == 3 {
            descriptor = OpenOptions::new().read(true).open(bad.path()).unwrap();
        }
        let _peer = pending(&mut session, 110 + case, descriptor);
        dispatch(&mut session, 70 + case, 110 + case);
        assert_eq!(finished(&mut session, 70 + case)["outcome"], "failed");
    }
    dispatch(&mut session, 80, 999);
    assert_eq!(
        finished(&mut session, 80)["outcome"],
        "failed",
        "a lost request cannot acquire a writer"
    );
}

#[test]
fn held_native_service_cancellation_fences_late_completion_and_bounds_active_writers() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[VirtualDisplay::new(OUTPUT, 640, 480)]);
    let _source = retain_live_source(&mut session);
    let files = (0..5)
        .map(|_| tempfile::NamedTempFile::new().unwrap())
        .collect::<Vec<_>>();
    let mut peers = Vec::new();
    for (index, file) in files.iter().enumerate() {
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();
        peers.push(pending(
            &mut session,
            200 + index as u64,
            file.reopen().unwrap(),
        ));
        dispatch(&mut session, 90 + index as u64, 200 + index as u64);
    }
    assert_eq!(
        session.runtime.image_captures.len(),
        MAX_PENDING_CAPTURE_IMAGES
    );
    assert!(
        session
            .runtime
            .desktop_service_requests
            .iter()
            .find(|p| p.request == 204)
            .unwrap()
            .descriptor
            .is_some(),
        "resource refusal must not consume the next descriptor"
    );
    // No loop turn delivered completion yet, even if encoding already ended.
    // Both a Stop and request loss invalidate that queued success deterministically.
    session.runtime.stop_desktop_capture(90);
    session.runtime.cancel_image_captures_for_request(201);
    session
        .runtime
        .desktop_service_requests
        .retain(|p| p.request != 201);
    assert_eq!(finished(&mut session, 90)["outcome"], "failed");
    assert_eq!(finished(&mut session, 91)["outcome"], "failed");
    assert_eq!(finished(&mut session, 94)["outcome"], "failed");
    session.wait_for("all native writers to retire", |s| {
        s.runtime.image_captures.is_empty()
    });
}

#[test]
fn held_public_pixels_exclude_a_positively_rendered_drag_icon() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[VirtualDisplay::new(OUTPUT, 640, 480)]);
    let mut client = session.connect();
    let window = client.create_window(&mut session, "Drag source", (320, 240), None);
    let content = session.client_rectangle(session.window_id("Drag source"));
    session.move_pointer(super::probe::middle(content));
    session.button(true);
    session.roundtrip(&mut client);
    let press = client.last_press().unwrap();
    let color = [29, 199, 83, 255]; // theme-ratchet: content
    client.start_drag_with_icon_rgba(
        &mut session,
        window,
        press,
        b"fixture",
        (24, 24),
        &color.repeat(24 * 24),
    );
    session.move_pointer(crate::model::Point { x: 40.0, y: 100.0 });
    plain_public(&mut session);
    session.runtime.wayland.desktop_appearance.cursor.clear();
    let icon = session
        .runtime
        .wayland
        .client_dnd_icon_snapshot()
        .expect("an active real drag icon");
    let x = (icon.rectangle.x + 8) as u32;
    let y = (icon.rectangle.y + 8) as u32;
    let rendered = session.render_output(OUTPUT);
    assert_eq!(
        rendered.pixel(x, y),
        color,
        "a transparent or undrawn icon cannot prove exclusion"
    );
    hold(&mut session, 81);
    assert_eq!(sample(&session, 81, x, y), [96, 96, 96, 255]); // theme-ratchet: content
    release(&mut session);
    session.runtime.finish_held_desktop_response();
    session.button(false);
}

#[test]
fn held_native_writer_revalidates_source_lifetime_and_public_admission_at_completion() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&[VirtualDisplay::new(OUTPUT, 640, 480)]);
    for change in 0..4 {
        if change != 0 {
            session = session.restart();
            session.enable_software_rendering();
        }
        let _source = retain_live_source(&mut session);
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();
        let _peer = pending(&mut session, 300 + change, file.reopen().unwrap());
        dispatch(&mut session, 101 + change, 300 + change);
        assert_eq!(
            session.runtime.image_captures.len(),
            1,
            "admission must succeed before invalidation"
        );
        // Delivery is held by not pumping the broker, not by thread timing.
        // Returning to the same geometry cannot resurrect a source lifetime.
        match change {
            0 => {
                let original = session.display_configurations();
                let mut changed = original.clone();
                changed[0].orientation = DisplayOrientation::Inverted;
                session
                    .runtime
                    .apply_display_configuration(&changed)
                    .unwrap();
                session
                    .runtime
                    .apply_display_configuration(&original)
                    .unwrap();
            }
            1 => session.runtime.wayland.desktop_capture_scene_plane = ScenePlane::Exclusive,
            2 => {
                session.runtime.model.deactivate();
            }
            3 => {
                let key = *session.runtime.virtual_outputs.keys().next().unwrap();
                session.runtime.virtual_outputs.remove(&key);
                // Reconnect the same name/grid through the normal virtual output
                // constructor: only its output observation incarnation is new.
                session
                    .runtime
                    .connect_virtual_output(key, &VirtualDisplay::new(OUTPUT, 640, 480))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(
            finished(&mut session, 101 + change)["outcome"],
            "failed",
            "source invalidation {change}"
        );
        assert!(session.runtime.image_captures.is_empty());
    }
}
