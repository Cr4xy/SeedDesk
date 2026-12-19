//! The host finds unused title-bar space while it already has the complete
//! uncut label, controls and visibility spans. Only after the final privacy
//! decision does it sample the print. No time, per-window state or input.

use super::*;
use seeddesk_ui::appearance::{self as visual, skin, theme::kinegram::Kinegram};

mod paint;

const MAX_PIECES: usize = 8;
const MAX_PIXELS: usize = 96 * 1024;

/// A region on one native grid. Each fragment reads the same frame of the
/// complete print, even across an output boundary or behind another window.
#[derive(Clone, Copy)]
struct Piece {
    behind: usize,
    registration: i32,
    clip: Rect,
    size: [i32; 2],
    offset: [i32; 2],
    extent: [i32; 2],
}

#[derive(Clone, Default)]
pub(super) struct Slots {
    plates: Vec<Plate>,
}

/// One title on every output it intersects. The composition already
/// supplies the grouping, so no window identifier has to travel with it.
#[derive(Clone, Default)]
pub(super) struct Plate {
    pieces: Vec<Piece>,
}

fn allowed(state: &DesktopState) -> bool {
    theme_access::allows(state, theme_access::Operation::ReactToWindows)
        && !theme_audio_policy::paused(state)
        && !visual::settling()
}

/// Use the fitted layout so both displays agree even where the name
/// falls entirely on one of them. Check ink overhangs and highlights
/// separately on the actual device grid.
pub(super) fn spare(
    bar: Rect,
    label: Rect,
    advance: i32,
    marks: &[SolidSceneElement],
) -> Option<Rect> {
    let left = label.x + advance + 10;
    if marks
        .iter()
        .any(|m| m.rectangle.right() > i64::from(left - 4) * i64::from(SCENE_UNITS_PER_PIXEL))
    {
        return None;
    }
    let margin = 3.max(edge_width() + 1).max(focus_border_width() + 1);
    let height = (label.height - 2 * margin)
        .min((label.right() - 4 - left) / 4)
        .min(36);
    // Multiples of four give the same device extent at every quarter
    // scale, regardless of the origin's fractional pixel alignment.
    let height = height / 4 * 4;
    (height >= 20).then(|| Rect {
        // Align to the frame, independent of fractional glyph rounding.
        x: (bar.x + (bar.width - height * 4) / 2).clamp(left, label.right() - 4 - height * 4),
        y: label.y + (label.height - height) / 2,
        width: height * 4,
        height,
    })
}

impl Plate {
    pub(super) fn place(
        &mut self,
        state: &DesktopState,
        window: &DesktopWindow,
        grid: OutputGrid,
        strip: Rect,
        spans: &[Rect],
        behind: usize,
    ) {
        // A presentation run can move between compositions. Never leave
        // a raster standing over it or over its old frame.
        if !allowed(state)
            || !theme_access::ordinary_window(window)
            || window.presentation.fullscreen
            || window.decoration != WindowDecoration::Server
            || state
                .remote_input
                .iter()
                .any(|remote| remote.window == window.id)
            || window_moving(state, window.id)
        {
            return;
        }
        let size = [
            grid.device_x(strip.right()) - grid.device_x(strip.x),
            grid.device_y(strip.bottom()) - grid.device_y(strip.y),
        ];
        // Only the title itself may contain the print. Never borrow the
        // skin's cast or the room reserved for any other surface.
        let Some(on_output) = rectangle_intersection(strip, grid.output) else {
            return;
        };

        for clip in spans
            .iter()
            .filter_map(|&span| rectangle_intersection(on_output, span))
        {
            let width = grid.device_x(clip.right()) - grid.device_x(clip.x);
            let height = grid.device_y(clip.bottom()) - grid.device_y(clip.y);
            if width <= 0 || height <= 0 {
                continue;
            }
            // One excess piece records overflow for the entire plate,
            // including any grids still to come.
            if self.pieces.len() > MAX_PIECES {
                return;
            }
            self.pieces.push(Piece {
                behind,
                registration: window.rectangle.x,
                clip,
                size,
                offset: [
                    grid.device_x(clip.x) - grid.device_x(strip.x),
                    grid.device_y(clip.y) - grid.device_y(strip.y),
                ],
                extent: [width, height],
            });
        }
    }

    fn pixels(&self) -> usize {
        self.pieces
            .iter()
            .map(|p| p.extent[0] as usize * p.extent[1] as usize)
            .sum()
    }
}

impl Slots {
    fn count(&self) -> usize {
        self.plates.iter().map(|p| p.pieces.len()).sum()
    }

    fn pixels(&self) -> usize {
        self.plates.iter().map(Plate::pixels).sum()
    }

    pub(super) fn admit(&mut self, plate: Plate) {
        let count = plate.pieces.len();
        let pixels = plate.pixels();
        if count == 0 || count > MAX_PIECES || pixels > MAX_PIXELS {
            return;
        }
        // Submitted back to front. Never evict just one side of a seam
        // or one of the slits left by an occluder.
        while self.count() + count > MAX_PIECES || self.pixels() + pixels > MAX_PIXELS {
            self.plates.remove(0);
        }
        self.plates.push(plate);
    }

    fn reconstruct(self, print: &Kinegram) -> Vec<(Piece, Arc<RasterImage>)> {
        let mut sheets = paint::Sheets::default();
        let mut ready = Vec::new();
        for plate in self.plates.into_iter().rev() {
            if sheets.fits(print, &plate) {
                for piece in plate.pieces.into_iter().rev() {
                    ready.push((piece, sheets.sample(print, piece)));
                }
            }
        }
        ready
    }
}

/// Admission comes after the detail ladder so decoration can never evict
/// chrome. Only the visible composition receives images. Charge all pieces
/// to the busiest display even when they span several displays.
pub(super) fn finish(
    state: &DesktopState,
    private: bool,
    scene: &mut SceneComposition,
    capture: &mut SceneComposition,
    background: &[SolidSceneElement],
) {
    // Consume even on a late veto. Neither composition can replay the
    // placement if it is reused for another pass.
    capture.prints = Slots::default();
    let slots = std::mem::take(&mut scene.prints);
    if slots.plates.is_empty() || private || !allowed(state) {
        return;
    }
    let theme = shell_theme();
    let Some(print) = &theme.kinegram else { return };
    let mut cost = SceneCost::of(scene, capture, background, &state.outputs);
    cost.busiest += slots.count();
    cost.elements += slots.count();
    cost.rasters += slots.count();
    cost.raster_bytes = cost.raster_bytes.saturating_add(4 * slots.pixels());
    if !cost.fits() {
        return;
    }
    for (piece, image) in slots.reconstruct(print).into_iter().rev() {
        let at = scene
            .rasters
            .partition_point(|r| r.solids_behind <= piece.behind);
        scene.rasters.insert(
            at,
            PendingRasterSceneElement::new(
                piece.behind,
                SceneRect::from_logical(piece.clip),
                image,
                false,
            ),
        );
    }
}

pub(super) fn accepts(theme: &visual::theme::Theme, detail: SceneDetail) -> bool {
    theme.kinegram.is_some()
        && detail == SceneDetail::IMAGES
        && skin::Kind::TitleBar.variant(theme) == skin::STANDARD
}

#[cfg(test)]
mod tests;
