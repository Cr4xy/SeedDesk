//! Headless GPU-swatch readability evaluator.
//! Renders bounded swatches through SceneRenderer to measure WCAG 2.1 luminance and contrast from
//! output pixels, retiring duplicated Rust shader mirrors.

use anyhow::ensure;
use seeddesk_scene::{
    BoxFill, ColorRgba, CornerSpec, FrameEvalContext, NodeId, NodeKind, RectF, SceneId, SceneNode,
    SceneTree, TileCacheHint, Transform3D,
};
use serde::{Deserialize, Serialize};

use crate::color::srgb_u8_to_linear;
use crate::engine::SceneRenderer;

pub const WCAG_AA_NORMAL_MIN: f64 = 4.5;

/// Minimum WCAG 2.1 Level AA contrast ratio for large text and UI control boundaries.
pub const WCAG_AA_LARGE_MIN: f64 = 3.0;

pub const WCAG_AAA_NORMAL_MIN: f64 = 7.0;

/// Maximum swatch dimension in pixels to keep readability evaluations bounded.
pub const MAX_SWATCH_DIMENSION: u32 = 512;

#[derive(Clone, Debug, PartialEq)]
pub struct SwatchSpec {
    /// Swatch width in pixels (`1..=512`).
    pub width: u32,
    /// Swatch height in pixels (`1..=512`).
    pub height: u32,
    pub backdrop: BoxFill,
    /// Optional translucent frosted backdrop blur layer `(blur_radius, tint)`
    /// placed between `backdrop` and `foreground`.
    pub backdrop_blur: Option<(f32, ColorRgba)>,
    /// Optional surface a see-through `surface_fill` stands on, drawn over
    /// the backdrop and blur and under the surface.
    pub under_fill: Option<BoxFill>,
    pub surface_fill: Option<BoxFill>,
    /// Corner shapes applied to `surface_fill` and `backdrop_blur`.
    pub corners: [CornerSpec; 4],
    pub foreground: ColorRgba,
    /// Region inside `[0..width, 0..height]` where `foreground` is drawn and sampled.
    pub foreground_rect: RectF,
}

impl SwatchSpec {
    pub fn solid(background: ColorRgba, foreground: ColorRgba) -> Self {
        Self {
            width: 64,
            height: 32,
            backdrop: BoxFill::Solid(background),
            backdrop_blur: None,
            under_fill: None,
            surface_fill: None,
            corners: [CornerSpec::Square; 4],
            foreground,
            foreground_rect: RectF::new(16.0, 8.0, 32.0, 16.0),
        }
    }

    pub fn over_backdrop(
        width: u32,
        height: u32,
        backdrop: BoxFill,
        backdrop_blur: Option<(f32, ColorRgba)>,
        foreground: ColorRgba,
    ) -> Self {
        let inset_x = (width as f32 * 0.25).floor();
        let inset_y = (height as f32 * 0.25).floor();
        let fg_w = (width as f32 - inset_x * 2.0).max(1.0);
        let fg_h = (height as f32 - inset_y * 2.0).max(1.0);
        Self {
            width,
            height,
            backdrop,
            backdrop_blur,
            under_fill: None,
            surface_fill: None,
            corners: [CornerSpec::Square; 4],
            foreground,
            foreground_rect: RectF::new(inset_x, inset_y, fg_w, fg_h),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadabilityReport {
    pub min_contrast: f64,
    pub median_contrast: f64,
    pub max_contrast: f64,
    pub foreground_luminance: f64,
    pub background_luminance: f64,
    pub meets_aa_normal: bool,
    pub meets_aa_large: bool,
    pub meets_aaa_normal: bool,
    pub sample_count: usize,
}

#[inline]
pub fn relative_luminance_srgb(rgb: [u8; 3]) -> f64 {
    0.2126 * srgb_u8_to_linear(rgb[0])
        + 0.7152 * srgb_u8_to_linear(rgb[1])
        + 0.0722 * srgb_u8_to_linear(rgb[2])
}

#[inline]
pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    let la = relative_luminance_srgb(a);
    let lb = relative_luminance_srgb(b);
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Renders `spec` through `renderer` (both background-only and with foreground)
/// and measures exact per-pixel WCAG 2.1 contrast across `spec.foreground_rect`.
pub fn evaluate_swatch(
    renderer: &mut SceneRenderer,
    spec: &SwatchSpec,
) -> anyhow::Result<ReadabilityReport> {
    ensure!(
        spec.width > 0
            && spec.height > 0
            && spec.width <= MAX_SWATCH_DIMENSION
            && spec.height <= MAX_SWATCH_DIMENSION,
        "swatch dimensions {}x{} out of bounds (1..={MAX_SWATCH_DIMENSION})",
        spec.width,
        spec.height
    );
    let viewport = [spec.width, spec.height];
    let full = RectF::new(0.0, 0.0, spec.width as f32, spec.height as f32);
    let fg_region = spec.foreground_rect.intersect(full).ok_or_else(|| {
        anyhow::anyhow!("swatch foreground_rect does not overlap swatch viewport")
    })?;

    let x0 = fg_region.x.ceil().clamp(0.0, spec.width as f32) as u32;
    let y0 = fg_region.y.ceil().clamp(0.0, spec.height as f32) as u32;
    let x1 = fg_region.right().floor().clamp(0.0, spec.width as f32) as u32;
    let y1 = fg_region.bottom().floor().clamp(0.0, spec.height as f32) as u32;
    ensure!(
        x1 > x0 && y1 > y0,
        "swatch foreground_rect covers zero whole pixels"
    );

    let ctx = FrameEvalContext::default();

    let bg_tree = build_swatch_tree(spec, false)?;
    renderer.invalidate_frame();
    let bg_frame = renderer.render_scene(&bg_tree, &ctx, viewport)?;

    let fg_tree = build_swatch_tree(spec, true)?;
    renderer.invalidate_frame();
    let fg_frame = renderer.render_scene(&fg_tree, &ctx, viewport)?;

    let w = spec.width as usize;
    let mut contrasts = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize);
    let mut fg_lum_sum = 0.0f64;
    let mut bg_lum_sum = 0.0f64;

    for y in y0..y1 {
        for x in x0..x1 {
            let idx = (y as usize * w + x as usize) * 4;
            let bg_rgb = [
                bg_frame.pixels[idx],
                bg_frame.pixels[idx + 1],
                bg_frame.pixels[idx + 2],
            ];
            let fg_rgb = [
                fg_frame.pixels[idx],
                fg_frame.pixels[idx + 1],
                fg_frame.pixels[idx + 2],
            ];
            bg_lum_sum += relative_luminance_srgb(bg_rgb);
            fg_lum_sum += relative_luminance_srgb(fg_rgb);
            contrasts.push(contrast_ratio(fg_rgb, bg_rgb));
        }
    }

    contrasts.sort_by(f64::total_cmp);
    let sample_count = contrasts.len();
    let min_contrast = contrasts[0];
    let max_contrast = contrasts[sample_count - 1];
    let median_contrast = if sample_count % 2 == 1 {
        contrasts[sample_count / 2]
    } else {
        0.5 * (contrasts[sample_count / 2 - 1] + contrasts[sample_count / 2])
    };

    Ok(ReadabilityReport {
        min_contrast,
        median_contrast,
        max_contrast,
        foreground_luminance: fg_lum_sum / sample_count as f64,
        background_luminance: bg_lum_sum / sample_count as f64,
        meets_aa_normal: min_contrast >= WCAG_AA_NORMAL_MIN,
        meets_aa_large: min_contrast >= WCAG_AA_LARGE_MIN,
        meets_aaa_normal: min_contrast >= WCAG_AAA_NORMAL_MIN,
        sample_count,
    })
}

/// The colours `spec` renders as through `renderer`: the foreground over its
/// surface, and the surface alone, each read at the middle of
/// `spec.foreground_rect` from the rendered pixels.
pub fn swatch_colours(
    renderer: &mut SceneRenderer,
    spec: &SwatchSpec,
) -> anyhow::Result<([u8; 3], [u8; 3])> {
    ensure!(
        spec.width > 0
            && spec.height > 0
            && spec.width <= MAX_SWATCH_DIMENSION
            && spec.height <= MAX_SWATCH_DIMENSION,
        "swatch dimensions {}x{} out of bounds (1..={MAX_SWATCH_DIMENSION})",
        spec.width,
        spec.height
    );
    let viewport = [spec.width, spec.height];
    let ctx = FrameEvalContext::default();
    let x = (spec.foreground_rect.x + spec.foreground_rect.width * 0.5)
        .floor()
        .clamp(0.0, spec.width as f32 - 1.0) as usize;
    let y = (spec.foreground_rect.y + spec.foreground_rect.height * 0.5)
        .floor()
        .clamp(0.0, spec.height as f32 - 1.0) as usize;
    let at = (y * spec.width as usize + x) * 4;
    renderer.invalidate_frame();
    let ground = renderer.render_scene(&build_swatch_tree(spec, false)?, &ctx, viewport)?;
    renderer.invalidate_frame();
    let drawn = renderer.render_scene(&build_swatch_tree(spec, true)?, &ctx, viewport)?;
    let pick = |pixels: &[u8]| [pixels[at], pixels[at + 1], pixels[at + 2]];
    Ok((pick(&drawn.pixels), pick(&ground.pixels)))
}

fn build_swatch_tree(spec: &SwatchSpec, include_foreground: bool) -> anyhow::Result<SceneTree> {
    let mut tree = SceneTree::new(SceneId(if include_foreground {
        0x57A7_0002
    } else {
        0x57A7_0001
    }));
    let full = RectF::new(0.0, 0.0, spec.width as f32, spec.height as f32);
    let mut children = Vec::new();

    tree.upsert_node(SceneNode::new(
        NodeId(2),
        NodeKind::SdfBox {
            bounds: full,
            corners: [CornerSpec::Square; 4],
            fill: spec.backdrop,
            border_width: 0.0,
            border_color: ColorRgba::TRANSPARENT,
            shadow: None,
        },
    ))?;
    children.push(NodeId(2));

    if let Some((blur_radius, tint)) = spec.backdrop_blur {
        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::BackdropBlur {
                bounds: full,
                corners: spec.corners,
                blur_radius,
                tint,
            },
        ))?;
        children.push(NodeId(3));
    }

    if let Some(under_fill) = spec.under_fill {
        tree.upsert_node(SceneNode::new(
            NodeId(6),
            NodeKind::SdfBox {
                bounds: full,
                corners: spec.corners,
                fill: under_fill,
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        ))?;
        children.push(NodeId(6));
    }

    if let Some(surface_fill) = spec.surface_fill {
        tree.upsert_node(SceneNode::new(
            NodeId(4),
            NodeKind::SdfBox {
                bounds: full,
                corners: spec.corners,
                fill: surface_fill,
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        ))?;
        children.push(NodeId(4));
    }

    if include_foreground {
        tree.upsert_node(SceneNode::new(
            NodeId(5),
            NodeKind::SdfBox {
                bounds: spec.foreground_rect,
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(spec.foreground),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        ))?;
        children.push(NodeId(5));
    }

    tree.upsert_node(SceneNode::new(
        NodeId(1),
        NodeKind::Group {
            transform: Transform3D::IDENTITY,
            clip: None,
            opacity: 1.0,
            tile_cache: TileCacheHint::Dynamic,
            children,
        },
    ))?;
    tree.set_root(Some(NodeId(1)))?;
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::SceneRendererConfig;
    use crate::RenderTier;

    #[test]
    fn wcag_contrast_distinguishes_passing_and_failing_swatches() {
        let mut renderer =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();

        // White text on dark Original ground (#181818) -> far above AAA (7:1).
        let dark_bg = ColorRgba([24.0 / 255.0, 24.0 / 255.0, 24.0 / 255.0, 1.0]);
        let high =
            evaluate_swatch(&mut renderer, &SwatchSpec::solid(dark_bg, ColorRgba::WHITE)).unwrap();
        assert!(high.meets_aa_normal, "{high:?}");
        assert!(high.meets_aa_large, "{high:?}");
        assert!(high.meets_aaa_normal, "{high:?}");
        assert!(high.min_contrast > 15.0, "{high:?}");

        let low_bg = ColorRgba([0.35, 0.35, 0.35, 1.0]);
        let low_fg = ColorRgba([0.45, 0.45, 0.45, 1.0]);
        let low = evaluate_swatch(&mut renderer, &SwatchSpec::solid(low_bg, low_fg)).unwrap();
        assert!(!low.meets_aa_normal, "{low:?}");
        assert!(!low.meets_aa_large, "{low:?}");
        assert!(low.min_contrast < 2.0, "{low:?}");

        let med_bg = ColorRgba([0.0, 0.0, 0.0, 1.0]);
        let med_fg = ColorRgba([0.42, 0.42, 0.42, 1.0]);
        let med = evaluate_swatch(&mut renderer, &SwatchSpec::solid(med_bg, med_fg)).unwrap();
        assert!(!med.meets_aa_normal, "{med:?}");
        assert!(med.meets_aa_large, "{med:?}");
    }
}
