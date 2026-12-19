//! How a theme cuts its corners and how heavy its edges are.

use super::{forms, mutator, settings, shell, widgets};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CornerStyle {
    #[default]
    Round,
    Cut,
    /// A concave quarter-circle carved inward from each corner, like a
    /// Gothic or Art-Nouveau architectural plaque.
    Scoop,
    /// No corner at all, whatever the radius says.
    Square,
}

/// A family's corner radii, smallest to largest, in logical pixels at the
/// designed text size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RadiusScale {
    pub small: i32,
    pub medium: i32,
    pub large: i32,
}

impl RadiusScale {
    pub const SQUARE: Self = Self {
        small: 0,
        medium: 0,
        large: 0,
    };
}

pub const CUT_PERCENT: std::ops::RangeInclusive<i32> = 25..=100;

/// Per-family corner, edge, and focus-ring geometry; radii stay fixed regardless of corners so
/// corner style and cut depth change independently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shape {
    /// How every rounded corner is drawn. Original rounds the corners its
    /// radii ask for; its shell asks for none.
    pub corners: CornerStyle,
    /// Cut-corner inset along each side as a percentage (25..=100) of the radius, read only by Cut
    /// corners. Around 60% matches a round corner's diagonal depth so themes can switch to Cut
    /// without resizing radii.
    pub cut_percent: i32,
    pub shell: shell::ShellShape,
    pub widgets: widgets::WidgetShape,
    pub forms: forms::FormShape,
    pub settings: settings::SettingsShape,
    pub mutator: mutator::MutatorShape,
}

impl Shape {
    pub const ORIGINAL: Self = Self {
        corners: CornerStyle::Round,
        cut_percent: 60,
        shell: shell::ShellShape::ORIGINAL,
        widgets: widgets::WidgetShape::ORIGINAL,
        forms: forms::FormShape::ORIGINAL,
        settings: settings::SettingsShape::ORIGINAL,
        mutator: mutator::MutatorShape::ORIGINAL,
    };
}

impl Shape {
    #[must_use]
    pub fn cut_fraction(&self) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let percent = self
            .cut_percent
            .clamp(*CUT_PERCENT.start(), *CUT_PERCENT.end()) as f32;
        percent / 100.0
    }

    pub fn validate(&self) -> Result<(), String> {
        if CUT_PERCENT.contains(&self.cut_percent) {
            Ok(())
        } else {
            Err(format!(
                "a cut corner reaches {} percent of its radius, outside {} to {}",
                self.cut_percent,
                CUT_PERCENT.start(),
                CUT_PERCENT.end()
            ))
        }
    }
}
