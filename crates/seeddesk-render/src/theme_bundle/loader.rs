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
    BundleAssetKind, BundleMaterialRole, BundlePingPongFormat, BundleWasmModule, Theme,
    WasmDecorationLayer, WasmOriginPolicy, WasmTrustContext,
};
use seeddesk_scene::{ResourceId, ShaderId};
use sha2::{Digest, Sha256};

use super::preparation::{
    ContentAnswer, ContentRequest, MaterialBudget, MaterialSource, ThemeContentPreparer,
};
use crate::effects::BuiltinEffect;
use crate::engine::SceneRenderer;
use crate::pass3d::pingpong::VerifiedMaterialShader;
use crate::pass3d::PingPongFormat;
use crate::sandbox::{
    DecorationLayer, EventModes, SandboxMaterial, ThemeSandboxConfig, ThemeSandboxFactory,
    WorldVmFactory,
};
use crate::theme_readability::{evaluate_theme_readability_with_materials, ThemeReadabilityReport};
use crate::vector::budgets::{
    validate_background_image_png, validate_bundle_font, validate_sample_audio_wav,
    validate_wasm_header, validate_wav_audio, BundleBudgetTracker, CheckedBundleAsset,
};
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

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedBundleMaterial {
    pub id: String,
    pub shader_id: ShaderId,
    pub role: BundleMaterialRole,
    pub ping_pong_id: Option<u64>,
    /// How the simulation `ping_pong_id` names holds its state; `Rgba8` for every other role.
    pub ping_pong_format: PingPongFormat,
    /// The simulation's targets as a fraction of the display each way; `1.0` for every other
    /// role.
    pub ping_pong_scale: f32,
    /// The simulation of the same bundle this material reads as `input0` without writing it.
    pub read_ping_pong_id: Option<u64>,
    /// The sixteen uniforms the bundle declares, which a module's pass starts from.
    pub uniforms: [f32; 16],
    pub quality_cost: u16,
    pub kept_under_reduce_motion: bool,
    pub uses_clock: bool,
    pub uses_rain: bool,
    pub reads_screen: bool,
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
    /// Straight RGBA8 (w, h, rows) for rasterized SVG emblems; None for header-only encoded images,
    /// text documents, or empty SVGs.
    pub decoded_rgba: Option<(u32, u32, Vec<u8>)>,
    /// Validated UTF-8 text for [`BundleAssetKind::Text`] assets; `None` for other asset kinds.
    pub text: Option<String>,
}

/// A theme with everything its bundle brings, checked and ready to go live
/// on one vblank through [`super::AtomicThemeSwitcher`].
pub struct PreparedThemeBundle {
    pub theme: Theme,
    pub trust: WasmTrustContext,
    pub assets: Vec<PreparedBundleAsset>,
    pub materials: Vec<PreparedBundleMaterial>,
    /// The theme's legacy per-output (`tick`) WebAssembly module, checked to start. Only the
    /// validated module is kept: the renderer starts one instance per output
    /// when it goes live, so no instance's memory is held before then.
    pub module: Option<ThemeSandboxFactory>,
    /// The theme's session-wide (`world_step` + `world_render_output`) WebAssembly module,
    /// checked to start and populated with verified bundled text assets. Mutually exclusive with
    /// [`Self::module`].
    pub world_module: Option<WorldVmFactory>,
    pub readability_normal: ThemeReadabilityReport,
    pub readability_high_contrast: ThemeReadabilityReport,
    /// The encoded bytes every asset holds together.
    pub total_asset_bytes: u64,
}

impl PreparedThemeBundle {
    /// Whether this theme carries either a legacy per-output module or a session-wide world module.
    #[must_use]
    pub const fn has_module(&self) -> bool {
        self.module.is_some() || self.world_module.is_some()
    }

    /// Decoration layers allowed for whichever WebAssembly module this bundle carries (empty when
    /// it carries none).
    #[must_use]
    pub fn allowed_module_layers(&self) -> &[DecorationLayer] {
        if let Some(world) = &self.world_module {
            &world.config().allowed_layers
        } else if let Some(legacy) = &self.module {
            &legacy.config().allowed_layers
        } else {
            &[]
        }
    }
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
            .field("world_module", &self.world_module.is_some())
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

/// The SHA-256 of a module's `bytes`, which must be the one the bundle names. Only a module built
/// into SeedDesk, in one of SeedDesk's own themes, may be named by none: its bytes come compiled
/// into this very program.
fn module_digest(bytes: &[u8], wasm: &BundleWasmModule, trust: WasmTrustContext) -> Result<String> {
    let built_in =
        trust == WasmTrustContext::BuiltInTheme && wasm.origin == WasmOriginPolicy::BuiltIn;
    if !(wasm.sha256.is_empty() && built_in) {
        check_digest(bytes, &wasm.sha256, "the WebAssembly module")?;
    }
    Ok(bundle_file_sha256(bytes))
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
        Self::prepare_withholding(theme, &[], trust, source, preparer, renderer)
    }

    /// As [`Self::prepare`], for a theme whose bundle lost the materials it declared at the places
    /// `withheld` names (indices into its own list of materials) to permissions not granted. Its
    /// module still finds every remaining material at the place its bundle declares it, and finds
    /// nothing at a withheld one.
    pub fn prepare_withholding(
        theme: Theme,
        withheld: &[usize],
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
        let mut world_module = None;

        if let Some(bundle) = &theme.bundle {
            if !matches!(trust, WasmTrustContext::BuiltInTheme) {
                bundle
                    .validate_for_repository()
                    .map_err(anyhow::Error::msg)
                    .with_context(|| refused("it claims what only SeedDesk's own themes may"))?;
            }
            let (read_assets, emblems) =
                read_assets(&name, bundle, &theme.sounds, source, &mut tracker)
                    .with_context(|| refused("one of its files was refused"))?;
            let sources = read_materials(bundle, source)
                .with_context(|| refused("one of its materials was refused"))?;
            let request = ContentRequest {
                budgets: *tracker.budgets(),
                materials: bundle
                    .materials
                    .iter()
                    .zip(&sources)
                    .map(|(material, wgsl)| MaterialSource {
                        wgsl: wgsl.clone(),
                        budget: MaterialBudget::of(material.role),
                    })
                    .collect(),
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
                        validate_wasm_header(&bytes, budgets)?;
                        Ok(bytes)
                    })
                    .with_context(|| refused("its WebAssembly module was refused"))?;
                let digest = module_digest(&bytes, wasm, trust)
                    .with_context(|| refused("its WebAssembly module was refused"))?;
                // Asked again of the bytes about to run, whatever the theme
                // declares for them.
                wasm.origin
                    .check_allowed(trust, &digest)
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
                        .zip((0..).filter(|place| !withheld.contains(place)))
                        .map(|(m, declared_index)| SandboxMaterial {
                            shader_id: m.shader_id,
                            declared_index,
                            ping_pong_id: m.ping_pong_id,
                            read_ping_pong_id: m.read_ping_pong_id,
                            default_uniforms: m.uniforms,
                            living_background: m.role == BundleMaterialRole::LivingBackground,
                            kept_under_reduce_motion: m.kept_under_reduce_motion,
                            ping_pong_scale: m.ping_pong_scale,
                            ping_pong_format: m.ping_pong_format,
                            quality_cost: m.quality_cost,
                            measured_cost: m.compiled().cost,
                        })
                        .collect(),
                    allowed_resource_ids: assets.iter().map(|a| a.resource_id).collect(),
                };
                let factory = ThemeSandboxFactory::new(&bytes, config)
                    .with_context(|| refused("its WebAssembly module cannot start"))?;
                // Dispatch automatically by exports: `world_step` + `world_render_output` runs
                // through the 1x session-wide `WorldVmRunner`, while `tick`-only modules run
                // through the legacy per-output `ThemeModuleRunner`.
                if let Some(world_factory) = WorldVmFactory::new(&factory, EventModes::default())
                    .with_context(|| refused("its WebAssembly module cannot start"))?
                {
                    let mut world_factory = world_factory
                        .with_prepared_text_assets(&assets)
                        .with_context(|| refused("its bundled text assets were refused"))?;
                    // Only a module whose theme declares it bends windows is asked to; the
                    // daemon has already struck that word where bending windows is not granted.
                    if !wasm.deforms_windows {
                        world_factory = world_factory.without_window_bends();
                    }
                    world_factory
                        .probe_instantiate()
                        .with_context(|| refused("its WebAssembly module cannot start"))?;
                    world_module = Some(world_factory);
                } else {
                    // Started once to prove it starts, then let go.
                    drop(
                        factory
                            .instantiate()
                            .with_context(|| refused("its WebAssembly module cannot start"))?,
                    );
                    module = Some(factory);
                }
            }
        }

        let readability_normal =
            evaluate_theme_readability_with_materials(renderer, &theme, false, &materials)
                .with_context(|| refused("its colours could not be measured"))?;
        let readability_high_contrast =
            evaluate_theme_readability_with_materials(renderer, &theme, true, &materials)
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
            world_module,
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
    sounds: &seeddesk_appearance::appearance::theme::sounds::Sounds,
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
            if bundle
                .background_image
                .as_ref()
                .is_some_and(|bg| bg.asset == asset.id)
            {
                validate_background_image_png(&bytes, tracker.budgets())?;
            }
            if asset.kind == BundleAssetKind::Font {
                validate_bundle_font(&bytes, tracker.budgets())?;
            }
            if asset.kind == BundleAssetKind::Audio {
                if sounds.references_sample_asset(&asset.id) {
                    validate_sample_audio_wav(&bytes, tracker.budgets())?;
                } else if bytes.starts_with(b"RIFF") {
                    validate_wav_audio(
                        &bytes,
                        tracker.budgets(),
                        tracker.budgets().max_audio_duration_ms,
                    )?;
                }
            }
            let mut text = None;
            match found {
                CheckedBundleAsset::Svg(Some(plan)) => {
                    emblems.push(PlannedEmblem {
                        asset: index,
                        width: plan.width,
                        height: plan.height,
                        bytes: bytes.clone(),
                    });
                }
                CheckedBundleAsset::Text(validated) => {
                    text = Some(validated.to_owned());
                }
                _ => {}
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
                text,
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

/// The renderer's state format for the one a bundle declares.
pub fn ping_pong_format(format: BundlePingPongFormat) -> PingPongFormat {
    match format {
        BundlePingPongFormat::Rgba8 => PingPongFormat::Rgba8,
        BundlePingPongFormat::Rgba16f => PingPongFormat::Rgba16f,
        BundlePingPongFormat::Rgba32f => PingPongFormat::Rgba32f,
    }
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
        // A material reading a simulation of its own bundle finds it in `input0`.
        ensure!(
            !(material.role == BundleMaterialRole::ScreenPost
                && !material.reads_screen
                && material.read_ping_pong_id.is_none()
                && verified.reads_input0()),
            "{}: samples input0 without declaring `reads_screen: true`",
            what()
        );
        ensure!(
            !(material.role == BundleMaterialRole::WindowEffect
                && !material.reads_screen
                && verified.reads_input1()),
            "{}: samples input1 without declaring `reads_screen: true`",
            what()
        );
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
            ping_pong_format: ping_pong_format(material.ping_pong_format.unwrap_or_default()),
            ping_pong_scale: material
                .ping_pong_scale
                .map_or(1.0, crate::pass3d::clamp_ping_pong_scale),
            read_ping_pong_id: material.read_ping_pong_id,
            uniforms: material.uniforms,
            quality_cost: material.quality_cost,
            kept_under_reduce_motion: material.kept_under_reduce_motion,
            uses_clock: material.uses_clock,
            uses_rain: material.uses_rain,
            reads_screen: material.reads_screen,
            wgsl_source,
            verified,
        });
    }
    Ok(prepared)
}
