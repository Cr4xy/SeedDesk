//! Unit-square SDF (0..1, y-down; negative inside): `Style` applies weight on write and
//! pen/hollowing in `Sketch::styled`.
//! Adjacent filled outlines leave a half-covered seam, so write non-convex fills as one
//! `Sketch::fill`; `colour` layers over and `cut` subtracts.

use super::{Pen, Style};
use std::borrow::Cow;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

/// Segments per full ellipse turn: enough to keep chord corners sub-pixel at max icon size while
/// bounding each piece's reach.
const ELLIPSE_PIECES: f64 = 64.0;

const CURVE_PIECES: usize = 24;

/// How many straight pieces a whole turn of an arc is drawn as when a style
/// draws its ends with a pen that is not round.
const PEN_ARC_PIECES: f64 = 48.0;

/// How wide a picture's lines are when it draws none to say so, as a share
/// of its square: what a solid of it is outlined with.
const DEFAULT_LINE: f64 = 0.09;

/// Picture trait drawn into a [`Sketch`]. Used as the rasterizer's cache key (`Hash + Eq`), so
/// equal values must sketch identically.
pub trait Picture: std::hash::Hash + Eq + Clone + 'static {
    /// Write this picture into `sketch`, which is empty, in the square from
    /// nought to one across.
    fn sketch(&self, sketch: &mut Sketch);
}

/// Pixel coverage (0..1) from signed distance outside the edge (negative inside), giving a 1px
/// anti-aliased ramp.
#[must_use]
pub fn edge_coverage(outside: f64) -> f64 {
    (0.5 - outside).clamp(0.0, 1.0)
}

/// How far a point stands from a line segment, in whatever units the three
/// are given in. Past either end the distance is to that end, and a segment
/// that is only a point is measured to that point.
#[must_use]
pub fn distance_to_segment(point: (f64, f64), from: (f64, f64), to: (f64, f64)) -> f64 {
    nearest_on_segment(point, from, to).0
}

/// Distance to a line segment and normalized position along it (`0.0` at `from`, `1.0` at `to`); a
/// zero-length segment measures to that point at `0.0`.
#[must_use]
pub fn nearest_on_segment(point: (f64, f64), from: (f64, f64), to: (f64, f64)) -> (f64, f64) {
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let length_squared = dx.mul_add(dx, dy * dy);
    if length_squared <= f64::EPSILON {
        return ((point.0 - from.0).hypot(point.1 - from.1), 0.0);
    }
    let along =
        (((point.0 - from.0) * dx + (point.1 - from.1) * dy) / length_squared).clamp(0.0, 1.0);
    (
        (point.0 - dx.mul_add(along, from.0)).hypot(point.1 - dy.mul_add(along, from.1)),
        along,
    )
}

/// How far a point lies outside a box with rounded corners, negative inside.
#[must_use]
pub fn distance_to_rounded_box(
    point: (f64, f64),
    centre: (f64, f64),
    half: (f64, f64),
    radius: f64,
) -> f64 {
    let across = (point.0 - centre.0).abs() - (half.0 - radius);
    let down = (point.1 - centre.1).abs() - (half.1 - radius);
    across.max(0.0).hypot(down.max(0.0)) + across.max(down).min(0.0) - radius
}

/// Picture shapes in the unit square (0..1, y downward), where widths and radii scale directly with
/// the target box.
#[derive(Clone, Debug)]
pub struct Sketch {
    pub(super) layers: Vec<Layer>,
    /// Whether parts written now are taken out of the layer rather than added
    /// to it: true only inside [`Sketch::cut`].
    cutting: bool,
    style: Style,
    /// The narrowest line written so far, before the style's weight.
    line: Option<f64>,
}

impl Default for Sketch {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Layer {
    /// Its own colour, or the one the picture is drawn in.
    pub(super) colour: Option<u32>,
    pub(super) parts: Vec<Part>,
    /// The corners every filled outline in this layer is written with, each
    /// outline a run of them.
    pub(super) corners: Vec<(f64, f64)>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Part {
    pub(super) shape: Shape,
    pub(super) cut: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Shape {
    /// A straight stroke with round ends, `half` its half width. A run of
    /// them meeting end to end joins without a notch.
    Segment {
        from: (f64, f64),
        to: (f64, f64),
        half: f64,
    },
    /// A filled outline: `count` corners of the layer's own, from `first`.
    Outline {
        first: usize,
        count: usize,
    },
    Disc {
        centre: (f64, f64),
        radius: f64,
    },
    /// Part of a circle drawn as a stroke, from `start` radians for `sweep`
    /// of them. Round ends, or ends cut straight across along the radius.
    Arc {
        centre: (f64, f64),
        radius: f64,
        start: f64,
        sweep: f64,
        half: f64,
        cut_ends: bool,
    },
    Block {
        centre: (f64, f64),
        half: (f64, f64),
        radius: f64,
    },
}

impl Sketch {
    #[must_use]
    pub fn new() -> Self {
        Self::under(Style::current())
    }

    #[must_use]
    pub fn under(style: Style) -> Self {
        Self {
            layers: Vec::new(),
            cutting: false,
            style,
            line: None,
        }
    }

    #[must_use]
    pub fn style(&self) -> Style {
        self.style
    }

    /// Lay everything written after this in `colour`, over what was written
    /// before it, rather than in the colour the picture is drawn in.
    pub fn colour(&mut self, colour: u32) -> &mut Self {
        self.layers.push(Layer {
            colour: Some(colour),
            ..Layer::default()
        });
        self
    }

    /// Lay everything written after this in the colour the picture is drawn
    /// in, over what was written before it: the way back from
    /// [`Sketch::colour`].
    pub fn ink(&mut self) -> &mut Self {
        self.layers.push(Layer::default());
        self
    }

    /// Subtract shapes written by `draw` from the current layer instead of adding them, leaving a
    /// soft-edged cutout to the background.
    pub fn cut(&mut self, draw: impl FnOnce(&mut Self)) -> &mut Self {
        let before = self.cutting;
        self.cutting = true;
        draw(self);
        self.cutting = before;
        self
    }

    fn weighed(&mut self, width: f64) -> f64 {
        if !self.cutting {
            self.line = Some(self.line.map_or(width, |line| line.min(width)));
        }
        width * f64::from(self.style.weight())
    }

    /// A run of straight strokes through `points`, `width` across, with
    /// round ends and round corners. A closed outline is a run whose last
    /// point is its first.
    pub fn stroke(&mut self, points: &[(f64, f64)], width: f64) -> &mut Self {
        let half = self.weighed(width) / 2.0;
        match points {
            [] => {}
            [only] => self.push(Shape::Disc {
                centre: *only,
                radius: half,
            }),
            _ => {
                for pair in points.windows(2) {
                    self.push(Shape::Segment {
                        from: pair[0],
                        to: pair[1],
                        half,
                    });
                }
            }
        }
        self
    }

    /// A filled outline through `corners`, in order round it, in either
    /// direction. It need not be convex: what is inside is what a ray from a
    /// point crosses the outline an odd number of times to leave.
    pub fn fill(&mut self, corners: &[(f64, f64)]) -> &mut Self {
        if corners.len() < 3 {
            return self;
        }
        let layer = self.layer();
        let first = layer.corners.len();
        layer.corners.extend_from_slice(corners);
        self.push(Shape::Outline {
            first,
            count: corners.len(),
        });
        self
    }

    pub fn disc(&mut self, centre: (f64, f64), radius: f64) -> &mut Self {
        self.push(Shape::Disc { centre, radius });
        self
    }

    /// A whole circle drawn as a stroke `width` across, `radius` to the
    /// middle of it.
    pub fn ring(&mut self, centre: (f64, f64), radius: f64, width: f64) -> &mut Self {
        self.arc(centre, radius, 0.0, TAU, width)
    }

    /// Round-ended circular stroke from `from` to `to` radians (0 is right, increasing clockwise
    /// because y grows downward); sweeps >= TAU draw a full ring.
    pub fn arc(
        &mut self,
        centre: (f64, f64),
        radius: f64,
        from: f64,
        to: f64,
        width: f64,
    ) -> &mut Self {
        self.circular(centre, radius, from, to, width, false)
    }

    /// [`Sketch::arc`] with its ends cut straight across along the radius
    /// rather than rounded: a dial's track, or a mark a sliver of a turn
    /// wide that has to stay a sliver.
    pub fn band(
        &mut self,
        centre: (f64, f64),
        radius: f64,
        from: f64,
        to: f64,
        width: f64,
    ) -> &mut Self {
        self.circular(centre, radius, from, to, width, true)
    }

    fn circular(
        &mut self,
        centre: (f64, f64),
        radius: f64,
        from: f64,
        to: f64,
        width: f64,
        cut_ends: bool,
    ) -> &mut Self {
        let sweep = to - from;
        if !(sweep > 0.0 && from.is_finite() && sweep.is_finite()) {
            return self;
        }
        let half = self.weighed(width) / 2.0;
        self.push(Shape::Arc {
            centre,
            radius,
            start: from.rem_euclid(TAU),
            sweep: sweep.min(TAU),
            half,
            cut_ends,
        });
        self
    }

    /// A whole ellipse drawn as a stroke `width` across, `radii` its half
    /// width and half height.
    pub fn ellipse(&mut self, centre: (f64, f64), radii: (f64, f64), width: f64) -> &mut Self {
        self.elliptic_arc(centre, radii, 0.0, TAU, width)
    }

    /// Part of an ellipse drawn as a stroke with round ends, from `from`
    /// radians to `to`, measured as [`Sketch::arc`] measures them: the half
    /// from nought to pi is the near side of a disc seen from above.
    pub fn elliptic_arc(
        &mut self,
        centre: (f64, f64),
        radii: (f64, f64),
        from: f64,
        to: f64,
        width: f64,
    ) -> &mut Self {
        let sweep = to - from;
        if !(sweep > 0.0 && from.is_finite() && sweep.is_finite()) {
            return self;
        }
        let sweep = sweep.min(TAU);
        let pieces = (ELLIPSE_PIECES * sweep / TAU).ceil().max(1.0) as usize;
        let points: Vec<(f64, f64)> = (0..=pieces)
            .map(|piece| {
                let angle = from + sweep * piece as f64 / pieces as f64;
                (
                    centre.0 + angle.cos() * radii.0,
                    centre.1 + angle.sin() * radii.1,
                )
            })
            .collect();
        self.stroke(&points, width)
    }

    /// A smooth curve from `from` to `to`, drawn as a stroke with round ends:
    /// it leaves `from` heading for `first` and arrives at `to` coming from
    /// `second`, the cubic curve every drawing program bends a line with.
    pub fn curve(
        &mut self,
        from: (f64, f64),
        first: (f64, f64),
        second: (f64, f64),
        to: (f64, f64),
        width: f64,
    ) -> &mut Self {
        let points: Vec<(f64, f64)> = (0..=CURVE_PIECES)
            .map(|piece| {
                let t = piece as f64 / CURVE_PIECES as f64;
                let u = 1.0 - t;
                let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                (
                    a * from.0 + b * first.0 + c * second.0 + d * to.0,
                    a * from.1 + b * first.1 + c * second.1 + d * to.1,
                )
            })
            .collect();
        self.stroke(&points, width)
    }

    /// A filled box between two opposite corners, its corners rounded off by
    /// `radius`.
    pub fn block(&mut self, from: (f64, f64), to: (f64, f64), radius: f64) -> &mut Self {
        let half = ((to.0 - from.0).abs() / 2.0, (to.1 - from.1).abs() / 2.0);
        if half.0 <= 0.0 || half.1 <= 0.0 {
            return self;
        }
        self.push(Shape::Block {
            centre: ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0),
            half,
            radius: radius.clamp(0.0, half.0.min(half.1)),
        });
        self
    }

    /// A box between two opposite corners drawn as a stroke `width` across.
    pub fn frame(&mut self, from: (f64, f64), to: (f64, f64), width: f64) -> &mut Self {
        self.stroke(&[from, (to.0, from.1), to, (from.0, to.1), from], width)
    }

    /// Filled triangular arrowhead at `tip` along `direction` (`length` deep, `width` across back);
    /// filled rather than two-barbed because one barb vanishes along a curved stroke.
    pub fn head(
        &mut self,
        tip: (f64, f64),
        direction: (f64, f64),
        length: f64,
        width: f64,
    ) -> &mut Self {
        let reach = direction.0.hypot(direction.1);
        if !(reach > 0.0 && reach.is_finite()) {
            return self;
        }
        let along = (direction.0 / reach, direction.1 / reach);
        let across = (-along.1 * width / 2.0, along.0 * width / 2.0);
        let back = (tip.0 - along.0 * length, tip.1 - along.1 * length);
        self.fill(&[
            tip,
            (back.0 + across.0, back.1 + across.1),
            (back.0 - across.0, back.1 - across.1),
        ])
    }

    fn layer(&mut self) -> &mut Layer {
        if self.layers.is_empty() {
            self.layers.push(Layer::default());
        }
        let last = self.layers.len() - 1;
        &mut self.layers[last]
    }

    fn push(&mut self, shape: Shape) {
        let cut = self.cutting;
        self.layer().parts.push(Part { shape, cut });
    }

    /// Whether the picture, exactly as written, covers one point of its unit
    /// square: what a painter that samples coverage asks of each sample. Ask
    /// it of [`Sketch::styled`] for the picture as its style draws it.
    #[must_use]
    pub fn covers(&self, point: (f64, f64)) -> bool {
        self.layers
            .iter()
            .any(|layer| layer_distance(layer, point) <= 0.0)
    }

    /// The picture as its style draws it: corners turned and solids
    /// hollowed as the style says. A style keeping every mark's own corners
    /// and solids hands the picture back exactly as it was written.
    #[must_use]
    pub fn styled(&self) -> Cow<'_, Self> {
        let pen = self.style.pen();
        let outline = self.style.outlines_solids();
        if pen.is_none() && !outline {
            return Cow::Borrowed(self);
        }
        let line = self.line.unwrap_or(DEFAULT_LINE) * f64::from(self.style.weight());
        let layers = self
            .layers
            .iter()
            .map(|layer| restyled_layer(layer, pen, outline, line))
            .collect();
        Cow::Owned(Self {
            layers,
            cutting: false,
            style: self.style,
            line: self.line,
        })
    }
}

/// One layer with its added parts drawn the way `pen` and `outline` say;
/// what is cut out of it stays as it was written.
fn restyled_layer(layer: &Layer, pen: Option<Pen>, outline: bool, line: f64) -> Layer {
    let mut written = Layer {
        colour: layer.colour,
        parts: Vec::new(),
        corners: Vec::new(),
    };
    for part in &layer.parts {
        if part.cut {
            let shape = copy_shape(part.shape, &layer.corners, &mut written.corners);
            written.parts.push(Part { shape, cut: true });
            continue;
        }
        let mut shapes = Vec::new();
        let hollow = outline && hollowed(part.shape, &layer.corners, line, &mut shapes);
        if !hollow {
            shapes.push(Plain::of(part.shape, &layer.corners));
        }
        for shape in shapes {
            for shape in shape.penned(pen, line) {
                let shape = shape.write(&mut written.corners);
                written.parts.push(Part { shape, cut: false });
            }
        }
    }
    written
}

/// A shape that holds its own corners rather than pointing into a layer's.
#[derive(Clone, Debug)]
enum Plain {
    Shape(Shape),
    Outline(Vec<(f64, f64)>),
}

impl Plain {
    fn of(shape: Shape, corners: &[(f64, f64)]) -> Self {
        match shape {
            Shape::Outline { first, count } => {
                Self::Outline(corners[first..first + count].to_vec())
            }
            other => Self::Shape(other),
        }
    }

    fn write(self, corners: &mut Vec<(f64, f64)>) -> Shape {
        match self {
            Self::Shape(shape) => shape,
            Self::Outline(points) => {
                let first = corners.len();
                let count = points.len();
                corners.extend(points);
                Shape::Outline { first, count }
            }
        }
    }

    fn penned(self, pen: Option<Pen>, line: f64) -> Vec<Self> {
        let Some(pen) = pen else {
            return vec![self];
        };
        match self {
            Self::Shape(Shape::Segment { from, to, half }) => match pen {
                Pen::Round => vec![self],
                _ => vec![Self::Outline(swept(from, to, half, pen))],
            },
            Self::Shape(Shape::Disc { centre, radius }) => match pen {
                Pen::Round => vec![self],
                _ => vec![Self::Outline(swept(centre, centre, radius, pen))],
            },
            Self::Shape(Shape::Arc {
                centre,
                radius,
                start,
                sweep,
                half,
                cut_ends: false,
            }) if pen != Pen::Round => {
                let pieces = (PEN_ARC_PIECES * sweep / TAU).ceil().max(1.0) as usize;
                let at = |piece: usize| {
                    let angle = start + sweep * piece as f64 / pieces as f64;
                    (
                        centre.0 + angle.cos() * radius,
                        centre.1 + angle.sin() * radius,
                    )
                };
                (0..pieces)
                    .map(|piece| Self::Outline(swept(at(piece), at(piece + 1), half, pen)))
                    .collect()
            }
            Self::Shape(Shape::Block {
                centre,
                half,
                radius,
            }) => {
                let soft = (line * 0.75).min(half.0.min(half.1));
                match pen {
                    Pen::Square => vec![Self::Shape(Shape::Block {
                        centre,
                        half,
                        radius: 0.0,
                    })],
                    Pen::Round => vec![Self::Shape(Shape::Block {
                        centre,
                        half,
                        radius: radius.max(soft),
                    })],
                    Pen::Cut => {
                        let cut = if radius > 0.0 { radius } else { soft };
                        let (left, top) = (centre.0 - half.0, centre.1 - half.1);
                        let (right, bottom) = (centre.0 + half.0, centre.1 + half.1);
                        vec![Self::Outline(vec![
                            (left + cut, top),
                            (right - cut, top),
                            (right, top + cut),
                            (right, bottom - cut),
                            (right - cut, bottom),
                            (left + cut, bottom),
                            (left, bottom - cut),
                            (left, top + cut),
                        ])]
                    }
                }
            }
            other => vec![other],
        }
    }
}

fn copy_shape(shape: Shape, from: &[(f64, f64)], into: &mut Vec<(f64, f64)>) -> Shape {
    Plain::of(shape, from).write(into)
}

fn pen_corners(pen: Pen, half: f64) -> Vec<(f64, f64)> {
    match pen {
        Pen::Round => Vec::new(),
        Pen::Square => vec![(-half, -half), (half, -half), (half, half), (-half, half)],
        Pen::Cut => {
            let reach = half / (PI / 8.0).cos();
            (0..8)
                .map(|corner| {
                    let angle = PI / 8.0 + f64::from(corner) * FRAC_PI_2 / 2.0;
                    (reach * angle.cos(), reach * angle.sin())
                })
                .collect()
        }
    }
}

/// The pen `half` across moved straight from `from` to `to`: the hull of the
/// pen at both ends.
fn swept(from: (f64, f64), to: (f64, f64), half: f64, pen: Pen) -> Vec<(f64, f64)> {
    let corners = pen_corners(pen, half);
    let mut points = Vec::with_capacity(corners.len() * 2);
    for (x, y) in &corners {
        points.push((from.0 + x, from.1 + y));
        points.push((to.0 + x, to.1 + y));
    }
    hull(points)
}

fn hull(mut points: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    points.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let turn = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut lower: Vec<(f64, f64)> = Vec::new();
    for point in &points {
        while lower.len() >= 2
            && turn(lower[lower.len() - 2], lower[lower.len() - 1], *point) <= 0.0
        {
            lower.pop();
        }
        lower.push(*point);
    }
    let mut upper: Vec<(f64, f64)> = Vec::new();
    for point in points.iter().rev() {
        while upper.len() >= 2
            && turn(upper[upper.len() - 2], upper[upper.len() - 1], *point) <= 0.0
        {
            upper.pop();
        }
        upper.push(*point);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Writes `shape` hollowed into `into`, `line` across, when it is a solid
/// large enough to hold an outline; answers whether it did.
fn hollowed(shape: Shape, corners: &[(f64, f64)], line: f64, into: &mut Vec<Plain>) -> bool {
    let half = line / 2.0;
    let around = |points: &[(f64, f64)], into: &mut Vec<Plain>| {
        for (index, from) in points.iter().enumerate() {
            let to = points[(index + 1) % points.len()];
            into.push(Plain::Shape(Shape::Segment {
                from: *from,
                to,
                half,
            }));
        }
    };
    match shape {
        Shape::Outline { first, count } => {
            let points = &corners[first..first + count];
            let (left, top, right, bottom) = points.iter().fold(
                (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
                |(left, top, right, bottom), (x, y)| {
                    (left.min(*x), top.min(*y), right.max(*x), bottom.max(*y))
                },
            );
            if (right - left).min(bottom - top) <= line * 3.0 {
                return false;
            }
            // The outline is drawn inside the shape's own edge, so a hollowed
            // shape stands exactly where the solid one stood.
            let inset = inset_polygon(points, half);
            around(&inset, into);
            true
        }
        Shape::Disc { centre, radius } if radius > line * 1.5 => {
            into.push(Plain::Shape(Shape::Arc {
                centre,
                radius: radius - half,
                start: 0.0,
                sweep: TAU,
                half,
                cut_ends: false,
            }));
            true
        }
        Shape::Block {
            centre,
            half: extent,
            ..
        } if extent.0.min(extent.1) * 2.0 > line * 3.0 => {
            let (left, top) = (centre.0 - extent.0 + half, centre.1 - extent.1 + half);
            let (right, bottom) = (centre.0 + extent.0 - half, centre.1 + extent.1 - half);
            around(
                &[(left, top), (right, top), (right, bottom), (left, bottom)],
                into,
            );
            true
        }
        _ => false,
    }
}

/// A polygon moved `by` inward along each corner's bisector, which keeps a
/// convex outline's sides parallel to where they were and is close enough for
/// the gentle concavities a mark's solids have.
fn inset_polygon(points: &[(f64, f64)], by: f64) -> Vec<(f64, f64)> {
    let count = points.len();
    let area: f64 = (0..count)
        .map(|index| {
            let (a, b) = (points[index], points[(index + 1) % count]);
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    // Which side of each edge is inside, from which way round it runs.
    let inward = if area > 0.0 { 1.0 } else { -1.0 };
    (0..count)
        .map(|index| {
            let previous = points[(index + count - 1) % count];
            let here = points[index];
            let next = points[(index + 1) % count];
            let normal = |a: (f64, f64), b: (f64, f64)| {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let length = dx.hypot(dy).max(f64::EPSILON);
                (-dy / length * inward, dx / length * inward)
            };
            let (first, second) = (normal(previous, here), normal(here, next));
            let sum = (first.0 + second.0, first.1 + second.1);
            let along = sum.0.hypot(sum.1);
            if along <= f64::EPSILON {
                return here;
            }
            // How far along the bisector a point must move to stand `by`
            // from both edges, held to a sharp corner's sensible reach.
            let cosine = (first.0 * sum.0 + first.1 * sum.1) / along;
            let reach = (by / cosine.max(0.25)).min(by * 4.0);
            (
                here.0 + sum.0 / along * reach,
                here.1 + sum.1 / along * reach,
            )
        })
        .collect()
}

impl Shape {
    /// How far one point of the unit square lies outside this shape,
    /// negative inside it, in the square's units.
    pub(super) fn distance(&self, point: (f64, f64), corners: &[(f64, f64)]) -> f64 {
        match *self {
            Self::Segment { from, to, half } => distance_to_segment(point, from, to) - half,
            Self::Outline { first, count } => {
                outline_distance(point, &corners[first..first + count])
            }
            Self::Disc { centre, radius } => {
                (point.0 - centre.0).hypot(point.1 - centre.1) - radius
            }
            Self::Arc {
                centre,
                radius,
                start,
                sweep,
                half,
                cut_ends,
            } => arc_distance(point, centre, radius, start, sweep, half, cut_ends),
            Self::Block {
                centre,
                half,
                radius,
            } => distance_to_rounded_box(point, centre, half, radius),
        }
    }

    /// The box this shape can touch, in the unit square's units: left, top,
    /// right and bottom, not yet grown by the softened edge.
    pub(super) fn bounds(&self, corners: &[(f64, f64)]) -> (f64, f64, f64, f64) {
        match *self {
            Self::Segment { from, to, half } => (
                from.0.min(to.0) - half,
                from.1.min(to.1) - half,
                from.0.max(to.0) + half,
                from.1.max(to.1) + half,
            ),
            Self::Outline { first, count } => corners[first..first + count].iter().fold(
                (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
                |(left, top, right, bottom), (x, y)| {
                    (left.min(*x), top.min(*y), right.max(*x), bottom.max(*y))
                },
            ),
            Self::Disc { centre, radius } => (
                centre.0 - radius,
                centre.1 - radius,
                centre.0 + radius,
                centre.1 + radius,
            ),
            Self::Arc {
                centre,
                radius,
                start,
                sweep,
                half,
                ..
            } => arc_bounds(centre, radius, start, sweep, half),
            Self::Block { centre, half, .. } => (
                centre.0 - half.0,
                centre.1 - half.1,
                centre.0 + half.0,
                centre.1 + half.1,
            ),
        }
    }
}

/// Signed distance to a filled outline (negative inside): distance to nearest edge, with horizontal
/// ray-crossings parity handling non-convex shapes.
pub(super) fn outline_distance(point: (f64, f64), corners: &[(f64, f64)]) -> f64 {
    let mut nearest = f64::MAX;
    let mut inside = false;
    for (index, from) in corners.iter().enumerate() {
        let to = corners[(index + 1) % corners.len()];
        nearest = nearest.min(distance_to_segment(point, *from, to));
        if (from.1 > point.1) != (to.1 > point.1)
            && point.0 < (point.1 - from.1) * (to.0 - from.0) / (to.1 - from.1) + from.0
        {
            inside = !inside;
        }
    }
    if inside {
        -nearest
    } else {
        nearest
    }
}

/// Signed distance to a stroked arc: ring distance within the sweep, distance to endpoints for
/// round caps, or intersection with the radial wedge for cut ends.
fn arc_distance(
    point: (f64, f64),
    centre: (f64, f64),
    radius: f64,
    start: f64,
    sweep: f64,
    half: f64,
    cut_ends: bool,
) -> f64 {
    let (across, down) = (point.0 - centre.0, point.1 - centre.1);
    let reach = across.hypot(down);
    let ring = (reach - radius).abs() - half;
    if sweep >= TAU {
        return ring;
    }
    let round = (down.atan2(across) - start).rem_euclid(TAU);
    let within = round <= sweep;
    let end = start + sweep;
    if cut_ends {
        // How far the point is from each of the two edges of the wedge, which
        // are rays out of the centre: across the ray where the point is
        // beside it, and to the centre itself where it is behind it.
        let from_ray = |angle: f64| {
            let (sin, cos) = angle.sin_cos();
            let along = across * cos + down * sin;
            if along > 0.0 {
                (across * sin - down * cos).abs()
            } else {
                reach
            }
        };
        let edge = from_ray(start).min(from_ray(end));
        let wedge = if within { -edge } else { edge };
        return ring.max(wedge);
    }
    if within {
        return ring;
    }
    let at = |angle: f64| {
        let (sin, cos) = angle.sin_cos();
        (centre.0 + cos * radius, centre.1 + sin * radius)
    };
    let (first, last) = (at(start), at(end));
    (point.0 - first.0)
        .hypot(point.1 - first.1)
        .min((point.0 - last.0).hypot(point.1 - last.1))
        - half
}

/// The box part of a circle drawn as a stroke can touch: its two ends, and
/// wherever the run passes straight right, down, left or up.
fn arc_bounds(
    centre: (f64, f64),
    radius: f64,
    start: f64,
    sweep: f64,
    half: f64,
) -> (f64, f64, f64, f64) {
    let reach = radius + half;
    if sweep >= TAU {
        return (
            centre.0 - reach,
            centre.1 - reach,
            centre.0 + reach,
            centre.1 + reach,
        );
    }
    let mut bounds = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    let mut include = |angle: f64| {
        let (sin, cos) = angle.sin_cos();
        let (x, y) = (centre.0 + cos * radius, centre.1 + sin * radius);
        bounds = (
            bounds.0.min(x - half),
            bounds.1.min(y - half),
            bounds.2.max(x + half),
            bounds.3.max(y + half),
        );
    };
    include(start);
    include(start + sweep);
    for quarter in [0.0, FRAC_PI_2, PI, PI + FRAC_PI_2] {
        if (quarter - start).rem_euclid(TAU) <= sweep {
            include(quarter);
        }
    }
    bounds
}

#[must_use]
pub(super) fn layer_distance(layer: &Layer, point: (f64, f64)) -> f64 {
    let mut inside = f64::MAX;
    let mut taken = f64::MAX;
    for part in &layer.parts {
        let distance = part.shape.distance(point, &layer.corners);
        if part.cut {
            taken = taken.min(distance);
        } else {
            inside = inside.min(distance);
        }
    }
    inside.max(-taken)
}
