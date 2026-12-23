//! Draws a loom: a wooden frame with gilt seams, the ribbons between its two
//! posts, and a bobbin below every window.
//!
//! A ribbon is a pile of strokes along one centre line, each narrower than
//! the one below: its shadow, dark edge, gold piping and silk, then the light
//! on its upper half. All ribbons run the whole way first; where two cross,
//! the upper one is laid down once more.

use seeddesk_theme_kit::color::Rgba;
use seeddesk_theme_kit::geom2d::ellipse;
use seeddesk_theme_kit::math::{clamp, clamp01, floor};
use seeddesk_theme_sdk::{
    emit_rect, emit_sdf_box, rgba_u32, scale_factor, DecorationLayer, LineJoin, PathStyle, Rect,
    Stroke, VectorPathBuilder,
};

use crate::loom::{Cloth, Loom, PLACES, SEAMS};
use crate::word::{LENGTH, STRANDS};

/// The display the loom's measures below are given for. A larger one shows it
/// larger, up to a limit.
const DESIGN: [f32; 2] = [1280.0, 720.0];
const LARGEST: f32 = 1.55;

/// A ribbon's width, and the length of a crossing.
const RIBBON: f32 = 25.0;
const PITCH: f32 = 110.0;
const LANE: f32 = RIBBON + 10.0;
/// From the frame's edge to the first lane, and from its foot to the display's.
const INSET: f32 = 19.0;
const FOOT: f32 = 63.0;
const POST: [f32; 2] = [36.0, 12.0];
const BOBBIN: [f32; 2] = [62.0, 38.0];
/// How many places one path runs along the loom at most. Longer ones would
/// outgrow what the host draws sharply on a dense display, and their boxes
/// would use up what one picture may cover.
const STRETCH: usize = 3;
/// How far a ribbon's shadow falls: lying flat, and across another.
const THROW: [f32; 2] = [3.0, 13.0];

/// A ribbon that has faded to less of its width than this is not drawn.
const LEAST_WIDTH: f32 = 0.01;
/// Where the threads of a ribbon's warp show, from its middle to its edges.
const WARP: [f32; 4] = [-0.6, -0.16, 0.16, 0.58];

/// The part of a crossing's place its bend takes up.
const BEND: [f32; 2] = [0.16 / 1.32, 1.16 / 1.32];

/// An opaque pigment.
#[derive(Clone, Copy)]
struct Ink([u8; 3]);

impl Ink {
    /// `amount` of `other` in this one, out of 256.
    const fn with(self, other: Self, amount: u16) -> Self {
        let (Self([r, g, b]), Self([s, h, c])) = (self, other);
        const fn blend(a: u8, b: u8, amount: u16) -> u8 {
            ((a as u16 * (256 - amount) + b as u16 * amount + 128) >> 8) as u8
        }
        Self([
            blend(r, s, amount),
            blend(g, h, amount),
            blend(b, c, amount),
        ])
    }

    fn mix(self, other: Self, share: f32) -> Self {
        self.with(other, (256.0 * clamp01(share) + 0.5) as u16)
    }

    const fn packed(self, alpha: u8) -> u32 {
        let Self([r, g, b]) = self;
        rgba_u32(r, g, b, alpha)
    }

    fn solid(self, alpha: f32) -> [f32; 4] {
        Rgba::from_u32(self.packed(255))
            .with_alpha(clamp01(alpha))
            .to_array()
    }
}

const BLACK: Ink = Ink([0; 3]);
const WHITE: Ink = Ink([255; 3]);
/// Rose, teal, ochre and violet silk, from left to right as first threaded.
const DYES: [Ink; STRANDS] = [
    Ink([0xeb, 0x43, 0x57]),
    Ink([0x12, 0xc0, 0xbf]),
    Ink([0xf4, 0xaa, 0x26]),
    Ink([0xa7, 0x81, 0xfc]),
];
const WOOD: Ink = Ink([0x89, 0x3f, 0x29]);
const BRASS: Ink = Ink([0xfa, 0xc5, 0x7b]);
const SHADE: Ink = WOOD.with(BLACK, 215);
const PEARL: Ink = BRASS.with(WHITE, 195);
/// The dark lining the ribbons lie on.
const VELVET: Ink = WOOD.with(SHADE, 225);

/// The frame's mouldings from its outer edge inwards: where each ends, and
/// its colour with the gilt worn into it.
const MOULDINGS: [(f32, Ink); 6] = [
    (1.0, WOOD.with(BRASS, 193)),
    (3.0, WOOD.with(BRASS, 53)),
    (5.0, WOOD.with(SHADE, 138).with(BRASS, 23)),
    (13.0, WOOD.with(BRASS, 29)),
    (14.5, BRASS),
    (16.0, BRASS.with(SHADE, 174)),
];
/// Inlaid diamonds: how many a crossing's length has, how far in they lie,
/// and half their width and height.
const DIAMONDS: usize = 6;
const DIAMOND_DEPTH: f32 = 8.7;
const DIAMOND: [f32; 2] = [4.0, 2.6];

const LAYER: DecorationLayer = DecorationLayer::Background;

/// 1 at 0, falling to 0 at 1 on either side.
fn bell(x: f32) -> f32 {
    let rest = (1.0 - x * x).max(0.0);
    rest * rest
}

struct Easel<'a> {
    cloth: &'a Cloth,
    slide: f32,
    /// Logical pixels per design unit, and device pixels per logical one.
    unit: f32,
    device: f32,
    left: f32,
    top: f32,
    pitch: f32,
    height: f32,
}

/// Room for every thread of a warp across half the loom.
type Path = VectorPathBuilder<72>;

/// Which part of which ribbon, in places from the frame's left end.
#[derive(Clone, Copy)]
struct Piece {
    strand: usize,
    from: f32,
    to: f32,
}

impl Easel<'_> {
    /// The nearest edge between two device pixels.
    fn crisp(&self, value: f32) -> f32 {
        floor(value * self.device + 0.5) / self.device
    }

    /// A line no thinner than the display can show.
    fn fine(&self, width: f32) -> f32 {
        (width * self.unit).max(1.0 / self.device)
    }

    /// Fills the box between two corners, on whole device pixels.
    fn block(&self, [x0, y0]: [f32; 2], [x1, y1]: [f32; 2], ink: Ink, alpha: f32) {
        let (x0, y0) = (self.crisp(x0), self.crisp(y0));
        let size = [self.crisp(x1) - x0, self.crisp(y1) - y0];
        if size[0] > 0.0 && size[1] > 0.0 {
            emit_rect(LAYER, Rect::new(x0, y0, size[0], size[1]), ink.solid(alpha));
        }
    }

    /// Adds a ribbon's centre line, `drop` pixels lower, to `path`.
    fn trace(&self, path: &mut Path, piece: Piece, drop: f32) {
        let lanes: &[f32; SEAMS] = &self.cloth.lanes[piece.strand];
        let base = self.top + INSET * self.unit + drop;
        let lane = LANE * self.unit;
        let y = |at: f32| base + (at + 0.5) * lane;
        // Places are counted from the one out of sight on the left.
        let shift = 1.0 - self.slide;
        let x = |place: f32| self.left + (place - shift) * self.pitch;
        let from = clamp(piece.from + shift, 0.0, PLACES as f32);
        let to = clamp(piece.to + shift, from, PLACES as f32);
        let mut place = from as usize;
        path.move_to([x(from), y(level(lanes, from))]);
        while place < PLACES && (place as f32) < to {
            let start = place as f32;
            let (enter, leave) = (lanes[place], lanes[place + 1]);
            let delta = leave - enter;
            place += 1;
            if delta.abs() < 0.001 {
                continue;
            }
            // A smoothstep in x is a cubic curve, and so is any part of it.
            let span = BEND[1] - BEND[0];
            let part = |at: f32| clamp01((at - start - BEND[0]) / span);
            let (t0, t1) = (part(from), part(to));
            if t1 > t0 {
                let third = (t1 - t0) / 3.0;
                let at = |t: f32| x(start + BEND[0] + t * span);
                let bend = |t: f32| t * t * (3.0 - 2.0 * t);
                let slope = |t: f32| 6.0 * t * (1.0 - t) * third;
                let high = |share: f32| y(enter + delta * share);
                if t0 == 0.0 {
                    path.line_to([at(t0), high(0.0)]);
                }
                path.cubic_to(
                    [at(t0 + third), high(bend(t0) + slope(t0))],
                    [at(t1 - third), high(bend(t1) - slope(t1))],
                    [at(t1), high(bend(t1))],
                );
            }
        }
        path.line_to([x(to), y(level(lanes, to))]);
    }

    fn stroke(&self, path: &Path, ink: Ink, alpha: f32, width: f32, round: bool) {
        let mut stroke = Stroke::new(ink.packed(255), width);
        if round {
            stroke = stroke.rounded();
        } else {
            // No ribbon turns sharply, and the host reckons a mitred line as
            // wide as its longest possible corner.
            stroke.join = LineJoin::Bevel;
        }
        let style = PathStyle {
            opacity: clamp01(alpha),
            ..PathStyle::stroked(stroke)
        };
        // One the host refuses is only missing from the picture.
        let _ = path.emit(LAYER, &style);
    }

    /// The shadow a ribbon casts, softer the more `rings` it falls in.
    fn shadow(&self, piece: Piece, throw: f32, rings: u8, strength: f32) {
        let mut path = Path::new();
        self.trace(&mut path, piece, throw * 0.25);
        let ribbon = RIBBON * self.unit * self.cloth.width[piece.strand];
        for ring in 0..rings {
            let reach = 1.0 - f32::from(ring) / f32::from(rings);
            let width = ribbon + throw * 1.1 * reach;
            self.stroke(&path, BLACK, strength, width, rings > 1);
        }
    }

    /// One ribbon's piping, silk and sheen.
    fn ribbon(&self, piece: Piece) {
        let wide = self.unit * self.cloth.width[piece.strand];
        let half = RIBBON * 0.5 * wide;
        let dye = DYES[piece.strand];
        let silk = dye.with(SHADE, 26);

        let mut path = Path::new();
        self.trace(&mut path, piece, 0.0);
        self.stroke(&path, dye.with(SHADE, 200), 1.0, half * 2.0, false);
        let piping = dye.with(BRASS, 178);
        self.stroke(&path, piping, 1.0, half * 2.0 - 2.0 * wide, false);
        self.stroke(&path, silk, 1.0, half * 2.0 - 4.6 * wide, false);

        path.clear();
        self.trace(&mut path, piece, half * 0.5);
        self.stroke(&path, silk.with(SHADE, 84), 1.0, half * 0.6, false);

        path.clear();
        self.trace(&mut path, piece, half * -0.36);
        self.stroke(&path, silk.with(PEARL, 40), 1.0, half * 0.72, false);
        self.stroke(&path, silk.with(PEARL, 84), 1.0, half * 0.26, false);

        // The warp it is woven of, in one path.
        path.clear();
        for thread in WARP {
            self.trace(&mut path, piece, half * thread);
        }
        self.stroke(&path, dye.with(SHADE, 150), 0.5, self.fine(0.8), false);
    }

    /// The whole device pixel nearest to a place. A ribbon's piece ends there,
    /// as anything between would show as a seam.
    fn seam(&self, place: f32) -> f32 {
        (self.crisp(self.left + place * self.pitch) - self.left) / self.pitch
    }

    /// One ribbon along the whole loom, cut only between two crossings, where
    /// it lies level.
    fn lay(&self, strand: usize) {
        let first = if self.slide > 0.0 {
            STRETCH - 1
        } else {
            STRETCH
        };
        let cut = |place: usize| self.seam(place as f32 + self.slide);
        let ends = [0.0, cut(first), cut(first + STRETCH), LENGTH as f32];
        for ends in ends.windows(2) {
            let piece = Piece {
                strand,
                from: ends[0],
                to: ends[1],
            };
            self.shadow(piece, THROW[0] * self.unit, 1, 0.5);
            self.ribbon(piece);
        }
    }

    /// Lays the upper ribbon of the crossing at `place` over the lower one.
    fn cross(&self, place: usize, strand: usize) {
        let start = place as f32 - 1.0 + self.slide;
        let within = |from: f32, to: f32| Piece {
            strand,
            from: clamp(start + from, 0.0, LENGTH as f32),
            to: clamp(start + to, 0.0, LENGTH as f32),
        };
        let whole = within(0.0, 1.0);
        let whole = Piece {
            from: self.seam(whole.from),
            to: self.seam(whole.to),
            ..whole
        };
        let lanes = &self.cloth.lanes[strand];
        // How much of a lane it climbs, as it bends into its crossing.
        let lift = clamp01((lanes[place + 1] - lanes[place]).abs());
        let unseen = self.cloth.width[strand] < LEAST_WIDTH;
        if unseen || whole.to - whole.from < 0.001 || lift < 0.001 {
            return;
        }
        let casting = within(0.2, 0.8);
        if casting.to > casting.from {
            self.shadow(casting, THROW[1] * self.unit, 5, 0.17 * lift);
        }
        self.ribbon(whole);
        let gleaming = within(0.26, 0.52);
        if gleaming.to > gleaming.from {
            let half = RIBBON * 0.5 * self.unit * self.cloth.width[strand];
            let mut path = Path::new();
            self.trace(&mut path, gleaming, half * -0.36);
            let gleam = DYES[strand].with(PEARL, 150);
            self.stroke(&path, gleam, 0.6 * lift, half * 0.3, true);
        }
    }

    fn frame(&self) {
        let right = self.left + LENGTH as f32 * self.pitch;
        let bottom = self.top + self.height;
        self.block([self.left, self.top], [right, bottom], VELVET, 1.0);
        let mut outer = 0.0;
        for (inner, ink) in MOULDINGS {
            let (from, to) = (outer * self.unit, inner * self.unit);
            self.block(
                [self.left, self.top + from],
                [right, self.top + to],
                ink,
                1.0,
            );
            self.block([self.left, bottom - to], [right, bottom - from], ink, 1.0);
            outer = inner;
        }
        let inlay = PathStyle::filled(WOOD.with(BRASS, 205).packed(255));
        let gap = self.pitch / DIAMONDS as f32;
        let [w, h] = DIAMOND.map(|side| side * self.unit);
        let depth = DIAMOND_DEPTH * self.unit;
        for y in [self.top + depth, bottom - depth] {
            let mut path = VectorPathBuilder::<64>::new();
            for place in 0..LENGTH * DIAMONDS {
                let x = self.left + (place as f32 + 0.5) * gap;
                if path.remaining() < 4 {
                    let _ = path.emit(LAYER, &inlay);
                    path.clear();
                }
                path.move_to([x - w, y])
                    .line_to([x, y - h])
                    .line_to([x + w, y])
                    .line_to([x, y + h]);
            }
            let _ = path.emit(LAYER, &inlay);
        }
    }

    fn posts(&self) {
        const STAVES: usize = 9;
        let [wide, longer] = POST.map(|side| side * self.unit);
        let top = self.top - longer * 0.5;
        let bottom = top + self.height + longer;
        let hub = PathStyle::filled(BRASS.with(SHADE, 150).packed(255));
        let ring = BRASS.with(SHADE, 192).with(PEARL, 120);
        for left in [self.left - wide, self.left + LENGTH as f32 * self.pitch] {
            self.block([left, top], [left + wide, bottom], SHADE, 1.0);
            for stave in 0..STAVES {
                let at = |stave: usize| 0.06 + 0.88 * stave as f32 / STAVES as f32;
                let x = (at(stave) + at(stave + 1)) * 0.5;
                let grain = if stave % 2 == 0 { 0.04 } else { -0.04 };
                let light = 0.35 + 0.45 * bell((x - 0.4) * 2.3) + grain;
                let ink = SHADE
                    .mix(WOOD, light)
                    .mix(BRASS, 0.33 * bell((x - 0.29) * 5.0));
                self.block(
                    [left + at(stave) * wide, top],
                    [left + at(stave + 1) * wide, bottom],
                    ink,
                    1.0,
                );
            }
            let dull = BRASS.with(SHADE, 192);
            for [from, to] in [[0.0, 2.0], [23.0, 25.0]].map(|b| b.map(|side| side * self.unit)) {
                for [y0, y1] in [[top + from, top + to], [bottom - to, bottom - from]] {
                    self.block([left, y0], [left + wide, y1], dull.with(PEARL, 60), 1.0);
                    let lit = dull.with(PEARL, 170);
                    self.block([left + wide * 0.16, y0], [left + wide * 0.5, y1], lit, 1.0);
                }
            }
            for y in [top + 16.0 * self.unit, bottom - 16.0 * self.unit] {
                let centre = [left + wide * 0.5, y];
                let mut rivet = VectorPathBuilder::<6>::new();
                let _ = ellipse(&mut rivet, centre, [4.0 * self.unit; 2]);
                let _ = rivet.emit(LAYER, &hub);
                let mut rivet = Path::new();
                let _ = ellipse(&mut rivet, centre, [5.0 * self.unit; 2]);
                self.stroke(&rivet, ring, 1.0, 2.0 * self.unit, false);
            }
        }
    }

    /// The bobbin of `strand` with its middle at `x`, hanging from `y`, and
    /// the thread from it down to the loom.
    fn bobbin(&self, strand: usize, [x, y]: [f32; 2], [width, height]: [f32; 2], alpha: f32) {
        let unit = self.unit;
        let [wide, high] = BOBBIN.map(|side| side * unit);
        if y < 0.0 || y >= height - high {
            return;
        }
        let dye = DYES[strand];
        let end = y + high;
        let right = self.left + LENGTH as f32 * self.pitch;
        if x >= self.left && x < right && self.top > end {
            let line = self.fine(1.0);
            self.block([x, end], [x + line, self.top], dye.with(SHADE, 38), alpha);
            self.block(
                [x + line, end],
                [x + line * 2.0, self.top],
                dye.with(SHADE, 128),
                alpha,
            );
        }
        // A window half off the display still shows its bobbin whole.
        let x = clamp(x, wide * 0.5 + 1.0, width - wide * 0.5 - 1.0);
        let part = |[left, top, right, bottom]: [f32; 4], radius: f32, ink: Ink| {
            let (left, top) = (x + left * unit, y + top * unit);
            let rect = Rect::new(left, top, x + right * unit - left, y + bottom * unit - top);
            emit_sdf_box(LAYER, rect, radius * unit, ink.solid(alpha));
        };
        let dull = BRASS.with(SHADE, 130);
        // The pin it turns on, and its loop.
        part([-31.0, 16.5, 31.0, 21.5], 1.5, BRASS);
        part([-2.2, 0.0, 2.2, 10.0], 1.0, BRASS);
        // The wound thread, darker below and gleaming above.
        part([-21.0, 9.0, 21.0, 29.0], 1.5, dye.with(SHADE, 40));
        part([-21.0, 22.0, 21.0, 29.0], 1.5, dye.with(SHADE, 112));
        part([-21.0, 11.5, 21.0, 19.5], 2.0, dye.with(PEARL, 48));
        part([-21.0, 13.6, 21.0, 16.4], 1.4, dye.with(PEARL, 132));
        for turn in 0..7 {
            let at = -18.5 + 6.0 * turn as f32;
            part([at, 9.6, at + 0.9, 28.4], 0.0, dye.with(SHADE, 84));
        }
        for side in [-24.0, 24.0] {
            part([side - 3.0, 5.8, side + 3.0, 32.2], 1.5, dull);
            part([side - 2.0, 8.0, side + 1.0, 22.0], 1.2, BRASS);
        }
        part([-1.5, 25.0, 1.5, 32.0], 0.0, dye);
        let mut tassel = VectorPathBuilder::<4>::new();
        tassel
            .move_to([x - 4.0 * unit, y + 34.0 * unit])
            .line_to([x, y + 30.0 * unit])
            .line_to([x + 4.0 * unit, y + 34.0 * unit])
            .line_to([x, y + 38.0 * unit]);
        let style = PathStyle {
            opacity: clamp01(alpha),
            ..PathStyle::filled(dye.packed(255))
        };
        let _ = tassel.emit(LAYER, &style);
    }
}

/// The lane at `at`, places counted as in [`Cloth::lanes`].
fn level(lanes: &[f32; SEAMS], at: f32) -> f32 {
    let place = (at as usize).min(PLACES - 1);
    let part = clamp01((at - place as f32 - BEND[0]) / (BEND[1] - BEND[0]));
    lanes[place] + (lanes[place + 1] - lanes[place]) * part * part * (3.0 - 2.0 * part)
}

/// Draws `loom` on a display of `size` whose corner lies at `origin`.
pub fn draw(loom: &Loom, origin: [f32; 2], size: [f32; 2]) {
    let rise = clamp01(loom.rise.value);
    if rise <= 0.0 {
        return;
    }
    let device = scale_factor();
    let unit = (size[0] / DESIGN[0]).min(size[1] / DESIGN[1]).min(LARGEST);
    let cloth = loom.cloth();
    let crisp = |value: f32| floor(value * device + 0.5) / device;
    // Both ends lie on whole device pixels.
    let middle = LENGTH as f32 * 0.5;
    let pitch = crisp(PITCH * unit * middle) / middle;
    let height = crisp((LANE * cloth.rows + INSET * 2.0) * unit);
    let sunk = (1.0 - rise) * (height + (FOOT + POST[1]) * unit);
    let easel = Easel {
        cloth: &cloth,
        slide: loom.slide(),
        unit,
        device,
        left: crisp((size[0] - pitch * LENGTH as f32) * 0.5),
        top: crisp(size[1] - FOOT * unit - height + sunk),
        pitch,
        height,
    };
    easel.frame();
    for strand in 0..STRANDS {
        if cloth.width[strand] >= LEAST_WIDTH {
            easel.lay(strand);
        }
    }
    for (place, top) in loom.tops.iter().enumerate() {
        if let Some(strand) = top {
            easel.cross(place, usize::from(*strand));
        }
    }
    easel.posts();
    for (strand, bobbin) in loom.bobbins.iter().enumerate() {
        let alpha = rise * cloth.width[strand];
        if alpha > 0.0 {
            let [x, y] = bobbin.value();
            let mut hangs = [x - origin[0], y - origin[1]];
            if loom.settled {
                hangs = hangs.map(crisp);
            }
            easel.bobbin(strand, hangs, size, alpha);
        }
    }
}
