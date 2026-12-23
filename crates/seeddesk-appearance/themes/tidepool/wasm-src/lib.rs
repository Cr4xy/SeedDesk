//! Compiled `#![no_std]` WebAssembly world module for the Tidepool theme.
//!
//! The desktop is a basin of dark coastal water. Windows stand in it as dry
//! walls: opening, moving or closing one pushes the water beside every edge
//! that moved, and the ripples run out across the display, reflect from the
//! other windows and the display's edges, and die away within seconds. Then
//! the water lies calm and nothing runs until a window moves again.
//!
//! The water is the bundle's two materials, found by their place in the
//! bundle, never by the theme's name: material 0 steps a float simulation the
//! renderer keeps for each display, material 1 shows it with smooth surface
//! normals, small crossing wavelets and a glint of sky. This module only
//! tells each display's frame which steps to take ([`basin`]) and hands the
//! materials the windows in data texture slot 0: one row per display, the
//! windows as shares of it.
//!
//! Each display keeps one of [`MAX_SLOTS`] slots for as long as it exists,
//! even while nothing on it changes; a display that stops being drawn while
//! its water moves only stops asking for frames. A new display takes a free
//! slot; once all are held, the slot of a display undrawn for a while in the
//! same place (the same screen plugged in again) or overlapping it; with
//! none, it shows calm water.

#![no_std]

mod basin;

use core::num::NonZeroU64;

use basin::{Slot, MAX_WALLS};
use seeddesk_theme_sdk::{
    accessibility, emit_material_pass, material_id, scale_factor, set_idle, set_next_wake_ms,
    time_ms, viewport_origin, viewport_size, windows, write_data_texture, AnonymizedWindowRect,
    DecorationLayer, Rect, WorldCell, MAX_SANDBOX_WINDOWS,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Displays that get water of their own; any beyond them show calm water,
/// never taking another display's.
const MAX_SLOTS: usize = 8;
/// How far a display's bounds may wander, in logical pixels, and still be the
/// same display: a fractional scale rounds them differently frame to frame.
const BOUNDS_TOLERANCE_PX: f32 = 2.0;
/// The bundle's simulation, as its step material declares it.
const SIMULATION: NonZeroU64 = NonZeroU64::new(1).unwrap();
const STEP_MATERIAL: usize = 0;
const DISPLAY_MATERIAL: usize = 1;
const TEXTURE_SLOT: u32 = 0;
const TEXELS: usize = MAX_WALLS * MAX_SLOTS;
const NO_WINDOW: AnonymizedWindowRect = AnonymizedWindowRect {
    id: 0,
    rect: [0.0; 4],
    focused: false,
};

/// Everything the world keeps. Every field starts at zero, so the module
/// carries no initial data for it.
struct Tidepool {
    slots: [Slot; MAX_SLOTS],
    windows: [AnonymizedWindowRect; MAX_SANDBOX_WINDOWS],
    window_count: usize,
    /// Data texture slot 0: row `slot` holds that display's windows.
    walls: [[f32; 4]; TEXELS],
    walls_dirty: bool,
    steps: u64,
    last_step_ms: Option<f64>,
    /// The newest step number any display's basin was given.
    numbers: u32,
    /// Whether the last step asked for the next frame.
    awake: bool,
    /// The theme was hidden: every display starts over calm once it is shown.
    restart_all: bool,
}

fn same_bounds(slot: &Slot, origin: [f32; 2], size: [f32; 2], scale: f32) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() <= BOUNDS_TOLERANCE_PX;
    near(slot.origin[0], origin[0])
        && near(slot.origin[1], origin[1])
        && near(slot.size[0], size[0])
        && near(slot.size[1], size[1])
        && (slot.scale - scale).abs() < 0.01
}

impl Tidepool {
    const fn new() -> Self {
        Self {
            slots: [Slot::EMPTY; MAX_SLOTS],
            windows: [NO_WINDOW; MAX_SANDBOX_WINDOWS],
            window_count: 0,
            walls: [[0.0; 4]; TEXELS],
            walls_dirty: false,
            steps: 0,
            last_step_ms: None,
            numbers: 0,
            awake: false,
            restart_all: false,
        }
    }

    fn snapshot_windows(&mut self) {
        self.window_count = 0;
        for window in windows().take(MAX_SANDBOX_WINDOWS) {
            self.windows[self.window_count] = window;
            self.window_count += 1;
        }
    }

    fn write_row(&mut self, index: usize) {
        for wall in 0..MAX_WALLS {
            self.walls[index * MAX_WALLS + wall] = if self.slots[index].used {
                self.slots[index].wall(wall)
            } else {
                [0.0; 4]
            };
        }
        self.walls_dirty = true;
    }

    fn sync_walls(&mut self, index: usize) {
        let windows = &self.windows[..self.window_count];
        if self.slots[index].set_walls(windows) {
            self.write_row(index);
        }
    }

    /// Takes the windows anew for a slot whose display just changed: its row
    /// is written whatever it held, so no window of a display before lingers.
    fn reset_walls(&mut self, index: usize) {
        let windows = &self.windows[..self.window_count];
        self.slots[index].set_walls(windows);
        self.write_row(index);
    }

    fn flush_walls(&mut self) {
        let written = MAX_WALLS as u32;
        let rows = MAX_SLOTS as u32;
        if self.walls_dirty
            && write_data_texture(TEXTURE_SLOT, written, rows, self.walls.as_flattened()).is_ok()
        {
            self.walls_dirty = false;
        }
    }

    /// Starts every display over calm once the theme is shown again.
    fn flush_restart(&mut self) {
        if self.restart_all {
            self.restart_all = false;
            for slot in self.slots.iter_mut().filter(|slot| slot.used) {
                slot.restart();
            }
        }
    }

    /// The slot drawing `output_id`. A display without one takes a free slot;
    /// once all are held, that of a display undrawn for a while at the same
    /// bounds (the same screen plugged in again), else of one it overlaps;
    /// never that of a display drawn lately or lying elsewhere. None else.
    fn slot_for(
        &mut self,
        output_id: u32,
        origin: [f32; 2],
        size: [f32; 2],
        scale: f32,
        now_ms: f64,
    ) -> Option<usize> {
        let (steps, held) = (self.steps, &self.slots);
        let own = held
            .iter()
            .position(|slot| slot.used && slot.output_id == output_id);
        let index = match own {
            Some(index) => {
                let slot = &mut self.slots[index];
                let back = slot.drawn(steps, now_ms);
                if !same_bounds(slot, origin, size, scale) {
                    slot.resize(origin, size, scale);
                    self.reset_walls(index);
                } else if back {
                    // Back after it went unseen while it moved: it starts over calm.
                    slot.restart();
                }
                index
            }
            None => {
                let undrawn = |slot: &Slot| slot.is_undrawn(steps, now_ms);
                let index = held
                    .iter()
                    .position(|slot| !slot.used)
                    .or_else(|| {
                        held.iter().position(|slot| {
                            undrawn(slot) && same_bounds(slot, origin, size, scale)
                        })
                    })
                    .or_else(|| {
                        held.iter()
                            .position(|slot| undrawn(slot) && slot.overlaps(origin, size))
                    })?;
                self.slots[index].open(output_id, origin, size, scale);
                self.reset_walls(index);
                self.slots[index].drawn(steps, now_ms);
                index
            }
        };
        Some(index)
    }

    fn step(&mut self) {
        self.steps += 1;
        let now = time_ms();
        let a11y = accessibility();
        if let Some(last) = self.last_step_ms {
            if self.awake && now - last > basin::RESUME_GAP_MS {
                self.restart_all = true;
            }
        }
        self.last_step_ms = Some(now);
        // Reduce motion holds each display still as it is drawn; hidden
        // water starts over once it is shown.
        let hidden = a11y.high_contrast || a11y.screen_effects_off;
        self.snapshot_windows();
        for index in 0..MAX_SLOTS {
            if self.slots[index].used {
                self.sync_walls(index);
            }
        }
        self.flush_walls();
        if hidden {
            self.restart_all = true;
        } else {
            self.flush_restart();
        }
        let steps = self.steps;
        for slot in &mut self.slots {
            slot.note_demand(steps, now);
        }
        self.awake = !(hidden || a11y.reduce_motion)
            && self.slots.iter().any(|slot| slot.wants_frames(steps, now));
        if self.awake {
            set_next_wake_ms(0);
        } else {
            set_idle();
        }
    }

    fn render(&mut self, output_id: u32) {
        let a11y = accessibility();
        if a11y.high_contrast || a11y.screen_effects_off {
            self.restart_all = true;
            return;
        }
        self.flush_restart();
        let Some(display) = material_id(DISPLAY_MATERIAL) else {
            return;
        };
        let size = viewport_size();
        if !(size[0] >= 1.0 && size[1] >= 1.0) {
            return;
        }
        let whole = Rect::new(0.0, 0.0, size[0], size[1]);
        let now = time_ms();
        let slot = self.slot_for(output_id, viewport_origin(), size, scale_factor(), now);
        let (mut fraction, mut calm) = (0.0, true);
        if let (Some(index), Some(step)) = (slot, material_id(STEP_MATERIAL)) {
            if a11y.reduce_motion {
                self.slots[index].hold_still();
            } else {
                let plan = self.slots[index].plan(index, now, &mut self.numbers);
                for uniforms in plan.steps() {
                    emit_material_pass(
                        DecorationLayer::Background,
                        step,
                        whole,
                        *uniforms,
                        Some(SIMULATION),
                    );
                }
                fraction = plan.fraction;
                calm = plan.calm;
            }
        }
        self.flush_walls();
        emit_material_pass(
            DecorationLayer::Background,
            display,
            whole,
            [fraction, f32::from(u8::from(calm)), 0.0, 0.0],
            None,
        );
    }
}

static WORLD: WorldCell<Tidepool> = WorldCell::new(Tidepool::new());

fn step() {
    WORLD.with(Tidepool::step);
}

fn render(output_id: u32) {
    WORLD.with(|world| world.render(output_id));
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
