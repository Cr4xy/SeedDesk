//! The playful themes' broker primitives drawn together by the production
//! GLES renderer: a window geometrically morph-cropped, bent by a lattice and
//! moved by its track, with a particle carried on that track, all over the
//! desktop's living background.
use super::bend_tests::{bend, halves, start, OUTPUT, RED, UNIT};
use super::*;
use crate::desktop_protocol::{
    Deformation, GpuScene, ParticleCarrier, ParticleColouring, ParticleEmitter, ParticleLayer,
    ParticleSpawn, ParticleSprite, PresentationSample, PresentationTrack, WindowEffect,
    WindowMorphCrop, WindowVisualTransform,
};
use crate::generation_primitives::builders;
use std::time::Duration;

const YELLOW: [u8; 4] = [250, 220, 40, 255];

/// A still background in one colour, so a pixel showing it shows the desktop.
const BACKGROUND: &str = "vec3 seeddesk_background(vec2 uv) { return vec3(0.0, 0.6, 0.0); }";

/// How far the track moves the window, in logical pixels.
const MOVE: [i32; 2] = [100, 40];

const SHEAR: i32 = 30;

fn track() -> PresentationTrack {
    let sample = |translation: [i32; 2]| PresentationSample {
        opacity: 1000,
        scale: [1000, 1000],
        translation: translation.map(|value| value * UNIT),
        progress: 250,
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
        custom_sprite: None,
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

/// Geometric morph crop over `content` holding at half width so the right half is clipped.
fn effect(content: Rect) -> WindowEffect {
    WindowEffect {
        progress: 250,
        frame: [content.x, content.y, content.width, content.height].map(|value| value * UNIT),
        time_ms: 0,
        material: None,
        morph: Some(WindowMorphCrop {
            reach: [512, 1024],
            stagger: [0, 0],
        }),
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
    let composed = GpuScene {
        windows: vec![WindowVisualTransform {
            pivot,
            effect: Some(effect(content)),
            track: Some(track()),
            deform: Some(shear(content)),
            ..builders::window_transform(id)
        }],
        particles: vec![carried(born, pivot)],
        background_program: Some(background.clone()),
        ..GpuScene::default()
    };
    session
        .adopt_gpu_scene(composed)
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
        "the crop shows the left half up to where the window's middle went"
    );
    assert_eq!(
        moved(130 + sheared(10), 10),
        desktop,
        "the crop hides the right half where the window's right half went"
    );
    assert_eq!(
        moved(20 + sheared(110), 110),
        RED,
        "the bend carries the bottom of the window to the right"
    );
    assert_eq!(moved(5, 110), desktop, "and away from where it stood");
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
