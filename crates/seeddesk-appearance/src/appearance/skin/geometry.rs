//! CPU-side shaped-box evaluator matching the compositor shader (`scene_primitives::reference`):
//! edge sits inside the outline, glow/shadow uses Gaussian sigma = blur/3, and coordinates are
//! logical pixels with AA width equal to one device pixel.

use super::super::icon_set::ink::{polygon_border_distance, polygon_covers};
use super::super::theme::Color;
use super::{Area, Corner, Corners, Fill, Glow, Point, Shaped};

/// A box whose sides need not lie on whole logical pixels, as a glow's
/// silhouette grown by its spread does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bounds {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Bounds {
    #[must_use]
    pub fn of(area: Area) -> Self {
        Self {
            left: area.x as f32,
            top: area.y as f32,
            right: area.right() as f32,
            bottom: area.bottom() as f32,
        }
    }

    #[must_use]
    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    #[must_use]
    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    #[must_use]
    pub fn grown(self, by: f32) -> Self {
        Self {
            left: self.left - by,
            top: self.top - by,
            right: self.right + by,
            bottom: self.bottom + by,
        }
    }

    #[must_use]
    pub fn moved(self, offset: [f32; 2]) -> Self {
        Self {
            left: self.left + offset[0],
            top: self.top + offset[1],
            right: self.right + offset[0],
            bottom: self.bottom + offset[1],
        }
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

/// Signed distance from `point` to `bounds` outline (negative inside); corner sizes clamp to half
/// the shorter side so oversized corners form a pill instead of folding over themselves.
#[must_use]
pub fn distance(bounds: Bounds, corners: &Corners, point: Point) -> f32 {
    let (half_width, half_height) = (bounds.width() / 2.0, bounds.height() / 2.0);
    let local = (
        point.x - (bounds.left + half_width),
        point.y - (bounds.top + half_height),
    );
    // Clockwise from the top left, as `Corners` lists them.
    let corner = match (local.0 >= 0.0, local.1 >= 0.0) {
        (false, false) => 0,
        (true, false) => 1,
        (true, true) => 2,
        (false, true) => 3,
    };
    let outside = (local.0.abs() - half_width, local.1.abs() - half_height);
    let square = outside.0.max(0.0).hypot(outside.1.max(0.0)) + outside.0.max(outside.1).min(0.0);
    let reach = half_width.min(half_height);
    match corners.0[corner] {
        Corner::Square => square,
        Corner::Round(radius) => {
            let radius = radius.clamp(0.0, reach);
            let inner = (outside.0 + radius, outside.1 + radius);
            inner.0.max(0.0).hypot(inner.1.max(0.0)) + inner.0.max(inner.1).min(0.0) - radius
        }
        Corner::Cut(cut) => {
            let cut = cut.clamp(0.0, reach);
            square.max((outside.0 + outside.1 + cut) / std::f32::consts::SQRT_2)
        }
        Corner::Scoop(scoop) => {
            let scoop = scoop.clamp(0.0, reach);
            if scoop <= 0.0 {
                square
            } else if outside.0 <= 0.0 && outside.1 <= 0.0 {
                square.max(scoop - outside.0.hypot(outside.1))
            } else if outside.0 <= -scoop || outside.1 <= -scoop {
                square
            } else {
                (outside.0 + scoop)
                    .hypot(outside.1)
                    .min(outside.0.hypot(outside.1 + scoop))
            }
        }
    }
}

/// The whole pixels a polygon reaches inside `[left, top, right, bottom]`, or nothing for one that
/// is no polygon, lies outside, or has a corner at no real place.
#[must_use]
pub fn polygon_bounds(points: &[Point], within: [f32; 4]) -> Option<[i32; 4]> {
    if points.len() < 3 || points.iter().any(|p| !(p.x.is_finite() && p.y.is_finite())) {
        return None;
    }
    let least = |of: fn(&Point) -> f32| points.iter().map(of).fold(f32::INFINITY, f32::min);
    let most = |of: fn(&Point) -> f32| points.iter().map(of).fold(f32::NEG_INFINITY, f32::max);
    let bounds = [
        least(|p| p.x).max(within[0]).floor() as i32,
        least(|p| p.y).max(within[1]).floor() as i32,
        most(|p| p.x).min(within[2]).ceil() as i32,
        most(|p| p.y).min(within[3]).ceil() as i32,
    ];
    (bounds[0] < bounds[2] && bounds[1] < bounds[3]).then_some(bounds)
}

/// Signed distance from `point` to the outline of a polygon (negative inside by the even-odd rule).
#[must_use]
pub fn polygon_distance(corners: &[(f32, f32)], point: Point) -> f32 {
    if corners.is_empty() {
        return f32::INFINITY;
    }
    let border = polygon_border_distance(corners, point.x, point.y);
    if polygon_covers(corners, point.x, point.y) {
        -border
    } else {
        border
    }
}

/// How much of a pixel `pixel` logical pixels wide a shape covers, from the
/// signed distance between its outline and the pixel's centre: a centre
/// half a pixel inside is covered whole, one half a pixel outside not at all.
#[must_use]
pub fn coverage(distance: f32, pixel: f32) -> f32 {
    (0.5 - distance / pixel.max(f32::MIN_POSITIVE)).clamp(0.0, 1.0)
}

fn channels(color: Color) -> [f32; 4] {
    color.to_rgba().map(|channel| f32::from(channel) / 255.0)
}

fn mix(from: [f32; 4], to: [f32; 4], fraction: f32) -> [f32; 4] {
    std::array::from_fn(|index| from[index] + (to[index] - from[index]) * fraction)
}

impl Fill {
    /// The colour this fill has at `point` of a box covering `bounds`, as
    /// straight red, green, blue and opacity between nothing and one.
    #[must_use]
    pub fn at(&self, bounds: Bounds, point: Point) -> [f32; 4] {
        let across = [
            (point.x - bounds.left) / bounds.width().max(f32::MIN_POSITIVE),
            (point.y - bounds.top) / bounds.height().max(f32::MIN_POSITIVE),
        ];
        match *self {
            Self::Solid(color) => channels(color),
            Self::Linear { from, to, colors } => {
                let along = [to[0] - from[0], to[1] - from[1]];
                let length = along[0] * along[0] + along[1] * along[1];
                let fraction = if length > 0.0 {
                    ((across[0] - from[0]) * along[0] + (across[1] - from[1]) * along[1]) / length
                } else {
                    0.0
                };
                mix(
                    channels(colors[0]),
                    channels(colors[1]),
                    fraction.clamp(0.0, 1.0),
                )
            }
            Self::Radial {
                center,
                radius,
                colors,
            } => {
                let reach = (across[0] - center[0]).hypot(across[1] - center[1]);
                let fraction = if radius > 0.0 { reach / radius } else { 1.0 };
                mix(
                    channels(colors[0]),
                    channels(colors[1]),
                    fraction.clamp(0.0, 1.0),
                )
            }
        }
    }
}

impl Glow {
    /// Glow opacity (0..1) at `point`: 1.0 inside the offset+spread silhouette, falling off outside
    /// as a Gaussian with sigma = blur/3 (clamped to >= `pixel`).
    #[must_use]
    pub fn strength(&self, bounds: Bounds, corners: &Corners, point: Point, pixel: f32) -> f32 {
        let moved = Point::new(point.x - self.offset[0], point.y - self.offset[1]);
        let outside = (distance(bounds, corners, moved) - self.spread).max(0.0);
        let deviation = self.blur.max(pixel) / 3.0;
        (-0.5 * (outside / deviation).powi(2)).exp()
    }

    /// The box past which this glow, cast by a box covering `bounds`, no
    /// longer shows: three deviations past its silhouette, where it has
    /// faded to about one part in ninety.
    #[must_use]
    pub fn reach(&self, bounds: Bounds, pixel: f32) -> Bounds {
        bounds
            .moved(self.offset)
            .grown(self.spread.max(0.0) + self.blur.max(pixel))
    }
}

impl Shaped {
    /// The box past which nothing of this one is drawn: its own, and its
    /// glow's reach, with a pixel round both for the smoothed edge.
    #[must_use]
    pub fn reach(&self, pixel: f32) -> Bounds {
        let own = Bounds::of(self.area);
        self.glow
            .map_or(own, |glow| own.union(glow.reach(own, pixel)))
            .grown(pixel)
    }

    /// Straight [0..1] RGBA at `point` (AA width = `pixel`): composites glow underneath, then fill
    /// and inner edge sharing the silhouette coverage so no seam bleeds through.
    #[must_use]
    pub fn at(&self, point: Point, pixel: f32) -> [f32; 4] {
        let bounds = Bounds::of(self.area);
        let outline = distance(bounds, &self.corners, point);
        let body = coverage(outline, pixel);
        let (inner, edge) = match self.edge {
            Some(edge) if edge.width > 0.0 => {
                (coverage(outline + edge.width, pixel), channels(edge.color))
            }
            _ => (body, [0.0; 4]),
        };
        let fill = if inner > 0.0 {
            self.fill.at(bounds, point)
        } else {
            [0.0; 4]
        };
        let fill_share = fill[3] * inner;
        let edge_share = edge[3] * (body - inner).max(0.0);
        // Premultiplied, the fill and the edge simply add up.
        let mut drawn: [f32; 4] = std::array::from_fn(|index| {
            if index == 3 {
                fill_share + edge_share
            } else {
                fill[index] * fill_share + edge[index] * edge_share
            }
        });
        if let Some(glow) = self.glow {
            let color = channels(glow.color);
            let shown = color[3] * glow.strength(bounds, &self.corners, point, pixel);
            let under = 1.0 - drawn[3];
            for index in 0..3 {
                drawn[index] += color[index] * shown * under;
            }
            drawn[3] += shown * under;
        }
        if drawn[3] <= 0.0 {
            return [0.0; 4];
        }
        [
            drawn[0] / drawn[3],
            drawn[1] / drawn[3],
            drawn[2] / drawn[3],
            drawn[3].min(1.0),
        ]
    }

    /// Returns the single radius when all corners are equal and Round/Square, fill is solid, and
    /// there is no glow—identifying boxes painters can draw with native rounded rectangles.
    #[must_use]
    pub fn uniform_radius(&self) -> Option<f32> {
        if self.glow.is_some() || self.fill.solid().is_none() {
            return None;
        }
        let first = self.corners.0[0];
        if self.corners.0.iter().any(|corner| *corner != first) {
            return None;
        }
        match first {
            Corner::Square => Some(0.0),
            Corner::Round(radius) => Some(radius.max(0.0)),
            Corner::Cut(size) | Corner::Scoop(size) if size <= 0.0 => Some(0.0),
            Corner::Cut(_) | Corner::Scoop(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Edge;
    use super::*;

    fn area() -> Area {
        Area::new(10, 20, 40, 20)
    }

    fn inside(shaped: &Shaped, x: f32, y: f32) -> bool {
        shaped.at(Point::new(x, y), 1.0)[3] > 0.5
    }

    #[test]
    fn a_square_box_is_measured_to_its_nearest_side() {
        let bounds = Bounds::of(area());
        let square = Corners::SQUARE;
        assert_eq!(distance(bounds, &square, Point::new(30.0, 30.0)), -10.0);
        assert_eq!(distance(bounds, &square, Point::new(5.0, 30.0)), 5.0);
        assert_eq!(distance(bounds, &square, Point::new(7.0, 16.0)), 5.0);
    }

    #[test]
    fn each_corner_is_cut_or_rounded_on_its_own() {
        let shaped = Shaped {
            corners: Corners([
                Corner::Cut(8.0),
                Corner::Round(8.0),
                Corner::Square,
                Corner::Round(0.0),
            ]),
            ..Shaped::plain(area(), Color::rgb(200, 100, 50))
        };
        assert!(!inside(&shaped, 11.5, 21.5));
        assert!(inside(&shaped, 48.5, 38.5));
        // The cut is a straight line: a point on the diagonal past it is
        // inside, and the round corner keeps less of the box than the cut
        // would at the same depth along the sides.
        assert!(inside(&shaped, 15.5, 24.5));
        assert!(!inside(&shaped, 48.5, 21.0));
        assert!(inside(&shaped, 44.0, 22.0));
        let pill = Corners::all(Corner::Round(100.0));
        let bounds = Bounds::of(area());
        assert!((distance(bounds, &pill, Point::new(10.0, 30.0))).abs() < 1e-4);
        // A concave scoop carves an inward quarter-circle from the corner while
        // keeping the box's straight edges and exact Euclidean exterior distance.
        let scooped = Shaped {
            corners: Corners::all(Corner::Scoop(8.0)),
            ..Shaped::plain(area(), Color::rgb(200, 100, 50))
        };
        assert!(!inside(&scooped, 12.0, 22.0));
        // Along the diagonal (dx=5, dy=5 -> dist 7.07 < 8) it is carved out,
        // whereas past the concave arc (dx=6, dy=6 -> dist 8.49 > 8) it is inside.
        assert!(!inside(&scooped, 15.0, 25.0));
        assert!(inside(&scooped, 16.5, 26.5));
        assert!(inside(&scooped, 30.0, 21.0));
        assert_eq!(scooped.uniform_radius(), None);
    }

    #[test]
    fn a_gradient_runs_from_its_first_colour_to_its_second_across_its_box() {
        let bounds = Bounds::of(Area::new(0, 0, 100, 10));
        let fill = Fill::Linear {
            from: [0.0, 0.0],
            to: [1.0, 0.0],
            colors: [Color::rgb(0, 0, 0), Color::rgb(255, 255, 255)],
        };
        assert_eq!(fill.at(bounds, Point::new(0.0, 5.0))[0], 0.0);
        assert!((fill.at(bounds, Point::new(50.0, 5.0))[0] - 0.5).abs() < 1e-6);
        assert_eq!(fill.at(bounds, Point::new(150.0, 5.0))[0], 1.0);
        let radial = Fill::Radial {
            center: [0.5, 0.5],
            radius: 0.5,
            colors: [Color::rgb(255, 0, 0), Color::rgba(255, 0, 0, 0)],
        };
        assert_eq!(radial.at(bounds, Point::new(50.0, 5.0))[3], 1.0);
        assert_eq!(radial.at(bounds, Point::new(100.0, 5.0))[3], 0.0);
    }

    #[test]
    fn an_edge_and_its_fill_share_the_silhouette_and_a_glow_fades_outside_it() {
        let shaped = Shaped {
            edge: Some(Edge::new(2.0, Color::rgb(0, 0, 255))),
            glow: Some(Glow {
                offset: [0.0, 3.0],
                blur: 6.0,
                spread: 0.0,
                color: Color::rgba(0, 0, 0, 255),
            }),
            ..Shaped::plain(area(), Color::rgb(255, 0, 0))
        };
        assert_eq!(shaped.at(Point::new(30.0, 30.0), 1.0), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(shaped.at(Point::new(10.5, 30.0), 1.0), [0.0, 0.0, 1.0, 1.0]);
        let below = shaped.at(Point::new(30.0, 42.0), 1.0)[3];
        let above = shaped.at(Point::new(30.0, 18.0), 1.0)[3];
        let far = shaped.at(Point::new(30.0, 50.0), 1.0)[3];
        assert!(below > above && above > 0.0 && far < below);
        let reach = shaped.reach(1.0);
        assert!(reach.bottom >= 40.0 + 3.0 + 6.0 && reach.top <= 20.0 - 1.0);
        assert_eq!(shaped.uniform_radius(), None);
        assert_eq!(
            Shaped {
                corners: Corners::all(Corner::Round(6.0)),
                ..Shaped::plain(area(), Color::rgb(1, 2, 3))
            }
            .uniform_radius(),
            Some(6.0)
        );
    }
}
