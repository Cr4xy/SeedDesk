//! The screen effects a theme can name, compiled by the broker and drawn by
//! its own GLES renderer, held against the evaluator written beside each
//! effect's GLSL; and the frames an effect asks of a display nothing else
//! changes.
use super::placed_backdrop_tests::{canvas, logical};
use super::*;
use crate::compositor::rendering::MOVING_EFFECT_UNIFORMS;
use crate::desktop_protocol::{FullScreenEffect, GpuScene, ScenePrimitive};
use crate::generation_primitives::{builders, reference};
use seeddesk_ui::appearance::effect::{self, example, Layer, Program, Uniforms, Value};
use std::time::Duration;

const OUTPUT: &str = "Virtual-1";
const SIZE: [u32; 2] = [800, 600];

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(780.0, 580.0));
    session
}

fn compiled(layers: &[Layer], still: bool) -> Program {
    effect::program(layers, still)
        .expect("the layers are valid")
        .expect("the layers draw")
}

fn output_surface(session: &HeadlessSession) -> &SurfaceRuntime {
    session
        .runtime
        .virtual_outputs
        .values()
        .find(|surface| surface.output.name() == OUTPUT)
        .expect("the display stands")
}

fn output_surface_mut(session: &mut HeadlessSession) -> &mut SurfaceRuntime {
    session
        .runtime
        .virtual_outputs
        .values_mut()
        .find(|surface| surface.output.name() == OUTPUT)
        .expect("the display stands")
}

fn layer(name: &str, values: &[(&str, f64)]) -> Layer {
    let mut layer = example(name).expect("the library has the effect");
    for (parameter, value) in values {
        layer
            .parameters
            .insert((*parameter).to_owned(), Value::Number(*value));
    }
    layer
}

fn sent(program: &Program) -> FullScreenEffect {
    builders::full_screen_effect(program.source.clone(), program.parameters)
}

/// A picture with edges every way and colours of every kind, `shift`
/// pixels to the right: what fringes, the glass and its glow read from.
fn picture(shift: i32) -> Vec<ScenePrimitive> {
    let colours = [
        [240, 240, 240, 255],
        [20, 20, 20, 255],
        [220, 40, 40, 255],
        [40, 200, 90, 255],
        [40, 90, 230, 255],
        [250, 210, 40, 255],
    ];
    let mut boxes = Vec::new();
    for (index, rgba) in colours.into_iter().enumerate() {
        let index = i32::try_from(index).expect("six colours");
        let (x, y) = (30 + shift + (index % 3) * 250, 40 + (index / 3) * 280);
        boxes.push(ScenePrimitive::Box(builders::shaped_box(
            logical(x, y, 220, 240),
            rgba,
        )));
        // Strokes one to three pixels wide, as text's are, in the colour
        // furthest from the plate's.
        let stroke = colours[(usize::try_from(index).expect("six colours") + 3) % 6];
        for line in 0..6 {
            boxes.push(ScenePrimitive::Box(builders::shaped_box(
                logical(x + 12 + line * 33, y + 20, 1 + line % 3, 200),
                stroke,
            )));
        }
    }
    boxes
}

/// What `program` draws over `composed` at `time`, by its evaluator, read
/// through the broker's own bilinear reference.
fn evaluated(program: &Program, composed: &[u8], time: f32) -> Vec<u8> {
    let mut expected = composed.to_vec();
    let uniforms = Uniforms {
        time_seconds: time,
        output_size: [800.0, 600.0],
    };
    #[allow(clippy::cast_possible_truncation)]
    let narrow = |values: [f64; 4]| values.map(|value| value as f32);
    reference::draw_full_screen_effect(
        &mut canvas(&mut expected),
        &reference::EffectUniforms {
            time_seconds: time,
            output_size: [800.0, 600.0],
            pointer: [0.0; 2],
            #[allow(clippy::cast_precision_loss)]
            parameters: program
                .parameters
                .map(|value| value as f32 / effect::FIXED_POINT),
        },
        |uv, colour, _| {
            #[allow(clippy::cast_possible_truncation)]
            let uv = [uv[0] as f32, uv[1] as f32];
            program
                .evaluate(uv, narrow(colour), &uniforms, &|at| {
                    narrow(reference::sample_rgba(
                        composed,
                        SIZE,
                        [f64::from(at[0]), f64::from(at[1])],
                    ))
                })
                .map(f64::from)
        },
    )
    .expect("the reference draws on the picture");
    expected
}

/// A pixel's index, as drawn and as evaluated.
type Mismatch = (usize, [u8; 4], [u8; 4]);

fn mismatches(actual: &[u8], expected: &[u8], tolerance: u8) -> (usize, Option<Mismatch>) {
    assert_eq!(actual.len(), expected.len());
    let mut count = 0;
    let mut first = None;
    for (index, (a, b)) in actual.chunks(4).zip(expected.chunks(4)).enumerate() {
        if a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > tolerance) {
            count += 1;
            first.get_or_insert((index, [a[0], a[1], a[2], a[3]], [b[0], b[1], b[2], b[3]]));
        }
    }
    (count, first)
}

/// Moves the shared clock on to `phase` seconds into a cycle of `period`
/// seconds, without letting anything else run.
fn at_phase(session: &HeadlessSession, period: f64, phase: f64) -> f32 {
    let now = crate::clock::drawing_monotonic().as_secs_f64();
    let mut target = (now / period).floor() * period + phase;
    if target <= now {
        target += period;
    }
    session
        .clock()
        .advance(Duration::from_secs_f64(target - now));
    crate::clock::drawing_monotonic().as_secs_f32()
}

/// Every effect alone at its example's values, the gallery's layered one,
/// every effect at the far end of its bounds, and the forms that move.
fn shapes() -> Vec<(String, Vec<Layer>)> {
    let mut shapes: Vec<(String, Vec<Layer>)> = effect::LIBRARY
        .iter()
        .map(|definition| {
            (
                definition.name.to_owned(),
                vec![example(definition.name).expect("every effect has an example")],
            )
        })
        .collect();
    shapes.push((
        "layers".into(),
        effect::gallery_theme("effect-layers")
            .and_then(|theme| theme.effect)
            .expect("the layered gallery theme lays an effect"),
    ));
    shapes.push((
        "strongest".into(),
        vec![
            layer("crt", &[("curvature", 0.2), ("glow", 0.3)]),
            layer("aberration", &[("offset", 2.0)]),
            layer("scanlines", &[("strength", 0.5), ("period", 8.0)]),
            layer("grain", &[("strength", 0.15), ("size", 4.0)]),
        ],
    ));
    shapes.push((
        "moving".into(),
        vec![
            layer("scanlines", &[("speed", 6.0)]),
            layer("grain", &[("speed", 2.0)]),
            layer("sweep", &[("strength", 0.25), ("width", 0.3)]),
        ],
    ));
    shapes
}

#[test]
fn every_effect_the_broker_compiles_draws_what_its_evaluator_draws() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let composed = showing(&mut session, None, 0);
    // Six seconds and a bit into a twelve-second sweep, its band crosses
    // the middle, and grain drawn twice a second is mid-frame.
    let time = at_phase(&session, 12.0, 6.3);
    for (name, layers) in shapes() {
        for still in [false, true] {
            let Some(program) = effect::program(&layers, still).expect("the layers are valid")
            else {
                continue;
            };
            adopt_picture(&mut session, Some(sent(&program)), 0)
                .unwrap_or_else(|error| panic!("the broker compiles {name}: {error:#}"));
            let drawn = session.render_output(OUTPUT).pixels;
            let expected = evaluated(&program, &composed, time);
            let (count, first) = mismatches(&drawn, &expected, 3);
            assert_eq!(
                count, 0,
                "{name} (still: {still}) draws {count} pixels apart from its evaluator; \
                 the first, as (index, drawn, evaluated): {first:?}"
            );
            assert_ne!(
                drawn, composed,
                "{name} (still: {still}) changes the picture"
            );
        }
    }
}

/// A flip of the display completing, as a vblank would after a frame was
/// queued: whether the display then owes another frame.
fn flipped(session: &mut HeadlessSession) -> bool {
    let surface = output_surface_mut(session);
    surface.flip.rendered(true);
    surface.flip.flip_completed();
    // The broker's rule after every completed flip.
    if surface.effect_watchdog.owes_frame_after_flip() {
        surface.flip.damaged();
    }
    surface.flip.may_render()
}

fn adopt_picture(
    session: &mut HeadlessSession,
    effect: Option<FullScreenEffect>,
    shift: i32,
) -> Result<()> {
    session.adopt_gpu_scene(GpuScene {
        scene: picture(shift),
        effect,
        ..GpuScene::default()
    })
}

fn showing(session: &mut HeadlessSession, effect: Option<FullScreenEffect>, shift: i32) -> Vec<u8> {
    adopt_picture(session, effect, shift).unwrap();
    session.render_output(OUTPUT).pixels
}

#[test]
fn a_still_effect_leaves_an_idle_display_idle_and_a_moving_one_draws_every_refresh() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    // Every example but the sweep holds still: drawn once, then left alone.
    for definition in effect::LIBRARY
        .iter()
        .filter(|effect| effect.name != "sweep")
    {
        let still = compiled(&[example(definition.name).unwrap()], false);
        showing(&mut session, Some(sent(&still)), 0);
        assert!(!flipped(&mut session), "{} keeps drawing", definition.name);
        assert!(!flipped(&mut session));
    }
    let moving = [
        layer("scanlines", &[("speed", 6.0)]),
        example("sweep").unwrap(),
    ];
    showing(&mut session, Some(sent(&compiled(&moving, false))), 0);
    for _ in 0..3 {
        assert!(flipped(&mut session));
        session.render_output(OUTPUT);
    }
    // Under Reduce motion the same theme's effect holds still.
    showing(&mut session, Some(sent(&compiled(&moving, true))), 0);
    assert!(!flipped(&mut session));
    // A name in a comment keeps an effect drawing, as every effect did.
    for uniform in MOVING_EFFECT_UNIFORMS {
        showing(
            &mut session,
            Some(builders::full_screen_effect(
                format!("// {uniform}\nvec4 seeddesk_effect(vec2 uv, vec4 c) {{ return c; }}"),
                [0; 16],
            )),
            0,
        );
        assert!(flipped(&mut session), "{uniform}");
    }
    showing(&mut session, None, 0);
    assert!(!flipped(&mut session));
}

#[test]
fn a_still_effect_is_drawn_again_when_what_is_under_it_changes() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let vignette = compiled(&[example("vignette").unwrap()], false);
    showing(&mut session, Some(sent(&vignette)), 0);
    assert!(!flipped(&mut session));
    // The picture moves under the same effect: the display owes a frame,
    // and that frame is the moved picture through the effect.
    let composed = showing(&mut session, None, 17);
    adopt_picture(&mut session, Some(sent(&vignette)), 17).unwrap();
    assert!(
        output_surface(&session).flip.may_render(),
        "the change is drawn"
    );
    let time = crate::clock::drawing_monotonic().as_secs_f32();
    let drawn = session.render_output(OUTPUT).pixels;
    let (count, first) = mismatches(&drawn, &evaluated(&vignette, &composed, time), 3);
    assert_eq!(count, 0, "{first:?}");
    assert!(!flipped(&mut session), "and then it is idle again");
}

#[test]
fn a_moving_effect_s_watchdog_still_drops_it_after_three_overruns() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let moving = compiled(&[layer("scanlines", &[("speed", 6.0)])], false);
    showing(&mut session, Some(sent(&moving)), 0);
    let surface = output_surface_mut(&mut session);
    let budget = Duration::from_millis(16);
    for overrun in 1..=3 {
        assert!(surface.effect_watchdog.owes_frame_after_flip());
        let dropped = surface
            .effect_watchdog
            .frame(Duration::from_millis(40), budget);
        assert_eq!(dropped, overrun == 3);
    }
    assert!(surface.effect_watchdog.dropped);
    assert!(!flipped(&mut session), "a dropped effect asks for nothing");
}

#[test]
fn the_broker_and_the_effect_library_name_the_same_moving_uniforms() {
    seeddesk_test_seal::seal_test!();
    assert_eq!(MOVING_EFFECT_UNIFORMS, effect::MOVING_UNIFORMS);
}
