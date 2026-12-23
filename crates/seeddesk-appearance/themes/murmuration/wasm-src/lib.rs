//! Compiled `#![no_std]` WebAssembly world module for the Murmuration theme.
//!
//! A flock of starlings hangs over an estuary at dusk. When windows open,
//! move or close, it turns, flies around them to the largest empty part of
//! the sky ([`layout`]) and comes to rest there ([`flight`]). A step only
//! plans flights and moves the clock on. Where each bird is follows from the
//! time, so every display works that out while it is drawn, on fuel of its
//! own ([`birds`], in front of the [`estuary`]).
//!
//! It draws on `Background` only, sleeps while every flock rests, and shows
//! nothing under Reduce motion, High contrast or with screen effects off.

#![no_std]

mod birds;
mod estuary;
mod flight;
mod layout;

use flight::{Flock, Scratch};
use layout::{Bounds, Walls};
use seeddesk_theme_kit::math::clamp;
use seeddesk_theme_sdk::{
    accessibility, dt_ms, event, event_count, ffi, set_idle, set_next_wake_ms, viewport_origin,
    viewport_size, windows, WorldCell, WorldEvent, MAX_SANDBOX_WINDOWS,
};

seeddesk_theme_sdk::trap_on_panic!();

/// How many displays have a flock. Any more show the estuary alone.
const DISPLAYS: usize = 8;
/// A smaller display has no room for one.
const LEAST_DISPLAY: [f32; 2] = [640.0, 360.0];
/// The bar at the foot of every display, which the flock keeps clear of.
const BAR: f32 = 34.0;
/// How long the flock follows one turn before it may take the next.
const TURN_MS: f32 = 112.0;
/// The most time one step makes up for. After a longer pause, as behind the
/// lock screen, a flight goes on where it was rather than be over.
const LONGEST_STEP_MS: f32 = 100.0;

struct Sky {
    shown: bool,
    output_id: u32,
    /// Position and size.
    display: [f32; 4],
    /// The flock is in the sky.
    settled: bool,
    /// The windows it has made room for.
    walls: Walls,
    since_turn: f32,
    flock: Flock,
}

impl Sky {
    const NOWHERE: Self = Self {
        shown: false,
        output_id: 0,
        display: [0.0; 4],
        settled: false,
        walls: Walls::NONE,
        since_turn: 0.0,
        flock: Flock::NONE,
    };

    /// Where birds may fly.
    fn area(&self) -> Bounds {
        let [x, y, width, height] = self.display;
        [x, y, x + width, y + height - BAR]
    }

    fn pad(&self) -> f32 {
        birds::room(self.display[2])
    }
}

struct World {
    skies: [Sky; DISPLAYS],
    /// The sky whose turn it is to turn first.
    first: usize,
    /// The sky whose flock has chosen new places, now in `room`, and sets off
    /// in the next step.
    turning: Option<usize>,
    /// Where the first `count` windows are, always in the same order.
    windows: [Bounds; MAX_SANDBOX_WINDOWS],
    count: usize,
    walls: Walls,
    room: Scratch,
}

fn fits([_, _, width, height]: [f32; 4]) -> bool {
    width >= LEAST_DISPLAY[0] && height >= LEAST_DISPLAY[1]
}

/// The host tells of a display in whole logical pixels, and draws it in parts
/// of them where its scale is not whole.
const SLACK: f32 = 2.0;

fn same(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|side| (a[side] - b[side]).abs() < SLACK)
}

fn overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..2).all(|axis| {
        a[axis] + SLACK < b[axis] + b[axis + 2] && b[axis] + SLACK < a[axis] + a[axis + 2]
    })
}

impl World {
    const fn new() -> Self {
        Self {
            skies: [Sky::NOWHERE; DISPLAYS],
            first: 0,
            turning: None,
            windows: [[0.0; 4]; MAX_SANDBOX_WINDOWS],
            count: 0,
            walls: Walls::NONE,
            room: Scratch::NONE,
        }
    }

    /// A display is where the host says. It never says that one is gone, so
    /// whatever takes a display's place takes its sky, and one that finds
    /// every sky in use goes without.
    fn arrange(&mut self, output_id: u32, display: [f32; 4]) {
        // Displays that show the same picture share its flock.
        let here = |sky: &Sky| sky.shown && same(sky.display, display);
        let shared = self.skies.iter().any(here);
        for sky in &mut self.skies {
            if here(sky) {
                sky.output_id = output_id;
            } else if sky.output_id == output_id || overlap(sky.display, display) {
                sky.shown = false;
            }
        }
        if !shared {
            self.open(output_id, display);
        }
    }

    /// Gives a display a sky if one is free, and answers which.
    fn open(&mut self, output_id: u32, display: [f32; 4]) -> Option<usize> {
        let free = self.skies.iter().position(|sky| !sky.shown);
        let free = free.filter(|_| fits(display))?;
        let sky = &mut self.skies[free];
        sky.shown = true;
        sky.output_id = output_id;
        sky.display = display;
        sky.settled = false;
        Some(free)
    }

    /// The sky of a display being drawn, whose flock appears now if it has not
    /// yet. So does that of one the host has not told of, unless it lies where
    /// another does.
    fn sky_of(&mut self, output_id: u32, display: [f32; 4]) -> Option<usize> {
        let here = |sky: &Sky| sky.shown && same(sky.display, display);
        // The places of a flock about to turn are not to be written over.
        let free = self.turning.is_none();
        if let Some(index) = self.skies.iter().position(here) {
            if free && !self.skies[index].settled {
                self.alight(index);
            }
            return Some(index);
        }
        let taken =
            |sky: &Sky| sky.shown && (sky.output_id == output_id || overlap(sky.display, display));
        if !free || self.skies.iter().any(taken) {
            return None;
        }
        let index = self.open(output_id, display)?;
        self.look();
        self.alight(index);
        Some(index)
    }

    /// Takes in where the windows are.
    ///
    /// The host tells of the focused one first. Ordered by their names, each
    /// can be held against where it stood before, whoever has the focus.
    fn look(&mut self) {
        let mut told = [[0.0; 4]; MAX_SANDBOX_WINDOWS];
        let mut names = [0; MAX_SANDBOX_WINDOWS];
        self.count = 0;
        for (index, window) in windows().take(MAX_SANDBOX_WINDOWS).enumerate() {
            let [x, y, width, height] = window.rect;
            told[index] = [x, y, x + width, y + height];
            // A name has 32 bits. The lowest byte is where it was told of.
            names[index] = window.id << 8 | index as u64;
            self.count += 1;
        }
        let names = &mut names[..self.count];
        names.sort_unstable();
        for (slot, name) in self.windows.iter_mut().zip(names) {
            *slot = told[usize::from(*name as u8)];
        }
    }

    /// Puts a new flock in its sky.
    fn alight(&mut self, index: usize) {
        let sky = &mut self.skies[index];
        let (area, pad) = (sky.area(), sky.pad());
        sky.walls.stand(area, &self.windows[..self.count]);
        sky.flock.alight(area, &sky.walls, pad, &mut self.room);
        sky.settled = true;
        sky.since_turn = TURN_MS;
    }

    /// Moves every flock on, and answers when to look again, if at all.
    fn step(&mut self, elapsed_ms: f32) -> Option<u32> {
        self.look();
        for sky in self.skies.iter_mut().filter(|sky| sky.shown) {
            sky.flock.advance(elapsed_ms);
            sky.since_turn = (sky.since_turn + elapsed_ms).min(TURN_MS);
        }
        // A step does one thing that takes much fuel, for one flock: it sets
        // off, or a new one appears, or it chooses new places. New ones come
        // before those that choose, as they need the same room.
        let turning = self.turning.take().map(|index| &mut self.skies[index]);
        let mut busy = false;
        // Its display may be gone since it chose.
        if let Some(sky) = turning.filter(|sky| sky.shown && sky.settled) {
            let (area, pad) = (sky.area(), sky.pad());
            sky.flock.set_off(area, &sky.walls, pad, &mut self.room);
            busy = true;
        }
        let new = |sky: &Sky| sky.shown && !sky.settled;
        if let Some(index) = self.skies.iter().position(new) {
            if !busy {
                self.alight(index);
            }
            busy = true;
        }
        let mut wake: Option<u32> = None;
        let mut soonest = |ms: u32| wake = Some(wake.map_or(ms, |other| other.min(ms)));
        let first = self.first;
        for index in (first..DISPLAYS).chain(0..first) {
            if !self.skies[index].shown {
                continue;
            }
            if !self.skies[index].settled {
                soonest(0);
                continue;
            }
            let sky = &mut self.skies[index];
            let (area, pad) = (sky.area(), sky.pad());
            self.walls.stand(area, &self.windows[..self.count]);
            if !self.walls.stand_like(&sky.walls) {
                if sky.since_turn < TURN_MS {
                    soonest((TURN_MS - sky.since_turn) as u32 + 1);
                } else if busy {
                    soonest(0);
                } else {
                    if sky.flock.choose(area, &self.walls, pad, &mut self.room) {
                        self.turning = Some(index);
                        soonest(0);
                    }
                    sky.walls = self.walls;
                    sky.since_turn = 0.0;
                    busy = true;
                    self.first = (index + 1) % DISPLAYS;
                }
            }
            if sky.flock.flying {
                soonest(0);
            }
        }
        wake
    }

    fn draw(&mut self, output_id: u32, [x, y]: [f32; 2], [width, height]: [f32; 2]) {
        let display = [x, y, width, height];
        if !fits(display) {
            return;
        }
        estuary::draw([width, height]);
        let sky = self.sky_of(output_id, display).map(|sky| &self.skies[sky]);
        if let Some(sky) = sky.filter(|sky| sky.settled) {
            sky.flock.pose(sky.area(), sky.pad(), &mut self.room);
            birds::draw(&self.room.birds, [x, y], [width, height]);
        }
    }
}

static WORLD: WorldCell<World> = WorldCell::new(World::new());

/// Whether the event at `index` is one the world reads. To ask takes a small
/// part of the fuel reading it does, and most are moves of the pointer.
fn tells_of_display(index: usize) -> bool {
    const TOLD: i32 = WorldEvent::DisplayLayoutChanged {
        output_id: 0,
        bounds: [0.0; 4],
        scale: 0.0,
    }
    .kind_code();
    // SAFETY: takes no pointer, and the host answers 0 past the last event.
    unsafe { ffi::host_event_kind(index as i32) == TOLD }
}

fn step() {
    let effects_off = accessibility().screen_effects_off;
    let wake = WORLD.with(|world| {
        for index in 0..event_count() {
            if !tells_of_display(index) {
                continue;
            }
            if let Some(WorldEvent::DisplayLayoutChanged {
                output_id, bounds, ..
            }) = event(index)
            {
                world.arrange(output_id, bounds);
            }
        }
        // The host steps the world again as soon as effects are back.
        if effects_off {
            return None;
        }
        world.step(clamp(dt_ms(), 0.0, LONGEST_STEP_MS))
    });
    // Under Reduce motion the host sleeps by itself and keeps this answer, so
    // that a flock on its way flies on once motion is back.
    match wake.flatten() {
        Some(ms) => set_next_wake_ms(ms),
        None => set_idle(),
    }
}

fn render(output_id: u32) {
    let shown = accessibility();
    if shown.reduce_motion || shown.high_contrast || shown.screen_effects_off {
        return;
    }
    WORLD.with(|world| world.draw(output_id, viewport_origin(), viewport_size()));
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
