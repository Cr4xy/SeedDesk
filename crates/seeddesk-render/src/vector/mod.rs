//! Vector rendering pipeline: vello_cpu sparse-strip rasterisation cached in TextureAtlas (raster),
//! svgtypes 2.5D/3D mesh extrusion (triangulate), header-first untrusted bundle budgets (budgets),
//! and emblem rasterisation (svg_document).

pub mod budgets;
pub mod raster;
pub mod svg_document;
pub mod triangulate;

#[cfg(test)]
mod tests;

pub use budgets::{
    validate_audio_header, validate_font_header, validate_image_header, validate_mesh_buffers,
    validate_svg_document, validate_wasm_header, AssetDecodeBudgets, AudioFormat, AudioHeaderInfo,
    BundleBudgetTracker, ImageFormat, ImageHeaderInfo, SvgValidationSummary,
};
pub use raster::{
    cache_scene_vector, cache_scene_vector_tiles, quantize_vector_scale,
    rasterize_and_cache_vector, rasterize_vector_path, vector_cache_key, vector_paint_bounds,
    vector_tile_layout, CachedVector, RasterizedVector, VectorCacheStats, VectorRasterRequest,
    VectorTileLayout, MAX_VECTOR_SCALE, MAX_VECTOR_TILES_PER_PATH, MAX_VECTOR_TILE_DIMENSION,
    MIN_VECTOR_SCALE,
};
pub use svg_document::{
    rasterize_svg_document, rasterize_svg_document_admitted, RasterizedSvgDocument,
    MAX_SVG_RASTER_DIMENSION, SVG_RASTER_SCALE,
};
pub use triangulate::{
    extrude_vector_to_mesh3d, flatten_vector_commands, parse_svg_path_data, triangulate_polygon_2d,
    BevelOptions, ExtrudeOptions, TriangulatedMesh, Triangulation2D, MIN_FLATNESS_TOLERANCE,
};

use seeddesk_scene::{ColorRgba, VectorPathCommand};
use vello_cpu::kurbo::{BezPath, Point};

pub fn bez_path(commands: &[VectorPathCommand]) -> BezPath {
    let point = |x: f32, y: f32| Point::new(f64::from(x), f64::from(y));
    let mut path = BezPath::new();
    for command in commands {
        match *command {
            VectorPathCommand::MoveTo { x, y } => path.move_to(point(x, y)),
            VectorPathCommand::LineTo { x, y } => path.line_to(point(x, y)),
            VectorPathCommand::QuadTo { x1, y1, x, y } => path.quad_to(point(x1, y1), point(x, y)),
            VectorPathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => path.curve_to(point(x1, y1), point(x2, y2), point(x, y)),
            VectorPathCommand::Close => path.close_path(),
        }
    }
    path
}

/// Fills SVG path data with `color` on a transparent `width`×`height`
/// canvas and returns its premultiplied RGBA8 pixels, row by row.
pub fn render_svg_to_rgba(
    svg_path: &str,
    color: ColorRgba,
    width: u16,
    height: u16,
) -> anyhow::Result<Vec<u8>> {
    let commands = seeddesk_scene::parse_svg_path(svg_path)?;
    let [red, green, blue, alpha] = color.to_rgba8();
    let mut context = vello_cpu::RenderContext::new(width, height);
    context.set_paint(vello_cpu::peniko::Color::from_rgba8(
        red, green, blue, alpha,
    ));
    context.fill_path(&bez_path(&commands));
    context.flush();
    let mut pixmap = vello_cpu::Pixmap::new(width, height);
    context.render(&mut pixmap, &mut vello_cpu::Resources::new());
    let pixels: &[u8] = bytemuck::cast_slice(pixmap.data());
    Ok(pixels.to_vec())
}
