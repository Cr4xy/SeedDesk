//! Passive, geometry-only optics on approved built-in backgrounds. The
//! final privacy decision precedes both sampling and cache reuse.
//!
//! The static ground wash and prism/rotary-stage plate are prepared once off
//! the composition thread and stay cached in `state.background_rasters` with a
//! constant `background_id`. Dynamic dispersed beams and window-edge mirror
//! reflections are passed to `seeddesk-render` via `NodeKind::Optics`, avoiding
//! per-frame CPU tile rasterization and IPC bitmap uploads on window drags.

use super::*;
use path::{Bench, V};
use seeddesk_ui::appearance::theme::{self, optics::Optics};
use std::sync::mpsc;

mod paint;
mod path;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActiveOpticsOutput {
    pub(super) output: Rect,
    pub(super) spec: Optics,
    pub(super) walls: Vec<Rect>,
}

struct Projection {
    grid: OutputGrid,
    spec: Optics,
    walls: Vec<Rect>,
    instrument: Vec<RasterSceneElement>,
}

thread_local! {
    static LOADING: RefCell<Option<Preparation>> = const { RefCell::new(None) };
    static PROJECTIONS: RefCell<Vec<Projection>> = const { RefCell::new(Vec::new()) };
    static ACTIVE: RefCell<Vec<ActiveOpticsOutput>> = const { RefCell::new(Vec::new()) };
}

// Only the fixed instrument plate crosses the worker boundary. No geometry
// from any window ever leaves this thread.
struct Preparation {
    valid: bool,
    // Whether this composition needs a plate. This can be true even
    // while we drain a cancelled job ahead of its replacement.
    needed: bool,
    result: mpsc::Receiver<Projection>,
}

pub(super) fn preparing() -> bool {
    LOADING.with(|slot| slot.borrow().as_ref().is_some_and(|task| task.needed))
}

pub(super) fn active() -> Vec<ActiveOpticsOutput> {
    ACTIVE.with(|slot| slot.borrow().clone())
}

fn bench(grid: OutputGrid, spec: Optics) -> Bench {
    Bench::new(
        V(f64::from(grid.output.width), f64::from(grid.output.height)),
        spec,
    )
}

fn prepare(grid: OutputGrid, spec: Optics) -> Projection {
    let bench = bench(grid, spec);
    let instrument = paint::instrument(grid, &bench).unwrap_or_default();
    Projection {
        grid,
        spec,
        walls: Vec::new(),
        instrument,
    }
}

fn begin(grid: OutputGrid, spec: Optics) -> Option<Preparation> {
    let (send, result) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("optical-bench".into())
        .spawn(move || {
            if send.send(prepare(grid, spec)).is_ok() {
                ring_doorbell()
            }
        })
        .ok()?;
    Some(Preparation {
        valid: true,
        needed: true,
        result,
    })
}

// Only one outstanding request, even if the display layout keeps
// changing. Invalidate it across an authority boundary. Consume or retire
// the answer on the next composition, including with no remaining displays.
fn completed(allowed: bool) -> Result<Option<Projection>, mpsc::TryRecvError> {
    LOADING.with(|held| {
        let mut held = held.borrow_mut();
        let Some(task) = held.as_mut() else {
            return Ok(None);
        };
        task.needed = false;
        task.valid &= allowed;
        let picture = match task.result.try_recv() {
            Ok(p) => Ok(task.valid.then_some(p)),
            Err(mpsc::TryRecvError::Empty) => return Ok(None),
            Err(_) if !task.valid => Ok(None),
            Err(error) => Err(error),
        };
        *held = None;
        picture
    })
}

fn plate(grid: OutputGrid, spec: Optics) -> Option<Projection> {
    LOADING.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(task) = held.as_mut() {
            task.needed = true;
        } else if doorbell_available() {
            *held = begin(grid, spec);
        } else {
            return Some(prepare(grid, spec));
        }
        None
    })
}

fn mirrors(state: &DesktopState, o: Rect) -> Option<Vec<Rect>> {
    let mut walls = Vec::new();
    for r in theme_access::window_extents(state) {
        let left = o.x.max(r.x);
        let top = o.y.max(r.y);
        let width = o.right().min(r.right()) - left;
        let height = o.bottom().min(r.bottom()) - top;
        if width > 0 && height > 0 {
            if walls.len() == path::LIMIT {
                return None;
            }
            walls.push(Rect {
                x: left - o.x,
                y: top - o.y,
                width,
                height,
            });
        }
    }
    // Overlaps have the same first exposed surface in either stack order.
    walls.sort_unstable_by_key(|r| (r.x, r.y, r.width, r.height));
    Some(walls)
}

fn project(state: &DesktopState, spec: Optics, mut old: Vec<Projection>) -> Vec<Projection> {
    // Don't keep the current frame waiting by immediately restarting
    // a failed worker. Existing plates can still be used.
    let can_start = match completed(true) {
        Ok(plate) => {
            old.extend(plate);
            true
        }
        Err(_) => false,
    };
    let mut pictures = Vec::new();
    for (index, display) in state.displays.iter().enumerate() {
        if display.mirror_of.is_some() || !living_background::output_shows_built_in(state, index) {
            continue;
        }
        let grid = OutputGrid::of(state, index);
        let o = grid.output;
        let w = grid.device_offset(o.width);
        let h = grid.device_offset(o.height);
        if o.width < 480
            || o.height < 320
            || w.max(h) > MAX_RASTER_IMAGE_EXTENT as i32
            || w as usize * h as usize > MAX_RASTER_IMAGE_PIXELS
        {
            continue;
        }
        let Some(walls) = mirrors(state, o) else {
            continue;
        };
        let mut picture = if let Some(i) = old.iter().position(|p| p.grid == grid && p.spec == spec)
        {
            old.swap_remove(i)
        } else if can_start {
            let Some(p) = plate(grid, spec) else { continue };
            p
        } else {
            continue;
        };
        if picture.walls != walls {
            picture.walls = walls;
        }
        pictures.push(picture);
        if pictures.len() == 2 {
            break;
        }
    }
    pictures
}

pub(super) fn append(state: &mut DesktopState, private: bool) {
    PROJECTIONS.with(|held| {
        let mut held = held.borrow_mut();
        let Some(spec) = theme::with(|t| t.optics).filter(|_| {
            !private && theme_access::allows(state, theme_access::Operation::ReactToWindows)
        }) else {
            held.clear();
            ACTIVE.with(|slot| slot.borrow_mut().clear());
            let _ = completed(false);
            return;
        };
        *held = project(state, spec, std::mem::take(&mut *held));
        // Wake only while preparation is outstanding so the unchanged-scene shortcut does not miss
        // completion.
        if preparing() {
            request_wake(state, seeddesk_ui::appearance::motion::frame_micros());
        }
        let start = state.background_rasters.len();
        let before = state.background.len() as u32;
        state.background_rasters.extend(
            held.iter()
                .flat_map(|p| p.instrument.iter())
                .cloned()
                .map(|mut layer| {
                    layer.solid_elements_before = before;
                    layer
                }),
        );
        // Give both real compositions precedence. No partial instrument or
        // beams when a scene budget limit is hit.
        let images = &state.background_rasters;
        let bytes = images
            .iter()
            .chain(&state.scene_rasters)
            .chain(&state.capture_scene_rasters)
            .map(|r| r.image.pixels.len())
            .sum::<usize>();
        let elements = images.len()
            + state.background.len()
            + state.scene.len()
            + state.capture_scene.len()
            + state.scene_rasters.len()
            + state.capture_scene_rasters.len();
        if images.len() > retained_scene::MAX_BACKGROUND_RASTERS
            || bytes > MAX_DESKTOP_RASTER_BYTES
            || elements > MAX_DESKTOP_SCENE_ELEMENTS
            || elements > MAX_SCENE_ELEMENTS
                && [
                    (&state.scene, &state.scene_rasters),
                    (&state.capture_scene, &state.capture_scene_rasters),
                ]
                .into_iter()
                .any(|(front, rasters)| {
                    busiest_display_primitives(
                        front,
                        rasters,
                        &state.background,
                        images,
                        &state.outputs,
                    ) > MAX_SCENE_ELEMENTS
                })
        {
            state.background_rasters.truncate(start);
            ACTIVE.with(|slot| slot.borrow_mut().clear());
        } else {
            ACTIVE.with(|slot| {
                let mut active = slot.borrow_mut();
                active.clear();
                for p in held.iter().filter(|p| !p.instrument.is_empty()) {
                    active.push(ActiveOpticsOutput {
                        output: p.grid.output,
                        spec: p.spec,
                        walls: p.walls.clone(),
                    });
                }
            });
        }
    });
}
