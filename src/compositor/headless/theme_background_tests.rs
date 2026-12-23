//! What a theme's bundle draws behind the desktop stays where it is while the
//! broker draws a display itself, as it does while a window or a menu opens.
use super::background_daemon::{BackgroundDaemon, BACKGROUND_OUTPUT};
use super::display_configuration_rendering::{native, ORIENTATIONS};
use super::probe::ProbeIdentity;
use super::software_rendering::SoftwareFrame;
use super::window_motion::{themed, OUTPUT};
use super::*;
use crate::compositor::hardware_outputs::{
    daemon_offers_background, daemon_output_color, daemon_output_shape, needed_swapchain,
};
use crate::compositor::rendering::daemon_background::BackgroundFrame;
use crate::compositor::rendering::daemon_host::tests::{
    mock_daemon_drawing_backgrounds, mock_daemon_drawing_quarters,
    mock_daemon_drawing_unshowable_dmabufs, mock_daemon_running_world, AskedBackgrounds,
};
use crate::compositor::rendering::daemon_host::SwapchainBacking;
use crate::desktop_protocol::{
    ActiveThemeHint, BoxCorner, BoxShape, DisplayConfiguration, GpuScene, ScenePresentation,
    ScenePrimitive,
};
use crate::generation_primitives::builders;
use seeddesk_core::renderer_protocol::{
    CompositedSurfaceLayer, CompositedSurfacePlacement, ScenePlaneKind, TransportKind,
};

/// The daemon's background here, a colour no theme draws.
const BACKGROUND: [u8; 4] = [20, 200, 90, 255]; // theme-ratchet: content

/// Has a daemon answer for the background of the frames only the broker draws.
fn give_a_daemon(session: &mut HeadlessSession) {
    let resting = session.render_output(OUTPUT).identity;
    session
        .runtime
        .software_rendering
        .as_mut()
        .expect("the session draws")
        .background_daemon = Some(BackgroundDaemon::answering(
        mock_daemon_drawing_backgrounds(
            BACKGROUND_OUTPUT,
            (resting.width, resting.height),
            BACKGROUND,
        ),
    ));
}

/// Whether the daemon's background stands in the display's lower right
/// corner, where a bundle's emblem is, under whatever screen effect the theme
/// lays over the whole display.
fn background_shown(session: &mut HeadlessSession) -> bool {
    let frame = session.render_output(OUTPUT);
    let (width, height) = (frame.identity.width, frame.identity.height);
    let side = (width.min(height) * 9 / 100).clamp(64, 128);
    frame
        .pixel(width - side, height - side)
        .iter()
        .zip(BACKGROUND)
        .all(|(shown, expected)| shown.abs_diff(expected) <= 12)
}

/// Draws `count` frames one refresh apart and answers which showed the
/// daemon's background.
fn frames_with_background(session: &mut HeadlessSession, count: usize) -> Vec<bool> {
    (0..count)
        .map(|_| {
            let shown = background_shown(session);
            session.advance_a_frame();
            shown
        })
        .collect()
}

/// The frames only the broker can draw come first here; a live display's
/// daemon draws the others whole, which this session's does not.
#[test]
fn a_bundles_background_stays_while_windows_and_menus_open() {
    seeddesk_test_seal::seal_test!();
    for theme in ["sci-fi", "conversation-pit", "paper", "kintsugi", "vitrail"] {
        let mut session = themed(theme);
        session.move_pointer(point(4.0, 4.0));
        session.advance(Duration::from_secs(1));
        give_a_daemon(&mut session);
        let _window = session.open_window("Opening", (300, 200));
        let window = frames_with_background(&mut session, 60);
        session.tap(keys::LEFT_META);
        let menu = frames_with_background(&mut session, 60);
        for (what, shown) in [("a window", window), ("the Start menu", menu)] {
            let kept = shown.iter().take_while(|shown| **shown).count();
            assert!(
                kept > 1,
                "{theme} loses its background while {what} opens: {shown:?}"
            );
            assert!(
                shown[kept..].iter().all(|shown| !shown),
                "{theme}'s background comes and goes while {what} opens: {shown:?}"
            );
        }
    }
}

/// Frosted glass blurs the daemon's background as it blurs everything else
/// behind it.
#[test]
fn frosted_glass_blurs_the_daemons_background() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(4.0, 4.0));
    give_a_daemon(&mut session);
    let glass = BoxShape {
        rectangle: SceneRect::from_logical(Rect {
            x: 560,
            y: 200,
            width: 120,
            height: 120,
        }),
        corners: [BoxCorner::Radius(0); 4],
    };
    session
        .adopt_gpu_scene_with_background(
            GpuScene {
                scene: vec![ScenePrimitive::Backdrop(builders::backdrop_blur(
                    glass,
                    8 * 1024,
                    [0; 4],
                ))],
                // Moves by too little to see, and is the broker's to draw.
                scene_presentations: vec![ScenePresentation {
                    solid_elements: [0, 1],
                    opacity: 999,
                    scale: [1000; 2],
                    pivot: [0; 2],
                    translation: [0; 2],
                    effect: None,
                    track: None,
                    deform: None,
                }],
                ..GpuScene::default()
            },
            [200, 10, 10, 255],
        )
        .expect("the broker takes the glass");
    let frame = session.render_output(OUTPUT);
    for (place, x) in [("beside", 500), ("behind", 620)] {
        let shown = frame.pixel(x, 260);
        assert!(
            shown
                .iter()
                .zip(BACKGROUND)
                .all(|(shown, expected)| shown.abs_diff(expected) <= 2),
            "{place} the glass stands {shown:?}, not the daemon's background"
        );
    }
}

/// The daemon's picture in the tests of turned and mirrored displays, by
/// quarter: left upper, right upper, left lower, right lower.
const QUARTERS: [[u8; 4]; 4] = [
    [183, 31, 49, 255],  // theme-ratchet: content
    [23, 179, 61, 255],  // theme-ratchet: content
    [41, 79, 211, 255],  // theme-ratchet: content
    [211, 174, 42, 255], // theme-ratchet: content
];
/// What the broker clears to.
const CLEAR: [u8; 4] = [90, 90, 90, 255]; // theme-ratchet: content
const MIRROR: &str = "Virtual-2";

fn answer_quarters(session: &mut HeadlessSession) -> impl Fn() -> AskedBackgrounds {
    let (host, asked) = mock_daemon_drawing_quarters(QUARTERS);
    let rendering = session.runtime.software_rendering.as_mut();
    rendering.expect("the session draws").background_daemon =
        Some(BackgroundDaemon::answering(host));
    asked
}

/// Adopts `displays` and a desktop that draws nothing over its background.
fn arrange(session: &mut HeadlessSession, displays: &[DisplayConfiguration], theme: &str) {
    session
        .runtime
        .apply_display_configuration(displays)
        .expect("the displays take the arrangement");
    let scene = GpuScene {
        theme_hint: Some(ActiveThemeHint {
            reference: theme.to_owned(),
            commit: theme.starts_with("repository:").then(|| "a".repeat(40)),
            ..ActiveThemeHint::default()
        }),
        ..GpuScene::default()
    };
    session
        .adopt_gpu_scene_with_background(scene, CLEAR)
        .expect("the broker takes the desktop");
}

fn near(shown: [u8; 4], expected: [u8; 4]) -> bool {
    let mut channels = shown.iter().zip(expected);
    channels.all(|(shown, expected)| shown.abs_diff(expected) <= 4)
}

/// Where a `source` wide and high picture stands fitted on a display whose
/// mode is `mode` and that is turned by `orientation`, for each quarter near
/// the picture's middle, in the display's own pixels.
fn quarter_places(
    source: (f64, f64),
    mode: (u32, u32),
    orientation: DisplayOrientation,
) -> [(u32, u32); 4] {
    let upright = match orientation {
        DisplayOrientation::Landscape | DisplayOrientation::Inverted => mode,
        DisplayOrientation::Portrait | DisplayOrientation::PortraitLeft => (mode.1, mode.0),
    };
    let (width, height) = (f64::from(upright.0), f64::from(upright.1));
    let factor = (width / source.0).min(height / source.1);
    [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)].map(|(right, down)| {
        let x = width / 2.0 + right * 0.1 * source.0 * factor;
        let y = height / 2.0 + down * 0.1 * source.1 * factor;
        native(orientation, mode.0, mode.1, x as u32, y as u32)
    })
}

#[track_caller]
fn assert_quarters(
    frame: &SoftwareFrame,
    source: (f64, f64),
    mode: (u32, u32),
    orientation: DisplayOrientation,
) {
    let places = quarter_places(source, mode, orientation);
    for ((x, y), expected) in places.into_iter().zip(QUARTERS) {
        let shown = frame.pixel(x, y);
        assert!(
            near(shown, expected),
            "{orientation:?} shows {shown:?} at {x},{y}, not {expected:?}"
        );
    }
}

/// The software session blends colour-managed and the daemon passed no check
/// of linear blending, so this is the picture of such a display as well.
#[test]
fn a_turned_display_shows_the_daemons_background_the_right_way_up() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let asked = answer_quarters(&mut session);
    let original = session.display_configurations().remove(0);
    for scale_percent in [100, 125] {
        for orientation in ORIENTATIONS {
            let display = DisplayConfiguration {
                orientation,
                scale_percent,
                ..original.clone()
            };
            arrange(&mut session, &[display], "sci-fi");
            session.move_pointer(point(4.0, 4.0));
            let before = asked();
            let frame = session.render_output(OUTPUT);
            let after = asked();
            if orientation == DisplayOrientation::Landscape {
                assert_eq!(after.frames, before.frames, "the daemon draws it whole");
                assert!(!near(frame.pixel(320, 240), QUARTERS[0]));
                continue;
            }
            assert_eq!(after.frames, before.frames + 1);
            assert_eq!(after.swapchains, before.swapchains + 1, "{orientation:?}");
            let source = match orientation {
                DisplayOrientation::Inverted => (800.0, 600.0),
                _ => (600.0, 800.0),
            };
            assert_quarters(&frame, source, (800, 600), orientation);
            assert_eq!(
                after.viewports.last().map(|viewport| viewport.3),
                Some(scale_percent as u16)
            );
            session.render_output(OUTPUT);
            assert_eq!(asked().swapchains, after.swapchains, "it is kept");
        }
    }
}

#[test]
fn a_mirror_shows_the_daemons_background_of_its_source_between_black_bars() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new(OUTPUT, 800, 600),
        VirtualDisplay::with_modes(MIRROR, &[(1000, 700, 50)]),
    ]);
    session.enable_software_rendering();
    let asked = answer_quarters(&mut session);
    let alone = session.display_configurations();
    let mut mirrored = alone.clone();
    mirrored[0].scale_percent = 125;
    (mirrored[1].x, mirrored[1].y) = (mirrored[0].x, mirrored[0].y);
    mirrored[1].mirror_of = Some(OUTPUT.to_owned());
    for orientation in ORIENTATIONS {
        mirrored[1].orientation = orientation;
        arrange(&mut session, &mirrored, "sci-fi");
        session.move_pointer(point(4.0, 4.0));
        let before = asked().frames;
        let source = session.render_output(OUTPUT);
        assert_eq!(asked().frames, before, "its source needs no background");
        assert!(!near(source.pixel(320, 240), QUARTERS[0]));
        let mirror = session.render_output(MIRROR);
        assert_eq!(asked().frames, before + 1);
        assert_quarters(&mirror, (800.0, 600.0), (1000, 700), orientation);
        for (x, y) in [(0, 0), (999, 0), (0, 699), (999, 699)] {
            assert_eq!(mirror.pixel(x, y), [0, 0, 0, 255], "{orientation:?}");
        }
        let viewport = asked().viewports.last().copied().unwrap();
        assert_eq!(
            (viewport.1, viewport.2, viewport.3),
            (0.0, 0.0, 125),
            "the mirror's picture is its source's, at its source's scale"
        );
    }

    // On its own again, it stands on a picture of its own.
    let mut turned = alone;
    turned[1].orientation = DisplayOrientation::Inverted;
    arrange(&mut session, &turned, "sci-fi");
    let frame = session.render_output(MIRROR);
    assert_quarters(
        &frame,
        (1000.0, 700.0),
        (1000, 700),
        DisplayOrientation::Inverted,
    );
    assert_ne!(asked().viewports.last().unwrap().1, 0.0);
}

/// A private field under a repository's theme, screen effects turned off and
/// the lock screen each keep the daemon from being asked at all.
#[test]
fn a_turned_and_a_mirrored_display_ask_for_nothing_over_something_private() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new(OUTPUT, 800, 600),
        VirtualDisplay::with_modes(MIRROR, &[(1000, 700, 50)]),
    ]);
    session.enable_software_rendering();
    let (mut program, window) = session.open_window("Private", (200, 100));
    let asked = answer_quarters(&mut session);
    let mut displays = session.display_configurations();
    displays[0].orientation = DisplayOrientation::Portrait;
    (displays[1].x, displays[1].y) = (displays[0].x, displays[0].y);
    displays[1].mirror_of = Some(OUTPUT.to_owned());
    arrange(&mut session, &displays, "repository:demo:veil");
    let asks = |session: &mut HeadlessSession| {
        let before = asked().frames;
        [OUTPUT, MIRROR].map(|output| {
            let frames = asked().frames;
            session.render_output(output);
            asked().frames > frames && frames >= before
        })
    };
    assert_eq!(asks(&mut session), [true; 2]);

    program.set_sensitive_input(window, true);
    program.draw(&mut session, window);
    arrange(&mut session, &displays, "repository:demo:veil");
    assert_eq!(asks(&mut session), [false; 2], "a private field");
    program.set_sensitive_input(window, false);
    program.draw(&mut session, window);
    arrange(&mut session, &displays, "repository:demo:veil");
    assert_eq!(asks(&mut session), [true; 2]);

    session.runtime.effects_disabled = true;
    assert_eq!(asks(&mut session), [false; 2], "screen effects off");
    session.runtime.effects_disabled = false;
    let appearance = &mut session.runtime.wayland.desktop_appearance;
    appearance.scene_plane = ScenePlane::Exclusive;
    assert_eq!(asks(&mut session), [false; 2], "the lock screen");
}

/// A half turn keeps the size, and only the display that stands upright may
/// scan the swapchain out: each way needs another one. DMA-BUFs the broker
/// cannot sample are replaced by shared memory where nothing scans them out.
#[test]
fn a_turn_replaces_the_swapchain_and_one_that_cannot_be_shown_is_copied() {
    const ID: u32 = BACKGROUND_OUTPUT;
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let (mut host, unshowable) = mock_daemon_drawing_unshowable_dmabufs();
    let original = session.display_configurations().remove(0);
    let turn = |session: &mut HeadlessSession, orientation| {
        let display = DisplayConfiguration {
            orientation,
            ..original.clone()
        };
        arrange(session, &[display], "sci-fi");
    };
    let shape = |session: &HeadlessSession| {
        daemon_output_shape(session.runtime.virtual_outputs.values().next().unwrap())
    };
    let needs = |session: &HeadlessSession, host: &_| {
        let surface = session.runtime.virtual_outputs.values().next().unwrap();
        (
            needed_swapchain(surface, host, ID),
            daemon_offers_background(surface, host, ID),
        )
    };
    let shows = |session: &mut HeadlessSession, host: &mut _| {
        let runtime = &mut session.runtime;
        let surface = runtime.virtual_outputs.values_mut().next().unwrap();
        let grid = surface.grid();
        let request = BackgroundDaemon::request(
            crate::compositor::hardware_outputs::render_daemon_frame_request(
                &runtime.wayland,
                &[],
                runtime.model.pointer(),
                false,
                ID,
                0,
            ),
        );
        let host: &mut crate::compositor::rendering::daemon_host::RenderDaemonHost = host;
        surface.daemon_background.ask();
        let outcome = host.submit_frame(request).unwrap();
        let size = (grid.device_width as u32, grid.device_height as u32);
        let frame = BackgroundFrame::of(outcome, size).expect("the daemon drew one");
        let renderer = &mut runtime.software_rendering.as_mut().unwrap().renderer;
        surface
            .daemon_background
            .show(renderer, host, frame)
            .is_some()
    };

    let upright = shape(&session);
    assert!(upright.scans_out);
    assert_eq!(
        needs(&session, &host),
        (Some(TransportKind::DmaBufSyncFile), true)
    );
    host.configure_output_swapchain(ID, upright, unshowable(800, 600))
        .unwrap();
    assert_eq!(needs(&session, &host), (None, true));

    turn(&mut session, DisplayOrientation::Inverted);
    let inverted = shape(&session);
    assert_eq!((inverted.width, inverted.height), (800, 600));
    assert!(!inverted.scans_out);
    assert_eq!(
        needs(&session, &host),
        (Some(TransportKind::DmaBufSyncFile), true),
        "one KMS scans out is no turned display's"
    );
    host.configure_output_swapchain(ID, inverted, unshowable(800, 600))
        .unwrap();
    assert!(!shows(&mut session, &mut host));
    assert_eq!(
        needs(&session, &host),
        (Some(TransportKind::MemfdShm), true)
    );
    let copied = SwapchainBacking::allocate_memfd_shm(800, 600, None).unwrap();
    host.configure_output_swapchain(ID, inverted, copied)
        .unwrap();
    assert_eq!(needs(&session, &host), (None, true));
    assert!(shows(&mut session, &mut host));

    // Upright again, its whole frames need DMA-BUFs whatever becomes of the
    // background, which stays refused with them.
    turn(&mut session, DisplayOrientation::Landscape);
    assert_eq!(
        needs(&session, &host),
        (Some(TransportKind::DmaBufSyncFile), true)
    );
    host.configure_output_swapchain(ID, upright, unshowable(800, 600))
        .unwrap();
    assert!(!shows(&mut session, &mut host));
    assert_eq!(needs(&session, &host), (None, false));
    host.shutdown();
}

/// A display that was drawn whole while a card showed keeps that card among
/// the daemon's surfaces. While the card shows it stays there and the display
/// asks for nothing, so its lockdown stands, and the display beside it says
/// with its frame that a card shows. Once the card is closed the next
/// background takes it back.
#[test]
fn a_card_guards_every_display_while_it_shows_and_none_once_it_closed() {
    const REPOSITORY: &str = "repository:demo:veil";
    const CARD: u64 = 42;
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new(OUTPUT, 800, 600),
        VirtualDisplay::new(MIRROR, 800, 600),
    ]);
    session.enable_software_rendering();
    let (mut mutator, window) =
        session.open_window_as(ProbeIdentity::new("mutator", 1), "Mutator", (200, 100));
    let on_first = session.client_rectangle(session.window_id("Mutator")).x < 800;
    assert!(on_first, "the card's window stands on the first display");
    let card = mutator.host_card(window);
    let asked = answer_quarters(&mut session);
    let mut displays = session.display_configurations();
    for display in &mut displays {
        display.orientation = DisplayOrientation::Inverted;
    }
    arrange(&mut session, &displays, REPOSITORY);
    session.render_output(OUTPUT);
    assert_eq!(asked().host_cards, [false]);
    let (&key, _) = session
        .runtime
        .virtual_outputs
        .iter()
        .find(|(_, surface)| surface.output.name() == OUTPUT)
        .unwrap();
    let id = BACKGROUND_OUTPUT + key;

    card.set_shown(1);
    mutator.draw(&mut session, window);
    arrange(&mut session, &displays, REPOSITORY);
    let whole_frame = CompositedSurfacePlacement {
        surface_id: CARD,
        buffer_id: 1,
        bounds: [0.0, 0.0, 200.0, 100.0],
        source_rect: [0.0; 4],
        clip: None,
        corner_radius: 0.0,
        opacity: 1.0,
        layer: CompositedSurfaceLayer::Window,
        above_shell: false,
        color_description_id: None,
        y_inverted: false,
        shows_host_card: true,
        deform: None,
        effect: None,
        chrome: None,
    };
    let rendering = session.runtime.software_rendering.as_mut().unwrap();
    let host = &mut rendering.background_daemon.as_mut().unwrap().host;
    host.set_frame_surfaces(
        id,
        ScenePlaneKind::Normal,
        false,
        vec![whole_frame],
        Vec::new(),
    )
    .unwrap();

    session.render_output(OUTPUT);
    assert_eq!(asked().host_cards, [false], "the card's display asks not");
    assert_eq!(asked().surfaces, [(id, vec![CARD])], "nor is it cleared");
    let at = crate::clock::behaviour();
    let facts = session.runtime.world_facts(Vec::new(), at, false);
    assert!(facts.withheld && facts.pointer_withheld && facts.host_card_shown);
    session.render_output(MIRROR);
    assert_eq!(asked().host_cards, [false, true], "its neighbour says so");
    assert_eq!(asked().surfaces, [(id, vec![CARD])]);

    card.set_shown(0);
    mutator.draw(&mut session, window);
    arrange(&mut session, &displays, REPOSITORY);
    for _ in 0..2 {
        session.render_output(OUTPUT);
        assert_eq!(
            asked().surfaces,
            [(id, vec![CARD]), (id, Vec::new())],
            "taken back once"
        );
    }
    assert_eq!(asked().host_cards, [false, true, false, false]);
    let facts = session.runtime.world_facts(Vec::new(), at, false);
    assert!(!facts.withheld && !facts.host_card_shown);

    // A built-in theme keeps its background behind a card, and is told.
    card.set_shown(1);
    mutator.draw(&mut session, window);
    arrange(&mut session, &displays, "sci-fi");
    session.render_output(OUTPUT);
    assert_eq!(asked().host_cards.last(), Some(&true));
    assert_eq!(asked().frames, 5);
}

/// Adopting a colour and drawing a frame ask this one function, so neither
/// undoes what the other told the daemon.
#[test]
fn only_a_daemon_that_blends_linearly_is_asked_to() {
    seeddesk_test_seal::seal_test!();
    let session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let runtime = &session.runtime;
    let surface = runtime.virtual_outputs.values().next().unwrap();
    let rendering = runtime.software_rendering.as_ref().unwrap();
    let (unverified, _) = mock_daemon_drawing_quarters(QUARTERS);
    let (verified, _) = mock_daemon_running_world(BACKGROUND_OUTPUT);
    let linear = |daemon: &_| daemon_output_color(surface, daemon).linear_mode;
    assert!(!linear(&unverified) && !linear(&verified));
    let managed = &rendering.raster_textures.managed;
    let _scope = managed.enter(&rendering.renderer).unwrap();
    assert!(!linear(&unverified));
    assert!(linear(&verified));
}
