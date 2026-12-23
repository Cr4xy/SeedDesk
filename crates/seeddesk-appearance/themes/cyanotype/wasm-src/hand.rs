//! Which window the person carries.
//!
//! A window is carried while a pointer button is down and it, the focused
//! window, moves at its size: that is how a drag looks to a world. The carry
//! ends when the button comes up, when the window changes its size or closes,
//! and when the host lost what happened meanwhile. Until it moves a press
//! carries nothing, so a click is no carry.

use seeddesk_theme_sdk::{AnonymizedWindowRect, WorldEvent, MAX_SANDBOX_WINDOWS};

use crate::print::Carry;

/// What became of the carry, told at the moment it happened.
pub enum Change {
    /// The carried window stands at `rect`, `[x, y, width, height]`.
    Carried {
        carry: Carry,
        rect: [f32; 4],
        at: f64,
    },
    /// Nothing is carried any longer.
    Lifted { at: f64 },
}

fn size([_, _, width, height]: [f32; 4]) -> [u32; 2] {
    [width.to_bits(), height.to_bits()]
}

pub struct Hand {
    /// The button held down, if any, and how many presses there were.
    button: Option<u32>,
    presses: u32,
    carry: Option<Carry>,
    /// Every window as last told of.
    known: [(u64, [f32; 4]); MAX_SANDBOX_WINDOWS],
    count: usize,
}

impl Hand {
    pub const fn new() -> Self {
        Self {
            button: None,
            presses: 0,
            carry: None,
            known: [(0, [0.0; 4]); MAX_SANDBOX_WINDOWS],
            count: 0,
        }
    }

    pub fn carry(&self) -> Option<Carry> {
        self.carry
    }

    fn known(&self, id: u64) -> Option<[f32; 4]> {
        let known = self.known[..self.count].iter();
        known
            .into_iter()
            .find(|(at, _)| *at == id)
            .map(|(_, rect)| *rect)
    }

    fn know(&mut self, id: u64, rect: [f32; 4]) {
        if let Some(slot) = self.known[..self.count]
            .iter_mut()
            .find(|(at, _)| *at == id)
        {
            slot.1 = rect;
        } else if self.count < MAX_SANDBOX_WINDOWS {
            self.known[self.count] = (id, rect);
            self.count += 1;
        }
    }

    fn lift(&mut self, at: f64) -> Option<Change> {
        self.carry.take().map(|_| Change::Lifted { at })
    }

    /// Takes in one event, `focused` being the window that has the focus now,
    /// and answers what became of the carry.
    pub fn hear(&mut self, event: WorldEvent, focused: Option<u64>, now: f64) -> Option<Change> {
        match event {
            WorldEvent::PointerButton {
                button,
                pressed: true,
                ..
            } => {
                if self.button.is_none() {
                    self.button = Some(button);
                    self.presses = self.presses.wrapping_add(1);
                }
                None
            }
            WorldEvent::PointerButton {
                button,
                timestamp_ms,
                ..
            } => {
                if self.button != Some(button) {
                    return None;
                }
                self.button = None;
                self.lift(timestamp_ms)
            }
            WorldEvent::WindowMoved {
                window_id,
                rect,
                timestamp_ms,
                ..
            } => {
                let before = self.known(window_id);
                self.know(window_id, rect);
                let carried = self.carry.filter(|carry| carry.window == window_id);
                if let Some(carry) = carried {
                    if carry.size != size(rect) {
                        return self.lift(timestamp_ms);
                    }
                    return Some(Change::Carried {
                        carry,
                        rect,
                        at: timestamp_ms,
                    });
                }
                let taken = self.button.is_some()
                    && focused == Some(window_id)
                    && before.is_some_and(|before| size(before) == size(rect));
                if !taken {
                    return None;
                }
                let carry = Carry {
                    window: window_id,
                    press: self.presses,
                    size: size(rect),
                };
                self.carry = Some(carry);
                Some(Change::Carried {
                    carry,
                    rect,
                    at: timestamp_ms,
                })
            }
            WorldEvent::WindowOpened {
                window_id, rect, ..
            } => {
                self.know(window_id, rect);
                None
            }
            WorldEvent::WindowClosed {
                window_id,
                timestamp_ms,
            } => {
                if self.carry.is_some_and(|carry| carry.window == window_id) {
                    return self.lift(timestamp_ms);
                }
                None
            }
            // The way the window took meanwhile is lost.
            WorldEvent::OverflowResync { .. } => self.lift(now),
            _ => None,
        }
    }

    /// Takes the windows as they stand at the end of a step.
    pub fn settle(&mut self, windows: &[AnonymizedWindowRect]) {
        self.count = 0;
        for window in windows.iter().take(MAX_SANDBOX_WINDOWS) {
            self.known[self.count] = (window.id, window.rect);
            self.count += 1;
        }
        // A carried window no longer there was closed unseen.
        if let Some(carry) = self.carry {
            if !windows.iter().any(|window| window.id == carry.window) {
                self.carry = None;
            }
        }
    }

    /// Forgets the carry, as when nothing may be shown.
    pub fn drop_carry(&mut self) {
        self.carry = None;
    }
}
