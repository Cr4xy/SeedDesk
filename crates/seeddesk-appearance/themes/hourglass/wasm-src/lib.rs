//! Compiled `#![no_std]` WebAssembly world module for the Hourglass theme.
//!
//! Simulates a conserved charge of three minerals (amber gold, terracotta coral,
//! and parchment pearl) pouring from a cut-glass and brass top hopper onto the
//! desktop floor and onto the top ledges of anonymous open windows. Moving or
//! closing a window cascades or displaces the sand cleanly without tunneling;
//! primary-clicking the hopper on bare desktop releases a burst or flips/refills
//! an emptied hourglass. Settles cleanly to `set_idle()` once all grains rest.

#![no_std]

mod bed;
mod paint;

use bed::{Bed, DisplaceScratch, MIN_VIEWPORT_H, MIN_VIEWPORT_W};
use paint::{PaintPaths, PaintScratch};
use seeddesk_theme_sdk::{
    accessibility, dt_ms, events, set_idle, set_next_wake_ms, viewport_origin, viewport_size,
    windows, AnonymizedWindowRect, WorldCell, WorldEvent, MAX_SANDBOX_WINDOWS,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Maximum concurrent displays simulated independently (matching Marquetry).
/// Displays beyond this cap are left without a cabinet instead of thrashing eviction.
const MAX_CABINETS: usize = 8;
/// Viewport bounds tolerance (+/-2 logical px) so fractional display scales
/// (e.g. 2560 @ 150% -> 1706.67 vs 1707.0) match their cabinet without resets.
const BOUNDS_TOLERANCE_PX: f32 = 2.0;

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
/// Linux evdev `BTN_LEFT` (primary pointer button).
const PRIMARY_BUTTON: u32 = 0x110;
/// Shared directional-push scan+shift budget on a single display per `world_step`.
const STEP_PUSH_BUDGET_SINGLE: usize = 1800;
/// Shared directional-push scan+shift budget across 2..=4 displays per `world_step`.
const STEP_PUSH_BUDGET_MED: usize = 1000;
/// Shared directional-push scan+shift budget across 5..=8 displays per `world_step`.
const STEP_PUSH_BUDGET_MANY: usize = 450;
/// Shared BFS visit budget on a single display per `world_step` (full displacement
/// when opening a 200x120 window directly over a settled 720p pile).
const STEP_BFS_BUDGET_SINGLE: usize = 900;
/// Shared BFS visit budget across 2..=4 displays per `world_step`.
const STEP_BFS_BUDGET_MED: usize = 450;
/// Shared BFS visit budget across 5..=8 displays per `world_step`.
const STEP_BFS_BUDGET_MANY: usize = 260;
/// Maximum awake grain updates allowed across all displays in a normal step.
const STEP_GRAIN_BUDGET_NORMAL: usize = 720;
/// Tighter grain update budget when window walls already displaced sand on 1 display.
const STEP_GRAIN_BUDGET_SINGLE_WALL_CHANGED: usize = 300;
/// Tighter grain update budget when window walls already displaced sand on 2..=4 displays.
const STEP_GRAIN_BUDGET_MED_WALL_CHANGED: usize = 240;
/// Tightest grain budget when 5..=8 displays all synced walls this step.
const STEP_GRAIN_BUDGET_MANY_WALL_CHANGED: usize = 160;

const fn max_flushes_for_slots(slots: usize) -> usize {
    if slots <= 1 {
        1
    } else {
        0
    }
}

const fn push_budget_for_slots(slots: usize) -> usize {
    match slots {
        0..=1 => STEP_PUSH_BUDGET_SINGLE,
        2..=4 => STEP_PUSH_BUDGET_MED,
        _ => STEP_PUSH_BUDGET_MANY,
    }
}

const fn bfs_budget_for_slots(slots: usize) -> usize {
    match slots {
        0..=1 => STEP_BFS_BUDGET_SINGLE,
        2..=4 => STEP_BFS_BUDGET_MED,
        _ => STEP_BFS_BUDGET_MANY,
    }
}

struct Cabinet {
    active_slot: bool,
    output_id: u32,
    origin: [f32; 2],
    size: [f32; 2],
    bed: Bed,
}

impl Cabinet {
    const fn empty() -> Self {
        Self {
            active_slot: false,
            output_id: 0,
            origin: [0.0; 2],
            size: [0.0; 2],
            bed: Bed::empty(),
        }
    }

    fn matches_layout(&self, output_id: u32, origin: [f32; 2], size: [f32; 2]) -> bool {
        self.active_slot
            && self.output_id == output_id
            && bounds_match(self.origin, self.size, origin, size)
    }

    fn hopper_contains_session_point(&self, pos: [f32; 2]) -> bool {
        if !self.active_slot
            || self.bed.cols == 0
            || self.bed.rows == 0
            || !pos[0].is_finite()
            || !pos[1].is_finite()
        {
            return false;
        }
        let lx = pos[0] - self.origin[0];
        let ly = pos[1] - self.origin[1];
        let [hx, hy, hw, hh] = self.bed.hopper_rect_local();
        lx >= hx && lx <= hx + hw && ly >= hy && ly <= hy + hh
    }
}

/// Groups simultaneous `WindowMoved` events sharing one `timestamp_ms` so
/// multi-window moves apply as a single atomic wall transition.
struct MoveBatch {
    at_ms: f64,
    items: [AnonymizedWindowRect; MAX_SANDBOX_WINDOWS],
    count: usize,
}

impl MoveBatch {
    const fn empty() -> Self {
        Self {
            at_ms: 0.0,
            items: [AnonymizedWindowRect {
                id: 0,
                rect: [0.0; 4],
                focused: false,
            }; MAX_SANDBOX_WINDOWS],
            count: 0,
        }
    }

    fn add(&mut self, id: u64, rect: [f32; 4]) {
        for slot in &mut self.items[..self.count] {
            if slot.id == id {
                slot.rect = rect;
                return;
            }
        }
        if self.count < MAX_SANDBOX_WINDOWS {
            self.items[self.count] = AnonymizedWindowRect {
                id,
                rect,
                focused: false,
            };
            self.count += 1;
        }
    }
}

struct HourglassWorld {
    cabinets: [Cabinet; MAX_CABINETS],
    cabinet_cursor: usize,
    /// Tracks open windows incrementally during event-batch processing.
    tracked_windows: [AnonymizedWindowRect; MAX_SANDBOX_WINDOWS],
    tracked_count: usize,
    /// Reusable scratch storage for authoritative `windows()` snapshots and
    /// timestamp-grouped `WindowMoved` batches (avoids stack zeroing per step).
    auth_windows: [AnonymizedWindowRect; MAX_SANDBOX_WINDOWS],
    move_batch: MoveBatch,
    was_suppressed: bool,
    /// Allows one wake probe if the host renders an output before sending
    /// `DisplayLayoutChanged`, without ever spinning when zero displays exist.
    probed_empty: bool,
    displace_scratch: DisplaceScratch,
    paint_scratch: PaintScratch,
}

impl HourglassWorld {
    const fn new() -> Self {
        Self {
            cabinets: [
                Cabinet::empty(),
                Cabinet::empty(),
                Cabinet::empty(),
                Cabinet::empty(),
                Cabinet::empty(),
                Cabinet::empty(),
                Cabinet::empty(),
                Cabinet::empty(),
            ],
            cabinet_cursor: 0,
            tracked_windows: [AnonymizedWindowRect {
                id: 0,
                rect: [0.0; 4],
                focused: false,
            }; MAX_SANDBOX_WINDOWS],
            tracked_count: 0,
            auth_windows: [AnonymizedWindowRect {
                id: 0,
                rect: [0.0; 4],
                focused: false,
            }; MAX_SANDBOX_WINDOWS],
            move_batch: MoveBatch::empty(),
            was_suppressed: false,
            probed_empty: false,
            displace_scratch: DisplaceScratch::new(),
            paint_scratch: PaintScratch::new(),
        }
    }

    fn find_slot(&self, output_id: u32) -> Option<usize> {
        for i in 0..MAX_CABINETS {
            if self.cabinets[i].active_slot && self.cabinets[i].output_id == output_id {
                return Some(i);
            }
        }
        None
    }

    fn find_slot_by_bounds(&self, origin: [f32; 2], size: [f32; 2]) -> Option<usize> {
        for i in 0..MAX_CABINETS {
            if self.cabinets[i].active_slot
                && bounds_match(self.cabinets[i].origin, self.cabinets[i].size, origin, size)
            {
                return Some(i);
            }
        }
        None
    }

    fn alloc_free_slot(&self) -> Option<usize> {
        for i in 0..MAX_CABINETS {
            if !self.cabinets[i].active_slot {
                return Some(i);
            }
        }
        None
    }

    fn ensure_cabinet(
        &mut self,
        output_id: u32,
        origin: [f32; 2],
        size: [f32; 2],
        auth_count: usize,
    ) -> Option<usize> {
        if !size[0].is_finite()
            || !size[1].is_finite()
            || !origin[0].is_finite()
            || !origin[1].is_finite()
            || size[0] < MIN_VIEWPORT_W
            || size[1] < MIN_VIEWPORT_H
        {
            if let Some(slot) = self.find_slot(output_id) {
                self.cabinets[slot].active_slot = false;
            }
            return None;
        }
        if let Some(slot) = self.find_slot(output_id) {
            if self.cabinets[slot].matches_layout(output_id, origin, size) {
                return Some(slot);
            }
            // Clear any stale cabinet occupying the target viewport bounds.
            for other in 0..MAX_CABINETS {
                if other != slot
                    && self.cabinets[other].active_slot
                    && bounds_match(
                        self.cabinets[other].origin,
                        self.cabinets[other].size,
                        origin,
                        size,
                    )
                {
                    self.cabinets[other].active_slot = false;
                }
            }
            self.cabinets[slot].origin = origin;
            self.cabinets[slot].size = size;
            self.cabinets[slot].bed.reset(
                size[0],
                size[1],
                origin,
                &self.auth_windows[..auth_count],
            );
            return Some(slot);
        }
        // On CRTC replug (different `output_id` with identical viewport bounds),
        // reuse the existing cabinet seamlessly so the stale output cannot steal
        // hopper clicks or consume a duplicate cabinet slot.
        if let Some(slot) = self.find_slot_by_bounds(origin, size) {
            self.cabinets[slot].output_id = output_id;
            return Some(slot);
        }
        // Leave displays beyond MAX_CABINETS without a cabinet rather than
        // thrashing eviction and resetting active sand beds every frame.
        let slot = self.alloc_free_slot()?;
        self.cabinets[slot].active_slot = true;
        self.cabinets[slot].output_id = output_id;
        self.cabinets[slot].origin = origin;
        self.cabinets[slot].size = size;
        self.cabinets[slot]
            .bed
            .reset(size[0], size[1], origin, &self.auth_windows[..auth_count]);
        Some(slot)
    }

    fn snapshot_open_windows(&mut self) -> usize {
        let mut count = 0usize;
        for w in windows() {
            if count < MAX_SANDBOX_WINDOWS {
                self.auth_windows[count] = w;
                count += 1;
            }
        }
        count
    }

    fn apply_tracked_walls(&mut self, push_budget: &mut usize, bfs_budget: &mut usize) -> bool {
        let count = self.tracked_count;
        let mut any_changed = false;
        for i in 0..MAX_CABINETS {
            if !self.cabinets[i].active_slot {
                continue;
            }
            let origin = self.cabinets[i].origin;
            any_changed |= self.cabinets[i].bed.sync_walls(
                origin,
                &self.tracked_windows[..count],
                &mut self.displace_scratch,
                push_budget,
                bfs_budget,
            );
        }
        any_changed
    }

    fn commit_move_batch_to_tracked(&mut self) -> bool {
        if self.move_batch.count == 0 {
            return false;
        }
        for bi in 0..self.move_batch.count {
            let mv = self.move_batch.items[bi];
            let mut updated = false;
            for tw in &mut self.tracked_windows[..self.tracked_count] {
                if tw.id == mv.id {
                    tw.rect = mv.rect;
                    updated = true;
                    break;
                }
            }
            if !updated && self.tracked_count < MAX_SANDBOX_WINDOWS {
                self.tracked_windows[self.tracked_count] = mv;
                self.tracked_count += 1;
            }
        }
        self.move_batch.count = 0;
        true
    }

    fn flush_move_batch(
        &mut self,
        flushes: &mut usize,
        max_flushes: usize,
        push_budget: &mut usize,
        bfs_budget: &mut usize,
    ) -> bool {
        if !self.commit_move_batch_to_tracked() {
            return false;
        }
        if *flushes < max_flushes {
            *flushes += 1;
            return self.apply_tracked_walls(push_budget, bfs_budget);
        }
        false
    }

    fn point_covered_by_window(pos: [f32; 2], open: &[AnonymizedWindowRect]) -> bool {
        for w in open {
            let [x, y, ww, wh] = w.rect;
            if pos[0] >= x && pos[0] <= x + ww && pos[1] >= y && pos[1] <= y + wh {
                return true;
            }
        }
        false
    }

    fn step(&mut self) {
        let a11y = accessibility();
        let auth_count = self.snapshot_open_windows();

        if a11y.screen_effects_off {
            for event in events() {
                if let WorldEvent::DisplayLayoutChanged {
                    output_id,
                    bounds: [x, y, w, h],
                    ..
                } = event
                {
                    let _ = self.ensure_cabinet(output_id, [x, y], [w, h], auth_count);
                }
            }
            self.was_suppressed = true;
            set_idle();
            return;
        }

        let effective_dt = if self.was_suppressed || a11y.reduce_motion {
            0.0
        } else {
            let raw = dt_ms();
            if raw.is_finite() && raw > 0.0 {
                raw
            } else {
                0.0
            }
        };
        self.was_suppressed = a11y.reduce_motion;

        self.move_batch.count = 0;
        let initial_slots = self.cabinets.iter().filter(|c| c.active_slot).count();
        let mut max_flushes = max_flushes_for_slots(initial_slots);
        let mut flushes = 0usize;
        let mut push_budget = push_budget_for_slots(initial_slots);
        let mut bfs_budget = bfs_budget_for_slots(initial_slots);
        let mut wall_changed = false;
        let mut pending_clicks: [[f32; 2]; 4] = [[0.0; 2]; 4];
        let mut click_count = 0usize;

        for event in events() {
            match event {
                WorldEvent::WindowMoved {
                    window_id,
                    rect,
                    timestamp_ms,
                    ..
                } => {
                    if flushes >= max_flushes {
                        continue;
                    }
                    if self.move_batch.count > 0 && timestamp_ms != self.move_batch.at_ms {
                        wall_changed |= self.flush_move_batch(
                            &mut flushes,
                            max_flushes,
                            &mut push_budget,
                            &mut bfs_budget,
                        );
                    }
                    if flushes < max_flushes {
                        if self.move_batch.count == 0 {
                            self.move_batch.at_ms = timestamp_ms;
                        }
                        self.move_batch.add(window_id, rect);
                    }
                }
                WorldEvent::DisplayLayoutChanged {
                    output_id,
                    bounds: [x, y, w, h],
                    ..
                } => {
                    if flushes < max_flushes {
                        let _ = self.commit_move_batch_to_tracked();
                    }
                    let _ = self.ensure_cabinet(output_id, [x, y], [w, h], auth_count);
                    let slots = self.cabinets.iter().filter(|c| c.active_slot).count();
                    max_flushes = max_flushes_for_slots(slots);
                    push_budget = push_budget.min(push_budget_for_slots(slots));
                    bfs_budget = bfs_budget.min(bfs_budget_for_slots(slots));
                }
                WorldEvent::WindowOpened {
                    window_id, rect, ..
                } => {
                    if flushes >= max_flushes {
                        continue;
                    }
                    let _ = self.commit_move_batch_to_tracked();
                    let mut found = false;
                    for tw in &mut self.tracked_windows[..self.tracked_count] {
                        if tw.id == window_id {
                            tw.rect = rect;
                            found = true;
                            break;
                        }
                    }
                    if !found && self.tracked_count < MAX_SANDBOX_WINDOWS {
                        self.tracked_windows[self.tracked_count] = AnonymizedWindowRect {
                            id: window_id,
                            rect,
                            focused: false,
                        };
                        self.tracked_count += 1;
                    }
                }
                WorldEvent::WindowClosed { window_id, .. } => {
                    if flushes >= max_flushes {
                        continue;
                    }
                    let _ = self.commit_move_batch_to_tracked();
                    for idx in 0..self.tracked_count {
                        if self.tracked_windows[idx].id == window_id {
                            self.tracked_count -= 1;
                            self.tracked_windows[idx] = self.tracked_windows[self.tracked_count];
                            break;
                        }
                    }
                }
                WorldEvent::PointerButton {
                    button,
                    pressed: true,
                    pos,
                    ..
                } if button == PRIMARY_BUTTON => {
                    if click_count < pending_clicks.len() {
                        pending_clicks[click_count] = pos;
                        click_count += 1;
                    }
                }
                WorldEvent::OverflowResync { .. } => {
                    self.move_batch.count = 0;
                }
                _ => {}
            }
        }
        // Apply the final authoritative window snapshot once (avoiding a duplicate
        // flush right before overwriting `tracked_windows` with `auth_windows`).
        self.move_batch.count = 0;
        self.tracked_windows[..auth_count].copy_from_slice(&self.auth_windows[..auth_count]);
        self.tracked_count = auth_count;
        wall_changed |= self.apply_tracked_walls(&mut push_budget, &mut bfs_budget);

        let active_slots = self.cabinets.iter().filter(|c| c.active_slot).count();
        let active_cabinet_count = self
            .cabinets
            .iter()
            .filter(|c| c.active_slot && c.bed.active)
            .count();
        let max_ticks = if wall_changed && active_cabinet_count >= 2 {
            1
        } else {
            match active_cabinet_count {
                0..=1 => 4,
                2 => 3,
                _ => 2,
            }
        };

        for i in 0..MAX_CABINETS {
            if self.cabinets[i].active_slot {
                self.cabinets[i].bed.enqueue_dt(effective_dt);
            }
        }

        let mut grain_budget = if wall_changed {
            match active_slots {
                0..=1 => STEP_GRAIN_BUDGET_SINGLE_WALL_CHANGED,
                2..=4 => STEP_GRAIN_BUDGET_MED_WALL_CHANGED,
                _ => STEP_GRAIN_BUDGET_MANY_WALL_CHANGED,
            }
        } else {
            STEP_GRAIN_BUDGET_NORMAL
        };
        let mut ticks_done_total = 0usize;
        let mut per_cab_ticks = [0u32; MAX_CABINETS];
        let start = self.cabinet_cursor % MAX_CABINETS;
        let mut next_cursor = start;
        let mut starved_recorded = false;

        for round in 0..max_ticks {
            let mut ran_in_round = false;
            for offset in 0..MAX_CABINETS {
                let i = (start + offset) % MAX_CABINETS;
                if !self.cabinets[i].active_slot || per_cab_ticks[i] >= max_ticks {
                    continue;
                }
                if !self.cabinets[i].bed.has_pending_tick() {
                    continue;
                }
                let need = self.cabinets[i].bed.awake_count().max(16);
                if ticks_done_total > 0 && need > grain_budget {
                    if round == 0 && !starved_recorded {
                        next_cursor = i;
                        starved_recorded = true;
                    }
                    continue;
                }
                let processed = self.cabinets[i].bed.tick_once();
                per_cab_ticks[i] += 1;
                ticks_done_total += 1;
                ran_in_round = true;
                grain_budget = grain_budget.saturating_sub(processed.max(16));
                if round == 0 && !starved_recorded {
                    next_cursor = (i + 1) % MAX_CABINETS;
                }
            }
            if !ran_in_round || grain_budget == 0 {
                break;
            }
        }
        self.cabinet_cursor = next_cursor;

        if !a11y.reduce_motion {
            for pos in &pending_clicks[..click_count] {
                if Self::point_covered_by_window(*pos, &self.auth_windows[..auth_count]) {
                    continue;
                }
                for i in 0..MAX_CABINETS {
                    if self.cabinets[i].hopper_contains_session_point(*pos) {
                        self.cabinets[i].bed.click_hopper();
                        break;
                    }
                }
            }
        }

        let any_slot = self.cabinets.iter().any(|c| c.active_slot);
        let any_active = self.cabinets.iter().any(|c| c.active_slot && c.bed.active);

        if any_slot {
            self.probed_empty = true;
            if any_active {
                set_next_wake_ms(0);
            } else {
                set_idle();
            }
        } else if !self.probed_empty {
            self.probed_empty = true;
            set_next_wake_ms(0);
        } else {
            set_idle();
        }
    }

    fn render(&mut self, output_id: u32, paths: &mut PaintPaths) {
        let a11y = accessibility();
        if a11y.reduce_motion || a11y.high_contrast || a11y.screen_effects_off {
            return;
        }
        let size = viewport_size();
        let origin = viewport_origin();
        let count = self.snapshot_open_windows();
        let Some(slot) = self.ensure_cabinet(output_id, origin, size, count) else {
            return;
        };
        paint::draw_cabinet(&self.cabinets[slot].bed, &mut self.paint_scratch, paths);
    }
}

static WORLD: WorldCell<HourglassWorld> = WorldCell::new(HourglassWorld::new());
static PAINT_PATHS: WorldCell<PaintPaths> = WorldCell::new(PaintPaths::new());

fn step() {
    WORLD.with(HourglassWorld::step);
}

fn render(output_id: u32) {
    WORLD.with(|world| {
        PAINT_PATHS.with(|paths| world.render(output_id, paths));
    });
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
