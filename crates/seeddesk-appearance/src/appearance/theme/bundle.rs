//! Single source of truth for Theme Bundle 2.0 limits shared with seeddesk-render and
//! seeddesk-mutator-backend (via budgets_for_trust).
//! Enforces sandbox invariants: paths stay inside bundle, every file has a SHA-256, and Wasm draws
//! decoration only (never text, controls, or lock screen).

use super::Color;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The bundle format this SeedDesk reads and writes. The theme file keeps its
/// own [`super::FILE_SCHEMA`]; a theme without a bundle reads as it always did.
pub const BUNDLE_SCHEMA: u32 = 2;

// Where the desktop stands a bundle's emblem: a square in each display's
// lower right corner, in logical pixels, which a theme's own module can keep
// its ornaments clear of.
/// The emblem's side, as a share of the display's shorter one.
pub const EMBLEM_SHARE: f32 = 0.09;
pub const EMBLEM_SIDES: [f32; 2] = [64.0, 128.0];
/// Its distance from both edges, as a share of its side.
pub const EMBLEM_INSET_SHARE: f32 = 0.5;
pub const EMBLEM_LEAST_INSET: f32 = 40.0;
/// How far its plinth reaches beyond it all round, as a share of its side.
pub const EMBLEM_PLINTH_SHARE: f32 = 0.18;

pub const MAX_BUNDLE_ASSETS: usize = AssetDecodeBudgets::DEFAULT.max_bundle_asset_count;

pub const MAX_BUNDLE_MATERIALS: usize = 32;

pub const MAX_BUNDLE_TOTAL_BYTES: u64 = AssetDecodeBudgets::DEFAULT.max_bundle_total_bytes;

pub const MAX_BUNDLE_TEXT_BYTES: u64 = AssetDecodeBudgets::DEFAULT.max_bundle_text_bytes;

/// The largest WGSL source one bundle material may hold, whoever offers the
/// theme.
pub const MAX_MATERIAL_WGSL_BYTES: u64 = 256 * KIB;

pub const MAX_WASM_MEMORY_BYTES: u32 = 16 * 1024 * 1024;

/// The size of one WebAssembly memory page; a module's memory limit is a
/// whole number of them.
pub const WASM_PAGE_BYTES: u32 = 64 * 1024;

pub const MAX_WASM_FUEL_PER_FRAME: u64 = 2_000_000;

pub const DEFAULT_WASM_FUEL_PER_FRAME: u64 = 500_000;

pub const MAX_BUNDLE_PATH_BYTES: usize = 256;

pub const MAX_BUNDLE_ID_BYTES: usize = 64;

pub const MAX_SOURCE_URL_BYTES: usize = 512;

pub const MAX_TOOLCHAIN_PIN_BYTES: usize = 64;

/// The prefix SeedDesk keeps for its own materials; no bundle may claim it.
pub const RESERVED_MATERIAL_PREFIX: &str = "seeddesk:";

pub const DEFAULT_EMBLEM_OPACITY: f32 = 0.14;
pub const DEFAULT_ACCENT_FRAME_WIDTH: f32 = 1.5;
pub const MIN_ACCENT_FRAME_WIDTH: f32 = 0.25;
pub const MAX_ACCENT_FRAME_WIDTH: f32 = 8.0;
pub const DEFAULT_ACCENT_PLINTH_ROUGHNESS: f32 = 0.7;
pub const MAX_ACCENT_FRAME_PATH_BYTES: usize = 2048;
pub const MAX_ACCENT_FRAME_COMMANDS: usize = 128;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;

/// Decode resource bounds enforced by seeddesk-render's header-only validators (vector::budgets)
/// before any decoder runs, and by install/preview before publishing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssetDecodeBudgets {
    pub max_image_file_bytes: u64,
    pub max_image_dimension: u32,
    pub max_image_pixels: u64,
    /// Decoded RGBA8 texture memory all images of one bundle may hold together.
    pub max_bundle_texture_ram_bytes: u64,
    pub max_svg_bytes: u64,
    pub max_svg_depth: u32,
    /// Most path commands one SVG path, and all the paths of one SVG
    /// document together, may expand to.
    pub max_svg_commands: usize,
    /// Most points flattening one vector path may produce.
    pub max_svg_points: usize,
    pub max_mesh_file_bytes: u64,
    pub max_mesh_vertices: usize,
    pub max_mesh_indices: usize,
    pub max_font_bytes: u64,
    pub max_audio_bytes: u64,
    pub max_audio_duration_ms: u64,
    pub max_text_bytes: u64,
    /// Encoded bytes all text documents of one bundle may retain together.
    pub max_bundle_text_bytes: u64,
    pub max_wasm_bytes: u64,
    /// Encoded bytes all assets of one bundle may hold together.
    pub max_bundle_total_bytes: u64,
    pub max_bundle_asset_count: usize,
}

impl AssetDecodeBudgets {
    /// The budgets of SeedDesk's own themes and of themes from co-developed
    /// repositories. [`ThemeBundleSpec::validate`] holds every declaration
    /// to them.
    pub const DEFAULT: Self = Self {
        max_image_file_bytes: 16 * MIB,
        max_image_dimension: 4096,
        max_image_pixels: 16_777_216,
        max_bundle_texture_ram_bytes: 64 * MIB,
        max_svg_bytes: MIB,
        max_svg_depth: 32,
        max_svg_commands: 16_384,
        max_svg_points: 32_768,
        max_mesh_file_bytes: 8 * MIB,
        max_mesh_vertices: 65_536,
        max_mesh_indices: 196_608,
        max_font_bytes: 8 * MIB,
        max_audio_bytes: 4 * MIB,
        max_audio_duration_ms: 15_000,
        max_text_bytes: MIB,
        max_bundle_text_bytes: 4 * MIB,
        max_wasm_bytes: 2 * MIB,
        max_bundle_total_bytes: 128 * MIB,
        max_bundle_asset_count: 256,
    };

    /// Tighter budgets for bundles from sources the person has not vouched
    /// for: half of every default size, a quarter of the pixel counts.
    pub const STRICT_UNTRUSTED: Self = Self {
        max_image_file_bytes: 8 * MIB,
        max_image_dimension: 2048,
        max_image_pixels: 4_194_304,
        max_bundle_texture_ram_bytes: 32 * MIB,
        max_svg_bytes: 512 * KIB,
        max_svg_depth: 16,
        max_svg_commands: 8_192,
        max_svg_points: 16_384,
        max_mesh_file_bytes: 4 * MIB,
        max_mesh_vertices: 32_768,
        max_mesh_indices: 98_304,
        max_font_bytes: 4 * MIB,
        max_audio_bytes: 2 * MIB,
        max_audio_duration_ms: 10_000,
        max_text_bytes: 512 * KIB,
        max_bundle_text_bytes: 2 * MIB,
        max_wasm_bytes: MIB,
        max_bundle_total_bytes: 64 * MIB,
        max_bundle_asset_count: 128,
    };

    #[must_use]
    pub const fn strict_untrusted() -> Self {
        Self::STRICT_UNTRUSTED
    }

    #[must_use]
    pub const fn max_file_bytes(&self, kind: BundleAssetKind) -> u64 {
        match kind {
            BundleAssetKind::Font => self.max_font_bytes,
            BundleAssetKind::Svg => self.max_svg_bytes,
            BundleAssetKind::Texture
            | BundleAssetKind::NormalMap
            | BundleAssetKind::RoughnessMap => self.max_image_file_bytes,
            BundleAssetKind::Mesh3d => self.max_mesh_file_bytes,
            BundleAssetKind::Audio => self.max_audio_bytes,
            BundleAssetKind::Text => self.max_text_bytes,
        }
    }
}

impl Default for AssetDecodeBudgets {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Shared trust-to-budget policy used consistently by the renderer, installer, and preview before
/// publishing (external repos get STRICT_UNTRUSTED; SeedDesk and co-dev get DEFAULT).
#[must_use]
pub const fn budgets_for_trust(trust: WasmTrustContext) -> AssetDecodeBudgets {
    match trust {
        WasmTrustContext::ExternalRepository { .. } => AssetDecodeBudgets::STRICT_UNTRUSTED,
        WasmTrustContext::BuiltInTheme | WasmTrustContext::CoDevRepository { .. } => {
            AssetDecodeBudgets::DEFAULT
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeBundleSpec {
    pub bundle_schema: u32,
    #[serde(default)]
    pub assets: Vec<BundleAsset>,
    #[serde(default)]
    pub materials: Vec<BundleMaterial>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm: Option<BundleWasmModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<BundleAccentSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_image: Option<BundleBackgroundImage>,
    #[serde(default, skip_serializing_if = "BundleFonts::is_empty")]
    pub fonts: BundleFonts,
}

/// Declarative mapping from typography roles to `BundleAssetKind::Font` asset
/// IDs declared in [`ThemeBundleSpec::assets`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleFonts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monospace: Option<String>,
}

impl BundleFonts {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.interface.is_none()
            && self.heading.is_none()
            && self.display.is_none()
            && self.monospace.is_none()
    }

    #[must_use]
    pub fn named(&self, role: super::FaceRole) -> Option<&str> {
        match role {
            super::FaceRole::Interface => self.interface.as_deref(),
            super::FaceRole::Heading => self.heading.as_deref(),
            super::FaceRole::Display => self.display.as_deref(),
            super::FaceRole::Monospace => self.monospace.as_deref(),
        }
    }

    /// Effective bundled font asset ID for `role`, mirroring [`super::Faces::get`]:
    /// headings and display fall back to `bundle.fonts.interface` when neither
    /// `bundle.fonts` nor `typography.faces` names a dedicated face for them.
    #[must_use]
    pub fn effective(&self, role: super::FaceRole, faces: super::Faces) -> Option<&str> {
        if let Some(asset_id) = self.named(role) {
            return Some(asset_id);
        }
        if matches!(role, super::FaceRole::Heading | super::FaceRole::Display)
            && faces.named(role) == super::Face::Original
        {
            return self.interface.as_deref();
        }
        None
    }

    #[must_use]
    pub fn references_asset(&self, asset_id: &str) -> bool {
        super::FaceRole::ALL
            .into_iter()
            .any(|role| self.named(role) == Some(asset_id))
    }

    fn validate(&self, assets: &[BundleAsset]) -> Result<(), String> {
        for role in super::FaceRole::ALL {
            let Some(asset_id) = self.named(role) else {
                continue;
            };
            validate_id(asset_id, "font asset")?;
            match assets.iter().find(|asset| asset.id == asset_id) {
                None => {
                    return Err(format!(
                        "The bundle fonts.{} names asset {:?}, which is not listed in assets.",
                        role.name(),
                        asset_id
                    ));
                }
                Some(asset) if asset.kind != BundleAssetKind::Font => {
                    return Err(format!(
                        "The bundle fonts.{} names asset {:?}, which is a {}, not a font.",
                        role.name(),
                        asset_id,
                        asset.kind.described()
                    ));
                }
                Some(_) => {}
            }
        }
        Ok(())
    }
}

/// Declarative still background image referenced by a theme bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleBackgroundImage {
    /// Bundle asset ID (`BundleAssetKind::Texture`) holding the image bytes.
    pub asset: String,
    /// Whether portrait displays rotate the image 90 degrees clockwise when
    /// centre-filling (keeping wide compositions upright on rotated screens).
    #[serde(default, skip_serializing_if = "is_false")]
    pub rotate_portrait: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleAssetKind {
    Font,
    Svg,
    Texture,
    NormalMap,
    RoughnessMap,
    Mesh3d,
    Audio,
    Text,
}

impl BundleAssetKind {
    /// The largest file of this kind a bundle may carry: its
    /// [`AssetDecodeBudgets::DEFAULT`] size. A theme from an external
    /// repository is held to less ([`budgets_for_trust`]).
    #[must_use]
    pub const fn max_allowed_bytes(self) -> u64 {
        AssetDecodeBudgets::DEFAULT.max_file_bytes(self)
    }

    #[must_use]
    pub const fn described(self) -> &'static str {
        match self {
            Self::Font => "font",
            Self::Svg => "SVG picture",
            Self::Texture => "texture",
            Self::NormalMap => "normal map",
            Self::RoughnessMap => "roughness map",
            Self::Mesh3d => "3D mesh",
            Self::Audio => "sound",
            Self::Text => "text document",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleAsset {
    pub id: String,
    pub kind: BundleAssetKind,
    /// Where the file lies inside the bundle ([`validate_relative_asset_path`]).
    pub path: String,
    /// The SHA-256 the file must hash to, as 64 lowercase hexadecimal digits.
    pub sha256: String,
    /// The most bytes the file may hold; at most its kind's
    /// [`BundleAssetKind::max_allowed_bytes`].
    pub max_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleMaterialRole {
    ScreenPost,
    LivingBackground,
    WindowEffect,
    SurfaceMaterial,
    /// A simulation that reads last frame's state and writes the next, in the
    /// pair of buffers its `ping_pong_id` names.
    PingPongSim,
}

/// How a [`BundleMaterialRole::PingPongSim`] holds its state: eight bits a
/// channel, which is also a picture, or half or full floats for a simulation
/// whose state is no picture.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum BundlePingPongFormat {
    #[default]
    Rgba8,
    Rgba16f,
    Rgba32f,
}

/// The smallest `ping_pong_scale` a simulation may ask for.
pub const MIN_PING_PONG_SCALE: f32 = 0.05;

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_uniforms(uniforms: &[f32; 16]) -> bool {
    uniforms.iter().all(|value| value.to_bits() == 0)
}

const fn default_emblem_opacity() -> f32 {
    DEFAULT_EMBLEM_OPACITY
}

const fn default_accent_frame_width() -> f32 {
    DEFAULT_ACCENT_FRAME_WIDTH
}

const fn default_accent_plinth_roughness() -> f32 {
    DEFAULT_ACCENT_PLINTH_ROUGHNESS
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleMaterial {
    pub id: String,
    pub role: BundleMaterialRole,
    pub wgsl_path: String,
    pub sha256: String,
    /// The simulation buffer pair a [`BundleMaterialRole::PingPongSim`]
    /// writes; every other role names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping_pong_id: Option<u64>,
    /// How a [`BundleMaterialRole::PingPongSim`] holds its state between
    /// passes; [`BundlePingPongFormat::Rgba8`] when omitted. Every other role
    /// names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping_pong_format: Option<BundlePingPongFormat>,
    /// The size of a [`BundleMaterialRole::PingPongSim`]'s buffers as a
    /// fraction of the display, finite and within
    /// [`MIN_PING_PONG_SCALE`]`..=1.0`; full size when omitted. Every other
    /// role names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping_pong_scale: Option<f32>,
    /// The simulation a material other than a
    /// [`BundleMaterialRole::PingPongSim`] reads as `input0` without writing
    /// it: the `ping_pong_id` of a simulation the same bundle declares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_ping_pong_id: Option<u64>,
    /// What the material costs to draw, which the renderer weighs against
    /// its quality budget.
    #[serde(default)]
    pub quality_cost: u16,
    #[serde(default)]
    pub kept_under_reduce_motion: bool,
    /// Sixteen shader uniforms (`mp.params[0..4]`) supplied to the material
    /// pass when drawn; every float must be finite.
    #[serde(default, skip_serializing_if = "is_zero_uniforms")]
    pub uniforms: [f32; 16],
    /// Whether the material animates with the shader clock when motion is
    /// allowed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub uses_clock: bool,
    /// Whether the material reacts to pointer motion when motion is allowed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub uses_pointer: bool,
    /// Whether the material reads live precipitation (`mp.env.y`). When
    /// `uses_clock` is `false` and `uses_rain` is `true`, the pass animates
    /// only while it is raining and remains idle when dry.
    #[serde(default, skip_serializing_if = "is_false")]
    pub uses_rain: bool,
    /// Whether the material samples screen pixels, requiring the `read_screen`
    /// permission: a [`BundleMaterialRole::ScreenPost`] material through
    /// `input0`, a [`BundleMaterialRole::WindowEffect`] material what stands
    /// behind its window through `input1`. A pure-overlay `ScreenPost` shader
    /// leaves this `false` and needs only `draw_overlay`; a `WindowEffect`
    /// that leaves it `false` still reads its own window through `input0`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reads_screen: bool,
}

/// Declarative lower-right desktop corner accent for a theme bundle: optional
/// SVG emblem, optional vector frame around it, and optional 2.5D plinth
/// behind it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleAccentSpec {
    /// Bundle SVG asset ID drawn as the emblem; when omitted, uses the
    /// bundle's first SVG asset if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emblem_asset: Option<String>,
    /// Opacity of the corner emblem (`0.0..=1.0`, default `0.14`).
    #[serde(default = "default_emblem_opacity")]
    pub emblem_opacity: f32,
    /// Optional stroked vector frame around the emblem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<BundleAccentFrame>,
    /// Optional 2.5D bevelled plinth behind the emblem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plinth: Option<BundleAccentPlinth>,
}

/// Vector stroke framing the corner emblem, authored in normalized `0..=100`
/// coordinates and scaled to the emblem's frame rectangle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleAccentFrame {
    /// Standard SVG path `d` string in normalized `0..=100` coordinates
    /// (`M`, `L`, `H`, `V`, `Q`, `C`, `Z` and relative lowercase forms).
    pub path: String,
    pub color: Color,
    /// Stroke width in logical pixels (`0.25..=8.0`, default `1.5`).
    #[serde(default = "default_accent_frame_width")]
    pub width: f32,
}

/// 2.5D bevelled plinth behind the corner emblem.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleAccentPlinth {
    pub color: Color,
    /// Surface roughness (`0.0..=1.0`, default `0.7`).
    #[serde(default = "default_accent_plinth_roughness")]
    pub roughness: f32,
    /// Optional pointer-bound light colour added while motion is allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_light: Option<Color>,
}

/// Absolute normalized (`0..=100`) path commands parsed from a
/// [`BundleAccentFrame::path`] string.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AccentPathCommand {
    MoveTo {
        x: f32,
        y: f32,
    },
    LineTo {
        x: f32,
        y: f32,
    },
    QuadTo {
        x1: f32,
        y1: f32,
        x: f32,
        y: f32,
    },
    CubicTo {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        x: f32,
        y: f32,
    },
    Close,
}

/// The layers a WebAssembly module may draw. Each is decoration only: a
/// module never draws text, controls or the lock screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WasmDecorationLayer {
    Background,
    WindowChromeDecoration,
    AmbientForeground,
}

/// Wasm module origin controlling load policy via WasmOriginPolicy::check_allowed.
/// Must deserialize through OriginDocument because serde lets internally tagged unit variants carry
/// unknown fields even with deny_unknown_fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    deny_unknown_fields,
    from = "OriginDocument"
)]
pub enum WasmOriginPolicy {
    /// Shipped inside SeedDesk itself. Only SeedDesk's own themes may say so.
    BuiltIn,
    /// Built reproducibly, without the network, from source checked in
    /// beside the theme.
    HermeticSourceBuild {
        source_manifest: String,
        toolchain_pin: String,
        source_sha256: String,
    },
    /// A precompiled module, loaded only when the person approved this exact
    /// commit and the module hashes to `artifact_sha256`.
    PrecompiledWithApproval {
        artifact_sha256: String,
        source_url: String,
    },
}

/// Serde workaround: BuiltIn {} struct variant lets deny_unknown_fields reject extra fields (unit
/// variants ignore it).
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum OriginDocument {
    BuiltIn {},
    HermeticSourceBuild {
        source_manifest: String,
        toolchain_pin: String,
        source_sha256: String,
    },
    PrecompiledWithApproval {
        artifact_sha256: String,
        source_url: String,
    },
}

impl From<OriginDocument> for WasmOriginPolicy {
    fn from(written: OriginDocument) -> Self {
        match written {
            OriginDocument::BuiltIn {} => Self::BuiltIn,
            OriginDocument::HermeticSourceBuild {
                source_manifest,
                toolchain_pin,
                source_sha256,
            } => Self::HermeticSourceBuild {
                source_manifest,
                toolchain_pin,
                source_sha256,
            },
            OriginDocument::PrecompiledWithApproval {
                artifact_sha256,
                source_url,
            } => Self::PrecompiledWithApproval {
                artifact_sha256,
                source_url,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleDigest([u8; 32]);

impl ModuleDigest {
    #[must_use]
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The digest `text` writes as 64 lowercase hexadecimal digits, the one
    /// way a bundle and the person's approvals write one.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        fn digit(byte: u8) -> Option<u8> {
            match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                _ => None,
            }
        }
        let text: &[u8; 64] = text.as_bytes().try_into().ok()?;
        let mut bytes = [0; 32];
        for (byte, pair) in bytes.iter_mut().zip(text.as_chunks::<2>().0) {
            *byte = (digit(pair[0])? << 4) | digit(pair[1])?;
        }
        Some(Self(bytes))
    }

    #[must_use]
    pub const fn bytes(self) -> [u8; 32] {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmTrustContext {
    BuiltInTheme,
    /// Theme from an external repository with optional approved module and screen-sight grant.
    /// When sighted is false, neither materials nor Wasm receive pointer position, and materials do
    /// not see what is drawn underneath.
    ExternalRepository {
        approved_module: Option<ModuleDigest>,
        sighted: bool,
    },
    CoDevRepository {
        approved_commit: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApprovedThemeModule<'a> {
    /// The commit the person approved, which both their list and the record
    /// of that approval name.
    pub commit: &'a str,
    pub module: ModuleDigest,
}

/// Everything the trust of a theme from an asset repository depends on. Its
/// fields are all named wherever one is made, so none can be left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssetThemeSource<'a> {
    pub co_developed: bool,
    /// Whether the theme is a preview, whose files come from a chat's
    /// worktree that only carries its commit's name.
    pub preview: bool,
    pub commit: &'a str,
    /// What the person approved for this theme, when the list and the record
    /// could be read and agree on it.
    pub approved: Option<ApprovedThemeModule<'a>>,
    /// The commit the person approved for the repository, when the list and
    /// the record could be read and agree on it, whether or not the theme
    /// has a module.
    pub approved_commit: Option<&'a str>,
    /// Whether the person let this theme see the screen under the approval
    /// of `approved_commit`.
    pub sighted: bool,
}

impl WasmTrustContext {
    /// Shared trust policy for broker, installer, and preview: unlisted or unreadable repos fail
    /// closed as external.
    /// External modules and sighted grants require an installed theme matching full approved commit
    /// names (never previews, since worktrees are not commit content).
    #[must_use]
    pub fn for_asset_repository(source: AssetThemeSource<'_>) -> Self {
        let installed_at = |approved: &str| {
            !source.preview
                && super::repository::names_a_commit(source.commit)
                && approved == source.commit
        };
        Self::for_repository_theme(
            source.co_developed,
            source
                .approved
                .filter(|approved| installed_at(approved.commit))
                .map(|approved| approved.module),
            source.sighted && source.approved_commit.is_some_and(installed_at),
        )
    }

    /// Renderer-only entry point taking the broker's pre-resolved trust decision; all other callers
    /// must use Self::for_asset_repository.
    /// Co-developed repository themes are treated as approved regardless of approved_module and
    /// sighted.
    #[must_use]
    pub const fn for_repository_theme(
        co_developed: bool,
        approved_module: Option<ModuleDigest>,
        sighted: bool,
    ) -> Self {
        if co_developed {
            Self::CoDevRepository {
                approved_commit: true,
            }
        } else {
            Self::ExternalRepository {
                approved_module,
                sighted,
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleWasmModule {
    pub path: String,
    /// The module's own SHA-256. Only a [`WasmOriginPolicy::BuiltIn`] module may
    /// leave it out, as one compiled along with SeedDesk does: another release of
    /// Rust compiles the same source to other bytes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    /// The fuel the module may spend on one frame, at most
    /// [`MAX_WASM_FUEL_PER_FRAME`].
    pub max_fuel_per_frame: u64,
    /// The linear memory the module may grow to: whole
    /// [`WASM_PAGE_BYTES`] pages, at most [`MAX_WASM_MEMORY_BYTES`].
    pub max_memory_bytes: u32,
    pub origin: WasmOriginPolicy,
    /// Whether the module follows the pointer. Without it the module is told
    /// neither where the pointer is nor of its buttons.
    #[serde(default, skip_serializing_if = "is_false")]
    pub uses_pointer: bool,
    /// Whether the module bends windows: through their transitions, or as the
    /// person drags them. A module that does nothing else names no layer.
    #[serde(default, skip_serializing_if = "is_false")]
    pub deforms_windows: bool,
    /// The unused chrome the module decorates: the panel bar's spare strip (which links the
    /// bar's controls) or ordinary windows' title-bar room. The host hands each slot and draws
    /// what the module puts in it at the chrome's own depth, clipped to where the slot shows,
    /// so no layer need be named for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chrome_slots: Vec<BundleChromeSlotKind>,
    /// Whether the module is told the bar's window buttons switching, minimising and restoring
    /// their windows, without decorating the bar itself.
    #[serde(default, skip_serializing_if = "is_false")]
    pub links_controls: bool,
    #[serde(default)]
    pub allowed_layers: Vec<WasmDecorationLayer>,
}

/// Unused chrome a module may decorate ([`BundleWasmModule::chrome_slots`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleChromeSlotKind {
    /// The panel bar's spare strip past its window buttons. Asks for `link_controls`.
    PanelBarSpare,
    /// The room an ordinary window's title bar leaves beside its name. Asks for
    /// `react_to_windows`.
    WindowTitleSpare,
}

impl BundleWasmModule {
    /// Whether the module is told the bar's controls switching: it asks to, or decorates the
    /// panel bar, whose rail follows them.
    #[must_use]
    pub fn links_controls(&self) -> bool {
        self.links_controls
            || self
                .chrome_slots
                .contains(&BundleChromeSlotKind::PanelBarSpare)
    }

    /// Whether the module decorates ordinary windows' title bars.
    #[must_use]
    pub fn decorates_title_bars(&self) -> bool {
        self.chrome_slots
            .contains(&BundleChromeSlotKind::WindowTitleSpare)
    }
}

impl ThemeBundleSpec {
    /// Whether the bundle's module claims to be built into SeedDesk, which a
    /// theme from a repository never may.
    #[must_use]
    pub fn claims_built_in_wasm(&self) -> bool {
        self.wasm
            .as_ref()
            .is_some_and(|module| module.origin == WasmOriginPolicy::BuiltIn)
    }

    pub fn validate_for_repository(&self) -> Result<(), String> {
        if self.claims_built_in_wasm() {
            return Err(
                "A theme from a repository cannot claim its WebAssembly module is built into SeedDesk. Build it from source or ask for approval of a precompiled module."
                    .into(),
            );
        }
        Ok(())
    }

    /// Everything a bundle must be before any of its files is read: written
    /// for this format, within every limit, with every path inside the
    /// bundle and every file named by its SHA-256.
    pub fn validate(&self) -> Result<(), String> {
        if self.bundle_schema != BUNDLE_SCHEMA {
            return Err(format!(
                "The theme bundle was written for another SeedDesk version (bundle format {}, this SeedDesk reads {BUNDLE_SCHEMA}).",
                self.bundle_schema
            ));
        }
        if self.assets.len() > MAX_BUNDLE_ASSETS {
            return Err(format!(
                "The theme bundle lists {} files; it may list at most {MAX_BUNDLE_ASSETS}.",
                self.assets.len()
            ));
        }
        if self.materials.len() > MAX_BUNDLE_MATERIALS {
            return Err(format!(
                "The theme bundle lists {} materials; it may list at most {MAX_BUNDLE_MATERIALS}.",
                self.materials.len()
            ));
        }
        self.validate_assets()?;
        self.validate_materials()?;
        if let Some(module) = &self.wasm {
            module.validate()?;
        }
        if let Some(accent) = &self.accent {
            accent.validate(&self.assets)?;
        }
        if let Some(background_image) = &self.background_image {
            background_image.validate(&self.assets)?;
        }
        self.fonts.validate(&self.assets)?;
        Ok(())
    }

    /// Returns the declared [`BundleBackgroundImage`] paired with its validated
    /// texture [`BundleAsset`], if present.
    #[must_use]
    pub fn background_image_asset(&self) -> Option<(&BundleBackgroundImage, &BundleAsset)> {
        let bg = self.background_image.as_ref()?;
        let asset = self
            .assets
            .iter()
            .find(|asset| asset.id == bg.asset && asset.kind == BundleAssetKind::Texture)?;
        Some((bg, asset))
    }

    /// Returns the validated font [`BundleAsset`] assigned to `role` (including
    /// heading/display fallback to `fonts.interface` when `faces` leaves them
    /// `original`).
    #[must_use]
    pub fn font_asset(&self, role: super::FaceRole, faces: super::Faces) -> Option<&BundleAsset> {
        let asset_id = self.fonts.effective(role, faces)?;
        self.assets
            .iter()
            .find(|asset| asset.id == asset_id && asset.kind == BundleAssetKind::Font)
    }

    /// Returns the validated audio [`BundleAsset`] matching `asset_id`, if present.
    #[must_use]
    pub fn audio_asset(&self, asset_id: &str) -> Option<&BundleAsset> {
        self.assets
            .iter()
            .find(|asset| asset.id == asset_id && asset.kind == BundleAssetKind::Audio)
    }

    fn validate_assets(&self) -> Result<(), String> {
        let mut ids = BTreeSet::new();
        let mut total: u64 = 0;
        let mut text_total: u64 = 0;
        for asset in &self.assets {
            validate_id(&asset.id, "file")?;
            if !ids.insert(asset.id.as_str()) {
                return Err(format!(
                    "The theme bundle lists the file {:?} twice.",
                    asset.id
                ));
            }
            validate_relative_asset_path(&asset.path)
                .map_err(|reason| format!("The bundle file {:?}: {reason}", asset.id))?;
            validate_sha256(&asset.sha256)
                .map_err(|reason| format!("The bundle file {:?}: {reason}", asset.id))?;
            let largest = asset.kind.max_allowed_bytes();
            if asset.max_bytes == 0 || asset.max_bytes > largest {
                return Err(format!(
                    "The bundle file {:?} is a {} and must allow between 1 and {largest} bytes (it allows {}).",
                    asset.id,
                    asset.kind.described(),
                    asset.max_bytes
                ));
            }
            if asset.kind == BundleAssetKind::Text {
                text_total = text_total
                    .checked_add(asset.max_bytes)
                    .filter(|total| *total <= MAX_BUNDLE_TEXT_BYTES)
                    .ok_or_else(|| {
                        format!(
                            "The theme bundle's text documents together may hold at most {MAX_BUNDLE_TEXT_BYTES} bytes."
                        )
                    })?;
            }
            total = total
                .checked_add(asset.max_bytes)
                .filter(|total| *total <= MAX_BUNDLE_TOTAL_BYTES)
                .ok_or_else(|| {
                    format!(
                        "The theme bundle's files together may hold at most {MAX_BUNDLE_TOTAL_BYTES} bytes."
                    )
                })?;
        }
        Ok(())
    }

    fn validate_materials(&self) -> Result<(), String> {
        let mut ids = BTreeSet::new();
        let mut simulations = BTreeSet::new();
        for material in &self.materials {
            if material.id.starts_with(RESERVED_MATERIAL_PREFIX) {
                return Err(format!(
                    "The bundle material {:?} uses the name prefix {RESERVED_MATERIAL_PREFIX:?}, which SeedDesk keeps for its own materials.",
                    material.id
                ));
            }
            validate_id(&material.id, "material")?;
            if !ids.insert(material.id.as_str()) {
                return Err(format!(
                    "The theme bundle lists the material {:?} twice.",
                    material.id
                ));
            }
            validate_relative_asset_path(&material.wgsl_path)
                .map_err(|reason| format!("The bundle material {:?}: {reason}", material.id))?;
            validate_sha256(&material.sha256)
                .map_err(|reason| format!("The bundle material {:?}: {reason}", material.id))?;
            match (material.role, material.ping_pong_id) {
                (BundleMaterialRole::PingPongSim, None) => {
                    return Err(format!(
                        "The bundle material {:?} is a simulation and needs a ping_pong_id naming its buffers.",
                        material.id
                    ));
                }
                (BundleMaterialRole::PingPongSim, Some(0)) => {
                    return Err(format!(
                        "The bundle material {:?} names the ping_pong_id 0, which names no buffers; it needs a number from 1.",
                        material.id
                    ));
                }
                (BundleMaterialRole::PingPongSim, Some(buffers)) => {
                    if !simulations.insert(buffers) {
                        return Err(format!(
                            "The bundle material {:?} shares the ping_pong_id {buffers} with another simulation; each needs its own.",
                            material.id
                        ));
                    }
                }
                (_, Some(_)) => {
                    return Err(format!(
                        "The bundle material {:?} is not a simulation, so it names no ping_pong_id.",
                        material.id
                    ));
                }
                (_, None) => {}
            }
            let simulation = material.role == BundleMaterialRole::PingPongSim;
            if !simulation && material.ping_pong_format.is_some() {
                return Err(format!(
                    "The bundle material {:?} is not a simulation, so it names no ping_pong_format.",
                    material.id
                ));
            }
            if let Some(scale) = material.ping_pong_scale {
                if !simulation {
                    return Err(format!(
                        "The bundle material {:?} is not a simulation, so it names no ping_pong_scale.",
                        material.id
                    ));
                }
                if !scale.is_finite() || !(MIN_PING_PONG_SCALE..=1.0).contains(&scale) {
                    return Err(format!(
                        "The bundle material {:?} has the ping_pong_scale {scale}, which must be between {MIN_PING_PONG_SCALE} and 1.0.",
                        material.id
                    ));
                }
            }
            if let Some(read) = material.read_ping_pong_id {
                if simulation {
                    return Err(format!(
                        "The bundle material {:?} is a simulation and already reads its own ping_pong_id, so it names no read_ping_pong_id.",
                        material.id
                    ));
                }
                if material.role == BundleMaterialRole::WindowEffect {
                    return Err(format!(
                        "The bundle material {:?} is a window effect, which reads its window and what stands behind it, so it names no read_ping_pong_id.",
                        material.id
                    ));
                }
                let declared = read != 0
                    && self.materials.iter().any(|other| {
                        other.role == BundleMaterialRole::PingPongSim
                            && other.ping_pong_id == Some(read)
                    });
                if !declared {
                    return Err(format!(
                        "The bundle material {:?} reads the simulation {read}, which no ping_pong_sim material of the bundle declares as its ping_pong_id.",
                        material.id
                    ));
                }
            }
            if !material.uniforms.iter().all(|value| value.is_finite()) {
                return Err(format!(
                    "The bundle material {:?} has a non-finite uniform value.",
                    material.id
                ));
            }
            if material.reads_screen
                && !matches!(
                    material.role,
                    BundleMaterialRole::ScreenPost | BundleMaterialRole::WindowEffect
                )
            {
                return Err(format!(
                    "The bundle material {:?} sets reads_screen, which applies only to screen_post and window_effect materials.",
                    material.id
                ));
            }
        }
        Ok(())
    }
}

impl BundleBackgroundImage {
    fn validate(&self, assets: &[BundleAsset]) -> Result<(), String> {
        validate_id(&self.asset, "background image asset")?;
        match assets.iter().find(|asset| asset.id == self.asset) {
            None => Err(format!(
                "The bundle background_image names asset {:?}, which is not listed in assets.",
                self.asset
            )),
            Some(asset) if asset.kind != BundleAssetKind::Texture => Err(format!(
                "The bundle background_image names asset {:?}, which is a {}, not a texture.",
                self.asset,
                asset.kind.described()
            )),
            Some(_) => Ok(()),
        }
    }
}

impl BundleAccentSpec {
    fn validate(&self, assets: &[BundleAsset]) -> Result<(), String> {
        if let Some(asset_id) = &self.emblem_asset {
            validate_id(asset_id, "emblem asset")?;
            match assets.iter().find(|asset| asset.id == *asset_id) {
                None => {
                    return Err(format!(
                        "The bundle accent names emblem_asset {asset_id:?}, which is not listed in assets."
                    ));
                }
                Some(asset) if asset.kind != BundleAssetKind::Svg => {
                    return Err(format!(
                        "The bundle accent names emblem_asset {asset_id:?}, which is a {}, not an SVG picture.",
                        asset.kind.described()
                    ));
                }
                Some(_) => {}
            }
        }
        if !self.emblem_opacity.is_finite() || !(0.0..=1.0).contains(&self.emblem_opacity) {
            return Err(format!(
                "The bundle accent's emblem_opacity must be between 0.0 and 1.0 (got {}).",
                self.emblem_opacity
            ));
        }
        if let Some(frame) = &self.frame {
            frame.validate()?;
        }
        if let Some(plinth) = &self.plinth {
            plinth.validate()?;
        }
        Ok(())
    }
}

impl BundleAccentFrame {
    /// Parses [`Self::path`] into normalized (`0..=100`) vector commands.
    pub fn parse_commands(&self) -> Result<Vec<AccentPathCommand>, String> {
        parse_accent_frame_path(&self.path)
    }

    fn validate(&self) -> Result<(), String> {
        self.parse_commands()?;
        if !self.width.is_finite()
            || !(MIN_ACCENT_FRAME_WIDTH..=MAX_ACCENT_FRAME_WIDTH).contains(&self.width)
        {
            return Err(format!(
                "The bundle accent frame's width must be between {MIN_ACCENT_FRAME_WIDTH} and {MAX_ACCENT_FRAME_WIDTH} (got {}).",
                self.width
            ));
        }
        Ok(())
    }
}

impl BundleAccentPlinth {
    fn validate(&self) -> Result<(), String> {
        if !self.roughness.is_finite() || !(0.0..=1.0).contains(&self.roughness) {
            return Err(format!(
                "The bundle accent plinth's roughness must be between 0.0 and 1.0 (got {}).",
                self.roughness
            ));
        }
        Ok(())
    }
}

/// Parses and validates an SVG path `d` string in normalized `0..=100` unit
/// coordinates supporting `M`, `L`, `H`, `V`, `Q`, `C`, `Z` (and relative
/// lowercase variants).
pub fn parse_accent_frame_path(path: &str) -> Result<Vec<AccentPathCommand>, String> {
    if path.len() > MAX_ACCENT_FRAME_PATH_BYTES {
        return Err(format!(
            "The bundle accent frame path is longer than {MAX_ACCENT_FRAME_PATH_BYTES} bytes."
        ));
    }
    if path
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err("The bundle accent frame path contains a control character.".into());
    }

    let bytes = path.as_bytes();
    let mut pos = 0usize;
    let skip_ws = |pos: &mut usize| {
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
    };
    let skip_sep = |pos: &mut usize, allow_comma: bool| -> Result<(), String> {
        skip_ws(pos);
        if *pos < bytes.len() && bytes[*pos] == b',' {
            if !allow_comma {
                return Err("The bundle accent frame path has an unexpected comma.".into());
            }
            *pos += 1;
            skip_ws(pos);
            if *pos >= bytes.len() || bytes[*pos] == b',' {
                return Err("The bundle accent frame path has a misplaced comma.".into());
            }
        }
        Ok(())
    };
    let next_number = |pos: &mut usize, allow_comma: bool| -> Result<f32, String> {
        skip_sep(pos, allow_comma)?;
        let start = *pos;
        if *pos < bytes.len() && matches!(bytes[*pos], b'+' | b'-') {
            *pos += 1;
        }
        let mut digits = 0usize;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            *pos += 1;
            digits += 1;
        }
        if *pos < bytes.len() && bytes[*pos] == b'.' {
            *pos += 1;
            while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
                *pos += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            return Err("The bundle accent frame path expected a coordinate number.".into());
        }
        if *pos < bytes.len() && matches!(bytes[*pos], b'e' | b'E') {
            *pos += 1;
            if *pos < bytes.len() && matches!(bytes[*pos], b'+' | b'-') {
                *pos += 1;
            }
            let exp_start = *pos;
            while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
                *pos += 1;
            }
            if *pos == exp_start {
                return Err("The bundle accent frame path has an incomplete exponent.".into());
            }
        }
        let value = path[start..*pos].parse::<f32>().map_err(|_| {
            format!(
                "The bundle accent frame path has an invalid number {:?}.",
                &path[start..*pos]
            )
        })?;
        if !value.is_finite() {
            return Err("The bundle accent frame path has a non-finite coordinate.".into());
        }
        Ok(value)
    };
    let check_unit = |value: f32| -> Result<f32, String> {
        if value.is_finite() && (0.0..=100.0).contains(&value) {
            Ok(value)
        } else {
            Err(format!(
                "The bundle accent frame path coordinate {value} is outside 0..=100."
            ))
        }
    };
    let has_number = |pos: usize| -> bool {
        let mut look = pos;
        while look < bytes.len() && bytes[look].is_ascii_whitespace() {
            look += 1;
        }
        if look < bytes.len() && bytes[look] == b',' {
            return true;
        }
        look < bytes.len()
            && (bytes[look].is_ascii_digit() || matches!(bytes[look], b'+' | b'-' | b'.'))
    };

    let mut commands = Vec::new();
    let mut cur_x = 0.0_f32;
    let mut cur_y = 0.0_f32;
    let mut sub_x = 0.0_f32;
    let mut sub_y = 0.0_f32;
    let push_cmd =
        |commands: &mut Vec<AccentPathCommand>, cmd: AccentPathCommand| -> Result<(), String> {
            if commands.len() >= MAX_ACCENT_FRAME_COMMANDS {
                return Err(format!(
                "The bundle accent frame path has more than {MAX_ACCENT_FRAME_COMMANDS} commands."
            ));
            }
            commands.push(cmd);
            Ok(())
        };

    skip_ws(&mut pos);
    if pos >= bytes.len() {
        return Err("The bundle accent frame path is empty.".into());
    }
    while pos < bytes.len() {
        let cmd = bytes[pos];
        if !cmd.is_ascii_alphabetic() {
            return Err(format!(
                "The bundle accent frame path has an unexpected character {:?}.",
                path[pos..].chars().next().unwrap_or('?')
            ));
        }
        if commands.is_empty() && !matches!(cmd, b'M' | b'm') {
            return Err("The bundle accent frame path must start with M or m.".into());
        }
        pos += 1;
        let relative = cmd.is_ascii_lowercase();
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let mut first = true;
                loop {
                    let raw_x = next_number(&mut pos, !first)?;
                    let raw_y = next_number(&mut pos, true)?;
                    let x = check_unit(if relative { cur_x + raw_x } else { raw_x })?;
                    let y = check_unit(if relative { cur_y + raw_y } else { raw_y })?;
                    cur_x = x;
                    cur_y = y;
                    if first {
                        sub_x = x;
                        sub_y = y;
                        push_cmd(&mut commands, AccentPathCommand::MoveTo { x, y })?;
                        first = false;
                    } else {
                        push_cmd(&mut commands, AccentPathCommand::LineTo { x, y })?;
                    }
                    if !has_number(pos) {
                        break;
                    }
                }
            }
            b'L' => {
                let mut first = true;
                loop {
                    let raw_x = next_number(&mut pos, !first)?;
                    let raw_y = next_number(&mut pos, true)?;
                    let x = check_unit(if relative { cur_x + raw_x } else { raw_x })?;
                    let y = check_unit(if relative { cur_y + raw_y } else { raw_y })?;
                    cur_x = x;
                    cur_y = y;
                    push_cmd(&mut commands, AccentPathCommand::LineTo { x, y })?;
                    first = false;
                    if !has_number(pos) {
                        break;
                    }
                }
            }
            b'H' => {
                let mut first = true;
                loop {
                    let raw_x = next_number(&mut pos, !first)?;
                    let x = check_unit(if relative { cur_x + raw_x } else { raw_x })?;
                    cur_x = x;
                    push_cmd(&mut commands, AccentPathCommand::LineTo { x, y: cur_y })?;
                    first = false;
                    if !has_number(pos) {
                        break;
                    }
                }
            }
            b'V' => {
                let mut first = true;
                loop {
                    let raw_y = next_number(&mut pos, !first)?;
                    let y = check_unit(if relative { cur_y + raw_y } else { raw_y })?;
                    cur_y = y;
                    push_cmd(&mut commands, AccentPathCommand::LineTo { x: cur_x, y })?;
                    first = false;
                    if !has_number(pos) {
                        break;
                    }
                }
            }
            b'Q' => {
                let mut first = true;
                loop {
                    let raw_x1 = next_number(&mut pos, !first)?;
                    let raw_y1 = next_number(&mut pos, true)?;
                    let raw_x = next_number(&mut pos, true)?;
                    let raw_y = next_number(&mut pos, true)?;
                    let x1 = check_unit(if relative { cur_x + raw_x1 } else { raw_x1 })?;
                    let y1 = check_unit(if relative { cur_y + raw_y1 } else { raw_y1 })?;
                    let x = check_unit(if relative { cur_x + raw_x } else { raw_x })?;
                    let y = check_unit(if relative { cur_y + raw_y } else { raw_y })?;
                    cur_x = x;
                    cur_y = y;
                    push_cmd(&mut commands, AccentPathCommand::QuadTo { x1, y1, x, y })?;
                    first = false;
                    if !has_number(pos) {
                        break;
                    }
                }
            }
            b'C' => {
                let mut first = true;
                loop {
                    let raw_x1 = next_number(&mut pos, !first)?;
                    let raw_y1 = next_number(&mut pos, true)?;
                    let raw_x2 = next_number(&mut pos, true)?;
                    let raw_y2 = next_number(&mut pos, true)?;
                    let raw_x = next_number(&mut pos, true)?;
                    let raw_y = next_number(&mut pos, true)?;
                    let x1 = check_unit(if relative { cur_x + raw_x1 } else { raw_x1 })?;
                    let y1 = check_unit(if relative { cur_y + raw_y1 } else { raw_y1 })?;
                    let x2 = check_unit(if relative { cur_x + raw_x2 } else { raw_x2 })?;
                    let y2 = check_unit(if relative { cur_y + raw_y2 } else { raw_y2 })?;
                    let x = check_unit(if relative { cur_x + raw_x } else { raw_x })?;
                    let y = check_unit(if relative { cur_y + raw_y } else { raw_y })?;
                    cur_x = x;
                    cur_y = y;
                    push_cmd(
                        &mut commands,
                        AccentPathCommand::CubicTo {
                            x1,
                            y1,
                            x2,
                            y2,
                            x,
                            y,
                        },
                    )?;
                    first = false;
                    if !has_number(pos) {
                        break;
                    }
                }
            }
            b'Z' => {
                cur_x = sub_x;
                cur_y = sub_y;
                push_cmd(&mut commands, AccentPathCommand::Close)?;
            }
            _ => {
                return Err(format!(
                    "The bundle accent frame path uses unsupported command {:?}; use M, L, H, V, Q, C or Z.",
                    cmd as char
                ));
            }
        }
        skip_ws(&mut pos);
    }

    Ok(commands)
}

impl BundleWasmModule {
    fn validate(&self) -> Result<(), String> {
        validate_relative_asset_path(&self.path)
            .map_err(|reason| format!("The bundle's WebAssembly module: {reason}"))?;
        if !(self.sha256.is_empty() && self.origin == WasmOriginPolicy::BuiltIn) {
            validate_sha256(&self.sha256)
                .map_err(|reason| format!("The bundle's WebAssembly module: {reason}"))?;
        }
        if self.max_fuel_per_frame == 0 || self.max_fuel_per_frame > MAX_WASM_FUEL_PER_FRAME {
            return Err(format!(
                "The bundle's WebAssembly module must spend between 1 and {MAX_WASM_FUEL_PER_FRAME} fuel per frame (it asks for {}).",
                self.max_fuel_per_frame
            ));
        }
        if self.max_memory_bytes < WASM_PAGE_BYTES
            || self.max_memory_bytes > MAX_WASM_MEMORY_BYTES
            || !self.max_memory_bytes.is_multiple_of(WASM_PAGE_BYTES)
        {
            return Err(format!(
                "The bundle's WebAssembly module must limit its memory to whole {WASM_PAGE_BYTES}-byte pages, between {WASM_PAGE_BYTES} and {MAX_WASM_MEMORY_BYTES} bytes (it asks for {}).",
                self.max_memory_bytes
            ));
        }
        if self.allowed_layers.is_empty() && !self.deforms_windows && self.chrome_slots.is_empty() {
            return Err(
                "The bundle's WebAssembly module must name at least one layer or chrome slot it decorates, or bend windows."
                    .into(),
            );
        }
        let mut slots = BTreeSet::new();
        if !self.chrome_slots.iter().all(|slot| slots.insert(*slot)) {
            return Err("The bundle's WebAssembly module names a chrome slot twice.".into());
        }
        let mut layers = BTreeSet::new();
        if !self
            .allowed_layers
            .iter()
            .all(|layer| layers.insert(*layer))
        {
            return Err("The bundle's WebAssembly module names a layer twice.".into());
        }
        self.origin.validate(&self.sha256)
    }
}

impl WasmOriginPolicy {
    fn validate(&self, module_sha256: &str) -> Result<(), String> {
        match self {
            Self::BuiltIn => Ok(()),
            Self::HermeticSourceBuild {
                source_manifest,
                toolchain_pin,
                source_sha256,
            } => {
                validate_relative_asset_path(source_manifest).map_err(|reason| {
                    format!("The WebAssembly module's source manifest: {reason}")
                })?;
                validate_sha256(source_sha256)
                    .map_err(|reason| format!("The WebAssembly module's source: {reason}"))?;
                if toolchain_pin.trim().is_empty()
                    || toolchain_pin.len() > MAX_TOOLCHAIN_PIN_BYTES
                    || !toolchain_pin
                        .bytes()
                        .all(|byte| (0x20..=0x7e).contains(&byte))
                {
                    return Err(format!(
                        "The WebAssembly module's toolchain pin must be 1 to {MAX_TOOLCHAIN_PIN_BYTES} printable ASCII characters."
                    ));
                }
                Ok(())
            }
            Self::PrecompiledWithApproval {
                artifact_sha256,
                source_url,
            } => {
                validate_sha256(artifact_sha256).map_err(|reason| {
                    format!("The precompiled WebAssembly module's approved hash: {reason}")
                })?;
                if artifact_sha256 != module_sha256 {
                    return Err(
                        "The precompiled WebAssembly module's approved hash does not match the module's own SHA-256."
                            .into(),
                    );
                }
                if !source_url.starts_with("https://")
                    || source_url.len() > MAX_SOURCE_URL_BYTES
                    || source_url
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(format!(
                        "The precompiled WebAssembly module's source address must be an https:// address of at most {MAX_SOURCE_URL_BYTES} bytes, without spaces."
                    ));
                }
                Ok(())
            }
        }
    }

    /// Checks whether a module with module_sha256 may load under trust: BuiltIn only for
    /// BuiltInTheme, HermeticSourceBuild for built-in/co-dev or an approved external module.
    /// PrecompiledWithApproval requires an approved co-dev commit or approved external module
    /// matching artifact_sha256; BuiltInTheme never carries precompiled modules (built from
    /// SeedDesk source).
    pub fn check_allowed(
        &self,
        trust: WasmTrustContext,
        module_sha256: &str,
    ) -> Result<(), String> {
        if let WasmTrustContext::ExternalRepository {
            approved_module,
            sighted: _,
        } = trust
        {
            let approved = approved_module
                .is_some_and(|approved| ModuleDigest::parse(module_sha256) == Some(approved));
            if !matches!(self, Self::BuiltIn) && !approved {
                return Err(match approved_module {
                    None => "An external repository's WebAssembly module loads only after the person approved it.",
                    Some(_) => "The WebAssembly module is not the one the person approved: its SHA-256 differs.",
                }
                .into());
            }
        }
        match (self, trust) {
            (Self::BuiltIn, WasmTrustContext::BuiltInTheme)
            | (Self::HermeticSourceBuild { .. }, _) => Ok(()),
            (Self::BuiltIn, _) => Err(
                "Only themes built into SeedDesk may load a WebAssembly module that claims to be built in."
                    .into(),
            ),
            (Self::PrecompiledWithApproval { .. }, WasmTrustContext::BuiltInTheme) => Err(
                "A theme built into SeedDesk builds its WebAssembly module from source; it cannot load a precompiled one."
                    .into(),
            ),
            (
                Self::PrecompiledWithApproval { .. },
                WasmTrustContext::CoDevRepository {
                    approved_commit: false,
                },
            ) => Err(
                "A precompiled WebAssembly module loads only from a commit that was approved."
                    .into(),
            ),
            (
                Self::PrecompiledWithApproval {
                    artifact_sha256, ..
                },
                WasmTrustContext::ExternalRepository { .. }
                | WasmTrustContext::CoDevRepository { .. },
            ) => {
                if artifact_sha256 == module_sha256 {
                    Ok(())
                } else {
                    Err(
                        "The precompiled WebAssembly module is not the one that was approved: its SHA-256 differs."
                            .into(),
                    )
                }
            }
        }
    }
}

/// Refuses paths that could escape the bundle folder or be interpreted two ways.
/// Requires a relative POSIX path <= MAX_BUNDLE_PATH_BYTES with no leading '/', '\', control chars,
/// '.' or '..' components, or empty segments.
pub fn validate_relative_asset_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("a file path is empty.".into());
    }
    if path.len() > MAX_BUNDLE_PATH_BYTES {
        return Err(format!(
            "the path {path:?} is longer than {MAX_BUNDLE_PATH_BYTES} bytes."
        ));
    }
    if path.starts_with('/') {
        return Err(format!(
            "the path {path:?} must be relative to the bundle's folder, not start with /."
        ));
    }
    if path.contains('\\') {
        return Err(format!(
            "the path {path:?} must separate folders with /, not \\."
        ));
    }
    if path.chars().any(char::is_control) {
        return Err(format!("the path {path:?} contains a control character."));
    }
    for segment in path.split('/') {
        match segment {
            "" => return Err(format!("the path {path:?} has an empty folder name.")),
            "." | ".." => {
                return Err(format!(
                    "the path {path:?} must stay inside the bundle's folder, without . or .. in it."
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_sha256(digest: &str) -> Result<(), String> {
    if digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err(format!(
            "{digest:?} is not a SHA-256: write 64 lowercase hexadecimal digits."
        ))
    }
}

pub(crate) fn validate_id(id: &str, what: &str) -> Result<(), String> {
    if !id.is_empty()
        && id.len() <= MAX_BUNDLE_ID_BYTES
        && id.starts_with(|first: char| first.is_ascii_lowercase() || first.is_ascii_digit())
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
    {
        Ok(())
    } else {
        Err(format!(
            "The bundle {what} name {id:?} is invalid: use 1 to {MAX_BUNDLE_ID_BYTES} lowercase letters, digits, dashes, underscores and dots, starting with a letter or digit."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{repository, Theme, ORIGINAL_NAME};
    use super::*;

    const HASH_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const HASH_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    const BUNDLE_JSON: &str = r#"{
        "bundle_schema": 2,
        "assets": [
            {"id": "display-face", "kind": "font", "path": "fonts/display.ttf",
             "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
             "max_bytes": 1048576},
            {"id": "brushed.metal", "kind": "normal_map", "path": "maps/brushed_normal.png",
             "sha256": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
             "max_bytes": 4194304},
            {"id": "chime", "kind": "audio", "path": "sounds/chime.wav",
             "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
             "max_bytes": 65536}
        ],
        "materials": [
            {"id": "glow", "role": "screen_post", "wgsl_path": "shaders/glow.wgsl",
             "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
             "quality_cost": 3},
            {"id": "ripples", "role": "ping_pong_sim", "wgsl_path": "shaders/ripples.wgsl",
             "sha256": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
             "ping_pong_id": 7, "kept_under_reduce_motion": true}
        ],
        "wasm": {
            "path": "decor/fireflies.wasm",
            "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "max_fuel_per_frame": 500000,
            "max_memory_bytes": 1048576,
            "origin": {"kind": "hermetic_source_build", "source_manifest": "decor/Cargo.toml",
                       "toolchain_pin": "rust 1.95.0 wasm32-unknown-unknown",
                       "source_sha256": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"},
            "allowed_layers": ["background", "ambient_foreground"]
        }
    }"#;

    fn bundle() -> ThemeBundleSpec {
        let bundle: ThemeBundleSpec = serde_json::from_str(BUNDLE_JSON).expect("the bundle reads");
        bundle.validate().expect("the bundle is valid");
        bundle
    }

    fn module(bundle: &mut ThemeBundleSpec) -> &mut BundleWasmModule {
        bundle.wasm.as_mut().expect("the bundle has a module")
    }

    fn refused(bundle: &ThemeBundleSpec, fragment: &str) {
        let refusal = bundle.validate().expect_err("the bundle is refused");
        assert!(
            refusal.contains(fragment),
            "{refusal:?} does not mention {fragment:?}"
        );
    }

    fn bundled_theme(name: &str, bundle: ThemeBundleSpec) -> Theme {
        let mut theme = Theme::original();
        theme.name = name.to_owned();
        theme.label = "Bundled".to_owned();
        theme.bundle = Some(bundle);
        theme
    }

    fn written(theme: &Theme) -> String {
        serde_json::to_string_pretty(theme).expect("a theme serialises")
    }

    fn precompiled(artifact_sha256: &str) -> WasmOriginPolicy {
        WasmOriginPolicy::PrecompiledWithApproval {
            artifact_sha256: artifact_sha256.to_owned(),
            source_url: "https://example.org/fireflies.wasm".to_owned(),
        }
    }

    #[test]
    fn a_theme_without_a_bundle_reads_and_writes_as_it_did() {
        let original = Theme::original();
        assert_eq!(original.bundle, None);
        let text = written(&original);
        assert!(!text.contains("\"bundle\""), "{text}");
        assert_eq!(Theme::parse(&text), Ok(original));
    }

    #[test]
    fn a_full_bundle_round_trips_through_its_theme() {
        let bundle = bundle();
        assert_eq!(bundle.assets.len(), 3);
        assert_eq!(bundle.materials[1].ping_pong_id, Some(7));
        assert!(bundle.materials[1].kept_under_reduce_motion);
        assert_eq!(bundle.materials[0].quality_cost, 3);
        assert_eq!(
            serde_json::from_str::<ThemeBundleSpec>(
                &serde_json::to_string(&bundle).expect("a bundle serialises")
            )
            .expect("its own output reads"),
            bundle
        );

        let theme = bundled_theme("bundled", bundle);
        let text = written(&theme);
        assert!(text.contains("\"bundle_schema\": 2"), "{text}");
        assert_eq!(Theme::parse(&text), Ok(theme));
    }

    #[test]
    fn a_bundle_may_list_nothing_and_omits_an_absent_module() {
        let empty: ThemeBundleSpec =
            serde_json::from_str(r#"{"bundle_schema": 2}"#).expect("an empty bundle reads");
        assert_eq!(empty.validate(), Ok(()));
        assert_eq!(
            serde_json::to_string(&empty).expect("a bundle serialises"),
            r#"{"bundle_schema":2,"assets":[],"materials":[]}"#
        );
    }

    #[test]
    fn unknown_fields_are_refused_everywhere_in_a_bundle() {
        let with = |from: &str, to: &str| {
            assert!(BUNDLE_JSON.contains(from), "{from}");
            BUNDLE_JSON.replacen(from, to, 1)
        };
        for unknown in [
            with(
                r#""bundle_schema": 2,"#,
                r#""bundle_schema": 2, "extra": 1,"#,
            ),
            with(r#""max_bytes": 65536"#, r#""max_bytes": 65536, "extra": 1"#),
            with(r#""quality_cost": 3"#, r#""quality_cost": 3, "extra": 1"#),
            with(
                r#""max_fuel_per_frame": 500000,"#,
                r#""max_fuel_per_frame": 500000, "extra": 1,"#,
            ),
            with(r#""toolchain_pin""#, r#""extra": 1, "toolchain_pin""#),
        ] {
            assert!(
                serde_json::from_str::<ThemeBundleSpec>(&unknown).is_err(),
                "{unknown}"
            );
        }
        for origin in [
            r#"{"kind": "built_in", "extra": 1}"#,
            r#"{"kind": "precompiled_with_approval", "artifact_sha256": "a", "source_url": "b", "extra": 1}"#,
            r#"{"kind": "downloaded"}"#,
        ] {
            assert!(
                serde_json::from_str::<WasmOriginPolicy>(origin).is_err(),
                "{origin}"
            );
        }
        assert_eq!(
            serde_json::from_str::<WasmOriginPolicy>(r#"{"kind": "built_in"}"#)
                .expect("a built-in origin reads"),
            WasmOriginPolicy::BuiltIn
        );
        assert_eq!(
            serde_json::to_string(&WasmOriginPolicy::BuiltIn).expect("an origin serialises"),
            r#"{"kind":"built_in"}"#
        );
    }

    #[test]
    fn a_bundle_for_another_format_is_refused() {
        for schema in [0, 1, 3] {
            let mut bundle = bundle();
            bundle.bundle_schema = schema;
            refused(&bundle, "another SeedDesk version");
        }
    }

    #[test]
    fn every_path_stays_inside_the_bundle() {
        for path in [
            "",
            "../secret",
            "fonts/../../secret",
            "./fonts/display.ttf",
            "fonts/.",
            "/etc/passwd",
            "a//b",
            "fonts/",
            "a\\b",
            "a\0b",
            "a\nb",
            "a\u{7f}b",
        ] {
            assert!(validate_relative_asset_path(path).is_err(), "{path:?}");
        }
        assert!(validate_relative_asset_path(&"a".repeat(MAX_BUNDLE_PATH_BYTES)).is_ok());
        assert!(validate_relative_asset_path(&"a".repeat(MAX_BUNDLE_PATH_BYTES + 1)).is_err());
        for path in ["fonts/display.ttf", "..hidden/file", "a.b/c..d", "x"] {
            assert_eq!(validate_relative_asset_path(path), Ok(()), "{path:?}");
        }

        let mut asset = bundle();
        asset.assets[0].path = "../secret".into();
        refused(&asset, "\"display-face\"");
        let mut material = bundle();
        material.materials[0].wgsl_path = "/etc/passwd".into();
        refused(&material, "\"glow\"");
        let mut wasm = bundle();
        module(&mut wasm).path = "a//b".into();
        refused(&wasm, "WebAssembly module");
        let mut manifest = bundle();
        module(&mut manifest).origin = WasmOriginPolicy::HermeticSourceBuild {
            source_manifest: "a\\b".into(),
            toolchain_pin: "rust 1.95.0".into(),
            source_sha256: HASH_B.into(),
        };
        refused(&manifest, "source manifest");
    }

    #[test]
    fn every_file_is_named_by_a_lowercase_sha256() {
        for digest in [
            "",
            "0123",
            &HASH_A.to_uppercase(),
            &HASH_A[1..],
            &format!("{HASH_A}0"),
            &HASH_A.replacen('0', "g", 1),
        ] {
            let mut asset = bundle();
            asset.assets[1].sha256 = digest.to_owned();
            refused(&asset, "SHA-256");
            let mut material = bundle();
            material.materials[1].sha256 = digest.to_owned();
            refused(&material, "SHA-256");
            let mut wasm = bundle();
            module(&mut wasm).sha256 = digest.to_owned();
            refused(&wasm, "SHA-256");
            let mut source = bundle();
            module(&mut source).origin = WasmOriginPolicy::HermeticSourceBuild {
                source_manifest: "decor/Cargo.toml".into(),
                toolchain_pin: "rust 1.95.0".into(),
                source_sha256: digest.to_owned(),
            };
            refused(&source, "SHA-256");
            let mut artifact = bundle();
            module(&mut artifact).origin = precompiled(digest);
            refused(&artifact, "SHA-256");
        }
    }

    #[test]
    fn only_a_built_in_module_may_leave_out_its_sha256() {
        let mut manifest = bundle();
        module(&mut manifest).origin = WasmOriginPolicy::BuiltIn;
        manifest.validate().expect("a digest may always be named");
        for digest in ["0123", " ", &HASH_A.to_uppercase()] {
            module(&mut manifest).sha256 = digest.to_owned();
            refused(&manifest, "SHA-256");
        }
        module(&mut manifest).sha256.clear();
        manifest.validate().expect("SeedDesk compiles the module");
        // Written down and read back, it is still left out.
        let written = serde_json::to_value(&manifest).expect("a bundle serialises");
        assert_eq!(written["wasm"].get("sha256"), None);
        let read: ThemeBundleSpec = serde_json::from_value(written).expect("a bundle reads");
        assert_eq!(read, manifest);
        assert!(manifest.validate_for_repository().is_err());

        for origin in [
            precompiled(""),
            precompiled(HASH_A),
            WasmOriginPolicy::HermeticSourceBuild {
                source_manifest: "decor/Cargo.toml".into(),
                toolchain_pin: "rust 1.95.0".into(),
                source_sha256: HASH_B.into(),
            },
        ] {
            module(&mut manifest).origin = origin;
            refused(&manifest, "SHA-256");
        }
    }

    #[test]
    fn names_are_valid_unique_and_never_seeddesk_s_own() {
        let mut asset = bundle();
        asset.assets[2].id = asset.assets[0].id.clone();
        refused(&asset, "twice");
        let mut material = bundle();
        material.materials[1].id = "glow".into();
        material.materials[1].role = BundleMaterialRole::WindowEffect;
        material.materials[1].ping_pong_id = None;
        refused(&material, "twice");
        let mut reserved = bundle();
        reserved.materials[0].id = "seeddesk:glow".into();
        refused(&reserved, "keeps for its own materials");

        for id in [
            String::new(),
            "Glow".into(),
            "-glow".into(),
            "_glow".into(),
            ".glow".into(),
            "glow ring".into(),
            "glöw".into(),
            "a".repeat(MAX_BUNDLE_ID_BYTES + 1),
        ] {
            let mut asset = bundle();
            asset.assets[0].id.clone_from(&id);
            refused(&asset, "is invalid");
            let mut material = bundle();
            material.materials[0].id.clone_from(&id);
            refused(&material, "is invalid");
        }
        for id in ["0glow", "glow.ring_2-b", &"a".repeat(MAX_BUNDLE_ID_BYTES)] {
            let mut asset = bundle();
            id.clone_into(&mut asset.assets[0].id);
            assert_eq!(asset.validate(), Ok(()), "{id}");
        }
    }

    #[test]
    fn only_a_theme_from_an_external_repository_gets_the_strict_budgets() {
        for approved_commit in [false, true] {
            assert_eq!(
                budgets_for_trust(WasmTrustContext::ExternalRepository {
                    approved_module: approved_commit.then(|| digest(HASH_A)),
                    sighted: approved_commit,
                }),
                AssetDecodeBudgets::STRICT_UNTRUSTED
            );
            assert_eq!(
                budgets_for_trust(WasmTrustContext::CoDevRepository { approved_commit }),
                AssetDecodeBudgets::DEFAULT
            );
        }
        assert_eq!(
            budgets_for_trust(WasmTrustContext::BuiltInTheme),
            AssetDecodeBudgets::DEFAULT
        );
        assert_eq!(AssetDecodeBudgets::default(), AssetDecodeBudgets::DEFAULT);
        assert_eq!(
            AssetDecodeBudgets::strict_untrusted(),
            AssetDecodeBudgets::STRICT_UNTRUSTED
        );
    }

    #[test]
    fn the_bundle_limits_are_the_default_budgets() {
        let budgets = AssetDecodeBudgets::DEFAULT;
        assert_eq!(MAX_BUNDLE_ASSETS, budgets.max_bundle_asset_count);
        assert_eq!(MAX_BUNDLE_TOTAL_BYTES, budgets.max_bundle_total_bytes);
        let strict = AssetDecodeBudgets::STRICT_UNTRUSTED;
        for kind in [
            BundleAssetKind::Font,
            BundleAssetKind::Svg,
            BundleAssetKind::Texture,
            BundleAssetKind::NormalMap,
            BundleAssetKind::RoughnessMap,
            BundleAssetKind::Mesh3d,
            BundleAssetKind::Audio,
            BundleAssetKind::Text,
        ] {
            assert_eq!(
                kind.max_allowed_bytes(),
                budgets.max_file_bytes(kind),
                "{kind:?}"
            );
            assert!(
                strict.max_file_bytes(kind) < budgets.max_file_bytes(kind),
                "{kind:?}"
            );
        }
        assert_eq!(strict.max_file_bytes(BundleAssetKind::Texture), 8 * MIB);
        assert_eq!(strict.max_file_bytes(BundleAssetKind::Text), 512 * KIB);
        assert_eq!(MAX_BUNDLE_TEXT_BYTES, budgets.max_bundle_text_bytes);
        assert_eq!(budgets.max_bundle_text_bytes, 4 * MIB);
        assert_eq!(strict.max_bundle_text_bytes, 2 * MIB);
        assert_eq!(
            serde_json::to_string(&BundleAssetKind::Text).unwrap(),
            "\"text\""
        );
        assert_eq!(
            serde_json::from_str::<BundleAssetKind>("\"text\"").unwrap(),
            BundleAssetKind::Text
        );
        assert_eq!(BundleAssetKind::Text.described(), "text document");
    }

    #[test]
    fn every_file_fits_its_kind_and_the_bundle_fits_its_total() {
        let kinds = [
            (BundleAssetKind::Font, 8 * MIB),
            (BundleAssetKind::Svg, MIB),
            (BundleAssetKind::Texture, 16 * MIB),
            (BundleAssetKind::NormalMap, 16 * MIB),
            (BundleAssetKind::RoughnessMap, 16 * MIB),
            (BundleAssetKind::Mesh3d, 8 * MIB),
            (BundleAssetKind::Audio, 4 * MIB),
            (BundleAssetKind::Text, MIB),
        ];
        for (kind, largest) in kinds {
            assert_eq!(kind.max_allowed_bytes(), largest, "{kind:?}");
            let mut bundle = bundle();
            bundle.assets[0].kind = kind;
            bundle.assets[0].max_bytes = largest;
            assert_eq!(bundle.validate(), Ok(()), "{kind:?}");
            bundle.assets[0].max_bytes = largest + 1;
            refused(&bundle, "must allow between 1 and");
            bundle.assets[0].max_bytes = 0;
            refused(&bundle, "must allow between 1 and");
        }

        let texture = |index: usize, max_bytes: u64| BundleAsset {
            id: format!("texture-{index}"),
            kind: BundleAssetKind::Texture,
            path: format!("textures/{index}.png"),
            sha256: HASH_A.into(),
            max_bytes,
        };
        let mut full = ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: (0..8).map(|index| texture(index, 16 * MIB)).collect(),
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        };
        assert_eq!(full.validate(), Ok(()));
        full.assets.push(texture(8, 1));
        refused(&full, "together may hold at most");

        let mut crowded = ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: (0..MAX_BUNDLE_ASSETS)
                .map(|index| texture(index, 1))
                .collect(),
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        };
        assert_eq!(crowded.validate(), Ok(()));
        crowded.assets.push(texture(MAX_BUNDLE_ASSETS, 1));
        refused(&crowded, "at most 256");
    }

    #[test]
    fn a_bundle_lists_at_most_its_materials() {
        let mut bundle = bundle();
        let template = bundle.materials[0].clone();
        bundle.materials = (0..MAX_BUNDLE_MATERIALS)
            .map(|index| BundleMaterial {
                id: format!("glow-{index}"),
                ..template.clone()
            })
            .collect();
        assert_eq!(bundle.validate(), Ok(()));
        bundle.materials.push(BundleMaterial {
            id: "one-too-many".into(),
            ..template
        });
        refused(&bundle, "at most 32");
    }

    #[test]
    fn only_a_simulation_names_its_own_buffers() {
        let mut unnamed = bundle();
        unnamed.materials[1].ping_pong_id = None;
        refused(&unnamed, "needs a ping_pong_id");
        let mut zero = bundle();
        zero.materials[1].ping_pong_id = Some(0);
        refused(&zero, "names the ping_pong_id 0");
        let mut stray = bundle();
        stray.materials[0].ping_pong_id = Some(1);
        refused(&stray, "names no ping_pong_id");
        let mut shared = bundle();
        let mut twin = shared.materials[1].clone();
        twin.id = "ripples-2".into();
        shared.materials.push(twin.clone());
        refused(&shared, "each needs its own");
        twin.ping_pong_id = Some(8);
        shared.materials[2] = twin;
        assert_eq!(shared.validate(), Ok(()));
    }

    #[test]
    fn only_a_simulation_chooses_how_its_buffers_hold_state() {
        let mut float = bundle();
        float.materials[1].ping_pong_format = Some(BundlePingPongFormat::Rgba16f);
        float.materials[1].ping_pong_scale = Some(0.25);
        assert_eq!(float.validate(), Ok(()));
        for scale in [MIN_PING_PONG_SCALE, 1.0] {
            float.materials[1].ping_pong_scale = Some(scale);
            assert_eq!(float.validate(), Ok(()), "{scale}");
        }
        for scale in [0.0, 0.049, 1.01, -0.5, f32::NAN, f32::INFINITY] {
            float.materials[1].ping_pong_scale = Some(scale);
            refused(&float, "must be between 0.05 and 1.0");
        }
        let mut stray_format = bundle();
        stray_format.materials[0].ping_pong_format = Some(BundlePingPongFormat::Rgba8);
        refused(&stray_format, "names no ping_pong_format");
        let mut stray_scale = bundle();
        stray_scale.materials[0].ping_pong_scale = Some(0.5);
        refused(&stray_scale, "names no ping_pong_scale");
    }

    #[test]
    fn a_material_reads_only_a_simulation_its_bundle_declares() {
        let mut reader = bundle();
        reader.materials[0].read_ping_pong_id = Some(7);
        assert_eq!(reader.validate(), Ok(()));
        // Declared after the reader is as good as before it.
        reader.materials.swap(0, 1);
        assert_eq!(reader.validate(), Ok(()));

        let mut unknown = bundle();
        unknown.materials[0].read_ping_pong_id = Some(8);
        refused(&unknown, "no ping_pong_sim material of the bundle declares");
        let mut zero = bundle();
        zero.materials[0].read_ping_pong_id = Some(0);
        refused(&zero, "no ping_pong_sim material of the bundle declares");
        let mut itself = bundle();
        itself.materials[1].read_ping_pong_id = Some(7);
        refused(&itself, "names no read_ping_pong_id");
        let mut window = bundle();
        window.materials[0].role = BundleMaterialRole::WindowEffect;
        window.materials[0].read_ping_pong_id = Some(7);
        refused(&window, "is a window effect");
        // A non-simulation naming the id as its own buffers declares none.
        let mut borrowed = bundle();
        borrowed.materials[0].ping_pong_id = Some(7);
        borrowed.materials[0].read_ping_pong_id = Some(7);
        refused(&borrowed, "names no ping_pong_id");
    }

    #[test]
    fn simulation_fields_read_and_write_back_unchanged() {
        let json = r#"{"id": "field", "role": "ping_pong_sim", "wgsl_path": "shaders/field.wgsl",
            "sha256": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
            "ping_pong_id": 3, "ping_pong_format": "rgba32f", "ping_pong_scale": 0.5}"#;
        let material: BundleMaterial = serde_json::from_str(json).expect("reads");
        assert_eq!(
            material.ping_pong_format,
            Some(BundlePingPongFormat::Rgba32f)
        );
        assert_eq!(material.ping_pong_scale, Some(0.5));
        assert_eq!(material.read_ping_pong_id, None);
        let written = serde_json::to_value(&material).expect("writes");
        assert!(written.get("read_ping_pong_id").is_none());
        assert_eq!(written["ping_pong_format"], "rgba32f");
        let reader = r#"{"id": "show", "role": "living_background", "wgsl_path": "shaders/show.wgsl",
            "sha256": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
            "read_ping_pong_id": 3}"#;
        let reader: BundleMaterial = serde_json::from_str(reader).expect("reads");
        assert_eq!(reader.read_ping_pong_id, Some(3));
        let written = serde_json::to_value(&reader).expect("writes");
        assert!(written.get("ping_pong_format").is_none());
        assert!(written.get("ping_pong_scale").is_none());
        assert_eq!(BundlePingPongFormat::default(), BundlePingPongFormat::Rgba8);
    }

    #[test]
    fn reads_screen_is_accepted_only_on_screen_post_and_window_effect_materials_and_uses_rain_round_trips(
    ) {
        let mut valid_screen = bundle();
        valid_screen.materials[0].role = BundleMaterialRole::ScreenPost;
        valid_screen.materials[0].reads_screen = true;
        valid_screen.materials[0].uses_rain = false;
        assert_eq!(valid_screen.validate(), Ok(()));
        let json = serde_json::to_string(&valid_screen.materials[0]).expect("serialises");
        assert!(json.contains("\"reads_screen\":true"), "{json}");
        assert!(!json.contains("\"uses_rain\""), "{json}");

        let mut valid_bg = bundle();
        valid_bg.materials[0].role = BundleMaterialRole::LivingBackground;
        valid_bg.materials[0].uses_rain = true;
        valid_bg.materials[0].reads_screen = false;
        assert_eq!(valid_bg.validate(), Ok(()));
        let bg_json = serde_json::to_string(&valid_bg.materials[0]).expect("serialises");
        assert!(bg_json.contains("\"uses_rain\":true"), "{bg_json}");
        assert!(!bg_json.contains("\"reads_screen\""), "{bg_json}");
        assert_eq!(
            serde_json::from_str::<BundleMaterial>(&bg_json).expect("reads"),
            valid_bg.materials[0]
        );

        for role in [
            BundleMaterialRole::LivingBackground,
            BundleMaterialRole::SurfaceMaterial,
            BundleMaterialRole::PingPongSim,
        ] {
            let mut invalid = bundle();
            invalid.materials[0].role = role;
            invalid.materials[0].ping_pong_id =
                (role == BundleMaterialRole::PingPongSim).then_some(9);
            invalid.materials[0].reads_screen = true;
            refused(&invalid, "applies only to screen_post and window_effect");
        }

        let mut window = bundle();
        window.materials[0].role = BundleMaterialRole::WindowEffect;
        window.materials[0].reads_screen = true;
        assert_eq!(window.validate(), Ok(()));
    }

    #[test]
    fn a_module_s_fuel_memory_and_layers_are_bounded() {
        for (fuel, accepted) in [
            (0, false),
            (1, true),
            (DEFAULT_WASM_FUEL_PER_FRAME, true),
            (MAX_WASM_FUEL_PER_FRAME, true),
            (MAX_WASM_FUEL_PER_FRAME + 1, false),
        ] {
            let mut bundle = bundle();
            module(&mut bundle).max_fuel_per_frame = fuel;
            assert_eq!(bundle.validate().is_ok(), accepted, "{fuel}");
        }
        for (memory, accepted) in [
            (0, false),
            (WASM_PAGE_BYTES - 1, false),
            (WASM_PAGE_BYTES, true),
            (WASM_PAGE_BYTES + 1, false),
            (3 * WASM_PAGE_BYTES, true),
            (MAX_WASM_MEMORY_BYTES, true),
            (MAX_WASM_MEMORY_BYTES + WASM_PAGE_BYTES, false),
            (u32::MAX, false),
        ] {
            let mut bundle = bundle();
            module(&mut bundle).max_memory_bytes = memory;
            assert_eq!(bundle.validate().is_ok(), accepted, "{memory}");
        }
        let mut none = bundle();
        module(&mut none).allowed_layers.clear();
        refused(&none, "at least one layer");
        // One that only bends windows decorates no layer.
        module(&mut none).deforms_windows = true;
        none.validate().unwrap();
        // Nor does one that only decorates chrome slots, which asks for no overlay.
        let mut slotted = bundle();
        module(&mut slotted).allowed_layers.clear();
        module(&mut slotted).chrome_slots = vec![
            BundleChromeSlotKind::PanelBarSpare,
            BundleChromeSlotKind::WindowTitleSpare,
        ];
        slotted.validate().unwrap();
        let json = serde_json::to_string(module(&mut slotted)).unwrap();
        assert!(
            json.contains(r#""chrome_slots":["panel_bar_spare","window_title_spare"]"#),
            "{json}"
        );
        assert!(!json.contains("links_controls"), "{json}");
        assert!(module(&mut slotted).links_controls());
        assert!(module(&mut slotted).decorates_title_bars());
        module(&mut slotted)
            .chrome_slots
            .push(BundleChromeSlotKind::PanelBarSpare);
        refused(&slotted, "names a chrome slot twice");
        let mut linking = bundle();
        module(&mut linking).links_controls = true;
        assert!(module(&mut linking).links_controls());
        assert!(!module(&mut linking).decorates_title_bars());
        let mut twice = bundle();
        module(&mut twice)
            .allowed_layers
            .push(WasmDecorationLayer::Background);
        refused(&twice, "names a layer twice");
    }

    #[test]
    fn a_precompiled_module_names_its_own_hash_and_a_secure_source() {
        let mut matching = bundle();
        let own = module(&mut matching).sha256.clone();
        module(&mut matching).origin = precompiled(&own);
        assert_eq!(matching.validate(), Ok(()));

        let mut mismatched = bundle();
        module(&mut mismatched).origin = precompiled(HASH_B);
        refused(&mismatched, "does not match");

        for url in [
            "http://example.org/a.wasm".to_owned(),
            "ftp://example.org/a.wasm".to_owned(),
            "example.org/a.wasm".to_owned(),
            "https://example.org/a b.wasm".to_owned(),
            "https://example.org/a\u{7}.wasm".to_owned(),
            format!("https://{}", "a".repeat(MAX_SOURCE_URL_BYTES)),
        ] {
            let mut bundle = bundle();
            module(&mut bundle).origin = WasmOriginPolicy::PrecompiledWithApproval {
                artifact_sha256: own.clone(),
                source_url: url.clone(),
            };
            refused(&bundle, "https://");
        }
    }

    #[test]
    fn a_hermetic_build_pins_a_printable_toolchain() {
        for (pin, accepted) in [
            (String::new(), false),
            ("   ".to_owned(), false),
            ("rust\t1.95".to_owned(), false),
            ("rüst".to_owned(), false),
            ("a".repeat(MAX_TOOLCHAIN_PIN_BYTES + 1), false),
            ("a".repeat(MAX_TOOLCHAIN_PIN_BYTES), true),
            ("rust 1.95.0".to_owned(), true),
        ] {
            let mut bundle = bundle();
            module(&mut bundle).origin = WasmOriginPolicy::HermeticSourceBuild {
                source_manifest: "decor/Cargo.toml".into(),
                toolchain_pin: pin.clone(),
                source_sha256: HASH_B.into(),
            };
            assert_eq!(bundle.validate().is_ok(), accepted, "{pin:?}");
        }
    }

    fn digest(hash: &str) -> ModuleDigest {
        ModuleDigest::parse(hash).expect("a digest")
    }

    #[test]
    fn a_module_digest_is_read_only_from_64_lowercase_hexadecimal_digits() {
        let text = "00ff".repeat(16);
        assert_eq!(digest(&text).bytes()[..3], [0x00, 0xff, 0x00]);
        assert_eq!(ModuleDigest::new(digest(&text).bytes()), digest(&text));
        for not in [
            String::new(),
            text[..63].to_owned(),
            format!("{text}0"),
            text.to_uppercase(),
            text.replace('f', "g"),
            format!(" {}", &text[..63]),
            "é".repeat(32),
        ] {
            assert_eq!(ModuleDigest::parse(&not), None, "{not:?}");
        }
    }

    #[test]
    fn only_an_installed_theme_at_exactly_the_approved_commit_carries_its_approved_module() {
        use WasmTrustContext::{CoDevRepository, ExternalRepository};
        let approved = "0123456789abcdef0123456789abcdef01234567";
        let other = "fedcba9876543210fedcba9876543210fedcba98";
        let long = "0123456789abcdef".repeat(4);
        let uppercase = approved.to_uppercase();
        let padded = format!("{approved} ");
        let not_hexadecimal = "0123456789abcdef0123456789abcdef0123456g";
        let module = digest(HASH_A);
        // (theme commit, approved commit, whether that approves it installed)
        let cases: Vec<(&str, Option<&str>, bool)> = vec![
            (approved, Some(approved), true),
            (&long, Some(&long), true),
            (approved, Some(other), false),
            (other, Some(approved), false),
            (approved, None, false),
            (approved, Some(""), false),
            ("", Some(""), false),
            // A short, uppercase, padded or otherwise malformed name approves
            // nothing, even when both sides write it alike.
            (&approved[..10], Some(approved), false),
            (approved, Some(&approved[..10]), false),
            (&approved[..10], Some(&approved[..10]), false),
            ("HEAD", Some("HEAD"), false),
            (&uppercase, Some(&uppercase), false),
            (&padded, Some(&padded), false),
            (not_hexadecimal, Some(not_hexadecimal), false),
        ];
        for (commit, listed, installed) in cases {
            for (preview, with_module, sighted) in [false, true]
                .into_iter()
                .flat_map(|a| [false, true].map(move |b| (a, b)))
                .flat_map(|(a, b)| [false, true].map(move |c| (a, b, c)))
            {
                let source = AssetThemeSource {
                    co_developed: false,
                    preview,
                    commit,
                    approved: listed
                        .filter(|_| with_module)
                        .map(|commit| ApprovedThemeModule { commit, module }),
                    approved_commit: listed,
                    sighted,
                };
                let at_approved = installed && !preview;
                assert_eq!(
                    WasmTrustContext::for_asset_repository(source),
                    ExternalRepository {
                        approved_module: (at_approved && with_module).then_some(module),
                        // A grant holds without a module too, but only where
                        // a module would load.
                        sighted: at_approved && sighted,
                    },
                    "{commit:?} against {listed:?}, preview: {preview}, \
                     module: {with_module}, sighted: {sighted}"
                );
                // Co-developed stays trusted as approved, previews too.
                assert_eq!(
                    WasmTrustContext::for_asset_repository(AssetThemeSource {
                        co_developed: true,
                        ..source
                    }),
                    CoDevRepository {
                        approved_commit: true
                    }
                );
            }
        }
        for approved_module in [None, Some(module)] {
            for sighted in [false, true] {
                assert_eq!(
                    WasmTrustContext::for_repository_theme(false, approved_module, sighted),
                    ExternalRepository {
                        approved_module,
                        sighted
                    }
                );
                assert_eq!(
                    WasmTrustContext::for_repository_theme(true, approved_module, sighted),
                    CoDevRepository {
                        approved_commit: true
                    }
                );
            }
        }
    }

    #[test]
    fn who_may_load_each_origin() {
        use WasmTrustContext::{BuiltInTheme, CoDevRepository, ExternalRepository};
        let contexts = [
            BuiltInTheme,
            ExternalRepository {
                approved_module: None,
                sighted: false,
            },
            ExternalRepository {
                approved_module: Some(digest(HASH_A)),
                sighted: true,
            },
            ExternalRepository {
                approved_module: Some(digest(HASH_B)),
                sighted: false,
            },
            CoDevRepository {
                approved_commit: false,
            },
            CoDevRepository {
                approved_commit: true,
            },
        ];
        let hermetic = WasmOriginPolicy::HermeticSourceBuild {
            source_manifest: "decor/Cargo.toml".into(),
            toolchain_pin: "rust 1.95.0".into(),
            source_sha256: HASH_B.into(),
        };
        let cases: [(&WasmOriginPolicy, [bool; 6]); 3] = [
            (
                &WasmOriginPolicy::BuiltIn,
                [true, false, false, false, false, false],
            ),
            (&hermetic, [true, false, true, false, true, true]),
            (
                &precompiled(HASH_A),
                [false, false, true, false, false, true],
            ),
        ];
        for (origin, allowed) in cases {
            for (trust, allowed) in contexts.into_iter().zip(allowed) {
                assert_eq!(
                    origin.check_allowed(trust, HASH_A).is_ok(),
                    allowed,
                    "{origin:?} for {trust:?}"
                );
            }
        }
        for trust in [
            ExternalRepository {
                approved_module: Some(digest(HASH_B)),
                sighted: false,
            },
            CoDevRepository {
                approved_commit: true,
            },
        ] {
            assert!(
                precompiled(HASH_A).check_allowed(trust, HASH_B).is_err(),
                "a module other than the declared one never loads ({trust:?})"
            );
        }
    }

    #[test]
    fn original_carries_no_bundle() {
        let mut original = Theme::original();
        original.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        });
        assert_eq!(original.name, ORIGINAL_NAME);
        assert_eq!(
            original.validate(),
            Err("Original carries no Theme Bundle 2.0.".to_owned())
        );
        assert!(Theme::parse(&written(&original)).is_err());
    }

    #[test]
    fn a_theme_refuses_an_invalid_bundle() {
        let mut bundle = bundle();
        bundle.assets[0].path = "../secret".into();
        let refusal = bundled_theme("bundled", bundle)
            .validate()
            .expect_err("the theme is refused");
        assert!(refusal.contains("\"bundled\""), "{refusal}");
        assert!(refusal.contains("bundle's folder"), "{refusal}");
    }

    #[test]
    fn a_repository_theme_never_claims_a_built_in_module() {
        let mut built_in = bundle();
        module(&mut built_in).origin = WasmOriginPolicy::BuiltIn;
        assert!(built_in.claims_built_in_wasm());
        assert!(!bundle().claims_built_in_wasm());

        assert_eq!(
            bundled_theme("bundled", built_in.clone()).validate(),
            Ok(())
        );

        let reference = repository::reference("themes", "bundled").expect("a valid reference");
        let qualified = bundled_theme(&reference, built_in.clone());
        let refusal = qualified.validate().expect_err("the theme is refused");
        assert!(refusal.contains("built into SeedDesk"), "{refusal}");
        assert_eq!(bundled_theme(&reference, bundle()).validate(), Ok(()));

        let source = written(&bundled_theme("bundled", built_in.clone()));
        let refusal =
            repository::validate_theme("bundled", &source).expect_err("the source is refused");
        assert!(refusal.contains("built into SeedDesk"), "{refusal}");
        let source = written(&bundled_theme("bundled", bundle()));
        assert!(repository::validate_theme("bundled", &source).is_ok());

        let catalogue = |theme: Theme| repository::RepositoryThemes {
            schema: repository::CATALOGUE_SCHEMA,
            themes: vec![repository::RepositoryTheme {
                request: None,
                repository: "themes".into(),
                id: "bundled".into(),
                commit: "0123456789abcdef0123456789abcdef01234567".into(),
                theme,
            }],
        };
        let refusal = catalogue(bundled_theme("bundled", built_in))
            .to_bytes()
            .expect_err("the catalogue is refused");
        assert!(refusal.contains("built into SeedDesk"), "{refusal}");
        let bytes = catalogue(bundled_theme("bundled", bundle()))
            .to_bytes()
            .expect("the catalogue is written");
        assert_eq!(
            repository::RepositoryThemes::read(&bytes),
            Ok(catalogue(bundled_theme("bundled", bundle())))
        );
    }

    #[test]
    fn material_uniforms_motion_and_accent_round_trip_and_validate() {
        let mut spec = bundle();
        // Backwards compatibility: omitted fields default to zeros / false / None.
        assert_eq!(spec.materials[0].uniforms, [0.0; 16]);
        assert!(!spec.materials[0].uses_clock);
        assert!(!spec.materials[0].uses_pointer);
        assert_eq!(spec.accent, None);

        spec.assets.push(BundleAsset {
            id: "seal".into(),
            kind: BundleAssetKind::Svg,
            path: "assets/seal.svg".into(),
            sha256: HASH_A.into(),
            max_bytes: 512,
        });
        spec.materials[0].uniforms = [
            0.1, 0.2, 0.3, 0.4, 1.0, 2.0, 3.0, 4.0, 0.5, 0.6, 0.7, 0.8, 0.0, 0.0, 0.0, 1.0,
        ];
        spec.materials[0].uses_clock = true;
        spec.materials[0].uses_pointer = true;
        spec.accent = Some(BundleAccentSpec {
            emblem_asset: Some("seal".into()),
            emblem_opacity: 0.2,
            frame: Some(BundleAccentFrame {
                path: "M 0 100 L 0 46 C 0 20 34 6 50 0 C 66 6 100 20 100 46 L 100 100".into(),
                color: Color::rgba(0x69, 0xa6, 0xff, 0x70),
                width: 2.0,
            }),
            plinth: Some(BundleAccentPlinth {
                color: Color::rgba(0x24, 0x38, 0x7a, 0x5c),
                roughness: 0.65,
                pointer_light: Some(Color::rgb(0x80, 0xe8, 0xff)),
            }),
        });
        assert_eq!(spec.validate(), Ok(()));

        // Round-trip through Theme::parse and repository::validate_theme.
        let theme = bundled_theme("custom-accent", spec.clone());
        let text = written(&theme);
        assert_eq!(Theme::parse(&text), Ok(theme));
        assert!(repository::validate_theme("custom-accent", &text).is_ok());

        // Accent defaults deserialize cleanly when optional fields are omitted.
        let minimal_accent: BundleAccentSpec = serde_json::from_str(
            r##"{"frame":{"path":"M 0 0 L 100 100","color":"#ffffff"},"plinth":{"color":"#112233"}}"##,
        )
        .expect("minimal accent parses");
        assert_eq!(minimal_accent.emblem_asset, None);
        assert_eq!(minimal_accent.emblem_opacity, DEFAULT_EMBLEM_OPACITY);
        assert_eq!(
            minimal_accent.frame.as_ref().unwrap().width,
            DEFAULT_ACCENT_FRAME_WIDTH
        );
        assert_eq!(
            minimal_accent.plinth.as_ref().unwrap().roughness,
            DEFAULT_ACCENT_PLINTH_ROUGHNESS
        );
        assert_eq!(minimal_accent.plinth.as_ref().unwrap().pointer_light, None);

        // Non-finite uniforms are refused.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut invalid = spec.clone();
            invalid.materials[0].uniforms[5] = bad;
            refused(&invalid, "non-finite uniform");
        }

        // Accent emblem_asset must exist and be an SVG asset.
        let mut missing_emblem = spec.clone();
        missing_emblem.accent.as_mut().unwrap().emblem_asset = Some("no-such-svg".into());
        refused(&missing_emblem, "not listed in assets");

        let mut wrong_kind = spec.clone();
        wrong_kind.accent.as_mut().unwrap().emblem_asset = Some("display-face".into());
        refused(&wrong_kind, "not an SVG picture");

        // Accent numeric bounds are enforced.
        for bad_opacity in [-0.01, 1.01, f32::NAN, f32::INFINITY] {
            let mut invalid = spec.clone();
            invalid.accent.as_mut().unwrap().emblem_opacity = bad_opacity;
            refused(&invalid, "emblem_opacity");
        }
        for bad_width in [0.24, 8.01, 0.0, -1.0, f32::NAN, f32::INFINITY] {
            let mut invalid = spec.clone();
            invalid
                .accent
                .as_mut()
                .unwrap()
                .frame
                .as_mut()
                .unwrap()
                .width = bad_width;
            refused(&invalid, "width");
        }
        for bad_roughness in [-0.01, 1.01, f32::NAN, f32::INFINITY] {
            let mut invalid = spec.clone();
            invalid
                .accent
                .as_mut()
                .unwrap()
                .plinth
                .as_mut()
                .unwrap()
                .roughness = bad_roughness;
            refused(&invalid, "roughness");
        }

        // Unknown fields are refused inside accent, frame, and plinth.
        for unknown in [
            r#"{"extra": 1}"#,
            r##"{"frame": {"path": "M 0 0 L 10 10", "color": "#ffffff", "extra": 1}}"##,
            r##"{"plinth": {"color": "#112233", "extra": 1}}"##,
        ] {
            assert!(
                serde_json::from_str::<BundleAccentSpec>(unknown).is_err(),
                "{unknown}"
            );
        }
    }

    #[test]
    fn background_image_validates_texture_asset_and_round_trips() {
        let mut spec = bundle();
        spec.assets.push(BundleAsset {
            id: "still-art".into(),
            kind: BundleAssetKind::Texture,
            path: "assets/still.png".into(),
            sha256: HASH_A.into(),
            max_bytes: 1024,
        });
        spec.background_image = Some(BundleBackgroundImage {
            asset: "still-art".into(),
            rotate_portrait: true,
        });
        assert_eq!(spec.validate(), Ok(()));
        let (bg, asset) = spec
            .background_image_asset()
            .expect("background image resolves its asset");
        assert_eq!(bg.asset, "still-art");
        assert!(bg.rotate_portrait);
        assert_eq!(asset.path, "assets/still.png");

        let theme = bundled_theme("custom-still", spec.clone());
        let text = written(&theme);
        assert_eq!(Theme::parse(&text), Ok(theme));

        // rotate_portrait defaults to false and omits when false.
        let minimal: BundleBackgroundImage =
            serde_json::from_str(r#"{"asset": "still-art"}"#).expect("minimal parses");
        assert!(!minimal.rotate_portrait);
        assert_eq!(
            serde_json::to_string(&minimal).unwrap(),
            r#"{"asset":"still-art"}"#
        );
        assert!(serde_json::from_str::<BundleBackgroundImage>(
            r#"{"asset":"still-art","extra":1}"#
        )
        .is_err());

        // Missing or non-texture assets are refused.
        let mut missing = spec.clone();
        missing.background_image.as_mut().unwrap().asset = "no-such-asset".into();
        refused(&missing, "not listed in assets");

        let mut wrong_kind = spec;
        wrong_kind.background_image.as_mut().unwrap().asset = "display-face".into();
        refused(&wrong_kind, "not a texture");
    }

    #[test]
    fn accent_frame_path_parser_accepts_valid_paths_and_refuses_malformed_ones() {
        let rule = parse_accent_frame_path("M 0 0 L 100 0 L 100 100 L 0 100 Z").unwrap();
        assert_eq!(
            rule,
            vec![
                AccentPathCommand::MoveTo { x: 0.0, y: 0.0 },
                AccentPathCommand::LineTo { x: 100.0, y: 0.0 },
                AccentPathCommand::LineTo { x: 100.0, y: 100.0 },
                AccentPathCommand::LineTo { x: 0.0, y: 100.0 },
                AccentPathCommand::Close,
            ]
        );
        let quad_and_rel =
            parse_accent_frame_path("m 10,10 h 20 v 10 q 10 10 20 0 c 5 5 10 5 15 0 z").unwrap();
        assert_eq!(
            quad_and_rel,
            vec![
                AccentPathCommand::MoveTo { x: 10.0, y: 10.0 },
                AccentPathCommand::LineTo { x: 30.0, y: 10.0 },
                AccentPathCommand::LineTo { x: 30.0, y: 20.0 },
                AccentPathCommand::QuadTo {
                    x1: 40.0,
                    y1: 30.0,
                    x: 50.0,
                    y: 20.0,
                },
                AccentPathCommand::CubicTo {
                    x1: 55.0,
                    y1: 25.0,
                    x2: 60.0,
                    y2: 25.0,
                    x: 65.0,
                    y: 20.0,
                },
                AccentPathCommand::Close,
            ]
        );
        // Implicit LineTo after MoveTo.
        let implicit = parse_accent_frame_path("M 0 0 50 50 100 0").unwrap();
        assert_eq!(
            implicit,
            vec![
                AccentPathCommand::MoveTo { x: 0.0, y: 0.0 },
                AccentPathCommand::LineTo { x: 50.0, y: 50.0 },
                AccentPathCommand::LineTo { x: 100.0, y: 0.0 },
            ]
        );

        let too_many = format!("M 0 0 {}", "L 10 10 ".repeat(MAX_ACCENT_FRAME_COMMANDS));
        let too_long = format!("M 0 0 {}", " ".repeat(MAX_ACCENT_FRAME_PATH_BYTES));
        for invalid in [
            "",
            "   ",
            "L 10 10",
            "M 0",
            "M 0 0 L 10",
            "M 0 0 Q 10 10 20",
            "M 0 0 C 10 10 20 20 30",
            "M 0 0 A 10 10 0 0 1 20 20",
            "M -1 0 L 10 10",
            "M 0 0 L 100.1 0",
            "M 50 50 l 60 0",
            "M 0 0 Z 10 10",
            "M,0 0",
            "M 0,,0",
            "M 0 0,",
            "M 0 0 L 10 10 !",
            "M 0 0\0L 10 10",
            too_many.as_str(),
            too_long.as_str(),
        ] {
            assert!(
                parse_accent_frame_path(invalid).is_err(),
                "must reject {invalid:?}"
            );
        }
    }
}
