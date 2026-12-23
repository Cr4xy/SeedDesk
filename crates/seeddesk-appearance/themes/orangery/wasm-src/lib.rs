//! Compiled `#![no_std]` WebAssembly world module for the Orangery theme.
//!
//! An orange tree stands in a glasshouse behind the windows of every display.
//! The windows are its roof: their shade falls straight down, and only buds
//! that see the daylight grow ([`model`]), so the tree finds its way through
//! the gaps a person leaves. A gap that moves leaves the old branches where
//! they grew until their wood is wanted elsewhere. [`glass`] draws the house
//! and [`plant`] the tree.
//!
//! It draws on `Background` only, sleeps as soon as the tree has grown into
//! all the light there is, and shows nothing under Reduce motion, High
//! contrast or with screen effects off.

#![no_std]

mod easel;
mod glass;
mod model;
mod plant;

use easel::Easel;
use model::{Sky, Tree};
use seeddesk_theme_sdk::{
    accessibility, dt_ms, events, set_idle, set_next_wake_ms, viewport_origin, viewport_size,
    windows, WorldCell, WorldEvent, MAX_SANDBOX_WINDOWS,
};

seeddesk_theme_sdk::trap_on_panic!();

/// How many displays have a tree. Any further one stays empty.
const MAX_CABINETS: usize = 8;
/// A smaller display has no room for one.
const LEAST_DISPLAY: [f32; 2] = [640.0, 360.0];
/// How many times all buds of a tree may compete in one step, on all displays
/// together. It is the one thing that costs much, and a tree that has to wait
/// for its turn catches up in the next step.
const CONTESTS: u32 = 2;
/// The most a tree grows in one step. While it grows the world asks for every
/// frame, so more has only passed while nothing was shown.
const LONGEST_FRAME_MS: f32 = 250.0;

/// How many displays are kept in mind, those without a cabinet and those that
/// may be gone included.
const MAX_DISPLAYS: usize = 32;
/// How far a picture's edges may lie from what was told of its display. At a
/// fractional scale the one is exact and the other in whole logical pixels.
const TOLERANCE: f32 = 2.0;

/// `[x, y, width, height]` in the session's logical pixels.
type Extent = [f32; 4];

/// A display the host told of.
#[derive(Clone, Copy)]
struct Display {
    id: u32,
    bounds: Extent,
    /// Counts the steps that told of displays, up to the last one of this.
    told: u32,
    /// Displays showing the same picture share one.
    cabinet: Option<usize>,
}

impl Display {
    const NONE: Self = Self {
        id: 0,
        bounds: [0.0; 4],
        told: 0,
        cabinet: None,
    };

    fn fits(&self) -> bool {
        self.bounds[2] >= LEAST_DISPLAY[0] && self.bounds[3] >= LEAST_DISPLAY[1]
    }

    /// Whether this one now lies where `other` was. Two displays show the same
    /// picture or none of each other's.
    fn replaces(&self, other: &Self) -> bool {
        self.fits()
            && self.told != other.told
            && self.told.wrapping_sub(other.told) < u32::MAX / 2
            && self.bounds != other.bounds
            && overlap(self.bounds, other.bounds)
    }
}

struct Cabinet {
    /// Where its display lies; without one the cabinet is free.
    bounds: Option<Extent>,
    sky: Sky,
    tree: Tree,
}

impl Cabinet {
    const FREE: Self = Self {
        bounds: None,
        sky: Sky::CLEAR,
        tree: Tree::NONE,
    };
}

struct World {
    displays: [Display; MAX_DISPLAYS],
    known: usize,
    told: u32,
    cabinets: [Cabinet; MAX_CABINETS],
    /// The windows the skies were made of.
    open: [Extent; MAX_SANDBOX_WINDOWS],
    count: usize,
    /// Whether the skies have to be made anew whatever the windows did.
    stale: bool,
    /// The cabinet whose buds compete first.
    first: usize,
    scratch: Sky,
}

fn overlap(a: Extent, b: Extent) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

impl World {
    const fn new() -> Self {
        Self {
            displays: [Display::NONE; MAX_DISPLAYS],
            known: 0,
            told: 0,
            cabinets: [const { Cabinet::FREE }; MAX_CABINETS],
            open: [[0.0; 4]; MAX_SANDBOX_WINDOWS],
            count: 0,
            stale: false,
            first: 0,
            scratch: Sky::CLEAR,
        }
    }

    /// Writes down what the host tells of a display in this step.
    fn note(&mut self, id: u32, bounds: Extent) {
        let told = self.told;
        let known = &mut self.displays[..self.known];
        if let Some(display) = known.iter_mut().find(|display| display.id == id) {
            (display.bounds, display.told) = (bounds, told);
            return;
        }
        let place = if self.known < MAX_DISPLAYS {
            self.known += 1;
            self.known - 1
        } else {
            // Never one that has a tree to itself: it may stand unchanged, of
            // which the host tells nothing, and there are fewer trees than
            // places here. Of the others one without a tree goes first, and
            // then the one not heard of for the longest time.
            let displays = &self.displays;
            let worth_least = |&index: &usize| {
                let Display {
                    told: at, cabinet, ..
                } = displays[index];
                let holders = displays.iter().filter(|other| other.cabinet == cabinet);
                let shares = cabinet.is_none() || holders.count() > 1;
                (shares, cabinet.is_none(), told.wrapping_sub(at))
            };
            (0..MAX_DISPLAYS).max_by_key(worth_least).unwrap_or(0)
        };
        self.displays[place] = Display {
            id,
            bounds,
            told,
            cabinet: None,
        };
    }

    /// Shares the cabinets out anew, once all a step tells of displays is
    /// written down.
    ///
    /// The host never says that a display is gone. One that another has since
    /// been laid over is taken to be, until that one moves on or is gone too.
    fn arrange(&mut self) {
        let displays = &mut self.displays[..self.known];
        let mut shown = [false; MAX_DISPLAYS];
        // The newest first, as only one that is there itself hides another.
        let mut newest: [usize; MAX_DISPLAYS] = core::array::from_fn(|index| index);
        let newest = &mut newest[..displays.len()];
        newest.sort_unstable_by_key(|&index| self.told.wrapping_sub(displays[index].told));
        for &index in newest.iter() {
            let display = displays[index];
            let mut others = displays.iter().zip(shown);
            let hidden = others.any(|(other, shown)| shown && other.replaces(&display));
            shown[index] = display.fits() && !hidden;
        }

        // A display in the place of one that is gone goes on with its tree.
        for index in 0..displays.len() {
            let display = displays[index];
            if !shown[index] || display.cabinet.is_some() {
                continue;
            }
            let gone = (0..displays.len()).find(|&other| {
                let cabinet = displays[other].cabinet;
                let taken = (0..displays.len())
                    .any(|holder| shown[holder] && displays[holder].cabinet == cabinet);
                !shown[other] && cabinet.is_some() && !taken && display.replaces(&displays[other])
            });
            if let Some(gone) = gone {
                displays[index].cabinet = displays[gone].cabinet.take();
            }
        }
        for (display, shown) in displays.iter_mut().zip(shown) {
            if !shown {
                display.cabinet = None;
            }
        }

        // A tree knows nothing of pixels, and stands on as its display moves
        // or changes its size; of two that shared it, with the one that stays.
        let mut stayed = [false; MAX_CABINETS];
        for (index, cabinet) in self.cabinets.iter_mut().enumerate() {
            let mut holders = displays
                .iter()
                .filter(|display| display.cabinet == Some(index));
            let Some(first) = holders.clone().next() else {
                cabinet.bounds = None;
                continue;
            };
            stayed[index] = holders.any(|display| cabinet.bounds == Some(display.bounds));
            if !stayed[index] {
                cabinet.bounds = Some(first.bounds);
                self.stale = true;
            }
        }
        // Displays that show the same picture from now on share one tree.
        let find = |cabinets: &[Cabinet], bounds: Extent| {
            let there = |index: &usize| cabinets[*index].bounds == Some(bounds);
            (0..MAX_CABINETS)
                .find(|index| there(index) && stayed[*index])
                .or_else(|| (0..MAX_CABINETS).find(there))
        };
        for (display, shown) in displays.iter_mut().zip(shown) {
            if shown {
                display.cabinet = find(&self.cabinets, display.bounds);
            }
        }
        for (index, cabinet) in self.cabinets.iter_mut().enumerate() {
            if !displays
                .iter()
                .any(|display| display.cabinet == Some(index))
            {
                cabinet.bounds = None;
            }
        }

        // What is free goes to those told of last, as these are surely there.
        while let Some(free) = self.cabinets.iter().position(|c| c.bounds.is_none()) {
            let mut next: Option<usize> = None;
            for index in 0..displays.len() {
                let age = |index: usize| self.told.wrapping_sub(displays[index].told);
                let waits = shown[index] && displays[index].cabinet.is_none();
                if waits && next.is_none_or(|next| age(index) < age(next)) {
                    next = Some(index);
                }
            }
            let Some(next) = next else {
                break;
            };
            let bounds = displays[next].bounds;
            self.cabinets[free].bounds = Some(bounds);
            self.cabinets[free].tree.train();
            self.stale = true;
            for (display, shown) in displays.iter_mut().zip(shown) {
                if shown && display.bounds == bounds {
                    display.cabinet = Some(free);
                }
            }
        }
    }

    /// Reads where the windows are, all at one moment, and answers whether
    /// that is any different.
    fn look(&mut self) -> bool {
        let mut count = 0;
        let mut same = true;
        for (slot, window) in self.open.iter_mut().zip(windows()) {
            same &= *slot == window.rect;
            *slot = window.rect;
            count += 1;
        }
        let changed = !same || count != self.count || self.stale;
        self.count = count;
        self.stale = false;
        changed
    }

    fn cast(&mut self) {
        for cabinet in &mut self.cabinets {
            let Some(bounds @ [x, y, width, height]) = cabinet.bounds else {
                continue;
            };
            let (unit, origin) = easel::placing([width, height]);
            let (left, top) = (x + origin[0], y + origin[1]);
            let here = self.open[..self.count]
                .iter()
                .filter(|window| window[2] > 0.0 && window[3] > 0.0 && overlap(**window, bounds))
                .map(|&[x, y, width, height]| {
                    let top_edge = (y - top) / unit;
                    let bottom = (y + height - top) / unit;
                    // Daylight enters at the top of the display, also when
                    // the drawing begins below it.
                    [
                        (x - left) / unit,
                        top_edge.max(0.0),
                        (x + width - left) / unit,
                        bottom.max(1.0),
                    ]
                });
            self.scratch.over(here);
            if !self.scratch.same_walls(&cabinet.sky) {
                cabinet.tree.look_up();
            }
            cabinet.sky.clone_from(&self.scratch);
        }
    }

    /// Answers whether any tree still moves.
    fn step(&mut self) -> bool {
        let mut told = false;
        for event in events() {
            if let WorldEvent::DisplayLayoutChanged {
                output_id, bounds, ..
            } = event
            {
                if !told {
                    self.told = self.told.wrapping_add(1);
                    told = true;
                }
                self.note(output_id, bounds);
            }
        }
        if told {
            self.arrange();
        }
        // What the windows do meanwhile is seen in the first step after.
        if accessibility().screen_effects_off {
            return false;
        }
        if self.look() {
            self.cast();
        }
        let elapsed = (dt_ms().clamp(0.0, LONGEST_FRAME_MS) * 1_000.0 + 0.5) as u32;
        let mut contests = CONTESTS;
        let mut moves = false;
        for turn in 0..MAX_CABINETS {
            let cabinet = &mut self.cabinets[(self.first + turn) % MAX_CABINETS];
            if cabinet.bounds.is_some() {
                moves |= cabinet.tree.advance(elapsed, &cabinet.sky, &mut contests);
            }
        }
        self.first = (self.first + 1) % MAX_CABINETS;
        moves
    }
}

static WORLD: WorldCell<World> = WorldCell::new(World::new());

fn step() {
    // Under Reduce motion the host sleeps by itself and keeps this answer, so
    // that a tree still growing goes on once motion is back.
    if WORLD.with(World::step) == Some(true) {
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
    let ([x, y], [width, height]) = (viewport_origin(), viewport_size());
    let here = [x, y, width, height];
    WORLD.with(|world| {
        let mut cabinets = world.cabinets.iter();
        let cabinet = cabinets.find(|cabinet| {
            cabinet.bounds.is_some_and(|bounds| {
                let mut sides = bounds.iter().zip(here);
                sides.all(|(told, drawn)| (told - drawn).abs() <= TOLERANCE)
            })
        });
        if let Some(cabinet) = cabinet {
            let easel = Easel::new();
            glass::draw(&easel, &cabinet.sky);
            glass::planter(&easel);
            plant::draw(&easel, &cabinet.tree);
        }
    });
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
