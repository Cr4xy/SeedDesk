//! A passive, window-perforated writing desk. All geometry lives in this
//! generation and is obtained only once the final composition allows it.

use super::*;
use fit::{Board, Grid};
use seeddesk_ui::appearance::{
    self as visual,
    theme::{
        self,
        inlay::{Inlay, Motif, Preference},
    },
};

mod fit;
mod paint;
#[cfg(test)]
mod tests;

const MAX_WINDOWS: usize = 24;

struct Cabinet {
    display: String,
    output: OutputGrid,
    area: Rect,
    board: Board,
    stock: paint::Stock,
    images: Vec<RasterSceneElement>,
}

impl Cabinet {
    fn new(
        display: &str,
        output: OutputGrid,
        area: Rect,
        spec: Inlay,
        walls: &[Rect],
        other: Option<&Self>,
    ) -> Option<Self> {
        let grid = Grid::new(area, spec)?;
        let board = Board::new(grid, walls);
        let stock = paint::Stock::new(output, grid, spec, other.map(|c| &c.stock));
        let images = stock.lay(&board);
        Some(Self {
            display: display.to_owned(),
            output,
            area,
            board,
            stock,
            images,
        })
    }

    fn advance(&mut self, now: u64, spec: Inlay, walls: &[Rect]) {
        if self.board.advance(now, walls, spec) {
            self.images = self.stock.lay(&self.board);
        }
    }
}

struct Workshop {
    theme: Arc<theme::Theme>,
    access: theme_access::Access,
    cabinets: Vec<Cabinet>,
}

thread_local! {
    static DESK: RefCell<Option<Workshop>> = const { RefCell::new(None) };
}

pub(super) fn discard() {
    DESK.with(|desk| *desk.borrow_mut() = None);
}

pub(super) fn retiring() -> bool {
    shown_text::holding() && DESK.with(|desk| desk.borrow().is_some())
}

fn cuts(state: &DesktopState, area: Rect) -> Option<Vec<Rect>> {
    let walls = theme_access::window_extents(state)
        .filter(|&r| SceneRect::from_logical(r).intersects(area))
        .take(MAX_WINDOWS + 1)
        .collect::<Vec<_>>();
    (walls.len() <= MAX_WINDOWS).then_some(walls)
}

pub(super) fn advance(state: &DesktopState, private: bool) {
    let theme = theme::current();
    let Some(spec) = theme.inlay.filter(|_| {
        !private
            && !shown_text::holding()
            && state.appearance.held_desktop_frame.is_none()
            && !theme_audio_policy::paused(state)
            && theme_access::allows(state, theme_access::Operation::ReactToWindows)
    }) else {
        discard();
        return;
    };
    let now = motion_clock();
    DESK.with(|slot| {
        let mut slot = slot.borrow_mut();
        let mut previous = slot
            .take()
            .filter(|old| Arc::ptr_eq(&old.theme, &theme) && old.access == state.theme_access)
            .map(|old| old.cabinets)
            .unwrap_or_default();
        let mut cabinets = Vec::new();
        for (index, (rect, display)) in shell_outputs(state)
            .into_iter()
            .zip(&state.displays)
            .enumerate()
        {
            if display.mirror_of.is_some()
                || !living_background::output_shows_built_in(state, index)
            {
                continue;
            }
            let area = work_area(rect);
            let output = OutputGrid::of(state, index);
            let w = output.device_offset(output.output.width);
            let h = output.device_offset(output.output.height);
            if area.width < 360
                || area.height < 240
                || w.max(h) > MAX_RASTER_IMAGE_EXTENT as i32
                || w as usize * h as usize > MAX_RASTER_IMAGE_PIXELS
            {
                continue;
            }
            let Some(walls) = cuts(state, area) else {
                continue;
            };
            let cabinet = if let Some(i) = previous
                .iter()
                .position(|p| p.output == output && p.area == area && p.display == display.name)
            {
                let mut cabinet = previous.swap_remove(i);
                cabinet.advance(now, spec, &walls);
                cabinet
            } else if let Some(cabinet) =
                Cabinet::new(&display.name, output, area, spec, &walls, cabinets.first())
            {
                cabinet
            } else {
                continue;
            };
            if cabinet.board.current().is_some() {
                redraw_motion_in(visual::motion::frame_micros());
            }
            cabinets.push(cabinet);
            if cabinets.len() == 2 {
                break;
            }
        }
        if !cabinets.is_empty() {
            *slot = Some(Workshop {
                theme,
                access: state.theme_access.clone(),
                cabinets,
            });
        }
    });
}

pub(super) fn append(state: &mut DesktopState) {
    DESK.with(|slot| {
        let slot = slot.borrow();
        let Some(desk) = slot.as_ref() else {
            return;
        };
        let layers = desk.cabinets.iter().flat_map(|c| &c.images);
        backgrounds::append_layers(state, layers);
    });
}
