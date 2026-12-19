//! Prepares Theme Bundles 2.0 off the drawing thread (loader) and activates them atomically on one
//! vblank (atomic_switch).
//! Material compilation and emblem drawing (preparation) run in-process for built-in themes and in
//! a short-lived, limited render-daemon child for repository themes.

pub mod atomic_switch;
pub mod loader;
pub mod preparation;
pub mod shipped_bundles;
pub mod vitrail_wasm;

#[cfg(test)]
mod headroom_tests;
#[cfg(test)]
mod preparation_tests;
#[cfg(test)]
mod tests;

// The appearance types this module's interface carries, so a renderer
// that prepares or stages bundles needs no appearance dependency of its own.
pub use seeddesk_appearance::appearance::theme::{
    BundleAsset, BundleAssetKind, BundleMaterial, BundleMaterialRole, BundleWasmModule,
    ModuleDigest, Theme, ThemeBundleSpec, WasmDecorationLayer, WasmOriginPolicy, WasmTrustContext,
    BUNDLE_SCHEMA,
};

pub use atomic_switch::{AtomicThemeSwitcher, ThemeSwitchReceipt};
pub use loader::{
    budgets_for_trust, bundle_file_sha256, derive_bundle_resource_id, derive_bundle_shader_id,
    BundleAssetSource, DirectoryAssetSource, InMemoryAssetSource, PreparedBundleAsset,
    PreparedBundleMaterial, PreparedThemeBundle, ThemeBundleLoader, BUNDLE_RESOURCE_ID_TAG,
    BUNDLE_SHADER_ID_TAG, MAX_MATERIAL_WGSL_BYTES,
};
pub use shipped_bundles::{
    prepare_shipped_bundle, shipped_bundle_source, ShippedAsset, ShippedMaterial, SHIPPED_ASSETS,
    SHIPPED_MATERIALS,
};
