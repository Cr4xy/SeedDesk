//! The pointer's own motion — its swing, and its companion running after
//! it — played on two displays of different scale and refresh, frame by
//! frame as each display is paced.
//!
//! A display is drawn again when it owes a frame. A frame that differs from
//! the last one is flipped, and its vblank asks for the next frame of
//! whatever still moves; a frame identical to the last one composes to
//! nothing and queues no flip, so only the wake-up that stands in for that
//! vblank a refresh later can ask. The tests drive both through the
//! broker's own bookkeeping ([`Runtime::idle_refresh_passed`] and the
//! after-flip check), deciding which a frame was by comparing its pixels
//! with the frame before, as a display's damage does.

use super::probe::{probe_dispatch, Probe, ProbeEvent};
use super::software_rendering::SoftwareFrame;
use super::*;
use crate::compositor::hardware_state::OutputKey;
use crate::desktop_protocol::{CursorSwing, CursorSwingLink, CursorSwingPhysics};

/// The fine display: 1600 by 1000 device pixels at 200 %, refreshing at
/// 144 Hz, as a 4K monitor is arranged, only smaller so its frames are quick
/// to draw.
const FINE: &str = "Virtual-1";
const PLAIN: &str = "Virtual-2";

fn start() -> HeadlessSession {
    let display = |name: &str, x: i32, (width, height, hz): (u16, u16, u32), scale: u32| {
        serde_json::json!({
            "name": name,
            "enabled": true,
            "x": x,
            "y": 0,
            "mode": { "width": width, "height": height, "refresh_mhz": hz * 1000 },
            "scale_percent": scale,
            "primary": x == 0,
        })
    };
    let store = serde_json::json!({
        "schema": 2,
        "displays": [
            display(FINE, 0, (1600, 1000, 144), 200),
            display(PLAIN, 800, (800, 600, 60), 100),
        ],
        "generation": { "hidden_bars": [] },
    });
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[
            VirtualDisplay::with_modes(FINE, &[(1600, 1000, 144)]),
            VirtualDisplay::with_modes(PLAIN, &[(800, 600, 60)]),
        ])
        .store(serde_json::to_vec(&store).expect("a store document")),
    );
    let displays = session.displays();
    assert_eq!(
        displays
            .iter()
            .map(|display| (display.name.as_str(), display.scale_percent))
            .collect::<Vec<_>>(),
        vec![(FINE, 200), (PLAIN, 100)],
        "the displays were not arranged as stored"
    );
    session.enable_software_rendering();
    session
}

/// The desktop's arrow, swinging as Settings' Pointer swing sets it out of
/// the box: one piece hanging from the tip, its weight where the arrow's ink
/// balances, a return force and air but no gravity.
fn declare(session: &mut HeadlessSession) {
    let state = &mut session.runtime.wayland;
    state.desktop_appearance.background_rgba = [0, 0, 0, 255]; // theme-ratchet: content
    state.desktop_background.clear();
    state.desktop_background_rasters.clear();
    state.desktop_background_revision += 1;
    state.desktop_appearance.foreground.clear();
    state.desktop_foreground_revision += 1;
    state.desktop_appearance.decorative_overlay = Default::default();
    state.desktop_overlay_revision += 1;
    state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
    let cursor = DesktopAppearance::default().cursor;
    let spans = u32::try_from(cursor.len()).expect("a short cursor");
    state.desktop_appearance.cursor = cursor;
    state.desktop_appearance.cursor_swing = Some(CursorSwing {
        links: vec![CursorSwingLink::new(spans, [0, 0])],
        end: [4 * SCENE_UNITS_PER_PIXEL, 9 * SCENE_UNITS_PER_PIXEL],
        physics: CursorSwingPhysics {
            mass_permille: 1000,
            stiffness: 250,
            drag_permille: 3000,
            gravity: 0,
            press_spin: 12_000,
            wheel_spin: 6_000,
            bounce: false,
            joint_friction_permille: 0,
            time_scale_permille: 1_000,
            length_scale_permille: 1_000,
        },
    });
    state.desktop_scene.clear();
    state.desktop_scene_rasters.clear();
    state.desktop_scene_revision += 1;
}

struct Paced {
    name: &'static str,
    key: OutputKey,
    refresh: Duration,
    shown: Option<SoftwareFrame>,
    /// The empty frame's wake-up it waits for, and when it is due.
    idle: Option<(u64, Duration)>,
    flip: Option<Duration>,
    /// Frames that composed to nothing while the pointer still swung.
    unchanged_while_swinging: u32,
    /// When it last drew a frame that differed from the one before.
    last_drawn: Option<Duration>,
}

impl Paced {
    fn new(session: &HeadlessSession, name: &'static str, refresh_hz: u32) -> Self {
        let index = session
            .runtime
            .virtual_outputs
            .iter()
            .find(|(_, surface)| surface.output.name() == name)
            .map(|(index, _)| *index)
            .expect("the display stands");
        Self {
            name,
            key: OutputKey::Virtual(index),
            refresh: Duration::from_secs(1) / refresh_hz,
            shown: None,
            idle: None,
            flip: None,
            unchanged_while_swinging: 0,
            last_drawn: None,
        }
    }

    fn flip(session: &mut HeadlessSession, key: OutputKey) -> &mut FlipState {
        &mut session
            .runtime
            .surface_mut(key)
            .expect("the display stands")
            .flip
    }

    fn step(&mut self, session: &mut HeadlessSession, now: Duration) {
        if self.flip.is_some_and(|due| due <= now) {
            self.flip = None;
            Self::flip(session, self.key).flip_completed();
            session.runtime.damage_for_pointer_motion(self.key);
        }
        if let Some((generation, _)) = self.idle.filter(|(_, due)| *due <= now) {
            self.idle = None;
            session.runtime.idle_refresh_passed(self.key, generation);
        }
        if !Self::flip(session, self.key).may_render() {
            return;
        }
        let swinging = session.runtime.wayland.cursor_swing.moving();
        let frame = session.render_output(self.name);
        let unchanged = self
            .shown
            .as_ref()
            .is_some_and(|shown| shown.pixels == frame.pixels);
        if unchanged {
            if swinging {
                self.unchanged_while_swinging += 1;
            }
            let flip = Self::flip(session, self.key);
            flip.rendered(false);
            if let Some(generation) = flip.claim_idle_frame_callbacks() {
                self.idle = Some((generation, now + self.refresh));
            }
        } else {
            Self::flip(session, self.key).rendered(true);
            self.flip = Some(now + self.refresh);
            self.shown = Some(frame);
            self.last_drawn = Some(now);
        }
    }

    fn owes_or_waits(&self, session: &mut HeadlessSession) -> bool {
        self.flip.is_some() || self.idle.is_some() || Self::flip(session, self.key).may_render()
    }
}

fn play(session: &mut HeadlessSession, displays: &mut [Paced], limit: Duration) -> Duration {
    let started = session.clock().elapsed();
    loop {
        let now = session.clock().elapsed();
        for display in displays.iter_mut() {
            display.step(session, now);
        }
        if !displays
            .iter()
            .any(|display| display.owes_or_waits(session))
            || now - started >= limit
        {
            return now - started;
        }
        session.advance(Duration::from_millis(1));
        declare(session);
    }
}

/// An unchanged frame at a swing turning point skips page-flip and must not starve vblank
/// scheduling or leave the cursor tilted (especially at 144 Hz); only the pointer's display renders
/// the swing.
#[test]
fn a_flung_pointer_swings_out_upright_on_every_display_through_unchanged_frames() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    declare(&mut session);
    let mut displays = [
        Paced::new(&session, FINE, 144),
        Paced::new(&session, PLAIN, 60),
    ];
    for (display, from, to) in [(0, 100.0, 500.0), (1, 900.0, 1400.0)] {
        session.move_pointer(point(from, 200.0));
        declare(&mut session);
        play(&mut session, &mut displays, Duration::from_secs(2));
        let steps = 50;
        for step in 1..=steps {
            session.advance(Duration::from_millis(4));
            let along = f64::from(step) / f64::from(steps);
            session.move_pointer(point(from + (to - from) * along, 200.0));
            declare(&mut session);
            let now = session.clock().elapsed();
            for paced in displays.iter_mut() {
                paced.step(&mut session, now);
            }
        }
        let other = 1 - display;
        let other_shown = displays[other].shown.clone();
        let took = play(&mut session, &mut displays, Duration::from_secs(10));
        let name = displays[display].name;
        assert!(
            took < Duration::from_secs(10),
            "{name} never stopped drawing the swing"
        );
        assert!(
            displays[display].unchanged_while_swinging > 0,
            "no frame of {name} composed to nothing while the pointer swung, so this did not \
             test what it is for"
        );
        assert!(
            !session.runtime.wayland.cursor_swing.moving(),
            "the swing on {name} stopped getting frames while it still moved, turned {:?}",
            session.runtime.wayland.cursor_swing.turns(),
        );
        assert!(
            session
                .runtime
                .wayland
                .cursor_swing
                .turns()
                .iter()
                .all(|turn| *turn == 0),
            "the pointer on {name} came to rest tilted, turned {:?}",
            session.runtime.wayland.cursor_swing.turns(),
        );
        let shown = displays[display].shown.clone().expect("a frame shown");
        let upright = session.render_output(name);
        assert!(
            shown.pixels == upright.pixels,
            "{name} shows a frame of the swing rather than the arrow at rest"
        );
        assert!(
            other_shown.is_none_or(|before| displays[other]
                .shown
                .as_ref()
                .is_some_and(|after| after.pixels == before.pixels)),
            "the display not holding the pointer was drawn anew for its swing"
        );
        for paced in &mut displays {
            paced.unchanged_while_swinging = 0;
        }
    }
}

fn declare_companion(session: &mut HeadlessSession) {
    declare(session);
    let state = &mut session.runtime.wayland;
    state.desktop_appearance.cursor_swing = None;
    state.desktop_appearance.cursor_companion = Some(crate::desktop_protocol::CursorCompanion {
        size_percent: 100,
        seat: Some([12 * SCENE_UNITS_PER_PIXEL, 10 * SCENE_UNITS_PER_PIXEL]),
    });
}

/// How many of the creature's light seed-coloured pixels `frame` shows
/// within `logical` (left, top, right, bottom in desktop pixels) on a display
/// standing at `origin` and drawing at `scale` device pixels each.
fn seed_pixels(frame: &SoftwareFrame, origin: i32, scale: f64, logical: [f64; 4]) -> usize {
    let device = |value: f64, from: f64| ((value - from) * scale).max(0.0) as u32;
    let (width, height) = (frame.identity.width, frame.identity.height);
    let left = device(logical[0], f64::from(origin)).min(width);
    let right = device(logical[2], f64::from(origin)).min(width);
    let top = device(logical[1], 0.0).min(height);
    let bottom = device(logical[3], 0.0).min(height);
    (top..bottom)
        .flat_map(|y| (left..right).map(move |x| (x, y)))
        .filter(|(x, y)| {
            let [red, green, blue, _] = frame.pixel(*x, *y);
            red > 230 && (200..235).contains(&green) && (150..185).contains(&blue)
        })
        .count()
}

/// Verifies the companion renders across outputs rather than only on the pointer-owning display:
/// stays on the plain display, spans the seam, and moves onto the fine display at 2x scale.
#[test]
fn the_companion_is_drawn_on_whichever_display_it_runs_across() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    declare_companion(&mut session);
    let mut displays = [
        Paced::new(&session, FINE, 144),
        Paced::new(&session, PLAIN, 60),
    ];
    session.move_pointer(point(1200.0, 200.0));
    declare_companion(&mut session);
    play(&mut session, &mut displays, Duration::from_secs(3));
    let feet = session
        .runtime
        .wayland
        .cursor_companion
        .feet()
        .expect("the creature stands beside the pointer");
    assert!(
        feet[0] > 1000.0,
        "the creature is not beside the pointer: {feet:?}"
    );
    session.move_pointer(point(700.0, 200.0));
    declare_companion(&mut session);
    let around = |feet: [f64; 2]| {
        [
            feet[0] - 20.0,
            feet[1] - 40.0,
            feet[0] + 20.0,
            feet[1] + 4.0,
        ]
    };
    let (mut seen_left_behind, mut seen_across) = (0, 0);
    let started = session.clock().elapsed();
    loop {
        let now = session.clock().elapsed();
        for display in displays.iter_mut() {
            display.step(&mut session, now);
        }
        let feet = session
            .runtime
            .wayland
            .cursor_companion
            .feet()
            .expect("the creature runs");
        let plain = displays[1]
            .shown
            .as_ref()
            .expect("the plain display shows a frame");
        if feet[0] > 840.0 && displays[1].last_drawn.is_some_and(|at| at == now) {
            assert!(
                seed_pixels(plain, 800, 1.0, around(feet)) > 100,
                "the plain display does not show the creature running at {feet:?} after the \
                 pointer on the fine display"
            );
            seen_left_behind += 1;
        }
        if (796.0..804.0).contains(&feet[0])
            && displays[1].last_drawn.is_some_and(|at| at == now)
            && seed_pixels(plain, 800, 1.0, around(feet)) > 0
        {
            seen_across += 1;
        }
        if !session.runtime.wayland.cursor_companion.moving()
            && !displays
                .iter()
                .any(|display| display.owes_or_waits(&mut session))
        {
            break;
        }
        assert!(
            now - started < Duration::from_secs(10),
            "the creature never settled beside the pointer"
        );
        session.advance(Duration::from_millis(1));
        declare_companion(&mut session);
    }
    assert!(
        seen_left_behind > 3,
        "the creature was never seen on the plain display after the pointer left it"
    );
    assert!(
        seen_across > 0,
        "the plain display never showed the creature as it crossed the edge"
    );
    let feet = session.runtime.wayland.cursor_companion.feet().unwrap();
    assert!(feet[0] < 780.0, "the creature did not run over: {feet:?}");
    let fine = displays[0]
        .shown
        .as_ref()
        .expect("the fine display shows a frame");
    assert!(
        seed_pixels(fine, 0, 2.0, around(feet)) > 400,
        "the fine display does not show the creature beside the pointer at {feet:?}"
    );
    let plain = displays[1].shown.as_ref().unwrap();
    assert_eq!(
        seed_pixels(plain, 800, 1.0, [800.0, 0.0, 1600.0, 600.0]),
        0,
        "the plain display still shows the creature after it left"
    );
}

/// Client-drawn cursor surfaces (browsers, Thunderbird, Xwayland) must render alongside the
/// companion on the fine display rather than replacing SeedDesk's entire pointer drawing.
#[test]
fn the_companion_keeps_company_with_a_pointer_a_program_draws_itself() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut probe, window) = session.open_window("Mail", (320, 240));
    let pointer = probe.seat().get_pointer(&probe.handle(), ());
    session.roundtrip(&mut probe);
    let region = session.client_rectangle(session.window_id("Mail"));
    let hotspot = point(f64::from(region.x + 120), f64::from(region.y + 120));
    assert!(
        hotspot.x < 800.0,
        "the program's window is not on the fine display"
    );
    session.move_pointer(hotspot);
    session.roundtrip(&mut probe);
    let surface = probe.create_surface();
    pointer.set_cursor(probe.enter_serial(window).unwrap(), Some(&surface), 0, 0);
    probe.paint_whole_surface(&surface, (12, 12), &[255, 0, 0, 255].repeat(144)); // theme-ratchet: content - client cursor source.
    session.roundtrip(&mut probe);
    assert!(
        session
            .runtime
            .wayland
            .visible_client_cursor_surface_snapshot()
            .is_some(),
        "the program's pointer is not the one shown"
    );
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_appearance
            .cursor_presentation,
        CursorPresentation::ClientSurface
    );
    let accompany = |session: &mut HeadlessSession| {
        session.runtime.wayland.desktop_appearance.cursor_companion =
            Some(crate::desktop_protocol::CursorCompanion {
                size_percent: 100,
                // A program's pointer has no shoulder the desktop knows of.
                seat: None,
            });
    };
    accompany(&mut session);
    for _ in 0..10 {
        session.advance(Duration::from_millis(50));
        accompany(&mut session);
        session.render_output(FINE);
    }
    let frame = session.render_output(FINE);
    let feet = session
        .runtime
        .wayland
        .cursor_companion
        .feet()
        .expect("the creature stands beside the pointer");
    assert!(
        seed_pixels(
            &frame,
            0,
            2.0,
            [
                feet[0] - 20.0,
                feet[1] - 40.0,
                feet[0] + 20.0,
                feet[1] + 4.0
            ]
        ) > 200,
        "the creature at {feet:?} is not drawn beside the program's pointer"
    );
    let [red, green, blue, _] = frame.pixel(
        ((hotspot.x + 5.0) * 2.0) as u32,
        ((hotspot.y + 5.0) * 2.0) as u32,
    );
    assert!(
        red > 200 && green < 60 && blue < 60,
        "the program's pointer is not drawn: {:?}",
        [red, green, blue]
    );
}

struct CursorOpaqueRegion;
probe_dispatch!(
    ::wayland_client::protocol::wl_region::WlRegion,
    CursorOpaqueRegion => |_, _, _, _| {}
);

struct TrackedCursorBuffer(std::sync::Arc<std::sync::atomic::AtomicUsize>);
probe_dispatch!(
    ::wayland_client::protocol::wl_buffer::WlBuffer,
    TrackedCursorBuffer => |_, _, event, released| {
        if matches!(event, ::wayland_client::protocol::wl_buffer::Event::Release) {
            released.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
);

/// A program's own pointer picture is replaced with SeedDesk's arrow whenever
/// it touches the foreground (microphone copy or agent pointer) or a
/// pointer-opaque shell element on the Modal plane, while still delivering
/// identical frame callbacks, presentation feedback (without ZeroCopy),
/// buffer releases, non-empty frame damage, and non-occlusion of underlying
/// surfaces.
#[test]
fn a_client_cursor_picture_cannot_cover_the_foreground_or_modal_plates_and_stays_indistinguishable()
{
    seeddesk_test_seal::seal_test!();
    use super::sound_server::SoundServer;
    use ::wayland_client::protocol::{wl_shm, wl_surface};
    use smithay::reexports::wayland_protocols::wp::presentation_time::client::wp_presentation_feedback;
    use std::io::Write as _;
    use std::os::fd::AsFd as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const OUTPUT: &str = "Virtual-1";
    let server = SoundServer::start("Headless output", 40);
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let (mut probe, window) = session.open_window("Cursor probe", (360, 260));
    let window_fill: [u8; 4] = [30, 50, 70, 255]; // theme-ratchet: content
    probe.draw_solid(&mut session, window, window_fill);
    let pointer = probe.seat().get_pointer(&probe.handle(), ());
    session.roundtrip(&mut probe);
    let win_rect = session.client_rectangle(session.window_id("Cursor probe"));
    let hotspot = point(f64::from(win_rect.x + 120), f64::from(win_rect.y + 100));
    session.move_pointer(hotspot);
    session.roundtrip(&mut probe);
    let enter_serial = probe.enter_serial(window).expect("pointer entered window");

    let recording = server.start_recording();
    let mic_button = session.wait_for_recording_notice();
    let baseline = session.render_output(OUTPUT);

    let set_opaque = |probe: &Probe, surface: &wl_surface::WlSurface, (w, h): (i32, i32)| {
        let region = probe
            .wl_compositor()
            .create_region(&probe.handle(), CursorOpaqueRegion);
        region.add(0, 0, w, h);
        surface.set_opaque_region(Some(&region));
        region.destroy();
    };
    let paint_tracked = |probe: &Probe,
                         surface: &wl_surface::WlSurface,
                         (w, h): (i32, i32),
                         color: [u8; 4],
                         released: Arc<AtomicUsize>| {
        let handle = probe.handle();
        let stride = w * 4;
        let length = stride * h;
        let mut file = tempfile::tempfile().expect("cursor shm file");
        let pixel = u32::from_be_bytes([color[3], color[0], color[1], color[2]]).to_ne_bytes();
        let mut bytes = Vec::with_capacity(length as usize);
        for _ in 0..(w * h) {
            bytes.extend_from_slice(&pixel);
        }
        file.write_all(&bytes).expect("write cursor pixels");
        let pool = probe
            .wl_shm()
            .create_pool(file.as_fd(), length, &handle, ());
        let buffer = pool.create_buffer(
            0,
            w,
            h,
            stride,
            wl_shm::Format::Argb8888,
            &handle,
            TrackedCursorBuffer(released),
        );
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        (buffer, file)
    };

    // Underlying small subsurface placed directly under the cursor area (away
    // from the microphone copy) to verify neither drawn nor withheld opaque
    // cursor pictures occlude or discard underlying surfaces.
    let root = probe.window_surface(window);
    let under = probe.create_surface();
    let under_role = probe.subsurface(&under, &root);
    under_role.set_desync();
    under_role.set_position(122, 102);
    let under_fill: [u8; 4] = [90, 40, 130, 255]; // theme-ratchet: content
    probe.paint_whole_surface(&under, (8, 8), &under_fill.repeat(64));
    session.roundtrip(&mut probe);

    // 1. Oversized opaque client cursor touching the microphone copy: withheld.
    let cursor_surface = probe.create_surface();
    set_opaque(&probe, &cursor_surface, (820, 620));
    pointer.set_cursor(enter_serial, Some(&cursor_surface), 100, 100);
    let cyan: [u8; 4] = [0, 255, 255, 255]; // theme-ratchet: content
    let cyan2: [u8; 4] = [0, 240, 240, 255]; // theme-ratchet: content
    let released_withheld = Arc::new(AtomicUsize::new(0));
    let (_b1, _f1) = paint_tracked(
        &probe,
        &cursor_surface,
        (820, 620),
        cyan,
        Arc::clone(&released_withheld),
    );
    session.roundtrip(&mut probe);
    let snapshot = session
        .runtime
        .wayland
        .client_cursor_surface_to_draw_at(hotspot)
        .expect("client cursor snapshot");
    assert!(
        snapshot.withheld,
        "giant cursor touching copy must be withheld"
    );
    let withheld_frame = session.render_output(OUTPUT);
    // Microphone slot pixels are unchanged, and the giant cyan picture is absent.
    for y in mic_button.y..mic_button.bottom() {
        for x in mic_button.x..mic_button.right() {
            assert_eq!(
                withheld_frame.pixel(x as u32, y as u32),
                baseline.pixel(x as u32, y as u32),
                "microphone notice pixel ({x}, {y}) altered by withheld cursor"
            );
        }
    }
    assert_eq!(
        withheld_frame.pixel((win_rect.x + 20) as u32, (win_rect.y + 20) as u32),
        window_fill,
        "giant withheld cursor picture must not be drawn over the window"
    );

    // Committing a new buffer while withheld produces non-empty frame damage,
    // frame callback, Presented without ZeroCopy, buffer release, and keeps
    // the underlying surface Presented.
    probe.state.events.clear();
    probe.state.presentation_flags.clear();
    let callbacks_before = probe.state.windows[window].frames_done;
    probe.frame_on_surface(&cursor_surface, window);
    probe.presentation_feedback(&cursor_surface, 201);
    probe.presentation_feedback(&under, 202);
    probe.paint_whole_surface(&under, (8, 8), &under_fill.repeat(64));
    let (_b2, _f2) = paint_tracked(
        &probe,
        &cursor_surface,
        (820, 620),
        cyan2,
        Arc::clone(&released_withheld),
    );
    session.roundtrip(&mut probe);
    session.advance_a_frame();
    let withheld_update = session.render_output(OUTPUT);
    session.roundtrip(&mut probe);
    assert!(
        !withheld_update.damage.is_empty(),
        "new commit of a withheld cursor must leave damage in the frame"
    );
    assert_eq!(
        probe.state.windows[window].frames_done,
        callbacks_before + 1,
        "withheld cursor still receives frame callbacks"
    );
    assert!(
        probe.state.events.contains(&ProbeEvent::Presented(201))
            && !probe.state.events.contains(&ProbeEvent::Discarded(201)),
        "withheld cursor must be answered Presented: {:?}",
        probe.state.events
    );
    let flags_withheld = probe
        .state
        .presentation_flags
        .iter()
        .find_map(|&(tag, flags)| (tag == 201).then_some(flags))
        .expect("presentation flags recorded for withheld cursor");
    assert_eq!(
        flags_withheld & wp_presentation_feedback::Kind::ZeroCopy.bits(),
        0,
        "withheld cursor must never carry ZeroCopy flag"
    );
    assert!(
        probe.state.events.contains(&ProbeEvent::Presented(202))
            && !probe.state.events.contains(&ProbeEvent::Discarded(202)),
        "surface beneath withheld cursor must be Presented: {:?}",
        probe.state.events
    );
    assert!(
        released_withheld.load(Ordering::SeqCst) >= 1,
        "replaced buffer of withheld cursor must be released"
    );

    // 2. Small opaque cursor away from the copy: drawn, same feedback/release,
    // no ZeroCopy flag, and underlying surface STILL Presented (not Discarded).
    set_opaque(&probe, &cursor_surface, (16, 16));
    pointer.set_cursor(enter_serial, Some(&cursor_surface), 0, 0);
    let released_drawn = Arc::new(AtomicUsize::new(0));
    let (_b3, _f3) = paint_tracked(
        &probe,
        &cursor_surface,
        (16, 16),
        cyan,
        Arc::clone(&released_drawn),
    );
    session.roundtrip(&mut probe);
    assert!(
        !session
            .runtime
            .wayland
            .client_cursor_surface_to_draw_at(hotspot)
            .expect("drawn cursor snapshot")
            .withheld,
        "small cursor away from foreground must not be withheld"
    );
    let drawn_frame = session.render_output(OUTPUT);
    assert_eq!(
        drawn_frame.pixel((hotspot.x as i32 + 8) as u32, (hotspot.y as i32 + 8) as u32),
        cyan,
        "cursor moved clear of the copy must be drawn again"
    );

    probe.state.events.clear();
    probe.state.presentation_flags.clear();
    let callbacks_before = probe.state.windows[window].frames_done;
    probe.frame_on_surface(&cursor_surface, window);
    probe.presentation_feedback(&cursor_surface, 203);
    probe.presentation_feedback(&under, 204);
    probe.paint_whole_surface(&under, (8, 8), &under_fill.repeat(64));
    let (_b4, _f4) = paint_tracked(
        &probe,
        &cursor_surface,
        (16, 16),
        cyan2,
        Arc::clone(&released_drawn),
    );
    session.roundtrip(&mut probe);
    session.advance_a_frame();
    let drawn_update = session.render_output(OUTPUT);
    session.roundtrip(&mut probe);
    assert!(!drawn_update.damage.is_empty());
    assert_eq!(
        probe.state.windows[window].frames_done,
        callbacks_before + 1
    );
    assert!(
        probe.state.events.contains(&ProbeEvent::Presented(203))
            && !probe.state.events.contains(&ProbeEvent::Discarded(203)),
        "drawn cursor must be answered Presented: {:?}",
        probe.state.events
    );
    let flags_drawn = probe
        .state
        .presentation_flags
        .iter()
        .find_map(|&(tag, flags)| (tag == 203).then_some(flags))
        .expect("presentation flags recorded for drawn cursor");
    assert_eq!(
        flags_drawn & wp_presentation_feedback::Kind::ZeroCopy.bits(),
        0,
        "drawn cursor must never carry ZeroCopy flag"
    );
    assert!(
        probe.state.events.contains(&ProbeEvent::Presented(204))
            && !probe.state.events.contains(&ProbeEvent::Discarded(204)),
        "surface wholly beneath an opaque drawn cursor must stay Presented: {:?}",
        probe.state.events
    );
    assert!(
        released_drawn.load(Ordering::SeqCst) >= 1,
        "replaced buffer of drawn cursor must be released"
    );

    // 3. Agent pointer as the only foreground element: same withholding rule.
    server.stop_recording(recording);
    session.wait_for("microphone foreground copy to clear", |session| {
        session.advance(Duration::from_millis(50));
        session
            .runtime
            .wayland
            .desktop_appearance
            .foreground
            .is_empty()
    });
    session.runtime.wayland.desktop_appearance.foreground =
        vec![crate::desktop_protocol::SolidSceneElement {
            rectangle: crate::desktop_protocol::SceneRect::from_logical(Rect {
                x: hotspot.x as i32 + 4,
                y: hotspot.y as i32 + 4,
                width: 8,
                height: 8,
            }),
            rgba: [255, 160, 0, 255], // theme-ratchet: content
            pointer_opaque: false,
        }];
    assert!(
        session
            .runtime
            .wayland
            .client_cursor_surface_to_draw_at(hotspot)
            .expect("cursor over agent foreground")
            .withheld,
        "cursor touching an agent's pointer in foreground must be withheld"
    );
    session
        .runtime
        .wayland
        .desktop_appearance
        .foreground
        .clear();
    assert!(
        !session
            .runtime
            .wayland
            .client_cursor_surface_to_draw_at(hotspot)
            .expect("cursor after clearing foreground")
            .withheld
    );

    // 4. Modal case: fullscreen window + microphone recording raises the
    // "Microphone in use" plate on Modal. A cursor reaching over the plate
    // from a hotspot beside it leaves the plate's pixels unchanged.
    // The bar says it is recording first: a plate raised before that is the
    // amber one, which changes as soon as the server lists the stream.
    let _recording2 = server.start_recording();
    session.wait_for_recording_notice();
    probe.set_fullscreen(&mut session, window);
    probe.draw_solid(&mut session, window, window_fill);
    session.wait_for("Modal microphone plate to appear", |session| {
        session.advance(Duration::from_millis(50));
        session.runtime.wayland.desktop_appearance.scene_plane == ScenePlane::Modal
            && session
                .runtime
                .wayland
                .desktop_scene
                .iter()
                .any(|el| el.pointer_opaque)
    });
    let plate_rect = {
        let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
        let scene_rect = session
            .runtime
            .wayland
            .desktop_scene
            .iter()
            .filter(|el| el.pointer_opaque)
            .map(|el| el.rectangle)
            .max_by_key(|r| i64::from(r.width) * i64::from(r.height))
            .expect("Modal microphone plate has a pointer-opaque ground");
        Rect {
            x: scene_rect.x / unit,
            y: scene_rect.y / unit,
            width: scene_rect.width / unit,
            height: scene_rect.height / unit,
        }
    };
    let beside_plate = point(
        f64::from((plate_rect.x - 60).max(20)),
        f64::from((plate_rect.y - 40).max(20)),
    );
    session.move_pointer(beside_plate);
    session.roundtrip(&mut probe);
    let modal_serial = probe.enter_serial(window).unwrap_or(enter_serial);
    // Clear probe cursor to render baseline Modal plate.
    pointer.set_cursor(modal_serial, None, 0, 0);
    session.roundtrip(&mut probe);
    let baseline_modal = session.render_output(OUTPUT);
    // Re-attach giant cursor reaching from beside the plate across the plate.
    set_opaque(&probe, &cursor_surface, (820, 620));
    pointer.set_cursor(modal_serial, Some(&cursor_surface), 400, 300);
    let (_b5, _f5) = paint_tracked(
        &probe,
        &cursor_surface,
        (820, 620),
        cyan,
        Arc::new(AtomicUsize::new(0)),
    );
    session.roundtrip(&mut probe);
    assert!(
        session
            .runtime
            .wayland
            .client_cursor_surface_to_draw_at(beside_plate)
            .expect("modal withheld cursor")
            .withheld,
        "cursor reaching over Modal microphone plate must be withheld"
    );
    let with_cursor_modal = session.render_output(OUTPUT);
    for y in plate_rect.y..plate_rect.bottom() {
        for x in plate_rect.x..plate_rect.right() {
            assert_eq!(
                with_cursor_modal.pixel(x as u32, y as u32),
                baseline_modal.pixel(x as u32, y as u32),
                "Modal microphone plate pixel ({x}, {y}) altered by client cursor"
            );
        }
    }
    drop(under_role);
}
