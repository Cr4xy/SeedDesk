//! The shadows that lift one surface above another.

use super::{forms, mutator, settings, shell, widgets, Color};
use serde::{Deserialize, Serialize};

/// One shadow a raised surface casts, in logical pixels at the designed text
/// size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shadow {
    /// How far the shadow falls right of and below the surface.
    pub offset: [i32; 2],
    /// How far it fades out past its edge.
    pub blur: i32,
    /// How far it reaches past the surface before it starts to fade.
    pub spread: i32,
    pub color: Color,
}

impl Shadow {
    pub const NONE: Self = Self {
        offset: [0, 0],
        blur: 0,
        spread: 0,
        color: Color::TRANSPARENT,
    };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Elevation {
    pub shell: shell::ShellElevation,
    pub widgets: widgets::WidgetElevation,
    pub forms: forms::FormElevation,
    pub settings: settings::SettingsElevation,
    pub mutator: mutator::MutatorElevation,
}

impl Elevation {
    pub const ORIGINAL: Self = Self {
        shell: shell::ShellElevation::ORIGINAL,
        widgets: widgets::WidgetElevation::ORIGINAL,
        forms: forms::FormElevation::ORIGINAL,
        settings: settings::SettingsElevation::ORIGINAL,
        mutator: mutator::MutatorElevation::ORIGINAL,
    };
}
