//! Which window the person carries with the pointer, and how far: what a world
//! module bends a dragged window by.
//!
//! A window that moves without the pointer's button held on it, as one moved
//! from the keyboard or put in place by the desktop, is carried by no hand.
//!
//! A step hears what the pointer's button does and sees every window as it
//! stands. The host tells of all that moved by then as one moment, so the
//! windows are compared with how the step before left them: two that moved
//! together are never taken one after the other, and a `WindowMoved` lost to a
//! full queue leaves no gap. Only the topmost window under the press can be
//! taken up, never one another covers there.
//!
//! Keep one [`Hand`] in the world and call [`Hand::follow`] once in every
//! `world_step`. [`Swings`] keeps a [`Wobble`] for each window the hand
//! carried, until it rests.

use seeddesk_theme_sdk::{
    dt_ms, events, windows, AnonymizedWindowRect, WorldEvent, MAX_SANDBOX_WINDOWS,
};

use crate::wobble::{Wobble, WobbleTuning};

/// `[x, y, width, height]`, title bar included.
pub type Rect = [f32; 4];

/// Every window of one moment, back to front.
pub struct Desk {
    list: [AnonymizedWindowRect; MAX_SANDBOX_WINDOWS],
    count: usize,
}

impl Desk {
    const EMPTY: Self = Self {
        list: [AnonymizedWindowRect {
            id: 0,
            rect: [0.0; 4],
            focused: false,
        }; MAX_SANDBOX_WINDOWS],
        count: 0,
    };

    fn look(&mut self) {
        self.count = 0;
        for (place, window) in self.list.iter_mut().zip(windows()) {
            *place = window;
            self.count += 1;
        }
    }

    #[must_use]
    pub fn windows(&self) -> &[AnonymizedWindowRect] {
        &self.list[..self.count]
    }

    #[must_use]
    pub fn find(&self, window: u64) -> Option<Rect> {
        let mut open = self.windows().iter();
        open.find(|open| open.id == window).map(|open| open.rect)
    }

    /// The window that `at` lies on, not one that another covers there.
    fn topmost(&self, at: [f32; 2]) -> Option<u64> {
        let mut open = self.windows().iter().rev();
        open.find(|open| grip(at, open.rect).is_some())
            .map(|open| open.id)
    }
}

/// How the window in the person's hand moved in one step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Carried {
    pub window: u64,
    pub from: Rect,
    pub to: Rect,
    /// Where it is held, as a share of its width and height.
    pub grip: [f32; 2],
    /// It was taken up in this step.
    pub taken: bool,
    /// It was let go of in this step.
    pub let_go: bool,
}

pub struct Hand {
    /// The button that is down. Another one pressed meanwhile changes nothing.
    button: Option<u32>,
    /// Where it went down.
    press: [f32; 2],
    /// The window it went down on, the only one it can take up, or none on the
    /// bare desk.
    under: Option<u64>,
    pointer: [f32; 2],
    holds: Option<(u64, [f32; 2])>,
    /// Whether any windows were looked at yet.
    looked: bool,
    /// The windows of this step and of the one before, which of them is this
    /// step's taking turns: a step copies no desk but the one it looks at.
    desks: [Desk; 2],
    newer: usize,
}

fn same_size(a: Rect, b: Rect) -> bool {
    a[2] == b[2] && a[3] == b[3]
}

fn grip(at: [f32; 2], [x, y, width, height]: Rect) -> Option<[f32; 2]> {
    let grip = [(at[0] - x) / width, (at[1] - y) / height];
    grip.iter()
        .all(|along| (0.0..1.0).contains(along))
        .then_some(grip)
}

impl Default for Hand {
    fn default() -> Self {
        Self::new()
    }
}

impl Hand {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            button: None,
            press: [0.0; 2],
            under: None,
            pointer: [0.0; 2],
            holds: None,
            looked: false,
            desks: [Desk::EMPTY, Desk::EMPTY],
            newer: 0,
        }
    }

    /// Every window as this step finds it.
    #[must_use]
    pub fn now(&self) -> &Desk {
        &self.desks[self.newer]
    }

    /// Every window as the step before found it.
    #[must_use]
    pub fn before(&self) -> &Desk {
        &self.desks[1 - self.newer]
    }

    /// Takes in this step's events and windows, and answers the window in the
    /// hand, moved or not.
    pub fn follow(&mut self) -> Option<Carried> {
        let let_go = self.hear() && self.holds.is_some();
        self.newer = 1 - self.newer;
        self.desks[self.newer].look();
        if !core::mem::replace(&mut self.looked, true) {
            // Pressed before any window was known.
            self.under = self.now().topmost(self.press);
        }

        let taken = self.holds.is_none();
        if taken {
            self.holds = self.button.and_then(|_| self.taken_up());
        }
        let (window, grip) = self.holds?;
        if let_go {
            self.holds = None;
        }
        let places = self.before().find(window).zip(self.now().find(window));
        let Some((from, to)) = places.filter(|(from, to)| same_size(*from, *to)) else {
            // Resized, or gone. What is still held is taken up anew from here.
            self.holds = None;
            self.press = self.pointer;
            return None;
        };
        Some(Carried {
            window,
            from,
            to,
            grip,
            taken,
            let_go,
        })
    }

    /// Answers whether the button that was down came up.
    fn hear(&mut self) -> bool {
        let mut let_go = false;
        for event in events() {
            match event {
                WorldEvent::PointerMoved { pos, .. } => self.pointer = pos,
                WorldEvent::PointerButton {
                    button,
                    pressed: true,
                    pos,
                    ..
                } if self.button.is_none_or(|down| down == button) => {
                    if self.button.is_some() {
                        // Down already: its release was lost.
                        self.holds = None;
                    }
                    self.button = Some(button);
                    self.press = pos;
                    // The windows of the step before, as it found them.
                    self.under = self.now().topmost(pos);
                    self.pointer = pos;
                }
                WorldEvent::PointerButton {
                    button,
                    pressed: false,
                    ..
                } if self.button == Some(button) => {
                    self.button = None;
                    let_go = true;
                }
                // Events were lost, perhaps the release among them: nothing stays held until
                // a press is heard again.
                WorldEvent::OverflowResync { .. } => {
                    self.button = None;
                    self.under = None;
                    let_go |= self.holds.is_some();
                }
                _ => {}
            }
        }
        let_go
    }

    /// The window the button went down on, once it sets off.
    fn taken_up(&mut self) -> Option<(u64, [f32; 2])> {
        let window = self.under?;
        let from = self.before().find(window)?;
        let to = self.now().find(window)?;
        if !same_size(from, to) {
            // One that leaves its maximised size comes to lie under the
            // pointer, wherever the press was.
            self.press = self.pointer;
            return None;
        }
        if from == to {
            return None;
        }
        grip(self.press, from).map(|grip| (window, grip))
    }
}

/// After a gap this long between two steps, such as a locked screen, any swing
/// would be over.
const OVER_AFTER_MS: f32 = 2_000.0;

#[derive(Clone, Copy)]
struct Swinging {
    window: u64,
    /// Where it last stood: moved by other means since, it stops swinging.
    place: Rect,
    wobble: Wobble,
}

/// The windows the hand dragged, each swinging until it rests: at most `N` at
/// once, the one in the hand among them.
pub struct Swings<const N: usize> {
    hand: Hand,
    swinging: [Option<Swinging>; N],
}

impl<const N: usize> Default for Swings<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Swings<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            hand: Hand::new(),
            swinging: [None; N],
        }
    }

    /// Takes in one `world_step`, swinging by `tuning` until every part is
    /// within `still` pixels of its place ([`Wobble::settle`]). Answers whether
    /// any window still swings, which asks for the next step at once.
    pub fn step(&mut self, tuning: WobbleTuning, still: f32) -> bool {
        let elapsed = dt_ms();
        if !elapsed.is_finite() || elapsed >= OVER_AFTER_MS {
            self.clear();
        } else if elapsed > 0.0 {
            for swinging in self.swinging.iter_mut().flatten() {
                swinging.wobble.step(tuning, elapsed);
            }
        }
        if let Some(carried) = self.hand.follow() {
            self.carry(carried, tuning);
        }
        let now = self.hand.now();
        for slot in &mut self.swinging {
            let rests = slot.as_mut().is_none_or(|swinging| {
                // Closed, resized or moved by other means since.
                now.find(swinging.window) != Some(swinging.place) || swinging.wobble.settle(still)
            });
            if rests {
                *slot = None;
            }
        }
        self.swinging.iter().any(Option::is_some)
    }

    fn carry(&mut self, carried: Carried, tuning: WobbleTuning) {
        let Carried {
            window, from, to, ..
        } = carried;
        let slot = match self.find(window) {
            Some(index) => index,
            None => match self.swinging.iter().position(Option::is_none) {
                Some(free) => free,
                None => return,
            },
        };
        // One taken up again while it swings goes on swinging as it did.
        let swinging = self.swinging[slot].get_or_insert(Swinging {
            window,
            place: to,
            wobble: Wobble::held_at([to[2], to[3]], carried.grip),
        });
        swinging
            .wobble
            .pull([to[0] - from[0], to[1] - from[1]], tuning);
        swinging.place = to;
    }

    fn find(&self, window: u64) -> Option<usize> {
        self.swinging
            .iter()
            .position(|slot| slot.is_some_and(|swinging| swinging.window == window))
    }

    /// How `window` swings, while it does.
    #[must_use]
    pub fn wobble(&self, window: u64) -> Option<&Wobble> {
        let index = self.find(window)?;
        self.swinging[index]
            .as_ref()
            .map(|swinging| &swinging.wobble)
    }

    /// Every window stands flat at once.
    pub fn clear(&mut self) {
        self.swinging = [None; N];
    }
}

#[cfg(test)]
#[path = "hand_tests.rs"]
mod tests;
