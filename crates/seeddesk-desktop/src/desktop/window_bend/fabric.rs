//! A drag and its short decay, owned entirely by the generation. The
//! broker receives the same meshes as other window bends. An incoming
//! move replaces a prediction, never the real window or its input region.

use super::*;
use seeddesk_ui::appearance::{theme, window_deform::Sheet};
use std::{sync::Arc, time::Instant};

#[cfg(test)]
mod tests;

pub(super) struct Drape {
    pub(super) window: u64,
    theme: Arc<theme::Theme>,
    held: bool,
    extent: Rect,
    sheet: Sheet,
    sampled: Instant,
    handed: Option<(Instant, BentPresentation)>,
}

pub(super) fn compose(bends: &mut Bends, state: &DesktopState, moving: &BTreeSet<u64>) {
    let previous = bends.fabric.take();
    // Leave a quiet desktop out of permission checks and the solver.
    let drag = drag_state(state);
    if previous.is_none() && drag.is_none() {
        return;
    }
    let Some(config) = running(|motion| motion.window_fabric) else {
        return;
    };
    if !theme_access::allows(state, theme_access::Operation::DeformWindows)
        || !theme_access::allows(state, theme_access::Operation::ReadPointer)
    {
        return;
    }
    // A drop carrying another surface has no title-bar grip.
    if drag.is_some_and(|d| d.drag_id.is_some()) {
        return;
    }
    let Some(id) = drag
        .map(|d| d.window)
        .or_else(|| previous.as_ref().map(|d| d.window))
    else {
        return;
    };
    if moving.contains(&id) || bends.presented.iter().any(|(window, _)| *window == id) {
        return;
    }
    let Some(window) = state.windows.iter().find(|window| {
        window.id == id
            && window.mapped
            && window.presentation.shown
            && window.parent.is_none()
            && !window.client_modal
    }) else {
        return;
    };
    let extent = window_extent(window);
    let theme = theme::current();
    let now = pointer_now();
    let previous = previous.filter(|d| {
        d.window == id
            && Arc::ptr_eq(&d.theme, &theme)
            && (d.held || drag.is_none())
            && (d.extent.width, d.extent.height) == (extent.width, extent.height)
    });
    let Some(mut drape) = previous else {
        let Some(drag) = drag else { return };
        let grip = [
            drag.offset_x as f32 + (window.rectangle.x - extent.x) as f32,
            drag.offset_y as f32 + (window.rectangle.y - extent.y) as f32,
        ];
        let Some(sheet) = Sheet::new(config, [extent.width, extent.height], grip) else {
            return;
        };
        bends.fabric = Some(Box::new(Drape {
            window: id,
            theme,
            held: true,
            extent,
            sheet,
            sampled: now,
            handed: None,
        }));
        return;
    };

    // A resize, snap or move by another policy settles at the new geometry.
    let delta = [
        extent.x.saturating_sub(drape.extent.x),
        extent.y.saturating_sub(drape.extent.y),
    ];
    let held = drag.is_some();
    if !held && delta != [0, 0] {
        return;
    }
    let released = !held && drape.held;
    let moved = delta != [0, 0];
    if drape.handed.is_some() {
        drape.sheet.advance(elapsed(now, drape.sampled));
    }
    drape.sampled = now;
    drape.extent = extent;
    drape.held = held;
    if moved {
        drape.sheet.pull(delta);
    }
    if released {
        drape.sheet.release();
    }
    if drape.sheet.still() {
        if held {
            drape.handed = None;
            bends.fabric = Some(drape);
        }
        return;
    }
    if moved
        || released
        || drape
            .handed
            .as_ref()
            .is_none_or(|(start, track)| elapsed(now, *start) >= track.track.duration_micros())
    {
        drape.handed = drape.present(bends.track_id()).map(|track| (now, track));
    }
    if let Some((start, track)) = &drape.handed {
        let mut presentation = track.clone();
        if now != *start {
            presentation.standing = track
                .deform
                .as_ref()
                .map(|bend| bend.at(elapsed(now, *start)));
        }
        bends.presented.push((id, presentation));
        bends.fabric = Some(drape);
    }
}

fn elapsed(now: Instant, then: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(then).as_micros()).unwrap_or(u64::MAX)
}

impl Drape {
    pub(super) fn wake(&self) -> Option<u64> {
        let (start, track) = self.handed.as_ref()?;
        Some(
            track
                .track
                .duration_micros()
                .saturating_sub(elapsed(self.sampled, *start))
                .max(MIN_DESKTOP_WAKE_MICROS),
        )
    }

    fn present(&self, id: u64) -> Option<BentPresentation> {
        let lattices = self.sheet.forecast();
        let mut bend = deformation(self.extent, u64::from(Sheet::SAMPLE_MICROS), &lattices)?;
        // All transforms other than the lattice must stay identity.
        bend.keeps_input = true;
        let still = PresentationSample {
            opacity: 1000,
            scale: [1000, 1000],
            translation: [0, 0],
            progress: 0,
        };
        Some(BentPresentation {
            opacity: still.opacity,
            scale: still.scale,
            translation: still.translation,
            pivot: [0; 2],
            track: PresentationTrack {
                id,
                step_micros: Sheet::SAMPLE_MICROS,
                samples: vec![still; lattices.len()],
            },
            standing: Some(bend.at(0)),
            deform: Some(bend),
            now: still,
            catch: None,
        })
    }
}
