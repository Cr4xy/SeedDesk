//! Conserved cellular granular sand simulation for the Hourglass world module.
//!
//! Each cell packs mineral (bits 6..7), window-wall coverage (bit 5), and a
//! 5-bit crystalline facet hash (bits 0..4) into a single `u8`:
//! - `0x00`: vacant open space (`cell == 0`).
//! - `0x20`: empty window wall cell (`COVERED_BIT`).
//! - `(mineral << 6) | facet`: visible grain (`mineral` in `1..=3`).
//! - `(mineral << 6) | 0x20 | facet`: grain conserved underneath a covering window.
//!
//! Active/moving grains are tracked in a compact per-row bitset (`row_awake:
//! [[u64; 2]; MAX_ROWS]`) indexed by `awake_rows: u64`. Using native WebAssembly
//! `ctz`/`clz` bit-scans, `step_once()` visits strictly awake grains in
//! O(awake) time with zero scanning of sleeping interior cone cells.

use seeddesk_theme_kit::math::{clamp, floor};
use seeddesk_theme_sdk::{AnonymizedWindowRect, MAX_SANDBOX_WINDOWS};

/// Maximum grid width in cells (fits exactly in two `u64` words per row).
pub const MAX_COLS: usize = 128;
/// Maximum grid height in cells (fits exactly in a single `u64` row bitmask).
pub const MAX_ROWS: usize = 64;
/// Total fixed-capacity cells per display cabinet.
pub const MAX_CELLS: usize = MAX_COLS * MAX_ROWS;

/// Cell byte bit layout.
pub const MINERAL_MASK: u8 = 0xc0;
pub const COVERED_BIT: u8 = 0x20;
pub const FACET_MASK: u8 = 0x1f;
pub const GRAIN_MASK: u8 = MINERAL_MASK | FACET_MASK;

/// Mineral IDs stored in bits 6..7 of each cell byte.
pub const MINERAL_GOLD: u8 = 1;
pub const MINERAL_CORAL: u8 = 2;
pub const MINERAL_PEARL: u8 = 3;

/// Maximum strata proportions matching Hourglass's 480:390:270 (16:13:9) recipe
/// over 2 cycles. Smaller/taller or coarser-cell displays scale charge down
/// proportionally in `Bed::reset` while preserving the 16:13:9 ratio.
pub const CYCLES: usize = 2;
pub const MAX_CYCLE_GRAINS: usize = 120 + 98 + 67;
pub const MAX_CHARGE: usize = MAX_CYCLE_GRAINS * CYCLES;
const MIN_CYCLE_GRAINS: usize = 76;

/// Resting friction per mineral: gold and coral hold steeper slopes (reach 1),
/// while pearl is smoother and rolls two cells across an exposed crest.
const FRICTION: [u8; 3] = [2, 2, 1];

/// Fixed simulation step in milliseconds (80 Hz internal cadence).
pub const TICK_MS: f32 = 12.5;
/// Maximum wall-clock dt accepted in a single step so pauses never cause a snap.
pub const MAX_DT_MS: f32 = 100.0;
/// Maximum residual time debt kept across catch-up steps.
const MAX_DEBT_MS: f32 = TICK_MS * 4.0;

/// Hopper pouring nozzle width in cells.
const LIP: usize = 5;
/// Credit threshold required to emit one grain.
const CREDIT_UNIT: u16 = 200;
/// Nominal pour credit per 12.5 ms tick (~80 grains/sec -> ~7.1 s full pour).
const BASE_RATE: u16 = 200;
/// Elevated pour credit per tick during a click-triggered surge burst.
const BURST_RATE: u16 = 520;
/// Number of ticks a hopper click burst lasts.
const BURST_TICKS: u8 = 20;
/// Vertical acceleration per tick (4-bit fixed speed, 0..=15).
const GRAVITY: u8 = 2;

/// Maximum pile length pushed intact by a sideways moving window edge.
const HORIZONTAL_PUSH_LIMIT: usize = 16;
/// Maximum pile depth pushed directly downward by a descending bottom edge.
const DOWN_PUSH_LIMIT: usize = 6;

/// Minimum display dimensions supported for an active sand cabinet.
pub const MIN_VIEWPORT_W: f32 = 320.0;
pub const MIN_VIEWPORT_H: f32 = 200.0;

#[inline(always)]
pub const fn pack_grain(mineral: u8, facet: u8) -> u8 {
    (mineral << 6) | (facet & FACET_MASK)
}

#[inline(always)]
pub const fn grain_mineral(cell: u8) -> u8 {
    cell >> 6
}

#[inline(always)]
pub const fn grain_facet(cell: u8) -> u8 {
    cell & FACET_MASK
}

#[inline(always)]
pub const fn has_grain(cell: u8) -> bool {
    (cell & MINERAL_MASK) != 0
}

#[inline(always)]
pub const fn is_covered_cell(cell: u8) -> bool {
    (cell & COVERED_BIT) != 0
}

#[inline(always)]
pub const fn vel_speed(vel: u8) -> u8 {
    vel >> 4
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CellBox {
    pub id: u64,
    pub left: u8,
    pub right: u8,
    pub top: u8,
    pub bottom: u8,
}

/// Shared scratch memory for bounded non-tunneling BFS displacement and
/// O(windows * rows) bitmask wall diffs so cabinets do not duplicate scratch
/// arrays in linear memory.
pub struct DisplaceScratch {
    old_covered: [[u64; 2]; MAX_ROWS],
    new_covered: [[u64; 2]; MAX_ROWS],
    new_walls: [CellBox; MAX_SANDBOX_WINDOWS],
    is_source: [[u64; 2]; MAX_ROWS],
    grouped: [[u64; 2]; MAX_ROWS],
    visited: [u16; MAX_CELLS],
    stamp: u16,
    comp_mark: [u16; MAX_CELLS],
    comp_stamp: u16,
    queue: [u16; MAX_CELLS],
    sources: [u16; MAX_CHARGE],
    comp: [u16; MAX_CHARGE],
    chosen: [u16; MAX_CHARGE],
    targets: [u16; MAX_CHARGE],
    grains: [u8; MAX_CHARGE],
}

impl DisplaceScratch {
    pub const fn new() -> Self {
        Self {
            old_covered: [[0; 2]; MAX_ROWS],
            new_covered: [[0; 2]; MAX_ROWS],
            new_walls: [CellBox {
                id: 0,
                left: 0,
                right: 0,
                top: 0,
                bottom: 0,
            }; MAX_SANDBOX_WINDOWS],
            is_source: [[0; 2]; MAX_ROWS],
            grouped: [[0; 2]; MAX_ROWS],
            visited: [0; MAX_CELLS],
            stamp: 0,
            comp_mark: [0; MAX_CELLS],
            comp_stamp: 0,
            queue: [0; MAX_CELLS],
            sources: [0; MAX_CHARGE],
            comp: [0; MAX_CHARGE],
            chosen: [0; MAX_CHARGE],
            targets: [0; MAX_CHARGE],
            grains: [0; MAX_CHARGE],
        }
    }

    fn next_stamp(&mut self) -> u16 {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.visited.fill(0);
            self.stamp = 1;
        }
        self.stamp
    }

    fn next_comp_stamp(&mut self) -> u16 {
        self.comp_stamp = self.comp_stamp.wrapping_add(1);
        if self.comp_stamp == 0 {
            self.comp_mark.fill(0);
            self.comp_stamp = 1;
        }
        self.comp_stamp
    }
}

#[inline(always)]
fn mask_get(rows: &[[u64; 2]; MAX_ROWS], x: usize, y: usize) -> bool {
    (rows[y][x >> 6] & (1u64 << (x & 63))) != 0
}

#[inline(always)]
fn mask_set(rows: &mut [[u64; 2]; MAX_ROWS], x: usize, y: usize) {
    rows[y][x >> 6] |= 1u64 << (x & 63);
}

/// Builds a two-word bitmask covering columns `[left, right)` (`0 <= left <= right <= 128`).
#[inline(always)]
fn range_mask(left: usize, right: usize) -> [u64; 2] {
    let lo = if left < 64 {
        let end = right.min(64);
        if end > left {
            let count = end - left;
            let bits = if count == 64 {
                u64::MAX
            } else {
                (1u64 << count) - 1
            };
            bits << left
        } else {
            0
        }
    } else {
        0
    };
    let hi = if right > 64 {
        let start = left.saturating_sub(64);
        let end = right - 64;
        if end > start {
            let count = end - start;
            let bits = if count == 64 {
                u64::MAX
            } else {
                (1u64 << count) - 1
            };
            bits << start
        } else {
            0
        }
    } else {
        0
    };
    [lo, hi]
}

/// Dilates a row bitmask horizontally by `+-2` columns, clipped to `0..cols`.
#[inline(always)]
fn dilate2(lo: u64, hi: u64, cols: usize) -> [u64; 2] {
    let d_lo = lo | (lo << 1) | (lo << 2) | (lo >> 1) | (lo >> 2) | (hi << 63) | (hi << 62);
    let d_hi = hi | (hi << 1) | (hi << 2) | (hi >> 1) | (hi >> 2) | (lo >> 63) | (lo >> 62);
    let [valid_lo, valid_hi] = range_mask(0, cols);
    [d_lo & valid_lo, d_hi & valid_hi]
}

#[inline(always)]
fn morton(x: usize, y: usize) -> u32 {
    fn split(mut v: u32) -> u32 {
        v = (v | (v << 8)) & 0x00ff_00ff;
        v = (v | (v << 4)) & 0x0f0f_0f0f;
        v = (v | (v << 2)) & 0x3333_3333;
        (v | (v << 1)) & 0x5555_5555
    }
    split(x as u32) | (split(y as u32) << 1)
}

/// Sorts `slice` by Morton Z-order key using shell sort without allocating.
fn sort_morton(slice: &mut [u16], cols: usize) {
    let n = slice.len();
    if n <= 1 {
        return;
    }
    let mut gap = n / 2;
    while gap > 0 {
        let mut i = gap;
        while i < n {
            let v = slice[i];
            let key = morton(v as usize % cols, v as usize / cols);
            let mut j = i;
            while j >= gap {
                let prev = slice[j - gap];
                let prev_key = morton(prev as usize % cols, prev as usize / cols);
                if prev_key <= key {
                    break;
                }
                slice[j] = prev;
                j -= gap;
            }
            slice[j] = v;
            i += 1;
        }
        gap /= 2;
    }
}

pub struct Bed {
    pub vw: f32,
    pub vh: f32,
    pub hopper_h: f32,
    pub sand_top: f32,
    pub sand_h: f32,
    pub cols: usize,
    pub rows: usize,
    pub cell_w: f32,
    pub cell_h: f32,
    pub source: usize,
    pub cells: [u8; MAX_CELLS],
    pub vel: [u8; MAX_CELLS],
    /// Occupied grain span `(start, end)` per row (maintained incrementally).
    pub spans: [(u8, u8); MAX_ROWS],
    /// Exact per-row bitmask of awake grains (bit `x` in `row_awake[y][x >> 6]`).
    row_awake: [[u64; 2]; MAX_ROWS],
    /// Bitmask of rows currently having any non-zero word in `row_awake`.
    awake_rows: u64,
    /// Exact per-row bitmask of window-covered wall cells.
    row_covered: [[u64; 2]; MAX_ROWS],
    walls: [CellBox; MAX_SANDBOX_WINDOWS],
    wall_count: usize,
    dirty: bool,
    pub charge: usize,
    strata: [usize; 3],
    cycle_grains: usize,
    pub issued: usize,
    pub active: bool,
    credit: u16,
    burst_ticks: u8,
    debt_ms: f32,
    tick: u32,
}

impl Bed {
    /// All-zero initializer so static `WORLD` cabinets live in zeroed `.bss`
    /// rather than inflating the compiled `.wasm` `.data` section.
    pub const fn empty() -> Self {
        Self {
            vw: 0.0,
            vh: 0.0,
            hopper_h: 0.0,
            sand_top: 0.0,
            sand_h: 0.0,
            cols: 0,
            rows: 0,
            cell_w: 0.0,
            cell_h: 0.0,
            source: 0,
            cells: [0; MAX_CELLS],
            vel: [0; MAX_CELLS],
            spans: [(0, 0); MAX_ROWS],
            row_awake: [[0; 2]; MAX_ROWS],
            awake_rows: 0,
            row_covered: [[0; 2]; MAX_ROWS],
            walls: [CellBox {
                id: 0,
                left: 0,
                right: 0,
                top: 0,
                bottom: 0,
            }; MAX_SANDBOX_WINDOWS],
            wall_count: 0,
            dirty: false,
            charge: 0,
            strata: [0; 3],
            cycle_grains: 0,
            issued: 0,
            active: false,
            credit: 0,
            burst_ticks: 0,
            debt_ms: 0.0,
            tick: 0,
        }
    }

    fn clear_dirty_cells(&mut self) {
        if !self.dirty {
            return;
        }
        let old_cols = self.cols;
        let old_rows = self.rows;
        let [full_lo, full_hi] = range_mask(0, old_cols);
        for y in 0..old_rows {
            let base = y * old_cols;
            let (s, e) = self.spans[y];
            if s < e {
                for x in s as usize..e as usize {
                    self.cells[base + x] = 0;
                    self.vel[base + x] = 0;
                }
            }
            let [cov_lo, cov_hi] = self.row_covered[y];
            if (cov_lo | cov_hi) != 0 {
                if cov_lo == full_lo && cov_hi == full_hi {
                    for c in &mut self.cells[base..base + old_cols] {
                        *c = 0;
                    }
                } else {
                    let mut m = cov_lo;
                    while m != 0 {
                        let x = m.trailing_zeros() as usize;
                        m &= m - 1;
                        self.cells[base + x] = 0;
                    }
                    let mut m = cov_hi;
                    while m != 0 {
                        let x = 64 + m.trailing_zeros() as usize;
                        m &= m - 1;
                        self.cells[base + x] = 0;
                    }
                }
                self.row_covered[y] = [0, 0];
            }
            self.row_awake[y] = [0, 0];
        }
        self.wall_count = 0;
        self.awake_rows = 0;
        self.dirty = false;
    }

    pub fn reset(&mut self, vw: f32, vh: f32, origin: [f32; 2], open: &[AnonymizedWindowRect]) {
        self.clear_dirty_cells();
        self.vw = vw;
        self.vh = vh;
        if !vw.is_finite() || !vh.is_finite() || vw < MIN_VIEWPORT_W || vh < MIN_VIEWPORT_H {
            self.cols = 0;
            self.rows = 0;
            self.active = false;
            return;
        }
        let hopper_h = clamp(vh * 0.11, 48.0, 72.0);
        let sand_top = hopper_h + 2.0;
        let sand_h = (vh - sand_top).max(60.0);

        // Choose rows first (up to 64) for crisp vertical granularity across
        // both standard and 32:9 ultrawide displays, then keep cell aspect
        // `cell_w / cell_h >= 0.85` so portrait dunes maintain a natural slope.
        let rows = (floor(sand_h / 8.0) as usize).clamp(32, MAX_ROWS);
        let cell_h = sand_h / rows as f32;
        let min_cell_w = (cell_h * 0.85).max(8.0);
        let max_cols_by_aspect = (floor(vw / min_cell_w) as usize).max(24);
        let ideal_cols = floor(vw / 10.0) as usize;
        let cols = ideal_cols.min(max_cols_by_aspect).clamp(24, MAX_COLS);
        let cell_w = vw / cols as f32;

        // Scale charge gracefully by cell size and viewport aspect so 640x360,
        // 720p, 1080p, 1440p, 1080x1920 portrait, and 5120x1440 ultrawide all
        // form balanced dunes matching legacy Hourglass proportions without
        // burying portrait screens or clogging the hopper prematurely.
        // Gold+Coral (76% of charge) have 1:1 repose so H_cells ~= 0.88 * sqrt(N).
        let target_h_px = clamp((vw * 0.22).min(sand_h * 0.30), 120.0, 285.0);
        let target_h_cells = target_h_px / cell_h;
        let by_height = (target_h_cells / 0.88) * (target_h_cells / 0.88);
        let by_area = (cols * rows) as f32 * 0.095;
        let max_base_cells = (cols as f32 * 0.68).max(16.0);
        let by_width = (max_base_cells / 1.67) * (max_base_cells / 1.67);
        let raw_charge = by_height.min(by_area).min(by_width);
        let target_cycle = ((raw_charge * 0.5) as usize).clamp(MIN_CYCLE_GRAINS, MAX_CYCLE_GRAINS);
        let a = (target_cycle * 16 + 19) / 38;
        let b = (target_cycle * 13 + 19) / 38;
        let c = target_cycle.saturating_sub(a + b).max(1);
        let cycle_grains = a + b + c;
        let charge = (cycle_grains * CYCLES).min(MAX_CHARGE);

        self.hopper_h = hopper_h;
        self.sand_top = sand_top;
        self.sand_h = sand_h;
        self.cols = cols;
        self.rows = rows;
        self.cell_w = cell_w;
        self.cell_h = cell_h;
        self.source = (cols / 2).clamp(LIP, cols.saturating_sub(LIP + 1));
        self.strata = [a, b, c];
        self.cycle_grains = cycle_grains;
        self.charge = charge;

        for y in 0..rows {
            self.spans[y] = (cols as u8, 0);
            self.row_awake[y] = [0, 0];
            self.row_covered[y] = [0, 0];
        }
        self.awake_rows = 0;
        self.issued = 0;
        self.credit = CREDIT_UNIT;
        self.burst_ticks = 0;
        self.debt_ms = 0.0;
        self.tick = 0;
        self.active = true;

        self.wall_count = 0;
        for w in open {
            if let Some(cb) = self.window_to_box(origin, *w) {
                if self.wall_count < MAX_SANDBOX_WINDOWS {
                    self.walls[self.wall_count] = cb;
                    self.wall_count += 1;
                    let [m0, m1] = range_mask(cb.left as usize, cb.right as usize);
                    for y in cb.top as usize..cb.bottom as usize {
                        self.row_covered[y][0] |= m0;
                        self.row_covered[y][1] |= m1;
                    }
                }
            }
        }
        // Canonicalize initial wall list by window id so follow-up sync_walls early-outs.
        let mut wi = 1usize;
        while wi < self.wall_count {
            let key = self.walls[wi];
            let mut wj = wi;
            while wj > 0 && self.walls[wj - 1].id > key.id {
                self.walls[wj] = self.walls[wj - 1];
                wj -= 1;
            }
            self.walls[wj] = key;
            wi += 1;
        }
        // Apply the union coverage mask once in O(rows + covered_cells), never O(windows * cells).
        let [full_lo, full_hi] = range_mask(0, cols);
        for y in 0..rows {
            let [cov_lo, cov_hi] = self.row_covered[y];
            if (cov_lo | cov_hi) == 0 {
                continue;
            }
            self.dirty = true;
            let base = y * cols;
            if cov_lo == full_lo && cov_hi == full_hi {
                for c in &mut self.cells[base..base + cols] {
                    *c = COVERED_BIT;
                }
            } else {
                let mut m = cov_lo;
                while m != 0 {
                    let x = m.trailing_zeros() as usize;
                    m &= m - 1;
                    self.cells[base + x] = COVERED_BIT;
                }
                let mut m = cov_hi;
                while m != 0 {
                    let x = 64 + m.trailing_zeros() as usize;
                    m &= m - 1;
                    self.cells[base + x] = COVERED_BIT;
                }
            }
        }
    }

    #[inline(always)]
    pub fn col_x(&self, col: usize) -> f32 {
        col as f32 * self.cell_w
    }

    #[inline(always)]
    pub fn row_y(&self, row: usize) -> f32 {
        self.sand_top + row as f32 * self.cell_h
    }

    #[inline(always)]
    pub fn source_center_x(&self) -> f32 {
        (self.source as f32 + 0.5) * self.cell_w
    }

    /// Output-local hopper hit rectangle `[x, y, width, height]`.
    pub fn hopper_rect_local(&self) -> [f32; 4] {
        let s = self.hopper_h / 72.0;
        let centre = self.source_center_x();
        let neck_half = clamp(self.cell_w * 2.3, 14.0 * s, 26.0 * s);
        let half = (neck_half + 44.0 * s)
            .min(centre)
            .min((self.vw - centre).max(0.0));
        [centre - half, 0.0, half * 2.0, self.hopper_h]
    }

    /// Remaining hopper reservoir level in `0.0..=1.0`.
    pub fn hopper_fill(&self) -> f32 {
        if self.charge == 0 {
            return 0.0;
        }
        let rem = self.charge.saturating_sub(self.issued);
        rem as f32 / self.charge as f32
    }

    /// Handles a primary click directly on this display's hopper:
    /// - When emptied (`issued >= charge`), flips/refills the hourglass to full
    ///   charge and immediately primes a fresh pour burst.
    /// - While still pouring (`issued < charge`), releases an immediate extra
    ///   burst surge from the hopper mouth.
    pub fn click_hopper(&mut self) {
        if self.cols == 0 || self.rows == 0 || self.charge == 0 {
            return;
        }
        if self.issued >= self.charge {
            for y in 0..self.rows {
                let (s, e) = self.spans[y];
                if s < e {
                    let base = y * self.cols;
                    for x in s as usize..e as usize {
                        self.cells[base + x] &= COVERED_BIT;
                        self.vel[base + x] = 0;
                    }
                    self.spans[y] = (self.cols as u8, 0);
                }
                self.row_awake[y] = [0, 0];
            }
            self.awake_rows = 0;
            self.issued = 0;
            self.tick = 0;
            self.debt_ms = 0.0;
        }
        self.burst_ticks = BURST_TICKS;
        self.credit = self.credit.saturating_add(CREDIT_UNIT * 3).min(800);
        self.active = true;
        let _ = self.pour();
    }

    #[inline(always)]
    fn keep_span(&mut self, y: usize, x: usize) {
        let (start, end) = &mut self.spans[y];
        let x8 = x as u8;
        if x8 < *start {
            *start = x8;
        }
        if x8 + 1 > *end {
            *end = x8 + 1;
        }
    }

    #[inline(always)]
    fn trim_span(&mut self, y: usize, x: usize) {
        let (mut s, mut e) = self.spans[y];
        let x8 = x as u8;
        if x8 != s && x8 + 1 != e {
            return;
        }
        let base = y * self.cols;
        while s < e && !has_grain(self.cells[base + s as usize]) {
            s += 1;
        }
        while e > s && !has_grain(self.cells[base + (e - 1) as usize]) {
            e -= 1;
        }
        self.spans[y] = if s < e { (s, e) } else { (self.cols as u8, 0) };
    }

    #[inline(always)]
    fn set_awake(&mut self, x: usize, y: usize) {
        self.row_awake[y][x >> 6] |= 1u64 << (x & 63);
        self.awake_rows |= 1u64 << y;
    }

    /// Places a grain at known coordinates `(x, y)` (`idx = y * cols + x`)
    /// without integer division/modulo, marking it awake if uncovered.
    #[inline(always)]
    fn put_xy(&mut self, x: usize, y: usize, idx: usize, grain: u8, vel: u8) {
        self.keep_span(y, x);
        let cov = self.cells[idx] & COVERED_BIT;
        self.cells[idx] = cov | (grain & GRAIN_MASK);
        self.vel[idx] = vel;
        if cov == 0 {
            self.row_awake[y][x >> 6] |= 1u64 << (x & 63);
            self.awake_rows |= 1u64 << y;
        }
        self.dirty = true;
    }

    /// Wakes every grain whose movement stencil includes `(x, y)` (up to 2 cells
    /// horizontally on row `y` and row `y - 1`) when `(x, y)` vacates.
    #[inline(always)]
    fn wake_around_vacated(&mut self, x: usize, y: usize) {
        let x0 = x.saturating_sub(2);
        let x1 = (x + 2).min(self.cols - 1);
        let base_y = y * self.cols;
        let mut m_lo = 0u64;
        let mut m_hi = 0u64;
        for nx in x0..=x1 {
            if nx != x {
                let c = self.cells[base_y + nx];
                if has_grain(c) && !is_covered_cell(c) {
                    if nx < 64 {
                        m_lo |= 1u64 << nx;
                    } else {
                        m_hi |= 1u64 << (nx - 64);
                    }
                }
            }
        }
        if (m_lo | m_hi) != 0 {
            self.row_awake[y][0] |= m_lo;
            self.row_awake[y][1] |= m_hi;
            self.awake_rows |= 1u64 << y;
        }
        if y > 0 {
            let up = y - 1;
            let base_up = up * self.cols;
            let mut u_lo = 0u64;
            let mut u_hi = 0u64;
            for nx in x0..=x1 {
                let c = self.cells[base_up + nx];
                if has_grain(c) && !is_covered_cell(c) {
                    if nx < 64 {
                        u_lo |= 1u64 << nx;
                    } else {
                        u_hi |= 1u64 << (nx - 64);
                    }
                }
            }
            if (u_lo | u_hi) != 0 {
                self.row_awake[up][0] |= u_lo;
                self.row_awake[up][1] |= u_hi;
                self.awake_rows |= 1u64 << up;
            }
        }
    }

    /// Places a grain at `idx` and marks it awake if uncovered.
    #[inline(always)]
    fn put(&mut self, idx: usize, grain: u8, vel: u8) {
        let x = idx % self.cols;
        let y = idx / self.cols;
        self.put_xy(x, y, idx, grain, vel);
    }

    fn window_to_box(&self, origin: [f32; 2], win: AnonymizedWindowRect) -> Option<CellBox> {
        let [wx, wy, ww, wh] = win.rect;
        if !wx.is_finite()
            || !wy.is_finite()
            || !ww.is_finite()
            || !wh.is_finite()
            || ww <= 0.0
            || wh <= 0.0
        {
            return None;
        }
        let lx0 = wx - origin[0];
        let ly0 = wy - origin[1];
        let lx1 = lx0 + ww;
        let ly1 = ly0 + wh;
        if lx1 <= 0.0
            || lx0 >= self.vw
            || ly1 <= self.sand_top
            || ly0 >= self.sand_top + self.sand_h
        {
            return None;
        }
        let left = (floor(lx0.max(0.0) / self.cell_w) as isize).clamp(0, self.cols as isize);
        let right =
            (-floor(-(lx1.min(self.vw) / self.cell_w)) as isize).clamp(0, self.cols as isize);
        let top = (floor((ly0 - self.sand_top).max(0.0) / self.cell_h) as isize)
            .clamp(0, self.rows as isize);
        let bottom = (-floor(-((ly1 - self.sand_top).min(self.sand_h) / self.cell_h)) as isize)
            .clamp(0, self.rows as isize);
        (left < right && top < bottom).then_some(CellBox {
            id: win.id,
            left: left as u8,
            right: right as u8,
            top: top as u8,
            bottom: bottom as u8,
        })
    }

    /// Wakes uncovered grains on row `y` masked by `[w_lo, w_hi]`.
    fn wake_row_masked(&mut self, y: usize, w_lo: u64, w_hi: u64) {
        let (s, e) = self.spans[y];
        if s >= e {
            return;
        }
        let [span_lo, span_hi] = range_mask(s as usize, e as usize);
        let [cov_lo, cov_hi] = self.row_covered[y];
        let cand_lo = w_lo & span_lo & !cov_lo;
        let cand_hi = w_hi & span_hi & !cov_hi;
        if (cand_lo | cand_hi) == 0 {
            return;
        }
        let base = y * self.cols;
        let mut wake_lo = 0u64;
        let mut wake_hi = 0u64;
        let mut m = cand_lo;
        while m != 0 {
            let x = m.trailing_zeros() as usize;
            m &= m - 1;
            if has_grain(self.cells[base + x]) {
                wake_lo |= 1u64 << x;
            }
        }
        let mut m = cand_hi;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            m &= m - 1;
            if has_grain(self.cells[base + 64 + bit]) {
                wake_hi |= 1u64 << bit;
            }
        }
        if (wake_lo | wake_hi) != 0 {
            self.row_awake[y][0] |= wake_lo;
            self.row_awake[y][1] |= wake_hi;
            self.awake_rows |= 1u64 << y;
        }
    }

    /// Synchronizes window walls with `open` in `O(windows * rows + diff_cells)`
    /// via per-row `u64` coverage bitmasks and displaces any covered sand cleanly
    /// without tunneling through solid moving windows.
    pub fn sync_walls(
        &mut self,
        origin: [f32; 2],
        open: &[AnonymizedWindowRect],
        scratch: &mut DisplaceScratch,
        push_budget: &mut usize,
        bfs_budget: &mut usize,
    ) -> bool {
        if self.cols == 0 || self.rows == 0 {
            return false;
        }
        let mut new_count = 0usize;
        for &w in open {
            if let Some(cb) = self.window_to_box(origin, w) {
                if new_count < MAX_SANDBOX_WINDOWS {
                    scratch.new_walls[new_count] = cb;
                    new_count += 1;
                }
            }
        }
        // Canonicalize by window id so simultaneous moves are strictly order-independent.
        let mut wi = 1usize;
        while wi < new_count {
            let key = scratch.new_walls[wi];
            let mut wj = wi;
            while wj > 0 && scratch.new_walls[wj - 1].id > key.id {
                scratch.new_walls[wj] = scratch.new_walls[wj - 1];
                wj -= 1;
            }
            scratch.new_walls[wj] = key;
            wi += 1;
        }
        if new_count == self.wall_count
            && self.walls[..self.wall_count] == scratch.new_walls[..new_count]
        {
            return false;
        }

        // Build the new union wall mask in O(windows * rows) using per-row bitmasks.
        let rows = self.rows;
        let cols = self.cols;
        for y in 0..rows {
            scratch.old_covered[y] = self.row_covered[y];
            scratch.new_covered[y] = [0, 0];
        }
        for i in 0..new_count {
            let b = scratch.new_walls[i];
            let [m0, m1] = range_mask(b.left as usize, b.right as usize);
            for y in b.top as usize..b.bottom as usize {
                scratch.new_covered[y][0] |= m0;
                scratch.new_covered[y][1] |= m1;
            }
        }

        // Diff old vs new union masks per row, updating COVERED_BIT strictly on changed cells.
        let [full_lo, full_hi] = range_mask(0, cols);
        let mut any_newly_covered = false;
        let mut any_newly_uncovered = false;
        for y in 0..rows {
            let [old_lo, old_hi] = scratch.old_covered[y];
            let [new_lo, new_hi] = scratch.new_covered[y];
            self.row_covered[y] = [new_lo, new_hi];
            let added_lo = new_lo & !old_lo;
            let added_hi = new_hi & !old_hi;
            let removed_lo = old_lo & !new_lo;
            let removed_hi = old_hi & !new_hi;

            if (added_lo | added_hi) != 0 {
                any_newly_covered = true;
                self.dirty = true;
                self.row_awake[y][0] &= !added_lo;
                self.row_awake[y][1] &= !added_hi;
                if (self.row_awake[y][0] | self.row_awake[y][1]) == 0 {
                    self.awake_rows &= !(1u64 << y);
                }
                let base = y * cols;
                if added_lo == full_lo && added_hi == full_hi {
                    for c in &mut self.cells[base..base + cols] {
                        *c |= COVERED_BIT;
                    }
                } else {
                    let mut m = added_lo;
                    while m != 0 {
                        let x = m.trailing_zeros() as usize;
                        m &= m - 1;
                        self.cells[base + x] |= COVERED_BIT;
                    }
                    let mut m = added_hi;
                    while m != 0 {
                        let x = 64 + m.trailing_zeros() as usize;
                        m &= m - 1;
                        self.cells[base + x] |= COVERED_BIT;
                    }
                }
            }
            if (removed_lo | removed_hi) != 0 {
                any_newly_uncovered = true;
                let base = y * cols;
                if removed_lo == full_lo && removed_hi == full_hi {
                    for c in &mut self.cells[base..base + cols] {
                        *c &= !COVERED_BIT;
                    }
                } else {
                    let mut m = removed_lo;
                    while m != 0 {
                        let x = m.trailing_zeros() as usize;
                        m &= m - 1;
                        self.cells[base + x] &= !COVERED_BIT;
                    }
                    let mut m = removed_hi;
                    while m != 0 {
                        let x = 64 + m.trailing_zeros() as usize;
                        m &= m - 1;
                        self.cells[base + x] &= !COVERED_BIT;
                    }
                }
            }
        }

        if !any_newly_covered && !any_newly_uncovered {
            self.walls[..new_count].copy_from_slice(&scratch.new_walls[..new_count]);
            self.wall_count = new_count;
            return false;
        }

        if self.debt_ms >= TICK_MS {
            self.debt_ms %= TICK_MS;
        }

        if self.issued > 0 {
            let mut has_covered_grain = false;
            for y in 0..rows {
                let (s, e) = self.spans[y];
                if s >= e {
                    continue;
                }
                let [cov_lo, cov_hi] = self.row_covered[y];
                let [span_lo, span_hi] = range_mask(s as usize, e as usize);
                if ((cov_lo & span_lo) | (cov_hi & span_hi)) == 0 {
                    continue;
                }
                let base = y * cols;
                let mut m = cov_lo & span_lo;
                while m != 0 {
                    let x = m.trailing_zeros() as usize;
                    m &= m - 1;
                    if has_grain(self.cells[base + x]) {
                        has_covered_grain = true;
                        break;
                    }
                }
                if has_covered_grain {
                    break;
                }
                let mut m = cov_hi & span_hi;
                while m != 0 {
                    let x = 64 + m.trailing_zeros() as usize;
                    m &= m - 1;
                    if has_grain(self.cells[base + x]) {
                        has_covered_grain = true;
                        break;
                    }
                }
                if has_covered_grain {
                    break;
                }
            }
            if has_covered_grain {
                self.displace_covered(
                    new_count,
                    any_newly_covered,
                    any_newly_uncovered,
                    scratch,
                    push_budget,
                    bfs_budget,
                );
            }
            if any_newly_uncovered {
                for y in 0..rows {
                    let removed_lo = scratch.old_covered[y][0] & !self.row_covered[y][0];
                    let removed_hi = scratch.old_covered[y][1] & !self.row_covered[y][1];
                    if (removed_lo | removed_hi) == 0 {
                        continue;
                    }
                    let [w_lo, w_hi] = dilate2(removed_lo, removed_hi, cols);
                    self.wake_row_masked(y, w_lo, w_hi);
                    if y > 0 {
                        self.wake_row_masked(y - 1, w_lo, w_hi);
                    }
                }
            }
        }

        self.walls[..new_count].copy_from_slice(&scratch.new_walls[..new_count]);
        self.wall_count = new_count;
        self.active = true;
        true
    }

    #[inline(always)]
    fn step_coord(&self, x: usize, y: usize, sx: isize, sy: isize) -> Option<(usize, usize)> {
        let nx = x as isize + sx;
        let ny = y as isize + sy;
        if nx < 0 || ny < 0 || nx >= self.cols as isize || ny >= self.rows as isize {
            return None;
        }
        Some((nx as usize, ny as usize))
    }

    #[allow(clippy::too_many_arguments)]
    fn push_line(
        &mut self,
        x: usize,
        y: usize,
        sx: isize,
        sy: isize,
        max_sand: usize,
        old_covered: &[[u64; 2]; MAX_ROWS],
        push_budget: &mut usize,
    ) -> bool {
        if *push_budget == 0 {
            return false;
        }
        *push_budget -= 1;
        let src = y * self.cols + x;
        let sc = self.cells[src];
        if !has_grain(sc) || !is_covered_cell(sc) || mask_get(old_covered, x, y) {
            return false;
        }
        let Some((mut cx, mut cy)) = self.step_coord(x, y, sx, sy) else {
            return false;
        };
        while is_covered_cell(self.cells[cy * self.cols + cx]) {
            if *push_budget == 0 {
                return false;
            }
            *push_budget -= 1;
            if mask_get(old_covered, cx, cy) {
                return false;
            }
            let Some(next) = self.step_coord(cx, cy, sx, sy) else {
                return false;
            };
            (cx, cy) = next;
        }
        let entry = (cx, cy);
        let mut sand_len = 0usize;
        loop {
            if *push_budget == 0 {
                return false;
            }
            *push_budget -= 1;
            let idx = cy * self.cols + cx;
            let c = self.cells[idx];
            if is_covered_cell(c) {
                return false;
            }
            if !has_grain(c) {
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
        let cost = sand_len + 1;
        if cost > *push_budget {
            *push_budget = 0;
            return false;
        }
        *push_budget -= cost;
        while (cx, cy) != entry {
            let px = (cx as isize - sx) as usize;
            let py = (cy as isize - sy) as usize;
            let g = self.cells[py * self.cols + px] & GRAIN_MASK;
            self.put_xy(cx, cy, cy * self.cols + cx, g, 0);
            cx = px;
            cy = py;
        }
        let moving = sc & GRAIN_MASK;
        self.cells[src] &= COVERED_BIT;
        self.vel[src] = 0;
        self.trim_span(y, x);
        self.put_xy(entry.0, entry.1, entry.1 * self.cols + entry.0, moving, 0);
        true
    }

    fn displace_covered(
        &mut self,
        new_count: usize,
        any_newly_covered: bool,
        any_newly_uncovered: bool,
        scratch: &mut DisplaceScratch,
        push_budget: &mut usize,
        bfs_budget: &mut usize,
    ) {
        let mut net_vx = 0_isize;
        let mut net_vy = 0_isize;
        if any_newly_covered {
            for ni in 0..new_count {
                let nb = scratch.new_walls[ni];
                let mut matched_old = None;
                for oi in 0..self.wall_count {
                    if self.walls[oi].id == nb.id {
                        matched_old = Some(self.walls[oi]);
                        break;
                    }
                }
                let Some(ob) = matched_old else {
                    continue;
                };
                if ob == nb {
                    continue;
                }
                net_vx +=
                    (nb.left as isize + nb.right as isize) - (ob.left as isize + ob.right as isize);
                net_vy +=
                    (nb.top as isize + nb.bottom as isize) - (ob.top as isize + ob.bottom as isize);
                if *push_budget == 0 {
                    continue;
                }

                if nb.top < ob.top {
                    let end = ob.top.min(nb.bottom) as usize;
                    for y in nb.top as usize..end {
                        if *push_budget == 0 {
                            break;
                        }
                        let (s, e) = self.spans[y];
                        if s >= e {
                            continue;
                        }
                        let xs = (nb.left as usize).max(s as usize);
                        let xe = (nb.right as usize).min(e as usize);
                        if xs >= xe {
                            continue;
                        }
                        let [r0, r1] = range_mask(xs, xe);
                        let a0 = (self.row_covered[y][0] & !scratch.old_covered[y][0]) & r0;
                        let a1 = (self.row_covered[y][1] & !scratch.old_covered[y][1]) & r1;
                        let mut m = a0;
                        while m != 0 && *push_budget > 0 {
                            let x = m.trailing_zeros() as usize;
                            m &= m - 1;
                            self.push_line(
                                x,
                                y,
                                0,
                                -1,
                                self.rows,
                                &scratch.old_covered,
                                push_budget,
                            );
                        }
                        let mut m = a1;
                        while m != 0 && *push_budget > 0 {
                            let x = 64 + m.trailing_zeros() as usize;
                            m &= m - 1;
                            self.push_line(
                                x,
                                y,
                                0,
                                -1,
                                self.rows,
                                &scratch.old_covered,
                                push_budget,
                            );
                        }
                    }
                }
                if nb.right > ob.right && *push_budget > 0 {
                    let start = ob.right.max(nb.left) as usize;
                    for y in nb.top as usize..nb.bottom as usize {
                        if *push_budget == 0 {
                            break;
                        }
                        let (s, e) = self.spans[y];
                        if s >= e {
                            continue;
                        }
                        let xs = start.max(s as usize);
                        let xe = (nb.right as usize).min(e as usize);
                        if xs >= xe {
                            continue;
                        }
                        let [r0, r1] = range_mask(xs, xe);
                        let a0 = (self.row_covered[y][0] & !scratch.old_covered[y][0]) & r0;
                        let a1 = (self.row_covered[y][1] & !scratch.old_covered[y][1]) & r1;
                        let mut m = a1;
                        while m != 0 && *push_budget > 0 {
                            let bit = 63 - m.leading_zeros() as usize;
                            m ^= 1u64 << bit;
                            self.push_line(
                                64 + bit,
                                y,
                                1,
                                0,
                                HORIZONTAL_PUSH_LIMIT,
                                &scratch.old_covered,
                                push_budget,
                            );
                        }
                        let mut m = a0;
                        while m != 0 && *push_budget > 0 {
                            let bit = 63 - m.leading_zeros() as usize;
                            m ^= 1u64 << bit;
                            self.push_line(
                                bit,
                                y,
                                1,
                                0,
                                HORIZONTAL_PUSH_LIMIT,
                                &scratch.old_covered,
                                push_budget,
                            );
                        }
                    }
                }
                if nb.left < ob.left && *push_budget > 0 {
                    let end = ob.left.min(nb.right) as usize;
                    for y in nb.top as usize..nb.bottom as usize {
                        if *push_budget == 0 {
                            break;
                        }
                        let (s, e) = self.spans[y];
                        if s >= e {
                            continue;
                        }
                        let xs = (nb.left as usize).max(s as usize);
                        let xe = end.min(e as usize);
                        if xs >= xe {
                            continue;
                        }
                        let [r0, r1] = range_mask(xs, xe);
                        let a0 = (self.row_covered[y][0] & !scratch.old_covered[y][0]) & r0;
                        let a1 = (self.row_covered[y][1] & !scratch.old_covered[y][1]) & r1;
                        let mut m = a0;
                        while m != 0 && *push_budget > 0 {
                            let x = m.trailing_zeros() as usize;
                            m &= m - 1;
                            self.push_line(
                                x,
                                y,
                                -1,
                                0,
                                HORIZONTAL_PUSH_LIMIT,
                                &scratch.old_covered,
                                push_budget,
                            );
                        }
                        let mut m = a1;
                        while m != 0 && *push_budget > 0 {
                            let x = 64 + m.trailing_zeros() as usize;
                            m &= m - 1;
                            self.push_line(
                                x,
                                y,
                                -1,
                                0,
                                HORIZONTAL_PUSH_LIMIT,
                                &scratch.old_covered,
                                push_budget,
                            );
                        }
                    }
                }
                if nb.bottom > ob.bottom && *push_budget > 0 {
                    let start = ob.bottom.max(nb.top) as usize;
                    for y in (start..nb.bottom as usize).rev() {
                        if *push_budget == 0 {
                            break;
                        }
                        let (s, e) = self.spans[y];
                        if s >= e {
                            continue;
                        }
                        let xs = (nb.left as usize).max(s as usize);
                        let xe = (nb.right as usize).min(e as usize);
                        if xs >= xe {
                            continue;
                        }
                        let [r0, r1] = range_mask(xs, xe);
                        let a0 = (self.row_covered[y][0] & !scratch.old_covered[y][0]) & r0;
                        let a1 = (self.row_covered[y][1] & !scratch.old_covered[y][1]) & r1;
                        let mut m = a0;
                        while m != 0 && *push_budget > 0 {
                            let x = m.trailing_zeros() as usize;
                            m &= m - 1;
                            self.push_line(
                                x,
                                y,
                                0,
                                1,
                                DOWN_PUSH_LIMIT,
                                &scratch.old_covered,
                                push_budget,
                            );
                        }
                        let mut m = a1;
                        while m != 0 && *push_budget > 0 {
                            let x = 64 + m.trailing_zeros() as usize;
                            m &= m - 1;
                            self.push_line(
                                x,
                                y,
                                0,
                                1,
                                DOWN_PUSH_LIMIT,
                                &scratch.old_covered,
                                push_budget,
                            );
                        }
                    }
                }
            }
        }

        if *bfs_budget == 0 {
            return;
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

        if any_newly_covered {
            let mut src_count = 0usize;
            for y in 0..self.rows {
                let (s, e) = self.spans[y];
                if s >= e {
                    continue;
                }
                let [span_lo, span_hi] = range_mask(s as usize, e as usize);
                let a0 = (self.row_covered[y][0] & !scratch.old_covered[y][0]) & span_lo;
                let a1 = (self.row_covered[y][1] & !scratch.old_covered[y][1]) & span_hi;
                if (a0 | a1) == 0 {
                    continue;
                }
                let base = y * self.cols;
                let mut m = a0;
                while m != 0 && src_count < MAX_CHARGE {
                    let x = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let idx = base + x;
                    if has_grain(self.cells[idx]) {
                        scratch.sources[src_count] = idx as u16;
                        src_count += 1;
                    }
                }
                let mut m = a1;
                while m != 0 && src_count < MAX_CHARGE {
                    let x = 64 + m.trailing_zeros() as usize;
                    m &= m - 1;
                    let idx = base + x;
                    if has_grain(self.cells[idx]) {
                        scratch.sources[src_count] = idx as u16;
                        src_count += 1;
                    }
                }
            }
            if src_count > 0 {
                self.displace_components(src_count, false, dirs, scratch, bfs_budget);
            }
        }

        if *bfs_budget > 0 && any_newly_uncovered {
            let mut src_count = 0usize;
            for y in 0..self.rows {
                let (s, e) = self.spans[y];
                if s >= e {
                    continue;
                }
                let [span_lo, span_hi] = range_mask(s as usize, e as usize);
                let c0 = self.row_covered[y][0] & span_lo;
                let c1 = self.row_covered[y][1] & span_hi;
                if (c0 | c1) == 0 {
                    continue;
                }
                let base = y * self.cols;
                let mut m = c0;
                while m != 0 && src_count < MAX_CHARGE {
                    let x = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let idx = base + x;
                    if has_grain(self.cells[idx]) {
                        scratch.sources[src_count] = idx as u16;
                        src_count += 1;
                    }
                }
                let mut m = c1;
                while m != 0 && src_count < MAX_CHARGE {
                    let x = 64 + m.trailing_zeros() as usize;
                    m &= m - 1;
                    let idx = base + x;
                    if has_grain(self.cells[idx]) {
                        scratch.sources[src_count] = idx as u16;
                        src_count += 1;
                    }
                }
            }
            if src_count > 0 {
                self.displace_components(
                    src_count,
                    true,
                    [(-1, 0), (1, 0), (0, -1), (0, 1)],
                    scratch,
                    bfs_budget,
                );
            }
        }
    }

    fn displace_components(
        &mut self,
        src_count: usize,
        trapped_pass: bool,
        dirs: [(isize, isize); 4],
        scratch: &mut DisplaceScratch,
        bfs_budget: &mut usize,
    ) {
        for y in 0..self.rows {
            scratch.is_source[y] = [0, 0];
            scratch.grouped[y] = [0, 0];
        }
        let cols = self.cols;
        for i in 0..src_count {
            let idx = scratch.sources[i] as usize;
            mask_set(&mut scratch.is_source, idx % cols, idx / cols);
        }

        for si in 0..src_count {
            if *bfs_budget == 0 {
                break;
            }
            let seed = scratch.sources[si] as usize;
            let sx = seed % cols;
            let sy = seed / cols;
            if mask_get(&scratch.grouped, sx, sy) {
                continue;
            }
            let mut comp_len = 0usize;
            let mut qh = 0usize;
            let mut qt = 0usize;
            mask_set(&mut scratch.grouped, sx, sy);
            scratch.queue[qt] = seed as u16;
            qt += 1;

            while qh < qt && *bfs_budget > 0 {
                let u = scratch.queue[qh] as usize;
                qh += 1;
                *bfs_budget -= 1;
                let ux = u % cols;
                let uy = u / cols;
                if mask_get(&scratch.is_source, ux, uy) && comp_len < MAX_CHARGE {
                    scratch.comp[comp_len] = u as u16;
                    comp_len += 1;
                }
                for &(dx, dy) in &dirs {
                    let Some((nx, ny)) = self.step_coord(ux, uy, dx, dy) else {
                        continue;
                    };
                    if mask_get(&scratch.grouped, nx, ny) {
                        continue;
                    }
                    let v = ny * cols + nx;
                    let cv = self.cells[v];
                    let in_group = if trapped_pass {
                        is_covered_cell(cv) && has_grain(cv)
                    } else {
                        is_covered_cell(cv) && !mask_get(&scratch.old_covered, nx, ny)
                    };
                    if in_group {
                        mask_set(&mut scratch.grouped, nx, ny);
                        scratch.queue[qt] = v as u16;
                        qt += 1;
                    }
                }
            }
            if comp_len == 0 {
                continue;
            }

            let stamp = scratch.next_stamp();
            let mut target_len = 0usize;
            qh = 0;
            qt = 0;
            for i in 0..comp_len {
                let u = scratch.comp[i] as usize;
                scratch.visited[u] = stamp;
                scratch.queue[qt] = u as u16;
                qt += 1;
            }

            while qh < qt && target_len < comp_len && *bfs_budget > 0 {
                let u = scratch.queue[qh] as usize;
                qh += 1;
                *bfs_budget -= 1;
                let ux = u % cols;
                let uy = u / cols;
                for &(dx, dy) in &dirs {
                    let Some((nx, ny)) = self.step_coord(ux, uy, dx, dy) else {
                        continue;
                    };
                    let v = ny * cols + nx;
                    if scratch.visited[v] == stamp {
                        continue;
                    }
                    let cv = self.cells[v];
                    let passable = if trapped_pass {
                        !is_covered_cell(cv) || has_grain(cv)
                    } else {
                        !(mask_get(&scratch.old_covered, nx, ny) && is_covered_cell(cv))
                    };
                    if !passable {
                        continue;
                    }
                    scratch.visited[v] = stamp;
                    if cv == 0 {
                        scratch.targets[target_len] = v as u16;
                        target_len += 1;
                        if target_len == comp_len {
                            break;
                        }
                    }
                    if qt < MAX_CELLS {
                        scratch.queue[qt] = v as u16;
                        qt += 1;
                    }
                }
            }

            if target_len == 0 {
                continue;
            }

            let chosen_len = if target_len == comp_len {
                scratch.chosen[..comp_len].copy_from_slice(&scratch.comp[..comp_len]);
                comp_len
            } else {
                let c_stamp = scratch.next_comp_stamp();
                for i in 0..comp_len {
                    scratch.comp_mark[scratch.comp[i] as usize] = c_stamp;
                }
                let r_stamp = scratch.next_stamp();
                let mut picked = 0usize;
                qh = 0;
                qt = 0;
                for i in 0..target_len {
                    let t = scratch.targets[i] as usize;
                    scratch.visited[t] = r_stamp;
                    scratch.queue[qt] = t as u16;
                    qt += 1;
                }
                while qh < qt && picked < target_len && *bfs_budget > 0 {
                    let u = scratch.queue[qh] as usize;
                    qh += 1;
                    *bfs_budget -= 1;
                    let ux = u % cols;
                    let uy = u / cols;
                    for &(dx, dy) in &dirs {
                        let Some((nx, ny)) = self.step_coord(ux, uy, dx, dy) else {
                            continue;
                        };
                        let v = ny * cols + nx;
                        if scratch.visited[v] == r_stamp {
                            continue;
                        }
                        let cv = self.cells[v];
                        let passable = if trapped_pass {
                            !is_covered_cell(cv) || has_grain(cv)
                        } else {
                            !(mask_get(&scratch.old_covered, nx, ny) && is_covered_cell(cv))
                        };
                        if !passable {
                            continue;
                        }
                        scratch.visited[v] = r_stamp;
                        if scratch.comp_mark[v] == c_stamp {
                            scratch.chosen[picked] = v as u16;
                            picked += 1;
                            if picked == target_len {
                                break;
                            }
                        }
                        if qt < MAX_CELLS {
                            scratch.queue[qt] = v as u16;
                            qt += 1;
                        }
                    }
                }
                picked
            };

            let count = chosen_len.min(target_len);
            if count == 0 {
                continue;
            }
            sort_morton(&mut scratch.chosen[..count], cols);
            sort_morton(&mut scratch.targets[..count], cols);
            for i in 0..count {
                let src = scratch.chosen[i] as usize;
                scratch.grains[i] = self.cells[src] & GRAIN_MASK;
                self.cells[src] &= COVERED_BIT;
                self.vel[src] = 0;
                self.trim_span(src / cols, src % cols);
            }
            for i in 0..count {
                let dst = scratch.targets[i] as usize;
                self.put(dst, scratch.grains[i], 0);
            }
        }
    }

    /// Counts currently awake grains using native `popcnt` over active rows.
    pub fn awake_count(&self) -> usize {
        let mut rows = self.awake_rows;
        let mut n = 0usize;
        while rows != 0 {
            let y = rows.trailing_zeros() as usize;
            rows &= rows - 1;
            let [lo, hi] = self.row_awake[y];
            n += (lo.count_ones() + hi.count_ones()) as usize;
        }
        n
    }

    /// Accumulates clamped wall-clock `dt_ms` into this cabinet's tick debt.
    pub fn enqueue_dt(&mut self, dt_ms: f32) {
        if self.cols == 0 || self.rows == 0 || !self.active {
            self.debt_ms = 0.0;
            return;
        }
        let dt = if dt_ms.is_finite() && dt_ms > 0.0 {
            dt_ms.min(MAX_DT_MS)
        } else {
            0.0
        };
        self.debt_ms = (self.debt_ms + dt).min(MAX_DEBT_MS);
    }

    #[inline(always)]
    pub fn has_pending_tick(&self) -> bool {
        self.cols > 0 && self.rows > 0 && self.active && self.debt_ms >= TICK_MS
    }

    /// Runs a single internal physics tick and returns how many awake grains were stepped.
    pub fn tick_once(&mut self) -> usize {
        if !self.has_pending_tick() {
            return 0;
        }
        self.debt_ms -= TICK_MS;
        let processed = self.step_once();
        if !self.active {
            self.debt_ms = 0.0;
        }
        processed
    }

    #[inline(always)]
    fn is_open_at(&self, idx: usize, x: usize) -> bool {
        self.cells[idx] == 0
            && (x == 0
                || x + 1 == self.cols
                || ((self.cells[idx - 1] & self.cells[idx + 1]) & COVERED_BIT) == 0)
    }

    fn pour(&mut self) -> bool {
        if self.issued >= self.charge || self.cycle_grains == 0 {
            self.burst_ticks = 0;
            return false;
        }
        let lip_start = self.source.saturating_sub(LIP / 2);
        let lip_end = (lip_start + LIP).min(self.cols);
        let mut any_open = false;
        for col in lip_start..lip_end {
            if self.cells[col] == 0 {
                any_open = true;
                break;
            }
        }
        if !any_open {
            self.burst_ticks = 0;
            return false;
        }

        let rate = if self.burst_ticks > 0 {
            self.burst_ticks -= 1;
            BURST_RATE
        } else {
            BASE_RATE
        };
        self.credit = (self.credit + rate).min(800);
        if self.credit < CREDIT_UNIT {
            self.active = true;
            return false;
        }

        let a = self.strata[0];
        let ab = a + self.strata[1];
        let cycle = self.cycle_grains;
        let lip_len = lip_end - lip_start;
        let before = self.issued;

        while self.credit >= CREDIT_UNIT && self.issued < self.charge {
            let seed = (self.issued as u32 + 1).wrapping_mul(0x9e37_79b9);
            let facet = (((seed >> 21) ^ (seed >> 9)) & u32::from(FACET_MASK)) as u8;
            let mut chosen = None;
            for k in 0..lip_len {
                let col = lip_start + (facet as usize + k * 3) % lip_len;
                if self.cells[col] == 0 {
                    chosen = Some(col);
                    break;
                }
            }
            let Some(col) = chosen else {
                break;
            };
            let layer = self.issued % cycle;
            let mineral = if layer < a {
                MINERAL_GOLD
            } else if layer < ab {
                MINERAL_CORAL
            } else {
                MINERAL_PEARL
            };
            self.put(col, pack_grain(mineral, facet), 9u8 << 4);
            self.credit -= CREDIT_UNIT;
            self.issued += 1;
            self.active = true;
        }
        self.issued != before
    }

    #[inline(always)]
    fn step_grain(&mut self, x: usize, y: usize, row_base: usize, tick: usize) {
        let cols = self.cols;
        let last_row = self.rows - 1;
        let last_col = cols - 1;
        let i = row_base + x;
        let cell = self.cells[i];
        if !has_grain(cell) || is_covered_cell(cell) {
            return;
        }

        let mut dest = usize::MAX;
        let mut dest_x = x;
        if y < last_row {
            let below = i + cols;
            if self.cells[below] == 0 {
                if x == 0
                    || x == last_col
                    || ((self.cells[below - 1] & self.cells[below + 1]) & COVERED_BIT) == 0
                {
                    dest = below;
                }
            } else {
                let mut left = x > 0 && self.cells[i - 1] == 0;
                let mut right = x < last_col && self.cells[i + 1] == 0;
                if left || right {
                    let l = left && self.is_open_at(below - 1, x - 1);
                    let r = right && self.is_open_at(below + 1, x + 1);
                    if l || r {
                        let roll_left =
                            l && (!r || (tick ^ i ^ (cell & FACET_MASK) as usize) & 1 == 0);
                        if roll_left {
                            dest = below - 1;
                            dest_x = x - 1;
                        } else {
                            dest = below + 1;
                            dest_x = x + 1;
                        }
                    } else if FRICTION[(grain_mineral(cell) as usize).saturating_sub(1)] == 1 {
                        left = left && x >= 2 && self.cells[i - 2] == 0;
                        right = right && x + 2 < cols && self.cells[i + 2] == 0;
                        let l2 = left && self.is_open_at(below - 2, x - 2);
                        let r2 = right && self.is_open_at(below + 2, x + 2);
                        if l2 || r2 {
                            let roll_left =
                                l2 && (!r2 || (tick ^ i ^ (cell & FACET_MASK) as usize) & 1 == 0);
                            if roll_left {
                                dest = below - 2;
                                dest_x = x - 2;
                            } else {
                                dest = below + 2;
                                dest_x = x + 2;
                            }
                        }
                    }
                }
            }
        }

        if dest != usize::MAX {
            let v = self.vel[i];
            let mut speed = v >> 4;
            let mut frac = v & 0x0f;
            if speed == 0 {
                frac = cell & 0x07;
            }
            speed = (speed + GRAVITY).min(15);
            if dest != i + cols {
                speed = speed.clamp(6, 10);
            }
            let sum = frac + speed;
            if sum >= 16 {
                self.cells[i] &= COVERED_BIT;
                self.vel[i] = 0;
                self.trim_span(y, x);
                let nv = (speed << 4) | (sum & 0x0f);
                self.put_xy(dest_x, y + 1, dest, cell & GRAIN_MASK, nv);
                self.wake_around_vacated(x, y);
            } else {
                self.vel[i] = (speed << 4) | sum;
                self.set_awake(x, y);
            }
        } else {
            // Grain has settled: leave its awake bit cleared until disturbed.
            self.vel[i] = 0;
        }
    }

    fn step_once(&mut self) -> usize {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick as usize;
        let rev = (tick & 1) != 0;
        let cols = self.cols;
        let mut processed = 0usize;

        // Bottom-up bit-scan over strictly awake rows and strictly awake grains.
        let mut remaining_rows = self.awake_rows;
        while remaining_rows != 0 {
            let y = 63 - remaining_rows.leading_zeros() as usize;
            let row_bit = 1u64 << y;
            let [mut lo, mut hi] = self.row_awake[y];
            self.row_awake[y] = [0, 0];
            self.awake_rows &= !row_bit;
            let row_base = y * cols;

            if !rev {
                while lo != 0 {
                    let x = lo.trailing_zeros() as usize;
                    lo &= lo - 1;
                    self.step_grain(x, y, row_base, tick);
                    processed += 1;
                }
                while hi != 0 {
                    let x = 64 + hi.trailing_zeros() as usize;
                    hi &= hi - 1;
                    self.step_grain(x, y, row_base, tick);
                    processed += 1;
                }
            } else {
                while hi != 0 {
                    let bit = 63 - hi.leading_zeros() as usize;
                    hi ^= 1u64 << bit;
                    self.step_grain(64 + bit, y, row_base, tick);
                    processed += 1;
                }
                while lo != 0 {
                    let bit = 63 - lo.leading_zeros() as usize;
                    lo ^= 1u64 << bit;
                    self.step_grain(bit, y, row_base, tick);
                    processed += 1;
                }
            }

            // Pick up any newly woken rows strictly above `y`.
            remaining_rows = self.awake_rows & row_bit.wrapping_sub(1);
        }

        let poured = self.pour();
        self.active = self.awake_rows != 0 || poured;
        processed
    }
}
