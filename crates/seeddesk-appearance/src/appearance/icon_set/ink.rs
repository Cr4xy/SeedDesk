//! Single-precision shapes matching the desktop's original arithmetic so 16-sample coverage hits
//! the exact same samples, while signed distance drives pointer outlines and edge-softening
//! painters.
//! `Ink` applies style weight as shapes are written into `Layer`s (shapes minus cuts);
//! `Figure::restyled` applies corner styles and hollowing afterward.

use super::{Corners, Style};

#[must_use]
pub fn segment_distance(x: f32, y: f32, start: (f32, f32), end: (f32, f32)) -> f32 {
    let (edge_x, edge_y) = (end.0 - start.0, end.1 - start.1);
    let (offset_x, offset_y) = (x - start.0, y - start.1);
    let length = edge_x * edge_x + edge_y * edge_y;
    // Clamp projection to [0, 1] so points past endpoints measure to the ends, giving strokes round
    // caps and corners.
    let along = if length == 0.0 {
        0.0
    } else {
        ((offset_x * edge_x + offset_y * edge_y) / length).clamp(0.0, 1.0)
    };
    (offset_x - along * edge_x).hypot(offset_y - along * edge_y)
}

#[must_use]
pub fn polygon_covers(polygon: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut inside = false;
    let mut previous = *polygon.last().expect("a polygon has at least one vertex");
    for current in polygon.iter().copied() {
        if (current.1 > y) != (previous.1 > y)
            && x < (previous.0 - current.0) * (y - current.1) / (previous.1 - current.1) + current.0
        {
            inside = !inside;
        }
        previous = current;
    }
    inside
}

/// Unsigned distance from `(x, y)` to the polygon's border (inside or outside), so stroking the
/// border has uniform thickness on both sides.
#[must_use]
pub fn polygon_border_distance(polygon: &[(f32, f32)], x: f32, y: f32) -> f32 {
    let mut nearest = f32::INFINITY;
    let mut previous = *polygon.last().expect("a polygon has at least one vertex");
    for current in polygon.iter().copied() {
        nearest = nearest.min(segment_distance(x, y, previous, current));
        previous = current;
    }
    nearest
}

#[must_use]
pub fn polyline_distance(points: &[(f32, f32)], closed: bool, x: f32, y: f32) -> f32 {
    let first = *points.first().expect("a polyline has at least one point");
    let mut nearest = if closed {
        segment_distance(x, y, *points.last().expect("a polyline has an end"), first)
    } else {
        // A one-point line is its own round cap, which is what lets a dot be
        // written as a stroke that goes nowhere.
        segment_distance(x, y, first, first)
    };
    for pair in points.windows(2) {
        nearest = nearest.min(segment_distance(x, y, pair[0], pair[1]));
    }
    nearest
}

#[must_use]
pub fn center_distance(center: (f32, f32), x: f32, y: f32) -> f32 {
    (x - center.0).hypot(y - center.1)
}

/// Keep Around separate from Range because floating-point edge comparisons can differ on exact edge
/// samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Span {
    Around {
        centre: f32,
        half: f32,
    },
    /// Bounded or half-open interval; +/-infinity on an end leaves that side open.
    Range {
        from: f32,
        from_closed: bool,
        to: f32,
        to_closed: bool,
    },
}

impl Span {
    #[must_use]
    pub const fn around(centre: f32, half: f32) -> Self {
        Self::Around { centre, half }
    }

    #[must_use]
    pub const fn all() -> Self {
        Self::Range {
            from: f32::NEG_INFINITY,
            from_closed: true,
            to: f32::INFINITY,
            to_closed: true,
        }
    }

    #[must_use]
    pub const fn between(from: f32, to: f32) -> Self {
        Self::Range {
            from,
            from_closed: true,
            to,
            to_closed: true,
        }
    }

    #[must_use]
    pub const fn from_until(from: f32, to: f32) -> Self {
        Self::Range {
            from,
            from_closed: true,
            to,
            to_closed: false,
        }
    }

    #[must_use]
    pub const fn below(to: f32) -> Self {
        Self::Range {
            from: f32::NEG_INFINITY,
            from_closed: true,
            to,
            to_closed: false,
        }
    }

    #[must_use]
    pub const fn above(from: f32) -> Self {
        Self::Range {
            from,
            from_closed: false,
            to: f32::INFINITY,
            to_closed: true,
        }
    }

    #[must_use]
    pub const fn up_to(to: f32) -> Self {
        Self::Range {
            from: f32::NEG_INFINITY,
            from_closed: true,
            to,
            to_closed: true,
        }
    }

    #[must_use]
    pub fn contains(self, value: f32) -> bool {
        match self {
            Self::Around { centre, half } => (value - centre).abs() <= half,
            Self::Range {
                from,
                from_closed,
                to,
                to_closed,
            } => {
                (if from_closed {
                    value >= from
                } else {
                    value > from
                }) && (if to_closed { value <= to } else { value < to })
            }
        }
    }

    #[must_use]
    pub fn ends(self) -> (f32, f32) {
        match self {
            Self::Around { centre, half } => (centre - half, centre + half),
            Self::Range { from, to, .. } => (from, to),
        }
    }

    #[must_use]
    pub fn is_bounded(self) -> bool {
        let (from, to) = self.ends();
        from.is_finite() && to.is_finite()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Polygon(Vec<(f32, f32)>),
    /// A polyline stroked `half_width` to either side, with round caps and
    /// joins, and joined back to its first point when `closed`.
    Stroke {
        points: Vec<(f32, f32)>,
        half_width: f32,
        closed: bool,
    },
    /// One straight stroke `half_width` to either side, with round caps.
    Segment {
        from: (f32, f32),
        to: (f32, f32),
        half_width: f32,
    },
    Disc {
        center: (f32, f32),
        radius: f32,
    },
    Ring {
        center: (f32, f32),
        radius: f32,
        half_width: f32,
    },
    Annulus {
        center: (f32, f32),
        inner: f32,
        outer: f32,
    },
    Box {
        x: Span,
        y: Span,
    },
}

impl Shape {
    #[must_use]
    pub const fn centred_box(center: (f32, f32), half: (f32, f32)) -> Self {
        Self::Box {
            x: Span::around(center.0, half.0),
            y: Span::around(center.1, half.1),
        }
    }

    #[must_use]
    pub fn covers(&self, x: f32, y: f32) -> bool {
        match self {
            Self::Polygon(points) => polygon_covers(points, x, y),
            Self::Stroke {
                points,
                half_width,
                closed,
            } => polyline_distance(points, *closed, x, y) <= *half_width,
            Self::Segment {
                from,
                to,
                half_width,
            } => segment_distance(x, y, *from, *to) <= *half_width,
            Self::Disc { center, radius } => center_distance(*center, x, y) <= *radius,
            Self::Ring {
                center,
                radius,
                half_width,
            } => (center_distance(*center, x, y) - radius).abs() <= *half_width,
            Self::Annulus {
                center,
                inner,
                outer,
            } => (*inner..=*outer).contains(&center_distance(*center, x, y)),
            Self::Box { x: across, y: down } => across.contains(x) && down.contains(y),
        }
    }

    #[must_use]
    pub fn border_distance(&self, x: f32, y: f32) -> f32 {
        match self {
            Self::Polygon(points) => polygon_border_distance(points, x, y),
            Self::Stroke {
                points,
                half_width,
                closed,
            } => (polyline_distance(points, *closed, x, y) - half_width).abs(),
            Self::Segment {
                from,
                to,
                half_width,
            } => (segment_distance(x, y, *from, *to) - half_width).abs(),
            Self::Disc { center, radius } => (center_distance(*center, x, y) - radius).abs(),
            Self::Ring {
                center,
                radius,
                half_width,
            } => ((center_distance(*center, x, y) - radius).abs() - half_width).abs(),
            Self::Annulus {
                center,
                inner,
                outer,
            } => {
                let reach = center_distance(*center, x, y);
                (reach - inner).abs().min((reach - outer).abs())
            }
            Self::Box { x: across, y: down } => {
                let (left, right) = across.ends();
                let (top, bottom) = down.ends();
                let outside_x = (left - x).max(x - right);
                let outside_y = (top - y).max(y - bottom);
                if outside_x <= 0.0 && outside_y <= 0.0 {
                    -outside_x.max(outside_y)
                } else {
                    outside_x.max(0.0).hypot(outside_y.max(0.0))
                }
            }
        }
    }

    /// How far `(x, y)` lies outside the shape, negative inside it.
    #[must_use]
    pub fn distance(&self, x: f32, y: f32) -> f32 {
        let border = self.border_distance(x, y);
        if self.covers(x, y) {
            -border
        } else {
            border
        }
    }

    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        let around = |points: &[(f32, f32)], margin: f32| {
            points.iter().fold(
                (
                    f32::INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NEG_INFINITY,
                ),
                |(left, top, right, bottom), (x, y)| {
                    (
                        left.min(x - margin),
                        top.min(y - margin),
                        right.max(x + margin),
                        bottom.max(y + margin),
                    )
                },
            )
        };
        match self {
            Self::Polygon(points) => around(points, 0.0),
            Self::Stroke {
                points, half_width, ..
            } => around(points, *half_width),
            Self::Disc { center, radius } => around(std::slice::from_ref(center), *radius),
            Self::Ring {
                center,
                radius,
                half_width,
            } => around(std::slice::from_ref(center), radius + half_width),
            // Pad bounds slightly so floating-point error never culls a point that covers()
            // accepts.
            Self::Segment {
                from,
                to,
                half_width,
            } => grown(around(&[*from, *to], *half_width)),
            Self::Annulus { center, outer, .. } => {
                grown(around(std::slice::from_ref(center), *outer))
            }
            Self::Box { x, y } => {
                let (left, right) = x.ends();
                let (top, bottom) = y.ends();
                grown((left, top, right, bottom))
            }
        }
    }

    /// Scales and rotates `turn` radians about the origin before translating to `offset`.
    /// A `Box` with non-zero `turn` is converted to a `Polygon` of its corners.
    #[must_use]
    pub fn placed(&self, scale: f32, turn: f32, offset: (f32, f32)) -> Self {
        let (sin, cos) = turn.sin_cos();
        let place = |(x, y): (f32, f32)| {
            let (x, y) = (x * scale, y * scale);
            (
                x.mul_add(cos, -(y * sin)) + offset.0,
                x.mul_add(sin, y * cos) + offset.1,
            )
        };
        match self {
            Self::Polygon(points) => Self::Polygon(points.iter().copied().map(place).collect()),
            Self::Stroke {
                points,
                half_width,
                closed,
            } => Self::Stroke {
                points: points.iter().copied().map(place).collect(),
                half_width: half_width * scale,
                closed: *closed,
            },
            Self::Segment {
                from,
                to,
                half_width,
            } => Self::Segment {
                from: place(*from),
                to: place(*to),
                half_width: half_width * scale,
            },
            Self::Disc { center, radius } => Self::Disc {
                center: place(*center),
                radius: radius * scale,
            },
            Self::Ring {
                center,
                radius,
                half_width,
            } => Self::Ring {
                center: place(*center),
                radius: radius * scale,
                half_width: half_width * scale,
            },
            Self::Annulus {
                center,
                inner,
                outer,
            } => Self::Annulus {
                center: place(*center),
                inner: inner * scale,
                outer: outer * scale,
            },
            Self::Box { x, y } => {
                let (left, right) = x.ends();
                let (top, bottom) = y.ends();
                Self::Polygon(
                    [(left, top), (right, top), (right, bottom), (left, bottom)]
                        .into_iter()
                        .map(place)
                        .collect(),
                )
            }
        }
    }
}

fn grown((left, top, right, bottom): (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let hair = |value: f32| value.abs().max(1.0) * 1e-5;
    (
        left - hair(left),
        top - hair(top),
        right + hair(right),
        bottom + hair(bottom),
    )
}

/// One layer of a mark: what its shapes cover, less what its cuts cover.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layer {
    pub shapes: Vec<Shape>,
    pub cuts: Vec<Shape>,
    /// Whether the layer is written for one quadrant and stands in all four:
    /// a point is measured by how far it lies from both axes, whatever side
    /// of them it is on.
    pub folded: bool,
}

impl Layer {
    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        if self.folded {
            (x.abs(), y.abs())
        } else {
            (x, y)
        }
    }
}

/// The box one shape reaches: left, top, right and bottom.
type Reach = (f32, f32, f32, f32);

/// One layer with the reach of each of its shapes and cuts worked out once.
type Measured = (Layer, Vec<Reach>, Vec<Reach>);

#[derive(Clone, Debug, PartialEq)]
pub struct Figure {
    layers: Vec<Measured>,
    /// Half the width of the mark's own lines, its style's weight taken in:
    /// what a solid shape is outlined with when the style hollows solids.
    line: f32,
}

impl Figure {
    /// The drawing these layers make, its lines `line` to either side.
    #[must_use]
    pub fn new(layers: Vec<Layer>, line: f32) -> Self {
        Self {
            layers: layers
                .into_iter()
                .map(|layer| {
                    let shapes = layer.shapes.iter().map(Shape::bounds).collect();
                    let cuts = layer.cuts.iter().map(Shape::bounds).collect();
                    (layer, shapes, cuts)
                })
                .collect(),
            line,
        }
    }

    pub fn layers(&self) -> impl Iterator<Item = &Layer> {
        self.layers.iter().map(|(layer, ..)| layer)
    }

    /// Half the width of the mark's lines.
    #[must_use]
    pub fn line(&self) -> f32 {
        self.line
    }

    #[must_use]
    pub fn covers(&self, x: f32, y: f32) -> bool {
        let reaches = |reach: &Reach, x: f32, y: f32| {
            x >= reach.0 && y >= reach.1 && x <= reach.2 && y <= reach.3
        };
        self.layers.iter().any(|(layer, shapes, cuts)| {
            let (x, y) = layer.point(x, y);
            layer
                .shapes
                .iter()
                .zip(shapes)
                .any(|(shape, reach)| reaches(reach, x, y) && shape.covers(x, y))
                && !layer
                    .cuts
                    .iter()
                    .zip(cuts)
                    .any(|(cut, reach)| reaches(reach, x, y) && cut.covers(x, y))
        })
    }

    /// How far `(x, y)` lies outside the mark, negative inside it: for a
    /// painter that softens a mark's edge by how far a pixel is from it.
    #[must_use]
    pub fn distance(&self, x: f32, y: f32) -> f32 {
        self.layers
            .iter()
            .map(|(layer, ..)| {
                let (x, y) = layer.point(x, y);
                let inside = layer
                    .shapes
                    .iter()
                    .map(|shape| shape.distance(x, y))
                    .fold(f32::INFINITY, f32::min);
                let taken = layer
                    .cuts
                    .iter()
                    .map(|cut| cut.distance(x, y))
                    .fold(f32::INFINITY, f32::min);
                inside.max(-taken)
            })
            .fold(f32::INFINITY, f32::min)
    }

    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        let mut bounds = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        for (layer, shapes, _) in &self.layers {
            for reach in shapes {
                let (left, top, right, bottom) = if layer.folded {
                    let x = reach.0.abs().max(reach.2.abs());
                    let y = reach.1.abs().max(reach.3.abs());
                    (-x, -y, x, y)
                } else {
                    *reach
                };
                bounds = (
                    bounds.0.min(left),
                    bounds.1.min(top),
                    bounds.2.max(right),
                    bounds.3.max(bottom),
                );
            }
        }
        bounds
    }

    /// The drawing as `style` turns its corners and fills its solids. The
    /// line weight was taken in when it was written; a style that draws
    /// corners and solids as designed leaves every shape exactly as it is.
    #[must_use]
    pub fn restyled(self, style: &Style) -> Self {
        let outline = style.outlines_solids();
        let pen = style.pen();
        if !outline && pen.is_none() {
            return self;
        }
        let line = self.line;
        let layers = self
            .layers
            .into_iter()
            .map(|(layer, ..)| {
                let mut shapes = Vec::new();
                for shape in layer.shapes {
                    let hollowed = if outline {
                        hollowed(shape, line)
                    } else {
                        vec![shape]
                    };
                    for shape in hollowed {
                        match pen {
                            Some(pen) => shapes.extend(penned(shape, pen, line)),
                            None => shapes.push(shape),
                        }
                    }
                }
                Layer { shapes, ..layer }
            })
            .collect();
        Self::new(layers, line)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pen {
    Round,
    /// A square standing square to the axes: square ends and mitred joins.
    Square,
    /// An octagon: ends and joins with their corners cut off.
    Cut,
}

impl Pen {
    /// The pen a style's corners draw with, or none for a style keeping
    /// each mark's own corners.
    #[must_use]
    pub const fn of(corners: Corners) -> Option<Self> {
        match corners {
            Corners::Drawn => None,
            Corners::Round => Some(Self::Round),
            Corners::Square => Some(Self::Square),
            Corners::Cut => Some(Self::Cut),
        }
    }

    fn outline(self, half: f32) -> Vec<(f32, f32)> {
        match self {
            Self::Round => Vec::new(),
            Self::Square => vec![(-half, -half), (half, -half), (half, half), (-half, half)],
            Self::Cut => {
                // A regular octagon whose flat sides stand `half` from its
                // middle, so a cut line is exactly as wide as a round one.
                let reach = half / (std::f32::consts::PI / 8.0).cos();
                (0..8)
                    .map(|corner| {
                        let angle = std::f32::consts::PI / 8.0
                            + corner as f32 * std::f32::consts::FRAC_PI_4;
                        (reach * angle.cos(), reach * angle.sin())
                    })
                    .collect()
            }
        }
    }
}

/// The convex hull of `points`, anticlockwise on the page.
fn hull(mut points: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    points.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let turn = |o: (f32, f32), a: (f32, f32), b: (f32, f32)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut lower: Vec<(f32, f32)> = Vec::new();
    for point in &points {
        while lower.len() >= 2
            && turn(lower[lower.len() - 2], lower[lower.len() - 1], *point) <= 0.0
        {
            lower.pop();
        }
        lower.push(*point);
    }
    let mut upper: Vec<(f32, f32)> = Vec::new();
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

fn swept(from: (f32, f32), to: (f32, f32), half: f32, pen: Pen) -> Shape {
    let corners = pen.outline(half);
    let mut points = Vec::with_capacity(corners.len() * 2);
    for (x, y) in &corners {
        points.push((from.0 + x, from.1 + y));
        points.push((to.0 + x, to.1 + y));
    }
    Shape::Polygon(hull(points))
}

/// A polyline drawn with `pen`: one swept pen per segment, which meet in
/// the pen's own shape at every corner.
fn pen_line(points: &[(f32, f32)], closed: bool, half: f32, pen: Pen) -> Vec<Shape> {
    if pen == Pen::Round {
        return vec![Shape::Stroke {
            points: points.to_vec(),
            half_width: half,
            closed,
        }];
    }
    let mut shapes: Vec<Shape> = points
        .windows(2)
        .map(|pair| swept(pair[0], pair[1], half, pen))
        .collect();
    if let [only] = points {
        shapes.push(swept(*only, *only, half, pen));
    }
    if closed && points.len() > 2 {
        shapes.push(swept(
            *points.last().expect("checked"),
            points[0],
            half,
            pen,
        ));
    }
    shapes
}

fn box_corners(x: Span, y: Span) -> Option<[(f32, f32); 4]> {
    if !(x.is_bounded() && y.is_bounded()) {
        return None;
    }
    let (left, right) = x.ends();
    let (top, bottom) = y.ends();
    Some([(left, top), (right, top), (right, bottom), (left, bottom)])
}

/// One solid shape drawn as an outline `line` to either side of its
/// border, kept inside where it stood, where it is large enough to hold
/// one; lines, and solids too small to be hollow, stay as they are.
fn hollowed(shape: Shape, line: f32) -> Vec<Shape> {
    match shape {
        Shape::Polygon(points) => {
            let (left, top, right, bottom) = Shape::Polygon(points.clone()).bounds();
            if (right - left).min(bottom - top) <= line * 6.0 {
                return vec![Shape::Polygon(points)];
            }
            vec![Shape::Stroke {
                points,
                half_width: line,
                closed: true,
            }]
        }
        Shape::Disc { center, radius } if radius > line * 3.0 => vec![Shape::Ring {
            center,
            radius: radius - line,
            half_width: line,
        }],
        Shape::Box { x, y } => match box_corners(x, y) {
            Some([(left, top), _, (right, bottom), _])
                if (right - left).min(bottom - top) > line * 6.0 =>
            {
                let wall = line * 2.0;
                vec![
                    Shape::Box {
                        x: Span::between(left, right),
                        y: Span::between(top, top + wall),
                    },
                    Shape::Box {
                        x: Span::between(left, right),
                        y: Span::between(bottom - wall, bottom),
                    },
                    Shape::Box {
                        x: Span::between(left, left + wall),
                        y: Span::between(top, bottom),
                    },
                    Shape::Box {
                        x: Span::between(right - wall, right),
                        y: Span::between(top, bottom),
                    },
                ]
            }
            _ => vec![Shape::Box { x, y }],
        },
        other => vec![other],
    }
}

/// Renders `shape` with `pen` for stroke ends/joins, dots, and box corners; `line` is the drawing's
/// half-stroke width, which sets box corner size.
#[must_use]
pub fn penned(shape: Shape, pen: Pen, line: f32) -> Vec<Shape> {
    match shape {
        Shape::Stroke {
            points,
            half_width,
            closed,
        } => pen_line(&points, closed, half_width, pen),
        Shape::Segment {
            from,
            to,
            half_width,
        } => match pen {
            Pen::Round => vec![Shape::Segment {
                from,
                to,
                half_width,
            }],
            _ => vec![swept(from, to, half_width, pen)],
        },
        Shape::Disc { center, radius } => match pen {
            Pen::Round => vec![Shape::Disc { center, radius }],
            _ => vec![swept(center, center, radius, pen)],
        },
        Shape::Ring {
            center,
            radius,
            half_width,
        } => ring_penned(center, radius, half_width, pen),
        Shape::Annulus {
            center,
            inner,
            outer,
        } => ring_penned(center, (inner + outer) / 2.0, (outer - inner) / 2.0, pen),
        Shape::Box { x, y } => match box_corners(x, y) {
            Some(corners) => {
                let [(left, top), _, (right, bottom), _] = corners;
                // The corner a turned box takes: as round or as cut as a line
                // of the mark's own weight would turn it, never more than the
                // box itself can hold.
                let corner = (line * 1.5)
                    .min((right - left) / 2.0)
                    .min((bottom - top) / 2.0);
                match pen {
                    Pen::Square => vec![Shape::Box { x, y }],
                    Pen::Round | Pen::Cut => {
                        let inner = [
                            (left + corner, top + corner),
                            (right - corner, top + corner),
                            (right - corner, bottom - corner),
                            (left + corner, bottom - corner),
                        ];
                        let mut shapes = vec![Shape::Polygon(inner.to_vec())];
                        shapes.extend(pen_line(&inner, true, corner, pen));
                        shapes
                    }
                }
            }
            None => vec![Shape::Box { x, y }],
        },
        Shape::Polygon(points) => vec![Shape::Polygon(points)],
    }
}

fn ring_penned(center: (f32, f32), radius: f32, half_width: f32, pen: Pen) -> Vec<Shape> {
    match pen {
        Pen::Round => vec![Shape::Ring {
            center,
            radius,
            half_width,
        }],
        Pen::Square => {
            let path = vec![
                (center.0 - radius, center.1 - radius),
                (center.0 + radius, center.1 - radius),
                (center.0 + radius, center.1 + radius),
                (center.0 - radius, center.1 + radius),
            ];
            pen_line(&path, true, half_width, pen)
        }
        Pen::Cut => {
            let reach = radius / (std::f32::consts::PI / 8.0).cos();
            let path: Vec<(f32, f32)> = (0..8)
                .map(|corner| {
                    let angle =
                        std::f32::consts::PI / 8.0 + corner as f32 * std::f32::consts::FRAC_PI_4;
                    (
                        center.0 + reach * angle.cos(),
                        center.1 + reach * angle.sin(),
                    )
                })
                .collect();
            pen_line(&path, true, half_width, pen)
        }
    }
}

/// Writes one mark's figure under a style: the style's weight is taken into
/// every line as it is written, so a mark's own arithmetic decides where
/// each line stands and the style only how heavy it is.
#[derive(Debug)]
pub struct Ink {
    layers: Vec<Layer>,
    weight: f32,
    line: f32,
    cutting: bool,
}

impl Ink {
    /// An empty drawing whose lines are designed `line` to either side,
    /// written under `style`.
    #[must_use]
    pub fn new(style: &Style, line: f32) -> Self {
        Self {
            layers: vec![Layer::default()],
            weight: style.weight(),
            line: line * style.weight(),
            cutting: false,
        }
    }

    #[must_use]
    pub fn weight(&self) -> f32 {
        self.weight
    }

    #[must_use]
    pub fn weighed(&self, half_width: f32) -> f32 {
        half_width * self.weight
    }

    /// Starts a new layer: what follows is not taken out by the cuts written
    /// so far.
    pub fn layer(&mut self) -> &mut Self {
        self.layers.push(Layer::default());
        self
    }

    /// Starts a new layer written for one quadrant that stands in all four.
    pub fn folded_layer(&mut self) -> &mut Self {
        self.layers.push(Layer {
            folded: true,
            ..Layer::default()
        });
        self
    }

    /// Takes everything `draw` writes out of the layer being written.
    pub fn cut(&mut self, draw: impl FnOnce(&mut Self)) -> &mut Self {
        let before = self.cutting;
        self.cutting = true;
        draw(self);
        self.cutting = before;
        self
    }

    /// Adds one shape as it is, without weighing it.
    pub fn shape(&mut self, shape: Shape) -> &mut Self {
        let layer = self.layers.last_mut().expect("an ink always has a layer");
        if self.cutting {
            layer.cuts.push(shape);
        } else {
            layer.shapes.push(shape);
        }
        self
    }

    pub fn stroke(&mut self, points: &[(f32, f32)], half_width: f32) -> &mut Self {
        let half_width = self.weighed(half_width);
        self.shape(Shape::Stroke {
            points: points.to_vec(),
            half_width,
            closed: false,
        })
    }

    pub fn closed_stroke(&mut self, points: &[(f32, f32)], half_width: f32) -> &mut Self {
        let half_width = self.weighed(half_width);
        self.shape(Shape::Stroke {
            points: points.to_vec(),
            half_width,
            closed: true,
        })
    }

    pub fn segment(&mut self, from: (f32, f32), to: (f32, f32), half_width: f32) -> &mut Self {
        let half_width = self.weighed(half_width);
        self.shape(Shape::Segment {
            from,
            to,
            half_width,
        })
    }

    pub fn polygon(&mut self, points: &[(f32, f32)]) -> &mut Self {
        self.shape(Shape::Polygon(points.to_vec()))
    }

    /// Rounding is part of the shape rather than a stroke, so style weight must not scale it.
    pub fn rounded_solid(&mut self, points: &[(f32, f32)], rounding: f32) -> &mut Self {
        self.polygon(points).shape(Shape::Stroke {
            points: points.to_vec(),
            half_width: rounding,
            closed: true,
        })
    }

    pub fn disc(&mut self, center: (f32, f32), radius: f32) -> &mut Self {
        self.shape(Shape::Disc { center, radius })
    }

    /// The band between two circles about `center`, a line of the mark: the
    /// style's weight widens it about its middle.
    pub fn annulus(&mut self, center: (f32, f32), inner: f32, outer: f32) -> &mut Self {
        let grow = (self.weight - 1.0) * (outer - inner) / 2.0;
        self.shape(Shape::Annulus {
            center,
            inner: inner - grow,
            outer: outer + grow,
        })
    }

    pub fn solid_box(&mut self, x: Span, y: Span) -> &mut Self {
        self.shape(Shape::Box { x, y })
    }

    #[must_use]
    pub fn figure(self) -> Figure {
        Figure::new(self.layers, self.line)
    }
}
