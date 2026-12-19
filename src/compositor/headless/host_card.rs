//! Only the Mutator and SeedDesk's own Settings can say one of their windows
//! shows something the person decides, and the broker counts it from the surface's next commit
//! on, so the frame that first shows the card is the first that carries it.
//! Any program can independently restrict effects over its private fields.

use super::probe::*;
use super::*;
use crate::compositor::{
    hardware_outputs::render_daemon_frame_request, wayland_extensions::committed_host_card,
};

// Put an ordinary frame between private frames to catch stale state.
const CARD_AND_FIELD: [(bool, bool); 5] = [
    (false, false),
    (true, false),
    (false, false),
    (false, true),
    (false, false),
];

fn repository_theme_hint() -> crate::desktop_protocol::ActiveThemeHint {
    crate::desktop_protocol::ActiveThemeHint {
        reference: "repository:demo:veil".to_owned(),
        commit: Some("a".repeat(40)),
        ..crate::desktop_protocol::ActiveThemeHint::default()
    }
}

fn built_in_theme_hint() -> crate::desktop_protocol::ActiveThemeHint {
    crate::desktop_protocol::ActiveThemeHint {
        reference: "sci-fi".to_owned(),
        ..crate::desktop_protocol::ActiveThemeHint::default()
    }
}

#[test]
fn the_mutator_marks_its_window_as_showing_a_card_from_its_next_commit() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut mutator, window) =
        session.open_window_as(ProbeIdentity::new("mutator", 1), "Mutator", (400, 300));
    let surface = session.window_surface("Mutator");
    let card = mutator.host_card(window);

    card.set_shown(1);
    session.roundtrip(&mut mutator);
    assert!(
        !committed_host_card(&surface),
        "nothing counts before the surface commits"
    );
    mutator.draw(&mut session, window);
    assert!(committed_host_card(&surface));
    // Told to every display's frames while its window is shown on any.
    let request = |session: &HeadlessSession, windows: &[WindowSnapshot], output| {
        let runtime = &session.runtime;
        let pointer = runtime.model.pointer();
        render_daemon_frame_request(&runtime.wayland, windows, pointer, false, output, 1)
    };
    let shown = |session: &HeadlessSession| {
        let windows = session.runtime.wayland.window_snapshots();
        let told = [1, 2].map(|output| request(session, &windows, output).host_card_shown);
        assert_eq!(told[0], told[1]);
        let desktop = session.runtime.wayland.observed_target_geometry();
        assert_eq!(desktop.host_card_shown, told[0]);
        assert!(!desktop.caret_sensitive);
        told[0]
    };
    assert!(shown(&session));
    assert!(!request(&session, &[], 1).host_card_shown);

    card.set_shown(0);
    session.roundtrip(&mut mutator);
    assert!(
        committed_host_card(&surface),
        "still shown until the commit"
    );
    mutator.draw(&mut session, window);
    assert!(!committed_host_card(&surface));
    assert!(!shown(&session));

    // Withdrawing the marker clears it with the next commit too.
    card.set_shown(1);
    mutator.draw(&mut session, window);
    assert!(committed_host_card(&surface));
    card.destroy();
    session.roundtrip(&mut mutator);
    assert!(
        shown(&session),
        "the visible buffer still contains the card"
    );
    mutator.draw(&mut session, window);
    assert!(!committed_host_card(&surface));
    assert!(!shown(&session));

    // A fresh marker is allowed on the same surface. An inert duplicate
    // cannot hide its card by clearing the flag or going away.
    let renewed = mutator.host_card(window);
    renewed.set_shown(1);
    let duplicate = mutator.host_card(window);
    duplicate.set_shown(0);
    duplicate.destroy();
    mutator.draw(&mut session, window);
    assert!(shown(&session));
}

#[test]
fn local_renderer_draws_a_card_without_screen_effect_or_window_transform() {
    use crate::desktop_protocol::GpuScene;
    use crate::generation_primitives::builders;
    use seeddesk_ui::appearance::effect;

    seeddesk_test_seal::seal_test!();
    let output = "Virtual-1";
    let mut session = HeadlessSession::start_software(output, 800, 600);
    session.move_pointer(point(780.0, 580.0));
    let (mut settings, window) =
        session.open_window_as(ProbeIdentity::new("settings", 1), "Settings", (300, 200));
    let id = session.window_id("Settings");
    let area = session.client_rectangle(id);
    let card = settings.host_card(window);
    let ink = [200, 40, 80, 255];
    let program = effect::program(&[effect::example("scanlines").unwrap()], true)
        .unwrap()
        .unwrap();
    let effect = builders::full_screen_effect(program.source, program.parameters);
    let mut faded = builders::window_transform(id);
    faded.opacity = 0;
    for (decision, field) in CARD_AND_FIELD {
        card.set_shown(u32::from(decision));
        settings.set_sensitive_input(window, field);
        settings.draw_solid(&mut session, window, ink);
        for (repository, hint) in [
            (true, Some(repository_theme_hint())),
            (false, Some(built_in_theme_hint())),
        ] {
            for (screen, window) in [(true, false), (false, true), (true, true)] {
                session
                    .adopt_gpu_scene(GpuScene {
                        theme_hint: hint.clone(),
                        effect: screen.then(|| effect.clone()),
                        windows: if window { vec![faded.clone()] } else { vec![] },
                        ..GpuScene::default()
                    })
                    .unwrap();
                let frame = session.render_output(output);
                let plain = (40..56)
                    .all(|dy| frame.pixel((area.x + 40) as u32, (area.y + dy) as u32) == ink);
                assert_eq!(
                    plain,
                    repository && (decision || field),
                    "repo {repository}, screen {screen}, window {window}, card {decision}, field {field}"
                );
            }
        }
    }
}

/// Keep the exact same desktop revision while only the committed window
/// changes. The control next to the decorative solids must stay in place.
#[test]
fn local_private_frame_withdraws_stale_decorations_before_a_desktop_reply() {
    use crate::desktop_protocol::{GpuScene, SceneBox, SceneRect, SolidSceneElement};
    use crate::generation_primitives::builders;

    seeddesk_test_seal::seal_test!();
    let output = "Virtual-1";
    let mut session = HeadlessSession::start_software(output, 800, 600);
    session.move_pointer(point(780.0, 580.0));
    let (mut settings, window) =
        session.open_window_as(ProbeIdentity::new("settings", 1), "Settings", (300, 200));
    let area = session.client_rectangle(session.window_id("Settings"));
    let card = settings.host_card(window);
    let ink = [200, 40, 80, 255];
    let art = [0, 255, 0, 255];
    let tile = |offset| {
        SceneRect::from_logical(Rect {
            x: area.x + offset,
            y: area.y + 40,
            width: 16,
            height: 16,
        })
    };
    let revision = session.runtime.wayland.desktop_scene_revision + 1;
    for (decision, field) in CARD_AND_FIELD {
        let private = decision || field;
        card.set_shown(u32::from(decision));
        settings.set_sensitive_input(window, field);
        settings.draw_solid(&mut session, window, ink);
        let state = &mut session.runtime.wayland;
        state.desktop_scene = vec![
            SolidSceneElement {
                rectangle: tile(40),
                rgba: art,
                pointer_opaque: false,
            },
            SolidSceneElement {
                rectangle: tile(80),
                rgba: art,
                pointer_opaque: true,
            },
        ];
        state.desktop_scene_rasters.clear();
        state.desktop_scene_revision = revision;
        state.desktop_appearance.gpu_scene = GpuScene {
            theme_hint: Some(repository_theme_hint()),
            scene_decorations: vec![[0, 1]],
            scene_boxes: vec![SceneBox {
                solid_elements_before: 0,
                value: builders::shaped_box(tile(60), art),
                clip: vec![],
            }],
            ..GpuScene::default()
        };
        let frame = session.render_output(output);
        let pixel = |offset| frame.pixel((area.x + offset) as u32, (area.y + 48) as u32);
        assert_eq!(pixel(88), art);
        for x in 40..56 {
            assert_eq!(pixel(x), if private { ink } else { art });
        }
        assert_eq!(pixel(68), if private { ink } else { art });

        // With a built-in theme active, the same card or field keeps the
        // desktop's own decorations visible.
        session
            .runtime
            .wayland
            .desktop_appearance
            .gpu_scene
            .theme_hint = Some(built_in_theme_hint());
        let frame = session.render_output(output);
        let pixel = |offset| frame.pixel((area.x + offset) as u32, (area.y + 48) as u32);
        assert_eq!(pixel(88), art);
        for x in 40..56 {
            assert_eq!(pixel(x), art);
        }
        assert_eq!(pixel(68), art);
    }
}

/// A neighbouring window and its chrome can bend past their original
/// bounds. Commit a private buffer before the next desktop reply, then
/// clear it with the same scene still installed.
#[test]
fn a_private_buffer_flattens_neighbouring_meshes_on_screen_and_in_capture() {
    use super::bend_tests::{bend, start, OUTPUT};
    use super::placed_backdrop_tests::capture;
    use crate::desktop_protocol::{GpuScene, ScenePresentation, SceneRect, SolidSceneElement};
    use crate::generation_primitives::builders;

    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_other, _) = session.open_window("Neighbour", (160, 120));
    let other = session.window_id("Neighbour");
    let surface = session.window_surface("Neighbour");
    let (mut settings, window) =
        session.open_window_as(ProbeIdentity::new("settings", 1), "Settings", (300, 200));
    let area = session.client_rectangle(session.window_id("Settings"));
    let card = settings.host_card(window);
    let ink = [200, 40, 80, 255];
    let art = [0, 255, 0, 255];
    let tile = Rect {
        x: area.x + 60,
        y: area.y - 16,
        width: 16,
        height: 16,
    };
    let x = (tile.x + 8) as u32;
    let y = (tile.y + 72) as u32;
    let mut transform = builders::window_transform(other);
    let mut mesh = bend(session.client_rectangle(other), [2, 2], |_, _| [0, 64], 0);
    mesh.keeps_input = true;
    transform.deform = Some(mesh);
    let run = ScenePresentation {
        solid_elements: [0, 1],
        opacity: 1000,
        scale: [1000; 2],
        pivot: [0; 2],
        translation: [0; 2],
        effect: None,
        track: None,
        deform: Some(bend(tile, [2, 2], |_, _| [0, 64], 0)),
    };
    let revision = session.runtime.wayland.desktop_scene_revision + 1;
    for (decision, field) in CARD_AND_FIELD {
        let private = decision || field;
        card.set_shown(u32::from(decision));
        settings.set_sensitive_input(window, field);
        settings.draw_solid(&mut session, window, ink);
        let state = &mut session.runtime.wayland;
        state.desktop_scene = vec![SolidSceneElement {
            rectangle: SceneRect::from_logical(tile),
            rgba: art,
            pointer_opaque: false,
        }];
        state.desktop_scene_rasters.clear();
        state.desktop_scene_revision = revision;
        state.desktop_capture_scene.clone_from(&state.desktop_scene);
        state.desktop_capture_scene_rasters.clear();
        state.desktop_capture_scene_revision = revision;
        state.desktop_appearance.gpu_scene = GpuScene {
            theme_hint: Some(repository_theme_hint()),
            windows: vec![transform.clone()],
            scene_presentations: vec![run.clone()],
            capture_presentations: vec![run.clone()],
            ..GpuScene::default()
        };
        let snapshots = state.window_snapshots();
        let neighbour = snapshots.iter().find(|w| w.surface == surface).unwrap();
        assert!(!neighbour.private_input);
        let bent = neighbour
            .visual
            .as_ref()
            .is_some_and(|v| v.deform.is_some());
        let frame = session.render_output(OUTPUT);
        let recorded = capture(&mut session, true);
        let index = (y * frame.identity.width + x) as usize * 4;
        let wanted = if private { ink } else { art };
        assert_eq!(frame.pixel(x, y), wanted);
        assert_eq!(&recorded[index..index + 4], &wanted);
        assert_eq!(bent, !private);

        // Under a built-in theme the neighbouring bend stays active.
        session
            .runtime
            .wayland
            .desktop_appearance
            .gpu_scene
            .theme_hint = Some(built_in_theme_hint());
        let snapshots = session.runtime.wayland.window_snapshots();
        let neighbour = snapshots.iter().find(|w| w.surface == surface).unwrap();
        assert!(neighbour
            .visual
            .as_ref()
            .is_some_and(|v| v.deform.is_some()));
        let frame = session.render_output(OUTPUT);
        assert_eq!(frame.pixel(x, y), art);
    }
}

#[test]
fn settings_marks_its_window_as_showing_a_card_from_its_next_commit() {
    use seeddesk_protocol_clients::host_card::seeddesk_host_card_manager_v1::SeeddeskHostCardManagerV1;

    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut settings, window) =
        session.open_window_as(ProbeIdentity::new("settings", 1), "Settings", (400, 300));
    let surface = session.window_surface("Settings");
    // Existing clients still bind the original manager version.
    let manager: SeeddeskHostCardManagerV1 =
        settings.bind_global("seeddesk_host_card_manager_v1", 1);
    let card = manager.get_host_card(&settings.window_surface(window), &settings.handle(), ());

    card.set_shown(1);
    session.roundtrip(&mut settings);
    assert!(
        !committed_host_card(&surface),
        "nothing counts before the surface commits"
    );
    settings.draw(&mut session, window);
    assert!(committed_host_card(&surface));

    card.set_shown(0);
    settings.draw(&mut session, window);
    assert!(!committed_host_card(&surface));
}

#[test]
fn another_program_cannot_mark_its_window_as_showing_a_card() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut other, window) =
        session.open_window_as(ProbeIdentity::new("text-editor", 1), "Editor", (400, 300));
    let surface = session.window_surface("Editor");
    let card = other.host_card(window);
    card.set_shown(1);
    other.draw(&mut session, window);
    assert!(!committed_host_card(&surface));
    let runtime = &session.runtime;
    let windows = runtime.wayland.window_snapshots();
    let pointer = runtime.model.pointer();
    let request = render_daemon_frame_request(&runtime.wayland, &windows, pointer, false, 1, 1);
    assert!(!request.host_card_shown);
    // The inert marker keeps the program connected and drawing.
    card.set_shown(0);
    other.draw(&mut session, window);
    assert!(!committed_host_card(&surface));
}

#[test]
fn an_unfocused_window_protects_its_first_private_buffer_without_a_card_or_input_method() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut app, window) = session.open_window("Editor", (400, 300));
    let surface = session.window_surface("Editor");
    let (mut other, _) = session.open_window("Other", (300, 240));
    session.focus_window(&mut other, "Other");
    let check = |session: &HeadlessSession, private: bool| {
        let runtime = &session.runtime;
        let wayland = &runtime.wayland;
        assert_eq!(wayland.focused_window, Some(session.window_id("Other")));
        let desktop = wayland.observed_target_geometry();
        assert!(!desktop.host_card_shown);
        assert!(!committed_host_card(&surface));
        assert_eq!(desktop.caret_sensitive, private);
        assert!(
            !desktop.focused_caret_sensitive,
            "an unfocused sensitive window does not mark the focused caret sensitive"
        );
        let windows = wayland.window_snapshots();
        assert_eq!(windows.len(), 2);
        for snapshot in &windows {
            assert_eq!(
                snapshot.private_input,
                private && snapshot.surface == surface
            );
        }
        let request =
            render_daemon_frame_request(wayland, &windows, runtime.model.pointer(), false, 1, 1);
        assert_eq!(request.host_card_shown, private);
    };

    app.set_sensitive_input(window, true);
    session.roundtrip(&mut app);
    check(&session, false);
    app.draw_without_the_generation(&mut session, window);
    check(&session, true);
    app.draw(&mut session, window);
    check(&session, true);
    app.set_sensitive_input(window, false);
    session.roundtrip(&mut app);
    check(&session, true);
    app.draw_without_the_generation(&mut session, window);
    check(&session, false);
    app.set_sensitive_input(window, false);
    app.set_sensitive_input(window, true);
    app.draw(&mut session, window);
    check(&session, true);
    app.close_window(&mut session, window);
    assert!(
        !session
            .runtime
            .wayland
            .observed_target_geometry()
            .caret_sensitive
    );
    assert!(session
        .runtime
        .wayland
        .window_snapshots()
        .iter()
        .all(|w| !w.private_input));
}

#[test]
fn clearing_a_field_or_destroying_a_card_keeps_the_other_protection() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut settings, window) =
        session.open_window_as(ProbeIdentity::new("settings", 1), "Settings", (400, 300));
    let card = settings.host_card(window);
    let check = |session: &HeadlessSession, decision: bool, field: bool| {
        let wayland = &session.runtime.wayland;
        let desktop = wayland.observed_target_geometry();
        assert_eq!(desktop.host_card_shown, decision);
        assert_eq!(desktop.caret_sensitive, field);
        assert_eq!(
            wayland.window_snapshots()[0].private_input,
            decision || field
        );
    };

    card.set_shown(1);
    settings.set_sensitive_input(window, true);
    settings.draw(&mut session, window);
    check(&session, true, true);
    settings.set_sensitive_input(window, false);
    settings.draw(&mut session, window);
    check(&session, true, false);
    settings.set_sensitive_input(window, true);
    settings.draw(&mut session, window);
    card.destroy();
    settings.draw(&mut session, window);
    check(&session, false, true);
    settings.set_sensitive_input(window, false);
    settings.draw(&mut session, window);
    check(&session, false, false);
    settings.set_sensitive_input(window, true);
    settings.draw(&mut session, window);
    check(&session, false, true);
    settings.minimize(&mut session, window);
    let desktop = session.runtime.wayland.observed_target_geometry();
    assert!(!desktop.caret_sensitive);
    assert!(session.runtime.wayland.window_snapshots().is_empty());
}

/// Two displays side by side, 800 by 600 each at 100 %, drawn by the
/// broker's own renderer.
fn two_displays() -> HeadlessSession {
    let display = |name: &str, x: i32| {
        serde_json::json!({
            "name": name,
            "enabled": true,
            "x": x,
            "y": 0,
            "mode": { "width": 800, "height": 600, "refresh_mhz": 60_000 },
            "scale_percent": 100,
            "primary": x == 0,
        })
    };
    let store = serde_json::json!({
        "schema": 2,
        "displays": [display("Virtual-1", 0), display("Virtual-2", 800)],
        "generation": { "hidden_bars": [] },
    });
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[
            VirtualDisplay::with_modes("Virtual-1", &[(800, 600, 60)]),
            VirtualDisplay::with_modes("Virtual-2", &[(800, 600, 60)]),
        ])
        .store(serde_json::to_vec(&store).expect("a store document")),
    );
    session.enable_software_rendering();
    session
}

/// A card pauses the screen effect only on the display showing it. The
/// display beside it keeps its effect, while every display's frames still
/// tell the theme's programs that a card shows.
#[test]
fn a_card_pauses_the_screen_effect_only_on_its_own_display() {
    use crate::desktop_protocol::GpuScene;
    use crate::generation_primitives::builders;
    use seeddesk_ui::appearance::effect;

    seeddesk_test_seal::seal_test!();
    let mut session = two_displays();
    let (mut settings, window) =
        session.open_window_as(ProbeIdentity::new("settings", 1), "Settings", (300, 200));
    let card = settings.host_card(window);
    let program = effect::program(&[effect::example("scanlines").unwrap()], true)
        .unwrap()
        .unwrap();
    let effect = builders::full_screen_effect(program.source, program.parameters);
    let displays = session
        .runtime
        .virtual_outputs
        .values()
        .map(|surface| (surface.output.name(), surface.rectangle))
        .collect::<Vec<_>>();
    let sampling = |session: &HeadlessSession, name: &str| {
        session
            .runtime
            .virtual_outputs
            .values()
            .find(|surface| surface.output.name() == name)
            .expect("the display stands")
            .effect_watchdog
            .sampling
    };
    for shown in [false, true, false] {
        card.set_shown(u32::from(shown));
        settings.draw_solid(&mut session, window, [200, 40, 80, 255]);
        let windows = session.runtime.wayland.window_snapshots();
        let outer = windows
            .iter()
            .find(|window| window.surface == session.window_surface("Settings"))
            .expect("the window shows")
            .outer_rectangle;
        let holding = displays
            .iter()
            .filter(|(_, display)| rectangles_intersect(outer, *display))
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        assert_eq!(holding.len(), 1, "the window stands on one display");
        for (repository, hint) in [
            (true, Some(repository_theme_hint())),
            (false, Some(built_in_theme_hint())),
        ] {
            session
                .adopt_gpu_scene(GpuScene {
                    theme_hint: hint,
                    effect: Some(effect.clone()),
                    ..GpuScene::default()
                })
                .unwrap();
            for (name, _) in &displays {
                session.render_output(name);
                let on_card = *name == holding[0];
                assert_eq!(
                    sampling(&session, name),
                    !(repository && shown && on_card),
                    "{name}, repo {repository}, card shown {shown}, on the card's display {on_card}"
                );
                let pointer = session.runtime.model.pointer();
                for output in [1, 2] {
                    let request = render_daemon_frame_request(
                        &session.runtime.wayland,
                        &windows,
                        pointer,
                        false,
                        output,
                        1,
                    );
                    assert_eq!(request.host_card_shown, shown);
                }
            }
        }
    }
}

/// SeedDesk's own swinging pointer keeps swinging over a card's window (even
/// while a repository theme is active), and pauses only on the exclusive plane.
#[test]
fn a_card_leaves_the_pointer_swinging_while_exclusive_stills_it() {
    use super::software_rendering::SoftwareFrame;
    use crate::desktop_protocol::{CursorSwing, CursorSwingLink, CursorSwingPhysics, ScenePlane};
    use crate::model::Point;

    seeddesk_test_seal::seal_test!();
    let output = "Virtual-1";
    let mut session = HeadlessSession::start_software(output, 800, 600);
    let (mut mutator, window) =
        session.open_window_as(ProbeIdentity::new("mutator", 1), "Mutator", (650, 200));
    let card = mutator.host_card(window);
    let ink = [200, 40, 80, 255];
    card.set_shown(1);
    mutator.draw_solid(&mut session, window, ink);
    assert!(
        session
            .runtime
            .wayland
            .window_snapshots()
            .into_iter()
            .any(|window| window.private_input),
        "the card's window is marked"
    );
    // The desktop answers every motion with its own pointer, which does not
    // swing; the test's pointer is laid over each answer before it is drawn:
    // a green bar four pixels wide hanging twenty pixels below the hotspot.
    let declare = |session: &mut HeadlessSession, plane: ScenePlane| {
        let state = &mut session.runtime.wayland;
        state.desktop_appearance.scene_plane = plane;
        state.desktop_appearance.gpu_scene.theme_hint = Some(repository_theme_hint());
        state.desktop_appearance.cursor_presentation = CursorPresentation::Generation;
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
    };
    let carry = |session: &mut HeadlessSession, from: Point, steps: u32, plane: ScenePlane| {
        let mut at = from;
        for step in 0..=steps {
            if step > 0 {
                session.advance(Duration::from_millis(8));
            }
            at = point(from.x + f64::from(step) * 4.0, from.y);
            session.move_pointer(at);
            declare(session, plane);
            session.render_output(output);
        }
        at
    };
    let is_green = |frame: &SoftwareFrame, x: i32, y: i32| {
        let [red, green, _, _] = frame.pixel(x as u32, y as u32);
        green > 200 && red < 60
    };
    let trailing = |frame: &SoftwareFrame, at: Point| {
        let (x, y) = (at.x as i32, at.y as i32);
        (y..y + 25)
            .flat_map(|row| (x - 30..x - 3).map(move |column| (column, row)))
            .filter(|(column, row)| is_green(frame, *column, *row))
            .count()
    };
    let hangs_straight = |frame: &SoftwareFrame, at: Point| {
        let (x, y) = (at.x as i32, at.y as i32);
        (y + 2..y + 18).all(|row| is_green(frame, x + 1, row))
    };

    // On the card's own window the pointer keeps swinging freely.
    let content = session.client_rectangle(session.window_id("Mutator"));
    let inside = point(f64::from(content.x + 20), f64::from(content.y + 20));
    let at = carry(&mut session, inside, 150, ScenePlane::Chrome);
    assert!(
        content.contains(at),
        "pointer stayed inside the card window"
    );
    let frame = session.render_output(output);
    assert!(
        trailing(&frame, at) > 20,
        "the pointer over the card did not swing, turned {:?}",
        session.runtime.wayland.cursor_swing.turns()
    );

    // On the exclusive plane (lock screen / exclusive consent) it stands
    // upright and still.
    let at = carry(&mut session, inside, 30, ScenePlane::Exclusive);
    let frame = session.render_output(output);
    assert!(
        hangs_straight(&frame, at) && trailing(&frame, at) == 0,
        "the pointer swung on the exclusive plane"
    );
}

/// A card withholds other windows' shaders and bending only from frames of
/// the display it stands on, and tells the desktop where it stands, so the
/// desktop pauses its own play only there too.
#[test]
fn a_card_withholds_window_shaders_only_from_its_own_display() {
    use crate::desktop_protocol::{
        GpuScene, WindowEffect, WindowVisualTransform, WINDOW_EFFECT_MORE_PARAMETER_COUNT,
        WINDOW_EFFECT_PARAMETER_COUNT,
    };
    use crate::generation_primitives::builders;
    const EFFECT: &str = "vec4 seeddesk_window_effect(vec2 point, vec4 colour) {\n\
         return point.x < 0.5 ? colour : vec4(0.0);\n}";

    seeddesk_test_seal::seal_test!();
    let mut session = two_displays();
    let (_painted, _) = session.open_window("Painted", (200, 150));
    let painted = session.window_id("Painted");
    let (mut settings, window) =
        session.open_window_as(ProbeIdentity::new("settings", 1), "Settings", (300, 200));
    let card = settings.host_card(window);
    let displays = session
        .runtime
        .virtual_outputs
        .values()
        .map(|surface| surface.rectangle)
        .collect::<Vec<_>>();
    let settings_surface = session.window_surface("Settings");
    for shown in [false, true, false] {
        card.set_shown(u32::from(shown));
        settings.draw_solid(&mut session, window, [200, 40, 80, 255]);
        let content = session.client_rectangle(painted);
        for (repository, hint) in [
            (true, Some(repository_theme_hint())),
            (false, Some(built_in_theme_hint())),
        ] {
            session
                .adopt_gpu_scene(GpuScene {
                    theme_hint: hint,
                    windows: vec![WindowVisualTransform {
                        effect: Some(WindowEffect {
                            program: 0,
                            parameters: [0; WINDOW_EFFECT_PARAMETER_COUNT],
                            more_parameters: [0; WINDOW_EFFECT_MORE_PARAMETER_COUNT],
                            progress: 1000,
                            frame: [content.x, content.y, content.width, content.height]
                                .map(|value| value * SCENE_UNITS_PER_PIXEL),
                            time_ms: 0,
                            overlay: None,
                        }),
                        ..builders::window_transform(painted)
                    }],
                    window_effects: vec![EFFECT.into()],
                    ..GpuScene::default()
                })
                .unwrap();
            let wayland = &session.runtime.wayland;
            let outer = wayland
                .window_snapshots()
                .into_iter()
                .find(|window| window.surface == settings_surface)
                .expect("the card's window shows")
                .outer_rectangle;
            let shaded = |windows: Vec<WindowSnapshot>| {
                windows
                    .into_iter()
                    .find(|window| window.surface != settings_surface)
                    .and_then(|window| window.visual)
                    .is_some_and(|visual| visual.effect.is_some())
            };
            for display in &displays {
                let on_card = rectangles_intersect(outer, *display);
                assert_eq!(
                    shaded(wayland.window_snapshots_on(Some(*display))),
                    !(repository && shown && on_card),
                    "repo {repository}, card shown {shown}, on the card's display {on_card}"
                );
            }
            assert_eq!(shaded(wayland.window_snapshots()), !(repository && shown));
            let told = wayland.observed_target_geometry();
            assert_eq!(told.host_card_shown, shown);
            assert_eq!(
                told.private_areas,
                if shown { vec![outer] } else { Vec::new() }
            );
        }
    }
}
