//! Compiled `#![no_std]` WebAssembly world module for the Soundboard theme.
//!
//! The desktop is the top of a zither: bookmatched veneer, an inlaid rose and
//! seven bronze strings between two bridges ([`paint`]). A string sounds when
//! a pick pulls it aside and lets go ([`resonance`]). The pick is the lower
//! right corner of a window being dragged, or the pointer itself when it is
//! pressed down on the bare wood. A string under a window cannot be played.
//!
//! It draws on `Background` only and sleeps as soon as no string swings. It
//! shows and plays nothing under Reduce motion, High contrast or with screen
//! effects off, nor does it play while the pointer is withheld: the host then
//! lets go of the button.

#![no_std]

mod paint;
mod resonance;

use paint::Layout;
use resonance::{cover, Bank, Covers, Pick, Pluck, WIRES};
use seeddesk_theme_sdk::{
    accessibility, events, play_synth, scale_factor, set_idle, set_next_wake_ms, time_ms,
    viewport_origin, viewport_size, windows, AnonymizedWindowRect, SynthAnswer, WorldCell,
    WorldEvent, MAX_SANDBOX_WINDOWS,
};

seeddesk_theme_sdk::trap_on_panic!();

/// `[x, y, width, height]` in the session's logical coordinates.
type Extent = [f32; 4];

/// How many displays have strings that can be played, and how many are kept
/// in mind.
const BOARDS: usize = 4;
const DISPLAYS: usize = 8;
/// A smaller display has no room for the instrument.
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

/// The most strings heard in one step, and within one second.
const STEP_ATTACKS: usize = 8;
const SECOND_ATTACKS: usize = 16;
const SECOND_MS: f64 = 1_000.0;
/// What the pick did longer ago than this is not played any more. The host
/// keeps what happened while the world was suspended, and tells it all at once
/// afterwards.
const LATE_MS: f64 = 250.0;

#[derive(Clone, Copy)]
struct Display {
    id: u32,
    bounds: Extent,
    scale: f32,
}

/// One display's instrument.
#[derive(Clone, Copy)]
struct Board {
    display: Option<Display>,
    bank: Bank,
}

impl Board {
    const NOWHERE: Self = Self {
        display: None,
        bank: Bank::SILENT,
    };

    fn stands_on(&self, bounds: Extent) -> bool {
        self.display.is_some_and(|display| display.bounds == bounds)
    }

    fn matches_viewport(&self, bounds: Extent) -> bool {
        self.display
            .is_some_and(|display| bounds_match(display.bounds, bounds))
    }
}

/// What holds the pick while a button is down.
#[derive(Clone, Copy, PartialEq)]
enum Hand {
    /// Nothing: no button is down, or it went down on a window that has not
    /// moved.
    Empty,
    Pointer,
    Window {
        id: u64,
        size: [f32; 2],
    },
}

/// The strings that were let go in one step.
struct Strikes {
    plucks: [Option<Pluck>; STEP_ATTACKS],
    count: usize,
}

impl Strikes {
    fn add(&mut self, pluck: Pluck) {
        if let Some(slot) = self.plucks.get_mut(self.count) {
            *slot = Some(pluck);
            self.count += 1;
        }
    }
}

/// The open windows, back to front.
#[derive(Clone, Copy)]
struct Windows {
    open: [AnonymizedWindowRect; MAX_SANDBOX_WINDOWS],
    count: usize,
}

impl Windows {
    const NONE: Self = Self {
        open: [AnonymizedWindowRect {
            id: 0,
            rect: [0.0; 4],
            focused: false,
        }; MAX_SANDBOX_WINDOWS],
        count: 0,
    };

    fn now() -> Self {
        let mut all = Self::NONE;
        for (slot, window) in all.open.iter_mut().zip(windows()) {
            *slot = window;
            all.count += 1;
        }
        all
    }

    fn all(&self) -> &[AnonymizedWindowRect] {
        &self.open[..self.count]
    }

    fn focused(&self) -> Option<u64> {
        let focused = self.all().iter().find(|window| window.focused);
        focused.map(|window| window.id)
    }

    fn rect(&self, id: u64) -> Option<Extent> {
        let known = self.all().iter().find(|window| window.id == id);
        known.map(|window| window.rect)
    }
}

struct World {
    /// The displays the host told of, the newest last. It never says that one
    /// is gone, so whatever takes a display's place replaces it.
    displays: [Option<Display>; DISPLAYS],
    boards: [Board; BOARDS],
    /// The windows as the last step left them.
    windows: Windows,
    /// The button that went down first, and when.
    button: Option<(u32, f64)>,
    hand: Hand,
    /// When the last strings were heard, the next to be replaced at `oldest`.
    attacks: [f64; SECOND_ATTACKS],
    oldest: usize,
}

/// What one step works with besides the world.
struct Moment {
    now: f64,
    windows: Windows,
    /// Nothing is shown now, so nothing can be played.
    silent: bool,
    /// What the windows lie on, worked out once it matters: with the focused
    /// window, and without it.
    covers: Option<[[Covers; 2]; BOARDS]>,
    strikes: Strikes,
}

impl Moment {
    fn playable(&self, at: f64) -> bool {
        !self.silent && self.now - at <= LATE_MS
    }
}

fn overlap(a: Extent, b: Extent) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

fn inside([x, y]: [f32; 2], [left, top, width, height]: Extent) -> bool {
    x >= left && x < left + width && y >= top && y < top + height
}

fn corner([x, y, width, height]: Extent) -> [f32; 2] {
    [x + width, y + height]
}

impl World {
    const fn new() -> Self {
        Self {
            displays: [None; DISPLAYS],
            boards: [Board::NOWHERE; BOARDS],
            windows: Windows::NONE,
            button: None,
            hand: Hand::Empty,
            attacks: [f64::NEG_INFINITY; SECOND_ATTACKS],
            oldest: 0,
        }
    }

    fn arrange(&mut self, new: Display) {
        // Displays showing the same picture share its instrument.
        let stays = |old: &Display| {
            old.id != new.id && (old.bounds == new.bounds || !overlap(old.bounds, new.bounds))
        };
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
        kept[count] = Some(new);
        self.displays = kept;

        for board in &mut self.boards {
            let stands = |display: &&Display| board.stands_on(display.bounds);
            match kept.iter().flatten().find(stands) {
                Some(display) => board.display = Some(*display),
                None => *board = Board::NOWHERE,
            }
        }
        for display in kept.iter().flatten() {
            let [_, _, width, height] = display.bounds;
            let fits = width >= LEAST_DISPLAY[0] && height >= LEAST_DISPLAY[1];
            if !fits || self.boards.iter().any(|b| b.stands_on(display.bounds)) {
                continue;
            }
            if let Some(free) = self.boards.iter_mut().find(|b| b.display.is_none()) {
                free.display = Some(*display);
            }
        }
    }

    fn covers(&self, windows: &Windows) -> [[Covers; 2]; BOARDS] {
        let mut all = [[[0; WIRES]; 2]; BOARDS];
        for (covers, board) in all.iter_mut().zip(&self.boards) {
            let Some(display) = board.display else {
                continue;
            };
            let layout = Layout::on(display.bounds, display.scale);
            for window in windows.all() {
                let [x, y, ..] = window.rect;
                let [left, top] = layout.units([x, y]);
                let [right, bottom] = layout.units(corner(window.rect));
                let lies = [left, top, right, bottom];
                cover(&mut covers[0], lies);
                if !window.focused {
                    cover(&mut covers[1], lies);
                }
            }
        }
        all
    }

    fn lift(&mut self) {
        for board in &mut self.boards {
            board.bank.lift();
        }
    }

    /// Has the pick be at `place` in the session at the time `at`.
    fn pick(&mut self, moment: &mut Moment, at: f64, place: [f32; 2]) {
        let covers = match moment.covers {
            Some(covers) => covers,
            None => self.covers(&moment.windows),
        };
        moment.covers = Some(covers);
        let carried = usize::from(self.hand != Hand::Pointer);
        for (board, covers) in self.boards.iter_mut().zip(&covers) {
            let Some(display) = board.display else {
                continue;
            };
            let [x, y] = Layout::on(display.bounds, display.scale).units(place);
            let pick = Pick {
                x,
                fraction: (y - resonance::TOP) / resonance::LENGTH,
            };
            let strikes = &mut moment.strikes;
            board
                .bank
                .sweep(at, pick, &covers[carried], |pluck| strikes.add(pluck));
        }
    }

    fn pressed(&mut self, moment: &mut Moment, button: u32, at: f64, place: [f32; 2]) {
        if self.button.is_some() {
            return;
        }
        self.button = Some((button, at));
        self.lift();
        // A drag that sets out from a window belongs to what is in it.
        let on = |window: &AnonymizedWindowRect| inside(place, window.rect);
        if self.windows.all().iter().any(on) || moment.windows.all().iter().any(on) {
            self.hand = Hand::Empty;
        } else {
            self.hand = Hand::Pointer;
            if moment.playable(at) {
                self.pick(moment, at, place);
            }
        }
    }

    /// Other windows may have moved at the same moment. They only cover
    /// strings, and do that where they are by the end of the step, so the
    /// order they are told of in makes no difference.
    fn window_moved(&mut self, moment: &mut Moment, id: u64, rect: Extent, at: f64) {
        let Some((_, since)) = self.button else {
            return;
        };
        if moment.windows.focused() != Some(id) {
            return;
        }
        let [_, _, width, height] = rect;
        let hand = Hand::Window {
            id,
            size: [width, height],
        };
        if !moment.playable(at) {
            self.lift();
            self.hand = hand;
            return;
        }
        if self.hand != hand {
            self.lift();
            self.hand = hand;
            // It set out from where it stood when the button went down.
            let before = self.windows.rect(id);
            if let Some(before) = before.filter(|before| before[2..] == rect[2..]) {
                self.pick(moment, since, corner(before));
            }
        }
        self.pick(moment, at, corner(rect));
    }

    fn hear(&mut self, event: WorldEvent, moment: &mut Moment) {
        match event {
            WorldEvent::DisplayLayoutChanged {
                output_id,
                bounds,
                scale,
            } => {
                self.arrange(Display {
                    id: output_id,
                    bounds,
                    scale,
                });
                moment.covers = None;
            }
            WorldEvent::PointerButton {
                button,
                pressed: true,
                pos,
                timestamp_ms,
            } => self.pressed(moment, button, timestamp_ms, pos),
            WorldEvent::PointerButton { button, .. } => {
                if self.button.is_some_and(|(held, _)| held == button) {
                    self.button = None;
                    self.hand = Hand::Empty;
                    self.lift();
                }
            }
            WorldEvent::PointerMoved {
                pos, timestamp_ms, ..
            } if self.hand == Hand::Pointer => {
                if moment.playable(timestamp_ms) {
                    self.pick(moment, timestamp_ms, pos);
                } else {
                    self.lift();
                }
            }
            WorldEvent::WindowMoved {
                window_id,
                rect,
                timestamp_ms,
                ..
            } => self.window_moved(moment, window_id, rect, timestamp_ms),
            // The way the pick took meanwhile is lost.
            WorldEvent::OverflowResync { .. } => self.lift(),
            _ => {}
        }
    }

    /// Sounds what was let go, as far as the last second leaves room: every
    /// string's own voice first, then the modes that make each bright, as far
    /// as the step has room for them.
    fn sound(&mut self, strikes: &Strikes, now: f64) {
        let mut heard = 0;
        for pluck in strikes.plucks.iter().flatten() {
            let since = now - self.attacks[self.oldest];
            if (0.0..SECOND_MS).contains(&since) {
                break;
            }
            if play_synth(&pluck.voice()) != SynthAnswer::Playing {
                break;
            }
            self.attacks[self.oldest] = now;
            self.oldest = (self.oldest + 1) % SECOND_ATTACKS;
            heard += 1;
        }
        for pluck in strikes.plucks.iter().flatten().take(heard) {
            for overtone in pluck.overtones().iter().flatten() {
                if play_synth(overtone) != SynthAnswer::Playing {
                    return;
                }
            }
        }
    }

    /// Takes in one step. Answers whether a string still swings.
    fn step(&mut self) -> bool {
        let shown = accessibility();
        let now = time_ms();
        let mut moment = Moment {
            now,
            windows: Windows::now(),
            silent: shown.reduce_motion || shown.high_contrast || shown.screen_effects_off,
            covers: None,
            strikes: Strikes {
                plucks: [None; STEP_ATTACKS],
                count: 0,
            },
        };
        if moment.silent {
            self.lift();
        }
        for event in events() {
            self.hear(event, &mut moment);
        }
        self.windows = moment.windows;
        self.sound(&moment.strikes, now);
        let mut ringing = false;
        for board in &mut self.boards {
            ringing |= board.bank.rings(now);
        }
        ringing
    }
}

static WORLD: WorldCell<World> = WorldCell::new(World::new());

fn step() {
    let ringing = WORLD.with(World::step) == Some(true);
    // Under Reduce motion the host sleeps by itself and keeps this answer, so
    // that a string still swinging comes to rest once motion is back. A
    // string held aside needs no frame until the pick moves on.
    if ringing && !accessibility().screen_effects_off {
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
    if width < LEAST_DISPLAY[0] || height < LEAST_DISPLAY[1] {
        return;
    }
    let bounds = [x, y, width, height];
    WORLD.with(|world| {
        let board = world
            .boards
            .iter()
            .find(|board| board.matches_viewport(bounds));
        // One display more than can be played still shows the instrument.
        let bank = board.map_or(&Bank::SILENT, |board| &board.bank);
        paint::draw(bank, [width, height], scale_factor(), time_ms());
    });
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
