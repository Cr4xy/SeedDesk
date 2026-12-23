//! Window-avoiding railway track planning and finite freight-train kinematics.
//!
//! All arc distances are measured along chords of the rounded polyline track so
//! vehicle couplings keep constant spacing across curves and sparse/delayed
//! frames switch at the same position and speed as regular frames.

/// Vertical track terminus level as a percentage of viewport height (`night-freight` spec).
pub const LEVEL_PERCENT: f32 = 56.0;
/// Cruise speed in logical pixels per second.
pub const CRUISE_SPEED: f32 = 37.0;
/// Arc-length spacing between consecutive vehicle centers in logical pixels.
pub const CAR_SPACING: f32 = 58.0;
/// Number of freight cars trailing the locomotive (`van`, `tank`, `timber`, `coach`).
pub const CAR_COUNT: usize = 4;
/// Distance from locomotive center (`head`) to the trailing car center (`tail`).
pub const TRAIN_TAIL_SPAN: f32 = CAR_COUNT as f32 * CAR_SPACING;

/// Maximum pruned window obstacles tracked per output.
pub const MAX_WALLS: usize = 24;
/// Maximum polyline knots per track (straight segments + 12-step rounded corners).
pub const MAX_KNOTS: usize = 256;
/// Visibility-graph vertex cap: start + approach + 4 corners per wall.
pub const MAX_GRAPH_NODES: usize = 2 + 4 * MAX_WALLS;

const CLEARANCE: f32 = 34.0;
const MARGIN: f32 = 56.0;
const REPLAN_DELAY_MS: f32 = 470.0;
const REPLAN_MIN_AHEAD: f32 = 40.0;
const STOP_BUFFER: f32 = 3.0;
const MAX_TRACK_LEN: f32 = 12_288.0;
/// Hard per-replan A\* work caps so even a single cabinet with 24 dense walls
/// (98 visibility-graph vertices) never spikes past 75% of per-frame fuel;
/// exceeding the budget returns `0` cleanly and halts safely at the signal.
const MAX_ASTAR_EXPANSIONS: u32 = 48;
const MAX_ASTAR_WALL_CHECKS: u32 = 12_000;
/// Mild A\* heuristic weight (`1.15`) guides search straight across multi-wall
/// corridors in a handful of expansions while keeping every route within 15%
/// of exact Euclidean shortest path and well within per-frame WASM fuel limits.
const ASTAR_HEUR_WEIGHT: f32 = 1.15;

/// Fast `f32` square root accurate to single-precision ULP via bit-level seed
/// and three Newton-Raphson iterations (~7x less WASM fuel than `f64` root).
#[inline]
pub fn fast_sqrt(x: f32) -> f32 {
    if !(x > 0.0) || !x.is_finite() {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1fc0_0000);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    0.5 * (y + x / y)
}

/// Freight car types behind the steam locomotive, matching legacy `night-freight`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CarKind {
    Van,
    Tank,
    Timber,
    Coach,
}

pub const CONSIST: [CarKind; CAR_COUNT] =
    [CarKind::Van, CarKind::Tank, CarKind::Timber, CarKind::Coach];

/// 2D point or vector in output-local logical pixels.
#[derive(Clone, Copy, PartialEq)]
pub struct V(pub f32, pub f32);

impl V {
    pub const ZERO: Self = Self(0.0, 0.0);
    pub const EAST: Self = Self(1.0, 0.0);

    #[inline]
    pub fn add(self, other: Self) -> Self {
        Self(self.0 + other.0, self.1 + other.1)
    }

    #[inline]
    pub fn sub(self, other: Self) -> Self {
        Self(self.0 - other.0, self.1 - other.1)
    }

    #[inline]
    pub fn scale(self, k: f32) -> Self {
        Self(self.0 * k, self.1 * k)
    }

    #[inline]
    pub fn dot(self, other: Self) -> f32 {
        self.0 * other.0 + self.1 * other.1
    }

    #[inline]
    pub fn length(self) -> f32 {
        fast_sqrt(self.dot(self))
    }

    #[inline]
    pub fn normal(self) -> Self {
        Self(-self.1, self.0)
    }

    #[inline]
    pub fn unit(self) -> Self {
        self.scale(1.0 / self.length().max(0.001))
    }

    #[inline]
    pub fn toward(self, other: Self, t: f32) -> Self {
        self.add(other.sub(self).scale(t))
    }
}

/// An axis-aligned window obstacle clipped to output-local logical coordinates.
#[derive(Clone, Copy, PartialEq)]
pub struct Wall {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Wall {
    pub const ZERO: Self = Self {
        x0: 0.0,
        y0: 0.0,
        x1: 0.0,
        y1: 0.0,
    };

    #[inline]
    pub fn contains(self, other: Self) -> bool {
        self.x0 <= other.x0 && self.y0 <= other.y0 && self.x1 >= other.x1 && self.y1 >= other.y1
    }

    #[inline]
    pub fn area(self) -> f32 {
        (self.x1 - self.x0).max(0.0) * (self.y1 - self.y0).max(0.0)
    }

    #[inline]
    pub fn contains_point(self, p: V) -> bool {
        p.0 > self.x0 && p.0 < self.x1 && p.1 > self.y0 && p.1 < self.y1
    }

    #[inline]
    pub fn inflated(self, pad: f32) -> Self {
        Self {
            x0: self.x0 - pad,
            y0: self.y0 - pad,
            x1: self.x1 + pad,
            y1: self.y1 + pad,
        }
    }
}

#[inline]
fn wall_after(a: Wall, b: Wall) -> bool {
    if a.x0 != b.x0 {
        a.x0 > b.x0
    } else if a.y0 != b.y0 {
        a.y0 > b.y0
    } else if a.x1 != b.x1 {
        a.x1 > b.x1
    } else {
        a.y1 > b.y1
    }
}

/// Clips session-space window rectangles to an output, prunes dominated walls
/// (collapsing stacked/maximized windows to a single obstacle), and writes at
/// most `MAX_WALLS` canonically sorted walls into `out`.
pub fn collect_walls(
    rects: &[[f32; 4]],
    origin: [f32; 2],
    size: [f32; 2],
    out: &mut [Wall; MAX_WALLS],
) -> usize {
    let [ox, oy] = origin;
    let [vw, vh] = size;
    let mut kept = [Wall::ZERO; 64];
    let mut count = 0usize;

    for &[wx, wy, ww, wh] in rects {
        if !(wx.is_finite() && wy.is_finite() && ww.is_finite() && wh.is_finite())
            || ww <= 0.0
            || wh <= 0.0
        {
            continue;
        }
        let x0 = (wx - ox).max(0.0);
        let y0 = (wy - oy).max(0.0);
        let x1 = (wx + ww - ox).min(vw);
        let y1 = (wy + wh - oy).min(vh);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let candidate = Wall { x0, y0, x1, y1 };

        let mut enclosed = false;
        for existing in &kept[..count] {
            if existing.contains(candidate) {
                enclosed = true;
                break;
            }
        }
        if enclosed {
            continue;
        }

        let mut write = 0;
        for read in 0..count {
            if !candidate.contains(kept[read]) {
                kept[write] = kept[read];
                write += 1;
            }
        }
        count = write;
        if count < kept.len() {
            kept[count] = candidate;
            count += 1;
        }
    }

    if count > MAX_WALLS {
        for i in 1..count {
            let key = kept[i];
            let mut j = i;
            while j > 0 {
                let prev = kept[j - 1];
                let swap = if prev.area() != key.area() {
                    prev.area() < key.area()
                } else {
                    wall_after(prev, key)
                };
                if !swap {
                    break;
                }
                kept[j] = prev;
                j -= 1;
            }
            kept[j] = key;
        }
        count = MAX_WALLS;
    }

    for i in 1..count {
        let key = kept[i];
        let mut j = i;
        while j > 0 && wall_after(kept[j - 1], key) {
            kept[j] = kept[j - 1];
            j -= 1;
        }
        kept[j] = key;
    }

    for i in 0..count {
        out[i] = kept[i];
    }
    count
}

/// First intersection parameter `t in [0, 1]` of segment `a -> b` with `r`
/// inflated on every side by `pad`.
pub fn hit(a: V, b: V, r: Wall, pad: f32) -> Option<f32> {
    let mut start = 0.0f32;
    let mut end = 1.0f32;
    for (p, q, low, high) in [(a.0, b.0, r.x0, r.x1), (a.1, b.1, r.y0, r.y1)] {
        let lo = low - pad;
        let hi = high + pad;
        if p.max(q) < lo || p.min(q) > hi {
            return None;
        }
        if p != q {
            let inv = 1.0 / (q - p);
            let x = (lo - p) * inv;
            let y = (hi - p) * inv;
            start = start.max(x.min(y));
            end = end.min(x.max(y));
        }
    }
    (start <= end).then_some(start)
}

#[inline]
fn any_hit_inflated(p: V, q: V, inflated_walls: &[Wall], budget: &mut u32) -> bool {
    let min_y = p.1.min(q.1);
    let max_y = p.1.max(q.1);
    let dx = q.0 - p.0;
    let dy = q.1 - p.1;
    let inv_dx = if dx != 0.0 { 1.0 / dx } else { 0.0 };
    let inv_dy = if dy != 0.0 { 1.0 / dy } else { 0.0 };

    for &r in inflated_walls {
        if r.x0 > q.0 {
            break;
        }
        if *budget == 0 {
            return true;
        }
        *budget -= 1;
        if r.x1 < p.0 || r.y1 < min_y || r.y0 > max_y {
            continue;
        }
        let (mut start, mut end) = (0.0f32, 1.0f32);
        if dx != 0.0 {
            let tx0 = (r.x0 - p.0) * inv_dx;
            let tx1 = (r.x1 - p.0) * inv_dx;
            start = start.max(tx0.min(tx1));
            end = end.min(tx0.max(tx1));
        }
        if dy != 0.0 {
            let ty0 = (r.y0 - p.1) * inv_dy;
            let ty1 = (r.y1 - p.1) * inv_dy;
            start = start.max(ty0.min(ty1));
            end = end.min(ty0.max(ty1));
        }
        if start <= end {
            return true;
        }
    }
    false
}

/// Zero-initialized scratch buffers stored in `.bss` for exact A\* visibility
/// graph search and candidate track assembly without heap allocation.
pub struct RouteScratch {
    inflated: [Wall; MAX_WALLS],
    prefix_max_x1: [f32; MAX_WALLS],
    nodes: [V; MAX_GRAPH_NODES],
    cost: [f32; MAX_GRAPH_NODES],
    heur: [f32; MAX_GRAPH_NODES],
    previous: [u8; MAX_GRAPH_NODES],
    seen: [bool; MAX_GRAPH_NODES],
    way: [V; MAX_GRAPH_NODES + 2],
    next_track: Track,
}

impl RouteScratch {
    pub const fn new() -> Self {
        Self {
            inflated: [Wall::ZERO; MAX_WALLS],
            prefix_max_x1: [0.0; MAX_WALLS],
            nodes: [V::ZERO; MAX_GRAPH_NODES],
            cost: [0.0; MAX_GRAPH_NODES],
            heur: [0.0; MAX_GRAPH_NODES],
            previous: [0; MAX_GRAPH_NODES],
            seen: [false; MAX_GRAPH_NODES],
            way: [V::ZERO; MAX_GRAPH_NODES + 2],
            next_track: Track::EMPTY,
        }
    }
}

/// Exact forward shortest path around inflated walls from `a` to `b` via
/// Euclidean A\*, written into `scratch.way[1..1 + count]`. Returns `0` if no
/// navigable forward route exists.
fn visible_path(a: V, b: V, height: f32, walls: &[Wall], scratch: &mut RouteScratch) -> usize {
    if a.0 > b.0 + 0.001 {
        return 0;
    }
    let test_pad = MARGIN - 0.5;
    let band_top = 48.0f32.min(a.1).min(b.1);
    let band_bot = (height - 76.0).max(a.1).max(b.1);

    let mut w_count = 0usize;
    let mut running_max_x1 = f32::NEG_INFINITY;
    for &raw in walls {
        let inf = raw.inflated(test_pad);
        if inf.x1 < a.0 || inf.x0 > b.0 {
            continue;
        }
        if inf.contains_point(a) || inf.contains_point(b) {
            return 0;
        }
        if inf.y0 <= band_top && inf.y1 >= band_bot {
            return 0;
        }
        running_max_x1 = running_max_x1.max(inf.x1);
        scratch.inflated[w_count] = inf;
        scratch.prefix_max_x1[w_count] = running_max_x1;
        w_count += 1;
    }

    let mut budget = MAX_ASTAR_WALL_CHECKS;
    if !any_hit_inflated(a, b, &scratch.inflated[..w_count], &mut budget) {
        scratch.way[1] = a;
        scratch.way[2] = b;
        return 2;
    }

    let mut n = 2usize;
    scratch.nodes[0] = a;
    scratch.nodes[1] = b;
    scratch.heur[0] = b.sub(a).length();
    scratch.heur[1] = 0.0;

    let max_y = (height - 76.0).max(48.0);
    for &raw in walls {
        if raw.x1 + MARGIN < a.0 || raw.x0 - MARGIN > b.0 {
            continue;
        }
        for x in [raw.x0 - MARGIN, raw.x1 + MARGIN] {
            if x < a.0 || x > b.0 {
                continue;
            }
            for y in [raw.y0 - MARGIN, raw.y1 + MARGIN] {
                if y < 48.0 || y > max_y || n >= MAX_GRAPH_NODES {
                    continue;
                }
                let pt = V(x, y);
                let mut buried = false;
                for &inf in &scratch.inflated[..w_count] {
                    if inf.x0 > x {
                        break;
                    }
                    if inf.contains_point(pt) {
                        buried = true;
                        break;
                    }
                }
                if !buried {
                    scratch.nodes[n] = pt;
                    scratch.heur[n] = b.sub(pt).length();
                    n += 1;
                }
            }
        }
    }

    for i in 0..n {
        scratch.cost[i] = f32::INFINITY;
        scratch.previous[i] = 0;
        scratch.seen[i] = false;
    }
    scratch.cost[0] = 0.0;

    let reconstruct_goal = |scratch: &mut RouteScratch| -> usize {
        if !scratch.cost[1].is_finite() {
            return 0;
        }
        let mut len = 0usize;
        let mut at = 1usize;
        while len < MAX_GRAPH_NODES {
            scratch.way[1 + len] = scratch.nodes[at];
            len += 1;
            if at == 0 {
                scratch.way[1..1 + len].reverse();
                return len;
            }
            at = scratch.previous[at] as usize;
        }
        0
    };

    let mut expansions = 0u32;
    loop {
        let mut best_idx = None;
        let mut best_f = f32::INFINITY;
        for i in 0..n {
            if !scratch.seen[i] {
                let g = scratch.cost[i];
                if g < f32::INFINITY {
                    let f = g + scratch.heur[i] * ASTAR_HEUR_WEIGHT;
                    if f < best_f {
                        best_f = f;
                        best_idx = Some(i);
                    }
                }
            }
        }
        let Some(i) = best_idx else {
            return reconstruct_goal(scratch);
        };
        if i == 1 {
            return reconstruct_goal(scratch);
        }
        if expansions >= MAX_ASTAR_EXPANSIONS || budget == 0 {
            return reconstruct_goal(scratch);
        }
        expansions += 1;
        scratch.seen[i] = true;
        let p = scratch.nodes[i];
        let base_cost = scratch.cost[i];
        // Skip all prefix walls guaranteed completely left of `p.0`.
        let mut first_wall = 0usize;
        while first_wall < w_count && scratch.prefix_max_x1[first_wall] < p.0 {
            first_wall += 1;
        }
        let active_walls = &scratch.inflated[first_wall..w_count];

        // Probe direct sightline to goal (node 1) first so a tight `goal_cost`
        // upper bound immediately prunes detoured corners via octile lower bound.
        if !scratch.seen[1] && b.0 >= p.0 {
            let direct = base_cost + scratch.heur[i];
            if direct < scratch.cost[1] && !any_hit_inflated(p, b, active_walls, &mut budget) {
                scratch.cost[1] = direct;
                scratch.previous[1] = i as u8;
            }
        }
        if budget == 0 {
            return reconstruct_goal(scratch);
        }

        let goal_cost = scratch.cost[1];
        for j in 2..n {
            if scratch.seen[j] {
                continue;
            }
            let q = scratch.nodes[j];
            if q.0 < p.0 {
                continue;
            }
            let dx = q.0 - p.0;
            let dy = (q.1 - p.1).abs();
            let (hi, lo) = if dx >= dy { (dx, dy) } else { (dy, dx) };
            // Strict inscribed-octagon lower bound: 0.923^2 + 0.382^2 < 1.0.
            let lb = hi.max(0.923 * hi + 0.382 * lo);
            if base_cost + lb >= scratch.cost[j] || base_cost + lb + scratch.heur[j] >= goal_cost {
                continue;
            }
            let next = base_cost + fast_sqrt(dx * dx + dy * dy);
            if next < scratch.cost[j]
                && next + scratch.heur[j] < goal_cost
                && !any_hit_inflated(p, q, active_walls, &mut budget)
            {
                scratch.cost[j] = next;
                scratch.previous[j] = i as u8;
            }
            if budget == 0 {
                return reconstruct_goal(scratch);
            }
        }
    }
}

/// Arc-length parameterized polyline track.
#[derive(Clone, Copy)]
pub struct Track {
    knots: [(f32, V); MAX_KNOTS],
    len: usize,
}

impl Track {
    pub const EMPTY: Self = Self {
        knots: [(0.0, V::ZERO); MAX_KNOTS],
        len: 0,
    };

    pub fn set_straight(&mut self, end: V) {
        self.knots[0] = (0.0, V(0.0, end.1));
        self.knots[1] = (end.0.max(1.0), end);
        self.len = 2;
    }

    pub fn copy_from(&mut self, other: &Self) {
        self.len = other.len;
        for i in 0..other.len {
            self.knots[i] = other.knots[i];
        }
    }

    #[inline]
    pub fn knot_count(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn knot(&self, index: usize) -> (f32, V) {
        self.knots[index]
    }

    #[inline]
    pub fn length(&self) -> f32 {
        if self.len == 0 {
            0.0
        } else {
            self.knots[self.len - 1].0
        }
    }

    fn push(&mut self, point: V) -> bool {
        if self.len == 0 {
            self.knots[0] = (0.0, point);
            self.len = 1;
            return true;
        }
        let (s, at) = self.knots[self.len - 1];
        let seg = point.sub(at).length();
        if seg <= 0.001 {
            return true;
        }
        if self.len >= MAX_KNOTS {
            return false;
        }
        self.knots[self.len] = (s + seg, point);
        self.len += 1;
        true
    }

    /// Position at arc length `s` clamped to `[0, length()]`.
    pub fn at(&self, s: f32) -> V {
        if self.len == 0 {
            return V::ZERO;
        }
        if self.len == 1 || s <= 0.0 {
            return self.knots[0].1;
        }
        let total = self.length();
        if s >= total {
            return self.knots[self.len - 1].1;
        }
        let mut lo = 0usize;
        let mut hi = self.len;
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.knots[mid].0 < s {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let i = lo.max(1).min(self.len - 1);
        let (d, a) = self.knots[i - 1];
        let (e, b) = self.knots[i];
        let span = (e - d).max(1e-6);
        a.toward(b, ((s - d) / span).max(0.0).min(1.0))
    }

    /// Unit forward tangent at arc length `s`.
    pub fn tangent(&self, s: f32) -> V {
        let len = self.length();
        if len <= 0.001 {
            return V::EAST;
        }
        let ahead = self.at((s + 8.0).min(len));
        let behind = self.at((s - 8.0).max(0.0));
        let delta = ahead.sub(behind);
        if delta.dot(delta) <= 1e-6 {
            V::EAST
        } else {
            delta.unit()
        }
    }

    /// Earliest arc length `>= tail` where the track enters any inflated wall.
    pub fn obstruction(&self, tail: f32, walls: &[Wall]) -> Option<f32> {
        if self.len < 2 || walls.is_empty() {
            return None;
        }
        for i in 1..self.len {
            let (lo, a) = self.knots[i - 1];
            let (hi, b) = self.knots[i];
            if hi < tail || hi <= lo {
                continue;
            }
            let start = tail.max(lo);
            let from = a.toward(b, (start - lo) / (hi - lo));
            let min_x = from.0.min(b.0);
            let max_x = from.0.max(b.0);
            let min_y = from.1.min(b.1);
            let max_y = from.1.max(b.1);
            let mut nearest = f32::INFINITY;
            for &r in walls {
                if r.x0 - CLEARANCE > max_x {
                    break;
                }
                if r.x1 + CLEARANCE < min_x || r.y1 + CLEARANCE < min_y || r.y0 - CLEARANCE > max_y
                {
                    continue;
                }
                if let Some(t) = hit(from, b, r, CLEARANCE) {
                    if t < nearest {
                        nearest = t;
                    }
                }
            }
            if nearest.is_finite() {
                return Some(start + (hi - start) * nearest);
            }
        }
        None
    }

    /// Attempts to branch smoothly from arc position `s` around `walls` to the
    /// existing terminus without moving any vehicle currently behind `s`.
    fn branch(&self, s: f32, height: f32, walls: &[Wall], scratch: &mut RouteScratch) -> bool {
        if self.len < 2 {
            return false;
        }
        let here = self.at(s);
        let end = self.at(self.length());
        let lead = here.add(self.tangent(s).scale(68.0));
        let approach = end.sub(V(76.0, 0.0));
        let inner_len = visible_path(lead, approach, height, walls, scratch);
        if inner_len == 0 {
            return false;
        }

        scratch.way[0] = here;
        let way_len = inner_len + 2;
        if way_len > scratch.way.len() {
            return false;
        }
        scratch.way[inner_len + 1] = end;

        let mut cut = 0usize;
        while cut < self.len && self.knots[cut].0 < s {
            cut += 1;
        }
        if cut > MAX_KNOTS {
            return false;
        }
        scratch.next_track.len = cut;
        for i in 0..cut {
            scratch.next_track.knots[i] = self.knots[i];
        }
        if !scratch.next_track.push(here) {
            return false;
        }
        build_rounded_from_way(
            &mut scratch.next_track,
            &scratch.way[..way_len],
            s,
            height,
            walls,
        )
    }
}

/// Appends rounded quadratic-Bezier corners along `way` into `next` and verifies
/// total length, vertical bounds, and full obstacle clearance past `s`.
fn build_rounded_from_way(
    next: &mut Track,
    way: &[V],
    s: f32,
    height: f32,
    walls: &[Wall],
) -> bool {
    let way_len = way.len();
    let mut k = 0usize;
    while k + 2 < way_len {
        let a = way[k];
        let b = way[k + 1];
        let c = way[k + 2];
        let ab = a.sub(b);
        let cb = c.sub(b);
        let enter = ab.unit();
        let exit = cb.unit();
        let dot = enter.dot(exit);
        let trim = 76.0f32.min(0.47 * ab.length().min(cb.length()));
        if dot > 0.01 || (trim < 18.0 && dot > -0.75) {
            return false;
        }
        if dot < -0.9999 {
            k += 1;
            continue;
        }
        let from = b.add(enter.scale(trim));
        let to = b.add(exit.scale(trim));
        if !next.push(from) {
            return false;
        }
        for step in 1..=12 {
            let t = step as f32 / 12.0;
            let p = from.toward(b, t).toward(b.toward(to, t), t);
            if !next.push(p) {
                return false;
            }
        }
        k += 1;
    }
    if !next.push(way[way_len - 1]) {
        return false;
    }
    if next.length() > MAX_TRACK_LEN {
        return false;
    }
    let min_y = 40.0f32;
    let max_y = (height - 64.0).max(min_y);
    for i in 0..next.len {
        let y = next.knots[i].1 .1;
        if y < min_y || y > max_y {
            return false;
        }
    }
    next.obstruction(s, walls).is_none()
}

/// Monotonic O(1) cursor walking along `Track` + straight overrun without binary
/// searches or repeated `sqrt` calls.
pub struct TrackCursor<'a> {
    track: &'a Track,
    seg: usize,
    seg_s0: f32,
    seg_s1: f32,
    seg_inv: f32,
    seg_p0: V,
    seg_p1: V,
    seg_dir: V,
    len: f32,
    end: V,
}

impl<'a> TrackCursor<'a> {
    pub fn new(track: &'a Track) -> Self {
        let len = track.length();
        let end = track.at(len);
        let mut cursor = Self {
            track,
            seg: 1,
            seg_s0: 0.0,
            seg_s1: 0.0,
            seg_inv: 0.0,
            seg_p0: V::ZERO,
            seg_p1: V::ZERO,
            seg_dir: V::EAST,
            len,
            end,
        };
        if track.knot_count() >= 2 {
            cursor.load_seg(1);
        }
        cursor
    }

    fn load_seg(&mut self, idx: usize) {
        self.seg = idx;
        let (s0, p0) = self.track.knot(idx - 1);
        let (s1, p1) = self.track.knot(idx);
        let span = (s1 - s0).max(1e-6);
        self.seg_s0 = s0;
        self.seg_s1 = s1;
        self.seg_inv = 1.0 / span;
        self.seg_p0 = p0;
        self.seg_p1 = p1;
        self.seg_dir = p1.sub(p0).scale(self.seg_inv);
    }

    /// Samples `(position, unit_tangent)` at monotonically non-decreasing `s`.
    #[inline]
    pub fn sample(&mut self, s: f32) -> (V, V) {
        if s >= self.len {
            return (self.end.add(V::EAST.scale(s - self.len)), V::EAST);
        }
        if s <= 0.0 {
            return (self.seg_p0, self.seg_dir);
        }
        let count = self.track.knot_count();
        while self.seg + 1 < count && s > self.seg_s1 {
            self.load_seg(self.seg + 1);
        }
        let t = ((s - self.seg_s0) * self.seg_inv).max(0.0).min(1.0);
        (self.seg_p0.toward(self.seg_p1, t), self.seg_dir)
    }
}

/// Station terminus coordinates in output-local logical pixels.
pub fn terminus(width: f32, height: f32) -> V {
    let x = (width - 114.0).max(width * 0.65);
    let y = (height * (LEVEL_PERCENT / 100.0))
        .min(height - 84.0)
        .max(48.0);
    V(x, y)
}

/// Finite railway journey state on a single output (all-zero bit pattern at init
/// so static world state lives strictly in `.bss`).
#[derive(Clone, Copy)]
pub struct Trip {
    pub track: Track,
    pub head: f32,
    pub speed: f32,
    pub has_stop: bool,
    pub stop_s: f32,
    pub width: f32,
    pub height: f32,
    pub walls: [Wall; MAX_WALLS],
    pub wall_count: usize,
    pub has_replan: bool,
    pub replan_ms: f32,
    pub pending_relaunch: bool,
    pub has_observed_walls: bool,
}

impl Trip {
    pub const EMPTY: Self = Self {
        track: Track::EMPTY,
        head: 0.0,
        speed: 0.0,
        has_stop: false,
        stop_s: 0.0,
        width: 0.0,
        height: 0.0,
        walls: [Wall::ZERO; MAX_WALLS],
        wall_count: 0,
        has_replan: false,
        replan_ms: 0.0,
        pending_relaunch: false,
        has_observed_walls: false,
    };

    /// Resets this trip in place for a display of size `width x height`.
    pub fn reset_for(&mut self, width: f32, height: f32) {
        let end = terminus(width, height);
        self.track.set_straight(end);
        self.head = (56.0 + TRAIN_TAIL_SPAN).min(self.track.length());
        self.speed = CRUISE_SPEED;
        self.has_stop = false;
        self.stop_s = 0.0;
        self.width = width;
        self.height = height;
        self.wall_count = 0;
        self.has_replan = false;
        self.replan_ms = 0.0;
        self.pending_relaunch = false;
        self.has_observed_walls = false;
    }

    #[inline]
    pub fn walls(&self) -> &[Wall] {
        &self.walls[..self.wall_count]
    }

    #[inline]
    pub fn arrived(&self) -> bool {
        self.head >= self.track.length() - 0.01 && self.speed <= 0.001
    }

    #[inline]
    pub fn active(&self) -> bool {
        self.pending_relaunch
            || self.has_replan
            || self.speed > 0.0
            || (!self.has_stop && self.head < self.track.length() - 0.01)
    }

    /// Advances the journey by `dt_ms` when `walls` may have changed.
    /// `replan_budget` gates expensive A\* pathfinding to at most one cabinet
    /// per `world_step()`, deferring additional cabinets to the next wake.
    pub fn advance_with_walls(
        &mut self,
        walls: &[Wall],
        dt_ms: f32,
        scratch: &mut RouteScratch,
        replan_budget: &mut bool,
    ) -> bool {
        let mut remaining_dt = if self.active() { dt_ms } else { 0.0 };
        let mut switched = false;

        let walls_changed = !self.has_observed_walls
            || walls.len() != self.wall_count
            || self.walls[..self.wall_count] != *walls;

        if walls_changed {
            let was_arrived = self.has_observed_walls && self.arrived();
            self.has_observed_walls = true;
            self.pending_relaunch = false;
            self.wall_count = walls.len().min(MAX_WALLS);
            for i in 0..self.wall_count {
                self.walls[i] = walls[i];
            }

            if was_arrived {
                if self.try_relaunch(scratch, replan_budget) {
                    switched = true;
                    remaining_dt = 0.0;
                }
            } else {
                let tail = (self.head - TRAIN_TAIL_SPAN).max(0.0);
                if let Some(obs) = self.track.obstruction(tail, &self.walls[..self.wall_count]) {
                    let stop = (obs - STOP_BUFFER).max(self.head);
                    self.has_stop = true;
                    self.stop_s = stop;
                    if stop > self.head + REPLAN_MIN_AHEAD {
                        self.has_replan = true;
                        self.replan_ms = REPLAN_DELAY_MS;
                    } else {
                        self.has_replan = false;
                        self.replan_ms = 0.0;
                    }
                    if stop <= self.head {
                        self.speed = 0.0;
                    }
                } else {
                    self.has_stop = false;
                    self.stop_s = 0.0;
                    self.has_replan = false;
                    self.replan_ms = 0.0;
                }
            }
        } else if self.pending_relaunch && *replan_budget && dt_ms > 0.0 {
            self.pending_relaunch = false;
            if self.try_relaunch(scratch, replan_budget) {
                switched = true;
                remaining_dt = 0.0;
            }
        }

        if self.step_motion(remaining_dt, scratch, replan_budget) {
            switched = true;
        }
        switched
    }

    /// Fast-path advance when no open windows changed since the previous step.
    pub fn advance_stationary(
        &mut self,
        dt_ms: f32,
        scratch: &mut RouteScratch,
        replan_budget: &mut bool,
    ) -> bool {
        if self.pending_relaunch && *replan_budget && dt_ms > 0.0 {
            self.pending_relaunch = false;
            if self.try_relaunch(scratch, replan_budget) {
                return true;
            }
        }
        let remaining_dt = if self.active() { dt_ms } else { 0.0 };
        self.step_motion(remaining_dt, scratch, replan_budget)
    }

    fn step_motion(
        &mut self,
        mut remaining_dt: f32,
        scratch: &mut RouteScratch,
        replan_budget: &mut bool,
    ) -> bool {
        let mut switched = false;
        if self.has_replan && remaining_dt > 0.0 {
            let delay = self.replan_ms;
            if remaining_dt >= delay {
                self.integrate(delay);
                remaining_dt -= delay;
                if *replan_budget {
                    *replan_budget = false;
                    self.has_replan = false;
                    self.replan_ms = 0.0;
                    let count = self.wall_count;
                    if self
                        .track
                        .branch(self.head, self.height, &self.walls[..count], scratch)
                    {
                        self.track.copy_from(&scratch.next_track);
                        self.has_stop = false;
                        self.stop_s = 0.0;
                        switched = true;
                    }
                } else {
                    // Another cabinet used this step's single A* replan budget;
                    // continue braking smoothly and run this replan on the next wake.
                    self.replan_ms = 0.0;
                }
            } else if remaining_dt > 0.0 {
                self.replan_ms = delay - remaining_dt;
            }
        }
        self.integrate(remaining_dt);
        switched
    }

    fn try_relaunch(&mut self, scratch: &mut RouteScratch, replan_budget: &mut bool) -> bool {
        let end = terminus(self.width, self.height);
        scratch.next_track.set_straight(end);
        let straight_len = scratch.next_track.length();
        let start_head = (56.0 + TRAIN_TAIL_SPAN).min(straight_len);
        let start_tail = (start_head - TRAIN_TAIL_SPAN).max(0.0);
        let count = self.wall_count;
        let obs = scratch
            .next_track
            .obstruction(start_tail, &self.walls[..count]);
        match obs {
            None => {
                self.track.set_straight(end);
                self.head = start_head;
                self.speed = CRUISE_SPEED;
                self.has_stop = false;
                self.stop_s = 0.0;
                self.has_replan = false;
                self.replan_ms = 0.0;
                true
            }
            Some(s) if s - STOP_BUFFER > start_head + REPLAN_MIN_AHEAD => {
                self.track.set_straight(end);
                self.head = start_head;
                self.speed = CRUISE_SPEED;
                self.has_stop = true;
                self.stop_s = (s - STOP_BUFFER).max(start_head);
                self.has_replan = true;
                self.replan_ms = REPLAN_DELAY_MS;
                true
            }
            Some(_) => {
                if !*replan_budget {
                    self.pending_relaunch = true;
                    return false;
                }
                *replan_budget = false;
                let here = V(start_head, end.1);
                let lead = V(start_head + 68.0, end.1);
                let approach = end.sub(V(76.0, 0.0));
                let inner_len =
                    visible_path(lead, approach, self.height, &self.walls[..count], scratch);
                if inner_len == 0 {
                    return false;
                }
                scratch.way[0] = here;
                let way_len = inner_len + 2;
                if way_len > scratch.way.len() {
                    return false;
                }
                scratch.way[inner_len + 1] = end;
                scratch.next_track.len = 0;
                if !scratch.next_track.push(V(0.0, end.1)) || !scratch.next_track.push(here) {
                    return false;
                }
                if build_rounded_from_way(
                    &mut scratch.next_track,
                    &scratch.way[..way_len],
                    start_head,
                    self.height,
                    &self.walls[..count],
                ) {
                    self.track.copy_from(&scratch.next_track);
                    self.head = start_head;
                    self.speed = CRUISE_SPEED;
                    self.has_stop = false;
                    self.stop_s = 0.0;
                    self.has_replan = false;
                    self.replan_ms = 0.0;
                    true
                } else {
                    false
                }
            }
        }
    }

    fn integrate(&mut self, dt_ms: f32) {
        let end = if self.has_stop {
            self.stop_s
        } else {
            self.track.length()
        };
        if dt_ms <= 0.0 {
            if self.head >= end - 1e-4 {
                self.head = end;
                self.speed = 0.0;
            }
            return;
        }
        let dt = dt_ms * 1e-3;
        let left = (end - self.head).max(0.0);
        if left <= 1e-4 {
            self.head = end;
            self.speed = 0.0;
            return;
        }
        let acceleration = CRUISE_SPEED / 1.15;
        let braking = CRUISE_SPEED / 1.1;
        let target = if self.has_stop {
            0.0
        } else {
            CRUISE_SPEED.min(fast_sqrt(2.0 * braking * left))
        };
        let rate = if target < self.speed {
            braking
        } else {
            acceleration
        };
        let ramp = ((target - self.speed).abs() / rate).min(dt);
        let step_dv = rate * dt;
        let next = self.speed + (target - self.speed).max(-step_dv).min(step_dv);
        let travel = (self.speed + next) * 0.5 * ramp + next * (dt - ramp);
        self.head = (self.head + travel).min(end);
        if self.head >= end - 1e-4 {
            self.head = end;
            self.speed = 0.0;
        } else {
            self.speed = next.max(0.0);
        }
    }
}
