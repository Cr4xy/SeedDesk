//! What one display shows: the filings material, the glowing flux ribbons,
//! the enamelled pole caps and seven brass compass probes, back to front.
//!
//! A frame may draw only so many paths, commands and covered areas. The
//! instruments are reserved what they need first; the ribbons take what is
//! left, faint glow before strong glow before bright core.

use seeddesk_theme_sdk::{
    emit_material_pass, ffi, material_id, pack_rgba_u32, DecorationLayer, LineCap, LineJoin,
    PathStyle, Rect, Stroke, MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME,
    MAX_SANDBOX_VECTOR_PATHS_PER_FRAME, MAX_SANDBOX_VECTOR_PATH_COMMANDS,
    SANDBOX_VECTOR_COMMAND_BYTES,
};

use crate::field::{direction, Dipoles, Quad, Ribbons};

type Rgb = [f32; 3];

const GLASS: Rgb = [0.039_216, 0.098_039, 0.125_49];
const IRON: Rgb = [0.482_353, 0.819_608, 0.862_745];
const FILAMENT: Rgb = [1.0, 0.945_098, 0.749_02];
const BRASS: Rgb = [0.956_863, 0.741_176, 0.396_078];
const NORTH: Rgb = [1.0, 0.286_275, 0.231_373];
const SOUTH: Rgb = [0.313_725, 0.811_765, 1.0];
const WHITE: Rgb = [1.0; 3];

/// Pivot centres in percent of the display's width and height.
const PROBES: [[f32; 2]; 7] = [
    [16.0, 13.0],
    [84.0, 13.0],
    [41.0, 50.0],
    [50.0, 50.0],
    [59.0, 50.0],
    [16.0, 87.0],
    [84.0, 87.0],
];
/// A needle's length from its pivot; the dial's parts are designed for it.
const NEEDLE: f32 = 34.0;
/// The bezel's outer radius. A probe this close to an edge is left out.
const BEZEL: f32 = 46.0;
const DIAL_REACH: f32 = NEEDLE * 1.4;

/// What one frame may draw, kept below the host's limits.
const MOST_PATHS: usize = MAX_SANDBOX_VECTOR_PATHS_PER_FRAME * 19 / 20;
const MOST_COMMANDS: usize = MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME * 19 / 20;
/// Of the six display areas a frame may cover, the glass takes one.
const MOST_COVER: f32 = 4.7;
/// What one probe and one cap draw at most.
const PROBE_PATHS: usize = 7;
const PROBE_COMMANDS: usize = 150;
const PROBE_COVER_PX: f32 = 36_000.0;
const CAP_PATHS: usize = 2;
const CAP_COMMANDS: usize = 16;
const CAP_COVER_PX: f32 = 3_000.0;

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn rgba(rgb: Rgb, alpha: f32) -> u32 {
    pack_rgba_u32([rgb[0], rgb[1], rgb[2], alpha])
}

fn stroke(rgb: Rgb, alpha: f32, width: f32) -> Stroke {
    Stroke {
        rgba: rgba(rgb, alpha),
        width,
        cap: LineCap::Butt,
        join: LineJoin::Bevel,
        miter_limit: 4.0,
    }
}

/// A box that grows around the points of a path.
#[derive(Clone, Copy)]
struct Bounds([f32; 4]);

impl Bounds {
    const EMPTY: Self = Self([f32::MAX, f32::MAX, f32::MIN, f32::MIN]);

    /// Plain comparisons: every point is finite, so nothing has to be said
    /// about NaN, which `f32::min` pays for.
    #[inline]
    fn add(&mut self, [x, y]: [f32; 2]) {
        let b = &mut self.0;
        if x < b[0] {
            b[0] = x;
        }
        if y < b[1] {
            b[1] = y;
        }
        if x > b[2] {
            b[2] = x;
        }
        if y > b[3] {
            b[3] = y;
        }
    }
}

/// What is left of the frame's limits.
struct Budget {
    paths: usize,
    commands: usize,
    cover: f32,
    size: [f32; 2],
    /// How far antialiasing reaches past a path, in logical pixels.
    fringe: f32,
}

impl Budget {
    /// Takes a path's share, as the host counts it: its points' box grown by
    /// its stroke's reach and a pixel, on the display.
    fn take(&mut self, commands: usize, bounds: Bounds, style: &PathStyle) -> bool {
        let reach = style
            .stroke
            .map_or(0.0, |s| s.width * 0.5 * core::f32::consts::SQRT_2);
        let grow = reach + self.fringe;
        let [x0, y0, x1, y1] = bounds.0;
        let width = ((x1 + grow).min(self.size[0]) - (x0 - grow).max(0.0)).max(0.0);
        let height = ((y1 + grow).min(self.size[1]) - (y0 - grow).max(0.0)).max(0.0);
        let cover = width * height;
        if self.paths == 0 || commands > self.commands || cover > self.cover {
            return false;
        }
        self.paths -= 1;
        self.commands -= commands;
        self.cover -= cover;
        true
    }

    fn reserve(&mut self, paths: usize, commands: usize, cover: f32) {
        self.paths = self.paths.saturating_sub(paths);
        self.commands = self.commands.saturating_sub(commands);
        self.cover = (self.cover - cover).max(0.0);
    }

    fn give_back(&mut self, paths: usize, commands: usize, cover: f32) {
        self.paths += paths;
        self.commands += commands;
        self.cover += cover;
    }
}

/// The most commands one path may have.
const PEN_COMMANDS: usize = MAX_SANDBOX_VECTOR_PATH_COMMANDS;

/// A path of at most [`PEN_COMMANDS`] commands, kept as the host reads them:
/// a verb and six coordinates, each a little-endian word, which is how
/// WebAssembly lays out `[u32; 7]`. Writing words straight costs a small part
/// of encoding bytes one by one, and a display draws thousands of commands
/// whenever its windows move.
struct Pen {
    words: [[u32; 7]; PEN_COMMANDS],
    len: usize,
    bounds: Bounds,
}

impl Pen {
    const MOVE: u32 = 0;
    const LINE: u32 = 1;
    const QUAD: u32 = 2;
    const CUBIC: u32 = 3;
    const CLOSE: u32 = 4;

    const fn new() -> Self {
        Self {
            words: [[0; 7]; PEN_COMMANDS],
            len: 0,
            bounds: Bounds::EMPTY,
        }
    }

    fn remaining(&self) -> usize {
        PEN_COMMANDS - self.len
    }

    fn clear(&mut self) {
        self.len = 0;
        self.bounds = Bounds::EMPTY;
    }

    /// Adds a command; one that does not fit is left out, and the callers
    /// make room first.
    fn push(&mut self, verb: u32, points: [[f32; 2]; 3]) {
        if let Some(slot) = self.words.get_mut(self.len) {
            let [[a, b], [c, d], [e, f]] = points;
            *slot = [
                verb,
                a.to_bits(),
                b.to_bits(),
                c.to_bits(),
                d.to_bits(),
                e.to_bits(),
                f.to_bits(),
            ];
            self.len += 1;
        }
    }

    fn move_to(&mut self, p: [f32; 2]) {
        self.push(Self::MOVE, [p, [0.0; 2], [0.0; 2]]);
        self.bounds.add(p);
    }

    fn line_to(&mut self, p: [f32; 2]) {
        self.push(Self::LINE, [p, [0.0; 2], [0.0; 2]]);
        self.bounds.add(p);
    }

    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]) {
        self.push(Self::QUAD, [c, p, [0.0; 2]]);
        self.bounds.add(c);
        self.bounds.add(p);
    }

    fn cubic_to(&mut self, a: [f32; 2], b: [f32; 2], p: [f32; 2]) {
        self.push(Self::CUBIC, [a, b, p]);
        self.bounds.add(a);
        self.bounds.add(b);
        self.bounds.add(p);
    }

    fn close(&mut self) {
        self.push(Self::CLOSE, [[0.0; 2]; 3]);
    }

    fn polygon(&mut self, points: &[[f32; 2]]) {
        if let Some((first, rest)) = points.split_first() {
            self.move_to(*first);
            for p in rest {
                self.line_to(*p);
            }
            self.close();
        }
    }

    fn circle(&mut self, c: [f32; 2], r: f32) {
        const K: f32 = 0.552_284_8;
        let k = r * K;
        let [x, y] = c;
        self.move_to([x + r, y]);
        self.cubic_to([x + r, y + k], [x + k, y + r], [x, y + r]);
        self.cubic_to([x - k, y + r], [x - r, y + k], [x - r, y]);
        self.cubic_to([x - r, y - k], [x - k, y - r], [x, y - r]);
        self.cubic_to([x + k, y - r], [x + r, y - k], [x + r, y]);
        self.close();
    }

    /// Draws the path if the frame has room for it, and starts afresh.
    fn emit(&mut self, style: &PathStyle, budget: &mut Budget) {
        if self.len > 0 && budget.take(self.len, self.bounds, style) {
            let stroke = style.stroke.unwrap_or(Stroke::new(0, 0.0));
            // SAFETY: the pointer covers `len` commands of the interface's
            // 28 bytes each, laid out as the host reads them. The host checks
            // every value, and a refused path draws nothing and harms nothing.
            let _ = unsafe {
                ffi::emit_vector_path(
                    DecorationLayer::Background as i32,
                    self.words.as_ptr().cast::<u8>(),
                    self.len as u32,
                    style.flags(),
                    style.fill.unwrap_or(0),
                    stroke.rgba,
                    stroke.width,
                    stroke.miter_limit,
                    style.opacity,
                )
            };
        }
        self.clear();
    }
}

const _: () = assert!(core::mem::size_of::<[u32; 7]>() == SANDBOX_VECTOR_COMMAND_BYTES);

/// Where a probe stands, if the display has room for its dial there.
fn probe_at(place: [f32; 2], size: [f32; 2]) -> Option<[f32; 2]> {
    let p = [size[0] * place[0] * 0.01, size[1] * place[1] * 0.01];
    let room = p[0].min(size[0] - p[0]).min(p[1].min(size[1] - p[1]));
    (room >= DIAL_REACH).then_some(p)
}

/// Every pole on the display: where, which way is out, and whether north.
fn caps(poles: &Dipoles, size: [f32; 2]) -> impl Iterator<Item = ([f32; 2], [f32; 2], bool)> + '_ {
    poles.active().iter().flat_map(move |d| {
        let axis = direction([d[0] - d[2], d[1] - d[3]]).unwrap_or([1.0, 0.0]);
        let on = move |p: [f32; 2]| p[0] >= 0.0 && p[1] >= 0.0 && p[0] < size[0] && p[1] < size[1];
        [
            ([d[0], d[1]], axis, true),
            ([d[2], d[3]], [-axis[0], -axis[1]], false),
        ]
        .into_iter()
        .filter(move |(p, _, _)| on(*p))
    })
}

pub fn draw(poles: &Dipoles, ribbons: &Ribbons, row: usize, size: [f32; 2], scale: f32) {
    let [width, height] = size;
    if let Some(shader) = material_id(0) {
        let packed = poles.count as f32 + 16.0 * row as f32;
        let place = Rect::new(0.0, 0.0, width, height);
        let _ = emit_material_pass(
            DecorationLayer::Background,
            shader,
            place,
            [width, height, scale, packed],
            None,
        );
    }
    let mut budget = Budget {
        paths: MOST_PATHS,
        commands: MOST_COMMANDS,
        cover: MOST_COVER * width * height,
        size,
        fringe: (1.0 / scale).max(1.0),
    };
    let probes = PROBES.iter().filter_map(|p| probe_at(*p, size)).count();
    let capped = caps(poles, size).count();
    let reserved = (
        probes * PROBE_PATHS + capped * CAP_PATHS,
        probes * PROBE_COMMANDS + capped * CAP_COMMANDS,
        probes as f32 * PROBE_COVER_PX + capped as f32 * CAP_COVER_PX,
    );
    budget.reserve(reserved.0, reserved.1, reserved.2);

    let mut pen = Pen::new();
    let faint = stroke(mix(IRON, FILAMENT, 0.2), 0.34, 3.2);
    let glow = stroke(mix(IRON, FILAMENT, 0.5), 0.5, 4.8);
    let core = stroke(mix(IRON, FILAMENT, 0.9), 0.95, 1.6);
    draw_ribbons(&mut pen, ribbons.faint(), faint, &mut budget);
    draw_ribbons(&mut pen, ribbons.strong(), glow, &mut budget);
    draw_ribbons(&mut pen, ribbons.strong(), core, &mut budget);

    budget.give_back(reserved.0, reserved.1, reserved.2);
    for (centre, outward, north) in caps(poles, size) {
        draw_cap(&mut pen, centre, outward, north, &mut budget);
    }
    for place in &PROBES {
        if let Some(p) = probe_at(*place, size) {
            draw_probe(&mut pen, p, poles.at(p), &mut budget);
        }
    }
}

/// One layer of ribbons, a path per grid cell, each piece joined to the last
/// where it carries on from it.
fn draw_ribbons(pen: &mut Pen, quads: &[Quad], line: Stroke, budget: &mut Budget) {
    let style = PathStyle::stroked(line);
    let mut cell = None;
    let mut end = None;
    for quad in quads {
        let joins = end == Some(quad.from);
        let needs = if joins { 1 } else { 2 };
        if cell != Some(quad.cell) || pen.remaining() < needs {
            pen.emit(&style, budget);
            end = None;
        }
        if end != Some(quad.from) {
            pen.move_to(quad.from);
        }
        pen.quad_to(quad.ctrl, quad.to);
        end = Some(quad.to);
        cell = Some(quad.cell);
    }
    pen.emit(&style, budget);
}

/// An enamelled bar clamped outside the window's margin, its letter upright
/// whichever way the bar lies, so polarity reads without colour.
fn draw_cap(pen: &mut Pen, centre: [f32; 2], outward: [f32; 2], north: bool, budget: &mut Budget) {
    let across = [-outward[1], outward[0]];
    let at = |x: f32, y: f32| {
        [
            centre[0] + outward[0] * x + across[0] * y,
            centre[1] + outward[1] * x + across[1] * y,
        ]
    };
    let outline = [
        at(13.0, -28.6),
        at(13.0, 28.6),
        at(9.4, 32.0),
        at(-9.4, 32.0),
        at(-13.0, 28.6),
        at(-13.0, -28.6),
        at(-9.4, -32.0),
        at(9.4, -32.0),
    ];
    let enamel = if north { NORTH } else { SOUTH };
    let bar = PathStyle {
        fill: Some(rgba(mix(GLASS, enamel, 0.86), 1.0)),
        stroke: Some(stroke(BRASS, 1.0, 2.0)),
        even_odd: false,
        opacity: 1.0,
    };
    pen.polygon(&outline);
    pen.emit(&bar, budget);

    let [x, y] = centre;
    let letter: &[[f32; 2]] = if north {
        &[[-4.0, 7.0], [-4.0, -7.0], [4.0, 7.0], [4.0, -7.0]]
    } else {
        &[
            [4.0, -7.0],
            [-4.0, -7.0],
            [-4.0, 0.0],
            [4.0, 0.0],
            [4.0, 7.0],
            [-4.0, 7.0],
        ]
    };
    if let Some((first, rest)) = letter.split_first() {
        pen.move_to([x + first[0], y + first[1]]);
        for p in rest {
            pen.line_to([x + p[0], y + p[1]]);
        }
    }
    let stamp = Stroke {
        cap: LineCap::Round,
        join: LineJoin::Round,
        ..stroke(WHITE, 1.0, 1.8)
    };
    pen.emit(&PathStyle::stroked(stamp), budget);
}

/// A milled double bezel with minute and quarter marks, a needle that points
/// along the field once there is a definite one, and a jewelled pivot.
fn draw_probe(pen: &mut Pen, p: [f32; 2], field: [f32; 2], budget: &mut Budget) {
    let metal = mix(mix(BRASS, WHITE, 0.46), mix(GLASS, BRASS, 0.45), 0.5);
    let face = PathStyle {
        fill: Some(rgba(mix(GLASS, metal, 0.06), 1.0)),
        stroke: Some(Stroke {
            join: LineJoin::Round,
            ..stroke(metal, 1.0, 1.6)
        }),
        even_odd: false,
        opacity: 1.0,
    };
    pen.circle(p, BEZEL - 0.8);
    pen.emit(&face, budget);

    // A mark every 7.5 degrees, turning one unit vector from mark to mark.
    const TURN: [f32; 2] = [0.991_444_9, 0.130_526_19];
    let mut along = [1.0f32, 0.0];
    for tick in 0..48 {
        let inner = if tick % 4 == 0 { 30.0 } else { 34.0 };
        pen.move_to([p[0] + along[0] * inner, p[1] + along[1] * inner]);
        pen.line_to([p[0] + along[0] * 37.0, p[1] + along[1] * 37.0]);
        along = [
            along[0] * TURN[0] - along[1] * TURN[1],
            along[1] * TURN[0] + along[0] * TURN[1],
        ];
    }
    pen.circle(p, 40.0);
    pen.circle(p, 43.6);
    pen.emit(&PathStyle::stroked(stroke(BRASS, 0.92, 1.0)), budget);

    // At zero torque the probe resolves no direction: only its pivot shows,
    // and the needle fades in as a definite direction emerges.
    let strength = (seeddesk_theme_kit::math::length2(field) * 18.0).min(1.0);
    if let Some(u) = direction(field).filter(|_| strength > 0.004) {
        let a = [-u[1], u[0]];
        let at = |along: f32, side: f32| {
            [
                p[0] + u[0] * along + a[0] * side,
                p[1] + u[1] * along + a[1] * side,
            ]
        };
        let wide = 5.7;
        let shoulder = NEEDLE * 0.35;
        let narrow = wide * 0.65;
        let parts: [(&[[f32; 2]], Rgb); 3] = [
            (
                &[at(0.0, -wide), at(-NEEDLE, 0.0), at(0.0, wide)],
                mix(GLASS, IRON, 0.82),
            ),
            (
                &[
                    at(0.0, wide),
                    at(shoulder, narrow),
                    at(shoulder, -narrow),
                    at(0.0, -wide),
                ],
                mix(BRASS, WHITE, 0.12),
            ),
            (
                &[at(shoulder, narrow), at(NEEDLE, 0.0), at(shoulder, -narrow)],
                mix(NORTH, WHITE, 0.12),
            ),
        ];
        for (outline, colour) in parts {
            pen.polygon(outline);
            let enamel = PathStyle {
                opacity: strength,
                ..PathStyle::filled(rgba(colour, 1.0))
            };
            pen.emit(&enamel, budget);
        }
    }

    let stud = PathStyle {
        fill: Some(rgba(mix(BRASS, WHITE, 0.45), 1.0)),
        stroke: Some(Stroke {
            join: LineJoin::Round,
            ..stroke(mix(BRASS, GLASS, 0.65), 1.0, 1.2)
        }),
        even_odd: false,
        opacity: 1.0,
    };
    pen.circle(p, 6.0);
    pen.emit(&stud, budget);
    let jewel = PathStyle {
        fill: Some(rgba(BRASS, 1.0)),
        stroke: Some(Stroke {
            join: LineJoin::Round,
            ..stroke(GLASS, 1.0, 1.4)
        }),
        even_odd: false,
        opacity: 1.0,
    };
    pen.circle(p, 1.6);
    pen.emit(&jewel, budget);
}
