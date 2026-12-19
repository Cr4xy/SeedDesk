//! A finite journey beneath desktop content. Take no samples until the
//! approved, unprotected composition is known. Dropping the grant drops
//! all geometry, motion and cached pictures together.

use super::*;
use path::{Track, Trip, V};
use seeddesk_ui::appearance::{
    self as visual,
    theme::{
        self,
        route::{Car, Route},
    },
};

mod paint;
mod path;
#[cfg(test)]
mod tests;

struct Journey {
    grid: OutputGrid,
    trip: Trip,
    landscape: Vec<RasterSceneElement>,
    rails: Vec<RasterSceneElement>,
    vehicles: Vec<RasterSceneElement>,
}

impl Journey {
    fn layers(&self) -> impl Iterator<Item = &RasterSceneElement> {
        self.vehicles
            .iter()
            .chain(&self.rails)
            .chain(&self.landscape)
    }

    fn advance(&mut self, now: u64, spec: &Route, walls: Vec<Rect>) {
        let before = self.trip.head;
        if self.trip.advance(walls, now, spec) || self.rails.is_empty() {
            self.rails = paint::rails(self.grid, &self.trip.track, spec);
        }
        if self.trip.head != before || self.vehicles.is_empty() {
            self.vehicles = paint::vehicles(self.grid, &self.trip, spec);
        }
        if self.trip.active() {
            redraw_motion_in(visual::motion::frame_micros());
        }
    }
}

struct Routes {
    theme: Arc<theme::Theme>,
    outputs: Vec<Journey>,
}

thread_local! {
    static ROUTES: RefCell<Option<Routes>> = const { RefCell::new(None) };
}

// Clip before converting to local coordinates. No window identifier,
// pointer position or client data reaches the planner.
fn ordinary_walls(state: &DesktopState, output: Rect) -> Option<Vec<Rect>> {
    let mut walls = theme_access::clipped_walls(state, output, path::LIMIT)?;
    for wall in &mut walls {
        wall.x -= output.x;
        wall.y -= output.y;
    }
    Some(walls)
}

pub(super) fn advance(state: &DesktopState, private: bool) {
    let theme = theme::current();
    let Some(spec) = theme.route.as_ref().filter(|_| {
        !private && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        ROUTES.with(|r| r.borrow_mut().take());
        return;
    };
    let now = motion_clock();
    ROUTES.with(|r| {
        let mut held = r.borrow_mut();
        let mut previous = held
            .take()
            .filter(|routes| Arc::ptr_eq(&routes.theme, &theme))
            .map(|routes| routes.outputs)
            .unwrap_or_default();
        let mut outputs = Vec::new();
        for (index, display) in state.displays.iter().enumerate() {
            if display.mirror_of.is_some()
                || !living_background::output_shows_built_in(state, index)
            {
                continue;
            }
            let grid = OutputGrid::of(state, index);
            let o = grid.output;
            let width = grid.device_offset(o.width);
            let height = grid.device_offset(o.height);
            if o.width < 640
                || o.height < 360
                || width.max(height) > MAX_RASTER_IMAGE_EXTENT as i32
                || width as usize * height as usize > MAX_RASTER_IMAGE_PIXELS
            {
                continue;
            }
            let Some(walls) = ordinary_walls(state, o) else {
                continue;
            };
            let mut journey = if let Some(i) = previous.iter().position(|old| old.grid == grid) {
                previous.swap_remove(i)
            } else {
                let trip = Trip::new(o.width as f32, o.height as f32, now, spec);
                Journey {
                    grid,
                    landscape: paint::landscape(grid, &trip.track, spec),
                    trip,
                    rails: vec![],
                    vehicles: vec![],
                }
            };
            journey.advance(now, spec, walls);
            outputs.push(journey);
            if outputs.len() == 2 {
                break;
            }
        }
        if !outputs.is_empty() {
            *held = Some(Routes {
                theme: Arc::clone(&theme),
                outputs,
            });
        }
    });
}

pub(super) fn append(state: &mut DesktopState) {
    ROUTES.with(|held| {
        let held = held.borrow();
        let Some(routes) = held.as_ref() else {
            return;
        };
        let count = state.background_rasters.len();
        let before = state.background.len() as u32;
        state.background_rasters.extend(
            routes
                .outputs
                .iter()
                .flat_map(Journey::layers)
                .cloned()
                .map(|mut layer| {
                    layer.solid_elements_before = before;
                    layer
                }),
        );
        // The desktop must always have room for its real controls. Drop
        // this optional art as one unit if either composition is full.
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
            state.background_rasters.truncate(count);
        }
    });
}
