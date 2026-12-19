//! Null transitions snap immediately; Original runs only the 4 legacy animations (menu float,
//! launch outline, bar flash, pointer shake). Surfaces track time via Transition::eased and redraw
//! only while active (appearance::motion); reduced motion finishes immediately.

use serde::{Deserialize, Serialize};

/// The longest a transition may run. Anything longer stops reading as the
/// interface answering a person and starts reading as it making them wait.
pub const MAX_DURATION_MS: u32 = 2_000;

/// Max total duration (hold + travel) for window open/close/minimise/morph transitions. Animating
/// windows take no input until settled, so transitions must stay within 600 ms.
pub const MAX_WINDOW_DURATION_MS: u32 = 600;

/// Keeps full flash cycles (2 * half_ms) below WCAG 2.3.1's 3 Hz photosensitivity limit.
pub const MIN_FLASH_HALF_MS: u32 = 170;

/// The most flashes one attention request may run before its button simply
/// stays lit.
pub const MAX_FLASHES: u32 = 20;

/// The farthest a transition may carry something from where it belongs, in
/// logical pixels each way.
pub const MAX_OFFSET: f32 = 256.0;

/// The smallest and largest a transition may scale something along either
/// axis: small enough for a window to collapse to a line of light, large
/// enough to swell a little past its size.
pub const MIN_SCALE: f32 = 0.01;
pub const MAX_SCALE: f32 = 1.5;

pub const MAX_STEPS: usize = 3;

/// The highest the Menu button's mark may ride above its bar, breath
/// included, in logical pixels: inside the room the bar leaves above it.
pub const MAX_FLOAT: f32 = 6.0;

/// Every transition SeedDesk's surfaces run. A theme file writes every one
/// of them, `null` for one that does not run, so leaving one out is refused
/// like naming one nobody knows.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Motion {
    /// A control's face changing as the pointer comes onto it or leaves it,
    /// on the desktop, in the applications and in the Mutator.
    #[serde(deserialize_with = "Option::deserialize")]
    pub hover: Option<Transition>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub press: Option<Transition>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub menu_open: Option<Reveal>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub menu_close: Option<Reveal>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub notification: Option<Reveal>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub window_open: Option<Reveal>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub window_close: Option<Reveal>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub window_minimise: Option<Minimise>,
    /// A minimised window coming back from its button on the bar: the way
    /// `window_minimise` describes, run backwards. Written only by a theme
    /// that moves it, so a theme file from before it reads as it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_unminimise: Option<Minimise>,
    /// A window growing from where it stood to fill its screen's work area,
    /// or the whole screen: maximised or made fullscreen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_maximise: Option<Morph>,
    /// A window going back from filling its screen to the place it stood,
    /// or to the work area it filled before it took the whole screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_restore: Option<Morph>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub menu_button: Option<Float>,
    /// The outline of a launch's frame travelling onto the window that
    /// replaced it, when its size was a guess. The window itself is shown
    /// at once: content is never held back for a transition.
    #[serde(deserialize_with = "Option::deserialize")]
    pub launch_outline: Option<Transition>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub attention: Option<Flash>,
    /// The arrow settling back to its resting size after a shake grew it.
    #[serde(deserialize_with = "Option::deserialize")]
    pub pointer_growth: Option<Settle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_drag: Option<Wobble>,
    /// A coupled sheet pinned at the drag grip. Requires permission both
    /// to deform windows and to take the pointer's grip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_fabric: Option<Fabric>,
    /// Compression against another ordinary window during a title drag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_concertina: Option<Concertina>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_switch: Option<DesktopSwitch>,
}

impl Motion {
    /// The four animations SeedDesk drew before themes could move anything,
    /// at exactly their old paces, and nothing else.
    pub const ORIGINAL: Self = Self {
        hover: None,
        press: None,
        menu_open: None,
        menu_close: None,
        notification: None,
        window_open: None,
        window_close: None,
        window_minimise: None,
        window_unminimise: None,
        window_maximise: None,
        window_restore: None,
        menu_button: Some(Float {
            rise: Transition {
                duration_ms: 240,
                easing: Easing::Curve(Curve::EaseOutCubic),
            },
            fall: Transition {
                duration_ms: 200,
                easing: Easing::Curve(Curve::Smoothstep),
            },
            breath_ms: 1_500,
            lift: 2.0,
            bob: 1.0,
        }),
        launch_outline: Some(Transition {
            duration_ms: 140,
            easing: Easing::Curve(Curve::EaseOutQuad),
        }),
        attention: Some(Flash {
            flashes: 7,
            half_ms: 500,
        }),
        pointer_growth: Some(Settle { half_life_ms: 160 }),
        window_drag: None,
        window_fabric: None,
        window_concertina: None,
        desktop_switch: None,
    };

    /// Every window-effect program these transitions can draw through, each
    /// once, in the order the shell would first name them: what the broker
    /// prepares ahead, so no transition's first frame waits for its program.
    #[must_use]
    pub fn window_effect_sources(&self) -> Vec<String> {
        use crate::appearance::window_effect::{morph_source, Effect};
        let reveals = [self.window_open, self.window_close]
            .into_iter()
            .flatten()
            .filter_map(|reveal| reveal.effect);
        let minimises = [self.window_minimise, self.window_unminimise]
            .into_iter()
            .flatten()
            .filter_map(|minimise| minimise.effect);
        // A morph always draws through its crop program, effect or not.
        let morphs = [self.window_maximise, self.window_restore]
            .into_iter()
            .flatten()
            .map(|morph| morph_source(morph.effect, morph.stagger));
        let mut sources: Vec<String> = Vec::new();
        for source in reveals.chain(minimises).map(Effect::source).chain(morphs) {
            if !sources.contains(&source) {
                sources.push(source);
            }
        }
        sources
    }

    pub fn validate(&self) -> Result<(), String> {
        let transitions = [("hover", self.hover), ("press", self.press)];
        for (name, transition) in transitions {
            if let Some(transition) = transition {
                transition
                    .validate(MAX_DURATION_MS)
                    .map_err(|reason| format!("its {name} transition {reason}"))?;
            }
        }
        let reveals = [
            ("menu_open", self.menu_open, MAX_DURATION_MS),
            ("menu_close", self.menu_close, MAX_DURATION_MS),
            ("notification", self.notification, MAX_DURATION_MS),
            ("window_open", self.window_open, MAX_WINDOW_DURATION_MS),
            ("window_close", self.window_close, MAX_WINDOW_DURATION_MS),
        ];
        for (name, reveal, longest) in reveals {
            if let Some(reveal) = reveal {
                reveal
                    .validate(longest)
                    .map_err(|reason| format!("its {name} transition {reason}"))?;
                if reveal.decorates() && longest != MAX_WINDOW_DURATION_MS {
                    return Err(format!(
                        "its {name} transition names an effect, a flourish or a bend, which \
                         only a window's transitions draw"
                    ));
                }
            }
        }
        let minimises = [
            ("window_minimise", self.window_minimise),
            ("window_unminimise", self.window_unminimise),
        ];
        for (name, minimise) in minimises {
            if let Some(minimise) = minimise {
                minimise
                    .validate()
                    .map_err(|reason| format!("its {name} transition {reason}"))?;
            }
        }
        let morphs = [
            ("window_maximise", self.window_maximise),
            ("window_restore", self.window_restore),
        ];
        for (name, morph) in morphs {
            if let Some(morph) = morph {
                morph
                    .validate()
                    .map_err(|reason| format!("its {name} transition {reason}"))?;
            }
        }
        if let Some(float) = self.menu_button {
            float
                .validate()
                .map_err(|reason| format!("its menu_button float {reason}"))?;
        }
        if let Some(outline) = self.launch_outline {
            outline
                .validate(MAX_DURATION_MS)
                .map_err(|reason| format!("its launch_outline transition {reason}"))?;
        }
        if let Some(flash) = self.attention {
            flash
                .validate()
                .map_err(|reason| format!("its attention flash {reason}"))?;
        }
        if let Some(settle) = self.pointer_growth {
            settle
                .validate()
                .map_err(|reason| format!("its pointer_growth {reason}"))?;
        }
        if let Some(wobble) = self.window_drag {
            wobble
                .validate()
                .map_err(|reason| format!("its window_drag wobble {reason}"))?;
        }
        if let Some(fabric) = self.window_fabric {
            if self.window_drag.is_some() {
                return Err("choose either window_drag or window_fabric".into());
            }
            fabric.validate()?;
        }
        if let Some(folds) = self.window_concertina {
            if self.window_drag.is_some() || self.window_fabric.is_some() {
                return Err(
                    "window_concertina cannot accompany window_drag or window_fabric".into(),
                );
            }
            folds.validate()?;
        }
        if let Some(switch) = self.desktop_switch {
            switch
                .validate()
                .map_err(|reason| format!("its desktop_switch transition {reason}"))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    pub duration_ms: u32,
    pub easing: Easing,
}

impl Transition {
    #[must_use]
    pub const fn duration_micros(self) -> u64 {
        self.duration_ms as u64 * 1_000
    }

    #[must_use]
    pub fn fraction(self, elapsed_micros: u64) -> f32 {
        let duration = self.duration_micros();
        if duration == 0 {
            return 1.0;
        }
        (elapsed_micros.min(duration) as f32) / (duration as f32)
    }

    #[must_use]
    pub fn eased(self, elapsed_micros: u64) -> f32 {
        self.easing.apply(self.fraction(elapsed_micros))
    }

    #[must_use]
    pub const fn done(self, elapsed_micros: u64) -> bool {
        elapsed_micros >= self.duration_micros()
    }

    #[must_use]
    pub const fn remaining_micros(self, elapsed_micros: u64) -> u64 {
        self.duration_micros().saturating_sub(elapsed_micros)
    }

    pub(crate) fn validate(self, longest_ms: u32) -> Result<(), String> {
        if !(1..=longest_ms).contains(&self.duration_ms) {
            return Err(format!(
                "must take 1 to {longest_ms} milliseconds; leave it null to run none"
            ));
        }
        self.easing.validate()
    }
}

/// Non-object JSON representation ensures `Published::read` overlays replace an easing whole rather
/// than merging fields.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Easing {
    Curve(Curve),
    CubicBezier([f32; 4]),
}

/// The named curves, each computed exactly as the animation SeedDesk first
/// drew with it computed it, so Original moves as it always moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Curve {
    Linear,
    /// `1 − (1 − t)²`: most of the way at once, settling onto its end.
    EaseOutQuad,
    /// `1 − (1 − t)³`: leaving briskly and arriving gently.
    EaseOutCubic,
    /// `t²(3 − 2t)`: easing out of its start and into its end alike.
    Smoothstep,
}

impl Easing {
    /// Evaluates the easing curve for `fraction` (0 at start, 1 at end), clamping values outside
    /// 0..=1 to the nearest endpoint.
    #[must_use]
    pub fn apply(self, fraction: f32) -> f32 {
        let t = if fraction.is_nan() {
            1.0
        } else {
            fraction.clamp(0.0, 1.0)
        };
        match self {
            Self::Curve(Curve::Linear) => t,
            Self::Curve(Curve::EaseOutQuad) => 1.0 - (1.0 - t) * (1.0 - t),
            Self::Curve(Curve::EaseOutCubic) => 1.0 - (1.0 - t).powi(3),
            Self::Curve(Curve::Smoothstep) => t * t * (3.0 - 2.0 * t),
            Self::CubicBezier(points) => bezier(points, t),
        }
    }

    fn validate(self) -> Result<(), String> {
        let Self::CubicBezier([x1, y1, x2, y2]) = self else {
            return Ok(());
        };
        if ![x1, y1, x2, y2].iter().all(|value| value.is_finite())
            || !(0.0..=1.0).contains(&x1)
            || !(0.0..=1.0).contains(&x2)
            || !(-2.0..=3.0).contains(&y1)
            || !(-2.0..=3.0).contains(&y2)
        {
            return Err(
                "needs a curve whose control points stand between 0 and 1 across, and -2 and 3 \
                 up"
                .into(),
            );
        }
        Ok(())
    }
}

/// Evaluates cubic Bézier (0, 0)-(x1, y1)-(x2, y2)-(1, 1) at x = t by solving for parameter s via
/// Newton's method with bisection fallback on flat slopes.
fn bezier([x1, y1, x2, y2]: [f32; 4], t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let (x1, y1, x2, y2) = (f64::from(x1), f64::from(y1), f64::from(x2), f64::from(y2));
    let target = f64::from(t);
    let at = |s: f64, p1: f64, p2: f64| {
        let r = 1.0 - s;
        3.0 * r * r * s * p1 + 3.0 * r * s * s * p2 + s * s * s
    };
    let slope = |s: f64, p1: f64, p2: f64| {
        let r = 1.0 - s;
        3.0 * r * r * p1 + 6.0 * r * s * (p2 - p1) + 3.0 * s * s * (1.0 - p2)
    };
    let mut s = target;
    for _ in 0..8 {
        let error = at(s, x1, x2) - target;
        if error.abs() < 1e-7 {
            return at(s, y1, y2) as f32;
        }
        let rate = slope(s, x1, x2);
        if rate.abs() < 1e-6 {
            break;
        }
        s = (s - error / rate).clamp(0.0, 1.0);
    }
    let (mut low, mut high) = (0.0_f64, 1.0_f64);
    s = target;
    for _ in 0..40 {
        let x = at(s, x1, x2);
        if (x - target).abs() < 1e-7 {
            break;
        }
        if x < target {
            low = s;
        } else {
            high = s;
        }
        s = (low + high) / 2.0;
    }
    at(s, y1, y2) as f32
}

/// Scale factor along each axis as a share of own size; themes write one number for both axes or
/// `[across, down]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale(pub [f32; 2]);

impl Scale {
    pub const ONE: Self = Self([1.0, 1.0]);

    #[must_use]
    pub const fn both(share: f32) -> Self {
        Self([share, share])
    }

    fn validate(self) -> Result<(), String> {
        if self
            .0
            .iter()
            .all(|share| share.is_finite() && (MIN_SCALE..=MAX_SCALE).contains(share))
        {
            Ok(())
        } else {
            Err(format!("needs a scale from {MIN_SCALE} to {MAX_SCALE}"))
        }
    }
}

impl Serialize for Scale {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.0[0].to_bits() == self.0[1].to_bits() {
            self.0[0].serialize(serializer)
        } else {
            self.0.serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for Scale {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Both(f32),
            Each([f32; 2]),
        }
        Ok(match Written::deserialize(deserializer)? {
            Written::Both(share) => Self::both(share),
            Written::Each(shares) => Self(shares),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// How far from the far end, 0, toward the thing as it is drawn, 1.
    pub at: f32,
    pub opacity: f32,
    pub scale: Scale,
    pub offset: [f32; 2],
}

/// The keyframes of a transition, in the order it reaches them from its far
/// end: at most [`MAX_STEPS`], written as a list.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Steps {
    count: usize,
    steps: [Option<Step>; MAX_STEPS],
}

impl Steps {
    pub const NONE: Self = Self {
        count: 0,
        steps: [None; MAX_STEPS],
    };

    #[must_use]
    pub fn of(steps: &[Step]) -> Option<Self> {
        if steps.len() > MAX_STEPS {
            return None;
        }
        let mut kept = Self::NONE;
        for (slot, step) in kept.steps.iter_mut().zip(steps) {
            *slot = Some(*step);
        }
        kept.count = steps.len();
        Some(kept)
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = Step> + '_ {
        self.steps.iter().flatten().copied()
    }
}

impl Serialize for Steps {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for Steps {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let steps = Vec::<Step>::deserialize(deserializer)?;
        Self::of(&steps).ok_or_else(|| {
            serde::de::Error::custom(format!("a transition passes at most {MAX_STEPS} keyframes"))
        })
    }
}

/// Shell-drawn effects accompanying a window transition (light line, paper roll, embers, corner
/// brackets, bar beam, cushion dent). Unknown names draw nothing for forward compatibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flourish {
    #[default]
    None,
    CrtLine,
    PaperRoll,
    Embers,
    Brackets,
    Beam,
    Cushion,
    Cathedral,
    #[serde(other)]
    Unknown,
}

impl Flourish {
    #[must_use]
    pub fn is_none(&self) -> bool {
        *self == Self::None
    }
}

const CENTRE: [f32; 2] = [0.5, 0.5];

const fn centre() -> [f32; 2] {
    CENTRE
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_centre(anchor: &[f32; 2]) -> bool {
    *anchor == CENTRE
}

/// Far-end pose for an arrive/leave transition: opening starts from this pose and closing ends at
/// it. Window reveals may also attach a window effect, deform, and shell flourish.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reveal {
    pub duration_ms: u32,
    pub easing: Easing,
    pub opacity: f32,
    pub scale: Scale,
    /// Logical pixels right and down of where it belongs.
    pub offset: [f32; 2],
    /// The point of it that stands still while it is sized, from its top
    /// left (0, 0) to its bottom right (1, 1): its centre unless written.
    #[serde(default = "centre", skip_serializing_if = "is_centre")]
    pub anchor: [f32; 2],
    #[serde(default, skip_serializing_if = "Steps::is_empty")]
    pub steps: Steps,
    /// The window effect laid over a window on its way, with how far the
    /// transition stands as its progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<crate::appearance::window_effect::Effect>,
    #[serde(default, skip_serializing_if = "Flourish::is_none")]
    pub flourish: Flourish,
    /// How a window on its way is bent, from the window-bending library,
    /// as far from flat as it stands from being drawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deform: Option<crate::appearance::window_deform::Deform>,
}

impl Reveal {
    #[must_use]
    pub const fn plain(
        duration_ms: u32,
        easing: Easing,
        opacity: f32,
        scale: f32,
        offset: [f32; 2],
    ) -> Self {
        Self {
            duration_ms,
            easing,
            opacity,
            scale: Scale::both(scale),
            offset,
            anchor: CENTRE,
            steps: Steps::NONE,
            effect: None,
            flourish: Flourish::None,
            deform: None,
        }
    }

    #[must_use]
    pub const fn transition(self) -> Transition {
        Transition {
            duration_ms: self.duration_ms,
            easing: self.easing,
        }
    }

    /// Interpolates pose at `shown` (0 = far end, 1 = as drawn) linearly between keyframes.
    /// Overshoots extrapolate along the nearest segment (e.g. swell and settle), while opacity
    /// stays clamped between unseen and as drawn.
    #[must_use]
    pub fn at(self, shown: f32) -> Presented {
        let shown = if shown.is_finite() {
            shown.clamp(-1.0, 2.0)
        } else {
            1.0
        };
        let far = Step {
            at: 0.0,
            opacity: self.opacity,
            scale: self.scale,
            offset: self.offset,
        };
        let drawn = Step {
            at: 1.0,
            opacity: 1.0,
            scale: Scale::ONE,
            offset: [0.0, 0.0],
        };
        // The stretch between the keyframes `shown` stands between; the first
        // or the last for a curve carrying it past either end.
        let mut from = far;
        let mut to = drawn;
        for step in self.steps.iter().chain(std::iter::once(drawn)) {
            to = step;
            if shown <= step.at || step.at >= 1.0 {
                break;
            }
            from = step;
        }
        let span = to.at - from.at;
        let along = if span > 0.0 {
            (shown - from.at) / span
        } else {
            1.0
        };
        let toward = |from: f32, to: f32| from + (to - from) * along;
        Presented {
            opacity: toward(from.opacity, to.opacity).clamp(0.0, 1.0),
            scale: [
                toward(from.scale.0[0], to.scale.0[0]),
                toward(from.scale.0[1], to.scale.0[1]),
            ],
            offset: [
                toward(from.offset[0], to.offset[0]),
                toward(from.offset[1], to.offset[1]),
            ],
            anchor: self.anchor,
        }
    }

    fn validate(self, longest_ms: u32) -> Result<(), String> {
        self.transition().validate(longest_ms)?;
        presentation_bounds(self.opacity, self.scale)?;
        offset_bounds(self.offset)?;
        if !self
            .anchor
            .iter()
            .all(|share| share.is_finite() && (0.0..=1.0).contains(share))
        {
            return Err("needs an anchor from 0 to 1 along each axis".into());
        }
        let mut last = 0.0;
        for step in self.steps.iter() {
            if !step.at.is_finite() || step.at <= last || step.at >= 1.0 {
                return Err("needs its keyframes in order, each strictly between 0 and 1".into());
            }
            last = step.at;
            presentation_bounds(step.opacity, step.scale)?;
            offset_bounds(step.offset)?;
        }
        Ok(())
    }

    /// Whether it asks for what only a window's transition draws.
    fn decorates(self) -> bool {
        self.effect.is_some() || !self.flourish.is_none() || self.deform.is_some()
    }
}

fn offset_bounds(offset: [f32; 2]) -> Result<(), String> {
    if offset
        .iter()
        .all(|offset| offset.is_finite() && offset.abs() <= MAX_OFFSET)
    {
        Ok(())
    } else {
        Err(format!(
            "may carry it at most {MAX_OFFSET} pixels from where it belongs"
        ))
    }
}

fn presentation_bounds(opacity: f32, scale: Scale) -> Result<(), String> {
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err("needs an opacity from 0 to 1".into());
    }
    scale.validate()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Presented {
    pub opacity: f32,
    pub scale: [f32; 2],
    pub offset: [f32; 2],
    /// The point of it that stands still while it is sized, from its top
    /// left (0, 0) to its bottom right (1, 1).
    pub anchor: [f32; 2],
}

impl Presented {
    pub const IDENTITY: Self = Self {
        opacity: 1.0,
        scale: [1.0, 1.0],
        offset: [0.0, 0.0],
        anchor: CENTRE,
    };

    /// Whether this is drawn exactly as it stands, wherever it is anchored.
    #[must_use]
    pub fn is_identity(self) -> bool {
        self.opacity == 1.0 && self.scale == [1.0, 1.0] && self.offset == [0.0, 0.0]
    }
}

/// The most of a morph's travel one axis may wait before it starts growing,
/// as a share of the travel: enough for a sheet to unfold across and then
/// down, short of leaving that axis no time to move at all.
pub const MAX_STAGGER: f32 = 0.8;

/// Two-phase window resize/move: holds at the old rect for `hold_ms` (easing 1->0 to far-end pose
/// so the app can redraw at the new size), then travels for `duration_ms` to the new rect (easing
/// 0->1). Effect progress runs 1->0->1 so effects hidden at 0 disappear at the old place and return
/// at the new one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Morph {
    /// How long the travel takes.
    pub duration_ms: u32,
    pub easing: Easing,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub hold_ms: u32,
    pub opacity: f32,
    pub scale: Scale,
    pub offset: [f32; 2],
    #[serde(default = "centre", skip_serializing_if = "is_centre")]
    pub anchor: [f32; 2],
    #[serde(default, skip_serializing_if = "Steps::is_empty")]
    pub steps: Steps,
    /// How much of the travel each axis — across, then down — waits before
    /// it starts, as a share of the travel, up to [`MAX_STAGGER`]: a sheet
    /// unfolding across before it unfolds down waits `[0, 0.4]`.
    #[serde(default, skip_serializing_if = "is_unstaggered")]
    pub stagger: [f32; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<crate::appearance::window_effect::Effect>,
    #[serde(default, skip_serializing_if = "Flourish::is_none")]
    pub flourish: Flourish,
    /// How the window is bent through the pose, from the window-bending
    /// library, as far from flat as the pose stands from as drawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deform: Option<crate::appearance::window_deform::Deform>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_unstaggered(stagger: &[f32; 2]) -> bool {
    *stagger == [0.0, 0.0]
}

impl Morph {
    #[must_use]
    pub const fn transition(self) -> Transition {
        Transition {
            duration_ms: self.duration_ms,
            easing: self.easing,
        }
    }

    #[must_use]
    pub const fn duration_micros(self) -> u64 {
        (self.hold_ms as u64 + self.duration_ms as u64) * 1_000
    }

    #[must_use]
    pub const fn hold_micros(self) -> u64 {
        self.hold_ms as u64 * 1_000
    }

    #[must_use]
    pub const fn done(self, elapsed_micros: u64) -> bool {
        elapsed_micros >= self.duration_micros()
    }

    #[must_use]
    pub const fn pose(self) -> Reveal {
        Reveal {
            duration_ms: self.duration_ms,
            easing: self.easing,
            opacity: self.opacity,
            scale: self.scale,
            offset: self.offset,
            anchor: self.anchor,
            steps: self.steps,
            effect: self.effect,
            flourish: self.flourish,
            deform: self.deform,
        }
    }

    /// Evaluates Morph at `elapsed_micros`: whether still holding, pose progress (0 = far end, 1 =
    /// as drawn), and per-axis travel (0 = old rect, 1 = new rect, overshooting past either end).
    #[must_use]
    pub fn at(self, elapsed_micros: u64) -> MorphAt {
        let hold = self.hold_micros();
        if elapsed_micros < hold {
            let fraction = elapsed_micros as f32 / hold as f32;
            return MorphAt {
                holding: true,
                shown: 1.0 - Easing::Curve(Curve::Smoothstep).apply(fraction),
                travelled: [0.0, 0.0],
            };
        }
        let shown = self.transition().eased(elapsed_micros - hold);
        MorphAt {
            holding: false,
            shown,
            travelled: self.stagger.map(|wait| travelled(shown, wait)),
        }
    }

    fn validate(self) -> Result<(), String> {
        self.pose().validate(MAX_WINDOW_DURATION_MS)?;
        if self.hold_ms + self.duration_ms > MAX_WINDOW_DURATION_MS {
            return Err(format!(
                "must hold and travel within {MAX_WINDOW_DURATION_MS} milliseconds together"
            ));
        }
        if !self
            .stagger
            .iter()
            .all(|wait| wait.is_finite() && (0.0..=MAX_STAGGER).contains(wait))
        {
            return Err(format!(
                "needs a stagger from 0 to {MAX_STAGGER} of its travel along each axis"
            ));
        }
        if let Some(effect) = self.effect {
            let slots = effect.kind.slots();
            if slots > crate::appearance::window_effect::MORPH_SLOTS {
                return Err(format!(
                    "names the {} effect, which takes {slots} parameter slots where a window \
                     growing or going back leaves {}",
                    effect.kind.name(),
                    crate::appearance::window_effect::MORPH_SLOTS
                ));
            }
        }
        Ok(())
    }
}

/// Must match the window-effect library's morph shader arithmetic.
#[must_use]
pub fn travelled(shown: f32, wait: f32) -> f32 {
    let wait = wait.clamp(0.0, MAX_STAGGER);
    ((shown - wait) / (1.0 - wait)).max(0.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MorphAt {
    pub holding: bool,
    /// How far its pose stands from the far end (0) toward as drawn (1).
    pub shown: f32,
    /// How far it has travelled from the old rectangle (0) to the new (1),
    /// across and down.
    pub travelled: [f32; 2],
}

/// A window leaving the screen as it is minimised: fading and shrinking
/// toward its button on the bar — or, as `window_unminimise`, coming back
/// from it the same way.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Minimise {
    pub duration_ms: u32,
    pub easing: Easing,
    pub opacity: f32,
    pub scale: f32,
    /// How far toward its button on the bar its centre travels, from 0,
    /// staying where it is, to 1, all the way. A window with no button
    /// shrinks where it stands.
    pub toward_button: f32,
    /// Keyframes between the button end (0) and as drawn (1); each step's offset is added to the
    /// travel progress toward the button so themes can squash, stretch, or swing without aiming.
    #[serde(default, skip_serializing_if = "Steps::is_empty")]
    pub steps: Steps,
    /// The window effect laid over the window on its way, with how much of
    /// it is still shown as its progress: 1 as drawn, 0 at its button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<crate::appearance::window_effect::Effect>,
    #[serde(default, skip_serializing_if = "Flourish::is_none")]
    pub flourish: Flourish,
    /// How the window is bent on its way, from the window-bending library,
    /// as far from flat as it has gone toward its button; a deformer that
    /// bends toward something bends toward the button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deform: Option<crate::appearance::window_deform::Deform>,
}

impl Minimise {
    #[must_use]
    pub const fn transition(self) -> Transition {
        Transition {
            duration_ms: self.duration_ms,
            easing: self.easing,
        }
    }

    /// Converts to a Reveal whose far end is at the button, with `toward` as button centre minus
    /// window centre in logical pixels. Opening unminimises from the button; closing minimises to
    /// it.
    #[must_use]
    pub fn reveal(self, toward: [f32; 2]) -> Reveal {
        let travel = [
            toward[0] * self.toward_button,
            toward[1] * self.toward_button,
        ];
        let mut steps = [None; MAX_STEPS];
        for (slot, step) in steps.iter_mut().zip(self.steps.iter()) {
            let left = 1.0 - step.at;
            *slot = Some(Step {
                offset: [
                    step.offset[0] + travel[0] * left,
                    step.offset[1] + travel[1] * left,
                ],
                ..step
            });
        }
        Reveal {
            duration_ms: self.duration_ms,
            easing: self.easing,
            opacity: self.opacity,
            scale: Scale::both(self.scale),
            offset: travel,
            anchor: CENTRE,
            steps: Steps {
                count: self.steps.count,
                steps,
            },
            effect: self.effect,
            flourish: self.flourish,
            deform: self.deform,
        }
    }

    fn validate(self) -> Result<(), String> {
        self.transition().validate(MAX_WINDOW_DURATION_MS)?;
        presentation_bounds(self.opacity, Scale::both(self.scale))?;
        if !self.toward_button.is_finite() || !(0.0..=1.0).contains(&self.toward_button) {
            return Err("needs toward_button from 0 to 1".into());
        }
        // Its keyframes, effect and flourish are held to a window reveal's
        // bounds, measured with no button to travel toward.
        self.reveal([0.0, 0.0]).validate(MAX_WINDOW_DURATION_MS)
    }
}

/// Hinged panels folded in pairs from the edge touching another window.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Concertina {
    /// Equal vertical strips in the whole sheet, including its flat part.
    pub panels: u8,
    /// Maximum fraction of each panel's projected width taken up by a fold.
    pub compression: f32,
    /// Limit on total displacement in logical pixels.
    pub reach: f32,
    pub shade: f32,
}

impl Concertina {
    pub(crate) fn validate(self) -> Result<(), String> {
        if !matches!(self.panels, 4 | 6 | 8) {
            return Err("window_concertina.panels must be 4, 6 or 8".into());
        }
        for (field, value, low, high) in [
            ("compression", self.compression, 0.2, 0.75),
            ("reach", self.reach, 8.0, 160.0),
            ("shade", self.shade, 0.0, 0.45),
        ] {
            if !(low..=high).contains(&value) {
                return Err(format!(
                    "window_concertina.{field} must be between {low} and {high}"
                ));
            }
        }
        Ok(())
    }
}

/// Elasticity of a woven window. The grid, timestep and safety limits
/// belong to the engine, never to the document.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fabric {
    /// Longitudinal stiffness along the vertical and horizontal yarns.
    pub warp: f32,
    pub weft: f32,
    pub shear: f32,
    pub bending: f32,
    pub damping: f32,
    /// Maximum displacement in logical pixels.
    pub reach: f32,
    /// Strongest shadow as a share of the way to black.
    pub shade: f32,
}

impl Fabric {
    pub(crate) fn validate(self) -> Result<(), String> {
        for (field, value, low, high) in [
            ("warp", self.warp, 0.1, 1.0),
            ("weft", self.weft, 0.1, 1.0),
            ("shear", self.shear, 0.1, 1.0),
            ("bending", self.bending, 0.0, 1.0),
            ("damping", self.damping, 0.0, 1.0),
            ("reach", self.reach, 2.0, 120.0),
            ("shade", self.shade, 0.0, 0.24),
        ] {
            if !(low..=high).contains(&value) {
                return Err(format!(
                    "window_fabric.{field} must be between {low} and {high}"
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wobble {
    /// How hard it springs back to its shape, from loose, 0.1, to stiff, 1.
    pub stiffness: f32,
    /// How soon the wobble dies away, from lively, 0.05, to calm, 1.
    pub damping: f32,
    /// The farthest any part of it lags behind, in logical pixels.
    pub reach: f32,
}

/// The farthest a wobbling window's parts may lag behind, in logical pixels.
pub const MAX_WOBBLE_REACH: f32 = 96.0;

impl Wobble {
    fn validate(self) -> Result<(), String> {
        if !self.stiffness.is_finite() || !(0.1..=1.0).contains(&self.stiffness) {
            return Err("needs a stiffness from 0.1 to 1".into());
        }
        if !self.damping.is_finite() || !(0.05..=1.0).contains(&self.damping) {
            return Err("needs a damping from 0.05 to 1".into());
        }
        if !self.reach.is_finite() || !(2.0..=MAX_WOBBLE_REACH).contains(&self.reach) {
            return Err(format!("needs a reach from 2 to {MAX_WOBBLE_REACH} pixels"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchStyle {
    #[default]
    Slide,
    Cube,
    Warp,
    /// Swinging open like hinged Gothic cathedral altarpiece wings while the
    /// next desktop emerges forward from the sanctuary nave.
    Triptych,
    /// A style this build does not know: the desktops change at once.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopSwitch {
    pub duration_ms: u32,
    pub easing: Easing,
    pub style: SwitchStyle,
    /// How strongly the turning or stretching windows are shaded, from 0 to
    /// 1.
    #[serde(default)]
    pub shade: f32,
}

impl DesktopSwitch {
    #[must_use]
    pub const fn transition(self) -> Transition {
        Transition {
            duration_ms: self.duration_ms,
            easing: self.easing,
        }
    }

    fn validate(self) -> Result<(), String> {
        // Windows on their way take no input, as a window opening does.
        self.transition().validate(MAX_WINDOW_DURATION_MS)?;
        if !self.shade.is_finite() || !(0.0..=1.0).contains(&self.shade) {
            return Err("needs a shade from 0 to 1".into());
        }
        Ok(())
    }
}

/// The Menu button's mark lifting off its bar while the pointer rests on the
/// button, breathing there, and settling back when the pointer leaves.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Float {
    pub rise: Transition,
    /// The mark settling back onto it, breath and all.
    pub fall: Transition,
    /// One breath, up and down again.
    pub breath_ms: u32,
    /// How high it rides, in logical pixels.
    pub lift: f32,
    /// How far it breathes either side of that.
    pub bob: f32,
}

impl Float {
    fn validate(self) -> Result<(), String> {
        self.rise.validate(MAX_DURATION_MS)?;
        self.fall.validate(MAX_DURATION_MS)?;
        if !(200..=10_000).contains(&self.breath_ms) {
            return Err("needs a breath of 200 to 10,000 milliseconds".into());
        }
        if !self.lift.is_finite()
            || !self.bob.is_finite()
            || self.lift < 0.0
            || self.bob < 0.0
            || self.lift + self.bob > MAX_FLOAT
        {
            return Err(format!(
                "may ride at most {MAX_FLOAT} pixels above the bar, breath included"
            ));
        }
        Ok(())
    }
}

/// A button flashing to ask for attention: lit for one half, as the bar draws
/// it for the other, so many times, and then simply lit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flash {
    pub flashes: u32,
    pub half_ms: u32,
}

impl Flash {
    #[must_use]
    pub const fn half_micros(self) -> u64 {
        self.half_ms as u64 * 1_000
    }

    #[must_use]
    pub const fn micros(self) -> u64 {
        self.flashes as u64 * 2 * self.half_micros()
    }

    fn validate(self) -> Result<(), String> {
        if !(1..=MAX_FLASHES).contains(&self.flashes) {
            return Err(format!("needs 1 to {MAX_FLASHES} flashes"));
        }
        if !(MIN_FLASH_HALF_MS..=MAX_DURATION_MS).contains(&self.half_ms) {
            return Err(format!(
                "needs each half of a flash to last {MIN_FLASH_HALF_MS} to {MAX_DURATION_MS} \
                 milliseconds"
            ));
        }
        Ok(())
    }
}

/// Something easing back to rest by halves: it covers half of what is left
/// every `half_life_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settle {
    pub half_life_ms: u32,
}

impl Settle {
    #[must_use]
    pub fn half_life_seconds(self) -> f64 {
        f64::from(self.half_life_ms) / 1_000.0
    }

    fn validate(self) -> Result<(), String> {
        if !(20..=MAX_DURATION_MS).contains(&self.half_life_ms) {
            return Err(format!(
                "needs a half-life of 20 to {MAX_DURATION_MS} milliseconds"
            ));
        }
        Ok(())
    }
}
