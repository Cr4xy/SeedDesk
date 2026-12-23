//! Compiled `#![no_std]` WebAssembly world module for the Concertina theme.
//!
//! A window carried sideways into another folds up against it like the bellows
//! of a concertina: the panels at the edge that touches close first, and those
//! beyond the hand stay open. Drawn back, it opens again; pushed past what the
//! folds can take, it slips free. It folds only against a window that stands
//! still and that it came upon from outside.
//!
//! It draws nothing and nothing in it depends on time, so it always sleeps
//! until the next event.

#![no_std]

use seeddesk_theme_kit::accordion::{contact_accordion, Accordion, Press};
use seeddesk_theme_kit::deform_curves::{panels_on, Edge};
use seeddesk_theme_kit::hand::{Carried, Desk, Hand, Rect};
use seeddesk_theme_kit::lattice_curves::{bend, Bend};
use seeddesk_theme_sdk::{
    accessibility, set_idle, LatticeAnswer, LatticeSlot, WindowLatticeMode, WindowLatticeRequest,
    WorldCell,
};

seeddesk_theme_sdk::trap_on_panic!();

const BELLOWS: Accordion = Accordion {
    panels: 8,
    compression: 0.48,
    reach: 150.0,
    shade: 0.39,
};

/// So many pixels of the edge have to touch for the folds to close all the way.
const FIRM_TOUCH: f32 = 48.0;

/// A window stood against, and the edge of the carried one that touches it.
#[derive(Clone, Copy)]
struct Contact {
    window: u64,
    wall: Rect,
    edge: Edge,
}

impl Contact {
    /// How far a window at `rect` reaches into the wall.
    fn depth(&self, rect: Rect) -> f32 {
        match self.edge {
            Edge::Left => self.wall[0] + self.wall[2] - rect[0],
            _ => rect[0] + rect[2] - self.wall[0],
        }
    }

    /// How much of the edge of a window at `rect` lies beside the wall.
    fn overlap(&self, rect: Rect) -> f32 {
        let bottom = (self.wall[1] + self.wall[3]).min(rect[1] + rect[3]);
        bottom - self.wall[1].max(rect[1])
    }

    fn touches(&self, rect: Rect) -> bool {
        self.depth(rect) > 0.0 && self.overlap(rect) > 0.0
    }

    /// Whether the edge came upon the wall from outside, on the straight way
    /// between two places. Beside its corner it did not, even when it lies
    /// beside the wall now.
    fn enters(&self, from: Rect, to: Rect) -> bool {
        let (outside, inside) = (self.depth(from), self.depth(to));
        if outside > 0.0 || !self.touches(to) {
            return false;
        }
        let share = -outside / (inside - outside);
        let y = from[1] + share * (to[1] - from[1]);
        self.overlap([to[0], y, to[2], to[3]]) > 0.0
    }
}

/// The carried window and what it is pressed against.
#[derive(Clone, Copy)]
struct Pressed {
    window: u64,
    rect: Rect,
    /// From its left edge, as a share of its width.
    grip: f32,
    contact: Contact,
}

impl Pressed {
    fn folds(&self, size: [f32; 2], panels: u32) -> Option<impl Fn(f32, f32) -> Bend + Copy> {
        let press = Press {
            edge: self.contact.edge,
            penetration: self.contact.depth(self.rect),
            grip: self.grip,
            contact: self.contact.overlap(self.rect) / FIRM_TOUCH,
        };
        contact_accordion(size, press, Accordion { panels, ..BELLOWS })
    }
}

struct World {
    hand: Hand,
    pressed: Option<Pressed>,
}

impl World {
    fn step(&mut self) {
        let before = self.pressed.take();
        let Some(carried) = self.hand.follow().filter(|carried| !carried.let_go) else {
            return;
        };
        if lies_flat() {
            return;
        }
        let Carried { to, .. } = carried;
        let kept = before
            .filter(|pressed| pressed.window == carried.window && !carried.taken)
            .map(|pressed| pressed.contact)
            .filter(|contact| self.hand.now().find(contact.window) == Some(contact.wall))
            .filter(|contact| contact.touches(to));
        let Some(contact) =
            kept.or_else(|| come_upon(&carried, self.hand.before(), self.hand.now()))
        else {
            return;
        };
        let pressed = Pressed {
            window: carried.window,
            rect: to,
            grip: carried.grip[0],
            contact,
        };
        // Once it slipped free it has to come upon the wall anew.
        let folded = pressed.folds([to[2], to[3]], BELLOWS.panels).is_some();
        self.pressed = folded.then_some(pressed);
    }
}

/// The wall the carried window ran into first: the one it reaches into deepest.
fn come_upon(carried: &Carried, before: &Desk, now: &Desk) -> Option<Contact> {
    let Carried { from, to, .. } = *carried;
    if to[0] == from[0] {
        return None;
    }
    let edge = if to[0] > from[0] {
        Edge::Right
    } else {
        Edge::Left
    };
    let mut first: Option<Contact> = None;
    for wall in now.windows() {
        let contact = Contact {
            window: wall.id,
            wall: wall.rect,
            edge,
        };
        if wall.id != carried.window
            && contact.enters(from, to)
            && first.is_none_or(|first| contact.depth(to) > first.depth(to))
            && before.find(wall.id) == Some(wall.rect)
        {
            first = Some(contact);
        }
    }
    first
}

fn lies_flat() -> bool {
    let shown = accessibility();
    shown.reduce_motion || shown.high_contrast || shown.screen_effects_off
}

static WORLD: WorldCell<World> = WorldCell::new(World {
    hand: Hand::new(),
    pressed: None,
});
static LATTICE: LatticeSlot = LatticeSlot::new();

fn step() {
    WORLD.with(World::step);
    set_idle();
}

fn render(_output_id: u32) {}

fn bend_window(request: &WindowLatticeRequest) -> LatticeAnswer {
    let pressed = WORLD.with(|world| world.pressed).flatten();
    let folds = pressed
        .filter(|pressed| {
            request.mode == WindowLatticeMode::Drag
                && request.window_id() == pressed.window
                && !lies_flat()
        })
        .and_then(|pressed| {
            // Creases are sharp only along the lines of the grid.
            let panels = panels_on(request.cols, BELLOWS.panels);
            pressed.folds([request.width, request.height], panels)
        });
    let Some(folds) = folds else {
        return LatticeAnswer::FLAT;
    };
    LATTICE.answer(request, |lattice| {
        lattice.set_smooth(false);
        bend(lattice, folds);
    })
}

seeddesk_theme_sdk::export_world!(step: step, render: render, bend: bend_window);
