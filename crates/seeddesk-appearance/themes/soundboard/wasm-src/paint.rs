//! Draws the instrument: veneer, rose, bridges and strings.
//!
//! The veneer is one flat sheet whose normals lean to and from a light, which
//! shades it without a step, with wavy strokes of grain across it. Whatever is
//! a path stays small enough to be drawn sharply on a dense display, and paths
//! of one colour are cut into sectors, as every path uses up its whole box of
//! what one picture may cover.

use seeddesk_theme_kit::geom2d::ellipse;
use seeddesk_theme_kit::math::{clamp, clamp01, floor, lerp, sin, sin_cos, sqrt, PI, TAU};
use seeddesk_theme_sdk::{
    emit_mesh3d_buffers, emit_rect, emit_sdf_box, pack_rgba_u32, DecorationLayer, LineJoin,
    Mesh3dDesc, Mesh3dLight, Mesh3dVertex, MeshPose, PathStyle, Rect, Stroke, VectorPathBuilder,
    WorldCell,
};

use crate::resonance::{position, Bank, Shape, BEND, FIRST, LAST, LENGTH, TOP, WIRES};

/// The display the instrument is measured for. A larger one shows it larger.
const DESIGN: [f32; 2] = [1280.0, 720.0];
const LARGEST: f32 = 2.0;
/// The most device pixels one of its units takes up: a string stays within
/// the largest picture the host draws a path in.
const DENSEST: f32 = 4.2;

const LAYER: DecorationLayer = DecorationLayer::Background;

/// Where the instrument lies in some coordinates, and how large it is there.
#[derive(Clone, Copy)]
pub struct Layout {
    left: f32,
    top: f32,
    unit: f32,
}

impl Layout {
    /// On a display with these bounds and `device` pixels per logical one.
    pub fn on([x, y, width, height]: [f32; 4], device: f32) -> Self {
        let unit = (width / DESIGN[0])
            .min(height / DESIGN[1])
            .min(LARGEST)
            .min(DENSEST / device);
        Self {
            left: x + (width - DESIGN[0] * unit) * 0.5,
            top: y + (height - DESIGN[1] * unit) * 0.5,
            unit,
        }
    }

    /// A place in the instrument's own units.
    pub fn units(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        [(x - self.left) / self.unit, (y - self.top) / self.unit]
    }
}

/// An opaque pigment, its channels from 0 to 1.
#[derive(Clone, Copy)]
struct Ink([f32; 3]);

impl Ink {
    const fn new(rgb: [u8; 3]) -> Self {
        let [r, g, b] = rgb;
        Self([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0])
    }

    fn mix(self, other: Self, share: f32) -> Self {
        let share = clamp01(share);
        let (Self([r, g, b]), Self([s, h, c])) = (self, other);
        Self([lerp(r, s, share), lerp(g, h, share), lerp(b, c, share)])
    }

    const fn packed(self) -> u32 {
        pack_rgba_u32(self.solid(1.0))
    }

    const fn solid(self, alpha: f32) -> [f32; 4] {
        let Self([r, g, b]) = self;
        [r, g, b, alpha]
    }
}

const EBONY: Ink = Ink::new([0x16, 0x0f, 0x17]);
const WALNUT: Ink = Ink::new([0x44, 0x20, 0x1a]);
const CHERRY: Ink = Ink::new([0xa0, 0x51, 0x2b]);
const MAPLE: Ink = Ink::new([0xe9, 0xa7, 0x55]);
const BRASS: Ink = Ink::new([0xe7, 0xae, 0x59]);
const IVORY: Ink = Ink::new([0xff, 0xf1, 0xbb]);
const ENAMEL: Ink = Ink::new([0x16, 0x4c, 0x47]);
const PEARL: Ink = Ink::new([0x75, 0xd0, 0xb2]);

/// How many patches the sheet of veneer has across and down.
const PATCHES: [usize; 2] = [32, 18];
const CORNERS: usize = (PATCHES[0] + 1) * (PATCHES[1] + 1);
/// The wood under the light, which is never brighter than this.
const WOOD: Ink = Ink::new([0xac, 0x5c, 0x32]);
/// The way the light shines, and across it: a normal that leans from the one
/// to the other takes less of it, and always faces the viewer.
const LIGHT: [f32; 2] = [0.866, 0.5];
const LEAN: [f32; 2] = [-0.5, 0.866];
const LIGHT_POWER: f32 = 0.7;
/// What the wood shows of itself without any light.
const AMBIENT: f32 = 0.11;

/// The two triangles of every patch.
static PATCH_INDICES: [u16; PATCHES[0] * PATCHES[1] * 6] = {
    let mut indices = [0; PATCHES[0] * PATCHES[1] * 6];
    let across = PATCHES[0] + 1;
    let mut patch = 0;
    while patch < PATCHES[0] * PATCHES[1] {
        let corner = patch / PATCHES[0] * across + patch % PATCHES[0];
        let corners = [
            corner,
            corner + 1,
            corner + across,
            corner + 1,
            corner + across + 1,
            corner + across,
        ];
        let mut index = 0;
        while index < 6 {
            indices[patch * 6 + index] = corners[index] as u16;
            index += 1;
        }
        patch += 1;
    }
    indices
};

/// The sheet as it was last laid, and the display's size and density it was
/// laid for: it stays the same however the strings swing.
struct Sheet {
    laid_for: [f32; 3],
    corners: [Mesh3dVertex; CORNERS],
}

static SHEET: WorldCell<Sheet> = WorldCell::new(Sheet {
    laid_for: [0.0; 3],
    corners: [Mesh3dVertex {
        pos: [0.0; 3],
        normal: [0.0; 3],
        uv: [0.0; 2],
        color: 0,
    }; CORNERS],
});

/// Lines of grain in either half, and into how many pieces each is cut
/// across the whole display, in at least so many columns.
const GRAINS: usize = 21;
const GRAIN_STEPS: usize = 20;
const GRAIN_COLUMNS: usize = 5;
/// The most device pixels one path of grain may be long.
const GRAIN_TILE: f32 = 1_800.0;

const ROSE: [f32; 2] = [270.0, 363.0];
const SECTORS: usize = 6;

fn polar(radius: f32, angle: f32) -> [f32; 2] {
    let (sine, cosine) = sin_cos(angle);
    [ROSE[0] + radius * cosine, ROSE[1] + radius * sine]
}

/// A channel's light, from how it is written in sRGB.
fn light_of(channel: f32) -> f32 {
    channel * (channel * (channel * 0.305_306 + 0.682_171) + 0.012_523)
}

/// How the figure in the wood wanders, `x` along the display and `away` from
/// its middle line. Both halves are cut from one log and mirror each other.
fn ripple(x: f32, away: f32) -> f32 {
    sin(x * 7.0 + away * 9.0) + 0.35 * sin(x * 13.0 - away * 19.0)
}

fn eighth_power(x: f32) -> f32 {
    let square = x * x;
    let fourth = square * square;
    fourth * fourth
}

struct Easel {
    /// Within the display's own logical pixels.
    layout: Layout,
    size: [f32; 2],
    device: f32,
}

impl Easel {
    fn at(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let Layout { left, top, unit } = self.layout;
        [left + x * unit, top + y * unit]
    }

    /// The nearest edge between two device pixels.
    fn crisp(&self, value: f32) -> f32 {
        floor(value * self.device + 0.5) / self.device
    }

    /// Fills the box between two logical corners, on whole device pixels.
    fn block(&self, from: [f32; 2], to: [f32; 2], ink: Ink, alpha: f32) {
        let [x0, y0] = from.map(|side| self.crisp(side));
        let [x1, y1] = to.map(|side| self.crisp(side));
        if x1 > x0 && y1 > y0 {
            emit_rect(LAYER, Rect::new(x0, y0, x1 - x0, y1 - y0), ink.solid(alpha));
        }
    }

    fn bar(&self, corner: [f32; 2], [width, height]: [f32; 2], ink: Ink) {
        let end = [corner[0] + width, corner[1] + height];
        self.block(self.at(corner), self.at(end), ink, 1.0);
    }

    fn disc(&self, centre: [f32; 2], reach: f32, ink: Ink) {
        let [x, y] = self.at(centre);
        let r = reach * self.layout.unit;
        let rect = Rect::new(x - r, y - r, r * 2.0, r * 2.0);
        emit_sdf_box(LAYER, rect, r, ink.solid(1.0));
    }

    /// Adds a closed outline to a path that is filled.
    fn outline<const N: usize, const M: usize>(
        &self,
        path: &mut VectorPathBuilder<N>,
        corners: [[f32; 2]; M],
    ) {
        for (index, corner) in corners.into_iter().enumerate() {
            let to = self.at(corner);
            if index == 0 {
                path.move_to(to);
            } else {
                path.line_to(to);
            }
        }
    }

    fn fill<const N: usize>(path: &VectorPathBuilder<N>, ink: Ink, opacity: f32) {
        let style = PathStyle {
            opacity,
            ..PathStyle::filled(ink.packed())
        };
        // One the host refuses is only missing from the picture.
        let _ = path.emit(LAYER, &style);
    }

    fn line<const N: usize>(path: &VectorPathBuilder<N>, ink: Ink, width: f32, opacity: f32) {
        let mut stroke = Stroke::new(ink.packed(), width);
        // The host reckons a mitred line as wide as its longest corner.
        stroke.join = LineJoin::Bevel;
        let style = PathStyle {
            opacity,
            ..PathStyle::stroked(stroke)
        };
        let _ = path.emit(LAYER, &style);
    }

    /// How red the wood is at `[x, y]`, both from 0 to 1 of the display, which
    /// tells how much light it takes: most by the rose, less under the strings
    /// and towards the rim.
    fn wood(&self, [x, y]: [f32; 2]) -> f32 {
        let [u, v] = self.layout.units([x * self.size[0], y * self.size[1]]);
        let away = (y - 0.5).abs();
        let [over, down] = [(u - 275.0) / 640.0, (v - 365.0) / 480.0];
        let light = 0.64 - (x - 0.52) * (x - 0.52) * 1.7 - (y - 0.37) * (y - 0.37) * 1.35;
        let figure = 0.09 * sin(away * 44.0 + ripple(x, away) * 1.6);
        let shadow = eighth_power((u - 842.0) / 425.0) + eighth_power((v - 382.0) / 300.0);
        let edge = x.min(1.0 - x).min(y.min(1.0 - y));
        let towards = |red: f32, ink: Ink, share: f32| lerp(red, ink.0[0], clamp01(share));
        let red = towards(WALNUT.0[0], CHERRY, light + figure + 0.035);
        let red = towards(red, MAPLE, (0.4 - over * over - down * down) * 0.46);
        let red = towards(red, EBONY, 0.53 * (1.0 - shadow));
        towards(red, EBONY, (0.06 - edge) * 5.0)
    }

    fn veneer(&self) {
        let [width, height] = self.size;
        SHEET.with(|sheet| {
            let display = [width, height, self.device];
            if sheet.laid_for != display {
                self.lay(&mut sheet.corners);
                sheet.laid_for = display;
            }
            let bounds = Rect::new(0.0, 0.0, width, height);
            let desc = Mesh3dDesc::new(bounds, MeshPose::default()).with_material(1.0, 0.0);
            let light =
                Mesh3dLight::directional([-LIGHT[0], 0.0, -LIGHT[1]], u32::MAX, LIGHT_POWER);
            let _ = emit_mesh3d_buffers(LAYER, &desc, &sheet.corners, &PATCH_INDICES, &[light]);
        });
    }

    fn lay(&self, corners: &mut [Mesh3dVertex; CORNERS]) {
        let [width, height] = self.size;
        let color = WOOD.packed();
        let most = light_of(WOOD.0[0]);
        for (index, corner) in corners.iter_mut().enumerate() {
            let across = PATCHES[0] + 1;
            let x = (index % across) as f32 / PATCHES[0] as f32;
            let y = (index / across) as f32 / PATCHES[1] as f32;
            let taken = light_of(self.wood([x, y])) / most;
            let lit = clamp01((taken - AMBIENT) / LIGHT_POWER);
            let unlit = sqrt(1.0 - lit * lit);
            *corner = Mesh3dVertex {
                pos: [x * width, y * height, 0.0],
                normal: [
                    LIGHT[0] * lit + LEAN[0] * unlit,
                    0.0,
                    LIGHT[1] * lit + LEAN[1] * unlit,
                ],
                uv: [x, y],
                color,
            };
        }
    }

    /// Wavy lines of grain, the lower half's the upper one's mirror image.
    fn grain(&self) {
        let [width, height] = self.size;
        let pieces = |length: f32| floor(length * self.device / GRAIN_TILE) as usize + 1;
        let columns = pieces(width).max(GRAIN_COLUMNS);
        let bands = pieces(height * 0.5);
        let steps = GRAIN_STEPS.div_ceil(columns);
        let lines = GRAINS.div_ceil(bands);
        let step = 1.0 / (columns * steps) as f32;
        for band in 0..bands {
            for column in 0..columns {
                let mut halves = [
                    VectorPathBuilder::<128>::new(),
                    VectorPathBuilder::<128>::new(),
                ];
                for line in band * lines..GRAINS.min((band + 1) * lines) {
                    let away = (line as f32 + 0.7) / (GRAINS as f32 + 0.7) * 0.5;
                    let mut before = [0.0; 2];
                    for index in 0..=steps {
                        let x = (column * steps + index) as f32 * step;
                        // Calmer towards the middle, which no line crosses.
                        let seam = away - 0.02 * clamp01(away * 8.0) * ripple(x, away);
                        let here = [
                            if index == 0 || index == steps {
                                self.crisp(x * width)
                            } else {
                                x * width
                            },
                            seam * height,
                        ];
                        for (path, side) in halves.iter_mut().zip([-1.0, 1.0]) {
                            let on = |[x, y]: [f32; 2]| [x, height * 0.5 + side * y];
                            let half = [(before[0] + here[0]) * 0.5, (before[1] + here[1]) * 0.5];
                            if index == 0 {
                                path.move_to(on(here));
                            } else if index == 1 {
                                path.line_to(on(half));
                            } else {
                                path.quad_to(on(before), on(half));
                            }
                            if index == steps {
                                path.line_to(on(here));
                            }
                        }
                        before = here;
                    }
                }
                for path in &halves {
                    Self::line(path, EBONY, 2.4 * self.layout.unit, 0.2);
                }
            }
        }
    }

    /// A ring from `inner` to `outer`, and what it encloses.
    fn ring(&self, [inner, outer]: [f32; 2], ring: Ink, inside: Ink) {
        let unit = self.layout.unit;
        let mut path = VectorPathBuilder::<6>::new();
        let _ = ellipse(&mut path, self.at(ROSE), [(inner + outer) * 0.5 * unit; 2]);
        let mut stroke = Stroke::new(ring.packed(), (outer - inner) * unit);
        stroke.join = LineJoin::Bevel;
        let style = PathStyle {
            fill: Some(inside.packed()),
            ..PathStyle::stroked(stroke)
        };
        let _ = path.emit(LAYER, &style);
    }

    fn rose(&self) {
        self.ring([194.0, 197.0], MAPLE, WALNUT);
        self.ring([185.0, 188.0], BRASS, EBONY);
        self.ring([176.0, 180.0], CHERRY, BRASS);
        self.disc(ROSE, 174.0, WALNUT);
        self.ring([149.0, 151.0], IVORY, ENAMEL);
        self.ring([142.0, 144.0], BRASS, EBONY);
        self.ring([126.0, 129.0], WALNUT, MAPLE);
        self.disc(ROSE, 124.0, EBONY);
        self.rays();
        for i in 0..12 {
            let centre = polar(97.0, TAU * i as f32 / 12.0);
            for (reach, ink) in [(23.0, WALNUT), (21.0, BRASS), (18.0, EBONY)] {
                self.disc(centre, reach, ink);
            }
        }
        self.petals();
        for i in 0..12 {
            let centre = polar(137.0, TAU * i as f32 / 12.0);
            self.disc(centre, 3.6, BRASS);
            self.disc(centre, 2.1, IVORY);
        }
        for (reach, ink) in [
            (25.0, EBONY),
            (22.0, IVORY),
            (20.0, ENAMEL),
            (16.0, EBONY),
            (8.0, BRASS),
            (6.0, CHERRY),
        ] {
            self.disc(ROSE, reach, ink);
        }
        self.disc([ROSE[0] - 2.0, ROSE[1] - 2.0], 3.0, IVORY);
    }

    /// The outer band: 60 split rays, every third of abalone, and a stud
    /// before each.
    fn rays(&self) {
        const RAYS: usize = 60 / SECTORS;
        let half = PI / 60.0;
        for sector in 0..SECTORS {
            let mut wood = [
                VectorPathBuilder::<30>::new(),
                VectorPathBuilder::<30>::new(),
            ];
            let mut shell = wood.clone();
            let mut studs = VectorPathBuilder::<40>::new();
            for ray in sector * RAYS..(sector + 1) * RAYS {
                let angle = TAU * ray as f32 / 60.0;
                let [tip, base] = [173.0, 152.0].map(|radius| polar(radius, angle));
                let sides = if ray % 3 == 0 { &mut shell } else { &mut wood };
                for (path, side) in sides.iter_mut().zip([-half, half]) {
                    self.outline(path, [tip, polar(162.0, angle + side), base]);
                }
                let [x, y] = polar(182.5, angle);
                let r = 1.7;
                self.outline(&mut studs, [[x - r, y], [x, y - r], [x + r, y], [x, y + r]]);
            }
            for (path, ink) in wood
                .iter()
                .chain(&shell)
                .zip([MAPLE, CHERRY, PEARL, ENAMEL])
            {
                Self::fill(path, ink, 1.0);
            }
            Self::fill(&studs, IVORY, 1.0);
        }
    }

    /// Twelve petals between the rosettes, and the star in the middle.
    fn petals(&self) {
        let arc = PI / 12.0;
        let mut paths = [const { VectorPathBuilder::<36>::new() }; 7];
        for i in 0..12 {
            let along = TAU * i as f32 / 12.0;
            let angle = along + arc;
            let near = polar(36.0, angle);
            let far = polar(82.0, along);
            for (path, corners) in paths.iter_mut().zip([
                [(126.0, 0.0), (70.0, -0.68), (47.0, 0.0)],
                [(126.0, 0.0), (70.0, 0.68), (47.0, 0.0)],
                [(111.0, 0.0), (70.0, -0.42), (53.0, 0.0)],
                [(111.0, 0.0), (70.0, 0.42), (53.0, 0.0)],
            ]) {
                self.outline(
                    path,
                    corners.map(|(radius, turn)| polar(radius, angle + arc * turn)),
                );
            }
            self.outline(&mut paths[4], [ROSE, near, far]);
            self.outline(&mut paths[5], [ROSE, polar(36.0, along - arc), far]);
            self.outline(&mut paths[6], [polar(34.0, along), near, far]);
        }
        let inks = [IVORY, CHERRY, PEARL, ENAMEL, MAPLE, BRASS, CHERRY];
        for (path, ink) in paths.iter().zip(inks) {
            Self::fill(path, ink, 1.0);
        }
    }

    /// A bridge along `y` with its tuning pins on the `side` away from the
    /// strings: above them for -1, below for 1.
    fn bridge(&self, y: f32, side: f32) {
        let left = FIRST - 41.0;
        let span = LAST - FIRST + 82.0;
        for (down, height, wider, ink) in [
            (8.0, 18.0, 0.0, WALNUT),
            (4.0, 19.0, 1.0, EBONY),
            (1.0, 17.0, 2.0, CHERRY),
            (-1.0, 14.0, 1.0, MAPLE),
            (-1.0, 12.0, 0.0, WALNUT),
            (-2.0, 6.0, 0.0, EBONY),
            (-2.0, 2.0, 0.0, IVORY),
            (8.0, 2.0, 0.0, BRASS),
        ] {
            let size = [span + 2.0 * wider, height];
            self.bar([left - wider, y + down], size, ink);
        }
        let pins = y + side * 51.0;
        for wire in 0..WIRES {
            let x = position(wire);
            self.bar([x - 1.0, y.min(pins)], [2.0, 51.0], BRASS);
            self.bar([x - 0.7, y.min(pins)], [0.7, 51.0], IVORY);
            self.disc([x + 3.0, pins + 4.0], 14.0, WALNUT);
            for (reach, ink) in [
                (14.0, EBONY),
                (12.0, MAPLE),
                (11.0, CHERRY),
                (9.0, EBONY),
                (7.0, BRASS),
                (5.0, IVORY),
            ] {
                self.disc([x, pins], reach, ink);
            }
            self.disc([x + 1.0, pins + 1.0], 4.8, BRASS);
            let (sine, cosine) = sin_cos(wire as f32 * PI * 0.5 + side * 0.65);
            let (dx, dy) = (sine * 4.0, cosine * 4.0);
            let mut slot = VectorPathBuilder::<4>::new();
            self.outline(
                &mut slot,
                [
                    [x - dx - 1.0, pins - dy],
                    [x + dx - 1.0, pins + dy],
                    [x + dx + 1.0, pins + dy],
                    [x - dx + 1.0, pins - dy],
                ],
            );
            Self::fill(&slot, WALNUT, 1.0);
            let mut coils = VectorPathBuilder::<20>::new();
            for turn in 0..5 {
                let y = y + side * (23.0 + turn as f32 * 2.0);
                let (right, low) = (x + 2.0, y + 1.1);
                let left = x - 2.0;
                self.outline(
                    &mut coils,
                    [[left, y], [right, y], [right, low], [left, low]],
                );
            }
            Self::fill(&coils, IVORY, 1.0);
            if wire + 1 < WIRES {
                let m = (x + position(wire + 1)) * 0.5;
                let mut inlay = VectorPathBuilder::<4>::new();
                self.outline(
                    &mut inlay,
                    [
                        [m - 13.0, pins],
                        [m, pins - 5.0],
                        [m + 13.0, pins],
                        [m, pins + 5.0],
                    ],
                );
                Self::fill(&inlay, ENAMEL, 1.0);
                inlay.clear();
                self.outline(
                    &mut inlay,
                    [[m - 10.0, pins], [m, pins - 3.0], [m + 10.0, pins]],
                );
                Self::fill(&inlay, PEARL, 1.0);
                self.disc([m, pins], 1.7, IVORY);
            }
        }
        for x in [left, left + span] {
            for (reach, ink) in [(13.0, EBONY), (10.0, BRASS), (8.0, ENAMEL), (4.0, PEARL)] {
                self.disc([x, y + 7.0], reach, ink);
            }
        }
    }

    /// Half a string's thickness, in logical pixels.
    fn gauge(&self, wire: usize) -> f32 {
        let half = (1.34 - 0.068 * wire as f32) * self.layout.unit;
        half.max(0.88 / self.device)
    }

    fn wire(&self, wire: usize, shape: &Shape) {
        let x = position(wire);
        let half = self.gauge(wire);
        if matches!(shape, Shape::Still) {
            let [axis, top] = self.at([x, TOP]);
            let bottom = self.at([x, TOP + LENGTH])[1];
            let unit = self.layout.unit;
            let strip = |from: f32, to: f32, ink: Ink, alpha: f32| {
                self.block([axis + from, top], [axis + to, bottom], ink, alpha);
            };
            strip(2.0 * unit, 4.0 * unit, EBONY, 0.63);
            strip(-half, half, BRASS, 1.0);
            strip(-0.82 * half, 0.32 * half, IVORY, 0.75);
            return;
        }
        let mut lit = 0.0;
        match *shape {
            Shape::Ring { energy, .. } => {
                // The strip it swings within, a parabola to either side.
                lit = energy;
                let reach = 2.0 * BEND * energy;
                let [top, bottom] = [TOP, TOP + LENGTH].map(|y| self.at([x, y]));
                let middle = TOP + LENGTH * 0.5;
                let mut haze = VectorPathBuilder::<3>::new();
                haze.move_to(top)
                    .quad_to(self.at([x + reach, middle]), bottom)
                    .quad_to(self.at([x - reach, middle]), top);
                Self::fill(&haze, PEARL, energy * 0.16);
            }
            Shape::Caught { fraction, pull } => {
                lit = clamp01(pull.abs() / BEND);
                let mut glow = VectorPathBuilder::<6>::new();
                let centre = self.at([x + pull, TOP + LENGTH * fraction]);
                let radii = [6.0, 30.0].map(|side| side * self.layout.unit);
                let _ = ellipse(&mut glow, centre, radii);
                Self::fill(&glow, IVORY, 0.25);
            }
            Shape::Still => {}
        }
        let unit = self.layout.unit;
        let shine = IVORY.mix(PEARL, lit * 0.8);
        for (aside, width, ink, opacity) in [
            (3.0 * unit, 2.0 * unit, EBONY, 0.63),
            (0.0, 2.0 * half, BRASS, 1.0),
            (-0.25 * half, 1.14 * half, shine, 0.75),
        ] {
            let mut path = VectorPathBuilder::<32>::new();
            self.trace(&mut path, x, shape, aside);
            Self::line(&path, ink, width, opacity);
        }
    }

    /// Follows a string from its upper end down, `aside` pixels off it.
    fn trace(&self, path: &mut VectorPathBuilder<32>, x: f32, shape: &Shape, aside: f32) {
        const STEPS: usize = 28;
        let on = |t: f32| {
            let [x, y] = self.at([x + shape.offset(t), TOP + LENGTH * t]);
            [x + aside, y]
        };
        path.move_to(on(0.0));
        if let Shape::Caught { fraction, .. } = *shape {
            path.line_to(on(clamp(fraction, 0.0, 1.0)));
        } else {
            let mut before = on(1.0 / STEPS as f32);
            for step in 2..=STEPS {
                let here = on(step as f32 / STEPS as f32);
                let half = [(before[0] + here[0]) * 0.5, (before[1] + here[1]) * 0.5];
                path.quad_to(before, half);
                before = here;
            }
        }
        path.line_to(on(1.0));
    }
}

/// Draws the instrument on a display of `size` with `device` pixels to each
/// logical one, its strings as they are `now`.
pub fn draw(bank: &Bank, size: [f32; 2], device: f32, now: f64) {
    let easel = Easel {
        layout: Layout::on([0.0, 0.0, size[0], size[1]], device),
        size,
        device,
    };
    easel.veneer();
    easel.grain();
    easel.rose();
    easel.bridge(TOP, -1.0);
    easel.bridge(TOP + LENGTH, 1.0);
    for wire in 0..WIRES {
        easel.wire(wire, &bank.shape(wire, now));
    }
}
