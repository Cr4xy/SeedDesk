//! Shell text rasterization, decoded-font/cache ownership and request timing.
pub mod metrics;
pub mod raster;
pub static MUTATOR_FONT_PATH: std::sync::LazyLock<std::path::PathBuf> =
    std::sync::LazyLock::new(|| seeddesk_core::system_fonts::SystemFont::Sans.path());
pub mod primitives;
pub mod text_geometry;

#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-shell-paint/test-support");
