//! Shared raised and sunken edges.
use crate::{canvas::Canvas, geom::Rect};
/// The edges of a box standing out of a window or sunk into it: how thick
/// they are, the tone of the two facing the light at the top left, and the
/// tone of the two facing away from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bevel {
    pub thickness: i32,
    pub light: u32,
    pub shadow: u32,
}

impl Bevel {
    pub fn raised(self, canvas: &mut Canvas, rect: Rect, face: u32) {
        canvas.fill(rect, face);
        canvas.bevel(rect, self.thickness, self.light, self.shadow);
    }

    pub fn sunken(self, canvas: &mut Canvas, rect: Rect, face: u32) {
        canvas.fill(rect, face);
        canvas.bevel(rect, self.thickness, self.shadow, self.light);
    }
}
