//! A control's face easing as the pointer comes onto it or presses it, in an
//! app's windows, on the theme's motion.
//!
//! Every shared widget hands its plate to its kind's skin, and the skin asks
//! the canvas for the look to draw it in ([`Painter::settle`]). While the
//! shell paints a window ([`painting`]) the canvas answers out of that
//! window's [`Faces`], at the moment the shell is drawing — the desk's clock,
//! which a test window moves by hand — so the face of a control the pointer
//! has just come onto is part of the way from the face it showed before.
//! After the paint, a window whose faces are still easing names the boxes to
//! draw again and when ([`due`], [`wait`]); one with nothing easing asks for
//! nothing, so an app at rest costs nothing more than it did. Under
//! reduced motion, and under a theme that eases nothing, every face shows at
//! once and nothing is remembered.
//!
//! [`Painter::settle`]: seeddesk_ui::appearance::skin::Painter::settle

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use seeddesk_ui::appearance::motion::Faces;
use seeddesk_ui::appearance::skin::{Area, Kind, Look, State};

use crate::geom::Rect;
use seeddesk_app_ui::window::WindowId;

struct Window {
    id: WindowId,
    faces: Faces,
    /// The boxes still easing when the window was last painted, and the
    /// moment their next frame is due.
    again: Option<(Instant, Vec<Rect>)>,
}

thread_local! {
    static DRAWING_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    static PAINTING: Cell<Option<(WindowId, Instant)>> = const { Cell::new(None) };
    static EPOCH: Cell<Option<Instant>> = const { Cell::new(None) };
    static WINDOWS: RefCell<Vec<Window>> = const { RefCell::new(Vec::new()) };
}

fn micros(at: Instant) -> u64 {
    let epoch = EPOCH.with(|epoch| {
        let start = epoch.get().unwrap_or(at);
        epoch.set(Some(start));
        start
    });
    u64::try_from(at.saturating_duration_since(epoch).as_micros()).unwrap_or(u64::MAX)
}

pub fn drawing_at(now: Instant) {
    DRAWING_AT.with(|at| at.set(Some(now)));
}

pub fn painting<T>(window: WindowId, paint: impl FnOnce() -> T) -> T {
    let Some(now) = DRAWING_AT.with(Cell::get) else {
        return paint();
    };
    let at = micros(now);
    let outer = PAINTING.with(|painting| painting.replace(Some((window, now))));
    let painted = paint();
    PAINTING.with(|painting| painting.set(outer));
    WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        if let Some(entry) = windows.iter_mut().find(|entry| entry.id == window) {
            entry.again = entry.faces.next_frame(at).map(|next| {
                let areas = entry
                    .faces
                    .easing_areas(at)
                    .map(|area| Rect::new(area.x, area.y, area.width, area.height))
                    .collect();
                (now + Duration::from_micros(next), areas)
            });
        }
    });
    painted
}

pub fn settle(kind: Kind, area: Area, look: &Look, state: State) -> Look {
    let Some((window, now)) = PAINTING.with(Cell::get) else {
        return *look;
    };
    let at = micros(now);
    WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        let index = match windows.iter().position(|entry| entry.id == window) {
            Some(index) => index,
            None => {
                windows.push(Window {
                    id: window,
                    faces: Faces::new(),
                    again: None,
                });
                windows.len() - 1
            }
        };
        windows[index].faces.settle(kind, area, look, state, at)
    })
}

/// The boxes of `window` to draw again at `now`, because a face in them is
/// still easing or has just finished: nothing before their frame is due.
pub fn due(window: WindowId, now: Instant) -> Vec<Rect> {
    WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        let Some(entry) = windows.iter_mut().find(|entry| entry.id == window) else {
            return Vec::new();
        };
        match &entry.again {
            Some((at, _)) if *at <= now => {
                entry.again.take().map_or_else(Vec::new, |again| again.1)
            }
            _ => Vec::new(),
        }
    })
}

pub fn wait(now: Instant) -> Option<Duration> {
    WINDOWS.with(|windows| {
        windows
            .borrow()
            .iter()
            .filter_map(|entry| entry.again.as_ref())
            .map(|(at, _)| at.saturating_duration_since(now))
            .min()
    })
}

/// Forgets a window that has closed.
pub fn window_closed(window: WindowId) {
    WINDOWS.with(|windows| windows.borrow_mut().retain(|entry| entry.id != window));
}
