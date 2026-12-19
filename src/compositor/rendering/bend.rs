//! Presentations drawn bent: a window's surfaces, or a run of shell art,
//! drawn through the lattice of their presentation's deformation.
//!
//! The generation says how a presentation bends ([`Deformation`]); a frame
//! resolves it to one lattice at the moment it is presented. Each texture
//! the presentation holds is then drawn as a mesh of small cells
//! ([`TextureMesh`]) rather than one quad: every corner sampled where the
//! texture would be sampled unbent, and drawn where the lattice carries the
//! point it would stand at, before the presentation's own scale and move.
//! Window effects keep their place in the window, since every corner keeps
//! its texture coordinate.
use super::*;
use crate::desktop_protocol::Deformation;
use smithay::backend::renderer::gles::TextureMesh;
use std::sync::Arc;

/// The longest side of a cell of a bent texture's mesh, in physical pixels:
/// fine enough that a curl or a perspective reads as a curve, coarse enough
/// that a whole window is a few thousand triangles.
pub(in crate::compositor) const BEND_CELL: f64 = 12.0;

pub(in crate::compositor) const BEND_MOST_CELLS: u32 = 64;

#[derive(Clone, Debug)]
pub(in crate::compositor) struct Bend {
    deform: Arc<Deformation>,
    /// The output's top left, in logical pixels.
    origin: [f64; 2],
    /// Physical pixels to a logical one.
    scale: f64,
    /// The presentation's own scale about `pivot` and move after it, in the
    /// output's physical pixels, which follow the bend.
    pivot: [f64; 2],
    factor: [f64; 2],
    translation: [f64; 2],
}

impl Bend {
    /// `deform` as the output at `origin` and `scale` draws it, the
    /// presentation's own scale and move following it. Nothing for a
    /// deformation that holds no lattice.
    pub(in crate::compositor) fn new(
        deform: &Deformation,
        origin: Rect,
        scale: f64,
        pivot: [f64; 2],
        factor: [f64; 2],
        translation: [f64; 2],
    ) -> Option<Self> {
        (!deform.frames.is_empty() && scale > 0.0).then(|| Self {
            deform: Arc::new(deform.clone()),
            origin: [f64::from(origin.x), f64::from(origin.y)],
            scale,
            pivot,
            factor,
            translation,
        })
    }

    /// Where the output's physical `point`, as it would be drawn unbent and
    /// unmoved, is drawn, and how it is shaded.
    pub(in crate::compositor) fn place(&self, point: [f64; 2]) -> ([f64; 2], f32) {
        let unit = f64::from(SCENE_UNITS_PER_PIXEL);
        let scene = [0, 1].map(|axis| (self.origin[axis] + point[axis] / self.scale) * unit);
        let (moved, shade) = self.deform.displacement(scene);
        let placed = [0, 1].map(|axis| {
            let bent = point[axis] + moved[axis] / unit * self.scale;
            self.pivot[axis]
                + (bent - self.pivot[axis]) * self.factor[axis]
                + self.translation[axis]
        });
        (placed, shade)
    }

    pub(in crate::compositor) fn mesh(
        &self,
        clip: Vec<SmithayRectangle<i32, Physical>>,
    ) -> TextureMesh {
        let bend = self.clone();
        TextureMesh {
            place: Arc::new(move |point| bend.place(point)),
            cell: BEND_CELL,
            most_cells: BEND_MOST_CELLS,
            clip,
        }
    }

    /// The output rectangle a texture drawn at `rect` unbent is drawn within
    /// once bent: around every corner of the very mesh the renderer cuts it
    /// into, and a pixel more for the edge's rounding.
    pub(in crate::compositor) fn bounds(
        &self,
        rect: SmithayRectangle<i32, Physical>,
    ) -> SmithayRectangle<i32, Physical> {
        let cells =
            |length: i32| ((f64::from(length) / BEND_CELL).ceil() as u32).clamp(1, BEND_MOST_CELLS);
        let (across, down) = (cells(rect.size.w), cells(rect.size.h));
        let mut low = [f64::INFINITY; 2];
        let mut high = [f64::NEG_INFINITY; 2];
        for row in 0..=down {
            for column in 0..=across {
                let point = [
                    f64::from(rect.loc.x)
                        + f64::from(rect.size.w) * f64::from(column) / f64::from(across),
                    f64::from(rect.loc.y)
                        + f64::from(rect.size.h) * f64::from(row) / f64::from(down),
                ];
                let (placed, _) = self.place(point);
                for axis in 0..2 {
                    low[axis] = low[axis].min(placed[axis]);
                    high[axis] = high[axis].max(placed[axis]);
                }
            }
        }
        if !low.iter().chain(&high).all(|value| value.is_finite()) {
            return SmithayRectangle::new(rect.loc, (0, 0).into());
        }
        let left = low[0].floor() as i32 - 1;
        let top = low[1].floor() as i32 - 1;
        let right = high[0].ceil() as i32 + 1;
        let bottom = high[1].ceil() as i32 + 1;
        SmithayRectangle::new((left, top).into(), (right - left, bottom - top).into())
    }
}

/// The rectangles of the output `damage` covers, each given relative to
/// `dst`, where a bent element is told to draw: the mesh's clip.
pub(in crate::compositor) fn bend_clip(
    dst: SmithayRectangle<i32, Physical>,
    damage: &[SmithayRectangle<i32, Physical>],
) -> Vec<SmithayRectangle<i32, Physical>> {
    damage
        .iter()
        .map(|rect| SmithayRectangle::new(rect.loc + dst.loc, rect.size))
        .collect()
}
