//! A painter that only writes down what it is asked to draw.

use super::super::theme::{Color, FaceRole};
use super::{Area, Corners, Icon, Painter, Part, Point, Shaped, Text};

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Fill(Part, Area, Color),
    Shaped(Part, Shaped),
    Stroke(Part, Point, Point, f32, Color),
    Polygon(Part, Vec<Point>, Color),
    Text(Part, Area, String, Color, FaceRole),
    Image(Part, Area, u32, u32),
    Icon(Part, Area, Icon, Color),
    Backdrop(Part, Area, Corners, f32, Color),
}

/// Every operation a skin asked for, in order: what a test compares, and
/// what a painter that draws later — a display list for the graphics card —
/// can be built from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    pub ops: Vec<Op>,
    part: Part,
}

impl Recording {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Painter for Recording {
    fn part(&mut self, part: Part) {
        self.part = part;
    }

    fn fill(&mut self, area: Area, color: Color) {
        self.ops.push(Op::Fill(self.part, area, color));
    }

    fn shaped(&mut self, shaped: &Shaped) {
        self.ops.push(Op::Shaped(self.part, *shaped));
    }

    fn stroke(&mut self, from: Point, to: Point, width: f32, color: Color) {
        self.ops.push(Op::Stroke(self.part, from, to, width, color));
    }

    fn polygon(&mut self, points: &[Point], color: Color) {
        self.ops
            .push(Op::Polygon(self.part, points.to_vec(), color));
    }

    fn text(&mut self, area: Area, text: &Text<'_>) {
        self.ops.push(Op::Text(
            self.part,
            area,
            text.text.to_owned(),
            text.color,
            text.face,
        ));
    }

    fn image(&mut self, area: Area, image: &super::Image<'_>) {
        self.ops
            .push(Op::Image(self.part, area, image.width, image.height));
    }

    fn icon(&mut self, area: Area, icon: Icon, color: Color) {
        self.ops.push(Op::Icon(self.part, area, icon, color));
    }

    fn backdrop(&mut self, area: Area, corners: Corners, blur: f32, tint: Color) {
        self.ops
            .push(Op::Backdrop(self.part, area, corners, blur, tint));
    }
}
