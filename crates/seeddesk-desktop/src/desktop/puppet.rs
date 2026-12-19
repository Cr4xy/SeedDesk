//! A passive paper stage. The compositor hands it one authorised point
//! after the final privacy and selection decisions. Both views share the
//! same background, including an opaque backcloth beneath the cutout.

use super::*;
use rig::{Pose, Rig, V};
use seeddesk_ui::appearance::{
    self as visual,
    theme::{
        self,
        puppet::{Bend, Chain, Puppet},
    },
};

mod paint;
mod rig;
#[cfg(test)]
mod tests;

const LAYERS_PER_STAGE: usize = 7;
// Up to 4 MiB of stationary scenery plus one 752 × 800 device-pixel figure tile per output.
const MAX_STAGE_BYTES: usize = 4 * 1024 * 1024 + 752 * 800 * 4;

struct Scenery {
    cloth: RasterSceneElement,
    wings: Vec<RasterSceneElement>,
}

struct Stage {
    grid: OutputGrid,
    rig: Rig,
    cloth: RasterSceneElement,
    wings: Vec<RasterSceneElement>,
    actor: Option<(Pose, RasterSceneElement)>,
}

impl Stage {
    fn scale(grid: OutputGrid) -> f32 {
        // Keep the longest permitted chain in a 752 × 800 device pixel tile.
        (grid.output.width as f32 / 1060.)
            .min(grid.output.height as f32 / 720.)
            .min(1.5 / grid.scale())
    }

    fn from_scenery(grid: OutputGrid, scenery: Scenery) -> Self {
        Self {
            grid,
            rig: Rig::new(),
            cloth: scenery.cloth,
            wings: scenery.wings,
            actor: None,
        }
    }

    #[cfg(test)]
    fn new(_output: &str, grid: OutputGrid, spec: &Puppet) -> Self {
        Self::from_scenery(
            grid,
            Scenery {
                cloth: paint::landscape(grid, spec),
                wings: paint::wings(grid, spec),
            },
        )
    }

    fn advance(&mut self, now: u64, spec: &Puppet, pointer: Point) {
        let o = self.grid.output;
        let scale = Self::scale(self.grid);
        let target = if o.contains(pointer) {
            V(
                (pointer.x - f64::from(o.x)) as f32 - o.width as f32 * 0.5,
                (pointer.y - f64::from(o.y)) as f32 - o.height as f32 * 0.78,
            ) * scale.recip()
        } else {
            V(66., -275.)
        };
        let limit = o.width as f32 * 0.5 / scale - 285.;
        let pose = self.rig.advance(now, spec, target, limit);
        if self.actor.as_ref().is_none_or(|(last, _)| *last != pose) {
            self.actor = Some((pose, paint::figure(self.grid, spec, pose)));
        }
    }
}

type Delivery = ArtDelivery<Scenery>;

struct Theatre {
    request: ArtRequest,
    stages: Vec<Stage>,
}

fn paint_scenery(grids: Vec<OutputGrid>, spec: &Puppet) -> Vec<Scenery> {
    grids
        .into_iter()
        .map(|grid| Scenery {
            cloth: paint::landscape(grid, spec),
            wings: paint::wings(grid, spec),
        })
        .collect()
}

fn launch(grids: Vec<OutputGrid>, spec: Puppet, delivery: Delivery) -> bool {
    delivery.launch("puppet-art", grids, spec, paint_scenery)
}

fn prepare(grids: Vec<OutputGrid>, spec: Puppet, delivery: Delivery) -> bool {
    // Single-composition tests without a broker get the same first frame.
    if cfg!(test) && !doorbell_available() {
        return delivery.supply(paint_scenery(grids, &spec));
    }
    launch(grids, spec, delivery)
}

thread_local! {
    static THEATRE: RefCell<Option<Theatre>> = const { RefCell::new(None) };
    static WORKER: RefCell<ArtWorker<Scenery>> = RefCell::default();
}

pub(super) fn preparing() -> bool {
    WORKER.with(|worker| worker.borrow().needed)
}

pub(super) fn discard() {
    THEATRE.with(|held| held.borrow_mut().take());
    WORKER.with(|worker| worker.borrow_mut().discard());
}

/// The ordinary scene key already tracks exact movement for chrome.
/// Extend it only while a permitted composition has a puppet to wake.
pub(super) fn watching(state: &DesktopState) -> bool {
    THEATRE.with(|theatre| theatre.borrow().is_some())
        && theme_access::allows(state, theme_access::Operation::ReadPointer)
}

pub(super) fn advance(state: &DesktopState, private: bool) {
    advance_with(state, private, prepare);
}

fn advance_with(
    state: &DesktopState,
    private: bool,
    start: impl FnOnce(Vec<OutputGrid>, Puppet, Delivery) -> bool,
) {
    let theme = theme::current();
    let Some(spec) = theme
        .puppet
        .filter(|_| !private && theme_access::allows(state, theme_access::Operation::ReadPointer))
    else {
        discard();
        return;
    };
    let mut outputs = Vec::new();
    for (index, display) in state.displays.iter().enumerate() {
        if display.mirror_of.is_some() || !living_background::output_shows_built_in(state, index) {
            continue;
        }
        let grid = OutputGrid::of(state, index);
        let o = grid.output;
        let w = grid.device_offset(o.width);
        let h = grid.device_offset(o.height);
        if o.width < 640
            || o.height < 360
            || w.max(h) > MAX_RASTER_IMAGE_EXTENT as i32
            || w as usize * h as usize > MAX_RASTER_IMAGE_PIXELS
        {
            continue;
        }
        let next = outputs.len() + 1;
        if next * LAYERS_PER_STAGE > retained_scene::MAX_BACKGROUND_RASTERS
            || next * MAX_STAGE_BYTES > MAX_DESKTOP_RASTER_BYTES
        {
            break;
        }
        outputs.push((display.name.clone(), grid));
    }
    if outputs.is_empty() {
        discard();
        return;
    }
    let request = ArtRequest {
        theme,
        access: state.theme_access.clone(),
        outputs,
    };
    let now = motion_clock();
    THEATRE.with(|held| {
        let mut held = held.borrow_mut();
        if !held.as_ref().is_some_and(|t| t.request.matches(&request)) {
            *held = WORKER
                .with(|worker| worker.borrow_mut().adopt(request, &spec, start))
                .map(|(request, scenery)| {
                    let stages = request
                        .outputs
                        .iter()
                        .zip(scenery)
                        .map(|((_, grid), art)| Stage::from_scenery(*grid, art))
                        .collect();
                    Theatre { request, stages }
                });
        }
        let Some(theatre) = held.as_mut() else {
            // A cancelled worker has no receiver to ring the doorbell for.
            if preparing() {
                redraw_motion_in(visual::motion::frame_micros());
            }
            return;
        };
        for stage in &mut theatre.stages {
            stage.advance(now, &spec, state.pointer);
            if stage.rig.active() {
                redraw_motion_in(visual::motion::frame_micros());
            }
        }
    });
}

pub(super) fn append(state: &mut DesktopState) {
    THEATRE.with(|held| {
        let held = held.borrow();
        let Some(theatre) = held.as_ref() else { return };
        // The front-to-back protocol puts the grid ahead of every sheet.
        // Leave room for both compositions or omit the decoration entirely.
        let layers = theatre.stages.iter().flat_map(|stage| {
            stage
                .actor
                .iter()
                .map(|(_, r)| r)
                .chain(&stage.wings)
                .chain(std::iter::once(&stage.cloth))
        });
        backgrounds::append_layers(state, layers);
    });
}
