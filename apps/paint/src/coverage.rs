//! How much of each pixel one stroke covers, gathered before any of it is drawn: composed once via
//! [`crate::image::Image::compose`] from the pre-stroke picture, because drawing segments one by
//! one would harden edges and darken self-intersections.
//! The mask is kept in square tiles made where something is laid, so a press on a large picture
//! clears no buffer the size of that picture.

use crate::geom::{distance_to_rounded_box, nearest_on_segment, Rect};
use crate::image::{
    disc, feathered, half_of, path_bounds, reserve, rounding_within, segment_bounds, Storage,
};
use crate::messages::Notice;

/// How many pixels one side of a tile has.
const SIDE: usize = 64;
type Tile = [u8; SIDE * SIDE];

/// The most any of what was laid covers each pixel, out of 255.
#[derive(Clone, Debug)]
pub struct Coverage {
    /// Where in the picture this mask lies. A stroke's own mask covers the
    /// whole picture; the one for the piece that still reaches the pointer
    /// covers only that piece, and is thrown away on the next step.
    area: Rect,
    /// How many tiles stand beside each other.
    across: usize,
    /// For each tile one more than its place in `tiles`, or nought while
    /// nothing was laid there.
    places: Vec<u32>,
    tiles: Vec<Tile>,
}

/// The pixels of one tile that some area reaches: which tile, the pixel its corner stands on
/// within the mask, and the rows and columns of it.
struct Part {
    tile: usize,
    corner: (usize, usize),
    rows: std::ops::Range<usize>,
    columns: std::ops::Range<usize>,
}

impl Coverage {
    pub fn over(area: Rect) -> Result<Self, Notice> {
        let tiles = |length: i32| usize::try_from(length.max(0)).unwrap_or(0).div_ceil(SIDE);
        let across = tiles(area.width);
        let count = across
            .checked_mul(tiles(area.height))
            .filter(|count| u32::try_from(*count).is_ok())
            .unwrap_or(usize::MAX);
        let mut places = Vec::new();
        reserve(&mut places, count, Storage::Mask, (area.width, area.height))?;
        places.resize(count, 0);
        Ok(Self {
            area,
            across,
            places,
            tiles: Vec::new(),
        })
    }

    #[cfg(test)]
    pub fn of_feathered_path(points: &[(f64, f64)], radius: f64, feather: f64) -> Self {
        let mut mask = Self::over(path_bounds(points, radius)).expect("memory for a test mask");
        mask.lay_feathered(points, radius, feather)
            .expect("memory for a test mask");
        mask
    }

    /// Combines separate paths (such as dashes of one broken line) into one mask so translucent
    /// overlaps do not darken; allocates only inside `clip` even when paths extend past it.
    pub fn of_paths(
        paths: &[Vec<(f64, f64)>],
        radius: f64,
        feather: f64,
        clip: Rect,
    ) -> Result<Self, Notice> {
        let area = paths.iter().fold(Rect::default(), |area, path| {
            area.union(path_bounds(path, radius))
        });
        let mut mask = Self::over(area.intersect(clip))?;
        for path in paths {
            if path_bounds(path, radius).intersect(mask.area).is_empty() {
                continue;
            }
            mask.lay_feathered(path, radius, feather)?;
        }
        Ok(mask)
    }

    /// Softened path mask that also fades 1-to-0 by nearest-point distance along the full path
    /// (following bends), allocating only inside `clip`; zero-length paths are laid whole.
    pub fn of_fading_path(
        points: &[(f64, f64)],
        radius: f64,
        feather: f64,
        clip: Rect,
    ) -> Result<Self, Notice> {
        let mut mask = Self::over(path_bounds(points, radius).intersect(clip))?;
        mask.lay_path(points, radius, feather, true)?;
        Ok(mask)
    }

    pub const fn area(&self) -> Rect {
        self.area
    }

    /// How many pixels there is room to cover in the tiles made so far.
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        std::mem::size_of_val(self.tiles.as_slice())
    }

    #[cfg(test)]
    pub fn at(&self, x: i32, y: i32) -> u8 {
        let mut covered = [0];
        self.raise_row(y, x, &mut covered);
        covered[0]
    }

    /// Raise each of `covered`, one pixel each from `left` on along row `y`, to what this mask
    /// covers of it. Answers whether anything was laid near there at all.
    pub fn raise_row(&self, y: i32, left: i32, covered: &mut [u8]) -> bool {
        let wanted = Rect::new(left, y, i32::try_from(covered.len()).unwrap_or(i32::MAX), 1)
            .intersect(self.area);
        if wanted.is_empty() {
            return false;
        }
        let row = (y - self.area.y) as usize;
        let (mut column, end) = (
            (wanted.x - self.area.x) as usize,
            (wanted.right() - self.area.x) as usize,
        );
        let mut into = (wanted.x - left) as usize;
        let mut laid = false;
        while column < end {
            let run = (SIDE - column % SIDE).min(end - column);
            let place = self.places[row / SIDE * self.across + column / SIDE];
            if place != 0 {
                let start = row % SIDE * SIDE + column % SIDE;
                let tile = &self.tiles[place as usize - 1][start..start + run];
                for (most, here) in covered[into..into + run].iter_mut().zip(tile) {
                    *most = (*most).max(*here);
                }
                laid = true;
            }
            column += run;
            into += run;
        }
        laid
    }

    /// The tile in place `index`, made with nothing laid in it when there is none yet.
    fn tile(&mut self, index: usize) -> Result<&mut Tile, Notice> {
        if self.places[index] == 0 {
            if self.tiles.len() == self.tiles.capacity() {
                // Growing in steps of what is there keeps the asking rare.
                let more = self.tiles.len().max(4);
                let size = (self.area.width, self.area.height);
                reserve(&mut self.tiles, more, Storage::Mask, size)?;
            }
            self.tiles.push([0; SIDE * SIDE]);
            self.places[index] = self.tiles.len() as u32;
        }
        Ok(&mut self.tiles[self.places[index] as usize - 1])
    }

    /// Raise every pixel of `area` to what `covered` answers for it, out of 255. Pixels covered
    /// whole already are not asked about: most of a wide brush's next segment lies over its last.
    fn raise(&mut self, area: Rect, covered: impl Fn(i32, i32) -> u8) -> Result<(), Notice> {
        let (x, y) = (self.area.x, self.area.y);
        for part in parts(area, self.area, self.across) {
            let left = x + (part.corner.0 + part.columns.start) as i32;
            for row in part.rows {
                let y = y + (part.corner.1 + row) as i32;
                let line = row * SIDE + part.columns.start..row * SIDE + part.columns.end;
                let mut first = 0;
                if self.places[part.tile] == 0 {
                    // Nothing is laid here yet, and only something to lay makes the tile.
                    match (left..).take(line.len()).position(|x| covered(x, y) > 0) {
                        Some(found) => first = found,
                        None => continue,
                    }
                }
                let tile = self.tile(part.tile)?;
                for (x, most) in (left..).zip(&mut tile[line]).skip(first) {
                    if *most < 255 {
                        *most = (*most).max(covered(x, y));
                    }
                }
            }
        }
        Ok(())
    }

    /// Cover one pixel at least `covered` out of 255: one pixel of a letter,
    /// which arrives already measured rather than as a path. A pixel outside
    /// the mask is left out.
    pub fn cover(&mut self, x: i32, y: i32, covered: u8) -> Result<(), Notice> {
        if covered == 0 {
            return Ok(());
        }
        self.raise(Rect::new(x, y, 1, 1), |_, _| covered)
    }

    /// Lays `points` with round ends and joins (a single point makes a dot) and returns the touched
    /// bounds.
    pub fn lay(&mut self, points: &[(f64, f64)], radius: f64) -> Result<Rect, Notice> {
        self.lay_feathered(points, radius, 0.0)
    }

    /// Adds one pen segment whose radius changes evenly from `radii.0` to `radii.1`: every pixel
    /// any disc swept along it covers, so a stroke that thickens quickly has no notch where one
    /// segment meets the next. Only the segment's bounding area is visited.
    /// Discs thinner than one pixel fade out instead of narrowing further ([`disc`]), so pressure
    /// near nothing draws next to nothing.
    pub fn lay_pressure(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        radii: (f64, f64),
        softness: f64,
    ) -> Result<Rect, Notice> {
        let radius = radii.0.max(radii.1);
        if !radius.is_finite()
            || radius <= 0.0
            || ![from.0, from.1, to.0, to.1].iter().all(|at| at.is_finite())
        {
            return Ok(Rect::default());
        }
        let area = path_bounds(&[from, to], radius).intersect(self.area);
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = dx.hypot(dy);
        // How fast the disc shrinks along the way. Once that is as fast as its middle moves, one
        // end's disc holds every other and there is no side between the two to measure.
        let slope = if length > f64::EPSILON {
            (radii.0 - radii.1) / length
        } else {
            1.0
        };
        let lean = (slope.abs() < 1.0).then(|| slope / (1.0 - slope * slope).sqrt());
        self.raise(area, |x, y| {
            let at = (f64::from(x) + 0.5 - from.0, f64::from(y) + 0.5 - from.1);
            let mut covered = disc(at.0.hypot(at.1), radii.0, softness).max(disc(
                (at.0 - dx).hypot(at.1 - dy),
                radii.1,
                softness,
            ));
            if let Some(lean) = lean.filter(|_| covered < 1.0) {
                let ahead = (at.0 * dx + at.1 * dy) / length;
                let aside = (at.0 * dy - at.1 * dx).abs() / length;
                // The disc reaching this pixel best stands a little back from it, towards
                // the wider end.
                let middle = aside.mul_add(-lean, ahead).clamp(0.0, length);
                covered = covered.max(disc(
                    (ahead - middle).hypot(aside),
                    slope.mul_add(-middle, radii.0),
                    softness,
                ));
            }
            out_of_255(covered)
        })?;
        Ok(area)
    }

    pub fn lay_feathered(
        &mut self,
        points: &[(f64, f64)],
        radius: f64,
        feather: f64,
    ) -> Result<Rect, Notice> {
        self.lay_path(points, radius, feather, false)
    }

    fn lay_path(
        &mut self,
        points: &[(f64, f64)],
        radius: f64,
        feather: f64,
        fading: bool,
    ) -> Result<Rect, Notice> {
        let radius = radius.max(0.5);
        let mut touched = Rect::default();
        let Some(first) = points.first() else {
            return Ok(touched);
        };
        let lone = [*first, *first];
        let pairs: &[(f64, f64)] = if points.len() == 1 { &lone } else { points };
        let length = |pair: &[(f64, f64)]| (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
        let total: f64 = pairs.windows(2).map(length).sum();
        let fading = fading && total > f64::EPSILON;
        let mut reached = 0.0;
        for pair in pairs.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let span = length(pair);
            let area = segment_bounds(from, to, radius).intersect(self.area);
            if !area.is_empty() {
                self.raise(area, |x, y| {
                    let point = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                    let (distance, share) = nearest_on_segment(point, from, to);
                    let mut covered = feathered(radius - distance, feather);
                    if fading {
                        covered *= 1.0 - share.mul_add(span, reached) / total;
                    }
                    out_of_255(covered)
                })?;
                touched = touched.union(area);
            }
            reached += span;
        }
        Ok(touched)
    }

    /// Fills a box into the mask, its corners rounded off as [`crate::image::Image::rectangle`]
    /// rounds them.
    pub fn lay_box(&mut self, rect: Rect, rounding: f64) -> Result<Rect, Notice> {
        let half = half_of(rect);
        let middle = (f64::from(rect.x) + half.0, f64::from(rect.y) + half.1);
        let rounding = rounding_within(rect, rounding);
        let area = rect.intersect(self.area);
        self.raise(area, |x, y| {
            let point = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            let inside = -distance_to_rounded_box(point, middle, half, rounding);
            out_of_255(feathered(inside, 0.0))
        })?;
        Ok(area)
    }

    /// Fills a convex polygon into the mask (e.g. arrowheads sharing a stroke mask so translucent
    /// joins do not darken) via max edge signed distance, fading over `feather` pixels inside its
    /// sides as a stroke does; fewer than 3 corners encloses nothing.
    pub fn lay_convex(&mut self, corners: &[(f64, f64)], feather: f64) -> Result<Rect, Notice> {
        if corners.len() < 3 {
            return Ok(Rect::default());
        }
        // Which way round the corners go, so "outside" is the same side of
        // every edge however they were listed.
        let turning: f64 = corners
            .iter()
            .zip(corners.iter().cycle().skip(1))
            .map(|(from, to)| from.0.mul_add(to.1, -(to.0 * from.1)))
            .sum();
        if turning.abs() <= f64::EPSILON {
            return Ok(Rect::default());
        }
        let way = turning.signum();
        let mut area = Rect::default();
        for corner in corners {
            area = area.union(segment_bounds(*corner, *corner, 0.5));
        }
        let area = area.intersect(self.area);
        self.raise(area, |x, y| {
            let point = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            let outside = corners
                .iter()
                .zip(corners.iter().cycle().skip(1))
                .map(|(from, to)| {
                    let (along_x, along_y) = (to.0 - from.0, to.1 - from.1);
                    let length = along_x.hypot(along_y);
                    if length <= f64::EPSILON {
                        return f64::MIN;
                    }
                    // Positive on the side away from the inside.
                    -way * along_x.mul_add(point.1 - from.1, -(along_y * (point.0 - from.0)))
                        / length
                })
                .fold(f64::MIN, f64::max);
            out_of_255(feathered(-outside, feather))
        })?;
        Ok(area)
    }
}

/// The tiles `area` reaches, of those inside a mask over `mask` with `across` of them beside
/// each other.
fn parts(area: Rect, mask: Rect, across: usize) -> impl Iterator<Item = Part> {
    let area = area.intersect(mask).offset(-mask.x, -mask.y);
    let (left, right) = (area.x.max(0) as usize, area.right().max(0) as usize);
    let (top, bottom) = (area.y.max(0) as usize, area.bottom().max(0) as usize);
    let empty = area.is_empty();
    (top / SIDE..bottom.div_ceil(SIDE))
        .filter(move |_| !empty)
        .flat_map(move |down| {
            (left / SIDE..right.div_ceil(SIDE)).map(move |along| {
                let corner = (along * SIDE, down * SIDE);
                Part {
                    tile: down * across + along,
                    corner,
                    rows: top.max(corner.1) - corner.1..bottom.min(corner.1 + SIDE) - corner.1,
                    columns: left.max(corner.0) - corner.0..right.min(corner.0 + SIDE) - corner.0,
                }
            })
        })
}

fn out_of_255(covered: f64) -> u8 {
    (covered * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Two masks are the same when they cover the same pixels alike, whichever tiles they made.
#[cfg(test)]
impl PartialEq for Coverage {
    fn eq(&self, other: &Self) -> bool {
        let area = self.area;
        area == other.area
            && (area.y..area.bottom())
                .all(|y| (area.x..area.right()).all(|x| self.at(x, y) == other.at(x, y)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::refusal;

    #[test]
    fn only_the_tiles_something_was_laid_in_are_made() {
        let mut mask = Coverage::over(Rect::new(0, 0, 4000, 3000)).unwrap();
        assert!(mask.tiles.is_empty());
        let touched = mask.lay(&[(100.5, 100.5), (140.5, 100.5)], 4.0).unwrap();
        assert_eq!(mask.tiles.len(), 2, "two tiles beside each other");
        assert_eq!(mask.at(100, 100), 255);
        assert_eq!(mask.at(140, 100), 255);
        assert_eq!(mask.at(3999, 2999), 0);
        assert_eq!(mask.at(4000, 2999), 0, "outside there is nothing");
        // The bounds reach past what is covered, and make no tile for that.
        assert!(touched.bottom() > 100);
        mask.lay(&[(62.5, 20.5)], 1.0).unwrap();
        assert_eq!(mask.tiles.len(), 3);
        mask.lay(&[(59.5, 20.5)], 4.5).unwrap();
        assert_eq!(mask.at(63, 20), 255);
        assert_eq!(mask.at(64, 20), 0);
        assert_eq!(mask.tiles.len(), 3);
    }

    #[test]
    fn a_mask_beginning_anywhere_covers_the_same_pixels() {
        let path = [(31.5, 60.25), (90.75, 70.5), (66.0, 140.5)];
        let mut whole = Coverage::over(Rect::new(0, 0, 200, 200)).unwrap();
        whole.lay_feathered(&path, 9.5, 4.0).unwrap();
        for (x, y) in [(0, 0), (7, 13), (30, 63), (64, 1)] {
            let area = Rect::new(x, y, 130, 120);
            let mut part = Coverage::over(area).unwrap();
            part.lay_feathered(&path, 9.5, 4.0).unwrap();
            for y in 0..200 {
                let mut row = [0; 200];
                let mut expected = [0; 200];
                part.raise_row(y, 0, &mut row);
                whole.raise_row(y, 0, &mut expected);
                for x in 0..200 {
                    let wanted = if area.holds_pixel(x, y) {
                        expected[x as usize]
                    } else {
                        0
                    };
                    assert_eq!(row[x as usize], wanted, "{x},{y} of the mask over {area:?}");
                }
            }
        }
    }

    #[test]
    fn a_tile_refused_its_memory_is_an_error_and_leaves_the_others() {
        let mut mask = Coverage::over(Rect::new(0, 0, 900, 900)).unwrap();
        mask.lay(&[(10.5, 10.5)], 3.0).unwrap();
        // Room for a few tiles was made with the first; a long line soon asks again.
        refusal::refuse(Storage::Mask, 0);
        assert!(mask.lay(&[(10.5, 700.5), (800.5, 700.5)], 3.0).is_err());
        assert!(!refusal::pending());
        assert_eq!(mask.at(10, 10), 255);
    }
}
