//! Runs of the shell's own art presented apart (desktop API 81): kept in a
//! texture of their own and drawn faded, scaled and moved among the art in
//! front of and behind them, with the production GLES renderer.
use super::placed_backdrop_tests::{
    banded_client, capture, logical, matches, render_whole, start, ShellScene, OUTPUT,
};
use super::software_rendering::SoftwareFrame;
use super::*;
use crate::desktop_protocol::{
    BoxCorner, BoxShape, SceneBackdrop, SceneBox, ScenePresentation, MAX_SCENE_PRESENTATIONS,
};
use crate::generation_primitives::builders;

const WIDTH: usize = 800;

/// A run: a panel with a smaller plate on it, between the two minimum-alpha
/// markers a generation lays at its ends, front to back.
const PANEL: [i32; 4] = [100, 380, 120, 80];
const PLATE: [i32; 4] = [110, 390, 40, 20];
const PANEL_RGBA: [u8; 4] = [200, 100, 40, 255];
const PLATE_RGBA: [u8; 4] = [30, 30, 200, 255];

fn solid(rectangle: [i32; 4], rgba: [u8; 4]) -> SolidSceneElement {
    SolidSceneElement {
        rectangle: logical(rectangle[0], rectangle[1], rectangle[2], rectangle[3]),
        rgba,
        pointer_opaque: false,
    }
}

fn marker() -> SolidSceneElement {
    SolidSceneElement {
        rectangle: SceneRect {
            x: PANEL[0] * SCENE_UNITS_PER_PIXEL,
            y: PANEL[1] * SCENE_UNITS_PER_PIXEL,
            width: 1,
            height: 1,
        },
        rgba: [0, 0, 0, 1],
        pointer_opaque: false,
    }
}

/// Opaque art in front of the run, away from everywhere it is moved to.
fn front() -> SolidSceneElement {
    solid([40, 40, 50, 30], [250, 250, 250, 255])
}

/// The scene: the art in front, then — when `run` — the run between its
/// markers, then the window behind everything. Solids 1..5 are the run.
fn scene(run: bool) -> Vec<SolidSceneElement> {
    let mut scene = vec![front()];
    if run {
        scene.extend([
            marker(),
            solid(PLATE, PLATE_RGBA),
            solid(PANEL, PANEL_RGBA),
            marker(),
        ]);
    }
    scene
}

/// A rounded box on the run's panel, strictly inside the run: it goes where
/// the run goes.
fn inside_box() -> SceneBox {
    let mut value = builders::shaped_box(logical(160, 400, 50, 40), [20, 200, 60, 255]);
    value.shape.corners = [BoxCorner::Radius(8 * 1024); 4];
    SceneBox {
        solid_elements_before: 3,
        value,
        clip: Vec::new(),
    }
}

/// Boxes at the run's two ends, away from it: the one at its start stands in
/// front of it and the one at its end behind it, and neither moves with it.
fn end_boxes() -> [SceneBox; 2] {
    let at = |solid_elements_before, x| SceneBox {
        solid_elements_before,
        value: builders::shaped_box(logical(x, 500, 30, 30), [180, 30, 160, 255]),
        clip: Vec::new(),
    };
    [at(1, 600), at(5, 680)]
}

fn presented(opacity: u16, scale: u32, translation: [i32; 2]) -> ScenePresentation {
    ScenePresentation {
        solid_elements: [1, 5],
        opacity,
        scale: [scale; 2],
        pivot: [
            (PANEL[0] + PANEL[2] / 2) * SCENE_UNITS_PER_PIXEL,
            (PANEL[1] + PANEL[3] / 2) * SCENE_UNITS_PER_PIXEL,
        ],
        translation: translation.map(|value| value * SCENE_UNITS_PER_PIXEL),
        effect: None,
        track: None,
        deform: None,
    }
}

fn shell_scene(elements: Vec<SolidSceneElement>) -> ShellScene {
    ShellScene::new(elements)
        .presentations(Vec::new())
        .capture_presentations(Vec::new())
        .window_effects(Vec::new())
}

fn pixel(frame: &[u8], x: i32, y: i32) -> [u8; 4] {
    let at = (y as usize * WIDTH + x as usize) * 4;
    frame[at..at + 4].try_into().unwrap()
}

/// `bare` with `standing`'s run — everything inside the panel — moved by
/// `shift` device pixels.
fn moved(standing: &[u8], bare: &[u8], shift: [i32; 2]) -> Vec<u8> {
    let mut frame = bare.to_vec();
    for y in PANEL[1]..PANEL[1] + PANEL[3] {
        for x in PANEL[0]..PANEL[0] + PANEL[2] {
            let (to_x, to_y) = (x + shift[0], y + shift[1]);
            let at = (to_y as usize * WIDTH + to_x as usize) * 4;
            frame[at..at + 4].copy_from_slice(&pixel(standing, x, y));
        }
    }
    frame
}

/// A frame drawn with the render target's own age, and the same frame drawn
/// whole: what partial repainting left behind must be what a whole repaint
/// draws.
fn partial_and_whole(session: &mut HeadlessSession) -> (SoftwareFrame, Vec<u8>) {
    (session.render_output(OUTPUT), render_whole(session))
}

#[track_caller]
fn assert_partial_matches(
    session: &mut HeadlessSession,
    expected: &[u8],
    label: &str,
) -> SoftwareFrame {
    let (frame, whole) = partial_and_whole(session);
    matches(&frame.pixels, expected, 1, label);
    assert_eq!(frame.pixels, whole, "{label}, partially repainted");
    frame
}

fn run_baselines(
    standing_presentations: Vec<ScenePresentation>,
) -> (HeadlessSession, super::probe::Probe, Vec<u8>, Vec<u8>) {
    let mut session = start();
    let (client, _, _) = banded_client(&mut session);
    shell_scene(scene(true))
        .presentations(standing_presentations)
        .install(&mut session)
        .unwrap();
    let standing = session.render_output(OUTPUT).pixels;
    shell_scene(scene(false)).install(&mut session).unwrap();
    let bare = session.render_output(OUTPUT).pixels;
    (session, client, standing, bare)
}

/// Verifies a presented run renders at identity, moved (including strictly inside solids/boxes,
/// excluding ends), faded by opacity, and scaled about its pivot, with partial damage matching
/// whole repaints.
#[test]
fn a_presented_run_is_drawn_where_its_presentation_puts_it_among_the_art_around_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let _client = banded_client(&mut session);
    let boxes = |inside: bool| {
        let mut boxes = Vec::new();
        let [at_start, at_end] = end_boxes();
        boxes.push(at_start);
        if inside {
            boxes.push(inside_box());
        }
        boxes.push(SceneBox {
            solid_elements_before: if inside { 5 } else { 1 },
            ..at_end
        });
        boxes
    };
    shell_scene(scene(true))
        .boxes(boxes(true))
        .install(&mut session)
        .unwrap();
    let standing = session.render_output(OUTPUT).pixels;
    shell_scene(scene(false))
        .boxes(boxes(false))
        .install(&mut session)
        .unwrap();
    let bare = session.render_output(OUTPUT).pixels;
    assert_ne!(
        pixel(&standing, PANEL[0] + 5, PANEL[1] + 50),
        pixel(&bare, PANEL[0] + 5, PANEL[1] + 50),
        "the run draws over what stands behind it"
    );

    let present = |session: &mut HeadlessSession, presentation: ScenePresentation| {
        shell_scene(scene(true))
            .boxes(boxes(true))
            .both_presentations(vec![presentation])
            .install(session)
            .unwrap();
    };

    present(&mut session, presented(1000, 1000, [0, 0]));
    assert_partial_matches(&mut session, &standing, "at identity");

    for shift in [[150, -40], [250, -60]] {
        // Drain triple-buffered render targets so the next frame repaints only this move.
        for _ in 0..3 {
            let _ = session.render_output(OUTPUT);
        }
        present(&mut session, presented(1000, 1000, shift));
        let frame = assert_partial_matches(
            &mut session,
            &moved(&standing, &bare, shift),
            &format!("moved by {shift:?}"),
        );
        let repainted = frame
            .damage
            .iter()
            .map(|rectangle| rectangle.size.w as u64 * rectangle.size.h as u64)
            .sum::<u64>();
        assert!(
            repainted < (WIDTH * 600) as u64 / 4,
            "moving the run repaints where it was and is, not the display: {repainted} pixels"
        );
    }

    present(&mut session, presented(500, 1000, [0, 0]));
    let (frame, whole) = partial_and_whole(&mut session);
    assert_eq!(frame.pixels, whole, "faded, partially repainted");
    for (x, y) in [(PANEL[0] + 5, PANEL[1] + 50), (PLATE[0] + 5, PLATE[1] + 5)] {
        let (on, off, shown) = (
            pixel(&standing, x, y),
            pixel(&bare, x, y),
            pixel(&frame.pixels, x, y),
        );
        for channel in 0..3 {
            let decode = |v: u8| {
                let e = f64::from(v) / 255.;
                if e <= 0.04045 {
                    e / 12.92
                } else {
                    ((e + 0.055) / 1.055).powf(2.4)
                }
            };
            let linear = (decode(on[channel]) + decode(off[channel])) * 0.5;
            let encoded = if linear <= 0.0031308 {
                12.92 * linear
            } else {
                1.055 * linear.powf(1. / 2.4) - 0.055
            };
            let half = (encoded * 255.).round() as u16;
            assert!(
                u16::from(shown[channel]).abs_diff(half) <= 2,
                "faded halfway at {x},{y}: {shown:?} between {on:?} and {off:?}"
            );
        }
    }

    present(&mut session, presented(1000, 2000, [0, 0]));
    let (frame, whole) = partial_and_whole(&mut session);
    assert_eq!(frame.pixels, whole, "scaled, partially repainted");
    // Twice its size about its centre, the panel reaches 60 pixels left of
    // where its left edge stands.
    let reach = (PANEL[0] - 40, PANEL[1] + PANEL[3] / 2 + 10);
    assert_eq!(
        pixel(&frame.pixels, reach.0, reach.1),
        PANEL_RGBA,
        "the panel scaled about its centre"
    );
    assert_ne!(pixel(&bare, reach.0, reach.1), PANEL_RGBA);

    shell_scene(scene(true))
        .boxes(boxes(true))
        .install(&mut session)
        .unwrap();
    assert_partial_matches(&mut session, &standing, "back to standing");
}

/// A capture draws the capture scene's runs at the capture scene's
/// presentations, whatever the visible scene's say, and the display the
/// visible scene's.
#[test]
fn a_capture_presents_the_capture_scene_s_runs() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let _client = banded_client(&mut session);
    shell_scene(scene(true)).install(&mut session).unwrap();
    let standing = capture(&mut session, true);
    let shown = session.render_output(OUTPUT).pixels;
    shell_scene(scene(false)).install(&mut session).unwrap();
    let bare = capture(&mut session, true);
    let away = vec![presented(1000, 1000, [150, -40])];
    shell_scene(scene(true))
        .capture_presentations(away.clone())
        .install(&mut session)
        .unwrap();
    matches(
        &capture(&mut session, true),
        &moved(&standing, &bare, [150, -40]),
        1,
        "the capture scene's run moved",
    );
    matches(
        &session.render_output(OUTPUT).pixels,
        &shown,
        1,
        "the display's run standing",
    );
    shell_scene(scene(true))
        .presentations(away)
        .install(&mut session)
        .unwrap();
    matches(
        &capture(&mut session, true),
        &standing,
        1,
        "the capture scene's run standing",
    );
}

/// The broker refuses a presentation past its scene, overlapping another,
/// out of order, empty, holding a backdrop strictly inside it, or one too
/// many, and keeps the answer it stands on.
#[test]
fn presentations_the_protocol_does_not_allow_are_refused() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let ranged = |range: [u32; 2]| ScenePresentation {
        solid_elements: range,
        ..presented(1000, 1000, [10, 0])
    };
    let refused = |session: &mut HeadlessSession,
                   presentations: Vec<ScenePresentation>,
                   backdrops: Vec<SceneBackdrop>| {
        shell_scene(scene(true))
            .backdrops(backdrops)
            .both_presentations(presentations)
            .install(session)
            .is_err()
    };
    for (ranges, label) in [
        (&[[1, 6]][..], "past the scene"),
        (&[[2, 2]], "empty"),
        (&[[1, 4], [3, 5]], "overlapping"),
        (&[[3, 5], [1, 2]], "out of order"),
    ] {
        assert!(
            refused(
                &mut session,
                ranges.iter().copied().map(ranged).collect(),
                Vec::new()
            ),
            "{label}"
        );
    }
    let backdrop = |solid_elements_before| SceneBackdrop {
        solid_elements_before,
        value: builders::backdrop_blur(
            BoxShape {
                rectangle: logical(100, 100, 50, 50),
                corners: [BoxCorner::Square; 4],
            },
            4 * 1024,
            [0, 0, 0, 80],
        ),
        clip: Vec::new(),
    };
    assert!(
        refused(&mut session, vec![ranged([1, 5])], vec![backdrop(3)]),
        "a backdrop inside"
    );
    assert!(
        !refused(&mut session, vec![ranged([1, 5])], vec![backdrop(5)]),
        "a backdrop at its end stands behind it"
    );
    let mut many = Vec::new();
    let mut scene = vec![front()];
    for index in 0..=MAX_SCENE_PRESENTATIONS as u32 {
        scene.extend([marker(), solid(PANEL, PANEL_RGBA)]);
        many.push(ranged([1 + 2 * index, 3 + 2 * index]));
    }
    assert!(shell_scene(scene)
        .both_presentations(many)
        .install(&mut session)
        .is_err());
}

/// Desktop API 158 track runs interpolate linearly between samples and clamp at the last without
/// generation answers; re-naming the same track continues from its start, while a new track
/// restarts from sample zero.
#[test]
fn a_run_on_a_track_moves_along_it_at_every_frame_without_another_answer() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client, standing, bare) = run_baselines(Vec::new());
    let step = 40_000;
    let along = |id: u64| ScenePresentation {
        track: Some(crate::desktop_protocol::PresentationTrack {
            id,
            step_micros: step,
            samples: [0, 100, 200]
                .map(|x| crate::desktop_protocol::PresentationSample {
                    opacity: 1000,
                    scale: [1000, 1000],
                    translation: [x * SCENE_UNITS_PER_PIXEL, 0],
                    progress: 0,
                })
                .to_vec(),
        }),
        ..presented(1000, 1000, [0, 0])
    };
    let present = |session: &mut HeadlessSession, id: u64| {
        shell_scene(scene(true))
            .both_presentations(vec![along(id)])
            .install(session)
            .unwrap();
    };
    present(&mut session, 1);
    let shown_at = |session: &mut HeadlessSession, label: &str, shift: i32| {
        assert_partial_matches(session, &moved(&standing, &bare, [shift, 0]), label);
    };
    // Only the clock moves: no turn of the loop, so nothing answers.
    shown_at(&mut session, "at its first sample", 0);
    session
        .clock
        .advance(Duration::from_micros(u64::from(step)));
    shown_at(&mut session, "at its second sample", 100);
    session
        .clock
        .advance(Duration::from_micros(u64::from(step) / 2));
    shown_at(&mut session, "halfway to its third", 150);
    present(&mut session, 1);
    shown_at(&mut session, "named again, where it stood", 150);
    session.clock.advance(Duration::from_secs(1));
    shown_at(&mut session, "held at its last sample", 200);
    present(&mut session, 2);
    shown_at(&mut session, "a new track from its start", 0);
}

/// Desktop API 158: window-effect shaders see each pixel's place in the effect frame laid over and
/// moved with the run, so window chrome wipes, burns, or collapses with the window on the GPU.
#[test]
fn a_run_drawn_through_a_window_effect_hides_what_its_program_hides() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client, standing, bare) = run_baselines(Vec::new());
    let source = "vec4 seeddesk_window_effect(vec2 point, vec4 colour) {\n\
        if (point.y > window_progress) { return vec4(0.0); }\n\
        return colour;\n}";
    let shift = [150, -40];
    let wiped = ScenePresentation {
        effect: Some(crate::desktop_protocol::WindowEffect {
            program: 0,
            parameters: [0; crate::desktop_protocol::WINDOW_EFFECT_PARAMETER_COUNT],
            more_parameters: [0; crate::desktop_protocol::WINDOW_EFFECT_MORE_PARAMETER_COUNT],
            progress: 500,
            frame: PANEL.map(|value| value * SCENE_UNITS_PER_PIXEL),
            time_ms: 0,
            overlay: None,
        }),
        ..presented(1000, 1000, shift)
    };
    shell_scene(scene(true))
        .both_presentations(vec![wiped])
        .window_effects(vec![source.into()])
        .install(&mut session)
        .unwrap();
    let frame = session.render_output(OUTPUT).pixels;
    let moved = moved(&standing, &bare, shift);
    let (x, top, bottom) = (
        PANEL[0] + 60 + shift[0],
        PANEL[1] + 10 + shift[1],
        PANEL[1] + PANEL[3] - 10 + shift[1],
    );
    assert_eq!(
        pixel(&frame, x, top),
        pixel(&moved, x, top),
        "the half above its progress is drawn where the run moved to"
    );
    assert_eq!(
        pixel(&frame, x, bottom),
        pixel(&bare, x, bottom),
        "the half below it is not, and what stands behind shows"
    );
    assert_ne!(pixel(&moved, x, bottom), pixel(&bare, x, bottom));
}

/// Desktop API 162: deformed runs draw as a mesh carried by lattice corners so chrome bends with
/// the window; verifies uniform-translation lattices, shading, and withdrawal.
#[test]
fn a_bent_run_is_drawn_where_its_lattice_carries_it() {
    seeddesk_test_seal::seal_test!();
    let run = |deform: Option<crate::desktop_protocol::Deformation>| ScenePresentation {
        deform,
        ..presented(1000, 1000, [0, 0])
    };
    let (mut session, _client, standing, bare) = run_baselines(vec![run(None)]);
    let lattice = |offset: [i32; 2], shade: Vec<i16>| crate::desktop_protocol::Deformation {
        lattice: [2, 2],
        frame: PANEL.map(|value| value * SCENE_UNITS_PER_PIXEL),
        smooth: false,
        keeps_input: false,
        step_micros: 20_000,
        frames: vec![crate::desktop_protocol::DeformationFrame {
            offsets: vec![offset.map(|value| value * SCENE_UNITS_PER_PIXEL); 4],
            shade,
        }],
    };
    let bend = |session: &mut HeadlessSession, deform| {
        shell_scene(scene(true))
            .presentations(vec![run(Some(deform))])
            .install(session)
            .unwrap();
    };
    bend(&mut session, lattice([150, -60], Vec::new()));
    let (frame, whole) = partial_and_whole(&mut session);
    matches(
        &frame.pixels,
        &moved(&standing, &bare, [150, -60]),
        1,
        "bent along a lattice moving every point alike",
    );
    assert_eq!(frame.pixels, whole, "bent, partially repainted");
    bend(&mut session, lattice([0, 0], vec![1000; 4]));
    let shaded = session.render_output(OUTPUT).pixels;
    assert_eq!(
        pixel(&shaded, PANEL[0] + 100, PANEL[1] + 60),
        [0, 0, 0, 255]
    );
    shell_scene(scene(true))
        .presentations(vec![run(None)])
        .install(&mut session)
        .unwrap();
    assert_eq!(session.render_output(OUTPUT).pixels, standing);
}
