//! Keep just the last ordinary outlines during one uninterrupted, authorised
//! title drag. A stationary neighbour must be crossed from outside. The
//! mesh then depends on the current intersection alone.

use super::*;
use seeddesk_core::desktop_protocol::GpuScene;
use seeddesk_ui::appearance::{theme, window_deform::ContactSide};
use std::sync::Arc;
use theme_access::Operation::{DeformWindows, ReactToWindows, ReadPointer};

#[cfg(test)]
mod tests;

const MAX_STOPS: usize = 64;

pub(super) struct Press {
    theme: Arc<theme::Theme>,
    access: theme_access::Access,
    key: theme_access::DragKey,
    drag: WindowDrag,
    extent: Rect,
    stops: Vec<Rect>,
    contact: Option<Contact>,
    track: Option<u64>,
    solid_chrome: bool,
}

#[derive(Clone, Copy)]
struct Contact {
    wall: Rect,
    side: ContactSide,
}

impl Contact {
    fn depth(self, r: Rect) -> i32 {
        match self.side {
            ContactSide::Left => self.wall.right() - r.x,
            ContactSide::Right => r.right() - self.wall.x,
        }
    }

    fn overlap(self, r: Rect) -> i32 {
        self.wall.bottom().min(r.bottom()) - self.wall.y.max(r.y)
    }

    fn enters(self, previous: Rect, current: Rect) -> bool {
        let from = self.depth(previous);
        let to = self.depth(current);
        if from > 0 || to <= 0 || self.overlap(current) <= 0 {
            return false;
        }
        // Check the perpendicular interval at the instant of crossing,
        // including when sparse diagonal input skips the corner entirely.
        let fraction = -f64::from(from) / f64::from(to - from);
        let y = f64::from(previous.y) + fraction * f64::from(current.y - previous.y);
        y < f64::from(self.wall.bottom()) && y + f64::from(current.height) > f64::from(self.wall.y)
    }
}

impl Press {
    fn contact_at(&self, next: Rect, stops: &[Rect]) -> Option<Contact> {
        if let Some(contact) = self
            .contact
            .filter(|c| stops.contains(&c.wall) && c.depth(next) > 0 && c.overlap(next) > 0)
        {
            return Some(contact);
        }
        let side = if next.x > self.extent.x {
            ContactSide::Right
        } else {
            ContactSide::Left
        };
        stops
            .iter()
            .copied()
            .map(|wall| Contact { wall, side })
            .filter(|c| c.enters(self.extent, next) && self.stops.contains(&c.wall))
            // First stop crossed has greatest depth; pick it so pressure never skips to a farther
            // edge.
            .max_by_key(|c| c.depth(next))
    }
}

pub(super) fn compose(bends: &mut Bends, state: &DesktopState, moving: &BTreeSet<u64>) {
    let previous = bends.concertina.take();
    if generation_state(state).drag.is_none() {
        return;
    }
    let Some(recipe) = running(|m| m.window_concertina) else {
        return;
    };
    if !state.remote_input.is_empty()
        || theme_audio_policy::paused(state)
        || state.appearance.held_desktop_frame.is_some()
        || !state.captures.is_empty()
        || generation_state(state).snip.is_some()
        || generation_state(state).recording.is_some()
        || shown_text::holding()
        || !moving.is_empty()
        || !bends.presented.is_empty()
        || !theme_access::allows(state, DeformWindows)
        || !theme_access::allows(state, ReadPointer)
        || !theme_access::allows(state, ReactToWindows)
    {
        return;
    }
    let Some(drag) =
        drag_state(state).filter(|d| d.drag_id.is_none() && d.button == PRIMARY_POINTER_BUTTON)
    else {
        return;
    };
    let Some((key, extent)) = theme_access::moving_extent(state) else {
        return;
    };
    let Some(bar) = state
        .windows
        .iter()
        .find(|w| w.id == drag.window)
        .and_then(window_title_bar)
    else {
        return;
    };
    let grip = Point {
        x: f64::from(extent.x) + drag.offset_x,
        y: f64::from(extent.y) + drag.offset_y,
    };
    if !bar.contains(grip)
        || title_controls(bar)
            .iter()
            .any(|(_, rect)| rect.contains(grip))
    {
        return;
    }
    let stops: Vec<_> = theme_access::window_extents(state)
        .enumerate()
        .filter_map(|(i, r)| (i != key.index).then_some(r))
        .take(MAX_STOPS + 1)
        .collect();
    if stops.len() > MAX_STOPS {
        return;
    }
    let theme = theme::current();
    let previous = previous.filter(|press| {
        press.access == state.theme_access
            && press.drag == drag
            && press.key == key
            && Arc::ptr_eq(&press.theme, &theme)
    });
    let contact = previous
        .as_ref()
        .and_then(|press| press.contact_at(extent, &stops));
    let mut track = None;
    if let Some(contact) = contact {
        if let Some(mesh) = recipe.press(
            [extent.width, extent.height],
            drag.offset_x as f32,
            contact.side,
            contact.depth(extent) as f32,
            contact.overlap(extent) as f32,
        ) {
            let id = previous
                .as_ref()
                .filter(|p| p.extent == extent)
                .and_then(|p| p.track)
                .unwrap_or_else(|| bends.track_id());
            if let Some(bent) = present(extent, id, mesh) {
                bends.presented.push((drag.window, bent));
                track = Some(id);
            }
        }
    }
    bends.concertina = Some(Box::new(Press {
        theme,
        access: state.theme_access.clone(),
        key,
        drag,
        extent,
        stops,
        contact: contact.filter(|_| track.is_some()),
        track,
        solid_chrome: false,
    }));
}

fn present(extent: Rect, id: u64, mesh: Lattice) -> Option<BentPresentation> {
    let mut bend = deformation(extent, BEND_STEP_MICROS, &[mesh])?;
    bend.keeps_input = true;
    let still = PresentationSample {
        opacity: 1000,
        scale: [1000; 2],
        translation: [0; 2],
        progress: 0,
    };
    Some(BentPresentation {
        opacity: still.opacity,
        scale: still.scale,
        pivot: [0; 2],
        translation: still.translation,
        track: PresentationTrack {
            id,
            step_micros: bend.step_micros,
            samples: vec![still],
        },
        standing: Some(bend.clone()),
        deform: Some(bend),
        now: still,
        catch: None,
    })
}

/// Protected buffers only flatten separate runs; redo both planes flat if any run fell back.
pub(in crate::desktop) fn concertina_solid_chrome(window: u64) -> bool {
    BENDS.with(|slot| {
        let mut bends = slot.borrow_mut();
        let Some(press) = bends
            .concertina
            .as_mut()
            .filter(|p| p.track.is_some() && p.drag.window == window)
        else {
            return false;
        };
        press.solid_chrome = true;
        true
    })
}

pub(in crate::desktop) fn concertina_missing_chrome(
    scene: &SceneComposition,
    capture: &SceneComposition,
) -> bool {
    BENDS.with(|slot| {
        slot.borrow().concertina.as_ref().is_some_and(|p| {
            p.solid_chrome
                || p.track.is_some_and(|id| {
                    [scene, capture].iter().any(|plane| {
                        !plane
                            .placements
                            .presentations
                            .iter()
                            .any(|run| run.value.track.as_ref().is_some_and(|t| t.id == id))
                    })
                })
        })
    })
}

/// Drop concertina track so a held text selection's saved picture never restores the old mesh.
pub(in crate::desktop) fn flatten_held_concertina(gpu: &mut GpuScene) {
    if let Some(id) = BENDS.with(|b| b.borrow().concertina.as_ref().and_then(|p| p.track)) {
        gpu.windows
            .retain(|w| w.track.as_ref().is_none_or(|t| t.id != id));
        for runs in [&mut gpu.scene_presentations, &mut gpu.capture_presentations] {
            runs.retain(|r| r.track.as_ref().is_none_or(|t| t.id != id));
        }
    }
}

pub(in crate::desktop) fn discard_concertina() -> bool {
    BENDS.with(|slot| {
        let mut bends = slot.borrow_mut();
        let Some(id) = bends.concertina.take().and_then(|p| p.track) else {
            return false;
        };
        bends.presented.retain(|(_, p)| p.track.id != id);
        true
    })
}
