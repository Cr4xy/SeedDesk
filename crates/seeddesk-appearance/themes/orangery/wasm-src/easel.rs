//! Pigments, and the drawing board: from the drawing's units to the output's
//! logical pixels.

use seeddesk_theme_kit::math::{clamp01, floor};
use seeddesk_theme_sdk::{
    emit_sdf_box, rgba_u32, scale_factor, viewport_size, DecorationLayer, LineJoin, PathStyle,
    Rect, Stroke, VectorPathBuilder,
};

const LAYER: DecorationLayer = DecorationLayer::Background;

/// The part of an output the plant and its house are drawn for.
pub const DESIGN: [f32; 2] = [1_280.0, 720.0];
/// The largest side of a path's picture the host still draws sharply, in
/// device pixels, less some for lines around the path.
const TILE: f32 = 1_960.0;

/// An opaque pigment.
#[derive(Clone, Copy)]
pub struct Ink([u8; 3]);

pub const BARK: Ink = Ink([0x47, 0x22, 0x37]);
pub const CAMBIUM: Ink = Ink([0xc8, 0x7f, 0x42]);
pub const LEAF: Ink = Ink([0x06, 0x48, 0x39]);
pub const LIME: Ink = Ink([0x92, 0xc7, 0x3e]);
pub const IVORY: Ink = Ink([0xff, 0xf4, 0xcd]);
pub const FRUIT: Ink = Ink([0xff, 0x75, 0x17]);
pub const GLASS: Ink = Ink([0x21, 0x6c, 0x73]);
pub const SUN: Ink = Ink([0xff, 0xeb, 0xaf]);
pub const WHITE: Ink = Ink([0xff; 3]);

impl Ink {
    /// `amount` of `other` in this one, out of 256.
    pub const fn with(self, other: Self, amount: u16) -> Self {
        const fn blend(a: u8, b: u8, amount: u16) -> u8 {
            ((a as u16 * (256 - amount) + b as u16 * amount + 128) >> 8) as u8
        }
        let (Self([r, g, b]), Self([s, h, c])) = (self, other);
        Self([
            blend(r, s, amount),
            blend(g, h, amount),
            blend(b, c, amount),
        ])
    }

    /// The same, with the share from 0 to 1.
    pub fn mix(self, other: Self, share: f32) -> Self {
        self.with(other, (256.0 * clamp01(share) + 0.5) as u16)
    }

    pub const fn packed(self) -> u32 {
        let Self([r, g, b]) = self;
        rgba_u32(r, g, b, 255)
    }

    fn thinned(self, alpha: f32) -> [f32; 4] {
        let [r, g, b] = self.0.map(|channel| f32::from(channel) / 255.0);
        [r, g, b, alpha]
    }
}

/// Room for the fullest leaf and for a few ribs of the vault.
pub type Path = VectorPathBuilder<64>;

pub struct Easel {
    /// Logical pixels per unit, and device pixels per logical one.
    pub unit: f32,
    device: f32,
    origin: [f32; 2],
    /// The output's edges, in units: `[left, top, right, bottom]`.
    pub edges: [f32; 4],
}

/// The scale of a drawing on an output of `size`, and where it begins.
pub fn placing([width, height]: [f32; 2]) -> (f32, [f32; 2]) {
    let unit = (width / DESIGN[0]).min(height / DESIGN[1]);
    let origin = [
        (width - DESIGN[0] * unit) * 0.5,
        (height - DESIGN[1] * unit) * 0.5,
    ];
    (unit, origin)
}

impl Easel {
    pub fn new() -> Self {
        let size = viewport_size();
        let (unit, origin) = placing(size);
        Self {
            unit,
            device: scale_factor(),
            origin,
            edges: [
                -origin[0] / unit,
                -origin[1] / unit,
                (size[0] - origin[0]) / unit,
                (size[1] - origin[1]) / unit,
            ],
        }
    }

    pub fn at(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        [
            self.origin[0] + x * self.unit,
            self.origin[1] + y * self.unit,
        ]
    }

    /// The longest side a path may have, in units.
    pub fn longest(&self) -> f32 {
        TILE / (self.device * self.unit)
    }

    /// `width` units in logical pixels, but no thinner than the display shows.
    fn fine(&self, width: f32) -> f32 {
        (width * self.unit).max(1.0 / self.device)
    }

    fn sees(&self, [left, top, right, bottom]: [f32; 4]) -> bool {
        let edges = self.edges;
        left < edges[2] && edges[0] < right && top < edges[3] && edges[1] < bottom
    }

    /// Fills `[left, top, right, bottom]`, on whole device pixels. Two boxes
    /// that share an edge meet there.
    pub fn block(&self, [left, top, right, bottom]: [f32; 4], ink: Ink, alpha: f32) {
        let crisp = |value: f32| floor(value * self.device + 0.5) / self.device;
        let [x0, y0] = self.at([left, top]).map(crisp);
        let [x1, y1] = self.at([right, bottom]).map(crisp);
        if x1 > x0 && y1 > y0 && self.sees([left, top, right, bottom]) {
            let rect = Rect::new(x0, y0, x1 - x0, y1 - y0);
            emit_sdf_box(LAYER, rect, 0.0, ink.thinned(alpha));
        }
    }

    /// A level line `width` high around `y`, or an upright one around `x`.
    pub fn level(&self, [left, right]: [f32; 2], y: f32, width: f32, ink: Ink, alpha: f32) {
        let half = self.fine(width) / self.unit * 0.5;
        self.block([left, y - half, right, y + half], ink, alpha);
    }

    pub fn upright(&self, x: f32, [top, bottom]: [f32; 2], width: f32, ink: Ink, alpha: f32) {
        let half = self.fine(width) / self.unit * 0.5;
        self.block([x - half, top, x + half, bottom], ink, alpha);
    }

    /// A box with ends as round as they can be.
    pub fn pill(&self, [left, top, right, bottom]: [f32; 4], ink: Ink, alpha: f32) {
        let [x, y] = self.at([left, top]);
        let (width, height) = ((right - left) * self.unit, (bottom - top) * self.unit);
        if width > 0.0 && height > 0.0 && self.sees([left, top, right, bottom]) {
            let rect = Rect::new(x, y, width, height);
            emit_sdf_box(LAYER, rect, width.min(height) * 0.5, ink.thinned(alpha));
        }
    }

    pub fn dot(&self, [x, y]: [f32; 2], radius: f32, ink: Ink) {
        self.pill([x - radius, y - radius, x + radius, y + radius], ink, 1.0);
    }

    /// Paints a path: its area, its line of so many units, or both.
    pub fn paint(&self, path: &Path, fill: Option<Ink>, line: Option<(Ink, f32)>, opacity: f32) {
        let style = PathStyle {
            fill: fill.map(Ink::packed),
            stroke: line.map(|(ink, width)| Stroke {
                // The host reckons a mitred line as wide as its longest
                // possible corner.
                join: LineJoin::Bevel,
                ..Stroke::new(ink.packed(), self.fine(width))
            }),
            even_odd: false,
            opacity,
        };
        // One the host refuses is only missing from the picture.
        let _ = path.emit(LAYER, &style);
    }

    /// Adds a closed outline with straight sides.
    pub fn outline<const N: usize>(&self, path: &mut Path, corners: [[f32; 2]; N]) {
        for (index, corner) in corners.into_iter().enumerate() {
            let to = self.at(corner);
            if index == 0 {
                path.move_to(to);
            } else {
                path.line_to(to);
            }
        }
        path.close();
    }
}

/// Whether so much of a share is worth drawing.
pub fn shows(share: f32) -> bool {
    clamp01(share) > 0.02
}
