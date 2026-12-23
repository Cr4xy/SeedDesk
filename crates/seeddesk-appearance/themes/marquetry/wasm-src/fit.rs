//! Bipartite domino-inlay fitting and augmenting-path repair solver.
//!
//! Orthogonal cuts around anonymous open windows leave an open bipartite
//! square grid. Each odd square anchors one two-cell veneer joint, while
//! unpaired squares receive turned nacre cabochon studs. When windows open,
//! move, or close, existing settled joints stay in place and only the
//! augmenting components of the symmetric difference slide or pivot into
//! their new seats.

use seeddesk_theme_kit::math::{clamp01, floor};
use seeddesk_theme_sdk::windows;

/// Maximum cells in one output's inlay grid (`2 * joints + studs <= LIMIT`).
pub const LIMIT: usize = 192;
/// Maximum columns or rows along either axis.
const SIDE: i32 = 32;
/// Minimum square cut side in logical pixels (matching Marquetry's cabinet pitch).
const CUT_PX: i32 = 112;
/// Outer cabinet apron allowance around the grid (12 px on each side).
const BORDER_MARGIN: f32 = 24.0;
/// Duration of one augmenting-path exchange in milliseconds.
const STEP_MS: f32 = 320.0;
/// Total time budget cap for long augmenting-path repairs in milliseconds.
const MAX_REPAIR_MS: f32 = 4_800.0;
/// Unassigned BFS parent sentinel (`LIMIT < u8::MAX`).
const NONE: u8 = u8::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Cell {
    Hole,
    Stud,
    Joint(u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Exchange {
    pub gap: u8,
    pub pin: u8,
}

impl Exchange {
    pub const ZERO: Self = Self { gap: 0, pin: 0 };

    pub fn seat(self, cells: &mut [Cell]) {
        let pin = self.pin as usize;
        let gap = self.gap as usize;
        if let Cell::Joint(freed) = cells[pin] {
            cells[freed as usize] = Cell::Stud;
        }
        cells[gap] = Cell::Joint(self.pin);
        cells[pin] = Cell::Joint(self.gap);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Grid {
    pub left: f32,
    pub top: f32,
    pub pitch: i32,
    pub cols: usize,
    pub rows: usize,
}

impl Grid {
    pub const EMPTY: Self = Self {
        left: 0.0,
        top: 0.0,
        pitch: CUT_PX,
        cols: 0,
        rows: 0,
    };

    /// Fits a centred square grid inside `[0..vw, 0..vh]` leaving room for
    /// the outer walnut apron and brass stringing frame.
    pub fn new(vw: f32, vh: f32) -> Option<Self> {
        let w = floor(vw - BORDER_MARGIN) as i32;
        let h = floor(vh - BORDER_MARGIN) as i32;
        if w <= 0 || h <= 0 {
            return None;
        }
        let mut lo = CUT_PX;
        let mut hi = w.max(h).max(lo);
        while lo < hi {
            let p = lo + (hi - lo) / 2;
            let cols = w / p;
            let rows = h / p;
            if cols.max(rows) > SIDE || (cols * rows) as usize > LIMIT {
                lo = p + 1;
            } else {
                hi = p;
            }
        }
        let cols = w / lo;
        let rows = h / lo;
        if cols <= 0 || rows <= 0 {
            return None;
        }
        let grid_w = (cols * lo) as f32;
        let grid_h = (rows * lo) as f32;
        Some(Self {
            left: floor((vw - grid_w) * 0.5),
            top: floor((vh - grid_h) * 0.5),
            pitch: lo,
            cols: cols as usize,
            rows: rows as usize,
        })
    }

    pub const fn count(self) -> usize {
        self.rows * self.cols
    }

    pub const fn even(self, i: usize) -> bool {
        (i % self.cols + i / self.cols) % 2 == 0
    }

    /// Neighbours in row-preferring order (matching Marquetry's `prefer: "rows"`).
    fn neighbours(self, i: usize) -> ([usize; 4], usize) {
        let x = i % self.cols;
        let y = i / self.cols;
        let mut cand = [
            if x + 1 < self.cols { i + 1 } else { LIMIT },
            if x > 0 { i - 1 } else { LIMIT },
            if y + 1 < self.rows {
                i + self.cols
            } else {
                LIMIT
            },
            if y > 0 { i - self.cols } else { LIMIT },
        ];
        if x % 2 == 1 {
            cand.swap(0, 1);
        }
        if y % 2 == 1 {
            cand.swap(2, 3);
        }
        let mut out = [0usize; 4];
        let mut len = 0usize;
        for v in cand {
            if v < LIMIT {
                out[len] = v;
                len += 1;
            }
        }
        (out, len)
    }

    /// Computes which grid cells intersect any visible anonymous open window
    /// after subtracting this output's `origin` from session coordinates.
    pub fn compute_holes(self, origin: [f32; 2], holes: &mut [bool; LIMIT]) {
        let count = self.count();
        for slot in &mut holes[..count] {
            *slot = false;
        }
        if count == 0 {
            return;
        }
        let p = self.pitch as f32;
        let grid_right = self.left + self.cols as f32 * p;
        let grid_bottom = self.top + self.rows as f32 * p;
        for win in windows() {
            let ww = win.rect[2];
            let wh = win.rect[3];
            if ww <= 0.0 || wh <= 0.0 {
                continue;
            }
            let wx0 = win.rect[0] - origin[0];
            let wy0 = win.rect[1] - origin[1];
            let wx1 = wx0 + ww;
            let wy1 = wy0 + wh;
            if wx1 <= self.left || wx0 >= grid_right || wy1 <= self.top || wy0 >= grid_bottom {
                continue;
            }
            let mut c0 = (floor((wx0 - self.left) / p) as i32).max(0) as usize;
            let mut c1 = (floor((wx1 - self.left) / p) as i32 + 1).min(self.cols as i32) as usize;
            while c0 < c1 && self.left + (c0 + 1) as f32 * p <= wx0 {
                c0 += 1;
            }
            while c1 > c0 && self.left + (c1 - 1) as f32 * p >= wx1 {
                c1 -= 1;
            }

            let mut r0 = (floor((wy0 - self.top) / p) as i32).max(0) as usize;
            let mut r1 = (floor((wy1 - self.top) / p) as i32 + 1).min(self.rows as i32) as usize;
            while r0 < r1 && self.top + (r0 + 1) as f32 * p <= wy0 {
                r0 += 1;
            }
            while r1 > r0 && self.top + (r1 - 1) as f32 * p >= wy1 {
                r1 -= 1;
            }

            for r in r0..r1 {
                let row_base = r * self.cols;
                for c in c0..c1 {
                    holes[row_base + c] = true;
                }
            }
        }
    }

    /// Optimal maximum matching on the open bipartite grid via Berge's lemma
    /// BFS augmenting paths. Uses only fixed stack buffers and zero recursion.
    fn maximise(self, cells: &mut [Cell]) {
        let count = cells.len();
        for gap in 0..count {
            if cells[gap] == Cell::Stud && self.even(gap) {
                let (nbrs, nlen) = self.neighbours(gap);
                for &pin in &nbrs[..nlen] {
                    if cells[pin] == Cell::Stud {
                        Exchange {
                            gap: gap as u8,
                            pin: pin as u8,
                        }
                        .seat(cells);
                        break;
                    }
                }
            }
        }
        let mut parent = [NONE; LIMIT];
        let mut queue = [0u8; LIMIT];
        loop {
            for slot in &mut parent[..count] {
                *slot = NONE;
            }
            let mut q_len = 0usize;
            for (i, &cell) in cells.iter().enumerate() {
                if cell == Cell::Stud && self.even(i) {
                    queue[q_len] = i as u8;
                    q_len += 1;
                }
            }
            let mut cursor = 0usize;
            let mut found = NONE;
            'search: while cursor < q_len {
                let gap = queue[cursor] as usize;
                cursor += 1;
                let (nbrs, nlen) = self.neighbours(gap);
                for &pin in &nbrs[..nlen] {
                    if parent[pin] != NONE || cells[pin] == Cell::Hole {
                        continue;
                    }
                    parent[pin] = gap as u8;
                    if let Cell::Joint(next) = cells[pin] {
                        if q_len < LIMIT {
                            queue[q_len] = next;
                            q_len += 1;
                        }
                    } else {
                        found = pin as u8;
                        break 'search;
                    }
                }
            }
            if found == NONE {
                return;
            }
            let mut pin = found as usize;
            loop {
                let gap = parent[pin] as usize;
                let back = cells[gap];
                cells[gap] = Cell::Joint(pin as u8);
                cells[pin] = Cell::Joint(gap as u8);
                let Cell::Joint(previous) = back else {
                    break;
                };
                pin = previous as usize;
            }
        }
    }

    /// Preserves every still-legal existing joint, pairs newly exposed strips
    /// in isolation first, then records only the augmenting-path exchanges.
    fn repair(
        self,
        cells: &mut [Cell],
        holes: &[bool; LIMIT],
        path_out: &mut [Exchange; LIMIT],
    ) -> usize {
        let count = cells.len();
        let mut fresh = [false; LIMIT];
        let mut any_fresh = false;
        for i in 0..count {
            if holes[i] {
                cells[i] = Cell::Hole;
            } else if cells[i] == Cell::Hole {
                cells[i] = Cell::Stud;
                fresh[i] = true;
                any_fresh = true;
            } else if let Cell::Joint(other) = cells[i] {
                if holes[other as usize] {
                    cells[i] = Cell::Stud;
                }
            }
        }
        if any_fresh {
            let mut strip = [Cell::Hole; LIMIT];
            for i in 0..count {
                if fresh[i] {
                    strip[i] = Cell::Stud;
                }
            }
            self.maximise(&mut strip[..count]);
            for i in 0..count {
                if strip[i] != Cell::Hole {
                    cells[i] = strip[i];
                }
            }
        }
        let mut target = [Cell::Hole; LIMIT];
        target[..count].copy_from_slice(cells);
        self.maximise(&mut target[..count]);
        let mut path_len = 0usize;
        for i in 0..count {
            if !self.even(i) || cells[i] != Cell::Stud {
                continue;
            }
            let mut gap = i;
            while let Cell::Joint(pin_u8) = target[gap] {
                if path_len >= LIMIT {
                    break;
                }
                path_out[path_len] = Exchange {
                    gap: gap as u8,
                    pin: pin_u8,
                };
                path_len += 1;
                let Cell::Joint(next) = cells[pin_u8 as usize] else {
                    break;
                };
                gap = next as usize;
            }
        }
        path_len
    }
}

pub struct Board {
    pub grid: Grid,
    pub cells: [Cell; LIMIT],
    pub holes: [bool; LIMIT],
    pub path: [Exchange; LIMIT],
    pub path_len: usize,
    pub index: usize,
    pub fraction: f32,
    step_ms: f32,
    elapsed_ms: f32,
}

impl Board {
    pub const fn empty() -> Self {
        Self {
            grid: Grid::EMPTY,
            cells: [Cell::Hole; LIMIT],
            holes: [false; LIMIT],
            path: [Exchange::ZERO; LIMIT],
            path_len: 0,
            index: 0,
            fraction: 0.0,
            step_ms: STEP_MS,
            elapsed_ms: 0.0,
        }
    }

    /// Initializes a settled board fitted around the current `holes`.
    pub fn reset_settled(&mut self, grid: Grid, holes: &[bool; LIMIT]) {
        self.grid = grid;
        let count = grid.count();
        for i in 0..count {
            self.cells[i] = Cell::Hole;
            self.holes[i] = holes[i];
        }
        let len = grid.repair(&mut self.cells[..count], &self.holes, &mut self.path);
        for step in 0..len {
            self.path[step].seat(&mut self.cells[..count]);
        }
        self.path_len = 0;
        self.index = 0;
        self.fraction = 0.0;
        self.step_ms = STEP_MS;
        self.elapsed_ms = 0.0;
    }

    pub fn current(&self) -> Option<Exchange> {
        if self.index < self.path_len {
            Some(self.path[self.index])
        } else {
            None
        }
    }

    pub const fn is_animating(&self) -> bool {
        self.index < self.path_len
    }

    /// Advances any active repair by `dt_ms` and re-plans if `new_holes` changed.
    /// Returns `true` while an augmenting-path repair remains in flight.
    pub fn advance(&mut self, dt_ms: f32, new_holes: &[bool; LIMIT]) -> bool {
        let count = self.grid.count();
        if count == 0 {
            return false;
        }
        if self.is_animating() && dt_ms > 0.0 {
            self.elapsed_ms += dt_ms;
            while self.index < self.path_len
                && (self.index + 1) as f32 * self.step_ms <= self.elapsed_ms
            {
                self.path[self.index].seat(&mut self.cells[..count]);
                self.index += 1;
            }
            if self.index < self.path_len {
                let in_step = self.elapsed_ms - self.index as f32 * self.step_ms;
                self.fraction = clamp01(in_step / self.step_ms);
            } else {
                self.path_len = 0;
                self.index = 0;
                self.fraction = 0.0;
                self.elapsed_ms = 0.0;
            }
        }
        let mut same = true;
        for i in 0..count {
            if self.holes[i] != new_holes[i] {
                same = false;
                break;
            }
        }
        if same {
            return self.is_animating();
        }
        if let Some(change) = self.current() {
            if self.fraction >= 0.5 {
                change.seat(&mut self.cells[..count]);
            }
        }
        self.holes[..count].copy_from_slice(&new_holes[..count]);
        self.path_len = self
            .grid
            .repair(&mut self.cells[..count], &self.holes, &mut self.path);
        self.index = 0;
        self.fraction = 0.0;
        self.elapsed_ms = 0.0;
        self.step_ms = STEP_MS.min(MAX_REPAIR_MS / self.path_len.max(1) as f32);
        self.is_animating()
    }
}
