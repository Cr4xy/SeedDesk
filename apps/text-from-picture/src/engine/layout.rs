//! Reimplements OCRS layout with f64 area/bounds because OCRS's i32 area overflows large images and
//! rescaling alters 5px line thresholds.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rten_imageproc::{BoundingRect, LineF, PointF, RotatedRect};

type TextLine = Vec<RotatedRect>;

fn edge(word: RotatedRect, right: bool) -> LineF {
    let mut points = word.corners();
    points.sort_by(|a, b| a.x.total_cmp(&b.x));
    let index = if right { 2 } else { 0 };
    LineF::from_endpoints(points[index], points[index + 1])
}

fn crosses(a: PointF, b: PointF, separators: &[LineF]) -> bool {
    let connector = LineF::from_endpoints(a, b);
    separators
        .iter()
        .any(|separator| connector.intersects(*separator))
}

fn grouped(words: &[RotatedRect], separators: &[LineF]) -> Vec<TextLine> {
    let mut pending = words.to_vec();
    pending.sort_by(|a, b| {
        a.bounding_rect()
            .left()
            .total_cmp(&b.bounding_rect().left())
    });
    let mut result = Vec::new();
    while !pending.is_empty() {
        let mut line = vec![pending.remove(0)];
        loop {
            let last = *line.last().unwrap();
            let last_edge = edge(last, true);
            let next = pending
                .iter()
                .enumerate()
                .filter(|(_, candidate)| {
                    let left = edge(**candidate, false);
                    candidate.center().x > last.center().x
                        && left.center().x - last_edge.center().x >= -5.
                        && last_edge.vertical_overlap(left) >= 5.
                        && !crosses(last.center(), candidate.center(), separators)
                })
                .min_by(|(_, a), (_, b)| a.center().x.total_cmp(&b.center().x))
                .map(|(index, _)| index);
            let Some(index) = next else {
                break;
            };
            line.push(pending.remove(index));
        }
        result.push(line);
    }
    result
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Bounds {
    top: i64,
    left: i64,
    bottom: i64,
    right: i64,
}

impl Bounds {
    fn of(word: &RotatedRect) -> Self {
        let rect = word.bounding_rect();
        Self {
            top: rect.top().trunc() as i64,
            left: rect.left().trunc() as i64,
            bottom: rect.bottom().ceil() as i64,
            right: rect.right().ceil() as i64,
        }
    }
    fn width(self) -> i64 {
        self.right - self.left
    }
    fn height(self) -> i64 {
        self.bottom - self.top
    }
    fn area(self) -> f64 {
        self.width().max(0) as f64 * self.height().max(0) as f64
    }
    fn union(self, b: Self) -> Self {
        Self {
            top: self.top.min(b.top),
            left: self.left.min(b.left),
            bottom: self.bottom.max(b.bottom),
            right: self.right.max(b.right),
        }
    }
    fn intersects(self, b: Self) -> bool {
        self.left.max(b.left) < self.right.min(b.right)
            && self.top.max(b.top) < self.bottom.min(b.bottom)
    }
    fn contains(self, b: Self) -> bool {
        self.top <= b.top && self.left <= b.left && self.bottom >= b.bottom && self.right >= b.right
    }
    fn iou(self, b: Self) -> f64 {
        let intersection = Self {
            top: self.top.max(b.top),
            left: self.left.max(b.left),
            bottom: self.bottom.min(b.bottom),
            right: self.right.min(b.right),
        }
        .area();
        intersection / (self.area() + b.area() - intersection).max(1.)
    }
    fn score(self) -> f64 {
        let aspect = (self.height() as f64 / self.width() as f64).log2().abs();
        let weight = if aspect < 3. {
            0.5
        } else if aspect < 5. {
            1.5
        } else {
            aspect
        };
        (self.area() * weight).sqrt()
    }
    fn vertical(self) -> LineF {
        let x = ((self.left + self.right) / 2) as f32;
        LineF::from_endpoints(
            PointF::from_yx(self.top as f32, x),
            PointF::from_yx(self.bottom as f32, x),
        )
    }
    fn horizontal(self) -> LineF {
        let y = ((self.top + self.bottom) / 2) as f32;
        LineF::from_endpoints(
            PointF::from_yx(y, self.left as f32),
            PointF::from_yx(y, self.right as f32),
        )
    }
}

struct Region {
    boundary: Bounds,
    obstacles: Vec<Bounds>,
}
impl PartialEq for Region {
    fn eq(&self, b: &Self) -> bool {
        self.cmp(b) == Ordering::Equal
    }
}
impl Eq for Region {}
impl PartialOrd for Region {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}
impl Ord for Region {
    fn cmp(&self, b: &Self) -> Ordering {
        self.boundary
            .score()
            .total_cmp(&b.boundary.score())
            .then(self.boundary.cmp(&b.boundary))
    }
}

/// Search empty whitespace by partitioning around a central word obstacle.
/// Wide coordinates keep both huge gaps and small word heights intact. The
/// existing layout's eighty separator candidates and overlap filter are kept.
fn whitespace(words: &[RotatedRect]) -> Vec<Bounds> {
    let mut obstacles = words.iter().map(Bounds::of).collect::<Vec<_>>();
    let Some(boundary) = obstacles.iter().copied().reduce(Bounds::union) else {
        return Vec::new();
    };
    if boundary.area() == 0. {
        return Vec::new();
    }
    let mut spacings = grouped(words, &[])
        .iter()
        .flat_map(|line| {
            line.windows(2)
                .map(|pair| {
                    (pair[1].bounding_rect().left() - pair[0].bounding_rect().right())
                        .max(0.)
                        .round() as i64
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    spacings.sort_unstable();
    let min_width = spacings.get(spacings.len() / 2).copied().unwrap_or(10) * 3;
    let min_height = words
        .get(words.len() / 2)
        .map_or(10., RotatedRect::height)
        .round()
        .max(0.) as i64
        * 3;
    obstacles.sort_by_key(|b| (b.left + b.right, b.top + b.bottom));
    let mut queue = BinaryHeap::from([Region {
        boundary,
        obstacles,
    }]);
    let mut found: Vec<Bounds> = Vec::new();
    while let Some(region) = queue.pop() {
        if region.obstacles.is_empty() {
            // Keep gutter extensions into text blocks unless an already-found gap encloses the
            // whole candidate.
            if found
                .iter()
                .all(|old| old.iou(region.boundary) < 0.5 || !old.contains(region.boundary))
            {
                found.push(region.boundary);
                if found.len() == 80 {
                    break;
                }
            }
            continue;
        }
        let pivot = region.obstacles[region.obstacles.len() / 2];
        let b = region.boundary;
        let candidates = [
            Bounds {
                bottom: pivot.top,
                ..b
            },
            Bounds {
                right: pivot.left,
                ..b
            },
            Bounds {
                top: pivot.bottom,
                ..b
            },
            Bounds {
                left: pivot.right,
                ..b
            },
        ];
        for boundary in candidates {
            if boundary.width() <= 0
                || boundary.height() <= 0
                || boundary.width() < min_width
                || boundary.height() < min_height
            {
                continue;
            }
            let obstacles = region
                .obstacles
                .iter()
                .copied()
                .filter(|word| word.intersects(boundary))
                .collect::<Vec<_>>();
            // The pivot lies on the new boundary, outside its open interior.
            debug_assert!(obstacles.len() < region.obstacles.len());
            queue.push(Region {
                boundary,
                obstacles,
            });
        }
    }
    found
}

fn midpoint(line: &[RotatedRect]) -> LineF {
    LineF::from_endpoints(
        line.first().unwrap().bounding_rect().left_edge().center(),
        line.last().unwrap().bounding_rect().right_edge().center(),
    )
}

pub(super) fn lines(words: &[RotatedRect]) -> Vec<TextLine> {
    let separators = whitespace(words);
    let vertical = separators.iter().map(|r| r.vertical()).collect::<Vec<_>>();
    let horizontal = separators
        .iter()
        .map(|r| r.horizontal())
        .collect::<Vec<_>>();
    let mut pending = grouped(words, &vertical);
    pending.sort_by(|a, b| midpoint(a).center().y.total_cmp(&midpoint(b).center().y));
    let mut ordered = Vec::new();
    while !pending.is_empty() {
        let seed = pending.remove(0);
        let mut previous = midpoint(&seed);
        ordered.push(seed);
        let mut index = 0;
        while index < pending.len() {
            let candidate = midpoint(&pending[index]);
            if previous.horizontal_overlap(candidate) > 0.
                && !crosses(previous.center(), candidate.center(), &horizontal)
            {
                ordered.push(pending.remove(index));
                previous = candidate;
            } else {
                index += 1;
            }
        }
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    use rten_imageproc::RectF;

    fn word(y: f32, x: f32) -> RotatedRect {
        RotatedRect::from_rect(RectF::from_tlhw(y, x, 30., 70.))
    }

    #[test]
    fn a_large_extent_keeps_source_unit_word_overlap_and_separate_columns() {
        let mut words = Vec::new();
        for y in [0., 50., 100., 200_000., 200_050., 200_100.] {
            for column in [0., 500.] {
                words.extend([word(y, column), word(y, column + 90.)]);
            }
        }
        words.reverse();
        let separators = whitespace(&words);
        assert!(separators.iter().any(|gap| {
            gap.top == 0 && gap.bottom == 200_130 && gap.left == 160 && gap.right == 500
        }));
        let lines = lines(&words);
        assert_eq!(lines.len(), 12);
        assert!(lines.iter().all(|line| line.len() == 2));
        assert!(lines
            .iter()
            .all(|line| line[1].center().x - line[0].center().x == 90.));
        // A whitespace column keeps its two paragraphs in column order in
        // each of the vertically separated blocks.
        let top = lines
            .iter()
            .map(|line| {
                (
                    line[0].bounding_rect().top() as i64,
                    line[0].bounding_rect().left() as i64,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            top,
            vec![
                (0, 0),
                (50, 0),
                (100, 0),
                (0, 500),
                (50, 500),
                (100, 500),
                (200000, 0),
                (200050, 0),
                (200100, 0),
                (200000, 500),
                (200050, 500),
                (200100, 500)
            ]
        );
    }

    #[test]
    fn large_rectangle_areas_do_not_overflow_or_rescale_the_five_pixel_criteria() {
        let words = [
            word(0., 0.),
            word(0., 90.),
            word(200_000., 200_000.),
            word(200_000., 200_090.),
        ];
        let result = lines(&words);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].len(), 2);
        assert_eq!(result[1].len(), 2);
        let too_little_overlap = [word(0., 0.), word(26., 90.)];
        assert_eq!(lines(&too_little_overlap).len(), 2);
    }
}
