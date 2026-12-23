//! The particles a theme sends flying at the desktop's events, on the manual
//! clock: which emitters an event starts, what they ride and aim at, and that
//! they are withdrawn with one wake-up once their last particle has died.
use super::*;
use seeddesk_core::desktop_protocol::{ParticleEmitter, ParticleSpawn, ParticleSprite};
use seeddesk_ui::appearance::theme::particles::{
    Birthplace, CustomSprite, Emitter, Event, Sprite, SpriteShape, SpriteTone, Toward,
};
use seeddesk_ui::appearance::theme::{named, Published, SHIPPED};
use seeddesk_ui::appearance::Snapshot;

fn choosing(theme: &str, adjust: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    AppearanceGuard::theme(theme, adjust)
}

fn woken(state: DesktopState, elapsed_micros: u64) -> (DesktopState, DesktopAction) {
    validated_wake_action(state, elapsed_micros)
}

fn desktop() -> DesktopState {
    let mut state = click_focus_state();
    state.pointer = Point { x: 500.0, y: 120.0 };
    refresh_scene(&mut state);
    state
}

fn emitters(state: &DesktopState) -> &[ParticleEmitter] {
    &state.appearance.gpu_scene.particles
}

fn sprites(state: &DesktopState) -> Vec<ParticleSprite> {
    emitters(state)
        .iter()
        .map(|emitter| emitter.sprite)
        .collect()
}

/// Paper's flames, smoke and sparks are drawn by the burn window effect while its ash, which
/// outlives the window, uses a particle emitter; emitters stay declared until the last particle
/// dies, then withdraw on one wake-up.
#[test]
fn paper_burns_a_closing_window_into_ash_along_its_front() {
    let _theme = choosing("paper", |_| {});
    let (state, _, _) = press_key(desktop(), alt(), CLOSE_WINDOW_EVDEV_CODE);
    let ash = emitters(&state)
        .iter()
        .find(|emitter| emitter.sprite == ParticleSprite::Ash)
        .expect("ash flies");
    assert!(matches!(ash.spawn, ParticleSpawn::Line { .. }));
    let carrier = ash.carrier.as_ref().expect("the ash rides the front");
    let [first, .., last] = carrier.track.samples.as_slice() else {
        panic!("the front stands still");
    };
    assert!(
        first.scale[0] < last.scale[0],
        "the front spreads: {first:?} to {last:?}"
    );
    let ids = emitters(&state)
        .iter()
        .map(|emitter| emitter.id)
        .collect::<Vec<_>>();
    assert!(state.wake_after_micros.is_some());
    let (state, _) = woken(state, 100_000);
    assert_eq!(
        emitters(&state)
            .iter()
            .map(|emitter| emitter.id)
            .collect::<Vec<_>>(),
        ids,
        "the same emitters go on, on the clocks the broker started"
    );
    let (state, _) = woken(state, 3_000_000);
    assert!(emitters(&state).is_empty(), "every particle has died");
}

#[test]
fn nothing_flies_under_original_reduced_motion_high_contrast_or_without_screen_effects() {
    type Adjusted = (&'static str, fn(&mut Snapshot));
    let adjustments: [Adjusted; 4] = [
        ("original", |_| {}),
        ("paper", |snapshot| {
            snapshot.preferences.reduced_motion = true
        }),
        ("paper", |snapshot| {
            snapshot.preferences.high_contrast = true
        }),
        ("paper", |snapshot| {
            snapshot.preferences.screen_effects = false
        }),
    ];
    for (theme, adjust) in adjustments {
        let _theme = choosing(theme, adjust);
        let (state, _, _) = press_key(desktop(), alt(), CLOSE_WINDOW_EVDEV_CODE);
        assert!(
            emitters(&state).is_empty(),
            "{theme}: {:?}",
            sprites(&state)
        );
        let mut state = desktop();
        minimize_window(&mut state, 1);
        refresh_scene(&mut state);
        assert!(emitters(&state).is_empty(), "{theme}");
    }
}

/// Sci-Fi streams a minimised window's data bits into its button on the bar,
/// born wherever the shrinking window has got to.
#[test]
fn sci_fi_streams_a_minimised_window_into_its_button() {
    let _theme = choosing("sci-fi", |_| {});
    let mut state = desktop();
    let button = button_centre_of(&state, 1).expect("the bar lists the window");
    minimize_window(&mut state, 1);
    refresh_scene(&mut state);
    let bits = emitters(&state)
        .iter()
        .find(|emitter| emitter.sprite == ParticleSprite::Pixel)
        .expect("data bits fly");
    let target = bits.target.as_ref().expect("they stream somewhere");
    assert_eq!(
        target.at,
        button.map(|value| (value * SCENE_UNITS_PER_PIXEL as f32).round() as i32)
    );
    assert_eq!(target.pull, 1000);
    assert!(bits.carrier.is_some(), "born where the window has got to");
}

/// Kintsugi's gold beam is born at a window's button on the bar as the window comes back from
/// it and flies into the middle of the arriving window, standing where the button stands rather
/// than riding the window on its way.
#[test]
fn kintsugi_beams_a_window_coming_back_out_of_its_button() {
    let _theme = choosing("kintsugi", |_| {});
    let mut state = desktop();
    let button = button_centre_of(&state, 1).expect("the bar lists the window");
    minimize_window(&mut state, 1);
    refresh_scene(&mut state);
    let (mut state, _) = woken(state, 2_000_000);
    let window = |state: &DesktopState| {
        state
            .windows
            .iter()
            .find(|window| window.id == 1)
            .cloned()
            .expect("the window stands")
    };
    assert!(!window(&state).presentation.shown);
    restore_window(&mut state, 1);
    refresh_scene(&mut state);
    let middle = {
        let extent = window_extent_of(&window(&state));
        [
            extent.x as f32 + extent.width as f32 / 2.0,
            extent.y as f32 + extent.height as f32 / 2.0,
        ]
    };
    let scene =
        |point: [f32; 2]| point.map(|value| (value * SCENE_UNITS_PER_PIXEL as f32).round() as i32);
    let beam = emitters(&state)
        .iter()
        .find(|emitter| emitter.spawn == ParticleSpawn::Point { at: scene(button) })
        .expect("the beam is born at the button");
    let target = beam.target.as_ref().expect("it flies somewhere");
    assert_eq!(target.at, scene(middle), "into the arriving window");
    assert_eq!(target.pull, 1000);
    assert!(
        beam.carrier.is_none(),
        "the button does not move with the window"
    );
}

/// An emitter born at the button of an event whose subject has none on the bar — a press of the
/// pointer — sends nothing flying, and every other emitter of that event still flies.
#[test]
fn an_emitter_born_at_a_button_that_is_not_there_sends_nothing_flying() {
    let mut theme = named("paper").expect("Paper ships");
    let plain = Emitter {
        burst: 8,
        ..theme.particles.at(Event::WindowMaximise)[0].clone()
    };
    let homing = Emitter {
        burst: 9,
        from: Birthplace::Button,
        toward: Some(Toward::Middle),
        ..plain.clone()
    };
    theme
        .particles
        .events
        .insert(Event::Click.name().into(), vec![homing, plain]);
    let _theme = choosing("paper", |snapshot| {
        snapshot.theme = Some(std::sync::Arc::new(Published {
            accent: snapshot.preferences.accent,
            theme,
        }));
    });
    let (state, _) = press_at(desktop(), 900.0, 500.0);
    let bursts = emitters(&state)
        .iter()
        .map(|emitter| emitter.burst)
        .collect::<Vec<_>>();
    assert!(bursts.contains(&8), "{bursts:?}");
    assert!(!bursts.contains(&9), "{bursts:?}");
}

#[test]
fn a_notification_arriving_sends_its_particles_flying_once() {
    let _theme = choosing("sci-fi", |_| {});
    let mut state = desktop();
    add_notification(&mut state, published_notification(1, "Arrived", &[]), true);
    refresh_scene(&mut state);
    let card = notification_popup_layouts(&state)[0].card.panel;
    let arriving = emitters(&state)
        .iter()
        .filter(|emitter| {
            matches!(emitter.spawn, ParticleSpawn::Edges { rectangle, .. }
                if rectangle == SceneRect::from_logical(card))
        })
        .count();
    assert_eq!(arriving, 1);
    let count = emitters(&state).len();
    refresh_scene(&mut state);
    assert_eq!(emitters(&state).len(), count, "it arrived only once");
}

/// Conversation Pit throws confetti when a launch's frame goes up, and the
/// stars of a window plopping down fly from its frame too.
#[test]
fn conversation_pit_throws_confetti_when_a_launch_s_frame_goes_up() {
    let _theme = choosing("conversation-pit", |_| {});
    let _ = desktop();
    let catalog = type_ahead_terminal();
    let (state, _, _) = launched_terminal(&catalog);
    let sprites = sprites(&state);
    assert!(sprites.contains(&ParticleSprite::Confetti), "{sprites:?}");
    assert!(sprites.contains(&ParticleSprite::Star), "{sprites:?}");
}

#[test]
fn particles_are_withdrawn_with_one_wake_and_the_desktop_then_asks_for_nothing() {
    let _theme = choosing("conversation-pit", |_| {});
    let mut state = desktop();
    let mut window = state.windows[0].clone();
    window.id = 7;
    window.rectangle = rect(360, 120, 300, 200);
    state.windows.push(window);
    refresh_scene(&mut state);
    assert_eq!(sprites(&state), [ParticleSprite::Star]);
    let ends = 170_000 + 950_000 + 40_000;
    assert!(state.wake_after_micros.is_some_and(|wake| wake <= ends));
    let (state, _) = woken(state, ends);
    assert!(emitters(&state).is_empty());
    let (state, _) = woken(state, 1_000_000);
    assert_eq!(state.wake_after_micros, None, "the desktop stands still");
}

#[test]
fn a_press_of_the_pointer_starts_a_theme_s_click_emitters_where_it_was_pressed() {
    let mut theme = named("paper").expect("Paper ships");
    let click = Emitter {
        burst: 8,
        ..theme.particles.at(Event::WindowMaximise)[0].clone()
    };
    theme
        .particles
        .events
        .insert(Event::Click.name().into(), vec![click]);
    let _theme = choosing("paper", |snapshot| {
        snapshot.theme = Some(std::sync::Arc::new(Published {
            accent: snapshot.preferences.accent,
            theme,
        }));
    });
    let (state, _) = press_at(desktop(), 900.0, 500.0);
    let click = emitters(&state)
        .iter()
        .find(|emitter| emitter.burst == 8)
        .expect("the press sent its particles flying");
    let ParticleSpawn::Edges { rectangle, .. } = click.spawn else {
        panic!("born on the edges of the press: {:?}", click.spawn);
    };
    assert_eq!(
        [
            rectangle.x + rectangle.width / 2,
            rectangle.y + rectangle.height / 2
        ],
        [900 * SCENE_UNITS_PER_PIXEL, 500 * SCENE_UNITS_PER_PIXEL]
    );
}

/// Every emitter every shipped theme names stands for a broker emitter the
/// broker accepts over a window: none is quietly dropped.
#[test]
fn every_shipped_theme_s_emitters_become_emitters_the_broker_accepts() {
    let subject = rect(200, 150, 640, 420);
    for shipped in SHIPPED {
        let _theme = choosing(shipped.name, |_| {});
        let state = desktop();
        let theme = named(shipped.name).expect("shipped");
        for event in Event::ALL {
            let (named, built) = particles::emitters_for_tests(&state, event, subject);
            assert_eq!(built.len(), named, "{} {}", shipped.name, event.name());
            for emitter in &built {
                emitter.validate().unwrap();
            }
            assert!(theme
                .particles
                .at(event)
                .iter()
                .all(|emitter| emitter.sprite != Sprite::Unknown));
        }
    }
}

/// Renders style-gallery particle frames per decorated event using the broker's CPU reference and
/// window stand-in; Original emits no frames so comparisons against older revisions stay unchanged.
#[test]
fn style_gallery_particles() {
    use crate::scene_primitives::{builders, reference};
    use seeddesk_ui::appearance::theme::probe as gallery_theme;
    const MOMENTS_MS: [u64; 6] = [40, 140, 280, 460, 700, 1100];
    let _restore = AppearanceGuard::capture();
    let snapshot = gallery_theme::style_gallery(Snapshot::default());
    seeddesk_ui::appearance::adopt(snapshot);
    forget_processor_art();
    let pictures = std::env::var_os("SEEDDESK_APP_FRAME_DIR").is_some();
    let decorated = |event: Event| {
        seeddesk_ui::appearance::theme::with(|theme| !theme.particles.at(event).is_empty())
    };
    type Start = (&'static str, Option<u64>, fn() -> DesktopState);
    // Each event starts on a desktop with nothing else in flight.
    let started: [Start; 6] = [
        ("window-open", Some(7), || {
            let mut state = desktop();
            let mut window = state.windows[0].clone();
            window.id = 7;
            window.rectangle = rect(360, 160, 520, 340);
            state.windows.push(window);
            refresh_scene(&mut state);
            state
        }),
        ("window-close", Some(1), || {
            press_key(desktop(), alt(), CLOSE_WINDOW_EVDEV_CODE).0
        }),
        ("window-minimise", Some(1), || {
            let mut state = desktop();
            minimize_window(&mut state, 1);
            refresh_scene(&mut state);
            state
        }),
        ("window-maximise", Some(1), || {
            let mut state = desktop();
            maximize_window(&mut state, 1);
            refresh_scene(&mut state);
            state
        }),
        ("notification", None, || {
            let mut state = desktop();
            add_notification(&mut state, published_notification(1, "Arrived", &[]), true);
            refresh_scene(&mut state);
            state
        }),
        ("launch", None, || {
            let _ = desktop();
            launched_terminal(&type_ahead_terminal()).0
        }),
    ];
    for (name, window, start) in started {
        particles::forget_for_tests();
        let state = start();
        let event = Event::ALL
            .into_iter()
            .find(|event| event.name().replace('_', "-") == name)
            .unwrap_or(Event::Launch);
        let emitters = state.appearance.gpu_scene.particles.clone();
        // A launch's frame opens as its window will, so a launch sends the
        // theme's opening particles flying too.
        let decorated =
            decorated(event) || (event == Event::Launch && decorated(Event::WindowOpen));
        if !decorated {
            assert!(emitters.is_empty(), "{name}: nothing flies");
            continue;
        }
        assert!(!emitters.is_empty(), "{name}: the theme's particles fly");
        if !pictures {
            continue;
        }
        let stand_in = window.and_then(|window| {
            let shown = state
                .windows
                .iter()
                .find(|candidate| candidate.id == window)?;
            Some((window, window_extent_of(shown)))
        });
        for moment in MOMENTS_MS {
            let label = format!("particles-{name}-{moment:04}ms-text-100");
            if !gallery_theme::style_gallery_keeps(&label) {
                continue;
            }
            let mut picture = super::style_gallery::scene_picture(&state);
            let output = state.outputs[0];
            let scale = state.displays[0].scale_percent;
            let mut canvas = reference::RgbaCanvas {
                pixels: &mut picture.pixels,
                size: [picture.width as u32, picture.height as u32],
                viewport: SceneRect::from_logical(output),
                scale_percent: scale,
            };
            if let Some((window, extent)) = stand_in {
                let shown = state
                    .appearance
                    .gpu_scene
                    .windows
                    .iter()
                    .find(|transform| transform.window == window)
                    .map(|transform| transform.at(moment * 1000));
                let unit = f64::from(SCENE_UNITS_PER_PIXEL);
                let rectangle = SceneRect::from_logical(extent);
                let (opacity, scaled) = shown.map_or((1.0, rectangle), |shown| {
                    let place = |value: i64, axis: usize| {
                        let pivot = f64::from(shown.pivot[axis]);
                        pivot
                            + (value as f64 - pivot) * f64::from(shown.scale[axis]) / 1000.0
                            + f64::from(shown.translation[axis])
                    };
                    let (left, top) = (place(rectangle.x.into(), 0), place(rectangle.y.into(), 1));
                    let (right, bottom) =
                        (place(rectangle.right(), 0), place(rectangle.bottom(), 1));
                    (
                        f64::from(shown.opacity) / 1000.0,
                        SceneRect {
                            x: left.round() as i32,
                            y: top.round() as i32,
                            width: ((right - left).round() as i32).max(unit as i32),
                            height: ((bottom - top).round() as i32).max(unit as i32),
                        },
                    )
                });
                let mut ink = panel_rgba();
                ink[3] = (f64::from(ink[3]) * opacity).round() as u8;
                reference::draw_shaped_box(&mut canvas, &builders::shaped_box(scaled, ink))
                    .expect("the stand-in draws");
            }
            let particles = emitters
                .iter()
                .rev()
                .flat_map(|emitter| emitter.particles_at(moment * 1000))
                .collect::<Vec<_>>();
            reference::particles::draw_particles_with_sprites(
                &mut canvas,
                &particles,
                &state.appearance.gpu_scene.custom_particle_sprites,
            )
            .expect("the particles draw on their reference");
            picture.keep(&label);
        }
    }
}

#[test]
fn custom_sprite_emitters_rasterize_populate_gpu_scene_and_respect_accessibility() {
    use crate::scene_primitives::reference;

    let diamond = CustomSprite {
        tumble_shade: true,
        shapes: vec![
            SpriteShape::Polygon {
                points: vec![[0.0, -0.92], [0.74, 0.0], [0.0, 0.92], [-0.74, 0.0]],
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            },
            SpriteShape::Stroke {
                points: vec![[0.0, -0.92], [0.74, 0.0], [0.0, 0.92], [-0.74, 0.0]],
                width: 0.10,
                closed: true,
                tone: SpriteTone::Rim,
                opacity: 0.85,
                cut: false,
            },
        ],
    };
    let expected_hash = diamond.content_hash();

    let mut theme = named("paper").expect("Paper ships");
    theme.particles.sprites.insert("gem".into(), diamond);
    let mut click_emitter = theme.particles.at(Event::WindowMaximise)[0].clone();
    click_emitter.sprite = Sprite::Dot;
    click_emitter.custom_sprite = Some("gem".into());
    click_emitter.burst = 6;
    click_emitter.every_ms = 0;
    click_emitter.for_ms = 0;
    click_emitter.delay_ms = 0;
    click_emitter.life_ms = [400, 400];
    theme
        .particles
        .events
        .insert(Event::Click.name().into(), vec![click_emitter]);
    theme.validate().unwrap();

    let _theme = choosing("paper", |snapshot| {
        snapshot.theme = Some(std::sync::Arc::new(Published {
            accent: snapshot.preferences.accent,
            theme: theme.clone(),
        }));
    });

    // Theme adoption warms custom sprites off the declare() hot path before any event fires.
    assert!(
        !particles::has_cached_custom_sprite_for_tests(expected_hash),
        "cache starts cold before theme warming"
    );
    particles::warm_theme_sprites();
    assert!(
        particles::has_cached_custom_sprite_for_tests(expected_hash),
        "warm_theme_sprites() must populate the sprite cache before declare()"
    );

    let (state, _) = press_at(desktop(), 500.0, 300.0);
    state
        .appearance
        .gpu_scene
        .validate(&state.windows, &state.outputs)
        .unwrap();
    let click = emitters(&state)
        .iter()
        .find(|emitter| emitter.custom_sprite == Some(expected_hash))
        .expect("custom sprite emitter launched");
    assert_eq!(click.burst, 6);
    assert_eq!(state.appearance.gpu_scene.custom_particle_sprites.len(), 1);
    let sprite_entry = &state.appearance.gpu_scene.custom_particle_sprites[0];
    assert_eq!(sprite_entry.id, expected_hash);
    assert_eq!((sprite_entry.width, sprite_entry.height), (64, 64));
    assert!(sprite_entry.tumble_shade);

    // Reference renderer draws visible non-zero pixels from the custom sprite bitmap.
    let live = click.particles_at(0);
    let mut pixels = vec![0_u8; 1024 * 600 * 4];
    reference::particles::draw_particles_with_sprites(
        &mut reference::RgbaCanvas {
            pixels: &mut pixels,
            size: [1024, 600],
            viewport: SceneRect::from_logical(Rect {
                x: 0,
                y: 0,
                width: 1024,
                height: 600,
            }),
            scale_percent: 100,
        },
        &live,
        &state.appearance.gpu_scene.custom_particle_sprites,
    )
    .unwrap();
    assert!(
        pixels.as_chunks::<4>().0.iter().any(|px| px[3] > 0),
        "custom sprite particle must paint visible pixels"
    );

    // Second click deduplicates the custom sprite table to 1 entry.
    let (state, _) = press_at(state, 540.0, 320.0);
    assert_eq!(state.appearance.gpu_scene.custom_particle_sprites.len(), 1);

    // Expiry clears both emitters and custom_particle_sprites cleanly.
    let (state, _) = woken(state, 1_000_000);
    assert!(emitters(&state).is_empty());
    assert!(state
        .appearance
        .gpu_scene
        .custom_particle_sprites
        .is_empty());

    // Accessibility guards (Reduce motion / High contrast / Screen effects off) suppress custom
    // sprites and leave custom_particle_sprites empty.
    for adjust in [
        (|s: &mut Snapshot| s.preferences.reduced_motion = true) as fn(&mut Snapshot),
        |s: &mut Snapshot| s.preferences.high_contrast = true,
        |s: &mut Snapshot| s.preferences.screen_effects = false,
    ] {
        let _guard = choosing("paper", |snapshot| {
            adjust(snapshot);
            snapshot.theme = Some(std::sync::Arc::new(Published {
                accent: snapshot.preferences.accent,
                theme: theme.clone(),
            }));
        });
        let (suppressed, _) = press_at(desktop(), 500.0, 300.0);
        assert!(emitters(&suppressed).is_empty());
        assert!(suppressed
            .appearance
            .gpu_scene
            .custom_particle_sprites
            .is_empty());
    }
}
