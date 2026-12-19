//! Controls ease faces on the window's behaviour clock during drawing(); owes_a_frame() requests
//! frames until arrival.
//! Under reduced motion, non-easing themes, or off-frame worker draft draws, Painter::settle
//! returns the raw look immediately and remembers nothing.

use seeddesk_ui::appearance::motion::Faces;
use seeddesk_ui::appearance::skin::{Area, Kind, Look, State};
use std::cell::{Cell, RefCell};
use std::time::Instant;

thread_local! {
    static DRAWING_AT: Cell<Option<u64>> = const { Cell::new(None) };
    static EPOCH: Cell<Option<Instant>> = const { Cell::new(None) };
    static FACES: RefCell<Faces> = RefCell::new(Faces::new());
    static OWED: Cell<bool> = const { Cell::new(false) };
}

fn micros(at: Instant) -> u64 {
    let epoch = EPOCH.with(|epoch| {
        let start = epoch.get().unwrap_or(at);
        epoch.set(Some(start));
        start
    });
    u64::try_from(at.saturating_duration_since(epoch).as_micros()).unwrap_or(u64::MAX)
}

pub fn drawing<T>(now: Instant, draw: impl FnOnce() -> T) -> T {
    let at = micros(now);
    let outer = DRAWING_AT.with(|drawing| drawing.replace(Some(at)));
    let drawn = draw();
    DRAWING_AT.with(|drawing| drawing.set(outer));
    let owed = FACES.with(|faces| faces.borrow().next_frame(at).is_some());
    OWED.with(|cell| cell.set(owed));
    drawn
}

pub fn settle(kind: Kind, area: Area, look: &Look, state: State) -> Look {
    let Some(at) = DRAWING_AT.with(Cell::get) else {
        return *look;
    };
    FACES.with(|faces| faces.borrow_mut().settle(kind, area, look, state, at))
}

/// Whether the last frame left a face on its way, so the window owes the
/// next one — including the frame that shows it arrived.
pub fn owes_a_frame() -> bool {
    OWED.with(Cell::get)
}

#[cfg(test)]
mod tests;
