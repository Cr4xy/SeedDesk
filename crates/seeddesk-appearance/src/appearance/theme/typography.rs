//! The faces a theme sets its text in, and the sizes it sets it at, by the
//! family of surfaces that sets it.

use super::super::{InterfaceFont, MonospaceFont};
use super::{forms, mutator, settings, shell, widgets};
use seeddesk_text::text_layout::fonts;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Text size and line room at the designed text size; surfaces scale both with user text size via
/// appearance::text_pixels and appearance::metric.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextStyle {
    /// The face's size, in logical pixels.
    pub size: f32,
    /// The room one line takes, in logical pixels.
    pub line_height: i32,
}

impl TextStyle {
    #[must_use]
    pub const fn new(size: f32, line_height: i32) -> Self {
        Self { size, line_height }
    }
}

/// Closed registry of bundled faces (or original); add a face only for a theme by placing its
/// licensed file in seeddesk-text/fonts/ and wiring Face::BUNDLED, Face::DRAWN, and
/// proportional_bytes/monospace_bytes (each program setting that kind compiles the bytes in).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Face {
    /// Each surface's own face, as it was drawn before themes existed.
    Original,
    DejavuSans,
    DejavuSerif,
    DejavuSansMono,
    DejavuSansMonoBold,
    /// A geometric display face of wide, squared letters, for numerals and
    /// titles read at a glance.
    Orbitron,
    SpaceGrotesk,
    Cabin,
    JetbrainsMono,
    /// A name this build does not bundle, which a published theme from a
    /// newer SeedDesk may carry. Drawn as [`Face::Original`]; a theme file
    /// naming one is refused ([`super::Theme::parse`]).
    Unbundled,
}

impl Face {
    /// Every face a theme may name.
    pub const BUNDLED: [Self; 9] = [
        Self::Original,
        Self::DejavuSans,
        Self::DejavuSerif,
        Self::DejavuSansMono,
        Self::DejavuSansMonoBold,
        Self::Orbitron,
        Self::SpaceGrotesk,
        Self::Cabin,
        Self::JetbrainsMono,
    ];

    /// Bundled faces drawn from bytes excluding DejaVu Sans and DejaVu Sans Mono (already carried
    /// by surfaces), ordered for one-time parsing indexed by Face::drawn_index.
    pub const DRAWN: [Self; 6] = [
        Self::DejavuSerif,
        Self::Orbitron,
        Self::SpaceGrotesk,
        Self::Cabin,
        Self::DejavuSansMonoBold,
        Self::JetbrainsMono,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::DejavuSans => "dejavu-sans",
            Self::DejavuSerif => "dejavu-serif",
            Self::DejavuSansMono => "dejavu-sans-mono",
            Self::DejavuSansMonoBold => "dejavu-sans-mono-bold",
            Self::Orbitron => "orbitron",
            Self::SpaceGrotesk => "space-grotesk",
            Self::Cabin => "cabin",
            Self::JetbrainsMono => "jetbrains-mono",
            Self::Unbundled => "unbundled",
        }
    }

    fn named(name: &str) -> Self {
        Self::BUNDLED
            .into_iter()
            .find(|face| face.name() == name)
            .unwrap_or(Self::Unbundled)
    }

    /// Kept separate from monospace_bytes so programs without code views do not embed monospace
    /// fonts.
    #[must_use]
    pub fn proportional_bytes(self) -> Option<&'static [u8]> {
        match self {
            Self::DejavuSerif => Some(InterfaceFont::Serif.bytes()),
            Self::Orbitron => Some(fonts::orbitron_bytes()),
            Self::SpaceGrotesk => Some(fonts::space_grotesk_bytes()),
            Self::Cabin => Some(fonts::cabin_bytes()),
            _ => None,
        }
    }

    /// Compiled-in font bytes for DRAWN monospace faces only (None for DejaVu Sans Mono and
    /// non-monospace faces).
    #[must_use]
    pub fn monospace_bytes(self) -> Option<&'static [u8]> {
        match self {
            Self::DejavuSansMonoBold => Some(MonospaceFont::Bold.bytes()),
            Self::JetbrainsMono => Some(fonts::jetbrains_mono_bytes()),
            _ => None,
        }
    }

    #[must_use]
    pub fn drawn_index(self) -> Option<usize> {
        Self::DRAWN.iter().position(|drawn| *drawn == self)
    }

    /// Only monospace faces may set code, and only non-monospace faces may set other roles
    /// (enforced by Faces::refusal).
    #[must_use]
    pub const fn is_monospace(self) -> bool {
        matches!(
            self,
            Self::DejavuSansMono | Self::DejavuSansMonoBold | Self::JetbrainsMono
        )
    }

    /// Equivalent InterfaceFont for programs (such as GTK toolkits) that only accept InterfaceFont.
    #[must_use]
    pub const fn interface(self) -> Option<InterfaceFont> {
        match self {
            Self::Original => Some(InterfaceFont::Original),
            Self::DejavuSans => Some(InterfaceFont::Sans),
            Self::DejavuSerif => Some(InterfaceFont::Serif),
            _ => None,
        }
    }

    #[must_use]
    pub const fn monospace(self) -> Option<MonospaceFont> {
        match self {
            Self::Original | Self::DejavuSansMono => Some(MonospaceFont::Regular),
            Self::DejavuSansMonoBold => Some(MonospaceFont::Bold),
            _ => None,
        }
    }

    /// Fontconfig family (and style when a specific cut) for toolkit lookups; None for Original and
    /// Unbundled, which have no single name.
    #[must_use]
    pub const fn font_name(self) -> Option<&'static str> {
        match self {
            Self::Original | Self::Unbundled => None,
            Self::DejavuSans => Some("DejaVu Sans"),
            Self::DejavuSerif => Some("DejaVu Serif"),
            Self::DejavuSansMono => Some("DejaVu Sans Mono"),
            Self::DejavuSansMonoBold => Some("DejaVu Sans Mono Bold"),
            Self::Orbitron => Some("Orbitron"),
            Self::SpaceGrotesk => Some("Space Grotesk"),
            Self::Cabin => Some("Cabin"),
            Self::JetbrainsMono => Some("JetBrains Mono"),
        }
    }

    /// Only the desktop calls this so other binaries do not embed every font and license file.
    #[must_use]
    pub fn installed_files(self) -> Option<[FaceFile; 2]> {
        let (face, license) = match self {
            Self::Orbitron => (
                FaceFile::new("Orbitron.ttf", fonts::orbitron_bytes()),
                FaceFile::new("LICENSE-Orbitron.txt", fonts::ORBITRON_LICENSE),
            ),
            Self::SpaceGrotesk => (
                FaceFile::new("SpaceGrotesk-Regular.ttf", fonts::space_grotesk_bytes()),
                FaceFile::new("LICENSE-SpaceGrotesk.txt", fonts::SPACE_GROTESK_LICENSE),
            ),
            Self::Cabin => (
                FaceFile::new("Cabin.ttf", fonts::cabin_bytes()),
                FaceFile::new("LICENSE-Cabin.txt", fonts::CABIN_LICENSE),
            ),
            Self::JetbrainsMono => (
                FaceFile::new("JetBrainsMono.ttf", fonts::jetbrains_mono_bytes()),
                FaceFile::new("LICENSE-JetBrainsMono.txt", fonts::JETBRAINS_MONO_LICENSE),
            ),
            Self::Original
            | Self::DejavuSans
            | Self::DejavuSerif
            | Self::DejavuSansMono
            | Self::DejavuSansMonoBold
            | Self::Unbundled => return None,
        };
        Some([face, license])
    }

    /// The names a theme may give `role`, for a refusal to list.
    fn offered(role: FaceRole) -> String {
        Self::BUNDLED
            .into_iter()
            .filter(|face| Faces::fits(role, *face))
            .map(Self::name)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Serialize for Face {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for Face {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::named(&String::deserialize(deserializer)?))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaceFile {
    pub name: &'static str,
    pub bytes: &'static [u8],
}

impl FaceFile {
    const fn new(name: &'static str, bytes: &'static [u8]) -> Self {
        Self { name, bytes }
    }
}

/// What a line of text is, by which of a theme's faces sets it. Text that
/// says nothing else is interface text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FaceRole {
    /// Labels, names and body text.
    #[default]
    Interface,
    Heading,
    /// Numerals read at a glance: the clock, the lock screen's time, a
    /// stopwatch's face.
    Display,
    Monospace,
}

impl FaceRole {
    pub const ALL: [Self; 4] = [
        Self::Interface,
        Self::Heading,
        Self::Display,
        Self::Monospace,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Interface => "interface",
            Self::Heading => "heading",
            Self::Display => "display",
            Self::Monospace => "monospace",
        }
    }
}

/// Theme faces per role; "Original SeedDesk fonts" and regular monospace defer to the theme, while
/// any explicit user choice overrides it (Faces::chosen).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Faces {
    pub interface: Face,
    /// Titles and headings; `original` sets them in the interface face.
    pub heading: Face,
    /// Numerals read at a glance, such as the clock; `original` sets them in
    /// the interface face.
    pub display: Face,
    /// Code, terminals and other fixed-width text: a monospace face only.
    pub monospace: Face,
}

impl Faces {
    pub const ORIGINAL: Self = Self {
        interface: Face::Original,
        heading: Face::Original,
        display: Face::Original,
        monospace: Face::Original,
    };

    #[must_use]
    pub const fn named(self, role: FaceRole) -> Face {
        match role {
            FaceRole::Interface => self.interface,
            FaceRole::Heading => self.heading,
            FaceRole::Display => self.display,
            FaceRole::Monospace => self.monospace,
        }
    }

    /// The face `role` text is set in under this theme alone: a heading or
    /// display face the theme leaves `original` is its interface face.
    /// [`Face::Original`] stands for each surface's own face.
    #[must_use]
    pub const fn get(self, role: FaceRole) -> Face {
        match (role, self.named(role)) {
            (FaceRole::Heading | FaceRole::Display, Face::Original) => self.interface,
            (_, face) => face,
        }
    }

    /// The face `role` text is set in for a person who chose `interface` and
    /// `monospace`: a face they chose for every window wins over the theme's,
    /// for headings and numerals as for the rest of the interface.
    #[must_use]
    pub const fn chosen(
        self,
        role: FaceRole,
        interface: InterfaceFont,
        monospace: MonospaceFont,
    ) -> Face {
        match (role, interface, monospace) {
            (FaceRole::Monospace, _, MonospaceFont::Bold) => Face::DejavuSansMonoBold,
            (FaceRole::Monospace, _, MonospaceFont::Regular) | (_, InterfaceFont::Original, _) => {
                self.get(role)
            }
            (_, InterfaceFont::Sans, _) => Face::DejavuSans,
            (_, InterfaceFont::Serif, _) => Face::DejavuSerif,
        }
    }

    fn fits(role: FaceRole, face: Face) -> bool {
        match (role, face) {
            (_, Face::Original) => true,
            (_, Face::Unbundled) => false,
            (FaceRole::Monospace, face) => face.is_monospace(),
            (_, face) => !face.is_monospace(),
        }
    }

    /// The faces this theme names that programs finding faces through
    /// fontconfig can find only once they are installed for them
    /// ([`Face::installed_files`]), each once, in [`Face::BUNDLED`] order.
    #[must_use]
    pub fn installed(self) -> Vec<Face> {
        let drawable = self.drawable();
        Face::BUNDLED
            .into_iter()
            .filter(|face| {
                face.installed_files().is_some()
                    && FaceRole::ALL
                        .into_iter()
                        .any(|role| drawable.named(role) == *face)
            })
            .collect()
    }

    /// The faces as this build can draw them: a face it does not bundle, or
    /// one named where it does not fit, is each surface's own.
    #[must_use]
    pub fn drawable(self) -> Self {
        let fitted = |role| {
            let face = self.named(role);
            if Self::fits(role, face) {
                face
            } else {
                Face::Original
            }
        };
        Self {
            interface: fitted(FaceRole::Interface),
            heading: fitted(FaceRole::Heading),
            display: fitted(FaceRole::Display),
            monospace: fitted(FaceRole::Monospace),
        }
    }

    pub fn refusal(self) -> Option<String> {
        FaceRole::ALL
            .into_iter()
            .find(|role| !Self::fits(*role, self.named(*role)))
            .map(|role| {
                let kind = if role == FaceRole::Monospace {
                    "a bundled monospace face"
                } else {
                    "a bundled proportional face"
                };
                format!(
                    "its {} face is not {kind}; name one of {}",
                    role.name(),
                    Face::offered(role)
                )
            })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Typography {
    pub faces: Faces,
    pub shell: shell::ShellTypography,
    pub widgets: widgets::WidgetTypography,
    pub forms: forms::FormTypography,
    pub settings: settings::SettingsTypography,
    pub mutator: mutator::MutatorTypography,
}

impl Typography {
    pub const ORIGINAL: Self = Self {
        faces: Faces::ORIGINAL,
        shell: shell::ShellTypography::ORIGINAL,
        widgets: widgets::WidgetTypography::ORIGINAL,
        forms: forms::FormTypography::ORIGINAL,
        settings: settings::SettingsTypography::ORIGINAL,
        mutator: mutator::MutatorTypography::ORIGINAL,
    };

    /// The sizes, in logical pixels, a theme may set any of its text at.
    /// Text far smaller or larger than this cannot be relied on to say what
    /// the lock screen and the other trusted surfaces need it to say.
    pub const SIZES: std::ops::RangeInclusive<f32> = 8.0..=96.0;

    /// All size roles by path below typography (None if non-finite). Works without a field list
    /// because every number in family typography is a logical-pixel size except line_height.
    #[must_use]
    pub fn sizes(&self) -> Vec<(String, Option<f32>)> {
        fn gather(value: &serde_json::Value, path: &str, sizes: &mut Vec<(String, Option<f32>)>) {
            match value {
                serde_json::Value::Object(fields) => {
                    for (name, field) in fields {
                        if name != "line_height" {
                            gather(field, &format!("{path}.{name}"), sizes);
                        }
                    }
                }
                // JSON has no infinity or NaN: such a size is written null.
                serde_json::Value::Null => sizes.push((path.to_owned(), None)),
                serde_json::Value::Number(number) => sizes.push((
                    path.to_owned(),
                    number
                        .as_f64()
                        .map(|size| size as f32)
                        .filter(|size| size.is_finite()),
                )),
                _ => {}
            }
        }
        let families = [
            ("shell", serde_json::to_value(self.shell)),
            ("widgets", serde_json::to_value(&self.widgets)),
            ("forms", serde_json::to_value(&self.forms)),
            ("settings", serde_json::to_value(&self.settings)),
            ("mutator", serde_json::to_value(&self.mutator)),
        ];
        let mut sizes = Vec::new();
        for (family, written) in families {
            let written = written.expect("typography is plain data and always serializes");
            gather(&written, &format!("typography.{family}"), &mut sizes);
        }
        sizes
    }
}
