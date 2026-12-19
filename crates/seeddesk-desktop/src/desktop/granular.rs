//! Conserved, passive sand behind the desktop grid. The final composition
//! decides privacy before reading extents or using any previous material.

use super::*;
use bed::Bed;
use seeddesk_ui::appearance::{
    self as visual,
    theme::{self, granular::Granular},
};

mod bed;
mod paint;
#[cfg(test)]
mod tests;

const MAX_WINDOWS: usize = 24;

struct Cabinet {
    display: String,
    grid: OutputGrid,
    bed: Bed,
    frame: Vec<RasterSceneElement>,
    hopper: RasterSceneElement,
    sand: paint::Sand,
}

impl Cabinet {
    fn new(display: &str, grid: OutputGrid, area: Rect, spec: Granular, now: u64) -> Self {
        let bed = Bed::new(spec, area, now);
        let frame = paint::cabinet(grid, &bed);
        Self {
            display: display.to_owned(),
            grid,
            hopper: paint::hopper(grid, &bed),
            bed,
            frame,
            sand: paint::Sand::default(),
        }
    }

    fn advance(&mut self, now: u64, walls: Vec<Rect>) {
        let fill = paint::level(&self.bed);
        if self.bed.advance(now, walls) {
            if paint::level(&self.bed) != fill {
                self.hopper = paint::hopper(self.grid, &self.bed);
            }
            self.sand.update(self.grid, &self.bed);
        }
    }

    fn refill(&mut self, now: u64, walls: Vec<Rect>) {
        self.bed.refill(now, walls);
        self.hopper = paint::hopper(self.grid, &self.bed);
        self.sand.update(self.grid, &self.bed);
    }
}

struct Collection {
    theme: Arc<theme::Theme>,
    access: theme_access::Access,
    cabinets: Vec<Cabinet>,
}

thread_local! {
    static GLASS: RefCell<Option<Collection>> = const { RefCell::new(None) };
    static PENDING_REFILL: RefCell<Option<Point>> = const { RefCell::new(None) };
}

pub(super) fn discard() {
    GLASS.with(|held| held.borrow_mut().take());
    PENDING_REFILL.with(|slot| slot.borrow_mut().take());
}

pub(super) fn press_hopper(state: &DesktopState) -> bool {
    if state.appearance.held_desktop_frame.is_some()
        || theme_audio_policy::paused(state)
        || !theme_access::allows(state, theme_access::Operation::ReactToWindows)
    {
        return false;
    }
    let theme = theme::current();
    if theme.granular.is_none() {
        return false;
    }
    let at = state.pointer;
    let hit = GLASS.with(|held| {
        held.borrow().as_ref().is_some_and(|collection| {
            Arc::ptr_eq(&collection.theme, &theme)
                && collection.access == state.theme_access
                && collection
                    .cabinets
                    .iter()
                    .any(|cabinet| paint::hopper_rect(&cabinet.bed).contains(at))
        })
    });
    if hit {
        PENDING_REFILL.with(|slot| *slot.borrow_mut() = Some(at));
        invalidate_scene_refresh_cache();
    }
    hit
}

fn walls(state: &DesktopState, area: Rect) -> Option<Vec<Rect>> {
    let mut extents: Vec<_> = theme_access::window_extents(state)
        .filter(|&r| SceneRect::from_logical(r).intersects(area))
        .take(MAX_WINDOWS + 1)
        .collect();
    if extents.len() > MAX_WINDOWS {
        return None;
    }
    extents.sort_unstable_by_key(|r| (r.x, r.y, r.width, r.height));
    Some(extents)
}

pub(super) fn advance(state: &DesktopState, private: bool) {
    let theme = theme::current();
    let Some(spec) = theme.granular.filter(|_| {
        !private
            && state.appearance.held_desktop_frame.is_none()
            && !theme_audio_policy::paused(state)
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        discard();
        return;
    };
    let pending_refill = PENDING_REFILL.with(|slot| slot.borrow_mut().take());
    let now = motion_clock();
    GLASS.with(|held| {
        let mut held = held.borrow_mut();
        let mut previous = held
            .take()
            .filter(|old| Arc::ptr_eq(&old.theme, &theme) && old.access == state.theme_access)
            .map(|old| old.cabinets)
            .unwrap_or_default();
        let mut cabinets = Vec::new();
        for (index, (output, display)) in shell_outputs(state)
            .into_iter()
            .zip(&state.displays)
            .enumerate()
        {
            if display.mirror_of.is_some()
                || !living_background::output_shows_built_in(state, index)
            {
                continue;
            }
            let grid = OutputGrid::of(state, index);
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
            let Some(walls) = walls(state, area) else {
                continue;
            };
            let mut cabinet = if let Some(i) = previous
                .iter()
                .position(|p| p.grid == grid && p.display == display.name && p.bed.area == area)
            {
                previous.swap_remove(i)
            } else {
                Cabinet::new(&display.name, grid, area, spec, now)
            };
            if pending_refill.is_some_and(|at| paint::hopper_rect(&cabinet.bed).contains(at)) {
                cabinet.refill(now, walls);
            } else {
                cabinet.advance(now, walls);
            }
            if cabinet.bed.active {
                redraw_motion_in(visual::motion::frame_micros());
            }
            cabinets.push(cabinet);
            if cabinets.len() == 2 {
                break;
            }
        }
        if !cabinets.is_empty() {
            *held = Some(Collection {
                theme,
                access: state.theme_access.clone(),
                cabinets,
            });
        }
    });
}

pub(super) fn append(state: &mut DesktopState) {
    GLASS.with(|held| {
        let held = held.borrow();
        let Some(collection) = held.as_ref() else {
            return;
        };
        // The opaque, sampled wash must be last on its output. Keep the
        // whole decoration or leave both real compositions their space.
        let layers = collection
            .cabinets
            .iter()
            .flat_map(|c| c.sand.images.iter().chain([&c.hopper]).chain(&c.frame));
        backgrounds::append_layers(state, layers);
    });
}
