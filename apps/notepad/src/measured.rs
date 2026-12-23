//! The window's app beside whether its last layout still shows what it holds.
use std::ops::{Deref, DerefMut};

use crate::app::App;

/// Laying a window out again costs as much as drawing a good part of it, and every key asks for
/// where things are several times. Nothing has moved unless something reached the app, so taking
/// it to change it is what makes the layout stale; what only reads it, or says through
/// [`App::redraw`] whether it changed anything, goes through [`Measured::quietly`].
pub struct Measured {
    app: App,
    stale: bool,
}

impl Measured {
    pub fn new(app: App) -> Self {
        Self { app, stale: true }
    }

    pub fn stale(&self) -> bool {
        self.stale
    }

    /// The layout shows the app as it is now, unless laying it out moved something it is laid
    /// out from: then the next measure settles that.
    pub fn laid_out(&mut self, settled: bool) {
        self.stale = !settled;
    }

    /// The app for something that moves nothing in the window.
    pub fn unmoved(&mut self) -> &mut App {
        &mut self.app
    }

    /// Run what asks for a redraw exactly when it changed something the window shows.
    pub fn quietly<T>(&mut self, act: impl FnOnce(&mut App) -> T) -> T {
        let asked = std::mem::take(&mut self.app.redraw);
        let answer = act(&mut self.app);
        self.stale |= self.app.redraw;
        self.app.redraw |= asked;
        answer
    }

    /// [`Measured::quietly`] for what scrolls the text without asking for a redraw of its own.
    pub fn scrolling<T>(&mut self, act: impl FnOnce(&mut App) -> T) -> T {
        let before = self.app.scrolled_to();
        let answer = self.quietly(act);
        self.stale |= self.app.scrolled_to() != before;
        answer
    }
}

impl Deref for Measured {
    type Target = App;
    fn deref(&self) -> &App {
        &self.app
    }
}

impl DerefMut for Measured {
    fn deref_mut(&mut self) -> &mut App {
        self.stale = true;
        &mut self.app
    }
}
