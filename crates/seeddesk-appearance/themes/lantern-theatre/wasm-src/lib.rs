//! Compiled `#![no_std]` WebAssembly world module for the Lantern Theatre theme.
//!
//! Renders a backlit cut-paper shadow-puppet stage behind windows on
//! `DecorationLayer::Background`: a sunset-lake backcloth, hanging paper
//! lanterns, foreground sedge wings, and an articulated multi-joint heron that
//! walks and reaches smoothly toward the pointer on each display.
//!
//! When the pointer is withheld (over OSK, dialogs, cards, or private fields),
//! the heron glides smoothly back to its neutral resting pose gazing across the
//! lake rather than snapping to `[0, 0]`, and settles cleanly to `set_idle()`
//! once at rest (zero idle wakeups).

#![no_std]

mod paint;
mod rig;

use seeddesk_theme_kit::math::{exp, lerp, lerp2};
use seeddesk_theme_sdk::{
    accessibility, dt_ms, events, pointer_pos, set_idle, set_next_wake_ms, viewport_origin,
    viewport_size, WorldCell, WorldEvent,
};

use crate::paint::{stage_scale, PathScratch};
use crate::rig::{Rig, NEUTRAL_TARGET, V};

seeddesk_theme_sdk::trap_on_panic!();

/// Maximum concurrent displays tracked independently by the theatre.
const MAX_OUTPUTS: usize = 8;
/// Minimum viewport size worth staging the paper theatre.
const MIN_VIEWPORT_W: f32 = 240.0;
const MIN_VIEWPORT_H: f32 = 180.0;
/// Viewport bounds tolerance (+/-2 logical px) so fractional display scales
/// (e.g. 2560 @ 150% -> 1706.67 vs 1707.0) keep their stage without resetting or drifting.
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
/// Smoothing time constant (ms) for pointer tracking and withhold/restore glides.
const POINTER_SMOOTH_TAU_MS: f32 = 140.0;
const POINTER_POS_EPS: f32 = 0.05;
const POINTER_WEIGHT_EPS: f32 = 0.001;
const MAX_STEP_MS: f32 = 60_000.0;

struct PointerTracker {
    initialized: bool,
    explicit_origin: bool,
    active_now: bool,
    raw_ptr: [f32; 2],
    smooth_ptr: [f32; 2],
    weight: f32,
}

impl PointerTracker {
    const fn new() -> Self {
        Self {
            initialized: false,
            explicit_origin: false,
            active_now: false,
            raw_ptr: [0.0; 2],
            smooth_ptr: [0.0; 2],
            weight: 0.0,
        }
    }

    /// Updates pointer smoothing and withhold weight. Returns `true` while still gliding
    /// toward its target position or weight. Never snaps on `dt <= 0.0`.
    fn step(&mut self, dt_ms: f32, saw_move: bool, raw_in: [f32; 2]) -> bool {
        let valid_raw = raw_in[0].is_finite() && raw_in[1].is_finite();
        let raw = if valid_raw { raw_in } else { [0.0, 0.0] };
        let saw_move = saw_move && valid_raw;

        let non_zero = raw[0] != 0.0 || raw[1] != 0.0;
        if saw_move {
            self.explicit_origin = !non_zero;
        } else if non_zero {
            self.explicit_origin = false;
        }
        let active_now = saw_move || non_zero || self.explicit_origin;
        self.active_now = active_now;
        self.raw_ptr = raw;
        let target_weight = if active_now { 1.0 } else { 0.0 };

        if !self.initialized {
            self.initialized = true;
            self.smooth_ptr = raw;
            self.weight = target_weight;
            return false;
        }

        if active_now && self.weight < 0.01 {
            // Re-entering after a full withhold aims smoothly from neutral toward the new cursor.
            self.smooth_ptr = raw;
        }

        if dt_ms <= 0.0 {
            let weight_pending = (self.weight - target_weight).abs() > POINTER_WEIGHT_EPS;
            let pos_pending = active_now
                && ((self.smooth_ptr[0] - raw[0]).abs() > POINTER_POS_EPS
                    || (self.smooth_ptr[1] - raw[1]).abs() > POINTER_POS_EPS);
            return weight_pending || pos_pending;
        }

        let alpha = 1.0 - exp(-dt_ms / POINTER_SMOOTH_TAU_MS);
        let mut gliding = false;
        if active_now {
            self.smooth_ptr = lerp2(self.smooth_ptr, raw, alpha);
            if (self.smooth_ptr[0] - raw[0]).abs() <= POINTER_POS_EPS
                && (self.smooth_ptr[1] - raw[1]).abs() <= POINTER_POS_EPS
            {
                self.smooth_ptr = raw;
            } else {
                gliding = true;
            }
        }
        self.weight = lerp(self.weight, target_weight, alpha);
        if (self.weight - target_weight).abs() <= POINTER_WEIGHT_EPS {
            self.weight = target_weight;
        } else {
            gliding = true;
        }
        gliding
    }
}

struct OutputStage {
    active: bool,
    output_id: u32,
    origin: [f32; 2],
    size: [f32; 2],
    rig: Rig,
}

impl OutputStage {
    const fn empty() -> Self {
        Self {
            active: false,
            output_id: 0,
            origin: [0.0; 2],
            size: [0.0; 2],
            rig: Rig::empty(),
        }
    }

    fn scale(&self) -> f32 {
        stage_scale(self.size[0], self.size[1]).max(0.05)
    }

    fn limit(&self) -> f32 {
        (self.size[0] * 0.5 / self.scale() - 285.0).max(0.0)
    }

    fn contains(&self, ptr: [f32; 2]) -> bool {
        ptr[0] >= self.origin[0]
            && ptr[0] <= self.origin[0] + self.size[0]
            && ptr[1] >= self.origin[1]
            && ptr[1] <= self.origin[1] + self.size[1]
    }

    fn to_stage_coords(&self, ptr: [f32; 2]) -> V {
        let inv_scale = 1.0 / self.scale();
        V(
            (ptr[0] - self.origin[0] - self.size[0] * 0.5) * inv_scale,
            (ptr[1] - self.origin[1] - self.size[1] * 0.78) * inv_scale,
        )
    }

    fn init(&mut self, output_id: u32, origin: [f32; 2], size: [f32; 2]) {
        self.output_id = output_id;
        self.origin = origin;
        self.size = size;
        self.rig = Rig::settled_neutral(self.limit());
        self.active = true;
    }

    fn update_layout(&mut self, origin: [f32; 2], size: [f32; 2]) {
        if bounds_match(self.origin, self.size, origin, size) {
            return;
        }
        self.origin = origin;
        self.size = size;
        self.rig.clamp_to_limit(self.limit());
    }
}

struct LanternTheatreWorld {
    stages: [OutputStage; MAX_OUTPUTS],
    next_evict: usize,
    pointer: PointerTracker,
    was_suppressed: bool,
    unrendered_move_pending: bool,
    path_scratch: PathScratch,
}

impl LanternTheatreWorld {
    const fn new() -> Self {
        Self {
            stages: [
                OutputStage::empty(),
                OutputStage::empty(),
                OutputStage::empty(),
                OutputStage::empty(),
                OutputStage::empty(),
                OutputStage::empty(),
                OutputStage::empty(),
                OutputStage::empty(),
            ],
            next_evict: 0,
            pointer: PointerTracker::new(),
            was_suppressed: false,
            unrendered_move_pending: false,
            path_scratch: PathScratch::new(),
        }
    }

    fn find_slot(&self, output_id: u32) -> Option<usize> {
        let mut idx = 0;
        while idx < MAX_OUTPUTS {
            if self.stages[idx].active && self.stages[idx].output_id == output_id {
                return Some(idx);
            }
            idx += 1;
        }
        None
    }

    fn alloc_slot(&mut self, output_id: u32) -> usize {
        if let Some(existing) = self.find_slot(output_id) {
            return existing;
        }
        let mut idx = 0;
        while idx < MAX_OUTPUTS {
            if !self.stages[idx].active {
                return idx;
            }
            idx += 1;
        }
        let victim = self.next_evict % MAX_OUTPUTS;
        self.next_evict = victim + 1;
        victim
    }

    fn ensure_stage(&mut self, output_id: u32, origin: [f32; 2], size: [f32; 2]) -> Option<usize> {
        if !origin[0].is_finite()
            || !origin[1].is_finite()
            || !size[0].is_finite()
            || !size[1].is_finite()
            || size[0] < MIN_VIEWPORT_W
            || size[1] < MIN_VIEWPORT_H
        {
            if let Some(slot) = self.find_slot(output_id) {
                self.stages[slot].active = false;
            }
            return None;
        }
        if let Some(slot) = self.find_slot(output_id) {
            self.stages[slot].update_layout(origin, size);
            return Some(slot);
        }
        let slot = self.alloc_slot(output_id);
        self.stages[slot].init(output_id, origin, size);
        Some(slot)
    }

    fn step(&mut self) {
        let mut saw_move = false;
        for event in events() {
            match event {
                WorldEvent::PointerMoved { .. } => {
                    saw_move = true;
                }
                WorldEvent::DisplayLayoutChanged {
                    output_id,
                    bounds: [x, y, w, h],
                    ..
                } => {
                    let _ = self.ensure_stage(output_id, [x, y], [w, h]);
                }
                _ => {}
            }
        }

        let a11y = accessibility();
        if a11y.screen_effects_off {
            // Burn zero idle wakeups while Screen Effects are off; the host wakes one step
            // when screen_effects_off clears so animation resumes cleanly.
            self.was_suppressed = true;
            let _ = self.pointer.step(0.0, saw_move, pointer_pos());
            set_idle();
            return;
        }

        let raw_dt = dt_ms();
        let safe_dt = if raw_dt.is_finite() && raw_dt > 0.0 {
            raw_dt.min(MAX_STEP_MS)
        } else {
            0.0
        };
        // Ignore elapsed wall-clock time while Reduce Motion is active and on the first step
        // after suppression clears so a paused pose never teleports across a long gap.
        let effective_dt = if self.was_suppressed || a11y.reduce_motion {
            0.0
        } else {
            safe_dt
        };
        self.was_suppressed = a11y.reduce_motion;

        let pointer_gliding = self.pointer.step(effective_dt, saw_move, pointer_pos());
        let smooth_ptr = self.pointer.smooth_ptr;
        let raw_ptr = self.pointer.raw_ptr;
        let active_now = self.pointer.active_now;
        let weight = self.pointer.weight;

        let mut any_stage_exists = false;
        let mut any_stage_active = false;
        for stage in &mut self.stages {
            if !stage.active {
                continue;
            }
            any_stage_exists = true;
            let aim_target = if weight > 0.0 && stage.contains(smooth_ptr) {
                V::lerp(NEUTRAL_TARGET, stage.to_stage_coords(smooth_ptr), weight)
            } else {
                NEUTRAL_TARGET
            };
            let stride_target_x = if active_now && stage.contains(raw_ptr) {
                stage.to_stage_coords(raw_ptr).0
            } else {
                NEUTRAL_TARGET.0
            };
            let limit = stage.limit();
            let _ = stage
                .rig
                .advance(effective_dt, aim_target, stride_target_x, limit);
            any_stage_active |= stage.rig.active();
        }

        if !any_stage_exists && saw_move {
            // A pointer move arrived before any output layout or first render; wake once so
            // the stage registered on the upcoming render begins tracking smoothly.
            self.unrendered_move_pending = true;
        } else {
            self.unrendered_move_pending = false;
        }

        // Settle cleanly to Idle once at rest; never call set_idle() solely for reduce_motion
        // while motion is pending so clearing Reduce Motion resumes immediately.
        if pointer_gliding || any_stage_active || self.unrendered_move_pending {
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
        let size = viewport_size();
        let origin = viewport_origin();
        let Some(slot) = self.ensure_stage(output_id, origin, size) else {
            return;
        };
        let pose = self.stages[slot].rig.pose();
        paint::draw_stage(pose, size[0], size[1], &mut self.path_scratch);
    }
}

static WORLD: WorldCell<LanternTheatreWorld> = WorldCell::new(LanternTheatreWorld::new());

fn step() {
    WORLD.with(LanternTheatreWorld::step);
}

fn render(output_id: u32) {
    WORLD.with(|world| world.render(output_id));
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
