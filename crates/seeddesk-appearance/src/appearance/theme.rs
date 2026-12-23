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
#[cfg(test)]
mod architecture_tests;
pub mod bundle;
pub mod bundle_assets;
pub mod bundle_fonts;
mod color;
#[cfg(test)]
mod contract_tests;
pub mod daylight;
#[cfg(test)]
mod draft_tests;
pub mod effect_material;
pub mod elevation;
pub mod forms;
pub mod icons;
pub mod layout;
#[cfg(test)]
mod layout_tests;
pub mod motion;
pub mod mutator;
#[cfg(test)]
mod particle_tests;
pub mod particles;
pub mod pointer_flair;
pub mod probe;
pub mod published;
#[cfg(test)]
mod reaction_tests;
pub mod reactions;
pub mod readability;
#[cfg(test)]
mod readability_tests;
pub mod report;
pub mod repository;
pub mod scenes;
pub mod settings;
pub mod shape;
pub mod shell;
mod shipped;
pub mod shipped_discovery;
#[cfg(test)]
mod sound_tests;
pub mod sound_wav;
pub mod sounds;
pub mod spacing;
#[cfg(test)]
mod tests;
pub mod typography;
pub mod widgets;

pub use super::skin::recipe::SkinRecipes;
pub use accent::{AccentGround, AccentRoles};
pub use bundle::{
    budgets_for_trust, parse_accent_frame_path, AccentPathCommand, ApprovedThemeModule,
    AssetDecodeBudgets, AssetThemeSource, BundleAccentFrame, BundleAccentPlinth, BundleAccentSpec,
    BundleAsset, BundleAssetKind, BundleBackgroundImage, BundleChromeSlotKind, BundleFonts,
    BundleMaterial, BundleMaterialRole, BundlePingPongFormat, BundleWasmModule, ModuleDigest,
    ThemeBundleSpec, WasmDecorationLayer, WasmOriginPolicy, WasmTrustContext, BUNDLE_SCHEMA,
    DEFAULT_ACCENT_FRAME_WIDTH, DEFAULT_ACCENT_PLINTH_ROUGHNESS, DEFAULT_EMBLEM_OPACITY,
    EMBLEM_INSET_SHARE, EMBLEM_LEAST_INSET, EMBLEM_PLINTH_SHARE, EMBLEM_SHARE, EMBLEM_SIDES,
    MIN_PING_PONG_SCALE,
};
pub use bundle_fonts::{
    bundle_face_id, cached_bundle_face_by_id, current_bundle_face, current_bundle_face_id,
    theme_bundle_fonts_key, FaceKey, ThemeBundleFont, ThemeBundleFontsKey, MAX_CACHED_BUNDLE_FONTS,
    MAX_CACHED_BUNDLE_FONT_BYTES,
};
pub use color::Color;
pub use elevation::{Elevation, Shadow};
pub use icons::{IconCorners, IconFill, Icons, PagePictures, Pointer};
pub use motion::Motion;
pub use published::{Published, MAX_PUBLISHED_BYTES, PUBLISHED_SCHEMA};
pub use reactions::Reactions;
pub use scenes::Scenes;
pub use shape::{CornerStyle, RadiusScale, Shape};
pub use shipped::{
    carried, named, scheme_of, shipped, shipped_bundle_file, shipped_bundle_files, Shipped,
    ShippedBundleFiles, SHIPPED, SHIPPED_BUNDLE_FILES,
};
pub use sound_wav::{
    decode_wav_resampled, theme_sample_fingerprint, validate_wav_pcm, DecodedAudio, SampleBank,
    ThemeBundleAudio, ThemeSampleFingerprint, MAX_CACHED_BUNDLE_AUDIO,
    MAX_CACHED_BUNDLE_AUDIO_BYTES, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE,
};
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

/// Where a theme's declarative bundle asset bytes live (shared across
/// background images, fonts, and audio clips).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BundleFileSource {
    /// Embedded sidecar bytes compiled into SeedDesk for a built-in packaged theme.
    Shipped,
    /// Materialized bundle directory under the user's home directory for an
    /// installed or previewed Asset Repository theme.
    Repository {
        repository: String,
        id: String,
        commit: String,
        preview: bool,
    },
}

/// Backwards-compatible alias for [`BundleFileSource`].
pub type BackgroundImageSource = BundleFileSource;

/// Reads and verifies one declared bundle file from either compiled-in shipped
/// bundle files or a materialized Asset Repository bundle under `home`,
/// enforcing relative path safety, trust-appropriate byte limits, regular-file
/// identity (`dev`/`ino`), and exact SHA-256 integrity.
pub(crate) fn read_verified_bundle_file(
    theme_name: &str,
    source: &BundleFileSource,
    path: &str,
    sha256: &str,
    max_bytes: u64,
    kind: BundleAssetKind,
    home: Option<&std::path::Path>,
) -> Result<(std::borrow::Cow<'static, [u8]>, AssetDecodeBudgets), String> {
    let what = kind.described();
    match source {
        BundleFileSource::Shipped => {
            let budgets = bundle::budgets_for_trust(WasmTrustContext::BuiltInTheme);
            let limit = max_bytes.min(budgets.max_file_bytes(kind));
            let bytes = shipped_bundle_file(theme_name, path).ok_or_else(|| {
                format!("The theme {theme_name:?} does not carry the {what} file {path:?}.")
            })?;
            if bytes.len() as u64 > limit {
                return Err(format!(
                    "The {what} file {path:?} exceeds its {} size limit.",
                    bundle_assets::size_text(limit)
                ));
            }
            if bundle_assets::sha256_hex(bytes) != sha256 {
                return Err(format!(
                    "The {what} file {path:?} does not match its declared SHA-256."
                ));
            }
            Ok((std::borrow::Cow::Borrowed(bytes), budgets))
        }
        BundleFileSource::Repository {
            repository,
            id,
            commit,
            preview,
        } => {
            use std::io::Read as _;
            use std::os::unix::fs::MetadataExt as _;

            bundle::validate_relative_asset_path(path)?;
            let home = home.ok_or_else(|| {
                "SeedDesk did not provide a home directory for the theme bundle.".to_owned()
            })?;
            let trust = WasmTrustContext::for_repository_theme(
                repository::is_co_dev_repository(home, repository),
                None,
                false,
            );
            let budgets = bundle::budgets_for_trust(trust);
            let limit = max_bytes.min(budgets.max_file_bytes(kind));
            let root = if *preview {
                repository::preview_bundle_dir(home, repository, id, commit)
            } else {
                repository::bundle_dir(home, repository, id, commit)
            };
            // Refuse symbolic links on the bundle root and on every component
            // of `path` (matching `theme_preview::bundle::open_beneath`).
            let root_meta = std::fs::symlink_metadata(&root).map_err(|error| {
                format!("The theme {what} folder could not be inspected: {error}")
            })?;
            if !root_meta.file_type().is_dir() {
                return Err(format!(
                    "The theme {what} folder is not a regular directory."
                ));
            }
            let mut current = root.clone();
            let components: Vec<&str> = path.split('/').collect();
            for (idx, component) in components.iter().enumerate() {
                current.push(component);
                let meta = std::fs::symlink_metadata(&current)
                    .map_err(|error| format!("The theme {what} could not be inspected: {error}"))?;
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "The theme {what} path {path:?} contains a symbolic link, which is refused."
                    ));
                }
                let is_last = idx + 1 == components.len();
                if is_last {
                    if !meta.file_type().is_file() {
                        return Err(format!("The theme {what} is not a regular file."));
                    }
                } else if !meta.file_type().is_dir() {
                    return Err(format!("The theme {what} folder is not a directory."));
                }
            }
            let named = std::fs::symlink_metadata(&current)
                .map_err(|error| format!("The theme {what} could not be inspected: {error}"))?;
            if !named.file_type().is_file() {
                return Err(format!("The theme {what} is not a regular file."));
            }
            let canon_root = root
                .canonicalize()
                .map_err(|error| format!("The theme {what} folder could not be opened: {error}"))?;
            let resolved = current
                .canonicalize()
                .map_err(|error| format!("The theme {what} could not be opened: {error}"))?;
            if !resolved.starts_with(&canon_root) {
                return Err(format!(
                    "The theme {what} leads outside the theme bundle folder."
                ));
            }
            let file = std::fs::File::open(&current)
                .map_err(|error| format!("The theme {what} could not be opened: {error}"))?;
            let opened = file
                .metadata()
                .map_err(|error| format!("The theme {what} could not be inspected: {error}"))?;
            if !opened.is_file() || opened.dev() != named.dev() || opened.ino() != named.ino() {
                return Err(format!("The theme {what} changed while it was opened."));
            }
            let mut bytes = Vec::new();
            file.take(limit.saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(|error| format!("The theme {what} could not be read: {error}"))?;
            if bytes.len() as u64 > limit {
                return Err(format!(
                    "The {what} file {path:?} exceeds its {} size limit.",
                    bundle_assets::size_text(limit)
                ));
            }
            if bundle_assets::sha256_hex(&bytes) != sha256 {
                return Err(format!(
                    "The {what} file {path:?} does not match its declared SHA-256."
                ));
            }
            Ok((std::borrow::Cow::Owned(bytes), budgets))
        }
    }
}

/// Resolved declarative background image for the active theme (shipped or Asset Repository).
/// Carries everything desktop and Settings background workers need without reading thread-local
/// theme state off the main thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeBackgroundImage {
    pub theme_name: String,
    pub asset_id: String,
    pub path: String,
    pub sha256: String,
    pub max_bytes: u64,
    pub rotate_portrait: bool,
    pub source: BackgroundImageSource,
}

impl ThemeBackgroundImage {
    /// Resolves the declarative bundle background image for `theme`, whether it
    /// is a built-in packaged theme or an Asset Repository theme.
    #[must_use]
    pub fn for_theme(theme: &Theme) -> Option<Self> {
        if let Some((repo, id)) = repository::split_reference(&theme.name) {
            let available = repository::available();
            let entry = available.find(&theme.name)?;
            let commit = entry.commit.as_deref()?;
            // Published repository themes omit `bundle` for older-build
            // compatibility; fall back to the authoritative catalogue entry's bundle.
            let bundle = theme.bundle.as_ref().or(entry.theme.bundle.as_ref())?;
            let (bg, asset) = bundle.background_image_asset()?;
            return Some(Self {
                theme_name: theme.name.clone(),
                asset_id: asset.id.clone(),
                path: asset.path.clone(),
                sha256: asset.sha256.clone(),
                max_bytes: asset.max_bytes,
                rotate_portrait: bg.rotate_portrait,
                source: BackgroundImageSource::Repository {
                    repository: repo.to_owned(),
                    id: id.to_owned(),
                    commit: commit.to_owned(),
                    preview: entry.preview_owner.is_some(),
                },
            });
        }
        let (bg, asset) = theme.bundle.as_ref()?.background_image_asset()?;
        shipped_bundle_file(&theme.name, &asset.path)?;
        Some(Self {
            theme_name: theme.name.clone(),
            asset_id: asset.id.clone(),
            path: asset.path.clone(),
            sha256: asset.sha256.clone(),
            max_bytes: asset.max_bytes,
            rotate_portrait: bg.rotate_portrait,
            source: BackgroundImageSource::Shipped,
        })
    }

    /// A still picture needs no motion clock. Respect both switches that
    /// ask for the theme's plain ground instead of background art.
    #[must_use]
    pub fn current() -> Option<Self> {
        if super::high_contrast() || !super::screen_effects() {
            return None;
        }
        with(Self::for_theme)
    }

    /// Reads the encoded image bytes from either compiled-in shipped bundle
    /// files or the materialized Asset Repository bundle under `home`,
    /// verifying declared size limits, SHA-256 integrity, trust-appropriate
    /// image budgets, and non-interlaced PNG framing.
    pub fn read_bytes(
        &self,
        home: Option<&std::path::Path>,
    ) -> Result<std::borrow::Cow<'static, [u8]>, String> {
        let (bytes, budgets) = read_verified_bundle_file(
            &self.theme_name,
            &self.source,
            &self.path,
            &self.sha256,
            self.max_bytes,
            BundleAssetKind::Texture,
            home,
        )?;
        bundle_assets::validate_background_image_png(&bytes, &budgets)
            .map_err(|error| format!("The theme background image was refused: {error}"))?;
        Ok(bytes)
    }

    /// Reads the encoded image bytes using the session's `HOME` directory when
    /// resolving a repository theme bundle.
    pub fn read_bytes_for_session(&self) -> Result<std::borrow::Cow<'static, [u8]>, String> {
        let home = repository::bundle_home();
        self.read_bytes(home.as_deref())
    }

    /// Both the desktop and Settings fill from the centre, rotating 90 degrees
    /// clockwise on portrait displays when `rotate_portrait` is enabled.
    #[must_use]
    pub fn sample(&self, image: &super::Image, [w, h]: [u32; 2], [x, y]: [u32; 2]) -> [u8; 4] {
        const FILL: super::Background = super::Background::Image {
            asset: String::new(),
            placement: super::Placement::Fill,
            position: [500, 500],
            backing: [0; 3],
        };
        if self.rotate_portrait && w < h {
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
    /// Controls the theme draws by its own declarative recipe instead of the standard painter;
    /// omitted when none, and passed over by a SeedDesk from before recipes.
    #[serde(default, skip_serializing_if = "SkinRecipes::is_empty")]
    pub skin_recipes: SkinRecipes,
    /// Where the window buttons, a window's name and the bar's sections stand; Original's
    /// arrangement when left out.
    #[serde(default, skip_serializing_if = "layout::ShellLayout::is_original")]
    pub layout: layout::ShellLayout,
    /// Every desktop event sound, including the native countdown alarm.
    pub sounds: sounds::Sounds,
    /// How the icon set and the pointer are drawn.
    pub icons: Icons,
    pub motion: Motion,
    /// Theme reactions to events (notifications, passing gates, screenshots) beyond words; omitted
    /// from JSON when empty so Original and pre-reactions files keep their format.
    #[serde(default, skip_serializing_if = "Reactions::is_empty")]
    pub reactions: Reactions,
    #[serde(default, skip_serializing_if = "particles::Particles::is_empty")]
    pub particles: particles::Particles,
    #[serde(default, skip_serializing_if = "daylight::Daylight::is_empty")]
    pub daylight: daylight::Daylight,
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
    #[serde(deserialize_with = "widgets::read_palette")]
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

    /// Validates a theme read from a published `theme.json`, where `bundle` is
    /// intentionally omitted for older-build compatibility: checks sound-sample
    /// cross-references whenever `bundle` is present (and always for Original).
    pub(super) fn validate_published(&self) -> Result<(), String> {
        self.validate_structure_with_samples(self.bundle.is_some() || self.name == ORIGINAL_NAME)?;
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
        self.validate_structure_with_samples(true)
    }

    fn validate_structure_with_samples(&self, check_bundle_samples: bool) -> Result<(), String> {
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
        if self.name == ORIGINAL_NAME && !self.skin_recipes.is_empty() {
            return Err("Original draws every control by its standard skin.".into());
        }
        self.skin_recipes
            .validate()
            .map_err(|reason| format!("The theme {:?} cannot be drawn: {reason}.", self.name))?;
        if self.name == ORIGINAL_NAME && !self.layout.is_original() {
            return Err("Original keeps the shell's own arrangement.".into());
        }
        self.layout
            .validate()
            .map_err(|reason| format!("The theme {:?} cannot be laid out: {reason}.", self.name))?;
        if self.name == ORIGINAL_NAME && !self.particles.is_empty() {
            return Err("Original sends no particles flying.".into());
        }
        self.particles
            .validate()
            .map_err(|reason| format!("The theme {:?} cannot be drawn: {reason}.", self.name))?;
        self.validate_background()?;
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
        if check_bundle_samples {
            self.validate_sound_samples()?;
            for (transition, material) in self.motion.effect_materials() {
                material
                    .validate_in(self.bundle.as_ref())
                    .map_err(|reason| {
                        format!(
                            "The theme {:?} cannot move: its {transition} transition {reason}.",
                            self.name
                        )
                    })?;
            }
        }
        Ok(())
    }

    fn validate_sound_samples(&self) -> Result<(), String> {
        for (slot, asset_id) in self.sounds.referenced_sample_assets() {
            let Some(bundle) = &self.bundle else {
                return Err(format!(
                    "The theme {:?} cannot sound {slot}: sound sample {asset_id:?} requires a theme bundle.",
                    self.name
                ));
            };
            match bundle.assets.iter().find(|asset| asset.id == asset_id) {
                None => {
                    return Err(format!(
                        "The theme {:?} cannot sound {slot}: sound sample {asset_id:?} is not listed in bundle.assets.",
                        self.name
                    ));
                }
                Some(asset) if asset.kind != BundleAssetKind::Audio => {
                    return Err(format!(
                        "The theme {:?} cannot sound {slot}: asset {asset_id:?} is a {}, not a sound.",
                        self.name,
                        asset.kind.described()
                    ));
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    fn has_background_image(&self) -> bool {
        self.bundle
            .as_ref()
            .is_some_and(|bundle| bundle.background_image.is_some())
    }

    fn has_bundle_living_background(&self) -> bool {
        self.bundle.as_ref().is_some_and(|bundle| {
            bundle
                .materials
                .iter()
                .any(|material| material.role == BundleMaterialRole::LivingBackground)
        })
    }

    fn validate_background(&self) -> Result<(), String> {
        if self.has_background_image() && self.has_bundle_living_background() {
            return Err("Choose either a background image or a living background.".into());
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
    /// -> this build's copy -> Original, resolving the chosen accent into the latter two. A
    /// published repository theme takes up the bundle it was published without wherever the
    /// catalogue was adopted, as on the desktop.
    #[must_use]
    pub fn chosen(preferences: &Preferences, published: Option<&Published>) -> Self {
        if let Some(published) = published.filter(|published| published.describes(preferences)) {
            let mut theme = published.theme.clone();
            if theme.bundle.is_none() && repository::split_reference(&theme.name).is_some() {
                if let Some(entry) = repository::available().find(&theme.name) {
                    theme.bundle.clone_from(&entry.theme.bundle);
                    // The catalogue may have moved on since the theme was published.
                    theme.motion = theme.motion.with_effects_of(theme.bundle.as_ref());
                }
            }
            return theme;
        }
        (if repository::split_reference(preferences.theme.as_str()).is_some() {
            repository::available().resolve(preferences.theme.as_str())
        } else {
            named(preferences.theme.as_str())
        })
        .unwrap_or_else(Self::original)
        .resolved(preferences.accent)
    }

    /// Derives the privileged renderer bundle permissions required by this theme's declared
    /// bundle contents, independent of theme name.
    #[must_use]
    pub fn required_bundle_permissions(&self) -> RequiredBundlePermissions {
        let Some(bundle) = &self.bundle else {
            return RequiredBundlePermissions::default();
        };
        let read_pointer = bundle
            .materials
            .iter()
            .any(|material| material.uses_pointer)
            || bundle
                .wasm
                .as_ref()
                .is_some_and(|module| module.uses_pointer)
            || bundle
                .accent
                .as_ref()
                .and_then(|accent| accent.plinth.as_ref())
                .is_some_and(|plinth| plinth.pointer_light.is_some());
        // Only `screen_post` and `window_effect` materials may set `reads_screen`.
        let read_screen = bundle
            .materials
            .iter()
            .any(|material| material.reads_screen);
        let run_module = bundle.wasm.is_some();
        let deform_windows = bundle
            .wasm
            .as_ref()
            .is_some_and(|module| module.deforms_windows);
        let draw_overlay = bundle
            .materials
            .iter()
            .any(|material| material.role == BundleMaterialRole::ScreenPost)
            || bundle.wasm.as_ref().is_some_and(|module| {
                module
                    .allowed_layers
                    .iter()
                    .any(|layer| *layer != WasmDecorationLayer::Background)
            });
        // Chrome slots are drawn at the chrome's own depth, clipped to where they show: they
        // ask for the desktop's permission to link controls or react to windows, never for an
        // overlay or the pointer.
        let link_controls = bundle
            .wasm
            .as_ref()
            .is_some_and(BundleWasmModule::links_controls);
        let react_to_windows = bundle
            .wasm
            .as_ref()
            .is_some_and(BundleWasmModule::decorates_title_bars);
        RequiredBundlePermissions {
            read_pointer,
            read_screen,
            run_module,
            draw_overlay,
            deform_windows,
            link_controls,
            react_to_windows,
        }
    }

    /// Derives the desktop operations required by this theme's declared bundle,
    /// independent of theme name.
    #[must_use]
    pub fn required_desktop_operations(&self) -> RequiredDesktopOperations {
        self.required_desktop_operations_with_bundle(self.required_bundle_permissions())
    }

    fn required_desktop_operations_with_bundle(
        &self,
        bundle: RequiredBundlePermissions,
    ) -> RequiredDesktopOperations {
        RequiredDesktopOperations {
            react_to_windows: bundle.react_to_windows,
            deform_windows: bundle.deform_windows,
            link_controls: bundle.link_controls,
            read_pointer: bundle.read_pointer,
        }
    }

    /// Derives both desktop operations and renderer bundle permissions required by this theme's
    /// declared contents, independent of theme name.
    #[must_use]
    pub fn required_built_in_permissions(&self) -> RequiredBuiltInPermissions {
        let bundle = self.required_bundle_permissions();
        let desktop = self.required_desktop_operations_with_bundle(bundle);
        RequiredBuiltInPermissions { desktop, bundle }
    }
}

/// Desktop inputs a theme's own declared bundle requires.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequiredDesktopOperations {
    pub react_to_windows: bool,
    pub deform_windows: bool,
    pub link_controls: bool,
    pub read_pointer: bool,
}

impl RequiredDesktopOperations {
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !(self.react_to_windows || self.deform_windows || self.link_controls || self.read_pointer)
    }
}

/// Privileged renderer bundle permissions a theme's own declared bundle requires.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequiredBundlePermissions {
    pub read_pointer: bool,
    pub read_screen: bool,
    pub run_module: bool,
    pub draw_overlay: bool,
    /// The bundle's module bends windows, which the desktop grants as
    /// [`RequiredDesktopOperations::deform_windows`]: the renderer needs no
    /// permission of its own for it beyond running the module.
    pub deform_windows: bool,
    /// The bundle's module is told the bar's controls switching or decorates the panel bar's
    /// spare strip, which the desktop grants as [`RequiredDesktopOperations::link_controls`].
    pub link_controls: bool,
    /// The bundle's module decorates ordinary windows' title-bar room, which the desktop
    /// grants as [`RequiredDesktopOperations::react_to_windows`].
    pub react_to_windows: bool,
}

impl RequiredBundlePermissions {
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !(self.read_pointer
            || self.read_screen
            || self.run_module
            || self.draw_overlay
            || self.deform_windows
            || self.link_controls
            || self.react_to_windows)
    }
}

/// Combined desktop and bundle permissions derived purely from a parsed [`Theme`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequiredBuiltInPermissions {
    pub desktop: RequiredDesktopOperations,
    pub bundle: RequiredBundlePermissions,
}

impl RequiredBuiltInPermissions {
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.desktop.is_empty() && self.bundle.is_empty()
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
    bundle_fonts::recheck();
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
