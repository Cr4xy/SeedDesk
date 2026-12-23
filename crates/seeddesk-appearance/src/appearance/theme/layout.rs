//! Where a theme puts the parts of a window's title bar and of the desktop's bar: which end the
//! window buttons stand at and in what order, where the window's name is set, which side of the
//! name a title bar's art keeps its room on, and the order of the bar's three sections.
//!
//! A layout only rearranges. Every window button and every section of the bar is always there, each
//! exactly once, so no theme can take away a way to close a window, open the Menu or reach the
//! clock and the status controls. A surface held to SeedDesk's own appearance lays itself out as
//! Original does, because it is drawn and hit-tested by Original's theme.

use serde::{Deserialize, Serialize};

/// How a theme arranges the shell. Original's is [`ShellLayout::ORIGINAL`], which a theme file
/// leaves out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShellLayout {
    #[serde(skip_serializing_if = "TitleBarLayout::is_original")]
    pub title_bar: TitleBarLayout,
    #[serde(skip_serializing_if = "BarLayout::is_original")]
    pub bar: BarLayout,
}

impl ShellLayout {
    pub const ORIGINAL: Self = Self {
        title_bar: TitleBarLayout::ORIGINAL,
        bar: BarLayout::ORIGINAL,
    };

    #[must_use]
    pub fn is_original(&self) -> bool {
        *self == Self::ORIGINAL
    }

    /// Refuses a layout that leaves out or repeats a window button or a section of the bar.
    pub fn validate(&self) -> Result<(), String> {
        self.title_bar.validate()?;
        self.bar.validate()
    }
}

/// Which end of a window's title bar something stands at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    #[default]
    Right,
}

/// A window button on a title bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleButton {
    Minimise,
    /// Maximises a window, or restores one that is maximised.
    Maximise,
    Close,
}

impl TitleButton {
    pub const ALL: [Self; 3] = [Self::Minimise, Self::Maximise, Self::Close];
}

/// Where a window's name is set in the room its title bar leaves it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleAlign {
    #[default]
    Left,
    /// Over the middle of the whole bar where the name fits there, else as near it as it fits.
    Center,
    Right,
}

/// Which end of the name's room a title bar's art keeps its own room at: the one beside the
/// buttons, or the other one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtSide {
    #[default]
    Buttons,
    Opposite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TitleBarLayout {
    /// Which end of the bar the window buttons stand at.
    #[serde(skip_serializing_if = "is_default")]
    pub buttons_side: Side,
    /// The buttons from left to right, each exactly once.
    #[serde(skip_serializing_if = "is_original_buttons")]
    pub button_order: [TitleButton; 3],
    #[serde(skip_serializing_if = "is_default")]
    pub title_align: TitleAlign,
    #[serde(skip_serializing_if = "is_default")]
    pub art_side: ArtSide,
}

impl Default for TitleBarLayout {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

impl TitleBarLayout {
    pub const ORIGINAL: Self = Self {
        buttons_side: Side::Right,
        button_order: TitleButton::ALL,
        title_align: TitleAlign::Left,
        art_side: ArtSide::Buttons,
    };

    #[must_use]
    pub fn is_original(&self) -> bool {
        *self == Self::ORIGINAL
    }

    pub fn validate(&self) -> Result<(), String> {
        exactly_once(&self.button_order, &TitleButton::ALL).map_err(|_| {
            "its title bars need the minimise, maximise and close buttons, each once".into()
        })
    }

    /// Whether the art's room stands at the left end of the name's room.
    #[must_use]
    pub fn art_at_left(&self) -> bool {
        (self.buttons_side == Side::Left) == (self.art_side == ArtSide::Buttons)
    }
}

/// A section of the desktop's bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarSection {
    /// The Menu button and the desktop switcher beside it.
    Launcher,
    /// The buttons of the programs and windows.
    Windows,
    /// The recording readout, the tray, the system status, the frame rate and the clock.
    Status,
}

impl BarSection {
    pub const ALL: [Self; 3] = [Self::Launcher, Self::Windows, Self::Status];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BarLayout {
    /// The sections from where the bar starts, its left end or its top, each exactly once.
    pub section_order: [BarSection; 3],
}

impl Default for BarLayout {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

impl BarLayout {
    pub const ORIGINAL: Self = Self {
        section_order: BarSection::ALL,
    };

    #[must_use]
    pub fn is_original(&self) -> bool {
        *self == Self::ORIGINAL
    }

    pub fn validate(&self) -> Result<(), String> {
        exactly_once(&self.section_order, &BarSection::ALL).map_err(|_| {
            "its bar needs the launcher, the window buttons and the status section, each once"
                .into()
        })
    }

    /// Where `section` stands, counted from the start of the bar.
    #[must_use]
    pub fn position(&self, section: BarSection) -> usize {
        self.section_order
            .iter()
            .position(|placed| *placed == section)
            .unwrap_or_else(|| {
                BarSection::ALL
                    .iter()
                    .position(|placed| *placed == section)
                    .unwrap_or(0)
            })
    }
}

/// Answers with the first of `all` that `order` does not hold; with three places for three things,
/// any one left out means another is repeated.
fn exactly_once<T: Copy + PartialEq>(order: &[T; 3], all: &[T; 3]) -> Result<(), T> {
    match all.iter().find(|wanted| !order.contains(wanted)) {
        Some(missing) => Err(*missing),
        None => Ok(()),
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn is_original_buttons(order: &[TitleButton; 3]) -> bool {
    *order == TitleButton::ALL
}
