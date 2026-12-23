//! SeedDesk's persistent appearance contract.
//!
//! The generation is the writer. Clients adopt whole committed snapshots at
//! event boundaries; drawing and hit testing never read the filesystem.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{cell::Cell, cell::RefCell, collections::BTreeMap, path::PathBuf, sync::Arc};

pub mod service;
mod store;
pub use seeddesk_ui_contract::background::{Background, Image, Placement, MAX_IMAGE_PIXELS};
pub use store::{Client, LoadError, ShownDaylight, Store};
pub mod icon_set;
pub mod investigation;
pub mod motion;
pub mod pointer_comet;
pub mod pointer_companion;
pub mod pointer_dizzy;
pub mod pointer_sleep;
pub mod pointer_swing;
pub mod skin;
pub mod theme;
pub mod typing_sparks;
pub mod window_deform;
pub mod window_fun;

pub const SCHEMA: u32 = 1;
/// What the desktop's settings portal answers a program asking for its
/// colour scheme under a dark theme ([`theme::Scheme::Dark`]).
pub const PREFER_DARK: u32 = 1;
/// What it answers under a light theme ([`theme::Scheme::Light`]).
pub const PREFER_LIGHT: u32 = 2;
/// Opacity of Original's lock-screen scrim (keeps muted labels readable over white); fallback for
/// callers without a theme's shell.lock_scrim.
pub const LOCK_SCRIM_ALPHA: u8 = 216;
pub use pointer_comet::{CometLength, CometSparks, PointerComet};
pub use pointer_companion::{CompanionSize, PointerCompanion};
pub use pointer_dizzy::PointerDizzy;
pub use pointer_sleep::PointerSleep;
pub use pointer_swing::{PointerSwing, SwingPreset};
pub use seeddesk_interaction::TARGET_SETTLE;
pub use typing_sparks::TypingSparks;
pub use window_fun::WindowFun;

/// Accent color for marks, focus rings, and selections. Original (None) preserves each surface's
/// built-in colors instead of replacing them with one hue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accent {
    chosen: Option<[u8; 3]>,
}

/// The green the original palette marks things in, and what the colour picker
/// starts on when nothing has been chosen.
pub const ORIGINAL_ACCENT_RGB: [u8; 3] = [116, 178, 102];

/// Minimum luminance on dark themes so focus rings/marks stand out and dark text on accent fills
/// stays legible; darker choices lift along their hue.
const MIN_ACCENT_LUMINANCE: f64 = 0.36;
/// Max luminance on dark themes so selections read behind muted text and active controls behind
/// normal text; lighter tints deepen along their hue.
const MAX_SELECTION_LUMINANCE: f64 = 0.026;
const MAX_TINTED_CONTROL_LUMINANCE: f64 = 0.076;
/// How dark the chosen colour has to be on a light theme, the mirror of
/// [`MIN_ACCENT_LUMINANCE`]: white text on a control filled with it reads at
/// 7:1, and it stands far clear of the light surfaces its marks are drawn on.
const MAX_LIGHT_ACCENT_LUMINANCE: f64 = 0.1;
/// How light a tinted row or control has to be on a light theme, so the dark
/// text standing on it reads over it.
const MIN_LIGHT_SELECTION_LUMINANCE: f64 = 0.62;
const MIN_LIGHT_TINTED_CONTROL_LUMINANCE: f64 = 0.45;
/// How far the text written on a control filled with the accent has to
/// stand from it.
const ON_ACCENT_RATIO: f64 = 7.0;

impl Accent {
    pub const ORIGINAL: Self = Self { chosen: None };

    pub const fn from_rgb(rgb: [u8; 3]) -> Self {
        Self { chosen: Some(rgb) }
    }
    pub const fn chosen_rgb(self) -> Option<[u8; 3]> {
        self.chosen
    }
    pub const fn is_original(self) -> bool {
        self.chosen.is_none()
    }
    pub const fn picker_rgb(self) -> [u8; 3] {
        match self.chosen {
            Some(rgb) => rgb,
            None => ORIGINAL_ACCENT_RGB,
        }
    }
    pub fn effective_rgb(self) -> Option<[u8; 3]> {
        let adopted = current();
        let name = adopted.preferences.theme.as_str();
        // This build's own copy as it is written, when it ships the theme;
        // otherwise the copy the generation published, if it is that theme.
        let theme = theme::named(name)
            .or_else(|| {
                adopted
                    .theme
                    .as_deref()
                    .filter(|published| published.theme.name == name)
                    .map(|published| published.theme.clone())
            })
            .unwrap_or_else(theme::Theme::original);
        self.effective_rgb_in(&theme)
    }
    /// Contrast-adjusted accent for marks in theme (lifted on dark, darkened on light), None for
    /// Original, or the theme's own accent when keeps_own_accent is set.
    pub fn effective_rgb_in(self, theme: &theme::Theme) -> Option<[u8; 3]> {
        if theme.keeps_own_accent {
            return theme.accent.accent.map(theme::Color::rgb_channels);
        }
        self.chosen.and_then(|rgb| {
            theme::AccentRoles::chosen_on(rgb, &theme::AccentGround::of(theme))
                .accent
                .map(theme::Color::rgb_channels)
        })
    }
    pub fn label(self) -> String {
        match self.chosen {
            None => "SeedDesk original".to_owned(),
            Some(rgb) => hex_rgb(rgb),
        }
    }
    /// How the choice is written down, and read back by any SeedDesk that has
    /// ever written one: the original palette's own name, one of the four
    /// colours SeedDesk used to offer by name, or six hexadecimal digits.
    pub fn stored(self) -> String {
        match self.chosen {
            None => "original".to_owned(),
            Some(rgb) => hex_rgb(rgb),
        }
    }
    pub fn from_stored(value: &str) -> Result<Self, String> {
        let value = value.trim();
        match value {
            "original" => return Ok(Self::ORIGINAL),
            "blue" => return Ok(Self::from_rgb([116, 172, 248])),
            "teal" => return Ok(Self::from_rgb([90, 200, 183])),
            "violet" => return Ok(Self::from_rgb([184, 157, 246])),
            "rose" => return Ok(Self::from_rgb([236, 150, 183])),
            _ => {}
        }
        Ok(Self::from_rgb(parse_rgb(value)?))
    }
}

impl Serialize for Accent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.stored())
    }
}

impl<'de> Deserialize<'de> for Accent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let stored = String::deserialize(deserializer)?;
        Self::from_stored(&stored).map_err(serde::de::Error::custom)
    }
}

#[must_use]
pub fn hex_rgb(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

pub fn parse_rgb(value: &str) -> Result<[u8; 3], String> {
    let digits = value.trim();
    let digits = digits.strip_prefix('#').unwrap_or(digits);
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Enter a color as six hexadecimal digits, for example #74b266.".into());
    }
    let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).unwrap_or_default();
    Ok([channel(0), channel(2), channel(4)])
}

fn linear(channel: u8) -> f64 {
    let value = f64::from(channel) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

#[must_use]
pub fn luminance(rgb: [u8; 3]) -> f64 {
    0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2])
}

#[must_use]
pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn rgb_of(argb: u32) -> [u8; 3] {
    let [_, red, green, blue] = argb.to_be_bytes();
    [red, green, blue]
}

/// Lightens rgb for dark themes: raises channels together first to keep hue, then blends toward
/// white only if a max-channel saturated color (e.g. red/blue) still fails floor, surface, or text
/// contrast.
fn lifted(rgb: [u8; 3], ground: &theme::AccentGround) -> [u8; 3] {
    let readable = |candidate: [u8; 3]| {
        luminance(candidate) >= MIN_ACCENT_LUMINANCE
            && ground.marks_with(candidate)
            && contrast_ratio(rgb_of(theme::accent::DARK_ON_ACCENT), candidate) >= ON_ACCENT_RATIO
    };
    if readable(rgb) {
        return rgb;
    }
    let brightest = rgb.iter().copied().max().unwrap_or(0);
    let raised = if brightest == 0 {
        rgb
    } else {
        let scale = 255.0 / f64::from(brightest);
        rgb.map(|channel| (f64::from(channel) * scale).round().min(255.0) as u8)
    };
    if readable(raised) {
        return blended(rgb, raised, readable);
    }
    blended(raised, [255; 3], readable)
}

/// The chosen colour, darkened along its own hue until it can be seen on a
/// light theme's surfaces: the mirror of [`lifted`]. Scaling its channels
/// down together keeps its hue all the way to black.
fn darkened(rgb: [u8; 3], ground: &theme::AccentGround) -> [u8; 3] {
    let readable = |candidate: [u8; 3]| {
        luminance(candidate) <= MAX_LIGHT_ACCENT_LUMINANCE
            && ground.marks_with(candidate)
            && contrast_ratio(rgb_of(theme::accent::LIGHT_ON_ACCENT), candidate) >= ON_ACCENT_RATIO
    };
    if readable(rgb) {
        return rgb;
    }
    blended(rgb, [0; 3], readable)
}

/// The tint a dark theme makes of a row or a control: the accent taken down
/// to a share of its strength, and deepened further if that share is still
/// light enough to compete with the text standing on it.
fn deepened(rgb: [u8; 3], percent: u32, ceiling: f64, over: &[(theme::Color, f64)]) -> [u8; 3] {
    let readable = |candidate: [u8; 3]| {
        luminance(candidate) <= ceiling && theme::AccentGround::reads_over(over, candidate)
    };
    let tint = rgb.map(|channel| ((u32::from(channel) * percent) / 100) as u8);
    if readable(tint) {
        return tint;
    }
    blended(tint, [0; 3], readable)
}

/// The tint a light theme makes of a row or a control: the accent laid over
/// white at a share of its strength, and lightened further if that share is
/// still dark enough to compete with the text standing on it.
fn lightened(rgb: [u8; 3], percent: u32, floor: f64, over: &[(theme::Color, f64)]) -> [u8; 3] {
    let readable = |candidate: [u8; 3]| {
        luminance(candidate) >= floor && theme::AccentGround::reads_over(over, candidate)
    };
    let tint = rgb.map(|channel| (255 - ((255 - u32::from(channel)) * percent) / 100) as u8);
    if readable(tint) {
        return tint;
    }
    blended(tint, [255; 3], readable)
}

fn with_accent(
    inks: &[(theme::Color, f64)],
    accent: &[f64],
    readable: [u8; 3],
) -> Vec<(theme::Color, f64)> {
    inks.iter()
        .copied()
        .chain(
            accent
                .iter()
                .map(|ratio| (theme::Color::from_rgb_array(readable), *ratio)),
        )
        .collect()
}

/// Closest blend from from toward toward satisfying reached; 16 binary-search steps land within one
/// channel unit of the boundary, which screens cannot distinguish.
fn blended(from: [u8; 3], toward: [u8; 3], reached: impl Fn([u8; 3]) -> bool) -> [u8; 3] {
    let mix = |fraction: f64| {
        let mut mixed = [0_u8; 3];
        for (index, channel) in mixed.iter_mut().enumerate() {
            let start = f64::from(from[index]);
            let end = f64::from(toward[index]);
            *channel = (start + (end - start) * fraction).round().clamp(0.0, 255.0) as u8;
        }
        mixed
    };
    let (mut low, mut high) = (0.0_f64, 1.0_f64);
    for _ in 0..16 {
        let middle = f64::midpoint(low, high);
        if reached(mix(middle)) {
            high = middle;
        } else {
            low = middle;
        }
    }
    mix(high)
}

/// The five colours one chosen accent produces in one theme, which the
/// theme's accent roles take ([`theme::AccentRoles::chosen_on`]) once per
/// choice rather than per drawn control.
#[derive(Clone, Copy)]
struct AccentPalette {
    accent: u32,
    selection: u32,
    active_control: u32,
    pressed_control: u32,
    on_accent: u32,
}

fn opaque(rgb: [u8; 3]) -> u32 {
    0xff00_0000 | (u32::from(rgb[0]) << 16) | (u32::from(rgb[1]) << 8) | u32::from(rgb[2])
}

impl AccentPalette {
    #[cfg(test)]
    fn of(chosen: [u8; 3]) -> Self {
        Self::on(chosen, theme::readability::original_ground())
    }

    fn on(chosen: [u8; 3], ground: &theme::AccentGround) -> Self {
        match ground.scheme {
            theme::Scheme::Dark => {
                let readable = lifted(chosen, ground);
                let over = |inks: &[(theme::Color, f64)], accent: &[f64]| {
                    with_accent(inks, accent, readable)
                };
                Self {
                    accent: opaque(readable),
                    selection: opaque(deepened(
                        readable,
                        24,
                        MAX_SELECTION_LUMINANCE,
                        &over(&ground.over_selection, &ground.accent_over_selection),
                    )),
                    active_control: opaque(deepened(
                        readable,
                        36,
                        MAX_TINTED_CONTROL_LUMINANCE,
                        &over(
                            &ground.over_active_controls,
                            &ground.accent_over_active_controls,
                        ),
                    )),
                    pressed_control: opaque(deepened(
                        readable,
                        25,
                        MAX_TINTED_CONTROL_LUMINANCE,
                        &over(
                            &ground.over_pressed_controls,
                            &ground.accent_over_pressed_controls,
                        ),
                    )),
                    on_accent: theme::accent::DARK_ON_ACCENT,
                }
            }
            theme::Scheme::Light => {
                let readable = darkened(chosen, ground);
                let over = |inks: &[(theme::Color, f64)], accent: &[f64]| {
                    with_accent(inks, accent, readable)
                };
                Self {
                    accent: opaque(readable),
                    selection: opaque(lightened(
                        readable,
                        24,
                        MIN_LIGHT_SELECTION_LUMINANCE,
                        &over(&ground.over_selection, &ground.accent_over_selection),
                    )),
                    active_control: opaque(lightened(
                        readable,
                        36,
                        MIN_LIGHT_TINTED_CONTROL_LUMINANCE,
                        &over(
                            &ground.over_active_controls,
                            &ground.accent_over_active_controls,
                        ),
                    )),
                    pressed_control: opaque(lightened(
                        readable,
                        25,
                        MIN_LIGHT_TINTED_CONTROL_LUMINANCE,
                        &over(
                            &ground.over_pressed_controls,
                            &ground.accent_over_pressed_controls,
                        ),
                    )),
                    on_accent: theme::accent::LIGHT_ON_ACCENT,
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterfaceFont {
    #[default]
    Original,
    Sans,
    Serif,
}

impl InterfaceFont {
    pub const ALL: [Self; 3] = [Self::Original, Self::Sans, Self::Serif];
    pub const fn label(self) -> &'static str {
        match self {
            Self::Original => "Original SeedDesk fonts",
            Self::Sans => "DejaVu Sans",
            Self::Serif => "DejaVu Serif",
        }
    }
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::Original | Self::Sans => crate::text_layout::fonts::sans_bytes(),
            Self::Serif => crate::text_layout::fonts::serif_bytes(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonospaceFont {
    #[default]
    Regular,
    Bold,
}

impl MonospaceFont {
    pub const ALL: [Self; 2] = [Self::Regular, Self::Bold];
    pub const fn label(self) -> &'static str {
        match self {
            Self::Regular => "DejaVu Sans Mono",
            Self::Bold => "DejaVu Sans Mono Bold",
        }
    }
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::Regular => crate::text_layout::fonts::mono_bytes(),
            Self::Bold => crate::text_layout::fonts::mono_bold_bytes(),
        }
    }
}

/// How large SeedDesk draws its text and everything measured beside it, as a
/// share of the size it was designed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextSize {
    percent: u32,
}

impl TextSize {
    /// Bounds verified against existing window layouts (e.g., Mutator question footer and compact
    /// account row overflow above 130%).
    pub const MINIMUM_PERCENT: u32 = 75;
    pub const DEFAULT_PERCENT: u32 = 100;
    pub const MAXIMUM_PERCENT: u32 = 130;
    pub const SMALLEST: Self = Self {
        percent: Self::MINIMUM_PERCENT,
    };
    pub const STANDARD: Self = Self {
        percent: Self::DEFAULT_PERCENT,
    };
    pub const LARGEST: Self = Self {
        percent: Self::MAXIMUM_PERCENT,
    };
    /// Sizes every layout must hold at; checking endpoints and standard suffices because
    /// intermediate sizes (all 56) fit monotonically, saving test runtime.
    pub const CHECKED: [Self; 3] = [Self::SMALLEST, Self::STANDARD, Self::LARGEST];

    #[must_use]
    pub const fn from_percent(percent: u32) -> Self {
        Self {
            percent: if percent < Self::MINIMUM_PERCENT {
                Self::MINIMUM_PERCENT
            } else if percent > Self::MAXIMUM_PERCENT {
                Self::MAXIMUM_PERCENT
            } else {
                percent
            },
        }
    }
    pub const fn percent(self) -> u32 {
        self.percent
    }
    /// Scale a layout dimension at this text size, including when reserving
    /// space for a larger size than the one currently on screen.
    pub fn metric(self, original: i32) -> i32 {
        ((i64::from(original) * i64::from(self.percent()) + 50) / 100) as i32
    }
    pub fn label(self) -> String {
        format!("{}%", self.percent)
    }
}

impl Default for TextSize {
    fn default() -> Self {
        Self::STANDARD
    }
}

impl Serialize for TextSize {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.percent)
    }
}

impl<'de> Deserialize<'de> for TextSize {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        /// A size SeedDesk wrote down, in either the three names it used to
        /// offer or the share of the original size it writes now.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Percent(u32),
            Named(String),
        }
        Ok(match Stored::deserialize(deserializer)? {
            Stored::Percent(percent) => Self::from_percent(percent),
            Stored::Named(name) => match name.trim() {
                "standard" => Self::from_percent(100),
                "large" => Self::from_percent(115),
                "larger" => Self::from_percent(130),
                other => {
                    return Err(serde::de::Error::custom(format!(
                        "{other:?} is not a text size"
                    )))
                }
            },
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "background",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum LockBackground {
    #[default]
    Desktop,
    Independent(Background),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    pub accent: Accent,
    pub interface_font: InterfaceFont,
    pub monospace_font: MonospaceFont,
    pub text_size: TextSize,
    pub background: Background,
    /// Uses the same durable connector names as display preferences.
    pub outputs: BTreeMap<String, Background>,
    pub lock_background: LockBackground,
    /// Draws UI in high contrast (surfaces toward black/white, text/edges opposite; see
    /// contrasted). Omitted when off so older SeedDesk builds can still read unchanged profiles.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub high_contrast: bool,
    /// Whether desktop event sounds and native countdown chimes may play.
    /// Only an off choice is written into a profile.
    #[serde(
        default = "event_sounds_default",
        skip_serializing_if = "event_sounds_default_value"
    )]
    pub event_sounds: bool,
    /// Whether a theme that has one plays its endless quiet background bed
    /// (a fireplace, a starship's bridge, a record's crackle). Off unless the
    /// person turns it on; written only while on, like high contrast.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ambient_sounds: bool,
    /// Whether a theme that has them sounds each keystroke. Off unless the
    /// person turns it on; written only while on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub typing_sounds: bool,
    #[serde(default, skip_serializing_if = "CursorSize::is_standard")]
    pub cursor_size: CursorSize,
    /// Finishes UI transitions immediately without floating, flashing, or sliding (motion). Omitted
    /// when off for backward compatibility with older SeedDesk builds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reduced_motion: bool,
    /// Active theme. Omitted when Original for older-build compatibility; unshipped theme names
    /// fall back to Original with a warning and are never refused.
    #[serde(default, skip_serializing_if = "theme::ThemeName::is_original")]
    pub theme: theme::ThemeName,
    /// Full-screen theme effect overlays (also toggled per session with Ctrl+Alt+Shift+E). Omitted
    /// when on for older-build profile compatibility.
    #[serde(
        default = "screen_effects_default",
        skip_serializing_if = "screen_effects_default_value"
    )]
    pub screen_effects: bool,
    /// Pointer swing physics around its hotspot (pointer_swing); kept still by reduced_motion.
    /// Omitted when standard for older-build profile compatibility.
    #[serde(default, skip_serializing_if = "PointerSwing::is_standard")]
    pub pointer_swing: PointerSwing,
    /// Idle pointer sleep timeout (pointer_sleep); kept awake by reduced_motion, high_contrast, or
    /// screen_effects off. Omitted when standard for older-build compatibility.
    #[serde(default, skip_serializing_if = "PointerSleep::is_standard")]
    pub pointer_sleep: PointerSleep,
    /// Whether shaking makes the pointer dizzy (pointer_dizzy); disabled by reduced_motion,
    /// high_contrast, or screen_effects off. Omitted when standard for older-build compatibility.
    #[serde(default, skip_serializing_if = "PointerDizzy::is_standard")]
    pub pointer_dizzy: PointerDizzy,
    /// Fast-motion pointer comet tail and sparks (pointer_comet); disabled by reduced_motion,
    /// high_contrast, or screen_effects off. Omitted when standard for older-build compatibility.
    #[serde(default, skip_serializing_if = "PointerComet::is_standard")]
    pub pointer_comet: PointerComet,
    /// Dragged window swing and fling physics (window_fun); disabled by reduced_motion,
    /// high_contrast, or screen_effects off. Omitted when standard for older-build compatibility.
    #[serde(default, skip_serializing_if = "WindowFun::is_standard")]
    pub window_fun: WindowFun,
    /// Keimling pointer companion and size (pointer_companion); disabled by reduced_motion,
    /// high_contrast, or screen_effects off. Omitted when standard for older-build compatibility.
    #[serde(default, skip_serializing_if = "PointerCompanion::is_standard")]
    pub pointer_companion: PointerCompanion,
    /// Text-cursor typing sparks and streak counter (typing_sparks); disabled by reduced_motion,
    /// high_contrast, or screen_effects off. Omitted when standard for older-build compatibility.
    #[serde(default, skip_serializing_if = "TypingSparks::is_standard")]
    pub typing_sparks: TypingSparks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CursorSize {
    percent: u32,
}

impl CursorSize {
    pub const MINIMUM_PERCENT: u32 = 100;
    pub const MAXIMUM_PERCENT: u32 = 300;
    pub const STANDARD: Self = Self { percent: 100 };
    pub const OFFERED: [u32; 5] = [100, 150, 200, 250, 300];

    #[must_use]
    pub const fn from_percent(percent: u32) -> Self {
        Self {
            percent: if percent < Self::MINIMUM_PERCENT {
                Self::MINIMUM_PERCENT
            } else if percent > Self::MAXIMUM_PERCENT {
                Self::MAXIMUM_PERCENT
            } else {
                percent
            },
        }
    }
    pub const fn percent(self) -> u32 {
        self.percent
    }
    pub fn is_standard(&self) -> bool {
        *self == Self::STANDARD
    }
    pub fn label(self) -> String {
        format!("{}%", self.percent)
    }
}

impl Default for CursorSize {
    fn default() -> Self {
        Self::STANDARD
    }
}

impl Serialize for CursorSize {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.percent)
    }
}

impl<'de> Deserialize<'de> for CursorSize {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from_percent(u32::deserialize(deserializer)?))
    }
}

fn event_sounds_default() -> bool {
    true
}
fn event_sounds_default_value(enabled: &bool) -> bool {
    *enabled
}
fn screen_effects_default() -> bool {
    true
}
fn screen_effects_default_value(enabled: &bool) -> bool {
    *enabled
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            accent: Default::default(),
            interface_font: Default::default(),
            monospace_font: Default::default(),
            text_size: Default::default(),
            background: Default::default(),
            outputs: Default::default(),
            lock_background: Default::default(),
            high_contrast: false,
            event_sounds: true,
            ambient_sounds: false,
            typing_sounds: false,
            cursor_size: Default::default(),
            reduced_motion: false,
            theme: Default::default(),
            screen_effects: true,
            pointer_swing: PointerSwing::STANDARD,
            pointer_sleep: PointerSleep::STANDARD,
            pointer_dizzy: PointerDizzy::STANDARD,
            pointer_comet: PointerComet::STANDARD,
            window_fun: WindowFun::STANDARD,
            pointer_companion: PointerCompanion::STANDARD,
            typing_sparks: TypingSparks::STANDARD,
        }
    }
}

pub fn event_sounds() -> bool {
    CURRENT.with(|s| s.borrow().preferences.event_sounds)
}

pub fn ambient_sounds() -> bool {
    CURRENT.with(|s| {
        let preferences = &s.borrow().preferences;
        preferences.event_sounds && preferences.ambient_sounds
    })
}

pub fn typing_sounds() -> bool {
    CURRENT.with(|s| {
        let preferences = &s.borrow().preferences;
        preferences.event_sounds && preferences.typing_sounds
    })
}

impl Preferences {
    pub fn validate(&self) -> Result<(), String> {
        self.background.validate()?;
        if self.outputs.len() > 64
            || self
                .outputs
                .keys()
                .any(|k| k.is_empty() || k.len() > 256 || k.chars().any(char::is_control))
        {
            return Err("The saved monitor choices are invalid.".into());
        }
        for background in self.outputs.values() {
            background.validate()?;
        }
        if let LockBackground::Independent(background) = &self.lock_background {
            background.validate()?;
        }
        Ok(())
    }
    pub fn background_for(&self, output: &str, locked: bool) -> &Background {
        if locked {
            if let LockBackground::Independent(background) = &self.lock_background {
                return background;
            }
        }
        self.outputs.get(output).unwrap_or(&self.background)
    }
    pub fn apply_to_all(&mut self, background: Background) {
        self.background = background;
        self.outputs.clear();
    }
}

/// Committed appearance document and revision. PartialEq intentionally ignores Snapshot::theme
/// (never serialized) so wire-transferred snapshots still equal local ones.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub schema: u32,
    pub revision: u64,
    pub preferences: Preferences,
    /// Published theme.json attached by the store on read (never written into preferences);
    /// theme::current draws it only while it matches the selected theme.
    #[serde(skip)]
    pub theme: Option<Arc<theme::Published>>,
}

impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        self.schema == other.schema
            && self.revision == other.revision
            && self.preferences == other.preferences
    }
}

impl Eq for Snapshot {}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            revision: 0,
            preferences: Preferences::default(),
            theme: None,
        }
    }
}

impl Snapshot {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != SCHEMA {
            return Err("These appearance preferences need a different SeedDesk version.".into());
        }
        self.preferences.validate()
    }

    #[must_use]
    pub fn interface_font(&self) -> InterfaceFont {
        match self.preferences.interface_font {
            InterfaceFont::Original => self
                .theme_faces()
                .interface
                .interface()
                .unwrap_or(InterfaceFont::Original),
            chosen => chosen,
        }
    }

    #[must_use]
    pub fn monospace_font(&self) -> MonospaceFont {
        match self.preferences.monospace_font {
            MonospaceFont::Regular => self
                .theme_faces()
                .monospace
                .monospace()
                .unwrap_or(MonospaceFont::Regular),
            chosen => chosen,
        }
    }

    #[must_use]
    pub fn face(&self, role: theme::FaceRole) -> theme::Face {
        self.theme_faces().chosen(
            role,
            self.preferences.interface_font,
            self.preferences.monospace_font,
        )
    }

    /// Color scheme (published theme -> built-in named theme -> Original); drives the settings
    /// portal scheme and high-contrast Ink direction.
    #[must_use]
    pub fn scheme(&self) -> theme::Scheme {
        self.theme
            .as_deref()
            .filter(|published| published.describes(&self.preferences))
            .map_or_else(
                || theme::scheme_of(self.preferences.theme.as_str()).unwrap_or_default(),
                |published| published.theme.scheme,
            )
    }

    /// Accent color reported by the settings portal: the chosen theme's resolved mark color, or the
    /// shell mark color (Original's green) when surfaces keep their own.
    #[must_use]
    pub fn portal_accent(&self) -> (f64, f64, f64) {
        let theme = theme::Theme::chosen(&self.preferences, self.theme.as_deref());
        let [r, g, b] = theme
            .accent
            .accent
            .unwrap_or(theme.palette.shell.seed)
            .rgb_channels();
        (
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
        )
    }

    fn theme_faces(&self) -> theme::Faces {
        theme::Theme::chosen(&self.preferences, self.theme.as_deref())
            .typography
            .faces
    }

    /// What a person is told about these preferences that does not stop
    /// SeedDesk from drawing them, such as a saved theme this SeedDesk no
    /// longer ships.
    #[must_use]
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if !theme::repository::available().contains(self.preferences.theme.as_str())
            && !self
                .theme
                .as_deref()
                .is_some_and(|theme| theme.describes(&self.preferences))
        {
            warnings.push(format!(
                "The saved theme \"{}\" is unavailable, so the Original theme is shown. Its selection is kept and will recover when the theme returns.",
                self.preferences.theme.as_str()
            ));
        }
        warnings
    }
}

/// Surface paint role deciding whether theme::AccentRoles overrides a surface's own color (accent
/// roles override; Background/Surface/text do not). Semantic warning/error/success colors never
/// pass here.
#[derive(Clone, Copy, Debug)]
pub enum Role {
    Background,
    Surface,
    Text,
    MutedText,
    Accent,
    Selection,
    OnAccent,
    ActiveControl,
    PressedControl,
    Focus,
}

thread_local! {
    static CURRENT: RefCell<Snapshot> = RefCell::new(Snapshot::default());
    static TRUSTED_DEPTH: Cell<usize> = const { Cell::new(0) };
    /// The adopted snapshot's [`Snapshot::scheme`], kept beside it because a
    /// window asks for it a pixel at a time while high contrast is on.
    static SCHEME: Cell<theme::Scheme> = const { Cell::new(theme::Scheme::Dark) };
    static SETTLING_UNTIL: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    static NEED_FRESH_PRESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn settle_targets(until: Option<std::time::Instant>) {
    SETTLING_UNTIL.with(|held| held.set(until));
    if until.is_some() {
        NEED_FRESH_PRESS.with(|held| held.set(true));
    }
}

pub fn settling() -> bool {
    SETTLING_UNTIL.with(|held| {
        held.get()
            .is_some_and(|until| crate::clock::behaviour() < until)
    })
}

/// Rejects releases from presses predating the layout change, even after settling ends.
pub fn pointer_input(pressed: Option<bool>) -> bool {
    if settling() {
        return false;
    }
    match pressed {
        Some(true) => {
            NEED_FRESH_PRESS.with(|held| held.set(false));
            true
        }
        Some(false) => !NEED_FRESH_PRESS.with(std::cell::Cell::get),
        None => true,
    }
}

/// Visually disable the complete changed interaction map while it settles.
/// A frontend applies this once to its finished little-endian ARGB buffer.
pub fn dim_settling_pixels(pixels: &mut [u8]) {
    if !settling() {
        return;
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let neutral = u16::from(pixel[3]) * 28 / 255;
        for channel in &mut pixel[..3] {
            *channel = ((u16::from(*channel) + neutral) / 2) as u8;
        }
    }
}

/// RAII guard rendering, measuring, and hit-testing security decisions in SeedDesk's unthemed
/// appearance. Nestable and !Send; keep alive across high-contrast passes without altering
/// underlying preferences.
#[must_use]
pub struct TrustedSurface(std::marker::PhantomData<std::rc::Rc<()>>);

impl TrustedSurface {
    pub fn enter() -> Self {
        TRUSTED_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self(std::marker::PhantomData)
    }

    #[must_use]
    pub fn active() -> bool {
        TRUSTED_DEPTH.with(|depth| depth.get() != 0)
    }
}

impl Drop for TrustedSurface {
    fn drop(&mut self) {
        TRUSTED_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// Start a preference edit from the adopted values, even when a protected
/// control initiated the edit. Use [`current`] for drawing and layout.
#[must_use]
pub fn for_editing() -> Snapshot {
    CURRENT.with(|held| held.borrow().clone())
}

pub fn current() -> Snapshot {
    let mut snapshot = for_editing();
    if TrustedSurface::active() {
        // Text layout and painting can continue on a worker using this
        // snapshot. Carry the same resolved faces and contrast scheme.
        static ORIGINAL: std::sync::OnceLock<Arc<theme::Published>> = std::sync::OnceLock::new();
        snapshot.preferences.theme = theme::ThemeName::original();
        snapshot.preferences.accent = Accent::ORIGINAL;
        snapshot.preferences.screen_effects = false;
        snapshot.theme = Some(Arc::clone(ORIGINAL.get_or_init(|| {
            Arc::new(theme::Published {
                accent: Accent::ORIGINAL,
                theme: theme::trusted_original().as_ref().clone(),
            })
        })));
    }
    snapshot
}
pub fn adopt(snapshot: Snapshot) {
    SCHEME.with(|held| held.set(snapshot.scheme()));
    CURRENT.with(|held| *held.borrow_mut() = snapshot);
    theme::recheck();
}
pub fn scheme() -> theme::Scheme {
    if TrustedSurface::active() {
        return theme::trusted_original().scheme;
    }
    SCHEME.with(Cell::get)
}
pub fn interface_font() -> InterfaceFont {
    match CURRENT.with(|s| s.borrow().preferences.interface_font) {
        InterfaceFont::Original => theme::with(|theme| {
            theme
                .typography
                .faces
                .interface
                .interface()
                .unwrap_or(InterfaceFont::Original)
        }),
        chosen => chosen,
    }
}
/// Font face for role (user override or current theme's via theme::Faces::chosen);
/// theme::Face::Original means each surface draws from its own copy.
pub fn face(role: theme::FaceRole) -> theme::Face {
    let (interface, monospace) = CURRENT.with(|held| {
        let held = held.borrow();
        (
            held.preferences.interface_font,
            held.preferences.monospace_font,
        )
    });
    theme::with(|theme| theme.typography.faces.chosen(role, interface, monospace))
}
/// Cache identity combining [`face`] and any active verified bundled font for `role`.
#[must_use]
pub fn face_key(role: theme::FaceRole) -> theme::FaceKey {
    theme::FaceKey {
        face: face(role),
        bundle: theme::current_bundle_face_id(role),
    }
}
pub fn monospace_font() -> MonospaceFont {
    match CURRENT.with(|s| s.borrow().preferences.monospace_font) {
        MonospaceFont::Regular => theme::with(|theme| {
            theme
                .typography
                .faces
                .monospace
                .monospace()
                .unwrap_or(MonospaceFont::Regular)
        }),
        chosen => chosen,
    }
}
pub fn text_size() -> TextSize {
    CURRENT.with(|s| s.borrow().preferences.text_size)
}
pub fn high_contrast() -> bool {
    CURRENT.with(|s| s.borrow().preferences.high_contrast)
}
pub fn cursor_size() -> CursorSize {
    CURRENT.with(|s| s.borrow().preferences.cursor_size)
}
pub fn pointer_swing() -> PointerSwing {
    CURRENT.with(|s| s.borrow().preferences.pointer_swing.bounded())
}
pub fn pointer_sleep() -> PointerSleep {
    CURRENT.with(|s| s.borrow().preferences.pointer_sleep.bounded())
}
pub fn pointer_dizzy() -> PointerDizzy {
    CURRENT.with(|s| s.borrow().preferences.pointer_dizzy)
}
pub fn pointer_comet() -> PointerComet {
    CURRENT.with(|s| s.borrow().preferences.pointer_comet)
}
pub fn window_fun() -> WindowFun {
    CURRENT.with(|s| s.borrow().preferences.window_fun.bounded())
}
pub fn pointer_companion() -> PointerCompanion {
    CURRENT.with(|s| s.borrow().preferences.pointer_companion)
}

pub fn typing_sparks() -> TypingSparks {
    CURRENT.with(|s| s.borrow().preferences.typing_sparks)
}
pub fn reduced_motion() -> bool {
    CURRENT.with(|s| s.borrow().preferences.reduced_motion)
}
pub fn screen_effects() -> bool {
    !TrustedSurface::active() && CURRENT.with(|s| s.borrow().preferences.screen_effects)
}

/// High-contrast target role: dark schemes push Fill dark, Text light, and Edge above both; light
/// schemes push Fill light, and Text/Edge dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ink {
    /// An area: a surface, a panel, a control's face, a selection, a hovered
    /// row. Taken dark enough that light text on it reads at better than 7:1,
    /// or under a light theme light enough that dark text does.
    Fill,
    /// A line at most two pixels across: an edge, an outline, a focus ring, a
    /// rule, a mark drawn in strokes. Lifted well clear of the surfaces, or
    /// under a light theme taken well below them.
    Edge,
    Text,
}

impl Ink {
    /// The ink of a box `width` by `height`, in units where `edge` is two
    /// pixels: a box no wider or taller than that is a line.
    #[must_use]
    pub fn of_box(width: i64, height: i64, edge: i64) -> Self {
        if width.min(height) <= edge {
            Self::Edge
        } else {
            Self::Fill
        }
    }

    /// The luminance this ink is drawn at in high contrast under `scheme`,
    /// along a curve that never reverses, so nothing of one ink changes order.
    fn curve(self, scheme: theme::Scheme) -> &'static [(f32, f32)] {
        match (scheme, self) {
            // At most 72: light text on it reads at better than 7:1.
            (theme::Scheme::Dark, Self::Fill) => &[
                (0.0, 0.0),
                (40.0, 0.0),
                (56.0, 18.0),
                (128.0, 52.0),
                (255.0, 72.0),
            ],
            (theme::Scheme::Dark, Self::Edge) => {
                &[(0.0, 0.0), (32.0, 0.0), (48.0, 140.0), (255.0, 255.0)]
            }
            (theme::Scheme::Dark, Self::Text) => &[(0.0, 235.0), (235.0, 235.0), (255.0, 255.0)],
            // Floor 184 gives >9:1 contrast with dark text while preserving tonal steps (e.g.
            // hovered rows vs pages) before clipping the lightest surfaces to white.
            (theme::Scheme::Light, Self::Fill) => {
                &[(0.0, 184.0), (200.0, 220.0), (244.0, 255.0), (255.0, 255.0)]
            }
            // At most 80, however light: a darkened colour keeps every
            // channel below a third, so an edge reads at better than 3:1 on
            // the darkest fill and 7:1 on white, whatever its hue.
            (theme::Scheme::Light, Self::Edge) => &[(0.0, 0.0), (255.0, 80.0)],
            // At most 16: every channel of the darkened text stays below it.
            (theme::Scheme::Light, Self::Text) => &[(0.0, 0.0), (255.0, 16.0)],
        }
    }
}

/// How light a colour looks, on the 0 to 255 scale its channels use, which
/// is the scale the inks' curves are drawn on.
fn weighted_level([r, g, b, _]: [u8; 4]) -> f32 {
    0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)
}

#[must_use]
pub fn contrasted(rgba: [u8; 4], ink: Ink) -> [u8; 4] {
    contrasted_in(rgba, ink, scheme())
}

/// Adjusts UI paint color rgba along ink's curve under scheme (scales down to preserve hue; blends
/// toward white for saturated colors), keeping alpha. Never pass pictures here.
#[must_use]
pub fn contrasted_in(rgba: [u8; 4], ink: Ink, scheme: theme::Scheme) -> [u8; 4] {
    let alpha = rgba[3];
    let current = weighted_level(rgba);
    let curve = ink.curve(scheme);
    let target = curve
        .windows(2)
        .find(|pair| current <= pair[1].0)
        .map_or(255.0, |pair| {
            let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
            y0 + (current - x0) / (x1 - x0) * (y1 - y0)
        });
    let channel = |value: f32| value.round().clamp(0.0, 255.0) as u8;
    let [r, g, b, _] = rgba.map(f32::from);
    if target <= current {
        let scale = if current <= f32::EPSILON {
            0.0
        } else {
            target / current
        };
        [
            channel(r * scale),
            channel(g * scale),
            channel(b * scale),
            alpha,
        ]
    } else {
        let toward = (target - current) / (255.0 - current).max(f32::EPSILON);
        let mix = |value: f32| channel(value + (255.0 - value) * toward);
        [mix(r), mix(g), mix(b), alpha]
    }
}

/// contrasted for ARGB8888 when high contrast is on; caches the last lookup in TLS because windows
/// lay text down pixel-by-pixel in one color.
#[must_use]
pub fn presented_argb(argb: u32, ink: Ink) -> u32 {
    thread_local! {
        static LAST: Cell<Option<(u32, Ink, theme::Scheme, u32)>> = const { Cell::new(None) };
    }
    if !high_contrast() {
        return argb;
    }
    let scheme = scheme();
    LAST.with(|last| {
        if let Some((_, _, _, answered)) =
            last.get().filter(|(asked, asked_ink, asked_scheme, _)| {
                *asked == argb && *asked_ink == ink && *asked_scheme == scheme
            })
        {
            return answered;
        }
        let [a, r, g, b] = argb.to_be_bytes();
        let [r, g, b, a] = contrasted_in([r, g, b, a], ink, scheme);
        let answered = u32::from_be_bytes([a, r, g, b]);
        last.set(Some((argb, ink, scheme, answered)));
        answered
    })
}

/// [`contrasted`] for a premultiplied RGBA colour, the form a compositor
/// blends: the colour is taken out of its opacity, moved, and put back, so a
/// translucent wash stays the wash it was.
#[must_use]
pub fn contrasted_premultiplied(rgba: [u8; 4], ink: Ink) -> [u8; 4] {
    contrasted_premultiplied_in(rgba, ink, scheme())
}

#[must_use]
pub fn contrasted_premultiplied_in(rgba: [u8; 4], ink: Ink, scheme: theme::Scheme) -> [u8; 4] {
    let alpha = rgba[3];
    if alpha == 0 {
        return rgba;
    }
    let straight = |channel: u8| {
        ((u16::from(channel) * 255 + u16::from(alpha) / 2) / u16::from(alpha)).min(255) as u8
    };
    let [r, g, b, _] = contrasted_in(
        [straight(rgba[0]), straight(rgba[1]), straight(rgba[2]), 255],
        ink,
        scheme,
    );
    let premultiplied = |channel: u8| ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8;
    [premultiplied(r), premultiplied(g), premultiplied(b), alpha]
}

#[must_use]
pub fn presented_rgba(rgba: [u8; 4], ink: Ink) -> [u8; 4] {
    if high_contrast() {
        contrasted(rgba, ink)
    } else {
        rgba
    }
}

pub fn text_pixels(original: f32) -> f32 {
    original * text_size().percent() as f32 / 100.0
}
pub fn metric(original: i32) -> i32 {
    text_size().metric(original)
}

/// Returns the theme's accent color for role or falls back to original. Bridges surfaces still
/// declaring local colors; migrated surfaces read resolved theme roles directly.
pub fn color(original: u32, role: Role) -> u32 {
    theme::with(|theme| theme.accent.role(role)).map_or(original, theme::Color::argb)
}

pub fn color_for(accent: Accent, original: u32, role: Role) -> u32 {
    accent
        .chosen_rgb()
        .map_or(theme::AccentRoles::NONE, theme::AccentRoles::chosen)
        .role(role)
        .map_or(original, theme::Color::argb)
}

/// [`color`] for a premultiplied RGBA colour: the theme's accent colour at
/// `original`'s own opacity, premultiplied, or `original` itself.
pub fn rgba(original: [u8; 4], role: Role) -> [u8; 4] {
    theme::with(|theme| theme.accent.role(role)).map_or(original, |accent| {
        accent.with_alpha(original[3]).premultiplied()
    })
}

pub fn directory_for_home(home: impl Into<PathBuf>) -> PathBuf {
    home.into().join(".config/seeddesk/appearance")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_controls_ignore_a_publication_named_original_and_preserve_accessibility() {
        let previous = current();
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = TextSize::LARGEST;
        snapshot.preferences.interface_font = InterfaceFont::Serif;
        snapshot.preferences.monospace_font = MonospaceFont::Bold;
        snapshot.preferences.high_contrast = true;
        snapshot.preferences.reduced_motion = true;
        snapshot.preferences.accent = Accent::from_rgb([240, 60, 70]);
        let mut disguised = theme::named("paper").unwrap();
        disguised.name = theme::ORIGINAL_NAME.to_owned();
        snapshot.theme = Some(Arc::new(theme::Published {
            accent: snapshot.preferences.accent,
            theme: disguised,
        }));
        adopt(snapshot.clone());
        let cached = theme::current();
        assert_eq!(scheme(), theme::Scheme::Light);
        let ordinary = presented_argb(0xffffffff, Ink::Text);
        let worker = theme::with(|_| {
            let _outer = TrustedSurface::enter();
            let secure = theme::current();
            assert_eq!(*secure, theme::Theme::original());
            assert_eq!(scheme(), theme::Scheme::Dark);
            assert_ne!(ordinary, presented_argb(0xffffffff, Ink::Text));
            assert!(!screen_effects());
            let worker = {
                let _inner = TrustedSurface::enter();
                assert!(Arc::ptr_eq(&theme::current(), &secure));
                current()
            };
            assert!(TrustedSurface::active());
            assert!(worker.preferences.accent.is_original());
            assert!(!worker.preferences.screen_effects);
            assert!(high_contrast() && reduced_motion());
            assert_eq!(text_size(), TextSize::LARGEST);
            assert_eq!(interface_font(), InterfaceFont::Serif);
            assert_eq!(monospace_font(), MonospaceFont::Bold);
            worker
        });
        assert!(!TrustedSurface::active());
        assert!(Arc::ptr_eq(&theme::current(), &cached));
        assert_eq!(current(), snapshot);
        assert_eq!(presented_argb(0xffffffff, Ink::Text), ordinary);
        adopt(worker);
        assert_eq!(*theme::current(), theme::Theme::original());
        assert_eq!(scheme(), theme::Scheme::Dark);
        adopt(previous);
    }

    #[test]
    fn high_contrast_keeps_text_readable_on_every_fill() {
        fn relative([r, g, b, _]: [u8; 4]) -> f64 {
            let linear = |value: u8| {
                let value = f64::from(value) / 255.0;
                if value <= 0.040_45 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        }
        let ratio = |a: [u8; 4], b: [u8; 4]| {
            let (light, dark) = (relative(a).max(relative(b)), relative(a).min(relative(b)));
            (light + 0.05) / (dark + 0.05)
        };
        assert_eq!(contrasted([27, 30, 36, 255], Ink::Fill), [0, 0, 0, 255]);
        // The accent, a hovered row, a light document and a warning, under
        // text of every colour: white, blue, and the dark of a light theme.
        for fill in [
            [64, 106, 194, 255],
            [62, 62, 62, 255],
            [255, 255, 255, 255],
            [198, 82, 68, 255],
        ] {
            let fill = contrasted(fill, Ink::Fill);
            for text in [[255, 255, 255, 255], [0, 0, 238, 255], [20, 20, 20, 255]] {
                let text = contrasted(text, Ink::Text);
                assert!(
                    ratio(text, fill) > 7.0,
                    "{text:?} on {fill:?}: {}",
                    ratio(text, fill)
                );
            }
        }
        let hovered = contrasted([62, 62, 62, 255], Ink::Fill);
        assert!(
            hovered[0] > 10,
            "a hovered row stays apart from the surface: {hovered:?}"
        );
        let accent = contrasted([64, 106, 194, 255], Ink::Fill);
        assert!(accent[2] > accent[0], "a fill keeps its hue: {accent:?}");
        let edge = contrasted([68, 80, 106, 255], Ink::Edge);
        assert!(
            ratio(edge, [0, 0, 0, 255]) > 7.0,
            "an edge stands clear: {edge:?}"
        );
        assert_eq!(
            contrasted([232, 236, 244, 200], Ink::Text)[3],
            200,
            "opacity is kept"
        );
        for ink in [Ink::Fill, Ink::Edge, Ink::Text] {
            let mut previous = 0.0;
            for grey in 0..=255_u8 {
                let mapped = super::weighted_level(contrasted([grey, grey, grey, 255], ink));
                assert!(mapped + 0.5 >= previous, "{ink:?} never reverses at {grey}");
                previous = mapped;
            }
        }
        assert_eq!(Ink::of_box(400, 2, 2), Ink::Edge);
        assert_eq!(Ink::of_box(400, 3, 2), Ink::Fill);
        // A premultiplied wash keeps its opacity and never exceeds it.
        for alpha in [1_u8, 64, 128, 200, 255] {
            for grey in [0_u8, 30, 70, 160, 240] {
                let scaled = ((u16::from(grey) * u16::from(alpha) + 127) / 255) as u8;
                for ink in [Ink::Fill, Ink::Edge, Ink::Text] {
                    let washed = contrasted_premultiplied([scaled, scaled, scaled, alpha], ink);
                    assert_eq!(washed[3], alpha);
                    assert!(
                        washed[..3].iter().all(|channel| *channel <= alpha),
                        "{washed:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn light_high_contrast_keeps_dark_text_readable_on_every_light_fill() {
        let light = theme::Scheme::Light;
        let ratio = |a: [u8; 4], b: [u8; 4]| contrast_ratio([a[0], a[1], a[2]], [b[0], b[1], b[2]]);
        // The page, a hovered row, an accent button, white, a warning and
        // black, under text of every colour and edges of every kind.
        for fill in [
            [245, 241, 233, 255],
            [203, 192, 172, 255],
            [31, 58, 102, 255],
            [255, 255, 255, 255],
            [198, 82, 68, 255],
            [0, 0, 0, 255],
        ] {
            let fill = contrasted_in(fill, Ink::Fill, light);
            for text in [
                [255, 255, 255, 255],
                [0, 0, 238, 255],
                [255, 255, 0, 255],
                [27, 24, 19, 255],
            ] {
                let text = contrasted_in(text, Ink::Text, light);
                assert!(
                    ratio(text, fill) > 7.0,
                    "{text:?} on {fill:?}: {}",
                    ratio(text, fill)
                );
            }
            for edge in [
                [255, 255, 255, 255],
                [0, 255, 255, 255],
                [194, 184, 164, 255],
                [31, 58, 102, 255],
            ] {
                let edge = contrasted_in(edge, Ink::Edge, light);
                assert!(
                    ratio(edge, fill) >= 3.0,
                    "{edge:?} on {fill:?}: {}",
                    ratio(edge, fill)
                );
            }
        }
        let border = contrasted_in([194, 184, 164, 255], Ink::Edge, light);
        assert!(
            ratio(border, [255, 255, 255, 255]) > 7.0,
            "an edge stands clear of white: {border:?}"
        );
        let page = contrasted_in([245, 241, 233, 255], Ink::Fill, light);
        let hovered = contrasted_in([203, 192, 172, 255], Ink::Fill, light);
        assert!(
            page[0] > hovered[0] + 10,
            "a hovered row stays apart from the page: {hovered:?} on {page:?}"
        );
        let accent = contrasted_in([31, 58, 102, 255], Ink::Fill, light);
        assert!(accent[2] > accent[0], "a fill keeps its hue: {accent:?}");
        assert_eq!(
            contrasted_in([27, 24, 19, 200], Ink::Text, light)[3],
            200,
            "opacity is kept"
        );
        for ink in [Ink::Fill, Ink::Edge, Ink::Text] {
            let mut previous = 0.0;
            for grey in 0..=255_u8 {
                let mapped =
                    super::weighted_level(contrasted_in([grey, grey, grey, 255], ink, light));
                assert!(mapped + 0.5 >= previous, "{ink:?} never reverses at {grey}");
                previous = mapped;
            }
            for alpha in [1_u8, 64, 128, 200, 255] {
                for grey in [0_u8, 30, 70, 160, 240] {
                    let scaled = ((u16::from(grey) * u16::from(alpha) + 127) / 255) as u8;
                    let washed =
                        contrasted_premultiplied_in([scaled, scaled, scaled, alpha], ink, light);
                    assert_eq!(washed[3], alpha);
                    assert!(
                        washed[..3].iter().all(|channel| *channel <= alpha),
                        "{washed:?}"
                    );
                }
            }
        }
    }

    /// Guards that light themes invert white text to dark under high contrast and that
    /// presented_argb's 1-entry cache keys on theme::Scheme.
    #[test]
    fn high_contrast_follows_the_scheme_of_the_adopted_theme() {
        let previous = current();
        let mut snapshot = Snapshot::default();
        snapshot.preferences.high_contrast = true;
        adopt(snapshot.clone());
        assert_eq!(scheme(), theme::Scheme::Dark);
        let dark = presented_argb(0xffffffff, Ink::Text);
        snapshot.preferences.theme = theme::ThemeName::new("paper").expect("a name");
        adopt(snapshot);
        assert_eq!(scheme(), theme::Scheme::Light);
        let light = presented_argb(0xffffffff, Ink::Text);
        assert!(dark & 0xff > 200, "{dark:08x}");
        assert!(light & 0xff < 32, "{light:08x}");
        assert_eq!(
            contrasted([255, 255, 255, 255], Ink::Text),
            contrasted_in([255, 255, 255, 255], Ink::Text, theme::Scheme::Light)
        );
        adopt(previous);
        assert_eq!(scheme(), theme::Scheme::Dark);
    }

    #[test]
    fn profiles_write_high_contrast_and_cursor_size_only_while_they_are_used() {
        let plain = serde_json::to_string(&Preferences::default()).unwrap();
        assert!(!plain.contains("high_contrast"));
        assert!(!plain.contains("cursor_size"));
        let read: Preferences = serde_json::from_str(&plain).unwrap();
        assert_eq!(read, Preferences::default());
        let chosen = Preferences {
            high_contrast: true,
            cursor_size: CursorSize::from_percent(200),
            ..Preferences::default()
        };
        let written = serde_json::to_string(&chosen).unwrap();
        assert!(written.contains("\"high_contrast\":true"));
        assert!(written.contains("\"cursor_size\":200"));
        assert_eq!(
            serde_json::from_str::<Preferences>(&written).unwrap(),
            chosen
        );
        assert_eq!(
            CursorSize::from_percent(900).percent(),
            CursorSize::MAXIMUM_PERCENT
        );
        assert_eq!(
            CursorSize::from_percent(10).percent(),
            CursorSize::MINIMUM_PERCENT
        );
    }

    fn luminance(pixel: u32) -> f64 {
        let channel = |shift: u32| {
            let value = f64::from((pixel >> shift) & 255_u32) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }
    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Samples the RGB cube (step 9 to hit corners, grays, and saturated faces where derivations
    /// fail) split across 4 red-channel bands for parallel test execution.
    fn assert_chosen_colors_readable_in_red_band(red_values: &[u32]) {
        let mut checked = 0;
        for &red in red_values {
            for green in (0..=255_u32).step_by(9) {
                for blue in (0..=255_u32).step_by(9) {
                    let rgb = [red as u8, green as u8, blue as u8];
                    let accent = Accent::from_rgb(rgb);
                    checked += 1;
                    let selection = color_for(accent, 0, Role::Selection);
                    assert!(
                        contrast(color_for(accent, 0xffe8ecf4, Role::Text), selection) >= 7.0,
                        "{rgb:?}"
                    );
                    for muted in [0xff97a1b5, 0xff8b94a7, 0xff8a94a8] {
                        assert!(contrast(muted, selection) >= 4.5, "{rgb:?} {muted:x}");
                    }
                    for role in [Role::ActiveControl, Role::PressedControl] {
                        assert!(
                            contrast(0xffe8ecf4, color_for(accent, 0, role)) >= 7.0,
                            "{rgb:?} {role:?}"
                        );
                    }
                    let focus = color_for(accent, 0, Role::Focus);
                    for surface in [0xff161920, 0xff1b1e24, 0xff242933, 0xff2c313c] {
                        assert!(contrast(focus, surface) >= 3.0, "{rgb:?}");
                        assert!(contrast(color_for(accent, 0, Role::OnAccent), focus) >= 7.0);
                        assert_eq!(color_for(accent, surface, Role::Surface), surface);
                    }
                }
            }
        }
        assert_eq!(checked, red_values.len() * 29 * 29);
    }

    fn sampled_red_band(shard: usize) -> Vec<u32> {
        let reds: Vec<u32> = (0..=255_u32).step_by(9).collect();
        assert_eq!(
            reds.len(),
            29,
            "the whole colour cube is sampled (29^3 > 20_000)"
        );
        reds.into_iter()
            .enumerate()
            .filter_map(|(idx, red)| (idx % 4 == shard).then_some(red))
            .collect()
    }

    #[test]
    fn any_chosen_color_keeps_text_readable_and_focus_distinct_on_dark_controls_band_0() {
        assert_chosen_colors_readable_in_red_band(&sampled_red_band(0));
    }

    #[test]
    fn any_chosen_color_keeps_text_readable_and_focus_distinct_on_dark_controls_band_1() {
        assert_chosen_colors_readable_in_red_band(&sampled_red_band(1));
    }

    #[test]
    fn any_chosen_color_keeps_text_readable_and_focus_distinct_on_dark_controls_band_2() {
        assert_chosen_colors_readable_in_red_band(&sampled_red_band(2));
    }

    #[test]
    fn any_chosen_color_keeps_text_readable_and_focus_distinct_on_dark_controls_band_3() {
        assert_chosen_colors_readable_in_red_band(&sampled_red_band(3));
    }

    #[test]
    fn the_original_palette_recolors_nothing() {
        for role in [
            Role::Accent,
            Role::Focus,
            Role::Selection,
            Role::OnAccent,
            Role::ActiveControl,
            Role::PressedControl,
            Role::Background,
            Role::Surface,
            Role::Text,
            Role::MutedText,
        ] {
            for original in [0xff161920, 0xffe8ecf4, 0xff74b266] {
                assert_eq!(color_for(Accent::ORIGINAL, original, role), original);
            }
        }
        assert_eq!(Accent::default(), Accent::ORIGINAL);
        assert!(Accent::ORIGINAL.is_original());
        assert_eq!(Accent::ORIGINAL.picker_rgb(), ORIGINAL_ACCENT_RGB);
        assert_eq!(Accent::ORIGINAL.effective_rgb(), None);
    }

    /// Guards that visible picked colors stay exact while dark ones lift along their hue; checks
    /// original green lifts two steps from 4.36:1 to 4.5:1 for directory names on hovered tiles.
    #[test]
    fn a_visible_color_is_drawn_as_picked_and_a_dark_one_keeps_its_hue() {
        let green = Accent::from_rgb(ORIGINAL_ACCENT_RGB)
            .effective_rgb()
            .expect("a chosen color");
        assert_ne!(green, ORIGINAL_ACCENT_RGB);
        for (lifted, picked) in green.into_iter().zip(ORIGINAL_ACCENT_RGB) {
            assert!(lifted >= picked && lifted - picked <= 4, "{green:?}");
        }
        for rgb in [
            [116, 172, 248],
            [90, 200, 183],
            [184, 157, 246],
            [236, 150, 183],
            [255, 255, 255],
        ] {
            assert_eq!(
                Accent::from_rgb(rgb).effective_rgb(),
                Some(rgb),
                "{rgb:?} is already visible on a dark surface"
            );
        }
        for rgb in [[255, 0, 0], [0, 0, 255], [40, 0, 0], [0, 0, 0]] {
            let lifted = Accent::from_rgb(rgb)
                .effective_rgb()
                .expect("a chosen color");
            assert_ne!(lifted, rgb, "{rgb:?} is too dark to be seen");
            assert!(super::luminance(lifted) >= MIN_ACCENT_LUMINANCE, "{rgb:?}");
            let order = |value: [u8; 3]| {
                let mut indexes = [0, 1, 2];
                indexes.sort_by_key(|index| std::cmp::Reverse(value[*index]));
                indexes
            };
            if rgb != [0, 0, 0] {
                assert_eq!(order(lifted), order(rgb), "{rgb:?} kept its hue");
            }
        }
    }

    #[test]
    fn stored_accents_and_text_sizes_read_back_across_versions() {
        for (stored, expected) in [
            ("original", Accent::ORIGINAL),
            ("blue", Accent::from_rgb([116, 172, 248])),
            ("teal", Accent::from_rgb([90, 200, 183])),
            ("violet", Accent::from_rgb([184, 157, 246])),
            ("rose", Accent::from_rgb([236, 150, 183])),
            ("#74b266", Accent::from_rgb(ORIGINAL_ACCENT_RGB)),
        ] {
            let read: Accent = serde_json::from_str(&format!("\"{stored}\"")).expect(stored);
            assert_eq!(read, expected, "{stored}");
        }
        assert_eq!(
            serde_json::to_string(&Accent::ORIGINAL).unwrap(),
            "\"original\""
        );
        assert_eq!(
            serde_json::to_string(&Accent::from_rgb([1, 2, 255])).unwrap(),
            "\"#0102ff\""
        );
        assert!(serde_json::from_str::<Accent>("\"#12345\"").is_err());
        assert!(serde_json::from_str::<Accent>("\"chartreuse\"").is_err());

        for (stored, percent) in [
            ("\"standard\"", 100),
            ("\"large\"", 115),
            ("\"larger\"", 130),
            ("125", 125),
            ("1000", TextSize::MAXIMUM_PERCENT),
            ("1", TextSize::MINIMUM_PERCENT),
        ] {
            let read: TextSize = serde_json::from_str(stored).expect(stored);
            assert_eq!(read.percent(), percent, "{stored}");
        }
        assert_eq!(serde_json::to_string(&TextSize::STANDARD).unwrap(), "100");
        assert_eq!(TextSize::default(), TextSize::STANDARD);
        assert_eq!(TextSize::from_percent(123).label(), "123%");
        assert!(serde_json::from_str::<TextSize>("\"huge\"").is_err());
    }

    #[test]
    fn lock_background_scrim_keeps_muted_text_readable_over_white() {
        let brightest = u32::from(255 - LOCK_SCRIM_ALPHA);
        let background = 0xff000000 | brightest << 16 | brightest << 8 | brightest;
        assert!(contrast(0xff969696, background) >= 4.5);
        assert!(contrast(0xffe07a7a, background) >= 4.5);
        assert_eq!(
            theme::Theme::original().palette.shell.lock_scrim.alpha(),
            LOCK_SCRIM_ALPHA,
            "the constant is Original's scrim"
        );
    }

    #[test]
    fn every_shipped_theme_keeps_its_lock_screen_readable_over_any_picture() {
        for shipped in theme::SHIPPED {
            let theme = theme::Theme::parse(shipped.file).expect("a shipped theme parses");
            let shell = &theme.palette.shell;
            for picture in [[255_u8; 3], [0; 3]] {
                let ground = shell.lock_scrim.over(picture);
                for (role, text) in [
                    ("text", shell.text),
                    ("lock_dim_text", shell.lock_dim_text),
                    ("status.error", shell.status.error),
                    ("seed", shell.seed),
                ] {
                    let ratio = contrast_ratio(text.over(ground), ground);
                    assert!(
                        ratio >= 4.5,
                        "{}: {role} reads {ratio:.2}:1 over {picture:?}",
                        theme.name
                    );
                }
            }
        }
    }

    #[test]
    fn settling_rejects_a_release_from_the_layout_that_was_replaced() {
        assert!(pointer_input(Some(true)));
        settle_targets(Some(crate::clock::behaviour() + TARGET_SETTLE));
        assert!(!pointer_input(Some(false)));
        assert!(!pointer_input(Some(true)));
        settle_targets(None);
        assert!(!pointer_input(Some(false)));
        assert!(pointer_input(Some(true)));
        assert!(pointer_input(Some(false)));
    }
}

#[cfg(test)]
mod font_owner_tests {
    use super::{InterfaceFont, MonospaceFont};
    use seeddesk_text::text_layout::fonts;

    #[test]
    fn font_choices_share_the_text_library_byte_owners() {
        for (font, bytes) in [
            (InterfaceFont::Sans, fonts::sans_bytes()),
            (InterfaceFont::Serif, fonts::serif_bytes()),
        ] {
            assert!(std::ptr::eq(font.bytes(), bytes));
        }
        assert!(std::ptr::eq(
            InterfaceFont::Original.bytes(),
            fonts::sans_bytes()
        ));
        for (font, bytes) in [
            (MonospaceFont::Regular, fonts::mono_bytes()),
            (MonospaceFont::Bold, fonts::mono_bold_bytes()),
        ] {
            assert!(std::ptr::eq(font.bytes(), bytes));
        }
    }
}
