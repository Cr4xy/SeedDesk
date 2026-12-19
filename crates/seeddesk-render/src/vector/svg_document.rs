//! Plans and rasterises untrusted Theme Bundle emblem SVGs via plan_svg_document (shared with
//! install/preview) and vello_cpu: draws filled <path> elements with inherited fill/opacity/viewBox
//! (xMidYMid meet). Silently skips <defs>, <clipPath>, display="none", and elements under a
//! transform rather than misplacing them.

use anyhow::Result;
use seeddesk_appearance::appearance::theme::bundle_assets::{
    plan_svg_document, SvgRasterPlan, SvgRootGeometry,
};
use vello_cpu::kurbo::Affine;
use vello_cpu::peniko::{Color, Fill};

use super::{bez_path, parse_svg_path_data, AssetDecodeBudgets};

pub use seeddesk_appearance::appearance::theme::bundle_assets::{
    MAX_SVG_RASTER_DIMENSION, SVG_RASTER_SCALE,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterizedSvgDocument {
    pub width: u32,
    pub height: u32,
    /// Straight (not premultiplied) RGBA8, row by row.
    pub rgba: Vec<u8>,
}

/// Validates and rasterises bytes at intrinsic size * SVG_RASTER_SCALE, aspect-preserved and
/// clamped to MAX_SVG_RASTER_DIMENSION and budgets (max_image_dimension, max_image_pixels); returns
/// Ok(None) if valid with nothing to paint.
pub fn rasterize_svg_document(
    bytes: &[u8],
    budgets: &AssetDecodeBudgets,
) -> Result<Option<RasterizedSvgDocument>> {
    rasterize_svg_document_admitted(bytes, budgets, &mut |_| Ok(()))
}

/// Like rasterize_svg_document, but invokes admit(byte_size) once dimensions are known and before
/// allocating or drawing so oversized pictures are rejected early; skips admit when nothing paints.
pub fn rasterize_svg_document_admitted(
    bytes: &[u8],
    budgets: &AssetDecodeBudgets,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<Option<RasterizedSvgDocument>> {
    let Some(plan) = plan_svg_document(bytes, budgets, seeddesk_scene::count_svg_path_commands)?
    else {
        return Ok(None);
    };
    admit(plan.rgba_bytes())?;
    draw_svg_plan(&plan, budgets).map(Some)
}

pub fn draw_svg_plan(
    plan: &SvgRasterPlan<'_>,
    budgets: &AssetDecodeBudgets,
) -> Result<RasterizedSvgDocument> {
    let (width, height) = (plan.width, plan.height);
    let mut context = vello_cpu::RenderContext::new(width as u16, height as u16);
    context.set_transform(user_to_raster(&plan.geometry, [width, height]));
    for path in &plan.paths {
        let commands = parse_svg_path_data(path.d, budgets)?;
        let [r, g, b, a] = path.rgba;
        context.set_fill_rule(if path.even_odd {
            Fill::EvenOdd
        } else {
            Fill::NonZero
        });
        context.set_paint(Color::from_rgba8(r, g, b, a));
        context.fill_path(&bez_path(&commands));
    }
    context.flush();
    let mut pixmap = vello_cpu::Pixmap::new(width as u16, height as u16);
    context.render(&mut pixmap, &mut vello_cpu::Resources::new());
    let mut rgba = bytemuck::cast_slice::<_, u8>(pixmap.data()).to_vec();
    unpremultiply(&mut rgba);
    Ok(RasterizedSvgDocument {
        width,
        height,
        rgba,
    })
}

/// Maps user units onto a `size` raster: through the `viewBox`, centred and
/// scaled to fit, or by the intrinsic size without one.
fn user_to_raster(geometry: &SvgRootGeometry, size: [u32; 2]) -> Affine {
    let [w, h] = size.map(f64::from);
    match geometry.view_box {
        Some([x, y, vw, vh]) => {
            let scale = (w / vw).min(h / vh);
            let dx = (w - vw * scale) * 0.5;
            let dy = (h - vh * scale) * 0.5;
            Affine::translate((dx, dy)) * Affine::scale(scale) * Affine::translate((-x, -y))
        }
        None => {
            let [iw, ih] = geometry.intrinsic_size();
            Affine::scale_non_uniform(w / iw, h / ih)
        }
    }
}

fn unpremultiply(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            pixel[..3].fill(0);
        } else if alpha < 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
}
