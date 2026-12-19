//! Passive measurements on the built-in desktop. Solve anew on composition:
//! neither a previous layout nor its window geometry survives in the solver.
use super::*;
use seeddesk_ui::appearance::{
    self as visual,
    theme::{
        self,
        dimensions::{Axes, Dimensions},
    },
};

mod ink;
mod layout;
#[cfg(test)]
mod tests;

const MAX_OUTPUTS: usize = 4;
const MAX_WINDOWS: usize = 24;
const MAX_BYTES: usize = 4 * 1024 * 1024;

// The grid is filled in columns from the left. Keep the occupied strip
// clear, including the rest of its last tile and any note below it. Only
// already composed geometry enters here, never directory entries or names.
fn sheet(state: &DesktopState, index: usize, output: ShellOutput) -> Option<Rect> {
    let mut area = work_area(output);
    if !living_background::output_shows_built_in(state, index)
        || state
            .displays
            .get(index)
            .is_some_and(|d| d.mirror_of.is_some())
        || state
            .background_rasters
            .iter()
            .any(|image| image.rectangle.intersects(area))
    {
        return None;
    }
    let mut inset = DESKTOP_MARGIN;
    if primary_display(state) == Some(index) {
        let unit = i64::from(SCENE_UNITS_PER_PIXEL);
        for element in &state.background {
            if element.rectangle.intersects(area) {
                let right = (element.rectangle.right() + unit - 1).div_euclid(unit) as i32;
                let step = DESKTOP_TILE_WIDTH + DESKTOP_TILE_GAP;
                let columns = (right - area.x - DESKTOP_MARGIN + step - 1).div_euclid(step);
                inset = inset.max(DESKTOP_MARGIN + step * columns);
            }
        }
    }
    area.x += inset;
    area.y += DESKTOP_MARGIN;
    area.width -= inset + DESKTOP_MARGIN;
    area.height -= 2 * DESKTOP_MARGIN;
    (area.width > 0 && area.height > 0).then_some(area)
}

fn windows(state: &DesktopState, area: Rect) -> Option<Vec<Rect>> {
    // Do not clip windows to area; clipped edges would be measured as real window edges.
    let walls: Vec<_> = theme_access::window_extents(state)
        .filter(|&r| SceneRect::from_logical(r).intersects(area))
        .take(MAX_WINDOWS + 1)
        .collect();
    (2..=MAX_WINDOWS).contains(&walls.len()).then_some(walls)
}

pub(super) fn append(state: &mut DesktopState, private_input: bool) {
    let Some(spec) = theme::current().dimensions else {
        return;
    };
    if private_input
        || shown_text::holding()
        || !theme_access::allows(state, theme_access::Operation::ReactToWindows)
    {
        return;
    }
    let mut art = ink::Art::default();
    for (index, output) in shell_outputs(state)
        .into_iter()
        .enumerate()
        .take(MAX_OUTPUTS)
    {
        let Some(area) = sheet(state, index, output) else {
            continue;
        };
        let mut walls = windows(state, area).unwrap_or_default();
        let grid = OutputGrid::of(state, index);
        let Some(print) = ink::draw(spec, area, grid, &mut walls) else {
            continue;
        };
        art.solids.extend(print.solids);
        art.images.extend(print.images);
    }
    if (art.solids.is_empty() && art.images.is_empty()) || !fits(state, &art) {
        return;
    }
    // Front to back: icons, lettering, witnesses and graph paper.
    let before = state.background.len() as u32;
    state.background.extend(art.solids);
    state
        .background_rasters
        .extend(art.images.into_iter().map(|mut r| {
            r.solid_elements_before = before;
            r
        }));
}

// Optional art gives way as a whole before real controls lose detail.
fn fits(state: &DesktopState, art: &ink::Art) -> bool {
    let bytes = art
        .images
        .iter()
        .map(|r| r.image.pixels.len())
        .sum::<usize>();
    bytes <= MAX_BYTES && backgrounds::art_fits(state, art.solids.len(), art.images.len(), bytes)
}
