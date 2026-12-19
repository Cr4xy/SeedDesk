//! The roles a person's accent colour takes over, and the shades one chosen
//! colour gives them in a theme.

use super::super::{contrast_ratio, AccentPalette, Role};
use super::{readability, Color, Scheme, Theme};
use serde::{Deserialize, Deserializer, Serialize};

/// The text a dark theme writes on a control filled with a chosen accent.
pub(crate) const DARK_ON_ACCENT: u32 = 0xff11151b;
/// The text a light theme writes on a control filled with a chosen accent.
pub(crate) const LIGHT_ON_ACCENT: u32 = 0xffffffff;

/// Six override colours for marks, focus rings, selections, and lit controls; all six must appear
/// in theme JSON (null keeps each surface's own colour, preserving Original's varied greens), and
/// chosen_on sets all six unless keeps_own_accent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccentRoles {
    #[serde(deserialize_with = "written")]
    pub accent: Option<Color>,
    #[serde(deserialize_with = "written")]
    pub focus: Option<Color>,
    #[serde(deserialize_with = "written")]
    pub selection: Option<Color>,
    #[serde(deserialize_with = "written")]
    pub active_control: Option<Color>,
    #[serde(deserialize_with = "written")]
    pub pressed_control: Option<Color>,
    #[serde(deserialize_with = "written")]
    pub on_accent: Option<Color>,
}

/// Required so serde rejects omitted keys instead of treating absent Option fields as null.
fn written<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Color>, D::Error> {
    Option::<Color>::deserialize(deserializer)
}

impl AccentRoles {
    /// Every surface keeps its own colours.
    pub const NONE: Self = Self {
        accent: None,
        focus: None,
        selection: None,
        active_control: None,
        pressed_control: None,
        on_accent: None,
    };

    /// The shades one chosen colour gives every accent-type role in
    /// Original, as SeedDesk has always derived them.
    #[must_use]
    pub fn chosen(rgb: [u8; 3]) -> Self {
        Self::chosen_on(rgb, readability::original_ground())
    }

    #[must_use]
    pub fn chosen_on(rgb: [u8; 3], ground: &AccentGround) -> Self {
        let palette = AccentPalette::on(rgb, ground);
        Self {
            accent: Some(Color::from_argb(palette.accent)),
            focus: Some(Color::from_argb(palette.accent)),
            selection: Some(Color::from_argb(palette.selection)),
            active_control: Some(Color::from_argb(palette.active_control)),
            pressed_control: Some(Color::from_argb(palette.pressed_control)),
            on_accent: Some(Color::from_argb(palette.on_accent)),
        }
    }

    /// The colour `role` takes, or nothing when each surface keeps its own.
    /// Backgrounds, surfaces and text are never an accent's.
    #[must_use]
    pub const fn role(&self, role: Role) -> Option<Color> {
        match role {
            Role::Accent => self.accent,
            Role::Focus => self.focus,
            Role::Selection => self.selection,
            Role::ActiveControl => self.active_control,
            Role::PressedControl => self.pressed_control,
            Role::OnAccent => self.on_accent,
            Role::Background | Role::Surface | Role::Text | Role::MutedText => None,
        }
    }

    /// What a surface that drew `original` for `role` draws now: the role's
    /// colour at the original's own opacity, or the original itself.
    #[must_use]
    pub fn recolor(&self, original: Color, role: Role) -> Color {
        self.role(role)
            .map_or(original, |colour| colour.with_alpha(original.alpha()))
    }
}

/// Contrast constraints (from readability pairs) that lift accent marks and adjust tints for a
/// theme's Scheme; shades move only as far as scheme bounds and pairs require, preserving
/// Original's exact legacy shades.
#[derive(Clone, Debug, PartialEq)]
pub struct AccentGround {
    pub scheme: Scheme,
    /// Every surface a mark or a text in the accent stands on, as it shows
    /// there, with the ratio the mark or text needs on it.
    pub marked: Vec<(Color, f64)>,
    /// Every colour drawn over the selection tint, with the ratio it needs.
    pub over_selection: Vec<(Color, f64)>,
    /// Every colour drawn over a lit control, with the ratio it needs.
    pub over_active_controls: Vec<(Color, f64)>,
    pub over_pressed_controls: Vec<(Color, f64)>,
    /// The ratio each text or mark drawn in the accent itself needs on the
    /// selection tint, the lit controls and the pressed ones: the tints are
    /// moved until the accent derived from the same colour reads on them.
    pub accent_over_selection: Vec<f64>,
    pub accent_over_active_controls: Vec<f64>,
    pub accent_over_pressed_controls: Vec<f64>,
}

impl AccentGround {
    #[must_use]
    pub fn of(theme: &Theme) -> Self {
        readability::accent_ground(theme)
    }

    pub(crate) fn marks_with(&self, colour: [u8; 3]) -> bool {
        self.marked
            .iter()
            .all(|(surface, ratio)| contrast_ratio(colour, surface.rgb_channels()) >= *ratio)
    }

    pub(crate) fn reads_over(over: &[(Color, f64)], colour: [u8; 3]) -> bool {
        over.iter()
            .all(|(text, ratio)| contrast_ratio(text.over(colour), colour) >= *ratio)
    }
}
