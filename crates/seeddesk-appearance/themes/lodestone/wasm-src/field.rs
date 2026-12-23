//! A pair of softened magnetic poles per window, and the flux lines traced
//! from them. Every point lives in the display's own logical pixels.
//!
//! The material shades the same field per pixel from the same poles, so the
//! filings and the ribbons always agree.

use seeddesk_theme_kit::math::sin_cos;
use seeddesk_theme_sdk::AnonymizedWindowRect;

/// The most windows that are magnets on one display: the frontmost.
pub const MAX_DIPOLES: usize = 8;
/// How soft a pole is: the square of its core, in logical pixels.
pub const SOFTENING: f32 = 22.0 * 22.0;
/// The field's strength: 117 percent, times the scale the probes and filings
/// were tuned at.
pub const GAIN: f32 = 117.0 * 225.0;
/// How far outside its window's margin a pole sits.
const POLE_OFFSET: f32 = 16.0;
/// How far from a display's corner a window's edges are taken to lie at
/// most. A window farther out keeps its place on the display, and every
/// square of a distance stays finite.
const FARTHEST_EDGE: f32 = 65_536.0;
/// How far from its pole a flux line sets out.
const LANE_START: f32 = 18.0;
/// The angle between neighbouring flux lines leaving one pole.
const LANE_ANGLE: f32 = 0.192;
/// A ribbon at least this energetic glows with a bright core.
const STRONG: f32 = 0.5;

/// What one display's ribbons may cost: quadratic segments, which bounds what
/// is drawn, and field evaluations of one dipole, which bounds the tracing.
pub const QUADS: usize = 880;
const DIPOLE_EVALUATIONS: usize = 6_500;
/// The least cosine between the field where a step sets out and where it
/// turns halfway: a step turning harder crossed a null or ran into a pole.
/// A step is two of the desktop's former half steps, so this is the cosine
/// of twice the angle each of those allowed (`2 * 0.86^2 - 1`).
const LEAST_TURN: f32 = 2.0 * 0.86 * 0.86 - 1.0;
/// The grid ribbons are batched in: few enough cells for a counting sort.
const MAX_CELLS: usize = 1_024;

/// `1 / sqrt(x)` for an ordinary positive `x`: the estimate of its bits,
/// refined by two of Newton's steps to within a few millionths, far finer
/// than a pixel. Plain float arithmetic, so every interpreter answers the
/// same, and no division.
#[inline]
pub fn inverse_sqrt(x: f32) -> f32 {
    let half = 0.5 * x;
    let mut y = f32::from_bits(0x5f37_5a86 - (x.to_bits() >> 1));
    y *= 1.5 - half * y * y;
    y *= 1.5 - half * y * y;
    y
}

#[inline]
pub fn dot(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}

/// The unit vector along `v`, or none at a null, where a direction has no
/// meaning.
#[inline]
pub fn direction(v: [f32; 2]) -> Option<[f32; 2]> {
    let squared = dot(v, v);
    (squared > 1.0e-8 && squared.is_finite()).then(|| {
        let inverse = inverse_sqrt(squared);
        [v[0] * inverse, v[1] * inverse]
    })
}

/// The poles of a display's windows: `[north_x, north_y, south_x, south_y]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dipoles {
    pub pairs: [[f32; 4]; MAX_DIPOLES],
    pub count: usize,
}

impl Dipoles {
    pub const NONE: Self = Self {
        pairs: [[0.0; 4]; MAX_DIPOLES],
        count: 0,
    };

    /// The poles of the frontmost windows that reach onto the display at
    /// `origin` of `size`. A window keeps its whole aspect even when only part
    /// of it is here; one less than a pixel across is no magnet.
    pub fn of_windows(
        windows: impl Iterator<Item = AnonymizedWindowRect>,
        origin: [f32; 2],
        size: [f32; 2],
    ) -> Self {
        let mut kept = [[0.0f32; 4]; MAX_DIPOLES];
        let mut count = 0;
        let mut next = 0;
        let edge = |v: f32| v.clamp(-FARTHEST_EDGE, FARTHEST_EDGE);
        for window in windows {
            let [x, y, width, height] = window.rect;
            if ![x, y, width, height].iter().all(|v| v.is_finite()) {
                continue;
            }
            // Edges in the display's own pixels, held within reach of it. A
            // sum of two huge numbers may overflow to infinity, which the
            // clamp brings back too.
            let (left, top) = (edge(x - origin[0]), edge(y - origin[1]));
            let (right, bottom) = (edge(x - origin[0] + width), edge(y - origin[1] + height));
            let (x, y, width, height) = (left, top, right - left, bottom - top);
            let usable = width >= 1.0 && height >= 1.0;
            if !usable || x >= size[0] || y >= size[1] || x + width <= 0.0 || y + height <= 0.0 {
                continue;
            }
            // Windows come back to front: the last ones stay.
            kept[next] = [x, y, width, height];
            next = (next + 1) % MAX_DIPOLES;
            count = (count + 1).min(MAX_DIPOLES);
        }
        let kept = &mut kept[..count];
        // In the same order whatever order they were told in.
        for i in 1..kept.len() {
            let mut j = i;
            while j > 0 && kept[j - 1].partial_cmp(&kept[j]) == Some(core::cmp::Ordering::Greater) {
                kept.swap(j - 1, j);
                j -= 1;
            }
        }
        let mut poles = Self::NONE;
        for (pair, &[x, y, width, height]) in poles.pairs.iter_mut().zip(kept.iter()) {
            let half = [width * 0.5, height * 0.5];
            let centre = [x + half[0], y + half[1]];
            // North on the right of wide or square windows, on the left of
            // tall ones.
            let axis = if height > width { -1.0 } else { 1.0 };
            let reach = half[0] + POLE_OFFSET;
            *pair = [
                centre[0] + axis * reach,
                centre[1],
                centre[0] - axis * reach,
                centre[1],
            ];
        }
        poles.count = count;
        poles
    }

    pub fn active(&self) -> &[[f32; 4]] {
        &self.pairs[..self.count]
    }

    /// The row of texels the material reads, empty past the last pair.
    pub fn texels(&self) -> [[f32; 4]; MAX_DIPOLES] {
        let mut row = [[0.0; 4]; MAX_DIPOLES];
        row[..self.count].copy_from_slice(self.active());
        row
    }

    /// The field at `p`. Each bar's south pole is subtracted from its north
    /// before the bars are summed, so coincident opposite poles cancel.
    pub fn at(&self, p: [f32; 2]) -> [f32; 2] {
        let mut sum = [0.0f32; 2];
        for d in self.active() {
            let n = [p[0] - d[0], p[1] - d[1]];
            let qn = inverse_sqrt(dot(n, n) + SOFTENING);
            let qn = qn * qn * qn;
            let s = [p[0] - d[2], p[1] - d[3]];
            let qs = inverse_sqrt(dot(s, s) + SOFTENING);
            let qs = qs * qs * qs;
            sum[0] += n[0] * qn - s[0] * qs;
            sum[1] += n[1] * qn - s[1] * qs;
        }
        [sum[0] * GAIN, sum[1] * GAIN]
    }

    /// Every pole: where it is, which way is out of its bar, and whether the
    /// field leaves (north) or enters (south) it.
    fn poles(&self) -> impl Iterator<Item = ([f32; 2], [f32; 2], f32)> + '_ {
        self.active().iter().flat_map(|d| {
            let axis = direction([d[0] - d[2], d[1] - d[3]]).unwrap_or([1.0, 0.0]);
            [
                ([d[0], d[1]], axis, 1.0),
                ([d[2], d[3]], [-axis[0], -axis[1]], -1.0),
            ]
        })
    }
}

/// One quadratic piece of a ribbon, in the cell of the grid it is batched in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad {
    pub from: [f32; 2],
    pub ctrl: [f32; 2],
    pub to: [f32; 2],
    pub cell: u16,
    pub strong: bool,
}

impl Quad {
    const NONE: Self = Self {
        from: [0.0; 2],
        ctrl: [0.0; 2],
        to: [0.0; 2],
        cell: 0,
        strong: false,
    };
}

/// What tracing works in, shared by every cabinet.
pub struct Scratch {
    quads: [Quad; QUADS],
    counts: [u16; 2 * MAX_CELLS + 1],
}

impl Scratch {
    pub const NEW: Self = Self {
        quads: [Quad::NONE; QUADS],
        counts: [0; 2 * MAX_CELLS + 1],
    };
}

/// One display's flux ribbons: the faint pieces first, then the strong ones,
/// each run sorted by grid cell and otherwise in the order they were traced.
pub struct Ribbons {
    traced: bool,
    poles: Dipoles,
    size: [f32; 2],
    scale: f32,
    quads: [Quad; QUADS],
    count: usize,
    strong_from: usize,
}

impl Ribbons {
    pub const NONE: Self = Self {
        traced: false,
        poles: Dipoles::NONE,
        size: [0.0; 2],
        scale: 0.0,
        quads: [Quad::NONE; QUADS],
        count: 0,
        strong_from: 0,
    };

    pub fn forget(&mut self) {
        self.traced = false;
    }

    pub fn faint(&self) -> &[Quad] {
        &self.quads[..self.strong_from]
    }

    pub fn strong(&self) -> &[Quad] {
        &self.quads[self.strong_from..self.count]
    }

    /// Traces the ribbons again when the poles, the display or its scale
    /// changed since they were last traced.
    pub fn follow(&mut self, poles: &Dipoles, size: [f32; 2], scale: f32, scratch: &mut Scratch) {
        // At a fractional scale a display may be drawn a fraction of a pixel
        // larger or smaller than before; its ribbons stand as they are.
        let near = |a: f32, b: f32| (a - b).abs() <= 2.0;
        let same_size = near(self.size[0], size[0]) && near(self.size[1], size[1]);
        if self.traced && self.poles == *poles && same_size && self.scale == scale {
            return;
        }
        self.traced = true;
        self.poles = *poles;
        self.size = size;
        self.scale = scale;
        let traced = trace(poles, size, scale, &mut scratch.quads);
        let grid = Grid::new(size, scale);
        // A counting sort by faintness and cell, keeping the traced order.
        let counts = &mut scratch.counts;
        counts.fill(0);
        let key = |quad: &Quad| usize::from(quad.strong) * MAX_CELLS + usize::from(quad.cell);
        for quad in &mut scratch.quads[..traced] {
            quad.cell = grid.cell(quad);
            counts[key(quad) + 1] += 1;
        }
        for index in 1..counts.len() {
            counts[index] += counts[index - 1];
        }
        self.strong_from = usize::from(counts[MAX_CELLS]);
        for quad in &scratch.quads[..traced] {
            let at = &mut counts[key(quad)];
            self.quads[usize::from(*at)] = *quad;
            *at += 1;
        }
        self.count = traced;
    }
}

/// Square cells a ribbon path stays within, small enough that a path of one
/// cell fits a vector tile at the display's scale.
struct Grid {
    side: f32,
    columns: usize,
    rows: usize,
}

impl Grid {
    fn new(size: [f32; 2], scale: f32) -> Self {
        let fits_tile = (2_040.0 / scale.max(0.25) - 56.0).max(32.0);
        let mut side = (size[0].min(size[1]) / 3.0)
            .clamp(160.0, f32::MAX)
            .min(fits_tile);
        // The cast saturates, so no size, however large, overflows a count.
        let along = |extent: f32, side: f32| ((extent / side) as usize).saturating_add(1);
        while along(size[0], side).saturating_mul(along(size[1], side)) > MAX_CELLS {
            side *= 1.25;
        }
        Self {
            side,
            columns: along(size[0], side),
            rows: along(size[1], side),
        }
    }

    fn cell(&self, quad: &Quad) -> u16 {
        let middle = [
            (quad.from[0] + quad.to[0]) * 0.5,
            (quad.from[1] + quad.to[1]) * 0.5,
        ];
        let at = |v: f32, count: usize| ((v / self.side).max(0.0) as usize).min(count - 1);
        (at(middle[1], self.rows) * self.columns + at(middle[0], self.columns)) as u16
    }
}

/// Traces flux lines away from every pole by midpoint integration into
/// `out`, one quadratic piece a step, and answers how many pieces there are.
/// The change of tangent on each step is restricted, and a step across a null
/// or into a pole ends the line rather than drawing it bouncing back through.
fn trace(poles: &Dipoles, size: [f32; 2], scale: f32, out: &mut [Quad; QUADS]) -> usize {
    let dipoles = poles.count;
    if dipoles == 0 {
        return 0;
    }
    let pole_count = 2 * dipoles;
    // Fewer lines from each pole of a crowded display, so that each still
    // goes some way.
    let lanes: &[i32] = match pole_count {
        0..=4 => &[-8, -7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 8],
        5..=8 => &[-8, -6, -4, -2, 0, 2, 4, 6, 8],
        _ => &[-8, -4, 0, 4, 8],
    };
    let lines = pole_count * lanes.len();
    let short = size[0].min(size[1]);
    let spacing = (short / 54.0).clamp(11.0, 21.0) * inverse_sqrt(scale.max(0.25));
    let h = spacing.clamp(8.0, 20.0);
    let most_steps = (240 / pole_count).min(60);
    let by_work = DIPOLE_EVALUATIONS / (2 * dipoles * lines);

    let mut count = 0;
    let mut lines_left = lines;
    for (centre, outward, sign) in poles.poles() {
        let across = [-outward[1], outward[0]];
        for &lane in lanes {
            // An even share of the pieces left: a line that ends early leaves
            // its share to the lines after it.
            let share = (QUADS - count) / lines_left;
            let steps = most_steps.min(by_work).min(share).max(1);
            lines_left -= 1;
            let (s, c) = sin_cos(lane as f32 * LANE_ANGLE);
            let p = [
                centre[0] + (outward[0] * c + across[0] * s) * LANE_START,
                centre[1] + (outward[1] * c + across[1] * s) * LANE_START,
            ];
            count += trace_line(poles, p, sign, h, steps, size, &mut out[count..]);
        }
    }
    count
}

fn trace_line(
    poles: &Dipoles,
    mut p: [f32; 2],
    sign: f32,
    h: f32,
    steps: usize,
    size: [f32; 2],
    out: &mut [Quad],
) -> usize {
    let signed = |v: [f32; 2]| [v[0] * sign, v[1] * sign];
    let Some(mut t) = direction(signed(poles.at(p))) else {
        return 0;
    };
    let mut written = 0;
    for _ in 0..steps.min(out.len()) {
        let mid = signed(poles.at([p[0] + t[0] * h * 0.5, p[1] + t[1] * h * 0.5]));
        let Some(u) = direction(mid) else { break };
        let q = [p[0] + u[0] * h, p[1] + u[1] * h];
        let next = signed(poles.at(q));
        if dot(mid, t) < 0.10 || dot(next, t) < 0.08 || dot(t, u) < LEAST_TURN {
            break;
        }
        let Some(w) = direction(next) else { break };
        let centre = [(p[0] + q[0]) * 0.5, (p[1] + q[1]) * 0.5];
        if centre[0] < 0.0 || centre[0] >= size[0] || centre[1] < 0.0 || centre[1] >= size[1] {
            break;
        }
        let power = dot(mid, mid) * inverse_sqrt(dot(mid, mid));
        let energy = (power * 0.92).min(0.84);
        // The control point both ends' tangents lead to, averaged.
        let reach = h * 0.25;
        let ctrl = [
            (p[0] + q[0]) * 0.5 + (t[0] - w[0]) * reach,
            (p[1] + q[1]) * 0.5 + (t[1] - w[1]) * reach,
        ];
        out[written] = Quad {
            from: p,
            ctrl,
            to: q,
            cell: 0,
            strong: energy >= STRONG,
        };
        written += 1;
        p = q;
        t = w;
    }
    // The free tip fades rather than ending bright.
    if let Some(last) = out[..written].last_mut() {
        last.strong = false;
    }
    written
}
