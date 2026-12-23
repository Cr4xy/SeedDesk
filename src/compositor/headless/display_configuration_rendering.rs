//! Production GLES pixels through orientation, mirror fitting and rollback.
//! The manual clock never advances to make rendering finish. KMS modesetting,
//! physical touch association and installed-session scanout remain VM witnesses.

use super::display_configuration::{identities, press_apply};
use super::probe::Probe;
use super::software_rendering::SoftwareFrame;
use super::*;
use crate::desktop_protocol::DisplayConfiguration;

const SOURCE: &str = "Virtual-1";
const MIRROR: &str = "Virtual-2";
const TITLE: &str = "Display pixels";
const COLORS: [[u8; 4]; 4] = [
    [183, 31, 49, 255],
    [23, 179, 61, 255],
    [41, 79, 211, 255],
    [211, 174, 42, 255],
];
pub(super) const ORIENTATIONS: [DisplayOrientation; 4] = [
    DisplayOrientation::Landscape,
    DisplayOrientation::Portrait,
    DisplayOrientation::Inverted,
    DisplayOrientation::PortraitLeft,
];

fn paint(session: &mut HeadlessSession, client: &mut Probe, window: usize, stage: usize) -> Rect {
    // A fresh configure can resize the real surface. Answer it before supplying
    // the image whose exact commit and pixels the completed frame must carry.
    session.roundtrip(client);
    let (width, height) = client.buffer_size(window);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let quadrant = usize::from(x >= width / 2) + 2 * usize::from(y >= height / 2);
            pixels.extend_from_slice(&COLORS[(quadrant + stage) % COLORS.len()]);
        }
    }
    client.draw_rgba(session, window, &pixels);
    session.client_rectangle(session.window_id(TITLE))
}

// Independent pixel-coordinate table, deliberately not the production
// DisplayOrientation transform/input-mapping implementation.
pub(super) fn native(
    orientation: DisplayOrientation,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
) -> (u32, u32) {
    match orientation {
        DisplayOrientation::Landscape => (x, y),
        DisplayOrientation::Portrait => (width - 1 - y, x),
        DisplayOrientation::Inverted => (width - 1 - x, height - 1 - y),
        DisplayOrientation::PortraitLeft => (y, height - 1 - x),
    }
}

fn samples(content: Rect) -> [(i32, i32); 4] {
    [
        (
            content.x + content.width / 4,
            content.y + content.height / 4,
        ),
        (
            content.x + 3 * content.width / 4,
            content.y + content.height / 4,
        ),
        (
            content.x + content.width / 4,
            content.y + 3 * content.height / 4,
        ),
        (
            content.x + 3 * content.width / 4,
            content.y + 3 * content.height / 4,
        ),
    ]
}

fn source_pixels_match(
    frame: &SoftwareFrame,
    content: Rect,
    stage: usize,
    orientation: DisplayOrientation,
) -> bool {
    samples(content)
        .into_iter()
        .enumerate()
        .all(|(index, (x, y))| {
            let x = (x - frame.identity.rectangle.x) as u32 * frame.identity.scale_percent / 100;
            let y = (y - frame.identity.rectangle.y) as u32 * frame.identity.scale_percent / 100;
            let (x, y) = native(
                orientation,
                frame.identity.width,
                frame.identity.height,
                x,
                y,
            );
            frame.pixel(x, y) == COLORS[(index + stage) % COLORS.len()]
        })
}

fn capture_upright(session: &mut HeadlessSession, client: &mut Probe, content: Rect, stage: usize) {
    let display = session
        .displays()
        .into_iter()
        .find(|d| d.name == SOURCE)
        .unwrap();
    session.tap(99); // Print: the real generation retains the live desktop.
    let held = session
        .runtime
        .held_desktop
        .as_ref()
        .expect("Print captured the source");
    assert_eq!(
        held.rasters.len(),
        1,
        "a mirror must not become a second capture source"
    );
    let image = held.rasters[0].image.clone();
    let (width, height) = match display.orientation {
        DisplayOrientation::Landscape | DisplayOrientation::Inverted => {
            (display.mode.width, display.mode.height)
        }
        DisplayOrientation::Portrait | DisplayOrientation::PortraitLeft => {
            (display.mode.height, display.mode.width)
        }
    };
    assert_eq!((image.width, image.height), (width as u32, height as u32));
    for (index, (x, y)) in samples(content).into_iter().enumerate() {
        let x = x as u32 * display.scale_percent / 100;
        let y = y as u32 * display.scale_percent / 100;
        let offset = ((y * image.width + x) * 4) as usize;
        assert_eq!(
            &image.pixels[offset..offset + 4],
            COLORS[(index + stage) % COLORS.len()]
        );
    }
    session.tap(4); // Screen selects the retained upright source.
    session.tap(keys::ENTER);
    let saved = session.save_taken_picture();
    session.raise(TITLE);
    session.roundtrip(client);
    let copied = client.paste_as(session, "image/png", |_| {});
    let expected = png::encode_rgba(image.width, image.height, &image.pixels).unwrap();
    assert_eq!(copied, expected);
    assert_eq!(saved, expected, "the saved picture is the upright one too");
    assert!(session.runtime.held_desktop.is_none());
}

#[test]
fn every_orientation_renders_the_correct_direction_and_captures_upright_at_each_scale() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(SOURCE, 800, 600);
    let mut client = session.connect();
    let window = client.create_window(&mut session, TITLE, (260, 180), None);
    let original = session.display_configurations();
    let windows = identities(&session);
    for scale_percent in [100, 125] {
        for (stage, orientation) in ORIENTATIONS.into_iter().enumerate() {
            session
                .runtime
                .apply_display_configuration(&[DisplayConfiguration {
                    orientation,
                    scale_percent,
                    ..original[0].clone()
                }])
                .unwrap();
            session.move_pointer(crate::model::Point { x: 2.0, y: 2.0 });
            let content = paint(&mut session, &mut client, window, stage);
            let commit = session
                .window_buffer_commit(session.window_id(TITLE))
                .unwrap();
            let instant = session.clock.elapsed();
            let token = session.submit_render(SOURCE);
            assert!(session.completed_render(SOURCE).is_none());
            let frame = session.complete_render(token);
            assert_eq!(session.clock.elapsed(), instant);
            assert_eq!((frame.identity.width, frame.identity.height), (800, 600));
            assert_eq!(frame.identity.orientation, orientation);
            assert_eq!(frame.identity.scale_percent, scale_percent);
            assert_eq!(frame.buffer_age, 0);
            assert!(frame.surfaces.contains(&commit));
            assert!(source_pixels_match(&frame, content, stage, orientation));
            // Reversing the physical direction must fail on the same actual
            // bytes; dimensions and receipt metadata alone cannot pass this.
            let opposite = ORIENTATIONS[(stage + 2) % 4];
            assert!(!source_pixels_match(&frame, content, stage, opposite));
            capture_upright(&mut session, &mut client, content, stage);
            assert_eq!(identities(&session), windows);
        }
    }
}

#[test]
fn heterogeneous_mirrors_fit_the_real_source_and_keep_capture_on_its_upright_grid() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new(SOURCE, 800, 600),
        VirtualDisplay::with_modes(MIRROR, &[(1000, 700, 50)]),
    ]);
    session.enable_software_rendering();
    let mut client = session.connect();
    let window = client.create_window(&mut session, TITLE, (260, 180), None);
    let mut config = session.display_configurations();
    config[1].x = 0;
    config[1].y = 0;
    config[1].mirror_of = Some(SOURCE.to_owned());
    config[1].scale_percent = 125;
    assert_ne!(config[0].mode, config[1].mode);
    assert_ne!(config[0].mode.refresh_mhz, config[1].mode.refresh_mhz);
    for (stage, orientation) in ORIENTATIONS.into_iter().enumerate() {
        config[1].orientation = orientation;
        session
            .runtime
            .apply_display_configuration(&config)
            .unwrap();
        session.move_pointer(crate::model::Point { x: 2.0, y: 2.0 });
        let content = paint(&mut session, &mut client, window, stage);
        let commit = session
            .window_buffer_commit(session.window_id(TITLE))
            .unwrap();
        let source = session.render_output(SOURCE);
        let target = session.render_output(MIRROR);
        assert!(source.surfaces.contains(&commit) && target.surfaces.contains(&commit));
        assert_eq!(
            source.identity.scene_revision,
            target.identity.scene_revision
        );
        assert_eq!(target.identity.mirror_of.as_deref(), Some(SOURCE));
        assert_eq!(target.identity.scale_percent, 125);
        let (tw, th) = match orientation {
            DisplayOrientation::Landscape | DisplayOrientation::Inverted => (1000.0_f64, 700.0_f64),
            DisplayOrientation::Portrait | DisplayOrientation::PortraitLeft => {
                (700.0_f64, 1000.0_f64)
            }
        };
        let factor = (tw / 800.0).min(th / 600.0);
        let (left, top) = ((tw - 800.0 * factor) / 2.0, (th - 600.0 * factor) / 2.0);
        for (index, (x, y)) in samples(content).into_iter().enumerate() {
            let tx = (left + (f64::from(x) + 0.5) * factor) as u32;
            let ty = (top + (f64::from(y) + 0.5) * factor) as u32;
            let (tx, ty) = native(orientation, 1000, 700, tx, ty);
            assert_eq!(
                source.pixel(x as u32, y as u32),
                COLORS[(index + stage) % 4]
            );
            assert_eq!(target.pixel(tx, ty), COLORS[(index + stage) % 4]);
            assert_ne!(
                target.pixel(tx, ty),
                COLORS[(index + stage + 1) % 4],
                "an earlier client image cannot satisfy the mirror oracle"
            );
        }
        // Each target corner must lie in the opaque black letterbox.
        for (x, y) in [
            (0, 0),
            (tw as u32 - 1, 0),
            (0, th as u32 - 1),
            (tw as u32 - 1, th as u32 - 1),
        ] {
            let (x, y) = native(orientation, 1000, 700, x, y);
            assert_eq!(target.pixel(x, y), [0, 0, 0, 255]);
        }
        capture_upright(&mut session, &mut client, content, stage);
    }
}

#[test]
fn failed_second_modeset_retires_old_pixels_and_restores_both_output_frames() {
    seeddesk_test_seal::seal_test!();
    let displays = super::display_configuration::displays();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&displays)
            .fault("display-modeset-after-first")
            .capture_logs(),
    );
    session.enable_software_rendering();
    let mut client = session.connect();
    let window = client.create_window(&mut session, TITLE, (260, 180), None);
    let before = session.display_configurations();
    session.move_pointer(crate::model::Point { x: 2.0, y: 2.0 });
    let stored = session.stored();
    let windows = identities(&session);
    let content = paint(&mut session, &mut client, window, 0);
    let old = session.render_output(SOURCE);
    let second = session.render_output(MIRROR);
    let pending = session.submit_render(SOURCE);
    press_apply(
        &mut session,
        &[
            ("Resolution", false),
            ("Selected display", true),
            ("Resolution", false),
        ],
    );
    let changed = session.logged("output_mode_changed");
    assert!(changed
        .iter()
        .any(|event| event["output"] == SOURCE && event["width"] == 1024));
    assert!(changed
        .iter()
        .any(|event| event["output"] == SOURCE && event["width"] == 1280));
    assert!(session
        .captured_logs()
        .contains("injected second-output modeset failure"));
    assert_eq!(session.display_configurations(), before);
    assert_eq!(session.stored(), stored);
    assert_eq!(identities(&session), windows);
    assert!(session.try_complete_render(pending).is_err());
    assert!(session.completed_render(SOURCE).is_none());
    assert!(session.completed_render(MIRROR).is_none());
    session.advance(super::display_confirmation::CONTROL_GUARD);
    session.tap(keys::ESCAPE);
    session.move_pointer(crate::model::Point { x: 2.0, y: 2.0 });
    let content_after = paint(&mut session, &mut client, window, 1);
    assert_eq!(content_after, content);
    let fresh = session.render_output(SOURCE);
    let restored_second = session.render_output(MIRROR);
    assert_ne!(
        fresh.identity.output_incarnation,
        old.identity.output_incarnation
    );
    assert_ne!(
        restored_second.identity.output_incarnation,
        second.identity.output_incarnation
    );
    assert_eq!((fresh.buffer_age, restored_second.buffer_age), (0, 0));
    assert!(source_pixels_match(
        &fresh,
        content,
        1,
        DisplayOrientation::Landscape
    ));
    assert!(!source_pixels_match(
        &old,
        content,
        1,
        DisplayOrientation::Landscape
    ));
    assert_eq!(
        (
            restored_second.identity.width,
            restored_second.identity.height
        ),
        (1280, 800)
    );
    assert_eq!(
        restored_second.pixels, second.pixels,
        "the untouched source on output two must be restored exactly"
    );
}
