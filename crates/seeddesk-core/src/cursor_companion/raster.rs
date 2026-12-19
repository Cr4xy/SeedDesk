//! The small rasterizer the companion is drawn with.
//!
//! Shapes are polygons and round-capped strokes in device pixels, covered by
//! their signed distance: a pixel half a pixel inside an edge is wholly
//! covered, one half a pixel outside not at all. An outline is the same
//! distance measured a little further out, so a shape and its outline come
//! from one pass and stay concentric at every scale. Pixel sprites — the
//! eyes, mouths and the little marks around the creature — are stamped on
//! whole device pixels afterwards, so they are never smeared by a turn or a
//! fractional scale.

use crate::desktop_protocol::CursorSpan;

/// A colour, straight (not premultiplied) red, green, blue and alpha.
pub(crate) type Rgba = [u8; 4];

/// A point in device pixels.
pub(crate) type Pt = [f64; 2];

/// Row of identical premultiplied pixels from the drawing's origin, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceRun {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub rgba: [u8; 4],
}

impl DeviceRun {
    /// This run as a cursor span, with the drawing's origin `origin` device
    /// pixels from the hotspot on a display rendering at `scale_percent`.
    #[must_use]
    pub fn span(&self, origin: [i32; 2], scale_percent: u32) -> CursorSpan {
        let units =
            |device: i32| crate::desktop_protocol::device_pixel_scene_units(device, scale_percent);
        let left = origin[0] + self.x;
        let top = origin[1] + self.y;
        CursorSpan {
            dx: units(left),
            dy: units(top),
            width: units(left + self.width) - units(left),
            height: units(top + 1) - units(top),
            rgba: self.rgba,
        }
    }
}

/// A premultiplied picture on device pixels; `left` and `top` are where its
/// first pixel lies from the drawing's origin.
pub(crate) struct Canvas {
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    pixels: Vec<[f32; 4]>,
}

/// How much of a pixel at signed distance `distance` (negative inside) a
/// shape covers.
fn coverage(distance: f64) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0) as f32
}

fn premultiplied(colour: Rgba, coverage: f32) -> [f32; 4] {
    let alpha = f32::from(colour[3]) / 255.0 * coverage;
    [
        f32::from(colour[0]) / 255.0 * alpha,
        f32::from(colour[1]) / 255.0 * alpha,
        f32::from(colour[2]) / 255.0 * alpha,
        alpha,
    ]
}

fn over(source: [f32; 4], under: [f32; 4]) -> [f32; 4] {
    let keep = 1.0 - source[3];
    std::array::from_fn(|channel| source[channel] + under[channel] * keep)
}

fn segment_distance(point: Pt, a: Pt, b: Pt) -> f64 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ap = [point[0] - a[0], point[1] - a[1]];
    let length = ab[0] * ab[0] + ab[1] * ab[1];
    let t = if length > 0.0 {
        ((ap[0] * ab[0] + ap[1] * ab[1]) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = ap[0] - ab[0] * t;
    let dy = ap[1] - ab[1] * t;
    (dx * dx + dy * dy).sqrt()
}

/// The signed distance from `point` to the polygon `points`, negative
/// inside.
fn polygon_distance(point: Pt, points: &[Pt]) -> f64 {
    let mut inside = false;
    let mut nearest = f64::MAX;
    let count = points.len();
    for index in 0..count {
        let a = points[index];
        let b = points[(index + 1) % count];
        nearest = nearest.min(segment_distance(point, a, b));
        if (a[1] > point[1]) != (b[1] > point[1]) {
            let x = a[0] + (point[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
            if point[0] < x {
                inside = !inside;
            }
        }
    }
    if inside {
        -nearest
    } else {
        nearest
    }
}

fn polyline_distance(point: Pt, points: &[Pt], half_width: f64) -> f64 {
    let nearest = if points.len() == 1 {
        segment_distance(point, points[0], points[0])
    } else {
        points
            .windows(2)
            .map(|pair| segment_distance(point, pair[0], pair[1]))
            .fold(f64::MAX, f64::min)
    };
    nearest - half_width
}

/// A shape in device pixels.
pub(crate) enum Shape {
    Polygon(Vec<Pt>),
    /// A polyline with round caps, this wide.
    Stroke(Vec<Pt>, f64),
}

impl Shape {
    fn distance(&self, point: Pt) -> f64 {
        match self {
            Self::Polygon(points) => polygon_distance(point, points),
            Self::Stroke(points, width) => polyline_distance(point, points, width / 2.0),
        }
    }

    fn points(&self) -> &[Pt] {
        match self {
            Self::Polygon(points) | Self::Stroke(points, _) => points,
        }
    }

    fn reach(&self) -> f64 {
        match self {
            Self::Polygon(_) => 0.0,
            Self::Stroke(_, width) => width / 2.0,
        }
    }

    /// The device pixels this shape grown by `grow` may touch.
    fn bounds(&self, grow: f64) -> Option<(i32, i32, i32, i32)> {
        let points = self.points();
        if points.is_empty() {
            return None;
        }
        let grow = grow + self.reach() + 1.0;
        let left = points.iter().map(|p| p[0]).fold(f64::MAX, f64::min) - grow;
        let top = points.iter().map(|p| p[1]).fold(f64::MAX, f64::min) - grow;
        let right = points.iter().map(|p| p[0]).fold(f64::MIN, f64::max) + grow;
        let bottom = points.iter().map(|p| p[1]).fold(f64::MIN, f64::max) + grow;
        Some((
            left.floor() as i32,
            top.floor() as i32,
            right.ceil() as i32,
            bottom.ceil() as i32,
        ))
    }
}

impl Canvas {
    pub(crate) fn new(left: i32, top: i32, width: usize, height: usize) -> Self {
        Self {
            left,
            top,
            width,
            height,
            pixels: vec![[0.0; 4]; width * height],
        }
    }

    /// Visits every pixel of this canvas that `shape`, grown by `grow`, may
    /// touch, with the pixel's index and its centre.
    fn each(&self, shape: &Shape, grow: f64, mut visit: impl FnMut(usize, Pt)) {
        let Some((left, top, right, bottom)) = shape.bounds(grow) else {
            return;
        };
        let x0 = (left - self.left).max(0);
        let y0 = (top - self.top).max(0);
        let x1 = (right - self.left).min(self.width as i32);
        let y1 = (bottom - self.top).min(self.height as i32);
        for row in y0..y1 {
            for column in x0..x1 {
                let centre = [
                    f64::from(self.left + column) + 0.5,
                    f64::from(self.top + row) + 0.5,
                ];
                visit(row as usize * self.width + column as usize, centre);
            }
        }
    }

    pub(crate) fn paint(&mut self, shape: &Shape, colour: Rgba) {
        let mut pixels = std::mem::take(&mut self.pixels);
        self.each(shape, 0.0, |index, centre| {
            let cover = coverage(shape.distance(centre));
            if cover > 0.0 {
                pixels[index] = over(premultiplied(colour, cover), pixels[index]);
            }
        });
        self.pixels = pixels;
    }

    /// Paints every part's outline, then every part, so parts touching each
    /// other merge into one outlined silhouette.
    pub(crate) fn paint_group(&mut self, parts: &[(Shape, Rgba)], outline: Rgba, width: f64) {
        let mut pixels = std::mem::take(&mut self.pixels);
        for (shape, _) in parts {
            self.each(shape, width, |index, centre| {
                let cover = coverage(shape.distance(centre) - width);
                if cover > 0.0 {
                    pixels[index] = over(premultiplied(outline, cover), pixels[index]);
                }
            });
        }
        self.pixels = pixels;
        for (shape, colour) in parts {
            self.paint(shape, *colour);
        }
    }

    pub(crate) fn paint_clipped(&mut self, shape: &Shape, clip: &Shape, colour: Rgba) {
        let mut pixels = std::mem::take(&mut self.pixels);
        self.each(shape, 0.0, |index, centre| {
            let cover = coverage(shape.distance(centre)) * coverage(clip.distance(centre));
            if cover > 0.0 {
                pixels[index] = over(premultiplied(colour, cover), pixels[index]);
            }
        });
        self.pixels = pixels;
    }

    pub(crate) fn dot(&mut self, x: i32, y: i32, colour: Rgba) {
        let (column, row) = (x - self.left, y - self.top);
        if column < 0 || row < 0 || column >= self.width as i32 || row >= self.height as i32 {
            return;
        }
        let index = row as usize * self.width + column as usize;
        self.pixels[index] = over(premultiplied(colour, 1.0), self.pixels[index]);
    }

    /// Stamps `rows` (`.` = empty, `palette` maps chars to RGBA) with top-left at device `(x, y)`,
    /// each sprite pixel `size` device px square.
    /// When `outline` is set, stamps empty pixels adjacent to filled ones first so marks stay
    /// readable on any background.
    pub(crate) fn stamp(
        &mut self,
        rows: &[&str],
        palette: &dyn Fn(char) -> Option<Rgba>,
        at: [i32; 2],
        size: i32,
        outline: Option<Rgba>,
    ) {
        let filled = |column: i32, row: i32| {
            column >= 0
                && row >= 0
                && rows
                    .get(row as usize)
                    .and_then(|line| line.as_bytes().get(column as usize))
                    .is_some_and(|byte| *byte != b'.')
        };
        let width = rows.iter().map(|row| row.len()).max().unwrap_or(0) as i32;
        let height = rows.len() as i32;
        let mut block = |column: i32, row: i32, colour: Rgba| {
            for dy in 0..size {
                for dx in 0..size {
                    self.dot(at[0] + column * size + dx, at[1] + row * size + dy, colour);
                }
            }
        };
        if let Some(outline) = outline {
            for row in -1..=height {
                for column in -1..=width {
                    if !filled(column, row)
                        && [(1, 0), (-1, 0), (0, 1), (0, -1)]
                            .iter()
                            .any(|(dx, dy)| filled(column + dx, row + dy))
                    {
                        block(column, row, outline);
                    }
                }
            }
        }
        for (row, line) in rows.iter().enumerate() {
            for (column, character) in line.chars().enumerate() {
                if character == '.' {
                    continue;
                }
                if let Some(colour) = palette(character) {
                    block(column as i32, row as i32, colour);
                }
            }
        }
    }

    /// The picture as rows of equal premultiplied pixels, front to back,
    /// mirrored about the origin's column when `mirror`.
    pub(crate) fn runs(&self, mirror: bool) -> Vec<DeviceRun> {
        let mut runs = Vec::new();
        for row in 0..self.height {
            let mut run: Option<(i32, [u8; 4])> = None;
            for column in 0..=self.width {
                let rgba = if column == self.width {
                    [0; 4]
                } else {
                    let pixel = self.pixels[row * self.width + column];
                    let alpha = (pixel[3].clamp(0.0, 1.0) * 255.0).round() as u8;
                    let channel =
                        |value: f32| ((value.clamp(0.0, 1.0) * 255.0).round() as u8).min(alpha);
                    [
                        channel(pixel[0]),
                        channel(pixel[1]),
                        channel(pixel[2]),
                        alpha,
                    ]
                };
                match run {
                    Some((_, held)) if held == rgba => {}
                    _ => {
                        if let Some((start, held)) = run.take() {
                            if held[3] > 0 {
                                let x = self.left + start;
                                let width = column as i32 - start;
                                runs.push(DeviceRun {
                                    x: if mirror { -x - width } else { x },
                                    y: self.top + row as i32,
                                    width,
                                    rgba: held,
                                });
                            }
                        }
                        run = Some((column as i32, rgba));
                    }
                }
            }
        }
        runs
    }
}
