//! Compiled `#![no_std]` WebAssembly world module for a panel-bar clockwork
//! gear train coupled to window controls.
//!
//! Draws exclusively into `PanelBarSpare` chrome slots (no standalone layer),
//! reacts to `ControlStateChanged` impulses (`-1.0` hide, `1.0` show, `0.5`
//! switch), emits metallic tooth-flank and pawl synth clicks via `play_synth`,
//! manages up to eight displays with non-evicting bounds/id matching, clamps
//! pause/resume deltas to `100 ms`, and sleeps cleanly (`set_idle`) at rest.

#![no_std]

mod paint;
mod train;

use seeddesk_theme_sdk::{
    accessibility, chrome_slots, dt_ms, events, play_synth, set_idle, set_next_wake_ms,
    viewport_origin, viewport_size, ChromeSlotKind, SynthAnswer, WorldCell, WorldEvent,
};
use train::{Train, MAX_PINIONS};

seeddesk_theme_sdk::trap_on_panic!();

/// Maximum distinct displays carrying a gear train; further displays stay bare
/// without evicting the first eight.
const MAX_CABINETS: usize = 8;
/// Displays remembered (including unallocated or temporarily occluded ones).
const MAX_DISPLAYS: usize = 32;
/// Smallest display extent admitted for a cabinet.
const LEAST_DISPLAY: [f32; 2] = [200.0, 200.0];
/// Tolerance between integer display layout bounds and fractional-scale
/// viewport sizes (e.g. 150% or 175% scale).
const TOLERANCE: f32 = 2.0;
/// Maximum step delta integrated after a pause or stall, in milliseconds.
const MAX_DT_MS: f32 = 100.0;
/// Cap synth strikes sounded in a single step across displays.
const MAX_STRIKES_PER_STEP: usize = 4;

type Extent = [f32; 4];

#[derive(Clone, Copy)]
struct Display {
    id: u32,
    bounds: Extent,
    told: u32,
    has_cabinet: bool,
    cabinet: u8,
}

impl Display {
    const NONE: Self = Self {
        id: 0,
        bounds: [0.0; 4],
        told: 0,
        has_cabinet: false,
        cabinet: 0,
    };

    fn fits(&self) -> bool {
        self.bounds.iter().all(|v| v.is_finite())
            && self.bounds[2] >= LEAST_DISPLAY[0]
            && self.bounds[3] >= LEAST_DISPLAY[1]
    }

    fn cabinet_index(&self) -> Option<usize> {
        self.has_cabinet.then_some(self.cabinet as usize)
    }

    fn set_cabinet(&mut self, index: Option<usize>) {
        match index {
            Some(idx) => {
                self.has_cabinet = true;
                self.cabinet = idx as u8;
            }
            None => {
                self.has_cabinet = false;
                self.cabinet = 0;
            }
        }
    }

    /// True when this display now stands where `other` stood.
    fn replaces(&self, other: &Self) -> bool {
        self.fits()
            && self.told != other.told
            && self.told.wrapping_sub(other.told) < u32::MAX / 2
            && self.bounds != other.bounds
            && overlap(self.bounds, other.bounds)
    }
}

#[derive(Clone, Copy)]
struct Cabinet {
    occupied: bool,
    bounds: Extent,
    order: [u64; MAX_PINIONS],
    order_len: u8,
    order_known: bool,
    has_slot_active: bool,
    last_slot_active: u8,
    train: Train,
}

impl Cabinet {
    const FREE: Self = Self {
        occupied: false,
        bounds: [0.0; 4],
        order: [0; MAX_PINIONS],
        order_len: 0,
        order_known: false,
        has_slot_active: false,
        last_slot_active: 0,
        train: Train::IDLE,
    };

    fn find_control(&self, control_id: u64) -> Option<usize> {
        let len = (self.order_len as usize).min(MAX_PINIONS);
        self.order[..len].iter().position(|&id| id == control_id)
    }

    fn note_provisional(&mut self, control_id: u64) -> Option<usize> {
        if let Some(at) = self.find_control(control_id) {
            return Some(at);
        }
        let len = self.order_len as usize;
        if len >= MAX_PINIONS {
            return None;
        }
        self.order[len] = control_id;
        self.order_len = (len + 1) as u8;
        Some(len)
    }
}

struct World {
    displays: [Display; MAX_DISPLAYS],
    known: usize,
    told: u32,
    cabinets: [Cabinet; MAX_CABINETS],
}

fn overlap(a: Extent, b: Extent) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

fn bounds_match(a: Extent, b: Extent) -> bool {
    (a[0] - b[0]).abs() <= TOLERANCE
        && (a[1] - b[1]).abs() <= TOLERANCE
        && (a[2] - b[2]).abs() <= TOLERANCE
        && (a[3] - b[3]).abs() <= TOLERANCE
}

impl World {
    const fn new() -> Self {
        Self {
            displays: [Display::NONE; MAX_DISPLAYS],
            known: 0,
            told: 0,
            cabinets: [Cabinet::FREE; MAX_CABINETS],
        }
    }

    fn note_display(&mut self, id: u32, bounds: Extent) {
        if !bounds.iter().all(|v| v.is_finite()) {
            return;
        }
        let told = self.told;
        let known = &mut self.displays[..self.known];
        if let Some(display) = known.iter_mut().find(|d| d.id == id) {
            (display.bounds, display.told) = (bounds, told);
            return;
        }
        let place = if self.known < MAX_DISPLAYS {
            self.known += 1;
            self.known - 1
        } else {
            let displays = &self.displays;
            let worth_least = |&index: &usize| {
                let d = displays[index];
                let cab = d.cabinet_index();
                let holders = displays
                    .iter()
                    .filter(|other| other.cabinet_index() == cab)
                    .count();
                let shares = cab.is_none() || holders > 1;
                (shares, cab.is_none(), told.wrapping_sub(d.told))
            };
            (0..MAX_DISPLAYS).max_by_key(worth_least).unwrap_or(0)
        };
        self.displays[place] = Display {
            id,
            bounds,
            told,
            has_cabinet: false,
            cabinet: 0,
        };
    }

    /// Reassigns cabinets using non-evicting bounds/id matching: displays
    /// sharing identical bounds share one cabinet; newly plugged displays
    /// replacing a gone display inherit its cabinet; displays past eight stay
    /// bare without evicting any active cabinet.
    fn arrange(&mut self) {
        let displays = &mut self.displays[..self.known];
        let mut shown = [false; MAX_DISPLAYS];
        let mut newest: [usize; MAX_DISPLAYS] = core::array::from_fn(|index| index);
        let newest = &mut newest[..displays.len()];
        for i in 1..newest.len() {
            let cur = newest[i];
            let cur_age = self.told.wrapping_sub(displays[cur].told);
            let mut j = i;
            while j > 0 && self.told.wrapping_sub(displays[newest[j - 1]].told) > cur_age {
                newest[j] = newest[j - 1];
                j -= 1;
            }
            newest[j] = cur;
        }
        for &index in newest.iter() {
            let display = displays[index];
            let hidden = displays
                .iter()
                .zip(shown)
                .any(|(other, is_shown)| is_shown && other.replaces(&display));
            shown[index] = display.fits() && !hidden;
        }

        // A display taking over the space of a gone display inherits its cabinet.
        for index in 0..displays.len() {
            let display = displays[index];
            if !shown[index] || display.has_cabinet {
                continue;
            }
            let gone = (0..displays.len()).find(|&other| {
                let cab = displays[other].cabinet_index();
                let taken = (0..displays.len())
                    .any(|holder| shown[holder] && displays[holder].cabinet_index() == cab);
                !shown[other] && cab.is_some() && !taken && display.replaces(&displays[other])
            });
            if let Some(gone) = gone {
                let inherited = displays[gone].cabinet_index();
                displays[gone].set_cabinet(None);
                displays[index].set_cabinet(inherited);
            }
        }
        for (display, is_shown) in displays.iter_mut().zip(shown) {
            if !is_shown {
                display.set_cabinet(None);
            }
        }

        // Keep cabinets attached to their surviving holders (preferring one that stayed).
        let mut stayed = [false; MAX_CABINETS];
        for (index, cabinet) in self.cabinets.iter_mut().enumerate() {
            let mut holders = displays
                .iter()
                .filter(|display| display.cabinet_index() == Some(index));
            let Some(first) = holders.clone().next() else {
                *cabinet = Cabinet::FREE;
                continue;
            };
            stayed[index] =
                cabinet.occupied && holders.any(|display| cabinet.bounds == display.bounds);
            if !stayed[index] {
                cabinet.occupied = true;
                cabinet.bounds = first.bounds;
            }
        }

        // Mirrored displays share one cabinet.
        let find_existing = |cabinets: &[Cabinet], bounds: Extent| {
            let matches =
                |index: &usize| cabinets[*index].occupied && cabinets[*index].bounds == bounds;
            (0..MAX_CABINETS)
                .find(|index| matches(index) && stayed[*index])
                .or_else(|| (0..MAX_CABINETS).find(matches))
        };
        for (display, is_shown) in displays.iter_mut().zip(shown) {
            if is_shown {
                let target = find_existing(&self.cabinets, display.bounds);
                display.set_cabinet(target);
            }
        }
        for (index, cabinet) in self.cabinets.iter_mut().enumerate() {
            if !displays
                .iter()
                .any(|display| display.cabinet_index() == Some(index))
            {
                *cabinet = Cabinet::FREE;
            }
        }

        // Assign free cabinets to the newest unassigned shown displays.
        while let Some(free) = self.cabinets.iter().position(|c| !c.occupied) {
            let mut next: Option<usize> = None;
            for index in 0..displays.len() {
                let age = |i: usize| self.told.wrapping_sub(displays[i].told);
                let waits = shown[index] && !displays[index].has_cabinet;
                if waits && next.is_none_or(|best| age(index) < age(best)) {
                    next = Some(index);
                }
            }
            let Some(next) = next else {
                break;
            };
            let bounds = displays[next].bounds;
            self.cabinets[free] = Cabinet::FREE;
            self.cabinets[free].occupied = true;
            self.cabinets[free].bounds = bounds;
            for (display, is_shown) in displays.iter_mut().zip(shown) {
                if is_shown && display.bounds == bounds {
                    display.set_cabinet(Some(free));
                }
            }
        }
    }

    fn handle_control(&mut self, control_id: u64, value: f32) {
        if control_id == 0 || !value.is_finite() {
            return;
        }
        if self.known == 0 {
            if let Some(at) = self.cabinets[0].note_provisional(control_id) {
                self.cabinets[0].train.drive(at, value);
            }
            return;
        }
        let mut matched = false;
        for cabinet in &mut self.cabinets {
            if !cabinet.occupied {
                continue;
            }
            if let Some(at) = cabinet.find_control(control_id) {
                cabinet.train.drive(at, value);
                matched = true;
            }
        }
        if !matched {
            if let Some(cabinet) = self
                .cabinets
                .iter_mut()
                .find(|c| c.occupied && !c.order_known)
            {
                if let Some(at) = cabinet.note_provisional(control_id) {
                    cabinet.train.drive(at, value);
                }
            }
        }
    }

    /// Steps every active gear train and plays mechanical strike audio.
    /// Returns whether any train is still moving.
    fn step(&mut self) -> bool {
        let shown = accessibility();
        let allow_controls =
            !(shown.reduce_motion || shown.high_contrast || shown.screen_effects_off);

        // Apply layout changes first so newly arrived/moved displays settle before
        // stepping and control matching, and buffer control impulses so already-moving
        // trains advance up to `now` before receiving a fresh impulse (an idle train
        // waking after a long pause therefore never eats stale `dt_ms` on its first click).
        let mut told = false;
        let mut pending_controls = [(0u64, 0.0f32); 32];
        let mut pending_count = 0usize;
        for event in events() {
            match event {
                WorldEvent::DisplayLayoutChanged {
                    output_id, bounds, ..
                } => {
                    if !told {
                        self.told = self.told.wrapping_add(1);
                        told = true;
                    }
                    self.note_display(output_id, bounds);
                }
                WorldEvent::ControlStateChanged { control_id, value } => {
                    if allow_controls && pending_count < pending_controls.len() {
                        pending_controls[pending_count] = (control_id, value);
                        pending_count += 1;
                    }
                }
                _ => {}
            }
        }
        if told {
            self.arrange();
        }
        if shown.screen_effects_off || shown.high_contrast {
            return false;
        }

        let raw_dt = dt_ms();
        let clamped_dt = if raw_dt.is_finite() && raw_dt > 0.0 {
            raw_dt.min(MAX_DT_MS)
        } else {
            0.0
        };
        let allow_sound = allow_controls && (!raw_dt.is_finite() || raw_dt <= MAX_DT_MS);
        let elapsed_us = (f64::from(clamped_dt) * 1_000.0 + 0.5) as u64;

        let mut strikes_emitted = 0usize;
        let standalone = self.known == 0;
        if !shown.reduce_motion {
            for (idx, cabinet) in self.cabinets.iter_mut().enumerate() {
                if !cabinet.occupied && !(standalone && idx == 0) {
                    continue;
                }
                if let Some(strike) = cabinet.train.advance(elapsed_us, allow_sound) {
                    if strikes_emitted < MAX_STRIKES_PER_STEP {
                        let [body, click] = strike.voices();
                        if play_synth(&body) == SynthAnswer::Playing {
                            let _ = play_synth(&click);
                            strikes_emitted += 1;
                        }
                    }
                }
            }
        }

        for &(control_id, value) in &pending_controls[..pending_count] {
            self.handle_control(control_id, value);
        }

        let mut any_moving = false;
        for (idx, cabinet) in self.cabinets.iter().enumerate() {
            if !cabinet.occupied && !(standalone && idx == 0) {
                continue;
            }
            any_moving |= cabinet.train.moving();
        }
        any_moving
    }

    fn cabinet_for_viewport(&mut self, viewport: Extent) -> Option<&mut Cabinet> {
        if self.known == 0 {
            return Some(&mut self.cabinets[0]);
        }
        self.cabinets
            .iter_mut()
            .find(|cabinet| cabinet.occupied && bounds_match(cabinet.bounds, viewport))
    }

    fn render(&mut self) {
        let shown = accessibility();
        if shown.reduce_motion || shown.high_contrast || shown.screen_effects_off {
            return;
        }
        let [ox, oy] = viewport_origin();
        let [vw, vh] = viewport_size();
        if !ox.is_finite() || !oy.is_finite() || !vw.is_finite() || !vh.is_finite() {
            return;
        }
        let Some(cabinet) = self.cabinet_for_viewport([ox, oy, vw, vh]) else {
            return;
        };

        for slot in chrome_slots() {
            if slot.kind != ChromeSlotKind::PanelBarSpare {
                continue;
            }
            let count = (slot.control_count as usize).min(MAX_PINIONS);
            if count == 0 {
                break;
            }
            let mut new_order = [0u64; MAX_PINIONS];
            for (i, dst) in new_order.iter_mut().enumerate().take(count) {
                *dst = slot.control(i as u32).unwrap_or(0);
            }
            let slot_active = slot
                .active_control
                .map(|a| a as usize)
                .filter(|&a| a < count);
            if !cabinet.order_known {
                cabinet.order = new_order;
                cabinet.order_len = count as u8;
                cabinet.order_known = true;
                if let Some(active) = slot_active {
                    cabinet.has_slot_active = true;
                    cabinet.last_slot_active = active as u8;
                    if !cabinet.train.moving() {
                        cabinet.train.set_active(active);
                    }
                }
            } else {
                let same_order = cabinet.order_len as usize == count
                    && cabinet.order[..count] == new_order[..count];
                if !same_order {
                    cabinet.order = new_order;
                    cabinet.order_len = count as u8;
                    let active = slot_active.unwrap_or(0);
                    cabinet.has_slot_active = slot_active.is_some();
                    cabinet.last_slot_active = active as u8;
                    cabinet.train.set_active(active);
                } else if let Some(active) = slot_active {
                    if !cabinet.has_slot_active || cabinet.last_slot_active as usize != active {
                        cabinet.has_slot_active = true;
                        cabinet.last_slot_active = active as u8;
                        cabinet.train.set_active(active);
                    }
                }
            }
            let active_idx = cabinet.train.active().min(count - 1);
            paint::draw_slot(&slot, &cabinet.train, count, active_idx);
            break;
        }
    }
}

static WORLD: WorldCell<World> = WorldCell::new(World::new());

fn step() {
    if WORLD.with(World::step) == Some(true) {
        set_next_wake_ms(0);
    } else {
        set_idle();
    }
}

fn render(_output_id: u32) {
    WORLD.with(World::render);
}

seeddesk_theme_sdk::export_world!(step: step, render: render);
