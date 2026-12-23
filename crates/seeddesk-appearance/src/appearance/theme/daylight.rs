//! Daylight tints the day palette toward optional dawn, dusk, and night variants (preserving
//! luminance, plus explicit role overrides; status and distinct-set hues stay fixed) via clock
//! `SCHEDULE` in `BLEND_STEPS` discrete steps so `Step::all` stays finite to check and apps redraw
//! rarely.
//! Disabled for chosen-accent themes (unwalkable colour cube) and high contrast (shows day);
//! `Published` pre-blends the active step so readers need not know about daylight.

use super::readability::{colours, distinct_sets, statuses};
use super::{Color, Palette, Theme};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// How many steps the palette takes from one variant to the next.
pub const BLEND_STEPS: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Phase {
    Dawn,
    Day,
    Dusk,
    Night,
}

impl Phase {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Dawn => "dawn",
            Self::Day => "day",
            Self::Dusk => "dusk",
            Self::Night => "night",
        }
    }
}

/// When the palette passes from one phase to the next: from the first
/// minute of the day, up to the second, from the first phase to the other.
/// Between two passages the phase the earlier one ends in holds.
pub const SCHEDULE: [(u16, u16, Phase, Phase); 4] = [
    (5 * 60, 6 * 60, Phase::Night, Phase::Dawn),
    (7 * 60, 8 * 60 + 30, Phase::Dawn, Phase::Day),
    (17 * 60 + 30, 18 * 60 + 30, Phase::Day, Phase::Dusk),
    (19 * 60 + 30, 22 * 60 + 30, Phase::Dusk, Phase::Night),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Step {
    pub from: Phase,
    pub to: Phase,
    /// How many of the [`BLEND_STEPS`] toward `to` it has taken; zero, with
    /// `to` equal to `from`, while a phase holds.
    pub steps: u8,
}

impl Default for Step {
    fn default() -> Self {
        Self::DAY
    }
}

impl Step {
    pub const DAY: Self = Self::held(Phase::Day);

    const fn held(phase: Phase) -> Self {
        Self {
            from: phase,
            to: phase,
            steps: 0,
        }
    }

    /// The step the schedule shows at `hour:minute` local time.
    #[must_use]
    pub fn at(hour: u8, minute: u8) -> Self {
        let now = u16::from(hour.min(23)) * 60 + u16::from(minute.min(59));
        for (start, end, from, to) in SCHEDULE {
            if (start..end).contains(&now) {
                let steps = (now - start) * u16::from(BLEND_STEPS) / (end - start);
                // Below BLEND_STEPS, since `now` is before `end`.
                #[allow(clippy::cast_possible_truncation)]
                let steps = steps as u8;
                return if steps == 0 {
                    Self::held(from)
                } else {
                    Self { from, to, steps }
                };
            }
        }
        let ended = SCHEDULE
            .iter()
            .rev()
            .find(|(_, end, _, _)| *end <= now)
            .unwrap_or(&SCHEDULE[SCHEDULE.len() - 1]);
        Self::held(ended.3)
    }

    /// Every step the schedule can show: each phase held, and every step of
    /// every passage between them.
    #[must_use]
    pub fn all() -> Vec<Self> {
        let mut all: Vec<Self> = SCHEDULE
            .iter()
            .map(|(_, _, from, _)| Self::held(*from))
            .collect();
        for (_, _, from, to) in SCHEDULE {
            all.extend((1..BLEND_STEPS).map(|steps| Self { from, to, steps }));
        }
        all
    }

    #[must_use]
    pub fn label(self) -> String {
        if self.steps == 0 {
            self.from.name().to_owned()
        } else {
            format!(
                "{} {}/{BLEND_STEPS} toward {}",
                self.from.name(),
                self.steps,
                self.to.name()
            )
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Daylight {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dawn: Option<Variant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dusk: Option<Variant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub night: Option<Variant>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint: Option<Tint>,
    /// Roles set outright after the tint, written as the theme's palette
    /// is, family by family, naming only the roles the variant changes.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub palette: Map<String, Value>,
}

/// Every colour moved `strength` of the way toward `colour`'s hue, keeping
/// its own luminance: a dark ground stays as dark and a light text as light,
/// so the contrast between them holds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tint {
    pub colour: Color,
    /// From 0, no tint, to 1, every colour in the tint's own hue.
    pub strength: f64,
}

impl Variant {
    fn curtain_override(&self) -> Result<Option<Color>, String> {
        let Some(shell) = self.palette.get("shell") else {
            return Ok(None);
        };
        let Some(shell) = shell.as_object() else {
            return Err("sets shell to something other than a colour".into());
        };
        let Some(curtain) = shell.get("curtain") else {
            return Ok(None);
        };
        match curtain {
            Value::String(written) => Color::parse(written)
                .map(Some)
                .map_err(|_| format!("sets shell.curtain to {written:?}, which is no colour")),
            Value::Object(inner) if inner.is_empty() => Ok(None),
            _ => Err("sets shell.curtain to something other than a colour".into()),
        }
    }
}

impl Daylight {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.dawn.is_none() && self.dusk.is_none() && self.night.is_none()
    }

    fn variant(&self, phase: Phase) -> Option<&Variant> {
        match phase {
            Phase::Dawn => self.dawn.as_ref(),
            Phase::Day => None,
            Phase::Dusk => self.dusk.as_ref(),
            Phase::Night => self.night.as_ref(),
        }
    }

    /// First held daylight step whose `shell.curtain` is not opaque, if any.
    /// Tinting preserves alpha and blending interpolates it linearly, so opaque held phases
    /// guarantee every step is opaque and checking them in `SCHEDULE` order matches
    /// `Theme::daylight_steps`.
    pub(super) fn non_opaque_curtain(&self, base: Color) -> Result<Option<Step>, String> {
        if self.is_empty() {
            return Ok((base.alpha() != u8::MAX).then_some(Step::DAY));
        }
        for (_, _, phase, _) in SCHEDULE {
            let curtain = self
                .variant(phase)
                .map(Variant::curtain_override)
                .transpose()?
                .flatten()
                .unwrap_or(base);
            if curtain.alpha() != u8::MAX {
                return Ok(Some(Step::held(phase)));
            }
        }
        Ok(None)
    }

    /// Whether `theme`'s daylight can be drawn: a theme keeping its own
    /// accent, every tint's strength from 0 to 1, and every role a variant
    /// sets one its palette has, set to a colour.
    pub(super) fn validate(&self, theme: &Theme) -> Result<(), String> {
        if self.is_empty() {
            return Ok(());
        }
        if !theme.keeps_own_accent {
            return Err(
                "only a theme that keeps its own accent may change its colours with the time of day"
                    .into(),
            );
        }
        let roles = colours(theme);
        for phase in [Phase::Dawn, Phase::Dusk, Phase::Night] {
            let Some(variant) = self.variant(phase) else {
                continue;
            };
            if let Some(tint) = variant.tint {
                if !(0.0..=1.0).contains(&tint.strength) {
                    return Err(format!(
                        "its {} tint's strength is {}, outside 0 to 1",
                        phase.name(),
                        tint.strength
                    ));
                }
            }
            set_roles(&variant.palette)
                .map_err(|reason| format!("its {} palette {reason}", phase.name()))?
                .into_iter()
                .try_for_each(|(path, _)| {
                    if roles.contains_key(&path) {
                        Ok(())
                    } else {
                        Err(format!(
                            "its {} palette sets {path}, which no palette has",
                            phase.name()
                        ))
                    }
                })?;
        }
        Ok(())
    }
}

/// The roles a variant's palette sets, by their paths below `palette`.
fn set_roles(written: &Map<String, Value>) -> Result<BTreeMap<String, Color>, String> {
    fn gather(
        value: &Map<String, Value>,
        path: &str,
        found: &mut BTreeMap<String, Color>,
    ) -> Result<(), String> {
        for (key, value) in value {
            let path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            match value {
                Value::Object(inner) => gather(inner, &path, found)?,
                Value::String(written) => {
                    let colour = Color::parse(written)
                        .map_err(|_| format!("sets {path} to {written:?}, which is no colour"))?;
                    found.insert(path, colour);
                }
                _ => return Err(format!("sets {path} to something other than a colour")),
            }
        }
        Ok(())
    }
    let mut found = BTreeMap::new();
    gather(written, "", &mut found)?;
    Ok(found)
}

/// Roles whose hue carries meaning and which tinting leaves alone:
/// every family's warning, error, and success colours, their paired accent, and every distinct-set
/// colour.
fn keeping_their_hue() -> BTreeSet<&'static str> {
    statuses()
        .flat_map(|status| {
            [
                status.warning,
                status.error,
                status.success,
                Some(status.accent),
            ]
        })
        .flatten()
        .chain(distinct_sets().flat_map(|set| set.roles.iter().copied()))
        .collect()
}

fn linear(channel: f64) -> f64 {
    if channel <= 0.040_45 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

fn encoded(light: f64) -> f64 {
    let light = light.clamp(0.0, 1.0);
    if light <= 0.003_130_8 {
        light * 12.92
    } else {
        1.055 * light.powf(1.0 / 2.4) - 0.055
    }
}

fn light_of(colour: Color) -> [f64; 3] {
    colour
        .rgb_channels()
        .map(|channel| linear(f64::from(channel) / 255.0))
}

fn luminance_of(light: [f64; 3]) -> f64 {
    0.2126 * light[0] + 0.7152 * light[1] + 0.0722 * light[2]
}

fn byte_light() -> &'static [f64; 256] {
    static LIGHT: std::sync::OnceLock<[f64; 256]> = std::sync::OnceLock::new();
    LIGHT.get_or_init(|| {
        let mut table = [0.0; 256];
        for (byte, light) in (0..=u8::MAX).zip(table.iter_mut()) {
            *light = linear(f64::from(byte) / 255.0);
        }
        table
    })
}

/// Search +-2 around rounded bytes because simple byte rounding can drop a contrast pair below its
/// luminance floor.
fn colour_of(light: [f64; 3], alpha: u8, wanted: f64) -> Color {
    let table = byte_light();
    let target = light.map(|channel| encoded(channel) * 255.0);
    let span = |channel: f64| {
        // Within a byte's range: `encoded` clamps the light it is given.
        #[allow(clippy::cast_possible_truncation)]
        let middle = channel.round() as i32;
        (middle - 2).max(0)..=(middle + 2).min(255)
    };
    let mut best = ([0_u8; 3], f64::INFINITY, f64::INFINITY);
    for red in span(target[0]) {
        for green in span(target[1]) {
            for blue in span(target[2]) {
                let bytes = [red, green, blue];
                // Each lies in 0..=255.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let bytes = bytes.map(|byte| byte as u8);
                let off = (luminance_of(bytes.map(|byte| table[usize::from(byte)])) - wanted).abs();
                let apart: f64 = bytes
                    .iter()
                    .zip(target)
                    .map(|(byte, target)| (f64::from(*byte) - target).powi(2))
                    .sum();
                if off < best.1 - 1e-12 || ((off - best.1).abs() <= 1e-12 && apart < best.2) {
                    best = (bytes, off, apart);
                }
            }
        }
    }
    let [red, green, blue] = best.0;
    Color::rgba(red, green, blue, alpha)
}

#[must_use]
pub fn tinted(colour: Color, tint: Tint) -> Color {
    if tint.strength <= 0.0 {
        return colour;
    }
    let own = light_of(colour);
    let wanted = luminance_of(own);
    let toward = light_of(tint.colour);
    let mixed: [f64; 3] =
        std::array::from_fn(|index| own[index] + (toward[index] - own[index]) * tint.strength);
    let mixed_luminance = luminance_of(mixed);
    if mixed_luminance <= f64::EPSILON || wanted <= f64::EPSILON {
        return colour;
    }
    let mut light = mixed.map(|channel| channel * wanted / mixed_luminance);
    // A channel brighter than the display shows is drawn back toward the
    // grey of the same luminance, which keeps that luminance.
    let brightest = light.iter().copied().fold(0.0, f64::max);
    if brightest > 1.0 {
        let share = (1.0 - wanted) / (brightest - wanted);
        light = light.map(|channel| wanted + (channel - wanted) * share);
    }
    colour_of(light, colour.alpha(), wanted)
}

/// One role's colour at a phase, and the luminance it was meant to have:
/// its own for a colour the tint turned, which bytes can only come close
/// to, and that of the colour a variant set.
#[derive(Clone, Copy)]
struct Shown {
    colour: Color,
    luminance: f64,
}

impl Shown {
    fn of(colour: Color) -> Self {
        Self {
            colour,
            luminance: luminance_of(light_of(colour)),
        }
    }
}

/// `steps` of [`BLEND_STEPS`] of the way from `from` to `to`, mixed as
/// light and meant to have the luminance between theirs, so two colours
/// a tint turned from one keep its luminance at every step between them.
fn blended(from: Shown, to: Shown, steps: u8) -> Color {
    if from.colour == to.colour {
        return from.colour;
    }
    let share = f64::from(steps) / f64::from(BLEND_STEPS);
    let (from_light, to_light) = (light_of(from.colour), light_of(to.colour));
    let light = std::array::from_fn(|index| {
        from_light[index] + (to_light[index] - from_light[index]) * share
    });
    let alpha = f64::from(from.colour.alpha())
        + (f64::from(to.colour.alpha()) - f64::from(from.colour.alpha())) * share;
    // Between two bytes.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let alpha = alpha.round() as u8;
    let wanted = from.luminance + (to.luminance - from.luminance) * share;
    colour_of(light, alpha, wanted)
}

fn phase_colours(theme: &Theme, phase: Phase) -> Result<BTreeMap<String, Shown>, String> {
    let mut roles: BTreeMap<String, Shown> = colours(theme)
        .into_iter()
        .map(|(path, colour)| (path, Shown::of(colour)))
        .collect();
    let Some(variant) = theme.daylight.variant(phase) else {
        return Ok(roles);
    };
    if let Some(tint) = variant.tint {
        let keeping = keeping_their_hue();
        for (path, shown) in &mut roles {
            if !keeping.contains(path.as_str()) {
                shown.colour = tinted(shown.colour, tint);
            }
        }
    }
    for (path, colour) in set_roles(&variant.palette)? {
        let role = roles.get_mut(&path).ok_or_else(|| {
            format!(
                "its {} palette sets {path}, which no palette has",
                phase.name()
            )
        })?;
        *role = Shown::of(colour);
    }
    Ok(roles)
}

fn palette_with(palette: &Palette, roles: &BTreeMap<String, Color>) -> Result<Palette, String> {
    let mut written = serde_json::to_value(palette).map_err(|error| error.to_string())?;
    for (path, colour) in roles {
        let mut slot = &mut written;
        for key in path.split('.') {
            slot = slot
                .get_mut(key)
                .ok_or_else(|| format!("the palette has no {path}"))?;
        }
        *slot = Value::String(colour.hex());
    }
    serde_json::from_value(written).map_err(|error| error.to_string())
}

impl Theme {
    /// This theme as it is drawn at `step`: its palette turned toward the
    /// variants the step stands between, and no daylight left to turn, so
    /// a reader draws exactly this. A theme with no daylight is itself.
    pub fn at_daylight(mut self, step: Step) -> Result<Self, String> {
        if self.daylight.is_empty() {
            return Ok(self);
        }
        if step.from != Phase::Day || step.to != Phase::Day {
            let from = phase_colours(&self, step.from)?;
            let roles = if step.steps == 0 {
                from.into_iter()
                    .map(|(path, shown)| (path, shown.colour))
                    .collect()
            } else {
                let to = phase_colours(&self, step.to)?;
                from.into_iter()
                    .map(|(path, shown)| {
                        let toward = to.get(&path).copied().unwrap_or(shown);
                        (path, blended(shown, toward, step.steps))
                    })
                    .collect()
            };
            self.palette = palette_with(&self.palette, &roles)?;
        }
        self.daylight = Daylight::default();
        Ok(self)
    }

    pub fn daylight_steps(&self) -> Result<Vec<(Step, Self)>, String> {
        if self.daylight.is_empty() {
            return Ok(vec![(Step::DAY, self.clone())]);
        }
        Step::all()
            .into_iter()
            .map(|step| Ok((step, self.clone().at_daylight(step)?)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::{contrast_ratio, luminance};

    #[test]
    fn the_schedule_holds_each_phase_and_passes_between_them_in_steps() {
        assert_eq!(Step::at(0, 0), Step::held(Phase::Night));
        assert_eq!(Step::at(4, 59), Step::held(Phase::Night));
        assert_eq!(Step::at(5, 0), Step::held(Phase::Night));
        assert_eq!(
            Step::at(5, 30),
            Step {
                from: Phase::Night,
                to: Phase::Dawn,
                steps: 4
            }
        );
        assert_eq!(Step::at(6, 30), Step::held(Phase::Dawn));
        assert_eq!(Step::at(12, 0), Step::DAY);
        assert_eq!(Step::at(18, 59), Step::held(Phase::Dusk));
        assert_eq!(
            Step::at(22, 29),
            Step {
                from: Phase::Dusk,
                to: Phase::Night,
                steps: 7
            }
        );
        assert_eq!(Step::at(22, 30), Step::held(Phase::Night));
        assert_eq!(Step::at(23, 59), Step::held(Phase::Night));
    }

    #[test]
    fn every_minute_of_the_day_shows_a_step_the_checker_measures() {
        let all = Step::all();
        assert_eq!(all.len(), 4 + 4 * usize::from(BLEND_STEPS - 1));
        for hour in 0..24 {
            for minute in 0..60 {
                assert!(all.contains(&Step::at(hour, minute)), "{hour}:{minute}");
            }
        }
    }

    #[test]
    fn a_tint_keeps_every_colour_s_luminance_and_so_its_contrast() {
        let tint = Tint {
            colour: Color::rgb(0xff, 0x9a, 0x3c),
            strength: 0.6,
        };
        for colour in [
            Color::rgb(0x0b, 0x18, 0x27),
            Color::rgb(0x00, 0xb3, 0xce),
            Color::rgb(0xf4, 0xfb, 0xff),
            Color::rgb(0xe8, 0xe1, 0xd4),
            Color::rgb(0x20, 0x20, 0x20),
        ] {
            let shown = tinted(colour, tint);
            assert!(
                (luminance(shown.rgb_channels()) - luminance(colour.rgb_channels())).abs() < 0.01,
                "{} became {}",
                colour.hex(),
                shown.hex()
            );
        }
        let (ink, ground) = (Color::rgb(0xf4, 0xfb, 0xff), Color::rgb(0x0b, 0x18, 0x27));
        let before = contrast_ratio(ink.rgb_channels(), ground.rgb_channels());
        let after = contrast_ratio(
            tinted(ink, tint).rgb_channels(),
            tinted(ground, tint).rgb_channels(),
        );
        assert!((before - after).abs() / before < 0.03, "{before} {after}");
    }

    #[test]
    fn a_theme_without_daylight_is_drawn_the_same_at_every_hour() {
        let original = Theme::original();
        assert_eq!(
            original
                .clone()
                .at_daylight(Step::held(Phase::Night))
                .unwrap(),
            original
        );
        assert_eq!(original.daylight_steps().unwrap().len(), 1);
    }

    fn turning() -> Theme {
        let mut theme = super::super::named("paper").expect("Paper ships");
        theme.daylight = serde_json::from_value(serde_json::json!({
            "night": {
                "tint": { "colour": "#ffb060", "strength": 0.5 },
                "palette": { "shell": { "desktop_background": "#3a2a1a" } }
            }
        }))
        .unwrap();
        theme
    }

    #[test]
    fn a_variant_turns_the_palette_and_steps_toward_it() {
        let theme = turning();
        theme.daylight.validate(&theme).unwrap();
        let day = theme.palette.shell.desktop_background;
        let night = theme.clone().at_daylight(Step::held(Phase::Night)).unwrap();
        assert_eq!(
            night.palette.shell.desktop_background,
            Color::rgb(0x3a, 0x2a, 0x1a)
        );
        assert!(night.daylight.is_empty());
        let halfway = theme
            .clone()
            .at_daylight(Step {
                from: Phase::Dusk,
                to: Phase::Night,
                steps: 4,
            })
            .unwrap();
        let between = halfway.palette.shell.desktop_background;
        assert_ne!(between, day);
        assert_ne!(between, night.palette.shell.desktop_background);
        assert_eq!(
            theme.clone().at_daylight(Step::DAY).unwrap().palette,
            theme.palette
        );
    }

    #[test]
    fn a_status_colour_keeps_its_hue_through_a_tint() {
        let theme = turning();
        let night = theme.clone().at_daylight(Step::held(Phase::Night)).unwrap();
        assert_eq!(
            night.palette.shell.status.error,
            theme.palette.shell.status.error
        );
        assert_ne!(night.palette.shell.text, theme.palette.shell.text);
    }

    #[test]
    fn a_variant_naming_an_unknown_role_or_a_wild_strength_is_refused() {
        let mut theme = turning();
        theme.daylight.night.as_mut().unwrap().palette =
            serde_json::from_value(serde_json::json!({ "shell": { "hologram": "#ffffff" } }))
                .unwrap();
        assert!(theme
            .daylight
            .validate(&theme)
            .unwrap_err()
            .contains("hologram"));
        let mut theme = turning();
        theme
            .daylight
            .night
            .as_mut()
            .unwrap()
            .tint
            .as_mut()
            .unwrap()
            .strength = 1.5;
        assert!(theme.daylight.validate(&theme).is_err());
        let mut theme = turning();
        theme.keeps_own_accent = false;
        assert!(theme.daylight.validate(&theme).is_err());
    }

    #[test]
    fn the_checker_measures_every_step_and_names_the_one_that_falls_short() {
        let mut theme = turning();
        // A night pointer outlined in its own fill, which high contrast
        // leaves as the theme draws it.
        theme.daylight.night.as_mut().unwrap().palette = serde_json::from_value(
            serde_json::json!({ "shell": { "pointer_outline": "#1c1915" } }),
        )
        .unwrap();
        let problems = super::super::readability::high_contrast_problems(
            &theme.resolved(crate::appearance::Accent::ORIGINAL),
        );
        assert!(
            problems
                .iter()
                .any(|problem| problem.starts_with("At night: ")),
            "{problems:?}"
        );
        assert!(
            !problems
                .iter()
                .any(|problem| problem.starts_with("At day: ")),
            "{problems:?}"
        );
    }

    #[test]
    fn fast_opaque_curtain_check_matches_daylight_steps() {
        let first_via_steps = |theme: &Theme| -> Option<Step> {
            theme
                .daylight_steps()
                .expect("valid daylight steps")
                .into_iter()
                .find(|(_, shown)| shown.palette.shell.curtain.alpha() != u8::MAX)
                .map(|(step, _)| step)
        };

        for shipped in super::super::SHIPPED {
            let theme = Theme::parse(shipped.file).expect("shipped theme parses");
            assert_eq!(
                theme
                    .daylight
                    .non_opaque_curtain(theme.palette.shell.curtain),
                Ok(None),
                "{}",
                shipped.name
            );
        }

        let mut plain = Theme::original();
        plain.palette.shell.curtain = Color::rgba(0x10, 0x20, 0x30, 0x80);
        assert_eq!(
            plain
                .daylight
                .non_opaque_curtain(plain.palette.shell.curtain),
            Ok(first_via_steps(&plain))
        );
        assert_eq!(
            plain
                .daylight
                .non_opaque_curtain(plain.palette.shell.curtain),
            Ok(Some(Step::DAY))
        );

        let mut base_translucent = turning();
        base_translucent.palette.shell.curtain = Color::rgba(0x10, 0x20, 0x30, 0x80);
        assert_eq!(
            base_translucent
                .daylight
                .non_opaque_curtain(base_translucent.palette.shell.curtain),
            Ok(first_via_steps(&base_translucent))
        );
        assert_eq!(
            base_translucent
                .daylight
                .non_opaque_curtain(base_translucent.palette.shell.curtain),
            Ok(Some(Step::held(Phase::Night)))
        );

        let mut opaque_night_only = base_translucent.clone();
        opaque_night_only.daylight.night.as_mut().unwrap().palette =
            serde_json::from_value(serde_json::json!({ "shell": { "curtain": "#102030" } }))
                .unwrap();
        assert_eq!(
            opaque_night_only
                .daylight
                .non_opaque_curtain(opaque_night_only.palette.shell.curtain),
            Ok(first_via_steps(&opaque_night_only))
        );
        assert_eq!(
            opaque_night_only
                .daylight
                .non_opaque_curtain(opaque_night_only.palette.shell.curtain),
            Ok(Some(Step::held(Phase::Dawn)))
        );

        let mut dusk_translucent = turning();
        dusk_translucent.daylight.dusk = Some(
            serde_json::from_value(serde_json::json!({
                "palette": { "shell": { "curtain": "#102030cc" } }
            }))
            .unwrap(),
        );
        assert_eq!(
            dusk_translucent
                .daylight
                .non_opaque_curtain(dusk_translucent.palette.shell.curtain),
            Ok(first_via_steps(&dusk_translucent))
        );
        assert_eq!(
            dusk_translucent
                .daylight
                .non_opaque_curtain(dusk_translucent.palette.shell.curtain),
            Ok(Some(Step::held(Phase::Dusk)))
        );
        let refusal = dusk_translucent
            .validate()
            .expect_err("translucent dusk curtain must be refused");
        assert!(
            refusal.contains("shell.curtain must be opaque (at dusk)"),
            "{refusal}"
        );
    }

    #[test]
    fn daylight_syncs_bundle_living_background_desktop_colour_uniforms() {
        use super::super::{
            BundleFonts, BundleMaterial, BundleMaterialRole, ThemeBundleSpec, BUNDLE_SCHEMA,
        };
        let mut theme = turning();
        theme.daylight.night.as_mut().unwrap().palette = serde_json::from_value(
            serde_json::json!({ "shell": { "desktop_background": "#102030" } }),
        )
        .unwrap();
        let hash = "a".repeat(64);
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: vec![
                BundleMaterial {
                    id: "living-bg".into(),
                    role: BundleMaterialRole::LivingBackground,
                    wgsl_path: "materials/bg.wgsl".into(),
                    sha256: hash.clone(),
                    ping_pong_id: None,
                    ping_pong_format: None,
                    ping_pong_scale: None,
                    read_ping_pong_id: None,
                    quality_cost: 2,
                    kept_under_reduce_motion: true,
                    uniforms: [0.25; 16],
                    uses_clock: false,
                    uses_pointer: false,
                    uses_rain: false,
                    reads_screen: false,
                },
                BundleMaterial {
                    id: "surface".into(),
                    role: BundleMaterialRole::SurfaceMaterial,
                    wgsl_path: "materials/surface.wgsl".into(),
                    sha256: hash,
                    ping_pong_id: None,
                    ping_pong_format: None,
                    ping_pong_scale: None,
                    read_ping_pong_id: None,
                    quality_cost: 1,
                    kept_under_reduce_motion: true,
                    uniforms: [0.5; 16],
                    uses_clock: false,
                    uses_pointer: false,
                    uses_rain: false,
                    reads_screen: false,
                },
            ],
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        });

        let night = theme
            .at_daylight(Step::held(Phase::Night))
            .expect("daylight applies");
        let bundle = night.bundle.as_ref().expect("bundle kept");
        // Engine passes desktop_background via mp.base_color rather than overwriting author uniforms.
        assert_eq!(bundle.materials[0].uniforms, [0.25; 16]);
        assert_eq!(bundle.materials[1].uniforms, [0.5; 16]);
    }
}
