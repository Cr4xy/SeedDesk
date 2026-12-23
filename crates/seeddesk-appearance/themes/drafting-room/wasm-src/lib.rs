//! Drafting Room's world: a blueprint sheet behind the windows on which the
//! clear distances between them are dimensioned like a floor plan.
//!
//! Every output draws its own sheet and measures only what lies on it, in its
//! own device pixels, so a reading is what a ruler held to that screen would
//! count. The picture follows from the windows alone: nothing here moves by
//! itself, and the world sleeps between one change and the next.

#![no_std]

mod ink;
mod layout;

use layout::{Bounds, List, Plan, MAX_WINDOWS};
use seeddesk_theme_kit::math::floor;
use seeddesk_theme_sdk::{
    accessibility, scale_factor, set_idle, viewport_origin, viewport_size, windows, WorldCell,
};

seeddesk_theme_sdk::trap_on_panic!();

/// Between the sheet and the output's edges, in logical pixels.
const SHEET_MARGIN: i32 = 16;
/// Kept free below the sheet besides, as high as this theme's bar.
const BAR_HEIGHT: i32 = 34;
/// Coordinates are held to this many device pixels, so that no sum overflows.
const FARTHEST: f32 = 1_000_000.0;

/// One output's device pixels, counted from its own top left corner.
#[derive(Clone, Copy)]
struct Grid {
    origin: [f32; 2],
    scale: f32,
}

impl Grid {
    /// The device pixels nearest to `logical` ones, for sizes.
    fn px(self, logical: i32) -> i32 {
        self.near(logical as f32)
    }

    fn near(self, logical: f32) -> i32 {
        floor((logical * self.scale).clamp(-FARTHEST, FARTHEST) + 0.5) as i32
    }

    /// The thinnest line that still counts as one logical pixel.
    fn unit(self) -> i32 {
        self.px(1).max(1)
    }

    /// Back to the logical pixels everything is drawn in.
    fn logical(self, device: i32) -> f32 {
        device as f32 / self.scale
    }

    /// A rectangle of the session as this output shows it.
    fn bounds(self, [x, y, width, height]: [f32; 4]) -> Bounds {
        let [left, top] = [x - self.origin[0], y - self.origin[1]];
        Bounds {
            x0: self.near(left),
            y0: self.near(top),
            x1: self.near(left + width),
            y1: self.near(top + height),
        }
    }
}

/// Measured once: the host's face is the same for as long as the world runs.
static LETTERING: WorldCell<Option<ink::Lettering>> = WorldCell::new(None);

fn step() {
    // The host steps the world whenever a window or display changes, and draws
    // it anew when a setting does, so there is never anything to wait for.
    set_idle();
}

fn render(_output_id: u32) {
    let settings = accessibility();
    if settings.reduce_motion || settings.high_contrast || settings.screen_effects_off {
        return;
    }
    let grid = Grid {
        origin: viewport_origin(),
        scale: scale_factor(),
    };
    let [width, height] = viewport_size();
    let sheet = Bounds {
        x0: grid.px(SHEET_MARGIN),
        y0: grid.px(SHEET_MARGIN),
        x1: grid.near(width) - grid.px(SHEET_MARGIN),
        y1: grid.near(height) - grid.px(SHEET_MARGIN + BAR_HEIGHT),
    };
    if sheet.x1 <= sheet.x0 || sheet.y1 <= sheet.y0 {
        return;
    }
    ink::paper(grid, sheet);

    let mut walls = List::<Bounds, MAX_WINDOWS>::new(Bounds::NOWHERE);
    for window in windows() {
        // Never cut to the sheet: a cut edge would be measured as a real one.
        let wall = grid.bounds(window.rect);
        if wall.x1 <= wall.x0 || wall.y1 <= wall.y0 {
            continue;
        }
        // A sheet this crowded has no clear distances worth reading.
        if wall.meets(sheet) && !walls.push(wall) {
            return;
        }
    }
    if walls.is_empty() {
        return;
    }
    let lettering = LETTERING.with(|known| {
        if known.is_none() {
            *known = ink::Lettering::measure();
        }
        *known
    });
    let Some(lettering) = lettering.flatten() else {
        return;
    };
    let plan = Plan::new(sheet, |logical| grid.px(logical), lettering.reserved(grid));
    for &line in plan.solve(&walls).as_slice() {
        ink::dimension(grid, lettering, line);
    }
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
