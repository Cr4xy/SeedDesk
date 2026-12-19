//! Orthogonal cuts make a bipartite graph. Each odd square anchors one
//! piece. Its other end can slide across the pin or pivot around it.

use super::{Inlay, Preference, Rect, SceneRect};

const LIMIT: usize = 192;
const SIDE: i32 = 32;
const MAX_REPAIR: u64 = 4_800_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cell {
    Hole,
    Stud,
    Joint(usize),
}

use Cell::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Exchange {
    pub gap: usize,
    pub pin: usize,
}

impl Exchange {
    fn seat(self, cells: &mut [Cell]) {
        if let Joint(freed) = cells[self.pin] {
            cells[freed] = Stud;
        }
        cells[self.gap] = Joint(self.pin);
        cells[self.pin] = Joint(self.gap);
    }
}

#[derive(Clone, Copy)]
pub(super) struct Grid {
    pub left: i32,
    pub top: i32,
    pub pitch: i32,
    pub cols: usize,
    pub rows: usize,
    pub prefer: Preference,
}

impl Grid {
    pub fn new(area: Rect, spec: Inlay) -> Option<Self> {
        // Leave room for the stringing around the outside. Raise the
        // pitch in a bounded binary search, also on very long displays.
        let (w, h) = (area.width - 24, area.height - 24);
        let mut lo = i32::from(spec.cut);
        let mut hi = w.max(h).max(lo);
        while lo < hi {
            let p = (hi + lo) / 2;
            let (cols, rows) = (w / p, h / p);
            if cols.max(rows) > SIDE || (cols * rows) as usize > LIMIT {
                lo = p + 1;
            } else {
                hi = p;
            }
        }
        let (cols, rows) = (w / lo, h / lo);
        (cols > 0 && rows > 0).then_some(Self {
            left: area.x + (area.width - cols * lo) / 2,
            top: area.y + (area.height - rows * lo) / 2,
            pitch: lo,
            cols: cols as usize,
            rows: rows as usize,
            prefer: spec.prefer,
        })
    }

    pub fn count(self) -> usize {
        self.rows * self.cols
    }

    pub fn cell(self, i: usize) -> Rect {
        Rect {
            x: self.left + (i % self.cols) as i32 * self.pitch,
            y: self.top + (i / self.cols) as i32 * self.pitch,
            width: self.pitch,
            height: self.pitch,
        }
    }

    pub fn even(self, i: usize) -> bool {
        (i % self.cols + i / self.cols).is_multiple_of(2)
    }

    fn neighbours(self, i: usize) -> impl Iterator<Item = usize> {
        let (x, y) = (i % self.cols, i / self.cols);
        let along = match self.prefer {
            Preference::Rows => true,
            Preference::Columns => false,
            Preference::Basket => (x / 2 + y / 2).is_multiple_of(2),
        };
        let mut a = [
            (x + 1 < self.cols).then_some(i + 1),
            (x > 0).then(|| i - 1),
            (y + 1 < self.rows).then_some(i + self.cols),
            (y > 0).then(|| i - self.cols),
        ];
        if x % 2 == 1 {
            a.swap(0, 1);
        }
        if y % 2 == 1 {
            a.swap(2, 3);
        }
        if !along {
            a.rotate_left(2);
        }
        a.into_iter().flatten()
    }

    fn holes(self, walls: &[Rect]) -> Vec<bool> {
        (0..self.count())
            .map(|i| {
                let cell = SceneRect::from_logical(self.cell(i));
                walls.iter().any(|&wall| cell.intersects(wall))
            })
            .collect()
    }

    /// Augmenting-path search from unmatched even cells (optimal by Berge's lemma); at most
    /// LIMIT/2 + 1 passes checking <=4 edges per cell, with no recursion or backtracking.
    fn maximise(self, cells: &mut [Cell]) {
        for gap in 0..cells.len() {
            if cells[gap] == Stud && self.even(gap) {
                if let Some(pin) = self.neighbours(gap).find(|&p| cells[p] == Stud) {
                    Exchange { gap, pin }.seat(cells);
                }
            }
        }
        let mut queue = Vec::with_capacity(cells.len());
        loop {
            let mut parent = [LIMIT; LIMIT];
            queue.clear();
            queue.extend((0..cells.len()).filter(|&i| cells[i] == Stud && self.even(i)));
            let mut cursor = 0;
            let end = 'search: loop {
                let Some(&gap) = queue.get(cursor) else {
                    return;
                };
                cursor += 1;
                for pin in self.neighbours(gap) {
                    if parent[pin] != LIMIT || cells[pin] == Hole {
                        continue;
                    }
                    parent[pin] = gap;
                    if let Joint(next) = cells[pin] {
                        queue.push(next);
                    } else {
                        break 'search pin;
                    }
                }
            };
            let mut pin = end;
            loop {
                let gap = parent[pin];
                let back = cells[gap];
                cells[gap] = Joint(pin);
                cells[pin] = Joint(gap);
                let Joint(previous) = back else {
                    break;
                };
                pin = previous;
            }
        }
    }

    /// Preserve every legal old joint and lay pairs of newly uncovered
    /// squares first. Then animate only the augmenting components of the
    /// symmetric difference. A cycle could just churn settled wood.
    fn repair(self, cells: &mut [Cell], holes: &[bool]) -> Vec<Exchange> {
        let mut fresh = [false; LIMIT];
        for (i, cell) in cells.iter_mut().enumerate() {
            if holes[i] {
                *cell = Hole;
            } else if *cell == Hole {
                *cell = Stud;
                fresh[i] = true;
            } else if matches!(*cell, Joint(other) if holes[other]) {
                *cell = Stud;
            }
        }
        // Fit newly exposed strips in isolation without moving old wood; even starting on an odd
        // square, this avoids leaving arbitrary end gaps that repair could take as shortcuts.
        if fresh[..cells.len()].contains(&true) {
            let mut strip = vec![Hole; cells.len()];
            for (i, c) in strip.iter_mut().enumerate() {
                if fresh[i] {
                    *c = Stud;
                }
            }
            self.maximise(&mut strip);
            for (cell, new) in cells.iter_mut().zip(strip) {
                if new != Hole {
                    *cell = new;
                }
            }
        }
        let mut target = cells.to_vec();
        self.maximise(&mut target);
        let mut path = Vec::new();
        for i in 0..cells.len() {
            if !self.even(i) || cells[i] != Stud {
                continue;
            }
            let mut gap = i;
            while let Joint(pin) = target[gap] {
                path.push(Exchange { gap, pin });
                let Joint(next) = cells[pin] else {
                    break;
                };
                gap = next;
            }
        }
        path
    }
}

#[derive(Clone)]
pub(super) struct Board {
    pub grid: Grid,
    pub cells: Vec<Cell>,
    pub path: Vec<Exchange>,
    pub index: usize,
    pub fraction: f32,
    step: u64,
    since: u64,
    holes: Vec<bool>,
}

impl Board {
    pub fn new(grid: Grid, walls: &[Rect]) -> Self {
        let holes = grid.holes(walls);
        let mut cells = vec![Hole; grid.count()];
        for movement in grid.repair(&mut cells, &holes) {
            movement.seat(&mut cells);
        }
        Self {
            grid,
            cells,
            path: vec![],
            index: 0,
            fraction: 0.,
            step: 1,
            since: 0,
            holes,
        }
    }

    pub fn current(&self) -> Option<Exchange> {
        self.path.get(self.index).copied()
    }

    pub fn advance(&mut self, now: u64, walls: &[Rect], spec: Inlay) -> bool {
        // Solve the old timeline up to the edit, independently of how
        // many refreshes were drawn. Never queue work behind stale holes.
        let moving = self.current().is_some();
        if moving {
            let t = now.saturating_sub(self.since);
            while self.index < self.path.len() && (self.index as u64 + 1) * self.step <= t {
                self.path[self.index].seat(&mut self.cells);
                self.index += 1;
            }
            self.fraction = if self.current().is_some() {
                (t % self.step) as f32 / self.step as f32
            } else {
                0.
            };
        }
        let holes = self.grid.holes(walls);
        if holes == self.holes {
            return moving;
        }
        if let Some(change) = self.current().filter(|_| self.fraction >= 0.5) {
            change.seat(&mut self.cells);
        }
        self.holes = holes;
        self.path = self.grid.repair(&mut self.cells, &self.holes);
        self.step =
            (u64::from(spec.step_ms) * 1000).min(MAX_REPAIR / self.path.len().max(1) as u64);
        self.since = now;
        self.fraction = 0.;
        self.index = 0;
        true
    }
}
