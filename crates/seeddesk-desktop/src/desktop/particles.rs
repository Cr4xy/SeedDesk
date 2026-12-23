//! Broker simulates and draws particles at every refresh with zero per-frame generation cost until
//! withdrawal; emitters ride window tracks or the front of its effect, or start at a window's bar
//! button. Disabled under Reduce motion, high contrast, Screen effects off, or broker lock/shortcut
//! planes.

use super::*;
use seeddesk_core::desktop_protocol::{
    CustomParticleSprite, ParticleCarrier, ParticleColouring, ParticleEmitter, ParticleLayer,
    ParticleSpawn, ParticleSprite, ParticleTarget, PresentationSample, PresentationTrack,
    EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT, EDGE_TOP, MAX_CUSTOM_PARTICLE_SPRITES,
    MAX_PARTICLE_EMITTERS, MAX_SCENE_PARTICLES,
};
use seeddesk_ui::appearance::theme::effect_material::{EffectFront, FrontAxis};
use seeddesk_ui::appearance::theme::motion::Reveal;
pub(super) use seeddesk_ui::appearance::theme::particles::Event;
use seeddesk_ui::appearance::theme::particles::{
    Birthplace, CustomSprite, Edge, Emitter, Layer, Riding, Sprite, Toward,
};
use seeddesk_ui::appearance::{self as visual, theme};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// How long after its last particle should have died an emitter is still
/// declared: the broker starts its clock when it adopts the answer, a little
/// after this generation composed it.
const WITHDRAW_GRACE_MICROS: u64 = 40_000;

#[derive(Clone, Debug)]
struct Happened {
    event: Event,
    /// What it happened to, in logical pixels: a window with its title bar,
    /// a notification card, a display, or a small square round the pointer.
    subject: Rect,
    window: Option<u64>,
    /// The centre of the window's button on the bar, when it has one.
    button: Option<[f32; 2]>,
    pointer: [f32; 2],
}

struct Flying {
    emitter: ParticleEmitter,
    custom_sprite: Option<CustomParticleSprite>,
    /// On the motion clock.
    ends: u64,
    /// Whether this emitter came from typing sparks rather than theme events.
    thrown: bool,
}

const MAX_CACHED_CUSTOM_SPRITES: usize = 32;

#[derive(Default)]
struct Particles {
    happened: Vec<Happened>,
    /// Emitters the desktop built itself rather than read from the theme —
    /// sparks a keystroke throws — waiting for the next composition.
    thrown: Vec<ParticleEmitter>,
    flying: Vec<Flying>,
    /// Deterministic rasterized custom particle sprites cached by content hash.
    sprite_cache: BTreeMap<u64, CustomParticleSprite>,
    /// The notifications standing over the screen at the last composition;
    /// nothing before the first, so a reload sends nothing flying.
    known_popups: Option<BTreeSet<notifications::NotificationKey>>,
    was_locked: Option<bool>,
    next_id: u64,
    next_seed: u64,
}

thread_local! {
    static PARTICLES: RefCell<Particles> = RefCell::new(Particles {
        // Disjoint ID range from shell_motion, window_bend, and prior generations; broker shares
        // one PresentationTracks timestamp table.
        next_id: (u64::from(std::process::id()) << 32) | 0xC000_0000,
        ..Particles::default()
    });
}

fn allowed() -> bool {
    visual::screen_effects() && !visual::high_contrast() && !visual::reduced_motion()
}

pub(super) fn particles_allowed() -> bool {
    allowed()
}

pub(super) fn has_active_or_pending() -> bool {
    PARTICLES.with(|particles| {
        let particles = particles.borrow();
        !particles.happened.is_empty()
            || !particles.thrown.is_empty()
            || !particles.flying.is_empty()
    })
}

/// Queues a desktop-built emitter for the next composition; `build` receives `(id, seed)`. Returns
/// false and drops it if suppressed (accessibility settings or credential prompt) or broker
/// validation fails.
pub(super) fn throw(build: impl FnOnce(u64, u64) -> ParticleEmitter) -> bool {
    if !allowed() {
        return false;
    }
    PARTICLES.with(|particles| {
        let particles = &mut *particles.borrow_mut();
        let (id, seed) = fresh(particles);
        let emitter = build(id, seed);
        if emitter.validate().is_err() {
            return false;
        }
        particles.thrown.push(emitter);
        true
    })
}

fn centre_of(rectangle: Rect) -> [f32; 2] {
    [
        rectangle.x as f32 + rectangle.width as f32 / 2.0,
        rectangle.y as f32 + rectangle.height as f32 / 2.0,
    ]
}

fn pointer_of(state: &DesktopState) -> [f32; 2] {
    [state.pointer.x as f32, state.pointer.y as f32]
}

/// Queues `event` emitters for `window` starting at next composition. Called during shell motion
/// updates, so it reads only the window and its bar button.
pub(super) fn window_event(state: &DesktopState, event: Event, window: u64) {
    let (decorated, aims) = theme::with(|theme| {
        let emitters = theme.particles.at(event);
        (
            !emitters.is_empty(),
            emitters.iter().any(|emitter| {
                emitter.toward == Some(Toward::Button) || emitter.from == Birthplace::Button
            }),
        )
    });
    if !allowed() || !decorated {
        return;
    }
    let Some(found) = state
        .windows
        .iter()
        .find(|candidate| candidate.id == window)
    else {
        return;
    };
    let happened = Happened {
        event,
        subject: shell_motion::window_extent_of(found),
        window: Some(window),
        button: aims
            .then(|| shell_motion::button_centre_of(state, window))
            .flatten(),
        pointer: pointer_of(state),
    };
    PARTICLES.with(|particles| particles.borrow_mut().happened.push(happened));
}

pub(super) fn launch_event(state: &DesktopState, frame: Rect) {
    for event in [Event::Launch, Event::WindowOpen] {
        let decorated = theme::with(|theme| !theme.particles.at(event).is_empty());
        if !allowed() || !decorated {
            continue;
        }
        let happened = Happened {
            event,
            subject: frame,
            window: None,
            button: None,
            pointer: pointer_of(state),
        };
        PARTICLES.with(|particles| particles.borrow_mut().happened.push(happened));
    }
}

/// Notes a press of the pointer's primary button at `position`: the hook a
/// theme's `click` emitters start from.
pub(super) fn pointer_pressed(position: Point) {
    if !allowed() || !theme::with(|theme| !theme.particles.at(Event::Click).is_empty()) {
        return;
    }
    let at = [position.x as f32, position.y as f32];
    let happened = Happened {
        event: Event::Click,
        subject: Rect {
            x: at[0].round() as i32 - 12,
            y: at[1].round() as i32 - 12,
            width: 24,
            height: 24,
        },
        window: None,
        button: None,
        pointer: at,
    };
    PARTICLES.with(|particles| particles.borrow_mut().happened.push(happened));
}

/// Notes the notifications that arrived and the lock that lifted since the
/// last composition.
fn notice_arrivals(particles: &mut Particles, state: &DesktopState) {
    let popups = notification_popup_layouts(state);
    let keys = popups
        .iter()
        .map(|popup| popup.key.clone())
        .collect::<BTreeSet<_>>();
    if let Some(known) = &particles.known_popups {
        for popup in popups.iter().filter(|popup| !known.contains(&popup.key)) {
            particles.happened.push(Happened {
                event: Event::Notification,
                subject: popup.card.panel,
                window: None,
                button: None,
                pointer: pointer_of(state),
            });
        }
    }
    particles.known_popups = Some(keys);
    let locked = generation_state(state).locked();
    if particles.was_locked == Some(true) && !locked {
        let pointer = pointer_of(state);
        let display = shell_outputs(state)
            .iter()
            .map(|output| output.rectangle)
            .find(|rectangle| {
                rectangle.contains(Point {
                    x: f64::from(pointer[0]),
                    y: f64::from(pointer[1]),
                })
            })
            .or_else(|| state.outputs.first().copied());
        if let Some(display) = display {
            particles.happened.push(Happened {
                event: Event::Unlock,
                subject: display,
                window: None,
                button: None,
                pointer,
            });
        }
    }
    particles.was_locked = Some(locked);
}

/// Declares every emitter in flight in `state`'s GPU scene, after the
/// composition has handed the broker the windows' presentations, starting
/// the ones the events since the last composition call for, withdrawing
/// those whose particles have all died, and asking to be woken when the next
/// of them ends.
pub(super) fn declare(state: &mut DesktopState, suppress_theme: bool, suppress_sparks: bool) {
    let now = shell_motion::motion_now();
    let (declared, custom_sprites) = PARTICLES.with(|particles| {
        let particles = &mut *particles.borrow_mut();
        notice_arrivals(particles, state);
        if !allowed() {
            particles.happened.clear();
            particles.thrown.clear();
            particles.flying.clear();
            return (Vec::new(), Vec::new());
        }
        let ends = |emitter: &ParticleEmitter| {
            now + u64::from(emitter.delay_micros)
                + u64::from(emitter.emit_micros)
                + u64::from(emitter.life_micros[1])
                + WITHDRAW_GRACE_MICROS
        };
        if suppress_sparks {
            particles.thrown.clear();
            particles.flying.retain(|flying| !flying.thrown);
        } else {
            for emitter in std::mem::take(&mut particles.thrown) {
                let ends = ends(&emitter);
                particles.flying.push(Flying {
                    emitter,
                    custom_sprite: None,
                    ends,
                    thrown: true,
                });
            }
        }
        if suppress_theme {
            particles.happened.clear();
            particles.flying.retain(|flying| flying.thrown);
        } else {
            for happened in std::mem::take(&mut particles.happened) {
                let emitters = theme::with(|theme| {
                    theme
                        .particles
                        .at(happened.event)
                        .iter()
                        .filter_map(|emitter| {
                            broker_emitter(particles, state, &happened, emitter, theme)
                        })
                        .collect::<Vec<_>>()
                });
                for (emitter, custom_sprite) in emitters {
                    let ends = ends(&emitter);
                    particles.flying.push(Flying {
                        emitter,
                        custom_sprite,
                        ends,
                        thrown: false,
                    });
                }
            }
        }
        particles.flying.retain(|flying| flying.ends > now);
        // The newest win the scene's budget: the oldest give their place up.
        let mut alive = 0_u32;
        let mut kept = 0;
        let mut kept_sprites: BTreeMap<u64, CustomParticleSprite> = BTreeMap::new();
        for flying in particles.flying.iter().rev() {
            let capacity = flying.emitter.capacity();
            if kept == MAX_PARTICLE_EMITTERS || alive + capacity > MAX_SCENE_PARTICLES {
                break;
            }
            if let Some(sprite) = &flying.custom_sprite {
                if !kept_sprites.contains_key(&sprite.id)
                    && kept_sprites.len() >= MAX_CUSTOM_PARTICLE_SPRITES
                {
                    break;
                }
                kept_sprites
                    .entry(sprite.id)
                    .or_insert_with(|| sprite.clone());
            }
            alive += capacity;
            kept += 1;
        }
        let dropped = particles.flying.len() - kept;
        particles.flying.drain(..dropped);
        (
            particles
                .flying
                .iter()
                .map(|flying| (flying.emitter.clone(), flying.ends))
                .collect::<Vec<_>>(),
            kept_sprites.into_values().collect::<Vec<_>>(),
        )
    });
    if let Some(soonest) = declared.iter().map(|(_, ends)| *ends).min() {
        request_wake(state, soonest.saturating_sub(now));
    }
    state.appearance.gpu_scene.particles =
        declared.into_iter().map(|(emitter, _)| emitter).collect();
    state.appearance.gpu_scene.custom_particle_sprites = custom_sprites;
}

/// Pre-warms every custom particle sprite declared by the currently adopted theme into the
/// desktop's content-hashed sprite cache so the first particle event's `declare()` never pays
/// cold rasterization on the answer path.
pub(super) fn warm_theme_sprites() {
    PARTICLES.with(|particles| {
        let particles = &mut *particles.borrow_mut();
        theme::with(|theme| {
            for sprite in theme.particles.sprites.values() {
                let _ = rasterize_cached(particles, sprite);
            }
        });
    });
}

#[cfg(test)]
pub(super) fn has_cached_custom_sprite_for_tests(hash: u64) -> bool {
    PARTICLES.with(|particles| particles.borrow().sprite_cache.contains_key(&hash))
}

fn rasterize_cached(
    particles: &mut Particles,
    sprite: &CustomSprite,
) -> Option<CustomParticleSprite> {
    let hash = sprite.content_hash();
    if let Some(cached) = particles.sprite_cache.get(&hash) {
        return Some(cached.clone());
    }
    let raster = sprite.rasterize_shared().ok()?;
    let built = CustomParticleSprite {
        id: raster.id,
        width: raster.width,
        height: raster.height,
        tumble_shade: raster.tumble_shade,
        rgba: Arc::from(raster.rgba.as_slice()),
    };
    built.validate().ok()?;
    if particles.sprite_cache.len() >= MAX_CACHED_CUSTOM_SPRITES {
        particles.sprite_cache.clear();
    }
    particles.sprite_cache.insert(hash, built.clone());
    Some(built)
}

fn sprite_of(sprite: Sprite) -> Option<ParticleSprite> {
    Some(match sprite {
        Sprite::Dot => ParticleSprite::Dot,
        Sprite::Spark => ParticleSprite::Spark,
        Sprite::Pixel => ParticleSprite::Pixel,
        Sprite::Scrap => ParticleSprite::Scrap,
        Sprite::Ash => ParticleSprite::Ash,
        Sprite::Ember => ParticleSprite::Ember,
        Sprite::Star => ParticleSprite::Star,
        Sprite::Bubble => ParticleSprite::Bubble,
        Sprite::Confetti => ParticleSprite::Confetti,
        Sprite::Ring => ParticleSprite::Ring,
        Sprite::Unknown => return None,
    })
}

const UNIT: f32 = SCENE_UNITS_PER_PIXEL as f32;

fn scene_point(point: [f32; 2]) -> [i32; 2] {
    point.map(|value| (value * UNIT).round() as i32)
}

fn on(subject: Rect, at: [f32; 2]) -> [f32; 2] {
    [
        subject.x as f32 + subject.width as f32 * at[0],
        subject.y as f32 + subject.height as f32 * at[1],
    ]
}

fn window_track(state: &DesktopState, window: u64) -> Option<([i32; 2], PresentationTrack)> {
    state
        .appearance
        .gpu_scene
        .windows
        .iter()
        .find(|transform| transform.window == window)
        .and_then(|transform| Some((transform.pivot, transform.track.clone()?)))
}

fn reveal_of(theme: &theme::Theme, event: Event) -> Option<Reveal> {
    match event {
        Event::WindowOpen => theme.motion.window_open,
        Event::WindowClose => theme.motion.window_close,
        _ => None,
    }
}

/// Returns `(line, runs_down)` in logical pixels for an effect's `front` at `progress`, or the
/// bottom edge when the effect has none. A ring without a window to spread over rises like a line.
fn front_line(frame: Rect, front: Option<EffectFront>, progress: f32) -> ([[f32; 2]; 2], bool) {
    let (left, top) = (frame.x as f32, frame.y as f32);
    let (right, bottom) = (frame.right() as f32, frame.bottom() as f32);
    let across = |y: f32| ([[left, y], [right, y]], false);
    let down = |x: f32| ([[x, top], [x, bottom]], true);
    let Some(front) = front else {
        return across(bottom);
    };
    let share = front.share(progress);
    match front {
        EffectFront::Line {
            axis: FrontAxis::Down,
            ..
        } => across(top + frame.height as f32 * share),
        EffectFront::Line {
            axis: FrontAxis::Across,
            ..
        } => down(left + frame.width as f32 * share),
        EffectFront::Ring { .. } => across(bottom - frame.height as f32 * share),
    }
}

/// What an effect spreading as a ring bears its particles along: a chord of the ring where it
/// ends, drawn together round the point `lit` it spreads from and opened out as far as the ring
/// has come. The chord's ends stand on the two sides farthest from there, so it never leaves the
/// window.
fn ring_spawn(
    frame: Rect,
    front: EffectFront,
    lit: [f32; 2],
    track: &PresentationTrack,
) -> (ParticleSpawn, Option<ParticleCarrier>) {
    let size = [frame.width as f32, frame.height as f32];
    let far = lit.map(|share| if share > 0.5 { 0.0 } else { 1.0 });
    let toward = |axis: usize| far[axis] + (lit[axis] - far[axis]) * 0.6;
    let at =
        |x: f32, y: f32| scene_point([frame.x as f32 + x * size[0], frame.y as f32 + y * size[1]]);
    let samples = track
        .samples
        .iter()
        .map(|sample| {
            let come = front.share(f32::from(sample.progress) / 1000.0);
            let scale = (come * 1000.0).round().max(1.0) as u32;
            PresentationSample {
                opacity: 1000,
                scale: [scale; 2],
                translation: sample.translation,
                progress: 0,
            }
        })
        .collect();
    (
        ParticleSpawn::Line {
            from: at(toward(0), far[1]),
            to: at(far[0], toward(1)),
        },
        Some(ParticleCarrier {
            pivot: at(lit[0], lit[1]),
            track: PresentationTrack {
                id: 0,
                step_micros: track.step_micros,
                samples,
            },
            rides: false,
        }),
    )
}

/// Builds a spawn and presentation track riding `event`'s effect front across each sample of the
/// window's track.
fn front_spawn(
    state: &DesktopState,
    happened: &Happened,
    reveal: Option<Reveal>,
) -> (ParticleSpawn, Option<ParticleCarrier>) {
    let line = |ends: [[f32; 2]; 2]| ParticleSpawn::Line {
        from: scene_point(ends[0]),
        to: scene_point(ends[1]),
    };
    let window = state
        .windows
        .iter()
        .find(|window| Some(window.id) == happened.window);
    let lit = lit_at(window, happened.subject).map(|share| share.clamp(0.0, 1.0));
    let front = reveal.and_then(|reveal| reveal.front());
    let ridden = happened
        .window
        .and_then(|window| window_track(state, window))
        .filter(|(_, track)| {
            reveal.is_some_and(|reveal| reveal.has_effect()) && !track.samples.is_empty()
        });
    let Some((pivot, track)) = ridden else {
        let progress = if happened.event == Event::WindowClose {
            1.0
        } else {
            0.0
        };
        return (line(front_line(happened.subject, front, progress).0), None);
    };
    if let Some(ring @ EffectFront::Ring { .. }) = front {
        return ring_spawn(happened.subject, ring, lit, &track);
    }
    let place = |sample: &PresentationSample| {
        front_line(happened.subject, front, f32::from(sample.progress) / 1000.0)
    };
    let (first, runs_down) = place(&track.samples[0]);
    let axis = usize::from(!runs_down);
    let samples = track
        .samples
        .iter()
        .map(|sample| {
            let (ends, _) = place(sample);
            let mut translation = sample.translation;
            translation[axis] += ((ends[0][axis] - first[0][axis]) * UNIT).round() as i32;
            PresentationSample {
                opacity: 1000,
                scale: [1000, 1000],
                translation,
                progress: 0,
            }
        })
        .collect();
    (
        line(first),
        Some(ParticleCarrier {
            pivot,
            track: PresentationTrack {
                id: 0,
                step_micros: track.step_micros,
                samples,
            },
            rides: false,
        }),
    )
}

fn fresh(particles: &mut Particles) -> (u64, u64) {
    particles.next_id = particles.next_id.wrapping_add(1).max(1);
    particles.next_seed = particles.next_seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    // The identity's high half is this generation's process, which keeps it
    // apart from a predecessor's; the pattern draws only on how many came
    // before, so the same session scatters the same particles every time.
    let count = particles.next_id & u64::from(u32::MAX);
    (particles.next_id, particles.next_seed ^ count)
}

/// The broker emitter `emitter` of the theme stands for over what
/// `happened` happened to: nothing for a sprite this build does not draw.
fn broker_emitter(
    particles: &mut Particles,
    state: &DesktopState,
    happened: &Happened,
    emitter: &Emitter,
    theme: &theme::Theme,
) -> Option<(ParticleEmitter, Option<CustomParticleSprite>)> {
    let (sprite, custom_sprite) = if let Some(key) = emitter.custom_sprite.as_deref() {
        let spec = theme.particles.sprite(key)?;
        let raster = rasterize_cached(particles, spec)?;
        (ParticleSprite::Dot, Some(raster))
    } else {
        (sprite_of(emitter.sprite)?, None)
    };
    let subject = happened.subject;
    let corners = |ends: [[f32; 2]; 2]| {
        let [a, b] = ends.map(|end| on(subject, end));
        let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
        SceneRect {
            x: (x * UNIT).round() as i32,
            y: (y * UNIT).round() as i32,
            width: ((a[0] - b[0]).abs() * UNIT).round() as i32,
            height: ((a[1] - b[1]).abs() * UNIT).round() as i32,
        }
    };
    let (spawn, mut carrier) = match &emitter.from {
        Birthplace::Point(at) => (
            ParticleSpawn::Point {
                at: scene_point(on(subject, *at)),
            },
            None,
        ),
        Birthplace::Line([from, to]) => (
            ParticleSpawn::Line {
                from: scene_point(on(subject, *from)),
                to: scene_point(on(subject, *to)),
            },
            None,
        ),
        Birthplace::Edges(edges) => (
            ParticleSpawn::Edges {
                rectangle: SceneRect::from_logical(subject),
                edges: edges.iter().fold(0, |mask, edge| {
                    mask | match edge {
                        Edge::Top => EDGE_TOP,
                        Edge::Right => EDGE_RIGHT,
                        Edge::Bottom => EDGE_BOTTOM,
                        Edge::Left => EDGE_LEFT,
                    }
                }),
            },
            None,
        ),
        Birthplace::Area(ends) => (
            ParticleSpawn::Area {
                rectangle: corners(*ends),
            },
            None,
        ),
        Birthplace::Whole => (
            ParticleSpawn::Area {
                rectangle: SceneRect::from_logical(subject),
            },
            None,
        ),
        Birthplace::Front => front_spawn(state, happened, reveal_of(theme, happened.event)),
        // Born at the window's button on the bar; an event with no button
        // there sends nothing flying.
        Birthplace::Button => (
            ParticleSpawn::Point {
                at: scene_point(happened.button?),
            },
            None,
        ),
    };
    if carrier.is_none() && emitter.rides != Riding::Still && emitter.from != Birthplace::Button {
        carrier = happened
            .window
            .and_then(|window| window_track(state, window))
            .map(|(pivot, track)| ParticleCarrier {
                pivot,
                track: PresentationTrack { id: 0, ..track },
                rides: emitter.rides == Riding::Carried,
            });
    }
    let target = emitter
        .toward
        .and_then(|toward| match toward {
            Toward::Button => happened.button,
            Toward::Middle => Some(centre_of(subject)),
            Toward::Pointer => Some(happened.pointer),
        })
        .map(|at| ParticleTarget {
            at: scene_point(at),
            pull: (emitter.pull * 1000.0).round() as u16,
        });
    let (id, seed) = fresh(particles);
    let thousandths = |value: f32| (value * 1000.0).round();
    let scene = |value: f32| (value * UNIT).round();
    let built = ParticleEmitter {
        id,
        seed,
        layer: match emitter.layer {
            Layer::Windows => ParticleLayer::Windows,
            Layer::Desktop => ParticleLayer::Desktop,
            Layer::Front => ParticleLayer::Front,
        },
        sprite,
        custom_sprite: custom_sprite.as_ref().map(|s| s.id),
        spawn,
        carrier,
        delay_micros: emitter.delay_ms * 1000,
        burst: emitter.burst,
        interval_micros: emitter.every_ms * 1000,
        emit_micros: if emitter.every_ms == 0 {
            0
        } else {
            emitter.for_ms * 1000
        },
        looping: false,
        life_micros: emitter.life_ms.map(|ms| ms * 1000),
        speed: emitter.speed.map(|speed| scene(speed) as u32),
        direction: thousandths(emitter.direction) as i32,
        spread: thousandths(emitter.spread) as u32,
        outward: emitter.outward,
        gravity: emitter.gravity.map(|value| scene(value) as i32),
        drag: thousandths(emitter.drag) as u32,
        turbulence: scene(emitter.wander) as u32,
        turbulence_millihertz: thousandths(emitter.wander_hz) as u32,
        target,
        size: emitter.size.map(|size| scene(size) as u32),
        size_spread: thousandths(emitter.size_spread) as u16,
        stretch_ms: emitter.stretch_ms,
        spin: emitter.spin.map(|spin| thousandths(spin) as i32),
        align: emitter.align,
        flutter_millihertz: thousandths(emitter.flutter_hz) as u32,
        colours: emitter
            .colours
            .iter()
            .map(|colour| colour.to_rgba())
            .collect(),
        colouring: if emitter.pick {
            ParticleColouring::Picked
        } else {
            ParticleColouring::OverLife
        },
        fade: emitter.fade.map(|share| thousandths(share) as u16),
        glow: thousandths(emitter.glow) as u16,
        built_in: false,
    };
    // A theme is validated as it is read; an emitter the broker would still
    // refuse — laid over a subject past the desktop's grid — draws nothing
    // rather than costing the whole answer.
    built.validate().ok()?;
    Some((built, custom_sprite))
}

/// Every broker emitter the chosen theme's `event` emitters stand for over
/// `subject`, beside how many emitters the theme names for it: a test holds
/// the two equal, so no emitter a theme ships is ever quietly dropped.
#[cfg(test)]
pub(super) fn emitters_for_tests(
    state: &DesktopState,
    event: Event,
    subject: Rect,
) -> (usize, Vec<ParticleEmitter>) {
    let (named, built) = emitters_with_sprites_for_tests(state, event, subject);
    (named, built.into_iter().map(|(e, _)| e).collect())
}

#[cfg(test)]
fn emitters_with_sprites_for_tests(
    state: &DesktopState,
    event: Event,
    subject: Rect,
) -> (usize, Vec<(ParticleEmitter, Option<CustomParticleSprite>)>) {
    PARTICLES.with(|particles| {
        let particles = &mut *particles.borrow_mut();
        let happened = Happened {
            event,
            subject,
            window: None,
            button: Some(centre_of(subject)),
            pointer: centre_of(subject),
        };
        theme::with(|theme| {
            let named = theme.particles.at(event);
            (
                named.len(),
                named
                    .iter()
                    .filter_map(|emitter| {
                        broker_emitter(particles, state, &happened, emitter, theme)
                    })
                    .collect(),
            )
        })
    })
}

/// Launches and loops every theme event's emitters at peak alive count for full-load frame
/// measurements; returns false if the theme has none.
#[cfg(test)]
pub(super) fn sustain_every_event_for_tests(state: &DesktopState, subject: Rect) -> bool {
    let mut sustained = Vec::new();
    for event in Event::ALL {
        let (_, built) = emitters_with_sprites_for_tests(state, event, subject);
        sustained.extend(
            built
                .into_iter()
                .filter_map(|(mut emitter, custom_sprite)| {
                    let capacity = emitter.capacity().max(1);
                    let longest = emitter.life_micros[1];
                    emitter.burst = 0;
                    emitter.delay_micros = 0;
                    emitter.looping = true;
                    emitter.carrier = None;
                    emitter.interval_micros = (longest / capacity).max(1_000);
                    emitter.validate().ok()?;
                    Some((emitter, custom_sprite))
                }),
        );
    }
    PARTICLES.with(|particles| {
        let particles = &mut *particles.borrow_mut();
        particles.flying.extend(
            sustained
                .into_iter()
                .map(|(emitter, custom_sprite)| Flying {
                    emitter,
                    custom_sprite,
                    ends: u64::MAX,
                    thrown: false,
                }),
        );
        !particles.flying.is_empty()
    })
}

#[cfg(test)]
pub(super) fn forget_for_tests() {
    PARTICLES.with(|particles| {
        let particles = &mut *particles.borrow_mut();
        particles.happened.clear();
        particles.thrown.clear();
        particles.flying.clear();
        particles.sprite_cache.clear();
    });
}

#[cfg(test)]
mod seed_tests {
    use super::*;

    /// Two generations, each its own process, scatter their particles alike:
    /// the seeds follow the count of emitters, never the process the
    /// identities name, so a recording made twice shows the same stars.
    #[test]
    fn particle_seeds_do_not_follow_the_generation_s_process() {
        let mut one = Particles {
            next_id: (1_234_u64 << 32) | 0xC000_0000,
            ..Particles::default()
        };
        let mut other = Particles {
            next_id: (98_765_u64 << 32) | 0xC000_0000,
            ..Particles::default()
        };
        for _ in 0..3 {
            let (one_id, one_seed) = fresh(&mut one);
            let (other_id, other_seed) = fresh(&mut other);
            assert_ne!(one_id, other_id, "identities stay apart");
            assert_eq!(one_seed, other_seed);
        }
    }
}
