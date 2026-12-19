//! The parts an output's declared shell art is cut into, and how many of them
//! keep a texture there.
use super::*;
use crate::desktop_protocol::{SceneBackdrop, SceneBox, ScenePresentation};

/// What cuts the art: a backdrop placed among it, or either end of a run
/// presented apart.
pub(super) enum Cut<'a> {
    Ends,
    Backdrop(&'a SceneBackdrop),
    Starts(&'a ScenePresentation),
}

pub(super) fn placed_backdrops(
    backdrops: &[SceneBackdrop],
    grid: scene::OutputGrid,
) -> Vec<&SceneBackdrop> {
    backdrops
        .iter()
        .filter(|placement| {
            placed_clip(
                placement.value.shape.rectangle,
                placement.value.shape.rectangle,
                &placement.clip,
                grid,
            )
            .is_some()
        })
        .collect()
}

/// The runs presented apart on this output. A run that draws nothing here is
/// composed where it stands: it shows on another output, and cutting this one
/// at it would only cost a texture.
pub(super) fn presented_runs<'a>(
    presentations: &'a [ScenePresentation],
    scene: &[SolidSceneElement],
    grid: scene::OutputGrid,
) -> Vec<&'a ScenePresentation> {
    presentations
        .iter()
        .filter(|presentation| {
            let [start, end] = presentation.solid_elements.map(|value| value as usize);
            scene.get(start..end).is_some_and(|run| {
                run.iter()
                    .any(|solid| solid.rectangle.intersects(grid.rectangle))
            })
        })
        .collect()
}

/// Every cut through the art, front to back, with the solid it stands before.
/// At one insertion point a run's end comes first, then a backdrop, then a
/// run's start.
pub(super) fn cut_art<'a>(
    solids: usize,
    placed: &[&'a SceneBackdrop],
    presented: &[&'a ScenePresentation],
) -> Vec<(usize, Cut<'a>)> {
    let mut cuts = placed
        .iter()
        .map(|placement| {
            (
                (placement.solid_elements_before as usize).min(solids),
                Cut::Backdrop(placement),
            )
        })
        .chain(presented.iter().flat_map(|presentation| {
            let [start, end] = presentation.solid_elements.map(|value| value as usize);
            [(start, Cut::Starts(presentation)), (end, Cut::Ends)]
        }))
        .collect::<Vec<_>>();
    cuts.sort_by_key(|(at, cut)| {
        let order = match cut {
            Cut::Ends => 0,
            Cut::Backdrop(_) => 1,
            Cut::Starts(_) => 2,
        };
        (*at, order)
    });
    cuts
}

/// The art between two neighbouring cuts: part zero stands in front of the
/// first, and the last part behind the last one.
pub(super) struct ArtPart {
    pub(super) start: usize,
    pub(super) end: Option<usize>,
    first: bool,
    presented: bool,
    after_run: bool,
    before_run: bool,
}

impl ArtPart {
    pub(super) fn between(cuts: &[(usize, Cut<'_>)], part: usize) -> Self {
        let opened = part.checked_sub(1).map(|index| &cuts[index]);
        let closed = cuts.get(part);
        Self {
            start: opened.map_or(0, |(at, _)| *at),
            end: closed.map(|(at, _)| *at),
            first: opened.is_none(),
            presented: matches!(opened, Some((_, Cut::Starts(_)))),
            after_run: matches!(opened, Some((_, Cut::Ends))),
            before_run: matches!(closed, Some((_, Cut::Starts(_)))),
        }
    }

    pub(super) fn solids<'a>(&self, scene: &'a [SolidSceneElement]) -> &'a [SolidSceneElement] {
        &scene[self.start.min(scene.len())..self.end.unwrap_or(scene.len()).max(self.start)]
    }

    pub(super) fn holds_raster(&self, at: usize) -> bool {
        if self.presented {
            self.strictly_holds(at)
        } else {
            (self.first || at > self.start || (self.after_run && at == self.start))
                && self.end.is_none_or(|end| at <= end)
        }
    }

    pub(super) fn holds_box(&self, at: usize) -> bool {
        if self.presented {
            self.strictly_holds(at)
        } else {
            at >= self.start
                && self
                    .end
                    .is_none_or(|end| at < end || (self.before_run && at == end))
        }
    }

    fn strictly_holds(&self, at: usize) -> bool {
        self.start < at && self.end.is_some_and(|end| at < end)
    }

    fn draws_anything(
        &self,
        scene: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        boxes: &[SceneBox],
        grid: scene::OutputGrid,
    ) -> bool {
        let solids = self.solids(scene);
        let lands = |rectangle| scene::device_rect(rectangle, grid).is_some();
        solids.iter().any(|solid| lands(solid.rectangle))
            || rasters.iter().any(|raster| {
                self.holds_raster(raster.solid_elements_before as usize) && lands(raster.rectangle)
            })
            || boxes.iter().any(|placement| {
                self.holds_box(placement.solid_elements_before as usize)
                    && placed_clip(
                        placement.value.shape.rectangle,
                        placement.value.drawn_extent(),
                        &placement.clip,
                        grid,
                    )
                    .is_some()
            })
    }
}

/// Counts retained textures on `grid` (one per non-empty part), matching [`ShellArtState`] without
/// composing.
/// The input lists are the validated generation slices in insertion order.
pub(super) fn kept_textures(
    scene: &[SolidSceneElement],
    rasters: &[RasterSceneElement],
    boxes: &[SceneBox],
    backdrops: &[SceneBackdrop],
    presentations: &[ScenePresentation],
    grid: scene::OutputGrid,
) -> usize {
    let cuts = cut_art(
        scene.len(),
        &placed_backdrops(backdrops, grid),
        &presented_runs(presentations, scene, grid),
    );
    (0..=cuts.len())
        .filter(|part| ArtPart::between(&cuts, *part).draws_anything(scene, rasters, boxes, grid))
        .count()
}

#[cfg(test)]
#[path = "art_parts_tests.rs"]
mod tests;
