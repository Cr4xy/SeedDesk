//! A grain descends under gravity and friction. Scan from the floor up so no
//! grain moves twice in a tick. Walls are a separate mask: when windows move
//! or open onto sand, covered grains are displaced into nearby open space
//! whenever a reachable path exists, and stay conserved underneath when none
//! does.

use super::{Granular, Rect};
use std::collections::VecDeque;

const TICK: u64 = 5_000;
const MAX_STEPS: u64 = 32;
const LIP: usize = 7;
// Short piles slide intact in front of a moving edge; wider dunes shear up into
// a bow wave via the flood-fill pass.
const HORIZONTAL_PUSH_LIMIT: usize = 20;
const DOWN_PUSH_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CellBox {
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
}

#[derive(Clone, Copy, Debug)]
struct WallMove {
    old: CellBox,
    new: CellBox,
}

fn morton(x: usize, y: usize) -> u32 {
    fn split(mut v: u32) -> u32 {
        v = (v | (v << 8)) & 0x00ff_00ff;
        v = (v | (v << 4)) & 0x0f0f_0f0f;
        v = (v | (v << 2)) & 0x3333_3333;
        (v | (v << 1)) & 0x5555_5555
    }
    split(x as u32) | (split(y as u32) << 1)
}

fn overlap_area(a: Rect, b: Rect) -> i64 {
    let w = i64::from(a.right().min(b.right()) - a.x.max(b.x));
    let h = i64::from(a.bottom().min(b.bottom()) - a.y.max(b.y));
    if w > 0 && h > 0 {
        w * h
    } else {
        0
    }
}

fn center_distance_sq(a: Rect, b: Rect) -> i64 {
    let dx = i64::from(a.x + a.right()) - i64::from(b.x + b.right());
    let dy = i64::from(a.y + a.bottom()) - i64::from(b.y + b.bottom());
    dx * dx + dy * dy
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Grain {
    pub mineral: u8,
    pub facet: u8,
    speed: u8,
    fraction: u8,
}

#[derive(Clone)]
pub(super) struct Bed {
    pub spec: Granular,
    pub area: Rect,
    pub cols: usize,
    pub rows: usize,
    pub dx: i32,
    pub dy: i32,
    pub source: usize,
    pub cells: Vec<Grain>,
    pub covered: Vec<bool>,
    pub issued: usize,
    pub active: bool,
    walls: Vec<Rect>,
    credit: u16,
    clock: u64,
    debt: u64,
    tick: usize,
    // Bounds on the non-empty span of every row.
    spans: Vec<(usize, usize)>,
}

impl Bed {
    pub fn new(spec: Granular, area: Rect, now: u64) -> Self {
        let dx = i32::from(spec.pitch).max((area.width + 383) / 384);
        let dy = (dx * 2 / 3).max(3).max((area.height + 287) / 288);
        let cols = (area.width / dx) as usize;
        let rows = ((area.height - 74) / dy) as usize;
        Self {
            spec,
            area,
            cols,
            rows,
            dx,
            dy,
            source: (cols * usize::from(spec.source) / 1000).clamp(LIP, cols - LIP),
            cells: vec![Grain::default(); cols * rows],
            covered: vec![false; cols * rows],
            spans: vec![(cols, 0); rows],
            walls: Vec::new(),
            issued: 0,
            active: true,
            credit: 0,
            clock: now,
            debt: 0,
            tick: 0,
        }
    }

    pub fn x(&self, col: usize) -> i32 {
        self.area.x + (self.area.width - self.cols as i32 * self.dx) / 2 + col as i32 * self.dx
    }

    pub fn y(&self, row: usize) -> i32 {
        self.area.bottom() - (self.rows - row) as i32 * self.dy
    }

    fn cell_box(&self, wall: Rect) -> Option<CellBox> {
        // Round outwards. Even a single logical pixel of support
        // intercepts a falling grain, including at a tile boundary.
        let left = (wall.x - self.x(0)).max(0) / self.dx;
        let right = ((wall.right() - self.x(0) + self.dx - 1) / self.dx).min(self.cols as i32);
        let top = (wall.y - self.y(0)).max(0) / self.dy;
        let bottom = ((wall.bottom() - self.y(0) + self.dy - 1) / self.dy).min(self.rows as i32);
        (left < right && top < bottom).then_some(CellBox {
            left: left as usize,
            right: right as usize,
            top: top as usize,
            bottom: bottom as usize,
        })
    }

    fn apply_walls(&mut self, walls: &[Rect]) {
        self.covered.fill(false);
        for &wall in walls {
            if let Some(b) = self.cell_box(wall) {
                for y in b.top..b.bottom {
                    let base = y * self.cols;
                    self.covered[base + b.left..base + b.right].fill(true);
                }
            }
        }
    }

    pub fn refill(&mut self, now: u64, walls: Vec<Rect>) {
        self.cells.fill(Grain::default());
        self.spans.fill((self.cols, 0));
        self.issued = 0;
        self.credit = 0;
        self.debt = 0;
        self.tick = 0;
        self.clock = now;
        self.active = true;
        self.apply_walls(&walls);
        self.walls = walls;
    }

    fn match_walls(&self, old_walls: &[Rect], new_walls: &[Rect]) -> Vec<WallMove> {
        let mut old_used = vec![false; old_walls.len()];
        let mut new_used = vec![false; new_walls.len()];
        // Stationary windows match first and need no directional push.
        for (ni, &nw) in new_walls.iter().enumerate() {
            if let Some(oi) = old_walls
                .iter()
                .enumerate()
                .position(|(oi, &ow)| !old_used[oi] && ow == nw)
            {
                old_used[oi] = true;
                new_used[ni] = true;
            }
        }
        let mut moves = Vec::new();
        // Match pure translations (drags, throws, keyboard moves) by equal
        // dimensions and nearest centre before falling back to overlaps.
        loop {
            let mut best: Option<(i64, usize, usize)> = None;
            for (ni, &nw) in new_walls.iter().enumerate() {
                if new_used[ni] {
                    continue;
                }
                for (oi, &ow) in old_walls.iter().enumerate() {
                    if old_used[oi] || (ow.width, ow.height) != (nw.width, nw.height) {
                        continue;
                    }
                    let dist = center_distance_sq(ow, nw);
                    if best.is_none_or(|(d, _, _)| dist < d) {
                        best = Some((dist, oi, ni));
                    }
                }
            }
            let Some((_, oi, ni)) = best else { break };
            old_used[oi] = true;
            new_used[ni] = true;
            if let (Some(old), Some(new)) =
                (self.cell_box(old_walls[oi]), self.cell_box(new_walls[ni]))
            {
                moves.push(WallMove { old, new });
            }
        }
        // Match resizes by largest remaining overlap area.
        loop {
            let mut best: Option<(i64, usize, usize)> = None;
            for (ni, &nw) in new_walls.iter().enumerate() {
                if new_used[ni] {
                    continue;
                }
                for (oi, &ow) in old_walls.iter().enumerate() {
                    if old_used[oi] {
                        continue;
                    }
                    let area = overlap_area(ow, nw);
                    if area > 0 && best.is_none_or(|(a, _, _)| area > a) {
                        best = Some((area, oi, ni));
                    }
                }
            }
            let Some((_, oi, ni)) = best else { break };
            old_used[oi] = true;
            new_used[ni] = true;
            if let (Some(old), Some(new)) =
                (self.cell_box(old_walls[oi]), self.cell_box(new_walls[ni]))
            {
                moves.push(WallMove { old, new });
            }
        }
        moves
    }

    fn step_coord(&self, x: usize, y: usize, sx: isize, sy: isize) -> Option<(usize, usize)> {
        let nx = x as isize + sx;
        let ny = y as isize + sy;
        if nx < 0 || ny < 0 || nx >= self.cols as isize || ny >= self.rows as isize {
            return None;
        }
        Some((nx as usize, ny as usize))
    }

    fn push_line(
        &mut self,
        x: usize,
        y: usize,
        sx: isize,
        sy: isize,
        max_sand: usize,
        old_covered: &[bool],
    ) -> bool {
        let src = y * self.cols + x;
        if self.cells[src].mineral == 0 || !self.covered[src] || old_covered[src] {
            return false;
        }
        let Some((mut cx, mut cy)) = self.step_coord(x, y, sx, sy) else {
            return false;
        };
        while self.covered[cy * self.cols + cx] {
            if old_covered[cy * self.cols + cx] {
                return false;
            }
            let Some(next) = self.step_coord(cx, cy, sx, sy) else {
                return false;
            };
            (cx, cy) = next;
        }
        let entry = (cx, cy);
        let mut sand_len = 0;
        loop {
            let idx = cy * self.cols + cx;
            if self.covered[idx] {
                return false;
            }
            if self.cells[idx].mineral == 0 {
                break;
            }
            if sand_len == max_sand {
                return false;
            }
            sand_len += 1;
            let Some(next) = self.step_coord(cx, cy, sx, sy) else {
                return false;
            };
            (cx, cy) = next;
        }
        while (cx, cy) != entry {
            let (px, py) = ((cx as isize - sx) as usize, (cy as isize - sy) as usize);
            let mut g = self.cells[py * self.cols + px];
            g.speed = 0;
            g.fraction = 0;
            self.put(cy * self.cols + cx, g);
            cx = px;
            cy = py;
        }
        let mut moving = std::mem::take(&mut self.cells[src]);
        moving.speed = 0;
        moving.fraction = 0;
        self.put(entry.1 * self.cols + entry.0, moving);
        true
    }

    fn displace_components(
        &mut self,
        sources: &[usize],
        group_mask: impl Fn(&Self, usize) -> bool,
        passable: impl Fn(&Self, usize) -> bool,
        dirs: [(isize, isize); 4],
    ) {
        if sources.is_empty() {
            return;
        }
        let n = self.cols * self.rows;
        let mut is_source = vec![false; n];
        for &i in sources {
            is_source[i] = true;
        }
        let mut grouped = vec![false; n];
        let mut visited = vec![0_u32; n];
        let mut comp_mark = vec![0_u32; n];
        let mut stamp = 0_u32;
        let mut comp_id = 0_u32;
        let mut queue = VecDeque::new();
        let mut comp = Vec::new();
        let mut targets = Vec::new();
        let mut chosen = Vec::new();
        for &seed in sources {
            if grouped[seed] {
                continue;
            }
            comp.clear();
            queue.clear();
            grouped[seed] = true;
            queue.push_back(seed);
            while let Some(u) = queue.pop_front() {
                if is_source[u] {
                    comp.push(u);
                }
                let x = u % self.cols;
                let y = u / self.cols;
                for &(dx, dy) in &dirs {
                    let Some((nx, ny)) = self.step_coord(x, y, dx, dy) else {
                        continue;
                    };
                    let v = ny * self.cols + nx;
                    if !grouped[v] && group_mask(self, v) {
                        grouped[v] = true;
                        queue.push_back(v);
                    }
                }
            }
            if comp.is_empty() {
                continue;
            }
            stamp += 1;
            targets.clear();
            queue.clear();
            for &i in &comp {
                visited[i] = stamp;
                queue.push_back(i);
            }
            while let Some(u) = queue.pop_front() {
                let x = u % self.cols;
                let y = u / self.cols;
                for &(dx, dy) in &dirs {
                    let Some((nx, ny)) = self.step_coord(x, y, dx, dy) else {
                        continue;
                    };
                    let v = ny * self.cols + nx;
                    if visited[v] == stamp || !passable(self, v) {
                        continue;
                    }
                    visited[v] = stamp;
                    if !self.covered[v] && self.cells[v].mineral == 0 {
                        targets.push(v);
                        if targets.len() == comp.len() {
                            queue.clear();
                            break;
                        }
                    }
                    queue.push_back(v);
                }
            }
            if targets.is_empty() {
                continue;
            }
            chosen.clear();
            if targets.len() == comp.len() {
                chosen.extend_from_slice(&comp);
            } else {
                comp_id += 1;
                for &i in &comp {
                    comp_mark[i] = comp_id;
                }
                stamp += 1;
                queue.clear();
                for &t in &targets {
                    visited[t] = stamp;
                    queue.push_back(t);
                }
                while let Some(u) = queue.pop_front() {
                    let x = u % self.cols;
                    let y = u / self.cols;
                    for &(dx, dy) in &dirs {
                        let Some((nx, ny)) = self.step_coord(x, y, dx, dy) else {
                            continue;
                        };
                        let v = ny * self.cols + nx;
                        if visited[v] == stamp || !passable(self, v) {
                            continue;
                        }
                        visited[v] = stamp;
                        if comp_mark[v] == comp_id {
                            chosen.push(v);
                            if chosen.len() == targets.len() {
                                queue.clear();
                                break;
                            }
                        }
                        queue.push_back(v);
                    }
                }
            }
            let count = chosen.len().min(targets.len());
            chosen.truncate(count);
            targets.truncate(count);
            chosen.sort_unstable_by_key(|&i| morton(i % self.cols, i / self.cols));
            targets.sort_unstable_by_key(|&i| morton(i % self.cols, i / self.cols));
            let grains: Vec<Grain> = chosen
                .iter()
                .map(|&src| {
                    let mut g = std::mem::take(&mut self.cells[src]);
                    g.speed = 0;
                    g.fraction = 0;
                    g
                })
                .collect();
            for (&dst, grain) in targets.iter().zip(grains) {
                self.put(dst, grain);
            }
        }
    }

    fn mask(&mut self, walls: Vec<Rect>) {
        if self.issued == 0 {
            self.apply_walls(&walls);
            self.walls = walls;
            return;
        }
        let old_covered = self.covered.clone();
        self.apply_walls(&walls);
        let old_walls = std::mem::replace(&mut self.walls, walls);
        let has_covered_grain = (0..self.rows).any(|y| {
            let (start, end) = self.spans[y];
            let base = y * self.cols;
            (start..end).any(|x| self.covered[base + x] && self.cells[base + x].mineral != 0)
        });
        if !has_covered_grain {
            return;
        }
        let moves = self.match_walls(&old_walls, &self.walls);
        // Pass 1: directional edge push preserves strata for lifted piles and
        // short sideways sweeps before wide dunes mound up in Pass 2.
        let mut net_vx = 0_isize;
        let mut net_vy = 0_isize;
        for mv in &moves {
            net_vx += (mv.new.left + mv.new.right) as isize - (mv.old.left + mv.old.right) as isize;
            net_vy += (mv.new.top + mv.new.bottom) as isize - (mv.old.top + mv.old.bottom) as isize;
            if mv.new.top < mv.old.top {
                let end = mv.old.top.min(mv.new.bottom);
                for y in mv.new.top..end {
                    for x in mv.new.left..mv.new.right {
                        self.push_line(x, y, 0, -1, self.rows, &old_covered);
                    }
                }
            }
            if mv.new.right > mv.old.right {
                let start = mv.old.right.max(mv.new.left);
                for y in mv.new.top..mv.new.bottom {
                    for x in (start..mv.new.right).rev() {
                        self.push_line(x, y, 1, 0, HORIZONTAL_PUSH_LIMIT, &old_covered);
                    }
                }
            }
            if mv.new.left < mv.old.left {
                let end = mv.old.left.min(mv.new.right);
                for y in mv.new.top..mv.new.bottom {
                    for x in mv.new.left..end {
                        self.push_line(x, y, -1, 0, HORIZONTAL_PUSH_LIMIT, &old_covered);
                    }
                }
            }
            if mv.new.bottom > mv.old.bottom {
                let start = mv.old.bottom.max(mv.new.top);
                for y in (start..mv.new.bottom).rev() {
                    for x in mv.new.left..mv.new.right {
                        self.push_line(x, y, 0, 1, DOWN_PUSH_LIMIT, &old_covered);
                    }
                }
            }
        }
        let dirs = if net_vx.abs() > net_vy.abs() {
            if net_vx > 0 {
                [(1, 0), (0, -1), (0, 1), (-1, 0)]
            } else {
                [(-1, 0), (0, -1), (0, 1), (1, 0)]
            }
        } else if net_vy < 0 {
            [(0, -1), (-1, 0), (1, 0), (0, 1)]
        } else {
            [(-1, 0), (1, 0), (0, -1), (0, 1)]
        };
        // Pass 2: displace any remaining newly-covered grains without crossing
        // the persistent solid core of a moving window.
        let mut newly_covered = Vec::new();
        for y in 0..self.rows {
            let (start, end) = self.spans[y];
            let base = y * self.cols;
            for x in start..end {
                let i = base + x;
                if self.cells[i].mineral != 0 && self.covered[i] && !old_covered[i] {
                    newly_covered.push(i);
                }
            }
        }
        self.displace_components(
            &newly_covered,
            |bed, v| bed.covered[v] && !old_covered[v],
            |bed, v| !(old_covered[v] && bed.covered[v]),
            dirs,
        );
        // Pass 3: when a covering window shrinks or unmaximizes, release
        // previously-trapped grains that now touch open space without letting
        // them cross empty solid window interior.
        let any_uncovered = old_covered
            .iter()
            .zip(&self.covered)
            .any(|(&old, &new)| old && !new);
        if any_uncovered {
            let mut trapped = Vec::new();
            for y in 0..self.rows {
                let (start, end) = self.spans[y];
                let base = y * self.cols;
                for x in start..end {
                    let i = base + x;
                    if self.cells[i].mineral != 0 && self.covered[i] {
                        trapped.push(i);
                    }
                }
            }
            self.displace_components(
                &trapped,
                |bed, v| bed.covered[v] && bed.cells[v].mineral != 0,
                |bed, v| !bed.covered[v] || bed.cells[v].mineral != 0,
                [(-1, 0), (1, 0), (0, -1), (0, 1)],
            );
        }
    }

    // Advance to the observation under the previous supports. Limit
    // work per frame after a delay. Keep catching up while supports
    // stand still. A resting pile never accrues time for an avalanche.
    pub fn advance(&mut self, now: u64, walls: Vec<Rect>) -> bool {
        let elapsed = now.saturating_sub(self.clock);
        self.clock = now;
        let mut changed = false;
        if self.active {
            self.debt = self.debt.saturating_add(elapsed);
            for _ in 0..(self.debt / TICK).min(MAX_STEPS) {
                self.debt -= TICK;
                changed |= self.step();
                if !self.active {
                    self.debt = 0;
                    break;
                }
            }
        }
        if self.walls != walls {
            // Retain the fixed clock's sub-tick phase. Any unprocessed
            // whole ticks belonged to the old mask, so they must never
            // release grains through an opening we have only just seen.
            self.debt %= TICK;
            self.mask(walls);
            self.active = true;
            changed = true;
        }
        changed
    }

    fn vacant(&self, i: usize) -> bool {
        self.cells[i].mineral == 0 && !self.covered[i]
    }

    fn open(&self, i: usize, x: usize) -> bool {
        // An aperture between two solid shoulders needs at least two
        // free cells. A one-cell throat holds an arch across its lip.
        self.vacant(i)
            && (x == 0 || x + 1 == self.cols || !self.covered[i - 1] || !self.covered[i + 1])
    }

    fn destination(&self, i: usize, x: usize, grain: Grain) -> Option<usize> {
        let below = i + self.cols;
        if below >= self.cells.len() || self.covered[i] {
            return None;
        }
        if self.vacant(below) {
            return self.open(below, x).then_some(below);
        }
        // A rough grain stays at rest on a one-in-two slope. A smoother
        // one can roll another cell along the exposed surface, but never
        // past another grain or through a wall. Prefer the nearest drop.
        let reach = 3 - usize::from(self.spec.friction[usize::from(grain.mineral) - 1]);
        let mut left = x > 0;
        let mut right = x + 1 < self.cols;
        for d in 1..=reach {
            left = left && d <= x && self.vacant(i - d);
            right = right && x + d < self.cols && self.vacant(i + d);
            let l = left && self.open(below - d, x - d);
            let r = right && self.open(below + d, x + d);
            if l || r {
                let roll_left = l && (!r || (self.tick ^ i ^ usize::from(grain.facet)) & 1 == 0);
                return Some(if roll_left { below - d } else { below + d });
            }
        }
        None
    }

    fn put(&mut self, i: usize, grain: Grain) {
        let x = i % self.cols;
        let (start, end) = &mut self.spans[i / self.cols];
        *start = (*start).min(x);
        *end = (*end).max(x + 1);
        self.cells[i] = grain;
    }

    fn pour(&mut self) -> bool {
        if self.issued == self.spec.charge() {
            return false;
        }
        self.credit = (self.credit + self.spec.rate).min(600);
        if self.credit < 200 {
            self.active = true;
            return false;
        }
        let [a, b, c] = self.spec.strata.map(usize::from);
        let before = self.issued;
        while self.credit >= 200 && self.issued < self.spec.charge() {
            let seed = (self.issued as u32 + 1).wrapping_mul(0x9e37_79b9);
            let facet = ((seed >> 21) ^ (seed >> 9)) as u8;
            let Some(i) = (0..LIP)
                .map(|k| self.source - LIP / 2 + (usize::from(facet) + k * 3) % LIP)
                .find(|&i| self.vacant(i))
            else {
                break;
            };
            let layer = self.issued % (a + b + c);
            let mineral = if layer < a {
                1
            } else if layer < a + b {
                2
            } else {
                3
            };
            self.put(
                i,
                Grain {
                    mineral,
                    facet,
                    speed: 112,
                    fraction: 0,
                },
            );
            self.credit -= 200;
            self.issued += 1;
            self.active = true;
        }
        self.issued != before
    }

    fn step(&mut self) -> bool {
        self.active = false;
        self.tick = self.tick.wrapping_add(1);
        let mut changed = false;
        for y in (0..self.rows).rev() {
            let (start, end) = std::mem::replace(&mut self.spans[y], (self.cols, 0));
            for col in start..end {
                let x = if self.tick & 1 == 0 {
                    col
                } else {
                    end - 1 - (col - start)
                };
                let i = y * self.cols + x;
                let mut grain = self.cells[i];
                if grain.mineral == 0 {
                    continue;
                }
                if let Some(to) = self.destination(i, x, grain) {
                    self.active = true;
                    // Different contacts break loose at slightly different
                    // times when a broad ledge disappears at once.
                    if grain.speed == 0 {
                        grain.fraction = grain.facet / 2;
                    }
                    grain.speed = grain.speed.saturating_add(self.spec.gravity);
                    // Sliding dissipates vertical momentum at each contact.
                    if to != i + self.cols {
                        grain.speed = grain.speed.clamp(88, 136);
                    }
                    let carry;
                    (grain.fraction, carry) = grain.fraction.overflowing_add(grain.speed);
                    if carry {
                        self.cells[i] = Grain::default();
                        self.put(to, grain);
                        changed = true;
                        continue;
                    }
                } else {
                    grain.speed = 0;
                    grain.fraction = 0;
                }
                self.put(i, grain);
            }
        }
        self.pour() || changed
    }
}
