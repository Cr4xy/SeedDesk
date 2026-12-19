//! Cover the work area with conservative cells. Two passes of the maximal
//! empty rectangle algorithm find a principal site and a disjoint second
//! one. Neither the cells nor the rectangles survive the assignment.
use super::{flight::Point2, Flock, Rect};

const COLS: usize = 48;
const ROWS: usize = 28;

#[derive(Clone, Copy, Default)]
struct Site {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}
impl Site {
    fn cells(self) -> usize {
        self.w * self.h
    }
}

fn largest(rows: &[u64]) -> Site {
    let mut best = Site::default();
    let mut heights = [0; COLS + 1];
    let mut stack = [(0, 0); COLS];
    for (y, mask) in rows.iter().enumerate() {
        let mut size = 0;
        for (x, h) in heights.iter_mut().enumerate() {
            *h = if x == COLS || mask & (1 << x) != 0 {
                0
            } else {
                *h + 1
            };
            let mut left = x;
            while size > 0 && stack[size - 1].1 > *h {
                size -= 1;
                let (start, height) = stack[size];
                left = start;
                let candidate = Site {
                    x: start,
                    y: y + 1 - height,
                    w: x - start,
                    h: height,
                };
                if candidate.cells() > best.cells() {
                    best = candidate;
                }
            }
            if *h > 0 && (size == 0 || stack[size - 1].1 < *h) {
                stack[size] = (left, *h);
                size += 1;
            }
        }
    }
    best
}

fn columns(first: usize, end: usize) -> u64 {
    (1u64 << end) - (1u64 << first)
}

fn blocked(area: Rect, walls: &[Rect]) -> [u64; ROWS] {
    let mut rows = [0; ROWS];
    for r in walls {
        let left = (r.x - area.x).max(0) as usize * COLS / area.width as usize;
        let right =
            ((r.right() - area.x).min(area.width) as usize * COLS).div_ceil(area.width as usize);
        let top = (r.y - area.y).max(0) as usize * ROWS / area.height as usize;
        let bottom =
            ((r.bottom() - area.y).min(area.height) as usize * ROWS).div_ceil(area.height as usize);
        for row in &mut rows[top..bottom] {
            *row |= columns(left, right);
        }
    }
    rows
}

pub(super) fn targets(area: Rect, spec: &Flock, walls: &[Rect], margin: f32) -> Vec<Point2> {
    let mut rows = blocked(area, walls);
    let rows = &mut rows[..ROWS * spec.sky as usize / 1000];
    let a = largest(rows);
    // With no useful opening, leave the cast where it is under cover.
    if a.w < 4 || a.h < 3 {
        return Vec::new();
    }
    for row in &mut rows[a.y..a.y + a.h] {
        *row |= columns(a.x, a.x + a.w);
    }
    let b = largest(rows);
    let n = spec.formation.len();
    let split = if b.w >= 6 && b.h >= 4 && b.cells() * 4 >= a.cells() {
        n * b.cells() / (a.cells() + b.cells())
    } else {
        0
    };
    let mut targets = Vec::with_capacity(n);
    let bounds = [0, 1].map(|axis| {
        let values = spec.formation.iter().map(|p| p[axis]);
        let lo = values.clone().min().unwrap();
        let hi = values.max().unwrap();
        ((lo + hi) as f32 * 0.5, (hi - lo) as f32)
    });
    let dx = area.width as f32 / COLS as f32;
    let dy = area.height as f32 / ROWS as f32;
    for (site, count) in [(a, n - split), (b, split)] {
        if count == 0 {
            continue;
        }
        let width = site.w as f32 * dx;
        let height = site.h as f32 * dy;
        let cx = area.x as f32 + site.x as f32 * dx + 0.5 * width;
        let cy = area.y as f32 + site.y as f32 * dy + 0.5 * height;
        let scale =
            ((width - 2. * margin) / bounds[0].1).min((height - 2. * margin) / bounds[1].1) * 0.89;
        if scale <= 0. {
            return Vec::new();
        }
        targets.extend(spec.formation[..count].iter().map(|&[x, y]| Point2 {
            x: cx + (x as f32 - bounds[0].0) * scale,
            y: cy + (y as f32 - bounds[1].0) * scale,
        }));
    }
    targets
}

fn sort(p: Point2, q: Point2, horizontal: bool) -> std::cmp::Ordering {
    let x = p.x.total_cmp(&q.x);
    let y = p.y.total_cmp(&q.y);
    if horizontal {
        x.then(y)
    } else {
        y.then(x)
    }
}

// Recursively match equal populations on the longest axis of the destination.
// Finish with local exchanges that strictly reduce squared travel. Permuting
// indices preserves each bird once even at coincident flight positions.
pub(super) fn assign(from: &[Point2], to: &mut [Point2]) -> Vec<Point2> {
    fn partition(from: &[Point2], order: &mut [usize], to: &mut [Point2]) {
        if to.len() <= 1 {
            return;
        }
        let mut lo = to[0];
        let mut hi = lo;
        for p in &*to {
            lo.x = lo.x.min(p.x);
            lo.y = lo.y.min(p.y);
            hi.x = hi.x.max(p.x);
            hi.y = hi.y.max(p.y);
        }
        let horizontal = hi.x - lo.x > hi.y - lo.y;
        let mid = to.len() / 2;
        order.select_nth_unstable_by(mid, |&i, &j| {
            sort(from[i], from[j], horizontal).then(i.cmp(&j))
        });
        to.select_nth_unstable_by(mid, |&p, &q| sort(p, q, horizontal));
        let (a, b) = order.split_at_mut(mid);
        let (x, y) = to.split_at_mut(mid);
        partition(from, a, x);
        partition(from, b, y);
    }
    let mut order = (0..from.len()).collect::<Vec<_>>();
    let original = to.to_vec();
    partition(from, &mut order, to);
    let mut result = from.to_vec();
    for (i, &bird) in order.iter().enumerate() {
        result[bird] = to[i];
    }
    // A small move may preserve the point order unusually well. Keep
    // that permutation if it costs less than the spatial partition.
    let cost = |points: &[Point2]| {
        from.iter()
            .zip(points)
            .map(|(&p, &q)| {
                let d = p - q;
                d.x * d.x + d.y * d.y
            })
            .sum::<f32>()
    };
    if cost(&original) < cost(&result) {
        result = original;
    }
    for (i, &a) in order.iter().enumerate() {
        for &b in order.iter().skip(i + 1).take(12) {
            let d = from[a] - from[b];
            let q = result[a] - result[b];
            if d.x * q.x + d.y * q.y < 0. {
                result.swap(a, b);
            }
        }
    }
    result
}
