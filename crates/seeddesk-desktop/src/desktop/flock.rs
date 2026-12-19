//! Window-aware formations in a private generation. Only the final,
//! unprotected composition can read extents and own a cast.
use super::*;
use seeddesk_ui::appearance::{
    self as visual,
    theme::{self, flock::Flock},
};

mod draw;
mod flight;
mod layout;
#[cfg(test)]
mod tests;

const MAX_WINDOWS: usize = 12;
const REPLAN_MICROS: u64 = 112_000;

struct Sky {
    grid: OutputGrid,
    area: Rect,
    art: draw::Art,
    cast: Option<flight::Cast>,
    signature: [u64; 8],
    next_turn: u64,
}

// Staggered offsets prevent 1-2px nudges on rounding boundaries from changing all 8 hashes.
fn signature(walls: &[Rect]) -> [u64; 8] {
    use std::hash::{DefaultHasher, Hash, Hasher};
    [0, 2, 4, 6, 8, 10, 12, 14].map(|offset| {
        // Sort after rounding. Two neighbouring edges may change their
        // order during a one-pixel nudge without changing these cells.
        let mut cells = [[0; 4]; MAX_WINDOWS];
        let cells = &mut cells[..walls.len()];
        for (cell, r) in cells.iter_mut().zip(walls) {
            *cell =
                [r.x, r.y, r.right(), r.bottom()].map(|v| v.saturating_add(offset).div_euclid(16));
        }
        cells.sort_unstable();
        let mut hash = DefaultHasher::new();
        cells.hash(&mut hash);
        hash.finish()
    })
}

impl Sky {
    fn new(grid: OutputGrid, art: draw::Art) -> Self {
        Self {
            grid,
            area: grid.output,
            art,
            cast: None,
            signature: [0; 8],
            next_turn: 0,
        }
    }

    // Overflow can come and go during a drag. Forget the entire formation,
    // but do not rebuild static artwork when the thirteenth window leaves.
    fn clear(&mut self) {
        self.cast = None;
        self.signature = [0; 8];
        self.next_turn = 0;
        self.art.layers.drain(..self.art.layers.len() - 2);
    }

    fn update(&mut self, now: u64, area: Rect, spec: &Flock, walls: &[Rect]) -> bool {
        let current = signature(walls);
        let pad = self.art.pad;
        if self.area != area {
            self.clear();
            self.area = area;
        }
        let Some(cast) = &mut self.cast else {
            let mut targets = layout::targets(area, spec, walls, pad);
            if targets.is_empty() {
                targets = layout::targets(area, spec, &[], pad);
            }
            let cast = flight::Cast::new(targets);
            self.art.place(self.grid, &cast);
            self.cast = Some(cast);
            self.signature = current;
            return false;
        };
        let flying = cast.active();
        cast.advance(now, area, pad);
        let changed = current.iter().zip(self.signature).all(|(&a, b)| a != b);
        if changed && now >= self.next_turn {
            cast.turn(now, spec, area, walls, pad);
            self.signature = current;
            self.next_turn = now.saturating_add(REPLAN_MICROS);
        }
        if flying {
            self.art.place(self.grid, cast);
        }
        cast.active() || (changed && self.signature != current)
    }
}

type Delivery = ArtDelivery<draw::Art>;

struct Collection {
    request: ArtRequest,
    skies: Vec<Sky>,
}

fn paint(grids: Vec<OutputGrid>, spec: &Flock) -> Vec<draw::Art> {
    grids.into_iter().map(|g| draw::Art::new(g, spec)).collect()
}

fn launch(grids: Vec<OutputGrid>, spec: Flock, delivery: Delivery) -> bool {
    delivery.launch("flock-art", grids, spec, paint)
}

fn prepare(grids: Vec<OutputGrid>, spec: Flock, delivery: Delivery) -> bool {
    // Single-composition tests without a broker get the same first frame.
    if cfg!(test) && !doorbell_available() {
        return delivery.supply(paint(grids, &spec));
    }
    launch(grids, spec, delivery)
}

thread_local! {
    static SKY: RefCell<Option<Collection>> = const { RefCell::new(None) };
    static WORKER: RefCell<ArtWorker<draw::Art>> = RefCell::default();
}

pub(super) fn preparing() -> bool {
    WORKER.with(|worker| worker.borrow().needed)
}

pub(super) fn discard() {
    SKY.with(|sky| sky.borrow_mut().take());
    WORKER.with(|worker| worker.borrow_mut().discard());
}

fn live() -> bool {
    SKY.with(|sky| {
        sky.borrow()
            .as_ref()
            .is_some_and(|c| c.skies.iter().any(|s| s.cast.is_some()))
    })
}

pub(super) fn retiring() -> bool {
    shown_text::holding() && live()
}

fn walls(state: &DesktopState, area: Rect) -> Option<Vec<Rect>> {
    let walls = theme_access::window_extents(state)
        .filter(|&r| SceneRect::from_logical(r).intersects(area))
        .take(MAX_WINDOWS + 1)
        .collect::<Vec<_>>();
    if walls.len() > MAX_WINDOWS {
        return None;
    }
    Some(walls)
}

pub(super) fn advance(state: &DesktopState, private: bool) {
    advance_with(state, private, prepare);
}

fn advance_with(
    state: &DesktopState,
    private: bool,
    start: impl FnOnce(Vec<OutputGrid>, Flock, Delivery) -> bool,
) {
    let theme = theme::current();
    let Some(spec) = theme.flock.as_ref().filter(|_| {
        !private
            && !shown_text::holding()
            && state.appearance.held_desktop_frame.is_none()
            && !theme_audio_policy::paused(state)
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        discard();
        return;
    };
    let mut outputs = Vec::with_capacity(2);
    let mut areas = Vec::with_capacity(2);
    for (i, (output, display)) in shell_outputs(state)
        .into_iter()
        .zip(&state.displays)
        .enumerate()
    {
        if display.mirror_of.is_some() || !living_background::output_shows_built_in(state, i) {
            continue;
        }
        let grid = OutputGrid::of(state, i);
        let area = work_area(output);
        let w = grid.device_offset(grid.output.width);
        let h = grid.device_offset(grid.output.height);
        if area.width < 640
            || area.height < 360
            || w.max(h) > MAX_RASTER_IMAGE_EXTENT as i32
            || w as usize * h as usize > MAX_RASTER_IMAGE_PIXELS
        {
            continue;
        }
        outputs.push((display.name.clone(), grid));
        areas.push(area);
        if outputs.len() == 2 {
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
    let now = motion_clock();
    SKY.with(|sky| {
        let mut held = sky.borrow_mut();
        if !held.as_ref().is_some_and(|c| c.request.matches(&request)) {
            *held = WORKER
                .with(|worker| worker.borrow_mut().adopt(request, spec, start))
                .map(|(request, art)| {
                    let skies = request
                        .outputs
                        .iter()
                        .zip(art)
                        .map(|((_, grid), art)| Sky::new(*grid, art))
                        .collect();
                    Collection { request, skies }
                });
        }
        let Some(collection) = held.as_mut() else {
            // A cancelled worker has no receiver to ring the doorbell for.
            if preparing() {
                redraw_motion_in(visual::motion::frame_micros());
            }
            return;
        };
        for (sky, area) in collection.skies.iter_mut().zip(areas) {
            let Some(walls) = walls(state, area) else {
                sky.clear();
                continue;
            };
            if sky.update(now, area, spec, &walls) {
                redraw_motion_in(visual::motion::frame_micros());
            }
        }
    });
}

pub(super) fn append(state: &mut DesktopState) {
    SKY.with(|sky| {
        let held = sky.borrow();
        let Some(collection) = held.as_ref() else {
            return;
        };
        let layers = collection
            .skies
            .iter()
            .filter(|s| s.cast.is_some())
            .flat_map(|sky| &sky.art.layers);
        backgrounds::append_layers(state, layers);
    });
}
