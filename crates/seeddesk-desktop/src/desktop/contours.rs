//! A passive chart. Take a fresh sample only after the last privacy
//! decision and reuse the immutable engraved instruments until the display
//! arrangement or recipe changes; the bathymetry, contour lines, and coastline
//! shade natively per display pixel through `NodeKind::ContourChart`.
use super::*;
use seeddesk_ui::appearance::theme::{self, contours::Contours};

mod paint;
#[cfg(test)]
mod tests;

const MAX_WINDOWS: usize = 16;
const MAX_OUTPUTS: usize = 2;
const MAX_BYTES: usize = 2 * 1024 * 1024;

/// One active native-resolution contour chart published into the retained scene.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ActiveContourChartOutput {
    pub(super) output: Rect,
    pub(super) spec: Contours,
    pub(super) walls: Vec<Rect>,
}

struct Chart {
    grid: OutputGrid,
    instruments: Vec<RasterSceneElement>,
    walls: Vec<Rect>,
    active: bool,
}

impl Chart {
    fn new(grid: OutputGrid, spec: &Contours, peer: Option<&Self>) -> Self {
        // Matching displays share the engraved instrument plate.
        // Positions are relative to the output, even at fractional scale.
        let instruments = if let Some(peer) = peer.filter(|p| {
            p.grid.scale_percent == grid.scale_percent
                && p.grid.output.width == grid.output.width
                && p.grid.output.height == grid.output.height
        }) {
            let from = SceneRect::from_logical(peer.grid.output);
            let to = SceneRect::from_logical(grid.output);
            let mut plate = peer.instruments.clone();
            for piece in &mut plate {
                piece.rectangle.x = piece.rectangle.x - from.x + to.x;
                piece.rectangle.y = piece.rectangle.y - from.y + to.y;
            }
            plate
        } else {
            paint::instruments(grid, spec)
        };
        Self {
            grid,
            instruments,
            walls: vec![],
            active: false,
        }
    }

    fn update(&mut self, mut walls: Vec<Rect>) {
        for wall in &mut walls {
            wall.x -= self.grid.output.x;
            wall.y -= self.grid.output.y;
        }
        walls.sort_unstable_by_key(|r| (r.x, r.y, r.width, r.height));
        self.walls = walls;
        self.active = true;
    }

    fn layers(&self) -> impl Iterator<Item = &RasterSceneElement> + Clone {
        self.instruments.iter()
    }
}

struct Atlas {
    request: ArtRequest,
    spec: Contours,
    charts: Vec<Chart>,
}

thread_local! {
    static WORKER: RefCell<ArtWorker<Chart>> = RefCell::default();
    static ATLAS: RefCell<Option<Atlas>> = const { RefCell::new(None) };
}

fn eligible(grid: OutputGrid) -> bool {
    let o = grid.output;
    let w = grid.device_offset(o.width);
    let h = grid.device_offset(o.height);
    o.width >= 640
        && o.height >= 360
        && w.min(h) >= 240
        && w.max(h) <= MAX_RASTER_IMAGE_EXTENT as i32
        && w as usize * h as usize <= MAX_RASTER_IMAGE_PIXELS
}

pub(super) fn preparing() -> bool {
    WORKER.with(|slot| slot.borrow().needed)
}

pub(super) fn discard() {
    ATLAS.with(|slot| slot.borrow_mut().take());
    WORKER.with(|slot| slot.borrow_mut().discard());
}

pub(super) fn retiring() -> bool {
    shown_text::holding() && ATLAS.with(|slot| slot.borrow().is_some())
}

pub(super) fn active_charts() -> Vec<ActiveContourChartOutput> {
    ATLAS.with(|cache| {
        let held = cache.borrow();
        let Some(atlas) = held.as_ref() else {
            return Vec::new();
        };
        atlas
            .charts
            .iter()
            .filter(|c| c.active)
            .map(|c| ActiveContourChartOutput {
                output: c.grid.output,
                spec: atlas.spec.clone(),
                walls: c.walls.clone(),
            })
            .collect()
    })
}

// Prepare only the fixed compass rose, graticule and top scale without any
// window data. The first composition samples live geometry upon adoption.
fn paint_charts(grids: Vec<OutputGrid>, spec: &Contours) -> Vec<Chart> {
    let mut charts = Vec::with_capacity(grids.len());
    for grid in grids {
        let chart = Chart::new(grid, spec, charts.first());
        charts.push(chart);
    }
    charts
}

pub(super) fn append(state: &mut DesktopState, private_input: bool) {
    append_with(state, private_input, |grids, spec, delivery| {
        if cfg!(test) && !doorbell_available() {
            return delivery.supply(paint_charts(grids, &spec));
        }
        delivery.launch("chart-plates", grids, spec, paint_charts)
    });
}

fn append_with(
    state: &mut DesktopState,
    private_input: bool,
    start: impl FnOnce(Vec<OutputGrid>, Contours, ArtDelivery<Chart>) -> bool,
) {
    let theme = theme::current();
    let Some(spec) = theme.contours.as_ref().filter(|_| {
        !private_input
            && !shown_text::holding()
            && state.appearance.held_desktop_frame.is_none()
            && !theme_audio_policy::paused(state)
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        discard();
        return;
    };
    let mut outputs: Vec<(String, OutputGrid)> = Vec::with_capacity(MAX_OUTPUTS);
    for (i, display) in state.displays.iter().enumerate() {
        if display.mirror_of.is_some() || !living_background::output_shows_built_in(state, i) {
            continue;
        }
        let grid = OutputGrid::of(state, i);
        if !eligible(grid)
            || outputs
                .iter()
                .any(|(_, g)| SceneRect::from_logical(g.output).intersects(grid.output))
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
    let request = ArtRequest {
        theme: theme.clone(),
        access: state.theme_access.clone(),
        outputs,
    };
    ATLAS.with(|cache| {
        let mut held = cache.borrow_mut();
        if !held.as_ref().is_some_and(|a| a.request.matches(&request)) {
            *held = WORKER
                .with(|worker| worker.borrow_mut().adopt(request, spec, start))
                .map(|(request, charts)| Atlas {
                    request,
                    spec: spec.clone(),
                    charts,
                });
        }
        let Some(atlas) = held.as_mut() else {
            if preparing() {
                request_wake(state, seeddesk_ui::appearance::motion::frame_micros());
            }
            return;
        };
        for chart in &mut atlas.charts {
            if let Some(walls) = theme_access::clipped_walls(state, chart.grid.output, MAX_WINDOWS)
            {
                chart.update(walls);
            } else {
                chart.walls.clear();
                chart.active = false;
            }
        }
        let complete = atlas
            .charts
            .iter()
            .filter(|c| c.active)
            .flat_map(Chart::layers);
        if !place(state, complete) {
            for chart in &mut atlas.charts {
                chart.active = false;
            }
        }
    });
}

fn place<'a>(
    state: &mut DesktopState,
    layers: impl Iterator<Item = &'a RasterSceneElement> + Clone,
) -> bool {
    layers.clone().map(|r| r.image.pixels.len()).sum::<usize>() <= MAX_BYTES
        && backgrounds::append_layers(state, layers)
}
