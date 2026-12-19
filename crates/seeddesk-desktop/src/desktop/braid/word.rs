//! A signed generator says which adjacent lanes exchange, and which of
//! their incoming strands passes over. Lanes run top to bottom on the loom.
use super::Rect;

pub(super) const LENGTH: usize = 8;
pub(super) const STRANDS: usize = 4;

pub(super) fn initial_order() -> [usize; STRANDS] {
    std::array::from_fn(|k| k)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Crossing {
    pub lane: usize,
    pub first_over: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Word {
    pub start: [usize; STRANDS],
    pub end: [usize; STRANDS],
    pub steps: Vec<Crossing>,
}

impl Default for Word {
    fn default() -> Self {
        Self {
            start: initial_order(),
            end: initial_order(),
            steps: Vec::with_capacity(LENGTH),
        }
    }
}

impl Word {
    fn exchange(&mut self, next: Crossing) {
        self.end.swap(next.lane, next.lane + 1);
        if self
            .steps
            .last()
            .is_some_and(|last| last.lane == next.lane && last.first_over != next.first_over)
        {
            self.steps.pop();
        } else {
            // Wind the oldest stitch out of sight, carrying its permutation
            // into the warp. Never reassign a dye when the reel fills.
            if self.steps.len() == LENGTH {
                let old = self.steps.remove(0).lane;
                self.start.swap(old, old + 1);
            }
            self.steps.push(next);
        }
    }
}

// Doubled logical pixels preserve half-pixel centres for odd extents.
const CLEAR: i64 = 16;
pub(super) fn x(r: Rect) -> i64 {
    i64::from(r.x) * 2 + i64::from(r.width)
}
fn y(r: Rect) -> i64 {
    i64::from(r.y) * 2 + i64::from(r.height)
}

pub(super) fn separated(rows: &[Rect]) -> bool {
    rows.windows(2).all(|pair| x(pair[1]) - x(pair[0]) >= CLEAR)
}

pub(super) fn near_neighbour(moving: Rect, fixed: &[Rect]) -> bool {
    fixed.iter().any(|&r| (x(moving) - x(r)).abs() < CLEAR)
}

pub(super) struct Sweep {
    previous: Rect,
    pub lane: usize,
    // At most one provisional crossing: stationary centres are separated.
    pending: Option<Crossing>,
}

impl Sweep {
    pub fn new(previous: Rect, lane: usize) -> Self {
        Self {
            previous,
            lane,
            pending: None,
        }
    }

    // 'fixed' is the ordered set of neighbours, without the dragged strand.
    // Crossing the centre samples height. Reaching the far edge of the
    // hysteresis band commits that same sample, even several frames later.
    pub fn advance(&mut self, next: Rect, fixed: &[Rect], word: &mut Word) -> Option<()> {
        let from = std::mem::replace(&mut self.previous, next);
        let dx = x(next) - x(from);
        if dx == 0 {
            return Some(());
        }
        let right = dx > 0;
        let sign = dx.signum();
        if let Some(step) = self.pending {
            let beyond = (x(next) - x(fixed[step.lane])) * sign;
            if right != (self.lane == step.lane) {
                if beyond < 0 {
                    return Some(());
                }
                self.pending = None;
            }
        }
        while let Some(lane) = self
            .lane
            .checked_sub(usize::from(!right))
            .filter(|&i| i < fixed.len())
        {
            let other = fixed[lane];
            let beyond = (x(next) - x(other)) * sign;
            if beyond < 0 {
                break;
            }
            let step = if let Some(step) = self.pending.take() {
                step
            } else {
                // Rational linear interpolation at equal x, with no clock
                // or per-frame rounding. Ignore a touch until it passes.
                if beyond == 0 {
                    break;
                }
                let travel = (x(other) - x(from)) * sign;
                if travel < 0 {
                    return None;
                }
                let height = (y(from) - y(other)) * dx.abs() + (y(next) - y(from)) * travel;
                if height.abs() <= 8 * dx.abs() {
                    return None;
                }
                Crossing {
                    lane,
                    first_over: (height < 0) == right,
                }
            };
            if beyond < CLEAR {
                self.pending = Some(step);
                break;
            }
            word.exchange(step);
            self.lane = lane + usize::from(right);
        }
        Some(())
    }
}
