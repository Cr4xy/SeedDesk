//! One display's water: the windows standing in it, its clock, and the steps
//! of the bundle's simulation each of its frames takes.
//!
//! The basin itself lives in the renderer, one per display, as the step
//! material's float targets. This side only decides what each frame runs:
//! - `INIT` the first time, after a resize and after the theme was held still,
//!   giving flat water with the windows standing in it;
//! - `MARK` and `DISPLACE` once the windows moved, which mark where windows
//!   stand now beside where they stood, then push the water beside every edge
//!   that advanced and pull it where one drew back;
//! - `ADVANCE` as many damped wave steps as the time since the last frame
//!   holds;
//! - `CLEAR` once the waves have died away, after which a frame draws the
//!   water alone and the world sleeps.

use seeddesk_theme_kit::math::floor;
use seeddesk_theme_sdk::{AnonymizedWindowRect, MAX_SANDBOX_MATERIAL_PASSES};

/// The windows one display's row of the data texture holds.
pub const MAX_WALLS: usize = 24;
/// The share of the display the step material's targets cover each way, as
/// the bundle declares it: the module counts the grid's cells with it.
pub const PING_PONG_SCALE: f32 = 0.2;
/// How quickly waves die away, per second, as the step material's uniforms
/// say.
pub const DAMPING: f32 = 1.35;
/// Waves count as gone once `damping * seconds since the last move` reaches
/// this: their height is then below a quarter of a percent of what it was.
pub const SETTLE: f32 = 6.0;
/// The longest grid side the wave speed is authored at, and its ticks per
/// second there; larger grids tick faster so waves cross a display alike.
pub const REF_SIDE: f32 = 160.0;
pub const BASE_HZ: f32 = 120.0;
/// The most time one frame integrates: a display paused for longer, by the
/// lock screen or by a theme held still, resumes where it stopped.
pub const MAX_DT_MS: f64 = 100.0;
/// After a gap this long in the middle of moving water, the water starts
/// over calm rather than carrying stale waves on.
pub const RESUME_GAP_MS: f64 = 1_000.0;
/// The steps a frame may take beside the pass that shows the water.
pub const MAX_STEP_PASSES: usize = MAX_SANDBOX_MATERIAL_PASSES - 1;
/// How many ticks one step may integrate when a frame owes more than it has
/// steps for: the wave speed per step then stays below 0.6 cells, well
/// within what the damped scheme holds steady.
pub const MAX_TICKS_PER_STEP: f32 = 1.5;
/// Step numbers run from 1 to this and over again; 0 is a basin no step wrote.
pub const STEP_MODULUS: u32 = 1 << 23;
/// A display whose last step lies this far behind the world's newest starts
/// over, so its basin never holds a number that looks newer than the next.
pub const STEP_RESTART_GAP: u32 = STEP_MODULUS / 4;
/// A display that wants frames but goes undrawn for this many world steps and
/// this long is dormant: it stops asking for frames and, drawn again, starts
/// over calm. A display undrawn as long while it wants nothing is only quiet;
/// its slot is taken by another only once all are held.
pub const DORMANT_STEPS: u64 = 8;
pub const DORMANT_MS: f64 = 1_000.0;
/// Windows narrower or lower than this, in logical pixels, stand in no water.
pub const MIN_WALL_PX: f32 = 1.0;

pub const MODE_INIT: f32 = 0.0;
pub const MODE_DISPLACE: f32 = 1.0;
pub const MODE_ADVANCE: f32 = 2.0;
pub const MODE_CLEAR: f32 = 3.0;
pub const MODE_MARK: f32 = 4.0;

fn round(value: f32) -> f32 {
    floor(value + 0.5)
}

/// The cells of the simulation grid the renderer gives a display of `size`
/// logical pixels at `scale`, before any quality budget shrinks it further.
#[must_use]
pub fn grid_of(size: [f32; 2], scale: f32) -> [u32; 2] {
    let cells = |side: f32| {
        let pixels = floor(side * scale);
        (floor(pixels * PING_PONG_SCALE) as u32).max(1)
    };
    [cells(size[0]), cells(size[1])]
}

/// The world-wide step number after `counter`, from 1 to [`STEP_MODULUS`]
/// and over again: every display's basin only ever sees numbers rising.
pub fn next_number(counter: &mut u32) -> f32 {
    *counter = if *counter + 1 >= STEP_MODULUS {
        1
    } else {
        *counter + 1
    };
    *counter as f32
}

/// How far step number `newer` lies after `older`, around the modulus.
#[must_use]
pub fn numbers_between(older: u32, newer: u32) -> u32 {
    if newer >= older {
        newer - older
    } else {
        newer + STEP_MODULUS - 1 - older
    }
}

/// Ticks per second for `grid`: [`BASE_HZ`] up to [`REF_SIDE`] cells, and
/// as many more as the grid is longer.
#[must_use]
pub fn hz_of(grid: [u32; 2]) -> f32 {
    let longest = grid[0].max(grid[1]).max(1) as f32;
    BASE_HZ * (longest / REF_SIDE).max(1.0)
}

/// What a frame of one display runs before showing its water.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Plan {
    /// Each step's `mp.params[0]`.
    pub steps: [[f32; 4]; MAX_STEP_PASSES],
    pub count: usize,
    /// How far the water is between its last two steps.
    pub fraction: f32,
    /// Whether the water is to be shown calm: it has no waves to show.
    pub calm: bool,
}

impl Plan {
    fn push(&mut self, uniforms: [f32; 4]) {
        if self.count < MAX_STEP_PASSES {
            self.steps[self.count] = uniforms;
            self.count += 1;
        }
    }

    #[must_use]
    pub fn steps(&self) -> &[[f32; 4]] {
        &self.steps[..self.count]
    }
}

pub struct Slot {
    pub used: bool,
    pub output_id: u32,
    pub origin: [f32; 2],
    pub size: [f32; 2],
    pub scale: f32,
    grid: [u32; 2],
    /// The windows on this display, as shares of it, in a fixed order.
    walls: [[f32; 4]; MAX_WALLS],
    /// The same windows in whole cells, which alone decide whether they moved.
    cells: [[u32; 4]; MAX_WALLS],
    wall_count: usize,
    /// Moves on every change of the windows; `seen` is the one the basin has.
    wall_gen: u32,
    seen_gen: u32,
    needs_init: bool,
    last_ms: Option<f64>,
    /// The world step this display was drawn at last, and when.
    last_step: u64,
    last_seen_ms: f64,
    /// Since which world step, and when, the display has wanted a frame it was
    /// not drawn for: `waiting` says whether it does.
    waiting: bool,
    waiting_step: u64,
    waiting_ms: f64,
    /// Ticks the clock owes the basin, less than one after a frame.
    owed: f32,
    ticks_since_move: f32,
    active: bool,
    /// The step number this display's basin was last given.
    last_number: u32,
}

impl Slot {
    /// Every field zero, so a world of empty slots takes no initial data.
    pub const EMPTY: Self = Self {
        used: false,
        output_id: 0,
        origin: [0.0; 2],
        size: [0.0; 2],
        scale: 0.0,
        grid: [0, 0],
        walls: [[0.0; 4]; MAX_WALLS],
        cells: [[0; 4]; MAX_WALLS],
        wall_count: 0,
        wall_gen: 0,
        seen_gen: 0,
        needs_init: false,
        last_ms: None,
        last_step: 0,
        last_seen_ms: 0.0,
        waiting: false,
        waiting_step: 0,
        waiting_ms: 0.0,
        owed: 0.0,
        ticks_since_move: 0.0,
        active: false,
        last_number: 0,
    };

    /// Takes the slot for a display; its water starts over.
    pub fn open(&mut self, output_id: u32, origin: [f32; 2], size: [f32; 2], scale: f32) {
        *self = Self::EMPTY;
        self.used = true;
        self.output_id = output_id;
        self.resize(origin, size, scale);
    }

    /// The display took another place, size or scale: its water starts over.
    pub fn resize(&mut self, origin: [f32; 2], size: [f32; 2], scale: f32) {
        self.origin = origin;
        self.size = size;
        self.scale = scale;
        self.grid = grid_of(size, scale);
        self.wall_count = 0;
        self.cells = [[0; 4]; MAX_WALLS];
        self.walls = [[0.0; 4]; MAX_WALLS];
        self.wall_gen = self.wall_gen.wrapping_add(1);
        self.restart();
    }

    /// The next frame starts the water over, calm, where the windows stand.
    pub fn restart(&mut self) {
        self.needs_init = true;
        self.active = false;
        self.owed = 0.0;
        self.last_ms = None;
    }

    /// Whether the display has gone undrawn for [`DORMANT_STEPS`] world steps
    /// and [`DORMANT_MS`], whether it wanted frames or rested quietly.
    #[must_use]
    pub fn is_undrawn(&self, steps: u64, now_ms: f64) -> bool {
        self.used
            && steps.saturating_sub(self.last_step) >= DORMANT_STEPS
            && now_ms - self.last_seen_ms >= DORMANT_MS
    }

    /// Whether the display wanted frames and went undrawn for
    /// [`DORMANT_STEPS`] world steps and [`DORMANT_MS`]: it was unplugged.
    #[must_use]
    pub fn is_dormant(&self, steps: u64, now_ms: f64) -> bool {
        self.used
            && self.waiting
            && steps.saturating_sub(self.waiting_step) >= DORMANT_STEPS
            && now_ms - self.waiting_ms >= DORMANT_MS
    }

    fn has_work(&self) -> bool {
        self.active || self.needs_init || self.wall_gen != self.seen_gen
    }

    /// Notes at world step `steps` whether the display wants a frame, which
    /// starts its dormancy clock unless one runs already.
    pub fn note_demand(&mut self, steps: u64, now_ms: f64) {
        if !(self.used && self.has_work()) {
            self.waiting = false;
        } else if !self.waiting {
            self.waiting = true;
            self.waiting_step = steps;
            self.waiting_ms = now_ms;
        }
    }

    /// The display is drawn at world step `steps`: answers whether it comes back
    /// from dormancy, and stops its clock.
    pub fn drawn(&mut self, steps: u64, now_ms: f64) -> bool {
        let back = self.is_dormant(steps, now_ms);
        self.waiting = false;
        self.last_step = steps;
        self.last_seen_ms = now_ms;
        back
    }

    /// Whether a frame of this display has work to do. A dormant display asks
    /// for none, whatever moves on it.
    #[must_use]
    pub fn wants_frames(&self, steps: u64, now_ms: f64) -> bool {
        self.used && !self.is_dormant(steps, now_ms) && self.has_work()
    }

    /// Whether the display's bounds share any area with `origin` and `size`.
    #[must_use]
    pub fn overlaps(&self, origin: [f32; 2], size: [f32; 2]) -> bool {
        self.used
            && origin[0] < self.origin[0] + self.size[0]
            && self.origin[0] < origin[0] + size[0]
            && origin[1] < self.origin[1] + self.size[1]
            && self.origin[1] < origin[1] + size[1]
    }

    #[must_use]
    pub fn hz(&self) -> f32 {
        hz_of(self.grid)
    }

    /// The windows as shares of the display, `[left, top, right, bottom]`,
    /// for its row of the data texture.
    #[must_use]
    pub fn wall(&self, index: usize) -> [f32; 4] {
        if index < self.wall_count {
            self.walls[index]
        } else {
            [0.0; 4]
        }
    }

    /// Takes the windows standing on this display now, the largest
    /// [`MAX_WALLS`] of them; answers whether any moved by a whole cell.
    pub fn set_walls(&mut self, windows: &[AnonymizedWindowRect]) -> bool {
        let mut walls = [[0.0f32; 4]; MAX_WALLS];
        let mut cells = [[0u32; 4]; MAX_WALLS];
        let mut areas = [0.0f32; MAX_WALLS];
        let mut count = 0usize;
        let [gw, gh] = self.grid.map(|cells| cells as f32);
        for window in windows {
            let [x, y, w, h] = window.rect;
            let finite = x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite();
            if !(finite && w >= MIN_WALL_PX && h >= MIN_WALL_PX) {
                continue;
            }
            let share =
                |value: f32, origin: f32, extent: f32| ((value - origin) / extent).clamp(0.0, 1.0);
            let left = share(x, self.origin[0], self.size[0]);
            let right = share(x + w, self.origin[0], self.size[0]);
            let top = share(y, self.origin[1], self.size[1]);
            let bottom = share(y + h, self.origin[1], self.size[1]);
            let cell = [
                round(left * gw) as u32,
                round(top * gh) as u32,
                round(right * gw) as u32,
                round(bottom * gh) as u32,
            ];
            if cell[2] <= cell[0] || cell[3] <= cell[1] {
                continue;
            }
            let area = (right - left) * (bottom - top);
            let at = if count < MAX_WALLS {
                count += 1;
                count - 1
            } else {
                let mut smallest = 0;
                for index in 1..MAX_WALLS {
                    if areas[index] < areas[smallest] {
                        smallest = index;
                    }
                }
                if areas[smallest] >= area {
                    continue;
                }
                smallest
            };
            walls[at] = [left, top, right, bottom];
            cells[at] = cell;
            areas[at] = area;
        }
        // A fixed order, without twins, so a change of stacking alone moves
        // nothing.
        for i in 1..count {
            let mut j = i;
            while j > 0 && cells[j] < cells[j - 1] {
                cells.swap(j, j - 1);
                walls.swap(j, j - 1);
                j -= 1;
            }
        }
        let mut kept = 0usize;
        for i in 0..count {
            if kept > 0 && cells[i] == cells[kept - 1] {
                continue;
            }
            cells[kept] = cells[i];
            walls[kept] = walls[i];
            kept += 1;
        }
        let changed = kept != self.wall_count || cells[..kept] != self.cells[..kept];
        if changed {
            self.cells = cells;
            self.walls = walls;
            self.wall_count = kept;
            self.wall_gen = self.wall_gen.wrapping_add(1);
        }
        changed
    }

    fn step(&mut self, slot: usize, mode: f32, ticks: f32, counter: &mut u32) -> [f32; 4] {
        let mut number = next_number(counter);
        if mode == MODE_INIT && *counter == self.last_number {
            // A start numbered as the basin's last step would look drawn again.
            number = next_number(counter);
        }
        self.last_number = *counter;
        [number, ticks, 1.0 / self.hz(), slot as f32 * 8.0 + mode]
    }

    /// Lays the water still for Reduce motion: the frame shows it calm, and
    /// it starts over once motion is back.
    pub fn hold_still(&mut self) {
        self.restart();
        self.seen_gen = self.wall_gen;
    }

    /// The steps this display's frame at `now_ms` takes, as slot `slot`,
    /// numbered after the world's `counter`. Water with no waves left is shown
    /// calm, whatever its basin still holds: a renderer that skipped the steps
    /// clearing it shows no frozen ripples.
    pub fn plan(&mut self, slot: usize, now_ms: f64, counter: &mut u32) -> Plan {
        let mut plan = self.steps_for(slot, now_ms, counter);
        plan.calm = !self.active;
        plan
    }

    fn steps_for(&mut self, slot: usize, now_ms: f64, counter: &mut u32) -> Plan {
        let mut plan = Plan::default();
        let elapsed = self.last_ms.map_or(0.0, |last| now_ms - last);
        self.last_ms = Some(now_ms);
        if self.active && elapsed > RESUME_GAP_MS {
            self.needs_init = true;
        }
        if self.last_number != 0 && numbers_between(self.last_number, *counter) > STEP_RESTART_GAP {
            self.needs_init = true;
        }
        let dt = elapsed.clamp(0.0, MAX_DT_MS) as f32;
        let hz = self.hz();

        if self.needs_init {
            plan.push(self.step(slot, MODE_INIT, 1.0, counter));
            self.needs_init = false;
            self.seen_gen = self.wall_gen;
            self.active = false;
            self.owed = 0.0;
            return plan;
        }

        let mut owed_now = dt * hz / 1_000.0;
        if self.seen_gen != self.wall_gen {
            plan.push(self.step(slot, MODE_MARK, 1.0, counter));
            plan.push(self.step(slot, MODE_DISPLACE, 1.0, counter));
            self.seen_gen = self.wall_gen;
            if !self.active {
                // Still water is pushed now: no time has passed for its waves.
                self.owed = 0.0;
                owed_now = 0.0;
            }
            self.active = true;
            self.ticks_since_move = 0.0;
        }
        if !self.active {
            return plan;
        }
        if self.ticks_since_move * DAMPING >= SETTLE * hz {
            plan.push(self.step(slot, MODE_CLEAR, 1.0, counter));
            self.active = false;
            self.owed = 0.0;
            return plan;
        }
        self.owed += owed_now;
        let room = MAX_STEP_PASSES - plan.count;
        let mut steps = floor(self.owed) as usize;
        let mut ticks = 1.0;
        if steps > room {
            steps = room;
            ticks = (self.owed / steps as f32).min(MAX_TICKS_PER_STEP);
        }
        for _ in 0..steps {
            plan.push(self.step(slot, MODE_ADVANCE, ticks, counter));
        }
        let advanced = steps as f32 * ticks;
        self.ticks_since_move += advanced;
        // A frame owing more than its steps can take lets the rest go.
        self.owed = (self.owed - advanced).clamp(0.0, 0.999);
        plan.fraction = self.owed;
        plan
    }
}
