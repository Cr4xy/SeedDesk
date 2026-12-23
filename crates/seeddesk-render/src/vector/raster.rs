//! Rasterises scene vector paths via vello_cpu sparse strips into tight premultiplied RGBA8 tiles
//! cached in the shared TextureAtlas so unchanged paths are rasterised once and sampled by all
//! tiers.

use anyhow::{bail, ensure, Result};
use seeddesk_scene::{
    ColorRgba, FillRule, StrokeCap, StrokeJoin, VectorFill, VectorPathCommand, VectorStroke,
};
use vello_cpu::kurbo::{Affine, Cap, Join, Shape, Stroke};
use vello_cpu::peniko::{Color, Fill, Gradient};

use super::bez_path;
use super::triangulate::command_is_finite;
use crate::atlas::{compute_vector_cache_key, AtlasRegion, TextureAtlas, VectorCacheKey};

/// The widest and tallest tile one vector path rasterises to. A path that
/// would be larger at its requested scale is rasterised at a smaller one.
pub const MAX_VECTOR_TILE_DIMENSION: u32 = 2048;

pub const MIN_VECTOR_SCALE: f32 = 0.1;

pub const MAX_VECTOR_SCALE: f32 = 16.0;

/// 2^22 px limit so f32 retains subpixel precision.
const MAX_DEVICE_COORDINATE: f64 = 4_194_304.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VectorRasterRequest<'a> {
    pub commands: &'a [VectorPathCommand],
    pub fill: Option<VectorFill>,
    pub stroke: Option<VectorStroke>,
    pub fill_rule: FillRule,
    /// Device pixels per path unit; clamped by [`quantize_vector_scale`].
    pub scale: f32,
}

impl<'a> VectorRasterRequest<'a> {
    /// A request for `commands` with no paint yet, filled by the non-zero
    /// rule at scale 1.
    pub fn new(commands: &'a [VectorPathCommand]) -> Self {
        Self {
            commands,
            fill: None,
            stroke: None,
            fill_rule: FillRule::NonZero,
            scale: 1.0,
        }
    }

    pub fn with_fill(self, fill: VectorFill) -> Self {
        Self {
            fill: Some(fill),
            ..self
        }
    }

    pub fn with_stroke(self, stroke: VectorStroke) -> Self {
        Self {
            stroke: Some(stroke),
            ..self
        }
    }

    pub fn with_fill_rule(self, fill_rule: FillRule) -> Self {
        Self { fill_rule, ..self }
    }

    pub fn with_scale(self, scale: f32) -> Self {
        Self { scale, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VectorTileLayout {
    pub width: u32,
    pub height: u32,
    /// The device pixel of the tile's top-left corner: path point `p` lands
    /// on tile pixel `p × scale − device_origin`.
    pub device_origin: [i32; 2],
    /// The scale the tile is drawn at: the quantized request, reduced when
    /// the tile would exceed [`MAX_VECTOR_TILE_DIMENSION`].
    pub scale: f32,
    /// The quantized requested scale in percent, as cache keys carry it.
    pub scale_percent: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RasterizedVector {
    pub layout: VectorTileLayout,
    /// `width × height` premultiplied RGBA8 pixels, row by row, no padding:
    /// ready for [`TextureAtlas::insert_vector`].
    pub pixels: Vec<u8>,
}

impl RasterizedVector {
    pub fn width(&self) -> u32 {
        self.layout.width
    }

    pub fn height(&self) -> u32 {
        self.layout.height
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let at = (y as usize * self.layout.width as usize + x as usize) * 4;
        [
            self.pixels[at],
            self.pixels[at + 1],
            self.pixels[at + 2],
            self.pixels[at + 3],
        ]
    }
}

/// Clamps a requested scale into `[MIN_VECTOR_SCALE, MAX_VECTOR_SCALE]` and
/// rounds it to whole percent, so nearby scales share one cached tile. A
/// scale that is not a number becomes 1.
pub fn quantize_vector_scale(scale: f32) -> f32 {
    f32::from(scale_percent(scale)) / 100.0
}

fn scale_percent(scale: f32) -> u16 {
    let scale = if scale.is_nan() { 1.0 } else { scale };
    (scale.clamp(MIN_VECTOR_SCALE, MAX_VECTOR_SCALE) * 100.0).round() as u16
}

/// Returns path-space paint bounds [min_x, min_y, max_x, max_y] from curve extremes widened by
/// stroke reach (miter limit for miter joins, sqrt(2) * half-width for square caps).
pub fn vector_paint_bounds(request: &VectorRasterRequest<'_>) -> Result<[f64; 4]> {
    validate_request(request)?;
    let bounds = bez_path(request.commands).bounding_box();
    let mut reach = 0.0f64;
    if let Some(stroke) = request.stroke.filter(|s| s.width > 0.0) {
        let half = f64::from(stroke.width) * 0.5;
        let join = match stroke.join {
            StrokeJoin::Miter => f64::from(stroke.miter_limit.max(1.0)),
            StrokeJoin::Round | StrokeJoin::Bevel => 1.0,
        };
        let cap = match stroke.cap {
            StrokeCap::Square => std::f64::consts::SQRT_2,
            StrokeCap::Butt | StrokeCap::Round => 1.0,
        };
        reach = half * join.max(cap);
    } else {
        ensure!(
            bounds.width() > 0.0 && bounds.height() > 0.0,
            "the vector path encloses no area to fill"
        );
    }
    Ok([
        bounds.x0 - reach,
        bounds.y0 - reach,
        bounds.x1 + reach,
        bounds.y1 + reach,
    ])
}

pub fn vector_tile_layout(request: &VectorRasterRequest<'_>) -> Result<VectorTileLayout> {
    let bounds = vector_paint_bounds(request)?;
    let scale_percent = scale_percent(request.scale);
    let mut scale = f64::from(scale_percent) / 100.0;
    let limit = f64::from(MAX_VECTOR_TILE_DIMENSION);
    let extent = (bounds[2] - bounds[0]).max(bounds[3] - bounds[1]) * scale;
    // Two pixels of slack for the outward rounding of both edges.
    if extent + 2.0 > limit {
        scale *= (limit - 2.0) / extent;
    }
    let device = bounds.map(|v| v * scale);
    ensure!(
        device.iter().all(|v| v.abs() <= MAX_DEVICE_COORDINATE),
        "the vector path lies too far from the origin to rasterise"
    );
    let (x0, y0) = (device[0].floor(), device[1].floor());
    let (x1, y1) = (device[2].ceil(), device[3].ceil());
    let width = ((x1 - x0) as u32).min(MAX_VECTOR_TILE_DIMENSION);
    let height = ((y1 - y0) as u32).min(MAX_VECTOR_TILE_DIMENSION);
    ensure!(
        width > 0 && height > 0,
        "the vector path covers no device pixels"
    );
    Ok(VectorTileLayout {
        width,
        height,
        device_origin: [x0 as i32, y0 as i32],
        scale: scale as f32,
        scale_percent,
    })
}

/// Rasterises a vector path with `vello_cpu`'s 8-bit sparse-strip pipeline
/// into the smallest device tile holding everything it paints.
pub fn rasterize_vector_path(request: &VectorRasterRequest<'_>) -> Result<RasterizedVector> {
    let layout = vector_tile_layout(request)?;
    let pixels = rasterize_with_layout(request, &layout);
    Ok(RasterizedVector { layout, pixels })
}

fn rasterize_with_layout(request: &VectorRasterRequest<'_>, layout: &VectorTileLayout) -> Vec<u8> {
    // The tile sizes are at most MAX_VECTOR_TILE_DIMENSION, inside u16.
    let (width, height) = (layout.width as u16, layout.height as u16);
    let path = bez_path(request.commands);
    let mut context = vello_cpu::RenderContext::new(width, height);
    context.set_transform(
        Affine::translate((
            -f64::from(layout.device_origin[0]),
            -f64::from(layout.device_origin[1]),
        )) * Affine::scale(f64::from(layout.scale)),
    );
    if let Some(fill) = request.fill {
        context.set_fill_rule(match request.fill_rule {
            FillRule::NonZero => Fill::NonZero,
            FillRule::EvenOdd => Fill::EvenOdd,
        });
        match fill {
            VectorFill::Solid(color) => context.set_paint(peniko_color(color)),
            VectorFill::LinearGradient {
                start,
                end,
                from,
                to,
            } => context.set_paint(
                Gradient::new_linear(point(start), point(end))
                    .with_stops([(0.0, peniko_color(from)), (1.0, peniko_color(to))]),
            ),
            VectorFill::RadialGradient {
                center,
                radius,
                from,
                to,
            } => context.set_paint(
                Gradient::new_radial(point(center), radius.max(1e-4))
                    .with_stops([(0.0, peniko_color(from)), (1.0, peniko_color(to))]),
            ),
        }
        context.fill_path(&path);
    }
    if let Some(stroke) = request.stroke.filter(|s| s.width > 0.0) {
        let mut style = Stroke::new(f64::from(stroke.width));
        let cap = match stroke.cap {
            StrokeCap::Butt => Cap::Butt,
            StrokeCap::Round => Cap::Round,
            StrokeCap::Square => Cap::Square,
        };
        style.start_cap = cap;
        style.end_cap = cap;
        style.join = match stroke.join {
            StrokeJoin::Miter => Join::Miter,
            StrokeJoin::Round => Join::Round,
            StrokeJoin::Bevel => Join::Bevel,
        };
        style.miter_limit = f64::from(stroke.miter_limit.max(1.0));
        context.set_stroke(style);
        context.set_paint(peniko_color(stroke.color));
        context.stroke_path(&path);
    }
    context.flush();
    let mut pixmap = vello_cpu::Pixmap::new(width, height);
    context.render(&mut pixmap, &mut vello_cpu::Resources::new());
    bytemuck::cast_slice::<_, u8>(pixmap.data()).to_vec()
}

fn validate_request(request: &VectorRasterRequest<'_>) -> Result<()> {
    let Some(first) = request.commands.first() else {
        bail!("the vector path has no commands");
    };
    ensure!(
        matches!(first, VectorPathCommand::MoveTo { .. }),
        "the vector path does not start with a move"
    );
    ensure!(
        request.commands.iter().all(|c| command_is_finite(*c)),
        "the vector path has a non-finite coordinate"
    );
    let stroked = match request.stroke {
        Some(stroke) => {
            ensure!(
                stroke.color.is_finite()
                    && stroke.width.is_finite()
                    && stroke.width >= 0.0
                    && stroke.miter_limit.is_finite()
                    && stroke.miter_limit >= 0.0,
                "the vector stroke has a non-finite or negative value"
            );
            stroke.width > 0.0
        }
        None => false,
    };
    if let Some(fill) = request.fill {
        let finite = match fill {
            VectorFill::Solid(color) => color.is_finite(),
            VectorFill::LinearGradient {
                start,
                end,
                from,
                to,
            } => {
                start.iter().chain(&end).all(|v| v.is_finite())
                    && from.is_finite()
                    && to.is_finite()
            }
            VectorFill::RadialGradient {
                center,
                radius,
                from,
                to,
            } => {
                center.iter().all(|v| v.is_finite())
                    && radius.is_finite()
                    && radius >= 0.0
                    && from.is_finite()
                    && to.is_finite()
            }
        };
        ensure!(finite, "the vector fill has a non-finite or negative value");
    }
    ensure!(
        request.fill.is_some() || stroked,
        "the vector path has neither a fill nor a visible stroke"
    );
    Ok(())
}

fn point(p: [f32; 2]) -> (f64, f64) {
    (f64::from(p[0]), f64::from(p[1]))
}

fn peniko_color(color: ColorRgba) -> Color {
    let [r, g, b, a] = color.to_rgba8();
    Color::from_rgba8(r, g, b, a)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VectorCacheStats {
    pub hits: u64,
    pub misses: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CachedVector {
    pub key: VectorCacheKey,
    pub region: AtlasRegion,
    pub layout: VectorTileLayout,
    pub hit: bool,
}

pub fn vector_cache_key(
    request: &VectorRasterRequest<'_>,
    layout: &VectorTileLayout,
) -> VectorCacheKey {
    compute_vector_cache_key(
        request.commands,
        request.fill,
        request.stroke,
        request.fill_rule,
        layout.width as u16,
        layout.height as u16,
        layout.scale_percent,
    )
}

pub fn rasterize_and_cache_vector(
    atlas: &mut TextureAtlas,
    request: &VectorRasterRequest<'_>,
    stats: &mut VectorCacheStats,
) -> Result<CachedVector> {
    let layout = vector_tile_layout(request)?;
    let key = vector_cache_key(request, &layout);
    if let Some(region) = atlas.get_vector(key) {
        stats.hits += 1;
        return Ok(CachedVector {
            key,
            region,
            layout,
            hit: true,
        });
    }
    let pixels = rasterize_with_layout(request, &layout);
    let region = atlas.insert_vector(key, layout.width, layout.height, &pixels)?;
    stats.misses += 1;
    Ok(CachedVector {
        key,
        region,
        layout,
        hit: false,
    })
}

/// The most tiles one scene `VectorPath` is drawn with at its full scale.
/// A path needing more, even within what shows of it, is drawn as one tile
/// at a smaller scale instead.
pub const MAX_VECTOR_TILES_PER_PATH: usize = 16;

/// A scene `VectorPath`'s tiles, each with the rectangle, in the node's local
/// units, it covers. A path that fits one tile at its scale is drawn with
/// [`cache_scene_vector`]'s single tile. A larger one, such as a hill or a
/// curtain spanning a large display, is drawn at its full scale with a grid
/// of tiles, keeping only those meeting `visible` (in local units, where
/// known), rather than as one tile stretched from a smaller scale, which
/// shows its pixels and blurs its edges.
#[allow(clippy::too_many_arguments)]
pub fn cache_scene_vector_tiles(
    atlas: &mut TextureAtlas,
    commands: &[VectorPathCommand],
    fill: Option<VectorFill>,
    stroke: Option<VectorStroke>,
    fill_rule: FillRule,
    scale_percent: u16,
    visible: Option<seeddesk_scene::RectF>,
    stats: &mut VectorCacheStats,
) -> Result<Vec<(CachedVector, seeddesk_scene::RectF)>> {
    let mut request = VectorRasterRequest::new(commands)
        .with_fill_rule(fill_rule)
        .with_scale(f32::from(scale_percent.max(1)) / 100.0);
    request.fill = fill;
    request.stroke = stroke;
    let bounds = vector_paint_bounds(&request)?;
    let quantized = self::scale_percent(request.scale);
    let scale = f64::from(quantized) / 100.0;
    let limit = f64::from(MAX_VECTOR_TILE_DIMENSION);
    let extent = (bounds[2] - bounds[0]).max(bounds[3] - bounds[1]) * scale;
    let single = |atlas: &mut TextureAtlas, stats: &mut VectorCacheStats| {
        cache_scene_vector(
            atlas,
            commands,
            fill,
            stroke,
            fill_rule,
            scale_percent,
            stats,
        )
        .map(|tile| vec![tile])
    };
    if extent + 2.0 <= limit {
        return single(atlas, stats);
    }
    let device = bounds.map(|v| v * scale);
    ensure!(
        device.iter().all(|v| v.abs() <= MAX_DEVICE_COORDINATE),
        "the vector path lies too far from the origin to rasterise"
    );
    let mut area = [
        device[0].floor(),
        device[1].floor(),
        device[2].ceil(),
        device[3].ceil(),
    ];
    if let Some(visible) = visible {
        // One pixel more each way, for the edges' smoothing.
        let shown = [
            (f64::from(visible.x) * scale).floor() - 1.0,
            (f64::from(visible.y) * scale).floor() - 1.0,
            (f64::from(visible.right()) * scale).ceil() + 1.0,
            (f64::from(visible.bottom()) * scale).ceil() + 1.0,
        ];
        area = [
            area[0].max(shown[0]),
            area[1].max(shown[1]),
            area[2].min(shown[2]),
            area[3].min(shown[3]),
        ];
        if area[2] <= area[0] || area[3] <= area[1] {
            return Ok(Vec::new());
        }
    }
    let columns = ((area[2] - area[0]) / limit).ceil() as usize;
    let rows = ((area[3] - area[1]) / limit).ceil() as usize;
    if columns.saturating_mul(rows) > MAX_VECTOR_TILES_PER_PATH {
        return single(atlas, stats);
    }
    let mut tiles = Vec::with_capacity(columns * rows);
    for row in 0..rows {
        for column in 0..columns {
            let x0 = area[0] + column as f64 * limit;
            let y0 = area[1] + row as f64 * limit;
            let layout = VectorTileLayout {
                width: (area[2] - x0).min(limit) as u32,
                height: (area[3] - y0).min(limit) as u32,
                device_origin: [x0 as i32, y0 as i32],
                scale: scale as f32,
                scale_percent: quantized,
            };
            // Tiles of one path may share a size: their place tells them apart.
            let mut key = vector_cache_key(&request, &layout);
            for word in layout.device_origin {
                key.path_hash =
                    (key.path_hash ^ u64::from(word as u32)).wrapping_mul(0x0000_0100_0000_01b3);
            }
            let (region, hit) = match atlas.get_vector(key) {
                Some(region) => {
                    stats.hits += 1;
                    (region, true)
                }
                None => {
                    let pixels = rasterize_with_layout(&request, &layout);
                    let region = atlas.insert_vector(key, layout.width, layout.height, &pixels)?;
                    stats.misses += 1;
                    (region, false)
                }
            };
            let local = seeddesk_scene::RectF::new(
                (x0 / scale) as f32,
                (y0 / scale) as f32,
                (f64::from(layout.width) / scale) as f32,
                (f64::from(layout.height) / scale) as f32,
            );
            tiles.push((
                CachedVector {
                    key,
                    region,
                    layout,
                    hit,
                },
                local,
            ));
        }
    }
    Ok(tiles)
}

/// A scene `VectorPath`'s tile through [`rasterize_and_cache_vector`]: the
/// cached tile and the rectangle, in the node's local units, it covers.
/// Every tier draws a vector node this way, so fill rules, gradients and
/// strokes come out identical and each path is rasterised once.
#[allow(clippy::too_many_arguments)]
pub fn cache_scene_vector(
    atlas: &mut TextureAtlas,
    commands: &[VectorPathCommand],
    fill: Option<VectorFill>,
    stroke: Option<VectorStroke>,
    fill_rule: FillRule,
    scale_percent: u16,
    stats: &mut VectorCacheStats,
) -> Result<(CachedVector, seeddesk_scene::RectF)> {
    let mut request = VectorRasterRequest::new(commands)
        .with_fill_rule(fill_rule)
        .with_scale(f32::from(scale_percent.max(1)) / 100.0);
    request.fill = fill;
    request.stroke = stroke;
    let cached = rasterize_and_cache_vector(atlas, &request, stats)?;
    let layout = cached.layout;
    let scale = layout.scale.max(1e-6);
    let local = seeddesk_scene::RectF::new(
        layout.device_origin[0] as f32 / scale,
        layout.device_origin[1] as f32 / scale,
        layout.width as f32 / scale,
        layout.height as f32 / scale,
    );
    Ok((cached, local))
}
