//! Re-exports Theme Bundle 2.0 header/budget checks from seeddesk-appearance (single source shared
//! with theme installation and preview) and adds renderer-typed checks for SVG path data
//! (seeddesk-scene) and decoded meshes.

use anyhow::{ensure, Result};
use seeddesk_scene::Vertex3D;

pub use seeddesk_appearance::appearance::theme::bundle::AssetDecodeBudgets;
pub use seeddesk_appearance::appearance::theme::bundle_assets::{
    validate_audio_header, validate_background_image_png, validate_bundle_font,
    validate_font_header, validate_image_header, validate_sample_audio_wav, validate_text_asset,
    validate_wasm_header, validate_wav_audio, AssetCheckError, AudioFormat, AudioHeaderInfo,
    BundleBudgetTracker, CheckedBundleAsset, ImageFormat, ImageHeaderInfo, SvgValidationSummary,
};

/// Validates an SVG without building a tree: checks size, UTF-8, nesting depth, absence of entity
/// declarations/scripts/event handlers/external or local-file refs, and cumulative d-path commands
/// against the remaining budget.
pub fn validate_svg_document(
    bytes: &[u8],
    budgets: &AssetDecodeBudgets,
) -> Result<SvgValidationSummary> {
    Ok(
        seeddesk_appearance::appearance::theme::bundle_assets::validate_svg_document_with(
            bytes,
            budgets,
            seeddesk_scene::count_svg_path_commands,
        )?,
    )
}

/// Checks a decoded mesh: within the vertex and index budgets, whole
/// triangles, every index naming a vertex, and every coordinate finite.
pub fn validate_mesh_buffers(
    vertices: &[Vertex3D],
    indices: &[u32],
    budgets: &AssetDecodeBudgets,
) -> Result<()> {
    seeddesk_appearance::appearance::theme::bundle_assets::validate_mesh_indices(
        vertices.len(),
        indices,
        budgets,
    )?;
    ensure!(
        vertices.iter().all(|v| {
            v.pos.iter().all(|c| c.is_finite())
                && v.normal.iter().all(|c| c.is_finite())
                && v.uv.iter().all(|c| c.is_finite())
        }),
        "the mesh has a non-finite vertex position, normal or texture coordinate"
    );
    Ok(())
}
