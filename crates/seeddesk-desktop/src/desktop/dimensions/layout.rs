//! Lay out clear bays in logical geometry while measuring gap lengths and
//! equality in real display (device) pixels on the output grid. A bay is the
//! open strip between two facing edges, over just the interval in which both
//! are visible. Transposition lets the same rules measure rows and columns.
use super::{Axes, Dimensions, OutputGrid, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Axis {
    Across,
    Down,
}

impl Axis {
    pub fn orient(self, r: Rect) -> Rect {
        match self {
            Self::Across => r,
            Self::Down => Rect {
                x: r.y,
                y: r.x,
                width: r.height,
                height: r.width,
            },
        }
    }

    pub fn device_length(self, grid: OutputGrid, start: i32, end: i32) -> i32 {
        match self {
            Self::Across => grid.device_x(end) - grid.device_x(start),
            Self::Down => grid.device_y(end) - grid.device_y(start),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Dimension {
    pub axis: Axis,
    /// The clear rectangle reserved for this measurement, in screen axes.
    pub bounds: Rect,
    /// Gap length in real display (device) pixels on the measured output.
    pixels: i32,
    pub equal: bool,
}

impl Dimension {
    pub fn length(self) -> i32 {
        self.pixels
    }
}

#[derive(Clone, Copy)]
struct Bay {
    axis: Axis,
    // Indices in a canonical ordering of rectangles, never window IDs.
    left: usize,
    right: usize,
    start: i32,
    end: i32,
    pixels: i32,
    radius: i32,
    // Inclusive interval of legal centre lines after accounting for type.
    low: i32,
    high: i32,
}

impl Bay {
    fn dimension(self, track: i32) -> Dimension {
        Dimension {
            axis: self.axis,
            bounds: self.axis.orient(Rect {
                x: self.start,
                y: track - self.radius,
                width: self.end - self.start,
                height: self.radius * 2,
            }),
            pixels: self.pixels,
            equal: false,
        }
    }
}

/// Each rectangle adds at most two changes of visibility in a sweep.
/// Bound the working set even on pathological overlapping arrangements.
const MAX_BAYS: usize = 128;

pub(super) struct Plan {
    pub area: Rect,
    pub grid: OutputGrid,
    pub spec: Dimensions,
    /// Logical advance of a numeral, and line box for upright type.
    pub advance: i32,
    pub height: i32,
}

impl Plan {
    // Visit occluders in order of their leading edge, emitting the
    // complement of their union. Already placed lines reserve their
    // whole label box even across axes. They can cut but never emit edges.
    fn bays(
        &self,
        axis: Axis,
        windows: &[Rect],
        placed: &[Bay],
        ink: &[Dimension],
    ) -> Option<Vec<Bay>> {
        let area = axis.orient(self.area);
        let walls: Vec<_> = windows.iter().map(|&r| axis.orient(r)).collect();
        let mut cuts = walls.clone();
        cuts.extend(ink.iter().map(|d| axis.orient(d.bounds)));
        cuts.sort_unstable_by_key(|r| r.y);
        let pad = i32::from(self.spec.clearance);
        let mut bays = Vec::new();
        for (left, a) in walls.iter().enumerate() {
            let start = a.right();
            if start <= area.x || start >= area.right() {
                continue;
            }
            for (right, b) in walls.iter().enumerate() {
                let end = b.x;
                if end <= start || end >= area.right() {
                    continue;
                }
                // Monospace digits, a half space and the fixed unit "px".
                let length = end - start;
                let pixels = axis.device_length(self.grid, start, end);
                if pixels <= 0 {
                    continue;
                }
                let width = self.advance * (pixels.ilog10() as i32 + 4);
                let (along, across) = match axis {
                    Axis::Across => (width, self.height),
                    Axis::Down => (self.height, width),
                };
                if length < along + 36 {
                    continue;
                }
                let radius = (across / 2 + 3).max(16);
                let mut from = area.y.max(a.y).max(b.y);
                let to = area.bottom().min(a.bottom()).min(b.bottom());
                let mut bay = Bay {
                    axis,
                    left,
                    right,
                    start,
                    end,
                    pixels,
                    radius,
                    low: 0,
                    high: 0,
                };
                // Avoid a second, longer reading over the top of a
                // chain already dimensioned between these outer edges.
                // Either edge alone can still serve a new leg of an L.
                let redundant = placed.iter().any(|p| p.axis == axis && p.left == left)
                    && placed.iter().any(|p| p.axis == axis && p.right == right);
                if to - from < 2 * (radius + pad) || redundant {
                    continue;
                }
                let mut offer = |lo: i32, hi: i32| {
                    bay.low = lo + radius + pad;
                    bay.high = hi - radius - pad;
                    if bay.low <= bay.high {
                        bays.push(bay);
                    }
                };
                for cut in &cuts {
                    if cut.y >= to || from >= to {
                        break;
                    }
                    if cut.x < end && cut.right() > start {
                        offer(from, cut.y);
                        from = from.max(cut.bottom());
                    }
                }
                offer(from, to);
                if bays.len() > MAX_BAYS {
                    return None;
                }
            }
        }
        Some(bays)
    }

    pub fn solve(&self, windows: &mut [Rect]) -> Vec<Dimension> {
        windows.sort_unstable_by_key(|r| (r.x, r.y, r.width, r.height));
        let limit = usize::from(self.spec.limit);
        let mut ink = Vec::new();
        let mut placed = Vec::new();
        while ink.len() < limit {
            let mut available = Vec::new();
            for axis in [Axis::Across, Axis::Down] {
                if matches!(
                    (self.spec.axes, axis),
                    (Axes::Horizontal, Axis::Down) | (Axes::Vertical, Axis::Across)
                ) {
                    continue;
                }
                let Some(bays) = self.bays(axis, windows, &placed, &ink) else {
                    return Vec::new();
                };
                available.extend(bays);
            }
            let Some((chain, track)) = chain(&available, limit - ink.len()) else {
                break;
            };
            for (i, bay) in chain.iter().enumerate() {
                let mut line = bay.dimension(track);
                // Zero tolerance. Only consecutive spans sharing a real
                // intermediate window on this track can be congruent.
                line.equal = [i.checked_sub(1), Some(i + 1)]
                    .into_iter()
                    .flatten()
                    .filter_map(|j| chain.get(j))
                    .any(|other| line.length() == other.pixels);
                ink.push(line);
            }
            placed.extend(chain);
        }
        ink
    }
}

// Prefer a chain to an isolated measurement, then the widest common
// interval. Equal scores keep the first in canonical geometric order.
// Each extension advances through a window, so it cannot form a cycle.
fn chain(bays: &[Bay], limit: usize) -> Option<(Vec<Bay>, i32)> {
    let mut best = None;
    let mut score = (0, 0);
    let mut trial = Vec::with_capacity(limit);
    for &first in bays {
        trial.clear();
        trial.push(first);
        let (mut low, mut high) = (first.low, first.high);
        let mut right = first.right;
        while trial.len() < limit {
            let next = bays
                .iter()
                .filter(|b| b.axis == first.axis && b.left == right)
                .filter_map(|&b| {
                    let overlap = high.min(b.high) - low.max(b.low);
                    (overlap >= 0).then_some((overlap, b))
                })
                .max_by_key(|&(overlap, _)| overlap);
            let Some((_, next)) = next else { break };
            low = low.max(next.low);
            high = high.min(next.high);
            right = next.right;
            trial.push(next);
        }
        if (trial.len(), high - low) > score {
            score = (trial.len(), high - low);
            best = Some((trial.clone(), low + (high - low) / 2));
        }
    }
    best
}
