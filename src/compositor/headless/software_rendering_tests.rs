//! Pixels come from production GLES, including real wl_shm import and retained
//! damage. Deliberately incorrect buffer age is the negative control.

use super::probe::*;
use super::software_rendering::*;
use super::*;
use crate::desktop_observation::{
    ObservedFrameCompletionKind, ObservedInputEvent, ObservedInputKind, ObservedInputWatermark,
    ObservedOutputRendering,
};
use crate::desktop_protocol::{DisplayConfiguration, DisplayPower, PowerOperation};

const OUTPUT: &str = "Virtual-1";
const RED: [u8; 4] = [183, 31, 49, 255];
const GREEN: [u8; 4] = [23, 179, 61, 255];
const BLUE: [u8; 4] = [41, 79, 211, 255];

fn start() -> (HeadlessSession, Probe, usize) {
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    assert!(session.software_backend().contains("pipe"));
    let (client, window) = session.open_window("Painted client", (320, 240));
    session.move_pointer(point(770.0, 570.0));
    (session, client, window)
}

fn rectangle(client: &Probe, window: usize) -> Rect {
    let (width, height) = client.buffer_size(window);
    Rect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

fn paint(pixels: &mut [u8], width: i32, rectangle: Rect, color: [u8; 4]) {
    for y in rectangle.y..rectangle.bottom() {
        for x in rectangle.x..rectangle.right() {
            let index = ((y * width + x) * 4) as usize;
            pixels[index..index + 4].copy_from_slice(&color);
        }
    }
}

fn at(frame: &SoftwareFrame, content: Rect, x: i32, y: i32) -> [u8; 4] {
    frame.pixel((content.x + x) as u32, (content.y + y) as u32)
}

fn observed(session: &HeadlessSession) -> ObservedOutputRendering {
    session
        .runtime
        .desktop_observation()
        .outputs
        .into_iter()
        .find(|output| output.name == OUTPUT)
        .unwrap()
        .rendering
        .expect("a virtual output owns its presentation tracker")
}

#[track_caller]
fn assert_observed(session: &HeadlessSession, frame: &SoftwareFrame) {
    let observed = observed(session);
    assert_eq!(observed.incarnation, frame.identity.output_incarnation);
    let completed = observed.completed.unwrap();
    assert_eq!(completed.submission, frame.identity.output_submission);
    assert_eq!(completed.completion, ObservedFrameCompletionKind::Readback);
    assert_eq!(
        completed.composition.state_revision,
        frame.identity.state_revision
    );
    assert_eq!(
        completed.composition.scene_revision,
        frame.identity.scene_revision
    );
    assert_eq!(
        completed.composition.pointer,
        frame.identity.rendered_pointer
    );
    assert_eq!(
        completed.composition.dispatched_pointer,
        frame.identity.broker_pointer
    );
    assert_eq!(
        completed.composition.generation_motion_pending,
        frame.identity.generation_motion_pending
    );
    assert_eq!(
        completed.composition.consumed_input,
        frame.identity.consumed_input
    );
}

#[track_caller]
fn assert_no_completed_render(session: &HeadlessSession) {
    assert!(session.completed_render(OUTPUT).is_none());
    assert!(observed(session).completed.is_none());
}

#[track_caller]
fn assert_resumed_incarnation(
    session: &mut HeadlessSession,
    previous: &SoftwareFrame,
) -> SoftwareFrame {
    let resumed = session.render_output(OUTPUT);
    assert_ne!(
        resumed.identity.output_incarnation,
        previous.identity.output_incarnation
    );
    assert_eq!(resumed.buffer_age, 0);
    assert_observed(session, &resumed);
    resumed
}

fn clear_desktop_shell(session: &mut HeadlessSession) {
    let state = &mut session.runtime.wayland;
    state.desktop_appearance.background_rgba = [0, 0, 0, 255]; // theme-ratchet: content
    state.desktop_background.clear();
    state.desktop_background_rasters.clear();
    state.desktop_background_revision += 1;
    state.desktop_appearance.foreground.clear();
    state.desktop_foreground_revision += 1;
    state.desktop_appearance.decorative_overlay = Default::default();
    state.desktop_overlay_revision += 1;
}

#[track_caller]
fn window_record_mut(session: &mut HeadlessSession, id: u64) -> &mut WindowRecord {
    session
        .runtime
        .wayland
        .windows
        .iter_mut()
        .find(|record| record.id == id)
        .unwrap()
}

fn add_subsurface(
    client: &Probe,
    parent: &::wayland_client::protocol::wl_surface::WlSurface,
    desync: bool,
) -> (
    ::wayland_client::protocol::wl_surface::WlSurface,
    ::wayland_client::protocol::wl_subsurface::WlSubsurface,
) {
    let child = client.create_surface();
    let role = client.subsurface(&child, parent);
    if desync {
        role.set_desync();
    }
    (child, role)
}

#[track_caller]
fn server_subsurface(
    session: &HeadlessSession,
    child: &::wayland_client::protocol::wl_surface::WlSurface,
) -> WlSurface {
    use ::wayland_client::Proxy;
    let server_root = session.window_surface("Painted client");
    compositor::get_children(&server_root)
        .into_iter()
        .find(|surface| surface.id().protocol_id() == child.id().protocol_id())
        .unwrap()
}

fn release_barrier(
    session: &mut HeadlessSession,
    server_child: &WlSurface,
    barrier: &compositor::Barrier,
) {
    barrier.signal();
    let server_client = server_child.client().unwrap();
    let display = session.runtime.wayland.display_handle.clone();
    session
        .runtime
        .wayland
        .client_compositor_state(&server_client)
        .blocker_cleared(&mut session.runtime.wayland, &display);
}

#[track_caller]
fn wait_for_frame_callback(
    session: &mut HeadlessSession,
    client: &mut Probe,
    window: usize,
    previous: u64,
    what: &str,
) {
    session.wait_for(what, |session| {
        session.roundtrip(client);
        client.state.windows[window].frames_done > previous
    });
    assert_eq!(client.state.windows[window].frames_done, previous + 1);
}

#[test]
fn partial_solid_repaints_never_reblend_a_translucent_rasters_unchanged_gap() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{
        raster_image_identity, RasterImage, RasterSceneElement, SceneRect, SolidSceneElement,
    };
    let mut session = HeadlessSession::start_single(OUTPUT, 800, 600);
    session.move_pointer(point(770.0, 570.0));
    session.enable_software_rendering();
    clear_desktop_shell(&mut session);
    let scene = &mut session.runtime.wayland;
    scene.desktop_scene = [
        Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 10,
        },
        Rect {
            x: 0,
            y: 20,
            width: 10,
            height: 10,
        },
    ]
    .map(|rectangle| SolidSceneElement {
        rectangle: SceneRect::from_logical(rectangle),
        rgba: RED,
        pointer_opaque: false,
    })
    .into();
    let pixels: Arc<[u8]> = [64, 0, 0, 128].repeat(10 * 30).into();
    scene.desktop_scene_rasters = vec![RasterSceneElement {
        rectangle: SceneRect::from_logical(Rect {
            x: 0,
            y: 0,
            width: 10,
            height: 30,
        }),
        image: Arc::new(RasterImage {
            id: raster_image_identity(10, 30, &pixels),
            width: 10,
            height: 30,
            pixels,
        }),
        solid_elements_before: 0,
        pointer_opaque: false,
    }];
    scene.desktop_scene_revision += 1;
    let before = session.render_output(OUTPUT);
    let gap = before.pixel(5, 15);
    assert!(
        gap[0] > 0,
        "the translucent raster must actually be sampled"
    );
    assert_eq!(before.pixel(50, 5), RED);
    for color in [GREEN, BLUE, RED] {
        for solid in &mut session.runtime.wayland.desktop_scene {
            solid.rgba = color;
        }
        session.runtime.wayland.desktop_scene_revision += 1;
        let frame = session.render_output(OUTPUT);
        assert_eq!(frame.pixel(50, 5), color);
        for y in 10..20 {
            for x in 0..10 {
                assert_eq!(
                    frame.pixel(x, y),
                    gap,
                    "uncleared pixel ({x}, {y}) was reblended"
                );
            }
        }
    }
}

#[test]
fn software_pixels_and_client_completion_belong_to_the_exact_submitted_buffer() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let size = rectangle(&client, window);
    let mut pixels = RED.repeat((size.width * size.height) as usize);
    paint(
        &mut pixels,
        size.width,
        Rect {
            y: size.height / 2,
            height: size.height / 2,
            ..size
        },
        BLUE,
    );
    client.draw_rgba(&mut session, window, &pixels);
    client.request_frame(&mut session, window);
    let canonical = session.window_id("Painted client");
    let original_commit = session.window_buffer_commit(canonical).unwrap();
    let content = session.client_rectangle(canonical);
    let clock = session.clock.elapsed();
    let baseline = client.state.windows[window].frames_done;
    let submitted = session.submit_render(OUTPUT);
    assert_no_completed_render(&session);
    session.settle();
    session.roundtrip(&mut client);
    assert_eq!(client.state.windows[window].frames_done, baseline);
    assert!(
        session.completed_render(OUTPUT).is_none(),
        "dispatch cannot publish rendering completion"
    );

    // Change the actual client buffer while the earlier submission is held.
    // A receipt for whichever buffer happens to be current would now be wrong.
    client.draw_solid(&mut session, window, GREEN);
    let later_commit = session.window_buffer_commit(canonical).unwrap();
    assert_ne!(original_commit, later_commit);
    let frame = session.complete_render(submitted);
    assert_eq!(at(&frame, content, 20, 20), RED);
    assert_eq!(at(&frame, content, 20, size.height - 20), BLUE);
    assert!(frame.surfaces.contains(&original_commit));
    assert!(!frame.surfaces.contains(&later_commit));
    assert_eq!(session.completed_render(OUTPUT), Some(&frame.identity));
    assert_observed(&session, &frame);
    session.roundtrip(&mut client);
    assert_eq!(client.state.windows[window].frames_done, baseline + 1);
    assert_eq!(
        session.clock.elapsed(),
        clock,
        "renderer completion must not advance behaviour time"
    );
    let next = session.render_output(OUTPUT);
    assert_eq!(at(&next, content, 20, 20), GREEN);
    assert!(next.surfaces.contains(&later_commit));
    assert!(next.identity.sequence > frame.identity.sequence);
    assert_eq!(next.identity.width, 800);
    assert_eq!(next.identity.height, 600);
}

#[test]
fn software_damage_retains_all_three_buffers_and_rejects_a_falsified_age() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let size = rectangle(&client, window);
    let content = session.client_rectangle(session.window_id("Painted client"));
    let mut pixels = RED.repeat((size.width * size.height) as usize);
    client.draw_rgba(&mut session, window, &pixels);
    for _ in 0..3 {
        let frame = session.render_output(OUTPUT);
        assert_eq!(frame.buffer_age, 0);
        assert_eq!(at(&frame, content, 20, 20), RED);
    }
    let patches = [24, 64, 104, 144].map(|x| Rect {
        x,
        y: 24,
        width: 12,
        height: 12,
    });
    for (index, patch) in patches[..3].iter().copied().enumerate() {
        paint(&mut pixels, size.width, patch, GREEN);
        client.draw_rgba_damage(&mut session, window, &pixels, &[patch]);
        let frame = session.render_output(OUTPUT);
        assert_eq!(frame.buffer_age, 3);
        assert!(!frame.damage.is_empty());
        let damaged: i64 = frame
            .damage
            .iter()
            .map(|rect| i64::from(rect.size.w) * i64::from(rect.size.h))
            .sum();
        assert!(
            damaged < i64::from(size.width * size.height),
            "a full redraw would conceal missing damage history"
        );
        for patch in &patches[..=index] {
            assert_eq!(at(&frame, content, patch.x + 3, patch.y + 3), GREEN);
        }
    }
    paint(&mut pixels, size.width, patches[3], GREEN);
    client.draw_rgba_damage(&mut session, window, &pixels, &patches[3..]);
    let submitted = session.submit_render_with_age(OUTPUT, Some(1));
    let broken = session.complete_render(submitted);
    assert_eq!(
        broken.buffer_age, 3,
        "the target really is three frames old"
    );
    assert_eq!(
        at(&broken, content, patches[3].x + 3, patches[3].y + 3),
        GREEN
    );
    assert_eq!(
        at(&broken, content, patches[1].x + 3, patches[1].y + 3),
        RED,
        "the negative control must expose the old target's un-repaired pixels"
    );
    let repaired = session.render_output(OUTPUT);
    for patch in &patches {
        assert_eq!(at(&repaired, content, patch.x + 3, patch.y + 3), GREEN);
    }
    assert_ne!(broken.pixels, repaired.pixels);
}

#[test]
fn held_frames_and_crops_use_actual_production_pixels_after_the_client_changes() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let content = session.client_rectangle(session.window_id("Painted client"));
    client.draw_solid(&mut session, window, RED);
    session.render_output(OUTPUT);
    session.tap(99); // Print captures the real desktop without its cursor.
    let held = session
        .runtime
        .held_desktop
        .as_ref()
        .expect("Print retained actual pixels");
    let image = held.rasters[0].image.clone();
    let pixel = |x: i32, y: i32| {
        let index = ((y as u32 * image.width + x as u32) * 4) as usize;
        <[u8; 4]>::try_from(&image.pixels[index..index + 4]).unwrap()
    };
    assert_eq!(pixel(content.x + 20, content.y + 20), RED);
    assert_ne!(
        pixel(4, 4),
        RED,
        "a marker image cannot establish composition"
    );
    let frozen = session.render_output(OUTPUT);
    client.draw_solid(&mut session, window, GREEN);
    let still_frozen = session.render_output(OUTPUT);
    assert_eq!(
        frozen.pixels, still_frozen.pixels,
        "held composition must ignore a later live client buffer"
    );
    session.tap(7); // Video presents the live desktop.
    let live = session.render_output(OUTPUT);
    assert_ne!(live.pixels, frozen.pixels);
    session.tap(6); // Picture restores the same retained desktop.
    let restored = session.render_output(OUTPUT);
    assert_eq!(frozen.pixels, restored.pixels);
    session.tap(4); // Screen.
    session.tap(keys::ENTER);
    let saved = session.save_taken_picture();
    assert!(session.runtime.held_desktop.is_none());
    session.raise("Painted client");
    session.roundtrip(&mut client);
    let copied = client.paste_as(&mut session, "image/png", |_| {});
    let expected = png::encode_rgba(image.width, image.height, &image.pixels).unwrap();
    assert_eq!(
        copied, expected,
        "held crop, GLES readback, encoding and clipboard must preserve the real captured pixels"
    );
    assert_eq!(saved, expected, "and so must the saved picture");
}

#[test]
fn a_previous_renderer_token_cannot_complete_a_restarted_sessions_frame() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let stale = session.submit_render(OUTPUT);
    let mut session = session.restart();
    session.enable_software_rendering();
    let current = session.submit_render(OUTPUT);
    assert!(session.try_complete_render(stale).is_err());
    assert!(session.completed_render(OUTPUT).is_none());
    let frame = session.complete_render(current);
    assert_eq!(session.completed_render(OUTPUT), Some(&frame.identity));
    assert!(
        session.try_complete_render(current).is_err(),
        "a completed token is not reusable"
    );
}

#[test]
fn window_capture_reads_real_client_pixels_and_only_the_requested_popups() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let size = rectangle(&client, window);
    let original = RED.repeat((size.width * size.height) as usize);
    client.draw_rgba(&mut session, window, &original);
    let popup = client.create_popup(
        &mut session,
        window,
        Rect {
            x: 40,
            y: 40,
            width: 1,
            height: 1,
        },
        (60, 40),
    );
    let (x, y, width, height) = client.state.popups[popup].placed.unwrap();
    client.draw_popup_rgba(&mut session, popup, &BLUE.repeat((width * height) as usize));
    let canonical = session.window_id("Painted client");
    let content = session.client_rectangle(canonical);
    let shown = session.render_output(OUTPUT);
    assert_eq!(
        at(&shown, content, x + 5, y + 5),
        BLUE,
        "the popup must really be painted before exclusion is tested"
    );
    for include_popups in [false, true] {
        session
            .runtime
            .take_clipboard_selection(
                &[ClipboardContent {
                    mime_types: vec!["image/png".to_owned()],
                    source: ClipboardSource::Window {
                        window: canonical,
                        initial_region: content,
                        include_popups,
                        format: ClipboardImageFormat::Png,
                    },
                }],
                false,
            )
            .expect("compose a real isolated window");
        session.settle();
        session.roundtrip(&mut client);
        let copied = client.paste_as(&mut session, "image/png", |_| {});
        let mut expected = original.clone();
        if include_popups {
            paint(
                &mut expected,
                size.width,
                Rect {
                    x,
                    y,
                    width,
                    height,
                },
                BLUE,
            );
        }
        assert_eq!(
            copied,
            png::encode_rgba(size.width as u32, size.height as u32, &expected).unwrap(),
            "popup admission must select real surface pixels, not a marker or just metadata"
        );
    }
}

#[test]
fn vt_release_retires_software_completion_even_after_the_session_returns() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    for restore_before_completion in [false, true] {
        let previous = session.render_output(OUTPUT);
        client.request_frame(&mut session, window);
        let callbacks = client.state.windows[window].frames_done;
        let pending = session.submit_render(OUTPUT);
        session.switch_away(2);
        assert_no_completed_render(&session);
        if restore_before_completion {
            session.switch_back();
        }
        assert!(session.try_complete_render(pending).is_err());
        session.roundtrip(&mut client);
        assert_eq!(client.state.windows[window].frames_done, callbacks);
        assert!(observed(&session).completed.is_none());
        if !restore_before_completion {
            session.switch_back();
        }
        assert_resumed_incarnation(&mut session, &previous);
    }
}

#[test]
fn restoring_the_old_configuration_does_not_restore_its_software_token() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client, _window) = start();
    let previous = session.render_output(OUTPUT);
    let pending = session.submit_render(OUTPUT);
    let displays = session.displays();
    let original = session.display_configurations().remove(0);
    session
        .runtime
        .apply_display_configuration(&[DisplayConfiguration {
            enabled: true,
            orientation: DisplayOrientation::Inverted,
            ..original.clone()
        }])
        .unwrap();
    session
        .runtime
        .apply_display_configuration(&[original])
        .unwrap();
    let after = session.displays();
    assert_ne!(after[0].physical_target(), displays[0].physical_target());
    let before_color = displays[0].output_color.as_ref().unwrap();
    assert!(before_color.presented.is_some());
    let after_color = after[0].output_color.as_ref().unwrap();
    assert_eq!(after_color.prepared, before_color.prepared);
    assert!(after_color.presented.is_none());
    assert!(after_color.unavailable.is_none());
    let mut arrangement = after;
    arrangement[0].physical.clone_from(&displays[0].physical);
    arrangement[0]
        .output_color
        .clone_from(&displays[0].output_color);
    assert_eq!(arrangement, displays);
    assert_no_completed_render(&session);
    assert!(session.try_complete_render(pending).is_err());
    assert!(observed(&session).completed.is_none());
    assert_resumed_incarnation(&mut session, &previous);
    assert_eq!(session.displays()[0].output_color, displays[0].output_color);
}

#[test]
fn display_power_retires_software_completion_even_after_power_returns() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client, _window) = start();
    session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    let mut request = 0;
    let mut power = |session: &mut HeadlessSession, state| {
        request += 1;
        session
            .runtime
            .handle_power_operation(PowerOperation::Display {
                request,
                power: state,
            });
        assert_eq!(session.runtime.wayland.desktop_power.display_power, state);
    };
    for restore_before_completion in [false, true] {
        let previous = session.render_output(OUTPUT);
        let pending = session.submit_render(OUTPUT);
        power(&mut session, DisplayPower::Off);
        assert_no_completed_render(&session);
        if restore_before_completion {
            power(&mut session, DisplayPower::On);
        }
        assert!(session.try_complete_render(pending).is_err());
        assert!(observed(&session).completed.is_none());
        if !restore_before_completion {
            power(&mut session, DisplayPower::On);
        }
        assert_resumed_incarnation(&mut session, &previous);
    }
}

#[test]
fn software_readback_keeps_the_input_prefix_sampled_before_generation_consumption() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 1280, 800);
    let send = |session: &HeadlessSession, serial, kind, message| {
        session
            .input
            .send(InputMessage::Observed {
                event: ObservedInputEvent {
                    source_epoch: 1,
                    serial,
                    device_incarnation: 1,
                    device_serial: serial,
                    kernel_device: Some(123),
                    kernel_input_id: Some(456),
                    source_micros: (kind != ObservedInputKind::DeviceAdded)
                        .then_some(serial * 1000),
                    kind,
                },
                messages: vec![message],
            })
            .unwrap();
    };
    let prefix = |serial| {
        Some(ObservedInputWatermark {
            source_epoch: 1,
            serial,
        })
    };
    send(
        &session,
        1,
        ObservedInputKind::DeviceAdded,
        InputMessage::PointerDevices {
            request: None,
            inventory: Default::default(),
            error: None,
        },
    );
    session.runtime.apply_input();
    session.await_desktop_answers();
    assert_eq!(session.runtime.input_consumption.watermark(), prefix(1));
    let moved = session
        .runtime
        .model
        .set_pointer_absolute(320.0, 200.0)
        .unwrap();
    send(
        &session,
        2,
        ObservedInputKind::PointerMotion,
        InputMessage::PointerMoved {
            moved: Some(moved),
            relative: None,
            time: 2,
        },
    );
    session.runtime.apply_input();
    assert!(session.runtime.desktop_motion_owed);
    assert_eq!(session.runtime.input_consumption.watermark(), prefix(1));
    let pending = session.submit_render(OUTPUT);
    assert!(observed(&session).completed.is_none());
    session.runtime.flush_pending_desktop_motion();
    // The motion is on its way to the generation; its receipt settles with
    // the answer, which the broker never waits for and this test does.
    assert_eq!(session.runtime.input_consumption.watermark(), prefix(1));
    session.await_desktop_answers();
    assert_eq!(session.runtime.input_consumption.watermark(), prefix(2));
    let previous = session.complete_render(pending);
    assert_eq!(previous.identity.consumed_input, prefix(1));
    assert!(previous.identity.generation_motion_pending);
    assert_observed(&session, &previous);
    let current = session.render_output(OUTPUT);
    assert_eq!(current.identity.consumed_input, prefix(2));
    assert!(!current.identity.generation_motion_pending);
    assert_observed(&session, &current);
}

#[test]
fn rendered_inlay_commits_are_recorded_and_excluded_when_the_shell_hides_them() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client, _window) = start();
    session.move_pointer(point(10.0, 300.0));
    let mut tray = session.connect_as(ProbeIdentity::new("mutator", 1));
    let icon = tray.offer_inlay(&mut session, "tray_icon");
    let (width, height) = tray.state.inlays[icon].size.unwrap();
    tray.draw_inlay_rgba(&mut session, icon, &GREEN.repeat((width * height) as usize));
    let snapshot = session.runtime.wayland.inlay_snapshots().remove(0);
    let placement = session.runtime.wayland.inlays[0].placement.unwrap();
    let shown = session.render_output(OUTPUT);
    assert_eq!(
        shown.pixel((placement.x + 2) as u32, (placement.y + 2) as u32),
        GREEN
    );
    assert!(shown
        .surfaces
        .iter()
        .any(|commit| commit.surface == snapshot.surface));
    session.chord(&[keys::LEFT_META], keys::L);
    let hidden = session.render_output(OUTPUT);
    assert!(!hidden
        .surfaces
        .iter()
        .any(|commit| commit.surface == snapshot.surface));
    assert_ne!(
        hidden.pixel((placement.x + 2) as u32, (placement.y + 2) as u32),
        GREEN
    );
}

#[test]
fn a_magnified_display_shows_the_picture_around_the_pointer_enlarged() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let size = rectangle(&client, window);
    let mut pixels = RED.repeat((size.width * size.height) as usize);
    paint(
        &mut pixels,
        size.width,
        Rect {
            x: size.width / 2,
            width: size.width - size.width / 2,
            ..size
        },
        BLUE,
    );
    client.draw_rgba(&mut session, window, &pixels);
    let content = session.client_rectangle(session.window_id("Painted client"));
    let (middle_x, middle_y) = (
        content.x + content.width / 2,
        content.y + content.height / 2,
    );
    assert!(
        content.x >= 20 && content.right() + 20 <= 800,
        "the window stands clear of the display's edges: {content:?}"
    );
    session.move_pointer(point(f64::from(middle_x), f64::from(middle_y)));
    let left_of_window = (content.x - 10) as u32;
    let right_of_window = (content.right() + 9) as u32;
    let row = middle_y as u32;

    let plain = session.render_output(OUTPUT);
    assert_ne!(
        plain.pixel(left_of_window, row),
        RED,
        "beside the window is the desktop"
    );
    assert_ne!(plain.pixel(right_of_window, row), BLUE);

    // Super+Alt+8. At 200 % a point d pixels from the pointer on the screen
    // shows the picture d / 2 from it, so the window's halves now reach past
    // where its edges stood.
    session.chord(&[keys::LEFT_META, keys::ALT], 9);
    let magnified = session.render_output(OUTPUT);
    assert_eq!(magnified.pixel(left_of_window, row), RED);
    assert_eq!(magnified.pixel(right_of_window, row), BLUE);
    assert_eq!(
        (magnified.identity.width, magnified.identity.height),
        (800, 600),
        "the display is still filled exactly"
    );

    session.chord(&[keys::LEFT_META, keys::ALT], 9);
    let restored = session.render_output(OUTPUT);
    assert_eq!(
        restored.pixel(left_of_window, row),
        plain.pixel(left_of_window, row)
    );
}

#[test]
fn a_fixed_window_capture_follows_moves_and_keeps_retained_chrome_in_its_initial_grid() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    client.draw_solid(&mut session, window, RED);
    let id = session.window_id("Painted client");
    let content = session.client_rectangle(id);
    let outer = session.window_record(id).rectangle;
    let chrome_rect = Rect {
        x: outer.x,
        y: outer.y,
        width: outer.width,
        height: 8,
    };
    let chrome = [SolidSceneElement {
        rectangle: SceneRect::from_logical(chrome_rect),
        rgba: BLUE,
        pointer_opaque: true,
    }];
    let bare = session.runtime.window_capture_pixels(id, content).unwrap();
    let framed = session
        .runtime
        .application_window_capture_pixels(id, outer, &chrome)
        .unwrap();
    assert_eq!(&framed.2[..4], &BLUE);
    for moved in [(120, 50), (-70, 35)] {
        let record = window_record_mut(&mut session, id);
        record.rectangle.x += moved.0;
        record.rectangle.y += moved.1;
        assert_eq!(
            session.runtime.window_capture_pixels(id, content).unwrap(),
            bare
        );
        assert_eq!(
            session
                .runtime
                .application_window_capture_pixels(id, outer, &chrome)
                .unwrap(),
            framed
        );
    }
    window_record_mut(&mut session, id).rectangle.width += 1;
    assert!(session
        .runtime
        .application_window_capture_pixels(id, outer, &chrome)
        .is_err());
}

#[test]
fn set_desync_releases_the_committed_picture_and_frame_but_leaves_uncommitted_state_pending() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let root = client.window_surface(window);
    client.draw_solid(&mut session, window, BLUE);
    let (child, role) = add_subsurface(&client, &root, false);
    client.frame_on_surface(&child, window);
    client.paint_whole_surface(&child, (20, 20), &RED.repeat(400));
    session.roundtrip(&mut client);
    let id = session.window_id("Painted client");
    let content = session.client_rectangle(id);
    let callbacks = client.state.windows[window].frames_done;
    assert_eq!(at(&session.render_output(OUTPUT), content, 10, 10), BLUE);
    client.attach_whole_surface(&child, (30, 30), &GREEN.repeat(900));
    role.set_desync();
    session.roundtrip(&mut client);
    // The previous presentation visited this tree at the current clock
    // instant. Present its released commit on the next refresh, as a live
    // output does, before waiting for the callback's actual delivery.
    session.advance_a_frame();
    let released = session.render_output(OUTPUT);
    assert_eq!(at(&released, content, 10, 10), RED);
    assert_eq!(
        at(&released, content, 25, 25),
        BLUE,
        "the later, uncommitted buffer is untouched"
    );
    wait_for_frame_callback(
        &mut session,
        &mut client,
        window,
        callbacks,
        "the released subsurface's frame callback",
    );
    role.set_desync();
    session.roundtrip(&mut client);
    session.advance_a_frame();
    session.render_output(OUTPUT);
    session.roundtrip(&mut client);
    assert_eq!(
        client.state.windows[window].frames_done,
        callbacks + 1,
        "a mode change creates no commit or callback"
    );
    child.commit();
    session.roundtrip(&mut client);
    assert_eq!(at(&session.render_output(OUTPUT), content, 25, 25), GREEN);
}

#[test]
fn inherited_synchronization_releases_desynchronized_descendants_and_stops_at_sync_children() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let root = client.window_surface(window);
    let (parent, parent_role) = add_subsurface(&client, &root, false);
    client.paint_whole_surface(&parent, (100, 100), &BLUE.repeat(10_000));
    let (child, child_role) = add_subsurface(&client, &parent, true);
    client.paint_whole_surface(&child, (60, 60), &RED.repeat(3600));
    let (grandchild, _grandchild_role) = add_subsurface(&client, &child, true);
    client.paint_whole_surface(&grandchild, (20, 20), &GREEN.repeat(400));
    let (synchronized, synchronized_role) = add_subsurface(&client, &parent, false);
    synchronized_role.set_position(70, 0);
    client.paint_whole_surface(&synchronized, (20, 20), &GREEN.repeat(400));
    session.roundtrip(&mut client);
    let content = session.client_rectangle(session.window_id("Painted client"));
    let before = session.render_output(OUTPUT);
    child_role.set_desync();
    session.roundtrip(&mut client);
    assert_eq!(
        session.render_output(OUTPUT).pixels,
        before.pixels,
        "a synchronized ancestor keeps the child synchronized"
    );
    parent_role.set_desync();
    session.roundtrip(&mut client);
    let released = session.render_output(OUTPUT);
    assert_eq!(at(&released, content, 10, 10), GREEN);
    assert_eq!(at(&released, content, 30, 30), RED);
    assert_eq!(
        at(&released, content, 75, 10),
        BLUE,
        "explicitly synchronized children retain their state"
    );
    parent.commit();
    session.roundtrip(&mut client);
    assert_eq!(at(&session.render_output(OUTPUT), content, 75, 10), GREEN);
}

#[test]
fn set_desync_queues_an_acquire_blocked_commit_until_its_existing_barrier_releases() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let root = client.window_surface(window);
    let (child, role) = add_subsurface(&client, &root, false);
    session.roundtrip(&mut client);
    let id = session.window_id("Painted client");
    let server_child = server_subsurface(&session, &child);
    let barrier = compositor::Barrier::new(false);
    compositor::add_blocker(&server_child, barrier.clone());
    client.frame_on_surface(&child, window);
    client.paint_whole_surface(&child, (20, 20), &GREEN.repeat(400));
    role.set_desync();
    session.roundtrip(&mut client);
    let callbacks = client.state.windows[window].frames_done;
    let content = session.client_rectangle(id);
    let before = session.render_output(OUTPUT);
    assert_ne!(at(&before, content, 10, 10), GREEN);
    session.roundtrip(&mut client);
    assert_eq!(client.state.windows[window].frames_done, callbacks);
    release_barrier(&mut session, &server_child, &barrier);
    session.advance_a_frame();
    let released = session.render_output(OUTPUT);
    assert_eq!(at(&released, content, 10, 10), GREEN);
    wait_for_frame_callback(
        &mut session,
        &mut client,
        window,
        callbacks,
        "the unblocked subsurface's frame callback",
    );
}

#[test]
fn metadata_only_commits_change_retained_buffer_scale_transform_geometry_and_pixels() {
    seeddesk_test_seal::seal_test!();
    use ::wayland_client::protocol::wl_output::Transform as ClientTransform;
    use smithay::backend::renderer::utils::with_renderer_surface_state;
    use smithay::reexports::wayland_server::Resource;
    let (mut session, mut client, window) = start();
    let root = client.window_surface(window);
    client.draw_solid(&mut session, window, BLUE);
    let (child, _role) = add_subsurface(&client, &root, true);
    let mut pixels = RED.repeat(80 * 40);
    paint(
        &mut pixels,
        80,
        Rect {
            x: 40,
            y: 0,
            width: 40,
            height: 40,
        },
        GREEN,
    );
    client.paint_whole_surface(&child, (80, 40), &pixels);
    session.roundtrip(&mut client);
    let content = session.client_rectangle(session.window_id("Painted client"));
    let server_child = server_subsurface(&session, &child);
    let original =
        with_renderer_surface_state(&server_child, |state| state.buffer().unwrap().id()).unwrap();
    let frame = session.render_output(OUTPUT);
    assert_eq!(at(&frame, content, 10, 10), RED);
    assert_eq!(at(&frame, content, 60, 10), GREEN);
    for (transform, expected_size, first, second) in [
        (ClientTransform::Normal, (40, 20), RED, GREEN),
        (ClientTransform::_90, (20, 40), RED, GREEN),
        (ClientTransform::Normal, (40, 20), RED, GREEN),
        (ClientTransform::_180, (40, 20), GREEN, RED),
    ] {
        child.set_buffer_scale(2);
        child.set_buffer_transform(transform);
        child.commit();
        session.roundtrip(&mut client);
        with_renderer_surface_state(&server_child, |state| {
            assert_eq!(state.surface_size().unwrap(), expected_size.into());
            assert_eq!(
                state.buffer().unwrap().id(),
                original,
                "metadata reuses the attached buffer"
            );
        })
        .unwrap();
        session.advance_a_frame();
        let frame = session.render_output(OUTPUT);
        assert_eq!(at(&frame, content, 5, 5), first);
        let (x, y) = if transform == ClientTransform::_90 {
            (5, 30)
        } else {
            (30, 5)
        };
        assert_eq!(at(&frame, content, x, y), second);
        assert_eq!(at(&frame, content, expected_size.0 + 5, 5), BLUE);
        assert_eq!(at(&frame, content, 5, expected_size.1 + 5), BLUE);
    }
}

macro_rules! parent_commit_case {
    ($name:ident, $committed:literal, $blocked:literal) => {
        #[test]
        fn $name() {
            seeddesk_test_seal::seal_test!();
            parent_commit_preserves_pending($committed, $blocked);
        }
    };
}
parent_commit_case!(
    parent_commit_preserves_uncommitted_child_edits,
    false,
    false
);
parent_commit_case!(
    parent_commit_preserves_uncommitted_child_edits_with_barrier,
    false,
    true
);
parent_commit_case!(
    parent_commit_applies_committed_child_without_consuming_pending_edits,
    true,
    false
);
parent_commit_case!(
    parent_commit_waits_for_committed_child_barrier_without_consuming_pending_edits,
    true,
    true
);

fn parent_commit_preserves_pending(committed: bool, blocked: bool) {
    let (mut session, mut client, window) = start();
    let root = client.window_surface(window);
    client.draw_solid(&mut session, window, BLUE);
    let (child, role) = add_subsurface(&client, &root, false);
    session.roundtrip(&mut client);
    let content = session.client_rectangle(session.window_id("Painted client"));
    let server_child = server_subsurface(&session, &child);
    let barrier = compositor::Barrier::new(false);
    let callbacks = client.state.windows[window].frames_done;
    if committed {
        if blocked {
            compositor::add_blocker(&server_child, barrier.clone());
        }
        client.frame_on_surface(&child, window);
        client.paint_whole_surface(&child, (20, 20), &RED.repeat(400));
    }
    client.frame_on_surface(&child, window);
    client.attach_whole_surface(&child, (30, 30), &GREEN.repeat(900));
    role.set_position(40, 0);
    root.commit();
    session.roundtrip(&mut client);
    if committed && blocked {
        assert_eq!(at(&session.render_output(OUTPUT), content, 50, 10), BLUE);
        assert_eq!(client.state.windows[window].frames_done, callbacks);
        release_barrier(&mut session, &server_child, &barrier);
    }
    session.advance_a_frame();
    let frame = session.render_output(OUTPUT);
    assert_eq!(at(&frame, content, 10, 10), BLUE);
    assert_eq!(
        at(&frame, content, 50, 10),
        if committed { RED } else { BLUE }
    );
    assert_eq!(at(&frame, content, 65, 25), BLUE);
    session.roundtrip(&mut client);
    assert_eq!(
        client.state.windows[window].frames_done,
        callbacks + u64::from(committed)
    );
    child.commit();
    root.commit();
    session.roundtrip(&mut client);
    session.advance_a_frame();
    assert_eq!(at(&session.render_output(OUTPUT), content, 65, 25), GREEN);
    session.roundtrip(&mut client);
    assert_eq!(
        client.state.windows[window].frames_done,
        callbacks + u64::from(committed) + 1
    );
}

#[test]
fn a_superseding_unsubmitted_frame_discards_feedback_but_a_submitted_token_completes() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let root = client.window_surface(window);
    client.presentation_feedback(&root, 1);
    client.draw_solid(&mut session, window, BLUE);
    session.roundtrip(&mut client);
    let submitted = session.submit_render(OUTPUT);
    client.presentation_feedback(&root, 2);
    client.draw_solid(&mut session, window, RED);
    client.draw_solid(&mut session, window, GREEN);
    session.roundtrip(&mut client);
    assert_eq!(
        client
            .state
            .events
            .iter()
            .filter(|e| matches!(e, ProbeEvent::Discarded(2)))
            .count(),
        1
    );
    session.complete_render(submitted);
    session.roundtrip(&mut client);
    assert!(client
        .state
        .events
        .iter()
        .any(|e| matches!(e, ProbeEvent::Presented(1))));
    let content = session.client_rectangle(session.window_id("Painted client"));
    assert_eq!(at(&session.render_output(OUTPUT), content, 10, 10), GREEN);
    session.roundtrip(&mut client);
    assert!(!client
        .state
        .events
        .iter()
        .any(|e| matches!(e, ProbeEvent::Presented(2))));
}

/// Footage recorded with the pointer hidden composes frames without it, for
/// a film to draw its own, while each frame still says where it is.
#[test]
fn frames_composed_with_the_pointer_hidden_show_none_but_say_where_it_is() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    clear_desktop_shell(&mut session);
    let state = &mut session.runtime.wayland;
    state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
    state.desktop_appearance.cursor = vec![CursorSpan {
        dx: 0,
        dy: 0,
        width: 8 * SCENE_UNITS_PER_PIXEL,
        height: 8 * SCENE_UNITS_PER_PIXEL,
        rgba: [0, 255, 0, 255], // theme-ratchet: content
    }];
    state.desktop_scene.clear();
    state.desktop_scene_rasters.clear();
    state.desktop_scene_revision += 1;
    let point = point(400.0, 300.0);
    session.move_pointer(point);
    let shown = session.render_output(OUTPUT);
    assert_eq!(shown.pixel(403, 303), [0, 255, 0, 255]); // theme-ratchet: content
    session.show_pointer_in_frames(false);
    let hidden = session.render_output(OUTPUT);
    assert_eq!(hidden.pixel(403, 303), [0, 0, 0, 255]); // theme-ratchet: content
    assert_eq!(hidden.identity.rendered_pointer, point);
    session.show_pointer_in_frames(true);
    let again = session.render_output(OUTPUT);
    assert_eq!(again.pixel(403, 303), [0, 255, 0, 255]); // theme-ratchet: content
}

/// A swinging pointer is drawn turned about its hotspot once the hand has
/// carried it — trailing behind the way it was carried, the hotspot where it
/// was — and drawn exactly as declared while the session's effects are off.
#[test]
fn a_carried_swinging_pointer_is_drawn_trailing_about_its_hotspot() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{CursorSwing, CursorSwingLink, CursorSwingPhysics};
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    // The desktop answers every motion with its own pointer, which does not
    // swing; the test's pointer is laid over each answer before it is drawn.
    let declare = |session: &mut HeadlessSession| {
        clear_desktop_shell(session);
        let state = &mut session.runtime.wayland;
        state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
        // A bar four pixels wide hanging twenty pixels below the hotspot.
        state.desktop_appearance.cursor = (0..20)
            .map(|row| CursorSpan {
                dx: 0,
                dy: row * SCENE_UNITS_PER_PIXEL,
                width: 4 * SCENE_UNITS_PER_PIXEL,
                height: SCENE_UNITS_PER_PIXEL,
                rgba: [0, 255, 0, 255], // theme-ratchet: content
            })
            .collect();
        state.desktop_appearance.cursor_swing = Some(CursorSwing {
            links: vec![CursorSwingLink::new(20, [0, 0])],
            end: [2 * SCENE_UNITS_PER_PIXEL, 20 * SCENE_UNITS_PER_PIXEL],
            physics: CursorSwingPhysics {
                mass_permille: 1000,
                stiffness: 100,
                drag_permille: 5000,
                gravity: 0,
                press_spin: 0,
                wheel_spin: 0,
                bounce: false,
                joint_friction_permille: 0,
                time_scale_permille: 1_000,
                length_scale_permille: 1_000,
            },
        });
        state.desktop_scene.clear();
        state.desktop_scene_rasters.clear();
        state.desktop_scene_revision += 1;
    };
    let green = |frame: &SoftwareFrame, left: u32, right: u32| -> usize {
        (270..330)
            .flat_map(|y| (left..right).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let [red, green, _, _] = frame.pixel(*x, *y);
                green > 200 && red < 60
            })
            .count()
    };
    session.move_pointer(point(50.0, 300.0));
    declare(&mut session);
    let resting = session.render_output(OUTPUT);
    assert_eq!(resting.pixel(51, 315), [0, 255, 0, 255]); // theme-ratchet: content
                                                          // Carried right at a steady pace for long enough that the swing the
                                                          // start gave it has died down to where the air holds it.
    for step in 1..=150 {
        session.advance(Duration::from_millis(8));
        session.move_pointer(point(50.0 + f64::from(step) * 4.0, 300.0));
        declare(&mut session);
        session.render_output(OUTPUT);
    }
    let swung = session.render_output(OUTPUT);
    // Carried right, the bar trails to the left of its hotspot at 650.
    assert!(
        green(&swung, 620, 647) > 20,
        "no bar left of the hotspot, turned {:?}",
        session.runtime.wayland.cursor_swing.turns(),
    );
    assert!(
        green(&swung, 650, 654) < 20,
        "the bar still hangs straight down"
    );
    session.runtime.effects_disabled = true;
    session.advance(Duration::from_millis(8));
    let still = session.render_output(OUTPUT);
    assert_eq!(still.pixel(651, 315), [0, 255, 0, 255]); // theme-ratchet: content
}

/// Verifies the companion appears beside the pointer, climbs onto its shoulder at rest, is omitted
/// from captures, and vanishes when `effects_disabled` is set. Saves `companion-beside.png` and
/// `companion-sitting.png` when `SEEDDESK_APP_FRAME_DIR` is set.
#[test]
fn the_pointer_companion_is_drawn_live_but_never_captured() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::CursorCompanion;
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let declare = |session: &mut HeadlessSession| {
        clear_desktop_shell(session);
        let state = &mut session.runtime.wayland;
        state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
        state.desktop_appearance.cursor = DesktopAppearance::default().cursor;
        state.desktop_appearance.cursor_companion = Some(CursorCompanion {
            size_percent: 100,
            seat: Some([12 * SCENE_UNITS_PER_PIXEL, 10 * SCENE_UNITS_PER_PIXEL]),
        });
        state.desktop_scene.clear();
        state.desktop_scene_rasters.clear();
        state.desktop_scene_revision += 1;
    };
    // The creature's light seed colour, which nothing else on this desktop
    // wears.
    let seed = |frame: &SoftwareFrame, left: u32, top: u32, right: u32, bottom: u32| {
        (top..bottom)
            .flat_map(|y| (left..right).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let [red, green, blue, _] = frame.pixel(*x, *y);
                red > 230 && (200..235).contains(&green) && (150..185).contains(&blue)
            })
            .count()
    };
    let keep = |frame: &SoftwareFrame, label: &str| {
        if let Some(directory) = std::env::var_os("SEEDDESK_APP_FRAME_DIR") {
            let directory = std::path::Path::new(&directory);
            std::fs::create_dir_all(directory).unwrap();
            let png =
                crate::png::encode_rgba(frame.identity.width, frame.identity.height, &frame.pixels)
                    .unwrap();
            seeddesk_atomic_file::write(directory.join(format!("{label}.png")), png).unwrap();
        }
    };
    session.move_pointer(point(400.0, 300.0));
    declare(&mut session);
    let beside = session.render_output(OUTPUT);
    keep(&beside, "companion-beside");
    // It stands down and to the left of the tip, feet at (383, 334).
    assert!(seed(&beside, 366, 300, 400, 336) > 150);
    assert_eq!(
        session.runtime.shown_cursor(),
        DesktopAppearance::default().cursor,
        "a capture shows the pointer without its companion"
    );
    // The pointer rests: the creature hops up onto its shoulder.
    for _ in 0..70 {
        session.advance(Duration::from_millis(100));
        declare(&mut session);
        session.render_output(OUTPUT);
    }
    assert!(session.runtime.wayland.cursor_companion.sitting());
    let sitting = session.render_output(OUTPUT);
    keep(&sitting, "companion-sitting");
    assert!(seed(&sitting, 400, 280, 430, 312) > 150);
    assert!(seed(&sitting, 366, 300, 400, 336) < 10);
    // The arrow's tip and its left edge stay clear.
    assert_eq!(sitting.pixel(401, 305), beside.pixel(401, 305));
    session.runtime.effects_disabled = true;
    session.advance(Duration::from_millis(8));
    let away = session.render_output(OUTPUT);
    assert_eq!(seed(&away, 360, 270, 440, 340), 0);
}

/// What a client's damage means in its buffer's own pixels: scaled, cropped
/// and rounded outwards, and nothing at all where that is not exact or too
/// far back.
#[test]
fn client_shm_damage_reaches_every_buffer_pixel_it_means_or_is_unknown() {
    seeddesk_test_seal::seal_test!();
    use ::wayland_client::protocol::{wl_output::Transform as ClientTransform, wl_shm, wl_surface};
    use rendering::client_shm_damage::ClientShmDamage;
    use seeddesk_core::pixel_region::PixelRect;
    use smithay::backend::renderer::utils::with_renderer_surface_state;
    use smithay::reexports::wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;

    let (mut session, mut client, window) = start();
    let root = client.window_surface(window);
    let (child, _role) = add_subsurface(&client, &root, true);
    let viewporter: WpViewporter = client.bind_global("wp_viewporter", 1);
    let viewport = viewporter.get_viewport(&child, &client.handle(), ());
    session.roundtrip(&mut client);
    let server_child = server_subsurface(&session, &child);
    let mut commit = |size: (i32, i32), damage: &dyn Fn(&wl_surface::WlSurface)| {
        let (buffer, _file) = client.blank_buffer(size, wl_shm::Format::Xrgb8888);
        child.attach(Some(&buffer), 0, 0);
        damage(&child);
        child.commit();
        session.roundtrip(&mut client);
    };
    let position = || {
        with_renderer_surface_state(&server_child, |state| {
            state.current_commit().distance(Some(0.into())).unwrap() as u64
        })
        .unwrap()
    };
    let since = |commit: u64| {
        with_renderer_surface_state(&server_child, |state| {
            ClientShmDamage::of(&server_child, state).since(commit)
        })
        .unwrap()
    };
    let whole = |surface: &wl_surface::WlSurface| surface.damage_buffer(0, 0, i32::MAX, i32::MAX);

    commit((80, 40), &whole);
    let start = position();
    assert_eq!(since(start), Some(Vec::new()));
    commit((80, 40), &|surface| surface.damage_buffer(3, 4, 5, 6));
    assert_eq!(since(start), Some(vec![PixelRect::new(3, 4, 5, 6)]));
    // Every commit since, whichever way it states its damage, cut at the edge.
    commit((80, 40), &|surface| {
        surface.damage(70, 30, 20, 20);
        surface.damage(0, 0, 1, 1);
    });
    let mut missed = since(start).unwrap();
    missed.sort_by_key(|rect| (rect.x, rect.y));
    assert_eq!(
        missed,
        [
            PixelRect::new(0, 0, 1, 1),
            PixelRect::new(3, 4, 5, 6),
            PixelRect::new(70, 30, 10, 10)
        ]
    );

    let before = position();
    commit((80, 40), &|surface| {
        surface.set_buffer_scale(2);
        surface.damage(3, 4, 5, 6);
    });
    assert_eq!(since(before), Some(vec![PixelRect::new(6, 8, 10, 12)]));
    // Half a logical pixel is no place to count from.
    let before = position();
    commit((82, 42), &|surface| surface.damage(3, 4, 5, 6));
    assert!(since(before).is_some());
    commit((81, 42), &|surface| surface.damage(3, 4, 5, 6));
    assert_eq!(since(before), None);

    // Cropped and stretched: whole buffer pixels around what it covers.
    let before = position();
    commit((80, 40), &|surface| {
        surface.set_buffer_scale(1);
        viewport.set_source(10.5, 2.25, 20.0, 10.0);
        viewport.set_destination(40, 20);
        surface.damage(1, 1, 3, 3);
    });
    assert_eq!(since(before), Some(vec![PixelRect::new(11, 2, 2, 3)]));

    // Turned, which damage is not told apart for.
    let before = position();
    commit((80, 40), &|surface| {
        viewport.set_source(-1.0, -1.0, -1.0, -1.0);
        viewport.set_destination(-1, -1);
        surface.set_buffer_transform(ClientTransform::_90);
        surface.damage(1, 1, 3, 3);
    });
    assert_eq!(since(before), None);
    commit((80, 40), &|surface| {
        surface.set_buffer_transform(ClientTransform::Normal);
        whole(surface);
    });

    // Further back than the history reaches, and before the surface showed
    // nothing for a while.
    let before = position();
    for _ in 0..4 {
        commit((80, 40), &|surface| surface.damage_buffer(1, 1, 1, 1));
    }
    assert!(since(before).is_some());
    commit((80, 40), &|surface| surface.damage_buffer(1, 1, 1, 1));
    assert_eq!(since(before), None);
    let before = position();
    child.attach(None, 0, 0);
    child.commit();
    commit((80, 40), &|surface| surface.damage_buffer(1, 1, 1, 1));
    assert_eq!(since(before), None);
    // Nor does a later surface stand before an earlier one.
    assert_eq!(since(position() + 1), None);
}

/// The spans of a bar `width` by `height` pixels whose top-left corner is
/// the hotspot, in `rgba`.
fn bar_cursor(width: i32, height: i32, rgba: [u8; 4]) -> Vec<CursorSpan> {
    (0..height)
        .map(|row| CursorSpan {
            dx: 0,
            dy: row * SCENE_UNITS_PER_PIXEL,
            width: width * SCENE_UNITS_PER_PIXEL,
            height: SCENE_UNITS_PER_PIXEL,
            rgba,
        })
        .collect()
}

/// How many pixels of `frame` in the box from `left`, `top` to `right`,
/// `bottom` are close to pure `channel` (0 red, 1 green, 2 blue).
fn pure_pixels(
    frame: &SoftwareFrame,
    (left, top, right, bottom): (u32, u32, u32, u32),
    channel: usize,
) -> usize {
    (top..bottom)
        .flat_map(|y| (left..right).map(move |x| (x, y)))
        .filter(|(x, y)| {
            let pixel = frame.pixel(*x, *y);
            pixel[channel] > 180 && (0..3).all(|other| other == channel || pixel[other] < 90)
        })
        .count()
}

/// A pointer that does not swing, left alone, tilts over about its hotspot
/// and breathes "Zzz"; the first motion wakes it and it stands upright again
/// a moment later, with the "Zzz" gone at once.
#[test]
fn a_pointer_left_alone_tilts_over_breathes_zzz_and_wakes_at_a_touch() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::CursorSleep;
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    // The desktop answers with its own pointer, which does not sleep; the
    // test's pointer is laid over each answer before it is drawn.
    let declare = |session: &mut HeadlessSession| {
        clear_desktop_shell(session);
        let state = &mut session.runtime.wayland;
        state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
        state.desktop_appearance.cursor = bar_cursor(4, 20, [0, 255, 0, 255]); // theme-ratchet: content
        state.desktop_appearance.cursor_swing = None;
        state.desktop_appearance.cursor_sleep = Some(CursorSleep {
            after_ms: 1_000,
            fall_ms: 1_000,
            // A quarter turn clockwise: the bar ends up pointing left.
            tilt_mrad: 1_571,
            sag_gravity: 0,
            zzz: true,
            zzz_rgba: [0, 0, 255, 255], // theme-ratchet: content
        });
        state.desktop_scene.clear();
        state.desktop_scene_rasters.clear();
        state.desktop_scene_revision += 1;
    };
    declare(&mut session);
    // The pointer starts where it is put below, so it is carried there from
    // elsewhere: that motion is what the idle clock starts from.
    session.move_pointer(point(100.0, 100.0));
    session.move_pointer(point(400.0, 300.0));
    declare(&mut session);
    let awake = session.render_output(OUTPUT);
    assert_eq!(awake.pixel(401, 315), [0, 255, 0, 255]); // theme-ratchet: content
    assert_eq!(
        pure_pixels(&awake, (400, 240, 460, 300), 2),
        0,
        "no Zzz yet"
    );

    session.advance(Duration::from_millis(2_500));
    declare(&mut session);
    let asleep = session.render_output(OUTPUT);
    assert!(
        pure_pixels(&asleep, (380, 297, 400, 305), 1) > 20,
        "the bar has not tilted over to the left of its hotspot: {:?}",
        session.runtime.wayland.cursor_fun,
    );
    assert_eq!(pure_pixels(&asleep, (398, 306, 406, 320), 1), 0);
    assert!(
        pure_pixels(&asleep, (400, 240, 460, 300), 2) > 0,
        "no Zzz rise from the sleeping pointer"
    );

    session.move_pointer(point(401.0, 300.0));
    declare(&mut session);
    let waking = session.render_output(OUTPUT);
    assert_eq!(
        pure_pixels(&waking, (400, 240, 460, 300), 2),
        0,
        "the Zzz are gone the moment it wakes"
    );
    session.advance(Duration::from_millis(400));
    declare(&mut session);
    let upright = session.render_output(OUTPUT);
    assert_eq!(upright.pixel(402, 315), [0, 255, 0, 255]); // theme-ratchet: content

    session.runtime.effects_disabled = true;
    session.advance(Duration::from_millis(2_500));
    declare(&mut session);
    let switched_off = session.render_output(OUTPUT);
    assert_eq!(switched_off.pixel(402, 315), [0, 255, 0, 255]); // theme-ratchet: content
    assert_eq!(pure_pixels(&switched_off, (400, 240, 460, 300), 2), 0);
}

/// A swinging pointer falling asleep is drawn round until it hangs from its
/// hotspot, even with a spring holding it up; woken, it springs up again at
/// once.
#[test]
fn a_swinging_pointer_sags_as_it_falls_asleep_and_springs_up_when_it_wakes() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{CursorSleep, CursorSwing, CursorSwingLink, CursorSwingPhysics};
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let declare = |session: &mut HeadlessSession| {
        clear_desktop_shell(session);
        let state = &mut session.runtime.wayland;
        state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
        state.desktop_appearance.cursor = bar_cursor(20, 3, [0, 255, 0, 255]); // theme-ratchet: content
        state.desktop_appearance.cursor_swing = Some(CursorSwing {
            links: vec![CursorSwingLink::new(3, [0, 0])],
            end: [10 * SCENE_UNITS_PER_PIXEL, SCENE_UNITS_PER_PIXEL],
            physics: CursorSwingPhysics {
                mass_permille: 1000,
                stiffness: 300,
                drag_permille: 5000,
                gravity: 0,
                press_spin: 0,
                wheel_spin: 0,
                bounce: false,
                joint_friction_permille: 0,
                time_scale_permille: 1_000,
                length_scale_permille: 1_000,
            },
        });
        state.desktop_appearance.cursor_sleep = Some(CursorSleep {
            // Long enough that the woken pointer has sprung back up before it
            // could fall asleep again.
            after_ms: 3_000,
            fall_ms: 1_000,
            // As far as its weight, ten pixels right and one down, turns
            // to hang straight below the hotspot.
            tilt_mrad: 1_471,
            sag_gravity: 1_500,
            zzz: false,
            zzz_rgba: [0, 0, 255, 255], // theme-ratchet: content
        });
        state.desktop_scene.clear();
        state.desktop_scene_rasters.clear();
        state.desktop_scene_revision += 1;
    };
    let frames = |session: &mut HeadlessSession, frames: u32| {
        for _ in 0..frames {
            session.advance(Duration::from_millis(20));
            declare(session);
            session.render_output(OUTPUT);
        }
        session.render_output(OUTPUT)
    };
    declare(&mut session);
    // The pointer starts where it is put below, so it is carried there from
    // elsewhere: that motion is what the idle clock starts from.
    session.move_pointer(point(100.0, 100.0));
    session.move_pointer(point(400.0, 300.0));
    declare(&mut session);
    let awake = frames(&mut session, 10);
    assert_eq!(awake.pixel(415, 301), [0, 255, 0, 255]); // theme-ratchet: content

    let asleep = frames(&mut session, 250);
    assert!(
        pure_pixels(&asleep, (398, 308, 404, 320), 1) > 10,
        "the bar does not hang below its hotspot, turned {:?}: {:?}",
        session.runtime.wayland.cursor_swing.turns(),
        session.runtime.wayland.cursor_fun,
    );
    assert_eq!(pure_pixels(&asleep, (410, 299, 420, 303), 1), 0);

    session.move_pointer(point(400.0, 300.0 + 1.0));
    declare(&mut session);
    let woken = frames(&mut session, 75);
    assert!(
        pure_pixels(&woken, (410, 300, 420, 304), 1) > 10,
        "the bar has not sprung back up, turned {:?}",
        session.runtime.wayland.cursor_swing.turns(),
    );
}

/// The Keimling falls asleep with the pointer, long before it would doze off
/// by itself, and wakes when the pointer does.
#[test]
fn the_keimling_falls_asleep_with_the_pointer_and_wakes_with_it() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{CursorCompanion, CursorSleep};
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let declare = |session: &mut HeadlessSession| {
        clear_desktop_shell(session);
        let state = &mut session.runtime.wayland;
        state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
        state.desktop_appearance.cursor = DesktopAppearance::default().cursor;
        state.desktop_appearance.cursor_companion = Some(CursorCompanion {
            size_percent: 100,
            seat: None,
        });
        state.desktop_appearance.cursor_sleep = Some(CursorSleep {
            after_ms: 1_000,
            fall_ms: 1_000,
            tilt_mrad: 785,
            sag_gravity: 0,
            zzz: true,
            zzz_rgba: [0, 0, 255, 255], // theme-ratchet: content
        });
        state.desktop_scene.clear();
        state.desktop_scene_rasters.clear();
        state.desktop_scene_revision += 1;
    };
    let frames = |session: &mut HeadlessSession, frames: u32| {
        for _ in 0..frames {
            session.advance(Duration::from_millis(50));
            declare(session);
            session.render_output(OUTPUT);
        }
    };
    declare(&mut session);
    session.move_pointer(point(100.0, 100.0));
    session.move_pointer(point(400.0, 300.0));
    declare(&mut session);
    frames(&mut session, 10);
    assert!(!session.runtime.wayland.cursor_companion.sleeping());
    // Four seconds in, the pointer is fast asleep; the Keimling by itself
    // would not doze for minutes.
    frames(&mut session, 70);
    assert!(
        session.runtime.wayland.cursor_companion.sleeping(),
        "the Keimling stays awake beside the sleeping pointer"
    );
    session.move_pointer(point(410.0, 300.0));
    declare(&mut session);
    frames(&mut session, 4);
    assert!(
        !session.runtime.wayland.cursor_companion.sleeping(),
        "the Keimling sleeps on once the pointer woke"
    );
}

/// A dizzy spell circles stars above the pointer's tip, wherever the pointer
/// goes, and the Keimling staggers with it; the spell runs out, and the
/// session's switch for screen effects takes the stars away.
#[test]
fn a_dizzy_pointer_has_stars_circling_its_tip_and_the_keimling_staggers() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{CursorCompanion, CursorDizzy};
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let declare = |session: &mut HeadlessSession| {
        clear_desktop_shell(session);
        let state = &mut session.runtime.wayland;
        state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
        state.desktop_appearance.cursor = bar_cursor(2, 4, [0, 255, 0, 255]); // theme-ratchet: content
        state.desktop_appearance.cursor_companion = Some(CursorCompanion {
            size_percent: 100,
            seat: None,
        });
        state.desktop_appearance.cursor_dizzy = Some(CursorDizzy {
            id: 1,
            duration_ms: 2_500,
            stars: 3,
            star_rgba: [255, 0, 0, 255], // theme-ratchet: content
        });
        state.desktop_scene.clear();
        state.desktop_scene_rasters.clear();
        state.desktop_scene_revision += 1;
        // The broker takes in the spell as it adopts a state naming it.
        session.runtime.cursor_fun_adopted();
    };
    let stars = |frame: &SoftwareFrame, x: u32, y: u32| {
        pure_pixels(frame, (x - 20, y - 14, x + 21, y + 4), 0)
    };
    session.move_pointer(point(100.0, 100.0));
    declare(&mut session);
    session.move_pointer(point(400.0, 300.0));
    declare(&mut session);
    // Frames as a display draws them, so the Keimling plays along.
    for _ in 0..12 {
        session.advance(Duration::from_millis(50));
        declare(&mut session);
        session.render_output(OUTPUT);
    }
    let dizzy = session.render_output(OUTPUT);
    assert!(stars(&dizzy, 400, 300) > 10, "no stars circle the tip");
    assert!(session.runtime.wayland.cursor_companion.staggering());
    session.move_pointer(point(600.0, 200.0));
    declare(&mut session);
    let carried = session.render_output(OUTPUT);
    assert!(stars(&carried, 600, 200) > 10);
    assert_eq!(stars(&carried, 400, 300), 0);
    session.runtime.effects_disabled = true;
    let switched_off = session.render_output(OUTPUT);
    assert_eq!(stars(&switched_off, 600, 200), 0);
    session.runtime.effects_disabled = false;
    session.advance(Duration::from_millis(2_500));
    declare(&mut session);
    let over = session.render_output(OUTPUT);
    assert_eq!(stars(&over, 600, 200), 0, "the spell has run out");
}

/// Playful cursor effects are drawn by the display holding the pointer rather than the render
/// daemon (letting the daemon draw omitted all dizzy stars). Displays without the pointer or with
/// effects disabled render nothing extra and keep the daemon.
#[test]
fn the_display_holding_a_dizzy_pointer_is_asked_for_its_stars() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::CursorDizzy;
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(400.0, 300.0));
    let at = crate::clock::behaviour();
    let display = Rect {
        x: 0,
        y: 0,
        width: 800,
        height: 600,
    };
    let beside = Rect { x: 800, ..display };
    let shown = |session: &HeadlessSession, display: Rect, at| {
        crate::compositor::cursor_fun::particles_on(
            &session.runtime.wayland,
            session.runtime.effects_disabled,
            session.runtime.model.pointer(),
            display,
            at,
        )
    };
    assert!(
        shown(&session, display, at).is_empty(),
        "no spell, no stars"
    );
    session.runtime.wayland.desktop_appearance.cursor_dizzy = Some(CursorDizzy {
        id: 1,
        duration_ms: 2_500,
        stars: 3,
        star_rgba: [255, 0, 0, 255], // theme-ratchet: content
    });
    session.runtime.cursor_fun_adopted();
    let mid_spell = at + Duration::from_millis(600);
    assert!(!shown(&session, display, mid_spell).is_empty());
    assert!(shown(&session, beside, mid_spell).is_empty());
    session.runtime.effects_disabled = true;
    assert!(shown(&session, display, mid_spell).is_empty());
}

fn declare_comet(session: &mut HeadlessSession, companion: bool) {
    use crate::desktop_protocol::{CursorComet, CursorCompanion};
    clear_desktop_shell(session);
    let state = &mut session.runtime.wayland;
    state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
    state.desktop_appearance.cursor = bar_cursor(2, 4, [0, 255, 0, 255]); // theme-ratchet: content
    state.desktop_appearance.cursor_companion = companion.then_some(CursorCompanion {
        size_percent: 100,
        seat: None,
    });
    state.desktop_appearance.cursor_comet = Some(CursorComet {
        tail_ms: 220,
        sparks: 30,
        cool_fire: [[255, 214, 140, 255], [255, 132, 40, 230], [196, 48, 12, 0]], // theme-ratchet: content
        hot_fire: [[255, 255, 236, 255], [255, 214, 96, 245], [255, 120, 30, 0]], // theme-ratchet: content
    });
    state.desktop_scene.clear();
    state.desktop_scene_rasters.clear();
    state.desktop_scene_revision += 1;
}

/// The pointer resting at (200, 300) for a second, then flicked right at
/// about three thousand pixels a second for `steps` frames of 8 ms, with
/// `seen` shown each frame; it stops at `200 + 25 * steps`.
fn flick(
    session: &mut HeadlessSession,
    companion: bool,
    steps: u32,
    mut seen: impl FnMut(&mut HeadlessSession, u32, SoftwareFrame),
) {
    session.move_pointer(point(100.0, 100.0));
    session.move_pointer(point(200.0, 300.0));
    declare_comet(session, companion);
    for _ in 0..20 {
        session.advance(Duration::from_millis(50));
        declare_comet(session, companion);
        session.render_output(OUTPUT);
    }
    let resting = session.render_output(OUTPUT);
    seen(session, 0, resting);
    for step in 1..=steps {
        session.advance(Duration::from_millis(8));
        session.move_pointer(point(200.0 + f64::from(step) * 25.0, 300.0));
        declare_comet(session, companion);
        let frame = session.render_output(OUTPUT);
        seen(session, step, frame);
    }
}

/// Fire on the dark desktop in the box from `left`, `top` to `right`,
/// `bottom`: anything bright with red in it, from the white-hot head to the
/// orange tail, which the green test pointer does not wear.
fn fire_pixels(frame: &SoftwareFrame, (left, top, right, bottom): (u32, u32, u32, u32)) -> usize {
    (top..bottom)
        .flat_map(|y| (left..right).map(move |x| (x, y)))
        .filter(|(x, y)| frame.pixel(*x, *y)[0] > 180)
        .count()
}

/// A flick of the pointer leaves a glowing tail behind its tip and nothing
/// ahead of it; at rest, and once the tail has cooled, nothing at all.
#[test]
fn a_flicked_pointer_trails_a_comet_tail_behind_its_tip() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let mut tail = None;
    flick(&mut session, false, 16, |_, step, frame| match step {
        0 => assert_eq!(
            fire_pixels(&frame, (100, 280, 700, 320)),
            0,
            "no tail at rest"
        ),
        12 => tail = Some(frame),
        _ => {}
    });
    let tail = tail.unwrap();
    // At step 12 the tip is at 500: the tail glows behind it, not ahead.
    assert!(
        fire_pixels(&tail, (380, 295, 495, 306)) > 40,
        "no tail behind the flicked pointer"
    );
    assert_eq!(
        fire_pixels(&tail, (510, 290, 700, 310)),
        0,
        "a tail ahead of the tip"
    );
    session.advance(Duration::from_millis(1_000));
    declare_comet(&mut session, false);
    let cooled = session.render_output(OUTPUT);
    assert_eq!(
        fire_pixels(&cooled, (100, 200, 700, 400)),
        0,
        "the tail has cooled away"
    );
}

/// The sparks a flicked pointer throws fly on after it stops, and the
/// Keimling leaps at them.
#[test]
fn the_keimling_leaps_at_a_flicked_pointers_sparks() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let mut pounced = false;
    flick(&mut session, true, 16, |session, _, _| {
        pounced |= session.runtime.wayland.cursor_companion.pouncing();
    });
    for _ in 0..30 {
        session.advance(Duration::from_millis(20));
        declare_comet(&mut session, true);
        session.render_output(OUTPUT);
        pounced |= session.runtime.wayland.cursor_companion.pouncing();
    }
    assert!(pounced, "the Keimling never leapt at a spark");
}

/// Writes Fun page pointer preferences where Settings saves them so the real desktop renders a
/// swinging pointer with a comet tail when flung. Verifies switching screen effects off restores
/// the upright pointer with no tail, isolating the effects.
#[test]
fn the_fun_pages_saved_pointer_choices_reach_the_drawn_frame() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_ui::appearance::{PointerComet, PointerSwing, Preferences, Snapshot};
    let chosen = Snapshot {
        preferences: Preferences {
            pointer_swing: PointerSwing {
                enabled: true,
                ..PointerSwing::STANDARD
            },
            pointer_comet: PointerComet {
                enabled: true,
                ..PointerComet::STANDARD
            },
            ..Preferences::default()
        },
        ..Snapshot::default()
    };
    let mut session =
        HeadlessSession::start_with(HeadlessStart::single(OUTPUT, 800, 600).home_file(
            ".config/seeddesk/appearance/preferences.json",
            serde_json::to_vec(&chosen).expect("appearance preferences"),
        ));
    session.enable_software_rendering();
    session.move_pointer(point(100.0, 300.0));
    session.wait_for(
        "the desktop to declare a swinging pointer with a comet's tail",
        |session| {
            let appearance = session.runtime.wayland.desktop_snapshot().appearance;
            appearance.cursor_swing.is_some() && appearance.cursor_comet.is_some()
        },
    );
    // Flung right at 1500 pixels a second, a frame drawn at every step.
    let mut x = 100.0;
    let mut seen = Vec::new();
    for _ in 0..30 {
        session.advance(Duration::from_millis(8));
        x += 12.0;
        session.move_pointer(point(x, 300.0));
        session.render_output(OUTPUT);
        seen.push((
            session
                .runtime
                .wayland
                .desktop_appearance
                .cursor_swing
                .is_some(),
            session.runtime.wayland.cursor_swing.turns(),
        ));
    }
    assert!(
        session
            .runtime
            .wayland
            .cursor_swing
            .turns()
            .iter()
            .any(|turn| *turn != 0),
        "the flung pointer stands upright: {seen:?}"
    );
    let display = Rect {
        x: 0,
        y: 0,
        width: 800,
        height: 600,
    };
    assert!(
        !crate::compositor::cursor_fun::particles_on(
            &session.runtime.wayland,
            false,
            session.runtime.model.pointer(),
            display,
            crate::clock::behaviour(),
        )
        .is_empty(),
        "no comet's tail behind the flung pointer"
    );
    let playful = session.render_output(OUTPUT);
    session.runtime.effects_disabled = true;
    let plain = session.render_output(OUTPUT);
    let hotspot = x.round() as u32;
    let differing = (260..340)
        .flat_map(|y| (hotspot - 120..hotspot + 40).map(move |x| (x, y)))
        .filter(|(x, y)| playful.pixel(*x, *y) != plain.pixel(*x, *y))
        .count();
    assert!(
        differing > 40,
        "the swing and the tail change {differing} pixels of the frame"
    );
}

#[test]
fn removing_a_subsurfaces_picture_forgets_its_cached_shm_texture() {
    seeddesk_test_seal::seal_test!();

    // Desynchronized subsurface: removing its buffer forgets its cached texture
    // immediately on its own commit while the window keeps its cached texture.
    {
        let (mut session, mut client, window) = start();
        let root = client.window_surface(window);
        let (child, role) = add_subsurface(&client, &root, true);
        client.paint_whole_surface(&child, (40, 40), &RED.repeat(40 * 40));
        session.roundtrip(&mut client);
        let content = session.client_rectangle(session.window_id("Painted client"));
        assert_eq!(at(&session.render_output(OUTPUT), content, 10, 10), RED);
        let server_root = session.window_surface("Painted client");
        let server_child = server_subsurface(&session, &child);

        child.attach(None, 0, 0);
        child.commit();
        session.roundtrip(&mut client);

        assert!(
            !compositor::with_states(
                &server_child,
                smithay::backend::renderer::gles::forget_shm_texture_cache
            ),
            "desynchronized subsurface's cached SHM texture is forgotten on buffer removal"
        );
        assert!(
            compositor::with_states(
                &server_root,
                smithay::backend::renderer::gles::forget_shm_texture_cache
            ),
            "window's cached SHM texture remains while its picture stays"
        );
        drop(role);
    }

    // Synchronized subsurface: its buffer removal takes effect when the parent commits.
    {
        let (mut session, mut client, window) = start();
        let root = client.window_surface(window);
        let (child, role) = add_subsurface(&client, &root, false);
        client.paint_whole_surface(&child, (40, 40), &RED.repeat(40 * 40));
        root.commit();
        session.roundtrip(&mut client);
        let content = session.client_rectangle(session.window_id("Painted client"));
        assert_eq!(at(&session.render_output(OUTPUT), content, 10, 10), RED);
        let server_root = session.window_surface("Painted client");
        let server_child = server_subsurface(&session, &child);

        child.attach(None, 0, 0);
        child.commit();
        session.roundtrip(&mut client);
        assert_eq!(
            at(&session.render_output(OUTPUT), content, 10, 10),
            RED,
            "synchronized subsurface keeps its picture until its parent commits"
        );

        root.commit();
        session.roundtrip(&mut client);

        assert!(
            !compositor::with_states(
                &server_child,
                smithay::backend::renderer::gles::forget_shm_texture_cache
            ),
            "synchronized subsurface's cached SHM texture is forgotten when its parent commits"
        );
        assert!(
            compositor::with_states(
                &server_root,
                smithay::backend::renderer::gles::forget_shm_texture_cache
            ),
            "window's cached SHM texture remains while its picture stays"
        );
        drop(role);
    }
}

#[test]
fn destroying_a_subsurface_forgets_its_cached_shm_texture_while_cloned() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window) = start();
    let root = client.window_surface(window);
    let (child, role) = add_subsurface(&client, &root, true);
    client.paint_whole_surface(&child, (40, 40), &RED.repeat(40 * 40));
    session.roundtrip(&mut client);
    let content = session.client_rectangle(session.window_id("Painted client"));
    assert_eq!(at(&session.render_output(OUTPUT), content, 10, 10), RED);

    let kept = server_subsurface(&session, &child);
    role.destroy();
    child.destroy();
    session.roundtrip(&mut client);

    assert!(!kept.is_alive());
    assert!(
        !compositor::with_states(
            &kept,
            smithay::backend::renderer::gles::forget_shm_texture_cache
        ),
        "destroying a subsurface forgets its cached SHM texture even while server clones remain"
    );
}
