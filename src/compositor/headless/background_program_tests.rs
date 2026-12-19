//! The desktop's living backgrounds, compiled by the broker and drawn by its
//! own GLES renderer behind everything, held against the evaluator written
//! beside each background's GLSL; and the frames a background's steps ask
//! of a display nothing else changes.
use super::*;
use crate::desktop_protocol::{BackgroundProgram, GpuScene, ScenePrimitive, SceneRect};
use crate::generation_primitives::builders;
use seeddesk_ui::appearance::living_background::{self, example, Program, Surroundings};
use seeddesk_ui::appearance::theme::Color;
use std::time::Duration;

const OUTPUT: &str = "Virtual-1";

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(780.0, 580.0));
    session
}

/// The clear colour these tests draw the desktop in: one nothing else on
/// the display is drawn in, so a pixel showing it shows the desktop.
const CLEAR: [u8; 4] = [1, 2, 3, 255];

fn adopt(session: &mut HeadlessSession, scene: GpuScene) -> Result<()> {
    session.adopt_gpu_scene_with_background(scene, CLEAR)
}

fn sent(program: &Program) -> BackgroundProgram {
    builders::background_program(
        program.source.clone(),
        program.parameters,
        program.step_millis,
    )
}

fn surroundings(rain: bool, still: bool) -> Surroundings {
    Surroundings {
        base: Color::rgb(0x2a, 0x30, 0x48),
        day: 0.42,
        rain,
        still,
        on_battery: false,
    }
}

/// A plate standing over the middle of the desktop, as a window would.
fn plate() -> Vec<ScenePrimitive> {
    vec![ScenePrimitive::Box(builders::shaped_box(
        SceneRect::from_logical(Rect {
            x: 300,
            y: 200,
            width: 200,
            height: 150,
        }),
        [240, 240, 240, 255],
    ))]
}

#[test]
fn every_background_the_broker_compiles_draws_what_its_evaluator_draws() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.clock().advance(Duration::from_millis(73_250));
    adopt(
        &mut session,
        GpuScene {
            scene: plate(),
            ..GpuScene::default()
        },
    )
    .unwrap();
    let plain = CLEAR;
    let baseline = session.render_output(OUTPUT).pixels;
    assert!(
        baseline.chunks(4).any(|pixel| pixel[..3] == plain[..3]),
        "the desktop shows"
    );
    for definition in living_background::LIBRARY {
        let spec = example(definition.name).expect("every background has an example");
        for (rain, still) in [(false, false), (true, false), (true, true)] {
            let program = living_background::program(&spec, &surroundings(rain, still))
                .expect("the example is valid");
            let declared = sent(&program);
            adopt(
                &mut session,
                GpuScene {
                    scene: plate(),
                    background_program: Some(declared.clone()),
                    ..GpuScene::default()
                },
            )
            .unwrap_or_else(|error| panic!("the broker compiles {}: {error:#}", definition.name));
            let drawn = session.render_output(OUTPUT).pixels;
            let time = declared.shown_seconds(crate::clock::drawing_monotonic());
            let mut count = 0;
            let mut first = None;
            for (index, (pixel, before)) in drawn.chunks(4).zip(baseline.chunks(4)).enumerate() {
                let (x, y) = (index % 800, index / 800);
                if before[..3] != plain[..3] {
                    assert_eq!(
                        pixel, before,
                        "what stands over the desktop stays at {x},{y}"
                    );
                    continue;
                }
                #[allow(clippy::cast_precision_loss)]
                let uv = [(x as f32 + 0.5) / 800.0, (y as f32 + 0.5) / 600.0];
                let expected = program.evaluate(uv, [800.0, 600.0], time).map(|channel| {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let byte = (channel * 255.0).round() as u8;
                    byte
                });
                if pixel[..3]
                    .iter()
                    .zip(expected)
                    .any(|(drawn, expected)| drawn.abs_diff(expected) > 3)
                {
                    count += 1;
                    first.get_or_insert((x, y, pixel.to_vec(), expected));
                }
            }
            assert_eq!(
                count, 0,
                "{} (rain: {rain}, still: {still}) draws {count} pixels apart from its \
                 evaluator; the first, as (x, y, drawn, evaluated): {first:?}",
                definition.name
            );
        }
    }
}

fn owes_frame(session: &mut HeadlessSession) -> bool {
    let surface = session
        .runtime
        .virtual_outputs
        .values_mut()
        .find(|surface| surface.output.name() == OUTPUT)
        .expect("the display stands");
    surface.flip.rendered(true);
    surface.flip.flip_completed();
    session.runtime.damage_stepped_backgrounds();
    session
        .runtime
        .virtual_outputs
        .values()
        .find(|surface| surface.output.name() == OUTPUT)
        .expect("the display stands")
        .flip
        .may_render()
}

#[test]
fn a_moving_background_asks_for_a_frame_only_when_a_step_begins_and_a_still_one_never() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let spec = example("starfield").unwrap();
    let moving = sent(&living_background::program(&spec, &surroundings(false, false)).unwrap());
    assert!(moving.moves());
    adopt(
        &mut session,
        GpuScene {
            background_program: Some(moving.clone()),
            ..GpuScene::default()
        },
    )
    .unwrap();
    session.render_output(OUTPUT);
    assert!(session.runtime.stepping_background().is_some());
    let into = crate::clock::drawing_monotonic();
    let left = moving.until_next_step(into).expect("it moves");
    if left > Duration::from_millis(2) {
        session.clock().advance(left / 2);
        assert!(!owes_frame(&mut session), "a step is drawn once");
    }
    session.clock().advance(left);
    assert!(owes_frame(&mut session));
    session.render_output(OUTPUT);
    assert!(!owes_frame(&mut session));

    // Under Reduce motion the still form is never stepped.
    let still = sent(&living_background::program(&spec, &surroundings(false, true)).unwrap());
    assert!(!still.moves());
    adopt(
        &mut session,
        GpuScene {
            background_program: Some(still),
            ..GpuScene::default()
        },
    )
    .unwrap();
    session.render_output(OUTPUT);
    assert!(session.runtime.stepping_background().is_none());
    session.clock().advance(Duration::from_secs(5));
    assert!(!owes_frame(&mut session));

    // The session's effect shortcut stops the steps and draws the plain
    // colour.
    adopt(
        &mut session,
        GpuScene {
            background_program: Some(moving),
            ..GpuScene::default()
        },
    )
    .unwrap();
    let with = session.render_output(OUTPUT).pixels;
    session.runtime.effects_disabled = true;
    assert!(session.runtime.stepping_background().is_none());
    let without = session.render_output(OUTPUT).pixels;
    assert_ne!(with, without);
    let plain = session.runtime.wayland.desktop_appearance.background_rgba;
    let plain_pixels = without
        .chunks(4)
        .filter(|pixel| pixel[..3] == plain[..3])
        .count();
    assert!(plain_pixels > 800 * 600 * 9 / 10, "{plain_pixels}");
}

#[test]
fn a_background_source_the_renderer_refuses_refuses_the_declaration() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let broken = builders::background_program(
        "vec3 seeddesk_background(vec2 uv) { nonsense }",
        [0; 16],
        100,
    );
    assert!(adopt(
        &mut session,
        GpuScene {
            background_program: Some(broken),
            ..GpuScene::default()
        },
    )
    .is_err());
    let too_fast = builders::background_program(
        "vec3 seeddesk_background(vec2 uv) { return vec3(time_seconds); }",
        [0; 16],
        10,
    );
    assert!(adopt(
        &mut session,
        GpuScene {
            background_program: Some(too_fast),
            ..GpuScene::default()
        },
    )
    .is_err());
}
