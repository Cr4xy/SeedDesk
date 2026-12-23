//! Compiled `#![no_std]` WebAssembly world module for the Cyanotype theme.
//!
//! A sheet of cotton paper, brushed with Prussian blue, lies on up to two
//! displays ([`sheet`]). Carrying a window holds a dragonfly stencil beside it
//! over the sheet ([`stencil`]): where it rests the paper takes light through
//! it, the longer the more, a sweep spreads that light, and other windows keep
//! it off what they cover ([`print`]). Nothing shows until the window is let
//! go: then a wash runs down the sheet and leaves the print behind it, pale
//! where the stencil passed most light, and there it stays until the next
//! carry begins a fresh sheet. [`hand`] tells a carry from the pointer's
//! button and the windows' moves.
//!
//! It draws on `Background` only, steps on every frame while a wash runs and
//! sleeps otherwise, as a carry needs no frame to gather light. It shows
//! nothing under Reduce motion, High contrast or with screen effects off, and
//! a carry then prints nothing; a print made before shows again afterwards.

#![no_std]

mod hand;
mod print;
mod sheet;
mod stencil;

use hand::{Change, Hand};
use print::{Carry, Cells, Exposure};
use seeddesk_theme_sdk::{
    accessibility, events, material_id, scale_factor, set_idle, set_next_wake_ms, time_ms,
    viewport_origin, viewport_size, windows, AnonymizedWindowRect, VectorPathBuilder, WorldCell,
    MAX_SANDBOX_WINDOWS,
};
use sheet::{Area, Sheet};

seeddesk_theme_sdk::trap_on_panic!();

/// The longest outline any part of the picture is drawn with.
type Outline = VectorPathBuilder<128>;

/// How many displays hold a sheet.
const BOARDS: usize = 2;
/// The print's material, by its place in the bundle.
const PRINT_MATERIAL: usize = 1;
/// How long the wash takes to run down a sheet, and how far ahead of and
/// behind the sheet it starts and ends.
pub const WASH_MS: f64 = 3_200.0;
const WASH_BEFORE: f32 = 14.0;
const WASH_AFTER: f32 = 42.0;
/// A front this far down has washed the whole sheet.
const WASHED: f32 = 1.0e6;
/// A board left undrawn this long may go to another display that overlaps
/// its own: the same screen plugged in again, or the layout changed.
const STALE_MS: f64 = 10_000.0;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    /// Blank coating.
    Clean,
    /// A stencil hangs over it, its top left corner at this place.
    Exposing([f32; 2]),
    /// Washed since this time.
    Washing(f64),
    /// The print is fixed.
    Fixed,
}

/// One display's sheet.
#[derive(Clone, Copy)]
struct Board {
    output_id: u32,
    /// The display's left, top, width and height in the session.
    display: [f32; 4],
    scale: f32,
    phase: Phase,
    /// When it was last drawn.
    drawn_ms: f64,
}

impl Board {
    fn sheet(&self) -> Option<Sheet> {
        let [_, _, width, height] = self.display;
        Sheet::on([width, height], self.scale)
    }

    fn holds(&self, [x, y]: [f32; 2]) -> bool {
        let [left, top, width, height] = self.display;
        x >= left && x < left + width && y >= top && y < top + height
    }

    fn overlaps(&self, other: [f32; 4]) -> bool {
        let [x, y, width, height] = self.display;
        x < other[0] + other[2]
            && other[0] < x + width
            && y < other[1] + other[3]
            && other[1] < y + height
    }

    /// `rect`, `[x, y, width, height]` in the session, as left, top, right and
    /// bottom on this display.
    fn local(&self, [x, y, width, height]: [f32; 4]) -> Area {
        let [left, top, ..] = self.display;
        [x - left, y - top, x + width - left, y + height - top]
    }

    /// How far down the coating the wash has run at `now`, if a print shows.
    /// A wash whose time is up is done, whether or not a step said so since.
    fn front(&self, sheet: &Sheet, now: f64) -> Option<f32> {
        match self.phase {
            Phase::Washing(since) if now - since < WASH_MS => {
                let t = ((now - since) / WASH_MS).max(0.0) as f32;
                let high = (sheet.coat[3] - sheet.coat[1]) + WASH_BEFORE + WASH_AFTER;
                Some(high * t - WASH_BEFORE)
            }
            Phase::Washing(_) | Phase::Fixed => Some(WASHED),
            Phase::Clean | Phase::Exposing(_) => None,
        }
    }
}

struct World {
    hand: Hand,
    boards: [Option<Board>; BOARDS],
    /// The board whose sheet a stencil hangs over, if any.
    exposing: Option<usize>,
    windows: [AnonymizedWindowRect; MAX_SANDBOX_WINDOWS],
    window_count: usize,
    outline: Outline,
}

const NO_WINDOW: AnonymizedWindowRect = AnonymizedWindowRect {
    id: 0,
    rect: [0.0; 4],
    focused: false,
};

static WORLD: WorldCell<World> = WorldCell::new(World {
    hand: Hand::new(),
    boards: [None; BOARDS],
    exposing: None,
    windows: [NO_WINDOW; MAX_SANDBOX_WINDOWS],
    window_count: 0,
    outline: Outline::new(),
});

/// Apart from the rest, so that its zeros take no room in the module's file.
static EXPOSURE: WorldCell<Exposure> = WorldCell::new(Exposure::new());

impl World {
    fn windows(&self) -> &[AnonymizedWindowRect] {
        &self.windows[..self.window_count]
    }

    /// What every window but the carried one covers of a board's coating.
    fn shadows(&self, board: &Board, sheet: &Sheet, cells: &mut [Cells]) -> usize {
        let carried = self.hand.carry().map(|carry| carry.window);
        let cell = sheet.cell();
        let mut count = 0;
        for window in self.windows() {
            if Some(window.id) == carried {
                continue;
            }
            let [left, top, right, bottom] = board.local(window.rect);
            let [_, _, width, height] = board.display;
            // Only what lies on the display shades it.
            let edges = [
                left.max(0.0),
                top.max(0.0),
                right.min(width),
                bottom.min(height),
            ];
            let to_cells = |value: f32, axis: usize, up: bool| {
                let at = (value - sheet.coat[axis]) / cell;
                (if up { at + 0.999 } else { at }).clamp(-1.0, 1.0e5) as i32
            };
            let shadow = [
                to_cells(edges[0], 0, false),
                to_cells(edges[1], 1, false),
                to_cells(edges[2], 0, true),
                to_cells(edges[3], 1, true),
            ];
            if shadow[0] < shadow[2] && shadow[1] < shadow[3] && count < cells.len() {
                cells[count] = shadow;
                count += 1;
            }
        }
        count
    }

    /// Lets the stencil rest under the shadows as they stand now.
    fn shade(&mut self, exposure: &mut Exposure, now: f64) {
        let Some(index) = self.exposing else { return };
        let Some(board) = self.boards[index] else {
            return;
        };
        let Some(sheet) = board.sheet() else { return };
        let mut cells = [[0; 4]; MAX_SANDBOX_WINDOWS];
        let count = self.shadows(&board, &sheet, &mut cells);
        exposure.shade(&cells[..count], now);
    }

    /// The carried window stands at `rect` at `at`.
    fn carried(&mut self, exposure: &mut Exposure, carry: Carry, rect: [f32; 4], at: f64) {
        let [x, y, width, height] = rect;
        let middle = [x + width * 0.5, y + height * 0.5];
        let here = self
            .boards
            .iter()
            .position(|board| board.is_some_and(|board| board.holds(middle)));
        for index in 0..BOARDS {
            let Some(mut board) = self.boards[index] else {
                continue;
            };
            if Some(index) != here {
                // A carry elsewhere leaves a sheet it hung over blank.
                if matches!(board.phase, Phase::Exposing(_)) {
                    board.phase = Phase::Clean;
                    self.exposing = None;
                }
                self.boards[index] = Some(board);
                continue;
            }
            let Some(sheet) = board.sheet() else { continue };
            let place = sheet.stencil_beside(board.local(rect), board.display[2]);
            let cells = sheet.cells_at(place.at);
            let goes_on = self.exposing == Some(index)
                && matches!(board.phase, Phase::Exposing(_))
                && exposure.continues(carry, at);
            if goes_on {
                exposure.follow(cells, at);
            } else {
                // A new carry begins a fresh sheet.
                let mut shadows = [[0; 4]; MAX_SANDBOX_WINDOWS];
                let count = self.shadows(&board, &sheet, &mut shadows);
                exposure.begin(carry, cells, at, &shadows[..count]);
                self.exposing = Some(index);
            }
            board.phase = Phase::Exposing(place.at);
            self.boards[index] = Some(board);
        }
    }

    /// The stencil is lifted at `at`: its sheet is washed.
    fn lifted(&mut self, exposure: &mut Exposure, at: f64) {
        let Some(index) = self.exposing.take() else {
            return;
        };
        let Some(mut board) = self.boards[index] else {
            return;
        };
        board.phase = if exposure.develop(at, index as u32) {
            Phase::Washing(at)
        } else {
            Phase::Clean
        };
        self.boards[index] = Some(board);
    }

    /// Lets go of the carry: the sheet it hung over is left blank.
    fn hush(&mut self) {
        self.hand.drop_carry();
        if let Some(index) = self.exposing.take() {
            if let Some(board) = &mut self.boards[index] {
                board.phase = Phase::Clean;
            }
        }
    }

    fn step(&mut self, exposure: &mut Exposure) -> Option<u32> {
        let now = time_ms();
        let shown = accessibility();
        self.window_count = 0;
        for window in windows().take(MAX_SANDBOX_WINDOWS) {
            self.windows[self.window_count] = window;
            self.window_count += 1;
        }
        let focused = self
            .windows()
            .iter()
            .find(|window| window.focused)
            .map(|w| w.id);
        // While nothing may be shown the hand is still followed, so that
        // which button is down stays known.
        let silent = shown.reduce_motion || shown.high_contrast || shown.screen_effects_off;
        exposure.new_step();
        for event in events() {
            match self.hand.hear(event, focused, now) {
                _ if silent => {}
                Some(Change::Carried { carry, rect, at }) => {
                    self.carried(exposure, carry, rect, at);
                }
                Some(Change::Lifted { at }) => self.lifted(exposure, at),
                None => {}
            }
        }
        let (windows, count) = (self.windows, self.window_count);
        self.hand.settle(&windows[..count]);
        if silent {
            self.hush();
            return None;
        }
        if self.hand.carry().is_none() {
            self.lifted(exposure, now);
        }
        self.shade(exposure, now);
        let mut washing = false;
        for board in self.boards.iter_mut().flatten() {
            if let Phase::Washing(since) = board.phase {
                if now - since >= WASH_MS {
                    board.phase = Phase::Fixed;
                } else {
                    washing = true;
                }
            }
        }
        washing.then_some(0)
    }

    /// The board drawing `output_id` at `now`, taken up if it has none and
    /// its display has room for a sheet. A display that overlaps another's
    /// takes that board only once the other went undrawn for a while, so a
    /// mirror never takes the sheet of the display it shows.
    fn board_for(
        &mut self,
        output_id: u32,
        display: [f32; 4],
        scale: f32,
        now: f64,
    ) -> Option<usize> {
        let own = self
            .boards
            .iter()
            .position(|board| board.is_some_and(|board| board.output_id == output_id));
        if let Some(index) = own {
            let mut board = self.boards[index]?;
            board.drawn_ms = now;
            if board.display != display || board.scale != scale {
                // The display changed: what lay on its sheet is gone.
                if self.exposing == Some(index) {
                    self.exposing = None;
                }
                board.display = display;
                board.scale = scale;
                board.phase = Phase::Clean;
            }
            self.boards[index] = Some(board);
            return board.sheet().map(|_| index);
        }
        let fresh = Board {
            output_id,
            display,
            scale,
            phase: Phase::Clean,
            drawn_ms: now,
        };
        fresh.sheet()?;
        let mut index = self.boards.iter().position(Option::is_none);
        for (at, board) in self.boards.iter().enumerate() {
            let Some(board) = board.filter(|board| board.overlaps(display)) else {
                continue;
            };
            if !(now - board.drawn_ms >= STALE_MS) {
                return None;
            }
            index = Some(at);
        }
        let index = index?;
        if self.exposing == Some(index) {
            self.exposing = None;
        }
        self.boards[index] = Some(fresh);
        Some(index)
    }

    fn render(&mut self, exposure: &mut Exposure, output_id: u32) {
        let shown = accessibility();
        if shown.reduce_motion || shown.high_contrast || shown.screen_effects_off {
            return;
        }
        let [x, y] = viewport_origin();
        let size = viewport_size();
        let scale = scale_factor();
        let now = time_ms();
        let Some(index) = self.board_for(output_id, [x, y, size[0], size[1]], scale, now) else {
            return;
        };
        let Some(board) = self.boards[index] else {
            return;
        };
        let Some(sheet) = board.sheet() else { return };
        let outline = &mut self.outline;
        sheet.lay(outline);
        sheet.brush();
        if let Some(shader) = material_id(PRINT_MATERIAL) {
            sheet.print(shader, index as u32, board.front(&sheet, now));
        }
        sheet.print_margin(outline);
        if let Phase::Exposing(at) = board.phase {
            let place = stencil::Place {
                at,
                width: sheet.stencil_width(),
            };
            stencil::draw(exposure.figure(), place, size, outline);
        }
    }
}

fn step() {
    let next = WORLD.with(|world| EXPOSURE.with(|exposure| world.step(exposure)));
    // Under Reduce motion the host sleeps by itself. A wash runs by the clock,
    // so a step after it ended fixes it.
    match next.flatten().flatten() {
        Some(delay_ms) if !accessibility().screen_effects_off => set_next_wake_ms(delay_ms),
        _ => set_idle(),
    }
}

fn render(output_id: u32) {
    WORLD.with(|world| EXPOSURE.with(|exposure| world.render(exposure, output_id)));
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
