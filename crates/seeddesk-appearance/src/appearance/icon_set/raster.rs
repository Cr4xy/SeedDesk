//! Two coverage paths keep legacy painters pixel-identical: Sampled (16 samples = 17 levels, smooth
//! yet coarse enough for neighbouring pixels to merge into rectangles) and Distance (1-pixel edge
//! softening, evaluating only pixels each part reaches).
//! `mask` renders any set member into a flat square buffer using either mode.

use super::sketch::{edge_coverage, Layer, Part, Shape, Sketch};
use super::{Design, Style};

/// Samples per axis inside one pixel.
pub const COVERAGE_SAMPLES: i32 = 4;

#[must_use]
pub fn sampled_coverage(x: i32, y: i32, covers: &impl Fn(f32, f32) -> bool) -> u8 {
    let step = 1.0 / COVERAGE_SAMPLES as f32;
    let mut hits = 0u32;
    for row in 0..COVERAGE_SAMPLES {
        for column in 0..COVERAGE_SAMPLES {
            let sample_x = (column as f32 + 0.5).mul_add(step, x as f32);
            let sample_y = (row as f32 + 0.5).mul_add(step, y as f32);
            hits += u32::from(covers(sample_x, sample_y));
        }
    }
    let samples = (COVERAGE_SAMPLES * COVERAGE_SAMPLES) as u32;
    u8::try_from(hits * 255 / samples).expect("coverage alpha fits u8")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pixels {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Pixels {
    #[must_use]
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    #[must_use]
    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Self::new(x, y, (right - x).max(0), (bottom - y).max(0))
    }
}

/// Where the unit square lies on the buffer: its top left corner and its
/// side, in buffer pixels, none of which need be whole.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub side: f64,
}

impl Frame {
    #[must_use]
    pub fn of(square: Pixels) -> Self {
        Self {
            x: f64::from(square.x),
            y: f64::from(square.y),
            side: f64::from(square.width),
        }
    }

    fn pixels(self) -> Pixels {
        let left = whole(self.x.floor());
        let top = whole(self.y.floor());
        Pixels::new(
            left,
            top,
            whole((self.x + self.side).ceil()) - left,
            whole((self.y + self.side).ceil()) - top,
        )
    }

    fn unit(self, pixel: i32, origin: f64) -> f64 {
        (f64::from(pixel) + 0.5 - origin) / self.side
    }
}

/// One part placed on the buffer grid: the rows and columns it can touch,
/// its softened edge included.
struct Placed {
    part: Part,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// Rasterizes one layer of a sketch over `frame`, measuring only the pixels
/// of `reach` that a part can touch, and hands each run of coverage to `lay`
/// with the row and column it begins at.
pub fn raster_layer(
    sketch: &Sketch,
    layer: usize,
    frame: Frame,
    reach: Pixels,
    lay: impl FnMut(i32, i32, &[u8]),
) {
    if let Some(layer) = sketch.layers.get(layer) {
        raster(layer, frame, reach, lay);
    }
}

/// The colour of each of a sketch's layers: its own, or none for the colour
/// the picture is drawn in.
pub fn layers(sketch: &Sketch) -> impl Iterator<Item = Option<u32>> + '_ {
    sketch.layers.iter().map(|layer| layer.colour)
}

fn raster(layer: &Layer, frame: Frame, reach: Pixels, mut lay: impl FnMut(i32, i32, &[u8])) {
    let reach = reach.intersect(frame.pixels());
    if reach.is_empty() || layer.parts.iter().all(|part| part.cut) {
        return;
    }
    let side = frame.side;
    // One buffer pixel beyond the edge, which is past the half pixel its
    // softening reaches, so nothing a part covers is ever left unmeasured.
    let margin = 1.0 / side;
    let column = |value: f64| frame.x + value * side;
    let row = |value: f64| frame.y + value * side;
    let placed: Vec<Placed> = layer
        .parts
        .iter()
        .map(|part| {
            let (left, top, right, bottom) = part.shape.bounds(&layer.corners);
            Placed {
                part: *part,
                left: whole(column(left - margin).floor()),
                top: whole(row(top - margin).floor()),
                right: whole(column(right + margin).ceil()) + 1,
                bottom: whole(row(bottom + margin).ceil()) + 1,
            }
        })
        .collect();
    let mut active: Vec<&Placed> = Vec::new();
    let mut spans: Vec<(i32, i32)> = Vec::new();
    let mut coverage: Vec<u8> = Vec::new();
    for y in reach.y..reach.bottom() {
        let down = frame.unit(y, frame.y);
        active.clear();
        spans.clear();
        for place in &placed {
            if y < place.top || y >= place.bottom {
                continue;
            }
            active.push(place);
            if !place.part.cut {
                place.spans(down, margin, frame, &mut spans);
            }
        }
        for (from, to) in merged(&mut spans, reach.x, reach.right()) {
            coverage.clear();
            let mut anything = false;
            for x in from..to {
                let point = (frame.unit(x, frame.x), down);
                #[cfg(test)]
                ASKED.with(|asked| asked.set(asked.get() + 1));
                let mut inside = f64::MAX;
                let mut taken = f64::MAX;
                for place in &active {
                    if x < place.left || x >= place.right {
                        continue;
                    }
                    let distance = place.part.shape.distance(point, &layer.corners);
                    if place.part.cut {
                        taken = taken.min(distance);
                    } else {
                        inside = inside.min(distance);
                    }
                }
                let distance = inside.max(-taken);
                let value = byte(edge_coverage(distance * side));
                coverage.push(value);
                anything |= value != 0;
            }
            if anything {
                lay(y, from, &coverage);
            }
        }
    }
}

impl Placed {
    /// The columns of the row `down` across the unit square that this part
    /// can touch: the whole of its box for most shapes, and for a circle only
    /// the chord the row cuts across it — less its hole, for a ring.
    fn spans(&self, down: f64, margin: f64, frame: Frame, spans: &mut Vec<(i32, i32)>) {
        let (centre, outer, inner) = match self.part.shape {
            Shape::Disc { centre, radius } => (centre, radius + margin, 0.0),
            Shape::Arc {
                centre,
                radius,
                half,
                ..
            } => (centre, radius + half + margin, radius - half - margin),
            _ => {
                spans.push((self.left, self.right));
                return;
            }
        };
        let rise = down - centre.1;
        let Some(chord) = half_chord(outer, rise) else {
            return;
        };
        let column = |value: f64| frame.x + value * frame.side;
        let left = self.left.max(whole(column(centre.0 - chord).floor()));
        let right = self.right.min(whole(column(centre.0 + chord).ceil()) + 1);
        match half_chord(inner, rise) {
            Some(hole) if inner > 0.0 => {
                let stop = whole(column(centre.0 - hole).ceil()).clamp(left, right);
                let resume = whole(column(centre.0 + hole).floor()).clamp(stop, right);
                spans.push((left, stop));
                spans.push((resume, right));
            }
            _ => spans.push((left, right)),
        }
    }
}

fn half_chord(radius: f64, rise: f64) -> Option<f64> {
    let squared = radius * radius - rise * rise;
    (squared > 0.0).then(|| squared.sqrt())
}

/// The runs of columns `spans` covers between `left` and `right`, overlaps
/// and neighbours joined, so that no pixel is measured twice.
fn merged(spans: &mut [(i32, i32)], left: i32, right: i32) -> Vec<(i32, i32)> {
    spans.sort_unstable();
    let mut runs: Vec<(i32, i32)> = Vec::new();
    for &(from, to) in spans.iter() {
        let (from, to) = (from.max(left), to.min(right));
        if from >= to {
            continue;
        }
        match runs.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => runs.push((from, to)),
        }
    }
    runs
}

/// One buffer column or row, held to what a box can be.
fn whole(value: f64) -> i32 {
    value.clamp(f64::from(i32::MIN / 2), f64::from(i32::MAX / 2)) as i32
}

#[must_use]
pub fn byte(value: f64) -> u8 {
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

#[must_use]
pub fn rasterized(sketch: &Sketch, layer: usize, side: i32) -> Vec<u8> {
    let Ok(across) = usize::try_from(side) else {
        return Vec::new();
    };
    let mut mask = vec![0_u8; across * across];
    let square = Pixels::new(0, 0, side, side);
    raster_layer(
        sketch,
        layer,
        Frame::of(square),
        square,
        |y, x, coverage| {
            let (Ok(y), Ok(x)) = (usize::try_from(y), usize::try_from(x)) else {
                return;
            };
            let start = y * across + x;
            if let Some(row) = mask.get_mut(start..start + coverage.len()) {
                row.copy_from_slice(coverage);
            }
        },
    );
    mask
}

#[must_use]
pub fn sketch_mask(sketch: &Sketch, side: i32) -> Vec<u8> {
    let sketch = sketch.styled();
    let mut mask = Vec::new();
    for layer in 0..sketch.layers.len() {
        let own = rasterized(&sketch, layer, side);
        if mask.is_empty() {
            mask = own;
        } else {
            for (kept, new) in mask.iter_mut().zip(own) {
                *kept = (*kept).max(new);
            }
        }
    }
    if mask.is_empty() {
        mask = vec![0; usize::try_from(side.max(0)).unwrap_or(0).pow(2)];
    }
    mask
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Softening {
    /// Sixteen samples to the pixel, as the desktop draws.
    Sampled,
    /// One pixel of softness across the edge, as the applications draw.
    Distance,
}

/// Renders all layers of `design` into a `side` x `side` 8-bit coverage mask (for simple painters
/// and tests).
/// Sketched designs fill the square; fixed-size shell designs are scaled to fit and centred.
#[must_use]
pub fn mask(design: &Design, side: i32, softening: Softening) -> Vec<u8> {
    let Ok(across) = usize::try_from(side) else {
        return Vec::new();
    };
    let mut mask = vec![0_u8; across * across];
    match design {
        Design::Sketch(sketch) => {
            let sketch = sketch.styled();
            for layer in 0..sketch.layers.len() {
                let own = match softening {
                    Softening::Distance => rasterized(&sketch, layer, side),
                    Softening::Sampled => {
                        let layer = &sketch.layers[layer];
                        let scale = f64::from(side);
                        sampled_square(side, |x, y| {
                            super::sketch::layer_distance(
                                layer,
                                (f64::from(x) / scale, f64::from(y) / scale),
                            ) <= 0.0
                        })
                    }
                };
                for (kept, new) in mask.iter_mut().zip(own) {
                    *kept = (*kept).max(new);
                }
            }
        }
        Design::Ink { figure, half } => {
            let unit = (side as f32 / 2.0) / half.0.max(half.1);
            let centre = side as f32 / 2.0;
            let place = |x: f32, y: f32| ((x - centre) / unit, (y - centre) / unit);
            mask = match softening {
                Softening::Sampled => sampled_square(side, |x, y| {
                    let (x, y) = place(x, y);
                    figure.covers(x, y)
                }),
                Softening::Distance => (0..side)
                    .flat_map(|row| (0..side).map(move |column| (column, row)))
                    .map(|(column, row)| {
                        let (x, y) = place(column as f32 + 0.5, row as f32 + 0.5);
                        byte(edge_coverage(f64::from(figure.distance(x, y) * unit)))
                    })
                    .collect(),
            };
        }
    }
    mask
}

fn sampled_square(side: i32, covers: impl Fn(f32, f32) -> bool) -> Vec<u8> {
    (0..side)
        .flat_map(|row| (0..side).map(move |column| (column, row)))
        .map(|(column, row)| sampled_coverage(column, row, &covers))
        .collect()
}

#[must_use]
pub fn member_mask(icon: super::Icon, style: &Style, side: i32, softening: Softening) -> Vec<u8> {
    mask(&icon.design(style), side, softening)
}

// Test-only pixel query counter to catch wasted bounding-box evaluations deterministically.
#[cfg(test)]
thread_local! {
    pub(super) static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
