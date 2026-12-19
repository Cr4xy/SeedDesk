//! Bounded 2D COLR compositor driven by skrifa::ColorPainter (coverage clips, solid/gradient fills,
//! COLRv1 groups).
//! Operates on a single bounded premultiplied RGBA image with no cross-glyph state; painters cache
//! the result like a mask.
use super::FontFace;
use skrifa::color::{Brush, ColorPainter, ColorStop, CompositeMode, Extend, Transform};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::types::BoundingBox;
use skrifa::{GlyphId, MetadataProvider};

/// The most pixels one colour glyph may hold. Each open group keeps a
/// floating-point copy of the image, so this bounds a glyph's working memory
/// to a few megabytes however large the text is drawn.
pub const MAX_COLOR_PIXELS: usize = 360 * 360;
/// How deeply a glyph may nest its groups before the rest is drawn flat.
const MAX_LAYERS: usize = 16;
/// How far a flattened curve may stray from the true one, in pixels.
const FLATNESS: f32 = 0.2;

/// One colour glyph, positioned like a mask: `left`/`top` place it relative
/// to the pen and the baseline.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColorImage {
    /// Premultiplied RGBA, `width * height * 4` bytes, top row first.
    pub rgba: Vec<u8>,
    pub width: i32,
    pub height: i32,
    pub left: i32,
    pub top: i32,
}

pub fn has_color(font: &FontFace<'_>, glyph: u16) -> bool {
    font.face
        .color_glyphs()
        .get(GlyphId::new(u32::from(glyph)))
        .is_some()
}

/// Paint `glyph` at `size` device pixels per em. `None` for a glyph without
/// colour layers, a malformed paint graph, or one too large to hold.
pub fn rasterize_color(font: &FontFace<'_>, glyph: u16, size: f32) -> Option<ColorImage> {
    if !size.is_finite() || size <= 0.0 || size > super::raster::MAX_RASTER_SIZE {
        return None;
    }
    let f = &font.face;
    let color = f.color_glyphs().get(GlyphId::new(u32::from(glyph)))?;
    let scale = size / f32::from(font.units_per_em());
    let (left, top, right, bottom) = device_box(font, &color, scale)?;
    let (width, height) = (right - left, bottom - top);
    if width > 2048.0 || height > 2048.0 {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    if w.checked_mul(h)? > MAX_COLOR_PIXELS {
        return None;
    }
    let palettes = f.color_palettes();
    let palette = palettes.get(0);
    let mut painter = Painter {
        font,
        palette: palette.as_ref().map_or(&[], |p| p.colors()),
        device: Transform {
            xx: scale,
            yx: 0.0,
            xy: 0.0,
            yy: -scale,
            dx: -left,
            dy: -top,
        },
        transforms: vec![Transform::IDENTITY],
        clips: vec![Clip::whole(w, h)],
        layers: vec![Layer::new(w * h, CompositeMode::SrcOver)],
        width: w,
        height: h,
        overflow: 0,
    };
    color.paint(LocationRef::default(), &mut painter).ok()?;
    while painter.layers.len() > 1 {
        painter.pop_layer();
    }
    let image = painter.layers.pop()?.pixels;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(w * h * 4).ok()?;
    for pixel in image {
        rgba.extend(pixel.map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8));
    }
    Some(ColorImage {
        rgba,
        width: w as i32,
        height: h as i32,
        left: left as i32,
        top: top as i32,
    })
}

/// Whole-pixel (left, top, right, bottom) box relative to pen/baseline; None if no colour layers.
/// Shared by measurement and painting so a colour glyph's ink box matches where it is drawn.
pub(super) fn color_box(
    font: &FontFace<'_>,
    glyph: u16,
    size: f32,
) -> Option<(f32, f32, f32, f32)> {
    let color = font
        .face
        .color_glyphs()
        .get(GlyphId::new(u32::from(glyph)))?;
    device_box(font, &color, size / f32::from(font.units_per_em()))
}

fn device_box(
    font: &FontFace<'_>,
    color: &skrifa::color::ColorGlyph<'_>,
    scale: f32,
) -> Option<(f32, f32, f32, f32)> {
    // The clip box when the font gives one; otherwise the union of what the
    // layers would paint, found by walking the graph once without drawing.
    let bounds = match color.bounding_box(LocationRef::default(), Size::unscaled()) {
        Some(bounds) => bounds,
        None => {
            let mut walk = Extent {
                font,
                transforms: vec![Transform::IDENTITY],
                bounds: None,
            };
            color.paint(LocationRef::default(), &mut walk).ok()?;
            walk.bounds?
        }
    };
    let left = (bounds.x_min * scale).floor();
    let top = (-bounds.y_max * scale).floor();
    let right = (bounds.x_max * scale).ceil();
    let bottom = (-bounds.y_min * scale).ceil();
    ([left, top, right, bottom].iter().all(|v| v.is_finite()) && right > left && bottom > top)
        .then_some((left, top, right, bottom))
}

/// `a` after `b`: what a point goes through when `b` is applied first.
fn concat(a: &Transform, b: &Transform) -> Transform {
    Transform {
        xx: a.xx * b.xx + a.xy * b.yx,
        yx: a.yx * b.xx + a.yy * b.yx,
        xy: a.xx * b.xy + a.xy * b.yy,
        yy: a.yx * b.xy + a.yy * b.yy,
        dx: a.xx * b.dx + a.xy * b.dy + a.dx,
        dy: a.yx * b.dx + a.yy * b.dy + a.dy,
    }
}

fn apply(t: &Transform, x: f32, y: f32) -> (f32, f32) {
    (t.xx * x + t.xy * y + t.dx, t.yx * x + t.yy * y + t.dy)
}

fn invert(t: &Transform) -> Option<Transform> {
    let determinant = t.xx * t.yy - t.xy * t.yx;
    if !determinant.is_finite() || determinant.abs() < f32::EPSILON {
        return None;
    }
    let r = 1.0 / determinant;
    Some(Transform {
        xx: t.yy * r,
        yx: -t.yx * r,
        xy: -t.xy * r,
        yy: t.xx * r,
        dx: (t.xy * t.dy - t.yy * t.dx) * r,
        dy: (t.yx * t.dx - t.xx * t.dy) * r,
    })
}

/// Walks a paint graph only to learn the font-unit box its clips cover.
struct Extent<'a, 'f> {
    font: &'a FontFace<'f>,
    transforms: Vec<Transform>,
    bounds: Option<BoundingBox<f32>>,
}

impl Extent<'_, '_> {
    fn include(&mut self, x: f32, y: f32) {
        let current = self
            .transforms
            .last()
            .copied()
            .unwrap_or(Transform::IDENTITY);
        let (x, y) = apply(&current, x, y);
        let b = self.bounds.get_or_insert(BoundingBox {
            x_min: x,
            y_min: y,
            x_max: x,
            y_max: y,
        });
        b.x_min = b.x_min.min(x);
        b.y_min = b.y_min.min(y);
        b.x_max = b.x_max.max(x);
        b.y_max = b.y_max.max(y);
    }
}

impl ColorPainter for Extent<'_, '_> {
    fn push_transform(&mut self, transform: Transform) {
        let current = self
            .transforms
            .last()
            .copied()
            .unwrap_or(Transform::IDENTITY);
        self.transforms.push(concat(&current, &transform));
    }
    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }
    fn push_clip_glyph(&mut self, glyph_id: GlyphId) {
        let metrics = self
            .font
            .face
            .glyph_metrics(Size::unscaled(), LocationRef::default());
        if let Some(b) = metrics.bounds(glyph_id) {
            for (x, y) in [
                (b.x_min, b.y_min),
                (b.x_max, b.y_min),
                (b.x_min, b.y_max),
                (b.x_max, b.y_max),
            ] {
                self.include(x, y);
            }
        }
    }
    fn push_clip_box(&mut self, _clip_box: BoundingBox<f32>) {}
    fn pop_clip(&mut self) {}
    fn fill(&mut self, _brush: Brush<'_>) {}
    fn push_layer(&mut self, _composite_mode: CompositeMode) {}
}

/// Coverage one clip leaves open, with the box outside which it is closed.
#[derive(Clone)]
struct Clip {
    coverage: Vec<f32>,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl Clip {
    fn whole(width: usize, height: usize) -> Self {
        Self {
            coverage: vec![1.0; width * height],
            x0: 0,
            y0: 0,
            x1: width,
            y1: height,
        }
    }
}

struct Layer {
    pixels: Vec<[f32; 4]>,
    mode: CompositeMode,
}

impl Layer {
    fn new(count: usize, mode: CompositeMode) -> Self {
        Self {
            pixels: vec![[0.0; 4]; count],
            mode,
        }
    }
}

struct Painter<'a, 'f> {
    font: &'a FontFace<'f>,
    palette: &'a [skrifa::color::Color],
    /// Font units to image pixels, y down.
    device: Transform,
    transforms: Vec<Transform>,
    clips: Vec<Clip>,
    layers: Vec<Layer>,
    width: usize,
    height: usize,
    /// Groups opened past [`MAX_LAYERS`], drawn into their parent instead.
    overflow: usize,
}

impl Painter<'_, '_> {
    fn current(&self) -> Transform {
        concat(
            &self.device,
            self.transforms.last().unwrap_or(&Transform::IDENTITY),
        )
    }

    fn color(&self, palette_index: u16, alpha: f32) -> [f32; 4] {
        // 0xFFFF is the text's own colour; an emoji face does not use it, so
        // it is drawn as opaque black like an uncoloured outline.
        let (r, g, b, a) = self
            .palette
            .get(usize::from(palette_index))
            .map_or((0, 0, 0, 255), |c| (c.red, c.green, c.blue, c.alpha));
        let a = f32::from(a) / 255.0 * alpha.clamp(0.0, 1.0);
        [
            f32::from(r) / 255.0 * a,
            f32::from(g) / 255.0 * a,
            f32::from(b) / 255.0 * a,
            a,
        ]
    }

    /// Coverage of a closed path given in font units, intersected with the
    /// clip currently open.
    fn clip_path(&mut self, draw: impl FnOnce(&mut Coverage)) {
        let parent = self
            .clips
            .last()
            .cloned()
            .unwrap_or_else(|| Clip::whole(0, 0));
        let mut coverage = Coverage::new(self.width, self.height, self.current());
        draw(&mut coverage);
        let (mut x0, mut y0, mut x1, mut y1) = coverage.extent();
        x0 = x0.max(parent.x0);
        y0 = y0.max(parent.y0);
        x1 = x1.min(parent.x1);
        y1 = y1.min(parent.y1);
        let mut clip = Clip {
            coverage: vec![0.0; self.width * self.height],
            x0,
            y0,
            x1: x1.max(x0),
            y1: y1.max(y0),
        };
        coverage.resolve(|x, y, value| {
            if x >= clip.x0 && x < clip.x1 && y >= clip.y0 && y < clip.y1 {
                let at = y * self.width + x;
                clip.coverage[at] = value * parent.coverage[at];
            }
        });
        self.clips.push(clip);
    }

    fn paint(&mut self, shade: impl Fn(f32, f32) -> [f32; 4]) {
        let Some(clip) = self.clips.last() else {
            return;
        };
        let Some(inverse) = invert(&self.current()) else {
            return;
        };
        let Some(layer) = self.layers.last_mut() else {
            return;
        };
        for y in clip.y0..clip.y1 {
            for x in clip.x0..clip.x1 {
                let at = y * self.width + x;
                let cover = clip.coverage[at];
                if cover <= 0.0 {
                    continue;
                }
                let (u, v) = apply(&inverse, x as f32 + 0.5, y as f32 + 0.5);
                let source = shade(u, v).map(|c| c * cover);
                let under = &mut layer.pixels[at];
                let keep = 1.0 - source[3];
                for channel in 0..4 {
                    under[channel] = source[channel] + under[channel] * keep;
                }
            }
        }
    }
}

impl ColorPainter for Painter<'_, '_> {
    fn push_transform(&mut self, transform: Transform) {
        let current = self
            .transforms
            .last()
            .copied()
            .unwrap_or(Transform::IDENTITY);
        self.transforms.push(concat(&current, &transform));
    }

    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }

    fn push_clip_glyph(&mut self, glyph_id: GlyphId) {
        let outline = self.font.face.outline_glyphs().get(glyph_id);
        self.clip_path(|coverage| {
            if let Some(outline) = outline {
                let _ = outline.draw(
                    DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                    coverage,
                );
                coverage.close();
            }
        });
    }

    fn push_clip_box(&mut self, b: BoundingBox<f32>) {
        self.clip_path(|coverage| {
            coverage.move_to(b.x_min, b.y_min);
            coverage.line_to(b.x_max, b.y_min);
            coverage.line_to(b.x_max, b.y_max);
            coverage.line_to(b.x_min, b.y_max);
            coverage.close();
        });
    }

    fn pop_clip(&mut self) {
        if self.clips.len() > 1 {
            self.clips.pop();
        }
    }

    fn fill(&mut self, brush: Brush<'_>) {
        match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => {
                let color = self.color(palette_index, alpha);
                self.paint(|_, _| color);
            }
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => {
                let line = ColorLine::new(self, color_stops, extend);
                let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
                let length = dx * dx + dy * dy;
                if length <= f32::EPSILON {
                    return;
                }
                self.paint(|x, y| line.at(((x - p0.x) * dx + (y - p0.y) * dy) / length));
            }
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                let line = ColorLine::new(self, color_stops, extend);
                let (cdx, cdy, dr) = (c1.x - c0.x, c1.y - c0.y, r1 - r0);
                let a = cdx * cdx + cdy * cdy - dr * dr;
                self.paint(|x, y| {
                    let (px, py) = (x - c0.x, y - c0.y);
                    let b = px * cdx + py * cdy + r0 * dr;
                    let c = px * px + py * py - r0 * r0;
                    // The largest t whose circle passes through the point
                    // with a radius that is not negative.
                    let radius = |t: f32| r0 + t * dr;
                    let t = if a.abs() < 1e-6 {
                        if b.abs() < 1e-6 {
                            return [0.0; 4];
                        }
                        let t = c / (2.0 * b);
                        if radius(t) < 0.0 {
                            return [0.0; 4];
                        }
                        t
                    } else {
                        let discriminant = b * b - a * c;
                        if discriminant < 0.0 {
                            return [0.0; 4];
                        }
                        let root = discriminant.sqrt();
                        let (high, low) = ((b + root) / a, (b - root) / a);
                        let (first, second) = if high > low { (high, low) } else { (low, high) };
                        if radius(first) >= 0.0 {
                            first
                        } else if radius(second) >= 0.0 {
                            second
                        } else {
                            return [0.0; 4];
                        }
                    };
                    line.at(t)
                });
            }
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => {
                let line = ColorLine::new(self, color_stops, extend);
                let sector = end_angle - start_angle;
                if sector.abs() <= f32::EPSILON {
                    return;
                }
                self.paint(|x, y| {
                    // skrifa states the angles clockwise; on the font's
                    // y-up grid that is the counter-clockwise angle negated.
                    let angle = (360.0 - (y - c0.y).atan2(x - c0.x).to_degrees()).rem_euclid(360.0);
                    line.at((angle - start_angle) / sector)
                });
            }
        }
    }

    fn push_layer(&mut self, composite_mode: CompositeMode) {
        if self.layers.len() >= MAX_LAYERS {
            self.overflow += 1;
            return;
        }
        self.layers
            .push(Layer::new(self.width * self.height, composite_mode));
    }

    fn pop_layer(&mut self) {
        if self.overflow > 0 {
            self.overflow -= 1;
            return;
        }
        if self.layers.len() < 2 {
            return;
        }
        let Some(top) = self.layers.pop() else {
            return;
        };
        let Some(under) = self.layers.last_mut() else {
            return;
        };
        for (destination, source) in under.pixels.iter_mut().zip(&top.pixels) {
            *destination = composite(top.mode, *source, *destination);
        }
    }
}

/// A gradient's stops, resolved to premultiplied colours once per fill.
struct ColorLine {
    stops: Vec<(f32, [f32; 4])>,
    extend: Extend,
}

impl ColorLine {
    fn new(painter: &Painter<'_, '_>, stops: &[ColorStop], extend: Extend) -> Self {
        let mut stops: Vec<_> = stops
            .iter()
            .map(|s| (s.offset, painter.color(s.palette_index, s.alpha)))
            .collect();
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self { stops, extend }
    }

    fn at(&self, t: f32) -> [f32; 4] {
        let (Some(first), Some(last)) = (self.stops.first(), self.stops.last()) else {
            return [0.0; 4];
        };
        if !t.is_finite() {
            return [0.0; 4];
        }
        let t = match self.extend {
            Extend::Repeat => t - t.floor(),
            Extend::Reflect => {
                let period = t.rem_euclid(2.0);
                if period > 1.0 {
                    2.0 - period
                } else {
                    period
                }
            }
            _ => t,
        };
        if t <= first.0 {
            return first.1;
        }
        if t >= last.0 {
            return last.1;
        }
        for pair in self.stops.windows(2) {
            let ((a, from), (b, to)) = (pair[0], pair[1]);
            if t <= b {
                let share = if b - a <= f32::EPSILON {
                    1.0
                } else {
                    (t - a) / (b - a)
                };
                return std::array::from_fn(|c| from[c] + (to[c] - from[c]) * share);
            }
        }
        last.1
    }
}

/// `source` composited onto `backdrop`, both premultiplied, as the W3C
/// compositing and blending specification defines each mode.
fn composite(mode: CompositeMode, s: [f32; 4], d: [f32; 4]) -> [f32; 4] {
    let (sa, da) = (s[3], d[3]);
    let porter_duff =
        |fs: f32, fd: f32| -> [f32; 4] { std::array::from_fn(|c| s[c] * fs + d[c] * fd) };
    match mode {
        CompositeMode::Clear => [0.0; 4],
        CompositeMode::Src => s,
        CompositeMode::Dest => d,
        CompositeMode::DestOver => porter_duff(1.0 - da, 1.0),
        CompositeMode::SrcIn => porter_duff(da, 0.0),
        CompositeMode::DestIn => porter_duff(0.0, sa),
        CompositeMode::SrcOut => porter_duff(1.0 - da, 0.0),
        CompositeMode::DestOut => porter_duff(0.0, 1.0 - sa),
        CompositeMode::SrcAtop => porter_duff(da, 1.0 - sa),
        CompositeMode::DestAtop => porter_duff(1.0 - da, sa),
        CompositeMode::Xor => porter_duff(1.0 - da, 1.0 - sa),
        CompositeMode::Plus => std::array::from_fn(|c| (s[c] + d[c]).min(1.0)),
        CompositeMode::HslHue
        | CompositeMode::HslSaturation
        | CompositeMode::HslColor
        | CompositeMode::HslLuminosity => {
            let unpremultiplied = |p: [f32; 4]| -> [f32; 3] {
                if p[3] <= 0.0 {
                    [0.0; 3]
                } else {
                    [p[0] / p[3], p[1] / p[3], p[2] / p[3]]
                }
            };
            let (cs, cb) = (unpremultiplied(s), unpremultiplied(d));
            let mixed = match mode {
                CompositeMode::HslHue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
                CompositeMode::HslSaturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
                CompositeMode::HslColor => set_lum(cs, lum(cb)),
                _ => set_lum(cb, lum(cs)),
            };
            blended(s, d, |c, _, _| mixed[c])
        }
        CompositeMode::Screen => blended(s, d, |_, cs, cb| cs + cb - cs * cb),
        CompositeMode::Overlay => blended(s, d, |_, cs, cb| hard_light(cb, cs)),
        CompositeMode::Darken => blended(s, d, |_, cs, cb| cs.min(cb)),
        CompositeMode::Lighten => blended(s, d, |_, cs, cb| cs.max(cb)),
        CompositeMode::ColorDodge => blended(s, d, |_, cs, cb| {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }),
        CompositeMode::ColorBurn => blended(s, d, |_, cs, cb| {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }),
        CompositeMode::HardLight => blended(s, d, |_, cs, cb| hard_light(cs, cb)),
        CompositeMode::SoftLight => blended(s, d, |_, cs, cb| {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let dark = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (dark - cb)
            }
        }),
        CompositeMode::Difference => blended(s, d, |_, cs, cb| (cs - cb).abs()),
        CompositeMode::Exclusion => blended(s, d, |_, cs, cb| cs + cb - 2.0 * cs * cb),
        CompositeMode::Multiply => blended(s, d, |_, cs, cb| cs * cb),
        _ => porter_duff(1.0, 1.0 - sa),
    }
}

fn hard_light(cs: f32, cb: f32) -> f32 {
    if cs <= 0.5 {
        cb * 2.0 * cs
    } else {
        let s = 2.0 * cs - 1.0;
        cb + s - cb * s
    }
}

/// A blend mode applied where both are present, source-over elsewhere.
fn blended(s: [f32; 4], d: [f32; 4], mix: impl Fn(usize, f32, f32) -> f32) -> [f32; 4] {
    let (sa, da) = (s[3], d[3]);
    let mut out = [0.0; 4];
    for c in 0..3 {
        let cs = if sa > 0.0 { s[c] / sa } else { 0.0 };
        let cb = if da > 0.0 { d[c] / da } else { 0.0 };
        out[c] = s[c] * (1.0 - da) + d[c] * (1.0 - sa) + sa * da * mix(c, cs, cb).clamp(0.0, 1.0);
    }
    out[3] = sa + da - sa * da;
    out
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    let c = c.map(|v| v + d);
    let l = lum(c);
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    c.map(|v| {
        let mut v = v;
        if n < 0.0 && l - n > f32::EPSILON {
            v = l + (v - l) * l / (l - n);
        }
        if x > 1.0 && x - l > f32::EPSILON {
            v = l + (v - l) * (1.0 - l) / (x - l);
        }
        v
    })
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if x - n <= f32::EPSILON {
        return [0.0; 3];
    }
    c.map(|v| (v - n) * s / (x - n))
}

/// A nonzero-winding coverage accumulator for one closed path, clipped to the
/// image row by row so outlines reaching past it never touch other rows.
struct Coverage {
    width: usize,
    height: usize,
    /// Signed area deltas, `width + 2` per row.
    area: Vec<f32>,
    transform: Transform,
    start: (f32, f32),
    current: (f32, f32),
    extent: (f32, f32, f32, f32),
}

impl Coverage {
    fn new(width: usize, height: usize, transform: Transform) -> Self {
        Self {
            width,
            height,
            area: vec![0.0; (width + 2) * height],
            transform,
            start: (0.0, 0.0),
            current: (0.0, 0.0),
            extent: (f32::MAX, f32::MAX, f32::MIN, f32::MIN),
        }
    }

    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        apply(&self.transform, x, y)
    }

    fn extent(&self) -> (usize, usize, usize, usize) {
        let (x0, y0, x1, y1) = self.extent;
        if x0 > x1 {
            return (0, 0, 0, 0);
        }
        let clamp = |v: f32, max: usize| v.clamp(0.0, max as f32) as usize;
        (
            clamp(x0.floor(), self.width),
            clamp(y0.floor(), self.height),
            clamp(x1.ceil() + 1.0, self.width),
            clamp(y1.ceil() + 1.0, self.height),
        )
    }

    fn segment(&mut self, from: (f32, f32), to: (f32, f32)) {
        for (x, y) in [from, to] {
            self.extent.0 = self.extent.0.min(x);
            self.extent.1 = self.extent.1.min(y);
            self.extent.2 = self.extent.2.max(x);
            self.extent.3 = self.extent.3.max(y);
        }
        let ((x0, y0), (x1, y1)) = (from, to);
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) || y0 == y1 {
            return;
        }
        let (direction, (x0, y0), (x1, y1)) = if y0 < y1 {
            (1.0, (x0, y0), (x1, y1))
        } else {
            (-1.0, (x1, y1), (x0, y0))
        };
        let slope = (x1 - x0) / (y1 - y0);
        let top = y0.max(0.0);
        let bottom = y1.min(self.height as f32);
        if top >= bottom {
            return;
        }
        let stride = self.width + 2;
        let limit = self.width as f32;
        let mut row = top.floor() as usize;
        let mut x = x0 + (top - y0) * slope;
        while (row as f32) < bottom && row < self.height {
            let row_bottom = ((row + 1) as f32).min(bottom);
            let row_top = (row as f32).max(top);
            let dy = row_bottom - row_top;
            let next = x + slope * dy;
            let d = dy * direction;
            let (a, b) = if x < next { (x, next) } else { (next, x) };
            let (a, b) = (a.clamp(0.0, limit), b.clamp(0.0, limit));
            let line = row * stride;
            let a_floor = a.floor();
            let ai = a_floor as usize;
            let bi = b.ceil() as usize;
            if bi <= ai + 1 {
                let middle = 0.5 * (a + b) - a_floor;
                self.area[line + ai] += d - d * middle;
                self.area[line + ai + 1] += d * middle;
            } else {
                let s = 1.0 / (b - a);
                let a_fraction = a - a_floor;
                let first = 0.5 * s * (1.0 - a_fraction) * (1.0 - a_fraction);
                let b_fraction = b - b.ceil() + 1.0;
                let last = 0.5 * s * b_fraction * b_fraction;
                self.area[line + ai] += d * first;
                if bi == ai + 2 {
                    self.area[line + ai + 1] += d * (1.0 - first - last);
                } else {
                    let second = s * (1.5 - a_fraction);
                    self.area[line + ai + 1] += d * (second - first);
                    for xi in ai + 2..bi - 1 {
                        self.area[line + xi] += d * s;
                    }
                    let before_last = second + (bi - ai - 3) as f32 * s;
                    self.area[line + bi - 1] += d * (1.0 - before_last - last);
                }
                self.area[line + bi] += d * last;
            }
            x = next;
            row += 1;
        }
    }

    fn flattened(&mut self, steps: usize, at: impl Fn(f32) -> (f32, f32)) {
        let mut previous = self.current;
        for step in 1..=steps {
            let point = at(step as f32 / steps as f32);
            self.segment(previous, point);
            previous = point;
        }
        self.current = previous;
    }

    fn resolve(&self, mut visit: impl FnMut(usize, usize, f32)) {
        let stride = self.width + 2;
        for y in 0..self.height {
            let mut sum = 0.0;
            for x in 0..self.width {
                sum += self.area[y * stride + x];
                let value = sum.abs().min(1.0);
                if value > 0.0 {
                    visit(x, y, value);
                }
            }
        }
    }
}

fn steps(deviation: f32) -> usize {
    ((deviation / FLATNESS).sqrt().ceil() as usize).clamp(1, 64)
}

fn distance((x0, y0): (f32, f32), (x1, y1): (f32, f32)) -> f32 {
    ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt()
}

impl OutlinePen for Coverage {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.start = self.point(x, y);
        self.current = self.start;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        self.segment(self.current, p);
        self.current = p;
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (p0, c, p1) = (self.current, self.point(cx, cy), self.point(x, y));
        let bend = distance(p0, c) + distance(c, p1) - distance(p0, p1);
        self.flattened(steps(bend), |t| {
            let u = 1.0 - t;
            (
                u * u * p0.0 + 2.0 * u * t * c.0 + t * t * p1.0,
                u * u * p0.1 + 2.0 * u * t * c.1 + t * t * p1.1,
            )
        });
    }

    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        let (p0, c1, c2, p1) = (
            self.current,
            self.point(c1x, c1y),
            self.point(c2x, c2y),
            self.point(x, y),
        );
        let bend = distance(p0, c1) + distance(c1, c2) + distance(c2, p1) - distance(p0, p1);
        self.flattened(steps(bend), |t| {
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            (
                a * p0.0 + b * c1.0 + c * c2.0 + d * p1.0,
                a * p0.1 + b * c1.1 + c * c2.1 + d * p1.1,
            )
        });
    }

    fn close(&mut self) {
        if self.current != self.start {
            self.segment(self.current, self.start);
        }
        self.current = self.start;
    }
}

#[cfg(test)]
#[path = "color_tests.rs"]
mod tests;
