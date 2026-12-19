//! The playful themes' broker primitives drawn together by the production
//! GLES renderer: a window drawn through a window effect with an overlay,
//! bent by a lattice and moved by its track, with a particle carried on that
//! track, all over the desktop's living background (desktop API 159–163).
use super::bend_tests::{bend, halves, start, OUTPUT, RED, UNIT};
use super::*;
use crate::desktop_protocol::{
    Deformation, GpuScene, ParticleCarrier, ParticleColouring, ParticleEmitter, ParticleLayer,
    ParticleSpawn, ParticleSprite, PresentationSample, PresentationTrack, WindowEffect,
    WindowVisualTransform, WINDOW_EFFECT_MORE_PARAMETER_COUNT, WINDOW_EFFECT_PARAMETER_COUNT,
};
use crate::generation_primitives::builders;
use std::time::Duration;

const YELLOW: [u8; 4] = [250, 220, 40, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];

/// A still background in one colour, so a pixel showing it shows the desktop.
const BACKGROUND: &str = "vec3 seeddesk_background(vec2 uv) { return vec3(0.0, 0.6, 0.0); }";

/// Hides the window's right half where the window stands, wherever its
/// presentation and bend carry it, and lights everything above its frame.
const EFFECT: &str = "vec4 seeddesk_window_effect(vec2 point, vec4 colour) {\n\
     return point.x < 0.5 ? colour : vec4(0.0);\n}\n\
     vec4 seeddesk_window_overlay(vec2 point) {\n\
     return point.y < 0.0 ? vec4(1.0) : vec4(0.0);\n}";

/// How far the track moves the window, in logical pixels.
const MOVE: [i32; 2] = [100, 40];

const SHEAR: i32 = 30;

fn track() -> PresentationTrack {
    let sample = |translation: [i32; 2]| PresentationSample {
        opacity: 1000,
        scale: [1000, 1000],
        translation: translation.map(|value| value * UNIT),
        progress: 1000,
    };
    PresentationTrack {
        id: 7,
        step_micros: 40_000,
        samples: vec![sample([0, 0]), sample(MOVE)],
    }
}

/// One lattice over `content` carrying its bottom edge [`SHEAR`] pixels
/// right, its top edge where it stands.
fn shear(content: Rect) -> Deformation {
    bend(
        content,
        [2, 2],
        |_, row| [if row == 1 { SHEAR } else { 0 }, 0],
        0,
    )
}

/// A hard square particle born at `at` over the window, carried on the
/// window's track for its whole life.
fn carried(at: [i32; 2], pivot: [i32; 2]) -> ParticleEmitter {
    ParticleEmitter {
        id: 7,
        seed: 11,
        layer: ParticleLayer::Front,
        sprite: ParticleSprite::Pixel,
        spawn: ParticleSpawn::Point {
            at: at.map(|value| value * UNIT),
        },
        carrier: Some(ParticleCarrier {
            pivot,
            track: PresentationTrack { id: 0, ..track() },
            rides: true,
        }),
        delay_micros: 0,
        burst: 1,
        interval_micros: 0,
        emit_micros: 0,
        looping: false,
        life_micros: [4_000_000, 4_000_000],
        speed: [0, 0],
        direction: 0,
        spread: 0,
        outward: false,
        gravity: [0, 0],
        drag: 0,
        turbulence: 0,
        turbulence_millihertz: 0,
        target: None,
        size: [16 * UNIT as u32, 16 * UNIT as u32],
        size_spread: 0,
        stretch_ms: 0,
        spin: [0, 0],
        align: false,
        flutter_millihertz: 0,
        colours: vec![YELLOW],
        colouring: ParticleColouring::OverLife,
        fade: [0, 0],
        glow: 0,
        built_in: false,
    }
}

/// The window effect over `content` as it stands, with room above it for
/// its overlay.
fn effect(content: Rect) -> WindowEffect {
    WindowEffect {
        program: 0,
        parameters: [0; WINDOW_EFFECT_PARAMETER_COUNT],
        more_parameters: [0; WINDOW_EFFECT_MORE_PARAMETER_COUNT],
        progress: 1000,
        frame: [content.x, content.y, content.width, content.height].map(|value| value * UNIT),
        time_ms: 0,
        overlay: Some([0, 30 * UNIT, 0, 0]),
    }
}

#[track_caller]
fn assert_near(drawn: [u8; 4], expected: [u8; 4], what: &str) {
    assert!(
        drawn
            .iter()
            .zip(expected)
            .all(|(drawn, expected)| drawn.abs_diff(expected) <= 3),
        "{what}: drawn {drawn:?}, expected {expected:?}"
    );
}

/// Verifies combined composition: the effect stays locked to the bent, moved window, the overlay
/// and particle follow the window's track, and the living background shows everywhere else.
#[test]
fn an_effect_on_a_bent_moving_window_with_a_carried_particle_stands_over_the_living_background() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_client, id, content) = halves(&mut session, "Composed", (160, 120));
    let background = builders::background_program(BACKGROUND, [0; 16], 1_000);
    session
        .adopt_gpu_scene(GpuScene {
            background_program: Some(background.clone()),
            ..GpuScene::default()
        })
        .unwrap();
    let standing = session.render_output(OUTPUT);
    let desktop = standing.pixel(700, 60);
    assert!(
        desktop[1] > 100 && desktop[0] < 30 && desktop[2] < 30,
        "the living background is drawn: {desktop:?}"
    );
    assert_eq!(
        standing.pixel((content.x + 20) as u32, (content.y + 20) as u32),
        RED,
        "the window stands over the living background"
    );

    let pivot = [content.x * UNIT, content.y * UNIT];
    let born = [content.x + 40, content.y + 30];
    let composed = |overlay: bool| GpuScene {
        windows: vec![WindowVisualTransform {
            pivot,
            effect: Some(WindowEffect {
                overlay: effect(content).overlay.filter(|_| overlay),
                ..effect(content)
            }),
            track: Some(track()),
            deform: Some(shear(content)),
            ..builders::window_transform(id)
        }],
        window_effects: vec![EFFECT.into()],
        particles: vec![carried(born, pivot)],
        background_program: Some(background.clone()),
        ..GpuScene::default()
    };
    session
        .adopt_gpu_scene(composed(true))
        .unwrap_or_else(|error| panic!("the broker adopts the whole composition: {error:#}"));
    // Long past the track's end: it holds its last sample, the particle lives on.
    session.clock.advance(Duration::from_secs(1));
    let frame = session.render_output(OUTPUT);
    let moved = |dx: i32, dy: i32| {
        frame.pixel(
            (content.x + MOVE[0] + dx) as u32,
            (content.y + MOVE[1] + dy) as u32,
        )
    };
    let sheared = |dy: i32| SHEAR * dy / content.height;

    assert_eq!(
        moved(20, 60),
        RED,
        "the left half moved and bent with the window"
    );
    assert_eq!(
        moved(70 + sheared(10), 10),
        RED,
        "the effect shows the left half up to where the window's middle went"
    );
    assert_eq!(
        moved(130 + sheared(10), 10),
        desktop,
        "the effect hides the right half where the window's right half went"
    );
    assert_eq!(
        moved(20 + sheared(110), 110),
        RED,
        "the bend carries the bottom of the window to the right"
    );
    assert_eq!(moved(5, 110), desktop, "and away from where it stood");
    assert_near(
        moved(80, -15),
        WHITE,
        "the overlay stands above the window where its track moved it",
    );
    // The same composition without the overlay: above where the window
    // stood, the desktop's own title bar art shows in both.
    session.adopt_gpu_scene(composed(false)).unwrap();
    let unlit = session.render_output(OUTPUT);
    let above = ((content.x + 80) as u32, (content.y - 15) as u32);
    assert_eq!(
        frame.pixel(above.0, above.1),
        unlit.pixel(above.0, above.1),
        "the overlay is not left above where the window stood"
    );
    assert_ne!(
        unlit.pixel(
            (content.x + MOVE[0] + 80) as u32,
            (content.y + MOVE[1] - 15) as u32
        ),
        WHITE,
        "without its overlay nothing white stands above the moved window"
    );
    assert_near(
        frame.pixel((born[0] + MOVE[0]) as u32, (born[1] + MOVE[1]) as u32),
        YELLOW,
        "the particle rode the window's track, in front of the window",
    );
    assert_eq!(
        frame.pixel(born[0] as u32, born[1] as u32),
        desktop,
        "and left where it was born"
    );
    assert_eq!(
        frame.pixel(700, 60),
        desktop,
        "the living background stays beneath"
    );
}

/// Renderer must draw no client while the exclusive plane stands, even without a curtain: otherwise
/// a zoomed/mirrored/rotated display, broker notice, or held desktop could leak a window around or
/// through the lock screen.
#[test]
fn no_window_is_drawn_while_the_exclusive_plane_stands() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_client, id, content) = halves(&mut session, "Composed", (160, 120));
    let commit = session
        .window_buffer_commit(id)
        .expect("the window committed a buffer");
    let (x, y) = (content.x as u32 + 4, content.y as u32 + 4);
    let shown = session.render_output(OUTPUT);
    assert_eq!(shown.pixel(x, y), RED, "the window is drawn on the desktop");
    assert!(shown.surfaces.contains(&commit));

    let plane = session.runtime.wayland.desktop_appearance.scene_plane;
    session.runtime.wayland.desktop_appearance.scene_plane = ScenePlane::Exclusive;
    let locked = session.render_output(OUTPUT);
    assert!(
        !locked.surfaces.contains(&commit),
        "the exclusive plane sampled the window's buffer"
    );
    assert_ne!(locked.pixel(x, y), RED, "the window shows under the lock");

    session.runtime.wayland.desktop_appearance.scene_plane = plane;
    let back = session.render_output(OUTPUT);
    assert_eq!(back.pixel(x, y), RED, "the window returns with the desktop");
}
