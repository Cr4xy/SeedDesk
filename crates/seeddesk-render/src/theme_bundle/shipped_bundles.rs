//! Built-in Theme Bundle 2.0 file loading from `seeddesk-appearance`'s
//! auto-discovered packaged theme files (`themes/<name>/`) and the modules
//! `seeddesk-theme-wasm` compiled from their `wasm-src/`.
//!
//! Uniforms row 0 of custom materials must remain the average additive colour;
//! the CPU tier uses it instead of WGSL
//! (`crate::pass3d::pingpong::reference_material_fragment`).

use anyhow::{Context, Result};
use seeddesk_appearance::appearance::theme::{
    named, shipped_bundle_files, ShippedBundleFiles, WasmTrustContext,
};
use seeddesk_theme_wasm::{shipped_theme_wasm, ShippedThemeWasm};

use super::loader::{InMemoryAssetSource, PreparedThemeBundle, ThemeBundleLoader};
use crate::engine::SceneRenderer;
use crate::wgsl::ShaderCompileWorker;

/// Returns the shipped bundle files by path discovered from
/// `crates/seeddesk-appearance/themes/<name>/`, with the module compiled from
/// its `wasm-src/`, or `None` when the theme carries neither.
pub fn shipped_bundle_source(theme_name: &str) -> Option<InMemoryAssetSource> {
    bundle_source(
        shipped_bundle_files(theme_name),
        shipped_theme_wasm(theme_name),
    )
}

/// `files` and the `compiled` module as one bundle, or none without either.
pub(super) fn bundle_source(
    files: ShippedBundleFiles,
    compiled: Option<&ShippedThemeWasm>,
) -> Option<InMemoryAssetSource> {
    if files.is_empty() && compiled.is_none() {
        return None;
    }
    let mut source = InMemoryAssetSource::new();
    for &(path, bytes) in files {
        source.insert(path, bytes);
    }
    if let Some(compiled) = compiled {
        source.insert(compiled.wasm_path, compiled.bytes);
    }
    Some(source)
}

/// Exact manifest bytes checked against the broker's grant; drafts or disk themes cannot inherit
/// it.
pub fn shipped_manifest(theme_name: &str) -> Option<&'static str> {
    seeddesk_appearance::appearance::theme::SHIPPED
        .iter()
        .find(|theme| theme.name == theme_name)
        .map(|theme| theme.file)
}

/// Prepares `theme_name` as `BuiltInTheme` (verifying SHA-256 digests, compiling materials on
/// `worker`, and measuring High contrast off/on; Original installs nothing). Run off the drawing
/// thread.
pub fn prepare_shipped_bundle(
    theme_name: &str,
    worker: &ShaderCompileWorker,
    renderer: &mut SceneRenderer,
) -> Result<PreparedThemeBundle> {
    let theme =
        named(theme_name).with_context(|| format!("SeedDesk ships no theme {theme_name:?}"))?;
    let source = match shipped_bundle_source(theme_name) {
        Some(source) => source,
        None if theme.bundle.is_none() => InMemoryAssetSource::new(),
        None => anyhow::bail!(
            "the theme {theme_name:?} lists a bundle SeedDesk does not carry the files of"
        ),
    };
    ThemeBundleLoader::prepare(
        theme,
        WasmTrustContext::BuiltInTheme,
        &source,
        worker,
        renderer,
    )
}
