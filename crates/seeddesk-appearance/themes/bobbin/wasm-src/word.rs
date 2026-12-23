//! The braid the open windows have woven.
//!
//! A signed generator says which adjacent lanes exchange, and which of their
//! incoming strands passes over. Lanes run from the leftmost window to the
//! rightmost, and from the top of the loom to its bottom.

/// How many crossings the loom shows.
pub const LENGTH: usize = 8;
/// How many windows one loom weaves.
pub const STRANDS: usize = 4;

/// Two centres closer than this, in logical pixels, have no clear order.
const CLEAR: f64 = 8.0;
/// Two centres passing at heights closer than this have no clear upper one.
const LEVEL: f64 = 4.0;

/// `[x, y, width, height]` in the session's logical coordinates.
pub type Extent = [f32; 4];

pub fn centre([x, y, width, height]: Extent) -> [f64; 2] {
    [
        f64::from(x) + f64::from(width) * 0.5,
        f64::from(y) + f64::from(height) * 0.5,
    ]
}

/// One window of the loom: the number the host gave it, and where it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Row {
    pub id: u64,
    pub extent: Extent,
}

impl Row {
    fn x(&self) -> f64 {
        centre(self.extent)[0]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Crossing {
    pub lane: usize,
    pub first_over: bool,
}

/// Which strand runs in each lane at both ends of the cloth, and the
/// crossings between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Word {
    pub start: [usize; STRANDS],
    pub end: [usize; STRANDS],
    steps: [Crossing; LENGTH],
    len: usize,
    /// How many crossings were ever wound out of sight.
    pub wound: u32,
}

impl Word {
    pub const STRAIGHT: Self = Self {
        start: [0, 1, 2, 3], // theme-ratchet: content; lanes, not a colour.
        end: [0, 1, 2, 3],   // theme-ratchet: content; lanes, not a colour.
        steps: [Crossing {
            lane: 0,
            first_over: false,
        }; LENGTH],
        len: 0,
        wound: 0,
    };

    pub fn steps(&self) -> &[Crossing] {
        &self.steps[..self.len]
    }

    /// The place on the loom of the first crossing: they lie in its middle.
    pub fn first(&self) -> usize {
        (LENGTH - self.len) / 2
    }

    pub fn exchange(&mut self, next: Crossing) {
        self.end.swap(next.lane, next.lane + 1);
        let undoes = self
            .steps()
            .last()
            .is_some_and(|last| last.lane == next.lane && last.first_over != next.first_over);
        if undoes {
            self.len -= 1;
            self.steps[self.len] = Crossing::default();
            return;
        }
        // Wind the oldest crossing out of sight, carrying its exchange into
        // the warp. No strand is ever dyed anew when the loom fills.
        if self.len == LENGTH {
            let old = self.steps[0].lane;
            self.start.swap(old, old + 1);
            self.steps.copy_within(1.., 0);
            self.len -= 1;
            self.wound = self.wound.wrapping_add(1);
        }
        self.steps[self.len] = next;
        self.len += 1;
    }
}

/// Whether the rows, in their lanes' order, stand clearly apart.
pub fn separated(rows: &[Row]) -> bool {
    rows.windows(2)
        .all(|pair| pair[1].x() - pair[0].x() >= CLEAR)
}

/// The windows of one loom in their lanes, and what their moves wove.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Warp {
    rows: [Row; STRANDS],
    count: usize,
    pub word: Word,
    /// The window that moves, and the crossing it has begun but not cleared.
    /// At most one: windows at rest stand apart.
    mover: Option<u64>,
    pending: Option<Crossing>,
}

impl Warp {
    pub const EMPTY: Self = Self {
        rows: [Row {
            id: 0,
            extent: [0.0; 4],
        }; STRANDS],
        count: 0,
        word: Word::STRAIGHT,
        mover: None,
        pending: None,
    };

    /// Threads the loom anew with `rows`, in any order, or answers none where
    /// their number or their places give no clear lanes.
    pub fn thread(rows: &[Row]) -> Option<Self> {
        if !(2..=STRANDS).contains(&rows.len()) {
            return None;
        }
        let mut warp = Self::EMPTY;
        warp.count = rows.len();
        warp.rows[..rows.len()].copy_from_slice(rows);
        warp.rows[..rows.len()].sort_unstable_by(|a, b| a.x().total_cmp(&b.x()));
        separated(warp.rows()).then_some(warp)
    }

    /// The windows, lane by lane.
    pub fn rows(&self) -> &[Row] {
        &self.rows[..self.count]
    }

    pub fn holds(&self, id: u64) -> bool {
        self.rows().iter().any(|row| row.id == id)
    }

    /// Weaves what moving the loom's windows to where `next` has them means.
    /// None where that cannot be told, or `next` holds other windows.
    pub fn follow(&mut self, next: &[Row]) -> Option<()> {
        if next.len() != self.count {
            return None;
        }
        let mut target = self.rows;
        let mut moved = None;
        let mut moves = 0;
        for (row, target) in self.rows[..self.count].iter().zip(&mut target) {
            *target = *next.iter().find(|next| next.id == row.id)?;
            if target.extent != row.extent {
                moved = Some(*target);
                moves += 1;
            }
        }
        match (moves, moved) {
            (0, _) => Some(()),
            (1, Some(row)) => self.sweep(row),
            _ => self.rearrange(&target),
        }
    }

    /// Moves one window among the others, which stand still.
    ///
    /// Passing another's centre samples the heights. Reaching the far edge of
    /// the band around it commits that same sample, even many frames later.
    fn sweep(&mut self, next: Row) -> Option<()> {
        let mut lane = self.rows().iter().position(|row| row.id == next.id)?;
        if self.mover != Some(next.id) {
            // The one that moved before may have stopped halfway past another.
            if !separated(self.rows()) {
                return None;
            }
            self.mover = Some(next.id);
            self.pending = None;
        }
        let [from_x, from_y] = centre(self.rows[lane].extent);
        let [to_x, to_y] = centre(next.extent);
        let mut fixed = [Row::default(); STRANDS];
        let others = self.count - 1;
        for (slot, row) in fixed
            .iter_mut()
            .zip(self.rows().iter().filter(|row| row.id != next.id))
        {
            *slot = *row;
        }
        let fixed = &fixed[..others];
        let dx = to_x - from_x;
        if dx != 0.0 {
            let right = dx > 0.0;
            let sign = if right { 1.0 } else { -1.0 };
            let mut turned_within = false;
            if let Some(step) = self.pending {
                if right != (lane == step.lane) {
                    turned_within = (to_x - fixed[step.lane].x()) * sign < 0.0;
                    if !turned_within {
                        self.pending = None;
                    }
                }
            }
            while let Some(at) = lane
                .checked_sub(usize::from(!right))
                .filter(|&at| at < others && !turned_within)
            {
                let [other_x, other_y] = centre(fixed[at].extent);
                let beyond = (to_x - other_x) * sign;
                if beyond < 0.0 {
                    break;
                }
                let step = if let Some(step) = self.pending.take() {
                    step
                } else {
                    // A touch counts for nothing until it passes.
                    if beyond == 0.0 {
                        break;
                    }
                    let travel = (other_x - from_x) * sign;
                    if travel < 0.0 {
                        return None;
                    }
                    let height = (from_y - other_y) * dx.abs() + (to_y - from_y) * travel;
                    if height.abs() <= LEVEL * dx.abs() {
                        return None;
                    }
                    Crossing {
                        lane: at,
                        first_over: (height < 0.0) == right,
                    }
                };
                if beyond < CLEAR {
                    self.pending = Some(step);
                    break;
                }
                self.word.exchange(step);
                lane = at + usize::from(right);
            }
        }
        self.rows[..lane].copy_from_slice(&fixed[..lane]);
        self.rows[lane] = next;
        self.rows[lane + 1..self.count].copy_from_slice(&fixed[lane..]);
        Some(())
    }

    /// Moves several windows at once, each straight to its place in `target`,
    /// which lists them by their present lanes.
    ///
    /// Two that trade places meet halfway at one height, though nobody led
    /// them there. The one that set off higher then passes above, and of two
    /// level ones the left one: the braid shows that they crossed.
    fn rearrange(&mut self, target: &[Row; STRANDS]) -> Option<()> {
        let count = self.count;
        if !separated(self.rows()) {
            return None;
        }
        // Lanes that pass each other, and when.
        let mut meetings = [(0.0f64, Crossing::default(), [0usize; 2]); 6];
        let mut met = 0;
        for left in 0..count {
            for right in left + 1..count {
                let [ax, ay] = centre(self.rows[left].extent);
                let [bx, by] = centre(self.rows[right].extent);
                let [au, av] = centre(target[left].extent);
                let [bu, bv] = centre(target[right].extent);
                let (before, after) = (bx - ax, bu - au);
                if after > 0.0 {
                    continue;
                }
                let when = before / (before - after);
                let height = (ay - by) + ((av - ay) - (bv - by)) * when;
                let above = if height.abs() > LEVEL {
                    height < 0.0
                } else {
                    ay - by <= LEVEL
                };
                let over = Crossing {
                    lane: 0,
                    first_over: above,
                };
                meetings[met] = (when, over, [left, right]);
                met += 1;
            }
        }
        // Those at one moment go from the left, which is a way they can happen
        // where a whole row turns around.
        meetings[..met].sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
        let mut order: [usize; STRANDS] = core::array::from_fn(|lane| lane);
        let mut word = self.word;
        for &(_, crossing, [left, right]) in &meetings[..met] {
            let lane = order.iter().position(|&row| row == left)?;
            // Three that all but meet in one place say nothing of their order.
            if order.get(lane + 1) != Some(&right) {
                return None;
            }
            order.swap(lane, lane + 1);
            word.exchange(Crossing { lane, ..crossing });
        }
        let mut rows = self.rows;
        for (row, &from) in rows[..count].iter_mut().zip(&order) {
            *row = target[from];
        }
        if !separated(&rows[..count]) {
            return None;
        }
        *self = Self {
            rows,
            word,
            mover: None,
            pending: None,
            ..*self
        };
        Some(())
    }
}
