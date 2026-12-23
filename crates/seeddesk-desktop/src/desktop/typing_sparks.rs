//! Throws broker-simulated particles (particles::throw) on caret-moving keystrokes without reading
//! or logging which key was pressed; silent prompts throw/count nothing.
//! Suppressed in password/PIN/hidden fields, all X11 windows, private-input windows,
//! lock/credential prompts, Reduce motion, high contrast, Screen effects off, and screen
//! captures/shares; motion-clock state resets per generation.

use super::*;
use seeddesk_core::desktop_protocol::{
    ParticleColouring, ParticleEmitter, ParticleLayer, ParticleSpawn, ParticleSprite,
    TargetGeometry,
};
use seeddesk_ui::appearance::motion::frame_micros;
use seeddesk_ui::appearance::skin::{Area, Corner, Corners, Fill, Painter, Shaped};
use seeddesk_ui::appearance::theme::Color as ThemeColor;
use std::collections::VecDeque;

/// How long a keystroke waits for the program to move its caret before it is
/// forgotten.
const CARET_WAIT_MICROS: u64 = 120_000;
const HEAT_WINDOW_MICROS: u64 = 1_000_000;
/// The most keystrokes the heat remembers, which also caps how hot it gets.
const HEAT_KEYS: usize = 16;
/// Keystrokes a second at which the sparks start getting hotter, and at
/// which they are as hot as they get.
const COOL_RATE: f32 = 2.0;
const HOT_RATE: f32 = 12.0;
/// How long a pause in typing the counter stands before it starts fading,
/// and how long it then takes to fade. A streak ends when it has faded.
const COUNTER_HOLD_MICROS: u64 = 900_000;
const COUNTER_FADE_MICROS: u64 = 500_000;
const COUNTER_FROM: u32 = 2;

#[derive(Clone, Copy, Debug)]
struct Waiting {
    /// When it was taken in, on the motion clock.
    since: u64,
    caret: Rect,
    /// How many keystrokes wait together, when the next came before the
    /// caret moved.
    keys: u16,
}

#[derive(Default)]
struct Sparks {
    /// Keystrokes typed since the last composition took them in.
    typed: u16,
    /// The caret the newest of those was typed at.
    typed_at: Option<Rect>,
    waiting: Option<Waiting>,
    /// When the recent keystrokes that moved the caret were confirmed, newest
    /// last.
    recent: VecDeque<u64>,
    streak: u32,
    last_key: Option<u64>,
    anchor: Option<Rect>,
}

thread_local! {
    static SPARKS: RefCell<Sparks> = RefCell::new(Sparks::default());
}

pub(super) fn forget_typing_sparks() {
    SPARKS.with(|sparks| *sparks.borrow_mut() = Sparks::default());
}

#[cfg(test)]
pub(super) fn typing_streak() -> u32 {
    SPARKS.with(|sparks| sparks.borrow().streak)
}

fn throwing(state: &DesktopState) -> bool {
    seeddesk_ui::appearance::typing_sparks().sparks()
        && particles::particles_allowed()
        && !super::exclusive_or_auth(state)
}

/// Whether the desktop needs the broker to observe the focused window's
/// caret for the sparks.
pub(super) fn typing_sparks_observe_caret(state: &DesktopState) -> bool {
    throwing(state) && state.focused_window.is_some()
}

/// The focused window's caret, when the broker sees one there that may have
/// sparks: on a display, in a field that takes no secret, and while the
/// desktop is not animating the window itself.
fn caret(state: &DesktopState) -> Option<Rect> {
    let geometry = &state.target_geometry;
    let window = geometry.window?;
    if geometry.focused_caret_sensitive
        || state.focused_window != Some(window)
        || window_moving(state, window)
    {
        return None;
    }
    match geometry.caret {
        TargetGeometry::Rectangle { rectangle } => Some(rectangle),
        TargetGeometry::Unavailable | TargetGeometry::Offscreen => None,
    }
}

/// Whether typing throws no sparks and counts nothing now: into a private
/// focused field or window, or on an exclusive plane or credential prompt.
pub(super) fn typing_sparks_paused(state: &DesktopState) -> bool {
    state.target_geometry.focused_caret_sensitive || super::exclusive_or_auth(state)
}

/// Whether anything is waiting to fly or the counter is standing, so the
/// next answer has to be composed.
pub(super) fn typing_sparks_active() -> bool {
    SPARKS.with(|sparks| {
        let sparks = sparks.borrow();
        sparks.typed > 0
            || sparks.waiting.is_some()
            || (sparks.last_key.is_some() && seeddesk_ui::appearance::typing_sparks().counts())
    })
}

pub(super) fn note_typed_key(
    state: &DesktopState,
    key: &KeyPress,
    source: &KeyInputSource,
    consumed: bool,
) {
    if consumed || !throwing(state) || typing_sparks_paused(state) {
        return;
    }
    if !matches!(
        typing_keystroke(key, source),
        Some(
            seeddesk_ui::appearance::theme::sounds::Keystroke::Ordinary
                | seeddesk_ui::appearance::theme::sounds::Keystroke::Space
                | seeddesk_ui::appearance::theme::sounds::Keystroke::Enter
        )
    ) {
        return;
    }
    let Some(at) = caret(state) else {
        return;
    };
    SPARKS.with(|sparks| {
        let sparks = &mut *sparks.borrow_mut();
        sparks.typed = sparks.typed.saturating_add(1);
        sparks.typed_at = Some(at);
    });
}

/// Settles waiting keystrokes, forgets timed-out waits, ingests newly typed keys, and schedules
/// wakes for the current composition.
/// Must run at composition start before particles are declared so thrown emitters and the counter
/// apply to this answer.
pub(super) fn settle_typing_sparks(state: &mut DesktopState) {
    let now = motion_now();
    if !throwing(state) || typing_sparks_paused(state) {
        forget_typing_sparks();
        return;
    }
    let current = caret(state);
    let throw = SPARKS.with(|sparks| {
        let sparks = &mut *sparks.borrow_mut();
        if sparks.last_key.is_some_and(|last| {
            now.saturating_sub(last) >= COUNTER_HOLD_MICROS + COUNTER_FADE_MICROS
        }) {
            sparks.streak = 0;
            sparks.last_key = None;
            sparks.anchor = None;
        }
        while sparks
            .recent
            .front()
            .is_some_and(|key| now.saturating_sub(*key) > HEAT_WINDOW_MICROS)
        {
            sparks.recent.pop_front();
        }
        let mut throw = None;
        if let Some(waiting) = sparks.waiting {
            if let Some(from) = current.filter(|caret| *caret != waiting.caret) {
                sparks.waiting = None;
                for _ in 0..waiting.keys {
                    if sparks.recent.len() == HEAT_KEYS {
                        sparks.recent.pop_front();
                    }
                    sparks.recent.push_back(now);
                }
                sparks.streak = sparks.streak.saturating_add(u32::from(waiting.keys));
                sparks.last_key = Some(now);
                sparks.anchor = Some(from);
                throw = Some((from, heat(sparks.recent.len()), waiting.keys));
            } else if now.saturating_sub(waiting.since) >= CARET_WAIT_MICROS {
                // It moved nothing: shown nowhere, counted nowhere.
                sparks.waiting = None;
            }
        }
        let typed = std::mem::take(&mut sparks.typed);
        if let (true, Some(at)) = (typed > 0, sparks.typed_at.take()) {
            // A keystroke typed before the caret moved for the last waits
            // with it without renewing `since`, so an unmoved wait still ends
            // on time.
            sparks.waiting = Some(match sparks.waiting {
                Some(waiting) => Waiting {
                    keys: waiting.keys.saturating_add(typed),
                    ..waiting
                },
                None => Waiting {
                    since: now,
                    caret: at,
                    keys: typed,
                },
            });
        }
        throw
    });
    if let Some((from, heat, keys)) = throw {
        particles::throw(|id, seed| spark_emitter(id, seed, from, heat, keys));
    }
    let wake = SPARKS.with(|sparks| {
        let sparks = sparks.borrow();
        let waiting = sparks
            .waiting
            .map(|waiting| CARET_WAIT_MICROS.saturating_sub(now.saturating_sub(waiting.since)));
        // The counter is woken to start fading and once it has faded; while
        // it fades, each composition asks for the next refresh itself.
        let counter = sparks
            .last_key
            .filter(|_| seeddesk_ui::appearance::typing_sparks().counts())
            .map(|last| {
                let paused = now.saturating_sub(last);
                if paused < COUNTER_HOLD_MICROS {
                    COUNTER_HOLD_MICROS - paused
                } else {
                    (COUNTER_HOLD_MICROS + COUNTER_FADE_MICROS).saturating_sub(paused)
                }
            });
        waiting.into_iter().chain(counter).min()
    });
    if let Some(micros) = wake {
        request_wake(state, micros.max(1));
    }
}

fn heat(keys: usize) -> f32 {
    ((keys as f32 - COOL_RATE) / (HOT_RATE - COOL_RATE)).clamp(0.0, 1.0)
}

fn mix(from: f32, to: f32, along: f32) -> f32 {
    from + (to - from) * along
}

fn mix_colour(cool: [u8; 4], hot: [u8; 4], heat: f32) -> [u8; 4] {
    std::array::from_fn(|channel| {
        mix(f32::from(cool[channel]), f32::from(hot[channel]), heat)
            .round()
            .clamp(0.0, 255.0) as u8
    })
}

/// Straight RGBA fire gradient stops (last stop faded out) shared by typing sparks and
/// super::cursor_fun's fast-pointer comet tail.
pub(super) const SPARK_FIRE_COOL: [[u8; 4]; 3] = [
    [255, 214, 140, 255], // theme-ratchet: content
    [255, 132, 40, 230],  // theme-ratchet: content
    [196, 48, 12, 0],     // theme-ratchet: content
];
pub(super) const SPARK_FIRE_HOT: [[u8; 4]; 3] = [
    [255, 255, 236, 255], // theme-ratchet: content
    [255, 214, 96, 245],  // theme-ratchet: content
    [255, 120, 30, 0],    // theme-ratchet: content
];

fn spark_emitter(id: u64, seed: u64, from: Rect, heat: f32, keys: u16) -> ParticleEmitter {
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    let scene = |pixels: f32| (pixels * unit).round() as i32;
    let x = from.x as f32 + from.width as f32 / 2.0;
    let top = from.y as f32 + from.height as f32 * 0.2;
    let bottom = from.y as f32 + from.height as f32 * 0.8;
    let extra = keys.saturating_sub(1).min(4);
    let burst = (3.0 + 7.0 * heat).round() as u16 + extra;
    let slowest = mix(70.0, 120.0, heat);
    let fastest = mix(170.0, 340.0, heat);
    ParticleEmitter {
        id,
        seed,
        layer: ParticleLayer::Windows,
        sprite: ParticleSprite::Spark,
        custom_sprite: None,
        spawn: ParticleSpawn::Line {
            from: [scene(x), scene(top)],
            to: [scene(x), scene(bottom)],
        },
        carrier: None,
        delay_micros: 0,
        burst,
        interval_micros: 0,
        emit_micros: 0,
        looping: false,
        life_micros: [
            mix(200_000.0, 260_000.0, heat) as u32,
            mix(360_000.0, 560_000.0, heat) as u32,
        ],
        speed: [scene(slowest) as u32, scene(fastest) as u32],
        direction: -90_000,
        spread: 150_000,
        outward: false,
        gravity: [0, scene(900.0)],
        drag: 1_200,
        turbulence: 0,
        turbulence_millihertz: 0,
        target: None,
        size: [scene(mix(2.0, 3.0, heat)) as u32, scene(1.0) as u32],
        size_spread: 300,
        stretch_ms: mix(14.0, 26.0, heat).round() as u16,
        spin: [0, 0],
        align: true,
        flutter_millihertz: 0,
        // A spark's own fire, whatever the theme: from its birth to its end.
        colours: SPARK_FIRE_COOL
            .iter()
            .zip(&SPARK_FIRE_HOT)
            .map(|(cool, hot)| mix_colour(*cool, *hot, heat))
            .collect(),
        colouring: ParticleColouring::OverLife,
        fade: [0, 250],
        glow: mix(400.0, 850.0, heat).round() as u16,
        built_in: true,
    }
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

pub(super) fn push_typing_combo(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    avoid: &[Rect],
) {
    if !throwing(state)
        || typing_sparks_paused(state)
        || !seeddesk_ui::appearance::typing_sparks().counts()
    {
        return;
    }
    let now = motion_now();
    let Some((streak, last, anchor)) = SPARKS.with(|sparks| {
        let sparks = sparks.borrow();
        Some((sparks.streak, sparks.last_key?, sparks.anchor?))
    }) else {
        return;
    };
    if streak < COUNTER_FROM {
        return;
    }
    let paused = now.saturating_sub(last);
    let opacity = if paused <= COUNTER_HOLD_MICROS {
        1.0
    } else {
        1.0 - (paused - COUNTER_HOLD_MICROS) as f32 / COUNTER_FADE_MICROS as f32
    };
    if opacity <= 0.0 {
        return;
    }
    if paused > COUNTER_HOLD_MICROS {
        redraw_motion_in(frame_micros());
    }
    let text = format!("×{streak}");
    let font = heading_font();
    let width = text_width(font, &text);
    let height = font.line_height;
    let pad = 6;
    let plate_width = width + 2 * pad;
    let centre = Point {
        x: f64::from(anchor.x),
        y: f64::from(anchor.y),
    };
    let Some(output) = state
        .outputs
        .iter()
        .copied()
        .find(|output| output.contains(centre))
    else {
        return;
    };
    let x = (anchor.x + anchor.width + 8)
        .min(output.x + output.width - plate_width)
        .max(output.x);
    let above = (anchor.y - height - 4).max(output.y);
    let below = (anchor.y + anchor.height + 4)
        .min(output.y + output.height - height)
        .max(output.y);
    let clear = |y| {
        let plate = Rect {
            x,
            y,
            width: plate_width,
            height,
        };
        !avoid
            .iter()
            .any(|protected| rects_overlap(plate, *protected))
    };
    let y = if clear(above) {
        above
    } else if clear(below) {
        below
    } else {
        return;
    };
    let grid = OutputGrid::under(state, centre);
    let fade = |rgba: [u8; 4]| {
        let mut rgba = rgba;
        rgba[3] = (f32::from(rgba[3]) * opacity).round() as u8;
        rgba
    };
    let heat = SPARKS.with(|sparks| heat(sparks.borrow().recent.len()));
    // The sparks' fire on a soot-dark plate, whatever the theme.
    let ink = mix_colour([255, 170, 70, 255], [255, 246, 200, 255], heat); // theme-ratchet: content
    let [red, green, blue, alpha] = fade([24, 14, 8, 190]); // theme-ratchet: content
    ScenePainter::solids(elements, grid)
        .clipped_to(&state.outputs)
        .shaped(&Shaped {
            area: Area::new(x, y, plate_width, height),
            corners: Corners::all(Corner::Round(height as f32 / 2.0)),
            fill: Fill::Solid(ThemeColor::rgba(red, green, blue, alpha)),
            edge: None,
            glow: None,
        });
    push_text(elements, grid, font, &text, x + pad, y, fade(ink));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heat_grows_with_the_typing_rate_and_stays_in_range() {
        assert_eq!(heat(0), 0.0);
        assert_eq!(heat(2), 0.0);
        assert!(heat(6) > 0.0 && heat(6) < 1.0);
        assert_eq!(heat(HEAT_KEYS), 1.0);
    }

    #[test]
    fn hotter_sparks_are_more_faster_and_brighter_and_the_broker_takes_them() {
        let caret = Rect {
            x: 100,
            y: 200,
            width: 2,
            height: 20,
        };
        let cool = spark_emitter(1, 1, caret, 0.0, 1);
        let hot = spark_emitter(2, 2, caret, 1.0, 1);
        cool.validate().unwrap();
        hot.validate().unwrap();
        assert!(hot.burst > cool.burst);
        assert!(hot.speed[1] > cool.speed[1]);
        assert!(hot.colours[0][2] > cool.colours[0][2], "white-hot");
        let waited = spark_emitter(3, 3, caret, 0.0, 3);
        assert_eq!(waited.burst, cool.burst + 2);
        assert!(spark_emitter(4, 4, caret, 1.0, u16::MAX).validate().is_ok());
    }
}
