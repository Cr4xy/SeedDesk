//! Particle emitters drawn through real preparation and GLES, held to the
//! generation's CPU reference sprite for sprite.
use super::*;
use crate::desktop_protocol::{
    GpuScene, ParticleColouring, ParticleEmitter, ParticleLayer, ParticleSpawn, ParticleSprite,
    SceneRect,
};
use crate::generation_primitives::reference;
const OUTPUT: &str = "Virtual-1";
const PX: i32 = 1024;

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    session.move_pointer(point(780.0, 580.0));
    session
}

fn adopt(session: &mut HeadlessSession, scene: GpuScene) -> Result<()> {
    session.adopt_gpu_scene(scene)
}

/// One emitter giving `sprite` a single still particle at `at`, `size`
/// across, tumbling partway over where its sprite tumbles.
fn one(id: u64, sprite: ParticleSprite, at: [i32; 2], size: u32, glow: u16) -> ParticleEmitter {
    ParticleEmitter {
        id,
        seed: id * 31,
        layer: ParticleLayer::Windows,
        sprite,
        spawn: ParticleSpawn::Point { at },
        carrier: None,
        delay_micros: 0,
        burst: 1,
        interval_micros: 0,
        emit_micros: 0,
        looping: false,
        life_micros: [2_000_000, 2_000_000],
        speed: [0, 0],
        direction: 0,
        spread: 0,
        outward: false,
        gravity: [0, 0],
        drag: 0,
        turbulence: 0,
        turbulence_millihertz: 0,
        target: None,
        size: [size, size],
        size_spread: 0,
        stretch_ms: 0,
        spin: [0, 0],
        align: false,
        flutter_millihertz: if matches!(
            sprite,
            ParticleSprite::Confetti | ParticleSprite::Scrap | ParticleSprite::Prism
        ) {
            500
        } else {
            0
        },
        colours: vec![[250, 170, 60, 230]],
        colouring: ParticleColouring::OverLife,
        fade: [0, 0],
        glow,
        built_in: false,
    }
}

fn library() -> Vec<ParticleEmitter> {
    let mut emitters = ParticleSprite::ALL
        .iter()
        .enumerate()
        .map(|(index, sprite)| {
            one(
                index as u64 + 1,
                *sprite,
                [(44 + 64 * index as i32) * PX, 150 * PX],
                40 * PX as u32,
                0,
            )
        })
        .collect::<Vec<_>>();
    emitters.extend(
        ParticleSprite::ALL
            .iter()
            .enumerate()
            .map(|(index, sprite)| {
                one(
                    index as u64 + 21,
                    *sprite,
                    [(44 + 64 * index as i32) * PX, 300 * PX],
                    24 * PX as u32,
                    800,
                )
            }),
    );
    let mut streak = one(
        40,
        ParticleSprite::Spark,
        [400 * PX, 450 * PX],
        6 * PX as u32,
        300,
    );
    streak.speed = [400 * PX as u32, 400 * PX as u32];
    streak.direction = 30_000;
    streak.align = true;
    streak.stretch_ms = 200;
    emitters.push(streak);
    emitters
}

fn viewport() -> SceneRect {
    SceneRect::from_logical(Rect {
        x: 0,
        y: 0,
        width: 800,
        height: 600,
    })
}

#[test]
fn particles_draw_every_sprite_as_the_cpu_reference_does() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.render_output(OUTPUT);
    let scene = GpuScene {
        particles: library(),
        ..GpuScene::default()
    };
    adopt(&mut session, scene.clone()).unwrap();
    let shown = session.render_output(OUTPUT);
    assert_ne!(shown.pixels, before.pixels);
    // Nothing has moved on the clock since adoption: every particle stands
    // as it was born.
    let particles = scene
        .particles
        .iter()
        .rev()
        .flat_map(|emitter| emitter.particles_at(0))
        .collect::<Vec<_>>();
    assert_eq!(particles.len(), 2 * ParticleSprite::ALL.len() + 1);
    let mut expected = before.pixels.clone();
    reference::particles::draw_particles_linear(
        &mut reference::RgbaCanvas {
            pixels: &mut expected,
            size: [800, 600],
            viewport: viewport(),
            scale_percent: 100,
        },
        &particles,
    )
    .unwrap();
    let worst = shown
        .pixels
        .iter()
        .zip(&expected)
        .enumerate()
        .max_by_key(|(_, (a, b))| a.abs_diff(**b))
        .map(|(index, (a, b))| (index / 4 % 800, index / 4 / 800, a.abs_diff(*b)))
        .unwrap();
    assert!(worst.2 <= 3, "GPU/reference particle mismatch at {worst:?}");
}

/// The session's Ctrl+Alt+Shift+E and a lock's exclusive plane take every
/// particle away, as they take the screen effect.
#[test]
fn particles_leave_the_screen_with_the_session_shortcut_and_under_a_lock() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.render_output(OUTPUT);
    adopt(
        &mut session,
        GpuScene {
            particles: library(),
            ..GpuScene::default()
        },
    )
    .unwrap();
    assert_ne!(session.render_output(OUTPUT).pixels, before.pixels);
    let before_state = session.runtime.wayland.desktop_snapshot();
    let mut exclusive = before_state.clone();
    exclusive.appearance.scene_plane = ScenePlane::Exclusive;
    let exclusive = session
        .runtime
        .prepare_gpu_migration(&before_state, exclusive)
        .unwrap();
    session.runtime.apply_desktop_state(&exclusive);
    let locked = session.render_output(OUTPUT);
    let mut chrome = exclusive.clone();
    chrome.appearance.scene_plane = ScenePlane::Chrome;
    let chrome = session
        .runtime
        .prepare_gpu_migration(&exclusive, chrome)
        .unwrap();
    session.runtime.apply_desktop_state(&chrome);
    assert_ne!(session.render_output(OUTPUT).pixels, locked.pixels);
    session
        .runtime
        .execute_broker_keyboard_action(Some(KeyboardAction::DisableEffect));
    assert!(session.runtime.effects_disabled);
    assert_eq!(session.render_output(OUTPUT).pixels, before.pixels);
}

/// An emitter past its bounds is refused with the whole declaration, and the
/// standing one is kept.
#[test]
fn particles_past_their_bounds_refuse_the_declaration() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut crowded = one(
        1,
        ParticleSprite::Dot,
        [100 * PX, 100 * PX],
        8 * PX as u32,
        0,
    );
    crowded.burst = 255;
    adopt(
        &mut session,
        GpuScene {
            particles: vec![crowded.clone(); 4],
            ..GpuScene::default()
        },
    )
    .unwrap();
    let standing = session.runtime.wayland.desktop_appearance.clone();
    assert!(adopt(
        &mut session,
        GpuScene {
            particles: vec![crowded; 5],
            ..GpuScene::default()
        },
    )
    .is_err());
    assert_eq!(session.runtime.wayland.desktop_appearance, standing);
}

/// While an Asset Repository theme is active on a display showing a sensitive
/// window, broker particle suppression drops theme-declared particles while
/// still drawing built-in particles (such as typing sparks); credential prompts
/// and lock screens suppress both.
#[test]
fn built_in_particles_render_while_repository_theme_suppresses_theme_particles() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut app, window) = session.open_window("Sensitive", (160, 120));
    app.set_sensitive_input(window, true);
    app.draw(&mut session, window);
    let before = session.render_output(OUTPUT);

    let theme_emitter = one(
        1,
        ParticleSprite::Dot,
        [100 * PX, 500 * PX],
        40 * PX as u32,
        0,
    );
    let mut built_in_emitter = one(
        2,
        ParticleSprite::Dot,
        [600 * PX, 500 * PX],
        40 * PX as u32,
        0,
    );
    built_in_emitter.built_in = true;
    let theme_hint = crate::desktop_protocol::ActiveThemeHint {
        reference: "repository:demo:veil".to_owned(),
        commit: Some("a".repeat(40)),
        ..crate::desktop_protocol::ActiveThemeHint::default()
    };
    adopt(
        &mut session,
        GpuScene {
            theme_hint: Some(theme_hint),
            particles: vec![theme_emitter, built_in_emitter],
            ..GpuScene::default()
        },
    )
    .unwrap();
    let shown = session.render_output(OUTPUT);
    assert_eq!(
        shown.pixel(100, 500),
        before.pixel(100, 500),
        "theme particle should be suppressed under a repository theme on a private display"
    );
    assert_ne!(
        shown.pixel(600, 500),
        before.pixel(600, 500),
        "built-in particle should keep rendering under repository-theme private suppression"
    );

    let base_state = session.runtime.wayland.desktop_snapshot();
    let mut prompt_state = base_state.clone();
    prompt_state.appearance.credential_prompt = true;
    let prompt_state = session
        .runtime
        .prepare_gpu_migration(&base_state, prompt_state)
        .unwrap();
    session.runtime.apply_desktop_state(&prompt_state);
    let under_prompt = session.render_output(OUTPUT);
    assert_eq!(under_prompt.pixel(100, 500), before.pixel(100, 500));
    assert_eq!(
        under_prompt.pixel(600, 500),
        before.pixel(600, 500),
        "credential prompt must suppress built-in particles too"
    );

    let mut lock_state = prompt_state.clone();
    lock_state.appearance.credential_prompt = false;
    lock_state.appearance.lock_screen = true;
    lock_state.appearance.scene_plane = ScenePlane::Exclusive;
    let lock_state = session
        .runtime
        .prepare_gpu_migration(&prompt_state, lock_state)
        .unwrap();
    session.runtime.apply_desktop_state(&lock_state);
    let under_lock = session.render_output(OUTPUT);
    assert_eq!(under_lock.pixel(100, 500), before.pixel(100, 500));
    assert_eq!(
        under_lock.pixel(600, 500),
        before.pixel(600, 500),
        "lock screen must suppress built-in particles too"
    );
}
