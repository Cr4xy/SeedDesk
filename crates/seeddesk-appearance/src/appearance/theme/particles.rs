//! Units: logical px, ms, degrees clockwise from right, places as shares of subject width/height
//! from top-left; desktop emits up to [`MAX_EMITTERS_PER_EVENT`] broker emitters per event and
//! broker draws until particles die.
//! Optional field (unknown events/sprites draw nothing); disabled by Screen effects, high contrast,
//! or Reduce motion, so particles never carry meaning.

use super::Color;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_EMITTERS_PER_EVENT: usize = 4;
pub const MAX_ALIVE: u32 = 160;
pub const MAX_LIFE_MS: u32 = 8_000;
pub const MAX_DELAY_MS: u32 = 4_000;
pub const MAX_EMIT_MS: u32 = 8_000;
pub const MAX_SIZE: f32 = 160.0;
/// The fastest a particle may be born, in pixels a second.
pub const MAX_SPEED: f32 = 4_000.0;
/// The strongest gravity, in pixels a second per second.
pub const MAX_GRAVITY: f32 = 8_000.0;
/// The strongest drag: the share of its speed a particle loses each second.
pub const MAX_DRAG: f32 = 20.0;
pub const MAX_WANDER: f32 = 128.0;
pub const MAX_WANDER_HZ: f32 = 4.0;
/// Each tumble shows the face twice; 1.5 Hz caps flashes at 3/s per WCAG 2.3.1.
pub const MAX_FLUTTER_HZ: f32 = 1.5;
/// The fastest a particle spins, in degrees a second.
pub const MAX_SPIN: f32 = 1_440.0;
/// The longest a particle is drawn along its way, in milliseconds of its
/// travel.
pub const MAX_STRETCH_MS: u16 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A window, or the frame a launch stands where it will open, opening.
    WindowOpen,
    /// A window closing because the person asked it to.
    WindowClose,
    WindowMinimise,
    WindowUnminimise,
    WindowMaximise,
    WindowUnmaximise,
    Notification,
    Unlock,
    /// A program being launched: its frame going up.
    Launch,
    /// A press of the pointer's primary button on the desktop.
    Click,
}

impl Event {
    pub const ALL: [Self; 10] = [
        Self::WindowOpen,
        Self::WindowClose,
        Self::WindowMinimise,
        Self::WindowUnminimise,
        Self::WindowMaximise,
        Self::WindowUnmaximise,
        Self::Notification,
        Self::Unlock,
        Self::Launch,
        Self::Click,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::WindowOpen => "window_open",
            Self::WindowClose => "window_close",
            Self::WindowMinimise => "window_minimise",
            Self::WindowUnminimise => "window_unminimise",
            Self::WindowMaximise => "window_maximise",
            Self::WindowUnmaximise => "window_unmaximise",
            Self::Notification => "notification",
            Self::Unlock => "unlock",
            Self::Launch => "launch",
            Self::Click => "click",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sprite {
    #[default]
    Dot,
    Spark,
    Pixel,
    Scrap,
    Ash,
    Ember,
    Star,
    Bubble,
    Confetti,
    Ring,
    Prism,
    /// A sprite a newer SeedDesk draws: nothing here.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// In front of windows, behind the bar, menus and notifications.
    #[default]
    Windows,
    Desktop,
    /// In front of everything but the pointer.
    Front,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Top,
    Right,
    Bottom,
    Left,
}

/// Where on the event's subject particles are born, in shares of its width
/// and height from its top left.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Birthplace {
    Point([f32; 2]),
    Line([[f32; 2]; 2]),
    Edges(Vec<Edge>),
    /// Anywhere inside the rectangle between two corners.
    Area([[f32; 2]; 2]),
    #[default]
    Whole,
    /// Along the front of the window's effect as it moves: the line a burn
    /// has eaten up to, or a wipe has uncovered to. Without such an effect,
    /// along the edge a window opens from or closes toward: its bottom.
    Front,
}

/// What carries the birthplace while particles are born.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Riding {
    /// It stays where the subject stood when the event happened.
    #[default]
    Still,
    /// It moves with the window as its transition presents it: a particle is
    /// born wherever the window has got to.
    Window,
    /// As `Window`, and every particle goes on moving with the window too.
    Carried,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Toward {
    /// The window's button on the bar.
    Button,
    Middle,
    /// Where the pointer stood when the event happened.
    Pointer,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Emitter {
    pub sprite: Sprite,
    #[serde(default, skip_serializing_if = "is_default")]
    pub layer: Layer,
    #[serde(default, skip_serializing_if = "is_default")]
    pub from: Birthplace,
    #[serde(default, skip_serializing_if = "is_default")]
    pub rides: Riding,
    #[serde(default, skip_serializing_if = "is_default")]
    pub delay_ms: u32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub burst: u16,
    /// How often one is born after the burst, for `for_ms`; never at zero.
    #[serde(default, skip_serializing_if = "is_default")]
    pub every_ms: u32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub for_ms: u32,
    /// The shortest and longest a particle lives.
    pub life_ms: [u32; 2],
    /// The slowest and fastest a particle is born, in pixels a second.
    pub speed: [f32; 2],
    #[serde(default, skip_serializing_if = "is_default")]
    pub direction: f32,
    /// How widely around `direction` it may fly, in degrees, the whole
    /// spread.
    #[serde(default, skip_serializing_if = "is_default")]
    pub spread: f32,
    /// Whether `direction` is measured from the way out of its birthplace.
    #[serde(default, skip_serializing_if = "is_default")]
    pub outward: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gravity: [f32; 2],
    #[serde(default, skip_serializing_if = "is_default")]
    pub drag: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub wander: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub wander_hz: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toward: Option<Toward>,
    /// How much of the way to `toward` a particle is drawn by its death.
    #[serde(default, skip_serializing_if = "is_default")]
    pub pull: f32,
    /// Across at birth and at death.
    pub size: [f32; 2],
    #[serde(default, skip_serializing_if = "is_default")]
    pub size_spread: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub stretch_ms: u16,
    #[serde(default, skip_serializing_if = "is_default")]
    pub spin: [f32; 2],
    #[serde(default, skip_serializing_if = "is_default")]
    pub align: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub flutter_hz: f32,
    /// One to four: passed through over a particle's life, or with `pick`
    /// one picked for each particle.
    pub colours: Vec<Color>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub pick: bool,
    /// The shares of its life a particle fades in and out over.
    #[serde(default, skip_serializing_if = "is_default")]
    pub fade: [f32; 2],
    #[serde(default, skip_serializing_if = "is_default")]
    pub glow: f32,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl Emitter {
    #[must_use]
    pub fn alive(&self) -> u32 {
        let burst = u32::from(self.burst);
        if self.every_ms == 0 || self.for_ms == 0 {
            return burst;
        }
        let living = self.life_ms[1] / self.every_ms + 1;
        burst + (self.for_ms / self.every_ms + 1).min(living)
    }

    fn validate(&self) -> Result<(), String> {
        let share = |value: f32| (0.0..=1.0).contains(&value);
        let place = |point: [f32; 2]| point.iter().all(|value| (-1.0..=2.0).contains(value));
        match &self.from {
            Birthplace::Point(at) if !place(*at) => {
                return Err("a particle is born too far from what it decorates".into())
            }
            Birthplace::Line(ends) | Birthplace::Area(ends)
                if !ends.iter().all(|end| place(*end)) =>
            {
                return Err("a particle is born too far from what it decorates".into())
            }
            Birthplace::Edges(edges) if edges.is_empty() || edges.len() > 4 => {
                return Err("particles born on edges need one to four of them".into())
            }
            _ => {}
        }
        if self.alive() == 0 || self.alive() > MAX_ALIVE {
            return Err(format!(
                "an emitter needs between 1 and {MAX_ALIVE} particles alive at once"
            ));
        }
        if self.life_ms[0] == 0
            || self.life_ms[0] > self.life_ms[1]
            || self.life_ms[1] > MAX_LIFE_MS
            || self.delay_ms > MAX_DELAY_MS
            || self.for_ms > MAX_EMIT_MS
        {
            return Err("a particle lives, waits or is born for too long".into());
        }
        let ranged = |pair: [f32; 2], limit: f32| {
            pair.iter()
                .all(|value| value.is_finite() && value.abs() <= limit)
                && pair[0] <= pair[1]
        };
        if !ranged(self.speed, MAX_SPEED)
            || self.speed[0] < 0.0
            || !self.direction.is_finite()
            || self.direction.abs() > 360.0
            || !(0.0..=360.0).contains(&self.spread)
            || !self
                .gravity
                .iter()
                .all(|value| value.is_finite() && value.abs() <= MAX_GRAVITY)
            || !(0.0..=MAX_DRAG).contains(&self.drag)
            || !(0.0..=MAX_WANDER).contains(&self.wander)
            || !(0.0..=MAX_WANDER_HZ).contains(&self.wander_hz)
            || !(0.0..=MAX_FLUTTER_HZ).contains(&self.flutter_hz)
            || !ranged(self.spin, MAX_SPIN)
            || !share(self.pull)
        {
            return Err("a particle moves past its limits".into());
        }
        // Sizes run from birth to death, so a particle may shrink.
        if !self
            .size
            .iter()
            .all(|size| size.is_finite() && (0.0..=MAX_SIZE).contains(size))
            || self.size.iter().all(|size| *size == 0.0)
            || !share(self.size_spread)
            || self.stretch_ms > MAX_STRETCH_MS
            || !share(self.glow)
            || !self.fade.iter().all(|value| share(*value))
        {
            return Err("a particle is drawn past its limits".into());
        }
        if self.colours.is_empty() || self.colours.len() > 4 {
            return Err("a particle needs one to four colours".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Particles(pub BTreeMap<String, Vec<Emitter>>);

impl Particles {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.values().all(Vec::is_empty)
    }

    #[must_use]
    pub fn at(&self, event: Event) -> &[Emitter] {
        self.0.get(event.name()).map_or(&[], Vec::as_slice)
    }

    pub fn validate(&self) -> Result<(), String> {
        for (event, emitters) in &self.0 {
            if emitters.len() > MAX_EMITTERS_PER_EVENT {
                return Err(format!(
                    "{event:?} starts more than {MAX_EMITTERS_PER_EVENT} particle emitters"
                ));
            }
            for emitter in emitters {
                emitter
                    .validate()
                    .map_err(|reason| format!("{event:?}: {reason}"))?;
            }
        }
        Ok(())
    }

    /// What a published document's particles are to this build: every
    /// emitter it can read and draw, by its event; an emitter a newer
    /// SeedDesk writes in a form this build cannot read is passed over.
    #[must_use]
    pub fn drawable(written: serde_json::Value) -> Self {
        let serde_json::Value::Object(events) = written else {
            return Self::default();
        };
        Self(
            events
                .into_iter()
                .filter_map(|(event, emitters)| {
                    let serde_json::Value::Array(emitters) = emitters else {
                        return None;
                    };
                    let emitters = emitters
                        .into_iter()
                        .filter_map(|emitter| serde_json::from_value::<Emitter>(emitter).ok())
                        .filter(|emitter| emitter.validate().is_ok())
                        .take(MAX_EMITTERS_PER_EVENT)
                        .collect::<Vec<_>>();
                    (!emitters.is_empty()).then_some((event, emitters))
                })
                .collect(),
        )
    }
}
