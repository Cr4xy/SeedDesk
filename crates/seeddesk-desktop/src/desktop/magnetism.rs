//! A passive instrument on the built-in background. Sample ordinary extents
//! only after the final privacy decision. Cache one equilibrium per output,
//! never a trajectory, and never send window geometry to a worker. The smoky
//! glass, iron filings, and glowing flux ribbons shade natively per display
//! pixel through `NodeKind::MagneticField`.
use super::*;
use seeddesk_ui::appearance::theme::{self, magnetism::Magnetism};

mod field;
mod paint;
#[cfg(test)]
mod tests;

const MAX_WINDOWS: usize = 8;
const MAX_OUTPUTS: usize = 2;
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// One active native-resolution magnetic field published into the retained scene.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ActiveMagneticFieldOutput {
    pub(super) output: Rect,
    pub(super) spec: Magnetism,
    pub(super) step: f32,
    pub(super) dipoles: Vec<seeddesk_scene::MagneticDipole>,
}

struct Plate {
    grid: OutputGrid,
    paint: paint::Instruments,
    frames: Vec<Rect>,
    layers: Vec<RasterSceneElement>,
    dipoles: Vec<seeddesk_scene::MagneticDipole>,
    ready: bool,
}

impl Plate {
    fn update(&mut self, spec: &Magnetism, frames: Vec<Rect>) {
        if !self.ready || self.frames != frames {
            let (layers, dipoles) = self.paint.draw(spec, &frames);
            self.layers = layers;
            self.dipoles = dipoles;
            self.frames = frames;
            self.ready = true;
        }
    }
}

struct Bench {
    request: ArtRequest,
    spec: Magnetism,
    plates: Vec<Plate>,
}

thread_local! {
    static BENCH: RefCell<Option<Bench>> = const { RefCell::new(None) };
    static WORKER: RefCell<ArtWorker<paint::Instruments>> = RefCell::default();
}

pub(super) fn discard() {
    BENCH.with(|held| *held.borrow_mut() = None);
    WORKER.with(|slot| slot.borrow_mut().discard());
}

pub(super) fn preparing() -> bool {
    WORKER.with(|slot| slot.borrow().needed)
}

pub(super) fn retiring() -> bool {
    shown_text::holding() && BENCH.with(|held| held.borrow().is_some())
}

pub(super) fn active_fields() -> Vec<ActiveMagneticFieldOutput> {
    BENCH.with(|held| {
        let held = held.borrow();
        let Some(bench) = held.as_ref() else {
            return Vec::new();
        };
        bench
            .plates
            .iter()
            .filter(|plate| plate.ready)
            .map(|plate| ActiveMagneticFieldOutput {
                output: plate.grid.output,
                spec: bench.spec.clone(),
                step: plate.paint.step(),
                dipoles: plate.dipoles.clone(),
            })
            .collect()
    })
}

fn eligible(grid: OutputGrid) -> bool {
    let r = grid.output;
    let w = grid.device_offset(r.width);
    let h = grid.device_offset(r.height);
    r.width >= 640
        && r.height >= 360
        && grid.scale_percent >= 100
        && w.max(h) <= MAX_RASTER_IMAGE_EXTENT as i32
        && w as usize * h as usize <= MAX_RASTER_IMAGE_PIXELS
}

// No window, field sample or placement crosses the worker boundary.
fn instruments(grids: Vec<OutputGrid>, spec: &Magnetism) -> Vec<paint::Instruments> {
    let mut tools = Vec::with_capacity(grids.len());
    for grid in grids {
        tools.push(paint::Instruments::for_output(grid, spec, tools.first()));
    }
    tools
}

pub(super) fn append(state: &mut DesktopState, private: bool) {
    append_with(state, private, |grids, spec, delivery| {
        if cfg!(test) && !doorbell_available() {
            return delivery.supply(instruments(grids, &spec));
        }
        delivery.launch("magnetic-dials", grids, spec, instruments)
    });
}

fn append_with(
    state: &mut DesktopState,
    private: bool,
    start: impl FnOnce(Vec<OutputGrid>, Magnetism, ArtDelivery<paint::Instruments>) -> bool,
) {
    let theme = theme::current();
    let Some(spec) = theme.magnetism.as_ref().filter(|_| {
        !private
            && !shown_text::holding()
            && state.appearance.held_desktop_frame.is_none()
            && !theme_audio_policy::paused(state)
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        discard();
        return;
    };
    let mut outputs: Vec<(String, OutputGrid)> = Vec::with_capacity(MAX_OUTPUTS);
    for (index, display) in state.displays.iter().enumerate() {
        if display.mirror_of.is_some() || !living_background::output_shows_built_in(state, index) {
            continue;
        }
        let grid = OutputGrid::of(state, index);
        let output = grid.output;
        if !eligible(grid)
            || outputs
                .iter()
                .any(|(_, g)| SceneRect::from_logical(g.output).intersects(output))
        {
            continue;
        }
        outputs.push((display.name.clone(), grid));
        if outputs.len() == MAX_OUTPUTS {
            break;
        }
    }
    if outputs.is_empty() {
        discard();
        return;
    }
    let extents: Vec<_> = theme_access::window_extents(state)
        .take(MAX_WINDOWS + 1)
        .collect();
    if extents.len() > MAX_WINDOWS
        || extents.iter().any(|r| {
            r.width <= 0
                || r.height <= 0
                || r.x.checked_add(r.width).is_none()
                || r.y.checked_add(r.height).is_none()
        })
    {
        discard();
        return;
    }
    let request = ArtRequest {
        theme: theme.clone(),
        access: state.theme_access.clone(),
        outputs,
    };
    let mut bench = if let Some(bench) = BENCH
        .with(|held| held.borrow_mut().take())
        .filter(|b| b.request.matches(&request))
    {
        bench
    } else {
        let Some((request, tools)) =
            WORKER.with(|slot| slot.borrow_mut().adopt(request, spec, start))
        else {
            if preparing() {
                request_wake(state, seeddesk_ui::appearance::motion::frame_micros());
            }
            return;
        };
        let plates = request
            .outputs
            .iter()
            .zip(tools)
            .map(|((_, grid), paint)| Plate {
                grid: *grid,
                paint,
                frames: Vec::new(),
                layers: Vec::new(),
                dipoles: Vec::new(),
                ready: false,
            })
            .collect();
        Bench {
            request,
            spec: spec.clone(),
            plates,
        }
    };
    for plate in &mut bench.plates {
        // Keep the real aspect even when only part of the window is here.
        let output = plate.grid.output;
        let mut frames = Vec::new();
        for mut r in extents.iter().copied() {
            if r.right() > output.x
                && r.bottom() > output.y
                && r.x < output.right()
                && r.y < output.bottom()
            {
                r.x -= output.x;
                r.y -= output.y;
                frames.push(r);
            }
        }

        frames.sort_unstable_by_key(|r| (r.x, r.y, r.width, r.height));
        plate.update(spec, frames);
    }
    let layers = bench.plates.iter().flat_map(|p| &p.layers);
    let bytes = layers.clone().map(|r| r.image.pixels.len()).sum::<usize>();
    if bytes <= MAX_BYTES && backgrounds::append_layers(state, layers) {
        BENCH.with(|held| *held.borrow_mut() = Some(bench));
    }
}
