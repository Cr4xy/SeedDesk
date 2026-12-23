//! Compiled `#![no_std]` WebAssembly world module for the Sailcloth theme.
//!
//! A window is a sheet of sailcloth. The person who drags it pulls it along by
//! the place they hold ([`seeddesk_theme_kit::hand`]); the rest trails behind, folds, and swings
//! until it hangs still again, also once it was let go of. There is one sheet:
//! only one window is in the hand at a time.
//!
//! It draws nothing. It sleeps whenever the sheet lies flat, which it does at
//! once under Reduce motion, High contrast and with screen effects off.

#![no_std]

use seeddesk_theme_kit::cloth::{Cloth, Weave};
use seeddesk_theme_kit::hand::{Carried, Hand, Rect};
use seeddesk_theme_kit::lattice_curves::bend;
use seeddesk_theme_sdk::{
    accessibility, dt_ms, set_idle, set_next_wake_ms, LatticeAnswer, LatticeSlot,
    WindowLatticeMode, WindowLatticeRequest, WorldCell,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Canvas: stiff along the threads that run down, softer across.
const CANVAS: Weave = Weave {
    down: 0.86,
    across: 0.54,
    shear: 0.42,
    bending: 0.32,
    damping: 0.29,
    reach: 112.0,
    shade: 0.2,
};

/// After a gap this long, such as a locked screen, any swing would be over.
const OVER_AFTER_MS: f32 = 2_000.0;

/// The most control points a bend is worked out for: the sheet's own masses. The
/// host asks for no more, and a finer grid could take more fuel than a bend has.
const MASSES: u32 = 81;

struct Sheet {
    window: u64,
    place: Rect,
    cloth: Cloth,
    /// Whether it lies otherwise than flat.
    swings: bool,
}

impl Sheet {
    fn carry(&mut self, carried: Carried) {
        let Carried { from, to, .. } = carried;
        let goes_on = self.swings && self.window == carried.window;
        if !goes_on {
            self.cloth = Cloth::new([to[2], to[3]]);
            self.window = carried.window;
        }
        if carried.taken || !goes_on {
            self.cloth.hold(carried.grip);
        }
        let moved = [to[0] - from[0], to[1] - from[1]];
        if moved != [0.0; 2] {
            self.cloth.pull(moved, CANVAS);
            self.swings = true;
        }
        if carried.let_go {
            self.cloth.let_go();
        }
        self.place = to;
    }
}

struct World {
    hand: Hand,
    sheet: Sheet,
}

impl World {
    /// Answers whether the sheet still swings.
    fn step(&mut self) -> bool {
        let Self { hand, sheet } = self;
        let elapsed = dt_ms();
        sheet.swings &= elapsed < OVER_AFTER_MS;
        if sheet.swings {
            sheet.cloth.step(CANVAS, elapsed);
        }
        match hand.follow() {
            Some(carried) => sheet.carry(carried),
            None => {
                sheet.cloth.let_go();
                // Closed, resized or moved by other means since.
                sheet.swings &= hand.now().find(sheet.window) == Some(sheet.place);
            }
        }
        sheet.swings &= !lies_flat() && !sheet.cloth.settle();
        sheet.swings
    }
}

fn lies_flat() -> bool {
    let shown = accessibility();
    shown.reduce_motion || shown.high_contrast || shown.screen_effects_off
}

static WORLD: WorldCell<World> = WorldCell::new(World {
    hand: Hand::new(),
    sheet: Sheet {
        window: 0,
        place: [0.0; 4],
        cloth: Cloth::new([1.0, 1.0]),
        swings: false,
    },
});
static LATTICE: LatticeSlot = LatticeSlot::new();

fn step() {
    if WORLD.with(World::step) == Some(true) {
        set_next_wake_ms(0);
    } else {
        set_idle();
    }
}

fn render(_output_id: u32) {}

fn bend_window(request: &WindowLatticeRequest) -> LatticeAnswer {
    let answer = WORLD.with(|World { sheet, .. }| {
        if request.mode != WindowLatticeMode::Drag
            || request.window_id() != sheet.window
            || request.cols * request.rows > MASSES
            || !sheet.swings
            || lies_flat()
        {
            return LatticeAnswer::FLAT;
        }
        LATTICE.answer(request, |lattice| {
            lattice.set_smooth(false);
            bend(lattice, sheet.cloth.warp(CANVAS));
        })
    });
    answer.unwrap_or(LatticeAnswer::FLAT)
}

seeddesk_theme_sdk::export_world!(step: step, render: render, bend: bend_window);
