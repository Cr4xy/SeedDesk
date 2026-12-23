//! Unified `Painter` interface across desktop scene, app canvas, and Mutator (CPU and GPU). Skins
//! emit logical-pixel geometry and raw theme colors; pixel snapping, blending, font selection, and
//! high-contrast ink mapping stay in each `Painter` impl.

use super::super::theme::{Color, CornerStyle, FaceRole, Shadow, Shape, TextStyle};
use super::super::{metric, Ink};
use super::geometry::polygon_bounds;
use super::{Kind, Look, State};

/// A box in logical pixels, the unit every surface lays itself out in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Area {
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
        self.x.saturating_add(self.width)
    }

    #[must_use]
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    #[must_use]
    pub fn inset(self, by: i32) -> Self {
        Self {
            x: self.x.saturating_add(by),
            y: self.y.saturating_add(by),
            width: self.width.saturating_sub(by.saturating_mul(2)).max(0),
            height: self.height.saturating_sub(by.saturating_mul(2)).max(0),
        }
    }

    /// Four inner edge bands of depth `thickness` in SeedDesk's historical order (top and bottom
    /// across full width, then left and right down full height, overlapping at corners).
    #[must_use]
    pub fn edges(self, thickness: i32) -> [Self; 4] {
        [
            Self {
                height: thickness,
                ..self
            },
            Self {
                y: self.bottom() - thickness,
                height: thickness,
                ..self
            },
            Self {
                width: thickness,
                ..self
            },
            Self {
                x: self.right() - thickness,
                width: thickness,
                ..self
            },
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Corner {
    #[default]
    Square,
    /// A quarter circle of this radius, in logical pixels.
    Round(f32),
    /// One straight cut across the corner, this far along each side.
    Cut(f32),
    /// A concave quarter-circle carved inward from the corner, this far along
    /// each side.
    Scoop(f32),
}

impl Corner {
    /// Whether the corner is square whatever it is called: one of no size
    /// is no corner.
    #[must_use]
    pub fn is_square(self) -> bool {
        match self {
            Self::Square => true,
            Self::Round(size) | Self::Cut(size) | Self::Scoop(size) => size <= 0.0,
        }
    }

    #[must_use]
    pub fn size(self) -> f32 {
        match self {
            Self::Square => 0.0,
            Self::Round(size) | Self::Cut(size) | Self::Scoop(size) => size.max(0.0),
        }
    }

    /// Maps `radius` (logical pixels) to a themed `Corner`: full radius for Round, or scaled by
    /// `shape.cut_percent` for Cut/Scoop, keeping shell, apps, and Mutator aligned.
    #[must_use]
    pub fn themed(shape: &Shape, radius: f32) -> Self {
        if radius <= 0.0 {
            return Self::Square;
        }
        match shape.corners {
            CornerStyle::Round => Self::Round(radius),
            CornerStyle::Cut => Self::Cut(radius * shape.cut_fraction()),
            CornerStyle::Scoop => Self::Scoop(radius * shape.cut_fraction()),
            CornerStyle::Square => Self::Square,
        }
    }
}

/// A box's four corners, clockwise from the top left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Corners(pub [Corner; 4]);

impl Corners {
    pub const SQUARE: Self = Self([Corner::Square; 4]);

    #[must_use]
    pub const fn all(corner: Corner) -> Self {
        Self([corner; 4])
    }

    /// Every corner reaching `radius` logical pixels at the designed text
    /// size, scaled to the person's, as `shape` draws its corners
    /// ([`Corner::themed`]).
    #[must_use]
    pub fn themed(shape: &Shape, radius: i32) -> Self {
        if radius <= 0 {
            return Self::SQUARE;
        }
        Self::all(Corner::themed(shape, metric(radius) as f32))
    }

    #[must_use]
    pub fn is_square(&self) -> bool {
        self.0.iter().all(|corner| corner.is_square())
    }

    /// Keeps corners where `kept` ([TL, TR, BR, BL]) is true and squares the rest, for boxes
    /// meeting an edge flush (such as a screen-foot bar).
    #[must_use]
    pub fn only(self, kept: [bool; 4]) -> Self {
        let mut corners = self.0;
        for (corner, kept) in corners.iter_mut().zip(kept) {
            if !kept {
                *corner = Corner::Square;
            }
        }
        Self(corners)
    }
}

/// Gradient geometry uses [0, 1] fractions of the box ([0, 0] top-left to [1, 1] bottom-right).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fill {
    Solid(Color),
    Linear {
        from: [f32; 2],
        to: [f32; 2],
        colors: [Color; 2],
    },
    Radial {
        center: [f32; 2],
        radius: f32,
        colors: [Color; 2],
    },
}

impl Fill {
    #[must_use]
    pub const fn solid(&self) -> Option<Color> {
        match self {
            Self::Solid(color) => Some(*color),
            Self::Linear { .. } | Self::Radial { .. } => None,
        }
    }
}

/// The line drawn just inside a shaped box's outline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edge {
    pub width: f32,
    pub color: Color,
}

impl Edge {
    #[must_use]
    pub const fn new(width: f32, color: Color) -> Self {
        Self { width, color }
    }
}

/// A shadow under, or a glow around, a box: its silhouette moved by
/// `offset`, grown by `spread`, and faded out over `blur`, all in logical
/// pixels. A glow is a shadow that does not move and is not dark.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glow {
    pub offset: [f32; 2],
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

impl Glow {
    /// What a theme's shadow casts at the person's text size, or nothing
    /// for a shadow nobody could see.
    #[must_use]
    pub fn of(shadow: Shadow) -> Option<Self> {
        if shadow.color.alpha() == 0 {
            return None;
        }
        let length = |value: i32| metric(value) as f32;
        Some(Self {
            offset: [length(shadow.offset[0]), length(shadow.offset[1])],
            blur: length(shadow.blur).max(0.0),
            spread: length(shadow.spread),
            color: shadow.color,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shaped {
    pub area: Area,
    pub corners: Corners,
    pub fill: Fill,
    pub edge: Option<Edge>,
    pub glow: Option<Glow>,
}

impl Shaped {
    #[must_use]
    pub const fn plain(area: Area, color: Color) -> Self {
        Self {
            area,
            corners: Corners::SQUARE,
            fill: Fill::Solid(color),
            edge: None,
            glow: None,
        }
    }

    /// Whether the box is nothing but rectangles of solid colour: square,
    /// solid, with an edge of whole pixels and casting nothing. Every
    /// painter can draw such a box exactly with fills alone.
    #[must_use]
    pub fn is_plain(&self) -> bool {
        self.corners.is_square()
            && self.fill.solid().is_some()
            && self.glow.is_none()
            && self
                .edge
                .is_none_or(|edge| edge.width.fract() == 0.0 && edge.width >= 0.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

/// Single-line text spec; painters vertically center the line's height in the target box and
/// truncate overflow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Text<'a> {
    pub text: &'a str,
    pub style: TextStyle,
    pub color: Color,
    pub align: Align,
    /// Selects the surface font role (`FaceRole::Interface` for labels, `FaceRole::Heading` for
    /// title bars/dialogs), resolved by each painter.
    pub face: FaceRole,
}

/// A picture, as straight (not premultiplied) RGBA rows from top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [u8],
}

/// A mark a skin draws inside a control: a member of the icon set, which
/// every painter draws in the box it is given, in the colour it is given,
/// the way the theme says the set is drawn (`appearance::icon_set`).
pub use super::super::icon_set::Icon;

/// Control sub-part for subsequent `Painter` calls (sticky until changed); used by the desktop
/// scene for `Ground` pointer hit-testing and by high-contrast mode for ink mapping (ignored
/// otherwise).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Part {
    /// What the control stands on and a press on it lands on: a panel's
    /// plate, a button's face, a bar.
    #[default]
    Ground,
    /// A fill saying what state the control is in, laid over its ground: a
    /// lit row, a pressed button, a track's filled length.
    State,
    /// An outline, a hairline, a separator, a focus ring.
    Edge,
    /// A mark: a check, an arrow, a title bar's glyph, a slider's thumb.
    Mark,
    Label,
}

impl Part {
    #[must_use]
    pub const fn ink(self) -> Ink {
        match self {
            Self::Ground | Self::State => Ink::Fill,
            Self::Edge | Self::Mark => Ink::Edge,
            Self::Label => Ink::Text,
        }
    }
}

/// Surface-agnostic skin drawing trait: geometry is in logical pixels, colors are straight
/// (un-premultiplied), and operations composite in call order.
pub trait Painter {
    fn part(&mut self, part: Part) {
        let _ = part;
    }

    /// Units per logical pixel; scale skin-generated lengths by this, but keep Look widths,
    /// corners, and glows in logical pixels.
    fn unit(&self) -> i32 {
        1
    }

    /// Device pixels along one logical pixel of the display or buffer drawn on: what a skin weighs
    /// the cost of a slope or a shadow by.
    fn density(&self) -> f32 {
        1.0
    }

    fn fill(&mut self, area: Area, color: Color);

    /// Draws a shaped box: its glow or shadow, then its fill, then the line
    /// just inside its outline.
    fn shaped(&mut self, shaped: &Shaped);

    fn stroke(&mut self, from: Point, to: Point, width: f32, color: Color);

    /// Fills a polygon, its first and last points joined, inside by the even-odd rule. Painters
    /// smooth its sides; one that does not say how fills it row by row.
    fn polygon(&mut self, points: &[Point], color: Color) {
        let unit = self.unit().max(1);
        for strip in polygon_rows(points, unit) {
            self.fill(strip, color);
        }
    }

    fn text(&mut self, area: Area, text: &Text<'_>);

    /// Draws a picture stretched over `area`.
    fn image(&mut self, area: Area, image: &Image<'_>);

    /// Draws a mark centred in `area`.
    fn icon(&mut self, area: Area, icon: Icon, color: Color);

    fn gradient(&mut self, area: Area, corners: Corners, fill: Fill) {
        self.shaped(&Shaped {
            area,
            corners,
            fill,
            edge: None,
            glow: None,
        });
    }

    fn glow(&mut self, area: Area, corners: Corners, glow: Glow) {
        self.shaped(&Shaped {
            area,
            corners,
            fill: Fill::Solid(Color::TRANSPARENT),
            edge: None,
            glow: Some(glow),
        });
    }

    /// Frosted glass: blurs what lies behind `area` by `blur` logical pixels then lays `tint`
    /// inside its corners; painters without background access draw `tint` alone.
    fn backdrop(&mut self, area: Area, corners: Corners, blur: f32, tint: Color) {
        let _ = blur;
        self.shaped(&Shaped {
            corners,
            ..Shaped::plain(area, tint)
        });
    }

    fn outline(&mut self, area: Area, thickness: i32, color: Color) {
        for band in area.edges(thickness) {
            self.fill(band, color);
        }
    }

    /// Keeps every shadow and glow from here on off `inner`, until it is called with nothing: a
    /// ring's art may be lit by its theme, and what the ring surrounds is somebody else's. Only the
    /// desktop draws rings round anything, so a painter that never does need not cut.
    fn cast_outside(&mut self, inner: Option<Area>) {
        let _ = inner;
    }

    /// Queries the animated `Look` for a control at `area` in `state`: painters easing faces with
    /// `motion::Faces` return an interpolated face, while others return `*look` unchanged.
    fn settle(&mut self, kind: Kind, area: Area, look: &Look, state: State) -> Look {
        let _ = (kind, area, state);
        *look
    }

    /// Records a dialog plate so the desktop can disable unapproved theme overlays over it.
    fn dialog_plate(&mut self, area: Area) {
        let _ = area;
    }
}

/// The most rows a polygon is cut into; a taller one gets deeper rows.
const MAX_POLYGON_ROWS: i32 = 64;

/// A polygon as level strips of whole logical pixels, each as wide as the polygon is at its middle.
fn polygon_rows(points: &[Point], unit: i32) -> impl Iterator<Item = Area> + '_ {
    let (first, last) = polygon_bounds(points, [f32::MIN, f32::MIN, f32::MAX, f32::MAX])
        .map_or((0, 0), |[_, top, _, bottom]| (top, bottom));
    let height = last.saturating_sub(first);
    let rows = height / unit + i32::from(height % unit > 0);
    let depth = (rows / MAX_POLYGON_ROWS + i32::from(rows % MAX_POLYGON_ROWS > 0))
        .max(1)
        .saturating_mul(unit);
    (first..last).step_by(depth as usize).flat_map(move |y| {
        let middle = y as f32 + depth as f32 / 2.0;
        let mut crossings: Vec<f32> = points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .filter(|(from, to)| (from.y > middle) != (to.y > middle))
            .map(|(from, to)| from.x + (to.x - from.x) * (middle - from.y) / (to.y - from.y))
            .collect();
        crossings.sort_by(f32::total_cmp);
        let height = depth.min(last.saturating_sub(y));
        let spans: Vec<Area> = crossings
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                let [left, right] = pair.map(|x| x.round() as i32);
                Area::new(left, y, right.saturating_sub(left), height)
            })
            .filter(|area| !area.is_empty())
            .collect();
        spans
    })
}
