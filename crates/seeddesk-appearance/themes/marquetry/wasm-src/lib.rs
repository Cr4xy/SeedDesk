//! Compiled `#![no_std]` WebAssembly world module for the Marquetry theme.
//!
//! Fits two-cell veneers and nacre studs on a square grid around the anonymous
//! open windows of each display ([`fit`]). The theme's `living_background`
//! material shades every device pixel of the cabinet from the board this
//! module hands it in a data texture, one row per display ([`paint`]): wood
//! grain and growth rings, sheen, bevelled brass edges, the compass and the
//! rivets, the studs' bezels and nacre, the veneer in flight turned about its
//! pin, and the threads of the rest of the repair.
//!
//! When windows open, move, or close, existing veneers remain seated while
//! augmenting-path repairs slide and pivot into place, settling cleanly to
//! `set_idle()` (zero idle wakeups) once static. Reduce motion keeps the
//! board as it stands; High contrast and screen effects off draw nothing.

#![no_std]

mod fit;
mod paint;

use seeddesk_theme_sdk::{
    accessibility, dt_ms, events, set_idle, set_next_wake_ms, viewport_origin, viewport_size,
    write_data_texture, WorldCell, WorldEvent,
};

use crate::fit::{Board, Grid, LIMIT};
use crate::paint::ROW_TEXELS;

seeddesk_theme_sdk::trap_on_panic!();

/// Maximum concurrent displays tracked independently by the world.
const MAX_OUTPUTS: usize = 8;
/// Minimum viewport size worth tiling with parquetry veneers.
const MIN_VIEWPORT_W: f32 = 160.0;
const MIN_VIEWPORT_H: f32 = 140.0;
/// Viewport bounds tolerance (+/-2 logical px) so fractional display scales
/// (e.g. 2560 @ 150% -> 1706.67 vs 1707.0) match their cabinet without resets.
const BOUNDS_TOLERANCE_PX: f32 = 2.0;
/// The data texture the material reads the boards from: row `i` is the board
/// of cabinet `i`.
const BOARD_SLOT: u32 = 0;
const BOARD_TEXELS: usize = ROW_TEXELS * MAX_OUTPUTS;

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

struct OutputCabinet {
    active: bool,
    output_id: u32,
    origin: [f32; 2],
    size: [f32; 2],
    board: Board,
}

impl OutputCabinet {
    const fn empty() -> Self {
        Self {
            active: false,
            output_id: 0,
            origin: [0.0; 2],
            size: [0.0; 2],
            board: Board::empty(),
        }
    }

    fn matches_layout(&self, output_id: u32, origin: [f32; 2], size: [f32; 2]) -> bool {
        self.active
            && self.output_id == output_id
            && bounds_match(self.origin, self.size, origin, size)
    }

    fn reset(
        &mut self,
        output_id: u32,
        origin: [f32; 2],
        size: [f32; 2],
        holes: &mut [bool; LIMIT],
    ) {
        self.output_id = output_id;
        self.origin = origin;
        self.size = size;
        if size[0] < MIN_VIEWPORT_W || size[1] < MIN_VIEWPORT_H {
            self.active = false;
            return;
        }
        let Some(grid) = Grid::new(size[0], size[1]) else {
            self.active = false;
            return;
        };
        grid.compute_holes(origin, holes);
        self.board.reset_settled(grid, holes);
        self.active = true;
    }
}

struct MarquetryWorld {
    cabinets: [OutputCabinet; MAX_OUTPUTS],
    next_evict: usize,
    was_suppressed: bool,
    holes_scratch: [bool; LIMIT],
    /// Every cabinet's board as the material reads it, and whether the host
    /// still has to be handed it.
    texels: [[f32; 4]; BOARD_TEXELS],
    texels_sent: bool,
    row_scratch: [[f32; 4]; ROW_TEXELS],
}

impl MarquetryWorld {
    const fn new() -> Self {
        Self {
            cabinets: [
                OutputCabinet::empty(),
                OutputCabinet::empty(),
                OutputCabinet::empty(),
                OutputCabinet::empty(),
                OutputCabinet::empty(),
                OutputCabinet::empty(),
                OutputCabinet::empty(),
                OutputCabinet::empty(),
            ],
            next_evict: 0,
            was_suppressed: false,
            holes_scratch: [false; LIMIT],
            texels: [[0.0; 4]; BOARD_TEXELS],
            texels_sent: false,
            row_scratch: [[0.0; 4]; ROW_TEXELS],
        }
    }

    fn find_slot(&self, output_id: u32) -> Option<usize> {
        for i in 0..MAX_OUTPUTS {
            if self.cabinets[i].active && self.cabinets[i].output_id == output_id {
                return Some(i);
            }
        }
        None
    }

    fn alloc_slot(&mut self, output_id: u32) -> usize {
        if let Some(existing) = self.find_slot(output_id) {
            return existing;
        }
        for i in 0..MAX_OUTPUTS {
            if !self.cabinets[i].active {
                return i;
            }
        }
        let victim = self.next_evict % MAX_OUTPUTS;
        self.next_evict = victim + 1;
        victim
    }

    fn ensure_cabinet(
        &mut self,
        output_id: u32,
        origin: [f32; 2],
        size: [f32; 2],
    ) -> Option<usize> {
        if size[0] < MIN_VIEWPORT_W || size[1] < MIN_VIEWPORT_H {
            if let Some(slot) = self.find_slot(output_id) {
                self.cabinets[slot].active = false;
            }
            return None;
        }
        if let Some(slot) = self.find_slot(output_id) {
            if self.cabinets[slot].matches_layout(output_id, origin, size) {
                return Some(slot);
            }
            self.cabinets[slot].reset(output_id, origin, size, &mut self.holes_scratch);
            return self.cabinets[slot].active.then_some(slot);
        }
        let slot = self.alloc_slot(output_id);
        self.cabinets[slot].reset(output_id, origin, size, &mut self.holes_scratch);
        self.cabinets[slot].active.then_some(slot)
    }

    fn apply_layout_events(&mut self) {
        for event in events() {
            if let WorldEvent::DisplayLayoutChanged {
                output_id,
                bounds: [x, y, w, h],
                ..
            } = event
            {
                let _ = self.ensure_cabinet(output_id, [x, y], [w, h]);
            }
        }
    }

    fn step(&mut self) {
        self.apply_layout_events();
        let a11y = accessibility();
        if a11y.screen_effects_off {
            // Burn zero idle wakeups while Screen Effects are off; the host wakes one step
            // when screen_effects_off clears so pending geometry changes resume cleanly.
            self.was_suppressed = true;
            set_idle();
            return;
        }
        // Ignore `dt_ms()` while Reduce Motion is active and on the first step after
        // a step that observed Screen Effects Off or Reduce Motion, so any wall-clock
        // gap while suppressed does not fast-forward a held repair.
        let effective_dt = if self.was_suppressed || a11y.reduce_motion {
            0.0
        } else {
            dt_ms()
        };
        self.was_suppressed = a11y.reduce_motion;

        let mut any_animating = false;
        for i in 0..MAX_OUTPUTS {
            if !self.cabinets[i].active {
                continue;
            }
            let grid = self.cabinets[i].board.grid;
            let origin = self.cabinets[i].origin;
            grid.compute_holes(origin, &mut self.holes_scratch);
            if self.cabinets[i]
                .board
                .advance(effective_dt, &self.holes_scratch)
            {
                any_animating = true;
            }
        }

        // Settle cleanly to Idle once static; never call set_idle() solely for reduce_motion
        // while a repair is pending so clearing Reduce Motion resumes it automatically.
        if any_animating {
            set_next_wake_ms(0);
        } else {
            set_idle();
        }
    }

    fn render(&mut self, output_id: u32) {
        let a11y = accessibility();
        if a11y.high_contrast || a11y.screen_effects_off {
            return;
        }
        let size = viewport_size();
        let origin = viewport_origin();
        let Some(slot) = self.ensure_cabinet(output_id, origin, size) else {
            return;
        };
        let board = &self.cabinets[slot].board;
        // Reduce motion shows the board as it stands, nothing in flight.
        let in_flight = if a11y.reduce_motion {
            None
        } else {
            board.current()
        };
        let flight = if in_flight.is_some() {
            paint::eased(board.fraction)
        } else {
            0.0
        };
        paint::encode(board, in_flight, &mut self.row_scratch);
        let stored = &mut self.texels[slot * ROW_TEXELS..(slot + 1) * ROW_TEXELS];
        if *stored != self.row_scratch[..] {
            stored.copy_from_slice(&self.row_scratch);
            self.texels_sent = false;
        }
        if !self.texels_sent {
            self.texels_sent = write_data_texture(
                BOARD_SLOT,
                ROW_TEXELS as u32,
                MAX_OUTPUTS as u32,
                self.texels.as_flattened(),
            )
            .is_ok();
        }
        paint::draw(slot, flight, size);
    }
}

static WORLD: WorldCell<MarquetryWorld> = WorldCell::new(MarquetryWorld::new());

fn step() {
    WORLD.with(MarquetryWorld::step);
}

fn render(output_id: u32) {
    WORLD.with(|world| world.render(output_id));
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
