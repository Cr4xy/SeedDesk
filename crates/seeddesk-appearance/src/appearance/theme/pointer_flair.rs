//! Purely decorative pointer effects (burst, trail, reticle) in literal theme colours, suppressed
//! under Reduce motion, high contrast, or Screen effects off.
//! All fields are optional for older theme compatibility, and unknown style names draw nothing
//! without failing theme parsing.

use super::motion::Transition;
use super::Color;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Capped so the disc stays below WCAG 2.3.1's general-flash area threshold under rapid clicks.
pub const MAX_CLICK_RADIUS: f32 = 64.0;
/// The most a burst may start larger than its radius, closing in on it.
pub const MAX_CLICK_START: f32 = 2.0;
/// The narrowest a burst may be drawn, so that it reads as a mark at all.
pub const MIN_CLICK_RADIUS: f32 = 4.0;
/// The heaviest line a burst, trail or reticle may be drawn in, in logical
/// pixels.
pub const MAX_LINE: f32 = 12.0;
pub const MIN_LINE: f32 = 0.5;
pub const MAX_CLICK_MS: u32 = 1_000;
pub const MAX_TRAIL_MS: u32 = 800;
/// The shortest; below it no trail is seen behind a pointer at all.
pub const MIN_TRAIL_MS: u32 = 40;
pub const MAX_TRAIL_WIDTH: f32 = 16.0;
pub const MAX_RETICLE_ARM: f32 = 32.0;
pub const MAX_RETICLE_GAP: f32 = 16.0;
pub const MAX_RETICLE_MS: u32 = 400;
pub const MAX_RETICLE_LINE: f32 = 6.0;

pub mod click_styles {
    pub const RING: &str = "ring";
    /// A drop of ink landing: a disc spreading under a darker rim.
    pub const DROP: &str = "drop";
    pub const BLOOM: &str = "bloom";
    /// A targeting ring: a ring with four ticks closing in on the press.
    pub const TARGET: &str = "target";
    /// A faceted stained-glass diamond starburst with concentric crystal lozenges.
    pub const PRISM: &str = "prism";
    pub const ALL: [&str; 5] = [RING, DROP, BLOOM, TARGET, PRISM];
}

pub mod trail_styles {
    /// Wet ink left behind, thinning as it dries.
    pub const INK: &str = "ink";
    pub const STREAK: &str = "streak";
    pub const SPARKLES: &str = "sparkles";
    /// Faceted stained-glass diamond prisms glittering along the pointer's wake.
    pub const PRISM: &str = "prism";
    pub const ALL: [&str; 4] = [INK, STREAK, SPARKLES, PRISM];
}

pub mod reticle_styles {
    pub const BRACKETS: &str = "brackets";
    /// Four bevelled Gothic corner clasps crowned with diamond jewel pips.
    pub const PRISM: &str = "prism";
    pub const ALL: [&str; 2] = [BRACKETS, PRISM];
}

#[must_use]
pub fn draws(style: &str, known: &[&str]) -> bool {
    known.contains(&style)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Click {
    pub style: Cow<'static, str>,
    pub colour: Color,
    /// How far it spreads from the press, in logical pixels.
    pub radius: f32,
    /// How heavy its line is, in logical pixels.
    pub width: f32,
    /// How large it starts, as a share of its radius: below one it spreads
    /// out to its radius, above one it closes in on it.
    pub start: f32,
    pub spread: Transition,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trail {
    pub style: Cow<'static, str>,
    pub colour: Color,
    /// How wide it is at the pointer, in logical pixels.
    pub width: f32,
    /// How long each point of it stays behind the pointer.
    pub fade_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reticle {
    pub style: Cow<'static, str>,
    pub colour: Color,
    /// How far each bracket reaches along the control's edges.
    pub arm: f32,
    pub width: f32,
    /// How far outside the control it stands once it has closed.
    pub gap: f32,
    /// How it travels from one control to the next and closes on it; `null`
    /// to jump.
    #[serde(default, deserialize_with = "Option::deserialize")]
    pub snap: Option<Transition>,
}

fn within(value: f32, low: f32, high: f32) -> bool {
    value.is_finite() && (low..=high).contains(&value)
}

fn opaque_enough(colour: Color, what: &str) -> Result<(), String> {
    if colour.alpha() == 0 {
        return Err(format!("its pointer's {what} colour draws nothing"));
    }
    Ok(())
}

impl Click {
    pub fn validate(&self) -> Result<(), String> {
        if self.style.trim().is_empty() {
            return Err("its pointer's click needs a style".into());
        }
        opaque_enough(self.colour, "click")?;
        if !within(self.start, 0.05, MAX_CLICK_START) {
            return Err(format!(
                "its pointer's click must start at 0.05 to {MAX_CLICK_START} of its radius"
            ));
        }
        if !within(
            self.radius * self.widest_share(),
            MIN_CLICK_RADIUS,
            MAX_CLICK_RADIUS,
        ) {
            return Err(format!(
                "its pointer's click must reach {MIN_CLICK_RADIUS} to {MAX_CLICK_RADIUS} pixels \
                 at its widest"
            ));
        }
        if !within(self.width, MIN_LINE, MAX_LINE) {
            return Err(format!(
                "its pointer's click line must be {MIN_LINE} to {MAX_LINE} pixels"
            ));
        }
        self.spread
            .validate(MAX_CLICK_MS)
            .map_err(|reason| format!("its pointer's click spread {reason}"))
    }
}

impl Click {
    #[must_use]
    pub fn share_at(&self, fraction: f32) -> f32 {
        self.start + (1.0 - self.start) * self.spread.easing.apply(fraction)
    }

    /// The widest share of its radius the burst ever stands at, overshoot
    /// included: where it starts, where it ends, or past either where its
    /// curve swings beyond them.
    #[must_use]
    pub fn widest_share(&self) -> f32 {
        (0..=64)
            .map(|step| self.share_at(step as f32 / 64.0))
            .fold(self.start.max(1.0), f32::max)
    }
}

impl Trail {
    pub fn validate(&self) -> Result<(), String> {
        if self.style.trim().is_empty() {
            return Err("its pointer's trail needs a style".into());
        }
        opaque_enough(self.colour, "trail")?;
        if !within(self.width, MIN_LINE, MAX_TRAIL_WIDTH) {
            return Err(format!(
                "its pointer's trail must be {MIN_LINE} to {MAX_TRAIL_WIDTH} pixels wide"
            ));
        }
        if !(MIN_TRAIL_MS..=MAX_TRAIL_MS).contains(&self.fade_ms) {
            return Err(format!(
                "its pointer's trail must fade over {MIN_TRAIL_MS} to {MAX_TRAIL_MS} milliseconds"
            ));
        }
        Ok(())
    }

    #[must_use]
    pub const fn fade_micros(&self) -> u64 {
        self.fade_ms as u64 * 1_000
    }
}

impl Reticle {
    pub fn validate(&self) -> Result<(), String> {
        if self.style.trim().is_empty() {
            return Err("its pointer's reticle needs a style".into());
        }
        opaque_enough(self.colour, "reticle")?;
        if !within(self.arm, 2.0, MAX_RETICLE_ARM) {
            return Err(format!(
                "its pointer's reticle arms must reach 2 to {MAX_RETICLE_ARM} pixels"
            ));
        }
        if !within(self.width, MIN_LINE, MAX_RETICLE_LINE) {
            return Err(format!(
                "its pointer's reticle line must be {MIN_LINE} to {MAX_RETICLE_LINE} pixels"
            ));
        }
        if !within(self.gap, 0.0, MAX_RETICLE_GAP) {
            return Err(format!(
                "its pointer's reticle must stand 0 to {MAX_RETICLE_GAP} pixels outside"
            ));
        }
        if let Some(snap) = self.snap {
            snap.validate(MAX_RETICLE_MS)
                .map_err(|reason| format!("its pointer's reticle snap {reason}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::theme::motion::{Curve, Easing};

    fn spread(duration_ms: u32) -> Transition {
        Transition {
            duration_ms,
            easing: Easing::Curve(Curve::EaseOutCubic),
        }
    }

    fn click() -> Click {
        Click {
            style: Cow::Borrowed(click_styles::RING),
            colour: Color::rgba(0, 200, 255, 200),
            radius: 24.0,
            width: 2.0,
            start: 0.2,
            spread: spread(400),
        }
    }

    #[test]
    fn a_burst_wider_than_a_flash_may_cover_is_refused() {
        assert!(click().validate().is_ok());
        let mut wide = click();
        wide.radius = MAX_CLICK_RADIUS + 1.0;
        assert!(wide.validate().unwrap_err().contains("widest"));
        let mut closing = click();
        closing.start = 2.0;
        closing.radius = MAX_CLICK_RADIUS / 2.0 + 1.0;
        assert!(
            closing.validate().is_err(),
            "a closing burst is measured where it starts"
        );
        let mut overshooting = click();
        overshooting.radius = 50.0;
        overshooting.spread.easing = Easing::CubicBezier([0.3, 2.5, 0.6, 1.0]);
        assert!(
            overshooting.validate().is_err(),
            "a burst is measured at the widest its curve swings it"
        );
        let mut slow = click();
        slow.spread = spread(MAX_CLICK_MS + 1);
        assert!(slow.validate().is_err());
        let mut invisible = click();
        invisible.colour = Color::TRANSPARENT;
        assert!(invisible.validate().is_err());
    }

    #[test]
    fn a_trail_and_a_reticle_stay_within_their_bounds() {
        let trail = Trail {
            style: Cow::Borrowed(trail_styles::INK),
            colour: Color::rgb(20, 20, 20),
            width: 3.0,
            fade_ms: 300,
        };
        assert!(trail.validate().is_ok());
        assert!(Trail {
            fade_ms: MAX_TRAIL_MS + 1,
            ..trail.clone()
        }
        .validate()
        .is_err());
        assert!(Trail {
            width: f32::NAN,
            ..trail
        }
        .validate()
        .is_err());
        let reticle = Reticle {
            style: Cow::Borrowed(reticle_styles::BRACKETS),
            colour: Color::rgb(0, 255, 255),
            arm: 6.0,
            width: 1.5,
            gap: 3.0,
            snap: Some(spread(120)),
        };
        assert!(reticle.validate().is_ok());
        assert!(Reticle {
            snap: Some(spread(MAX_RETICLE_MS + 1)),
            ..reticle.clone()
        }
        .validate()
        .is_err());
        assert!(Reticle {
            gap: MAX_RETICLE_GAP + 1.0,
            ..reticle
        }
        .validate()
        .is_err());
    }

    #[test]
    fn an_unknown_style_reads_and_draws_nothing() {
        let written = r##"{ "style": "fireworks", "colour": "#ff8800cc", "radius": 20,
            "width": 2, "start": 0.3, "spread": { "duration_ms": 300, "easing": "linear" } }"##;
        let click: Click = serde_json::from_str(written).expect("an unknown style still reads");
        assert!(click.validate().is_ok());
        assert!(!draws(&click.style, &click_styles::ALL));
    }
}
