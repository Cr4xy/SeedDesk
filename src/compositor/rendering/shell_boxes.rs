//! Shaped boxes in the retained shell texture and its direct GLES fallback.
use super::*;
use crate::desktop_protocol::{SceneBox, SceneRect, ShapedBox};
use smithay::backend::renderer::gles::GlesPixelProgram;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShellBox {
    pub(super) solid_runs_before: usize,
    pub(super) value: ShapedBox,
    pub(super) grid: scene::OutputGrid,
    /// Device clip rectangles; empty means unclipped (drawn whole).
    pub(super) clip: Vec<SmithayRectangle<i32, Physical>>,
}
impl ShellBox {
    pub(super) fn bounds(&self) -> SmithayRectangle<i32, Physical> {
        if let Some(bounds) = self.clip.iter().copied().reduce(SmithayRectangle::merge) {
            return bounds;
        }
        let r = scene::device_rect(self.value.drawn_extent(), self.grid)
            .expect("a placed box reaches its output");
        SmithayRectangle::new((r.x, r.y).into(), (r.width, r.height).into())
    }

    #[cfg(test)]
    fn draws_at(&self, x: i32, y: i32) -> bool {
        self.clip.is_empty()
            || self
                .clip
                .iter()
                .any(|rectangle| rectangle.contains(SmithayPoint::from((x, y))))
    }
}

/// Returns None if culled from this output, or Some([]) if drawn unclipped.
pub(super) fn placed_clip(
    shape: SceneRect,
    reach: SceneRect,
    clip: &[SceneRect],
    grid: scene::OutputGrid,
) -> Option<Vec<SmithayRectangle<i32, Physical>>> {
    if clip.is_empty() {
        return shape.fits(grid.rectangle).then(Vec::new);
    }
    if !clip.iter().all(|rectangle| rectangle.fits(grid.rectangle)) {
        return None;
    }
    let placed = clip
        .iter()
        .filter_map(|rectangle| rectangle.intersection(reach))
        .filter_map(|rectangle| scene::device_rect(rectangle, grid))
        .map(|r| SmithayRectangle::new((r.x, r.y).into(), (r.width, r.height).into()))
        .collect::<Vec<_>>();
    (!placed.is_empty()).then_some(placed)
}

/// `damage`, relative to `destination`, cut to a placement's device `clip`
/// as `mapping` lays it into the frame. Disjoint damage cut to disjoint
/// rectangles stays disjoint, so nothing is blended twice.
pub(super) fn clipped_damage(
    damage: Vec<SmithayRectangle<i32, Physical>>,
    clip: &[SmithayRectangle<i32, Physical>],
    mapping: ShellPaintMap,
    destination: SmithayRectangle<i32, Physical>,
) -> Vec<SmithayRectangle<i32, Physical>> {
    if clip.is_empty() {
        return damage;
    }
    let clip = clip
        .iter()
        .filter_map(|rectangle| mapping.rectangle(*rectangle).intersection(destination))
        .map(|mut rectangle| {
            rectangle.loc -= destination.loc;
            rectangle
        })
        .collect::<Vec<_>>();
    damage
        .iter()
        .flat_map(|region| clip.iter().filter_map(|cut| region.intersection(*cut)))
        .collect()
}

pub(super) fn collect_boxes(
    solids: &[SolidSceneElement],
    boxes: &[SceneBox],
    grid: scene::OutputGrid,
) -> Vec<ShellBox> {
    if boxes.is_empty() {
        return Vec::new();
    }
    let mut result = Vec::new();
    let mut index = 0;
    let mut runs = 0;
    for insertion in 0..=solids.len() {
        while index < boxes.len() && boxes[index].solid_elements_before as usize == insertion {
            let placement = &boxes[index];
            if let Some(clip) = placed_clip(
                placement.value.shape.rectangle,
                placement.value.drawn_extent(),
                &placement.clip,
                grid,
            ) {
                result.push(ShellBox {
                    solid_runs_before: runs,
                    value: placement.value.clone(),
                    grid,
                    clip,
                });
            }
            index += 1;
        }
        if let Some(solid) = solids.get(insertion) {
            runs += usize::from(scene::device_rect(solid.rectangle, grid).is_some());
        }
    }
    result
}

pub(super) fn visit_with_boxes<E>(
    runs: &[ShellRun],
    rasters: &[ShellRaster],
    boxes: &[ShellBox],
    mut visit: impl FnMut(ShellPaintPrimitive<'_>) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    if boxes.is_empty() {
        return visit_shell_painters_order(runs, rasters, visit);
    }
    let (mut raster, mut shaped) = (rasters.len(), boxes.len());
    for insertion in (0..=runs.len()).rev() {
        if let Some(run) = runs.get(insertion) {
            visit(ShellPaintPrimitive::Solid(run))?;
        }
        // At a shared slot boxes are below rasters. An ordering solid placed
        // by the generation separates operations that need the opposite order.
        while shaped > 0 && boxes[shaped - 1].solid_runs_before == insertion {
            shaped -= 1;
            visit(ShellPaintPrimitive::Box(&boxes[shaped]))?;
        }
        while raster > 0 && rasters[raster - 1].solid_runs_before == insertion {
            raster -= 1;
            visit(ShellPaintPrimitive::Raster(raster, &rasters[raster]))?;
        }
    }
    Ok(())
}

pub(super) fn paint_box(
    value: &ShellBox,
    program: &GlesPixelProgram,
    frame: &mut <GlesRenderer as RendererSuper>::Frame<'_, '_>,
    mapping: ShellPaintMap,
    damage: &[SmithayRectangle<i32, Physical>],
) -> Result<(), <GlesRenderer as RendererSuper>::Error> {
    let element = gpu::box_element(&value.value, value.grid, program);
    let destination = mapping.rectangle(element.geometry((1.0, 1.0).into()));
    let reached = clipped_damage(
        raster_texture_damage(destination, mapping.destination, damage),
        &value.clip,
        mapping,
        destination,
    );
    if reached.is_empty() {
        return Ok(());
    }
    element.draw(frame, element.src(), destination, &reached, &[])
}

#[cfg(test)]
pub(super) fn paint_box_cpu<R: Renderer>(
    value: &ShellBox,
    frame: &mut R::Frame<'_, '_>,
    mapping: ShellPaintMap,
    damage: &[SmithayRectangle<i32, Physical>],
    recorder: &performance::Recorder,
) -> Result<(), R::Error> {
    use crate::generation_primitives::reference::{draw_shaped_box, RgbaCanvas};
    let bounds = value.bounds();
    let grid = value.grid;
    let coordinate = |pixel: i32, origin: i32| {
        (i64::from(origin) * 1024
            + (i64::from(pixel) * 102400 + i64::from(grid.scale_percent) / 2)
                / i64::from(grid.scale_percent)) as i32
    };
    let mut batch = SolidBatch::default();
    // A short stripe bounds scratch memory independently of output area.
    for top in (bounds.loc.y..bounds.loc.y + bounds.size.h).step_by(8) {
        let height = 8.min(bounds.loc.y + bounds.size.h - top);
        let mut pixels = vec![0; bounds.size.w as usize * height as usize * 4];
        let left = coordinate(bounds.loc.x, grid.rectangle.x);
        let y = coordinate(top, grid.rectangle.y);
        draw_shaped_box(
            &mut RgbaCanvas {
                pixels: &mut pixels,
                size: [bounds.size.w as u32, height as u32],
                viewport: SceneRect {
                    x: left,
                    y,
                    width: coordinate(bounds.loc.x + bounds.size.w, grid.rectangle.x) - left,
                    height: coordinate(top + height, grid.rectangle.y) - y,
                },
                scale_percent: grid.scale_percent,
            },
            &value.value,
        )
        .expect("a validated box draws on its reference");
        for row in 0..height {
            for col in 0..bounds.size.w {
                let at = ((row * bounds.size.w + col) * 4) as usize;
                let mut rgba: [u8; 4] = pixels[at..at + 4].try_into().unwrap();
                if rgba[3] == 0 || !value.draws_at(bounds.loc.x + col, top + row) {
                    continue;
                }
                for channel in &mut rgba[..3] {
                    *channel = (u16::from(*channel) * u16::from(pixels[at + 3]) + 127)
                        .div_euclid(255) as u8;
                }
                if !batch.holds(rgba) {
                    draw_solid_batch::<R>(&mut batch, frame, recorder)?;
                    batch.open(rgba);
                }
                let rectangle = mapping.rectangle(SmithayRectangle::new(
                    (bounds.loc.x + col, top + row).into(),
                    (1, 1).into(),
                ));
                batch.push(
                    rectangle,
                    damage
                        .iter()
                        .map(|r| SmithayRectangle::new(r.loc + mapping.destination, r.size)),
                );
            }
        }
    }
    draw_solid_batch::<R>(&mut batch, frame, recorder)
}
