//! Tracks pointer presses and focus via shared ButtonInteraction and MovedControls ("Stable
//! interaction targets" in DESIGN_PHILOSOPHY.md).
//! Windows with their own press grab keep it and answer crate::Host::state from it instead.

use std::time::{Duration, Instant};

use seeddesk_app_drawing::geom::Rect;
use seeddesk_ui::moved_controls::MovedControls;
use seeddesk_ui::{ButtonInteraction, ButtonState};

use crate::tree::Tree;

#[derive(Clone, Debug)]
pub struct Controls<K> {
    buttons: ButtonInteraction<K>,
    moved: MovedControls<K, Rect, u64>,
    focus: Option<K>,
    pointer: Option<(f64, f64)>,
}

impl<K> Default for Controls<K> {
    fn default() -> Self {
        Self {
            buttons: ButtonInteraction::default(),
            moved: MovedControls::default(),
            focus: None,
            pointer: None,
        }
    }
}

impl<K: Copy + Eq> Controls<K> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Update tracked targets after layout; keep cause constant for user-driven changes and bump it
    /// on external shifts to suppress targets briefly.
    pub fn observe(&mut self, tree: &Tree<K>, cause: u64, now: Instant) {
        self.moved.observe(cause, tree.targets(), now);
    }

    pub fn pointer_moved(&mut self, tree: &Tree<K>, x: f64, y: f64, now: Instant) -> bool {
        let before = self.hovered(tree, now);
        self.pointer = Some((x, y));
        before != self.hovered(tree, now)
    }

    pub fn pointer_left(&mut self) -> bool {
        let pointed = self.pointer.take().is_some();
        self.buttons.cancel() || pointed
    }

    /// What the pointer is over and could press now: nothing over a control
    /// still settling after a move, so input there never falls through.
    #[must_use]
    pub fn hovered(&self, tree: &Tree<K>, now: Instant) -> Option<K> {
        let (x, y) = self.pointer?;
        if self.moved.blocked_at(now, |area| area.holds(x, y)) {
            return None;
        }
        tree.hit(x, y)
    }

    /// A primary press at the pointer. Answers what it took hold of: a
    /// control focuses and is armed; a settling one takes the press and does
    /// nothing.
    pub fn press(&mut self, tree: &Tree<K>, now: Instant) -> Option<K> {
        let target = self.hovered(tree, now);
        self.buttons.press(target);
        self.moved.press(target.as_ref(), now);
        if let Some(key) = target {
            if tree.focus_order().contains(&key) {
                self.focus = Some(key);
            }
        }
        target
    }

    /// The primary press ended at the pointer. Answers the control it
    /// activates: only the one pressed, only if the release is on it, and
    /// only if it neither moved nor was settling meanwhile.
    pub fn release(&mut self, tree: &Tree<K>, now: Instant) -> Option<K> {
        let target = self.hovered(tree, now);
        let armed = self.buttons.release(target.as_ref());
        let settled = target.is_some_and(|key| self.moved.release(&key, now));
        armed.filter(|_| settled)
    }

    pub fn cancel(&mut self) -> bool {
        self.buttons.cancel()
    }

    #[must_use]
    pub fn armed(&self) -> Option<&K> {
        self.buttons.armed()
    }

    #[must_use]
    pub fn state(&self, tree: &Tree<K>, key: &K, enabled: bool, now: Instant) -> ButtonState {
        let usable = enabled && self.moved.enabled(key, now);
        self.buttons
            .state(key, self.hovered(tree, now).as_ref(), usable)
    }

    #[must_use]
    pub const fn focused(&self) -> Option<&K> {
        self.focus.as_ref()
    }

    pub fn focus(&mut self, key: Option<K>) {
        self.focus = key;
    }

    pub fn step_focus(
        &mut self,
        tree: &Tree<K>,
        forward: bool,
        usable: impl Fn(&K) -> bool,
    ) -> bool {
        let next = tree.next_focus(self.focus.as_ref(), forward, usable);
        let moved = next != self.focus;
        self.focus = next;
        moved
    }

    /// How long until a settling control becomes usable: merge it into the
    /// window's next wake rather than polling.
    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.moved.wait(now)
    }

    /// On that wake: answers whether a control became usable and the window
    /// should be drawn again.
    pub fn expire(&mut self, now: Instant) -> bool {
        self.moved.expire(now)
    }
}
