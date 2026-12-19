//! Captures all visible lines in draw order during the whole-frame walk (planning pass or GPU scene
//! build) via draw_emphasized_text for pointer selection/copy (ShownText). Also tracks occluding
//! opaque boxes (cover) and full un-truncated strings (fitted).

use super::DeviceRect;
use seeddesk_ui::shown_text::{Area, ShownLine};
use seeddesk_ui::text_layout::LineLayout;
use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum Drawn {
    Line(ShownLine),
    Cover(Area),
}

#[derive(Clone, Debug, Default)]
pub struct Recorded {
    pub drawn: Vec<Drawn>,
}

impl Recorded {
    pub fn lines(&self) -> impl Iterator<Item = &ShownLine> {
        self.drawn.iter().filter_map(|drawn| match drawn {
            Drawn::Line(line) => Some(line),
            Drawn::Cover(_) => None,
        })
    }
}

/// How many shortened values one walk remembers. A frame shortens far fewer
/// than this; the bound keeps a pathological view from growing it.
const MAX_FITTED: usize = 4096;

struct Recording {
    drawn: Vec<Drawn>,
    /// The lines recorded so far, so a line drawn twice in one place — its
    /// shadow, or the same text drawn again over its own background — is
    /// recorded once.
    keys: HashSet<u64>,
    /// Shortened values and the whole value each stands for, newest last.
    fitted: Vec<(String, Arc<str>)>,
}

/// A cover thinner than this, in logical pixels, is a rule — an underline,
/// a strike through a run, a divider — rather than something laid over text.
const THINNEST_COVER: f32 = 3.0;

thread_local! {
    static RECORDING: RefCell<Option<Recording>> = const { RefCell::new(None) };
    static HIGHLIGHTS: RefCell<Vec<(u64, Range<usize>)>> = const { RefCell::new(Vec::new()) };
}

pub fn recording<T>(
    highlights: Vec<(u64, Range<usize>)>,
    paint: impl FnOnce() -> T,
) -> (T, Recorded) {
    let outer = RECORDING.with(|recording| {
        recording.replace(Some(Recording {
            drawn: Vec::new(),
            keys: HashSet::new(),
            fitted: Vec::new(),
        }))
    });
    let result = highlighting(highlights, paint);
    let recorded = RECORDING.with(|recording| recording.replace(outer));
    let drawn = recorded
        .map(|recording| recording.drawn)
        .unwrap_or_default();
    (result, Recorded { drawn })
}

/// Run `paint` laying `highlights` (a line's identity and its selected
/// bytes) behind the lines they name, without recording anything: the passes
/// that paint a frame its planning pass already recorded.
pub fn highlighting<T>(highlights: Vec<(u64, Range<usize>)>, paint: impl FnOnce() -> T) -> T {
    let outer = HIGHLIGHTS.with(|current| current.replace(highlights));
    let result = paint();
    HIGHLIGHTS.with(|current| current.replace(outer));
    result
}

pub fn fitted(shown: &str, whole: &str) {
    if shown == whole {
        return;
    }
    RECORDING.with(|recording| {
        if let Some(recording) = recording.borrow_mut().as_mut() {
            if recording.fitted.len() >= MAX_FITTED {
                recording.fitted.remove(0);
            }
            recording.fitted.push((shown.to_owned(), whole.into()));
        }
    });
}

/// Something opaque was drawn over `bounds`, already in the buffer's own
/// pixels and cut to what can be seen.
pub fn cover(bounds: DeviceRect, scale: f32) {
    let thinnest = (THINNEST_COVER * scale).round() as i32;
    if bounds.width() < thinnest || bounds.height() < thinnest {
        return;
    }
    RECORDING.with(|recording| {
        if let Some(recording) = recording.borrow_mut().as_mut() {
            recording.drawn.push(Drawn::Cover(Area::new(
                bounds.left,
                bounds.top,
                bounds.width(),
                bounds.height(),
            )));
        }
    });
}

/// Records a line positioned at (left, baseline) in clipped buffer pixels (at scale px/layout-unit)
/// when recording, and returns its selection highlight box in buffer pixels if highlighted.
pub fn line(
    text: &str,
    layout: &Arc<LineLayout>,
    (left, baseline): (f32, f32),
    scale: f32,
    clip: DeviceRect,
) -> Vec<Area> {
    let recording = RECORDING.with(|recording| recording.borrow().is_some());
    let highlighted = HIGHLIGHTS.with(|highlights| !highlights.borrow().is_empty());
    if (!recording && !highlighted) || text.is_empty() || clip.is_empty() {
        return Vec::new();
    }
    let mut shown = ShownLine {
        layout: Arc::clone(layout),
        text: text.into(),
        whole: None,
        left: left.round(),
        baseline: baseline.round(),
        scale,
        clip: Area::new(clip.left, clip.top, clip.width(), clip.height()),
        control: false,
        group: 0,
    };
    if shown.bounds().is_empty() {
        return Vec::new();
    }
    let key = shown.key();
    let areas = HIGHLIGHTS.with(|highlights| {
        highlights
            .borrow()
            .iter()
            .filter(|(line, _)| *line == key)
            .flat_map(|(_, range)| shown.rectangles(range.clone()))
            .collect()
    });
    RECORDING.with(|recording| {
        if let Some(recording) = recording.borrow_mut().as_mut() {
            if recording.keys.insert(key) {
                shown.whole = recording
                    .fitted
                    .iter()
                    .rev()
                    .find(|(fitted, _)| fitted == text)
                    .map(|(_, whole)| Arc::clone(whole));
                recording.drawn.push(Drawn::Line(shown));
            }
        }
    });
    areas
}

#[cfg(test)]
#[path = "shown_text_tests.rs"]
mod tests;
