//! Prepares a Theme Bundle 2.0 off the drawing thread without touching what the renderer is
//! drawing; compiles WGSL and draws emblems in-process for SeedDesk's own themes and in a limited
//! child process for repository themes.
//! Instantiates the WASM module when its origin allows and checks declared colour pairs: every
//! theme must pass with High contrast on, and SeedDesk's own themes with it off too.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_appearance::appearance::theme::bundle::validate_relative_asset_path;
use seeddesk_appearance::appearance::theme::{
    BundleAssetKind, BundleMaterialRole, Theme, WasmDecorationLayer, WasmTrustContext,
};
use seeddesk_scene::{ResourceId, ShaderId};
use sha2::{Digest, Sha256};

use super::preparation::{ContentAnswer, ContentRequest, ThemeContentPreparer};
use crate::effects::BuiltinEffect;
use crate::engine::SceneRenderer;
use crate::pass3d::pingpong::VerifiedMaterialShader;
use crate::sandbox::{DecorationLayer, SandboxMaterial, ThemeSandboxConfig, ThemeSandboxFactory};
use crate::theme_readability::{evaluate_theme_readability, ThemeReadabilityReport};
use crate::vector::budgets::{validate_wasm_header, BundleBudgetTracker, CheckedBundleAsset};
use crate::wgsl::CompiledShader;

/// Re-exported from seeddesk-appearance so theme installation, preview, and this loader enforce
/// identical MAX_MATERIAL_WGSL_BYTES and decode budgets.
pub use seeddesk_appearance::appearance::theme::bundle::{
    budgets_for_trust, MAX_MATERIAL_WGSL_BYTES,
};

/// Top 16 bits for bundle ShaderIds; bit 63 stays clear so WASM can pass IDs as non-negative i64.
pub const BUNDLE_SHADER_ID_TAG: u64 = 0x5EB5;

/// The top 16 bits of every [`ResourceId`] a bundle asset is registered
/// under, kept apart from [`BUNDLE_SHADER_ID_TAG`].
pub const BUNDLE_RESOURCE_ID_TAG: u64 = 0x5EBA;

const TAG_SHIFT: u32 = 48;
const LOW_BITS: u64 = (1 << TAG_SHIFT) - 1;

pub trait BundleAssetSource {
    /// The file at `relative_path` inside the bundle, refused when the path
    /// could leave the bundle's folder or the file holds more than
    /// `max_bytes`.
    fn read_asset(&self, relative_path: &str, max_bytes: u64) -> Result<Vec<u8>>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InMemoryAssetSource {
    files: BTreeMap<String, Vec<u8>>,
}

impl InMemoryAssetSource {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, relative_path: impl Into<String>, bytes: impl Into<Vec<u8>>) {
        self.files.insert(relative_path.into(), bytes.into());
    }
}

impl BundleAssetSource for InMemoryAssetSource {
    fn read_asset(&self, relative_path: &str, max_bytes: u64) -> Result<Vec<u8>> {
        validate_relative_asset_path(relative_path).map_err(anyhow::Error::msg)?;
        let bytes = self
            .files
            .get(relative_path)
            .with_context(|| format!("the bundle has no file {relative_path:?}"))?;
        ensure!(
            bytes.len() as u64 <= max_bytes,
            "the bundle file {relative_path:?} holds {} bytes, more than the {max_bytes} it may",
            bytes.len()
        );
        Ok(bytes.clone())
    }
}

/// Resolves symlinks and refuses anything other than a regular file inside root.
/// Reads at most max_bytes + 1 bytes so oversized files are refused without buffering them whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryAssetSource {
    root: PathBuf,
}

impl DirectoryAssetSource {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let root = root
            .canonicalize()
            .with_context(|| format!("the bundle folder {} cannot be opened", root.display()))?;
        ensure!(
            root.is_dir(),
            "the bundle folder {} is not a folder",
            root.display()
        );
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl BundleAssetSource for DirectoryAssetSource {
    fn read_asset(&self, relative_path: &str, max_bytes: u64) -> Result<Vec<u8>> {
        validate_relative_asset_path(relative_path).map_err(anyhow::Error::msg)?;
        let resolved = self
            .root
            .join(relative_path)
            .canonicalize()
            .with_context(|| format!("the bundle file {relative_path:?} cannot be opened"))?;
        ensure!(
            resolved.starts_with(&self.root),
            "the bundle file {relative_path:?} leads outside the bundle's folder"
        );
        let named = std::fs::metadata(&resolved)
            .with_context(|| format!("the bundle file {relative_path:?} cannot be opened"))?;
        ensure!(
            named.is_file(),
            "the bundle file {relative_path:?} is not a regular file"
        );
        let file = File::open(&resolved)
            .with_context(|| format!("the bundle file {relative_path:?} cannot be opened"))?;
        // The file opened must be the one resolved, not one swapped in since.
        let opened = file
            .metadata()
            .with_context(|| format!("the bundle file {relative_path:?} cannot be read"))?;
        ensure!(
            opened.dev() == named.dev() && opened.ino() == named.ino(),
            "the bundle file {relative_path:?} changed while it was opened"
        );
        let mut bytes = Vec::new();
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .with_context(|| format!("the bundle file {relative_path:?} cannot be read"))?;
        ensure!(
            bytes.len() as u64 <= max_bytes,
            "the bundle file {relative_path:?} holds more than the {max_bytes} bytes it may"
        );
        Ok(bytes)
    }
}

/// The 64-bit id a domain and a theme's own name for something derive to:
/// `tag` in the top 16 bits, SHA-256 below. Built-in effects' ids are
/// skipped, so a bundle never registers over one.
fn derive_id(domain: &str, theme_name: &str, own_id: &str, tag: u64) -> u64 {
    let mut salt: u32 = 0;
    loop {
        let mut hasher = Sha256::new();
        hasher.update(b"seeddesk-theme-bundle\0");
        hasher.update(domain.as_bytes());
        hasher.update([0]);
        hasher.update(theme_name.as_bytes());
        hasher.update([0]);
        hasher.update(own_id.as_bytes());
        hasher.update(salt.to_le_bytes());
        let digest = hasher.finalize();
        let mut low = [0u8; 8];
        low.copy_from_slice(&digest[..8]);
        let id = (tag << TAG_SHIFT) | (u64::from_le_bytes(low) & LOW_BITS);
        if BuiltinEffect::from_shader_id(ShaderId(id)).is_none() {
            return id;
        }
        salt = salt.wrapping_add(1);
    }
}

pub fn derive_bundle_shader_id(theme_name: &str, material_id: &str) -> ShaderId {
    ShaderId(derive_id(
        "material",
        theme_name,
        material_id,
        BUNDLE_SHADER_ID_TAG,
    ))
}

pub fn derive_bundle_resource_id(theme_name: &str, asset_id: &str) -> ResourceId {
    ResourceId(derive_id(
        "asset",
        theme_name,
        asset_id,
        BUNDLE_RESOURCE_ID_TAG,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedBundleMaterial {
    pub id: String,
    pub shader_id: ShaderId,
    pub role: BundleMaterialRole,
    pub ping_pong_id: Option<u64>,
    pub quality_cost: u16,
    pub kept_under_reduce_motion: bool,
    pub wgsl_source: String,
    /// The compiled shader, checked against the material-pass interface, so
    /// registering it compiles nothing.
    pub verified: VerifiedMaterialShader,
}

impl PreparedBundleMaterial {
    pub fn compiled(&self) -> &CompiledShader {
        self.verified.compiled()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedBundleAsset {
    pub id: String,
    pub resource_id: ResourceId,
    pub kind: BundleAssetKind,
    pub bytes_len: u64,
    /// Straight RGBA8 (w, h, rows) for rasterized SVG emblems; None for header-only encoded images
    /// or empty SVGs.
    pub decoded_rgba: Option<(u32, u32, Vec<u8>)>,
}

/// A theme with everything its bundle brings, checked and ready to go live
/// on one vblank through [`super::AtomicThemeSwitcher`].
pub struct PreparedThemeBundle {
    pub theme: Theme,
    pub trust: WasmTrustContext,
    pub assets: Vec<PreparedBundleAsset>,
    pub materials: Vec<PreparedBundleMaterial>,
    /// The theme's WebAssembly module, checked to start. Only the
    /// validated module is kept: the renderer starts one instance per output
    /// when it goes live, so no instance's memory is held before then.
    pub module: Option<ThemeSandboxFactory>,
    pub readability_normal: ThemeReadabilityReport,
    pub readability_high_contrast: ThemeReadabilityReport,
    /// The encoded bytes every asset holds together.
    pub total_asset_bytes: u64,
}

impl std::fmt::Debug for PreparedThemeBundle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedThemeBundle")
            .field("theme", &self.theme.name)
            .field("trust", &self.trust)
            .field("assets", &self.assets.len())
            .field("materials", &self.materials.len())
            .field("module", &self.module.is_some())
            .field("total_asset_bytes", &self.total_asset_bytes)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ThemeBundleLoader;

/// The SHA-256 of a bundle file as the bundle names it: 64 lowercase
/// hexadecimal digits.
pub fn bundle_file_sha256(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn check_digest(bytes: &[u8], expected: &str, what: &str) -> Result<()> {
    let found = bundle_file_sha256(bytes);
    ensure!(
        found == expected,
        "{what} does not match the SHA-256 the bundle names for it (it hashes to {found}, the bundle names {expected})"
    );
    Ok(())
}

const fn decoration_layer(layer: WasmDecorationLayer) -> DecorationLayer {
    match layer {
        WasmDecorationLayer::Background => DecorationLayer::Background,
        WasmDecorationLayer::WindowChromeDecoration => DecorationLayer::WindowChromeDecoration,
        WasmDecorationLayer::AmbientForeground => DecorationLayer::AmbientForeground,
    }
}

impl ThemeBundleLoader {
    /// Compiles WGSL and draws emblems in one preparer request (skipped if none): in-process
    /// ShaderCompileWorker for built-in themes, limited child process for repository ones.
    /// Restores renderer state after measuring readability swatches; run away from the drawing
    /// thread.
    pub fn prepare(
        theme: Theme,
        trust: WasmTrustContext,
        source: &dyn BundleAssetSource,
        preparer: &dyn ThemeContentPreparer,
        renderer: &mut SceneRenderer,
    ) -> Result<PreparedThemeBundle> {
        theme.validate().map_err(anyhow::Error::msg)?;
        let name = theme.name.clone();
        let refused = |what: &str| format!("the theme {name:?} cannot be applied: {what}");
        let mut tracker = BundleBudgetTracker::new(budgets_for_trust(trust));
        let mut assets = Vec::new();
        let mut materials = Vec::new();
        let mut module = None;

        if let Some(bundle) = &theme.bundle {
            if !matches!(trust, WasmTrustContext::BuiltInTheme) {
                bundle
                    .validate_for_repository()
                    .map_err(anyhow::Error::msg)
                    .with_context(|| refused("it claims what only SeedDesk's own themes may"))?;
            }
            let (read_assets, emblems) = read_assets(&name, bundle, source, &mut tracker)
                .with_context(|| refused("one of its files was refused"))?;
            let sources = read_materials(bundle, source)
                .with_context(|| refused("one of its materials was refused"))?;
            let request = ContentRequest {
                budgets: *tracker.budgets(),
                materials: sources.clone(),
                emblems: emblems.iter().map(|emblem| emblem.bytes.clone()).collect(),
                planned: emblems
                    .iter()
                    .map(|emblem| (emblem.width, emblem.height))
                    .collect(),
                vulkan: preparer.vulkan_shader_facts(),
            };
            let answer = if request.is_empty() {
                ContentAnswer {
                    materials: Vec::new(),
                    pictures: Vec::new(),
                }
            } else {
                preparer
                    .prepare_content(&request)
                    .with_context(|| refused("its materials and pictures could not be prepared"))?
            };
            ensure!(
                answer.materials.len() == sources.len() && answer.pictures.len() == emblems.len(),
                "{}",
                refused("its materials and pictures were not all prepared")
            );
            assets = finish_assets(bundle, read_assets, &emblems, answer.pictures)
                .with_context(|| refused("one of its files was refused"))?;
            materials = finish_materials(&name, bundle, sources, answer.materials)
                .with_context(|| refused("one of its materials was refused"))?;

            if let Some(wasm) = &bundle.wasm {
                wasm.origin
                    .check_allowed(trust, &wasm.sha256)
                    .map_err(anyhow::Error::msg)
                    .with_context(|| refused("its WebAssembly module may not load"))?;
                let budgets = tracker.budgets();
                let bytes = source
                    .read_asset(&wasm.path, budgets.max_wasm_bytes)
                    .and_then(|bytes| {
                        check_digest(&bytes, &wasm.sha256, "the WebAssembly module")?;
                        validate_wasm_header(&bytes, budgets)?;
                        Ok(bytes)
                    })
                    .with_context(|| refused("its WebAssembly module was refused"))?;
                // Asked again of the bytes about to run, whatever the theme
                // declares for them.
                wasm.origin
                    .check_allowed(trust, &bundle_file_sha256(&bytes))
                    .map_err(anyhow::Error::msg)
                    .with_context(|| refused("its WebAssembly module may not load"))?;
                let config = ThemeSandboxConfig {
                    max_fuel_per_frame: wasm.max_fuel_per_frame,
                    max_memory_bytes: wasm.max_memory_bytes as usize,
                    allowed_layers: wasm
                        .allowed_layers
                        .iter()
                        .copied()
                        .map(decoration_layer)
                        .collect(),
                    allowed_materials: materials
                        .iter()
                        .map(|m| SandboxMaterial {
                            shader_id: m.shader_id,
                            ping_pong_id: m.ping_pong_id,
                            quality_cost: m.quality_cost,
                            measured_cost: m.compiled().cost,
                        })
                        .collect(),
                    allowed_resource_ids: assets.iter().map(|a| a.resource_id).collect(),
                };
                let factory = ThemeSandboxFactory::new(&bytes, config)
                    .with_context(|| refused("its WebAssembly module cannot start"))?;
                // Started once to prove it starts, then let go.
                drop(
                    factory
                        .instantiate()
                        .with_context(|| refused("its WebAssembly module cannot start"))?,
                );
                module = Some(factory);
            }
        }

        let readability_normal = evaluate_theme_readability(renderer, &theme, false)
            .with_context(|| refused("its colours could not be measured"))?;
        let readability_high_contrast = evaluate_theme_readability(renderer, &theme, true)
            .with_context(|| refused("its colours could not be measured"))?;
        // Every theme reads with High contrast on, so the person's own
        // setting holds; ordinary contrast is held only for SeedDesk's own
        // themes, which promise it (THEMING.md, "What every theme is held to").
        let ordinary: &[_] = if matches!(trust, WasmTrustContext::BuiltInTheme) {
            &readability_normal.shortfalls
        } else {
            &[]
        };
        let shortfalls: Vec<String> = ordinary
            .iter()
            .chain(&readability_high_contrast.shortfalls)
            .map(ToString::to_string)
            .collect();
        if !shortfalls.is_empty() {
            bail!(
                "{}: {}",
                refused("some of its text would not be readable"),
                shortfalls.join("; ")
            );
        }

        Ok(PreparedThemeBundle {
            theme,
            trust,
            assets,
            materials,
            module,
            readability_normal,
            readability_high_contrast,
            total_asset_bytes: tracker.total_bytes(),
        })
    }
}

struct PlannedEmblem {
    asset: usize,
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

/// Validates bundle files under the same budgets as installation and preview and pre-plans SVG
/// emblems so the bundle pays its budget before the preparer draws them off the drawing thread.
fn read_assets(
    theme_name: &str,
    bundle: &seeddesk_appearance::appearance::theme::ThemeBundleSpec,
    source: &dyn BundleAssetSource,
    tracker: &mut BundleBudgetTracker,
) -> Result<(Vec<PreparedBundleAsset>, Vec<PlannedEmblem>)> {
    let mut prepared = Vec::with_capacity(bundle.assets.len());
    let mut emblems = Vec::new();
    let mut resource_ids = BTreeSet::new();
    for (index, asset) in bundle.assets.iter().enumerate() {
        let mut checked = || -> Result<PreparedBundleAsset> {
            let bytes = source.read_asset(&asset.path, asset.max_bytes)?;
            check_digest(&bytes, &asset.sha256, "the file")?;
            let len = bytes.len() as u64;
            let found = tracker.add_bundle_asset(
                asset.kind,
                &bytes,
                seeddesk_scene::count_svg_path_commands,
            )?;
            if let CheckedBundleAsset::Svg(Some(plan)) = found {
                emblems.push(PlannedEmblem {
                    asset: index,
                    width: plan.width,
                    height: plan.height,
                    bytes: bytes.clone(),
                });
            }
            let resource_id = derive_bundle_resource_id(theme_name, &asset.id);
            ensure!(
                resource_ids.insert(resource_id),
                "its id derives to the same resource as another file's"
            );
            Ok(PreparedBundleAsset {
                id: asset.id.clone(),
                resource_id,
                kind: asset.kind,
                bytes_len: len,
                decoded_rgba: None,
            })
        };
        prepared.push(checked().with_context(|| format!("the bundle file {:?}", asset.id))?);
    }
    Ok((prepared, emblems))
}

fn finish_assets(
    bundle: &seeddesk_appearance::appearance::theme::ThemeBundleSpec,
    mut assets: Vec<PreparedBundleAsset>,
    emblems: &[PlannedEmblem],
    pictures: Vec<Result<super::preparation::PreparedPicture, String>>,
) -> Result<Vec<PreparedBundleAsset>> {
    for (emblem, picture) in emblems.iter().zip(pictures) {
        let picture = picture
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("the bundle file {:?}", bundle.assets[emblem.asset].id))?;
        assets[emblem.asset].decoded_rgba = Some((picture.width, picture.height, picture.rgba));
    }
    Ok(assets)
}

fn read_materials(
    bundle: &seeddesk_appearance::appearance::theme::ThemeBundleSpec,
    source: &dyn BundleAssetSource,
) -> Result<Vec<String>> {
    let mut sources = Vec::with_capacity(bundle.materials.len());
    for material in &bundle.materials {
        let wgsl = source
            .read_asset(&material.wgsl_path, MAX_MATERIAL_WGSL_BYTES)
            .and_then(|bytes| {
                check_digest(&bytes, &material.sha256, "the WGSL source")?;
                String::from_utf8(bytes).context("the WGSL source is not UTF-8")
            })
            .with_context(|| format!("the bundle material {:?}", material.id))?;
        sources.push(wgsl);
    }
    Ok(sources)
}

fn finish_materials(
    theme_name: &str,
    bundle: &seeddesk_appearance::appearance::theme::ThemeBundleSpec,
    sources: Vec<String>,
    answers: Vec<Result<super::preparation::PreparedMaterial, String>>,
) -> Result<Vec<PreparedBundleMaterial>> {
    let mut shader_ids = BTreeSet::new();
    let mut prepared = Vec::with_capacity(bundle.materials.len());
    for ((material, wgsl_source), answer) in bundle.materials.iter().zip(sources).zip(answers) {
        let what = || format!("the bundle material {:?}", material.id);
        let verified = answer
            .map_err(anyhow::Error::msg)
            .with_context(what)?
            .into_verified();
        let shader_id = derive_bundle_shader_id(theme_name, &material.id);
        ensure!(
            shader_ids.insert(shader_id),
            "{}: its id derives to the same shader as another material's",
            what()
        );
        prepared.push(PreparedBundleMaterial {
            id: material.id.clone(),
            shader_id,
            role: material.role,
            ping_pong_id: material.ping_pong_id,
            quality_cost: material.quality_cost,
            kept_under_reduce_motion: material.kept_under_reduce_motion,
            wgsl_source,
            verified,
        });
    }
    Ok(prepared)
}
