//! Theme data across 5 surface families; Original matches themes/original.json with WCAG AA
//! adjustments, current() falls back Published -> build copy -> Original, and high contrast is
//! applied separately via appearance::presented_argb.
//! Every theme in SHIPPED and proportional face in Face::BUNDLED is automatically checked at 100%
//! and 200% by
//! desktop::tests::themed_shell::every_theme_and_face_keeps_the_heaviest_shell_scenes_within_the_broker_s_budget
//! in crates/seeddesk-desktop.

use super::{Accent, Preferences, CURRENT};
use serde::{Deserialize, Deserializer, Serialize};
use std::cell::{Cell, RefCell};
use std::sync::Arc;

pub(crate) mod accent;
pub mod braid;
pub mod bundle;
pub mod bundle_assets;
mod color;
pub mod contours;
#[cfg(test)]
mod contract_tests;
pub mod daylight;
pub mod dimensions;
#[cfg(test)]
mod draft_tests;
pub mod elevation;
pub mod flock;
pub mod flow_print;
pub mod forms;
pub mod granular;
pub mod growth;
pub mod icons;
pub mod inlay;
pub mod kinegram;
pub mod magnetism;
pub mod motion;
pub mod mutator;
pub mod optics;
#[cfg(test)]
mod particle_tests;
pub mod particles;
pub mod photogram;
pub mod pointer_flair;
pub mod probe;
pub mod published;
pub mod puppet;
#[cfg(test)]
mod reaction_tests;
pub mod reactions;
pub mod readability;
#[cfg(test)]
mod readability_tests;
pub mod report;
pub mod repository;
pub mod route;
pub mod scenes;
pub mod settings;
pub mod shape;
pub mod shell;
mod shipped;
pub mod skins;
#[cfg(test)]
mod sound_tests;
pub mod sounds;
pub mod spacing;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod typography;
pub mod widgets;

pub use accent::{AccentGround, AccentRoles};
pub use bundle::{
    budgets_for_trust, ApprovedThemeModule, AssetDecodeBudgets, AssetThemeSource, BundleAsset,
    BundleAssetKind, BundleMaterial, BundleMaterialRole, BundleWasmModule, ModuleDigest,
    ThemeBundleSpec, WasmDecorationLayer, WasmOriginPolicy, WasmTrustContext, BUNDLE_SCHEMA,
};
pub use color::Color;
pub use elevation::{Elevation, Shadow};
pub use icons::{IconCorners, IconFill, Icons, PagePictures, Pointer};
pub use motion::Motion;
pub use published::{Published, MAX_PUBLISHED_BYTES, PUBLISHED_SCHEMA};
pub use reactions::Reactions;
pub use scenes::Scenes;
pub use shape::{CornerStyle, RadiusScale, Shape};
pub use shipped::{carried, named, scheme_of, shipped, Shipped, SHIPPED};
pub use skins::Skins;
pub use spacing::Spacing;
pub use typography::{Face, FaceFile, FaceRole, Faces, TextStyle, Typography};

pub const ORIGINAL_NAME: &str = "original";

/// The version of the theme file format this SeedDesk reads and writes. A
/// file written for another version is refused rather than half read.
pub const FILE_SCHEMA: u32 = 1;

/// The longest local theme name. Qualified repository references have their
/// own bound, [`repository::MAX_REFERENCE_BYTES`].
pub const MAX_NAME_BYTES: usize = 64;

/// Whether a theme draws light text on dark surfaces or dark text on light
/// ones, which is what applications are told as the color scheme they run
/// under.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scheme {
    #[default]
    Dark,
    Light,
}

/// A still illustration built into the desktop generation. A theme chooses
/// a print by name, never a file to open on the person's machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopPrint {
    Koi,
}

impl DesktopPrint {
    /// Only the desktop and the Settings preview need the bytes. Decode
    /// them off the window thread, on each consumer's picture worker.
    pub fn png(self) -> &'static [u8] {
        match self {
            Self::Koi => include_bytes!("../../themes/kohaku.png"),
        }
    }

    /// A still picture needs no motion clock. Respect both switches that
    /// ask for the theme's plain ground instead of background art.
    pub fn current() -> Option<Self> {
        if super::high_contrast() || !super::screen_effects() {
            return None;
        }
        with(|theme| theme.desktop_print)
    }

    /// Both the desktop and Settings fill from the centre, turning the
    /// composition clockwise with a portrait display to keep the pair together.
    pub fn sample(self, image: &super::Image, [w, h]: [u32; 2], [x, y]: [u32; 2]) -> [u8; 4] {
        const FILL: super::Background = super::Background::Image {
            asset: String::new(),
            placement: super::Placement::Fill,
            position: [500, 500],
            backing: [0; 3],
        };
        if w < h {
            image.sample(&FILL, [h, w], [y, w.saturating_sub(1).saturating_sub(x)])
        } else {
            image.sample(&FILL, [w, h], [x, y])
        }
    }
}

/// Complete theme specification; every field and role must be explicitly present (missing or
/// unknown fields are refused so themes never borrow omitted values).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Theme {
    pub schema: u32,
    /// The name a preference stores and a theme file is found by.
    pub name: String,
    pub label: String,
    pub scheme: Scheme,
    /// Whether the theme keeps its own accent roles when a person has chosen
    /// an accent colour. A theme whose accent is part of its design says so;
    /// every other theme takes the person's colour ([`Theme::resolved`]).
    pub keeps_own_accent: bool,
    /// The colours every family's accent-type roles take instead of their
    /// own. Original leaves them unset (`null`), so each surface keeps its
    /// own green; a person's chosen accent sets them.
    pub accent: AccentRoles,
    pub palette: Palette,
    pub typography: Typography,
    pub shape: Shape,
    pub spacing: Spacing,
    pub elevation: Elevation,
    /// The skin variant each kind of control is drawn by; Original names
    /// none, so every control keeps its standard painter.
    pub skins: Skins,
    /// Every desktop event sound, including the native countdown alarm.
    pub sounds: sounds::Sounds,
    /// How the icon set and the pointer are drawn.
    pub icons: Icons,
    pub motion: Motion,
    /// Theme reactions to events (notifications, passing gates, screenshots) beyond words; omitted
    /// from JSON when empty so Original and pre-reactions files keep their format.
    #[serde(default, skip_serializing_if = "Reactions::is_empty")]
    pub reactions: Reactions,
    /// What is laid over the whole composed screen: nothing (`null`), or
    /// layers of SeedDesk's screen effects with their parameters
    /// ([`super::effect`]). Original and Paper lay nothing.
    pub effect: Option<Vec<super::effect::Layer>>,
    #[serde(default, skip_serializing_if = "particles::Particles::is_empty")]
    pub particles: particles::Particles,
    #[serde(default, skip_serializing_if = "daylight::Daylight::is_empty")]
    pub daylight: daylight::Daylight,
    /// A fixed print in place of the desktop colour on the built-in background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_print: Option<DesktopPrint>,
    /// Passive measurement of the gaps between ordinary windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<dimensions::Dimensions>,
    /// A measured page of host poetry flowing around ordinary windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_print: Option<flow_print::FlowPrint>,
    /// Living background drawn beneath desktop icons and all windows while keeping the theme's own
    /// background; omitted when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub living_background: Option<super::living_background::Spec>,
    /// A field displaced by the edges of visible windows, instead of
    /// a print or a timed program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wave_field: Option<super::living_background::WaveField>,
    /// A fixed cast flying between free formations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flock: Option<flock::Flock>,
    /// A finite granular bed supported by window tops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granular: Option<granular::Granular>,
    /// Pairs of fitted pieces in the space between windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inlay: Option<inlay::Inlay>,
    /// Dispersive glass and specular reflections from ordinary window edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optics: Option<optics::Optics>,
    /// A group of followers travelling through open desktop space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<route::Route>,
    /// A jointed figure on a paper stage behind the desktop grid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub puppet: Option<puppet::Puppet>,
    /// A bounded ribbon braid made by crossing windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub braid: Option<braid::Braid>,
    /// An exposure made by carrying an ordinary window over coated paper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photogram: Option<photogram::Photogram>,
    /// Nested depth and elevation lines driven by ordinary window geometry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contours: Option<contours::Contours>,
    /// Rooted shoots that compete for light between ordinary windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub growth: Option<growth::Growth>,
    /// Signed window dipoles observed by filings and compass needles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnetism: Option<magnetism::Magnetism>,
    /// A bank of strings plucked by a dragged window corner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strings: Option<strings::Strings>,
    /// A spatially registered print in spare title-bar space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinegram: Option<kinegram::Kinegram>,
    /// Short scenes played on lock, unlock, session end, and wake; omitted from JSON when empty for
    /// backwards compatibility.
    #[serde(default, skip_serializing_if = "Scenes::is_empty")]
    pub scenes: Scenes,
    /// Bundled files, WGSL materials, and WebAssembly module beside the JSON; omitted when none for
    /// backwards compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<bundle::ThemeBundleSpec>,
}

/// Interface colours by surface family; content colours (documents, artwork, Paint's palette,
/// syntax/terminal, chart series, game scenes) must never appear here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Palette {
    pub shell: shell::ShellPalette,
    pub widgets: widgets::WidgetPalette,
    pub forms: forms::FormPalette,
    pub settings: settings::SettingsPalette,
    pub mutator: mutator::MutatorPalette,
}

impl Theme {
    /// SeedDesk's original appearance, as it was drawn before themes existed
    /// with the roles WCAG AA needed raised: the parse of its file, which
    /// every build carries.
    #[must_use]
    pub fn original() -> Self {
        shipped::original().clone()
    }

    /// Reads a theme file, refusing an unknown or missing field, a file
    /// written for another format, and a name no preference could hold.
    pub fn parse(written: &str) -> Result<Self, String> {
        let theme: Self = serde_json::from_str(written)
            .map_err(|error| format!("The theme file could not be read: {error}"))?;
        if !is_file_name(&theme.name) {
            return Err(
                "The file's name is not a theme name: use at most 64 lowercase letters, digits and dashes, starting with a letter."
                    .into(),
            );
        }
        theme.validate()?;
        Ok(theme)
    }

    pub fn validate(&self) -> Result<(), String> {
        self.validate_structure()?;
        self.validate_drawable()
    }

    /// The rules each theme meets beyond its structure: positive
    /// denominators, bounded text sizes and an opaque curtain. Catalogue
    /// admission checks exactly these per theme.
    fn validate_drawable(&self) -> Result<(), String> {
        self.validate_positive_metrics()?;
        self.validate_text_sizes()?;
        self.validate_opaque_curtain()
    }

    // Every check but the drawing rules. A catalogue runs it beside each
    // entry's identity checks.
    fn validate_structure(&self) -> Result<(), String> {
        if self.schema != FILE_SCHEMA {
            return Err(format!(
                "The theme {:?} was written for another SeedDesk version.",
                self.name
            ));
        }
        if !is_file_name(&self.name) && repository::split_reference(&self.name).is_none() {
            return Err(format!(
                "{:?} is not a theme name: use lowercase letters, digits and dashes.",
                self.name
            ));
        }
        if self.label.len() > 256 {
            return Err(format!(
                "The theme {:?} has a label that is too long. Use a shorter label.",
                self.name
            ));
        }
        if self.label.trim().is_empty() || self.label.chars().any(char::is_control) {
            return Err(format!("The theme {:?} needs a label to show.", self.name));
        }
        if let Some(refusal) = self.typography.faces.refusal() {
            return Err(format!(
                "The theme {:?} cannot be drawn: {refusal}.",
                self.name
            ));
        }
        self.shape
            .validate()
            .map_err(|refusal| format!("The theme {:?} cannot be drawn: {refusal}.", self.name))?;
        self.sounds.validate()?;
        self.icons
            .validate()
            .map_err(|refusal| format!("The theme {:?} cannot be drawn: {refusal}.", self.name))?;
        self.motion
            .validate()
            .map_err(|reason| format!("The theme {:?} cannot move: {reason}.", self.name))?;
        self.scenes
            .validate()
            .map_err(|reason| format!("The theme {:?} cannot move: {reason}.", self.name))?;
        self.reactions
            .validate()
            .map_err(|reason| format!("The theme {:?} cannot react: {reason}.", self.name))?;
        if let Some(layers) = &self.effect {
            super::effect::validate(layers).map_err(|reason| {
                format!("The theme {:?} cannot be drawn: {reason}.", self.name)
            })?;
        }
        if self.name == ORIGINAL_NAME && !self.particles.is_empty() {
            return Err("Original sends no particles flying.".into());
        }
        self.particles
            .validate()
            .map_err(|reason| format!("The theme {:?} cannot be drawn: {reason}.", self.name))?;
        self.validate_background()?;
        if let Some(print) = &self.kinegram {
            if self.name == ORIGINAL_NAME || self.bundle.is_some() {
                return Err(
                    "Choose a moving print outside Original and without a theme bundle.".into(),
                );
            }
            print.validate()?;
        }
        self.daylight.validate(self).map_err(|reason| {
            format!(
                "The theme {:?} cannot turn with the day: {reason}.",
                self.name
            )
        })?;
        if self.name == ORIGINAL_NAME && self.bundle.is_some() {
            return Err("Original carries no Theme Bundle 2.0.".into());
        }
        if let Some(bundle) = &self.bundle {
            let bundled =
                |reason: String| format!("The theme {:?} cannot be drawn: {reason}", self.name);
            bundle.validate().map_err(bundled)?;
            if repository::split_reference(&self.name).is_some() {
                bundle.validate_for_repository().map_err(bundled)?;
            }
        }
        Ok(())
    }

    fn validate_background(&self) -> Result<(), String> {
        if self.desktop_print.is_some() && self.living_background.is_some() {
            return Err("Choose either a desktop print or a living background.".into());
        }
        // A reactive background owns the desktop behind the icons. Check
        // its alternatives together so a new kind excludes every other one.
        let mut reactive = [
            self.wave_field.is_some().then_some("wave field"),
            self.flow_print.is_some().then_some("flowing page"),
            self.route.is_some().then_some("route"),
            self.dimensions.is_some().then_some("dimension drawing"),
            self.puppet.is_some().then_some("puppet"),
            self.flock.is_some().then_some("flock"),
            self.granular.is_some().then_some("granular bed"),
            self.inlay.is_some().then_some("fitted inlay"),
            self.optics.is_some().then_some("prism"),
            self.braid.is_some().then_some("ribbon loom"),
            self.photogram.is_some().then_some("photogram"),
            self.contours.is_some().then_some("contour chart"),
            self.growth.is_some().then_some("growing tree"),
            self.magnetism.is_some().then_some("magnetic field"),
            self.strings.is_some().then_some("string bank"),
        ]
        .into_iter()
        .flatten();
        if let Some(kind) = reactive.next() {
            if self.name == ORIGINAL_NAME {
                return Err(format!("Original has no {kind}."));
            }
            if self.bundle.is_some()
                && (self.puppet.is_some()
                    || self.optics.is_some()
                    || self.braid.is_some()
                    || self.photogram.is_some()
                    || self.contours.is_some()
                    || self.growth.is_some()
                    || self.magnetism.is_some()
                    || self.strings.is_some()
                    || self.flock.is_some()
                    || self.granular.is_some()
                    || self.inlay.is_some())
            {
                return Err(format!("Choose a {kind} without a theme bundle."));
            }
            if self.desktop_print.is_some()
                || self.living_background.is_some()
                || reactive.next().is_some()
            {
                return Err(format!(
                    "Choose a {kind} on its own, without another desktop background."
                ));
            }
        }
        if let Some(field) = self.wave_field {
            field.validate()?;
        }
        if let Some(page) = self.flow_print {
            page.validate()?;
        }
        if let Some(route) = &self.route {
            route.validate()?;
        }
        if let Some(spec) = self.dimensions {
            spec.validate()?;
        }
        if let Some(puppet) = self.puppet {
            puppet.validate()?;
        }
        if let Some(flock) = &self.flock {
            flock.validate()?;
        }
        if let Some(bed) = self.granular {
            bed.validate()?;
        }
        if let Some(spec) = self.inlay {
            spec.validate()?;
        }
        if let Some(optics) = self.optics {
            optics.validate()?;
        }
        if let Some(braid) = self.braid {
            braid.validate()?;
        }
        if let Some(print) = self.photogram {
            print.validate()?;
        }
        if let Some(chart) = &self.contours {
            chart.validate()?;
        }
        if let Some(spec) = self.growth {
            spec.validate()?;
        }
        if let Some(spec) = &self.magnetism {
            spec.validate()?;
        }
        if let Some(strings) = &self.strings {
            strings.validate()?;
        }
        if let Some(background) = &self.living_background {
            super::living_background::validate(background).map_err(|reason| {
                format!("The theme {:?} cannot be drawn: {reason}.", self.name)
            })?;
        }
        Ok(())
    }

    /// Ensures the curtain hiding the desktop behind the lock screen, shutdown confirmation, and
    /// authentication sheet is opaque across all daylight steps; the shell forces opacity
    /// regardless, but validation rejects translucent ones to warn authors.
    fn validate_opaque_curtain(&self) -> Result<(), String> {
        let failed = self
            .daylight
            .non_opaque_curtain(self.palette.shell.curtain)
            .map_err(|reason| {
                format!(
                    "The theme {:?} cannot turn with the day: {reason}.",
                    self.name
                )
            })?;
        if let Some(step) = failed {
            return Err(format!(
                "The theme {:?} cannot be drawn: shell.curtain must be opaque (at {}).",
                self.name,
                step.label()
            ));
        }
        Ok(())
    }

    /// Every text size is a finite number within [`Typography::SIZES`]. A
    /// theme dresses the lock screen and the authentication sheet as well as
    /// everything else, and text there has to be legible as text.
    fn validate_text_sizes(&self) -> Result<(), String> {
        let sizes = Typography::SIZES;
        let refused: Vec<String> = self
            .typography
            .sizes()
            .into_iter()
            .filter(|(_, size)| !size.is_some_and(|size| sizes.contains(&size)))
            .map(|(path, size)| match size {
                Some(size) => format!("{path} is {size}"),
                None => format!("{path} is not a number"),
            })
            .collect();
        if refused.is_empty() {
            return Ok(());
        }
        Err(format!(
            "The theme {:?} sets text too small or too large: every text size must be from {} to {} logical pixels ({}).",
            self.name,
            sizes.start(),
            sizes.end(),
            refused.into_iter().take(8).collect::<Vec<_>>().join("; ")
        ))
    }

    fn validate_positive_metrics(&self) -> Result<(), String> {
        let metrics = [
            (
                "spacing.shell.start_row_height",
                self.spacing.shell.start_row_height,
            ),
            (
                "typography.shell.detail.line_height",
                self.typography.shell.detail.line_height,
            ),
            (
                "spacing.widgets.shared_row_height",
                self.spacing.widgets.shared_row_height,
            ),
        ];
        let mut refusal = String::new();
        for (field, value) in metrics {
            if value <= 0 {
                use std::fmt::Write;
                if !refusal.is_empty() {
                    refusal.push_str("; ");
                }
                let _ = write!(refusal, "{field} must be greater than zero (got {value})");
            }
        }
        if refusal.is_empty() {
            Ok(())
        } else {
            Err(format!("The theme {:?}: {refusal}.", self.name))
        }
    }

    /// Resolves a chosen accent via AccentRoles::chosen_on unless keeps_own_accent is set, applying
    /// it to each family's accent roles while preserving each role's original opacity; Original
    /// leaves the theme as written except for its own accent roles.
    #[must_use]
    pub fn resolved(mut self, accent: Accent) -> Self {
        if !self.keeps_own_accent {
            if let Some(chosen) = accent.chosen_rgb() {
                self.accent = AccentRoles::chosen_on(chosen, &AccentGround::of(&self));
            }
        }
        let roles = self.accent;
        self.palette.shell.follow(&roles);
        self.palette.widgets.follow(&roles);
        self.palette.forms.follow(&roles);
        self.palette.settings.follow(&roles);
        self.palette.mutator.follow(&roles);
        self
    }

    /// Selects the active theme in order: matching generation Published (already accent-resolved)
    /// -> this build's copy -> Original, resolving the chosen accent into the latter two.
    #[must_use]
    pub fn chosen(preferences: &Preferences, published: Option<&Published>) -> Self {
        if let Some(published) = published.filter(|published| published.describes(preferences)) {
            return published.theme.clone();
        }
        (if repository::split_reference(preferences.theme.as_str()).is_some() {
            repository::available().resolve(preferences.theme.as_str())
        } else {
            named(preferences.theme.as_str())
        })
        .unwrap_or_else(Self::original)
        .resolved(preferences.accent)
    }
}

/// Whether `name` is one a theme file may be called: lowercase letters,
/// digits and dashes, starting with a letter.
#[must_use]
pub fn is_file_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Preference theme identifier; omitted when Original (like high contrast) so pre-theme SeedDesk
/// builds can still read the profile, and unshipped names are kept verbatim while drawing Original.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct ThemeName(String);

impl ThemeName {
    #[must_use]
    pub fn original() -> Self {
        Self(ORIGINAL_NAME.to_owned())
    }

    /// Validates preference-safe theme names (<= MAX_NAME_BYTES or qualified repository reference,
    /// no control chars); does not check ThemeName::is_shipped so dropped themes remain loadable.
    pub fn new(name: &str) -> Result<Self, String> {
        let maximum = if name.starts_with("repository:") {
            repository::MAX_REFERENCE_BYTES
        } else {
            MAX_NAME_BYTES
        };
        if name.is_empty()
            || name.len() > maximum
            || name.chars().any(char::is_control)
            || (name.starts_with("repository:") && repository::split_reference(name).is_none())
        {
            return Err("The saved theme name is invalid. Choose the theme again.".into());
        }
        Ok(Self(name.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_original(&self) -> bool {
        self.0 == ORIGINAL_NAME
    }

    /// Whether this build carries the theme, rather than drawing Original in
    /// its place.
    #[must_use]
    pub fn is_shipped(&self) -> bool {
        carried().iter().any(|shipped| shipped.name == self.0)
    }
}

impl Default for ThemeName {
    fn default() -> Self {
        Self::original()
    }
}

impl<'de> Deserialize<'de> for ThemeName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Self::new(&name).map_err(serde::de::Error::custom)
    }
}

struct Resolution {
    accent: Accent,
    theme: ThemeName,
    published: Option<Arc<Published>>,
    catalogue: Arc<repository::AvailableThemes>,
}

impl Resolution {
    fn of(adopted: &super::Snapshot) -> Self {
        Self {
            accent: adopted.preferences.accent,
            theme: adopted.preferences.theme.clone(),
            published: adopted.theme.clone(),
            catalogue: repository::available(),
        }
    }

    fn describes(&self, adopted: &super::Snapshot) -> bool {
        self.accent == adopted.preferences.accent
            && self.theme == adopted.preferences.theme
            && Arc::ptr_eq(&self.catalogue, &repository::available())
            && match (&self.published, &adopted.theme) {
                (Some(mine), Some(theirs)) => Arc::ptr_eq(mine, theirs),
                (None, None) => true,
                _ => false,
            }
    }
}

/// The theme this thread last resolved, and whether it was found to be the
/// one the adopted appearance and the available themes ask for.
struct Resolved {
    checked: Cell<bool>,
    held: RefCell<Option<(Resolution, Arc<Theme>)>>,
}

thread_local! {
    static RESOLVED: Resolved = const {
        Resolved {
            checked: Cell::new(false),
            held: RefCell::new(None),
        }
    };
}

/// Marks the thread-local resolved theme for revalidation on the next lookup; called only by
/// super::adopt and repository::adopt_available, and subsequent lookups skip comparison.
pub(super) fn recheck() {
    RESOLVED.with(|resolved| resolved.checked.set(false));
}

/// Out-of-line (#[cold] #[inline(never)]) so moving large Theme values does not inflate every
/// lookup's stack frame.
#[cold]
#[inline(never)]
fn resolve(resolved: &Resolved) -> Arc<Theme> {
    CURRENT.with(|adopted| {
        let adopted = adopted.borrow();
        if let Some((resolved_for, theme)) = resolved.held.borrow().as_ref() {
            if resolved_for.describes(&adopted) {
                resolved.checked.set(true);
                return Arc::clone(theme);
            }
        }
        let theme = Arc::new(Theme::chosen(
            &adopted.preferences,
            adopted.theme.as_deref(),
        ));
        // A reader that adopted another appearance still holds the theme it
        // reads. Its lookups are answered exactly and the next one after it
        // finishes keeps its answer.
        if let Ok(mut held) = resolved.held.try_borrow_mut() {
            *held = Some((Resolution::of(&adopted), Arc::clone(&theme)));
            resolved.checked.set(true);
        }
        theme
    })
}

/// Use the embedded file directly. Even the name "original" can refer
/// to different data in a preview or a published appearance.
pub(super) fn trusted_original() -> &'static Arc<Theme> {
    static ORIGINAL: std::sync::OnceLock<Arc<Theme>> = std::sync::OnceLock::new();
    ORIGINAL.get_or_init(|| {
        let original = shipped::built_in()
            .named(ORIGINAL_NAME)
            .expect("SeedDesk carries Original");
        Arc::new(original.clone())
    })
}

fn with_held<R>(read: impl FnOnce(&Arc<Theme>) -> R) -> R {
    if super::TrustedSurface::active() {
        return read(trusted_original());
    }
    with_adopted(read)
}

/// Which optional sound settings the selected theme provides. Settings
/// still edits these when the microphone controls use the built-in style.
#[must_use]
pub fn sound_switches() -> (bool, bool) {
    with_adopted(|theme| {
        (
            theme.sounds.ambient.is_some(),
            theme.sounds.typing.is_some(),
        )
    })
}

fn with_adopted<R>(read: impl FnOnce(&Arc<Theme>) -> R) -> R {
    RESOLVED.with(|resolved| {
        if resolved.checked.get() {
            if let Some((_, theme)) = resolved.held.borrow().as_ref() {
                return read(theme);
            }
        }
        read(&resolve(resolved))
    })
}

/// Returns the accent-resolved theme for this thread's adopted appearance (super::adopt via
/// Theme::chosen), cached per appearance so surfaces can call it every paint.
#[must_use]
pub fn current() -> Arc<Theme> {
    with_held(Arc::clone)
}

pub fn with<R>(read: impl FnOnce(&Theme) -> R) -> R {
    with_held(|theme| read(theme))
}
