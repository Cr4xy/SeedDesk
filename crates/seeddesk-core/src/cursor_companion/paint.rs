//! The companion put into the pointer's drawing.
//!
//! The creature is drawn as part of the pointer, so it stands in front of
//! every window and keeps pace with the pointer on every path the pointer
//! takes, the hardware cursor plane included, while the arrow itself stays
//! the foremost thing: the creature runs behind it. Sitting on the pointer
//! it is split, its far foot behind the arrow and the rest of it in front, so
//! it really sits astride the arrow's edge rather than being laid over it.
//!
//! Its drawings are kept for the looks it was last drawn in: a creature
//! breathing, blinking or running cycles through a handful, and drawing one
//! is the only real work here.

use super::art::{self, Density, Look};
use super::behaviour::{Appearance, Decoration};
use super::raster::DeviceRun;
use crate::desktop_protocol::CursorSpan;
use crate::model::Point;
use crate::scene::OutputGrid;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// The most drawings kept. A tumble passes through a few dozen turns; the
/// creature's ordinary life needs far fewer.
const KEPT_DRAWINGS: usize = 96;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    look: Look,
    side: bool,
    mirror: bool,
    size_percent: u32,
    scale_percent: u32,
}

/// A drawing: what lies behind the pointer and what in front of it.
type Drawing = Arc<(Vec<DeviceRun>, Vec<DeviceRun>)>;

#[derive(Default)]
pub struct CompanionPainter {
    kept: HashMap<Key, Drawing>,
    order: VecDeque<Key>,
}

impl std::fmt::Debug for CompanionPainter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompanionPainter")
            .field("kept", &self.kept.len())
            .finish()
    }
}

impl CompanionPainter {
    fn drawing(&mut self, key: Key) -> Drawing {
        if let Some(drawing) = self.kept.get(&key) {
            return Arc::clone(drawing);
        }
        let density = Density::of(key.size_percent, key.scale_percent);
        let drawing = Arc::new(if key.side {
            art::draw_side(&key.look, density)
        } else {
            (art::draw(&key.look, density, key.mirror), Vec::new())
        });
        if self.order.len() >= KEPT_DRAWINGS {
            if let Some(oldest) = self.order.pop_front() {
                self.kept.remove(&oldest);
            }
        }
        self.order.push_back(key);
        self.kept.insert(key, Arc::clone(&drawing));
        drawing
    }

    /// Composes `appearance` into `cursor` (hotspot at `pointer` on `grid`) at `size_percent` of
    /// designed size.
    /// Layer order (front to back): sitting near side, pointer, marks around creature, then
    /// creature (or sitting far foot).
    #[must_use]
    pub fn compose(
        &mut self,
        appearance: &Appearance,
        pointer: Point,
        grid: OutputGrid,
        cursor: &[CursorSpan],
        size_percent: u32,
    ) -> Vec<CursorSpan> {
        let scale_percent = grid.scale_percent;
        let device = |logical: [f64; 2]| {
            [
                (grid.device_pixel_of_logical(logical[0], grid.rectangle.x)
                    - grid.device_pixel_of_logical(pointer.x, grid.rectangle.x))
                    as i32,
                (grid.device_pixel_of_logical(logical[1], grid.rectangle.y)
                    - grid.device_pixel_of_logical(pointer.y, grid.rectangle.y))
                    as i32,
            ]
        };
        let drawing = self.drawing(Key {
            look: appearance.look,
            side: appearance.side,
            mirror: appearance.mirror,
            size_percent,
            scale_percent,
        });
        let origin = device(appearance.at);
        let density = Density::of(size_percent, scale_percent);
        let place = |runs: &[DeviceRun], origin: [i32; 2], into: &mut Vec<CursorSpan>| {
            into.extend(runs.iter().map(|run| run.span(origin, scale_percent)));
        };
        let mut spans = Vec::with_capacity(cursor.len() + drawing.0.len() + drawing.1.len());
        if appearance.side {
            place(&drawing.1, origin, &mut spans);
        }
        spans.extend_from_slice(cursor);
        for decoration in &appearance.decorations {
            // Each mark is drawn about its own centre, placed on whole
            // device pixels.
            let (runs, at) = match *decoration {
                Decoration::Sleep(size, at) => {
                    (art::draw_sleep_letter(size, [0.0; 2], density), at)
                }
                Decoration::Star(at) => (art::draw_star([0.0; 2], density), at),
                Decoration::Spark(at) => (art::draw_spark([0.0; 2], false, density), at),
                Decoration::Dot(at) => (art::draw_spark([0.0; 2], true, density), at),
                Decoration::Dust(at, radius, alpha) => {
                    (art::draw_dust([0.0; 2], radius, alpha, density), at)
                }
            };
            place(&runs, device(at), &mut spans);
        }
        place(&drawing.0, origin, &mut spans);
        spans
    }
}
