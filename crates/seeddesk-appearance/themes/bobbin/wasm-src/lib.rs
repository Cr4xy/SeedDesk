//! Compiled `#![no_std]` WebAssembly world module for the Bobbin theme.
//!
//! A loom stands at the foot of every display. Each window there holds a
//! bobbin, and dragging one past another crosses their two ribbons: over when
//! it passes above the other, under when it passes below. Taking the same way
//! back undoes the crossing, so the cloth shows the braid the windows have
//! woven ([`word`]), eases to every new one ([`loom`]) and is drawn as
//! strokes along the ribbons ([`paint`]).
//!
//! It draws on `Background` only, sleeps as soon as nothing moves, and shows
//! nothing under Reduce motion, High contrast or with screen effects off.

#![no_std]

mod loom;
mod paint;
mod word;

use loom::Loom;
use seeddesk_theme_sdk::{
    accessibility, dt_ms, events, set_idle, set_next_wake_ms, viewport_origin, viewport_size,
    windows, WorldCell, WorldEvent, MAX_SANDBOX_WINDOWS,
};
use word::{Extent, Row, STRANDS};

seeddesk_theme_sdk::trap_on_panic!();

/// How many displays have a loom, and how many are kept in mind.
const LOOMS: usize = 4;
const DISPLAYS: usize = 8;
/// A smaller display has no room for one.
const LEAST_DISPLAY: [f32; 2] = [640.0, 360.0];
/// How far a picture's edges may lie from what was told of its display. At a
/// fractional scale the one is exact and the other in whole logical pixels.
const BOUNDS_TOLERANCE_PX: f32 = 2.0;

fn bounds_match(a: Extent, b: Extent) -> bool {
    (a[0] - b[0]).abs() <= BOUNDS_TOLERANCE_PX
        && (a[1] - b[1]).abs() <= BOUNDS_TOLERANCE_PX
        && (a[2] - b[2]).abs() <= BOUNDS_TOLERANCE_PX
        && (a[3] - b[3]).abs() <= BOUNDS_TOLERANCE_PX
}

#[derive(Clone, Copy)]
struct Display {
    id: u32,
    bounds: Extent,
}

/// The windows that moved at one moment. The host tells of each on its own,
/// yet taken one after another they would cross where they never did.
struct Moves {
    at_ms: f64,
    rows: [Row; LOOMS * STRANDS],
    count: usize,
}

impl Moves {
    const NONE: Self = Self {
        at_ms: 0.0,
        rows: [Row {
            id: 0,
            extent: [0.0; 4],
        }; LOOMS * STRANDS],
        count: 0,
    };

    fn add(&mut self, row: Row) {
        let told = &mut self.rows[..self.count];
        if let Some(before) = told.iter_mut().find(|before| before.id == row.id) {
            *before = row;
        } else if let Some(free) = self.rows.get_mut(self.count) {
            *free = row;
            self.count += 1;
        }
    }
}

struct World {
    /// The displays the host told of, the newest last. It never says that one
    /// is gone, so whatever takes a display's place replaces it.
    displays: [Option<Display>; DISPLAYS],
    looms: [Loom; LOOMS],
}

fn overlap(a: Extent, b: Extent) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

impl World {
    const fn new() -> Self {
        Self {
            displays: [None; DISPLAYS],
            looms: [Loom::NOWHERE; LOOMS],
        }
    }

    fn arrange(&mut self, id: u32, bounds: Extent) {
        // Displays showing the same picture share its loom.
        let stays =
            |old: &Display| old.id != id && (old.bounds == bounds || !overlap(old.bounds, bounds));
        let mut kept = [None; DISPLAYS];
        let mut count = 0;
        for old in self.displays.iter().flatten().filter(|old| stays(old)) {
            kept[count] = Some(*old);
            count += 1;
        }
        if count == DISPLAYS {
            kept.copy_within(1.., 0);
            count -= 1;
        }
        kept[count] = Some(Display { id, bounds });
        self.displays = kept;

        for loom in &mut self.looms {
            let stands = |display: &Display| Some(display.bounds) == loom.display;
            if !kept.iter().flatten().any(stands) {
                *loom = Loom::NOWHERE;
            }
        }
        for Display { bounds, .. } in kept.iter().flatten() {
            let fits = bounds[2] >= LEAST_DISPLAY[0] && bounds[3] >= LEAST_DISPLAY[1];
            if !fits || self.looms.iter().any(|loom| loom.display == Some(*bounds)) {
                continue;
            }
            if let Some(free) = self.looms.iter_mut().find(|loom| loom.display.is_none()) {
                *free = Loom::on(*bounds);
            }
        }
    }

    fn weave(&mut self, moves: &mut Moves) {
        if moves.count > 0 {
            for loom in &mut self.looms {
                loom.moved(&moves.rows[..moves.count]);
            }
            moves.count = 0;
        }
    }

    fn hear(&mut self, event: WorldEvent, moves: &mut Moves) {
        match event {
            WorldEvent::WindowMoved {
                window_id,
                rect,
                timestamp_ms,
                ..
            } => {
                if timestamp_ms != moves.at_ms {
                    self.weave(moves);
                    moves.at_ms = timestamp_ms;
                }
                if self.looms.iter().any(|loom| loom.holds(window_id)) {
                    moves.add(Row {
                        id: window_id,
                        extent: rect,
                    });
                }
                return;
            }
            WorldEvent::PointerMoved { .. }
            | WorldEvent::PointerButton { .. }
            | WorldEvent::ControlStateChanged { .. } => return,
            _ => self.weave(moves),
        }
        match event {
            WorldEvent::DisplayLayoutChanged {
                output_id, bounds, ..
            } => self.arrange(output_id, bounds),
            // A window that closed and opened again is not where it was left.
            WorldEvent::WindowOpened { window_id, .. }
            | WorldEvent::WindowClosed { window_id, .. } => {
                for loom in &mut self.looms {
                    loom.replaced(window_id);
                }
            }
            WorldEvent::OverflowResync { .. } => {
                for loom in &mut self.looms {
                    loom.lose_thread();
                }
            }
            _ => {}
        }
    }
}

static WORLD: WorldCell<World> = WorldCell::new(World::new());

fn step() {
    let settled = WORLD.with(|world| {
        let mut moves = Moves::NONE;
        for event in events() {
            world.hear(event, &mut moves);
        }
        world.weave(&mut moves);
        let mut open = [Row::default(); MAX_SANDBOX_WINDOWS];
        let mut count = 0;
        for (slot, window) in open.iter_mut().zip(windows()) {
            *slot = Row {
                id: window.id,
                extent: window.rect,
            };
            count += 1;
        }
        let elapsed = dt_ms();
        let mut settled = true;
        for loom in &mut world.looms {
            loom.observe(&open[..count]);
            loom.ease(elapsed);
            settled &= loom.settled;
        }
        settled
    });
    // Under Reduce motion the host sleeps by itself and keeps this answer, so
    // that a cloth still on its way goes on once motion is back.
    if settled == Some(false) && !accessibility().screen_effects_off {
        set_next_wake_ms(0);
    } else {
        set_idle();
    }
}

fn render(_output_id: u32) {
    let shown = accessibility();
    if shown.reduce_motion || shown.high_contrast || shown.screen_effects_off {
        return;
    }
    let [x, y] = viewport_origin();
    let [width, height] = viewport_size();
    let here = [x, y, width, height];
    WORLD.with(|world| {
        if let Some(loom) = world.looms.iter().find(|loom| {
            loom.display
                .is_some_and(|display| bounds_match(display, here))
        }) {
            paint::draw(loom, [x, y], [width, height]);
        }
    });
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
