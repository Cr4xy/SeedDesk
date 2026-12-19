//! Runs theme face transitions on a caller-supplied microsecond clock; keeps no timers or clock
//! reads so idle surfaces cost nothing.
//! Respects `super::reduced_motion` (disables all transitions) and reports redraw timing via
//! `Faces::next_frame`.

use super::skin::{Area, Kind, Look, State};
use super::theme::motion::Transition;
use super::theme::{self, Color, Motion};

/// How long a frame lasts on a display that reports no refresh rate, as the
/// broker itself assumes for such a mode. A surface that knows its
/// displays' rates adopts the fastest of them ([`adopt_refresh`]).
pub const UNREPORTED_FRAME_MICROS: u64 = 16_667;

thread_local! {
    static FRAME: std::cell::Cell<u64> = const { std::cell::Cell::new(UNREPORTED_FRAME_MICROS) };
}

/// How often a surface with a transition running draws: one refresh of the
/// fastest display this thread draws for, so whatever moves by being drawn
/// again advances at every refresh, at 144 Hz as at 60 Hz.
#[must_use]
pub fn frame_micros() -> u64 {
    FRAME.with(std::cell::Cell::get)
}

pub fn adopt_refresh(fastest_millihertz: Option<u32>) {
    let micros = fastest_millihertz
        .filter(|millihertz| *millihertz > 0)
        .map_or(UNREPORTED_FRAME_MICROS, |millihertz| {
            1_000_000_000_u64.div_ceil(u64::from(millihertz)).max(1)
        });
    FRAME.with(|frame| frame.set(micros));
}

pub fn running<T>(pick: impl FnOnce(&Motion) -> Option<T>) -> Option<T> {
    if super::reduced_motion() {
        return None;
    }
    theme::with(|theme| pick(&theme.motion))
}

/// A colour `share` of the way from `from` to `to`, mixed as light mixes:
/// premultiplied, so easing a face in from nothing never passes through a
/// darker fringe of the colour it is easing into.
#[must_use]
pub fn blend(from: Color, to: Color, share: f32) -> Color {
    let share = if share.is_nan() {
        1.0
    } else {
        share.clamp(0.0, 1.0)
    };
    if share <= 0.0 {
        return from;
    }
    if share >= 1.0 {
        return to;
    }
    let premultiplied = |color: Color| {
        let [red, green, blue, alpha] = color.to_rgba();
        let alpha = f32::from(alpha) / 255.0;
        [
            f32::from(red) * alpha,
            f32::from(green) * alpha,
            f32::from(blue) * alpha,
            alpha,
        ]
    };
    let (from, to) = (premultiplied(from), premultiplied(to));
    let mixed: [f32; 4] =
        std::array::from_fn(|index| from[index] + (to[index] - from[index]) * share);
    let alpha = mixed[3];
    if alpha <= 0.0 {
        return Color::TRANSPARENT;
    }
    let channel = |value: f32| (value / alpha).round().clamp(0.0, 255.0) as u8;
    Color::rgba(
        channel(mixed[0]),
        channel(mixed[1]),
        channel(mixed[2]),
        (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

#[must_use]
pub fn with_face(look: &Look, state: State, face: Option<Color>) -> Look {
    let Some(face) = face else {
        return *look;
    };
    let mut eased = *look;
    // The face `state` shows is found as `Look::face` finds it.
    let slot = if state.disabled && look.disabled.is_some() {
        &mut eased.disabled
    } else if state.attention && look.attention.is_some() {
        &mut eased.attention
    } else if state.pressed && look.pressed.is_some() {
        &mut eased.pressed
    } else if state.selected && look.selected.is_some() {
        &mut eased.selected
    } else if state.hovered && look.hover.is_some() {
        &mut eased.hover
    } else {
        &mut eased.rest
    };
    *slot = Some(face);
    eased
}

/// `state` as it stood before the pointer came onto the control or pressed
/// it: what a control seen for the first time pointed at or held is taken
/// to have eased out of.
const fn untouched(state: State) -> State {
    state.hovered(false).pressed(false)
}

/// Uses the press transition on press/release and hover transition on pointer enter/leave;
/// selected, disabled, and attention changes snap immediately with no transition.
fn transition_between(
    from: State,
    to: State,
    hover: Option<Transition>,
    press: Option<Transition>,
) -> Option<Transition> {
    if untouched(from) != untouched(to) {
        return None;
    }
    if from.pressed != to.pressed {
        press
    } else if from.hovered != to.hovered {
        hover
    } else {
        None
    }
}

/// The most controls a surface eases at once. A person points at one thing
/// and holds one; anything beyond this is controls that went away while
/// they were eased, which the oldest-first trim forgets.
const MAX_EASED: usize = 64;

/// How long a control that is no longer drawn is remembered: long enough to
/// cover a surface that redraws only what changed.
const FORGET_AFTER_MICROS: u64 = 2_000_000;

/// One control a surface is easing, or that the pointer is on or holds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Eased {
    state: State,
    /// The face it showed when it began easing into `state`.
    from: Option<Color>,
    transition: Option<Transition>,
    /// When it began easing into `state`, on the surface's clock.
    since: u64,
    /// When it was last drawn.
    seen: u64,
}

impl Eased {
    fn share(&self, now: u64) -> Option<f32> {
        let transition = self.transition?;
        let elapsed = now.saturating_sub(self.since);
        (!transition.done(elapsed)).then(|| transition.eased(elapsed))
    }

    fn face(&self, look: &Look, now: u64) -> Option<Color> {
        let to = look.face(self.state);
        match self.share(now) {
            Some(share) => Some(blend(
                self.from.unwrap_or(Color::TRANSPARENT),
                to.unwrap_or(Color::TRANSPARENT),
                share,
            )),
            None => to,
        }
    }
}

/// Per-surface face transition tracker keyed by control `(Kind, Area)` on a surface-local
/// microsecond clock.
/// Painters pass each drawn control through `Faces::settle`; only hover/press changes ease, while
/// other states return `look` unchanged.
#[derive(Debug, Default)]
pub struct Faces {
    /// In the order each began, which is what keeps every answer the same
    /// for the same draws.
    eased: Vec<((Kind, Area), Eased)>,
}

impl Faces {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn settle(&mut self, kind: Kind, area: Area, look: &Look, state: State, now: u64) -> Look {
        let (hover, press) = (
            running(|motion| motion.hover),
            running(|motion| motion.press),
        );
        if hover.is_none() && press.is_none() {
            // Nothing eases: a theme turning easing on later starts from
            // every control as it then stands.
            self.eased.clear();
            return *look;
        }
        self.forget(now);
        let key = (kind, area);
        let previous = match self.position(key) {
            Some(index) => self.eased.remove(index).1,
            None if untouched(state) == state => return *look,
            // Keyed only by `(Kind, Area)`, so a control scrolled under a stationary pointer eases
            // in from its resting face just like a pointer moving onto an adjacent same-sized
            // control.
            None => Eased {
                state: untouched(state),
                from: None,
                transition: None,
                since: now,
                seen: now,
            },
        };
        let eased = if previous.state == state {
            Eased {
                seen: now,
                ..previous
            }
        } else {
            Eased {
                state,
                from: previous.face(look, now),
                transition: transition_between(previous.state, state, hover, press),
                since: now,
                seen: now,
            }
        };
        let drawn = match eased.share(now) {
            Some(_) => with_face(look, state, eased.face(look, now)),
            None => *look,
        };
        if eased.share(now).is_some() || untouched(state) != state {
            self.eased.push((key, eased));
            self.forget(now);
        }
        drawn
    }

    fn position(&self, key: (Kind, Area)) -> Option<usize> {
        self.eased.iter().position(|(at, _)| *at == key)
    }

    fn forget(&mut self, now: u64) {
        self.eased
            .retain(|(_, eased)| now.saturating_sub(eased.seen) <= FORGET_AFTER_MICROS);
        while self.eased.len() > MAX_EASED {
            let Some(oldest) = self
                .eased
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, eased))| eased.seen)
                .map(|(index, _)| index)
            else {
                break;
            };
            self.eased.remove(oldest);
        }
    }

    #[must_use]
    pub fn easing(&self, now: u64) -> bool {
        self.eased
            .iter()
            .any(|(_, eased)| eased.share(now).is_some())
    }

    /// Returns the delay after `now` until the next frame (up to `frame_micros()`, clamped to the
    /// shortest remaining ease), or `None` once all faces have settled.
    #[must_use]
    pub fn next_frame(&self, now: u64) -> Option<u64> {
        self.eased
            .iter()
            .filter_map(|(_, eased)| {
                let transition = eased.transition?;
                let elapsed = now.saturating_sub(eased.since);
                (!transition.done(elapsed)).then(|| transition.remaining_micros(elapsed))
            })
            .min()
            .map(|remaining| remaining.clamp(1, frame_micros()))
    }

    /// Yields areas of controls still easing at `now` for surfaces doing partial-damage redraws.
    pub fn easing_areas(&self, now: u64) -> impl Iterator<Item = Area> + '_ {
        self.eased
            .iter()
            .filter(move |(_, eased)| eased.share(now).is_some())
            .map(|((_, area), _)| *area)
    }

    pub fn clear(&mut self) {
        self.eased.clear();
    }
}

#[cfg(test)]
mod tests;
