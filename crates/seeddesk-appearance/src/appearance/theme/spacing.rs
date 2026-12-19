//! The distances each family lays itself out by.

use super::{forms, mutator, settings, shell, widgets};
use serde::{Deserialize, Serialize};

/// Spacing scales in logical pixels at the designed text size; surfaces scale each value by text
/// size via appearance::metric so themes control roominess independently of user scale.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spacing {
    pub shell: shell::ShellSpacing,
    pub widgets: widgets::WidgetSpacing,
    pub forms: forms::FormSpacing,
    pub settings: settings::SettingsSpacing,
    pub mutator: mutator::MutatorSpacing,
}

impl Spacing {
    pub const ORIGINAL: Self = Self {
        shell: shell::ShellSpacing::ORIGINAL,
        widgets: widgets::WidgetSpacing::ORIGINAL,
        forms: forms::FormSpacing::ORIGINAL,
        settings: settings::SettingsSpacing::ORIGINAL,
        mutator: mutator::MutatorSpacing::ORIGINAL,
    };
}
