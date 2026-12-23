//! Compiled `#![no_std]` WebAssembly world module for the Night Freight theme.
//!
//! Paints a nocturnal dusk valley behind desktop windows and drives a finite
//! illuminated freight-train journey across railway tracks dynamically routed
//! around anonymous open windows (`windows()`), arriving cleanly at its valley
//! terminus and settling to `set_idle()` with zero idle wakeups.

#![no_std]

mod paint;
mod path;
mod valley;

use path::{collect_walls, RouteScratch, Trip, Wall, MAX_WALLS};
use seeddesk_theme_sdk::{
    accessibility, dt_ms, events, set_idle, set_next_wake_ms, viewport_origin, viewport_size,
    windows, WorldCell, WorldEvent, MAX_SANDBOX_WINDOWS,
};
use valley::ValleyCache;

seeddesk_theme_sdk::trap_on_panic!();

/// Maximum concurrent displays tracked independently by the world.
/// Displays past the cap remain cleanly idle/empty with zero eviction thrash.
const MAX_CABINETS: usize = 8;
/// Minimum viewport dimensions large enough for a railway journey.
const MIN_VIEWPORT_W: f32 = 320.0;
const MIN_VIEWPORT_H: f32 = 200.0;
/// Maximum simulation delta applied in one step (100 ms), preventing multi-second
/// time jumps when resuming after `high_contrast`, `ExclusiveLock`, or `reduce_motion`.
const MAX_STEP_DT_MS: f32 = 100.0;
/// Viewport bounds tolerance (+/-2 logical px) so fractional display scales
/// (e.g. 2560 @ 150% -> 1706.67 vs 1707.0) match their cabinet without resets.
const BOUNDS_TOLERANCE_PX: f32 = 2.0;

#[inline]
fn bounds_match(
    a_origin: [f32; 2],
    a_size: [f32; 2],
    b_origin: [f32; 2],
    b_size: [f32; 2],
) -> bool {
    (a_origin[0] - b_origin[0]).abs() <= BOUNDS_TOLERANCE_PX
        && (a_origin[1] - b_origin[1]).abs() <= BOUNDS_TOLERANCE_PX
        && (a_size[0] - b_size[0]).abs() <= BOUNDS_TOLERANCE_PX
        && (a_size[1] - b_size[1]).abs() <= BOUNDS_TOLERANCE_PX
}

#[derive(Clone, Copy, PartialEq)]
struct WindowRecord {
    id: u64,
    rect: [f32; 4],
}

impl WindowRecord {
    const EMPTY: Self = Self {
        id: 0,
        rect: [0.0; 4],
    };
}

/// Coalesces simultaneous `WindowMoved` events sharing the same `timestamp_ms`
/// without re-running wall collection on intermediate batches within one step.
struct MoveBatch {
    at_ms: f64,
    items: [WindowRecord; MAX_SANDBOX_WINDOWS],
    count: usize,
}

impl MoveBatch {
    const EMPTY: Self = Self {
        at_ms: 0.0,
        items: [WindowRecord::EMPTY; MAX_SANDBOX_WINDOWS],
        count: 0,
    };

    fn add(&mut self, id: u64, rect: [f32; 4]) {
        for slot in &mut self.items[..self.count] {
            if slot.id == id {
                slot.rect = rect;
                return;
            }
        }
        if self.count < MAX_SANDBOX_WINDOWS {
            self.items[self.count] = WindowRecord { id, rect };
            self.count += 1;
        }
    }
}

#[derive(Clone, Copy)]
struct OutputCabinet {
    active: bool,
    output_id: u32,
    origin: [f32; 2],
    size: [f32; 2],
    valley: ValleyCache,
    trip: Trip,
}

impl OutputCabinet {
    const EMPTY: Self = Self {
        active: false,
        output_id: 0,
        origin: [0.0; 2],
        size: [0.0; 2],
        valley: ValleyCache::EMPTY,
        trip: Trip::EMPTY,
    };

    #[inline]
    fn matches_layout(&self, output_id: u32, origin: [f32; 2], size: [f32; 2]) -> bool {
        self.active
            && self.output_id == output_id
            && bounds_match(self.origin, self.size, origin, size)
    }

    fn reset(&mut self, output_id: u32, origin: [f32; 2], size: [f32; 2]) {
        self.output_id = output_id;
        self.origin = origin;
        self.size = size;
        if !(size[0].is_finite()
            && size[1].is_finite()
            && origin[0].is_finite()
            && origin[1].is_finite())
            || size[0] < MIN_VIEWPORT_W
            || size[1] < MIN_VIEWPORT_H
        {
            self.active = false;
            return;
        }
        if !self.valley.matches(size[0], size[1]) {
            self.valley.invalidate();
        }
        self.trip.reset_for(size[0], size[1]);
        self.active = true;
    }
}

/// Entire static world state is strictly zero-initialized (no non-zero enum tags)
/// so LLVM places it in `.bss` (`0` bytes in the compiled `.wasm` binary).
struct NightFreightWorld {
    cabinets: [OutputCabinet; MAX_CABINETS],
    tracked_windows: [WindowRecord; MAX_SANDBOX_WINDOWS],
    tracked_count: usize,
    replan_cursor: usize,
    windows_dirty: bool,
    was_suppressed: bool,
    rect_scratch: [[f32; 4]; MAX_SANDBOX_WINDOWS],
    wall_scratch: [Wall; MAX_WALLS],
    move_batch: MoveBatch,
    route_scratch: RouteScratch,
}

impl NightFreightWorld {
    const fn new() -> Self {
        Self {
            cabinets: [OutputCabinet::EMPTY; MAX_CABINETS],
            tracked_windows: [WindowRecord::EMPTY; MAX_SANDBOX_WINDOWS],
            tracked_count: 0,
            replan_cursor: 0,
            windows_dirty: false,
            was_suppressed: false,
            rect_scratch: [[0.0; 4]; MAX_SANDBOX_WINDOWS],
            wall_scratch: [Wall::ZERO; MAX_WALLS],
            move_batch: MoveBatch::EMPTY,
            route_scratch: RouteScratch::new(),
        }
    }

    fn find_slot(&self, output_id: u32) -> Option<usize> {
        for i in 0..MAX_CABINETS {
            if self.cabinets[i].active && self.cabinets[i].output_id == output_id {
                return Some(i);
            }
        }
        None
    }

    fn find_matching_bounds(&self, origin: [f32; 2], size: [f32; 2]) -> Option<usize> {
        for i in 0..MAX_CABINETS {
            if self.cabinets[i].active
                && bounds_match(self.cabinets[i].origin, self.cabinets[i].size, origin, size)
            {
                return Some(i);
            }
        }
        None
    }

    /// Returns the existing cabinet for `output_id`, adopts an existing active
    /// cabinet with identical viewport bounds on CRTC replug (avoiding stale
    /// wakeups and slot exhaustion), allocates an unused slot if fewer than
    /// `MAX_CABINETS` outputs are active, or returns `None` without evicting.
    fn ensure_cabinet(
        &mut self,
        output_id: u32,
        origin: [f32; 2],
        size: [f32; 2],
    ) -> Option<usize> {
        let valid_size = size[0].is_finite()
            && size[1].is_finite()
            && origin[0].is_finite()
            && origin[1].is_finite()
            && size[0] >= MIN_VIEWPORT_W
            && size[1] >= MIN_VIEWPORT_H;

        if let Some(slot) = self.find_slot(output_id) {
            if !valid_size {
                self.cabinets[slot].active = false;
                return None;
            }
            if !self.cabinets[slot].matches_layout(output_id, origin, size) {
                self.cabinets[slot].reset(output_id, origin, size);
                self.windows_dirty = true;
            }
            return self.cabinets[slot].active.then_some(slot);
        }

        if !valid_size {
            return None;
        }

        // Reuse an active cabinet owning the exact same viewport bounds on CRTC replug.
        if let Some(slot) = self.find_matching_bounds(origin, size) {
            self.cabinets[slot].output_id = output_id;
            return Some(slot);
        }

        for i in 0..MAX_CABINETS {
            if !self.cabinets[i].active {
                self.cabinets[i].reset(output_id, origin, size);
                self.windows_dirty = true;
                return self.cabinets[i].active.then_some(i);
            }
        }
        None
    }

    fn upsert_tracked_window(&mut self, id: u64, rect: [f32; 4]) {
        for slot in &mut self.tracked_windows[..self.tracked_count] {
            if slot.id == id {
                if slot.rect != rect {
                    slot.rect = rect;
                    self.windows_dirty = true;
                }
                return;
            }
        }
        if self.tracked_count < MAX_SANDBOX_WINDOWS {
            self.tracked_windows[self.tracked_count] = WindowRecord { id, rect };
            self.tracked_count += 1;
            self.windows_dirty = true;
        }
    }

    fn remove_tracked_window(&mut self, id: u64) {
        let mut i = 0;
        while i < self.tracked_count {
            if self.tracked_windows[i].id == id {
                self.tracked_count -= 1;
                self.tracked_windows[i] = self.tracked_windows[self.tracked_count];
                self.windows_dirty = true;
                return;
            }
            i += 1;
        }
    }

    /// Commits a coalesced simultaneous `WindowMoved` batch into `tracked_windows`
    /// without running per-flush wall collection or pathfinding; cabinets observe
    /// the final reconciled state once at the end of `world_step()`.
    fn flush_move_batch(&mut self) {
        if self.move_batch.count == 0 {
            return;
        }
        let batch_count = self.move_batch.count;
        for i in 0..batch_count {
            let item = self.move_batch.items[i];
            self.upsert_tracked_window(item.id, item.rect);
        }
        self.move_batch.count = 0;
    }

    fn sync_tracked_from_host(&mut self) {
        let mut count = 0usize;
        let mut changed = false;
        for win in windows() {
            if count >= MAX_SANDBOX_WINDOWS {
                break;
            }
            let rec = WindowRecord {
                id: win.id,
                rect: win.rect,
            };
            if count >= self.tracked_count || self.tracked_windows[count] != rec {
                changed = true;
            }
            self.tracked_windows[count] = rec;
            count += 1;
        }
        if count != self.tracked_count {
            changed = true;
        }
        self.tracked_count = count;
        if changed {
            self.windows_dirty = true;
        }
    }

    fn advance_cabinets_from_tracked(&mut self, dt_ms: f32) -> bool {
        let dirty = self.windows_dirty
            || self
                .cabinets
                .iter()
                .any(|c| c.active && !c.trip.has_observed_walls);
        let rect_count = self.tracked_count;
        if dirty {
            for i in 0..rect_count {
                self.rect_scratch[i] = self.tracked_windows[i].rect;
            }
            self.windows_dirty = false;
        }
        // Allow at most ONE cabinet to execute an A* replan per step so 8 displays
        // replanning together spread smoothly across consecutive frames well under fuel cap.
        let mut replan_budget = true;
        let start = self.replan_cursor % MAX_CABINETS;
        let mut any_active = false;
        for offset in 0..MAX_CABINETS {
            let i = (start + offset) % MAX_CABINETS;
            if !self.cabinets[i].active {
                continue;
            }
            let had_budget = replan_budget;
            if dirty || !self.cabinets[i].trip.has_observed_walls {
                let origin = self.cabinets[i].origin;
                let size = self.cabinets[i].size;
                let wall_count = collect_walls(
                    &self.rect_scratch[..rect_count],
                    origin,
                    size,
                    &mut self.wall_scratch,
                );
                let _ = self.cabinets[i].trip.advance_with_walls(
                    &self.wall_scratch[..wall_count],
                    dt_ms,
                    &mut self.route_scratch,
                    &mut replan_budget,
                );
            } else {
                let _ = self.cabinets[i].trip.advance_stationary(
                    dt_ms,
                    &mut self.route_scratch,
                    &mut replan_budget,
                );
            }
            if had_budget && !replan_budget {
                self.replan_cursor = (i + 1) % MAX_CABINETS;
            }
            if self.cabinets[i].trip.active() {
                any_active = true;
            }
        }
        any_active
    }

    fn step(&mut self) {
        let a11y = accessibility();
        self.move_batch.count = 0;

        for event in events() {
            match event {
                WorldEvent::WindowMoved {
                    window_id,
                    rect,
                    timestamp_ms,
                    ..
                } => {
                    if self.move_batch.count > 0 && timestamp_ms != self.move_batch.at_ms {
                        self.flush_move_batch();
                    }
                    self.move_batch.at_ms = timestamp_ms;
                    self.move_batch.add(window_id, rect);
                }
                WorldEvent::DisplayLayoutChanged {
                    output_id,
                    bounds: [x, y, w, h],
                    ..
                } => {
                    self.flush_move_batch();
                    let _ = self.ensure_cabinet(output_id, [x, y], [w, h]);
                }
                WorldEvent::WindowOpened {
                    window_id, rect, ..
                } => {
                    self.flush_move_batch();
                    self.upsert_tracked_window(window_id, rect);
                }
                WorldEvent::WindowClosed { window_id, .. } => {
                    self.flush_move_batch();
                    self.remove_tracked_window(window_id);
                }
                WorldEvent::OverflowResync { .. } => {
                    self.flush_move_batch();
                    self.sync_tracked_from_host();
                }
                WorldEvent::PointerMoved { .. }
                | WorldEvent::PointerButton { .. }
                | WorldEvent::ControlStateChanged { .. } => {}
            }
        }
        self.flush_move_batch();
        self.sync_tracked_from_host();

        if a11y.screen_effects_off {
            self.was_suppressed = true;
            set_idle();
            return;
        }

        // Cap per-step delta to 100 ms so resuming from high_contrast,
        // ExclusiveLock, or reduce_motion continues smoothly without jumping.
        let raw_dt = dt_ms();
        let clean_dt = if raw_dt.is_finite() && raw_dt > 0.0 {
            raw_dt.min(MAX_STEP_DT_MS)
        } else {
            0.0
        };
        let effective_dt = if self.was_suppressed || a11y.reduce_motion {
            0.0
        } else {
            clean_dt
        };
        self.was_suppressed = a11y.reduce_motion;

        let any_active = self.advance_cabinets_from_tracked(effective_dt);

        if any_active {
            set_next_wake_ms(0);
        } else {
            set_idle();
        }
    }

    fn render(&mut self, output_id: u32) {
        let a11y = accessibility();
        if a11y.reduce_motion || a11y.high_contrast || a11y.screen_effects_off {
            return;
        }
        let origin = viewport_origin();
        let size = viewport_size();
        let Some(slot) = self.ensure_cabinet(output_id, origin, size) else {
            return;
        };
        if !self.cabinets[slot].valley.matches(size[0], size[1]) {
            self.cabinets[slot].valley.rebuild(size[0], size[1]);
        }
        let cabinet = &self.cabinets[slot];
        paint::draw_scene(&cabinet.valley, &cabinet.trip);
    }
}

static WORLD: WorldCell<NightFreightWorld> = WorldCell::new(NightFreightWorld::new());

fn step() {
    WORLD.with(NightFreightWorld::step);
}

fn render(output_id: u32) {
    WORLD.with(|world| world.render(output_id));
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
